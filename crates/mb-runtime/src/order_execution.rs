//! Translating a `TradingDecision` into broker-side calls (order + SL/TP stops).

use anyhow::{Result, anyhow};
use mb_core::{
    Broker, OrderAction, OrderRequest, OrderStatus, OrderType, StopOrderKind, StopOrderRequest,
};
use mb_decision::agent::{self, Action};
use std::sync::Arc;

use crate::order_sizing::calc_order_quantity;

/// An accepted main order.
///
/// `filled` says whether the broker already executed it. Stop orders are only
/// worth placing once it did — a resting limit order has not bought anything, and
/// protecting shares that do not exist would open a reverse position.
pub struct PlacedOrder {
    pub order_id: String,
    pub quantity: i32,
    pub filled: bool,
}

/// The broker holds the shares now; stops may be placed, the position is real.
fn is_filled(status: &OrderStatus) -> bool {
    matches!(status, OrderStatus::Filled)
}

/// Alive but not executed yet: keep tracking it, place stops on fill.
fn is_working(status: &OrderStatus) -> bool {
    matches!(
        status,
        OrderStatus::New | OrderStatus::PartiallyFilled | OrderStatus::Pending
    )
}

/// Place the main order. Stop orders are placed here only when the order filled
/// immediately; otherwise the caller keeps the position pending and
/// [`place_position_stops`] runs once the fill is confirmed.
///
/// Returns `Ok(None)` when no order was warranted (Hold, zero quantity) and
/// `Err` when the broker refused — the caller must NOT record a position in
/// that case, or a phantom entry blocks the ticker forever.
pub async fn execute_via_broker(
    broker: &Arc<dyn Broker>,
    decision: &agent::TradingDecision,
    balance: f64,
    clock: &dyn mb_core::Clock,
) -> Result<Option<PlacedOrder>> {
    let action = match decision.action {
        Action::Buy => OrderAction::Buy,
        Action::Sell => OrderAction::Sell,
        Action::Hold => return Ok(None),
    };
    let price = decision.entry_price.unwrap_or(decision.current_price);
    let qty = match decision.fixed_quantity {
        // Scheduled strategies trade an exact lot count, not a balance share.
        Some(fixed) if fixed > 0 => fixed,
        _ => calc_order_quantity(
            &decision.action,
            balance,
            price,
            decision.position_size_pct,
            decision.current_position,
        ),
    };
    if qty <= 0 {
        log::warn!(
            "[{}] Skipping order: computed quantity is 0 (balance {:.2}, price {:.2}, size {:.1}%)",
            decision.ticker,
            balance,
            price,
            decision.position_size_pct * 100.0
        );
        return Ok(None);
    }
    // Market orders execute without a price bound; limits carry the entry price.
    let (order_type, limit_price) = match decision.order_type {
        OrderType::Market => (OrderType::Market, None),
        _ => (OrderType::Limit, Some(price)),
    };
    // Spec: client_order_id enables duplicate detection — the pipeline
    // generates one per decision so a broker sees a well-formed id even when
    // callers have none.
    let client_order_id = format!(
        "mb_{}_{}",
        decision.ticker.to_lowercase(),
        clock.now().timestamp_nanos_opt().unwrap_or(0)
    );
    let request = OrderRequest {
        instrument: decision.ticker.clone(),
        action: action.clone(),
        order_type,
        quantity: qty,
        price: limit_price,
        account_id: broker.account_id().to_string(),
        client_order_id: Some(client_order_id),
    };
    let resp = match broker.place_order(request).await {
        Ok(r) => r,
        Err(e) => return Err(anyhow!("order placement failed: {}", e)),
    };
    if !is_filled(&resp.status) && !is_working(&resp.status) {
        return Err(anyhow!(
            "order rejected by broker: {:?} ({})",
            resp.status,
            resp.message
        ));
    }

    let filled = is_filled(&resp.status);
    if filled {
        log::info!("Order filled: {} ({:?})", resp.order_id, resp.status);
        // A Sell that closed a long needs no protection; a Buy opened one.
        if decision.action == Action::Buy || decision.current_position.is_none() {
            place_position_stops(
                broker,
                &decision.ticker,
                &decision.action,
                qty,
                decision.stop_loss,
                decision.take_profit,
            )
            .await;
        }
    } else {
        log::info!(
            "Order working (not filled yet): {} ({:?}) - stops deferred",
            resp.order_id,
            resp.status
        );
    }
    Ok(Some(PlacedOrder {
        order_id: resp.order_id,
        quantity: qty,
        filled,
    }))
}

/// Place the protecting SL/TP stops for an entry that is now filled.
///
/// `entry_action` is the action of the *entry* (Buy for a long), so the stops
/// close it in the opposite direction. Returns the broker stop ids, which the
/// caller records so the sibling can be cancelled when one of them fires.
pub async fn place_position_stops(
    broker: &Arc<dyn Broker>,
    ticker: &str,
    entry_action: &Action,
    quantity: i32,
    stop_loss: Option<f64>,
    take_profit: Option<f64>,
) -> Vec<String> {
    let close_action = match entry_action {
        Action::Buy => OrderAction::Sell,
        Action::Sell => OrderAction::Buy,
        Action::Hold => return Vec::new(),
    };
    let mut ids = Vec::new();
    if let Some(id) = place_stop(
        broker,
        ticker,
        StopOrderKind::StopLoss,
        stop_loss,
        &close_action,
        quantity,
    )
    .await
    {
        ids.push(id);
    }
    if let Some(id) = place_stop(
        broker,
        ticker,
        StopOrderKind::TakeProfit,
        take_profit,
        &close_action,
        quantity,
    )
    .await
    {
        ids.push(id);
    }
    ids
}

/// Place one broker-side stop order; a rejection only warns (the in-memory
/// position tracker keeps a fallback stop).
///
/// A stop-loss is sent as a stop-**market** order: a stop-limit with the limit
/// at the trigger does not execute on a gap, which is exactly when a stop is
/// needed. A take-profit keeps a limit child at its target price.
async fn place_stop(
    broker: &Arc<dyn Broker>,
    ticker: &str,
    kind: StopOrderKind,
    stop_price: Option<f64>,
    action: &OrderAction,
    qty: i32,
) -> Option<String> {
    let price = stop_price?;
    let child_price = match kind {
        StopOrderKind::StopLoss => None,
        StopOrderKind::TakeProfit => Some(price),
    };
    let label = format!("{:?}", kind);
    match broker
        .place_stop_order(StopOrderRequest {
            instrument: ticker.to_string(),
            action: action.clone(),
            kind,
            quantity: qty,
            stop_price: price,
            price: child_price,
            account_id: broker.account_id().to_string(),
            client_order_id: None,
        })
        .await
    {
        Ok(resp) => {
            log::info!("[{ticker}] {label} stop placed: {}", resp.order_id);
            Some(resp.order_id)
        }
        Err(e) => {
            log::warn!("[{ticker}] Broker rejected {label} (in-memory fallback active): {e}");
            None
        }
    }
}

/// Cancel stop orders by id. Stops go through their own method: on a broker
/// with a separate stop service a plain `cancel_order` cannot reach them. The
/// stop that already fired is expected to refuse, so a failure is only logged;
/// `context` says which position and why.
pub(crate) async fn cancel_stops(
    broker: &Arc<dyn Broker>,
    stop_order_ids: &[String],
    context: &str,
) {
    for id in stop_order_ids {
        if let Err(e) = broker.cancel_stop_order(id).await {
            log::warn!("{context}: stop {id} not cancelled: {e}");
        }
    }
}

/// Close a position the in-memory tracker decided to exit, in the right order:
/// cancel the sibling stop first, then send the close order — but only if the
/// broker still holds the shares.
///
/// If the exit came from a broker-side stop firing, the shares are already gone:
/// sending another close order would open a reverse position.
pub async fn close_position(
    broker: &Arc<dyn Broker>,
    ticker: &str,
    position_action: &Action,
    quantity: f64,
    stop_order_ids: &[String],
    reason: &str,
) -> Result<Option<PlacedOrder>> {
    // The sibling stop protects a position that is going away; if it is still
    // live it would trigger later and reverse the account's exposure.
    cancel_stops(broker, stop_order_ids, &format!("[{ticker}] {reason}")).await;

    match broker.position(ticker).await {
        Ok(Some(p)) if p.quantity != 0 => {}
        Ok(_) => {
            log::info!("[{ticker}] {reason}: broker holds nothing, stop already fired");
            return Ok(None);
        }
        // Fail closed: without a confirmed position we cannot tell a close from
        // an accidental reversal.
        Err(e) => return Err(anyhow!("cannot confirm position before closing: {e}")),
    }

    let action = match position_action {
        Action::Buy => OrderAction::Sell,
        Action::Sell => OrderAction::Buy,
        Action::Hold => return Ok(None),
    };
    let qty = quantity.abs() as i32;
    if qty <= 0 {
        return Ok(None);
    }
    let resp = broker
        .place_order(OrderRequest {
            instrument: ticker.to_string(),
            action,
            order_type: OrderType::Market,
            quantity: qty,
            price: None,
            account_id: broker.account_id().to_string(),
            client_order_id: None,
        })
        .await?;
    log::info!(
        "[{ticker}] {reason}: close order {} ({:?})",
        resp.order_id,
        resp.status
    );
    Ok(Some(PlacedOrder {
        order_id: resp.order_id,
        quantity: qty,
        filled: is_filled(&resp.status),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_broker::MockBroker;
    use mb_core::{BrokerKind, Candle, CandleInterval, OrderBook, OrderResponse, PortfolioView};

    fn buy_decision(price: f64) -> agent::TradingDecision {
        agent::TradingDecision {
            order_type: OrderType::Limit,
            fixed_quantity: None,
            research_text: None,
            signal_computed_at: None,
            ticker: "SBER".to_string(),
            action: Action::Buy,
            confidence: 0.9,
            entry_price: Some(price),
            position_size_pct: 0.1,
            stop_loss: Some(price * 0.95),
            take_profit: Some(price * 1.1),
            rationale: String::new(),
            risks: vec![],
            time_horizon: agent::TimeHorizon::Medium,
            current_position: None,
            current_price: price,
        }
    }

    #[tokio::test]
    async fn accepted_order_returns_placed() {
        // Fresh mock has 1_000_000 balance — a small buy fills. The market
        // price sits at the limit, so the mock fills the limit immediately
        // (price crossing), and stops were placed.
        let mock = MockBroker::new("test".to_string(), 1_000_000.0);
        mock.set_price("SBER", 100.0).await;
        let broker: Arc<dyn Broker> = Arc::new(mock);
        let res = execute_via_broker(
            &broker,
            &buy_decision(100.0),
            1_000_000.0,
            &mb_core::SystemClock,
        )
        .await
        .expect("fills");
        let placed = res.expect("Some(PlacedOrder)");
        assert!(!placed.order_id.is_empty());
        assert!(placed.quantity > 0);
        assert!(placed.filled);
    }

    #[tokio::test]
    async fn rejected_order_returns_err() {
        // Mock balance 1.0: a market buy (qty ≥ 1, cost ≥ 100) exceeds the
        // mock's balance → Rejected. The caller must learn about it, not
        // record a phantom. (Limits would only rest, so this is a market
        // decision.)
        let broker: Arc<dyn Broker> = Arc::new(MockBroker::new("test".to_string(), 1.0));
        let mut decision = buy_decision(100.0);
        decision.order_type = OrderType::Market;
        let res = execute_via_broker(&broker, &decision, 1_000_000.0, &mb_core::SystemClock).await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn zero_quantity_is_not_an_order() {
        let broker: Arc<dyn Broker> = Arc::new(MockBroker::new("test".to_string(), 1.0));
        // 1% of 1.0 at price 100 → 0 units.
        let mut d = buy_decision(100.0);
        d.position_size_pct = 0.01;
        assert!(
            execute_via_broker(&broker, &d, 1.0, &mb_core::SystemClock)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn hold_places_nothing() {
        let broker: Arc<dyn Broker> = Arc::new(MockBroker::new("test".to_string(), 1_000_000.0));
        let mut d = buy_decision(100.0);
        d.action = Action::Hold;
        assert!(
            execute_via_broker(&broker, &d, 1_000_000.0, &mb_core::SystemClock)
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn close_without_broker_position_is_a_noop() {
        // Nothing held: the exit came from a stop that already fired. Sending a
        // close order here would open a reverse position.
        let broker: Arc<dyn Broker> = Arc::new(MockBroker::new("test".to_string(), 1_000_000.0));
        assert!(
            close_position(&broker, "SBER", &Action::Buy, 10.0, &[], "test exit")
                .await
                .expect("no-op")
                .is_none()
        );
        assert!(broker.get_orders(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn close_sells_a_held_long() {
        let mock = MockBroker::new("test".to_string(), 1_000_000.0);
        mock.set_price("SBER", 100.0).await;
        let broker: Arc<dyn Broker> = Arc::new(mock);
        execute_via_broker(
            &broker,
            &buy_decision(100.0),
            1_000_000.0,
            &mb_core::SystemClock,
        )
        .await
        .unwrap()
        .expect("entry filled");
        let before = broker.position("SBER").await.unwrap();
        assert!(before.is_some(), "entry must leave a broker position");

        let _ = close_position(
            &broker,
            "SBER",
            &Action::Buy,
            before.unwrap().quantity as f64,
            &[],
            "SL",
        )
        .await
        .expect("closed");
        let after = broker.position("SBER").await.unwrap();
        assert!(after.is_none(), "close must flatten the position");
    }

    /// A broker laid out like T-Invest: stop orders sit behind their own
    /// service, and the plain `cancel_order` cannot reach them.
    struct StopServiceBroker {
        inner: MockBroker,
        stop_cancels: std::sync::Mutex<Vec<String>>,
    }

    #[async_trait::async_trait]
    impl Broker for StopServiceBroker {
        fn name(&self) -> &str {
            self.inner.name()
        }
        fn broker_kind(&self) -> BrokerKind {
            self.inner.broker_kind()
        }
        async fn candles(
            &self,
            instrument: &str,
            interval: CandleInterval,
            days: u32,
        ) -> Result<Vec<Candle>> {
            self.inner.candles(instrument, interval, days).await
        }
        async fn last_price(&self, instrument: &str) -> Result<f64> {
            self.inner.last_price(instrument).await
        }
        async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook> {
            self.inner.order_book(instrument, depth).await
        }
        async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
            self.inner.place_order(request).await
        }
        async fn cancel_order(&self, order_id: &str) -> Result<()> {
            if order_id.starts_with("mock_stop_") {
                return Err(anyhow!("{} is a stop order id", order_id));
            }
            self.inner.cancel_order(order_id).await
        }
        async fn cancel_stop_order(&self, stop_order_id: &str) -> Result<()> {
            self.stop_cancels
                .lock()
                .unwrap()
                .push(stop_order_id.to_string());
            self.inner.cancel_order(stop_order_id).await
        }
        async fn get_orders(&self, instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
            self.inner.get_orders(instrument).await
        }
        async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
            self.inner.get_order_status(order_id).await
        }
        async fn portfolio(&self) -> Result<PortfolioView> {
            self.inner.portfolio().await
        }
        async fn balance(&self) -> Result<f64> {
            self.inner.balance().await
        }
        fn account_id(&self) -> &str {
            self.inner.account_id()
        }
    }

    #[tokio::test]
    async fn close_cancels_the_sibling_stop_through_the_stop_service() {
        let inner = MockBroker::new("test".to_string(), 1_000_000.0);
        inner.set_price("SBER", 100.0).await;
        inner.set_position("SBER", 10, 100.0).await;
        let stop = inner
            .place_stop_order(StopOrderRequest {
                instrument: "SBER".into(),
                action: OrderAction::Sell,
                kind: StopOrderKind::TakeProfit,
                quantity: 10,
                stop_price: 110.0,
                price: None,
                account_id: "test".into(),
                client_order_id: None,
            })
            .await
            .unwrap();
        assert!(stop.order_id.starts_with("mock_stop_"));
        let wrapper = Arc::new(StopServiceBroker {
            inner,
            stop_cancels: Default::default(),
        });
        let broker: Arc<dyn Broker> = wrapper.clone();

        let _ = close_position(
            &broker,
            "SBER",
            &Action::Buy,
            10.0,
            std::slice::from_ref(&stop.order_id),
            "TP",
        )
        .await
        .expect("closed");

        // The sibling stop is gone — and it went through the stop service,
        // which is the only road that reaches it on such a broker.
        assert_eq!(*wrapper.stop_cancels.lock().unwrap(), vec![stop.order_id]);
        assert!(
            wrapper
                .inner
                .get_stop_orders(None)
                .await
                .unwrap()
                .is_empty()
        );
    }
}

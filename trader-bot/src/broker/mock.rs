use anyhow::Result;
use async_trait::async_trait;
use chrono::Utc;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::core::*;

/// In-memory mock broker for backtesting and testing.
pub struct MockBroker {
    name: String,
    account_id: String,
    state: Arc<Mutex<MockState>>,
}

struct MockState {
    balance: f64,
    positions: HashMap<String, PositionView>,
    orders: Vec<OrderResponse>,
    candles_map: HashMap<String, Vec<Candle>>,
    price_map: HashMap<String, f64>,
}

impl MockBroker {
    pub fn new(account_id: String, initial_balance: f64) -> Self {
        MockBroker {
            name: format!("mock_{}", account_id),
            account_id,
            state: Arc::new(Mutex::new(MockState {
                balance: initial_balance,
                positions: HashMap::new(),
                orders: Vec::new(),
                candles_map: HashMap::new(),
                price_map: HashMap::new(),
            })),
        }
    }

    pub async fn set_candles(&self, instrument: &str, candles: Vec<Candle>) {
        let mut state = self.state.lock().await;
        state.candles_map.insert(instrument.to_string(), candles);
    }

    pub async fn set_price(&self, instrument: &str, price: f64) {
        let mut state = self.state.lock().await;
        state.price_map.insert(instrument.to_string(), price);

        if let Some(pos) = state.positions.get_mut(instrument) {
            pos.current_price = price;
            pos.pnl = (price - pos.average_price) * pos.quantity as f64;
        }
    }

    pub async fn set_position(&self, instrument: &str, quantity: i32, avg_price: f64) {
        let current_price = {
            let state = self.state.lock().await;
            state
                .price_map
                .get(instrument)
                .copied()
                .unwrap_or(avg_price)
        };
        let mut state = self.state.lock().await;
        state.positions.insert(
            instrument.to_string(),
            PositionView {
                instrument: instrument.to_string(),
                quantity,
                average_price: avg_price,
                current_price,
                pnl: (current_price - avg_price) * quantity as f64,
                pnl_pct: if avg_price > 0.0 {
                    (current_price - avg_price) / avg_price * 100.0
                } else {
                    0.0
                },
                total_value: current_price * quantity as f64,
            },
        );
    }
}

#[async_trait]
impl Broker for MockBroker {
    fn name(&self) -> &str {
        &self.name
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Mock
    }

    async fn candles(
        &self,
        instrument: &str,
        _interval: CandleInterval,
        _days: u32,
    ) -> Result<Vec<Candle>> {
        let state = self.state.lock().await;
        Ok(state
            .candles_map
            .get(instrument)
            .cloned()
            .unwrap_or_default())
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        let state = self.state.lock().await;
        state
            .price_map
            .get(instrument)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("No price set for {}", instrument))
    }

    async fn order_book(&self, instrument: &str, _depth: u32) -> Result<OrderBook> {
        let price = self.last_price(instrument).await?;
        Ok(OrderBook {
            figi: instrument.to_string(),
            bids: vec![OrderBookLevel {
                price: price * 0.999,
                volume: 1000.0,
            }],
            asks: vec![OrderBookLevel {
                price: price * 1.001,
                volume: 1000.0,
            }],
            timestamp: Utc::now(),
        })
    }

    async fn liquidity(&self, _instrument: &str, _depth: u32) -> Result<LiquidityInfo> {
        Ok(LiquidityInfo {
            total_bid_volume: 10000.0,
            total_ask_volume: 10000.0,
            bid_ask_ratio: 1.0,
            spread: 0.002,
        })
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        let mut state = self.state.lock().await;
        let price = request
            .price
            .or_else(|| state.price_map.get(&request.instrument).copied())
            .unwrap_or(100.0);

        // Reject what the mock cannot actually settle. Reporting Filled while
        // leaving balance and positions untouched silently inflates backtest P&L.
        let cost = price * request.quantity as f64;
        let reject_reason = match &request.action {
            OrderAction::Buy => (cost > state.balance).then_some("Insufficient balance"),
            OrderAction::Sell => match state.positions.get(&request.instrument) {
                Some(p) if p.quantity >= request.quantity => None,
                _ => Some("Insufficient position"),
            },
        };

        let order_id = format!("mock_{}", Utc::now().timestamp_micros());
        if let Some(reason) = reject_reason {
            let rejected = OrderResponse {
                order_id,
                client_order_id: request.client_order_id,
                instrument: request.instrument,
                action: request.action,
                quantity: request.quantity,
                filled_quantity: 0,
                price: Some(price),
                avg_fill_price: None,
                status: OrderStatus::Rejected,
                created_at: Utc::now(),
                message: reason.to_string(),
            };
            state.orders.push(rejected.clone());
            return Ok(rejected);
        }

        let response = OrderResponse {
            order_id: order_id.clone(),
            client_order_id: request.client_order_id.clone(),
            instrument: request.instrument.clone(),
            action: request.action.clone(),
            quantity: request.quantity,
            filled_quantity: request.quantity,
            price: Some(price),
            avg_fill_price: Some(price),
            status: OrderStatus::Filled,
            created_at: Utc::now(),
            message: "Mock fill".to_string(),
        };

        // Update position and balance. Both branches are already known to settle:
        // the guard above rejected anything the mock cannot afford or does not hold.
        match request.action {
            OrderAction::Buy => {
                state.balance -= cost;
                let existing = state.positions.get(&request.instrument);
                let avg = existing.map(|p| p.average_price).unwrap_or(0.0);
                let total_qty = existing.map(|p| p.quantity).unwrap_or(0);
                let new_qty = total_qty + request.quantity;
                let new_avg = if new_qty > 0 {
                    (avg * total_qty as f64 + cost) / new_qty as f64
                } else {
                    price
                };
                state.positions.insert(
                    request.instrument.clone(),
                    PositionView {
                        instrument: request.instrument.clone(),
                        quantity: new_qty,
                        average_price: new_avg,
                        current_price: price,
                        pnl: 0.0,
                        pnl_pct: 0.0,
                        total_value: price * new_qty as f64,
                    },
                );
            }
            OrderAction::Sell => {
                let p = state
                    .positions
                    .get(&request.instrument)
                    .cloned()
                    .expect("checked by the reject guard above");
                let remaining = p.quantity - request.quantity;
                let pnl = (price - p.average_price) * request.quantity as f64;
                state.balance += cost;
                if remaining > 0 {
                    state.positions.insert(
                        request.instrument.clone(),
                        PositionView {
                            instrument: request.instrument.clone(),
                            quantity: remaining,
                            average_price: p.average_price,
                            current_price: price,
                            pnl,
                            pnl_pct: (price - p.average_price) / p.average_price * 100.0,
                            total_value: price * remaining as f64,
                        },
                    );
                } else {
                    state.positions.remove(&request.instrument);
                }
            }
        }

        state.orders.push(response.clone());
        Ok(response)
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        state.orders.retain(|o| o.order_id != order_id);
        Ok(())
    }

    async fn get_orders(&self, _instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        let state = self.state.lock().await;
        Ok(state.orders.clone())
    }

    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        let state = self.state.lock().await;
        Ok(state
            .orders
            .iter()
            .find(|o| o.order_id == order_id)
            .map(|o| o.status.clone())
            .unwrap_or(OrderStatus::Cancelled))
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        let state = self.state.lock().await;
        let positions: Vec<PositionView> = state.positions.values().cloned().collect();
        let total_value = positions.iter().map(|p| p.total_value).sum::<f64>() + state.balance;
        let total_pnl = positions.iter().map(|p| p.pnl).sum();

        Ok(PortfolioView {
            account_id: self.account_id.clone(),
            total_balance: state.balance,
            available_balance: state.balance,
            positions,
            total_pnl,
            total_value,
        })
    }

    async fn balance(&self) -> Result<f64> {
        let state = self.state.lock().await;
        Ok(state.balance)
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buy(instrument: &str, quantity: i32, price: Option<f64>) -> OrderRequest {
        OrderRequest {
            instrument: instrument.to_string(),
            action: OrderAction::Buy,
            order_type: if price.is_some() {
                OrderType::Limit
            } else {
                OrderType::Market
            },
            quantity,
            price,
            account_id: "ACC-1".to_string(),
            client_order_id: None,
        }
    }

    fn sell(instrument: &str, quantity: i32, price: Option<f64>) -> OrderRequest {
        OrderRequest {
            action: OrderAction::Sell,
            ..buy(instrument, quantity, price)
        }
    }

    fn candle(close: f64) -> Candle {
        Candle {
            open: close,
            high: close,
            low: close,
            close,
            volume: 1.0,
            time: Utc::now(),
            ticker: "SBER".to_string(),
        }
    }

    #[tokio::test]
    async fn last_price_requires_a_price_to_be_set() {
        let broker = MockBroker::new("ACC-1".into(), 1000.0);
        assert!(broker.last_price("SBER").await.is_err());
        broker.set_price("SBER", 250.0).await;
        assert_eq!(broker.last_price("SBER").await.unwrap(), 250.0);
    }

    #[tokio::test]
    async fn candles_default_to_empty() {
        let broker = MockBroker::new("ACC-1".into(), 1000.0);
        assert!(
            broker
                .candles("SBER", CandleInterval::Day1, 10)
                .await
                .unwrap()
                .is_empty()
        );
        broker.set_candles("SBER", vec![candle(100.0)]).await;
        let got = broker
            .candles("SBER", CandleInterval::Day1, 10)
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].close, 100.0);
    }

    #[tokio::test]
    async fn buy_debits_balance_and_opens_position() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 250.0).await;

        let resp = broker.place_order(buy("SBER", 10, None)).await.unwrap();
        assert_eq!(resp.status, OrderStatus::Filled);
        assert_eq!(resp.filled_quantity, 10);

        assert_eq!(broker.balance().await.unwrap(), 10_000.0 - 2_500.0);
        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.quantity, 10);
        assert_eq!(pos.average_price, 250.0);
    }

    #[tokio::test]
    async fn second_buy_averages_the_entry_price() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker
            .place_order(buy("SBER", 10, Some(100.0)))
            .await
            .unwrap();
        broker
            .place_order(buy("SBER", 10, Some(200.0)))
            .await
            .unwrap();

        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.quantity, 20);
        assert_eq!(pos.average_price, 150.0);
        assert_eq!(broker.balance().await.unwrap(), 10_000.0 - 3_000.0);
    }

    #[tokio::test]
    async fn buy_beyond_balance_is_rejected_not_silently_dropped() {
        let broker = MockBroker::new("ACC-1".into(), 100.0);
        let resp = broker
            .place_order(buy("SBER", 10, Some(250.0)))
            .await
            .unwrap();

        assert_eq!(resp.status, OrderStatus::Rejected);
        assert_eq!(resp.filled_quantity, 0);
        assert_eq!(broker.balance().await.unwrap(), 100.0);
        assert!(broker.position("SBER").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn sell_credits_balance_and_closes_position() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker
            .place_order(buy("SBER", 10, Some(100.0)))
            .await
            .unwrap();
        let resp = broker
            .place_order(sell("SBER", 10, Some(120.0)))
            .await
            .unwrap();

        assert_eq!(resp.status, OrderStatus::Filled);
        assert_eq!(
            broker.balance().await.unwrap(),
            10_000.0 - 1_000.0 + 1_200.0
        );
        assert!(broker.position("SBER").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn partial_sell_keeps_the_remainder_at_the_original_entry() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker
            .place_order(buy("SBER", 10, Some(100.0)))
            .await
            .unwrap();
        broker
            .place_order(sell("SBER", 4, Some(150.0)))
            .await
            .unwrap();

        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.quantity, 6);
        assert_eq!(pos.average_price, 100.0);
        assert_eq!(pos.pnl, (150.0 - 100.0) * 4.0);
    }

    #[tokio::test]
    async fn sell_without_position_is_rejected() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        let resp = broker
            .place_order(sell("SBER", 1, Some(100.0)))
            .await
            .unwrap();

        assert_eq!(resp.status, OrderStatus::Rejected);
        assert_eq!(resp.message, "Insufficient position");
        assert_eq!(broker.balance().await.unwrap(), 10_000.0);
    }

    #[tokio::test]
    async fn oversized_sell_is_rejected_and_leaves_the_position_intact() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker
            .place_order(buy("SBER", 5, Some(100.0)))
            .await
            .unwrap();
        let resp = broker
            .place_order(sell("SBER", 6, Some(100.0)))
            .await
            .unwrap();

        assert_eq!(resp.status, OrderStatus::Rejected);
        assert_eq!(broker.position("SBER").await.unwrap().unwrap().quantity, 5);
    }

    #[tokio::test]
    async fn set_price_revalues_an_open_position() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_position("SBER", 10, 100.0).await;
        broker.set_price("SBER", 110.0).await;

        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.current_price, 110.0);
        assert_eq!(pos.pnl, 100.0);
    }

    #[tokio::test]
    async fn cancel_order_removes_it_from_the_book() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        let resp = broker
            .place_order(buy("SBER", 1, Some(100.0)))
            .await
            .unwrap();
        assert_eq!(broker.get_orders(None).await.unwrap().len(), 1);
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Filled
        );

        broker.cancel_order(&resp.order_id).await.unwrap();
        assert!(broker.get_orders(None).await.unwrap().is_empty());
        // Unknown ids read as cancelled — the mock keeps no tombstones.
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn portfolio_sums_cash_and_positions() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker
            .place_order(buy("SBER", 10, Some(100.0)))
            .await
            .unwrap();

        let portfolio = broker.portfolio().await.unwrap();
        assert_eq!(portfolio.account_id, "ACC-1");
        assert_eq!(portfolio.total_balance, 9_000.0);
        assert_eq!(portfolio.available_balance, 9_000.0);
        assert_eq!(portfolio.positions.len(), 1);
        assert_eq!(portfolio.total_value, 9_000.0 + 1_000.0);
    }

    #[tokio::test]
    async fn order_book_brackets_the_last_price() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 200.0).await;

        let book = broker.order_book("SBER", 5).await.unwrap();
        assert!(book.bids[0].price < 200.0);
        assert!(book.asks[0].price > 200.0);
        assert_eq!(book.figi, "SBER");
    }

    #[tokio::test]
    async fn identity_matches_the_configured_account() {
        let broker = MockBroker::new("ACC-42".into(), 0.0);
        assert_eq!(broker.account_id(), "ACC-42");
        assert_eq!(broker.name(), "mock_ACC-42");
        assert_eq!(broker.broker_kind(), BrokerKind::Mock);
    }
}

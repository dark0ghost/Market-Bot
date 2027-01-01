//! Wall-clock timeouts on broker calls (plan 09, stage B): a hung broker must
//! not stall the tick forever. Every call wraps the inner one in
//! `tokio::time::timeout`; a timed-out call is an error, and the callers fail
//! closed — the broker stays the source of truth, so the next reconciliation
//! re-notices whatever the broker actually executed.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use async_trait::async_trait;

use mb_core::*;
/// Wrap an account's broker so every call is bounded by `timeout`.
///
/// Sync accessors (`name`, `broker_kind`, `account_id`) pass through, and the
/// trait's default methods (`liquidity`, `position`) dispatch through the
/// bounded calls above, so they inherit the bound for free.
pub struct TimedBroker {
    inner: Arc<dyn Broker>,
    timeout: Duration,
    /// Bot telemetry (plan 09, stage D): every bounded call lands here as
    /// `broker/<what>` with its latency and outcome.
    metrics: Option<Arc<mb_research::metrics::BotMetrics>>,
}

impl TimedBroker {
    pub fn new(inner: Arc<dyn Broker>, timeout: Duration) -> Self {
        Self {
            inner,
            timeout,
            metrics: None,
        }
    }

    /// Record every bounded call into the health-server metrics.
    pub fn with_metrics(mut self, metrics: Arc<mb_research::metrics::BotMetrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    async fn bounded<T, F>(&self, what: &str, call: F) -> Result<T>
    where
        F: std::future::Future<Output = Result<T>>,
    {
        let began = std::time::Instant::now();
        let outcome = tokio::time::timeout(self.timeout, call).await.map_err(|_| {
            anyhow!(
                "broker {} call `{}` timed out after {:?}",
                self.inner.name(),
                what,
                self.timeout
            )
        });
        if let Some(metrics) = &self.metrics {
            metrics.record_provider_call("broker", what, began.elapsed(), outcome.is_ok());
        }
        outcome?
    }
}

#[async_trait]
impl Broker for TimedBroker {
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
        self.bounded("candles", self.inner.candles(instrument, interval, days))
            .await
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        self.bounded("last_price", self.inner.last_price(instrument))
            .await
    }

    async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook> {
        self.bounded("order_book", self.inner.order_book(instrument, depth))
            .await
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        self.bounded("place_order", self.inner.place_order(request))
            .await
    }

    async fn place_stop_order(&self, request: StopOrderRequest) -> Result<OrderResponse> {
        self.bounded("place_stop_order", self.inner.place_stop_order(request))
            .await
    }

    async fn get_stop_orders(&self, instrument: Option<&str>) -> Result<Vec<StopOrderView>> {
        self.bounded("get_stop_orders", self.inner.get_stop_orders(instrument))
            .await
    }

    async fn cancel_stop_order(&self, stop_order_id: &str) -> Result<()> {
        self.bounded(
            "cancel_stop_order",
            self.inner.cancel_stop_order(stop_order_id),
        )
        .await
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        self.bounded("cancel_order", self.inner.cancel_order(order_id))
            .await
    }

    async fn get_orders(&self, instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        self.bounded("get_orders", self.inner.get_orders(instrument))
            .await
    }

    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        self.bounded("get_order_status", self.inner.get_order_status(order_id))
            .await
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        self.bounded("portfolio", self.inner.portfolio()).await
    }

    async fn balance(&self) -> Result<f64> {
        self.bounded("balance", self.inner.balance()).await
    }

    fn account_id(&self) -> &str {
        self.inner.account_id()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_broker::mock::MockBroker;

    /// A broker whose `balance` never answers: exactly what a hung T-Invest
    /// looks like from the outside.
    struct SleepyBalance {
        inner: MockBroker,
    }

    #[async_trait::async_trait]
    impl Broker for SleepyBalance {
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
            self.inner.cancel_order(order_id).await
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
            // A call that never answers: the timeout, not the broker, decides.
            tokio::time::sleep(Duration::from_secs(3600)).await;
            unreachable!("the sleep must be cancelled by the timeout first")
        }
        fn account_id(&self) -> &str {
            self.inner.account_id()
        }
    }

    #[tokio::test]
    async fn a_hung_balance_call_is_bounded() {
        let inner = MockBroker::new("test".to_string(), 1_000_000.0);
        let broker: Arc<dyn Broker> = Arc::new(SleepyBalance { inner });
        let timed = TimedBroker::new(broker, Duration::from_millis(50));

        let err = timed
            .balance()
            .await
            .expect_err("a hung call must be bounded");
        assert!(
            err.to_string().contains("timed out") && err.to_string().contains("`balance`"),
            "{err:#}"
        );
    }

    #[tokio::test]
    async fn fast_calls_pass_through_unharmed() {
        let inner = Arc::new(MockBroker::new("test".to_string(), 1_000_000.0));
        let timed = TimedBroker::new(inner as Arc<dyn Broker>, Duration::from_secs(10));
        let balance = tokio::time::timeout(Duration::from_secs(1), timed.balance())
            .await
            .expect("fast call is not disturbed by the decorator")
            .expect("mock balance");
        assert!(balance > 0.0);
    }

    /// Every bounded call is recorded into the health metrics with its
    /// outcome (plan 09, stage D).
    #[tokio::test]
    async fn every_bounded_call_lands_in_the_metrics() {
        use mb_research::metrics::BotMetrics;
        let mock = MockBroker::new("test".to_string(), 1_000_000.0);
        mock.set_price("SBER", 100.0).await;
        let metrics = Arc::new(BotMetrics::new());
        let broker: Arc<dyn Broker> = Arc::new(
            TimedBroker::new(Arc::new(mock), Duration::from_secs(1)).with_metrics(metrics.clone()),
        );
        broker.last_price("SBER").await.unwrap();
        broker.last_price("SBER").await.unwrap();

        let snap = metrics.snapshot();
        let price = snap
            .providers
            .iter()
            .find(|p| p.provider == "broker/last_price")
            .expect("calls recorded");
        assert_eq!(price.calls, 2);
        assert_eq!(price.errors, 0);
        assert_eq!(snap.ticks, 0, "ticks are counted by the trading loop");
    }
}

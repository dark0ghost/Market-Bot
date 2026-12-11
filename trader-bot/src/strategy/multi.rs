//! Several rule-based strategies vote; [`SignalAggregator`] picks the winner.
//!
//! Used by `strategy: "multi"`. Each sub-strategy analyses the instrument
//! independently and the aggregator turns their signals into one — or into none,
//! when the votes conflict.

use anyhow::Result;
use async_trait::async_trait;
use std::collections::HashMap;

use crate::core::*;
use crate::provider::signal_aggregator::SignalAggregator;

/// Consecutive errors before a sub-strategy is benched (spec: disable a
/// repeatedly failing strategy and redistribute its weight).
const MAX_CONSECUTIVE_ERRORS: u32 = 3;
/// Successful ticks before a benched strategy is given another chance.
const PROBE_EVERY_TICKS: u32 = 50;

pub struct MultiStrategy {
    strategies: Vec<Box<dyn Strategy>>,
    aggregator: SignalAggregator,
    /// Health bookkeeping per sub-strategy name. `Mutex` because `analyze`
    /// takes `&self`; the lock is held for a few statements, never an await.
    health: std::sync::Mutex<HashMap<String, StrategyHealth>>,
    /// Ticks since the last health probe; benched strategies get one call
    /// every `PROBE_EVERY_TICKS` to re-earn their place.
    ticks_since_probe: u32,
}

#[derive(Debug, Clone, Copy, Default)]
struct StrategyHealth {
    consecutive_errors: u32,
    /// Currently benched (disabled from voting).
    benched: bool,
    ticks_on_bench: u32,
}

impl MultiStrategy {
    pub fn new(strategies: Vec<Box<dyn Strategy>>, weights: HashMap<String, f64>) -> Self {
        let health = strategies
            .iter()
            .map(|s| (s.name().to_string(), StrategyHealth::default()))
            .collect();
        Self {
            strategies,
            aggregator: SignalAggregator::new(weights),
            health: std::sync::Mutex::new(health),
            ticks_since_probe: 0,
        }
    }

    /// The default voting set when the config lists no sub-strategies.
    pub fn default_set(
        interval_size: String,
        quantity_limit: u32,
        weights: HashMap<String, f64>,
    ) -> Self {
        Self::new(
            vec![
                Box::new(super::momentum::MomentumStrategy::new(
                    interval_size.clone(),
                    quantity_limit,
                )),
                Box::new(super::mean_reversion::MeanReversionStrategy::new(
                    interval_size.clone(),
                    quantity_limit,
                )),
                Box::new(super::interval::IntervalStrategy::new(
                    interval_size,
                    quantity_limit,
                )),
            ],
            weights,
        )
    }

    pub fn names(&self) -> Vec<&str> {
        self.strategies.iter().map(|s| s.name()).collect()
    }

    /// Names of sub-strategies currently benched for repeated failures.
    pub fn benched(&self) -> Vec<String> {
        self.health
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, h)| h.benched)
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// Manually adjust a sub-strategy's vote weight (spec: performance-based
    /// weight adjustment when configured — a caller with PnL/win-rate
    /// feedback feeds deltas here; positive raises, negative lowers).
    /// Returns the new weight.
    pub fn adjust_weight(&mut self, name: &str, delta: f64) -> f64 {
        let current = self.aggregator.weights.get(name).copied().unwrap_or(1.0);
        let next = (current + delta).max(0.0);
        self.aggregator.weights.insert(name.to_string(), next);
        next
    }

    /// Record a sub-strategy result. Repeated errors bench the strategy (its
    /// signals stop being collected, so its weight is effectively
    /// redistributed across the rest).
    fn record_result(&self, name: &str, ok: bool) {
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        let Some(h) = health.get_mut(name) else {
            return;
        };
        if ok {
            h.consecutive_errors = 0;
            return;
        }
        h.consecutive_errors += 1;
        if h.consecutive_errors >= MAX_CONSECUTIVE_ERRORS && !h.benched {
            log::warn!(
                "MultiStrategy: `{name}` failed {} ticks in a row — benched, weight redistributed",
                h.consecutive_errors
            );
            h.benched = true;
            h.ticks_on_bench = 0;
        }
    }

    /// Probe benched strategies periodically so a recovered one comes back.
    fn maybe_probe_benched(&mut self) {
        self.ticks_since_probe += 1;
        if self.ticks_since_probe < PROBE_EVERY_TICKS {
            return;
        }
        self.ticks_since_probe = 0;
        let mut health = self.health.lock().unwrap_or_else(|e| e.into_inner());
        for h in health.values_mut() {
            if h.benched {
                h.ticks_on_bench += 1;
                if h.ticks_on_bench >= 1 {
                    log::info!("MultiStrategy: probing a benched strategy");
                    h.benched = false;
                    h.consecutive_errors = 0;
                }
            }
        }
    }
}

#[async_trait]
impl Strategy for MultiStrategy {
    fn name(&self) -> &str {
        "multi"
    }

    fn kind(&self) -> StrategyKind {
        StrategyKind::Multi
    }

    async fn on_start(&mut self, broker: &dyn Broker) -> Result<()> {
        for s in &mut self.strategies {
            s.on_start(broker).await?;
        }
        log::info!("MultiStrategy: voting with {:?}", self.names());
        Ok(())
    }

    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
        let mut signals = Vec::new();
        for strategy in &self.strategies {
            // A benched strategy stays out of the vote until it is probed —
            // its weight is effectively redistributed across the rest.
            {
                let health = self.health.lock().unwrap_or_else(|e| e.into_inner());
                if health.get(strategy.name()).is_some_and(|h| h.benched) {
                    continue;
                }
            }
            match strategy.analyze(broker, instrument).await {
                Ok(mut s) => {
                    self.record_result(strategy.name(), true);
                    signals.append(&mut s);
                }
                // One strategy failing must not silence the others.
                Err(e) => {
                    self.record_result(strategy.name(), false);
                    log::warn!(
                        "MultiStrategy: {} failed on {instrument}: {e}",
                        strategy.name()
                    );
                }
            }
        }
        if signals.is_empty() {
            return Ok(Vec::new());
        }
        // ponytail: neutral regime here — `Strategy::analyze` gets no regime, and the
        // caller cannot re-aggregate an already-aggregated signal.
        Ok(self
            .aggregator
            .aggregate(&signals, MarketRegime::Ranging)
            .into_iter()
            .collect())
    }

    async fn on_tick(&mut self, broker: &dyn Broker) -> Result<()> {
        self.maybe_probe_benched();
        for s in &mut self.strategies {
            s.on_tick(broker).await?;
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.strategies.is_empty() {
            anyhow::bail!("multi strategy needs at least one sub-strategy");
        }
        for s in &self.strategies {
            s.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::broker::MockBroker;
    use std::collections::HashMap;

    fn candles(closes: &[f64]) -> Vec<Candle> {
        closes
            .iter()
            .enumerate()
            .map(|(i, &c)| Candle {
                open: c,
                high: c,
                low: c,
                close: c,
                volume: 1.0,
                time: chrono::Utc::now() - chrono::Duration::minutes(i as i64),
                ticker: "SBER".into(),
            })
            .collect()
    }

    async fn broker_with(closes: Vec<f64>) -> MockBroker {
        let b = MockBroker::new("A".into(), 1_000_000.0);
        b.set_candles("SBER", candles(&closes)).await;
        b.set_price("SBER", *closes.last().unwrap()).await;
        b
    }

    #[tokio::test]
    async fn votes_with_a_single_winner_when_all_agree() {
        // Steady uptrend: momentum buys, interval/mr mostly abstain.
        let closes: Vec<f64> = (0..120).map(|i| 100.0 + i as f64 * 0.5).collect();
        let broker = broker_with(closes).await;
        let multi = MultiStrategy::default_set("5m".into(), 10, HashMap::new());
        let signals = multi.analyze(&broker, "SBER").await.unwrap();
        assert!(signals.len() <= 1, "aggregator emits at most one signal");
        if let Some(s) = signals.first() {
            assert_eq!(s.source, "aggregator");
            assert!(s.confidence > 0.0 && s.confidence <= 1.0);
        }
    }

    #[tokio::test]
    async fn empty_candles_yield_no_signals() {
        let broker = MockBroker::new("A".into(), 1_000.0);
        let multi = MultiStrategy::default_set("5m".into(), 10, HashMap::new());
        assert!(multi.analyze(&broker, "SBER").await.unwrap().is_empty());
    }

    #[test]
    fn names_and_validate() {
        let multi = MultiStrategy::default_set("5m".into(), 10, HashMap::new());
        assert_eq!(
            multi.names(),
            vec!["momentum", "mean_reversion", "interval"]
        );
        assert!(multi.validate().is_ok());
        assert_eq!(multi.kind(), StrategyKind::Multi);
    }

    #[test]
    fn empty_set_is_invalid() {
        let multi = MultiStrategy::new(vec![], HashMap::new());
        assert!(multi.validate().is_err());
    }

    /// A sub-strategy whose behavior the test controls: errors on demand.
    struct SwitchableStrategy {
        fail: std::sync::atomic::AtomicBool,
    }

    impl SwitchableStrategy {
        fn failing() -> Box<Self> {
            Box::new(SwitchableStrategy {
                fail: std::sync::atomic::AtomicBool::new(true),
            })
        }
    }

    #[async_trait]
    impl Strategy for SwitchableStrategy {
        fn name(&self) -> &str {
            "failing"
        }

        fn kind(&self) -> StrategyKind {
            StrategyKind::Momentum
        }

        async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
            Ok(())
        }

        async fn analyze(&self, _broker: &dyn Broker, _instrument: &str) -> Result<Vec<Signal>> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("boom");
            }
            Ok(Vec::new())
        }

        async fn on_tick(&mut self, _broker: &dyn Broker) -> Result<()> {
            Ok(())
        }

        fn validate(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn failing_strategy_is_benched_after_repeated_errors() {
        use crate::broker::MockBroker;

        let broker = MockBroker::new("A".into(), 1_000_000.0);
        broker.set_price("SBER", 100.0).await;
        let failing = SwitchableStrategy::failing();
        let multi = MultiStrategy::new(vec![failing], HashMap::new());
        assert!(multi.benched().is_empty());

        // MAX_CONSECUTIVE_ERRORS failures bench the strategy.
        for _ in 0..crate::strategy::multi::MAX_CONSECUTIVE_ERRORS {
            multi.analyze(&broker, "SBER").await.unwrap();
        }
        assert_eq!(multi.benched(), vec!["failing".to_string()]);
    }

    /// Same as [`SwitchableStrategy`] but the switch lives in an `Arc`, so the
    /// test can flip it while the strategy is owned by the multi.
    struct SharedSwitchable {
        fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait]
    impl Strategy for SharedSwitchable {
        fn name(&self) -> &str {
            "failing"
        }

        fn kind(&self) -> StrategyKind {
            StrategyKind::Momentum
        }

        async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
            Ok(())
        }

        async fn analyze(&self, _broker: &dyn Broker, _instrument: &str) -> Result<Vec<Signal>> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                anyhow::bail!("boom");
            }
            Ok(Vec::new())
        }

        async fn on_tick(&mut self, _broker: &dyn Broker) -> Result<()> {
            Ok(())
        }

        fn validate(&self) -> Result<()> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn benched_strategy_recovers_on_probe() {
        use crate::broker::MockBroker;
        use std::sync::Arc;

        let broker = MockBroker::new("A".into(), 1_000_000.0);
        broker.set_price("SBER", 100.0).await;
        let failing_flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failing = Box::new(SharedSwitchable {
            fail: failing_flag.clone(),
        });
        let mut multi = MultiStrategy::new(vec![failing], HashMap::new());
        for _ in 0..crate::strategy::multi::MAX_CONSECUTIVE_ERRORS {
            multi.analyze(&broker, "SBER").await.unwrap();
        }
        assert_eq!(multi.benched(), vec!["failing".to_string()]);

        // The strategy is fixed now; the probe cycle lets it back in.
        // `set_fail` goes through the same `Arc` the strategy itself holds —
        // the switchable flag is an `AtomicBool`, shared via a clone.
        failing_flag.store(false, std::sync::atomic::Ordering::SeqCst);
        for _ in 0..crate::strategy::multi::PROBE_EVERY_TICKS + 1 {
            multi.on_tick(&broker).await.unwrap();
        }
        assert!(multi.benched().is_empty(), "recovered strategy returns");
    }

    #[test]
    fn adjust_weight_changes_the_vote_weight() {
        let mut multi = MultiStrategy::new(vec![SwitchableStrategy::failing()], HashMap::new());
        let w = multi.adjust_weight("failing", -0.3);
        assert!((w - 0.7).abs() < 1e-9, "1.0 - 0.3 = 0.7, got {w}");
        // Floor at zero.
        let floor = multi.adjust_weight("failing", -10.0);
        assert_eq!(floor, 0.0);
    }
}

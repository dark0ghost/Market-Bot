//! Several rule-based strategies vote; [`SignalAggregator`] picks the winner.
//!
//! Used by `strategy: "multi"`. Each sub-strategy analyses the instrument
//! independently and the aggregator turns their signals into one — or into none,
//! when the votes conflict.

use anyhow::Result;
use async_trait::async_trait;

use crate::core::*;
use crate::provider::signal_aggregator::SignalAggregator;

pub struct MultiStrategy {
    strategies: Vec<Box<dyn Strategy>>,
    aggregator: SignalAggregator,
}

impl MultiStrategy {
    pub fn new(
        strategies: Vec<Box<dyn Strategy>>,
        weights: std::collections::HashMap<String, f64>,
    ) -> Self {
        Self {
            strategies,
            aggregator: SignalAggregator::new(weights),
        }
    }

    /// The default voting set when the config lists no sub-strategies.
    pub fn default_set(
        interval_size: String,
        quantity_limit: u32,
        weights: std::collections::HashMap<String, f64>,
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
            match strategy.analyze(broker, instrument).await {
                Ok(mut s) => signals.append(&mut s),
                // One strategy failing must not silence the others.
                Err(e) => log::warn!(
                    "MultiStrategy: {} failed on {instrument}: {e}",
                    strategy.name()
                ),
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
}

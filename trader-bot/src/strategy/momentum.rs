use anyhow::Result;
use async_trait::async_trait;

use crate::core::*;

/// Bars of history requested per analysis (trend SMA(50) + ROC warm-up).
const BARS: u32 = 100;

/// Momentum strategy: trades with the trend.
///
/// Uses the Rate-of-Change (ROC) over a lookback window as the momentum
/// signal and a simple SMA as the trend filter:
/// - **Buy** when price is above the trend SMA and ROC is positive (strong
///   upward momentum).
/// - **Sell** when price is below the trend SMA and ROC is negative (strong
///   downward momentum).
pub struct MomentumStrategy {
    /// ROC lookback in bars (default 10).
    momentum_period: usize,
    /// Trend-filter SMA period (default 50).
    trend_period: usize,
    /// Bar interval used to fetch candles.
    interval_size: String,
    quantity_limit: u32,
}

impl MomentumStrategy {
    pub fn new(interval_size: String, quantity_limit: u32) -> Self {
        MomentumStrategy {
            momentum_period: 10,
            trend_period: 50,
            interval_size,
            quantity_limit,
        }
    }

    /// Configured bar size; unrecognised labels fall back to 5-minute bars.
    fn candle_interval(&self) -> CandleInterval {
        CandleInterval::parse(&self.interval_size).unwrap_or(CandleInterval::Min5)
    }

    /// Rate of change over the lookback: (current - old) / old.
    fn roc(closes: &[f64], period: usize) -> Option<f64> {
        if closes.len() <= period {
            return None;
        }
        let old = closes[closes.len() - 1 - period];
        if old == 0.0 {
            return None;
        }
        Some((closes[closes.len() - 1] - old) / old)
    }

    /// Simple moving average over the last `period` closes.
    fn sma(closes: &[f64], period: usize) -> Option<f64> {
        if closes.len() < period {
            return None;
        }
        let window = &closes[closes.len() - period..];
        Some(window.iter().sum::<f64>() / window.len() as f64)
    }
}

#[async_trait]
impl Strategy for MomentumStrategy {
    fn name(&self) -> &str {
        "momentum"
    }

    fn kind(&self) -> StrategyKind {
        StrategyKind::Momentum
    }

    async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
        log::info!(
            "MomentumStrategy: starting with interval={}, quantity_limit={}",
            self.interval_size,
            self.quantity_limit
        );
        Ok(())
    }

    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
        let interval = self.candle_interval();
        // bars → calendar days: the broker takes a day window, not a bar count.
        let candles = broker
            .candles(instrument, interval, interval.days_for_bars(BARS))
            .await?;
        if candles.len() < self.trend_period + 1 {
            log::debug!(
                "MomentumStrategy: not enough candles for {} (got {})",
                instrument,
                candles.len()
            );
            return Ok(Vec::new());
        }

        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let price = closes[closes.len() - 1];
        let trend = Self::sma(&closes, self.trend_period);
        let roc = Self::roc(&closes, self.momentum_period);

        let mut metadata = std::collections::HashMap::new();
        metadata.insert("interval".to_string(), interval.as_str().to_string());
        metadata.insert(
            "quantity_limit".to_string(),
            self.quantity_limit.to_string(),
        );
        if let Some(t) = trend {
            metadata.insert("trend_sma".to_string(), format!("{:.2}", t));
        }
        if let Some(r) = roc {
            metadata.insert("roc".to_string(), format!("{:.4}", r));
        }

        let mut signals = Vec::new();

        match (trend, roc) {
            // Uptrend + positive momentum → buy.
            (Some(sma), Some(r)) if price > sma && r > 0.0 => {
                signals.push(Signal {
                    ticker: instrument.to_string(),
                    timestamp: chrono::Utc::now(),
                    action: OrderAction::Buy,
                    confidence: 0.7,
                    price,
                    source: "momentum".to_string(),
                    metadata,
                });
            }
            // Downtrend + negative momentum → sell.
            (Some(sma), Some(r)) if price < sma && r < 0.0 => {
                signals.push(Signal {
                    ticker: instrument.to_string(),
                    timestamp: chrono::Utc::now(),
                    action: OrderAction::Sell,
                    confidence: 0.7,
                    price,
                    source: "momentum".to_string(),
                    metadata,
                });
            }
            _ => {}
        }

        Ok(signals)
    }

    async fn on_tick(&mut self, _broker: &dyn Broker) -> Result<()> {
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.quantity_limit == 0 {
            anyhow::bail!("quantity_limit must be greater than 0");
        }
        if self.interval_size.trim().is_empty() {
            anyhow::bail!("interval_size must not be empty");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candles_from_closes(closes: &[f64]) -> Vec<Candle> {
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
                ticker: "TEST".to_string(),
            })
            .collect()
    }

    #[test]
    fn test_roc_positive_and_negative() {
        let rising: Vec<f64> = (0..15).map(|i| 100.0 + i as f64).collect();
        assert!(MomentumStrategy::roc(&rising, 10).unwrap() > 0.0);

        let falling: Vec<f64> = (0..15).map(|i| 200.0 - i as f64).collect();
        assert!(MomentumStrategy::roc(&falling, 10).unwrap() < 0.0);
    }

    #[test]
    fn test_sma_window() {
        let closes = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(MomentumStrategy::sma(&closes, 3), Some(4.0));
        assert_eq!(MomentumStrategy::sma(&closes, 10), None);
    }

    #[test]
    fn test_validate() {
        assert!(
            MomentumStrategy::new("5m".to_string(), 10)
                .validate()
                .is_ok()
        );
        assert!(
            MomentumStrategy::new("5m".to_string(), 0)
                .validate()
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_analyze_emits_buy_on_uptrend() {
        use crate::broker::mock::MockBroker;

        // Strong persistent uptrend: price above SMA50, ROC positive.
        let closes: Vec<f64> = (0..80).map(|i| 100.0 + i as f64).collect();
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let strategy = MomentumStrategy::new("5m".to_string(), 10);
        let signals = strategy.analyze(&broker, "TEST").await.unwrap();

        assert!(signals.iter().any(|s| s.action == OrderAction::Buy));
    }

    #[tokio::test]
    async fn test_analyze_returns_empty_on_not_enough_data() {
        use crate::broker::mock::MockBroker;

        let closes = vec![100.0, 101.0, 102.0];
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let strategy = MomentumStrategy::new("5m".to_string(), 10);
        let signals = strategy.analyze(&broker, "TEST").await.unwrap();
        assert!(signals.is_empty());
    }

    #[tokio::test]
    async fn test_analyze_emits_sell_on_downtrend() {
        use crate::broker::mock::MockBroker;

        // Mirror of the Buy case: price below SMA50, ROC negative.
        let closes: Vec<f64> = (0..80).map(|i| 200.0 - i as f64).collect();
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let signals = MomentumStrategy::new("5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();

        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].action, OrderAction::Sell);
        assert!(signals[0].price > 0.0);
    }

    #[tokio::test]
    async fn test_flat_market_yields_no_signal() {
        use crate::broker::mock::MockBroker;

        // Constant price: ROC is exactly 0, so neither branch fires.
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&vec![100.0; 80]))
            .await;
        let signals = MomentumStrategy::new("5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert!(signals.is_empty());
    }

    #[tokio::test]
    async fn test_repeated_analysis_is_stable() {
        use crate::broker::mock::MockBroker;

        // Same candles twice → same verdict; the strategy keeps no state between
        // calls, so a re-run must not flip or duplicate the signal.
        let closes: Vec<f64> = (0..80).map(|i| 100.0 + i as f64).collect();
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let strategy = MomentumStrategy::new("5m".to_string(), 10);
        let first = strategy.analyze(&broker, "TEST").await.unwrap();
        let second = strategy.analyze(&broker, "TEST").await.unwrap();
        assert_eq!(first.len(), second.len());
        assert_eq!(first[0].action, second[0].action);
        assert_eq!(first[0].confidence, second[0].confidence);
    }

    #[test]
    fn test_monthly_interval_is_not_read_as_minutes() {
        // Regression: `"1M".to_lowercase()` == "1m" turned a month into a minute.
        let s = MomentumStrategy::new("1M".to_string(), 10);
        assert_eq!(s.candle_interval(), CandleInterval::Month1);
        assert_eq!(
            MomentumStrategy::new("1m".to_string(), 10).candle_interval(),
            CandleInterval::Min1
        );
    }
}

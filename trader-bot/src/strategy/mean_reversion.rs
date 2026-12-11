use anyhow::Result;
use async_trait::async_trait;
use ta::Next;
use ta::indicators::BollingerBands;

use crate::core::*;

/// Bars of history requested per analysis (Bollinger(20) + slack).
const BARS: u32 = 100;

/// Mean-reversion strategy: trades the return to the mean using Bollinger
/// Bands.
///
/// - **Buy** when price closes below the lower band (oversold).
/// - **Sell** when price closes above the upper band (overbought).
///
/// The middle band (SMA) acts as the "mean" the price reverts toward.
pub struct MeanReversionStrategy {
    /// Bollinger period (default 20).
    bb_period: usize,
    /// Bollinger standard-deviation multiple (default 2.0).
    bb_std_dev: f64,
    interval_size: String,
    quantity_limit: u32,
}

impl MeanReversionStrategy {
    pub fn new(interval_size: String, quantity_limit: u32) -> Self {
        MeanReversionStrategy {
            bb_period: 20,
            bb_std_dev: 2.0,
            interval_size,
            quantity_limit,
        }
    }

    /// Configured bar size; unrecognised labels fall back to 5-minute bars.
    fn candle_interval(&self) -> CandleInterval {
        CandleInterval::parse(&self.interval_size).unwrap_or(CandleInterval::Min5)
    }

    /// Latest Bollinger values (upper/average/lower) over the close series.
    fn bollinger(closes: &[f64], period: usize, std_dev: f64) -> Option<BollingerOutput> {
        if closes.len() < period {
            return None;
        }
        let mut bb = BollingerBands::new(period, std_dev).ok()?;
        let mut out = BollingerOutput {
            upper: 0.0,
            middle: 0.0,
            lower: 0.0,
        };
        for &price in closes {
            let v = bb.next(price);
            out.upper = v.upper;
            out.middle = v.average;
            out.lower = v.lower;
        }
        Some(out)
    }
}

/// Latest Bollinger band values.
struct BollingerOutput {
    upper: f64,
    middle: f64,
    lower: f64,
}

#[async_trait]
impl Strategy for MeanReversionStrategy {
    fn name(&self) -> &str {
        "mean_reversion"
    }

    fn kind(&self) -> StrategyKind {
        StrategyKind::MeanReversion
    }

    async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
        log::info!(
            "MeanReversionStrategy: starting with interval={}, quantity_limit={}",
            self.interval_size,
            self.quantity_limit
        );
        Ok(())
    }

    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
        let interval = self.candle_interval();
        let candles = broker
            .candles(instrument, interval, interval.days_for_bars(BARS))
            .await?;
        if candles.len() < self.bb_period {
            log::debug!(
                "MeanReversionStrategy: not enough candles for {} (got {})",
                instrument,
                candles.len()
            );
            return Ok(Vec::new());
        }

        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let price = closes[closes.len() - 1];
        let Some(bb) = Self::bollinger(&closes, self.bb_period, self.bb_std_dev) else {
            return Ok(Vec::new());
        };

        let mut metadata = std::collections::HashMap::new();
        metadata.insert("interval".to_string(), interval.as_str().to_string());
        metadata.insert(
            "quantity_limit".to_string(),
            self.quantity_limit.to_string(),
        );
        metadata.insert("bb_upper".to_string(), format!("{:.2}", bb.upper));
        metadata.insert("bb_lower".to_string(), format!("{:.2}", bb.lower));
        metadata.insert("bb_middle".to_string(), format!("{:.2}", bb.middle));

        let mut signals = Vec::new();

        // Buy: oversold below the lower band.
        if price < bb.lower {
            signals.push(Signal {
                ticker: instrument.to_string(),
                timestamp: chrono::Utc::now(),
                action: OrderAction::Buy,
                confidence: 0.7,
                price,
                source: "mean_reversion".to_string(),
                metadata: metadata.clone(),
            });
        }
        // Sell: overbought above the upper band.
        if price > bb.upper {
            signals.push(Signal {
                ticker: instrument.to_string(),
                timestamp: chrono::Utc::now(),
                action: OrderAction::Sell,
                confidence: 0.7,
                price,
                source: "mean_reversion".to_string(),
                metadata,
            });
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
        if self.bb_period < 2 {
            anyhow::bail!("bb_period must be at least 2");
        }
        if self.bb_std_dev <= 0.0 {
            anyhow::bail!("bb_std_dev must be positive");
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
    fn test_bollinger_bands_are_ordered() {
        // Flat series → bands collapse onto the mean (zero volatility).
        let flat = vec![100.0; 30];
        let bb = MeanReversionStrategy::bollinger(&flat, 20, 2.0).unwrap();
        assert!((bb.upper - 100.0).abs() < 1e-2);
        assert!((bb.middle - 100.0).abs() < 1e-2);
        assert!((bb.lower - 100.0).abs() < 1e-2);

        // Volatile series → bands expand around the mean.
        let volatile: Vec<f64> = (0..30).map(|i| 100.0 + (i as f64 % 5.0) * 10.0).collect();
        let bb = MeanReversionStrategy::bollinger(&volatile, 20, 2.0).unwrap();
        assert!(bb.lower < bb.middle);
        assert!(bb.middle < bb.upper);
    }

    #[test]
    fn test_bollinger_requires_enough_data() {
        let closes = vec![100.0, 101.0];
        assert!(MeanReversionStrategy::bollinger(&closes, 20, 2.0).is_none());
    }

    #[test]
    fn test_validate() {
        assert!(
            MeanReversionStrategy::new("5m".to_string(), 10)
                .validate()
                .is_ok()
        );
        assert!(
            MeanReversionStrategy::new("5m".to_string(), 0)
                .validate()
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_analyze_emits_buy_when_price_below_lower_band() {
        use crate::broker::mock::MockBroker;

        // Stable series with a sudden sharp drop → price pierces the lower band.
        let mut closes: Vec<f64> = vec![100.0; 30];
        closes[29] = 50.0;
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let strategy = MeanReversionStrategy::new("5m".to_string(), 10);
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
        let strategy = MeanReversionStrategy::new("5m".to_string(), 10);
        let signals = strategy.analyze(&broker, "TEST").await.unwrap();
        assert!(signals.is_empty());
    }
}

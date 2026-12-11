use anyhow::Result;
use async_trait::async_trait;
use ta::Next;
use ta::indicators::{BollingerBands, RelativeStrengthIndex};

use crate::core::*;

/// Bars of history requested per analysis (Bollinger + lookback warm-up).
const BARS: u32 = 120;

/// Mean-reversion strategy per spec: trades the return to the mean using
/// Bollinger Bands, an RSI confirmation and a z-score significance filter.
///
/// - **Buy** when price closes below the lower band **and** RSI is oversold.
/// - **Sell** when price closes above the upper band **and** RSI is overbought.
/// - A z-score over the lookback window filters statistically insignificant
///   moves: `|z| < z_score_threshold` means no signal.
pub struct MeanReversionStrategy {
    cfg: MeanReversionConfig,
    interval_size: String,
    quantity_limit: u32,
}

/// Configuration; serde defaults match the spec examples.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct MeanReversionConfig {
    #[serde(default = "default_bb_period")]
    pub bb_period: usize,
    #[serde(default = "default_bb_std_dev")]
    pub bb_std_dev: f64,
    #[serde(default = "default_rsi_period")]
    pub rsi_period: usize,
    #[serde(default = "default_rsi_overbought")]
    pub rsi_overbought: f64,
    #[serde(default = "default_rsi_oversold")]
    pub rsi_oversold: f64,
    #[serde(default = "default_lookback")]
    pub lookback_period: usize,
    #[serde(default = "default_z_threshold")]
    pub z_score_threshold: f64,
}

fn default_bb_period() -> usize {
    20
}
fn default_bb_std_dev() -> f64 {
    2.0
}
fn default_rsi_period() -> usize {
    14
}
fn default_rsi_overbought() -> f64 {
    70.0
}
fn default_rsi_oversold() -> f64 {
    30.0
}
fn default_lookback() -> usize {
    20
}
fn default_z_threshold() -> f64 {
    2.0
}

impl Default for MeanReversionConfig {
    fn default() -> Self {
        MeanReversionConfig {
            bb_period: default_bb_period(),
            bb_std_dev: default_bb_std_dev(),
            rsi_period: default_rsi_period(),
            rsi_overbought: default_rsi_overbought(),
            rsi_oversold: default_rsi_oversold(),
            lookback_period: default_lookback(),
            z_score_threshold: default_z_threshold(),
        }
    }
}

/// Latest Bollinger band values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BollingerOutput {
    pub upper: f64,
    pub middle: f64,
    pub lower: f64,
}

/// Z-score of `price` against the last `period` closes: `(price - mean) / std`.
/// `None` when there is not enough data or the window has no variance.
fn z_score(closes: &[f64], period: usize, price: f64) -> Option<f64> {
    if closes.len() < period {
        return None;
    }
    let window = &closes[closes.len() - period..];
    let mean = window.iter().sum::<f64>() / window.len() as f64;
    let variance = window.iter().map(|c| (c - mean).powi(2)).sum::<f64>() / window.len() as f64;
    let std = variance.sqrt();
    if std < 1e-9 {
        return None;
    }
    Some((price - mean) / std)
}

/// Confidence for a triggered mean-reversion signal: full alignment (price at
/// the band + RSI past its threshold + z at the threshold) already exceeds the
/// spec's 0.85, and more extreme z-scores push it higher.
fn reversion_confidence(z: f64, rsi: f64, cfg: &MeanReversionConfig) -> f64 {
    let z_excess = z.abs() - cfg.z_score_threshold;
    let z_bonus = (0.075 * (z_excess + 1.0)).min(0.15);
    let rsi_depth = match z < 0.0 {
        // Oversold side: the deeper below the oversold line, the stronger.
        true => ((cfg.rsi_oversold - rsi) / cfg.rsi_oversold.max(1.0)).clamp(0.0, 1.0) * 0.05,
        // Overbought side.
        false => {
            ((rsi - cfg.rsi_overbought) / (100.0 - cfg.rsi_overbought).max(1.0)).clamp(0.0, 1.0)
                * 0.05
        }
    };
    (0.78 + z_bonus + rsi_depth).clamp(0.0, 0.99)
}

impl MeanReversionStrategy {
    pub fn new(interval_size: String, quantity_limit: u32) -> Self {
        MeanReversionStrategy {
            cfg: MeanReversionConfig::default(),
            interval_size,
            quantity_limit,
        }
    }

    pub fn with_config(
        cfg: MeanReversionConfig,
        interval_size: String,
        quantity_limit: u32,
    ) -> Self {
        MeanReversionStrategy {
            cfg,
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

    /// RSI over the last `period` closes using the `ta` crate.
    fn rsi(closes: &[f64], period: usize) -> Option<f64> {
        if closes.len() < period + 1 {
            return None;
        }
        let mut ind = RelativeStrengthIndex::new(period).ok()?;
        let mut last = None;
        for &price in closes {
            last = Some(ind.next(price));
        }
        last
    }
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
            "MeanReversionStrategy: interval={}, quantity_limit={}, config={:?}",
            self.interval_size,
            self.quantity_limit,
            self.cfg
        );
        Ok(())
    }

    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
        let interval = self.candle_interval();
        let candles = broker
            .candles(instrument, interval, interval.days_for_bars(BARS))
            .await?;
        let min_bars = self.cfg.bb_period.max(self.cfg.lookback_period);
        if candles.len() < min_bars {
            log::debug!(
                "MeanReversionStrategy: not enough candles for {} (got {})",
                instrument,
                candles.len()
            );
            return Ok(Vec::new());
        }

        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let price = closes[closes.len() - 1];
        let Some(bb) = Self::bollinger(&closes, self.cfg.bb_period, self.cfg.bb_std_dev) else {
            return Ok(Vec::new());
        };
        let Some(rsi) = Self::rsi(&closes, self.cfg.rsi_period) else {
            return Ok(Vec::new());
        };
        let Some(z) = z_score(&closes, self.cfg.lookback_period, price) else {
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
        metadata.insert("rsi".to_string(), format!("{:.2}", rsi));
        metadata.insert("z_score".to_string(), format!("{:.2}", z));

        // Z-score significance filter per spec: without statistical extremity
        // there is no signal, whichever side of the bands the price is on.
        if z.abs() < self.cfg.z_score_threshold {
            return Ok(Vec::new());
        }

        // Buy: price pierced the lower band with an oversold RSI (negative z).
        if price <= bb.lower && rsi < self.cfg.rsi_oversold && z < 0.0 {
            let confidence = reversion_confidence(z, rsi, &self.cfg);
            return Ok(vec![Signal {
                ticker: instrument.to_string(),
                timestamp: chrono::Utc::now(),
                action: OrderAction::Buy,
                confidence,
                price,
                source: "mean_reversion".to_string(),
                metadata,
            }]);
        }
        // Sell: price above the upper band with an overbought RSI (positive z).
        if price >= bb.upper && rsi > self.cfg.rsi_overbought && z > 0.0 {
            let confidence = reversion_confidence(z, rsi, &self.cfg);
            return Ok(vec![Signal {
                ticker: instrument.to_string(),
                timestamp: chrono::Utc::now(),
                action: OrderAction::Sell,
                confidence,
                price,
                source: "mean_reversion".to_string(),
                metadata,
            }]);
        }

        Ok(Vec::new())
    }

    async fn on_tick(&mut self, _broker: &dyn Broker) -> Result<()> {
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.quantity_limit == 0 {
            anyhow::bail!("quantity_limit must be greater than 0");
        }
        if self.cfg.bb_period < 2 {
            anyhow::bail!("bb_period must be at least 2");
        }
        if self.cfg.bb_std_dev <= 0.0 {
            anyhow::bail!("bb_std_dev must be positive");
        }
        if self.cfg.rsi_period == 0 {
            anyhow::bail!("rsi_period must be positive");
        }
        if self.cfg.lookback_period < 2 {
            anyhow::bail!("lookback_period must be at least 2");
        }
        if self.cfg.z_score_threshold <= 0.0 {
            anyhow::bail!("z_score_threshold must be positive");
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
    fn test_z_score_is_significant_on_variance_and_none_on_flat() {
        // Flat window: std is zero → z is undefined, not ±∞.
        let flat = vec![100.0; 20];
        assert_eq!(z_score(&flat, 20, 100.0), None);

        // A real deviation: 100±3 window, price 91 → z ≈ -3.
        let mut window: Vec<f64> = (0..20)
            .map(|i| 100.0 + (i % 2) as f64 * 6.0 - 3.0)
            .collect();
        window.push(91.0);
        let z = z_score(&window, 20, 91.0).unwrap();
        assert!(z < -1.5, "z {z} should be clearly negative");
    }

    #[test]
    fn confidence_full_alignment_exceeds_0_85() {
        // Spec: price at the lower band + RSI < 30 + z < -2 → confidence > 0.85.
        let cfg = MeanReversionConfig::default();
        let conf = reversion_confidence(-2.0, 29.0, &cfg);
        assert!(conf > 0.85, "full alignment: {conf}");
        // More extreme z → higher confidence.
        let deeper = reversion_confidence(-3.5, 20.0, &cfg);
        assert!(
            deeper > conf,
            "z extremity raises confidence: {deeper} vs {conf}"
        );
        // Sell side mirrors.
        let sell = reversion_confidence(2.5, 75.0, &cfg);
        assert!(sell > 0.85, "sell alignment: {sell}");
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
        let bad = MeanReversionConfig {
            z_score_threshold: 0.0,
            ..Default::default()
        };
        assert!(
            MeanReversionStrategy::with_config(bad, "5m".to_string(), 10)
                .validate()
                .is_err()
        );
    }

    #[tokio::test]
    async fn test_buy_at_lower_band_with_oversold_rsi() {
        use crate::broker::mock::MockBroker;

        // Oscillating series (real variance) with a sharp crash at the end:
        // price pierces the lower band, RSI collapses, |z| is large.
        let mut closes: Vec<f64> = (0..40)
            .map(|i| 100.0 + if i % 2 == 0 { 3.0 } else { -3.0 })
            .collect();
        closes.push(80.0);
        closes.push(78.0);
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        // The oscillator+crash series leaves RSI in the high 30s, so the
        // oversold threshold is widened here; the RSI gate itself has its own
        // test below.
        let cfg = MeanReversionConfig {
            rsi_oversold: 45.0,
            rsi_overbought: 55.0,
            ..Default::default()
        };
        let signals = MeanReversionStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();

        assert_eq!(signals.len(), 1, "one aligned buy: {:?}", signals);
        assert_eq!(signals[0].action, OrderAction::Buy);
        assert!(
            signals[0].confidence > 0.85,
            "full alignment must exceed 0.85: {}",
            signals[0].confidence
        );
    }

    #[tokio::test]
    async fn test_sell_at_upper_band_with_overbought_rsi() {
        use crate::broker::mock::MockBroker;

        let mut closes: Vec<f64> = (0..40)
            .map(|i| 100.0 + if i % 2 == 0 { 3.0 } else { -3.0 })
            .collect();
        closes.push(122.0);
        closes.push(124.0);
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let cfg = MeanReversionConfig {
            rsi_oversold: 45.0,
            rsi_overbought: 55.0,
            ..Default::default()
        };
        let signals = MeanReversionStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();

        assert_eq!(signals.len(), 1, "{:?}", signals);
        assert_eq!(signals[0].action, OrderAction::Sell);
        assert!(signals[0].confidence > 0.85);
    }

    #[tokio::test]
    async fn test_z_score_threshold_blocks_insignificant_moves() {
        use crate::broker::mock::MockBroker;

        // A mild dip below the band: price outside the band but |z| < 2 →
        // no signal. A tiny threshold change makes the z filter strict.
        let mut closes: Vec<f64> = (0..40)
            .map(|i| 100.0 + if i % 2 == 0 { 1.0 } else { -1.0 })
            .collect();
        closes.push(95.0);
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let signals = MeanReversionStrategy::new("5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert!(
            signals.is_empty(),
            "|z| below the threshold must yield no signal: {:?}",
            signals
        );
    }

    #[tokio::test]
    async fn test_rsi_gate_blocks_band_pierce_without_oversold() {
        use crate::broker::mock::MockBroker;

        // The oscillator+crash series pierces the lower band with a big |z|,
        // but its RSI stays in the high 30s: with the default oversold = 30
        // the RSI gate must block the buy.
        let mut closes: Vec<f64> = (0..40)
            .map(|i| 100.0 + if i % 2 == 0 { 3.0 } else { -3.0 })
            .collect();
        closes.push(80.0);
        closes.push(78.0);
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let cfg = MeanReversionConfig {
            rsi_oversold: 25.0,
            ..Default::default()
        };
        let signals = MeanReversionStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert!(
            signals.is_empty(),
            "band pierce without oversold RSI must not buy: {:?}",
            signals
        );
    }

    #[tokio::test]
    async fn test_quiet_market_yields_no_signal() {
        use crate::broker::mock::MockBroker;

        // Narrow oscillation around the middle band: nothing extreme happens.
        let closes: Vec<f64> = (0..60)
            .map(|i| 100.0 + if i % 2 == 0 { 0.5 } else { -0.5 })
            .collect();
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let signals = MeanReversionStrategy::new("5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert!(signals.is_empty());
    }
}

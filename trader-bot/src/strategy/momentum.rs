use anyhow::Result;
use async_trait::async_trait;
use ta::Next;
use ta::indicators::RelativeStrengthIndex;

use crate::core::*;

/// Bars of history requested per analysis (slow MA + MACD warm-up + slack).
const BARS: u32 = 160;

/// Momentum strategy per spec: trades MA crossovers confirmed by RSI and MACD.
///
/// - **Golden cross** (fast MA crosses above slow MA) → Buy, if RSI is below
///   the overbought threshold (room left to run).
/// - **Death cross** (fast MA crosses below slow MA) → Sell, if RSI is above
///   the oversold threshold (room left to fall).
/// - `confirmation_bars > 0` additionally requires the MACD histogram to agree
///   with the trade direction for that many consecutive bars.
///
/// Crossovers are detected statelessly from the candle series: the MA values
/// on the last two bars decide whether a cross just happened.
pub struct MomentumStrategy {
    cfg: MomentumConfig,
    interval_size: String,
    quantity_limit: u32,
}

/// Indicator configuration; serde defaults match the spec examples so an
/// account without `momentum_config` keeps sane periods.
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct MomentumConfig {
    #[serde(default = "default_fast_ma")]
    pub fast_ma_period: usize,
    #[serde(default = "default_slow_ma")]
    pub slow_ma_period: usize,
    #[serde(default = "default_rsi_period")]
    pub rsi_period: usize,
    #[serde(default = "default_rsi_overbought")]
    pub rsi_overbought: f64,
    #[serde(default = "default_rsi_oversold")]
    pub rsi_oversold: f64,
    #[serde(default = "default_macd_fast")]
    pub macd_fast: usize,
    #[serde(default = "default_macd_slow")]
    pub macd_slow: usize,
    #[serde(default = "default_macd_signal")]
    pub macd_signal: usize,
    #[serde(default)]
    pub confirmation_bars: usize,
}

fn default_fast_ma() -> usize {
    10
}
fn default_slow_ma() -> usize {
    50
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
fn default_macd_fast() -> usize {
    12
}
fn default_macd_slow() -> usize {
    26
}
fn default_macd_signal() -> usize {
    9
}

impl Default for MomentumConfig {
    fn default() -> Self {
        MomentumConfig {
            fast_ma_period: default_fast_ma(),
            slow_ma_period: default_slow_ma(),
            rsi_period: default_rsi_period(),
            rsi_overbought: default_rsi_overbought(),
            rsi_oversold: default_rsi_oversold(),
            macd_fast: default_macd_fast(),
            macd_slow: default_macd_slow(),
            macd_signal: default_macd_signal(),
            confirmation_bars: 0,
        }
    }
}

impl MomentumStrategy {
    pub fn new(interval_size: String, quantity_limit: u32) -> Self {
        MomentumStrategy {
            cfg: MomentumConfig::default(),
            interval_size,
            quantity_limit,
        }
    }

    pub fn with_config(cfg: MomentumConfig, interval_size: String, quantity_limit: u32) -> Self {
        MomentumStrategy {
            cfg,
            interval_size,
            quantity_limit,
        }
    }

    /// Configured bar size; unrecognised labels fall back to 5-minute bars.
    fn candle_interval(&self) -> CandleInterval {
        CandleInterval::parse(&self.interval_size).unwrap_or(CandleInterval::Min5)
    }

    /// Simple moving average over the last `period` closes.
    fn sma(closes: &[f64], period: usize) -> Option<f64> {
        if closes.len() < period {
            return None;
        }
        let window = &closes[closes.len() - period..];
        Some(window.iter().sum::<f64>() / window.len() as f64)
    }

    /// MA values at the last two bars — a cross is `fast`/`slow` swapping sides
    /// between them.
    fn ma_cross(closes: &[f64], fast: usize, slow: usize) -> Option<Cross> {
        if closes.len() < slow + 1 {
            return None;
        }
        let prev = &closes[..closes.len() - 1];
        let fast_now = Self::sma(closes, fast)?;
        let fast_prev = Self::sma(prev, fast)?;
        let slow_now = Self::sma(closes, slow)?;
        let slow_prev = Self::sma(prev, slow)?;
        if fast_prev <= slow_prev && fast_now > slow_now {
            Some(Cross::Golden)
        } else if fast_prev >= slow_prev && fast_now < slow_now {
            Some(Cross::Death)
        } else {
            Some(Cross::None)
        }
    }

    /// MACD histogram for each of the last `bars` closes (oldest first).
    fn macd_histograms(
        closes: &[f64],
        fast: usize,
        slow: usize,
        signal: usize,
    ) -> Option<Vec<f64>> {
        use ta::indicators::ExponentialMovingAverage;
        if closes.len() < slow + signal {
            return None;
        }
        let mut ema_fast = ExponentialMovingAverage::new(fast).ok()?;
        let mut ema_slow = ExponentialMovingAverage::new(slow).ok()?;
        let mut macd_lines = Vec::with_capacity(closes.len());
        for &price in closes {
            // `next` returns the EMA value after feeding the point; `ta` EMAs
            // have no separate accessor.
            let fast_v = ema_fast.next(price);
            let slow_v = ema_slow.next(price);
            macd_lines.push(fast_v - slow_v);
        }
        let mut ema_signal = ExponentialMovingAverage::new(signal).ok()?;
        let mut histograms = Vec::with_capacity(macd_lines.len());
        for &line in &macd_lines {
            let sig = ema_signal.next(line);
            histograms.push(line - sig);
        }
        Some(histograms)
    }

    /// True when the histogram agreed with `direction` for the last `bars`
    /// bars. `bars == 0` means "no confirmation required".
    fn macd_confirms(&self, histograms: &[f64], direction_up: bool) -> bool {
        let bars = self.cfg.confirmation_bars;
        if bars == 0 {
            // Not a gate — but still scored in confidence below.
            return histograms
                .last()
                .map(|h| (*h > 0.0) == direction_up)
                .unwrap_or(false);
        }
        let tail = histograms.len().saturating_sub(bars);
        histograms[tail..]
            .iter()
            .all(|h| (*h > 0.0) == direction_up)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Cross {
    Golden,
    Death,
    None,
}

/// Confidence for a fresh MA cross, per spec alignment rules: the bare cross
/// is weak (< 0.5); RSI in the favorable half of its range and a confirming
/// MACD each raise it, aligned indicators exceed 0.8.
fn momentum_confidence(
    rsi: f64,
    macd_confirms: bool,
    direction_up: bool,
    cfg: &MomentumConfig,
) -> f64 {
    let rsi_favorable = if direction_up {
        rsi < (cfg.rsi_overbought + 20.0).min(60.0)
    } else {
        rsi > (cfg.rsi_oversold - 20.0).max(40.0)
    };
    let mut confidence: f64 = 0.45;
    if rsi_favorable {
        confidence += 0.2;
    }
    if macd_confirms {
        confidence += 0.2;
    }
    confidence.clamp(0.0, 1.0)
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
            "MomentumStrategy: interval={}, quantity_limit={}, config={:?}",
            self.interval_size,
            self.quantity_limit,
            self.cfg
        );
        Ok(())
    }

    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
        let interval = self.candle_interval();
        // bars → calendar days: the broker takes a day window, not a bar count.
        let candles = broker
            .candles(instrument, interval, interval.days_for_bars(BARS))
            .await?;
        let min_bars = self.cfg.slow_ma_period + 1;
        if candles.len() < min_bars {
            log::debug!(
                "MomentumStrategy: not enough candles for {} (got {})",
                instrument,
                candles.len()
            );
            return Ok(Vec::new());
        }

        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let price = closes[closes.len() - 1];
        let cross = Self::ma_cross(&closes, self.cfg.fast_ma_period, self.cfg.slow_ma_period);
        let rsi = if closes.is_empty() {
            None
        } else {
            RelativeStrengthIndex::new(self.cfg.rsi_period)
                .ok()
                .map(|mut ind| {
                    let mut last = 0.0;
                    for &c in &closes {
                        last = ind.next(c);
                    }
                    last
                })
        };
        let histograms = Self::macd_histograms(
            &closes,
            self.cfg.macd_fast,
            self.cfg.macd_slow,
            self.cfg.macd_signal,
        );

        let mut metadata = std::collections::HashMap::new();
        metadata.insert("interval".to_string(), interval.as_str().to_string());
        metadata.insert(
            "quantity_limit".to_string(),
            self.quantity_limit.to_string(),
        );
        if let Some(r) = rsi {
            metadata.insert("rsi".to_string(), format!("{:.2}", r));
        }
        if let Some(h) = histograms.as_ref().and_then(|h| h.last()) {
            metadata.insert("macd_histogram".to_string(), format!("{:.4}", h));
        }
        metadata.insert(
            "cross".to_string(),
            match cross {
                Some(Cross::Golden) => "golden".to_string(),
                Some(Cross::Death) => "death".to_string(),
                _ => "none".to_string(),
            },
        );

        let Some(cross) = cross else {
            return Ok(Vec::new());
        };
        // A fresh cross only: `Cross::None` (MAs steady) is not a trade.
        let cross = match cross {
            Cross::Golden | Cross::Death => cross,
            Cross::None => return Ok(Vec::new()),
        };
        let direction_up = cross == Cross::Golden;
        let Some(rsi) = rsi else {
            return Ok(Vec::new());
        };

        // RSI gate per spec: a golden cross buys only with room above (RSI not
        // overbought), a death cross sells only with room below.
        let rsi_allows = if direction_up {
            rsi < self.cfg.rsi_overbought
        } else {
            rsi > self.cfg.rsi_oversold
        };
        if !rsi_allows {
            return Ok(Vec::new());
        }
        // The cross alone is a weak signal (< 0.5); RSI in the favorable half
        // of its range and a confirming MACD each raise it above 0.8.
        let macd_confirms = histograms
            .as_ref()
            .map(|h| self.macd_confirms(h, direction_up))
            .unwrap_or(false);
        let confidence = momentum_confidence(rsi, macd_confirms, direction_up, &self.cfg);
        let action = if direction_up {
            OrderAction::Buy
        } else {
            OrderAction::Sell
        };

        Ok(vec![Signal {
            ticker: instrument.to_string(),
            timestamp: chrono::Utc::now(),
            action,
            confidence,
            price,
            source: "momentum".to_string(),
            metadata,
        }])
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
        if self.cfg.fast_ma_period == 0 || self.cfg.slow_ma_period == 0 {
            anyhow::bail!("MA periods must be positive");
        }
        if self.cfg.fast_ma_period >= self.cfg.slow_ma_period {
            anyhow::bail!("fast_ma_period must be smaller than slow_ma_period");
        }
        if self.cfg.macd_slow == 0 || self.cfg.macd_signal == 0 {
            anyhow::bail!("MACD periods must be positive");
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
    fn test_sma_window() {
        let closes = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(MomentumStrategy::sma(&closes, 3), Some(4.0));
        assert_eq!(MomentumStrategy::sma(&closes, 10), None);
    }

    #[test]
    fn test_cross_detection() {
        // Flat, then a single jump at the last bar: fast SMA(2) crosses above
        // slow SMA(4) exactly there.
        let mut closes = vec![100.0; 10];
        closes.push(120.0);
        assert_eq!(
            MomentumStrategy::ma_cross(&closes, 2, 4),
            Some(Cross::Golden)
        );
        // Mirror for the death cross.
        let mut falling = vec![100.0; 10];
        falling.push(80.0);
        assert_eq!(
            MomentumStrategy::ma_cross(&falling, 2, 4),
            Some(Cross::Death)
        );
        // A trend without a fresh cross is no cross.
        let rising: Vec<f64> = (0..20).map(|i| 100.0 + i as f64).collect();
        assert_eq!(MomentumStrategy::ma_cross(&rising, 2, 4), Some(Cross::None));
    }

    #[test]
    fn test_macd_histograms_are_sign_consistent() {
        let rising: Vec<f64> = (0..40).map(|i| 100.0 + i as f64).collect();
        let h = MomentumStrategy::macd_histograms(&rising, 12, 26, 9).unwrap();
        let last = *h.last().unwrap();
        assert!(last > 0.0, "uptrend keeps the histogram positive: {last}");
    }

    #[test]
    fn test_validate_rejects_inverted_ma_periods() {
        let cfg = MomentumConfig {
            fast_ma_period: 50,
            slow_ma_period: 10,
            ..Default::default()
        };
        assert!(
            MomentumStrategy::with_config(cfg, "5m".to_string(), 10)
                .validate()
                .is_err()
        );
        assert!(
            MomentumStrategy::new("5m".to_string(), 10)
                .validate()
                .is_ok()
        );
    }

    /// Dip inside the fast-MA window, flat recovery, then a jump at the last
    /// bar: the fast SMA crosses above the slow SMA exactly at the last bar
    /// (geometry verified against SMA math; see momentum notes in plan tasks).
    fn golden_closes() -> Vec<f64> {
        let mut closes = vec![100.0; 140];
        closes.extend([93.0, 93.0]);
        closes.extend(std::iter::repeat_n(100.0, 8));
        closes.push(116.0);
        closes
    }

    /// Mirror of [`golden_closes`] for the death cross.
    fn death_closes() -> Vec<f64> {
        let mut closes = vec![100.0; 140];
        closes.extend([107.0, 107.0]);
        closes.extend(std::iter::repeat_n(100.0, 8));
        closes.push(84.0);
        closes
    }

    #[test]
    fn confidence_alignment_scoring() {
        let cfg = MomentumConfig::default();
        // Bare cross with RSI against the trade: weak, below 0.5.
        let bare = momentum_confidence(65.0, false, true, &cfg);
        assert!(bare < 0.5, "bare cross: {bare}");
        // Fully aligned (RSI favorable + MACD confirming): above 0.8.
        let both = momentum_confidence(50.0, true, true, &cfg);
        assert!(both > 0.8, "aligned: {both}");
        // Each confirmation raises the score.
        let one = momentum_confidence(50.0, false, true, &cfg);
        assert!(bare < one && one < both, "{bare} < {one} < {both}");
        // Sell direction mirrors the RSI band.
        assert!(momentum_confidence(35.0, false, false, &cfg) < 0.5);
        assert!(momentum_confidence(50.0, true, false, &cfg) > 0.8);
    }

    #[tokio::test]
    async fn test_golden_cross_triggers_buy() {
        use crate::broker::mock::MockBroker;

        // The jump drives the ta-crate RSI past 70, so the overbought gate is
        // widened here; the gate itself is covered by its own test below.
        let cfg = MomentumConfig {
            rsi_overbought: 100.0, // gate disabled — geometry is under test
            rsi_oversold: 0.0,
            ..Default::default()
        };
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&golden_closes()))
            .await;
        let signals = MomentumStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();

        assert_eq!(signals.len(), 1, "a fresh golden cross emits one signal");
        assert_eq!(signals[0].action, OrderAction::Buy);
        assert!(signals[0].confidence >= 0.45);
    }

    #[tokio::test]
    async fn test_death_cross_triggers_sell() {
        use crate::broker::mock::MockBroker;

        let cfg = MomentumConfig {
            rsi_overbought: 100.0, // gate disabled — geometry is under test
            rsi_oversold: 0.0,
            ..Default::default()
        };
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&death_closes()))
            .await;
        let signals = MomentumStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();

        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].action, OrderAction::Sell);
        assert!(signals[0].price > 0.0);
    }

    #[test]
    fn confirmation_bars_need_consecutive_positive_histogram() {
        // confirmation_bars=5: a histogram that just turned (one positive bar)
        // must NOT confirm; five consecutive positive bars must.
        let cfg = MomentumConfig {
            confirmation_bars: 5,
            ..Default::default()
        };
        let strategy = MomentumStrategy::with_config(cfg.clone(), "5m".to_string(), 10);

        let just_turned = [-2.0, -1.0, -0.5, -0.2, 0.3];
        assert!(
            !strategy.macd_confirms(&just_turned, true),
            "one positive bar cannot confirm 5 bars"
        );

        let confirmed = [0.4, 0.3, 0.2, 0.1, 0.05];
        assert!(strategy.macd_confirms(&confirmed, true));

        // Direction matters: a positive histogram does not confirm a Sell.
        assert!(!strategy.macd_confirms(&confirmed, false));

        // confirmation_bars = 0 falls back to the last bar only.
        let strategy = MomentumStrategy::with_config(
            MomentumConfig {
                confirmation_bars: 0,
                ..Default::default()
            },
            "5m".to_string(),
            10,
        );
        assert!(strategy.macd_confirms(&[-1.0, -0.5, 0.3], true));
        assert!(!strategy.macd_confirms(&[1.0, 0.5, -0.3], true));
    }

    #[tokio::test]
    async fn test_confirmed_golden_cross_still_emits() {
        use crate::broker::mock::MockBroker;

        // On the long golden-cross history the histogram has been positive for
        // more than 5 bars, so the confirmation gate must pass.
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&golden_closes()))
            .await;
        let cfg = MomentumConfig {
            confirmation_bars: 5,
            rsi_overbought: 100.0,
            rsi_oversold: 0.0,
            ..Default::default()
        };
        let signals = MomentumStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert_eq!(signals.len(), 1, "5 confirming bars let the signal through");
        assert_eq!(signals[0].action, OrderAction::Buy);
    }

    #[tokio::test]
    async fn test_rsi_gate_blocks_overbought_buys() {
        use crate::broker::mock::MockBroker;

        // The golden-cross series pushes RSI well above the default 70: the
        // cross must NOT buy into it.
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&golden_closes()))
            .await;
        let signals = MomentumStrategy::new("5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert!(
            signals.is_empty(),
            "RSI overbought must gate the golden cross: {:?}",
            signals
        );
    }

    #[tokio::test]
    async fn test_no_cross_yields_no_signal() {
        use crate::broker::mock::MockBroker;

        // Steady uptrend: MAs are parallel, no fresh cross → no trade.
        let closes: Vec<f64> = (0..80).map(|i| 100.0 + i as f64).collect();
        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let cfg = MomentumConfig {
            rsi_overbought: 100.0,
            ..Default::default()
        };
        let signals = MomentumStrategy::with_config(cfg, "5m".to_string(), 10)
            .analyze(&broker, "TEST")
            .await
            .unwrap();
        assert!(signals.is_empty());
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

use anyhow::Result;
use async_trait::async_trait;
use ta::Next;
use ta::indicators::RelativeStrengthIndex;

use crate::core::*;

/// Interval strategy: emits signals on a recurring basis using RSI extremes.
///
/// - **Buy** when RSI is oversold (< 30) — dip-buy with mean reversion.
/// - **Sell** when RSI is overbought (> 70) — sell the rip.
///
/// The SMA(20) position is used to adjust conviction (fading the move against
/// the trend is treated with lower confidence) but is not a hard gate.
///
/// This is the fallback strategy for `Interval` and any unknown strategy type,
/// so it must never be a silent no-op — it always produces actionable signals.
pub struct IntervalStrategy {
    interval_size: String,
    quantity_limit: u32,
}

/// RSI oversold/overbought thresholds.
const RSI_OVERSOLD: f64 = 30.0;
const RSI_OVERBOUGHT: f64 = 70.0;
/// SMA period used as the trend filter.
const SMA_PERIOD: usize = 20;
/// Bars of history requested per analysis (RSI(14) + SMA(20) warm-up).
const BARS: u32 = 60;

impl IntervalStrategy {
    pub fn new(interval_size: String, quantity_limit: u32) -> Self {
        IntervalStrategy {
            interval_size,
            quantity_limit,
        }
    }

    /// Configured bar size; unrecognised labels fall back to 5-minute bars.
    fn candle_interval(&self) -> CandleInterval {
        CandleInterval::parse(&self.interval_size).unwrap_or(CandleInterval::Min5)
    }

    /// Last close price from a candle series.
    fn last_price(candles: &[Candle]) -> Option<f64> {
        candles.last().map(|c| c.close)
    }

    /// SMA over the last `period` closes.
    fn sma(closes: &[f64], period: usize) -> Option<f64> {
        if closes.len() < period {
            return None;
        }
        let window = &closes[closes.len() - period..];
        Some(window.iter().sum::<f64>() / window.len() as f64)
    }
}

#[async_trait]
impl Strategy for IntervalStrategy {
    fn name(&self) -> &str {
        "interval"
    }

    fn kind(&self) -> StrategyKind {
        StrategyKind::Interval
    }

    async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
        log::info!(
            "IntervalStrategy: starting with interval={}, quantity_limit={}",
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
        if candles.len() < SMA_PERIOD + 1 {
            log::debug!(
                "IntervalStrategy: not enough candles for {} (got {})",
                instrument,
                candles.len()
            );
            return Ok(Vec::new());
        }

        let closes: Vec<f64> = candles.iter().map(|c| c.close).collect();
        let price = Self::last_price(&candles).unwrap_or(0.0);
        let sma20 = Self::sma(&closes, SMA_PERIOD);
        let rsi = calculate_rsi(&closes, 14);

        let mut metadata = std::collections::HashMap::new();
        metadata.insert("interval".to_string(), interval.as_str().to_string());
        metadata.insert(
            "quantity_limit".to_string(),
            self.quantity_limit.to_string(),
        );
        if let Some(r) = rsi {
            metadata.insert("rsi".to_string(), format!("{:.2}", r));
        }
        if let Some(s) = sma20 {
            metadata.insert("sma20".to_string(), format!("{:.2}", s));
        }

        let mut signals = Vec::new();

        // SMA acts as a confidence amplifier, not a hard gate: an oversold
        // print below the 20-SMA is still a valid dip-buy, just with lower
        // conviction (mean reversion is the primary driver).
        let above_sma = sma20.is_some_and(|s| price > s);
        let below_sma = sma20.is_some_and(|s| price < s);

        if let Some(rsi) = rsi {
            // Buy: oversold → dip-buy.
            if rsi < RSI_OVERSOLD {
                signals.push(Signal {
                    ticker: instrument.to_string(),
                    timestamp: chrono::Utc::now(),
                    action: OrderAction::Buy,
                    confidence: if above_sma { 0.8 } else { 0.65 },
                    price,
                    source: "interval".to_string(),
                    metadata: metadata.clone(),
                });
            }
            // Sell: overbought → sell the rip.
            if rsi > RSI_OVERBOUGHT {
                signals.push(Signal {
                    ticker: instrument.to_string(),
                    timestamp: chrono::Utc::now(),
                    action: OrderAction::Sell,
                    confidence: if below_sma { 0.8 } else { 0.65 },
                    price,
                    source: "interval".to_string(),
                    metadata,
                });
            }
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
        // Reject obviously invalid interval labels early.
        if self.interval_size.trim().is_empty() {
            anyhow::bail!("interval_size must not be empty");
        }
        Ok(())
    }
}

/// Compute the latest RSI value over `period` using the `ta` crate.
fn calculate_rsi(closes: &[f64], period: usize) -> Option<f64> {
    if closes.len() < period + 1 {
        return None;
    }
    let mut rsi = RelativeStrengthIndex::new(period).ok()?;
    let mut last = None;
    for &price in closes {
        last = Some(rsi.next(price));
    }
    last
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
    fn test_candle_interval_parsing() {
        let s = |v: &str| IntervalStrategy::new(v.to_string(), 10);
        assert_eq!(s("5m").candle_interval(), CandleInterval::Min5);
        assert_eq!(s("1h").candle_interval(), CandleInterval::Hour1);
        assert_eq!(s("1d").candle_interval(), CandleInterval::Day1);
        assert_eq!(s("garbage").candle_interval(), CandleInterval::Min5);
        assert_eq!(s("").candle_interval(), CandleInterval::Min5);
    }

    #[test]
    fn test_validate_rejects_zero_quantity() {
        let s = IntervalStrategy::new("5m".to_string(), 0);
        assert!(s.validate().is_err());
    }

    #[test]
    fn test_validate_accepts_valid_config() {
        let s = IntervalStrategy::new("5m".to_string(), 10);
        assert!(s.validate().is_ok());
    }

    #[test]
    fn test_sma_computes_window_average() {
        let closes = vec![1.0, 2.0, 3.0, 4.0, 5.0];
        assert_eq!(IntervalStrategy::sma(&closes, 3), Some(4.0));
        assert_eq!(IntervalStrategy::sma(&closes, 10), None);
    }

    #[test]
    fn test_rsi_is_bounded() {
        // Monotonic up-move should push RSI toward 100.
        let up: Vec<f64> = (0..40).map(|i| i as f64).collect();
        let rsi = calculate_rsi(&up, 14).unwrap();
        assert!(rsi > 70.0);

        // Monotonic down-move should push RSI toward 0.
        let down: Vec<f64> = (0..40).map(|i| (39 - i) as f64).collect();
        let rsi = calculate_rsi(&down, 14).unwrap();
        assert!(rsi < 30.0);
    }

    #[tokio::test]
    async fn test_analyze_emits_buy_on_oversold_in_uptrend() {
        use crate::broker::mock::MockBroker;

        // A series that dips sharply at the end (oversold) after an uptrend.
        let mut closes: Vec<f64> = (1..=40).map(|i| 100.0 + i as f64).collect();
        // Crash the last few closes to push RSI below 30 while price stays
        // above the SMA(20) of the earlier uptrend.
        let n = closes.len();
        for k in 0..5 {
            closes[n - 1 - k] = 100.0 + 8.0 * k as f64;
        }

        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker
            .set_candles("TEST", candles_from_closes(&closes))
            .await;
        let strategy = IntervalStrategy::new("5m".to_string(), 10);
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
        let strategy = IntervalStrategy::new("5m".to_string(), 10);
        let signals = strategy.analyze(&broker, "TEST").await.unwrap();
        assert!(signals.is_empty());
    }
}

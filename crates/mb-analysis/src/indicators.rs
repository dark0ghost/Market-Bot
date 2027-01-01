//! Indicators shared by the technical analysis and the strategies, computed
//! with TA-Lib. Each returns `None` when there are too few closes, or when a
//! close is not a finite number.

use ta_lib::{Core, EMAVariation, MAType};

use crate::technical::{BollingerValues, MacdValues};

/// Latest RSI, with Wilder's smoothing.
pub fn rsi(closes: &[f64], period: usize) -> Option<f64> {
    if period == 0 || closes.len() <= period || !all_finite(closes) {
        return None;
    }
    if period == 1 {
        // TA-Lib starts at 2. A single change is all gain or all loss, and
        // without one there is no RSI.
        let change = closes[closes.len() - 1] - closes[closes.len() - 2];
        return (change != 0.0).then_some(if change > 0.0 { 100.0 } else { 0.0 });
    }
    let mut values = vec![0.0; closes.len() - period];
    Core::new()
        .rsi(0, closes.len() - 1, closes, period as i32, &mut values)
        .ok()?;
    values.last().copied()
}

/// MACD, oldest first, from the first close where both the slow EMA and the
/// signal line have all their inputs.
pub fn macd(closes: &[f64], fast: usize, slow: usize, signal: usize) -> Option<Vec<MacdValues>> {
    if !all_finite(closes) {
        return None;
    }
    // Three EMAs instead of `Core::macd`, which refuses a period of 1 and
    // swaps the periods when `fast` is above `slow`.
    let fast = ema(closes, fast)?;
    let slow = ema(closes, slow)?;
    let len = fast.len().min(slow.len());
    let lines: Vec<f64> = fast[fast.len() - len..]
        .iter()
        .zip(&slow[slow.len() - len..])
        .map(|(fast, slow)| fast - slow)
        .collect();
    let signals = ema(&lines, signal)?;
    Some(
        lines[lines.len() - signals.len()..]
            .iter()
            .zip(signals)
            .map(|(&macd_line, signal_line)| MacdValues {
                macd_line,
                signal_line,
                histogram: macd_line - signal_line,
            })
            .collect(),
    )
}

/// Bollinger Bands over the last `period` closes.
pub fn bollinger(closes: &[f64], period: usize, std_dev: f64) -> Option<BollingerValues> {
    if period == 0 || closes.len() < period {
        return None;
    }
    let window = &closes[closes.len() - period..];
    if !all_finite(window) {
        return None;
    }
    // Equal closes, or a single one, are their own bands: the rounding of their
    // mean would put the price outside. TA-Lib starts at 2.
    let (mut upper, mut middle, mut lower) = ([window[0]], [window[0]], [window[0]]);
    if window.iter().any(|close| *close != window[0]) {
        Core::new()
            .bbands(
                0,
                period - 1,
                window,
                period as i32,
                std_dev,
                std_dev,
                MAType::SMA,
                &mut upper,
                &mut middle,
                &mut lower,
            )
            .ok()?;
    }
    let ([upper], [middle], [lower]) = (upper, middle, lower);
    let bandwidth = if middle > 0.0 {
        (upper - lower) / middle
    } else {
        0.0
    };
    Some(BollingerValues {
        upper,
        middle,
        lower,
        bandwidth,
    })
}

/// EMA started on the first value, from the close where it has `period` inputs.
fn ema(values: &[f64], period: usize) -> Option<Vec<f64>> {
    if period == 0 || values.len() < period {
        return None;
    }
    let core = Core::builder()
        .ema_variation(EMAVariation::FirstBarSeed)
        .build()
        .ok()?;
    let mut emas = vec![0.0; values.len() - period + 1];
    core.ema(0, values.len() - 1, values, period as i32, &mut emas)
        .ok()?;
    Some(emas)
}

fn all_finite(closes: &[f64]) -> bool {
    closes.iter().all(|close| close.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rsi_of_an_unmoved_price_is_neutral() {
        assert_eq!(rsi(&[100.0; 30], 14), Some(50.0));
    }

    #[test]
    fn rsi_needs_one_close_more_than_its_period() {
        assert_eq!(rsi(&[1.0, 2.0, 3.0], 3), None);
        assert_eq!(rsi(&[1.0, 2.0, 3.0, 4.0], 3), Some(100.0));
        assert_eq!(rsi(&[], 14), None);
        assert_eq!(rsi(&[1.0, 2.0], 0), None);
    }

    #[test]
    fn rsi_of_period_one_is_the_last_change() {
        assert_eq!(rsi(&[1.0, 3.0, 2.0], 1), Some(0.0));
        assert_eq!(rsi(&[3.0, 1.0, 2.0], 1), Some(100.0));
        assert_eq!(rsi(&[3.0, 2.0, 2.0], 1), None);
    }

    #[test]
    fn macd_starts_when_the_signal_line_has_all_its_inputs() {
        let rising: Vec<f64> = (0..40).map(|i| 100.0 + i as f64).collect();
        assert!(macd(&rising[..33], 12, 26, 9).is_none());
        assert_eq!(macd(&rising[..34], 12, 26, 9).unwrap().len(), 1);

        let values = macd(&rising, 12, 26, 9).unwrap();
        assert_eq!(values.len(), 7);
        let last = values.last().unwrap().histogram;
        assert!(last > 0.0, "uptrend keeps the histogram positive: {last}");
    }

    #[test]
    fn macd_keeps_the_order_of_its_periods() {
        let closes: Vec<f64> = (0..60).map(|i| 100.0 + (i * 7 % 11) as f64).collect();
        let normal = macd(&closes, 3, 8, 4).unwrap();
        let inverted = macd(&closes, 8, 3, 4).unwrap();
        assert_eq!(normal.len(), inverted.len());
        for (a, b) in normal.iter().zip(&inverted) {
            assert_eq!(a.macd_line, -b.macd_line);
        }
        assert!(macd(&closes, 1, 8, 1).is_some());
    }

    #[test]
    fn bollinger_bands_are_ordered() {
        // Flat series → bands collapse onto the mean (zero volatility).
        let bb = bollinger(&[100.0; 30], 20, 2.0).unwrap();
        assert_eq!((bb.upper, bb.middle, bb.lower), (100.0, 100.0, 100.0));

        // Volatile series → bands expand around the mean.
        let volatile: Vec<f64> = (0..30).map(|i| 100.0 + (i as f64 % 5.0) * 10.0).collect();
        let bb = bollinger(&volatile, 20, 2.0).unwrap();
        assert!(bb.lower < bb.middle);
        assert!(bb.middle < bb.upper);

        // Mean 102, population standard deviation 2.
        let bb = bollinger(&[100.0, 104.0, 100.0, 104.0], 4, 2.0).unwrap();
        assert_eq!((bb.upper, bb.middle, bb.lower), (106.0, 102.0, 98.0));
    }

    #[test]
    fn bollinger_bands_of_equal_closes_are_that_close() {
        // The mean of 20 closes at 116.33 rounds to slightly less than 116.33.
        let mut closes: Vec<f64> = (0..40).map(|i| 115.0 + (i % 7) as f64 * 0.31).collect();
        closes.extend([116.33; 20]);
        let bb = bollinger(&closes, 20, 2.0).unwrap();
        assert_eq!((bb.upper, bb.middle, bb.lower), (116.33, 116.33, 116.33));
    }

    #[test]
    fn bollinger_requires_enough_data() {
        assert!(bollinger(&[100.0, 101.0], 20, 2.0).is_none());
        let bb = bollinger(&[100.0, 101.0], 1, 2.0).unwrap();
        assert_eq!((bb.upper, bb.middle, bb.lower), (101.0, 101.0, 101.0));
    }

    #[test]
    fn a_missing_close_gives_no_value() {
        let mut closes = vec![100.0; 60];
        closes[50] = f64::NAN;
        assert!(rsi(&closes, 14).is_none());
        assert!(macd(&closes, 12, 26, 9).is_none());
        assert!(bollinger(&closes, 20, 2.0).is_none());
        // Outside its window, the bands do not see it.
        assert!(bollinger(&closes, 5, 2.0).is_some());
    }
}

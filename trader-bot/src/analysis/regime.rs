use std::collections::VecDeque;

pub use crate::core::MarketRegime;

pub struct RegimeDetector {
    prices: VecDeque<f64>,
    /// Sliding-window size. Stored explicitly: the window used to be bounded by
    /// `VecDeque::capacity()`, which is an allocation hint — it may exceed the
    /// requested size and is not a contract to evict on.
    max_len: usize,
    adx_period: usize,
    atr_period: usize,
    atr_threshold_high: f64,
    atr_threshold_low: f64,
    adx_threshold: f64,
}

impl RegimeDetector {
    pub fn new(adx_period: usize, atr_period: usize) -> Self {
        let max_len = adx_period.max(atr_period) + 1;
        RegimeDetector {
            prices: VecDeque::with_capacity(max_len),
            max_len,
            adx_period,
            atr_period,
            atr_threshold_high: 0.03,
            atr_threshold_low: 0.01,
            adx_threshold: 25.0,
        }
    }

    /// Warm the window from a candle series (oldest first).
    ///
    /// The AI loop feeds one `last_price` per tick, so a detector starting empty
    /// sits below its minimum length for `period` ticks and reports `Quiet` —
    /// a fabricated regime. Seeding from candles already fetched for the tick
    /// gives it a real series immediately.
    pub fn seed_prices(&mut self, prices: impl IntoIterator<Item = f64>) {
        for price in prices {
            self.add_price(price);
        }
    }

    pub fn add_price(&mut self, price: f64) {
        if !price.is_finite() || price <= 0.0 {
            return;
        }
        if self.prices.len() >= self.max_len {
            self.prices.pop_front();
        }
        self.prices.push_back(price);
    }

    pub fn detect(&self) -> MarketRegime {
        if self.prices.len() < self.adx_period.max(self.atr_period) + 1 {
            return MarketRegime::Quiet;
        }
        let vec: Vec<f64> = self.prices.iter().copied().collect();
        let atr = Self::atr(&vec, self.atr_period);
        let adx = Self::adx(&vec, self.adx_period);
        let avg_price = vec.iter().sum::<f64>() / vec.len() as f64;
        let atr_pct = atr / avg_price;
        match (
            adx > self.adx_threshold,
            atr_pct > self.atr_threshold_high,
            atr_pct < self.atr_threshold_low,
        ) {
            (true, _, _) => MarketRegime::Trending,
            (false, true, _) => MarketRegime::Volatile,
            (false, _, true) => MarketRegime::Quiet,
            (false, false, false) => MarketRegime::Ranging,
        }
    }

    fn atr(values: &[f64], period: usize) -> f64 {
        if values.len() < 2 {
            return 0.0;
        }
        let ranges: Vec<f64> = values.windows(2).map(|w| (w[1] - w[0]).abs()).collect();
        let start = ranges.len().saturating_sub(period);
        let recent: &[f64] = &ranges[start..];
        recent.iter().sum::<f64>() / recent.len() as f64
    }

    fn adx(values: &[f64], period: usize) -> f64 {
        if values.len() < period + 1 {
            return 0.0;
        }
        let start = values.len().saturating_sub(period + 1);
        let slice = &values[start..];
        let up_moves: f64 = slice
            .windows(2)
            .filter(|w| w[1] > w[0])
            .map(|w| w[1] - w[0])
            .sum();
        let down_moves: f64 = slice
            .windows(2)
            .filter(|w| w[1] < w[0])
            .map(|w| w[0] - w[1])
            .sum();
        let total = up_moves + down_moves;
        if total == 0.0 {
            return 0.0;
        }

        (up_moves - down_moves).abs() / total * 100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn detector_with(prices: &[f64], adx_period: usize, atr_period: usize) -> RegimeDetector {
        let mut d = RegimeDetector::new(adx_period, atr_period);
        for &p in prices {
            d.add_price(p);
        }
        d
    }

    #[test]
    fn too_few_points_default_to_quiet() {
        let d = detector_with(&[100.0, 101.0], 14, 14);
        assert_eq!(d.detect(), MarketRegime::Quiet);
    }

    #[test]
    fn flat_prices_are_quiet() {
        let prices = vec![100.0; 20];
        let d = detector_with(&prices, 14, 14);
        assert_eq!(d.detect(), MarketRegime::Quiet);
    }

    #[test]
    fn strong_uptrend_is_trending() {
        // Monotonic move: every step is "up", so ADX (a directional-strength proxy
        // here) saturates and dominates the volatility checks.
        let prices: Vec<f64> = (0..20).map(|i| 100.0 + i as f64 * 2.0).collect();
        let d = detector_with(&prices, 14, 14);
        assert_eq!(d.detect(), MarketRegime::Trending);
    }

    #[test]
    fn strong_downtrend_is_trending() {
        let prices: Vec<f64> = (0..20).map(|i| 200.0 - i as f64 * 2.0).collect();
        let d = detector_with(&prices, 14, 14);
        assert_eq!(d.detect(), MarketRegime::Trending);
    }

    #[test]
    fn choppy_alternating_prices_without_extreme_swings_are_ranging() {
        // Alternating up/down cancels directional strength (low ADX) while the
        // per-step range stays inside the volatile/quiet thresholds.
        let mut prices = Vec::new();
        for i in 0..20 {
            prices.push(if i % 2 == 0 { 100.0 } else { 101.5 });
        }
        let d = detector_with(&prices, 14, 14);
        assert_eq!(d.detect(), MarketRegime::Ranging);
    }

    #[test]
    fn large_alternating_swings_are_volatile() {
        let mut prices = Vec::new();
        for i in 0..20 {
            prices.push(if i % 2 == 0 { 100.0 } else { 130.0 });
        }
        let d = detector_with(&prices, 14, 14);
        assert_eq!(d.detect(), MarketRegime::Volatile);
    }

    #[test]
    fn oldest_prices_drop_out_of_the_window() {
        // Window size is period+1 = 3. A volatile spike (100 -> 300) is pushed
        // first, then aged out by three flat prices; detect() must reflect only
        // what's still in the window, not the spike from earlier in the feed.
        let mut d = RegimeDetector::new(2, 2);
        for p in [100.0, 300.0, 100.0, 100.0, 100.0] {
            d.add_price(p);
        }
        assert_eq!(d.detect(), MarketRegime::Quiet);
    }

    #[test]
    fn window_is_bounded_by_max_len_not_allocation_capacity() {
        // The window must evict at period+1 regardless of how much room the
        // VecDeque allocated; capacity() is a hint, not a bound.
        let mut d = RegimeDetector::new(2, 2);
        assert_eq!(d.max_len, 3);
        // Feed a spike then many flat prices: only the last 3 survive.
        d.seed_prices([500.0, 500.0, 500.0]);
        d.seed_prices((0..100).map(|_| 100.0));
        assert_eq!(d.prices.len(), 3);
        assert!(d.prices.iter().all(|&p| p == 100.0));
        assert_eq!(d.detect(), MarketRegime::Quiet);
    }

    #[test]
    fn seeding_from_candles_gives_a_real_regime_not_the_default() {
        // One price per tick leaves the detector below its minimum for `period`
        // ticks, reporting Quiet regardless of the market. Candles fix that.
        let mut d = RegimeDetector::new(14, 14);
        assert_eq!(
            d.detect(),
            MarketRegime::Quiet,
            "empty detector reports the default"
        );

        let uptrend: Vec<f64> = (0..20).map(|i| 100.0 + i as f64 * 2.0).collect();
        d.seed_prices(uptrend);
        assert_eq!(d.detect(), MarketRegime::Trending);
    }

    #[test]
    fn add_price_ignores_non_positive_and_non_finite_prices() {
        // A missing quote decodes as 0 and would drag the average down, faking
        // a volatile regime; NaN would poison every subsequent computation.
        let mut d = RegimeDetector::new(2, 2);
        d.seed_prices([100.0, 0.0, f64::NAN, -5.0, 101.0]);
        assert_eq!(d.prices.len(), 2);
        assert_eq!(d.detect(), MarketRegime::Quiet);
    }

    #[test]
    fn seeding_more_than_the_window_keeps_the_most_recent_prices() {
        let mut d = RegimeDetector::new(2, 2);
        d.seed_prices([1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!(
            d.prices.iter().copied().collect::<Vec<_>>(),
            vec![3.0, 4.0, 5.0]
        );
    }
}

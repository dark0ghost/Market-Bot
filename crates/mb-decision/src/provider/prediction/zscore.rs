use crate::agent::Action;
use crate::provider::prediction::{Prediction, PredictionContext};
use anyhow::Result;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct ZScorePredictor {
    z_entry: f64,
    lookback: usize,
}

impl ZScorePredictor {
    pub fn new(z_entry: f64, lookback: usize) -> Self {
        ZScorePredictor { z_entry, lookback }
    }

    pub async fn predict(&self, ctx: &PredictionContext) -> Result<Prediction> {
        let closes: Vec<f64> = ctx.candles.iter().map(|c| c.close).collect();
        let mut features = HashMap::new();

        let (z_score, action, conviction, rationale) = if closes.len() < self.lookback {
            (0.0, Action::Hold, 0.0, "insufficient data".into())
        } else {
            let window: Vec<f64> = closes
                .iter()
                .rev()
                .take(self.lookback)
                .copied()
                .rev()
                .collect();
            let mean = window.iter().sum::<f64>() / window.len() as f64;
            let variance =
                window.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / window.len() as f64;
            let std = variance.sqrt();

            if std < 1e-10 {
                (0.0, Action::Hold, 0.0, "no variance".into())
            } else {
                let last = ctx.current_price;
                let z = (last - mean) / std;
                let (act, conf) = if z > self.z_entry {
                    (Action::Sell, (z / self.z_entry).min(1.0))
                } else if z < -self.z_entry {
                    (Action::Buy, (z.abs() / self.z_entry).min(1.0))
                } else {
                    (Action::Hold, 0.0)
                };
                (
                    z,
                    act,
                    conf,
                    format!("z={:.2}, mean={:.2}, std={:.2}", z, mean, std),
                )
            }
        };

        features.insert("z_score".into(), z_score);

        Ok(Prediction {
            action,
            confidence: conviction.abs().clamp(0.0, 0.9),
            conviction: -z_score.signum() * conviction,
            features,
            metadata: serde_json::json!({"z_entry": self.z_entry, "lookback": self.lookback}),
            provider: "zscore".to_string(),
            rationale,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_core::Candle;

    fn ctx_with_prices(prices: &[f64], current_price: f64) -> PredictionContext {
        let mut ctx = PredictionContext::new("SBER");
        ctx.current_price = current_price;
        ctx.candles = prices
            .iter()
            .map(|&p| Candle {
                open: p,
                high: p,
                low: p,
                close: p,
                volume: 0.0,
                time: chrono::Utc::now(),
                ticker: "SBER".to_string(),
            })
            .collect();
        ctx
    }

    #[tokio::test]
    async fn insufficient_history_holds() {
        let ctx = ctx_with_prices(&[100.0, 101.0], 101.0);
        let p = ZScorePredictor::new(2.0, 20).predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
        assert_eq!(p.rationale, "insufficient data");
    }

    #[tokio::test]
    async fn zero_variance_window_holds() {
        let prices = vec![100.0; 20];
        let ctx = ctx_with_prices(&prices, 100.0);
        let p = ZScorePredictor::new(2.0, 20).predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
        assert_eq!(p.rationale, "no variance");
    }

    #[tokio::test]
    async fn price_far_above_mean_signals_sell_reversion() {
        // Window has slight variance (99..101) around mean=100; current_price
        // spikes far above it, well past the z_entry threshold.
        let prices: Vec<f64> = (0..19).map(|i| 99.0 + (i % 3) as f64).collect();
        let ctx = ctx_with_prices(&prices, 500.0);
        let p = ZScorePredictor::new(2.0, 19).predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Sell);
        assert!(*p.features.get("z_score").unwrap() > 2.0);
    }

    #[tokio::test]
    async fn price_far_below_mean_signals_buy_reversion() {
        let prices: Vec<f64> = (0..19).map(|i| 99.0 + (i % 3) as f64).collect();
        let ctx = ctx_with_prices(&prices, -300.0);
        let p = ZScorePredictor::new(2.0, 19).predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Buy);
    }

    #[tokio::test]
    async fn price_within_entry_band_holds() {
        let mut prices: Vec<f64> = (0..19).map(|i| 100.0 + (i % 3) as f64).collect();
        prices.push(101.0);
        let ctx = ctx_with_prices(&prices, 101.0);
        let p = ZScorePredictor::new(3.0, 20).predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
    }

    #[tokio::test]
    async fn only_the_trailing_lookback_window_is_used() {
        // A wild spike far outside the lookback window must not affect the
        // mean/std computed from the most recent `lookback` points.
        let mut prices = vec![9999.0, 9999.0]; // decoy, older than the window
        prices.extend(std::iter::repeat_n(100.0, 5));
        let ctx = ctx_with_prices(&prices, 200.0);
        let p = ZScorePredictor::new(2.0, 5).predict(&ctx).await.unwrap();
        // Window (last 5) is all 100.0 -> zero variance -> Hold, proving only the
        // trailing `lookback` slice feeds the stats, not the decoy spike.
        assert_eq!(p.action, Action::Hold);
        assert_eq!(p.rationale, "no variance");
    }
}

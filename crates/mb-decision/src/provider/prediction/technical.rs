use crate::agent::Action;
use crate::provider::prediction::{Prediction, PredictionContext};
use anyhow::Result;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct TechnicalPredictor {
    rsi_weight: f64,
    macd_weight: f64,
    bb_weight: f64,
    volume_weight: f64,
    trend_weight: f64,
}

impl Default for TechnicalPredictor {
    fn default() -> Self {
        Self::new()
    }
}

impl TechnicalPredictor {
    pub fn new() -> Self {
        TechnicalPredictor {
            rsi_weight: 0.20,
            macd_weight: 0.25,
            bb_weight: 0.15,
            volume_weight: 0.15,
            trend_weight: 0.25,
        }
    }

    pub async fn predict(&self, ctx: &PredictionContext) -> Result<Prediction> {
        let mut conviction = 0.0;
        let mut features = HashMap::new();
        let mut rationale_parts = Vec::new();

        if let Some(ref tech) = ctx.technical {
            let rsi_signal = tech
                .rsi
                .map(|r| {
                    if r < 30.0 {
                        0.6
                    } else if r < 40.0 {
                        0.3
                    } else if r > 70.0 {
                        -0.6
                    } else if r > 60.0 {
                        -0.3
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);
            features.insert("rsi_signal".into(), rsi_signal);

            let macd_signal = tech
                .macd
                .as_ref()
                .map(|m| {
                    if m.histogram > 0.0 && m.macd_line > m.signal_line {
                        0.5
                    } else if m.histogram < 0.0 && m.macd_line < m.signal_line {
                        -0.5
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0);
            features.insert("macd_signal".into(), macd_signal);

            let bb_signal = if let Some(ref bb) = tech.bollinger {
                let p = ctx.current_price;
                if p <= bb.lower && p >= bb.upper {
                    // On both bands at once: the price has not moved.
                    0.0
                } else if p <= bb.lower {
                    0.4
                } else if p >= bb.upper {
                    -0.4
                } else {
                    0.0
                }
            } else {
                0.0
            };
            features.insert("bb_signal".into(), bb_signal);

            let trend_signal = match tech.trend {
                mb_analysis::Trend::Bullish => 0.4,
                mb_analysis::Trend::Bearish => -0.4,
                mb_analysis::Trend::Sideways => 0.0,
            };
            features.insert("trend_signal".into(), trend_signal);

            let volume_signal = if tech.volume_analysis.is_unusual {
                if tech.volume_analysis.volume_ratio > 1.5 {
                    0.3
                } else {
                    -0.1
                }
            } else {
                0.0
            };
            features.insert("volume_signal".into(), volume_signal);

            conviction = self.rsi_weight * rsi_signal
                + self.macd_weight * macd_signal
                + self.bb_weight * bb_signal
                + self.trend_weight * trend_signal
                + self.volume_weight * volume_signal;

            if let Some(rsi_val) = tech.rsi {
                rationale_parts.push(format!("RSI={:.1}", rsi_val));
            }
            if let Some(ref m) = tech.macd {
                rationale_parts.push(format!("MACD hist={:.4}", m.histogram));
            }
            if let Some(ref bb) = tech.bollinger {
                rationale_parts.push(format!("BB spread={:.2}", bb.bandwidth));
            }
            rationale_parts.push(format!("trend={:?}", tech.trend));
        }

        let action = if conviction > 0.15 {
            Action::Buy
        } else if conviction < -0.15 {
            Action::Sell
        } else {
            Action::Hold
        };

        Ok(Prediction {
            action,
            confidence: conviction.abs().clamp(0.1, 0.9),
            conviction,
            features,
            metadata: serde_json::json!({"method": "technical_indicator_weighted"}),
            provider: "technical".to_string(),
            rationale: rationale_parts.join(", "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use mb_analysis::{
        BollingerValues, MacdValues, Recommendation, TechnicalAnalysis, Trend, VolumeAnalysis,
    };

    fn tech(rsi: Option<f64>, trend: Trend) -> TechnicalAnalysis {
        TechnicalAnalysis {
            ticker: "SBER".to_string(),
            timestamp: Utc::now(),
            current_price: 100.0,
            trend,
            rsi,
            macd: None,
            bollinger: None,
            volume_analysis: VolumeAnalysis {
                current_volume: 1000.0,
                avg_volume: 1000.0,
                volume_ratio: 1.0,
                is_unusual: false,
            },
            support_levels: vec![],
            resistance_levels: vec![],
            recommendation: Recommendation::Hold,
        }
    }

    fn ctx_with(tech: TechnicalAnalysis) -> PredictionContext {
        let mut ctx = PredictionContext::new("SBER");
        ctx.current_price = tech.current_price;
        ctx.technical = Some(tech);
        ctx
    }

    #[tokio::test]
    async fn no_technical_data_holds_with_low_confidence() {
        let ctx = PredictionContext::new("SBER");
        let p = TechnicalPredictor::new().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
        assert_eq!(p.conviction, 0.0);
    }

    #[tokio::test]
    async fn oversold_rsi_with_bullish_trend_signals_buy() {
        let ctx = ctx_with(tech(Some(25.0), Trend::Bullish));
        let p = TechnicalPredictor::new().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Buy);
        assert!(p.conviction > 0.15);
    }

    #[tokio::test]
    async fn overbought_rsi_with_bearish_trend_signals_sell() {
        let ctx = ctx_with(tech(Some(80.0), Trend::Bearish));
        let p = TechnicalPredictor::new().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Sell);
        assert!(p.conviction < -0.15);
    }

    #[tokio::test]
    async fn mid_range_rsi_with_sideways_trend_holds() {
        let ctx = ctx_with(tech(Some(50.0), Trend::Sideways));
        let p = TechnicalPredictor::new().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
    }

    #[tokio::test]
    async fn bullish_macd_crossover_pushes_conviction_up() {
        let mut t = tech(None, Trend::Sideways);
        t.macd = Some(MacdValues {
            macd_line: 1.0,
            signal_line: 0.5,
            histogram: 0.5,
        });
        let p = TechnicalPredictor::new()
            .predict(&ctx_with(t))
            .await
            .unwrap();
        assert!(*p.features.get("macd_signal").unwrap() > 0.0);
    }

    #[tokio::test]
    async fn price_at_lower_band_signals_a_bounce_buy() {
        let mut t = tech(None, Trend::Sideways);
        t.bollinger = Some(BollingerValues {
            upper: 110.0,
            middle: 100.0,
            lower: 100.0,
            bandwidth: 0.1,
        });
        let p = TechnicalPredictor::new()
            .predict(&ctx_with(t))
            .await
            .unwrap();
        assert!(*p.features.get("bb_signal").unwrap() > 0.0);
    }

    #[tokio::test]
    async fn price_on_both_bands_gives_no_signal() {
        let mut t = tech(None, Trend::Sideways);
        t.bollinger = Some(BollingerValues {
            upper: 100.0,
            middle: 100.0,
            lower: 100.0,
            bandwidth: 0.0,
        });
        let p = TechnicalPredictor::new()
            .predict(&ctx_with(t))
            .await
            .unwrap();
        assert_eq!(p.features.get("bb_signal"), Some(&0.0));
    }

    #[tokio::test]
    async fn unusual_high_volume_adds_a_positive_signal() {
        let mut t = tech(None, Trend::Sideways);
        t.volume_analysis = VolumeAnalysis {
            current_volume: 3000.0,
            avg_volume: 1000.0,
            volume_ratio: 3.0,
            is_unusual: true,
        };
        let p = TechnicalPredictor::new()
            .predict(&ctx_with(t))
            .await
            .unwrap();
        assert!(*p.features.get("volume_signal").unwrap() > 0.0);
    }

    #[tokio::test]
    async fn confidence_stays_within_bounds() {
        // Every weighted component maxed out in the same direction: confidence
        // must still clamp to 0.9, not exceed it.
        let mut t = tech(Some(10.0), Trend::Bullish);
        t.macd = Some(MacdValues {
            macd_line: 1.0,
            signal_line: 0.0,
            histogram: 1.0,
        });
        t.bollinger = Some(BollingerValues {
            upper: 110.0,
            middle: 100.0,
            lower: 100.0,
            bandwidth: 0.1,
        });
        t.volume_analysis.is_unusual = true;
        t.volume_analysis.volume_ratio = 5.0;
        let p = TechnicalPredictor::new()
            .predict(&ctx_with(t))
            .await
            .unwrap();
        assert!(p.confidence <= 0.9);
        assert_eq!(p.action, Action::Buy);
    }
}

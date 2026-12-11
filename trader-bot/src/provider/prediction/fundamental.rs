use crate::agent::Action;
use crate::analysis::CompanyRating;
use crate::provider::prediction::{Prediction, PredictionContext};
use anyhow::Result;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct FundamentalPredictor {
    rating_weight: f64,
    pe_weight: f64,
    roe_weight: f64,
    growth_weight: f64,
}

impl Default for FundamentalPredictor {
    fn default() -> Self {
        Self::new()
    }
}

impl FundamentalPredictor {
    pub fn new() -> Self {
        FundamentalPredictor {
            rating_weight: 0.35,
            pe_weight: 0.20,
            roe_weight: 0.25,
            growth_weight: 0.20,
        }
    }

    pub async fn predict(&self, ctx: &PredictionContext) -> Result<Prediction> {
        let mut conviction = 0.0;
        let mut features = HashMap::new();
        let mut rationale_parts = Vec::new();

        if let Some(ref fund) = ctx.fundamental {
            let rating_signal = match fund.rating {
                CompanyRating::Excellent => 0.6,
                CompanyRating::Good => 0.3,
                CompanyRating::Fair => 0.0,
                CompanyRating::Poor => -0.3,
                CompanyRating::VeryPoor => -0.6,
            };
            features.insert("rating_signal".into(), rating_signal);
            rationale_parts.push(format!("rating={:?}", fund.rating));

            let pe_signal = fund
                .valuation
                .pe_ratio
                .map(|pe| {
                    if pe < 0.0 {
                        0.0
                    } else if pe < 10.0 {
                        0.3
                    } else if pe < 20.0 {
                        0.1
                    } else if pe < 30.0 {
                        -0.1
                    } else {
                        -0.3
                    }
                })
                .unwrap_or(0.0);
            features.insert("pe_signal".into(), pe_signal);

            let roe_signal = fund
                .profitability
                .roe
                .map(|roe| {
                    if roe > 20.0 {
                        0.4
                    } else if roe > 10.0 {
                        0.2
                    } else if roe > 5.0 {
                        0.0
                    } else {
                        -0.2
                    }
                })
                .unwrap_or(0.0);
            features.insert("roe_signal".into(), roe_signal);

            let growth_signal = fund
                .growth
                .revenue_growth_yoy
                .map(|g| {
                    if g > 20.0 {
                        0.4
                    } else if g > 10.0 {
                        0.2
                    } else if g > 0.0 {
                        0.0
                    } else {
                        -0.3
                    }
                })
                .unwrap_or(0.0);
            features.insert("growth_signal".into(), growth_signal);

            conviction = self.rating_weight * rating_signal
                + self.pe_weight * pe_signal
                + self.roe_weight * roe_signal
                + self.growth_weight * growth_signal;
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
            metadata: serde_json::json!({"method": "fundamental_weighted"}),
            provider: "fundamental".to_string(),
            rationale: rationale_parts.join(", "),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::fundamental::{
        FinancialHealthMetrics, FundamentalAnalysis, GrowthMetrics, ProfitabilityMetrics,
        ValuationMetrics,
    };

    fn fund(rating: CompanyRating) -> FundamentalAnalysis {
        FundamentalAnalysis {
            ticker: "SBER".to_string(),
            company_name: "Sberbank".to_string(),
            market_cap: Some(1_000_000.0),
            valuation: ValuationMetrics::default(),
            profitability: ProfitabilityMetrics::default(),
            financial_health: FinancialHealthMetrics::default(),
            growth: GrowthMetrics::default(),
            dividends: None,
            overall_score: 50.0,
            rating,
            key_risks: vec![],
            key_strengths: vec![],
        }
    }

    fn ctx_with(fund: FundamentalAnalysis) -> PredictionContext {
        let mut ctx = PredictionContext::new("SBER");
        ctx.fundamental = Some(fund);
        ctx
    }

    #[tokio::test]
    async fn no_fundamental_data_holds() {
        let ctx = PredictionContext::new("SBER");
        let p = FundamentalPredictor::new().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
        assert_eq!(p.conviction, 0.0);
    }

    #[tokio::test]
    async fn excellent_rating_alone_signals_buy() {
        let p = FundamentalPredictor::new()
            .predict(&ctx_with(fund(CompanyRating::Excellent)))
            .await
            .unwrap();
        assert_eq!(p.action, Action::Buy);
    }

    #[tokio::test]
    async fn very_poor_rating_alone_signals_sell() {
        let p = FundamentalPredictor::new()
            .predict(&ctx_with(fund(CompanyRating::VeryPoor)))
            .await
            .unwrap();
        assert_eq!(p.action, Action::Sell);
    }

    #[tokio::test]
    async fn fair_rating_with_no_other_metrics_holds() {
        let p = FundamentalPredictor::new()
            .predict(&ctx_with(fund(CompanyRating::Fair)))
            .await
            .unwrap();
        assert_eq!(p.action, Action::Hold);
    }

    #[tokio::test]
    async fn cheap_pe_and_high_roe_reinforce_a_good_rating() {
        let mut f = fund(CompanyRating::Good);
        f.valuation.pe_ratio = Some(8.0);
        f.profitability.roe = Some(25.0);
        f.growth.revenue_growth_yoy = Some(30.0);
        let p = FundamentalPredictor::new()
            .predict(&ctx_with(f))
            .await
            .unwrap();
        assert_eq!(p.action, Action::Buy);
        assert!(*p.features.get("pe_signal").unwrap() > 0.0);
        assert!(*p.features.get("roe_signal").unwrap() > 0.0);
        assert!(*p.features.get("growth_signal").unwrap() > 0.0);
    }

    #[tokio::test]
    async fn negative_pe_is_treated_as_neutral_not_penalised() {
        let mut f = fund(CompanyRating::Fair);
        f.valuation.pe_ratio = Some(-5.0);
        let p = FundamentalPredictor::new()
            .predict(&ctx_with(f))
            .await
            .unwrap();
        assert_eq!(*p.features.get("pe_signal").unwrap(), 0.0);
    }

    #[tokio::test]
    async fn declining_revenue_drags_conviction_down() {
        let mut f = fund(CompanyRating::Fair);
        f.growth.revenue_growth_yoy = Some(-15.0);
        let p = FundamentalPredictor::new()
            .predict(&ctx_with(f))
            .await
            .unwrap();
        assert!(*p.features.get("growth_signal").unwrap() < 0.0);
    }
}

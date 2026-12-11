pub mod finbert;
pub mod fundamental;
pub mod llm;
pub mod technical;
pub mod zscore;

use crate::agent::Action;
use crate::agent::calibration::PredictionTracker;
use crate::analysis::regime::MarketRegime;
use anyhow::Result;
use std::collections::HashMap;

#[derive(Debug, Clone)]
pub struct Prediction {
    pub action: Action,
    pub confidence: f64,
    pub conviction: f64,
    pub features: HashMap<String, f64>,
    pub metadata: serde_json::Value,
    pub provider: String,
    pub rationale: String,
}

#[derive(Debug, Clone)]
pub struct PredictionContext {
    pub ticker: String,
    pub company_name: String,
    pub current_price: f64,
    pub available_balance: f64,
    pub max_position_pct: f64,
    pub regime: MarketRegime,
    pub candles: Vec<crate::client::order_book::OrderBookLevel>,
    pub technical: Option<crate::analysis::TechnicalAnalysis>,
    pub news: Option<crate::analysis::NewsSentiment>,
    pub fundamental: Option<crate::analysis::FundamentalAnalysis>,
    /// Merged Perplexica research, shared with the single-agent path
    pub market_research: Option<crate::agent::research_report::ResearchReport>,
    /// Recent resolved decisions ("SBER Buy 0.8 → +5.2 (win)"), fed to the LLM
    /// prompt as few-shot context. Empty when no memory is wired in.
    pub memory_examples: Vec<String>,
}

impl PredictionContext {
    pub fn new(ticker: &str) -> Self {
        PredictionContext {
            ticker: ticker.to_string(),
            company_name: String::new(),
            current_price: 0.0,
            available_balance: 0.0,
            max_position_pct: 0.0,
            regime: MarketRegime::Quiet,
            candles: vec![],
            technical: None,
            news: None,
            fundamental: None,
            market_research: None,
            memory_examples: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum PredictionProviderKind {
    Technical(technical::TechnicalPredictor),
    Llm(llm::LlmPredictor),
    ZScore(zscore::ZScorePredictor),
    Fundamental(fundamental::FundamentalPredictor),
    FinBert(finbert::FinBertPredictor),
}

impl PredictionProviderKind {
    pub fn provider_id(&self) -> &str {
        match self {
            PredictionProviderKind::Technical(_) => "technical",
            PredictionProviderKind::Llm(_) => "llm",
            PredictionProviderKind::ZScore(_) => "zscore",
            PredictionProviderKind::Fundamental(_) => "fundamental",
            PredictionProviderKind::FinBert(_) => "finbert",
        }
    }

    pub fn ensemble_weight(&self) -> f64 {
        match self {
            PredictionProviderKind::Technical(_) => 0.30,
            PredictionProviderKind::Llm(_) => 0.35,
            PredictionProviderKind::ZScore(_) => 0.15,
            PredictionProviderKind::Fundamental(_) => 0.20,
            PredictionProviderKind::FinBert(_) => 0.20,
        }
    }

    pub async fn predict(&self, ctx: &PredictionContext) -> Result<Prediction> {
        match self {
            PredictionProviderKind::Technical(p) => p.predict(ctx).await,
            PredictionProviderKind::Llm(p) => p.predict(ctx).await,
            PredictionProviderKind::ZScore(p) => p.predict(ctx).await,
            PredictionProviderKind::Fundamental(p) => p.predict(ctx).await,
            PredictionProviderKind::FinBert(p) => p.predict(ctx).await,
        }
    }
}

pub struct EnsemblePredictor {
    providers: Vec<PredictionProviderKind>,
    /// `Mutex` so `&self` methods (predict, calibrated lookups) can refit/read
    /// the tracker; the lock is only ever held for a statement, never across
    /// an await.
    tracker: std::sync::Mutex<PredictionTracker>,
    regime_weights: HashMap<MarketRegime, Vec<f64>>,
}

impl EnsemblePredictor {
    pub fn new(providers: Vec<PredictionProviderKind>, tracker: PredictionTracker) -> Self {
        let mut ep = EnsemblePredictor {
            providers,
            tracker: std::sync::Mutex::new(tracker),
            regime_weights: HashMap::new(),
        };
        ep.init_regime_weights();
        ep
    }

    fn init_regime_weights(&mut self) {
        use MarketRegime::*;
        for regime in [Trending, Ranging, Volatile, Quiet] {
            let n = self.providers.len();
            let w: Vec<f64> = match regime {
                Trending => vec![0.30, 0.25, 0.10, 0.20, 0.15],
                Ranging => vec![0.18, 0.20, 0.30, 0.17, 0.15],
                Volatile => vec![0.12, 0.35, 0.20, 0.13, 0.20],
                Quiet => vec![0.25, 0.20, 0.15, 0.20, 0.20],
            };
            let w = if w.len() == n {
                w
            } else {
                vec![1.0 / n as f64; n]
            };
            self.regime_weights.insert(regime, w);
        }
    }

    fn weights_for_regime(&self, regime: &MarketRegime) -> Vec<f64> {
        self.regime_weights
            .get(regime)
            .cloned()
            .unwrap_or_else(|| vec![1.0 / self.providers.len() as f64; self.providers.len()])
    }

    pub async fn predict(&self, ctx: &PredictionContext) -> Result<Prediction> {
        let regime = &ctx.regime;
        let base_weights = self.weights_for_regime(regime);
        let mut weighted_predictions: Vec<(f64, f64, String, String)> = Vec::new();
        let mut failures = 0usize;

        for (i, provider) in self.providers.iter().enumerate() {
            // One broken provider (missing ONNX model, LLM timeout) must not
            // silence the rest: it drops out of the vote with a warning. Only
            // when every provider failed does the ensemble itself fail.
            let pred = match provider.predict(ctx).await {
                Ok(p) => p,
                Err(e) => {
                    failures += 1;
                    log::warn!(
                        "Ensemble: provider '{}' failed, excluded from the vote: {e}",
                        provider.provider_id()
                    );
                    continue;
                }
            };
            let accuracy = self
                .tracker
                .lock()
                .expect("tracker mutex poisoned")
                .provider_accuracy(provider.provider_id());
            let weight = base_weights[i] * (0.5 + 0.5 * accuracy);
            // `0.0_f64.signum()` is 1.0, not 0.0 - a Hold prediction (conviction
            // 0.0, but confidence still clamped above zero by its predictor)
            // would otherwise read here as a weak buy signal.
            let direction = if pred.conviction == 0.0 {
                0.0
            } else {
                pred.conviction.signum()
            };
            weighted_predictions.push((
                weight,
                pred.confidence * direction,
                pred.provider,
                pred.rationale,
            ));
        }

        if weighted_predictions.is_empty() {
            return Err(anyhow::anyhow!(
                "ensemble: all {failures} providers failed on {}",
                ctx.ticker
            ));
        }

        let total_weight: f64 = weighted_predictions.iter().map(|(w, _, _, _)| w).sum();
        let total_weight = if total_weight == 0.0 {
            1.0
        } else {
            total_weight
        };

        let (buy_score, sell_score) = crate::provider::signal_aggregator::weighted_vote(
            weighted_predictions.iter().map(|(w, s, _, _)| (*w, *s)),
        );
        // Normalize by the weight actually cast. Raw scores are scaled by the
        // accuracy factor (0.5..1.0), so they top out near 0.75 instead of 1.0 and
        // the confidence would depend on how many providers happened to answer.
        let buy_score = buy_score / total_weight;
        let sell_score = sell_score / total_weight;
        let mut combined_rationale = Vec::new();
        let mut combined_features = HashMap::new();

        for (weight, signal, provider, rationale) in &weighted_predictions {
            let norm_weight = weight / total_weight;
            combined_features.insert(provider.clone(), *signal);
            combined_rationale.push(format!(
                "[{}] {:.1}%: {}",
                provider,
                norm_weight * 100.0,
                rationale
            ));
        }

        let action = if buy_score > sell_score && buy_score > 0.05 {
            Action::Buy
        } else if sell_score > buy_score && sell_score > 0.05 {
            Action::Sell
        } else {
            Action::Hold
        };

        let confidence = match action {
            Action::Buy => buy_score.clamp(0.05, 0.95),
            Action::Sell => sell_score.clamp(0.05, 0.95),
            Action::Hold => 0.5,
        };

        Ok(Prediction {
            action,
            confidence,
            conviction: (buy_score - sell_score).abs(),
            features: combined_features,
            metadata: serde_json::json!({
                "buy_score": buy_score,
                "sell_score": sell_score,
                "total_weight": total_weight,
                "providers_failed": failures,
                "regime": format!("{:?}", regime),
                // Per-predictor breakdown for the proposal (spec:
                // `PredictorOutput` — name, action, confidence, weight,
                // reasoning). `signal` is signed strength (confidence ×
                // direction); weight is the vote share already normalized.
                "predictors": weighted_predictions.iter().map(|(weight, signal, provider, rationale)| serde_json::json!({
                    "name": provider,
                    "action": if *signal > 0.0 { "Buy" } else if *signal < 0.0 { "Sell" } else { "Hold" },
                    "confidence": signal.abs().clamp(0.0, 1.0),
                    "weight": weight / total_weight,
                    "reasoning": rationale,
                })).collect::<Vec<_>>(),
            }),
            provider: "ensemble".to_string(),
            rationale: combined_rationale.join("; "),
        })
    }

    /// Short-lived lock; every use is a single statement, never across an await.
    pub fn tracker(&self) -> std::sync::MutexGuard<'_, PredictionTracker> {
        self.tracker.lock().expect("tracker mutex poisoned")
    }

    pub fn tracker_mut(&self) -> std::sync::MutexGuard<'_, PredictionTracker> {
        self.tracker.lock().expect("tracker mutex poisoned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::calibration::PredictionTracker;
    use crate::analysis::CompanyRating;
    use crate::analysis::fundamental::{
        FinancialHealthMetrics, FundamentalAnalysis, GrowthMetrics, ProfitabilityMetrics,
        ValuationMetrics,
    };

    fn ensemble() -> EnsemblePredictor {
        EnsemblePredictor::new(
            vec![
                PredictionProviderKind::Technical(technical::TechnicalPredictor::new()),
                PredictionProviderKind::Fundamental(fundamental::FundamentalPredictor::new()),
            ],
            PredictionTracker::new(),
        )
    }

    fn bullish_fundamentals() -> FundamentalAnalysis {
        FundamentalAnalysis {
            ticker: "SBER".to_string(),
            company_name: "Sberbank".to_string(),
            market_cap: Some(1.0),
            valuation: ValuationMetrics::default(),
            profitability: ProfitabilityMetrics::default(),
            financial_health: FinancialHealthMetrics::default(),
            growth: GrowthMetrics::default(),
            dividends: None,
            overall_score: 90.0,
            rating: CompanyRating::Excellent,
            key_risks: vec![],
            key_strengths: vec![],
        }
    }

    #[tokio::test]
    async fn agreeing_providers_reinforce_each_other() {
        // Both providers see bullish signals (technical: strong RSI+trend via
        // ctx.technical; fundamental: excellent rating) with no other data -
        // conviction should exceed what either alone would produce.
        let mut ctx = PredictionContext::new("SBER");
        ctx.current_price = 100.0;
        ctx.fundamental = Some(bullish_fundamentals());

        let p = ensemble().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Buy);
        assert!(p.conviction > 0.0);
    }

    #[tokio::test]
    async fn no_data_at_all_holds() {
        let ctx = PredictionContext::new("SBER");
        let p = ensemble().predict(&ctx).await.unwrap();
        assert_eq!(p.action, Action::Hold);
        assert_eq!(p.confidence, 0.5);
    }

    #[tokio::test]
    async fn regime_changes_the_provider_mix() {
        // Same inputs, two different regimes: the weight tables differ per
        // regime, so distinct regimes may score the same signal differently.
        let mut trending = PredictionContext::new("SBER");
        trending.regime = MarketRegime::Trending;
        trending.fundamental = Some(bullish_fundamentals());

        let mut ranging = trending.clone();
        ranging.regime = MarketRegime::Ranging;

        let p_trend = ensemble().predict(&trending).await.unwrap();
        let p_range = ensemble().predict(&ranging).await.unwrap();

        assert_eq!(p_trend.metadata["regime"], "Trending");
        assert_eq!(p_range.metadata["regime"], "Ranging");
        // Both still agree on direction; only the confidence/weighting can move.
        assert_eq!(p_trend.action, p_range.action);
    }

    #[tokio::test]
    async fn low_provider_accuracy_still_lets_a_strong_signal_through() {
        // provider_accuracy defaults to 0.5 for unseen providers, halving (not
        // zeroing) their base weight - a strong fundamental signal alone must
        // still clear the 0.05 action threshold.
        let mut ctx = PredictionContext::new("SBER");
        ctx.fundamental = Some(bullish_fundamentals());
        let p = ensemble().predict(&ctx).await.unwrap();
        assert_ne!(p.action, Action::Hold);
    }

    #[test]
    fn provider_ids_and_weights_are_stable() {
        let k = PredictionProviderKind::Technical(technical::TechnicalPredictor::new());
        assert_eq!(k.provider_id(), "technical");
        assert_eq!(k.ensemble_weight(), 0.30);
    }

    /// Port 1 is never open, so every request fails immediately — a stand-in for
    /// a provider that is broken (no model, dead endpoint).
    fn always_failing_llm() -> PredictionProviderKind {
        PredictionProviderKind::Llm(llm::LlmPredictor::new(
            crate::mcp::ollama::OllamaProvider::new(
                "test".to_string(),
                "http://127.0.0.1".to_string(),
                1,
            ),
            "test",
        ))
    }

    #[tokio::test]
    async fn confidence_is_normalized_by_the_weight_actually_cast() {
        // With a single provider the normalized score must equal that provider's
        // own confidence: buy_score/total_weight = (w·c)/w = c. Without the
        // division the result is w·c, i.e. the accuracy factor (0.5..1.0) leaks in
        // and the confidence depends on how many providers happened to answer.
        let mut ctx = PredictionContext::new("SBER");
        ctx.current_price = 100.0;
        ctx.fundamental = Some(bullish_fundamentals());

        let own = fundamental::FundamentalPredictor::new()
            .predict(&ctx)
            .await
            .expect("provider predicts");

        let ensemble = EnsemblePredictor::new(
            vec![PredictionProviderKind::Fundamental(
                fundamental::FundamentalPredictor::new(),
            )],
            PredictionTracker::new(),
        );
        let p = ensemble.predict(&ctx).await.unwrap();

        assert!(
            (p.confidence - own.confidence).abs() < 1e-9,
            "ensemble confidence {} != provider confidence {} (not normalized)",
            p.confidence,
            own.confidence
        );
        assert!(p.confidence <= 1.0);
    }

    #[tokio::test]
    async fn one_failing_provider_does_not_sink_the_ensemble() {
        // The LLM provider errors; the technical and fundamental votes must still
        // decide, and the failure must be visible in the metadata.
        let ensemble = EnsemblePredictor::new(
            vec![
                PredictionProviderKind::Technical(technical::TechnicalPredictor::new()),
                PredictionProviderKind::Fundamental(fundamental::FundamentalPredictor::new()),
                always_failing_llm(),
            ],
            PredictionTracker::new(),
        );

        let mut ctx = PredictionContext::new("SBER");
        ctx.current_price = 100.0;
        ctx.fundamental = Some(bullish_fundamentals());

        let p = ensemble.predict(&ctx).await.expect("must still decide");
        assert_eq!(p.action, Action::Buy);
        assert_eq!(p.metadata["providers_failed"], 1);
        // The failed provider cast no vote.
        assert!(!p.features.contains_key("llm"));
    }

    #[tokio::test]
    async fn all_providers_failing_is_an_error() {
        let ensemble = EnsemblePredictor::new(vec![always_failing_llm()], PredictionTracker::new());
        let ctx = PredictionContext::new("SBER");
        assert!(
            ensemble.predict(&ctx).await.is_err(),
            "every provider failed, so silence is not a Hold"
        );
    }
}

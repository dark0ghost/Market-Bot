use crate::agent::DecisionMemory;
use crate::agent::PredictionTracker;
use crate::agent::{Action, DecisionContext};
use crate::analysis::regime::MarketRegime;
use crate::ml_inference::nlp::FinBertInference;
use crate::provider::prediction::EnsemblePredictor;
use crate::provider::prediction::finbert::FinBertPredictor;
use crate::provider::prediction::fundamental::FundamentalPredictor;
use crate::provider::prediction::llm::LlmPredictor;
use crate::provider::prediction::technical::TechnicalPredictor;
use crate::provider::prediction::zscore::ZScorePredictor;
use crate::provider::prediction::{Prediction, PredictionContext};
use anyhow::Result;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct AnalystProposal {
    pub action: Action,
    pub confidence: f64,
    pub conviction: f64,
    pub rationale: String,
    pub provider: String,
    pub prediction: Prediction,
}

#[derive(Debug, Clone)]
pub struct RiskAssessment {
    pub allowed: bool,
    pub max_position_pct: f64,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub risk_score: f64,
    pub rationale: String,
}

#[derive(Debug, Clone)]
pub struct SupervisorDecision {
    pub action: Action,
    pub confidence: f64,
    pub conviction: f64,
    pub proposal: AnalystProposal,
    pub risk: RiskAssessment,
    pub final_rationale: String,
}

pub struct AnalystAgent {
    ensemble: EnsemblePredictor,
    memory: DecisionMemory,
    /// Per-provider votes from the last `analyze`, kept so the caller can report
    /// the realized outcome back into the accuracy weights on position close.
    /// `Mutex` because `analyze` takes `&self` (it runs inside `&self::decide`).
    /// ponytail: plain std Mutex, never held across an await.
    last_votes: std::sync::Mutex<Vec<(String, f64, f64, Action)>>,
}

impl AnalystAgent {
    /// `finbert` accepts either an `Arc<FinBertInference>` or `None`; `None` runs
    /// the ensemble without the FinBERT provider instead of refusing to start —
    /// a missing `models/finbert/model.onnx` used to make the supervisor unusable
    /// rather than merely less informed.
    pub fn new(
        llm_provider: crate::mcp::ollama::OllamaProvider,
        model_name: &str,
        finbert: impl Into<Option<Arc<FinBertInference>>>,
    ) -> Self {
        let tracker = PredictionTracker::new();
        let mut providers = vec![
            crate::provider::prediction::PredictionProviderKind::Technical(
                TechnicalPredictor::new(),
            ),
            crate::provider::prediction::PredictionProviderKind::Llm(LlmPredictor::new(
                llm_provider,
                model_name,
            )),
            crate::provider::prediction::PredictionProviderKind::ZScore(ZScorePredictor::new(
                2.0, 20,
            )),
            crate::provider::prediction::PredictionProviderKind::Fundamental(
                FundamentalPredictor::new(),
            ),
        ];
        match finbert.into() {
            Some(inference) => providers.push(
                crate::provider::prediction::PredictionProviderKind::FinBert(
                    FinBertPredictor::new(inference),
                ),
            ),
            None => log::warn!(
                "Supervisor: no FinBERT model, running the ensemble without news sentiment"
            ),
        }
        AnalystAgent {
            ensemble: EnsemblePredictor::new(providers, tracker),
            memory: DecisionMemory::new(500),
            last_votes: std::sync::Mutex::new(Vec::new()),
        }
    }

    pub async fn analyze(&self, ctx: &DecisionContext) -> Result<AnalystProposal> {
        let mut pred_ctx = PredictionContext::new(&ctx.ticker);
        pred_ctx.company_name = ctx.company_name.clone();
        pred_ctx.current_price = ctx.current_price;
        pred_ctx.available_balance = ctx.available_balance;
        pred_ctx.max_position_pct = ctx.max_position_pct;
        pred_ctx.regime = ctx.market_regime;
        pred_ctx.candles = ctx.candles.clone();
        pred_ctx.technical = ctx.technical_analysis.clone();
        pred_ctx.news = ctx.news_sentiment.clone();
        pred_ctx.fundamental = ctx.fundamental_analysis.clone();
        pred_ctx.market_research = ctx.market_research.clone();

        let prediction = self.ensemble.predict(&pred_ctx).await?;

        // Remember each provider's vote so a later close can feed the accuracy
        // weights. `features` is provider → signed strength (confidence × direction),
        // which is all the ensemble exposes per provider.
        // ponytail: signed strength doubles as confidence and conviction here;
        // split them in the ensemble's output if calibration needs both.
        if let Ok(mut votes) = self.last_votes.lock() {
            votes.clear();
            votes.extend(prediction.features.iter().map(|(provider, &signal)| {
                let action = if signal > 0.0 {
                    Action::Buy
                } else if signal < 0.0 {
                    Action::Sell
                } else {
                    Action::Hold
                };
                (provider.clone(), signal.abs(), signal, action)
            }));
        }

        Ok(AnalystProposal {
            action: prediction.action.clone(),
            confidence: prediction.confidence,
            conviction: prediction.conviction,
            rationale: prediction.rationale.clone(),
            provider: "ensemble".to_string(),
            prediction,
        })
    }

    pub fn memory(&self) -> &DecisionMemory {
        &self.memory
    }

    pub fn memory_mut(&mut self) -> &mut DecisionMemory {
        &mut self.memory
    }
}

pub struct RiskAgent {
    max_position_pct: f64,
}

impl RiskAgent {
    pub fn new(max_position_pct: f64) -> Self {
        RiskAgent { max_position_pct }
    }

    /// Sizing caps are per-instrument config, so the same agent is reused across
    /// instruments and re-tuned before each decision.
    pub fn set_max_position_pct(&mut self, max_position_pct: f64) {
        self.max_position_pct = max_position_pct;
    }

    pub fn assess(&self, proposal: &AnalystProposal, ctx: &DecisionContext) -> RiskAssessment {
        let mut risk_score = 0.0;
        let mut reasons = Vec::new();

        if proposal.confidence < 0.3 {
            risk_score += 0.3;
            reasons.push("low confidence");
        }

        match ctx.market_regime {
            MarketRegime::Volatile => {
                risk_score += 0.2;
                reasons.push("volatile regime");
            }
            MarketRegime::Trending if proposal.conviction.abs() > 0.5 => {
                risk_score -= 0.1;
                reasons.push("strong trend conviction");
            }
            _ => {}
        }

        let price_volatility = ctx
            .technical_analysis
            .as_ref()
            .and_then(|t| t.rsi)
            .map(|rsi| {
                if !(30.0..=70.0).contains(&rsi) {
                    0.15
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        risk_score += price_volatility;

        let win_rate = proposal
            .prediction
            .metadata
            .get("total_weight")
            .and_then(|v: &serde_json::Value| v.as_f64())
            .map(|w: f64| if w < 0.3 { 0.1 } else { 0.0 })
            .unwrap_or(0.0);
        risk_score += win_rate;

        let allowed = risk_score < 0.6;
        let max_pos_pct = if allowed {
            self.max_position_pct * (1.0 - risk_score)
        } else {
            0.0
        };
        let stop_loss_pct = match proposal.action {
            Action::Buy | Action::Sell => 2.0 + risk_score * 3.0,
            Action::Hold => 0.0,
        };

        RiskAssessment {
            allowed,
            max_position_pct: max_pos_pct,
            stop_loss_pct,
            take_profit_pct: stop_loss_pct * 1.5,
            risk_score,
            rationale: reasons.join(", "),
        }
    }
}

pub struct SupervisorAgent {
    analyst: AnalystAgent,
    risk: RiskAgent,
}

impl SupervisorAgent {
    /// See [`AnalystAgent::new`]: passing `None` drops the sentiment provider
    /// rather than failing every tick.
    pub fn new(
        llm_provider: crate::mcp::ollama::OllamaProvider,
        model_name: &str,
        finbert: impl Into<Option<Arc<FinBertInference>>>,
        max_position_pct: f64,
    ) -> Self {
        SupervisorAgent {
            analyst: AnalystAgent::new(llm_provider, model_name, finbert),
            risk: RiskAgent::new(max_position_pct),
        }
    }

    /// Record a realized outcome for every provider that voted on a closed
    /// position. Without this the accuracy weights stay at their 0.5 default
    /// forever and the ensemble never learns which provider is worth listening to.
    ///
    /// Call once per closed position, from the runtime path that owns the broker.
    /// Re-tune the sizing cap for the instrument about to be analysed.
    pub fn set_max_position_pct(&mut self, max_position_pct: f64) {
        self.risk.set_max_position_pct(max_position_pct);
    }

    pub fn record_outcome(&mut self, correct: bool, pnl: Option<f64>) {
        let votes = match self.analyst.last_votes.lock() {
            Ok(v) => v.clone(),
            Err(e) => e.into_inner().clone(),
        };
        for (provider, confidence, conviction, action) in votes {
            self.analyst
                .ensemble
                .tracker_mut()
                .record_outcome(&provider, confidence, conviction, action, correct, pnl);
        }
    }

    pub async fn decide(&self, ctx: &DecisionContext) -> Result<SupervisorDecision> {
        let proposal = self.analyst.analyze(ctx).await?;
        let risk_assessment = self.risk.assess(&proposal, ctx);

        let (final_action, final_rationale) = if !risk_assessment.allowed {
            (
                Action::Hold,
                format!("Risk blocked: {}", risk_assessment.rationale),
            )
        } else if proposal.action == Action::Hold {
            (Action::Hold, "Analyst recommends hold".to_string())
        } else {
            (proposal.action.clone(), proposal.rationale.clone())
        };

        Ok(SupervisorDecision {
            action: final_action,
            confidence: if risk_assessment.allowed {
                proposal.confidence
            } else {
                0.0
            },
            conviction: if risk_assessment.allowed {
                proposal.conviction
            } else {
                0.0
            },
            proposal,
            risk: risk_assessment,
            final_rationale,
        })
    }

    pub fn analyst(&self) -> &AnalystAgent {
        &self.analyst
    }

    pub fn analyst_mut(&mut self) -> &mut AnalystAgent {
        &mut self.analyst
    }

    pub fn risk_agent(&self) -> &RiskAgent {
        &self.risk
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::technical::{Recommendation, TechnicalAnalysis, Trend, VolumeAnalysis};
    use chrono::Utc;
    use std::collections::HashMap;

    fn ctx(regime: MarketRegime, rsi: Option<f64>) -> DecisionContext {
        DecisionContext {
            ticker: "SBER".to_string(),
            company_name: "Sberbank".to_string(),
            current_price: 100.0,
            news_sentiment: None,
            technical_analysis: rsi.map(|r| TechnicalAnalysis {
                ticker: "SBER".to_string(),
                timestamp: Utc::now(),
                current_price: 100.0,
                trend: Trend::Sideways,
                rsi: Some(r),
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
            }),
            fundamental_analysis: None,
            available_balance: 100_000.0,
            current_position: None,
            risk_config: None,
            max_position_pct: 0.2,
            market_regime: regime,
            candles: vec![],
            market_research: None,
        }
    }

    fn proposal(action: Action, confidence: f64, conviction: f64) -> AnalystProposal {
        AnalystProposal {
            action: action.clone(),
            confidence,
            conviction,
            rationale: "test".to_string(),
            provider: "ensemble".to_string(),
            prediction: Prediction {
                action,
                confidence,
                conviction,
                features: HashMap::new(),
                metadata: serde_json::json!({}),
                provider: "ensemble".to_string(),
                rationale: "test".to_string(),
            },
        }
    }

    #[test]
    fn confident_buy_in_a_calm_market_is_allowed_at_full_size() {
        let risk = RiskAgent::new(0.2);
        let assessment = risk.assess(
            &proposal(Action::Buy, 0.8, 0.6),
            &ctx(MarketRegime::Quiet, Some(50.0)),
        );
        assert!(assessment.allowed);
        assert_eq!(assessment.max_position_pct, 0.2);
        assert!(assessment.stop_loss_pct > 0.0);
    }

    #[test]
    fn low_confidence_shrinks_position_but_does_not_block() {
        let risk = RiskAgent::new(0.2);
        let assessment = risk.assess(
            &proposal(Action::Buy, 0.2, 0.3),
            &ctx(MarketRegime::Quiet, Some(50.0)),
        );
        assert!(assessment.allowed);
        assert!(assessment.max_position_pct < 0.2);
    }

    #[test]
    fn volatile_regime_adds_risk_and_shrinks_position() {
        let risk = RiskAgent::new(0.2);
        let calm = risk.assess(
            &proposal(Action::Buy, 0.8, 0.6),
            &ctx(MarketRegime::Quiet, Some(50.0)),
        );
        let volatile = risk.assess(
            &proposal(Action::Buy, 0.8, 0.6),
            &ctx(MarketRegime::Volatile, Some(50.0)),
        );
        assert!(volatile.risk_score > calm.risk_score);
        assert!(volatile.max_position_pct < calm.max_position_pct);
    }

    #[test]
    fn extreme_rsi_adds_risk() {
        let risk = RiskAgent::new(0.2);
        let normal = risk.assess(
            &proposal(Action::Buy, 0.8, 0.6),
            &ctx(MarketRegime::Quiet, Some(50.0)),
        );
        let overbought = risk.assess(
            &proposal(Action::Buy, 0.8, 0.6),
            &ctx(MarketRegime::Quiet, Some(85.0)),
        );
        assert!(overbought.risk_score > normal.risk_score);
    }

    #[test]
    fn stacked_risk_factors_block_the_trade_at_the_threshold() {
        // Low confidence (+0.3) + volatile regime (+0.2) + extreme RSI (+0.15) = 0.65 >= 0.6.
        let risk = RiskAgent::new(0.2);
        let assessment = risk.assess(
            &proposal(Action::Buy, 0.1, 0.1),
            &ctx(MarketRegime::Volatile, Some(90.0)),
        );
        assert!(!assessment.allowed);
        assert_eq!(assessment.max_position_pct, 0.0);
    }

    #[test]
    fn hold_proposal_carries_no_stop_loss() {
        let risk = RiskAgent::new(0.2);
        let assessment = risk.assess(
            &proposal(Action::Hold, 0.5, 0.0),
            &ctx(MarketRegime::Quiet, Some(50.0)),
        );
        assert_eq!(assessment.stop_loss_pct, 0.0);
        assert_eq!(assessment.take_profit_pct, 0.0);
    }

    #[test]
    fn take_profit_is_always_one_point_five_times_the_stop_loss() {
        let risk = RiskAgent::new(0.2);
        let assessment = risk.assess(
            &proposal(Action::Sell, 0.8, -0.6),
            &ctx(MarketRegime::Quiet, Some(50.0)),
        );
        assert!((assessment.take_profit_pct - assessment.stop_loss_pct * 1.5).abs() < 1e-9);
    }

    // ─── supervisor ensemble ─────────────────────────────────────────

    /// Port 1 is never open, so the LLM provider fails immediately.
    fn dead_llm() -> crate::mcp::ollama::OllamaProvider {
        crate::mcp::ollama::OllamaProvider::new(
            "test".to_string(),
            "http://127.0.0.1".to_string(),
            1,
        )
    }

    fn ctx_with_data() -> DecisionContext {
        let mut ctx = ctx(MarketRegime::Quiet, Some(25.0));
        // Oversold RSI → the technical and z-score providers have something to say
        // even though the LLM provider is unreachable.
        ctx.candles = (0..30)
            .map(|i| crate::client::order_book::OrderBookLevel {
                price: 100.0 - i as f64,
                quantity: 1,
            })
            .collect();
        ctx
    }

    #[test]
    fn a_missing_finbert_model_does_not_panic_the_supervisor() {
        // Regression: no models/finbert/model.onnx used to abort account startup
        // and error on every tick. Passing None must simply drop the provider.
        let supervisor = SupervisorAgent::new(dead_llm(), "test", None, 0.2);
        assert_eq!(supervisor.risk_agent().max_position_pct, 0.2);
    }

    #[tokio::test]
    async fn ensemble_decides_without_finbert_and_survives_a_dead_provider() {
        // Two degradations at once: no FinBERT at all, and an unreachable LLM.
        // The remaining providers must still produce a decision.
        let supervisor = SupervisorAgent::new(dead_llm(), "test", None, 0.2);
        let decision = supervisor
            .decide(&ctx_with_data())
            .await
            .expect("must still decide");
        assert!(!decision.final_rationale.is_empty());
    }

    #[tokio::test]
    async fn record_outcome_moves_the_provider_accuracy() {
        // Before this hook existed the accuracy weights stayed at the 0.5 default
        // forever, so the ensemble could never learn which provider to trust.
        let mut supervisor = SupervisorAgent::new(dead_llm(), "test", None, 0.2);
        supervisor.decide(&ctx_with_data()).await.expect("decides");

        let before = supervisor
            .analyst()
            .ensemble
            .tracker()
            .provider_accuracy("technical");
        supervisor.record_outcome(true, Some(5.0));
        let after_correct = supervisor
            .analyst()
            .ensemble
            .tracker()
            .provider_accuracy("technical");

        assert!(
            after_correct > before,
            "a correct outcome must raise accuracy ({before} -> {after_correct})"
        );

        supervisor.record_outcome(false, Some(-5.0));
        let after_wrong = supervisor
            .analyst()
            .ensemble
            .tracker()
            .provider_accuracy("technical");
        assert!(
            after_wrong < after_correct,
            "a wrong outcome must lower accuracy ({after_correct} -> {after_wrong})"
        );
    }

    #[test]
    fn record_outcome_without_a_prior_decision_is_a_noop() {
        // Closing a position opened before this process started leaves no votes.
        let mut supervisor = SupervisorAgent::new(dead_llm(), "test", None, 0.2);
        supervisor.record_outcome(true, None);
        assert_eq!(
            supervisor
                .analyst()
                .ensemble
                .tracker()
                .provider_accuracy("technical"),
            0.5,
            "no votes recorded, so accuracy stays at the default"
        );
    }
}

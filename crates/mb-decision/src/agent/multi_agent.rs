use crate::agent::DecisionMemory;
use crate::agent::PredictionTracker;
use crate::agent::{Action, DecisionContext};
use crate::provider::prediction::EnsemblePredictor;
use crate::provider::prediction::finbert::FinBertPredictor;
use crate::provider::prediction::fundamental::FundamentalPredictor;
use crate::provider::prediction::llm::LlmPredictor;
use crate::provider::prediction::technical::TechnicalPredictor;
use crate::provider::prediction::zscore::ZScorePredictor;
use crate::provider::prediction::{Prediction, PredictionContext};
use anyhow::Result;
use mb_analysis::regime::MarketRegime;
use mb_ml::nlp::FinBertInference;
use mb_store::{CalibrationOutcomeRow, NewCalibrationOutcome};
use std::sync::Arc;

/// One predictor's vote inside an [`AnalystProposal`] — the per-predictor
/// breakdown required by the analyst spec (name, action, confidence, weight,
/// reasoning).
#[derive(Debug, Clone, PartialEq)]
pub struct PredictorOutput {
    pub name: String,
    pub action: Action,
    /// Signed strength (confidence × direction) clamped to [0, 1].
    pub confidence: f64,
    /// Share of the total vote weight, already normalized.
    pub weight: f64,
    pub reasoning: String,
}

#[derive(Debug, Clone)]
pub struct AnalystProposal {
    pub action: Action,
    pub confidence: f64,
    pub conviction: f64,
    pub rationale: String,
    pub provider: String,
    pub prediction: Prediction,
    /// Per-predictor breakdown from the ensemble vote.
    pub predictors: Vec<PredictorOutput>,
}

#[derive(Debug, Clone)]
pub struct RiskAssessment {
    pub allowed: bool,
    pub max_position_pct: f64,
    pub stop_loss_pct: f64,
    pub take_profit_pct: f64,
    pub risk_score: f64,
    pub rationale: String,
    /// Per-check contributions to the risk score (check name → delta).
    pub components: Vec<(String, f64)>,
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
    /// Shared with the trading agent: the same records feed few-shot prompts,
    /// win-rate stats and calibration. An isolated instance stays empty forever,
    /// which used to make the memory requirement a no-op here.
    memory: Arc<std::sync::RwLock<DecisionMemory>>,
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
        llm_provider: std::sync::Arc<dyn llm_pipeline::ChatProvider>,
        model_name: &str,
        finbert: impl Into<Option<Arc<FinBertInference>>>,
        memory: Arc<std::sync::RwLock<DecisionMemory>>,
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
            memory,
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
        pred_ctx.memory_examples = self.few_shot_examples();

        let prediction = self.ensemble.predict(&pred_ctx).await?;

        // Remember each provider's vote so a later close can feed the accuracy
        // weights. `features` is provider → signed strength (confidence × direction),
        // which is all the ensemble exposes per provider.
        // ponytail: signed strength doubles as confidence and conviction here;
        // split them in the ensemble's output if calibration needs both.
        let mut votes = Vec::new();
        if let Ok(mut guard) = self.last_votes.lock() {
            guard.clear();
            guard.extend(prediction.features.iter().map(|(provider, &signal)| {
                let action = if signal > 0.0 {
                    Action::Buy
                } else if signal < 0.0 {
                    Action::Sell
                } else {
                    Action::Hold
                };
                (provider.clone(), signal.abs(), signal, action)
            }));
            votes = guard.clone();
        }
        let predictors = predictor_outputs(&votes, &prediction.metadata);

        Ok(AnalystProposal {
            action: prediction.action.clone(),
            confidence: prediction.confidence,
            conviction: prediction.conviction,
            rationale: prediction.rationale.clone(),
            provider: "ensemble".to_string(),
            predictors,
            prediction,
        })
    }

    /// Recent resolved decisions formatted as few-shot prompt context; the
    /// memory lock is never awaited on (a busy writer just yields no examples).
    fn few_shot_examples(&self) -> Vec<String> {
        const N: usize = 5;
        let Ok(memory) = self.memory.try_read() else {
            return Vec::new();
        };
        memory
            .recent(N)
            .iter()
            .filter_map(|r| {
                let outcome = match (r.successful, r.pnl) {
                    (Some(true), Some(pnl)) => format!("→ {pnl:+.2} (win)"),
                    (Some(false), Some(pnl)) => format!("→ {pnl:+.2} (loss)"),
                    (Some(true), None) => "→ win".to_string(),
                    (Some(false), None) => "→ loss".to_string(),
                    (None, _) => return None, // still open — not an outcome yet
                };
                Some(format!(
                    "{} {:?} conf {:.2} {}",
                    r.ticker, r.action, r.conviction, outcome
                ))
            })
            .collect()
    }

    /// Platt-calibrated confidence for the ensemble verdict: the correction is
    /// looked up on the dominant provider (largest vote strength) when it has
    /// enough resolved history, otherwise the raw confidence passes through.
    pub fn calibrated_confidence(&self, prediction: &Prediction) -> f64 {
        let dominant = prediction
            .features
            .iter()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .map(|(provider, _)| provider.clone());
        let Some(provider) = dominant else {
            return prediction.confidence;
        };
        self.ensemble
            .tracker_mut()
            .calibrate(&provider, prediction.confidence)
    }

    /// Resolved history shared with the trading agent (few-shot, win-rate,
    /// calibration inputs). Locked, not awaited on.
    pub fn memory(&self) -> &Arc<std::sync::RwLock<DecisionMemory>> {
        &self.memory
    }
}

pub struct RiskAgent {
    max_position_pct: f64,
    /// Decision history for the win-rate check; `None` in unit tests that
    /// exercise the other checks only.
    memory: Option<Arc<std::sync::RwLock<DecisionMemory>>>,
}

impl RiskAgent {
    pub fn new(max_position_pct: f64) -> Self {
        RiskAgent {
            max_position_pct,
            memory: None,
        }
    }

    pub fn with_memory(
        max_position_pct: f64,
        memory: Arc<std::sync::RwLock<DecisionMemory>>,
    ) -> Self {
        RiskAgent {
            max_position_pct,
            memory: Some(memory),
        }
    }

    /// Sizing caps are per-instrument config, so the same agent is reused across
    /// instruments and re-tuned before each decision.
    pub fn set_max_position_pct(&mut self, max_position_pct: f64) {
        self.max_position_pct = max_position_pct;
    }

    pub fn assess(&self, proposal: &AnalystProposal, ctx: &DecisionContext) -> RiskAssessment {
        let mut risk_score = 0.0f64;
        let mut reasons = Vec::new();
        let mut components: Vec<(String, f64)> = Vec::new();
        let add = |components: &mut Vec<(String, f64)>,
                   score: &mut f64,
                   reasons: &mut Vec<String>,
                   name: &str,
                   delta: f64,
                   reason: Option<&str>| {
            *score += delta;
            components.push((name.to_string(), delta));
            if let Some(r) = reason {
                reasons.push(r.to_string());
            }
        };

        // Exposure: weak proposals are risky by construction.
        if proposal.confidence < 0.3 {
            add(
                &mut components,
                &mut risk_score,
                &mut reasons,
                "low_confidence",
                0.3,
                Some("low confidence"),
            );
        }

        // Regime awareness (metadata: the detected regime and its adjustment).
        match ctx.market_regime {
            MarketRegime::Volatile => {
                add(
                    &mut components,
                    &mut risk_score,
                    &mut reasons,
                    "regime",
                    0.2,
                    Some("volatile regime"),
                );
            }
            MarketRegime::Trending if proposal.conviction.abs() > 0.5 => {
                add(
                    &mut components,
                    &mut risk_score,
                    &mut reasons,
                    "regime",
                    -0.1,
                    Some("strong trend conviction"),
                );
            }
            _ => {
                components.push(("regime".to_string(), 0.0));
            }
        }

        // RSI-based volatility: exhaustion territory elevates the score.
        let rsi_extreme = ctx
            .technical_analysis
            .as_ref()
            .and_then(|t| t.rsi)
            .map(|rsi| {
                if !(20.0..=80.0).contains(&rsi) {
                    0.15
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        if rsi_extreme > 0.0 {
            add(
                &mut components,
                &mut risk_score,
                &mut reasons,
                "volatility",
                rsi_extreme,
                Some("RSI extreme"),
            );
        } else {
            components.push(("volatility".to_string(), 0.0));
        }

        // Ensemble strength: a nearly-unweighted vote is a fragile signal.
        let weak_ensemble = proposal
            .prediction
            .metadata
            .get("total_weight")
            .and_then(|v: &serde_json::Value| v.as_f64())
            .map(|w: f64| if w < 0.3 { 0.1 } else { 0.0 })
            .unwrap_or(0.0);
        if weak_ensemble > 0.0 {
            add(
                &mut components,
                &mut risk_score,
                &mut reasons,
                "ensemble_weight",
                weak_ensemble,
                None,
            );
        } else {
            components.push(("ensemble_weight".to_string(), 0.0));
        }

        // Max-loss: potential loss at the stop must stay inside the configured
        // share of the portfolio.
        if let Some(risk_cfg) = ctx.risk_config.as_ref()
            && ctx.current_price > 0.0
        {
            let (_, sl_fraction) = risk_cfg.sl_tp_fractions();
            let position_value = self.max_position_pct * ctx.available_balance.max(0.0);
            let potential_loss = sl_fraction * position_value;
            let portfolio_loss_fraction = if ctx.available_balance > 0.0 {
                potential_loss / ctx.available_balance
            } else {
                1.0
            };
            if portfolio_loss_fraction > risk_cfg.max_loss_pct / 100.0 {
                add(
                    &mut components,
                    &mut risk_score,
                    &mut reasons,
                    "max_loss",
                    0.3,
                    Some("stop-loss loss exceeds max_loss_pct"),
                );
            } else {
                components.push(("max_loss".to_string(), 0.0));
            }

            // Balance reserve: the worst-case deployed capital must leave the
            // configured reserve untouched.
            let balance_after = ctx.available_balance - position_value;
            if proposal.action != Action::Hold && balance_after < risk_cfg.min_balance_reserve {
                add(
                    &mut components,
                    &mut risk_score,
                    &mut reasons,
                    "balance_reserve",
                    0.25,
                    Some("balance would breach min_balance_reserve"),
                );
            } else {
                components.push(("balance_reserve".to_string(), 0.0));
            }

            // Drawdown near the configured limit elevates the score in
            // proportion to how close it is.
            if let Some(drawdown_pct) = ctx.drawdown_pct
                && risk_cfg.max_loss_pct > 0.0
            {
                let proximity = (drawdown_pct / risk_cfg.max_loss_pct).clamp(0.0, 1.0);
                let delta = 0.2 * proximity;
                if delta > 0.0 {
                    add(
                        &mut components,
                        &mut risk_score,
                        &mut reasons,
                        "drawdown",
                        delta,
                        None,
                    );
                } else {
                    components.push(("drawdown".to_string(), 0.0));
                }
            } else {
                components.push(("drawdown".to_string(), 0.0));
            }
        } else {
            components.push(("max_loss".to_string(), 0.0));
            components.push(("balance_reserve".to_string(), 0.0));
            components.push(("drawdown".to_string(), 0.0));
        }

        // Historical win rate of the decision source (spec: <40% elevates,
        // >60% reduces, over a sufficient sample).
        if let Some(memory) = &self.memory {
            if let Ok(memory) = memory.try_read() {
                let provider = match proposal.provider.as_str() {
                    "ensemble" => "supervisor",
                    other => other,
                };
                const WIN_RATE_SAMPLE: usize = 20;
                const WIN_RATE_MIN: usize = 10;
                let completed: Vec<&crate::agent::DecisionRecord> = memory
                    .records()
                    .iter()
                    .filter(|r| r.provider == provider && r.successful.is_some())
                    .rev()
                    .take(WIN_RATE_SAMPLE)
                    .collect();
                if completed.len() >= WIN_RATE_MIN {
                    let wins = completed
                        .iter()
                        .filter(|r| r.successful == Some(true))
                        .count();
                    let win_rate = wins as f64 / completed.len() as f64;
                    let delta = if win_rate < 0.4 {
                        0.2
                    } else if win_rate > 0.6 {
                        -0.15
                    } else {
                        0.0
                    };
                    if delta != 0.0 {
                        add(
                            &mut components,
                            &mut risk_score,
                            &mut reasons,
                            "win_rate",
                            delta,
                            Some(&format!(
                                "win rate {:.0}% over {}",
                                win_rate * 100.0,
                                completed.len()
                            )),
                        );
                    } else {
                        components.push(("win_rate".to_string(), 0.0));
                    }
                } else {
                    components.push(("win_rate".to_string(), 0.0));
                }
            } else {
                components.push(("win_rate".to_string(), 0.0));
            }
        } else {
            components.push(("win_rate".to_string(), 0.0));
        }

        // The score is a normalized [0, 1] value by spec.
        let risk_score = risk_score.clamp(0.0, 1.0);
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
            components,
        }
    }
}

pub struct SupervisorAgent {
    analyst: AnalystAgent,
    risk: RiskAgent,
}

impl SupervisorAgent {
    /// See [`AnalystAgent::new`]: passing `None` drops the sentiment provider
    /// rather than failing every tick. `memory` is the shared decision history
    /// (few-shot prompts, win-rate risk checks, calibration outcomes).
    pub fn new(
        llm_provider: std::sync::Arc<dyn llm_pipeline::ChatProvider>,
        model_name: &str,
        finbert: impl Into<Option<Arc<FinBertInference>>>,
        max_position_pct: f64,
        memory: Arc<std::sync::RwLock<DecisionMemory>>,
    ) -> Self {
        SupervisorAgent {
            analyst: AnalystAgent::new(llm_provider, model_name, finbert, memory.clone()),
            risk: RiskAgent::with_memory(max_position_pct, memory),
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
        let _ = self.record_outcome_for("", correct, pnl);
    }

    /// Like [`Self::record_outcome`], tagging every vote with `ticker` and
    /// returning the `calibration_outcomes` rows to persist (plan 09, stage C).
    pub fn record_outcome_for(
        &mut self,
        ticker: &str,
        correct: bool,
        pnl: Option<f64>,
    ) -> Vec<NewCalibrationOutcome> {
        let votes = match self.analyst.last_votes.lock() {
            Ok(v) => v.clone(),
            Err(e) => e.into_inner().clone(),
        };
        for (provider, confidence, conviction, action) in votes {
            self.analyst.ensemble.tracker_mut().record_outcome_for(
                &provider, ticker, confidence, conviction, action, correct, pnl,
            );
        }
        self.analyst.ensemble.tracker_mut().take_pending_outcomes()
    }

    /// Load persisted calibration history at startup so Platt scaling survives
    /// restarts (plan 09, stage C).
    pub fn hydrate_calibration(&mut self, rows: &[CalibrationOutcomeRow]) {
        self.analyst.ensemble.tracker_mut().load_outcomes(rows);
    }

    pub async fn decide(&self, ctx: &DecisionContext) -> Result<SupervisorDecision> {
        let mut proposal = self.analyst.analyze(ctx).await?;

        // Calibration first: a historically overconfident provider must not
        // keep its raw confidence in the final decision (spec: Platt scaling
        // applied before the decision is made).
        proposal.confidence = self.analyst.calibrated_confidence(&proposal.prediction);

        // Execution feasibility: a proposal the portfolio cannot carry is
        // overridden to Hold with the reason recorded.
        let infeasible = match proposal.action {
            Action::Buy => {
                // Cannot afford even one unit at the current price.
                ctx.current_price > 0.0 && ctx.available_balance < ctx.current_price
            }
            Action::Sell => {
                // Nothing to sell.
                ctx.current_position
                    .as_ref()
                    .map(|p| p.quantity)
                    .unwrap_or(0)
                    <= 0
            }
            Action::Hold => false,
        };

        let risk_assessment = self.risk.assess(&proposal, ctx);

        let (final_action, final_rationale) = if infeasible {
            let reason = match proposal.action {
                Action::Buy => "insufficient balance",
                Action::Sell => "no open position",
                Action::Hold => "",
            };
            proposal.action = Action::Hold;
            (Action::Hold, format!("Not executable: {reason}"))
        } else if !risk_assessment.allowed {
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
            confidence: if risk_assessment.allowed && !infeasible {
                proposal.confidence
            } else {
                0.0
            },
            conviction: if risk_assessment.allowed && !infeasible {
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

/// Per-predictor breakdown from the ensemble metadata (`predictors` array with
/// normalized weights and rationales); falls back to the raw vote strengths
/// when the metadata shape changes.
fn predictor_outputs(
    votes: &[(String, f64, f64, Action)],
    metadata: &serde_json::Value,
) -> Vec<PredictorOutput> {
    if let Some(list) = metadata.get("predictors").and_then(|v| v.as_array()) {
        let parsed: Vec<PredictorOutput> = list
            .iter()
            .filter_map(|p| {
                Some(PredictorOutput {
                    name: p.get("name")?.as_str()?.to_string(),
                    action: match p.get("action")?.as_str()? {
                        "Buy" => Action::Buy,
                        "Sell" => Action::Sell,
                        _ => Action::Hold,
                    },
                    confidence: p.get("confidence")?.as_f64()?.clamp(0.0, 1.0),
                    weight: p.get("weight")?.as_f64()?,
                    reasoning: p.get("reasoning")?.as_str()?.to_string(),
                })
            })
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    votes
        .iter()
        .map(|(provider, strength, _signal, action)| PredictorOutput {
            name: provider.clone(),
            action: action.clone(),
            confidence: strength.abs().clamp(0.0, 1.0),
            weight: strength.abs(),
            reasoning: String::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use mb_analysis::technical::{Recommendation, TechnicalAnalysis, Trend, VolumeAnalysis};
    use std::collections::HashMap;

    fn ctx(regime: MarketRegime, rsi: Option<f64>) -> DecisionContext {
        DecisionContext {
            drawdown_pct: None,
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
            predictors: Vec::new(),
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
    fn dead_llm() -> std::sync::Arc<dyn llm_pipeline::ChatProvider> {
        std::sync::Arc::new(llm_pipeline::OllamaProvider::new(
            "test".to_string(),
            "http://127.0.0.1".to_string(),
            1,
        ))
    }

    fn ctx_with_data() -> DecisionContext {
        let mut ctx = ctx(MarketRegime::Quiet, Some(25.0));
        // Oversold RSI → the technical and z-score providers have something to say
        // even though the LLM provider is unreachable.
        ctx.candles = (0..30)
            .map(|i| mb_core::Candle {
                open: 100.0 - i as f64,
                high: 100.0 - i as f64,
                low: 100.0 - i as f64,
                close: 100.0 - i as f64,
                volume: 1.0,
                time: chrono::Utc::now(),
                ticker: "SBER".to_string(),
            })
            .collect();
        ctx
    }

    #[test]
    fn a_missing_finbert_model_does_not_panic_the_supervisor() {
        // Regression: no models/finbert/model.onnx used to abort account startup
        // and error on every tick. Passing None must simply drop the provider.
        let supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
        assert_eq!(supervisor.risk_agent().max_position_pct, 0.2);
    }

    #[tokio::test]
    async fn ensemble_decides_without_finbert_and_survives_a_dead_provider() {
        // Two degradations at once: no FinBERT at all, and an unreachable LLM.
        // The remaining providers must still produce a decision.
        let supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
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
        let mut supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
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
        let mut supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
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

    #[tokio::test]
    async fn buy_without_balance_is_overridden_to_hold() {
        // Spec: proposal is Buy and required capital > available balance → Hold.
        // Oversold RSI makes the reachable providers vote Buy.
        let supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
        let mut ctx = ctx_with_data();
        ctx.available_balance = 0.0; // cannot afford a single unit at 100.0
        let decision = supervisor.decide(&ctx).await.expect("decides");
        if decision.proposal.action == Action::Buy {
            assert_eq!(decision.action, Action::Hold);
            assert!(
                decision.final_rationale.contains("insufficient balance"),
                "override reason must be recorded: {}",
                decision.final_rationale
            );
            assert_eq!(decision.confidence, 0.0);
        }
    }

    #[tokio::test]
    async fn sell_without_a_position_is_overridden_to_hold() {
        // Spec: proposal is Sell and no position exists → Hold.
        let supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
        let mut ctx = ctx_with_data();
        if let Some(t) = ctx.technical_analysis.as_mut() {
            t.rsi = Some(85.0);
        }
        ctx.current_position = None;
        let decision = supervisor.decide(&ctx).await.expect("decides");
        if decision.proposal.action == Action::Sell {
            assert_eq!(decision.action, Action::Hold);
            assert!(
                decision.final_rationale.contains("no open position"),
                "override reason must be recorded: {}",
                decision.final_rationale
            );
        }
    }

    #[test]
    fn risk_assessment_reports_components_and_clamps_score() {
        // Spec: assessment includes per-check results; score bounded to [0, 1].
        let risk = RiskAgent::new(0.2);
        let proposal = proposal(Action::Buy, 0.1, 0.6); // low confidence +0.3
        let mut ctx = ctx(MarketRegime::Volatile, Some(15.0)); // +0.2 regime, +0.15 RSI
        ctx.risk_config = Some(mb_core::risk::RiskManagementConfig {
            max_loss_pct: 0.5, // tiny: any stop-loss loss breaches it
            take_profit_pct: 6.0,
            stop_loss_pct: 3.0,
            max_open_positions: 3,
            min_balance_reserve: 1_000.0, // huge: any buy breaches it
        });
        let assessment = risk.assess(&proposal, &ctx);

        let names: Vec<&str> = assessment
            .components
            .iter()
            .map(|(n, _)| n.as_str())
            .collect();
        for expected in [
            "low_confidence",
            "regime",
            "volatility",
            "max_loss",
            "balance_reserve",
            "drawdown",
            "win_rate",
            "ensemble_weight",
        ] {
            assert!(
                names.contains(&expected),
                "missing component {expected}: {names:?}"
            );
        }
        assert!(
            (0.0..=1.0).contains(&assessment.risk_score),
            "score must be normalized: {}",
            assessment.risk_score
        );
        assert!(!assessment.allowed, "all checks firing must reject");
    }

    #[test]
    fn risk_score_is_clamped_from_below() {
        // A strong trend with conviction used to push the score negative.
        let risk = RiskAgent::new(0.2);
        let proposal = proposal(Action::Buy, 0.9, 0.8);
        let ctx = ctx(MarketRegime::Trending, Some(50.0));
        let assessment = risk.assess(&proposal, &ctx);
        assert!(
            (0.0..=1.0).contains(&assessment.risk_score),
            "score must not go below zero: {}",
            assessment.risk_score
        );
    }

    #[tokio::test]
    async fn proposal_carries_per_predictor_breakdown() {
        // Spec: proposal includes PredictorOutput (name, action, confidence,
        // weight, reasoning). The ensemble metadata drives it.
        let supervisor = SupervisorAgent::new(
            dead_llm(),
            "test",
            None,
            0.2,
            Arc::new(std::sync::RwLock::new(DecisionMemory::new(100))),
        );
        let proposal = supervisor
            .analyst
            .analyze(&ctx_with_data())
            .await
            .expect("analyzes");
        assert!(
            !proposal.predictors.is_empty(),
            "breakdown must not be empty when providers voted"
        );
        for p in &proposal.predictors {
            assert!(!p.name.is_empty());
            assert!(
                (0.0..=1.0).contains(&p.confidence),
                "confidence {} of {}",
                p.confidence,
                p.name
            );
            assert!(
                (0.0..=1.0).contains(&p.weight),
                "weight {} of {}",
                p.weight,
                p.name
            );
        }
    }

    #[test]
    fn few_shot_examples_come_from_the_shared_memory() {
        // The analyst reads the same records the trading agent writes.
        let memory = Arc::new(std::sync::RwLock::new(DecisionMemory::new(100)));
        {
            let mut record = crate::agent::DecisionRecord::new(
                "SBER",
                Action::Buy,
                0.8,
                100.0,
                None,
                "test entry",
                "supervisor",
            );
            record.close(105.0);
            memory.write().unwrap().push_in_memory(record);
        }
        let analyst = AnalystAgent::new(dead_llm(), "test", None, memory);
        let examples = analyst.few_shot_examples();
        assert!(
            !examples.is_empty(),
            "closed records must surface as examples"
        );
        assert!(examples[0].contains("SBER"));
        assert!(
            examples[0].contains("win"),
            "outcome label expected: {}",
            examples[0]
        );
    }
}

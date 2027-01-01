use crate::agent::{DecisionMemory, DecisionRecord};
use anyhow::Result;
use mb_analysis::{
    CompanyRating, FundamentalAnalysis, MarketRegime, NewsSentiment, Recommendation, Sentiment,
    TechnicalAnalysis, Trend,
};
use mb_core::risk::RiskManagementConfig;
use mb_core::{Candle, OrderType};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

/// Trading agent decision
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TradingDecision {
    pub ticker: String,
    pub action: Action,
    pub confidence: f64,          // 0.0 - 1.0
    pub entry_price: Option<f64>, // Recommended entry price
    pub position_size_pct: f64,   // Portfolio share (0.0 - 1.0)
    pub stop_loss: Option<f64>,
    pub take_profit: Option<f64>,
    pub rationale: String,
    pub risks: Vec<String>,
    pub time_horizon: TimeHorizon,
    pub current_position: Option<i32>, // Current position in lots (for Sell)
    pub current_price: f64,            // Current instrument price
    /// How to execute: `Limit` at `entry_price` (default) or `Market`. Comes
    /// from strategies that schedule fixed actions (interval).
    #[serde(default)]
    pub order_type: OrderType,
    /// Exact lot count to trade, bypassing balance-based sizing (interval
    /// config: "each interval order is for N lots").
    #[serde(default)]
    pub fixed_quantity: Option<i32>,
    /// Research report body the decision was made with (plan 08 dataset export:
    /// a record without its context cannot be replayed for regression).
    #[serde(default)]
    pub research_text: Option<String>,
    /// When the signal snapshot this decision was made with was computed
    /// (unix seconds); stamped by the account tick, `None` without a snapshot.
    #[serde(default)]
    pub signal_computed_at: Option<u64>,
}

/// Action type
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub enum Action {
    Buy,
    Sell,
    Hold,
}

/// Investment horizon
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum TimeHorizon {
    Short,  // 1-7 days
    Medium, // 1-4 weeks
    Long,   // 1+ months
}

/// Decision context
#[derive(Debug, Clone)]
pub struct DecisionContext {
    pub ticker: String,
    pub company_name: String,
    pub current_price: f64,
    pub news_sentiment: Option<NewsSentiment>,
    pub technical_analysis: Option<TechnicalAnalysis>,
    pub fundamental_analysis: Option<FundamentalAnalysis>,
    pub available_balance: f64,
    pub current_position: Option<CurrentPosition>,
    pub risk_config: Option<RiskManagementConfig>,
    pub max_position_pct: f64,
    pub market_regime: MarketRegime,
    /// Current account drawdown in percent against the daily baseline, when
    /// known; feeds the risk agent's drawdown check.
    pub drawdown_pct: Option<f64>,
    pub candles: Vec<Candle>,
    /// Merged Perplexica research (company info, news, analyst ratings) as a
    /// typed report (plan 08); the prompt renders `report.prompt_text()`.
    pub market_research: Option<mb_research::research_report::ResearchReport>,
}

/// Current position
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurrentPosition {
    pub quantity: i32,
    pub average_price: f64,
    pub current_value: f64,
}

/// The decision context as it was at decision time (plan 09, stage C).
///
/// Stored with every journaled decision and exported in the dataset, so a
/// recorded decision can be replayed against exactly the inputs it saw — no
/// look-ahead and no dependence on what the feeds serve later. Candles are
/// left out on purpose: they are large and no rule/LLM decision reads them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionSnapshot {
    pub ticker: String,
    pub company_name: String,
    pub current_price: f64,
    pub news_sentiment: Option<NewsSentiment>,
    pub technical_analysis: Option<TechnicalAnalysis>,
    pub fundamental_analysis: Option<FundamentalAnalysis>,
    pub available_balance: f64,
    pub current_position: Option<CurrentPosition>,
    pub risk_config: Option<RiskManagementConfig>,
    pub max_position_pct: f64,
    pub market_regime: MarketRegime,
    pub drawdown_pct: Option<f64>,
    pub market_research: Option<mb_research::research_report::ResearchReport>,
}

impl DecisionSnapshot {
    pub fn from_context(ctx: &DecisionContext) -> Self {
        DecisionSnapshot {
            ticker: ctx.ticker.clone(),
            company_name: ctx.company_name.clone(),
            current_price: ctx.current_price,
            news_sentiment: ctx.news_sentiment.clone(),
            technical_analysis: ctx.technical_analysis.clone(),
            fundamental_analysis: ctx.fundamental_analysis.clone(),
            available_balance: ctx.available_balance,
            current_position: ctx.current_position.clone(),
            risk_config: ctx.risk_config.clone(),
            max_position_pct: ctx.max_position_pct,
            market_regime: ctx.market_regime,
            drawdown_pct: ctx.drawdown_pct,
            market_research: ctx.market_research.clone(),
        }
    }

    /// Rebuild the decision context from the recorded snapshot. Candles are
    /// empty: they are not part of the snapshot.
    pub fn to_context(&self) -> DecisionContext {
        DecisionContext {
            ticker: self.ticker.clone(),
            company_name: self.company_name.clone(),
            current_price: self.current_price,
            news_sentiment: self.news_sentiment.clone(),
            technical_analysis: self.technical_analysis.clone(),
            fundamental_analysis: self.fundamental_analysis.clone(),
            available_balance: self.available_balance,
            current_position: self.current_position.clone(),
            risk_config: self.risk_config.clone(),
            max_position_pct: self.max_position_pct,
            market_regime: self.market_regime,
            drawdown_pct: self.drawdown_pct,
            candles: Vec::new(),
            market_research: self.market_research.clone(),
        }
    }
}

/// LLM-based trading agent
pub struct TradingAgent {
    provider: Arc<dyn llm_pipeline::ChatProvider>,
    model_name: String,
    /// Wall-clock budget for one decision call (plan 09, stage E: the
    /// timeout rides the request, not the transport).
    call_timeout: std::time::Duration,
    /// Dual persistence: RAM + flash (JSON file)
    pub memory: Arc<RwLock<DecisionMemory>>,
}

impl TradingAgent {
    pub fn new(
        provider: Arc<dyn llm_pipeline::ChatProvider>,
        model_name: String,
        memory_path: Option<PathBuf>,
    ) -> Result<Self> {
        let memory = match memory_path {
            Some(path) => DecisionMemory::with_persistence(1000, path)?,
            None => DecisionMemory::new(1000),
        };
        Ok(TradingAgent {
            provider,
            model_name,
            call_timeout: llm_pipeline::DEFAULT_CALL_TIMEOUT,
            memory: Arc::new(RwLock::new(memory)),
        })
    }

    /// Set the per-request wall-clock budget from the config (plan 09).
    pub fn with_call_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.call_timeout = timeout;
        self
    }

    /// One LLM call: the thinking-model blocks are stripped before the JSON
    /// parser sees anything (plan 09, stage E).
    async fn query_llm(&self, prompt: String) -> Result<String> {
        let response = self
            .provider
            .chat(llm_pipeline::ChatRequest::user_prompt(
                prompt,
                self.call_timeout,
            ))
            .await?;
        Ok(llm_pipeline::strip_think_blocks(&response.content))
    }

    /// Model backing this agent, used as the provider label in decision memory.
    pub fn model_name(&self) -> &str {
        &self.model_name
    }

    /// Make trading decision
    pub async fn make_decision(&self, context: DecisionContext) -> Result<TradingDecision> {
        let prompt = self.build_decision_prompt(&context);
        let llm_response = self.query_llm(prompt).await?;
        let decision = self.parse_llm_response(&llm_response, &context)?;
        Ok(decision)
    }

    /// Fast decision without LLM (rule-based)
    pub async fn make_rule_based_decision(
        &self,
        context: DecisionContext,
    ) -> Result<TradingDecision> {
        let mut action = Action::Hold;
        let mut confidence = 0.5;
        let mut rationale_parts = Vec::new();
        let mut risks = Vec::new();
        // Sentiment evidence is directional, but the direction is not known yet
        // (news and fundamentals are read before the technical block picks a
        // side). Accumulate the signed evidence here and apply it once the
        // action is fixed, so bad news weakens a Buy and strengthens a Sell
        // instead of weakening both.
        let mut sentiment_bias = 0.0;

        // News analysis
        if let Some(news) = &context.news_sentiment {
            match news.overall_sentiment {
                Sentiment::Positive => {
                    sentiment_bias += 0.1;
                    rationale_parts.push(format!(
                        "Positive news flow (score: {:.2}, articles: {})",
                        news.sentiment_score, news.articles_count
                    ));
                }
                Sentiment::Negative => {
                    sentiment_bias -= 0.1;
                    risks.push("Negative news flow".to_string());
                    rationale_parts.push(format!(
                        "Negative news flow (score: {:.2})",
                        news.sentiment_score
                    ));
                }
                Sentiment::Neutral => {
                    rationale_parts.push("Neutral news flow".to_string());
                }
            }

            // Key events
            if !news.key_events.is_empty() {
                rationale_parts.push(format!("Key events: {}", news.key_events.join(", ")));
            }
        }

        // Technical analysis
        if let Some(tech) = &context.technical_analysis {
            match tech.recommendation {
                Recommendation::StrongBuy => {
                    action = Action::Buy;
                    confidence += 0.2;
                    rationale_parts.push("Technical analysis: Strong Buy".to_string());
                }
                Recommendation::Buy => {
                    action = Action::Buy;
                    confidence += 0.15;
                    rationale_parts.push("Technical analysis: Buy".to_string());
                }
                Recommendation::Sell => {
                    action = Action::Sell;
                    confidence += 0.15;
                    rationale_parts.push("Technical analysis: Sell".to_string());
                }
                Recommendation::StrongSell => {
                    action = Action::Sell;
                    confidence += 0.2;
                    rationale_parts.push("Technical analysis: Strong Sell".to_string());
                }
                Recommendation::Hold => {
                    rationale_parts.push("Technical analysis: Hold".to_string());
                }
            }

            // Trend
            match tech.trend {
                Trend::Bullish => {
                    rationale_parts.push("Bullish trend".to_string());
                    if action == Action::Hold {
                        action = Action::Buy;
                        confidence += 0.1;
                    }
                }
                Trend::Bearish => {
                    rationale_parts.push("Bearish trend".to_string());
                    if action == Action::Hold {
                        action = Action::Sell;
                        confidence += 0.1;
                    }
                }
                Trend::Sideways => {
                    rationale_parts.push("Sideways movement".to_string());
                }
            }

            // Levels. A wide band around the support turned into a Buy on almost
            // every tick: in sideways markets the nearest level is always within
            // range/5, and 0.5 base + 0.1 cleared `min_confidence` exactly. Only
            // a price sitting *on* support (0.5%) with an oversold RSI counts.
            if let Some(&support) = tech.support_levels.first()
                && context.current_price <= support * (1.0 + SUPPORT_PROXIMITY)
                && tech.rsi.is_some_and(|rsi| rsi < SUPPORT_RSI_MAX)
            {
                rationale_parts.push(format!("Price at support: {:.2} (RSI oversold)", support));
                if action == Action::Hold {
                    action = Action::Buy;
                    sentiment_bias += 0.1;
                }
            }
        }

        // Fundamental analysis
        if let Some(fund) = &context.fundamental_analysis {
            match fund.rating {
                CompanyRating::Excellent => {
                    sentiment_bias += 0.15;
                    rationale_parts.push(format!(
                        "Excellent fundamentals (score: {:.1})",
                        fund.overall_score
                    ));
                    if action == Action::Hold {
                        action = Action::Buy;
                    }
                }
                CompanyRating::Good => {
                    sentiment_bias += 0.1;
                    rationale_parts.push(format!(
                        "Good fundamentals (score: {:.1})",
                        fund.overall_score
                    ));
                }
                CompanyRating::Poor | CompanyRating::VeryPoor => {
                    sentiment_bias -= 0.1;
                    risks.push("Weak fundamentals".to_string());
                }
                _ => {}
            }

            // Risks
            if !fund.key_risks.is_empty() {
                risks.extend(fund.key_risks.iter().take(3).cloned());
            }
        }

        // Sentiment supports a side, it does not create one: apply the signed
        // evidence to the confidence of the chosen action. Hold keeps 0.5 —
        // no trade is being taken, so there is nothing to be confident about.
        confidence += sentiment_bias * action_sign(&action);

        // Calculate position size
        let position_size_pct = self.calculate_position_size(&context, &action, confidence);

        // Stop Loss and Take Profit
        let (stop_loss, take_profit) =
            self.calculate_levels(context.current_price, &action, &context.risk_config);

        // Time horizon
        let time_horizon = self.determine_time_horizon(&context);

        // Clamp confidence
        confidence = confidence.clamp(0.05, 0.95);

        let rationale = rationale_parts.join("; ");

        // Get current position in lots
        let current_position = context.current_position.as_ref().map(|p| p.quantity);

        let research_text = context
            .market_research
            .as_ref()
            .map(|r| r.prompt_text().to_string());
        let decision = TradingDecision {
            order_type: OrderType::Limit,
            fixed_quantity: None,
            research_text,
            signal_computed_at: None,
            ticker: context.ticker,
            action,
            confidence,
            entry_price: Some(context.current_price),
            position_size_pct,
            stop_loss,
            take_profit,
            rationale,
            risks,
            time_horizon,
            current_position,
            current_price: context.current_price,
        };

        Ok(decision)
    }

    /// Calculate position size
    fn calculate_position_size(
        &self,
        context: &DecisionContext,
        action: &Action,
        confidence: f64,
    ) -> f64 {
        if *action != Action::Buy {
            return 0.0;
        }

        // Base size from confidence
        let base_size = confidence * context.max_position_pct;

        // Adjust for volatility and risk
        let adjusted_size = if let Some(tech) = &context.technical_analysis {
            // If price is near resistance - reduce position
            if !tech.resistance_levels.is_empty() {
                if let Some(&resistance) = tech.resistance_levels.first() {
                    let distance_to_resistance =
                        (resistance - context.current_price) / context.current_price;
                    if distance_to_resistance < 0.02 {
                        base_size * 0.5 // Reduce by 50%
                    } else {
                        base_size
                    }
                } else {
                    base_size
                }
            } else {
                base_size
            }
        } else {
            base_size
        };

        // Account for available balance
        let max_affordable = if context.current_price > 0.0 {
            (context.available_balance * (1.0 - 0.1)) / context.current_price // 10% reserve
        } else {
            0.0
        };
        let _ = max_affordable; // Reserved for future position capping logic

        // Return share, not exceeding limits
        adjusted_size.min(context.max_position_pct)
    }

    /// Calculate Stop Loss and Take Profit levels
    fn calculate_levels(
        &self,
        current_price: f64,
        action: &Action,
        risk_config: &Option<RiskManagementConfig>,
    ) -> (Option<f64>, Option<f64>) {
        let (sl_pct, tp_pct) = if let Some(config) = risk_config {
            config.sl_tp_fractions()
        } else {
            (0.03, 0.10) // Default values
        };

        match action {
            Action::Buy => {
                let sl = Some(current_price * (1.0 - sl_pct));
                let tp = Some(current_price * (1.0 + tp_pct));
                (sl, tp)
            }
            Action::Sell => {
                let sl = Some(current_price * (1.0 + sl_pct));
                let tp = Some(current_price * (1.0 - tp_pct));
                (sl, tp)
            }
            Action::Hold => (None, None),
        }
    }

    /// Determine time horizon
    fn determine_time_horizon(&self, context: &DecisionContext) -> TimeHorizon {
        // If fundamental analysis has high rating - long horizon
        if let Some(fund) = &context.fundamental_analysis
            && (fund.rating == CompanyRating::Excellent || fund.rating == CompanyRating::Good)
        {
            return TimeHorizon::Long;
        }

        // If strong technical signal - short horizon
        if let Some(tech) = &context.technical_analysis
            && (tech.recommendation == Recommendation::StrongBuy
                || tech.recommendation == Recommendation::StrongSell)
        {
            return TimeHorizon::Short;
        }

        TimeHorizon::Medium
    }

    /// Record an *accepted* decision into dual memory (RAM + flash).
    ///
    /// Called by the runtime only after the broker accepted the order: a decision
    /// that never reached the exchange is not a trade, and recording it up front
    /// filled the memory with entries that could never be closed.
    /// Lock is dropped before I/O so the guard never crosses an await.
    pub async fn record_accepted(&self, decision: &TradingDecision, provider: &str) {
        if decision.action == Action::Hold {
            return;
        }
        let record = DecisionRecord::new(
            &decision.ticker,
            decision.action.clone(),
            decision.confidence,
            decision.current_price,
            decision.stop_loss,
            &decision.rationale,
            provider,
        )
        .with_research_text(decision.research_text.clone())
        .with_signal_computed_at(decision.signal_computed_at);
        self.push_record(record).await;
    }

    /// Record an accepted decision together with the snapshot it was decided on
    /// and the path that produced it (`rule` / `llm` / `supervisor`), so the
    /// decision can be replayed on the recorded inputs (plan 09, stage C).
    pub async fn record_accepted_with_snapshot(
        &self,
        decision: &TradingDecision,
        provider: &str,
        snapshot: Option<DecisionSnapshot>,
        decision_path: Option<&str>,
    ) {
        if decision.action == Action::Hold {
            return;
        }
        let record = DecisionRecord::new(
            &decision.ticker,
            decision.action.clone(),
            decision.confidence,
            decision.current_price,
            decision.stop_loss,
            &decision.rationale,
            provider,
        )
        .with_research_text(decision.research_text.clone())
        .with_signal_computed_at(decision.signal_computed_at);
        let record = self.attach_replay_context(record, snapshot, decision_path);
        self.push_record(record).await;
    }

    fn attach_replay_context(
        &self,
        record: DecisionRecord,
        snapshot: Option<DecisionSnapshot>,
        decision_path: Option<&str>,
    ) -> DecisionRecord {
        let record = match snapshot {
            Some(snapshot) => record.with_snapshot(snapshot),
            None => record,
        };
        match decision_path {
            Some(path) => record.with_decision_path(path),
            None => record,
        }
    }

    async fn push_record(&self, record: DecisionRecord) {
        let save_handle = {
            if let Ok(mut memory) = self.memory.write() {
                memory.push_in_memory(record.clone());
                memory.path().map(|p| {
                    (
                        p.to_path_buf(),
                        memory.records().iter().cloned().collect::<Vec<_>>(),
                    )
                })
            } else {
                None
            }
        };
        if let Some((path, records)) = save_handle
            && let Ok(json) = serde_json::to_string_pretty(&records)
        {
            let _ = tokio::fs::write(&path, json).await;
        }
    }

    /// Build prompt for LLM
    fn build_decision_prompt(&self, context: &DecisionContext) -> String {
        let mut prompt = format!(
            "You are a professional trading analyst. Analyze the data for stock {} ({}) and provide a recommendation.\n\n",
            context.ticker, context.company_name
        );

        prompt.push_str(&format!("Current price: {:.2}\n\n", context.current_price));

        // News
        if let Some(news) = &context.news_sentiment {
            prompt.push_str("NEWS:\n");
            prompt.push_str(&format!(
                "Overall sentiment: {:?} (score: {:.2})\n",
                news.overall_sentiment, news.sentiment_score
            ));
            prompt.push_str(&format!("Article count: {}\n", news.articles_count));
            if !news.key_events.is_empty() {
                prompt.push_str("Key events:\n");
                for event in &news.key_events {
                    prompt.push_str(&format!("  - {}\n", event));
                }
            }
            prompt.push('\n');
        }

        // Market research (Perplexica) — sits next to NEWS so the model weighs
        // the FinBERT signal and the web context together.
        if let Some(research) = &context.market_research {
            prompt.push_str("MARKET RESEARCH (Perplexica):\n");
            prompt.push_str(research.prompt_text());
            prompt.push_str("\n\n");
        }

        // Technical analysis
        if let Some(tech) = &context.technical_analysis {
            prompt.push_str("TECHNICAL ANALYSIS:\n");
            prompt.push_str(&format!("Trend: {:?}\n", tech.trend));
            prompt.push_str(&format!("Recommendation: {:?}\n", tech.recommendation));
            if let Some(rsi) = tech.rsi {
                prompt.push_str(&format!("RSI: {:.2}\n", rsi));
            }
            if let Some(ref macd) = tech.macd {
                prompt.push_str(&format!(
                    "MACD: {:.3} (signal: {:.3}, histogram: {:.3})\n",
                    macd.macd_line, macd.signal_line, macd.histogram
                ));
            }
            if let Some(ref bb) = tech.bollinger {
                prompt.push_str(&format!(
                    "Bollinger: upper={:.2}, middle={:.2}, lower={:.2}\n",
                    bb.upper, bb.middle, bb.lower
                ));
            }
            prompt.push_str(&format!(
                "Support: {:?}\n",
                tech.support_levels.iter().take(2).collect::<Vec<_>>()
            ));
            prompt.push_str(&format!(
                "Resistance: {:?}\n",
                tech.resistance_levels.iter().take(2).collect::<Vec<_>>()
            ));
            prompt.push('\n');
        }

        // Fundamental analysis
        if let Some(fund) = &context.fundamental_analysis {
            prompt.push_str("FUNDAMENTAL ANALYSIS:\n");
            prompt.push_str(&format!(
                "Rating: {:?} (score: {:.1}/100)\n",
                fund.rating, fund.overall_score
            ));
            if let Some(pe) = fund.valuation.pe_ratio {
                prompt.push_str(&format!("P/E: {:.2}\n", pe));
            }
            if let Some(roe) = fund.profitability.roe {
                prompt.push_str(&format!("ROE: {:.2}%\n", roe));
            }
            if let Some(dte) = fund.financial_health.debt_to_equity {
                prompt.push_str(&format!("D/E: {:.2}\n", dte));
            }
            if let Some(growth) = fund.growth.revenue_growth_yoy {
                prompt.push_str(&format!("Revenue growth (YoY): {:.2}%\n", growth));
            }
            if !fund.key_risks.is_empty() {
                prompt.push_str("Risks:\n");
                for risk in &fund.key_risks {
                    prompt.push_str(&format!("  - {}\n", risk));
                }
            }
            if !fund.key_strengths.is_empty() {
                prompt.push_str("Strengths:\n");
                for strength in &fund.key_strengths {
                    prompt.push_str(&format!("  - {}\n", strength));
                }
            }
            prompt.push('\n');
        }

        // Portfolio context
        prompt.push_str("PORTFOLIO CONTEXT:\n");
        prompt.push_str(&format!(
            "Available balance: {:.2}\n",
            context.available_balance
        ));
        prompt.push_str(&format!(
            "Max position share: {:.1}%\n",
            context.max_position_pct * 100.0
        ));
        if let Some(pos) = &context.current_position {
            prompt.push_str(&format!(
                "Current position: {} lots at avg {:.2}\n",
                pos.quantity, pos.average_price
            ));
        }
        prompt.push('\n');

        // Recent decisions for this ticker (RAG)
        if let Ok(guard) = self.memory.read() {
            let recent: Vec<_> = guard
                .records()
                .iter()
                .rev()
                .filter(|r| r.ticker == context.ticker)
                .take(3)
                .collect();
            if !recent.is_empty() {
                prompt.push_str("RECENT DECISIONS:\n");
                for r in &recent {
                    prompt.push_str(&format!(
                        "  {}: action={:?}, confidence={:.2}, entry={:.2}, pnl={}, exit={}\n",
                        r.ticker,
                        r.action,
                        r.conviction,
                        r.entry_price,
                        r.pnl.map_or("N/A".into(), |p| format!("{:.2}", p)),
                        r.exit_price.map_or("open".into(), |p| format!("{:.2}", p)),
                    ));
                }
                prompt.push('\n');
            }
        }

        // Request
        prompt.push_str("TASK:\n");
        prompt.push_str("Output a JSON object with fields: action (BUY/SELL/HOLD), confidence (0-1), entry_price, position_size_pct (0-1), stop_loss, take_profit, rationale, risks (array), time_horizon (SHORT/MEDIUM/LONG)\n");

        prompt
    }

    /// Parse LLM response
    ///
    /// # Errors
    /// Returns an error if JSON is invalid or required fields are missing
    fn parse_llm_response(
        &self,
        content: &str,
        context: &DecisionContext,
    ) -> Result<TradingDecision> {
        let json_str = llm_pipeline::extract_json_block(content)?;

        // Parse JSON with error handling
        let parsed: serde_json::Value = serde_json::from_str(json_str)
            .map_err(|e| anyhow::anyhow!("JSON parse error: {}. JSON: {}", e, json_str))?;

        // Extract fields
        let action_str = parsed["action"].as_str().unwrap_or("HOLD");
        let action = match action_str.to_uppercase().as_str() {
            "BUY" => Action::Buy,
            "SELL" => Action::Sell,
            _ => Action::Hold,
        };

        let confidence = parsed["confidence"].as_f64().unwrap_or(0.5);
        let entry_price = parsed["entry_price"].as_f64();
        let position_size_pct = parsed["position_size_pct"].as_f64().unwrap_or(0.0);
        let stop_loss = parsed["stop_loss"].as_f64();
        let take_profit = parsed["take_profit"].as_f64();
        let rationale = parsed["rationale"]
            .as_str()
            .unwrap_or("No rationale provided")
            .to_string();

        let risks = parsed["risks"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();

        let time_horizon_str = parsed["time_horizon"].as_str().unwrap_or("MEDIUM");
        let time_horizon = match time_horizon_str.to_uppercase().as_str() {
            "SHORT" => TimeHorizon::Short,
            "LONG" => TimeHorizon::Long,
            _ => TimeHorizon::Medium,
        };

        // The LLM is untrusted input: clamp size/confidence, drop absurd levels.
        let (action, confidence, position_size_pct, entry_price, stop_loss, take_profit) =
            sanitize_llm_levels(
                action,
                confidence,
                position_size_pct,
                entry_price,
                stop_loss,
                take_profit,
                context.current_price,
                context.max_position_pct,
            );

        // Get current position in lots
        let current_position = context.current_position.as_ref().map(|p| p.quantity);

        let research_text = context
            .market_research
            .as_ref()
            .map(|r| r.prompt_text().to_string());
        Ok(TradingDecision {
            order_type: OrderType::Limit,
            fixed_quantity: None,
            research_text,
            signal_computed_at: None,
            ticker: context.ticker.clone(),
            action,
            confidence,
            entry_price,
            position_size_pct,
            stop_loss,
            take_profit,
            rationale,
            risks,
            time_horizon,
            current_position,
            current_price: context.current_price,
        })
    }
}

/// Max distance of an LLM-proposed entry from the market price.
const MAX_ENTRY_DEVIATION: f64 = 0.05;

/// How close to support a price must sit to count as "at support" (0.5%).
/// The rule used to use 5%, which fires on almost every price.
const SUPPORT_PROXIMITY: f64 = 0.005;

/// RSI below which a price at support is worth buying (oversold).
const SUPPORT_RSI_MAX: f64 = 40.0;

/// Which way a piece of sentiment evidence pushes a decision: +1 when the
/// action profits from bullish news, -1 when it profits from bearish news,
/// 0 for Hold (no position is taken, so nothing supports it).
fn action_sign(action: &Action) -> f64 {
    match action {
        Action::Buy => 1.0,
        Action::Sell => -1.0,
        Action::Hold => 0.0,
    }
}

/// Bound LLM output to what risk config allows. Size is capped at
/// `max_position_pct`, entry must sit within `MAX_ENTRY_DEVIATION` of market,
/// SL/TP on the wrong side of entry are dropped. No market price → Hold.
#[allow(clippy::too_many_arguments)]
fn sanitize_llm_levels(
    action: Action,
    confidence: f64,
    size_pct: f64,
    entry: Option<f64>,
    stop_loss: Option<f64>,
    take_profit: Option<f64>,
    price: f64,
    max_position_pct: f64,
) -> (Action, f64, f64, Option<f64>, Option<f64>, Option<f64>) {
    let finite01 = |v: f64| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    let confidence = finite01(confidence);
    let size_pct = finite01(size_pct).min(max_position_pct.max(0.0));
    if !(price.is_finite() && price > 0.0) {
        return (Action::Hold, confidence, 0.0, None, None, None);
    }
    let entry = entry.filter(|e| e.is_finite() && (e - price).abs() / price <= MAX_ENTRY_DEVIATION);
    let base = entry.unwrap_or(price);
    let below = |l: &f64| l.is_finite() && *l > 0.0 && *l < base;
    let above = |l: &f64| l.is_finite() && *l > base;
    let (stop_loss, take_profit) = match action {
        Action::Buy => (stop_loss.filter(below), take_profit.filter(above)),
        Action::Sell => (stop_loss.filter(above), take_profit.filter(below)),
        _ => (stop_loss, take_profit),
    };
    (action, confidence, size_pct, entry, stop_loss, take_profit)
}

#[cfg(test)]
mod tests {
    #[test]
    fn sanitize_llm_levels_bounds_untrusted_output() {
        use super::{Action, sanitize_llm_levels};
        // Oversized, far entry, inverted SL/TP on a Buy.
        let (a, c, size, entry, sl, tp) = sanitize_llm_levels(
            Action::Buy,
            1.7,
            1.0,
            Some(150.0),
            Some(110.0),
            Some(90.0),
            100.0,
            0.15,
        );
        assert!(matches!(a, Action::Buy));
        assert_eq!((c, size, entry, sl, tp), (1.0, 0.15, None, None, None));
        // Sane Sell keeps its levels.
        let (_, _, size, entry, sl, tp) = sanitize_llm_levels(
            Action::Sell,
            0.8,
            0.1,
            Some(101.0),
            Some(105.0),
            Some(95.0),
            100.0,
            0.15,
        );
        assert_eq!(
            (size, entry, sl, tp),
            (0.1, Some(101.0), Some(105.0), Some(95.0))
        );
        // No market price → never trade.
        let (a, ..) = sanitize_llm_levels(Action::Buy, 0.9, 0.1, None, None, None, 0.0, 0.15);
        assert!(matches!(a, Action::Hold));
    }

    use super::*;
    use async_trait::async_trait;

    /// Mock chat provider that returns a predefined JSON response.
    pub struct MockLlmQuery {
        response: String,
    }

    impl MockLlmQuery {
        pub fn new(response: impl Into<String>) -> Self {
            Self {
                response: response.into(),
            }
        }
    }

    #[async_trait]
    impl llm_pipeline::ChatProvider for MockLlmQuery {
        async fn chat(
            &self,
            _req: llm_pipeline::ChatRequest,
        ) -> Result<llm_pipeline::ChatResponse, llm_pipeline::LlmError> {
            Ok(llm_pipeline::ChatResponse {
                content: self.response.clone(),
                reasoning: None,
                usage: None,
                latency: std::time::Duration::ZERO,
                model: "mock".to_string(),
            })
        }

        fn name(&self) -> &str {
            "mock"
        }
    }

    fn make_mock_agent(response: &str) -> TradingAgent {
        TradingAgent::new(
            std::sync::Arc::new(MockLlmQuery::new(response)),
            "test".to_string(),
            None,
        )
        .unwrap()
    }

    fn context_basic(ticker: &str, price: f64) -> DecisionContext {
        DecisionContext {
            drawdown_pct: None,
            ticker: ticker.to_string(),
            company_name: "Test Co".to_string(),
            current_price: price,
            news_sentiment: None,
            technical_analysis: None,
            fundamental_analysis: None,
            available_balance: 100000.0,
            current_position: None,
            risk_config: None,
            max_position_pct: 0.15,
            market_regime: MarketRegime::Quiet,
            candles: vec![],
            market_research: None,
        }
    }

    #[test]
    fn prompt_includes_market_research_section_when_present() {
        let agent = make_mock_agent("{}");
        let mut ctx = context_basic("SBER", 100.0);
        ctx.market_research = Some(
            mb_research::research_report::ResearchReport::from_legacy_text(
                "SBER",
                "Company X beat earnings estimates.",
                &[],
            ),
        );

        let prompt = agent.build_decision_prompt(&ctx);
        assert!(prompt.contains("MARKET RESEARCH (Perplexica):"));
        assert!(prompt.contains("Company X beat earnings estimates."));
    }

    #[test]
    fn prompt_omits_market_research_section_when_absent() {
        let agent = make_mock_agent("{}");
        let ctx = context_basic("SBER", 100.0);

        let prompt = agent.build_decision_prompt(&ctx);
        assert!(!prompt.contains("MARKET RESEARCH"));
    }

    // ─── LLM decision tests with mock provider ─────────────────────────

    #[tokio::test]
    async fn test_make_decision_buy() {
        let json = r#"{
            "action": "BUY",
            "confidence": 0.85,
            "entry_price": 150.0,
            "position_size_pct": 0.12,
            "stop_loss": 145.0,
            "take_profit": 165.0,
            "rationale": "Strong technical breakout",
            "risks": ["Market volatility"],
            "time_horizon": "SHORT"
        }"#;
        let agent = make_mock_agent(json);
        let ctx = context_basic("SBER", 150.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Buy);
        assert!((decision.confidence - 0.85).abs() < 1e-6);
        assert_eq!(decision.entry_price, Some(150.0));
        assert!((decision.position_size_pct - 0.12).abs() < 1e-6);
        assert_eq!(decision.stop_loss, Some(145.0));
        assert_eq!(decision.take_profit, Some(165.0));
        assert_eq!(decision.rationale, "Strong technical breakout");
        assert_eq!(decision.risks, vec!["Market volatility"]);
        assert_eq!(decision.time_horizon as i32, TimeHorizon::Short as i32);
        assert_eq!(decision.ticker, "SBER");
    }

    #[tokio::test]
    async fn test_make_decision_sell() {
        let json = r#"{
            "action": "SELL",
            "confidence": 0.72,
            "entry_price": null,
            "position_size_pct": 0.0,
            "stop_loss": 260.0,
            "take_profit": 230.0,
            "rationale": "Bearish divergence on RSI",
            "risks": ["Unexpected earnings beat"],
            "time_horizon": "MEDIUM"
        }"#;
        let agent = make_mock_agent(json);
        let ctx = context_basic("GAZP", 250.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Sell);
        assert!((decision.confidence - 0.72).abs() < 1e-6);
        assert_eq!(decision.entry_price, None);
        assert_eq!(decision.rationale, "Bearish divergence on RSI");
        assert_eq!(decision.time_horizon as i32, TimeHorizon::Medium as i32);
    }

    #[tokio::test]
    async fn test_make_decision_hold() {
        let json = r#"{
            "action": "HOLD",
            "confidence": 0.35,
            "entry_price": null,
            "position_size_pct": 0.0,
            "stop_loss": null,
            "take_profit": null,
            "rationale": "Unclear market conditions",
            "risks": [],
            "time_horizon": "MEDIUM"
        }"#;
        let agent = make_mock_agent(json);
        let ctx = context_basic("VTBR", 50.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Hold);
        assert!(decision.confidence < 0.5);
        assert_eq!(decision.stop_loss, None);
        assert_eq!(decision.take_profit, None);
        assert_eq!(decision.position_size_pct, 0.0);
    }

    #[tokio::test]
    async fn test_make_decision_long_time_horizon() {
        let json = r#"{
            "action": "BUY",
            "confidence": 0.9,
            "entry_price": 2000.0,
            "position_size_pct": 0.2,
            "stop_loss": 1800.0,
            "take_profit": 2500.0,
            "rationale": "Strong fundamentals, long-term growth",
            "risks": ["Regulatory risk"],
            "time_horizon": "LONG"
        }"#;
        let agent = make_mock_agent(json);
        let ctx = context_basic("YNDX", 2000.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Buy);
        assert_eq!(decision.time_horizon as i32, TimeHorizon::Long as i32);
        assert_eq!(decision.ticker, "YNDX");
    }

    #[tokio::test]
    async fn test_make_decision_malformed_json() {
        let agent = make_mock_agent("This is not JSON at all");
        let ctx = context_basic("SBER", 100.0);

        let result = agent.make_decision(ctx).await;
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("No JSON object"),
            "Expected JSON parse error"
        );
    }

    #[tokio::test]
    async fn test_make_decision_partial_json_still_works() {
        // JSON is embedded in markdown text - common LLM output
        let md = r#"Here is my analysis:

```json
{
    "action": "BUY",
    "confidence": 0.78,
    "entry_price": 95.0,
    "position_size_pct": 0.1,
    "stop_loss": 90.0,
    "take_profit": 110.0,
    "rationale": "Support level bounce",
    "risks": ["Break below support"],
    "time_horizon": "SHORT"
}
```"#;
        let agent = make_mock_agent(md);
        let ctx = context_basic("AFLT", 95.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Buy);
        assert!((decision.confidence - 0.78).abs() < 1e-6);
        assert_eq!(decision.rationale, "Support level bounce");
    }

    #[tokio::test]
    async fn test_make_decision_unknown_action_defaults_to_hold() {
        let json = r#"{
            "action": "HODL",
            "confidence": 1.0,
            "entry_price": null,
            "position_size_pct": 0.0,
            "stop_loss": null,
            "take_profit": null,
            "rationale": "To the moon!",
            "risks": [],
            "time_horizon": "SHORT"
        }"#;
        let agent = make_mock_agent(json);
        let ctx = context_basic("MEME", 1.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Hold);
    }

    #[tokio::test]
    async fn test_make_decision_missing_fields_use_defaults() {
        let json = r#"{"action":"SELL"}"#;
        let agent = make_mock_agent(json);
        let ctx = context_basic("T", 50.0);

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Sell);
        assert!((decision.confidence - 0.5).abs() < 1e-6);
        assert_eq!(decision.entry_price, None);
        assert_eq!(decision.rationale, "No rationale provided");
        assert!(decision.risks.is_empty());
        assert_eq!(decision.time_horizon as i32, TimeHorizon::Medium as i32);
    }

    #[tokio::test]
    async fn test_make_decision_current_position_preserved() {
        let json = r#"{"action":"SELL","confidence":0.6,"entry_price":null,"position_size_pct":0.0,"stop_loss":null,"take_profit":null,"rationale":"Take profit","risks":[],"time_horizon":"SHORT"}"#;
        let agent = make_mock_agent(json);
        let ctx = DecisionContext {
            drawdown_pct: None,
            current_position: Some(CurrentPosition {
                quantity: 42,
                average_price: 90.0,
                current_value: 4200.0,
            }),
            ..context_basic("T", 100.0)
        };

        let decision = agent.make_decision(ctx).await.unwrap();
        assert_eq!(decision.current_position, Some(42));
    }

    // ─── rule-based signal quality ─────────────────────────────────────

    fn tech(
        trend: Trend,
        recommendation: Recommendation,
        rsi: Option<f64>,
        support: f64,
    ) -> TechnicalAnalysis {
        TechnicalAnalysis {
            ticker: "SBER".to_string(),
            timestamp: chrono::Utc::now(),
            current_price: 100.0,
            trend,
            rsi,
            macd: None,
            bollinger: None,
            volume_analysis: mb_analysis::VolumeAnalysis {
                current_volume: 1000.0,
                avg_volume: 1000.0,
                volume_ratio: 1.0,
                is_unusual: false,
            },
            support_levels: vec![support],
            resistance_levels: vec![110.0],
            recommendation,
        }
    }

    fn news(sentiment: Sentiment) -> NewsSentiment {
        let score = match sentiment {
            Sentiment::Positive => 0.6,
            Sentiment::Negative => -0.6,
            Sentiment::Neutral => 0.0,
        };
        NewsSentiment {
            ticker: "SBER".to_string(),
            overall_sentiment: sentiment,
            sentiment_score: score,
            articles_count: 1,
            articles: vec![],
            key_events: vec![],
        }
    }

    /// Support 4% below the price: the old 5% band fired Buy here, and in a
    /// sideways market the nearest level is almost always that close.
    #[tokio::test]
    async fn support_four_percent_away_in_sideways_does_not_buy() {
        let agent = make_mock_agent("{}");
        let ctx = DecisionContext {
            drawdown_pct: None,
            technical_analysis: Some(tech(
                Trend::Sideways,
                Recommendation::Hold,
                Some(55.0),
                // 100 / 1.04 → 4% away: outside the new 0.5% band, inside the old 5%.
                96.15,
            )),
            ..context_basic("SBER", 100.0)
        };
        let d = agent.make_rule_based_decision(ctx).await.unwrap();
        assert_eq!(d.action, Action::Hold);
    }

    /// On support but not oversold: a level alone is not a reason to buy.
    #[tokio::test]
    async fn support_without_oversold_rsi_does_not_buy() {
        let agent = make_mock_agent("{}");
        let ctx = DecisionContext {
            drawdown_pct: None,
            technical_analysis: Some(tech(
                Trend::Sideways,
                Recommendation::Hold,
                Some(58.0),
                100.0,
            )),
            ..context_basic("SBER", 100.0)
        };
        let d = agent.make_rule_based_decision(ctx).await.unwrap();
        assert_eq!(d.action, Action::Hold);
    }

    /// On support *and* oversold: the rule still fires.
    #[tokio::test]
    async fn support_with_oversold_rsi_buys() {
        let agent = make_mock_agent("{}");
        let ctx = DecisionContext {
            drawdown_pct: None,
            technical_analysis: Some(tech(
                Trend::Sideways,
                Recommendation::Hold,
                Some(30.0),
                100.0,
            )),
            ..context_basic("SBER", 100.0)
        };
        let d = agent.make_rule_based_decision(ctx).await.unwrap();
        assert_eq!(d.action, Action::Buy);
    }

    /// Bad news must weaken a Buy and strengthen a Sell. It used to weaken both,
    /// which is backwards for a short.
    #[tokio::test]
    async fn negative_news_is_directional() {
        let agent = make_mock_agent("{}");
        let buy = |n| DecisionContext {
            drawdown_pct: None,
            news_sentiment: Some(news(n)),
            technical_analysis: Some(tech(Trend::Bullish, Recommendation::Buy, Some(50.0), 90.0)),
            ..context_basic("SBER", 100.0)
        };
        let sell = |n| DecisionContext {
            drawdown_pct: None,
            news_sentiment: Some(news(n)),
            technical_analysis: Some(tech(Trend::Bearish, Recommendation::Sell, Some(50.0), 90.0)),
            ..context_basic("SBER", 100.0)
        };

        let buy_bad = agent
            .make_rule_based_decision(buy(Sentiment::Negative))
            .await
            .unwrap();
        let buy_neutral = agent
            .make_rule_based_decision(buy(Sentiment::Neutral))
            .await
            .unwrap();
        assert_eq!(buy_bad.action, Action::Buy);
        assert!(
            buy_bad.confidence < buy_neutral.confidence,
            "bad news must lower Buy confidence: {} vs {}",
            buy_bad.confidence,
            buy_neutral.confidence
        );

        let sell_bad = agent
            .make_rule_based_decision(sell(Sentiment::Negative))
            .await
            .unwrap();
        let sell_neutral = agent
            .make_rule_based_decision(sell(Sentiment::Neutral))
            .await
            .unwrap();
        assert_eq!(sell_bad.action, Action::Sell);
        assert!(
            sell_bad.confidence > sell_neutral.confidence,
            "bad news must raise Sell confidence: {} vs {}",
            sell_bad.confidence,
            sell_neutral.confidence
        );
    }

    /// An accepted order is what gets recorded — the old code wrote at decision
    /// time, before any gate or order, so rejected ideas stayed in memory open.
    #[tokio::test]
    async fn decisions_are_recorded_only_on_record_accepted() {
        let agent = make_mock_agent("{}");
        let ctx = DecisionContext {
            drawdown_pct: None,
            technical_analysis: Some(tech(Trend::Bullish, Recommendation::Buy, Some(50.0), 90.0)),
            ..context_basic("SBER", 100.0)
        };
        let decision = agent.make_rule_based_decision(ctx).await.unwrap();
        assert_eq!(decision.action, Action::Buy);
        assert_eq!(
            agent.memory.read().unwrap().total_trades(),
            0,
            "a decision alone is not a trade"
        );

        agent.record_accepted(&decision, "rule-based").await;
        assert_eq!(agent.memory.read().unwrap().total_trades(), 1);
    }
}

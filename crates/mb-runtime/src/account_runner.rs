//! Per-account execution pipelines: grid bots and the AI/standard analysis loop.

use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use t_invest_sdk::api::HistoricCandle;

use mb_analysis::{
    FundamentalDataService, NewsAnalyzer, NewsSentimentAnalyzer, RegimeDetector, TechnicalAnalyzer,
};
use mb_broker::client::{self, MarketDataService};
use mb_config::{AccountConfig, DecisionMode, StrategyType};
use mb_core::TradingCalendar;
use mb_core::{Broker, OrderAction, OrderStatus};
use mb_decision::agent::multi_agent::SupervisorAgent;
use mb_decision::agent::{
    self, Action, DecisionContext, DecisionSnapshot, ResearchAgent, TradingAgent,
};
use mb_execution::JsonStateFile;
use mb_execution::PositionTracker;
use mb_execution::risk_gate::{self, daily_pnl};
use mb_execution::{GridBot, GridBotConfig};
use mb_ml::nlp::FinBertInference;
use mb_store::{CalibrationOutcomeRow, NewDecision, NewEquitySnapshot, NewFill, NewOrder, Store};

use crate::broker_setup::AccountBroker;
use crate::decision_map::{signal_to_decision, supervisor_decision_to_trading};
use crate::order_execution::{
    cancel_stops, close_position, execute_via_broker, place_position_stops,
};
use crate::order_sizing::{calc_order_quantity, hold_decision};

/// Services shared by every account running the AI/standard pipeline.
pub struct AiServices<'a> {
    pub technical_analyzer: &'a TechnicalAnalyzer,
    pub news_analyzer: &'a NewsAnalyzer,
    /// Fallback sentiment (Ollama LLM) for accounts that did not opt into FinBERT.
    pub news_sentiment: &'a dyn NewsSentimentAnalyzer,
    /// FinBERT sentiment, present only when some account opted in.
    pub finbert_sentiment: Option<&'a Arc<dyn NewsSentimentAnalyzer>>,
    pub fundamental_data: &'a FundamentalDataService,
    pub ollama: &'a Arc<dyn llm_pipeline::ChatProvider>,
    pub model_name: &'a str,
    /// Perplexica research, absent when use_perplexica is off
    pub research: Option<&'a Arc<ResearchAgent>>,
    /// Multi-step research graph (plan 08); preferred over `research` when set
    pub graph_researcher: Option<&'a Arc<mb_research::research_graph::ResearchGraphRunner>>,
    /// Finam MCP data client (analysis-only: candles/quotes for accounts
    /// without a Tinkoff SDK), wired when Finam credentials exist
    pub finam_data: Option<&'a mb_broker::finam_mcp::FinamMcpData>,
    /// T-Invest MCP data client (analysis-only: candles/quotes for accounts
    /// without a Tinkoff SDK), wired when a T-Invest token exists
    pub tinvest_data: Option<&'a mb_broker::t_invest_mcp::TInvestMcpData>,
    /// ONNX session, present only when FinBERT initialized
    pub finbert: Option<Arc<FinBertInference>>,
    /// A real `llm_config` exists (spec: without it the bot trades
    /// rule-based only and no LLM call is attempted).
    pub llm_configured: bool,
    /// Snapshots written by the slow pass; read, never populated, by the tick.
    pub signal_store: Option<&'a dyn mb_research::SignalStore>,
    /// Maximum snapshot age the tick will use (plan 09, stage B).
    pub signal_max_age: std::time::Duration,
    /// Postgres point-in-time store (plan 09, stage C); `None` without a DB.
    pub store: Option<&'a Arc<dyn Store>>,
    /// Trading-time source (plan 09, stage D): the daily-loss anchor and the
    /// MOEX gate follow it; tests freeze it on the boundary.
    pub clock: &'a Arc<dyn mb_core::Clock>,
    /// Health-server telemetry (plan 09, stage D): decision counts, LLM
    /// latency, last equity; `None` in most tests.
    pub metrics: Option<&'a Arc<mb_research::metrics::BotMetrics>>,
    /// Calibration outcomes loaded at startup, hydrated into a supervisor when
    /// the account first builds one.
    pub calibration_outcomes: &'a [CalibrationOutcomeRow],
}

/// Spawn one GridBot task per enabled instrument. Grid requires the Tinkoff SDK.
/// Returned handles finish once the bots have cancelled their orders on
/// shutdown.
///
/// `state_dir` is the account's directory for restart state: each grid keeps
/// its book there, so a restart resumes it instead of placing a second one.
#[allow(clippy::too_many_arguments)]
pub async fn run_grid_account(
    account: &AccountConfig,
    ab: &AccountBroker,
    paused: Arc<AtomicBool>,
    shutdown: watch::Receiver<bool>,
    state_dir: &Path,
    state_backend: Option<Arc<dyn mb_execution::StateBackend>>,
    state_id: &str,
    clock: Arc<dyn mb_core::Clock>,
) -> Result<Vec<JoinHandle<()>>> {
    let aid = account.account_id.as_deref().unwrap_or("");
    let sdk = match &ab.sdk {
        Some(sdk) => sdk.clone(),
        None => {
            log::warn!(
                "Grid account {} has no Tinkoff SDK - GridBot requires it",
                aid
            );
            return Ok(Vec::new());
        }
    };
    let grid_cfg = match &account.strategy.parameters.grid_config {
        Some(c) => c.clone(),
        None => return Ok(Vec::new()),
    };
    let account_id = aid.to_string();
    let check_interval = account.strategy.parameters.check_interval;

    let mut handles = Vec::new();
    for instrument in account.instruments.iter().filter(|i| i.enabled) {
        let sdk = sdk.clone();
        let grid_file = crate::state::attach_backend(
            crate::state::grid_file(state_dir, &instrument.figi),
            state_backend.as_ref(),
            state_id,
            &format!("grid-{}", instrument.figi),
        );
        let bot_config = GridBotConfig {
            account_id: account_id.clone(),
            figi: instrument.figi.clone(),
            ticker: instrument.ticker.clone(),
            grid_config: grid_cfg.clone(),
            check_interval_secs: check_interval as u64,
            // The account's risk limits gate every grid order. They used to be
            // left out here, and the grid traded on the structural check alone.
            risk: account.risk_management.clone(),
            state_file: Some(grid_file),
            clock: clock.clone(),
        };
        let ticker2 = instrument.ticker.clone();
        let figi2 = instrument.figi.clone();
        let ticker_name = instrument.ticker.clone();
        let (paused, shutdown) = (paused.clone(), shutdown.clone());
        handles.push(tokio::spawn(async move {
            let mut bot = GridBot::new(sdk, bot_config, paused, shutdown);
            if let Err(e) = bot.run().await {
                log::error!("GridBot {} error: {}", ticker2, e);
            }
        }));
        log::info!("GridBot started for {} ({})", ticker_name, figi2);
    }
    Ok(handles)
}

/// Per-account state that must survive across ticks: the LLM agent and the
/// position tracker. Rebuilding them per tick wiped open positions (analysis
/// ran on top of them) and never accumulated calibration.
pub struct AccountRuntime {
    pub agent: Arc<TradingAgent>,
    pub tracker: PositionTracker,
    /// Rule-based strategy that produces signals for non-AI accounts
    /// (momentum / mean_reversion / interval / multi). `None` for the AI account,
    /// which goes through the agent or the supervisor instead.
    pub strategy: Option<Box<dyn mb_core::Strategy>>,
    /// Supervisor ensemble for `decision_mode = supervisor`. Lives here, not in the
    /// decision branch: rebuilt per instrument it threw away the calibration it had
    /// just accumulated, so provider accuracy stayed at its default forever.
    pub supervisor: Option<SupervisorAgent>,
    /// (MSK date, equity at first tick of that day) — baseline for the daily loss limit.
    pub day_start: Option<(chrono::NaiveDate, f64)>,
    /// Where `day_start` is kept between runs, so that a restart does not reset
    /// the daily loss counter.
    pub day_start_file: Option<JsonStateFile>,
    /// Whether the stop orders of the tracked positions were matched with the
    /// broker once after startup.
    pub reconciled: bool,
}

/// Whether this account's decision comes from a rule-based strategy rather than
/// the LLM/supervisor pipeline. Grid accounts never reach `run_ai_account`.
pub fn rule_strategy_kind(account: &AccountConfig) -> Option<StrategyType> {
    match account.strategy.strategy {
        StrategyType::Momentum
        | StrategyType::MeanReversion
        | StrategyType::Interval
        | StrategyType::Multi => Some(account.strategy.strategy.clone()),
        StrategyType::Ai | StrategyType::Grid => None,
    }
}

/// AI inputs one tick of `account` may wait for on `instrument`.
///
/// Only the `ai` strategy reads them ([`StrategyType::uses_ai_inputs`]). Grid and
/// the rule-based strategies decide on price alone — `signal_to_decision` takes
/// none of these — so for them every field is `false`, whatever the instrument's
/// `analysis_config` says or another account enabled. Their tick would else pay
/// for RSS, an LLM sentiment call and Perplexica without ever using the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiInputs {
    /// RSS headlines plus sentiment.
    pub news: bool,
    /// MOEX fundamentals.
    pub fundamentals: bool,
    /// Perplexica research (legacy agent or the plan-08 graph), when configured.
    pub research: bool,
}

pub fn ai_inputs_for(
    account: &AccountConfig,
    instrument: &mb_config::InstrumentConfig,
) -> AiInputs {
    if account.strategy.strategy.uses_ai_inputs() {
        AiInputs {
            news: instrument.analysis_config.check_news,
            fundamentals: instrument.analysis_config.fundamental_analysis,
            research: account
                .strategy
                .parameters
                .ai_config
                .as_ref()
                .is_some_and(|c| c.use_perplexica),
        }
    } else {
        AiInputs {
            news: false,
            fundamentals: false,
            research: false,
        }
    }
}

/// Run one analysis + decision pass over every enabled instrument of an account.
///
/// `feed` receives an analysis snapshot per instrument after the decision is
/// made; `None` (or a contended feed lock) simply skips publishing.
pub async fn run_ai_account(
    account: &AccountConfig,
    ab: &AccountBroker,
    rt: &mut AccountRuntime,
    svc: &AiServices<'_>,
    regimes: &mut std::collections::HashMap<String, RegimeDetector>,
    feed: Option<&mb_api::feed::AnalysisFeed>,
) -> Result<()> {
    let aid = account.account_id.as_deref().unwrap_or("");
    let starting_balance = ab.broker.balance().await.unwrap_or(0.0);
    log::info!("[{}] Balance: {:.2}", aid, starting_balance);

    let ai_config = account.strategy.parameters.ai_config.as_ref();
    let decision_mode = ai_config.map(|c| c.decision_mode).unwrap_or_default();

    let agent = rt.agent.clone();
    let tracker = &mut rt.tracker;
    let strategy = rt.strategy.as_ref();

    // Reconcile with the broker before anything else: it is the source of truth
    // for what is actually held. Without this a position closed by a broker-side
    // stop keeps blocking its ticker, and a position opened outside the bot is
    // invisible (so the bot would buy a second one).
    let portfolio_value: Option<f64> = match ab.broker.portfolio().await {
        Ok(p) => {
            for ticker in tracker.sync(&p.positions) {
                log::info!("[{aid}] {ticker}: no longer held at broker, tracking dropped");
            }
            // A position the broker no longer holds was closed by one of its
            // stops. The others are live on shares that are gone: cancel them,
            // or the next one to trigger opens a reverse position.
            let orphaned = tracker.take_orphaned_stops();
            if !orphaned.is_empty() {
                cancel_stops(&ab.broker, &orphaned, &format!("[{aid}] position gone")).await;
            }
            // Once, after the first successful sync: find the broker stops that
            // protect what is tracked. A position that came from the state file
            // or from the broker carries no reliable ids of its own, and without
            // them the sibling of a fired stop outlives the position.
            if !rt.reconciled {
                rt.reconciled = true;
                recover_stop_orders(&ab.broker, tracker).await;
            }
            Some(p.total_value)
        }
        // Fail closed: keep local state rather than adopting a bogus view.
        Err(e) => {
            log::warn!("[{aid}] tracker sync skipped, portfolio unavailable: {e}");
            None
        }
    };
    // The last equity reading backs the health metrics (plan 09, stage D);
    // the journal (plan 09, stage C) keeps the curve for the dashboard.
    if let (Some(metrics), Some(value)) = (svc.metrics, portfolio_value) {
        metrics.record_equity(value);
    }
    if let (Some(store), Some(value)) = (svc.store.map(|s| s.as_ref()), portfolio_value)
        && let Err(e) = store
            .save_equity(&NewEquitySnapshot {
                account_id: aid.to_string(),
                total_value: value,
                ts: chrono::Utc::now(),
            })
            .await
    {
        log::warn!("[{aid}] equity snapshot not journaled: {e:#}");
    }
    // Drawdown against the daily baseline (spec: drawdown near the limit
    // elevates the risk score). Unknown until the day is anchored.
    let drawdown_pct = match (rt.day_start, portfolio_value) {
        (Some((_, day_equity)), Some(value)) if day_equity > 0.0 => {
            Some((day_equity - value) / day_equity * 100.0)
        }
        _ => None,
    };

    // Entries accepted but not yet confirmed filled: resolve them now, because
    // their stops are only placed once the shares actually exist.
    for pending in tracker.pending_entries() {
        let Some(order_id) = pending.entry_order_id.clone() else {
            tracker.abandon(&pending.ticker);
            continue;
        };
        match ab.broker.get_order_status(&order_id).await {
            Ok(OrderStatus::Filled) | Ok(OrderStatus::PartiallyFilled) => {
                log::info!(
                    "[{aid}] {} entry {order_id} filled - placing stops",
                    pending.ticker
                );
                let ids = place_position_stops(
                    &ab.broker,
                    &pending.ticker,
                    &pending.action,
                    pending.quantity as i32,
                    pending.stop_loss,
                    pending.take_profit,
                )
                .await;
                tracker.confirm_fill(&pending.ticker);
                tracker.set_stop_orders(&pending.ticker, ids);
            }
            Ok(OrderStatus::Rejected) | Ok(OrderStatus::Cancelled) => {
                log::warn!(
                    "[{aid}] {} entry {order_id} never filled, not tracking",
                    pending.ticker
                );
                tracker.abandon(&pending.ticker);
            }
            // Still working, or the status is unknown: keep waiting, the ticker
            // stays blocked so the bot cannot double-buy.
            Ok(other) => log::debug!(
                "[{aid}] {} entry {order_id} still {other:?}",
                pending.ticker
            ),
            Err(e) => log::warn!("[{aid}] {} entry status failed: {e}", pending.ticker),
        }
    }

    for instrument in account.instruments.iter().filter(|i| i.enabled) {
        // Re-read balance each iteration: an order on the previous instrument
        // changes it, and sizing/risk from a stale value over-allocates.
        let balance = match ab.broker.balance().await {
            Ok(b) => b,
            Err(e) => {
                log::warn!(
                    "[{}] balance query failed for {}: {} — sizing will degrade to 0",
                    aid,
                    instrument.ticker,
                    e
                );
                0.0
            }
        };
        log::info!("[{}] Analyzing {}", aid, instrument.ticker);

        // 1. Wick-aware exit check before making new decisions
        let candles =
            get_candles_for_analysis(account, ab, instrument, svc.tinvest_data, svc.finam_data)
                .await;
        // Broker stops for this ticker, taken before the check: the check removes
        // the position, and a surviving sibling stop would reverse the account.
        let stop_ids = tracker.take_stop_orders(&instrument.ticker);
        // Only candles after entry: older wicks would "stop out" a fresh position.
        let since = tracker.opened_at(&instrument.ticker);
        let mut exited = Vec::new();
        for candle in candles.iter().filter(|c| {
            since.is_some_and(|t| {
                c.time
                    .as_ref()
                    .and_then(|ts| chrono::DateTime::from_timestamp(ts.seconds, ts.nanos as u32))
                    .is_some_and(|ct| ct >= t)
            })
        }) {
            let high = client::market_data::extract_price(&candle.high)?;
            let low = client::market_data::extract_price(&candle.low)?;
            let close = client::market_data::extract_price(&candle.close)?;
            exited.append(&mut tracker.check_candle(&instrument.ticker, high, low, close));
        }

        if exited.is_empty() {
            // Nothing closed: the stops still guard the position, put them back.
            if !stop_ids.is_empty() {
                tracker.set_stop_orders(&instrument.ticker, stop_ids);
            }
        } else {
            // Supervisor calibration: the ensemble voted on this ticker, so the
            // realized exit is what its providers should be scored against.
            let outcomes: Vec<(bool, f64)> = exited
                .iter()
                .map(|pos| {
                    let long = matches!(pos.action, Action::Buy);
                    let moved_up = pos.exit_price > pos.entry_price;
                    // A long is right when price rose; a short when it fell.
                    (
                        long == moved_up,
                        (pos.exit_price - pos.entry_price) * pos.quantity,
                    )
                })
                .collect();
            let mut pending_outcomes = Vec::new();
            if let Some(supervisor) = rt.supervisor.as_mut() {
                for (correct, pnl) in &outcomes {
                    pending_outcomes.extend(supervisor.record_outcome_for(
                        &instrument.ticker,
                        *correct,
                        Some(*pnl),
                    ));
                }
            }
            if let Some(store) = svc.store {
                for row in &pending_outcomes {
                    if let Err(e) = store.save_calibration_outcome(row).await {
                        log::warn!("[{aid}] calibration outcome not persisted: {e:#}");
                    }
                }
            }
            for pos in &exited {
                log::info!(
                    "[{}] Exit via {:?} at {:.2}",
                    instrument.ticker,
                    pos.reason,
                    pos.exit_price
                );
                // The tracker dropping the position is not the broker closing it:
                // without a real close order the shares stay in the account.
                match close_position(
                    &ab.broker,
                    &instrument.ticker,
                    &pos.action,
                    pos.quantity,
                    &stop_ids,
                    &format!("{:?}", pos.reason),
                )
                .await
                {
                    Ok(Some(placed)) => {
                        if let Some(store) = svc.store {
                            let side = match pos.action {
                                Action::Buy => "Sell",
                                Action::Sell => "Buy",
                                Action::Hold => "Sell",
                            };
                            journal_order(
                                store.as_ref(),
                                aid,
                                &instrument.ticker,
                                side,
                                "Market",
                                placed.quantity,
                                Some(pos.exit_price),
                                if placed.filled { "Filled" } else { "Working" },
                                Some(&placed.order_id),
                            )
                            .await;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => log::error!(
                        "[{}] {:?} exit could not be sent to the broker: {}",
                        instrument.ticker,
                        pos.reason,
                        e
                    ),
                }
            }
        }

        let current_price = ab
            .broker
            .last_price(&instrument.ticker)
            .await
            .unwrap_or(0.0);
        // Price samples back the forward-return outcome labels (plan 09,
        // stage C): a news item recorded at T gets its 1h/1d return from here.
        if current_price > 0.0
            && let Some(store) = svc.store
            && let Err(e) = store
                .save_price_sample(&instrument.ticker, current_price, chrono::Utc::now())
                .await
        {
            log::warn!("[{}] price sample not stored: {e:#}", instrument.ticker);
        }

        // Skip analysis if we already hold a position (let it run to SL/TP)
        if tracker.has_position(&instrument.ticker) {
            log::info!("[{}] Position open, skipping analysis", instrument.ticker);
            continue;
        }

        let tech = if !candles.is_empty() {
            svc.technical_analyzer
                .analyze(&instrument.ticker, &candles)
                .ok()
        } else {
            None
        };

        // Only the `ai` strategy reads news, fundamentals and research, and it
        // reads them from the snapshot the slow pass wrote (plan 09, stage B):
        // the fast tick never waits on RSS, Perplexica or an LLM. A missing or
        // stale snapshot means deciding without that input, with a warning
        // carrying the age.
        let ai = ai_inputs_for(account, instrument);
        let signal = if ai.news || ai.fundamentals || ai.research {
            match svc.signal_store {
                Some(store) => match store.load(&instrument.ticker).await {
                    Ok(Some(snapshot)) => {
                        match crate::slow_pass::fresh_snapshot(&snapshot, svc.signal_max_age) {
                            Some(_) => Some(snapshot),
                            None => {
                                log::warn!(
                                    "[{}] signal snapshot is stale (computed_at {}, max age {}s) — deciding without it",
                                    instrument.ticker,
                                    snapshot.computed_at,
                                    svc.signal_max_age.as_secs()
                                );
                                None
                            }
                        }
                    }
                    Ok(None) => None,
                    Err(e) => {
                        log::warn!(
                            "[{}] signal snapshot unavailable: {e:#} — deciding without it",
                            instrument.ticker
                        );
                        None
                    }
                },
                None => None,
            }
        } else {
            None
        };
        let news = signal.as_ref().and_then(|s| s.news.clone());
        let fund = signal.as_ref().and_then(|s| s.fundamentals.clone());
        let market_research = signal.as_ref().and_then(|s| s.research.clone());
        let signal_computed_at = signal
            .as_ref()
            .map(|s| s.computed_at.timestamp().max(0) as u64);

        // Per-instrument detector: interleaving prices of different tickers
        // into one series produced garbage ATR/ADX.
        let detector = regimes.entry(instrument.ticker.clone()).or_insert_with(|| {
            // Warm the window from the candles already loaded this tick. Fed
            // one price per tick, a fresh detector reports `Quiet` for the
            // first 15 ticks (≥15 min at a 1-minute interval) on any market.
            let mut d = RegimeDetector::new(14, 14);
            d.seed_prices(
                candles
                    .iter()
                    .filter_map(|c| client::market_data::extract_price(&c.close).ok()),
            );
            d
        });
        if current_price > 0.0 {
            detector.add_price(current_price);
        }
        let regime = detector.detect();
        log::info!(
            "[{}] Price: {:.2}, Regime: {:?}",
            instrument.ticker,
            current_price,
            regime
        );

        let position = ab.broker.position(&instrument.ticker).await.ok().flatten();
        let pos_for_ctx = position.map(|p| agent::CurrentPosition {
            quantity: p.quantity,
            average_price: p.average_price,
            current_value: p.current_price * p.quantity as f64,
        });

        // Snapshot without the decision (tech/news/fund move into the context
        // below); the decision is attached and the snippet published right
        // after the decision is made.
        let mut snapshot = mb_api::feed::build_snapshot(
            &instrument.ticker,
            current_price,
            regime,
            tech.as_ref(),
            news.as_ref(),
            fund.as_ref(),
            None,
        );

        let ctx = DecisionContext {
            ticker: instrument.ticker.clone(),
            company_name: instrument.name.clone(),
            current_price,
            news_sentiment: news,
            technical_analysis: tech,
            fundamental_analysis: fund,
            available_balance: balance,
            current_position: pos_for_ctx,
            risk_config: account.risk_management.clone(),
            max_position_pct: instrument.max_position_pct,
            market_regime: regime,
            drawdown_pct,
            candles: candles_to_core(&candles, &instrument.ticker),
            market_research,
        };

        // The decision context as it was at decision time, journaled with the
        // decision so it can be replayed on exactly these inputs (stage C).
        let decision_snapshot = DecisionSnapshot::from_context(&ctx);
        let mut decision_path_label = if strategy.is_some() {
            "rule"
        } else if decision_mode == DecisionMode::Supervisor && svc.llm_configured {
            "supervisor"
        } else if llm_config_enabled(account, svc) {
            "llm"
        } else {
            "rule"
        };
        let mut decision = if let Some(strategy) = strategy {
            // Rule-based strategy account: the configured strategy is the decision
            // maker (not merely a dashboard entry). No signals → no trade.
            match strategy.analyze(&*ab.broker, &instrument.ticker).await {
                Ok(signals) => match signals.first() {
                    Some(signal) => signal_to_decision(&ctx, signal),
                    None => hold_decision(&instrument.ticker, current_price, "no strategy signal"),
                },
                Err(e) => {
                    log::warn!(
                        "[{}] Strategy `{}` error: {} - holding",
                        instrument.ticker,
                        strategy.name(),
                        e
                    );
                    hold_decision(&instrument.ticker, current_price, "strategy error")
                }
            }
        } else if decision_mode == DecisionMode::Supervisor && svc.llm_configured {
            let supervisor = rt.supervisor.get_or_insert_with(|| {
                let mut supervisor = SupervisorAgent::new(
                    svc.ollama.clone(),
                    svc.model_name,
                    // `None` runs the ensemble without the sentiment provider instead
                    // of failing every tick on a missing FinBERT model.
                    svc.finbert.clone(),
                    0.0,
                    // Shared decision history: few-shot prompts, win-rate risk
                    // checks and calibration all read the same records.
                    rt.agent.memory.clone(),
                );
                // Calibration survives restarts (plan 09, stage C).
                supervisor.hydrate_calibration(svc.calibration_outcomes);
                supervisor
            });
            // Sizing cap is per-instrument config; the ensemble state is not.
            supervisor.set_max_position_pct(instrument.max_position_pct);
            let decide_began = std::time::Instant::now();
            let outcome = supervisor.decide(&ctx).await;
            if let Some(metrics) = svc.metrics {
                metrics.record_provider_call(
                    "llm",
                    "supervisor_decide",
                    decide_began.elapsed(),
                    outcome.is_ok(),
                );
            }
            match outcome {
                Ok(sd) => supervisor_decision_to_trading(&ctx, sd),
                Err(e) => {
                    log::warn!("[{}] Supervisor error: {}", instrument.ticker, e);
                    hold_decision(&instrument.ticker, current_price, "supervisor error")
                }
            }
        } else if llm_config_enabled(account, svc) {
            let llm_began = std::time::Instant::now();
            let outcome = agent.make_decision(ctx.clone()).await;
            if let Some(metrics) = svc.metrics {
                metrics.record_provider_call(
                    "llm",
                    "decision",
                    llm_began.elapsed(),
                    outcome.is_ok(),
                );
            }
            match outcome {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("LLM error, fallback to rule: {}", e);
                    decision_path_label = "rule";
                    agent
                        .make_rule_based_decision(ctx.clone())
                        .await
                        .unwrap_or_else(|_| {
                            hold_decision(&instrument.ticker, current_price, "fallback")
                        })
                }
            }
        } else {
            agent.make_rule_based_decision(ctx).await?
        };
        // Which snapshot the decision was made on (plan 09, stage B), exported
        // into the decision record for replay/regression.
        decision.signal_computed_at = signal_computed_at;
        let provider_label: &str = if strategy.is_some() {
            "strategy"
        } else if decision_mode == DecisionMode::Supervisor && svc.llm_configured {
            "supervisor"
        } else if decision_path_label == "llm" {
            agent.model_name()
        } else {
            "rule"
        };
        // Decisions by action land in the health metrics (plan 09, stage D).
        if let Some(metrics) = svc.metrics {
            metrics.record_decision(&format!("{:?}", decision.action));
        }
        // Journal every decision with its context snapshot (plan 09, stage C).
        let decided_at = chrono::Utc::now();
        let mut decision_id = format!("{}-{}", aid, decided_at.timestamp_micros());
        if let Some(store) = svc.store {
            let payload = match serde_json::to_value(mb_decision::dataset::RecordedDecision {
                decision: decision.clone(),
                snapshot: decision_snapshot.clone(),
                path: Some(decision_path_label.to_string()),
            }) {
                Ok(payload) => payload,
                Err(e) => {
                    log::warn!(
                        "[{}] decision payload not serialized: {e}",
                        instrument.ticker
                    );
                    serde_json::json!({})
                }
            };
            if let Err(e) = store
                .save_decision(&NewDecision {
                    account_id: aid.to_string(),
                    ticker: instrument.ticker.clone(),
                    action: format!("{:?}", decision.action),
                    confidence: decision.confidence,
                    provider: provider_label.to_string(),
                    payload,
                    created_at: decided_at,
                })
                .await
            {
                log::warn!("[{}] decision not journaled: {e:#}", instrument.ticker);
            }
            // The journal row is the decision's stable id in the trace.
            if let Ok(rows) = store.recent_decisions(1).await
                && let Some(row) = rows.first()
                && row.ticker == instrument.ticker
            {
                decision_id = row.id.to_string();
            }
        }

        // The structured decision event (plan 09, stage D): every path —
        // rule, llm, supervisor — carries account_id, ticker and decision_id.
        tracing::info!(
            target: "decision",
            account_id = aid,
            ticker = %instrument.ticker,
            decision_id = %decision_id,
            action = ?decision.action,
            confidence = decision.confidence,
            path = decision_path_label,
            provider = provider_label,
            "decision made"
        );

        log::info!(
            "[{}] {:?} (conf: {:.2}, size: {:.1}%)",
            instrument.ticker,
            decision.action,
            decision.confidence,
            decision.position_size_pct * 100.0
        );

        // Publish the tick's analysis + decision for the dashboard. Best
        // effort: a contended feed lock drops the snippet (the next tick
        // republishes) and never breaks the trading loop.
        snapshot.decision = Some(mb_api::feed::DecisionSummary::of(&decision));
        if let Some(feed) = feed {
            feed.publish(snapshot);
        }

        let min_confidence = account
            .strategy
            .parameters
            .ai_config
            .as_ref()
            .map(|c| c.min_confidence)
            .unwrap_or(0.6);
        if decision.action != Action::Hold && decision.confidence >= min_confidence {
            // Market-hours gate: never place orders outside the MOEX session.
            if !TradingCalendar::default().is_open_with(svc.clock.as_ref()) {
                log::warn!(
                    "[{}] Order skipped: MOEX is closed (outside trading hours/holiday)",
                    instrument.ticker
                );
                continue;
            }
            // Duplicate guard: a working order on this ticker would stack a second
            // entry. The tracker blocks re-entries only after an order is recorded,
            // which happens later in this pass.
            match ab.broker.get_orders(Some(&instrument.ticker)).await {
                Ok(orders) if !orders.is_empty() => {
                    log::warn!(
                        "[{}] Order skipped: {} active order(s) already on this ticker",
                        instrument.ticker,
                        orders.len()
                    );
                    continue;
                }
                Ok(_) => {}
                // Fail closed: without the order list we cannot rule out a duplicate.
                Err(e) => {
                    log::warn!(
                        "[{}] Order skipped: active orders unavailable: {}",
                        instrument.ticker,
                        e
                    );
                    continue;
                }
            }
            // Hard pre-trade risk gate (open-positions limit, balance reserve).
            let exec_price = decision.entry_price.unwrap_or(decision.current_price);
            let qty = calc_order_quantity(
                &decision.action,
                balance,
                exec_price,
                decision.position_size_pct,
                decision.current_position,
            );
            // Fail closed: without a portfolio we can't check limits.
            let portfolio = match ab.broker.portfolio().await {
                Ok(p) => p,
                Err(e) => {
                    log::warn!(
                        "[{}] Order skipped: portfolio unavailable: {}",
                        instrument.ticker,
                        e
                    );
                    continue;
                }
            };
            let (pnl_today, daily_starting_balance) = daily_pnl(
                &mut rt.day_start,
                risk_gate::msk_today_at(svc.clock.now()),
                portfolio.total_value,
            );
            // The anchor outlives the process: a restart in the middle of a
            // losing day must not hand the account a fresh daily loss limit.
            if let Some(file) = &rt.day_start_file
                && let Err(e) = file.save(&rt.day_start)
            {
                log::warn!("[{aid}] daily-loss anchor not written: {e:#}");
            }
            let risk_input = risk_gate::PreTradeInput {
                available_balance: balance,
                open_positions: portfolio.positions.len() as u32,
                order_value: qty as f64 * exec_price,
                daily_pnl: pnl_today,
                daily_starting_balance: daily_starting_balance.max(1.0),
            };
            match risk_gate::evaluate_pre_trade(&risk_input, account.risk_management.as_ref()) {
                risk_gate::PreTradeCheck::Allow => {
                    // A Sell against a held position closes it — it does not open a
                    // short. Tracking it would block the ticker as if long, and its
                    // "stops" would guard nothing.
                    let is_close = decision.action == Action::Sell
                        && decision.current_position.is_some_and(|q| q > 0);
                    match execute_via_broker(&ab.broker, &decision, balance, svc.clock.as_ref())
                        .await
                    {
                        Ok(Some(placed)) => {
                            // Only now is this a trade: the broker accepted the order.
                            // Recording at decision time filled the memory with entries
                            // that never reached the exchange and could never be closed.
                            agent
                                .record_accepted_with_snapshot(
                                    &decision,
                                    provider_label,
                                    Some(decision_snapshot.clone()),
                                    Some(decision_path_label),
                                )
                                .await;
                            if let Some(store) = svc.store {
                                journal_order(
                                    store.as_ref(),
                                    aid,
                                    &instrument.ticker,
                                    &format!("{:?}", decision.action),
                                    &format!("{:?}", decision.order_type),
                                    placed.quantity,
                                    Some(exec_price),
                                    if placed.filled { "Filled" } else { "Working" },
                                    Some(&placed.order_id),
                                )
                                .await;
                            }
                            if is_close {
                                log::info!(
                                    "[{}] Close order {} accepted ({}), position flattened",
                                    instrument.ticker,
                                    placed.order_id,
                                    if placed.filled { "filled" } else { "working" }
                                );
                            } else if placed.filled {
                                tracker.open(
                                    &instrument.ticker,
                                    exec_price,
                                    placed.quantity as f64,
                                    decision.action.clone(),
                                    decision.stop_loss,
                                    decision.take_profit,
                                );
                            } else {
                                // Accepted but not filled: stops are deferred, and
                                // `sync` drops this entry if the broker never fills it.
                                tracker.open_pending(
                                    &instrument.ticker,
                                    exec_price,
                                    placed.quantity as f64,
                                    decision.action.clone(),
                                    decision.stop_loss,
                                    decision.take_profit,
                                    placed.order_id.clone(),
                                );
                            }
                            log::info!(
                                "[{}] Order {} accepted ({}), tracking {} shares",
                                instrument.ticker,
                                placed.order_id,
                                if placed.filled { "filled" } else { "working" },
                                placed.quantity
                            );
                        }
                        Ok(None) => {
                            log::info!("[{}] Order skipped (zero quantity)", instrument.ticker)
                        }
                        Err(e) => log::error!(
                            "[{}] Order not executed, position NOT tracked: {}",
                            instrument.ticker,
                            e
                        ),
                    }
                }
                risk_gate::PreTradeCheck::Reject(reason) => {
                    log::warn!(
                        "[{}] Order blocked by risk gate: {}",
                        instrument.ticker,
                        reason
                    );
                }
            }
        }
    }
    Ok(())
}

/// Write one accepted order to the journal and, when it filled immediately,
/// its fill (plan 09, stage C). Best effort: a journal failure is logged and
/// never blocks trading.
#[allow(clippy::too_many_arguments)]
async fn journal_order(
    store: &dyn Store,
    account_id: &str,
    ticker: &str,
    side: &str,
    order_type: &str,
    qty: i32,
    price: Option<f64>,
    status: &str,
    broker_order_id: Option<&str>,
) {
    let now = chrono::Utc::now();
    let order_id = match store
        .save_order(&NewOrder {
            account_id: account_id.to_string(),
            ticker: ticker.to_string(),
            side: side.to_string(),
            order_type: order_type.to_string(),
            qty,
            price,
            status: status.to_string(),
            client_order_id: None,
            broker_order_id: broker_order_id.map(str::to_string),
            created_at: now,
        })
        .await
    {
        Ok(id) => id,
        Err(e) => {
            log::warn!("[{account_id}] order not journaled: {e:#}");
            return;
        }
    };
    if status == "Filled"
        && let Some(price) = price
        && let Err(e) = store
            .save_fill(&NewFill {
                order_id,
                qty,
                price,
                ts: now,
            })
            .await
    {
        log::warn!("[{account_id}] fill not journaled: {e:#}");
    }
}

/// Find the broker stops that protect the tracked positions and record their
/// ids on the positions. Runs once after startup.
///
/// After a restart the positions come back from the state file or from the
/// broker, and the ones the broker handed over carry no stop ids. Without the
/// ids the tracker cannot cancel the sibling when one stop fires, and that
/// sibling would open a reverse position. Where the broker can list its stops,
/// the list replaces what was recorded: ids of stops that fired or were
/// cancelled while the bot was down drop out, and stops missing from the
/// record come in. Where it cannot, the recorded ids stay as they are.
async fn recover_stop_orders(broker: &Arc<dyn Broker>, tracker: &mut PositionTracker) {
    let tracked: Vec<(String, Action, Vec<String>)> = tracker
        .positions()
        .iter()
        .filter(|p| !p.pending)
        .map(|p| (p.ticker.clone(), p.action.clone(), p.stop_order_ids.clone()))
        .collect();
    for (ticker, action, recorded) in tracked {
        let stops = match broker.get_stop_orders(Some(&ticker)).await {
            Ok(stops) => stops,
            Err(e) => {
                log::info!(
                    "[{ticker}] {} recorded stop id(s) kept: the broker does not list its stops ({e})",
                    recorded.len()
                );
                continue;
            }
        };
        let ids: Vec<String> = stops
            .iter()
            .filter(|stop| stop.working && closes(&stop.action, &action))
            .map(|stop| stop.stop_order_id.clone())
            .collect();
        if ids != recorded {
            log::info!(
                "[{ticker}] {} working broker stop(s) protect the position ({} recorded before)",
                ids.len(),
                recorded.len()
            );
            tracker.set_stop_orders(&ticker, ids);
        }
    }
}

/// Whether a stop with direction `stop` closes a position opened in direction `position`.
fn closes(stop: &OrderAction, position: &Action) -> bool {
    matches!(
        (stop, position),
        (OrderAction::Sell, Action::Buy) | (OrderAction::Buy, Action::Sell)
    )
}

fn llm_config_enabled(account: &AccountConfig, svc: &AiServices<'_>) -> bool {
    // Spec: an account calls the LLM only when it opted in (use_llm) AND a
    // global llm_config exists. `strategy: "ai"` alone no longer forces LLM
    // calls against a default-constructed provider.
    llm_decision_on(account, svc.llm_configured)
}

fn llm_decision_on(account: &AccountConfig, llm_configured: bool) -> bool {
    llm_configured
        && account
            .strategy
            .parameters
            .ai_config
            .as_ref()
            .map(|c| c.use_llm)
            .unwrap_or(false)
}

/// Who decides for an `ai` account, spelled out for the startup log. Mirrors
/// the dispatch in [`run_ai_account`], so a mode that comes from a default is
/// on record rather than implied: `use_llm` is opt-in, and the LLM also needs
/// a global `llm_config`.
pub fn decision_path(account: &AccountConfig, llm_configured: bool) -> &'static str {
    let Some(ai) = account.strategy.parameters.ai_config.as_ref() else {
        return "rule-based (`ai_config` is not set)";
    };
    if ai.decision_mode == DecisionMode::Supervisor {
        return "supervisor ensemble (`decision_mode = \"supervisor\"`)";
    }
    if llm_decision_on(account, llm_configured) {
        "LLM (`use_llm`)"
    } else if ai.use_llm {
        "rule-based (`use_llm` is on, but there is no `llm_config`)"
    } else {
        "rule-based (`use_llm` is off)"
    }
}

#[allow(clippy::too_many_arguments)]
async fn get_candles_for_analysis(
    account: &AccountConfig,
    ab: &AccountBroker,
    instrument: &mb_config::InstrumentConfig,
    tinvest_data: Option<&mb_broker::t_invest_mcp::TInvestMcpData>,
    finam_data: Option<&mb_broker::finam_mcp::FinamMcpData>,
) -> Vec<HistoricCandle> {
    if let Some(ref sdk) = ab.sdk {
        let days = account.strategy.parameters.days_back_to_consider;
        match MarketDataService::new(sdk.clone())
            .get_5min_candles(&instrument.figi, days)
            .await
        {
            Ok(c) => {
                log::info!("Loaded {} candles for {}", c.len(), instrument.ticker);
                c
            }
            Err(e) => {
                log::warn!("Candle error: {}", e);
                vec![]
            }
        }
    } else if let Some(data) = tinvest_data {
        // Analysis-only T-Invest MCP tool: same instruments the gRPC SDK
        // would serve, without an SDK connection.
        let days = account.strategy.parameters.days_back_to_consider;
        let interval = mb_core::CandleInterval::parse(&account.strategy.parameters.interval_size)
            .unwrap_or(mb_core::CandleInterval::Min5);
        match data.candles(&instrument.ticker, interval, days).await {
            Ok(candles) => {
                log::info!(
                    "Loaded {} candles for {} via T-Invest MCP",
                    candles.len(),
                    instrument.ticker
                );
                candles.iter().map(to_historic).collect()
            }
            Err(e) => {
                log::warn!("T-Invest MCP candle error for {}: {}", instrument.ticker, e);
                vec![]
            }
        }
    } else if let Some(data) = finam_data {
        // Analysis-only Finam MCP tool: candles without a Tinkoff SDK. The
        // figi field carries the Finam `TICKER@MIC` form for Finam accounts.
        let days = account.strategy.parameters.days_back_to_consider;
        let interval = mb_core::CandleInterval::parse(&account.strategy.parameters.interval_size)
            .unwrap_or(mb_core::CandleInterval::Min5);
        match data.candles(&instrument.figi, interval, days).await {
            Ok(candles) => {
                log::info!(
                    "Loaded {} candles for {} via Finam MCP",
                    candles.len(),
                    instrument.ticker
                );
                candles.iter().map(to_historic).collect()
            }
            Err(e) => {
                log::warn!("Finam MCP candle error for {}: {}", instrument.ticker, e);
                vec![]
            }
        }
    } else {
        log::warn!(
            "No SDK for candle data - skipping TA for {}",
            instrument.ticker
        );
        vec![]
    }
}

/// SDK candles → core candles — the shape the prediction ensemble reads.
fn candles_to_core(candles: &[HistoricCandle], ticker: &str) -> Vec<mb_core::Candle> {
    use mb_broker::client::market_data::extract_price;
    candles
        .iter()
        .filter_map(|c| {
            let close = extract_price(&c.close).ok()?;
            if close <= 0.0 {
                return None;
            }
            let time = c
                .time
                .as_ref()
                .and_then(|ts| chrono::DateTime::from_timestamp(ts.seconds, ts.nanos as u32))
                .unwrap_or_else(chrono::Utc::now);
            Some(mb_core::Candle {
                open: extract_price(&c.open).unwrap_or(close),
                high: extract_price(&c.high).unwrap_or(close),
                low: extract_price(&c.low).unwrap_or(close),
                close,
                volume: c.volume as f64,
                time,
                ticker: ticker.to_string(),
            })
        })
        .collect()
}

/// core Candle → SDK HistoricCandle for the analysis pipeline.
fn to_historic(c: &mb_core::Candle) -> HistoricCandle {
    fn quotation(v: f64) -> t_invest_sdk::api::Quotation {
        let units = v.trunc() as i64;
        let nano = ((v - units as f64) * 1e9).round() as i32;
        t_invest_sdk::api::Quotation { units, nano }
    }
    HistoricCandle {
        open: Some(quotation(c.open)),
        high: Some(quotation(c.high)),
        low: Some(quotation(c.low)),
        close: Some(quotation(c.close)),
        volume: c.volume as i64,
        time: Some(prost_types::Timestamp {
            seconds: c.time.timestamp(),
            nanos: c.time.timestamp_subsec_nanos() as i32,
        }),
        is_complete: true,
        candle_source: 0,
        volume_buy: 0,
        volume_sell: 0,
    }
}

#[cfg(test)]
mod tests {
    /// The system clock for test services: real time, injected like prod
    /// (plan 09, stage D). Frozen clocks come from `mb_core::FixedClock`.
    fn system_clock() -> std::sync::Arc<dyn mb_core::Clock> {
        std::sync::Arc::new(mb_core::SystemClock)
    }

    use super::daily_pnl;
    use chrono::NaiveDate;

    #[test]
    fn daily_pnl_anchors_per_day() {
        let d1 = NaiveDate::from_ymd_opt(2026, 10, 1).unwrap();
        let d2 = d1.succ_opt().unwrap();
        let mut anchor = None;
        assert_eq!(daily_pnl(&mut anchor, d1, 1000.0), (0.0, 1000.0));
        assert_eq!(daily_pnl(&mut anchor, d1, 950.0), (-50.0, 1000.0));
        // New day: loss resets against the new opening equity.
        assert_eq!(daily_pnl(&mut anchor, d2, 950.0), (0.0, 950.0));
    }

    /// Restart safety (plan 09, stage A), end to end on the account tick: a
    /// restart with an open position finds the broker stops protecting it,
    /// records their ids, and — when one of the stops fires while the bot looks
    /// elsewhere — cancels the sibling instead of leaving it live on shares
    /// that are gone.
    mod restart {
        use anyhow::Result;
        use async_trait::async_trait;
        use llm_pipeline::OllamaProvider;

        use mb_analysis::NewsItem;
        use mb_analysis::news_llm::BatchSentimentResult;
        use mb_analysis::{
            FundamentalDataService, NewsAnalyzer, NewsSentimentAnalyzer, TechnicalAnalyzer,
        };
        use mb_api::feed::AnalysisFeed;
        use mb_broker::mock::MockBroker;
        use mb_config::AccountConfig;
        use mb_core::{Broker, OrderAction, StopOrderKind, StopOrderRequest};
        use mb_decision::agent::TradingAgent;
        use mb_execution::position_tracker::TrackedPosition;
        use mb_execution::{JsonStateFile, PositionTracker};
        use std::sync::Arc;

        use crate::account_runner::{AccountRuntime, AiServices, run_ai_account};
        use crate::broker_setup::AccountBroker;

        const TICKER: &str = "SBER";

        /// A sentiment service that must never be asked: the tick under test
        /// runs without a single headline to score.
        struct PanickingSentiment;

        #[async_trait]
        impl NewsSentimentAnalyzer for PanickingSentiment {
            async fn analyze_news_batch(
                &self,
                _ticker: &str,
                _company_name: &str,
                _items: &[NewsItem],
            ) -> Result<BatchSentimentResult> {
                panic!("sentiment was requested without a headline to score")
            }
        }

        /// An `ai` account on SBER: no news, no fundamentals, no LLM. Everything
        /// the tick decides, it decides on price alone.
        fn account() -> AccountConfig {
            serde_json::from_str(
                r#"{
                    "account_id": "test",
                    "broker": "mock",
                    "instruments": [{
                        "figi": "BBG004730N88",
                        "ticker": "SBER",
                        "name": "Сбербанк",
                        "enabled": true,
                        "max_position_pct": 0.1,
                        "analysis_config": {
                            "check_news": false,
                            "technical_analysis": true,
                            "fundamental_analysis": false,
                            "news_sources": [],
                            "technical_indicators": [],
                            "fundamental_metrics": []
                        }
                    }],
                    "strategy": {
                        "strategy": "ai",
                        "parameters": {
                            "interval_size": "1h",
                            "days_back_to_consider": 30,
                            "quantity_limit": 1,
                            "check_interval": 60
                        }
                    }
                }"#,
            )
            .expect("test account parses")
        }

        fn stop(kind: StopOrderKind, stop_price: f64) -> StopOrderRequest {
            StopOrderRequest {
                instrument: TICKER.to_string(),
                action: OrderAction::Sell,
                kind,
                quantity: 10,
                stop_price,
                price: None,
                account_id: "test".to_string(),
                client_order_id: None,
            }
        }

        /// Everything a tick needs besides the broker and the runtime: services
        /// that are local and answer nothing.
        struct Offline {
            technical: TechnicalAnalyzer,
            news: NewsAnalyzer,
            sentiment: PanickingSentiment,
            fundamental: FundamentalDataService,
            ollama: Arc<dyn llm_pipeline::ChatProvider>,
            clock: Arc<dyn mb_core::Clock>,
        }

        impl Offline {
            fn new() -> Self {
                Offline {
                    technical: TechnicalAnalyzer::new(),
                    news: NewsAnalyzer::new(Vec::new()),
                    sentiment: PanickingSentiment,
                    fundamental: FundamentalDataService::new(),
                    ollama: Arc::new(OllamaProvider::new(
                        "test".to_string(),
                        "http://127.0.0.1".to_string(),
                        1,
                    )),
                    clock: super::system_clock(),
                }
            }

            fn services(&self) -> AiServices<'_> {
                AiServices {
                    technical_analyzer: &self.technical,
                    news_analyzer: &self.news,
                    news_sentiment: &self.sentiment,
                    fundamental_data: &self.fundamental,
                    ollama: &self.ollama,
                    model_name: "test",
                    research: None,
                    graph_researcher: None,
                    finam_data: None,
                    tinvest_data: None,
                    finbert: None,
                    llm_configured: false,
                    finbert_sentiment: None,
                    signal_store: None,
                    signal_max_age: std::time::Duration::from_secs(900),
                    store: None,
                    calibration_outcomes: &[],
                    clock: &self.clock,
                    metrics: None,
                }
            }
        }

        /// The broker of the scenario: a held position with two working stops.
        async fn broker_with_position() -> Arc<MockBroker> {
            let mock = Arc::new(MockBroker::new("test".to_string(), 100_000.0));
            mock.set_price(TICKER, 100.0).await;
            mock.set_position(TICKER, 10, 95.0).await;
            mock.place_stop_order(stop(StopOrderKind::StopLoss, 90.0))
                .await
                .expect("stop loss placed");
            mock.place_stop_order(stop(StopOrderKind::TakeProfit, 110.0))
                .await
                .expect("take profit placed");
            mock
        }

        /// One tick of `account` against `ab`, writing its restart state to
        /// `dir`; the published analysis comes back for assertions.
        async fn tick(
            account: &AccountConfig,
            ab: &AccountBroker,
            rt: &mut AccountRuntime,
            dir: &std::path::Path,
        ) {
            let offline = Offline::new();
            let svc = offline.services();
            let feed = AnalysisFeed::new();
            let mut regimes = std::collections::HashMap::new();
            run_ai_account(account, ab, rt, &svc, &mut regimes, Some(feed.as_ref()))
                .await
                .expect("tick completes");
            let _ = feed.snapshots();
            let _ = dir;
        }

        #[tokio::test]
        async fn restart_finds_the_stops_and_cancels_the_sibling_when_one_fires() {
            let dir = std::env::temp_dir().join(format!(
                "mb-restart-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_micros()
            ));
            let mock = broker_with_position().await;
            let ab = AccountBroker {
                broker: mock.clone() as Arc<dyn Broker>,
                sdk: None,
            };
            let agent = Arc::new(
                TradingAgent::new(
                    Arc::new(OllamaProvider::new(
                        "test".to_string(),
                        "http://127.0.0.1".to_string(),
                        1,
                    )),
                    "test".to_string(),
                    None,
                )
                .expect("agent without a memory file"),
            );
            let positions_file = JsonStateFile::new(dir.join("positions.json"));
            let mut rt = AccountRuntime {
                agent: agent.clone(),
                tracker: PositionTracker::with_state_file(
                    Some(agent.memory.clone()),
                    positions_file.clone(),
                ),
                strategy: None,
                supervisor: None,
                day_start: None,
                day_start_file: Some(JsonStateFile::new(dir.join("day_start.json"))),
                reconciled: false,
            };

            // Tick 1 — the first after the restart. The position was adopted
            // from the broker, and the two working stops were found and recorded.
            tick(&account(), &ab, &mut rt, &dir).await;
            let tracked = rt
                .tracker
                .positions()
                .first()
                .expect("the position is tracked")
                .clone();
            assert_eq!(tracked.ticker, TICKER);
            assert_eq!(
                tracked.stop_order_ids,
                vec![sl_id(&mock).await, tp_id(&mock).await],
                "both broker stops protect the position"
            );
            // And the state file holds the same ids for the next restart.
            let stored = positions_file
                .load::<Vec<TrackedPosition>>()
                .unwrap()
                .expect("positions written");
            assert_eq!(stored[0].stop_order_ids, tracked.stop_order_ids);

            // The broker's stop-loss fires while the bot is between ticks: the
            // position is gone, the take-profit is still resting.
            mock.set_price(TICKER, 80.0).await;
            assert!(
                mock.position(TICKER).await.unwrap().is_none(),
                "the stop loss flattened the position"
            );
            assert_eq!(mock.get_stop_orders(Some(TICKER)).await.unwrap().len(), 1);

            // Tick 2 — the drop is noticed and the sibling stop is cancelled.
            tick(&account(), &ab, &mut rt, &dir).await;
            assert!(
                mock.get_stop_orders(Some(TICKER)).await.unwrap().is_empty(),
                "the sibling stop must not outlive the position"
            );
            assert!(rt.tracker.positions().is_empty());

            // A third restart has nothing left to restore.
            let clean = PositionTracker::with_state_file(
                Some(agent.memory.clone()),
                JsonStateFile::new(dir.join("positions.json")),
            );
            assert!(clean.positions().is_empty());
            let _ = std::fs::remove_dir_all(&dir);

            async fn sl_id(mock: &Arc<MockBroker>) -> String {
                mock.get_stop_orders(Some("SBER"))
                    .await
                    .unwrap()
                    .iter()
                    .find(|s| s.stop_price < 100.0)
                    .expect("stop loss")
                    .stop_order_id
                    .clone()
            }
            async fn tp_id(mock: &Arc<MockBroker>) -> String {
                mock.get_stop_orders(Some("SBER"))
                    .await
                    .unwrap()
                    .iter()
                    .find(|s| s.stop_price > 100.0)
                    .expect("take profit")
                    .stop_order_id
                    .clone()
            }
        }

        /// The daily-loss anchor outlives a restart: the limit is still measured
        /// against the equity the day opened with.
        #[test]
        fn daily_loss_anchor_survives_a_restart() {
            use mb_execution::risk_gate::{daily_pnl, msk_today};

            let dir = std::env::temp_dir().join(format!(
                "mb-anchor-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_micros()
            ));
            let file = JsonStateFile::new(dir.join("day_start.json"));
            let today = msk_today();

            // First run: the day's anchor is written when the equity is read.
            let mut anchor: Option<(chrono::NaiveDate, f64)> = None;
            assert_eq!(daily_pnl(&mut anchor, today, 1000.0), (0.0, 1000.0));
            file.save(&anchor).unwrap();

            // Restart in the middle of the losing day.
            let mut restored = file.load().unwrap().flatten();
            assert_eq!(restored, Some((today, 1000.0)));
            assert_eq!(
                daily_pnl(&mut restored, today, 950.0),
                (-50.0, 1000.0),
                "the loss counts from the day's open, not from the restart"
            );
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    mod decision_path {
        use mb_config::AccountConfig;

        use crate::account_runner::decision_path;

        /// An `ai` account; `ai_config` is spliced in verbatim when given.
        fn ai_account(ai_config: Option<&str>) -> AccountConfig {
            let ai = ai_config
                .map(|c| format!(",\"ai_config\": {c}"))
                .unwrap_or_default();
            serde_json::from_str(&format!(
                r#"{{
                    "instruments": [{{
                        "figi": "f", "ticker": "T", "name": "T", "enabled": true,
                        "max_position_pct": 0.1,
                        "analysis_config": {{
                            "check_news": false, "technical_analysis": false,
                            "fundamental_analysis": false, "news_sources": [],
                            "technical_indicators": [], "fundamental_metrics": []
                        }}
                    }}],
                    "strategy": {{ "strategy": "ai", "parameters": {{
                        "interval_size": "1h", "days_back_to_consider": 30,
                        "quantity_limit": 1, "check_interval": 60{ai}
                    }} }}
                }}"#
            ))
            .expect("account parses")
        }

        #[test]
        fn names_the_effective_mode() {
            assert!(
                decision_path(&ai_account(None), true).starts_with("rule-based"),
                "no ai_config"
            );
            // `use_llm` is opt-in: a bare `ai_config` stays rule-based even
            // with a global llm_config.
            assert!(
                decision_path(&ai_account(Some("{}")), true).starts_with("rule-based"),
                "bare ai_config"
            );
            // An account that did opt in still needs the global llm_config.
            let on = ai_account(Some(r#"{"use_llm": true}"#));
            assert!(
                decision_path(&on, false).starts_with("rule-based"),
                "no llm_config"
            );
            assert_eq!(decision_path(&on, true), "LLM (`use_llm`)");
            // The supervisor ensemble decides before either is consulted.
            let supervisor =
                ai_account(Some(r#"{"use_llm": true, "decision_mode": "supervisor"}"#));
            assert!(
                decision_path(&supervisor, false).starts_with("supervisor"),
                "supervisor"
            );
        }
    }

    /// AI inputs are a property of the strategy type: a price-only strategy
    /// must get through its tick without touching news, fundamentals or research.
    mod ai_inputs {
        use llm_pipeline::OllamaProvider;

        use mb_analysis::NewsItem;
        use mb_analysis::news_llm::BatchSentimentResult;
        use mb_analysis::{FundamentalDataService, NewsAnalyzer, NewsSentimentAnalyzer};
        use mb_api::feed::{AnalysisFeed, AnalysisSnapshot};
        use mb_broker::mock::MockBroker;
        use mb_config::{AccountConfig, StrategyType};
        use mb_decision::agent::TradingAgent;
        use mb_execution::PositionTracker;
        use mb_research::{MemorySignalStore, SignalSnapshot, SignalStore};
        use std::sync::Arc;
        use std::time::Duration;

        use async_trait::async_trait;
        use chrono::Utc;

        use crate::account_runner::{
            AccountRuntime, AiInputs, AiServices, ai_inputs_for, rule_strategy_kind, run_ai_account,
        };
        use crate::broker_setup::AccountBroker;
        use crate::slow_pass::{SlowServices, run_slow_pass};
        use crate::strategy_setup::create_strategy;

        /// A sentiment service that must never be asked: the ticks under test
        /// either decide on price alone or run without any headline to score.
        struct PanickingSentiment;

        #[async_trait]
        impl NewsSentimentAnalyzer for PanickingSentiment {
            async fn analyze_news_batch(
                &self,
                _ticker: &str,
                _company_name: &str,
                _items: &[NewsItem],
            ) -> anyhow::Result<BatchSentimentResult> {
                panic!("sentiment was requested without a headline to score")
            }
        }

        /// One SBER instrument with `check_news` on; `strategy` decides who reads it.
        fn account(strategy: &str) -> AccountConfig {
            serde_json::from_str(&format!(
                r#"{{
                    "account_id": "test",
                    "broker": "mock",
                    "instruments": [{{
                        "figi": "BBG004730N88",
                        "ticker": "SBER",
                        "name": "Сбербанк",
                        "enabled": true,
                        "max_position_pct": 0.1,
                        "analysis_config": {{
                            "check_news": true,
                            "technical_analysis": true,
                            "fundamental_analysis": false,
                            "news_sources": [],
                            "technical_indicators": [],
                            "fundamental_metrics": []
                        }}
                    }}],
                    "strategy": {{
                        "strategy": "{strategy}",
                        "parameters": {{
                            "interval_size": "1h",
                            "days_back_to_consider": 30,
                            "quantity_limit": 1,
                            "check_interval": 60
                        }}
                    }}
                }}"#
            ))
            .expect("test account parses")
        }

        /// One tick of `account` against a mock broker with an empty feed and no
        /// slow pass running: whatever the store holds is all the tick can read.
        async fn tick(
            account: &AccountConfig,
            store: Arc<dyn SignalStore>,
        ) -> Vec<AnalysisSnapshot> {
            tick_with_db(account, store, None, None).await
        }

        #[allow(clippy::too_many_arguments)]
        async fn tick_with_db(
            account: &AccountConfig,
            store: Arc<dyn SignalStore>,
            db: Option<&Arc<dyn mb_store::Store>>,
            metrics: Option<&Arc<mb_research::metrics::BotMetrics>>,
        ) -> Vec<AnalysisSnapshot> {
            let agent = Arc::new(
                TradingAgent::new(
                    Arc::new(OllamaProvider::new(
                        "test".to_string(),
                        "http://127.0.0.1".to_string(),
                        1,
                    )),
                    "test".to_string(),
                    None,
                )
                .expect("agent without a memory file"),
            );
            let strategy =
                rule_strategy_kind(account).map(|_| create_strategy(account, agent.clone()));
            let mock = Arc::new(MockBroker::new("test".to_string(), 100_000.0));
            mock.set_price("SBER", 250.0).await;
            let ab = AccountBroker {
                broker: mock,
                sdk: None,
            };
            let mut rt = AccountRuntime {
                agent,
                tracker: PositionTracker::new(None),
                strategy,
                supervisor: None,
                day_start: None,
                day_start_file: None,
                reconciled: false,
            };
            let technical_analyzer = mb_analysis::TechnicalAnalyzer::new();
            let news_analyzer = Arc::new(NewsAnalyzer::new(Vec::new()));
            let sentiment = PanickingSentiment;
            let fundamental_data = Arc::new(FundamentalDataService::new());
            let ollama: Arc<dyn llm_pipeline::ChatProvider> = Arc::new(OllamaProvider::new(
                "test".to_string(),
                "http://127.0.0.1".to_string(),
                1,
            ));
            let svc = AiServices {
                technical_analyzer: &technical_analyzer,
                news_analyzer: news_analyzer.as_ref(),
                news_sentiment: &sentiment,
                fundamental_data: fundamental_data.as_ref(),
                ollama: &ollama,
                model_name: "test",
                research: None,
                graph_researcher: None,
                finam_data: None,
                tinvest_data: None,
                finbert: None,
                llm_configured: false,
                finbert_sentiment: None,
                signal_store: Some(store.as_ref()),
                signal_max_age: Duration::from_secs(900),
                store: db,
                calibration_outcomes: &[],
                clock: &super::system_clock(),
                metrics,
            };
            let feed = AnalysisFeed::new();
            let mut regimes = std::collections::HashMap::new();
            run_ai_account(
                account,
                &ab,
                &mut rt,
                &svc,
                &mut regimes,
                Some(feed.as_ref()),
            )
            .await
            .expect("tick completes");
            feed.snapshots()
        }

        /// Slow-pass services over `store`, with no feeds, no research and a
        /// sentiment service that panics if it is ever asked (no headlines).
        fn slow_services(store: Arc<dyn SignalStore>) -> SlowServices {
            SlowServices {
                news_analyzer: Arc::new(NewsAnalyzer::new(Vec::new())),
                news_sentiment: Arc::new(PanickingSentiment),
                finbert_sentiment: None,
                fundamental_data: Arc::new(FundamentalDataService::new()),
                research: None,
                graph_researcher: None,
                signal_store: store,
                store: None,
                metrics: None,
            }
        }

        fn news(ticker: &str) -> mb_analysis::NewsSentiment {
            mb_analysis::NewsSentiment {
                ticker: ticker.to_string(),
                overall_sentiment: mb_analysis::Sentiment::Positive,
                sentiment_score: 0.6,
                articles_count: 1,
                articles: vec![],
                key_events: vec![],
            }
        }

        #[test]
        fn ai_inputs_follow_the_strategy_type() {
            let mut acc = account("interval");
            let price_only = AiInputs {
                news: false,
                fundamentals: false,
                research: false,
            };
            assert_eq!(ai_inputs_for(&acc, &acc.instruments[0]), price_only);
            // `check_news` and `fundamental_analysis` describe the dashboard
            // only: they do not turn the inputs on for a price-only strategy.
            acc.instruments[0].analysis_config.fundamental_analysis = true;
            assert_eq!(ai_inputs_for(&acc, &acc.instruments[0]), price_only);

            // Only `ai` reads them, and then per its instrument flags; research
            // is per-account opt-in (`use_perplexica`), not first-account global.
            acc.strategy.strategy = StrategyType::Ai;
            assert_eq!(
                ai_inputs_for(&acc, &acc.instruments[0]),
                AiInputs {
                    news: true,
                    fundamentals: true,
                    research: false,
                }
            );
            acc.strategy.parameters.ai_config = Some(mb_config::AiConfig {
                use_perplexica: true,
                ..Default::default()
            });
            assert_eq!(
                ai_inputs_for(&acc, &acc.instruments[0]),
                AiInputs {
                    news: true,
                    fundamentals: true,
                    research: true,
                }
            );
        }

        #[tokio::test]
        async fn price_only_tick_skips_the_news_pass() {
            let store: Arc<dyn SignalStore> = Arc::new(MemorySignalStore::new());
            let snapshots = tick(&account("momentum"), store).await;
            let snapshot = snapshots.last().expect("the tick published its analysis");
            assert_eq!(snapshot.ticker, "SBER");
            assert!(snapshot.news.is_none(), "{snapshot:?}");
        }

        #[tokio::test]
        async fn ai_tick_reads_the_slow_pass_snapshot() {
            let acc = account("ai");
            let store: Arc<dyn SignalStore> = Arc::new(MemorySignalStore::new());
            let slow = slow_services(store.clone());
            run_slow_pass(&acc, &slow, 2).await.expect("slow pass");
            assert!(store.load("SBER").await.unwrap().is_some());

            let snapshots = tick(&acc, store).await;
            let snapshot = snapshots.last().expect("the tick published its analysis");
            // The slow pass ran before the tick: its snapshot reaches the tick.
            assert!(snapshot.news.is_some(), "{snapshot:?}");
        }

        #[tokio::test]
        async fn ai_tick_without_a_snapshot_decides_without_news() {
            let store: Arc<dyn SignalStore> = Arc::new(MemorySignalStore::new());
            // PanickingSentiment would blow up if the tick tried to fetch
            // sentiment itself; the empty store means it decides without news.
            let snapshots = tick(&account("ai"), store).await;
            let snapshot = snapshots.last().expect("the tick published its analysis");
            assert!(snapshot.news.is_none(), "{snapshot:?}");
        }

        #[tokio::test]
        async fn tick_journals_decision_equity_and_price_and_replays_the_snapshot() {
            let acc = account("momentum");
            let signals: Arc<dyn SignalStore> = Arc::new(MemorySignalStore::new());
            let db: Arc<dyn mb_store::Store> = Arc::new(mb_store::MemoryStore::new());
            let metrics = Arc::new(mb_research::metrics::BotMetrics::new());
            tick_with_db(&acc, signals, Some(&db), Some(&metrics)).await;

            let decisions = db.recent_decisions(10).await.unwrap();
            assert_eq!(decisions.len(), 1, "one decision per instrument per tick");
            assert_eq!(decisions[0].ticker, "SBER");
            assert_eq!(decisions[0].action, "Hold");
            assert!(db.recent_orders(10).await.unwrap().is_empty());
            assert_eq!(db.equity_curve(Some("test"), 10).await.unwrap().len(), 1);
            assert_eq!(db.price_samples("SBER", None).await.unwrap().len(), 1);

            // The health metrics saw the same tick (plan 09, stage D); the
            // tick duration itself is recorded by the trading loop in main.
            let snap = metrics.snapshot();
            assert_eq!(snap.decisions["Hold"], 1);
            assert!(snap.last_equity.is_some(), "equity recorded");

            // The journaled payload replays to the same decision on the
            // recorded snapshot (no feeds, no broker).
            let agent = TradingAgent::new(
                Arc::new(OllamaProvider::new(
                    "test".to_string(),
                    "http://127.0.0.1".to_string(),
                    1,
                )),
                "test".to_string(),
                None,
            )
            .unwrap();
            let replayed = mb_decision::dataset::replay_payload(&agent, &decisions[0].payload)
                .await
                .expect("replay");
            assert_eq!(format!("{:?}", replayed.action), decisions[0].action);
            assert!(decisions[0].payload["snapshot"].is_object());
            assert_eq!(decisions[0].payload["path"], "rule");
        }

        #[tokio::test]
        async fn a_stale_snapshot_is_ignored_by_the_tick() {
            let acc = account("ai");
            let store: Arc<dyn SignalStore> = Arc::new(MemorySignalStore::new());
            store
                .save(&SignalSnapshot {
                    ticker: "SBER".to_string(),
                    computed_at: Utc::now() - chrono::Duration::hours(2),
                    news: Some(news("SBER")),
                    fundamentals: None,
                    research: None,
                })
                .await
                .unwrap();
            let snapshots = tick(&acc, store).await;
            let snapshot = snapshots.last().expect("the tick published its analysis");
            assert!(
                snapshot.news.is_none(),
                "stale snapshot must be ignored: {snapshot:?}"
            );
        }

        #[tokio::test]
        async fn slow_pass_is_a_noop_for_a_rule_account() {
            let store = Arc::new(MemorySignalStore::new());
            let slow = slow_services(store.clone());
            run_slow_pass(&account("momentum"), &slow, 2)
                .await
                .expect("no-op slow pass");
            assert!(store.is_empty());
        }

        async fn hung_server() -> u16 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                let mut kept = Vec::new();
                loop {
                    if let Ok((socket, _)) = listener.accept().await {
                        kept.push(socket);
                    }
                }
            });
            port
        }

        async fn tick_with_llm(
            account: &AccountConfig,
            ollama: Arc<dyn llm_pipeline::ChatProvider>,
        ) -> Vec<AnalysisSnapshot> {
            let agent = Arc::new(
                TradingAgent::new(ollama.clone(), "test".to_string(), None)
                    .expect("agent without a memory file")
                    // The budget rides the request (plan 09, stage E).
                    .with_call_timeout(Duration::from_millis(150)),
            );
            let strategy =
                rule_strategy_kind(account).map(|_| create_strategy(account, agent.clone()));
            let ab = AccountBroker {
                broker: Arc::new(MockBroker::new("test".to_string(), 100_000.0)),
                sdk: None,
            };
            let store: Arc<dyn SignalStore> = Arc::new(MemorySignalStore::new());
            let mut rt = AccountRuntime {
                agent,
                tracker: PositionTracker::new(None),
                strategy,
                supervisor: None,
                day_start: None,
                day_start_file: None,
                reconciled: false,
            };
            let technical_analyzer = mb_analysis::TechnicalAnalyzer::new();
            let news_analyzer = Arc::new(NewsAnalyzer::new(Vec::new()));
            let sentiment = PanickingSentiment;
            let fundamental_data = Arc::new(FundamentalDataService::new());
            let svc = AiServices {
                technical_analyzer: &technical_analyzer,
                news_analyzer: news_analyzer.as_ref(),
                news_sentiment: &sentiment,
                fundamental_data: fundamental_data.as_ref(),
                ollama: &ollama,
                model_name: "test",
                research: None,
                graph_researcher: None,
                finam_data: None,
                tinvest_data: None,
                finbert: None,
                llm_configured: true,
                finbert_sentiment: None,
                signal_store: Some(store.as_ref()),
                signal_max_age: Duration::from_secs(900),
                store: None,
                calibration_outcomes: &[],
                clock: &super::system_clock(),
                metrics: None,
            };
            let feed = AnalysisFeed::new();
            let mut regimes = std::collections::HashMap::new();
            run_ai_account(
                account,
                &ab,
                &mut rt,
                &svc,
                &mut regimes,
                Some(feed.as_ref()),
            )
            .await
            .expect("tick completes");
            feed.snapshots()
        }

        /// Stage B criterion: a hung LLM must not stall the tick. The provider
        /// carries a short timeout; the tick falls back to the rule-based path
        /// instead of waiting on the unanswered call.
        #[tokio::test]
        async fn a_hung_llm_does_not_stall_the_tick() {
            let mut acc = account("ai");
            acc.strategy.parameters.ai_config = Some(mb_config::AiConfig {
                use_llm: true,
                ..Default::default()
            });
            acc.instruments[0].analysis_config.check_news = false;
            let port = hung_server().await;
            let ollama: Arc<dyn llm_pipeline::ChatProvider> =
                Arc::new(OllamaProvider::with_timeout(
                    "test".to_string(),
                    "http://127.0.0.1".to_string(),
                    port,
                    Duration::from_millis(150),
                ));
            let started = std::time::Instant::now();
            let snapshots =
                tokio::time::timeout(Duration::from_secs(2), tick_with_llm(&acc, ollama))
                    .await
                    .expect("the tick must return, not wait for the hung LLM");
            let elapsed = started.elapsed();
            assert!(
                elapsed < Duration::from_secs(2),
                "tick took {elapsed:?} with a hung LLM"
            );
            let snapshot = snapshots.last().expect("the tick published its analysis");
            assert_eq!(
                snapshot.decision.as_ref().map(|d| d.action.as_str()),
                Some("Hold"),
                "fallback answered instead of the hung LLM"
            );
        }

        #[tokio::test]
        async fn slow_pass_runs_for_an_ai_account() {
            let store = Arc::new(MemorySignalStore::new());
            let slow = slow_services(store.clone());
            run_slow_pass(&account("ai"), &slow, 2)
                .await
                .expect("slow pass");
            assert!(store.load("SBER").await.unwrap().is_some());
        }
    }
}

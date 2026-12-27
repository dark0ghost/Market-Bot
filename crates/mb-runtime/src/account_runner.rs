//! Per-account execution pipelines: grid bots and the AI/standard analysis loop.

use anyhow::Result;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use t_invest_sdk::api::HistoricCandle;

use llm_pipeline::OllamaProvider;
use mb_analysis::{
    FundamentalDataService, NewsAnalyzer, NewsItem, NewsSentiment, NewsSentimentAnalyzer,
    RegimeDetector, TechnicalAnalyzer,
};
use mb_broker::client::{self, MarketDataService};
use mb_config::{AccountConfig, DecisionMode, StrategyType};
use mb_core::OrderStatus;
use mb_decision::agent::multi_agent::SupervisorAgent;
use mb_decision::agent::{self, Action, DecisionContext, ResearchAgent, TradingAgent};
use mb_execution::PositionTracker;
use mb_execution::risk_gate::{self, daily_pnl, msk_today};
use mb_ml::nlp::FinBertInference;
use mb_strategy::{GridBot, GridBotConfig, TradingCalendar};

use crate::broker_setup::AccountBroker;
use crate::decision_map::{signal_to_decision, supervisor_decision_to_trading};
use crate::order_execution::{close_position, execute_via_broker, place_position_stops};
use crate::order_sizing::{calc_order_quantity, hold_decision};

/// Services shared by every account running the AI/standard pipeline.
pub struct AiServices<'a> {
    pub technical_analyzer: &'a TechnicalAnalyzer,
    pub news_analyzer: &'a NewsAnalyzer,
    pub news_sentiment: &'a dyn NewsSentimentAnalyzer,
    pub fundamental_data: &'a FundamentalDataService,
    pub ollama: &'a OllamaProvider,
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
}

/// Spawn one GridBot task per enabled instrument. Grid requires the Tinkoff SDK.
/// Returned handles finish once the bots have cancelled their orders on shutdown.
pub async fn run_grid_account(
    account: &AccountConfig,
    ab: &AccountBroker,
    paused: Arc<AtomicBool>,
    shutdown: watch::Receiver<bool>,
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
        let bot_config = GridBotConfig {
            account_id: account_id.clone(),
            figi: instrument.figi.clone(),
            ticker: instrument.ticker.clone(),
            grid_config: grid_cfg.clone(),
            check_interval_secs: check_interval as u64,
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
            research: true,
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
            Some(p.total_value)
        }
        // Fail closed: keep local state rather than adopting a bogus view.
        Err(e) => {
            log::warn!("[{aid}] tracker sync skipped, portfolio unavailable: {e}");
            None
        }
    };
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
            if let Some(supervisor) = rt.supervisor.as_mut() {
                for (correct, pnl) in &outcomes {
                    supervisor.record_outcome(*correct, Some(*pnl));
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
                if let Err(e) = close_position(
                    &ab.broker,
                    &instrument.ticker,
                    &pos.action,
                    pos.quantity,
                    &stop_ids,
                    &format!("{:?}", pos.reason),
                )
                .await
                {
                    log::error!(
                        "[{}] {:?} exit could not be sent to the broker: {}",
                        instrument.ticker,
                        pos.reason,
                        e
                    );
                }
            }
        }

        let current_price = ab
            .broker
            .last_price(&instrument.ticker)
            .await
            .unwrap_or(0.0);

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

        // Only the `ai` strategy reads news, fundamentals and research. Any
        // other strategy would just pay their latency (LLM sentiment included).
        let ai = ai_inputs_for(account, instrument);
        let news = if ai.news {
            get_news_for_instrument(instrument, svc.news_analyzer, svc.news_sentiment).await
        } else {
            None
        };
        let fund = if ai.fundamentals {
            svc.fundamental_data
                .get_fundamental_data(&instrument.ticker, &instrument.name)
                .await
                .ok()
                .flatten()
        } else {
            None
        };

        // Research source: the multi-step graph (plan 08) when enabled, the
        // legacy three-query Perplexica agent otherwise. A total failure
        // leaves market_research empty rather than blocking the decision.
        let market_research = if !ai.research {
            None
        } else {
            match svc.graph_researcher {
                Some(runner) => runner.research(&instrument.ticker, &instrument.name).await,
                None => match svc.research {
                    Some(research) => {
                        research
                            .research(&instrument.ticker, &instrument.name)
                            .await
                    }
                    None => None,
                },
            }
        };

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

        let decision = if let Some(strategy) = strategy {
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
        } else if decision_mode == DecisionMode::Supervisor {
            let supervisor = rt.supervisor.get_or_insert_with(|| {
                SupervisorAgent::new(
                    svc.ollama.clone(),
                    svc.model_name,
                    // `None` runs the ensemble without the sentiment provider instead
                    // of failing every tick on a missing FinBERT model.
                    svc.finbert.clone(),
                    0.0,
                    // Shared decision history: few-shot prompts, win-rate risk
                    // checks and calibration all read the same records.
                    rt.agent.memory.clone(),
                )
            });
            // Sizing cap is per-instrument config; the ensemble state is not.
            supervisor.set_max_position_pct(instrument.max_position_pct);
            match supervisor.decide(&ctx).await {
                Ok(sd) => supervisor_decision_to_trading(&ctx, sd),
                Err(e) => {
                    log::warn!("[{}] Supervisor error: {}", instrument.ticker, e);
                    hold_decision(&instrument.ticker, current_price, "supervisor error")
                }
            }
        } else if llm_config_enabled(account, svc) {
            match agent.make_decision(ctx.clone()).await {
                Ok(d) => d,
                Err(e) => {
                    log::warn!("LLM error, fallback to rule: {}", e);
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
            if !TradingCalendar::default().is_open_now() {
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
            let (pnl_today, daily_starting_balance) =
                daily_pnl(&mut rt.day_start, msk_today(), portfolio.total_value);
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
                    match execute_via_broker(&ab.broker, &decision, balance).await {
                        Ok(Some(placed)) => {
                            // Only now is this a trade: the broker accepted the order.
                            // Recording at decision time filled the memory with entries
                            // that never reached the exchange and could never be closed.
                            let provider = if strategy.is_some() {
                                "strategy"
                            } else if decision_mode == DecisionMode::Supervisor {
                                "supervisor"
                            } else {
                                agent.model_name()
                            };
                            agent.record_accepted(&decision, provider).await;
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

async fn get_news_for_instrument(
    instrument: &mb_config::InstrumentConfig,
    analyzer: &NewsAnalyzer,
    news_sentiment: &dyn NewsSentimentAnalyzer,
) -> Option<NewsSentiment> {
    if !instrument.analysis_config.check_news {
        return None;
    }
    let base = analyzer
        .analyze(&instrument.ticker, &instrument.name)
        .await
        .ok()?;
    if base.articles_count == 0 {
        return Some(base);
    }
    let items: Vec<NewsItem> = base
        .articles
        .iter()
        .take(5)
        .map(|a| NewsItem {
            title: a.title.clone(),
            content: a.content.clone(),
            source: a.source.clone(),
            url: a.url.clone(),
        })
        .collect();

    match news_sentiment
        .analyze_news_batch(&instrument.ticker, &instrument.name, &items)
        .await
    {
        Ok(enh) => Some(NewsSentiment {
            ticker: instrument.ticker.clone(),
            overall_sentiment: enh.overall_sentiment,
            sentiment_score: enh.sentiment_score,
            articles_count: base.articles_count,
            articles: base.articles,
            key_events: enh.key_events,
        }),
        Err(e) => {
            log::warn!("News sentiment error: {}", e);
            Some(base)
        }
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
        use mb_decision::agent::{OllamaQuery, TradingAgent};
        use mb_execution::PositionTracker;
        use std::sync::Arc;

        use async_trait::async_trait;

        use crate::account_runner::{
            AccountRuntime, AiInputs, AiServices, ai_inputs_for, rule_strategy_kind, run_ai_account,
        };
        use crate::broker_setup::AccountBroker;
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

        /// One tick of `account` against a mock broker, with no feed, no research
        /// and no LLM configured. Returns what the tick published.
        async fn tick(account: &AccountConfig) -> Vec<AnalysisSnapshot> {
            let agent = Arc::new(
                TradingAgent::new(
                    Box::new(OllamaQuery::new(OllamaProvider::new(
                        "test".to_string(),
                        "http://127.0.0.1".to_string(),
                        1,
                    ))),
                    "test".to_string(),
                    None,
                )
                .expect("agent without a memory file"),
            );
            let strategy =
                rule_strategy_kind(account).map(|_| create_strategy(account, agent.clone()));
            let ab = AccountBroker {
                broker: Arc::new(MockBroker::new("test".to_string(), 100_000.0)),
                sdk: None,
            };
            let mut rt = AccountRuntime {
                agent,
                tracker: PositionTracker::new(None),
                strategy,
                supervisor: None,
                day_start: None,
            };
            let technical_analyzer = mb_analysis::TechnicalAnalyzer::new();
            let news_analyzer = NewsAnalyzer::new(Vec::new());
            let sentiment = PanickingSentiment;
            let fundamental_data = FundamentalDataService::new();
            let ollama = OllamaProvider::new("test".to_string(), "http://127.0.0.1".to_string(), 1);
            let svc = AiServices {
                technical_analyzer: &technical_analyzer,
                news_analyzer: &news_analyzer,
                news_sentiment: &sentiment,
                fundamental_data: &fundamental_data,
                ollama: &ollama,
                model_name: "test",
                research: None,
                graph_researcher: None,
                finam_data: None,
                tinvest_data: None,
                finbert: None,
                llm_configured: false,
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

            // Only `ai` reads them, and then per its instrument flags.
            acc.strategy.strategy = StrategyType::Ai;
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
            let snapshots = tick(&account("momentum")).await;
            let snapshot = snapshots.last().expect("the tick published its analysis");
            assert_eq!(snapshot.ticker, "SBER");
            assert!(snapshot.news.is_none(), "{snapshot:?}");
        }

        #[tokio::test]
        async fn ai_tick_runs_the_news_pass() {
            let snapshots = tick(&account("ai")).await;
            let snapshot = snapshots.last().expect("the tick published its analysis");
            // No feed is configured, so the pass finds zero headlines — but it ran.
            assert!(snapshot.news.is_some(), "{snapshot:?}");
        }
    }
}

#![allow(async_fn_in_trait)]

use anyhow::{Result, anyhow};
use log::Level;
use std::env;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use trader_bot::{api, config, logging};

use trader_bot::agent::{OllamaQuery, ResearchAgent, TradingAgent};
use trader_bot::analysis::{
    FinBertSentimentService, FundamentalDataService, NewsAnalyzer, NewsLlmService,
    NewsSentimentAnalyzer, RegimeDetector, TechnicalAnalyzer,
};
use trader_bot::config::{StrategyType, TradingConfig};
use trader_bot::mcp::ollama::OllamaProvider;
use trader_bot::ml_inference::nlp::FinBertInference;

mod runtime;

use runtime::account_runner::{
    AccountRuntime, AiServices, rule_strategy_kind, run_ai_account, run_grid_account,
};
use runtime::broker_setup::{AccountBroker, init_broker};
use runtime::strategy_setup::create_strategy;
use trader_bot::execution::PositionTracker;

/// Research report storage per plan 08 stage 0: `[perplexica].research_dir`
/// wins, otherwise the directory of the first account's `memory_path`.
fn build_research_store(
    config: &TradingConfig,
) -> Option<trader_bot::agent::research_report::ResearchStore> {
    use std::time::Duration;
    use trader_bot::agent::research_report::ResearchStore;

    let cfg = config.perplexica.as_ref()?;
    let dir: String = match &cfg.research_dir {
        Some(dir) => dir.clone(),
        None => {
            let memory_path = config.accounts.iter().find_map(|a| {
                a.strategy
                    .parameters
                    .ai_config
                    .as_ref()
                    .and_then(|c| c.memory_path.clone())
            })?;
            let parent = std::path::Path::new(&memory_path)
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_default();
            parent.to_string_lossy().into_owned()
        }
    };
    if dir.is_empty() {
        return None;
    }
    Some(ResearchStore::new(
        dir,
        Duration::from_secs(cfg.ttl_minutes * 60),
        Duration::from_secs(cfg.report_max_age_minutes * 60),
    ))
}

/// Human-readable description of where reports go, for the startup log.
fn store_dir_description(config: &TradingConfig) -> String {
    config
        .perplexica
        .as_ref()
        .and_then(|p| p.research_dir.clone())
        .unwrap_or_else(|| {
            config
                .accounts
                .iter()
                .find_map(|a| {
                    a.strategy
                        .parameters
                        .ai_config
                        .as_ref()
                        .and_then(|c| c.memory_path.clone())
                })
                .map(|m| {
                    std::path::Path::new(&m)
                        .parent()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| m.clone())
                })
                .unwrap_or_else(|| "<memory_path dir>".to_string())
        })
}

#[tokio::main]
async fn main() -> Result<()> {
    // ── 0. Logger ─────────────────────────────────────────────────────
    let log_webhook = env::var("LOG_WEBHOOK").ok();
    let log_file = env::var("LOG_FILE").ok();
    let log_level = env::var("LOG_LEVEL")
        .or_else(|_| env::var("RUST_LOG"))
        .unwrap_or_else(|_| "info".to_string());
    let threshold = match log_level.as_str() {
        "error" => Level::Error,
        "warn" => Level::Warn,
        "debug" => Level::Debug,
        "trace" => Level::Trace,
        _ => Level::Info,
    };
    {
        let mut builder = logging::LoggerBuilder::new().console();
        if let Some(path) = &log_file {
            builder = builder.file(path)?;
        }
        if let Some(url) = &log_webhook {
            builder = builder.network(url, threshold);
        }
        builder.init(threshold.to_level_filter())?;
    }

    log::info!("╔══════════════════════════════════════════╗");
    log::info!(
        "║     Market Bot v{}                  ║",
        env!("CARGO_PKG_VERSION")
    );
    log::info!("╚══════════════════════════════════════════╝");

    // ── 1. Config ─────────────────────────────────────────────────────
    let config =
        TradingConfig::load_default().map_err(|e| anyhow!("Failed to load config: {}", e))?;
    log::info!(
        "Loaded config, mode: {:?}, accounts: {}",
        config.mode,
        config.accounts.len()
    );

    // Offline replay: no brokers, no LLM, no dashboard — print metrics and exit.
    if let Some(csv) = config::flag_value(env::args(), "--replay") {
        return runtime::strategy_setup::replay(&config, &csv).await;
    }

    // ── 2. LLM ────────────────────────────────────────────────────────
    let llm_config = config.llm_config.as_ref();
    let ollama = if let Some(c) = llm_config {
        OllamaProvider::new(c.model.clone(), c.host.clone(), c.port)
    } else {
        OllamaProvider::default()
    };
    let model_name = llm_config
        .map(|c| c.model.clone())
        .unwrap_or_else(|| "fin-expert".to_string());
    log::info!("LLM: {}", model_name);

    // ── 3. Analysis services ──────────────────────────────────────────
    let news_analyzer = NewsAnalyzer::new(vec![
        "interfax".to_string(),
        "vedomosti_finance".to_string(),
        "tass".to_string(),
        "prime".to_string(),
        "rbc".to_string(),
    ]);
    let technical_analyzer = TechnicalAnalyzer::new();
    let fundamental_data = FundamentalDataService::new();

    let first_ai_config = config
        .accounts
        .first()
        .and_then(|a| a.strategy.parameters.ai_config.as_ref());
    let use_finbert = first_ai_config.map(|c| c.use_finbert).unwrap_or(false);
    let use_perplexica = first_ai_config.map(|c| c.use_perplexica).unwrap_or(false);
    // The ONNX session is kept alongside the trait object: the supervisor
    // ensemble's FinBertPredictor needs it directly, not behind the
    // NewsSentimentAnalyzer trait.
    let (news_analyzer_service, finbert_inference): (
        Arc<dyn NewsSentimentAnalyzer>,
        Option<Arc<FinBertInference>>,
    ) = if use_finbert {
        log::info!("News sentiment: FinBERT");
        match FinBertSentimentService::new("models/finbert") {
            Ok(fb) => {
                let inference = fb.inference();
                (Arc::new(fb), Some(inference))
            }
            Err(e) => {
                log::warn!("Failed to init FinBERT ({}), falling back to Ollama", e);
                (Arc::new(NewsLlmService::new(ollama.clone())), None)
            }
        }
    } else {
        log::info!("News sentiment: Ollama LLM");
        (Arc::new(NewsLlmService::new(ollama.clone())), None)
    };

    let research_agent: Option<Arc<ResearchAgent>> = match (&config.perplexica, use_perplexica) {
        (Some(cfg), true) => {
            log::info!(
                "Market research: Perplexica at {} ({})",
                cfg.url,
                if cfg.use_mcp { "MCP" } else { "REST" }
            );
            let agent = if cfg.use_mcp {
                ResearchAgent::with_mcp(cfg).await
            } else {
                ResearchAgent::new(cfg)
            };
            // Plan 08 stage 0: persist reports as JSON per ticker. Default
            // directory — the memory_path directory of the first account
            // that configures one.
            let store = build_research_store(&config);
            let agent = match store {
                Some(store) => {
                    log::info!(
                        "Market research: reports stored in {}",
                        store_dir_description(&config)
                    );
                    agent.with_store(store)
                }
                None => agent,
            };
            Some(Arc::new(agent))
        }
        (None, true) => {
            log::warn!("use_perplexica is set but no [perplexica] config section - skipping");
            None
        }
        _ => None,
    };

    // ── 4. Init per-account brokers ───────────────────────────────────
    let mut account_brokers: Vec<(&config::AccountConfig, AccountBroker)> = Vec::new();
    for account in &config.accounts {
        let aid = account.account_id.as_deref().unwrap_or("");
        match init_broker(
            account,
            &config.credential,
            &config.mode,
            config.sandbox.as_ref(),
        )
        .await
        {
            Ok(ab) => {
                log::info!(
                    "Broker for {}: {} (sdk: {})",
                    aid,
                    account.broker,
                    ab.sdk.is_some()
                );
                account_brokers.push((account, ab));
            }
            Err(e) => log::error!("Failed to init broker for {}: {}", aid, e),
        }
    }

    // `--export-candles <out.csv>`: dump candles of the first enabled instrument
    // (account's interval_size, days_back_to_consider) for `--replay`, then exit.
    if let Some(out) = config::flag_value(env::args(), "--export-candles") {
        let (account, ab, instrument) = account_brokers
            .iter()
            .find_map(|(a, ab)| a.instruments.iter().find(|i| i.enabled).map(|i| (a, ab, i)))
            .ok_or_else(|| {
                anyhow!(
                    "--export-candles: no initialized broker with an enabled instrument (see broker errors above)"
                )
            })?;
        let p = &account.strategy.parameters;
        let interval = trader_bot::core::CandleInterval::parse(&p.interval_size)
            .unwrap_or(trader_bot::core::CandleInterval::Min5);
        let bars = ab
            .broker
            .candles(&instrument.ticker, interval, p.days_back_to_consider.max(1))
            .await?;
        trader_bot::backtest::write_csv(std::path::Path::new(&out), &bars)?;
        println!(
            "{} {} candles of {} ({}) -> {}",
            bars.len(),
            interval.as_str(),
            instrument.ticker,
            account.broker,
            out
        );
        return Ok(());
    }

    // ── 5. Strategies ─────────────────────────────────────────────────
    // One agent per account, shared by the registry strategy and the account loop:
    // two agents with the same memory_path meant two writers of one JSON.
    // `agents[i]` belongs to `account_brokers[i]`.
    let mut strategy_registry = trader_bot::strategy::StrategyRegistry::new();
    let mut agents: Vec<Option<Arc<TradingAgent>>> = Vec::with_capacity(account_brokers.len());
    for (account, _) in &account_brokers {
        let memory_path = account
            .strategy
            .parameters
            .ai_config
            .as_ref()
            .and_then(|a| a.memory_path.clone())
            .map(std::path::PathBuf::from);
        let aid = account.account_id.as_deref().unwrap_or("");
        let agent = match TradingAgent::new(
            Box::new(OllamaQuery::new(ollama.clone())),
            model_name.clone(),
            memory_path,
        ) {
            Ok(a) => Arc::new(a),
            Err(e) => {
                log::error!("Failed to init TradingAgent for {}: {} - skipping", aid, e);
                agents.push(None);
                continue;
            }
        };
        let strategy = create_strategy(account, agent.clone());
        log::info!("Strategy for {}: {}", aid, strategy.name());
        strategy_registry.register(strategy);
        agents.push(Some(agent));
    }
    log::info!("Strategies: {:?}", strategy_registry.list_names());

    // ── 7. Dashboard ──────────────────────────────────────────────────
    // Shared global pause flag: the dashboard toggles it and the account loop
    // below skips ticks while it is set.
    let trading_paused = Arc::new(AtomicBool::new(false));
    // Latest per-ticker analysis snapshots; published every tick even when the
    // dashboard is off (an unread feed costs one short lock per instrument).
    let analysis_feed = api::feed::AnalysisFeed::new();
    if let Some(dash) = &config.dashboard
        && dash.enabled
    {
        let brokers: Vec<Arc<dyn trader_bot::core::Broker>> = account_brokers
            .iter()
            .map(|(_, ab)| ab.broker.clone())
            .collect();
        // Decision histories for `/api/decisions`: the same Arc memories the
        // agents keep writing through after they move into the account loop.
        let decisions: Vec<Arc<std::sync::RwLock<trader_bot::agent::DecisionMemory>>> =
            agents.iter().flatten().map(|a| a.memory.clone()).collect();
        let state = Arc::new(api::AppState {
            brokers,
            strategies: strategy_registry,
            trading_paused: trading_paused.clone(),
            started_at: std::time::Instant::now(),
            decisions,
            analysis: analysis_feed.clone(),
            mode: format!("{:?}", config.mode).to_lowercase(),
        });
        let port = dash.port;
        let host = dash.host.clone();
        tokio::spawn(async move {
            if let Err(e) = api::start_dashboard(state, &host, port).await {
                log::error!("Dashboard error: {}", e);
            }
        });
        log::info!("Dashboard on port {}", port);
    }

    // ── 8. Per-account execution ──────────────────────────────────────
    let services = AiServices {
        technical_analyzer: &technical_analyzer,
        news_analyzer: &news_analyzer,
        news_sentiment: news_analyzer_service.as_ref(),
        fundamental_data: &fundamental_data,
        ollama: &ollama,
        model_name: &model_name,
        research: research_agent.as_deref(),
        finbert: finbert_inference.clone(),
        llm_configured: config.llm_config.is_some(),
    };
    // One Ctrl+C watcher for the whole process, fanned out to the account loop
    // and every GridBot via a watch channel.
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            log::info!("Ctrl+C received, shutting down...");
        }
        let _ = shutdown_tx.send(true);
    });

    // Grid accounts spawn self-cycling GridBot tasks — start them exactly once
    // before entering the loop; calling run_grid_account repeatedly would
    // duplicate bots on the same instrument.
    let mut grid_tasks = Vec::new();
    let mut ai_accounts: Vec<(&config::AccountConfig, &AccountBroker, AccountRuntime)> = Vec::new();
    for (idx, (account, account_broker)) in account_brokers.iter().enumerate() {
        if matches!(account.strategy.strategy, StrategyType::Grid) {
            match run_grid_account(
                account,
                account_broker,
                trading_paused.clone(),
                shutdown_rx.clone(),
            )
            .await
            {
                Ok(handles) => grid_tasks.extend(handles),
                Err(e) => {
                    let aid = account.account_id.as_deref().unwrap_or("");
                    log::error!("Grid account {} failed to start: {}", aid, e);
                }
            }
            continue;
        }
        // Reuse the agent built in step 6 — a second one with the same
        // memory_path would be a second writer of one JSON.
        let Some(agent) = agents.get_mut(idx).and_then(Option::take) else {
            log::error!(
                "No TradingAgent for non-grid account {} - skipping",
                account.account_id.as_deref().unwrap_or("")
            );
            continue;
        };
        // Rule-based strategies run in the loop instead of the LLM path;
        // the AI account keeps `None` and uses the agent/supervisor.
        let strategy = rule_strategy_kind(account).map(|_| create_strategy(account, agent.clone()));
        ai_accounts.push((
            account,
            account_broker,
            AccountRuntime {
                tracker: PositionTracker::new(Some(agent.memory.clone())),
                agent,
                strategy,
                supervisor: None,
                day_start: None,
            },
        ));
    }

    log::info!(
        "Non-grid accounts: {}, each on its own check_interval",
        ai_accounts.len()
    );

    // Trading loop: per-account scheduling — an account runs only when its own
    // check_interval has elapsed (the old global-min interval re-ran slow
    // accounts every fast tick). Regime detectors are per-instrument.
    // ponytail: sequential pass, no per-account parallelism — add if throughput matters.
    let mut regimes: std::collections::HashMap<String, RegimeDetector> =
        std::collections::HashMap::new();
    if !ai_accounts.is_empty() {
        let mut next_run: std::collections::HashMap<String, tokio::time::Instant> =
            std::collections::HashMap::new();
        loop {
            for (account, account_broker, rt) in &mut ai_accounts {
                let aid = account.account_id.clone().unwrap_or_default();
                let interval = std::time::Duration::from_secs(
                    account.strategy.parameters.check_interval.max(1) as u64,
                );
                let due = next_run
                    .entry(aid.clone())
                    .or_insert(tokio::time::Instant::now());
                if *due > tokio::time::Instant::now() {
                    continue;
                }
                *due = tokio::time::Instant::now() + interval;
                // Global pause from the dashboard: skip the tick but keep the
                // schedule so accounts don't burst immediately on resume.
                if trading_paused.load(std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                if let Err(e) = run_ai_account(
                    account,
                    account_broker,
                    rt,
                    &services,
                    &mut regimes,
                    Some(&analysis_feed),
                )
                .await
                {
                    log::error!("[{}] Account tick failed: {}", aid, e);
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(1)) => {}
                _ = shutdown_rx.wait_for(|s| *s) => break,
            }
        }
    } else {
        log::info!("No non-grid accounts; grid bots run in background, waiting for Ctrl+C");
        let _ = shutdown_rx.wait_for(|s| *s).await;
    }

    // Grid bots cancel their resting orders on shutdown; wait so the process
    // doesn't exit with live orders. Decision memory is saved on every add.
    for task in grid_tasks {
        let _ = task.await;
    }
    log::info!("Shutdown.");
    Ok(())
}

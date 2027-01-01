use anyhow::{Result, anyhow};
use log::Level;
use std::env;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use mb_api as api;
use mb_config as config;
use trader_bot::logging;

use llm_pipeline::OllamaProvider;
use mb_analysis::{
    FinBertSentimentService, FundamentalDataService, NewsAnalyzer, NewsLlmService,
    NewsSentimentAnalyzer, RegimeDetector, TechnicalAnalyzer,
};
use mb_config::{StrategyType, TradingConfig};
use mb_decision::agent::{ResearchAgent, TradingAgent};
use mb_ml::nlp::FinBertInference;

use mb_runtime as runtime;

use mb_execution::PositionTracker;
use runtime::account_runner::{
    AccountRuntime, AiServices, decision_path, rule_strategy_kind, run_ai_account, run_grid_account,
};
use runtime::broker_setup::{AccountBroker, init_broker};
use runtime::strategy_setup::create_strategy;
use runtime::timed_broker::TimedBroker;

/// Builds one named transport from its `[llm]` config (plan 09, stage E):
/// the Bearer key comes from the named env var, never from the file.
fn llm_build_provider(
    name: &str,
    provider_cfg: &config::LlmProviderConfig,
) -> Result<Arc<dyn llm_pipeline::ChatProvider>> {
    match provider_cfg {
        config::LlmProviderConfig::Ollama { model, host, port } => {
            Ok(Arc::new(OllamaProvider::with_timeout(
                model.clone(),
                host.clone(),
                *port,
                provider_cfg.timeout(),
            )))
        }
        config::LlmProviderConfig::OpenAiCompatible {
            base_url,
            model,
            api_key_env,
            timeout_ms: _,
            allow_cloud: _,
            response_format,
            json_schema,
        } => {
            let mut built =
                llm_pipeline::OpenAiCompatibleProvider::new(name, base_url.clone(), model.clone())
                    .with_response_format_capabilities(*response_format, *json_schema);
            if let Some(env_name) = api_key_env {
                let key = env::var(env_name).unwrap_or_default();
                if key.trim().is_empty() {
                    return Err(anyhow!(
                        "[llm].providers.{name}: {env_name} is empty — set the Bearer key in the environment"
                    ));
                }
                built = built.with_api_key(key);
            }
            Ok(Arc::new(built))
        }
    }
}

/// Runs a long-lived server task under supervision (plan 09, stage D): a
/// failure is an ERROR and the server restarts after a backoff that doubles
/// to 30 s; a run that outlived its backoff earns a fresh 1 s attempt. A
/// clean end is permanent — these servers only end when the process stops.
async fn supervise<S, Fut>(name: &'static str, mut start: S)
where
    S: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    use std::time::{Duration, Instant};
    let mut backoff = Duration::from_secs(1);
    loop {
        let began = Instant::now();
        match start().await {
            Ok(()) => {
                log::info!("{name}: shut down cleanly");
                return;
            }
            Err(e) => {
                if began.elapsed() > backoff {
                    backoff = Duration::from_secs(1);
                }
                log::error!(
                    "{name} failed after {:?}: {e:#} - restarting in {backoff:?}",
                    began
                );
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(30));
            }
        }
    }
}

/// Research report storage per plan 08 stage 0: `[perplexica].research_dir`
/// wins, otherwise the directory of the first account's `memory_path`.
fn build_research_store(
    config: &TradingConfig,
) -> Option<mb_research::research_report::ResearchStore> {
    use mb_research::research_report::ResearchStore;
    use std::time::Duration;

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

/// `--export-decisions <out.jsonl>`: dump every account's decision memory
/// (plan 08 dataset export) and exit. Read-only: no brokers, no LLM.
fn export_decisions(config: &TradingConfig, out: &str) -> Result<()> {
    use mb_decision::agent::memory::DecisionMemory;
    use mb_decision::dataset::{DatasetRecord, export_jsonl};

    let mut rows = Vec::new();
    // Two accounts may point at one memory file; exporting it twice would
    // duplicate every record.
    let mut seen = std::collections::HashSet::new();
    for account in &config.accounts {
        let Some(memory_path) = account
            .strategy
            .parameters
            .ai_config
            .as_ref()
            .and_then(|c| c.memory_path.clone())
        else {
            continue;
        };
        if !seen.insert(memory_path.clone()) {
            continue;
        }
        let label = account
            .account_id
            .clone()
            .unwrap_or_else(|| account.broker.clone());
        let memory = match DecisionMemory::with_persistence(10_000, &memory_path) {
            Ok(memory) => memory,
            Err(e) => {
                log::warn!("export: cannot read {memory_path}: {e}");
                continue;
            }
        };
        let before = rows.len();
        rows.extend(
            memory
                .records()
                .iter()
                .map(|record| DatasetRecord::from_decision(&label, record)),
        );
        log::info!(
            "export: {} decisions from {label} ({memory_path})",
            rows.len() - before
        );
    }

    if rows.is_empty() {
        log::warn!("export: no decision memory found for any account");
    }
    let written = export_jsonl(std::path::Path::new(out), &rows)?;
    log::info!("export: {written} decisions written to {out}");
    Ok(())
}

/// `--regression <dataset.jsonl>`: replay the current agent over exported
/// decisions and report agreement/outcome. Uses the decision LLM, no brokers.
async fn run_regression(
    dataset: &str,
    json_out: Option<&str>,
    model_name: &str,
    provider: Arc<dyn llm_pipeline::ChatProvider>,
    call_timeout: std::time::Duration,
) -> Result<()> {
    use mb_decision::dataset::{ReplayConfig, read_jsonl, replay};

    let records = read_jsonl(std::path::Path::new(dataset))?;
    log::info!("regression: {} records from {dataset}", records.len());
    // The meter sits between the agent and the provider: latencies, tokens
    // and errors come from it (plan 09, stage E provider evaluation).
    let meter = Arc::new(llm_pipeline::MeteredChatProvider::new(provider));
    let agent = TradingAgent::new(
        meter.clone() as Arc<dyn llm_pipeline::ChatProvider>,
        model_name.to_string(),
        None,
    )?
    .with_call_timeout(call_timeout);
    let report = replay(&agent, &records, &ReplayConfig::default()).await;
    print!("{}", report.to_text());

    // The provider evaluation on the same dataset: JSON brake ≈ the records
    // that did not replay, latency percentiles and tokens from the meter, and
    // the per-decision cost when a token price is provided via env.
    let snap = meter.snapshot();
    let json_brake = report.total.saturating_sub(report.replayed);
    println!(
        "provider {}: calls {}, errors {}, json brake {} ({}%)",
        snap.provider,
        snap.calls,
        snap.errors,
        json_brake,
        json_brake
            .checked_mul(100)
            .and_then(|v| v.checked_div(report.total))
            .unwrap_or(0)
    );
    println!("latency p50 {} ms, p95 {} ms", snap.p50_ms, snap.p95_ms);
    let tokens = snap.prompt_tokens + snap.completion_tokens;
    println!(
        "tokens: {} prompt + {} completion = {}",
        snap.prompt_tokens, snap.completion_tokens, tokens
    );
    if let Ok(price) = env::var("LLM_COST_PER_1M_TOKENS")
        && let Ok(price) = price.parse::<f64>()
    {
        let per_decision = (tokens as f64) / 1_000_000.0 * price / report.replayed.max(1) as f64;
        println!("cost per decision: ${per_decision:.6} (at ${price:.2} / 1M tokens)");
    }

    if let Some(path) = json_out {
        std::fs::write(path, report.to_json()?)?;
        log::info!("regression: JSON report written to {path}");
    }
    Ok(())
}

/// `--help` text: every flag the binary understands, in one place.
const USAGE: &str = "\
trader-bot — торговый бот Market-Bot

Использование: trader-bot [ОПЦИИ]

Опции:
  --config <path>              конфиг (по умолчанию trader-bot/config/account.json,
                               также читается CONFIG_PATH)
  --replay <candles.csv>       офлайн-бэктест по CSV со свечами, без брокеров
  --export-candles <out.csv>   выгрузить свечи первого инструмента и выйти
  --export-decisions <out.jsonl>  память решений аккаунтов в датасет (JSONL)
  --regression <dataset.jsonl> регрессионный прогон текущего агента по датасету
  --llm <provider>             провайдер для --regression: имя из [llm].providers
                               (отчёт: совпадение действий, брак JSON, p50/p95
                               латентности, токены, стоимость на решение)
  --regression-json <path>     сохранить отчёт регрессии в JSON
  --export-labels <out.jsonl>  выгрузить метки новостей и исходов из БД
  -h, --help                   эта справка
  -V, --version                версия

Переменные окружения:
  CONFIG_PATH, RUST_LOG, LOG_FILE, LOG_WEBHOOK, DASHBOARD_TOKEN
";

#[tokio::main]
async fn main() -> Result<()> {
    // Arguments that must work without config, logging or brokers.
    if env::args().any(|a| a == "--help" || a == "-h") {
        print!("{USAGE}");
        return Ok(());
    }
    if env::args().any(|a| a == "--version" || a == "-V") {
        println!("trader-bot {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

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

    // Structured stream (plan 09, stage D): the LogRouter forwards every
    // log record into `tracing`, and the subscriber writes JSONL. The
    // `decision` events carry account_id / ticker / decision_id. Path via
    // `TRACING_FILE`, verbosity via `TRACING_FILTER` (both optional).
    let tracing_path =
        env::var("TRACING_FILE").unwrap_or_else(|_| "data/tracing.jsonl".to_string());
    if let Some(dir) = std::path::Path::new(&tracing_path).parent()
        && !dir.as_os_str().is_empty()
    {
        if let Err(e) = std::fs::create_dir_all(dir) {
            log::warn!("Tracing directory {} unavailable ({e})", dir.display());
        }
    }
    let filter = tracing_subscriber::EnvFilter::try_from_env("TRACING_FILTER")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let writer: std::sync::Mutex<std::fs::File> = match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&tracing_path)
    {
        Ok(file) => std::sync::Mutex::new(file),
        Err(e) => {
            log::warn!("Tracing file {tracing_path} unavailable ({e}); events go to stderr");
            return Err(anyhow!("tracing file: {e}"));
        }
    };
    // No `.init()` here: it would also install `LogTracer`, but the global
    // `log` slot already belongs to the `LogRouter` (which bridges records
    // into `tracing` itself, see logging/mod.rs). A bare subscriber avoids
    // the double `log::set_logger` panic.
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_current_span(false)
        .with_span_list(false)
        .finish();
    tracing::subscriber::set_global_default(subscriber)
        .map_err(|e| anyhow!("tracing subscriber: {e}"))?;
    log::info!("Tracing: JSONL stream at {tracing_path} (TRACING_FILTER to tune)");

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

    // Plan 08 dataset export: decision memory -> JSONL, then exit.
    if let Some(out) = config::flag_value(env::args(), "--export-decisions") {
        return export_decisions(&config, &out);
    }

    // ── 2. LLM ────────────────────────────────────────────────────────
    // The stage-E gateway (plan 09): `[llm]` names providers and wires them
    // into roles; the legacy `llm_config {model, host, port}` keeps working as
    // one Ollama provider for every role. `LLM_DISABLED=1` or
    // `[llm].enabled = false` builds no transport at all: AI accounts fall
    // back to rule-based and research stays off.
    let llm_config = config.llm_config.as_ref();
    let llm_call_timeout =
        std::time::Duration::from_secs(llm_config.map(|c| c.timeout_secs).unwrap_or(120).max(1));
    let model_name = llm_config
        .map(|c| c.model.clone())
        .unwrap_or_else(|| "fin-expert".to_string());

    let llm_off_reason = if env::var("LLM_DISABLED").as_deref() == Ok("1") {
        Some("LLM_DISABLED=1".to_string())
    } else if let Some(llm) = &config.llm {
        (!llm.enabled).then(|| "[llm].enabled = false".to_string())
    } else {
        None
    };

    // Providers by name: from `[llm].providers`, or the single legacy Ollama.
    let mut providers: std::collections::BTreeMap<String, Arc<dyn llm_pipeline::ChatProvider>> =
        std::collections::BTreeMap::new();
    if llm_off_reason.is_none() {
        match &config.llm {
            Some(llm) => {
                for (name, provider_cfg) in &llm.providers {
                    let built: anyhow::Result<Arc<dyn llm_pipeline::ChatProvider>> =
                        match provider_cfg {
                            config::LlmProviderConfig::Ollama { model, host, port } => {
                                Ok(Arc::new(OllamaProvider::with_timeout(
                                    model.clone(),
                                    host.clone(),
                                    *port,
                                    provider_cfg.timeout(),
                                )))
                            }
                            config::LlmProviderConfig::OpenAiCompatible {
                                base_url,
                                model,
                                api_key_env,
                                timeout_ms: _,
                                allow_cloud: _,
                                response_format,
                                json_schema,
                            } => {
                                let mut built = llm_pipeline::OpenAiCompatibleProvider::new(
                                    name.clone(),
                                    base_url.clone(),
                                    model.clone(),
                                )
                                .with_response_format_capabilities(*response_format, *json_schema);
                                if let Some(env_name) = api_key_env {
                                    let key = env::var(env_name).unwrap_or_default();
                                    if key.trim().is_empty() {
                                        return Err(anyhow!(
                                            "[llm].providers.{name}: {} is empty — set the Bearer key in the environment",
                                            env_name
                                        ));
                                    }
                                    built = built.with_api_key(key);
                                }
                                Ok(Arc::new(built))
                            }
                        };
                    providers.insert(name.clone(), built?);
                }
            }
            None => {
                providers.insert(
                    "ollama".to_string(),
                    Arc::new(match llm_config {
                        Some(c) => OllamaProvider::with_timeout(
                            c.model.clone(),
                            c.host.clone(),
                            c.port,
                            std::time::Duration::from_secs(c.timeout_secs),
                        ),
                        None => OllamaProvider::default(),
                    }),
                );
            }
        }
    }

    // Resolve one role: its chain through a ChainedProvider, or the single
    // provider when the chain has one member.
    let resolve_role = |role: config::LlmRole| -> Option<Arc<dyn llm_pipeline::ChatProvider>> {
        match &config.llm {
            Some(llm) => {
                let names = llm.resolve_role(role);
                let members: Vec<Arc<dyn llm_pipeline::ChatProvider>> = names
                    .iter()
                    .filter_map(|n| providers.get(n).cloned())
                    .collect();
                match members.len() {
                    0 => None,
                    1 => Some(members.into_iter().next().unwrap()),
                    _ => Some(Arc::new(llm_pipeline::ChainedProvider::new(
                        format!("{role:?}").to_lowercase(),
                        members,
                    ))),
                }
            }
            None => providers.values().next().cloned(),
        }
    };
    let decision_provider = resolve_role(config::LlmRole::Decision);
    let sentiment_provider = resolve_role(config::LlmRole::Sentiment);
    let research_provider = resolve_role(config::LlmRole::Research);

    // The kill switch speaks once, naming the affected accounts.
    if let Some(reason) = &llm_off_reason {
        let affected: Vec<String> = config
            .accounts
            .iter()
            .filter(|a| {
                a.strategy.strategy.uses_ai_inputs()
                    && a.strategy.parameters.ai_config.as_ref().is_some_and(|c| {
                        c.use_llm || c.decision_mode == config::DecisionMode::Supervisor
                    })
            })
            .map(|a| a.account_id.clone().unwrap_or_else(|| a.broker.clone()))
            .collect();
        log::warn!(
            "LLM gateway is off ({}): AI accounts go rule-based and research stays off{}",
            reason,
            if affected.is_empty() {
                String::new()
            } else {
                format!("; affected accounts: {}", affected.join(", "))
            }
        );
    }
    let llm_enabled = !providers.is_empty();

    // Plan 08 regression run: replay exported decisions through this agent.
    // `--llm <name>` evaluates one provider from [llm].providers instead of
    // the decision role (plan 09, stage E provider comparison).
    if let Some(dataset) = config::flag_value(env::args(), "--regression") {
        let json_out = config::flag_value(env::args(), "--regression-json");
        let selected = match config::flag_value(env::args(), "--llm") {
            Some(name) => match config.llm.as_ref().and_then(|l| l.providers.get(&name)) {
                Some(provider_cfg) => {
                    llm_build_provider(&name, provider_cfg)?
                }
                None => {
                    return Err(anyhow!(
                        "--llm {name}: no such provider in [llm].providers"
                    ));
                }
            },
            None => decision_provider.clone().ok_or_else(|| {
                anyhow!(
                    "--regression needs an LLM: the gateway is disabled (LLM_DISABLED or [llm].enabled = false)"
                )
            })?,
        };
        return run_regression(
            &dataset,
            json_out.as_deref(),
            &model_name,
            selected,
            llm_call_timeout,
        )
        .await;
    }

    // ── 3. Analysis services ──────────────────────────────────────────
    let news_analyzer = Arc::new(NewsAnalyzer::new(vec![
        "interfax".to_string(),
        "vedomosti_finance".to_string(),
        "tass".to_string(),
        "prime".to_string(),
        "rbc".to_string(),
    ]));
    let technical_analyzer = TechnicalAnalyzer::new();
    let fundamental_data = Arc::new(FundamentalDataService::new());

    // `use_finbert` and `use_perplexica` are per-account (plan 09, stage B):
    // a service is built when any account that reads AI inputs asked for it,
    // and each account uses it only when its own flag is on.
    let any_ai_flag = |pick: fn(&config::AiConfig) -> bool| {
        config.accounts.iter().any(|a| {
            a.strategy.strategy.uses_ai_inputs()
                && a.strategy.parameters.ai_config.as_ref().is_some_and(pick)
        })
    };
    let use_finbert = any_ai_flag(|c| c.use_finbert);
    let use_perplexica = any_ai_flag(|c| c.use_perplexica);
    // Fallback sentiment: the gateway's sentiment role, or the disabled
    // stand-in when the gateway is off (the news pipeline tolerates the
    // error and falls back to the base analysis; FinBERT is per-account).
    let llm_sentiment: Arc<dyn NewsSentimentAnalyzer> = match sentiment_provider.clone() {
        Some(provider) => Arc::new(
            NewsLlmService::new(provider, model_name.clone()).with_call_timeout(llm_call_timeout),
        ),
        None => Arc::new(mb_analysis::DisabledSentiment),
    };
    // The ONNX session is kept alongside the trait object: the supervisor
    // ensemble's FinBertPredictor needs it directly, not behind the
    // NewsSentimentAnalyzer trait.
    let (finbert_sentiment, finbert_inference): (
        Option<Arc<dyn NewsSentimentAnalyzer>>,
        Option<Arc<FinBertInference>>,
    ) = if use_finbert {
        log::info!("News sentiment: FinBERT (opt-in accounts)");
        match FinBertSentimentService::new("models/finbert") {
            Ok(fb) => {
                let inference = fb.inference();
                (Some(Arc::new(fb)), Some(inference))
            }
            Err(e) => {
                log::warn!("Failed to init FinBERT ({}), falling back to Ollama", e);
                (None, None)
            }
        }
    } else {
        log::info!("News sentiment: Ollama LLM");
        (None, None)
    };

    // One metrics registry shared by the legacy agent and the graph runner.
    let research_metrics = Arc::new(mb_research::ResearchMetrics::new());
    let research_agent: Option<Arc<ResearchAgent>> = if llm_off_reason.is_some() {
        // Plan 09 stage E: research stays off without an LLM transport.
        None
    } else {
        match (&config.perplexica, use_perplexica) {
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
                Some(Arc::new(agent.with_metrics(research_metrics.clone())))
            }
            (None, true) => {
                log::warn!("use_perplexica is set but no [perplexica] config section - skipping");
                None
            }
            _ => None,
        }
    };

    // ── 3a2. Finam MCP data tool (analysis-only) ──────────────────────
    // Candles/quotes for accounts without a Tinkoff SDK. Read-only: Finam
    // provides no account management over MCP (2026-12-11).
    let finam_data: Option<Arc<mb_broker::finam_mcp::FinamMcpData>> = {
        let finam_cred = config
            .credential
            .additional_keys
            .as_ref()
            .and_then(|keys| keys.iter().find(|k| k.broker == "finam"));
        let finam_account = config
            .accounts
            .iter()
            .find(|a| a.broker.starts_with("finam"))
            .and_then(|a| a.account_id.clone());
        match (finam_cred, finam_account) {
            (Some(cred), Some(account_id)) => {
                match mb_mcp::client::McpClient::connect(mb_mcp::client::McpTransport::StdioChild {
                    command: "uvx".into(),
                    args: vec!["finam-mcp-server@0.2.0".into()],
                    env: [
                        ("FINAM_API_KEY".to_string(), cred.api_key.clone()),
                        ("FINAM_ACCOUNT_ID".to_string(), account_id),
                    ]
                    .into(),
                })
                .await
                {
                    Ok(client) => {
                        log::info!("Finam MCP data tool: connected (analysis-only)");
                        Some(Arc::new(mb_broker::finam_mcp::FinamMcpData::new(Arc::new(
                            client,
                        ))))
                    }
                    Err(e) => {
                        log::warn!("Finam MCP data tool unavailable ({e})");
                        None
                    }
                }
            }
            _ => None,
        }
    };

    // ── 3a3. T-Invest MCP data tool (analysis-only) ───────────────────
    // Candles/quotes for accounts without a Tinkoff SDK (mock/finam
    // accounts). Read-only: trading goes through the gRPC SDK broker.
    let tinvest_data: Option<Arc<mb_broker::t_invest_mcp::TInvestMcpData>> = {
        let has_data_consumer = config
            .accounts
            .iter()
            .any(|a| matches!(a.broker.as_str(), "mock" | "finam"));
        let token = &config.credential.token;
        if has_data_consumer && !token.is_empty() && !token.contains("YOU") {
            let endpoint = if matches!(config.mode, config::WorkingMode::Sandbox) {
                mb_broker::t_invest_mcp::SANDBOX_URL
            } else {
                mb_broker::t_invest_mcp::PROD_URL
            };
            match mb_mcp::client::McpClient::connect(mb_mcp::client::McpTransport::Http {
                endpoint: endpoint.to_string(),
                auth_header: token.clone(),
            })
            .await
            {
                Ok(client) => {
                    log::info!("T-Invest MCP data tool: connected (analysis-only)");
                    Some(Arc::new(mb_broker::t_invest_mcp::TInvestMcpData::new(
                        Arc::new(client),
                    )))
                }
                Err(e) => {
                    log::warn!("T-Invest MCP data tool unavailable ({e})");
                    None
                }
            }
        } else {
            None
        }
    };

    // ── 3b. Research graph (plan 08, off by default) ──────────────────
    // Needs a research provider: with the gateway off it stays off (plan 09,
    // stage E).
    let graph_researcher: Option<Arc<mb_research::research_graph::ResearchGraphRunner>> =
        match config
            .research
            .as_ref()
            .filter(|r| r.enabled)
            .filter(|_| research_provider.is_some())
        {
            Some(cfg) => {
                let perplexica_cfg = config
                    .perplexica
                    .as_ref()
                    .ok_or_else(|| anyhow!("[research].enabled requires a [perplexica] section"))?;
                let research_llm = research_provider.clone().expect("filtered above");
                match mb_research::research_graph::ResearchGraphRunner::from_config(
                    cfg,
                    perplexica_cfg,
                    research_llm,
                    research_metrics.clone(),
                )
                .await
                {
                    Ok(runner) => {
                        log::info!(
                            "Research graph: enabled (refinements {}, token budget {}, per day {}, redis {})",
                            cfg.max_refinements,
                            cfg.token_budget,
                            cfg.tokens_per_day,
                            cfg.redis_url
                        );
                        Some(Arc::new(runner))
                    }
                    Err(e) => {
                        log::warn!("Research graph unavailable ({e}) — legacy research path");
                        None
                    }
                }
            }
            None => None,
        };

    // ── 3c. Signal snapshots (plan 09, stage B) ───────────────────────
    // The slow pass writes snapshots here, the fast tick reads them. Redis
    // when the research graph already runs on it, in-process otherwise.
    let signal_max_age = std::time::Duration::from_secs(config.signal_max_age_secs.max(1));
    let signal_store: Arc<dyn mb_research::SignalStore> =
        match config.research.as_ref().filter(|r| r.enabled) {
            Some(r) => {
                match mb_research::RedisSignalStore::connect(&r.redis_url, signal_max_age).await {
                    Ok(store) => {
                        log::info!("Signal snapshots: Redis at {}", r.redis_url);
                        Arc::new(store)
                    }
                    Err(e) => {
                        log::warn!(
                            "Signal snapshots: Redis unavailable ({e}) - using in-process store"
                        );
                        Arc::new(mb_research::MemorySignalStore::new())
                    }
                }
            }
            None => Arc::new(mb_research::MemorySignalStore::new()),
        };
    // ── 3d. Database (plan 09, stage C) ───────────────────────────────
    // `[db].enabled` + `DATABASE_URL` (or the configured env name). Migrations
    // run on connect; any failure falls back to the stage-A/B file behavior
    // with a warning, so the bot still runs without a database.
    let mut store: Option<Arc<dyn mb_store::Store>> = None;
    let mut state_backend: Option<Arc<dyn mb_execution::StateBackend>> = None;
    if let Some(db) = config.db.as_ref().filter(|d| d.enabled) {
        match env::var(&db.url_env) {
            Ok(url) if !url.trim().is_empty() => {
                match mb_store::PostgresStore::connect(&url).await {
                    Ok(pg) => {
                        log::info!("Database: connected, migrations applied");
                        store = Some(Arc::new(pg));
                        match mb_store::PostgresSyncClient::connect(&url) {
                            Ok(client) => {
                                state_backend = Some(Arc::new(
                                    runtime::state::PostgresStateBackend::new(client),
                                ));
                                log::info!(
                                    "Database: restart state in runtime_state(account_id, key)"
                                );
                            }
                            Err(e) => log::warn!(
                                "Database: sync state client unavailable ({e:#}) - state stays on disk"
                            ),
                        }
                    }
                    Err(e) => {
                        log::warn!("Database unavailable ({e:#}) - continuing without persistence")
                    }
                }
            }
            _ => log::warn!(
                "[db].enabled is set but {} is empty - continuing without persistence",
                db.url_env
            ),
        }
    }

    if let Some(out) = config::flag_value(env::args(), "--export-labels") {
        let Some(store) = store.as_ref() else {
            return Err(anyhow!(
                "--export-labels requires [db].enabled and a set DATABASE_URL"
            ));
        };
        use std::io::Write as _;
        let labels = store.export_labels(100_000).await?;
        let mut file = std::fs::File::create(&out)?;
        for row in &labels {
            writeln!(file, "{}", serde_json::to_string(row)?)?;
        }
        log::info!("export-labels: {} labels written to {out}", labels.len());
        return Ok(());
    }

    // Health-server telemetry (plan 09, stage D): created before the slow
    // services and the brokers so everything records from the very first call.
    let bot_metrics = Arc::new(mb_research::metrics::BotMetrics::new());
    let slow_services = runtime::slow_pass::SlowServices {
        news_analyzer: news_analyzer.clone(),
        news_sentiment: llm_sentiment.clone(),
        finbert_sentiment: finbert_sentiment.clone(),
        fundamental_data: fundamental_data.clone(),
        research: research_agent.clone(),
        graph_researcher: graph_researcher.clone(),
        signal_store: signal_store.clone(),
        store: store.clone(),
        metrics: Some(bot_metrics.clone()),
    };

    // ── 4. Init per-account brokers ───────────────────────────────────
    // Every broker call is bounded: a hung broker must not stall the tick
    // forever (plan 09, stage B). A timed-out call is an error and the callers
    // fail closed; reconciliation at the next tick re-notices the broker.
    let broker_timeout = std::time::Duration::from_secs(config.broker_timeout_secs.max(1));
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
                let ab = AccountBroker {
                    broker: Arc::new(
                        TimedBroker::new(ab.broker.clone(), broker_timeout)
                            .with_metrics(bot_metrics.clone()),
                    ),
                    sdk: ab.sdk,
                };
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
        let interval = mb_core::CandleInterval::parse(&p.interval_size)
            .unwrap_or(mb_core::CandleInterval::Min5);
        let bars = ab
            .broker
            .candles(&instrument.ticker, interval, p.days_back_to_consider.max(1))
            .await?;
        mb_backtest::write_csv(std::path::Path::new(&out), &bars)?;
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
    let mut strategy_registry = mb_strategy::StrategyRegistry::new();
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
        // With the gateway off the agent still exists (memory, rule-based
        // decisions) but its provider never answers: `llm_configured` is
        // false, so no LLM call is attempted.
        let decision_llm: Arc<dyn llm_pipeline::ChatProvider> = decision_provider
            .clone()
            .unwrap_or_else(|| Arc::new(llm_pipeline::ChainedProvider::new("off", Vec::new())));
        let agent = match TradingAgent::new(decision_llm, model_name.clone(), memory_path) {
            Ok(a) => Arc::new(a.with_call_timeout(llm_call_timeout)),
            Err(e) => {
                log::error!("Failed to init TradingAgent for {}: {} - skipping", aid, e);
                agents.push(None);
                continue;
            }
        };
        let strategy = create_strategy(account, agent.clone());
        log::info!("Strategy for {}: {}", aid, strategy.name());
        // Put the effective mode on record once: a price-only strategy gets no
        // AI inputs (so a `check_news` flag on it is no surprise), and for `ai`
        // the decision maker may come from a default rather than the file.
        if account.strategy.strategy.uses_ai_inputs() {
            log::info!(
                "[{}] Decisions: {}",
                aid,
                decision_path(account, config.llm_config.is_some())
            );
        } else {
            log::info!(
                "[{}] Strategy `{}` decides on price alone: news, fundamentals and research are not fetched for it",
                aid,
                account.strategy.strategy.as_str()
            );
        }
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
        let brokers: Vec<Arc<dyn mb_core::Broker>> = account_brokers
            .iter()
            .map(|(_, ab)| ab.broker.clone())
            .collect();
        // Decision histories for `/api/decisions`: the same Arc memories the
        // agents keep writing through after they move into the account loop.
        let decisions: Vec<Arc<std::sync::RwLock<mb_decision::agent::DecisionMemory>>> =
            agents.iter().flatten().map(|a| a.memory.clone()).collect();
        let state = Arc::new(api::AppState {
            brokers,
            strategies: strategy_registry,
            trading_paused: trading_paused.clone(),
            started_at: std::time::Instant::now(),
            decisions,
            analysis: analysis_feed.clone(),
            mode: format!("{:?}", config.mode).to_lowercase(),
            research_metrics: Some(research_metrics.clone()),
            signals: Some(signal_store.clone()),
            signal_max_age,
            store: store.clone(),
        });
        let port = dash.port;
        let host = dash.host.clone();
        tokio::spawn(supervise("Dashboard", move || {
            let state = state.clone();
            let host = host.clone();
            async move { api::start_dashboard(state, &host, port).await }
        }));
        log::info!("Dashboard on port {}", port);
    }

    // Liveness probes without the dashboard: config `[dashboard].health_port`.
    if let Some(dash) = &config.dashboard
        && let Some(port) = dash.health_port
    {
        let host = dash.host.clone();
        let metrics = bot_metrics.clone();
        tokio::spawn(supervise("Health server", move || {
            let host = host.clone();
            let metrics = metrics.clone();
            async move { api::start_health_server(&host, port, metrics).await }
        }));
    }

    // ── 8. Per-account execution ──────────────────────────────────────
    // Calibration history survives restarts: loaded once and hydrated into
    // each supervisor when it is built (plan 09, stage C).
    let calibration_rows: Vec<mb_store::CalibrationOutcomeRow> = match &store {
        Some(store) => match store.calibration_outcomes(100_000).await {
            Ok(rows) => {
                log::info!("Database: {} calibration outcome(s) loaded", rows.len());
                rows
            }
            Err(e) => {
                log::warn!("Database: calibration outcomes not loaded: {e:#}");
                Vec::new()
            }
        },
        None => Vec::new(),
    };
    // Trading-time source (plan 09, stage D): the daily-loss anchor and the
    // MOEX gate read it; tests freeze it on the boundary.
    let clock: Arc<dyn mb_core::Clock> = Arc::new(mb_core::SystemClock);
    // The services-facing decision provider: a never-answering empty chain
    // when the gateway is off (every call errors immediately; nothing calls
    // it because `llm_configured` is false).
    let decision_provider_for_services: Arc<dyn llm_pipeline::ChatProvider> = decision_provider
        .clone()
        .unwrap_or_else(|| Arc::new(llm_pipeline::ChainedProvider::new("off", Vec::new())));
    let services = AiServices {
        technical_analyzer: &technical_analyzer,
        news_analyzer: news_analyzer.as_ref(),
        news_sentiment: llm_sentiment.as_ref(),
        finbert_sentiment: finbert_sentiment.as_ref(),
        fundamental_data: fundamental_data.as_ref(),
        ollama: &decision_provider_for_services,
        model_name: &model_name,
        research: research_agent.as_ref(),
        finbert: finbert_inference.clone(),
        graph_researcher: graph_researcher.as_ref(),
        finam_data: finam_data.as_deref(),
        tinvest_data: tinvest_data.as_deref(),
        llm_configured: llm_enabled,
        signal_store: Some(signal_store.as_ref()),
        signal_max_age,
        store: store.as_ref(),
        calibration_outcomes: &calibration_rows,
        clock: &clock,
        metrics: Some(&bot_metrics),
    };
    // One shutdown watcher for the whole process, fanned out to the account
    // loop and every GridBot. Handles both Ctrl+C and SIGTERM (`docker stop`,
    // `systemctl stop`), so containers shut down gracefully instead of being
    // killed after their stop timeout.
    let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        #[cfg(unix)]
        {
            use tokio::signal::unix::{SignalKind, signal};
            match signal(SignalKind::terminate()) {
                Ok(mut sigterm) => {
                    tokio::select! {
                        _ = tokio::signal::ctrl_c() => {
                            log::info!("Ctrl+C received, shutting down...");
                        }
                        _ = sigterm.recv() => {
                            log::info!("SIGTERM received, shutting down...");
                        }
                    }
                }
                Err(e) => {
                    log::warn!("SIGTERM handler unavailable ({e}); falling back to Ctrl+C");
                    if tokio::signal::ctrl_c().await.is_ok() {
                        log::info!("Ctrl+C received, shutting down...");
                    }
                }
            }
        }
        #[cfg(not(unix))]
        if tokio::signal::ctrl_c().await.is_ok() {
            log::info!("Ctrl+C received, shutting down...");
        }
        let _ = shutdown_tx.send(true);
    });

    // Outcome labeler (plan 09, stage C): turns recorded news × ticker pairs
    // into forward-return labels once the horizon (1h, 1d, ...) has passed.
    if let Some(store) = store.clone() {
        let mut shutdown = shutdown_rx.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        match mb_store::label_outcomes(store.as_ref(), chrono::Utc::now()).await {
                            Ok(n) if n > 0 => log::info!("Database: {n} outcome label(s) written"),
                            Ok(_) => {}
                            Err(e) => log::warn!("Database: outcome labeler failed: {e:#}"),
                        }
                    }
                    changed = shutdown.changed() => {
                        if changed.is_err() || *shutdown.borrow() {
                            break;
                        }
                    }
                }
            }
        });
    }

    // Grid accounts spawn self-cycling GridBot tasks — start them exactly once
    // before entering the loop; calling run_grid_account repeatedly would
    // duplicate bots on the same instrument.
    let mut grid_tasks = Vec::new();
    let mut ai_accounts: Vec<(&config::AccountConfig, &AccountBroker, AccountRuntime)> = Vec::new();
    for (idx, (account, account_broker)) in account_brokers.iter().enumerate() {
        if matches!(account.strategy.strategy, StrategyType::Grid) {
            let state_id = runtime::state::account_state_id(&config, idx);
            match run_grid_account(
                account,
                account_broker,
                trading_paused.clone(),
                shutdown_rx.clone(),
                &runtime::state::account_state_dir(&config, idx),
                state_backend.clone(),
                &state_id,
                clock.clone(),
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
        // Restart state of this account: the open positions with their stop
        // ids, and the daily-loss anchor. A restart reads both back.
        let state_dir = runtime::state::account_state_dir(&config, idx);
        let state_id = runtime::state::account_state_id(&config, idx);
        let day_start_file = runtime::state::attach_backend(
            runtime::state::day_start_file(&state_dir),
            state_backend.as_ref(),
            &state_id,
            "day_start",
        );
        let day_start = day_start_file
            .load()
            .unwrap_or_else(|e| {
                log::warn!(
                    "[{}] daily-loss anchor not read, the day starts fresh: {e:#}",
                    account.account_id.as_deref().unwrap_or("")
                );
                None
            })
            .flatten();
        ai_accounts.push((
            account,
            account_broker,
            AccountRuntime {
                tracker: PositionTracker::with_state_file(
                    Some(agent.memory.clone()),
                    runtime::state::attach_backend(
                        runtime::state::positions_file(&state_dir),
                        state_backend.as_ref(),
                        &state_id,
                        "positions",
                    ),
                ),
                agent,
                strategy,
                supervisor: None,
                day_start,
                day_start_file: Some(day_start_file),
                reconciled: false,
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
        // Slow pass schedule per account, independent of the fast tick.
        let mut next_slow: std::collections::HashMap<String, tokio::time::Instant> =
            std::collections::HashMap::new();
        let mut slow_in_flight: std::collections::HashMap<String, Arc<AtomicBool>> =
            std::collections::HashMap::new();
        loop {
            for (account, account_broker, rt) in &mut ai_accounts {
                let aid = account.account_id.clone().unwrap_or_default();
                let now = tokio::time::Instant::now();
                // The slow pass runs on its own task and schedule: the fast tick
                // never waits for news, Perplexica or an LLM (plan 09, stage B).
                if account.strategy.strategy.uses_ai_inputs() {
                    let slow_interval =
                        std::time::Duration::from_secs(config.slow_pass_interval_secs.max(1));
                    let slow_due = next_slow
                        .entry(aid.clone())
                        .or_insert(tokio::time::Instant::now());
                    if *slow_due <= now {
                        let in_flight = slow_in_flight
                            .entry(aid.clone())
                            .or_insert_with(|| Arc::new(AtomicBool::new(false)));
                        if !trading_paused.load(std::sync::atomic::Ordering::SeqCst)
                            && !in_flight.swap(true, std::sync::atomic::Ordering::SeqCst)
                        {
                            *slow_due = now + slow_interval;
                            let svc = slow_services.clone();
                            let acc: config::AccountConfig = (**account).clone();
                            let flag = in_flight.clone();
                            let concurrency = config.slow_pass_concurrency;
                            tokio::spawn(async move {
                                let aid = acc.account_id.clone().unwrap_or_default();
                                if let Err(e) =
                                    runtime::slow_pass::run_slow_pass(&acc, &svc, concurrency).await
                                {
                                    log::error!("[{aid}] slow pass failed: {e:#}");
                                }
                                flag.store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        }
                    }
                }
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
                let tick_began = std::time::Instant::now();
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
                bot_metrics.record_tick(tick_began.elapsed());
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
    let research = research_metrics.snapshot();
    log::info!(
        "Research stats: {} runs, {} empty ({:.0}%), {} stale served, {} refresh failures",
        research.runs,
        research.empty,
        research.empty_share() * 100.0,
        research.stale_served,
        research.refresh_failures
    );
    log::info!("Shutdown.");
    Ok(())
}

#[cfg(test)]
mod supervision_tests {
    use super::supervise;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Give the supervised task room to run to its next await point: the
    /// paused clock fires the backoff sleeps at once, the polls happen on
    /// yields.
    async fn let_supervisor_work() {
        for _ in 0..100 {
            tokio::task::yield_now().await;
        }
    }

    /// A server that dies is restarted with a backoff; the budgeted advance
    /// covers two failures, the third start is a healthy hang (plan 09, D).
    #[tokio::test(start_paused = true)]
    async fn a_failed_server_restarts_with_backoff() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let task = supervise("test-server", move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                if n < 2 {
                    anyhow::bail!("boom {n}");
                }
                // A healthy server: runs until the process ends.
                std::future::pending::<()>().await;
                anyhow::Ok(())
            }
        });
        tokio::select! {
            _ = task => panic!("supervise must not return while the server hangs"),
            _ = async {
                for _ in 0..15 {
                    tokio::time::advance(std::time::Duration::from_secs(600)).await;
                    let_supervisor_work().await;
                }
            } => {}
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            3,
            "two failed starts were retried, the third hung"
        );
    }

    /// A server that outlived its backoff earns a fresh 1 s attempt, not an
    /// ever-growing delay (plan 09, stage D).
    #[tokio::test(start_paused = true)]
    async fn a_long_lived_server_restarts_at_full_speed() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = attempts.clone();
        let task = supervise("flaky-server", move || {
            let n = counter.fetch_add(1, Ordering::SeqCst);
            async move {
                match n {
                    0 => anyhow::bail!("first death"),
                    // Lived an hour — far beyond any backoff — then died.
                    1 => {
                        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                        anyhow::bail!("late death");
                    }
                    _ => {
                        std::future::pending::<()>().await;
                        anyhow::Ok(())
                    }
                }
            }
        });
        tokio::select! {
            _ = task => panic!("supervise must not return while the server hangs"),
            _ = async {
                for _ in 0..15 {
                    tokio::time::advance(std::time::Duration::from_secs(600)).await;
                    let_supervisor_work().await;
                }
            } => {}
        }
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            3,
            "the long-lived server was restarted too"
        );
    }
}

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;

/// Main trading bot configuration (extended)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TradingConfig {
    #[serde(rename = "type")]
    pub config_type: String,
    pub credential: Credential,
    pub accounts: Vec<AccountConfig>,
    pub mode: WorkingMode,
    pub llm_config: Option<LlmConfig>,
    pub dashboard: Option<DashboardConfig>,

    /// Sandbox settings (only used when mode = sandbox)
    pub sandbox: Option<SandboxConfig>,

    /// Perplexica research settings (used when ai_config.use_perplexica = true)
    #[serde(default)]
    pub perplexica: Option<PerplexicaConfig>,

    /// Multi-step research graph (plan 08); off by default.
    #[serde(default)]
    pub research: Option<ResearchGraphConfig>,
}

/// Perplexica search settings
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PerplexicaConfig {
    #[serde(default = "default_perplexica_url")]
    pub url: String,
    pub chat_model: crate::mcp::perplexica::ModelConfig,
    pub embedding_model: crate::mcp::perplexica::ModelConfig,
    /// How long a research result stays fresh, in minutes
    #[serde(default = "default_perplexica_ttl_minutes")]
    pub ttl_minutes: u64,
    /// Reach Perplexica through its MCP stdio server instead of REST.
    ///
    /// Off by default: REST works and the MCP path adds a child process. Turn
    /// it on when an external MCP agent has to reach Perplexica too.
    #[serde(default)]
    pub use_mcp: bool,
    /// Directory for `ResearchReport` JSON files (plan 08). Default: the
    /// `memory_path` directory of the first account that has one; `None`
    /// keeps reports in memory only.
    #[serde(default)]
    pub research_dir: Option<String>,
    /// Beyond this age a stored report counts as absent (minutes).
    #[serde(default = "default_report_max_age_minutes")]
    pub report_max_age_minutes: u64,
}

fn default_report_max_age_minutes() -> u64 {
    24 * 60
}

fn default_perplexica_url() -> String {
    "http://localhost:3000".to_string()
}

const fn default_perplexica_ttl_minutes() -> u64 {
    15
}

/// API credentials
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Credential {
    pub token: String,
    /// Additional keys for other brokers
    #[serde(default)]
    pub additional_keys: Option<Vec<BrokerCredential>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BrokerCredential {
    pub broker: String,
    pub api_key: String,
    pub secret_key: Option<String>,
    pub extra: Option<std::collections::HashMap<String, String>>,
}

/// Account configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AccountConfig {
    #[serde(default)]
    pub account_id: Option<String>,
    /// Broker for this account (default "tinkoff")
    #[serde(default = "default_broker")]
    pub broker: String,
    pub instruments: Vec<InstrumentConfig>,
    pub strategy: StrategyConfig,
    pub risk_management: Option<RiskManagementConfig>,
}

fn default_broker() -> String {
    "tinkoff".to_string()
}

/// Instrument configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct InstrumentConfig {
    pub figi: String,
    pub ticker: String,
    pub name: String,
    pub enabled: bool,
    pub max_position_pct: f64,
    pub analysis_config: AnalysisConfig,
}

/// Instrument analysis configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AnalysisConfig {
    pub check_news: bool,
    pub technical_analysis: bool,
    pub fundamental_analysis: bool,
    pub news_sources: Vec<String>,
    pub technical_indicators: Vec<String>,
    pub fundamental_metrics: Vec<String>,
}

/// Strategy configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StrategyConfig {
    pub strategy: StrategyType,
    pub parameters: StrategyParameters,
}

/// Strategy type
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum StrategyType {
    Interval,
    Grid,
    Momentum,
    /// `rename_all = "lowercase"` gives "meanreversion"; accept the snake_case
    /// name too. Unknown names fail to load instead of trading something else.
    #[serde(alias = "mean_reversion")]
    MeanReversion,
    Ai,
    /// Several rule-based strategies vote; `SignalAggregator` picks the winner.
    /// Needs `multi_strategies` (defaults to momentum + mean_reversion + interval).
    Multi,
}

/// AI strategy configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AiConfig {
    /// Use LLM for decisions (if false, rule-based is used)
    #[serde(default = "default_ai_use_llm")]
    pub use_llm: bool,
    /// Use FinBERT for news sentiment (if false, Ollama LLM is used)
    #[serde(default = "default_ai_use_finbert")]
    pub use_finbert: bool,
    /// Minimum confidence threshold to execute trades
    #[serde(default = "default_ai_min_confidence")]
    pub min_confidence: f64,
    /// Override market regime detection
    #[serde(default)]
    pub force_regime: Option<String>,
    /// Path to decision memory JSON file (dual persistence: RAM + flash)
    #[serde(default)]
    pub memory_path: Option<String>,
    /// Enrich the LLM prompt with Perplexica market research
    #[serde(default)]
    pub use_perplexica: bool,
    /// Who makes the final call: the single LLM agent or the supervisor ensemble
    #[serde(default)]
    pub decision_mode: DecisionMode,
}

/// Which decision pipeline the AI strategy runs
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DecisionMode {
    /// TradingAgent asks the LLM directly (rule-based fallback on error)
    #[default]
    Agent,
    /// SupervisorAgent: predictor ensemble votes, RiskAgent vetoes
    Supervisor,
}

fn default_ai_use_llm() -> bool {
    true
}

fn default_ai_use_finbert() -> bool {
    false
}

fn default_ai_min_confidence() -> f64 {
    0.6
}

impl Default for AiConfig {
    fn default() -> Self {
        AiConfig {
            use_llm: default_ai_use_llm(),
            use_finbert: default_ai_use_finbert(),
            min_confidence: default_ai_min_confidence(),
            force_regime: None,
            memory_path: None,
            use_perplexica: false,
            decision_mode: DecisionMode::Agent,
        }
    }
}

/// Strategy parameters
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct StrategyParameters {
    pub interval_size: String,
    pub days_back_to_consider: u32,
    pub quantity_limit: u32,
    pub check_interval: u32,
    #[serde(default)]
    pub grid_config: Option<GridConfig>,
    #[serde(default)]
    pub ai_config: Option<AiConfig>,
    /// Weights for `StrategyType::Multi`, keyed by strategy name
    /// (`momentum` / `mean_reversion` / `interval`). Unlisted strategies vote
    /// with weight 1.0; empty means all default strategies vote equally.
    #[serde(default)]
    pub multi_strategies: std::collections::HashMap<String, f64>,
    /// Indicator setup for the momentum strategy; absent = spec defaults.
    #[serde(default)]
    pub momentum_config: Option<crate::strategy::momentum::MomentumConfig>,
    /// Band/threshold setup for the mean-reversion strategy; absent = spec
    /// defaults.
    #[serde(default)]
    pub mean_reversion_config: Option<crate::strategy::mean_reversion::MeanReversionConfig>,
    /// Schedule for the interval strategy (interval_seconds, action, quantity,
    /// order_type, instrument).
    #[serde(default)]
    pub interval_config: Option<crate::strategy::interval::IntervalConfig>,
}

/// Multi-step research graph (plan 08 stage 1). Off by default: when enabled,
/// research runs as an in-process LangGraph StateGraph with SQLite checkpoints
/// and reports land in Redis.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ResearchGraphConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Redis connection for reports; auth inline (`redis://:password@host:6379/1`).
    #[serde(default = "default_research_redis_url")]
    pub redis_url: String,
    /// Extra search rounds after the initial pass.
    #[serde(default = "default_research_max_refinements")]
    pub max_refinements: u32,
    /// Approximate token ceiling for one graph run.
    #[serde(default = "default_research_token_budget")]
    pub token_budget: i64,
    /// Daily token ceiling per ticker (plan 08 question 3 — proposed default;
    /// over-budget tickers decide without research for the rest of the day).
    #[serde(default = "default_research_tokens_per_day")]
    pub tokens_per_day: i64,
    /// Graph recursion limit (plan+search+assess steps per cycle).
    #[serde(default = "default_research_max_steps")]
    pub max_steps: u64,
    /// SQLite file for graph checkpoints (an interrupted run survives restart).
    #[serde(default = "default_research_checkpoint_db")]
    pub checkpoint_db: String,
}

fn default_research_redis_url() -> String {
    "redis://127.0.0.1:6379/1".to_string()
}
fn default_research_max_refinements() -> u32 {
    2
}
fn default_research_token_budget() -> i64 {
    24_000
}
fn default_research_tokens_per_day() -> i64 {
    60_000
}
fn default_research_max_steps() -> u64 {
    24
}

impl Default for ResearchGraphConfig {
    fn default() -> Self {
        ResearchGraphConfig {
            enabled: false,
            redis_url: default_research_redis_url(),
            max_refinements: default_research_max_refinements(),
            token_budget: default_research_token_budget(),
            tokens_per_day: default_research_tokens_per_day(),
            max_steps: default_research_max_steps(),
            checkpoint_db: default_research_checkpoint_db(),
        }
    }
}

fn default_research_checkpoint_db() -> String {
    "data/research_checkpoints.db".to_string()
}

/// Grid strategy configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct GridConfig {
    pub lower_price: f64,
    pub upper_price: f64,
    pub grid_levels: u32,
    pub order_size: u32,
    #[serde(default = "default_grid_ratio")]
    pub grid_ratio: f64,
}

const fn default_grid_ratio() -> f64 {
    0.5
}

/// Risk management
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RiskManagementConfig {
    pub max_loss_pct: f64,
    pub take_profit_pct: f64,
    pub stop_loss_pct: f64,
    pub max_open_positions: u32,
    pub min_balance_reserve: f64,
}

impl RiskManagementConfig {
    /// `(stop_loss, take_profit)` as fractions of the price (3.0% → 0.03): the
    /// config holds percents, price math needs fractions.
    pub fn sl_tp_fractions(&self) -> (f64, f64) {
        (self.stop_loss_pct / 100.0, self.take_profit_pct / 100.0)
    }
}

/// Working mode
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum WorkingMode {
    Sandbox,
    Prod,
}

/// Sandbox configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SandboxConfig {
    /// Auto-create sandbox account if account_id is not set
    #[serde(default = "default_sandbox_open_account")]
    pub open_account: bool,
    /// Amount to deposit into sandbox account (RUB)
    #[serde(default = "default_sandbox_pay_in")]
    pub pay_in_amount: f64,
}

fn default_sandbox_open_account() -> bool {
    true
}
fn default_sandbox_pay_in() -> f64 {
    30_000_000.0
}

/// LLM configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LlmConfig {
    pub model: String,
    pub host: String,
    pub port: u16,
}

/// Dashboard configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DashboardConfig {
    #[serde(default = "default_dashboard_port")]
    pub port: u16,
    #[serde(default = "default_dashboard_enabled")]
    pub enabled: bool,
    /// Bind address. Loopback by default: the API has no auth and exposes
    /// balances plus pause/resume. Set "0.0.0.0" only behind a reverse proxy.
    #[serde(default = "default_dashboard_host")]
    pub host: String,
}

fn default_dashboard_host() -> String {
    "127.0.0.1".to_string()
}

const fn default_dashboard_port() -> u16 {
    8080
}

const fn default_dashboard_enabled() -> bool {
    true
}

impl TradingConfig {
    pub fn load(path: &str) -> Result<Self> {
        let content = fs::read_to_string(path)?;
        let config: TradingConfig = serde_json::from_str(&content)?;
        config.validate()?;
        Ok(config)
    }

    /// Reject configs that deserialize but would trade wrong: a fraction given as
    /// a percent, an inverted grid, a zero interval. All problems are reported at
    /// once so the operator fixes the file in one pass.
    ///
    /// Units: `max_position_pct` is a fraction of the balance (0.15 = 15%);
    /// `stop_loss_pct` / `take_profit_pct` / `max_loss_pct` are percents (3.0 = 3%).
    pub fn validate(&self) -> Result<()> {
        let mut errors = Vec::new();
        for (i, acc) in self.accounts.iter().enumerate() {
            let name = acc
                .account_id
                .clone()
                .unwrap_or_else(|| format!("accounts[{i}]"));
            let p = &acc.strategy.parameters;
            if p.check_interval == 0 {
                errors.push(format!("{name}: check_interval must be > 0"));
            }
            if let Some(ai) = &p.ai_config
                && !(0.0..=1.0).contains(&ai.min_confidence)
            {
                errors.push(format!(
                    "{name}: min_confidence {} must be within 0..=1",
                    ai.min_confidence
                ));
            }
            match (&acc.strategy.strategy, &p.grid_config) {
                (StrategyType::Grid, None) => {
                    errors.push(format!("{name}: grid strategy needs grid_config"))
                }
                (_, Some(g)) if g.lower_price >= g.upper_price => errors.push(format!(
                    "{name}: grid lower_price {} must be below upper_price {}",
                    g.lower_price, g.upper_price
                )),
                (_, Some(g)) if g.grid_levels < 2 => {
                    errors.push(format!("{name}: grid_levels must be >= 2"))
                }
                _ => {}
            }
            for inst in &acc.instruments {
                if !(inst.max_position_pct > 0.0 && inst.max_position_pct <= 1.0) {
                    errors.push(format!(
                        "{name}/{}: max_position_pct {} is a fraction of the balance (0.15 = 15%), must be within (0, 1]",
                        inst.ticker, inst.max_position_pct
                    ));
                }
            }
            if let Some(r) = &acc.risk_management {
                for (field, v) in [
                    ("stop_loss_pct", r.stop_loss_pct),
                    ("take_profit_pct", r.take_profit_pct),
                    ("max_loss_pct", r.max_loss_pct),
                ] {
                    if !(v > 0.0 && v < 100.0) {
                        errors.push(format!(
                            "{name}: {field} {v} is a percent (3.0 = 3%), must be within (0, 100)"
                        ));
                    }
                }
                if r.min_balance_reserve < 0.0 {
                    errors.push(format!("{name}: min_balance_reserve must be >= 0"));
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            anyhow::bail!("invalid config:\n  - {}", errors.join("\n  - "))
        }
    }

    pub fn load_default() -> Result<Self> {
        let path = resolve_config_path();
        Self::load(&path).with_context(|| format!("failed to load trading config from '{path}'"))
    }

    pub fn get_enabled_instruments(&self) -> Vec<&InstrumentConfig> {
        self.accounts
            .iter()
            .flat_map(|acc| acc.instruments.iter())
            .filter(|inst| inst.enabled)
            .collect()
    }

    pub fn get_instrument_by_ticker(&self, ticker: &str) -> Option<&InstrumentConfig> {
        self.accounts
            .iter()
            .flat_map(|acc| acc.instruments.iter())
            .find(|inst| inst.ticker == ticker)
    }
}

/// Scan `std::env::args()` for a `--config <path>` or `--config=<path>` flag.
///
/// Returns the first value found, or `None` if the flag is absent.
fn config_arg_from_args<I>(args: I) -> Option<String>
where
    I: IntoIterator<Item = String>,
{
    flag_value(args, "--config")
}

/// Value of `<flag> <value>` or `<flag>=<value>` in `args`, first match wins.
pub fn flag_value<I>(args: I, flag: &str) -> Option<String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if let Some(value) = arg.strip_prefix(flag).and_then(|v| v.strip_prefix('=')) {
            return Some(value.to_string());
        }
        if arg == flag {
            return iter.next();
        }
    }
    None
}

/// Pure path-selection logic used by [`resolve_config_path`].
///
/// Resolution order (first match wins):
/// 1. `cli_arg` (from `--config`), if present.
/// 2. `env_var` (from `CONFIG_PATH`), if present.
/// 3. First candidate that satisfies `exists`.
/// 4. Fallback: the last candidate (so the error message is sensible), or an
///    empty string if there are no candidates.
fn pick_config_path(
    cli_arg: Option<String>,
    env_var: Option<String>,
    candidates: &[&str],
    exists: impl Fn(&str) -> bool,
) -> String {
    if let Some(cli) = cli_arg {
        return cli;
    }
    if let Some(env) = env_var {
        return env;
    }
    if let Some(found) = candidates.iter().find(|c| exists(c)) {
        return (*found).to_string();
    }
    candidates
        .last()
        .map(|c| (*c).to_string())
        .unwrap_or_default()
}

/// Resolve the trading config path in a working-directory-robust way.
///
/// Precedence: `--config`/`--config=` CLI arg, then the `CONFIG_PATH` env var,
/// then the first existing candidate relative path.
pub fn resolve_config_path() -> String {
    let cli_arg = config_arg_from_args(std::env::args());
    let env_var = std::env::var("CONFIG_PATH").ok();
    let candidates = ["trader-bot/config/account.json", "config/account.json"];
    pick_config_path(cli_arg, env_var, &candidates, |p| {
        std::path::Path::new(p).is_file()
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn strategy_type_rejects_unknown_and_accepts_snake_case() {
        let mr: StrategyType = serde_json::from_str("\"mean_reversion\"").unwrap();
        assert_eq!(mr, StrategyType::MeanReversion);
        assert!(serde_json::from_str::<StrategyType>("\"gates\"").is_err());
    }

    use super::*;

    fn example() -> TradingConfig {
        serde_json::from_str(include_str!("../../../example/config/account.example.json"))
            .expect("example config parses")
    }

    #[test]
    fn example_config_is_valid() {
        example().validate().expect("shipped example must validate");
    }

    #[test]
    fn validate_reports_every_unit_and_range_mistake() {
        let mut cfg = example();
        let acc = &mut cfg.accounts[0];
        acc.strategy.parameters.check_interval = 0;
        acc.instruments[0].max_position_pct = 15.0; // percent where a fraction belongs
        if let Some(r) = acc.risk_management.as_mut() {
            r.stop_loss_pct = 0.03; // fine, a 0.03% stop is legal…
            r.max_loss_pct = 500.0; // …but 500% is not
        }
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("check_interval"), "{err}");
        assert!(err.contains("max_position_pct"), "{err}");
        assert!(err.contains("max_loss_pct"), "{err}");
        assert!(!err.contains("stop_loss_pct"), "{err}");
    }

    #[test]
    fn grid_without_config_or_with_inverted_range_is_rejected() {
        let mut cfg = example();
        cfg.accounts[0].strategy.strategy = StrategyType::Grid;
        cfg.accounts[0].strategy.parameters.grid_config = None;
        assert!(
            cfg.validate()
                .unwrap_err()
                .to_string()
                .contains("grid_config")
        );

        cfg.accounts[0].strategy.parameters.grid_config = Some(GridConfig {
            lower_price: 300.0,
            upper_price: 250.0,
            grid_levels: 10,
            order_size: 1,
            grid_ratio: 0.5,
        });
        assert!(
            cfg.validate()
                .unwrap_err()
                .to_string()
                .contains("lower_price")
        );
    }

    #[test]
    fn min_confidence_above_one_is_rejected() {
        let mut cfg = example();
        let Some(ai) = cfg.accounts[0].strategy.parameters.ai_config.as_mut() else {
            panic!("example account 0 has ai_config");
        };
        ai.min_confidence = 60.0;
        assert!(
            cfg.validate()
                .unwrap_err()
                .to_string()
                .contains("min_confidence")
        );
    }
    #[test]
    fn cli_arg_wins_over_env_and_candidates() {
        let path = pick_config_path(
            Some("cli.json".to_string()),
            Some("env.json".to_string()),
            &["a.json", "b.json"],
            |_| true,
        );
        assert_eq!(path, "cli.json");
    }

    #[test]
    fn env_wins_over_candidates() {
        let path = pick_config_path(
            None,
            Some("env.json".to_string()),
            &["a.json", "b.json"],
            |_| true,
        );
        assert_eq!(path, "env.json");
    }

    #[test]
    fn first_existing_candidate_is_chosen() {
        let path = pick_config_path(None, None, &["a.json", "b.json"], |p| p == "b.json");
        assert_eq!(path, "b.json");
    }

    #[test]
    fn falls_back_to_last_candidate_when_none_exist() {
        let path = pick_config_path(None, None, &["a.json", "b.json"], |_| false);
        assert_eq!(path, "b.json");
    }

    #[test]
    fn parses_config_flag_space_separated() {
        let args = vec![
            "trader-bot".to_string(),
            "--config".to_string(),
            "custom.json".to_string(),
        ];
        assert_eq!(config_arg_from_args(args), Some("custom.json".to_string()));
    }

    #[test]
    fn parses_config_flag_equals_separated() {
        let args = vec!["trader-bot".to_string(), "--config=custom.json".to_string()];
        assert_eq!(config_arg_from_args(args), Some("custom.json".to_string()));
    }

    #[test]
    fn no_config_flag_returns_none() {
        let args = vec!["trader-bot".to_string(), "--other".to_string()];
        assert_eq!(config_arg_from_args(args), None);
    }
}

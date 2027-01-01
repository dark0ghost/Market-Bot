use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;

pub mod llm_gateway;
pub mod perplexica;
pub mod research;
pub mod strategy_params;

pub use llm_gateway::{LlmGatewayConfig, LlmProviderConfig, LlmRole, LlmRoles};
pub use perplexica::{ModelConfig, PerplexicaConfig};
pub use research::ResearchGraphConfig;
pub use strategy_params::{IntervalConfig, MeanReversionConfig, MomentumConfig};

/// Main trading bot configuration (extended)
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TradingConfig {
    #[serde(rename = "type")]
    pub config_type: String,
    pub credential: Credential,
    pub accounts: Vec<AccountConfig>,
    pub mode: WorkingMode,
    pub llm_config: Option<LlmConfig>,
    /// The stage-E gateway (plan 09): named providers and role chains. When
    /// present it takes precedence over the legacy `llm_config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub llm: Option<LlmGatewayConfig>,
    pub dashboard: Option<DashboardConfig>,

    /// Sandbox settings (only used when mode = sandbox)
    pub sandbox: Option<SandboxConfig>,

    /// Perplexica research settings (used when ai_config.use_perplexica = true)
    #[serde(default)]
    pub perplexica: Option<PerplexicaConfig>,

    /// Multi-step research graph (plan 08); off by default.
    #[serde(default)]
    pub research: Option<ResearchGraphConfig>,

    /// Where the restart state of the accounts is kept: the daily-loss anchor,
    /// the open positions with their stop ids, the book of each grid.
    /// `data/state` by default.
    #[serde(default)]
    pub state_dir: Option<String>,

    /// Wall-clock budget for one broker API call, seconds (default 10). The
    /// broker stays the source of truth: a timed-out order is re-noticed by
    /// the next reconciliation, and the caller fails closed meanwhile.
    #[serde(default = "default_broker_timeout_secs")]
    pub broker_timeout_secs: u64,

    /// How long a signal snapshot (news, fundamentals, research computed by the
    /// slow pass) may be used by the fast tick, seconds (default 900). An older
    /// snapshot is ignored — the decision is made without that input, with a
    /// warning carrying the age.
    #[serde(default = "default_signal_max_age_secs")]
    pub signal_max_age_secs: u64,

    /// Schedule of the slow pass per account, seconds (default 300 — matches
    /// the RSS feed TTL). The fast tick never waits on it.
    #[serde(default = "default_slow_pass_interval_secs")]
    pub slow_pass_interval_secs: u64,

    /// How many instruments the slow pass computes at once (default 2):
    /// bounds the parallel LLM/Perplexica load while not serialising feeds.
    #[serde(default = "default_slow_pass_concurrency")]
    pub slow_pass_concurrency: usize,

    /// Postgres storage (plan 09, stage C). Disabled by default: without it the
    /// bot runs exactly as before, with JSON restart state and in-memory
    /// calibration/history.
    #[serde(default)]
    pub db: Option<DbConfig>,
}

fn default_broker_timeout_secs() -> u64 {
    10
}

fn default_signal_max_age_secs() -> u64 {
    900
}

fn default_slow_pass_interval_secs() -> u64 {
    300
}

fn default_slow_pass_concurrency() -> usize {
    2
}

/// Postgres storage settings (plan 09, stage C). The connection string comes
/// from the environment variable named by `url_env` (`DATABASE_URL` default),
/// never from the config file: secrets do not belong in git.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DbConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_db_url_env")]
    pub url_env: String,
}

fn default_db_url_env() -> String {
    "DATABASE_URL".to_string()
}

impl Default for DbConfig {
    fn default() -> Self {
        DbConfig {
            enabled: false,
            url_env: default_db_url_env(),
        }
    }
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

impl StrategyType {
    /// Name as spelled in the config file, for validation and log messages.
    pub fn as_str(&self) -> &'static str {
        match self {
            StrategyType::Interval => "interval",
            StrategyType::Grid => "grid",
            StrategyType::Momentum => "momentum",
            StrategyType::MeanReversion => "mean_reversion",
            StrategyType::Ai => "ai",
            StrategyType::Multi => "multi",
        }
    }

    /// Whether the strategy's decision reads AI inputs: news sentiment,
    /// fundamentals, market research, an LLM. Only `ai` does. Grid and the
    /// rule-based strategies decide on price alone, so fetching those inputs
    /// in their tick would only add latency (an LLM sentiment call included).
    ///
    /// Single source of truth for [`TradingConfig::validate`], which rejects the
    /// `ai_config` flags that would turn AI on for any other strategy, and for
    /// the account tick, which skips the fetches.
    pub fn uses_ai_inputs(&self) -> bool {
        matches!(self, StrategyType::Ai)
    }
}

/// AI strategy configuration
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AiConfig {
    /// Use LLM for decisions (if false, rule-based is used). Opt-in: off by
    /// default, so an `ai_config` added for `min_confidence` or `memory_path`
    /// alone does not switch an LLM on.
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
    false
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
    pub momentum_config: Option<MomentumConfig>,
    /// Band/threshold setup for the mean-reversion strategy; absent = spec
    /// defaults.
    #[serde(default)]
    pub mean_reversion_config: Option<MeanReversionConfig>,
    /// Schedule for the interval strategy (interval_seconds, action, quantity,
    /// order_type, instrument).
    #[serde(default)]
    pub interval_config: Option<IntervalConfig>,
}

/// What a grid does with working orders on its instrument that it has no record
/// of: what a crash of an older version left behind, a lost state file, or an
/// order placed by hand.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GridRestart {
    /// Cancel them before the grid is initialized: the instrument belongs to the grid.
    #[default]
    Cancel,
    /// Leave them and warn; the grid is initialized beside them.
    Keep,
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
    /// Orders on the instrument that no state file accounts for.
    #[serde(default)]
    pub restart: GridRestart,
}

const fn default_grid_ratio() -> f64 {
    0.5
}

/// Risk-management limits (defined in `mb-core`, re-exported for config files).
pub use mb_core::risk::RiskManagementConfig;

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
    /// Wall-clock budget for one LLM call, seconds (default 120). A hung Ollama
    /// must not stall the tick forever; the caller falls back to rule-based.
    #[serde(default = "default_llm_timeout_secs")]
    pub timeout_secs: u64,
}

fn default_llm_timeout_secs() -> u64 {
    120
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
    /// Dedicated liveness port serving only `/api/health`. Runs even when
    /// `enabled = false`, so orchestrators can probe the bot without exposing
    /// balances or pause/resume. `None` = no standalone health server.
    #[serde(default)]
    pub health_port: Option<u16>,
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
            // AI inputs are a property of the strategy type. A strategy that
            // decides on price alone cannot opt into them: the flags would be
            // ignored by its decision while still switching an LLM on.
            if !acc.strategy.strategy.uses_ai_inputs()
                && let Some(ai) = &p.ai_config
            {
                let kind = acc.strategy.strategy.as_str();
                if ai.use_llm {
                    errors.push(format!(
                        "{name}: strategy `{kind}` decides without an LLM — `use_llm` must be false"
                    ));
                }
                if ai.decision_mode == DecisionMode::Supervisor {
                    errors.push(format!(
                        "{name}: strategy `{kind}` is not decided by the supervisor — `decision_mode` must be `agent`"
                    ));
                }
                if ai.use_perplexica {
                    errors.push(format!(
                        "{name}: strategy `{kind}` does not read market research — `use_perplexica` must be false"
                    ));
                }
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
        if let Some(llm) = &self.llm {
            llm.validate_gateway(&mut errors);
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
            restart: Default::default(),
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
    fn only_the_ai_strategy_reads_ai_inputs() {
        assert!(StrategyType::Ai.uses_ai_inputs());
        for kind in [
            StrategyType::Grid,
            StrategyType::Interval,
            StrategyType::Momentum,
            StrategyType::MeanReversion,
            StrategyType::Multi,
        ] {
            assert!(!kind.uses_ai_inputs(), "{kind:?} decides on price alone");
        }
    }

    /// Account 0 of the example as strategy `kind`, with every AI flag off and
    /// `set` applied to its `ai_config`. The example account runs the LLM; a
    /// price-only strategy starts from all flags off, as an operator would.
    fn account_with_ai(kind: StrategyType, set: impl FnOnce(&mut AiConfig)) -> TradingConfig {
        let mut cfg = example();
        let acc = &mut cfg.accounts[0];
        acc.strategy.strategy = kind;
        if let Some(ai) = acc.strategy.parameters.ai_config.as_mut() {
            ai.use_llm = false;
            ai.use_perplexica = false;
            ai.decision_mode = DecisionMode::Agent;
            set(ai);
        }
        cfg
    }

    #[test]
    fn ai_flags_on_a_price_only_strategy_are_rejected() {
        let cfg = account_with_ai(StrategyType::Momentum, |ai| ai.use_llm = true);
        let err = cfg.validate().unwrap_err().to_string();
        assert!(
            err.contains("strategy `momentum` decides without an LLM"),
            "{err}"
        );
        assert!(err.contains("`use_llm` must be false"), "{err}");

        // The grid needs its grid_config, so the AI error is the only one left.
        let mut cfg = account_with_ai(StrategyType::Grid, |ai| ai.use_perplexica = true);
        cfg.accounts[0].strategy.parameters.grid_config = Some(GridConfig {
            lower_price: 100.0,
            upper_price: 200.0,
            grid_levels: 11,
            order_size: 10,
            grid_ratio: 0.5,
            restart: Default::default(),
        });
        let err = cfg.validate().unwrap_err().to_string();
        assert!(
            err.contains("strategy `grid` does not read market research"),
            "{err}"
        );
        assert!(err.contains("`use_perplexica` must be false"), "{err}");

        // Every offending flag is reported in one pass.
        let cfg = account_with_ai(StrategyType::Interval, |ai| {
            ai.use_llm = true;
            ai.decision_mode = DecisionMode::Supervisor;
            ai.use_perplexica = true;
        });
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains("`decision_mode` must be `agent`"), "{err}");
        assert!(err.contains("`use_llm` must be false"), "{err}");
        assert!(err.contains("`use_perplexica` must be false"), "{err}");
    }

    #[test]
    fn ai_strategy_keeps_every_ai_flag() {
        account_with_ai(StrategyType::Ai, |ai| {
            ai.use_llm = true;
            ai.decision_mode = DecisionMode::Supervisor;
            ai.use_perplexica = true;
        })
        .validate()
        .expect("the `ai` strategy reads news, fundamentals and research");
    }

    #[test]
    fn price_only_strategy_keeps_the_rest_of_ai_config() {
        // `min_confidence` and `memory_path` apply to every strategy.
        account_with_ai(StrategyType::Interval, |_| {})
            .validate()
            .expect("ai_config without the AI flags suits a price-only strategy");
    }

    /// A momentum account whose `ai_config` leaves `use_llm` out — what an
    /// account gets when it adds the block for `min_confidence` alone.
    fn config_with_bare_ai_config() -> TradingConfig {
        serde_json::from_str(
            r#"{
              "type": "trading_config",
              "credential": { "token": "t" },
              "mode": "sandbox",
              "accounts": [{
                "instruments": [{
                  "figi": "f", "ticker": "T", "name": "T", "enabled": true,
                  "max_position_pct": 0.1,
                  "analysis_config": {
                    "check_news": false, "technical_analysis": false,
                    "fundamental_analysis": false, "news_sources": [],
                    "technical_indicators": [], "fundamental_metrics": []
                  }
                }],
                "strategy": {
                  "strategy": "momentum",
                  "parameters": {
                    "interval_size": "1h", "days_back_to_consider": 30,
                    "quantity_limit": 1, "check_interval": 60,
                    "ai_config": { "min_confidence": 0.5 }
                  }
                }
              }]
            }"#,
        )
        .expect("config parses")
    }

    /// The LLM is opt-in: a config that never says `use_llm` never gets one.
    #[test]
    fn use_llm_is_off_unless_set() {
        assert!(!AiConfig::default().use_llm);
        let cfg = config_with_bare_ai_config();
        let ai = cfg.accounts[0]
            .strategy
            .parameters
            .ai_config
            .as_ref()
            .expect("ai_config parses");
        assert!(!ai.use_llm);
    }

    #[test]
    fn bare_ai_config_suits_a_price_only_strategy() {
        // Nothing to lock — the omitted flags are off — and `min_confidence` stays.
        let cfg = config_with_bare_ai_config();
        cfg.validate()
            .expect("ai_config without the AI flags suits a price-only strategy");
        let min_confidence = cfg.accounts[0]
            .strategy
            .parameters
            .ai_config
            .as_ref()
            .map(|ai| ai.min_confidence)
            .expect("ai_config parses");
        assert_eq!(min_confidence, 0.5);
    }

    #[test]
    fn llm_gateway_roles_must_name_declared_providers_and_cloud_needs_consent() {
        let mk = |llm_json: &str| -> TradingConfig {
            serde_json::from_str(&format!(
                r#"{{
                    "type": "trading_config", "credential": {{ "token": "t" }},
                    "mode": "sandbox", "accounts": [],
                    "llm": {llm_json}
                }}"#
            ))
            .unwrap()
        };

        // A cloud endpoint without allow_cloud is a config error, and a role
        // chain naming an undeclared provider is one too.
        let cfg = mk(r#"{
                "enabled": true,
                "providers": {
                    "zai": { "kind": "openai_compatible",
                             "base_url": "https://api.z.ai/api/paas/v4",
                             "model": "glm-5.4", "api_key_env": "ZAI_API_KEY" }
                },
                "roles": { "decision": { "use": ["zai", "llamacpp"] } }
            }"#);
        let mut errors = Vec::new();
        cfg.llm.as_ref().unwrap().validate_gateway(&mut errors);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors[0].contains("llamacpp"), "{errors:?}");
        assert!(errors[1].contains("allow_cloud"), "{errors:?}");

        // Local endpoints need no consent; a role naming a declared provider
        // passes.
        let cfg = mk(r#"{
                "enabled": true,
                "providers": {
                    "llamacpp": { "kind": "openai_compatible",
                                  "base_url": "http://127.0.0.1:9931/v1",
                                  "model": "fin-expert" }
                },
                "roles": { "decision": { "use": ["llamacpp"] } }
            }"#);
        let mut errors = Vec::new();
        cfg.llm.as_ref().unwrap().validate_gateway(&mut errors);
        assert!(errors.is_empty(), "{errors:?}");

        // The kill switch skips the wiring checks entirely.
        let cfg = mk(r#"{ "enabled": false, "providers": {} }"#);
        let mut errors = Vec::new();
        cfg.llm.as_ref().unwrap().validate_gateway(&mut errors);
        assert!(errors.is_empty());

        // Roles without chains default to every declared provider.
        let cfg = mk(r#"{
                "enabled": true,
                "providers": {
                    "a": { "kind": "ollama", "model": "m" },
                    "b": { "kind": "ollama", "model": "m" }
                }
            }"#);
        let llm = cfg.llm.as_ref().unwrap();
        assert_eq!(
            llm.resolve_role(LlmRole::Sentiment),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn db_is_disabled_unless_enabled_and_url_comes_from_env_name() {
        let cfg = example();
        assert!(cfg.db.is_none(), "example runs without a database");
        let cfg: TradingConfig = serde_json::from_str(
            r#"{
              "type": "trading_config", "credential": { "token": "t" },
              "mode": "sandbox", "accounts": [],
              "db": { "enabled": true }
            }"#,
        )
        .unwrap();
        let db = cfg.db.unwrap();
        assert!(db.enabled);
        assert_eq!(db.url_env, "DATABASE_URL");
        let db = DbConfig::default();
        assert!(!db.enabled);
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

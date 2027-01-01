# trading-config Specification

## Purpose

Defines configuration loading, validation, and resolution for the trading bot: credentials, accounts, working modes, LLM settings, dashboard, sandbox, and Perplexica integration - sourced from a JSON config file.

## Requirements

### Requirement: Trading config loaded from JSON file
The system SHALL load `TradingConfig` from a JSON file (default: `trader-bot/config/account.json`).

#### Scenario: Default config path used
- **WHEN** bot started without --config flag
- **THEN** loads from default path

#### Scenario: Custom config path honored
- **WHEN** started with `--config path/to/file.json`
- **THEN** loads from specified path

#### Scenario: Invalid JSON fails with clear error
- **WHEN** config file contains malformed JSON
- **THEN** startup fails with error identifying the parse failure

#### Scenario: Missing required field fails with clear error
- **WHEN** required field (e.g. credential.token) absent
- **THEN** startup fails naming the missing field

### Requirement: Config defines credentials for multiple brokers
The system SHALL support a primary token plus additional broker credentials.

#### Scenario: Primary token present
- **WHEN** config parsed
- **THEN** credential.token available for primary broker

#### Scenario: Additional broker keys listed
- **WHEN** additional_keys provided
- **THEN** each entry carries broker name and its credential for multi-broker setup

### Requirement: Config supports multiple accounts
The system SHALL define a vector of account configurations processed at runtime.

#### Scenario: Each account processed independently
- **WHEN** accounts vector has N entries
- **THEN** runtime sets up N account runners (broker, strategy, services per account)

#### Scenario: Account carries instrument and strategy settings
- **WHEN** account config parsed
- **THEN** includes ticker/instrument list, strategy type, per-strategy params, risk management settings

### Requirement: Working mode selects environment
The system SHALL support working modes including production and sandbox.

#### Scenario: Sandbox mode uses sandbox endpoints
- **WHEN** mode = sandbox
- **THEN** broker initialized against sandbox; sandbox config section applied

#### Scenario: Sandbox auto-funding configured
- **WHEN** sandbox config specifies initial amount
- **THEN** sandbox account funded at startup

### Requirement: LLM configuration externalized
The system SHALL carry LLM settings in config: the `[llm]` section with named
providers (`kind: ollama | openai_compatible`, each with base URL/host, model, optional
`api_key_env`, `timeout_ms`, `response_format`/`json_schema` capability flags and
`allow_cloud`) and role chains (decision, sentiment, research) listing providers in
fallback order, or the legacy `llm_config` (Ollama URL, model, generation params) as a
single provider for all roles.

#### Scenario: Gateway section builds named providers
- **WHEN** `[llm]` present with providers and role chains
- **THEN** each named provider is constructed from its section and each role routes
  through its chain in the configured order

#### Scenario: Ollama settings applied
- **WHEN** only llm_config present
- **THEN** TradingAgent/OllamaProvider use configured base_url, model name, and options

#### Scenario: LLM optional
- **WHEN** neither `[llm]` nor llm_config present
- **THEN** bot runs rule-based only, no LLM calls attempted

### Requirement: LLM gateway section validated at startup
The system SHALL validate the `[llm]` section semantics before trading starts: every
role chain names declared providers, and cloud consent rules hold (see the
`agent/llm-gateway` capability). A section with `enabled: false` SHALL skip these
checks.

#### Scenario: Role naming an undeclared provider rejected
- **WHEN** a role chain references a provider missing from `[llm].providers`
- **THEN** startup fails naming the role and the unknown provider

#### Scenario: Disabled section skips validation
- **WHEN** `[llm].enabled` is false and the section is incomplete
- **THEN** the config loads and the kill-switch behavior applies

### Requirement: Database settings optional
The system SHALL support an optional `[db]` section with `enabled` and a `DATABASE_URL`
read from the environment. An absent or disabled section SHALL leave persistence off.

#### Scenario: Database enabled via section plus env
- **WHEN** `[db].enabled` is true and `DATABASE_URL` is set in the environment
- **THEN** the bot connects to PostgreSQL and journals runtime state

#### Scenario: Database absent keeps legacy behavior
- **WHEN** the config has no `[db]` section
- **THEN** the bot runs on the in-memory store exactly as before the store existed

### Requirement: Dashboard configuration optional
The system SHALL support optional web dashboard settings (bind address, port).

#### Scenario: Dashboard enabled
- **WHEN** dashboard config present
- **THEN** the dashboard HTTP server binds to configured address/port and serves API routes

#### Scenario: Dashboard disabled
- **WHEN** dashboard config absent
- **THEN** no HTTP server started

### Requirement: Perplexica configuration optional
The system SHALL support optional Perplexica research settings.

#### Scenario: Perplexica enabled with defaults
- **WHEN** perplexica section present without url
- **THEN** defaults to http://localhost:3000 with ttl 15 minutes

#### Scenario: MCP transport opt-in
- **WHEN** use_mcp = true
- **THEN** Perplexica reached via MCP stdio server instead of REST

### Requirement: Config validation catches invalid values at startup
The system SHALL validate config semantics before trading starts.

#### Scenario: Risk percentages validated
- **WHEN** risk config has max_loss_pct outside (0, 100) or negative min_balance_reserve
- **THEN** startup fails with validation error

#### Scenario: Position fraction vs percent caught
- **WHEN** instrument max_position_pct >= 1.0 (likely percent not fraction)
- **THEN** startup fails with fraction/percent guidance

#### Scenario: Strategy params validated for strategy type
- **WHEN** strategy-specific params invalid (e.g. grid upper <= lower, levels < 2)
- **THEN** startup fails with strategy-specific error

#### Scenario: AI flags on a price-only strategy rejected
- **WHEN** an account whose strategy is not `ai` has `ai_config` with `use_llm` = true, `use_perplexica` = true or `decision_mode` = "supervisor"
- **THEN** startup fails naming the account, the strategy and every offending flag, alongside the other config problems

### Requirement: AI inputs belong to the ai strategy
The system SHALL treat news sentiment, fundamentals, market research and LLM decisions as inputs of the `ai` strategy only. Every other strategy (`grid`, `interval`, `momentum`, `mean_reversion`, `multi`) SHALL decide on price alone.

#### Scenario: Price-only strategy tick skips AI inputs
- **WHEN** the tick of a strategy other than `ai` runs while news, fundamentals or research are enabled for its instruments or by another account
- **THEN** no news, sentiment, fundamentals or research request is made and the decision uses price data only

#### Scenario: ai account reads inputs per its flags
- **WHEN** the tick of an `ai` account runs
- **THEN** news is fetched when the instrument's news check is on, fundamentals when its fundamentals check is on, and research when a research service is configured

### Requirement: Non-AI fields of ai_config are valid for every strategy
The system SHALL accept an `ai_config` that sets no AI flag on an account with any strategy, and apply its other fields to that account.

#### Scenario: Minimum confidence on a price-only strategy
- **WHEN** an account with a price-only strategy has `ai_config` that sets only the minimum confidence or the memory path
- **THEN** the config loads and those settings apply to that account

### Requirement: LLM decisions are opt-in
The system SHALL make LLM decisions for an account only when its `ai_config` sets `use_llm` to true. An omitted `use_llm` SHALL mean false.

#### Scenario: Omitted use_llm means rule-based
- **WHEN** an `ai` account has `ai_config` without `use_llm`
- **THEN** its decisions are rule-based and no decision LLM call is made

#### Scenario: Explicit opt-in keeps the LLM
- **WHEN** an `ai` account sets `use_llm` = true and the config carries an `llm_config` section
- **THEN** its decisions are made by the LLM

### Requirement: Effective decision mode is reported at startup
The system SHALL log, for every account, who makes its decisions once the config is loaded.

#### Scenario: Decision mode logged per account
- **WHEN** the bot starts
- **THEN** the log names for every account its decision mode: a price-only strategy, the LLM, the rule-based path, or the supervisor ensemble

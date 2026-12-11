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
The system SHALL carry LLM settings (Ollama URL, model, generation params) in config.

#### Scenario: Ollama settings applied
- **WHEN** llm_config present
- **THEN** TradingAgent/OllamaProvider use configured base_url, model name, and options

#### Scenario: LLM optional
- **WHEN** llm_config absent
- **THEN** bot runs rule-based only, no LLM calls attempted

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

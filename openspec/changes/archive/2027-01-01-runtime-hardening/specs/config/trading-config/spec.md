# Spec Delta

## MODIFIED Requirements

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

## ADDED Requirements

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

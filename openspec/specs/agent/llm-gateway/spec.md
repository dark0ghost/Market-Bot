# llm-gateway Specification

## Purpose

Owns how the bot reaches LLMs: the `ChatProvider` contract, the Ollama and
OpenAI-compatible transports, per-role provider chains with fallback and a breaker,
the cloud-consent rule, the kill switch and provider evaluation.

## Requirements

### Requirement: LLM access goes through a ChatProvider contract
The system SHALL route every LLM call through a `ChatProvider` contract whose request
carries messages, optional `response_format`, generation parameters and a mandatory
per-request timeout, and whose response carries content, separated reasoning, token
usage, latency and the actual model name. Transport-specific types SHALL NOT leak out
of the `llm-pipeline` crate; callers hold `Arc<dyn ChatProvider>`.

#### Scenario: Request timeout bounds a hung provider
- **WHEN** a provider never answers within the request timeout
- **THEN** the call returns a timeout error instead of blocking the decision loop

#### Scenario: Reasoning is separated from content
- **WHEN** a reasoning model returns a `<think>…</think>` block or a reasoning field
- **THEN** the reasoning is separated from the content and never reaches the JSON parser

### Requirement: OpenAI-compatible transport handles failures and capabilities
The system SHALL provide an OpenAI-compatible transport (llama.cpp, z.ai, OpenRouter)
that authenticates with a Bearer key from a named environment variable, honors
`Retry-After` on HTTP 429, retries persistent 5xx with exponential backoff and jitter,
and sends `response_format` only according to declared model capabilities (a JSON
schema degrades to `json_object` when schema support is absent).

#### Scenario: Rate limit honored
- **WHEN** the endpoint answers 429 with a `Retry-After` header
- **THEN** the transport waits the requested interval before the next attempt

#### Scenario: Schema degraded for a capable-limited model
- **WHEN** the request asks for a JSON schema and the provider is not declared
  schema-capable
- **THEN** the request is sent with `json_object` instead and the answer parses as
  before

### Requirement: Roles route through fallback chains with a breaker
The system SHALL route each LLM role (decision, sentiment, research) through a chain of
named providers tried in configured order; a provider that fails three consecutive
times enters a 30-second cooldown during which the chain skips it.

#### Scenario: Fallback to the next provider
- **WHEN** the first provider of a role chain fails
- **THEN** the same call is retried on the next provider of the chain

#### Scenario: Breaker skips a failing provider
- **WHEN** a provider has failed three consecutive calls
- **THEN** the chain skips it for 30 seconds instead of paying the timeout each time

### Requirement: Cloud endpoints require explicit consent
The system SHALL reject at startup any configured provider whose endpoint is non-local
unless it carries the explicit `allow_cloud` consent, because the decision prompt
carries portfolio state.

#### Scenario: Cloud provider without consent fails validation
- **WHEN** a provider points to a non-local endpoint and `allow_cloud` is not set
- **THEN** startup fails naming the provider and the required consent

#### Scenario: Local endpoints need no consent
- **WHEN** providers point to localhost endpoints
- **THEN** validation passes without `allow_cloud`

### Requirement: LLM can be disabled with a kill switch
The system SHALL support `LLM_DISABLED=1` (environment) and `[llm].enabled = false`
(config) as a kill switch: no transport is built, AI accounts fall back to rule-based
decisions, research stays off, and the startup warning names every affected account.
The disabled state SHALL be reported as `llm_configured = false` so the supervisor
branch is gated consistently.

#### Scenario: Kill switch routes AI accounts to rule-based
- **WHEN** the bot starts with `LLM_DISABLED=1`
- **THEN** AI accounts decide rule-based, no LLM connection is attempted, and the
  warning lists the affected accounts

### Requirement: Legacy LLM config keeps working as a single provider
The system SHALL keep the legacy `llm_config` section working as one Ollama provider
serving all roles; the `[llm]` section takes precedence when both are present.

#### Scenario: Legacy-only config still calls Ollama
- **WHEN** a config has only `llm_config`
- **THEN** all roles route to that Ollama provider

#### Scenario: [llm] wins over legacy
- **WHEN** a config has both `llm_config` and `[llm]`
- **THEN** roles route through the `[llm]` chains and `llm_config` is ignored

### Requirement: Provider evaluation run measures cost and latency
The system SHALL support `--llm <provider>` together with the regression replay:
the named provider from `[llm].providers` is wrapped by a meter that reports calls,
errors, the JSON-brake share (records that failed to replay), latency p50/p95 and
token counts, plus the per-decision cost when `LLM_COST_PER_1M_TOKENS` is set.

#### Scenario: Regression report compares providers
- **WHEN** the regression replay runs with `--llm <name>`
- **THEN** the report prints calls, errors, JSON-brake share, p50/p95 latency and
  tokens for that provider

# Spec Delta

## MODIFIED Requirements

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

## ADDED Requirements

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

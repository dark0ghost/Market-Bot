# Spec Delta

## MODIFIED Requirements

### Requirement: AI strategy configures LLM and rule-based modes
The system SHALL accept `AiConfig` with use_llm (bool), min_confidence, max_position_pct, model_name, and temperature.

#### Scenario: LLM mode enabled
- **WHEN** use_llm = true
- **THEN** strategy calls `TradingAgent.make_decision()` with full context

#### Scenario: Rule-based mode enabled
- **WHEN** use_llm = false
- **THEN** strategy calls `TradingAgent.make_rule_based_decision()`

#### Scenario: Minimum confidence filter
- **WHEN** decision confidence < min_confidence
- **THEN** signal not generated (treated as Hold)

#### Scenario: LLM mode is opt-in
- **WHEN** `AiConfig` leaves use_llm unset
- **THEN** use_llm is false and the strategy runs rule-based

#### Scenario: LLM mode needs a global LLM configuration
- **WHEN** use_llm = true and the config has no `llm_config` section
- **THEN** the strategy runs rule-based and no decision LLM call is attempted

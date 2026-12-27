# ai Specification

## Purpose

Implements an AI-powered trading strategy that uses LLM-based analysis (via Ollama) and rule-based decision making through the TradingAgent, combining technical analysis, news sentiment, fundamental data, and portfolio state.

## Requirements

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

### Requirement: AI strategy uses TradingAgent for decisions
The system SHALL delegate decision making to `TradingAgent` which orchestrates AnalystAgent and SupervisorAgent.

#### Scenario: Decision context includes market data
- **WHEN** `analyze()` called
- **THEN** builds `DecisionContext` with candles, order_book, news_sentiment, fundamental, portfolio, position

#### Scenario: LLM prompt includes all context
- **WHEN** use_llm = true
- **THEN** prompt includes technical analysis, news sentiment, fundamental metrics, portfolio state, risk config

#### Scenario: Rule-based uses deterministic rules
- **WHEN** use_llm = false
- **THEN** applies rules: RSI extremes, trend alignment, sentiment direction, risk limits

### Requirement: AI strategy converts decisions to signals
The system SHALL convert `TradingDecision` to `Signal` for execution layer.

#### Scenario: Buy decision -> Buy signal
- **WHEN** decision action = Buy, confidence >= min_confidence
- **THEN** returns Signal with action=Buy, confidence=decision.confidence

#### Scenario: Sell decision -> Sell signal
- **WHEN** decision action = Sell, confidence >= min_confidence, has position
- **THEN** returns Signal with action=Sell

#### Scenario: Hold decision -> no signal
- **WHEN** decision action = Hold or confidence < min_confidence
- **THEN** returns empty signal vector

### Requirement: AI strategy respects risk management
The system SHALL integrate with `RiskManagementConfig` for position sizing and limits.

#### Scenario: Position size from risk config
- **WHEN** decision position_size_pct > risk max_position_pct
- **THEN** caps at max_position_pct

#### Scenario: Stop loss / take profit from risk config
- **WHEN** risk config has stop_loss_pct, take_profit_pct
- **THEN** decision includes these levels

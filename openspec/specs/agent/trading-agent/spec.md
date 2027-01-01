# trading-agent Specification

## Purpose

Implements the main decision-making agent that orchestrates market analysis, risk validation, and trade execution decisions through both LLM-based and rule-based modes.

## Requirements

### Requirement: Trading agent provides LLM-based decision making
The system SHALL implement `make_decision(ctx: DecisionContext) -> TradingDecision`
using a `ChatProvider` from the LLM gateway, with the call timeout carried on the
request.

#### Scenario: Build prompt from decision context
- **WHEN** `make_decision` called with context
- **THEN** constructs prompt with: technical analysis, news sentiment, fundamental metrics, portfolio state, risk config, current position, market regime

#### Scenario: Parse LLM response to TradingDecision
- **WHEN** LLM returns JSON response
- **THEN** parses into `TradingDecision` with action, confidence, entry_price, position_size_pct, stop_loss, take_profit, rationale, risks, time_horizon

#### Scenario: Validate decision confidence
- **WHEN** parsed confidence < 0.0 or > 1.0
- **THEN** clamps to [0.0, 1.0]

#### Scenario: Call timeout bounds the provider
- **WHEN** the provider exceeds the configured call timeout
- **THEN** the decision falls back to the rule-based path instead of blocking the tick

### Requirement: Trading agent provides rule-based decision making
The system SHALL implement `make_rule_based_decision(ctx: DecisionContext) -> TradingDecision` using deterministic rules.

#### Scenario: RSI oversold -> Buy
- **WHEN** RSI < 30 AND trend != Down AND sentiment != Negative
- **THEN** action = Buy, confidence = 0.7 + (30-RSI)/30 * 0.2

#### Scenario: RSI overbought -> Sell
- **WHEN** RSI > 70 AND trend != Up AND sentiment != Positive
- **THEN** action = Sell, confidence = 0.7 + (RSI-70)/30 * 0.2

#### Scenario: Trend + sentiment alignment -> directional trade
- **WHEN** trend = Up AND sentiment = Positive
- **THEN** action = Buy, confidence = 0.6 + trend_strength * 0.3

#### Scenario: Conflicting signals -> Hold
- **WHEN** trend = Up AND sentiment = Negative
- **THEN** action = Hold, confidence = 0.5

### Requirement: Trading agent manages decision memory
The system SHALL persist decisions and outcomes for few-shot prompting and calibration.

#### Scenario: Store decision record
- **WHEN** decision made
- **THEN** creates `DecisionRecord` with ticker, action, conviction, entry_price, exit_price, pnl, provider, success

#### Scenario: Retrieve few-shot examples
- **WHEN** building LLM prompt
- **THEN** includes recent successful/failed decisions as examples

#### Scenario: Memory bounded by max_records
- **WHEN** records exceed `max_records`
- **THEN** removes oldest records (FIFO)

### Requirement: Trading decision captures full trade specification
The system SHALL define `TradingDecision` with all fields needed for execution.

#### Scenario: Decision includes risk parameters
- **WHEN** decision created
- **THEN** includes stop_loss, take_profit, position_size_pct

#### Scenario: Decision includes rationale for audit
- **WHEN** decision created
- **THEN** rationale string explains reasoning, risks vector lists identified risks

#### Scenario: Decision includes time horizon
- **WHEN** decision created
- **THEN** time_horizon enum (Intraday, Swing, Position) guides holding period

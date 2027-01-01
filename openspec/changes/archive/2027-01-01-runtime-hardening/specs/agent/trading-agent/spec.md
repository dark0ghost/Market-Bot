# Spec Delta

## MODIFIED Requirements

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

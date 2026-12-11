# supervisor-agent Specification

## Purpose

Implements the supervisor agent that combines analyst proposals with risk validation into a final validated decision, overriding actions when risk thresholds are exceeded.

## Requirements

### Requirement: Supervisor agent orchestrates analyst and risk agents
The system SHALL compose `AnalystAgent` and `RiskAgent` into a sequential validation pipeline.

#### Scenario: Analysis flows to risk assessment
- **WHEN** supervisor runs
- **THEN** calls `AnalystAgent.analyze(ctx)` to get proposal, then `RiskAgent.assess(proposal, ctx)` to get risk assessment

#### Scenario: Final decision combines both outputs
- **WHEN** both agents complete
- **THEN** produces final decision including proposal details and risk assessment

### Requirement: Supervisor agent overrides high-risk actions
The system SHALL override proposal action to Hold when risk score exceeds threshold.

#### Scenario: Risk score above threshold -> Hold
- **WHEN** risk_assessment.score > configured max_risk_score
- **THEN** final action overridden to Hold regardless of analyst proposal

#### Scenario: Risk score within threshold -> proposal stands
- **WHEN** risk_assessment.score <= max_risk_score
- **THEN** final action equals analyst proposal action

#### Scenario: Override reason recorded
- **WHEN** action overridden
- **THEN** decision rationale notes the risk override and its cause

### Requirement: Supervisor agent validates execution feasibility
The system SHALL verify the proposal is executable given current portfolio state.

#### Scenario: Buy rejected without sufficient balance
- **WHEN** proposal is Buy and required capital > available balance
- **THEN** action overridden to Hold

#### Scenario: Sell rejected without position
- **WHEN** proposal is Sell and no position exists
- **THEN** action overridden to Hold

#### Scenario: Quantity clamped to available lots
- **WHEN** proposal quantity exceeds available position (for Sell)
- **THEN** quantity clamped to available amount

### Requirement: Supervisor agent applies calibration adjustments
The system SHALL use `PredictionTracker` calibration to adjust confidence scores.

#### Scenario: Overconfident provider calibrated down
- **WHEN** provider historically overconfident (ECE indicates bias)
- **THEN** confidence adjusted via Platt scaling before final decision

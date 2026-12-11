# risk-agent Specification

## Purpose

Implements the risk validation agent that assesses trading proposals against exposure limits, market regime, volatility, and historical performance before execution.

## Requirements

### Requirement: Risk agent assesses proposal risk score
The system SHALL implement `assess(proposal, ctx) -> RiskAssessment` producing a normalized risk score.

#### Scenario: Risk score bounded
- **WHEN** assessment computed
- **THEN** risk score in range [0.0, 1.0]

#### Scenario: Assessment includes component breakdown
- **WHEN** risk assessment returned
- **THEN** includes per-check results: exposure, regime, volatility, win-rate, position limits

### Requirement: Risk agent enforces max loss limits
The system SHALL validate against configured max_loss_pct and drawdown limits.

#### Scenario: Excessive loss potential rejected
- **WHEN** proposed position's potential loss > max_loss_pct of portfolio
- **THEN** risk score elevated; recommendation = Reject

#### Scenario: Current drawdown near limit
- **WHEN** account drawdown approaches max threshold
- **THEN** risk score elevated proportionally

### Requirement: Risk agent enforces position sizing
The system SHALL validate position size relative to available balance.

#### Scenario: Oversized position rejected
- **WHEN** position_size_pct exceeds instrument max_position_pct
- **THEN** risk assessment flags violation, recommends size reduction

#### Scenario: Balance reserve respected
- **WHEN** trade would reduce balance below min_balance_reserve
- **THEN** risk assessment rejects the trade

### Requirement: Risk agent applies market regime awareness
The system SHALL incorporate detected `MarketRegime` into risk scoring.

#### Scenario: Volatile regime increases risk score
- **WHEN** regime = Volatile (high ATR/ stddev)
- **THEN** risk score elevated for all proposals

#### Scenario: Regime metadata included
- **WHEN** assessment returned
- **THEN** includes detected regime and its measurement basis

### Requirement: Risk agent uses RSI-based volatility assessment
The system SHALL use RSI extremes as a volatility/risk signal.

#### Scenario: RSI extreme elevates risk
- **WHEN** RSI < 20 or > 80 (exhaustion territory)
- **THEN** risk score elevated for mean-reversion entries

### Requirement: Risk agent weights by historical win rate
The system SHALL use `DecisionMemory` win-rate statistics per provider/ticker.

#### Scenario: Low win rate elevates risk
- **WHEN** provider's recent win rate < 40% over sufficient sample
- **THEN** risk score elevated

#### Scenario: High win rate reduces risk
- **WHEN** provider's recent win rate > 60% over sufficient sample
- **THEN** risk score reduced (within bounds)

#### Scenario: Insufficient sample = neutral
- **WHEN** fewer than minimum records
- **THEN** win-rate component is neutral (no adjustment)

### Requirement: Risk agent enforces open positions limit
The system SHALL count open positions against max_open_positions.

#### Scenario: New position at limit rejected
- **WHEN** open positions count >= max_open_positions and proposal opens new position
- **THEN** risk assessment rejects

#### Scenario: Closing position exempt
- **WHEN** proposal closes existing position
- **THEN** positions limit check passes regardless of count

### Requirement: Risk agent never blocks exit positions unconditionally
The system SHALL allow risk-reducing actions (Sell with existing long) to pass with lower scrutiny than risk-increasing actions.

#### Scenario: Closing long treated leniently
- **WHEN** proposal is Sell and long position exists
- **THEN** exposure checks pass even if balance reserve tight

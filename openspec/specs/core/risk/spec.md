# risk Specification

## Purpose

Defines risk management configuration and validation rules that protect trading capital across all strategies and brokers.

## Requirements

### Requirement: Risk management config defines trading limits
The system SHALL define `RiskManagementConfig` with max_loss_pct, take_profit_pct, stop_loss_pct, max_open_positions, and min_balance_reserve.

#### Scenario: Stop loss and take profit as percentages
- **WHEN** `RiskManagementConfig` has `stop_loss_pct = 3.0` and `take_profit_pct = 10.0`
- **THEN** `sl_tp_fractions()` returns `(0.03, 0.10)`

#### Scenario: Max loss percent validated
- **WHEN** config validation runs with `max_loss_pct = 500.0`
- **THEN** validation fails (must be within (0, 100))

#### Scenario: Min balance reserve non-negative
- **WHEN** config validation runs with `min_balance_reserve = -1000.0`
- **THEN** validation fails

### Requirement: Risk validation prevents oversized positions
The system SHALL enforce position sizing limits relative to available balance.

#### Scenario: Position size fraction validated
- **WHEN** instrument config has `max_position_pct = 15.0` (percent instead of fraction)
- **THEN** validation fails with error about fraction vs percent

#### Scenario: Valid position size fraction accepted
- **WHEN** instrument config has `max_position_pct = 0.15` (15% as fraction)
- **THEN** validation passes

### Requirement: Market regime awareness affects risk
The system SHALL define `MarketRegime` enum (Volatile, Trending, Ranging, Quiet) that influences position sizing and confidence thresholds.

#### Scenario: Volatile regime reduces position size
- **WHEN** market regime is Volatile
- **THEN** risk agent applies additional position size reduction

#### Scenario: Quiet regime allows normal sizing
- **WHEN** market regime is Quiet
- **THEN** risk agent uses standard position sizing

### Requirement: Open positions limit enforced
The system SHALL track and enforce `max_open_positions` across all instruments per account.

#### Scenario: New order rejected when at limit
- **WHEN** account has `max_open_positions = 5` and 5 open positions exist
- **THEN** risk agent rejects new Buy signals

#### Scenario: Sell order allowed at limit
- **WHEN** account is at max open positions
- **THEN** Sell orders for existing positions are allowed

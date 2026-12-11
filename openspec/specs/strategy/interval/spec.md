# interval Specification

## Purpose

Implements an interval-based trading strategy that executes trades at fixed time intervals regardless of market conditions, suitable for dollar-cost averaging or scheduled rebalancing.

## Requirements

### Requirement: Interval strategy configures schedule and action
The system SHALL accept `IntervalConfig` with interval_seconds, action (Buy/Sell), instrument, quantity, and order_type.

#### Scenario: Execute trade at interval
- **WHEN** `interval_seconds = 3600` (1 hour)
- **THEN** strategy places order every hour at the configured time

#### Scenario: Configurable order type
- **WHEN** order_type = Market
- **THEN** places market order at each interval

#### Scenario: Configurable quantity
- **WHEN** quantity = 10 lots
- **THEN** each interval order is for 10 lots

### Requirement: Interval strategy tracks execution times
The system SHALL record last execution time and calculate next execution.

#### Scenario: Next execution calculated from interval
- **WHEN** last execution at T, interval = 3600s
- **THEN** next execution at T + 3600s

#### Scenario: Handles clock drift
- **WHEN** system clock adjusts
- **THEN** strategy uses monotonic time for interval calculation

### Requirement: Interval strategy integrates with trading calendar
The system SHALL respect market hours and trading sessions.

#### Scenario: Skip non-trading hours
- **WHEN** interval triggers during market close
- **THEN** defers execution to next trading session open

#### Scenario: Execute at session open
- **WHEN** interval missed due to market close
- **THEN** executes at market open

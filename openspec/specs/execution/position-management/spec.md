# position-management Specification

## Purpose

Defines position tracking and order execution: converting signals into broker orders, tracking fills, managing open positions, and applying stop-loss/take-profit exits.

## Requirements

### Requirement: Signals converted to broker orders
The system SHALL translate `Signal` into `OrderRequest` and submit via broker.

#### Scenario: Buy signal becomes buy order
- **WHEN** execution receives Buy signal with quantity
- **THEN** submits OrderRequest(action=Buy, quantity, order_type per signal) to broker

#### Scenario: Quantity computed from position sizing
- **WHEN** signal has position_size_pct and current price
- **THEN** lots computed = (balance * position_size_pct) / price / lot_size, floored, minimum 1 if affordable

#### Scenario: Insufficient funds skips execution
- **WHEN** computed cost exceeds available balance
- **THEN** order skipped, reason logged

### Requirement: Position tracker maintains open positions
The system SHALL track open positions with entry context for exit management.

#### Scenario: Position recorded on fill
- **WHEN** buy order fills
- **THEN** tracker records instrument, entry price, quantity, timestamp, associated stop/target levels

#### Scenario: Position removed on close
- **WHEN** position fully closed (sell fill covers quantity)
- **THEN** tracker removes entry

#### Scenario: Partial close adjusts quantity
- **WHEN** sell fills partially
- **THEN** position quantity reduced, entry context preserved

### Requirement: Stop-loss and take-profit exits enforced
The system SHALL monitor open positions and execute exits at configured levels.

#### Scenario: Stop-loss triggers sell
- **WHEN** price <= entry_price * (1 - stop_loss_pct)
- **THEN** sell order placed for full position quantity

#### Scenario: Take-profit triggers sell
- **WHEN** price >= entry_price * (1 + take_profit_pct)
- **THEN** sell order placed for full position quantity

#### Scenario: Levels sourced from decision or risk config
- **WHEN** signal carries explicit stop_loss/take_profit
- **THEN** those levels used; otherwise RiskManagementConfig percentages applied

### Requirement: Execution results reported
The system SHALL produce `OrderResult` capturing execution outcome.

#### Scenario: Result carries fill details
- **WHEN** order completes
- **THEN** OrderResult includes order id, status, filled quantity, average price, commission

#### Scenario: Failed execution reported not thrown
- **WHEN** broker rejects order or errors
- **THEN** result carries failure status and reason; trading loop continues

### Requirement: Duplicate execution prevented
The system SHALL prevent double-execution of the same signal/instrument state.

#### Scenario: No duplicate buy while position open
- **WHEN** Buy signal arrives for instrument with open long position
- **THEN** execution skips or limits per configured behavior (no unbounded stacking)

#### Scenario: Sell without position skipped
- **WHEN** Sell signal arrives with no position
- **THEN** execution skipped, logged

### Requirement: Execution respects order lifecycle
The system SHALL handle orders through their full lifecycle states.

#### Scenario: Pending orders tracked until terminal state
- **WHEN** order accepted (status New/PartiallyFilled)
- **THEN** tracker polls/watches until Filled, Cancelled, or Rejected

#### Scenario: Stale pending orders cancellable
- **WHEN** order remains non-terminal beyond configured timeout
- **THEN** execution cancels it and reports result

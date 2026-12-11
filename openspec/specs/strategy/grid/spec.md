# grid Specification

## Purpose

Implements a grid trading strategy that places buy and sell orders at fixed price intervals around a center price, profiting from range-bound markets.

## Requirements

### Requirement: Grid strategy configures price range and levels
The system SHALL accept `GridConfig` with lower_price, upper_price, grid_levels, grid_ratio, lot_size, and order_type.

#### Scenario: Calculate grid levels
- **WHEN** `calculate_grid_levels()` is called with 10 levels, range 100-200, ratio 0.5
- **THEN** creates 5 buy levels (100-150) and 5 sell levels (150-200) with equal spacing

#### Scenario: Grid ratio determines buy/sell split
- **WHEN** grid_ratio = 0.3 with 10 levels
- **THEN** 3 buy levels, 7 sell levels

#### Scenario: Level price calculation
- **WHEN** step = (upper - lower) / (levels - 1)
- **THEN** each level price = lower + step * index

### Requirement: Grid strategy places initial orders
The system SHALL place limit orders at all grid levels on startup.

#### Scenario: Place buy orders below current price
- **WHEN** grid starts and current_price = 150
- **THEN** places buy orders at levels <= 150

#### Scenario: Place sell orders above current price
- **WHEN** grid starts and current_price = 150
- **THEN** places sell orders at levels >= 150

#### Scenario: Track active and filled orders
- **WHEN** orders placed
- **THEN** `GridState` tracks active_orders and filled_orders indices

### Requirement: Grid strategy rebalances on fills
The system SHALL replace filled orders with opposite-side orders at adjacent levels.

#### Scenario: Buy fill triggers sell order
- **WHEN** buy order at level 3 fills
- **THEN** places sell order at level 4 (one step up)

#### Scenario: Sell fill triggers buy order
- **WHEN** sell order at level 6 fills
- **THEN** places buy order at level 5 (one step down)

#### Scenario: Rebalance maintains grid structure
- **WHEN** rebalance completes
- **THEN** active orders cover adjacent levels to filled ones

### Requirement: Grid strategy handles price drift
The system SHALL recenter grid when price moves outside configured range.

#### Scenario: Price exceeds upper bound
- **WHEN** current_price > upper_price
- **THEN** shifts grid up: cancels all, recalculates levels, replaces orders

#### Scenario: Price below lower bound
- **WHEN** current_price < lower_price
- **THEN** shifts grid down similarly

### Requirement: Grid bot manages multiple grids
The system SHALL support running multiple grid strategies on different instruments.

#### Scenario: Independent grid per instrument
- **WHEN** `GridBot` manages multiple `GridStrategy` instances
- **THEN** each maintains separate `GridState`, orders, and rebalancing

### Requirement: Grid strategy integrates with broker
The system SHALL use broker-agnostic `Broker` trait for all operations.

#### Scenario: Uses broker place_order
- **WHEN** placing grid orders
- **THEN** calls `broker.place_order()` with `OrderRequest`

#### Scenario: Uses broker cancel_order
- **WHEN** recentering or rebalancing
- **THEN** calls `broker.cancel_order()` for stale orders

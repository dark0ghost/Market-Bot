# orders Specification

## Purpose

Defines order management types including order requests, responses, types, actions, and status for unified execution across brokers.

## Requirements

### Requirement: Order request captures all execution parameters
The system SHALL define `OrderRequest` with instrument, action, order_type, quantity, optional price, account_id, and client_order_id.

#### Scenario: Limit order requires price
- **WHEN** `OrderRequest` has `order_type = Limit`
- **THEN** `price` field MUST be `Some(f64)`

#### Scenario: Market order omits price
- **WHEN** `OrderRequest` has `order_type = Market`
- **THEN** `price` field is `None`

#### Scenario: Client order ID enables idempotency
- **WHEN** `OrderRequest` includes `client_order_id`
- **THEN** broker uses it for duplicate detection

### Requirement: Order response tracks execution state
The system SHALL define `OrderResponse` with order_id, client_order_id, status, filled_quantity, average_fill_price, commission, and timestamp.

#### Scenario: Filled order has fill details
- **WHEN** `OrderResponse` has `status = Filled`
- **THEN** filled_quantity == quantity and average_fill_price is set

#### Scenario: Partially filled order tracks progress
- **WHEN** `OrderResponse` has `status = PartiallyFilled`
- **THEN** filled_quantity > 0 and < quantity

#### Scenario: Rejected order has no fills
- **WHEN** `OrderResponse` has `status = Rejected`
- **THEN** filled_quantity == 0 and average_fill_price is None

### Requirement: Order action defines buy/sell direction
The system SHALL define `OrderAction` enum with Buy and Sell variants.

#### Scenario: Action serializes and round-trips
- **WHEN** `OrderAction::Buy` is serialized to JSON and deserialized
- **THEN** the value round-trips to `OrderAction::Buy`

#### Scenario: Both directions available
- **WHEN** matching on `OrderAction`
- **THEN** exactly Buy and Sell variants exist (no Unknown; unparseable directions are handled at broker mapping layer)

### Requirement: Order type defines execution style
The system SHALL define `OrderType` enum with Market, Limit, Stop, StopLimit variants.

#### Scenario: Execution semantics per type
- **WHEN** `OrderType` is Market
- **THEN** the order executes at best available price without a price bound

#### Scenario: Limit carries price bound
- **WHEN** `OrderType` is Limit
- **THEN** the order executes only at the bound price or better

### Requirement: Order status covers exchange lifecycle
The system SHALL define `OrderStatus` enum with New, PartiallyFilled, Filled, Cancelled, Rejected, Pending variants.

#### Scenario: Lifecycle progresses forward
- **WHEN** an order is accepted, partially fills, then completes
- **THEN** statuses progress New -> PartiallyFilled -> Filled without skipping Rejected/Cancelled

#### Scenario: Terminal states identifiable
- **WHEN** status is Filled, Cancelled, or Rejected
- **THEN** the order requires no further watching (terminal)

### Requirement: Stop order request defines trigger conditions
The system SHALL define `StopOrderRequest` with instrument, action, stop_price, quantity, stop_type (StopLoss, TakeProfit), and account_id.

#### Scenario: Stop-loss request carries trigger price
- **WHEN** `StopOrderRequest` created with stop_type = StopLoss and stop_price P
- **THEN** broker activates the order when market price falls to P or below

#### Scenario: Take-profit request carries trigger price
- **WHEN** `StopOrderRequest` created with stop_type = TakeProfit and stop_price P
- **THEN** broker activates the order when market price rises to P or above

# Spec Delta

## MODIFIED Requirements

### Requirement: Dashboard serves orders
The system SHALL expose order information.

#### Scenario: Active orders listed
- **WHEN** GET `/api/orders` called
- **THEN** responds with a flat JSON array of active orders: source label
  `broker/account_id`, order_id, client_order_id, instrument, side, quantity,
  filled quantity, price, status, created_at

#### Scenario: Broker failure degrades gracefully
- **WHEN** one broker fails to answer while others succeed
- **THEN** the orders of the answering brokers are returned and the failure is
  reported in an `unavailable` list instead of failing the whole request

#### Scenario: Store enabled serves journaled history
- **WHEN** the store is enabled and GET `/api/orders` is called
- **THEN** the journaled order history is served from the store (recent 200 records)
  instead of polling brokers, falling back to the broker aggregation when the store
  read fails

## ADDED Requirements

### Requirement: Dashboard serves the equity curve
The system SHALL expose the persisted equity curve under `/api/equity` when the store
is enabled.

#### Scenario: Equity curve returned from the store
- **WHEN** GET `/api/equity` is called with the store enabled
- **THEN** the persisted equity snapshots (timestamp, value per account) are returned
  as a JSON array

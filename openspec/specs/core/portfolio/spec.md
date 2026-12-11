# portfolio Specification

## Purpose

Defines portfolio management types including positions, portfolio view, and balance tracking for multi-broker support.

## Requirements

### Requirement: Position view captures holding details
The system SHALL define `PositionView` with instrument, quantity, average price, current price, PnL, PnL percentage, and total value.

#### Scenario: Position PnL calculated correctly
- **WHEN** a position has quantity > 0, average_price, and current_price
- **THEN** pnl = (current_price - average_price) * quantity
- **AND** pnl_pct = (current_price - average_price) / average_price * 100

#### Scenario: Zero quantity positions excluded
- **WHEN** `broker.position(instrument)` is called for a closed position
- **THEN** returns `None` (default implementation filters quantity == 0)

### Requirement: Portfolio view aggregates all positions
The system SHALL define `PortfolioView` with account_id, total_balance, available_balance, positions vector, total_pnl, and total_value.

#### Scenario: Portfolio total value includes cash and positions
- **WHEN** portfolio is retrieved
- **THEN** total_value = available_balance + sum(position.total_value for all positions)

#### Scenario: Portfolio PnL sums position PnLs
- **WHEN** portfolio is retrieved
- **THEN** total_pnl = sum(position.pnl for all positions)

### Requirement: Broker kind enumeration covers supported brokers
The system SHALL define `BrokerKind` enum with variants for Tinkoff, Mock, Finam, Alor, Binance, ByBit, InteractiveBrokers, and Other(String).

#### Scenario: Broker kind string representation
- **WHEN** `BrokerKind::Tinkoff.as_str()` is called
- **THEN** returns "tinkoff"

#### Scenario: Custom broker kind supported
- **WHEN** `BrokerKind::Other("custom".into()).as_str()` is called
- **THEN** returns "custom"

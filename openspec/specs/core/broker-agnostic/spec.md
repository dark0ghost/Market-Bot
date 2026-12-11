# broker-agnostic Specification

## Purpose

Defines broker-agnostic types and traits that enable multi-broker support. The system MUST interact with different brokers (Tinkoff, Finam, Mock) through a unified interface without broker-specific logic leaking into strategies or agents.

## Requirements

### Requirement: Broker trait provides unified market data access
The system SHALL provide a `Broker` trait that abstracts market data retrieval across all supported brokers.

#### Scenario: Get historical candles
- **WHEN** a strategy calls `broker.candles(instrument, interval, days)`
- **THEN** the broker returns a vector of `Candle` structs with OHLCV data for the requested instrument, interval, and time window

#### Scenario: Get last price
- **WHEN** a strategy calls `broker.last_price(instrument)`
- **THEN** the broker returns the current market price as a f64

#### Scenario: Get order book
- **WHEN** a strategy calls `broker.order_book(instrument, depth)`
- **THEN** the broker returns an `OrderBook` with bids and asks up to the requested depth

#### Scenario: Get liquidity info
- **WHEN** a strategy calls `broker.liquidity(instrument, depth)`
- **THEN** the broker returns a `LiquidityInfo` with bid/ask volumes, ratio, and spread

### Requirement: Broker trait provides unified order management
The system SHALL provide order placement, cancellation, and status查询 through the `Broker` trait.

#### Scenario: Place limit order
- **WHEN** a strategy calls `broker.place_order(request)` with `OrderType::Limit` and a price
- **THEN** the broker submits a limit order and returns an `OrderResponse` with order ID and status

#### Scenario: Place market order
- **WHEN** a strategy calls `broker.place_order(request)` with `OrderType::Market` and no price
- **THEN** the broker submits a market order and returns an `OrderResponse`

#### Scenario: Place stop order
- **WHEN** a strategy calls `broker.place_stop_order(request)` with stop-loss or take-profit parameters
- **THEN** the broker submits a broker-side stop order and returns an `OrderResponse`

#### Scenario: Cancel order
- **WHEN** a strategy calls `broker.cancel_order(order_id)`
- **THEN** the broker cancels the order and returns Ok(())

#### Scenario: Get order status
- **WHEN** a strategy calls `broker.get_order_status(order_id)`
- **THEN** the broker returns the current `OrderStatus`

#### Scenario: Get active orders
- **WHEN** a strategy calls `broker.get_orders(Some(instrument))` or `None`
- **THEN** the broker returns a vector of `OrderResponse` for matching orders

### Requirement: Broker trait provides unified portfolio access
The system SHALL provide portfolio and balance查询 through the `Broker` trait.

#### Scenario: Get portfolio
- **WHEN** a strategy calls `broker.portfolio()`
- **THEN** the broker returns a `PortfolioView` with positions, cash, PnL, and total value

#### Scenario: Get balance
- **WHEN** a strategy calls `broker.balance()`
- **THEN** the broker returns available cash as f64

#### Scenario: Get single position
- **WHEN** a strategy calls `broker.position(instrument)` with a bare ticker
- **THEN** the broker returns `Some(PositionView)` if position exists, `None` otherwise

### Requirement: Broker identifies itself and its kind
The system SHALL require each broker implementation to provide a name and kind.

#### Scenario: Get broker name
- **WHEN** code calls `broker.name()`
- **THEN** returns a unique string identifier for the broker instance

#### Scenario: Get broker kind
- **WHEN** code calls `broker.broker_kind()`
- **THEN** returns a `BrokerKind` enum variant (Tinkoff, Mock, Finam, Other)

### Requirement: Broker provides account identification
The system SHALL require each broker to expose its account ID.

#### Scenario: Get account ID
- **WHEN** code calls `broker.account_id()`
- **THEN** returns the broker's account identifier string

### Requirement: Core types support serialization
The system SHALL ensure all core types implement `Serialize` and `Deserialize` for JSON persistence and API transport.

#### Scenario: Candle serializes to JSON
- **WHEN** a `Candle` is serialized to JSON
- **THEN** it contains open, high, low, close, volume, time, and ticker fields

#### Scenario: OrderBook serializes to JSON
- **WHEN** an `OrderBook` is serialized to JSON
- **THEN** it contains figi, bids, asks, and timestamp fields

#### Scenario: OrderRequest serializes to JSON
- **WHEN** an `OrderRequest` is serialized to JSON
- **THEN** it contains instrument, action, order_type, quantity, price, account_id, and client_order_id fields

### Requirement: Candle intervals support standard timeframes
The system SHALL define `CandleInterval` enum with standard trading intervals.

#### Scenario: Parse interval from string
- **WHEN** `CandleInterval::parse("5m")` is called
- **THEN** returns `Some(CandleInterval::Min5)`

#### Scenario: Parse month interval distinct from minute
- **WHEN** `CandleInterval::parse("1M")` is called
- **THEN** returns `Some(CandleInterval::Month1)` not `Min1`

#### Scenario: Calculate days for bars
- **WHEN** `CandleInterval::Min5.days_for_bars(100)` is called
- **THEN** returns a value <= 5 (intraday bars fit in fewer calendar days)

### Requirement: Order status covers all exchange states
The system SHALL define `OrderStatus` enum covering all possible order states.

#### Scenario: Map exchange status to enum
- **WHEN** an exchange returns "FILLED", "PARTIALLY_FILLED", "REJECTED", "CANCELLED", "NEW"
- **THEN** the broker maps these to corresponding `OrderStatus` variants

### Requirement: Bare ticker normalization works across brokers
The system SHALL provide `bare_ticker()` function that normalizes instrument identifiers.

#### Scenario: Normalize Finam symbol
- **WHEN** `bare_ticker("SBER@MISX")` is called
- **THEN** returns "SBER"

#### Scenario: Normalize Tinkoff FIGI
- **WHEN** `bare_ticker("BBG004730N88")` is called
- **THEN** returns "BBG004730N88" (unchanged, already bare)

#### Scenario: Preserve tickers with underscores
- **WHEN** `bare_ticker("A_B")` is called
- **THEN** returns "A_B" (not treated as MIC suffix)

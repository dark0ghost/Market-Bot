# market-data Specification

## Purpose

Defines market data types and structures for candles, order books, liquidity information, and signals that flow through the trading system.

## Requirements

### Requirement: Candle structure captures OHLCV data
The system SHALL define a `Candle` struct with open, high, low, close, volume, timestamp, and ticker fields.

#### Scenario: Candle creation from broker data
- **WHEN** a broker returns raw candle data
- **THEN** the system creates a `Candle` with all OHLCV fields populated and correct timestamp

#### Scenario: Candle serialization preserves precision
- **WHEN** a `Candle` is serialized to JSON and deserialized
- **THEN** all price and volume values match within floating-point precision

### Requirement: Order book captures market depth
The system SHALL define `OrderBook` with figi, bids, asks (vectors of `OrderBookLevel`), and timestamp.

#### Scenario: Order book level has price and volume
- **WHEN** an `OrderBookLevel` is created
- **THEN** it contains price (f64) and volume (f64) fields

#### Scenario: Order book bids sorted descending, asks ascending
- **WHEN** an `OrderBook` is constructed from broker data
- **THEN** bids are sorted highest price first, asks lowest price first

### Requirement: Liquidity info derived from order book
The system SHALL define `LiquidityInfo` with total bid/ask volume, bid-ask ratio, and spread.

#### Scenario: Calculate liquidity from order book
- **WHEN** `broker.liquidity(instrument, depth)` is called
- **THEN** the default implementation computes totals from order book levels and returns `LiquidityInfo`

#### Scenario: Spread is non-negative
- **WHEN** liquidity is calculated
- **THEN** spread = best_ask - best_bid >= 0

### Requirement: Signal structure carries trading signals
The system SHALL define `Signal` with ticker, timestamp, action, confidence, price, source, and metadata.

#### Scenario: Signal confidence bounded
- **WHEN** a `Signal` is created
- **THEN** confidence is in range [0.0, 1.0]

#### Scenario: Signal source identifies origin
- **WHEN** a strategy produces a signal
- **THEN** source field identifies the strategy ("grid", "ai", "momentum", etc.)

#### Scenario: Signal metadata extensible
- **WHEN** additional context is needed
- **THEN** metadata HashMap allows arbitrary key-value pairs

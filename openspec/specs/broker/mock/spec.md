# mock Specification

## Purpose

Provides a mock broker implementation for testing, backtesting, and development without requiring real API credentials or network access.

## Requirements

### Requirement: Mock broker simulates market data
The system SHALL provide configurable mock market data for testing.

#### Scenario: Return predefined candles
- **WHEN** `candles()` is called
- **THEN** returns pre-configured candle data for the instrument

#### Scenario: Return fixed last price
- **WHEN** `last_price()` is called
- **THEN** returns configured price for the instrument

#### Scenario: Return synthetic order book
- **WHEN** `order_book()` is called
- **THEN** generates bids/asks around configured price with configurable spread

### Requirement: Mock broker simulates order execution
The system SHALL simulate order placement and fill behavior.

#### Scenario: Market orders fill immediately
- **WHEN** `place_order()` with Market type
- **THEN** returns `OrderResponse` with status Filled at current price

#### Scenario: Limit orders fill when price reached
- **WHEN** `place_order()` with Limit type and price
- **THEN** stores order; fills when mock price crosses limit price

#### Scenario: Stop orders trigger at stop price
- **WHEN** `place_stop_order()` with stop_loss/take_profit
- **THEN** monitors price and fills when stop condition met

### Requirement: Mock broker tracks virtual portfolio
The system SHALL maintain a virtual portfolio with positions and cash.

#### Scenario: Portfolio updates on fills
- **WHEN** order fills
- **THEN** portfolio positions and cash are updated

#### Scenario: Balance reflects available cash
- **WHEN** `balance()` is called
- **THEN** returns virtual cash balance

#### Scenario: Position tracking
- **WHEN** `position(ticker)` is called
- **THEN** returns virtual position with correct PnL

### Requirement: Mock broker supports scenario configuration
The system SHALL allow configuring market scenarios for testing.

#### Scenario: Configure price series
- **WHEN** test sets price series
- **THEN** subsequent market data calls return next price in series

#### Scenario: Configure fill behavior
- **WHEN** test sets fill mode (immediate, delayed, partial)
- **THEN** order execution follows configured behavior

#### Scenario: Configure error injection
- **WHEN** test sets error rate or specific errors
- **THEN** broker methods return configured errors for resilience testing

### Requirement: Mock broker is deterministic
The system SHALL produce repeatable results for given inputs and configuration.

#### Scenario: Same seed produces same results
- **WHEN** mock broker initialized with same seed
- **THEN** all random behaviors (spreads, fills) are identical

### Requirement: Mock broker supports fast-forward time
The system SHALL allow advancing virtual time for backtesting.

#### Scenario: Time advancement affects data
- **WHEN** virtual time advanced by N days
- **THEN** candle queries return data for new time window

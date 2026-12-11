# tinkoff Specification

## Purpose

Implements the `Broker` trait for Tinkoff Invest API, providing sandbox and production trading on Moscow Exchange (MOEX).

## Requirements

### Requirement: Tinkoff broker authenticates with API token
The system SHALL authenticate all Tinkoff API requests using a Bearer token.

#### Scenario: Sandbox account uses sandbox token
- **WHEN** `TinkoffBroker` is created with sandbox=true and sandbox_token
- **THEN** all requests use sandbox token and sandbox endpoints

#### Scenario: Production account uses production token
- **WHEN** `TinkoffBroker` is created with sandbox=false and production token
- **THEN** all requests use production token and production endpoints

### Requirement: Tinkoff broker provides market data
The system SHALL implement `candles`, `last_price`, and `order_book` using Tinkoff Market Data API.

#### Scenario: Get candles for MOEX instrument
- **WHEN** `candles(figi, interval, days)` is called
- **THEN** returns candles converted to broker-agnostic `Candle` format

#### Scenario: Get last price
- **WHEN** `last_price(figi)` is called
- **THEN** returns current price from Tinkoff last price stream

#### Scenario: Get order book
- **WHEN** `order_book(figi, depth)` is called
- **THEN** returns order book with bids/asks up to depth

### Requirement: Tinkoff broker manages orders
The system SHALL implement order placement, cancellation, and status using Tinkoff Orders API.

#### Scenario: Place limit order
- **WHEN** `place_order` with Limit type and price
- **THEN** submits order via PostOrder API and returns `OrderResponse`

#### Scenario: Place market order
- **WHEN** `place_order` with Market type
- **THEN** submits market order via PostOrder API

#### Scenario: Place stop order
- **WHEN** `place_stop_order` with stop_loss or take_profit
- **THEN** submits broker-side stop order via PostStopOrder API

#### Scenario: Cancel order
- **WHEN** `cancel_order(order_id)` is called
- **THEN** cancels order via CancelOrder API

#### Scenario: Get order status
- **WHEN** `get_order_status(order_id)` is called
- **THEN** returns status from GetOrderState API

### Requirement: Tinkoff broker provides portfolio data
The system SHALL implement `portfolio`, `balance`, and `position` using Tinkoff Portfolio API.

#### Scenario: Get portfolio
- **WHEN** `portfolio()` is called
- **THEN** returns `PortfolioView` with positions, cash, PnL

#### Scenario: Get balance
- **WHEN** `balance()` is called
- **THEN** returns available cash from portfolio

#### Scenario: Get position
- **WHEN** `position(ticker)` is called
- **THEN** returns `PositionView` for matching instrument

### Requirement: Tinkoff broker handles sandbox operations
The system SHALL support sandbox account creation and funding.

#### Scenario: Open sandbox account
- **WHEN** sandbox mode with no account_id
- **THEN** auto-creates sandbox account via OpenSandboxAccount API

#### Scenario: Fund sandbox account
- **WHEN** sandbox account created
- **THEN** deposits configured amount via SandboxPayIn API

### Requirement: Tinkoff broker maps exchange statuses
The system SHALL correctly map Tinkoff order/execution statuses to broker-agnostic enums.

#### Scenario: Map order direction
- **WHEN** Tinkoff order direction is Buy
- **THEN** maps to `OrderAction::Buy`

#### Scenario: Map execution status
- **WHEN** Tinkoff status is Fill
- **THEN** maps to `OrderStatus::Filled`

### Requirement: Tinkoff broker handles rate limits
The system SHALL respect Tinkoff API rate limits with automatic retry.

#### Scenario: Retry on rate limit
- **WHEN** API returns 429
- **THEN** retries with exponential backoff (250ms, 500ms, 1s) up to 3 times

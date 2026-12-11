# finam Specification

## Purpose

Implements the `Broker` trait for Finam Trade API, providing trading on Moscow Exchange (MOEX) via Finam's REST API.

## Requirements

### Requirement: Finam broker authenticates with API secret
The system SHALL authenticate using Finam's secret key to obtain a JWT token.

#### Scenario: Obtain auth token
- **WHEN** `FinamBroker` is created with secret key
- **THEN** calls `/auth` endpoint to get JWT token for subsequent requests

#### Scenario: Token refresh on expiry
- **WHEN** API returns 401 Unauthorized
- **THEN** re-authenticates and retries request

### Requirement: Finam broker provides market data
The system SHALL implement market data methods using Finam REST API.

#### Scenario: Get candles
- **WHEN** `candles(symbol, interval, days)` is called
- **THEN** requests `/get_history` with symbol, interval, and date range, converts to `Candle` format

#### Scenario: Get last price
- **WHEN** `last_price(symbol)` is called
- **THEN** returns current price from market data

#### Scenario: Get order book
- **WHEN** `order_book(symbol, depth)` is called
- **THEN** requests `/order_book` and returns `OrderBook` with bids/asks

### Requirement: Finam broker manages orders
The system SHALL implement order operations using Finam Orders API.

#### Scenario: Place limit order
- **WHEN** `place_order` with Limit type
- **THEN** submits `/place_order` with price, quantity, symbol

#### Scenario: Place market order
- **WHEN** `place_order` with Market type
- **THEN** submits `/place_order` without price

#### Scenario: Place stop order
- **WHEN** `place_stop_order` with stop_loss or take_profit
- **THEN** submits broker-side stop order

#### Scenario: Cancel order
- **WHEN** `cancel_order(order_id)` is called
- **THEN** calls `/cancel_order`

#### Scenario: Get order status
- **WHEN** `get_order_status(order_id)` is called
- **THEN** queries `/get_order` and maps status

#### Scenario: Get active orders
- **WHEN** `get_orders(Some(symbol))` or `None` is called
- **THEN** queries `/orders` and filters by symbol if provided

### Requirement: Finam broker provides portfolio data
The system SHALL implement portfolio methods using Finam Portfolio API.

#### Scenario: Get portfolio
- **WHEN** `portfolio()` is called
- **THEN** queries `/portfolio` and converts to `PortfolioView`

#### Scenario: Get balance
- **WHEN** `balance()` is called
- **THEN** returns available cash from portfolio cash field

#### Scenario: Get position
- **WHEN** `position(ticker)` is called
- **THEN** finds matching position in portfolio

### Requirement: Finam broker handles symbol format
The system SHALL handle Finam's symbol format (e.g., "SBER@MISX").

#### Scenario: Normalize symbol for API
- **WHEN** internal bare ticker "SBER" used
- **THEN** converts to "SBER@MISX" for Finam API calls

#### Scenario: Extract bare ticker
- **WHEN** `bare_ticker("SBER@MISX")` is called
- **THEN** returns "SBER"

### Requirement: Finam broker handles rate limits
The system SHALL respect Finam's 200 requests/minute limit with retry logic.

#### Scenario: Retry on 429 with Retry-After
- **WHEN** API returns 429 with Retry-After header
- **THEN** waits specified seconds (capped at 10s) and retries up to 3 times

#### Scenario: Backoff on generic 429
- **WHEN** API returns 429 without Retry-After
- **THEN** uses exponential backoff (250ms, 500ms, 1s)

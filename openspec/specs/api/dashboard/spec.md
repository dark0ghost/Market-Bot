# dashboard Specification

## Purpose

Provides the Axum-based web dashboard API exposing bot state, portfolio, positions, orders, decisions, and strategy status for monitoring.

## Requirements

### Requirement: Dashboard serves bot status
The system SHALL expose an HTTP endpoint returning overall bot status.

#### Scenario: Status endpoint returns runtime state
- **WHEN** GET status route called
- **THEN** responds with JSON: running state, uptime, connected broker, active strategy, working mode

#### Scenario: Dashboard unavailable does not affect trading
- **WHEN** dashboard server errors or stops
- **THEN** trading loop continues unaffected

### Requirement: Dashboard serves portfolio and positions
The system SHALL expose current portfolio state.

#### Scenario: Portfolio endpoint returns portfolio view
- **WHEN** GET portfolio route called
- **THEN** responds with JSON portfolio: balance, positions with PnL, total value

#### Scenario: Position details available
- **WHEN** GET `/api/positions` called
- **THEN** responds with a flat JSON array; each entry carries the source label
  `broker/account_id` plus instrument, quantity, average price, current price, pnl,
  pnl_pct, and total value

#### Scenario: Broker failure degrades gracefully
- **WHEN** one broker fails to answer while others succeed
- **THEN** the positions of the answering brokers are returned and the failure is
  reported in an `unavailable` list instead of failing the whole request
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

### Requirement: Dashboard serves the equity curve
The system SHALL expose the persisted equity curve under `/api/equity` when the store
is enabled.

#### Scenario: Equity curve returned from the store
- **WHEN** GET `/api/equity` is called with the store enabled
- **THEN** the persisted equity snapshots (timestamp, value per account) are returned
  as a JSON array
### Requirement: Dashboard serves decisions and analysis
The system SHALL expose recent AI decisions for transparency.

#### Scenario: Decision history listed
- **WHEN** GET `/api/decisions` called with an optional `limit` query parameter
- **THEN** responds with the most recent decisions merged from all agent memories,
  newest first, capped at the limit (default 50): ticker, action, confidence,
  rationale, provider, timestamp

#### Scenario: Analysis details available
- **WHEN** GET `/api/analysis` called
- **THEN** responds with the latest per-ticker analysis snapshots: price, market
  regime, technical summary (trend, RSI, MACD, recommendation), news sentiment,
  fundamental rating, and the last decision with its rationale

#### Scenario: Analysis feed survives dashboard absence
- **WHEN** the dashboard is disabled or its endpoints are not polled
- **THEN** the trading loop keeps publishing analysis snapshots without awaiting
  or erroring on any consumer
### Requirement: Dashboard serves strategy status
The system SHALL expose strategy registry state.

#### Scenario: Strategy status listed
- **WHEN** GET strategies route called
- **THEN** responds with registered strategies, their kind, enabled state, and key metrics

### Requirement: Dashboard API returns JSON
The system SHALL serialize all responses as JSON with appropriate content type.

#### Scenario: Content-Type application/json
- **WHEN** any dashboard route called successfully
- **THEN** response has Content-Type: application/json

#### Scenario: Unknown route returns 404 JSON
- **WHEN** unknown path requested
- **THEN** 404 response returned with a JSON body
### Requirement: Dashboard binds only when configured
The system SHALL start the HTTP server only when dashboard config present.

#### Scenario: No config = no listener
- **WHEN** dashboard config absent
- **THEN** no port is opened

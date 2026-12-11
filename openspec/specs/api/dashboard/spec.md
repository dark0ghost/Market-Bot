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
- **WHEN** GET positions route called
- **THEN** responds with per-position details (instrument, quantity, avg price, current price, pnl)

### Requirement: Dashboard serves orders
The system SHALL expose order information.

#### Scenario: Active orders listed
- **WHEN** GET orders route called
- **THEN** responds with JSON list of active orders (id, instrument, side, status, filled qty)

### Requirement: Dashboard serves decisions and analysis
The system SHALL expose recent AI decisions for transparency.

#### Scenario: Decision history listed
- **WHEN** GET decisions route called
- **THEN** responds with recent decisions: ticker, action, confidence, rationale, timestamp

#### Scenario: Analysis details available
- **WHEN** analysis route called
- **THEN** responds with latest technical analysis, sentiment, and proposal breakdown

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
- **THEN** 404 response returned

### Requirement: Dashboard binds only when configured
The system SHALL start the HTTP server only when dashboard config present.

#### Scenario: No config = no listener
- **WHEN** dashboard config absent
- **THEN** no port is opened

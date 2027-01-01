# decision-telemetry Specification

## Purpose

Makes bot behavior observable: bot telemetry on the health server's `/metrics` and
structured decision events traced to a JSONL stream.

## Requirements

### Requirement: Bot telemetry exposed on the health server
The system SHALL expose bot telemetry as JSON on the health server under `/metrics`:
tick counts and latency (avg/max), per-provider call counts, errors and latency,
decision action distribution and the last equity reading with its timestamp.

#### Scenario: Metrics endpoint reflects tick activity
- **WHEN** GET `/metrics` is called after the bot has processed ticks
- **THEN** the response contains tick totals with average and maximum latency in ms

#### Scenario: Provider latency per name
- **WHEN** LLM or analysis providers have been called
- **THEN** each provider appears with its call count, error count and latency
  distribution (avg/max)

#### Scenario: Last equity reading reported
- **WHEN** the account loop has recorded an equity value
- **THEN** `/metrics` contains `last_equity` and `last_equity_at` for that reading

### Requirement: Decision events traced to a JSONL stream
The system SHALL emit structured decision events through the `tracing` subsystem and
write them as one JSON object per line to a file (`TRACING_FILE`, default
`data/tracing.jsonl`), filtered by `TRACING_FILTER` (default `info`). The log stream
and the tracing stream SHALL not loop through each other.

#### Scenario: Decision event lands in the JSONL file
- **WHEN** an account makes a decision while tracing is enabled
- **THEN** a JSON line describing the decision (account, ticker, action, confidence)
  is appended to the tracing file

#### Scenario: Transport webhooks do not loop
- **WHEN** an HTTP transport crate logs its own outgoing webhook POST
- **THEN** that record is not forwarded back into the tracing stream

### Requirement: Dashboard and health servers restart on panic
The system SHALL run the dashboard server and the health server under supervision:
if either task panics, it is restarted and the process keeps running.

#### Scenario: Health task panic restarts the server
- **WHEN** the health server task panics while serving
- **THEN** the task is restarted, the port is served again, and the bot process
  continues trading

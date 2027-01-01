# runtime-store Specification

## Purpose

Persists bot runtime state (account anchors, journal of orders and fills, equity curve,
decisions with signal provenance, news with sentiment) behind a `Store` trait with a
PostgreSQL and an in-memory implementation, so restarts keep state and a missing
database degrades gracefully.

## Requirements

### Requirement: Runtime state persists behind a Store trait
The system SHALL persist runtime state through a `Store` trait with two interchangeable
implementations: `PostgresStore` (PostgreSQL via tokio-postgres) and `MemoryStore`
(in-process). All persistent access SHALL go through the trait.

#### Scenario: Postgres backend journaling
- **WHEN** the bot runs with a configured database
- **THEN** account state key-values, news with sentiment scores, decisions, orders,
  fills, equity snapshots, signal snapshots, calibration outcomes, price samples and
  outcome labels are written to PostgreSQL and readable back through the same trait

#### Scenario: Memory backend without a database
- **WHEN** the database is disabled or unreachable at startup
- **THEN** the same trait is served by the in-process memory backend and trading
  proceeds exactly as before plan 09 stage C

### Requirement: Store schema migrations are serialized
The system SHALL apply embedded store migrations idempotently under a PostgreSQL
advisory transaction lock, so concurrent processes migrating the same database do not
race.

#### Scenario: Two processes migrate simultaneously
- **WHEN** two bot processes run migrations against the same database at once
- **THEN** one waits for the advisory lock and both complete without duplicate or
  conflicting schema changes

#### Scenario: Re-running migrations is a no-op
- **WHEN** migrations run against an already-migrated database
- **THEN** no error is raised and the schema is unchanged

### Requirement: Ticker collections keep canonical order
The system SHALL store ticker arrays in canonical sorted order so that reads compare
equal regardless of the order the caller supplied.

#### Scenario: Tickers saved unsorted are read sorted
- **WHEN** a row with ticker collection `["SBER","GAZP","LKOH"]` is saved and read back
- **THEN** the returned collection is `["GAZP","LKOH","SBER"]`

### Requirement: Account state survives restart from the store
The system SHALL restore per-account runtime anchors from persisted state on startup:
stop-order identifiers, the daily-loss anchor and grid order books.

#### Scenario: Daily-loss anchor restored
- **WHEN** the bot restarts in the middle of a trading day with a persisted daily anchor
- **THEN** the daily-loss limit continues from the persisted anchor instead of resetting

#### Scenario: Grid books restored
- **WHEN** a grid account restarts with persisted grid order books
- **THEN** its resting orders are reconciled against the broker per the grid restart
  policy instead of being orphaned

### Requirement: Decision snapshots persist with signal provenance
The system SHALL persist each AI decision with its signal snapshot provenance (which
signals, computed when) so decisions are auditable after the fact.

#### Scenario: Decision readable after restart
- **WHEN** an AI account makes a decision while the database is enabled
- **THEN** the decision and its input signal snapshot are queryable from the store
  after the bot restarts

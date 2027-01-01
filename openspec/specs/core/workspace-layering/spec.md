# workspace-layering Specification

## Purpose

Keeps the workspace crate graph in its designed layer order - config as a leaf,
strategies producing signals only, time injectable - verified by tests rather than
review discipline.

## Requirements

### Requirement: Crate dependency graph keeps layer order
The workspace SHALL keep crates in a strict layer order with `mb-config` as a leaf and
the order `mb-core → (llm-pipeline, mb-ml, mb-mcp) → mb-analysis/mb-broker/mb-research →
mb-execution/mb-decision → mb-strategy → mb-runtime → mb-api → trader-bot`, verified by
a dependency-graph test.

#### Scenario: Leaf config has no workspace dependencies
- **WHEN** the dependency graph of workspace crates is checked
- **THEN** `mb-config` depends on no workspace crate, and no crate depends on a layer
  above itself

### Requirement: Strategy crates produce signals only
The strategy crates SHALL produce trading signals; order placement, grid book keeping
and execution mechanics live in `mb-execution`.

#### Scenario: Grid engine resolved in execution
- **WHEN** the grid strategy needs order placement or grid book maintenance
- **THEN** it delegates to the grid engine in `mb-execution` instead of owning broker
  calls itself

### Requirement: Time is injectable
The system SHALL read wall-clock time through an injectable `Clock` (`SystemClock` in
production, `FixedClock` in tests), so day-boundary behavior is testable.

#### Scenario: Day boundary of the daily-loss anchor is tested
- **WHEN** the account loop crosses midnight under a `FixedClock`
- **THEN** the daily-loss anchor reset behavior is verified without waiting for real
  time

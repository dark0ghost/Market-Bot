# memory-agent Specification

## Purpose

Implements decision memory that persists all decisions and their outcomes, providing few-shot examples for LLM prompts, calibration data, win-rate tracking, and historical error analysis.

## Requirements

### Requirement: Decision memory stores decision records
The system SHALL persist `DecisionRecord` entries for every decision made.

#### Scenario: Record captures full decision lifecycle
- **WHEN** decision recorded
- **THEN** entry includes: ticker, action, conviction/confidence, provider name, entry_price, exit_price (when closed), pnl, success flag, timestamp

#### Scenario: Outcome updated on position close
- **WHEN** tracked position closes
- **THEN** matching record updated with exit_price, pnl, success flag

### Requirement: Decision memory is bounded
The system SHALL cap stored records at `max_records` using FIFO eviction.

#### Scenario: Oldest records evicted
- **WHEN** records exceed max_records
- **THEN** oldest records removed first (VecDeque pop_front)

#### Scenario: Bounded memory footprint
- **WHEN** max_records = 1000
- **THEN** memory usage stays bounded regardless of runtime duration

### Requirement: Decision memory provides few-shot examples
The system SHALL return relevant historical records for LLM prompt construction.

#### Scenario: Recent examples for prompt
- **WHEN** few-shot examples requested for ticker T
- **THEN** returns recent records, prioritizing same-ticker successes and instructive failures

#### Scenario: Examples formatted for LLM
- **WHEN** examples included in prompt
- **THEN** formatted as compact JSON/text with action, confidence, outcome

### Requirement: Decision memory provides win-rate statistics
The system SHALL compute win rates per provider and per ticker.

#### Scenario: Provider win rate
- **WHEN** win-rate queried for provider P
- **THEN** returns success_count / total_count for P's records

#### Scenario: Ticker-specific stats
- **WHEN** stats queried for ticker T
- **THEN** returns win rate computed only from T's records

### Requirement: Decision memory supports calibration analysis
The system SHALL expose records grouped by confidence bins for `PredictionTracker` calibration.

#### Scenario: Records grouped into confidence bins
- **WHEN** calibration analysis runs
- **THEN** records bucketed into 10 bins (0.0-0.1, ..., 0.9-1.0) by recorded confidence

#### Scenario: Historical error analysis
- **WHEN** error analysis requested
- **THEN** returns records where success=false with their context for pattern identification

### Requirement: Decision memory is thread-safe
The system SHALL support concurrent access from multiple agents.

#### Scenario: Concurrent reads and writes safe
- **WHEN** multiple agents read/write memory concurrently
- **THEN** internal synchronization (RwLock) prevents data races

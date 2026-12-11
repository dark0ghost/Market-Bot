# analyst-agent Specification

## Purpose

Implements the market analysis agent that collects and synthesizes signals from multiple predictors (technical, LLM, statistical arbitrage, fundamental) into a weighted ensemble proposal.

## Requirements

### Requirement: Analyst agent runs predictor ensemble
The system SHALL orchestrate multiple predictors and combine their outputs into an `AnalystProposal`.

#### Scenario: Technical predictor contributes
- **WHEN** technical analysis available
- **THEN** `TechnicalPredictor` produces signal with confidence based on indicators

#### Scenario: LLM predictor contributes
- **WHEN** LLM analysis enabled
- **THEN** `LLMPredictor` uses Ollama for fundamental/news reasoning

#### Scenario: StatArb predictor contributes
- **WHEN** statistical arbitrage signals available
- **THEN** `StatArbPredictor` produces mean-reversion/pairs signals

#### Scenario: Fundamental predictor contributes
- **WHEN** fundamental data available
- **THEN** `FundamentalPredictor` produces signal from P/E, ROE, D/E, growth

### Requirement: Analyst agent weights predictor outputs
The system SHALL combine predictors using configurable weights into a single proposal.

#### Scenario: Weighted ensemble proposal
- **WHEN** predictors return (action, confidence) pairs
- **THEN** proposal.action = weighted majority vote
- **AND** proposal.confidence = weighted average confidence
- **AND** proposal.conviction = measure of agreement among predictors

#### Scenario: High conviction = high agreement
- **WHEN** all predictors agree on action
- **THEN** conviction close to 1.0

#### Scenario: Low conviction = disagreement
- **WHEN** predictors split between Buy/Sell/Hold
- **THEN** conviction close to 0.0

### Requirement: Analyst proposal includes detailed breakdown
The system SHALL produce `AnalystProposal` with action, confidence, conviction, and per-predictor breakdown.

#### Scenario: Proposal includes predictor details
- **WHEN** `AnalystProposal` created
- **THEN** includes vector of `PredictorOutput` with name, action, confidence, weight, reasoning

### Requirement: Analyst agent uses decision memory
The system SHALL provide historical context to predictors via `DecisionMemory`.

#### Scenario: Few-shot examples for LLM predictor
- **WHEN** LLMPredictor builds prompt
- **THEN** includes relevant past decisions from memory

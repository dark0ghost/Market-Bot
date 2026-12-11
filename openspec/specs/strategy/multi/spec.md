# multi Specification

## Purpose

Implements a multi-strategy ensemble that runs multiple strategies concurrently and combines their signals through weighted voting or consensus mechanisms.

## Requirements

### Requirement: Multi strategy composes sub-strategies
The system SHALL accept a list of strategy configurations with weights for each sub-strategy.

#### Scenario: Add strategies with weights
- **WHEN** multi config has [("grid", 0.3), ("momentum", 0.5), ("ai", 0.2)]
- **THEN** initializes each strategy and applies weights to their signals

#### Scenario: Weights sum to 1.0
- **WHEN** weights don't sum to 1.0
- **THEN** normalizes weights proportionally

### Requirement: Multi strategy aggregates signals
The system SHALL combine signals from all sub-strategies into a single consensus signal.

#### Scenario: Weighted vote for action
- **WHEN** grid=Buy(0.8), momentum=Sell(0.6), ai=Buy(0.7) with weights 0.3, 0.5, 0.2
- **THEN** weighted score: Buy=0.8*0.3+0.7*0.2=0.38, Sell=0.6*0.5=0.3 -> consensus Buy

#### Scenario: Confidence-weighted aggregation
- **WHEN** combining signals
- **THEN** final confidence = weighted average of sub-strategy confidences

#### Scenario: Require minimum agreement
- **WHEN** consensus threshold = 0.6
- **THEN** only generates signal if winning action score >= 0.6

### Requirement: Multi strategy handles conflicting signals
The system SHALL resolve conflicts through configurable rules.

#### Scenario: Opposite signals cancel
- **WHEN** Buy and Sell signals with equal weighted scores
- **THEN** no signal generated (Hold)

#### Scenario: Strong signal overrides weak
- **WHEN** one strategy has much higher confidence
- **THEN** that strategy's signal may dominate if configured

### Requirement: Multi strategy monitors sub-strategy health
The system SHALL track sub-strategy performance and errors.

#### Scenario: Disable failing strategy
- **WHEN** sub-strategy returns errors repeatedly
- **THEN** temporarily removes from ensemble, redistributes weight

#### Scenario: Performance-based weight adjustment
- **WHEN** configured
- **THEN** adjusts weights based on recent PnL or win rate

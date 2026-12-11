# momentum Specification

## Purpose

Implements a momentum trading strategy that identifies and follows price trends using technical indicators like moving averages, RSI, and MACD.

## Requirements

### Requirement: Momentum strategy configures indicators and thresholds
The system SHALL accept `MomentumConfig` with fast_ma_period, slow_ma_period, rsi_period, rsi_overbought, rsi_oversold, macd_fast, macd_slow, macd_signal, and confirmation_bars.

#### Scenario: Golden cross triggers buy
- **WHEN** fast MA crosses above slow MA
- **THEN** generates Buy signal if RSI < overbought

#### Scenario: Death cross triggers sell
- **WHEN** fast MA crosses below slow MA
- **THEN** generates Sell signal if RSI > oversold

#### Scenario: MACD confirmation required
- **WHEN** confirmation_bars > 0
- **THEN** signal only generated after MACD histogram confirms for N bars

### Requirement: Momentum strategy calculates technical indicators
The system SHALL compute SMA, EMA, RSI, MACD from candle data.

#### Scenario: SMA calculation
- **WHEN** fast_ma_period = 10
- **THEN** SMA = sum(last 10 closes) / 10

#### Scenario: RSI calculation
- **WHEN** rsi_period = 14
- **THEN** RSI = 100 - 100 / (1 + avg_gain / avg_loss) over 14 periods

#### Scenario: MACD calculation
- **WHEN** macd_fast=12, macd_slow=26, macd_signal=9
- **THEN** MACD line = EMA(12) - EMA(26), Signal = EMA(9 of MACD)

### Requirement: Momentum strategy produces signals with confidence
The system SHALL output `Signal` with confidence based on indicator alignment.

#### Scenario: Strong trend = high confidence
- **WHEN** MA crossover + RSI favorable + MACD confirming
- **THEN** confidence > 0.8

#### Scenario: Weak signal = low confidence
- **WHEN** only MA crossover, RSI neutral, MACD conflicting
- **THEN** confidence < 0.5

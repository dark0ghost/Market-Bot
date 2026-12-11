# mean-reversion Specification

## Purpose

Implements a mean reversion trading strategy that identifies overbought/oversold conditions using Bollinger Bands, RSI, and statistical deviation from moving averages.

## Requirements

### Requirement: Mean reversion strategy configures bands and thresholds
The system SHALL accept `MeanReversionConfig` with bb_period, bb_std_dev, rsi_period, rsi_overbought, rsi_oversold, lookback_period, and z_score_threshold.

#### Scenario: Price at lower Bollinger Band triggers buy
- **WHEN** price <= lower_band AND RSI < oversold
- **THEN** generates Buy signal

#### Scenario: Price at upper Bollinger Band triggers sell
- **WHEN** price >= upper_band AND RSI > overbought
- **THEN** generates Sell signal

#### Scenario: Z-score threshold filters signals
- **WHEN** |z_score| < z_score_threshold
- **THEN** no signal generated (price not statistically extreme)

### Requirement: Mean reversion calculates Bollinger Bands
The system SHALL compute middle band (SMA), upper/lower bands (SMA ± std_dev * std).

#### Scenario: Bollinger Band calculation
- **WHEN** bb_period = 20, bb_std_dev = 2.0
- **THEN** middle = SMA(20), upper = middle + 2*std(20), lower = middle - 2*std(20)

### Requirement: Mean reversion uses Z-score for statistical significance
The system SHALL calculate Z-score = (price - mean) / std over lookback period.

#### Scenario: High Z-score = strong mean reversion signal
- **WHEN** Z-score > 2.0 or < -2.0
- **THEN** confidence increases proportionally

### Requirement: Mean reversion strategy produces signals with confidence
The system SHALL output `Signal` with confidence based on band position, RSI, and Z-score alignment.

#### Scenario: All indicators align = high confidence
- **WHEN** price at lower band + RSI < 30 + Z-score < -2
- **THEN** confidence > 0.85

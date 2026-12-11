# calibration-agent Specification

## Purpose

Implements confidence score calibration that corrects overconfidence/underconfidence bias in predictor outputs using Platt scaling, binned calibration analysis, and Expected Calibration Error (ECE) measurement.

## Requirements

### Requirement: Prediction tracker records prediction outcomes
The system SHALL track per-provider prediction statistics against realized outcomes.

#### Scenario: Prediction recorded with outcome
- **WHEN** prediction (provider, confidence, action) resolves to outcome
- **THEN** `PredictionRecord` stored with provider name, predicted confidence, actual result

#### Scenario: Provider stats aggregated
- **WHEN** `ProviderStats` queried for provider P
- **THEN** returns total predictions, successes, failures, mean confidence, observed accuracy

### Requirement: Calibration bins measure confidence accuracy
The system SHALL maintain 10 calibration bins spanning [0.0, 1.0].

#### Scenario: Bin assignment
- **WHEN** prediction has confidence 0.75
- **THEN** assigned to bin [0.7, 0.8)

#### Scenario: Bin accuracy computed
- **WHEN** bin has N records
- **THEN** bin accuracy = successes / N, bin mean confidence = avg(recorded confidences)

### Requirement: ECE quantifies miscalibration
The system SHALL compute Expected Calibration Error.

#### Scenario: ECE calculation
- **WHEN** ECE computed
- **THEN** ECE = sum over bins of (N_bin / N_total) * |accuracy_bin - mean_confidence_bin|

#### Scenario: Well-calibrated = low ECE
- **WHEN** predictions with confidence 0.7 succeed ~70% of time
- **THEN** ECE close to 0.0

#### Scenario: Overconfident = high ECE
- **WHEN** predictions with confidence 0.9 succeed only 50% of time
- **THEN** ECE elevated (>= 0.3 for this example)

### Requirement: Platt scaling corrects confidence bias
The system SHALL provide calibrated confidence via Platt scaling (logistic regression on logit confidence).

#### Scenario: Calibrated confidence output
- **WHEN** raw confidence 0.9 from historically overconfident provider
- **THEN** calibrated confidence lower (e.g. 0.7) reflecting observed accuracy

#### Scenario: Calibration fitted from history
- **WHEN** sufficient records exist (>= minimum sample)
- **THEN** Platt parameters (a, b) fitted by minimizing log loss on historical records

#### Scenario: Insufficient data = passthrough
- **WHEN** provider has fewer than minimum records
- **THEN** calibration disabled; raw confidence passed through unchanged

### Requirement: Calibration is per-provider
The system SHALL maintain separate calibration parameters per provider.

#### Scenario: Independent calibration
- **WHEN** provider A overconfident, provider B underconfident
- **THEN** each gets its own Platt parameters, corrections in opposite directions

### Requirement: Recent predictions tracked separately
The system SHALL maintain a window of recent predictions for short-term bias detection.

#### Scenario: Recent window for drift detection
- **WHEN** provider's recent accuracy diverges from long-run
- **THEN** recent_predictions window enables adaptive reweighting

# finbert-inference Specification

## Purpose

Provides in-process ONNX-based FinBERT sentiment inference for financial news text, with hot-reload support and thread-safe execution that does not block the tokio runtime.

## Requirements

### Requirement: FinBERT inference produces sentiment classification
The system SHALL classify financial text into negative/neutral/positive with confidence scores.

#### Scenario: Positive text classified correctly
- **WHEN** `predict("company reported 30% revenue growth")` called
- **THEN** returns `NlpResult` with label="positive", high confidence (>0.8 for clear cases), and per-label scores

#### Scenario: Negative text classified correctly
- **WHEN** text describes bankruptcy or heavy losses
- **THEN** label = "negative"

#### Scenario: Sentiment score derived from labels
- **WHEN** `sentiment_score()` called on result
- **THEN** returns value derived from label probabilities (negative -> towards -1, positive -> towards +1)

### Requirement: Inference runs off the async runtime
The system SHALL execute ONNX inference on the blocking thread pool.

#### Scenario: Inference does not block async workers
- **WHEN** `FinBertSentimentService.analyze()` called from async context
- **THEN** inference runs via `spawn_blocking`, keeping the tokio runtime responsive

#### Scenario: Concurrent requests serialize safely
- **WHEN** multiple analyze calls issued concurrently
- **THEN** all complete correctly, serialized on the session pool

### Requirement: Model hot-reload without restart
The system SHALL watch the model file and reload the ONNX session on change.

#### Scenario: Model replacement picked up automatically
- **WHEN** `models/finbert/model.onnx` replaced with a new version
- **THEN** session pool reloads and subsequent predictions use the new model, no process restart

#### Scenario: Reload failure keeps old session
- **WHEN** new model file corrupt or incompatible
- **THEN** previous session remains active, error logged

### Requirement: Session pool sized to hardware
The system SHALL configure ONNX session threads from available parallelism.

#### Scenario: Thread count from CPU count
- **WHEN** inference initialized
- **THEN** intra-op threads = available_parallelism (default 4 if unknown)

### Requirement: Identical inputs cached
The system SHALL cache inference results for repeated identical texts.

#### Scenario: Repeated text served from cache
- **WHEN** same text predicted twice (same hash)
- **THEN** second call returns cached result without ONNX execution

#### Scenario: Cache bounded
- **WHEN** cache entries exceed MAX_CACHE_SIZE (512)
- **THEN** oldest entries evicted to bound memory

### Requirement: Text tokenized to fixed length
The system SHALL tokenize input to max_length (128) tokens for model input.

#### Scenario: Long text truncated
- **WHEN** input exceeds 128 tokens
- **THEN** truncated to 128 with attention mask reflecting real token count

#### Scenario: Short text padded
- **WHEN** input shorter than 128 tokens
- **THEN** padded to 128 with attention mask marking padding

### Requirement: Model artifacts loaded from directory
The system SHALL load `model.onnx` and `tokenizer.json` from a model directory.

#### Scenario: Missing model file fails fast
- **WHEN** model.onnx absent at startup
- **THEN** initialization returns descriptive error

#### Scenario: Missing tokenizer fails fast
- **WHEN** tokenizer.json absent
- **THEN** initialization returns descriptive error

### Requirement: Batch analysis supported
The system SHALL analyze multiple texts in one call.

#### Scenario: Batch returns aligned results
- **WHEN** `analyze_batch(texts)` called with N texts
- **THEN** returns N `FinBertSentiment` results in input order

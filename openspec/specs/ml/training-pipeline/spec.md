# training-pipeline Specification

## Purpose

Provides the end-to-end FinBERT fine-tuning pipeline: financial news data collection (RSS + Perplexica), LLM-based labeling (Ollama), supervised fine-tuning (PyTorch), evaluation, and ONNX export for runtime inference.

## Requirements

### Requirement: Data collection gathers financial news from RSS feeds
The system SHALL collect news from configured Russian financial RSS sources.

#### Scenario: Collect from configured feeds
- **WHEN** `collect.py` runs
- **THEN** fetches articles from all configured feeds (Interfax, CBR, Vedomosti, TASS, Prime, Banki, SmartLab, Finmarket, RBC)

#### Scenario: Collected data persisted
- **WHEN** collection completes
- **THEN** articles saved to `training/data_collected/` with source, timestamp, title, body

#### Scenario: Ticker-specific collection
- **WHEN** `sber_collect.py --days 7` runs
- **THEN** gathers ticker-specific articles for last 7 days using ticker_topics queries

### Requirement: Context search augments RSS data
The system SHALL query Perplexica for topic-specific context.

#### Scenario: Topic queries executed
- **WHEN** collection runs with Perplexica enabled
- **THEN** executes configured topic queries (market news, rates, oil/gas, currency, sanctions, IPO, dividends, macro)

#### Scenario: SearXNG fallback search
- **WHEN** configured
- **THEN** SearXNG supplements results in configured language with max_results cap

### Requirement: LLM-based labeling converts text to sentiment labels
The system SHALL label collected articles via local Ollama LLM.

#### Scenario: Articles labeled in 3 classes
- **WHEN** labeling runs with ollama model "fin-expert"
- **THEN** each article receives label from {negative, neutral, positive}

#### Scenario: Labeled dataset merged
- **WHEN** `collect.py --merge` runs
- **THEN** labeled articles merged into a single training dataset file

### Requirement: Supervised fine-tuning trains FinBERT
The system SHALL fine-tune ProsusAI/finbert on the collected dataset.

#### Scenario: Training uses configured hyperparameters
- **WHEN** `train.py` runs with config
- **THEN** uses batch_size=16, epochs=4, lr=2e-5, weight_decay=0.01, warmup_ratio=0.1, seq_len=128, seed=42

#### Scenario: Train/test split deterministic
- **WHEN** dataset loaded with split 0.8 and seed 42
- **THEN** same split reproduced across runs

#### Scenario: Checkpoints saved periodically
- **WHEN** training progresses past save_steps
- **THEN** checkpoint written to models/finbert/

### Requirement: Evaluation measures model quality
The system SHALL evaluate the fine-tuned model and report metrics.

#### Scenario: Evaluation metrics reported
- **WHEN** `evaluate.py` runs
- **THEN** reports accuracy, per-class precision/recall/F1 on the held-out split

### Requirement: ONNX export produces runtime artifact
The system SHALL export the fine-tuned PyTorch model to ONNX.

#### Scenario: Export with configured opset
- **WHEN** `export_onnx.py` runs
- **THEN** writes `models/finbert/model.onnx` with opset 14, compatible with runtime inference

#### Scenario: Exported model loads in Rust runtime
- **WHEN** exported model placed in models/finbert/
- **THEN** running trader-bot picks it up (hot-reload) and produces valid inference

### Requirement: Full pipeline runs end-to-end
The system SHALL provide a single-script pipeline for the complete flow.

#### Scenario: Pipeline executes all stages
- **WHEN** `pipeline.sh --days 30` runs (optionally in Docker GPU image)
- **THEN** executes: sber_collect --days 30, sber_collect --merge, train, evaluate, export_onnx in order

#### Scenario: Pipeline honors configured days window
- **WHEN** --days N given
- **THEN** collection covers last N calendar days

### Requirement: Training configs externalized
The system SHALL read training parameters from config files, not hardcoded values.

#### Scenario: finbert_sft/config.yaml drives training
- **WHEN** train.py runs
- **THEN** model name, labels, hyperparameters, paths all sourced from config.yaml

#### Scenario: data_collection/config.yaml drives collection
- **WHEN** collect.py runs
- **THEN** RSS feeds, search settings, ollama model all sourced from config.yaml

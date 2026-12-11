# Proposal

## Why

This project (Market-Bot / ai-trade-bot) is an algorithmic trading system with multi-broker support, multi-strategy pipelines, LLM integration, and ML inference. While the codebase is well-structured and functional, it lacks a formal specification that documents the system's capabilities, requirements, and architecture. Creating a comprehensive OpenSpec specification will:

1. **Establish a single source of truth** for the system's intended behavior across all components
2. **Enable traceability** from requirements to implementation for auditing and compliance
3. **Facilitate onboarding** of new contributors by documenting the system architecture and contracts
4. **Support future enhancements** by providing a clear framework for evaluating changes against existing capabilities

## What Changes

This change introduces a complete OpenSpec specification for the existing Market-Bot system. No functional code changes are made - this is a documentation/specification effort only.

**New Capabilities** (each will become a `specs/<capability-path>/spec.md`):
- `core/broker-agnostic` - Broker-agnostic types and traits for multi-broker support
- `core/market-data` - Market data types (candles, order book, liquidity) and interfaces
- `core/portfolio` - Portfolio management types and position tracking
- `core/orders` - Order management types and execution interfaces
- `core/risk` - Risk management configuration and validation
- `broker/tinkoff` - Tinkoff Invest API broker implementation
- `broker/finam` - Finam Trade API broker implementation
- `broker/mock` - Mock broker for testing and development
- `strategy/grid` - Grid trading strategy
- `strategy/interval` - Interval-based trading strategy
- `strategy/momentum` - Momentum trading strategy
- `strategy/mean-reversion` - Mean reversion trading strategy
- `strategy/ai` - AI-powered trading strategy (LLM + rule-based)
- `strategy/multi` - Multi-strategy ensemble with voting
- `agent/trading-agent` - Main decision-making agent (LLM and rule-based modes)
- `agent/analyst-agent` - Market analysis ensemble (technical, LLM, stat-arb, fundamental)
- `agent/supervisor-agent` - Risk-validated decision pipeline
- `agent/risk-agent` - Pre-exposure risk validation
- `agent/memory-agent` - Decision persistence and few-shot context
- `agent/calibration-agent` - Confidence score calibration (Platt scaling, ECE)
- `ml/finbert-inference` - ONNX-based FinBERT sentiment inference with hot-reload
- `ml/training-pipeline` - End-to-end FinBERT fine-tuning pipeline (data collection → ONNX export)
- `config/trading-config` - Configuration loading, validation, and resolution
- `api/dashboard` - Axum-based web dashboard for monitoring
- `execution/position-management` - Position tracking and order execution

**Modified Capabilities**: None (this is a new specification for an existing system)

## Impact

- **Code affected**: None (documentation only)
- **APIs affected**: None
- **Dependencies**: None
- **Systems affected**: Documentation and specification system only

The specification will cover the entire `trader-bot/` Rust crate, the `training/` Python pipeline, and the overall system architecture as described in AGENTS.md.
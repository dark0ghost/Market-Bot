# Tasks

## 1. Core Capability Specs

- [x] 1.1 Write `specs/core/broker-agnostic/spec.md`: Broker trait requirements (market data, orders, portfolio, identity), core type serialization, CandleInterval parsing, OrderStatus mapping, bare_ticker normalization - verify each requirement has WHEN/THEN scenarios
- [x] 1.2 Write `specs/core/market-data/spec.md`: Candle, OrderBook/OrderBookLevel, LiquidityInfo, Signal requirements - verify scenarios cover ordering, bounds, and source identification
- [x] 1.3 Write `specs/core/portfolio/spec.md`: PositionView PnL math, PortfolioView aggregation, BrokerKind enumeration - verify PnL formulas match scenarios
- [x] 1.4 Write `specs/core/orders/spec.md`: OrderRequest/OrderResponse/StopOrderRequest contracts, order lifecycle states - verify limit-requires-price and fill-completeness scenarios
- [x] 1.5 Write `specs/core/risk/spec.md`: RiskManagementConfig limits, fraction-vs-percent validation, MarketRegime influence, open positions limit - verify sl_tp_fractions conversion scenario

## 2. Broker Specs

- [x] 2.1 Write `specs/broker/tinkoff/spec.md`: token auth, sandbox/production modes, market data, orders, portfolio, status mapping, rate-limit retry - verify sandbox auto-create/fund scenarios present
- [x] 2.2 Write `specs/broker/finam/spec.md`: secret auth + JWT, REST market data/orders/portfolio, SBER@MISX symbol handling, 429 Retry-After retry (capped 10s) - verify symbol normalization scenarios in both directions
- [x] 2.3 Write `specs/broker/mock/spec.md`: simulated data, order fill behaviors, virtual portfolio, scenario configuration (price series, fill modes, error injection), determinism, time fast-forward - verify deterministic-seed scenario present

## 3. Strategy Specs

- [x] 3.1 Write `specs/strategy/grid/spec.md`: GridConfig, level calculation, initial order placement, fill-triggered rebalancing, drift recentering, multi-instrument GridBot - verify level math scenario (10 levels, 100-200, ratio 0.5)
- [x] 3.2 Write `specs/strategy/interval/spec.md`: scheduled execution config, execution time tracking, trading calendar integration - verify missed-interval-defers-to-open scenario
- [x] 3.3 Write `specs/strategy/momentum/spec.md`: MA crossover + RSI + MACD rules, indicator calculations, confidence from alignment - verify golden/death cross scenarios
- [x] 3.4 Write `specs/strategy/mean-reversion/spec.md`: Bollinger Bands + RSI + Z-score rules, band calculation, confidence from alignment - verify all-indicators-align confidence scenario
- [x] 3.5 Write `specs/strategy/ai/spec.md`: AiConfig modes, TradingAgent delegation, decision-to-signal conversion, risk config integration - verify min_confidence filter and Hold-maps-to-no-signal scenarios
- [x] 3.6 Write `specs/strategy/multi/spec.md`: sub-strategy weights, weighted vote aggregation, conflict resolution, health monitoring/weight redistribution - verify weighted vote arithmetic scenario

## 4. Agent Specs

- [x] 4.1 Write `specs/agent/trading-agent/spec.md`: LLM mode prompt/parse/validate, rule-based RSI/trend/sentiment rules, decision memory integration, TradingDecision fields - verify rule-based scenario table (oversold→Buy, overbought→Sell, conflict→Hold)
- [x] 4.2 Write `specs/agent/analyst-agent/spec.md`: predictor ensemble (technical, LLM, stat-arb, fundamental), weighted combination, conviction from agreement, proposal breakdown - verify conviction extremes scenarios
- [x] 4.3 Write `specs/agent/supervisor-agent/spec.md`: analyst→risk pipeline, threshold override to Hold, execution feasibility checks (balance/position/quantity), calibration adjustments - verify override-reason-recorded scenario
- [x] 4.4 Write `specs/agent/risk-agent/spec.md`: bounded risk score, max-loss and drawdown checks, position sizing enforcement, regime awareness, RSI volatility, win-rate weighting, open positions limit, exit leniency - verify insufficient-sample-neutral scenario
- [x] 4.5 Write `specs/agent/memory-agent/spec.md`: DecisionRecord lifecycle, FIFO bounding, few-shot retrieval, win-rate stats, calibration binning, thread safety - verify outcome-update-on-close scenario
- [x] 4.6 Write `specs/agent/calibration-agent/spec.md`: PredictionTracker, 10 calibration bins, ECE formula, Platt scaling with passthrough-below-minimum, per-provider calibration, recent-prediction window - verify ECE worked-example scenarios (calibrated vs overconfident)

## 5. ML Specs

- [x] 5.1 Write `specs/ml/finbert-inference/spec.md`: 3-class sentiment, spawn_blocking execution, hot-reload with failure fallback, session pool sizing, hash cache (512 cap), 128-token padding/truncation, artifact loading, batch API - verify long-text-truncation and reload-failure-keeps-old-session scenarios
- [x] 5.2 Write `specs/ml/training-pipeline/spec.md`: RSS collection, Perplexica/SearXNG augmentation, Ollama labeling, SFT hyperparameters, deterministic split, evaluation metrics, ONNX export (opset 14), pipeline.sh end-to-end, config-driven parameters - verify pipeline stage-order scenario

## 6. Platform Specs

- [x] 6.1 Write `specs/config/trading-config/spec.md`: JSON loading (default + --config), multi-broker credentials, multi-account, working modes, optional llm/dashboard/perplexica sections with defaults, startup validation rules - verify missing-field error and fraction-vs-percent scenarios
- [x] 6.2 Write `specs/api/dashboard/spec.md`: status/portfolio/positions/orders/decisions/strategies routes, JSON responses, trading-independence, config-gated listener - verify no-config-no-listener scenario
- [x] 6.3 Write `specs/execution/position-management/spec.md`: signal→order conversion, position sizing math, position tracking lifecycle, stop-loss/take-profit enforcement, OrderResult reporting, duplicate prevention, order lifecycle/timeout cancellation - verify insufficient-funds-skip and stop-loss-trigger scenarios

## 7. Review and Validation

- [x] 7.1 Cross-check proposal Capabilities list against created spec files (25 capabilities) - verify `openspec list --specs --json` after sync shows matching count
- [x] 7.2 Run `openspec validate project-spec` and resolve any structural issues
- [x] 7.3 Verify every requirement in every spec carries at least one WHEN/THEN scenario (grep-based audit)
- [x] 7.4 Spot-check spec language for implementation leakage (no Rust signatures, no file paths, no library names in requirements) per design D2

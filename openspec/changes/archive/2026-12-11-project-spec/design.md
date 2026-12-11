# Design

## Context

Market-Bot is an existing, working Rust trading system (workspace `trader-bot`, edition 2024) with a Python ML training pipeline (`training/`). The codebase already implements everything this change documents: broker abstraction (`src/core/traits.rs`), three broker backends (`src/broker/`), six strategies (`src/strategy/`), the agent pipeline (`src/agent/`), ONNX FinBERT inference (`src/ml_inference/`), config (`src/config/data.rs`), Axum dashboard (`src/api/`), and execution (`src/execution/`). The ML side includes RSS/Perplexica collection with Ollama labeling and a PyTorch→ONNX export chain.

This change is documentation-only: it formalizes the system into OpenSpec capabilities. There is no application code to design against - the design decisions below govern how the specification set itself is organized and kept maintainable. See proposal.md - Why for motivation.

## Goals / Non-Goals

**Goals:**

- Decompose the system into 25 capabilities with coherent, durable boundaries (core / broker / strategy / agent / ml / config / api / execution)
- Express requirements as observable, testable behavior (WHEN/THEN scenarios) rather than implementation detail
- Keep spec language broker-agnostic and library-agnostic so refactors do not invalidate specs
- Make the spec set usable as an onboarding map and a regression checklist

**Non-Goals:**

- No functional code changes, refactors, or new features
- No backward-compat shims or migration of runtime behavior
- Not documenting internal function signatures, module layouts, or crate dependency graphs (those belong in AGENTS.md and rustdoc)
- Not specifying the IDE-agent plugin layer (finam-skill, marketplace manifests) - out of scope for runtime capability specs

## Decisions

**D1: Capability boundaries follow existing module seams, not idealized architecture.**
Each spec maps to a real module cluster (`core/` types → `specs/core/*`, `src/broker/` → `specs/broker/*`, etc.). Alternative: reorganize capabilities around a cleaner domain model - rejected because the spec would immediately diverge from the code it documents, and this change is descriptive, not prescriptive.

**D2: Behavioral contract style (WHEN/THEN), no type signatures in specs.**
Specs name concepts (`Broker` trait, `Candle`, `TradingDecision`) but avoid Rust signatures, struct fields lists where behavior suffices, and crate paths. Quick test applied: if an implementation refactor would not change external behavior, it is not in the spec. Alternative: API-reference style docs - rejected; those rot fastest and duplicate rustdoc.

**D3: Mock broker specified as a first-class capability.**
`broker/mock` gets scenario configuration (price series, fill modes, error injection, deterministic seed) specified explicitly. Rationale: the Mock is the foundation of the test strategy and backtesting; treating it as an afterthought would leave the system's testability unspecified. Alternative: fold mock into a testing appendix - rejected, it has real requirements of its own.

**D4: ML pipeline split into runtime inference vs offline training.**
Two capabilities: `ml/finbert-inference` (runtime contract: hot-reload, spawn_blocking, caching, tokenization) and `ml/training-pipeline` (offline contract: collect → label → train → evaluate → export). The handoff contract between them is the `model.onnx` + `tokenizer.json` artifact pair - specified on both sides. Alternative: one mega-spec - rejected; runtime and training have different owners, cadences, and failure modes.

**D5: Agent pipeline specified as layered responsibilities, not a call graph.**
Six agent specs express what each layer guarantees: analyst (ensemble → proposal), supervisor (risk override + feasibility), risk (bounded score + component checks), memory (bounded records + retrieval), calibration (ECE + Platt scaling), trading-agent (LLM and rule-based modes). The Supervisor's "risk score above threshold overrides action to Hold" is specified as the single hard gate; everything else is advisory weighting. Alternative: one "decision-pipeline" spec - rejected; each agent is independently testable and evolvable.

**D6: Calibration specified with measurable acceptance (ECE math, bin boundaries).**
Bins are 10 fixed [0.0..1.0] buckets; ECE formula and the "insufficient data → passthrough" rule are in the spec because they are externally observable contract points, not internals.

**D7: Config validation rules live in the config spec.**
Fraction-vs-percent errors, risk percentage bounds, grid param sanity - these are startup-time observable failures, so they belong in `config/trading-config` scenarios rather than scattered across consumer specs.

## Risks / Trade-offs

- [Specs drift from code as the system evolves] → Mitigation: capabilities are narrow (25 specs, avg ~4 requirements each), so a behavioral change touches one small file; OpenSpec delta workflow makes updates reviewable.
- [Spec granularity too fine for small project] → Mitigation: accepted deliberately - the agent/ML surface is genuinely complex, and the split matches existing module seams (D1), so granularity mirrors reality rather than adding overhead.
- [Scenario coverage uneven across capabilities] → Mitigation: every requirement carries at least one scenario; deeper scenarios can be added per-capability without restructuring.
- [Some behavior currently unspecified in code (e.g., mock deterministic seeding, drift handling)] → Mitigation: specs state intended behavior; if implementation diverges, that surfaces as a tracked gap rather than silent undocumented behavior. Any deliberate spec-vs-code gaps should be resolved in follow-up changes.
- [Russian-market specifics (MIC symbol format, MOEX calendar) embedded in specs] → Mitigation: confined to broker/finam and strategy/interval (trading calendar) specs; core specs stay exchange-agnostic via `bare_ticker()` normalization.

## Migration Plan

Not applicable - no runtime changes. Rollout is: land this change's specs via `openspec sync specs` (after tasks complete), making the capability set the project's durable spec baseline. Rollback is git revert of the `openspec/` tree.

## Open Questions

None blocking. Two deferred observations, safe to answer later without changing specs:
- Whether `BrokerKind` variants for Alor/Binance/ByBit/IB (declared but unimplemented) should eventually get their own broker specs - only relevant when a backend lands.
- Whether the dashboard grows WebSocket push - current spec covers request/response JSON only.

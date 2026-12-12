//! Decision engine: the LLM/rule-based [`agent::TradingAgent`], the
//! supervisor pipeline ([`agent::multi_agent`]: analyst ensemble → risk
//! gate → final decision), confidence calibration ([`agent::calibration`]),
//! decision memory ([`agent::memory`]) and the prediction-provider
//! ensemble ([`provider::prediction`]).
//!
//! Merged into one crate: `agent::multi_agent` composes the ensemble from
//! `provider::prediction`, and the ensemble's LLM predictor consumes
//! `agent::DecisionContext` — the two halves share their domain types and
//! were previously locked in a module cycle.

pub mod agent;
/// Decision dataset export and regression replay (plan 08).
pub mod dataset;
pub mod provider;

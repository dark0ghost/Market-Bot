//! Runtime: wiring brokers, strategies, and per-account pipelines.
//! Lives in the binary crate (uses `main.rs`'s `runtime` mod) to keep `main.rs` small.

pub mod account_runner;
pub mod broker_setup;
pub mod decision_map;
pub mod order_execution;
pub mod order_sizing;
pub mod strategy_setup;

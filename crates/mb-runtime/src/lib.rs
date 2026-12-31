//! Runtime layer: per-account pipelines, broker/strategy wiring, order
//! execution and sizing. The binary keeps only argument parsing, logging setup
//! and the process loop; everything that touches brokers lives here.

pub mod account_runner;
pub mod broker_setup;
pub mod decision_map;
pub mod order_execution;
pub mod order_sizing;
pub mod slow_pass;
pub mod state;
pub mod strategy_setup;
pub mod timed_broker;

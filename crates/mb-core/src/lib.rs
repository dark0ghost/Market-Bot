//! Core domain types and traits: candles, orders, portfolio, signals,
//! market regime, the broker-agnostic [`traits::Broker`] contract and the
//! risk-configuration limits.
//!
//! Extracted from `trader-bot` so every other workspace crate (brokers,
//! strategies, agents, the analysis pipeline) can depend on the types without
//! pulling in the bot binary. Dependency direction: this crate is a leaf.

pub mod clock;
pub mod grid;
pub mod risk;
pub mod trading_calendar;
pub mod traits;
pub mod types;

pub use clock::{Clock, FixedClock, SystemClock};
pub use grid::{GridLevel, GridState, OrderSide};
pub use trading_calendar::TradingCalendar;
pub use traits::*;
pub use types::*;

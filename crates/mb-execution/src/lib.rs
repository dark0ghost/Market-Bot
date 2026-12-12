//! Order execution layer: [`position_manager::PositionManager`] (order
//! placement through an [`execution_provider::ExecutionProvider`]), the
//! [`position_tracker::PositionTracker`] that closes positions on SL/TP, the
//! pre-trade [`risk_gate`] and the TWAP/VWAP [`algorithms`].

#![allow(async_fn_in_trait)]

pub mod algorithms;
pub mod execution_provider;
pub mod position_manager;
pub mod position_tracker;
pub mod risk_gate;

pub use algorithms::{TwapExecutor, VwapExecutor};
pub use execution_provider::ExecutionProvider;
pub use position_manager::{OrderResult, PositionManager, TradingExecutor};
pub use position_tracker::{ExitReason, PositionTracker};
pub use risk_gate::{PreTradeCheck, PreTradeInput, evaluate_pre_trade};

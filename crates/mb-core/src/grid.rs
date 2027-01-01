//! Grid domain types (plan 09, stage D): levels, order side and the
//! persisted grid state. The engine that drives them lives in
//! `mb-execution::grid`; mb-core stays broker- and config-free.

use serde::{Deserialize, Serialize};

/// Grid level
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridLevel {
    /// Level price
    pub price: f64,
    /// Order type: Buy or Sell
    pub order_type: OrderSide,
    /// Level index (0 - lowest)
    pub level_index: u32,
}

/// Order side
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum OrderSide {
    Buy,
    Sell,
}

/// Grid strategy state
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GridState {
    /// Instrument ticker
    pub ticker: String,
    /// Instrument FIGI
    pub figi: String,
    /// All grid levels
    pub levels: Vec<GridLevel>,
    /// Active orders (level indices)
    pub active_orders: Vec<u32>,
    /// Filled orders (level indices)
    pub filled_orders: Vec<u32>,
    /// Current price
    pub current_price: f64,
}

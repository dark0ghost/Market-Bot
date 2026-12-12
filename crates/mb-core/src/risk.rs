//! Risk-limit configuration: the money-path guard rails shared by the
//! runtime risk gate, strategies and agents.

use serde::{Deserialize, Serialize};

/// Risk-management limits (percent units where the name says `_pct`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RiskManagementConfig {
    pub max_loss_pct: f64,
    pub take_profit_pct: f64,
    pub stop_loss_pct: f64,
    pub max_open_positions: u32,
    pub min_balance_reserve: f64,
}

impl RiskManagementConfig {
    /// `(stop_loss, take_profit)` as fractions of the price (3.0% → 0.03): the
    /// config holds percents, price math needs fractions.
    pub fn sl_tp_fractions(&self) -> (f64, f64) {
        (self.stop_loss_pct / 100.0, self.take_profit_pct / 100.0)
    }
}

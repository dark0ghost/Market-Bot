//! Strategy-specific configuration blocks moved out of the strategy modules
//! so the config crate stays a leaf relative to `mb-strategy` (the strategies
//! import their configuration from here instead of the other way round).

use serde::{Deserialize, Serialize};

use mb_core::{OrderAction, OrderType};

/// Indicator configuration for the momentum strategy; serde defaults match the
/// spec examples so an account without `momentum_config` keeps sane periods.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct MomentumConfig {
    #[serde(default = "default_fast_ma")]
    pub fast_ma_period: usize,
    #[serde(default = "default_slow_ma")]
    pub slow_ma_period: usize,
    #[serde(default = "default_rsi_period")]
    pub rsi_period: usize,
    #[serde(default = "default_rsi_overbought")]
    pub rsi_overbought: f64,
    #[serde(default = "default_rsi_oversold")]
    pub rsi_oversold: f64,
    #[serde(default = "default_macd_fast")]
    pub macd_fast: usize,
    #[serde(default = "default_macd_slow")]
    pub macd_slow: usize,
    #[serde(default = "default_macd_signal")]
    pub macd_signal: usize,
    #[serde(default)]
    pub confirmation_bars: usize,
}

fn default_fast_ma() -> usize {
    10
}
fn default_slow_ma() -> usize {
    50
}
fn default_rsi_period() -> usize {
    14
}
fn default_rsi_overbought() -> f64 {
    70.0
}
fn default_rsi_oversold() -> f64 {
    30.0
}
fn default_macd_fast() -> usize {
    12
}
fn default_macd_slow() -> usize {
    26
}
fn default_macd_signal() -> usize {
    9
}

impl Default for MomentumConfig {
    fn default() -> Self {
        MomentumConfig {
            fast_ma_period: default_fast_ma(),
            slow_ma_period: default_slow_ma(),
            rsi_period: default_rsi_period(),
            rsi_overbought: default_rsi_overbought(),
            rsi_oversold: default_rsi_oversold(),
            macd_fast: default_macd_fast(),
            macd_slow: default_macd_slow(),
            macd_signal: default_macd_signal(),
            confirmation_bars: 0,
        }
    }
}

/// Configuration for the mean-reversion strategy; serde defaults match the
/// spec examples.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct MeanReversionConfig {
    #[serde(default = "default_bb_period")]
    pub bb_period: usize,
    #[serde(default = "default_bb_std_dev")]
    pub bb_std_dev: f64,
    #[serde(default = "default_mr_rsi_period")]
    pub rsi_period: usize,
    #[serde(default = "default_mr_rsi_overbought")]
    pub rsi_overbought: f64,
    #[serde(default = "default_mr_rsi_oversold")]
    pub rsi_oversold: f64,
    #[serde(default = "default_lookback")]
    pub lookback_period: usize,
    #[serde(default = "default_z_threshold")]
    pub z_score_threshold: f64,
}

fn default_bb_period() -> usize {
    20
}
fn default_bb_std_dev() -> f64 {
    2.0
}
fn default_mr_rsi_period() -> usize {
    14
}
fn default_mr_rsi_overbought() -> f64 {
    70.0
}
fn default_mr_rsi_oversold() -> f64 {
    30.0
}
fn default_lookback() -> usize {
    20
}
fn default_z_threshold() -> f64 {
    2.0
}

impl Default for MeanReversionConfig {
    fn default() -> Self {
        MeanReversionConfig {
            bb_period: default_bb_period(),
            bb_std_dev: default_bb_std_dev(),
            rsi_period: default_mr_rsi_period(),
            rsi_overbought: default_mr_rsi_overbought(),
            rsi_oversold: default_mr_rsi_oversold(),
            lookback_period: default_lookback(),
            z_score_threshold: default_z_threshold(),
        }
    }
}

/// Schedule for the interval strategy.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct IntervalConfig {
    /// Seconds between executions.
    pub interval_seconds: u64,
    /// The fixed action this strategy trades.
    pub action: OrderAction,
    /// Exact lots per execution.
    pub quantity: u32,
    /// Market (default) or Limit execution.
    #[serde(default)]
    pub order_type: OrderType,
    /// Restrict to one instrument; empty = every instrument the account lists.
    #[serde(default)]
    pub instrument: Option<String>,
}

impl Default for IntervalConfig {
    fn default() -> Self {
        IntervalConfig {
            interval_seconds: 3600,
            action: OrderAction::Buy,
            quantity: 10,
            order_type: OrderType::Market,
            instrument: None,
        }
    }
}

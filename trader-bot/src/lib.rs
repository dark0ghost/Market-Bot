#![allow(async_fn_in_trait)]

pub mod agent;
pub mod analysis;
pub mod backtest;
pub mod client;
pub mod config;
pub mod error;
pub mod execution;
pub mod mcp;
pub mod provider;
pub mod strategy;

// ─── New Architecture Modules ────────────────────────────────────────

/// Broker-agnostic core types and traits
pub mod core;

/// Broker implementations (Tinkoff, Mock, etc.)
pub mod broker;

/// Web dashboard API
pub mod api;

/// ONNX-based ML inference (FinBERT, etc.)
pub mod ml_inference;

/// Polymorphic logging infrastructure
pub mod logging;

// ─── Re-exports for backward compatibility ───────────────────────────

pub use analysis::{NewsArticle, NewsSentiment, Sentiment};
pub use core::{OrderAction, OrderStatus};
pub use error::BotError;
pub use execution::{OrderResult, PositionManager, TradingExecutor};
pub use strategy::{GridLevel, GridState, GridStrategy, OrderSide};

pub use analysis::fundamental::{
    CompanyRating, DividendMetrics, FinancialHealthMetrics, FundamentalAnalysis,
    FundamentalAnalyzer, GrowthMetrics, ProfitabilityMetrics, ValuationMetrics,
};
pub use analysis::technical::{
    BollingerValues, MacdValues, Recommendation, TechnicalAnalysis, TechnicalAnalyzer, Trend,
    VolumeAnalysis,
};

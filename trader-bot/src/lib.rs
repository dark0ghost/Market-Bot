#![allow(async_fn_in_trait)]

pub mod agent;
/// Analysis pipeline — `mb-analysis` crate.
pub use mb_analysis as analysis;
pub mod backtest;
/// T-Invest SDK client services — `mb-broker` crate.
pub use mb_broker::client;
pub mod config;
pub mod error;
pub mod execution;
/// MCP clients (generic transport + Perplexica) — `mb-mcp` crate.
pub use mb_mcp as mcp;

/// ML inference (FinBERT ONNX) — `mb-ml` crate.
pub use mb_ml as ml_inference;
pub mod provider;
pub mod strategy;

// ─── New Architecture Modules ────────────────────────────────────────

/// Broker-agnostic core types and traits
pub mod core;

/// Broker implementations (Tinkoff, Mock, etc.)
pub mod broker;

/// Web dashboard API
pub mod api;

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

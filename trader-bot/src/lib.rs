//! Market bot runtime library.
//!
//! Almost all logic lives in the workspace crates (`mb-core`, `mb-analysis`,
//! `mb-broker`, `mb-research`, `mb-decision`, `mb-execution`, `mb-config`,
//! `mb-strategy`, `mb-api`, `mb-backtest`). This crate keeps the binary, the
//! runtime wiring and logging, plus a few root re-exports so the usual
//! `trader_bot::Type` imports keep working.

/// Analysis pipeline — `mb-analysis` crate.
pub use mb_analysis as analysis;
/// MCP clients (generic transport + Perplexica) — `mb-mcp` crate.
pub use mb_mcp as mcp;
/// ML inference (FinBERT ONNX) — `mb-ml` crate.
pub use mb_ml as ml_inference;

pub mod error;

/// Polymorphic logging infrastructure
pub mod logging;

// ─── Re-exports for convenience ──────────────────────────────────────

pub use analysis::{NewsArticle, NewsSentiment, Sentiment};
pub use error::BotError;
pub use mb_core::{GridLevel, GridState, OrderSide};
pub use mb_core::{OrderAction, OrderStatus};
pub use mb_execution::GridStrategy;
pub use mb_execution::{OrderResult, PositionManager, TradingExecutor};

pub use analysis::fundamental::{
    CompanyRating, DividendMetrics, FinancialHealthMetrics, FundamentalAnalysis,
    FundamentalAnalyzer, GrowthMetrics, ProfitabilityMetrics, ValuationMetrics,
};
pub use analysis::technical::{
    BollingerValues, MacdValues, Recommendation, TechnicalAnalysis, TechnicalAnalyzer, Trend,
    VolumeAnalysis,
};

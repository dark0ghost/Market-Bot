//! Analysis pipeline: technical analysis (`technical`) and its indicators
//! (`indicators`), news fetching and LLM sentiment (`news`, `news_llm`), company fundamentals
//! (`fundamental`, `fundamental_data`, `key_events`), market regime
//! detection (`regime`) and the FinBERT sentiment service (`finbert`).
//!
//! Extracted from `trader-bot`; depends on `mb-core` (domain types),
//! `mb-ml` (FinBERT ONNX inference) and `llm-pipeline` (LLM transport).

pub mod finbert;
pub mod fundamental;
pub mod fundamental_data;
pub mod indicators;
pub mod key_events;
pub mod news;
pub mod news_llm;
pub mod regime;
pub mod technical;

pub use finbert::FinBertSentimentService;
pub use fundamental::{
    CompanyRating, DividendMetrics, FinancialHealthMetrics, FundamentalAnalysis, GrowthMetrics,
    ProfitabilityMetrics, ValuationMetrics,
};
pub use fundamental_data::FundamentalDataService;
pub use news::{NewsAnalyzer, NewsArticle, NewsSentiment, Sentiment};
pub use news_llm::{DisabledSentiment, NewsItem, NewsLlmService, NewsSentimentAnalyzer};
pub use regime::{MarketRegime, RegimeDetector};
pub use technical::{
    BollingerValues, MacdValues, Recommendation, TechnicalAnalysis, TechnicalAnalyzer, Trend,
    VolumeAnalysis,
};

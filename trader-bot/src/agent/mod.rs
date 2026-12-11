pub mod calibration;
pub mod memory;
pub mod multi_agent;
pub mod research;
pub mod research_graph;
pub mod research_report;
pub mod research_store_redis;
pub mod trading_agent;

pub use calibration::PredictionTracker;
pub use memory::{DecisionMemory, DecisionRecord};
pub use research::ResearchAgent;
pub use research_report::{
    RESEARCH_REPORT_SCHEMA_VERSION, ResearchCatalyst, ResearchReport, ResearchSentiment,
    ResearchSource, ResearchStore,
};
pub use trading_agent::{
    Action, CurrentPosition, DecisionContext, LlmQuery, OllamaQuery, TimeHorizon, TradingAgent,
    TradingDecision,
};

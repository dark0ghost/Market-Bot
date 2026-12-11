//! Decision engine (`mb-decision`) plus the research pipeline (`mb-research`).
//!
//! Both are re-exported here so existing `trader_bot::agent::…` paths keep
//! working; the code itself lives in the workspace crates.

pub use mb_decision::agent::*;
pub use mb_research::{
    RESEARCH_REPORT_SCHEMA_VERSION, ResearchAgent, ResearchCatalyst, ResearchReport,
    ResearchSentiment, ResearchSource, ResearchStore, research_graph, research_report,
    research_store_redis,
};

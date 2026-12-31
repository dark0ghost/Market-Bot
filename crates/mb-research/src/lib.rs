//! Research pipeline (plan 08): the Perplexica-backed [`research::ResearchAgent`],
//! the multi-step LangGraph [`research_graph::ResearchGraphRunner`], the
//! [`research_report::ResearchReport`] schema and its stores (file-backed
//! [`research_report::ResearchStore`] and
//! [`research_store_redis::RedisReportStore`]).

pub mod config;
pub mod metrics;
pub mod research;
pub mod research_graph;
pub mod research_report;
pub mod research_store_redis;
pub mod retry;
pub mod signal_store;

pub use config::ResearchGraphConfig;
pub use metrics::{ResearchMetrics, ResearchSnapshot};
pub use research::ResearchAgent;
pub use research_graph::{ResearchGraph, ResearchGraphRunner};
pub use research_report::{
    RESEARCH_REPORT_SCHEMA_VERSION, ResearchCatalyst, ResearchReport, ResearchSentiment,
    ResearchSource, ResearchStore,
};
pub use research_store_redis::RedisReportStore;
pub use signal_store::{MemorySignalStore, RedisSignalStore, SignalSnapshot, SignalStore};

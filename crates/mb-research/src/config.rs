//! Research configuration shared with the bot config file.

use serde::{Deserialize, Serialize};

pub use mb_mcp::perplexica::PerplexicaConfig;

/// Multi-step research graph (plan 08 stage 1). Off by default: when enabled,
/// research runs as an in-process LangGraph StateGraph with in-memory
/// checkpoints and reports land in Redis.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ResearchGraphConfig {
    #[serde(default)]
    pub enabled: bool,
    /// Redis connection for reports; auth inline (`redis://:password@host:6379/1`).
    #[serde(default = "default_research_redis_url")]
    pub redis_url: String,
    /// Extra search rounds after the initial pass.
    #[serde(default = "default_research_max_refinements")]
    pub max_refinements: u32,
    /// Approximate token ceiling for one graph run.
    #[serde(default = "default_research_token_budget")]
    pub token_budget: i64,
    /// Daily token ceiling per ticker (plan 08 question 3 — proposed default;
    /// over-budget tickers decide without research for the rest of the day).
    #[serde(default = "default_research_tokens_per_day")]
    pub tokens_per_day: i64,
    /// Graph recursion limit (plan+search+assess steps per cycle).
    #[serde(default = "default_research_max_steps")]
    pub max_steps: u64,
    /// Reserved for SQLite checkpoints. Currently unused: langgraph 0.2.5's
    /// `sqlite` feature pins a vulnerable `libsqlite3-sys`, so the runner uses
    /// in-memory checkpoints (see `research_graph::ResearchGraphRunner`).
    #[serde(default = "default_research_checkpoint_db")]
    pub checkpoint_db: String,
}

fn default_research_redis_url() -> String {
    "redis://127.0.0.1:6379/1".to_string()
}
fn default_research_max_refinements() -> u32 {
    2
}
fn default_research_token_budget() -> i64 {
    24_000
}
fn default_research_tokens_per_day() -> i64 {
    60_000
}
fn default_research_max_steps() -> u64 {
    24
}

impl Default for ResearchGraphConfig {
    fn default() -> Self {
        ResearchGraphConfig {
            enabled: false,
            redis_url: default_research_redis_url(),
            max_refinements: default_research_max_refinements(),
            token_budget: default_research_token_budget(),
            tokens_per_day: default_research_tokens_per_day(),
            max_steps: default_research_max_steps(),
            checkpoint_db: default_research_checkpoint_db(),
        }
    }
}

fn default_research_checkpoint_db() -> String {
    "data/research_checkpoints.db".to_string()
}

//! Perplexica search settings (plan 09, stage D).
//!
//! The definition lives here so `mb-config` stays a leaf: feature crates
//! (`mb-mcp`, `mb-research`) take the config from this crate, not the other
//! way around.

use serde::{Deserialize, Serialize};

const DEFAULT_PERPLEXICA_URL: &str = "http://localhost:3000";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub provider_id: String,
    pub key: String,
}

/// Perplexica search settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerplexicaConfig {
    #[serde(default = "default_perplexica_url")]
    pub url: String,
    pub chat_model: ModelConfig,
    pub embedding_model: ModelConfig,
    /// How long a research result stays fresh, in minutes
    #[serde(default = "default_perplexica_ttl_minutes")]
    pub ttl_minutes: u64,
    /// Reach Perplexica through its MCP stdio server instead of REST.
    ///
    /// Off by default: REST works and the MCP path adds a child process. Turn
    /// it on when an external MCP agent has to reach Perplexica too.
    #[serde(default)]
    pub use_mcp: bool,
    /// Directory for `ResearchReport` JSON files (plan 08). Default: the
    /// `memory_path` directory of the first account that has one; `None`
    /// keeps reports in memory only.
    #[serde(default)]
    pub research_dir: Option<String>,
    /// Beyond this age a stored report counts as absent (minutes).
    #[serde(default = "default_report_max_age_minutes")]
    pub report_max_age_minutes: u64,
    /// Attempts per source call before it counts as failed (1 = no retries).
    #[serde(default = "default_retry_attempts")]
    pub retry_attempts: u32,
    /// First retry backoff in milliseconds; doubles on every next attempt.
    #[serde(default = "default_retry_backoff_ms")]
    pub retry_backoff_ms: u64,
}

fn default_retry_attempts() -> u32 {
    3
}

fn default_retry_backoff_ms() -> u64 {
    500
}

fn default_report_max_age_minutes() -> u64 {
    24 * 60
}

fn default_perplexica_url() -> String {
    DEFAULT_PERPLEXICA_URL.to_string()
}

const fn default_perplexica_ttl_minutes() -> u64 {
    15
}

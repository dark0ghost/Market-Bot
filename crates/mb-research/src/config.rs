//! Research and Perplexica settings (plan 09, stage D).
//!
//! The definitions live in `mb-config` (a leaf crate) — this module only
//! re-exports them, so `crate::config::…` paths inside `mb-research` and the
//! `mb_research::ResearchGraphConfig` re-export keep working.

pub use mb_config::{PerplexicaConfig, ResearchGraphConfig};

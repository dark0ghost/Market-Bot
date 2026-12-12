//! LLM pipeline primitives: the provider transport and reply parsing.
//!
//! Extracted from `trader-bot` (plan: "выделить llm pipeline в отдельный
//! крейт") so the dependency direction is enforced by the compiler: this crate
//! knows nothing about trading — prompts and domain types stay in `trader-bot`,
//! only transport (`OllamaProvider`, [`LlmProvider`]) and reply slicing
//! ([`extract_json_block`]) live here.

pub mod json;
pub mod provider;

pub use json::extract_json_block;
pub use provider::{LlmError, LlmMessage, LlmProvider, OllamaProvider};

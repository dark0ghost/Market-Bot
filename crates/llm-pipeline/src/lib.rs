//! LLM pipeline primitives: the provider transport and reply parsing.
//!
//! Extracted from `trader-bot` (plan: "выделить llm pipeline в отдельный
//! крейт") so the dependency direction is enforced by the compiler: this crate
//! knows nothing about trading — prompts and domain types stay in `trader-bot`,
//! only transport ([`ChatProvider`], [`OllamaProvider`],
//! [`OpenAiCompatibleProvider`]) and reply slicing
//! ([`extract_json_block`]) live here.

pub mod chained;
pub mod chat;
pub mod json;
pub mod metered;
pub mod openai_compatible;
pub mod provider;

pub use chained::ChainedProvider;
pub use chat::{
    ChatMessage, ChatProvider, ChatRequest, ChatResponse, ChatRole, LlmError, ResponseFormat,
    TokenUsage, strip_think_blocks,
};
pub use json::extract_json_block;
pub use metered::{MeteredChatProvider, MeteredSnapshot};
pub use openai_compatible::OpenAiCompatibleProvider;
pub use provider::{DEFAULT_CALL_TIMEOUT, OllamaProvider};

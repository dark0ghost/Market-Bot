pub mod client;
pub mod perplexica;
pub mod perplexica_mcp;

// The LLM transport and reply parsing moved to the dedicated `llm-pipeline`
// crate; re-exported here so `trader_bot::mcp::…` paths keep resolving.
pub use llm_pipeline::extract_json_block;
pub use llm_pipeline::{LlmError, LlmMessage, LlmProvider, OllamaProvider};

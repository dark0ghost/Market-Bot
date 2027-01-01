//! The provider-agnostic chat contract (plan 09, stage E).
//!
//! One trait — [`ChatProvider`] — behind which every transport hides: the
//! native [`OllamaProvider`](crate::OllamaProvider) and the OpenAI-compatible
//! [`OpenAiCompatibleProvider`] (llama.cpp, z.ai, OpenRouter). The `ollama_rs`
//! types do not cross this boundary; callers see [`ChatRequest`] /
//! [`ChatResponse`] / [`LlmError`] only.

use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Who speaks a [`ChatMessage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

/// One message of the chat prompt.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        ChatMessage {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        ChatMessage {
            role: ChatRole::User,
            content: content.into(),
        }
    }
}

/// How the model must shape its answer. `JsonSchema` carries the schema
/// value; transports that cannot enforce it degrade to plain JSON mode.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    #[default]
    Text,
    JsonObject,
    /// The value is the JSON Schema itself.
    JsonSchema(serde_json::Value),
}

/// Token accounting as reported by the provider, when it reports one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
    pub total_tokens: u32,
}

/// One chat call. `timeout` is mandatory: a hung provider must never stall
/// the trading loop (plan 09, stage B contract, carried over).
#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub response_format: ResponseFormat,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
    pub timeout: Duration,
}

impl ChatRequest {
    /// The shape every decision/sentiment caller uses: one user prompt, JSON
    /// object out.
    pub fn user_prompt(prompt: impl Into<String>, timeout: Duration) -> Self {
        ChatRequest {
            messages: vec![ChatMessage::user(prompt)],
            response_format: ResponseFormat::JsonObject,
            temperature: None,
            max_tokens: None,
            timeout,
        }
    }
}

/// One chat answer: the text, optional reasoning (never mixed into the
/// content the JSON parser sees), token usage, wall-clock latency and the
/// model that actually answered.
#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub content: String,
    pub reasoning: Option<String>,
    pub usage: Option<TokenUsage>,
    pub latency: Duration,
    pub model: String,
}

/// Why a chat call failed.
#[derive(Debug, Clone)]
pub enum LlmError {
    /// The per-request timeout ran out.
    Timeout,
    /// The provider asked to slow down; `retry_after_ms` from `Retry-After`.
    RateLimited { retry_after_ms: Option<u64> },
    /// A 5xx from the provider; retryable with backoff.
    Server { status: u16 },
    /// The provider answered, but not with a parseable completion.
    BadResponse(String),
    /// Everything else on the wire.
    Network(String),
}

impl std::fmt::Display for LlmError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LlmError::Timeout => write!(f, "llm call timed out"),
            LlmError::RateLimited {
                retry_after_ms: Some(ms),
            } => write!(f, "llm rate limited (retry after {ms} ms)"),
            LlmError::RateLimited {
                retry_after_ms: None,
            } => write!(f, "llm rate limited"),
            LlmError::Server { status } => write!(f, "llm server error ({status})"),
            LlmError::BadResponse(why) => write!(f, "llm bad response: {why}"),
            LlmError::Network(why) => write!(f, "llm network error: {why}"),
        }
    }
}

impl std::error::Error for LlmError {}

/// The chat port every transport implements and every caller holds as
/// `Arc<dyn ChatProvider>`.
#[async_trait::async_trait]
pub trait ChatProvider: Send + Sync {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError>;
    /// Provider label for logs and metrics (`ollama`, `llamacpp`, `zai`, ...).
    fn name(&self) -> &str;
}

/// Strips `<think>…</think>` reasoning blocks from a reply. Runs before
/// `extract_json_block`, so a thinking model's deliberation never breaks the
/// JSON extraction. An unclosed `<think>` (truncated answer) removes the rest
/// of the string — there is nothing usable after it.
pub fn strip_think_blocks(content: &str) -> String {
    let mut out = String::with_capacity(content.len());
    let mut rest = content;
    loop {
        let Some(open) = rest.find("<think>") else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..open]);
        let after = &rest[open + "<think>".len()..];
        match after.find("</think>") {
            Some(close) => rest = &after[close + "</think>".len()..],
            // Truncated thinking: nothing usable remains.
            None => return out,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn think_blocks_are_cut_out_whole() {
        let reply = "<think>maybe buy? no, wait</think>{\"action\":\"BUY\"}";
        assert_eq!(strip_think_blocks(reply), "{\"action\":\"BUY\"}");
    }

    #[test]
    fn multiline_think_blocks_and_prose_around_them_survive() {
        let reply = "sure.\n<think>\nline one\nline two\n</think>\n{\"a\":1}";
        assert_eq!(strip_think_blocks(reply), "sure.\n\n{\"a\":1}");
    }

    #[test]
    fn a_truncated_think_block_takes_the_rest_with_it() {
        assert_eq!(strip_think_blocks("<think>still think"), "");
        assert_eq!(strip_think_blocks("pre <think>mid"), "pre ");
    }

    #[test]
    fn a_plain_reply_passes_through_untouched() {
        assert_eq!(strip_think_blocks("{\"a\":1}"), "{\"a\":1}");
    }

    #[test]
    fn the_request_serializes_with_a_typed_format() {
        let req = ChatRequest {
            messages: vec![ChatMessage::system("be brief"), ChatMessage::user("hi")],
            response_format: ResponseFormat::JsonSchema(serde_json::json!({"type": "object"})),
            temperature: Some(0.2),
            max_tokens: Some(512),
            timeout: Duration::from_secs(5),
        };
        let value = serde_json::to_value(&req.messages).unwrap();
        assert_eq!(value[0]["role"], "system");
        let fmt = serde_json::to_value(&ResponseFormat::JsonObject).unwrap();
        assert_eq!(fmt["type"], "json_object");
    }
}

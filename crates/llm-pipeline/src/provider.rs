//! The chat transport: one request per call, no history kept.

use ollama_rs::Ollama;
use ollama_rs::error::OllamaError;
use ollama_rs::generation::chat::request::ChatMessageRequest;
use ollama_rs::generation::chat::{ChatMessage, ChatMessageResponse};
use ollama_rs::generation::parameters::FormatType;

/// Provider-agnostic chat port. Async methods in an inherent trait (edition
/// 2024 style, mirrors the original `trader-bot` definition).
#[allow(async_fn_in_trait)]
pub trait LlmProvider<T, E> {
    async fn send_message(&self, text: String) -> Result<T, E>;
}

pub type LlmError = OllamaError;
pub type LlmMessage = ChatMessageResponse;

/// Stateless Ollama chat client: one request per call, no history kept.
///
/// This used to hold a `Coordinator`, which accumulates every message. That grew
/// RAM and latency without bound and leaked one ticker's prompt into the next
/// ticker's decision — the model saw the previous instrument's data as context.
pub struct OllamaProvider {
    model: String,
    ollama: Ollama,
}

impl Clone for OllamaProvider {
    fn clone(&self) -> Self {
        OllamaProvider {
            model: self.model.clone(),
            ollama: self.ollama.clone(),
        }
    }
}

impl OllamaProvider {
    pub fn new(model: String, host: String, port: u16) -> Self {
        let ollama = Ollama::builder().host(host).port(port).build();
        OllamaProvider { model, ollama }
    }

    /// The request one `send_message` call puts on the wire. Exposed so a test can
    /// assert the payload carries exactly one message.
    fn request(&self, text: String) -> ChatMessageRequest {
        ChatMessageRequest::new(self.model.clone(), vec![ChatMessage::user(text)])
            .format(FormatType::Json)
    }

    /// Model name this provider is configured for.
    pub fn model(&self) -> &str {
        &self.model
    }
}

impl Default for OllamaProvider {
    fn default() -> Self {
        let model = std::env::var("OLLAMA_MODEL_NAME").unwrap_or_else(|_| "fin-expert".to_string());
        let host = "http://localhost".to_string();
        let port = 11434u16;
        Self::new(model, host, port)
    }
}

impl LlmProvider<LlmMessage, LlmError> for OllamaProvider {
    async fn send_message(&self, text: String) -> Result<ChatMessageResponse, OllamaError> {
        // `send_chat_messages` takes the request by value and keeps no history,
        // so each call is independent of every call before it.
        self.ollama.send_chat_messages(self.request(text)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two calls must not share history: the second request carries one message,
    /// not the first call's prompt plus the second.
    #[test]
    fn each_request_carries_exactly_one_message() {
        let provider =
            OllamaProvider::new("fin-expert".to_string(), "http://localhost".into(), 11434);

        let first = provider.request("Analyze SBER".to_string());
        let second = provider.request("Analyze GAZP".to_string());

        assert_eq!(first.messages.len(), 1);
        assert_eq!(second.messages.len(), 1);
        assert_eq!(second.messages[0].content, "Analyze GAZP");
        // The earlier prompt is nowhere in the later request.
        assert!(!second.messages[0].content.contains("SBER"));
    }

    #[test]
    fn provider_is_cheap_to_clone_without_shared_history() {
        let provider =
            OllamaProvider::new("fin-expert".to_string(), "http://localhost".into(), 11434);
        let clone = provider.clone();
        assert_eq!(clone.model(), "fin-expert");
        assert_eq!(provider.model(), "fin-expert");
    }
}

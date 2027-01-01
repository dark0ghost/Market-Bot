//! The chat transport: one request per call, no history kept.

use std::time::{Duration, Instant};

use ollama_rs::Ollama;
use ollama_rs::generation::chat::ChatMessage;
use ollama_rs::generation::chat::request::ChatMessageRequest;
use ollama_rs::generation::parameters::FormatType;
use ollama_rs::models::ModelOptions;
use tokio::time::timeout;

use crate::chat::{
    ChatProvider, ChatRequest, ChatResponse, LlmError as ChatLlmError, ResponseFormat,
};

/// Wall-clock budget for one LLM call, when nothing else is configured. A hung
/// Ollama must not stall the tick forever (plan 09, stage B).
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(120);

/// Stateless Ollama chat client: one request per call, no history kept.
///
/// This used to hold a `Coordinator`, which accumulates every message. That grew
/// RAM and latency without bound and leaked one ticker's prompt into the next
/// ticker's decision — the model saw the previous instrument's data as context.
pub struct OllamaProvider {
    model: String,
    ollama: Ollama,
    /// Wall-clock budget for one call; the call errors out (and the caller
    /// falls back to rule-based) when it runs out.
    timeout: Duration,
}

impl Clone for OllamaProvider {
    fn clone(&self) -> Self {
        OllamaProvider {
            model: self.model.clone(),
            ollama: self.ollama.clone(),
            timeout: self.timeout,
        }
    }
}

impl OllamaProvider {
    pub fn new(model: String, host: String, port: u16) -> Self {
        Self::with_timeout(model, host, port, DEFAULT_CALL_TIMEOUT)
    }

    /// Set the wall-clock budget for one call (plan 09, stage B).
    pub fn with_timeout(model: String, host: String, port: u16, timeout: Duration) -> Self {
        let ollama = Ollama::builder().host(host).port(port).build();
        OllamaProvider {
            model,
            ollama,
            timeout,
        }
    }

    /// The wall-clock budget for one call.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// Model name the provider was configured with.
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

/// The stage-E chat contract on top of the native Ollama transport.
#[async_trait::async_trait]
impl ChatProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, ChatLlmError> {
        let began = Instant::now();
        let messages: Vec<ChatMessage> = req
            .messages
            .iter()
            .map(|m| {
                let role = match m.role {
                    crate::chat::ChatRole::System => {
                        ollama_rs::generation::chat::MessageRole::System
                    }
                    crate::chat::ChatRole::User => ollama_rs::generation::chat::MessageRole::User,
                    crate::chat::ChatRole::Assistant => {
                        ollama_rs::generation::chat::MessageRole::Assistant
                    }
                };
                ChatMessage::new(role, m.content.clone())
            })
            .collect();
        let mut request = ChatMessageRequest::new(self.model.clone(), messages);
        // Ollama's `format: json` enforces valid JSON but not a schema; the
        // schema variant degrades to the same flag.
        if req.response_format != ResponseFormat::Text {
            request = request.format(FormatType::Json);
        }
        let mut options = ModelOptions::default();
        let mut with_options = false;
        if let Some(temperature) = req.temperature {
            options = options.temperature(temperature);
            with_options = true;
        }
        if let Some(max_tokens) = req.max_tokens {
            options = options.num_predict(max_tokens as i32);
            with_options = true;
        }
        if with_options {
            request = request.options(options);
        }

        let response = match timeout(req.timeout, self.ollama.send_chat_messages(request)).await {
            Ok(result) => result.map_err(|e| ChatLlmError::Network(e.to_string()))?,
            Err(_) => return Err(ChatLlmError::Timeout),
        };
        Ok(ChatResponse {
            content: response.message.content,
            reasoning: None,
            // ollama-rs does not surface token accounting on this call; the
            // OpenAI-compatible transport does (plan 09, stage E).
            usage: None,
            latency: began.elapsed(),
            model: self.model.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_is_cheap_to_clone_without_shared_history() {
        let provider =
            OllamaProvider::new("fin-expert".to_string(), "http://localhost".into(), 11434);
        let clone = provider.clone();
        assert_eq!(clone.model(), "fin-expert");
        assert_eq!(provider.model(), "fin-expert");
        assert_eq!(clone.timeout(), DEFAULT_CALL_TIMEOUT);
    }

    #[test]
    fn with_timeout_sets_the_budget() {
        let provider = OllamaProvider::with_timeout(
            "m".to_string(),
            "http://localhost".into(),
            11434,
            Duration::from_secs(5),
        );
        assert_eq!(provider.timeout(), Duration::from_secs(5));
    }

    /// A server on an ephemeral port that accepts connections and never
    /// answers: exactly what a hung Ollama looks like from the outside.
    /// Returns the port to point the provider at.
    async fn hung_server() -> u16 {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        // Accept connections and hold the sockets open without ever reading or
        // answering: the request hangs until the caller's timeout fires.
        tokio::spawn(async move {
            let mut kept = Vec::new();
            loop {
                if let Ok((socket, _)) = listener.accept().await {
                    kept.push(socket);
                }
            }
        });
        port
    }

    #[tokio::test]
    async fn a_hung_ollama_times_out_instead_of_stalling() {
        let port = hung_server().await;
        let provider = OllamaProvider::with_timeout(
            "test".to_string(),
            "http://127.0.0.1".to_string(),
            port,
            Duration::from_millis(300),
        );
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            provider.chat(crate::chat::ChatRequest::user_prompt(
                "ping",
                Duration::from_millis(300),
            )),
        )
        .await
        .expect("the call must return, not hang forever")
        .expect_err("a hung server must not answer");
        assert!(matches!(err, ChatLlmError::Timeout), "{err}");
    }
}

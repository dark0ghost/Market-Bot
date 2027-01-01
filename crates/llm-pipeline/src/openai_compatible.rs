//! OpenAI-compatible chat transport (plan 09, stage E): one implementation
//! for llama.cpp (`llama-server`), z.ai and OpenRouter — everything that
//! speaks `POST {base_url}/chat/completions` with `choices[0].message`.
//!
//! Behaviour the plan demands:
//! - Bearer auth from env (the key never appears in the config file),
//! - `response_format` sent only within the model's declared capabilities,
//! - `429` honoured with `Retry-After`, `5xx` retried with backoff + jitter,
//! - `reasoning_content` captured separately — it never reaches the JSON
//!   parser (callers additionally run [`crate::strip_think_blocks`]).

use crate::chat::{
    ChatProvider, ChatRequest, ChatResponse, ChatRole, LlmError, ResponseFormat, TokenUsage,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Retry budget for 429/5xx: two retries on top of the first attempt.
const MAX_ATTEMPTS: u32 = 3;
/// First backoff step for 5xx; doubles each retry.
const BACKOFF_BASE_MS: u64 = 250;

pub struct OpenAiCompatibleProvider {
    name: String,
    /// Everything up to `/chat/completions`, e.g. `http://llamacpp:9931/v1`.
    base_url: String,
    model: String,
    api_key: Option<String>,
    /// Send `response_format` at all (some gateways reject the field).
    response_format_supported: bool,
    /// Send `response_format: json_schema` (llama.cpp does, z.ai/OpenRouter
    /// vary by model); without it the schema degrades to `json_object`.
    json_schema_supported: bool,
    client: reqwest::Client,
}

impl OpenAiCompatibleProvider {
    pub fn new(
        name: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        OpenAiCompatibleProvider {
            name: name.into(),
            base_url: base_url.into(),
            model: model.into(),
            api_key: None,
            response_format_supported: true,
            json_schema_supported: false,
            client: reqwest::Client::new(),
        }
    }

    /// Bearer token (read from env by the config loader, never a literal).
    pub fn with_api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    /// Declared response-format capabilities of the target model.
    pub fn with_response_format_capabilities(
        mut self,
        response_format: bool,
        json_schema: bool,
    ) -> Self {
        self.response_format_supported = response_format;
        self.json_schema_supported = json_schema;
        self
    }

    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url.trim_end_matches('/'))
    }

    fn payload(&self, req: &ChatRequest) -> Value {
        let messages: Vec<Value> = req
            .messages
            .iter()
            .map(|m| {
                json!({
                    "role": match m.role {
                        ChatRole::System => "system",
                        ChatRole::User => "user",
                        ChatRole::Assistant => "assistant",
                    },
                    "content": m.content,
                })
            })
            .collect();
        let mut payload = json!({
            "model": self.model,
            "messages": messages,
        });
        match (&req.response_format, self.response_format_supported) {
            (ResponseFormat::JsonObject, true) => {
                payload["response_format"] = json!({"type": "json_object"});
            }
            (ResponseFormat::JsonSchema(schema), true) => {
                let inner = if self.json_schema_supported {
                    json!({
                        "type": "json_schema",
                        "json_schema": {
                            "name": "response",
                            "strict": true,
                            "schema": schema,
                        }
                    })
                } else {
                    json!({"type": "json_object"})
                };
                payload["response_format"] = inner;
            }
            _ => {}
        }
        if let Some(temperature) = req.temperature {
            payload["temperature"] = json!(temperature);
        }
        if let Some(max_tokens) = req.max_tokens {
            payload["max_tokens"] = json!(max_tokens);
        }
        payload
    }

    /// Backoff with jitter: 250 ms doubling, ±60 ms of jitter from the clock
    /// so a fleet of bots does not retry in lockstep.
    fn backoff_ms(attempt: u32) -> u64 {
        let base = BACKOFF_BASE_MS * 2u64.saturating_pow(attempt.saturating_sub(1));
        let jitter = (Instant::now().elapsed().subsec_nanos() as u64) % 60;
        base.saturating_add(jitter)
    }

    async fn retry_pause(&self, attempt: u32, retry_after_ms: Option<u64>) {
        let ms = retry_after_ms.unwrap_or_else(|| Self::backoff_ms(attempt));
        tokio::time::sleep(Duration::from_millis(ms.min(30_000))).await;
    }
}

#[async_trait::async_trait]
impl ChatProvider for OpenAiCompatibleProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        let began = Instant::now();
        let payload = self.payload(&req);
        let mut attempt = 0;
        loop {
            attempt += 1;
            let mut call = self
                .client
                .post(self.endpoint())
                .json(&payload)
                .timeout(req.timeout);
            if let Some(key) = &self.api_key {
                call = call.bearer_auth(key);
            }
            let response = call.send().await.map_err(|e| {
                if e.is_timeout() {
                    LlmError::Timeout
                } else {
                    LlmError::Network(e.to_string())
                }
            })?;

            let status = response.status();
            if status.as_u16() == 429 {
                let retry_after_ms = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .map(|secs| secs.saturating_mul(1000));
                if attempt >= MAX_ATTEMPTS {
                    return Err(LlmError::RateLimited { retry_after_ms });
                }
                self.retry_pause(attempt, retry_after_ms).await;
                continue;
            }
            if status.is_server_error() {
                if attempt >= MAX_ATTEMPTS {
                    return Err(LlmError::Server {
                        status: status.as_u16(),
                    });
                }
                self.retry_pause(attempt, None).await;
                continue;
            }
            if !status.is_success() {
                let body = response.text().await.unwrap_or_default();
                return Err(LlmError::BadResponse(format!(
                    "status {status}: {}",
                    body.chars().take(200).collect::<String>()
                )));
            }

            let body: Value = response
                .json()
                .await
                .map_err(|e| LlmError::BadResponse(format!("body is not JSON: {e}")))?;
            let message = body
                .get("choices")
                .and_then(|c| c.get(0))
                .and_then(|c| c.get("message"))
                .ok_or_else(|| LlmError::BadResponse("no choices[0].message".into()))?;
            let content = message
                .get("content")
                .and_then(|c| c.as_str())
                .unwrap_or_default()
                .to_string();
            let reasoning = message
                .get("reasoning_content")
                .and_then(|c| c.as_str())
                .map(str::to_string);
            let usage = body.get("usage").map(|u| TokenUsage {
                prompt_tokens: u["prompt_tokens"].as_u64().unwrap_or(0) as u32,
                completion_tokens: u["completion_tokens"].as_u64().unwrap_or(0) as u32,
                total_tokens: u["total_tokens"].as_u64().unwrap_or(0) as u32,
            });
            let model = body
                .get("model")
                .and_then(|m| m.as_str())
                .unwrap_or(&self.model)
                .to_string();
            return Ok(ChatResponse {
                content,
                reasoning,
                usage,
                latency: began.elapsed(),
                model,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::ChatMessage;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    /// A minimal HTTP responder: answers every request with the canned
    /// status/headers/body after an optional delay, and records the last
    /// request body for assertions. No HTTP-server dependency.
    struct Stub {
        status: &'static str,
        headers: Vec<(&'static str, String)>,
        body: String,
        delay_ms: u64,
        requests: Arc<Mutex<Vec<Value>>>,
    }

    impl Stub {
        async fn spawn(
            self,
        ) -> (
            String,
            Arc<Mutex<Vec<Value>>>,
            tokio::sync::oneshot::Receiver<()>,
        ) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::clone(&self.requests);
            let requests_for_task = Arc::clone(&requests);
            let (done_tx, done_rx) = tokio::sync::oneshot::channel();
            let Stub {
                status,
                headers,
                body,
                delay_ms,
                requests: _,
            } = self;
            tokio::spawn(async move {
                let requests = requests_for_task;
                loop {
                    let (mut socket, _) = match listener.accept().await {
                        Ok(x) => x,
                        Err(_) => break,
                    };
                    let requests = Arc::clone(&requests);
                    let headers = headers.clone();
                    let body = body.clone();
                    tokio::spawn(async move {
                        // Read until the end of headers, then the body per
                        // Content-Length (we only need it captured, not parsed).
                        let mut buf = Vec::new();
                        loop {
                            let mut chunk = [0u8; 4096];
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                let head = String::from_utf8_lossy(&buf);
                                if let Some(len) = head
                                    .split("\r\n")
                                    .find_map(|l| {
                                        l.to_ascii_lowercase()
                                            .strip_prefix("content-length:")
                                            .map(|v| v.trim().parse::<usize>().ok())
                                    })
                                    .flatten()
                                {
                                    let body_start =
                                        buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                                    if buf.len() >= body_start + len {
                                        break;
                                    }
                                }
                            }
                        }
                        if let Ok(text) = String::from_utf8(buf.clone())
                            && let Some(rest) = text.split("\r\n\r\n").nth(1)
                            && let Ok(value) = serde_json::from_str::<Value>(rest)
                        {
                            requests.lock().unwrap().push(value);
                        }
                        if delay_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        }
                        let mut response = format!(
                            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n",
                            body.len()
                        );
                        for (name, value) in &headers {
                            response.push_str(&format!("{name}: {value}\r\n"));
                        }
                        response.push_str("\r\n");
                        response.push_str(&body);
                        let _ = socket.write_all(response.as_bytes()).await;
                    });
                }
                let _ = done_tx.send(());
            });
            (format!("http://{addr}"), requests, done_rx)
        }
    }

    fn glm_success_body() -> &'static str {
        // GLM contract: choices[0].message{content, reasoning_content},
        // usage, the model that actually answered.
        r#"{
            "choices": [{
                "message": {
                    "role": "assistant",
                    "content": "{\"action\":\"BUY\"}",
                    "reasoning_content": "the price broke the resistance"
                }
            }],
            "usage": {"prompt_tokens": 310, "completion_tokens": 42, "total_tokens": 352},
            "model": "glm-5.4"
        }"#
    }

    async fn provider_at(base_url: &str) -> OpenAiCompatibleProvider {
        OpenAiCompatibleProvider::new("zai", base_url, "glm-5.4")
            .with_api_key("test-key")
            .with_response_format_capabilities(true, true)
    }

    #[tokio::test]
    async fn success_parses_content_reasoning_usage_and_model() {
        let stub = Stub {
            status: "200 OK",
            headers: vec![],
            body: glm_success_body().to_string(),
            delay_ms: 0,
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (base_url, requests, _done) = stub.spawn().await;
        let provider = provider_at(&base_url).await;

        let req = ChatRequest::user_prompt("decide", Duration::from_secs(5));
        let response = provider.chat(req).await.expect("a 200 answers");
        assert_eq!(response.content, "{\"action\":\"BUY\"}");
        assert_eq!(
            response.reasoning.as_deref(),
            Some("the price broke the resistance")
        );
        let usage = response.usage.expect("GLM reports tokens");
        assert_eq!((usage.prompt_tokens, usage.completion_tokens), (310, 42));
        assert_eq!(usage.total_tokens, 352);
        assert_eq!(response.model, "glm-5.4");

        // The wire shape: bearer auth, the model, messages and the JSON mode.
        let sent = requests
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("request captured");
        assert_eq!(sent["model"], "glm-5.4");
        assert_eq!(sent["messages"][0]["role"], "user");
        assert_eq!(sent["messages"][0]["content"], "decide");
        // The user_prompt helper asks for a JSON object; with full
        // capabilities the explicit schema variant is also on the wire (next
        // request below).
        assert_eq!(sent["response_format"]["type"], "json_object");

        // An explicit JsonSchema request with both capabilities on sends the
        // strict schema envelope.
        let schema_req = ChatRequest {
            messages: vec![ChatMessage::user("decide")],
            response_format: ResponseFormat::JsonSchema(serde_json::json!({"type": "object"})),
            temperature: None,
            max_tokens: None,
            timeout: Duration::from_secs(5),
        };
        let _ = provider
            .chat(schema_req)
            .await
            .expect("schema call answers");
        let sent = requests.lock().unwrap().last().cloned().unwrap();
        assert_eq!(sent["response_format"]["type"], "json_schema");
        assert_eq!(sent["response_format"]["json_schema"]["strict"], true);
    }

    /// OpenRouter contract: same choices/usage fields, no reasoning_content.
    #[tokio::test]
    async fn the_openrouter_reply_shape_parses_without_reasoning() {
        let stub = Stub {
            status: "200 OK",
            headers: vec![],
            body: r#"{
                "choices": [{"message": {"role": "assistant", "content": "{\"action\":\"HOLD\"}"}}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
                "model": "openrouter/glm-5.4"
            }"#
            .to_string(),
            delay_ms: 0,
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (base_url, _requests, _done) = stub.spawn().await;
        let provider = provider_at(&base_url).await;
        let response = provider
            .chat(ChatRequest::user_prompt("decide", Duration::from_secs(5)))
            .await
            .expect("a 200 answers");
        assert_eq!(response.content, "{\"action\":\"HOLD\"}");
        assert!(response.reasoning.is_none());
        assert_eq!(response.usage.unwrap().total_tokens, 15);
    }

    /// A 429 with Retry-After delays the retry; the second attempt succeeds.
    #[tokio::test]
    async fn a_429_is_honoured_and_retried() {
        let counter = Arc::new(Mutex::new(0u32));
        let counter2 = Arc::clone(&counter);
        // First request → 429, second → 200.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut first = true;
            loop {
                let (mut socket, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let mut buf = vec![0u8; 8192];
                let _ = socket.read(&mut buf).await;
                let response: String = if first {
                    first = false;
                    "HTTP/1.1 429 Too Many Requests\r\nretry-after: 1\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                        .to_string()
                } else {
                    let body = glm_success_body();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                *counter2.lock().unwrap() += 1;
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        let provider = provider_at(&format!("http://{addr}")).await;
        let response = provider
            .chat(ChatRequest::user_prompt("decide", Duration::from_secs(10)))
            .await
            .expect("the retry succeeds");
        assert_eq!(response.content, "{\"action\":\"BUY\"}");
        assert_eq!(*counter.lock().unwrap(), 2, "exactly one retry happened");
    }

    /// Persistent 5xx exhausts the retry budget and surfaces Server.
    #[tokio::test]
    async fn persistent_5xx_ends_as_a_server_error() {
        let stub = Stub {
            status: "500 Internal Server Error",
            headers: vec![],
            body: "{}".to_string(),
            delay_ms: 0,
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (base_url, _requests, _done) = stub.spawn().await;
        let provider = provider_at(&base_url).await;
        let err = provider
            .chat(ChatRequest::user_prompt("decide", Duration::from_secs(5)))
            .await
            .expect_err("a dead provider errors");
        assert!(matches!(err, LlmError::Server { status: 500 }), "{err}");
    }

    /// A reply that arrives after the per-request budget is a Timeout.
    #[tokio::test]
    async fn a_slow_reply_is_a_timeout() {
        let stub = Stub {
            status: "200 OK",
            headers: vec![],
            body: glm_success_body().to_string(),
            delay_ms: 400,
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (base_url, _requests, _done) = stub.spawn().await;
        let provider = provider_at(&base_url).await;
        let err = provider
            .chat(ChatRequest::user_prompt(
                "decide",
                Duration::from_millis(150),
            ))
            .await
            .expect_err("past the budget");
        assert!(matches!(err, LlmError::Timeout), "{err}");
    }

    /// A truncated / non-JSON reply is a BadResponse, not a panic.
    #[tokio::test]
    async fn a_truncated_reply_is_a_bad_response() {
        let stub = Stub {
            status: "200 OK",
            headers: vec![],
            body: "{\"choices\": [{\"mess".to_string(),
            delay_ms: 0,
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (base_url, _requests, _done) = stub.spawn().await;
        let provider = provider_at(&base_url).await;
        let err = provider
            .chat(ChatRequest::user_prompt("decide", Duration::from_secs(5)))
            .await
            .expect_err("a truncated body");
        assert!(matches!(err, LlmError::BadResponse(_)), "{err}");
    }

    /// Without the json-schema capability the schema degrades to json_object.
    #[tokio::test]
    async fn the_schema_degrades_without_the_capability() {
        let stub = Stub {
            status: "200 OK",
            headers: vec![],
            body: glm_success_body().to_string(),
            delay_ms: 0,
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (base_url, requests, _done) = stub.spawn().await;
        let provider = OpenAiCompatibleProvider::new("llamacpp", &base_url, "fin-expert")
            .with_response_format_capabilities(true, false);
        let _ = provider
            .chat(ChatRequest::user_prompt("decide", Duration::from_secs(5)))
            .await;
        let sent = requests.lock().unwrap().last().cloned().unwrap();
        assert_eq!(sent["response_format"]["type"], "json_object");
    }
}

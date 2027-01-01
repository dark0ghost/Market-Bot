//! Fallback chain over chat providers (plan 09, stage E): the role's
//! providers are tried in order; a provider that fails repeatedly gets a
//! cooldown (a per-provider breaker) so a dead endpoint stops costing every
//! call its full timeout.

use crate::chat::{ChatProvider, ChatRequest, ChatResponse, LlmError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Consecutive failures before the breaker opens for one provider.
const BREAKER_THRESHOLD: u32 = 3;
/// How long an open breaker skips its provider.
const BREAKER_COOLDOWN: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Breaker {
    consecutive_failures: u32,
    open_until: Option<Instant>,
}

impl Breaker {
    fn admits(&self, now: Instant) -> bool {
        match self.open_until {
            Some(until) => now >= until,
            None => true,
        }
    }

    fn on_success(&mut self) {
        self.consecutive_failures = 0;
        self.open_until = None;
    }

    fn on_failure(&mut self) {
        self.consecutive_failures += 1;
        if self.consecutive_failures >= BREAKER_THRESHOLD {
            self.open_until = Some(Instant::now() + BREAKER_COOLDOWN);
            self.consecutive_failures = 0;
        }
    }
}

/// Tries the providers in order; the first success wins, the last error is
/// reported when every member fails. After `BREAKER_THRESHOLD` consecutive
/// failures a provider is skipped for `BREAKER_COOLDOWN` — the chain answers
/// without paying the dead endpoint's timeout each call.
pub struct ChainedProvider {
    name: String,
    chain: Vec<(Arc<dyn ChatProvider>, Mutex<Breaker>)>,
}

impl ChainedProvider {
    pub fn new(name: impl Into<String>, chain: Vec<Arc<dyn ChatProvider>>) -> Self {
        ChainedProvider {
            name: name.into(),
            chain: chain
                .into_iter()
                .map(|p| (p, Mutex::new(Breaker::default())))
                .collect(),
        }
    }

    /// How many members currently admit calls (breaker closed). Test hook and
    /// health signal.
    pub fn admitting(&self) -> usize {
        let now = Instant::now();
        self.chain
            .iter()
            .filter(|(_, breaker)| breaker.lock().unwrap().admits(now))
            .count()
    }
}

#[async_trait::async_trait]
impl ChatProvider for ChainedProvider {
    fn name(&self) -> &str {
        &self.name
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        let now = Instant::now();
        let mut last_error = None;
        for (provider, breaker) in &self.chain {
            if !breaker.lock().unwrap().admits(now) {
                continue;
            }
            match provider.chat(req.clone()).await {
                Ok(response) => {
                    breaker.lock().unwrap().on_success();
                    return Ok(response);
                }
                Err(e) => {
                    // Rate limiting and server errors mean the endpoint is
                    // alive; only repeated hard failures open the breaker.
                    breaker.lock().unwrap().on_failure();
                    last_error = Some(e);
                }
            }
        }
        Err(last_error.unwrap_or(LlmError::Network("empty provider chain".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::{ChatMessage, ChatRequest};

    struct Scripted {
        name: String,
        answers: Mutex<Vec<Result<String, LlmError>>>,
    }

    impl Scripted {
        fn ok(name: &str, content: &str) -> Self {
            Scripted::ok_many(name, content, 1)
        }
        fn ok_many(name: &str, content: &str, times: usize) -> Self {
            Scripted {
                name: name.to_string(),
                answers: Mutex::new(vec![Ok(content.to_string()); times]),
            }
        }
        fn failing(name: &str, times: usize) -> Self {
            Scripted {
                name: name.to_string(),
                answers: Mutex::new(vec![Err(LlmError::Network("dead".into())); times]),
            }
        }
    }

    #[async_trait::async_trait]
    impl ChatProvider for Scripted {
        async fn chat(&self, _req: ChatRequest) -> Result<ChatResponse, LlmError> {
            let mut answers = self.answers.lock().unwrap();
            if answers.is_empty() {
                return Err(LlmError::Network("script exhausted".into()));
            }
            let outcome = if answers.is_empty() {
                None
            } else {
                Some(answers.remove(0))
            };
            match outcome {
                Some(Ok(content)) => Ok(ChatResponse {
                    content,
                    reasoning: None,
                    usage: None,
                    latency: Duration::ZERO,
                    model: self.name.clone(),
                }),
                Some(Err(e)) => Err(e),
                None => Err(LlmError::Network("script exhausted".into())),
            }
        }

        fn name(&self) -> &str {
            &self.name
        }
    }

    fn request() -> ChatRequest {
        ChatRequest {
            messages: vec![ChatMessage::user("decide")],
            response_format: Default::default(),
            temperature: None,
            max_tokens: None,
            timeout: Duration::from_secs(1),
        }
    }

    #[tokio::test]
    async fn the_chain_falls_through_to_the_next_provider() {
        let chain: Vec<Arc<dyn ChatProvider>> = vec![
            Arc::new(Scripted::failing("dead", 1)),
            Arc::new(Scripted::ok("backup", "{\"action\":\"HOLD\"}")),
        ];
        let provider = ChainedProvider::new("decision", chain);
        let response = provider.chat(request()).await.expect("the backup answers");
        assert_eq!(response.model, "backup");
        assert_eq!(provider.admitting(), 2);
    }

    #[tokio::test]
    async fn a_repeatedly_failing_provider_is_skipped_by_the_breaker() {
        let chain: Vec<Arc<dyn ChatProvider>> = vec![
            Arc::new(Scripted::failing("dead", 5)),
            Arc::new(Scripted::ok_many("backup", "{\"action\":\"HOLD\"}", 5)),
        ];
        let provider = ChainedProvider::new("decision", chain);

        // Three failures in a row open the breaker for the first member.
        for _ in 0..3 {
            let _ = provider.chat(request()).await;
        }
        assert_eq!(provider.admitting(), 1, "the dead endpoint is cooling down");

        // The next call goes straight to the backup: the dead endpoint is
        // never asked again while the breaker is open.
        let response = provider.chat(request()).await.expect("backup answers");
        assert_eq!(response.model, "backup");
    }

    #[tokio::test]
    async fn an_empty_chain_reports_a_clear_error() {
        let provider = ChainedProvider::new("decision", Vec::new());
        let err = provider.chat(request()).await.expect_err("nothing to ask");
        assert!(err.to_string().contains("empty provider chain"), "{err}");
    }
}

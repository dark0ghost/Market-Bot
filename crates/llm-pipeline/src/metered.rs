//! A wrapper that measures what a provider actually did (plan 09, stage E):
//! call counts, errors, a latency ring for p50/p95 and the token accounting
//! when the provider reports it. The `--llm` provider evaluation and the
//! future health wiring read [`MeteredChatProvider::snapshot`].

use crate::chat::{ChatProvider, ChatRequest, ChatResponse, LlmError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Latency ring size per provider; enough for a stable p95.
const LATENCY_SAMPLES: usize = 1024;

#[derive(Default)]
pub struct MeterStats {
    pub calls: u64,
    pub errors: u64,
    pub latencies: Vec<Duration>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Wraps any [`ChatProvider`] and records every call.
pub struct MeteredChatProvider {
    inner: Arc<dyn ChatProvider>,
    stats: Mutex<MeterStats>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MeteredSnapshot {
    pub provider: String,
    pub calls: u64,
    pub errors: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

impl MeteredChatProvider {
    pub fn new(inner: Arc<dyn ChatProvider>) -> Self {
        MeteredChatProvider {
            inner,
            stats: Mutex::new(MeterStats::default()),
        }
    }

    pub fn snapshot(&self) -> MeteredSnapshot {
        let stats = self.stats.lock().unwrap();
        let mut latencies: Vec<u128> = stats.latencies.iter().map(|d| d.as_millis()).collect();
        latencies.sort_unstable();
        let pick = |ratio: usize| -> u64 {
            if latencies.is_empty() {
                0
            } else {
                let rank = (latencies.len() * ratio).div_ceil(100);
                latencies[rank.saturating_sub(1).min(latencies.len() - 1)] as u64
            }
        };
        MeteredSnapshot {
            provider: self.inner.name().to_string(),
            calls: stats.calls,
            errors: stats.errors,
            p50_ms: pick(50),
            p95_ms: pick(95),
            prompt_tokens: stats.prompt_tokens,
            completion_tokens: stats.completion_tokens,
        }
    }
}

#[async_trait::async_trait]
impl ChatProvider for MeteredChatProvider {
    fn name(&self) -> &str {
        self.inner.name()
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse, LlmError> {
        let began = Instant::now();
        let outcome = self.inner.chat(req).await;
        let mut stats = self.stats.lock().unwrap();
        stats.calls += 1;
        if outcome.is_err() {
            stats.errors += 1;
        }
        stats.latencies.push(began.elapsed());
        while stats.latencies.len() > LATENCY_SAMPLES {
            stats.latencies.remove(0);
        }
        if let Ok(response) = &outcome
            && let Some(usage) = response.usage
        {
            stats.prompt_tokens += usage.prompt_tokens as u64;
            stats.completion_tokens += usage.completion_tokens as u64;
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Counting {
        calls: AtomicUsize,
        fail_first: bool,
    }

    #[async_trait::async_trait]
    impl ChatProvider for Counting {
        async fn chat(&self, _req: ChatRequest) -> Result<ChatResponse, LlmError> {
            let n = self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_first && n == 0 {
                return Err(LlmError::Network("boom".into()));
            }
            Ok(ChatResponse {
                content: "{}".into(),
                reasoning: None,
                usage: Some(crate::chat::TokenUsage {
                    prompt_tokens: 100,
                    completion_tokens: 20,
                    total_tokens: 120,
                }),
                latency: Duration::from_millis(10),
                model: "counting".into(),
            })
        }

        fn name(&self) -> &str {
            "counting"
        }
    }

    #[tokio::test]
    async fn the_meter_counts_calls_errors_and_tokens() {
        let inner = Arc::new(Counting {
            calls: AtomicUsize::new(0),
            fail_first: true,
        });
        let meter = Arc::new(MeteredChatProvider::new(inner));
        let _ = meter
            .chat(ChatRequest::user_prompt("a", Duration::from_secs(1)))
            .await;
        let response = meter
            .chat(ChatRequest::user_prompt("b", Duration::from_secs(1)))
            .await
            .unwrap();

        assert_eq!(response.content, "{}");
        let snap = meter.snapshot();
        assert_eq!(snap.calls, 2);
        assert_eq!(snap.errors, 1);
        assert_eq!(
            snap.prompt_tokens, 100,
            "only the answered call reports usage"
        );
        assert_eq!(snap.completion_tokens, 20);
        assert_eq!(snap.provider, "counting");
    }
}

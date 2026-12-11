//! Market research via Perplexica.
//!
//! Runs the three Perplexica lookups (company info, latest news, analyst
//! ratings) concurrently and hands the merged text to the LLM alongside the
//! FinBERT news signal. Results are cached per ticker so a tick that repeats
//! within the TTL costs nothing.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::PerplexicaConfig;
use crate::mcp::perplexica::PerplexicaSearcher;
use crate::mcp::perplexica_mcp::PerplexicaMcpClient;

/// Parallel Perplexica research with a per-ticker TTL cache
pub struct ResearchAgent {
    /// REST transport (the default).
    searcher: PerplexicaSearcher,
    /// MCP transport; when set it replaces `searcher` (see [`Self::with_mcp`]).
    mcp: Option<PerplexicaMcpClient>,
    ttl: Duration,
    // ponytail: кэш в памяти без вытеснения — на десятки тикеров в конфиге
    // это единицы килобайт; перейти на Redis, если тикеров станут сотни.
    cache: Mutex<HashMap<String, (Instant, String)>>,
}

impl ResearchAgent {
    pub fn new(config: &PerplexicaConfig) -> Self {
        ResearchAgent {
            searcher: PerplexicaSearcher::with_url(
                &config.url,
                config.chat_model.clone(),
                config.embedding_model.clone(),
            ),
            mcp: None,
            ttl: Duration::from_secs(config.ttl_minutes * 60),
            cache: Mutex::new(HashMap::new()),
        }
    }

    /// Same, but research runs through the Perplexica MCP stdio server.
    ///
    /// Falls back to REST when the server cannot be started: a broken optional
    /// transport must not take the researcher down with it, and the REST path
    /// answers the same questions through the same helpers.
    pub async fn with_mcp(config: &PerplexicaConfig) -> Self {
        let mut agent = Self::new(config);
        match PerplexicaMcpClient::connect(&config.url, &config.chat_model, &config.embedding_model)
            .await
        {
            Ok(client) => {
                log::info!("Perplexica: using MCP transport ({})", client.server_name());
                agent.mcp = Some(client);
            }
            Err(e) => log::warn!("Perplexica MCP unavailable ({e}), falling back to REST"),
        }
        agent
    }

    /// Collect market context for one instrument.
    ///
    /// Returns `None` when every lookup failed — the caller then decides
    /// without research rather than not deciding at all.
    pub async fn research(&self, ticker: &str, company_name: &str) -> Option<String> {
        if let Some(hit) = self.cached(ticker) {
            log::debug!("Perplexica: cache hit for {}", ticker);
            return Some(hit);
        }

        log::debug!("Perplexica: researching {} ({})", ticker, company_name);
        let (company, news, ratings) = match &self.mcp {
            Some(mcp) => {
                tokio::join!(
                    mcp.search_company_info(ticker, company_name),
                    mcp.search_latest_news(ticker),
                    mcp.search_analyst_ratings(ticker, company_name),
                )
            }
            None => {
                tokio::join!(
                    self.searcher
                        .search_company_info(ticker.to_string(), company_name.to_string()),
                    self.searcher.search_latest_news(ticker.to_string()),
                    self.searcher
                        .search_analyst_ratings(ticker.to_string(), company_name.to_string()),
                )
            }
        };

        let merged = merge(vec![
            ("company info", company),
            ("latest news", news),
            ("analyst ratings", ratings),
        ])?;
        self.store(ticker, &merged);
        Some(merged)
    }

    fn cached(&self, ticker: &str) -> Option<String> {
        // Lock is released before any await — never hold it across one.
        let cache = self.cache.lock().ok()?;
        let (stamp, text) = cache.get(ticker)?;
        (stamp.elapsed() < self.ttl).then(|| text.clone())
    }

    fn store(&self, ticker: &str, text: &str) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(ticker.to_string(), (Instant::now(), text.to_string()));
        }
    }
}

/// Join the fragments that came back; log and drop the ones that did not.
fn merge(parts: Vec<(&str, Result<String>)>) -> Option<String> {
    let mut collected = Vec::new();
    for (label, part) in parts {
        match part {
            Ok(text) if !text.trim().is_empty() => collected.push(text),
            Ok(_) => log::debug!("Perplexica: {} returned nothing", label),
            Err(e) => log::warn!("Perplexica: {} failed: {}", label, e),
        }
    }

    if collected.is_empty() {
        None
    } else {
        Some(collected.join("\n\n"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::perplexica::ModelConfig;

    fn config(ttl_minutes: u64) -> PerplexicaConfig {
        PerplexicaConfig {
            url: "http://localhost:3000".to_string(),
            chat_model: ModelConfig {
                provider_id: "ollama".to_string(),
                key: "fin-expert".to_string(),
            },
            embedding_model: ModelConfig {
                provider_id: "ollama".to_string(),
                key: "nomic-embed-text".to_string(),
            },
            ttl_minutes,
            use_mcp: false,
        }
    }

    // ─── merge ────────────────────────────────────────────────────────

    #[test]
    fn merge_joins_all_successful_parts() {
        let merged = merge(vec![
            ("a", Ok("first".to_string())),
            ("b", Ok("second".to_string())),
        ])
        .expect("two successes must merge");

        assert!(merged.contains("first"));
        assert!(merged.contains("second"));
    }

    #[test]
    fn merge_survives_partial_failure() {
        let merged = merge(vec![
            ("company info", Err(anyhow::anyhow!("timeout"))),
            ("latest news", Ok("news body".to_string())),
            ("analyst ratings", Err(anyhow::anyhow!("502"))),
        ])
        .expect("one success is enough");

        assert_eq!(merged, "news body");
    }

    #[test]
    fn merge_returns_none_when_everything_failed() {
        assert!(
            merge(vec![
                ("a", Err(anyhow::anyhow!("down"))),
                ("b", Err(anyhow::anyhow!("down"))),
            ])
            .is_none()
        );
    }

    #[test]
    fn merge_treats_blank_answers_as_missing() {
        assert!(merge(vec![("a", Ok("   \n".to_string()))]).is_none());
    }

    // ─── cache ────────────────────────────────────────────────────────

    #[test]
    fn cache_returns_stored_value_within_ttl() {
        let agent = ResearchAgent::new(&config(15));
        agent.store("SBER", "context");

        assert_eq!(agent.cached("SBER").as_deref(), Some("context"));
    }

    #[test]
    fn cache_misses_for_unknown_ticker() {
        let agent = ResearchAgent::new(&config(15));
        agent.store("SBER", "context");

        assert!(agent.cached("GAZP").is_none());
    }

    #[test]
    fn cache_expires_after_ttl() {
        let mut agent = ResearchAgent::new(&config(15));
        agent.ttl = Duration::from_millis(1);
        agent.store("SBER", "context");
        std::thread::sleep(Duration::from_millis(5));

        assert!(agent.cached("SBER").is_none());
    }

    #[test]
    fn store_overwrites_previous_value() {
        let agent = ResearchAgent::new(&config(15));
        agent.store("SBER", "old");
        agent.store("SBER", "new");

        assert_eq!(agent.cached("SBER").as_deref(), Some("new"));
    }
}

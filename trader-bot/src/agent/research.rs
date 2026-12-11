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

use crate::agent::research_report::{ResearchReport, ResearchStore};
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
    cache: Mutex<HashMap<String, (Instant, ResearchReport)>>,
    /// Report storage (plan 08): when set, fresh reports are written here and
    /// a stale in-memory cache falls back to the stored file. From stage 1
    /// the research service writes the same files.
    store: Option<ResearchStore>,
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
            store: None,
        }
    }

    /// Attach the report storage: fresh reports are persisted, and a ticker
    /// whose in-memory cache expired is served from the stored file while it
    /// is younger than the store's max age.
    pub fn with_store(mut self, store: ResearchStore) -> Self {
        self.store = Some(store);
        self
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
    pub async fn research(&self, ticker: &str, company_name: &str) -> Option<ResearchReport> {
        if let Some(hit) = self.cached(ticker) {
            log::debug!("Perplexica: cache hit for {}", ticker);
            return Some(hit);
        }

        // Stage 0 storage: a stored report within max_age serves while the
        // in-memory cache is cold.
        if let Some(store) = &self.store
            && let Ok(Some(report)) = store.load(ticker)
        {
            log::debug!("Perplexica: serving stored report for {}", ticker);
            self.store_cache(ticker, report.clone());
            return Some(report);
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

        let responded = self.responded_labels(&[&company, &news, &ratings]);
        let merged = merge(vec![
            ("company info", company),
            ("latest news", news),
            ("analyst ratings", ratings),
        ])?;
        let report = ResearchReport::from_legacy_text(ticker, &merged, &responded);
        if let Some(store) = &self.store
            && let Err(e) = store.save(&report)
        {
            log::warn!("Perplexica: report for {ticker} not stored: {e}");
        }
        self.store_cache(ticker, report.clone());
        Some(report)
    }

    /// Which of the three lookups came back non-empty (spec: "which sources
    /// answered").
    fn responded_labels(&self, results: &[&Result<String>]) -> Vec<String> {
        const LABELS: [&str; 3] = ["company_info", "latest_news", "analyst_ratings"];
        results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.as_ref().is_ok_and(|t| !t.trim().is_empty()))
            .map(|(i, _)| LABELS[i].to_string())
            .collect()
    }

    fn cached(&self, ticker: &str) -> Option<ResearchReport> {
        // Lock is released before any await — never hold it across one.
        let cache = self.cache.lock().ok()?;
        let (stamp, report) = cache.get(ticker)?;
        (stamp.elapsed() < self.ttl).then(|| report.clone())
    }

    fn store_cache(&self, ticker: &str, report: ResearchReport) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.insert(ticker.to_string(), (Instant::now(), report));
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
            research_dir: None,
            report_max_age_minutes: 24 * 60,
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

    fn legacy(ticker: &str, text: &str) -> ResearchReport {
        ResearchReport::from_legacy_text(ticker, text, &[])
    }

    #[test]
    fn cache_returns_stored_value_within_ttl() {
        let agent = ResearchAgent::new(&config(15));
        agent.store_cache("SBER", legacy("SBER", "context"));

        assert_eq!(
            agent.cached("SBER").as_ref().map(|r| r.text.as_str()),
            Some("context")
        );
    }

    #[test]
    fn cache_misses_for_unknown_ticker() {
        let agent = ResearchAgent::new(&config(15));
        agent.store_cache("SBER", legacy("SBER", "context"));

        assert!(agent.cached("GAZP").is_none());
    }

    #[test]
    fn cache_expires_after_ttl() {
        let mut agent = ResearchAgent::new(&config(15));
        agent.ttl = Duration::from_millis(1);
        agent.store_cache("SBER", legacy("SBER", "context"));
        std::thread::sleep(Duration::from_millis(5));

        assert!(agent.cached("SBER").is_none());
    }

    #[test]
    fn store_overwrites_previous_value() {
        let agent = ResearchAgent::new(&config(15));
        agent.store_cache("SBER", legacy("SBER", "old"));
        agent.store_cache("SBER", legacy("SBER", "new"));

        assert_eq!(
            agent.cached("SBER").as_ref().map(|r| r.text.as_str()),
            Some("new")
        );
    }

    #[test]
    fn responded_labels_name_the_sources_that_answered() {
        let agent = ResearchAgent::new(&config(15));
        let labels = agent.responded_labels(&[
            &Ok("body".to_string()),
            &Err(anyhow::anyhow!("down")),
            &Ok("   ".to_string()), // blank counts as missing
        ]);
        assert_eq!(labels, vec!["company_info".to_string()]);
    }

    #[test]
    fn legacy_adapter_response_confidence_scales_with_sources() {
        let none = ResearchReport::from_legacy_text("SBER", "text", &[]);
        let one = ResearchReport::from_legacy_text("SBER", "text", &["latest_news".into()]);
        assert_eq!(none.confidence, 0.0);
        assert_eq!(one.confidence, 0.5);
    }
}

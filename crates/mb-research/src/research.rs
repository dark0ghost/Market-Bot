//! Market research via Perplexica.
//!
//! Runs the three Perplexica lookups (company info, latest news, analyst
//! ratings) concurrently and hands the merged text to the LLM alongside the
//! FinBERT news signal. Results are cached per ticker so a tick that repeats
//! within the TTL costs nothing.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::PerplexicaConfig;
use crate::metrics::ResearchMetrics;
use crate::research_report::{ResearchReport, ResearchStore};
use crate::retry::retry_async;
use mb_mcp::perplexica::PerplexicaSearcher;
use mb_mcp::perplexica_mcp::PerplexicaMcpClient;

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
    /// Attempts per source call (from `[perplexica].retry_attempts`).
    retry_attempts: u32,
    /// First retry backoff, doubling on each retry.
    retry_backoff_ms: u64,
    /// Shared counters: empty-report share, stale serves, refresh failures.
    metrics: Arc<ResearchMetrics>,
    /// Tickers with a background refresh in progress (dedup, stage 2).
    refresh_inflight: Mutex<HashSet<String>>,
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
            retry_attempts: config.retry_attempts.max(1),
            retry_backoff_ms: config.retry_backoff_ms,
            metrics: Arc::new(ResearchMetrics::default()),
            refresh_inflight: Mutex::new(HashSet::new()),
        }
    }

    /// Share one metrics registry with the rest of the research pipeline.
    pub fn with_metrics(mut self, metrics: Arc<ResearchMetrics>) -> Self {
        self.metrics = metrics;
        self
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
    ///
    /// Stage 2: a stored report past the refresh threshold is served
    /// immediately and refreshed in the background, so research never blocks
    /// the trading tick on a cold source.
    pub async fn research(
        self: &Arc<Self>,
        ticker: &str,
        company_name: &str,
    ) -> Option<ResearchReport> {
        let run_id = ResearchMetrics::new_run_id(ticker);

        if let Some(hit) = self.cached(ticker) {
            log::debug!("{run_id}: cache hit for {}", ticker);
            return Some(hit);
        }

        // Stage 0 storage: a stored report within max_age serves while the
        // in-memory cache is cold. Stale reports are served as-is and queued
        // for a background refresh.
        if let Some(store) = &self.store
            && let Ok(Some(report)) = store.load(ticker)
        {
            if store.is_stale(ticker) == Some(true) {
                let age = store.age(ticker).unwrap_or_default();
                self.metrics
                    .record_stale_served(&run_id, ticker, age, store.refresh_after());
                self.schedule_refresh(ticker, company_name, &run_id);
            } else {
                log::debug!("{run_id}: serving stored report for {}", ticker);
            }
            self.store_cache(ticker, report.clone());
            return Some(report);
        }

        self.fetch_report(&run_id, ticker, company_name).await
    }

    /// Run the three lookups (with retries), merge, store and count the run.
    async fn fetch_report(
        &self,
        run_id: &str,
        ticker: &str,
        company_name: &str,
    ) -> Option<ResearchReport> {
        log::info!(
            "{run_id}: research start {ticker} ({company_name}) via {}",
            if self.mcp.is_some() { "mcp" } else { "rest" }
        );
        let attempts = self.retry_attempts;
        let backoff = self.retry_backoff_ms;
        let (company, news, ratings) = match &self.mcp {
            Some(mcp) => {
                tokio::join!(
                    retry_async(attempts, backoff, "research company info", || mcp
                        .search_company_info(ticker, company_name)),
                    retry_async(attempts, backoff, "research latest news", || mcp
                        .search_latest_news(ticker)),
                    retry_async(attempts, backoff, "research analyst ratings", || mcp
                        .search_analyst_ratings(ticker, company_name)),
                )
            }
            None => {
                let searcher = &self.searcher;
                tokio::join!(
                    retry_async(attempts, backoff, "research company info", || searcher
                        .search_company_info(ticker.to_string(), company_name.to_string())),
                    retry_async(attempts, backoff, "research latest news", || searcher
                        .search_latest_news(ticker.to_string())),
                    retry_async(attempts, backoff, "research analyst ratings", || searcher
                        .search_analyst_ratings(
                            ticker.to_string(),
                            company_name.to_string()
                        )),
                )
            }
        };

        let responded = self.responded_labels(&[&company, &news, &ratings]);
        let Some(merged) = merge(vec![
            ("company info", company),
            ("latest news", news),
            ("analyst ratings", ratings),
        ]) else {
            self.metrics.record_run(run_id, ticker, true);
            return None;
        };

        let mut report = ResearchReport::from_legacy_text(ticker, &merged, &responded);
        report.ext = serde_json::json!({ "research": { "run_id": run_id } });
        if let Some(store) = &self.store
            && let Err(e) = store.save(&report)
        {
            log::warn!("{run_id}: report for {ticker} not stored: {e}");
        }
        self.store_cache(ticker, report.clone());
        self.metrics.record_run(run_id, ticker, false);
        Some(report)
    }

    /// Queue a background refresh for a stale report. One refresh per ticker
    /// at a time: a slow source must not pile up tasks across ticks.
    fn schedule_refresh(self: &Arc<Self>, ticker: &str, company_name: &str, run_id: &str) {
        let key = mb_core::bare_ticker(ticker).to_lowercase();
        {
            let Ok(mut inflight) = self.refresh_inflight.lock() else {
                return;
            };
            if !inflight.insert(key.clone()) {
                log::debug!("{run_id}: refresh already in flight for {ticker}");
                return;
            }
        }

        let this = Arc::clone(self);
        let ticker_owned = ticker.to_string();
        let company_owned = company_name.to_string();
        let refresh_id = format!("{run_id}-refresh");
        tokio::spawn(async move {
            log::info!("{refresh_id}: background refresh started for {ticker_owned}");
            match this
                .fetch_report(&refresh_id, &ticker_owned, &company_owned)
                .await
            {
                Some(_) => log::info!("{refresh_id}: background refresh done for {ticker_owned}"),
                None => this.metrics.record_refresh_failure(
                    &refresh_id,
                    &ticker_owned,
                    &anyhow::anyhow!("all sources failed"),
                ),
            }
            if let Ok(mut inflight) = this.refresh_inflight.lock() {
                inflight.remove(&key);
            }
        });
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
    use mb_mcp::perplexica::ModelConfig;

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
            retry_attempts: 2,
            retry_backoff_ms: 1,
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

    #[tokio::test]
    async fn stale_stored_report_serves_immediately_and_refreshes() {
        let dir = std::env::temp_dir().join(format!("research_stale_{}", std::process::id()));
        let store = ResearchStore::new(&dir, Duration::from_secs(60), Duration::from_secs(3600));
        let mut old = legacy("SBER", "old context");
        old.generated_at = chrono::Utc::now() - chrono::Duration::minutes(5);
        store.save(&old).expect("seed stale report");

        let agent = Arc::new(ResearchAgent::new(&config(15)).with_store(store));
        let report = agent
            .research("SBER", "Sberbank")
            .await
            .expect("stale report must be served without waiting");
        assert_eq!(report.text, "old context");
        assert_eq!(agent.metrics.snapshot().stale_served, 1);
    }

    #[test]
    fn legacy_adapter_response_confidence_scales_with_sources() {
        let none = ResearchReport::from_legacy_text("SBER", "text", &[]);
        let one = ResearchReport::from_legacy_text("SBER", "text", &["latest_news".into()]);
        assert_eq!(none.confidence, 0.0);
        assert_eq!(one.confidence, 0.5);
    }
}

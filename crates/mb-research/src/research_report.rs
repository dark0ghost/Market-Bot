//! Research report contract (plan 08, stage 0) and its file storage.
//!
//! One schema for the whole repository: both sides — the bot (Rust) and, from
//! stage 1, the research service (Python) — read and write exactly this shape.
//! The core fields are closed for changes; source-specific data goes into the
//! open [`ResearchReport::ext`] section, so a new source extends the report
//! without touching the core.
//!
//! Stage 0: the [`crate::research::ResearchAgent`] packs its merged
//! text into a report via [`ResearchReport::from_legacy_text`] and stores it
//! through [`ResearchStore`]. From stage 1 the service writes the same files
//! and the same reader serves them to the bot.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use std::path::PathBuf;
use std::time::Duration;

/// Version of the contract this build speaks. A report with a different
/// major version is rejected by the reader and the bot decides without
/// research.
pub const RESEARCH_REPORT_SCHEMA_VERSION: u32 = 1;

/// The typed research artifact `DecisionContext` carries instead of a raw
/// string.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResearchReport {
    /// Contract version; see [`RESEARCH_REPORT_SCHEMA_VERSION`].
    pub schema_version: u32,
    pub ticker: String,
    /// When the report was generated (UTC).
    pub generated_at: DateTime<Utc>,
    /// Main investment thesis, one paragraph.
    pub thesis: String,
    /// Sentiment with its scale and justification.
    pub sentiment: ResearchSentiment,
    /// Upcoming catalysts with expected dates.
    pub catalysts: Vec<ResearchCatalyst>,
    /// Sources the report leans on.
    pub sources: Vec<ResearchSource>,
    /// Report confidence in [0, 1]; low when few sources answered.
    pub confidence: f64,
    /// Which sources answered (e.g. `company_info`, `latest_news`,
    /// `analyst_ratings`).
    pub sources_responded: Vec<String>,
    /// The rendered body — what the LLM prompt shows verbatim. The stage 0
    /// adapter fills it with the legacy merged text so prompts do not change.
    pub text: String,
    /// Open extension section: source-specific payloads. Closed-core changes
    /// require a schema version bump; `ext` never does.
    #[serde(default)]
    pub ext: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResearchSentiment {
    /// Sentiment scale identifier, e.g. `three-point` or `-1..1`.
    pub scale: String,
    /// Numeric sentiment on `scale`, when computable.
    pub score: Option<f64>,
    /// Why this sentiment.
    pub rationale: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResearchCatalyst {
    pub description: String,
    /// Expected date, free-form (`2026-Q1`, `2026-12-30`).
    pub expected_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ResearchSource {
    pub url: String,
    pub title: String,
    pub published_at: Option<String>,
}

impl ResearchReport {
    /// Stage 0 adapter: pack the legacy merged text into a report with minimal
    /// core filling. The prompt keeps rendering `text`, so LLM behavior is
    /// unchanged.
    pub fn from_legacy_text(ticker: &str, text: &str, sources_responded: &[String]) -> Self {
        ResearchReport {
            schema_version: RESEARCH_REPORT_SCHEMA_VERSION,
            ticker: ticker.to_string(),
            generated_at: Utc::now(),
            thesis: String::new(),
            sentiment: ResearchSentiment {
                scale: "three-point".to_string(),
                score: None,
                rationale: String::new(),
            },
            catalysts: Vec::new(),
            sources: Vec::new(),
            confidence: if sources_responded.is_empty() {
                0.0
            } else {
                0.5
            },
            sources_responded: sources_responded.to_vec(),
            text: text.to_string(),
            ext: serde_json::Value::Null,
        }
    }

    /// The body the LLM prompt renders (unchanged legacy text in stage 0).
    pub fn prompt_text(&self) -> &str {
        &self.text
    }
}

/// File storage for reports: one JSON file per ticker.
///
/// Two freshness thresholds (plan 08):
/// - `refresh_after` — today's TTL: older reports are refreshed by the
///   researcher (stage 2 adds a non-blocking refresh request from the bot),
/// - `max_age` — beyond it the report counts as absent and the bot decides
///   without research.
pub struct ResearchStore {
    dir: PathBuf,
    refresh_after: Duration,
    max_age: Duration,
}

impl ResearchStore {
    pub fn new(dir: impl Into<PathBuf>, refresh_after: Duration, max_age: Duration) -> Self {
        ResearchStore {
            dir: dir.into(),
            refresh_after,
            max_age: max_age.max(refresh_after),
        }
    }

    /// Refresh threshold used by the background-refresh logic (stage 2).
    pub fn refresh_after(&self) -> Duration {
        self.refresh_after
    }

    fn path(&self, ticker: &str) -> PathBuf {
        self.dir.join(format!(
            "{}.research.json",
            mb_core::bare_ticker(ticker).to_lowercase()
        ))
    }

    /// Persist a report. Creates the directory on demand.
    pub fn save(&self, report: &ResearchReport) -> Result<()> {
        std::fs::create_dir_all(&self.dir)
            .with_context(|| format!("research store: create {:?}", self.dir))?;
        let path = self.path(&report.ticker);
        let json =
            serde_json::to_string_pretty(report).context("research store: serialize report")?;
        std::fs::write(&path, json).with_context(|| format!("research store: write {path:?}"))
    }

    /// Load the freshest report for `ticker`, or `None` when it is missing,
    /// older than `max_age`, or speaks an unknown schema version.
    pub fn load(&self, ticker: &str) -> Result<Option<ResearchReport>> {
        let path = self.path(ticker);
        if !path.exists() {
            return Ok(None);
        }
        let json = std::fs::read_to_string(&path)
            .with_context(|| format!("research store: read {path:?}"))?;
        let report: ResearchReport = serde_json::from_str(&json)
            .with_context(|| format!("research store: parse {path:?}"))?;
        if report.schema_version != RESEARCH_REPORT_SCHEMA_VERSION {
            log::warn!(
                "research store: {} speaks schema v{}, expected v{} — ignored",
                path.display(),
                report.schema_version,
                RESEARCH_REPORT_SCHEMA_VERSION
            );
            return Ok(None);
        }
        let age = Utc::now().signed_duration_since(report.generated_at);
        if age.to_std().map(|d| d > self.max_age).unwrap_or(true) {
            log::debug!("research store: report for {ticker} older than max_age — ignored");
            return Ok(None);
        }
        Ok(Some(report))
    }

    /// Age of the stored report for `ticker`, when one exists and parses.
    pub fn age(&self, ticker: &str) -> Option<Duration> {
        let path = self.path(ticker);
        let json = std::fs::read_to_string(&path).ok()?;
        let report: ResearchReport = serde_json::from_str(&json).ok()?;
        Utc::now()
            .signed_duration_since(report.generated_at)
            .to_std()
            .ok()
    }

    /// `Some(true)` when the stored report is older than the refresh
    /// threshold (stage 2 uses this to request a refresh); `None` when there
    /// is no report at all.
    pub fn is_stale(&self, ticker: &str) -> Option<bool> {
        self.age(ticker).map(|age| age > self.refresh_after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(ticker: &str) -> ResearchReport {
        ResearchReport::from_legacy_text(
            ticker,
            "Company X beat earnings estimates.",
            &["company_info".to_string()],
        )
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = std::env::temp_dir().join(format!("research_store_{}", std::process::id()));
        let store = ResearchStore::new(&dir, Duration::from_secs(900), Duration::from_secs(3600));
        let original = report("SBER");

        store.save(&original).expect("save");
        let loaded = store.load("SBER").expect("load").expect("present");
        assert_eq!(loaded.ticker, "SBER");
        assert_eq!(loaded.text, original.text);
        assert_eq!(loaded.schema_version, RESEARCH_REPORT_SCHEMA_VERSION);
        assert_eq!(loaded.sources_responded, vec!["company_info".to_string()]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn load_missing_report_is_none() {
        let dir = std::env::temp_dir().join(format!("research_store_none_{}", std::process::id()));
        let store = ResearchStore::new(&dir, Duration::from_secs(900), Duration::from_secs(3600));
        assert!(store.load("GAZP").expect("load").is_none());
    }

    #[test]
    fn load_rejects_unknown_schema_version() {
        let dir = std::env::temp_dir().join(format!("research_store_v99_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let future = format!(
            r#"{{"schema_version": 99, "ticker": "SBER", "generated_at": "{}", "thesis": "",
                "sentiment": {{"scale": "three-point", "score": null, "rationale": ""}},
                "catalysts": [], "sources": [], "confidence": 0.5,
                "sources_responded": [], "text": "future contract"}}"#,
            Utc::now().to_rfc3339()
        );
        std::fs::write(dir.join("sber.research.json"), future).unwrap();
        let store = ResearchStore::new(&dir, Duration::from_secs(900), Duration::from_secs(3600));
        assert!(store.load("SBER").expect("load").is_none());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn stale_and_max_age_thresholds() {
        let dir = std::env::temp_dir().join(format!("research_store_age_{}", std::process::id()));
        let store = ResearchStore::new(&dir, Duration::from_secs(60), Duration::from_secs(120));
        store.save(&report("SBER")).expect("save");

        // Fresh report: not stale, present.
        assert_eq!(store.is_stale("SBER"), Some(false));
        assert!(store.load("SBER").expect("load").is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn legacy_adapter_keeps_the_prompt_text() {
        let report = report("SBER");
        assert_eq!(report.prompt_text(), "Company X beat earnings estimates.");
        assert_eq!(report.confidence, 0.5, "one source answered");
        assert_eq!(report.sentiment.scale, "three-point");
    }

    #[test]
    fn ticker_paths_use_the_bare_lowercase_form() {
        let dir = std::env::temp_dir().join(format!("research_store_path_{}", std::process::id()));
        let store = ResearchStore::new(&dir, Duration::from_secs(60), Duration::from_secs(120));
        assert_eq!(
            store.path("SBER_TQBR"),
            dir.join("sber.research.json"),
            "exchange suffix stripped and lowercased"
        );
    }
}

//! Redis-backed storage for research reports (plan 08, owner decision:
//! reports live in the Redis from `docker-compose.yml`).
//!
//! Same contract as the file [`crate::research_report::ResearchStore`]:
//! one report per ticker, `refresh_after`/`max_age` thresholds, unknown schema
//! versions rejected. Additionally tracks the daily token spend per ticker so
//! the bot can skip the graph when the budget (plan 08 question 3, proposed
//! default 60 000 tokens/ticker/day) is exhausted.

use anyhow::{Context as _, Result};
use chrono::Utc;
use redis::AsyncCommands;
use redis::aio::ConnectionManager;
use std::time::Duration;

use crate::research_report::{RESEARCH_REPORT_SCHEMA_VERSION, ResearchReport};

const REPORT_KEY_PREFIX: &str = "research:report:";
const TOKENS_KEY_PREFIX: &str = "research:tokens:";

pub struct RedisReportStore {
    conn: ConnectionManager,
    max_age: Duration,
    refresh_after: Duration,
}

impl RedisReportStore {
    /// Connect. The URL carries auth inline: `redis://:password@host:6379/1`.
    pub async fn connect(url: &str, refresh_after: Duration, max_age: Duration) -> Result<Self> {
        // redis-rs ConnectionManager retries the initial connection forever;
        // bound it so an unreachable Redis degrades to "no research" instead
        // of hanging startup.
        let client = redis::Client::open(url).context("redis store: open client")?;
        let conn: ConnectionManager =
            tokio::time::timeout(Duration::from_secs(5), client.get_connection_manager())
                .await
                .map_err(|_| anyhow::anyhow!("redis store: connect timed out after 5s ({url})"))?
                .with_context(|| format!("redis store: connect {url}"))?;
        Ok(RedisReportStore {
            conn,
            max_age: max_age.max(refresh_after),
            refresh_after,
        })
    }

    fn report_key(ticker: &str) -> String {
        format!(
            "{REPORT_KEY_PREFIX}{}",
            mb_core::bare_ticker(ticker).to_lowercase()
        )
    }

    fn tokens_key(ticker: &str, day: &str) -> String {
        format!(
            "{TOKENS_KEY_PREFIX}{}:{day}",
            mb_core::bare_ticker(ticker).to_lowercase()
        )
    }

    /// Persist a report with a TTL of `max_age` (beyond it Redis drops the key,
    /// which is exactly the "absent after max age" contract).
    pub async fn save(&self, report: &ResearchReport) -> Result<()> {
        let json = serde_json::to_string(report).context("redis store: serialize report")?;
        let mut conn = self.conn.clone();
        let key = Self::report_key(&report.ticker);
        conn.set_ex::<_, _, ()>(key, json, self.max_age.as_secs().max(1))
            .await
            .context("redis store: save report")
    }

    /// Load the report for `ticker`: `None` when missing, older than
    /// `max_age`, or of an unknown schema version.
    pub async fn load(&self, ticker: &str) -> Result<Option<ResearchReport>> {
        let mut conn = self.conn.clone();
        let json: Option<String> = conn
            .get(Self::report_key(ticker))
            .await
            .context("redis store: load report")?;
        let Some(json) = json else {
            return Ok(None);
        };
        let report: ResearchReport = serde_json::from_str(&json)
            .with_context(|| format!("redis store: parse report for {ticker}"))?;
        if report.schema_version != RESEARCH_REPORT_SCHEMA_VERSION {
            log::warn!(
                "redis store: report for {ticker} speaks schema v{}, expected v{} — ignored",
                report.schema_version,
                RESEARCH_REPORT_SCHEMA_VERSION
            );
            return Ok(None);
        }
        let age = Utc::now().signed_duration_since(report.generated_at);
        if age.to_std().map(|d| d > self.max_age).unwrap_or(true) {
            return Ok(None);
        }
        Ok(Some(report))
    }

    /// Age of the stored report, when present.
    pub async fn age(&self, ticker: &str) -> Option<Duration> {
        let mut conn = self.conn.clone();
        let json: Option<String> = conn.get(Self::report_key(ticker)).await.ok()?;
        let report: ResearchReport = serde_json::from_str(&json?).ok()?;
        Utc::now()
            .signed_duration_since(report.generated_at)
            .to_std()
            .ok()
    }

    /// Refresh threshold (stage 2 background refresh bookkeeping).
    pub fn refresh_after(&self) -> Duration {
        self.refresh_after
    }

    /// `Some(true)` when the stored report is older than the refresh
    /// threshold; `None` when there is no report.
    pub async fn is_stale(&self, ticker: &str) -> Option<bool> {
        self.age(ticker).await.map(|age| age > self.refresh_after)
    }

    /// Add to the daily token counter for `ticker` (UTC day) and return the
    /// new total. The key expires after 48h so old days disappear on their own.
    pub async fn add_tokens(&self, ticker: &str, tokens: i64) -> Result<i64> {
        let day = Utc::now().format("%Y%m%d").to_string();
        let key = Self::tokens_key(ticker, &day);
        let mut conn = self.conn.clone();
        let total: i64 = redis::cmd("INCRBY")
            .arg(&key)
            .arg(tokens.max(0))
            .query_async(&mut conn)
            .await
            .context("redis store: token accounting")?;
        let _: Result<i64, _> = conn.expire(&key, 48 * 3600).await;
        Ok(total)
    }

    /// Tokens already spent on `ticker` today (UTC).
    pub async fn tokens_today(&self, ticker: &str) -> Result<i64> {
        let day = Utc::now().format("%Y%m%d").to_string();
        let mut conn = self.conn.clone();
        let total: Option<i64> = conn
            .get(Self::tokens_key(ticker, &day))
            .await
            .context("redis store: read tokens")?;
        Ok(total.unwrap_or(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(ticker: &str) -> ResearchReport {
        ResearchReport::from_legacy_text(ticker, "body", &["company_info".to_string()])
    }

    /// Integration test against a real Redis (docker-compose). Ignored by
    /// default: `cargo test -- --ignored` with Redis running.
    #[tokio::test]
    #[ignore = "requires Redis at redis://127.0.0.1:6379"]
    async fn redis_roundtrip_and_token_accounting() {
        let store = RedisReportStore::connect(
            "redis://127.0.0.1:6379/15",
            Duration::from_secs(60),
            Duration::from_secs(3600),
        )
        .await
        .expect("redis up");

        store.save(&report("SBER")).await.expect("save");
        let loaded = store.load("SBER").await.expect("load").expect("present");
        assert_eq!(loaded.ticker, "SBER");
        assert!(store.is_stale("SBER").await == Some(false));

        let t1 = store.add_tokens("SBER", 100).await.unwrap();
        let t2 = store.add_tokens("SBER", 50).await.unwrap();
        assert_eq!(t2 - t1, 50);
        assert_eq!(store.tokens_today("SBER").await.unwrap(), t2);
    }

    #[test]
    fn keys_use_the_bare_lowercase_ticker() {
        assert_eq!(
            RedisReportStore::report_key("SBER_TQBR"),
            "research:report:sber"
        );
        assert_eq!(
            RedisReportStore::tokens_key("SBER", "20261211"),
            "research:tokens:sber:20261211"
        );
    }
}

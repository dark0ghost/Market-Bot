//! Signal snapshots shared by the slow pass and the fast tick (plan 09, stage B).
//!
//! The slow pass (news, sentiment, fundamentals, research — all slow and
//! network-bound) writes one [`SignalSnapshot`] per ticker on its own schedule.
//! The fast tick reads the snapshot and never waits on those services: a stale
//! or missing snapshot means the decision is made without that input, the same
//! `None` path as before, with a warning carrying the age.
//!
//! Two stores, same contract: [`MemorySignalStore`] (in-process, default) and
//! [`RedisSignalStore`] (TTL of `max_age`, shared with the research graph's
//! Redis when it is configured).

use std::collections::HashMap;
use std::sync::RwLock;
use std::time::Duration;

use anyhow::{Context as _, Result};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use mb_analysis::{FundamentalAnalysis, NewsSentiment};
use redis::AsyncCommands;
use redis::aio::ConnectionManager;

use crate::research_report::ResearchReport;

const SNAPSHOT_KEY_PREFIX: &str = "signal:snapshot:";
const INDEX_KEY: &str = "signal:index";

/// Everything the slow pass computed for one ticker.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SignalSnapshot {
    pub ticker: String,
    pub computed_at: DateTime<Utc>,
    pub news: Option<NewsSentiment>,
    pub fundamentals: Option<FundamentalAnalysis>,
    pub research: Option<ResearchReport>,
}

impl SignalSnapshot {
    /// Age against `now`; `None` when the clock went backwards (treat as stale).
    pub fn age(&self, now: DateTime<Utc>) -> Option<Duration> {
        now.signed_duration_since(self.computed_at).to_std().ok()
    }
}

/// Where snapshots live. Implementations must be cheap enough to read on every
/// fast tick: the tick must not block on the slow pass.
#[async_trait]
pub trait SignalStore: Send + Sync {
    async fn save(&self, snapshot: &SignalSnapshot) -> Result<()>;
    async fn load(&self, ticker: &str) -> Result<Option<SignalSnapshot>>;
    /// Age of every stored snapshot at `now`; empty when none were written yet.
    async fn ages(&self, now: DateTime<Utc>) -> Result<Vec<(String, Duration)>>;
}

fn key(ticker: &str) -> String {
    mb_core::bare_ticker(ticker).to_lowercase()
}

/// In-process store: snapshots live as long as the bot process does.
#[derive(Default)]
pub struct MemorySignalStore {
    snapshots: RwLock<HashMap<String, SignalSnapshot>>,
}

impl MemorySignalStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.snapshots.read().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[async_trait]
impl SignalStore for MemorySignalStore {
    async fn save(&self, snapshot: &SignalSnapshot) -> Result<()> {
        self.snapshots
            .write()
            .map_err(|_| anyhow::anyhow!("signal store: lock poisoned"))?
            .insert(key(&snapshot.ticker), snapshot.clone());
        Ok(())
    }

    async fn load(&self, ticker: &str) -> Result<Option<SignalSnapshot>> {
        Ok(self
            .snapshots
            .read()
            .map_err(|_| anyhow::anyhow!("signal store: lock poisoned"))?
            .get(&key(ticker))
            .cloned())
    }

    async fn ages(&self, now: DateTime<Utc>) -> Result<Vec<(String, Duration)>> {
        let map = self
            .snapshots
            .read()
            .map_err(|_| anyhow::anyhow!("signal store: lock poisoned"))?;
        Ok(map
            .values()
            .filter_map(|s| s.age(now).map(|age| (s.ticker.clone(), age)))
            .collect())
    }
}

/// Redis-backed store: one JSON value per ticker with a TTL of `max_age`.
pub struct RedisSignalStore {
    conn: ConnectionManager,
    max_age: Duration,
}

impl RedisSignalStore {
    pub async fn connect(url: &str, max_age: Duration) -> Result<Self> {
        let client = redis::Client::open(url).context("redis signal store: open client")?;
        let conn: ConnectionManager =
            tokio::time::timeout(Duration::from_secs(5), client.get_connection_manager())
                .await
                .map_err(|_| {
                    anyhow::anyhow!("redis signal store: connect timed out after 5s ({url})")
                })?
                .with_context(|| format!("redis signal store: connect {url}"))?;
        Ok(RedisSignalStore { conn, max_age })
    }

    fn snapshot_key(ticker: &str) -> String {
        format!("{SNAPSHOT_KEY_PREFIX}{}", key(ticker))
    }
}

#[async_trait]
impl SignalStore for RedisSignalStore {
    async fn save(&self, snapshot: &SignalSnapshot) -> Result<()> {
        let json =
            serde_json::to_string(snapshot).context("redis signal store: serialize snapshot")?;
        let mut conn = self.conn.clone();
        conn.set_ex::<_, _, ()>(
            Self::snapshot_key(&snapshot.ticker),
            json,
            self.max_age.as_secs().max(1),
        )
        .await
        .context("redis signal store: save snapshot")?;
        let _: Result<(), _> = conn.sadd(INDEX_KEY, key(&snapshot.ticker)).await;
        Ok(())
    }

    async fn load(&self, ticker: &str) -> Result<Option<SignalSnapshot>> {
        let mut conn = self.conn.clone();
        let json: Option<String> = conn
            .get(Self::snapshot_key(ticker))
            .await
            .context("redis signal store: load snapshot")?;
        let Some(json) = json else {
            return Ok(None);
        };
        let snapshot: SignalSnapshot = serde_json::from_str(&json)
            .with_context(|| format!("redis signal store: parse snapshot for {ticker}"))?;
        Ok(Some(snapshot))
    }

    async fn ages(&self, now: DateTime<Utc>) -> Result<Vec<(String, Duration)>> {
        let mut conn = self.conn.clone();
        let tickers: Vec<String> = conn
            .smembers(INDEX_KEY)
            .await
            .context("redis signal store: list tickers")?;
        let mut out = Vec::new();
        for ticker in tickers {
            let json: Option<String> = conn
                .get(Self::snapshot_key(&ticker))
                .await
                .context("redis signal store: load snapshot")?;
            let Some(json) = json else { continue };
            let Ok(snapshot) = serde_json::from_str::<SignalSnapshot>(&json) else {
                continue;
            };
            if let Some(age) = snapshot.age(now) {
                out.push((snapshot.ticker, age));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(ticker: &str, computed_at: DateTime<Utc>) -> SignalSnapshot {
        SignalSnapshot {
            ticker: ticker.to_string(),
            computed_at,
            news: None,
            fundamentals: None,
            research: None,
        }
    }

    #[tokio::test]
    async fn memory_store_roundtrips_and_reports_age() {
        let store = MemorySignalStore::new();
        assert!(store.is_empty());
        let now = Utc::now();
        store
            .save(&snapshot("SBER", now - chrono::Duration::seconds(30)))
            .await
            .expect("save");
        let loaded = store
            .load("SBER_TQBR")
            .await
            .expect("load")
            .expect("present");
        assert_eq!(loaded.ticker, "SBER");
        assert!(loaded.age(now).expect("age") >= Duration::from_secs(30));

        let ages = store.ages(now).await.expect("ages");
        assert_eq!(ages.len(), 1);
        assert_eq!(ages[0].0, "SBER");
        assert!(ages[0].1 >= Duration::from_secs(30));
    }

    #[tokio::test]
    async fn a_newer_snapshot_replaces_the_previous_one() {
        let store = MemorySignalStore::new();
        let now = Utc::now();
        store.save(&snapshot("SBER", now)).await.unwrap();
        let newer = now + chrono::Duration::seconds(5);
        store.save(&snapshot("SBER", newer)).await.unwrap();
        assert_eq!(store.len(), 1);
        let loaded = store.load("SBER").await.unwrap().unwrap();
        assert_eq!(loaded.computed_at, newer);
    }

    #[tokio::test]
    async fn a_clock_going_backwards_yields_no_age() {
        let now = Utc::now();
        let s = snapshot("SBER", now + chrono::Duration::seconds(60));
        assert!(s.age(now).is_none());
    }

    /// Integration test against a real Redis (docker-compose). Ignored by
    /// default: `cargo test -- --ignored` with Redis running.
    #[tokio::test]
    #[ignore = "requires Redis at redis://127.0.0.1:6379"]
    async fn redis_signal_store_roundtrip() {
        let store = RedisSignalStore::connect("redis://127.0.0.1:6379/15", Duration::from_secs(60))
            .await
            .expect("redis up");
        let now = Utc::now();
        store.save(&snapshot("SBER", now)).await.expect("save");
        let loaded = store.load("SBER").await.expect("load").expect("present");
        assert_eq!(loaded.ticker, "SBER");
        let ages = store.ages(now).await.expect("ages");
        assert!(ages.iter().any(|(t, _)| t == "SBER"));
    }
}

//! Point-in-time storage and journal (plan 09, stage C).
//!
//! One [`Store`] contract, two implementations: [`PostgresStore`] for the
//! running bot (pure-Rust `tokio-postgres` driver, no C dependencies) and
//! [`MemoryStore`] for tests and for running without a database. The schema is
//! embedded and applied on connect, so `[db].enabled = true` with a fresh
//! `DATABASE_URL` is enough.
//!
//! [`PostgresSyncClient`] is the synchronous bridge for state owners whose API
//! is sync (`PositionTracker`, `GridBot`, the daily-loss anchor): it owns one
//! connection on a dedicated thread, so a `runtime_state` write blocks until
//! the row is committed, exactly like the stage-A JSON file did.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_postgres::NoTls;

/// Embedded schema. Every statement is idempotent so startup is safe after a
/// partial upgrade and a fresh database is created in one round trip.
///
/// The advisory lock serializes concurrent migrators (two bot processes, or
/// the async store and the sync state client racing on startup): without it
/// two `CREATE TABLE IF NOT EXISTS` batches can both pass the existence check
/// from pre-commit snapshots and one dies on `pg_type` unique violation.
const MIGRATIONS: &str = r#"
SELECT pg_advisory_xact_lock(1869770900); -- 'mbSt'

CREATE TABLE IF NOT EXISTS runtime_state (
    account_id TEXT NOT NULL,
    key TEXT NOT NULL,
    value JSONB NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (account_id, key)
);

CREATE TABLE IF NOT EXISTS news_items (
    id BIGSERIAL PRIMARY KEY,
    guid TEXT NOT NULL UNIQUE,
    source TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    published_at TEXT,
    first_seen_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    tickers TEXT[] NOT NULL DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS sentiment_scores (
    id BIGSERIAL PRIMARY KEY,
    news_item_id BIGINT NOT NULL REFERENCES news_items(id) ON DELETE CASCADE,
    ticker TEXT NOT NULL DEFAULT '',
    model TEXT NOT NULL,
    model_version TEXT NOT NULL,
    label TEXT NOT NULL,
    score DOUBLE PRECISION NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (news_item_id, ticker, model, model_version)
);
CREATE INDEX IF NOT EXISTS sentiment_scores_item_idx ON sentiment_scores(news_item_id, ticker);

CREATE TABLE IF NOT EXISTS decisions (
    id BIGSERIAL PRIMARY KEY,
    account_id TEXT NOT NULL,
    ticker TEXT NOT NULL,
    action TEXT NOT NULL,
    confidence DOUBLE PRECISION NOT NULL,
    provider TEXT NOT NULL,
    payload JSONB NOT NULL DEFAULT '{}'::jsonb,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS decisions_created_idx ON decisions(created_at DESC);

CREATE TABLE IF NOT EXISTS orders (
    id BIGSERIAL PRIMARY KEY,
    account_id TEXT NOT NULL,
    ticker TEXT NOT NULL,
    side TEXT NOT NULL,
    order_type TEXT NOT NULL DEFAULT 'Limit',
    qty INTEGER NOT NULL,
    price DOUBLE PRECISION,
    status TEXT NOT NULL,
    client_order_id TEXT,
    broker_order_id TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS orders_created_idx ON orders(created_at DESC);

CREATE TABLE IF NOT EXISTS fills (
    id BIGSERIAL PRIMARY KEY,
    order_id BIGINT NOT NULL REFERENCES orders(id) ON DELETE CASCADE,
    qty INTEGER NOT NULL,
    price DOUBLE PRECISION NOT NULL,
    ts TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS fills_order_idx ON fills(order_id);

CREATE TABLE IF NOT EXISTS equity_snapshots (
    id BIGSERIAL PRIMARY KEY,
    account_id TEXT NOT NULL,
    total_value DOUBLE PRECISION NOT NULL,
    ts TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS equity_account_ts_idx ON equity_snapshots(account_id, ts);

CREATE TABLE IF NOT EXISTS calibration_outcomes (
    id BIGSERIAL PRIMARY KEY,
    provider TEXT NOT NULL,
    ticker TEXT NOT NULL DEFAULT '',
    predicted TEXT NOT NULL,
    confidence DOUBLE PRECISION NOT NULL,
    outcome BOOLEAN NOT NULL,
    pnl DOUBLE PRECISION,
    ts TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS calibration_provider_idx ON calibration_outcomes(provider);

CREATE TABLE IF NOT EXISTS signal_snapshots (
    id BIGSERIAL PRIMARY KEY,
    ticker TEXT NOT NULL,
    computed_at TIMESTAMPTZ NOT NULL,
    payload JSONB NOT NULL
);
CREATE INDEX IF NOT EXISTS signal_snapshots_ticker_idx ON signal_snapshots(ticker, computed_at DESC);

CREATE TABLE IF NOT EXISTS price_samples (
    id BIGSERIAL PRIMARY KEY,
    ticker TEXT NOT NULL,
    price DOUBLE PRECISION NOT NULL,
    ts TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS price_samples_ticker_ts_idx ON price_samples(ticker, ts);

CREATE TABLE IF NOT EXISTS outcome_labels (
    id BIGSERIAL PRIMARY KEY,
    news_item_id BIGINT NOT NULL REFERENCES news_items(id) ON DELETE CASCADE,
    ticker TEXT NOT NULL,
    horizon TEXT NOT NULL,
    forward_return DOUBLE PRECISION NOT NULL,
    labeled_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (news_item_id, ticker, horizon)
);
"#;

/// GUID for an RSS article: its URL when non-empty, otherwise a hash of the
/// title (and source/published date) so the same headline is not stored twice.
pub fn news_guid(source: &str, title: &str, url: &str, published_at: Option<&str>) -> String {
    let url = url.trim();
    if !url.is_empty() {
        return url.to_string();
    }
    let mut hasher = Sha256::new();
    hasher.update(source.as_bytes());
    hasher.update(b"|");
    hasher.update(title.as_bytes());
    hasher.update(b"|");
    hasher.update(published_at.unwrap_or("").as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewsItemRow {
    pub id: i64,
    pub guid: String,
    pub source: String,
    pub title: String,
    pub content: String,
    pub url: String,
    pub published_at: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub tickers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewNewsItem {
    pub guid: String,
    pub source: String,
    pub title: String,
    pub content: String,
    pub url: String,
    pub published_at: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub ticker: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentimentScoreRow {
    pub id: i64,
    pub news_item_id: i64,
    pub ticker: String,
    pub model: String,
    pub model_version: String,
    pub label: String,
    pub score: f64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewSentimentScore {
    pub news_item_id: i64,
    pub ticker: String,
    pub model: String,
    pub model_version: String,
    pub label: String,
    pub score: f64,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRow {
    pub id: i64,
    pub account_id: String,
    pub ticker: String,
    pub action: String,
    pub confidence: f64,
    pub provider: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewDecision {
    pub account_id: String,
    pub ticker: String,
    pub action: String,
    pub confidence: f64,
    pub provider: String,
    pub payload: Value,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRow {
    pub id: i64,
    pub account_id: String,
    pub ticker: String,
    pub side: String,
    pub order_type: String,
    pub qty: i32,
    pub price: Option<f64>,
    pub status: String,
    pub client_order_id: Option<String>,
    pub broker_order_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewOrder {
    pub account_id: String,
    pub ticker: String,
    pub side: String,
    pub order_type: String,
    pub qty: i32,
    pub price: Option<f64>,
    pub status: String,
    pub client_order_id: Option<String>,
    pub broker_order_id: Option<String>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FillRow {
    pub id: i64,
    pub order_id: i64,
    pub qty: i32,
    pub price: f64,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewFill {
    pub order_id: i64,
    pub qty: i32,
    pub price: f64,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EquitySnapshotRow {
    pub id: i64,
    pub account_id: String,
    pub total_value: f64,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewEquitySnapshot {
    pub account_id: String,
    pub total_value: f64,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalibrationOutcomeRow {
    pub id: i64,
    pub provider: String,
    pub ticker: String,
    pub predicted: String,
    pub confidence: f64,
    pub outcome: bool,
    pub pnl: Option<f64>,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewCalibrationOutcome {
    pub provider: String,
    pub ticker: String,
    pub predicted: String,
    pub confidence: f64,
    pub outcome: bool,
    pub pnl: Option<f64>,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignalSnapshotRow {
    pub id: i64,
    pub ticker: String,
    pub computed_at: DateTime<Utc>,
    pub payload: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceSampleRow {
    pub id: i64,
    pub ticker: String,
    pub price: f64,
    pub ts: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutcomeLabelRow {
    pub id: i64,
    pub news_item_id: i64,
    pub ticker: String,
    pub horizon: String,
    pub forward_return: f64,
    pub labeled_at: DateTime<Utc>,
}

/// One row of the training export: an RSS item joined with its latest LLM/FinBERT
/// sentiment and its forward-return outcome label at one horizon.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelExportRow {
    pub news_item_id: i64,
    pub ticker: String,
    pub title: String,
    pub url: String,
    pub llm_label: Option<String>,
    pub llm_score: Option<f64>,
    pub model: Option<String>,
    pub model_version: Option<String>,
    pub horizon: Option<String>,
    pub forward_return: Option<f64>,
    pub first_seen_at: DateTime<Utc>,
}

/// Forward return of a price over `[seen_at, target_at]`, using the first price
/// sample at or after each instant. `None` when either endpoint is missing.
pub fn forward_return(
    samples: &[PriceSampleRow],
    seen_at: DateTime<Utc>,
    target_at: DateTime<Utc>,
) -> Option<f64> {
    let mut sorted: Vec<&PriceSampleRow> = samples.iter().collect();
    sorted.sort_by_key(|s| s.ts);
    let base = sorted.iter().find(|s| s.ts >= seen_at)?;
    let target = sorted.iter().find(|s| s.ts >= target_at)?;
    if base.price <= 0.0 {
        return None;
    }
    Some((target.price - base.price) / base.price)
}

/// Outcome horizon name and length in seconds.
pub const OUTCOME_HORIZONS: &[(&str, i64)] = &[("1h", 3600), ("1d", 86400)];

/// Compute forward-return outcome labels for recorded news items.
///
/// A news item × ticker × horizon is labeled once `now` is at or past the
/// horizon from `first_seen_at` and price samples cover both instants. Existing
/// labels are kept (one label per news item, ticker and horizon). Returns the
/// number of new labels written.
pub async fn label_outcomes(store: &dyn Store, now: DateTime<Utc>) -> Result<usize> {
    let items = store.recent_news_items(1000).await?;
    let existing = store.outcome_labels().await?;
    let mut written = 0usize;
    for item in items {
        for ticker in &item.tickers {
            let mut samples: Option<Vec<PriceSampleRow>> = None;
            for (horizon, seconds) in OUTCOME_HORIZONS {
                if existing.iter().any(|l| {
                    l.news_item_id == item.id && l.ticker == *ticker && l.horizon == *horizon
                }) {
                    continue;
                }
                let target = item.first_seen_at + chrono::Duration::seconds(*seconds);
                if now < target {
                    continue;
                }
                if samples.is_none() {
                    samples = Some(store.price_samples(ticker, None).await?);
                }
                let Some(samples) = samples.as_deref() else {
                    continue;
                };
                let Some(ret) = forward_return(samples, item.first_seen_at, target) else {
                    continue;
                };
                if store
                    .save_outcome_label(item.id, ticker, horizon, ret, now)
                    .await?
                {
                    written += 1;
                }
            }
        }
    }
    Ok(written)
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn save_state(&self, account_id: &str, key: &str, value: &Value) -> Result<()>;
    async fn load_state(&self, account_id: &str, key: &str) -> Result<Option<Value>>;

    async fn save_news_item(&self, item: &NewNewsItem) -> Result<i64>;
    async fn save_sentiment(&self, row: &NewSentimentScore) -> Result<i64>;
    async fn news_items_for_ticker(&self, ticker: &str) -> Result<Vec<NewsItemRow>>;
    /// Most recent raw news items of every ticker, newest first.
    async fn recent_news_items(&self, limit: i64) -> Result<Vec<NewsItemRow>>;

    async fn save_decision(&self, row: &NewDecision) -> Result<i64>;
    async fn recent_decisions(&self, limit: i64) -> Result<Vec<DecisionRow>>;

    async fn save_order(&self, row: &NewOrder) -> Result<i64>;
    async fn save_fill(&self, row: &NewFill) -> Result<i64>;
    async fn recent_orders(&self, limit: i64) -> Result<Vec<OrderRow>>;

    async fn save_equity(&self, row: &NewEquitySnapshot) -> Result<i64>;
    async fn equity_curve(
        &self,
        account_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<EquitySnapshotRow>>;

    async fn save_calibration_outcome(&self, row: &NewCalibrationOutcome) -> Result<i64>;
    async fn calibration_outcomes(&self, limit: i64) -> Result<Vec<CalibrationOutcomeRow>>;

    async fn save_signal_snapshot(
        &self,
        ticker: &str,
        computed_at: DateTime<Utc>,
        payload: &Value,
    ) -> Result<i64>;
    async fn recent_signal_snapshots(&self, limit: i64) -> Result<Vec<SignalSnapshotRow>>;

    async fn save_price_sample(&self, ticker: &str, price: f64, ts: DateTime<Utc>) -> Result<i64>;
    async fn price_samples(
        &self,
        ticker: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<PriceSampleRow>>;

    async fn save_outcome_label(
        &self,
        news_item_id: i64,
        ticker: &str,
        horizon: &str,
        forward_return: f64,
        labeled_at: DateTime<Utc>,
    ) -> Result<bool>;
    async fn outcome_labels(&self) -> Result<Vec<OutcomeLabelRow>>;
    async fn export_labels(&self, limit: i64) -> Result<Vec<LabelExportRow>>;
}

// ─── Postgres ─────────────────────────────────────────────────────────

/// Async Postgres store. One `tokio-postgres` connection; the driver is pure
/// Rust (no `libsqlite3-sys`, no OpenSSL).
pub struct PostgresStore {
    client: tokio_postgres::Client,
}

impl PostgresStore {
    pub async fn connect(url: &str) -> Result<Self> {
        let (client, connection) = tokio_postgres::connect(url, NoTls)
            .await
            .context("postgres: connect")?;
        tokio::spawn(async move {
            if let Err(e) = connection.await {
                log::error!("postgres connection closed: {e}");
            }
        });
        client
            .batch_execute(MIGRATIONS)
            .await
            .context("postgres: apply migrations")?;
        Ok(PostgresStore { client })
    }

    pub async fn migrate(&self) -> Result<()> {
        self.client
            .batch_execute(MIGRATIONS)
            .await
            .context("postgres: apply migrations")
    }
}

fn row_to_decision(row: &tokio_postgres::Row) -> DecisionRow {
    DecisionRow {
        id: row.get("id"),
        account_id: row.get("account_id"),
        ticker: row.get("ticker"),
        action: row.get("action"),
        confidence: row.get("confidence"),
        provider: row.get("provider"),
        payload: row.get("payload"),
        created_at: row.get("created_at"),
    }
}

fn row_to_order(row: &tokio_postgres::Row) -> OrderRow {
    OrderRow {
        id: row.get("id"),
        account_id: row.get("account_id"),
        ticker: row.get("ticker"),
        side: row.get("side"),
        order_type: row.get("order_type"),
        qty: row.get("qty"),
        price: row.get("price"),
        status: row.get("status"),
        client_order_id: row.get("client_order_id"),
        broker_order_id: row.get("broker_order_id"),
        created_at: row.get("created_at"),
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn save_state(&self, account_id: &str, key: &str, value: &Value) -> Result<()> {
        self.client
            .execute(
                "INSERT INTO runtime_state (account_id, key, value, updated_at)
                 VALUES ($1, $2, $3, now())
                 ON CONFLICT (account_id, key) DO UPDATE
                 SET value = EXCLUDED.value, updated_at = now()",
                &[&account_id, &key, value],
            )
            .await
            .context("postgres: save runtime_state")?;
        Ok(())
    }

    async fn load_state(&self, account_id: &str, key: &str) -> Result<Option<Value>> {
        let row = self
            .client
            .query_opt(
                "SELECT value FROM runtime_state WHERE account_id = $1 AND key = $2",
                &[&account_id, &key],
            )
            .await
            .context("postgres: load runtime_state")?;
        Ok(row.map(|r| r.get("value")))
    }

    async fn save_news_item(&self, item: &NewNewsItem) -> Result<i64> {
        let tickers = vec![item.ticker.clone()];
        let row = self
            .client
            .query_one(
                "INSERT INTO news_items (guid, source, title, content, url, published_at, first_seen_at, tickers)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                 ON CONFLICT (guid) DO UPDATE
                 SET tickers = (SELECT array_agg(DISTINCT t ORDER BY t)
                                FROM unnest(news_items.tickers || EXCLUDED.tickers) t)
                 RETURNING id",
                &[
                    &item.guid,
                    &item.source,
                    &item.title,
                    &item.content,
                    &item.url,
                    &item.published_at,
                    &item.first_seen_at,
                    &tickers,
                ],
            )
            .await
            .context("postgres: save news_item")?;
        Ok(row.get("id"))
    }

    async fn save_sentiment(&self, row: &NewSentimentScore) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO sentiment_scores (news_item_id, ticker, model, model_version, label, score, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)
                 ON CONFLICT (news_item_id, ticker, model, model_version) DO UPDATE
                 SET label = EXCLUDED.label, score = EXCLUDED.score, created_at = EXCLUDED.created_at
                 RETURNING id",
                &[
                    &row.news_item_id,
                    &row.ticker,
                    &row.model,
                    &row.model_version,
                    &row.label,
                    &row.score,
                    &row.created_at,
                ],
            )
            .await
            .context("postgres: save sentiment")?;
        Ok(r.get("id"))
    }

    async fn news_items_for_ticker(&self, ticker: &str) -> Result<Vec<NewsItemRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, guid, source, title, content, url, published_at, first_seen_at, tickers
                 FROM news_items WHERE $1 = ANY(tickers) ORDER BY id",
                &[&ticker],
            )
            .await
            .context("postgres: news_items_for_ticker")?;
        Ok(rows
            .iter()
            .map(|r| NewsItemRow {
                id: r.get("id"),
                guid: r.get("guid"),
                source: r.get("source"),
                title: r.get("title"),
                content: r.get("content"),
                url: r.get("url"),
                published_at: r.get("published_at"),
                first_seen_at: r.get("first_seen_at"),
                tickers: r.get("tickers"),
            })
            .collect())
    }

    async fn recent_news_items(&self, limit: i64) -> Result<Vec<NewsItemRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, guid, source, title, content, url, published_at, first_seen_at, tickers
                 FROM news_items ORDER BY id DESC LIMIT $1",
                &[&limit],
            )
            .await
            .context("postgres: recent_news_items")?;
        Ok(rows
            .iter()
            .map(|r| NewsItemRow {
                id: r.get("id"),
                guid: r.get("guid"),
                source: r.get("source"),
                title: r.get("title"),
                content: r.get("content"),
                url: r.get("url"),
                published_at: r.get("published_at"),
                first_seen_at: r.get("first_seen_at"),
                tickers: r.get("tickers"),
            })
            .collect())
    }

    async fn save_decision(&self, row: &NewDecision) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO decisions (account_id, ticker, action, confidence, provider, payload, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
                &[
                    &row.account_id,
                    &row.ticker,
                    &row.action,
                    &row.confidence,
                    &row.provider,
                    &row.payload,
                    &row.created_at,
                ],
            )
            .await
            .context("postgres: save decision")?;
        Ok(r.get("id"))
    }

    async fn recent_decisions(&self, limit: i64) -> Result<Vec<DecisionRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, account_id, ticker, action, confidence, provider, payload, created_at
                 FROM decisions ORDER BY id DESC LIMIT $1",
                &[&limit],
            )
            .await
            .context("postgres: recent_decisions")?;
        Ok(rows.iter().map(row_to_decision).collect())
    }

    async fn save_order(&self, row: &NewOrder) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO orders (account_id, ticker, side, order_type, qty, price, status,
                    client_order_id, broker_order_id, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) RETURNING id",
                &[
                    &row.account_id,
                    &row.ticker,
                    &row.side,
                    &row.order_type,
                    &row.qty,
                    &row.price,
                    &row.status,
                    &row.client_order_id,
                    &row.broker_order_id,
                    &row.created_at,
                ],
            )
            .await
            .context("postgres: save order")?;
        Ok(r.get("id"))
    }

    async fn save_fill(&self, row: &NewFill) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO fills (order_id, qty, price, ts) VALUES ($1, $2, $3, $4) RETURNING id",
                &[&row.order_id, &row.qty, &row.price, &row.ts],
            )
            .await
            .context("postgres: save fill")?;
        Ok(r.get("id"))
    }

    async fn recent_orders(&self, limit: i64) -> Result<Vec<OrderRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, account_id, ticker, side, order_type, qty, price, status,
                        client_order_id, broker_order_id, created_at
                 FROM orders ORDER BY id DESC LIMIT $1",
                &[&limit],
            )
            .await
            .context("postgres: recent_orders")?;
        Ok(rows.iter().map(row_to_order).collect())
    }

    async fn save_equity(&self, row: &NewEquitySnapshot) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO equity_snapshots (account_id, total_value, ts) VALUES ($1, $2, $3) RETURNING id",
                &[&row.account_id, &row.total_value, &row.ts],
            )
            .await
            .context("postgres: save equity")?;
        Ok(r.get("id"))
    }

    async fn equity_curve(
        &self,
        account_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<EquitySnapshotRow>> {
        let rows = match account_id {
            Some(a) => self
                .client
                .query(
                    "SELECT id, account_id, total_value, ts FROM equity_snapshots
                     WHERE account_id = $1 ORDER BY ts DESC LIMIT $2",
                    &[&a, &limit],
                )
                .await
                .context("postgres: equity_curve")?,
            None => self
                .client
                .query(
                    "SELECT id, account_id, total_value, ts FROM equity_snapshots
                     ORDER BY ts DESC LIMIT $1",
                    &[&limit],
                )
                .await
                .context("postgres: equity_curve")?,
        };
        Ok(rows
            .iter()
            .map(|r| EquitySnapshotRow {
                id: r.get("id"),
                account_id: r.get("account_id"),
                total_value: r.get("total_value"),
                ts: r.get("ts"),
            })
            .collect())
    }

    async fn save_calibration_outcome(&self, row: &NewCalibrationOutcome) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO calibration_outcomes (provider, ticker, predicted, confidence, outcome, pnl, ts)
                 VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id",
                &[
                    &row.provider,
                    &row.ticker,
                    &row.predicted,
                    &row.confidence,
                    &row.outcome,
                    &row.pnl,
                    &row.ts,
                ],
            )
            .await
            .context("postgres: save calibration_outcome")?;
        Ok(r.get("id"))
    }

    async fn calibration_outcomes(&self, limit: i64) -> Result<Vec<CalibrationOutcomeRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, provider, ticker, predicted, confidence, outcome, pnl, ts FROM (
                    SELECT * FROM calibration_outcomes ORDER BY id DESC LIMIT $1
                 ) t ORDER BY id ASC",
                &[&limit],
            )
            .await
            .context("postgres: calibration_outcomes")?;
        Ok(rows
            .iter()
            .map(|r| CalibrationOutcomeRow {
                id: r.get("id"),
                provider: r.get("provider"),
                ticker: r.get("ticker"),
                predicted: r.get("predicted"),
                confidence: r.get("confidence"),
                outcome: r.get("outcome"),
                pnl: r.get("pnl"),
                ts: r.get("ts"),
            })
            .collect())
    }

    async fn save_signal_snapshot(
        &self,
        ticker: &str,
        computed_at: DateTime<Utc>,
        payload: &Value,
    ) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO signal_snapshots (ticker, computed_at, payload)
                 VALUES ($1, $2, $3) RETURNING id",
                &[&ticker, &computed_at, payload],
            )
            .await
            .context("postgres: save signal_snapshot")?;
        Ok(r.get("id"))
    }

    async fn recent_signal_snapshots(&self, limit: i64) -> Result<Vec<SignalSnapshotRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, ticker, computed_at, payload FROM signal_snapshots
                 ORDER BY id DESC LIMIT $1",
                &[&limit],
            )
            .await
            .context("postgres: recent_signal_snapshots")?;
        Ok(rows
            .iter()
            .map(|r| SignalSnapshotRow {
                id: r.get("id"),
                ticker: r.get("ticker"),
                computed_at: r.get("computed_at"),
                payload: r.get("payload"),
            })
            .collect())
    }

    async fn save_price_sample(&self, ticker: &str, price: f64, ts: DateTime<Utc>) -> Result<i64> {
        let r = self
            .client
            .query_one(
                "INSERT INTO price_samples (ticker, price, ts) VALUES ($1, $2, $3) RETURNING id",
                &[&ticker, &price, &ts],
            )
            .await
            .context("postgres: save price_sample")?;
        Ok(r.get("id"))
    }

    async fn price_samples(
        &self,
        ticker: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<PriceSampleRow>> {
        let rows = match since {
            Some(since) => self
                .client
                .query(
                    "SELECT id, ticker, price, ts FROM price_samples
                     WHERE ticker = $1 AND ts >= $2 ORDER BY ts",
                    &[&ticker, &since],
                )
                .await
                .context("postgres: price_samples")?,
            None => self
                .client
                .query(
                    "SELECT id, ticker, price, ts FROM price_samples
                     WHERE ticker = $1 ORDER BY ts",
                    &[&ticker],
                )
                .await
                .context("postgres: price_samples")?,
        };
        Ok(rows
            .iter()
            .map(|r| PriceSampleRow {
                id: r.get("id"),
                ticker: r.get("ticker"),
                price: r.get("price"),
                ts: r.get("ts"),
            })
            .collect())
    }

    async fn save_outcome_label(
        &self,
        news_item_id: i64,
        ticker: &str,
        horizon: &str,
        forward_return: f64,
        labeled_at: DateTime<Utc>,
    ) -> Result<bool> {
        let n = self
            .client
            .execute(
                "INSERT INTO outcome_labels (news_item_id, ticker, horizon, forward_return, labeled_at)
                 VALUES ($1, $2, $3, $4, $5)
                 ON CONFLICT (news_item_id, ticker, horizon) DO NOTHING",
                &[&news_item_id, &ticker, &horizon, &forward_return, &labeled_at],
            )
            .await
            .context("postgres: save outcome_label")?;
        Ok(n > 0)
    }

    async fn outcome_labels(&self) -> Result<Vec<OutcomeLabelRow>> {
        let rows = self
            .client
            .query(
                "SELECT id, news_item_id, ticker, horizon, forward_return, labeled_at
                 FROM outcome_labels ORDER BY id",
                &[],
            )
            .await
            .context("postgres: outcome_labels")?;
        Ok(rows
            .iter()
            .map(|r| OutcomeLabelRow {
                id: r.get("id"),
                news_item_id: r.get("news_item_id"),
                ticker: r.get("ticker"),
                horizon: r.get("horizon"),
                forward_return: r.get("forward_return"),
                labeled_at: r.get("labeled_at"),
            })
            .collect())
    }

    async fn export_labels(&self, limit: i64) -> Result<Vec<LabelExportRow>> {
        let rows = self
            .client
            .query(
                "SELECT n.id, t.ticker, n.title, n.url, s.label, s.score, s.model, s.model_version,
                        l.horizon, l.forward_return, n.first_seen_at
                 FROM news_items n
                 CROSS JOIN LATERAL unnest(n.tickers) AS t(ticker)
                 LEFT JOIN LATERAL (
                     SELECT label, score, model, model_version FROM sentiment_scores s
                     WHERE s.news_item_id = n.id AND s.ticker = t.ticker
                     ORDER BY s.id DESC LIMIT 1
                 ) s ON true
                 LEFT JOIN outcome_labels l ON l.news_item_id = n.id AND l.ticker = t.ticker
                 ORDER BY n.id DESC LIMIT $1",
                &[&limit],
            )
            .await
            .context("postgres: export_labels")?;
        Ok(rows
            .iter()
            .map(|r| LabelExportRow {
                news_item_id: r.get("id"),
                ticker: r.get("ticker"),
                title: r.get("title"),
                url: r.get("url"),
                llm_label: r.get("label"),
                llm_score: r.get("score"),
                model: r.get("model"),
                model_version: r.get("model_version"),
                horizon: r.get("horizon"),
                forward_return: r.get("forward_return"),
                first_seen_at: r.get("first_seen_at"),
            })
            .collect())
    }
}

// ─── In-memory store (tests, database-less fallback) ──────────────────

#[derive(Default)]
struct MemoryData {
    state: HashMap<(String, String), Value>,
    news: Vec<NewsItemRow>,
    sentiments: Vec<SentimentScoreRow>,
    decisions: Vec<DecisionRow>,
    orders: Vec<OrderRow>,
    fills: Vec<FillRow>,
    equity: Vec<EquitySnapshotRow>,
    calibration: Vec<CalibrationOutcomeRow>,
    snapshots: Vec<SignalSnapshotRow>,
    prices: Vec<PriceSampleRow>,
    labels: Vec<OutcomeLabelRow>,
    next_id: i64,
}

impl MemoryData {
    fn next_id(&mut self) -> i64 {
        self.next_id += 1;
        self.next_id
    }
}

/// In-process [`Store`] with the same semantics as [`PostgresStore`]; used by
/// tests and whenever `[db].enabled` is false.
#[derive(Default)]
pub struct MemoryStore {
    data: Mutex<MemoryData>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, MemoryData>> {
        self.data
            .lock()
            .map_err(|_| anyhow!("store: lock poisoned"))
    }
}

#[async_trait]
impl Store for MemoryStore {
    async fn save_state(&self, account_id: &str, key: &str, value: &Value) -> Result<()> {
        self.lock()?
            .state
            .insert((account_id.to_string(), key.to_string()), value.clone());
        Ok(())
    }

    async fn load_state(&self, account_id: &str, key: &str) -> Result<Option<Value>> {
        Ok(self
            .lock()?
            .state
            .get(&(account_id.to_string(), key.to_string()))
            .cloned())
    }

    async fn save_news_item(&self, item: &NewNewsItem) -> Result<i64> {
        let mut data = self.lock()?;
        if let Some(existing) = data.news.iter_mut().find(|n| n.guid == item.guid) {
            if !existing.tickers.contains(&item.ticker) {
                existing.tickers.push(item.ticker.clone());
                // Postgres keeps the array sorted (array_agg ... ORDER BY);
                // both stores must agree on the canonical order.
                existing.tickers.sort();
            }
            return Ok(existing.id);
        }
        let id = data.next_id();
        data.news.push(NewsItemRow {
            id,
            guid: item.guid.clone(),
            source: item.source.clone(),
            title: item.title.clone(),
            content: item.content.clone(),
            url: item.url.clone(),
            published_at: item.published_at.clone(),
            first_seen_at: item.first_seen_at,
            tickers: vec![item.ticker.clone()],
        });
        Ok(id)
    }

    async fn save_sentiment(&self, row: &NewSentimentScore) -> Result<i64> {
        let mut data = self.lock()?;
        if let Some(existing) = data.sentiments.iter_mut().find(|s| {
            s.news_item_id == row.news_item_id
                && s.ticker == row.ticker
                && s.model == row.model
                && s.model_version == row.model_version
        }) {
            existing.label = row.label.clone();
            existing.score = row.score;
            existing.created_at = row.created_at;
            return Ok(existing.id);
        }
        let id = data.next_id();
        data.sentiments.push(SentimentScoreRow {
            id,
            news_item_id: row.news_item_id,
            ticker: row.ticker.clone(),
            model: row.model.clone(),
            model_version: row.model_version.clone(),
            label: row.label.clone(),
            score: row.score,
            created_at: row.created_at,
        });
        Ok(id)
    }

    async fn news_items_for_ticker(&self, ticker: &str) -> Result<Vec<NewsItemRow>> {
        Ok(self
            .lock()?
            .news
            .iter()
            .filter(|n| n.tickers.iter().any(|t| t == ticker))
            .cloned()
            .collect())
    }

    async fn recent_news_items(&self, limit: i64) -> Result<Vec<NewsItemRow>> {
        let data = self.lock()?;
        Ok(data
            .news
            .iter()
            .rev()
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn save_decision(&self, row: &NewDecision) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.decisions.push(DecisionRow {
            id,
            account_id: row.account_id.clone(),
            ticker: row.ticker.clone(),
            action: row.action.clone(),
            confidence: row.confidence,
            provider: row.provider.clone(),
            payload: row.payload.clone(),
            created_at: row.created_at,
        });
        Ok(id)
    }

    async fn recent_decisions(&self, limit: i64) -> Result<Vec<DecisionRow>> {
        let data = self.lock()?;
        Ok(data
            .decisions
            .iter()
            .rev()
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn save_order(&self, row: &NewOrder) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.orders.push(OrderRow {
            id,
            account_id: row.account_id.clone(),
            ticker: row.ticker.clone(),
            side: row.side.clone(),
            order_type: row.order_type.clone(),
            qty: row.qty,
            price: row.price,
            status: row.status.clone(),
            client_order_id: row.client_order_id.clone(),
            broker_order_id: row.broker_order_id.clone(),
            created_at: row.created_at,
        });
        Ok(id)
    }

    async fn save_fill(&self, row: &NewFill) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.fills.push(FillRow {
            id,
            order_id: row.order_id,
            qty: row.qty,
            price: row.price,
            ts: row.ts,
        });
        Ok(id)
    }

    async fn recent_orders(&self, limit: i64) -> Result<Vec<OrderRow>> {
        let data = self.lock()?;
        Ok(data
            .orders
            .iter()
            .rev()
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn save_equity(&self, row: &NewEquitySnapshot) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.equity.push(EquitySnapshotRow {
            id,
            account_id: row.account_id.clone(),
            total_value: row.total_value,
            ts: row.ts,
        });
        Ok(id)
    }

    async fn equity_curve(
        &self,
        account_id: Option<&str>,
        limit: i64,
    ) -> Result<Vec<EquitySnapshotRow>> {
        let data = self.lock()?;
        Ok(data
            .equity
            .iter()
            .rev()
            .filter(|e| account_id.is_none_or(|a| e.account_id == a))
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn save_calibration_outcome(&self, row: &NewCalibrationOutcome) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.calibration.push(CalibrationOutcomeRow {
            id,
            provider: row.provider.clone(),
            ticker: row.ticker.clone(),
            predicted: row.predicted.clone(),
            confidence: row.confidence,
            outcome: row.outcome,
            pnl: row.pnl,
            ts: row.ts,
        });
        Ok(id)
    }

    async fn calibration_outcomes(&self, limit: i64) -> Result<Vec<CalibrationOutcomeRow>> {
        let data = self.lock()?;
        let skip = data.calibration.len().saturating_sub(limit.max(0) as usize);
        Ok(data.calibration[skip..].to_vec())
    }

    async fn save_signal_snapshot(
        &self,
        ticker: &str,
        computed_at: DateTime<Utc>,
        payload: &Value,
    ) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.snapshots.push(SignalSnapshotRow {
            id,
            ticker: ticker.to_string(),
            computed_at,
            payload: payload.clone(),
        });
        Ok(id)
    }

    async fn recent_signal_snapshots(&self, limit: i64) -> Result<Vec<SignalSnapshotRow>> {
        let data = self.lock()?;
        Ok(data
            .snapshots
            .iter()
            .rev()
            .take(limit.max(0) as usize)
            .cloned()
            .collect())
    }

    async fn save_price_sample(&self, ticker: &str, price: f64, ts: DateTime<Utc>) -> Result<i64> {
        let mut data = self.lock()?;
        let id = data.next_id();
        data.prices.push(PriceSampleRow {
            id,
            ticker: ticker.to_string(),
            price,
            ts,
        });
        Ok(id)
    }

    async fn price_samples(
        &self,
        ticker: &str,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<PriceSampleRow>> {
        let data = self.lock()?;
        let mut out: Vec<PriceSampleRow> = data
            .prices
            .iter()
            .filter(|p| p.ticker == ticker && since.is_none_or(|s| p.ts >= s))
            .cloned()
            .collect();
        out.sort_by_key(|p| p.ts);
        Ok(out)
    }

    async fn save_outcome_label(
        &self,
        news_item_id: i64,
        ticker: &str,
        horizon: &str,
        forward_return: f64,
        labeled_at: DateTime<Utc>,
    ) -> Result<bool> {
        let mut data = self.lock()?;
        if data
            .labels
            .iter()
            .any(|l| l.news_item_id == news_item_id && l.ticker == ticker && l.horizon == horizon)
        {
            return Ok(false);
        }
        let id = data.next_id();
        data.labels.push(OutcomeLabelRow {
            id,
            news_item_id,
            ticker: ticker.to_string(),
            horizon: horizon.to_string(),
            forward_return,
            labeled_at,
        });
        Ok(true)
    }

    async fn outcome_labels(&self) -> Result<Vec<OutcomeLabelRow>> {
        Ok(self.lock()?.labels.clone())
    }

    async fn export_labels(&self, limit: i64) -> Result<Vec<LabelExportRow>> {
        let data = self.lock()?;
        let mut out = Vec::new();
        for news in data.news.iter().rev().take(limit.max(0) as usize) {
            for ticker in &news.tickers {
                let sentiment = data
                    .sentiments
                    .iter()
                    .rev()
                    .find(|s| s.news_item_id == news.id && &s.ticker == ticker);
                let labels: Vec<&OutcomeLabelRow> = data
                    .labels
                    .iter()
                    .filter(|l| l.news_item_id == news.id && &l.ticker == ticker)
                    .collect();
                if labels.is_empty() {
                    out.push(LabelExportRow {
                        news_item_id: news.id,
                        ticker: ticker.clone(),
                        title: news.title.clone(),
                        url: news.url.clone(),
                        llm_label: sentiment.map(|s| s.label.clone()),
                        llm_score: sentiment.map(|s| s.score),
                        model: sentiment.map(|s| s.model.clone()),
                        model_version: sentiment.map(|s| s.model_version.clone()),
                        horizon: None,
                        forward_return: None,
                        first_seen_at: news.first_seen_at,
                    });
                } else {
                    for label in labels {
                        out.push(LabelExportRow {
                            news_item_id: news.id,
                            ticker: ticker.clone(),
                            title: news.title.clone(),
                            url: news.url.clone(),
                            llm_label: sentiment.map(|s| s.label.clone()),
                            llm_score: sentiment.map(|s| s.score),
                            model: sentiment.map(|s| s.model.clone()),
                            model_version: sentiment.map(|s| s.model_version.clone()),
                            horizon: Some(label.horizon.clone()),
                            forward_return: Some(label.forward_return),
                            first_seen_at: news.first_seen_at,
                        });
                    }
                }
            }
        }
        Ok(out)
    }
}

// ─── Synchronous runtime_state bridge ─────────────────────────────────

enum SyncCmd {
    Load {
        account_id: String,
        key: String,
        reply: std::sync::mpsc::Sender<Result<Option<Value>>>,
    },
    Save {
        account_id: String,
        key: String,
        value: Value,
        reply: std::sync::mpsc::Sender<Result<()>>,
    },
}

/// Synchronous facade over Postgres for the sync state owners. One dedicated
/// thread owns its own current-thread runtime and connection; a call blocks
/// until the query completes.
pub struct PostgresSyncClient {
    tx: std::sync::mpsc::Sender<SyncCmd>,
}

impl PostgresSyncClient {
    pub fn connect(url: &str) -> Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<SyncCmd>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
        let url = url.to_string();
        std::thread::Builder::new()
            .name("mb-pg-state".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        let _ = ready_tx.send(Err(anyhow!("postgres sync: runtime: {e}")));
                        return;
                    }
                };
                let client = rt.block_on(async {
                    let (client, connection) = tokio_postgres::connect(&url, NoTls)
                        .await
                        .context("postgres sync: connect")?;
                    tokio::spawn(async move {
                        if let Err(e) = connection.await {
                            log::error!("postgres sync connection closed: {e}");
                        }
                    });
                    client
                        .batch_execute(MIGRATIONS)
                        .await
                        .context("postgres sync: apply migrations")?;
                    Ok::<_, anyhow::Error>(client)
                });
                let client = match client {
                    Ok(c) => {
                        let _ = ready_tx.send(Ok(()));
                        c
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                while let Ok(cmd) = rx.recv() {
                    match cmd {
                        SyncCmd::Load {
                            account_id,
                            key,
                            reply,
                        } => {
                            let res = rt.block_on(async {
                                client
                                    .query_opt(
                                        "SELECT value FROM runtime_state WHERE account_id = $1 AND key = $2",
                                        &[&account_id, &key],
                                    )
                                    .await
                                    .context("postgres sync: load runtime_state")
                                    .map(|row| row.map(|r| r.get::<_, Value>("value")))
                            });
                            let _ = reply.send(res);
                        }
                        SyncCmd::Save {
                            account_id,
                            key,
                            value,
                            reply,
                        } => {
                            let res = rt.block_on(async {
                                let params: &[&(dyn tokio_postgres::types::ToSql + Sync)] =
                                    &[&account_id, &key, &value];
                                client
                                    .execute(
                                        "INSERT INTO runtime_state (account_id, key, value, updated_at)
                                         VALUES ($1, $2, $3, now())
                                         ON CONFLICT (account_id, key) DO UPDATE
                                         SET value = EXCLUDED.value, updated_at = now()",
                                        params,
                                    )
                                    .await
                                    .context("postgres sync: save runtime_state")
                                    .map(|_| ())
                            });
                            let _ = reply.send(res);
                        }
                    }
                }
            })
            .context("postgres sync: spawn thread")?;
        ready_rx
            .recv()
            .context("postgres sync: thread exited during connect")??;
        Ok(PostgresSyncClient { tx })
    }

    pub fn load_state(&self, account_id: &str, key: &str) -> Result<Option<Value>> {
        let (reply, rx) = std::sync::mpsc::channel();
        self.tx
            .send(SyncCmd::Load {
                account_id: account_id.to_string(),
                key: key.to_string(),
                reply,
            })
            .map_err(|_| anyhow!("postgres sync: writer thread is gone"))?;
        rx.recv()
            .map_err(|_| anyhow!("postgres sync: writer thread is gone"))?
    }

    pub fn save_state(&self, account_id: &str, key: &str, value: &Value) -> Result<()> {
        let (reply, rx) = std::sync::mpsc::channel();
        self.tx
            .send(SyncCmd::Save {
                account_id: account_id.to_string(),
                key: key.to_string(),
                value: value.clone(),
                reply,
            })
            .map_err(|_| anyhow!("postgres sync: writer thread is gone"))?;
        rx.recv()
            .map_err(|_| anyhow!("postgres sync: writer thread is gone"))?
    }
}

/// Helper: build an `Arc<dyn Store>` from a connected Postgres store.
pub fn postgres_store(store: PostgresStore) -> Arc<dyn Store> {
    Arc::new(store)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Duration;

    fn news(guid: &str, ticker: &str) -> NewNewsItem {
        NewNewsItem {
            guid: guid.to_string(),
            source: "rss:test".into(),
            title: "Sber reports profit".into(),
            content: "body".into(),
            url: String::new(),
            published_at: None,
            first_seen_at: Utc::now(),
            ticker: ticker.to_string(),
        }
    }

    #[tokio::test]
    async fn memory_store_dedups_news_by_guid_and_keeps_tickers() {
        let store = MemoryStore::new();
        let a = store.save_news_item(&news("g1", "SBER")).await.unwrap();
        let b = store.save_news_item(&news("g1", "GAZP")).await.unwrap();
        assert_eq!(a, b, "same GUID is one row");
        let items = store.news_items_for_ticker("GAZP").await.unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].tickers,
            vec!["GAZP", "SBER"],
            "canonical sorted order"
        );
    }

    #[test]
    fn guid_prefers_url_and_hashes_title_otherwise() {
        assert_eq!(news_guid("rss", "t", "https://x/1", None), "https://x/1");
        let a = news_guid("rss", "same title", "", Some("today"));
        let b = news_guid("rss", "same title", "", Some("today"));
        let c = news_guid("rss", "other title", "", Some("today"));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[tokio::test]
    async fn decision_order_fill_equity_and_calibration_roundtrip() {
        let store = MemoryStore::new();
        let now = Utc::now();
        store
            .save_decision(&NewDecision {
                account_id: "acc".into(),
                ticker: "SBER".into(),
                action: "Buy".into(),
                confidence: 0.8,
                provider: "test".into(),
                payload: serde_json::json!({"decision": {"action": "Buy"}}),
                created_at: now,
            })
            .await
            .unwrap();
        assert_eq!(store.recent_decisions(10).await.unwrap().len(), 1);

        let order_id = store
            .save_order(&NewOrder {
                account_id: "acc".into(),
                ticker: "SBER".into(),
                side: "Buy".into(),
                order_type: "Limit".into(),
                qty: 10,
                price: Some(100.0),
                status: "Filled".into(),
                client_order_id: Some("mb_1".into()),
                broker_order_id: Some("b1".into()),
                created_at: now,
            })
            .await
            .unwrap();
        store
            .save_fill(&NewFill {
                order_id,
                qty: 10,
                price: 100.0,
                ts: now,
            })
            .await
            .unwrap();
        assert_eq!(
            store.recent_orders(10).await.unwrap()[0]
                .broker_order_id
                .as_deref(),
            Some("b1")
        );

        store
            .save_equity(&NewEquitySnapshot {
                account_id: "acc".into(),
                total_value: 1000.0,
                ts: now,
            })
            .await
            .unwrap();
        store
            .save_equity(&NewEquitySnapshot {
                account_id: "acc".into(),
                total_value: 1010.0,
                ts: now + Duration::seconds(5),
            })
            .await
            .unwrap();
        let curve = store.equity_curve(Some("acc"), 10).await.unwrap();
        assert_eq!(curve.len(), 2);

        store
            .save_calibration_outcome(&NewCalibrationOutcome {
                provider: "llm".into(),
                ticker: "SBER".into(),
                predicted: "Buy".into(),
                confidence: 0.8,
                outcome: true,
                pnl: Some(10.0),
                ts: now,
            })
            .await
            .unwrap();
        let rows = store.calibration_outcomes(10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].outcome);
    }

    #[tokio::test]
    async fn forward_return_uses_first_sample_at_or_after_both_instants() {
        let start = Utc::now();
        let samples = vec![
            PriceSampleRow {
                id: 1,
                ticker: "SBER".into(),
                price: 100.0,
                ts: start,
            },
            PriceSampleRow {
                id: 2,
                ticker: "SBER".into(),
                price: 110.0,
                ts: start + Duration::hours(1),
            },
        ];
        let ret = forward_return(&samples, start, start + Duration::minutes(59)).unwrap();
        assert!((ret - 0.10).abs() < 1e-9);
        assert!(
            forward_return(&samples, start, start + Duration::hours(2)).is_none(),
            "no sample at the target horizon yet"
        );
    }

    #[tokio::test]
    async fn label_outcomes_derives_forward_returns_for_each_horizon() {
        let store = MemoryStore::new();
        let seen = Utc::now();
        let id = store
            .save_news_item(&NewNewsItem {
                first_seen_at: seen,
                ..news("g3", "SBER")
            })
            .await
            .unwrap();
        store.save_price_sample("SBER", 100.0, seen).await.unwrap();
        store
            .save_price_sample("SBER", 105.0, seen + Duration::hours(1))
            .await
            .unwrap();
        store
            .save_price_sample("SBER", 110.0, seen + Duration::hours(24))
            .await
            .unwrap();
        // Before the horizon: nothing is labeled yet.
        assert_eq!(
            label_outcomes(&store, seen + Duration::minutes(30))
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            label_outcomes(&store, seen + Duration::hours(2))
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            label_outcomes(&store, seen + Duration::hours(25))
                .await
                .unwrap(),
            1
        );
        let labels = store.outcome_labels().await.unwrap();
        assert_eq!(labels.len(), 2);
        assert_eq!(labels[0].news_item_id, id);
        assert_eq!(labels[0].horizon, "1h");
        assert!((labels[0].forward_return - 0.05).abs() < 1e-9);
        assert_eq!(labels[1].horizon, "1d");
        assert!((labels[1].forward_return - 0.10).abs() < 1e-9);
    }

    #[tokio::test]
    async fn outcome_labels_are_unique_and_export_joins_sentiment() {
        let store = MemoryStore::new();
        let id = store.save_news_item(&news("g2", "SBER")).await.unwrap();
        store
            .save_sentiment(&NewSentimentScore {
                news_item_id: id,
                ticker: "SBER".into(),
                model: "finbert".into(),
                model_version: "v1".into(),
                label: "Positive".into(),
                score: 0.7,
                created_at: Utc::now(),
            })
            .await
            .unwrap();
        assert!(
            store
                .save_outcome_label(id, "SBER", "1h", 0.01, Utc::now())
                .await
                .unwrap()
        );
        assert!(
            !store
                .save_outcome_label(id, "SBER", "1h", 0.02, Utc::now())
                .await
                .unwrap(),
            "one label per news x ticker x horizon"
        );
        let rows = store.export_labels(10).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].llm_label.as_deref(), Some("Positive"));
        assert_eq!(rows[0].horizon.as_deref(), Some("1h"));
    }
}

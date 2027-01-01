//! Run correlation ids and log-only research metrics.
//!
//! There is no metrics server in this project, so observability is a WARN line
//! an external log pipeline can match on:
//! - every research run logs a `run_id` shared by all its steps,
//! - the empty-report share is warned about once it crosses a threshold,
//! - serving a stale report (or failing a background refresh) is warned about
//!   so a stalled refresh loop is visible.
//!
//! [`ResearchMetrics::snapshot`] exposes the counters for tests or a future
//! dashboard endpoint.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Alert when more than this share of runs produced an empty report ...
pub const EMPTY_SHARE_ALERT: f64 = 0.2;
/// ... and only after enough runs to make the share meaningful.
pub const EMPTY_ALERT_MIN_RUNS: u64 = 10;

/// Counters shared by the legacy agent and the graph runner.
#[derive(Debug, Default)]
pub struct ResearchMetrics {
    runs: AtomicU64,
    empty: AtomicU64,
    stale_served: AtomicU64,
    refresh_failures: AtomicU64,
}

/// Point-in-time copy of the counters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResearchSnapshot {
    pub runs: u64,
    pub empty: u64,
    pub stale_served: u64,
    pub refresh_failures: u64,
}

impl ResearchSnapshot {
    pub fn empty_share(&self) -> f64 {
        if self.runs == 0 {
            0.0
        } else {
            self.empty as f64 / self.runs as f64
        }
    }
}

impl ResearchMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// Generate a short correlation id for one research run. Time-based, so
    /// ids sort roughly by start; no external dependency needed.
    pub fn new_run_id(ticker: &str) -> String {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        format!(
            "res-{}-{:08x}{:04x}",
            mb_core::bare_ticker(ticker).to_lowercase(),
            nanos,
            seq & 0xffff
        )
    }

    /// Finish one run: log the outcome and warn when the empty share is high.
    pub fn record_run(&self, run_id: &str, ticker: &str, empty: bool) {
        let runs = self.runs.fetch_add(1, Ordering::Relaxed) + 1;
        let empty_count = if empty {
            self.empty.fetch_add(1, Ordering::Relaxed) + 1
        } else {
            self.empty.load(Ordering::Relaxed)
        };
        if empty {
            log::warn!("{run_id}: research finished empty for {ticker}");
        } else {
            log::info!("{run_id}: research finished for {ticker}");
        }
        let share = empty_count as f64 / runs as f64;
        if runs >= EMPTY_ALERT_MIN_RUNS && share > EMPTY_SHARE_ALERT {
            log::warn!(
                "{run_id}: empty research reports at {:.0}% over the last {runs} runs (threshold {:.0}%)",
                share * 100.0,
                EMPTY_SHARE_ALERT * 100.0
            );
        }
    }

    /// A stale report was served while a refresh was due.
    pub fn record_stale_served(
        &self,
        run_id: &str,
        ticker: &str,
        age: Duration,
        refresh_after: Duration,
    ) {
        self.stale_served.fetch_add(1, Ordering::Relaxed);
        if age > refresh_after * 2 {
            log::warn!(
                "{run_id}: stale report for {ticker} is {}s old (refresh threshold {}s) — refresh overdue",
                age.as_secs(),
                refresh_after.as_secs()
            );
        } else {
            log::debug!(
                "{run_id}: serving stale report for {ticker} ({}s old), refresh due",
                age.as_secs()
            );
        }
    }

    /// A background refresh failed; the next tick retries it.
    pub fn record_refresh_failure(&self, run_id: &str, ticker: &str, error: &anyhow::Error) {
        self.refresh_failures.fetch_add(1, Ordering::Relaxed);
        log::warn!("{run_id}: background refresh failed for {ticker}: {error:#}");
    }

    pub fn snapshot(&self) -> ResearchSnapshot {
        ResearchSnapshot {
            runs: self.runs.load(Ordering::Relaxed),
            empty: self.empty.load(Ordering::Relaxed),
            stale_served: self.stale_served.load(Ordering::Relaxed),
            refresh_failures: self.refresh_failures.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_ids_are_prefixed_with_the_bare_ticker() {
        let id = ResearchMetrics::new_run_id("SBER_TQBR");
        assert!(id.starts_with("res-sber-"), "{id}");
    }

    #[test]
    fn counters_and_share_track_runs() {
        let metrics = ResearchMetrics::new();
        metrics.record_run("r1", "SBER", false);
        metrics.record_run("r2", "SBER", true);
        metrics.record_stale_served(
            "r2",
            "SBER",
            Duration::from_secs(120),
            Duration::from_secs(60),
        );
        metrics.record_refresh_failure("r2", "SBER", &anyhow::anyhow!("redis down"));

        let snap = metrics.snapshot();
        assert_eq!(snap.runs, 2);
        assert_eq!(snap.empty, 1);
        assert_eq!(snap.empty_share(), 0.5);
        assert_eq!(snap.stale_served, 1);
        assert_eq!(snap.refresh_failures, 1);
    }

    #[test]
    fn empty_share_of_zero_runs_is_zero() {
        assert_eq!(ResearchMetrics::new().snapshot().empty_share(), 0.0);
    }
}

// ─── Bot metrics (plan 09, stage D) ──────────────────────────────────
//
// The counters the health server exposes: tick duration, external-call
// latency per provider (`broker/place_order`, `llm/decision`, `rss/fetch`,
// ...), decisions by action and the last equity reading. All appends, one
// mutex — metrics must never cost the trading path anything measurable.

use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, VecDeque};

/// Latency ring size per provider; enough for a stable p95 without growing
/// without bound.
const LATENCY_SAMPLES: usize = 256;

#[derive(Debug, Default)]
struct ProviderLatency {
    calls: u64,
    errors: u64,
    total_ms: u64,
    max_ms: u64,
    samples: VecDeque<u64>,
}

/// Bot telemetry shared by the trading loop, the timed broker and the
/// health server. `record_*` from the trading path, [`BotMetrics::snapshot`]
/// from the endpoint.
#[derive(Debug, Default)]
pub struct BotMetrics {
    inner: std::sync::Mutex<BotMetricsData>,
}

#[derive(Debug, Default)]
struct BotMetricsData {
    ticks: u64,
    tick_total_ms: u64,
    tick_max_ms: u64,
    providers: HashMap<String, ProviderLatency>,
    decisions: BTreeMap<String, u64>,
    last_equity: Option<(f64, DateTime<Utc>)>,
}

impl BotMetrics {
    pub fn new() -> Self {
        Self::default()
    }

    /// One fast tick of an account finished in `duration`.
    pub fn record_tick(&self, duration: std::time::Duration) {
        let ms = duration.as_millis() as u64;
        let mut data = self.inner.lock().unwrap();
        data.ticks += 1;
        data.tick_total_ms += ms;
        data.tick_max_ms = data.tick_max_ms.max(ms);
    }

    /// One external call finished: `provider`/`call` like `broker/last_price`
    /// or `llm/decision`; `ok` says whether it succeeded.
    pub fn record_provider_call(
        &self,
        provider: &str,
        call: &str,
        latency: std::time::Duration,
        ok: bool,
    ) {
        let ms = latency.as_millis() as u64;
        let mut data = self.inner.lock().unwrap();
        let stats = data
            .providers
            .entry(format!("{provider}/{call}"))
            .or_default();
        stats.calls += 1;
        if !ok {
            stats.errors += 1;
        }
        stats.total_ms += ms;
        stats.max_ms = stats.max_ms.max(ms);
        stats.samples.push_back(ms);
        while stats.samples.len() > LATENCY_SAMPLES {
            stats.samples.pop_front();
        }
    }

    /// A decision was made; `action` is `Buy`/`Sell`/`Hold`.
    pub fn record_decision(&self, action: &str) {
        *self
            .inner
            .lock()
            .unwrap()
            .decisions
            .entry(action.to_string())
            .or_insert(0) += 1;
    }

    /// The account equity as read this tick (the PnL curve baseline).
    pub fn record_equity(&self, total_value: f64) {
        self.inner.lock().unwrap().last_equity = Some((total_value, Utc::now()));
    }

    /// The JSON-shaped view the health endpoint serves.
    pub fn snapshot(&self) -> BotMetricsSnapshot {
        let data = self.inner.lock().unwrap();
        let mut providers: Vec<ProviderLatencySnapshot> = data
            .providers
            .iter()
            .map(|(key, stats)| {
                let mut samples: Vec<u64> = stats.samples.iter().copied().collect();
                samples.sort_unstable();
                let pick = |ratio: usize| -> u64 {
                    if samples.is_empty() {
                        stats.total_ms / stats.calls.max(1)
                    } else {
                        // Nearest-rank: p95 of 3 samples is the max, not the
                        // middle one.
                        let rank = (samples.len() * ratio).div_ceil(100);
                        samples[rank.saturating_sub(1).min(samples.len() - 1)]
                    }
                };
                ProviderLatencySnapshot {
                    provider: key.clone(),
                    calls: stats.calls,
                    errors: stats.errors,
                    avg_ms: stats.total_ms / stats.calls.max(1),
                    p50_ms: pick(50),
                    p95_ms: pick(95),
                    max_ms: stats.max_ms,
                }
            })
            .collect();
        providers.sort_by(|a, b| a.provider.cmp(&b.provider));
        BotMetricsSnapshot {
            ticks: data.ticks,
            tick_avg_ms: data.tick_total_ms / data.ticks.max(1),
            tick_max_ms: data.tick_max_ms,
            providers,
            decisions: data.decisions.clone(),
            last_equity: data.last_equity.map(|(v, _)| v),
            last_equity_at: data.last_equity.map(|(_, at)| at),
        }
    }
}

/// The JSON shape of `/metrics` on the health server.
#[derive(Debug, Clone, Serialize)]
pub struct BotMetricsSnapshot {
    pub ticks: u64,
    pub tick_avg_ms: u64,
    pub tick_max_ms: u64,
    pub providers: Vec<ProviderLatencySnapshot>,
    pub decisions: BTreeMap<String, u64>,
    pub last_equity: Option<f64>,
    pub last_equity_at: Option<DateTime<Utc>>,
}

/// Latency of one provider endpoint, with percentiles over the recent ring.
#[derive(Debug, Clone, Serialize)]
pub struct ProviderLatencySnapshot {
    pub provider: String,
    pub calls: u64,
    pub errors: u64,
    pub avg_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

#[cfg(test)]
mod bot_metrics_tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn counters_percentiles_and_equity_land_in_the_snapshot() {
        let metrics = BotMetrics::new();
        metrics.record_tick(Duration::from_millis(10));
        metrics.record_tick(Duration::from_millis(30));
        for ms in [5u64, 15, 25] {
            metrics.record_provider_call("broker", "last_price", Duration::from_millis(ms), true);
        }
        metrics.record_provider_call("broker", "place_order", Duration::from_millis(40), false);
        metrics.record_decision("Hold");
        metrics.record_decision("Buy");
        metrics.record_decision("Hold");
        metrics.record_equity(1000.0);

        let snap = metrics.snapshot();
        assert_eq!(snap.ticks, 2);
        assert_eq!(snap.tick_avg_ms, 20);
        assert_eq!(snap.tick_max_ms, 30);

        let price = snap
            .providers
            .iter()
            .find(|p| p.provider == "broker/last_price")
            .expect("provider stats");
        assert_eq!(price.calls, 3);
        assert_eq!(price.errors, 0);
        assert_eq!(price.p50_ms, 15);
        assert_eq!(price.p95_ms, 25);
        let order = snap
            .providers
            .iter()
            .find(|p| p.provider == "broker/place_order")
            .expect("order stats");
        assert_eq!(order.errors, 1);

        assert_eq!(snap.decisions["Hold"], 2);
        assert_eq!(snap.decisions["Buy"], 1);
        assert_eq!(snap.last_equity, Some(1000.0));
        assert!(snap.last_equity_at.is_some());
    }

    #[test]
    fn an_empty_snapshot_serves_zeroes_without_panicking() {
        let snap = BotMetrics::new().snapshot();
        assert_eq!(snap.ticks, 0);
        assert_eq!(snap.tick_avg_ms, 0);
        assert!(snap.providers.is_empty());
        assert!(snap.decisions.is_empty());
        assert_eq!(snap.last_equity, None);
    }
}

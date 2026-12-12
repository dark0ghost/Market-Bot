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

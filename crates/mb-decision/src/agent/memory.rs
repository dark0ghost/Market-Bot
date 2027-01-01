use crate::agent::Action;
use crate::agent::trading_agent::DecisionSnapshot;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRecord {
    pub timestamp: u64,
    pub ticker: String,
    pub action: Action,
    pub conviction: f64,
    pub entry_price: f64,
    pub stop_loss: Option<f64>,
    pub exit_price: Option<f64>,
    pub pnl: Option<f64>,
    pub pnl_pct: Option<f64>,
    pub r_multiple: Option<f64>,
    pub rationale: String,
    pub provider: String,
    pub successful: Option<bool>,
    /// Research body at decision time (plan 08 dataset/regression). `None` for
    /// records written before the field existed or made without research.
    #[serde(default)]
    pub research_text: Option<String>,
    /// When the signal snapshot the decision was made with was computed
    /// (unix seconds); `None` when the decision used no snapshot.
    #[serde(default)]
    pub signal_computed_at: Option<u64>,
    /// The decision context recorded at decision time, for replay on the exact
    /// inputs (plan 09, stage C). `None` for records written before it existed.
    #[serde(default)]
    pub snapshot: Option<DecisionSnapshot>,
    /// Which path produced the decision (`rule`, `llm`, `supervisor`), so a
    /// replay can take the same path.
    #[serde(default)]
    pub decision_path: Option<String>,
}

impl DecisionRecord {
    pub fn new(
        ticker: &str,
        action: Action,
        conviction: f64,
        entry_price: f64,
        stop_loss: Option<f64>,
        rationale: &str,
        provider: &str,
    ) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        DecisionRecord {
            timestamp,
            ticker: ticker.to_string(),
            action,
            conviction,
            entry_price,
            stop_loss,
            exit_price: None,
            pnl: None,
            pnl_pct: None,
            r_multiple: None,
            rationale: rationale.to_string(),
            provider: provider.to_string(),
            successful: None,
            research_text: None,
            signal_computed_at: None,
            snapshot: None,
            decision_path: None,
        }
    }

    /// Attach the research body the decision was made with.
    pub fn with_research_text(mut self, text: Option<String>) -> Self {
        self.research_text = text;
        self
    }

    /// Attach the freshness timestamp of the signal snapshot used.
    pub fn with_signal_computed_at(mut self, computed_at: Option<u64>) -> Self {
        self.signal_computed_at = computed_at;
        self
    }

    /// Attach the recorded decision context (plan 09, stage C).
    pub fn with_snapshot(mut self, snapshot: DecisionSnapshot) -> Self {
        self.snapshot = Some(snapshot);
        self
    }

    /// Attach the decision path (`rule` / `llm` / `supervisor`).
    pub fn with_decision_path(mut self, path: &str) -> Self {
        self.decision_path = Some(path.to_string());
        self
    }

    /// Close the trade and compute PnL + R-multiple.
    /// R-multiple = pnl / risk_per_unit, where risk = |entry - stop_loss|.
    pub fn close(&mut self, exit_price: f64) {
        let pnl = match self.action {
            Action::Buy => exit_price - self.entry_price,
            Action::Sell => self.entry_price - exit_price,
            Action::Hold => 0.0,
        };
        self.exit_price = Some(exit_price);
        self.pnl = Some(pnl);
        self.pnl_pct = Some(pnl / self.entry_price * 100.0);
        self.r_multiple = self.stop_loss.map(|sl| {
            let risk = (self.entry_price - sl).abs();
            if risk > 0.0 { pnl / risk } else { 0.0 }
        });
        self.successful = Some(pnl > 0.0);
    }
}

pub struct DecisionMemory {
    records: VecDeque<DecisionRecord>,
    max_records: usize,
    path: Option<PathBuf>,
}

impl DecisionMemory {
    pub fn new(max_records: usize) -> Self {
        DecisionMemory {
            records: VecDeque::with_capacity(max_records),
            max_records,
            path: None,
        }
    }

    pub fn with_persistence(max_records: usize, path: impl Into<PathBuf>) -> Result<Self> {
        let path = path.into();
        let mut mem = DecisionMemory {
            records: VecDeque::with_capacity(max_records),
            max_records,
            path: Some(path.clone()),
        };
        if path.exists() {
            let json = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read memory from {:?}", path))?;
            let records: VecDeque<DecisionRecord> =
                serde_json::from_str(&json).context("Failed to deserialize decision memory")?;
            mem.records = records;
        }
        Ok(mem)
    }

    pub async fn add(&mut self, record: DecisionRecord) -> Result<()> {
        if self.records.len() >= self.max_records {
            self.records.pop_front();
        }
        self.records.push_back(record);
        if let Some(ref path) = self.path {
            self.save(path).await?;
        }
        Ok(())
    }

    pub async fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        if let Some(parent) = path.as_ref().parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .context("Failed to create memory directory")?;
        }
        let json = serde_json::to_string_pretty(&self.records)
            .context("Failed to serialize decision memory")?;
        tokio::fs::write(path.as_ref(), &json)
            .await
            .with_context(|| format!("Failed to write memory to {:?}", path.as_ref()))?;
        Ok(())
    }

    pub async fn load(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let json = tokio::fs::read_to_string(path.as_ref())
            .await
            .with_context(|| format!("Failed to read memory from {:?}", path.as_ref()))?;
        let records: VecDeque<DecisionRecord> =
            serde_json::from_str(&json).context("Failed to deserialize decision memory")?;
        self.records = records;
        Ok(())
    }

    pub fn records(&self) -> &VecDeque<DecisionRecord> {
        &self.records
    }

    /// Push a record into RAM only — caller is responsible for persistence.
    /// Used by `PositionTracker::record_close`, which is sync and cannot await `save`.
    pub fn push_in_memory(&mut self, record: DecisionRecord) {
        if self.records.len() >= self.max_records {
            self.records.pop_front();
        }
        self.records.push_back(record);
    }

    /// Close the most recent still-open record for `ticker` **in place**.
    ///
    /// Closing used to append a copy of the record via [`Self::push_in_memory`],
    /// leaving the original open entry behind forever — the closed copy and the
    /// stale open one both counted in `total_trades`.
    ///
    /// Returns `false` when there is nothing open to close (already closed, or
    /// no record for the ticker).
    pub fn close_open(&mut self, ticker: &str, exit_price: f64) -> bool {
        let index = self
            .records
            .iter()
            .rposition(|r| r.ticker == ticker && r.successful.is_none());
        match index {
            Some(i) => {
                self.records[i].close(exit_price);
                true
            }
            None => false,
        }
    }

    /// Win rate for one ticker over its last `n` completed trades (spec:
    /// per-ticker statistics). Trades that never closed are ignored.
    pub fn ticker_win_rate(&self, ticker: &str, n: usize) -> f64 {
        let completed: Vec<&DecisionRecord> = self
            .records
            .iter()
            .filter(|r| r.ticker == ticker && r.successful.is_some())
            .rev()
            .take(n)
            .collect();
        if completed.is_empty() {
            return 0.0;
        }
        let wins = completed
            .iter()
            .filter(|r| r.successful == Some(true))
            .count();
        wins as f64 / completed.len() as f64
    }

    /// Records bucketed into the 10 confidence bins for calibration analysis
    /// (spec: grouped by recorded confidence). Each bucket is
    /// `(mean_confidence, accuracy, count)`; empty bins are omitted.
    pub fn confidence_bins(&self) -> Vec<(f64, f64, usize)> {
        const BINS: usize = 10;
        let mut buckets: Vec<(f64, usize, usize)> = vec![(0.0, 0, 0); BINS];
        for record in &self.records {
            let idx = ((record.conviction * BINS as f64) as usize).min(BINS - 1);
            let (sum, wins, total) = &mut buckets[idx];
            *sum += record.conviction;
            *wins += usize::from(record.successful == Some(true));
            *total += 1;
        }
        buckets
            .into_iter()
            .enumerate()
            .filter(|(_, (_, _, total))| *total > 0)
            .map(|(i, (sum, wins, total))| {
                let mean_conf = (sum / total as f64)
                    .clamp(i as f64 / BINS as f64, (i + 1) as f64 / BINS as f64);
                (mean_conf, wins as f64 / total as f64, total)
            })
            .collect()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn recent(&self, n: usize) -> Vec<&DecisionRecord> {
        self.records.iter().rev().take(n).collect()
    }

    pub fn win_rate(&self, n: usize) -> f64 {
        let recent: Vec<&DecisionRecord> = self.recent(n);
        let completed: Vec<&&DecisionRecord> =
            recent.iter().filter(|r| r.successful.is_some()).collect();
        if completed.is_empty() {
            return 0.0;
        }
        let wins = completed
            .iter()
            .filter(|r| r.successful == Some(true))
            .count();
        wins as f64 / completed.len() as f64
    }

    pub fn provider_win_rate(&self, provider: &str, n: usize) -> f64 {
        let recent = self.recent(n);
        let from_provider: Vec<&&DecisionRecord> = recent
            .iter()
            .filter(|r| r.provider == provider && r.successful.is_some())
            .collect();
        if from_provider.is_empty() {
            return 0.5;
        }
        let wins = from_provider
            .iter()
            .filter(|r| r.successful == Some(true))
            .count();
        wins as f64 / from_provider.len() as f64
    }

    pub fn avg_profit_pct(&self, n: usize) -> f64 {
        let recent = self.recent(n);
        let with_pnl: Vec<&&DecisionRecord> =
            recent.iter().filter(|r| r.pnl_pct.is_some()).collect();
        if with_pnl.is_empty() {
            return 0.0;
        }
        with_pnl.iter().filter_map(|r| r.pnl_pct).sum::<f64>() / with_pnl.len() as f64
    }

    pub fn total_trades(&self) -> usize {
        self.records.len()
    }

    pub fn avg_r(&self, n: usize) -> f64 {
        let recent = self.recent(n);
        let closed: Vec<&&DecisionRecord> =
            recent.iter().filter(|r| r.r_multiple.is_some()).collect();
        if closed.is_empty() {
            return 0.0;
        }
        closed.iter().filter_map(|r| r.r_multiple).sum::<f64>() / closed.len() as f64
    }

    pub fn total_r(&self, n: usize) -> f64 {
        self.recent(n).iter().filter_map(|r| r.r_multiple).sum()
    }

    /// Profit factor = sum of winning R / sum of losing R (absolute).
    /// Returns 0 if no losing trades.
    pub fn profit_factor(&self, n: usize) -> f64 {
        let recent = self.recent(n);
        let (wins, losses): (f64, f64) =
            recent
                .iter()
                .filter_map(|r| r.r_multiple)
                .fold((0.0, 0.0), |(w, l), r| {
                    if r > 0.0 {
                        (w + r, l)
                    } else {
                        (w, l + r.abs())
                    }
                });
        if losses == 0.0 {
            return wins.max(0.0);
        }
        wins / losses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_new_memory_is_empty() {
        let mem = DecisionMemory::new(100);
        assert_eq!(mem.total_trades(), 0);
    }

    #[tokio::test]
    async fn test_add_record() {
        let mut mem = DecisionMemory::new(100);
        let record = DecisionRecord::new("AAPL", Action::Buy, 0.8, 150.0, None, "bullish", "test");
        mem.add(record).await.unwrap();
        assert_eq!(mem.total_trades(), 1);
    }

    #[tokio::test]
    async fn test_max_records_respected() {
        let mut mem = DecisionMemory::new(10);
        for i in 0..15 {
            let record = DecisionRecord::new(
                "AAPL",
                Action::Buy,
                0.8,
                100.0 + i as f64,
                None,
                "test",
                "test",
            );
            mem.add(record).await.unwrap();
        }
        assert_eq!(mem.total_trades(), 10);
    }

    #[tokio::test]
    async fn test_persistence_roundtrip() {
        let dir = std::env::temp_dir().join("test_decision_memory");
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("memory.json");

        {
            let mut mem = DecisionMemory::with_persistence(100, &path).unwrap();
            let record =
                DecisionRecord::new("AAPL", Action::Buy, 0.8, 150.0, None, "bullish", "test");
            mem.add(record).await.unwrap();
        }

        {
            let mem = DecisionMemory::with_persistence(100, &path).unwrap();
            assert_eq!(mem.total_trades(), 1);
            assert_eq!(mem.records()[0].ticker, "AAPL");
        }

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn test_close_record() {
        let mut record =
            DecisionRecord::new("AAPL", Action::Buy, 0.8, 100.0, None, "bullish", "test");
        record.close(110.0);
        assert_eq!(record.exit_price, Some(110.0));
        assert_eq!(record.pnl, Some(10.0));
        assert_eq!(record.successful, Some(true));
    }

    #[test]
    fn test_close_sell_profit() {
        let mut record =
            DecisionRecord::new("AAPL", Action::Sell, 0.8, 100.0, None, "bearish", "test");
        record.close(90.0);
        assert_eq!(record.exit_price, Some(90.0));
        assert_eq!(record.pnl, Some(10.0));
        assert_eq!(record.successful, Some(true));
    }

    #[test]
    fn test_r_multiple_long() {
        let mut record = DecisionRecord::new(
            "AAPL",
            Action::Buy,
            0.8,
            100.0,
            Some(95.0),
            "bullish",
            "test",
        );
        record.close(110.0);
        assert!((record.r_multiple.unwrap() - 2.0).abs() < 0.01);
    }

    #[test]
    fn test_r_multiple_short() {
        let mut record = DecisionRecord::new(
            "AAPL",
            Action::Sell,
            0.8,
            100.0,
            Some(105.0),
            "bearish",
            "test",
        );
        record.close(90.0);
        assert!((record.r_multiple.unwrap() - 2.0).abs() < 0.01);
    }

    #[test]
    fn test_r_multiple_no_stop_loss() {
        let mut record =
            DecisionRecord::new("AAPL", Action::Buy, 0.8, 100.0, None, "bullish", "test");
        record.close(110.0);
        assert!(record.r_multiple.is_none());
    }

    #[tokio::test]
    async fn test_win_rate() {
        let mut mem = DecisionMemory::new(100);
        for i in 0..10 {
            let mut record = DecisionRecord::new("AAPL", Action::Buy, 0.8, 100.0, None, "", "test");
            record.close(if i < 6 { 110.0 } else { 90.0 });
            mem.add(record).await.unwrap();
        }
        assert!((mem.win_rate(10) - 0.6).abs() < 0.01);
    }

    #[tokio::test]
    async fn test_avg_r() {
        let mut mem = DecisionMemory::new(100);
        for i in 0..10 {
            let mut record =
                DecisionRecord::new("AAPL", Action::Buy, 0.8, 100.0, Some(90.0), "", "test");
            record.close(if i < 6 { 120.0 } else { 85.0 });
            mem.add(record).await.unwrap();
        }
        assert!((mem.avg_r(10) - 0.6).abs() < 0.01);
    }

    #[tokio::test]
    async fn test_profit_factor() {
        let mut mem = DecisionMemory::new(100);
        for _i in 0..5 {
            let mut w =
                DecisionRecord::new("AAPL", Action::Buy, 0.8, 100.0, Some(90.0), "", "test");
            w.close(120.0);
            mem.add(w).await.unwrap();
            let mut l =
                DecisionRecord::new("AAPL", Action::Buy, 0.8, 100.0, Some(90.0), "", "test");
            l.close(85.0);
            mem.add(l).await.unwrap();
        }
        assert!((mem.profit_factor(10) - 1.333).abs() < 0.01);
    }

    #[tokio::test]
    async fn close_open_closes_in_place_instead_of_appending() {
        // Closing used to push a second, closed copy of the record and leave the
        // original open — every close counted twice and stayed "open" forever.
        let mut mem = DecisionMemory::new(100);
        mem.add(DecisionRecord::new(
            "AAPL",
            Action::Buy,
            0.8,
            100.0,
            None,
            "",
            "t",
        ))
        .await
        .unwrap();
        assert_eq!(mem.total_trades(), 1);

        assert!(mem.close_open("AAPL", 110.0));
        assert_eq!(mem.total_trades(), 1, "close must not append a record");
        assert_eq!(mem.records()[0].exit_price, Some(110.0));
        assert_eq!(mem.records()[0].pnl, Some(10.0));

        // Already closed: a second close is a no-op, not a rewrite.
        assert!(!mem.close_open("AAPL", 120.0));
        assert_eq!(mem.records()[0].exit_price, Some(110.0));
    }

    #[tokio::test]
    async fn close_open_only_touches_the_matching_open_record() {
        let mut mem = DecisionMemory::new(100);
        mem.add(DecisionRecord::new(
            "AAPL",
            Action::Buy,
            0.8,
            100.0,
            None,
            "",
            "t",
        ))
        .await
        .unwrap();
        mem.add(DecisionRecord::new(
            "MSFT",
            Action::Buy,
            0.8,
            200.0,
            None,
            "",
            "t",
        ))
        .await
        .unwrap();

        assert!(
            !mem.close_open("ZZZZ", 1.0),
            "unknown ticker closes nothing"
        );
        assert!(mem.close_open("MSFT", 210.0));
        assert_eq!(mem.records()[0].exit_price, None, "AAPL must stay open");
        assert_eq!(mem.records()[1].exit_price, Some(210.0));
    }

    #[test]
    fn ticker_win_rate_is_per_ticker_and_ignores_open_trades() {
        let mut mem = DecisionMemory::new(50);
        let mut a1 = DecisionRecord::new("AAPL", Action::Buy, 0.8, 150.0, None, "a", "test");
        a1.close(160.0); // win
        mem.push_in_memory(a1);
        let mut a2 = DecisionRecord::new("AAPL", Action::Buy, 0.7, 150.0, None, "a", "test");
        a2.close(140.0); // loss
        mem.push_in_memory(a2);
        mem.push_in_memory(DecisionRecord::new(
            "AAPL",
            Action::Buy,
            0.6,
            150.0,
            None,
            "a",
            "test",
        )); // open
        let mut m1 = DecisionRecord::new("MSFT", Action::Buy, 0.9, 200.0, None, "m", "test");
        m1.close(210.0); // win
        mem.push_in_memory(m1);

        assert!(
            (mem.ticker_win_rate("AAPL", 10) - 0.5).abs() < 1e-9,
            "1 win / 2 closed"
        );
        assert_eq!(mem.ticker_win_rate("MSFT", 10), 1.0);
        assert_eq!(mem.ticker_win_rate("TSLA", 10), 0.0, "no records → 0");
    }

    #[test]
    fn confidence_bins_group_by_recorded_confidence() {
        let mut mem = DecisionMemory::new(50);
        for (i, conf) in [0.15f64, 0.18, 0.55, 0.58, 0.92].into_iter().enumerate() {
            let mut r = DecisionRecord::new("X", Action::Buy, conf, 100.0, None, "r", "test");
            r.successful = Some(i % 2 == 0);
            mem.push_in_memory(r);
        }
        let bins = mem.confidence_bins();
        // Bins 1 (0.1-0.2), 5 (0.5-0.6), 9 (0.9-1.0) are populated.
        assert_eq!(bins.len(), 3, "empty bins omitted: {bins:?}");
        let counts: Vec<usize> = bins.iter().map(|(_, _, n)| *n).collect();
        assert_eq!(counts, vec![2, 2, 1]);
        // Mean confidences stay inside their bin bounds.
        for (mean_conf, _, _) in &bins {
            assert!((0.0..=1.0).contains(mean_conf));
        }
    }
}

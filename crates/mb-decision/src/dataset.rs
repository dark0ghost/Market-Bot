//! Decision dataset export and prompt/research regression replay (plan 08).
//!
//! Two operational asks from the plan:
//! - **Dataset export** — pull resolved decisions out of `DecisionMemory`
//!   (`--export-decisions <path>`) as JSONL: ticker, action, conviction,
//!   prices, PnL/R-multiple, provider, outcome and the research body the
//!   decision was made with.
//! - **Regression run** — replay the current prompt/research version over
//!   that dataset (`--regression <path>`) and compare the fresh decision with
//!   what was actually traded and how it ended. No SaaS dependency: the
//!   report is plain text plus JSON.
//!
//! Records written before `research_text` existed still export and replay;
//! they are counted separately because the replay lacks their research body.

use crate::agent::memory::DecisionRecord;
use crate::agent::trading_agent::{Action, DecisionContext, TradingAgent};
use anyhow::{Context, Result};
use mb_analysis::regime::MarketRegime;
use mb_research::research_report::ResearchReport;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// One exported decision with its context and outcome.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetRecord {
    pub timestamp: u64,
    /// Account the decision belongs to (filled by the exporter; empty for
    /// hand-written datasets).
    #[serde(default)]
    pub account: String,
    pub ticker: String,
    pub action: Action,
    pub conviction: f64,
    pub entry_price: f64,
    pub exit_price: Option<f64>,
    pub pnl: Option<f64>,
    pub pnl_pct: Option<f64>,
    pub r_multiple: Option<f64>,
    pub provider: String,
    pub successful: Option<bool>,
    #[serde(default)]
    pub research_text: Option<String>,
    /// When the signal snapshot was computed (unix seconds), when one was used.
    #[serde(default)]
    pub signal_computed_at: Option<u64>,
}

impl DatasetRecord {
    pub fn from_decision(account: &str, record: &DecisionRecord) -> Self {
        DatasetRecord {
            timestamp: record.timestamp,
            account: account.to_string(),
            ticker: record.ticker.clone(),
            action: record.action.clone(),
            conviction: record.conviction,
            entry_price: record.entry_price,
            exit_price: record.exit_price,
            pnl: record.pnl,
            pnl_pct: record.pnl_pct,
            r_multiple: record.r_multiple,
            provider: record.provider.clone(),
            successful: record.successful,
            research_text: record.research_text.clone(),
            signal_computed_at: record.signal_computed_at,
        }
    }
}

/// Write records as JSONL (one object per line), replacing the file.
pub fn export_jsonl(path: &Path, records: &[DatasetRecord]) -> Result<usize> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("dataset: create directory {parent:?}"))?;
    }
    let mut body = String::new();
    for record in records {
        body.push_str(
            &serde_json::to_string(record).context("dataset: serialize decision record")?,
        );
        body.push('\n');
    }
    std::fs::write(path, body).with_context(|| format!("dataset: write {path:?}"))?;
    Ok(records.len())
}

/// Read a JSONL dataset, skipping blank lines.
pub fn read_jsonl(path: &Path) -> Result<Vec<DatasetRecord>> {
    let body = std::fs::read_to_string(path).with_context(|| format!("dataset: read {path:?}"))?;
    let mut records = Vec::new();
    for (index, line) in body.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let record = serde_json::from_str(line)
            .with_context(|| format!("dataset: parse line {} of {path:?}", index + 1))?;
        records.push(record);
    }
    Ok(records)
}

/// Replay knobs. Balance/position are synthetic: the point is to compare the
/// decision (action) under the stored research, not to re-size the trade.
#[derive(Debug, Clone)]
pub struct ReplayConfig {
    pub available_balance: f64,
    pub max_position_pct: f64,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        ReplayConfig {
            available_balance: 100_000.0,
            max_position_pct: 0.1,
        }
    }
}

/// Per-record replay outcome.
#[derive(Debug, Clone, Serialize)]
pub struct ReplayRow {
    pub ticker: String,
    pub recorded_action: Action,
    pub replayed_action: Option<Action>,
    pub recorded_success: Option<bool>,
    /// The fresh decision repeats the traded action.
    pub agreed: bool,
}

/// Aggregate regression metrics.
#[derive(Debug, Clone, Serialize)]
pub struct RegressionReport {
    pub total: usize,
    /// Records that reached the LLM (the rest errored and were skipped).
    pub replayed: usize,
    /// Records whose dataset entry carries the research body.
    pub with_research: usize,
    pub action_matches: usize,
    /// Agreed records that actually won / lost.
    pub agreed_wins: usize,
    pub agreed_losses: usize,
    pub rows: Vec<ReplayRow>,
}

impl RegressionReport {
    pub fn action_match_rate(&self) -> f64 {
        if self.replayed == 0 {
            0.0
        } else {
            self.action_matches as f64 / self.replayed as f64
        }
    }

    /// Win rate of the trades the replay would have repeated.
    pub fn agreed_win_rate(&self) -> f64 {
        let closed = self.agreed_wins + self.agreed_losses;
        if closed == 0 {
            0.0
        } else {
            self.agreed_wins as f64 / closed as f64
        }
    }

    pub fn to_text(&self) -> String {
        let mut out = format!(
            "regression: {} records, {} replayed, {} with research\n\
             action match: {}/{} ({:.0}%)\n\
             win rate on matched trades: {:.0}% ({}W/{}L)\n",
            self.total,
            self.replayed,
            self.with_research,
            self.action_matches,
            self.replayed,
            self.action_match_rate() * 100.0,
            self.agreed_win_rate() * 100.0,
            self.agreed_wins,
            self.agreed_losses,
        );
        for row in self.rows.iter().filter(|r| !r.agreed) {
            out.push_str(&format!(
                "  mismatch {}: recorded {:?}, replayed {:?}, outcome {:?}\n",
                row.ticker, row.recorded_action, row.replayed_action, row.recorded_success
            ));
        }
        out
    }

    pub fn to_json(&self) -> Result<String> {
        serde_json::to_string_pretty(self).context("regression: serialize report")
    }
}

/// Replay every record through the current agent and score it against the
/// traded action and its realized outcome.
pub async fn replay(
    agent: &TradingAgent,
    records: &[DatasetRecord],
    cfg: &ReplayConfig,
) -> RegressionReport {
    let mut report = RegressionReport {
        total: records.len(),
        replayed: 0,
        with_research: 0,
        action_matches: 0,
        agreed_wins: 0,
        agreed_losses: 0,
        rows: Vec::new(),
    };

    for record in records {
        if record.research_text.is_some() {
            report.with_research += 1;
        }
        let ctx = replay_context(record, cfg);
        let replayed = match agent.make_decision(ctx).await {
            Ok(decision) => decision.action,
            Err(e) => {
                log::warn!(
                    "regression: {} at {} not replayed: {e:#}",
                    record.ticker,
                    record.timestamp
                );
                report.rows.push(ReplayRow {
                    ticker: record.ticker.clone(),
                    recorded_action: record.action.clone(),
                    replayed_action: None,
                    recorded_success: record.successful,
                    agreed: false,
                });
                continue;
            }
        };
        report.replayed += 1;
        let agreed = replayed == record.action;
        if agreed {
            report.action_matches += 1;
            match record.successful {
                Some(true) => report.agreed_wins += 1,
                Some(false) => report.agreed_losses += 1,
                None => {}
            }
        }
        report.rows.push(ReplayRow {
            ticker: record.ticker.clone(),
            recorded_action: record.action.clone(),
            replayed_action: Some(replayed),
            recorded_success: record.successful,
            agreed,
        });
    }

    report
}

/// Rebuild the decision context from a dataset row: stored research body,
/// recorded entry price, no technical/news/fundamental snapshot (historics
/// did not keep those; the research body is the context under test).
fn replay_context(record: &DatasetRecord, cfg: &ReplayConfig) -> DecisionContext {
    DecisionContext {
        ticker: record.ticker.clone(),
        company_name: record.ticker.clone(),
        current_price: record.entry_price,
        news_sentiment: None,
        technical_analysis: None,
        fundamental_analysis: None,
        available_balance: cfg.available_balance,
        current_position: None,
        risk_config: None,
        max_position_pct: cfg.max_position_pct,
        market_regime: MarketRegime::Quiet,
        drawdown_pct: None,
        candles: Vec::new(),
        market_research: record
            .research_text
            .as_ref()
            .map(|text| ResearchReport::from_legacy_text(&record.ticker, text, &[])),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> DecisionRecord {
        let mut record = DecisionRecord::new(
            "SBER",
            Action::Buy,
            0.8,
            100.0,
            Some(97.0),
            "strong research",
            "supervisor",
        )
        .with_research_text(Some("Q3 beat estimates".to_string()));
        record.close(105.0);
        record
    }

    #[test]
    fn export_then_read_roundtrip() {
        let dir = std::env::temp_dir().join(format!("decision_dataset_{}", std::process::id()));
        let path = dir.join("dataset.jsonl");
        let rows = vec![DatasetRecord::from_decision("acc-1", &record())];

        assert_eq!(export_jsonl(&path, &rows).unwrap(), 1);
        let loaded = read_jsonl(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].account, "acc-1");
        assert_eq!(loaded[0].action, Action::Buy);
        assert_eq!(loaded[0].successful, Some(true));
        assert_eq!(
            loaded[0].research_text.as_deref(),
            Some("Q3 beat estimates")
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn read_skips_blank_lines() {
        let dir =
            std::env::temp_dir().join(format!("decision_dataset_blank_{}", std::process::id()));
        let path = dir.join("dataset.jsonl");
        std::fs::create_dir_all(&dir).unwrap();
        let line = serde_json::to_string(&DatasetRecord::from_decision("a", &record())).unwrap();
        std::fs::write(&path, format!("\n{line}\n\n")).unwrap();

        assert_eq!(read_jsonl(&path).unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn legacy_records_without_research_text_still_parse() {
        // Old memory files have no research_text key at all.
        let json = r#"{"timestamp":1,"ticker":"SBER","action":"Buy","conviction":0.6,
            "entry_price":100.0,"stop_loss":null,"exit_price":null,"pnl":null,
            "pnl_pct":null,"r_multiple":null,"rationale":"","provider":"agent",
            "successful":null}"#;
        let record: DatasetRecord = serde_json::from_str(json).expect("legacy row parses");
        assert!(record.research_text.is_none());
        assert!(record.account.is_empty());
    }

    #[test]
    fn report_text_renders_rates() {
        let report = RegressionReport {
            total: 4,
            replayed: 3,
            with_research: 2,
            action_matches: 2,
            agreed_wins: 1,
            agreed_losses: 1,
            rows: vec![ReplayRow {
                ticker: "SBER".into(),
                recorded_action: Action::Buy,
                replayed_action: Some(Action::Hold),
                recorded_success: Some(true),
                agreed: false,
            }],
        };
        assert!((report.action_match_rate() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(report.agreed_win_rate(), 0.5);
        let text = report.to_text();
        assert!(text.contains("mismatch SBER"));
    }
}

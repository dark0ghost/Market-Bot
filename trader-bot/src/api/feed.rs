//! Live analysis feed shared between the trading loop and the dashboard.
//!
//! The account runner publishes one [`AnalysisSnapshot`] per instrument on every
//! tick (an insert replaces the previous snippet); the `/api/analysis` endpoint
//! only reads. Publishing never blocks or errors the tick: a contended lock
//! simply skips one snippet, which is invisible at the dashboard's 5 s polling.

use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::agent::TradingDecision;
use crate::analysis::{FundamentalAnalysis, NewsSentiment, TechnicalAnalysis};
use crate::core::MarketRegime;

/// Flat, serializable summary of the last analysis + decision for one ticker.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct AnalysisSnapshot {
    pub ticker: String,
    /// Unix seconds of the publish time.
    pub updated_at: u64,
    pub price: f64,
    pub regime: String,
    pub technical: Option<TechnicalSummary>,
    pub news: Option<NewsSummary>,
    pub fundamental: Option<FundamentalSummary>,
    pub decision: Option<DecisionSummary>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TechnicalSummary {
    pub trend: String,
    pub rsi: Option<f64>,
    pub macd_histogram: Option<f64>,
    pub recommendation: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NewsSummary {
    /// `Positive` / `Negative` / `Neutral`.
    pub label: String,
    /// -1.0 … 1.0
    pub score: f64,
    pub articles_count: usize,
    pub key_events: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FundamentalSummary {
    /// 0-100
    pub overall_score: f64,
    pub rating: String,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DecisionSummary {
    /// `Buy` / `Sell` / `Hold`.
    pub action: String,
    /// 0.0 … 1.0
    pub confidence: f64,
    pub rationale: String,
}

/// Shared map ticker → last snapshot, read by `/api/analysis`.
pub struct AnalysisFeed {
    snapshots: RwLock<BTreeMap<String, AnalysisSnapshot>>,
}

impl AnalysisFeed {
    pub fn new() -> Arc<Self> {
        Arc::new(AnalysisFeed {
            snapshots: RwLock::new(BTreeMap::new()),
        })
    }

    /// Store the snapshot for `ticker`. A contended or poisoned lock drops the
    /// snippet (the next tick republishes); it never panics.
    pub fn publish(&self, snapshot: AnalysisSnapshot) {
        if let Ok(mut map) = self.snapshots.write() {
            map.insert(snapshot.ticker.clone(), snapshot);
        }
    }

    /// Snapshots sorted by ticker; an empty map yields an empty vector.
    pub fn snapshots(&self) -> Vec<AnalysisSnapshot> {
        match self.snapshots.read() {
            Ok(map) => map.values().cloned().collect(),
            Err(_) => Vec::new(),
        }
    }
}

impl DecisionSummary {
    /// Map the pipeline's decision into the dashboard-facing shape.
    pub fn of(d: &TradingDecision) -> Self {
        DecisionSummary {
            action: format!("{:?}", d.action),
            confidence: d.confidence,
            rationale: d.rationale.clone(),
        }
    }
}

/// Build a snapshot from the pieces the runner already computed this tick.
///
/// Called after the decision is made; `decision` is `None` only if the tick
/// stopped before the decision point.
pub fn build_snapshot(
    ticker: &str,
    price: f64,
    regime: MarketRegime,
    technical: Option<&TechnicalAnalysis>,
    news: Option<&NewsSentiment>,
    fundamental: Option<&FundamentalAnalysis>,
    decision: Option<&TradingDecision>,
) -> AnalysisSnapshot {
    let updated_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    AnalysisSnapshot {
        ticker: ticker.to_string(),
        updated_at,
        price,
        regime: format!("{regime:?}"),
        technical: technical.map(|t| TechnicalSummary {
            trend: format!("{:?}", t.trend),
            rsi: t.rsi,
            macd_histogram: t.macd.as_ref().map(|m| m.histogram),
            recommendation: format!("{:?}", t.recommendation),
        }),
        news: news.map(|n| NewsSummary {
            label: format!("{:?}", n.overall_sentiment),
            score: n.sentiment_score,
            articles_count: n.articles_count,
            key_events: n.key_events.clone(),
        }),
        fundamental: fundamental.map(|f| FundamentalSummary {
            overall_score: f.overall_score,
            rating: format!("{:?}", f.rating),
        }),
        decision: decision.map(|d| DecisionSummary {
            action: format!("{:?}", d.action),
            confidence: d.confidence,
            rationale: d.rationale.clone(),
        }),
    }
}

// The `GET /api/analysis` handler lives in `routes::dashboard` — it needs
// `State<Arc<AppState>>` to reach the feed.

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(ticker: &str) -> AnalysisSnapshot {
        AnalysisSnapshot {
            ticker: ticker.to_string(),
            updated_at: 1,
            price: 100.0,
            regime: "Quiet".into(),
            technical: None,
            news: None,
            fundamental: None,
            decision: None,
        }
    }

    #[test]
    fn publish_replaces_and_snapshots_sort_by_ticker() {
        let feed = AnalysisFeed::new();
        feed.publish(snapshot("SBER"));
        feed.publish(snapshot("GAZP"));
        feed.publish(snapshot("LKOH"));
        // Re-publish overwrites the previous snippet for the ticker.
        let mut sber = snapshot("SBER");
        sber.price = 286.0;
        feed.publish(sber);

        let list = feed.snapshots();
        let tickers: Vec<&str> = list.iter().map(|s| s.ticker.as_str()).collect();
        assert_eq!(tickers, vec!["GAZP", "LKOH", "SBER"]);
        assert_eq!(list[2].price, 286.0);
    }

    #[test]
    fn empty_feed_yields_empty_list() {
        let feed = AnalysisFeed::new();
        assert!(feed.snapshots().is_empty());
    }
}

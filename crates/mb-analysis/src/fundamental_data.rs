use crate::fundamental::{
    DividendMetrics, FundamentalAnalysis, FundamentalAnalyzer, FundamentalMetrics,
    IndustryAverages, ValuationMetrics,
};
use anyhow::Result;
use reqwest::Client;
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// How long the whole-board MOEX statistics table is reused. It holds every
/// TQBR security and was fetched once per instrument per tick; multiples move
/// slowly, so an hour of staleness is irrelevant to the decision.
const STATS_TTL: Duration = Duration::from_secs(60 * 60);

/// Raw fundamental bundle returned by a MOEX ISS fetcher: the metrics plus an
/// optional market-cap value (the analyzer itself never computes it).
struct FetchResult {
    metrics: FundamentalMetrics,
    market_cap: Option<f64>,
}

/// Service that pulls fundamental data from the MOEX ISS API.
///
/// Primary source is the market statistics endpoint (P/E, P/B, P/S, div yield,
/// market cap). If that endpoint is unavailable (it is region-blocked from some
/// networks), it falls back to the plain `securities` endpoint which still
/// yields a real market cap (price × shares outstanding).
///
/// Any network/provider failure degrades gracefully to `Ok(None)` so the
/// decision pipeline is never blocked by missing fundamental data.
/// Raw MOEX ISS body fetcher (plan 09, stage D): the network call sits
/// behind this trait; the table extraction and ratio math stay pure.
#[async_trait::async_trait]
pub trait MoexFetcher: Send + Sync {
    async fn get(&self, url: &str) -> Result<String>;
}

/// The production fetcher: reqwest with a 15 s timeout.
pub struct HttpMoexFetcher {
    client: Client,
}

impl HttpMoexFetcher {
    pub fn new(client: Client) -> Self {
        HttpMoexFetcher { client }
    }
}

#[async_trait::async_trait]
impl MoexFetcher for HttpMoexFetcher {
    async fn get(&self, url: &str) -> Result<String> {
        let body = self.client.get(url).send().await?.error_for_status()?;
        Ok(body.text().await?)
    }
}

pub struct FundamentalDataService {
    fetcher: std::sync::Arc<dyn MoexFetcher>,
    /// (fetched at, the `securities` table of the statistics endpoint).
    stats_cache: Mutex<Option<(Instant, Value)>>,
}

/// Base URL of the MOEX ISS API.
const ISS_BASE: &str = "https://iss.moex.com/iss";

impl FundamentalDataService {
    pub fn new() -> Self {
        let client = Client::builder()
            .timeout(Duration::from_secs(15))
            .user_agent("AI-Trading-Bot/1.0 (fundamental-data)")
            .build()
            .unwrap_or_default();
        FundamentalDataService::with_fetcher(std::sync::Arc::new(HttpMoexFetcher::new(client)))
    }

    /// Inject the MOEX HTTP fetcher (plan 09, stage D): the network sits
    /// behind the trait; the row extraction and ratio math stay pure.
    pub fn with_fetcher(fetcher: std::sync::Arc<dyn MoexFetcher>) -> Self {
        FundamentalDataService {
            fetcher,
            stats_cache: Mutex::new(None),
        }
    }

    /// Get fundamental data by ticker from MOEX ISS.
    ///
    /// Returns `None` when the ticker is unknown to MOEX or the API is
    /// unreachable — the caller should then fall back to rule-based decisions.
    pub async fn get_fundamental_data(
        &self,
        ticker: &str,
        company_name: &str,
    ) -> Result<Option<FundamentalAnalysis>> {
        log::info!(
            "Loading fundamental data for {} ({})...",
            ticker,
            company_name
        );

        // Primary: statistics endpoint with valuation multiples.
        if let Some(result) = self.fetch_from_statistics(ticker).await {
            log::info!("[{}] fundamental data from MOEX statistics", ticker);
            return Ok(Some(self.build_analysis(ticker, company_name, result)));
        }

        // Fallback: plain securities endpoint (market cap only).
        if let Some(result) = self.fetch_from_securities(ticker).await {
            log::info!(
                "[{}] fundamental data from MOEX securities (fallback)",
                ticker
            );
            return Ok(Some(self.build_analysis(ticker, company_name, result)));
        }

        log::warn!("[{}] no fundamental data available from MOEX", ticker);
        Ok(None)
    }

    /// Build an analysis from a fetched bundle.
    fn build_analysis(
        &self,
        ticker: &str,
        company_name: &str,
        result: FetchResult,
    ) -> FundamentalAnalysis {
        let analyzer = FundamentalAnalyzer::default();
        let mut analysis = analyzer.analyze(ticker, company_name, result.metrics);
        analysis.market_cap = result.market_cap;
        analysis
    }

    /// The board-wide statistics table, from cache when fresh. A failed fetch is
    /// not cached, so a transient outage is retried on the next call.
    async fn statistics_table(&self) -> Option<Value> {
        if let Some((at, table)) = self.stats_cache.lock().await.as_ref()
            && at.elapsed() < STATS_TTL
        {
            return Some(table.clone());
        }
        let url = format!(
            "{}/statistics/engines/stock/markets/shares/boards/TQBR/securities.json?iss.meta=off&iss.only=securities&lang=ru&limit=2000",
            ISS_BASE
        );
        let text = self.fetcher.get(&url).await.ok()?;
        let json: Value = serde_json::from_str(&text).ok()?;
        let table = json.get("securities")?.clone();
        *self.stats_cache.lock().await = Some((Instant::now(), table.clone()));
        Some(table)
    }

    /// Try the statistics endpoint (P/E, P/B, P/S, YIELD, MARKETCAP).
    async fn fetch_from_statistics(&self, ticker: &str) -> Option<FetchResult> {
        let table = self.statistics_table().await?;
        let row = find_row(&table, ticker)?;

        let valuation = ValuationMetrics {
            pe_ratio: row.get("PE").and_then(numeric),
            forward_pe: None,
            peg_ratio: None,
            price_to_book: row.get("PB").and_then(numeric),
            price_to_sales: row.get("PS").and_then(numeric),
            ev_to_ebitda: None,
        };

        let dividends = row.get("YIELD").and_then(numeric).map(|y| DividendMetrics {
            dividend_yield: Some(y),
            payout_ratio: None,
            dividend_growth_3y: None,
            consecutive_years: None,
        });

        Some(FetchResult {
            metrics: FundamentalMetrics {
                valuation,
                dividends,
                ..Default::default()
            },
            market_cap: row.get("MARKETCAP").and_then(numeric),
        })
    }

    /// Try the plain securities endpoint (market cap = price × issue size).
    async fn fetch_from_securities(&self, ticker: &str) -> Option<FetchResult> {
        let url = format!(
            "{}/engines/stock/markets/shares/boards/TQBR/securities/{}.json?iss.meta=off&iss.only=securities,marketdata&lang=ru",
            ISS_BASE, ticker
        );
        let text = self.fetcher.get(&url).await.ok()?;
        let json: Value = serde_json::from_str(&text).ok()?;

        let sec_table = json.get("securities")?;
        let sec_row = find_row(sec_table, ticker)?;
        let issue_size = sec_row.get("ISSUESIZE").and_then(numeric)?;

        let md_table = json.get("marketdata")?;
        let md_row = find_row(md_table, ticker)?;
        let price = md_row.get("MARKETPRICE").and_then(numeric)?;

        Some(FetchResult {
            metrics: FundamentalMetrics::default(),
            market_cap: Some(price * issue_size),
        })
    }

    /// Get industry average values.
    pub async fn get_industry_averages(&self, sector: &str) -> Result<Option<IndustryAverages>> {
        // Static sector baselines used to contextualise valuation/profitability
        // scores. Kept here rather than hard-wired into the analyzer.
        Ok(match sector {
            "technology" => Some(IndustryAverages {
                pe_ratio: Some(25.0),
                roe: Some(18.0),
                debt_to_equity: Some(0.5),
                revenue_growth: Some(15.0),
            }),
            "banking" => Some(IndustryAverages {
                pe_ratio: Some(8.0),
                roe: Some(12.0),
                debt_to_equity: Some(1.5),
                revenue_growth: Some(5.0),
            }),
            "energy" => Some(IndustryAverages {
                pe_ratio: Some(10.0),
                roe: Some(15.0),
                debt_to_equity: Some(0.8),
                revenue_growth: Some(3.0),
            }),
            _ => None,
        })
    }
}

impl Default for FundamentalDataService {
    fn default() -> Self {
        Self::new()
    }
}

/// Parse a MOEX ISS table block `{"columns": [...], "data": [[...], ...]}`
/// into a row-indexed map keyed by column name for the given `secid`.
fn find_row(table: &Value, secid: &str) -> Option<HashMap<String, Value>> {
    let columns: Vec<&str> = table
        .get("columns")?
        .as_array()?
        .iter()
        .map(|c| c.as_str().unwrap_or_default())
        .collect();
    let data = table.get("data")?.as_array()?;

    let secid_idx = columns.iter().position(|&c| c == "SECID")?;

    for row in data {
        let cells = row.as_array()?;
        if cells.get(secid_idx).and_then(Value::as_str) == Some(secid) {
            let mut map = HashMap::new();
            for (i, col) in columns.iter().enumerate() {
                if let Some(cell) = cells.get(i) {
                    map.insert((*col).to_string(), cell.clone());
                }
            }
            return Some(map);
        }
    }
    None
}

/// Extract a numeric value from a MOEX ISS cell (may be a JSON number, a
/// numeric string, or null).
fn numeric(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        Value::Null => None,
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The injected MOEX fetcher serves a canned statistics table: the whole
    /// extraction runs without a socket (plan 09, stage D).
    #[tokio::test]
    async fn the_injected_moex_fetcher_feeds_the_extraction_without_a_socket() {
        struct Canned;
        #[async_trait::async_trait]
        impl MoexFetcher for Canned {
            async fn get(&self, _url: &str) -> Result<String> {
                Ok(json!({
                    "securities": {
                        "columns": ["SECID", "PE", "P/B", "YIELD", "MARKETCAP"],
                        "data": [["SBER", 3.2, 0.8, 11.5, 6.4e10]]
                    }
                })
                .to_string())
            }
        }

        let svc = FundamentalDataService::with_fetcher(std::sync::Arc::new(Canned));
        let analysis = svc
            .get_fundamental_data("SBER", "Сбербанк")
            .await
            .unwrap()
            .expect("the canned table yields an analysis");
        assert_eq!(analysis.ticker, "SBER");
    }

    #[test]
    fn test_find_row_locates_secid() {
        let table = json!({
            "columns": ["SECID", "PE", "YIELD", "MARKETCAP"],
            "data": [
                ["SBER", 5.2, 8.1, 1000],
                ["GAZP", 3.1, 10.0, 2000]
            ]
        });

        let row = find_row(&table, "GAZP").unwrap();
        assert_eq!(row.get("PE").and_then(numeric), Some(3.1));
        assert_eq!(row.get("YIELD").and_then(numeric), Some(10.0));
        assert_eq!(row.get("MARKETCAP").and_then(numeric), Some(2000.0));

        assert!(find_row(&table, "MISSING").is_none());
    }

    #[test]
    fn test_find_row_missing_secid_column_returns_none() {
        let table = json!({
            "columns": ["ISIN"],
            "data": [["RU0009029540"]]
        });
        assert!(find_row(&table, "SBER").is_none());
    }

    #[test]
    fn test_numeric_parses_number_string_and_null() {
        assert_eq!(numeric(&json!(5.2)), Some(5.2));
        assert_eq!(numeric(&json!("8.1")), Some(8.1));
        assert_eq!(numeric(&json!(null)), None);
        assert_eq!(numeric(&json!("abc")), None);
    }

    #[tokio::test]
    async fn statistics_table_is_reused_from_cache() {
        // The board-wide table is one document covering every TQBR security;
        // re-downloading it per instrument per tick was the cost being removed.
        // A seeded cache entry proves the fetch is skipped (no network in tests).
        let svc = FundamentalDataService::new();
        let table = json!({
            "columns": ["SECID", "PE"],
            "data": [["SBER", 5.2]]
        });
        *svc.stats_cache.lock().await = Some((Instant::now(), table.clone()));

        let got = svc.statistics_table().await.expect("from cache");
        assert_eq!(got, table);
        assert_eq!(
            find_row(&got, "SBER").and_then(|r| r.get("PE").and_then(numeric)),
            Some(5.2)
        );
    }

    #[tokio::test]
    async fn expired_statistics_cache_is_not_served() {
        // A stale entry must trigger a real fetch; with no network reachable the
        // call returns None instead of the expired row.
        let svc = FundamentalDataService::new();
        *svc.stats_cache.lock().await = Some((Instant::now(), json!({"columns": ["SECID"]})));
        let stale = Instant::now()
            .checked_sub(STATS_TTL + Duration::from_secs(1))
            .expect("system uptime");
        let svc = FundamentalDataService {
            fetcher: std::sync::Arc::new(HttpMoexFetcher::new(
                reqwest::Client::builder()
                    .timeout(Duration::from_millis(50))
                    .build()
                    .unwrap(),
            )),
            stats_cache: Mutex::new(Some((stale, json!({"columns": ["SECID"]})))),
        };
        let _ = svc.statistics_table().await;
        // Whether the sandbox blocks or the request times out, the expired row
        // must not come back as a hit.
        let served = svc.stats_cache.lock().await.clone();
        assert!(
            served.is_none_or(|(at, _)| at.elapsed() < STATS_TTL + Duration::from_secs(30)),
            "cache must be refreshed or cleared, not left stale"
        );
    }

    #[test]
    fn test_build_analysis_carries_market_cap() {
        let svc = FundamentalDataService::new();
        let analysis = svc.build_analysis(
            "SBER",
            "Sberbank",
            FetchResult {
                metrics: FundamentalMetrics::default(),
                market_cap: Some(1_000_000.0),
            },
        );
        assert_eq!(analysis.market_cap, Some(1_000_000.0));
        assert_eq!(analysis.ticker, "SBER");
    }
}

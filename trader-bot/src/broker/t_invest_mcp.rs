//! T-Invest MCP data client — **analysis-only MCP tool** for the pipeline.
//!
//! Talks to the official hosted T-Invest MCP server
//! (`https://invest-public-api.tbank.ru/mcp`, sandbox:
//! `sandbox-invest-public-api.tbank.ru/mcp`) and exposes **read-only** market
//! data: candles, last price, order book. Tool names and payload shapes come
//! from the server's own `tools/list` (dump: `tests/t_invest_mcp_live.rs`);
//! instruments are `ticker_classCode` (`SBER_TQBR`), bare tickers default to
//! TQBR.
//!
//! ⚠️ **Trading over T-Invest MCP was removed on 2026-12-11** (owner decision:
//! the MCP adapter is analysis-only). Trading goes through the direct gRPC SDK
//! broker (`broker: "tinkoff"` → `TinkoffBroker`). This client is wired into
//! the analysis pipeline as a candle/quote source for accounts without an SDK.

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::core::*;
use crate::mcp::client::McpClient;

pub const PROD_URL: &str = "https://invest-public-api.tbank.ru/mcp";
pub const SANDBOX_URL: &str = "https://sandbox-invest-public-api.tbank.ru/mcp";

/// `Quotation` and `MoneyValue` both carry a decimal string in `value`.
/// The `currency` member of the payload is not needed for the analysis path.
#[derive(Deserialize, Default)]
struct Dec {
    value: Option<String>,
    #[allow(dead_code)]
    currency: Option<String>,
}

fn dec(d: &Option<Dec>) -> Option<f64> {
    d.as_ref()
        .and_then(|d| d.value.as_deref())
        .and_then(|v| v.parse().ok())
}

fn int(s: &Option<String>) -> i64 {
    s.as_deref().and_then(|v| v.parse().ok()).unwrap_or(0)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandlesResp {
    #[serde(default)]
    candles: Vec<TCandle>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TCandle {
    time: String,
    open: Option<Dec>,
    high: Option<Dec>,
    low: Option<Dec>,
    close: Option<Dec>,
    volume: Option<String>,
}

#[derive(Deserialize)]
struct MarketValuesResp {
    #[serde(default)]
    instruments: Vec<MarketValues>,
}

#[derive(Deserialize)]
struct MarketValues {
    #[serde(default)]
    values: Vec<MarketValue>,
}

#[derive(Deserialize)]
struct MarketValue {
    #[serde(rename = "type")]
    kind: Option<String>,
    value: Option<Dec>,
}

#[derive(Deserialize)]
struct BookResp {
    #[serde(default)]
    bids: Vec<BookLevel>,
    #[serde(default)]
    asks: Vec<BookLevel>,
}

#[derive(Deserialize)]
struct BookLevel {
    price: Option<Dec>,
    quantity: Option<String>,
}

/// `SBER` → `SBER_TQBR`; `SBER_TQBR` passes through.
// ponytail: bare tickers default to TQBR (MOEX shares); configure ticker_classCode for bonds/ETFs.
fn instrument_id(instrument: &str) -> String {
    if instrument.contains('_') {
        instrument.to_string()
    } else {
        format!("{instrument}_TQBR")
    }
}

fn interval(i: CandleInterval) -> &'static str {
    match i {
        CandleInterval::Min1 => "CANDLE_INTERVAL_1_MIN",
        CandleInterval::Min5 => "CANDLE_INTERVAL_5_MIN",
        CandleInterval::Min15 => "CANDLE_INTERVAL_15_MIN",
        CandleInterval::Hour1 => "CANDLE_INTERVAL_HOUR",
        CandleInterval::Hour4 => "CANDLE_INTERVAL_4_HOUR",
        CandleInterval::Day1 => "CANDLE_INTERVAL_DAY",
        CandleInterval::Week1 => "CANDLE_INTERVAL_WEEK",
        CandleInterval::Month1 => "CANDLE_INTERVAL_MONTH",
    }
}

/// Intraday candles carry RFC3339 times; day/week/month candles come as a bare
/// date (`2026-09-30`), read as midnight UTC.
fn candle_time(s: &str) -> Result<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map(|d| d.and_time(chrono::NaiveTime::MIN).and_utc())
        .map_err(|e| anyhow!("bad candle time {s}: {e}"))
}

fn to_candles(resp: CandlesResp, instrument: &str) -> Result<Vec<Candle>> {
    resp.candles
        .into_iter()
        .map(|c| {
            let time = candle_time(&c.time)?;
            Ok(Candle {
                open: dec(&c.open).unwrap_or(0.0),
                high: dec(&c.high).unwrap_or(0.0),
                low: dec(&c.low).unwrap_or(0.0),
                close: dec(&c.close).unwrap_or(0.0),
                volume: int(&c.volume) as f64,
                time,
                ticker: instrument.to_string(),
            })
        })
        .collect()
}

fn to_book(resp: BookResp, instrument: &str) -> OrderBook {
    let levels = |v: Vec<BookLevel>| -> Vec<OrderBookLevel> {
        v.into_iter()
            .map(|l| OrderBookLevel {
                price: dec(&l.price).unwrap_or(0.0),
                volume: int(&l.quantity) as f64,
            })
            .collect()
    };
    OrderBook {
        figi: instrument.to_string(),
        bids: levels(resp.bids),
        asks: levels(resp.asks),
        timestamp: Utc::now(),
    }
}

/// The data tools this client calls, for the live `tools/list` probe
/// (`tests/t_invest_mcp_live.rs`). Trading tools are not expected: the MCP
/// adapter is analysis-only (2026-12-11).
pub const EXPECTED_DATA_TOOLS: [&str; 3] = [
    "invest_get_candles",
    "invest_get_market_values",
    "invest_get_orderbook",
];

/// Read-only T-Invest MCP data client for the analysis pipeline.
pub struct TInvestMcpData {
    client: Arc<McpClient>,
}

impl TInvestMcpData {
    pub fn new(client: Arc<McpClient>) -> Self {
        TInvestMcpData { client }
    }

    async fn call<T: DeserializeOwned>(&self, tool: &str, args: Value) -> Result<T> {
        let v = self.client.call_tool(tool, args).await?;
        serde_json::from_value(v).with_context(|| format!("t-invest mcp: parse `{tool}` reply"))
    }

    /// Historical candles for `instrument` (FIGI or `TICKER_CLASSCODE`).
    pub async fn candles(
        &self,
        instrument: &str,
        candle_interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        let to = Utc::now();
        let from = to - chrono::Duration::days(days as i64);
        let resp: CandlesResp = self
            .call(
                "invest_get_candles",
                json!({
                    "instrumentId": instrument_id(instrument),
                    "interval": interval(candle_interval),
                    "from": from.to_rfc3339(),
                    "to": to.to_rfc3339(),
                }),
            )
            .await?;
        to_candles(resp, instrument)
    }

    /// Last traded price.
    pub async fn last_price(&self, instrument: &str) -> Result<f64> {
        let resp: MarketValuesResp = self
            .call(
                "invest_get_market_values",
                json!({ "instrumentId": [instrument_id(instrument)] }),
            )
            .await?;
        resp.instruments
            .iter()
            .flat_map(|i| &i.values)
            .find(|v| v.kind.as_deref() == Some("INSTRUMENT_VALUE_LAST_PRICE"))
            .and_then(|v| dec(&v.value))
            .ok_or_else(|| anyhow!("no last price for {instrument}"))
    }

    /// Order book snapshot; `depth` clamped to the server range.
    pub async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook> {
        let resp: BookResp = self
            .call(
                "invest_get_orderbook",
                json!({ "instrumentId": instrument_id(instrument), "depth": depth.clamp(1, 50) }),
            )
            .await?;
        Ok(to_book(resp, instrument))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;

    fn parse<T: DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).expect("fixture matches schema")
    }

    #[test]
    fn instrument_ids() {
        assert_eq!(instrument_id("SBER"), "SBER_TQBR");
        assert_eq!(instrument_id("SU26238RMFS4_TQOB"), "SU26238RMFS4_TQOB");
        assert_eq!(bare_ticker("SBER_TQBR"), "SBER");
        assert_eq!(bare_ticker("SBER"), "SBER");
    }

    #[test]
    fn candles_parse_quotation_strings() {
        let c = to_candles(
            parse(json!({"candles": [{
                "time": "2026-10-09T07:00:00Z", "isComplete": true,
                "open": {"value": "300.1"}, "high": {"value": "305"},
                "low": {"value": "299.5"}, "close": {"value": "304.2"},
                "volume": "12345"
            }], "priceCurrency": "rub"})),
            "SBER",
        )
        .unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].close, 304.2);
        assert_eq!(c[0].volume, 12345.0);
    }

    #[test]
    fn candle_time_accepts_rfc3339_and_bare_date() {
        assert_eq!(
            candle_time("2026-09-30T07:00:00Z").unwrap().to_rfc3339(),
            "2026-09-30T07:00:00+00:00"
        );
        assert_eq!(
            candle_time("2026-09-30").unwrap().to_rfc3339(),
            "2026-09-30T00:00:00+00:00"
        );
        assert!(candle_time("garbage").is_err());
    }

    #[test]
    fn book_levels_parse() {
        let b = to_book(
            parse(json!({
                "bids": [{"price": {"value": "300.0"}, "quantity": "10"}],
                "asks": [{"price": {"value": "300.1"}, "quantity": "7"}],
                "priceCurrency": "rub"
            })),
            "SBER",
        );
        assert_eq!(b.bids[0].price, 300.0);
        assert_eq!(b.asks[0].volume, 7.0);
    }

    #[test]
    fn last_price_picks_last_price_type() {
        let r: MarketValuesResp = parse(json!({"instruments": [{
            "ticker": "SBER", "classCode": "TQBR", "priceCurrency": "rub",
            "values": [
                {"type": "INSTRUMENT_VALUE_CLOSE_PRICE", "value": {"value": "290"}},
                {"type": "INSTRUMENT_VALUE_LAST_PRICE", "value": {"value": "301.5"}}
            ]
        }]}));
        let v = r.instruments[0]
            .values
            .iter()
            .find(|v| v.kind.as_deref() == Some("INSTRUMENT_VALUE_LAST_PRICE"))
            .and_then(|v| dec(&v.value));
        assert_eq!(v, Some(301.5));
    }

    #[test]
    fn expected_data_tools_have_no_trading_tools() {
        // Analysis-only: placement/cancellation tools must never be expected.
        const TRADING_TOOLS: [&str; 3] = [
            "invest_create_order",
            "invest_create_stoporder",
            "invest_get_orders",
        ];
        for tool in EXPECTED_DATA_TOOLS {
            assert!(
                !TRADING_TOOLS.contains(&tool),
                "trading tool {tool} must not be in the analysis-only list"
            );
        }
    }
}

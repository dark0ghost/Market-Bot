//! Finam MCP data client — **analysis-only MCP tool** (plan: "использовать
//! только для анализа").
//!
//! Talks to the official Finam MCP server (`FinamWeb/finam-mcp`, pinned
//! `0.2.0`, stdio) and exposes **read-only** market data: candles, last quote,
//! order book and account info. The output schemas match the REST DTOs, so the
//! parsing is shared with [`super::finam::FinamBroker`].
//!
//! ⚠️ Trading over Finam MCP is **not available** (owner report 2026-12-11:
//! Finam does not provide account management over MCP). All order-placement
//! code was removed on 2026-12-11; trading on Finam goes through the REST
//! [`super::finam::FinamBroker`] (`broker: "finam"`). This client is wired into
//! the analysis pipeline as a candle/quote source when Finam credentials exist.

use std::sync::Arc;

use anyhow::{Context as _, Result};
use chrono::Utc;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::finam::{
    FinamAccountResponse, FinamBarsResponse, FinamLastQuoteResponse, FinamOrderBookResponse,
    account_to_portfolio, bars_to_candles, ensure_symbol, figi_to_symbol, quote_price,
    rows_to_book, timeframe,
};
use crate::core::*;
use crate::mcp::client::McpClient;

/// The data tools this client relies on, for the live `tools/list` probe
/// (`tests/finam_mcp_live.rs`). Trading tools are not expected: Finam does not
/// provide account management over MCP.
pub const EXPECTED_DATA_TOOLS: [&str; 4] = [
    "account_get_account_info",
    "market_data_get_bars",
    "market_data_get_last_quote",
    "market_data_get_order_book",
];

/// Read-only Finam MCP data client for the analysis pipeline.
pub struct FinamMcpData {
    client: Arc<McpClient>,
}

impl FinamMcpData {
    pub fn new(client: Arc<McpClient>) -> Self {
        FinamMcpData { client }
    }

    async fn call<T: DeserializeOwned>(&self, tool: &str, args: Value) -> Result<T> {
        let v = self.client.call_tool(tool, args).await?;
        serde_json::from_value(v).with_context(|| format!("finam mcp: parse `{tool}` reply"))
    }

    /// Historical candles for `instrument` (FIGI or `TICKER@MIC` form).
    pub async fn candles(
        &self,
        instrument: &str,
        interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        let end = Utc::now();
        let start = end - chrono::Duration::days(days as i64);
        let resp: FinamBarsResponse = self
            .call(
                "market_data_get_bars",
                json!({
                    "symbol": ensure_symbol(&figi_to_symbol(instrument)),
                    "start_time": start.to_rfc3339(),
                    "end_time": end.to_rfc3339(),
                    "timeframe": timeframe(interval),
                }),
            )
            .await?;
        bars_to_candles(resp, instrument)
    }

    /// Last traded price.
    pub async fn last_price(&self, instrument: &str) -> Result<f64> {
        let resp: FinamLastQuoteResponse = self
            .call(
                "market_data_get_last_quote",
                json!({ "symbol": ensure_symbol(&figi_to_symbol(instrument)) }),
            )
            .await?;
        quote_price(&resp, instrument)
    }

    /// Order book snapshot (the MCP tool takes no depth parameter).
    pub async fn order_book(&self, instrument: &str) -> Result<OrderBook> {
        let resp: FinamOrderBookResponse = self
            .call(
                "market_data_get_order_book",
                json!({ "symbol": ensure_symbol(&figi_to_symbol(instrument)) }),
            )
            .await?;
        Ok(rows_to_book(resp, instrument))
    }

    /// Account snapshot: balance, margin, status — read-only account info.
    pub async fn account_info(&self) -> Result<PortfolioView> {
        let resp: FinamAccountResponse = self.call("account_get_account_info", json!({})).await?;
        Ok(account_to_portfolio(resp, "finam_mcp"))
    }
}

/// MCP `AccountResponse` payload parsing is shared with the REST broker.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_info_payload_maps_to_portfolio() {
        // MCP account payload mirrors the REST DTO (JSON strings for decimals).
        // The MCP payload mirrors the REST swagger shape: cash is a list of
        // `{currency_code, units, nanos}`, decimals travel as `{"value": "..."}`.
        let payload: serde_json::Value = serde_json::from_str(
            r#"{
                "cash": [{"currency_code": "RUB", "units": "1000", "nanos": 0}],
                "portfolio_mc": {"available_cash": {"value": "900.5"}},
                "positions": [
                    {"symbol": "SBER@MISX",
                     "quantity": {"value": "10"},
                     "average_position_price": {"value": "250.0"},
                     "current_price": {"value": "260.0"}}
                ]
            }"#,
        )
        .unwrap();
        let resp: FinamAccountResponse = serde_json::from_value(payload).unwrap();
        let view = account_to_portfolio(resp, "finam_mcp");
        assert_eq!(view.account_id, "finam_mcp");
        assert!((view.total_balance - 1000.0).abs() < 1e-6);
        assert_eq!(view.positions.len(), 1);
    }

    #[test]
    fn expected_data_tools_list_has_no_trading_tools() {
        for tool in EXPECTED_DATA_TOOLS {
            assert!(
                !tool.starts_with("order_"),
                "Finam MCP is analysis-only: {tool} must not be expected"
            );
        }
    }
}

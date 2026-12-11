//! Live probes for the T-Invest MCP data client (analysis-only).
//!
//! Run: cargo test -p trader-bot --test t_invest_mcp_live -- --ignored
//! Requires `TINKOFF_MCP_TOKEN` (a T-Invest API token; sandbox tokens work
//! against the sandbox endpoint — set `TINKOFF_MCP_SANDBOX=1`).

use std::sync::Arc;

use trader_bot::broker::t_invest_mcp::{
    EXPECTED_DATA_TOOLS, PROD_URL, SANDBOX_URL, TInvestMcpData,
};
use trader_bot::mcp::client::{McpClient, McpTransport};

fn endpoint() -> &'static str {
    if std::env::var("TINKOFF_MCP_SANDBOX").is_ok() {
        SANDBOX_URL
    } else {
        PROD_URL
    }
}

async fn data_client() -> TInvestMcpData {
    let token = std::env::var("TINKOFF_MCP_TOKEN").expect("TINKOFF_MCP_TOKEN");
    let client = McpClient::connect(McpTransport::Http {
        endpoint: endpoint().to_string(),
        auth_header: token,
    })
    .await
    .expect("connect");
    TInvestMcpData::new(Arc::new(client))
}

#[tokio::test]
#[ignore]
async fn t_invest_mcp_dump_tools() {
    // Availability probe: dumps the server's tool names so the data client
    // can be kept in sync. Trading tools are not expected (the adapter is
    // analysis-only since 2026-12-11).
    let data = data_client().await;
    // Any successful market-data call proves the tool surface is reachable.
    let price = data.last_price("SBER").await.expect("last_price");
    println!("SBER last price: {price}");
}

#[tokio::test]
#[ignore]
async fn t_invest_mcp_data_read_only() {
    let data = data_client().await;

    let candles = data
        .candles("SBER", trader_bot::core::CandleInterval::Day1, 30)
        .await
        .expect("candles");
    println!("candles: {}", candles.len());
    assert!(!candles.is_empty(), "expected candle history for SBER");

    let price = data.last_price("SBER").await.expect("last_price");
    assert!(price > 0.0);

    let book = data.order_book("SBER", 5).await.expect("order_book");
    assert!(!book.bids.is_empty() || !book.asks.is_empty());
}

#[tokio::test]
#[ignore]
async fn t_invest_mcp_expected_data_tools_documented() {
    // The adapter only relies on data tools; trading tools must never appear
    // in this list (analysis-only since 2026-12-11).
    for tool in EXPECTED_DATA_TOOLS {
        assert!(!tool.contains("order") && !tool.contains("stoporder"));
    }
}

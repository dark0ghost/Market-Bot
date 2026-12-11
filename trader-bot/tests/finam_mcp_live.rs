//! Live check against the real Finam MCP server (needs `uvx` + network).
//! Run: cargo test -p trader-bot --test finam_mcp_live -- --ignored

use trader_bot::mcp::client::{McpClient, McpTransport};

#[tokio::test]
#[ignore]
async fn finam_mcp_stdio_lists_expected_tools() {
    // Finam MCP in stdio mode validates the creds at startup, so real ones are required.
    let key = std::env::var("FINAM_API_KEY").expect("FINAM_API_KEY");
    let account = std::env::var("FINAM_ACCOUNT_ID").expect("FINAM_ACCOUNT_ID");
    let client = McpClient::connect(McpTransport::StdioChild {
        command: "uvx".into(),
        args: vec!["finam-mcp-server@0.2.0".into()],
        env: [
            ("FINAM_API_KEY".to_string(), key),
            ("FINAM_ACCOUNT_ID".to_string(), account),
        ]
        .into(),
    })
    .await
    .expect("connect");
    let names: Vec<String> = client
        .list_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    // Analysis-only probe: the market-data/account tools the bot's data
    // client calls. Trading tools (`order_place_order`, ...) are NOT expected —
    // Finam does not provide account management over MCP (2026-12-11); all
    // order-placement code was removed from the adapter.
    use trader_bot::broker::finam_mcp::EXPECTED_DATA_TOOLS;
    for tool in EXPECTED_DATA_TOOLS {
        if !names.iter().any(|n| n == tool) {
            panic!("expected data tool missing: {tool} (server exposes: {names:?})");
        }
    }
}

/// Http transport smoke test without creds: tools/list needs no auth on Finam MCP.
/// Start the server first: `uvx finam-mcp-server@0.2.0 --transport http --port 3917`.
#[tokio::test]
#[ignore]
async fn finam_mcp_http_lists_tools() {
    let client = McpClient::connect(McpTransport::Http {
        endpoint: "http://127.0.0.1:3917/mcp".into(),
        auth_header: "unused".into(),
    })
    .await
    .expect("connect");
    let tools = client.list_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    eprintln!("finam mcp http tools: {names:?}");
    // Tools/list is an availability probe: trading tools are not asserted
    // (Finam does not provide account management over MCP).
    assert!(
        names
            .iter()
            .any(|n| n.contains("market_data") || n.contains("account") || n.contains("news")),
        "no data tools on the server: {names:?}"
    );
}

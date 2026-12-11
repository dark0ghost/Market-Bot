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
    for tool in [
        "account_get_account_info",
        "market_data_get_bars",
        "market_data_get_last_quote",
        "market_data_get_order_book",
        "order_place_order",
        "order_cancel_order",
        "order_get_orders",
        "order_get_order",
    ] {
        assert!(names.iter().any(|n| n == tool), "missing tool {tool}");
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
    assert!(tools.iter().any(|t| t.name == "order_place_order"));
}

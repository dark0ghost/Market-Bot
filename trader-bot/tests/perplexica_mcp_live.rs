//! Live check against a Perplexica instance reachable over its MCP stdio server.
//! Run: cargo test -p trader-bot --test perplexica_mcp_live -- --ignored
//!
//! Needs a Perplexica server behind `PERPLEXICA_URL` (default localhost:3000)
//! with its Ollama models up; the MCP server itself is spawned from
//! `trader-bot/mcp-perplexica/server.py`.

use trader_bot::mcp::client::{McpClient, McpTransport};
use trader_bot::mcp::perplexica::ModelConfig;
use trader_bot::mcp::perplexica_mcp::PerplexicaMcpClient;

fn model(provider: &str, key: &str) -> ModelConfig {
    ModelConfig {
        provider_id: provider.to_string(),
        key: key.to_string(),
    }
}

/// Proves the rmcp ↔ server.py handshake and `tools/list` work. Needs `python3`
/// and the script, but no Perplexica: nothing here reaches HTTP.
///
/// The path is built from the crate dir rather than the cwd, because cargo runs
/// the test with the crate dir as cwd.
#[tokio::test]
#[ignore]
async fn perplexica_mcp_handshake_lists_the_search_tool() {
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("mcp-perplexica")
        .join("server.py");
    let client = McpClient::connect(McpTransport::StdioChild {
        command: std::env::var("PERPLEXICA_MCP_PYTHON").unwrap_or_else(|_| "python3".to_string()),
        args: vec![script.to_string_lossy().into_owned()],
        env: Default::default(),
    })
    .await
    .expect("connect to the Perplexica MCP server");

    assert_eq!(client.server_name(), "perplexica-mcp");
    let tools: Vec<String> = client
        .list_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    assert_eq!(tools, vec!["search".to_string()]);
}

/// Same handshake through the production entry point, which resolves the script
/// path itself; no Perplexica needed either.
#[tokio::test]
#[ignore]
async fn perplexica_mcp_client_connects() {
    let url =
        std::env::var("PERPLEXICA_URL").unwrap_or_else(|_| "http://localhost:3000".to_string());
    let client = PerplexicaMcpClient::connect(
        &url,
        &model("ollama", "fin-expert"),
        &model("ollama", "nomic-embed-text"),
    )
    .await
    .expect("connect to the Perplexica MCP server");

    assert_eq!(client.server_name(), "perplexica-mcp");
}

#[tokio::test]
#[ignore]
async fn perplexica_mcp_search_returns_an_answer() {
    let url =
        std::env::var("PERPLEXICA_URL").unwrap_or_else(|_| "http://localhost:3000".to_string());
    let client = PerplexicaMcpClient::connect(
        &url,
        &model("ollama", "fin-expert"),
        &model("ollama", "nomic-embed-text"),
    )
    .await
    .expect("connect to the Perplexica MCP server");

    let result = client
        .search_with_options("SBER stock latest news", "webSearch", "speed")
        .await
        .expect("search");
    assert!(
        !result.answer.trim().is_empty(),
        "Perplexica answered with an empty message"
    );
}

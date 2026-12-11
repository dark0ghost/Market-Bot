//! Perplexica through its MCP stdio server.
//!
//! [`trader-bot/mcp-perplexica/server.py`](../../mcp-perplexica/server.py) wraps
//! `/api/search` behind one MCP tool, so the bot can reach Perplexica the same
//! way it reaches brokers. The REST path in [`super::perplexica`] stays the
//! default: MCP is an extra moving part (a child process) that only pays off
//! when an external MCP agent has to reach Perplexica too.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};

use super::client::{McpClient, McpTransport};
use super::perplexica::{ModelConfig, SearchResult, SourceInfo};

/// Perplexica reached over the MCP stdio server.
pub struct PerplexicaMcpClient {
    client: McpClient,
}

impl PerplexicaMcpClient {
    /// Spawn the stdio server and run the MCP handshake.
    ///
    /// Exits with an error message telling the operator which file to install
    /// if the script is missing — the default path assumes the repo layout.
    pub async fn connect(
        url: &str,
        chat_model: &ModelConfig,
        embedding_model: &ModelConfig,
    ) -> Result<Self> {
        let script = script_path();
        if !script.exists() {
            return Err(anyhow!(
                "Perplexica MCP server not found at {} (set PERPLEXICA_MCP_SCRIPT)",
                script.display()
            ));
        }

        let mut env = HashMap::new();
        env.insert("PERPLEXICA_URL".to_string(), url.to_string());
        env.insert(
            "PERPLEXICA_CHAT_PROVIDER".to_string(),
            chat_model.provider_id.clone(),
        );
        env.insert("PERPLEXICA_CHAT_MODEL".to_string(), chat_model.key.clone());
        env.insert(
            "PERPLEXICA_EMBEDDING_PROVIDER".to_string(),
            embedding_model.provider_id.clone(),
        );
        env.insert(
            "PERPLEXICA_EMBEDDING_MODEL".to_string(),
            embedding_model.key.clone(),
        );

        let python =
            std::env::var("PERPLEXICA_MCP_PYTHON").unwrap_or_else(|_| "python3".to_string());
        let transport = McpTransport::StdioChild {
            command: python,
            args: vec![script.to_string_lossy().into_owned()],
            env,
        };
        let client = McpClient::connect(transport)
            .await
            .context("failed to connect to the Perplexica MCP server")?;
        Ok(Self { client })
    }

    /// Server name from the MCP handshake (logged at startup).
    pub fn server_name(&self) -> String {
        self.client.server_name()
    }

    /// One search, mapped into the same [`SearchResult`] the REST client returns.
    pub async fn search_with_options(
        &self,
        query: &str,
        focus_mode: &str,
        optimization_mode: &str,
    ) -> Result<SearchResult> {
        let payload = self
            .client
            .call_tool(
                "search",
                json!({
                    "query": query,
                    "focus_mode": focus_mode,
                    "optimization_mode": optimization_mode,
                }),
            )
            .await?;
        parse_search_result(&payload)
    }

    /// The three research lookups, formatted exactly as the REST client does.
    ///
    /// Helpers come from [`super::perplexica`] so the two transports cannot
    /// drift into asking different questions or returning different text.
    pub async fn search_company_info(&self, ticker: &str, company_name: &str) -> Result<String> {
        let result = self
            .search_with_options(
                &super::perplexica::company_query(ticker, company_name),
                "webSearch",
                "quality",
            )
            .await?;
        Ok(super::perplexica::format_section(
            &format!("Company Info: {company_name} ({ticker})"),
            &result,
        ))
    }

    pub async fn search_latest_news(&self, ticker: &str) -> Result<String> {
        let result = self
            .search_with_options(&super::perplexica::news_query(ticker), "webSearch", "speed")
            .await?;
        Ok(super::perplexica::format_section(
            &format!("Latest News: {ticker}"),
            &result,
        ))
    }

    pub async fn search_analyst_ratings(&self, ticker: &str, company_name: &str) -> Result<String> {
        let result = self
            .search_with_options(
                &super::perplexica::ratings_query(ticker, company_name),
                "webSearch",
                "quality",
            )
            .await?;
        Ok(super::perplexica::format_section(
            &format!("Analyst Ratings: {company_name} ({ticker})"),
            &result,
        ))
    }
}

/// Where the stdio server lives; `PERPLEXICA_MCP_SCRIPT` overrides it.
///
/// The fallbacks cover both layouts the bot is started from — the repo root and
/// the crate directory (cargo runs tests with the crate dir as cwd) — because a
/// path relative to the working directory is wrong in one of them.
fn script_path() -> PathBuf {
    if let Ok(path) = std::env::var("PERPLEXICA_MCP_SCRIPT") {
        return PathBuf::from(path);
    }
    const RELATIVE: &str = "mcp-perplexica/server.py";
    let candidates = [
        PathBuf::from("trader-bot").join(RELATIVE),
        PathBuf::from(RELATIVE),
    ];
    candidates
        .iter()
        .find(|p| p.exists())
        .cloned()
        // Nothing found: report the repo-root layout, the one the docs assume.
        .unwrap_or_else(|| candidates[0].clone())
}

/// Map the tool's JSON payload onto the REST path's [`SearchResult`].
///
/// The server returns Perplexica's body verbatim, so the same
/// `message`/`sources[].metadata` shape is parsed. Sources without metadata are
/// dropped, exactly as in the REST client.
fn parse_search_result(payload: &Value) -> Result<SearchResult> {
    // A bare-string payload (or the server's TextContent wording) arrives as
    // {"value": "..."}; parse that as JSON before giving up.
    let body = match payload.get("value").and_then(Value::as_str) {
        Some(text) => {
            serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
        }
        None => payload.clone(),
    };
    let object = body
        .as_object()
        .ok_or_else(|| anyhow!("unexpected Perplexica MCP payload: {}", truncate(&body)))?;

    let answer = object
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let sources = object
        .get("sources")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|source| {
                    let metadata = source.get("metadata")?;
                    Some(SourceInfo {
                        title: metadata
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("Unknown")
                            .to_string(),
                        url: metadata
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("#")
                            .to_string(),
                        snippet: source
                            .get("content")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(SearchResult { answer, sources })
}

fn truncate(value: &Value) -> String {
    let text = value.to_string();
    text.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_message_and_sources() {
        let payload = json!({
            "message": "SBER is up",
            "sources": [{"content": "snippet", "metadata": {"title": "T", "url": "http://x"}}]
        });
        let result = parse_search_result(&payload).unwrap();
        assert_eq!(result.answer, "SBER is up");
        assert_eq!(result.sources.len(), 1);
        assert_eq!(result.sources[0].title, "T");
        assert_eq!(result.sources[0].snippet, "snippet");
    }

    #[test]
    fn parses_json_embedded_in_a_value_string() {
        let body = json!({"message": "answer", "sources": []}).to_string();
        let result = parse_search_result(&json!({ "value": body })).unwrap();
        assert_eq!(result.answer, "answer");
    }

    #[test]
    fn drops_sources_without_metadata() {
        let payload = json!({"message": "a", "sources": [{"content": "x"}, {"metadata": {}}]});
        let result = parse_search_result(&payload).unwrap();
        assert_eq!(result.sources.len(), 1);
        assert_eq!(result.sources[0].title, "Unknown");
        assert_eq!(result.sources[0].url, "#");
    }

    #[test]
    fn missing_message_is_an_empty_answer() {
        let result = parse_search_result(&json!({"sources": []})).unwrap();
        assert_eq!(result.answer, "");
        assert!(result.sources.is_empty());
    }

    #[test]
    fn non_object_payload_is_an_error() {
        let err = parse_search_result(&json!({"value": "not json"})).unwrap_err();
        assert!(
            err.to_string()
                .contains("unexpected Perplexica MCP payload")
        );
    }
}

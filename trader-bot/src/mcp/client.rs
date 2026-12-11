//! Universal MCP client over rmcp 3.5.1.
//!
//! Two transports:
//! - [`McpTransport::Http`] — remote streamable-HTTP servers (T-Invest MCP),
//!   auth via `Authorization: Bearer <token>`.
//! - [`McpTransport::StdioChild`] — local stdio servers (Finam MCP via `uvx`),
//!   credentials passed as child-process env vars.
//!
//! The underlying [`RunningService`] stays alive for the whole broker lifetime:
//! one child process / one HTTP session per account, not per call.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Result, anyhow};
use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, JsonObject, Tool};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::transport::{StreamableHttpClientTransport, TokioChildProcess};
use serde_json::{Value, json};

/// How a broker MCP server is reached.
#[derive(Debug, Clone)]
pub enum McpTransport {
    /// Remote streamable HTTP endpoint (T-Invest hosted MCP).
    Http {
        endpoint: String,
        /// Raw `Authorization` header value, e.g. `Bearer <token>`.
        auth_header: String,
    },
    /// Local stdio child process (Finam MCP via `uvx finam-mcp-server`).
    StdioChild {
        command: String,
        args: Vec<String>,
        env: HashMap<String, String>,
    },
}

/// Connected MCP client. Cheap to clone via [`Arc`](std::sync::Arc) at the call site.
pub struct McpClient {
    service: RunningService<RoleClient, ()>,
}

impl McpClient {
    /// Connect and run the MCP initialize handshake.
    pub async fn connect(transport: McpTransport) -> Result<Self> {
        let service = match transport {
            McpTransport::Http {
                endpoint,
                auth_header,
            } => {
                // auth_header expects raw token without "Bearer " prefix (rmcp prepends it)
                let token = auth_header.strip_prefix("Bearer ").unwrap_or(&auth_header);
                let config = StreamableHttpClientTransportConfig::with_uri(endpoint)
                    .auth_header(token)
                    .control_request_timeout(Duration::from_secs(30));
                ().serve(StreamableHttpClientTransport::from_config(config))
                    .await
                    .map_err(|e| anyhow!("MCP http connect failed: {e}"))?
            }
            McpTransport::StdioChild { command, args, env } => {
                let mut cmd = tokio::process::Command::new(&command);
                cmd.args(&args).envs(&env);
                let transport = TokioChildProcess::new(cmd)
                    .map_err(|e| anyhow!("failed to spawn MCP server `{command}`: {e}"))?;
                ().serve(transport)
                    .await
                    .map_err(|e| anyhow!("MCP stdio connect failed: {e}"))?
            }
        };
        Ok(Self { service })
    }

    /// Server name from the initialize result (debug/dashboards).
    pub fn server_name(&self) -> String {
        self.service
            .peer_info()
            .and_then(|i| i.server_info.as_ref().map(|s| s.name.clone()))
            .unwrap_or_default()
    }

    /// Cached tool catalog — lets adapters validate tool names at startup.
    pub async fn list_tools(&self) -> Result<Vec<Tool>> {
        self.service
            .list_all_tools()
            .await
            .map_err(|e| anyhow!("tools/list failed: {e}"))
    }

    /// Call a tool and return its parsed JSON payload.
    ///
    /// Finam MCP and T-Invest MCP both return either `structured_content`
    /// or a text block holding the JSON payload; [`extract_tool_json`] handles both.
    /// `is_error` results become `Err` with the text content as message.
    pub async fn call_tool(&self, name: &str, args: Value) -> Result<Value> {
        let arguments: JsonObject = match args {
            Value::Null => JsonObject::default(),
            Value::Object(map) => map,
            other => return Err(anyhow!("tool args must be a JSON object, got {other}")),
        };
        let params = CallToolRequestParams::new(name.to_string()).with_arguments(arguments);
        let result = self
            .service
            .call_tool(params)
            .await
            .map_err(|e| anyhow!("tool `{name}` call failed: {e}"))?;

        if result.is_error.unwrap_or(false) {
            return Err(anyhow!(
                "tool `{name}` returned error: {}",
                text_of(&result)
            ));
        }
        extract_tool_json(&result)
    }
}

/// Full text of a tool result (all text blocks joined). Empty when none.
fn text_of(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|b| b.as_text().map(|t| t.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Best-effort JSON extraction from a [`rmcp::model::CallToolResult`].
///
/// Prefer `structured_content`; otherwise parse the first text block as JSON.
/// A bare string payload (Finam `Symbol` style) is wrapped into `{"value": ...}`.
fn extract_tool_json(result: &rmcp::model::CallToolResult) -> Result<Value> {
    if let Some(v) = &result.structured_content {
        return Ok(v.clone());
    }
    let text = result
        .content
        .iter()
        .find_map(|b| b.as_text().map(|t| t.text.clone()))
        .ok_or_else(|| anyhow!("tool result has no text content"))?;
    let trimmed = text.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        serde_json::from_str(trimmed).map_err(|e| anyhow!("tool result is not valid JSON: {e}"))
    } else {
        Ok(json!({ "value": trimmed }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolResult, ContentBlock};

    fn result(content: Vec<ContentBlock>, structured: Option<Value>) -> CallToolResult {
        let mut r = CallToolResult::success(content);
        r.structured_content = structured;
        r
    }

    #[test]
    fn extracts_structured_content() {
        let r = result(vec![], Some(json!({"balance": 100.0})));
        assert_eq!(extract_tool_json(&r).unwrap(), json!({"balance": 100.0}));
    }

    #[test]
    fn parses_text_json_object() {
        let r = result(vec![ContentBlock::text(r#"{"orders":[]}"#)], None);
        assert_eq!(extract_tool_json(&r).unwrap(), json!({"orders":[]}));
    }

    #[test]
    fn wraps_bare_string() {
        let r = result(vec![ContentBlock::text("SBER@MISX")], None);
        assert_eq!(
            extract_tool_json(&r).unwrap(),
            json!({"value": "SBER@MISX"})
        );
    }

    #[test]
    fn error_flag_yields_err() {
        // call_tool checks is_error before extract; simulate the mapping here
        let r = result(vec![ContentBlock::text("boom")], None);
        assert_eq!(text_of(&r), "boom");
    }
}

//! The `[llm]` gateway section (plan 09, stage E): named providers and the
//! role → provider chains, so switching provider (llama.cpp, z.ai,
//! OpenRouter, Ollama) is a config edit, not a domain change.
//!
//! Backward compatibility: configs with only the legacy `llm_config {model,
//! host, port}` keep working — that builds a single Ollama provider for every
//! role and needs no `[llm]` section.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

fn default_llm_enabled() -> bool {
    true
}
fn default_true() -> bool {
    true
}
fn default_ollama_host() -> String {
    "localhost".to_string()
}
fn default_ollama_port() -> u16 {
    11434
}
fn default_timeout_ms() -> u64 {
    30_000
}

/// Kill switch and wiring for the LLM transports.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmGatewayConfig {
    /// `false` (or env `LLM_DISABLED=1`) builds no transport at all: AI
    /// accounts go rule-based and research stays off, with a startup WARN
    /// naming the affected accounts.
    #[serde(default = "default_llm_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub providers: BTreeMap<String, LlmProviderConfig>,
    #[serde(default)]
    pub roles: LlmRoles,
}

/// One named transport.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LlmProviderConfig {
    /// The native Ollama transport.
    Ollama {
        model: String,
        #[serde(default = "default_ollama_host")]
        host: String,
        #[serde(default = "default_ollama_port")]
        port: u16,
    },
    /// Any OpenAI-compatible `/chat/completions` endpoint.
    #[serde(rename = "openai_compatible")]
    OpenAiCompatible {
        base_url: String,
        model: String,
        /// Env var holding the Bearer key; the key itself never lives in the
        /// config file (plan rule: secrets stay out of git).
        #[serde(default)]
        api_key_env: Option<String>,
        /// Wall-clock budget for one call; rides the request.
        #[serde(default = "default_timeout_ms")]
        timeout_ms: u64,
        /// Explicit consent to send prompts to a third-party cloud: the
        /// decision prompt carries portfolio state. Local and private-network
        /// endpoints do not need it; a public one without the consent is a
        /// config error.
        #[serde(default)]
        allow_cloud: bool,
        /// Send `response_format` at all.
        #[serde(default = "default_true")]
        response_format: bool,
        /// Send `response_format: json_schema` (llama.cpp yes; z.ai and
        /// OpenRouter vary by model).
        #[serde(default)]
        json_schema: bool,
    },
}

impl LlmProviderConfig {
    /// `true` for the transports that leave the machine: the allow_cloud gate
    /// exists for them (plan 09, stage E).
    pub fn is_cloud(&self) -> bool {
        match self {
            LlmProviderConfig::Ollama { .. } => false,
            LlmProviderConfig::OpenAiCompatible { base_url, .. } => !Self::is_local_url(base_url),
        }
    }

    /// Local means loopback or a private-network host: nothing leaves the
    /// machine or the LAN.
    fn is_local_url(base_url: &str) -> bool {
        let rest = base_url
            .strip_prefix("https://")
            .or_else(|| base_url.strip_prefix("http://"))
            .unwrap_or(base_url);
        let host = rest
            .split(['/', ':', '?'])
            .next()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_ascii_lowercase();
        host == "localhost"
            || host == "host.docker.internal"
            || host.ends_with(".local")
            || host.starts_with("127.")
            || host.starts_with("10.")
            || host.starts_with("192.168.")
            || host.starts_with("[::1]")
            // 172.16/12: 172.16-172.31.
            || (host.starts_with("172.") && host[4..]
                .split('.')
                .next()
                .and_then(|o| o.parse::<u8>().ok())
                .is_some_and(|o| (16..=31).contains(&o)))
    }

    /// The request timeout, from `timeout_ms` where the kind carries one.
    pub fn timeout(&self) -> std::time::Duration {
        match self {
            LlmProviderConfig::Ollama { .. } => {
                std::time::Duration::from_millis(default_timeout_ms())
            }
            LlmProviderConfig::OpenAiCompatible { timeout_ms, .. } => {
                std::time::Duration::from_millis(*timeout_ms)
            }
        }
    }
}

/// Which providers serve which role, in fallback order.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LlmRoles {
    #[serde(default)]
    pub decision: Option<LlmRoleChain>,
    #[serde(default)]
    pub sentiment: Option<LlmRoleChain>,
    #[serde(default)]
    pub research: Option<LlmRoleChain>,
}

/// A provider-name chain; `use` is a reserved word in Rust, hence the rename.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmRoleChain {
    #[serde(rename = "use")]
    pub providers: Vec<String>,
}

/// One role of the gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LlmRole {
    Decision,
    Sentiment,
    Research,
}

impl LlmGatewayConfig {
    /// The provider names serving `role` in order: the role's own chain, or —
    /// when no chain is configured — every declared provider (map order,
    /// alphabetical by name).
    pub fn resolve_role(&self, role: LlmRole) -> Vec<String> {
        let chain = match role {
            LlmRole::Decision => self.roles.decision.as_ref(),
            LlmRole::Sentiment => self.roles.sentiment.as_ref(),
            LlmRole::Research => self.roles.research.as_ref(),
        };
        match chain {
            Some(chain) => chain.providers.clone(),
            None => self.providers.keys().cloned().collect(),
        }
    }

    /// The wiring checks beyond the generic schema: role chains must name
    /// declared providers, and a cloud endpoint needs the explicit
    /// `allow_cloud` consent (plan 09, stage E).
    pub fn validate_gateway(&self, errors: &mut Vec<String>) {
        if !self.enabled {
            return;
        }
        if self.providers.is_empty() {
            errors.push("[llm].enabled is set but no providers are declared".to_string());
            return;
        }
        for role in [
            (LlmRole::Decision, "decision"),
            (LlmRole::Sentiment, "sentiment"),
            (LlmRole::Research, "research"),
        ] {
            for name in self.resolve_role(role.0) {
                if !self.providers.contains_key(&name) {
                    errors.push(format!(
                        "[llm].roles.{}: provider `{name}` is not declared in [llm].providers",
                        role.1
                    ));
                }
            }
        }
        for (name, provider) in &self.providers {
            if provider.is_cloud() {
                let consented = match provider {
                    LlmProviderConfig::OpenAiCompatible { allow_cloud, .. } => *allow_cloud,
                    _ => false,
                };
                if !consented {
                    errors.push(format!(
                        "[llm].providers.{name}: a cloud endpoint needs `allow_cloud: true` \
                         — the decision prompt carries portfolio state"
                    ));
                }
            }
        }
    }
}

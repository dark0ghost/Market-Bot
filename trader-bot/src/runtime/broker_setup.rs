//! Broker initialization per account (Tinkoff/Finam/Mock).

use anyhow::{Result, anyhow};
use std::env;
use std::sync::Arc;

use t_invest_sdk::TInvestSdk;
use trader_bot::broker::t_invest_mcp;
use trader_bot::broker::{
    FinamBroker, FinamMcpBroker, MockBroker, TInvestMcpBroker, TinkoffBroker,
};
use trader_bot::config::{AccountConfig, Credential, SandboxConfig, WorkingMode};
use trader_bot::core::Broker;
use trader_bot::mcp::client::{McpClient, McpTransport};

/// A broker instance plus the raw Tinkoff SDK when one is available (Grid bots
/// and candle-history readers need it directly).
pub struct AccountBroker {
    pub broker: Arc<dyn Broker>,
    pub sdk: Option<TInvestSdk>,
}

pub async fn init_broker(
    account: &AccountConfig,
    cred: &Credential,
    mode: &WorkingMode,
    sandbox_cfg: Option<&SandboxConfig>,
) -> Result<AccountBroker> {
    let aid = account.account_id.clone().unwrap_or_default();
    match account.broker.as_str() {
        "tinkoff" | "t_invest_mcp" => {
            // The example config ships "YOUR_TINKOFF_API_TOKEN"; treat any such
            // placeholder as absent so the API_TOKEN env fallback still applies.
            let token = if cred.token.is_empty() || cred.token.starts_with("YOUR_") {
                env::var("API_TOKEN")
                    .map_err(|_| anyhow!("API_TOKEN not set and no token in config"))?
            } else {
                cred.token.clone()
            };
            let is_sandbox = matches!(mode, WorkingMode::Sandbox);
            let (open_account, pay_in_amount) = sandbox_cfg
                .map(|s| (s.open_account, s.pay_in_amount))
                .unwrap_or((false, 0.0));
            if account.broker == "t_invest_mcp" {
                // Hosted T-Invest MCP; mode picks the sandbox or the live endpoint.
                let endpoint = if is_sandbox {
                    t_invest_mcp::SANDBOX_URL
                } else {
                    t_invest_mcp::PROD_URL
                };
                let client = McpClient::connect(McpTransport::Http {
                    endpoint: endpoint.to_string(),
                    auth_header: token,
                })
                .await?;
                let sandbox_open = (is_sandbox && open_account).then_some(pay_in_amount);
                let broker = TInvestMcpBroker::new(
                    Arc::new(client),
                    account.account_id.clone(),
                    sandbox_open,
                )
                .await?;
                return Ok(AccountBroker {
                    broker: Arc::new(broker) as Arc<dyn Broker>,
                    sdk: None,
                });
            }
            let tb = TinkoffBroker::new(
                &token,
                account.account_id.clone(),
                is_sandbox,
                open_account,
                pay_in_amount,
            )
            .await?;
            let sdk = tb.sdk();
            let broker = Arc::new(tb) as Arc<dyn Broker>;
            Ok(AccountBroker {
                broker,
                sdk: Some(sdk),
            })
        }
        "finam" | "finam_mcp" => {
            // Finam has no sandbox endpoint: every order is real. Refuse rather
            // than silently trade live money under a sandbox config.
            if matches!(mode, WorkingMode::Sandbox) {
                return Err(anyhow!(
                    "Finam has no sandbox; account {} would trade real money. \
                     Use mode=production (demo account token) or broker=mock",
                    aid
                ));
            }
            let finam_cred = cred
                .additional_keys
                .as_ref()
                .and_then(|keys| keys.iter().find(|k| k.broker == "finam"))
                .ok_or_else(|| anyhow!("Finam creds not found for account {}", aid))?;
            let broker = if account.broker == "finam_mcp" {
                // Official Finam MCP server as a stdio child; version pinned so tool
                // schemas cannot change under us.
                let client = McpClient::connect(McpTransport::StdioChild {
                    command: "uvx".into(),
                    args: vec!["finam-mcp-server@0.2.0".into()],
                    env: [
                        ("FINAM_API_KEY".to_string(), finam_cred.api_key.clone()),
                        ("FINAM_ACCOUNT_ID".to_string(), aid.clone()),
                    ]
                    .into(),
                })
                .await?;
                Arc::new(FinamMcpBroker::new(Arc::new(client), aid.clone())) as Arc<dyn Broker>
            } else {
                Arc::new(FinamBroker::new(&finam_cred.api_key, aid.clone()).await?)
                    as Arc<dyn Broker>
            };
            Ok(AccountBroker { broker, sdk: None })
        }
        "mock" => {
            let broker = Arc::new(MockBroker::new(aid.clone(), 1_000_000.0)) as Arc<dyn Broker>;
            Ok(AccountBroker { broker, sdk: None })
        }
        other => Err(anyhow!(
            "Unsupported broker '{}' for account {}",
            other,
            aid
        )),
    }
}

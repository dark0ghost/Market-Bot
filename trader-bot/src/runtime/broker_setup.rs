//! Broker initialization per account (Tinkoff/Finam/Mock).

use anyhow::{Result, anyhow};
use std::env;
use std::sync::Arc;

use t_invest_sdk::TInvestSdk;
use trader_bot::broker::{FinamBroker, MockBroker, TinkoffBroker};
use trader_bot::config::{AccountConfig, Credential, SandboxConfig, WorkingMode};
use trader_bot::core::Broker;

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
        "tinkoff" => {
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
        "t_invest_mcp" => Err(anyhow!(
            "broker=t_invest_mcp is analysis-only (market data over MCP; \
             the MCP adapter carries no trading). \
             Use broker=tinkoff (gRPC SDK) for a trading T-Invest account"
        )),
        "finam" => {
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
            // Full REST broker: JWT auth + trading. The only supported way to
            // trade a Finam account — Finam MCP carries no account management
            // (owner report 2026-12-11); it stays an analysis-only data tool
            // (`FinamMcpData`).
            let broker = Arc::new(FinamBroker::new(&finam_cred.api_key, aid.clone()).await?)
                as Arc<dyn Broker>;
            Ok(AccountBroker { broker, sdk: None })
        }
        "finam_mcp" => Err(anyhow!(
            "broker=finam_mcp is analysis-only (market data/news over MCP; \
             Finam provides no account management over MCP). \
             Use broker=finam (REST) for a trading Finam account"
        )),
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

//! Strategy construction per account (Grid/AI/Interval/Momentum/MeanReversion).

use mb_config::{AccountConfig, StrategyType};
use mb_core::Strategy;
use mb_decision::agent::TradingAgent;
use mb_execution::GridStrategy;
use mb_strategy::{
    AiStrategy, IntervalStrategy, MeanReversionStrategy, MomentumStrategy, MultiStrategy,
};
use std::sync::Arc;

pub fn create_strategy(account: &AccountConfig, agent: Arc<TradingAgent>) -> Box<dyn Strategy> {
    let aid = account.account_id.clone().unwrap_or_default();
    let interval_size = account.strategy.parameters.interval_size.clone();
    let quantity_limit = account.strategy.parameters.quantity_limit;
    match &account.strategy.strategy {
        StrategyType::Grid => {
            let cfg =
                account
                    .strategy
                    .parameters
                    .grid_config
                    .clone()
                    .unwrap_or(mb_config::GridConfig {
                        lower_price: 100.0,
                        upper_price: 200.0,
                        grid_levels: 11,
                        order_size: 10,
                        grid_ratio: 0.5,
                        restart: Default::default(),
                    });
            Box::new(GridStrategy::new(cfg))
        }
        StrategyType::Ai => {
            let ai_cfg = account
                .strategy
                .parameters
                .ai_config
                .clone()
                .unwrap_or_default();
            Box::new(AiStrategy::new(aid, ai_cfg, agent))
        }
        StrategyType::Momentum => {
            let cfg = account
                .strategy
                .parameters
                .momentum_config
                .clone()
                .unwrap_or_default();
            Box::new(MomentumStrategy::with_config(
                cfg,
                interval_size,
                quantity_limit,
            ))
        }
        StrategyType::MeanReversion => {
            let cfg = account
                .strategy
                .parameters
                .mean_reversion_config
                .clone()
                .unwrap_or_default();
            Box::new(MeanReversionStrategy::with_config(
                cfg,
                interval_size,
                quantity_limit,
            ))
        }
        StrategyType::Interval => match account.strategy.parameters.interval_config.clone() {
            Some(cfg) => Box::new(IntervalStrategy::with_config(cfg)),
            None => Box::new(IntervalStrategy::new(interval_size, quantity_limit)),
        },
        StrategyType::Multi => Box::new(MultiStrategy::default_set(
            interval_size,
            quantity_limit,
            account.strategy.parameters.multi_strategies.clone(),
        )),
    }
}

/// `--replay <csv>`: backtest the first rule-based account on its first
/// enabled instrument and print the report. The LLM is never called.
pub async fn replay(cfg: &mb_config::TradingConfig, csv: &str) -> anyhow::Result<()> {
    use mb_backtest::{Costs, ReplayBroker, load_csv, run};

    let account = cfg
        .accounts
        .iter()
        .find(|a| crate::account_runner::rule_strategy_kind(a).is_some())
        .ok_or_else(|| {
            anyhow::anyhow!("--replay needs an interval/momentum/mean_reversion/multi account")
        })?;
    let instrument = account
        .instruments
        .iter()
        .find(|i| i.enabled)
        .ok_or_else(|| anyhow::anyhow!("account has no enabled instrument"))?;

    let agent = Arc::new(
        TradingAgent::new(
            Arc::new(llm_pipeline::OllamaProvider::default()),
            "replay".to_string(),
            None,
        )
        .expect("replay agent builds"),
    );
    let strategy = create_strategy(account, agent);
    let bars = load_csv(std::path::Path::new(csv), &instrument.ticker)?;
    let env_bps = |k: &str| std::env::var(k).ok().and_then(|v| v.parse().ok());
    // MOEX equities: ~5 bps broker fee, a few bps of slippage on liquid names.
    let costs = Costs {
        commission_bps: env_bps("REPLAY_COMMISSION_BPS").unwrap_or(5.0),
        slippage_bps: env_bps("REPLAY_SLIPPAGE_BPS").unwrap_or(5.0),
    };
    let cash = env_bps("REPLAY_CASH").unwrap_or(100_000.0);
    let min_confidence = account
        .strategy
        .parameters
        .ai_config
        .as_ref()
        .map(|c| c.min_confidence)
        .unwrap_or(0.6);

    log::info!(
        "Replay {} bars of {} with `{}`, cash {cash}, commission {} bps, slippage {} bps",
        bars.len(),
        instrument.ticker,
        strategy.name(),
        costs.commission_bps,
        costs.slippage_bps
    );
    let broker = ReplayBroker::new(bars, cash, costs);
    let report = run(
        &broker,
        strategy.as_ref(),
        instrument.max_position_pct,
        min_confidence,
        account.risk_management.as_ref(),
    )
    .await?;
    println!("{report}");
    Ok(())
}

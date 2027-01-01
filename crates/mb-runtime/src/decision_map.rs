//! Mapping between the supervisor ensemble's verdict and the agent-shaped
//! `TradingDecision` the rest of the pipeline understands.

use mb_core::{OrderAction, OrderType, Signal};
use mb_decision::agent::multi_agent::SupervisorDecision;
use mb_decision::agent::{self, Action, DecisionContext};

/// Turn a rule-based strategy [`Signal`] into the pipeline's `TradingDecision`.
///
/// SL/TP come from `risk_config` (the same percentages the rule-based agent uses);
/// when the config is absent the agent's defaults (3% / 10%) apply. Sizing is left
/// to `max_position_pct` — the confidence gate and the risk gate run downstream.
pub fn signal_to_decision(ctx: &DecisionContext, signal: &Signal) -> agent::TradingDecision {
    let price = if signal.price > 0.0 {
        signal.price
    } else {
        ctx.current_price
    };
    let action = match signal.action {
        OrderAction::Buy => Action::Buy,
        OrderAction::Sell => Action::Sell,
    };
    let (sl_pct, tp_pct) = ctx
        .risk_config
        .as_ref()
        .map(|c| c.sl_tp_fractions())
        .unwrap_or((0.03, 0.10));
    let (stop_loss, take_profit) = match action {
        Action::Buy => (positive(price, 1.0 - sl_pct), positive(price, 1.0 + tp_pct)),
        _ => (positive(price, 1.0 + sl_pct), positive(price, 1.0 - tp_pct)),
    };
    // Scheduled strategies (interval) carry an explicit order type and a fixed
    // lot count in the signal metadata; ordinary strategies keep the defaults.
    let order_type = signal
        .metadata
        .get("order_type")
        .map(|v| match v.as_str() {
            "Market" => OrderType::Market,
            _ => OrderType::Limit,
        })
        .unwrap_or_default();
    let fixed_quantity = signal
        .metadata
        .get("quantity")
        .and_then(|v| v.parse::<i32>().ok())
        .filter(|q| *q > 0);

    agent::TradingDecision {
        research_text: ctx
            .market_research
            .as_ref()
            .map(|r| r.prompt_text().to_string()),
        ticker: signal.ticker.clone(),
        action,
        confidence: signal.confidence,
        entry_price: (price > 0.0).then_some(price),
        position_size_pct: ctx.max_position_pct,
        stop_loss,
        take_profit,
        rationale: format!(
            "strategy `{}` signal: {:?} (conf {:.2})",
            signal.source, signal.action, signal.confidence
        ),
        risks: vec![],
        time_horizon: agent::TimeHorizon::Short,
        current_position: ctx.current_position.as_ref().map(|p| p.quantity),
        current_price: ctx.current_price,
        order_type,
        fixed_quantity,
        signal_computed_at: None,
    }
}

/// `Some(price * factor)` for a real price, `None` otherwise.
fn positive(price: f64, factor: f64) -> Option<f64> {
    (price > 0.0).then_some(price * factor)
}

pub fn supervisor_decision_to_trading(
    ctx: &DecisionContext,
    sd: SupervisorDecision,
) -> agent::TradingDecision {
    let price = ctx.current_price;
    let pct = |p: f64| (price > 0.0 && p > 0.0).then(|| price * p / 100.0);
    let (stop_loss, take_profit) = match sd.action {
        Action::Buy => (
            pct(sd.risk.stop_loss_pct).map(|d| price - d),
            pct(sd.risk.take_profit_pct).map(|d| price + d),
        ),
        Action::Sell => (
            pct(sd.risk.stop_loss_pct).map(|d| price + d),
            pct(sd.risk.take_profit_pct).map(|d| price - d),
        ),
        Action::Hold => (None, None),
    };

    agent::TradingDecision {
        order_type: OrderType::Limit,
        fixed_quantity: None,
        research_text: ctx
            .market_research
            .as_ref()
            .map(|r| r.prompt_text().to_string()),
        ticker: ctx.ticker.clone(),
        action: sd.action,
        confidence: sd.confidence,
        entry_price: (price > 0.0).then_some(price),
        position_size_pct: sd.risk.max_position_pct,
        stop_loss,
        take_profit,
        rationale: sd.final_rationale,
        risks: if sd.risk.rationale.is_empty() {
            vec![]
        } else {
            vec![sd.risk.rationale]
        },
        time_horizon: agent::TimeHorizon::Medium,
        current_position: ctx.current_position.as_ref().map(|p| p.quantity),
        current_price: price,
        signal_computed_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mb_analysis::MarketRegime;
    use mb_config::RiskManagementConfig;

    #[test]
    fn signal_levels_treat_config_as_percents() {
        let ctx = DecisionContext {
            drawdown_pct: None,
            ticker: "SBER".into(),
            company_name: "Sberbank".into(),
            current_price: 100.0,
            news_sentiment: None,
            technical_analysis: None,
            fundamental_analysis: None,
            available_balance: 100_000.0,
            current_position: None,
            risk_config: Some(RiskManagementConfig {
                max_loss_pct: 5.0,
                take_profit_pct: 10.0,
                stop_loss_pct: 3.0,
                max_open_positions: 3,
                min_balance_reserve: 0.0,
            }),
            max_position_pct: 0.15,
            market_regime: MarketRegime::Quiet,
            candles: vec![],
            market_research: None,
        };
        let signal = Signal {
            ticker: "SBER".into(),
            timestamp: chrono::Utc::now(),
            action: OrderAction::Buy,
            confidence: 0.7,
            price: 100.0,
            source: "momentum".into(),
            metadata: Default::default(),
        };
        let d = signal_to_decision(&ctx, &signal);
        assert!(
            (d.stop_loss.unwrap() - 97.0).abs() < 1e-9,
            "{:?}",
            d.stop_loss
        );
        assert!(
            (d.take_profit.unwrap() - 110.0).abs() < 1e-9,
            "{:?}",
            d.take_profit
        );
    }
}

//! Pure functions for converting a decision into an order quantity.

use mb_core::OrderType;
use mb_decision::agent::{self, Action};

/// Convert a decision into an order quantity (in units/lots).
///
/// * **Buy** — sized by portfolio value: `floor(balance * position_size_pct / price)`,
///   so a 15% allocation buys as many units as that share of the balance affords.
/// * **Sell** — liquidate the known current position when available; otherwise fall
///   back to value-based sizing.
/// * **Hold** — zero.
///
/// Returns `0` on non-positive price/balance or a non-positive allocation.
pub fn calc_order_quantity(
    action: &Action,
    balance: f64,
    price: f64,
    position_size_pct: f64,
    current_position: Option<i32>,
) -> i32 {
    match action {
        Action::Hold => return 0,
        Action::Sell => {
            if let Some(qty) = current_position {
                return qty.max(0);
            }
        }
        Action::Buy => {}
    }
    if price <= 0.0 || balance <= 0.0 {
        return 0;
    }
    let pct = position_size_pct.clamp(0.0, 1.0);
    let allocation = balance * pct;
    let qty = (allocation / price).floor();
    if qty.is_finite() && qty > 0.0 {
        qty as i32
    } else {
        0
    }
}

/// Convert a decision into a no-op HOLD recommendation (used when a pipeline failed).
pub fn hold_decision(ticker: &str, current_price: f64, rationale: &str) -> agent::TradingDecision {
    agent::TradingDecision {
        ticker: ticker.to_string(),
        action: Action::Hold,
        confidence: 0.0,
        entry_price: None,
        position_size_pct: 0.0,
        stop_loss: None,
        take_profit: None,
        rationale: rationale.to_string(),
        risks: vec![],
        time_horizon: agent::TimeHorizon::Medium,
        current_position: None,
        current_price,
        order_type: OrderType::Limit,
        fixed_quantity: None,
        research_text: None,
        signal_computed_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buy_quantity_is_sized_by_balance_and_price() {
        // 15% of 100_000 = 15_000; at price 200 → 75 units.
        assert_eq!(
            calc_order_quantity(&Action::Buy, 100_000.0, 200.0, 0.15, None),
            75
        );
    }

    #[test]
    fn buy_quantity_floors_partial_units() {
        assert_eq!(
            calc_order_quantity(&Action::Buy, 100_000.0, 300.0, 0.10, None),
            33
        );
    }

    #[test]
    fn buy_quantity_is_zero_when_allocation_below_one_unit() {
        assert_eq!(
            calc_order_quantity(&Action::Buy, 1_000.0, 50.0, 0.01, None),
            0
        );
    }

    #[test]
    fn zero_or_negative_inputs_yield_zero() {
        assert_eq!(calc_order_quantity(&Action::Buy, 0.0, 200.0, 0.15, None), 0);
        assert_eq!(
            calc_order_quantity(&Action::Buy, 100_000.0, 0.0, 0.15, None),
            0
        );
        assert_eq!(
            calc_order_quantity(&Action::Buy, 100_000.0, -5.0, 0.15, None),
            0
        );
    }

    #[test]
    fn pct_is_clamped_to_full_balance() {
        assert_eq!(
            calc_order_quantity(&Action::Buy, 100_000.0, 200.0, 5.0, None),
            500
        );
    }

    #[test]
    fn sell_liquidates_known_position() {
        assert_eq!(
            calc_order_quantity(&Action::Sell, 100_000.0, 200.0, 0.15, Some(42)),
            42
        );
    }

    #[test]
    fn sell_without_position_falls_back_to_value_sizing() {
        assert_eq!(
            calc_order_quantity(&Action::Sell, 100_000.0, 200.0, 0.15, None),
            75
        );
    }

    #[test]
    fn hold_is_always_zero() {
        assert_eq!(
            calc_order_quantity(&Action::Hold, 100_000.0, 200.0, 0.15, Some(10)),
            0
        );
    }
}

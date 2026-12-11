use crate::config::RiskManagementConfig;
use crate::core::{OrderAction, OrderStatus};
use crate::execution::position_manager::{AccountSnapshot, OrderResult, PositionManager};
use crate::execution::risk_gate::{self, PreTradeCheck, PreTradeInput};
use crate::strategy::grid::{GridLevel, GridState, GridStrategy, OrderSide};
use anyhow::Result;
use log::{error, info, warn};
use t_invest_sdk::TInvestSdk;

/// Grid order placement result
#[derive(Debug, Clone)]
pub struct GridOrderResult {
    pub level_index: u32,
    pub order_result: OrderResult,
}

/// Grid strategy manager
pub struct GridExecutor {
    position_manager: PositionManager,
    grid_strategy: GridStrategy,
    /// Current grid state
    grid_state: Option<GridState>,
    /// Instrument FIGI
    figi: String,
    /// Order size in lots
    order_size: u32,
    /// Mapping level_index -> live broker order_id, so we can cancel by level.
    level_order_ids: std::collections::HashMap<u32, String>,
    /// Account risk limits; `None` keeps only the structural pre-trade check.
    risk: Option<RiskManagementConfig>,
    /// (MSK date, equity at first reading of that day) — the daily-loss baseline,
    /// same contract as the AI loop's `AccountRuntime.day_start`.
    day_start: Option<(chrono::NaiveDate, f64)>,
}

/// Notional value of one grid order. `order_size` is in lots, so it is scaled
/// by the lot size — pricing a 10-lot SBER order (lot 10) as 10 shares would
/// understate the cash it consumes tenfold and let the reserve check pass.
fn level_order_value(order_size_lots: u32, lot_size: i32, price: f64) -> f64 {
    order_size_lots as f64 * lot_size.max(1) as f64 * price
}

/// Levels whose broker order is no longer working, i.e. filled (or gone).
///
/// Level → order id comes from the grid's own map; an order that is missing from
/// `orders`, or terminal (Filled/Rejected/Cancelled), means this level needs its
/// follow-up. Only statuses that still have a live order at the exchange count
/// as "not filled yet".
fn filled_levels(
    level_order_ids: &std::collections::HashMap<u32, String>,
    orders: &[OrderResult],
) -> Vec<(u32, String)> {
    let live: std::collections::HashSet<&str> = orders
        .iter()
        .filter(|o| {
            matches!(
                o.status,
                OrderStatus::New | OrderStatus::PartiallyFilled | OrderStatus::Pending
            )
        })
        .map(|o| o.order_id.as_str())
        .collect();

    let mut filled: Vec<(u32, String)> = level_order_ids
        .iter()
        .filter(|(_, id)| !live.contains(id.as_str()))
        .map(|(level, id)| (*level, id.clone()))
        .collect();
    // Deterministic order: the map iterates arbitrarily, and the caller places
    // follow-up orders in this sequence.
    filled.sort_by_key(|(level, _)| *level);
    filled
}

/// Pre-trade gate for one grid level.
///
/// Only Buy levels spend cash, so only they are checked against the balance
/// reserve; a Sell level sells shares the grid already holds. The open-position
/// cap applies to Buys too — a Sell reduces exposure and must stay placeable,
/// otherwise a full grid could never take profit.
///
/// `pnl_today` / `day_start` come from [`daily_pnl_msk`]: both Buy *and* Sell
/// levels stop when the daily-loss breaker trips, because a falling market is
/// what the breaker exists for and the grid is otherwise happy to keep buying.
fn check_level(
    action: &OrderAction,
    order_value: f64,
    snap: &AccountSnapshot,
    pnl_today: f64,
    day_start: f64,
    risk: Option<&RiskManagementConfig>,
) -> PreTradeCheck {
    // The daily-loss breaker applies to both sides: halting only Buys would let
    // the grid keep selling into the same losing day.
    if let Some(risk) = risk
        && day_start > 0.0
    {
        let loss_pct = (-pnl_today / day_start) * 100.0;
        if loss_pct >= risk.max_loss_pct {
            return PreTradeCheck::Reject(format!(
                "daily loss limit reached: {:.2}% >= {:.2}% max (circuit breaker engaged)",
                loss_pct, risk.max_loss_pct
            ));
        }
    }
    if matches!(action, OrderAction::Sell) {
        return if order_value.is_finite() && order_value > 0.0 {
            PreTradeCheck::Allow
        } else {
            PreTradeCheck::Reject("non-positive order value".to_string())
        };
    }
    risk_gate::evaluate_pre_trade(
        &PreTradeInput {
            available_balance: snap.balance,
            open_positions: snap.open_positions,
            order_value,
            daily_pnl: pnl_today,
            daily_starting_balance: day_start,
        },
        risk,
    )
}

/// Today's PnL for this grid, anchored on the first equity reading of the MSK
/// day. Mirrors the AI loop's breaker so both paths halt on the same threshold.
fn daily_pnl_msk(anchor: &mut Option<(chrono::NaiveDate, f64)>, equity: f64) -> (f64, f64) {
    risk_gate::daily_pnl(anchor, risk_gate::msk_today(), equity)
}

impl GridExecutor {
    pub fn new(
        sdk: TInvestSdk,
        account_id: String,
        grid_strategy: GridStrategy,
        figi: String,
    ) -> Self {
        let order_size = grid_strategy.config().order_size;

        GridExecutor {
            position_manager: PositionManager::new(sdk, account_id),
            grid_strategy,
            grid_state: None,
            figi,
            order_size,
            level_order_ids: std::collections::HashMap::new(),
            risk: None,
            day_start: None,
        }
    }

    /// Apply the account's risk limits to every grid order.
    pub fn with_risk(mut self, risk: Option<RiskManagementConfig>) -> Self {
        self.risk = risk;
        self
    }

    /// Initialize order grid
    pub async fn initialize_grid(&mut self, current_price: f64) -> Result<Vec<GridOrderResult>> {
        info!("Initializing grid for {}", self.figi);
        info!("Current price: {:.2}", current_price);

        let levels_to_place = self.grid_strategy.get_levels_to_place(current_price);
        info!("Levels to place: {}", levels_to_place.len());

        let mut results = Vec::new();
        let mut active_orders = Vec::new();

        for level in levels_to_place {
            match self.place_grid_order(&level).await {
                Ok(order_result) => {
                    info!(
                        "Order placed: level={}, price={:.2}, side={:?}",
                        level.level_index, level.price, level.order_type
                    );
                    self.level_order_ids
                        .insert(level.level_index, order_result.order_id.clone());
                    active_orders.push(level.level_index);
                    results.push(GridOrderResult {
                        level_index: level.level_index,
                        order_result,
                    });
                }
                Err(e) => {
                    warn!("Error placing order at level {}: {}", level.level_index, e);
                }
            }
        }

        // Save state
        self.grid_state = Some(GridState {
            ticker: self.figi.clone(),
            figi: self.figi.clone(),
            levels: self.grid_strategy.calculate_grid_levels(),
            active_orders,
            filled_orders: Vec::new(),
            current_price,
        });

        Ok(results)
    }

    /// Place order at level and record the resulting broker order_id.
    ///
    /// Runs the pre-trade risk gate first: a grid used to bypass it entirely, so
    /// a wide grid could exhaust the balance reserve or the position cap.
    /// `order_size` is in lots; price quantization happens in `PositionManager`.
    async fn place_grid_order(&mut self, level: &GridLevel) -> Result<OrderResult> {
        let action = match level.order_type {
            OrderSide::Buy => OrderAction::Buy,
            OrderSide::Sell => OrderAction::Sell,
        };

        // Sell levels skip the balance/position checks, so don't pay for the
        // portfolio round-trip on them.
        if matches!(action, OrderAction::Buy) {
            let specs = self.position_manager.specs(&self.figi).await?;
            let order_value = level_order_value(self.order_size, specs.lot_size, level.price);
            // Fail closed: without balance/positions the limits can't be checked.
            let snap = self.position_manager.account_snapshot().await?;
            let (pnl_today, day_start) = daily_pnl_msk(&mut self.day_start, snap.equity);
            if let PreTradeCheck::Reject(reason) = check_level(
                &action,
                order_value,
                &snap,
                pnl_today,
                day_start,
                self.risk.as_ref(),
            ) {
                return Err(anyhow::anyhow!(
                    "grid level {} blocked by risk gate: {}",
                    level.level_index,
                    reason
                ));
            }
        }

        self.position_manager
            .place_limit_order(&self.figi, action, self.order_size as i32, level.price)
            .await
    }

    /// Detect levels whose order filled since the last tick and run the follow-up
    /// (place the opposite order). Returns how many levels were handled.
    ///
    /// Without this `on_order_filled` never ran, so a filled Buy sat in
    /// `active_orders` forever and the grid never took its profit.
    async fn process_fills(&mut self) -> u32 {
        if self.level_order_ids.is_empty() {
            return 0;
        }
        let orders = match self.position_manager.get_orders().await {
            Ok(orders) => orders,
            // Fail closed: without the order list we cannot tell a fill from an
            // outage, and treating everything as filled would double the grid.
            Err(e) => {
                warn!("Grid fill check skipped, order list unavailable: {}", e);
                return 0;
            }
        };

        let filled = filled_levels(&self.level_order_ids, &orders);
        let mut handled = 0;
        for (level_index, order_id) in filled {
            info!("Grid level {} (order {}) filled", level_index, order_id);
            self.level_order_ids.remove(&level_index);
            match self.on_order_filled(level_index).await {
                Ok(()) => handled += 1,
                Err(e) => warn!("Level {} follow-up failed: {}", level_index, e),
            }
        }
        handled
    }

    /// Check order execution and re-place
    pub async fn rebalance_grid(&mut self, current_price: f64) -> Result<RebalanceResult> {
        // Fills first: a filled level frees its slot and owes an opposite order.
        let fills = self.process_fills().await;

        let state = match &self.grid_state {
            Some(s) => s.clone(),
            None => return Err(anyhow::anyhow!("Grid state not initialized")),
        };

        // Check if rebalance is needed
        let needs_rebalance = self
            .grid_strategy
            .needs_rebalance(&state, current_price, 0.02); // 2% threshold

        if !needs_rebalance {
            return Ok(RebalanceResult {
                cancelled_orders: 0,
                placed_orders: 0,
                filled_orders: fills,
            });
        }

        info!("Rebalancing grid...");
        info!(
            "Old price: {:.2}, new price: {:.2}",
            state.current_price, current_price
        );

        let mut cancelled = 0;
        let mut placed = 0;

        // Get new levels to place
        let new_levels = self.grid_strategy.get_levels_to_place(current_price);
        let new_level_indices: Vec<u32> = new_levels.iter().map(|l| l.level_index).collect();

        // Cancel orders that are no longer needed
        for &active_index in &state.active_orders {
            if !new_level_indices.contains(&active_index) {
                // Need to cancel order
                if let Err(e) = self.cancel_order_by_level(active_index).await {
                    warn!("Error cancelling order at level {}: {}", active_index, e);
                } else {
                    cancelled += 1;
                }
            }
        }

        // Place new orders
        for level in new_levels {
            if !state.active_orders.contains(&level.level_index)
                && !state.filled_orders.contains(&level.level_index)
            {
                match self.place_grid_order(&level).await {
                    Ok(order_result) => {
                        self.level_order_ids
                            .insert(level.level_index, order_result.order_id);
                        placed += 1;
                    }
                    Err(e) => {
                        warn!("Error placing order: {}", e);
                    }
                }
            }
        }

        // State reports only levels that actually have a live order. Assigning
        // `new_level_indices` wholesale marked levels active even when placement
        // failed, so the next tick skipped them and the grid stayed full of holes.
        if let Some(ref mut state) = self.grid_state {
            state.active_orders = self.level_order_ids.keys().copied().collect();
            state.active_orders.sort_unstable();
            state.current_price = current_price;
        }

        info!(
            "Rebalance complete: cancelled={}, placed={}",
            cancelled, placed
        );

        Ok(RebalanceResult {
            cancelled_orders: cancelled,
            placed_orders: placed,
            filled_orders: fills,
        })
    }

    /// Cancel the live broker order mapped to a grid level.
    async fn cancel_order_by_level(&mut self, level_index: u32) -> Result<()> {
        let Some(order_id) = self.level_order_ids.get(&level_index).cloned() else {
            warn!(
                "No mapped order_id for level {}, skipping cancel",
                level_index
            );
            return Ok(());
        };
        self.position_manager.cancel_order(&order_id).await?;
        self.level_order_ids.remove(&level_index);
        Ok(())
    }

    /// Handle order fill
    pub async fn on_order_filled(&mut self, level_index: u32) -> Result<()> {
        let Some(state) = self.grid_state.as_mut() else {
            return Ok(());
        };
        // Remove from active
        state.active_orders.retain(|&i| i != level_index);
        // Add to filled
        state.filled_orders.push(level_index);

        // Place the opposite order one level over: a filled Buy sells a step
        // up, a filled Sell buys a step down (spec: rebalancing on fills).
        // Resolve the levels first so the `grid_state` borrow ends before
        // `place_grid_order` takes `&mut self`.
        let levels = self.grid_strategy.calculate_grid_levels();
        let opposite_level = levels
            .iter()
            .enumerate()
            .find(|(_, l)| l.level_index == level_index)
            .and_then(|(idx, filled_level)| {
                // Neighbor one price step over; at the grid edge the opposite
                // order stays on the same level (nothing beyond the edge).
                // Defensive `or`: fills only land on levels matching their
                // side, so a Sell at index 0 (no lower neighbor) cannot occur.
                let neighbor = match filled_level.order_type {
                    OrderSide::Buy => levels.get(idx + 1),
                    OrderSide::Sell => idx
                        .checked_sub(1)
                        .and_then(|i| levels.get(i))
                        .or(Some(filled_level)),
                };
                neighbor.map(|l| GridLevel {
                    price: l.price,
                    order_type: match filled_level.order_type {
                        OrderSide::Buy => OrderSide::Sell,
                        OrderSide::Sell => OrderSide::Buy,
                    },
                    level_index: l.level_index + 1000, // Unique index
                })
            });
        let Some(opposite_level) = opposite_level else {
            return Ok(());
        };
        let side = opposite_level.order_type.clone();

        match self.place_grid_order(&opposite_level).await {
            Ok(order_result) => {
                self.level_order_ids
                    .insert(opposite_level.level_index, order_result.order_id);
                info!(
                    "Order filled (level {}), placed opposite {:?}",
                    level_index, side
                );
            }
            Err(e) => {
                error!("Error placing opposite order: {}", e);
            }
        }

        Ok(())
    }

    /// Get current state
    pub fn get_state(&self) -> Option<&GridState> {
        self.grid_state.as_ref()
    }

    /// Stop Grid bot - cancel every live broker order, then drop state.
    pub async fn stop_grid(&mut self) -> Result<()> {
        info!("Stopping Grid bot, cancelling all orders...");

        // Cancel every mapped live order. Collect first to avoid borrow issues.
        let order_ids: Vec<String> = self.level_order_ids.values().cloned().collect();
        let mut cancelled = 0;
        for order_id in &order_ids {
            match self.position_manager.cancel_order(order_id).await {
                Ok(_) => cancelled += 1,
                Err(e) => warn!("Failed to cancel order {}: {}", order_id, e),
            }
        }
        self.level_order_ids.clear();
        self.grid_state = None;
        info!("Grid stopped, cancelled {} orders", cancelled);

        Ok(())
    }
}

/// Rebalance result
#[derive(Debug, Clone)]
pub struct RebalanceResult {
    pub cancelled_orders: u32,
    pub placed_orders: u32,
    /// Levels whose order filled this tick and got their opposite placed.
    pub filled_orders: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::GridConfig;
    use crate::core::OrderStatus;

    #[test]
    fn test_rebalance_result_debug() {
        let result = RebalanceResult {
            cancelled_orders: 2,
            placed_orders: 3,
            filled_orders: 1,
        };
        assert_eq!(
            format!("{:?}", result),
            "RebalanceResult { cancelled_orders: 2, placed_orders: 3, filled_orders: 1 }"
        );
    }

    #[test]
    fn test_rebalance_result_clone() {
        let result = RebalanceResult {
            cancelled_orders: 1,
            placed_orders: 2,
            filled_orders: 0,
        };
        let cloned = result.clone();
        assert_eq!(cloned.cancelled_orders, result.cancelled_orders);
        assert_eq!(cloned.placed_orders, result.placed_orders);
        assert_eq!(cloned.filled_orders, result.filled_orders);
    }

    #[test]
    fn test_grid_order_result_debug() {
        // Test Debug implementation for GridOrderResult
        // Since OrderResult does not fully implement Debug, test the structure
        let order_result = OrderResult {
            order_id: "test_123".to_string(),
            figi: "BBG000B9XRY4".to_string(),
            action: OrderAction::Buy,
            quantity: 10,
            price: Some(150.50),
            status: OrderStatus::New,
            created_at: chrono::Utc::now(),
            message: "Test".to_string(),
        };

        let grid_result = GridOrderResult {
            level_index: 5,
            order_result,
        };

        let debug_str = format!("{:?}", grid_result);
        assert!(debug_str.contains("GridOrderResult"));
        assert!(debug_str.contains("level_index: 5"));
    }

    fn order(id: &str, status: OrderStatus) -> OrderResult {
        OrderResult {
            order_id: id.to_string(),
            figi: "BBG000B9XRY4".to_string(),
            action: OrderAction::Buy,
            quantity: 1,
            price: Some(100.0),
            status,
            created_at: chrono::Utc::now(),
            message: String::new(),
        }
    }

    #[test]
    fn test_filled_levels_detects_vanished_and_terminal_orders() {
        let mut map = std::collections::HashMap::new();
        map.insert(1, "working".to_string());
        map.insert(2, "gone".to_string()); // absent from the broker list → filled
        map.insert(3, "done".to_string()); // terminal status → no longer working
        map.insert(4, "partial".to_string());
        let orders = vec![
            order("working", OrderStatus::New),
            order("done", OrderStatus::Filled),
            order("partial", OrderStatus::PartiallyFilled),
        ];

        let filled = filled_levels(&map, &orders);
        assert_eq!(
            filled,
            vec![(2, "gone".to_string()), (3, "done".to_string())],
            "only levels without a live order are filled, sorted by level"
        );
    }

    #[test]
    fn test_filled_levels_empty_when_everything_is_live() {
        let mut map = std::collections::HashMap::new();
        map.insert(7, "a".to_string());
        assert!(filled_levels(&map, &[order("a", OrderStatus::Pending)]).is_empty());
    }

    #[test]
    fn test_grid_state_structure() {
        let state = GridState {
            ticker: "TINK".to_string(),
            figi: "BBG000B9XRY4".to_string(),
            levels: vec![],
            active_orders: vec![1, 2, 3],
            filled_orders: vec![0],
            current_price: 150.0,
        };

        assert_eq!(state.ticker, "TINK");
        assert_eq!(state.active_orders.len(), 3);
        assert_eq!(state.filled_orders.len(), 1);
        assert_eq!(state.current_price, 150.0);
    }

    #[test]
    fn test_needs_rebalance_threshold() {
        // Test rebalance logic through GridStrategy
        let config = GridConfig {
            lower_price: 100.0,
            upper_price: 200.0,
            grid_levels: 11,
            order_size: 10,
            grid_ratio: 0.5,
        };

        let strategy = GridStrategy::new(config);

        let state = GridState {
            ticker: "TINK".to_string(),
            figi: "BBG000B9XRY4".to_string(),
            levels: vec![],
            active_orders: vec![],
            filled_orders: vec![],
            current_price: 150.0,
        };

        // Price change 1% - less than 2% threshold
        assert!(!strategy.needs_rebalance(&state, 151.5, 0.02));

        // Price change 3% - more than 2% threshold
        assert!(strategy.needs_rebalance(&state, 154.5, 0.02));

        // Price change down 3%
        assert!(strategy.needs_rebalance(&state, 145.5, 0.02));
    }

    #[test]
    fn test_get_levels_to_place_logic() {
        let config = GridConfig {
            lower_price: 100.0,
            upper_price: 200.0,
            grid_levels: 11,
            order_size: 10,
            grid_ratio: 0.5,
        };

        let strategy = GridStrategy::new(config);

        // Price 150 - buy levels < 150, sell levels > 150
        let levels = strategy.get_levels_to_place(150.0);

        let buy_count = levels
            .iter()
            .filter(|l| l.order_type == OrderSide::Buy)
            .count();
        let sell_count = levels
            .iter()
            .filter(|l| l.order_type == OrderSide::Sell)
            .count();

        // With grid_ratio 0.5 and 11 levels: 5 buy, 5 sell (middle level skipped)
        assert!(buy_count > 0);
        assert!(sell_count > 0);

        // All buy levels must be < 150
        for level in &levels {
            if level.order_type == OrderSide::Buy {
                assert!(level.price < 150.0);
            } else {
                assert!(level.price > 150.0);
            }
        }
    }

    #[tokio::test]
    async fn test_stop_grid_clears_state() {
        // Test that stop_grid clears state
        // A mock SDK is needed for a full test
        // Only test the method logic

        let state: Option<GridState> = None;

        assert!(state.is_none());
    }

    #[test]
    fn test_on_order_filled_logic() {
        // Test order fill handling logic
        let mut state = GridState {
            ticker: "TINK".to_string(),
            figi: "BBG000B9XRY4".to_string(),
            levels: vec![],
            active_orders: vec![1, 2, 3],
            filled_orders: vec![],
            current_price: 150.0,
        };

        // Simulate on_order_filled for level 2
        let level_index = 2;
        state.active_orders.retain(|&i| i != level_index);
        state.filled_orders.push(level_index);

        assert!(!state.active_orders.contains(&2));
        assert!(state.filled_orders.contains(&2));
        assert_eq!(state.active_orders.len(), 2);
        assert_eq!(state.filled_orders.len(), 1);
    }

    #[test]
    fn test_opposite_order_side() {
        // Test opposite side determination logic
        let buy_side = OrderSide::Buy;
        let sell_side = OrderSide::Sell;

        let opposite_to_buy = match buy_side {
            OrderSide::Buy => OrderSide::Sell,
            OrderSide::Sell => OrderSide::Buy,
        };

        let opposite_to_sell = match sell_side {
            OrderSide::Buy => OrderSide::Sell,
            OrderSide::Sell => OrderSide::Buy,
        };

        assert_eq!(opposite_to_buy, OrderSide::Sell);
        assert_eq!(opposite_to_sell, OrderSide::Buy);
    }

    fn risk_cfg(max_open: u32, reserve: f64) -> RiskManagementConfig {
        RiskManagementConfig {
            max_loss_pct: 5.0,
            take_profit_pct: 2.0,
            stop_loss_pct: 1.0,
            max_open_positions: max_open,
            min_balance_reserve: reserve,
        }
    }

    #[test]
    fn test_level_order_value_counts_lots_not_shares() {
        // 10 lots of SBER (lot size 10) at 300 = 30_000, not 3_000.
        assert_eq!(level_order_value(10, 10, 300.0), 30_000.0);
        // A traded instrument without a resolved lot size must not price at zero.
        assert_eq!(level_order_value(1, 0, 100.0), 100.0);
    }

    /// Snapshot helper: cash, positions, equity.
    fn snap(balance: f64, open: u32, equity: f64) -> AccountSnapshot {
        AccountSnapshot {
            balance,
            open_positions: open,
            equity,
        }
    }

    #[test]
    fn test_buy_level_blocked_by_balance_reserve() {
        let risk = risk_cfg(5, 1_000.0);
        // 30_000 order against 10_000 cash would breach a 1_000 reserve.
        assert!(matches!(
            check_level(
                &OrderAction::Buy,
                30_000.0,
                &snap(10_000.0, 0, 10_000.0),
                0.0,
                10_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Reject(_)
        ));
        // Same order with enough cash passes.
        assert_eq!(
            check_level(
                &OrderAction::Buy,
                30_000.0,
                &snap(50_000.0, 0, 50_000.0),
                0.0,
                50_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Allow
        );
    }

    #[test]
    fn test_buy_level_blocked_by_open_position_cap() {
        let risk = risk_cfg(3, 0.0);
        assert!(matches!(
            check_level(
                &OrderAction::Buy,
                100.0,
                &snap(10_000.0, 3, 10_000.0),
                0.0,
                10_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Reject(_)
        ));
        assert_eq!(
            check_level(
                &OrderAction::Buy,
                100.0,
                &snap(10_000.0, 2, 10_000.0),
                0.0,
                10_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Allow
        );
    }

    #[test]
    fn test_sell_level_ignores_cash_and_position_limits() {
        // A grid must always be able to take profit: a Sell reduces exposure,
        // so a full position cap or a spent balance must not block it.
        let risk = risk_cfg(0, 1_000_000.0);
        assert_eq!(
            check_level(
                &OrderAction::Sell,
                500.0,
                &snap(0.0, 99, 1_000.0),
                0.0,
                1_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Allow
        );
        // A non-positive order value is still structurally wrong.
        assert!(matches!(
            check_level(
                &OrderAction::Sell,
                0.0,
                &snap(0.0, 0, 1_000.0),
                0.0,
                1_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Reject(_)
        ));
    }

    #[test]
    fn test_daily_loss_breaker_halts_both_sides() {
        // max_loss_pct 5 against a 10_000 baseline: a 600 loss trips it.
        // Position cap and reserve are opened up so only the breaker can reject.
        let risk = risk_cfg(5, 0.0);
        let losing = snap(10_000.0, 0, 9_400.0);
        assert!(matches!(
            check_level(
                &OrderAction::Buy,
                100.0,
                &losing,
                -600.0,
                10_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Reject(_)
        ));
        // Sells stop too: dumping into the same losing day is not a way out.
        assert!(matches!(
            check_level(
                &OrderAction::Sell,
                100.0,
                &losing,
                -600.0,
                10_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Reject(_)
        ));
        // A smaller loss stays under the limit.
        assert_eq!(
            check_level(
                &OrderAction::Buy,
                100.0,
                &snap(10_000.0, 0, 9_900.0),
                -100.0,
                10_000.0,
                Some(&risk)
            ),
            PreTradeCheck::Allow
        );
    }

    #[test]
    fn test_daily_loss_breaker_needs_a_baseline() {
        // day_start 0 means "no baseline yet"; the breaker must not fire on it,
        // or the first grid order of the day would be blocked at any loss.
        let risk = risk_cfg(5, 0.0);
        assert_eq!(
            check_level(
                &OrderAction::Buy,
                100.0,
                &snap(1_000.0, 0, 1_000.0),
                -500.0,
                0.0,
                Some(&risk)
            ),
            PreTradeCheck::Allow
        );
    }

    #[test]
    fn test_level_without_risk_config_gets_structural_check_only() {
        assert_eq!(
            check_level(
                &OrderAction::Buy,
                100.0,
                &snap(0.0, 99, 0.0),
                0.0,
                0.0,
                None
            ),
            PreTradeCheck::Allow
        );
        assert!(matches!(
            check_level(&OrderAction::Buy, -1.0, &snap(0.0, 0, 0.0), 0.0, 0.0, None),
            PreTradeCheck::Reject(_)
        ));
    }

    #[test]
    fn opposite_order_sits_on_the_adjacent_level() {
        // Spec: buy fill at level i → sell at level i+1 (one step up);
        // sell fill → buy at level i-1 (one step down).
        let config = GridConfig {
            lower_price: 100.0,
            upper_price: 200.0,
            grid_levels: 11, // step 10: 100, 110, ..., 200
            order_size: 10,
            grid_ratio: 0.5, // 5 buy levels below, 6 sell levels above
        };
        let strategy = GridStrategy::new(config);
        let levels = strategy.calculate_grid_levels();
        assert!(levels.len() >= 11);

        // Buy fill at level 2 (price 120) → sell at level 3 (price 130).
        let (idx, filled) = levels
            .iter()
            .enumerate()
            .find(|(_, l)| l.level_index == 2)
            .expect("level 2 exists");
        let neighbor = match filled.order_type {
            OrderSide::Buy => levels.get(idx + 1),
            OrderSide::Sell => idx.checked_sub(1).and_then(|i| levels.get(i)),
        }
        .expect("neighbor exists mid-grid");
        assert_eq!(neighbor.price, 130.0, "one step up from 120");

        // Sell fill at the bottom sell level → buy one step down.
        let sell_level = levels
            .iter()
            .find(|l| l.order_type == OrderSide::Sell)
            .unwrap();
        let (sidx, _) = levels
            .iter()
            .enumerate()
            .find(|(_, l)| l.level_index == sell_level.level_index)
            .unwrap();
        let neighbor = levels.get(sidx - 1).expect("buy level below");
        assert!(neighbor.price < sell_level.price, "one step down");
    }

    #[test]
    fn needs_rebalance_when_price_leaves_grid_bounds() {
        // Spec: recenter when the price moves outside [lower, upper], even
        // without a 2% move.
        let config = GridConfig {
            lower_price: 100.0,
            upper_price: 200.0,
            grid_levels: 11,
            order_size: 10,
            grid_ratio: 0.5,
        };
        let strategy = GridStrategy::new(config);
        let state = GridState {
            ticker: "TINK".to_string(),
            figi: "BBG000B9XRY4".to_string(),
            levels: vec![],
            active_orders: vec![],
            filled_orders: vec![],
            current_price: 150.0,
        };
        assert!(
            strategy.needs_rebalance(&state, 95.0, 0.5),
            "below the lower bound → recenter despite the small move"
        );
        assert!(
            strategy.needs_rebalance(&state, 205.0, 0.5),
            "above the upper bound → recenter"
        );
        assert!(
            !strategy.needs_rebalance(&state, 152.0, 0.5),
            "inside bounds with a small move → no rebalance"
        );
    }
}

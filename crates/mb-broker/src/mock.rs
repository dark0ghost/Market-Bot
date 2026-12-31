use anyhow::Result;
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

use mb_core::*;

/// Fill behavior for market orders (spec: immediate, delayed, partial).
#[derive(Debug, Clone, Copy, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub enum FillMode {
    /// Fill at once (default, matches `MockBroker::new`).
    #[default]
    Immediate,
    /// Fill after `events` subsequent market-data events.
    Delayed(u32),
    /// Fill `ratio` of the quantity now ([0, 1]); the rest keeps waiting.
    Partial(f64),
}

/// Test scenario for the mock broker (spec: configurable market scenarios).
///
/// Everything is opt-in: a plain `MockBroker::new` behaves exactly as before.
/// Randomness (error injection) is a seeded xorshift64*, so the same seed
/// produces identical behavior — spec: determinism.
#[derive(Debug, Clone, PartialEq)]
pub struct MockScenario {
    /// Price series: every market-data call steps to the next price; the last
    /// price repeats once the series is exhausted.
    pub price_series: Vec<f64>,
    /// Seed for injected randomness.
    pub seed: u64,
    /// Market-order fill behavior.
    pub fill_mode: FillMode,
    /// Probability [0..1] that a broker call fails with an injected error.
    pub error_rate: f64,
    /// Synthetic order-book spread in basis points, quoted as the FULL
    /// ask−bid width (default 20 ≈ ±0.1%).
    pub spread_bps: f64,
}

impl Default for MockScenario {
    fn default() -> Self {
        MockScenario {
            price_series: Vec::new(),
            seed: 0x9E37_79B9_7F4A_7C15,
            fill_mode: FillMode::Immediate,
            error_rate: 0.0,
            spread_bps: 20.0,
        }
    }
}

/// A market order counting down market-data events to its fill.
#[derive(Debug, Clone)]
struct DelayedOrder {
    order: RestingOrder,
    remaining_events: u32,
}

/// A working limit or stop order resting in the book until the price crosses.
#[derive(Debug, Clone)]
struct RestingOrder {
    order_id: String,
    request: OrderRequest,
    /// Limit price for limit orders.
    limit_price: Option<f64>,
    /// Activation price for stop / stop-limit orders.
    stop_price: Option<f64>,
    /// StopLoss or TakeProfit, for the direction the trigger checks.
    stop_kind: Option<StopOrderKind>,
    created_at: DateTime<Utc>,
    /// Remaining quantity (partial fills reduce it).
    remaining: i32,
}

/// In-memory mock broker for backtesting and testing.
pub struct MockBroker {
    name: String,
    account_id: String,
    state: Arc<Mutex<MockState>>,
}

struct MockState {
    balance: f64,
    positions: HashMap<String, PositionView>,
    orders: Vec<OrderResponse>,
    candles_map: HashMap<String, Vec<Candle>>,
    price_map: HashMap<String, f64>,
    /// Opt-in scenario; `None` keeps the plain behavior.
    scenario: Option<MockScenario>,
    /// Index into the scenario price series.
    series_index: usize,
    /// xorshift state for deterministic injected randomness.
    rng: u64,
    /// Resting limit / stop orders.
    resting: Vec<RestingOrder>,
    /// Market orders waiting for `Delayed(n)` fill events, keyed by order id.
    delayed: HashMap<String, DelayedOrder>,
    /// Virtual clock: `created_at` and candle windows use it. Advanced with
    /// [`MockBroker::advance_days`].
    virtual_now: DateTime<Utc>,
}

impl MockBroker {
    pub fn new(account_id: String, initial_balance: f64) -> Self {
        MockBroker {
            name: format!("mock_{}", account_id),
            account_id,
            state: Arc::new(Mutex::new(MockState {
                balance: initial_balance,
                positions: HashMap::new(),
                orders: Vec::new(),
                candles_map: HashMap::new(),
                price_map: HashMap::new(),
                scenario: None,
                series_index: 0,
                rng: 0x9E37_79B9_7F4A_7C15,
                resting: Vec::new(),
                delayed: HashMap::new(),
                virtual_now: Utc::now(),
            })),
        }
    }

    /// Turn the scenario on. Randomness is seeded from the scenario, so two
    /// brokers with the same scenario behave identically (spec: determinism).
    pub fn with_scenario(account_id: String, initial_balance: f64, scenario: MockScenario) -> Self {
        let broker = MockBroker::new(account_id, initial_balance);
        // The constructor runs before any task exists, so the lock is free.
        let mut guard = broker
            .state
            .try_lock()
            .expect("mock state lock free at construction");
        guard.rng = scenario.seed;
        guard.scenario = Some(scenario);
        drop(guard);
        broker
    }

    /// Advance the virtual clock; candle queries then return the new window
    /// (spec: fast-forward time).
    pub async fn advance_days(&self, days: f64) {
        let mut state = self.state.lock().await;
        state.virtual_now += chrono::Duration::days(days.round() as i64);
        // Price events also evaluate resting orders.
        Self::evaluate_resting(&mut state);
    }

    /// Deterministic xorshift64* step in [0, 1).
    fn next_random(state: &mut MockState) -> f64 {
        let mut x = state.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        state.rng = x;
        let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D);
        ((v >> 11) as f64) / ((1u64 << 53) as f64)
    }

    /// Injected error per the scenario `error_rate`.
    fn maybe_inject_error(state: &mut MockState) -> Result<()> {
        let rate = match state.scenario.as_ref() {
            Some(s) => s.error_rate,
            None => 0.0,
        };
        if rate <= 0.0 {
            return Ok(());
        }
        let roll = Self::next_random(state);
        if roll < rate {
            anyhow::bail!("injected error (rate {:.2})", rate);
        }
        Ok(())
    }

    /// Step the scenario price series (a market-data event) for `instrument`.
    fn advance_series(state: &mut MockState, instrument: &str) {
        let (price, next_index) = match state.scenario.as_ref() {
            Some(s) if !s.price_series.is_empty() => {
                let idx = state.series_index.min(s.price_series.len() - 1);
                let next = (state.series_index + 1).min(s.price_series.len() - 1);
                (s.price_series[idx], next)
            }
            _ => return,
        };
        state.series_index = next_index;
        state.price_map.insert(instrument.to_string(), price);
        if let Some(pos) = state.positions.get_mut(instrument) {
            pos.current_price = price;
            pos.pnl = (price - pos.average_price) * pos.quantity as f64;
        }
    }

    /// Evaluate resting limit / stop orders against the current prices and
    /// fill the ones whose condition is met.
    fn evaluate_resting(state: &mut MockState) {
        // Delayed market orders count market-data events down to their fill.
        let has_delayed = !state.delayed.is_empty();
        if has_delayed {
            let ids: Vec<String> = state.delayed.keys().cloned().collect();
            for id in ids {
                if let Some(d) = state.delayed.get_mut(&id) {
                    d.remaining_events = d.remaining_events.saturating_sub(1);
                }
            }
            // Fill the ones whose countdown reached zero.
            let ready: Vec<String> = state
                .delayed
                .iter()
                .filter(|(_, d)| d.remaining_events == 0)
                .map(|(id, _)| id.clone())
                .collect();
            for id in ready {
                let Some(d) = state.delayed.remove(&id) else {
                    continue;
                };
                let price = state
                    .price_map
                    .get(&d.order.request.instrument)
                    .copied()
                    .unwrap_or(100.0);
                Self::apply_fill(state, &d.order.request, price, d.order.remaining);
                mark_filled(state, &d.order.order_id, price, d.order.remaining);
            }
        }

        let prices: Vec<(String, f64)> = state
            .price_map
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        for (instrument, price) in prices {
            Self::fill_resting_for(state, &instrument, price);
        }
    }

    /// Fill resting orders on `instrument` at `price`.
    fn fill_resting_for(state: &mut MockState, instrument: &str, price: f64) {
        let mut idx = 0;
        while idx < state.resting.len() {
            let r = &state.resting[idx];
            if r.request.instrument != instrument {
                idx += 1;
                continue;
            }
            let (action, quantity) = (r.request.action.clone(), r.remaining);
            // Limit fills when the mock price crosses the limit price; stops
            // trigger at the stop price (spec scenarios).
            let triggered = match (r.limit_price, r.stop_price) {
                (Some(limit), _) => match action {
                    OrderAction::Buy => price <= limit,
                    OrderAction::Sell => price >= limit,
                },
                (None, Some(stop)) => {
                    // A stop-loss fires against the move; a take-profit locks
                    // the gain in on the way up. Without a recorded kind (an
                    // old plain stop) the legacy falling trigger applies.
                    let falling = !matches!(r.stop_kind, Some(StopOrderKind::TakeProfit));
                    match action {
                        OrderAction::Sell => {
                            if falling {
                                price <= stop
                            } else {
                                price >= stop
                            }
                        }
                        OrderAction::Buy => {
                            if falling {
                                price >= stop
                            } else {
                                price <= stop
                            }
                        }
                    }
                }
                (None, None) => true, // delayed market order
            };
            if !triggered {
                idx += 1;
                continue;
            }
            let r = state.resting[idx].clone();
            // Stop-limit: a limit price caps the execution — fill only when
            // the crossing price is acceptable, otherwise stay working.
            if let (Some(stop), Some(limit)) = (r.stop_price, r.limit_price) {
                let acceptable = match r.request.action {
                    OrderAction::Buy => price <= limit,
                    OrderAction::Sell => price >= limit,
                };
                if !acceptable && r.limit_price.is_some() && r.stop_price == Some(stop) {
                    // Keep waiting: the stop fired but the price ran away.
                    idx += 1;
                    continue;
                }
            }
            let fill_price = r.limit_price.unwrap_or(price);
            log::debug!(
                "MockBroker: resting {} filled at {fill_price} (placed {})",
                r.order_id,
                r.created_at
            );
            Self::apply_fill(state, &r.request, fill_price, quantity);
            mark_filled(state, &r.order_id, fill_price, quantity);
            state.resting.remove(idx);
            // Do not advance: the remove shifted the tail.
        }
    }

    /// Apply a fill to the virtual portfolio (balance + positions).
    fn apply_fill(state: &mut MockState, request: &OrderRequest, price: f64, quantity: i32) {
        let cost = price * quantity as f64;
        match request.action {
            OrderAction::Buy => {
                state.balance -= cost;
                let existing = state.positions.get(&request.instrument);
                let avg = existing.map(|p| p.average_price).unwrap_or(0.0);
                let total_qty = existing.map(|p| p.quantity).unwrap_or(0);
                let new_qty = total_qty + quantity;
                let new_avg = if new_qty > 0 {
                    (avg * total_qty as f64 + cost) / new_qty as f64
                } else {
                    price
                };
                state.positions.insert(
                    request.instrument.clone(),
                    PositionView {
                        instrument: request.instrument.clone(),
                        quantity: new_qty,
                        average_price: new_avg,
                        current_price: price,
                        pnl: 0.0,
                        pnl_pct: 0.0,
                        total_value: price * new_qty as f64,
                    },
                );
            }
            OrderAction::Sell => {
                let Some(p) = state.positions.get(&request.instrument).cloned() else {
                    return;
                };
                let remaining = (p.quantity - quantity).max(0);
                let pnl = (price - p.average_price) * quantity as f64;
                state.balance += cost;
                if remaining > 0 {
                    state.positions.insert(
                        request.instrument.clone(),
                        PositionView {
                            instrument: request.instrument.clone(),
                            quantity: remaining,
                            average_price: p.average_price,
                            current_price: price,
                            pnl,
                            pnl_pct: (price - p.average_price) / p.average_price * 100.0,
                            total_value: price * remaining as f64,
                        },
                    );
                } else {
                    state.positions.remove(&request.instrument);
                }
            }
        }
    }

    pub async fn set_candles(&self, instrument: &str, candles: Vec<Candle>) {
        let mut state = self.state.lock().await;
        state.candles_map.insert(instrument.to_string(), candles);
    }

    pub async fn set_price(&self, instrument: &str, price: f64) {
        let mut state = self.state.lock().await;
        state.price_map.insert(instrument.to_string(), price);

        if let Some(pos) = state.positions.get_mut(instrument) {
            pos.current_price = price;
            pos.pnl = (price - pos.average_price) * pos.quantity as f64;
        }
        // Price events evaluate resting orders (spec: limit fills on price
        // crossing).
        Self::evaluate_resting(&mut state);
    }

    pub async fn set_position(&self, instrument: &str, quantity: i32, avg_price: f64) {
        let current_price = {
            let state = self.state.lock().await;
            state
                .price_map
                .get(instrument)
                .copied()
                .unwrap_or(avg_price)
        };
        let mut state = self.state.lock().await;
        state.positions.insert(
            instrument.to_string(),
            PositionView {
                instrument: instrument.to_string(),
                quantity,
                average_price: avg_price,
                current_price,
                pnl: (current_price - avg_price) * quantity as f64,
                pnl_pct: if avg_price > 0.0 {
                    (current_price - avg_price) / avg_price * 100.0
                } else {
                    0.0
                },
                total_value: current_price * quantity as f64,
            },
        );
    }
}

/// `true` for statuses that end an order's life.
fn is_terminal(status: &OrderStatus) -> bool {
    matches!(
        status,
        OrderStatus::Filled | OrderStatus::Rejected | OrderStatus::Cancelled
    )
}

/// Mark the stored order `order_id` filled with the given price and quantity.
fn mark_filled(state: &mut MockState, order_id: &str, price: f64, qty: i32) {
    if let Some(order) = state.orders.iter_mut().find(|o| o.order_id == order_id) {
        order.status = OrderStatus::Filled;
        order.filled_quantity = qty;
        order.avg_fill_price = Some(price);
        order.message = "Mock fill".to_string();
    }
}

#[async_trait]
impl Broker for MockBroker {
    fn name(&self) -> &str {
        &self.name
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Mock
    }

    async fn candles(
        &self,
        instrument: &str,
        _interval: CandleInterval,
        _days: u32,
    ) -> Result<Vec<Candle>> {
        let mut state = self.state.lock().await;
        Self::maybe_inject_error(&mut state)?;
        Self::advance_series(&mut state, instrument);
        Self::evaluate_resting(&mut state);
        Ok(state
            .candles_map
            .get(instrument)
            .map(|candles| {
                // Virtual time fast-forward: only the candles already printed
                // belong to the visible window.
                // A 1-minute grace covers candles printed at the same instant
                // the broker was constructed; advancing by days still hides
                // the whole past window.
                candles
                    .iter()
                    .filter(|c| c.time <= state.virtual_now + chrono::Duration::minutes(1))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        let mut state = self.state.lock().await;
        Self::maybe_inject_error(&mut state)?;
        Self::advance_series(&mut state, instrument);
        Self::evaluate_resting(&mut state);
        state
            .price_map
            .get(instrument)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("No price set for {}", instrument))
    }

    async fn order_book(&self, instrument: &str, _depth: u32) -> Result<OrderBook> {
        let mut state = self.state.lock().await;
        Self::maybe_inject_error(&mut state)?;
        Self::advance_series(&mut state, instrument);
        Self::evaluate_resting(&mut state);
        drop(state);
        let price = self.last_price(instrument).await?;
        let spread = {
            let state = self.state.lock().await;
            state
                .scenario
                .as_ref()
                .map(|s| s.spread_bps)
                .unwrap_or(10.0)
        };
        let half = price * spread / 2.0 / 10_000.0;
        Ok(OrderBook {
            figi: instrument.to_string(),
            bids: vec![OrderBookLevel {
                price: price - half,
                volume: 1000.0,
            }],
            asks: vec![OrderBookLevel {
                price: price + half,
                volume: 1000.0,
            }],
            timestamp: Utc::now(),
        })
    }

    async fn liquidity(&self, _instrument: &str, _depth: u32) -> Result<LiquidityInfo> {
        Ok(LiquidityInfo {
            total_bid_volume: 10000.0,
            total_ask_volume: 10000.0,
            bid_ask_ratio: 1.0,
            spread: 0.002,
        })
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        let mut state = self.state.lock().await;
        Self::maybe_inject_error(&mut state)?;
        Self::advance_series(&mut state, &request.instrument);
        Self::evaluate_resting(&mut state);
        let price = request
            .price
            .or_else(|| state.price_map.get(&request.instrument).copied())
            .unwrap_or(100.0);

        // Stop execution is carried by `place_stop_order`.
        if matches!(request.order_type, OrderType::Stop | OrderType::StopLimit) {
            return Err(anyhow::anyhow!(
                "OrderType::{:?} is not a plain order: use place_stop_order",
                request.order_type
            ));
        }

        let order_id = format!(
            "mock_{}",
            state.virtual_now.timestamp_micros() + state.resting.len() as i64
        );

        // Limit orders rest in the book until the mock price crosses the limit
        // price (spec: "stores order; fills when mock price crosses limit").
        if request.order_type == OrderType::Limit {
            let created = state.virtual_now;
            state.resting.push(RestingOrder {
                order_id: order_id.clone(),
                request: request.clone(),
                limit_price: Some(price),
                stop_price: None,
                stop_kind: None,
                created_at: created,
                remaining: request.quantity,
            });
            let working = OrderResponse {
                commission: 0.0,
                order_id,
                client_order_id: request.client_order_id,
                instrument: request.instrument,
                action: request.action,
                quantity: request.quantity,
                filled_quantity: 0,
                price: Some(price),
                avg_fill_price: None,
                status: OrderStatus::New,
                created_at: created,
                message: "Mock resting limit".to_string(),
            };
            state.orders.push(working.clone());
            Self::evaluate_resting(&mut state);
            let status = state
                .orders
                .iter()
                .find(|o| o.order_id == working.order_id)
                .map(|o| o.status.clone())
                .unwrap_or(OrderStatus::New);
            // The order may have crossed immediately; report the live status.
            if is_terminal(&status) {
                return state
                    .orders
                    .iter()
                    .find(|o| o.order_id == working.order_id)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("order vanished"));
            }
            return Ok(working);
        }

        // Market orders: reject what the mock cannot settle (same as before).
        let cost = price * request.quantity as f64;
        let reject_reason = match &request.action {
            OrderAction::Buy => (cost > state.balance).then_some("Insufficient balance"),
            OrderAction::Sell => match state.positions.get(&request.instrument) {
                Some(p) if p.quantity >= request.quantity => None,
                _ => Some("Insufficient position"),
            },
        };

        if let Some(reason) = reject_reason {
            let rejected = OrderResponse {
                commission: 0.0,
                order_id,
                client_order_id: request.client_order_id,
                instrument: request.instrument,
                action: request.action,
                quantity: request.quantity,
                filled_quantity: 0,
                price: Some(price),
                avg_fill_price: None,
                status: OrderStatus::Rejected,
                created_at: Utc::now(),
                message: reason.to_string(),
            };
            state.orders.push(rejected.clone());
            return Ok(rejected);
        }

        let fill_mode = state
            .scenario
            .as_ref()
            .map(|s| s.fill_mode)
            .unwrap_or_default();
        match fill_mode {
            FillMode::Immediate => {
                let response = OrderResponse {
                    commission: 0.0,
                    order_id: order_id.clone(),
                    client_order_id: request.client_order_id.clone(),
                    instrument: request.instrument.clone(),
                    action: request.action.clone(),
                    quantity: request.quantity,
                    filled_quantity: request.quantity,
                    price: Some(price),
                    avg_fill_price: Some(price),
                    status: OrderStatus::Filled,
                    created_at: state.virtual_now,
                    message: "Mock fill".to_string(),
                };
                Self::apply_fill(&mut state, &request, price, request.quantity);
                state.orders.push(response.clone());
                Ok(response)
            }
            FillMode::Delayed(events) => {
                let created = state.virtual_now;
                let working = OrderResponse {
                    commission: 0.0,
                    order_id: order_id.clone(),
                    client_order_id: request.client_order_id.clone(),
                    instrument: request.instrument.clone(),
                    action: request.action.clone(),
                    quantity: request.quantity,
                    filled_quantity: 0,
                    price: Some(price),
                    avg_fill_price: None,
                    status: OrderStatus::New,
                    created_at: created,
                    message: format!("Mock delayed fill in {events} events"),
                };
                state.delayed.insert(
                    order_id.clone(),
                    DelayedOrder {
                        order: RestingOrder {
                            order_id: order_id.clone(),
                            request: request.clone(),
                            limit_price: None,
                            stop_price: None,
                            stop_kind: None,
                            created_at: created,
                            remaining: request.quantity,
                        },
                        remaining_events: events,
                    },
                );
                state.orders.push(working.clone());
                Ok(working)
            }
            FillMode::Partial(ratio) => {
                let created = state.virtual_now;
                let ratio = ratio.clamp(0.0, 1.0);
                let fill_qty = (request.quantity as f64 * ratio).floor() as i32;
                let rest_qty = request.quantity - fill_qty;
                if fill_qty > 0 {
                    Self::apply_fill(&mut state, &request, price, fill_qty);
                }
                let partial = OrderResponse {
                    commission: 0.0,
                    order_id: order_id.clone(),
                    client_order_id: request.client_order_id.clone(),
                    instrument: request.instrument.clone(),
                    action: request.action.clone(),
                    quantity: request.quantity,
                    filled_quantity: fill_qty,
                    price: Some(price),
                    avg_fill_price: (fill_qty > 0).then_some(price),
                    status: if rest_qty > 0 {
                        OrderStatus::PartiallyFilled
                    } else {
                        OrderStatus::Filled
                    },
                    created_at: state.virtual_now,
                    message: format!("Mock partial fill ({ratio:.2})"),
                };
                if rest_qty > 0 {
                    // The remainder rests and fills on the next price event.
                    state.resting.push(RestingOrder {
                        order_id: order_id.clone(),
                        request: request.clone(),
                        limit_price: None,
                        stop_price: None,
                        stop_kind: None,
                        created_at: created,
                        remaining: rest_qty,
                    });
                }
                state.orders.push(partial.clone());
                Ok(partial)
            }
        }
    }

    async fn place_stop_order(&self, request: StopOrderRequest) -> Result<OrderResponse> {
        let mut state = self.state.lock().await;
        Self::maybe_inject_error(&mut state)?;
        Self::advance_series(&mut state, &request.instrument);
        Self::evaluate_resting(&mut state);
        let order_id = format!("mock_stop_{}", Utc::now().timestamp_micros());
        let created = state.virtual_now;
        let spec = OrderRequest {
            instrument: request.instrument.clone(),
            action: request.action.clone(),
            order_type: OrderType::Stop,
            quantity: request.quantity,
            price: None,
            account_id: request.account_id.clone(),
            client_order_id: request.client_order_id.clone(),
        };
        state.resting.push(RestingOrder {
            order_id: order_id.clone(),
            request: spec,
            limit_price: request.price,
            stop_price: Some(request.stop_price),
            stop_kind: Some(request.kind),
            created_at: created,
            remaining: request.quantity,
        });
        let working = OrderResponse {
            commission: 0.0,
            order_id,
            client_order_id: request.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: Some(request.stop_price),
            avg_fill_price: None,
            status: OrderStatus::New,
            created_at: created,
            message: "Mock resting stop".to_string(),
        };
        state.orders.push(working.clone());
        Ok(working)
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        let mut state = self.state.lock().await;
        state.orders.retain(|o| o.order_id != order_id);
        state.resting.retain(|r| r.order_id != order_id);
        state.delayed.remove(order_id);
        Ok(())
    }

    /// Resting stop orders as the book sees them: the ones that already
    /// triggered or were cancelled are gone from it.
    async fn get_stop_orders(&self, instrument: Option<&str>) -> Result<Vec<StopOrderView>> {
        let state = self.state.lock().await;
        Ok(state
            .resting
            .iter()
            .filter(|r| r.request.order_type == OrderType::Stop)
            .filter(|r| {
                instrument.is_none_or(|t| bare_ticker(&r.request.instrument) == bare_ticker(t))
            })
            .map(|r| StopOrderView {
                stop_order_id: r.order_id.clone(),
                instrument: r.request.instrument.clone(),
                action: r.request.action.clone(),
                quantity: r.remaining,
                stop_price: r.stop_price.unwrap_or(0.0),
                working: true,
            })
            .collect())
    }

    async fn get_orders(&self, instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        let state = self.state.lock().await;
        Ok(match instrument {
            // Spec (broker-agnostic): filter by instrument when asked.
            Some(ticker) => state
                .orders
                .iter()
                .filter(|o| bare_ticker(&o.instrument) == bare_ticker(ticker))
                .cloned()
                .collect(),
            None => state.orders.clone(),
        })
    }

    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        let state = self.state.lock().await;
        Ok(state
            .orders
            .iter()
            .find(|o| o.order_id == order_id)
            .map(|o| o.status.clone())
            .unwrap_or(OrderStatus::Cancelled))
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        let state = self.state.lock().await;
        let positions: Vec<PositionView> = state.positions.values().cloned().collect();
        let total_value = positions.iter().map(|p| p.total_value).sum::<f64>() + state.balance;
        let total_pnl = positions.iter().map(|p| p.pnl).sum();

        Ok(PortfolioView {
            account_id: self.account_id.clone(),
            total_balance: state.balance,
            available_balance: state.balance,
            positions,
            total_pnl,
            total_value,
        })
    }

    async fn balance(&self) -> Result<f64> {
        let state = self.state.lock().await;
        Ok(state.balance)
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn buy(instrument: &str, quantity: i32, price: Option<f64>) -> OrderRequest {
        OrderRequest {
            instrument: instrument.to_string(),
            action: OrderAction::Buy,
            order_type: if price.is_some() {
                OrderType::Limit
            } else {
                OrderType::Market
            },
            quantity,
            price,
            account_id: "ACC-1".to_string(),
            client_order_id: None,
        }
    }

    fn sell(instrument: &str, quantity: i32, price: Option<f64>) -> OrderRequest {
        OrderRequest {
            action: OrderAction::Sell,
            ..buy(instrument, quantity, price)
        }
    }

    fn candle(close: f64) -> Candle {
        Candle {
            open: close,
            high: close,
            low: close,
            close,
            volume: 1.0,
            time: Utc::now(),
            ticker: "SBER".to_string(),
        }
    }

    #[tokio::test]
    async fn last_price_requires_a_price_to_be_set() {
        let broker = MockBroker::new("ACC-1".into(), 1000.0);
        assert!(broker.last_price("SBER").await.is_err());
        broker.set_price("SBER", 250.0).await;
        assert_eq!(broker.last_price("SBER").await.unwrap(), 250.0);
    }

    #[tokio::test]
    async fn candles_default_to_empty() {
        let broker = MockBroker::new("ACC-1".into(), 1000.0);
        assert!(
            broker
                .candles("SBER", CandleInterval::Day1, 10)
                .await
                .unwrap()
                .is_empty()
        );
        broker.set_candles("SBER", vec![candle(100.0)]).await;
        let got = broker
            .candles("SBER", CandleInterval::Day1, 10)
            .await
            .unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].close, 100.0);
    }

    #[tokio::test]
    async fn buy_debits_balance_and_opens_position() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 250.0).await;

        let resp = broker.place_order(buy("SBER", 10, None)).await.unwrap();
        assert_eq!(resp.status, OrderStatus::Filled);
        assert_eq!(resp.filled_quantity, 10);

        assert_eq!(broker.balance().await.unwrap(), 10_000.0 - 2_500.0);
        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.quantity, 10);
        assert_eq!(pos.average_price, 250.0);
    }

    #[tokio::test]
    async fn second_buy_averages_the_entry_price() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 100.0).await;
        broker.place_order(buy("SBER", 10, None)).await.unwrap();
        broker.set_price("SBER", 200.0).await;
        broker.place_order(buy("SBER", 10, None)).await.unwrap();

        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.quantity, 20);
        assert_eq!(pos.average_price, 150.0);
        assert_eq!(broker.balance().await.unwrap(), 10_000.0 - 3_000.0);
    }

    #[tokio::test]
    async fn buy_beyond_balance_is_rejected_not_silently_dropped() {
        let broker = MockBroker::new("ACC-1".into(), 100.0);
        // Market order at the fallback price 100 → cost 1_000 > balance.
        let resp = broker.place_order(buy("SBER", 10, None)).await.unwrap();

        assert_eq!(resp.status, OrderStatus::Rejected);
        assert_eq!(resp.filled_quantity, 0);
        assert_eq!(broker.balance().await.unwrap(), 100.0);
        assert!(broker.position("SBER").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn sell_credits_balance_and_closes_position() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 100.0).await;
        broker.place_order(buy("SBER", 10, None)).await.unwrap();
        broker.set_price("SBER", 120.0).await;
        let resp = broker.place_order(sell("SBER", 10, None)).await.unwrap();

        assert_eq!(resp.status, OrderStatus::Filled);
        assert_eq!(
            broker.balance().await.unwrap(),
            10_000.0 - 1_000.0 + 1_200.0
        );
        assert!(broker.position("SBER").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn partial_sell_keeps_the_remainder_at_the_original_entry() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 100.0).await;
        broker.place_order(buy("SBER", 10, None)).await.unwrap();
        broker.set_price("SBER", 150.0).await;
        broker.place_order(sell("SBER", 4, None)).await.unwrap();

        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.quantity, 6);
        assert_eq!(pos.average_price, 100.0);
        assert_eq!(pos.pnl, (150.0 - 100.0) * 4.0);
    }

    #[tokio::test]
    async fn sell_without_position_is_rejected() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        let resp = broker.place_order(sell("SBER", 1, None)).await.unwrap();

        assert_eq!(resp.status, OrderStatus::Rejected);
        assert_eq!(resp.message, "Insufficient position");
        assert_eq!(broker.balance().await.unwrap(), 10_000.0);
    }

    #[tokio::test]
    async fn oversized_sell_is_rejected_and_leaves_the_position_intact() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 100.0).await;
        broker.place_order(buy("SBER", 5, None)).await.unwrap();
        let resp = broker.place_order(sell("SBER", 6, None)).await.unwrap();

        assert_eq!(resp.status, OrderStatus::Rejected);
        assert_eq!(broker.position("SBER").await.unwrap().unwrap().quantity, 5);
    }

    #[tokio::test]
    async fn take_profit_stops_fire_on_the_way_up() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_position("SBER", 5, 120.0).await;
        broker.set_price("SBER", 120.0).await;

        let stop = StopOrderRequest {
            instrument: "SBER".to_string(),
            action: OrderAction::Sell,
            kind: StopOrderKind::TakeProfit,
            quantity: 5,
            stop_price: 130.0,
            price: None,
            account_id: "ACC-1".to_string(),
            client_order_id: None,
        };
        let resp = broker.place_stop_order(stop).await.unwrap();

        // Price below the target: the take-profit keeps waiting.
        broker.set_price("SBER", 110.0).await;
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::New
        );

        // Price reaches the target: the gain is locked in.
        broker.set_price("SBER", 131.0).await;
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Filled
        );
    }

    #[tokio::test]
    async fn stop_orders_are_listed_until_cancelled() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        let stop = broker
            .place_stop_order(StopOrderRequest {
                instrument: "SBER".into(),
                action: OrderAction::Sell,
                kind: StopOrderKind::StopLoss,
                quantity: 10,
                stop_price: 90.0,
                price: None,
                account_id: "ACC-1".into(),
                client_order_id: None,
            })
            .await
            .unwrap();

        let listed = broker.get_stop_orders(Some("SBER")).await.unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].stop_order_id, stop.order_id);
        assert_eq!(listed[0].action, OrderAction::Sell);
        assert_eq!(listed[0].quantity, 10);
        assert_eq!(listed[0].stop_price, 90.0);
        assert!(listed[0].working);
        assert!(
            broker
                .get_stop_orders(Some("GAZP"))
                .await
                .unwrap()
                .is_empty()
        );

        // The default `cancel_stop_order` goes through `cancel_order`.
        broker.cancel_stop_order(&stop.order_id).await.unwrap();
        assert!(broker.get_stop_orders(None).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn set_price_revalues_an_open_position() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_position("SBER", 10, 100.0).await;
        broker.set_price("SBER", 110.0).await;

        let pos = broker.position("SBER").await.unwrap().expect("position");
        assert_eq!(pos.current_price, 110.0);
        assert_eq!(pos.pnl, 100.0);
    }

    #[tokio::test]
    async fn cancel_order_removes_it_from_the_book() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        let resp = broker
            .place_order(buy("SBER", 1, Some(100.0)))
            .await
            .unwrap();
        assert_eq!(broker.get_orders(None).await.unwrap().len(), 1);
        // A resting limit is New until its price crosses or it is cancelled.
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::New
        );

        broker.cancel_order(&resp.order_id).await.unwrap();
        assert!(broker.get_orders(None).await.unwrap().is_empty());
        // Unknown ids read as cancelled — the mock keeps no tombstones.
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn portfolio_sums_cash_and_positions() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 100.0).await;
        broker.place_order(buy("SBER", 10, None)).await.unwrap();

        let portfolio = broker.portfolio().await.unwrap();
        assert_eq!(portfolio.account_id, "ACC-1");
        assert_eq!(portfolio.total_balance, 9_000.0);
        assert_eq!(portfolio.available_balance, 9_000.0);
        assert_eq!(portfolio.positions.len(), 1);
        assert_eq!(portfolio.total_value, 9_000.0 + 1_000.0);
    }

    #[tokio::test]
    async fn order_book_brackets_the_last_price() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 200.0).await;

        let book = broker.order_book("SBER", 5).await.unwrap();
        assert!(book.bids[0].price < 200.0);
        assert!(book.asks[0].price > 200.0);
        assert_eq!(book.figi, "SBER");
    }

    #[tokio::test]
    async fn identity_matches_the_configured_account() {
        let broker = MockBroker::new("ACC-42".into(), 0.0);
        assert_eq!(broker.account_id(), "ACC-42");
        assert_eq!(broker.name(), "mock_ACC-42");
        assert_eq!(broker.broker_kind(), BrokerKind::Mock);
    }

    // ─── Scenario tests (spec: scenario configuration, determinism, time) ───

    #[tokio::test]
    async fn price_series_steps_on_market_data_calls() {
        let scenario = MockScenario {
            price_series: vec![100.0, 110.0, 120.0],
            ..Default::default()
        };
        let broker = MockBroker::with_scenario("ACC-1".into(), 10_000.0, scenario);

        // Each call returns the next price in the series.
        assert_eq!(broker.last_price("SBER").await.unwrap(), 100.0);
        assert_eq!(broker.last_price("SBER").await.unwrap(), 110.0);
        assert_eq!(broker.last_price("SBER").await.unwrap(), 120.0);
        // Exhausted series repeats the last price.
        assert_eq!(broker.last_price("SBER").await.unwrap(), 120.0);
    }

    #[tokio::test]
    async fn resting_limit_fills_when_price_crosses() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 120.0).await;
        // Buy limit below the market: rests.
        let resp = broker
            .place_order(buy("SBER", 5, Some(100.0)))
            .await
            .unwrap();
        assert_eq!(
            resp.status,
            OrderStatus::New,
            "limit rests below the market"
        );
        assert!(broker.position("SBER").await.unwrap().is_none());

        // Price drops to the limit: the order fills at the limit price.
        broker.set_price("SBER", 99.0).await;
        let status = broker.get_order_status(&resp.order_id).await.unwrap();
        assert_eq!(status, OrderStatus::Filled);
        let pos = broker.position("SBER").await.unwrap().expect("filled");
        assert_eq!(pos.quantity, 5);
        assert_eq!(pos.average_price, 100.0, "fill price is the limit price");
    }

    #[tokio::test]
    async fn delayed_fill_waits_for_events() {
        let scenario = MockScenario {
            fill_mode: FillMode::Delayed(2),
            ..Default::default()
        };
        let broker = MockBroker::with_scenario("ACC-1".into(), 10_000.0, scenario);
        broker.set_price("SBER", 100.0).await;

        let resp = broker.place_order(buy("SBER", 1, None)).await.unwrap();
        assert_eq!(
            resp.status,
            OrderStatus::New,
            "delayed order starts working"
        );

        // One market-data event: countdown 2 → 1, still not filled.
        broker.last_price("SBER").await.unwrap();
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::New
        );

        // Second event: fills.
        broker.last_price("SBER").await.unwrap();
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Filled
        );
    }

    #[tokio::test]
    async fn partial_fill_leaves_the_rest_working() {
        let scenario = MockScenario {
            fill_mode: FillMode::Partial(0.5),
            ..Default::default()
        };
        let broker = MockBroker::with_scenario("ACC-1".into(), 10_000.0, scenario);
        broker.set_price("SBER", 100.0).await;

        let resp = broker.place_order(buy("SBER", 10, None)).await.unwrap();
        assert_eq!(resp.status, OrderStatus::PartiallyFilled);
        assert_eq!(resp.filled_quantity, 5, "half fills immediately");
        assert_eq!(broker.position("SBER").await.unwrap().unwrap().quantity, 5);

        // The remainder fills on the next price event.
        broker.set_price("SBER", 100.0).await;
        let pos = broker.position("SBER").await.unwrap().expect("rest filled");
        assert_eq!(pos.quantity, 10);
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Filled
        );
    }

    #[tokio::test]
    async fn error_injection_fails_calls() {
        let scenario = MockScenario {
            error_rate: 1.0, // every call fails
            ..Default::default()
        };
        let broker = MockBroker::with_scenario("ACC-1".into(), 10_000.0, scenario);
        broker.set_price("SBER", 100.0).await;

        assert!(broker.last_price("SBER").await.is_err(), "error injected");
        assert!(
            broker.place_order(buy("SBER", 1, None)).await.is_err(),
            "error injected on placement"
        );
    }

    #[tokio::test]
    async fn same_seed_is_deterministic() {
        // Two brokers, same scenario: the injected error pattern matches.
        let mk = || {
            MockBroker::with_scenario(
                "ACC-1".into(),
                10_000.0,
                MockScenario {
                    error_rate: 0.5,
                    seed: 42,
                    ..Default::default()
                },
            )
        };
        let (a, b) = (mk(), mk());
        let mut outcomes = Vec::new();
        for (broker,) in [(a,), (b,)] {
            let mut pattern = Vec::new();
            for _ in 0..20 {
                pattern.push(broker.last_price("SBER").await.is_ok());
            }
            outcomes.push(pattern);
        }
        assert_eq!(outcomes[0], outcomes[1], "same seed → same behavior");
    }

    #[tokio::test]
    async fn stop_order_triggers_at_stop_price() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_position("SBER", 5, 120.0).await;
        broker.set_price("SBER", 120.0).await;

        let stop = StopOrderRequest {
            instrument: "SBER".to_string(),
            action: OrderAction::Sell,
            kind: StopOrderKind::StopLoss,
            quantity: 5,
            stop_price: 100.0,
            price: None,
            account_id: "ACC-1".to_string(),
            client_order_id: None,
        };
        let resp = broker.place_stop_order(stop).await.unwrap();
        assert_eq!(resp.status, OrderStatus::New, "stop rests until triggered");

        // Price above the stop: nothing.
        broker.set_price("SBER", 110.0).await;
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::New
        );

        // Price falls through the stop: sells.
        broker.set_price("SBER", 99.0).await;
        assert_eq!(
            broker.get_order_status(&resp.order_id).await.unwrap(),
            OrderStatus::Filled
        );
        assert!(
            broker.position("SBER").await.unwrap().is_none(),
            "the stop closed the position"
        );
    }

    #[tokio::test]
    async fn advance_days_moves_the_candle_window() {
        let now_candle = candle(100.0);
        let mut future = candle(120.0);
        future.time = Utc::now() + chrono::Duration::days(5);

        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker
            .set_candles("SBER", vec![now_candle.clone(), future.clone()])
            .await;
        assert_eq!(
            broker
                .candles("SBER", CandleInterval::Day1, 10)
                .await
                .unwrap()
                .len(),
            1,
            "the future candle is not visible yet"
        );

        // Fast-forward past the future candle: it becomes visible.
        broker.advance_days(6.0).await;
        let got = broker
            .candles("SBER", CandleInterval::Day1, 10)
            .await
            .unwrap();
        assert_eq!(got.len(), 2, "the advanced window reveals the candle");
        assert_eq!(got[1].close, 120.0);
    }

    #[tokio::test]
    async fn spread_is_configurable() {
        let scenario = MockScenario {
            spread_bps: 50.0, // 0.5%
            ..Default::default()
        };
        let broker = MockBroker::with_scenario("ACC-1".into(), 10_000.0, scenario);
        broker.set_price("SBER", 100.0).await;

        let book = broker.order_book("SBER", 1).await.unwrap();
        let bid = book.bids[0].price;
        let ask = book.asks[0].price;
        assert!((bid - 99.75).abs() < 0.01, "bid -0.25%: {bid}");
        assert!((ask - 100.25).abs() < 0.01, "ask +0.25%: {ask}");
    }

    #[tokio::test]
    async fn get_orders_filters_by_instrument() {
        let broker = MockBroker::new("ACC-1".into(), 10_000.0);
        broker.set_price("SBER", 100.0).await;
        broker.set_price("GAZP", 100.0).await;
        broker
            .place_order(buy("SBER", 1, Some(99.0)))
            .await
            .unwrap();
        broker
            .place_order(buy("GAZP", 1, Some(99.0)))
            .await
            .unwrap();

        assert_eq!(
            broker.get_orders(Some("SBER")).await.unwrap().len(),
            1,
            "only the requested ticker"
        );
        assert_eq!(broker.get_orders(None).await.unwrap().len(), 2);
    }
}

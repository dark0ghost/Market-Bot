use anyhow::Result;
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::core::*;
use crate::strategy::trading_calendar::TradingCalendar;

/// Interval strategy per spec: executes a fixed action on a fixed schedule,
/// independent of market conditions (dollar-cost averaging / scheduled
/// rebalancing).
///
/// - The schedule is tracked with a **monotonic clock** (`Instant`), so system
///   clock adjustments cannot make the next execution jump or repeat.
/// - While the market is closed the due execution is **deferred**: no signal is
///   emitted, and the first tick after the session opens fires immediately.
pub struct IntervalStrategy {
    cfg: IntervalConfig,
    /// Market-hours gate; production uses the MOEX [`TradingCalendar`],
    /// tests inject a stub so the schedule does not depend on wall time.
    market_open: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Monotonic schedule state: last execution instant and whether an
    /// execution became due while the market was closed. `Mutex` because
    /// `analyze` takes `&self`; the lock is held for a few statements only.
    schedule: Mutex<ScheduleState>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize, PartialEq)]
pub struct IntervalConfig {
    /// Seconds between executions.
    pub interval_seconds: u64,
    /// The fixed action this strategy trades.
    pub action: OrderAction,
    /// Exact lots per execution.
    pub quantity: u32,
    /// Market (default) or Limit execution.
    #[serde(default)]
    pub order_type: OrderType,
    /// Restrict to one instrument; empty = every instrument the account lists.
    #[serde(default)]
    pub instrument: Option<String>,
}

impl Default for IntervalConfig {
    fn default() -> Self {
        IntervalConfig {
            interval_seconds: 3600,
            action: OrderAction::Buy,
            quantity: 10,
            order_type: OrderType::Market,
            instrument: None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ScheduleState {
    /// Monotonic instant of the last emitted execution (`None` = never).
    last_execution: Option<Instant>,
    /// An execution came due while the market was closed and is waiting for
    /// the next session open.
    deferred: bool,
}

impl IntervalStrategy {
    pub fn new(interval_size: String, quantity_limit: u32) -> Self {
        let _ = (interval_size, quantity_limit); // legacy signature compat
        IntervalStrategy::with_config(IntervalConfig::default())
    }

    pub fn with_config(cfg: IntervalConfig) -> Self {
        IntervalStrategy {
            cfg,
            market_open: Arc::new(|| TradingCalendar::default().is_open_now()),
            schedule: Mutex::new(ScheduleState {
                last_execution: None,
                deferred: false,
            }),
        }
    }

    /// Test helper: replace the config while keeping an injected gate.
    pub fn with_config_gate(mut self, cfg: IntervalConfig) -> Self {
        self.cfg = cfg;
        self
    }

    /// Override the market-hours gate (tests inject a stub so the deferral
    /// path is deterministic).
    pub fn with_market_gate(mut self, gate: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.market_open = gate;
        self
    }

    /// Whether an execution is due: the first call always fires (the schedule
    /// starts when the bot starts), afterwards `interval_seconds` of monotonic
    /// time must pass — or an earlier execution was deferred to the open.
    fn due(state: &ScheduleState, interval: std::time::Duration) -> bool {
        state.deferred
            || state
                .last_execution
                .map(|last| last.elapsed() >= interval)
                .unwrap_or(true)
    }
}

#[async_trait]
impl Strategy for IntervalStrategy {
    fn name(&self) -> &str {
        "interval"
    }

    fn kind(&self) -> StrategyKind {
        StrategyKind::Interval
    }

    async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
        log::info!("IntervalStrategy: schedule {:?}", self.cfg);
        Ok(())
    }

    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
        // Restrict to the configured instrument when one is set.
        if let Some(only) = &self.cfg.instrument
            && only != instrument
        {
            return Ok(Vec::new());
        }

        let interval = std::time::Duration::from_secs(self.cfg.interval_seconds);

        // Schedule decision under a short lock (never across an await).
        let is_due = {
            let Ok(mut state) = self.schedule.lock() else {
                return Ok(Vec::new());
            };

            // Market closed → defer: the due execution happens at the next
            // open, it is not skipped and not re-scheduled by the interval.
            if !(self.market_open)() {
                if Self::due(&state, interval) {
                    state.deferred = true;
                    log::debug!(
                        "IntervalStrategy: {instrument} due while market closed, deferred to open"
                    );
                }
                return Ok(Vec::new());
            }

            match state.last_execution {
                None => true, // first tick fires the schedule
                Some(last) => state.deferred || last.elapsed() >= interval,
            }
        };
        if !is_due {
            return Ok(Vec::new());
        }

        let price = broker.last_price(instrument).await.unwrap_or(0.0);
        if price <= 0.0 {
            return Ok(Vec::new());
        }

        // The execution is emitted now: anchor the monotonic schedule and
        // clear any deferral.
        {
            let Ok(mut state) = self.schedule.lock() else {
                return Ok(Vec::new());
            };
            state.last_execution = Some(Instant::now());
            state.deferred = false;
        }

        let mut metadata = std::collections::HashMap::new();
        metadata.insert(
            "interval_seconds".to_string(),
            self.cfg.interval_seconds.to_string(),
        );
        metadata.insert("quantity".to_string(), self.cfg.quantity.to_string());
        metadata.insert(
            "order_type".to_string(),
            match self.cfg.order_type {
                OrderType::Market => "Market".to_string(),
                _ => "Limit".to_string(),
            },
        );

        Ok(vec![Signal {
            ticker: instrument.to_string(),
            timestamp: chrono::Utc::now(),
            action: self.cfg.action.clone(),
            confidence: 0.8, // scheduled execution is deliberate, not speculative
            price,
            source: "interval".to_string(),
            metadata,
        }])
    }

    async fn on_tick(&mut self, _broker: &dyn Broker) -> Result<()> {
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        if self.cfg.interval_seconds == 0 {
            anyhow::bail!("interval_seconds must be greater than 0");
        }
        if self.cfg.quantity == 0 {
            anyhow::bail!("quantity must be greater than 0");
        }
        match &self.cfg.order_type {
            OrderType::Market | OrderType::Limit => {}
            // Stop execution needs stop parameters this schedule does not carry.
            other => anyhow::bail!("interval order_type must be Market or Limit, got {other:?}"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_interval(secs: u64) -> IntervalConfig {
        IntervalConfig {
            interval_seconds: secs,
            ..Default::default()
        }
    }

    fn strategy_always_open(secs: u64) -> IntervalStrategy {
        let open: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        IntervalStrategy::with_config(cfg_interval(secs)).with_market_gate(open)
    }

    #[test]
    fn test_validate() {
        assert!(
            IntervalStrategy::with_config(cfg_interval(3600))
                .validate()
                .is_ok()
        );
        assert!(
            IntervalStrategy::with_config(cfg_interval(0))
                .validate()
                .is_err(),
            "zero interval is invalid"
        );
        let zero_qty = IntervalConfig {
            quantity: 0,
            ..Default::default()
        };
        assert!(IntervalStrategy::with_config(zero_qty).validate().is_err());
        let stop = IntervalConfig {
            order_type: OrderType::Stop,
            ..Default::default()
        };
        assert!(
            IntervalStrategy::with_config(stop).validate().is_err(),
            "stop execution needs stop parameters the schedule does not carry"
        );
    }

    #[tokio::test]
    async fn test_first_tick_fires_then_interval_gates() {
        use crate::broker::mock::MockBroker;

        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker.set_price("TEST", 100.0).await;
        let strategy = strategy_always_open(3600);

        // First call fires the schedule.
        let first = strategy.analyze(&broker, "TEST").await.unwrap();
        assert_eq!(first.len(), 1, "first tick fires");
        assert_eq!(first[0].action, OrderAction::Buy);
        assert_eq!(first[0].price, 100.0);

        // Within the interval: nothing.
        let second = strategy.analyze(&broker, "TEST").await.unwrap();
        assert!(second.is_empty(), "interval has not elapsed yet");
    }

    #[tokio::test]
    async fn test_signal_carries_quantity_and_order_type() {
        use crate::broker::mock::MockBroker;

        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker.set_price("TEST", 100.0).await;
        let cfg = IntervalConfig {
            interval_seconds: 3600,
            action: OrderAction::Sell,
            quantity: 10,
            order_type: OrderType::Market,
            instrument: None,
        };
        let strategy = strategy_always_open(3600).with_config_gate(cfg);
        let signals = strategy.analyze(&broker, "TEST").await.unwrap();

        assert_eq!(signals[0].action, OrderAction::Sell);
        assert_eq!(
            signals[0].metadata.get("quantity").map(String::as_str),
            Some("10"),
            "spec: each interval order is for the configured lots"
        );
        assert_eq!(
            signals[0].metadata.get("order_type").map(String::as_str),
            Some("Market"),
            "spec: configurable order type"
        );
    }

    #[tokio::test]
    async fn test_other_instruments_are_skipped_when_one_is_configured() {
        use crate::broker::mock::MockBroker;

        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker.set_price("GAZP", 100.0).await;
        let cfg = IntervalConfig {
            instrument: Some("SBER".to_string()),
            ..Default::default()
        };
        let strategy = strategy_always_open(3600).with_config_gate(cfg);
        let signals = strategy.analyze(&broker, "GAZP").await.unwrap();
        assert!(signals.is_empty(), "GAZP is not the configured instrument");
    }

    #[test]
    fn test_monotonic_schedule_state() {
        // The schedule stores `Instant` (monotonic); elapsed() can never go
        // backwards, so a system clock adjustment cannot repeat or skip an
        // execution. Direct state check of the gating logic.
        let interval = std::time::Duration::from_secs(3600);
        let state = ScheduleState {
            last_execution: None,
            deferred: false,
        };
        assert!(
            IntervalStrategy::due(&state, interval),
            "never executed → due"
        );

        let state = ScheduleState {
            last_execution: Some(Instant::now()),
            deferred: false,
        };
        assert!(
            !IntervalStrategy::due(&state, interval),
            "just executed and interval not elapsed → not due"
        );

        let state = ScheduleState {
            last_execution: Some(Instant::now()),
            deferred: true,
        };
        assert!(IntervalStrategy::due(&state, interval), "deferred → due");
    }

    #[tokio::test]
    async fn test_closed_market_defers_to_open() {
        // Spec: an execution that comes due while the market is closed fires
        // at the next session open — it is not skipped and not re-scheduled.
        use crate::broker::mock::MockBroker;

        let broker = MockBroker::new("ACC-1".to_string(), 10_000.0);
        broker.set_price("TEST", 100.0).await;
        let closed: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| false);
        let strategy = IntervalStrategy::with_config(cfg_interval(3600)).with_market_gate(closed);

        // Market closed: no signal, execution deferred.
        assert!(
            strategy.analyze(&broker, "TEST").await.unwrap().is_empty(),
            "closed market defers"
        );

        // Session opens: the deferred execution fires immediately.
        let open: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(|| true);
        let strategy = strategy.with_market_gate(open);
        let first_open = strategy.analyze(&broker, "TEST").await.unwrap();
        assert_eq!(first_open.len(), 1, "deferred execution fires at open");

        // And the interval gate applies again afterwards.
        assert!(strategy.analyze(&broker, "TEST").await.unwrap().is_empty());
    }
}

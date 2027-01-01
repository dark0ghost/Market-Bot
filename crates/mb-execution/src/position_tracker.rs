use crate::state::JsonStateFile;
use chrono::{DateTime, Utc};
use mb_core::PositionView;
use mb_decision::agent::{Action, DecisionMemory};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, RwLock};

/// An open position as the tracker holds it. Serialized as it is: after a
/// restart the positions come back from the state file with their stop ids.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrackedPosition {
    pub ticker: String,
    pub entry_price: f64,
    pub quantity: f64,
    pub action: Action,
    pub stop_loss: Option<f64>,
    pub take_profit: Option<f64>,
    /// Candles that started before this can't have touched SL/TP.
    pub opened_at: DateTime<Utc>,
    /// The entry order was accepted but not confirmed filled: no broker stops
    /// were placed and the broker may hold nothing. `sync` resolves the flag.
    pub pending: bool,
    /// Broker id of the entry order, used to resolve a pending fill.
    pub entry_order_id: Option<String>,
    /// Broker-side stop orders (SL/TP) placed for this entry. Both are GTC on the
    /// full volume, so when one fires the other must be cancelled or it opens a
    /// reverse position.
    pub stop_order_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ClosedPosition {
    pub ticker: String,
    pub exit_price: f64,
    pub reason: ExitReason,
    /// Size of the position that closed — the caller places the real close order.
    pub quantity: f64,
    pub action: Action,
    /// Price the position was opened at, so the caller can score the outcome.
    pub entry_price: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExitReason {
    StopLoss,
    TakeProfit,
}

pub struct PositionTracker {
    positions: Vec<TrackedPosition>,
    memory: Option<Arc<RwLock<DecisionMemory>>>,
    /// Where `positions` are mirrored after every change, so that a restart
    /// finds the open positions and their stop ids again.
    state: Option<JsonStateFile>,
    /// Tickers the last [`Self::sync`] adopted from the broker.
    adopted: Vec<String>,
    /// Stop orders of the positions the last [`Self::sync`] dropped.
    orphaned_stops: Vec<String>,
    /// Trading-time source (plan 09, stage D); tests freeze it.
    clock: std::sync::Arc<dyn mb_core::Clock>,
}

impl PositionTracker {
    pub fn new(memory: Option<Arc<RwLock<DecisionMemory>>>) -> Self {
        PositionTracker {
            positions: Vec::new(),
            memory,
            state: None,
            adopted: Vec::new(),
            orphaned_stops: Vec::new(),
            clock: std::sync::Arc::new(mb_core::SystemClock),
        }
    }

    /// Override the time source (plan 09, stage D): a test walks `opened_at`
    /// across a session or day boundary without sleeping.
    pub fn with_clock(mut self, clock: std::sync::Arc<dyn mb_core::Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Track positions and mirror them to `file`, starting from what it holds.
    ///
    /// After a restart the open positions come back with their stop ids and
    /// exit levels. The broker stays the source of truth: the first
    /// [`Self::sync`] drops the ones it no longer holds.
    pub fn with_state_file(
        memory: Option<Arc<RwLock<DecisionMemory>>>,
        file: JsonStateFile,
    ) -> Self {
        let mut tracker = Self::new(memory);
        match file.load::<Vec<TrackedPosition>>() {
            Ok(Some(positions)) => {
                log::info!(
                    "PositionTracker: restored {} position(s) from {}",
                    positions.len(),
                    file.path().display()
                );
                tracker.positions = positions;
            }
            Ok(None) => {}
            Err(e) => {
                log::warn!("PositionTracker: state file not read, starting without it: {e:#}")
            }
        }
        tracker.state = Some(file);
        tracker
    }

    /// Write `positions` to the state file, when there is one. A failed write
    /// only warns: tracking goes on in RAM, as it did before the file existed.
    fn publish(&self) {
        let Some(file) = &self.state else {
            return;
        };
        if let Err(e) = file.save(&self.positions) {
            log::warn!("PositionTracker: state not written: {e:#}");
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push(
        &mut self,
        ticker: &str,
        entry_price: f64,
        quantity: f64,
        action: Action,
        stop_loss: Option<f64>,
        take_profit: Option<f64>,
        pending: bool,
        entry_order_id: Option<String>,
    ) {
        self.positions.push(TrackedPosition {
            ticker: ticker.to_string(),
            entry_price,
            quantity,
            action,
            stop_loss,
            take_profit,
            opened_at: self.clock.now(),
            pending,
            entry_order_id,
            stop_order_ids: Vec::new(),
        });
        self.publish();
    }

    pub fn open(
        &mut self,
        ticker: &str,
        entry_price: f64,
        quantity: f64,
        action: Action,
        stop_loss: Option<f64>,
        take_profit: Option<f64>,
    ) {
        self.push(
            ticker,
            entry_price,
            quantity,
            action,
            stop_loss,
            take_profit,
            false,
            None,
        );
    }

    /// Track an entry whose fill is not confirmed: no broker stops were placed,
    /// and the ticker is still blocked so the bot cannot double-buy on the next
    /// tick. `sync` drops it if the broker never filled it.
    #[allow(clippy::too_many_arguments)]
    pub fn open_pending(
        &mut self,
        ticker: &str,
        entry_price: f64,
        quantity: f64,
        action: Action,
        stop_loss: Option<f64>,
        take_profit: Option<f64>,
        entry_order_id: String,
    ) {
        self.push(
            ticker,
            entry_price,
            quantity,
            action,
            stop_loss,
            take_profit,
            true,
            Some(entry_order_id),
        );
    }

    /// Entries accepted but not yet confirmed filled.
    pub fn pending_entries(&self) -> Vec<TrackedPosition> {
        self.positions
            .iter()
            .filter(|p| p.pending)
            .cloned()
            .collect()
    }

    /// The entry order filled: the position is real, the caller places its stops.
    pub fn confirm_fill(&mut self, ticker: &str) {
        let mut changed = false;
        for pos in self.positions.iter_mut().filter(|p| p.ticker == ticker) {
            changed |= pos.pending;
            pos.pending = false;
        }
        if changed {
            self.publish();
        }
    }

    /// Record broker-side stop ids for a tracked ticker (placed after a confirmed fill).
    pub fn set_stop_orders(&mut self, ticker: &str, ids: Vec<String>) {
        let mut changed = false;
        for pos in self.positions.iter_mut().filter(|p| p.ticker == ticker) {
            if pos.stop_order_ids != ids {
                pos.stop_order_ids = ids.clone();
                changed = true;
            }
        }
        if changed {
            self.publish();
        }
    }

    /// Take the broker stop ids of `ticker`, leaving the tracked position alone.
    /// The caller cancels them (an exited position must not keep a live sibling stop).
    pub fn take_stop_orders(&mut self, ticker: &str) -> Vec<String> {
        let mut ids = Vec::new();
        for pos in self.positions.iter_mut().filter(|p| p.ticker == ticker) {
            ids.append(&mut pos.stop_order_ids);
        }
        if !ids.is_empty() {
            self.publish();
        }
        ids
    }

    /// Tickers the last [`Self::sync`] adopted from the broker: positions it
    /// holds that were not tracked, and so have no stop ids of their own yet.
    pub fn take_adopted(&mut self) -> Vec<String> {
        std::mem::take(&mut self.adopted)
    }

    /// Stop orders of the positions the last [`Self::sync`] dropped because the
    /// broker no longer holds them: one stop fired, and the others are still
    /// live on shares the account no longer has.
    pub fn take_orphaned_stops(&mut self) -> Vec<String> {
        std::mem::take(&mut self.orphaned_stops)
    }

    /// Earliest open time among tracked positions on `ticker`.
    pub fn opened_at(&self, ticker: &str) -> Option<DateTime<Utc>> {
        self.positions
            .iter()
            .filter(|p| p.ticker == ticker)
            .map(|p| p.opened_at)
            .min()
    }

    /// Wick-aware exit check. Returns positions closed this tick.
    /// SL takes priority if both SL and TP hit in the same candle.
    pub fn check_candle(
        &mut self,
        ticker: &str,
        high: f64,
        low: f64,
        _close: f64,
    ) -> Vec<ClosedPosition> {
        let mut closed = Vec::new();
        let mut to_remove = Vec::new();
        // Missing prices decode as 0 and would fake a long's stop-loss.
        if !(low > 0.0 && high > 0.0) {
            return closed;
        }

        for (i, pos) in self.positions.iter().enumerate() {
            if pos.ticker != ticker {
                continue;
            }
            let decision = match pos.action {
                Action::Buy => {
                    let sl_hit = pos.stop_loss.map(|sl| low <= sl).unwrap_or(false);
                    let tp_hit = pos.take_profit.map(|tp| high >= tp).unwrap_or(false);
                    if sl_hit {
                        Some((ExitReason::StopLoss, pos.stop_loss.unwrap()))
                    } else if tp_hit {
                        Some((ExitReason::TakeProfit, pos.take_profit.unwrap()))
                    } else {
                        None
                    }
                }
                Action::Sell => {
                    let sl_hit = pos.stop_loss.map(|sl| high >= sl).unwrap_or(false);
                    let tp_hit = pos.take_profit.map(|tp| low <= tp).unwrap_or(false);
                    if sl_hit {
                        Some((ExitReason::StopLoss, pos.stop_loss.unwrap()))
                    } else if tp_hit {
                        Some((ExitReason::TakeProfit, pos.take_profit.unwrap()))
                    } else {
                        None
                    }
                }
                Action::Hold => None,
            };
            if let Some((reason, exit_price)) = decision {
                closed.push(ClosedPosition {
                    ticker: ticker.to_string(),
                    exit_price,
                    reason,
                    quantity: pos.quantity,
                    action: pos.action.clone(),
                    entry_price: pos.entry_price,
                });
                to_remove.push(i);
            }
        }

        for pos in &closed {
            self.record_close(&pos.ticker, pos.exit_price);
        }

        for i in to_remove.into_iter().rev() {
            self.positions.swap_remove(i);
        }
        if !closed.is_empty() {
            self.publish();
        }

        closed
    }

    pub fn positions(&self) -> &[TrackedPosition] {
        &self.positions
    }

    pub fn has_position(&self, ticker: &str) -> bool {
        self.positions.iter().any(|p| p.ticker == ticker)
    }

    /// Drop tracking for `ticker` after an explicit close order. Returns whether
    /// anything was tracked (a close with no local position is a no-op).
    pub fn close(&mut self, ticker: &str, exit_price: f64) -> bool {
        let before = self.positions.len();
        self.positions.retain(|p| p.ticker != ticker);
        if self.positions.len() == before {
            return false;
        }
        self.record_close(ticker, exit_price);
        self.publish();
        true
    }

    /// Reconcile local tracking with the broker, which is the source of truth.
    ///
    /// Two failure modes this removes:
    /// - a tracked position the broker no longer holds (broker-side stop fired,
    ///   manual close) kept blocking the ticker forever;
    /// - a position held at the broker but absent locally (restart, manual buy)
    ///   was invisible, so the bot opened a second one.
    ///
    /// Adopted positions get no SL/TP — the intent behind them is unknown — so
    /// they block new entries on that ticker without inventing exit levels.
    /// Their tickers are kept for [`Self::take_adopted`], so the caller can look
    /// up the broker stops that already protect them.
    /// Pending entries are left alone: the order may still be working, and
    /// [`Self::confirm_fill`] owns that transition.
    ///
    /// Returns the tickers dropped because the broker no longer holds them.
    pub fn sync(&mut self, broker_positions: &[PositionView]) -> Vec<String> {
        self.adopted.clear();
        // A broker that keys positions by uid (rather than ticker) matches
        // nothing here, and dropping on a key-format mismatch would erase every
        // real position and let the bot re-buy it. Only reconcile when the keys
        // are demonstrably the same kind.
        let tracked_any = self.positions.iter().any(|p| !p.pending);
        let matched_any = self
            .positions
            .iter()
            .any(|p| broker_positions.iter().any(|b| b.instrument == p.ticker));
        if tracked_any && !matched_any && !broker_positions.is_empty() {
            log::warn!(
                "PositionTracker: no broker position matched by ticker ({} held, {} reported) \
                 - keys look incompatible, keeping local state",
                self.positions.len(),
                broker_positions.len()
            );
            return Vec::new();
        }

        let mut removed = Vec::new();
        let mut keep = Vec::with_capacity(self.positions.len());
        for mut pos in std::mem::take(&mut self.positions) {
            if pos.pending {
                keep.push(pos);
                continue;
            }
            let still_held = broker_positions
                .iter()
                .any(|p| p.instrument == pos.ticker && p.quantity != 0);
            if still_held {
                keep.push(pos);
            } else {
                let exit = broker_positions
                    .iter()
                    .find(|p| p.instrument == pos.ticker)
                    .map(|p| p.current_price)
                    .filter(|p| *p > 0.0)
                    .unwrap_or(pos.entry_price);
                self.record_close(&pos.ticker, exit);
                // One of its stops fired. The others are live on shares that
                // are gone; the caller cancels them.
                self.orphaned_stops.append(&mut pos.stop_order_ids);
                removed.push(pos.ticker);
            }
        }
        self.positions = keep;

        for p in broker_positions {
            if p.quantity == 0 || self.positions.iter().any(|t| t.ticker == p.instrument) {
                continue;
            }
            log::info!(
                "PositionTracker: adopting untracked broker position {} x{}",
                p.instrument,
                p.quantity
            );
            self.adopted.push(p.instrument.clone());
            self.positions.push(TrackedPosition {
                ticker: p.instrument.clone(),
                entry_price: p.average_price,
                quantity: p.quantity as f64,
                // A cash account's positive quantity is a long; a negative one is a short.
                action: if p.quantity > 0 {
                    Action::Buy
                } else {
                    Action::Sell
                },
                stop_loss: None,
                take_profit: None,
                opened_at: self.clock.now(),
                pending: false,
                entry_order_id: None,
                stop_order_ids: Vec::new(),
            });
        }
        if !removed.is_empty() || !self.adopted.is_empty() {
            self.publish();
        }
        removed
    }

    /// Forget a pending entry whose order never filled (rejected/cancelled).
    /// Unlike [`Self::close`] this records no exit: no position ever existed.
    pub fn abandon(&mut self, ticker: &str) -> bool {
        let before = self.positions.len();
        self.positions.retain(|p| p.ticker != ticker);
        let abandoned = self.positions.len() != before;
        if abandoned {
            self.publish();
        }
        abandoned
    }

    fn record_close(&self, ticker: &str, exit_price: f64) {
        if let Some(ref memory) = self.memory
            && let Ok(mut mem) = memory.write()
        {
            // Close the open record in place. Appending a closed copy left the
            // original open entry behind, so every close counted twice.
            if mem.close_open(ticker, exit_price)
                && let Some(path) = mem.path().map(|p| p.to_path_buf())
            {
                // ponytail: fire-and-forget persistence; sync drop means a crash
                // between here and the next awaited save loses this close record.
                // Acceptable — position tracker is the source of truth in RAM.
                let records: Vec<_> = mem.records().iter().cloned().collect();
                tokio::spawn(async move {
                    let json = serde_json::to_string_pretty(&records).unwrap_or_default();
                    let _ = tokio::fs::write(&path, json).await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use mb_core::Clock as _;

    fn make_tracker() -> PositionTracker {
        PositionTracker::new(None)
    }

    #[test]
    fn test_long_sl_hit_by_low() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        let closed = tracker.check_candle("AAPL", 102.0, 94.0, 101.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].reason, ExitReason::StopLoss);
    }

    #[test]
    fn test_long_tp_hit_by_high() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        let closed = tracker.check_candle("AAPL", 112.0, 99.0, 111.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].reason, ExitReason::TakeProfit);
    }

    #[test]
    fn test_long_sl_priority_over_tp() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        let closed = tracker.check_candle("AAPL", 111.0, 94.0, 105.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].reason, ExitReason::StopLoss);
    }

    #[test]
    fn test_short_sl_hit_by_high() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Sell, Some(105.0), Some(90.0));
        let closed = tracker.check_candle("AAPL", 106.0, 98.0, 104.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].reason, ExitReason::StopLoss);
    }

    #[test]
    fn test_short_tp_hit_by_low() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Sell, Some(105.0), Some(90.0));
        let closed = tracker.check_candle("AAPL", 101.0, 88.0, 89.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].reason, ExitReason::TakeProfit);
    }

    #[test]
    fn test_no_hit_keeps_position() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        let closed = tracker.check_candle("AAPL", 105.0, 98.0, 103.0);
        assert!(closed.is_empty());
        assert!(tracker.has_position("AAPL"));
    }

    #[test]
    fn test_different_ticker_ignored() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        let closed = tracker.check_candle("GOOG", 120.0, 80.0, 100.0);
        assert!(closed.is_empty());
        assert!(tracker.has_position("AAPL"));
    }

    #[test]
    fn test_close_removes_position() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        tracker.check_candle("AAPL", 102.0, 94.0, 100.0);
        assert!(!tracker.has_position("AAPL"));
    }

    // ─── broker reconciliation ───────────────────────────────────────

    fn broker_pos(ticker: &str, quantity: i32, price: f64) -> PositionView {
        PositionView {
            instrument: ticker.to_string(),
            quantity,
            average_price: price,
            current_price: price,
            pnl: 0.0,
            pnl_pct: 0.0,
            total_value: price * quantity as f64,
        }
    }

    #[test]
    fn test_sync_drops_positions_the_broker_no_longer_holds() {
        // Broker-side stop fired: shares are gone, but the tracker still blocked
        // the ticker forever.
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), None);
        tracker.open("MSFT", 200.0, 5.0, Action::Buy, None, None);

        let removed = tracker.sync(&[broker_pos("MSFT", 5, 210.0)]);
        assert_eq!(removed, vec!["AAPL".to_string()]);
        assert!(!tracker.has_position("AAPL"));
        assert!(tracker.has_position("MSFT"));
    }

    #[test]
    fn test_sync_adopts_positions_the_bot_never_opened() {
        // Bought manually or held across a restart: invisible before, so the bot
        // would open a second one.
        let mut tracker = make_tracker();
        let removed = tracker.sync(&[broker_pos("AAPL", 7, 150.0)]);
        assert!(removed.is_empty());
        assert!(tracker.has_position("AAPL"));
        let pos = &tracker.positions()[0];
        assert_eq!(pos.entry_price, 150.0);
        assert_eq!(pos.quantity, 7.0);
        assert_eq!(pos.action, Action::Buy);
        // Adopted positions carry no invented exit levels.
        assert!(pos.stop_loss.is_none() && pos.take_profit.is_none());
    }

    #[test]
    fn test_sync_adopts_a_short_and_ignores_zero_balances() {
        let mut tracker = make_tracker();
        tracker.sync(&[broker_pos("AAPL", -4, 90.0), broker_pos("ZERO", 0, 90.0)]);
        assert_eq!(tracker.positions()[0].action, Action::Sell);
        assert!(!tracker.has_position("ZERO"));
    }

    #[test]
    fn test_sync_keeps_state_when_no_key_matches() {
        // A broker keying positions by uid returns nothing that matches a ticker;
        // wiping local state there would let the bot re-buy real positions.
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), None);
        let removed = tracker.sync(&[broker_pos("BBG004730N88", 10, 100.0)]);
        assert!(removed.is_empty());
        assert!(tracker.has_position("AAPL"));
    }

    #[test]
    fn test_sync_leaves_pending_entries_alone() {
        // The entry order may still be working; confirm_fill owns that transition.
        let mut tracker = make_tracker();
        tracker.open_pending(
            "AAPL",
            100.0,
            10.0,
            Action::Buy,
            Some(95.0),
            None,
            "o-1".into(),
        );
        tracker.sync(&[]);
        assert!(tracker.has_position("AAPL"));
        assert_eq!(tracker.pending_entries().len(), 1);
    }

    // ─── pending entries ─────────────────────────────────────────────

    #[test]
    fn test_pending_entry_confirms_on_fill() {
        let mut tracker = make_tracker();
        tracker.open_pending("AAPL", 100.0, 10.0, Action::Buy, None, None, "o-1".into());
        assert_eq!(tracker.pending_entries().len(), 1);
        tracker.confirm_fill("AAPL");
        assert!(tracker.pending_entries().is_empty());
        assert!(tracker.has_position("AAPL"));
    }

    #[test]
    fn test_abandon_forgets_without_recording_an_exit() {
        // A never-filled order is not a closed trade.
        let mut tracker = make_tracker();
        tracker.open_pending("AAPL", 100.0, 10.0, Action::Buy, None, None, "o-1".into());
        assert!(tracker.abandon("AAPL"));
        assert!(!tracker.has_position("AAPL"));
        assert!(!tracker.abandon("AAPL"), "second abandon is a no-op");
    }

    // ─── broker stop bookkeeping ─────────────────────────────────────

    #[test]
    fn test_stop_order_ids_round_trip() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), Some(110.0));
        tracker.set_stop_orders("AAPL", vec!["sl-1".into(), "tp-1".into()]);
        assert_eq!(
            tracker.take_stop_orders("AAPL"),
            vec!["sl-1".to_string(), "tp-1".to_string()]
        );
        // Taken, not duplicated: a second take yields nothing to cancel twice.
        assert!(tracker.take_stop_orders("AAPL").is_empty());
        assert!(tracker.has_position("AAPL"));
    }

    #[test]
    fn test_explicit_close_drops_tracking() {
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 10.0, Action::Buy, Some(95.0), None);
        assert!(tracker.close("AAPL", 99.0));
        assert!(!tracker.has_position("AAPL"));
        assert!(!tracker.close("AAPL", 99.0));
    }

    #[test]
    fn test_check_candle_reports_quantity_and_action_for_the_close_order() {
        // The caller needs size and direction to send the real broker close.
        let mut tracker = make_tracker();
        tracker.open("AAPL", 100.0, 12.0, Action::Buy, Some(95.0), Some(110.0));
        let closed = tracker.check_candle("AAPL", 102.0, 94.0, 96.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].quantity, 12.0);
        assert_eq!(closed[0].action, Action::Buy);
        assert_eq!(closed[0].reason, ExitReason::StopLoss);
    }

    /// A private directory per test, removed when the guard drops.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "mb-tracker-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            Scratch(dir)
        }

        fn file(&self) -> JsonStateFile {
            JsonStateFile::new(self.0.join("positions.json"))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn held(ticker: &str, quantity: i32) -> PositionView {
        PositionView {
            instrument: ticker.to_string(),
            quantity,
            average_price: 285.0,
            current_price: 290.0,
            pnl: 0.0,
            pnl_pct: 0.0,
            total_value: 0.0,
        }
    }

    #[test]
    fn positions_come_back_from_the_state_file_with_their_stop_ids() {
        let scratch = Scratch::new();
        let mut before = PositionTracker::with_state_file(None, scratch.file());
        before.open("SBER", 285.0, 10.0, Action::Buy, Some(270.0), Some(300.0));
        before.set_stop_orders("SBER", vec!["sl-1".into(), "tp-1".into()]);
        before.open("GAZP", 130.0, 5.0, Action::Sell, None, None);

        // A restart: a new tracker on the same file.
        let mut after = PositionTracker::with_state_file(None, scratch.file());
        assert_eq!(after.positions().len(), 2);
        assert_eq!(
            after.take_stop_orders("SBER"),
            vec!["sl-1".to_string(), "tp-1".to_string()]
        );
        // The levels came back too, so the wick check still guards the position.
        let closed = after.check_candle("SBER", 290.0, 269.0, 280.0);
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0].reason, ExitReason::StopLoss);
    }

    #[test]
    fn sync_hands_over_the_stops_of_a_position_the_broker_no_longer_holds() {
        let mut tracker = make_tracker();
        tracker.open("SBER", 285.0, 10.0, Action::Buy, Some(270.0), Some(300.0));
        tracker.set_stop_orders("SBER", vec!["sl-1".into(), "tp-1".into()]);

        // The broker's stop fired while the bot looked elsewhere.
        let dropped = tracker.sync(&[]);
        assert_eq!(dropped, vec!["SBER".to_string()]);
        assert_eq!(
            tracker.take_orphaned_stops(),
            vec!["sl-1".to_string(), "tp-1".to_string()],
            "the caller needs both ids: the one that fired will refuse, its sibling must go"
        );
        assert!(tracker.take_orphaned_stops().is_empty(), "reported once");
    }

    #[test]
    fn sync_reports_the_positions_it_adopted() {
        let mut tracker = make_tracker();
        let sber = held("SBER", 10);
        assert!(tracker.sync(std::slice::from_ref(&sber)).is_empty());
        assert_eq!(tracker.take_adopted(), vec!["SBER".to_string()]);
        // Nothing new on the next pass.
        tracker.sync(std::slice::from_ref(&sber));
        assert!(tracker.take_adopted().is_empty());
    }

    #[test]
    fn an_unreadable_state_file_starts_empty() {
        let scratch = Scratch::new();
        std::fs::create_dir_all(&scratch.0).unwrap();
        std::fs::write(scratch.0.join("positions.json"), b"{ not json").unwrap();
        let tracker = PositionTracker::with_state_file(None, scratch.file());
        assert!(tracker.positions().is_empty());
    }

    #[test]
    fn a_dropped_restored_position_is_gone_from_the_state_file_too() {
        let scratch = Scratch::new();
        let mut before = PositionTracker::with_state_file(None, scratch.file());
        before.open("SBER", 285.0, 10.0, Action::Buy, Some(270.0), Some(300.0));
        let mut after = PositionTracker::with_state_file(None, scratch.file());
        after.sync(&[]);
        // A third start finds nothing to restore.
        let again = PositionTracker::with_state_file(None, scratch.file());
        assert!(again.positions().is_empty());
    }

    /// `opened_at` follows the injected clock (plan 09, stage D): a test
    /// pins the entry instant instead of sleeping around `Utc::now()`.
    #[test]
    fn opened_at_follows_the_injected_clock() {
        let clock = Arc::new(mb_core::FixedClock::at(
            chrono::Utc
                .with_ymd_and_hms(2026, 12, 31, 15, 44, 0)
                .unwrap(),
        ));
        let mut tracker = make_tracker().with_clock(clock.clone());
        tracker.open("SBER", 250.0, 10.0, Action::Buy, Some(242.0), Some(270.0));
        assert_eq!(tracker.positions()[0].opened_at, clock.now());
        clock.advance(chrono::Duration::hours(1));
        assert_ne!(tracker.positions()[0].opened_at, clock.now());
    }
}

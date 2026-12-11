use chrono::{DateTime, Utc};
use mb_core::PositionView;
use mb_decision::agent::{Action, DecisionMemory};
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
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
}

impl PositionTracker {
    pub fn new(memory: Option<Arc<RwLock<DecisionMemory>>>) -> Self {
        PositionTracker {
            positions: Vec::new(),
            memory,
        }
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
        self.positions.push(TrackedPosition {
            ticker: ticker.to_string(),
            entry_price,
            quantity,
            action,
            stop_loss,
            take_profit,
            opened_at: Utc::now(),
            pending: false,
            entry_order_id: None,
            stop_order_ids: Vec::new(),
        });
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
        self.open(
            ticker,
            entry_price,
            quantity,
            action,
            stop_loss,
            take_profit,
        );
        if let Some(pos) = self.positions.last_mut() {
            pos.pending = true;
            pos.entry_order_id = Some(entry_order_id);
        }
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
        for pos in self.positions.iter_mut().filter(|p| p.ticker == ticker) {
            pos.pending = false;
        }
    }

    /// Record broker-side stop ids for a tracked ticker (placed after a confirmed fill).
    pub fn set_stop_orders(&mut self, ticker: &str, ids: Vec<String>) {
        for pos in self.positions.iter_mut().filter(|p| p.ticker == ticker) {
            pos.stop_order_ids = ids.clone();
        }
    }

    /// Take the broker stop ids of `ticker`, leaving the tracked position alone.
    /// The caller cancels them (an exited position must not keep a live sibling stop).
    pub fn take_stop_orders(&mut self, ticker: &str) -> Vec<String> {
        let mut ids = Vec::new();
        for pos in self.positions.iter_mut().filter(|p| p.ticker == ticker) {
            ids.append(&mut pos.stop_order_ids);
        }
        ids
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
    /// Pending entries are left alone: the order may still be working, and
    /// [`Self::confirm_fill`] owns that transition.
    ///
    /// Returns the tickers dropped because the broker no longer holds them.
    pub fn sync(&mut self, broker_positions: &[PositionView]) -> Vec<String> {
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
        for pos in std::mem::take(&mut self.positions) {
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
                opened_at: Utc::now(),
                pending: false,
                entry_order_id: None,
                stop_order_ids: Vec::new(),
            });
        }
        removed
    }

    /// Forget a pending entry whose order never filled (rejected/cancelled).
    /// Unlike [`Self::close`] this records no exit: no position ever existed.
    pub fn abandon(&mut self, ticker: &str) -> bool {
        let before = self.positions.len();
        self.positions.retain(|p| p.ticker != ticker);
        self.positions.len() != before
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
}

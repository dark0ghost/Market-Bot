//! Offline replay of a rule-based strategy over historical candles.
//!
//! [`ReplayBroker`] serves candles only up to a cursor (no lookahead) and fills
//! market orders at the next bar's open; [`run`] walks the cursor bar by bar and
//! mirrors the live loop: analyze only while flat, exit on SL/TP wicks.

use crate::agent::Action;
use crate::config::RiskManagementConfig;
use crate::core::*;
use crate::execution::{ExitReason, PositionTracker, risk_gate};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::path::Path;
use std::sync::Mutex;

/// Trading costs applied to every fill, in basis points of the notional.
pub struct Costs {
    pub commission_bps: f64,
    pub slippage_bps: f64,
}

/// Single-instrument broker over a fixed candle series.
pub struct ReplayBroker {
    ticker: String,
    bars: Vec<Candle>,
    costs: Costs,
    state: Mutex<State>,
}

struct State {
    cursor: usize,
    cash: f64,
    qty: i32,
    avg: f64,
}

impl ReplayBroker {
    pub fn new(bars: Vec<Candle>, cash: f64, costs: Costs) -> Self {
        ReplayBroker {
            ticker: bars.first().map(|c| c.ticker.clone()).unwrap_or_default(),
            bars,
            costs,
            state: Mutex::new(State {
                cursor: 0,
                cash,
                qty: 0,
                avg: 0.0,
            }),
        }
    }

    /// Make bar `t` the "current" one: its close is the last known price.
    pub fn set_cursor(&self, t: usize) {
        self.state.lock().unwrap().cursor = t.min(self.bars.len().saturating_sub(1));
    }

    /// Cash plus the position marked at the current close.
    pub fn equity(&self) -> f64 {
        let s = self.state.lock().unwrap();
        s.cash + s.qty as f64 * self.bars[s.cursor].close
    }

    /// `(quantity, average entry)` of the position still held at the end.
    pub fn position(&self) -> (i32, f64) {
        let s = self.state.lock().unwrap();
        (s.qty, s.avg)
    }
}

#[async_trait]
impl Broker for ReplayBroker {
    fn name(&self) -> &str {
        "replay"
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Other("replay".to_string())
    }

    /// Bars up to and including the cursor within the last `days`; the interval
    /// is whatever the CSV holds.
    async fn candles(
        &self,
        instrument: &str,
        _interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        if instrument != self.ticker {
            bail!("replay has only {}, not {instrument}", self.ticker);
        }
        let cursor = self.state.lock().unwrap().cursor;
        let seen = &self.bars[..=cursor];
        let from = seen[cursor].time - chrono::Duration::days(days as i64);
        Ok(seen[seen.partition_point(|c| c.time < from)..].to_vec())
    }

    async fn last_price(&self, _instrument: &str) -> Result<f64> {
        Ok(self.bars[self.state.lock().unwrap().cursor].close)
    }

    async fn order_book(&self, _instrument: &str, _depth: u32) -> Result<OrderBook> {
        bail!("replay has no order book")
    }

    /// `price: None` fills at the next bar's open (the decision was made on this
    /// bar's close); `Some(p)` fills at `p` inside the current bar — used for the
    /// SL/TP exits. Slippage moves the fill against the order, commission is
    /// charged on the notional.
    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        let mut s = self.state.lock().unwrap();
        let base = match request.price {
            Some(p) => p,
            None => self
                .bars
                .get(s.cursor + 1)
                .map(|c| c.open)
                .context("no next bar to fill a market order at")?,
        };
        let slip = self.costs.slippage_bps / 10_000.0;
        let fill = match request.action {
            OrderAction::Buy => base * (1.0 + slip),
            OrderAction::Sell => base * (1.0 - slip),
        };
        let notional = fill * request.quantity as f64;
        let fee = notional * self.costs.commission_bps / 10_000.0;
        match request.action {
            OrderAction::Buy => {
                if notional + fee > s.cash {
                    bail!("insufficient cash: {:.2} < {:.2}", s.cash, notional + fee);
                }
                s.cash -= notional + fee;
                s.avg = (s.avg * s.qty as f64 + notional) / (s.qty + request.quantity) as f64;
                s.qty += request.quantity;
            }
            OrderAction::Sell => {
                if request.quantity > s.qty {
                    bail!("insufficient position: {} < {}", s.qty, request.quantity);
                }
                s.cash += notional - fee;
                s.qty -= request.quantity;
            }
        }
        Ok(OrderResponse {
            commission: fee,
            order_id: format!("replay_{}", s.cursor),
            client_order_id: request.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: request.quantity,
            price: Some(fill),
            avg_fill_price: Some(fill),
            status: OrderStatus::Filled,
            created_at: self.bars[s.cursor].time,
            message: "replay fill".to_string(),
        })
    }

    async fn cancel_order(&self, _order_id: &str) -> Result<()> {
        Ok(())
    }

    async fn get_orders(&self, _instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        Ok(Vec::new())
    }

    async fn get_order_status(&self, _order_id: &str) -> Result<OrderStatus> {
        Ok(OrderStatus::Filled)
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        let s = self.state.lock().unwrap();
        let price = self.bars[s.cursor].close;
        let positions = (s.qty > 0)
            .then(|| PositionView {
                instrument: self.ticker.clone(),
                quantity: s.qty,
                average_price: s.avg,
                current_price: price,
                pnl: (price - s.avg) * s.qty as f64,
                pnl_pct: (price - s.avg) / s.avg * 100.0,
                total_value: price * s.qty as f64,
            })
            .into_iter()
            .collect::<Vec<_>>();
        let total_pnl = positions.iter().map(|p| p.pnl).sum();
        Ok(PortfolioView {
            account_id: "replay".to_string(),
            total_balance: s.cash,
            available_balance: s.cash,
            total_value: s.cash + s.qty as f64 * price,
            positions,
            total_pnl,
        })
    }

    async fn balance(&self) -> Result<f64> {
        Ok(self.state.lock().unwrap().cash)
    }

    fn account_id(&self) -> &str {
        "replay"
    }
}

/// Load `time,open,high,low,close,volume` rows; `time` is unix seconds or
/// RFC 3339. A non-numeric first row is taken as a header.
pub fn load_csv(path: &Path, ticker: &str) -> Result<Vec<Candle>> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let mut bars = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        if line.trim().is_empty() || (i == 0 && f.get(1).is_some_and(|v| v.parse::<f64>().is_err()))
        {
            continue;
        }
        let at = || format!("{}:{}", path.display(), i + 1);
        if f.len() < 6 {
            bail!("{}: expected time,open,high,low,close,volume", at());
        }
        let mut num = [0.0; 5];
        for (j, v) in num.iter_mut().enumerate() {
            *v = f[j + 1]
                .parse()
                .with_context(|| format!("{}: bad number {:?}", at(), f[j + 1]))?;
        }
        let [open, high, low, close, volume] = num;
        if ![open, high, low, close]
            .into_iter()
            .all(|p: f64| p.is_finite() && p > 0.0)
            || high < low
        {
            bail!("{}: prices must be positive with high >= low", at());
        }
        let time = match f[0].parse::<i64>() {
            Ok(secs) => DateTime::from_timestamp(secs, 0),
            Err(_) => DateTime::parse_from_rfc3339(f[0])
                .ok()
                .map(|t| t.with_timezone(&Utc)),
        }
        .with_context(|| format!("{}: bad time {:?}", at(), f[0]))?;
        bars.push(Candle {
            open,
            high,
            low,
            close,
            volume,
            time,
            ticker: ticker.to_string(),
        });
    }
    if bars.len() < 2 {
        bail!("{}: need at least 2 candles", path.display());
    }
    bars.sort_by_key(|c| c.time);
    Ok(bars)
}

/// Write candles in the format [`load_csv`] reads (time as unix seconds).
pub fn write_csv(path: &Path, bars: &[Candle]) -> Result<()> {
    let mut out = String::from("time,open,high,low,close,volume\n");
    for c in bars {
        out.push_str(&format!(
            "{},{},{},{},{},{}\n",
            c.time.timestamp(),
            c.open,
            c.high,
            c.low,
            c.close,
            c.volume
        ));
    }
    std::fs::write(path, out).with_context(|| format!("failed to write {}", path.display()))
}

#[derive(Debug)]
pub struct Report {
    pub initial: f64,
    pub final_equity: f64,
    /// Largest peak-to-trough equity drop, as a fraction of the peak.
    pub max_drawdown: f64,
    /// Closed round trips; a position still open at the end is only marked.
    pub trades: u32,
    pub wins: u32,
    /// Profit banked by the closed trades, excluding the open position.
    pub realized: f64,
    /// `(quantity, entry price, last close)` of a position left open at the end.
    pub open: Option<(i32, f64, f64)>,
}

impl Report {
    pub fn pnl(&self) -> f64 {
        self.final_equity - self.initial
    }

    pub fn win_rate(&self) -> f64 {
        if self.trades == 0 {
            0.0
        } else {
            self.wins as f64 / self.trades as f64
        }
    }

    /// Unrealized profit of the position left open, if any.
    pub fn open_pnl(&self) -> f64 {
        self.open
            .map(|(qty, avg, last)| (last - avg) * qty as f64)
            .unwrap_or(0.0)
    }
}

impl std::fmt::Display for Report {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "PnL {:+.2} ({:+.2}%) | max drawdown {:.2}% | trades {} | win rate {:.1}% | realized {:+.2}",
            self.pnl(),
            self.pnl() / self.initial * 100.0,
            self.max_drawdown * 100.0,
            self.trades,
            self.win_rate() * 100.0,
            self.realized
        )?;
        match self.open {
            // Without this the positive PnL of an unfinished trade reads as if
            // the closed ones made it.
            Some((qty, avg, _)) => write!(
                f,
                " | open {qty} @ {avg:.2} (unrealized {:+.2}) | final equity {:.2}",
                self.open_pnl(),
                self.final_equity
            ),
            None => write!(f, " | final equity {:.2}", self.final_equity),
        }
    }
}

/// Walk every bar: SL/TP exits first, then — while flat — the strategy's first
/// signal decides; equity is marked at each close.
///
/// ponytail: long-only — a Sell while flat would open a short live, here it is
/// ignored; add short accounting when a short strategy is backtested.
pub async fn run(
    broker: &ReplayBroker,
    strategy: &dyn Strategy,
    max_position_pct: f64,
    min_confidence: f64,
    risk: Option<&RiskManagementConfig>,
) -> Result<Report> {
    let ticker = broker.ticker.clone();
    // Defaults match the live agent.
    let (sl, tp) = risk
        .map(RiskManagementConfig::sl_tp_fractions)
        .unwrap_or((0.03, 0.10));
    let initial = broker.equity();
    let mut tracker = PositionTracker::new(None);
    let mut cash_before = 0.0;
    // Daily loss breaker, same as the live path: without it a backtest keeps
    // trading through a losing day the bot would have stopped, and the PnL
    // reads better than the bot can deliver.
    let mut day_start: Option<(chrono::NaiveDate, f64)> = None;
    let (mut peak, mut max_drawdown, mut trades, mut wins, mut realized) =
        (initial, 0.0_f64, 0, 0, 0.0_f64);

    for (t, bar) in broker.bars.iter().enumerate() {
        broker.set_cursor(t);
        for exit in tracker.check_candle(&ticker, bar.high, bar.low, bar.close) {
            log::info!(
                "[replay] bar {t}: exit {} @ {:.2} ({:?})",
                exit.quantity,
                exit.exit_price,
                exit.reason
            );
            // A gap through the level fills at the open, not at the level.
            let price = match exit.reason {
                ExitReason::StopLoss => exit.exit_price.min(bar.open),
                ExitReason::TakeProfit => exit.exit_price.max(bar.open),
            };
            broker
                .place_order(order(
                    &ticker,
                    OrderAction::Sell,
                    exit.quantity as i32,
                    Some(price),
                ))
                .await?;
            trades += 1;
            let cash_now = broker.balance().await?;
            realized += cash_now - cash_before;
            if cash_now > cash_before {
                wins += 1;
            }
            cash_before = cash_now;
        }

        // The last bar has no next open to fill at.
        if t + 1 < broker.bars.len() && !tracker.has_position(&ticker) {
            let signals = match strategy.analyze(broker, &ticker).await {
                Ok(s) => s,
                Err(e) => {
                    log::warn!("[replay] bar {t}: strategy error: {e}");
                    Vec::new()
                }
            };
            if let Some(s) = signals.first()
                && s.action == OrderAction::Buy
                && s.confidence >= min_confidence
            {
                let price = if s.price > 0.0 { s.price } else { bar.close };
                cash_before = broker.balance().await?;
                // Same sizing as the live path: a share of cash, whole units.
                let qty = (cash_before * max_position_pct.clamp(0.0, 1.0) / price).floor() as i32;
                if qty > 0 {
                    // Same gate as the live path, on the bar's own date (MSK), so
                    // the breaker re-anchors at the day boundary rather than now().
                    let day = (bar.time + chrono::Duration::hours(3)).date_naive();
                    let (pnl_today, start) =
                        risk_gate::daily_pnl(&mut day_start, day, broker.equity());
                    let input = risk_gate::PreTradeInput {
                        available_balance: cash_before,
                        open_positions: u32::from(tracker.has_position(&ticker)),
                        order_value: qty as f64 * price,
                        daily_pnl: pnl_today,
                        daily_starting_balance: start.max(1.0),
                    };
                    let blocked = match risk_gate::evaluate_pre_trade(&input, risk) {
                        risk_gate::PreTradeCheck::Reject(reason) => {
                            log::info!("[replay] bar {t}: order blocked by risk gate: {reason}");
                            true
                        }
                        risk_gate::PreTradeCheck::Allow => false,
                    };
                    if !blocked {
                        match broker
                            .place_order(order(&ticker, OrderAction::Buy, qty, None))
                            .await
                        {
                            Ok(r) => {
                                let fill = r.avg_fill_price.unwrap_or(price);
                                tracker.open(
                                    &ticker,
                                    fill,
                                    qty as f64,
                                    Action::Buy,
                                    Some(price * (1.0 - sl)),
                                    Some(price * (1.0 + tp)),
                                );
                            }
                            Err(e) => log::warn!("[replay] bar {t}: buy rejected: {e}"),
                        }
                    }
                }
            }
        }

        let equity = broker.equity();
        peak = peak.max(equity);
        max_drawdown = max_drawdown.max((peak - equity) / peak);
    }

    Ok(Report {
        initial,
        final_equity: broker.equity(),
        max_drawdown,
        trades,
        wins,
        realized,
        open: {
            let s = broker.position();
            (s.0 > 0).then_some((s.0, s.1, broker.bars[broker.bars.len() - 1].close))
        },
    })
}

fn order(ticker: &str, action: OrderAction, quantity: i32, price: Option<f64>) -> OrderRequest {
    OrderRequest {
        instrument: ticker.to_string(),
        action,
        order_type: if price.is_some() {
            OrderType::Limit
        } else {
            OrderType::Market
        },
        quantity,
        price,
        account_id: "replay".to_string(),
        client_order_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(t: i64, o: f64, h: f64, l: f64, c: f64) -> Candle {
        Candle {
            open: o,
            high: h,
            low: l,
            close: c,
            volume: 1.0,
            time: DateTime::from_timestamp(1_700_000_000 + t * 300, 0).unwrap(),
            ticker: "SBER".to_string(),
        }
    }

    /// Buys on its `buy_on`-th call (or on every call when `always`); records what
    /// every call could see.
    struct Scripted {
        buy_on: Option<usize>,
        always: bool,
        seen: Mutex<Vec<(usize, DateTime<Utc>, f64)>>,
    }

    #[async_trait]
    impl Strategy for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }
        fn kind(&self) -> StrategyKind {
            StrategyKind::Custom("scripted".into())
        }
        async fn on_start(&mut self, _broker: &dyn Broker) -> Result<()> {
            Ok(())
        }
        async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>> {
            let candles = broker
                .candles(instrument, CandleInterval::Min5, 365)
                .await?;
            let price = broker.last_price(instrument).await?;
            let mut seen = self.seen.lock().unwrap();
            seen.push((candles.len(), candles.last().unwrap().time, price));
            Ok((self.always || self.buy_on == Some(seen.len() - 1))
                .then(|| Signal {
                    ticker: instrument.to_string(),
                    timestamp: Utc::now(),
                    action: OrderAction::Buy,
                    confidence: 1.0,
                    price,
                    source: "scripted".into(),
                    metadata: Default::default(),
                })
                .into_iter()
                .collect())
        }
        async fn on_tick(&mut self, _broker: &dyn Broker) -> Result<()> {
            Ok(())
        }
        fn validate(&self) -> Result<()> {
            Ok(())
        }
    }

    fn free() -> Costs {
        Costs {
            commission_bps: 0.0,
            slippage_bps: 0.0,
        }
    }

    #[tokio::test]
    async fn csv_round_trip() {
        let bars = vec![
            bar(0, 100.5, 101.25, 99.75, 100.0),
            bar(1, 100.0, 102.0, 99.0, 101.5),
        ];
        let path = std::env::temp_dir().join(format!("replay_rt_{}.csv", std::process::id()));
        write_csv(&path, &bars).unwrap();
        let back = load_csv(&path, "SBER").unwrap();
        std::fs::remove_file(&path).ok();
        assert_eq!(back.len(), 2);
        for (a, b) in bars.iter().zip(&back) {
            assert_eq!(
                (a.time, a.open, a.high, a.low, a.close),
                (b.time, b.open, b.high, b.low, b.close)
            );
        }
    }

    #[tokio::test]
    async fn strategy_never_sees_the_next_bar() {
        let bars: Vec<Candle> = (0..6)
            .map(|t| bar(t, 100.0, 101.0, 99.0, 100.0 + t as f64))
            .collect();
        let broker = ReplayBroker::new(bars.clone(), 1_000.0, free());
        let spy = Scripted {
            buy_on: None,
            always: false,
            seen: Mutex::new(Vec::new()),
        };
        run(&broker, &spy, 1.0, 0.5, None).await.unwrap();

        let seen = spy.seen.lock().unwrap();
        // Every bar but the last (nothing to fill at) is analyzed once.
        assert_eq!(seen.len(), bars.len() - 1);
        for (t, (len, last_time, price)) in seen.iter().enumerate() {
            assert_eq!(*len, t + 1, "bar {t}");
            assert_eq!(*last_time, bars[t].time, "bar {t}");
            assert_eq!(*price, bars[t].close, "bar {t}");
        }
    }

    #[tokio::test]
    async fn market_order_fills_at_next_open_with_costs() {
        let bars = vec![
            bar(0, 90.0, 95.0, 85.0, 95.0),
            bar(1, 100.0, 100.0, 100.0, 100.0),
        ];
        let costs = Costs {
            commission_bps: 5.0,
            slippage_bps: 10.0,
        };
        let broker = ReplayBroker::new(bars, 10_000.0, costs);
        let r = broker
            .place_order(order("SBER", OrderAction::Buy, 10, None))
            .await
            .unwrap();
        // open[1] = 100, +10 bps slippage = 100.1; fee 5 bps of 1001.
        assert!((r.avg_fill_price.unwrap() - 100.1).abs() < 1e-9);
        let cash = broker.balance().await.unwrap();
        assert!(
            (cash - (10_000.0 - 1_001.0 - 0.5005)).abs() < 1e-6,
            "{cash}"
        );
    }

    #[tokio::test]
    async fn metrics_on_a_known_path() {
        // Buy signal on bar 0 (close 100) fills at open[1] = 100 for 10 units,
        // SL 97 / TP 110. Bar 1 dips to 99 close (1% drawdown), bar 2 wicks to
        // 111 and takes profit at 110: +100 on 1000.
        let bars = vec![
            bar(0, 100.0, 100.0, 100.0, 100.0),
            bar(1, 100.0, 100.0, 98.0, 99.0),
            bar(2, 105.0, 111.0, 104.0, 108.0),
            bar(3, 108.0, 108.0, 108.0, 108.0),
        ];
        let broker = ReplayBroker::new(bars, 1_000.0, free());
        let strategy = Scripted {
            buy_on: Some(0),
            always: false,
            seen: Mutex::new(Vec::new()),
        };
        let risk = RiskManagementConfig {
            max_loss_pct: 5.0,
            take_profit_pct: 10.0,
            stop_loss_pct: 3.0,
            max_open_positions: 1,
            min_balance_reserve: 0.0,
        };
        let r = run(&broker, &strategy, 1.0, 0.5, Some(&risk))
            .await
            .unwrap();

        assert!((r.pnl() - 100.0).abs() < 1e-6, "{r}");
        assert!((r.max_drawdown - 0.01).abs() < 1e-9, "{r}");
        assert_eq!((r.trades, r.wins), (1, 1));
        assert_eq!(r.win_rate(), 1.0);
    }

    /// The daily loss breaker must stop the backtest where the live bot stops:
    /// once the day is down past `max_loss_pct`, later signals do not reach the
    /// broker. Without this the backtest keeps trading through a day the bot
    /// would have sat out, and its PnL reads better than the bot can deliver.
    #[tokio::test]
    async fn daily_loss_breaker_blocks_entries_after_the_limit_is_hit() {
        // All bars inside one MSK trading day. Bar 0 buys at 100 (all-in, so the
        // position is the whole equity); bar 1 wicks to 96 and stops out at 97 —
        // a 3% loss, past the 2% breaker. Bars 2 and 3 signal again and must be
        // refused.
        let bars = vec![
            bar(0, 100.0, 100.0, 100.0, 100.0),
            bar(1, 100.0, 100.5, 96.0, 97.0),
            bar(2, 96.0, 97.0, 95.0, 96.0),
            bar(3, 96.0, 97.0, 95.0, 96.0),
        ];
        let broker = ReplayBroker::new(bars, 1_000.0, free());
        let strategy = Scripted {
            buy_on: None,
            always: true,
            seen: Mutex::new(Vec::new()),
        };
        let risk = RiskManagementConfig {
            max_loss_pct: 2.0,
            take_profit_pct: 50.0,
            stop_loss_pct: 3.0,
            max_open_positions: 1,
            min_balance_reserve: 0.0,
        };
        let r = run(&broker, &strategy, 1.0, 0.5, Some(&risk))
            .await
            .unwrap();

        // Exactly one round trip — the stop-out. No re-entry after it, and the
        // account is flat rather than long a fresh position.
        assert_eq!(r.trades, 1, "{r}");
        assert_eq!(broker.position().0, 0, "blocked entry must not fill");
        assert!(
            r.realized < 0.0,
            "the breaker only trips on a real loss: {r}"
        );
    }
}

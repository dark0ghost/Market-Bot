use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::HashMap;

// ─── Market Data Types ───────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum CandleInterval {
    Min1,
    Min5,
    Min15,
    Hour1,
    Hour4,
    Day1,
    Week1,
    Month1,
}

impl CandleInterval {
    pub const fn as_str(&self) -> &'static str {
        match self {
            CandleInterval::Min1 => "1m",
            CandleInterval::Min5 => "5m",
            CandleInterval::Min15 => "15m",
            CandleInterval::Hour1 => "1h",
            CandleInterval::Hour4 => "4h",
            CandleInterval::Day1 => "1d",
            CandleInterval::Week1 => "1w",
            CandleInterval::Month1 => "1M",
        }
    }

    /// Parse a configured interval label (`"5m"`, `"1h"`, `"1d"`, `"1M"`).
    ///
    /// The month forms are matched *before* lowercasing: `"1M".to_lowercase()` is
    /// `"1m"`, so a single lowercase pass would silently turn a month into a minute.
    pub fn parse(label: &str) -> Option<Self> {
        let trimmed = label.trim();
        if matches!(trimmed, "1M" | "1month" | "1Month" | "1mo") {
            return Some(CandleInterval::Month1);
        }
        Some(match trimmed.to_lowercase().as_str() {
            "1m" | "1min" => CandleInterval::Min1,
            "5m" | "5min" => CandleInterval::Min5,
            "15m" | "15min" => CandleInterval::Min15,
            "1h" | "1hour" | "60m" => CandleInterval::Hour1,
            "4h" | "4hour" => CandleInterval::Hour4,
            "1d" | "1day" | "day" => CandleInterval::Day1,
            "1w" | "1week" | "week" => CandleInterval::Week1,
            "1month" | "month" => CandleInterval::Month1,
            _ => return None,
        })
    }

    /// Minutes one bar of this interval spans.
    pub const fn bar_minutes(&self) -> u32 {
        match self {
            CandleInterval::Min1 => 1,
            CandleInterval::Min5 => 5,
            CandleInterval::Min15 => 15,
            CandleInterval::Hour1 => 60,
            CandleInterval::Hour4 => 4 * 60,
            CandleInterval::Day1 => 24 * 60,
            CandleInterval::Week1 => 7 * 24 * 60,
            CandleInterval::Month1 => 30 * 24 * 60,
        }
    }

    /// Calendar days of history that comfortably cover `bars` candles of this
    /// interval. `Broker::candles` takes a day count, and a strategy asking for
    /// 100 five-minute bars does not want 100 *days* of them.
    ///
    /// Intraday counts are converted through an ~14h MOEX session and doubled to
    /// absorb weekends and holidays; daily and coarser pad by a fifth.
    pub const fn days_for_bars(&self, bars: u32) -> u32 {
        let days = match self {
            CandleInterval::Day1 => bars,
            CandleInterval::Week1 => bars.saturating_mul(7),
            CandleInterval::Month1 => bars.saturating_mul(30),
            _ => {
                let session_minutes = 14 * 60;
                let trading_days = bars
                    .saturating_mul(self.bar_minutes())
                    .div_ceil(session_minutes);
                let doubled = trading_days.saturating_mul(2);
                if doubled > 2 { doubled } else { 2 }
            }
        };
        let padded = days.saturating_add(days / 5);
        if padded > 1 { padded } else { 1 }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Candle {
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub time: DateTime<Utc>,
    pub ticker: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBookLevel {
    pub price: f64,
    pub volume: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderBook {
    pub figi: String,
    pub bids: Vec<OrderBookLevel>,
    pub asks: Vec<OrderBookLevel>,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiquidityInfo {
    pub total_bid_volume: f64,
    pub total_ask_volume: f64,
    pub bid_ask_ratio: f64,
    pub spread: f64,
}

// ─── Order Types ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum OrderAction {
    Buy,
    Sell,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum OrderType {
    Limit,
    Market,
    /// Trigger at a stop price (execute via `Broker::place_stop_order`).
    Stop,
    /// Trigger at a stop price, then fill as a limit order.
    StopLimit,
}

impl Default for OrderType {
    /// Plain limit orders are the safe default everywhere (execution needs a
    /// price bound).
    fn default() -> Self {
        OrderType::Limit
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum OrderStatus {
    New,
    PartiallyFilled,
    Filled,
    Cancelled,
    Rejected,
    Pending,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRequest {
    pub instrument: String,
    pub action: OrderAction,
    pub order_type: OrderType,
    pub quantity: i32,
    pub price: Option<f64>,
    pub account_id: String,
    pub client_order_id: Option<String>,
}

/// Stop order kind: StopLoss or TakeProfit (broker-side).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub enum StopOrderKind {
    StopLoss,
    TakeProfit,
}

/// Broker-side stop order request. For a long position: StopLoss direction = Sell,
/// stop_price below current; TakeProfit direction = Sell, stop_price above current.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StopOrderRequest {
    pub instrument: String,
    /// Direction of the child order triggered when stop_price is hit.
    pub action: OrderAction,
    pub kind: StopOrderKind,
    pub quantity: i32,
    /// Activation price (stop price).
    pub stop_price: f64,
    /// Optional limit price for stop-limit orders; if None a market order is used.
    pub price: Option<f64>,
    pub account_id: String,
    pub client_order_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderResponse {
    pub order_id: String,
    pub client_order_id: Option<String>,
    pub instrument: String,
    pub action: OrderAction,
    pub quantity: i32,
    pub filled_quantity: i32,
    pub price: Option<f64>,
    pub avg_fill_price: Option<f64>,
    pub status: OrderStatus,
    pub created_at: DateTime<Utc>,
    pub message: String,
    /// Executed commission in account currency; brokers that do not report it
    /// in the order response set 0.0 (backtest computes its own).
    #[serde(default)]
    pub commission: f64,
}

/// A broker-side stop order as listed by [`crate::traits::Broker::get_stop_orders`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StopOrderView {
    /// Id `place_stop_order` returned; `cancel_stop_order` takes it back.
    pub stop_order_id: String,
    pub instrument: String,
    /// Direction of the order the stop triggers.
    pub action: OrderAction,
    pub quantity: i32,
    pub stop_price: f64,
    /// Still waiting for its trigger, as opposed to executed, cancelled or expired.
    pub working: bool,
}

// ─── Portfolio Types ─────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PositionView {
    pub instrument: String,
    pub quantity: i32,
    pub average_price: f64,
    pub current_price: f64,
    pub pnl: f64,
    pub pnl_pct: f64,
    pub total_value: f64,
}

/// Strip the exchange suffix: `SBER@MISX`, `SBER_MISX` and `SBER_TQBR` all
/// become `SBER`.
///
/// Only a trailing code of 3+ alphanumerics is treated as a MIC/class code, so
/// tickers that legitimately contain `_` (`A_B`) survive untouched. Every broker
/// keys `PortfolioView.positions` by this form, which is what makes
/// `Broker::position(ticker)` match.
pub fn bare_ticker(instrument: &str) -> &str {
    let base = instrument.split('@').next().unwrap_or(instrument);
    match base.rfind('_') {
        Some(i)
            if base.len() - i > 3 && base[i + 1..].chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            &base[..i]
        }
        _ => base,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortfolioView {
    pub account_id: String,
    pub total_balance: f64,
    pub available_balance: f64,
    pub positions: Vec<PositionView>,
    pub total_pnl: f64,
    pub total_value: f64,
}

// ─── Broker Types ────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum BrokerKind {
    Tinkoff,
    Mock,
    Finam,
    Alor,
    Binance,
    ByBit,
    InteractiveBrokers,
    Other(String),
}

impl BrokerKind {
    pub fn as_str(&self) -> Cow<'_, str> {
        match self {
            BrokerKind::Tinkoff => Cow::Borrowed("tinkoff"),
            BrokerKind::Mock => Cow::Borrowed("mock"),
            BrokerKind::Finam => Cow::Borrowed("finam"),
            BrokerKind::Alor => Cow::Borrowed("alor"),
            BrokerKind::Binance => Cow::Borrowed("binance"),
            BrokerKind::ByBit => Cow::Borrowed("bybit"),
            BrokerKind::InteractiveBrokers => Cow::Borrowed("ib"),
            BrokerKind::Other(s) => Cow::Borrowed(s.as_str()),
        }
    }
}

// ─── Strategy Types ──────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum StrategyKind {
    Grid,
    Interval,
    Momentum,
    MeanReversion,
    Ai,
    /// Several rule-based strategies vote; the aggregator picks the winner
    Multi,
    Custom(String),
}

impl StrategyKind {
    pub fn as_str(&self) -> Cow<'_, str> {
        match self {
            StrategyKind::Grid => Cow::Borrowed("grid"),
            StrategyKind::Interval => Cow::Borrowed("interval"),
            StrategyKind::Momentum => Cow::Borrowed("momentum"),
            StrategyKind::MeanReversion => Cow::Borrowed("mean_reversion"),
            StrategyKind::Ai => Cow::Borrowed("ai"),
            StrategyKind::Multi => Cow::Borrowed("multi"),
            StrategyKind::Custom(s) => Cow::Borrowed(s.as_str()),
        }
    }
}

// ─── Time Series / Analytics Types ───────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signal {
    pub ticker: String,
    pub timestamp: DateTime<Utc>,
    pub action: OrderAction,
    pub confidence: f64,
    pub price: f64,
    pub source: String,
    pub metadata: HashMap<String, String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candle_interval_labels_are_unique() {
        let all = [
            CandleInterval::Min1,
            CandleInterval::Min5,
            CandleInterval::Min15,
            CandleInterval::Hour1,
            CandleInterval::Hour4,
            CandleInterval::Day1,
            CandleInterval::Week1,
            CandleInterval::Month1,
        ];
        let mut labels: Vec<&str> = all.iter().map(|i| i.as_str()).collect();
        assert_eq!(labels, ["1m", "5m", "15m", "1h", "4h", "1d", "1w", "1M"]);
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), all.len(), "labels must stay distinct");
    }

    #[test]
    fn broker_kind_as_str_covers_custom_variant() {
        assert_eq!(BrokerKind::Tinkoff.as_str(), "tinkoff");
        assert_eq!(BrokerKind::Mock.as_str(), "mock");
        assert_eq!(BrokerKind::Finam.as_str(), "finam");
        assert_eq!(BrokerKind::InteractiveBrokers.as_str(), "ib");
        assert_eq!(BrokerKind::Other("custom".into()).as_str(), "custom");
    }

    #[test]
    fn strategy_kind_as_str_matches_registry_keys() {
        assert_eq!(StrategyKind::Grid.as_str(), "grid");
        assert_eq!(StrategyKind::MeanReversion.as_str(), "mean_reversion");
        assert_eq!(StrategyKind::Multi.as_str(), "multi");
        assert_eq!(StrategyKind::Custom("my_edge".into()).as_str(), "my_edge");
    }

    #[test]
    fn interval_parse_maps_labels() {
        assert_eq!(CandleInterval::parse("5m"), Some(CandleInterval::Min5));
        assert_eq!(CandleInterval::parse("1h"), Some(CandleInterval::Hour1));
        assert_eq!(CandleInterval::parse("1d"), Some(CandleInterval::Day1));
        assert_eq!(CandleInterval::parse("garbage"), None);
    }

    #[test]
    fn interval_parse_keeps_month_distinct_from_minute() {
        // Regression: a single to_lowercase() pass made "1M" match "1m" (minute).
        assert_eq!(CandleInterval::parse("1M"), Some(CandleInterval::Month1));
        assert_eq!(CandleInterval::parse("1m"), Some(CandleInterval::Min1));
        assert_eq!(
            CandleInterval::parse("1month"),
            Some(CandleInterval::Month1)
        );
        assert_eq!(
            CandleInterval::parse(CandleInterval::Month1.as_str()),
            Some(CandleInterval::Month1),
            "as_str() output must round-trip through parse()"
        );
        for i in [
            CandleInterval::Min1,
            CandleInterval::Min5,
            CandleInterval::Min15,
            CandleInterval::Hour1,
            CandleInterval::Hour4,
            CandleInterval::Day1,
            CandleInterval::Week1,
            CandleInterval::Month1,
        ] {
            assert_eq!(CandleInterval::parse(i.as_str()), Some(i), "{:?}", i);
        }
    }

    #[test]
    fn days_for_bars_converts_intraday_to_days() {
        // 100 five-minute bars are well under a day of trading, not 100 days.
        assert!(CandleInterval::Min5.days_for_bars(100) <= 5);
        assert!(CandleInterval::Min1.days_for_bars(100) <= 5);
        // Daily bars need at least as many days as bars.
        assert!(CandleInterval::Day1.days_for_bars(100) >= 100);
        assert!(CandleInterval::Hour4.days_for_bars(100) > CandleInterval::Min5.days_for_bars(100));
        // Never zero: the broker calls use the value as a window.
        assert!(CandleInterval::Min1.days_for_bars(0) >= 1);
    }

    #[test]
    fn order_request_serde_round_trip() {
        let req = OrderRequest {
            instrument: "BBG004730N88".to_string(),
            action: OrderAction::Buy,
            order_type: OrderType::Limit,
            quantity: 7,
            price: Some(250.75),
            account_id: "ACC-1".to_string(),
            client_order_id: Some("cli-1".to_string()),
        };

        let json = serde_json::to_string(&req).expect("serialize");
        let back: OrderRequest = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(back.instrument, req.instrument);
        assert_eq!(back.action, req.action);
        assert_eq!(back.order_type, req.order_type);
        assert_eq!(back.quantity, req.quantity);
        assert_eq!(back.price, req.price);
        assert_eq!(back.account_id, req.account_id);
        assert_eq!(back.client_order_id, req.client_order_id);
    }

    #[test]
    fn stop_order_request_serde_round_trip() {
        let req = StopOrderRequest {
            instrument: "BBG004730N88".to_string(),
            action: OrderAction::Sell,
            kind: StopOrderKind::StopLoss,
            quantity: 3,
            stop_price: 240.0,
            price: None,
            account_id: "ACC-1".to_string(),
            client_order_id: None,
        };

        let json = serde_json::to_string(&req).expect("serialize");
        let back: StopOrderRequest = serde_json::from_str(&json).expect("deserialize");

        assert_eq!(back.action, req.action);
        assert_eq!(back.kind, req.kind);
        assert_eq!(back.quantity, req.quantity);
        assert_eq!(back.stop_price, req.stop_price);
        assert_eq!(back.price, None);
        assert_eq!(back.client_order_id, None);
    }

    #[test]
    fn market_order_serializes_without_price() {
        let req = OrderRequest {
            instrument: "SBER".to_string(),
            action: OrderAction::Sell,
            order_type: OrderType::Market,
            quantity: 1,
            price: None,
            account_id: "ACC-1".to_string(),
            client_order_id: None,
        };
        let value = serde_json::to_value(&req).expect("serialize");
        assert!(value["price"].is_null());
        assert_eq!(value["order_type"], "Market");
    }
}

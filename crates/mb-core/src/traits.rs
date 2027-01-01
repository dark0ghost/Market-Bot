use crate::types::*;
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

// ─── Broker Trait ────────────────────────────────────────────────────

#[async_trait]
pub trait Broker: Send + Sync {
    fn name(&self) -> &str;
    fn broker_kind(&self) -> BrokerKind;

    /// Historical candles for `instrument`, going back `days` calendar days.
    ///
    /// The window is in days, not bars: callers that think in bars should convert
    /// with [`CandleInterval::days_for_bars`].
    async fn candles(
        &self,
        instrument: &str,
        interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>>;
    async fn last_price(&self, instrument: &str) -> Result<f64>;
    async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook>;
    /// Liquidity summary derived from the order book; brokers override only
    /// when they have a cheaper source (Mock).
    async fn liquidity(&self, instrument: &str, depth: u32) -> Result<LiquidityInfo> {
        let ob = self.order_book(instrument, depth).await?;
        let total_bid: f64 = ob.bids.iter().map(|l| l.price * l.volume).sum();
        let total_ask: f64 = ob.asks.iter().map(|l| l.price * l.volume).sum();
        let spread = ob.asks.first().map(|a| a.price).unwrap_or(0.0)
            - ob.bids.first().map(|b| b.price).unwrap_or(0.0);
        Ok(LiquidityInfo {
            total_bid_volume: total_bid,
            total_ask_volume: total_ask,
            bid_ask_ratio: if total_ask > 0.0 {
                total_bid / total_ask
            } else {
                1.0
            },
            spread: spread.max(0.0),
        })
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse>;
    /// Place a broker-side stop order (StopLoss / TakeProfit).
    ///
    /// Default impl returns an error - brokers that don't support native stop orders
    /// opt out, and callers must keep an in-memory stop as a fallback.
    async fn place_stop_order(&self, _request: StopOrderRequest) -> Result<OrderResponse> {
        Err(anyhow::anyhow!(
            "broker {} does not support native stop orders",
            self.name()
        ))
    }

    /// Stop orders for `instrument` (every instrument when `None`), working
    /// ones and the recently finished alike.
    ///
    /// Default impl returns an error: brokers that cannot list their stops opt
    /// out, and callers fall back to the ids they recorded themselves.
    async fn get_stop_orders(&self, instrument: Option<&str>) -> Result<Vec<StopOrderView>> {
        let _ = instrument;
        Err(anyhow::anyhow!(
            "broker {} does not list stop orders",
            self.name()
        ))
    }

    /// Cancel a stop order by the id `place_stop_order` returned.
    ///
    /// Default impl goes through [`Self::cancel_order`]: brokers that keep stop
    /// orders in the same id space as plain orders need nothing else. A broker
    /// with a separate stop-order service must override it, or a sibling stop
    /// outlives the position it was protecting.
    async fn cancel_stop_order(&self, stop_order_id: &str) -> Result<()> {
        self.cancel_order(stop_order_id).await
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()>;
    async fn get_orders(&self, instrument: Option<&str>) -> Result<Vec<OrderResponse>>;
    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus>;

    async fn portfolio(&self) -> Result<PortfolioView>;
    async fn balance(&self) -> Result<f64>;
    /// Open position for `instrument` — a bare ticker, or a `TICKER@MIC` /
    /// `TICKER_MIC` form, which is normalised with [`bare_ticker`].
    ///
    /// Answered from `portfolio()` by default, so a broker only has to fill
    /// `PortfolioView.positions` with bare tickers. Brokers whose position rows
    /// are keyed by uid (Tinkoff) or `TICKER@MIC` (Finam) must not override this
    /// with a raw equality check — that is the bug that made it always return
    /// `None` and sent Sells into value-sizing.
    async fn position(&self, instrument: &str) -> Result<Option<PositionView>> {
        let want = bare_ticker(instrument);
        Ok(self
            .portfolio()
            .await?
            .positions
            .into_iter()
            .find(|p| p.quantity != 0 && bare_ticker(&p.instrument).eq_ignore_ascii_case(want)))
    }

    fn account_id(&self) -> &str;
}

// ─── Strategy Trait ──────────────────────────────────────────────────

#[async_trait]
pub trait Strategy: Send + Sync {
    fn name(&self) -> &str;
    fn kind(&self) -> StrategyKind;

    async fn on_start(&mut self, broker: &dyn Broker) -> Result<()>;
    async fn analyze(&self, broker: &dyn Broker, instrument: &str) -> Result<Vec<Signal>>;
    async fn on_tick(&mut self, broker: &dyn Broker) -> Result<()>;
    fn validate(&self) -> Result<()>;
}

// ─── Market Regime ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MarketRegime {
    Trending,
    Ranging,
    Volatile,
    Quiet,
}

impl MarketRegime {
    pub const fn weight_adjustment(&self) -> f64 {
        match self {
            MarketRegime::Trending => 1.2,
            MarketRegime::Ranging => 1.0,
            MarketRegime::Volatile => 0.7,
            MarketRegime::Quiet => 0.9,
        }
    }
}

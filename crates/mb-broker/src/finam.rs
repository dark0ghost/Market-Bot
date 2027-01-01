use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::time::Duration;

use mb_core::*;

/// 429 retries before giving up (backoff 250ms → 500ms → 1s).
/// Finam limits each method to 200 requests/minute.
const MAX_RETRIES: u32 = 3;

/// `Retry-After` in seconds, capped so a hostile/broken header can't stall a tick.
fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    let secs: u64 = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(secs.min(10)))
}

// ─── API Response Types (prefixed to avoid conflict with core types) ────

#[derive(Serialize)]
struct FinamAuthRequest {
    secret: String,
}

#[derive(Deserialize)]
struct FinamAuthResponse {
    token: String,
}

#[derive(Deserialize)]
pub(crate) struct FinamAccountResponse {
    positions: Option<Vec<FinamPosition>>,
    cash: Option<Vec<FinamMoney>>,
    portfolio_mc: Option<FinamPortfolioMc>,
}

#[derive(Deserialize)]
pub(crate) struct FinamDecimal {
    value: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct FinamPosition {
    symbol: Option<String>,
    quantity: Option<FinamDecimal>,
    average_price: Option<FinamDecimal>,
    current_price: Option<FinamDecimal>,
}

/// typeMoney from the swagger: `units` is int64, which gRPC transcoding
/// serializes as a JSON *string* — parsing it as a number fails the whole
/// portfolio response.
#[derive(Deserialize)]
pub(crate) struct FinamMoney {
    currency_code: Option<String>,
    units: Option<String>,
    nanos: Option<i32>,
}

#[derive(Deserialize)]
pub(crate) struct FinamPortfolioMc {
    available_cash: Option<FinamDecimal>,
}

#[derive(Serialize)]
struct FinamPlaceOrderRequest {
    symbol: String,
    quantity: serde_json::Value,
    side: String,
    #[serde(rename = "type")]
    order_type: String,
    time_in_force: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit_price: Option<serde_json::Value>,
    /// Trigger price for STOP/STOP_LIMIT orders; Finam rejects stop orders without it.
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_price: Option<serde_json::Value>,
    /// Mandatory for STOP/STOP_LIMIT per swagger (ordersStopCondition).
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_condition: Option<String>,
    /// Max 20 chars per swagger.
    client_order_id: Option<String>,
}

#[derive(Deserialize)]
struct FinamPlaceOrderResponse {
    order_id: Option<String>,
    status: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct FinamBarsResponse {
    bars: Option<Vec<FinamBar>>,
}

#[derive(Deserialize)]
struct FinamOrdersListResponse {
    orders: Option<Vec<FinamOrderState>>,
}

/// ordersOrderState: identity/status live at the top level, the trading
/// parameters are nested inside `order`.
#[derive(Deserialize)]
struct FinamOrderState {
    order_id: Option<String>,
    status: Option<String>,
    executed_quantity: Option<FinamDecimal>,
    order: Option<FinamOrderItem>,
}

#[derive(Deserialize)]
struct FinamOrderItem {
    symbol: Option<String>,
    side: Option<String>,
    quantity: Option<FinamDecimal>,
    limit_price: Option<FinamDecimal>,
    client_order_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct FinamBar {
    /// RFC3339 date-time string per swagger (marketdataBar.timestamp).
    timestamp: Option<String>,
    open: Option<FinamDecimal>,
    high: Option<FinamDecimal>,
    low: Option<FinamDecimal>,
    close: Option<FinamDecimal>,
    volume: Option<FinamDecimal>,
}

/// marketdataQuoteResponse: the quote payload is nested under `quote`.
#[derive(Deserialize)]
pub(crate) struct FinamLastQuoteResponse {
    quote: Option<FinamQuote>,
}

#[derive(Deserialize)]
pub(crate) struct FinamQuote {
    bid: Option<FinamDecimal>,
    ask: Option<FinamDecimal>,
    last: Option<FinamDecimal>,
}

/// marketdataOrderBookResponse: a single `rows` list carries both sides —
/// buy_size > 0 is a bid level, sell_size > 0 is an ask level.
#[derive(Deserialize)]
pub(crate) struct FinamOrderBookResponse {
    orderbook: Option<FinamOrderBook>,
}

#[derive(Deserialize)]
pub(crate) struct FinamOrderBook {
    rows: Option<Vec<FinamOrderBookRow>>,
}

#[derive(Deserialize)]
pub(crate) struct FinamOrderBookRow {
    price: Option<FinamDecimal>,
    buy_size: Option<FinamDecimal>,
    sell_size: Option<FinamDecimal>,
}

// ─── Helpers ─────────────────────────────────────────────────────────

pub(crate) fn parse_decimal(d: &Option<FinamDecimal>) -> Option<f64> {
    let v = d.as_ref()?.value.as_ref()?;
    v.parse::<f64>().ok()
}

/// Sum the money entries matching `currency`; 0.0 when none match.
fn parse_money_in(m: &Option<Vec<FinamMoney>>, currency: &str) -> f64 {
    m.as_ref()
        .map(|arr| {
            arr.iter()
                .filter(|c| c.currency_code.as_deref() == Some(currency))
                .map(|c| {
                    let units: f64 = c
                        .units
                        .as_deref()
                        .and_then(|u| u.parse().ok())
                        .unwrap_or(0.0);
                    let nanos = c.nanos.unwrap_or(0) as f64 / 1_000_000_000.0;
                    units + nanos
                })
                .sum()
        })
        .unwrap_or(0.0)
}

pub(crate) fn parse_money(m: &Option<Vec<FinamMoney>>) -> f64 {
    parse_money_in(m, "RUB")
}

pub(crate) fn parse_timestamp(ts: &Option<String>) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(ts.as_deref()?)
        .ok()
        .map(|t| t.with_timezone(&Utc))
}

pub(crate) fn symbol_to_figi(symbol: &str) -> String {
    symbol.replace('@', "_")
}

/// The Finam API wants `ticker@mic` (swagger: "Символ инструмента ticker@mic");
/// the pipeline speaks bare tickers or internal `TICKER_MIC` figi-forms.
/// Default to MOEX when no exchange is present.
pub(crate) fn ensure_symbol(instrument: &str) -> String {
    if instrument.contains('@') || instrument.contains('_') {
        instrument.to_string()
    } else {
        format!("{}@MISX", instrument)
    }
}

/// Convert an internal figi back to the Finam symbol form (TICKER@MIC).
/// Only the LAST underscore is the MIC separator — replacing all of them would
/// corrupt tickers that legitimately contain underscores (e.g. `A_B@MISX`).
pub(crate) fn figi_to_symbol(figi: &str) -> String {
    if figi.contains('@') {
        return figi.to_string();
    }
    match figi.rfind('_') {
        Some(pos) => {
            let mut s = figi.to_string();
            s.replace_range(pos..=pos, "@");
            s
        }
        None => figi.to_string(),
    }
}

pub(crate) fn map_order_status(s: Option<&str>) -> OrderStatus {
    match s {
        Some("ORDER_STATUS_NEW") => OrderStatus::New,
        Some("ORDER_STATUS_FILLED" | "ORDER_STATUS_EXECUTED") => OrderStatus::Filled,
        Some("ORDER_STATUS_PARTIALLY_FILLED") => OrderStatus::PartiallyFilled,
        Some(
            "ORDER_STATUS_REJECTED"
            | "ORDER_STATUS_DENIED_BY_BROKER"
            | "ORDER_STATUS_REJECTED_BY_EXCHANGE"
            | "ORDER_STATUS_FAILED",
        ) => OrderStatus::Rejected,
        // Terminal without a fill: the order is gone and holds nothing.
        Some("ORDER_STATUS_CANCELED" | "ORDER_STATUS_EXPIRED" | "ORDER_STATUS_DONE_FOR_DAY") => {
            OrderStatus::Cancelled
        }
        _ => OrderStatus::Pending,
    }
}

/// Trigger direction for a conditional order.
///
/// Depends on *both* the side and the kind: a stop closing a long sells (SL below
/// the market → LAST_DOWN, TP above → LAST_UP); one closing a short buys (SL above
/// → LAST_UP, TP below → LAST_DOWN). Keying off the side alone made every
/// take-profit fire on the next tick.
pub(crate) fn stop_condition(action: &OrderAction, kind: StopOrderKind) -> &'static str {
    match (action, kind) {
        (OrderAction::Sell, StopOrderKind::StopLoss) => "STOP_CONDITION_LAST_DOWN",
        (OrderAction::Sell, StopOrderKind::TakeProfit) => "STOP_CONDITION_LAST_UP",
        (OrderAction::Buy, StopOrderKind::StopLoss) => "STOP_CONDITION_LAST_UP",
        (OrderAction::Buy, StopOrderKind::TakeProfit) => "STOP_CONDITION_LAST_DOWN",
    }
}

/// Build the conditional-order request body per swagger:
/// - with a limit price → STOP_LIMIT; without → STOP (market child, fills on a gap),
/// - TIME_IN_FORCE_GOOD_TILL_CANCEL (there is no `_GTC` enum value),
/// - stop_condition is mandatory for STOP/STOP_LIMIT,
/// - client_order_id is capped at 20 chars.
fn build_stop_request(request: &StopOrderRequest, specs: &Specs) -> FinamPlaceOrderRequest {
    let symbol = ensure_symbol(&figi_to_symbol(&request.instrument));
    let side = match request.action {
        OrderAction::Buy => "SIDE_BUY",
        OrderAction::Sell => "SIDE_SELL",
    };
    let order_type = if request.price.is_some() {
        "ORDER_TYPE_STOP_LIMIT"
    } else {
        "ORDER_TYPE_STOP"
    };
    FinamPlaceOrderRequest {
        symbol,
        quantity: serde_json::json!({"value": request.quantity.to_string()}),
        side: side.to_string(),
        order_type: order_type.to_string(),
        time_in_force: "TIME_IN_FORCE_GOOD_TILL_CANCEL".to_string(),
        limit_price: request
            .price
            .map(|p| serde_json::json!({"value": specs.price(p, &request.action)})),
        stop_price: Some(
            serde_json::json!({"value": specs.price(request.stop_price, &request.action)}),
        ),
        stop_condition: Some(stop_condition(&request.action, request.kind).to_string()),
        client_order_id: Some(uuid::Uuid::new_v4().simple().to_string()[..20].to_string()),
    }
}

/// Per-instrument price grid from `GET /v1/assets/{symbol}`.
///
/// `min_step` is an int64 fraction: the real tick is `min_step / 10^decimals`.
/// `quantity` in Finam orders is already in shares ("Количество в шт."), so there
/// is no lot conversion to do — this type exists purely for price rounding.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Specs {
    step: f64,
}

impl Specs {
    /// Round to the instrument's price grid. Buy floors (never pay more than
    /// intended), Sell ceils (never receive less) — same convention as Tinkoff.
    pub(crate) fn price(&self, price: f64, action: &OrderAction) -> String {
        let step = self.step;
        if step <= 0.0 || !price.is_finite() {
            return price.to_string();
        }
        let q = price / step;
        let steps = if (q - q.round()).abs() < 1e-9 {
            q.round()
        } else {
            q.floor()
        };
        let floored = steps * step;
        let value = match action {
            OrderAction::Buy => floored,
            OrderAction::Sell if floored < price => floored + step,
            OrderAction::Sell => floored,
        };
        format!("{value:.10}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string()
    }
}

impl Default for Specs {
    /// No rounding: used when the asset lookup failed.
    fn default() -> Self {
        Specs { step: 0.0 }
    }
}

#[derive(Deserialize)]
struct FinamAssetResponse {
    #[serde(default)]
    min_step: Option<String>,
    #[serde(default)]
    decimals: Option<u32>,
}

impl FinamAssetResponse {
    fn specs(&self) -> Specs {
        let step = self
            .min_step
            .as_deref()
            .and_then(|s| s.parse::<f64>().ok())
            .map(|s| s / 10f64.powi(self.decimals.unwrap_or(0) as i32))
            .filter(|s| *s > 0.0);
        match step {
            Some(step) => Specs { step },
            None => Specs::default(),
        }
    }
}

/// Finam timeframe enum for a core interval (REST and MCP share it).
pub(crate) fn timeframe(interval: CandleInterval) -> &'static str {
    match interval {
        CandleInterval::Min1 => "TIME_FRAME_M1",
        CandleInterval::Min5 => "TIME_FRAME_M5",
        CandleInterval::Min15 => "TIME_FRAME_M15",
        CandleInterval::Hour1 => "TIME_FRAME_H1",
        CandleInterval::Hour4 => "TIME_FRAME_H4",
        CandleInterval::Day1 => "TIME_FRAME_D",
        _ => "TIME_FRAME_D",
    }
}

pub(crate) fn bars_to_candles(resp: FinamBarsResponse, instrument: &str) -> Result<Vec<Candle>> {
    resp.bars
        .unwrap_or_default()
        .into_iter()
        .map(|bar| {
            let time =
                parse_timestamp(&bar.timestamp).ok_or_else(|| anyhow!("Invalid bar timestamp"))?;
            Ok(Candle {
                open: parse_decimal(&bar.open).unwrap_or(0.0),
                high: parse_decimal(&bar.high).unwrap_or(0.0),
                low: parse_decimal(&bar.low).unwrap_or(0.0),
                close: parse_decimal(&bar.close).unwrap_or(0.0),
                volume: parse_decimal(&bar.volume).unwrap_or(0.0),
                time,
                ticker: instrument.to_string(),
            })
        })
        .collect()
}

/// Last trade price, else bid/ask mid, else whichever side exists.
pub(crate) fn quote_price(resp: &FinamLastQuoteResponse, instrument: &str) -> Result<f64> {
    let q = resp.quote.as_ref();
    if let Some(price) = q.and_then(|q| parse_decimal(&q.last)) {
        return Ok(price);
    }
    let bid = q.and_then(|q| parse_decimal(&q.bid));
    let ask = q.and_then(|q| parse_decimal(&q.ask));
    match (bid, ask) {
        (Some(b), Some(a)) => Ok((b + a) / 2.0),
        (Some(b), None) => Ok(b),
        (None, Some(a)) => Ok(a),
        (None, None) => Err(anyhow!("No price data for {}", instrument)),
    }
}

/// One rows list carries both sides: buy_size > 0 is a bid, sell_size > 0 an ask.
pub(crate) fn rows_to_book(resp: FinamOrderBookResponse, instrument: &str) -> OrderBook {
    let rows = resp.orderbook.and_then(|ob| ob.rows).unwrap_or_default();
    let side = |size: fn(&FinamOrderBookRow) -> &Option<FinamDecimal>| -> Vec<OrderBookLevel> {
        rows.iter()
            .filter_map(|r| {
                let volume = parse_decimal(size(r))?;
                (volume > 0.0).then(|| OrderBookLevel {
                    price: parse_decimal(&r.price).unwrap_or(0.0),
                    volume,
                })
            })
            .collect()
    };
    let mut bids = side(|r| &r.buy_size);
    let mut asks = side(|r| &r.sell_size);
    bids.sort_by(|a, b| b.price.total_cmp(&a.price));
    asks.sort_by(|a, b| a.price.total_cmp(&b.price));
    OrderBook {
        figi: instrument.to_string(),
        bids,
        asks,
        timestamp: Utc::now(),
    }
}

pub(crate) fn account_to_portfolio(resp: FinamAccountResponse, account_id: &str) -> PortfolioView {
    let cash = parse_money(&resp.cash);
    let pos_views: Vec<PositionView> = resp
        .positions
        .unwrap_or_default()
        .iter()
        .map(|p| {
            let qty = parse_decimal(&p.quantity).unwrap_or(0.0) as i32;
            let avg = parse_decimal(&p.average_price).unwrap_or(0.0);
            let cur = parse_decimal(&p.current_price).unwrap_or(0.0);
            PositionView {
                // Bare ticker: `Broker::position(ticker)` matches on this, and a
                // `SBER_MISX` key never matched a `SBER` lookup.
                instrument: bare_ticker(p.symbol.as_deref().unwrap_or("")).to_string(),
                quantity: qty,
                average_price: avg,
                current_price: cur,
                pnl: (cur - avg) * qty as f64,
                pnl_pct: if avg > 0.0 {
                    (cur - avg) / avg * 100.0
                } else {
                    0.0
                },
                total_value: cur * qty as f64,
            }
        })
        .collect();

    let held: f64 = pos_views.iter().map(|p| p.total_value).sum();
    let total_pnl: f64 = pos_views.iter().map(|p| p.pnl).sum();
    let available = resp
        .portfolio_mc
        .as_ref()
        .and_then(|mc| parse_decimal(&mc.available_cash))
        .unwrap_or(cash);

    PortfolioView {
        account_id: account_id.to_string(),
        // Same contract as MockBroker: total_balance = cash, total_value = equity.
        total_balance: cash,
        available_balance: available,
        positions: pos_views,
        total_pnl,
        total_value: cash + held,
    }
}

// ─── Broker ──────────────────────────────────────────────────────────

pub struct FinamBroker {
    http: Client,
    base_url: String,
    account_id: String,
    /// API secret used to mint session JWTs; kept so we can re-auth on 401.
    api_secret: String,
    token: tokio::sync::RwLock<String>,
    name: String,
    /// Price grid per `TICKER@MIC`, fetched once per instrument.
    specs: tokio::sync::Mutex<std::collections::HashMap<String, Specs>>,
}

impl FinamBroker {
    pub async fn new(api_token: &str, account_id: String) -> Result<Self> {
        let http = Client::builder()
            .user_agent("ai-trade-bot/0.2")
            // A hung Finam endpoint must not stall the tick forever.
            .timeout(std::time::Duration::from_secs(30))
            .build()?;

        let base_url = "https://api.finam.ru".to_string();
        let token = Self::login(&http, &base_url, api_token).await?;

        let name = format!("finam_{}", account_id);
        log::info!("Finam auth successful, token obtained");

        Ok(FinamBroker {
            http,
            base_url,
            account_id,
            api_secret: api_token.to_string(),
            token: tokio::sync::RwLock::new(token),
            name,
            specs: tokio::sync::Mutex::new(std::collections::HashMap::new()),
        })
    }

    /// Mint a fresh session JWT from the long-lived API secret.
    async fn login(http: &Client, base_url: &str, secret: &str) -> Result<String> {
        let auth_resp: FinamAuthResponse = http
            .post(format!("{}/v1/sessions", base_url))
            .json(&FinamAuthRequest {
                secret: secret.to_string(),
            })
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(auth_resp.token)
    }

    async fn headers(&self) -> reqwest::header::HeaderMap {
        let mut h = reqwest::header::HeaderMap::new();
        let auth_value = format!("Bearer {}", self.token.read().await);
        h.insert(
            reqwest::header::AUTHORIZATION,
            auth_value.parse().unwrap_or_else(|e| {
                log::error!(
                    "Failed to parse authorization header: {:?}, using fallback",
                    e
                );
                reqwest::header::HeaderValue::from_static("Bearer invalid")
            }),
        );
        h
    }

    /// Send an authenticated request, retrying transient failures.
    ///
    /// - 401 → re-mint the session JWT once and retry (does not consume a 429 budget).
    /// - 429 → honour `Retry-After` (capped) or exponential backoff, up to [`MAX_RETRIES`].
    ///
    /// Any other status is returned to the caller through `error_for_status`.
    async fn send_with_backoff<F, Fut>(&self, build: F) -> Result<reqwest::Response>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<reqwest::Response, reqwest::Error>>,
    {
        let mut attempt = 0;
        let mut refreshed = false;
        loop {
            let resp = build().await?;
            match resp.status() {
                reqwest::StatusCode::UNAUTHORIZED if !refreshed => {
                    refreshed = true;
                    self.refresh_token().await?;
                }
                reqwest::StatusCode::TOO_MANY_REQUESTS if attempt < MAX_RETRIES => {
                    let wait = retry_after(&resp)
                        .unwrap_or_else(|| Duration::from_millis(250 * (1 << attempt)));
                    log::warn!("Finam: rate limited (429), retrying in {wait:?}");
                    tokio::time::sleep(wait).await;
                    attempt += 1;
                }
                _ => return Ok(resp.error_for_status()?),
            }
        }
    }

    async fn get_authed(&self, url: &str) -> Result<reqwest::Response> {
        self.send_with_backoff(|| async {
            self.http
                .get(url)
                .headers(self.headers().await)
                .send()
                .await
        })
        .await
    }

    async fn post_authed<T: serde::Serialize + ?Sized>(
        &self,
        url: &str,
        body: &T,
    ) -> Result<reqwest::Response> {
        self.send_with_backoff(|| async {
            self.http
                .post(url)
                .headers(self.headers().await)
                .json(body)
                .send()
                .await
        })
        .await
    }

    async fn delete_authed(&self, url: &str) -> Result<reqwest::Response> {
        self.send_with_backoff(|| async {
            self.http
                .delete(url)
                .headers(self.headers().await)
                .send()
                .await
        })
        .await
    }

    /// Price grid for `symbol` (`TICKER@MIC`), cached.
    ///
    /// A failed lookup degrades to unrounded prices with a warning instead of
    /// blocking the order: the exchange still rejects an off-grid price, and the
    /// caller sees that rejection.
    async fn specs(&self, symbol: &str) -> Specs {
        if let Some(s) = self.specs.lock().await.get(symbol) {
            return *s;
        }
        let url = format!(
            "{}/v1/assets/{}?account_id={}",
            self.base_url, symbol, self.account_id
        );
        let fetched: Result<Specs> = async {
            let asset: FinamAssetResponse = self.get_authed(&url).await?.json().await?;
            Ok(asset.specs())
        }
        .await;
        match fetched {
            Ok(s) => {
                self.specs.lock().await.insert(symbol.to_string(), s);
                s
            }
            Err(e) => {
                log::warn!("Finam: no price step for {symbol} ({e}); sending price unrounded");
                Specs::default()
            }
        }
    }

    /// Re-mint the session JWT from the long-lived API secret.
    async fn refresh_token(&self) -> Result<()> {
        log::info!("Finam session expired, re-authenticating");
        let new_token = Self::login(&self.http, &self.base_url, &self.api_secret).await?;
        *self.token.write().await = new_token;
        Ok(())
    }
}

#[async_trait]
impl Broker for FinamBroker {
    fn name(&self) -> &str {
        &self.name
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Finam
    }

    async fn candles(
        &self,
        instrument: &str,
        interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        let symbol = ensure_symbol(&figi_to_symbol(instrument));
        let end = Utc::now();
        let start = end - chrono::Duration::days(days as i64);

        let url = format!(
            "{}/v1/instruments/{}/bars?timeframe={}&interval.start_time={}&interval.end_time={}",
            self.base_url,
            symbol,
            timeframe(interval),
            start.format("%Y-%m-%dT%H:%M:%SZ"),
            end.format("%Y-%m-%dT%H:%M:%SZ"),
        );

        let resp: FinamBarsResponse = self.get_authed(&url).await?.json().await?;
        bars_to_candles(resp, instrument)
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        let symbol = ensure_symbol(&figi_to_symbol(instrument));
        let url = format!("{}/v1/instruments/{}/quotes/latest", self.base_url, symbol);

        let resp: FinamLastQuoteResponse = self.get_authed(&url).await?.json().await?;
        quote_price(&resp, instrument)
    }

    async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook> {
        let symbol = ensure_symbol(&figi_to_symbol(instrument));
        let url = format!("{}/v1/instruments/{}/orderbook", self.base_url, symbol);

        let resp: FinamOrderBookResponse = self.get_authed(&url).await?.json().await?;
        // ponytail: whole book kept — depth param unused until API supports it.
        let _ = depth;
        Ok(rows_to_book(resp, instrument))
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        let symbol = ensure_symbol(&figi_to_symbol(&request.instrument));
        let side = match request.action {
            OrderAction::Buy => "SIDE_BUY",
            OrderAction::Sell => "SIDE_SELL",
        };
        let order_type = match request.order_type {
            OrderType::Limit => "ORDER_TYPE_LIMIT",
            OrderType::Market => "ORDER_TYPE_MARKET",
            // Stop execution is carried by the separate stop-order API
            // (`ORDER_TYPE_STOP_LIMIT` + stop_condition), not by this mapping.
            OrderType::Stop | OrderType::StopLimit => {
                return Err(anyhow::anyhow!(
                    "OrderType::{:?} is not a plain order: use place_stop_order",
                    request.order_type
                ));
            }
        };

        let mut req = FinamPlaceOrderRequest {
            symbol: symbol.clone(),
            quantity: serde_json::json!({"value": request.quantity.to_string()}),
            side: side.to_string(),
            order_type: order_type.to_string(),
            time_in_force: "TIME_IN_FORCE_DAY".to_string(),
            limit_price: None,
            stop_price: None,
            stop_condition: None,
            client_order_id: request.client_order_id.clone(),
        };

        if let Some(price) = request.price {
            let specs = self.specs(&symbol).await;
            req.limit_price =
                Some(serde_json::json!({"value": specs.price(price, &request.action)}));
        }

        let url = format!("{}/v1/accounts/{}/orders", self.base_url, self.account_id);

        let resp: FinamPlaceOrderResponse = self.post_authed(&url, &req).await?.json().await?;

        let status = map_order_status(resp.status.as_deref());

        Ok(OrderResponse {
            commission: 0.0,
            order_id: resp.order_id.unwrap_or_default(),
            client_order_id: request.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: request.price,
            avg_fill_price: None,
            status,
            created_at: Utc::now(),
            message: "Placed via Finam".to_string(),
        })
    }

    async fn place_stop_order(&self, request: StopOrderRequest) -> Result<OrderResponse> {
        // Finam Trade API models SL/TP as conditional (stop) orders on the
        // regular order path; there is also a dedicated sltp-orders endpoint,
        // but a plain stop-limit keeps the semantics explicit here.
        let symbol = ensure_symbol(&figi_to_symbol(&request.instrument));
        let req = build_stop_request(&request, &self.specs(&symbol).await);

        let url = format!("{}/v1/accounts/{}/orders", self.base_url, self.account_id);
        let resp: FinamPlaceOrderResponse = self.post_authed(&url, &req).await?.json().await?;

        Ok(OrderResponse {
            commission: 0.0,
            order_id: resp.order_id.unwrap_or_default(),
            client_order_id: req.client_order_id.clone(),
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: request.price,
            avg_fill_price: None,
            status: OrderStatus::New,
            created_at: Utc::now(),
            message: format!("Stop {:?} placed via Finam", request.kind),
        })
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        let url = format!(
            "{}/v1/accounts/{}/orders/{}",
            self.base_url, self.account_id, order_id
        );

        self.delete_authed(&url).await?;

        Ok(())
    }

    async fn get_orders(&self, instrument_arg: Option<&str>) -> Result<Vec<OrderResponse>> {
        let url = format!("{}/v1/accounts/{}/orders", self.base_url, self.account_id);

        let resp: FinamOrdersListResponse = self.get_authed(&url).await?.json().await?;

        let orders = resp.orders.unwrap_or_default();
        Ok(orders
            .into_iter()
            .filter_map(|st| {
                // Skip malformed entries instead of fabricating a side.
                let o = st.order.as_ref()?;
                let action = match o.side.as_deref() {
                    Some("SIDE_BUY") => OrderAction::Buy,
                    Some("SIDE_SELL") => OrderAction::Sell,
                    other => {
                        log::warn!(
                            "Finam order {} has unknown side {:?} - skipped",
                            st.order_id.as_deref().unwrap_or("?"),
                            other
                        );
                        return None;
                    }
                };
                let instrument = symbol_to_figi(o.symbol.as_deref().unwrap_or(""));
                // Spec (broker-agnostic): filter by instrument when asked.
                if let Some(ticker) = instrument_arg
                    && bare_ticker(&instrument) != bare_ticker(ticker)
                {
                    return None;
                }
                let executed = parse_decimal(&st.executed_quantity).unwrap_or(0.0) as i32;
                Some(OrderResponse {
                    commission: 0.0,
                    order_id: st.order_id.clone().unwrap_or_default(),
                    client_order_id: o.client_order_id.clone(),
                    instrument,
                    action,
                    quantity: parse_decimal(&o.quantity).unwrap_or(0.0) as i32,
                    filled_quantity: executed,
                    price: parse_decimal(&o.limit_price),
                    avg_fill_price: None,
                    status: map_order_status(st.status.as_deref()),
                    created_at: Utc::now(),
                    message: "Fetched from Finam".to_string(),
                })
            })
            .collect())
    }

    /// Direct lookup (`GET .../orders/{order_id}`). Scanning `get_orders` —
    /// which only lists live orders — reported every filled order as Cancelled.
    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        let url = format!(
            "{}/v1/accounts/{}/orders/{}",
            self.base_url, self.account_id, order_id
        );
        let st: FinamOrderState = self.get_authed(&url).await?.json().await?;
        Ok(map_order_status(st.status.as_deref()))
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        let url = format!("{}/v1/accounts/{}", self.base_url, self.account_id);

        let resp: FinamAccountResponse = self.get_authed(&url).await?.json().await?;
        Ok(account_to_portfolio(resp, &self.account_id))
    }

    async fn balance(&self) -> Result<f64> {
        let portfolio = self.portfolio().await?;
        Ok(portfolio.available_balance)
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dec(v: &str) -> Option<FinamDecimal> {
        Some(FinamDecimal {
            value: Some(v.to_string()),
        })
    }

    #[test]
    fn parse_decimal_reads_numbers() {
        assert_eq!(parse_decimal(&dec("123.45")), Some(123.45));
        assert_eq!(parse_decimal(&dec("-7")), Some(-7.0));
        assert_eq!(parse_decimal(&dec("0")), Some(0.0));
    }

    #[test]
    fn parse_decimal_rejects_missing_and_garbage() {
        assert_eq!(parse_decimal(&None), None);
        assert_eq!(parse_decimal(&Some(FinamDecimal { value: None })), None);
        assert_eq!(parse_decimal(&dec("")), None);
        assert_eq!(parse_decimal(&dec("не число")), None);
    }

    #[test]
    fn parse_money_combines_units_and_nanos() {
        let m = Some(vec![FinamMoney {
            currency_code: Some("RUB".to_string()),
            units: Some("100".to_string()),
            nanos: Some(500_000_000),
        }]);
        assert!((parse_money(&m) - 100.5).abs() < 1e-9);
    }

    #[test]
    fn parse_money_handles_negative_nanos() {
        // Finam sends the fractional part with the same sign as the units.
        let m = Some(vec![FinamMoney {
            currency_code: Some("RUB".to_string()),
            units: Some("-3".to_string()),
            nanos: Some(-250_000_000),
        }]);
        assert!((parse_money(&m) + 3.25).abs() < 1e-9);
    }

    #[test]
    fn parse_money_defaults_to_zero() {
        assert_eq!(parse_money(&None), 0.0);
        assert_eq!(parse_money(&Some(vec![])), 0.0);
        assert_eq!(
            parse_money(&Some(vec![FinamMoney {
                currency_code: None,
                units: None,
                nanos: None,
            }])),
            0.0
        );
    }

    #[test]
    fn parse_money_filters_by_currency() {
        let m = Some(vec![
            FinamMoney {
                currency_code: Some("RUB".to_string()),
                units: Some("1".to_string()),
                nanos: None,
            },
            FinamMoney {
                currency_code: Some("USD".to_string()),
                units: Some("999".to_string()),
                nanos: None,
            },
        ]);
        assert_eq!(parse_money_in(&m, "RUB"), 1.0);
        assert_eq!(parse_money_in(&m, "USD"), 999.0);
        assert_eq!(parse_money_in(&m, "EUR"), 0.0);
    }

    #[test]
    fn parse_timestamp_parses_rfc3339() {
        let ts = Some("2023-11-14T22:13:20Z".to_string());
        let parsed = parse_timestamp(&ts).expect("valid rfc3339");
        assert_eq!(parsed.timestamp(), 1_700_000_000);
        assert!(parse_timestamp(&None).is_none());
        assert!(parse_timestamp(&Some("garbage".to_string())).is_none());
    }

    #[test]
    fn symbol_figi_round_trip() {
        assert_eq!(symbol_to_figi("SBER@MISX"), "SBER_MISX");
        assert_eq!(figi_to_symbol("SBER_MISX"), "SBER@MISX");
        assert_eq!(figi_to_symbol(&symbol_to_figi("SBER@MISX")), "SBER@MISX");
    }

    #[test]
    fn ensure_symbol_appends_default_mic() {
        assert_eq!(ensure_symbol("SBER"), "SBER@MISX");
        assert_eq!(ensure_symbol("SBER@MISX"), "SBER@MISX");
        // Internal figi-form passes through untouched.
        assert_eq!(ensure_symbol("SBER_MISX"), "SBER_MISX");
    }

    #[test]
    fn figi_to_symbol_is_idempotent_for_real_symbols() {
        // Already a symbol: leave the underscores alone.
        assert_eq!(figi_to_symbol("SBER@MISX"), "SBER@MISX");
        assert_eq!(figi_to_symbol("A_B@MISX"), "A_B@MISX");
    }

    #[test]
    fn figi_to_symbol_replaces_only_the_last_underscore() {
        // Ticker with an underscore in it: only the MIC separator becomes '@'.
        assert_eq!(figi_to_symbol("A_B_MISX"), "A_B@MISX");
        // No underscore at all: returned unchanged.
        assert_eq!(figi_to_symbol("SBER"), "SBER");
    }

    #[test]
    fn map_order_status_covers_all_known_states() {
        assert_eq!(map_order_status(Some("ORDER_STATUS_NEW")), OrderStatus::New);
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_FILLED")),
            OrderStatus::Filled
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_PARTIALLY_FILLED")),
            OrderStatus::PartiallyFilled
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_REJECTED")),
            OrderStatus::Rejected
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_CANCELED")),
            OrderStatus::Cancelled
        );
    }

    #[test]
    fn map_order_status_falls_back_to_pending() {
        assert_eq!(map_order_status(None), OrderStatus::Pending);
        assert_eq!(map_order_status(Some("")), OrderStatus::Pending);
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_SOMETHING_NEW")),
            OrderStatus::Pending
        );
    }

    #[test]
    fn account_response_ignores_unknown_fields() {
        // The response types keep only the fields we read; everything else Finam
        // sends must be ignored rather than fail the whole portfolio call.
        let json = r#"{
            "account_id": "ACC-1",
            "equity": {"value": "999"},
            "unrealized_profit": {"value": "1"},
            "positions": [{
                "symbol": "SBER@MISX",
                "quantity": {"value": "10"},
                "average_price": {"value": "250.5"},
                "current_price": {"value": "260.0"},
                "unrealized_pnl": {"value": "95"}
            }],
            "cash": [{"currency_code": "RUB", "units": "5000", "nanos": 250000000}],
            "portfolio_mc": {
                "available_cash": {"value": "4800.25"},
                "initial_margin": {"value": "100"},
                "maintenance_margin": {"value": "50"}
            }
        }"#;

        let parsed: FinamAccountResponse = serde_json::from_str(json).expect("must parse");
        let positions = parsed.positions.expect("positions present");
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].symbol.as_deref(), Some("SBER@MISX"));
        assert_eq!(parse_decimal(&positions[0].quantity), Some(10.0));
        assert!((parse_money(&parsed.cash) - 5000.25).abs() < 1e-9);
        assert_eq!(
            parse_decimal(&parsed.portfolio_mc.expect("mc present").available_cash),
            Some(4800.25)
        );
    }

    #[test]
    fn order_item_parses_and_maps_status() {
        // ordersOrderState: identity at top level, trading params in `order`.
        let json = r#"{"orders": [{
            "order_id": "42",
            "status": "ORDER_STATUS_PARTIALLY_FILLED",
            "executed_quantity": {"value": "1"},
            "order": {
                "symbol": "GAZP@MISX",
                "side": "SIDE_BUY",
                "quantity": {"value": "3"},
                "limit_price": {"value": "170.5"}
            }
        }]}"#;

        let parsed: FinamOrdersListResponse = serde_json::from_str(json).expect("must parse");
        let st = &parsed.orders.expect("orders present")[0];
        assert_eq!(st.order_id.as_deref(), Some("42"));
        let o = st.order.as_ref().expect("order present");
        assert_eq!(o.symbol.as_deref(), Some("GAZP@MISX"));
        assert_eq!(figi_to_symbol("GAZP_MISX"), o.symbol.clone().unwrap());
        assert_eq!(parse_decimal(&o.limit_price), Some(170.5));
        assert_eq!(parse_decimal(&st.executed_quantity), Some(1.0));
        assert_eq!(
            map_order_status(st.status.as_deref()),
            OrderStatus::PartiallyFilled
        );
    }

    #[test]
    fn last_quote_response_parses_nested_quote() {
        // GET /v1/instruments/{symbol}/quotes/latest → marketdataQuoteResponse.
        let json = r#"{
            "symbol": "SBER@MISX",
            "quote": {
                "symbol": "SBER@MISX",
                "timestamp": "2026-08-25T10:00:00Z",
                "bid": {"value": "250.10"},
                "ask": {"value": "250.20"},
                "last": {"value": "250.15"}
            }
        }"#;
        let parsed: FinamLastQuoteResponse = serde_json::from_str(json).expect("must parse");
        let q = parsed.quote.expect("quote present");
        assert_eq!(parse_decimal(&q.last), Some(250.15));
        assert_eq!(parse_decimal(&q.bid), Some(250.10));
        assert_eq!(parse_decimal(&q.ask), Some(250.20));
    }

    #[test]
    fn orderbook_response_parses_rows() {
        // marketdataOrderBookResponse: one rows list, both sides.
        let json = r#"{
            "symbol": "SBER@MISX",
            "orderbook": {"rows": [
                {"price": {"value": "250.2"}, "sell_size": {"value": "100"}, "buy_size": {"value": "0"}},
                {"price": {"value": "250.1"}, "sell_size": {"value": "0"}, "buy_size": {"value": "50"}},
                {"price": {"value": "250.0"}, "sell_size": {"value": "0"}, "buy_size": {"value": "200"}}
            ]}
        }"#;
        let parsed: FinamOrderBookResponse = serde_json::from_str(json).expect("must parse");
        let rows = parsed
            .orderbook
            .expect("ob present")
            .rows
            .expect("rows present");
        assert_eq!(rows.len(), 3);
        let bid_volume = parse_decimal(&rows[1].buy_size);
        let ask_volume = parse_decimal(&rows[0].sell_size);
        assert_eq!(bid_volume, Some(50.0));
        assert_eq!(ask_volume, Some(100.0));
    }

    #[test]
    fn stop_order_request_serializes_swagger_fields() {
        let req = build_stop_request(
            &StopOrderRequest {
                instrument: "SBER".to_string(),
                action: OrderAction::Sell, // closes a long: trigger below current → LAST_DOWN
                kind: StopOrderKind::StopLoss,
                quantity: 10,
                stop_price: 240.0,
                price: Some(239.9),
                account_id: "A1".to_string(),
                client_order_id: None,
            },
            &Specs::default(),
        );
        assert!(
            req.client_order_id
                .as_deref()
                .is_some_and(|s| s.len() <= 20)
        );
        assert_eq!(req.order_type, "ORDER_TYPE_STOP_LIMIT");
        assert_eq!(req.symbol, "SBER@MISX");
        assert_eq!(
            req.stop_condition.as_deref(),
            Some("STOP_CONDITION_LAST_DOWN")
        );

        // Closing a short by buying: its take-profit sits BELOW the market, so it
        // triggers on a fall → LAST_DOWN. Keying off the side alone gave LAST_UP,
        // which fires on the next uptick.
        let buy_stop = build_stop_request(
            &StopOrderRequest {
                instrument: "GAZP@MISX".to_string(),
                action: OrderAction::Buy,
                kind: StopOrderKind::TakeProfit,
                quantity: 5,
                stop_price: 200.0,
                price: None,
                account_id: "A1".to_string(),
                client_order_id: None,
            },
            &Specs::default(),
        );
        assert_eq!(
            buy_stop.stop_condition.as_deref(),
            Some("STOP_CONDITION_LAST_DOWN")
        );
        // No limit price → plain STOP (market child) with no limit_price field.
        assert_eq!(buy_stop.order_type, "ORDER_TYPE_STOP");
        let wire = serde_json::to_value(&buy_stop).expect("serializable");
        assert!(wire.get("limit_price").is_none());
        assert!(wire.get("stop_condition").is_some());
    }

    #[test]
    fn stop_condition_covers_kind_and_side() {
        // Side alone is not enough (see the take-profit case above).
        use OrderAction::{Buy, Sell};
        use StopOrderKind::{StopLoss, TakeProfit};
        assert_eq!(stop_condition(&Sell, StopLoss), "STOP_CONDITION_LAST_DOWN");
        assert_eq!(stop_condition(&Sell, TakeProfit), "STOP_CONDITION_LAST_UP");
        assert_eq!(stop_condition(&Buy, StopLoss), "STOP_CONDITION_LAST_UP");
        assert_eq!(stop_condition(&Buy, TakeProfit), "STOP_CONDITION_LAST_DOWN");
    }

    #[test]
    fn specs_quantize_to_the_price_grid() {
        let specs = Specs { step: 0.01 };
        // Buy floors, Sell ceils — never worse than intended.
        assert_eq!(specs.price(100.017, &OrderAction::Buy), "100.01");
        assert_eq!(specs.price(100.017, &OrderAction::Sell), "100.02");
        // Already on the grid: unchanged for both sides.
        assert_eq!(specs.price(100.05, &OrderAction::Buy), "100.05");
        assert_eq!(specs.price(100.05, &OrderAction::Sell), "100.05");
        // No grid known: price passes through unrounded.
        assert_eq!(
            Specs::default().price(100.017, &OrderAction::Buy),
            "100.017"
        );
    }

    #[test]
    fn asset_response_derives_step_from_min_step_and_decimals() {
        // Swagger: real tick = min_step / 10^decimals → 1 / 10^2 = 0.01.
        let parsed: FinamAssetResponse = serde_json::from_str(
            r#"{"ticker": "SBER", "decimals": 2, "min_step": "1", "lot_size": {"value": "10"}}"#,
        )
        .expect("must parse");
        assert_eq!(parsed.specs().price(250.017, &OrderAction::Buy), "250.01");
        // A coarser grid: 100 / 10^2 = 1.00 tick.
        let coarse: FinamAssetResponse =
            serde_json::from_str(r#"{"decimals": 2, "min_step": "100"}"#).unwrap();
        assert_eq!(coarse.specs().price(250.4, &OrderAction::Buy), "250");

        // Missing fields degrade to no rounding rather than a panic.
        let bare: FinamAssetResponse = serde_json::from_str(r#"{"ticker": "SBER"}"#).unwrap();
        assert_eq!(bare.specs().price(250.017, &OrderAction::Buy), "250.017");
    }

    #[test]
    fn map_order_status_covers_terminal_states() {
        // These used to fall through to Pending, keeping the order "live".
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_EXECUTED")),
            OrderStatus::Filled
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_EXPIRED")),
            OrderStatus::Cancelled
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_DENIED_BY_BROKER")),
            OrderStatus::Rejected
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_REJECTED_BY_EXCHANGE")),
            OrderStatus::Rejected
        );
        assert_eq!(
            map_order_status(Some("ORDER_STATUS_DONE_FOR_DAY")),
            OrderStatus::Cancelled
        );
    }

    #[test]
    fn portfolio_positions_are_keyed_by_bare_ticker() {
        let resp: FinamAccountResponse = serde_json::from_str(
            r#"{"positions": [{"symbol": "SBER@MISX", "quantity": {"value": "10"},
                "average_price": {"value": "250"}, "current_price": {"value": "260"}}],
                "cash": [{"currency_code": "RUB", "units": "1000", "nanos": 0}]}"#,
        )
        .expect("must parse");
        let p = account_to_portfolio(resp, "A1");
        // `Broker::position("SBER")` matches on this key.
        assert_eq!(p.positions[0].instrument, "SBER");
    }

    #[test]
    fn bars_response_parses_ohlcv() {
        // marketdataBar.timestamp is an RFC3339 date-time string.
        let json = r#"{"bars": [{
            "timestamp": "2023-11-14T22:13:20Z",
            "open": {"value": "100"},
            "high": {"value": "110"},
            "low": {"value": "95"},
            "close": {"value": "105"},
            "volume": {"value": "1234"}
        }]}"#;

        let parsed: FinamBarsResponse = serde_json::from_str(json).expect("must parse");
        let bar = &parsed.bars.expect("bars present")[0];
        assert_eq!(parse_decimal(&bar.open), Some(100.0));
        assert_eq!(parse_decimal(&bar.high), Some(110.0));
        assert_eq!(parse_decimal(&bar.low), Some(95.0));
        assert_eq!(parse_decimal(&bar.close), Some(105.0));
        assert_eq!(parse_decimal(&bar.volume), Some(1234.0));
        assert_eq!(
            parse_timestamp(&bar.timestamp).map(|t| t.timestamp()),
            Some(1_700_000_000)
        );
    }
}

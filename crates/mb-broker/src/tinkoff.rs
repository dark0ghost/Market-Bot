use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use std::sync::atomic::{AtomicU64, Ordering};
use t_invest_sdk::{
    TInvestSdk,
    api::{
        FindInstrumentRequest, InstrumentIdType, InstrumentRequest, InstrumentType, MoneyValue,
        OpenSandboxAccountRequest, Quotation, SandboxPayInRequest,
    },
};
use tokio::sync::RwLock;
use uuid::Uuid;

use crate::client::{MarketDataService, OrderBookService, PortfolioService};
use mb_core::*;

/// Map a Tinkoff `OrderDirection` enum value into our `OrderAction`.
fn map_tinkoff_direction(direction: i32) -> OrderAction {
    use t_invest_sdk::api::OrderDirection;
    match OrderDirection::try_from(direction).unwrap_or(OrderDirection::Unspecified) {
        OrderDirection::Buy => OrderAction::Buy,
        OrderDirection::Sell => OrderAction::Sell,
        // Unknown direction must not fabricate Buy (a phantom buy on a sell
        // row). OrderAction has no Unknown variant; Unspecified rows carry a
        // non-tradeable status and are inert for callers.
        OrderDirection::Unspecified => OrderAction::Sell,
    }
}

/// Map a Tinkoff `OrderExecutionReportStatus` into our `OrderStatus`.
fn map_tinkoff_status(status: i32) -> OrderStatus {
    use t_invest_sdk::api::OrderExecutionReportStatus;
    match OrderExecutionReportStatus::try_from(status)
        .unwrap_or(OrderExecutionReportStatus::ExecutionReportStatusUnspecified)
    {
        OrderExecutionReportStatus::ExecutionReportStatusFill => OrderStatus::Filled,
        OrderExecutionReportStatus::ExecutionReportStatusRejected => OrderStatus::Rejected,
        OrderExecutionReportStatus::ExecutionReportStatusCancelled => OrderStatus::Cancelled,
        OrderExecutionReportStatus::ExecutionReportStatusNew => OrderStatus::New,
        OrderExecutionReportStatus::ExecutionReportStatusPartiallyfill => {
            OrderStatus::PartiallyFilled
        }
        OrderExecutionReportStatus::ExecutionReportStatusUnspecified => OrderStatus::Pending,
    }
}

/// Convert an f64 price into a Tinkoff `Quotation` using rounding (not
/// truncation) for the nano part. Handles negative values by keeping the
/// sign on `units` and leaving `nano` non-negative when `units >= 0` and
/// non-positive when `units < 0`, matching Tinkoff's convention.
fn to_quotation(price: f64) -> Quotation {
    let units = price.trunc() as i64;
    // Round nano to the nearest nano-unit instead of truncating; truncation
    // silently shaves off up to ~1 ns per price and compounds across orders.
    let nano = (price.fract() * 1_000_000_000.0).round() as i32;
    Quotation { units, nano }
}

/// `MoneyValue` → f64 (the wire keeps whole and fractional parts apart;
/// `nano` shares the sign of `units`).
fn money_to_f64(m: &MoneyValue) -> f64 {
    m.units as f64 + m.nano as f64 / 1_000_000_000.0
}

/// One row of the stop-order list in the pipeline's terms: bare ticker, shares
/// instead of lots, and a flag for "still waiting for its trigger".
fn stop_order_view(
    stop: &t_invest_sdk::api::StopOrder,
    ticker: &str,
    lot_size: i32,
) -> StopOrderView {
    use t_invest_sdk::api::StopOrderStatusOption;
    StopOrderView {
        stop_order_id: stop.stop_order_id.clone(),
        instrument: ticker.to_string(),
        // Stop orders number their directions the way plain orders do.
        action: map_tinkoff_direction(stop.direction),
        quantity: (stop.lots_requested * lot_size.max(1) as i64) as i32,
        stop_price: stop.stop_price.as_ref().map(money_to_f64).unwrap_or(0.0),
        working: stop.status == StopOrderStatusOption::StopOrderStatusActive as i32,
    }
}

/// Convert a quantity in shares into lots. Floors when not divisible
/// (never buy more than asked). Returns `None` if the result is zero,
/// so the caller can reject the order before it reaches the exchange.
pub(crate) fn shares_to_lots(ticker: &str, quantity: i32, lot_size: i32) -> Option<i64> {
    let lots = (quantity as i64) / (lot_size.max(1) as i64);
    if lots == 0 {
        return None;
    }
    if lots * lot_size as i64 != quantity as i64 {
        log::warn!(
            "Ticker '{}': requested {} shares, lot size {} → sending {} lots (rounded down)",
            ticker,
            quantity,
            lot_size,
            lots
        );
    }
    Some(lots)
}

/// Round `price` down to the nearest multiple of `step` for Buy orders, or
/// up for Sell orders. Conservative: never produces a price worse than the
/// trader's intent (Buy pays at most the requested price, Sell receives at
/// least the requested price). `step` must be > 0.
pub fn quantize_price(price: f64, step: f64, action: &OrderAction) -> f64 {
    if step <= 0.0 {
        return price;
    }
    let q = price / step;
    // Float division can land a hair below an exact multiple (0.3/0.1 →
    // 2.999…); snap when within an epsilon of a whole step so an
    // already-aligned price survives the round trip instead of losing a tick.
    let steps = if (q - q.round()).abs() < 1e-9 {
        q.round() as i64
    } else {
        q.floor() as i64
    };
    let floored = steps as f64 * step;
    match action {
        // Buy: floor to avoid overspending.
        OrderAction::Buy => floored,
        // Sell: ceil to avoid underselling; if price already aligned, floored == price.
        OrderAction::Sell => {
            if floored < price {
                floored + step
            } else {
                floored
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_quotation_rounds_nano() {
        // 250.75 must round to nano = 750_000_000, not 749_999_999.
        let q = to_quotation(250.75);
        assert_eq!(q.units, 250);
        assert_eq!(q.nano, 750_000_000);
    }

    #[test]
    fn to_quotation_small_values() {
        let q = to_quotation(0.1);
        assert_eq!(q.units, 0);
        assert_eq!(q.nano, 100_000_000);

        let q = to_quotation(1.005);
        assert_eq!(q.units, 1);
        assert_eq!(q.nano, 5_000_000);
    }

    #[test]
    fn to_quotation_negative() {
        let q = to_quotation(-1.005);
        assert_eq!(q.units, -1);
        assert_eq!(q.nano, -5_000_000);
    }

    #[test]
    fn stop_order_view_converts_lots_and_flags_working() {
        use t_invest_sdk::api::{MoneyValue, StopOrder, StopOrderDirection, StopOrderStatusOption};
        let stop = StopOrder {
            stop_order_id: "stop-1".to_string(),
            lots_requested: 3,
            direction: StopOrderDirection::Sell as i32,
            stop_price: Some(MoneyValue {
                units: 285,
                nano: 500_000_000,
                ..Default::default()
            }),
            status: StopOrderStatusOption::StopOrderStatusActive as i32,
            ticker: "SBER".to_string(),
            ..Default::default()
        };
        let view = stop_order_view(&stop, "SBER", 10);
        assert_eq!(view.stop_order_id, "stop-1");
        assert_eq!(view.action, OrderAction::Sell);
        assert_eq!(view.quantity, 30, "lots are reported back in shares");
        assert!(approx_eq(view.stop_price, 285.5));
        assert!(view.working);

        let done = StopOrder {
            status: StopOrderStatusOption::StopOrderStatusExecuted as i32,
            ..stop
        };
        assert!(!stop_order_view(&done, "SBER", 10).working);
    }

    fn approx_eq(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn quantize_aligned_price_stays_unchanged() {
        // 0.3/0.1 = 2.999... in binary floats; floor() must NOT drop to 0.2.
        assert!(approx_eq(quantize_price(0.3, 0.1, &OrderAction::Buy), 0.3));
        assert!(approx_eq(
            quantize_price(33.3, 0.1, &OrderAction::Buy),
            33.3
        ));
        assert!(approx_eq(quantize_price(0.3, 0.1, &OrderAction::Sell), 0.3));
        // Exact multiple stays put for both sides.
        assert!(approx_eq(
            quantize_price(150.0, 0.5, &OrderAction::Buy),
            150.0
        ));
        assert!(approx_eq(
            quantize_price(150.0, 0.5, &OrderAction::Sell),
            150.0
        ));
    }

    #[test]
    fn quantize_unaligned_price_floors_for_buy() {
        assert!(approx_eq(
            quantize_price(100.017, 0.01, &OrderAction::Buy),
            100.01
        ));
    }

    #[test]
    fn map_tinkoff_direction_unspecified_is_not_buy() {
        // Fabricating Buy for an unknown direction turns a sell into a phantom buy.
        assert_ne!(
            map_tinkoff_direction(t_invest_sdk::api::OrderDirection::Unspecified as i32),
            OrderAction::Buy
        );
        assert_eq!(
            map_tinkoff_direction(t_invest_sdk::api::OrderDirection::Buy as i32),
            OrderAction::Buy
        );
        assert_eq!(
            map_tinkoff_direction(t_invest_sdk::api::OrderDirection::Sell as i32),
            OrderAction::Sell
        );
    }

    #[test]
    fn quantize_buy_floors() {
        // step 0.01
        assert!(approx_eq(
            quantize_price(100.017, 0.01, &OrderAction::Buy),
            100.01
        ));
        assert!(approx_eq(
            quantize_price(100.019, 0.01, &OrderAction::Buy),
            100.01
        ));
        // step 0.5
        assert!(approx_eq(
            quantize_price(100.7, 0.5, &OrderAction::Buy),
            100.5
        ));
        assert!(approx_eq(
            quantize_price(100.4, 0.5, &OrderAction::Buy),
            100.0
        ));
    }

    #[test]
    fn quantize_sell_ceils() {
        assert!(approx_eq(
            quantize_price(100.017, 0.01, &OrderAction::Sell),
            100.02
        ));
        assert!(approx_eq(
            quantize_price(100.7, 0.5, &OrderAction::Sell),
            101.0
        ));
        assert!(approx_eq(
            quantize_price(100.4, 0.5, &OrderAction::Sell),
            100.5
        ));
    }

    #[test]
    fn quantize_already_aligned() {
        assert!(approx_eq(
            quantize_price(100.05, 0.01, &OrderAction::Buy),
            100.05
        ));
        assert!(approx_eq(
            quantize_price(100.05, 0.01, &OrderAction::Sell),
            100.05
        ));
        assert!(approx_eq(
            quantize_price(100.5, 0.5, &OrderAction::Buy),
            100.5
        ));
        assert!(approx_eq(
            quantize_price(100.5, 0.5, &OrderAction::Sell),
            100.5
        ));
    }
}

/// Token-bucket rate limiter for Tinkoff API calls.
///
/// Tinkoff limits:
/// - Market data: ~100 requests/sec
/// - Trading: ~50 requests/sec per account
/// - Portfolio: ~20 requests/sec
struct RateLimiter {
    /// Max tokens (burst capacity)
    max_tokens: u64,
    /// Tokens added per second
    refill_rate: f64,
    /// Current tokens available
    tokens: AtomicU64,
    /// Last refill time
    last_refill: std::sync::atomic::AtomicU64,
}

impl RateLimiter {
    fn new(max_tokens: u64, tokens_per_second: f64) -> Self {
        Self {
            max_tokens,
            refill_rate: tokens_per_second,
            tokens: AtomicU64::new(max_tokens),
            last_refill: std::sync::atomic::AtomicU64::new(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_micros() as u64,
            ),
        }
    }

    fn try_acquire(&self) -> bool {
        loop {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64;
            let last = self.last_refill.load(Ordering::Acquire);
            let tokens = self.tokens.load(Ordering::Acquire);

            let elapsed = now.saturating_sub(last);
            // Refill is measured from `last` since the last time we consumed a token.
            let refilled = (elapsed as f64 * self.refill_rate / 1_000_000.0) as u64;
            let updated_tokens = tokens.saturating_add(refilled).min(self.max_tokens);

            if updated_tokens == 0 {
                // Bucket empty - wait for a refill tick.
                return false;
            }

            // Claim one token and advance last_refill to "now" so the next caller
            // only accrues refilled tokens for the time since this claim.
            match self.tokens.compare_exchange(
                tokens,
                updated_tokens - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    self.last_refill.store(now, Ordering::Release);
                    return true;
                }
                Err(_) => continue, // CAS failed, retry with fresh state
            }
        }
    }

    /// Wait until a token is available, with a timeout.
    async fn acquire_with_backoff(&self, max_retries: u32, base_delay_ms: u64) -> Result<()> {
        for i in 0..max_retries {
            if self.try_acquire() {
                return Ok(());
            }
            let delay = base_delay_ms * 2u64.pow(i);
            log::warn!(
                "Rate limit hit, retry {}/{} in {}ms",
                i + 1,
                max_retries,
                delay
            );
            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
        }
        Err(anyhow!("rate limit exceeded after {} retries", max_retries))
    }
}

/// Lot size (shares per lot) and min price step for a Tinkoff instrument.
#[derive(Clone, Copy, Debug)]
struct InstrumentSpecs {
    lot_size: i32,
    min_price_step: f64,
}

/// Tinkoff implementation of the Broker trait.
/// Delegates to existing client wrappers.
pub struct TinkoffBroker {
    sdk: TInvestSdk,
    account_id: String,
    name: String,
    rate_limiter: std::sync::Arc<RateLimiter>,
    /// ticker → figi resolution cache. Tinkoff API requires figi for orders,
    /// but the rest of the pipeline works in tickers.
    figi_cache: std::sync::Arc<RwLock<std::collections::HashMap<String, String>>>,
    /// ticker → (lot size, min price step) cache. The pipeline works in
    /// shares; Tinkoff's `PostOrderRequest.quantity` is in lots, so the lot
    /// size is needed on every order, and the min price step is needed to
    /// keep limit prices exchange-valid.
    specs_cache: std::sync::Arc<RwLock<std::collections::HashMap<String, InstrumentSpecs>>>,
}

impl TinkoffBroker {
    pub async fn new(
        token: &str,
        account_id: Option<String>,
        sandbox: bool,
        open_account: bool,
        pay_in_amount: f64,
    ) -> Result<Self> {
        use t_invest_sdk::Environment;
        let env = if sandbox {
            Environment::Sandbox
        } else {
            Environment::Production
        };
        let sdk = TInvestSdk::new(token, env).await?;

        let account_id =
            if sandbox && open_account && account_id.as_deref().is_none_or(|s| s.is_empty()) {
                let mut sc = sdk.sandbox();
                let resp = sc
                    .open_sandbox_account(OpenSandboxAccountRequest { name: None })
                    .await
                    .map_err(|e| anyhow!("Sandbox OpenSandboxAccount failed: {}", e))?;
                let id = resp.into_inner().account_id;
                log::info!("Sandbox: opened account {}", id);

                if pay_in_amount > 0.0 {
                    let units = pay_in_amount as i64;
                    let nano = (pay_in_amount.fract() * 1_000_000_000.0) as i32;
                    let pay_req = SandboxPayInRequest {
                        account_id: id.clone(),
                        amount: Some(MoneyValue {
                            currency: "RUB".to_string(),
                            units,
                            nano,
                        }),
                    };
                    sc.sandbox_pay_in(pay_req)
                        .await
                        .map_err(|e| anyhow!("Sandbox PayIn failed: {}", e))?;
                    log::info!(
                        "Sandbox: deposited {:.2} RUB into account {}",
                        pay_in_amount,
                        id
                    );
                }
                id
            } else {
                account_id.unwrap_or_default()
            };

        Ok(TinkoffBroker {
            sdk,
            account_id: account_id.clone(),
            name: format!("tinkoff_{}", account_id),
            rate_limiter: std::sync::Arc::new(RateLimiter::new(50, 50.0)),
            figi_cache: std::sync::Arc::new(RwLock::new(std::collections::HashMap::new())),
            specs_cache: std::sync::Arc::new(RwLock::new(std::collections::HashMap::new())),
        })
    }

    pub fn from_sdk(sdk: TInvestSdk, account_id: String) -> Self {
        TinkoffBroker {
            sdk,
            account_id: account_id.clone(),
            name: format!("tinkoff_{}", account_id),
            rate_limiter: std::sync::Arc::new(RateLimiter::new(50, 50.0)),
            figi_cache: std::sync::Arc::new(RwLock::new(std::collections::HashMap::new())),
            specs_cache: std::sync::Arc::new(RwLock::new(std::collections::HashMap::new())),
        }
    }

    /// Resolve a ticker to figi via Tinkoff's FindInstrument API.
    /// Returns the input unchanged if it already looks like a figi (BBG... pattern).
    async fn resolve_figi(&self, instrument: &str) -> Result<String> {
        if instrument.starts_with("BBG") || instrument.starts_with("TCS") {
            return Ok(instrument.to_string());
        }
        if let Some(figi) = self.figi_cache.read().await.get(instrument) {
            return Ok(figi.clone());
        }
        let mut ic = self.sdk.instruments();
        let resp = ic
            .find_instrument(FindInstrumentRequest {
                query: instrument.to_string(),
                instrument_kind: Some(InstrumentType::Share as i32),
                api_trade_available_flag: Some(true),
            })
            .await?;
        let instruments = resp.into_inner().instruments;
        let figi = instruments
            .iter()
            .find(|i| i.ticker.eq_ignore_ascii_case(instrument))
            .map(|i| i.figi.clone())
            .ok_or_else(|| anyhow!("Ticker '{}' not found via FindInstrument", instrument))?;
        self.figi_cache
            .write()
            .await
            .insert(instrument.to_string(), figi.clone());
        Ok(figi)
    }

    /// Reverse of [`Self::resolve_figi`]: figi → ticker, via the same cache when
    /// the pair is already known.
    async fn resolve_ticker(&self, figi: &str) -> Result<String> {
        if figi.is_empty() {
            return Err(anyhow!("order has neither ticker nor figi"));
        }
        if let Some(t) = self
            .figi_cache
            .read()
            .await
            .iter()
            .find(|(_, f)| f.as_str() == figi)
            .map(|(t, _)| t.clone())
        {
            return Ok(t);
        }
        let mut ic = self.sdk.instruments();
        let resp = ic
            .get_instrument_by(InstrumentRequest {
                id_type: InstrumentIdType::Figi as i32,
                class_code: None,
                id: figi.to_string(),
            })
            .await?;
        let inst = resp
            .into_inner()
            .instrument
            .filter(|i| !i.ticker.is_empty())
            .ok_or_else(|| anyhow!("figi '{figi}' not found via GetInstrumentBy"))?;
        self.figi_cache
            .write()
            .await
            .insert(inst.ticker.clone(), figi.to_string());
        Ok(inst.ticker)
    }

    /// Resolve lot size and min price step for an instrument via
    /// `InstrumentsService.GetInstrumentBy`. Uses the same figi-first pattern
    /// as `resolve_figi` and caches by ticker so we hit the API once per
    /// instrument, not per order.
    async fn resolve_instrument_specs(&self, instrument: &str) -> Result<InstrumentSpecs> {
        if let Some(specs) = self.specs_cache.read().await.get(instrument) {
            return Ok(*specs);
        }
        // Resolve figi first (the rest of the pipeline works in tickers);
        // GetInstrumentBy accepts figi as an id_type without a class_code.
        let figi = self.resolve_figi(instrument).await?;
        let mut ic = self.sdk.instruments();
        let resp = ic
            .get_instrument_by(InstrumentRequest {
                id_type: InstrumentIdType::Figi as i32,
                class_code: None,
                id: figi.clone(),
            })
            .await?;
        let inst = resp
            .into_inner()
            .instrument
            .ok_or_else(|| anyhow!("Instrument '{}' not found via GetInstrumentBy", instrument))?;
        let lot_size = inst.lot.max(1);
        let min_price_step = inst
            .min_price_increment
            .as_ref()
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);
        let specs = InstrumentSpecs {
            lot_size,
            min_price_step,
        };
        self.specs_cache
            .write()
            .await
            .insert(instrument.to_string(), specs);
        Ok(specs)
    }

    pub fn sdk(&self) -> TInvestSdk {
        self.sdk.clone()
    }

    fn market_data(&self) -> MarketDataService {
        MarketDataService::new(self.sdk.clone())
    }

    fn portfolio_service(&self) -> PortfolioService {
        PortfolioService::new(self.sdk.clone(), self.account_id.clone())
    }

    fn order_book_service(&self) -> OrderBookService {
        OrderBookService::new(self.sdk.clone())
    }
}

#[async_trait]
impl Broker for TinkoffBroker {
    fn name(&self) -> &str {
        &self.name
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Tinkoff
    }

    async fn candles(
        &self,
        instrument: &str,
        interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;

        use t_invest_sdk::api::CandleInterval as TI;
        let ti = match interval {
            CandleInterval::Min1 => TI::CandleInterval1Min,
            CandleInterval::Min5 => TI::CandleInterval5Min,
            CandleInterval::Min15 => TI::CandleInterval15Min,
            CandleInterval::Hour1 => t_invest_sdk::api::CandleInterval::Hour,
            CandleInterval::Hour4 => TI::CandleInterval4Hour,
            CandleInterval::Day1 => t_invest_sdk::api::CandleInterval::Day,
            _ => t_invest_sdk::api::CandleInterval::Day,
        };

        // GetCandles wants a figi/uid like GetLastPrices: a bare ticker is 50002
        // "not found", so rule-based strategies on Tinkoff got no candles at all.
        let figi = self.resolve_figi(instrument).await?;
        let sdk = self.market_data();
        let hist = sdk.get_historical_candles(&figi, ti, days.max(1)).await?;

        Ok(hist
            .iter()
            .filter_map(|c| {
                let time = c
                    .time
                    .as_ref()
                    .and_then(|t| DateTime::from_timestamp(t.seconds, t.nanos as u32))?;
                Some(Candle {
                    open: crate::client::market_data::extract_price(&c.open).ok()?,
                    high: crate::client::market_data::extract_price(&c.high).ok()?,
                    low: crate::client::market_data::extract_price(&c.low).ok()?,
                    close: crate::client::market_data::extract_price(&c.close).ok()?,
                    volume: c.volume as f64,
                    time,
                    ticker: instrument.to_string(),
                })
            })
            .collect())
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;
        // GetLastPrices wants a figi/uid/ticker_classCode; a bare ticker silently
        // matched nothing and the caller saw price 0. Resolve first, fail loudly.
        let figi = self.resolve_figi(instrument).await?;
        self.market_data().get_last_price(&figi).await
    }

    async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook> {
        let ob = self.order_book_service();
        let book = ob.get_order_book(instrument, depth as i32).await?;

        Ok(OrderBook {
            figi: instrument.to_string(),
            bids: book
                .bids
                .iter()
                .map(|b| OrderBookLevel {
                    price: b.price,
                    volume: b.quantity as f64,
                })
                .collect(),
            asks: book
                .asks
                .iter()
                .map(|a| OrderBookLevel {
                    price: a.price,
                    volume: a.quantity as f64,
                })
                .collect(),
            timestamp: Utc::now(),
        })
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        self.rate_limiter.acquire_with_backoff(3, 200).await?;

        use t_invest_sdk::api::*;

        // Tinkoff API expects figi in instrument_id. If the caller passed a
        // ticker (the rest of the pipeline works in tickers), resolve it first.
        let figi = self.resolve_figi(&request.instrument).await?;

        // PostOrderRequest.quantity is in LOTS; the pipeline works in shares.
        // Convert here so every caller gets the right exposure without
        // knowing about lot sizes.
        let specs = self.resolve_instrument_specs(&request.instrument).await?;
        let lots = shares_to_lots(&request.instrument, request.quantity, specs.lot_size)
            .ok_or_else(|| {
                anyhow!(
                    "Ticker '{}': {} shares is below 1 lot (size {}); order not sent",
                    request.instrument,
                    request.quantity,
                    specs.lot_size
                )
            })?;

        let direction = match request.action {
            OrderAction::Buy => OrderDirection::Buy,
            OrderAction::Sell => OrderDirection::Sell,
        };
        let tinkoff_order_type = match request.order_type {
            mb_core::OrderType::Limit => t_invest_sdk::api::OrderType::Limit,
            mb_core::OrderType::Market => t_invest_sdk::api::OrderType::Market,
            // Stop execution is carried by `place_stop_order` (its parameters
            // live in `StopOrderRequest`), not by a plain order.
            mb_core::OrderType::Stop | mb_core::OrderType::StopLimit => {
                return Err(anyhow::anyhow!(
                    "OrderType::{:?} is not a plain order: use place_stop_order",
                    request.order_type
                ));
            }
        };

        // Quantize the limit price to the instrument's min price step so the
        // exchange doesn't reject it. Buy floors, Sell ceils (conservative).
        let action = request.action;
        let price = request
            .price
            .map(|p| to_quotation(quantize_price(p, specs.min_price_step, &action)));

        // Idempotency key must be unique per request; a per-second timestamp
        // collides for two orders placed in the same second. Use a UUID v4
        // when the caller didn't supply one.
        let client_order_id = request
            .client_order_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        #[allow(deprecated)]
        let req = PostOrderRequest {
            figi: Some(figi.clone()),
            quantity: lots,
            price,
            direction: direction as i32,
            account_id: self.account_id.clone(),
            order_type: tinkoff_order_type as i32,
            order_id: client_order_id.clone(),
            instrument_id: figi.clone(),
            confirm_margin_trade: false,
            time_in_force: 0,
            price_type: 0,
        };

        let response = self.sdk.orders().post_order(req).await?;
        let r = response.into_inner();

        // lots_executed is in lots; report it back in shares to match the
        // units the caller used on input.
        let filled_shares = r.lots_executed as i32 * specs.lot_size;

        Ok(OrderResponse {
            commission: 0.0,
            order_id: r.order_id,
            client_order_id: Some(client_order_id),
            instrument: request.instrument,
            action,
            quantity: request.quantity,
            filled_quantity: filled_shares,
            price: request.price,
            avg_fill_price: None,
            status: map_tinkoff_status(r.execution_report_status),
            created_at: Utc::now(),
            message: "Placed via Tinkoff".to_string(),
        })
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        use t_invest_sdk::api::*;
        let req = CancelOrderRequest {
            account_id: self.account_id.clone(),
            order_id: order_id.to_string(),
            order_id_type: Some(0),
        };
        self.sdk.orders().cancel_order(req).await?;
        Ok(())
    }

    /// Active orders, keyed and sized the way the rest of the pipeline speaks:
    /// `instrument` is the bare ticker (not a figi) and quantities are in shares
    /// (the wire reports lots). Specs come from the ticker-keyed cache, so the
    /// conversion costs no extra request per call.
    async fn get_orders(&self, instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;

        use t_invest_sdk::api::*;
        let req = GetOrdersRequest {
            account_id: self.account_id.clone(),
            advanced_filters: None,
        };
        let response = self.sdk.orders().get_orders(req).await?;
        let r = response.into_inner();

        let want = instrument.map(bare_ticker);
        let mut orders = Vec::with_capacity(r.orders.len());
        for o in &r.orders {
            let ticker = if o.ticker.is_empty() {
                // Older responses omit the ticker; the pipeline's key is the ticker,
                // so fall back to resolving the figi it does send.
                self.resolve_ticker(&o.figi).await.unwrap_or_default()
            } else {
                o.ticker.clone()
            };
            if let Some(want) = want
                && !ticker.eq_ignore_ascii_case(want)
            {
                continue;
            }
            // Lots → shares. An unresolvable instrument keeps the raw lots rather
            // than silently reporting a tenth of the real size.
            let lot = self
                .resolve_instrument_specs(&ticker)
                .await
                .map(|s| s.lot_size)
                .unwrap_or_else(|e| {
                    log::warn!(
                        "Order {}: lot size for '{ticker}' unknown ({e})",
                        o.order_id
                    );
                    1
                });
            orders.push(OrderResponse {
                commission: 0.0,
                order_id: o.order_id.clone(),
                client_order_id: (!o.order_request_id.is_empty())
                    .then(|| o.order_request_id.clone()),
                instrument: ticker,
                // Map the real direction instead of hardcoding Buy.
                action: map_tinkoff_direction(o.direction),
                quantity: (o.lots_requested * lot as i64) as i32,
                filled_quantity: (o.lots_executed * lot as i64) as i32,
                // Gross amount of the request; the per-unit price is what callers
                // compare against the market.
                price: o
                    .initial_order_price
                    .as_ref()
                    .filter(|_| o.lots_requested > 0)
                    .map(|m| money_to_f64(m) / (o.lots_requested as f64 * lot.max(1) as f64)),
                avg_fill_price: o
                    .executed_order_price
                    .as_ref()
                    .filter(|_| o.lots_executed > 0)
                    .map(|m| money_to_f64(m) / (o.lots_executed as f64 * lot.max(1) as f64)),
                // Map the real execution status instead of hardcoding New.
                status: map_tinkoff_status(o.execution_report_status),
                created_at: o
                    .order_date
                    .as_ref()
                    .and_then(|t| DateTime::from_timestamp(t.seconds, t.nanos as u32))
                    .unwrap_or_else(Utc::now),
                message: "Fetched from Tinkoff".to_string(),
            });
        }
        Ok(orders)
    }

    async fn place_stop_order(&self, request: StopOrderRequest) -> Result<OrderResponse> {
        self.rate_limiter.acquire_with_backoff(3, 200).await?;

        use t_invest_sdk::api::*;

        // PostStopOrderRequest.quantity is also in lots — same conversion as
        // for place_order. The stop instrument is resolved via the ticker
        // path so spec caching keys off the same identifier.
        let specs = self.resolve_instrument_specs(&request.instrument).await?;
        // Same as place_order: the API needs a figi, not a bare ticker —
        // cache hit, resolve_instrument_specs already resolved it above.
        let figi = self.resolve_figi(&request.instrument).await?;
        let lots = shares_to_lots(&request.instrument, request.quantity, specs.lot_size)
            .ok_or_else(|| {
                anyhow!(
                    "Ticker '{}': {} shares is below 1 lot (size {}); stop order not sent",
                    request.instrument,
                    request.quantity,
                    specs.lot_size
                )
            })?;

        // A stop-loss/take-profit closes a long position by selling, or a short by buying.
        let direction = match request.action {
            OrderAction::Buy => StopOrderDirection::Buy,
            OrderAction::Sell => StopOrderDirection::Sell,
        };
        let stop_order_type = match request.kind {
            mb_core::StopOrderKind::StopLoss => StopOrderType::StopLoss,
            mb_core::StopOrderKind::TakeProfit => StopOrderType::TakeProfit,
        };

        // Quantize both the child limit price and the trigger price.
        let action = request.action;
        let price = request
            .price
            .map(|p| to_quotation(quantize_price(p, specs.min_price_step, &action)));
        let stop_price = to_quotation(quantize_price(
            request.stop_price,
            specs.min_price_step,
            &action,
        ));

        let client_order_id = request
            .client_order_id
            .clone()
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        #[allow(deprecated)]
        let req = PostStopOrderRequest {
            figi: Some(figi.clone()),
            quantity: lots,
            // Limit price for the child order; None ⇒ market child order.
            price,
            stop_price: Some(stop_price),
            direction: direction as i32,
            account_id: self.account_id.clone(),
            expiration_type: StopOrderExpirationType::GoodTillCancel as i32,
            stop_order_type: stop_order_type as i32,
            expire_date: None,
            instrument_id: figi,
            exchange_order_type: 0,
            take_profit_type: 0,
            trailing_data: None,
            price_type: 0,
            order_id: client_order_id.clone(),
            confirm_margin_trade: false,
            instant_execution: None,
        };

        let response = self.sdk.stop_orders().post_stop_order(req).await?;
        let r = response.into_inner();

        Ok(OrderResponse {
            commission: 0.0,
            order_id: r.stop_order_id,
            client_order_id: Some(client_order_id),
            instrument: request.instrument,
            action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: request.price,
            avg_fill_price: None,
            status: OrderStatus::New,
            created_at: Utc::now(),
            message: format!("Stop {:?} placed via Tinkoff", request.kind),
        })
    }

    /// Stop orders of the account in every status: callers tell the live ones
    /// by `working`. Converted the way `get_orders` converts — bare ticker,
    /// shares instead of lots.
    async fn get_stop_orders(&self, instrument: Option<&str>) -> Result<Vec<StopOrderView>> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;

        use t_invest_sdk::api::*;
        let req = GetStopOrdersRequest {
            account_id: self.account_id.clone(),
            status: StopOrderStatusOption::StopOrderStatusAll as i32,
            from: None,
            to: None,
        };
        let stops = self
            .sdk
            .stop_orders()
            .get_stop_orders(req)
            .await?
            .into_inner()
            .stop_orders;

        let want = instrument.map(bare_ticker);
        let mut views = Vec::with_capacity(stops.len());
        for stop in &stops {
            let ticker = if stop.ticker.is_empty() {
                self.resolve_ticker(&stop.figi).await.unwrap_or_default()
            } else {
                stop.ticker.clone()
            };
            if let Some(want) = want
                && !ticker.eq_ignore_ascii_case(want)
            {
                continue;
            }
            let lot = self
                .resolve_instrument_specs(&ticker)
                .await
                .map(|specs| specs.lot_size)
                .unwrap_or_else(|e| {
                    log::warn!(
                        "Stop order {}: lot size for '{ticker}' unknown ({e})",
                        stop.stop_order_id
                    );
                    1
                });
            views.push(stop_order_view(stop, &ticker, lot));
        }
        Ok(views)
    }

    /// Stop orders are a separate service on T-Invest: `cancel_order` cannot
    /// reach them, which left the sibling of a fired stop live.
    async fn cancel_stop_order(&self, stop_order_id: &str) -> Result<()> {
        use t_invest_sdk::api::CancelStopOrderRequest;
        let req = CancelStopOrderRequest {
            account_id: self.account_id.clone(),
            stop_order_id: stop_order_id.to_string(),
        };
        self.sdk.stop_orders().cancel_stop_order(req).await?;
        Ok(())
    }

    /// Ask the exchange directly. Scanning `get_orders` (active orders only)
    /// reported every filled order as `Cancelled`.
    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;

        use t_invest_sdk::api::GetOrderStateRequest;
        let req = GetOrderStateRequest {
            account_id: self.account_id.clone(),
            order_id: order_id.to_string(),
            price_type: 0,
            order_id_type: Some(0),
        };
        let state = self.sdk.orders().get_order_state(req).await?.into_inner();
        Ok(map_tinkoff_status(state.execution_report_status))
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;

        let ps = self.portfolio_service();
        let info = ps.get_portfolio().await?;

        let mut positions = Vec::new();
        for pos in &info.positions {
            positions.push(PositionView {
                // Bare ticker, not instrument_uid: callers ask by ticker, and a
                // uid key made `position(ticker)` always miss.
                instrument: pos.ticker.clone(),
                quantity: pos.quantity as i32,
                average_price: pos.average_position_price,
                current_price: pos.current_price,
                pnl: (pos.current_price - pos.average_position_price) * pos.quantity as f64,
                pnl_pct: if pos.average_position_price > 0.0 {
                    (pos.current_price - pos.average_position_price) / pos.average_position_price
                        * 100.0
                } else {
                    0.0
                },
                total_value: pos.current_price * pos.quantity as f64,
            });
        }

        let total_pnl = positions.iter().map(|p| p.pnl).sum();
        let cash = ps.get_available_balance().await?;

        // Same contract as MockBroker: total_balance = cash, total_value = equity.
        Ok(PortfolioView {
            account_id: self.account_id.clone(),
            total_balance: cash,
            available_balance: cash,
            total_value: info.total_amount,
            positions,
            total_pnl,
        })
    }

    async fn balance(&self) -> Result<f64> {
        self.rate_limiter.acquire_with_backoff(3, 100).await?;
        self.portfolio_service().get_available_balance().await
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }
}

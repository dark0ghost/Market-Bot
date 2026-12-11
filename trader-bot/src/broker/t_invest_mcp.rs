//! T-Invest broker over the official hosted T-Invest MCP server
//! (`https://invest-public-api.tbank.ru/mcp`, sandbox: `sandbox-invest-public-api`).
//!
//! Tool names and payload shapes come from the server's own `tools/list`
//! (dump: `tests/t_invest_mcp_live.rs`). Notable conventions:
//! - instruments are `ticker_classCode` (`SBER_TQBR`); a bare ticker defaults to TQBR,
//! - order and position quantities are in lots / securities respectively,
//! - prices are `Quotation {value: "<decimal>"}` / `MoneyValue {currency, value}`.

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::tinkoff::{quantize_price, shares_to_lots};
use crate::core::*;
use crate::mcp::client::McpClient;

pub const PROD_URL: &str = "https://invest-public-api.tbank.ru/mcp";
pub const SANDBOX_URL: &str = "https://sandbox-invest-public-api.tbank.ru/mcp";

/// `Quotation` and `MoneyValue` both carry a decimal string in `value`.
#[derive(Deserialize, Default)]
struct Dec {
    value: Option<String>,
    currency: Option<String>,
}

fn dec(d: &Option<Dec>) -> Option<f64> {
    d.as_ref()?.value.as_deref()?.parse().ok()
}

fn int(s: &Option<String>) -> i64 {
    s.as_deref().and_then(|v| v.parse().ok()).unwrap_or(0)
}

fn stop_order_ids(resp: StopOrdersResp) -> Vec<String> {
    resp.stop_orders
        .into_iter()
        .map(|s| s.stop_order_id)
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CandlesResp {
    #[serde(default)]
    candles: Vec<TCandle>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TCandle {
    time: String,
    open: Option<Dec>,
    high: Option<Dec>,
    low: Option<Dec>,
    close: Option<Dec>,
    volume: Option<String>,
}

#[derive(Deserialize)]
struct MarketValuesResp {
    #[serde(default)]
    instruments: Vec<MarketValues>,
}

#[derive(Deserialize)]
struct MarketValues {
    #[serde(default)]
    values: Vec<MarketValue>,
}

#[derive(Deserialize)]
struct MarketValue {
    #[serde(rename = "type")]
    kind: Option<String>,
    value: Option<Dec>,
}

#[derive(Deserialize)]
struct BookResp {
    #[serde(default)]
    bids: Vec<BookLevel>,
    #[serde(default)]
    asks: Vec<BookLevel>,
}

#[derive(Deserialize)]
struct BookLevel {
    price: Option<Dec>,
    quantity: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderState {
    order_id: String,
    direction: Option<String>,
    execution_report_status: Option<String>,
    lots_requested: Option<String>,
    lots_executed: Option<String>,
    initial_security_price: Option<Dec>,
    executed_order_price: Option<Dec>,
}

#[derive(Deserialize)]
struct OrdersResp {
    #[serde(default)]
    orders: Vec<OrderState>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopOrdersResp {
    #[serde(default)]
    stop_orders: Vec<StopOrder>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopOrder {
    stop_order_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PortfolioResp {
    total_amount_portfolio: Option<Dec>,
    #[serde(default)]
    positions: Vec<TPosition>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TPosition {
    ticker: Option<String>,
    class_code: Option<String>,
    quantity: Option<Dec>,
    average_position_price: Option<Dec>,
    /// Absolute unrealized PnL in the position currency.
    expected_yield: Option<Dec>,
}

#[derive(Deserialize)]
struct PositionsResp {
    #[serde(default)]
    money: Vec<Dec>,
}

#[derive(Deserialize)]
struct ShareResp {
    instrument: ShareInfo,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShareInfo {
    lot: Option<i32>,
    min_price_increment: Option<Dec>,
}

#[derive(Deserialize)]
struct AccountsResp {
    #[serde(default)]
    accounts: Vec<AccountInfo>,
}

#[derive(Deserialize)]
struct AccountInfo {
    id: String,
}

#[derive(Clone, Copy)]
struct Specs {
    lot: i32,
    step: f64,
}

/// `SBER` → `SBER_TQBR`; `SBER_TQBR` passes through.
// ponytail: bare tickers default to TQBR (MOEX shares); configure ticker_classCode for bonds/ETFs.
fn instrument_id(instrument: &str) -> String {
    if instrument.contains('_') {
        instrument.to_string()
    } else {
        format!("{instrument}_TQBR")
    }
}

fn interval(i: CandleInterval) -> &'static str {
    match i {
        CandleInterval::Min1 => "CANDLE_INTERVAL_1_MIN",
        CandleInterval::Min5 => "CANDLE_INTERVAL_5_MIN",
        CandleInterval::Min15 => "CANDLE_INTERVAL_15_MIN",
        CandleInterval::Hour1 => "CANDLE_INTERVAL_HOUR",
        CandleInterval::Hour4 => "CANDLE_INTERVAL_4_HOUR",
        CandleInterval::Day1 => "CANDLE_INTERVAL_DAY",
        CandleInterval::Week1 => "CANDLE_INTERVAL_WEEK",
        CandleInterval::Month1 => "CANDLE_INTERVAL_MONTH",
    }
}

fn map_status(s: Option<&str>) -> OrderStatus {
    match s {
        Some("EXECUTION_REPORT_STATUS_FILL") => OrderStatus::Filled,
        Some("EXECUTION_REPORT_STATUS_PARTIALLYFILL") => OrderStatus::PartiallyFilled,
        Some("EXECUTION_REPORT_STATUS_NEW") => OrderStatus::New,
        Some("EXECUTION_REPORT_STATUS_REJECTED") => OrderStatus::Rejected,
        Some("EXECUTION_REPORT_STATUS_CANCELLED") => OrderStatus::Cancelled,
        _ => OrderStatus::Pending,
    }
}

fn quotation(price: f64) -> Value {
    json!({ "value": format!("{price}") })
}

/// Intraday candles carry RFC3339 times; day/week/month candles come as a bare
/// date (`2026-09-30`), read as midnight UTC.
fn candle_time(s: &str) -> Result<DateTime<Utc>> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Ok(t.with_timezone(&Utc));
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .map(|d| d.and_time(chrono::NaiveTime::MIN).and_utc())
        .map_err(|e| anyhow!("bad candle time {s}: {e}"))
}

fn to_candles(resp: CandlesResp, instrument: &str) -> Result<Vec<Candle>> {
    resp.candles
        .into_iter()
        .map(|c| {
            let time = candle_time(&c.time)?;
            Ok(Candle {
                open: dec(&c.open).unwrap_or(0.0),
                high: dec(&c.high).unwrap_or(0.0),
                low: dec(&c.low).unwrap_or(0.0),
                close: dec(&c.close).unwrap_or(0.0),
                volume: int(&c.volume) as f64,
                time,
                ticker: instrument.to_string(),
            })
        })
        .collect()
}

fn to_book(resp: BookResp, instrument: &str) -> OrderBook {
    let levels = |v: Vec<BookLevel>| -> Vec<OrderBookLevel> {
        v.into_iter()
            .map(|l| OrderBookLevel {
                price: dec(&l.price).unwrap_or(0.0),
                volume: int(&l.quantity) as f64,
            })
            .collect()
    };
    OrderBook {
        figi: instrument.to_string(),
        bids: levels(resp.bids),
        asks: levels(resp.asks),
        timestamp: Utc::now(),
    }
}

/// `cash` = unblocked RUB from `invest_get_positions`; currency rows (CETS) are
/// not positions — counting them would trip `max_open_positions`.
fn to_portfolio(resp: PortfolioResp, cash: f64, account_id: &str) -> PortfolioView {
    let positions: Vec<PositionView> = resp
        .positions
        .iter()
        .filter(|p| p.class_code.as_deref() != Some("CETS"))
        .map(|p| {
            let qty = dec(&p.quantity).unwrap_or(0.0);
            let avg = dec(&p.average_position_price).unwrap_or(0.0);
            let pnl = dec(&p.expected_yield).unwrap_or(0.0);
            let cur = if qty != 0.0 { avg + pnl / qty } else { avg };
            PositionView {
                instrument: p.ticker.clone().unwrap_or_default(),
                quantity: qty as i32,
                average_price: avg,
                current_price: cur,
                pnl,
                pnl_pct: if avg > 0.0 {
                    (cur - avg) / avg * 100.0
                } else {
                    0.0
                },
                total_value: cur * qty,
            }
        })
        .collect();
    let held: f64 = positions.iter().map(|p| p.total_value).sum();
    PortfolioView {
        account_id: account_id.to_string(),
        total_balance: cash,
        available_balance: cash,
        total_pnl: positions.iter().map(|p| p.pnl).sum(),
        total_value: dec(&resp.total_amount_portfolio).unwrap_or(cash + held),
        positions,
    }
}

fn rub(money: &[Dec]) -> f64 {
    money
        .iter()
        .filter(|m| {
            m.currency
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case("rub"))
        })
        .filter_map(|m| m.value.as_deref()?.parse::<f64>().ok())
        .sum()
}

pub struct TInvestMcpBroker {
    client: Arc<McpClient>,
    account_id: String,
    specs: Mutex<HashMap<String, Specs>>,
}

impl TInvestMcpBroker {
    /// `account_id = None` picks the first open brokerage account of the token.
    /// `sandbox_open = Some(rub)`: when there is none, open a sandbox account and
    /// deposit `rub` into it. Only pass it for the sandbox endpoint.
    pub async fn new(
        client: Arc<McpClient>,
        account_id: Option<String>,
        sandbox_open: Option<f64>,
    ) -> Result<Self> {
        let account_id = match account_id.filter(|a| !a.is_empty()) {
            Some(a) => a,
            None => {
                let resp: AccountsResp = call(
                    &client,
                    "invest_list_broker_accounts",
                    json!({ "status": "ACCOUNT_STATUS_OPEN" }),
                )
                .await?;
                match (resp.accounts.into_iter().next(), sandbox_open) {
                    (Some(a), _) => a.id,
                    (None, Some(rub)) => open_sandbox(&client, rub).await?,
                    (None, None) => {
                        return Err(anyhow!(
                            "no open T-Invest account; set sandbox.open_account=true or account_id"
                        ));
                    }
                }
            }
        };
        Ok(Self {
            client,
            account_id,
            specs: Mutex::new(HashMap::new()),
        })
    }

    async fn call<T: DeserializeOwned>(&self, tool: &str, args: Value) -> Result<T> {
        call(&self.client, tool, args).await
    }

    /// Ids of the stop orders the broker currently holds.
    ///
    /// Stop orders are a separate book from exchange orders: `invest_get_orders`
    /// never lists them and `invest_cancel_order` cannot cancel them.
    pub async fn stop_order_ids(&self) -> Result<Vec<String>> {
        let resp: StopOrdersResp = self
            .call(
                "invest_get_stoporders",
                json!({ "accountId": self.account_id, "status": "STOP_ORDER_STATUS_ACTIVE" }),
            )
            .await?;
        Ok(stop_order_ids(resp))
    }

    // ponytail: lot/step via invest_get_share — shares only; ETFs/bonds need their own tool.
    async fn specs(&self, id: &str) -> Result<Specs> {
        if let Some(s) = self.specs.lock().await.get(id) {
            return Ok(*s);
        }
        let resp: ShareResp = self
            .call(
                "invest_get_share",
                json!({
                    "instrumentId": id,
                    "idType": "INSTRUMENT_ID_TYPE_ID",
                    "responseView": ["STATIC_DATA", "MARKET_DATA"],
                }),
            )
            .await?;
        let s = Specs {
            lot: resp.instrument.lot.unwrap_or(1).max(1),
            step: dec(&resp.instrument.min_price_increment).unwrap_or(0.0),
        };
        self.specs.lock().await.insert(id.to_string(), s);
        Ok(s)
    }

    async fn lots(&self, instrument: &str, id: &str, quantity: i32) -> Result<(i64, Specs)> {
        let specs = self.specs(id).await?;
        let lots = shares_to_lots(instrument, quantity, specs.lot).ok_or_else(|| {
            anyhow!(
                "Ticker '{instrument}': {quantity} shares is below 1 lot (size {}); order not sent",
                specs.lot
            )
        })?;
        Ok((lots, specs))
    }

    async fn cash(&self) -> Result<f64> {
        let resp: PositionsResp = self
            .call(
                "invest_get_positions",
                json!({ "accountId": self.account_id }),
            )
            .await?;
        Ok(rub(&resp.money))
    }
}

async fn open_sandbox(client: &McpClient, rub: f64) -> Result<String> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Opened {
        account_id: String,
    }
    let opened: Opened = call(client, "invest_open_sandbox_account", json!({})).await?;
    log::info!("Opened T-Invest sandbox account {}", opened.account_id);
    if rub > 0.0 {
        let _: Value = call(
            client,
            "invest_deposit_sandbox_account",
            json!({
                "accountId": opened.account_id,
                "amount": { "currency": "rub", "value": format!("{rub}") },
            }),
        )
        .await?;
        log::info!("Sandbox account funded with {rub} RUB");
    }
    Ok(opened.account_id)
}

async fn call<T: DeserializeOwned>(client: &McpClient, tool: &str, args: Value) -> Result<T> {
    let v = client.call_tool(tool, args).await?;
    serde_json::from_value(v).map_err(|e| anyhow!("{tool}: unexpected payload: {e}"))
}

#[async_trait]
impl Broker for TInvestMcpBroker {
    fn name(&self) -> &str {
        "t_invest_mcp"
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Tinkoff
    }

    async fn candles(
        &self,
        instrument: &str,
        candle_interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        let to = Utc::now();
        let from = to - chrono::Duration::days(days as i64);
        let resp: CandlesResp = self
            .call(
                "invest_get_candles",
                json!({
                    "instrumentId": instrument_id(instrument),
                    "interval": interval(candle_interval),
                    "from": from.to_rfc3339(),
                    "to": to.to_rfc3339(),
                }),
            )
            .await?;
        to_candles(resp, instrument)
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        let resp: MarketValuesResp = self
            .call(
                "invest_get_market_values",
                json!({ "instrumentId": [instrument_id(instrument)] }),
            )
            .await?;
        resp.instruments
            .iter()
            .flat_map(|i| &i.values)
            .find(|v| v.kind.as_deref() == Some("INSTRUMENT_VALUE_LAST_PRICE"))
            .and_then(|v| dec(&v.value))
            .ok_or_else(|| anyhow!("no last price for {instrument}"))
    }

    async fn order_book(&self, instrument: &str, depth: u32) -> Result<OrderBook> {
        let resp: BookResp = self
            .call(
                "invest_get_orderbook",
                json!({ "instrumentId": instrument_id(instrument), "depth": depth.clamp(1, 50) }),
            )
            .await?;
        Ok(to_book(resp, instrument))
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        let id = instrument_id(&request.instrument);
        let (lots, specs) = self
            .lots(&request.instrument, &id, request.quantity)
            .await?;
        let (order_type, price) = match request.order_type {
            OrderType::Market => ("ORDER_TYPE_MARKET", None),
            OrderType::Limit => (
                "ORDER_TYPE_LIMIT",
                request
                    .price
                    .map(|p| quantize_price(p, specs.step, &request.action)),
            ),
            // Stop execution is carried by `create_stoporder` (stop price +
            // stop condition there), not by a plain order.
            OrderType::Stop | OrderType::StopLimit => {
                return Err(anyhow::anyhow!(
                    "OrderType::{:?} is not a plain order: use place_stop_order",
                    request.order_type
                ));
            }
        };
        let mut args = json!({
            "accountId": self.account_id,
            "instrumentId": id,
            "quantity": lots,
            "direction": match request.action {
                OrderAction::Buy => "ORDER_DIRECTION_BUY",
                OrderAction::Sell => "ORDER_DIRECTION_SELL",
            },
            "orderType": order_type,
            // Never consent to an uncovered (margin) position.
            "confirmMarginTrade": false,
        });
        if let Some(p) = price {
            args["price"] = quotation(p);
        }
        let st: OrderState = self.call("invest_create_order", args).await?;
        Ok(OrderResponse {
            commission: 0.0,
            order_id: st.order_id,
            client_order_id: request.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: int(&st.lots_executed) as i32 * specs.lot,
            price,
            avg_fill_price: dec(&st.executed_order_price),
            status: map_status(st.execution_report_status.as_deref()),
            created_at: Utc::now(),
            message: "Placed via T-Invest MCP".to_string(),
        })
    }

    async fn place_stop_order(&self, request: StopOrderRequest) -> Result<OrderResponse> {
        let id = instrument_id(&request.instrument);
        let (lots, specs) = self
            .lots(&request.instrument, &id, request.quantity)
            .await?;
        let mut args = json!({
            "accountId": self.account_id,
            "instrumentId": id,
            "quantity": lots,
            "direction": match request.action {
                OrderAction::Buy => "STOP_ORDER_DIRECTION_BUY",
                OrderAction::Sell => "STOP_ORDER_DIRECTION_SELL",
            },
            "stopOrderType": match request.kind {
                StopOrderKind::StopLoss => "STOP_ORDER_TYPE_STOP_LOSS",
                StopOrderKind::TakeProfit => "STOP_ORDER_TYPE_TAKE_PROFIT",
            },
            "stopPrice": quotation(quantize_price(request.stop_price, specs.step, &request.action)),
            "expirationType": "STOP_ORDER_EXPIRATION_TYPE_GOOD_TILL_CANCEL",
            "exchangeOrderType": if request.price.is_some() {
                "EXCHANGE_ORDER_TYPE_LIMIT"
            } else {
                "EXCHANGE_ORDER_TYPE_MARKET"
            },
            "confirmMarginTrade": false,
        });
        if let Some(p) = request.price {
            args["price"] = quotation(quantize_price(p, specs.step, &request.action));
        }
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct StopResp {
            stop_order_id: String,
        }
        let resp: StopResp = self.call("invest_create_stoporder", args).await?;
        Ok(OrderResponse {
            commission: 0.0,
            order_id: resp.stop_order_id,
            client_order_id: request.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: request.price,
            avg_fill_price: None,
            status: OrderStatus::New,
            created_at: Utc::now(),
            message: format!("Stop {:?} placed via T-Invest MCP", request.kind),
        })
    }

    /// Cancels either kind of order. Stop orders are a separate book: sending a
    /// stop id to `invest_cancel_order` fails, so `close_position` could never
    /// drop the sibling stop and it would fire later, reversing the position.
    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        if self.stop_order_ids().await?.iter().any(|id| id == order_id) {
            let _: Value = self
                .call(
                    "invest_cancel_stoporder",
                    json!({ "accountId": self.account_id, "stopOrderId": order_id }),
                )
                .await?;
            return Ok(());
        }
        let _: Value = self
            .call(
                "invest_cancel_order",
                json!({ "accountId": self.account_id, "orderId": order_id }),
            )
            .await?;
        Ok(())
    }

    /// `invest_get_orders` returns no instrument and quantities in lots, so
    /// `instrument` is empty, `quantity` is lots and the filter is ignored.
    // ponytail: enrich via invest_get_order_state if a caller ever needs per-instrument orders.
    async fn get_orders(&self, _instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        let resp: OrdersResp = self
            .call("invest_get_orders", json!({ "accountId": self.account_id }))
            .await?;
        Ok(resp
            .orders
            .into_iter()
            .filter_map(|o| {
                let action = match o.direction.as_deref() {
                    Some("ORDER_DIRECTION_BUY") => OrderAction::Buy,
                    Some("ORDER_DIRECTION_SELL") => OrderAction::Sell,
                    _ => return None,
                };
                Some(OrderResponse {
                    commission: 0.0,
                    status: map_status(o.execution_report_status.as_deref()),
                    quantity: int(&o.lots_requested) as i32,
                    filled_quantity: int(&o.lots_executed) as i32,
                    price: dec(&o.initial_security_price),
                    avg_fill_price: None,
                    order_id: o.order_id,
                    client_order_id: None,
                    instrument: String::new(),
                    action,
                    created_at: Utc::now(),
                    message: "Fetched from T-Invest MCP".to_string(),
                })
            })
            .collect())
    }

    /// Direct lookup: a filled order is reported as Filled, not as a vanished (Cancelled) one.
    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        let st: OrderState = self
            .call(
                "invest_get_order_state",
                json!({ "accountId": self.account_id, "orderId": order_id }),
            )
            .await?;
        Ok(map_status(st.execution_report_status.as_deref()))
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        let resp: PortfolioResp = self
            .call(
                "invest_get_portfolio",
                json!({ "accountId": self.account_id, "responseView": ["FULL"] }),
            )
            .await?;
        Ok(to_portfolio(resp, self.cash().await?, &self.account_id))
    }

    async fn balance(&self) -> Result<f64> {
        self.cash().await
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse<T: DeserializeOwned>(v: Value) -> T {
        serde_json::from_value(v).expect("fixture matches schema")
    }

    #[test]
    fn instrument_ids() {
        assert_eq!(instrument_id("SBER"), "SBER_TQBR");
        assert_eq!(instrument_id("SU26238RMFS4_TQOB"), "SU26238RMFS4_TQOB");
        assert_eq!(bare_ticker("SBER_TQBR"), "SBER");
        assert_eq!(bare_ticker("SBER"), "SBER");
    }

    #[test]
    fn candles_parse_quotation_strings() {
        let c = to_candles(
            parse(json!({"candles": [{
                "time": "2026-10-09T07:00:00Z", "isComplete": true,
                "open": {"value": "300.1"}, "high": {"value": "305"},
                "low": {"value": "299.5"}, "close": {"value": "304.2"},
                "volume": "12345"
            }], "priceCurrency": "rub"})),
            "SBER",
        )
        .unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].close, 304.2);
        assert_eq!(c[0].volume, 12345.0);
    }

    #[test]
    fn candle_time_accepts_rfc3339_and_bare_date() {
        assert_eq!(
            candle_time("2026-09-30T07:00:00Z").unwrap().to_rfc3339(),
            "2026-09-30T07:00:00+00:00"
        );
        assert_eq!(
            candle_time("2026-09-30").unwrap().to_rfc3339(),
            "2026-09-30T00:00:00+00:00"
        );
        assert!(candle_time("garbage").is_err());
    }

    #[test]
    fn book_levels_parse() {
        let b = to_book(
            parse(json!({
                "bids": [{"price": {"value": "300.0"}, "quantity": "10"}],
                "asks": [{"price": {"value": "300.1"}, "quantity": "7"}],
                "priceCurrency": "rub"
            })),
            "SBER",
        );
        assert_eq!(b.bids[0].price, 300.0);
        assert_eq!(b.asks[0].volume, 7.0);
    }

    #[test]
    fn stop_orders_parse_to_ids() {
        assert_eq!(
            stop_order_ids(parse(json!({
                "stopOrders": [{"stopOrderId": "sl-1"}, {"stopOrderId": "tp-2"}]
            }))),
            vec!["sl-1".to_string(), "tp-2".to_string()]
        );
        // An account with no stops returns an empty list, not a parse error.
        assert!(stop_order_ids(parse(json!({}))).is_empty());
    }

    #[test]
    fn last_price_picks_last_price_type() {
        let r: MarketValuesResp = parse(json!({"instruments": [{
            "ticker": "SBER", "classCode": "TQBR", "priceCurrency": "rub",
            "values": [
                {"type": "INSTRUMENT_VALUE_CLOSE_PRICE", "value": {"value": "290"}},
                {"type": "INSTRUMENT_VALUE_LAST_PRICE", "value": {"value": "301.5"}}
            ]
        }]}));
        let v = r.instruments[0]
            .values
            .iter()
            .find(|v| v.kind.as_deref() == Some("INSTRUMENT_VALUE_LAST_PRICE"))
            .and_then(|v| dec(&v.value));
        assert_eq!(v, Some(301.5));
    }

    #[test]
    fn portfolio_skips_currency_rows_and_derives_price() {
        let p = to_portfolio(
            parse(json!({
                "totalAmountPortfolio": {"currency": "rub", "value": "13000"},
                "positions": [
                    {"ticker": "SBER", "classCode": "TQBR",
                     "quantity": {"value": "10"},
                     "averagePositionPrice": {"currency": "rub", "value": "300"},
                     "expectedYield": {"value": "50"}},
                    {"ticker": "RUB000UTSTOM", "classCode": "CETS",
                     "quantity": {"value": "10000"},
                     "averagePositionPrice": {"currency": "rub", "value": "1"}}
                ]
            })),
            10_000.0,
            "A1",
        );
        assert_eq!(p.positions.len(), 1);
        let s = &p.positions[0];
        assert_eq!(s.instrument, "SBER");
        assert_eq!(s.quantity, 10);
        assert_eq!(s.current_price, 305.0);
        assert_eq!(s.pnl, 50.0);
        assert_eq!(p.available_balance, 10_000.0);
        assert_eq!(p.total_value, 13_000.0);
    }

    #[test]
    fn rub_cash_ignores_other_currencies() {
        let r: PositionsResp = parse(json!({"money": [
            {"currency": "rub", "value": "1500.5"},
            {"currency": "usd", "value": "99"}
        ]}));
        assert_eq!(rub(&r.money), 1500.5);
    }

    #[test]
    fn order_state_maps_status_and_fills() {
        let st: OrderState = parse(json!({
            "orderId": "o-1", "direction": "ORDER_DIRECTION_BUY",
            "executionReportStatus": "EXECUTION_REPORT_STATUS_PARTIALLYFILL",
            "lotsRequested": "3", "lotsExecuted": "1",
            "initialSecurityPrice": {"currency": "rub", "value": "300"}
        }));
        assert_eq!(
            map_status(st.execution_report_status.as_deref()),
            OrderStatus::PartiallyFilled
        );
        assert_eq!(int(&st.lots_executed), 1);
        assert_eq!(dec(&st.initial_security_price), Some(300.0));
        assert_eq!(
            map_status(Some("EXECUTION_REPORT_STATUS_FILL")),
            OrderStatus::Filled
        );
        assert_eq!(map_status(None), OrderStatus::Pending);
    }

    #[test]
    fn quotation_is_decimal_string() {
        assert_eq!(quotation(300.15), json!({"value": "300.15"}));
    }
}

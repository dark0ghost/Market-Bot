//! Finam broker over the official Finam MCP server (`FinamWeb/finam-mcp`).
//!
//! The MCP tools wrap the same Trade API as [`super::finam::FinamBroker`], and their
//! output schemas match the REST DTOs, so the response parsing is shared with it.
//! Tool names carry the server namespace prefix (`market_data_get_bars`, ...).

use std::sync::Arc;

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::Utc;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::finam::{
    FinamAccountResponse, FinamBarsResponse, FinamLastQuoteResponse, FinamOrderBookResponse,
    account_to_portfolio, bars_to_candles, ensure_symbol, figi_to_symbol, map_order_status,
    quote_price, rows_to_book, timeframe,
};
use crate::core::*;
use crate::mcp::client::McpClient;

/// MCP `OrderState`: Decimals are plain strings here, unlike the REST `{value}` form.
#[derive(Deserialize)]
struct McpOrderState {
    order_id: String,
    status: Option<String>,
    order: McpOrder,
}

#[derive(Deserialize)]
struct McpOrder {
    symbol: String,
    quantity: Option<String>,
    side: Option<String>,
    limit_price: Option<String>,
    client_order_id: Option<String>,
}

#[derive(Deserialize)]
struct McpOrdersResponse {
    #[serde(default)]
    orders: Vec<McpOrderState>,
}

pub struct FinamMcpBroker {
    client: Arc<McpClient>,
    account_id: String,
}

impl FinamMcpBroker {
    pub fn new(client: Arc<McpClient>, account_id: String) -> Self {
        Self { client, account_id }
    }

    async fn call<T: DeserializeOwned>(&self, tool: &str, args: Value) -> Result<T> {
        let v = self.client.call_tool(tool, args).await?;
        serde_json::from_value(v).map_err(|e| anyhow!("{tool}: unexpected payload: {e}"))
    }

    async fn place(&self, order: Value) -> Result<McpOrderState> {
        self.call("order_place_order", json!({ "order": order }))
            .await
    }
}

fn side(action: &OrderAction) -> &'static str {
    match action {
        OrderAction::Buy => "SIDE_BUY",
        OrderAction::Sell => "SIDE_SELL",
    }
}

fn num(s: &Option<String>) -> Option<f64> {
    s.as_deref()?.parse().ok()
}

fn to_response(st: McpOrderState, message: &str) -> Option<OrderResponse> {
    let action = match st.order.side.as_deref() {
        Some("SIDE_BUY") => OrderAction::Buy,
        Some("SIDE_SELL") => OrderAction::Sell,
        other => {
            log::warn!(
                "Finam MCP order {} has unknown side {:?} - skipped",
                st.order_id,
                other
            );
            return None;
        }
    };
    Some(OrderResponse {
        commission: 0.0,
        order_id: st.order_id,
        client_order_id: st.order.client_order_id,
        // Bare ticker, same key as positions and every other broker.
        instrument: bare_ticker(&st.order.symbol).to_string(),
        action,
        quantity: num(&st.order.quantity).unwrap_or(0.0) as i32,
        // ponytail: MCP OrderState carries no executed qty; fill tracking needs order_get_order polling.
        filled_quantity: 0,
        price: num(&st.order.limit_price),
        avg_fill_price: None,
        status: map_order_status(st.status.as_deref()),
        created_at: Utc::now(),
        message: message.to_string(),
    })
}

/// Stop-limit body: stop_condition mandatory, client_order_id ≤ 20 chars.
fn stop_order(request: &StopOrderRequest) -> Value {
    // A stop that closes a long sells below the market → LAST_DOWN; a short's buys above → LAST_UP.
    let stop_condition = match request.action {
        OrderAction::Sell => "STOP_CONDITION_LAST_DOWN",
        OrderAction::Buy => "STOP_CONDITION_LAST_UP",
    };
    let (order_type, limit_price) = match request.price {
        Some(p) => ("ORDER_TYPE_STOP_LIMIT", json!(p)),
        None => ("ORDER_TYPE_STOP", Value::Null),
    };
    json!({
        "symbol": ensure_symbol(&figi_to_symbol(&request.instrument)),
        "quantity": request.quantity,
        "side": side(&request.action),
        "type": order_type,
        "time_in_force": "TIME_IN_FORCE_GOOD_TILL_CANCEL",
        "limit_price": limit_price,
        "stop_price": request.stop_price,
        "stop_condition": stop_condition,
        "client_order_id": uuid::Uuid::new_v4().simple().to_string()[..20].to_string(),
    })
}

#[async_trait]
impl Broker for FinamMcpBroker {
    fn name(&self) -> &str {
        "finam_mcp"
    }

    fn broker_kind(&self) -> BrokerKind {
        BrokerKind::Other("finam_mcp".to_string())
    }

    async fn candles(
        &self,
        instrument: &str,
        interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<Candle>> {
        let end = Utc::now();
        let start = end - chrono::Duration::days(days as i64);
        let resp: FinamBarsResponse = self
            .call(
                "market_data_get_bars",
                json!({
                    "symbol": ensure_symbol(&figi_to_symbol(instrument)),
                    "start_time": start.to_rfc3339(),
                    "end_time": end.to_rfc3339(),
                    "timeframe": timeframe(interval),
                }),
            )
            .await?;
        bars_to_candles(resp, instrument)
    }

    async fn last_price(&self, instrument: &str) -> Result<f64> {
        let resp: FinamLastQuoteResponse = self
            .call(
                "market_data_get_last_quote",
                json!({ "symbol": ensure_symbol(&figi_to_symbol(instrument)) }),
            )
            .await?;
        quote_price(&resp, instrument)
    }

    async fn order_book(&self, instrument: &str, _depth: u32) -> Result<OrderBook> {
        let resp: FinamOrderBookResponse = self
            .call(
                "market_data_get_order_book",
                json!({ "symbol": ensure_symbol(&figi_to_symbol(instrument)) }),
            )
            .await?;
        Ok(rows_to_book(resp, instrument))
    }

    async fn place_order(&self, request: OrderRequest) -> Result<OrderResponse> {
        let order_type = match request.order_type {
            OrderType::Limit => "ORDER_TYPE_LIMIT",
            OrderType::Market => "ORDER_TYPE_MARKET",
            // Stop execution is carried by `place_stop_order` (stop_condition
            // in a separate tool call), not by a plain order.
            OrderType::Stop | OrderType::StopLimit => {
                return Err(anyhow::anyhow!(
                    "OrderType::{:?} is not a plain order: use place_stop_order",
                    request.order_type
                ));
            }
        };
        let st = self
            .place(json!({
                "symbol": ensure_symbol(&figi_to_symbol(&request.instrument)),
                "quantity": request.quantity,
                "side": side(&request.action),
                "type": order_type,
                "time_in_force": "TIME_IN_FORCE_DAY",
                "limit_price": request.price,
                "client_order_id": request.client_order_id,
            }))
            .await?;
        Ok(OrderResponse {
            commission: 0.0,
            order_id: st.order_id,
            client_order_id: request.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: request.price,
            avg_fill_price: None,
            status: map_order_status(st.status.as_deref()),
            created_at: Utc::now(),
            message: "Placed via Finam MCP".to_string(),
        })
    }

    async fn place_stop_order(&self, request: StopOrderRequest) -> Result<OrderResponse> {
        let st = self.place(stop_order(&request)).await?;
        Ok(OrderResponse {
            commission: 0.0,
            order_id: st.order_id,
            client_order_id: st.order.client_order_id,
            instrument: request.instrument,
            action: request.action,
            quantity: request.quantity,
            filled_quantity: 0,
            price: request.price,
            avg_fill_price: None,
            status: map_order_status(st.status.as_deref()),
            created_at: Utc::now(),
            message: format!("Stop {:?} placed via Finam MCP", request.kind),
        })
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        let _: McpOrderState = self
            .call("order_cancel_order", json!({ "order_id": order_id }))
            .await?;
        Ok(())
    }

    async fn get_orders(&self, instrument: Option<&str>) -> Result<Vec<OrderResponse>> {
        let resp: McpOrdersResponse = self.call("order_get_orders", json!({})).await?;
        Ok(resp
            .orders
            .into_iter()
            .filter_map(|st| to_response(st, "Fetched from Finam MCP"))
            .filter(|o| {
                instrument.is_none_or(|i| o.instrument.eq_ignore_ascii_case(bare_ticker(i)))
            })
            .collect())
    }

    /// Direct lookup: unlike scanning `get_orders`, a filled order is not reported as Cancelled.
    async fn get_order_status(&self, order_id: &str) -> Result<OrderStatus> {
        let st: McpOrderState = self
            .call("order_get_order", json!({ "order_id": order_id }))
            .await?;
        Ok(map_order_status(st.status.as_deref()))
    }

    async fn portfolio(&self) -> Result<PortfolioView> {
        let resp: FinamAccountResponse = self.call("account_get_account_info", json!({})).await?;
        Ok(account_to_portfolio(resp, &self.account_id))
    }

    async fn balance(&self) -> Result<f64> {
        Ok(self.portfolio().await?.available_balance)
    }

    fn account_id(&self) -> &str {
        &self.account_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn order_state_parses_mcp_string_decimals() {
        // MCP OrderState (finam-mcp src/tradeapi/order/models.py): Decimal → JSON string.
        let v = json!({
            "order_id": "77",
            "exec_id": null,
            "status": "ORDER_STATUS_NEW",
            "order": {
                "symbol": "SBER@MISX",
                "quantity": "10",
                "side": "SIDE_SELL",
                "type": "ORDER_TYPE_LIMIT",
                "time_in_force": "TIME_IN_FORCE_DAY",
                "limit_price": "250.5",
                "stop_price": null,
                "stop_condition": "STOP_CONDITION_UNSPECIFIED",
                "client_order_id": "abc"
            },
            "transact_at": "2026-10-10T07:00:00Z"
        });
        let st: McpOrderState = serde_json::from_value(v).unwrap();
        let r = to_response(st, "t").unwrap();
        assert_eq!(r.order_id, "77");
        assert_eq!(r.instrument, "SBER");
        assert_eq!(r.action, OrderAction::Sell);
        assert_eq!(r.quantity, 10);
        assert_eq!(r.price, Some(250.5));
        assert_eq!(r.status, OrderStatus::New);
    }

    #[test]
    fn unknown_side_is_skipped() {
        let st: McpOrderState = serde_json::from_value(json!({
            "order_id": "1", "status": "ORDER_STATUS_NEW",
            "order": {"symbol": "SBER@MISX", "side": "SIDE_UNSPECIFIED"}
        }))
        .unwrap();
        assert!(to_response(st, "t").is_none());
    }

    #[test]
    fn account_info_payload_maps_to_portfolio() {
        // Shape from account_get_account_info outputSchema.
        let v = json!({
            "account_id": "A1", "type": "UNION", "status": "ACCOUNT_ACTIVE",
            "positions": [{
                "symbol": "GAZP@MISX",
                "quantity": {"value": "5"},
                "average_price": {"value": "100"},
                "current_price": {"value": "110"},
                "daily_pnl": {"value": "0"},
                "unrealized_pnl": {"value": "50"}
            }],
            "cash": [{"currency_code": "RUB", "units": "1000", "nanos": 0}],
            "equity": {"value": "1550"}
        });
        let resp: FinamAccountResponse = serde_json::from_value(v).unwrap();
        let p = account_to_portfolio(resp, "A1");
        assert_eq!(p.total_balance, 1000.0);
        assert_eq!(p.available_balance, 1000.0);
        assert_eq!(p.positions[0].instrument, "GAZP");
        assert_eq!(p.positions[0].pnl, 50.0);
        assert_eq!(p.total_value, 1550.0);
    }

    #[test]
    fn stop_order_body_matches_tool_schema() {
        let body = stop_order(&StopOrderRequest {
            instrument: "SBER".into(),
            action: OrderAction::Sell,
            kind: StopOrderKind::StopLoss,
            quantity: 3,
            stop_price: 240.0,
            price: None,
            account_id: "A1".into(),
            client_order_id: None,
        });
        assert_eq!(body["symbol"], "SBER@MISX");
        assert_eq!(body["type"], "ORDER_TYPE_STOP");
        assert_eq!(body["stop_condition"], "STOP_CONDITION_LAST_DOWN");
        assert!(body["client_order_id"].as_str().unwrap().len() <= 20);

        let limit = stop_order(&StopOrderRequest {
            instrument: "GAZP@MISX".into(),
            action: OrderAction::Buy,
            kind: StopOrderKind::TakeProfit,
            quantity: 1,
            stop_price: 200.0,
            price: Some(201.0),
            account_id: "A1".into(),
            client_order_id: None,
        });
        assert_eq!(limit["type"], "ORDER_TYPE_STOP_LIMIT");
        assert_eq!(limit["stop_condition"], "STOP_CONDITION_LAST_UP");
        assert_eq!(limit["limit_price"], 201.0);
    }
}

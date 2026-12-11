//! Live checks against the official T-Invest MCP (hosted, streamable HTTP).
//! Run: T_INVEST_TOKEN=... cargo test -p trader-bot --test t_invest_mcp_live -- --ignored --nocapture
//! Optional T_INVEST_MCP_URL (default: sandbox). Read-only: no orders are placed.

use std::sync::Arc;

use trader_bot::broker::TInvestMcpBroker;
use trader_bot::broker::t_invest_mcp::SANDBOX_URL;
use trader_bot::core::{
    Broker, CandleInterval, OrderAction, OrderRequest, OrderStatus, OrderType, StopOrderKind,
    StopOrderRequest,
};
use trader_bot::mcp::client::{McpClient, McpTransport};

async fn client() -> McpClient {
    let token = std::env::var("T_INVEST_TOKEN").expect("T_INVEST_TOKEN");
    let endpoint = std::env::var("T_INVEST_MCP_URL").unwrap_or_else(|_| SANDBOX_URL.into());
    McpClient::connect(McpTransport::Http {
        endpoint,
        auth_header: token,
    })
    .await
    .expect("connect")
}

/// Dumps the tool catalog (the adapter is built from it).
#[tokio::test]
#[ignore]
async fn t_invest_mcp_dump_tools() {
    let client = client().await;
    let tools = client.list_tools().await.expect("tools/list");
    let path = std::env::temp_dir().join("t_invest_mcp_tools.json");
    std::fs::write(&path, serde_json::to_string_pretty(&tools).unwrap()).unwrap();
    println!(
        "{} tools from {} -> {}",
        tools.len(),
        client.server_name(),
        path.display()
    );
    assert!(!tools.is_empty());
}

/// Read-only broker smoke test: account, quote, candles, book, portfolio.
/// If the sandbox token has no account yet, one is opened and funded with 100k RUB
/// (virtual money; sandbox endpoint only).
#[tokio::test]
#[ignore]
async fn t_invest_mcp_broker_read_only() {
    let sandbox = std::env::var("T_INVEST_MCP_URL").is_err();
    let broker =
        TInvestMcpBroker::new(Arc::new(client().await), None, sandbox.then_some(100_000.0))
            .await
            .expect("account");
    println!("account: {}", broker.account_id());

    let price = broker.last_price("SBER").await.expect("last_price");
    println!("SBER last: {price}");
    assert!(price > 0.0);

    let candles = broker
        .candles("SBER", CandleInterval::Day1, 10)
        .await
        .expect("candles");
    println!("candles: {}", candles.len());
    assert!(!candles.is_empty());

    let book = broker.order_book("SBER", 5).await.expect("order_book");
    println!("book: {} bids / {} asks", book.bids.len(), book.asks.len());

    let p = broker.portfolio().await.expect("portfolio");
    println!(
        "portfolio: cash={} total={} positions={}",
        p.available_balance,
        p.total_value,
        p.positions.len()
    );
}

/// Sandbox-only order round trip: a limit buy far below the market (won't fill),
/// its status, then cancel. Refuses to run against any other endpoint.
#[tokio::test]
#[ignore]
async fn t_invest_mcp_sandbox_order_round_trip() {
    assert!(
        std::env::var("T_INVEST_MCP_URL").is_err(),
        "order test runs against the sandbox endpoint only"
    );
    let broker = TInvestMcpBroker::new(Arc::new(client().await), None, Some(100_000.0))
        .await
        .expect("account");
    let price = broker.last_price("SBER").await.expect("last_price");
    let order = broker
        .place_order(OrderRequest {
            instrument: "SBER".into(),
            action: OrderAction::Buy,
            order_type: OrderType::Limit,
            quantity: 10,
            // 3% below last: inside the exchange price band, unlikely to fill.
            price: Some((price * 0.97).floor()),
            account_id: broker.account_id().to_string(),
            client_order_id: None,
        })
        .await
        .expect("place_order");
    println!("placed {} status={:?}", order.order_id, order.status);

    let status = broker
        .get_order_status(&order.order_id)
        .await
        .expect("status");
    println!("status: {status:?}");
    let open = broker.get_orders(None).await.expect("get_orders");
    println!("open orders: {}", open.len());
    assert!(open.iter().any(|o| o.order_id == order.order_id));

    broker.cancel_order(&order.order_id).await.expect("cancel");
    let after = broker
        .get_order_status(&order.order_id)
        .await
        .expect("status");
    println!("after cancel: {after:?}");
    assert_eq!(after, OrderStatus::Cancelled);
}

/// Sandbox-only stop-loss round trip through the adapter: buy 1 lot so a sell
/// stop has shares to protect, place a stop-loss 5% below last, confirm the
/// broker lists it, cancel it via `cancel_order` (the path `close_position`
/// uses), confirm it is gone, then sell the lot back.
#[tokio::test]
#[ignore]
async fn t_invest_mcp_sandbox_stop_loss_round_trip() {
    assert!(
        std::env::var("T_INVEST_MCP_URL").is_err(),
        "order test runs against the sandbox endpoint only"
    );
    let broker = TInvestMcpBroker::new(Arc::new(client().await), None, Some(100_000.0))
        .await
        .expect("account");
    let aid = broker.account_id().to_string();
    let market = |action| OrderRequest {
        instrument: "SBER".into(),
        action,
        order_type: OrderType::Market,
        quantity: 10,
        price: None,
        account_id: aid.clone(),
        client_order_id: None,
    };

    let buy = broker
        .place_order(market(OrderAction::Buy))
        .await
        .expect("buy 1 lot");
    println!("bought {} status={:?}", buy.order_id, buy.status);

    let price = broker.last_price("SBER").await.expect("last_price");
    let stop = broker
        .place_stop_order(StopOrderRequest {
            instrument: "SBER".into(),
            action: OrderAction::Sell,
            kind: StopOrderKind::StopLoss,
            quantity: 10,
            stop_price: price * 0.95,
            price: None,
            account_id: aid.clone(),
            client_order_id: None,
        })
        .await;
    // Undo the buy whatever the stop did, so reruns start flat.
    let stop = match stop {
        Ok(s) => s,
        Err(e) => {
            let _ = broker.place_order(market(OrderAction::Sell)).await;
            panic!("place_stop_order: {e}");
        }
    };
    println!(
        "stop {} status={:?} @ {:.2}",
        stop.order_id,
        stop.status,
        price * 0.95
    );
    assert!(!stop.order_id.is_empty());

    let listed = broker.stop_order_ids().await.expect("stop orders");
    println!("active stops: {listed:?}");
    assert!(listed.contains(&stop.order_id), "stop not listed as active");

    broker
        .cancel_order(&stop.order_id)
        .await
        .expect("cancel stop");
    let after = broker.stop_order_ids().await.expect("stop orders");
    println!("active stops after cancel: {after:?}");
    assert!(
        !after.contains(&stop.order_id),
        "stop still active after cancel"
    );

    broker
        .place_order(market(OrderAction::Sell))
        .await
        .expect("sell back");
}

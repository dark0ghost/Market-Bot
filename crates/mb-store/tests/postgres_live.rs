//! Live check against a real Postgres (plan 09, stage C): the embedded
//! migrations and every SQL path of [`PostgresStore`] run against the actual
//! server, which the in-memory tests cannot cover.
//!
//! Run (the compose service works as-is):
//!     DATABASE_URL=postgres://market_bot:market_bot@127.0.0.1:5432/market_bot \
//!         cargo test -p mb-store --test postgres_live -- --ignored

use mb_store::{
    NewCalibrationOutcome, NewDecision, NewEquitySnapshot, NewFill, NewNewsItem, NewOrder,
    NewSentimentScore, PostgresStore, Store, label_outcomes,
};
use serde_json::json;

/// A suffix that keeps reruns of the live test independent: the database
/// keeps its rows, so every run works on its own keys.
fn run_id() -> String {
    format!(
        "t{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

#[tokio::test]
#[ignore = "requires Postgres at DATABASE_URL"]
async fn migrations_run_and_runtime_state_survives_a_new_connection() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let id = run_id();
    // Connect applies the embedded migrations; a second connect on the same
    // database is the restart path and must be a no-op on the schema.
    let first = PostgresStore::connect(&url).await.unwrap();
    let key = format!("positions-{id}");
    first
        .save_state(&id, &key, &json!({"open": [{"ticker": "SBER", "qty": 10}]}))
        .await
        .unwrap();
    assert!(
        first.load_state(&id, "absent").await.unwrap().is_none(),
        "missing key is None, not an error"
    );

    // A fresh instance = a restarted process: same row comes back.
    let second = PostgresStore::connect(&url).await.unwrap();
    let state = second.load_state(&id, &key).await.unwrap().unwrap();
    assert_eq!(state["open"][0]["ticker"], "SBER");

    // The restart anchor is overwritten whole, like the stage-A file did.
    second
        .save_state(&id, &key, &json!({"open": []}))
        .await
        .unwrap();
    assert_eq!(
        second.load_state(&id, &key).await.unwrap().unwrap(),
        json!({"open": []})
    );
}

#[tokio::test]
#[ignore = "requires Postgres at DATABASE_URL"]
async fn journal_roundtrip_news_dedup_and_label_export() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let store = PostgresStore::connect(&url).await.unwrap();
    let id = run_id();
    let now = chrono::Utc::now();

    // Raw news: the same GUID for a second ticker must stay one row with both
    // tickers in the array — this is the ON CONFLICT array-merge SQL.
    let item = NewNewsItem {
        guid: format!("guid-{id}"),
        source: "rss:live".into(),
        title: "Sber reports profit".into(),
        content: "body".into(),
        url: String::new(),
        published_at: None,
        first_seen_at: now,
        ticker: "SBER".into(),
    };
    let news_id = store.save_news_item(&item).await.unwrap();
    let again = store
        .save_news_item(&NewNewsItem {
            ticker: "GAZP".into(),
            ..item
        })
        .await
        .unwrap();
    assert_eq!(news_id, again, "same GUID is one row");
    let tickers: Vec<String> = store
        .news_items_for_ticker("GAZP")
        .await
        .unwrap()
        .into_iter()
        .filter(|n| n.guid == format!("guid-{id}"))
        .flat_map(|n| n.tickers)
        .collect();
    assert_eq!(
        tickers,
        vec!["GAZP".to_string(), "SBER".to_string()],
        "canonical sorted order"
    );

    // Sentiment with the model identity; the unique upsert overwrites.
    let sentiment = NewSentimentScore {
        news_item_id: news_id,
        ticker: "SBER".into(),
        model: "finbert-onnx".into(),
        model_version: env!("CARGO_PKG_VERSION").into(),
        label: "Positive".into(),
        score: 0.9,
        created_at: now,
    };
    store.save_sentiment(&sentiment).await.unwrap();
    store.save_sentiment(&sentiment).await.unwrap();

    // Decision, order + fill, equity, calibration — the journal the dashboard
    // and the calibration hydrate read back.
    store
        .save_decision(&NewDecision {
            account_id: id.clone(),
            ticker: "SBER".into(),
            action: "Buy".into(),
            confidence: 0.8,
            provider: "rule".into(),
            payload: json!({"path": "rule"}),
            created_at: now,
        })
        .await
        .unwrap();
    let order_id = store
        .save_order(&NewOrder {
            account_id: id.clone(),
            ticker: "SBER".into(),
            side: "Buy".into(),
            order_type: "Limit".into(),
            qty: 10,
            price: Some(100.0),
            status: "Filled".into(),
            client_order_id: None,
            broker_order_id: Some(format!("b-{id}")),
            created_at: now,
        })
        .await
        .unwrap();
    store
        .save_fill(&NewFill {
            order_id,
            qty: 10,
            price: 100.0,
            ts: now,
        })
        .await
        .unwrap();
    let orders = store.recent_orders(50).await.unwrap();
    let ours = orders
        .iter()
        .find(|o| o.broker_order_id.as_deref() == Some(&format!("b-{id}")))
        .expect("journaled order is readable");
    assert_eq!(ours.status, "Filled");

    store
        .save_equity(&NewEquitySnapshot {
            account_id: id.clone(),
            total_value: 1000.0,
            ts: now,
        })
        .await
        .unwrap();
    assert_eq!(store.equity_curve(Some(&id), 10).await.unwrap().len(), 1);

    for (i, ticker) in ["SBER", "GAZP"].iter().enumerate() {
        store
            .save_calibration_outcome(&NewCalibrationOutcome {
                provider: "technical".into(),
                ticker: (*ticker).into(),
                predicted: "Buy".into(),
                confidence: 0.9,
                outcome: i % 2 == 0,
                pnl: Some(5.0),
                ts: now,
            })
            .await
            .unwrap();
    }
    let rows = store.calibration_outcomes(100).await.unwrap();
    let ours: Vec<_> = rows
        .iter()
        .filter(|r| r.ticker == "SBER" || r.ticker == "GAZP")
        .collect();
    assert_eq!(ours.len(), 2);
    // Oldest first: hydrate replays history in order.
    assert_eq!(ours[0].ticker, "SBER");
    assert_eq!(ours[1].ticker, "GAZP");

    // Signal snapshot and price samples back the replay/label pipeline.
    let snapshot = store
        .save_signal_snapshot("SBER", now, &json!({"ticker": "SBER"}))
        .await
        .unwrap();
    assert!(snapshot > 0);
    store.save_price_sample("SBER", 100.0, now).await.unwrap();
    assert_eq!(store.price_samples("SBER", None).await.unwrap().len(), 1);

    // An outcome label written through the store is picked up by the export
    // join; the periodic labeler adds nothing yet (the 1h horizon is not due).
    assert!(
        store
            .save_outcome_label(news_id, "SBER", "1h", 0.02, now)
            .await
            .unwrap()
    );
    assert_eq!(
        label_outcomes(&store, now + chrono::Duration::minutes(30))
            .await
            .unwrap(),
        0,
        "horizon not due yet"
    );

    let export = store.export_labels(100).await.unwrap();
    let ours = export
        .iter()
        .find(|r| r.news_item_id == news_id && r.ticker == "SBER")
        .expect("export joins news with sentiment and the label");
    assert_eq!(ours.llm_label.as_deref(), Some("Positive"));
    assert_eq!(ours.model.as_deref(), Some("finbert-onnx"));
    assert_eq!(ours.horizon, Some("1h".into()));
    assert_eq!(ours.forward_return, Some(0.02));
    assert!(
        export
            .iter()
            .any(|r| r.news_item_id == news_id && r.ticker == "GAZP"),
        "the second ticker of the same item exports too"
    );
}

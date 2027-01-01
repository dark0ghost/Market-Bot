pub mod feed;
pub mod routes;

use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::{Router, routing::get};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use feed::AnalysisFeed;
use mb_core::Broker;
use mb_decision::agent::DecisionMemory;
use mb_strategy::registry::StrategyRegistry;

/// Shared application state for the API.
pub struct AppState {
    pub brokers: Vec<Arc<dyn Broker>>,
    pub strategies: StrategyRegistry,
    /// Global trading pause flag. When `true`, the account loop skips ticks.
    pub trading_paused: Arc<AtomicBool>,
    pub started_at: std::time::Instant,
    /// Agent decision memories; `/api/decisions` merges their recent records.
    pub decisions: Vec<Arc<std::sync::RwLock<DecisionMemory>>>,
    /// Latest per-ticker analysis snapshots published by the account runner.
    pub analysis: Arc<AnalysisFeed>,
    /// Working mode ("sandbox" / "production") as configured.
    pub mode: String,
    /// Research pipeline counters (plan 08 observability); `None` when
    /// Perplexica is off, so the endpoint can say "disabled" instead of "zero".
    pub research_metrics: Option<Arc<mb_research::ResearchMetrics>>,
    /// Snapshots written by the slow pass, for the readiness probe; `None`
    /// when no account uses AI inputs.
    pub signals: Option<Arc<dyn mb_research::SignalStore>>,
    /// Maximum snapshot age the fast tick accepts; `/api/ready` fails when a
    /// stored snapshot is older than this.
    pub signal_max_age: std::time::Duration,
    /// Postgres store (plan 09, stage C): orders history and equity curve are
    /// served from here instead of live broker calls; `None` without a DB.
    pub store: Option<Arc<dyn mb_store::Store>>,
}

/// Start the embedded Web dashboard.
pub async fn start_dashboard(state: Arc<AppState>, host: &str, port: u16) -> anyhow::Result<()> {
    serve_dashboard(router(state), host, port).await
}

/// Dashboard router: routes plus the optional bearer-token middleware.
/// Shared by [`start_dashboard`] and HTTP-level tests.
pub fn router(state: Arc<AppState>) -> Router {
    let app = Router::new()
        .route("/", get(routes::dashboard::index))
        .route("/api/status", get(routes::dashboard::status))
        .route("/api/portfolio", get(routes::dashboard::portfolio))
        .route("/api/positions", get(routes::dashboard::positions))
        .route("/api/orders", get(routes::dashboard::orders))
        .route("/api/equity", get(routes::dashboard::equity))
        .route("/api/decisions", get(routes::dashboard::decisions))
        .route("/api/analysis", get(routes::dashboard::analysis))
        .route(
            "/api/research/metrics",
            get(routes::dashboard::research_metrics),
        )
        .route("/api/strategies", get(routes::dashboard::strategies_list))
        .route("/api/brokers", get(routes::dashboard::brokers_list))
        .route("/api/health", get(health))
        .route("/api/ready", get(ready))
        .route(
            "/api/trading/pause",
            axum::routing::post(routes::dashboard::pause_trading),
        )
        .route(
            "/api/trading/resume",
            axum::routing::post(routes::dashboard::resume_trading),
        )
        // Unknown paths answer JSON, not the plain-text axum default.
        .fallback(|| async {
            (
                StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({ "error": "not found" })),
            )
        })
        .with_state(state);

    // Optional bearer token for `/api/*`; unset = localhost-only trust model.
    let token: Option<Arc<str>> = std::env::var("DASHBOARD_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .map(Into::into);
    app.layer(axum::middleware::from_fn(
        move |req: Request, next: Next| {
            let token = token.clone();
            async move {
                match reject(
                    req.method(),
                    req.headers(),
                    req.uri().path(),
                    token.as_deref(),
                ) {
                    Some(code) => code.into_response(),
                    None => next.run(req).await,
                }
            }
        },
    ))
}

/// Bind and serve the dashboard router until the process stops.
async fn serve_dashboard(app: Router, host: &str, port: u16) -> anyhow::Result<()> {
    let addr = format!("{host}:{port}");
    let token_missing = std::env::var("DASHBOARD_TOKEN")
        .map(|t| t.is_empty())
        .unwrap_or(true);
    if token_missing && host != "127.0.0.1" && host != "localhost" {
        log::warn!("Dashboard on {addr} without DASHBOARD_TOKEN: API is open to the network");
    }
    log::info!("Dashboard starting on http://{addr}");

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

/// Health check endpoint.
async fn health() -> &'static str {
    "OK"
}

/// Readiness probe (plan 09, stage B): liveness says the process is up;
/// readiness says it can trade — every broker answers and every signal
/// snapshot the tick would read is within `signal_max_age`.
async fn ready(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
) -> (StatusCode, axum::Json<serde_json::Value>) {
    use std::time::Duration;

    for broker in &state.brokers {
        let probe = tokio::time::timeout(Duration::from_secs(2), broker.balance()).await;
        let failure = match probe {
            Ok(Ok(_)) => None,
            Ok(Err(e)) => Some(format!("broker {}: {e}", broker.name())),
            Err(_) => Some(format!("broker {}: timed out", broker.name())),
        };
        if let Some(reason) = failure {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(serde_json::json!({ "ready": false, "reason": reason })),
            );
        }
    }

    if let Some(store) = &state.signals {
        let ages = tokio::time::timeout(Duration::from_secs(2), store.ages(chrono::Utc::now()))
            .await
            .map_err(|_| "signal store: timed out".to_string())
            .and_then(|r| r.map_err(|e| format!("signal store: {e:#}")));
        match ages {
            Ok(ages) => {
                if let Some((ticker, age)) = ages
                    .into_iter()
                    .find(|(_, age)| *age > state.signal_max_age)
                {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        axum::Json(serde_json::json!({
                            "ready": false,
                            "reason": format!(
                                "signal snapshot for {ticker} is {}s old (max {}s)",
                                age.as_secs(),
                                state.signal_max_age.as_secs()
                            ),
                        })),
                    );
                }
            }
            Err(reason) => {
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    axum::Json(serde_json::json!({ "ready": false, "reason": reason })),
                );
            }
        }
    }

    (
        StatusCode::OK,
        axum::Json(serde_json::json!({ "ready": true })),
    )
}

/// Minimal liveness endpoint for probes when the full dashboard is off
/// (k8s liveness/readiness, compose healthchecks). Only `/api/health` and
/// `/health` are served — no state, no auth, no trading surface.
pub async fn start_health_server(
    host: &str,
    port: u16,
    metrics: Arc<mb_research::metrics::BotMetrics>,
) -> anyhow::Result<()> {
    let app = health_router(metrics);
    let listener = tokio::net::TcpListener::bind((host, port)).await?;
    log::info!("Health endpoint listening on {host}:{port}");
    axum::serve(listener, app).await?;
    Ok(())
}

/// `GET /metrics` — the bot telemetry of plan 09 stage D (tick duration,
/// provider latencies, decisions, last equity), no auth like `/api/health`:
/// aggregates only, no tickers and no account ids.
async fn metrics_snapshot(
    axum::extract::State(metrics): axum::extract::State<Arc<mb_research::metrics::BotMetrics>>,
) -> axum::Json<mb_research::metrics::BotMetricsSnapshot> {
    axum::Json(metrics.snapshot())
}

/// The no-auth probe surface: liveness plus the bot telemetry of plan 09
/// stage D. The router is a function so tests can query it without a socket.
pub fn health_router(metrics: Arc<mb_research::metrics::BotMetrics>) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/health", get(health))
        .route("/metrics", get(metrics_snapshot))
        .route("/api/metrics", get(metrics_snapshot))
        .with_state(metrics)
}

/// Status to answer instead of the handler, or `None` to let the request through.
fn reject(
    method: &Method,
    headers: &HeaderMap,
    path: &str,
    token: Option<&str>,
) -> Option<StatusCode> {
    let header = |name| {
        headers
            .get(name)
            .and_then(|v: &axum::http::HeaderValue| v.to_str().ok())
    };
    // CSRF: browsers always send Origin on cross-site POST; it must name this host.
    if method == Method::POST
        && let Some(origin) = header(header::ORIGIN)
        && origin.split_once("://").map(|(_, rest)| rest) != header(header::HOST)
    {
        return Some(StatusCode::FORBIDDEN);
    }
    if let Some(token) = token
        && path.starts_with("/api/")
        && path != "/api/health"
        && path != "/api/ready"
    {
        let given = header(header::AUTHORIZATION)
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        if !constant_time_eq(given.as_bytes(), token.as_bytes()) {
            return Some(StatusCode::UNAUTHORIZED);
        }
    }
    None
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Convenience accessor used by the account loop and the dashboard handlers.
pub fn is_paused(flag: &Arc<AtomicBool>) -> bool {
    flag.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use mb_research::SignalStore;
    use tower::ServiceExt;

    fn test_state(metrics: Option<Arc<mb_research::ResearchMetrics>>) -> Arc<AppState> {
        Arc::new(AppState {
            brokers: Vec::new(),
            strategies: StrategyRegistry::new(),
            trading_paused: Arc::new(AtomicBool::new(false)),
            started_at: std::time::Instant::now(),
            decisions: Vec::new(),
            analysis: AnalysisFeed::new(),
            mode: "sandbox".to_string(),
            research_metrics: metrics,
            signals: None,
            signal_max_age: std::time::Duration::from_secs(900),
            store: None,
        })
    }

    fn test_state_with_signals(
        signals: Arc<dyn mb_research::SignalStore>,
        signal_max_age: std::time::Duration,
    ) -> Arc<AppState> {
        let mut state = Arc::try_unwrap(test_state(None)).ok().expect("sole owner");
        state.signals = Some(signals);
        state.signal_max_age = signal_max_age;
        Arc::new(state)
    }

    /// GET with the token when the environment sets one, so the test does not
    /// depend on how the suite is launched.
    async fn get_json(app: Router, uri: &str) -> (StatusCode, serde_json::Value) {
        let mut request = Request::builder().uri(uri);
        if let Ok(token) = std::env::var("DASHBOARD_TOKEN")
            && !token.is_empty()
        {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
        let response = app
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .expect("router answers");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body");
        (status, serde_json::from_slice(&body).expect("JSON body"))
    }

    #[tokio::test]
    async fn research_metrics_endpoint_serves_counters() {
        let metrics = Arc::new(mb_research::ResearchMetrics::new());
        metrics.record_run("r1", "SBER", false);
        metrics.record_run("r2", "SBER", true);

        let (status, json) =
            get_json(router(test_state(Some(metrics))), "/api/research/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["enabled"], true);
        assert_eq!(json["runs"], 2);
        assert_eq!(json["empty"], 1);
        assert!((json["empty_share"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        assert!(json["empty_share_alert"].as_f64().unwrap() > 0.0);
    }

    #[tokio::test]
    async fn research_metrics_endpoint_reports_disabled() {
        let (status, json) = get_json(router(test_state(None)), "/api/research/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["enabled"], false);
        assert_eq!(json["runs"], 0);
        assert_eq!(json["refresh_failures"], 0);
    }

    #[tokio::test]
    async fn readiness_is_ok_with_no_brokers_and_no_signals() {
        let (status, json) = get_json(router(test_state(None)), "/api/ready").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["ready"], true);
    }

    #[tokio::test]
    async fn readiness_fails_on_a_stale_signal_snapshot() {
        let store = Arc::new(mb_research::MemorySignalStore::new());
        store
            .save(&mb_research::SignalSnapshot {
                ticker: "SBER".to_string(),
                computed_at: chrono::Utc::now() - chrono::Duration::hours(1),
                news: None,
                fundamentals: None,
                research: None,
            })
            .await
            .unwrap();
        let state = test_state_with_signals(store, std::time::Duration::from_secs(300));
        let (status, json) = get_json(router(state), "/api/ready").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(json["ready"], false);
        assert!(json["reason"].as_str().unwrap().contains("SBER"), "{json}");
    }

    #[tokio::test]
    async fn readiness_accepts_a_fresh_signal_snapshot() {
        let store = Arc::new(mb_research::MemorySignalStore::new());
        store
            .save(&mb_research::SignalSnapshot {
                ticker: "SBER".to_string(),
                computed_at: chrono::Utc::now(),
                news: None,
                fundamentals: None,
                research: None,
            })
            .await
            .unwrap();
        let state = test_state_with_signals(store, std::time::Duration::from_secs(300));
        let (status, json) = get_json(router(state), "/api/ready").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json["ready"], true);
    }

    fn headers(pairs: &[(header::HeaderName, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(k.clone(), v.parse().unwrap());
        }
        h
    }

    #[test]
    fn reject_checks_origin_and_token() {
        let host = (header::HOST, "127.0.0.1:8080");
        let same = headers(&[host.clone(), (header::ORIGIN, "http://127.0.0.1:8080")]);
        let cross = headers(&[host.clone(), (header::ORIGIN, "http://evil.example")]);
        let p = "/api/trading/pause";

        assert_eq!(reject(&Method::POST, &same, p, None), None);
        assert_eq!(
            reject(&Method::POST, &cross, p, None),
            Some(StatusCode::FORBIDDEN)
        );
        // curl / scripts send no Origin.
        assert_eq!(
            reject(
                &Method::POST,
                &headers(std::slice::from_ref(&host)),
                p,
                None
            ),
            None
        );

        let ok = headers(&[host.clone(), (header::AUTHORIZATION, "Bearer s3cret")]);
        let bad = headers(&[host.clone(), (header::AUTHORIZATION, "Bearer nope")]);
        assert_eq!(
            reject(&Method::GET, &ok, "/api/status", Some("s3cret")),
            None
        );
        assert_eq!(
            reject(&Method::GET, &bad, "/api/status", Some("s3cret")),
            Some(StatusCode::UNAUTHORIZED)
        );
        assert_eq!(
            reject(&Method::GET, &bad, "/api/health", Some("s3cret")),
            None
        );
        assert_eq!(reject(&Method::GET, &bad, "/", Some("s3cret")), None);
    }
}

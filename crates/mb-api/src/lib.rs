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
}

/// Start the embedded Web dashboard.
pub async fn start_dashboard(state: Arc<AppState>, host: &str, port: u16) -> anyhow::Result<()> {
    let app = Router::new()
        .route("/", get(routes::dashboard::index))
        .route("/api/status", get(routes::dashboard::status))
        .route("/api/portfolio", get(routes::dashboard::portfolio))
        .route("/api/positions", get(routes::dashboard::positions))
        .route("/api/orders", get(routes::dashboard::orders))
        .route("/api/decisions", get(routes::dashboard::decisions))
        .route("/api/analysis", get(routes::dashboard::analysis))
        .route("/api/strategies", get(routes::dashboard::strategies_list))
        .route("/api/brokers", get(routes::dashboard::brokers_list))
        .route("/api/health", get(health))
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
    if token.is_none() && host != "127.0.0.1" && host != "localhost" {
        log::warn!(
            "Dashboard on {} without DASHBOARD_TOKEN: API is open to the network",
            host
        );
    }
    let app = app.layer(axum::middleware::from_fn(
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
    ));

    let addr = format!("{}:{}", host, port);
    log::info!("Dashboard starting on http://{}", addr);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    axum::serve(listener, app).await?;

    Ok(())
}

/// Health check endpoint.
async fn health() -> &'static str {
    "OK"
}

/// Minimal liveness endpoint for probes when the full dashboard is off
/// (k8s liveness/readiness, compose healthchecks). Only `/api/health` and
/// `/health` are served — no state, no auth, no trading surface.
pub async fn start_health_server(host: &str, port: u16) -> anyhow::Result<()> {
    let app = Router::new()
        .route("/api/health", get(health))
        .route("/health", get(health));
    let listener = tokio::net::TcpListener::bind((host, port)).await?;
    log::info!("Health endpoint listening on {host}:{port}");
    axum::serve(listener, app).await?;
    Ok(())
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

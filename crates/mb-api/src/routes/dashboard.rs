use axum::{
    Json,
    extract::{Query, State},
};
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::{AppState, feed::AnalysisSnapshot, is_paused};
use mb_core::{OrderAction, OrderResponse, OrderStatus, PortfolioView};
use mb_decision::agent::DecisionRecord;

#[derive(Serialize)]
pub struct StatusResponse {
    status: String,
    version: String,
    uptime_secs: u64,
    brokers_count: usize,
    strategies_count: usize,
    trading_paused: bool,
    /// Working mode ("sandbox" / "production") from the config.
    mode: String,
    /// Connected brokers with kind and account (spec: connected broker).
    brokers: Vec<BrokerInfo>,
    /// Registered strategies (spec: active strategy).
    strategies: Vec<String>,
}

#[derive(Serialize)]
pub struct BrokerInfo {
    name: String,
    kind: String,
    account_id: String,
}

/// Interactive dashboard page — a small self-contained HTML app that polls the
/// JSON endpoints via `fetch` and renders status, portfolio, strategies and
/// brokers. No external assets; inline CSS/JS only.
pub async fn index() -> axum::response::Html<&'static str> {
    axum::response::Html(DASHBOARD_HTML)
}

const DASHBOARD_HTML: &str = r#"<!DOCTYPE html>
<html lang="ru">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Market Bot Dashboard</title>
<style>
  :root { color-scheme: dark; }
  * { box-sizing: border-box; }
  body { font-family: -apple-system, system-ui, sans-serif; background:#0f1420; color:#e6edf3; margin:0; padding:24px; }
  h1 { font-size:22px; margin:0 0 4px; }
  .sub { color:#8b949e; font-size:13px; margin-bottom:20px; }
  .cards { display:grid; grid-template-columns:repeat(auto-fit,minmax(200px,1fr)); gap:12px; margin-bottom:20px; }
  .card { background:#161c2b; border:1px solid #2a3350; border-radius:10px; padding:14px 16px; }
  .card .label { color:#8b949e; font-size:12px; text-transform:uppercase; letter-spacing:.05em; }
  .card .value { font-size:20px; font-weight:600; margin-top:4px; }
  .card .value.ok { color:#3fb950; }
  .card .value.warn { color:#d29922; }
  h2 { font-size:15px; margin:18px 0 8px; color:#c9d1d9; }
  table { width:100%; border-collapse:collapse; font-size:13px; background:#161c2b; border-radius:10px; overflow:hidden; }
  th,td { text-align:left; padding:8px 12px; border-bottom:1px solid #2a3350; }
  th { color:#8b949e; font-weight:600; background:#1b2335; }
  tr:last-child td { border-bottom:none; }
  .btn { background:#238636; color:#fff; border:none; border-radius:6px; padding:8px 14px; font-size:13px; cursor:pointer; margin-right:8px; }
  .btn.danger { background:#8b1e1e; }
  .btn:disabled { opacity:.5; cursor:not-allowed; }
  .tag { display:inline-block; padding:2px 8px; border-radius:10px; font-size:11px; }
  .tag.on { background:#1a3a26; color:#3fb950; }
  .tag.off { background:#3a1f1f; color:#f85149; }
  pre { white-space:pre-wrap; word-break:break-word; }
</style>
</head>
<body>
  <h1>Market Bot Dashboard</h1>
  <div class="sub">version <span id="version">-</span> &middot; <span id="uptime">-</span> &middot; mode <span id="mode">-</span></div>

  <div class="cards">
    <div class="card"><div class="label">Brokers</div><div class="value" id="brokers-count">-</div></div>
    <div class="card"><div class="label">Strategies</div><div class="value" id="strategies-count">-</div></div>
    <div class="card"><div class="label">Trading</div><div class="value" id="trading-state">-</div></div>
    <div class="card"><div class="label">Total value</div><div class="value" id="total-value">-</div></div>
    <div class="card"><div class="label">Total PnL</div><div class="value" id="total-pnl">-</div></div>
    <div class="card"><div class="label">Research runs</div><div class="value" id="research-runs">-</div></div>
    <div class="card"><div class="label">Empty reports</div><div class="value" id="research-empty">-</div></div>
    <div class="card"><div class="label">Refresh failures</div><div class="value" id="research-refresh">-</div></div>
  </div>
  <div class="sub" id="unavailable"></div>

  <div>
    <button class="btn" id="btn-pause">Pause trading</button>
    <button class="btn" id="btn-resume">Resume trading</button>
  </div>

  <h2>Brokers</h2>
  <table><thead><tr><th>Name</th><th>Kind</th><th>Account</th></tr></thead><tbody id="brokers"></tbody></table>

  <h2>Strategies</h2>
  <table><thead><tr><th>Strategy</th></tr></thead><tbody id="strategies"></tbody></table>

  <h2>Accounts</h2>
  <table><thead><tr><th>Account</th><th>Value</th><th>PnL</th></tr></thead><tbody id="accounts"></tbody></table>

  <h2>Positions</h2>
  <table><thead><tr><th>Broker</th><th>Instrument</th><th>Qty</th><th>Avg</th><th>Price</th><th>PnL</th><th>PnL %</th></tr></thead><tbody id="positions"></tbody></table>

  <h2>Orders</h2>
  <table><thead><tr><th>Broker</th><th>Order</th><th>Instrument</th><th>Side</th><th>Qty</th><th>Filled</th><th>Status</th></tr></thead><tbody id="orders"></tbody></table>

  <h2>Decisions</h2>
  <table><thead><tr><th>Time</th><th>Ticker</th><th>Action</th><th>Conf</th><th>Provider</th><th>Rationale</th></tr></thead><tbody id="decisions"></tbody></table>

  <h2>Analysis</h2>
  <table><thead><tr><th>Ticker</th><th>Price</th><th>Regime</th><th>Trend</th><th>RSI</th><th>Rec</th><th>News</th><th>Decision</th></tr></thead><tbody id="analysis"></tbody></table>

  <h2>Equity curve</h2>
  <pre id="equity">Loading…</pre>

  <h2>Portfolio</h2>
  <pre id="portfolio">Loading…</pre>

<script>
  const $ = (id) => document.getElementById(id);
  // DASHBOARD_TOKEN: open once as /?token=..., then it is kept in localStorage.
  const qs = new URLSearchParams(location.search).get('token');
  if (qs) { localStorage.setItem('token', qs); history.replaceState(null, '', '/'); }
  const auth = { headers: { Authorization: 'Bearer ' + (localStorage.getItem('token') || '') } };

  async function refresh() {
    try {
      const [status, brokers, strategies, portfolio, positions, orders, decisions, analysis, research, equity] = await Promise.all([
        fetch('/api/status', auth).then(r => r.json()),
        fetch('/api/brokers', auth).then(r => r.json()),
        fetch('/api/strategies', auth).then(r => r.json()),
        fetch('/api/portfolio', auth).then(r => r.json()),
        fetch('/api/positions', auth).then(r => r.json()),
        fetch('/api/orders', auth).then(r => r.json()),
        fetch('/api/decisions', auth).then(r => r.json()),
        fetch('/api/analysis', auth).then(r => r.json()),
        fetch('/api/research/metrics', auth).then(r => r.json()),
        fetch('/api/equity', auth).then(r => r.json()),
      ]);

      $('version').textContent = status.version;
      $('uptime').textContent = 'uptime ' + status.uptime_secs + 's';
      $('mode').textContent = status.mode;
      $('brokers-count').textContent = status.brokers_count;
      $('strategies-count').textContent = status.strategies_count;

      const ts = $('trading-state');
      ts.className = 'value ' + (status.trading_paused ? 'warn' : 'ok');
      ts.textContent = status.trading_paused ? 'PAUSED' : 'ACTIVE';
      $('btn-pause').disabled = status.trading_paused;
      $('btn-resume').disabled = !status.trading_paused;

      // Research counters: "off" when Perplexica is disabled, warn on the
      // same thresholds the logger alerts on.
      if (!research.enabled) {
        for (const id of ['research-runs', 'research-empty', 'research-refresh']) $(id).textContent = 'off';
      } else {
        $('research-runs').textContent = research.runs + (research.stale_served ? ` (${research.stale_served} stale)` : '');
        const empty = $('research-empty');
        empty.textContent = (research.empty_share * 100).toFixed(0) + '% (' + research.empty + '/' + research.runs + ')';
        empty.className = 'value ' + (research.empty_share > research.empty_share_alert ? 'warn' : 'ok');
        const refresh = $('research-refresh');
        refresh.textContent = research.refresh_failures;
        refresh.className = 'value ' + (research.refresh_failures > 0 ? 'warn' : 'ok');
      }

      $('brokers').innerHTML = brokers.map(b =>
        `<tr><td>${b.name}</td><td>${b.kind}</td><td>${b.account_id}</td></tr>`).join('');
      $('strategies').innerHTML = strategies.map(s =>
        `<tr><td>${s}</td></tr>`).join('');

      const fmt = (v) => v.toLocaleString(undefined, { maximumFractionDigits: 2 });
      const t = portfolio.total;
      $('total-value').textContent = fmt(t.total_value);
      const pnl = $('total-pnl');
      pnl.className = 'value ' + (t.total_pnl >= 0 ? 'ok' : 'warn');
      pnl.textContent = (t.total_pnl >= 0 ? '+' : '') + fmt(t.total_pnl);
      // A failed account is left out of the total: say so instead of showing a smaller number.
      $('unavailable').textContent = portfolio.unavailable.length
        ? 'Not in total (no answer): ' + portfolio.unavailable.join(', ')
        : '';
      $('accounts').innerHTML = portfolio.accounts.map(a =>
        `<tr><td>${a.name}</td><td>${fmt(a.total_value)}</td><td>${fmt(a.total_pnl)}</td></tr>`).join('');
      $('portfolio').textContent = JSON.stringify(portfolio.accounts, null, 2);

      const sign = (v) => (v >= 0 ? '+' : '') + fmt(v);
      if (equity.length) {
        const first = equity[0], last = equity[equity.length - 1];
        const pnl = last.total_value - first.total_value;
        $('equity').textContent = `${equity.length} point(s), ${first.ts} → ${last.ts}, ` +
          `value ${fmt(first.total_value)} → ${fmt(last.total_value)}, PnL ${sign(pnl)}`;
      } else {
        $('equity').textContent = '—';
      }
      $('positions').innerHTML = positions.positions.map(p =>
        `<tr><td>${p.broker}</td><td>${p.instrument}</td><td>${p.quantity}</td><td>${fmt(p.average_price)}</td><td>${fmt(p.current_price)}</td><td>${sign(p.pnl)}</td><td>${sign(p.pnl_pct)}</td></tr>`).join('')
        || '<tr><td colspan="7">—</td></tr>';
      if (positions.unavailable.length)
        $('positions').innerHTML += `<tr><td colspan="7" class="sub">No answer: ${positions.unavailable.join(', ')}</td></tr>`;

      $('orders').innerHTML = orders.orders.map(o =>
        `<tr><td>${o.broker}</td><td>${o.order_id}</td><td>${o.instrument}</td><td>${o.action}</td><td>${o.quantity}</td><td>${o.filled_quantity}</td><td>${o.status}</td></tr>`).join('')
        || '<tr><td colspan="7">—</td></tr>';
      if (orders.unavailable.length)
        $('orders').innerHTML += `<tr><td colspan="7" class="sub">No answer: ${orders.unavailable.join(', ')}</td></tr>`;

      const time = (ts) => new Date(ts * 1000).toLocaleTimeString();
      $('decisions').innerHTML = decisions.map(d =>
        `<tr><td>${time(d.timestamp)}</td><td>${d.ticker}</td><td>${d.action}</td><td>${d.confidence.toFixed(2)}</td><td>${d.provider}</td><td>${d.rationale}</td></tr>`).join('')
        || '<tr><td colspan="6">—</td></tr>';

      $('analysis').innerHTML = analysis.map(a => {
        const tech = a.technical || {};
        const news = a.news || {};
        const dec = a.decision || {};
        const label = news.label ? `${news.label} (${news.score})` : '—';
        return `<tr><td>${a.ticker}</td><td>${fmt(a.price)}</td><td>${a.regime}</td><td>${tech.trend || '—'}</td><td>${tech.rsi != null ? tech.rsi.toFixed(1) : '—'}</td><td>${tech.recommendation || '—'}</td><td>${label}</td><td>${dec.action ? `${dec.action} (${dec.confidence.toFixed(2)})` : '—'}</td></tr>`;
      }).join('') || '<tr><td colspan="8">—</td></tr>';
    } catch (e) {
      $('portfolio').textContent = 'Error: ' + e;
    }
  }

  async function toggle(pause) {
    const res = await fetch('/api/trading/' + (pause ? 'pause' : 'resume'), { method: 'POST', ...auth });
    if (res.ok) await refresh();
  }
  $('btn-pause').addEventListener('click', () => toggle(true));
  $('btn-resume').addEventListener('click', () => toggle(false));

  refresh();
  setInterval(refresh, 5000);
</script>
</body>
</html>"#;

pub async fn status(State(state): State<Arc<AppState>>) -> Json<StatusResponse> {
    // Broker identities mirror `/api/brokers` without a second round of calls.
    let brokers: Vec<BrokerInfo> = state
        .brokers
        .iter()
        .map(|b| BrokerInfo {
            name: b.name().to_string(),
            kind: format!("{:?}", b.broker_kind()),
            account_id: b.account_id().to_string(),
        })
        .collect();
    Json(StatusResponse {
        status: "running".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_secs: state.started_at.elapsed().as_secs(),
        brokers_count: state.brokers.len(),
        strategies_count: state.strategies.count(),
        trading_paused: is_paused(&state.trading_paused),
        mode: state.mode.clone(),
        brokers,
        strategies: state.strategies.list_names(),
    })
}

/// Research pipeline counters (plan 08): the same numbers the bot logs at
/// shutdown, exposed for probes/dashboards instead of log parsing.
#[derive(Serialize, Debug, Clone, Copy, PartialEq)]
pub struct ResearchMetricsView {
    /// Whether research is configured for this run.
    enabled: bool,
    runs: u64,
    empty: u64,
    empty_share: f64,
    stale_served: u64,
    refresh_failures: u64,
    /// WARN thresholds used by the bot's logger, so an alert rule matches.
    empty_share_alert: f64,
    empty_alert_min_runs: u64,
}

impl ResearchMetricsView {
    fn from_metrics(metrics: Option<&mb_research::ResearchMetrics>) -> Self {
        let snapshot = metrics.map(|m| m.snapshot());
        Self {
            enabled: metrics.is_some(),
            runs: snapshot.map(|s| s.runs).unwrap_or(0),
            empty: snapshot.map(|s| s.empty).unwrap_or(0),
            empty_share: snapshot.map(|s| s.empty_share()).unwrap_or(0.0),
            stale_served: snapshot.map(|s| s.stale_served).unwrap_or(0),
            refresh_failures: snapshot.map(|s| s.refresh_failures).unwrap_or(0),
            empty_share_alert: mb_research::metrics::EMPTY_SHARE_ALERT,
            empty_alert_min_runs: mb_research::metrics::EMPTY_ALERT_MIN_RUNS,
        }
    }
}

/// `GET /api/research/metrics` — runs, empty-report share, stale serves and
/// failed background refreshes. Cached reports are never included: only
/// counters, so the payload stays cheap to poll.
pub async fn research_metrics(State(state): State<Arc<AppState>>) -> Json<ResearchMetricsView> {
    Json(ResearchMetricsView::from_metrics(
        state.research_metrics.as_deref(),
    ))
}

/// Sum over the accounts that answered.
#[derive(Serialize, Debug, Default, PartialEq)]
pub struct PortfolioTotal {
    total_balance: f64,
    available_balance: f64,
    total_value: f64,
    total_pnl: f64,
}

#[derive(Serialize)]
pub struct AccountPortfolio {
    name: String,
    #[serde(flatten)]
    portfolio: PortfolioView,
}

#[derive(Serialize)]
pub struct PortfolioResponse {
    /// ponytail: plain sum — `PortfolioView` carries no currency, so accounts in
    /// different currencies are added as if they were one. Convert by rate once
    /// the broker reports the account currency.
    total: PortfolioTotal,
    accounts: Vec<AccountPortfolio>,
    /// `name/account_id` of brokers that failed to answer; they are left out of
    /// `total`, so a non-empty list means the total is understated.
    unavailable: Vec<String>,
}

/// Per-account portfolios plus their total, from one round of broker calls.
pub async fn portfolio(State(state): State<Arc<AppState>>) -> Json<PortfolioResponse> {
    let results = futures::future::join_all(state.brokers.iter().map(|b| async move {
        let label = format!("{}/{}", b.name(), b.account_id());
        (label, b.portfolio().await)
    }))
    .await;
    Json(aggregate(results))
}

fn aggregate(results: Vec<(String, anyhow::Result<PortfolioView>)>) -> PortfolioResponse {
    let mut out = PortfolioResponse {
        total: PortfolioTotal::default(),
        accounts: Vec::new(),
        unavailable: Vec::new(),
    };
    for (name, result) in results {
        match result {
            Ok(p) => {
                out.total.total_balance += p.total_balance;
                out.total.available_balance += p.available_balance;
                out.total.total_value += p.total_value;
                out.total.total_pnl += p.total_pnl;
                out.accounts.push(AccountPortfolio { name, portfolio: p });
            }
            Err(e) => {
                log::warn!("dashboard: portfolio of {name} unavailable: {e}");
                out.unavailable.push(name);
            }
        }
    }
    out
}

pub async fn strategies_list(State(state): State<Arc<AppState>>) -> Json<Vec<String>> {
    Json(state.strategies.list_names())
}

pub async fn brokers_list(State(state): State<Arc<AppState>>) -> Json<Vec<BrokerInfo>> {
    let brokers: Vec<BrokerInfo> = state
        .brokers
        .iter()
        .map(|b| BrokerInfo {
            name: b.name().to_string(),
            kind: format!("{:?}", b.broker_kind()),
            account_id: b.account_id().to_string(),
        })
        .collect();
    Json(brokers)
}

/// Pause global trading (the account loop skips ticks while paused).
pub async fn pause_trading(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    state.trading_paused.store(true, Ordering::SeqCst);
    log::info!("Trading paused via dashboard");
    Json(serde_json::json!({ "trading_paused": true }))
}

/// Resume global trading.
pub async fn resume_trading(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    state.trading_paused.store(false, Ordering::SeqCst);
    log::info!("Trading resumed via dashboard");
    Json(serde_json::json!({ "trading_paused": false }))
}

// ─── Positions ────────────────────────────────────────────────────────

/// One position with the label of the broker that reported it.
#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct BrokerPosition {
    broker: String,
    instrument: String,
    quantity: i32,
    average_price: f64,
    current_price: f64,
    pnl: f64,
    pnl_pct: f64,
    total_value: f64,
}

#[derive(Serialize, Debug, Default, PartialEq)]
pub struct PositionsResponse {
    /// Flat list across the brokers that answered; entries carry the source
    /// label `name/account_id`.
    positions: Vec<BrokerPosition>,
    /// Brokers that failed to answer.
    unavailable: Vec<String>,
}

fn flatten_positions(results: Vec<(String, anyhow::Result<PortfolioView>)>) -> PositionsResponse {
    let mut out = PositionsResponse::default();
    for (label, result) in results {
        match result {
            Ok(p) => {
                out.positions
                    .extend(p.positions.into_iter().map(|pos| BrokerPosition {
                        broker: label.clone(),
                        instrument: pos.instrument,
                        quantity: pos.quantity,
                        average_price: pos.average_price,
                        current_price: pos.current_price,
                        pnl: pos.pnl,
                        pnl_pct: pos.pnl_pct,
                        total_value: pos.total_value,
                    }));
            }
            Err(e) => {
                log::warn!("dashboard: positions of {label} unavailable: {e}");
                out.unavailable.push(label);
            }
        }
    }
    out
}

pub async fn positions(State(state): State<Arc<AppState>>) -> Json<PositionsResponse> {
    let results = futures::future::join_all(state.brokers.iter().map(|b| async move {
        let label = format!("{}/{}", b.name(), b.account_id());
        (label, b.portfolio().await)
    }))
    .await;
    Json(flatten_positions(results))
}

// ─── Orders ───────────────────────────────────────────────────────────

#[derive(Serialize, Debug, Default)]
pub struct OrdersResponse {
    /// Flat list of active orders across the brokers that answered; the broker
    /// label comes first, the rest are the `OrderResponse` fields.
    orders: Vec<BrokerOrder>,
    /// Brokers that failed to answer.
    unavailable: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct BrokerOrder {
    broker: String,
    #[serde(flatten)]
    order: OrderResponse,
}

fn flatten_orders(results: Vec<(String, anyhow::Result<Vec<OrderResponse>>)>) -> OrdersResponse {
    let mut out = OrdersResponse::default();
    for (label, result) in results {
        match result {
            Ok(orders) => {
                out.orders
                    .extend(orders.into_iter().map(|order| BrokerOrder {
                        broker: label.clone(),
                        order,
                    }));
            }
            Err(e) => {
                log::warn!("dashboard: orders of {label} unavailable: {e}");
                out.unavailable.push(label);
            }
        }
    }
    out
}

pub async fn orders(State(state): State<Arc<AppState>>) -> Json<OrdersResponse> {
    // With a store the dashboard shows the journaled order history instead of
    // live broker calls (plan 09, stage C); without one it falls back to the
    // old live view.
    if let Some(store) = &state.store {
        match store.recent_orders(200).await {
            Ok(rows) => return Json(orders_from_store(rows)),
            Err(e) => log::warn!("dashboard: stored orders unavailable: {e:#}"),
        }
    }
    let results = futures::future::join_all(state.brokers.iter().map(|b| async move {
        let label = format!("{}/{}", b.name(), b.account_id());
        (label, b.get_orders(None).await)
    }))
    .await;
    Json(flatten_orders(results))
}

/// Map journaled order rows onto the dashboard's order shape.
fn orders_from_store(rows: Vec<mb_store::OrderRow>) -> OrdersResponse {
    let orders = rows
        .into_iter()
        .map(|row| {
            let action = match row.side.as_str() {
                "Sell" => OrderAction::Sell,
                _ => OrderAction::Buy,
            };
            let status = match row.status.as_str() {
                "Filled" => OrderStatus::Filled,
                "PartiallyFilled" => OrderStatus::PartiallyFilled,
                "Cancelled" => OrderStatus::Cancelled,
                "Rejected" => OrderStatus::Rejected,
                "Pending" => OrderStatus::Pending,
                _ => OrderStatus::New,
            };
            let filled = matches!(status, OrderStatus::Filled);
            BrokerOrder {
                broker: row.account_id,
                order: OrderResponse {
                    order_id: row
                        .broker_order_id
                        .clone()
                        .unwrap_or_else(|| row.id.to_string()),
                    client_order_id: row.client_order_id,
                    instrument: row.ticker,
                    action,
                    quantity: row.qty,
                    filled_quantity: if filled { row.qty } else { 0 },
                    price: row.price,
                    avg_fill_price: if filled { row.price } else { None },
                    status,
                    created_at: row.created_at,
                    message: String::new(),
                    commission: 0.0,
                },
            }
        })
        .collect();
    OrdersResponse {
        orders,
        unavailable: Vec::new(),
    }
}

/// `GET /api/equity` — the journaled equity curve (plan 09, stage C). Empty
/// when no database is configured.
pub async fn equity(State(state): State<Arc<AppState>>) -> Json<Vec<mb_store::EquitySnapshotRow>> {
    match &state.store {
        Some(store) => match store.equity_curve(None, 1000).await {
            Ok(rows) => Json(rows),
            Err(e) => {
                log::warn!("dashboard: equity curve unavailable: {e:#}");
                Json(Vec::new())
            }
        },
        None => Json(Vec::new()),
    }
}

// ─── Decisions ────────────────────────────────────────────────────────

/// The decision fields the spec exposes; `confidence` is the recorded
/// conviction of the `DecisionRecord`.
#[derive(Serialize, Debug, PartialEq, Clone)]
pub struct DecisionEntry {
    timestamp: u64,
    ticker: String,
    action: String,
    confidence: f64,
    rationale: String,
    provider: String,
}

#[derive(serde::Deserialize)]
pub struct DecisionsQuery {
    limit: Option<usize>,
}

/// Merge recent records from every agent memory, newest first, capped at
/// `limit`. A memory whose lock is contended (an agent is writing) or poisoned
/// is skipped — the caller still sees the rest.
fn merge_decisions(
    memories: &[Arc<std::sync::RwLock<mb_decision::agent::DecisionMemory>>],
    limit: usize,
) -> Vec<DecisionEntry> {
    let mut merged: Vec<DecisionEntry> = Vec::new();
    for memory in memories {
        // A memory being written by its agent (or poisoned after a panic) is
        // skipped — the caller still sees the rest.
        let Ok(memory) = memory.try_read() else {
            continue;
        };
        merged.extend(memory.recent(usize::MAX).into_iter().map(entry));
    }
    merged.sort_by(|a, b| b.timestamp.cmp(&a.timestamp).then(b.ticker.cmp(&a.ticker)));
    merged.truncate(limit);
    merged
}

fn entry(record: &DecisionRecord) -> DecisionEntry {
    DecisionEntry {
        timestamp: record.timestamp,
        ticker: record.ticker.clone(),
        action: format!("{:?}", record.action),
        confidence: record.conviction,
        rationale: record.rationale.clone(),
        provider: record.provider.clone(),
    }
}

pub async fn decisions(
    Query(query): Query<DecisionsQuery>,
    State(state): State<Arc<AppState>>,
) -> Json<Vec<DecisionEntry>> {
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    Json(merge_decisions(&state.decisions, limit))
}

// ─── Analysis ─────────────────────────────────────────────────────────

/// Latest per-ticker snapshots published by the account runner.
pub async fn analysis(State(state): State<Arc<AppState>>) -> Json<Vec<AnalysisSnapshot>> {
    Json(state.analysis.snapshots())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(account: &str, value: f64, pnl: f64) -> PortfolioView {
        PortfolioView {
            account_id: account.to_string(),
            total_balance: value,
            available_balance: value / 2.0,
            positions: Vec::new(),
            total_pnl: pnl,
            total_value: value,
        }
    }

    #[test]
    fn research_metrics_view_says_disabled_when_absent() {
        let view = ResearchMetricsView::from_metrics(None);
        assert!(!view.enabled);
        assert_eq!(view.runs, 0);
        assert_eq!(view.empty_share, 0.0);
        // Thresholds are still reported, so a probe can alert on them.
        assert_eq!(
            view.empty_share_alert,
            mb_research::metrics::EMPTY_SHARE_ALERT
        );
    }

    #[test]
    fn research_metrics_view_maps_the_snapshot() {
        let metrics = mb_research::ResearchMetrics::new();
        metrics.record_run("r1", "SBER", false);
        metrics.record_run("r2", "SBER", true);
        metrics.record_stale_served(
            "r2",
            "SBER",
            std::time::Duration::from_secs(120),
            std::time::Duration::from_secs(60),
        );
        metrics.record_refresh_failure("r2", "SBER", &anyhow::anyhow!("redis down"));

        let view = ResearchMetricsView::from_metrics(Some(&metrics));
        assert!(view.enabled);
        assert_eq!(view.runs, 2);
        assert_eq!(view.empty, 1);
        assert!((view.empty_share - 0.5).abs() < 1e-9);
        assert_eq!(view.stale_served, 1);
        assert_eq!(view.refresh_failures, 1);
        assert_eq!(
            view.empty_alert_min_runs,
            mb_research::metrics::EMPTY_ALERT_MIN_RUNS
        );
    }

    #[test]
    fn aggregate_sums_the_accounts_that_answered() {
        let out = aggregate(vec![
            ("a/1".into(), Ok(view("1", 100.0, 5.0))),
            ("b/2".into(), Ok(view("2", 50.0, -2.0))),
            ("c/3".into(), Err(anyhow::anyhow!("no answer"))),
        ]);
        assert_eq!(out.total.total_value, 150.0);
        assert_eq!(out.total.total_balance, 150.0);
        assert_eq!(out.total.available_balance, 75.0);
        assert_eq!(out.total.total_pnl, 3.0);
        assert_eq!(out.accounts.len(), 2);
        assert_eq!(out.accounts[0].name, "a/1");
        // The failed account is named, so the total is not silently small.
        assert_eq!(out.unavailable, vec!["c/3".to_string()]);

        let empty = aggregate(Vec::new());
        assert_eq!(empty.total, PortfolioTotal::default());
        assert!(empty.accounts.is_empty() && empty.unavailable.is_empty());
    }

    fn portfolio_with(ticker: &str, qty: i32, price: f64) -> PortfolioView {
        PortfolioView {
            account_id: "1".to_string(),
            total_balance: price * qty as f64,
            available_balance: 0.0,
            positions: vec![mb_core::PositionView {
                instrument: ticker.to_string(),
                quantity: qty,
                average_price: price,
                current_price: price,
                pnl: 0.0,
                pnl_pct: 0.0,
                total_value: price * qty as f64,
            }],
            total_pnl: 0.0,
            total_value: price * qty as f64,
        }
    }

    fn order(id: &str, ticker: &str) -> OrderResponse {
        OrderResponse {
            order_id: id.to_string(),
            client_order_id: None,
            instrument: ticker.to_string(),
            action: mb_core::OrderAction::Buy,
            quantity: 10,
            filled_quantity: 0,
            price: Some(100.0),
            avg_fill_price: None,
            status: mb_core::OrderStatus::New,
            created_at: chrono::Utc::now(),
            message: String::new(),
            commission: 0.0,
        }
    }

    #[test]
    fn positions_flatten_across_brokers_and_name_failures() {
        let ok = vec![("a/1".to_string(), Ok(portfolio_with("SBER", 10, 286.0)))];
        let out = flatten_positions(ok);
        assert_eq!(out.positions.len(), 1);
        assert_eq!(out.positions[0].broker, "a/1");
        assert_eq!(out.positions[0].instrument, "SBER");
        assert_eq!(out.positions[0].quantity, 10);
        assert!(out.unavailable.is_empty());

        let mixed = vec![
            ("a/1".to_string(), Ok(portfolio_with("SBER", 10, 286.0))),
            ("b/2".to_string(), Err(anyhow::anyhow!("timeout"))),
            ("c/3".to_string(), Ok(portfolio_with("GAZP", 5, 150.0))),
        ];
        let out = flatten_positions(mixed);
        assert_eq!(out.positions.len(), 2);
        assert_eq!(out.unavailable, vec!["b/2".to_string()]);

        let empty = flatten_positions(Vec::new());
        assert!(empty.positions.is_empty() && empty.unavailable.is_empty());
    }

    #[test]
    fn orders_flatten_across_brokers_and_name_failures() {
        let mixed = vec![
            (
                "a/1".to_string(),
                Ok(vec![order("1", "SBER"), order("2", "GAZP")]),
            ),
            ("b/2".to_string(), Err(anyhow::anyhow!("no answer"))),
        ];
        let out = flatten_orders(mixed);
        assert_eq!(out.orders.len(), 2);
        assert_eq!(out.orders[0].broker, "a/1");
        assert_eq!(out.orders[0].order.order_id, "1");
        assert_eq!(out.unavailable, vec!["b/2".to_string()]);

        let empty = flatten_orders(Vec::new());
        assert!(empty.orders.is_empty() && empty.unavailable.is_empty());
    }

    fn record(ts: u64, ticker: &str, conviction: f64) -> DecisionRecord {
        let mut r = DecisionRecord::new(
            ticker,
            mb_decision::agent::Action::Buy,
            conviction,
            100.0,
            None,
            "test rationale",
            "llm",
        );
        r.timestamp = ts;
        r
    }

    #[tokio::test]
    async fn the_health_router_serves_the_bot_metrics_snapshot() {
        use tower::ServiceExt as _;

        let metrics = Arc::new(mb_research::metrics::BotMetrics::new());
        metrics.record_tick(std::time::Duration::from_millis(42));
        metrics.record_decision("Hold");

        let response = crate::health_router(metrics)
            .oneshot(
                axum::http::Request::builder()
                    .uri("/metrics")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let snap: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(snap["ticks"], 1);
        assert_eq!(snap["tick_avg_ms"], 42);
        assert_eq!(snap["decisions"]["Hold"], 1);
    }

    #[test]
    fn stored_orders_are_mapped_to_the_dashboard_shape() {
        let now = chrono::Utc::now();
        let out = orders_from_store(vec![mb_store::OrderRow {
            id: 7,
            account_id: "acc".into(),
            ticker: "SBER".into(),
            side: "Sell".into(),
            order_type: "Market".into(),
            qty: 10,
            price: Some(100.0),
            status: "Filled".into(),
            client_order_id: None,
            broker_order_id: Some("b1".into()),
            created_at: now,
        }]);
        assert_eq!(out.orders.len(), 1);
        assert_eq!(out.orders[0].broker, "acc");
        assert_eq!(out.orders[0].order.order_id, "b1");
        assert_eq!(out.orders[0].order.action, OrderAction::Sell);
        assert_eq!(out.orders[0].order.status, OrderStatus::Filled);
        assert_eq!(out.orders[0].order.filled_quantity, 10);
    }

    #[test]
    fn decisions_merge_newest_first_and_cap_at_limit() {
        let m1 = Arc::new(std::sync::RwLock::new(
            mb_decision::agent::DecisionMemory::new(10),
        ));
        let m2 = Arc::new(std::sync::RwLock::new(
            mb_decision::agent::DecisionMemory::new(10),
        ));
        m1.write().unwrap().push_in_memory(record(100, "SBER", 0.7));
        m2.write().unwrap().push_in_memory(record(200, "GAZP", 0.5));
        m2.write().unwrap().push_in_memory(record(150, "LKOH", 0.6));

        let out = merge_decisions(&[m1.clone(), m2.clone()], 50);
        let times: Vec<u64> = out.iter().map(|d| d.timestamp).collect();
        assert_eq!(times, vec![200, 150, 100]);
        assert_eq!(out[0].ticker, "GAZP");
        assert_eq!(out[0].confidence, 0.5);
        assert_eq!(out[0].provider, "llm");

        let capped = merge_decisions(&[m1, m2], 2);
        assert_eq!(capped.len(), 2);
        assert_eq!(capped[0].timestamp, 200);
    }

    #[test]
    fn decisions_skip_empty_memories_and_survive_no_entries() {
        let m1 = Arc::new(std::sync::RwLock::new(
            mb_decision::agent::DecisionMemory::new(10),
        ));
        let out = merge_decisions(&[m1], 50);
        assert!(out.is_empty());
        let out = merge_decisions(&[], 50);
        assert!(out.is_empty());
    }
}

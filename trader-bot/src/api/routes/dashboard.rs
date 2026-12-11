use axum::{Json, extract::State};
use serde::Serialize;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::api::{AppState, is_paused};
use crate::core::PortfolioView;

#[derive(Serialize)]
pub struct StatusResponse {
    status: String,
    version: String,
    uptime_secs: u64,
    brokers_count: usize,
    strategies_count: usize,
    trading_paused: bool,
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
  <div class="sub">version <span id="version">-</span> &middot; <span id="uptime">-</span></div>

  <div class="cards">
    <div class="card"><div class="label">Brokers</div><div class="value" id="brokers-count">-</div></div>
    <div class="card"><div class="label">Strategies</div><div class="value" id="strategies-count">-</div></div>
    <div class="card"><div class="label">Trading</div><div class="value" id="trading-state">-</div></div>
    <div class="card"><div class="label">Total value</div><div class="value" id="total-value">-</div></div>
    <div class="card"><div class="label">Total PnL</div><div class="value" id="total-pnl">-</div></div>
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
      const [status, brokers, strategies, portfolio] = await Promise.all([
        fetch('/api/status', auth).then(r => r.json()),
        fetch('/api/brokers', auth).then(r => r.json()),
        fetch('/api/strategies', auth).then(r => r.json()),
        fetch('/api/portfolio', auth).then(r => r.json()),
      ]);

      $('version').textContent = status.version;
      $('uptime').textContent = 'uptime ' + status.uptime_secs + 's';
      $('brokers-count').textContent = status.brokers_count;
      $('strategies-count').textContent = status.strategies_count;

      const ts = $('trading-state');
      ts.className = 'value ' + (status.trading_paused ? 'warn' : 'ok');
      ts.textContent = status.trading_paused ? 'PAUSED' : 'ACTIVE';
      $('btn-pause').disabled = status.trading_paused;
      $('btn-resume').disabled = !status.trading_paused;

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
    Json(StatusResponse {
        status: "running".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_secs: state.started_at.elapsed().as_secs(),
        brokers_count: state.brokers.len(),
        strategies_count: state.strategies.count(),
        trading_paused: is_paused(&state.trading_paused),
    })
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
}

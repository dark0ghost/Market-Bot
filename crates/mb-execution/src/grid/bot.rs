//! Grid Trading Bot Module
//!
//! Grid bot for trading in a sideways trend.
//! Places buy and sell orders on a price grid.

use super::{GridBook, GridExecutor, GridStrategy};
use crate::JsonStateFile;
use anyhow::{Result, anyhow};
use log::{error, info, warn};
use mb_broker::client::MarketDataService;
use mb_config::{GridConfig, GridRestart, RiskManagementConfig};
use mb_core::TradingCalendar;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use t_invest_sdk::TInvestSdk;
use tokio::sync::watch;

/// Grid bot configuration
pub struct GridBotConfig {
    pub account_id: String,
    pub figi: String,
    pub ticker: String,
    pub grid_config: GridConfig,
    pub check_interval_secs: u64,
    /// Account risk limits applied to every grid order. Carried in the config,
    /// not through a separate builder step, so wiring the bot cannot forget it.
    pub risk: Option<RiskManagementConfig>,
    /// Where the grid's book is kept between runs; `None` starts a new grid
    /// after every restart, as before plan 09.
    pub state_file: Option<JsonStateFile>,
    /// Trading-time source (plan 09, stage D): the daily-loss anchor follows
    /// the MSK day through it; tests freeze it on the boundary.
    pub clock: std::sync::Arc<dyn mb_core::Clock>,
}

/// What a restart does with the grid: continue the book of the previous run,
/// or start fresh.
#[derive(Debug, Clone)]
enum StartPlan {
    /// The saved book is handed to the executor; nothing is re-initialized.
    Resume(GridBook),
    /// A new grid. `clear_untracked` says whether working orders on the
    /// instrument that no book accounts for are cancelled first.
    Fresh { clear_untracked: bool },
}

/// Decide the startup from the book on disk and the restart policy.
///
/// A book with `state: None` is a grid that was stopped: nothing to resume.
fn start_plan(book: Option<GridBook>, restart: GridRestart) -> StartPlan {
    match book {
        Some(book) if book.state.is_some() => StartPlan::Resume(book),
        _ => StartPlan::Fresh {
            clear_untracked: restart == GridRestart::Cancel,
        },
    }
}

/// The previous run's book, when the state file holds a running grid. A file
/// that cannot be read or parsed is reported and treated as absent.
fn load_book(state_file: Option<&JsonStateFile>, figi: &str) -> Option<GridBook> {
    let file = state_file?;
    match file.load::<GridBook>() {
        Ok(Some(book)) => Some(book),
        Ok(None) => None,
        Err(e) => {
            error!("Grid {figi}: book not read, starting a new grid: {e:#}");
            None
        }
    }
}

/// Grid bot
pub struct GridBot {
    config: GridBotConfig,
    executor: Option<GridExecutor>,
    market_data_service: MarketDataService,
    /// Dashboard pause flag: while set, the grid is not rebalanced.
    paused: Arc<AtomicBool>,
    /// Flips to `true` on Ctrl+C; the bot cancels its orders and returns.
    shutdown: watch::Receiver<bool>,
}

impl GridBot {
    pub fn new(
        sdk: TInvestSdk,
        config: GridBotConfig,
        paused: Arc<AtomicBool>,
        shutdown: watch::Receiver<bool>,
    ) -> Self {
        let market_data_service = MarketDataService::new(sdk.clone());

        GridBot {
            config,
            executor: None,
            market_data_service,
            paused,
            shutdown,
        }
    }

    /// Sleep one check interval; `true` if shutdown was requested meanwhile.
    async fn wait_tick(&mut self) -> bool {
        let tick = tokio::time::sleep(tokio::time::Duration::from_secs(
            self.config.check_interval_secs,
        ));
        // `wait_for` resolves at once if shutdown is already set, so a finished
        // tick means it wasn't. Err = sender dropped, only after it sent `true`.
        tokio::select! {
            _ = tick => false,
            _ = self.shutdown.wait_for(|s| *s) => true,
        }
    }

    /// The executor of this grid, gated by the account's risk limits.
    fn build_executor(&mut self) -> GridExecutor {
        let grid_strategy = GridStrategy::new(self.config.grid_config.clone());
        GridExecutor::new(
            self.market_data_service.sdk_clone(),
            self.config.account_id.clone(),
            grid_strategy,
            self.config.figi.clone(),
        )
        .with_clock(self.config.clock.clone())
        .with_risk(self.config.risk.clone())
    }

    /// Run Grid bot
    pub async fn run(&mut self) -> Result<()> {
        info!(
            "Starting Grid bot for {} ({})",
            self.config.ticker, self.config.figi
        );

        let mut executor = self.build_executor();
        let calendar = TradingCalendar::default();

        // The previous run's book, when there is one. A resumed grid is not
        // initialized again: its first rebalance finds the orders that filled
        // while the bot was down and places the opposite order for each; a
        // fresh grid beside that inventory would leave it without a take-profit.
        // Untracked orders on the instrument are decided by the restart policy,
        // and only for a fresh grid: a resumed one already knows its own orders.
        let plan = start_plan(
            load_book(self.config.state_file.as_ref(), &self.config.figi),
            self.config.grid_config.restart,
        );
        let resumed = matches!(plan, StartPlan::Resume(_));
        let clear_untracked = matches!(
            plan,
            StartPlan::Fresh {
                clear_untracked: true
            }
        );
        if let StartPlan::Resume(book) = plan {
            executor.restore(book);
            info!("Resuming the grid for {}", self.config.figi);
        }
        self.executor = Some(executor);

        if !resumed {
            // A grid without a book starts from the market price.
            let current_price = match self
                .market_data_service
                .get_last_price(&self.config.figi)
                .await
            {
                Ok(p) => p,
                Err(e) => {
                    error!("Price fetch error: {}", e);
                    return Err(e);
                }
            };
            info!("Current price: {:.2}", current_price);

            // Same gate the rebalance loop uses: outside the MOEX session the exchange
            // rejects every order, so initializing there would log a wall of failures
            // and leave the grid half-placed.
            if !calendar.is_open_now() {
                info!("MOEX closed, deferring grid initialization");
                while !calendar.is_open_now() {
                    // No orders placed yet, nothing to cancel.
                    if self.wait_tick().await {
                        return Ok(());
                    }
                }
                let fresh = match self
                    .market_data_service
                    .get_last_price(&self.config.figi)
                    .await
                {
                    Ok(p) => p,
                    Err(e) => {
                        error!("Price fetch error after session open: {}", e);
                        return Err(e);
                    }
                };
                info!("MOEX open, initializing grid at {:.2}", fresh);
                self.initialize(fresh, clear_untracked).await?;
                return self.monitor_loop().await;
            }

            // Initialize grid
            self.initialize(current_price, clear_untracked).await?;
            return self.monitor_loop().await;
        }

        // Resumed: the book is already in the executor, the rebalance settles
        // the fills that happened while the bot was down.
        self.monitor_loop().await
    }

    /// Clear what a crashed run may have left on the instrument, then place
    /// the grid at `price`.
    async fn initialize(&mut self, price: f64, clear_untracked: bool) -> Result<()> {
        let Some(executor) = self.executor.as_mut() else {
            return Err(anyhow!("grid executor is not built"));
        };
        if clear_untracked
            && let Err(e) = executor
                .clear_untracked_orders(self.config.grid_config.restart)
                .await
        {
            // Without the order list a leftover cannot be told from the grid's
            // own level. The grid starts as it did before the check existed;
            // this line is what an investigation would look for.
            error!(
                "Grid {}: working orders not checked before initialization: {}",
                self.config.figi, e
            );
        }
        let result = executor.initialize_grid(price).await;
        self.save_book();
        match result {
            Ok(results) => {
                info!("Grid initialized, orders placed: {}", results.len());
                Ok(())
            }
            Err(e) => {
                error!("Grid initialization error: {}", e);
                Err(e)
            }
        }
    }

    /// Mirror the executor's book to the state file. A failed write only lands
    /// in the log: the grid goes on in RAM, as it did before the file existed.
    fn save_book(&mut self) {
        let Some(executor) = self.executor.as_ref() else {
            return;
        };
        let Some(file) = &self.config.state_file else {
            return;
        };
        if let Err(e) = file.save(&executor.book()) {
            error!("Grid {}: book not written: {e:#}", self.config.figi);
        }
    }

    /// Monitor the grid until shutdown, then cancel its orders.
    async fn monitor_loop(&mut self) -> Result<()> {
        // Main monitoring loop
        let calendar = TradingCalendar::default();
        loop {
            if self.wait_tick().await {
                return self.stop().await;
            }

            // ponytail: pause only freezes rebalancing, resting orders can still
            // fill; cancel + re-init on resume if pause must mean "flat".
            if self.paused.load(Ordering::SeqCst) {
                continue;
            }

            // Don't place/rebalance orders outside the MOEX session -
            // exchange would reject them anyway and we'd waste API calls.
            if !calendar.is_open_now() {
                info!("MOEX closed, skipping grid rebalance this tick");
                continue;
            }

            let handled = if let Some(executor) = self.executor.as_mut() {
                // Get new price
                let new_price = match self
                    .market_data_service
                    .get_last_price(&self.config.figi)
                    .await
                {
                    Ok(p) => p,
                    Err(e) => {
                        warn!("Price fetch error: {}", e);
                        continue;
                    }
                };

                // Rebalance grid
                match executor.rebalance_grid(new_price).await {
                    Ok(result) => {
                        let handled =
                            result.cancelled_orders + result.placed_orders + result.filled_orders;
                        if handled > 0 {
                            info!(
                                "Grid rebalanced: cancelled={}, placed={}, fills={}",
                                result.cancelled_orders, result.placed_orders, result.filled_orders
                            );
                        }
                        handled
                    }
                    Err(e) => {
                        warn!("Grid rebalance error: {}", e);
                        0
                    }
                }
            } else {
                0
            };
            // Only a tick that moved the book makes the file move.
            if handled > 0 {
                self.save_book();
            }
        }
    }

    /// Stop bot
    pub async fn stop(&mut self) -> Result<()> {
        info!("Stopping Grid bot...");

        if let Some(ref mut executor) = self.executor {
            executor.stop_grid().await?;
        }
        self.save_book();

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::JsonStateFile;
    use std::collections::HashMap;
    use std::sync::atomic::AtomicU64;

    const FIGI: &str = "BBG004730N88";

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn running_book() -> GridBook {
        GridBook {
            level_order_ids: HashMap::from([
                (3, "o-buy".to_string()),
                (1004, "o-sell".to_string()),
            ]),
            state: Some(mb_core::GridState {
                ticker: "SBER".to_string(),
                figi: FIGI.to_string(),
                levels: vec![],
                active_orders: vec![3, 1004],
                filled_orders: vec![4],
                current_price: 150.0,
            }),
            day_start: None,
        }
    }

    fn stopped_book() -> GridBook {
        GridBook {
            level_order_ids: HashMap::new(),
            state: None,
            day_start: None,
        }
    }

    #[test]
    fn a_running_book_is_resumed_and_a_stopped_one_starts_fresh() {
        match start_plan(Some(running_book()), GridRestart::Cancel) {
            StartPlan::Resume(book) => {
                assert_eq!(book.level_order_ids, running_book().level_order_ids);
                assert!(book.state.is_some(), "a running grid is resumed");
            }
            other => panic!("expected a resume, got {other:?}"),
        }
        // A grid that was stopped has nothing to resume: a fresh start, and the
        // policy decides what happens to the untracked orders.
        match start_plan(Some(stopped_book()), GridRestart::Cancel) {
            StartPlan::Fresh {
                clear_untracked: true,
            } => {}
            other => panic!("expected a fresh start with a clear, got {other:?}"),
        }
        match start_plan(None, GridRestart::Keep) {
            StartPlan::Fresh {
                clear_untracked: false,
            } => {}
            other => panic!("expected Keep to leave them alone, got {other:?}"),
        }
    }

    #[test]
    fn the_restart_policy_decides_what_happens_to_unknown_orders() {
        match start_plan(None, GridRestart::Keep) {
            StartPlan::Fresh {
                clear_untracked: false,
            } => {}
            other => panic!("expected Keep to leave them alone, got {other:?}"),
        }
        match start_plan(None, GridRestart::Cancel) {
            StartPlan::Fresh {
                clear_untracked: true,
            } => {}
            other => panic!("expected Cancel to clear them, got {other:?}"),
        }
    }

    #[test]
    fn an_unreadable_book_starts_fresh() {
        let dir = std::env::temp_dir().join(format!(
            "mb-gridbot-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("grid.json"), b"{ not json").unwrap();
        let file = JsonStateFile::new(dir.join("grid.json"));
        assert!(load_book(Some(&file), FIGI).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_state_file_means_no_book() {
        assert!(load_book(None, FIGI).is_none());
    }
}

//! Grid Trading Bot Module
//!
//! Grid bot for trading in a sideways trend.
//! Places buy and sell orders on a price grid.

use crate::client::MarketDataService;
use crate::config::{GridConfig, RiskManagementConfig};
use crate::strategy::{GridExecutor, GridStrategy, TradingCalendar};
use anyhow::Result;
use log::{error, info, warn};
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
}

/// Grid bot
pub struct GridBot {
    config: GridBotConfig,
    executor: Option<GridExecutor>,
    market_data_service: MarketDataService,
    /// Account risk limits applied to every grid order.
    risk: Option<RiskManagementConfig>,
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
            risk: None,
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

    /// Gate grid orders with the account's risk limits (open-position cap,
    /// balance reserve). Without it only the structural check applies.
    pub fn with_risk(mut self, risk: Option<RiskManagementConfig>) -> Self {
        self.risk = risk;
        self
    }

    /// Run Grid bot
    pub async fn run(&mut self) -> Result<()> {
        info!(
            "Starting Grid bot for {} ({})",
            self.config.ticker, self.config.figi
        );

        // Create strategy
        let grid_strategy = GridStrategy::new(self.config.grid_config.clone());

        // Create executor
        let mut executor = GridExecutor::new(
            self.market_data_service.sdk_clone(),
            self.config.account_id.clone(),
            grid_strategy,
            self.config.figi.clone(),
        )
        .with_risk(self.risk.clone());

        // Get current price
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
        let calendar = TradingCalendar::default();
        if !calendar.is_open_now() {
            info!("MOEX closed, deferring grid initialization");
            self.executor = Some(executor);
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
            if let Some(ref mut executor) = self.executor
                && let Err(e) = executor.initialize_grid(fresh).await
            {
                error!("Grid initialization error: {}", e);
                return Err(e);
            }
            return self.monitor_loop().await;
        }

        // Initialize grid
        match executor.initialize_grid(current_price).await {
            Ok(results) => {
                info!("Grid initialized, orders placed: {}", results.len());
            }
            Err(e) => {
                error!("Grid initialization error: {}", e);
                return Err(e);
            }
        }

        self.executor = Some(executor);
        self.monitor_loop().await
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

            if let Some(ref mut executor) = self.executor {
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
                        if result.cancelled_orders > 0 || result.placed_orders > 0 {
                            info!(
                                "Grid rebalanced: cancelled={}, placed={}",
                                result.cancelled_orders, result.placed_orders
                            );
                        }
                    }
                    Err(e) => {
                        warn!("Grid rebalance error: {}", e);
                    }
                }
            }
        }
    }

    /// Stop bot
    pub async fn stop(&mut self) -> Result<()> {
        info!("Stopping Grid bot...");

        if let Some(ref mut executor) = self.executor {
            executor.stop_grid().await?;
        }

        Ok(())
    }
}

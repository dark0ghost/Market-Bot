//! Broker implementations behind the [`mb_core::Broker`] contract:
//! T-Invest (`tinkoff`), Finam (`finam`), the read-only MCP data feeds
//! (`finam_mcp`, `t_invest_mcp`) and a deterministic `mock`.
//!
//! The `client` module holds the thin T-Invest SDK service wrappers
//! (market data, order book, portfolio) that the brokers and the execution
//! layer share.

pub mod client;
pub mod finam;
pub mod finam_mcp;
pub mod mock;
pub mod t_invest_mcp;
pub mod tinkoff;

pub use client::order_book::OrderBookLevel;
pub use client::{MarketDataService, OrderBook, OrderBookService, PortfolioService};
pub use finam::FinamBroker;
pub use finam_mcp::FinamMcpData;
pub use mock::MockBroker;
pub use t_invest_mcp::TInvestMcpData;
pub use tinkoff::TinkoffBroker;

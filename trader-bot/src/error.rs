//! Error types for the trading bot

use thiserror::Error;

/// Trading bot errors
#[derive(Error, Debug)]
pub enum BotError {
    /// Position error
    #[error("Position error: {0}")]
    Position(String),

    /// Order execution error
    #[error("Order execution error: {0}")]
    OrderExecution(String),

    /// Strategy error
    #[error("Strategy error: {0}")]
    Strategy(String),

    /// Market analysis error
    #[error("Market analysis error: {0}")]
    MarketAnalysis(String),

    /// Llm error
    #[error("LLM error: {0}")]
    Llm(String),

    /// Configuration error
    #[error("Configuration error: {0}")]
    Configuration(String),

    /// Network error
    #[error("Network error: {0}")]
    Network(#[from] reqwest::Error),

    /// SDK error
    #[error("SDK error: {0}")]
    SDK(String),

    /// Grid not initialized
    #[error("Grid strategy not initialized")]
    GridNotInitialized,

    /// Insufficient funds
    #[error("Insufficient funds: required {required}, available {available}")]
    InsufficientFunds { required: f64, available: f64 },

    /// Invalid quantity
    #[error("Invalid quantity: {0}")]
    InvalidQuantity(String),

    /// Invalid price
    #[error("Invalid price: {0}")]
    InvalidPrice(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_bot_error_display() {
        let err = BotError::Position("test error".to_string());
        assert!(err.to_string().contains("Position error"));
        assert!(err.to_string().contains("test error"));

        let err = BotError::OrderExecution("order failed".to_string());
        assert!(err.to_string().contains("Order execution error"));

        let err = BotError::Strategy("invalid config".to_string());
        assert!(err.to_string().contains("Strategy error"));

        let err = BotError::InsufficientFunds {
            required: 100.0,
            available: 50.0,
        };
        assert!(err.to_string().contains("100"));
        assert!(err.to_string().contains("50"));
    }
}

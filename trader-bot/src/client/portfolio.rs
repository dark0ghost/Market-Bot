use anyhow::Result;
use t_invest_sdk::TInvestSdk;
use t_invest_sdk::api::{GetAccountsRequest, PortfolioPosition, PortfolioRequest};

/// Service for working with portfolio and accounts
pub struct PortfolioService {
    sdk: TInvestSdk,
    account_id: String,
}

impl PortfolioService {
    pub fn new(sdk: TInvestSdk, account_id: String) -> Self {
        PortfolioService { sdk, account_id }
    }

    /// Get account list
    pub async fn get_accounts(&self) -> Result<Vec<AccountInfo>> {
        let request = GetAccountsRequest {
            status: None, // All accounts
        };
        let response = self.sdk.users().get_accounts(request).await?;
        let accounts_response = response.into_inner();

        let accounts = accounts_response
            .accounts
            .into_iter()
            .map(|acc| AccountInfo {
                id: acc.id,
                name: acc.name,
                status: acc.status,
                access_level: acc.access_level,
            })
            .collect();

        Ok(accounts)
    }

    /// Get current portfolio
    pub async fn get_portfolio(&self) -> Result<PortfolioInfo> {
        let request = PortfolioRequest {
            account_id: self.account_id.clone(),
            currency: None,
        };

        let response = self.sdk.operations().get_portfolio(request).await?;
        let portfolio_response = response.into_inner();

        // Whole-account equity (cash + every instrument), not one asset class.
        let total_amount = portfolio_response
            .total_amount_portfolio
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);

        let positions = portfolio_response
            .positions
            .into_iter()
            .map(PositionInfo::from)
            // Currency rows are cash, not positions. Left in, they made
            // `max_open_positions` trip one early and let `position("RUB")`
            // answer with a cash row.
            .filter(|p: &PositionInfo| p.instrument_type != "currency")
            .collect();

        Ok(PortfolioInfo {
            total_amount,
            positions,
            virtual_positions: vec![],
        })
    }

    /// Get available balance (free cash)
    pub async fn get_available_balance(&self) -> Result<f64> {
        // Cash now has to come from the unfiltered portfolio: `positions` above
        // drops the currency rows that carry the ruble balance.
        let request = PortfolioRequest {
            account_id: self.account_id.clone(),
            currency: None,
        };
        let response = self.sdk.operations().get_portfolio(request).await?;
        let portfolio_response = response.into_inner();

        let all: Vec<PositionInfo> = portfolio_response
            .positions
            .into_iter()
            .map(PositionInfo::from)
            .collect();
        let total_amount = portfolio_response
            .total_amount_portfolio
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);

        Ok(available_from(&PortfolioInfo {
            total_amount,
            positions: all,
            virtual_positions: vec![],
        }))
    }

    /// Get all open positions
    pub async fn get_all_positions(&self) -> Result<Vec<PositionInfo>> {
        let portfolio = self.get_portfolio().await?;
        Ok(portfolio.positions)
    }
}

/// Account information
#[derive(Debug, Clone)]
pub struct AccountInfo {
    pub id: String,
    pub name: String,
    pub status: i32,
    pub access_level: i32,
}

/// Portfolio information
#[derive(Debug, Clone)]
pub struct PortfolioInfo {
    pub total_amount: f64,
    pub positions: Vec<PositionInfo>,
    pub virtual_positions: Vec<PositionInfo>,
}

/// Position information
#[derive(Debug, Clone)]
pub struct PositionInfo {
    pub uid: String,
    /// Bare ticker — the key every broker's `PortfolioView.positions` uses.
    pub ticker: String,
    pub instrument_type: String,
    pub quantity: i64,
    pub current_balance: f64,
    pub current_price: f64,
    pub average_position_price: f64,
    pub expected_yield: f64,
}

impl From<PortfolioPosition> for PositionInfo {
    fn from(pos: PortfolioPosition) -> Self {
        // Held amount (shares / currency units incl. fractional nano), not price.
        let current_balance = pos
            .quantity
            .as_ref()
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);

        let current_price = pos
            .current_price
            .as_ref()
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);

        let average_price = pos
            .average_position_price
            .as_ref()
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);

        let expected_yield = pos
            .expected_yield
            .as_ref()
            .map(|q| q.units as f64 + q.nano as f64 / 1_000_000_000.0)
            .unwrap_or(0.0);

        PositionInfo {
            uid: pos.instrument_uid,
            ticker: pos.ticker,
            instrument_type: pos.instrument_type,
            quantity: pos.quantity.map(|q| q.units).unwrap_or(0),
            current_balance,
            current_price,
            average_position_price: average_price,
            expected_yield,
        }
    }
}

/// Sum current_balance over positions reported as pure currency holdings.
/// Bonds and other instruments are not spendable cash and must not leak in.
fn sum_currency_balance(info: &PortfolioInfo) -> f64 {
    info.positions
        .iter()
        .filter(|p| p.instrument_type == "currency")
        .map(|p| p.current_balance)
        .sum()
}

// ponytail: all currencies summed as one pot — per-currency split if
// multi-currency accounts ever need it.
fn available_from(info: &PortfolioInfo) -> f64 {
    let sum = sum_currency_balance(info);
    if sum > 0.0 {
        return sum;
    }
    // No cash rows (seen on sandbox): cash = equity minus held instruments.
    let held: f64 = info
        .positions
        .iter()
        .filter(|p| p.instrument_type != "currency")
        .map(|p| p.quantity as f64 * p.current_price)
        .sum();
    (info.total_amount - held).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(instrument_type: &str, balance: f64) -> PositionInfo {
        PositionInfo {
            uid: format!("uid_{}", instrument_type),
            ticker: instrument_type.to_uppercase(),
            instrument_type: instrument_type.to_string(),
            quantity: balance as i64,
            current_balance: balance,
            current_price: 1.0,
            average_position_price: 1.0,
            expected_yield: 0.0,
        }
    }

    #[test]
    fn available_balance_sums_only_currency_positions() {
        let info = PortfolioInfo {
            total_amount: 10_000.0,
            positions: vec![
                pos("currency", 5_000.0),
                pos("currency", 500.0),
                pos("bond", 50_000.0),
                pos("share", 999_999.0),
            ],
            virtual_positions: vec![],
        };
        assert_eq!(available_from(&info), 5_500.0);
    }

    #[test]
    fn available_balance_falls_back_to_equity_minus_holdings() {
        // Sandbox accounts often report no cash positions at all.
        let info = PortfolioInfo {
            total_amount: 57_000.0,
            positions: vec![pos("bond", 50_000.0)],
            virtual_positions: vec![],
        };
        assert_eq!(available_from(&info), 7_000.0);
    }

    #[test]
    fn available_balance_zero_when_empty() {
        let info = PortfolioInfo {
            total_amount: 0.0,
            positions: vec![],
            virtual_positions: vec![],
        };
        assert_eq!(available_from(&info), 0.0);
    }
}

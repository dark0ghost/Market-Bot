use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use t_invest_sdk::TInvestSdk;
use t_invest_sdk::api::{
    CandleInterval, GetCandlesRequest, GetCandlesResponse, GetLastPricesRequest, HistoricCandle,
    LastPriceType,
};

/// Service for working with market data
pub struct MarketDataService {
    sdk: TInvestSdk,
}

impl MarketDataService {
    pub fn new(sdk: TInvestSdk) -> Self {
        MarketDataService { sdk }
    }

    /// Get SDK clone
    pub fn sdk_clone(&self) -> TInvestSdk {
        self.sdk.clone()
    }

    /// Get historical candles
    ///
    /// # Arguments
    /// * `instrument_id` - Instrument ID
    /// * `interval` - Candle interval
    /// * `days` - Number of days to load
    ///
    /// # Returns
    /// Vector of candles sorted by time (oldest to newest)
    ///
    /// `GetCandles` caps the period per interval (5 min: one week) and answers a
    /// longer one with error 30014, so the period is fetched in capped windows.
    pub async fn get_historical_candles(
        &self,
        instrument_id: &str,
        interval: CandleInterval,
        days: u32,
    ) -> Result<Vec<HistoricCandle>> {
        let now = Utc::now();
        let from = now - Duration::days(days as i64);
        let ts = |t: DateTime<Utc>| prost_types::Timestamp {
            seconds: t.timestamp(),
            nanos: t.timestamp_subsec_nanos() as i32,
        };

        let mut candles = Vec::new();
        for (start, end) in windows(from, now, max_period(interval)) {
            #[allow(deprecated)]
            let request = GetCandlesRequest {
                instrument_id: Some(instrument_id.to_string()),
                interval: interval as i32,
                from: Some(ts(start)),
                to: Some(ts(end)),
                figi: None,
                limit: None,
                candle_source_type: None,
            };
            let response = self.sdk.market_data().get_candles(request).await?;
            let chunk: GetCandlesResponse = response.into_inner();
            // Window bounds are inclusive, so the candle on a boundary comes back
            // in both chunks.
            let last = candles
                .last()
                .and_then(|c: &HistoricCandle| c.time.as_ref())
                .map(|t| t.seconds)
                .unwrap_or(i64::MIN);
            candles.extend(
                chunk
                    .candles
                    .into_iter()
                    .filter(|c| c.time.as_ref().is_none_or(|t| t.seconds > last)),
            );
        }
        Ok(candles)
    }

    /// Get last candles for N days with 1 minute interval
    pub async fn get_minute_candles(
        &self,
        instrument_id: &str,
        days: u32,
    ) -> Result<Vec<t_invest_sdk::api::HistoricCandle>> {
        self.get_historical_candles(instrument_id, CandleInterval::CandleInterval1Min, days)
            .await
    }

    /// Get last candles for N days with 5 minute interval
    pub async fn get_5min_candles(
        &self,
        instrument_id: &str,
        days: u32,
    ) -> Result<Vec<t_invest_sdk::api::HistoricCandle>> {
        self.get_historical_candles(instrument_id, CandleInterval::CandleInterval5Min, days)
            .await
    }

    /// Last trade price via `GetLastPrices` (not the close of the last 1-min
    /// candle: no candle off-session means no price at all).
    ///
    /// `instrument_id` must be a figi, instrument_uid or `ticker_classCode`.
    /// A zero/absent price is an error — callers skip the instrument instead of
    /// sizing orders off 0.
    pub async fn get_last_price(&self, instrument_id: &str) -> Result<f64> {
        #[allow(deprecated)]
        let request = GetLastPricesRequest {
            figi: vec![],
            instrument_id: vec![instrument_id.to_string()],
            last_price_type: LastPriceType::LastPriceExchange as i32,
            instrument_status: None,
        };
        let response = self.sdk.market_data().get_last_prices(request).await?;
        let price = response
            .into_inner()
            .last_prices
            .first()
            .map(|lp| extract_price(&lp.price))
            .transpose()?
            .unwrap_or(0.0);
        if price > 0.0 {
            Ok(price)
        } else {
            anyhow::bail!("No last price for instrument: {}", instrument_id)
        }
    }
}

/// Extract price from Quotation
pub fn extract_price(quotation: &Option<t_invest_sdk::api::Quotation>) -> Result<f64> {
    match quotation {
        Some(q) => {
            let price = q.units as f64 + (q.nano as f64 / 1_000_000_000.0);
            Ok(price)
        }
        None => Ok(0.0),
    }
}

/// Longest period one `GetCandles` call accepts for `interval` (API docs).
fn max_period(interval: CandleInterval) -> Duration {
    use CandleInterval as I;
    match interval {
        I::CandleInterval5Sec | I::CandleInterval10Sec => Duration::minutes(200),
        I::CandleInterval30Sec => Duration::hours(20),
        I::CandleInterval1Min | I::CandleInterval2Min | I::CandleInterval3Min | I::Unspecified => {
            Duration::days(1)
        }
        I::CandleInterval5Min | I::CandleInterval10Min => Duration::weeks(1),
        I::CandleInterval15Min | I::CandleInterval30Min => Duration::weeks(3),
        I::Hour | I::CandleInterval2Hour | I::CandleInterval4Hour => Duration::days(90),
        I::Day => Duration::days(365 * 6),
        I::Week => Duration::days(365 * 5),
        I::Month => Duration::days(365 * 10),
    }
}

/// Split `[from, to)` into consecutive windows no longer than `max`.
fn windows(
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    max: Duration,
) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    let mut out = Vec::new();
    let mut start = from;
    while start < to {
        let end = (start + max).min(to);
        out.push((start, end));
        start = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candle_windows_respect_the_api_period_cap() {
        let to = Utc::now();
        let from = to - Duration::days(30);
        let w = windows(from, to, max_period(CandleInterval::CandleInterval5Min));
        // 30 days of 5-min candles = 5 weekly calls, contiguous and capped.
        assert_eq!(w.len(), 5);
        assert_eq!((w[0].0, w[4].1), (from, to));
        assert!(w.windows(2).all(|p| p[0].1 == p[1].0));
        assert!(w.iter().all(|(s, e)| *e - *s <= Duration::weeks(1)));
        // A short window is a single call; an empty one makes none.
        assert_eq!(
            windows(from, from + Duration::hours(1), Duration::weeks(1)).len(),
            1
        );
        assert!(windows(to, to, Duration::weeks(1)).is_empty());
    }

    #[test]
    fn test_extract_price() {
        let quotation = Some(t_invest_sdk::api::Quotation {
            units: 100,
            nano: 500_000_000,
        });

        let price = extract_price(&quotation).unwrap();
        assert!((price - 100.5).abs() < 0.001);
    }

    #[test]
    fn test_extract_price_zero() {
        let price = extract_price(&None).unwrap();
        assert_eq!(price, 0.0);
    }
}

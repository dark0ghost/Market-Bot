use crate::core::OrderAction;
use crate::execution::position_manager::OrderResult;
use crate::provider::ExecutionProvider;
use anyhow::Result;
use chrono::Utc;

pub struct TwapExecutor<E: ExecutionProvider> {
    executor: E,
    total_quantity: i32,
    num_slices: u32,
    interval_secs: u64,
    direction: OrderAction,
    figi: String,
}

impl<E: ExecutionProvider> TwapExecutor<E> {
    pub fn new(
        executor: E,
        figi: String,
        total_quantity: i32,
        num_slices: u32,
        duration_minutes: u64,
        direction: OrderAction,
    ) -> Self {
        // A zero slice count comes from config; clamp instead of dividing by zero.
        let num_slices = num_slices.max(1);
        let interval_secs = (duration_minutes * 60) / num_slices as u64;
        TwapExecutor {
            executor,
            total_quantity,
            num_slices,
            interval_secs,
            direction,
            figi,
        }
    }

    pub async fn execute(&self) -> Result<Vec<OrderResult>> {
        let slice_size = self.total_quantity / self.num_slices as i32;
        let mut results = Vec::new();

        for i in 0..self.num_slices {
            let adjusted = if i == self.num_slices - 1 {
                self.total_quantity - slice_size * (self.num_slices as i32 - 1)
            } else {
                slice_size
            };

            if adjusted <= 0 {
                continue;
            }

            let start = Utc::now();
            let result = self
                .executor
                .place_market_order(&self.figi, self.direction.clone(), adjusted)
                .await?;
            results.push(result);

            let elapsed = Utc::now() - start;
            if elapsed.num_seconds() < self.interval_secs as i64 {
                tokio::time::sleep(
                    std::time::Duration::from_secs(self.interval_secs) - elapsed.to_std()?,
                )
                .await;
            }
        }

        Ok(results)
    }
}

pub struct VwapExecutor<E: ExecutionProvider> {
    executor: E,
    total_quantity: i32,
    figi: String,
    direction: OrderAction,
}

impl<E: ExecutionProvider> VwapExecutor<E> {
    pub fn new(executor: E, figi: String, total_quantity: i32, direction: OrderAction) -> Self {
        VwapExecutor {
            executor,
            total_quantity,
            figi,
            direction,
        }
    }

    pub async fn execute(&self, price_schedule: &[f64]) -> Result<Vec<OrderResult>> {
        if price_schedule.is_empty() {
            return Ok(Vec::new());
        }
        let slice_size = self.total_quantity / price_schedule.len() as i32;
        let mut results = Vec::new();

        for (i, &price) in price_schedule.iter().enumerate() {
            let adjusted = if i == price_schedule.len() - 1 {
                self.total_quantity - slice_size * (price_schedule.len() as i32 - 1)
            } else {
                slice_size
            };

            if adjusted <= 0 {
                continue;
            }

            let result = self
                .executor
                .place_limit_order(&self.figi, self.direction.clone(), adjusted, price)
                .await?;
            results.push(result);

            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        }

        Ok(results)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::OrderStatus;
    use std::sync::Mutex;

    /// Records every slice the algorithm sends, so the tests can assert on the
    /// split instead of on wall-clock behaviour.
    #[derive(Default)]
    struct RecordingProvider {
        market: Mutex<Vec<i32>>,
        limit: Mutex<Vec<(i32, f64)>>,
    }

    impl RecordingProvider {
        fn market_slices(&self) -> Vec<i32> {
            self.market.lock().expect("not poisoned").clone()
        }

        fn limit_slices(&self) -> Vec<(i32, f64)> {
            self.limit.lock().expect("not poisoned").clone()
        }
    }

    impl ExecutionProvider for &RecordingProvider {
        async fn place_limit_order(
            &self,
            figi: &str,
            action: OrderAction,
            quantity: i32,
            price: f64,
        ) -> Result<OrderResult> {
            self.limit
                .lock()
                .expect("not poisoned")
                .push((quantity, price));
            Ok(OrderResult {
                order_id: format!("limit_{}", quantity),
                figi: figi.to_string(),
                action,
                quantity,
                price: Some(price),
                status: OrderStatus::New,
                created_at: Utc::now(),
                message: "recorded".to_string(),
            })
        }

        async fn place_market_order(
            &self,
            figi: &str,
            action: OrderAction,
            quantity: i32,
        ) -> Result<OrderResult> {
            self.market.lock().expect("not poisoned").push(quantity);
            Ok(OrderResult {
                order_id: format!("market_{}", quantity),
                figi: figi.to_string(),
                action,
                quantity,
                price: None,
                status: OrderStatus::New,
                created_at: Utc::now(),
                message: "recorded".to_string(),
            })
        }

        async fn get_orders(&self) -> Result<Vec<OrderResult>> {
            Ok(vec![])
        }
    }

    #[tokio::test(start_paused = true)]
    async fn twap_splits_evenly_when_divisible() {
        let provider = RecordingProvider::default();
        let twap = TwapExecutor::new(&provider, "SBER".to_string(), 100, 4, 10, OrderAction::Buy);

        let results = twap.execute().await.unwrap();
        assert_eq!(provider.market_slices(), vec![25, 25, 25, 25]);
        assert_eq!(results.len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn twap_puts_the_remainder_into_the_last_slice() {
        let provider = RecordingProvider::default();
        let twap = TwapExecutor::new(&provider, "SBER".to_string(), 100, 3, 3, OrderAction::Buy);

        twap.execute().await.unwrap();
        let slices = provider.market_slices();
        assert_eq!(slices, vec![33, 33, 34]);
        assert_eq!(slices.iter().sum::<i32>(), 100, "no quantity may be lost");
    }

    #[tokio::test(start_paused = true)]
    async fn twap_skips_empty_slices_but_still_sends_everything() {
        let provider = RecordingProvider::default();
        let twap = TwapExecutor::new(&provider, "SBER".to_string(), 2, 5, 5, OrderAction::Sell);

        twap.execute().await.unwrap();
        assert_eq!(provider.market_slices(), vec![2]);
    }

    #[tokio::test(start_paused = true)]
    async fn twap_clamps_zero_slices_to_a_single_order() {
        let provider = RecordingProvider::default();
        let twap = TwapExecutor::new(&provider, "SBER".to_string(), 7, 0, 1, OrderAction::Buy);

        twap.execute().await.unwrap();
        assert_eq!(provider.market_slices(), vec![7]);
    }

    #[tokio::test(start_paused = true)]
    async fn twap_sends_nothing_for_a_zero_order() {
        let provider = RecordingProvider::default();
        let twap = TwapExecutor::new(&provider, "SBER".to_string(), 0, 3, 3, OrderAction::Buy);

        assert!(twap.execute().await.unwrap().is_empty());
        assert!(provider.market_slices().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn vwap_follows_the_price_schedule() {
        let provider = RecordingProvider::default();
        let vwap = VwapExecutor::new(&provider, "SBER".to_string(), 10, OrderAction::Buy);

        vwap.execute(&[100.0, 101.0, 102.0]).await.unwrap();
        let slices = provider.limit_slices();
        assert_eq!(slices, vec![(3, 100.0), (3, 101.0), (4, 102.0)]);
        assert_eq!(slices.iter().map(|(q, _)| q).sum::<i32>(), 10);
    }

    #[tokio::test(start_paused = true)]
    async fn vwap_without_a_schedule_does_nothing() {
        let provider = RecordingProvider::default();
        let vwap = VwapExecutor::new(&provider, "SBER".to_string(), 10, OrderAction::Buy);

        assert!(vwap.execute(&[]).await.unwrap().is_empty());
        assert!(provider.limit_slices().is_empty());
    }
}

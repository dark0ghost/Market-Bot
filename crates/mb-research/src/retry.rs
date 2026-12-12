//! Bounded retries with exponential backoff for research sources.
//!
//! Plan 08 reliability item: one flaky Perplexica/Ollama call must not throw
//! the whole research round away. Attempts and the initial backoff come from
//! `[perplexica].retry_attempts` / `retry_backoff_ms`; the delay doubles on
//! every retry and is capped so a broken source cannot stall a tick.

use anyhow::Result;
use std::future::Future;
use std::time::Duration;

/// Upper bound for a single backoff sleep. A dead source should surface as a
/// failure quickly; the daily budget gate handles the "too many attempts" side.
const MAX_BACKOFF: Duration = Duration::from_secs(8);

/// Run `op` up to `attempts` times (at least once), sleeping with exponential
/// backoff between failures and returning the last error.
pub async fn retry_async<T, F, Fut>(
    attempts: u32,
    backoff_ms: u64,
    label: &str,
    mut op: F,
) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let attempts = attempts.max(1);
    let mut delay = Duration::from_millis(backoff_ms.max(1));
    let mut last: Option<anyhow::Error> = None;

    for attempt in 1..=attempts {
        match op().await {
            Ok(value) => return Ok(value),
            Err(e) => {
                log::warn!("{label}: attempt {attempt}/{attempts} failed: {e:#}");
                last = Some(e);
                if attempt < attempts {
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(MAX_BACKOFF);
                }
            }
        }
    }

    Err(last.expect("attempts is at least 1"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[tokio::test]
    async fn succeeds_on_the_first_attempt_without_sleeping() {
        let calls = AtomicU32::new(0);
        let value = retry_async(3, 1, "test", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(42)
        })
        .await
        .expect("first attempt succeeds");
        assert_eq!(value, 42);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retries_a_transient_failure() {
        let calls = AtomicU32::new(0);
        let value = retry_async(3, 1, "test", || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            async move {
                if n == 0 {
                    Err(anyhow::anyhow!("transient"))
                } else {
                    Ok::<_, anyhow::Error>("ok")
                }
            }
        })
        .await
        .expect("second attempt succeeds");
        assert_eq!(value, "ok");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn returns_the_last_error_after_all_attempts() {
        let calls = AtomicU32::new(0);
        let err = retry_async(2, 1, "test", || {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            async move { Err::<(), _>(anyhow::anyhow!("failure #{n}")) }
        })
        .await
        .expect_err("all attempts fail");
        assert_eq!(err.to_string(), "failure #1");
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn zero_attempts_still_runs_once() {
        let calls = AtomicU32::new(0);
        let _ = retry_async(0, 1, "test", || async {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, anyhow::Error>(())
        })
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}

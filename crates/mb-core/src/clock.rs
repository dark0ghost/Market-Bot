//! Trading-time source (plan 09, stage D).
//!
//! Trading decisions depend on wall-clock time in a few load-bearing places —
//! the MSK day of the daily-loss anchor, the MOEX session gate, the
//! `opened_at` of a tracked position and the client order ids. Reading
//! `Utc::now()` inline there makes the day-boundary behavior untestable (a
//! daily breaker that resets at MSK midnight cannot be exercised at 23:59).
//! Everything trading-related takes a [`Clock`] instead; production wires
//! [`SystemClock`], tests freeze it with [`FixedClock`].

use chrono::{DateTime, Utc};
use std::sync::Mutex;

/// The time a trading decision happens at.
pub trait Clock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

/// The real wall clock; the production [`Clock`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// A frozen clock for tests: starts at a fixed instant and only moves when
/// [`FixedClock::advance`] says so, so a test can walk right up to a day or
/// session boundary and step over it.
#[derive(Debug)]
pub struct FixedClock {
    current: Mutex<DateTime<Utc>>,
}

impl FixedClock {
    pub fn at(instant: DateTime<Utc>) -> Self {
        FixedClock {
            current: Mutex::new(instant),
        }
    }

    /// Move the clock forward; a negative duration is rejected — time does
    /// not run backwards for trading code.
    pub fn advance(&self, step: chrono::Duration) {
        assert!(step > chrono::Duration::zero(), "time moves forward only");
        *self.current.lock().unwrap() += step;
    }
}

impl Clock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        *self.current.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn fixed_clock_stands_still_until_advanced() {
        let start = Utc.with_ymd_and_hms(2026, 12, 31, 20, 59, 0).unwrap();
        let clock = FixedClock::at(start);
        assert_eq!(clock.now(), start);
        clock.advance(chrono::Duration::minutes(1));
        assert_eq!(clock.now(), start + chrono::Duration::minutes(1));
    }

    #[test]
    #[should_panic(expected = "time moves forward only")]
    fn fixed_clock_never_runs_backwards() {
        let clock = FixedClock::at(Utc.with_ymd_and_hms(2026, 12, 31, 0, 0, 0).unwrap());
        clock.advance(chrono::Duration::seconds(-1));
    }
}

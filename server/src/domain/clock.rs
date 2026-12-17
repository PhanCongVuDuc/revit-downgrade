//! Time source abstraction so expiry logic can be tested without sleeping.

use chrono::{DateTime, Utc};
use std::sync::Mutex;
use std::time::Duration;

/// Port providing the current UTC timestamp.
pub trait Clock: Send + Sync {
    /// Returns the current UTC time.
    fn now(&self) -> DateTime<Utc>;
}

/// Production clock backed by the system wall clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// Deterministic clock that only moves when explicitly advanced.
pub struct ManualClock {
    now: Mutex<DateTime<Utc>>,
}

impl ManualClock {
    /// Creates a manual clock starting at `start`.
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            now: Mutex::new(start),
        }
    }

    /// Advances the clock forward by `d`.
    pub fn advance(&self, d: Duration) {
        let mut guard = self.now.lock().unwrap_or_else(|e| e.into_inner());
        let delta = chrono::Duration::from_std(d).unwrap_or(chrono::Duration::MAX);
        *guard += delta;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> DateTime<Utc> {
        *self.now.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn manual_clock_advances() {
        let c = ManualClock::new(chrono::DateTime::from_timestamp(1_000, 0).unwrap());
        let t0 = c.now();
        c.advance(Duration::from_secs(90));
        assert_eq!((c.now() - t0).num_seconds(), 90);
    }

    #[test]
    fn system_clock_is_recent() {
        let d = (chrono::Utc::now() - SystemClock.now()).num_seconds().abs();
        assert!(d < 5);
    }
}

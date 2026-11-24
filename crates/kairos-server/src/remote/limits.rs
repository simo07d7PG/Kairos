//! Rate limits and lockouts for the remote listener. Pure data structures: callers pass the
//! current time, so tests do not sleep.

use std::{
    collections::HashMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// Keeps the maps from growing without bound when many addresses probe the listener.
const MAX_ENTRIES: usize = 4096;

/// A token bucket per key: `capacity` requests at once, refilled at `per_second`.
pub(crate) struct RateLimiter {
    capacity: f64,
    per_second: f64,
    buckets: Mutex<HashMap<String, (f64, Instant)>>,
}

impl RateLimiter {
    pub(crate) fn new(capacity: u32, per_second: f64) -> Self {
        Self { capacity: f64::from(capacity), per_second, buckets: Mutex::default() }
    }

    /// Takes one token for `key`, or says how long until one is available.
    pub(crate) fn take(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let mut buckets = self.buckets.lock().unwrap_or_else(PoisonError::into_inner);
        if buckets.len() >= MAX_ENTRIES {
            // Full buckets carry no information; forget them.
            let full = self.capacity;
            let rate = self.per_second;
            buckets.retain(|_, (tokens, last)| {
                *tokens + now.saturating_duration_since(*last).as_secs_f64() * rate < full
            });
        }
        let entry = buckets.entry(key.to_owned()).or_insert((self.capacity, now));
        let elapsed = now.saturating_duration_since(entry.1).as_secs_f64();
        entry.0 = (entry.0 + elapsed * self.per_second).min(self.capacity);
        entry.1 = now;
        if entry.0 >= 1.0 {
            entry.0 -= 1.0;
            Ok(())
        } else {
            Err(Duration::from_secs_f64((1.0 - entry.0) / self.per_second))
        }
    }
}

struct Entry {
    failures: u32,
    since: Instant,
    locked_until: Option<Instant>,
}

/// Counts failures per key; `max_failures` within `window` lock the key for `lock`.
pub(crate) struct Lockout {
    max_failures: u32,
    window: Duration,
    lock: Duration,
    entries: Mutex<HashMap<String, Entry>>,
}

impl Lockout {
    pub(crate) fn new(max_failures: u32, window: Duration, lock: Duration) -> Self {
        Self { max_failures, window, lock, entries: Mutex::default() }
    }

    /// Whether `key` may try; otherwise how long it stays locked.
    pub(crate) fn check(&self, key: &str, now: Instant) -> Result<(), Duration> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        match entries.get(key).and_then(|entry| entry.locked_until) {
            Some(until) if until > now => Err(until - now),
            _ => Ok(()),
        }
    }

    /// Records a failure. Returns true when this one locked the key.
    pub(crate) fn fail(&self, key: &str, now: Instant) -> bool {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if entries.len() >= MAX_ENTRIES {
            let window = self.window;
            entries.retain(|_, entry| {
                entry.locked_until.is_some_and(|until| until > now)
                    || now.saturating_duration_since(entry.since) < window
            });
        }
        let entry = entries.entry(key.to_owned()).or_insert(Entry {
            failures: 0,
            since: now,
            locked_until: None,
        });
        if entry.locked_until.is_some_and(|until| until <= now)
            || now.saturating_duration_since(entry.since) > self.window
        {
            *entry = Entry { failures: 0, since: now, locked_until: None };
        }
        entry.failures += 1;
        if entry.failures >= self.max_failures && entry.locked_until.is_none() {
            entry.locked_until = Some(now + self.lock);
            return true;
        }
        false
    }

    pub(crate) fn clear(&self, key: &str) {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner).remove(key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bucket_allows_a_burst_then_refills() {
        let limiter = RateLimiter::new(3, 1.0);
        let start = Instant::now();
        for _ in 0..3 {
            assert!(limiter.take("a", start).is_ok());
        }
        let wait = limiter.take("a", start).expect_err("empty");
        assert!(wait <= Duration::from_secs(1));
        // Another key is unaffected.
        assert!(limiter.take("b", start).is_ok());
        assert!(limiter.take("a", start + Duration::from_millis(1100)).is_ok());
        assert!(limiter.take("a", start + Duration::from_millis(1100)).is_err());
    }

    #[test]
    fn repeated_failures_lock_a_key_for_a_while() {
        let lockout = Lockout::new(3, Duration::from_secs(60), Duration::from_secs(600));
        let start = Instant::now();
        assert!(!lockout.fail("x", start));
        assert!(!lockout.fail("x", start));
        assert!(lockout.check("x", start).is_ok());
        assert!(lockout.fail("x", start));
        let left = lockout.check("x", start + Duration::from_secs(10)).expect_err("locked");
        assert!(left > Duration::from_secs(500));
        assert!(lockout.check("y", start).is_ok());
        assert!(lockout.check("x", start + Duration::from_secs(601)).is_ok());
        // After the lock ends the count starts again.
        assert!(!lockout.fail("x", start + Duration::from_secs(601)));
        lockout.clear("x");
        assert!(lockout.check("x", start).is_ok());
    }

    #[test]
    fn old_failures_do_not_add_up() {
        let lockout = Lockout::new(2, Duration::from_secs(10), Duration::from_secs(60));
        let start = Instant::now();
        assert!(!lockout.fail("x", start));
        assert!(!lockout.fail("x", start + Duration::from_secs(30)));
        assert!(lockout.check("x", start + Duration::from_secs(30)).is_ok());
    }
}

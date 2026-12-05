//! Sign-in throttling: failed sign-ins per key (a username from one address, an address, a
//! username from anywhere), each failure past the limit making the next attempt wait twice as
//! long, up to the lockout's length.
//!
//! The waits fall on whoever keeps failing. A stranger guessing someone's password slows down
//! their own attempts from their own address, not the account's owner at theirs. Across
//! addresses a username has a higher limit (against guessing from many addresses at once), and an
//! address that has signed in to it before is exempt from it, so the owner still gets in.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Default failed sign-ins allowed per username from one address before attempts are delayed.
pub const MAX_FAILURES: u32 = 5;
/// Default failed sign-ins allowed per client address, across usernames: enough for a household
/// behind one router to mistype, too few to try many names.
pub const MAX_FAILURES_PER_IP: u32 = 20;
/// The longest wait, and how long a key must go without failing to be forgotten.
pub const LOCKOUT_WINDOW: Duration = Duration::from_secs(300);
/// A username's limit across every address, as a multiple of its limit from one address.
pub(crate) const ACROSS_ADDRESSES: u32 = 10;
/// Keys kept before the ones quiet for a whole window are dropped.
const KEPT: usize = 10_000;

/// One key's failures: how many in a row, and when the last was.
#[derive(Debug, Clone, Copy)]
struct Failures {
    count: u32,
    last: Instant,
}

/// Counts failed sign-ins per key and delays a key's attempts once it has failed too often: the
/// first attempt after the limit waits 2 s, each failure after that doubles it, up to the
/// window. A key that goes a whole window without failing is forgotten. In memory: a restart
/// forgets, which is fine for slowing down guessing on a home server.
#[derive(Debug)]
pub struct LoginThrottle {
    failures: Mutex<HashMap<String, Failures>>,
    max_failures: u32,
    window: Duration,
}

impl Default for LoginThrottle {
    fn default() -> Self {
        Self::new(MAX_FAILURES, LOCKOUT_WINDOW)
    }
}

impl LoginThrottle {
    /// `max_failures` of 0 turns the throttle off.
    pub fn new(max_failures: u32, window: Duration) -> Self {
        Self { failures: Mutex::default(), max_failures, window }
    }

    fn key(key: &str) -> String {
        key.trim().to_lowercase()
    }

    /// How long a key that has failed `count` times in a row waits after its last failure.
    fn delay(&self, count: u32) -> Duration {
        if self.max_failures == 0 || count < self.max_failures {
            return Duration::ZERO;
        }
        let doublings = (count - self.max_failures).min(16);
        Duration::from_secs(2u64 << doublings).min(self.window)
    }

    /// `Err(seconds to wait)` if this key must wait before its next attempt.
    pub fn check(&self, key: &str, now: Instant) -> Result<(), u64> {
        let map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        let Some(f) = map.get(&Self::key(key)) else { return Ok(()) };
        let since = now.saturating_duration_since(f.last);
        let delay = self.delay(f.count);
        if since < delay { Err((delay - since).as_secs().max(1)) } else { Ok(()) }
    }

    pub fn failed(&self, key: &str, now: Instant) {
        let mut map = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(Self::key(key)).or_insert(Failures { count: 0, last: now });
        if now.saturating_duration_since(entry.last) >= self.window {
            entry.count = 0;
        }
        entry.count = entry.count.saturating_add(1);
        entry.last = now;
        if map.len() > KEPT {
            let window = self.window;
            map.retain(|_, f| now.saturating_duration_since(f.last) < window);
        }
    }

    pub fn succeeded(&self, key: &str) {
        self.failures.lock().unwrap_or_else(|e| e.into_inner()).remove(&Self::key(key));
    }
}

/// The addresses each username has signed in from (since the server started), which its
/// across-addresses limit does not slow down.
#[derive(Debug, Default)]
pub(crate) struct KnownAddresses(Mutex<HashSet<(String, String)>>);

impl KnownAddresses {
    pub(crate) fn contains(&self, username: &str, address: &str) -> bool {
        let set = self.0.lock().unwrap_or_else(|e| e.into_inner());
        set.contains(&(LoginThrottle::key(username), address.to_owned()))
    }

    pub(crate) fn add(&self, username: &str, address: &str) {
        let mut set = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if set.len() >= KEPT {
            set.clear();
        }
        set.insert((LoginThrottle::key(username), address.to_owned()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_a_key_more_with_each_failure_past_the_limit() {
        let t = LoginThrottle::default();
        let now = Instant::now();
        for _ in 0..MAX_FAILURES - 1 {
            t.failed("bruce", now);
            assert!(t.check("Bruce", now).is_ok(), "under the limit, no wait");
        }
        t.failed("bruce", now);
        assert_eq!(t.check("BRUCE ", now), Err(2));
        assert!(t.check("bruce", now + Duration::from_secs(2)).is_ok(), "the wait passes");
        t.failed("bruce", now);
        assert_eq!(t.check("bruce", now), Err(4), "and doubles");
        for _ in 0..20 {
            t.failed("bruce", now);
        }
        assert_eq!(t.check("bruce", now), Err(LOCKOUT_WINDOW.as_secs()), "up to the window");
        assert!(t.check("someone-else", now).is_ok(), "per key");
        t.succeeded("bruce");
        assert!(t.check("bruce", now).is_ok(), "success clears it");
    }

    #[test]
    fn a_key_quiet_for_a_window_starts_again() {
        let t = LoginThrottle::default();
        let now = Instant::now();
        for _ in 0..MAX_FAILURES {
            t.failed("a", now);
        }
        let later = now + LOCKOUT_WINDOW;
        t.failed("a", later);
        assert!(t.check("a", later).is_ok(), "one failure after a quiet window: no wait");
    }

    #[test]
    fn the_throttle_is_configurable() {
        let now = Instant::now();
        let strict = LoginThrottle::new(1, Duration::from_secs(60));
        strict.failed("a", now);
        assert_eq!(strict.check("a", now), Err(2));
        for _ in 0..10 {
            strict.failed("a", now);
        }
        assert_eq!(strict.check("a", now), Err(60));
        let off = LoginThrottle::new(0, Duration::from_secs(60));
        for _ in 0..100 {
            off.failed("a", now);
        }
        assert!(off.check("a", now).is_ok(), "0 turns it off");
    }

    #[test]
    fn remembers_where_a_username_signed_in() {
        let known = KnownAddresses::default();
        known.add("Bruce", "192.0.2.1");
        assert!(known.contains("bruce", "192.0.2.1"));
        assert!(!known.contains("bruce", "192.0.2.2"));
        assert!(!known.contains("alfred", "192.0.2.1"));
    }
}

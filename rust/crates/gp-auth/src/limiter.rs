//! Limits wrong sign-in guesses, as the Node panel's `middleware/loginLimiter.js` does. In memory, counted
//! per address and per account over a 10 minute window, so one machine cannot try many accounts and many
//! machines cannot try one account. A restart forgetting a lockout is accepted on a LAN tool.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

/// How long a failure counts for, in milliseconds.
pub const WINDOW_MS: u64 = 10 * 60 * 1000;

/// Failures on one account before further attempts on it are refused. Same as Node's default.
pub const DEFAULT_MAX_PER_ACCOUNT: u32 = 8;

/// Failures from one address before further attempts from it are refused. Same as Node's default.
pub const DEFAULT_MAX_PER_ADDRESS: u32 = 30;

/// Once more than this many keys are held, expired ones are dropped, so cycling usernames cannot grow the map forever.
const MAX_TRACKED: usize = 2000;

#[derive(Debug, Clone, Copy)]
struct Entry {
    count: u32,
    since: u64,
}

/// Counts failed sign-ins by address and by account, and says how long to wait once a limit is reached.
#[derive(Debug)]
pub struct LoginLimiter {
    max_per_account: u32,
    max_per_address: u32,
    failures: Mutex<HashMap<String, Entry>>,
}

impl LoginLimiter {
    /// A limiter that refuses an account after `max_per_account` failures and an address after `max_per_address`.
    pub fn new(max_per_account: u32, max_per_address: u32) -> LoginLimiter {
        LoginLimiter {
            max_per_account,
            max_per_address,
            failures: Mutex::new(HashMap::new()),
        }
    }

    /// `Some(seconds)` when a sign-in from `ip` for `account` must wait that many seconds, otherwise `None`.
    /// The account is compared ignoring case.
    pub fn check(&self, ip: &str, account: &str) -> Option<u64> {
        self.check_at(now_ms(), ip, account)
    }

    /// Records one failed sign-in from `ip` for `account`.
    pub fn record_failure(&self, ip: &str, account: &str) {
        self.record_failure_at(now_ms(), ip, account);
    }

    /// Forgets the failures on `account` after a successful sign-in. Failures from addresses are kept.
    pub fn clear(&self, account: &str) {
        self.lock().remove(&account_key(account));
    }

    /// [`LoginLimiter::check`] at a given time in milliseconds since the Unix epoch.
    pub fn check_at(&self, now_ms: u64, ip: &str, account: &str) -> Option<u64> {
        let failures = self.lock();
        let wait_ip = retry_after(&failures, &ip_key(ip), self.max_per_address, now_ms);
        let wait_account = retry_after(
            &failures,
            &account_key(account),
            self.max_per_account,
            now_ms,
        );
        let wait = wait_ip.max(wait_account);
        (wait > 0).then_some(wait)
    }

    /// [`LoginLimiter::record_failure`] at a given time in milliseconds since the Unix epoch.
    pub fn record_failure_at(&self, now_ms: u64, ip: &str, account: &str) {
        let mut failures = self.lock();
        bump(&mut failures, ip_key(ip), now_ms);
        bump(&mut failures, account_key(account), now_ms);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.failures.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn ip_key(ip: &str) -> String {
    format!("ip:{ip}")
}

fn account_key(account: &str) -> String {
    format!("acct:{}", account.to_lowercase())
}

fn expired(since: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(since) > WINDOW_MS
}

fn bump(failures: &mut HashMap<String, Entry>, key: String, now_ms: u64) {
    match failures.get(&key).copied() {
        Some(entry) if !expired(entry.since, now_ms) => {
            failures.insert(
                key,
                Entry {
                    count: entry.count.saturating_add(1),
                    since: entry.since,
                },
            );
        }
        _ => {
            failures.insert(
                key,
                Entry {
                    count: 1,
                    since: now_ms,
                },
            );
        }
    }
    if failures.len() > MAX_TRACKED {
        failures.retain(|_, entry| !expired(entry.since, now_ms));
    }
}

/// Whole seconds (rounded up) until `key` may try again, or 0 if it is under `max` or its window has passed.
fn retry_after(failures: &HashMap<String, Entry>, key: &str, max: u32, now_ms: u64) -> u64 {
    match failures.get(key) {
        Some(entry) if entry.count >= max => WINDOW_MS
            .saturating_sub(now_ms.saturating_sub(entry.since))
            .div_ceil(1000),
        _ => 0,
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    const T0: u64 = 1_000_000_000;

    fn limiter() -> LoginLimiter {
        LoginLimiter::new(DEFAULT_MAX_PER_ACCOUNT, DEFAULT_MAX_PER_ADDRESS)
    }

    #[test]
    fn account_locks_at_eighth_failure() {
        let l = limiter();
        for _ in 0..7 {
            l.record_failure_at(T0, "10.0.0.1", "alice");
        }
        assert_eq!(l.check_at(T0, "10.0.0.2", "alice"), None);
        l.record_failure_at(T0, "10.0.0.1", "alice");
        assert_eq!(l.check_at(T0, "10.0.0.2", "alice"), Some(600));
    }

    #[test]
    fn address_locks_at_thirtieth_failure_across_accounts() {
        let l = limiter();
        for i in 0..29 {
            l.record_failure_at(T0, "10.0.0.1", &format!("user{i}"));
        }
        assert_eq!(l.check_at(T0, "10.0.0.1", "fresh"), None);
        l.record_failure_at(T0, "10.0.0.1", "user29");
        assert_eq!(l.check_at(T0, "10.0.0.1", "fresh"), Some(600));
        // Another address is not affected.
        assert_eq!(l.check_at(T0, "10.0.0.2", "fresh"), None);
    }

    #[test]
    fn account_limit_applies_from_any_address() {
        let l = limiter();
        for i in 0..8 {
            l.record_failure_at(T0, &format!("10.0.0.{i}"), "alice");
        }
        assert_eq!(l.check_at(T0, "192.168.1.9", "ALICE"), Some(600));
        assert_eq!(l.check_at(T0, "192.168.1.9", "bob"), None);
    }

    #[test]
    fn window_expires() {
        let l = limiter();
        for _ in 0..8 {
            l.record_failure_at(T0, "10.0.0.1", "alice");
        }
        assert_eq!(l.check_at(T0, "10.0.0.1", "alice"), Some(600));
        assert_eq!(l.check_at(T0 + WINDOW_MS - 1, "10.0.0.1", "alice"), Some(1));
        assert_eq!(l.check_at(T0 + WINDOW_MS, "10.0.0.1", "alice"), None);
        // After the window, a new failure starts the count again rather than adding to the old one.
        l.record_failure_at(T0 + WINDOW_MS, "10.0.0.1", "alice");
        for _ in 0..6 {
            l.record_failure_at(T0 + WINDOW_MS, "10.0.0.1", "alice");
        }
        assert_eq!(l.check_at(T0 + WINDOW_MS, "10.0.0.1", "alice"), None);
    }

    #[test]
    fn retry_after_rounds_up_to_whole_seconds() {
        let l = limiter();
        for _ in 0..8 {
            l.record_failure_at(T0, "10.0.0.1", "alice");
        }
        assert_eq!(l.check_at(T0 + 1, "10.0.0.1", "alice"), Some(600));
        assert_eq!(l.check_at(T0 + 1_500, "10.0.0.1", "alice"), Some(599));
    }

    #[test]
    fn clear_forgets_only_that_account() {
        let l = limiter();
        for _ in 0..8 {
            l.record_failure_at(T0, "10.0.0.1", "Alice");
        }
        for i in 0..30 {
            l.record_failure_at(T0, "10.0.0.3", &format!("third{i}"));
        }
        assert_eq!(l.check_at(T0, "10.0.0.9", "alice"), Some(600));
        l.clear("alice");
        assert_eq!(l.check_at(T0, "10.0.0.9", "alice"), None);
        // The address failures are kept, so 10.0.0.3 is still refused.
        assert_eq!(l.check_at(T0, "10.0.0.3", "newcomer"), Some(600));
    }

    #[test]
    fn map_is_pruned_past_2000_keys() {
        let l = limiter();
        for i in 0..2001 {
            l.record_failure_at(T0, "10.0.0.1", &format!("acct{i}"));
        }
        assert!(l.lock().len() > MAX_TRACKED);
        // Well after the window, the next failure drops every expired key.
        l.record_failure_at(T0 + WINDOW_MS + 1, "10.0.0.1", "later");
        assert_eq!(l.lock().len(), 2);
    }
}

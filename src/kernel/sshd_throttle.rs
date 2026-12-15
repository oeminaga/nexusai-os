//! SSH authentication throttle — pure per-IP failure accounting.
//!
//! Split out of sshd.rs on 2026-09-29 (CI gap plan Task 12,
//! testing-ci-release-v04): SECURITY.md puts SSH brute force in scope, yet
//! the policy was "verified" only by grepping sshd.rs for its constants.  No
//! kernel dependencies — the caller passes `now_sec` — so
//! `tests/kernel_unit_tests.rs` mounts it directly.  Semantics are unchanged:
//! `AUTH_MAX_FAILURES` failures inside `AUTH_FAIL_WINDOW_SECS` block the source
//! IP for `AUTH_LOCKOUT_SECS`; a full table evicts the stalest window.
//! Controls: HIPAA §164.308(a)(5)(ii)(C), IEC 81001-5-1 §5.4.2, UCF AC-007.

pub const AUTH_THROTTLE_SLOTS: usize = 16;
pub const AUTH_FAIL_WINDOW_SECS: u64 = 300;
pub const AUTH_LOCKOUT_SECS: u64 = 300;
pub const AUTH_MAX_FAILURES: u8 = 3;

#[derive(Copy, Clone)]
pub struct AuthThrottleEntry {
    pub used: bool,
    pub ip: [u8; 4],
    pub fail_count: u8,
    pub window_start_sec: u64,
    pub blocked_until_sec: u64,
}

impl AuthThrottleEntry {
    pub const fn empty() -> Self {
        Self {
            used: false,
            ip: [0; 4],
            fail_count: 0,
            window_start_sec: 0,
            blocked_until_sec: 0,
        }
    }
}

/// Operator-visible row (`sshd throttle list`).
#[derive(Copy, Clone)]
pub struct AuthThrottleSnapshot {
    pub ip: [u8; 4],
    pub fail_count: u8,
    pub blocked_remaining_secs: u64,
}

#[derive(Copy, Clone)]
pub struct AuthThrottle {
    entries: [AuthThrottleEntry; AUTH_THROTTLE_SLOTS],
}

impl AuthThrottle {
    pub const fn new() -> Self {
        Self {
            entries: [AuthThrottleEntry::empty(); AUTH_THROTTLE_SLOTS],
        }
    }

    fn find_or_allocate(&mut self, ip: [u8; 4], now_sec: u64) -> &mut AuthThrottleEntry {
        if let Some(existing) = self.entries.iter().position(|e| e.used && e.ip == ip) {
            return &mut self.entries[existing];
        }
        let target = if let Some(free) = self.entries.iter().position(|e| !e.used) {
            free
        } else {
            // Evict the stalest entry by smallest window_start_sec.
            let mut oldest = 0usize;
            for i in 1..AUTH_THROTTLE_SLOTS {
                if self.entries[i].window_start_sec < self.entries[oldest].window_start_sec {
                    oldest = i;
                }
            }
            oldest
        };
        self.entries[target] = AuthThrottleEntry {
            used: true,
            ip,
            fail_count: 0,
            window_start_sec: now_sec,
            blocked_until_sec: 0,
        };
        &mut self.entries[target]
    }

    pub fn is_blocked(&mut self, ip: [u8; 4], now_sec: u64) -> bool {
        let entry = self.find_or_allocate(ip, now_sec);
        if entry.blocked_until_sec <= now_sec {
            entry.blocked_until_sec = 0;
        }
        entry.blocked_until_sec > now_sec
    }

    pub fn record_success(&mut self, ip: [u8; 4], now_sec: u64) {
        let entry = self.find_or_allocate(ip, now_sec);
        entry.fail_count = 0;
        entry.window_start_sec = now_sec;
        entry.blocked_until_sec = 0;
    }

    pub fn record_failure(&mut self, ip: [u8; 4], now_sec: u64) {
        let entry = self.find_or_allocate(ip, now_sec);
        if now_sec.saturating_sub(entry.window_start_sec) > AUTH_FAIL_WINDOW_SECS {
            entry.fail_count = 0;
            entry.window_start_sec = now_sec;
        }
        entry.fail_count = entry.fail_count.saturating_add(1);
        if entry.fail_count >= AUTH_MAX_FAILURES {
            entry.blocked_until_sec = now_sec.saturating_add(AUTH_LOCKOUT_SECS);
            entry.fail_count = 0;
            entry.window_start_sec = now_sec;
        }
    }

    pub fn blocked_count(&self, now_sec: u64) -> usize {
        self.entries
            .iter()
            .filter(|e| e.used && e.blocked_until_sec > now_sec)
            .count()
    }

    pub fn clear(&mut self) {
        self.entries = [AuthThrottleEntry::empty(); AUTH_THROTTLE_SLOTS];
    }

    pub fn entries(&self) -> &[AuthThrottleEntry; AUTH_THROTTLE_SLOTS] {
        &self.entries
    }

    /// Rows with failures or an active lockout, as `sshd throttle list` shows them.
    pub fn snapshot(&self, now_sec: u64, out: &mut [AuthThrottleSnapshot]) -> usize {
        let mut count = 0usize;
        for entry in &self.entries {
            if !entry.used {
                continue;
            }
            let blocked_remaining_secs = entry.blocked_until_sec.saturating_sub(now_sec);
            if entry.fail_count == 0 && blocked_remaining_secs == 0 {
                continue;
            }
            if count >= out.len() {
                break;
            }
            out[count] = AuthThrottleSnapshot {
                ip: entry.ip,
                fail_count: entry.fail_count,
                blocked_remaining_secs,
            };
            count += 1;
        }
        count
    }
}

/// Password auth is offered only with a configured password AND without the
/// key-required policy (SSH boots key-required; AGENTS.md).
pub fn password_auth_enabled(password_len: usize, require_key: bool) -> bool {
    password_len > 0 && !require_key
}

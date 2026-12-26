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

/// The names sshd's login events carry in the event log.  The log replaces a
/// name with a word such as "password" in it by REDACTED, so none may have one.
pub const SSH_LOGIN_ACTORS: [&str; 6] = [
    "ssh-auth",
    "ssh-pw",
    "ssh-pubkey",
    "ssh-session",
    "ssh-shell",
    "ssh-subsystem",
];

/// Only these events count toward closing SSH (2026-12-26).  HTTPS, FHIR, HL7,
/// DICOM and 11073 write refused clients to the same log: a hospital system
/// with a wrong certificate that kept reconnecting closed SSH, and an accepted
/// one took SSH failures back.
pub fn is_ssh_login_event(actor: &[u8]) -> bool {
    SSH_LOGIN_ACTORS.iter().any(|a| a.as_bytes() == actor)
}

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

/// Wrong logins within `SLOW_GUESS_WINDOW_SECS` that make the agent close SSH
/// although each came long after the one before.
pub const SLOW_GUESS_TRIES: usize = 10;
pub const SLOW_GUESS_WINDOW_SECS: u64 = 3600;
/// Failures of one address this close together are one try: a client offers all its keys in
/// one connection, and each refused key is a failure of its own.
pub const SLOW_GUESS_SAME_TRY_SECS: u64 = 10;
/// A login that succeeds takes back the failures of its own address this shortly
/// before it: the keys the client offered first, or a mistyped password.
pub const SLOW_GUESS_FORGIVE_SECS: u64 = 30;

/// Wrong SSH logins of the last hour from every address together
/// (2026-12-26).  The agent's fast count falls by one in every second without
/// a failure, and `AuthThrottle` forgets an address after five minutes, so a
/// guess every few minutes, or from many addresses, met neither.  RAM only.
#[derive(Copy, Clone)]
pub struct SlowGuess {
    /// Oldest first: when, and from where.
    at: [(u64, [u8; 4]); SLOW_GUESS_TRIES],
    len: usize,
}

impl SlowGuess {
    pub const fn new() -> Self {
        Self {
            at: [(0, [0; 4]); SLOW_GUESS_TRIES],
            len: 0,
        }
    }

    pub fn wrong(&mut self, ip: [u8; 4], now_sec: u64) {
        self.keep(|at, _| now_sec.saturating_sub(at) < SLOW_GUESS_WINDOW_SECS);
        // Per address: a burst from many addresses is many tries.
        if self.at[..self.len]
            .iter()
            .any(|(at, from)| *from == ip && now_sec.saturating_sub(*at) < SLOW_GUESS_SAME_TRY_SECS)
        {
            return;
        }
        if self.len == SLOW_GUESS_TRIES {
            self.at.copy_within(1.., 0);
            self.len -= 1;
        }
        self.at[self.len] = (now_sec, ip);
        self.len += 1;
    }

    /// Somebody else's login must not hide a guesser, so only `ip`'s own.
    pub fn right(&mut self, ip: [u8; 4], now_sec: u64) {
        self.keep(|at, from| from != ip || now_sec.saturating_sub(at) > SLOW_GUESS_FORGIVE_SECS);
    }

    /// Tries that still count.
    pub fn tries(&mut self, now_sec: u64) -> usize {
        self.keep(|at, _| now_sec.saturating_sub(at) < SLOW_GUESS_WINDOW_SECS);
        self.len
    }

    pub fn reached(&mut self, now_sec: u64) -> bool {
        self.tries(now_sec) >= SLOW_GUESS_TRIES
    }

    pub fn clear(&mut self) {
        self.len = 0;
    }

    fn keep(&mut self, wanted: impl Fn(u64, [u8; 4]) -> bool) {
        let mut kept = 0;
        for i in 0..self.len {
            let (at, from) = self.at[i];
            if wanted(at, from) {
                self.at[kept] = (at, from);
                kept += 1;
            }
        }
        self.len = kept;
    }
}

/// Password auth is offered only with a configured password AND without the
/// key-required policy (SSH boots key-required; AGENTS.md).
pub fn password_auth_enabled(password_len: usize, require_key: bool) -> bool {
    password_len > 0 && !require_key
}

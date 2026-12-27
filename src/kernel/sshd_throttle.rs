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

/// Wrong logins of one address within `FAST_GUESS_WINDOW_SECS` that make the
/// agent close SSH for that address.
pub const FAST_GUESS_TRIES: usize = 3;
pub const FAST_GUESS_WINDOW_SECS: u64 = 60;
/// Tries within `SLOW_GUESS_WINDOW_SECS` that do the same although each came
/// long after the one before.  From many addresses together they close the port.
pub const SLOW_GUESS_TRIES: usize = 10;
pub const SLOW_GUESS_WINDOW_SECS: u64 = 3600;
/// Failures of one address this close together are one slow try: a client offers all its keys in
/// one connection, and each refused key is a failure of its own.
pub const SLOW_GUESS_SAME_TRY_SECS: u64 = 10;
/// A login that succeeds takes back the failures of its own address this shortly
/// before it: the keys the client offered first, or a mistyped password.
pub const SLOW_GUESS_FORGIVE_SECS: u64 = 30;
/// Tries of one address that count toward the whole port: with ten needed, one
/// guesser and somebody's typing errors never close SSH for everyone.
pub const SPREAD_TRIES_PER_ADDRESS: usize = 3;

/// The newest `N` failures, oldest first: when, and from where.
#[derive(Copy, Clone)]
struct Failures<const N: usize> {
    at: [(u64, [u8; 4]); N],
    len: usize,
}

impl<const N: usize> Failures<N> {
    const fn new() -> Self {
        Self {
            at: [(0, [0; 4]); N],
            len: 0,
        }
    }

    fn all(&self) -> &[(u64, [u8; 4])] {
        &self.at[..self.len]
    }

    fn of(&self, ip: [u8; 4]) -> usize {
        self.all().iter().filter(|(_, from)| *from == ip).count()
    }

    fn push(&mut self, ip: [u8; 4], now_sec: u64) {
        if self.len == N {
            self.at.copy_within(1.., 0);
            self.len -= 1;
        }
        self.at[self.len] = (now_sec, ip);
        self.len += 1;
    }

    fn keep(&mut self, mut wanted: impl FnMut(u64, [u8; 4]) -> bool) {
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

/// Who the agent closes SSH for.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Guessing {
    Address([u8; 4]),
    /// Spread over many addresses: only the whole port helps.
    Everywhere,
}

/// Wrong SSH logins as sshd reports them, with the address (owner, 2026-12-26:
/// close SSH for the guesser, not for everyone).  `AuthThrottle` forgets an
/// address after five minutes; this also sees a guess every few minutes.  RAM only.
#[derive(Copy, Clone)]
pub struct LoginGuard {
    fast: Failures<16>,
    /// Never full between two looks: without a verdict there are at most
    /// 3 addresses with 9 tries each.
    slow: Failures<32>,
    /// Tries already answered with a block of their address: at most 3 each, and
    /// ten of them close the port.
    blocked: Failures<32>,
}

impl LoginGuard {
    pub const fn new() -> Self {
        Self {
            fast: Failures::new(),
            slow: Failures::new(),
            blocked: Failures::new(),
        }
    }

    pub fn wrong(&mut self, ip: [u8; 4], now_sec: u64) {
        self.forget_old(now_sec);
        self.fast.push(ip, now_sec);
        // Per address: a burst from many addresses is many tries.
        let same_try = self
            .blocked
            .all()
            .iter()
            .chain(self.slow.all())
            .any(|(at, from)| {
                *from == ip && now_sec.saturating_sub(*at) < SLOW_GUESS_SAME_TRY_SECS
            });
        if !same_try {
            self.slow.push(ip, now_sec);
        }
    }

    /// Somebody else's login must not hide a guesser, so only `ip`'s own.
    pub fn right(&mut self, ip: [u8; 4], now_sec: u64) {
        let stays = |at: u64, from: [u8; 4]| {
            from != ip || now_sec.saturating_sub(at) > SLOW_GUESS_FORGIVE_SECS
        };
        self.fast.keep(stays);
        self.slow.keep(stays);
        self.blocked.keep(stays);
    }

    pub fn verdict(&mut self, now_sec: u64) -> Option<Guessing> {
        self.forget_old(now_sec);
        let fast = self.fast.all().iter().map(|(_, ip)| *ip);
        if let Some(ip) = fast
            .into_iter()
            .find(|ip| self.fast.of(*ip) >= FAST_GUESS_TRIES)
        {
            return Some(Guessing::Address(ip));
        }
        let mut slow = self.slow.all().iter().map(|(_, ip)| *ip);
        if let Some(ip) = slow.find(|ip| self.slow.of(*ip) >= SLOW_GUESS_TRIES) {
            return Some(Guessing::Address(ip));
        }
        (self.spread_tries(now_sec) >= SLOW_GUESS_TRIES).then_some(Guessing::Everywhere)
    }

    /// Acted on: the next block of an address needs a full count again.  Up to
    /// three of its tries still count toward a wave from many addresses.
    pub fn settle(&mut self, verdict: Guessing) {
        let Guessing::Address(ip) = verdict else {
            self.clear();
            return;
        };
        self.fast.keep(|_, from| from != ip);
        for (at, from) in self.slow.all() {
            if *from == ip {
                self.blocked.push(ip, *at);
            }
        }
        self.slow.keep(|_, from| from != ip);
        let mut drop = self.blocked.of(ip).saturating_sub(SPREAD_TRIES_PER_ADDRESS);
        self.blocked.keep(|_, from| {
            if from != ip || drop == 0 {
                return true;
            }
            drop -= 1;
            false
        });
    }

    /// The most slow tries of one address.
    pub fn slow_tries(&mut self, now_sec: u64) -> usize {
        self.forget_old(now_sec);
        let tries = self.slow.all().iter().map(|(_, ip)| self.slow.of(*ip));
        tries.max().unwrap_or(0)
    }

    /// Tries that count toward closing the whole port.
    pub fn spread_tries(&mut self, now_sec: u64) -> usize {
        self.forget_old(now_sec);
        let all = || self.blocked.all().iter().chain(self.slow.all());
        all()
            .enumerate()
            .filter(|(i, (_, ip))| {
                let earlier = all().take(*i).filter(|(_, from)| from == ip);
                earlier.count() < SPREAD_TRIES_PER_ADDRESS
            })
            .count()
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }

    fn forget_old(&mut self, now_sec: u64) {
        self.fast
            .keep(|at, _| now_sec.saturating_sub(at) < FAST_GUESS_WINDOW_SECS);
        for tries in [&mut self.slow, &mut self.blocked] {
            tries.keep(|at, _| now_sec.saturating_sub(at) < SLOW_GUESS_WINDOW_SECS);
        }
    }
}

/// Password auth is offered only with a configured password AND without the
/// key-required policy (SSH boots key-required; AGENTS.md).
pub fn password_auth_enabled(password_len: usize, require_key: bool) -> bool {
    password_len > 0 && !require_key
}

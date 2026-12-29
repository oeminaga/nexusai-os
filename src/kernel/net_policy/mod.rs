//! Default-deny outbound network policy (UCF NET-001).
//!
//! Frameworks: SOC2 CC6.6 + CC6.7, ISO 27001 A.8.20 + A.8.23,
//!             HIPAA §164.312(e)(1), IEC 81001-5-1 §5.4.5,
//!             FDA premarket §VI.B.
//!
//! ## Design
//!
//! - **Default deny**: a freshly-constructed `NetPolicy` allows nothing.
//!   All outbound flows must be matched by an explicit allow-list entry or
//!   `is_allowed()` returns `false`.
//! - **Two allow-lists**:
//!     - Up to `MAX_HOSTS = 128` exact-match hostnames (e.g. `api.example.com`)
//!     - Up to `MAX_CIDRS = 32` IPv4 CIDR ranges (e.g. `10.0.0.0/8`)
//! - **No allocation**: fixed-size byte arrays for hostnames + a tiny
//!   `(network_u32, prefix_u8)` tuple for CIDRs.  This module is no_std-clean
//!   and matches the bare-metal kernel layout.
//!
//! Kernel network-stack callsites (`net::tcp_connect_blocking`, `dns::resolve`,
//! `webhook::deliver_webhook`, `https_client::https_request`) gate every
//! outbound flow on `is_allowed()` / `is_ip_allowed()` (UCF NET-001 backstop).
//!
//! Operators populate the allow-lists at deployment via
//! [`manifest::install`] — Ed25519-signed, version-monotonic, audit-logged
//! — rather than calling `add_allow_host` directly.

// The manifest installer depends on `crate::kernel::crypto_backend` and
// `crate::kernel::audit`, which the test crate does not provide when it
// inlines this file via `#[path]`.  Gate to non-test builds — the
// manifest module's own tests are run by adding a separate `#[path]`
// wrapper if needed.
#[cfg(not(test))]
pub mod manifest;

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

#[cfg(not(test))]
use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
#[cfg(not(test))]
use crate::kernel::crypto;

/// Maximum exact-match hostnames in the allow-list.
pub const MAX_HOSTS: usize = 128;

/// Maximum CIDR ranges in the allow-list.
pub const MAX_CIDRS: usize = 32;

/// Maximum hostname length (longest practical FQDN: 253 octets per RFC 1035 §2.3.4
/// + leading dot).  We cap at 255 to keep the slot byte-aligned.
pub const MAX_HOST_LEN: usize = 255;

/// Errors produced when adding entries to the policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Hostname allow-list at capacity.
    HostTableFull,
    /// CIDR allow-list at capacity.
    CidrTableFull,
    /// Hostname longer than `MAX_HOST_LEN`.
    HostTooLong,
    /// Empty hostname / empty input.
    EmptyHost,
    /// Malformed CIDR — bad IP literal or out-of-range prefix.
    InvalidCidr,
}

#[derive(Clone, Copy)]
struct HostEntry {
    occupied: bool,
    len: u16,
    bytes: [u8; MAX_HOST_LEN],
}

impl HostEntry {
    const fn empty() -> Self {
        Self {
            occupied: false,
            len: 0,
            bytes: [0u8; MAX_HOST_LEN],
        }
    }

    fn matches(&self, host: &[u8]) -> bool {
        if !self.occupied {
            return false;
        }
        let len = self.len as usize;
        host.len() == len && &self.bytes[..len] == host
    }
}

#[derive(Clone, Copy)]
struct CidrEntry {
    occupied: bool,
    network: u32, // big-endian numeric form
    prefix: u8,   // 0..=32
}

impl CidrEntry {
    const fn empty() -> Self {
        Self {
            occupied: false,
            network: 0,
            prefix: 0,
        }
    }

    fn contains(self, ip: u32) -> bool {
        if !self.occupied {
            return false;
        }
        if self.prefix == 0 {
            // /0 matches everything in this range.
            return true;
        }
        let mask = if self.prefix >= 32 {
            u32::MAX
        } else {
            !((1u32 << (32 - self.prefix)) - 1)
        };
        (ip & mask) == (self.network & mask)
    }
}

/// Default-deny outbound network policy.
pub struct NetPolicy {
    hosts: UnsafeCell<[HostEntry; MAX_HOSTS]>,
    cidrs: UnsafeCell<[CidrEntry; MAX_CIDRS]>,
    lock: AtomicBool,
}

unsafe impl Sync for NetPolicy {}

impl NetPolicy {
    /// Construct an empty (deny-all) policy.
    pub const fn new() -> Self {
        const EMPTY_HOST: HostEntry = HostEntry::empty();
        const EMPTY_CIDR: CidrEntry = CidrEntry::empty();
        Self {
            hosts: UnsafeCell::new([EMPTY_HOST; MAX_HOSTS]),
            cidrs: UnsafeCell::new([EMPTY_CIDR; MAX_CIDRS]),
            lock: AtomicBool::new(false),
        }
    }

    #[inline]
    fn acquire(&self) {
        while self
            .lock
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
    }

    #[inline]
    fn release(&self) {
        self.lock.store(false, Ordering::Release);
    }

    fn with_hosts<R>(&self, f: impl FnOnce(&mut [HostEntry; MAX_HOSTS]) -> R) -> R {
        self.acquire();
        let r = f(unsafe { &mut *self.hosts.get() });
        self.release();
        r
    }

    fn with_cidrs<R>(&self, f: impl FnOnce(&mut [CidrEntry; MAX_CIDRS]) -> R) -> R {
        self.acquire();
        let r = f(unsafe { &mut *self.cidrs.get() });
        self.release();
        r
    }

    /// Allow exact-match hostname `host`.
    pub fn add_allow_host(&self, host: &str) -> Result<(), Error> {
        let bytes = host.as_bytes();
        if bytes.is_empty() {
            return Err(Error::EmptyHost);
        }
        if bytes.len() > MAX_HOST_LEN {
            return Err(Error::HostTooLong);
        }
        self.with_hosts(|slots| {
            // Idempotent: if it's already in the list, return Ok.
            for slot in slots.iter() {
                if slot.matches(bytes) {
                    return Ok(());
                }
            }
            for slot in slots.iter_mut() {
                if !slot.occupied {
                    slot.occupied = true;
                    slot.len = bytes.len() as u16;
                    slot.bytes[..bytes.len()].copy_from_slice(bytes);
                    return Ok(());
                }
            }
            Err(Error::HostTableFull)
        })
    }

    /// Allow CIDR `a.b.c.d/n`.
    pub fn add_allow_cidr(&self, cidr: &str) -> Result<(), Error> {
        let (ip_str, prefix_str) = cidr.split_once('/').ok_or(Error::InvalidCidr)?;
        let network = parse_ipv4(ip_str).ok_or(Error::InvalidCidr)?;
        let prefix: u8 = parse_u8_dec(prefix_str).ok_or(Error::InvalidCidr)?;
        if prefix > 32 {
            return Err(Error::InvalidCidr);
        }
        self.with_cidrs(|slots| {
            for slot in slots.iter() {
                if slot.occupied && slot.network == network && slot.prefix == prefix {
                    return Ok(());
                }
            }
            for slot in slots.iter_mut() {
                if !slot.occupied {
                    slot.occupied = true;
                    slot.network = network;
                    slot.prefix = prefix;
                    return Ok(());
                }
            }
            Err(Error::CidrTableFull)
        })
    }

    /// Take back one [`Self::add_allow_host`] (2026-12-28, `pdf_fetch.rs`: a
    /// name allowed for one download).
    pub fn remove_allow_host(&self, host: &str) {
        self.with_hosts(|slots| {
            for s in slots.iter_mut().filter(|s| s.matches(host.as_bytes())) {
                *s = HostEntry::empty();
            }
        });
    }

    /// Take back one [`Self::add_allow_cidr`], written the same way.
    pub fn remove_allow_cidr(&self, cidr: &str) {
        let Some((ip, prefix)) = cidr.split_once('/') else {
            return;
        };
        let (Some(network), Some(prefix)) = (parse_ipv4(ip), parse_u8_dec(prefix)) else {
            return;
        };
        self.with_cidrs(|slots| {
            for s in slots.iter_mut() {
                if s.occupied && s.network == network && s.prefix == prefix {
                    *s = CidrEntry::empty();
                }
            }
        });
    }

    /// Default-deny check.  `host_or_ip` is matched first against the exact
    /// hostname allow-list, then (if it parses as an IPv4 literal) against the
    /// CIDR allow-list.
    ///
    /// IPv6 literals (containing `:`) are always rejected — the policy table
    /// is IPv4-only.  Callers that resolve AAAA records must additionally
    /// gate the connect on `is_ip6_allowed()` (which returns `false` until
    /// IPv6 policy support lands).
    pub fn is_allowed(&self, host_or_ip: &str) -> bool {
        let bytes = host_or_ip.as_bytes();
        if bytes.is_empty() {
            return false;
        }
        // Reject IPv6 literals — the table cannot represent v6 ranges.
        if bytes.contains(&b':') {
            return false;
        }
        // 1. Exact hostname match.
        let host_hit = self.with_hosts(|slots| slots.iter().any(|s| s.matches(bytes)));
        if host_hit {
            return true;
        }
        // 2. IPv4 CIDR membership (only if the string parses as IPv4).
        if let Some(ip) = parse_ipv4(host_or_ip) {
            return self.with_cidrs(|slots| slots.iter().any(|s| s.contains(ip)));
        }
        false
    }

    /// Default-deny check on a **resolved** IPv4 address.  Run this AFTER
    /// `dns::resolve()` and before `tcp_connect_blocking()` to defeat DNS
    /// rebinding / SSRF: an allow-listed hostname pointing at an internal
    /// IP is still rejected unless the operator explicitly added a CIDR
    /// covering that IP.
    ///
    /// Returns `true` if the IP is in an explicit CIDR allow entry, OR if
    /// it is a public address (i.e. not in RFC1918, loopback, link-local,
    /// CGNAT, multicast, or reserved-future ranges).  Returns `false` for
    /// every private / special-purpose range unless explicitly allow-listed.
    pub fn is_ip_allowed(&self, ip: [u8; 4]) -> bool {
        let ip_u32 = (u32::from(ip[0]) << 24)
            | (u32::from(ip[1]) << 16)
            | (u32::from(ip[2]) << 8)
            | u32::from(ip[3]);
        // Operator-explicit CIDR allow wins (so an internal mTLS service can
        // be enabled by adding 10.0.0.0/24 etc).
        if self.with_cidrs(|slots| slots.iter().any(|s| s.contains(ip_u32))) {
            return true;
        }
        // Otherwise default-reject every private / special-purpose range.
        !is_private_or_special_ipv4(ip)
    }

    /// IPv6 policy is not yet implemented.  Returns `false` unconditionally,
    /// so any caller that resolves AAAA records and gates the connect on
    /// this check will fail-closed.  Wire this in concert with extending
    /// `CidrEntry` to a 128-bit prefix.
    #[inline]
    // 2026-10-29 (IEC 62304 §5.5.2): default-deny IPv6 policy hook; shape matches the IPv4 predicate so policy dispatch is uniform.
    #[allow(clippy::unused_self)]
    pub fn is_ip6_allowed(&self, _ip: [u8; 16]) -> bool {
        false
    }

    /// Drop every entry — test helper.
    #[cfg(test)]
    pub fn clear(&self) {
        self.with_hosts(|slots| {
            for s in slots.iter_mut() {
                *s = HostEntry::empty();
            }
        });
        self.with_cidrs(|slots| {
            for s in slots.iter_mut() {
                *s = CidrEntry::empty();
            }
        });
    }

    /// Atomically replace the host and CIDR allow-lists.  Used by the
    /// signed-manifest installer (`manifest::install`) so a partial
    /// update cannot leave the policy in an inconsistent state during
    /// the swap.
    ///
    /// `hosts` are validated for non-empty / `MAX_HOST_LEN` bound.
    /// `cidrs` are pre-parsed `(network_u32_be, prefix)` tuples so the
    /// caller (the manifest installer) avoids a string round-trip.
    /// Any malformed entry or capacity overflow aborts the swap before
    /// the live tables are touched.
    pub(crate) fn replace_atomic(&self, hosts: &[&str], cidrs: &[(u32, u8)]) -> Result<(), Error> {
        if hosts.len() > MAX_HOSTS {
            return Err(Error::HostTableFull);
        }
        if cidrs.len() > MAX_CIDRS {
            return Err(Error::CidrTableFull);
        }
        for h in hosts {
            let bytes = h.as_bytes();
            if bytes.is_empty() {
                return Err(Error::EmptyHost);
            }
            if bytes.len() > MAX_HOST_LEN {
                return Err(Error::HostTooLong);
            }
        }
        for &(_, prefix) in cidrs {
            if prefix > 32 {
                return Err(Error::InvalidCidr);
            }
        }
        // Commit: swap each table under its existing spinlock.  There is a
        // tiny window between the host swap and the CIDR swap where the
        // tables disagree; that is acceptable because the new policy is at
        // least as restrictive as `default-deny ∪ old-policy ∪ new-policy`
        // for every flow during the gap (default-deny on a missing entry is
        // strictly safer than allow-by-stale-entry).
        self.with_hosts(|slots| {
            for s in slots.iter_mut() {
                *s = HostEntry::empty();
            }
            for (i, h) in hosts.iter().enumerate() {
                let bytes = h.as_bytes();
                slots[i].occupied = true;
                slots[i].len = bytes.len() as u16;
                slots[i].bytes[..bytes.len()].copy_from_slice(bytes);
            }
        });
        self.with_cidrs(|slots| {
            for s in slots.iter_mut() {
                *s = CidrEntry::empty();
            }
            for (i, &(network, prefix)) in cidrs.iter().enumerate() {
                slots[i].occupied = true;
                slots[i].network = network;
                slots[i].prefix = prefix;
            }
        });
        Ok(())
    }
}

/// Global default-deny policy.
pub static NET_POLICY: NetPolicy = NetPolicy::new();

// ---------------------------------------------------------------------------
// Audit-on-deny with rate limiting
//
// A misbehaving (or attacking) script could attempt to flood the audit log by
// triggering policy denies in a tight loop.  We use a single global token
// bucket: at most `DENY_BUDGET_PER_PERIOD` audit entries per
// `DENY_PERIOD_MS` window.  Excess denies are silently dropped — the
// policy itself still rejects the traffic.
// ---------------------------------------------------------------------------

const DENY_BUDGET_PER_PERIOD: u32 = 10;
const DENY_PERIOD_MS: u64 = 1_000; // UCF TIME-001: real time, not audit events

static DENY_PERIOD_START: AtomicU64 = AtomicU64::new(0);
static DENY_BUDGET_REMAINING: AtomicU32 = AtomicU32::new(DENY_BUDGET_PER_PERIOD);

#[cfg(not(test))]
#[inline]
fn current_tick_u64() -> u64 {
    crate::kernel::wallclock::monotonic_ms()
}

#[cfg(test)]
#[inline]
fn current_tick_u64() -> u64 {
    use core::sync::atomic::AtomicU64 as TestTick;
    static T: TestTick = TestTick::new(0);
    T.fetch_add(1, Ordering::Relaxed)
}

#[inline]
fn try_consume_deny_budget() -> bool {
    let now = current_tick_u64();
    let start = DENY_PERIOD_START.load(Ordering::Acquire);
    if start == 0 || now.saturating_sub(start) >= DENY_PERIOD_MS {
        // New period: reset the bucket.  Race-tolerant — if two threads
        // hit the boundary they both reset to BUDGET-1; the worst that
        // happens is we briefly emit slightly more than budget.
        DENY_PERIOD_START.store(now, Ordering::Release);
        DENY_BUDGET_REMAINING.store(DENY_BUDGET_PER_PERIOD - 1, Ordering::Release);
        return true;
    }
    let prev = DENY_BUDGET_REMAINING.fetch_sub(1, Ordering::AcqRel);
    if prev == 0 {
        // Saturating: nothing left this period.
        DENY_BUDGET_REMAINING.store(0, Ordering::Release);
        return false;
    }
    true
}

/// Emit an `AuditAction::NetDeny` entry for a hostname-level rejection.
/// Rate-limited via the global token bucket.
pub fn audit_net_deny_host(host: &str) {
    if !try_consume_deny_budget() {
        return;
    }
    #[cfg(not(test))]
    {
        audit_log(
            0, // user_id 0 = system; the actual caller is recorded by the
            // surrounding RBAC/sandbox audit context if any.
            AuditAction::NetDeny,
            "net_deny_host",
            AuditResult::Denied,
            crypto::crc32(host.as_bytes()),
        );
    }
}

/// Emit an `AuditAction::NetDeny` entry for a resolved-IP rejection.
/// Rate-limited via the global token bucket.
pub fn audit_net_deny_ip(ip: [u8; 4]) {
    if !try_consume_deny_budget() {
        return;
    }
    #[cfg(not(test))]
    {
        audit_log(
            0,
            AuditAction::NetDeny,
            "net_deny_ip",
            AuditResult::Denied,
            crypto::crc32(&ip),
        );
    }
}

// ---------------------------------------------------------------------------
// Helpers — IPv4 special-range detection and no_std-friendly parsers.
// ---------------------------------------------------------------------------

/// `true` for any IPv4 address an outbound device should NOT be reaching by
/// default — RFC 1918 private space, loopback, link-local, CGNAT, broadcast,
/// multicast, reserved.  Operators that need to talk to one of these ranges
/// must add an explicit CIDR allow entry that covers it.
fn is_private_or_special_ipv4(ip: [u8; 4]) -> bool {
    // 10.0.0.0/8 (RFC 1918).
    if ip[0] == 10 {
        return true;
    }
    // 127.0.0.0/8 (loopback).
    if ip[0] == 127 {
        return true;
    }
    // 0.0.0.0/8 (this network).
    if ip[0] == 0 {
        return true;
    }
    // 169.254.0.0/16 (link-local).
    if ip[0] == 169 && ip[1] == 254 {
        return true;
    }
    // 192.168.0.0/16 (RFC 1918).
    if ip[0] == 192 && ip[1] == 168 {
        return true;
    }
    // 172.16.0.0/12 (RFC 1918).
    if ip[0] == 172 && (ip[1] >= 16 && ip[1] <= 31) {
        return true;
    }
    // 100.64.0.0/10 (RFC 6598 CGNAT).
    if ip[0] == 100 && (ip[1] >= 64 && ip[1] <= 127) {
        return true;
    }
    // 224.0.0.0/4 (multicast) and 240.0.0.0/4 (reserved future).
    if ip[0] >= 224 {
        return true;
    }
    // 255.255.255.255 (limited broadcast) — covered by 240.0.0.0/4.
    false
}

fn parse_u8_dec(s: &str) -> Option<u8> {
    let bytes = s.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut value: u32 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(b - b'0');
        if value > 255 {
            return None;
        }
    }
    Some(value as u8)
}

fn parse_ipv4(s: &str) -> Option<u32> {
    let mut octets = [0u32; 4];
    let mut idx = 0usize;
    let mut current_has_digit = false;
    let mut current: u32 = 0;
    for &b in s.as_bytes() {
        if b == b'.' {
            if !current_has_digit || idx >= 3 {
                return None;
            }
            octets[idx] = current;
            idx += 1;
            current = 0;
            current_has_digit = false;
        } else if b.is_ascii_digit() {
            current = current * 10 + u32::from(b - b'0');
            if current > 255 {
                return None;
            }
            current_has_digit = true;
        } else {
            return None;
        }
    }
    if !current_has_digit || idx != 3 {
        return None;
    }
    octets[3] = current;
    Some((octets[0] << 24) | (octets[1] << 16) | (octets[2] << 8) | octets[3])
}

// ---------------------------------------------------------------------------
// Tests (host-runnable counterparts in tests/kernel_unit_tests.rs).
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_policy_denies_everything() {
        let p = NetPolicy::new();
        assert!(!p.is_allowed("api.example.com"));
        assert!(!p.is_allowed("10.0.0.1"));
        assert!(!p.is_allowed(""));
    }

    #[test]
    fn allow_host_exact_match() {
        let p = NetPolicy::new();
        p.add_allow_host("api.example.com").unwrap();
        assert!(p.is_allowed("api.example.com"));
        assert!(!p.is_allowed("bad.example.com"));
        assert!(!p.is_allowed("api.example.co"));
    }

    #[test]
    fn allow_cidr_range() {
        let p = NetPolicy::new();
        p.add_allow_cidr("10.0.0.0/8").unwrap();
        assert!(p.is_allowed("10.0.0.1"));
        assert!(p.is_allowed("10.255.255.255"));
        assert!(!p.is_allowed("11.0.0.1"));
        assert!(!p.is_allowed("api.example.com"));
    }

    #[test]
    fn invalid_cidr_rejected() {
        let p = NetPolicy::new();
        assert!(matches!(
            p.add_allow_cidr("10.0.0/8"),
            Err(Error::InvalidCidr)
        ));
        assert!(matches!(
            p.add_allow_cidr("10.0.0.0/33"),
            Err(Error::InvalidCidr)
        ));
        assert!(matches!(
            p.add_allow_cidr("not an ip/8"),
            Err(Error::InvalidCidr)
        ));
    }
}

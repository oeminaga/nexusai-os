//! SNTP client transport (RFC 4330) for the kernel time service (UCF TIME-001).
//!
//! This module only moves packets.  It sends a request whose transmit
//! timestamp is a random 64-bit nonce, waits for the reply from the exact
//! server address and port, measures the round trip on the monotonic clock
//! and hands a validated sample to `kernel::time_service`, which owns the
//! trust decision (floor, era, >=2-source agreement, step limit —
//! `time_policy.rs`) and the only write to the wall clock.
//!
//! History (gap review 2026-09-29, networking-15, platform-boot-time-power-
//! v03/-v04): the previous revision accepted the first reply from any source
//! whose seconds fell in 2020..2050, echoed uptime as its transmit timestamp
//! (so the RFC 4330 §5 origin check was impossible), returned None for every
//! post-2036 era-1 value, kept its own u32 clock, and its replies went
//! through `dns::poll_udp_response`, which drops any source port other than 53
//! — real NTP replies never arrived outside QEMU `SLiRP`.  Its header claimed
//! "rejects jumps > 1 day, monotonic checks" that did not exist.
//!
//! Residual risk: SNTP is unauthenticated (no NTS, RFC 8915).  Compensating
//! controls and the decision record: docs/architecture/time-service.md.

use alloc::string::String;
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::kernel::{dns, logging, net, time_policy, wallclock};

pub const MAX_SERVERS: usize = 3;
/// Default public servers, resolved through dns.rs.  Keep in sync with the
/// `NetPolicy` pre-allow list in main.rs (EGRESS owns that list).
const DEFAULT_SERVERS: [&str; MAX_SERVERS] =
    ["pool.ntp.org", "time.google.com", "time.cloudflare.com"];
/// Reply wait per attempt.  Was `NTP_TIMEOUT_LOOPS` = `1_000_000` spin
/// iterations servicing only the console; now a deadline wait that keeps the
/// service pump running (2026-09-29, SVC / networking-17).
const NTP_TIMEOUT_MS: u64 = 1_500;
const NTP_ATTEMPTS_PER_SERVER: usize = 2;

const VALID: u64 = 1 << 63;
/// Operator override (`time server ...`), RAM-only until C-SIGNEDCONF exists.
static OVERRIDE: [AtomicU64; MAX_SERVERS] =
    [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];
/// DHCP option 42 servers, fed by the NET workstream via `set_dhcp_servers`.
static DHCP: [AtomicU64; MAX_SERVERS] = [AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum SyncFailureReason {
    NetworkDown = 1,
    DnsResolveFailed = 2,
    UdpSendFailed = 3,
    Timeout = 4,
    InvalidServerResponse = 5,
    NoQuorum = 6,
    Implausible = 7,
    Busy = 8,
}

impl SyncFailureReason {
    fn severity(self) -> u8 {
        match self {
            SyncFailureReason::NetworkDown => 5,
            SyncFailureReason::Timeout => 4,
            SyncFailureReason::UdpSendFailed => 3,
            SyncFailureReason::DnsResolveFailed => 2,
            SyncFailureReason::InvalidServerResponse
            | SyncFailureReason::NoQuorum
            | SyncFailureReason::Implausible => 1,
            SyncFailureReason::Busy => 0,
        }
    }

    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(c: u8) -> Option<Self> {
        Some(match c {
            1 => SyncFailureReason::NetworkDown,
            2 => SyncFailureReason::DnsResolveFailed,
            3 => SyncFailureReason::UdpSendFailed,
            4 => SyncFailureReason::Timeout,
            5 => SyncFailureReason::InvalidServerResponse,
            6 => SyncFailureReason::NoQuorum,
            7 => SyncFailureReason::Implausible,
            8 => SyncFailureReason::Busy,
            _ => return None,
        })
    }

    pub fn as_message(self) -> &'static str {
        match self {
            SyncFailureReason::NetworkDown => "network is down",
            SyncFailureReason::DnsResolveFailed => "DNS resolution failed for NTP servers",
            SyncFailureReason::UdpSendFailed => "failed to send UDP NTP request",
            SyncFailureReason::Timeout => "NTP request timed out",
            SyncFailureReason::InvalidServerResponse => {
                "NTP server responded with invalid/unsynchronized data"
            }
            SyncFailureReason::NoQuorum => "NTP servers did not agree (need 2 matching sources)",
            SyncFailureReason::Implausible => {
                "NTP time outside the trusted window (below floor or too far ahead)"
            }
            SyncFailureReason::Busy => "time sync already in progress",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NtpSample {
    /// Server time (T3 + RTT/2) in Unix ms at monotonic instant `mono_ms`.
    pub unix_ms: u64,
    pub mono_ms: u64,
    pub rtt_ms: u64,
    pub stratum: u8,
    pub server_ip: [u8; 4],
    pub port: u16,
}

impl NtpSample {
    pub const EMPTY: Self = Self {
        unix_ms: 0,
        mono_ms: 0,
        rtt_ms: 0,
        stratum: 0,
        server_ip: [0; 4],
        port: 0,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct QueryOutcome {
    pub configured: usize,
    pub answered: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerRef {
    Addr([u8; 4], u16),
    Host(&'static str),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerSource {
    Operator,
    Dhcp,
    Default,
}

#[derive(Clone, Copy, Debug)]
pub struct ServerSet {
    pub source: ServerSource,
    pub count: usize,
    pub refs: [ServerRef; MAX_SERVERS],
}

fn store_list(slots: &[AtomicU64; MAX_SERVERS], list: &[([u8; 4], u16)]) {
    for (i, slot) in slots.iter().enumerate() {
        let v = list.get(i).map_or(0, |&(ip, port)| {
            VALID | (u64::from(port) << 32) | u64::from(u32::from_be_bytes(ip))
        });
        slot.store(v, Ordering::Release);
    }
}

fn load_list(slots: &[AtomicU64; MAX_SERVERS], out: &mut [ServerRef; MAX_SERVERS]) -> usize {
    let mut n = 0;
    for slot in slots {
        let v = slot.load(Ordering::Acquire);
        if v & VALID != 0 {
            out[n] = ServerRef::Addr(
                ((v & 0xFFFF_FFFF) as u32).to_be_bytes(),
                ((v >> 32) & 0xFFFF) as u16,
            );
            n += 1;
        }
    }
    n
}

/// Operator-selected servers (RAM-only).  Refuses empty, >3, 0.0.0.0 or port 0.
pub fn set_server_override(servers: &[([u8; 4], u16)]) -> bool {
    if servers.is_empty()
        || servers.len() > MAX_SERVERS
        || servers.iter().any(|&(ip, port)| ip == [0; 4] || port == 0)
    {
        return false;
    }
    store_list(&OVERRIDE, servers);
    true
}

pub fn clear_server_override() {
    store_list(&OVERRIDE, &[]);
}

/// DHCP option 42 (RFC 2132 §8.3) servers, port 123.  Called by NET.
pub fn set_dhcp_servers(ips: &[[u8; 4]]) {
    let mut list = [([0u8; 4], 0u16); MAX_SERVERS];
    let mut n = 0;
    for ip in ips.iter().filter(|ip| **ip != [0; 4]).take(MAX_SERVERS) {
        list[n] = (*ip, time_policy::SNTP_PORT);
        n += 1;
    }
    store_list(&DHCP, &list[..n]);
}

/// Precedence: operator override > DHCP option 42 > public defaults.
pub fn configured_servers() -> ServerSet {
    let mut refs = [ServerRef::Host(DEFAULT_SERVERS[0]); MAX_SERVERS];
    let n = load_list(&OVERRIDE, &mut refs);
    if n > 0 {
        return ServerSet {
            source: ServerSource::Operator,
            count: n,
            refs,
        };
    }
    let n = load_list(&DHCP, &mut refs);
    if n > 0 {
        return ServerSet {
            source: ServerSource::Dhcp,
            count: n,
            refs,
        };
    }
    for (dst, h) in refs.iter_mut().zip(DEFAULT_SERVERS.iter()) {
        *dst = ServerRef::Host(h);
    }
    ServerSet {
        source: ServerSource::Default,
        count: MAX_SERVERS,
        refs,
    }
}

pub fn describe_servers() -> String {
    let set = configured_servers();
    let mut s = String::new();
    for (i, r) in set.refs[..set.count].iter().enumerate() {
        if i > 0 {
            s.push_str(", ");
        }
        match *r {
            ServerRef::Host(h) => s.push_str(h),
            ServerRef::Addr(ip, port) => {
                let _ = write!(s, "{}.{}.{}.{}:{}", ip[0], ip[1], ip[2], ip[3], port);
            }
        }
    }
    s
}

/// Query one server.  `pivot_unix` (the trusted floor or current time)
/// resolves the NTP era.
pub fn query_server(
    ip: [u8; 4],
    port: u16,
    pivot_unix: u64,
) -> Result<NtpSample, SyncFailureReason> {
    let mut last = SyncFailureReason::Timeout;
    for attempt in 0..NTP_ATTEMPTS_PER_SERVER {
        let mut nonce = [0u8; 8];
        crate::kernel::rng::getrandom(&mut nonce);
        let req = time_policy::sntp_request(nonce);
        let src_port = 49152u16.wrapping_add(
            ((crate::arch::aarch64::counter_value() as u16) ^ (attempt as u16 * 37)) & 0x3fff,
        );
        let t1 = wallclock::monotonic_ms();
        let _ = net::udp_mailbox_arm(src_port);
        if !dns::send_udp_packet(src_port, ip, port, &req) {
            net::udp_mailbox_disarm(src_port);
            last = SyncFailureReason::UdpSendFailed;
            continue;
        }
        let mut resp = [0u8; time_policy::SNTP_PACKET_LEN];
        let Some(len) = dns::poll_udp_response_from(src_port, ip, port, &mut resp, NTP_TIMEOUT_MS)
        else {
            last = SyncFailureReason::Timeout;
            continue;
        };
        let t4 = wallclock::monotonic_ms();
        let rtt_ms = t4.saturating_sub(t1);
        if rtt_ms > time_policy::MAX_RTT_MS {
            last = SyncFailureReason::Timeout;
            continue;
        }
        let Ok(reply) = time_policy::sntp_parse_reply(&resp[..len], nonce) else {
            last = SyncFailureReason::InvalidServerResponse;
            continue;
        };
        let Some(unix_ms) = time_policy::sample_unix_ms(&reply, pivot_unix, rtt_ms) else {
            last = SyncFailureReason::InvalidServerResponse;
            continue;
        };
        logging::log_network(
            0,
            "ntp-client",
            "receive",
            "sntp",
            logging::LogOutcome::Success,
            &alloc::format!("stratum={} rtt_ms={}", reply.stratum, rtt_ms),
        );
        return Ok(NtpSample {
            unix_ms,
            mono_ms: t4,
            rtt_ms,
            stratum: reply.stratum,
            server_ip: ip,
            port,
        });
    }
    Err(last)
}

/// Query every configured server; fills `out[..answered]`.
pub fn query_configured(
    pivot_unix: u64,
    out: &mut [NtpSample; MAX_SERVERS],
) -> Result<QueryOutcome, SyncFailureReason> {
    if !net::is_up() {
        return Err(SyncFailureReason::NetworkDown);
    }
    let set = configured_servers();
    let mut answered = 0;
    let mut worst: Option<SyncFailureReason> = None;
    for r in &set.refs[..set.count] {
        let res = match *r {
            ServerRef::Addr(ip, port) => query_server(ip, port, pivot_unix),
            ServerRef::Host(h) => match dns::resolve(h) {
                Some(ip) => query_server(ip, time_policy::SNTP_PORT, pivot_unix),
                None => Err(SyncFailureReason::DnsResolveFailed),
            },
        };
        match res {
            Ok(s) => {
                out[answered] = s;
                answered += 1;
            }
            Err(e) => {
                if worst.is_none_or(|w| e.severity() > w.severity()) {
                    worst = Some(e);
                }
            }
        }
    }
    if answered == 0 {
        return Err(worst.unwrap_or(SyncFailureReason::Timeout));
    }
    Ok(QueryOutcome {
        configured: set.count,
        answered,
    })
}

// ── Compatibility surface (CLI, Python, agent job) ──────────────────────────

pub fn sync_time() -> bool {
    sync_time_detailed().is_ok()
}

pub fn sync_time_detailed() -> Result<(), SyncFailureReason> {
    crate::kernel::time_service::sync_now().map(|_| ())
}

/// Unix seconds, or 0 while the wall clock is unset (C ABI below; u32 is
/// fine until 2106).  New code should use `kernel::wallclock` directly.
pub fn current_time_secs() -> u32 {
    wallclock::now_unix_secs().map_or(0, |s| s.min(u64::from(u32::MAX)) as u32)
}

#[no_mangle]
pub extern "C" fn nexusai_ntp_current_secs() -> u32 {
    current_time_secs()
}

pub fn current_time_string() -> String {
    match wallclock::iso8601_now() {
        Some(b) => String::from(core::str::from_utf8(&b).unwrap_or("unsynchronized")),
        None => String::from("unsynchronized"),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NtpDiagnostic {
    pub network_up: bool,
    pub link_configured: bool,
    pub dns_resolvable: bool,
    pub udp_sendable: bool,
}

impl NtpDiagnostic {
    pub fn is_ready(self) -> bool {
        self.network_up && self.link_configured && self.dns_resolvable && self.udp_sendable
    }
}

/// Preflight for `time diag` (unchanged semantics; first default server).
pub fn diagnose_ntp_readiness() -> NtpDiagnostic {
    let network_up = net::is_up();
    let link_configured =
        network_up && net::our_ip() != [0, 0, 0, 0] && net::our_mac() != [0, 0, 0, 0, 0, 0];
    let resolved = if link_configured {
        dns::resolve(DEFAULT_SERVERS[0])
    } else {
        None
    };
    let udp_sendable = match resolved {
        Some(ip) => {
            let src_port =
                49152u16.wrapping_add((crate::arch::aarch64::counter_value() as u16) & 0x3fff);
            dns::send_udp_packet(src_port, ip, time_policy::SNTP_PORT, &[0u8; 48])
        }
        None => false,
    };
    NtpDiagnostic {
        network_up,
        link_configured,
        dns_resolvable: resolved.is_some(),
        udp_sendable,
    }
}

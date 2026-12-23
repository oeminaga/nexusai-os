// DNS resolver for NexusAI OS — RFC 1035 compliant UDP DNS over port 53.
//
// Provides:
//   • A record  (IPv4) lookup via `resolve()`
//   • AAAA record (IPv6) lookup via `resolve6()`
//   • Fixed-size DNS cache with TTL-based invalidation (no heap for cache itself)
//   • Resolvers taken from the interface's Ipv4Config (DHCP option 6 or `net config static … dns`) — no public fallback since 2026-09
//   • UDP send/receive using the virtio-net driver directly
//
// All mutable state lives in a single DnsState behind a raw pointer allocated
// on the heap at init time.  This sidesteps QEMU TCG TLB aliasing on BSS pages
// (same pattern as net.rs).  The OS is single-threaded / cooperative, so no
// locking is required.

use crate::kernel::net::ETH_MTU;

// ── Wire-format layout constants ──────────────────────────────────────────────

const ETH_HDR: usize = 14; // dst(6) + src(6) + ethertype(2)
const IP_HDR: usize = 20; // fixed, no options
const UDP_HDR: usize = 8; // src_port(2) + dst_port(2) + len(2) + cksum(2)
const DNS_HDR: usize = 12; // id(2)+flags(2)+qdcount(2)+ancount(2)+nscount(2)+arcount(2)

const ET_IPV4: u16 = 0x0800;
const IPPROTO_UDP: u8 = 17;
const DNS_PORT: u16 = 53;
/// Reply wait per nameserver query (was a 2M-iteration spin; SVC T8).
const DNS_QUERY_TIMEOUT_MS: u64 = 2_000;

/// ARP wait for the resolver's next hop (the resolver itself when on-link,
/// else the default gateway).
const DNS_ARP_TIMEOUT_MS: u64 = 1_500;

// DNS record types
const QTYPE_A: u16 = 1;
const QTYPE_CNAME: u16 = 5;
const QTYPE_AAAA: u16 = 28;
const QCLASS_IN: u16 = 1;

// DNS header flags
const DNS_QR_RESPONSE: u16 = 0x8000;
const DNS_OPCODE_QUERY: u16 = 0x0000;
const DNS_RD: u16 = 0x0100; // recursion desired
const DNS_RCODE_MASK: u16 = 0x000F;
const DNS_RCODE_OK: u16 = 0;

// DNS message compression pointer indicator (top 2 bits set)
const DNS_PTR_MASK: u8 = 0xC0;

// ── Cache configuration ───────────────────────────────────────────────────────

/// Number of cache entries (fixed, no heap allocation for the array itself).
const CACHE_SIZE: usize = 32;

/// Maximum hostname length stored in a cache entry.
const MAX_HOSTNAME: usize = 64;

/// Sentinel TTL value used to mark an empty cache slot.
const CACHE_EMPTY_TTL: u64 = 0;

// ── TTL clamps (defence against attacker-controlled cache pinning) ───────────
//
// Without clamps a malicious response carrying TTL = 0xFFFFFFFF (≈136 years)
// would pin a poisoned entry in the cache effectively forever.  RFC 1035
// allows arbitrary TTLs, so we clamp on the receive side.

/// Floor (1 minute) — avoids hammering the upstream resolver on nuisance TTL=0.
const DNS_TTL_MIN_SECS: u32 = 60;
/// Ceiling (1 day) — caps an attacker-pinned entry to a one-day blast radius.
const DNS_TTL_MAX_SECS: u32 = 24 * 3600;

// ── Compression-pointer recursion limits ─────────────────────────────────────

/// Maximum DNS name pointer hops we follow during decoding (RFC 1035 has no
/// explicit cap; common resolvers use 8–32).  We pick 8 — enough for any
/// realistic chain, low enough to bound malicious nesting work.
const DNS_MAX_NAME_HOPS: usize = 8;

/// Maximum decoded DNS name length we materialise into a stack buffer for
/// bailiwick comparison.  RFC 1035 caps the wire-form name at 255 octets,
/// which decodes to at most 253 textual characters (no leading/trailing dot).
const DNS_MAX_DECODED_NAME: usize = 255;

// ── Scratch buffers (single-threaded OS – no contention) ─────────────────────
//
// Safety: single-threaded cooperative kernel; no IRQ handler touches these
// buffers.  All accesses occur with interrupts conceptually disabled (no
// preemption in NexusAI OS).

/// Scratch buffer for assembling outgoing Ethernet/IP/UDP/DNS frames.
static mut DNS_TX_BUF: [u8; ETH_HDR + IP_HDR + UDP_HDR + 512] =
    [0u8; ETH_HDR + IP_HDR + UDP_HDR + 512];

/// Scratch buffer for receiving inbound Ethernet frames while polling.
static mut DNS_RX_BUF: [u8; ETH_MTU] = [0u8; ETH_MTU];

// ── Cache entry types ─────────────────────────────────────────────────────────

#[derive(Copy, Clone)]
struct CacheEntryA {
    hostname: [u8; MAX_HOSTNAME],
    hostname_len: u8,
    addr: [u8; 4],
    /// Absolute tick count at which this entry expires.
    expires_at: u64,
}

impl CacheEntryA {
    const fn empty() -> Self {
        Self {
            hostname: [0u8; MAX_HOSTNAME],
            hostname_len: 0,
            addr: [0u8; 4],
            expires_at: CACHE_EMPTY_TTL,
        }
    }

    fn is_valid(&self, now: u64) -> bool {
        self.expires_at != CACHE_EMPTY_TTL && now < self.expires_at
    }

    fn matches(&self, name: &[u8]) -> bool {
        let len = self.hostname_len as usize;
        len == name.len() && self.hostname[..len] == *name
    }
}

#[derive(Copy, Clone)]
struct CacheEntryAAAA {
    hostname: [u8; MAX_HOSTNAME],
    hostname_len: u8,
    addr: [u8; 16],
    expires_at: u64,
}

impl CacheEntryAAAA {
    const fn empty() -> Self {
        Self {
            hostname: [0u8; MAX_HOSTNAME],
            hostname_len: 0,
            addr: [0u8; 16],
            expires_at: CACHE_EMPTY_TTL,
        }
    }

    fn is_valid(&self, now: u64) -> bool {
        self.expires_at != CACHE_EMPTY_TTL && now < self.expires_at
    }

    fn matches(&self, name: &[u8]) -> bool {
        let len = self.hostname_len as usize;
        len == name.len() && self.hostname[..len] == *name
    }
}

// ── Outstanding-query state ──────────────────────────────────────────────────
//
// CRITICAL fixes 2 + 3 + IMPORTANT (source-IP check) all require remembering
// what we sent so we can validate the response.  Because the resolver is
// single-threaded and synchronous (one query in flight at a time), one slot
// is sufficient.
#[derive(Copy, Clone)]
struct OutstandingQuery {
    /// 16-bit transaction ID we randomised for this query.
    txid: u16,
    /// Ephemeral source UDP port we randomised for this query.
    src_port: u16,
    /// Nameserver IPv4 we addressed — required for source-IP verification on
    /// the response (`poll_udp_response` formerly matched only on `dst_port`).
    ns_ip: [u8; 4],
    /// Wire-form QNAME copied from the outgoing request, lower-cased for
    /// case-insensitive bailiwick / question-section comparison.
    qname_wire_lower: [u8; MAX_HOSTNAME + 2],
    qname_wire_len: u16,
    /// Original requested QTYPE (1 or 28).
    qtype: u16,
    /// Original requested QCLASS (1 = IN).
    qclass: u16,
}

impl OutstandingQuery {
    const fn empty() -> Self {
        Self {
            txid: 0,
            src_port: 0,
            ns_ip: [0; 4],
            qname_wire_lower: [0u8; MAX_HOSTNAME + 2],
            qname_wire_len: 0,
            qtype: 0,
            qclass: 0,
        }
    }
}

// ── DNS state ─────────────────────────────────────────────────────────────────

struct DnsState {
    /// A-record cache.
    cache_a: [CacheEntryA; CACHE_SIZE],
    /// AAAA-record cache.
    cache_aaaa: [CacheEntryAAAA; CACHE_SIZE],
    /// Currently outstanding (in-flight) query, used to validate the matching
    /// response.  Single-threaded resolver → single slot.
    outstanding: OutstandingQuery,
}

impl DnsState {
    const fn new() -> Self {
        Self {
            cache_a: [CacheEntryA::empty(); CACHE_SIZE],
            cache_aaaa: [CacheEntryAAAA::empty(); CACHE_SIZE],
            outstanding: OutstandingQuery::empty(),
        }
    }

    /// Allocate a non-monotonic ephemeral source port in the IANA range
    /// 49152..=65535 — defence-in-depth against off-path Kaminsky attacks
    /// where the attacker guesses both txid AND port.
    // 2026-10-29 (IEC 62304 §5.5.2): stateless today (kernel RNG); `&mut self` is reserved for per-resolver state without an API break.
    #[allow(clippy::unused_self)]
    fn alloc_src_port(&mut self) -> u16 {
        let mut buf = [0u8; 2];
        crate::kernel::rng::getrandom(&mut buf);
        let raw = u16::from_be_bytes(buf);
        // Map into 49152..=65535 (16384 entries, mask the low 14 bits).
        0xC000 | (raw & 0x3FFF)
    }
}

/// Heap-allocated `DnsState` pointer.  Avoids BSS TLB aliasing (same pattern as
/// net.rs NET pointer).
///
/// Safety: single-threaded cooperative kernel; this pointer is written exactly
/// once during `dns::init()` and only read thereafter from the same thread.
static mut DNS: *mut DnsState = core::ptr::null_mut();

// ── Initialisation ────────────────────────────────────────────────────────────

/// Initialise the DNS resolver.  Must be called after `net::init()`.
/// Calling more than once is a no-op.
pub fn init() {
    // Safety: single-threaded cooperative kernel; DNS is only written here.
    unsafe {
        if !DNS.is_null() {
            return;
        }
        let boxed = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(DnsState::new()));
        core::ptr::write_volatile(core::ptr::addr_of_mut!(DNS), boxed);
    }
    crate::kernel::logging::log_network(
        monotonic_ticks(),
        "dns",
        "resolver-init",
        "resolvers-from-ipv4-config",
        crate::kernel::logging::LogOutcome::Info,
        "resolver-initialised",
    );
}

fn state() -> Option<&'static mut DnsState> {
    // Safety: single-threaded cooperative kernel; DNS is only ever null before
    // init() completes, and init() is called before any lookup.
    unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(DNS));
        if ptr.is_null() {
            None
        } else {
            Some(&mut *ptr)
        }
    }
}

// ── Hostname sanitisation ────────────────────────────────────────────────────
//
// IMPORTANT fix: reject CR/LF/NUL/control bytes and any character outside
// `[A-Za-z0-9.\-_]`.  Without this an attacker who controls the hostname
// argument (e.g. via a query-string-style injection in a higher layer) could
// smuggle DNS labels or break the wire encoding.
fn is_valid_hostname(name: &str) -> bool {
    if name.is_empty() || name.len() >= MAX_HOSTNAME {
        return false;
    }
    for &b in name.as_bytes() {
        let allowed = matches!(b,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'-' | b'_'
        );
        if !allowed {
            return false;
        }
    }
    true
}

// ── Audit helpers (DNS-specific resources) ──────────────────────────────────
//
// We use AuditAction::NetDeny + AuditResult::Denied to surface DNS-layer
// drops so the chain of evidence stays consistent with NET-001 enforcement.
// Resources are short, ASCII, < 64 bytes — fits the audit chain whitelist.
fn audit_dns_drop(resource: &'static str) {
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::NetDeny,
        resource,
        crate::kernel::audit::AuditResult::Denied,
        0,
    );
}

// ── Public API ────────────────────────────────────────────────────────────────

/// Resolve a hostname to an IPv4 address (A record).
/// Checks the cache first, then issues a blocking DNS query.
/// Returns `None` on timeout, NXDOMAIN, or if the network is down.
///
/// NET-001 gate: refuses to issue a query for any hostname that the policy
/// allow-list does not explicitly permit — defeats DNS-tunnel exfiltration
/// where a script otherwise gated by `is_allowed` for HTTP/HTTPS could
/// still emit DNS queries to attacker-controlled nameservers.
pub fn resolve(hostname: &str) -> Option<[u8; 4]> {
    if !is_valid_hostname(hostname) {
        audit_dns_drop("dns_invalid_hostname");
        crate::drivers::uart::Uart::new().write_line("dns: drop invalid-hostname");
        return None;
    }
    if !crate::kernel::net_policy::NET_POLICY.is_allowed(hostname) {
        crate::kernel::net_policy::audit_net_deny_host(hostname);
        crate::drivers::uart::Uart::new().write_line("dns: drop net-policy-deny");
        return None;
    }
    resolve_vouched(hostname)
}

/// [`resolve`] without the allow-list (2026-12-23).  ONLY for the host name
/// of a remote medical server an Admin entered in `medical remote` or
/// `medical send` (`med_link`; owner decision 2026-12-23): the entry is the
/// permission, and it must not open the name to every other caller.
pub fn resolve_vouched(hostname: &str) -> Option<[u8; 4]> {
    if !is_valid_hostname(hostname) {
        return None;
    }

    // Ensure the resolver is initialised.
    if state().is_none() {
        init();
    }

    let now = monotonic_ticks();

    // 1. Cache hit?
    {
        let Some(st) = state() else {
            crate::drivers::uart::Uart::new().write_line("dns: drop state-uninit");
            return None;
        };
        for entry in &st.cache_a {
            if entry.is_valid(now) && entry.matches(hostname.as_bytes()) {
                return Some(entry.addr);
            }
        }
    }

    // 2. Query the resolvers the interface configuration carries (DHCP
    //    option 6, or `net config static … dns`).  There is deliberately NO
    //    public fallback: until 2026-09 lookups fell back to Google
    //    (8.8.8.8/8.8.4.4), the Wi-Fi/cellular stubs' DNS and QEMU SLiRP
    //    addresses, leaking clinical hostnames off-network whenever the
    //    local resolver was slow (gap review networking-14).
    let resolvers = crate::kernel::net::ipv4_config().dns;
    if resolvers.iter().all(Option::is_none) {
        audit_dns_drop("dns_no_resolver");
        // Logged, not printed (2026-10-03): every lookup without a resolver
        // used to write this line to the console, flooding it on networks
        // whose DHCP hands out no DNS.  `cat /var/logging.log` shows it; the
        // fix is still `net config static … dns <ip>`.
        crate::kernel::logging::log_network(
            monotonic_ticks(),
            "dns",
            "query",
            "resolver",
            crate::kernel::logging::LogOutcome::Failure,
            "no-resolver-configured",
        );
        return None;
    }
    for ns in resolvers.iter().flatten() {
        if let Some(addr) = query_a_with_retry(hostname, *ns, 2) {
            return Some(addr);
        }
    }
    let first = resolvers.iter().flatten().next().copied();
    let hop_resolved = first
        .and_then(crate::kernel::net::next_hop)
        .and_then(crate::kernel::net::cached_mac)
        .is_some();
    crate::drivers::uart::Uart::new().write_line(if hop_resolved {
        "dns: drop query-no-response (all configured resolvers failed)"
    } else {
        "dns: drop next-hop-unresolved (resolver or gateway did not answer ARP)"
    });
    None
}

fn query_a_with_retry(hostname: &str, ns: [u8; 4], attempts: u8) -> Option<[u8; 4]> {
    let max_attempts = attempts.max(1);
    for _ in 0..max_attempts {
        if let Some(addr) = query_a(hostname, ns) {
            return Some(addr);
        }
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        crate::kernel::cli::poll();
        crate::drivers::virtio_input::poll();
    }
    None
}

/// Resolve a hostname to an IPv6 address (AAAA record).
///
/// NET-001 gate: refused unconditionally until IPv6 policy support lands —
/// `NET_POLICY` is IPv4-only and a successful AAAA lookup would let any
/// caller that uses the result bypass the v4 allow-list.  Returns `None`
/// and emits an `AuditAction::NetDeny` event for any non-empty input.
pub fn resolve6(hostname: &str) -> Option<[u8; 16]> {
    if !hostname.is_empty() {
        crate::kernel::net_policy::audit_net_deny_host(hostname);
    }
    None
}

/// IPv6 resolver kept private until `NET_POLICY` supports v6 prefixes — the
/// public entry point above refuses every AAAA lookup.  The body is left
/// here so wiring is one line away once IPv6 policy support lands.
#[allow(dead_code)]
fn resolve6_internal_unused(hostname: &str) -> Option<[u8; 16]> {
    if !is_valid_hostname(hostname) {
        audit_dns_drop("dns_invalid_hostname");
        return None;
    }
    if state().is_none() {
        init();
    }
    let now = monotonic_ticks();
    {
        let st = state()?;
        for entry in &st.cache_aaaa {
            if entry.is_valid(now) && entry.matches(hostname.as_bytes()) {
                return Some(entry.addr);
            }
        }
    }
    for ns in crate::kernel::net::ipv4_config().dns.iter().flatten() {
        if let Some(addr) = query_aaaa(hostname, *ns) {
            return Some(addr);
        }
    }
    None
}

// ── Query helpers ─────────────────────────────────────────────────────────────

/// Build a DNS question payload into `buf`, returning the number of bytes written.
/// Format: DNS header (12 bytes) + QNAME labels + QTYPE(2) + QCLASS(2).
fn build_query(id: u16, hostname: &str, qtype: u16, buf: &mut [u8]) -> usize {
    if buf.len() < DNS_HDR + hostname.len() + 2 + 4 {
        return 0;
    }

    // Header: ID | flags (QR=0, OPCODE=0, RD=1) | QDCOUNT=1 | AN/NS/AR = 0
    let flags: u16 = DNS_OPCODE_QUERY | DNS_RD;
    buf[0..2].copy_from_slice(&id.to_be_bytes());
    buf[2..4].copy_from_slice(&flags.to_be_bytes());
    buf[4..6].copy_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    buf[6..8].copy_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    buf[8..10].copy_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    buf[10..12].copy_from_slice(&0u16.to_be_bytes()); // ARCOUNT

    // QNAME: split hostname on '.' and write each label as length-prefixed bytes.
    let mut pos = DNS_HDR;
    for label in hostname.split('.') {
        let label_bytes = label.as_bytes();
        if label_bytes.is_empty() {
            continue;
        }
        let label_len = label_bytes.len().min(63);
        if pos + 1 + label_len > buf.len() {
            return 0;
        }
        buf[pos] = label_len as u8;
        pos += 1;
        buf[pos..pos + label_len].copy_from_slice(&label_bytes[..label_len]);
        pos += label_len;
    }
    // Root label (zero terminator)
    if pos >= buf.len() {
        return 0;
    }
    buf[pos] = 0;
    pos += 1;

    // QTYPE + QCLASS
    if pos + 4 > buf.len() {
        return 0;
    }
    buf[pos..pos + 2].copy_from_slice(&qtype.to_be_bytes());
    buf[pos + 2..pos + 4].copy_from_slice(&QCLASS_IN.to_be_bytes());
    pos + 4
}

/// Allocate the next query ID — fully random per RFC 5452 §9.2.
///
/// Pre-fix this was a monotonic 16-bit counter starting at 0x1000, leaving an
/// off-path attacker only ~12 bits of entropy to brute-force during the
/// in-flight window (Kaminsky DNS poisoning).  Now drawn from the kernel
/// CSPRNG on every call.
fn next_query_id() -> u16 {
    let mut buf = [0u8; 2];
    crate::kernel::rng::getrandom(&mut buf);
    u16::from_be_bytes(buf)
}

/// Convert ASCII byte to lowercase, leaving non-letters unchanged.  Used for
/// case-insensitive QNAME comparison (DNS labels are case-insensitive but
/// case-preserving on the wire — RFC 1035 §2.3.3).
#[inline]
fn ascii_to_lower(b: u8) -> u8 {
    if b.is_ascii_uppercase() {
        b + 32
    } else {
        b
    }
}

/// Compute the wire-format encoding of `hostname` (length-prefixed labels +
/// root terminator) into `out`, lower-cased for case-insensitive matching.
/// Returns the number of bytes written, or `None` on overflow / malformed input.
fn write_qname_wire_lower(hostname: &str, out: &mut [u8]) -> Option<usize> {
    let mut pos = 0usize;
    for label in hostname.split('.') {
        let label_bytes = label.as_bytes();
        if label_bytes.is_empty() {
            continue;
        }
        let label_len = label_bytes.len();
        if label_len > 63 {
            return None;
        }
        if pos + 1 + label_len > out.len() {
            return None;
        }
        out[pos] = label_len as u8;
        pos += 1;
        for (i, &b) in label_bytes.iter().enumerate() {
            out[pos + i] = ascii_to_lower(b);
        }
        pos += label_len;
    }
    if pos >= out.len() {
        return None;
    }
    out[pos] = 0;
    Some(pos + 1)
}

/// Verify the response question section matches the request we sent.
/// CRITICAL fix #2 — pre-fix this section was skipped without comparison.
///
/// On match returns the byte offset of the first answer RR.  On mismatch
/// returns `None` and audits.
fn verify_response_question(msg: &[u8], q: &OutstandingQuery) -> Option<usize> {
    // Decode the response QNAME into a lower-cased buffer.
    let mut decoded = [0u8; DNS_MAX_DECODED_NAME];
    let (decoded_len, after_qname) = decode_name(msg, DNS_HDR, &mut decoded)?;
    // After QNAME we expect QTYPE(2) + QCLASS(2).
    if after_qname + 4 > msg.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([msg[after_qname], msg[after_qname + 1]]);
    let qclass = u16::from_be_bytes([msg[after_qname + 2], msg[after_qname + 3]]);

    // QNAME comparison: `decode_name` yields DOTTED lower-case text
    // ("pool.ntp.org"), so the query side must be converted to the same
    // form.  2026-09-11 incident: this compared the dotted decode against
    // the raw WIRE bytes (length-prefix bytes included), which can never
    // match — every response was dropped here and ALL DNS resolution
    // (NTP, weather, web-search) was silently dead.  Caught by on-device
    // QEMU debug: responses arrived but failed question verification.
    let mut want = [0u8; DNS_MAX_DECODED_NAME];
    let want_len = qname_wire_to_dotted_lower(q, &mut want)?;

    if decoded_len != want_len {
        return None;
    }
    if decoded[..decoded_len] != want[..want_len] {
        return None;
    }
    if qtype != q.qtype || qclass != q.qclass {
        return None;
    }
    Some(after_qname + 4)
}

/// Convert TTL (seconds) clamped to safe range, into expiry ticks.
fn ttl_to_expires_at(ttl_secs: u32, now: u64) -> u64 {
    let ttl_clamped = ttl_secs.clamp(DNS_TTL_MIN_SECS, DNS_TTL_MAX_SECS);
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let ttl_ticks = u64::from(ttl_clamped).saturating_mul(freq);
    now.saturating_add(ttl_ticks)
}

/// Issue a blocking A-record query for `hostname` against `ns`.
/// Caches the result on success and returns the IPv4 address.
fn query_a(hostname: &str, ns: [u8; 4]) -> Option<[u8; 4]> {
    // Refuse to send until the next hop's MAC is resolved — sending DNS to
    // the broadcast MAC lets every host on the segment race the legitimate
    // answer (CRITICAL fix #6).  The next hop is the resolver itself when
    // on-link, else the default gateway (net_route::next_hop).
    if crate::kernel::net::resolve_dst_mac_blocking(ns, DNS_ARP_TIMEOUT_MS).is_none() {
        audit_dns_drop("dns_no_next_hop");
        return None;
    }

    let id = next_query_id();

    // Stage the outstanding-query slot.
    {
        let st = state()?;
        let mut wire = [0u8; MAX_HOSTNAME + 2];
        let wire_len = write_qname_wire_lower(hostname, &mut wire)?;
        st.outstanding = OutstandingQuery {
            txid: id,
            src_port: st.alloc_src_port(),
            ns_ip: ns,
            qname_wire_lower: wire,
            qname_wire_len: wire_len as u16,
            qtype: QTYPE_A,
            qclass: QCLASS_IN,
        };
    }

    let (src_port, ns_ip) = {
        let st = state()?;
        (st.outstanding.src_port, st.outstanding.ns_ip)
    };

    let mut payload_buf = [0u8; 512];
    let payload_len = build_query(id, hostname, QTYPE_A, &mut payload_buf);
    if payload_len == 0 {
        return None;
    }

    let _ = crate::kernel::net::udp_mailbox_arm(src_port);
    if !send_udp_packet(src_port, ns_ip, DNS_PORT, &payload_buf[..payload_len]) {
        crate::kernel::net::udp_mailbox_disarm(src_port);
        return None;
    }

    let mut rx_buf = [0u8; 512];
    let recv_len = poll_udp_response(src_port, ns_ip, DNS_PORT, &mut rx_buf, DNS_QUERY_TIMEOUT_MS)?;

    // Validate the response header.
    if recv_len < DNS_HDR {
        return None;
    }
    let resp_id = u16::from_be_bytes([rx_buf[0], rx_buf[1]]);
    if resp_id != id {
        audit_dns_drop("dns_txid_mismatch");
        return None;
    }
    let flags = u16::from_be_bytes([rx_buf[2], rx_buf[3]]);
    if flags & DNS_QR_RESPONSE == 0 {
        return None;
    }
    if flags & DNS_RCODE_MASK != DNS_RCODE_OK {
        return None;
    }
    let ancount = u16::from_be_bytes([rx_buf[6], rx_buf[7]]) as usize;
    if ancount == 0 {
        return None;
    }

    // CRITICAL fix #2: validate the response question matches our request.
    let pos = {
        let st = state()?;
        let q = st.outstanding;
        if let Some(p) = verify_response_question(&rx_buf[..recv_len], &q) {
            p
        } else {
            audit_dns_drop("dns_response_mismatch");
            return None;
        }
    };

    // Parse answer records looking for an A record matching the queried name.
    let (addr, ttl) = {
        let st = state()?;
        let q = st.outstanding;
        if let Some(v) = parse_a_record(&rx_buf[..recv_len], pos, ancount, &q) {
            v
        } else {
            audit_dns_drop("dns_answer_unexpected");
            return None;
        }
    };

    // IMPORTANT fix: re-check NET-001 IP allow-list on the resolved address
    // before caching.  Otherwise an attacker-controlled response could install
    // a non-allowed IP that the higher-layer cache would happily return.
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(addr) {
        crate::kernel::net_policy::audit_net_deny_ip(addr);
        return None;
    }

    let now = monotonic_ticks();
    let expires_at = ttl_to_expires_at(ttl, now);
    let st = state()?;
    cache_store_a(st, hostname, addr, expires_at);

    Some(addr)
}

/// Issue a blocking AAAA-record query for `hostname` against `ns`.
/// Caches the result on success and returns the IPv6 address.
fn query_aaaa(hostname: &str, ns: [u8; 4]) -> Option<[u8; 16]> {
    // Refuse to send until the next hop's MAC is resolved — sending DNS to
    // the broadcast MAC lets every host on the segment race the legitimate
    // answer (CRITICAL fix #6).  The next hop is the resolver itself when
    // on-link, else the default gateway (net_route::next_hop).
    if crate::kernel::net::resolve_dst_mac_blocking(ns, DNS_ARP_TIMEOUT_MS).is_none() {
        audit_dns_drop("dns_no_next_hop");
        return None;
    }

    let id = next_query_id();

    {
        let st = state()?;
        let mut wire = [0u8; MAX_HOSTNAME + 2];
        let wire_len = write_qname_wire_lower(hostname, &mut wire)?;
        st.outstanding = OutstandingQuery {
            txid: id,
            src_port: st.alloc_src_port(),
            ns_ip: ns,
            qname_wire_lower: wire,
            qname_wire_len: wire_len as u16,
            qtype: QTYPE_AAAA,
            qclass: QCLASS_IN,
        };
    }

    let (src_port, ns_ip) = {
        let st = state()?;
        (st.outstanding.src_port, st.outstanding.ns_ip)
    };

    let mut payload_buf = [0u8; 512];
    let payload_len = build_query(id, hostname, QTYPE_AAAA, &mut payload_buf);
    if payload_len == 0 {
        return None;
    }

    let _ = crate::kernel::net::udp_mailbox_arm(src_port);
    if !send_udp_packet(src_port, ns_ip, DNS_PORT, &payload_buf[..payload_len]) {
        crate::kernel::net::udp_mailbox_disarm(src_port);
        return None;
    }

    let mut rx_buf = [0u8; 512];
    let recv_len = poll_udp_response(src_port, ns_ip, DNS_PORT, &mut rx_buf, DNS_QUERY_TIMEOUT_MS)?;

    if recv_len < DNS_HDR {
        return None;
    }
    let resp_id = u16::from_be_bytes([rx_buf[0], rx_buf[1]]);
    if resp_id != id {
        audit_dns_drop("dns_txid_mismatch");
        return None;
    }
    let flags = u16::from_be_bytes([rx_buf[2], rx_buf[3]]);
    if flags & DNS_QR_RESPONSE == 0 {
        return None;
    }
    if flags & DNS_RCODE_MASK != DNS_RCODE_OK {
        return None;
    }
    let ancount = u16::from_be_bytes([rx_buf[6], rx_buf[7]]) as usize;
    if ancount == 0 {
        return None;
    }

    let pos = {
        let st = state()?;
        let q = st.outstanding;
        if let Some(p) = verify_response_question(&rx_buf[..recv_len], &q) {
            p
        } else {
            audit_dns_drop("dns_response_mismatch");
            return None;
        }
    };

    let (addr, ttl) = {
        let st = state()?;
        let q = st.outstanding;
        if let Some(v) = parse_aaaa_record(&rx_buf[..recv_len], pos, ancount, &q) {
            v
        } else {
            audit_dns_drop("dns_answer_unexpected");
            return None;
        }
    };

    let now = monotonic_ticks();
    let expires_at = ttl_to_expires_at(ttl, now);
    let st = state()?;
    cache_store_aaaa(st, hostname, addr, expires_at);

    Some(addr)
}

// ── DNS response parsing ──────────────────────────────────────────────────────

/// Decode a DNS name starting at `pos` into `out`, lower-cased and *without*
/// the root-label terminator.  Returns `(decoded_len, after_name_offset)`
/// where `after_name_offset` is the message-offset of the first byte AFTER
/// the on-the-wire name (= offset of the field that follows it).
///
/// CRITICAL fix #4 — compression pointers are now validated:
///   • offset must be strictly less than the position of the pointer byte
///     (RFC 1035 §4.1.4 only allows backward references)
///   • offset must be `< msg.len()`
///   • we cap recursion at `DNS_MAX_NAME_HOPS` and refuse to revisit any
///     offset (loop detection — pre-fix a self-referential pointer would
///     hang the kernel).
fn decode_name(msg: &[u8], start: usize, out: &mut [u8]) -> Option<(usize, usize)> {
    let mut pos = start;
    // `after` is `Some(_)` once we have followed a compression pointer — we
    // must continue advancing the original-stream cursor past the FIRST
    // pointer's two bytes, not past the chased target.
    let mut after: Option<usize> = None;
    let mut decoded_len = 0usize;
    let mut hops = 0usize;
    let mut visited = [usize::MAX; DNS_MAX_NAME_HOPS];

    loop {
        if pos >= msg.len() {
            return None;
        }
        let len = msg[pos];
        if len == 0 {
            // Root label terminator.
            let after_name = after.unwrap_or(pos + 1);
            return Some((decoded_len, after_name));
        }
        if len & DNS_PTR_MASK == DNS_PTR_MASK {
            // 2-byte compression pointer.
            if pos + 2 > msg.len() {
                return None;
            }
            // The ORIGINAL cursor advances 2 bytes past the pointer location;
            // record this only on the FIRST pointer we follow.
            if after.is_none() {
                after = Some(pos + 2);
            }

            let target = (((len & 0x3F) as usize) << 8) | (msg[pos + 1] as usize);
            // Backward references only — RFC 1035 §4.1.4.
            if target >= pos {
                return None;
            }
            if target >= msg.len() {
                return None;
            }

            // Recursion + loop checks.
            if hops >= DNS_MAX_NAME_HOPS {
                return None;
            }
            for &v in &visited[..hops] {
                if v == target {
                    return None;
                }
            }
            visited[hops] = target;
            hops += 1;

            pos = target;
            continue;
        }
        // High-bit reserved combinations (0b10xxxxxx, 0b01xxxxxx) are illegal.
        if len & 0xC0 != 0 {
            return None;
        }
        let label_len = len as usize;
        if label_len > 63 {
            return None;
        }
        if pos + 1 + label_len > msg.len() {
            return None;
        }
        // Append "." separator between labels (none for the very first).
        if decoded_len > 0 {
            if decoded_len >= out.len() {
                return None;
            }
            out[decoded_len] = b'.';
            decoded_len += 1;
        }
        if decoded_len + label_len > out.len() {
            return None;
        }
        for i in 0..label_len {
            out[decoded_len + i] = ascii_to_lower(msg[pos + 1 + i]);
        }
        decoded_len += label_len;
        pos += 1 + label_len;
    }
}

/// Decode a name and verify it equals the bailiwick QNAME from the
/// outstanding query.  CRITICAL fix #3 — pre-fix the answer NAME was never
/// compared to the queried name, allowing a forged answer for any other
/// hostname to be accepted.
fn decode_and_check_name(msg: &[u8], pos: usize, q: &OutstandingQuery) -> Option<usize> {
    let mut decoded = [0u8; DNS_MAX_DECODED_NAME];
    let (decoded_len, after) = decode_name(msg, pos, &mut decoded)?;

    // Same dotted-vs-wire fix as verify_response_question (2026-09-11):
    // compare decode_name's dotted output against the query name converted
    // to dotted form, never the raw wire bytes.
    let mut want = [0u8; DNS_MAX_DECODED_NAME];
    let want_len = qname_wire_to_dotted_lower(q, &mut want)?;
    if decoded_len != want_len {
        return None;
    }
    if decoded[..decoded_len] != want[..want_len] {
        return None;
    }
    Some(after)
}

fn qname_wire_to_dotted_lower(q: &OutstandingQuery, out: &mut [u8]) -> Option<usize> {
    let mut src = 0usize;
    let mut dst = 0usize;
    let wire_len = q.qname_wire_len as usize;
    if wire_len == 0 || wire_len > q.qname_wire_lower.len() {
        return None;
    }

    while src < wire_len {
        let label_len = q.qname_wire_lower[src] as usize;
        src += 1;
        if label_len == 0 {
            break;
        }
        if src + label_len > wire_len {
            return None;
        }
        if dst != 0 {
            if dst >= out.len() {
                return None;
            }
            out[dst] = b'.';
            dst += 1;
        }
        if dst + label_len > out.len() {
            return None;
        }
        out[dst..dst + label_len].copy_from_slice(&q.qname_wire_lower[src..src + label_len]);
        dst += label_len;
        src += label_len;
    }
    Some(dst)
}

/// Parse answer records looking for the first A record whose NAME equals the
/// queried hostname.  Returns `(ipv4, ttl_seconds)` or `None`.
///
/// Bailiwick enforcement: every answer NAME is decoded and compared to the
/// outstanding-query QNAME.  Mismatched answers are skipped (not fatal — a
/// well-formed response may carry CNAME chains or unrelated additional RRs;
/// we just decline to harvest them).
fn parse_a_record(
    msg: &[u8],
    mut pos: usize,
    ancount: usize,
    q: &OutstandingQuery,
) -> Option<([u8; 4], u32)> {
    let mut target_name = [0u8; DNS_MAX_DECODED_NAME];
    let mut target_len = qname_wire_to_dotted_lower(q, &mut target_name)?;
    let mut rr_name = [0u8; DNS_MAX_DECODED_NAME];
    let mut cname_name = [0u8; DNS_MAX_DECODED_NAME];

    for _ in 0..ancount {
        if pos >= msg.len() {
            return None;
        }
        let (rr_len, after_name) = decode_name(msg, pos, &mut rr_name)?;

        if after_name + 10 > msg.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([msg[after_name], msg[after_name + 1]]);
        let rclass = u16::from_be_bytes([msg[after_name + 2], msg[after_name + 3]]);
        let ttl = u32::from_be_bytes([
            msg[after_name + 4],
            msg[after_name + 5],
            msg[after_name + 6],
            msg[after_name + 7],
        ]);
        let rdlength = u16::from_be_bytes([msg[after_name + 8], msg[after_name + 9]]) as usize;
        let rd_off = after_name + 10;

        if rd_off + rdlength > msg.len() {
            return None;
        }

        if rtype == QTYPE_CNAME
            && rclass == QCLASS_IN
            && rr_len == target_len
            && rr_name[..rr_len] == target_name[..target_len]
        {
            let (cname_len, _) = decode_name(msg, rd_off, &mut cname_name)?;
            if cname_len == 0 || cname_len > target_name.len() {
                return None;
            }
            target_name[..cname_len].copy_from_slice(&cname_name[..cname_len]);
            target_len = cname_len;
            pos = rd_off + rdlength;
            continue;
        }

        if rtype == QTYPE_A
            && rclass == QCLASS_IN
            && rdlength == 4
            && rr_len == target_len
            && rr_name[..rr_len] == target_name[..target_len]
        {
            let addr = [
                msg[rd_off],
                msg[rd_off + 1],
                msg[rd_off + 2],
                msg[rd_off + 3],
            ];
            return Some((addr, ttl));
        }
        pos = rd_off + rdlength;
    }
    None
}

/// Parse answer records looking for the first AAAA record whose NAME equals
/// the queried hostname.  Returns `(ipv6, ttl_seconds)` or `None`.
fn parse_aaaa_record(
    msg: &[u8],
    mut pos: usize,
    ancount: usize,
    q: &OutstandingQuery,
) -> Option<([u8; 16], u32)> {
    let mut target_name = [0u8; DNS_MAX_DECODED_NAME];
    let mut target_len = qname_wire_to_dotted_lower(q, &mut target_name)?;
    let mut rr_name = [0u8; DNS_MAX_DECODED_NAME];
    let mut cname_name = [0u8; DNS_MAX_DECODED_NAME];

    for _ in 0..ancount {
        if pos >= msg.len() {
            return None;
        }
        let (rr_len, after_name) = decode_name(msg, pos, &mut rr_name)?;

        if after_name + 10 > msg.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([msg[after_name], msg[after_name + 1]]);
        let rclass = u16::from_be_bytes([msg[after_name + 2], msg[after_name + 3]]);
        let ttl = u32::from_be_bytes([
            msg[after_name + 4],
            msg[after_name + 5],
            msg[after_name + 6],
            msg[after_name + 7],
        ]);
        let rdlength = u16::from_be_bytes([msg[after_name + 8], msg[after_name + 9]]) as usize;
        let rd_off = after_name + 10;

        if rd_off + rdlength > msg.len() {
            return None;
        }

        if rtype == QTYPE_CNAME
            && rclass == QCLASS_IN
            && rr_len == target_len
            && rr_name[..rr_len] == target_name[..target_len]
        {
            let (cname_len, _) = decode_name(msg, rd_off, &mut cname_name)?;
            if cname_len == 0 || cname_len > target_name.len() {
                return None;
            }
            target_name[..cname_len].copy_from_slice(&cname_name[..cname_len]);
            target_len = cname_len;
            pos = rd_off + rdlength;
            continue;
        }

        if rtype == QTYPE_AAAA
            && rclass == QCLASS_IN
            && rdlength == 16
            && rr_len == target_len
            && rr_name[..rr_len] == target_name[..target_len]
        {
            let mut addr = [0u8; 16];
            addr.copy_from_slice(&msg[rd_off..rd_off + 16]);
            return Some((addr, ttl));
        }
        pos = rd_off + rdlength;
    }
    None
}

// ── Cache helpers ─────────────────────────────────────────────────────────────

fn cache_store_a(st: &mut DnsState, hostname: &str, addr: [u8; 4], expires_at: u64) {
    let name_bytes = hostname.as_bytes();
    let name_len = name_bytes.len().min(MAX_HOSTNAME);

    // Overwrite the first expired or empty slot.
    let now = monotonic_ticks();
    for entry in &mut st.cache_a {
        if !entry.is_valid(now) {
            entry.hostname[..name_len].copy_from_slice(&name_bytes[..name_len]);
            entry.hostname_len = name_len as u8;
            entry.addr = addr;
            entry.expires_at = expires_at;
            return;
        }
    }

    // All slots occupied and still valid: evict slot 0 (FIFO).
    let entry = &mut st.cache_a[0];
    entry.hostname[..name_len].copy_from_slice(&name_bytes[..name_len]);
    entry.hostname_len = name_len as u8;
    entry.addr = addr;
    entry.expires_at = expires_at;
}

fn cache_store_aaaa(st: &mut DnsState, hostname: &str, addr: [u8; 16], expires_at: u64) {
    let name_bytes = hostname.as_bytes();
    let name_len = name_bytes.len().min(MAX_HOSTNAME);

    let now = monotonic_ticks();
    for entry in &mut st.cache_aaaa {
        if !entry.is_valid(now) {
            entry.hostname[..name_len].copy_from_slice(&name_bytes[..name_len]);
            entry.hostname_len = name_len as u8;
            entry.addr = addr;
            entry.expires_at = expires_at;
            return;
        }
    }

    let entry = &mut st.cache_aaaa[0];
    entry.hostname[..name_len].copy_from_slice(&name_bytes[..name_len]);
    entry.hostname_len = name_len as u8;
    entry.addr = addr;
    entry.expires_at = expires_at;
}

/// Evict all cache entries that have expired as of `now`.
/// Can be called from the main poll loop to keep the cache tidy.
pub fn cache_evict_expired() {
    let Some(st) = state() else {
        return;
    };
    let now = monotonic_ticks();
    for entry in &mut st.cache_a {
        if !entry.is_valid(now) {
            entry.expires_at = CACHE_EMPTY_TTL;
        }
    }
    for entry in &mut st.cache_aaaa {
        if !entry.is_valid(now) {
            entry.expires_at = CACHE_EMPTY_TTL;
        }
    }
}

// ── Monotonic tick helper ─────────────────────────────────────────────────────

#[inline]
fn monotonic_ticks() -> u64 {
    crate::arch::aarch64::counter_value()
}

// ── UDP send / receive over raw virtio-net ────────────────────────────────────
//
// These functions bypass the TCP-only net.rs layer and build Ethernet/IP/UDP
// frames directly.  They follow the same pattern as send_tcp_segment() in
// net.rs: assemble the frame into a static scratch buffer, hand it to the
// VirtioNet device, then spin-poll for a matching UDP response.

/// Compute the standard IPv4 header checksum over a 20-byte header.
fn ip_checksum(hdr: &mut [u8; IP_HDR]) -> u16 {
    let mut sum: u32 = 0;
    for i in (0..IP_HDR).step_by(2) {
        sum += u32::from(u16::from_be_bytes([hdr[i], hdr[i + 1]]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Compute the UDP checksum using the IPv4 pseudo-header.
fn udp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], udp_seg: &[u8]) -> u16 {
    let len = udp_seg.len();
    let mut sum: u32 = 0;
    // IPv4 pseudo-header: src_ip + dst_ip + zero + proto + UDP length
    sum += u32::from(u16::from_be_bytes([src_ip[0], src_ip[1]]));
    sum += u32::from(u16::from_be_bytes([src_ip[2], src_ip[3]]));
    sum += u32::from(u16::from_be_bytes([dst_ip[0], dst_ip[1]]));
    sum += u32::from(u16::from_be_bytes([dst_ip[2], dst_ip[3]]));
    sum += u32::from(IPPROTO_UDP);
    sum += len as u32;
    // UDP segment bytes
    let mut i = 0;
    while i + 1 < udp_seg.len() {
        sum += u32::from(u16::from_be_bytes([udp_seg[i], udp_seg[i + 1]]));
        i += 2;
    }
    if i < udp_seg.len() {
        sum += u32::from(udp_seg[i]) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Send a single UDP datagram.
///
/// Builds a complete Ethernet/IPv4/UDP frame and submits it to the virtio-net
/// device.  Uses our own IP/MAC from net.rs and the destination's next-hop MAC (on-link host or default gateway).
///
/// Returns `true` if the frame was handed to the driver, `false` if the network
/// is not up or the payload is too large.
pub fn send_udp_packet(src_port: u16, dst_ip: [u8; 4], dst_port: u16, payload: &[u8]) -> bool {
    const MAX_UDP_PAYLOAD: usize = 512 - UDP_HDR;
    if payload.len() > MAX_UDP_PAYLOAD {
        return false;
    }
    if !crate::kernel::net::is_up() {
        return false;
    }

    let our_ip = crate::kernel::net::our_ip();
    let our_mac = crate::kernel::net::our_mac();
    let Some(dst_mac) = crate::kernel::net::resolve_dst_mac_blocking(dst_ip, DNS_ARP_TIMEOUT_MS)
    else {
        return false;
    };

    let udp_total = UDP_HDR + payload.len();
    let ip_total = IP_HDR + udp_total;
    let frame_total = ETH_HDR + ip_total;

    // Safety: single-threaded cooperative kernel; DNS_TX_BUF is only accessed
    // within this function, which is never re-entered (cooperative scheduler).
    let frame = unsafe { &mut DNS_TX_BUF };
    if frame_total > frame.len() {
        return false;
    }

    // Ethernet header.
    frame[0..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&our_mac);
    frame[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());

    // IPv4 header.
    let mut iphdr = [0u8; IP_HDR];
    iphdr[0] = 0x45; // version=4, IHL=5
    iphdr[1] = 0; // DSCP/ECN
    iphdr[2..4].copy_from_slice(&(ip_total as u16).to_be_bytes());
    iphdr[4..6].copy_from_slice(&0u16.to_be_bytes()); // identification
    iphdr[6..8].copy_from_slice(&0u16.to_be_bytes()); // flags/fragment offset
    iphdr[8] = 64; // TTL
    iphdr[9] = IPPROTO_UDP;
    iphdr[10..12].copy_from_slice(&0u16.to_be_bytes()); // checksum placeholder
    iphdr[12..16].copy_from_slice(&our_ip);
    iphdr[16..20].copy_from_slice(&dst_ip);
    let ck = ip_checksum(&mut iphdr);
    iphdr[10..12].copy_from_slice(&ck.to_be_bytes());
    frame[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&iphdr);

    // UDP header + payload.
    let udp_start = ETH_HDR + IP_HDR;
    frame[udp_start..udp_start + 2].copy_from_slice(&src_port.to_be_bytes());
    frame[udp_start + 2..udp_start + 4].copy_from_slice(&dst_port.to_be_bytes());
    frame[udp_start + 4..udp_start + 6].copy_from_slice(&(udp_total as u16).to_be_bytes());
    frame[udp_start + 6..udp_start + 8].copy_from_slice(&0u16.to_be_bytes()); // checksum placeholder
    frame[udp_start + UDP_HDR..udp_start + UDP_HDR + payload.len()].copy_from_slice(payload);

    // Compute UDP checksum over the pseudo-header + UDP segment.
    let ck = udp_checksum(our_ip, dst_ip, &frame[udp_start..udp_start + udp_total]);
    frame[udp_start + 6..udp_start + 8].copy_from_slice(&ck.to_be_bytes());

    // Obtain a mutable reference to the NET device and transmit.
    // We replicate the NET pointer access pattern from net.rs.
    send_raw_frame(&frame[..frame_total])
}

/// Wait for a UDP datagram to `src_port` from exactly `remote_ip:remote_port`.
/// Added for SNTP (UCF TIME-001).  Since the NET workstream (2026-09-29)
/// `poll_udp_response` already matches the exact remote IP and port with no
/// `SLiRP` relaxation, so this is a named alias kept for the time service.
/// Deadline wait via the UDP mailbox since SVC T8 (networking-17).
pub fn poll_udp_response_from(
    src_port: u16,
    remote_ip: [u8; 4],
    remote_port: u16,
    buf: &mut [u8],
    timeout_ms: u64,
) -> Option<usize> {
    poll_udp_response(src_port, remote_ip, remote_port, buf, timeout_ms)
}

/// Wait for the UDP reply to `src_port` (2026-09-29, SVC / networking-17).
///
/// Was: a 2M-iteration spin that pulled raw frames off the NIC RX ring,
/// re-injected foreign ones via `process_frame_pub`, and serviced only the
/// console — no TCP flush, RTO or listener poll ran for the whole lookup.
/// Now `net::poll` (the single RX owner) delivers the reply to the UDP
/// mailbox armed for `src_port`, and `svc::wait_until` keeps the service pump
/// running until the reply validates or `timeout_ms` passes.  Callers arm
/// the mailbox before sending (arming again here is idempotent).
pub fn poll_udp_response(
    src_port: u16,
    expected_src_ip: [u8; 4],
    expected_src_port: u16,
    buf: &mut [u8],
    timeout_ms: u64,
) -> Option<usize> {
    use crate::kernel::udp_mailbox::{check_udp_reply, UdpReplyExpect, UdpReplyVerdict};
    if !crate::kernel::net::udp_mailbox_arm(src_port) {
        return None;
    }
    let expect = UdpReplyExpect {
        local_port: src_port,
        src_ip: expected_src_ip,
        src_port: expected_src_port,
    };
    let mut accepted: Option<usize> = None;
    let _ = crate::kernel::svc::wait_until(timeout_ms, || {
        // Safety: DNS_RX_BUF is only touched here, by one caller at a time.
        let Some(frame_len) = crate::kernel::net::udp_mailbox_take(src_port, unsafe {
            &mut *core::ptr::addr_of_mut!(DNS_RX_BUF)
        }) else {
            return false;
        };
        let frame = unsafe { &(&*core::ptr::addr_of!(DNS_RX_BUF))[..frame_len] };
        match check_udp_reply(frame, expect) {
            UdpReplyVerdict::Accept {
                payload_off,
                payload_len,
            } => {
                let n = payload_len.min(buf.len());
                buf[..n].copy_from_slice(&frame[payload_off..payload_off + n]);
                accepted = Some(n);
                true
            }
            UdpReplyVerdict::Reject(reason) => {
                if reason == "dns_src_ip_mismatch" || reason == "dns_src_port_invalid" {
                    audit_dns_drop(reason);
                }
                false
            }
        }
    });
    crate::kernel::net::udp_mailbox_disarm(src_port);
    accepted
}

// ── Raw frame I/O wrappers ────────────────────────────────────────────────────
//
// We need direct access to the VirtioNet device, which is wrapped inside the
// private `NetState` struct in net.rs.  net.rs exposes `send_frame` and
// `recv_frame` indirectly through its own poll loop.  To avoid duplicating
// hardware state we access the NET pointer using the same volatile read pattern
// used throughout net.rs.

/// Transmit a raw Ethernet frame via the virtio-net device.
/// Mirrors the `net.device.send_frame()` call inside net.rs send helpers.
fn send_raw_frame(frame: &[u8]) -> bool {
    // Access the NET state via the same pattern as net.rs.  We re-implement
    // the minimal access rather than exposing all of NetState publicly.
    crate::kernel::net::send_raw_ethernet_frame(frame)
}

// ── Public net.rs bridge functions ───────────────────────────────────────────
//
// net.rs must expose two thin wrappers so dns.rs can reach the VirtioNet
// device without duplicating the NET pointer.  These are declared here as
// `extern` calls resolved by the companion additions in net.rs.
//
// See the bottom of this file for the actual `send_raw_ethernet_frame` and
// `recv_raw_ethernet_frame` functions that must be added to net.rs.

// (The functions are already declared in net.rs — see below.)

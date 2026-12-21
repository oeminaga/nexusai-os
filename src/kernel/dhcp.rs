//! Minimal `DHCPv4` client for NIC bring-up (virtio-net on QEMU, GMAC1 on the
//! Orange Pi 5B).
//!
//! Wire format lives in `dhcp_wire` (pure, host-tested).  This file owns the
//! exchanges (raw RX-ring drain, retransmission) and installs a bound lease
//! into `net` as a full `Ipv4Config` — address, netmask, router, resolvers.
//! Before 2026-09 the router and netmask were logged and discarded and every
//! board routed to QEMU `SLiRP`'s 10.0.2.2 (gap review networking-01/13).

use crate::kernel::dhcp_wire::{self as wire, ParsedReply, RequestKind};
use crate::kernel::net;
use crate::kernel::net_route::{self, ConfigSource, Ipv4Config};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub use crate::kernel::dhcp_wire::DhcpLease;

static mut DHCP_RX_BUF: [u8; 1600] = [0u8; 1600];

fn new_xid() -> u32 {
    let mut b = [0u8; 4];
    crate::kernel::rng::getrandom(&mut b);
    u32::from_be_bytes(b)
}

fn broadcast_addrs(mac: [u8; 6]) -> wire::FrameAddrs {
    wire::FrameAddrs {
        src_mac: mac,
        dst_mac: [0xff; 6],
        src_ip: [0; 4],
        dst_ip: [255; 4],
    }
}

/// Encode `msg` and hand it to the NIC.  False when the frame could not be
/// built or the TX ring refused it.
fn send_message(msg: &wire::Message, addrs: &wire::FrameAddrs) -> bool {
    let mut payload = [0u8; wire::DHCP_PAYLOAD_LEN];
    // The router lists the device by its configured name (branding.yaml
    // `device_name`), vendor class the same name.
    let name = crate::kernel::branding::DEVICE_NAME;
    wire::encode_payload_named(msg, name, name, &mut payload);
    let mut frame = [0u8; wire::DHCP_FRAME_LEN];
    match wire::encode_frame(addrs, &payload, &mut frame) {
        Some(len) => net::send_raw_ethernet_frame(&frame[..len]),
        None => false,
    }
}

/// Depth of DHCP exchanges currently on the stack.  `wait_for_message` pumps
/// `cli::poll`, so an operator command can run *inside* an exchange; review
/// 2026-09-29 (NET Important 3) found `net config static` applied there was
/// then overwritten when the outer exchange bound its lease.  Reconfiguration
/// entry points refuse while this is non-zero.
static EXCHANGE_DEPTH: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

struct ExchangeGuard;

impl ExchangeGuard {
    fn enter() -> Self {
        EXCHANGE_DEPTH.fetch_add(1, core::sync::atomic::Ordering::AcqRel);
        ExchangeGuard
    }
}

impl Drop for ExchangeGuard {
    fn drop(&mut self) {
        EXCHANGE_DEPTH.fetch_sub(1, core::sync::atomic::Ordering::AcqRel);
    }
}

/// True while any DHCP exchange (boot, selecting, renew, rebind, link-up
/// verify) is waiting for a reply.
pub fn exchange_in_progress() -> bool {
    // A non-blocking renewal awaiting its ACK counts too: applying it after
    // an operator switched to static addressing would undo the switch.
    EXCHANGE_DEPTH.load(core::sync::atomic::Ordering::Acquire) != 0 || pending().active
}

/// Wait for a reply to `xid` whose message type is in `accept`.
fn wait_for_message(
    accept: &[u8],
    xid: u32,
    mac: [u8; 6],
    timeout_loops: u32,
) -> Option<ParsedReply> {
    const COOP_POLL_INTERVAL: u32 = 128;
    let _exchange = ExchangeGuard::enter();

    for i in 0..timeout_loops {
        // Drain the RX ring through the DHCP parser FIRST.  `net::poll()` below
        // consumes frames from the same ring, and a broadcast DHCP OFFER/ACK
        // has no registered UDP listener — so if poll() ran first it would
        // consume and drop the reply (via `dispatch_udp`) before we ever saw
        // it.  Taking pending frames here keeps the DHCP exchange reliable;
        // poll() only runs once the ring is drained.
        // Safety: DHCP_RX_BUF is this driver's single-threaded RX scratch; the stack fills it synchronously.
        if let Some(frame_len) = unsafe { net::recv_raw_ethernet_frame(&mut DHCP_RX_BUF) } {
            // Safety: same scratch; frame_len came from the driver fill.
            let frame = unsafe { &DHCP_RX_BUF[..frame_len] };
            if let Some(parsed) = wire::parse_reply(frame, xid, mac) {
                if accept.contains(&parsed.msg_type) {
                    return Some(parsed);
                }
            } else {
                // Not our reply (ARP, etc.) — feed the normal stack so other
                // services keep ticking during the DHCP wait.
                net::process_frame_pub(frame);
            }
            continue;
        }

        // No frame pending — service the rest of the stack cooperatively.
        //
        // IMPORTANT: do NOT call net::poll() here.  poll() drains this same RX
        // ring and routes UDP through dispatch_udp, which has no registered
        // listener on the DHCP client port (68).  If an OFFER/ACK lands during
        // a poll() call it is consumed and silently dropped before
        // recv_raw_ethernet_frame above can parse it — an intermittent race
        // that made DHCP randomly fall back to a static address.  The recv_raw
        // drain above already empties + re-arms the ring (recv_frame ->
        // give_rx_back), and non-DHCP frames are fed to the stack via
        // process_frame_pub, so the generic poll is redundant here.  We still
        // pump the console + input so the UI stays responsive during the wait.
        if i % COOP_POLL_INTERVAL == 0 {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
        }
    }
    None
}

pub fn acquire_ipv4_lease(timeout_loops: u32) -> Option<DhcpLease> {
    // DHCP is a best-effort UDP exchange: a DISCOVER or its OFFER can be lost to
    // early-boot timing (the RX ring may have only just come up) or to a brief
    // race with the generic stack poll.  Real clients retransmit, so do we —
    // each attempt uses a fresh xid and resends DISCOVER, so a reply dropped on
    // one attempt is recovered by the next instead of forcing the static
    // fallback.  When a DHCP server is present (e.g. QEMU SLiRP) attempt 1
    // normally succeeds immediately; the extra attempts only cost wall-clock on
    // networks that genuinely have no server.
    const DHCP_ATTEMPTS: u32 = 3;

    if !net::is_up() {
        return None;
    }

    let mac = net::our_mac();
    if mac == [0; 6] {
        return None;
    }

    for attempt in 0..DHCP_ATTEMPTS {
        if let Some(lease) = try_acquire_once(mac, timeout_loops) {
            return Some(lease);
        }
        if attempt + 1 < DHCP_ATTEMPTS {
            crate::kernel::cli::emit_background_line("nexusai: dhcp no reply, retrying…");
        }
    }
    None
}

/// One DISCOVER→OFFER→REQUEST→ACK round.  Returns `None` if either reply does
/// not arrive within the loop budget; `acquire_ipv4_lease` then retransmits.
fn try_acquire_once(mac: [u8; 6], timeout_loops: u32) -> Option<DhcpLease> {
    let xid = new_xid();
    if !send_message(&wire::discover(xid, mac), &broadcast_addrs(mac)) {
        return None;
    }
    let offer = wait_for_message(&[wire::DHCP_OFFER], xid, mac, timeout_loops / 2)?;
    let kind = RequestKind::Selecting {
        offered: offer.yiaddr,
        server: offer.server_id,
    };
    if !send_message(&wire::request(kind, xid, mac), &broadcast_addrs(mac)) {
        return None;
    }
    let ack = wait_for_message(&[wire::DHCP_ACK], xid, mac, timeout_loops)?;
    wire::lease_from(Some(&offer), &ack)
}

pub fn lease_config(l: &DhcpLease) -> Ipv4Config {
    Ipv4Config {
        addr: l.ip,
        netmask: l.netmask,
        gateway: l.router,
        dns: l.dns,
    }
}

fn lease_detail_line(l: &DhcpLease) -> alloc::string::String {
    let gw = match l.router {
        Some(g) => net_route::format_ipv4(g),
        None => alloc::string::String::from("none"),
    };
    let mut dns = alloc::string::String::new();
    for d in l.dns.iter().flatten() {
        if !dns.is_empty() {
            dns.push(',');
        }
        dns.push_str(&net_route::format_ipv4(*d));
    }
    if dns.is_empty() {
        dns.push_str("none");
    }
    alloc::format!(
        "nexusai: dhcp ip={} mask={} gw={} dns={}",
        net_route::format_ipv4(l.ip),
        net_route::format_ipv4(l.netmask),
        gw,
        dns
    )
}

/// Install a bound lease into the stack and arm the renewal timers.  False
/// when the server's addressing fails `net_route::validate` (e.g. a gateway
/// outside the offered subnet): the lease is then NOT used.
pub fn bind(lease: DhcpLease) -> bool {
    if !net::set_ipv4_config(lease_config(&lease), ConfigSource::Dhcp) {
        crate::kernel::cli::emit_background_line(
            "nexusai: dhcp lease rejected (server offered unusable addressing)",
        );
        crate::kernel::logging::log_network(
            crate::arch::aarch64::counter_value(),
            "dhcp",
            "lease-rejected",
            &lease_detail_line(&lease),
            crate::kernel::logging::LogOutcome::Failure,
            "validate-failed",
        );
        return false;
    }
    track_lease(lease);
    net::send_arp_announcement();
    // Exact text: tools/medical_test_env/run_e2e.sh waits for this line.
    crate::kernel::cli::emit_background_line("nexusai: dhcp lease acquired");
    crate::kernel::cli::emit_background_line(&lease_detail_line(&lease));
    true
}

/// Acquire, RFC 5227-probe, then bind.  A conflicting offer is `DECLINEd`
/// (RFC 2131 §4.4.1) and `None` is returned: the caller's backoff — not a
/// tight loop — retries, because §3.1.5 asks for ≥ 10 s before restarting.
pub fn acquire_and_bind(timeout_loops: u32) -> Option<DhcpLease> {
    let lease = acquire_ipv4_lease(timeout_loops)?;
    if net::probe_address_conflict(lease.ip) {
        decline(&lease);
        return None;
    }
    if bind(lease) {
        Some(lease)
    } else {
        None
    }
}

fn decline(lease: &DhcpLease) {
    let mac = net::our_mac();
    let _ = send_message(
        &wire::decline(new_xid(), mac, lease.ip, lease.server_id),
        &broadcast_addrs(mac),
    );
    let line = alloc::format!(
        "nexusai: dhcp declined {} (address already in use on the LAN)",
        net_route::format_ipv4(lease.ip)
    );
    crate::kernel::cli::emit_background_line(&line);
    crate::kernel::logging::log_network(
        crate::arch::aarch64::counter_value(),
        "dhcp",
        "decline",
        &net_route::format_ipv4(lease.ip),
        crate::kernel::logging::LogOutcome::Denied,
        "rfc5227-conflict",
    );
}

/// Give the lease back (RFC 2131 §4.4.6) before switching to static config,
/// so the server can reuse it.  Unicast to the server; skipped silently if
/// the server's MAC cannot be resolved.  Leaves the client Stopped.
pub fn release() {
    let t = track();
    let was_bound = t.state == ClientState::Bound;
    let lease = t.lease;
    t.state = ClientState::Stopped;
    if !was_bound || lease.server_id == [0; 4] {
        return;
    }
    let mac = net::our_mac();
    if let Some(server_mac) = net::resolve_dst_mac_blocking(lease.server_id, RENEW_ARP_TIMEOUT_MS) {
        let addrs = wire::FrameAddrs {
            src_mac: mac,
            dst_mac: server_mac,
            src_ip: lease.ip,
            dst_ip: lease.server_id,
        };
        let _ = send_message(
            &wire::release(new_xid(), mac, lease.ip, lease.server_id),
            &addrs,
        );
        crate::kernel::cli::emit_background_line("nexusai: dhcp lease released");
    }
}

// ── Client state machine (RFC 2131 §4.4) ────────────────────────────────────
//
// The client was one-shot at boot until 2026-08-05, when T1/T2/expiry were
// added (a long-running medical device had kept a stale address until
// reboot).  2026-09 (gap review networking-13, reliability-resilience-v05):
//   * RENEWING/REBINDING use the RFC 2131 Table 5 forms (ciaddr set, no
//     option 50/54); the renew is unicast to the leasing server;
//   * DHCPNAK is honoured: the address is relinquished and discovery
//     restarts immediately;
//   * at expiry without a new lease the address is RELINQUISHED.  §4.4.5:
//     the client "MUST immediately stop any other network processing and
//     requests network initialization parameters as if the client were
//     uninitialized".  Keeping it (the old behaviour) risks a duplicate IP on
//     a clinical LAN once the server re-issues the address, which breaks
//     MLLP/DICOM for BOTH hosts and is hard to diagnose remotely;
//   * with no lease the client keeps discovering in the background
//     (dhcp_wire::selecting_backoff_secs: 30 s doubling to 5 min).
// Driven by netcfg::poll() from the service pump, after net::poll.  Since
// 2026-09-29 (SVC, networking-17) RENEWING/REBINDING are non-blocking: the
// REQUEST goes out and the ACK/NAK arrives through the UDP reply mailbox
// that net::poll fills; nested pumps (script/GUI/inference) run only that
// (`poll_renewal_only`).  The remaining blocking exchanges — boot acquire,
// background selecting, expiry re-acquire, link-up reverify, `net dhcp
// renew` — still drain the RX ring themselves and run only from the
// MainLoop pump or the console.

/// Minimum spacing between renewal attempts after a failure.
const RENEW_RETRY_SECS: u64 = 30;
/// Reply wait for the remaining BLOCKING REQUEST exchanges (link-up
/// reverify, `net dhcp renew`).  Periodic renewal no longer uses it.
const RENEW_TIMEOUT_LOOPS: u32 = 200_000;
/// Reply deadline of a non-blocking renewal (SVC 2026-09-29).
const RENEW_REPLY_TIMEOUT_MS: u64 = 2_000;

#[derive(Copy, Clone)]
struct RenewPending {
    active: bool,
    xid: u32,
    deadline: u64,
    rebinding: bool,
}

static mut RENEW_PENDING: RenewPending = RenewPending {
    active: false,
    xid: 0,
    deadline: 0,
    rebinding: false,
};
static FORCE_RENEW: AtomicBool = AtomicBool::new(false);
static DHCP_RENEW_OK: AtomicU32 = AtomicU32::new(0);
static DHCP_RENEW_FAIL: AtomicU32 = AtomicU32::new(0);

/// Core-0 only (service pump / console), like `LEASE_TRACK`.
fn pending() -> &'static mut RenewPending {
    // Safety: core-0 only (service pump/console), like LEASE_TRACK — see the comment at track().
    unsafe { &mut *core::ptr::addr_of_mut!(RENEW_PENDING) }
}
/// Background re-discovery budget per attempt.
const SELECTING_TIMEOUT_LOOPS: u32 = RENEW_TIMEOUT_LOOPS * 5;
/// ARP wait for the leasing server before a unicast renew falls back to
/// broadcast.
const RENEW_ARP_TIMEOUT_MS: u64 = 500;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ClientState {
    /// Static configuration (or none requested): the client is idle.
    Stopped,
    /// No lease: background DISCOVER with backoff.
    Selecting,
    Bound,
}

struct LeaseTrack {
    state: ClientState,
    lease: DhcpLease,
    bound_tick: u64,
    last_attempt_tick: u64,
    selecting_attempts: u32,
    /// Link came back: send an INIT-REBOOT REQUEST at the next poll.
    reverify_now: bool,
}

static mut LEASE_TRACK: LeaseTrack = LeaseTrack {
    state: ClientState::Stopped,
    lease: DhcpLease::EMPTY,
    bound_tick: 0,
    last_attempt_tick: 0,
    selecting_attempts: 0,
    reverify_now: false,
};

/// Single-threaded cooperative kernel: only the service task and console
/// commands touch `LEASE_TRACK`, never concurrently.
fn track() -> &'static mut LeaseTrack {
    // Safety: single-threaded cooperative kernel: only the service task and console commands touch LEASE_TRACK, never concurrently.
    unsafe { &mut *core::ptr::addr_of_mut!(LEASE_TRACK) }
}

fn ticks() -> (u64, u64) {
    (
        crate::arch::aarch64::counter_value(),
        crate::arch::aarch64::counter_frequency_hz().max(1),
    )
}

/// Arm renewal tracking for a freshly bound or renewed lease.
pub fn track_lease(lease: DhcpLease) {
    let t = track();
    t.state = ClientState::Bound;
    t.lease = lease;
    t.bound_tick = crate::arch::aarch64::counter_value();
    t.last_attempt_tick = 0;
    t.selecting_attempts = 0;
    t.reverify_now = false;
}

/// No lease (boot DHCP failed, or relinquished after expiry): rediscover in
/// the background, first attempt one backoff step from now.
pub fn start_selecting() {
    let t = track();
    t.state = ClientState::Selecting;
    t.selecting_attempts = 1;
    t.last_attempt_tick = crate::arch::aarch64::counter_value();
    t.reverify_now = false;
}

/// Discover at the next poll (NAK, `net config dhcp`, link came up).
pub fn start_selecting_now() {
    let t = track();
    t.state = ClientState::Selecting;
    t.selecting_attempts = 0;
    t.last_attempt_tick = 0;
    t.reverify_now = false;
}

/// Static configuration in force: the client stays idle.
pub fn stop() {
    track().state = ClientState::Stopped;
}

/// Link came back: verify a still-valid lease with an INIT-REBOOT REQUEST
/// (RFC 2131 §3.2 — the cable may now be on a different network), or retry
/// discovery immediately when unbound.
pub fn on_link_up() {
    let t = track();
    match t.state {
        ClientState::Bound => t.reverify_now = true,
        ClientState::Selecting => {
            t.selecting_attempts = 0;
            t.last_attempt_tick = 0;
        }
        ClientState::Stopped => {}
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Exchange {
    Ack(ParsedReply),
    Nak,
    NoReply,
}

/// One REQUEST/reply round from the client state `kind`.
/// Frame addressing for a REQUEST from client state `kind` (RFC 2131
/// Table 5).  `blocking` may wait for ARP; the non-blocking renewal may not.
fn request_addrs(
    kind: RequestKind,
    lease: &DhcpLease,
    mac: [u8; 6],
    blocking: bool,
) -> wire::FrameAddrs {
    match kind {
        // RENEWING is unicast to the leasing server (via the gateway if the
        // server is off-link, e.g. behind a relay agent); broadcast only if
        // its MAC cannot be resolved.
        RequestKind::Renewing { ip } => {
            let server_mac = if blocking {
                net::resolve_dst_mac_blocking(lease.server_id, RENEW_ARP_TIMEOUT_MS)
            } else {
                // Non-blocking renewal: ARP cache only (a miss sends the ARP
                // request for next time) — broadcast meanwhile.
                net::next_hop(lease.server_id).and_then(net::resolve_mac)
            };
            match server_mac {
                Some(server_mac) if lease.server_id != [0; 4] => wire::FrameAddrs {
                    src_mac: mac,
                    dst_mac: server_mac,
                    src_ip: ip,
                    dst_ip: lease.server_id,
                },
                _ => wire::FrameAddrs {
                    src_mac: mac,
                    dst_mac: [0xff; 6],
                    src_ip: ip,
                    dst_ip: [255; 4],
                },
            }
        }
        RequestKind::Rebinding { ip } => wire::FrameAddrs {
            src_mac: mac,
            dst_mac: [0xff; 6],
            src_ip: ip,
            dst_ip: [255; 4],
        },
        RequestKind::Selecting { .. } | RequestKind::InitReboot { .. } => broadcast_addrs(mac),
    }
}

fn request_exchange(kind: RequestKind, lease: &DhcpLease) -> Exchange {
    let mac = net::our_mac();
    let xid = new_xid();
    let addrs = request_addrs(kind, lease, mac, true);
    if !send_message(&wire::request(kind, xid, mac), &addrs) {
        return Exchange::NoReply;
    }
    match wait_for_message(
        &[wire::DHCP_ACK, wire::DHCP_NAK],
        xid,
        mac,
        RENEW_TIMEOUT_LOOPS,
    ) {
        Some(r) if r.msg_type == wire::DHCP_ACK => Exchange::Ack(r),
        Some(_) => Exchange::Nak,
        None => Exchange::NoReply,
    }
}

/// Stop using the leased address (NAK or expiry) and rediscover.
fn relinquish(reason: &'static str, rediscover_now: bool) {
    let old = track().lease.ip;
    let _ = net::set_ipv4_config(Ipv4Config::UNSET, ConfigSource::None);
    if rediscover_now {
        start_selecting_now();
    } else {
        start_selecting();
    }
    let line = alloc::format!(
        "nexusai: dhcp address {} relinquished ({}); rediscovering",
        net_route::format_ipv4(old),
        reason
    );
    crate::kernel::cli::emit_background_line(&line);
    crate::kernel::logging::log_network(
        crate::arch::aarch64::counter_value(),
        "dhcp",
        "address-relinquished",
        &net_route::format_ipv4(old),
        crate::kernel::logging::LogOutcome::Failure,
        reason,
    );
}

/// Apply a RENEWING/REBINDING/INIT-REBOOT ACK.  A changed router or netmask
/// reaches the stack here (mid-lease network change); the gateway MAC is
/// re-resolved on every renewal so a replaced router is picked up.
fn apply_renewal(ack: &ParsedReply, line: &'static str) {
    let current = track().lease;
    let merged = wire::merge_renewal(&current, ack);
    if merged.ip != current.ip {
        let _ = bind(merged);
        return;
    }
    if !net::set_ipv4_config(lease_config(&merged), ConfigSource::Dhcp) {
        relinquish("renewal carried unusable addressing", true);
        return;
    }
    net::refresh_gateway_arp();
    track_lease(merged);
    crate::kernel::cli::emit_background_line(line);
}

/// Drive the client (`MainLoop` pump).  Cheap no-op while Bound before T1.
pub fn poll() {
    match track().state {
        ClientState::Stopped => {}
        ClientState::Selecting => poll_selecting(),
        ClientState::Bound => poll_bound(true),
    }
}

/// Nested-pump entry (script / GUI / inference): renewal only — never the
/// blocking selecting, expiry re-acquire or link-up reverify exchanges.
pub fn poll_renewal_only() {
    if track().state == ClientState::Bound {
        poll_bound(false);
    }
}

/// `svc dhcp renew`: make a renewal due at the next poll (no-op unbound).
pub fn force_renewal() -> bool {
    if track().state != ClientState::Bound {
        return false;
    }
    FORCE_RENEW.store(true, Ordering::Release);
    true
}

/// (renewals acknowledged, renewals failed: NAK / no reply / send error)
pub fn renew_stats() -> (u32, u32) {
    (
        DHCP_RENEW_OK.load(Ordering::Relaxed),
        DHCP_RENEW_FAIL.load(Ordering::Relaxed),
    )
}

/// Send a RENEWING/REBINDING REQUEST and return; the reply is collected by
/// `renew_check` on later polls.  Arms the mailbox BEFORE sending so an ACK
/// processed by the very next `net::poll` lands there, not in `dispatch_udp`.
fn renew_start(kind: RequestKind, lease: &DhcpLease, rebinding: bool) -> bool {
    let mac = net::our_mac();
    let xid = new_xid();
    let addrs = request_addrs(kind, lease, mac, false);
    if !net::udp_mailbox_arm(wire::DHCP_CLIENT_PORT) {
        return false;
    }
    if !send_message(&wire::request(kind, xid, mac), &addrs) {
        net::udp_mailbox_disarm(wire::DHCP_CLIENT_PORT);
        return false;
    }
    let (now, freq) = ticks();
    *pending() = RenewPending {
        active: true,
        xid,
        deadline: crate::kernel::svc_policy::deadline_after(now, RENEW_REPLY_TIMEOUT_MS, freq),
        rebinding,
    };
    true
}

fn renew_finish() {
    net::udp_mailbox_disarm(wire::DHCP_CLIENT_PORT);
    pending().active = false;
}

/// `None` while still waiting.
fn renew_check(now: u64) -> Option<Exchange> {
    let p = *pending();
    let mac = net::our_mac();
    // Safety: DHCP_RX_BUF is shared with the blocking exchanges; all run on
    // core 0 and never overlap (they are refused while a renewal is pending:
    // exchange_in_progress / poll_bound returns early).
    while let Some(len) = net::udp_mailbox_take(wire::DHCP_CLIENT_PORT, unsafe {
        &mut *core::ptr::addr_of_mut!(DHCP_RX_BUF)
    }) {
        let frame = unsafe { &(&*core::ptr::addr_of!(DHCP_RX_BUF))[..len] };
        if let Some(parsed) = wire::parse_reply(frame, p.xid, mac) {
            if parsed.msg_type == wire::DHCP_ACK {
                renew_finish();
                return Some(Exchange::Ack(parsed));
            }
            if parsed.msg_type == wire::DHCP_NAK {
                renew_finish();
                return Some(Exchange::Nak);
            }
        }
    }
    if crate::kernel::svc_policy::deadline_reached(now, p.deadline) {
        renew_finish();
        return Some(Exchange::NoReply);
    }
    None
}

fn finish_renewal(outcome: Exchange, rebinding: bool) {
    match outcome {
        Exchange::Ack(ack) => {
            DHCP_RENEW_OK.fetch_add(1, Ordering::Relaxed);
            apply_renewal(
                &ack,
                if rebinding {
                    "nexusai: dhcp lease rebound"
                } else {
                    "nexusai: dhcp lease renewed"
                },
            );
        }
        Exchange::Nak => {
            DHCP_RENEW_FAIL.fetch_add(1, Ordering::Relaxed);
            relinquish("server NAKed the renewal", true);
        }
        Exchange::NoReply => {
            DHCP_RENEW_FAIL.fetch_add(1, Ordering::Relaxed);
            crate::kernel::cli::emit_background_line(if rebinding {
                "nexusai: dhcp rebind no reply, retrying"
            } else {
                "nexusai: dhcp renew no reply, retrying"
            });
        }
    }
}

fn poll_selecting() {
    let (now, freq) = ticks();
    let t = track();
    let wait = wire::selecting_backoff_secs(t.selecting_attempts);
    if t.last_attempt_tick != 0 && now.saturating_sub(t.last_attempt_tick) / freq < wait {
        return;
    }
    t.last_attempt_tick = now;
    t.selecting_attempts = t.selecting_attempts.saturating_add(1);
    let _ = acquire_and_bind(SELECTING_TIMEOUT_LOOPS);
}

fn poll_bound(allow_blocking: bool) {
    let (now, freq) = ticks();
    if pending().active {
        let rebinding = pending().rebinding;
        if let Some(outcome) = renew_check(now) {
            finish_renewal(outcome, rebinding);
        }
        return;
    }
    let (lease, bound_tick, last_attempt, reverify) = {
        let t = track();
        (t.lease, t.bound_tick, t.last_attempt_tick, t.reverify_now)
    };
    if reverify {
        if !allow_blocking {
            return;
        }
        track().reverify_now = false;
        match request_exchange(RequestKind::InitReboot { ip: lease.ip }, &lease) {
            Exchange::Ack(ack) => {
                apply_renewal(&ack, "nexusai: dhcp lease reverified after link up");
            }
            Exchange::Nak => relinquish("server NAKed the address after link up", true),
            Exchange::NoReply => crate::kernel::cli::emit_background_line(
                "nexusai: dhcp reverify got no reply; keeping lease until T1",
            ),
        }
        return;
    }
    let times = wire::lease_times(lease.lease_secs, lease.t1_secs, lease.t2_secs);
    let mut phase = wire::lease_phase(now.saturating_sub(bound_tick) / freq, &times);
    let forced = FORCE_RENEW.swap(false, Ordering::AcqRel);
    if forced && phase == wire::LeasePhase::Bound {
        phase = wire::LeasePhase::Renewing;
    }
    if phase == wire::LeasePhase::Bound {
        return;
    }
    if phase == wire::LeasePhase::Expired && !allow_blocking {
        return;
    }
    // Retry spacing: after any attempt wait RENEW_RETRY_SECS so a dead
    // server cannot turn renewal into a broadcast storm.
    if !forced && last_attempt != 0 && now.saturating_sub(last_attempt) / freq < RENEW_RETRY_SECS {
        return;
    }
    track().last_attempt_tick = now;
    match phase {
        wire::LeasePhase::Bound => {}
        wire::LeasePhase::Renewing | wire::LeasePhase::Rebinding => {
            let rebinding = phase == wire::LeasePhase::Rebinding;
            let kind = if rebinding {
                RequestKind::Rebinding { ip: lease.ip }
            } else {
                RequestKind::Renewing { ip: lease.ip }
            };
            if !renew_start(kind, &lease, rebinding) {
                finish_renewal(Exchange::NoReply, rebinding);
            }
        }
        wire::LeasePhase::Expired => {
            crate::kernel::cli::emit_background_line("nexusai: dhcp lease expired, re-acquiring");
            if acquire_and_bind(SELECTING_TIMEOUT_LOOPS).is_none() {
                relinquish("lease expired with no usable DHCP lease", false);
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RenewResult {
    NotBound,
    Renewed,
    Nak,
    NoReply,
    /// Another DHCP exchange is on the stack (this command ran nested
    /// inside it); retry once it finishes.
    Busy,
}

/// `net dhcp renew`: run a RENEWING exchange now (operator diagnostic; also
/// the only way to exercise renewal on a board without waiting for T1).
pub fn force_renew() -> RenewResult {
    if exchange_in_progress() {
        return RenewResult::Busy;
    }
    if track().state != ClientState::Bound {
        return RenewResult::NotBound;
    }
    let lease = track().lease;
    track().last_attempt_tick = crate::arch::aarch64::counter_value();
    match request_exchange(RequestKind::Renewing { ip: lease.ip }, &lease) {
        Exchange::Ack(ack) => {
            apply_renewal(&ack, "nexusai: dhcp lease renewed (operator)");
            RenewResult::Renewed
        }
        Exchange::Nak => {
            relinquish("server NAKed the operator renewal", true);
            RenewResult::Nak
        }
        Exchange::NoReply => RenewResult::NoReply,
    }
}

/// `net dhcp` / `net status` line.
pub fn status_line() -> alloc::string::String {
    let t = track();
    match t.state {
        ClientState::Stopped => alloc::string::String::from("stopped (static or unconfigured)"),
        ClientState::Selecting => alloc::format!("selecting attempts={}", t.selecting_attempts),
        ClientState::Bound => {
            let (now, freq) = ticks();
            let elapsed = now.saturating_sub(t.bound_tick) / freq;
            let times = wire::lease_times(t.lease.lease_secs, t.lease.t1_secs, t.lease.t2_secs);
            let lease = if times.expiry == u64::MAX {
                alloc::string::String::from("infinite")
            } else {
                alloc::format!("{}s", times.expiry)
            };
            alloc::format!(
                "bound server={} lease={} elapsed={}s phase={}",
                net_route::format_ipv4(t.lease.server_id),
                lease,
                elapsed,
                wire::lease_phase(elapsed, &times).as_str()
            )
        }
    }
}

/// DHCP option 42 servers of the bound lease (contract for TIME: prefer a
/// LAN NTP server over the public pool on egress-restricted clinical LANs).
pub fn ntp_servers() -> [Option<[u8; 4]>; 2] {
    let t = track();
    if t.state == ClientState::Bound {
        t.lease.ntp
    } else {
        [None, None]
    }
}

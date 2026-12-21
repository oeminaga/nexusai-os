//! Pure IPv4 L3 model for the kernel network stack (gap review 2026-09-29,
//! networking-01/03/04): interface configuration (address, netmask, default
//! gateway, resolvers), the on-link vs off-link next-hop decision, a small
//! ARP neighbour cache with solicited-only learning, and link-state debounce.
//!
//! No kernel imports and no clocks — every time input is a caller-supplied
//! millisecond timestamp — so `tests/kernel_unit_tests.rs` `#[path]`-mounts
//! this file verbatim (as `net_route` at the test-crate root, because
//! `net_conf.rs` reaches it as `super::net_route`).
//!
//! History: until 2026-09 the stack had exactly one ARP entry, hard-wired to
//! QEMU `SLiRP`'s 10.0.2.2, and no netmask.  Inbound SSH still worked on the
//! Orange Pi 5B (replies reuse the SYN's source MAC), which is why nobody
//! noticed that every device-originated flow — DNS, NTP, OTA fetch, remote
//! LLM, cloud, `ping` — dead-ended on any real LAN.

/// Installed IPv4 interface configuration (contract C-NET).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Ipv4Config {
    pub addr: [u8; 4],
    pub netmask: [u8; 4],
    pub gateway: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; 2],
}

impl Ipv4Config {
    /// No address: the state before DHCP binds and after a lease is
    /// relinquished.  Routes nothing but the limited broadcast.
    pub const UNSET: Ipv4Config = Ipv4Config {
        addr: [0; 4],
        netmask: [0; 4],
        gateway: None,
        dns: [None, None],
    };

    pub fn is_configured(&self) -> bool {
        self.addr != [0; 4]
    }

    /// Prefix length, or `None` for a non-contiguous mask.
    pub fn prefix_len(&self) -> Option<u8> {
        prefix_from_mask(self.netmask)
    }
}

/// Where the installed configuration came from (shown by `net status`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ConfigSource {
    None,
    Dhcp,
    Static,
    /// QEMU virt only: `SLiRP`'s fixed 10.0.2.0/24 plan, used when DHCP gave
    /// no lease.  Never compiled into RK3588 images (see netcfg.rs).
    QemuFallback,
    /// Static addressing baked into the image at build time
    /// (`NEXUSAI_NET_STATIC`, 2026-11-21): used at boot when no
    /// `/etc/net.conf` exists — under the default per-boot filesystem key
    /// that file never survives a reboot.
    BuildDefault,
    /// Self-assigned 169.254.0.0/16 address (RFC 3927) after DHCP gave no
    /// lease on a board; DHCP keeps retrying and replaces it.
    LinkLocal,
}

impl ConfigSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ConfigSource::None => "none",
            ConfigSource::Dhcp => "dhcp",
            ConfigSource::Static => "static",
            ConfigSource::QemuFallback => "qemu-fallback",
            ConfigSource::BuildDefault => "build-default",
            ConfigSource::LinkLocal => "link-local",
        }
    }
}

/// RFC 3927 §2.1 candidate address for `attempt` (0, 1, …): pseudo-random
/// in 169.254.1.0 – 169.254.254.255, seeded from the interface MAC so a
/// device normally claims the same address at every boot and two devices
/// rarely collide.  The caller ARP-probes it and moves to the next attempt
/// on a conflict.
pub fn link_local_candidate(mac: [u8; 6], attempt: u32) -> Ipv4Config {
    // FNV-1a over MAC + attempt (no secret needed: collision avoidance only).
    let mut h: u32 = 0x811C_9DC5;
    for b in mac.iter().copied().chain(attempt.to_be_bytes()) {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    Ipv4Config {
        addr: [169, 254, 1 + (h % 254) as u8, (h >> 8) as u8],
        netmask: [255, 255, 0, 0],
        gateway: None,
        dns: [None, None],
    }
}

fn u32_of(ip: [u8; 4]) -> u32 {
    u32::from_be_bytes(ip)
}

/// Prefix length of a contiguous netmask; `None` when the one-bits are not
/// a single leading run (e.g. 255.0.255.0).
pub fn prefix_from_mask(mask: [u8; 4]) -> Option<u8> {
    let m = u32_of(mask);
    let ones = m.leading_ones();
    // Everything after the leading run must be zero.  checked_shl(32) is
    // None (the all-ones /32 mask) and counts as "nothing left".
    if m.checked_shl(ones).unwrap_or(0) != 0 {
        return None;
    }
    Some(ones as u8)
}

pub fn mask_from_prefix(prefix: u8) -> Option<[u8; 4]> {
    if prefix > 32 {
        return None;
    }
    let m: u32 = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    Some(m.to_be_bytes())
}

pub fn same_subnet(a: [u8; 4], b: [u8; 4], mask: [u8; 4]) -> bool {
    u32_of(a) & u32_of(mask) == u32_of(b) & u32_of(mask)
}

/// Subnet-directed broadcast, or `None` for /31, /32 (RFC 3021: no
/// broadcast address) and unconfigured interfaces.
pub fn subnet_broadcast(cfg: &Ipv4Config) -> Option<[u8; 4]> {
    let p = cfg.prefix_len()?;
    if p == 0 || p >= 31 || !cfg.is_configured() {
        return None;
    }
    Some((u32_of(cfg.addr) | !u32_of(cfg.netmask)).to_be_bytes())
}

/// 0.0.0.0/8, 127.0.0.0/8, 224.0.0.0/4 (multicast) and 240.0.0.0/4
/// (reserved, incl. 255.255.255.255) — never a unicast next hop.
fn is_special(ip: [u8; 4]) -> bool {
    ip[0] == 0 || ip[0] == 127 || ip[0] >= 224
}

/// Where a datagram for `dst` goes on the wire.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NextHop {
    /// On-link: ARP for the destination itself.
    Direct([u8; 4]),
    /// Off-link: ARP for the default gateway.
    Gateway([u8; 4]),
    /// Limited or subnet-directed broadcast: ff:ff:ff:ff:ff:ff, no ARP.
    Broadcast,
    /// Unconfigured interface, special destination, or off-link with no
    /// default gateway.
    NoRoute,
}

pub fn next_hop(cfg: &Ipv4Config, dst: [u8; 4]) -> NextHop {
    if dst == [255; 4] {
        return NextHop::Broadcast;
    }
    if !cfg.is_configured() {
        return NextHop::NoRoute;
    }
    if Some(dst) == subnet_broadcast(cfg) {
        return NextHop::Broadcast;
    }
    if dst == cfg.addr || is_special(dst) {
        return NextHop::NoRoute;
    }
    let Some(prefix) = cfg.prefix_len() else {
        return NextHop::NoRoute;
    };
    if prefix > 0 && same_subnet(cfg.addr, dst, cfg.netmask) {
        return NextHop::Direct(dst);
    }
    match cfg.gateway {
        Some(g) => NextHop::Gateway(g),
        None => NextHop::NoRoute,
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ConfigError {
    Unconfigured,
    SpecialAddress,
    BadNetmask,
    NetworkOrBroadcastAddress,
    GatewayIsSelf,
    GatewayOffLink,
    SpecialGateway,
    SpecialResolver,
}

/// Reject configurations the data path cannot use safely.  Applied to DHCP
/// leases (a hostile or broken server must not install a /0 or a multicast
/// gateway) and to operator static config alike.
pub fn validate(cfg: &Ipv4Config) -> Result<(), ConfigError> {
    if !cfg.is_configured() {
        return Err(ConfigError::Unconfigured);
    }
    if is_special(cfg.addr) {
        return Err(ConfigError::SpecialAddress);
    }
    let prefix = match cfg.prefix_len() {
        Some(p) if (1..=32).contains(&p) => p,
        _ => return Err(ConfigError::BadNetmask),
    };
    if prefix <= 30 {
        let host_bits = !u32_of(cfg.netmask);
        let host = u32_of(cfg.addr) & host_bits;
        if host == 0 || host == host_bits {
            return Err(ConfigError::NetworkOrBroadcastAddress);
        }
    }
    if let Some(g) = cfg.gateway {
        if g == cfg.addr {
            return Err(ConfigError::GatewayIsSelf);
        }
        if is_special(g) {
            return Err(ConfigError::SpecialGateway);
        }
        if prefix <= 30 && !same_subnet(g, cfg.addr, cfg.netmask) {
            return Err(ConfigError::GatewayOffLink);
        }
    }
    for d in cfg.dns.iter().flatten() {
        if is_special(*d) {
            return Err(ConfigError::SpecialResolver);
        }
    }
    Ok(())
}

/// What a configuration change means for the neighbour cache.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpAction {
    Keep,
    /// Address or netmask changed: every cached neighbour is suspect.
    FlushAll,
    /// Only the default gateway changed: drop the old pin, pin the new one.
    Repin {
        old: Option<[u8; 4]>,
        new: Option<[u8; 4]>,
    },
}

pub fn arp_action_for_change(old: &Ipv4Config, new: &Ipv4Config) -> ArpAction {
    if old.addr != new.addr || old.netmask != new.netmask {
        return ArpAction::FlushAll;
    }
    if old.gateway != new.gateway {
        return ArpAction::Repin {
            old: old.gateway,
            new: new.gateway,
        };
    }
    ArpAction::Keep
}

pub fn format_ipv4(ip: [u8; 4]) -> alloc::string::String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// `addr=A/P gw=G dns=D1,D2` — shared by `net status` and `net config`.
pub fn describe_addressing(cfg: &Ipv4Config) -> alloc::string::String {
    let prefix = match cfg.prefix_len() {
        Some(p) => alloc::format!("{p}"),
        None => alloc::string::String::from("?"),
    };
    let gw = match cfg.gateway {
        Some(g) => format_ipv4(g),
        None => alloc::string::String::from("none"),
    };
    let mut dns = alloc::string::String::new();
    for d in cfg.dns.iter().flatten() {
        if !dns.is_empty() {
            dns.push(',');
        }
        dns.push_str(&format_ipv4(*d));
    }
    if dns.is_empty() {
        dns.push_str("none");
    }
    alloc::format!(
        "addr={}/{} gw={} dns={}",
        format_ipv4(cfg.addr),
        prefix,
        gw,
        dns
    )
}

/// One-line operator summary (`net ipv4: …`); the QEMU expect test greps it.
pub fn describe(cfg: &Ipv4Config, src: ConfigSource) -> alloc::string::String {
    if !cfg.is_configured() {
        return alloc::format!("addr=none src={}", src.as_str());
    }
    alloc::format!("{} src={}", describe_addressing(cfg), src.as_str())
}

// ── ARP neighbour cache ──────────────────────────────────────────────────────
//
// Replaces the single `GW_MAC` entry (net.rs, pre-2026-09).  Policy:
//   * learn ONLY for an address we asked about (entry Incomplete/Failed) —
//     an unsolicited reply, GARP or request never creates an entry;
//   * a Reachable entry never changes MAC except through a solicited
//     refresh (`begin_refresh` + reply within ARP_SOLICIT_WINDOW_MS) — the
//     generalisation of "Important 10" (gateway MAC lock against GARP spam);
//   * the default gateway is pinned: it never ages and is never evicted;
//     it is re-resolved on DHCP renew and link-up (router replacement,
//     networking-03) instead of staying locked until reboot.

pub const ARP_CACHE_SLOTS: usize = 16;
/// Unpinned entries re-resolve after 5 minutes.
pub const ARP_REACHABLE_MS: u64 = 300_000;
/// Minimum spacing between requests for one address (RFC 1122 §2.3.2.1
/// "SHOULD NOT flood": at most one per second).
pub const ARP_RETRY_MS: u64 = 1_000;
/// Requests sent before an address is declared unreachable.
pub const ARP_MAX_PROBES: u8 = 3;
/// How long a failed address short-circuits lookups before retrying.
pub const ARP_FAILED_HOLD_MS: u64 = 10_000;
/// A refresh reply is accepted as solicited only this long after the request.
pub const ARP_SOLICIT_WINDOW_MS: u64 = 3_000;

pub const ARP_OP_REQUEST: u16 = 1;
pub const ARP_OP_REPLY: u16 = 2;
pub const ARP_FRAME_LEN: usize = 42;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpState {
    Empty,
    Incomplete,
    Reachable,
    Failed,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ArpEntry {
    pub ip: [u8; 4],
    pub mac: [u8; 6],
    pub state: ArpState,
    pub pinned: bool,
    pub refreshing: bool,
    /// Different MAC offered by a solicited reply during a refresh; installed
    /// only if the incumbent stays silent for the whole solicit window
    /// (review 2026-09-29: a blind attacker racing the real router must not
    /// win the gateway pin).  [0; 6] = none.
    pub candidate: [u8; 6],
    pub updated_ms: u64,
    pub last_request_ms: u64,
    pub probes: u8,
}

impl ArpEntry {
    pub const EMPTY: ArpEntry = ArpEntry {
        ip: [0; 4],
        mac: [0; 6],
        state: ArpState::Empty,
        pinned: false,
        refreshing: false,
        candidate: [0; 6],
        updated_ms: 0,
        last_request_ms: 0,
        probes: 0,
    };
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpLookup {
    Hit([u8; 6]),
    /// Caller must transmit an ARP request for this address now.
    SendRequest,
    /// A request is in flight; try again later.
    Pending,
    /// `ARP_MAX_PROBES` went unanswered; held for `ARP_FAILED_HOLD_MS`.
    Failed,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpUpdate {
    Learned,
    Refreshed,
    /// Solicited reply offered a different MAC during a refresh; held until
    /// the window closes and installed only if the incumbent never confirms.
    CandidateHeld,
    /// Reachable entry, different MAC, not solicited — possible spoof.
    RejectedMacChange,
    Unsolicited,
    Ignored,
}

fn mac_is_unicast(mac: [u8; 6]) -> bool {
    mac != [0; 6] && mac[0] & 1 == 0
}

pub struct ArpCache {
    entries: [ArpEntry; ARP_CACHE_SLOTS],
}

impl ArpCache {
    pub const fn new() -> Self {
        Self {
            entries: [ArpEntry::EMPTY; ARP_CACHE_SLOTS],
        }
    }

    fn find(&self, ip: [u8; 4]) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.state != ArpState::Empty && e.ip == ip)
    }

    /// Empty slot, else the best unpinned victim: Failed, then Incomplete,
    /// then the least recently confirmed Reachable.
    fn alloc_slot(&self) -> Option<usize> {
        if let Some(i) = self.entries.iter().position(|e| e.state == ArpState::Empty) {
            return Some(i);
        }
        let mut best: Option<(usize, u8, u64)> = None;
        for (i, e) in self.entries.iter().enumerate() {
            if e.pinned {
                continue;
            }
            let rank = match e.state {
                ArpState::Failed => 0,
                ArpState::Incomplete => 1,
                _ => 2,
            };
            let better = match best {
                None => true,
                Some((_, br, bt)) => rank < br || (rank == br && e.updated_ms < bt),
            };
            if better {
                best = Some((i, rank, e.updated_ms));
            }
        }
        best.map(|b| b.0)
    }

    pub fn state_of(&self, ip: [u8; 4]) -> ArpState {
        self.find(ip)
            .map_or(ArpState::Empty, |i| self.entries[i].state)
    }

    /// A caller that waits for the answer (ping, DNS, a TCP connect) gives
    /// a Failed entry a fresh round of probes instead of failing at once
    /// for the rest of `ARP_FAILED_HOLD_MS` (2026-12-21: the first ping
    /// after a Wi-Fi join failed at once, the next one answered).  The
    /// hold still guards the background lookups.  True if it was Failed.
    pub fn retry_failed(&mut self, ip: [u8; 4]) -> bool {
        let Some(i) = self.find(ip) else {
            return false;
        };
        let e = &mut self.entries[i];
        if e.state != ArpState::Failed {
            return false;
        }
        e.state = ArpState::Incomplete;
        e.probes = 0;
        e.last_request_ms = 0;
        true
    }

    /// Side-effect-free lookup (used by `net::cached_mac` / `gw_mac`).
    pub fn peek(&self, ip: [u8; 4], now_ms: u64) -> Option<[u8; 6]> {
        let e = &self.entries[self.find(ip)?];
        if e.state == ArpState::Reachable
            && (e.pinned || now_ms.saturating_sub(e.updated_ms) < ARP_REACHABLE_MS)
        {
            Some(e.mac)
        } else {
            None
        }
    }

    pub fn lookup(&mut self, ip: [u8; 4], now_ms: u64) -> ArpLookup {
        let Some(idx) = self.find(ip) else {
            let Some(i) = self.alloc_slot() else {
                return ArpLookup::Pending;
            };
            self.entries[i] = ArpEntry {
                ip,
                state: ArpState::Incomplete,
                probes: 1,
                last_request_ms: now_ms,
                updated_ms: now_ms,
                ..ArpEntry::EMPTY
            };
            return ArpLookup::SendRequest;
        };
        let e = &mut self.entries[idx];
        match e.state {
            ArpState::Reachable => {
                // Refresh window over: the incumbent never confirmed, so a
                // held candidate (router replaced) takes over.
                if e.refreshing && now_ms.saturating_sub(e.last_request_ms) > ARP_SOLICIT_WINDOW_MS
                {
                    if e.candidate != [0; 6] {
                        e.mac = e.candidate;
                        e.updated_ms = now_ms;
                    }
                    e.refreshing = false;
                    e.candidate = [0; 6];
                }
                if e.pinned || now_ms.saturating_sub(e.updated_ms) < ARP_REACHABLE_MS {
                    return ArpLookup::Hit(e.mac);
                }
                // Aged out: re-resolve from scratch so a replaced host's new
                // MAC is learned from the solicited reply.
                e.state = ArpState::Incomplete;
                e.mac = [0; 6];
                e.refreshing = false;
                e.probes = 1;
                e.last_request_ms = now_ms;
                e.updated_ms = now_ms;
                ArpLookup::SendRequest
            }
            ArpState::Incomplete => {
                if now_ms.saturating_sub(e.last_request_ms) < ARP_RETRY_MS {
                    return ArpLookup::Pending;
                }
                if e.probes >= ARP_MAX_PROBES {
                    e.state = ArpState::Failed;
                    e.updated_ms = now_ms;
                    return ArpLookup::Failed;
                }
                e.probes += 1;
                e.last_request_ms = now_ms;
                ArpLookup::SendRequest
            }
            ArpState::Failed => {
                if now_ms.saturating_sub(e.updated_ms) < ARP_FAILED_HOLD_MS {
                    return ArpLookup::Failed;
                }
                e.state = ArpState::Incomplete;
                e.probes = 1;
                e.last_request_ms = now_ms;
                ArpLookup::SendRequest
            }
            ArpState::Empty => ArpLookup::Pending,
        }
    }

    /// Feed the sender binding of any received ARP request or reply.
    pub fn on_arp(&mut self, sender_ip: [u8; 4], sender_mac: [u8; 6], now_ms: u64) -> ArpUpdate {
        self.on_arp_frame(sender_ip, sender_mac, true, now_ms)
    }

    /// Feed one received ARP frame.  `solicited` is true only for an ARP
    /// REPLY whose target is our address, sent unicast to our MAC — i.e. an
    /// answer to a request we could have sent.  Gratuitous ARP and requests
    /// may confirm an existing binding but never create or change one
    /// (review 2026-09-29, NET Important 1).
    pub fn on_arp_frame(
        &mut self,
        sender_ip: [u8; 4],
        sender_mac: [u8; 6],
        solicited: bool,
        now_ms: u64,
    ) -> ArpUpdate {
        if !mac_is_unicast(sender_mac) || sender_ip == [0; 4] {
            return ArpUpdate::Ignored;
        }
        let Some(i) = self.find(sender_ip) else {
            return ArpUpdate::Unsolicited;
        };
        let e = &mut self.entries[i];
        let in_window = now_ms.saturating_sub(e.last_request_ms) <= ARP_SOLICIT_WINDOW_MS;
        match e.state {
            ArpState::Incomplete | ArpState::Failed => {
                // Learn only an answer to a probe actually outstanding: a
                // freshly pinned (probes == 0) or long-failed entry has none.
                if !solicited || e.probes == 0 || !in_window {
                    return ArpUpdate::Unsolicited;
                }
                e.mac = sender_mac;
                e.state = ArpState::Reachable;
                e.updated_ms = now_ms;
                e.probes = 0;
                e.refreshing = false;
                e.candidate = [0; 6];
                ArpUpdate::Learned
            }
            ArpState::Reachable => {
                if e.mac == sender_mac {
                    e.updated_ms = now_ms;
                    e.refreshing = false;
                    e.candidate = [0; 6];
                    return ArpUpdate::Refreshed;
                }
                if solicited && e.refreshing && in_window {
                    if e.candidate == [0; 6] {
                        e.candidate = sender_mac;
                    }
                    return ArpUpdate::CandidateHeld;
                }
                ArpUpdate::RejectedMacChange
            }
            ArpState::Empty => ArpUpdate::Unsolicited,
        }
    }

    /// Pin `ip` (the default gateway).  Creates an Incomplete entry whose
    /// first request is due immediately.
    pub fn pin(&mut self, ip: [u8; 4], now_ms: u64) {
        if let Some(i) = self.find(ip) {
            self.entries[i].pinned = true;
            return;
        }
        if let Some(i) = self.alloc_slot() {
            self.entries[i] = ArpEntry {
                ip,
                state: ArpState::Incomplete,
                pinned: true,
                probes: 0,
                last_request_ms: now_ms.saturating_sub(ARP_RETRY_MS),
                updated_ms: now_ms,
                ..ArpEntry::EMPTY
            };
        }
    }

    /// Mark a Reachable entry as awaiting a solicited refresh.  Returns true
    /// when the caller must send the ARP request now; false when the entry
    /// is not Reachable (a normal `lookup` resolves it instead).
    pub fn begin_refresh(&mut self, ip: [u8; 4], now_ms: u64) -> bool {
        match self.find(ip) {
            Some(i) if self.entries[i].state == ArpState::Reachable => {
                self.entries[i].refreshing = true;
                self.entries[i].last_request_ms = now_ms;
                true
            }
            _ => false,
        }
    }

    /// Drop one entry entirely (including its pin).
    pub fn invalidate(&mut self, ip: [u8; 4]) {
        if let Some(i) = self.find(ip) {
            self.entries[i] = ArpEntry::EMPTY;
        }
    }

    /// Link down / operator flush: forget every neighbour but keep pinned
    /// entries (reset to Incomplete) so the gateway re-resolves at once.
    pub fn flush(&mut self) {
        for e in &mut self.entries {
            if e.pinned {
                *e = ArpEntry {
                    ip: e.ip,
                    state: ArpState::Incomplete,
                    pinned: true,
                    ..ArpEntry::EMPTY
                };
            } else {
                *e = ArpEntry::EMPTY;
            }
        }
    }

    /// Address/netmask change: nothing cached is trustworthy.
    pub fn clear(&mut self) {
        self.entries = [ArpEntry::EMPTY; ARP_CACHE_SLOTS];
    }

    pub fn entries(&self) -> &[ArpEntry; ARP_CACHE_SLOTS] {
        &self.entries
    }
}

pub fn format_mac(m: [u8; 6]) -> alloc::string::String {
    alloc::format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0],
        m[1],
        m[2],
        m[3],
        m[4],
        m[5]
    )
}

/// `net arp` line: `IP MAC state[ pinned] age=Ns|probes=N`.
pub fn describe_arp(e: &ArpEntry, now_ms: u64) -> alloc::string::String {
    let state = match e.state {
        ArpState::Empty => "empty",
        ArpState::Incomplete => "incomplete",
        ArpState::Reachable => "reachable",
        ArpState::Failed => "failed",
    };
    let pin = if e.pinned { " pinned" } else { "" };
    let mac = if e.state == ArpState::Reachable {
        format_mac(e.mac)
    } else {
        alloc::string::String::from("--:--:--:--:--:--")
    };
    let tail = if e.state == ArpState::Reachable {
        alloc::format!("age={}s", now_ms.saturating_sub(e.updated_ms) / 1000)
    } else {
        alloc::format!("probes={}", e.probes)
    };
    alloc::format!("{} {} {}{} {}", format_ipv4(e.ip), mac, state, pin, tail)
}

/// RFC 5227 §2.1.1: while probing `watch_ip`, another host claims it if it
/// sends ANY ARP with sender IP == `watch_ip`, or an ARP probe (sender IP
/// 0.0.0.0) for the same target.  `watch_ip == 0.0.0.0` means no probe.
pub fn arp_claims_address(
    watch_ip: [u8; 4],
    our_mac: [u8; 6],
    op: u16,
    sender_ip: [u8; 4],
    sender_mac: [u8; 6],
    target_ip: [u8; 4],
) -> bool {
    if watch_ip == [0; 4] || sender_mac == our_mac {
        return false;
    }
    if sender_ip == watch_ip {
        return true;
    }
    op == ARP_OP_REQUEST && sender_ip == [0; 4] && target_ip == watch_ip
}

/// Ethernet + ARP (RFC 826, Ethernet/IPv4) frame.
pub fn build_arp_frame(
    op: u16,
    eth_dst: [u8; 6],
    sender_mac: [u8; 6],
    sender_ip: [u8; 4],
    target_mac: [u8; 6],
    target_ip: [u8; 4],
) -> [u8; ARP_FRAME_LEN] {
    let mut p = [0u8; ARP_FRAME_LEN];
    p[0..6].copy_from_slice(&eth_dst);
    p[6..12].copy_from_slice(&sender_mac);
    p[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
    p[14..16].copy_from_slice(&1u16.to_be_bytes()); // htype Ethernet
    p[16..18].copy_from_slice(&0x0800u16.to_be_bytes()); // ptype IPv4
    p[18] = 6;
    p[19] = 4;
    p[20..22].copy_from_slice(&op.to_be_bytes());
    p[22..28].copy_from_slice(&sender_mac);
    p[28..32].copy_from_slice(&sender_ip);
    p[32..38].copy_from_slice(&target_mac);
    p[38..42].copy_from_slice(&target_ip);
    p
}

// ── Link debounce ────────────────────────────────────────────────────────────
//
// A PHY link state must be seen LINK_DEBOUNCE_SAMPLES times in a row before
// it counts.  Same lesson as the xHCI single-sample teardown (2026-09, USB
// disconnect on one CCS=0 read): one noisy MDIO read must not flush ARP or
// restart DHCP.

pub const LINK_DEBOUNCE_SAMPLES: u8 = 2;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum LinkEvent {
    WentDown,
    CameUp,
}

pub struct LinkMonitor {
    up: bool,
    contrary: u8,
}

impl LinkMonitor {
    pub const fn new(initial_up: bool) -> Self {
        Self {
            up: initial_up,
            contrary: 0,
        }
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    pub fn sample(&mut self, up: bool) -> Option<LinkEvent> {
        if up == self.up {
            self.contrary = 0;
            return None;
        }
        self.contrary = self.contrary.saturating_add(1);
        if self.contrary < LINK_DEBOUNCE_SAMPLES {
            return None;
        }
        self.up = up;
        self.contrary = 0;
        Some(if up {
            LinkEvent::CameUp
        } else {
            LinkEvent::WentDown
        })
    }
}

// ── Two-port failover (2026-12-17, Orange Pi 5 Plus RTL8125B pair) ───────────
//
// Pure rule behind `net_rtl8125::Rtl8125Ports::sample_link`: one NIC made of
// two ports, the stack on the ACTIVE one. The active port is kept while it
// has link; when it has been down AND the other up for FAILOVER_SAMPLES
// samples in a row, the other becomes active.
//
// Every one of those FAILOVER_SAMPLES samples - INCLUDING the one that makes
// the switch - reports the link DOWN to the stack, so its `LinkMonitor` sees
// LINK_DEBOUNCE_SAMPLES downs, raises WentDown (ARP flush) and then CameUp on
// the new port (DHCP re-check, ARP announcement + gratuitous ARP, which also
// moves the station MAC on a switch that had it on the dead port). Review of
// the first version (same day): the switching sample reported the NEW port's
// link, so only FAILOVER_SAMPLES - 1 downs reached the monitor and a fast
// failover raised no event at all.

/// Link samples the active port must be down AND the other port up before
/// the other becomes active.
pub const FAILOVER_SAMPLES: u8 = 2;
const _: () = assert!(FAILOVER_SAMPLES >= LINK_DEBOUNCE_SAMPLES);

/// One sample of `PortFailover::step`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct LinkSample {
    /// What the stack is told: link of the active port, but DOWN in the
    /// sample that switches (see above).
    pub up: bool,
    /// Either port has link (`dual_nic` keeps Ethernet while this holds, so
    /// a port failover in progress does not flap to Wi-Fi).
    pub any_up: bool,
    /// The active port changed in this sample.
    pub switched: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct PortFailover {
    active: usize,
    other_up_streak: u8,
    failovers: u32,
}

impl PortFailover {
    /// `active` = 0 or 1, the port the stack starts on.
    pub const fn new(active: usize) -> Self {
        Self {
            active: active & 1,
            other_up_streak: 0,
            failovers: 0,
        }
    }

    pub fn active(&self) -> usize {
        self.active
    }

    pub fn failovers(&self) -> u32 {
        self.failovers
    }

    /// One link sample of both ports (`up[i]` = port i has link; a port that
    /// did not start is never up).
    pub fn step(&mut self, up: [bool; 2]) -> LinkSample {
        let (a, o) = (self.active, 1 - self.active);
        let mut switched = false;
        if !up[a] && up[o] {
            self.other_up_streak = self.other_up_streak.saturating_add(1);
            if self.other_up_streak >= FAILOVER_SAMPLES {
                self.active = o;
                self.other_up_streak = 0;
                self.failovers = self.failovers.wrapping_add(1);
                switched = true;
            }
        } else {
            self.other_up_streak = 0;
        }
        LinkSample {
            up: !switched && up[self.active],
            any_up: up[0] || up[1],
            switched,
        }
    }
}

/// Rewrite the client hardware address of a DHCP message inside an
/// Ethernet II frame from `from` to `to`: the BOOTP `chaddr` field and a
/// client identifier option (61) of the form hardware type 1 + address.
/// `true` when something was rewritten; the UDP checksum is then cleared
/// (0 = none, RFC 768), which every DHCP peer accepts.
///
/// For the 5 Plus NIC selector (2026-12-20): the stack keeps the Ethernet
/// MAC, frames over Wi-Fi leave with the radio's MAC, and until this date
/// the DHCP message inside still named the Ethernet one.  The server then
/// bound the address to a MAC that is not on the air: a reply sent to
/// `chaddr` never arrives, and an access point that answers or filters
/// ARP from its DHCP table sees our ARP as a foreign station (board run of
/// that day: lease bound after several tries, gateway never answered ARP -
/// whether this mismatch was the cause there is UNVERIFIED).  Only a
/// whole IPv4 UDP frame between ports 67 and 68 with the DHCP cookie is
/// touched; anything shorter or odd is left alone.
pub fn dhcp_rewrite_mac(f: &mut [u8], from: [u8; 6], to: [u8; 6]) -> bool {
    if f.len() < 14 + 20 + 8 + 240 || f[12..14] != [0x08, 0x00] {
        return false;
    }
    let ihl = usize::from(f[14] & 0x0F) * 4;
    if f[14] >> 4 != 4 || ihl < 20 || f[23] != 17 {
        return false;
    }
    let udp = 14 + ihl;
    let Some(ports) = f.get(udp..udp + 4) else {
        return false;
    };
    let sp = u16::from_be_bytes([ports[0], ports[1]]);
    let dp = u16::from_be_bytes([ports[2], ports[3]]);
    if !matches!((sp, dp), (68, 67) | (67, 68)) {
        return false;
    }
    let d = udp + 8;
    if f.len() < d + 240 || f[d + 236..d + 240] != [99, 130, 83, 99] {
        return false;
    }
    let mut changed = false;
    // htype 1 (Ethernet), hlen 6.
    if f[d + 1] == 1 && f[d + 2] == 6 && f[d + 28..d + 34] == from {
        f[d + 28..d + 34].copy_from_slice(&to);
        changed = true;
    }
    let mut o = d + 240;
    while o < f.len() {
        match f[o] {
            0 => o += 1,
            255 => break,
            code => {
                let Some(&len) = f.get(o + 1) else { break };
                let len = usize::from(len);
                let Some(v) = f.get_mut(o + 2..o + 2 + len) else {
                    break;
                };
                if code == 61 && len == 7 && v[0] == 1 && v[1..7] == from {
                    v[1..7].copy_from_slice(&to);
                    changed = true;
                }
                o += 2 + len;
            }
        }
    }
    if changed {
        f[udp + 6] = 0;
        f[udp + 7] = 0;
    }
    changed
}

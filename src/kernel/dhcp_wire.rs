//! Pure `DHCPv4` wire format and lease arithmetic (RFC 2131, RFC 2132) for
//! `kernel::dhcp`.  No kernel imports: `tests/kernel_unit_tests.rs`
//! `#[path]`-mounts this file, which gives DHCP option parsing its first
//! executed tests (gap review 2026-09-29 networking-13/23 — the old parser
//! read options 53/54/3/6/51 only and discarded the netmask it requested,
//! and renew/rebind sent the SELECTING message form).
//!
//! References: RFC 2131 §4.3.2 + Table 5 (per-state REQUEST fields),
//! §4.4.5 (T1/T2/expiry), RFC 2132 §3.3 (option 1), §3.5 (3), §3.8 (6),
//! §8.3 (42), §9.2 (51, 0xFFFFFFFF = infinite), §9.11/§9.12 (58/59).
//! `https://www.rfc-editor.org/rfc/rfc2131`  `https://www.rfc-editor.org/rfc/rfc2132`

pub const ETH_HDR: usize = 14;
pub const IP_HDR: usize = 20;
pub const UDP_HDR: usize = 8;
const ET_IPV4: u16 = 0x0800;
const IPPROTO_UDP: u8 = 17;
pub const DHCP_CLIENT_PORT: u16 = 68;
pub const DHCP_SERVER_PORT: u16 = 67;

pub const DHCP_DISCOVER: u8 = 1;
pub const DHCP_OFFER: u8 = 2;
pub const DHCP_REQUEST: u8 = 3;
pub const DHCP_DECLINE: u8 = 4;
pub const DHCP_ACK: u8 = 5;
pub const DHCP_NAK: u8 = 6;
pub const DHCP_RELEASE: u8 = 7;

pub const DHCP_COOKIE: [u8; 4] = [99, 130, 83, 99];
/// 300 (the BOOTP minimum) until 2026-12-21; 348 makes room for the host
/// name (option 12) and vendor class (option 60), up to 32 bytes each.
pub const DHCP_PAYLOAD_LEN: usize = 348;
pub const DHCP_FRAME_LEN: usize = ETH_HDR + IP_HDR + UDP_HDR + DHCP_PAYLOAD_LEN;
pub const MAX_DNS: usize = 2;
pub const MAX_NTP: usize = 2;
pub const INFINITE_LEASE: u32 = u32::MAX;
/// Server omitted option 51.
pub const DEFAULT_LEASE_SECS: u32 = 3600;
/// Floor for hostile/broken 1-second leases (renewal storm guard).
pub const MIN_LEASE_SECS: u32 = 60;

/// Fields we use from one OFFER/ACK/NAK.  `None`/0 = option absent.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct ParsedReply {
    pub msg_type: u8,
    pub yiaddr: [u8; 4],
    pub server_id: [u8; 4],
    pub netmask: Option<[u8; 4]>,
    pub router: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; MAX_DNS],
    pub ntp: [Option<[u8; 4]>; MAX_NTP],
    pub lease_secs: u32,
    pub t1_secs: u32,
    pub t2_secs: u32,
}

/// A bound lease.  `netmask` is always set (classful default when the
/// server omitted option 1); `t1_secs`/`t2_secs` 0 = RFC defaults.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct DhcpLease {
    pub ip: [u8; 4],
    pub netmask: [u8; 4],
    pub router: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; MAX_DNS],
    pub ntp: [Option<[u8; 4]>; MAX_NTP],
    pub server_id: [u8; 4],
    pub lease_secs: u32,
    pub t1_secs: u32,
    pub t2_secs: u32,
}

impl DhcpLease {
    pub const EMPTY: DhcpLease = DhcpLease {
        ip: [0; 4],
        netmask: [0; 4],
        router: None,
        dns: [None, None],
        ntp: [None, None],
        server_id: [0; 4],
        lease_secs: 0,
        t1_secs: 0,
        t2_secs: 0,
    };
}

fn usable_unicast(ip: [u8; 4]) -> bool {
    ip != [0; 4] && ip[0] != 0 && ip[0] != 127 && ip[0] < 224
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Up to N usable unicast IPv4 addresses from an address-list option.
fn read_ip_list<const N: usize>(data: &[u8]) -> [Option<[u8; 4]>; N] {
    let mut out = [None; N];
    let mut k = 0;
    for chunk in data.chunks_exact(4) {
        if k == N {
            break;
        }
        let ip = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if usable_unicast(ip) {
            out[k] = Some(ip);
            k += 1;
        }
    }
    out
}

/// Parse one server→client DHCP frame addressed to (`xid`, `mac`).
pub fn parse_reply(frame: &[u8], xid: u32, mac: [u8; 6]) -> Option<ParsedReply> {
    if frame.len() < ETH_HDR + IP_HDR + UDP_HDR + 240 {
        return None;
    }
    if u16::from_be_bytes([frame[12], frame[13]]) != ET_IPV4 {
        return None;
    }
    let ip = &frame[ETH_HDR..];
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    if ihl < IP_HDR || frame.len() < ETH_HDR + ihl + UDP_HDR + 240 || ip[9] != IPPROTO_UDP {
        return None;
    }
    let udp_off = ETH_HDR + ihl;
    let udp = &frame[udp_off..];
    if u16::from_be_bytes([udp[0], udp[1]]) != DHCP_SERVER_PORT
        || u16::from_be_bytes([udp[2], udp[3]]) != DHCP_CLIENT_PORT
    {
        return None;
    }
    let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if udp_len < UDP_HDR + 240 || udp_off + udp_len > frame.len() {
        return None;
    }
    let dhcp = &udp[UDP_HDR..udp_len];
    if dhcp[0] != 2 || dhcp[1] != 1 || dhcp[2] != 6 {
        return None;
    }
    if be32(&dhcp[4..8]) != xid || dhcp[28..34] != mac || dhcp[236..240] != DHCP_COOKIE {
        return None;
    }

    let mut r = ParsedReply {
        yiaddr: [dhcp[16], dhcp[17], dhcp[18], dhcp[19]],
        ..ParsedReply::default()
    };
    let mut i = 240usize;
    while i < dhcp.len() {
        let code = dhcp[i];
        i += 1;
        if code == 0 {
            continue;
        }
        if code == 255 || i >= dhcp.len() {
            break;
        }
        let len = dhcp[i] as usize;
        i += 1;
        if i + len > dhcp.len() {
            break; // truncated option: keep what we already have
        }
        let v = &dhcp[i..i + len];
        match code {
            53 if len >= 1 => r.msg_type = v[0],
            54 if len >= 4 => r.server_id.copy_from_slice(&v[..4]),
            1 if len == 4 => r.netmask = Some([v[0], v[1], v[2], v[3]]),
            3 if len >= 4 => r.router = read_ip_list::<1>(v)[0],
            6 if len >= 4 => r.dns = read_ip_list::<MAX_DNS>(v),
            42 if len >= 4 => r.ntp = read_ip_list::<MAX_NTP>(v),
            51 if len >= 4 => r.lease_secs = be32(v),
            58 if len >= 4 => r.t1_secs = be32(v),
            59 if len >= 4 => r.t2_secs = be32(v),
            _ => {}
        }
        i += len;
    }
    Some(r)
}

/// RFC 791 class default for a lease without option 1 (RFC 2132 §3.3 makes
/// it optional) — the same fallback as Linux net/ipv4/ipconfig.c
/// (`IN_CLASSA/B/C` defaults):
/// `https://github.com/torvalds/linux/blob/master/net/ipv4/ipconfig.c`
pub fn classful_mask(addr: [u8; 4]) -> [u8; 4] {
    match addr[0] {
        0..=127 => [255, 0, 0, 0],
        128..=191 => [255, 255, 0, 0],
        _ => [255, 255, 255, 0],
    }
}

/// Build the lease from the ACK, filling anything the ACK omitted from the
/// OFFER (servers commonly repeat only some options in the ACK).
pub fn lease_from(offer: Option<&ParsedReply>, ack: &ParsedReply) -> Option<DhcpLease> {
    if !usable_unicast(ack.yiaddr) {
        return None;
    }
    let o = offer.copied().unwrap_or_default();
    let nz = |a: u32, b: u32| if a != 0 { a } else { b };
    Some(DhcpLease {
        ip: ack.yiaddr,
        netmask: ack
            .netmask
            .or(o.netmask)
            .unwrap_or_else(|| classful_mask(ack.yiaddr)),
        router: ack.router.or(o.router),
        dns: if ack.dns[0].is_some() { ack.dns } else { o.dns },
        ntp: if ack.ntp[0].is_some() { ack.ntp } else { o.ntp },
        server_id: if ack.server_id == [0; 4] {
            o.server_id
        } else {
            ack.server_id
        },
        lease_secs: nz(ack.lease_secs, o.lease_secs),
        t1_secs: nz(ack.t1_secs, o.t1_secs),
        t2_secs: nz(ack.t2_secs, o.t2_secs),
    })
}

/// Apply a RENEWING/REBINDING/INIT-REBOOT ACK to the current lease: fields
/// present in the ACK win, absent ones are kept.  A changed router or mask
/// here is how a mid-lease network change reaches `net::set_ipv4_config`.
pub fn merge_renewal(old: &DhcpLease, ack: &ParsedReply) -> DhcpLease {
    let mut l = *old;
    if usable_unicast(ack.yiaddr) {
        l.ip = ack.yiaddr;
    }
    if let Some(m) = ack.netmask {
        l.netmask = m;
    }
    if ack.router.is_some() {
        l.router = ack.router;
    }
    if ack.dns[0].is_some() {
        l.dns = ack.dns;
    }
    if ack.ntp[0].is_some() {
        l.ntp = ack.ntp;
    }
    if ack.server_id != [0; 4] {
        l.server_id = ack.server_id;
    }
    if ack.lease_secs != 0 {
        l.lease_secs = ack.lease_secs;
    }
    l.t1_secs = ack.t1_secs;
    l.t2_secs = ack.t2_secs;
    l
}

/// Which RFC 2131 §4.3.2 client state a DHCPREQUEST is sent from.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RequestKind {
    /// After an OFFER: ciaddr 0, option 50 + 54, broadcast.
    Selecting { offered: [u8; 4], server: [u8; 4] },
    /// Link came back with a still-valid lease: ciaddr 0, option 50, no 54.
    InitReboot { ip: [u8; 4] },
    /// T1: ciaddr = ip, no 50/54, unicast to the leasing server.
    Renewing { ip: [u8; 4] },
    /// T2: ciaddr = ip, no 50/54, broadcast.
    Rebinding { ip: [u8; 4] },
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Message {
    pub msg_type: u8,
    pub xid: u32,
    pub mac: [u8; 6],
    pub ciaddr: [u8; 4],
    pub requested_ip: Option<[u8; 4]>,
    pub server_id: Option<[u8; 4]>,
    pub broadcast_flag: bool,
}

pub fn discover(xid: u32, mac: [u8; 6]) -> Message {
    Message {
        msg_type: DHCP_DISCOVER,
        xid,
        mac,
        ciaddr: [0; 4],
        requested_ip: None,
        server_id: None,
        broadcast_flag: true,
    }
}

pub fn request(kind: RequestKind, xid: u32, mac: [u8; 6]) -> Message {
    let base = Message {
        msg_type: DHCP_REQUEST,
        xid,
        mac,
        ciaddr: [0; 4],
        requested_ip: None,
        server_id: None,
        broadcast_flag: true,
    };
    match kind {
        RequestKind::Selecting { offered, server } => Message {
            requested_ip: Some(offered),
            server_id: if server == [0; 4] { None } else { Some(server) },
            ..base
        },
        RequestKind::InitReboot { ip } => Message {
            requested_ip: Some(ip),
            ..base
        },
        RequestKind::Renewing { ip } | RequestKind::Rebinding { ip } => Message {
            ciaddr: ip,
            broadcast_flag: false,
            ..base
        },
    }
}

/// RFC 2131 §4.4.1 / Table 5: DECLINE carries the refused address in
/// option 50 and the server id; no parameter request list.
pub fn decline(xid: u32, mac: [u8; 6], ip: [u8; 4], server: [u8; 4]) -> Message {
    Message {
        msg_type: DHCP_DECLINE,
        xid,
        mac,
        ciaddr: [0; 4],
        requested_ip: Some(ip),
        server_id: Some(server),
        broadcast_flag: true,
    }
}

/// RFC 2131 §4.4.6 / Table 5: RELEASE carries ciaddr + server id only.
pub fn release(xid: u32, mac: [u8; 6], ip: [u8; 4], server: [u8; 4]) -> Message {
    Message {
        msg_type: DHCP_RELEASE,
        xid,
        mac,
        ciaddr: ip,
        requested_ip: None,
        server_id: Some(server),
        broadcast_flag: false,
    }
}

/// Parameter request list: mask, router, DNS, NTP, lease, server id, T1, T2.
const PARAM_REQUEST_LIST: [u8; 8] = [1, 3, 6, 42, 51, 54, 58, 59];

/// Longest host name / vendor class sent (bytes).
pub const NAME_MAX: usize = 32;

/// RFC 1123 host name label from a configured device name: letters,
/// digits and '-' kept, spaces and '_' turned into '-', everything else
/// dropped, no leading or trailing '-', at most `NAME_MAX` bytes.  Empty
/// when nothing usable is left (then option 12 is not sent).
pub fn host_label(name: &str) -> ([u8; NAME_MAX], usize) {
    let mut out = [0u8; NAME_MAX];
    let mut n = 0;
    for c in name.bytes() {
        if n == NAME_MAX {
            break;
        }
        let c = match c {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' => c,
            b' ' | b'_' => b'-',
            _ => continue,
        };
        if c == b'-' && (n == 0 || out[n - 1] == b'-') {
            continue;
        }
        out[n] = c;
        n += 1;
    }
    while n > 0 && out[n - 1] == b'-' {
        n -= 1;
    }
    (out, n)
}

/// `encode_payload` plus option 12 (host name, RFC 2132 3.14) and option
/// 60 (vendor class identifier, 9.13) on DISCOVER and REQUEST, so a router
/// lists the device by name (2026-12-21: the 5 Plus showed only the
/// maker of its Wi-Fi card's MAC).  Empty strings are not sent; vendor
/// is printable ASCII only, cut at `NAME_MAX`.
pub fn encode_payload_named(
    m: &Message,
    host: &str,
    vendor: &str,
    out: &mut [u8; DHCP_PAYLOAD_LEN],
) {
    encode_payload(m, out);
    if m.msg_type != DHCP_DISCOVER && m.msg_type != DHCP_REQUEST {
        return;
    }
    let Some(mut i) = out[240..].iter().position(|b| *b == 255).map(|p| p + 240) else {
        return;
    };
    let (h, hn) = host_label(host);
    let mut v = [0u8; NAME_MAX];
    let mut vn = 0;
    for c in vendor
        .bytes()
        .filter(|c| (0x20..0x7f).contains(c))
        .take(NAME_MAX)
    {
        v[vn] = c;
        vn += 1;
    }
    for (code, val) in [(12u8, &h[..hn]), (60u8, &v[..vn])] {
        if val.is_empty() || i + 2 + val.len() + 1 > out.len() {
            continue;
        }
        out[i] = code;
        out[i + 1] = val.len() as u8;
        out[i + 2..i + 2 + val.len()].copy_from_slice(val);
        i += 2 + val.len();
    }
    out[i] = 255;
}

pub fn encode_payload(m: &Message, out: &mut [u8; DHCP_PAYLOAD_LEN]) {
    out.fill(0);
    out[0] = 1; // BOOTREQUEST
    out[1] = 1; // htype Ethernet
    out[2] = 6; // hlen
    out[4..8].copy_from_slice(&m.xid.to_be_bytes());
    if m.broadcast_flag {
        out[10..12].copy_from_slice(&0x8000u16.to_be_bytes());
    }
    out[12..16].copy_from_slice(&m.ciaddr);
    out[28..34].copy_from_slice(&m.mac);
    out[236..240].copy_from_slice(&DHCP_COOKIE);
    let mut i = 240usize;
    out[i..i + 3].copy_from_slice(&[53, 1, m.msg_type]);
    i += 3;
    out[i] = 61; // client identifier: htype + MAC
    out[i + 1] = 7;
    out[i + 2] = 1;
    out[i + 3..i + 9].copy_from_slice(&m.mac);
    i += 9;
    if let Some(ip) = m.requested_ip {
        out[i] = 50;
        out[i + 1] = 4;
        out[i + 2..i + 6].copy_from_slice(&ip);
        i += 6;
    }
    if let Some(s) = m.server_id {
        out[i] = 54;
        out[i + 1] = 4;
        out[i + 2..i + 6].copy_from_slice(&s);
        i += 6;
    }
    if m.msg_type == DHCP_DISCOVER || m.msg_type == DHCP_REQUEST {
        out[i] = 55;
        out[i + 1] = PARAM_REQUEST_LIST.len() as u8;
        out[i + 2..i + 2 + PARAM_REQUEST_LIST.len()].copy_from_slice(&PARAM_REQUEST_LIST);
        i += 2 + PARAM_REQUEST_LIST.len();
    }
    out[i] = 255;
}

/// Value of option `code` in an encoded client payload (tests + diagnostics).
pub fn find_option(payload: &[u8], code: u8) -> Option<&[u8]> {
    let mut i = 240usize;
    while i < payload.len() {
        let c = payload[i];
        if c == 255 {
            return None;
        }
        if c == 0 {
            i += 1;
            continue;
        }
        let len = *payload.get(i + 1)? as usize;
        let v = payload.get(i + 2..i + 2 + len)?;
        if c == code {
            return Some(v);
        }
        i += 2 + len;
    }
    None
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct FrameAddrs {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
}

fn ip_checksum(hdr: &[u8; IP_HDR]) -> u16 {
    let mut sum: u32 = 0;
    for i in (0..IP_HDR).step_by(2) {
        sum += u32::from(u16::from_be_bytes([hdr[i], hdr[i + 1]]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Ethernet/IPv4/UDP(68→67) framing; UDP checksum 0 (optional for IPv4).
pub fn encode_frame(
    a: &FrameAddrs,
    payload: &[u8; DHCP_PAYLOAD_LEN],
    out: &mut [u8],
) -> Option<usize> {
    let udp_len = UDP_HDR + payload.len();
    let ip_len = IP_HDR + udp_len;
    let frame_len = ETH_HDR + ip_len;
    if frame_len > out.len() {
        return None;
    }
    out[..6].copy_from_slice(&a.dst_mac);
    out[6..12].copy_from_slice(&a.src_mac);
    out[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());
    let mut ip = [0u8; IP_HDR];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&(ip_len as u16).to_be_bytes());
    ip[8] = 64;
    ip[9] = IPPROTO_UDP;
    ip[12..16].copy_from_slice(&a.src_ip);
    ip[16..20].copy_from_slice(&a.dst_ip);
    let ck = ip_checksum(&ip);
    ip[10..12].copy_from_slice(&ck.to_be_bytes());
    out[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&ip);
    let u = ETH_HDR + IP_HDR;
    out[u..u + 2].copy_from_slice(&DHCP_CLIENT_PORT.to_be_bytes());
    out[u + 2..u + 4].copy_from_slice(&DHCP_SERVER_PORT.to_be_bytes());
    out[u + 4..u + 6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    out[u + 6..u + 8].copy_from_slice(&[0, 0]);
    out[u + UDP_HDR..u + UDP_HDR + payload.len()].copy_from_slice(payload);
    Some(frame_len)
}

/// Seconds after binding at which RENEWING, REBINDING and expiry begin.
/// `u64::MAX` = never (infinite lease).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct LeaseTimes {
    pub t1: u64,
    pub t2: u64,
    pub expiry: u64,
}

pub fn lease_times(lease_secs: u32, t1_secs: u32, t2_secs: u32) -> LeaseTimes {
    if lease_secs == INFINITE_LEASE {
        return LeaseTimes {
            t1: u64::MAX,
            t2: u64::MAX,
            expiry: u64::MAX,
        };
    }
    let raw = if lease_secs == 0 {
        DEFAULT_LEASE_SECS
    } else {
        lease_secs
    };
    let lease = u64::from(raw.max(MIN_LEASE_SECS));
    let (def_t1, def_t2) = (lease / 2, lease * 7 / 8);
    let t1 = if t1_secs == 0 {
        def_t1
    } else {
        u64::from(t1_secs)
    };
    let t2 = if t2_secs == 0 {
        def_t2
    } else {
        u64::from(t2_secs)
    };
    // RFC 2131 §4.4.5 requires T1 < T2 < lease; a server that violates it
    // gets the defaults instead of a renewal schedule it made up.
    if t1 < t2 && t2 < lease {
        LeaseTimes {
            t1,
            t2,
            expiry: lease,
        }
    } else {
        LeaseTimes {
            t1: def_t1,
            t2: def_t2,
            expiry: lease,
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LeasePhase {
    Bound,
    Renewing,
    Rebinding,
    Expired,
}

impl LeasePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            LeasePhase::Bound => "bound",
            LeasePhase::Renewing => "renewing",
            LeasePhase::Rebinding => "rebinding",
            LeasePhase::Expired => "expired",
        }
    }
}

pub fn lease_phase(elapsed_secs: u64, t: &LeaseTimes) -> LeasePhase {
    if elapsed_secs >= t.expiry {
        LeasePhase::Expired
    } else if elapsed_secs >= t.t2 {
        LeasePhase::Rebinding
    } else if elapsed_secs >= t.t1 {
        LeasePhase::Renewing
    } else {
        LeasePhase::Bound
    }
}

/// Delay before background DISCOVER attempt `attempt` (0 = immediately):
/// 30 s doubling to a 5-minute cap, so a board with no DHCP server does not
/// broadcast-storm a clinical VLAN.
pub fn selecting_backoff_secs(attempt: u32) -> u64 {
    if attempt == 0 {
        return 0;
    }
    (30u64 << (attempt - 1).min(4)).min(300)
}

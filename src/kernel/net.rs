// Minimal ARP + IPv4 + TCP stack for NexusAI OS
//
// No external dependencies.  Designed for bare-metal, single-threaded use on
// QEMU virt (virtio-net) and the Orange Pi 5B (GMAC1).  Provides:
//   • ARP responder + solicited-only neighbour cache (net_route::ArpCache)
//   • IPv4 framing with an on-link/off-link next-hop decision taken from the
//     installed Ipv4Config (DHCP options 1/3/6 or persisted static config).
//     Until 2026-09 every outbound frame went to QEMU SLiRP's literal
//     10.0.2.2, so device-originated traffic died on any real LAN while
//     inbound SSH still worked (gap review networking-01/03).
//   • TCP server + client (SYN → SYN-ACK → ESTABLISHED, data rx/tx, FIN teardown)
//
// The application layer (sshd) calls `net::poll(server)` from its own poll
// function; all mutable state is hidden behind `unsafe { static mut }`, safe
// because this OS is single-threaded (one CPU, no async IRQ handlers touching
// this module).

// NIC backend selection. RK3588 boards carrying the `net-gmac-rk3588`
// feature (Orange Pi 5B) drive the onboard DWMAC GMAC1 + RTL8211F; every
// other build (QEMU virt, boards without the flag) keeps virtio-net. Both
// drivers expose the same contract: `probe() -> Option<NicDevice>`, a public
// `mac` field, `send_frame`, `recv_frame`, and `ETH_MTU`.
// Orange Pi 5 Plus (2026-12-16): the two RTL8125B behind PCIe x1.
#[cfg(all(feature = "soc-rk3588", feature = "net-gmac-rk3588"))]
use crate::drivers::net_gmac_rk3588 as nic;
#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    not(feature = "wifi-rtl8852be")
))]
use crate::drivers::net_rtl8125 as nic;
// 5 Plus with Wi-Fi (2026-12-16): RTL8125B or the RTL8852BE station,
// whichever has a link (`dual_nic` below).
#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    feature = "wifi-rtl8852be"
))]
use self::dual_nic as nic;
#[cfg(not(any(
    all(feature = "soc-rk3588", feature = "net-gmac-rk3588"),
    feature = "board-orangepi-5-plus"
)))]
use crate::drivers::net_virtio as nic;
#[cfg(all(feature = "soc-rk3588", feature = "net-gmac-rk3588"))]
type NicDevice = crate::drivers::net_gmac_rk3588::GmacNet;
#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    not(feature = "wifi-rtl8852be")
))]
type NicDevice = crate::drivers::net_rtl8125::Rtl8125Ports;
#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    feature = "wifi-rtl8852be"
))]
type NicDevice = dual_nic::DualNic;
#[cfg(not(any(
    all(feature = "soc-rk3588", feature = "net-gmac-rk3588"),
    feature = "board-orangepi-5-plus"
)))]
type NicDevice = crate::drivers::net_virtio::VirtioNet;

/// Orange Pi 5 Plus NIC selector (2026-12-16, BOARD-UNVERIFIED): the wired
/// RTL8125B when its cable is up, else the RTL8852BE Wi-Fi station once it
/// is associated with the 802.1X port open.  The net stack keeps ONE MAC
/// (`mac`, the Ethernet one when both exist); frames over Wi-Fi are
/// translated to the radio's own MAC (Ethernet SA / DA and the ARP sender
/// / target hardware address), because an AP drops frames whose source is
/// not the associated station.  A change of the active interface is
/// reported to the link monitor as one "down" sample so DHCP re-runs on
/// the new network.
///
/// 2026-12-17 (BOARD-UNVERIFIED): `eth` is now BOTH RTL8125B ports
/// (`Rtl8125Ports`, which fails over between them on link by itself), and
/// Ethernet is kept while EITHER port has link (`LinkSample::any_up`), so a
/// port failover in progress does not detour through Wi-Fi.  The "down"
/// report after an Ethernet <-> Wi-Fi change is now `LINK_DEBOUNCE_SAMPLES`
/// samples long: the single `false` it used to return was swallowed by the
/// link monitor's 2-sample debounce, so DHCP never re-ran on the new network.
/// The change itself is debounced too (review, same day): the wanted
/// interface must differ from the active one for `LINK_DEBOUNCE_SAMPLES`
/// samples in a row, so one bad `PHYstatus` read on the only cabled port no
/// longer costs a switch to Wi-Fi and back (each with its run of "down"
/// reports, an ARP flush and a DHCP re-check).
#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    feature = "wifi-rtl8852be"
))]
pub(crate) mod dual_nic {
    use crate::drivers::net_rtl8125::{self, Rtl8125Ports};
    use crate::drivers::wifi_net::{self, WifiNet};

    pub const ETH_MTU: usize = net_rtl8125::ETH_MTU;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub enum Active {
        Eth,
        Wifi,
    }

    pub struct DualNic {
        pub mac: [u8; 6],
        pub eth: Option<Rtl8125Ports>,
        pub wifi: Option<WifiNet<wifi_net::Radio>>,
        pub active: Active,
        /// Link samples still to report "down" after a change of interface.
        down_reports: u8,
        /// Consecutive samples the wanted interface differed from `active`.
        want_streak: u8,
        tx: [u8; ETH_MTU],
    }

    pub fn probe() -> Option<DualNic> {
        let eth = net_rtl8125::probe();
        // Wi-Fi bring-up is bounded (`wifi_rtl8852be_radio::bring_up`).
        let mut wifi = wifi_net::probe();
        // The network baked into the image (`make flash WIFI_SSID=...`):
        // start the join now; it runs from the poll loop like a typed
        // `wifi connect`, and `wifi disconnect` ends it for this boot.
        // The line names the network only, never the password.
        if let (Some(w), Some((ssid, pass))) = (wifi.as_mut(), wifi_net::baked()) {
            let WifiNet { sta, hw, .. } = w;
            if sta.connect(hw, ssid, pass, super::now_ms()) {
                crate::kernel::console_log::status_note(&alloc::format!(
                    "nexusai: wifi: joining the network baked into the image: {}",
                    core::str::from_utf8(ssid).unwrap_or("(non-text name)")
                ));
            }
        }
        let mac = match (&eth, &wifi) {
            (Some(e), _) => e.mac,
            (None, Some(w)) => w.mac,
            (None, None) => return None,
        };
        let active = if eth.is_some() {
            Active::Eth
        } else {
            Active::Wifi
        };
        Some(DualNic {
            mac,
            eth,
            wifi,
            active,
            down_reports: 0,
            want_streak: 0,
            tx: [0; ETH_MTU],
        })
    }

    fn swap_mac(f: &mut [u8], at: usize, from: [u8; 6], to: [u8; 6]) {
        if f.len() >= at + 6 && f[at..at + 6] == from {
            f[at..at + 6].copy_from_slice(&to);
        }
    }

    fn is_arp(f: &[u8]) -> bool {
        f.len() >= 42 && f[12..14] == [0x08, 0x06]
    }

    impl DualNic {
        pub fn send_frame(&mut self, frame: &[u8]) -> bool {
            match self.active {
                Active::Eth => self.eth.as_mut().is_some_and(|e| e.send_frame(frame)),
                Active::Wifi => {
                    let Some(w) = self.wifi.as_mut() else {
                        return false;
                    };
                    if frame.len() > ETH_MTU {
                        return false;
                    }
                    let f = &mut self.tx[..frame.len()];
                    f.copy_from_slice(frame);
                    swap_mac(f, 6, self.mac, w.mac);
                    if is_arp(f) {
                        swap_mac(f, 22, self.mac, w.mac);
                    }
                    // DHCP names the radio too (`dhcp_rewrite_mac`).
                    crate::kernel::net_route::dhcp_rewrite_mac(f, self.mac, w.mac);
                    w.send_frame(f)
                }
            }
        }

        pub fn recv_frame(&mut self, buf: &mut [u8]) -> Option<usize> {
            // The station runs its timers and handshakes from here, also
            // while Ethernet is the active interface.
            let now = super::now_ms();
            let wifi_got = match self.wifi.as_mut() {
                Some(w) => w.poll(now, buf).map(|n| (n, w.mac)),
                None => None,
            };
            if let Some((n, wmac)) = wifi_got {
                if self.active == Active::Wifi {
                    let f = &mut buf[..n];
                    swap_mac(f, 0, wmac, self.mac);
                    if is_arp(f) {
                        swap_mac(f, 32, wmac, self.mac);
                    }
                    crate::kernel::net_route::dhcp_rewrite_mac(f, wmac, self.mac);
                    return Some(n);
                }
            }
            match self.active {
                Active::Eth => self.eth.as_mut()?.recv_frame(buf),
                Active::Wifi => None,
            }
        }

        pub fn poll_link(&mut self) -> bool {
            // A port failover inside `Rtl8125Ports` needs no report here:
            // every sample of it, the switching one included, already
            // reports down (`net_route::PortFailover`, host-tested).
            let (eth_up, eth_any_up) = match self.eth.as_mut() {
                Some(e) => {
                    let s = e.sample_link();
                    (s.up, s.any_up)
                }
                None => (false, false),
            };
            let wifi_up = self.wifi.as_mut().is_some_and(WifiNet::poll_link);
            let want = if eth_any_up || !wifi_up {
                Active::Eth
            } else {
                Active::Wifi
            };
            let want = if self.eth.is_none() {
                Active::Wifi
            } else {
                want
            };
            if want == self.active {
                self.want_streak = 0;
            } else {
                self.want_streak = self.want_streak.saturating_add(1);
                if self.want_streak >= crate::kernel::net_route::LINK_DEBOUNCE_SAMPLES {
                    self.active = want;
                    self.want_streak = 0;
                    self.down_reports = crate::kernel::net_route::LINK_DEBOUNCE_SAMPLES;
                }
            }
            if self.down_reports > 0 {
                self.down_reports -= 1;
                return false;
            }
            match self.active {
                Active::Eth => eth_up,
                Active::Wifi => wifi_up,
            }
        }
    }
}

/// Run `f` on the Wi-Fi station NIC (console `wifi` verbs on the 5 Plus).
/// `None` before the net stack exists or without a radio backend.
#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    feature = "wifi-rtl8852be"
))]
pub(crate) fn with_wifi<R>(
    f: impl FnOnce(&mut crate::drivers::wifi_net::WifiNet<crate::drivers::wifi_net::Radio>, u64) -> R,
) -> Option<R> {
    // Safety: NET is published once at single-threaded init; the net stack
    // runs cooperatively on the primary core, as recv_raw_ethernet_frame.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return None;
        }
        &mut *ptr
    };
    let now = now_ms();
    Some(f(net.device.wifi.as_mut()?, now))
}

/// RTL8125B register/counter snapshot for `net status` (2026-12-16,
/// BOARD-UNVERIFIED; both ports and which is active since 2026-12-17).
/// `None` before the stack exists or without the wired NIC (5 Plus with
/// Wi-Fi only).
#[cfg(all(
    feature = "net-m2-pcie-gbe",
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588")
))]
pub(crate) fn rtl8125_status() -> Option<crate::drivers::net_rtl8125::Status> {
    let net = net_state()?;
    #[cfg(not(feature = "wifi-rtl8852be"))]
    {
        Some(net.device.status())
    }
    #[cfg(feature = "wifi-rtl8852be")]
    {
        net.device
            .eth
            .as_ref()
            .map(crate::drivers::net_rtl8125::Rtl8125Ports::status)
    }
}

/// Frame MTU of the active NIC backend — re-exported so consumers (dns.rs)
/// size their buffers without knowing which driver is selected.
pub const ETH_MTU: usize = nic::ETH_MTU;

use crate::kernel::net_route::{self, ArpLookup, ArpUpdate, NextHop};
use crate::kernel::tcp_window;
use crate::kernel::{firewall, logging};

/// C-NET: the IPv4 configuration model lives in the pure, host-tested
/// `net_route`; re-exported so consumers write `net::Ipv4Config`.
pub use crate::kernel::net_route::{ConfigSource, Ipv4Config};

// ── Wire-format constants ─────────────────────────────────────────────────────
const ETH_HDR: usize = 14; // dst(6) + src(6) + ethertype(2)
const IP_HDR: usize = 20; // fixed, no options
const TCP_HDR: usize = 20; // fixed, no options
const ARP_BODY: usize = 28; // for Ethernet / IPv4

const ET_ARP: u16 = 0x0806;
const ET_IPV4: u16 = 0x0800;
const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;
const UDP_HDR: usize = 8;

// TCP flag bits
const F_FIN: u8 = 0x01;
const F_SYN: u8 = 0x02;
const F_RST: u8 = 0x04;
const F_PSH: u8 = 0x08;
const F_ACK: u8 = 0x10;

// ── TCP connection state ──────────────────────────────────────────────────────
pub const MAX_TCP_CONNS: usize = 4;
const TCP_RX_CAP: usize = 524_288; // 512KB — allows host to push 2-3 JPEG frames ahead
const TCP_TX_CAP: usize = 4096;
/// `TCP_TX_CAP` as the initial send window (`TcpConn::reset_in_place`).
const TCP_TX_WINDOW: u32 = 4096;
const _: () = assert!(TCP_TX_WINDOW as usize == TCP_TX_CAP);

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum TcpState {
    Closed,
    SynSent, // outbound: SYN sent, waiting for SYN-ACK
    SynRcvd,
    Established,
    CloseWait, // received FIN, we haven't sent ours yet
    /// We sent FIN (or RST, `TcpConn::close_with`).  A server connection stays
    /// here until both sides are closed, at most 3.5 s (`close_step`).
    FinSent,
    Done, // fully closed, slot can be recycled
}

pub struct TcpConn {
    pub state: TcpState,
    pub remote_ip: [u8; 4],
    pub remote_port: u16,
    pub local_port: u16,
    /// The address the peer reached us on (our own, or the redundancy
    /// group's service address while this member owns it); `[0; 4]` = ours.
    local_ip: [u8; 4],
    /// Which accepted connection this is.  A slot can close and be taken by
    /// the next client between two polls of a listener, which then sees
    /// `Established` both times: a listener keeps this number with its
    /// session and drops the session when it changed.  Without that the old
    /// TLS session answered the new client, whose handshake failed (medical
    /// e2e, 2026-12-22).
    pub accepted: u32,
    last_policy_generation: u32,
    remote_mac: [u8; 6],

    snd_iss: u32,  // our initial sequence number
    snd_una: u32,  // oldest unacknowledged sequence number
    snd_next: u32, // next seq number we will send
    rcv_next: u32, // next seq number we expect from remote

    // Receive ring buffer (head..tail)
    rx_buf: [u8; TCP_RX_CAP],
    rx_head: usize,
    rx_tail: usize,

    // Transmit buffer (flat prefix of UNACKNOWLEDGED data starting at
    // snd_una; drained only when the peer ACKs — see process_ack).  Before
    // the retransmission rework this buffer was discarded as soon as bytes
    // hit the wire, so a single lost segment silently truncated the stream.
    tx_buf: [u8; TCP_TX_CAP],
    tx_len: usize,  // bytes logically pending (unacked)
    tx_sent: usize, // of those, bytes already pushed to wire

    // Retransmission state (go-back-n).  rto_deadline == 0 means the timer
    // is not running; rto_ticks doubles on each timeout (capped) and resets
    // on any new ACK.
    rto_deadline: u64,
    rto_ticks: u64,
    rto_retries: u8,
    dup_acks: u8,
    // Half-open lifetime (2026-09-29, SVC — networking-02): opened_at for
    // oldest-first eviction, deadline + retry count for SYN-ACK retransmit.
    // Used again for the closing lifetime (`begin_close`, 2026-12-26).
    syn_opened_at: u64,
    syn_deadline: u64,
    synack_retries: u8,
    /// The peer's FIN arrived.
    peer_fin: bool,
    /// What closed it, sent again while closing: `F_FIN`, or `F_RST` (then
    /// everything the peer still sends is answered with a reset).
    close_with: u8,
    // Peer's advertised receive window (bytes; no window scaling is
    // negotiated) and the segment that last updated it (RFC 9293 SND.WL1 /
    // SND.WL2).  Bounds flush_tx (gap review networking-v01).
    snd_wnd: u32,
    snd_wl1: u32,
    snd_wl2: u32,

    // Set when rx_pop drains data — triggers a TCP window update ACK
    window_update_needed: bool,
    // Set when data is received — triggers a batched ACK in net::poll flush
    ack_needed: bool,
}

impl TcpConn {
    /// Still the open connection a listener accepted as number `accepted`?
    #[must_use]
    pub fn is_live(&self, accepted: u32) -> bool {
        self.state == TcpState::Established && self.accepted == accepted
    }

    pub const fn empty() -> Self {
        Self {
            state: TcpState::Closed,
            remote_ip: [0; 4],
            remote_port: 0,
            local_port: 0,
            local_ip: [0; 4],
            accepted: 0,
            last_policy_generation: 0,
            remote_mac: [0; 6],
            snd_iss: 0,
            snd_una: 0,
            snd_next: 0,
            rcv_next: 0,
            rx_buf: [0; TCP_RX_CAP],
            rx_head: 0,
            rx_tail: 0,
            tx_buf: [0; TCP_TX_CAP],
            tx_len: 0,
            tx_sent: 0,
            rto_deadline: 0,
            rto_ticks: 0,
            rto_retries: 0,
            dup_acks: 0,
            syn_opened_at: 0,
            syn_deadline: 0,
            synack_retries: 0,
            peer_fin: false,
            close_with: F_FIN,
            // Until the handshake reports the real window, behave as before
            // (bounded by the 4 KiB TX buffer).
            snd_wnd: TCP_TX_CAP as u32,
            snd_wl1: 0,
            snd_wl2: 0,
            window_update_needed: false,
            ack_needed: false,
        }
    }

    /// `*self = TcpConn::empty()` WITHOUT a temporary: `empty()` is a
    /// ~516 KiB value (the RX ring), and assigning it can build it on the
    /// caller's stack first.  The buffers are zeroed in place.  Destructured
    /// so a new field cannot be forgotten (a compile error instead).
    /// 2026-11-26, Plan D fix3 review m-3 (`TcpServer::reset_in_place`).
    fn reset_in_place(&mut self) {
        let TcpConn {
            state,
            remote_ip,
            remote_port,
            local_port,
            local_ip,
            accepted,
            last_policy_generation,
            remote_mac,
            snd_iss,
            snd_una,
            snd_next,
            rcv_next,
            rx_buf,
            rx_head,
            rx_tail,
            tx_buf,
            tx_len,
            tx_sent,
            rto_deadline,
            rto_ticks,
            rto_retries,
            dup_acks,
            syn_opened_at,
            syn_deadline,
            synack_retries,
            peer_fin,
            close_with,
            snd_wnd,
            snd_wl1,
            snd_wl2,
            window_update_needed,
            ack_needed,
        } = self;
        *state = TcpState::Closed;
        *remote_ip = [0; 4];
        *remote_port = 0;
        *local_port = 0;
        *local_ip = [0; 4];
        *accepted = 0;
        *last_policy_generation = 0;
        *remote_mac = [0; 6];
        *snd_iss = 0;
        *snd_una = 0;
        *snd_next = 0;
        *rcv_next = 0;
        rx_buf.fill(0);
        *rx_head = 0;
        *rx_tail = 0;
        tx_buf.fill(0);
        *tx_len = 0;
        *tx_sent = 0;
        *rto_deadline = 0;
        *rto_ticks = 0;
        *rto_retries = 0;
        *dup_acks = 0;
        *syn_opened_at = 0;
        *syn_deadline = 0;
        *synack_retries = 0;
        *peer_fin = false;
        *close_with = F_FIN;
        *snd_wnd = TCP_TX_WINDOW; // as in `empty()`
        *snd_wl1 = 0;
        *snd_wl2 = 0;
        *window_update_needed = false;
        *ack_needed = false;
    }

    pub fn is_alive(&self) -> bool {
        !matches!(self.state, TcpState::Closed | TcpState::Done)
    }

    // ── RX ring ──────────────────────────────────────────────────────────────

    /// Push data into the receive ring buffer.  Returns the number of bytes
    /// actually accepted (may be less than `data.len()` if the ring is full).
    fn rx_push(&mut self, data: &[u8]) -> usize {
        let free = self.rx_free();
        let to_push = data.len().min(free);
        if to_push == 0 {
            return 0;
        }
        let tail = self.rx_tail;
        // First chunk: from tail to end of buffer (or to_push, whichever is smaller)
        let first = (TCP_RX_CAP - tail).min(to_push);
        self.rx_buf[tail..tail + first].copy_from_slice(&data[..first]);
        // Second chunk: wrap around to start of buffer
        if first < to_push {
            let second = to_push - first;
            self.rx_buf[..second].copy_from_slice(&data[first..to_push]);
        }
        self.rx_tail = (tail + to_push) % TCP_RX_CAP;
        // Interaction log (2026-12-09, UCF LOG-007): payload bytes per
        // connection, counted where they enter the stream — a count, never
        // the bytes.
        crate::kernel::interaction_svc::net_bytes(
            crate::kernel::interaction_log::PROTO_TCP,
            self.remote_ip,
            self.remote_port,
            self.local_port,
            to_push,
            0,
        );
        to_push
    }

    /// Free space in the RX ring buffer (for TCP window advertisement).
    pub fn rx_free(&self) -> usize {
        if self.rx_tail >= self.rx_head {
            TCP_RX_CAP - 1 - (self.rx_tail - self.rx_head)
        } else {
            self.rx_head - self.rx_tail - 1
        }
    }

    pub fn rx_available(&self) -> usize {
        if self.rx_tail >= self.rx_head {
            self.rx_tail - self.rx_head
        } else {
            TCP_RX_CAP - self.rx_head + self.rx_tail
        }
    }

    pub fn rx_pop(&mut self, out: &mut [u8]) -> usize {
        let n = self.rx_available().min(out.len());
        if n == 0 {
            return 0;
        }
        let head = self.rx_head;
        // First chunk: from head to end of buffer (or n, whichever is smaller)
        let first = (TCP_RX_CAP - head).min(n);
        out[..first].copy_from_slice(&self.rx_buf[head..head + first]);
        // Second chunk: wrap around
        if first < n {
            let second = n - first;
            out[first..n].copy_from_slice(&self.rx_buf[..second]);
        }
        self.rx_head = (head + n) % TCP_RX_CAP;
        self.window_update_needed = true;
        n
    }

    // ── TX buffer ────────────────────────────────────────────────────────────

    /// Queue data for sending.  Returns number of bytes accepted.
    pub fn tx_push(&mut self, data: &[u8]) -> usize {
        let space = TCP_TX_CAP - self.tx_len;
        let n = data.len().min(space);
        self.tx_buf[self.tx_len..self.tx_len + n].copy_from_slice(&data[..n]);
        self.tx_len += n;
        // Interaction log (UCF LOG-007): see `rx_push`.
        crate::kernel::interaction_svc::net_bytes(
            crate::kernel::interaction_log::PROTO_TCP,
            self.remote_ip,
            self.remote_port,
            self.local_port,
            0,
            n,
        );
        n
    }

    fn tx_has_unsent(&self) -> bool {
        self.tx_sent < self.tx_len
    }

    pub fn tx_pending(&self) -> usize {
        self.tx_len
    }

    /// Request that the next `net::poll()` sends a window-update ACK to the
    /// remote peer.  Use this after draining RX data in a context where the
    /// automatic `rx_pop` flag isn't sufficient (e.g. after forwarding
    /// received data to an application that will be CPU-busy for a while).
    pub fn request_window_update(&mut self) {
        self.window_update_needed = true;
    }
}

// ── TCP server (listener) ─────────────────────────────────────────────────────

/// Number of source-IP buckets for SYN-rate tracking.
const SYN_TRACK_SLOTS: usize = 8;

/// Max simultaneous `SynRcvd` (half-open) connections from a single source IP.
const MAX_SYN_RCVD_PER_IP: u8 = 1;

/// Max established connections allowed from a single source IP.
pub const MAX_CONNS_PER_IP: u8 = 2;

/// Per-IP connection counter used to defend against SYN floods and connection
/// exhaustion attacks.
#[derive(Copy, Clone)]
struct IpConnEntry {
    ip: [u8; 4],
    syn_rcvd: u8,
    established: u8,
}

impl IpConnEntry {
    const fn zero() -> Self {
        Self {
            ip: [0; 4],
            syn_rcvd: 0,
            established: 0,
        }
    }
    fn is_empty(self) -> bool {
        self.syn_rcvd == 0 && self.established == 0
    }
}

pub struct TcpServer {
    pub listen_port: u16,
    pub conns: [TcpConn; MAX_TCP_CONNS],
    conn_counter: u32,
    ip_track: [IpConnEntry; SYN_TRACK_SLOTS],
}

impl TcpServer {
    pub const fn new(port: u16) -> Self {
        Self {
            listen_port: port,
            conns: [
                TcpConn::empty(),
                TcpConn::empty(),
                TcpConn::empty(),
                TcpConn::empty(),
            ],
            conn_counter: 0,
            ip_track: [IpConnEntry::zero(); SYN_TRACK_SLOTS],
        }
    }

    /// Re-initialise this listener for `port` IN PLACE — the same state as
    /// `TcpServer::new(port)` without building that ~2 MiB value on the
    /// stack.  2026-11-26 (Plan D fix3 review m-3): `sshd::rebuild_listener`
    /// assigned `TcpServer::new(port)` and carried a ~1.5 MiB frame, larger
    /// than the cert check-in's GUI-site stack floor, reachable from nested
    /// `service_pump` calls whenever the desired SSH port changed.
    pub fn reset_in_place(&mut self, port: u16) {
        self.listen_port = port;
        for conn in &mut self.conns {
            conn.reset_in_place();
        }
        self.conn_counter = 0;
        self.ip_track = [IpConnEntry::zero(); SYN_TRACK_SLOTS];
    }

    fn find_conn(&self, ip: [u8; 4], port: u16) -> Option<usize> {
        for i in 0..MAX_TCP_CONNS {
            let c = &self.conns[i];
            if c.is_alive() && c.remote_ip == ip && c.remote_port == port {
                return Some(i);
            }
        }
        None
    }

    fn free_slot(&self) -> Option<usize> {
        (0..MAX_TCP_CONNS).find(|&i| !self.conns[i].is_alive())
    }

    // ── Per-IP connection tracking ────────────────────────────────────────

    /// Returns the table index for `ip`, allocating or evicting as needed.
    fn ip_entry_idx(&mut self, ip: [u8; 4]) -> usize {
        // Find existing entry.
        for (i, e) in self.ip_track.iter().enumerate() {
            if e.ip == ip && !e.is_empty() {
                return i;
            }
        }
        // Allocate a free slot.
        for (i, e) in self.ip_track.iter().enumerate() {
            if e.is_empty() {
                self.ip_track[i] = IpConnEntry::zero();
                self.ip_track[i].ip = ip;
                return i;
            }
        }
        // Table full — LFU eviction.
        let mut min_idx = 0usize;
        let mut min_val = u16::MAX;
        for (i, e) in self.ip_track.iter().enumerate() {
            let v = u16::from(e.syn_rcvd) + u16::from(e.established);
            if v < min_val {
                min_val = v;
                min_idx = i;
            }
        }
        self.ip_track[min_idx] = IpConnEntry::zero();
        self.ip_track[min_idx].ip = ip;
        min_idx
    }

    fn ip_syn_rcvd_count(&self, ip: [u8; 4]) -> u8 {
        for e in &self.ip_track {
            if e.ip == ip && !e.is_empty() {
                return e.syn_rcvd;
            }
        }
        0
    }

    fn ip_established_count(&self, ip: [u8; 4]) -> u8 {
        for e in &self.ip_track {
            if e.ip == ip && !e.is_empty() {
                return e.established;
            }
        }
        0
    }

    pub fn ip_on_syn(&mut self, ip: [u8; 4]) -> bool {
        if self.ip_syn_rcvd_count(ip) >= MAX_SYN_RCVD_PER_IP {
            return false;
        }
        let idx = self.ip_entry_idx(ip);
        self.ip_track[idx].syn_rcvd = self.ip_track[idx].syn_rcvd.saturating_add(1);
        true
    }

    pub fn ip_on_established(&mut self, ip: [u8; 4]) {
        let idx = self.ip_entry_idx(ip);
        self.ip_track[idx].syn_rcvd = self.ip_track[idx].syn_rcvd.saturating_sub(1);
        self.ip_track[idx].established = self.ip_track[idx].established.saturating_add(1);
    }

    pub fn ip_on_close(&mut self, ip: [u8; 4]) {
        // Every way an established connection ends passes here, also a reset
        // of one that had been silent for long.
        note_medical_client(self.listen_port);
        for e in &mut self.ip_track {
            if e.ip == ip {
                if e.established > 0 {
                    e.established -= 1;
                }
                return;
            }
        }
    }

    pub fn ip_on_syn_abort(&mut self, ip: [u8; 4]) {
        for e in &mut self.ip_track {
            if e.ip == ip {
                if e.syn_rcvd > 0 {
                    e.syn_rcvd -= 1;
                }
                return;
            }
        }
    }
}

// ── Global network state ──────────────────────────────────────────────────────

pub(crate) struct NetState {
    device: NicDevice,
    our_mac: [u8; 6],
    /// Mirrors `cfg.addr`; kept as its own field because the TCP/ICMP hot
    /// paths read it on every frame.
    our_ip: [u8; 4],
    /// Installed IPv4 configuration (C-NET).  Written only by
    /// `set_ipv4_config`.
    cfg: Ipv4Config,
    cfg_src: ConfigSource,
    /// Neighbour cache: the pinned default gateway plus on-link peers.
    arp: net_route::ArpCache,
    /// Debounced PHY link state (`net_route::LinkMonitor`, 1 Hz samples).
    link: net_route::LinkMonitor,
    link_last_poll_ms: u64,
}

/// Pointer to heap-allocated `NetState`.  Avoids BSS which suffers from
/// QEMU TCG ROM-blob TLB aliasing (writes go to a shadow copy that later
/// reads may miss).
static mut NET: *mut NetState = core::ptr::null_mut();

// ── Deferred FIN log (set in hot path, drained by scheduler) ─────────────
// Stores the last port+state that received a FIN so the scheduler can
// call log_network() outside the packet processing loop.
static mut DEFERRED_FIN_PORT: u16 = 0;
static mut DEFERRED_FIN_STATE: u8 = 0;
static mut DEFERRED_FIN_PENDING: bool = false;

/// Drain a pending FIN event (port, state).  Returns `None` when there is
/// nothing to log.
pub fn drain_fin_event() -> Option<(u16, u8)> {
    // Safety: single-threaded net stack; DEFERRED_FIN_* are written by the poll path and drained by the console.
    unsafe {
        if !DEFERRED_FIN_PENDING {
            return None;
        }
        DEFERRED_FIN_PENDING = false;
        Some((DEFERRED_FIN_PORT, DEFERRED_FIN_STATE))
    }
}

// Re-usable frame buffers (single-threaded OS – no contention)
static mut RX_SCRATCH: [u8; ETH_MTU] = [0u8; ETH_MTU];

/// Maximum size of any TCP frame we emit (Ethernet + IPv4 + TCP header + MSS).
/// `send_tcp_segment` uses a STACK-LOCAL buffer of this size on every call.
/// Previously a `static mut TX_SCRATCH` shared across reentrant call paths
/// (e.g. `dns.rs::process_frame_pub` → `process_frame` → `send_tcp_segment`
/// while another segment was mid-build) which risked silent buffer aliasing.
const TX_FRAME_MAX: usize = ETH_HDR + IP_HDR + TCP_HDR + 1460;

// ── Public initialisation ────────────────────────────────────────────────────

// Return true when the NIC (virtio-net or GMAC1, per build) was found and
// the stack is ready.

fn net_state() -> Option<&'static mut NetState> {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            None
        } else {
            Some(&mut *ptr)
        }
    }
}

/// Milliseconds on the arch counter (monotonic, not wall-clock).  ARP
/// ageing and link polling need relative time only.
pub(crate) fn now_ms() -> u64 {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let t = crate::arch::aarch64::counter_value();
    (t / freq).saturating_mul(1000) + (t % freq).saturating_mul(1000) / freq
}

/// Historical name kept for its call sites (main.rs boot, dns.rs): sends an
/// ARP *request* for the configured default gateway so its MAC is cached
/// before the first outbound flow.  It is not an RFC 5227 announcement.
/// Until 2026-09 it `ARPed` QEMU `SLiRP`'s 10.0.2.2 unconditionally.
pub fn send_gratuitous_arp() {
    if let Some(g) = ipv4_config().gateway {
        let _ = resolve_mac(g);
    }
}

pub fn init(our_ip: [u8; 4]) -> bool {
    let Some(mut device) = nic::probe() else {
        return false;
    };
    let our_mac = device.mac;
    let initial_up = device.poll_link();
    let cfg = Ipv4Config {
        addr: our_ip,
        ..Ipv4Config::UNSET
    };
    // Safety: single-threaded one-time init before any network use; publishes the heap NetState with a volatile write.
    unsafe {
        let boxed = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(NetState {
            device,
            our_mac,
            our_ip,
            cfg,
            cfg_src: ConfigSource::None,
            arp: net_route::ArpCache::new(),
            link: net_route::LinkMonitor::new(initial_up),
            link_last_poll_ms: 0,
        }));
        core::ptr::write_volatile(core::ptr::addr_of_mut!(NET), boxed);
    }
    // Safety: same one-time init; the heap UDP mailbox is published with a volatile write before any poller can run.
    unsafe {
        if core::ptr::read_volatile(core::ptr::addr_of!(UDP_MAILBOX)).is_null() {
            let mb = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(
                crate::kernel::udp_mailbox::FrameMailbox::new(),
            ));
            core::ptr::write_volatile(core::ptr::addr_of_mut!(UDP_MAILBOX), mb.cast_const());
        }
    }
    true
}

pub fn is_up() -> bool {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    unsafe {
        // Use read_volatile to bypass any compiler caching
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        !ptr.is_null()
    }
}

pub fn our_ip() -> [u8; 4] {
    net_state().map_or([0; 4], |n| n.our_ip)
}

pub fn our_mac() -> [u8; 6] {
    net_state().map_or([0; 6], |n| n.our_mac)
}

/// Installed IPv4 configuration (C-NET).
pub fn ipv4_config() -> Ipv4Config {
    net_state().map_or(Ipv4Config::UNSET, |n| n.cfg)
}

pub fn ipv4_config_source() -> ConfigSource {
    net_state().map_or(ConfigSource::None, |n| n.cfg_src)
}

/// Install a new IPv4 configuration (DHCP bind/renew, static config, lease
/// relinquish).  Anything `net_route::validate` refuses is rejected; the only
/// exception is the explicit unconfigure `(Ipv4Config::UNSET, ConfigSource::None)`.
/// The neighbour cache follows the change: an address/netmask change clears
/// it, a gateway change moves the pin.
pub fn set_ipv4_config(cfg: Ipv4Config, src: ConfigSource) -> bool {
    let Some(net) = net_state() else {
        return false;
    };
    let unconfigure = src == ConfigSource::None && cfg == Ipv4Config::UNSET;
    if !unconfigure && net_route::validate(&cfg).is_err() {
        return false;
    }
    let now = now_ms();
    match net_route::arp_action_for_change(&net.cfg, &cfg) {
        net_route::ArpAction::Keep => {}
        net_route::ArpAction::FlushAll => net.arp.clear(),
        net_route::ArpAction::Repin { old, .. } => {
            if let Some(o) = old {
                net.arp.invalidate(o);
            }
        }
    }
    net.cfg = cfg;
    net.cfg_src = src;
    net.our_ip = cfg.addr;
    if let Some(g) = cfg.gateway {
        net.arp.pin(g, now);
    }
    logging::log_network(
        crate::arch::aarch64::counter_value(),
        "net",
        "ipv4-config",
        &net_route::describe(&cfg, src),
        logging::LogOutcome::Info,
        src.as_str(),
    );
    true
}

/// On-link destination, or the default gateway for off-link ones.  `None`
/// for broadcasts (no ARP) and when there is no route.
pub fn next_hop(dst: [u8; 4]) -> Option<[u8; 4]> {
    match net_route::next_hop(&ipv4_config(), dst) {
        NextHop::Direct(ip) | NextHop::Gateway(ip) => Some(ip),
        NextHop::Broadcast | NextHop::NoRoute => None,
    }
}

/// MAC of a next-hop address: cache hit, or an ARP request goes out (rate
/// limited by the cache) and `None` is returned.
pub fn resolve_mac(next_hop_ip: [u8; 4]) -> Option<[u8; 6]> {
    let net = net_state()?;
    match net.arp.lookup(next_hop_ip, now_ms()) {
        ArpLookup::Hit(mac) => Some(mac),
        ArpLookup::SendRequest => {
            send_arp_request(net, next_hop_ip);
            None
        }
        ArpLookup::Pending | ArpLookup::Failed => None,
    }
}

/// Resolve the next-hop MAC for `dst`, pumping the stack until ARP answers,
/// the cache declares the hop failed, or `timeout_ms` passes.  Used by the
/// blocking UDP clients (DNS, NTP, DHCP renew, ping).
pub fn resolve_dst_mac_blocking(dst: [u8; 4], timeout_ms: u64) -> Option<[u8; 6]> {
    let hop = next_hop(dst)?;
    let start = now_ms();
    // A waiting caller gets fresh probes even when an earlier lookup
    // gave up (`ArpCache::retry_failed`).
    if let Some(n) = net_state() {
        n.arp.retry_failed(hop);
    }
    loop {
        if let Some(mac) = resolve_mac(hop) {
            return Some(mac);
        }
        let failed = net_state().is_none_or(|n| n.arp.state_of(hop) == net_route::ArpState::Failed);
        if failed || now_ms().saturating_sub(start) >= timeout_ms {
            return None;
        }
        poll();
        core::hint::spin_loop();
    }
}

/// Side-effect-free cache read.
pub fn cached_mac(ip: [u8; 4]) -> Option<[u8; 6]> {
    let net = net_state()?;
    net.arp.peek(ip, now_ms())
}

/// Compat wrapper (pre-2026-09 API): resolved MAC of the configured default
/// gateway.  Never triggers ARP.  New code: `resolve_dst_mac_blocking`.
pub fn gw_mac() -> Option<[u8; 6]> {
    cached_mac(ipv4_config().gateway?)
}

/// Re-resolve the pinned gateway (DHCP renew, link up): a solicited reply
/// may install a NEW router MAC (router replaced mid-lease — networking-03);
/// unsolicited changes stay rejected.
pub fn refresh_gateway_arp() {
    let Some(net) = net_state() else {
        return;
    };
    let Some(g) = net.cfg.gateway else {
        return;
    };
    if net.arp.begin_refresh(g, now_ms()) {
        send_arp_request(net, g);
    } else {
        let _ = resolve_mac(g);
    }
}

// ── RFC 5227 address conflict detection ─────────────────────────────────────
//
// Probe before using an address (DHCP bind, static apply) and watch for
// another host claiming it afterwards.  Timings are shortened from RFC 5227
// §1.1 (PROBE_NUM 3, PROBE_MIN/MAX 1-2 s, ANNOUNCE_WAIT 2 s ≈ 7 s) to two
// probes 250 ms apart plus a 500 ms listen (≈1 s): boot and `net config`
// are operator-visible stalls, and a managed clinical LAN answers ARP in
// microseconds.  Deviation documented in HANDBOOK §7.6.
// https://www.rfc-editor.org/rfc/rfc5227
const DAD_PROBES: u32 = 2;
const DAD_PROBE_INTERVAL_MS: u64 = 250;
const DAD_LISTEN_MS: u64 = 500;
/// RFC 5227 §2.4(b): defend our address at most once per interval.
const DEFEND_INTERVAL_MS: u64 = 10_000;

static mut DAD_WATCH: [u8; 4] = [0; 4];
static DAD_CONFLICT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static ADDR_CONFLICTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static mut LAST_DEFEND_MS: u64 = 0;

/// Probe `ip` (ARP requests with sender IP 0.0.0.0).  True when another
/// host answered or is probing for the same address.  Without a link nobody
/// can answer: no probe, no wait (2026-12-27; the address is announced when
/// the link comes up, `netcfg::poll`).
pub fn probe_address_conflict(ip: [u8; 4]) -> bool {
    use core::sync::atomic::Ordering;
    if net_state().is_none() || ip == [0; 4] || !link_is_up() {
        return false;
    }
    // Safety: single-threaded ARP probe path; DAD_WATCH is armed here and cleared after the loop.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(DAD_WATCH), ip) };
    DAD_CONFLICT.store(false, Ordering::Release);
    for i in 0..DAD_PROBES {
        if let Some(net) = net_state() {
            let probe = net_route::build_arp_frame(
                net_route::ARP_OP_REQUEST,
                [0xff; 6],
                net.our_mac,
                [0; 4],
                [0; 6],
                ip,
            );
            net.device.send_frame(&probe);
        }
        let wait = if i + 1 == DAD_PROBES {
            DAD_LISTEN_MS
        } else {
            DAD_PROBE_INTERVAL_MS
        };
        let start = now_ms();
        while now_ms().saturating_sub(start) < wait && !DAD_CONFLICT.load(Ordering::Acquire) {
            poll();
            core::hint::spin_loop();
        }
        if DAD_CONFLICT.load(Ordering::Acquire) {
            break;
        }
    }
    // Safety: same DAD probe statics; clearing the watch after the probe.
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(DAD_WATCH), [0; 4]) };
    let conflict = DAD_CONFLICT.load(Ordering::Acquire);
    let line = alloc::format!(
        "nexusai: arp probe {}: {}",
        net_route::format_ipv4(ip),
        if conflict {
            "in use by another host (RFC 5227)"
        } else {
            "no conflict"
        }
    );
    crate::kernel::cli::emit_background_line(&line);
    if conflict {
        logging::log_network(
            crate::arch::aarch64::counter_value(),
            "arp",
            "address-conflict",
            &net_route::format_ipv4(ip),
            logging::LogOutcome::Denied,
            "probe-answered",
        );
    }
    conflict
}

fn send_announcement_frame(net: &mut NetState) {
    if net.our_ip == [0; 4] {
        return;
    }
    let pkt = net_route::build_arp_frame(
        net_route::ARP_OP_REQUEST,
        [0xff; 6],
        net.our_mac,
        net.our_ip,
        [0; 6],
        net.our_ip,
    );
    net.device.send_frame(&pkt);
}

/// RFC 5227 §2.3 announcement (sender IP = target IP = ours): refreshes
/// every neighbour's cache after bind / static apply / link up.
pub fn send_arp_announcement() {
    if let Some(net) = net_state() {
        send_announcement_frame(net);
    }
}

/// Times another host was seen claiming our configured address (`net status`).
pub fn address_conflicts() -> u32 {
    ADDR_CONFLICTS.load(core::sync::atomic::Ordering::Relaxed)
}

const LINK_POLL_INTERVAL_MS: u64 = 1_000;

/// Sample the NIC link once per `LINK_POLL_INTERVAL_MS` and report debounced
/// transitions.  Down: neighbour cache flushed (pinned gateway re-resolves
/// on the next frame).  Called from `netcfg::poll`, which drives DHCP.
pub fn link_poll() -> Option<net_route::LinkEvent> {
    let net = net_state()?;
    let now = now_ms();
    if now.saturating_sub(net.link_last_poll_ms) < LINK_POLL_INTERVAL_MS {
        return None;
    }
    net.link_last_poll_ms = now;
    let up = net.device.poll_link();
    let ev = net.link.sample(up)?;
    match ev {
        net_route::LinkEvent::WentDown => {
            net.arp.flush();
            logging::log_network(
                crate::arch::aarch64::counter_value(),
                "net",
                "link-down",
                "eth",
                logging::LogOutcome::Failure,
                "phy-link-lost",
            );
        }
        net_route::LinkEvent::CameUp => logging::log_network(
            crate::arch::aarch64::counter_value(),
            "net",
            "link-up",
            "eth",
            logging::LogOutcome::Info,
            "phy-link-up",
        ),
    }
    Some(ev)
}

/// Boot only, before the first `link_poll`: wait up to `ms` for a link and
/// start the link monitor from what was found (no event).  For a fixed
/// address, whose conflict probe needs the wire; DHCP does not wait
/// (`netcfg::boot_bring_up`).
pub fn boot_wait_link(ms: u64) -> bool {
    let t0 = now_ms();
    loop {
        let Some(net) = net_state() else {
            return false;
        };
        if net.link.is_up() {
            return true;
        }
        if net.device.poll_link() {
            net.link = net_route::LinkMonitor::new(true);
            return true;
        }
        let t = now_ms();
        if t.saturating_sub(t0) >= ms {
            return false;
        }
        while now_ms() == t {
            core::hint::spin_loop();
        }
    }
}

pub fn link_is_up() -> bool {
    net_state().is_some_and(|n| n.link.is_up())
}

/// `net arp` listing: one line per non-empty neighbour entry.
pub fn arp_describe() -> alloc::vec::Vec<alloc::string::String> {
    let Some(net) = net_state() else {
        return alloc::vec::Vec::new();
    };
    let now = now_ms();
    net.arp
        .entries()
        .iter()
        .filter(|e| e.state != net_route::ArpState::Empty)
        .map(|e| net_route::describe_arp(e, now))
        .collect()
}

/// `net arp flush`: forget neighbours; the pinned gateway re-resolves.
pub fn arp_flush() {
    if let Some(net) = net_state() {
        net.arp.flush();
    }
    logging::log_security(
        crate::arch::aarch64::counter_value(),
        "net",
        "arp-flush",
        "operator",
        logging::LogOutcome::Info,
        "cli",
    );
}

// ── Main poll loop ────────────────────────────────────────────────────────────

// Drain a bounded number of RX frames, drive TCP state machines, flush
// pending TX data.
// Call this from the SSH daemon's `poll()`.

/// Heap-allocated server pointer array (avoids BSS TLB aliasing).
///
/// Sized 12 for the current listener set (sshd, grpc, https, camstream,
/// mllpd = 5 in use) with headroom for planned services.  Headroom matters
/// for availability, not convenience: `register_server` now returns false
/// and logs loudly when the table is full (2026-09-29, networking-24; an
/// unregistered security-relevant listener is a monitoring/availability gap
/// under SOC2 CC7.1 and IEC 62443-4-2 CR 7.1); keep this ≥ 2× the number of
/// registered servers.
const MAX_SERVERS: usize = 12;
const MAX_RX_FRAMES_PER_POLL: usize = 64;
static mut SERVERS: *mut [*mut TcpServer; MAX_SERVERS] = core::ptr::null_mut();

/// UDP reply mailbox (2026-09-29, SVC).  Heap-allocated once in `init()`
/// (BSS TLB-aliasing note above) before any core can arm a slot.
static mut UDP_MAILBOX: *const crate::kernel::udp_mailbox::FrameMailbox = core::ptr::null();

fn udp_mailbox() -> Option<&'static crate::kernel::udp_mailbox::FrameMailbox> {
    // Safety: UDP_MAILBOX is published once at init (volatile read); read-only access from the cooperative net stack.
    unsafe {
        let p = core::ptr::read_volatile(core::ptr::addr_of!(UDP_MAILBOX));
        if p.is_null() {
            None
        } else {
            Some(&*p)
        }
    }
}

pub fn udp_mailbox_arm(port: u16) -> bool {
    udp_mailbox().is_some_and(|m| m.arm(port))
}

pub fn udp_mailbox_take(port: u16, out: &mut [u8]) -> Option<usize> {
    udp_mailbox()?.take(port, out)
}

pub fn udp_mailbox_disarm(port: u16) {
    if let Some(m) = udp_mailbox() {
        m.disarm(port);
    }
}

pub fn udp_mailbox_dropped() -> u32 {
    udp_mailbox().map_or(0, super::udp_mailbox::FrameMailbox::dropped)
}

/// Single-drainer guard for [`poll`] (2026-09-29, SVC / core-kernel-v02).
/// A nested call — a client wait loop reached from inside a pump step while
/// an outer poll is still on the stack, or another core — returns at once
/// instead of recursing into the frame handlers or racing the descriptor
/// ring.
static NET_POLL_ACTIVE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

static SYN_RCVD_EVICTIONS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SYN_RCVD_EXPIRED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SYNACK_RETRANSMITS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static SYN_RCVD_BAD_ACKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// (evicted-for-new-SYN, expired, SYN-ACK retransmits, rejected ACKs)
pub fn syn_rcvd_stats() -> (u32, u32, u32, u32) {
    use core::sync::atomic::Ordering::Relaxed;
    (
        SYN_RCVD_EVICTIONS.load(Relaxed),
        SYN_RCVD_EXPIRED.load(Relaxed),
        SYNACK_RETRANSMITS.load(Relaxed),
        SYN_RCVD_BAD_ACKS.load(Relaxed),
    )
}

/// The connection that has been in `state` (half-open or closing) longest.
fn oldest_in_state(server: &TcpServer, state: TcpState) -> Option<usize> {
    let mut slots = [(false, 0u64); MAX_TCP_CONNS];
    for (i, c) in server.conns.iter().enumerate() {
        slots[i] = (c.state == state, c.syn_opened_at);
    }
    crate::kernel::tcp_timers::pick_half_open_victim(&slots, crate::arch::aarch64::counter_value())
}
static NET_POLL_REENTRY_SKIPS: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

pub fn poll_reentry_skips() -> u32 {
    NET_POLL_REENTRY_SKIPS.load(core::sync::atomic::Ordering::Relaxed)
}

fn ensure_servers() -> &'static mut [*mut TcpServer; MAX_SERVERS] {
    // Safety: single-threaded net stack; the server table is heap-allocated once (BSS TLB-aliasing note) and only mutated from poll/CLI paths.
    unsafe {
        if SERVERS.is_null() {
            SERVERS = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(
                [core::ptr::null_mut(); MAX_SERVERS],
            ));
        }
        &mut *SERVERS
    }
}

pub fn register_server(server: *mut TcpServer) -> bool {
    let servers = ensure_servers();
    for item in servers.iter_mut().take(MAX_SERVERS) {
        if (*item).is_null() || (*item) == server {
            (*item) = server;
            return true;
        }
    }
    // Safety: server is a live heap TcpServer registered via register_server.
    let port = unsafe { (*server).listen_port };
    crate::drivers::uart::Uart::new().write_line(&alloc::format!(
        "net: server table full ({MAX_SERVERS} slots) - listener port {port} NOT registered"
    ));
    logging::log_network(
        crate::arch::aarch64::counter_value(),
        "net",
        "register-server-failed",
        &alloc::format!("port={port}"),
        logging::LogOutcome::Failure,
        "server-table-full",
    );
    false
}

pub fn poll() {
    use core::sync::atomic::Ordering;
    if NET_POLL_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        NET_POLL_REENTRY_SKIPS.fetch_add(1, Ordering::Relaxed);
        return;
    }
    poll_inner();
    NET_POLL_ACTIVE.store(false, Ordering::Release);
}

fn poll_inner() {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return;
        }
        &mut *ptr
    };
    group_reset_pass(net);
    let firewall_generation = firewall::rule_generation();
    let syn_freq = crate::arch::aarch64::counter_frequency_hz().max(1);

    for _ in 0..MAX_RX_FRAMES_PER_POLL {
        // Safety: RX_SCRATCH is the single-threaded poll loop's receive scratch; the driver fills it synchronously before returning len.
        let Some(len) = net.device.recv_frame(unsafe { &mut RX_SCRATCH }) else {
            break;
        };
        // Safety: same RX_SCRATCH contract; len comes from the driver's fill.
        let frame = unsafe { &RX_SCRATCH[..len] };
        process_frame(net, frame);
    }

    // Flush any pending TX for each established connection on ALL servers
    // and send window update ACKs when the application has drained RX data.
    // Safety: single-threaded net stack; the server table is heap-allocated once (BSS TLB-aliasing note) and only mutated from poll/CLI paths.
    unsafe {
        let srvs = ensure_servers();
        for item in srvs.iter().take(MAX_SERVERS) {
            let server_ptr = *item;
            if !server_ptr.is_null() {
                let server = &mut *server_ptr;
                for idx in 0..MAX_TCP_CONNS {
                    if server.conns[idx].state == TcpState::SynRcvd {
                        let now = crate::arch::aarch64::counter_value();
                        match crate::kernel::tcp_timers::syn_rcvd_step(
                            now,
                            server.conns[idx].syn_deadline,
                            server.conns[idx].synack_retries,
                            syn_freq,
                        ) {
                            crate::kernel::tcp_timers::SynRcvdAction::Wait => {}
                            crate::kernel::tcp_timers::SynRcvdAction::RetransmitSynAck {
                                next_deadline,
                            } => {
                                let c = &mut server.conns[idx];
                                let (snd, rcv) = (c.snd_iss, c.rcv_next);
                                let _ = send_tcp_segment(net, c, snd, rcv, F_SYN | F_ACK, &[]);
                                c.synack_retries = c.synack_retries.saturating_add(1);
                                c.syn_deadline = next_deadline;
                                SYNACK_RETRANSMITS
                                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                            }
                            crate::kernel::tcp_timers::SynRcvdAction::Evict => {
                                let port = server.listen_port;
                                evict_server_connection(server, idx);
                                let n = SYN_RCVD_EXPIRED
                                    .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                                // Rate-limited: a flood must not become a log flood.
                                if n.is_multiple_of(64) {
                                    logging::log_network(
                                        now,
                                        "tcp",
                                        "syn-rcvd-expired",
                                        &alloc::format!("port={} total={}", port, n + 1),
                                        logging::LogOutcome::Info,
                                        "half-open-reaped",
                                    );
                                }
                            }
                        }
                        continue;
                    }
                    if server.conns[idx].is_alive()
                        && server.conns[idx].last_policy_generation != firewall_generation
                    {
                        let action =
                            firewall_action_for_server_conn(net.our_ip, &server.conns[idx]);
                        if action == firewall::Action::Allow {
                            server.conns[idx].last_policy_generation = firewall_generation;
                        } else {
                            logging::log_network(
                                crate::arch::aarch64::counter_value(),
                                "firewall",
                                "tcp-session-evicted",
                                "live-policy-update",
                                logging::LogOutcome::Denied,
                                match action {
                                    firewall::Action::Reject => "rule-reject",
                                    _ => "rule-drop",
                                },
                            );
                            evict_server_connection(server, idx);
                            continue;
                        }
                    }

                    if server.conns[idx].state == TcpState::FinSent {
                        poll_closing(net, server, idx, syn_freq);
                    }

                    if server.conns[idx].tx_has_unsent() {
                        flush_tx(net, &mut server.conns[idx]);
                    }
                    // Retransmission timer: resend from snd_una on timeout;
                    // abort the connection after TCP_MAX_RETRIES.
                    if server.conns[idx].state == TcpState::Established
                        && rto_poll(net, &mut server.conns[idx])
                    {
                        let ip = server.conns[idx].remote_ip;
                        logging::log_network(
                            crate::arch::aarch64::counter_value(),
                            "tcp",
                            "rto-abort",
                            &alloc::format!(
                                "port={} idx={} retries={}",
                                server.listen_port,
                                idx,
                                TCP_MAX_RETRIES,
                            ),
                            logging::LogOutcome::Info,
                            "peer-unresponsive",
                        );
                        server.ip_on_close(ip);
                        server.conns[idx].state = TcpState::Done;
                        continue;
                    }
                    // Send batched data ACK (covers all segments processed in this poll).
                    // CRITICAL: only clear flags AFTER successful send — if the TX
                    // queue is full, send_tcp_segment drops silently and clearing
                    // the flag would permanently lose the ACK/window-update,
                    // causing the remote to think window=0 forever (TCP deadlock).
                    if server.conns[idx].ack_needed
                        && matches!(
                            server.conns[idx].state,
                            TcpState::Established | TcpState::FinSent
                        )
                    {
                        let snd = server.conns[idx].snd_next;
                        let rcv = server.conns[idx].rcv_next;
                        if send_tcp_segment(net, &server.conns[idx], snd, rcv, F_ACK, &[]) {
                            server.conns[idx].ack_needed = false;
                            // Also clear window_update_needed since this ACK includes the window
                            server.conns[idx].window_update_needed = false;
                        }
                    }
                    // Send window update ACK so sender unblocks after we drain RX
                    if server.conns[idx].window_update_needed
                        && server.conns[idx].state == TcpState::Established
                    {
                        let snd = server.conns[idx].snd_next;
                        let rcv = server.conns[idx].rcv_next;
                        if send_tcp_segment(net, &server.conns[idx], snd, rcv, F_ACK, &[]) {
                            server.conns[idx].window_update_needed = false;
                        }
                    }
                }
            }
        }
    }

    // Drive outbound (client) connection state machines
    poll_clients();
}

fn firewall_action_for_server_conn(our_ip: [u8; 4], conn: &TcpConn) -> firewall::Action {
    firewall_action(our_ip, conn.remote_ip, conn.remote_port, conn.local_port)
}

fn firewall_action(
    our_ip: [u8; 4],
    remote_ip: [u8; 4],
    remote_port: u16,
    local_port: u16,
) -> firewall::Action {
    if !firewall::is_filtering() {
        return firewall::Action::Allow;
    }

    firewall::evaluate(&firewall::Packet {
        src_ip: u32::from_be_bytes(remote_ip),
        dst_ip: u32::from_be_bytes(our_ip),
        protocol: IPPROTO_TCP,
        src_port: remote_port,
        dst_port: local_port,
    })
}

fn evict_server_connection(server: &mut TcpServer, idx: usize) {
    let ip = server.conns[idx].remote_ip;
    match server.conns[idx].state {
        TcpState::SynRcvd => server.ip_on_syn_abort(ip),
        // `FinSent` left the per-address count in `begin_close`.
        TcpState::Established | TcpState::CloseWait => server.ip_on_close(ip),
        _ => {}
    }
    server.conns[idx].state = TcpState::Done;
}

// ── Frame processing ──────────────────────────────────────────────────────────

fn process_frame(net: &mut NetState, frame: &[u8]) {
    if frame.len() < ETH_HDR {
        return;
    }
    // Prefetch IP header area (byte 14+) to hide memory latency
    // while we decode the Ethernet header.
    if frame.len() >= ETH_HDR + 64 {
        crate::kernel::cpufeatures::prefetch_read(frame[ETH_HDR..].as_ptr() as usize);
    }
    let et = u16::from_be_bytes([frame[12], frame[13]]);
    let smac = [frame[6], frame[7], frame[8], frame[9], frame[10], frame[11]];
    match et {
        ET_ARP => handle_arp(net, frame, smac),
        ET_IPV4 => handle_ipv4(net, frame, smac),
        _ => {}
    }
}

// ── ARP ───────────────────────────────────────────────────────────────────────

fn handle_arp(net: &mut NetState, frame: &[u8], _src_mac: [u8; 6]) {
    if frame.len() < ETH_HDR + ARP_BODY {
        return;
    }
    let arp = &frame[ETH_HDR..];
    // Only Ethernet/IPv4 ARP
    if arp[0..2] != [0, 1] || arp[2..4] != [8, 0] {
        return;
    }
    let op = u16::from_be_bytes([arp[6], arp[7]]);
    let sender_mac = [arp[8], arp[9], arp[10], arp[11], arp[12], arp[13]];
    let sender_ip = [arp[14], arp[15], arp[16], arp[17]];
    let target_ip = [arp[24], arp[25], arp[26], arp[27]];

    // RFC 5227: a probe of ours is running and someone claims the address.
    // Safety: single-threaded ARP path; DAD_WATCH was armed by probe_address_conflict.
    let watch = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(DAD_WATCH)) };
    if net_route::arp_claims_address(watch, net.our_mac, op, sender_ip, sender_mac, target_ip) {
        DAD_CONFLICT.store(true, core::sync::atomic::Ordering::Release);
    }
    // RFC 5227 §2.4: another host is using OUR configured address — log,
    // count, and defend (one announcement per DEFEND_INTERVAL_MS).
    if net.our_ip != [0; 4] && sender_ip == net.our_ip && sender_mac != net.our_mac {
        ADDR_CONFLICTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        logging::log_network(
            crate::arch::aarch64::counter_value(),
            "arp",
            "address-conflict",
            &net_route::format_mac(sender_mac),
            logging::LogOutcome::Denied,
            "another-host-claims-our-ip",
        );
        let now = now_ms();
        // Safety: single-threaded ARP path; LAST_DEFEND_MS rate-limits defend announcements.
        let last = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(LAST_DEFEND_MS)) };
        if last == 0 || now.saturating_sub(last) >= DEFEND_INTERVAL_MS {
            // Safety: single-threaded ARP path; LAST_DEFEND_MS rate-limits defend announcements.
            unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(LAST_DEFEND_MS), now) };
            send_announcement_frame(net);
        }
    }

    // Neighbour-cache update (RFC 826 merge rule, restricted to addresses we
    // asked about — see net_route::ArpCache::on_arp_frame).  Only a REPLY to
    // our address, unicast to our MAC, counts as solicited: requests and
    // gratuitous ARP may confirm a binding but never create or change one
    // (review 2026-09-29: a blind gratuitous-ARP flood raced the gateway
    // refresh and could win the pin).
    if op == net_route::ARP_OP_REQUEST || op == net_route::ARP_OP_REPLY {
        let eth_dst = [frame[0], frame[1], frame[2], frame[3], frame[4], frame[5]];
        let solicited = op == net_route::ARP_OP_REPLY
            && net.our_ip != [0; 4]
            && target_ip == net.our_ip
            && eth_dst == net.our_mac;
        match net
            .arp
            .on_arp_frame(sender_ip, sender_mac, solicited, now_ms())
        {
            ArpUpdate::RejectedMacChange => logging::log_network(
                crate::arch::aarch64::counter_value(),
                "arp",
                "mac-update-rejected",
                &alloc::format!(
                    "ip={} incoming={}",
                    net_route::format_ipv4(sender_ip),
                    net_route::format_mac(sender_mac)
                ),
                logging::LogOutcome::Denied,
                "arp-entry-locked",
            ),
            ArpUpdate::CandidateHeld => logging::log_network(
                crate::arch::aarch64::counter_value(),
                "arp",
                "mac-change-candidate",
                &alloc::format!(
                    "ip={} candidate={}",
                    net_route::format_ipv4(sender_ip),
                    net_route::format_mac(sender_mac)
                ),
                logging::LogOutcome::Info,
                "held-until-refresh-window-closes",
            ),
            _ => {}
        }
    }
    // Answer requests for our address — never while unconfigured (a DAD
    // probe for 0.0.0.0 must not get an answer from us).
    if op == net_route::ARP_OP_REQUEST && net.our_ip != [0; 4] && target_ip == net.our_ip {
        crate::kernel::logging::log_network(
            crate::arch::aarch64::counter_value(),
            "arp",
            "request",
            "reply-sent",
            crate::kernel::logging::LogOutcome::Info,
            "ok",
        );
        send_arp_reply(net, sender_mac, sender_ip);
    }
    if op == net_route::ARP_OP_REQUEST && service_ip() == Some(target_ip) {
        send_arp_reply_as(net, sender_mac, sender_ip, target_ip);
    }
}

fn send_arp_request(net: &mut NetState, target_ip: [u8; 4]) {
    let pkt = net_route::build_arp_frame(
        net_route::ARP_OP_REQUEST,
        [0xff; 6],
        net.our_mac,
        net.our_ip,
        [0; 6],
        target_ip,
    );
    net.device.send_frame(&pkt);
}

fn send_arp_reply(net: &mut NetState, dst_mac: [u8; 6], dst_ip: [u8; 4]) {
    let ours = net.our_ip;
    send_arp_reply_as(net, dst_mac, dst_ip, ours);
}

fn send_arp_reply_as(net: &mut NetState, dst_mac: [u8; 6], dst_ip: [u8; 4], as_ip: [u8; 4]) {
    let pkt = net_route::build_arp_frame(
        net_route::ARP_OP_REPLY,
        dst_mac,
        net.our_mac,
        as_ip,
        dst_mac,
        dst_ip,
    );
    net.device.send_frame(&pkt);
}

// ── Redundancy group service address (2026-12-09) ──────────────────────────
//
// A second IPv4 address that only the member owning the group's outputs
// answers on: ARP, ICMP echo and TCP to it.  Moving it is an RFC 5227
// announcement from the new owner (gratuitous ARP), which every neighbour
// takes as the new binding.  NOTE: our own ARP cache deliberately refuses
// unsolicited MAC changes (2026-09-29), so a NexusAI CLIENT of the service
// address learns the move only when its entry is refreshed; other hosts
// follow the announcement at once.

static SERVICE_IP: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static GROUP_SYN_REFUSED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Connections reset because this member stopped owning the group outputs.
static GROUP_CONN_RESET: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// Set by `group_reset_connections`, honoured at the top of the next poll:
/// the group pump can run inside a poll (the net stack is not re-entrant),
/// so it never walks the connection tables itself.
static GROUP_RESET_PENDING: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

fn service_ip() -> Option<[u8; 4]> {
    match SERVICE_IP.load(core::sync::atomic::Ordering::Acquire) {
        0 => None,
        v => Some(v.to_be_bytes()),
    }
}

/// Answer on `addr` from now on (`None`: stop).  Taking it announces it.
pub fn set_service_ip(addr: Option<[u8; 4]>) {
    let v = addr.map_or(0, u32::from_be_bytes);
    SERVICE_IP.store(v, core::sync::atomic::Ordering::Release);
    if let (Some(a), Some(net)) = (addr, net_state()) {
        let pkt = net_route::build_arp_frame(
            net_route::ARP_OP_REQUEST,
            [0xff; 6],
            net.our_mac,
            a,
            [0; 6],
            a,
        );
        net.device.send_frame(&pkt);
    }
}

/// Connections reset because this member stopped owning the group outputs.
pub fn group_conn_reset() -> u32 {
    GROUP_CONN_RESET.load(core::sync::atomic::Ordering::Relaxed)
}

/// Redundancy group (2026-12-09, security review of the release path): the
/// member that lets the outputs go must not keep serving sessions opened
/// while it owned them, or two members serve the same clients until those
/// sessions end by themselves (split brain on HL7 / DICOM).  The next poll
/// sends a RST on every open connection that `group_refuses` now covers
/// and frees its slot; the data path below refuses any segment that
/// arrives on one in between.
pub fn group_reset_connections() {
    GROUP_RESET_PENDING.store(true, core::sync::atomic::Ordering::Release);
}

fn group_reset_conn(net: &mut NetState, server: &mut TcpServer, idx: usize) {
    let c = &server.conns[idx];
    let (snd, rcv) = (c.snd_next, c.rcv_next);
    send_tcp_segment(net, c, snd, rcv, F_RST | F_ACK, &[]);
    evict_server_connection(server, idx);
    GROUP_CONN_RESET.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

fn group_reset_pass(net: &mut NetState) {
    if !GROUP_RESET_PENDING.swap(false, core::sync::atomic::Ordering::AcqRel) {
        return;
    }
    // Safety: single-threaded net stack, inside poll (NET_POLL_ACTIVE held).
    let srvs = ensure_servers();
    for item in srvs.iter().take(MAX_SERVERS) {
        if item.is_null() {
            continue;
        }
        // Safety: registered servers live for the kernel's lifetime.
        let server = unsafe { &mut **item };
        for idx in 0..server.conns.len() {
            let c = &server.conns[idx];
            let open = matches!(
                c.state,
                TcpState::SynRcvd | TcpState::Established | TcpState::CloseWait | TcpState::FinSent
            );
            if open && group_refuses(c.local_port, conn_src_ip(net, c)) {
                group_reset_conn(net, server, idx);
            }
        }
    }
}

/// SYNs dropped because this member does not own the group outputs.
pub fn group_syn_refused() -> u32 {
    GROUP_SYN_REFUSED.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "redundancy-group")]
fn group_refuses(port: u16, dst_ip: [u8; 4]) -> bool {
    crate::kernel::group_svc::refuses_connection(port, dst_ip)
}

#[cfg(not(feature = "redundancy-group"))]
fn group_refuses(_port: u16, _dst_ip: [u8; 4]) -> bool {
    false
}

fn conn_src_ip(net: &NetState, conn: &TcpConn) -> [u8; 4] {
    if conn.local_ip == [0; 4] {
        net.our_ip
    } else {
        conn.local_ip
    }
}

// ── IPv4 fragment reassembly ──────────────────────────────────────────────────
//
// QEMU slirp fragments UDP datagrams that exceed the virtio-net MTU (~1500).
// We keep a single reassembly slot — sufficient for the camstream UDP path
// which receives one datagram at a time.

/// Max reassembled UDP payload (64 KB, the IPv4 max).
const REASM_MAX: usize = 65536;

struct IpReassembly {
    buf: [u8; REASM_MAX],
    total_received: usize,
    /// Expected total length (set when the last fragment arrives — MF=0).
    expected_len: usize,
    ident: u16,
    src_ip: [u8; 4],
    protocol: u8,
    active: bool,
    /// Bitmap: bit N = 1 means we have 8-byte block N.  Supports up to
    /// 8192 blocks × 8 = 65536 bytes.
    received_bitmap: [u64; 128], // 8192 bits
}

impl IpReassembly {
    const fn new() -> Self {
        Self {
            buf: [0u8; REASM_MAX],
            total_received: 0,
            expected_len: 0,
            ident: 0,
            src_ip: [0; 4],
            protocol: 0,
            active: false,
            received_bitmap: [0u64; 128],
        }
    }

    fn reset(&mut self) {
        self.active = false;
        self.total_received = 0;
        self.expected_len = 0;
        self.ident = 0;
        self.received_bitmap = [0u64; 128];
    }

    fn mark_block(&mut self, block: usize) {
        if block < 8192 {
            self.received_bitmap[block / 64] |= 1u64 << (block % 64);
        }
    }

    fn has_block(&self, block: usize) -> bool {
        if block >= 8192 {
            return false;
        }
        (self.received_bitmap[block / 64] >> (block % 64)) & 1 != 0
    }

    fn is_complete(&self) -> bool {
        if self.expected_len == 0 {
            return false;
        }
        // Check all 8-byte blocks up to expected_len are present
        let num_blocks = self.expected_len.div_ceil(8);
        for b in 0..num_blocks {
            if !self.has_block(b) {
                return false;
            }
        }
        true
    }
}

/// Heap-allocated reassembly slot (avoids BSS TLB aliasing).
static mut IP_REASM: *mut IpReassembly = core::ptr::null_mut();

fn ensure_reasm() -> &'static mut IpReassembly {
    // Safety: single-threaded net stack; IP_REASM is heap-allocated once and only used from the poll path.
    unsafe {
        if IP_REASM.is_null() {
            IP_REASM = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(IpReassembly::new()));
        }
        &mut *IP_REASM
    }
}

// ── IPv4 ──────────────────────────────────────────────────────────────────────

fn handle_ipv4(net: &mut NetState, frame: &[u8], src_mac: [u8; 6]) {
    // Accept unicast to our address, plus the IPv4 limited broadcast
    // (255.255.255.255).  Dropping the limited broadcast here silently
    // discarded DHCP OFFER/ACK datagrams — the server broadcasts those while
    // the client still has `our_ip == 0.0.0.0`, so the unicast-only check
    // could never match and DHCP fell back to a static address.  We accept
    // ONLY the limited broadcast (not subnet-directed broadcast — we don't
    // track a netmask); L4 dispatch (firewall, UDP listeners) still applies.
    const IPV4_LIMITED_BROADCAST: [u8; 4] = [255, 255, 255, 255];

    if frame.len() < ETH_HDR + IP_HDR {
        return;
    }
    let ip = &frame[ETH_HDR..];
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    if ihl < 20 {
        return;
    }
    let dst_ip = [ip[16], ip[17], ip[18], ip[19]];
    let src_ip = [ip[12], ip[13], ip[14], ip[15]];
    let total = u16::from_be_bytes([ip[2], ip[3]]) as usize;
    if dst_ip != net.our_ip && dst_ip != IPV4_LIMITED_BROADCAST && Some(dst_ip) != service_ip() {
        return;
    }

    let flags_frag = u16::from_be_bytes([ip[6], ip[7]]);
    let mf = (flags_frag & 0x2000) != 0;
    let frag_offset_bytes = ((flags_frag & 0x1FFF) as usize) * 8;
    let is_fragment = mf || frag_offset_bytes > 0;

    if is_fragment {
        // Fragment reassembly
        let ident = u16::from_be_bytes([ip[4], ip[5]]);
        let protocol = ip[9];
        let payload_start = ihl;
        let payload_len = total.saturating_sub(ihl);
        if payload_len == 0 {
            return;
        }
        let data_start = ETH_HDR + payload_start;
        if frame.len() < data_start + payload_len {
            return;
        }
        let frag_data = &frame[data_start..data_start + payload_len];

        let reasm = ensure_reasm();

        // New datagram or same one?
        if !reasm.active
            || reasm.ident != ident
            || reasm.src_ip != src_ip
            || reasm.protocol != protocol
        {
            reasm.reset();
            reasm.active = true;
            reasm.ident = ident;
            reasm.src_ip = src_ip;
            reasm.protocol = protocol;
        }

        // Copy fragment payload into reassembly buffer
        let end = frag_offset_bytes + payload_len;
        if end > REASM_MAX {
            reasm.reset();
            return;
        }

        // ── Critical 4: overlap detection (Ping-of-Death / Teardrop class) ──
        // Reject any fragment that overlaps a block we already hold.  Without
        // this guard, a malicious second fragment could rewrite buf[] past
        // our own already-stitched data and bypass downstream length sanity.
        let first_block = frag_offset_bytes / 8;
        let last_block = (end.saturating_sub(1)) / 8;
        for b in first_block..=last_block {
            if reasm.has_block(b) {
                // Drop this fragment entirely — do NOT mutate buf or counters.
                return;
            }
        }

        reasm.buf[frag_offset_bytes..end].copy_from_slice(frag_data);

        // Mark 8-byte blocks received
        for b in first_block..=last_block {
            reasm.mark_block(b);
        }
        reasm.total_received += payload_len;

        // If MF=0, this is the last fragment — record expected total length.
        // ── Important 7: a malicious last-fragment with small offset could
        // shrink expected_len below already-received high-offset data, making
        // is_complete() pass with garbage tail.  Require the new expected_len
        // to cover everything we've already accepted.
        if !mf {
            if end < reasm.total_received {
                // Last fragment claims a length shorter than the bytes we
                // have already accepted → malformed.  Reset & drop.
                reasm.reset();
                return;
            }
            reasm.expected_len = end;
        }

        // Check if complete
        if reasm.is_complete() {
            let reassembled_len = reasm.expected_len;
            // Dispatch the reassembled payload as if it were a non-fragmented packet.
            // IPPROTO_TCP: reassembly from IP fragments is extremely rare;
            // skipped for now (anything but UDP is ignored).
            if reasm.protocol == IPPROTO_UDP && reassembled_len >= UDP_HDR {
                let udp = &reasm.buf[..reassembled_len];
                let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
                let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
                let payload_len2 = udp_len.saturating_sub(UDP_HDR);
                if reassembled_len >= UDP_HDR + payload_len2 {
                    let payload = &reasm.buf[UDP_HDR..UDP_HDR + payload_len2];
                    dispatch_udp(dst_port, src_ip, payload);
                }
            }
            reasm.reset();
        }
        return;
    }

    match ip[9] {
        IPPROTO_TCP => {
            let tcp_off = ETH_HDR + ihl;
            if frame.len() < tcp_off + TCP_HDR {
                return;
            }
            let tcp_len = total.saturating_sub(ihl);
            handle_tcp(net, frame, tcp_off, tcp_len, src_ip, dst_ip, src_mac);
        }
        IPPROTO_UDP => {
            let udp_off = ETH_HDR + ihl;
            if frame.len() < udp_off + UDP_HDR {
                return;
            }
            let udp = &frame[udp_off..];
            let src_port = u16::from_be_bytes([udp[0], udp[1]]);
            let dst_port = u16::from_be_bytes([udp[2], udp[3]]);
            let udp_payload_off = udp_off + UDP_HDR;
            let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
            let payload_len = udp_len.saturating_sub(UDP_HDR);
            if frame.len() < udp_payload_off + payload_len {
                return;
            }
            let payload = &frame[udp_payload_off..udp_payload_off + payload_len];
            // Armed UDP clients (DNS/NTP/DHCP renewal) get their replies from
            // the mailbox instead of draining the RX ring themselves.
            // Interaction log (UCF LOG-007): only datagrams something on the
            // device takes are an interaction — LAN broadcast noise to a
            // port nobody listens on is not.
            let note_rx = || {
                crate::kernel::interaction_svc::net_bytes(
                    crate::kernel::interaction_log::PROTO_UDP,
                    src_ip,
                    src_port,
                    dst_port,
                    payload_len,
                    0,
                );
            };
            if let Some(mb) = udp_mailbox() {
                if mb.offer(dst_port, frame) {
                    note_rx();
                    return;
                }
            }
            if dispatch_udp(dst_port, src_ip, payload) {
                note_rx();
            }
        }
        IPPROTO_ICMP => {
            handle_icmp(net, frame, ihl, total, src_ip);
        }
        _ => {}
    }
}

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

fn tcp_checksum(src_ip: [u8; 4], dst_ip: [u8; 4], tcp_seg: &[u8]) -> u16 {
    let len = tcp_seg.len();
    let mut sum: u32 = 0;
    // Pseudo-header
    for chunk in [&src_ip[..], &dst_ip[..]] {
        sum += u32::from(u16::from_be_bytes([chunk[0], chunk[1]]));
        sum += u32::from(u16::from_be_bytes([chunk[2], chunk[3]]));
    }
    sum += u32::from(IPPROTO_TCP);
    sum += len as u32;
    // TCP segment
    let mut i = 0;
    while i + 1 < tcp_seg.len() {
        sum += u32::from(u16::from_be_bytes([tcp_seg[i], tcp_seg[i + 1]]));
        i += 2;
    }
    if i < tcp_seg.len() {
        sum += u32::from(tcp_seg[i]) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

// ── TCP ───────────────────────────────────────────────────────────────────────

fn handle_tcp(
    net: &mut NetState,
    frame: &[u8],
    tcp_off: usize,
    tcp_len: usize,
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_mac: [u8; 6],
) {
    let tcp = &frame[tcp_off..];
    if tcp.len() < TCP_HDR {
        return;
    }
    let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
    let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
    let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
    let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
    let data_off = ((tcp[12] >> 4) as usize) * 4;
    let flags = tcp[13];
    let wnd = u16::from_be_bytes([tcp[14], tcp[15]]);

    // Find the right server for this destination port
    let mut target_server = None;
    // Safety: single-threaded net stack; the server table is heap-allocated once (BSS TLB-aliasing note) and only mutated from poll/CLI paths.
    unsafe {
        let srvs = ensure_servers();
        for item in srvs.iter().take(MAX_SERVERS) {
            let server_ptr = *item;
            if !server_ptr.is_null() {
                let s = &mut *server_ptr;
                if s.listen_port == dst_port {
                    target_server = Some(s);
                    break;
                }
            }
        }
    }

    let Some(server) = target_server else {
        // Check if this is a reply for one of our outbound client connections
        handle_client_tcp(net, tcp, src_ip, src_mac, tcp_len, data_off);
        return;
    };

    // ── Important 6: full bounds check on data_off ─────────────────────────
    // `data_off` is a 4-bit field × 4 → 0..=60 bytes.  A malformed peer can
    // set it past the actual segment length.  The old check only enforced
    // `< TCP_HDR`; without the upper bound the slice on the next lines would
    // panic on a 21-byte segment with data_off=60.
    if data_off < TCP_HDR || data_off > tcp.len() || data_off > tcp_len {
        return;
    }
    let payload_start = data_off;
    let payload_end = tcp_len.min(tcp.len());
    let payload = if payload_start < payload_end {
        &tcp[payload_start..payload_end]
    } else {
        &[]
    };

    // ── SYN: new connection ─────────────────────────────────────────────────
    if flags & F_SYN != 0 && flags & F_ACK == 0 {
        if firewall::is_filtering() {
            let action = firewall::evaluate(&firewall::Packet {
                src_ip: u32::from_be_bytes(src_ip),
                dst_ip: u32::from_be_bytes(net.our_ip),
                protocol: IPPROTO_TCP,
                src_port,
                dst_port,
            });

            if action != firewall::Action::Allow {
                logging::log_network(
                    crate::arch::aarch64::counter_value(),
                    "firewall",
                    "tcp-syn-blocked",
                    &alloc::format!("port={dst_port}"),
                    logging::LogOutcome::Denied,
                    match action {
                        firewall::Action::Reject => "rule-reject",
                        _ => "rule-drop",
                    },
                );
                return;
            }
        }

        // Redundancy group (2026-12-09): a member that does not own the
        // group's outputs accepts no connection on a group listener port or
        // on the service address.  Dropped like a firewall drop; the client
        // retries and reaches the owner (the service address follows it).
        if group_refuses(dst_port, dst_ip) {
            GROUP_SYN_REFUSED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            return;
        }

        // ── SYN-flood guard ──────────────────────────────────────────────────
        // Reject the SYN (silently drop — no RST, no allocation) if this source
        // IP already has the maximum number of half-open connections.
        if !server.ip_on_syn(src_ip) {
            // DoS protection: do not allocate any state; do not reply.
            return;
        }

        let mut idx = server
            .find_conn(src_ip, src_port)
            .or_else(|| server.free_slot());
        // A new connection from the same address and port ends a closing one.
        if let Some(i) = idx.filter(|&i| server.conns[i].state == TcpState::FinSent) {
            evict_server_connection(server, i);
        }
        if idx.is_none() {
            // Table full: a connection that is only closing yields first.
            if let Some(victim) = oldest_in_state(server, TcpState::FinSent) {
                evict_server_connection(server, victim);
                idx = Some(victim);
            }
        }
        if idx.is_none() {
            // Table full: the oldest half-open slot yields to the new SYN, so
            // spoofed SYNs can no longer pin every slot (networking-02).
            if let Some(victim) = oldest_in_state(server, TcpState::SynRcvd) {
                evict_server_connection(server, victim);
                SYN_RCVD_EVICTIONS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                idx = Some(victim);
            }
        }
        let Some(idx) = idx else {
            server.ip_on_syn_abort(src_ip);
            return;
        };

        // ── RFC 6528: cryptographically strong ISN from the kernel CSPRNG ──
        // The previous mix (counter * 0x9e3779b9 + seq + src_port + src_ip)
        // was attacker-knowable and enabled blind TCP injection / off-path RST.
        // FEAT_RNG-backed getrandom() supplies 4 random bytes per SYN.
        server.conn_counter = server.conn_counter.wrapping_add(1);
        let mut isn_bytes = [0u8; 4];
        crate::kernel::rng::getrandom(&mut isn_bytes);
        let iss = u32::from_be_bytes(isn_bytes);

        let accepted = server.conn_counter;
        let c = &mut server.conns[idx];
        c.state = TcpState::SynRcvd;
        c.accepted = accepted;
        c.remote_ip = src_ip;
        c.remote_port = src_port;
        c.local_port = server.listen_port;
        c.local_ip = if dst_ip == net.our_ip { [0; 4] } else { dst_ip };
        c.last_policy_generation = firewall::rule_generation();
        c.remote_mac = src_mac;
        c.snd_iss = iss;
        c.snd_next = iss.wrapping_add(1); // SYN counts as 1
        c.snd_una = c.snd_next; // SYN-ACK is best-effort; only data is tracked
        c.rcv_next = seq.wrapping_add(1); // SYN counts as 1
        c.rx_head = 0;
        c.rx_tail = 0;
        c.tx_len = 0;
        c.tx_sent = 0;
        c.rto_deadline = 0;
        c.rto_ticks = 0;
        c.rto_retries = 0;
        c.dup_acks = 0;
        let syn_now = crate::arch::aarch64::counter_value();
        c.syn_opened_at = syn_now;
        c.synack_retries = 0;
        c.peer_fin = false;
        c.close_with = F_FIN;
        c.syn_deadline = crate::kernel::tcp_timers::syn_rcvd_deadline(
            syn_now,
            crate::arch::aarch64::counter_frequency_hz().max(1),
            0,
        );
        init_peer_window(c, seq, 0, wnd);

        // SYN-ACK
        let (snd, rcv) = (c.snd_iss, c.rcv_next);
        send_tcp_segment(net, c, snd, rcv, F_SYN | F_ACK, &[]);
        return;
    }

    let Some(idx) = server.find_conn(src_ip, src_port) else {
        reset_unknown(net, src_ip, src_mac, src_port, dst_ip, dst_port, flags, ack);
        return;
    };

    // Redundancy group: a segment on a session this member no longer owns
    // (released before the reset pass ran) is answered with a RST and the
    // session is freed; its data is never delivered.
    if flags & F_RST == 0 && group_refuses(dst_port, dst_ip) {
        group_reset_conn(net, server, idx);
        return;
    }

    // ── RST: RFC 5961 §3.2 — drop unless seq == rcv_next ────────────────────
    // Without this check any off-path attacker who guesses (or sniffs) the
    // 4-tuple can tear down an established connection by spraying RSTs.
    if flags & F_RST != 0 {
        let c = &server.conns[idx];
        if c.state == TcpState::FinSent && c.close_with == F_RST {
            // We reset it ourselves: both sides are done.  A challenge ACK
            // drew the next reset of a peer whose socket was gone, one log
            // row each, for up to 3.5 s (QEMU, 2026-12-26).
            evict_server_connection(server, idx);
            return;
        }
        let expected = server.conns[idx].rcv_next;
        if seq != expected {
            // Out-of-window RST — emit a "challenge ACK" (current snd_next /
            // rcv_next) per RFC 5961 and drop the RST.
            let snd = server.conns[idx].snd_next;
            let rcv = server.conns[idx].rcv_next;
            let _ = send_tcp_segment(net, &server.conns[idx], snd, rcv, F_ACK, &[]);
            crate::kernel::logging::log_network(
                crate::arch::aarch64::counter_value(),
                "tcp",
                "rst-out-of-window",
                &alloc::format!(
                    "port={} idx={} seq={} expected={}",
                    server.listen_port,
                    idx,
                    seq,
                    expected
                ),
                crate::kernel::logging::LogOutcome::Denied,
                "challenge-ack-sent",
            );
            return;
        }
        let ip = server.conns[idx].remote_ip;
        let st = server.conns[idx].state;
        {
            crate::kernel::logging::log_network(
                crate::arch::aarch64::counter_value(),
                "tcp",
                "rst-received",
                &alloc::format!("port={} idx={} st={}", server.listen_port, idx, st as u8),
                crate::kernel::logging::LogOutcome::Info,
                "closed",
            );
        }
        match st {
            TcpState::SynRcvd => server.ip_on_syn_abort(ip),
            TcpState::Established | TcpState::CloseWait => server.ip_on_close(ip),
            _ => {}
        }
        server.conns[idx].state = TcpState::Done;
        return;
    }

    match server.conns[idx].state {
        TcpState::SynRcvd if flags & F_ACK != 0 => {
            if !crate::kernel::tcp_timers::synack_ack_acceptable(ack, server.conns[idx].snd_iss) {
                SYN_RCVD_BAD_ACKS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                return;
            }
            init_peer_window(&mut server.conns[idx], seq, ack, wnd);
            let ip = server.conns[idx].remote_ip;
            server.ip_on_established(ip);
            server.conns[idx].state = TcpState::Established;
            note_medical_client(server.listen_port);
            // Important 8: HIPAA audit — log successful inbound connect.
            audit_tcp_established(ip, net.our_ip, server.listen_port);
            // Interaction log (UCF LOG-007): one open row now, the close
            // row with byte totals when the sweep sees the slot gone.
            crate::kernel::interaction_svc::tcp_open(
                crate::kernel::interaction_svc::Dir::In,
                ip,
                server.conns[idx].remote_port,
                server.listen_port,
            );
        }

        TcpState::Established | TcpState::CloseWait => {
            note_medical_client(server.listen_port);
            let c = &mut server.conns[idx];

            // ── Loss recovery: advance snd_una / drop ACKed bytes ─────────
            // A fast-retransmit trigger rewinds tx_sent; flush immediately
            // so the missing segment goes out in this poll cycle.
            if flags & F_ACK != 0 {
                note_peer_window(c, seq, ack, wnd);
                if process_ack(c, ack) {
                    flush_tx(net, c);
                }
            }

            if !payload.is_empty() {
                // ── Sequence validation ──────────────────────────────────────
                // Accept only in-order segments.  If seq != rcv_next, the segment
                // is either a duplicate (retransmission of already-ACKed data) or
                // out-of-order.  Either way, dropping it is correct: ACKing with
                // our current rcv_next tells the sender what we still need.
                //
                // Without this check, partial rx_push (ring full) + host retransmit
                // causes duplicate data injection → WS frame corruption → permanent
                // stream stall.
                let seg_seq = seq;
                let expected = c.rcv_next;
                if seg_seq == expected {
                    let accepted = c.rx_push(payload);
                    c.rcv_next = c.rcv_next.wrapping_add(accepted as u32);
                    // Defer the ACK to net::poll's flush phase to batch multiple
                    // segments into a single ACK (avoid per-segment vmexits).
                    c.ack_needed = true;
                } else {
                    // Duplicate or out-of-order — send a dup-ACK so the sender
                    // knows our current rcv_next (fast retransmit trigger).
                    c.ack_needed = true;
                }
            }

            let fin_ready = crate::kernel::tcp_timers::fin_in_order(seq, payload.len(), c.rcv_next);
            if flags & F_FIN != 0 && !fin_ready {
                // Something before the FIN is missing: say what, stay open.
                c.ack_needed = true;
            } else if flags & F_FIN != 0 {
                c.rcv_next = c.rcv_next.wrapping_add(1);
                // Safety: single-threaded net stack; DEFERRED_FIN_* carry a FIN event from the poll path to the console drain.
                unsafe {
                    DEFERRED_FIN_PORT = c.local_port;
                    DEFERRED_FIN_STATE = c.state as u8;
                    DEFERRED_FIN_PENDING = true;
                }
                match c.state {
                    TcpState::Established => {
                        c.state = TcpState::CloseWait;
                        let (snd, rcv) = (c.snd_next, c.rcv_next);
                        // ACK the FIN
                        send_tcp_segment(net, c, snd, rcv, F_ACK, &[]);
                        // Then send our FIN
                        send_tcp_segment(net, c, snd, rcv, F_FIN | F_ACK, &[]);
                        c.snd_next = c.snd_next.wrapping_add(1);
                        c.peer_fin = true;
                        begin_close(server, idx);
                    }
                    TcpState::CloseWait => {
                        // simultaneous close
                        let (snd, rcv) = (c.snd_next, c.rcv_next);
                        send_tcp_segment(net, c, snd, rcv, F_FIN | F_ACK, &[]);
                        c.snd_next = c.snd_next.wrapping_add(1);
                        c.state = TcpState::Done;
                    }
                    _ => {}
                }
            }
        }

        TcpState::FinSent if server.conns[idx].close_with == F_RST => {
            // Our RST may have been lost: the peer still sends.
            if let Some(rst) =
                crate::kernel::tcp_timers::reset_seq_for_unknown(false, flags & F_ACK != 0, ack)
            {
                send_tcp_segment(net, &server.conns[idx], rst, 0, F_RST, &[]);
            }
        }

        TcpState::FinSent => {
            // Closed on our side.  What the peer still sends is acknowledged
            // and discarded, so a sender in the middle of a transfer gets to
            // our FIN.  Never `process_ack` here: its go-back-n rewind of
            // snd_next would renumber the FIN.
            let c = &mut server.conns[idx];
            if seq == c.rcv_next {
                c.rcv_next = c.rcv_next.wrapping_add(payload.len() as u32);
                if flags & F_FIN != 0 {
                    c.rcv_next = c.rcv_next.wrapping_add(1);
                    c.peer_fin = true;
                }
            }
            let fin_acked =
                flags & F_ACK != 0 && crate::kernel::tcp_timers::covers(ack, c.snd_next);
            if !payload.is_empty() || flags & F_FIN != 0 {
                let (snd, rcv) = (c.snd_next, c.rcv_next);
                c.ack_needed = !send_tcp_segment(net, c, snd, rcv, F_ACK, &[]);
            }
            if fin_acked && c.peer_fin {
                evict_server_connection(server, idx);
            }
        }
        _ => {}
    }
}

/// Actively close a connection (send FIN).
pub fn tcp_close(net_: &mut TcpServer, idx: usize) {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return;
        }
        &mut *ptr
    };
    let c = &mut net_.conns[idx];
    if c.state != TcpState::Established {
        return;
    }
    let (snd, rcv) = (c.snd_next, c.rcv_next);
    // Nobody reads this connection any more: an empty ring keeps the window
    // open for what the peer still sends.
    c.rx_head = 0;
    c.rx_tail = 0;
    send_tcp_segment(net, c, snd, rcv, F_FIN | F_ACK, &[]);
    c.snd_next = c.snd_next.wrapping_add(1);
    begin_close(net_, idx);
}

/// FIN or RST is on its way: start the closing lifetime.  The connection
/// leaves the per-address count here, not when its slot is freed.
fn begin_close(server: &mut TcpServer, idx: usize) {
    if server.conns[idx].state != TcpState::FinSent {
        let ip = server.conns[idx].remote_ip;
        server.ip_on_close(ip);
    }
    let c = &mut server.conns[idx];
    let now = crate::arch::aarch64::counter_value();
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    c.state = TcpState::FinSent;
    c.syn_opened_at = now;
    c.synack_retries = 0;
    c.syn_deadline = crate::kernel::tcp_timers::close_deadline(now, freq, 0);
}

/// Closing server connection: send the FIN / RST again, or let it go.
fn poll_closing(net: &mut NetState, server: &mut TcpServer, idx: usize, freq: u64) {
    use crate::kernel::tcp_timers::{close_step, CloseAction};
    let now = crate::arch::aarch64::counter_value();
    let c = &mut server.conns[idx];
    match close_step(now, c.syn_deadline, c.synack_retries, freq) {
        CloseAction::Wait => {}
        CloseAction::Resend { next_deadline } => {
            c.synack_retries = c.synack_retries.saturating_add(1);
            c.syn_deadline = next_deadline;
            let (snd, rcv) = (c.snd_next, c.rcv_next);
            if c.close_with == F_RST {
                send_tcp_segment(net, c, snd, rcv, F_RST | F_ACK, &[]);
            } else {
                send_tcp_segment(net, c, snd.wrapping_sub(1), rcv, F_FIN | F_ACK, &[]);
            }
        }
        CloseAction::Expire => evict_server_connection(server, idx),
    }
}

/// A segment for a connection this listener does not have (any more) is
/// answered with a reset, so its sender stops at once.  Silent where a new
/// connection would be dropped too: firewall, redundancy-group non-owner.
#[allow(clippy::too_many_arguments)]
fn reset_unknown(
    net: &mut NetState,
    src_ip: [u8; 4],
    src_mac: [u8; 6],
    src_port: u16,
    dst_ip: [u8; 4],
    dst_port: u16,
    flags: u8,
    ack: u32,
) {
    let Some(seq) = crate::kernel::tcp_timers::reset_seq_for_unknown(
        flags & F_RST != 0,
        flags & F_ACK != 0,
        ack,
    ) else {
        return;
    };
    if group_refuses(dst_port, dst_ip)
        || firewall_action(net.our_ip, src_ip, src_port, dst_port) != firewall::Action::Allow
    {
        return;
    }
    let to = SegAddr {
        remote_ip: src_ip,
        remote_mac: src_mac,
        remote_port: src_port,
        local_ip: dst_ip,
        local_port: dst_port,
    };
    send_segment_to(net, &to, 0, seq, 0, F_RST, &[]);
}

/// Drop a connection at once (send RST) when what the peer is still sending
/// can no longer be taken.  After `tcp_close` the rest of the peer's data is
/// taken and discarded first, so the sender of a large message learns late that
/// it was lost.  Not for an ordinary close: a reset can discard a reply the
/// peer has not read yet.
pub fn tcp_abort(server: &mut TcpServer, idx: usize) {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return;
        }
        &mut *ptr
    };
    let c = &mut server.conns[idx];
    if !matches!(
        c.state,
        TcpState::Established | TcpState::CloseWait | TcpState::FinSent
    ) {
        return;
    }
    let (snd, rcv) = (c.snd_next, c.rcv_next);
    send_tcp_segment(net, c, snd, rcv, F_RST | F_ACK, &[]);
    c.close_with = F_RST;
    begin_close(server, idx);
}

// ── Send TCP segment ──────────────────────────────────────────────────────────

fn flush_tx(net: &mut NetState, conn: &mut TcpConn) {
    if conn.state != TcpState::Established {
        return;
    }
    // Never exceed the peer's advertised window (networking-v01).  With a
    // zero window and nothing in flight the budget is the 1-byte probe.
    let mut budget =
        tcp_window::send_budget(conn.snd_wnd, conn.tx_sent, conn.tx_len - conn.tx_sent);
    while budget > 0 && conn.tx_sent < conn.tx_len {
        let remaining = conn.tx_len - conn.tx_sent;
        let chunk = remaining.min(1400).min(budget);
        // Copy into local buffer to avoid aliasing issues
        let mut tmp = [0u8; 1400];
        tmp[..chunk].copy_from_slice(&conn.tx_buf[conn.tx_sent..conn.tx_sent + chunk]);
        let (snd, rcv) = (conn.snd_next, conn.rcv_next);
        if !send_tcp_segment(net, conn, snd, rcv, F_PSH | F_ACK, &tmp[..chunk]) {
            break; // TX ring full — retry remaining data on next poll
        }
        conn.snd_next = conn.snd_next.wrapping_add(chunk as u32);
        conn.tx_sent += chunk;
        budget -= chunk;
    }
    // The buffer is NOT discarded here: bytes stay until the peer ACKs them
    // (process_ack), so a lost segment — or an unanswered zero-window probe
    // — is retransmitted by the RTO timer, which backs off to 8 s.
    if conn.tx_sent > 0 {
        arm_rto(conn);
    }
}

// ── Retransmission (go-back-n) ─────────────────────────────────────────────
//
// Minimal loss recovery for a stack that previously sent every byte exactly
// once: unacked data is retained in tx_buf, the RTO timer re-sends from
// snd_una on timeout with exponential backoff, and 3 duplicate ACKs trigger
// a fast retransmit.  No SACK, no NewReno partial-ACK logic — the in-flight
// window is bounded by TCP_TX_CAP (4 KiB), so go-back-n costs at most a few
// extra segments per loss.  FINs remain untracked/best-effort as before.

/// Base RTO: 500 ms.  slirp/LAN RTTs are single-digit ms, but QEMU TCG
/// scheduling jitter makes anything smaller spurious-fire.
fn rto_base_ticks() -> u64 {
    (crate::arch::aarch64::counter_frequency_hz() / 2).max(1)
}

/// RTO cap: 8 s.  With `TCP_MAX_RETRIES=8` and backoff, a dead peer is
/// declared after roughly two minutes worst case.
fn rto_max_ticks() -> u64 {
    crate::arch::aarch64::counter_frequency_hz().saturating_mul(8)
}

/// Consecutive RTO timeouts before the connection is aborted.
const TCP_MAX_RETRIES: u8 = 8;
/// Duplicate ACKs that trigger a fast retransmit (RFC 5681 §3.2).
const TCP_FAST_REXMIT_DUPACKS: u8 = 3;

fn arm_rto(conn: &mut TcpConn) {
    // Application output (for example sunset's encrypted SSH packets) may
    // still be waiting outside this TCP queue. Rewinding snd_next in that
    // state retransmits old bytes ahead of the queued suffix and corrupts the
    // application stream; arm only once the whole accepted prefix is on wire.
    if conn.tx_sent != conn.tx_len {
        conn.rto_deadline = 0;
        return;
    }
    if conn.rto_deadline == 0 {
        if conn.rto_ticks == 0 {
            conn.rto_ticks = rto_base_ticks();
        }
        conn.rto_deadline = crate::arch::aarch64::counter_value().wrapping_add(conn.rto_ticks);
    }
}

/// Record the window carried by a handshake segment unconditionally
/// (RFC 9293: on SYN-ACK / the ACK completing SYN-RECEIVED, SND.WND <-
/// SEG.WND, SND.WL1 <- SEG.SEQ, SND.WL2 <- SEG.ACK).
fn init_peer_window(conn: &mut TcpConn, seg_seq: u32, seg_ack: u32, wnd: u16) {
    conn.snd_wnd = u32::from(wnd);
    conn.snd_wl1 = seg_seq;
    conn.snd_wl2 = seg_ack;
}

/// Window update on an established connection.  A zero window is
/// back-pressure from a live peer, so it also resets the retransmission
/// retry count (RFC 1122 §4.2.2.17: never abort while the peer answers
/// window probes).  Only an acceptable segment whose ACK lies inside
/// [SND.UNA, SND.NXT] may move the window or reset the retry count
/// (review 2026-09-29: a single spoofed zero-window segment otherwise
/// stalled the connection forever without it ever aborting).
fn note_peer_window(conn: &mut TcpConn, seg_seq: u32, seg_ack: u32, wnd: u16) {
    if !tcp_window::window_update_acceptable(
        conn.snd_una,
        conn.snd_next,
        conn.rcv_next,
        TCP_RX_CAP as u32,
        seg_seq,
        seg_ack,
    ) {
        return;
    }
    if tcp_window::should_update_window(conn.snd_wl1, conn.snd_wl2, seg_seq, seg_ack) {
        conn.snd_wnd = u32::from(wnd);
        conn.snd_wl1 = seg_seq;
        conn.snd_wl2 = seg_ack;
    }
    if conn.snd_wnd == 0 {
        conn.rto_retries = 0;
    }
}

/// Process the peer's ACK number.  Returns true when a fast retransmit was
/// triggered (`tx_sent` already rewound; caller must re-run `flush_tx`).
fn process_ack(conn: &mut TcpConn, ack: u32) -> bool {
    if conn.tx_len == 0 {
        return false; // nothing in flight (FINs are untracked)
    }
    let unacked = conn.snd_next.wrapping_sub(conn.snd_una);
    let newly = ack.wrapping_sub(conn.snd_una);
    if newly == 0 {
        // RFC 5681 §2 (duplicate-ACK definition, condition e): an ACK that
        // advertises a zero window is back-pressure, not a loss signal —
        // counting it would fast-retransmit into a full receiver.
        if conn.snd_wnd == 0 {
            return false;
        }
        // Duplicate ACK — the peer is telling us it is still missing the
        // segment at snd_una.  Go-back-n fast retransmit on the 3rd.
        conn.dup_acks = conn.dup_acks.saturating_add(1);
        if conn.dup_acks >= TCP_FAST_REXMIT_DUPACKS
            && conn.tx_sent > 0
            && conn.tx_sent == conn.tx_len
        {
            conn.dup_acks = 0;
            conn.tx_sent = 0;
            conn.snd_next = conn.snd_una;
            return true;
        }
        return false;
    }
    if newly > unacked {
        return false; // ACKs data we never sent — ignore
    }
    conn.snd_una = ack;
    conn.dup_acks = 0;
    let k = (newly as usize).min(conn.tx_len);
    // Drop the acknowledged prefix; the remainder shifts to the front.
    conn.tx_buf.copy_within(k..conn.tx_len, 0);
    conn.tx_len -= k;
    // tx_sent tracks wire-pushed bytes from snd_una, so it shrinks by the
    // same amount (a peer can only ACK bytes we actually sent).
    conn.tx_sent = conn.tx_sent.saturating_sub(k);
    conn.rto_retries = 0;
    conn.rto_ticks = 0; // reset backoff on forward progress
    if conn.tx_len == 0 {
        conn.rto_deadline = 0; // everything ACKed — stop the timer
    } else {
        conn.rto_deadline = 0; // re-arm with a fresh base interval
        arm_rto(conn);
    }
    false
}

/// Poll the RTO timer.  Returns true when the connection was aborted after
/// `TCP_MAX_RETRIES` consecutive timeouts (caller does close bookkeeping).
fn rto_poll(net: &mut NetState, conn: &mut TcpConn) -> bool {
    if conn.rto_deadline == 0 || conn.tx_len == 0 {
        return false;
    }
    let now = crate::arch::aarch64::counter_value();
    if now.wrapping_sub(conn.rto_deadline) as i64 >= 0 {
        if conn.rto_retries >= TCP_MAX_RETRIES {
            conn.rto_deadline = 0;
            return true; // peer is dead — abort
        }
        conn.rto_retries += 1;
        // Exponential backoff, capped.
        let base = if conn.rto_ticks == 0 {
            rto_base_ticks()
        } else {
            conn.rto_ticks
        };
        conn.rto_ticks = base.saturating_mul(2).min(rto_max_ticks());
        // Go-back-n: rewind to the oldest unacknowledged byte and resend.
        conn.tx_sent = 0;
        conn.snd_next = conn.snd_una;
        flush_tx(net, conn); // re-arms the timer via arm_rto
        conn.rto_deadline = 0;
        arm_rto(conn);
    }
    false
}

fn send_tcp_segment(
    net: &mut NetState,
    conn: &TcpConn,
    seq: u32,
    ack: u32,
    flags: u8,
    data: &[u8],
) -> bool {
    let to = SegAddr {
        remote_ip: conn.remote_ip,
        remote_mac: conn.remote_mac,
        remote_port: conn.remote_port,
        local_ip: conn_src_ip(net, conn),
        local_port: conn.local_port,
    };
    let win = core::cmp::min(conn.rx_free(), 65535) as u16;
    send_segment_to(net, &to, win, seq, ack, flags, data)
}

/// Both ends of a segment.  Apart from `TcpConn` (516 KiB) because a reset for
/// an unknown connection has none.
struct SegAddr {
    remote_ip: [u8; 4],
    remote_mac: [u8; 6],
    remote_port: u16,
    local_ip: [u8; 4],
    local_port: u16,
}

/// `fault inject net-lose-close <n>`: the next `n` FIN / RST segments are lost.
#[cfg(feature = "fault-injection")]
pub static FAULT_LOSE_CLOSE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn send_segment_to(
    net: &mut NetState,
    conn: &SegAddr,
    win: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    data: &[u8],
) -> bool {
    #[cfg(feature = "fault-injection")]
    if flags & (F_FIN | F_RST) != 0 {
        use core::sync::atomic::Ordering::Relaxed;
        let left = FAULT_LOSE_CLOSE.load(Relaxed);
        if left > 0 {
            FAULT_LOSE_CLOSE.store(left - 1, Relaxed);
            return true;
        }
    }
    // `svc selftest syn` models spoofed SYN sources, which never answer.
    // Under QEMU slirp every segment to an unknown peer is answered with a
    // RST that tears the half-open slot down before the SYN-RCVD timer can
    // be observed, so while the selftest runs, segments to its spoof range
    // are swallowed here (reported as sent) — SVC-6 ruling.
    if SYN_SELFTEST_SINK.load(core::sync::atomic::Ordering::Relaxed)
        && syn_selftest_peer(conn.remote_ip)
    {
        return true;
    }
    let tot = ETH_HDR + IP_HDR + TCP_HDR + data.len();
    // Stack-local frame buffer (~1494B) — avoids the reentrancy hazard the
    // old shared `static mut TX_SCRATCH` had when the DNS path triggered
    // `process_frame` from inside another packet build.
    let mut frame_storage = [0u8; TX_FRAME_MAX];
    let frame = &mut frame_storage[..];
    if tot > frame.len() {
        return false;
    }

    // Ethernet
    frame[..6].copy_from_slice(&conn.remote_mac);
    frame[6..12].copy_from_slice(&net.our_mac);
    frame[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());

    // IP header (build into a fixed-size array so we can checksum it)
    let ip_total = (IP_HDR + TCP_HDR + data.len()) as u16;
    let mut iphdr = [0u8; IP_HDR];
    iphdr[0] = 0x45; // version=4, IHL=5
    iphdr[2..4].copy_from_slice(&ip_total.to_be_bytes());
    iphdr[8] = 64; // TTL
    iphdr[9] = IPPROTO_TCP;
    iphdr[12..16].copy_from_slice(&conn.local_ip);
    iphdr[16..20].copy_from_slice(&conn.remote_ip);
    let ck = ip_checksum(&mut iphdr);
    iphdr[10..12].copy_from_slice(&ck.to_be_bytes());
    frame[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&iphdr);

    // TCP segment (build into frame slice for checksum)
    let tcp_start = ETH_HDR + IP_HDR;
    let tcp_end = tcp_start + TCP_HDR + data.len();
    let tcp = &mut frame[tcp_start..tcp_end];
    tcp[0..2].copy_from_slice(&conn.local_port.to_be_bytes());
    tcp[2..4].copy_from_slice(&conn.remote_port.to_be_bytes());
    tcp[4..8].copy_from_slice(&seq.to_be_bytes());
    tcp[8..12].copy_from_slice(&ack.to_be_bytes());
    tcp[12] = 0x50; // data offset = 5 (20 bytes), reserved = 0
    tcp[13] = flags;
    tcp[14..16].copy_from_slice(&win.to_be_bytes()); // window
    tcp[16..18].fill(0); // checksum placeholder
    tcp[18..20].fill(0); // urgent
    if !data.is_empty() {
        tcp[TCP_HDR..TCP_HDR + data.len()].copy_from_slice(data);
    }
    let ck = tcp_checksum(conn.local_ip, conn.remote_ip, tcp);
    let tcp = &mut frame[tcp_start..tcp_end]; // re-borrow after ck computed
    tcp[16..18].copy_from_slice(&ck.to_be_bytes());

    net.device.send_frame(&frame[..tot])
}

// ── TCP client pool (outbound / active-open connections) ─────────────────────
//
// Up to MAX_TCP_CLIENT_CONNS simultaneous outbound connections.
// Each is a TcpConn in SynSent / Established / FinSent / Done state.
// A separate static pool (not part of any TcpServer) so cloud I/O does not
// consume server connection slots.

pub const MAX_TCP_CLIENT_CONNS: usize = 4;

struct ClientPool {
    conns: [TcpConn; MAX_TCP_CLIENT_CONNS],
    next_port: u16,
    /// Per-slot ARP-resolved MAC for the gateway / destination
    dst_macs: [[u8; 6]; MAX_TCP_CLIENT_CONNS],
    /// Per-slot next hop (destination if on-link, else the gateway); the SYN
    /// waits in `SynSent` with `dst_macs`[slot] == [0; 6] until it resolves.
    next_hops: [[u8; 4]; MAX_TCP_CLIENT_CONNS],
}

impl ClientPool {
    const fn new() -> Self {
        Self {
            conns: [
                TcpConn::empty(),
                TcpConn::empty(),
                TcpConn::empty(),
                TcpConn::empty(),
            ],
            next_port: 49152,
            dst_macs: [[0; 6]; MAX_TCP_CLIENT_CONNS],
            next_hops: [[0; 4]; MAX_TCP_CLIENT_CONNS],
        }
    }

    fn alloc_port(&mut self) -> u16 {
        let p = self.next_port;
        self.next_port = if self.next_port >= 65530 {
            49152
        } else {
            self.next_port + 1
        };
        p
    }
}

static mut CLIENT_POOL: ClientPool = ClientPool::new();

fn client_pool() -> &'static mut ClientPool {
    // Safety: single-threaded cooperative kernel; the client pool is only driven from the net poll/CLI paths.
    unsafe { &mut CLIENT_POOL }
}

/// Important 8 — HIPAA audit hook.
///
/// Emit an `AuditAction::DataAccess`-equivalent entry every time a TCP
/// connection reaches the `Established` state.  We use `DataRead` here as the
/// closest existing variant (`audit::AuditAction` has no `NetConnect`).
/// `data_hash` is CRC32 over the 4-tuple `(src_ip || dst_ip || dst_port_be)`
/// so that the audit chain tracks every successful connection without storing
/// any PHI.  Direction is encoded by which IP appears in the `src_ip` slot.
fn audit_tcp_established(src_ip: [u8; 4], dst_ip: [u8; 4], dst_port: u16) {
    let mut buf = [0u8; 4 + 4 + 2];
    buf[0..4].copy_from_slice(&src_ip);
    buf[4..8].copy_from_slice(&dst_ip);
    buf[8..10].copy_from_slice(&dst_port.to_be_bytes());
    let hash = crate::kernel::crypto::crc32(&buf);
    crate::kernel::audit::AUDIT_LOG.log(crate::kernel::audit::AuditEntry {
        timestamp: 0, // AuditLog::log fills the monotonic tick
        user_id: 0,
        action: crate::kernel::audit::AuditAction::DataRead,
        resource: "tcp_connect",
        result: crate::kernel::audit::AuditResult::Success,
        data_hash: hash,
        prev_entry_hash: [0u8; 32],
    });
}

/// Open an outbound TCP connection to `dst_ip:dst_port`.
/// Returns a slot index (`0..MAX_TCP_CLIENT_CONNS`) immediately after sending SYN.
/// The caller must poll until `client_is_established(slot)` before sending data.
/// Returns `None` if the client pool is full, the network is down, or the
/// destination IP is denied by `NET_POLICY` (defence-in-depth — mirrors the
/// check in `tcp_connect_blocking` so callers that bypass the blocking
/// variant cannot exfiltrate by sending raw SYNs).
pub fn tcp_connect(dst_ip: [u8; 4], dst_port: u16) -> Option<usize> {
    // NET-001 backstop: deny early so no SYN is constructed or sent.
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip) {
        crate::kernel::net_policy::audit_net_deny_ip(dst_ip);
        let _ = dst_port; // dst_port not part of the audit signature
        return None;
    }
    open_client(dst_ip, dst_port)
}

/// [`tcp_connect`] behind its gate; the only other caller is
/// [`tcp_connect_vouched`].
fn open_client(dst_ip: [u8; 4], dst_port: u16) -> Option<usize> {
    // On-link destinations are ARPed directly, off-link ones via the default
    // gateway (networking-01/03).  No route → no SYN at all.
    let Some(hop) = next_hop(dst_ip) else {
        logging::log_network(
            crate::arch::aarch64::counter_value(),
            "tcp",
            "connect-no-route",
            &net_route::format_ipv4(dst_ip),
            logging::LogOutcome::Failure,
            "no-route",
        );
        return None;
    };
    let net = net_state()?;
    let pool = client_pool();
    // Find a free slot
    let slot = pool
        .conns
        .iter()
        .position(|c| matches!(c.state, TcpState::Closed | TcpState::Done))?;

    // Next-hop MAC.  Unresolved → the SYN waits in SynSent and
    // poll_clients() sends it once ARP answers.  (Pre-2026-09 the SYN went
    // to ff:ff:ff:ff:ff:ff as a stand-in, broadcasting the 4-tuple.)
    let dst_mac = match net.arp.lookup(hop, now_ms()) {
        ArpLookup::Hit(mac) => Some(mac),
        ArpLookup::SendRequest => {
            send_arp_request(net, hop);
            None
        }
        ArpLookup::Pending => None,
        ArpLookup::Failed => {
            logging::log_network(
                crate::arch::aarch64::counter_value(),
                "tcp",
                "connect-arp-failed",
                &net_route::format_ipv4(hop),
                logging::LogOutcome::Failure,
                "next-hop-unresolved",
            );
            return None;
        }
    };

    let local_port = pool.alloc_port();

    // ── Critical 2: cryptographically strong client ISN ─────────────────────
    // Previously a deterministic mix of (dst_ip, local_port) — fully
    // predictable across boots, enabling off-path RST/blind injection.
    // RFC 6528 recommends a CSPRNG-derived ISN; FEAT_RNG fed the kernel CSPRNG.
    let mut isn_bytes = [0u8; 4];
    crate::kernel::rng::getrandom(&mut isn_bytes);
    let iss: u32 = u32::from_be_bytes(isn_bytes);

    let conn = &mut pool.conns[slot];
    *conn = TcpConn::empty();
    conn.state = TcpState::SynSent;
    conn.remote_ip = dst_ip;
    conn.remote_port = dst_port;
    conn.local_port = local_port;
    conn.remote_mac = dst_mac.unwrap_or([0; 6]);
    conn.snd_iss = iss;
    conn.snd_next = iss.wrapping_add(1); // SYN consumes 1 seq
    conn.snd_una = conn.snd_next; // SYN is best-effort; only data is tracked
    conn.rcv_next = 0;
    pool.dst_macs[slot] = conn.remote_mac;
    pool.next_hops[slot] = hop;
    // Interaction log (UCF LOG-007): every outbound connect, whoever asked
    // for it; a connect that never comes up closes as `no-connect`.
    crate::kernel::interaction_svc::tcp_open(
        crate::kernel::interaction_svc::Dir::Out,
        dst_ip,
        dst_port,
        local_port,
    );

    if dst_mac.is_some() {
        send_tcp_segment(net, conn, iss, 0, F_SYN, &[]);
    }
    Some(slot)
}

/// Blocking connect: sends SYN then polls up to `timeout_polls` iterations
/// waiting for Established state.  Returns the slot or None on timeout.
///
/// NET-001 backstop: every outbound connect is gated on
/// `NET_POLICY.is_ip_allowed(dst_ip)`.  Higher layers (`webhook`,
/// `https_client`) check both hostname and IP before reaching this point;
/// this is the lowest-level chokepoint and catches any caller that bypassed
/// the upstream gate.  A deny here emits an `AuditAction::NetDeny` event
/// (rate-limited to one per second per CPU to prevent log-flood `DoS`).
pub fn tcp_connect_blocking(dst_ip: [u8; 4], dst_port: u16) -> Option<usize> {
    tcp_connect_blocking_with(dst_ip, dst_port, || false)
}

/// [`tcp_connect_blocking`] with a per-iteration callback that returns
/// `true` to give up (Plan D fix round 2, 2026-11-26, review N-2 / m-2):
/// the 10 s connect wait to a black-holed host was the one phase of an
/// HTTPS request that no cancel key and no wall-clock budget could reach.
/// An abandoned attempt is marked `Done` exactly like a timeout.
pub fn tcp_connect_blocking_with(
    dst_ip: [u8; 4],
    dst_port: u16,
    give_up: impl FnMut() -> bool,
) -> Option<usize> {
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip) {
        crate::kernel::net_policy::audit_net_deny_ip(dst_ip);
        return None;
    }
    tcp_connect_vouched(dst_ip, dst_port, give_up)
}

/// The connect wait without the address allow-list (2026-12-23).  ONLY for a
/// remote medical server an Admin entered in `medical remote` or `medical
/// send` (`med_link`; owner decision 2026-12-23): those sit on
/// private addresses, and an allow-list entry for one would open that address
/// to every other caller for the rest of the boot.  The server entry is the
/// permission, and the TLS pin refuses any other machine at that address.
pub fn tcp_connect_vouched(
    dst_ip: [u8; 4],
    dst_port: u16,
    mut give_up: impl FnMut() -> bool,
) -> Option<usize> {
    let slot = open_client(dst_ip, dst_port)?;
    let start = crate::arch::aarch64::counter_value();
    let freq = crate::arch::aarch64::counter_frequency_hz();
    // Allow up to 10 seconds for the TCP handshake (covers internet RTTs in QEMU TCG).
    let timeout_ticks = freq.saturating_mul(10);
    loop {
        poll_clients();
        poll();
        if client_pool().conns[slot].state == TcpState::Established {
            return Some(slot);
        }
        if matches!(
            client_pool().conns[slot].state,
            TcpState::Done | TcpState::Closed
        ) {
            return None;
        }
        let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(start);
        if elapsed >= timeout_ticks || give_up() {
            // Timed out (or abandoned) — mark done
            client_pool().conns[slot].state = TcpState::Done;
            return None;
        }
    }
}

/// Returns true once the outbound connection is ready for data.
pub fn client_is_established(slot: usize) -> bool {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return false;
    }
    client_pool().conns[slot].state == TcpState::Established
}

/// Queue data for sending on a client connection.
///
/// Returns the number of bytes the TX buffer accepted.  This will be **less
/// than `data.len()`** when the per-connection TX buffer (`TCP_TX_CAP`) is
/// full; in that case the caller MUST retry the residual bytes after a
/// `poll_clients()` cycle drains the buffer, otherwise data is silently
/// dropped on the wire (a serious problem for webhook / FHIR PHI traffic).
///
/// Returns `0` when:
///   * `slot` is out of range
///   * the connection is not yet `Established` (or already closing)
///   * the TX buffer is full
///
/// Callers that need every byte delivered use `client_send_all`, which
/// pumps the stack until the residue is queued (gap review networking-25:
/// `grpc_client/miot/weather/ota_doorbell` used to drop the residue).
#[must_use]
pub fn client_send(slot: usize, data: &[u8]) -> usize {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return 0;
    }
    let conn = &mut client_pool().conns[slot];
    if conn.state != TcpState::Established {
        return 0;
    }
    conn.tx_push(data)
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SendError {
    BadSlot,
    /// The connection closed (or never established) before all bytes were queued.
    NotEstablished,
    /// The peer did not drain the TX buffer within the timeout.
    Timeout,
}

/// Default budget for `client_send_all` (wall-clock, arch counter).
pub const CLIENT_SEND_TIMEOUT_MS: u64 = 10_000;

/// Queue ALL of `data` on a client connection, driving `poll()` whenever
/// the 4 KiB TX buffer is full.  Errors instead of truncating.
pub fn client_send_all(slot: usize, data: &[u8], timeout_ms: u64) -> Result<(), SendError> {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return Err(SendError::BadSlot);
    }
    let start = now_ms();
    let mut rest = data;
    while !rest.is_empty() {
        if !client_is_established(slot) {
            return Err(SendError::NotEstablished);
        }
        let n = client_send(slot, rest);
        if n > 0 {
            rest = &rest[n..];
            continue;
        }
        if now_ms().saturating_sub(start) >= timeout_ms {
            return Err(SendError::Timeout);
        }
        poll();
        core::hint::spin_loop();
    }
    Ok(())
}

/// Drain all received data from a client connection.
pub fn client_drain(slot: usize) -> alloc::vec::Vec<u8> {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return alloc::vec::Vec::new();
    }
    let conn = &mut client_pool().conns[slot];
    let n = conn.rx_available();
    let mut buf = alloc::vec![0u8; n];
    conn.rx_pop(&mut buf);
    buf
}

/// Receive up to `buf.len()` bytes without discarding excess data.
///
/// Returns the number of bytes actually copied into `buf`.
pub fn client_recv(slot: usize, buf: &mut [u8]) -> usize {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return 0;
    }
    let conn = &mut client_pool().conns[slot];
    conn.rx_pop(buf)
}

/// Close a client connection (send FIN).
pub fn client_close(slot: usize) {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return;
    }
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return;
        }
        &mut *ptr
    };
    let pool = client_pool();
    let conn = &mut pool.conns[slot];
    if conn.state == TcpState::Established {
        let (snd, rcv) = (conn.snd_next, conn.rcv_next);
        send_tcp_segment(net, conn, snd, rcv, F_FIN | F_ACK, &[]);
        conn.snd_next = conn.snd_next.wrapping_add(1);
        conn.state = TcpState::FinSent;
    } else {
        pool.conns[slot].state = TcpState::Done;
    }
}

/// Drive client connection state machines and flush pending TX.
/// Called by the main `poll()` loop and by `tcp_connect_blocking()`.
pub fn poll_clients() {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return;
        }
        &mut *ptr
    };
    // Safety: single-threaded cooperative kernel; the client pool is only driven from the net poll/CLI paths.
    let pool = unsafe { &mut CLIENT_POOL };
    for slot in 0..MAX_TCP_CLIENT_CONNS {
        let conn = &mut pool.conns[slot];
        if conn.state == TcpState::Established && conn.tx_has_unsent() {
            flush_tx(net, conn);
        }
        // Retransmission timer (same go-back-n machinery as the server side).
        if conn.state == TcpState::Established && rto_poll(net, conn) {
            crate::kernel::logging::log_network(
                crate::arch::aarch64::counter_value(),
                "tcp",
                "client-rto-abort",
                &alloc::format!("slot={slot} retries={TCP_MAX_RETRIES}"),
                crate::kernel::logging::LogOutcome::Info,
                "peer-unresponsive",
            );
            conn.state = TcpState::Done;
            continue;
        }
        // SYN deferred by tcp_connect until the next hop's MAC is known.
        if conn.state == TcpState::SynSent && pool.dst_macs[slot] == [0; 6] {
            let hop = pool.next_hops[slot];
            match net.arp.lookup(hop, now_ms()) {
                ArpLookup::Hit(mac) => {
                    conn.remote_mac = mac;
                    pool.dst_macs[slot] = mac;
                    let iss = conn.snd_iss;
                    send_tcp_segment(net, conn, iss, 0, F_SYN, &[]);
                }
                ArpLookup::SendRequest => send_arp_request(net, hop),
                ArpLookup::Pending => {}
                ArpLookup::Failed => {
                    logging::log_network(
                        crate::arch::aarch64::counter_value(),
                        "tcp",
                        "client-arp-failed",
                        &alloc::format!("slot={} hop={}", slot, net_route::format_ipv4(hop)),
                        logging::LogOutcome::Failure,
                        "next-hop-unresolved",
                    );
                    conn.state = TcpState::Done;
                }
            }
        }
    }
}

// ── ICMP (echo request/reply — ping) ─────────────────────────────────────────
//
// Minimal ICMP surface: answer echo requests and originate them for the
// `ping` CLI.  Destination-unreachable generation is deliberately absent —
// with no routing table and no sensible source selection the errors would
// be guesswork, so the firewall's Reject action stays log-only until a real
// ICMP error plane exists.

const IPPROTO_ICMP: u8 = 1;
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_HDR: usize = 8;
/// iputils-style fixed echo payload size.
const PING_PAYLOAD: usize = 32;

/// One's-complement checksum over an ICMP message (header + payload).
fn icmp_checksum(msg: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < msg.len() {
        sum += u32::from(u16::from_be_bytes([msg[i], msg[i + 1]]));
        i += 2;
    }
    if i < msg.len() {
        sum += u32::from(msg[i]) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Pending-ping bookkeeping for the `ping` CLI: the last echo request we
/// sent and, once matched, the reply's measured round-trip.
struct PingState {
    id: u16,
    seq: u16,
    sent_tick: u64,
    awaiting: bool,
    reply_rtt_ticks: u64,
    reply_seen: bool,
}

static mut PING: PingState = PingState {
    id: 0,
    seq: 0,
    sent_tick: 0,
    awaiting: false,
    reply_rtt_ticks: 0,
    reply_seen: false,
};

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PingError {
    NetDown,
    NoRoute,
    NextHopUnresolved,
    TxFailed,
}

/// ARP wait for the next hop before `ping` reports it unresolved.
const PING_ARP_TIMEOUT_MS: u64 = 1_500;

/// Build and send one ICMP echo request via the destination's next hop
/// (on-link: the host itself; off-link: the default gateway).  Before
/// 2026-09 this only knew QEMU `SLiRP`'s gateway and failed on every real LAN.
pub fn ping_send(dst_ip: [u8; 4], id: u16, seq: u16) -> Result<(), PingError> {
    if !is_up() {
        return Err(PingError::NetDown);
    }
    if next_hop(dst_ip).is_none() {
        return Err(PingError::NoRoute);
    }
    let dst_mac = resolve_dst_mac_blocking(dst_ip, PING_ARP_TIMEOUT_MS)
        .ok_or(PingError::NextHopUnresolved)?;
    let net = net_state().ok_or(PingError::NetDown)?;

    let icmp_len = ICMP_HDR + PING_PAYLOAD;
    let ip_total = IP_HDR + icmp_len;
    let tot = ETH_HDR + ip_total;
    let mut frame = [0u8; TX_FRAME_MAX];
    if tot > frame.len() {
        return Err(PingError::TxFailed);
    }

    frame[..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&net.our_mac);
    frame[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());

    let mut iphdr = [0u8; IP_HDR];
    iphdr[0] = 0x45;
    iphdr[2..4].copy_from_slice(&(ip_total as u16).to_be_bytes());
    iphdr[8] = 64;
    iphdr[9] = IPPROTO_ICMP;
    iphdr[12..16].copy_from_slice(&net.our_ip);
    iphdr[16..20].copy_from_slice(&dst_ip);
    let ck = ip_checksum(&mut iphdr);
    iphdr[10..12].copy_from_slice(&ck.to_be_bytes());
    frame[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&iphdr);

    let icmp_off = ETH_HDR + IP_HDR;
    frame[icmp_off] = ICMP_ECHO_REQUEST;
    frame[icmp_off + 1] = 0; // code; checksum placeholder zeroed by init
    frame[icmp_off + 4..icmp_off + 6].copy_from_slice(&id.to_be_bytes());
    frame[icmp_off + 6..icmp_off + 8].copy_from_slice(&seq.to_be_bytes());
    for (i, b) in frame[icmp_off + ICMP_HDR..icmp_off + icmp_len]
        .iter_mut()
        .enumerate()
    {
        *b = 0x61 + (i % 23) as u8; // 'a'..'w' pattern, like iputils
    }
    let ck = icmp_checksum(&frame[icmp_off..icmp_off + icmp_len]);
    frame[icmp_off + 2..icmp_off + 4].copy_from_slice(&ck.to_be_bytes());

    if !net.device.send_frame(&frame[..tot]) {
        return Err(PingError::TxFailed);
    }
    // Safety: single-threaded net stack; PING statics track the one outstanding echo request.
    unsafe {
        PING.id = id;
        PING.seq = seq;
        PING.sent_tick = crate::arch::aarch64::counter_value();
        PING.awaiting = true;
        PING.reply_seen = false;
    }
    Ok(())
}

/// Poll the last ping's result.  Returns `Some(rtt_ticks)` once the matching
/// echo reply arrived, None while still waiting.
pub fn ping_result() -> Option<u64> {
    // Safety: single-threaded net stack; PING statics track the one outstanding echo request.
    unsafe {
        if PING.awaiting && PING.reply_seen {
            Some(PING.reply_rtt_ticks)
        } else {
            None
        }
    }
}

/// Consume the pending-ping marker after the CLI has reported it.
pub fn ping_clear() {
    // Safety: single-threaded net stack; PING statics track the one outstanding echo request.
    unsafe {
        PING.awaiting = false;
    }
}

fn handle_icmp(net: &mut NetState, frame: &[u8], ihl: usize, total: usize, src_ip: [u8; 4]) {
    let icmp_off = ETH_HDR + ihl;
    let icmp_len = total.saturating_sub(ihl);
    if icmp_len < ICMP_HDR || frame.len() < icmp_off + icmp_len {
        return;
    }
    let icmp = &frame[icmp_off..icmp_off + icmp_len];
    let msg_type = icmp[0];
    let code = icmp[1];

    match msg_type {
        ICMP_ECHO_REPLY => {
            // Match against the outstanding ping (id + seq).
            let id = u16::from_be_bytes([icmp[4], icmp[5]]);
            let seq = u16::from_be_bytes([icmp[6], icmp[7]]);
            // Safety: single-threaded net stack; PING statics track the one outstanding echo request.
            unsafe {
                if PING.awaiting && !PING.reply_seen && id == PING.id && seq == PING.seq {
                    PING.reply_rtt_ticks =
                        crate::arch::aarch64::counter_value().wrapping_sub(PING.sent_tick);
                    PING.reply_seen = true;
                }
            }
        }
        ICMP_ECHO_REQUEST if code == 0 => {
            // Echo reply: swap addresses, flip the type, recompute checksums.
            let tot = icmp_off + icmp_len;
            let mut out = [0u8; TX_FRAME_MAX];
            if tot > out.len() {
                return;
            }
            out[..tot].copy_from_slice(&frame[..tot]);
            // L2/L3 swap: reply goes to the sender's MAC from our MAC.
            out[..6].copy_from_slice(&frame[6..12]);
            out[6..12].copy_from_slice(&net.our_mac);
            // Reply from the address that was pinged (ours, or the group's
            // service address); never from the limited broadcast.
            let asked = [
                frame[ETH_HDR + 16],
                frame[ETH_HDR + 17],
                frame[ETH_HDR + 18],
                frame[ETH_HDR + 19],
            ];
            let from = if service_ip() == Some(asked) {
                asked
            } else {
                net.our_ip
            };
            out[ETH_HDR + 12..ETH_HDR + 16].copy_from_slice(&from);
            out[ETH_HDR + 16..ETH_HDR + 20].copy_from_slice(&src_ip);
            let mut iphdr = [0u8; IP_HDR];
            iphdr.copy_from_slice(&out[ETH_HDR..ETH_HDR + IP_HDR]);
            iphdr[10] = 0;
            iphdr[11] = 0;
            let ck = ip_checksum(&mut iphdr);
            out[ETH_HDR + 10..ETH_HDR + 12].copy_from_slice(&ck.to_be_bytes());
            // ICMP: type 0, recompute checksum over the whole message.
            out[icmp_off] = ICMP_ECHO_REPLY;
            out[icmp_off + 2] = 0;
            out[icmp_off + 3] = 0;
            let ck = icmp_checksum(&out[icmp_off..icmp_off + icmp_len]);
            out[icmp_off + 2..icmp_off + 4].copy_from_slice(&ck.to_be_bytes());
            net.device.send_frame(&out[..tot]);
        }
        _ => {}
    }
}

// ── Raw frame I/O — used by dns.rs ───────────────────────────────────────────

/// Send one raw Ethernet frame via the virtio-net device.
/// Exposed for use by `kernel::dns` so it can transmit UDP DNS queries without
/// duplicating the NET pointer bookkeeping.
/// Returns `true` when the frame was handed to the driver.
pub fn send_raw_ethernet_frame(frame: &[u8]) -> bool {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return false;
        }
        &mut *ptr
    };
    net.device.send_frame(frame);
    // Interaction log (2026-12-09, UCF LOG-007): DHCP, DNS and NTP build
    // their own frames and QUIC goes through `udp_send`, but every one of
    // them leaves through here — so this is the one place that sees all
    // outbound UDP.  Header fields and a length only.  (Replies are counted
    // where the stack hands them to a mailbox or listener; the boot-time
    // DHCP exchange reads raw frames and so shows its sent bytes only.)
    if let Some(u) = crate::kernel::interaction_log::udp_of_frame(frame) {
        crate::kernel::interaction_svc::net_bytes(
            crate::kernel::interaction_log::PROTO_UDP,
            u.dst_ip,
            u.dst_port,
            u.src_port,
            0,
            u.payload_len,
        );
    }
    true
}

/// Receive one raw Ethernet frame from the virtio-net device into `out`.
/// Returns the number of bytes received, or `None` if the RX queue is empty.
/// Run `f` on the live NIC (console bring-up verbs: `gmac selftest|sweep|
/// speed`).  `None` before the net stack exists.  Same single-core
/// cooperative access rule as every other `net.device` user.
#[cfg(all(feature = "soc-rk3588", feature = "net-gmac-rk3588"))]
pub(crate) fn with_nic<R>(f: impl FnOnce(&mut NicDevice) -> R) -> Option<R> {
    // Safety: NET is published once at single-threaded init; the net stack
    // runs cooperatively on the primary core, as recv_raw_ethernet_frame.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return None;
        }
        &mut *ptr
    };
    Some(f(&mut net.device))
}

/// Exposed for use by `kernel::dns` so it can poll for UDP DNS responses.
pub fn recv_raw_ethernet_frame(out: &mut [u8]) -> Option<usize> {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return None;
        }
        &mut *ptr
    };
    net.device.recv_frame(out)
}

/// Process a single Ethernet frame through the full network stack.
/// Exposed so that dns.rs can re-inject non-DNS frames it encounters while
/// polling for a DNS response (prevents TCP connections from starving).
pub fn process_frame_pub(frame: &[u8]) {
    // Safety: NET is published once at single-threaded init (volatile pointer); the net stack runs cooperatively on the primary core.
    let net = unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            return;
        }
        &mut *ptr
    };
    process_frame(net, frame);
}

/// Process an incoming frame that might be a SYN-ACK for one of our client conns.
/// Called from within `handle_tcp` when no server owns the destination port.
pub fn handle_client_tcp(
    net: &mut NetState,
    tcp: &[u8],
    src_ip: [u8; 4],
    src_mac: [u8; 6],
    tcp_len: usize,
    data_off: usize,
) {
    if tcp.len() < TCP_HDR {
        return;
    }
    let src_port = u16::from_be_bytes([tcp[0], tcp[1]]);
    let dst_port = u16::from_be_bytes([tcp[2], tcp[3]]);
    let seq = u32::from_be_bytes([tcp[4], tcp[5], tcp[6], tcp[7]]);
    let ack = u32::from_be_bytes([tcp[8], tcp[9], tcp[10], tcp[11]]);
    let flags = tcp[13];
    let wnd = u16::from_be_bytes([tcp[14], tcp[15]]);

    let pool = client_pool();

    // Find matching client connection (local_port == dst_port, remote_ip/port match)
    let slot = (0..MAX_TCP_CLIENT_CONNS).find(|&i| {
        let c = &pool.conns[i];
        c.is_alive()
            && c.local_port == dst_port
            && c.remote_ip == src_ip
            && c.remote_port == src_port
    });
    let Some(slot) = slot else {
        return;
    };

    if flags & F_RST != 0 {
        // RFC 5961 §3.2: only honour RSTs whose seq matches our rcv_next.
        // SynSent is special — we have not yet received an ISN, so any RST
        // matching the 4-tuple is acceptable per RFC 793.
        let st = pool.conns[slot].state;
        let expected = pool.conns[slot].rcv_next;
        if st == TcpState::SynSent || seq == expected {
            pool.conns[slot].state = TcpState::Done;
        } else {
            // Out-of-window RST: send a challenge ACK and keep the connection.
            let snd = pool.conns[slot].snd_next;
            let rcv = pool.conns[slot].rcv_next;
            let conn_ref = &mut pool.conns[slot];
            let _ = send_tcp_segment(net, conn_ref, snd, rcv, F_ACK, &[]);
            crate::kernel::logging::log_network(
                crate::arch::aarch64::counter_value(),
                "tcp",
                "client-rst-out-of-window",
                &alloc::format!("slot={slot} seq={seq} expected={expected}"),
                crate::kernel::logging::LogOutcome::Denied,
                "challenge-ack-sent",
            );
        }
        return;
    }

    let conn = &mut pool.conns[slot];

    match conn.state {
        TcpState::SynSent
            // Expect SYN-ACK
            if flags & F_SYN != 0 && flags & F_ACK != 0 => {
                conn.rcv_next = seq.wrapping_add(1);
                conn.remote_mac = src_mac;
                pool.dst_macs[slot] = src_mac;
                let (snd, rcv) = (conn.snd_next, conn.rcv_next);
                send_tcp_segment(net, conn, snd, rcv, F_ACK, &[]);
                init_peer_window(conn, seq, ack, wnd);
                conn.state = TcpState::Established;
                // Important 8: HIPAA audit — log successful outbound connect.
                let dst_port = conn.remote_port;
                let dst_ip = conn.remote_ip;
                let our_ip = net.our_ip;
                audit_tcp_established(our_ip, dst_ip, dst_port);
            }
        TcpState::Established => {
            // Loss recovery: advance snd_una / drop ACKed bytes (same
            // go-back-n machinery as the server side).
            if flags & F_ACK != 0 {
                note_peer_window(conn, seq, ack, wnd);
                if process_ack(conn, ack) {
                    flush_tx(net, conn);
                }
            }
            // Receive data
            // Important 6 (client side): bound data_off properly before slicing.
            if data_off < TCP_HDR || data_off > tcp.len() || data_off > tcp_len {
                return;
            }
            let payload_start = data_off;
            let payload_end = tcp_len.min(tcp.len());
            let payload = if payload_start < payload_end {
                &tcp[payload_start..payload_end]
            } else {
                &[]
            };
            if !payload.is_empty() {
                // Sequence validation: accept only in-order segments
                if seq == conn.rcv_next {
                    let accepted = conn.rx_push(payload);
                    conn.rcv_next = conn.rcv_next.wrapping_add(accepted as u32);
                    let (snd, rcv) = (conn.snd_next, conn.rcv_next);
                    send_tcp_segment(net, conn, snd, rcv, F_ACK, &[]);
                } else {
                    // Dup-ACK for out-of-order/retransmit
                    let (snd, rcv) = (conn.snd_next, conn.rcv_next);
                    send_tcp_segment(net, conn, snd, rcv, F_ACK, &[]);
                }
            }
            let fin_ready =
                crate::kernel::tcp_timers::fin_in_order(seq, payload.len(), conn.rcv_next);
            if flags & F_FIN != 0 && !fin_ready {
                // Something before the FIN is missing: stay open, the peer
                // sends it again.  A payload was answered above already.
                if payload.is_empty() {
                    let (snd, rcv) = (conn.snd_next, conn.rcv_next);
                    send_tcp_segment(net, conn, snd, rcv, F_ACK, &[]);
                }
            } else if flags & F_FIN != 0 {
                conn.rcv_next = conn.rcv_next.wrapping_add(1);
                let (snd, rcv) = (conn.snd_next, conn.rcv_next);
                send_tcp_segment(net, conn, snd, rcv, F_ACK, &[]);
                conn.state = TcpState::Done;
            }
        }
        TcpState::FinSent
            if flags & F_ACK != 0 => {
                note_peer_window(conn, seq, ack, wnd);
                if process_ack(conn, ack) {
                    flush_tx(net, conn);
                }
                conn.state = TcpState::Done;
            }
        _ => {}
    }
}

// ── UDP listener dispatch ─────────────────────────────────────────────────────

/// Callback signature for UDP listeners.
/// `(port, src_ip, payload)` — called from within `poll()`.
pub type UdpHandler = fn(u16, [u8; 4], &[u8]);

const MAX_UDP_LISTENERS: usize = 4;

struct UdpListener {
    port: u16,
    handler: UdpHandler,
}

/// Heap-allocated UDP listener table (avoids BSS TLB aliasing under QEMU TCG).
static mut UDP_LISTENERS: *mut [Option<UdpListener>; MAX_UDP_LISTENERS] = core::ptr::null_mut();

fn ensure_udp_listeners() -> &'static mut [Option<UdpListener>; MAX_UDP_LISTENERS] {
    // Safety: single-threaded net stack; UDP_LISTENERS is heap-allocated once (BSS TLB-aliasing note above).
    unsafe {
        if UDP_LISTENERS.is_null() {
            UDP_LISTENERS =
                alloc::boxed::Box::into_raw(alloc::boxed::Box::new([None, None, None, None]));
        }
        &mut *UDP_LISTENERS
    }
}

/// Register a handler for incoming UDP datagrams on `port`.
pub fn register_udp_listener(port: u16, handler: UdpHandler) {
    let listeners = ensure_udp_listeners();
    for l in listeners.iter_mut().flatten() {
        if l.port == port {
            l.handler = handler;
            return;
        }
    }
    for slot in listeners.iter_mut() {
        if slot.is_none() {
            *slot = Some(UdpListener { port, handler });
            return;
        }
    }
}

/// Remove the handler for `port` (2026-11-16, HTTP/3 client: each QUIC
/// connection listens on its own ephemeral port and must give the slot back
/// — the table has only `MAX_UDP_LISTENERS` entries).
pub fn unregister_udp_listener(port: u16) {
    for slot in ensure_udp_listeners().iter_mut() {
        if slot.as_ref().is_some_and(|l| l.port == port) {
            *slot = None;
        }
    }
}

/// Send one UDP datagram of up to `ETH_MTU - 42` payload bytes
/// (2026-11-16, QUIC).  The next hop must already resolve or resolve within
/// 500 ms.  `false` when the network is down, the payload is too large, or
/// no next hop resolves.  The UDP checksum is always computed (RFC 768;
/// QUIC authenticates its payload, but a zero checksum is legal-yet-rude).
pub fn udp_send(src_port: u16, dst_ip: [u8; 4], dst_port: u16, payload: &[u8]) -> bool {
    udp_send_wait(src_port, dst_ip, dst_port, payload, 500)
}

/// `udp_send` that never waits for ARP (2026-12-09, redundancy group): an
/// unresolved next hop fires one ARP request and the datagram is dropped
/// (`false`).  For periodic senders: a dead peer must not cost 500 ms per
/// heartbeat inside the service pump.
pub fn udp_send_nowait(src_port: u16, dst_ip: [u8; 4], dst_port: u16, payload: &[u8]) -> bool {
    udp_send_wait(src_port, dst_ip, dst_port, payload, 0)
}

fn udp_send_wait(
    src_port: u16,
    dst_ip: [u8; 4],
    dst_port: u16,
    payload: &[u8],
    wait_ms: u64,
) -> bool {
    let udp_total = UDP_HDR + payload.len();
    let ip_total = IP_HDR + udp_total;
    let frame_total = ETH_HDR + ip_total;
    if frame_total > ETH_MTU || !is_up() {
        return false;
    }
    let mac = if wait_ms == 0 {
        next_hop(dst_ip).and_then(resolve_mac)
    } else {
        resolve_dst_mac_blocking(dst_ip, wait_ms)
    };
    let Some(dst_mac) = mac else {
        return false;
    };
    let src_ip = our_ip();
    let mut frame = alloc::vec![0u8; frame_total];
    frame[0..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&our_mac());
    frame[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());
    let mut iphdr = [0u8; IP_HDR];
    iphdr[0] = 0x45;
    iphdr[2..4].copy_from_slice(&(ip_total as u16).to_be_bytes());
    // Don't Fragment: QUIC datagrams are sized to the path, never fragmented
    // (RFC 9000 §14).
    iphdr[6] = 0x40;
    iphdr[8] = 64;
    iphdr[9] = IPPROTO_UDP;
    iphdr[12..16].copy_from_slice(&src_ip);
    iphdr[16..20].copy_from_slice(&dst_ip);
    let ck = ip_checksum(&mut iphdr);
    iphdr[10..12].copy_from_slice(&ck.to_be_bytes());
    frame[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&iphdr);
    let u = ETH_HDR + IP_HDR;
    frame[u..u + 2].copy_from_slice(&src_port.to_be_bytes());
    frame[u + 2..u + 4].copy_from_slice(&dst_port.to_be_bytes());
    frame[u + 4..u + 6].copy_from_slice(&(udp_total as u16).to_be_bytes());
    frame[u + UDP_HDR..].copy_from_slice(payload);
    // Pseudo-header + segment, ones' complement (RFC 768).
    let mut sum: u32 = 0;
    for pair in src_ip.chunks(2).chain(dst_ip.chunks(2)) {
        sum += u32::from(u16::from_be_bytes([pair[0], pair[1]]));
    }
    sum += u32::from(IPPROTO_UDP) + udp_total as u32;
    for pair in frame[u..].chunks(2) {
        let hi = u32::from(pair[0]) << 8;
        sum += hi | pair.get(1).map_or(0, |&b| u32::from(b));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let mut ck = !(sum as u16);
    if ck == 0 {
        ck = 0xFFFF; // 0 means "no checksum" in UDP over IPv4
    }
    frame[u + 6..u + 8].copy_from_slice(&ck.to_be_bytes());
    send_raw_ethernet_frame(&frame)
}

/// Returns whether a listener took the datagram.
fn dispatch_udp(dst_port: u16, src_ip: [u8; 4], payload: &[u8]) -> bool {
    let listeners = ensure_udp_listeners();
    for l in listeners.iter().flatten() {
        if l.port == dst_port {
            (l.handler)(dst_port, src_ip, payload);
            return true;
        }
    }
    false
}

/// Listeners of `fhir.rs`, `mllpd.rs`, `dicom_scp.rs` and `ieee11073d.rs`.
const MEDICAL_PORTS: [u16; 4] = [8443, 2575, 11112, 11073];

/// Counter value when a medical client last sent something, 0 = never.
static MEDICAL_SEEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn note_medical_client(port: u16) {
    if MEDICAL_PORTS.contains(&port) {
        MEDICAL_SEEN.store(
            crate::arch::aarch64::counter_value(),
            core::sync::atomic::Ordering::Relaxed,
        );
    }
}

/// Is an HL7, DICOM, 11073 or FHIR client connected, or was one heard within
/// `secs`?  Asked before an unattended restart (`mdm_svc`, 2026-12-25).
pub fn medical_client_within(secs: u64) -> bool {
    for srv in ensure_servers().iter().copied().filter(|p| !p.is_null()) {
        // Safety: a registered server is a live heap TcpServer; the net stack and this reader both run cooperatively on the primary core.
        let srv = unsafe { &*srv };
        if MEDICAL_PORTS.contains(&srv.listen_port)
            && srv
                .conns
                .iter()
                .any(|c| !matches!(c.state, TcpState::Closed | TcpState::Done))
        {
            return true;
        }
    }
    let seen = MEDICAL_SEEN.load(core::sync::atomic::Ordering::Relaxed);
    seen != 0
        && crate::arch::aarch64::counter_value().saturating_sub(seen)
            / crate::arch::aarch64::counter_frequency_hz().max(1)
            < secs
}

/// Interaction-log sweep (UCF LOG-007): is there still a TCP connection
/// between `peer:peer_port` and our `local_port`?  0 = none, 1 = handshake
/// in progress, 2 = established or closing.  Read-only.
pub fn conn_liveness(peer: [u8; 4], peer_port: u16, local_port: u16) -> u8 {
    let of = |c: &TcpConn| -> u8 {
        if c.remote_ip != peer || c.remote_port != peer_port || c.local_port != local_port {
            return 0;
        }
        match c.state {
            TcpState::Closed | TcpState::Done => 0,
            TcpState::SynSent | TcpState::SynRcvd => 1,
            TcpState::Established | TcpState::CloseWait | TcpState::FinSent => 2,
        }
    };
    let mut best = 0u8;
    for srv in ensure_servers().iter().copied().filter(|p| !p.is_null()) {
        // Safety: a registered server is a live heap TcpServer; the net stack and this reader both run cooperatively on the primary core.
        for c in unsafe { &(*srv).conns } {
            best = best.max(of(c));
        }
    }
    for c in &client_pool().conns {
        best = best.max(of(c));
    }
    best
}

// ── `svc selftest syn [port]` (2026-09-29, SVC) ─────────────────────────────

fn find_server_by_port(port: u16) -> Option<*mut TcpServer> {
    let srvs = ensure_servers();
    srvs.iter()
        .copied()
        // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
        .find(|p| !p.is_null() && unsafe { (**p).listen_port } == port)
}

/// Inject spoofed SYNs into the listener on `port` through the normal frame
/// path and check the half-open machinery end to end: fill every slot,
/// evict the oldest on a fifth SYN, reject a wrong ACK, then reap all slots
/// within the 7 s lifetime while the pump runs.  Holds the listener's slots
/// for up to ~7 s — refuses to run when any slot is alive.
pub fn selftest_syn_rcvd(port: u16, out: &mut dyn FnMut(&str)) -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    if !is_up() {
        out("svc selftest syn: FAIL network down");
        return false;
    }
    let Some(srv) = find_server_by_port(port) else {
        out(&alloc::format!(
            "svc selftest syn: FAIL no listener on port {port}"
        ));
        return false;
    };
    let alive = |p: *mut TcpServer| -> usize {
        // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
        unsafe { (*p).conns.iter().filter(|c| c.is_alive()).count() }
    };
    if alive(srv) != 0 {
        out("svc selftest syn: SKIP listener has live connections");
        return false;
    }
    // Spoofed documentation-range sources; their SYN-ACKs are swallowed by
    // SYN_SELFTEST_SINK so the peers stay silent, as real spoofers do.
    let spoof = |k: u8| -> [u8; 4] { [192, 0, 2, k] }; // RFC 5737 TEST-NET-1
    SYN_SELFTEST_SINK.store(true, Relaxed);
    let ok = selftest_syn_rcvd_inner(port, srv, spoof, out);
    SYN_SELFTEST_SINK.store(false, Relaxed);
    ok
}

static SYN_SELFTEST_SINK: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

fn syn_selftest_peer(ip: [u8; 4]) -> bool {
    ip[0] == 192 && ip[1] == 0 && ip[2] == 2 && (1..=MAX_TCP_CONNS as u8 + 1).contains(&ip[3])
}

fn selftest_syn_rcvd_inner(
    port: u16,
    srv: *mut TcpServer,
    spoof: impl Fn(u8) -> [u8; 4],
    out: &mut dyn FnMut(&str),
) -> bool {
    use crate::kernel::tcp_timers;
    use core::sync::atomic::Ordering::Relaxed;
    let half_open = |p: *mut TcpServer| -> usize {
        // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
        unsafe {
            (*p).conns
                .iter()
                .filter(|c| c.state == TcpState::SynRcvd)
                .count()
        }
    };
    let (mac, ip) = (our_mac(), our_ip());
    let src_mac = [0x02, 0x00, 0x00, 0x00, 0x99, 0x00];
    let (ev0, ex0, rt0, ba0) = syn_rcvd_stats();
    for k in 1..=MAX_TCP_CONNS as u8 {
        let f = tcp_timers::build_ipv4_tcp_frame(
            mac,
            src_mac,
            spoof(k),
            ip,
            40000 + u16::from(k),
            port,
            1000 * u32::from(k),
            0,
            F_SYN,
        );
        process_frame_pub(&f);
    }
    let n = half_open(srv);
    if n == 0 {
        out("svc selftest syn: SKIP no half-open slot allocated (firewall or policy dropped the SYNs)");
        return false;
    }
    if n != MAX_TCP_CONNS {
        out(&alloc::format!(
            "svc selftest syn: FAIL expected {MAX_TCP_CONNS} half-open slots, saw {n}"
        ));
        return false;
    }
    let f5 =
        tcp_timers::build_ipv4_tcp_frame(mac, src_mac, spoof(5), ip, 40005, port, 5000, 0, F_SYN);
    process_frame_pub(&f5);
    if SYN_RCVD_EVICTIONS.load(Relaxed) != ev0 + 1 {
        out("svc selftest syn: FAIL full listener did not evict the oldest half-open slot");
        return false;
    }
    // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
    let slot5 = unsafe {
        (*srv)
            .conns
            .iter()
            .position(|c| c.state == TcpState::SynRcvd && c.remote_ip == spoof(5))
    };
    let Some(i5) = slot5 else {
        out("svc selftest syn: FAIL new SYN did not receive the evicted slot");
        return false;
    };
    // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
    if unsafe {
        (*srv)
            .conns
            .iter()
            .any(|c| c.is_alive() && c.remote_ip == spoof(1))
    } {
        out("svc selftest syn: FAIL oldest half-open slot (spoof 1) survived eviction");
        return false;
    }
    // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
    let bad_ack = unsafe { (*srv).conns[i5].snd_iss.wrapping_add(2) };
    let fa = tcp_timers::build_ipv4_tcp_frame(
        mac,
        src_mac,
        spoof(5),
        ip,
        40005,
        port,
        5001,
        bad_ack,
        F_ACK,
    );
    process_frame_pub(&fa);
    // Safety: srv/p is a live heap TcpServer found via the registration table; this selftest runs on the single-threaded CLI path.
    if unsafe { (*srv).conns[i5].state } != TcpState::SynRcvd || syn_rcvd_stats().3 != ba0 + 1 {
        out("svc selftest syn: FAIL unacceptable ACK completed the handshake");
        return false;
    }
    let budget = tcp_timers::syn_rcvd_lifetime_ms() + 3_000;
    if !crate::kernel::svc::wait_until(budget, || half_open(srv) == 0) {
        out(&alloc::format!(
            "svc selftest syn: FAIL half-open slots still held after {budget} ms"
        ));
        return false;
    }
    let (_, ex1, rt1, _) = syn_rcvd_stats();
    let (expired, retx) = (ex1 - ex0, rt1 - rt0);
    if expired < MAX_TCP_CONNS as u32 || retx < 2 * MAX_TCP_CONNS as u32 {
        out(&alloc::format!(
            "svc selftest syn: FAIL expired={} synack_retx={} (want >= {} / >= {})",
            expired,
            retx,
            MAX_TCP_CONNS,
            2 * MAX_TCP_CONNS
        ));
        return false;
    }
    out(&alloc::format!(
        "svc selftest syn: PASS evicted=1 expired={expired} synack_retx={retx} bad_ack=1"
    ));
    true
}

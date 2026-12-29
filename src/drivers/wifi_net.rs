// SPDX-License-Identifier: GPL-2.0-only
//! Wi-Fi NIC for the net stack (2026-12-16, feature `wifi-rtl8852be`;
//! BOARD-UNVERIFIED).
//!
//! `WifiNet<H>` owns a `WifiSta` and the radio backend `H: WifiHw` and
//! exposes the same contract as the wired drivers (`probe`, `mac`,
//! `send_frame`, `recv_frame`, `poll_link`), so `kernel::net` can put it
//! behind its NIC selector.  Generic over the backend: no `Box<dyn>`, and
//! the host tests drive it with a simulated radio.
//!
//! The radio backend does not exist yet: `probe()` returns `None` until
//! `wifi_rtl8852be` implements `WifiHw` (firmware download, DMA rings,
//! PHY/MAC init are other work in flight).  HOOK: replace the body of
//! `probe()` with the 8852B constructor once it can move frames.

use super::wifi_sta::{WifiHw, WifiSta};
use core::sync::atomic::{AtomicBool, Ordering};

/// A scan or a join is in progress (set by `poll`).  While it is, the main
/// loop polls the network about every millisecond in place of the 50 ms
/// service period: every step of a join is one frame the AP sends once
/// its MAC has our ACK, and the RX ring also takes an entry per PPDU on
/// the air (board 2026-12-19: joins failed at a different step each time,
/// `wifi scan`, which polls without a pause, always heard the AP).
static JOIN_ACTIVE: AtomicBool = AtomicBool::new(false);

/// One atomic load; no lock.
pub fn join_active() -> bool {
    JOIN_ACTIVE.load(Ordering::Relaxed)
}

/// Ethernet frame MTU (header + 1500 payload), as the wired drivers.
pub const ETH_MTU: usize = 1514;

/// Receive frame source of a radio: one 802.11 frame (no FCS) and its RSSI.
pub trait WifiRx {
    fn rx_frame(&mut self, buf: &mut [u8]) -> Option<(usize, i8)>;
}

pub struct WifiNet<H: WifiHw + WifiRx> {
    pub mac: [u8; 6],
    pub hw: H,
    pub sta: WifiSta,
    rx: [u8; 2400],
}

impl<H: WifiHw + WifiRx> WifiNet<H> {
    pub fn new(hw: H) -> Self {
        let mac = hw.mac();
        WifiNet {
            mac,
            hw,
            sta: WifiSta::new(mac),
            rx: [0; 2400],
        }
    }

    /// Advance the station: drain received frames (management frames are
    /// consumed, the first data frame for the host lands in `out`) and run
    /// timers.
    ///
    /// Frames first, timers after (2026-12-19): with the timers first, a
    /// reply already waiting in the ring when its deadline passed was
    /// counted as "no answer" and, on the last try, the join was given up
    /// with the answer unread (mac80211 runs its timeouts from a work item
    /// behind the RX path).  A data frame returns early; the caller asks
    /// again until `None`, and that call runs the timers.
    pub fn poll(&mut self, now_ms: u64, out: &mut [u8]) -> Option<usize> {
        super::wifi_trace::set_now(now_ms);
        let before = self.sta.state();
        for _ in 0..32 {
            let Some((n, rssi)) = self.hw.rx_frame(&mut self.rx) else {
                break;
            };
            if let Some(len) = self
                .sta
                .on_rx_frame(&mut self.hw, &self.rx[..n], rssi, now_ms, out)
            {
                self.trace_state(before);
                return Some(len);
            }
        }
        self.sta.tick(&mut self.hw, now_ms);
        self.hw.track(now_ms);
        self.trace_state(before);
        JOIN_ACTIVE.store(self.sta.state().joining(), Ordering::Relaxed);
        None
    }

    /// `wifi trace`: the station's state when a poll changed it.
    fn trace_state(&self, before: super::wifi_sta::State) {
        let now = self.sta.state();
        if now != before {
            super::wifi_trace::note("state", now.name());
        }
    }

    pub fn send_frame(&mut self, frame: &[u8]) -> bool {
        frame.len() <= ETH_MTU && self.sta.send_eth(&mut self.hw, frame)
    }

    /// Link "up" = associated and the 802.1X port open.
    pub fn poll_link(&mut self) -> bool {
        self.sta.is_connected()
    }
}

/// The network baked into the image by `make flash WIFI_SSID=...
/// WIFI_PASSWORD=...` (build.rs writes `[ssid_len][ssid][password]`):
/// `(ssid, password)`, an empty password = open network.  `None` = nothing
/// baked.  The password sits in the image in clear (owner decision
/// 2026-12-20).  A network saved on the device (`wifi_svc::boot_restore`,
/// 2026-12-28) replaces this join.
#[cfg(not(test))]
pub fn baked() -> Option<(&'static [u8], &'static [u8])> {
    static BLOB: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wifi_baked.bin"));
    let (&n, rest) = BLOB.split_first()?;
    let n = usize::from(n);
    if n == 0 || n > 32 || rest.len() < n {
        return None;
    }
    Some(rest.split_at(n))
}

/// The radio backend of the 5 Plus (2026-12-16, BOARD-UNVERIFIED).
#[cfg(not(test))]
pub type Radio = super::wifi_rtl8852be_radio::Radio;

/// The RTL8852BE as a `WifiNet`: power-on, firmware download, MAC/PHY
/// init, calibration, data path (`wifi_rtl8852be_radio::bring_up`; every
/// step is bounded). `None` when any step fails - `wifi hw` says which.
#[cfg(not(test))]
pub fn probe() -> Option<WifiNet<Radio>> {
    super::wifi_rtl8852be_radio::bring_up().map(WifiNet::new)
}

/// Placeholder backend type until the RTL8852BE implements `WifiHw`.
#[cfg(not(test))]
pub struct NoRadio;

#[cfg(not(test))]
impl WifiHw for NoRadio {
    fn tx_mgmt(&mut self, _frame: &[u8]) {}
    fn tx_data(&mut self, _frame: &[u8]) {}
    fn set_channel(&mut self, _ch: u8) -> bool {
        false
    }
    fn install_keys(
        &mut self,
        _k: super::wifi_sta::KeyKind,
        _id: u8,
        _key: &[u8; 16],
        _peer: [u8; 6],
    ) -> bool {
        false
    }
    fn mac(&self) -> [u8; 6] {
        [0; 6]
    }
    fn fill_random(&mut self, buf: &mut [u8]) {
        crate::kernel::rng::getrandom(buf);
    }
}

#[cfg(not(test))]
impl WifiRx for NoRadio {
    fn rx_frame(&mut self, _buf: &mut [u8]) -> Option<(usize, i8)> {
        None
    }
}

//! One station surface for the console `wifi connect` wait and the Python
//! `wlan` module (2026-12-20).  Glue: `wifi_ux` decides and words, this
//! file reads the RTL8852BE station behind the net stack (`net::with_wifi`,
//! Orange Pi 5 Plus) and drives the join.  On every other build each
//! function answers `None` and the callers keep their old path.
//!
//! No new authority: the callers keep their own gates (console: agent
//! origin refused; Python: agent origin refused + `RbacChange`).  Nothing
//! here prints or keeps a password.  BOARD-UNVERIFIED.

use super::wifi_ux::{self, Phase, Snap, Verdict};

/// The station at one moment.
#[derive(Clone, Copy)]
pub struct Info {
    pub phase: Phase,
    /// Network of the association (connected only): name, access point,
    /// channel, signal and the security in use.
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8,
    pub security: &'static str,
    /// `wifi_sta::Loss::as_str` of the last ended attempt.
    pub loss: Option<&'static str>,
    pub reconnects: u32,
    pub not_found: u32,
    pub mac: [u8; 6],
}

impl Info {
    pub fn ssid(&self) -> &[u8] {
        &self.ssid[..usize::from(self.ssid_len)]
    }
}

/// One network of a scan.
#[derive(Clone, Copy)]
pub struct Seen {
    pub ssid: [u8; 32],
    pub ssid_len: u8,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8,
    /// `wlan.SEC_*`: 0 open (also Enhanced Open), 1 WEP/TKIP (refused),
    /// 3 WPA2, 4 WPA3, 5 WPA2/WPA3, 6 enterprise.
    pub security: u8,
}

/// How a wait ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Online,
    NoAddress,
    /// With `wifi_ux::why`'s key (`Loss::as_str` or `"not-found"`).
    Failed(&'static str),
    TimedOut,
}

/// The stack holds an address that leaves the link: DHCP or static, never
/// the self-assigned 169.254 one.
pub fn has_address() -> bool {
    use super::net_route::ConfigSource;
    matches!(
        super::net::ipv4_config_source(),
        ConfigSource::Dhcp | ConfigSource::Static | ConfigSource::BuildDefault
    )
}

#[cfg(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    feature = "wifi-rtl8852be"
))]
mod imp {
    use super::{Info, Phase, Seen};
    use crate::drivers::wifi_frame::Security;
    use crate::drivers::wifi_net::WifiNet;
    use crate::kernel::net;

    pub fn info() -> Option<Info> {
        net::with_wifi(|w, _| {
            let st = w.sta.status();
            let mut i = Info {
                phase: Phase::from_state_name(st.state.name()),
                ssid: [0; 32],
                ssid_len: 0,
                bssid: [0; 6],
                channel: 0,
                rssi: 0,
                security: "",
                loss: st.last_loss.map(|(l, _)| l.as_str()),
                reconnects: st.stats.reconnects,
                not_found: st.stats.not_found,
                mac: w.mac,
            };
            if let Some(b) = st.bss {
                let s = b.ssid();
                let n = s.len().min(32);
                i.ssid[..n].copy_from_slice(&s[..n]);
                i.ssid_len = n as u8;
                i.bssid = b.bssid;
                i.channel = b.channel;
                i.rssi = b.rssi;
                i.security = st.akm.map_or("open", |a| a.name());
            }
            i
        })
    }

    pub fn connect(ssid: &[u8], pass: &[u8], wpa3_only: bool) -> Option<bool> {
        net::with_wifi(|w, now| {
            let WifiNet { sta, hw, .. } = w;
            if wpa3_only {
                sta.connect_wpa3_only(hw, ssid, pass, now)
            } else {
                sta.connect(hw, ssid, pass, now)
            }
        })
    }

    pub fn disconnect() -> Option<()> {
        net::with_wifi(|w, _| {
            let WifiNet { sta, hw, .. } = w;
            sta.disconnect(hw);
        })
    }

    fn sec_code(s: Security) -> u8 {
        match s {
            Security::Open | Security::OpenOwe | Security::Owe => 0,
            Security::Legacy => 1,
            Security::Wpa2Psk => 3,
            Security::Wpa3Sae => 4,
            Security::Wpa2Wpa3 => 5,
            Security::Wpa2Enterprise | Security::Wpa3Enterprise | Security::Enterprise => 6,
            Security::Unsupported => 7,
        }
    }

    /// Walk every channel (8 s at most; refused while joined or joining,
    /// the last results are given then) and hand each network to `f`.
    pub fn scan(f: &mut dyn FnMut(&Seen)) -> Option<usize> {
        let started = net::with_wifi(|w, now| {
            let WifiNet { sta, hw, .. } = w;
            sta.start_scan(hw, now)
        })?;
        if started {
            let t0 = net::now_ms();
            while net::now_ms().saturating_sub(t0) < 8000 {
                net::poll();
                if net::with_wifi(|w, _| w.sta.scan_done()) != Some(false) {
                    break;
                }
            }
        }
        net::with_wifi(|w, _| {
            let mut n = 0;
            for b in w.sta.scan_results() {
                let mut s = Seen {
                    ssid: [0; 32],
                    ssid_len: 0,
                    bssid: b.bssid,
                    channel: b.channel,
                    rssi: b.rssi,
                    security: sec_code(b.security()),
                };
                let name = b.ssid();
                let len = name.len().min(32);
                s.ssid[..len].copy_from_slice(&name[..len]);
                s.ssid_len = len as u8;
                f(&s);
                n += 1;
            }
            n
        })
    }
}

#[cfg(not(all(
    feature = "board-orangepi-5-plus",
    not(feature = "net-gmac-rk3588"),
    feature = "wifi-rtl8852be"
)))]
mod imp {
    use super::{Info, Seen};
    pub fn info() -> Option<Info> {
        None
    }
    pub fn connect(_ssid: &[u8], _pass: &[u8], _wpa3_only: bool) -> Option<bool> {
        None
    }
    pub fn disconnect() -> Option<()> {
        None
    }
    pub fn scan(_f: &mut dyn FnMut(&Seen)) -> Option<usize> {
        None
    }
}

pub use imp::{connect, disconnect, info, scan};

/// The wait for a join started by `connect`, one pass at a time so that
/// the caller owns the console (or the script) between passes.  Each
/// `pass` runs the net stack, the link monitor and the DHCP client
/// (`netcfg::poll`) and ends on `wifi_ux::verdict`.  The DHCP discover is a blocking
/// exchange of a few seconds, as in the main loop; a nested pump never
/// runs it, which is why a script cannot simply sleep until the address
/// comes.
pub struct Waiter {
    first: Info,
    t0: u64,
    shown: Phase,
    connected_at: Option<u64>,
}

impl Waiter {
    /// `None` without the station.
    pub fn new() -> Option<Waiter> {
        Some(Waiter {
            first: info()?,
            t0: super::net::now_ms(),
            shown: Phase::Idle,
            connected_at: None,
        })
    }

    pub fn elapsed_ms(&self) -> u64 {
        super::net::now_ms().saturating_sub(self.t0)
    }

    /// One pass: the phase just entered (with the station's state, for the
    /// caller's line) and the outcome once there is one.
    pub fn pass(&mut self) -> (Option<(Phase, Info)>, Option<Outcome>) {
        super::net::poll();
        crate::drivers::wdt::pet();
        let now = super::net::now_ms();
        let Some(i) = info() else {
            return (None, Some(Outcome::TimedOut));
        };
        let entered = (i.phase != self.shown).then(|| {
            self.shown = i.phase;
            (i.phase, i)
        });
        if i.phase == Phase::Connected {
            self.connected_at.get_or_insert(now);
        } else {
            self.connected_at = None;
        }
        // The link monitor and the DHCP client, as the main loop runs
        // them.  The monitor is what moves the stack from Ethernet to the
        // radio (`DualNic::poll_link`, debounced over a few 1 s samples).
        // Until 2026-12-20 this wait ran the DHCP client alone: the stack
        // stayed on the cable-less Ethernet port for the whole wait, every
        // discover went there, and the lease came seconds after the wait
        // had given up (two board runs).
        super::netcfg::poll();
        let ended = i.reconnects.wrapping_sub(self.first.reconnects);
        let unheard = i.not_found.wrapping_sub(self.first.not_found);
        let snap = Snap {
            phase: i.phase,
            attempts_ended: ended.saturating_add(unheard),
            has_address: has_address(),
            elapsed_ms: now.saturating_sub(self.t0),
            connected_ms: self.connected_at.map_or(0, |c| now.saturating_sub(c)),
        };
        let out = match wifi_ux::verdict(&snap) {
            Verdict::Wait => None,
            Verdict::Online => Some(Outcome::Online),
            Verdict::NoAddress => Some(Outcome::NoAddress),
            Verdict::TimedOut => Some(Outcome::TimedOut),
            Verdict::Failed => Some(Outcome::Failed(if ended == 0 {
                "not-found"
            } else {
                i.loss.unwrap_or("")
            })),
        };
        (entered, out)
    }
}

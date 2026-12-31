//! One station surface for the console `wifi connect` wait and the Python
//! `wlan` module (2026-12-20).  Glue: `wifi_ux` decides and words, this
//! file reads the RTL8852BE station behind the net stack (`net::with_wifi`,
//! Orange Pi 5 Plus) and drives the join.  On every other build each
//! function answers `None` and the callers keep their old path.
//!
//! No new authority: the callers keep their own gates (console: agent
//! origin refused; Python: agent origin refused + `RbacChange`).  Nothing
//! here prints a password.  Since 2026-12-28 a network TYPED at the console
//! is saved once it is joined and joined again at every boot (second half
//! of this file); a script's join is not.  BOARD-UNVERIFIED.

use super::audit::{audit_log, AuditAction, AuditResult};
use super::fs;
use super::wifi_saved::{self, Network};
use super::wifi_ux::{self, Phase, Snap, Verdict};
use alloc::vec::Vec;
use spin::Mutex;
use zeroize::Zeroize;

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

pub use imp::{info, scan};

/// The network typed last, until it is joined and saved.
static PENDING: Mutex<Option<Network>> = Mutex::new(None);

/// Passwords used since the restart (`wifi_saved::UsedPasswords`).
static USED: Mutex<wifi_saved::UsedPasswords> = Mutex::new(wifi_saved::UsedPasswords::new());

/// Does one of these texts hold a Wi-Fi password this device used since the
/// restart?  Asked by `llm_remote::may_leave` before anything is sent.
pub fn password_in(parts: &[&[u8]]) -> bool {
    USED.lock().holds(parts)
}

/// A password typed on a build whose radio is not behind this file (5B,
/// QEMU): it counts as used too (2026-12-30, found by `make
/// test-remote-no-password`; it went to the remote model before).
pub fn note_password(pass: &[u8]) {
    USED.lock().note(pass);
}

/// Start a join that lasts until the next restart (a script's).
pub fn connect(ssid: &[u8], pass: &[u8], wpa3_only: bool) -> Option<bool> {
    USED.lock().note(pass);
    drop_pending();
    imp::connect(ssid, pass, wpa3_only)
}

/// Start the join of a network the operator typed: `save_if_joined` keeps it
/// for the next boots once the join worked.
pub fn connect_and_save(ssid: &[u8], pass: &[u8], wpa3_only: bool) -> Option<bool> {
    let started = connect(ssid, pass, wpa3_only);
    if started == Some(true) {
        *PENDING.lock() = Network::new(ssid, pass, wpa3_only);
    }
    started
}

/// Leave the network.  A saved one stays saved (`forget` removes it).
pub fn disconnect() -> Option<()> {
    drop_pending();
    imp::disconnect()
}

/// The next join is not one to save (another kind of join was started).
pub fn drop_pending() {
    *PENDING.lock() = None;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Saved {
    /// Joined again at the next boot.
    Yes,
    /// This image's file system does not outlive a restart.
    NotKept,
    /// The file could not be written.
    Failed,
}

impl Saved {
    pub fn line(self) -> &'static str {
        match self {
            Saved::Yes => "wifi: network saved; the board joins it again after every restart (`wifi forget` removes it)",
            Saved::NotKept => "wifi: network NOT saved: files on this device do not outlive a restart (`fs key` shows the key in use)",
            Saved::Failed => "wifi: network NOT saved: the file could not be written; type `wifi connect` again after a restart",
        }
    }
}

/// Save the typed network once the station is joined to it.  `None` =
/// nothing to do.  Writes a file, so only from the console's own commands
/// and the main loop, never from a pump.
pub fn save_if_joined() -> Option<Saved> {
    // The main loop asks at every pass: one lock when nothing waits.
    let net = {
        let mut g = PENDING.lock();
        let p = g.as_ref()?;
        let i = info()?;
        if !wifi_saved::save_now(&p.ssid, i.phase == Phase::Connected, i.ssid()) {
            return None;
        }
        g.take()?
    };
    if !fs::files_survive_restart() {
        return Some(Saved::NotKept);
    }
    // The same network again: no write, no audit row.
    if load().is_some_and(|old| old == net) {
        return Some(Saved::Yes);
    }
    let mut text = net.encode().into_bytes();
    if let Ok(None) = fs::resolve_path("/etc/agentic") {
        let _ = fs::create_dir_path("/etc/agentic");
    }
    let ok = fs::upsert_file_path(wifi_saved::PATH, &text).is_ok();
    text.zeroize();
    audit_saved(b"save", ok);
    Some(if ok { Saved::Yes } else { Saved::Failed })
}

fn load() -> Option<Network> {
    let mut buf = [0u8; wifi_saved::FILE_MAX];
    let net = fs::read_file_path(wifi_saved::PATH, &mut buf)
        .ok()
        .and_then(|n| Network::decode(buf.get(..n)?));
    buf.zeroize();
    net
}

/// Name of the saved network, for `wifi status`.
pub fn saved_ssid() -> Option<Vec<u8>> {
    load().map(|n| n.ssid.clone())
}

/// `wifi forget`: remove the saved network.  `Ok(false)` = none was saved.
/// The present connection stays.
pub fn forget() -> Result<bool, ()> {
    // A join still under way must not be saved after this.
    drop_pending();
    let r = match fs::delete_path(wifi_saved::PATH) {
        Ok(()) => Ok(true),
        Err(fs::FsError::NotFound) => return Ok(false),
        Err(_) => Err(()),
    };
    audit_saved(b"forget", r.is_ok());
    r
}

/// Boot, with the file system mounted and the radio up: start the join of
/// the saved network.  It wins over one baked into the image, because it was
/// typed later.  The station keeps trying, so an access point that comes up
/// after the board is joined too.
pub fn boot_restore() {
    if info().is_none() {
        return;
    }
    match load() {
        Some(n) => {
            USED.lock().note(&n.pass);
            if imp::connect(&n.ssid, &n.pass, n.wpa3_only) == Some(true) {
                super::console_log::status_note("nexusai: wifi: joining the saved network");
            }
        }
        // There, but damaged: say so once, never half-use it.
        None => {
            if matches!(fs::resolve_path(wifi_saved::PATH), Ok(Some(_))) {
                super::console_log::status_note(
                    "nexusai: wifi: the saved network could not be read; type `wifi connect` again",
                );
            }
        }
    }
}

/// A fixed word only: the hash of a name or password would let a reader of
/// the log test guesses.
fn audit_saved(what: &[u8], ok: bool) {
    audit_log(
        0,
        AuditAction::ConfigChange,
        "wifi/saved",
        if ok {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        super::crypto::crc32(what),
    );
}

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

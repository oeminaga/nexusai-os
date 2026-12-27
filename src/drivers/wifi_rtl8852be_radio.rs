// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852BE as the station layer's radio (2026-12-16, BOARD-UNVERIFIED).
//!
//! Glue only: `rtw89_io::{Io, H2c}` over the BAR and the CH12 H2C path of
//! `wifi_rtl8852be_fwdl`, and `wifi_sta::WifiHw` + `wifi_net::WifiRx` over
//! its polled data path. `bring_up` is the rtw89 start order for one
//! station: power-on + eFuse (`wifi_rtl8852be::probe`), firmware download
//! (inside probe), `rtw8852b_phy::mac_init`, `phy_init` (RFE type from
//! eFuse, chip cut, tables from the firmware file's elements, channel 1),
//! `start_data_path`. `phy_init` runs the init calibrations on channel 1
//! (`rfk_init`); each later channel gets `rf_calibrate` via `set_channel`.
//! The stage reached and the error are kept for `wifi hw`.
//!
//! Association (2026-12-16, BOARD-UNVERIFIED): `set_chan` tunes 20/40/80
//! MHz through `rtw8852b_phy::set_chan`; `on_assoc` sends rtw89's order
//! (port + addr CAM with BSSID/AID, assoc CMAC table, join info, RA
//! command); RX Block Ack sessions go to the BA CAM; a TX Block Ack
//! session turns on A-MPDU in the TX descriptor; the firmware's RA report
//! gives the TX rate for `wifi status`.
//!
//! TX power (2026-12-16, BOARD-UNVERIFIED): by-rate and regulatory limit
//! tables from the firmware file for the board's RFE type, the regulation
//! from the eFuse country code (`rtw8852b_txpwr`), written on every tune.
//! If the tables cannot be built the fixed power of `rtw8852b_phy` stays.
//!
//! Keys stay in software (`install_keys` -> false): the station layer's
//! CCMP.  (The note that TX power is the fixed value of `rtw8852b_phy` was
//! stale since the tables above landed; the fixed value is only the
//! fallback when they cannot be built.)
//!
//! Station life cycle against rtw89 (2026-12-20, BOARD-UNVERIFIED):
//! `pre_auth` = `BSS_CHANGED_BSSID` (BSSID CAM before authentication);
//! `on_assoc` = `rtw89_core_sta_link_assoc` in its order (assoc CMAC table,
//! join info, CAM, RA command with the CSI block, beamformee setup), then
//! EDCA (`rtw89_ops_conf_tx`) and the port update of
//! `__rtw89_ops_bss_link_assoc`; `tx_flush` = `rtw89_ops_flush` for the
//! management queue; `on_disassoc` = packet drop, bounded wait for the
//! release reports, `rtw89_core_sta_link_disconnect`, then the idle port.
//! `tick` is the 2 s `rtw89_track_work`: the RA update is in it, the
//! other trackers are hooks (`TrackHooks`) nobody fills yet.

use crate::drivers::rtw8852b_elm as elm;
use crate::drivers::rtw8852b_mac::{self as mac, StaVif};
use crate::drivers::rtw8852b_phy::track;
use crate::drivers::rtw8852b_phy::{self as phy, PhyError};
use crate::drivers::rtw8852b_rfk::{self as rfk, RfkState, TxpwrTrack};
use crate::drivers::rtw8852b_txpwr as txpwr;
use crate::drivers::rtw89_io::{H2c, H2cError, Io};
use crate::drivers::rtw89_sta as sta;
use crate::drivers::wifi_ht as ht;
use crate::drivers::wifi_net::WifiRx;
use crate::drivers::wifi_rtl8852be as chip;
use crate::drivers::wifi_rtl8852be::{delay_us, Mmio};
use crate::drivers::wifi_rtl8852be_fwdl as fwdl;
use crate::drivers::wifi_sta::{AssocInfo, KeyKind, WifiHw};

/// MMIO + CH12 H2C, the transport `rtw8852b_phy` runs on.
pub struct Bus {
    m: Mmio,
}

impl Io for Bus {
    fn r32(&mut self, a: u32) -> u32 {
        self.m.r32(a as usize)
    }
    fn w32(&mut self, a: u32, v: u32) {
        self.m.w32(a as usize, v);
    }
    fn r16(&mut self, a: u32) -> u16 {
        self.m.r16(a as usize)
    }
    fn w16(&mut self, a: u32, v: u16) {
        self.m.w16(a as usize, v);
    }
    fn r8(&mut self, a: u32) -> u8 {
        self.m.r8(a as usize)
    }
    fn w8(&mut self, a: u32, v: u8) {
        self.m.w8(a as usize, v);
    }
    fn udelay(&mut self, us: u32) {
        delay_us(u64::from(us));
    }
}

/// The H2C transport needs no state of its own (the rings live in fwdl).
pub struct FwCmd;

impl H2c for FwCmd {
    fn send(
        &mut self,
        cat: u8,
        class: u8,
        func: u8,
        rack: bool,
        dack: bool,
        payload: &[u8],
    ) -> Result<(), H2cError> {
        if fwdl::h2c_send(cat, class, func, rack, dack, payload) {
            Ok(())
        } else {
            Err(H2cError)
        }
    }
}

/// How far `bring_up` got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    NotRun,
    Probe,
    Firmware,
    Tables,
    MacInit,
    PhyInit,
    DataPath,
    Up,
}

#[derive(Clone, Copy, Debug)]
pub enum UpError {
    Probe(chip::HwError),
    Firmware,
    Tables,
    Phy(PhyError),
    DataPath,
}

#[derive(Clone, Copy)]
struct UpState {
    /// `wifi phy`: tracker runs, where the power-track table came from,
    /// whether the PHY-capability eFuse block was read.
    track_runs: u32,
    trk_from_fw: bool,
    phycap_read: bool,
    stage: Stage,
    err: Option<UpError>,
    rfe: u8,
    cv: u8,
    channel: u8,
    center: u8,
    bw_mhz: u16,
    /// Regulation in force: alpha2, TX power rule of the current band,
    /// country from the eFuse, map from the firmware.
    regd: [u8; 2],
    regd_rule: u8,
    regd_programmed: bool,
    regd_from_fw: bool,
    /// MCS0 1SS power on the current channel, 0.5 dB steps (None = fixed).
    txpwr_half_db: Option<i8>,
    txpwr_err: Option<txpwr::TxpwrError>,
    h2c_fail: u32,
    /// RA commands of the 2 s tick, and the raw RSSI of the last one.
    ra_updates: u32,
    ra_rssi_raw: u8,
    /// Last link down: data frames the firmware reported after the packet
    /// drop, and those reclaimed without any report.
    down_left: u32,
    down_reclaimed: u32,
    /// `check_data_stall`: how often, frames still unreported after the
    /// drop, and the registers at the last one (order as printed).
    stalls: u32,
    stall_left: u32,
    stall_regs: [u32; 14],
    /// `set_chan` calls that reused the calibration of the same channel.
    cal_reused: u32,
    bacam_full: u32,
    tables_found: u32,
    ms: u64,
    rfk_fail: u32,
    /// Scan retunes done without calibration.
    scan_hops: u32,
    /// After the last calibration: DACK done, DACK timeouts (addck, dadck,
    /// msbk per path), IQK runs and IQK failures.
    dack_done: bool,
    dack_to: u8,
    iqk_times: u32,
    iqk_fail: u32,
}

static mut UP: UpState = UpState {
    track_runs: 0,
    trk_from_fw: false,
    phycap_read: false,
    stage: Stage::NotRun,
    err: None,
    rfe: 0,
    cv: 0,
    channel: 0,
    center: 0,
    bw_mhz: 20,
    regd: *b"--",
    regd_rule: 0,
    regd_programmed: false,
    regd_from_fw: false,
    txpwr_half_db: None,
    txpwr_err: None,
    h2c_fail: 0,
    ra_updates: 0,
    ra_rssi_raw: 0,
    down_left: 0,
    down_reclaimed: 0,
    stalls: 0,
    stall_left: 0,
    stall_regs: [0; 14],
    cal_reused: 0,
    bacam_full: 0,
    tables_found: 0,
    ms: 0,
    rfk_fail: 0,
    scan_hops: 0,
    dack_done: false,
    dack_to: 0,
    iqk_times: 0,
    iqk_fail: 0,
};

fn up() -> &'static mut UpState {
    // Safety: single-threaded init / console path.
    unsafe { &mut *core::ptr::addr_of_mut!(UP) }
}

pub struct Radio {
    bus: Bus,
    h2c: FwCmd,
    mac: [u8; 6],
    rfk: RfkState,
    channel: u8,
    vif: StaVif,
    bacam: sta::BaCam,
    /// TX Block Ack buffer size for TID 0 (0 = no A-MPDU).
    tx_agg: u16,
    /// By-rate / limit tables and the regulation (None = fixed power).
    txpwr: Option<txpwr::Tables>,
    /// A scan is running (`scan_filter(true)` .. `scan_filter(false)`).
    scanning: bool,
    /// RX DCK + IQK were run for `channel` (false after a scan hop).
    calibrated: bool,
    /// Band of the last calibration (true = 2.4 GHz).
    cal_2g: bool,
    /// The operating channel the last `set_chan` calibrated for (primary,
    /// centre, rtw89 bandwidth) and when; `None` once any other
    /// calibration ran.  A re-join to the same channel within
    /// `RECAL_MAX_MS` retunes without the RF calibrations.
    cal_op: Option<(u8, u8, u32)>,
    cal_ms: u64,
    /// The association in force (what the RA update and the disconnect
    /// need again).
    link: Option<Link>,
    /// BSS values the station logic may supply before `on_assoc`.
    bss: BssParams,
    /// EDCA per firmware AC: (AIFSN, CWmin, CWmax, TXOP in 32 us).
    edca: [(u8, u16, u16, u16); 4],
    last_track_ms: u64,
    /// Gain table, eFuse receive offsets, power trim and the tracking
    /// loops' state (`rtw8852b_phy::PhyState`).
    ps: phy::PhyState,
}

/// What `on_assoc` keeps of the association.
#[derive(Clone, Copy)]
struct Link {
    peer: ht::PeerCaps,
    op: ht::OpChan,
    /// The assoc CMAC table as sent: rtw89 sends the same one again on
    /// disconnect (`rtw89_core_sta_link_disconnect`).
    cmac: [u8; 68],
    /// Beacon RSSI at association on the raw scale, used until the first
    /// PPDU addressed to this station gives `avg_rssi`.
    rssi_raw: u8,
}

/// `bss_conf` values rtw89 gets from mac80211 and `AssocInfo` does not
/// carry.  Defaults: values not known (the port then uses a 100 TU beacon
/// interval as rtw89 does for 0, BSS colour 0, long slot on 2.4 GHz).
#[derive(Clone, Copy, Debug, Default)]
pub struct BssParams {
    /// Beacon interval in TU, 0 = not known.
    pub bcn_int: u16,
    /// DTIM period, 0 = not known.
    pub dtim_period: u8,
    /// HE BSS colour (HE Operation element), 0 = none.
    pub bss_color: u8,
    /// ERP short slot time (capability bit 10); `None` = long on 2.4 GHz.
    /// 5 GHz always uses the 9 us slot.
    pub short_slot: Option<bool>,
}

/// `RTW89_TRACK_WORK_PERIOD` (2 s).
const TRACK_PERIOD_MS: u64 = 2000;
/// A calibration older than this is not reused for a re-join (the RF
/// drifts with temperature; rtw89 recalibrates at every station add, so
/// any reuse is this port's shortcut - one minute is a guess, unmeasured).
const RECAL_MAX_MS: u64 = 60_000;

/// RAM-only A/B switches for board runs (`wifi opt`).
///
/// The 2 s trackers are OFF by default since 2026-12-20 - not rtw89's
/// behaviour, which runs them all.  First board link with them on: joined
/// at HE-MCS 9 2SS 80 MHz, then no unicast data from the AP and a TX rate
/// down at MCS 3 1SS 20 MHz within seconds; with `wifi opt track off` the
/// same join pinged the gateway in 13-28 ms and kept its rate.  Which
/// tracker does it is not known yet (`wifi opt track-<name> on`, one at a
/// time); each goes back on when a board run shows it harmless.
static TRACK_SEL: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// The trackers while NOT joined run as before (2026-12-21).  The image
/// that switched them off altogether failed two joins in a row on the
/// board ("no answer", then no SAE confirm) where every earlier image -
/// trackers running from boot until the join - had joined each time; the
/// one run with working data had them running until just before its
/// join.  So: all of them while idle, none (`TRACK_SEL`) while joined.
/// That the idle ticks are what the join needs is an inference from those
/// runs, not a measurement; `wifi opt track-idle off` is the check.
static TRACK_IDLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// `wifi opt track-idle on|off`.
pub fn set_track_idle(on: bool) {
    TRACK_IDLE.store(on, core::sync::atomic::Ordering::Relaxed);
}
pub fn track_idle() -> bool {
    TRACK_IDLE.load(core::sync::atomic::Ordering::Relaxed)
}
/// `wifi opt 1ss on|off` (2026-12-21, DEFAULT ON, RAM-only): the rate
/// mask sent at the join and by every 2 s update keeps one spatial
/// stream (`sta::limit_one_stream`).  Takes effect at the next join or
/// 2 s update.  Default on because the board's own transmit test heard
/// every one-stream rate and no two-stream MCS 15 frame, while `wifi hw`
/// showed 12 of 31 data frames unacknowledged at HE-MCS 9 NSS 2 (ARP to
/// the gateway unanswered).  Whether one stream fixes the data path is
/// board-unverified; `wifi opt 1ss off` is the way back.
static ONE_STREAM: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);
pub fn set_one_stream(on: bool) {
    ONE_STREAM.store(on, core::sync::atomic::Ordering::Relaxed);
}
/// True when data must use one stream: the switch, or a firmware PHY
/// capability report of one transmit stream (`hal->tx_nss` = 1, which
/// Linux's rate mask and `ss_num` follow).
pub fn one_stream() -> bool {
    ONE_STREAM.load(core::sync::atomic::Ordering::Relaxed) || hw_tx_nss() == 1
}

/// The firmware's PHY capability report (2026-12-21): raw C2H words and
/// whether it came, for `wifi hw`; the transmit streams it allows
/// (`hal->tx_nss`, 2 until a report says otherwise) and Linux's TX path
/// diversity flag (`hal->tx_path_diversity`, 1T2R modules).
static PHYCAP_RAW: [core::sync::atomic::AtomicU32; 4] =
    [const { core::sync::atomic::AtomicU32::new(0) }; 4];
static PHYCAP_OK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static HW_TX_NSS: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(2);
static TX_DIV: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static TX_DIV_SWITCHES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
pub fn hw_tx_nss() -> u8 {
    HW_TX_NSS.load(core::sync::atomic::Ordering::Relaxed)
}
/// `wifi hw`: (report came, decoded report, TX path diversity, current
/// antenna_tx bits (0 = A+B), diversity switches).
pub fn phycap_report() -> (bool, Option<mac::PhyCap>, bool, u8, u32) {
    use core::sync::atomic::Ordering::Relaxed;
    let w = [0, 1, 2, 3].map(|i| PHYCAP_RAW[i].load(Relaxed));
    let ok = PHYCAP_OK.load(Relaxed);
    (
        ok,
        if ok { mac::parse_phycap(w) } else { None },
        TX_DIV.load(Relaxed),
        mac::antenna_tx(),
        TX_DIV_SWITCHES.load(Relaxed),
    )
}

/// `rtw89_mac_setup_phycap_part0`: ask the firmware, apply its answer.
/// No answer = the chip's values (2 streams, both paths), as before.
fn setup_phycap(bus: &mut Bus) {
    use core::sync::atomic::Ordering::Relaxed;
    let mut ctr = (0u8, 0u8);
    let Some(w) = mac::read_phycap(bus, &mut ctr) else {
        return;
    };
    for (i, v) in w.iter().enumerate() {
        PHYCAP_RAW[i].store(*v, Relaxed);
    }
    let Some(c) = mac::parse_phycap(w) else {
        return;
    };
    PHYCAP_OK.store(true, Relaxed);
    let (nss, ant, div) = mac::antenna_plan(&c);
    HW_TX_NSS.store(nss, Relaxed);
    mac::set_antenna_tx(ant);
    TX_DIV.store(div, Relaxed);
}
static CAL_REUSE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `wifi opt track on|off`: every tracker (thermal / DPK, environment
/// monitor, DIG, CFO, EDCCA).  The rate-adaptation update always runs.
pub fn set_track(on: bool) {
    TRACK_SEL.store(
        if on { track::TRK_ALL } else { 0 },
        core::sync::atomic::Ordering::Relaxed,
    );
}
/// `wifi opt track-<name> on|off`: one tracker (`track::TRK_NAMES`).
/// `false` for an unknown name.
pub fn set_track_one(name: &str, on: bool) -> bool {
    let Some((_, bit)) = track::TRK_NAMES.iter().find(|(n, _)| *n == name) else {
        return false;
    };
    let _ = TRACK_SEL.fetch_update(
        core::sync::atomic::Ordering::Relaxed,
        core::sync::atomic::Ordering::Relaxed,
        |v| Some(if on { v | bit } else { v & !bit }),
    );
    true
}
/// The trackers that run (`track::TRK_*` bits).
pub fn track_sel() -> u8 {
    TRACK_SEL.load(core::sync::atomic::Ordering::Relaxed)
}
/// `wifi opt cal-reuse on|off`: a re-join to the channel calibrated less
/// than a minute ago skips the RF calibrations (not rtw89's behaviour).
pub fn set_cal_reuse(on: bool) {
    CAL_REUSE.store(on, core::sync::atomic::Ordering::Relaxed);
}
pub fn opts() -> (bool, bool) {
    (
        track_sel() != 0,
        CAL_REUSE.load(core::sync::atomic::Ordering::Relaxed),
    )
}

/// EDCA defaults as (AIFSN, CWmin, CWmax, TXOP) indexed by firmware AC.
const fn edca_default() -> [(u8, u16, u16, u16); 4] {
    let d = mac::EDCA_DEFAULT;
    let mut o = [(0u8, 0u16, 0u16, 0u16); 4];
    let mut i = 0;
    while i < 4 {
        o[d[i].0 as usize] = (d[i].1, d[i].2, d[i].3, d[i].4);
        i += 1;
    }
    o
}

/// MAC id of the one station (`rtw8852b_mac` port 0 / macid 0).
const MACID: u8 = 0;

fn now_ms() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz().max(1);
    crate::arch::aarch64::counter_value() / (f / 1000).max(1)
}

/// Bring the chip up as a station radio. Bounded: every step below polls
/// with a fixed limit (the download's worst case is 5 tries of its
/// 400 ms waits), nothing waits for an access point.
pub fn bring_up() -> Option<Radio> {
    let t0 = now_ms();
    let r = bring_up_inner();
    let st = up();
    st.ms = now_ms().saturating_sub(t0);
    match r {
        Ok(radio) => {
            st.stage = Stage::Up;
            st.err = None;
            Some(radio)
        }
        Err(e) => {
            st.err = Some(e);
            None
        }
    }
}

/// `wifi xtal [value]`: read the crystal trim (XO, XI), or write one value
/// to both first.  RAM-only A/B against the eFuse value; `None` = the
/// serial interface did not answer.
pub fn xtal(bus: &mut Bus, set: Option<u8>) -> Option<(u8, u8)> {
    if let Some(v) = set {
        mac::write_xtal_si(bus, mac::XTAL_SI_XTAL_SC_XO, v & 0x7F, 0xFF).ok()?;
        mac::write_xtal_si(bus, mac::XTAL_SI_XTAL_SC_XI, v & 0x7F, 0xFF).ok()?;
    }
    Some((
        phy::read_xtal_si(bus, mac::XTAL_SI_XTAL_SC_XO).ok()?,
        phy::read_xtal_si(bus, mac::XTAL_SI_XTAL_SC_XI).ok()?,
    ))
}

impl Radio {
    /// `wifi xtal` (see `xtal`).
    pub fn xtal(&mut self, set: Option<u8>) -> Option<(u8, u8)> {
        xtal(&mut self.bus, set)
    }
}

/// `wifi hw`: crystal trim as bytes [before XO, before XI, now XO, now XI];
/// 0xFF = that read or write failed.
static XTAL_TRIM: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(u32::MAX);

/// `rtw89_phy_cfo_set_crystal_cap` (non-8852A branch): XO then XI through
/// the crystal serial interface, both read back.
fn xtal_trim(bus: &mut Bus, xtal_k: u8) -> u32 {
    // B_AX_XTAL_SC_MASK.
    let cap = xtal_k & 0x7F;
    let rd = |bus: &mut Bus, off: u8| phy::read_xtal_si(bus, off).unwrap_or(0xFF);
    let b_xo = rd(bus, mac::XTAL_SI_XTAL_SC_XO);
    let b_xi = rd(bus, mac::XTAL_SI_XTAL_SC_XI);
    let w1 = mac::write_xtal_si(bus, mac::XTAL_SI_XTAL_SC_XO, cap, 0xFF).is_ok();
    let w2 = mac::write_xtal_si(bus, mac::XTAL_SI_XTAL_SC_XI, cap, 0xFF).is_ok();
    let (a_xo, a_xi) = if w1 && w2 {
        (
            rd(bus, mac::XTAL_SI_XTAL_SC_XO),
            rd(bus, mac::XTAL_SI_XTAL_SC_XI),
        )
    } else {
        (0xFF, 0xFF)
    };
    u32::from_le_bytes([b_xo, b_xi, a_xo, a_xi])
}

fn bring_up_inner() -> Result<Radio, UpError> {
    let st = up();
    st.stage = Stage::Probe;
    let info = chip::probe().map_err(UpError::Probe)?;
    st.rfe = info.rfe_type;
    st.cv = info.cv;
    st.stage = Stage::Firmware;
    if !fwdl::diag().ok {
        return Err(UpError::Firmware);
    }
    st.stage = Stage::Tables;
    // AX chips have hal->aid 0 (only BE reads a chip id).
    let tables = chip::firmware()
        .and_then(|f| elm::collect(f, 0).ok())
        .ok_or(UpError::Tables)?;
    st.tables_found = tables.found;
    let mac = info.mac.unwrap_or([0x02, 0, 0, 0x88, 0x52, 0xBE]);
    let mut bus = Bus { m: Mmio(info.bar) };
    let mut h2c = FwCmd;
    // Linux reads the PHY capability report before the MAC init sends
    // the default CMAC table (which carries the TX path).
    setup_phycap(&mut bus);
    st.stage = Stage::MacInit;
    phy::mac_init(&mut bus, &mut h2c, &StaVif::new(mac)).map_err(UpError::Phy)?;
    st.stage = Stage::PhyInit;
    let mut rfk = RfkState::default();
    // What the calibrations read from the chip (2026-12-20,
    // BOARD-UNVERIFIED): the eFuse TSSI / thermal values, the firmware's
    // power-tracking element (`rtw89_fw_recognize_txpwr_from_elm`, else
    // the chip's built-in table) and the cut version.
    rfk.efuse = info.rfk_efuse;
    rfk.trk = tables
        .txpwr_trk
        .and_then(|e| TxpwrTrack::from_element(&e.prefix, e.body))
        .unwrap_or(TxpwrTrack::DEFAULT);
    st.trk_from_fw = rfk.trk != TxpwrTrack::DEFAULT;
    rfk.cv = info.cv;
    let mut ps = phy::PhyState::new();
    ps.gain_efuse = info.gain_efuse;
    ps.phycap = info.phycap;
    st.phycap_read = info.phycap_read;
    let ch = 1;
    phy::phy_init_with(
        &mut bus,
        &mut h2c,
        &tables,
        info.rfe_type,
        info.cv,
        ch,
        &mut rfk,
        &mut ps,
    )
    .map_err(UpError::Phy)?;
    st.channel = ch;
    note_rfk(&rfk);
    // `rtw89_phy_cfo_init` -> `rtw89_phy_cfo_set_crystal_cap(efuse xtal_cap,
    // force)`: the board's crystal trim from the eFuse.  It was read and
    // printed but never written (2026-12-19), so the reference ran at the
    // power-on trim: slow DSSS frames tolerate that carrier / sampling
    // offset, and on the board half of all unicast frames - EAPOL at the
    // lowest rate included - went unacknowledged a metre from the AP.
    // No CFO tracking follows (the trim stays at the eFuse value).
    let trim = xtal_trim(&mut bus, info.xtal_k);
    XTAL_TRIM.store(trim, core::sync::atomic::Ordering::Relaxed);
    // The CFO tracker may move the crystal only from a value that was
    // really written (`rtw89_phy_cfo_init` state).
    if trim.to_le_bytes()[2] != 0xFF {
        ps.xtal_cap = Some(info.xtal_k & 0x7F);
        track::cfo_init(&mut ps.track.cfo, ps.xtal_cap);
    }
    // TX power tables for this RFE type (`rtw89_fw_recognize_txpwr_from_elm`)
    // and the eFuse country (`rtw89_regd_init_hint`).
    let tp = chip::firmware()
        .and_then(|f| elm::elements(f).ok())
        .map(|it| {
            txpwr::Tables::build(
                it.map(|e| (e.id, e.aid, e.prefix, e.body)),
                0,
                info.rfe_type,
                info.country,
            )
        });
    let txpwr = match tp {
        Some(Ok(t)) => {
            st.regd = t.regd.alpha2;
            st.regd_programmed = t.programmed;
            st.regd_from_fw = t.regd_from_fw;
            Some(t)
        }
        Some(Err(e)) => {
            st.txpwr_err = Some(e);
            None
        }
        None => None,
    };
    if let Some(t) = &txpwr {
        apply_txpwr(&mut bus, t, &phy::Chan::bw20(ch));
    }
    // rtw89_core_start after the PHY: `rtw89_mac_update_rts_threshold`
    // (never written before 2026-12-20: the MAC ran with the reset RTS
    // length / time thresholds) and the WL-side coex priority masks of
    // `rtw89_btc_init_cfg` (`set_wl_pri` TX_RESP and BEACON) that the
    // WL-only setup left out.
    mac::update_rts_threshold(&mut bus);
    mac::coex_wl_pri(&mut bus);
    st.stage = Stage::DataPath;
    fwdl::start_data_path().map_err(|_| UpError::DataPath)?;
    // `rtw89_fw_h2c_fw_log(rtwdev, false)` (core_start, after hci_start).
    if mac::fw_log_off(&mut h2c).is_err() {
        st.h2c_fail += 1;
    }
    fwdl::set_tx_cfg(fwdl::TxCfg::NONE);
    Ok(Radio {
        bus,
        h2c,
        mac,
        rfk,
        channel: ch,
        vif: StaVif::new(mac),
        bacam: sta::BaCam::default(),
        tx_agg: 0,
        txpwr,
        scanning: false,
        calibrated: true,
        cal_2g: ch <= 14,
        cal_op: None,
        cal_ms: 0,
        link: None,
        bss: BssParams::default(),
        edca: edca_default(),
        last_track_ms: 0,
        ps,
    })
}

/// `rtw8852bx_set_txpwr` for `c` and note what was set for `wifi hw`.
fn apply_txpwr(bus: &mut Bus, t: &txpwr::Tables, c: &phy::Chan) {
    phy::set_txpwr(bus, t, c);
    let band = if c.is_2g() {
        txpwr::BAND_2G
    } else {
        txpwr::BAND_5G
    };
    let st = up();
    st.regd_rule = t.regd_get(band);
    st.txpwr_half_db = Some(t.max_half_db(band, c.bw as u8, c.channel, c.primary));
}

impl WifiHw for Radio {
    fn tx_mgmt(&mut self, frame: &[u8]) {
        let _ = fwdl::tx_mgmt(frame, self.channel > 14);
    }
    fn tx_data(&mut self, frame: &[u8]) {
        let _ = fwdl::tx_data(frame, self.channel > 14, self.tx_agg);
    }
    fn set_channel(&mut self, ch: u8) -> bool {
        if ch == self.channel && (self.calibrated || self.scanning) {
            return true;
        }
        // Scan hops retune only (2026-12-17, BOARD-UNVERIFIED): RX DCK +
        // IQK on every one of the 38 hops is the suspected reason a board
        // `wifi scan` heard 4 channels and missed a nearby network.  rtw89 calibrates when a station
        // link is added (`rtw89_core_sta_link_add` -> rfk_channel), not on
        // a scan's channel change; the operating channel is calibrated by
        // `set_chan` / the next non-scan `set_channel` before auth.
        // A hop into the other band (2026-12-20): rtw89 runs only
        // `rfk_band_changed` (= `rtw8852b_tssi_scan`) there, not the
        // calibrations - with TSSI and DPK ported a full calibration on a
        // scan hop would also take far longer than the stay.
        let calibrate = !self.scanning;
        let band_changed = (ch <= 14) != (self.channel <= 14);
        let c = phy::Chan::bw20(ch);
        let r = if calibrate {
            phy::set_chan_with(
                &mut self.bus,
                &mut self.h2c,
                &c,
                &mut self.rfk,
                &mut self.ps,
            )
        } else {
            let r = phy::set_chan_only_with(&mut self.bus, &c, &mut self.ps);
            if r.is_ok() && band_changed {
                rfk::rfk_band_changed(&mut self.bus, &mut self.rfk, &c.rf());
            }
            r
        };
        match r {
            Ok(()) => {
                self.channel = ch;
                self.calibrated = calibrate;
                if calibrate {
                    self.cal_op = None;
                    self.cal_2g = ch <= 14;
                } else {
                    up().scan_hops += 1;
                }
                if let Some(t) = &self.txpwr {
                    apply_txpwr(&mut self.bus, t, &phy::Chan::bw20(ch));
                }
                let st = up();
                st.channel = ch;
                st.center = ch;
                st.bw_mhz = 20;
                note_rfk(&self.rfk);
                true
            }
            Err(PhyError::BadChannel(_)) => false,
            Err(_) => {
                up().rfk_fail += 1;
                false
            }
        }
    }
    fn set_chan(&mut self, op: &ht::OpChan) -> bool {
        // Validate before `Chan::new`: its primary index subtracts
        // frequencies, which only holds for a valid primary/centre pair.
        let bw = op.bw as u32; // rtw89_bandwidth 20/40/80 = 0/1/2
        let probe = phy::Chan {
            channel: op.center,
            primary: op.primary,
            bw,
            pri_ch_idx: 0,
        };
        if !phy::chan_valid(&probe) {
            return false;
        }
        let c = phy::Chan::new(op.center, op.primary, bw);
        let t0 = now_ms();
        // Re-join to the channel the last join calibrated for (a retry
        // after a failed handshake, a reconnect after a deauth): tune
        // without the RF calibrations, which took the larger part of
        // `took_ms` and delayed the first authentication frame.  The
        // calibration results are register state that the scan's
        // `set_channel_only` hops in between do not rewrite (a hop that
        // does calibrate clears `cal_op`).  rtw89 itself recalibrates at
        // every `rtw89_core_sta_link_add`; this is a shortcut of this
        // port, BOARD-UNVERIFIED, bounded by `RECAL_MAX_MS`.
        let key = (op.primary, op.center, bw);
        let reuse =
            opts().1 && self.cal_op == Some(key) && t0.saturating_sub(self.cal_ms) < RECAL_MAX_MS;
        let r = if reuse {
            phy::set_chan_only_with(&mut self.bus, &c, &mut self.ps)
        } else {
            phy::set_chan_with(
                &mut self.bus,
                &mut self.h2c,
                &c,
                &mut self.rfk,
                &mut self.ps,
            )
        };
        if reuse && r.is_ok() {
            up().cal_reused += 1;
        }
        super::wifi_trace::push(
            "radio tune",
            match (r.is_ok(), reuse) {
                (true, false) => "calibrated",
                (true, true) => "calibration reused",
                _ => "FAILED",
            },
            [
                ("ch", u32::from(op.primary)),
                ("mhz", op.bw.mhz() as u32),
                ("took_ms", now_ms().saturating_sub(t0) as u32),
            ],
        );
        match r {
            Ok(()) => {
                self.channel = op.primary;
                self.calibrated = true;
                self.cal_2g = op.primary <= 14;
                if !reuse {
                    self.cal_op = Some(key);
                    self.cal_ms = now_ms();
                }
                if let Some(t) = &self.txpwr {
                    apply_txpwr(&mut self.bus, t, &c);
                }
                let st = up();
                st.channel = op.primary;
                st.center = op.center;
                st.bw_mhz = op.bw.mhz() as u16;
                note_rfk(&self.rfk);
                true
            }
            Err(PhyError::BadChannel(_)) => false,
            Err(_) => {
                up().rfk_fail += 1;
                false
            }
        }
    }
    /// `BSS_CHANGED_BSSID` (rtw89 mac80211.c `rtw89_ops_bss_info_changed`
    /// -> `rtw89_cam_bssid_changed` + `rtw89_fw_h2c_cam`): the BSSID CAM
    /// names the AP before the first authentication frame, while the port
    /// is still NO_LINK.
    fn pre_auth(&mut self, bssid: [u8; 6]) {
        self.vif.bssid = bssid;
        if mac::bssid_changed(&mut self.h2c, &self.vif).is_err() {
            up().h2c_fail += 1;
        }
    }
    fn on_assoc(&mut self, info: &AssocInfo) {
        let is_2g = info.op.primary <= 14;
        let st = up();
        // rtw89_vif_type_mapping(assoc = true).
        self.vif.bssid = info.bssid;
        self.vif.aid = info.aid;
        self.vif.net_type = mac::RTW89_NET_TYPE_INFRA;
        // `rtwvif_link->trigger = bss_conf->he_support`.
        self.vif.trigger = info.peer.he_cap.is_some() && info.op.mode == ht::PhyMode::He;
        self.vif.bss_color = self.bss.bss_color;
        self.vif.bcn_int = self.bss.bcn_int;
        self.vif.dtim_period = self.bss.dtim_period;
        // rtw89_core_sta_link_assoc: assoc CMAC table, join info, CAM.
        let cmac = sta::h2c_assoc_cmac_tbl(u32::from(MACID), 0, is_2g, &info.peer, &info.op);
        if mac::vif_assoc(&mut self.h2c, &self.vif, &cmac).is_err() {
            st.h2c_fail += 1;
        }
        // rtw89_phy_ra_assoc.  The RSSI is on rtw89's raw scale (0.5 dB
        // above -110 dBm), the one `ra_mask_rssi` and the initial rate
        // level halve once; until 2026-12-20 `rssi_scale` handed over a
        // value already halved, so the level and the low-rate floor were
        // computed for a signal half as strong (in dB above the floor) as
        // it was.
        fwdl::avg_rssi_reset();
        let rssi_raw = sta::rssi_raw(info.rssi);
        let mut ra = sta::ra_assoc_csi(&info.peer, &info.op, MACID, rssi_raw);
        if one_stream() {
            sta::limit_one_stream(&mut ra);
        }
        send_ra(&mut self.h2c, &ra);
        // rtw89_mac_bf_assoc: only when the AP can sound us.
        if let Some(b) = sta::bf_peer(&info.peer) {
            mac::bf_assoc(
                &mut self.bus,
                b.ht,
                b.vht,
                b.he,
                b.ldpc,
                b.stbc,
                b.sound_dim,
            );
        }
        // What every TX descriptor reads from the station entry.
        let rates = &info.peer.rates[..usize::from(info.peer.n_rates).min(16)];
        let keep = fwdl::tx_cfg().eapol_fw_rate;
        fwdl::set_tx_cfg(fwdl::TxCfg {
            mgmt_rate: Some(sta::mgmt_rate(is_2g, Some(rates))),
            data_lowest: Some(sta::data_lowest_rate(is_2g, rates)),
            ldpc: ra.ldpc_cap,
            stbc: ra.stbc_cap,
            ampdu_density: info.peer.ht_cap.map_or(0, |h| (h.ampdu >> 2) & 0x7),
            eapol_fw_rate: keep,
            data_fixed: None,
        });
        self.link = Some(Link {
            peer: info.peer,
            op: info.op,
            cmac,
            rssi_raw,
        });
        // rtw89_ops_conf_tx for the four ACs (mac80211 calls it with the
        // defaults before, and with the AP's WMM values after, the
        // association; `set_edca` before or after this takes their place).
        for ac in 0..4 {
            self.send_edca(ac);
        }
        // __rtw89_ops_bss_link_assoc: the port update comes last.
        mac::vif_assoc_port(&mut self.bus, &self.vif);
        self.ps.track.set_linked(true);
        self.last_track_ms = now_ms();
    }
    /// Link down.  rtw89: `rtw89_ops_flush(drop)` / `rtw89_mac_pkt_drop_
    /// sta`, then `rtw89_core_sta_link_disassoc` (beacon filter off - not
    /// sent here, see `rtw8852b_mac::h2c_bcn_fltr`), `rtw89_core_sta_link_
    /// disconnect` and, with the interface idle, the zero BSSID.
    fn on_disassoc(&mut self) {
        for tid in 0..8 {
            if let Some(e) = self.bacam.release(tid) {
                ba_cam(&mut self.h2c, e, None);
            }
        }
        self.bacam.clear();
        self.tx_agg = 0;
        fwdl::set_tx_cfg(fwdl::TxCfg {
            eapol_fw_rate: fwdl::tx_cfg().eapol_fw_rate,
            ..fwdl::TxCfg::NONE
        });
        let st = up();
        // Packet drop first, then a bounded wait for the release reports
        // of what the firmware held (status MACID_DROP), and only then the
        // slots nobody reported are given back.
        if self.link.is_some() && mac::pkt_drop_sta(&mut self.h2c).is_err() {
            st.h2c_fail += 1;
        }
        st.down_left = fwdl::tx_drain(DOWN_DRAIN_MS, true, false);
        st.down_reclaimed = fwdl::tx_data_reclaim();
        if let Some(l) = self.link.take() {
            // rtw89_vif_type_mapping(assoc = false); BSSID and AID stay
            // for these three commands, as in rtw89.
            self.vif.net_type = mac::RTW89_NET_TYPE_NO_LINK;
            self.vif.trigger = false;
            if mac::vif_disconnect(&mut self.bus, &mut self.h2c, &self.vif, &l.cmac).is_err() {
                st.h2c_fail += 1;
            }
        }
        self.vif = StaVif::new(self.mac);
        if mac::vif_unlinked(&mut self.bus, &mut self.h2c, &self.vif).is_err() {
            st.h2c_fail += 1;
        }
        self.bss = BssParams::default();
        self.edca = edca_default();
        self.ps.track.set_linked(false);
    }
    fn track(&mut self, now_ms: u64) {
        self.check_data_stall();
        self.tick(now_ms);
    }
    /// `rtw89_ops_flush` for the management queue: wait (bounded by
    /// `max_ms`, at most 1 s) until every management frame handed over so
    /// far has its release report, i.e. left the air or was given up.
    fn tx_flush(&mut self, max_ms: u32) {
        fwdl::tx_drain(max_ms, false, true);
    }
    fn rx_ba(&mut self, tid: u8, session: Option<(u16, u16)>) {
        match session {
            Some((ssn, buf)) => match self.bacam.acquire(tid) {
                Some(e) => ba_cam(&mut self.h2c, e, Some((tid, buf, ssn))),
                // rtw89: no free entry -> the session runs without
                // hardware reordering state (frames still arrive).
                None => up().bacam_full += 1,
            },
            None => {
                if let Some(e) = self.bacam.release(tid) {
                    ba_cam(&mut self.h2c, e, None);
                }
            }
        }
    }
    fn tx_ba(&mut self, tid: u8, buf: Option<u16>) {
        if tid == 0 {
            self.tx_agg = buf.unwrap_or(0).min(64);
        }
    }
    /// rtw89 `rtw89_ops_configure_filter`, FIF_BCN_PRBRESP_PROMISC: clear
    /// the beacon BSSID check and the broadcast / A1-match requirements
    /// while scanning, set them back after (all three are set by
    /// `DEFAULT_AX_RX_FLTR` in `mac_init`).
    fn unix_time(&self) -> u64 {
        crate::kernel::wallclock::now_unix_secs().unwrap_or(0)
    }
    fn scan_filter(&mut self, open: bool) {
        use crate::drivers::rtw89_io::IoExt;
        use crate::drivers::rtw89_reg::{
            B_AX_A_A1_MATCH, B_AX_A_BC, B_AX_A_BCN_CHK_EN, R_AX_RX_FLTR_OPT,
        };
        let bits = B_AX_A_BCN_CHK_EN | B_AX_A_BC | B_AX_A_A1_MATCH;
        if open == self.scanning {
            return;
        }
        self.scanning = open;
        // rtw89_core_scan_start / _complete: `rtw89_chip_rfk_scan` and the
        // DIG suspend / resume around the filter change.  The channel is
        // the one tuned now (rtw89 passes the operating channel, which it
        // is back on at scan end; this port tunes for the join afterwards).
        let c = phy::Chan::bw20(self.channel).rf();
        if open {
            rfk::rfk_scan(&mut self.bus, &mut self.rfk, true, &c);
            track::dig_suspend(&mut self.bus, &mut self.ps.track);
            self.bus.clr32(R_AX_RX_FLTR_OPT, bits);
        } else {
            self.bus.set32(R_AX_RX_FLTR_OPT, bits);
            rfk::rfk_scan(&mut self.bus, &mut self.rfk, false, &c);
            track::dig_resume(&mut self.bus, &mut self.ps.track, true);
        }
    }
    fn install_keys(&mut self, _k: KeyKind, _id: u8, _key: &[u8; 16], _peer: [u8; 6]) -> bool {
        false
    }
    fn mac(&self) -> [u8; 6] {
        self.mac
    }
    fn fill_random(&mut self, buf: &mut [u8]) {
        crate::kernel::rng::getrandom(buf);
    }
}

/// Bounded wait for the data queue's release reports at link down.
const DOWN_DRAIN_MS: u32 = 50;

fn send_ra(h: &mut FwCmd, ra: &sta::RaInfo) {
    if h.send(
        sta::H2C_CAT_OUTSRC,
        sta::H2C_CL_OUTSRC_RA,
        sta::H2C_FUNC_OUTSRC_RA_MACIDCFG,
        false,
        false,
        &sta::h2c_ra(ra),
    )
    .is_err()
    {
        up().h2c_fail += 1;
    }
}

impl Radio {
    fn short_slot(&self) -> bool {
        self.channel > 14 || self.bss.short_slot.unwrap_or(false)
    }
    fn send_edca(&mut self, fw_ac: usize) {
        let (aifsn, cw_min, cw_max, txop) = self.edca[fw_ac & 3];
        let p = mac::edca_param(
            aifsn,
            cw_min,
            cw_max,
            txop,
            self.channel <= 14,
            self.short_slot(),
        );
        if mac::set_edca(&mut self.h2c, (fw_ac & 3) as u8, p).is_err() {
            up().h2c_fail += 1;
        }
    }

    /// `rtw89_ops_conf_tx`: EDCA of one access category.  `ac` is the
    /// 802.11 ACI, which is also the firmware's index (0 BE, 1 BK, 2 VI,
    /// 3 VO); `cw_min` / `cw_max` are the window sizes (15, 1023), not the
    /// exponents of the WMM element; `txop` in 32 us units.  Kept until
    /// the link goes down; sent now when a link is up, else with
    /// `on_assoc`.  Nobody calls it yet: the station logic does not parse
    /// the WMM parameter element, so the 802.11 defaults are in force.
    pub fn set_edca(&mut self, ac: u8, aifsn: u8, cw_min: u16, cw_max: u16, txop: u16) {
        let i = usize::from(ac & 3);
        self.edca[i] = (aifsn, cw_min, cw_max, txop);
        if self.link.is_some() {
            self.send_edca(i);
        }
    }

    /// Beacon interval, DTIM period, HE BSS colour and ERP slot time of
    /// the BSS being joined.  Call before `on_assoc` (they go into the
    /// port registers and the address CAM there); cleared at link down.
    /// Nobody calls it yet (`AssocInfo` carries none of the four).
    pub fn set_bss_params(&mut self, p: BssParams) {
        self.bss = p;
    }

    /// EAPOL frames at the firmware's own rate as rtw89 sends them
    /// (`true`), or at the fixed lowest rate (`false`, the default since
    /// the board run of 2026-12-19).  RAM-only A/B switch.
    pub fn set_eapol_fw_rate(&mut self, on: bool) {
        let mut c = fwdl::tx_cfg();
        c.eapol_fw_rate = on;
        fwdl::set_tx_cfg(c);
    }

    /// The transport, for a tracker that needs register access outside a
    /// hook.
    pub fn bus_mut(&mut self) -> &mut Bus {
        &mut self.bus
    }

    /// The latest PPDU status (per-path RSSI, CFO), no MMIO.
    pub fn last_physts(&self) -> Option<crate::drivers::rtw8852b_fw::PhySts> {
        fwdl::last_physts()
    }

    /// Data frames at the firmware's rate that never come back
    /// (`sta::TxWatch`, board 2026-12-27): record what the scheduler and the
    /// channel-busy checks show, drop the frames (`pkt_drop_sta` freed them
    /// on that board), and send data at a fixed legacy rate until the link
    /// goes down.  A way round the fault, not its cause.  BOARD-UNVERIFIED.
    fn check_data_stall(&mut self) {
        use crate::drivers::rtw89_io::{Io, IoExt};
        use crate::drivers::rtw89_reg as r;
        let Some(rssi) = self.link.as_ref().map(|l| l.rssi_raw) else {
            return;
        };
        let mut cfg = fwdl::tx_cfg();
        if cfg.data_fixed.is_some() || self.scanning || !fwdl::data_stalled() {
            return;
        }
        let regs = [
            self.bus.r32(r::R_AX_SS_MACID_PAUSE_0),
            self.bus.r32(r::R_AX_MACID_SLEEP_0),
            self.bus.r32(r::R_AX_CTN_TXEN),
            self.bus.r32(r::R_AX_CTN_DRV_TXEN),
            self.bus.r32(r::R_AX_CCA_CFG_0),
            self.bus.r32(r::R_AX_CCA_CONTROL),
            self.bus.r32(r::R_AX_MUEDCA_EN),
            self.bus.r32(r::R_AX_SCHEDULE_ERR_ISR),
            self.bus.r32(r::R_AX_CMAC_ERR_ISR),
            self.bus.r32(r::R_AX_DMAC_ERR_ISR),
            self.bus.r32(r::R_AX_PTCL_ISR0),
            self.bus.r32(r::R_AX_PTCL_TX_CTN_SEL),
            self.bus.phy_r32(r::R_SEG0R_EDCCA_LVL_V1),
            self.bus.phy_r32(r::R_SEG0R_PD_V1),
        ];
        let st = up();
        st.stalls += 1;
        st.stall_regs = regs;
        if mac::pkt_drop_sta(&mut self.h2c).is_err() {
            st.h2c_fail += 1;
        }
        st.stall_left = fwdl::tx_drain(DOWN_DRAIN_MS, true, false);
        fwdl::tx_data_reclaim();
        let rate = sta::stall_data_rate(rssi);
        cfg.data_fixed = Some(rate);
        fwdl::set_tx_cfg(cfg);
        super::wifi_trace::push(
            "radio STALL",
            "data now at a fixed rate",
            [
                ("rate", u32::from(rate)),
                ("unreported", st.stall_left),
                ("", 0),
            ],
        );
    }

    /// `rtw89_track_work`, called on every Wi-Fi poll (`WifiHw::track`);
    /// does its work once per `TRACK_PERIOD_MS` and nothing while a scan
    /// runs (as rtw89: `if (rtwdev->scanning) return`).  Bounded: register
    /// reads, a few writes, at most one H2C.
    ///
    /// rtw89's order is env monitor, DIG, RF tracking, RA update, CFO,
    /// EDCCA; here the four PHY trackers run together (`track_2s`) after
    /// the RF tracking - none reads what another wrote in the same tick.
    /// Not applicable to one station with BT off and no power save:
    /// traffic statistics / interrupt mitigation, `bf_monitor_track`,
    /// beacon tracking, TX path diversity, antenna diversity, UL TB
    /// control, SAR, channel context, rfkill, MLO, LPS.
    /// BOARD-UNVERIFIED (2026-12-20); `wifi opt track off` stops all but
    /// the RA update.
    pub fn tick(&mut self, now_ms: u64) {
        if now_ms.saturating_sub(self.last_track_ms) < TRACK_PERIOD_MS {
            return;
        }
        self.last_track_ms = now_ms;
        if self.scanning {
            return;
        }
        // The average of the AP's own frames (transmitter address
        // checked in `rx_frame`), not `fwdl::avg_rssi_raw`, which counts
        // every status addressed to us whoever sent it.
        let avg = Some(self.ps.track.rssi.read()).filter(|r| *r != 0);
        let sel = if self.link.is_some() {
            track_sel()
        } else if track_idle() {
            track::TRK_ALL
        } else {
            0
        };
        if sel != 0 {
            // rtw89_phy_stat_thermal_update + rtw8852b_dpk_track.
            if sel & track::TRK_RFK != 0 {
                rfk::rfk_track(&mut self.bus, &mut self.rfk);
            }
            track::track_2s_sel(&mut self.bus, &mut self.ps.track, false, sel);
            up().track_runs += 1;
        }
        // rtw89_phy_tx_path_div_track (1T2R modules only): send on the
        // path whose average is clearly stronger.
        if self.link.is_some() && TX_DIV.load(core::sync::atomic::Ordering::Relaxed) {
            if let Some(c) =
                fwdl::avg_rssi_path_raw().and_then(|(a, b)| mac::tx_div_candidate(a, b))
            {
                if c != mac::antenna_tx() {
                    mac::set_antenna_tx(c);
                    let _ = mac::send_txpath_cmac(&mut self.h2c, u32::from(MACID), c);
                    let (p0, p1) = if c == 1 { (0x12, 0x11) } else { (0x11, 0x12) };
                    crate::drivers::rtw89_io::IoExt::phy_mask(
                        &mut self.bus,
                        crate::drivers::rtw89_reg::R_P0_RFMODE,
                        crate::drivers::rtw89_reg::B_P0_RFMODE_MUX,
                        p0,
                    );
                    crate::drivers::rtw89_io::IoExt::phy_mask(
                        &mut self.bus,
                        crate::drivers::rtw89_reg::R_P1_RFMODE,
                        crate::drivers::rtw89_reg::B_P1_RFMODE_MUX,
                        p1,
                    );
                    TX_DIV_SWITCHES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        // rtw89_phy_ra_update -> rtw89_phy_ra_update_sta_link: the rate
        // mask against the current average RSSI of the AP's frames.
        if let Some(l) = self.link {
            let rssi = avg.unwrap_or(l.rssi_raw);
            let mut ra = sta::ra_update(&l.peer, &l.op, MACID, rssi);
            if one_stream() {
                sta::limit_one_stream(&mut ra);
            }
            send_ra(&mut self.h2c, &ra);
            let st = up();
            st.ra_updates += 1;
            st.ra_rssi_raw = rssi;
        }
    }

    /// `wifi phy`: what the receive path, the trackers and the RF
    /// calibrations are set to right now (reads baseband registers).
    pub fn phy_report(&mut self, uart: &mut crate::drivers::uart::Uart) {
        use crate::drivers::rtw89_io::IoExt;
        use crate::drivers::rtw89_reg::{
            B_PATH1_BTG_PATH_V1, B_PATH1_BT_SHARE_V1, B_SEG0R_PD_LOWER_BOUND_MSK, R_PATH0_LNA_ERR1,
            R_PATH1_BT_SHARE_V1, R_SEG0R_PD_V1,
        };
        use alloc::string::String;
        use core::fmt::Write;
        let st = *up();
        let (track_on, cal_reuse) = opts();
        let bt_share = self.bus.phy_get(R_PATH1_BT_SHARE_V1, B_PATH1_BT_SHARE_V1);
        let btg = self.bus.phy_get(R_PATH1_BT_SHARE_V1, B_PATH1_BTG_PATH_V1);
        let lna = self.bus.phy_r32(R_PATH0_LNA_ERR1);
        let pd = self.bus.phy_get(R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK);
        let p = &self.ps;
        let mut s = String::new();
        let _ = write!(
            s,
            "wifi phy: rx gain table={} lna_err1=0x{:08x} (0 = no gain table written) | bt_share={} btg={} (want 0 0, Bluetooth off) | efuse gain offsets={} phycap read={} power_k={} gain_comp={} thermal_trim={} pa_bias_trim={} rpl_base={:?} rf_write_fail={}",
            if p.gain_from_fw { "firmware" } else { "builtin" },
            lna,
            bt_share,
            btg,
            p.gain_efuse.offset_valid,
            st.phycap_read,
            p.phycap.power_k_valid,
            p.phycap.comp_valid,
            p.phycap.pg_thermal_trim,
            p.phycap.pg_pa_bias_trim,
            p.rpl_base,
            p.rf_write_fail
        );
        uart.write_line(&s);
        let t = &p.track;
        let mut s = String::new();
        let _ = write!(
            s,
            "wifi phy: track on={} runs={} linked={} rssi_raw={} pd_lower_bound={} igi_rssi={} fa_permil cck={} ofdm={} | cfo avg={} crystal cap={} (start {}) known={} xtal_errors={} | edcca_th={}",
            track_on,
            st.track_runs,
            t.linked,
            t.rssi.read(),
            pd,
            t.dig.igi_rssi,
            t.env.cck_fa_permil,
            t.env.ofdm_fa_permil,
            t.cfo.cfo_avg_pre,
            t.cfo.crystal_cap,
            t.cfo.crystal_cap_default,
            t.cfo.xcap_known,
            t.cfo.xtal_errors,
            t.edcca_th
        );
        uart.write_line(&s);
        let r = &self.rfk;
        let ok = |pi: usize| r.dpk.bp[pi][usize::from(r.dpk.cur_idx[pi]) & 1].path_ok;
        let mut s = String::new();
        let _ = write!(
            s,
            "wifi phy: rfk tssi=[{},{}] alignment_fail=[{},{}] dpk enable={} ok=[{},{}] thermal=[{},{}] iqk runs={} fail={} | power track table={} | cal_reuse={}",
            r.is_tssi_mode[0],
            r.is_tssi_mode[1],
            r.tssi.alimk_fail[0],
            r.tssi.alimk_fail[1],
            r.is_dpk_enable,
            ok(0),
            ok(1),
            r.avg_thermal[0] >> 4,
            r.avg_thermal[1] >> 4,
            r.iqk.iqk_times,
            r.iqk.iqk_fail_cnt,
            if st.trk_from_fw { "firmware" } else { "builtin" },
            cal_reuse
        );
        uart.write_line(&s);
    }
}

fn ba_cam(h: &mut FwCmd, entry: u8, valid: Option<(u8, u16, u16)>) {
    let cmd = sta::h2c_ba_cam(MACID, entry, valid);
    if h.send(
        sta::H2C_CAT_MAC,
        sta::H2C_CL_BA_CAM,
        sta::H2C_FUNC_MAC_BA_CAM,
        false,
        true,
        &cmd,
    )
    .is_err()
    {
        up().h2c_fail += 1;
    }
}

/// The firmware's current TX rate for the station (last RA report), as
/// text such as `HE-MCS 11 NSS 2 80 MHz GI 0.8`.  No MMIO.
pub fn tx_rate_text(out: &mut [u8]) -> usize {
    match fwdl::ra_report().and_then(|r| sta::parse_ra_rpt(&r, MACID)) {
        Some(r) => r.describe(out),
        None => 0,
    }
}

impl WifiRx for Radio {
    /// One frame per call; `rx_poll` drains the ring, so frames beyond the
    /// first in a poll are held in a small queue.
    fn rx_frame(&mut self, buf: &mut [u8]) -> Option<(usize, i8)> {
        let q = queue();
        if q.n == 0 {
            let scanning = self.scanning;
            let linked = self.link.is_some();
            let tr = &mut self.ps.track;
            let bssid = self.vif.bssid;
            fwdl::rx_poll(&mut |f, meta| {
                // With the filter open for a scan the MAC hands up every
                // BSS's data and control frames too; on a busy channel
                // they filled this queue and beacons / probe responses
                // were dropped (`rxq_drop`).  A scan only reads
                // management frames, and no data flows while scanning.
                if scanning && f.first().is_some_and(|fc| fc & 0x0C != 0) {
                    q.skipped += 1;
                    return;
                }
                // rtw89_core_rx_process_phy_ppdu / rtw89_phy_cfo_parse:
                // the trackers learn from frames the AP addressed to us.
                // Only frames whose transmitter address is the AP's
                // (security review 2026-12-20; rtw89 matches the status'
                // macid).  The address is not authenticated - no PHY
                // statistic is - so the trackers stay bounded by their
                // own limits (crystal cap window, detect-bound range).
                if linked && meta.a1_match && f.get(10..16) == Some(&bssid[..]) {
                    if let Some(p) = meta.phy {
                        track::rssi_sample(tr, p.rssi_avg);
                        if let Some(c) = p.cfo {
                            track::cfo_sample(&mut tr.cfo, c);
                        }
                    }
                }
                q.push(f, meta.rssi);
            });
        }
        q.pop(buf)
    }
}

/// As long as the hardware ring (2026-12-19): one `rx_poll` drains the
/// whole ring into this queue, and after a blocking retune that was more
/// than 32 frames (`rxq_drop=10` on the board).
const QN: usize = 128;
const QF: usize = 2400;

struct RxQueue {
    buf: [[u8; QF]; QN],
    len: [usize; QN],
    rssi: [i8; QN],
    head: usize,
    n: usize,
    dropped: u32,
    /// Non-management frames not queued during a scan.
    skipped: u32,
}

impl RxQueue {
    fn push(&mut self, f: &[u8], rssi: i8) {
        if self.n == QN || f.len() > QF {
            self.dropped += 1;
            return;
        }
        let i = (self.head + self.n) % QN;
        self.buf[i][..f.len()].copy_from_slice(f);
        self.len[i] = f.len();
        self.rssi[i] = rssi;
        self.n += 1;
    }
    fn pop(&mut self, out: &mut [u8]) -> Option<(usize, i8)> {
        if self.n == 0 {
            return None;
        }
        let i = self.head;
        self.head = (self.head + 1) % QN;
        self.n -= 1;
        let n = self.len[i].min(out.len());
        out[..n].copy_from_slice(&self.buf[i][..n]);
        Some((n, self.rssi[i]))
    }
}

static mut RXQ: RxQueue = RxQueue {
    buf: [[0; QF]; QN],
    len: [0; QN],
    rssi: [0; QN],
    head: 0,
    n: 0,
    dropped: 0,
    skipped: 0,
};

fn queue() -> &'static mut RxQueue {
    // Safety: the net stack runs cooperatively on the primary core.
    unsafe { &mut *core::ptr::addr_of_mut!(RXQ) }
}

/// Line for `wifi hw` (no MMIO).
pub fn report(uart: &mut crate::drivers::uart::Uart) {
    use alloc::string::String;
    use core::fmt::Write;
    let st = *up();
    if st.stage == Stage::NotRun {
        return;
    }
    {
        // The firmware's PHY capability report (2026-12-21).
        let mut s = String::new();
        let (ok, cap, div, ant, sw) = phycap_report();
        let ant_s = match ant {
            1 => "A",
            2 => "B",
            _ => "A+B",
        };
        match cap {
            Some(c) => {
                let _ = write!(
                    s,
                    "wifi hw: phycap tx_nss={} rx_nss={} tx_ant={} rx_ant={} -> tx path {} diversity={} switches={} data streams {}",
                    c.tx_nss, c.rx_nss, c.tx_ant, c.rx_ant, ant_s, div, sw,
                    if one_stream() { 1 } else { 2 }
                );
            }
            None => {
                let _ = write!(
                    s,
                    "wifi hw: phycap {} (chip values: 2 streams, tx path A+B) data streams {}",
                    if ok { "unreadable" } else { "no answer" },
                    if one_stream() { 1 } else { 2 }
                );
            }
        }
        uart.write_line(&s);
    }
    {
        let mut s = String::new();
        let rule = txpwr::REGD_NAMES
            .get(usize::from(st.regd_rule))
            .copied()
            .unwrap_or("?");
        match st.txpwr_half_db {
            Some(p) => {
                let (sign, p) = if p < 0 {
                    ("-", -i16::from(p))
                } else {
                    ("", i16::from(p))
                };
                let _ =
                    write!(
                    s,
                    "wifi hw: txpwr tables regd={}{} rule={} from={} map={} mcs0_1ss={}{}.{} dBm",
                    st.regd[0] as char,
                    st.regd[1] as char,
                    rule,
                    if st.regd_programmed {
                        "efuse"
                    } else {
                        "worldwide"
                    },
                    if st.regd_from_fw { "firmware" } else { "builtin" },
                    sign,
                    p / 2,
                    if p % 2 != 0 { 5 } else { 0 }
                );
            }
            None => {
                let _ = write!(
                    s,
                    "wifi hw: txpwr FIXED (tables not used: {:?})",
                    st.txpwr_err
                );
            }
        }
        uart.write_line(&s);
    }
    let mut s = String::new();
    let _ = write!(
        s,
        "wifi hw: bring-up stage={:?} err={:?} rfe={} cv={} tables=0x{:08x} channel={} center={} bw={}MHz set_channel_fail={} h2c_fail={} bacam_full={} dack_done={} dack_timeouts=0b{:06b} iqk_runs={} iqk_fail={} rxq_drop={} scan_hops={} scan_skipped={} took={} ms",
        st.stage,
        st.err,
        st.rfe,
        st.cv,
        st.tables_found,
        st.channel,
        st.center,
        st.bw_mhz,
        st.rfk_fail,
        st.h2c_fail,
        st.bacam_full,
        st.dack_done,
        st.dack_to,
        st.iqk_times,
        st.iqk_fail,
        queue().dropped,
        st.scan_hops,
        queue().skipped,
        st.ms
    );
    uart.write_line(&s);
    {
        // The firmware's TX rate (last RA report) and the rate-adaptation
        // inputs of this port.
        let mut rate = [0u8; 64];
        let n = tx_rate_text(&mut rate);
        let cfg = fwdl::tx_cfg();
        let mut t = String::new();
        let _ = write!(
            t,
            "wifi hw: tx rate {} | ra updates={} rssi_raw={} | mgmt_rate={:?} data_lowest={:?} ldpc={} stbc={} ampdu_density={} eapol_fw_rate={} | link down: unreported={} reclaimed={} | cal_reused={}",
            core::str::from_utf8(&rate[..n.min(rate.len())])
                .ok()
                .filter(|r| !r.is_empty())
                .unwrap_or("(no RA report yet)"),
            st.ra_updates,
            st.ra_rssi_raw,
            cfg.mgmt_rate,
            cfg.data_lowest,
            cfg.ldpc,
            cfg.stbc,
            cfg.ampdu_density,
            cfg.eapol_fw_rate,
            st.down_left,
            st.down_reclaimed,
            st.cal_reused
        );
        uart.write_line(&t);
        t.clear();
        let _ = write!(
            t,
            "wifi hw: data stalls={} unreported={} fixed_rate={:?} (8 = 24 Mb/s, 4 = 6 Mb/s, None = firmware's rate)",
            st.stalls, st.stall_left, cfg.data_fixed
        );
        uart.write_line(&t);
        if st.stalls > 0 {
            const NAMES: [&str; 14] = [
                "macid_pause",
                "macid_sleep",
                "ctn_txen",
                "ctn_drv_txen",
                "cca_cfg",
                "cca_ctl",
                "muedca",
                "sched_err",
                "cmac_err",
                "dmac_err",
                "ptcl_isr",
                "ptcl_ctn",
                "edcca_lvl",
                "pd",
            ];
            t.clear();
            t.push_str("wifi hw: at the last stall:");
            for (n, v) in NAMES.iter().zip(st.stall_regs) {
                let _ = write!(t, " {n}=0x{v:08x}");
            }
            uart.write_line(&t);
        }
    }
    let x = XTAL_TRIM
        .load(core::sync::atomic::Ordering::Relaxed)
        .to_le_bytes();
    let mut c = alloc::string::String::new();
    let _ = core::fmt::Write::write_fmt(
        &mut c,
        format_args!(
            "wifi hw: crystal trim xo=0x{:02x} xi=0x{:02x} (before: xo=0x{:02x} xi=0x{:02x}; 0xff = not read)",
            x[2], x[3], x[0], x[1]
        ),
    );
    uart.write_line(&c);
    let (flags, gnt_cfg, gnt_val) = mac::coex_report();
    let mut c = alloc::string::String::new();
    let _ = core::fmt::Write::write_fmt(
        &mut c,
        format_args!(
            "wifi hw: coex wl-only lte_ok={} path_owner_wl={} gnt_cfg=0x{:08x} (want 0x{:08x}) gnt_val=0x{:08x}",
            flags & 1 != 0,
            flags & 2 != 0,
            gnt_cfg,
            mac::GNT_WL_ONLY,
            gnt_val
        ),
    );
    uart.write_line(&c);
}

fn note_rfk(r: &RfkState) {
    let st = up();
    let d = &r.dack;
    st.dack_done = d.dack_done;
    st.dack_to = 0;
    for p in 0..2 {
        st.dack_to |= u8::from(d.addck_timeout[p]) << p
            | u8::from(d.dadck_timeout[p]) << (2 + p)
            | u8::from(d.msbk_timeout[p]) << (4 + p);
    }
    st.iqk_times = r.iqk.iqk_times;
    st.iqk_fail = r.iqk.iqk_fail_cnt;
}

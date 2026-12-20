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
//! CCMP. TX power is the fixed value of `rtw8852b_phy` (SIMPLIFIED there).

use crate::drivers::rtw8852b_elm as elm;
use crate::drivers::rtw8852b_mac::{self as mac, StaVif};
use crate::drivers::rtw8852b_phy::{self as phy, PhyError};
use crate::drivers::rtw8852b_rfk::RfkState;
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
    st.stage = Stage::MacInit;
    phy::mac_init(&mut bus, &mut h2c, &StaVif::new(mac)).map_err(UpError::Phy)?;
    st.stage = Stage::PhyInit;
    let mut rfk = RfkState::default();
    let ch = 1;
    phy::phy_init(
        &mut bus,
        &mut h2c,
        &tables,
        info.rfe_type,
        info.cv,
        ch,
        &mut rfk,
    )
    .map_err(UpError::Phy)?;
    st.channel = ch;
    note_rfk(&rfk);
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
    st.stage = Stage::DataPath;
    fwdl::start_data_path().map_err(|_| UpError::DataPath)?;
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
        // A hop into the other band is still calibrated once, so 5 GHz is
        // not heard with the 2.4 GHz RX DC / IQ correction.
        let calibrate = !self.scanning || (ch <= 14) != self.cal_2g;
        let r = if calibrate {
            phy::set_channel(&mut self.bus, &mut self.h2c, ch, &mut self.rfk)
        } else {
            phy::set_channel_only(&mut self.bus, ch)
        };
        match r {
            Ok(()) => {
                self.channel = ch;
                self.calibrated = calibrate;
                if calibrate {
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
        match phy::set_chan(&mut self.bus, &mut self.h2c, &c, &mut self.rfk) {
            Ok(()) => {
                self.channel = op.primary;
                self.calibrated = true;
                self.cal_2g = op.primary <= 14;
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
    fn on_assoc(&mut self, info: &AssocInfo) {
        let is_2g = info.op.primary <= 14;
        self.vif.bssid = info.bssid;
        self.vif.aid = info.aid;
        self.vif.net_type = mac::RTW89_NET_TYPE_INFRA;
        let cmac = sta::h2c_assoc_cmac_tbl(u32::from(MACID), 0, is_2g, &info.peer, &info.op);
        let st = up();
        if mac::vif_assoc(&mut self.bus, &mut self.h2c, &self.vif, &cmac).is_err() {
            st.h2c_fail += 1;
        }
        let ra = sta::ra_assoc(&info.peer, &info.op, MACID, sta::rssi_scale(info.rssi));
        let cmd = sta::h2c_ra(&ra);
        if self
            .h2c
            .send(
                sta::H2C_CAT_OUTSRC,
                sta::H2C_CL_OUTSRC_RA,
                sta::H2C_FUNC_OUTSRC_RA_MACIDCFG,
                false,
                false,
                &cmd,
            )
            .is_err()
        {
            st.h2c_fail += 1;
        }
    }
    fn on_disassoc(&mut self) {
        for tid in 0..8 {
            if let Some(e) = self.bacam.release(tid) {
                ba_cam(&mut self.h2c, e, None);
            }
        }
        self.bacam.clear();
        self.tx_agg = 0;
        self.vif = StaVif::new(self.mac);
        if mac::vif_disconnect(&mut self.bus, &mut self.h2c, &self.vif).is_err() {
            up().h2c_fail += 1;
        }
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
        self.scanning = open;
        if open {
            self.bus.clr32(R_AX_RX_FLTR_OPT, bits);
        } else {
            self.bus.set32(R_AX_RX_FLTR_OPT, bits);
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
                q.push(f, meta.rssi);
            });
        }
        q.pop(buf)
    }
}

const QN: usize = 32;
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

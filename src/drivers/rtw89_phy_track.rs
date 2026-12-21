// SPDX-License-Identifier: GPL-2.0-only
//! rtw89 dynamic mechanisms for the RTL8852B (2026-12-20, host-tested
//! only, BOARD-UNVERIFIED): the environment monitor (false-alarm counts),
//! DIG (dynamic packet-detection threshold), CFO tracking (crystal cap +
//! digital CFO compensation) and the dynamic EDCCA threshold.  Linux runs
//! them from `rtw89_track_work` every 2 s; until this date the port ran
//! none of them and left the registers at their table values.
//!
//! This file is a child module of `rtw8852b_phy` (`phy::track`), mounted
//! there with `#[path]` so the host test crate, which mounts
//! `rtw8852b_phy.rs`, compiles it with no mount of its own.
//!
//! Pure logic over [`Io`]: no allocation, no clock, no frame parsing.  The
//! Wi-Fi glue owns a [`Track`] and
//!
//!   * feeds every received frame's numbers with [`rssi_sample`] and
//!     [`cfo_sample`] (see those functions for which fields of the PPDU
//!     status the numbers are),
//!   * tells it the channel ([`Track::set_chan`]) and the link state
//!     ([`Track::set_linked`]),
//!   * calls [`track_2s`] every 2 s while NOT scanning, and
//!     [`dig_suspend`] / [`dig_resume`] around a scan.
//!
//! What DIG is on this chip: `hal->support_igi` is true only for the
//! 8852A up to cut CBV (core.c `rtw89_core_init` area) and the 8852B has no
//! `dig_table`, so rtw89 never writes an LNA / TIA / RXB gain index here.
//! "DIG" on the 8852B is only the packet-detection lower bound (OFDM and,
//! for cuts after CAV, CCK) plus the "SDAGC follows PAGC" bits.  With no
//! link the bound is 0 = the most sensitive setting, which is also the
//! table value - so the absence of DIG does not explain a scan that hears
//! only strong networks.  It matters once associated (false alarms from a
//! strong AP's neighbours) and for the CCK bound.
//!
//! Ported from Linux rtw89 master (2026-12; Copyright(c) 2019-2022 Realtek
//! Corporation, GPL-2.0 OR BSD-3-Clause), phy.c: `rtw89_phy_ccx_*`,
//! `rtw89_phy_ifs_clm_*`, `__rtw89_phy_env_monitor_track`,
//! `rtw89_phy_dig_*`, `rtw89_phy_cal_igi_fa_rssi`, `rtw89_phy_cfo_*`,
//! `rtw89_dcfo_comp*`, `rtw89_phy_edcca_*`; register choice from
//! rtw8852b.c (`rtw8852b_dig_regs`, `rtw8852b_edcca_regs`,
//! `rtw8852b_dcfo_comp`) and phy.c `rtw89_ccx_regs_ax`.
//!
//! Differences from Linux, all for one station vif on one channel context:
//!   * one station, so `rssi_min` is that station's average and the
//!     multi-station CFO modes do not exist;
//!   * no MCC DIG, no `disabled_dm_bitmap` debugfs overrides;
//!   * the CFO "enhance" state (250 ms period above 100 Mbit/s TX) is not
//!     run: the caller has one 2 s tick.  The state machine's only effect
//!     is that period;
//!   * the EDCCA-CLM result, the NHM noise report and the debug-only
//!     utility ratios of the environment monitor are not read: nothing
//!     here consumes them (DIG reads only the two false-alarm permils).

use super::super::rtw8852b_mac as mac;
use super::super::rtw89_io::{Io, IoExt};
use super::super::rtw89_reg::*;

// ── received-frame statistics ──

/// `DECLARE_EWMA(rssi, 10, 16)`: 10 fraction bits, weight 1/16.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct RssiAvg {
    internal: u32,
}

impl RssiAvg {
    pub fn add(&mut self, raw: u8) {
        let v = u32::from(raw) << 10;
        self.internal = if self.internal == 0 {
            v
        } else {
            (self.internal * 15 + v) / 16
        };
    }
    /// `ewma_rssi_read`; 0 when no sample was added.
    pub fn read(&self) -> u8 {
        (self.internal >> 10) as u8
    }
    pub fn reset(&mut self) {
        self.internal = 0;
    }
}

/// dBm -> the PHY status RSSI unit (`(dBm + 110) * 2`, `RSSI_FACTOR` 1).
pub fn dbm_to_raw(dbm: i8) -> u8 {
    ((i32::from(dbm) + 110) * 2).clamp(0, 255) as u8
}

/// The PHY status RSSI unit -> dBm (rounded down).
pub fn raw_to_dbm(raw: u8) -> i8 {
    (i32::from(raw >> 1) - 110) as i8
}

// ── environment monitor (IFS-CLM false alarms) ──

const CCX_MAX_PERIOD: u32 = 2097;
const CCX_MAX_PERIOD_UNIT: u32 = 32;
const MS_TO_4US_RATIO: u32 = 250;
const PERMIL: u32 = 1000;
/// `RTW89_CCX_32_US`.
const CCX_32_US: u8 = 3;
const IFS_CLM_TH0_UPPER: u32 = 64;
const IFS_CLM_TH_MUL: u32 = 4;
/// `para.mntr_time` of `__rtw89_phy_env_monitor_track`.
const ENV_MNTR_TIME_MS: u16 = 1900;

/// `struct rtw89_env_monitor_info` subset.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct EnvMonitor {
    pub ccx_period: u16,
    pub ccx_unit_idx: u8,
    pub ifs_clm_mntr_time: u16,
    /// Raw false-alarm counts of the last finished measurement.
    pub cck_fa: u16,
    pub ofdm_fa: u16,
    /// The same per mille of the measurement period; DIG's input.
    pub cck_fa_permil: u16,
    pub ofdm_fa_permil: u16,
    /// The last tick found a finished measurement.
    pub result_valid: bool,
}

/// `rtw89_phy_ccx_ms_to_period_unit`: `(period, unit_idx)`.
pub fn ccx_ms_to_period_unit(time_ms: u16) -> (u32, u8) {
    let ms = u32::from(time_ms).min(CCX_MAX_PERIOD);
    // C: `u8 quotient`; the value is at most 32.
    let quotient = CCX_MAX_PERIOD_UNIT * ms / CCX_MAX_PERIOD;
    let idx: u8 = match quotient {
        0..=3 => 0,
        4..=7 => 1,
        8..=15 => 2,
        _ => 3,
    };
    ((ms * MS_TO_4US_RATIO) >> idx, idx)
}

/// `rtw89_phy_ccx_get_report`.
pub fn ccx_report(report: u16, score: u32, period: u16) -> u16 {
    if period == 0 {
        return 0;
    }
    let p = u32::from(period);
    let ret = (u32::from(report) * score + (p >> 1)) / p;
    ret.min(score - 1) as u16
}

/// `rtw89_phy_ifs_clm_th_update_check` for every non-manual application:
/// `(th_l, th_h)` in counter units.
pub fn ifs_clm_thresholds(unit_idx: u8) -> ([u16; 4], [u16; 4]) {
    // rtw89_phy_ccx_us_to_idx: us >> (ilog2(CCX_US_BASE_RATIO) + unit).
    let to_idx = |us: u32| (us >> (2 + u32::from(unit_idx))) as u16;
    let mut l = [0u16; 4];
    let mut h = [0u16; 4];
    let mut us = IFS_CLM_TH0_UPPER;
    h[0] = to_idx(us);
    for i in 1..4 {
        l[i] = h[i - 1] + 1;
        us *= IFS_CLM_TH_MUL;
        h[i] = to_idx(us);
    }
    (l, h)
}

/// `__rtw89_phy_env_monitor_init` = `rtw89_phy_ccx_top_setting_init` +
/// `rtw89_phy_ifs_clm_setting_init` (AX register set).
pub fn env_monitor_init<I: Io + ?Sized>(io: &mut I, env: &mut EnvMonitor) {
    *env = EnvMonitor {
        ccx_unit_idx: CCX_32_US,
        ..EnvMonitor::default()
    };
    io.phy_mask(R_CCX, B_CCX_EN_MSK, 1);
    io.phy_mask(R_CCX, B_CCX_TRIG_OPT_MSK, 1);
    io.phy_mask(R_CCX, B_MEASUREMENT_TRIG_MSK, 1);
    io.phy_mask(R_CCX, B_CCX_EDCCA_OPT_MSK, 0); // RTW89_CCX_EDCCA_BW20_0
                                                // rtw89_phy_ifs_clm_set_th_reg.  The thresholds are computed once, with
                                                // the init unit: `ifs_clm_app` is BACKGROUND before the INIT request
                                                // and BACKGROUND again in every track call, so Linux never recomputes
                                                // them either.
    let (l, h) = ifs_clm_thresholds(env.ccx_unit_idx);
    io.phy_mask(R_IFS_T1, B_IFS_T1_TH_LOW_MSK, u32::from(l[0]));
    io.phy_mask(R_IFS_T2, B_IFS_T2_TH_LOW_MSK, u32::from(l[1]));
    io.phy_mask(R_IFS_T3, B_IFS_T3_TH_LOW_MSK, u32::from(l[2]));
    io.phy_mask(R_IFS_T4, B_IFS_T4_TH_LOW_MSK, u32::from(l[3]));
    io.phy_mask(R_IFS_T1, B_IFS_T1_TH_HIGH_MSK, u32::from(h[0]));
    io.phy_mask(R_IFS_T2, B_IFS_T2_TH_HIGH_MSK, u32::from(h[1]));
    io.phy_mask(R_IFS_T3, B_IFS_T3_TH_HIGH_MSK, u32::from(h[2]));
    io.phy_mask(R_IFS_T4, B_IFS_T4_TH_HIGH_MSK, u32::from(h[3]));
    io.phy_mask(R_IFS_COUNTER, B_IFS_COLLECT_EN, 1);
    io.phy_mask(R_IFS_T1, B_IFS_T1_EN_MSK, 1);
    io.phy_mask(R_IFS_T2, B_IFS_T2_EN_MSK, 1);
    io.phy_mask(R_IFS_T3, B_IFS_T3_EN_MSK, 1);
    io.phy_mask(R_IFS_T4, B_IFS_T4_EN_MSK, 1);
}

/// `__rtw89_phy_env_monitor_track`: take the finished measurement (if
/// any), then start the next 1900 ms one.
pub fn env_monitor_track<I: Io + ?Sized>(io: &mut I, env: &mut EnvMonitor) {
    // rtw89_phy_ifs_clm_get_result (only what DIG consumes)
    env.result_valid = io.phy_get(R_IFSCNT, B_IFSCNT_DONE_MSK) != 0;
    if env.result_valid {
        env.cck_fa = io.phy_get(R_IFS_CLM_FA, B_IFS_CLM_CCK_FA_MSK) as u16;
        env.ofdm_fa = io.phy_get(R_IFS_CLM_FA, B_IFS_CLM_OFDM_FA_MSK) as u16;
        env.cck_fa_permil = ccx_report(env.cck_fa, PERMIL, env.ccx_period);
        env.ofdm_fa_permil = ccx_report(env.ofdm_fa, PERMIL, env.ccx_period);
    }
    // rtw89_phy_ifs_clm_set(mntr_time = 1900)
    if env.ifs_clm_mntr_time != ENV_MNTR_TIME_MS {
        let (period, unit) = ccx_ms_to_period_unit(ENV_MNTR_TIME_MS);
        io.phy_mask(R_IFS_COUNTER, B_IFS_CLM_PERIOD_MSK, period);
        io.phy_mask(R_IFS_COUNTER, B_IFS_CLM_COUNTER_UNIT_MSK, u32::from(unit));
        env.ifs_clm_mntr_time = ENV_MNTR_TIME_MS;
        env.ccx_period = period as u16;
        env.ccx_unit_idx = unit;
    }
    // rtw89_phy_ccx_trigger (no NHM)
    io.phy_mask(R_IFS_COUNTER, B_IFS_COUNTER_CLR_MSK, 0);
    io.phy_mask(R_CCX, B_MEASUREMENT_TRIG_MSK, 0);
    io.phy_mask(R_IFS_COUNTER, B_IFS_COUNTER_CLR_MSK, 1);
    io.phy_mask(R_CCX, B_MEASUREMENT_TRIG_MSK, 1);
}

// ── DIG ──

const RSSI_NOLINK: u8 = 22;
const FA_TH_2G: [u16; 4] = [22, 44, 66, 88];
const FA_TH_5G: [u16; 4] = [4, 8, 12, 16];
const FA_TH_NOLINK: [u16; 4] = [196, 352, 440, 528];
const PD_LOW_TH_OFFSET: u8 = 16;
const DYNAMIC_IGI_MIN: u8 = 0x20;
const IGI_MAX_PERFORMANCE_MODE: u8 = 0x5a;
const IGI_OFFSET_MAX: u8 = 25;
const IGI_OFFSET_MUL: u8 = 2;
const IGI_RSSI_MIN: i32 = 10;
const ABS_IGI_MIN: u8 = 0xc;
const IGI_RSSI_MAX: i32 = 110;
const PD_TH_MAX_RSSI: u8 = 70;
const PD_TH_MIN_RSSI: u8 = 8;
const CCKPD_TH_MIN_RSSI: i32 = -18;
const PD_TH_BW80_CMP_VAL: u8 = 6;
const PD_TH_BW40_CMP_VAL: u8 = 3;
const PD_TH_BW20_CMP_VAL: u8 = 0;
/// Added for the AX generation only.
const PD_TH_SB_FLTR_CMP_VAL: u8 = 7;

/// `struct rtw89_dig_info` subset (no gain-index state: see module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Dig {
    pub igi_rssi: u8,
    pub igi_fa_rssi: u8,
    pub fa_rssi_ofst: u8,
    pub noisy_lv: u8,
    pub dyn_igi_max: u8,
    pub dyn_igi_min: u8,
    pub dyn_pd_th_max: u8,
    pub pd_low_th_ofst: u8,
    pub fa_th: [u16; 4],
    pub dyn_pd_th_en: bool,
    pub is_linked_pre: bool,
    pub pause_dig: bool,
    /// The OFDM PD lower bound last computed (`bak_dig`).
    pub bak_dig: u32,
    /// The CCK PD field last written (8 bits, two's complement).
    pub cck_pd: u32,
    /// `hal->support_cckpd`: 8852B cut after CAV.
    pub support_cckpd: bool,
}

impl Dig {
    pub const fn new() -> Self {
        Self {
            igi_rssi: RSSI_NOLINK,
            igi_fa_rssi: 0,
            fa_rssi_ofst: 0,
            noisy_lv: 0,
            dyn_igi_max: IGI_MAX_PERFORMANCE_MODE,
            dyn_igi_min: DYNAMIC_IGI_MIN,
            dyn_pd_th_max: 0,
            pd_low_th_ofst: PD_LOW_TH_OFFSET,
            fa_th: FA_TH_NOLINK,
            dyn_pd_th_en: true,
            is_linked_pre: false,
            pause_dig: false,
            bak_dig: 0,
            cck_pd: 0,
            support_cckpd: true,
        }
    }
}

impl Default for Dig {
    fn default() -> Self {
        Self::new()
    }
}

/// `rtw89_phy_dig_cal_under_region` (`bw` = `enum rtw89_bandwidth`).
pub fn dig_under_region(pd_low_th_ofst: u8, bw: u32) -> u8 {
    pd_low_th_ofst
        + PD_TH_SB_FLTR_CMP_VAL
        + match bw {
            1 => PD_TH_BW40_CMP_VAL,
            2 => PD_TH_BW80_CMP_VAL,
            _ => PD_TH_BW20_CMP_VAL,
        }
}

/// `__rtw89_phy_dig_dyn_pd_th`: the OFDM PD lower bound (2 dB steps above
/// the floor) for `rssi` capped at `igi_rssi`.
pub fn dig_ofdm_pd(rssi: u8, igi_rssi: u8, under_region: u8, enable: bool) -> u32 {
    if !enable {
        return 0;
    }
    let final_rssi = rssi.min(igi_rssi);
    let cca_th = final_rssi.clamp(PD_TH_MIN_RSSI + under_region, PD_TH_MAX_RSSI + under_region);
    u32::from((cca_th - under_region - PD_TH_MIN_RSSI) >> 1)
}

/// The CCK half of `rtw89_phy_dig_dyn_pd_th`: the 8-bit two's-complement
/// field `cck_cca_th - IGI_RSSI_MAX`.
pub fn dig_cck_pd(rssi: u8, igi_rssi: u8, under_region: u8) -> u32 {
    let final_rssi = i32::from(rssi.min(igi_rssi));
    // C: max_t(s8, final_rssi - under_region, CCKPD_TH_MIN_RSSI)
    let cca_th = i32::from((final_rssi - i32::from(under_region)) as i8).max(CCKPD_TH_MIN_RSSI);
    u32::from((cca_th - IGI_RSSI_MAX) as i8 as u8)
}

/// `rtw89_phy_dig_igi_offset_by_env`: `(noisy level, new offset)`.
pub fn dig_igi_offset(fa_ratio: u16, fa_th: &[u16; 4], ofst: u8) -> (u8, u8) {
    let lv = fa_th.iter().take_while(|&&t| fa_ratio >= t).count() as u8;
    let ofst = if lv == 0 && ofst < 2 {
        0
    } else {
        ofst.saturating_add(lv * IGI_OFFSET_MUL)
    };
    (lv, ofst.min(IGI_OFFSET_MAX))
}

// ── CFO ──

const CFO_TRK_ENABLE_TH: i32 = 2 << 2;
const CFO_TRK_STOP_TH_4: i32 = 30 << 2;
const CFO_TRK_STOP_TH_3: i32 = 20 << 2;
const CFO_TRK_STOP_TH_2: i32 = 10 << 2;
const CFO_TRK_STOP_TH_1: i32 = 3 << 2;
const CFO_TRK_STOP_TH: i32 = 2 << 2;
const CFO_SW_COMP_FINE_TUNE: i32 = 2 << 2;
const CFO_PERIOD_CNT: u8 = 15;
const CFO_BOUND: i32 = 64;
/// `chip->dcfo_comp_sft` (rtw8852b.c).
const DCFO_COMP_SFT: u32 = 10;
/// `B_AX_XTAL_SC_MASK`.
const XTAL_SC_MASK: u8 = 0x7f;

/// `struct rtw89_cfo_tracking_info` for one station.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cfo {
    /// The eFuse crystal cap is known and was written; `false` = the
    /// crystal is never touched (digital compensation still runs).
    pub xcap_known: bool,
    pub crystal_cap_default: u8,
    pub crystal_cap: u8,
    pub def_x_cap: u8,
    pub x_cap_ub: u8,
    pub x_cap_lb: u8,
    pub x_cap_ofst: i8,
    pub is_adjust: bool,
    pub divergence_lock_en: bool,
    pub lock_cnt: u8,
    /// Sum and count of the samples since the last decision
    /// (`cfo_tail[macid]`, `cfo_cnt[macid]`).
    pub cfo_tail: i32,
    pub cfo_cnt: u32,
    pub packet_count: u32,
    pub packet_count_pre: u32,
    /// Last average, the sample unit (kHz x 4).
    pub cfo_avg_pre: i32,
    pub dcfo_avg: i32,
    /// A crystal-cap write or read-back failed (XTAL SI timeout).
    pub xtal_errors: u16,
}

impl Cfo {
    pub const fn new() -> Self {
        Self {
            xcap_known: false,
            crystal_cap_default: 0,
            crystal_cap: 0,
            def_x_cap: 0,
            x_cap_ub: XTAL_SC_MASK,
            x_cap_lb: 1,
            x_cap_ofst: 0,
            is_adjust: false,
            divergence_lock_en: false,
            lock_cnt: 0,
            cfo_tail: 0,
            cfo_cnt: 0,
            packet_count: 0,
            packet_count_pre: 0,
            cfo_avg_pre: 0,
            dcfo_avg: 0,
            xtal_errors: 0,
        }
    }
}

impl Default for Cfo {
    fn default() -> Self {
        Self::new()
    }
}

/// The state part of `rtw89_phy_cfo_init`.  `xtal_cap` is the eFuse
/// crystal cap (`efuse->xtal_cap`, logical map 0x2B9) that the driver has
/// ALREADY written to XTAL SI XO and XI (`xtal_trim` in the glue) - this
/// function writes nothing, so the write is not done twice.  `None` =
/// unknown: the crystal is left alone.
pub fn cfo_init(cfo: &mut Cfo, xtal_cap: Option<u8>) {
    *cfo = Cfo::new();
    if let Some(x) = xtal_cap {
        let d = x & XTAL_SC_MASK;
        cfo.xcap_known = true;
        cfo.crystal_cap_default = d;
        cfo.crystal_cap = d;
        cfo.def_x_cap = d;
        cfo.x_cap_ub = (i32::from(d) + CFO_BOUND).min(0x7f) as u8;
        cfo.x_cap_lb = (i32::from(d) - CFO_BOUND).max(0x1) as u8;
    }
}

/// `rtw89_dcfo_comp_init` (AX, `cfo_hw_comp` true).
pub fn dcfo_comp_init<I: Io + ?Sized>(io: &mut I) {
    io.phy_mask(R_DCFO_OPT, B_DCFO_OPT_EN, 1);
    io.phy_mask(R_DCFO_WEIGHT, B_DCFO_WEIGHT_MSK, 8);
    io.mask32(R_AX_PWR_UL_CTRL2, B_AX_PWR_UL_CFO_MASK, 0x6);
}

/// `rtw89_phy_cfo_parse`: one frame's CFO.
///
/// What to pass: PHY status IE 1 (`RTW89_PHYSTS_IE01_CMN_OFDM`, 32 bytes;
/// IE header = type in bits 4:0 and length in bits 11:5 of its first
/// word), second 32-bit word, bits 19:8 (`RTW89_PHY_STS_IE01_W1_FD_CFO`,
/// the frequency-domain CFO; the 8852B has `cfo_src_fd`), sign-extended
/// from 12 bits (unit kHz x 4).  Only for frames that are (a) addressed
/// to this station (`to_self`) and (b) OFDM or faster, never CCK
/// (core.c `rtw89_core_parse_phy_status_ie01` / `rtw89_core_rx_process_
/// phy_ppdu`), and only while associated.
pub fn cfo_sample(cfo: &mut Cfo, cfo_s12: i16) {
    cfo.cfo_tail = cfo.cfo_tail.saturating_add(i32::from(cfo_s12));
    cfo.cfo_cnt = cfo.cfo_cnt.saturating_add(1);
    cfo.packet_count = cfo.packet_count.saturating_add(1);
}

/// Sign-extend the 12-bit CFO field of IE 1.
pub fn cfo_field_to_s12(field: u16) -> i16 {
    (((field & 0xfff) << 4) as i16) >> 4
}

/// The step `rtw89_phy_cfo_crystal_cap_adjust` takes (0 = none), with
/// its enable / stop hysteresis in `is_adjust`.
pub fn cfo_cap_step(curr_cfo: i32, is_adjust: &mut bool) -> i32 {
    if curr_cfo == 0 {
        return 0;
    }
    let a = curr_cfo.abs();
    if !*is_adjust {
        if a > CFO_TRK_ENABLE_TH {
            *is_adjust = true;
        }
    } else if a <= CFO_TRK_STOP_TH {
        *is_adjust = false;
    }
    if !*is_adjust {
        return 0;
    }
    let sign = curr_cfo.signum();
    if a > CFO_TRK_STOP_TH_4 || a > CFO_TRK_STOP_TH_3 {
        3 * sign
    } else if a > CFO_TRK_STOP_TH_2 || a > CFO_TRK_STOP_TH_1 {
        sign
    } else {
        0
    }
}

/// `rtw89_phy_cfo_set_crystal_cap` (8852B branch: XTAL SI, XO then XI,
/// both read back; the state follows what XI reads).
fn cfo_set_crystal_cap<I: Io + ?Sized>(io: &mut I, cfo: &mut Cfo, cap: u8, force: bool) {
    if !cfo.xcap_known || (!force && cfo.crystal_cap == cap) {
        return;
    }
    let ok = mac::write_xtal_si(io, mac::XTAL_SI_XTAL_SC_XO, cap, 0xff).is_ok()
        && mac::write_xtal_si(io, mac::XTAL_SI_XTAL_SC_XI, cap, 0xff).is_ok();
    let xi = super::read_xtal_si(io, mac::XTAL_SI_XTAL_SC_XI);
    match (ok, xi) {
        (true, Ok(v)) => {
            cfo.crystal_cap = v;
            cfo.x_cap_ofst = (i32::from(v) - i32::from(cfo.def_x_cap)) as i8;
        }
        // C ignores the SI status and takes whatever the read returned
        // (0 after a timeout), which would make the next step jump.  Keep
        // the last known value instead and count it.
        _ => cfo.xtal_errors = cfo.xtal_errors.saturating_add(1),
    }
}

/// `rtw89_phy_cfo_reset`: one step back towards the eFuse value.
fn cfo_reset<I: Io + ?Sized>(io: &mut I, cfo: &mut Cfo) {
    cfo.def_x_cap = cfo.crystal_cap_default & XTAL_SC_MASK;
    cfo.is_adjust = false;
    if !cfo.xcap_known || cfo.crystal_cap == cfo.def_x_cap {
        return;
    }
    let cap = if cfo.crystal_cap > cfo.def_x_cap {
        cfo.crystal_cap - 1
    } else {
        cfo.crystal_cap + 1
    };
    cfo_set_crystal_cap(io, cfo, cap, false);
}

/// `rtw89_phy_cfo_statistics_reset`.
fn cfo_statistics_reset(cfo: &mut Cfo) {
    cfo.cfo_tail = 0;
    cfo.cfo_cnt = 0;
    cfo.packet_count = 0;
    cfo.packet_count_pre = 0;
    cfo.cfo_avg_pre = 0;
}

/// The value `rtw89_dcfo_comp` writes to `R_DCFO_COMP_S0`: `curr_cfo` is
/// the average shifted left by `dcfo_comp_sft`, `dcfo_comp_val` the
/// chip's own `R_DCFO` estimate.
pub fn dcfo_comp_value(curr_cfo: i32, dcfo_comp_val: u32) -> i32 {
    curr_cfo / 625 + curr_cfo.signum() * dcfo_comp_val as i32
}

/// `rtw89_phy_cfo_dm` for one station.
fn cfo_dm<I: Io + ?Sized>(io: &mut I, cfo: &mut Cfo, linked: bool) {
    let pre_x_cap = cfo.crystal_cap;
    cfo.dcfo_avg = 0;
    if !linked {
        cfo_reset(io, cfo);
        return;
    }
    if cfo.packet_count == 0 || cfo.packet_count == cfo.packet_count_pre {
        return;
    }
    // rtw89_phy_average_cfo_calc (phy_div: 0 when the count is 0)
    let cnt = cfo.cfo_cnt.min(i32::MAX as u32) as i32;
    let (new_cfo, dcfo_avg) = if cnt == 0 {
        (0, 0)
    } else {
        (
            cfo.cfo_tail / cnt,
            ((i64::from(cfo.cfo_tail) << DCFO_COMP_SFT) / i64::from(cnt)) as i32,
        )
    };
    cfo.dcfo_avg = dcfo_avg;
    if cfo.divergence_lock_en {
        cfo.lock_cnt += 1;
        if cfo.lock_cnt > CFO_PERIOD_CNT {
            cfo.divergence_lock_en = false;
            cfo.lock_cnt = 0;
        } else {
            cfo_reset(io, cfo);
        }
        return;
    }
    if cfo.xcap_known && (cfo.crystal_cap >= cfo.x_cap_ub || cfo.crystal_cap <= cfo.x_cap_lb) {
        cfo.divergence_lock_en = true;
        cfo_reset(io, cfo);
        return;
    }
    // rtw89_phy_cfo_crystal_cap_adjust
    let step = cfo_cap_step(new_cfo, &mut cfo.is_adjust);
    if step != 0 {
        let cap = (i32::from(cfo.crystal_cap) + step).clamp(0, 127) as u8;
        cfo_set_crystal_cap(io, cfo, cap, false);
    }
    cfo.cfo_avg_pre = new_cfo;
    if cfo.crystal_cap != pre_x_cap {
        // The crystal just moved: take that out of the digital part.
        if cfo.dcfo_avg > 0 {
            cfo.dcfo_avg -= CFO_SW_COMP_FINE_TUNE << DCFO_COMP_SFT;
        } else {
            cfo.dcfo_avg += CFO_SW_COMP_FINE_TUNE << DCFO_COMP_SFT;
        }
    }
    // rtw89_dcfo_comp
    if cfo.dcfo_avg != 0 {
        let est = io.phy_get(R_DCFO, B_DCFO);
        let v = dcfo_comp_value(cfo.dcfo_avg, est);
        io.phy_mask(R_DCFO_COMP_S0, B_DCFO_COMP_S0_MSK, v as u32);
    }
    let avg = cfo.cfo_avg_pre;
    cfo_statistics_reset(cfo);
    // Kept for `status` output only (C zeroes it with the statistics).
    cfo.cfo_avg_pre = avg;
}

// ── EDCCA ──

const EDCCA_MAX: u8 = 249;
const EDCCA_TH_L2H_LB: u8 = 66;

/// `rtw89_phy_edcca_get_thre_by_rssi` (`igi_rssi` = `rssi_min >> 1`).
pub fn edcca_threshold(linked: bool, igi_rssi: u8) -> u8 {
    if !linked {
        return EDCCA_MAX;
    }
    // u8 arithmetic as in C: rssi - 110 + 128 - 3.
    igi_rssi.wrapping_add(128 - 110 - 3).max(EDCCA_TH_L2H_LB)
}

// ── the tracker ──

/// Everything `rtw89_track_work` keeps for the mechanisms above.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Track {
    pub env: EnvMonitor,
    pub dig: Dig,
    pub cfo: Cfo,
    /// `total_sta_assoc > 0`.
    pub linked: bool,
    /// The current channel context.
    pub is_2g: bool,
    /// `enum rtw89_bandwidth` (20 / 40 / 80 = 0 / 1 / 2).
    pub bw: u32,
    /// The AP's averaged RSSI (`rtwsta_link->avg_rssi`).
    pub rssi: RssiAvg,
    /// `edcca_bak.th_old`.
    pub edcca_th: u8,
    /// Ticks run / skipped, for a status line.
    pub ticks: u32,
}

impl Track {
    pub const fn new() -> Self {
        Self {
            env: EnvMonitor {
                ccx_period: 0,
                ccx_unit_idx: CCX_32_US,
                ifs_clm_mntr_time: 0,
                cck_fa: 0,
                ofdm_fa: 0,
                cck_fa_permil: 0,
                ofdm_fa_permil: 0,
                result_valid: false,
            },
            dig: Dig::new(),
            cfo: Cfo::new(),
            linked: false,
            is_2g: true,
            bw: 0,
            rssi: RssiAvg { internal: 0 },
            edcca_th: 0,
            ticks: 0,
        }
    }

    /// Call after every channel change (`bw` = `Chan::bw`).
    pub fn set_chan(&mut self, is_2g: bool, bw: u32) {
        self.is_2g = is_2g;
        self.bw = bw;
    }

    /// Association came up / went away.  The RSSI average and the CFO
    /// statistics belong to one AP, so both restart.
    pub fn set_linked(&mut self, linked: bool) {
        if self.linked != linked {
            self.rssi.reset();
            cfo_statistics_reset(&mut self.cfo);
        }
        self.linked = linked;
    }
}

impl Default for Track {
    fn default() -> Self {
        Self::new()
    }
}

/// One received frame's RSSI.
///
/// What to pass: `RTW89_PHY_STS_HDR_W0_RSSI_AVG` of the PPDU status
/// header (bits 15:8 of the first word of the PHY status that follows the
/// MAC info), the raw byte: `(dBm + 110) * 2`.  Only for frames from the
/// associated AP (Linux updates the station's average for frames whose
/// BSSID / TA matches, `rtw89_phy_stat_rssi`-side filtering by macid).
pub fn rssi_sample(st: &mut Track, rssi_raw: u8) {
    st.rssi.add(rssi_raw);
}

/// `rtw89_phy_dig_update_para`: thresholds by band and link state.
fn dig_update_para(st: &mut Track) {
    st.dig.fa_th = match (st.linked, st.is_2g) {
        (false, _) => FA_TH_NOLINK,
        (true, true) => FA_TH_2G,
        (true, false) => FA_TH_5G,
    };
    // Both bands in the C.
    st.dig.dyn_pd_th_en = true;
}

/// `rtw89_phy_dig_sdagc_follow_pagc_config`.
fn dig_sdagc_follow_pagc<I: Io + ?Sized>(io: &mut I, enable: bool) {
    let v = u32::from(enable);
    io.phy_mask(
        R_PATH0_P20_FOLLOW_BY_PAGCUGC_V2,
        B_PATH0_P20_FOLLOW_BY_PAGCUGC_EN_MSK,
        v,
    );
    io.phy_mask(
        R_PATH0_S20_FOLLOW_BY_PAGCUGC_V2,
        B_PATH0_S20_FOLLOW_BY_PAGCUGC_EN_MSK,
        v,
    );
    io.phy_mask(
        R_PATH1_P20_FOLLOW_BY_PAGCUGC_V2,
        B_PATH1_P20_FOLLOW_BY_PAGCUGC_EN_MSK,
        v,
    );
    io.phy_mask(
        R_PATH1_S20_FOLLOW_BY_PAGCUGC_V2,
        B_PATH1_S20_FOLLOW_BY_PAGCUGC_EN_MSK,
        v,
    );
}

/// `rtw89_phy_dig_dyn_pd_th`.
fn dig_dyn_pd_th<I: Io + ?Sized>(io: &mut I, st: &mut Track, rssi: u8, enable: bool) {
    let under = dig_under_region(st.dig.pd_low_th_ofst, st.bw);
    st.dig.dyn_pd_th_max = st.dig.igi_rssi;
    let pd = dig_ofdm_pd(rssi, st.dig.igi_rssi, under, enable);
    st.dig.bak_dig = pd;
    let en = u32::from(enable);
    io.phy_mask(R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK, pd);
    io.phy_mask(R_SEG0R_PD_V1, B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1, en);
    if !st.dig.support_cckpd {
        return;
    }
    let cck = dig_cck_pd(rssi, st.dig.igi_rssi, under);
    st.dig.cck_pd = cck;
    io.phy_mask(R_BMODE_PDTH_EN_V1, B_BMODE_PDTH_LIMIT_EN_MSK_V1, en);
    io.phy_mask(R_BMODE_PDTH_V1, B_BMODE_PDTH_LOWER_BOUND_MSK_V1, cck);
}

/// `rtw89_phy_dig_init` = `rtw89_phy_dig_reset` (the gain-table read of
/// `dig_update_gain_para` feeds only the gain-index path this chip does
/// not have).  `cv` = chip cut: the CCK bound exists after cut CAV (0).
pub fn dig_init<I: Io + ?Sized>(io: &mut I, st: &mut Track, cv: u8) {
    st.dig = Dig::new();
    st.dig.support_cckpd = cv > 0;
    dig_dyn_pd_th(io, st, RSSI_NOLINK, false);
    dig_sdagc_follow_pagc(io, false);
    dig_update_para(st);
}

/// `__rtw89_phy_dig`.  `rssi_dbm_min` = the weakest associated peer's
/// averaged RSSI in dBm (one station: the AP's); ignored while not
/// linked.  Uses the false-alarm permils of the last
/// [`env_monitor_track`], so call that first.
pub fn dig<I: Io + ?Sized>(io: &mut I, st: &mut Track, rssi_dbm_min: i8) {
    // rtw89_phy_dig_update_rssi_info: rssi_min >> 1 = dBm + 110.
    st.dig.igi_rssi = if st.linked {
        (i32::from(rssi_dbm_min) + 110).clamp(0, 127) as u8
    } else {
        RSSI_NOLINK
    };
    if st.dig.pause_dig {
        return;
    }
    if st.dig.is_linked_pre != st.linked {
        dig_update_para(st);
        st.dig.igi_fa_rssi = st.dig.igi_rssi;
    }
    st.dig.is_linked_pre = st.linked;

    // rtw89_phy_cal_igi_fa_rssi
    let fa_ratio = st.env.cck_fa_permil + st.env.ofdm_fa_permil;
    let (lv, ofst) = dig_igi_offset(fa_ratio, &st.dig.fa_th, st.dig.fa_rssi_ofst);
    st.dig.noisy_lv = lv;
    st.dig.fa_rssi_ofst = ofst;
    let igi_min = (i32::from(st.dig.igi_rssi) - IGI_RSSI_MIN).max(0) as u8;
    st.dig.dyn_igi_max = (igi_min + IGI_OFFSET_MAX).min(IGI_MAX_PERFORMANCE_MODE);
    st.dig.dyn_igi_min = igi_min.max(ABS_IGI_MIN);
    st.dig.igi_fa_rssi = if st.dig.dyn_igi_max >= st.dig.dyn_igi_min {
        st.dig
            .igi_fa_rssi
            .saturating_add(ofst)
            .clamp(st.dig.dyn_igi_min, st.dig.dyn_igi_max)
    } else {
        st.dig.dyn_igi_max
    };
    // rtw89_phy_dig_config_igi: nothing without `support_igi`.
    let (rssi, en) = (st.dig.igi_fa_rssi, st.dig.dyn_pd_th_en);
    dig_dyn_pd_th(io, st, rssi, en);
    dig_sdagc_follow_pagc(io, en && st.dig.igi_fa_rssi > st.dig.dyn_pd_th_max);
}

/// `rtw89_phy_dig_ctrl`.
fn dig_ctrl<I: Io + ?Sized>(io: &mut I, st: &mut Track, pause: bool, restore: bool) {
    if st.dig.pause_dig == pause {
        return;
    }
    let (pd, en) = if pause {
        (0, false)
    } else {
        (if restore { st.dig.bak_dig } else { 0 }, st.linked)
    };
    io.phy_mask(R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK, pd);
    io.phy_mask(
        R_SEG0R_PD_V1,
        B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1,
        u32::from(en),
    );
    st.dig.pause_dig = pause;
}

/// `rtw89_phy_dig_suspend`: before a scan leaves the operating channel
/// (the OFDM bound goes to 0 = most sensitive).  As in Linux the CCK
/// bound is not touched.
pub fn dig_suspend<I: Io + ?Sized>(io: &mut I, st: &mut Track) {
    dig_ctrl(io, st, true, false);
}

/// `rtw89_phy_dig_resume`: back on the operating channel.  `restore` =
/// write the bound from before the scan (Linux passes `true` when the
/// scan ends normally).
pub fn dig_resume<I: Io + ?Sized>(io: &mut I, st: &mut Track, restore: bool) {
    dig_ctrl(io, st, false, restore);
}

/// `rtw89_phy_cfo_track` in its NORMAL state: one `rtw89_phy_cfo_dm`.
pub fn cfo_track<I: Io + ?Sized>(io: &mut I, st: &mut Track) {
    let linked = st.linked;
    cfo_dm(io, &mut st.cfo, linked);
}

/// `rtw89_phy_edcca_thre_calc`.
pub fn edcca_track<I: Io + ?Sized>(io: &mut I, st: &mut Track) {
    let th = edcca_threshold(st.linked, st.dig.igi_rssi);
    if th == st.edcca_th {
        return;
    }
    st.edcca_th = th;
    let v = u32::from(th);
    io.phy_mask(R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK0, v);
    io.phy_mask(R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK1, v);
    io.phy_mask(R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK3, v);
}

/// `rtw89_phy_edcca_init` (`edcca_bak` zeroed, TX collision T2R state).
pub fn edcca_init<I: Io + ?Sized>(io: &mut I, st: &mut Track) {
    st.edcca_th = 0;
    io.phy_mask(R_TX_COLLISION_T2R_ST, B_TX_COLLISION_T2R_ST_M, 0x29);
}

/// The tracking half of `rtw89_phy_dm_init`: env monitor, DIG, digital
/// CFO compensation, EDCCA.  `xtal_cap` as for [`cfo_init`].
pub fn init<I: Io + ?Sized>(io: &mut I, st: &mut Track, cv: u8, xtal_cap: Option<u8>) {
    env_monitor_init(io, &mut st.env);
    dig_init(io, st, cv);
    cfo_init(&mut st.cfo, xtal_cap);
    dcfo_comp_init(io);
    edcca_init(io, st);
}

/// The part of `rtw89_track_work` this file owns, in its order:
/// env_monitor_track, dig, cfo_track, edcca_track.  Call every 2 s; pass
/// `scanning` = true while a scan is running (Linux returns before any of
/// them: off the operating channel the counters and the RSSI belong to
/// other channels).  The RSSI is the average fed by [`rssi_sample`].
/// DIFFERENT from Linux on purpose: linked but with no sample yet, Linux
/// reads `rssi_min` = 255 and raises the detection bound to its maximum
/// for that tick; here the no-link level (the most sensitive bound) is
/// used until a frame was measured.
pub fn track_2s<I: Io + ?Sized>(io: &mut I, st: &mut Track, scanning: bool) {
    track_2s_sel(io, st, scanning, TRK_ALL);
}

/// One bit per tracker of `track_2s_sel` (and `TRK_RFK` for the thermal /
/// DPK tracking the radio glue runs beside it): the bench switches of
/// `wifi opt track-<name>`.
pub const TRK_RFK: u8 = 1 << 0;
pub const TRK_ENV: u8 = 1 << 1;
pub const TRK_DIG: u8 = 1 << 2;
pub const TRK_CFO: u8 = 1 << 3;
pub const TRK_EDCCA: u8 = 1 << 4;
pub const TRK_ALL: u8 = 0x1F;
pub const TRK_NAMES: [(&str, u8); 5] = [
    ("rfk", TRK_RFK),
    ("env", TRK_ENV),
    ("dig", TRK_DIG),
    ("cfo", TRK_CFO),
    ("edcca", TRK_EDCCA),
];

/// `track_2s` with only the trackers of `sel` (2026-12-20: with all of
/// them on, the first board link lost its data path within seconds - TX
/// rate from HE-MCS 9 2SS 80 MHz down to MCS 3 1SS 20 MHz, unicast data
/// from the AP not received - and worked with all of them off; which one
/// does it is what the bits are for).
pub fn track_2s_sel<I: Io + ?Sized>(io: &mut I, st: &mut Track, scanning: bool, sel: u8) {
    if scanning {
        return;
    }
    st.ticks = st.ticks.wrapping_add(1);
    if sel & TRK_ENV != 0 {
        env_monitor_track(io, &mut st.env);
    }
    let raw = st.rssi.read();
    let dbm = if raw == 0 {
        RSSI_NOLINK as i8 - 110
    } else {
        raw_to_dbm(raw)
    };
    if sel & TRK_DIG != 0 {
        dig(io, st, dbm);
    }
    if sel & TRK_CFO != 0 {
        cfo_track(io, st);
    }
    if sel & TRK_EDCCA != 0 {
        edcca_track(io, st);
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::rtw89_io::{field_get, PHY_CR_BASE};
    use super::*;
    use std::collections::BTreeMap;

    /// Register map; XTAL SI writes complete at once and are kept per
    /// offset so a read returns what was written.
    #[derive(Default)]
    struct Map {
        r: BTreeMap<u32, u32>,
        xtal: BTreeMap<u32, u32>,
        xtal_dead: bool,
    }

    impl Io for Map {
        fn r32(&mut self, a: u32) -> u32 {
            *self.r.get(&a).unwrap_or(&0)
        }
        fn w32(&mut self, a: u32, v: u32) {
            if a == R_AX_WLAN_XTAL_SI_CTRL {
                if self.xtal_dead {
                    self.r.insert(a, v | B_AX_WL_XTAL_SI_CMD_POLL);
                    return;
                }
                let off = field_get(v, B_AX_WL_XTAL_SI_ADDR_MASK);
                let mode = field_get(v, B_AX_WL_XTAL_SI_MODE_MASK);
                let mut out = v & !B_AX_WL_XTAL_SI_CMD_POLL;
                if mode == XTAL_SI_NORMAL_WRITE {
                    let m = field_get(v, B_AX_WL_XTAL_SI_BITMASK_MASK);
                    let d = field_get(v, B_AX_WL_XTAL_SI_DATA_MASK);
                    let old = *self.xtal.get(&off).unwrap_or(&0);
                    self.xtal.insert(off, (old & !m) | (d & m));
                } else {
                    let d = *self.xtal.get(&off).unwrap_or(&0);
                    out = (out & !B_AX_WL_XTAL_SI_DATA_MASK)
                        | (d << B_AX_WL_XTAL_SI_DATA_MASK.trailing_zeros());
                }
                self.r.insert(a, out);
                return;
            }
            self.r.insert(a, v);
        }
        fn r16(&mut self, a: u32) -> u16 {
            self.r32(a) as u16
        }
        fn w16(&mut self, a: u32, v: u16) {
            self.w32(a, u32::from(v));
        }
        fn r8(&mut self, a: u32) -> u8 {
            self.r32(a) as u8
        }
        fn w8(&mut self, a: u32, v: u8) {
            self.w32(a, u32::from(v));
        }
        fn udelay(&mut self, _us: u32) {}
    }

    fn bb(m: &mut Map, a: u32, mask: u32) -> u32 {
        field_get(m.r32(a + PHY_CR_BASE), mask)
    }

    #[test]
    fn rssi_units() {
        assert_eq!(dbm_to_raw(-60), 100);
        assert_eq!(raw_to_dbm(100), -60);
        assert_eq!(raw_to_dbm(dbm_to_raw(-95)), -95);
        let mut a = RssiAvg::default();
        assert_eq!(a.read(), 0);
        a.add(100);
        assert_eq!(a.read(), 100);
        a.add(132); // 100 + 32 / 16
        assert_eq!(a.read(), 102);
    }

    #[test]
    fn ccx_period_and_report() {
        // 1900 ms: quotient 32 * 1900 / 2097 = 28 -> 32 us unit,
        // period = 1900 * 250 >> 3.
        assert_eq!(ccx_ms_to_period_unit(1900), (59375, 3));
        assert_eq!(ccx_ms_to_period_unit(100), (25000, 0)); // quotient 1
        assert_eq!(ccx_ms_to_period_unit(400), (50000, 1)); // quotient 6
        assert_eq!(ccx_ms_to_period_unit(5000), (2097 * 250 >> 3, 3));
        // 64 us, x4 per region, in 32 us units (>> 5).
        assert_eq!(ifs_clm_thresholds(3), ([0, 3, 9, 33], [2, 8, 32, 128]));
        assert_eq!(ccx_report(100, 1000, 0), 0);
        // (2000 * 1000 + 29687) / 59375 = 34
        assert_eq!(ccx_report(2000, 1000, 59375), 34);
        assert_eq!(ccx_report(60000, 1000, 59375), 999);
    }

    #[test]
    fn env_monitor_registers() {
        let mut m = Map::default();
        let mut e = EnvMonitor::default();
        env_monitor_init(&mut m, &mut e);
        assert_eq!(bb(&mut m, R_CCX, B_CCX_EN_MSK), 1);
        assert_eq!(bb(&mut m, R_IFS_T4, B_IFS_T4_TH_HIGH_MSK), 128);
        assert_eq!(bb(&mut m, R_IFS_T2, B_IFS_T2_TH_LOW_MSK), 3);
        assert_eq!(bb(&mut m, R_IFS_COUNTER, B_IFS_COLLECT_EN), 1);
        // First tick: nothing finished, the period is programmed.
        env_monitor_track(&mut m, &mut e);
        assert!(!e.result_valid);
        assert_eq!(bb(&mut m, R_IFS_COUNTER, B_IFS_CLM_PERIOD_MSK), 59375);
        assert_eq!(bb(&mut m, R_IFS_COUNTER, B_IFS_CLM_COUNTER_UNIT_MSK), 3);
        assert_eq!(bb(&mut m, R_CCX, B_MEASUREMENT_TRIG_MSK), 1);
        // A finished measurement with 2000 OFDM false alarms.
        m.w32(R_IFSCNT + PHY_CR_BASE, B_IFSCNT_DONE_MSK);
        m.w32(
            R_IFS_CLM_FA + PHY_CR_BASE,
            2000 << B_IFS_CLM_OFDM_FA_MSK.trailing_zeros(),
        );
        env_monitor_track(&mut m, &mut e);
        assert!(e.result_valid);
        assert_eq!((e.cck_fa_permil, e.ofdm_fa_permil), (0, 34));
    }

    #[test]
    fn dig_thresholds_match_c() {
        // under region: 16 + 7 (AX) + width.
        assert_eq!(dig_under_region(16, 0), 23);
        assert_eq!(dig_under_region(16, 1), 26);
        assert_eq!(dig_under_region(16, 2), 29);
        // Not linked: rssi 22 clamps up to 8 + 23 -> bound 0.
        assert_eq!(dig_ofdm_pd(22, 22, 23, true), 0);
        // -50 dBm = 60: (60 - 23 - 8) >> 1 = 14.
        assert_eq!(dig_ofdm_pd(60, 60, 23, true), 14);
        // The FA-raised value is capped at the RSSI itself.
        assert_eq!(dig_ofdm_pd(85, 60, 23, true), 14);
        // Upper clamp 70 + under -> (70 - 8) >> 1.
        assert_eq!(dig_ofdm_pd(120, 120, 23, true), 31);
        assert_eq!(dig_ofdm_pd(60, 60, 23, false), 0);
        // CCK: 60 - 23 - 110 = -73; floor -18 - 110 = -128.
        assert_eq!(dig_cck_pd(60, 60, 23), (-73i8) as u8 as u32);
        assert_eq!(dig_cck_pd(22, 22, 23), (-111i8) as u8 as u32);
        assert_eq!(dig_cck_pd(0, 0, 29), (-128i8) as u8 as u32);
        // Noise levels against fa_th_2g {22, 44, 66, 88}.
        assert_eq!(dig_igi_offset(0, &FA_TH_2G, 1), (0, 0));
        assert_eq!(dig_igi_offset(0, &FA_TH_2G, 6), (0, 6));
        assert_eq!(dig_igi_offset(22, &FA_TH_2G, 0), (1, 2));
        assert_eq!(dig_igi_offset(70, &FA_TH_2G, 4), (3, 10));
        assert_eq!(dig_igi_offset(500, &FA_TH_2G, 20), (4, 25));
        assert_eq!(dig_igi_offset(100, &FA_TH_NOLINK, 0), (0, 0));
    }

    #[test]
    fn dig_steps() {
        let mut m = Map::default();
        let mut st = Track::new();
        dig_init(&mut m, &mut st, 1);
        assert!(st.dig.support_cckpd);
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 0);
        assert_eq!(
            bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1),
            0
        );
        assert_eq!(
            bb(&mut m, R_BMODE_PDTH_EN_V1, B_BMODE_PDTH_LIMIT_EN_MSK_V1),
            0
        );

        // Not linked: the bound stays 0 (most sensitive), the limit bits
        // are enabled as in the C (dyn_pd_th_en is true on both bands).
        dig(&mut m, &mut st, 0);
        assert_eq!(st.dig.igi_rssi, 22);
        // igi_min 12, max min(12 + 25, 0x5a) = 37, min max(12, 0xc) = 12:
        // igi_fa_rssi 0 -> 12.
        assert_eq!(st.dig.igi_fa_rssi, 12);
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 0);
        assert_eq!(
            bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_SPATIAL_REUSE_EN_MSK_V1),
            1
        );
        // min(12, 22) - 23 = -11 -> -121
        assert_eq!(
            bb(&mut m, R_BMODE_PDTH_V1, B_BMODE_PDTH_LOWER_BOUND_MSK_V1),
            (-121i8) as u8 as u32
        );

        // Linked at -50 dBm on 2.4 GHz, quiet air.
        st.set_linked(true);
        dig(&mut m, &mut st, -50);
        assert_eq!(st.dig.fa_th, FA_TH_2G);
        assert_eq!(st.dig.igi_rssi, 60);
        assert_eq!(st.dig.igi_fa_rssi, 60);
        assert_eq!((st.dig.dyn_igi_min, st.dig.dyn_igi_max), (50, 75));
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 14);
        assert_eq!(
            bb(
                &mut m,
                R_PATH0_P20_FOLLOW_BY_PAGCUGC_V2,
                B_PATH0_P20_FOLLOW_BY_PAGCUGC_EN_MSK
            ),
            0
        );
        // Noisy: 70 permil -> level 3 -> +6: igi_fa_rssi 66 > igi_rssi, so
        // the bound stays at the RSSI's and SDAGC follows PAGC.
        st.env.ofdm_fa_permil = 70;
        dig(&mut m, &mut st, -50);
        assert_eq!((st.dig.noisy_lv, st.dig.fa_rssi_ofst), (3, 6));
        assert_eq!(st.dig.igi_fa_rssi, 66);
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 14);
        assert_eq!(
            bb(
                &mut m,
                R_PATH1_S20_FOLLOW_BY_PAGCUGC_V2,
                B_PATH1_S20_FOLLOW_BY_PAGCUGC_EN_MSK
            ),
            1
        );
        // 5 GHz thresholds after a re-link there.
        st.set_linked(false);
        dig(&mut m, &mut st, 0);
        st.set_chan(false, 2);
        st.set_linked(true);
        st.env.ofdm_fa_permil = 0;
        dig(&mut m, &mut st, -40);
        assert_eq!(st.dig.fa_th, FA_TH_5G);
        // 80 MHz: (70 - 29 - 8) >> 1 = 16
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 16);

        // Scan: bound 0, DIG frozen, then restored.
        dig_suspend(&mut m, &mut st);
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 0);
        dig(&mut m, &mut st, -40);
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 0);
        dig_resume(&mut m, &mut st, true);
        assert_eq!(bb(&mut m, R_SEG0R_PD_V1, B_SEG0R_PD_LOWER_BOUND_MSK), 16);

        // Cut CAV has no CCK bound.
        let mut st = Track::new();
        dig_init(&mut m, &mut st, 0);
        assert!(!st.dig.support_cckpd);
    }

    #[test]
    fn cfo_steps_match_c() {
        let mut adj = false;
        assert_eq!(cfo_cap_step(0, &mut adj), 0);
        assert_eq!(cfo_cap_step(8, &mut adj), 0); // not above the enable th
        assert!(!adj);
        // Above enable (8) but not above STOP_TH_1 (12): armed, no step.
        assert_eq!(cfo_cap_step(10, &mut adj), 0);
        assert!(adj);
        assert_eq!(cfo_cap_step(13, &mut adj), 1);
        assert_eq!(cfo_cap_step(-41, &mut adj), -1);
        assert_eq!(cfo_cap_step(81, &mut adj), 3);
        assert_eq!(cfo_cap_step(-200, &mut adj), -3);
        assert_eq!(cfo_cap_step(8, &mut adj), 0); // stop
        assert!(!adj);
        assert_eq!(cfo_field_to_s12(0xfff), -1);
        assert_eq!(cfo_field_to_s12(0x7ff), 2047);
        assert_eq!(cfo_field_to_s12(0x800), -2048);
        // 20 kHz average = 80 units << 10 = 81920: / 625 = 131, + estimate.
        assert_eq!(dcfo_comp_value(81920, 5), 136);
        assert_eq!(dcfo_comp_value(-81920, 5), -136);
    }

    #[test]
    fn cfo_tracking() {
        let mut m = Map::default();
        let mut st = Track::new();
        // The glue wrote the eFuse cap already.
        m.xtal.insert(u32::from(mac::XTAL_SI_XTAL_SC_XO), 0x40);
        m.xtal.insert(u32::from(mac::XTAL_SI_XTAL_SC_XI), 0x40);
        cfo_init(&mut st.cfo, Some(0x40));
        assert_eq!((st.cfo.x_cap_lb, st.cfo.x_cap_ub), (1, 0x7f));
        dcfo_comp_init(&mut m);
        assert_eq!(bb(&mut m, R_DCFO_WEIGHT, B_DCFO_WEIGHT_MSK), 8);
        assert_eq!(
            m.r32(R_AX_PWR_UL_CTRL2) & B_AX_PWR_UL_CFO_MASK,
            6 << B_AX_PWR_UL_CFO_MASK.trailing_zeros()
        );

        // No samples: nothing moves.
        st.set_linked(true);
        cfo_track(&mut m, &mut st);
        assert_eq!(st.cfo.crystal_cap, 0x40);
        // +25 kHz (100 units) on 10 frames: step +3, digital part written.
        for _ in 0..10 {
            cfo_sample(&mut st.cfo, 100);
        }
        cfo_track(&mut m, &mut st);
        assert_eq!(st.cfo.crystal_cap, 0x43);
        assert_eq!(m.xtal[&u32::from(mac::XTAL_SI_XTAL_SC_XO)], 0x43);
        assert_eq!(st.cfo.x_cap_ofst, 3);
        // dcfo_avg = (100 << 10) - (8 << 10) = 94208; / 625 = 150.
        assert_eq!(bb(&mut m, R_DCFO_COMP_S0, B_DCFO_COMP_S0_MSK), 150);
        assert_eq!((st.cfo.cfo_cnt, st.cfo.packet_count), (0, 0));
        // Small negative CFO (-2 kHz = -8): hysteresis stops, cap stays,
        // digital compensation is the negative value in 12 bits.
        for _ in 0..4 {
            cfo_sample(&mut st.cfo, -8);
        }
        cfo_track(&mut m, &mut st);
        assert_eq!(st.cfo.crystal_cap, 0x43);
        assert_eq!(
            bb(&mut m, R_DCFO_COMP_S0, B_DCFO_COMP_S0_MSK),
            (-13i32 as u32) & 0xfff
        );
        // Link lost: one step back per tick towards the eFuse value.
        st.set_linked(false);
        cfo_track(&mut m, &mut st);
        assert_eq!(st.cfo.crystal_cap, 0x42);
        cfo_track(&mut m, &mut st);
        cfo_track(&mut m, &mut st);
        cfo_track(&mut m, &mut st);
        assert_eq!(st.cfo.crystal_cap, 0x40);

        // A dead XTAL SI: the state keeps its value, the error is counted.
        m.xtal_dead = true;
        st.set_linked(true);
        for _ in 0..10 {
            cfo_sample(&mut st.cfo, 100);
        }
        cfo_track(&mut m, &mut st);
        assert_eq!(st.cfo.crystal_cap, 0x40);
        assert_eq!(st.cfo.xtal_errors, 1);

        // Unknown eFuse cap: never an XTAL SI write.
        let mut m = Map::default();
        let mut st = Track::new();
        cfo_init(&mut st.cfo, None);
        st.set_linked(true);
        for _ in 0..10 {
            cfo_sample(&mut st.cfo, 400);
        }
        cfo_track(&mut m, &mut st);
        assert!(m.xtal.is_empty());
        assert_ne!(bb(&mut m, R_DCFO_COMP_S0, B_DCFO_COMP_S0_MSK), 0);
    }

    #[test]
    fn cfo_divergence_lock() {
        let mut m = Map::default();
        let mut st = Track::new();
        m.xtal.insert(u32::from(mac::XTAL_SI_XTAL_SC_XI), 0x7e);
        cfo_init(&mut st.cfo, Some(0x60));
        assert_eq!(st.cfo.x_cap_ub, 0x7f);
        st.cfo.crystal_cap = 0x7f; // at the bound
        st.set_linked(true);
        cfo_sample(&mut st.cfo, 100);
        cfo_track(&mut m, &mut st);
        assert!(st.cfo.divergence_lock_en);
        assert_eq!(st.cfo.crystal_cap, 0x7e); // one step back
    }

    #[test]
    fn edcca_levels() {
        assert_eq!(edcca_threshold(false, 60), 249);
        // -50 dBm: 60 - 110 + 128 - 3 = 75
        assert_eq!(edcca_threshold(true, 60), 75);
        assert_eq!(edcca_threshold(true, 20), 66); // lower bound
        let mut m = Map::default();
        let mut st = Track::new();
        edcca_init(&mut m, &mut st);
        assert_eq!(
            bb(&mut m, R_TX_COLLISION_T2R_ST, B_TX_COLLISION_T2R_ST_M),
            0x29
        );
        edcca_track(&mut m, &mut st);
        assert_eq!(bb(&mut m, R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK0), 249);
        assert_eq!(bb(&mut m, R_SEG0R_EDCCA_LVL_V1, B_EDCCA_LVL_MSK3), 249);
    }

    #[test]
    fn tick_skips_while_scanning() {
        let mut m = Map::default();
        let mut st = Track::new();
        init(&mut m, &mut st, 1, None);
        let before = m.r.clone();
        track_2s(&mut m, &mut st, true);
        assert_eq!(m.r, before);
        assert_eq!(st.ticks, 0);
        st.set_linked(true);
        rssi_sample(&mut st, dbm_to_raw(-50));
        track_2s(&mut m, &mut st, false);
        assert_eq!(st.ticks, 1);
        assert_eq!(st.dig.igi_rssi, 60);
        assert_eq!(st.edcca_th, 75);
    }
}

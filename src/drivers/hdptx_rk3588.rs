//! RK3588 HDMI **hdptx** (Samsung HDPTX) PHY — TMDS bring-up for HDMI ≤ 2.0.
//!
//! Ported faithfully from mainline Linux
//! `drivers/phy/rockchip/phy-rockchip-samsung-hdptx.c`.  M1 target is **1080p60
//! (148.5 MHz)** — a fixed `rk_hdptx_tmds_ropll_cfg[]` table entry, so no dynamic
//! PLL math is needed.  Confirmed-good on this exact board: ubuntu-rockchip's
//! 5.10 kernel prints `hdptx phy pll locked!` via this same sequence.
//!
//! Register addressing: PHY block at `0xFED6_0000`, `reg_index * 4` byte offset
//! (HDPTX_REG macro, reg_stride 4).  PLL/lane lock is observed in the HDPTX **GRF**
//! at `0xFD5E_0000` (`rockchip,rk3588-hdptxphy-grf`).
//!
//! ## STATUS (2026-09-29)
//! In use on the Orange Pi 5B native HDMI-TX console path (the gap review
//! of 2026-09-29 lists HDMI-TX among the board-proven drivers; re-confirm in
//! the TRUTH board batch — this banner is not itself evidence). The CRU
//! clock/reset hooks are wired: `phy_clk_enable` → `cru_rk3588::enable_hdptx0`,
//! resets → `cru_rk3588::Hdptx0Reset` (below). UNVERIFIED: every mode other
//! than the fixed 1080p60 ROPLL table entry.
#![allow(dead_code)]

use super::hdptx_rk3588_seq as seq;

const PHY_BASE: usize = 0xFED6_0000;
const GRF_BASE: usize = 0xFD5E_0000;

/// One HDPTX PHY instance: its register block, its own HDPTX GRF, and which
/// CRU clock/reset set belongs to it. 2026-12-16 (Orange Pi 5 Plus second HDMI
/// output): the RK3588 full die has TWO identical Samsung HDPTX PHYs. Mainline
/// `rk3588-base.dtsi` `hdptxphy0: phy@fed60000` + `hdptxphy0_grf:
/// syscon@fd5e0000`; `rk3588-extra.dtsi` `hdptxphy1: phy@fed70000` +
/// `hdptxphy1_grf: syscon@fd5e4000`. The PHY driver
/// (`phy-rockchip-samsung-hdptx.c`) is instance-agnostic apart from those two
/// bases and the CRU lines, so the sequence below takes the instance instead of
/// being copied. PHY0 keeps its exact write order and addresses (5B
/// board-verified path); PHY1 is BOARD-UNVERIFIED.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Hdptx {
    phy: usize,
    grf: usize,
    id: u8,
}

/// HDPTX PHY0 (feeds HDMI TX0).
pub const PHY0: Hdptx = Hdptx {
    phy: PHY_BASE,
    grf: GRF_BASE,
    id: 0,
};
/// HDPTX PHY1 (feeds HDMI TX1; RK3588 full die only, `rk3588-extra.dtsi`).
pub const PHY1: Hdptx = Hdptx {
    phy: 0xFED7_0000,
    grf: 0xFD5E_4000,
    id: 1,
};

// HDPTX GRF (write-enable-masked: upper 16 = mask, lower 16 = value).
const GRF_HDPTX_CON0: usize = 0x00;
const GRF_HDPTX_STATUS: usize = 0x80;
const HDPTX_I_PLL_EN: u32 = 1 << 7;
const HDPTX_I_BIAS_EN: u32 = 1 << 6;
const HDPTX_I_BGR_EN: u32 = 1 << 5;
const LC_REF_CLK_SEL: u32 = 1 << 11;
// GRF_HDPTX_CON0 bit0: the PHY top-level datapath select. Reference
// rk_hdptx_phy_power_on sets it to 1 for DisplayPort and 0 for HDMI/TMDS
// (linux-hdptx.c:1681/1704). We must force 0 for HDMI — if U-Boot/reset left it
// at 1 (DP), the PHY routes our TMDS data through the DP datapath → a
// window-independent per-line shear even though the PLL/lanes still lock.
const HDPTX_MODE_SEL: u32 = 1 << 0;
const O_PLL_LOCK_DONE: u32 = 1 << 3;
const O_PHY_CLK_RDY: u32 = 1 << 2;
const O_PHY_RDY: u32 = 1 << 1;

// CMN_REG field masks used by the ROPLL apply.
const ROPLL_SDM_EN_MASK: u32 = 1 << 6;
const ROPLL_SDM_NUM_SIGN_RBR_MASK: u32 = 1 << 3;
const ROPLL_SDC_N_RBR_MASK: u32 = 0x7;
const PLL_PCG_POSTDIV_SEL_MASK: u32 = 0xf << 4;
const PLL_PCG_CLK_SEL_MASK: u32 = 0x7 << 1;
const PLL_PCG_CLK_EN_MASK: u32 = 1 << 0;

#[inline]
fn mmio_w(base: usize, off: usize, val: u32) {
    unsafe { ((base + off) as *mut u32).write_volatile(val) }
}
#[inline]
fn mmio_r(base: usize, off: usize) -> u32 {
    unsafe { ((base + off) as *const u32).read_volatile() }
}

/// Write PHY register by index (HDPTX_REG: byte offset = idx * 4).
#[inline]
fn phy_w(p: Hdptx, idx: u32, val: u32) {
    mmio_w(p.phy, (idx * 4) as usize, val);
}
#[inline]
fn phy_r(p: Hdptx, idx: u32) -> u32 {
    mmio_r(p.phy, (idx * 4) as usize)
}
/// regmap_update_bits equivalent: clear `mask`, OR in `val & mask`.
fn phy_update(p: Hdptx, idx: u32, mask: u32, val: u32) {
    let cur = phy_r(p, idx);
    phy_w(p, idx, (cur & !mask) | (val & mask));
}
/// Apply a fixed sequence whose entries are (byte_offset, value).
fn phy_write_seq(p: Hdptx, s: &[(u32, u32)]) {
    for &(off, v) in s {
        mmio_w(p.phy, off as usize, v);
    }
}

/// GRF CON0 set/clear with the write-enable mask in the upper 16 bits.
fn grf_set(p: Hdptx, bits: u32) {
    mmio_w(p.grf, GRF_HDPTX_CON0, (bits << 16) | bits);
}
fn grf_clr(p: Hdptx, bits: u32) {
    mmio_w(p.grf, GRF_HDPTX_CON0, bits << 16);
}

fn udelay() {
    // ~20 us, timer-anchored. The bare `for _ in 0..3000 { spin_loop() }` was only
    // ~1-4 us — far short of the mainline hdptx settle requirements (usleep_range
    // 10-15 us at three ROPLL post-enable points, 20-25 us at pre_power_up;
    // linux-hdptx.c:945/997/1000/1004). Too short a settle lets the PLL lock against
    // a still-creeping BIAS/BGR reference and drift its lock point = pixel-clock
    // jitter / flutter. The architected counter is live at this boot stage.
    let f = crate::arch::aarch64::counter_frequency_hz();
    crate::arch::aarch64::wait_cycles((f * 20 + 999_999) / 1_000_000);
}

/// Poll GRF status until all `mask` bits are set, or the spin budget expires.
fn poll_status(p: Hdptx, mask: u32, budget: u32) -> bool {
    let mut i = 0u32;
    loop {
        if (mmio_r(p.grf, GRF_HDPTX_STATUS) & mask) == mask {
            return true;
        }
        i += 1;
        if i > budget {
            return false;
        }
        core::hint::spin_loop();
    }
}

/// ROPLL config (one `rk_hdptx_tmds_ropll_cfg[]` row).
#[allow(dead_code)]
pub struct Ropll {
    mdiv: u32,
    mdiv_afc: u32,
    pdiv: u32,
    refdiv: u32,
    sdiv: u32,
    sdm_en: u32,
    sdm_deno: u32,
    sdm_num_sign: u32,
    sdm_num: u32,
    sdc_n: u32,
    sdc_num: u32,
    sdc_deno: u32,
}

/// 148.5 MHz (1080p60) — `{148500000,123,123,1,1,3,1,4,0,3,5,5,16}`.
const CFG_148M5: Ropll = Ropll {
    mdiv: 123,
    mdiv_afc: 123,
    pdiv: 1,
    refdiv: 1,
    sdiv: 3,
    sdm_en: 1,
    sdm_deno: 4,
    sdm_num_sign: 0,
    sdm_num: 3,
    sdc_n: 5,
    sdc_num: 5,
    sdc_deno: 16,
};

/// Faithful port of lib/math/rational.c `rational_best_approximation`. Returns
/// (best_num, best_den) bounded by max_num/max_den. Required by `ropll_calc`'s
/// SDM/SDC fraction derivation — naive Euclid picks the wrong tie-break.
fn rational_best_approximation(num: u32, den: u32, max_num: u32, max_den: u32) -> (u32, u32) {
    let (mut n, mut d) = (num as u64, den as u64);
    let (mut n0, mut d0, mut n1, mut d1) = (0u64, 1u64, 1u64, 0u64);
    loop {
        if d == 0 {
            return (n1 as u32, d1 as u32);
        }
        let a = n / d;
        let t = d;
        d = n % d;
        n = t;
        let nn = n0 + a * n1;
        let dd = d0 + a * d1;
        if nn > max_num as u64 || dd > max_den as u64 {
            let mut k = if n1 != 0 {
                (max_num as u64 - n0) / n1
            } else {
                u64::MAX
            };
            if d1 != 0 {
                k = k.min((max_den as u64 - d0) / d1);
            }
            let cand = (n0 + k * n1, d0 + k * d1);
            let err = |p: u64, q: u64| {
                if q == 0 {
                    u64::MAX
                } else {
                    (((num as u64 * q) as i128 - (den as u64 * p) as i128).unsigned_abs() as u64)
                        / q
                }
            };
            return if err(cand.0, cand.1) < err(n0, d0) {
                (cand.0 as u32, cand.1 as u32)
            } else {
                (n0 as u32, d0 as u32)
            };
        }
        n0 = n1;
        d0 = d1;
        n1 = nn;
        d1 = dd;
    }
}

/// Compute a ROPLL config for an ARBITRARY TMDS pixel rate (Hz) — the path the
/// reference uses for rates not in `rk_hdptx_tmds_ropll_cfg[]`
/// (rk_hdptx_phy_clk_pll_calc, linux-hdptx.c:1044-1113). This is what lets us
/// drive the monitor's EDID-preferred mode (e.g. 277.25 MHz for 1920x2160)
/// instead of the hardcoded 148.5 MHz table row. Verified to reproduce Armbian's
/// captured 277.25 values exactly (mdiv=116, sdiv=1, sdm 23/45, sdc n5/4/15).
pub fn ropll_calc(rate_hz: u64) -> Option<Ropll> {
    const FREF: u32 = 24000;
    const NN: u32 = 8;
    if rate_hz / 200 > 0x0fff_ffff {
        return None;
    }
    let fout = (rate_hz / 200) as u32;
    let mut sdiv = 16u32;
    while sdiv >= 1 {
        if sdiv % 2 == 1 && sdiv != 1 {
            sdiv -= 1;
            continue;
        }
        let fvco = fout * sdiv;
        if !(2_000_000..=4_000_000).contains(&fvco) {
            sdiv -= 1;
            continue;
        }
        let mdiv = (fvco + FREF - 1) / FREF; // DIV_ROUND_UP
        if !(20..=255).contains(&mdiv) {
            sdiv -= 1;
            continue;
        }
        let error = FREF * mdiv - fvco;
        let (mut sdm_en, mut sdm_deno, mut sdm_num_sign, mut sdm_num) = (0u32, 0u32, 0u32, 0u32);
        let (mut sdc_n, mut sdc_num, mut sdc_deno) = (0u32, 0u32, 0u32);
        if error != 0 {
            let mut sdc = 0u32;
            let mut s = 264_000u32;
            while s <= 750_000 {
                if s * NN > FREF * mdiv {
                    sdc = s;
                    break;
                }
                s += FREF;
            }
            if sdc != 0 {
                let (k, lc) = rational_best_approximation(error, sdc / 16, 127, 255);
                let (k_sub, lc_sub) =
                    rational_best_approximation(sdc * NN - FREF * mdiv, sdc, 127, 255);
                if k > 0 {
                    sdm_en = 1;
                    sdm_deno = lc;
                    sdm_num_sign = 1;
                    sdm_num = k;
                    sdc_n = NN - 3;
                    sdc_num = k_sub;
                    sdc_deno = lc_sub;
                }
            }
        }
        return Some(Ropll {
            mdiv,
            mdiv_afc: mdiv,
            pdiv: 1,
            refdiv: 1,
            sdiv: sdiv - 1,
            sdm_en,
            sdm_deno,
            sdm_num_sign,
            sdm_num,
            sdc_n,
            sdc_num,
            sdc_deno,
        });
    }
    None
}

/// `rk_hdptx_tmds_ropll_cmn_config` PLL-parameter writes (CMN_REG indices).
fn ropll_apply(p: Hdptx, c: &Ropll, bpc: u32) {
    phy_w(p, 0x0051, c.mdiv);
    phy_w(p, 0x0055, c.mdiv_afc);
    phy_w(p, 0x0059, (c.pdiv << 4) | c.refdiv);
    phy_w(p, 0x005a, c.sdiv << 4);
    phy_update(p, 0x005e, ROPLL_SDM_EN_MASK, c.sdm_en << 6);
    if c.sdm_en == 0 {
        phy_update(p, 0x005e, 0xf, 0);
    }
    phy_update(p, 0x0064, ROPLL_SDM_NUM_SIGN_RBR_MASK, c.sdm_num_sign << 3);
    phy_w(p, 0x0060, c.sdm_deno);
    phy_w(p, 0x0065, c.sdm_num);
    phy_update(p, 0x0069, ROPLL_SDC_N_RBR_MASK, c.sdc_n);
    phy_w(p, 0x006c, c.sdc_num);
    phy_w(p, 0x0070, c.sdc_deno);
    // CMN_REG0074 = 0x04, byte-exact to the mainline PHY (rk_phy_hdptx_hdmi.c
    // hdptx_ropll_cmn_config writes CMN_REG0074 = 0x04). bit0 = ROPLL_SSC_EN = 0
    // (SSC off — the reference relies on exactly this), bit2 = SDC_NDIV_RSTN = 1.
    // A prior version did `phy_update(p, 0x0074, 0x3, 0x2)` which left the register at
    // 0x06, SETTING the undocumented bit1 — not written anywhere in the reference —
    // which perturbs the SDM/SDC fractional-N modulator and can shift the locked
    // frequency slightly. Write the reference value flat instead.
    phy_w(p, 0x0074, 0x04);
    phy_update(p, 0x0086, PLL_PCG_POSTDIV_SEL_MASK, c.sdiv << 4);
    phy_update(p, 0x0086, PLL_PCG_CLK_SEL_MASK, ((bpc - 8) >> 1) << 1);
    phy_update(p, 0x0086, PLL_PCG_CLK_EN_MASK, 1);
}

#[derive(Clone, Copy)]
enum PhyReset {
    Apb,
    Init,
    Cmn,
    Lane,
}

// ── CRU hooks (wired to cru_rk3588.rs) ──────────────────────────────────────
use super::cru_rk3588;

fn phy_clk_enable(p: Hdptx) {
    if p.id == 0 {
        cru_rk3588::enable_hdptx0();
    } else {
        cru_rk3588::enable_hdptx1();
    }
}
fn cru_line(which: PhyReset) -> cru_rk3588::Hdptx0Reset {
    match which {
        PhyReset::Apb => cru_rk3588::Hdptx0Reset::Apb,
        PhyReset::Init => cru_rk3588::Hdptx0Reset::Init,
        PhyReset::Cmn => cru_rk3588::Hdptx0Reset::Cmn,
        PhyReset::Lane => cru_rk3588::Hdptx0Reset::Lane,
    }
}
fn reset_assert(p: Hdptx, which: PhyReset) {
    if p.id == 0 {
        cru_rk3588::hdptx0_reset_assert(cru_line(which));
    } else {
        cru_rk3588::hdptx1_reset(cru_line(which), true);
    }
}
fn reset_deassert(p: Hdptx, which: PhyReset) {
    if p.id == 0 {
        cru_rk3588::hdptx0_reset_deassert(cru_line(which));
    } else {
        cru_rk3588::hdptx1_reset(cru_line(which), false);
    }
}

/// Bring up the hdptx PHY for HDMI TMDS at 148.5 MHz (1080p60), 8bpc.
///
/// Mirrors `rk_hdptx_ropll_tmds_cmn_config` + `_mode_config` +
/// `post_enable_pll`/`post_enable_lane`.  Returns `true` once PLL **and** lane
/// lock are observed in the GRF (the `hdptx phy lane locked!` condition).
pub fn enable_tmds_with_cfg(cfg: &Ropll, bpc: u32, highbr: bool) -> bool {
    enable_tmds_with_cfg_on(PHY0, cfg, bpc, highbr)
}

/// [`enable_tmds_with_cfg`] on a chosen PHY instance (PHY1 = HDMI TX1,
/// 2026-12-16, BOARD-UNVERIFIED).
pub fn enable_tmds_with_cfg_on(p: Hdptx, cfg: &Ropll, bpc: u32, highbr: bool) -> bool {
    phy_clk_enable(p);

    // rk_hdptx_pre_power_up
    reset_assert(p, PhyReset::Apb);
    udelay();
    reset_deassert(p, PhyReset::Apb);
    reset_assert(p, PhyReset::Lane);
    reset_assert(p, PhyReset::Cmn);
    reset_assert(p, PhyReset::Init);
    grf_clr(p, HDPTX_I_PLL_EN | HDPTX_I_BIAS_EN | HDPTX_I_BGR_EN);

    // Select the HDMI/TMDS datapath (HDPTX_MODE_SEL = 0). Reference does this in
    // the HDMI branch of rk_hdptx_phy_power_on (linux-hdptx.c:1703-1704). Without
    // it the PHY can stay in the DP datapath the reset/U-Boot left, mis-routing
    // our TMDS lanes → window-independent shear.
    grf_clr(p, HDPTX_MODE_SEL);

    // tmds_ropll_cmn_config
    grf_clr(p, LC_REF_CLK_SEL);
    phy_write_seq(p, seq::COMMON_CMN_INIT_SEQ);
    phy_write_seq(p, seq::TMDS_CMN_INIT_SEQ);
    ropll_apply(p, cfg, bpc);

    // rk_hdptx_post_enable_pll
    grf_set(p, HDPTX_I_BIAS_EN | HDPTX_I_BGR_EN);
    udelay();
    reset_deassert(p, PhyReset::Init);
    udelay();
    grf_set(p, HDPTX_I_PLL_EN);
    udelay();
    reset_deassert(p, PhyReset::Cmn);
    if !poll_status(p, O_PHY_CLK_RDY, 2_000_000) {
        return false;
    }

    // tmds_ropll_mode_config: the LNTOP lane topology encodes the TMDS bit-clock
    // ratio. For HDMI-2.0 rates > 340 MHz (bit-rate >= 3.4 Gbps, e.g. 4K@60 =
    // 594 MHz) the sink uses 1/40 ratio + scrambling → HIGHBR sequence. For
    // <= 340 MHz (1080p60 = 148.5, 1920x2160@60 = 277.25) it is 1/10 → LOWBR.
    // Mirrors `hdptx_ropll_tmds_mode_config`'s `if (bit_rate >= 3400000)` branch.
    phy_write_seq(p, seq::COMMON_SB_INIT_SEQ);
    phy_w(p, 0x0200, 0x06);
    phy_write_seq(
        p,
        if highbr {
            seq::TMDS_LNTOP_HIGHBR_SEQ
        } else {
            seq::TMDS_LNTOP_LOWBR_SEQ
        },
    );
    phy_w(p, 0x0206, 0x07);
    phy_write_seq(p, seq::COMMON_LANE_INIT_SEQ);
    phy_write_seq(p, seq::TMDS_LANE_INIT_SEQ);

    // rk_hdptx_post_enable_lane
    reset_deassert(p, PhyReset::Lane);
    grf_set(p, HDPTX_I_BIAS_EN | HDPTX_I_BGR_EN);
    phy_w(p, 0x0207, 0x0f); // LNTOP_REG(0207): 4 lanes, non-FRL

    poll_status(p, O_PHY_RDY | O_PLL_LOCK_DONE, 2_000_000)
}

/// Fixed 1080p60 (148.5 MHz) bring-up — fallback when no EDID is readable.
pub fn enable_tmds_1080p60() -> bool {
    enable_tmds_with_cfg(&CFG_148M5, 8, false) // 148.5 MHz < 340 → LOWBR
}

/// Fixed 1080p60 on a chosen PHY instance (2026-12-16: HDMI TX1 bring-up,
/// BOARD-UNVERIFIED for PHY1).
pub fn enable_tmds_1080p60_on(p: Hdptx) -> bool {
    enable_tmds_with_cfg_on(p, &CFG_148M5, 8, false)
}

/// GRF status word of a PHY instance (bit3 PLL lock, bit2 clk ready, bit1 PHY
/// ready). Caller must have the PHY's apb clock on (read only after bring-up).
pub fn grf_status_on(p: Hdptx) -> u32 {
    mmio_r(p.grf, GRF_HDPTX_STATUS)
}

/// Power the PHY datapath down again (GRF PLL/BIAS/BGR enables off + lane/cmn
/// resets held), used by `hdmi1 off`. Mirrors `rk_hdptx_phy_power_off`'s
/// "assert lane/cmn/init, clear GRF enables" order.
pub fn power_off_on(p: Hdptx) {
    reset_assert(p, PhyReset::Lane);
    reset_assert(p, PhyReset::Cmn);
    reset_assert(p, PhyReset::Init);
    grf_clr(p, HDPTX_I_PLL_EN | HDPTX_I_BIAS_EN | HDPTX_I_BGR_EN);
}

/// Bring up the hdptx PHY for an ARBITRARY HDMI pixel rate (Hz), computing the
/// ROPLL config from the rate. This is what drives the monitor's EDID-preferred
/// mode (e.g. 277.25 MHz for native 1920x2160). Both 148.5 and 277.25 MHz are
/// < 340 MHz TMDS, so the same low-bit-rate lane sequence applies. Returns false
/// if the rate has no valid ROPLL solution or the PHY fails to lock.
pub fn enable_tmds_for_rate(rate_hz: u64, bpc: u32) -> bool {
    // HDMI 1.4 caps TMDS at 340 MHz; above that (4K@60 = 594 MHz) is HDMI 2.0,
    // requiring the HIGHBR (1/40-ratio) lane topology + scrambling.
    let highbr = rate_hz > 340_000_000;
    match ropll_calc(rate_hz) {
        Some(cfg) => enable_tmds_with_cfg(&cfg, bpc, highbr),
        None => false,
    }
}

/// True if `rate_hz` is an HDMI-2.0 (>340 MHz TMDS) rate that needs scrambling +
/// 1/40 clock ratio. Single source of truth shared by the PHY, the dw-hdmi-qp
/// scrambler, and the sink SCDC config.
#[inline]
pub fn is_hdmi20_rate(rate_hz: u64) -> bool {
    rate_hz > 340_000_000
}

/// Diagnostic read-backs for the PHY datapath selects, dumped at boot to verify
/// numerically vs the reference:
///   .0 = GRF_HDPTX_CON0  (bit0 HDPTX_MODE_SEL must be 0 for HDMI; bits 5/6/7 =
///        BGR/BIAS/PLL enables; bit11 LC_REF_CLK_SEL)
///   .1 = PHY LNTOP_REG(0200)  (bit2 HDMI_MODE, bit1 HDMI_TMDS_FRL_SEL)
pub fn dump_phy_datapath() -> (u32, u32) {
    (mmio_r(GRF_BASE, GRF_HDPTX_CON0), phy_r(PHY0, 0x200))
}

/// Snapshot of the ROPLL CMN registers actually programmed into the PHY, for
/// diffing against Armbian's known-good 277.25 MHz capture. Order:
/// [0x51 mdiv, 0x55 mdiv_afc, 0x59 pdiv/refdiv, 0x5a sdiv, 0x5e sdm_en,
///  0x60 sdm_deno, 0x64 sdm_num_sign, 0x65 sdm_num, 0x69 sdc_n, 0x6c sdc_num,
///  0x70 sdc_deno, 0x74 SSC, 0x86 PCG/postdiv, GRF_STATUS].
pub fn phy_cmn_snapshot() -> [u32; 14] {
    [
        phy_r(PHY0, 0x51),
        phy_r(PHY0, 0x55),
        phy_r(PHY0, 0x59),
        phy_r(PHY0, 0x5a),
        phy_r(PHY0, 0x5e),
        phy_r(PHY0, 0x60),
        phy_r(PHY0, 0x64),
        phy_r(PHY0, 0x65),
        phy_r(PHY0, 0x69),
        phy_r(PHY0, 0x6c),
        phy_r(PHY0, 0x70),
        phy_r(PHY0, 0x74),
        phy_r(PHY0, 0x86),
        mmio_r(GRF_BASE, GRF_HDPTX_STATUS),
    ]
}

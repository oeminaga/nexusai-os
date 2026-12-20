//! RK3588 PMU-CRU — I2S1 audio-clock bring-up (Orange Pi 5B ES8388 path);
//! since 2026-12-16 also the I2S0 chain (main CRU + PD_AUDIO) for the
//! Orange Pi 5 Plus / 5 Ultra ES8388, further down (BOARD-UNVERIFIED).
//!
//! This is a *deliberately small, separate* module rather than an addition to
//! `cru_rk3588.rs`; fold it back at a convenient later merge.
//!
//! Why this exists: on the Orange Pi 5B the ES8388 is the I2S *master* for
//! BCLK/LRCK, but it needs the 12.288 MHz MCLK reference from I2S1's MCLKOUT
//! pin (codec node: `clocks = <&cru I2S1_8CH_MCLKOUT>;
//! assigned-clock-rates = <12288000>`). The skeleton+BL31 boot chain programs
//! none of this, so without it the codec produces no BCLK and the I2S1 TX
//! FIFO never drains (board round 3, 2026-07-12: `say tone` → "write failed").
//!
//! I2S1 is in the **PMU clock domain** — NOT the main CRU. Authoritative
//! source `.state/hdmi-ref/clk-rk3588.c` lines 2199–2222 (+ macro defs in
//! `.state/hdmi-ref/clk-rockchip.h` 482/509/510: PMU_CRU regmap offset
//! 0x30000 from the main CRU, CLKSEL base +0x300, CLKGATE base +0x800 →
//! MMIO base 0xFD7F_0000, matching TF-A's PMU1CRU_BASE):
//!
//!   GATE(HCLK_I2S1_8CH, …,               PMU_CLKGATE_CON(2), 7)
//!   COMPOSITE_NOMUX(CLK_I2S1_8CH_TX_SRC, "cpll",
//!                                        PMU_CLKSEL_CON(5), 2, 5, DFLAGS,
//!                                        PMU_CLKGATE_CON(2), 8)
//!   COMPOSITE_FRACMUX(CLK_I2S1_8CH_TX_FRAC, "clk_i2s1_8ch_tx_src",
//!                                        PMU_CLKSEL_CON(6), 0,
//!                                        PMU_CLKGATE_CON(2), 9, &tx_fracmux)
//!   tx_fracmux: MUX(CLK_I2S1_8CH_TX,     PMU_CLKSEL_CON(7), 0, 2)  [line 532]
//!       parents { tx_src, tx_frac, i2s1_mclkin, xin12m } → select 1 (frac)
//!   GATE(MCLK_I2S1_8CH_TX, …,            PMU_CLKGATE_CON(2), 10)
//!   MUX(I2S1_8CH_MCLKOUT, …,             PMU_CLKSEL_CON(9), 2, 2)
//!       parents { mclk_i2s1_8ch_tx, mclk_i2s1_8ch_rx, xin12m } → select 0
//!
//! Divider arithmetic (invariants pinned by a host test):
//!   CPLL = 1500 MHz (standard RK3588 clock plan, set by the vendor
//!   miniloader/DDR-init blob — UNVERIFIED under the skeleton chain; a wrong
//!   CPLL yields a wrong MCLK = still no audio, never damage).
//!   tx_src  = CPLL / 2            = 750 MHz    (CON5 [6:2] = div-1 = 1)
//!   tx_frac = 750 MHz * 256/15625 = 12.288 MHz (CON6 = n<<16 | m; exact:
//!             750e6 * 256 = 192e9; 192e9 / 15625 = 12_288_000)
//!   Rockchip frac rules: n < m (output below parent, 256 < 15625 ✓); parent
//!   ≥ 20× output for jitter (750/12.288 ≈ 61× ✓); both fit 16-bit fields.
//!
//! Round-1 note: this module previously ungated main-CRU CLKGATE_CON30 bits
//! 2/5 as a best-effort guess. Per clk-rk3588.c lines 1402–1409 those are
//! NPU CM0 gates (HCLK_NPU_CM0_ROOT group) — wrong domain entirely
//! (enable-only, so harmless on silicon, but they were mystery writes and
//! have been deleted).

/// PMU1 CRU MMIO base (TF-A rk3588_def.h PMU1CRU_BASE; equals main CRU
/// 0xFD7C_0000 + the clk driver's RK3588_PMU_CRU_BASE regmap offset 0x30000).
const PMU1CRU_BASE: usize = 0xFD7F_0000;
const PMU_CLKSEL_CON_BASE: usize = 0x0300;
const PMU_CLKGATE_CON_BASE: usize = 0x0800;

/// MCLK divider plan (see module header for the arithmetic).
pub const MCLK_SRC_DIV: u32 = 2; // CPLL 1500 MHz / 2 = 750 MHz
pub const MCLK_FRAC_N: u32 = 256; // 750 MHz * 256 / 15625 = 12.288 MHz
pub const MCLK_FRAC_M: u32 = 15625;
pub const CPLL_HZ: u64 = 1_500_000_000;
pub const MCLK_HZ: u64 = 12_288_000;

#[inline]
fn pmucru_write(offset: usize, val: u32) {
    // SAFETY: MMIO write into the PMU1 CRU block.
    unsafe {
        ((PMU1CRU_BASE + offset) as *mut u32).write_volatile(val);
    }
}

#[inline]
fn pmu_sel_write(con: usize, val: u32) {
    pmucru_write(PMU_CLKSEL_CON_BASE + con * 4, val);
}

/// Un-gate (enable) one branch in a PMU_CLKGATE_CON register.
/// HIWORD-masked: bit[n]=0 → enabled; write (1<<(n+16)) to drive it low.
#[inline]
fn pmu_ungate(con: usize, bit: u32) {
    pmucru_write(PMU_CLKGATE_CON_BASE + con * 4, 1 << (bit + 16));
}

/// Program the I2S1 TX MCLK chain to 12.288 MHz and route it to the MCLKOUT
/// pin feeding the ES8388. Idempotent; program/enable-only (no clock is ever
/// gated off); safe to call unconditionally before codec bring-up.
pub fn enable_i2s1_mclkout() {
    // AHB clock for the I2S1 controller MMIO.
    pmu_ungate(2, 7); // HCLK_I2S1_8CH

    // Integer pre-divider: CPLL / 2 = 750 MHz.
    // PMU_CLKSEL_CON5 field [6:2] (width 5) = div - 1, HIWORD-masked.
    pmu_sel_write(5, (0x1fu32 << (2 + 16)) | ((MCLK_SRC_DIV - 1) << 2));

    // Fractional divider: 750 MHz * 256 / 15625 = 12.288 MHz exactly.
    // PMU_CLKSEL_CON6 is a full 32-bit frac register (numerator [31:16],
    // denominator [15:0]) — NOT hiword-masked (Rockchip frac convention).
    pmu_sel_write(6, (MCLK_FRAC_N << 16) | MCLK_FRAC_M);

    // Fracmux: clk_i2s1_8ch_tx ← parent 1 (clk_i2s1_8ch_tx_frac).
    // PMU_CLKSEL_CON7 field [1:0], HIWORD-masked (bits [6:2] hold the RX
    // integer divider — untouched thanks to the mask).
    pmu_sel_write(7, (0x3u32 << 16) | 1);

    // MCLKOUT mux: i2s1_8ch_mclkout ← parent 0 (mclk_i2s1_8ch_tx).
    // PMU_CLKSEL_CON9 field [3:2], HIWORD-masked.
    pmu_sel_write(9, 0x3u32 << (2 + 16));

    // Un-gate the TX src, frac, and mclk branches.
    pmu_ungate(2, 8); // CLK_I2S1_8CH_TX_SRC
    pmu_ungate(2, 9); // CLK_I2S1_8CH_TX_FRAC
    pmu_ungate(2, 10); // MCLK_I2S1_8CH_TX
}

// ════════════════════════════════════════════════════════════════════════════
// I2S0_8CH (main CRU + PD_AUDIO) — Orange Pi 5 Plus / 5 Ultra ES8388 path
// ════════════════════════════════════════════════════════════════════════════
//
// 2026-12-16, BOARD-UNVERIFIED (QEMU has no I2S; nothing here has run on
// silicon).  The 5 Plus and 5 Ultra DTs join their ES8388 to i2s0_8ch
// (i2s@fe470000), not to I2S1, and make the SoC the bit/frame clock master
// (`simple-audio-card,bitclock-master = <&daicpu>`,
// rk3588-orangepi-5.dtsi).  Unlike I2S1 (PMU1CRU, always-on domain), I2S0
// sits in the MAIN CRU and in power domain PD_AUDIO
// (rk3588-base.dtsi `i2s0_8ch: power-domains = <&power RK3588_PD_AUDIO>`):
// MMIO to the controller with the domain off can stall the bus, so the
// domain is powered first and the bring-up refuses if it does not come up.
//
// Every number below is from mainline Linux; file + identifier per value:
//
// PD_AUDIO (drivers/pmdomain/rockchip/pm-domains.c):
//   [RK3588_PD_AUDIO] = DOMAIN_RK3588("audio", 0x4, BIT(4), 0, 0x0,
//                         BIT(28), BIT(19), 0x4, BIT(1), BIT(17), ...)
//   rk3588_pmu: pwr_offset 0x14c, req_offset 0x10c, idle_offset 0x120,
//     ack_offset 0x118, mem_pwr_offset 0x1a0, chain_status_offset 0x1f0,
//     mem_status_offset 0x1f8, repair_status_offset 0x290.
//   PMU base: rk3588-base.dtsi `pmu@fd8d8000` (= cru_rk3588 PMU_BASE).
//   The domain's own clocks (rk3588-base.dtsi `power-domain@RK3588_PD_AUDIO`
//   clocks): HCLK_AUDIO_ROOT, PCLK_AUDIO_ROOT.
//
// Clocks (drivers/clk/rockchip/clk-rk3588.c; RK3588_CLKSEL_CON(x) = 0x300 +
// 4x, RK3588_CLKGATE_CON(x) = 0x800 + 4x, RK3588_SOFTRST_CON(x) = 0xa00 + 4x,
// RK3588_MODE_CON0 = 0x280, RK3588_PLL_CON(x) = 4x, drivers/clk/rockchip/
// clk.h; main CRU = rk3588-base.dtsi `cru: clock-controller@fd7c0000`):
//   COMPOSITE_NODIV(HCLK_AUDIO_ROOT, ..., CLKGATE_CON(7), 0)
//   COMPOSITE_NODIV(PCLK_AUDIO_ROOT, ..., CLKGATE_CON(7), 1)
//   GATE(HCLK_I2S0_8CH, ...,               CLKGATE_CON(7), 4)
//   COMPOSITE(CLK_I2S0_8CH_TX_SRC, gpll_aupll_p {gpll, aupll},
//             CLKSEL_CON(24), mux 9 w1, div 4 w5, CLKGATE_CON(7), 5)
//   COMPOSITE_FRACMUX(CLK_I2S0_8CH_TX_FRAC, CLKSEL_CON(25), CLKGATE_CON(7), 6)
//   rk3588_i2s0_8ch_tx_fracmux: MUX(CLK_I2S0_8CH_TX, clk_i2s0_8ch_tx_p
//             {tx_src, tx_frac, i2s0_mclkin, xin12m}, CLKSEL_CON(26), 0 w2)
//   GATE(MCLK_I2S0_8CH_TX, ...,            CLKGATE_CON(7), 7)
//   COMPOSITE(CLK_I2S0_8CH_RX_SRC, gpll_aupll_p,
//             CLKSEL_CON(26), mux 7 w1, div 2 w5, CLKGATE_CON(7), 8)
//   COMPOSITE_FRACMUX(CLK_I2S0_8CH_RX_FRAC, CLKSEL_CON(27), CLKGATE_CON(7), 9)
//   rk3588_i2s0_8ch_rx_fracmux: MUX(CLK_I2S0_8CH_RX, ..., CLKSEL_CON(28), 0 w2)
//   GATE(MCLK_I2S0_8CH_RX, ...,            CLKGATE_CON(7), 10)
//   MUX(I2S0_8CH_MCLKOUT, i2s0_8ch_mclkout_p {mclk_tx, mclk_rx, xin12m},
//             CLKSEL_CON(28), 2 w2)
//   GATE_GRF(I2S0_8CH_MCLKOUT_TO_IO, ..., RK3588_SYSGRF_SOC_CON6, 0, GFLAGS,
//             grf_type_sys)  [mainline 02b9b0bb6269 + 946352b2f88f]
//   GFLAGS = CLK_GATE_HIWORD_MASK | CLK_GATE_SET_TO_DISABLE: write the bit's
//   mask with the bit 0 to OPEN a gate.  Frac registers are NOT hiword:
//   numerator [31:16], denominator [15:0], rate = parent * num / den
//   (clk.c `rockchip_clk_register_frac_branch` mshift 16 / nshift 0,
//   clk-fractional-divider.c).
//   RK3588_SYSGRF_SOC_CON6 = 0x0318 (include/soc/rockchip/rk3588_grf.h),
//   SYS_GRF = rk3588-base.dtsi `sys_grf: syscon@fd58c000`.
//   PLLs: `[aupll] = PLL(pll_rk3588, PLL_AUPLL, ..., RK3588_PLL_CON(96),
//   RK3588_MODE_CON0, 6, 15, ...)`, `[gpll] = ... RK3588_PLL_CON(112),
//   RK3588_MODE_CON0, 2, 15, ...`; decode per clk-pll.c (see
//   [`rk3588_pll_rate_hz`]).
// Resets (drivers/clk/rockchip/rst-rk3588.c, SOFTRST_CON(7)):
//   SRST_H_AUDIO_BIU 2, SRST_P_AUDIO_BIU 3, SRST_H_I2S0_8CH 4,
//   SRST_M_I2S0_8CH_TX 7, SRST_M_I2S0_8CH_RX 10.  Only ever DE-asserted.
//
// MCLK = 12.288 MHz (codec node `assigned-clock-rates = <12288000>` on
// I2S0_8CH_MCLKOUT, rk3588-orangepi-5.dtsi; = mclk-fs 256 x 48 kHz).  The DT
// assigns AUPLL (786.432 MHz, cru `assigned-clock-rates`) as the parent of
// both I2S0 sources, but our boot chain may leave AUPLL unprogrammed, and
// GPLL has been seen at 297 MHz instead of 1188 (cru_rk3588::gpll_rate_hz).
// So the plan reads the LIVE PLLs, never reprograms one, prefers AUPLL as
// the DT does and falls back to GPLL; see [`plan_i2s0_mclk`].

/// Main CRU base (rk3588-base.dtsi `cru: clock-controller@fd7c0000`).
const CRU_BASE: usize = 0xFD7C_0000;
const CRU_CLKSEL_CON_BASE: usize = 0x0300;
const CRU_CLKGATE_CON_BASE: usize = 0x0800;
const CRU_SOFTRST_CON_BASE: usize = 0x0A00;
/// RK3588_MODE_CON0.
const CRU_MODE_CON0: usize = 0x0280;
/// RK3588_PLL_CON(96) / (112): AUPLL / GPLL CON0; CON1/CON2/CON6 follow at
/// +4 / +8 / +0x18 (clk-pll.c RK3588_PLLCON(i) = i * 4).
const AUPLL_CON0: usize = 96 * 4;
const GPLL_CON0: usize = 112 * 4;
/// MODE_CON0 field shifts of the two PLLs (clk-rk3588.c PLL(..., 6, ...) /
/// PLL(..., 2, ...)); 2-bit field, 1 = normal (PLL output).
const AUPLL_MODE_SHIFT: u32 = 6;
const GPLL_MODE_SHIFT: u32 = 2;
/// SYS_GRF SOC_CON6 (I2S MCLK output-to-IO gates).
const SYS_GRF_SOC_CON6: usize = 0xFD58_C000 + 0x0318;

/// I2S0 clock/reset bits in CLKGATE_CON(7) / SOFTRST_CON(7) (see above).
const I2S0_GATE_CON: usize = 7;
const AUDIO_ROOT_GATES: u32 = (1 << 0) | (1 << 1);
const I2S0_GATES: u32 = (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 8) | (1 << 9) | (1 << 10);
const I2S0_RESETS: u32 = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 7) | (1 << 10);

/// Integer source divider ahead of the frac stage: 1, so the frac sees
/// the whole PLL (rockchip_fractional_approximation, clk.c, likewise asks
/// for the source's parent rate when the source is below 20x the target).
pub const I2S0_SRC_DIV: u32 = 1;
/// Largest MCLK error the plan accepts: 1000 ppm (0.1 %, 1.7 cents of
/// pitch).  OUR acceptance bound, not a SoC value: every PLL rate the plan
/// is expected to see (AUPLL 786.432, GPLL 297 / 594 / 1188 MHz) comes out
/// within 1 ppm, so the bound only refuses a PLL at an unexpected rate.
pub const MCLK_TOLERANCE_PPM: u64 = 1000;
/// `rockchip_fractional_approximation` (clk.c): a frac whose input is
/// below 20x its output is not used (`rate * 20 > p_rate`).
pub const FRAC_MIN_RATIO: u64 = 20;

/// The `gpll_aupll_p` mux index of a source (clk-rk3588.c).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MclkParent {
    Gpll = 0,
    Aupll = 1,
}

/// One I2S0 MCLK chain setting: source mux + divider, frac num/den.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct I2s0MclkPlan {
    pub parent: MclkParent,
    pub parent_hz: u64,
    pub num: u32,
    pub den: u32,
    /// parent / I2S0_SRC_DIV * num / den (Hz, truncated).
    pub mclk_hz: u64,
}

/// Live rate of an RK3588 general PLL from its registers, as mainline
/// clk-pll.c `rockchip_rk3588_pll_get_params` + `_recalc_rate`:
///   m = CON0[9:0], p = CON1[5:0], s = CON1[8:6], k = CON2[15:0] as s16
///   ("16 bit two's complement", clk.h `rockchip_pll_rate_table.k`),
///   Fout = (24 MHz * m / p + 24 MHz * k / (p * 65536)) >> s.
/// `mode` is the MODE_CON0 field: 0 = slow (xin24m), 1 = normal; anything
/// else, a powered-down PLL (CON1 bit 13, RK3588_PLLCON1_PWRDOWN) or an
/// unlocked one (CON6 bit 15, RK3588_PLLCON6_LOCK_STATUS) gives 0 (unusable).
pub const fn rk3588_pll_rate_hz(mode: u32, con0: u32, con1: u32, con2: u32, con6: u32) -> u64 {
    const FIN: i64 = 24_000_000;
    match mode {
        0 => return FIN as u64,
        1 => {}
        _ => return 0,
    }
    if con1 & (1 << 13) != 0 || con6 & (1 << 15) == 0 {
        return 0;
    }
    let m = (con0 & 0x3ff) as i64;
    let p = (con1 & 0x3f) as i64;
    let s = (con1 >> 6) & 0x7;
    let k = (con2 & 0xffff) as u16 as i16 as i64;
    if p == 0 {
        return 0;
    }
    let mut rate = FIN * m / p;
    if k != 0 {
        rate += FIN * k / (p * 65536); // div_s64: truncates toward zero
    }
    if rate <= 0 {
        return 0;
    }
    (rate as u64) >> s
}

/// Linux lib/math/rational.c `rational_best_approximation`, transcribed
/// (continued fractions, with the semi-convergent test), returning
/// (numerator, denominator) with each at most its max.
pub const fn rational_best_approximation(
    given_num: u64,
    given_den: u64,
    max_num: u64,
    max_den: u64,
) -> (u64, u64) {
    let (mut n, mut d) = (given_num, given_den);
    let (mut n0, mut d1) = (0u64, 0u64);
    let (mut n1, mut d0) = (1u64, 1u64);
    loop {
        if d == 0 {
            break;
        }
        let dp = d;
        let a = n / d;
        d = n % d;
        n = dp;
        let n2 = n0 + a * n1;
        let d2 = d0 + a * d1;
        if n2 > max_num || d2 > max_den {
            let mut t = u64::MAX;
            if d1 != 0 {
                t = (max_den - d0) / d1;
            }
            if n1 != 0 {
                let tn = (max_num - n0) / n1;
                if tn < t {
                    t = tn;
                }
            }
            if d1 == 0 || 2 * t > a || (2 * t == a && d0 * dp > d1 * d) {
                n1 = n0 + t * n1;
                d1 = d0 + t * d1;
            }
            break;
        }
        n0 = n1;
        n1 = n2;
        d0 = d1;
        d1 = d2;
    }
    (n1, d1)
}

/// MCLK plan from one parent: `None` when the parent is below 20x MCLK,
/// the frac cannot divide down (num >= den) or the result misses
/// [`MCLK_TOLERANCE_PPM`].  The frac fields are 16 bits wide (clk.c
/// mwidth = nwidth = 16, not zero-based: max 0xFFFF each,
/// clk-fractional-divider.c `clk_fractional_divider_general_approximation`).
pub const fn plan_from_parent(parent: MclkParent, parent_hz: u64) -> Option<I2s0MclkPlan> {
    let src = parent_hz / I2S0_SRC_DIV as u64;
    if src == 0 || src < FRAC_MIN_RATIO * MCLK_HZ {
        return None;
    }
    let (num, den) = rational_best_approximation(MCLK_HZ, src, 0xFFFF, 0xFFFF);
    if num == 0 || den == 0 || num >= den {
        return None;
    }
    let mclk = src * num / den;
    let err = if mclk > MCLK_HZ {
        mclk - MCLK_HZ
    } else {
        MCLK_HZ - mclk
    };
    if err * 1_000_000 > MCLK_TOLERANCE_PPM * MCLK_HZ {
        return None;
    }
    Some(I2s0MclkPlan {
        parent,
        parent_hz,
        num: num as u32,
        den: den as u32,
        mclk_hz: mclk,
    })
}

/// I2S0 MCLK plan: AUPLL first (the DT's `assigned-clock-parents`), GPLL
/// otherwise.  Rates are the live ones ([`rk3588_pll_rate_hz`]).
pub const fn plan_i2s0_mclk(aupll_hz: u64, gpll_hz: u64) -> Option<I2s0MclkPlan> {
    match plan_from_parent(MclkParent::Aupll, aupll_hz) {
        Some(p) => Some(p),
        None => plan_from_parent(MclkParent::Gpll, gpll_hz),
    }
}

/// The register writes of one plan, in order: (absolute address, value).
/// Pure so the host tests pin every word.  CLKSEL_CON(24/26/28) are hiword
/// writes touching only the named fields (CON24 [1:0]/[3:2] hold the audio
/// root muxes, CON28 [9:4] I2S2's source); CON25/27 are whole frac words.
/// RX is set up exactly like TX: Linux enables mclk_rx too
/// (rockchip_i2s_tdm.c `i2s_tdm_prepare_enable_mclk`), and in trcm tx-only
/// mode only mclk_tx's rate is ever set, so RX gets the same defined
/// 12.288 MHz instead of a reset-default rate.
pub fn i2s0_mclk_writes(plan: I2s0MclkPlan) -> [(usize, u32); 6] {
    let sel = |con: usize| CRU_BASE + CRU_CLKSEL_CON_BASE + con * 4;
    let mux = plan.parent as u32;
    let div = I2S0_SRC_DIV - 1;
    let frac = (plan.num << 16) | plan.den;
    [
        // TX source: mux bit 9, div [8:4].
        (
            sel(24),
            (((1 << 9) | (0x1F << 4)) << 16) | (mux << 9) | (div << 4),
        ),
        (sel(25), frac),
        // TX fracmux [1:0] = 1 (tx_frac); RX source mux bit 7, div [6:2].
        (
            sel(26),
            ((0x3 | (1 << 7) | (0x1F << 2)) << 16) | 1 | (mux << 7) | (div << 2),
        ),
        (sel(27), frac),
        // RX fracmux [1:0] = 1 (rx_frac); MCLKOUT mux [3:2] = 0 (mclk_tx).
        (sel(28), ((0x3 | (0x3 << 2)) << 16) | 1),
        // I2S0_8CH_MCLKOUT_TO_IO: SOC_CON6 bit 0 cleared = gate open.
        (SYS_GRF_SOC_CON6, 1 << 16),
    ]
}

#[inline]
fn mmio_w(addr: usize, val: u32) {
    // SAFETY: a CRU / PMU / SYS_GRF register named in the header above.
    unsafe { (addr as *mut u32).write_volatile(val) }
}

#[inline]
fn mmio_r(addr: usize) -> u32 {
    // SAFETY: as `mmio_w`.
    unsafe { (addr as *const u32).read_volatile() }
}

/// Live PLL rate (see [`rk3588_pll_rate_hz`]).
fn live_pll_hz(con0: usize, mode_shift: u32) -> u64 {
    let r = |i: usize| mmio_r(CRU_BASE + con0 + i * 4);
    let mode = (mmio_r(CRU_BASE + CRU_MODE_CON0) >> mode_shift) & 0x3;
    rk3588_pll_rate_hz(mode, r(0), r(1), r(2), r(6))
}

/// (AUPLL Hz, GPLL Hz) as running now.
pub fn live_audio_plls_hz() -> (u64, u64) {
    (
        live_pll_hz(AUPLL_CON0, AUPLL_MODE_SHIFT),
        live_pll_hz(GPLL_CON0, GPLL_MODE_SHIFT),
    )
}

/// Poll `cond` up to ~1e6 times (each poll is one MMIO read, so this is
/// well above Linux's 10 ms `readx_poll_timeout_atomic` budget).
fn poll(mut cond: impl FnMut() -> bool) -> bool {
    for _ in 0..1_000_000u32 {
        if cond() {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

// rk3588_pmu offsets and the PD_AUDIO masks (pm-domains.c, see header).
const PMU_BASE: usize = 0xFD8D_8000;
const PMU_PWR: usize = 0x14c;
const PMU_REQ: usize = 0x10c;
const PMU_IDLE: usize = 0x120;
const PMU_ACK: usize = 0x118;
const PMU_MEM_PWR: usize = 0x1a0;
const PMU_CHAIN_STATUS: usize = 0x1f0;
const PMU_MEM_STATUS: usize = 0x1f8;
const PMU_REPAIR_STATUS: usize = 0x290;
const PD_AUDIO_PWR_OFFSET: usize = 0x4;
const PD_AUDIO_PWR: u32 = 1 << 4;
const PD_AUDIO_MEM_OFFSET: usize = 0x0;
const PD_AUDIO_MEM_STATUS: u32 = 1 << 28;
const PD_AUDIO_REPAIR: u32 = 1 << 19;
const PD_AUDIO_REQ_OFFSET: usize = 0x4;
const PD_AUDIO_REQ: u32 = 1 << 1;
const PD_AUDIO_IDLE: u32 = 1 << 17;

fn pmu_r(off: usize) -> u32 {
    mmio_r(PMU_BASE + off)
}

fn pmu_w(off: usize, val: u32) {
    mmio_w(PMU_BASE + off, val);
}

/// Power PD_AUDIO up, as mainline pm-domains.c `rockchip_pd_power(pd, true)`
/// does for it: nothing when `rockchip_pmu_domain_is_on` (repair status
/// bit 19 set); else domain clocks on, `rockchip_do_pmu_set_power_domain`
/// (pwr bit 4 cleared, memory re-power `rockchip_pmu_domain_mem_reset` when
/// the memory was on before, wait for the domain), then
/// `rockchip_pmu_set_idle_request(pd, false)` (wait ack and idle clear).
/// Linux's SMC that tells firmware to keep the domain on across suspend is
/// not issued (no suspend here).  Err = the step that timed out.
pub fn power_on_pd_audio() -> Result<(), &'static str> {
    let is_on = || pmu_r(PMU_REPAIR_STATUS) & PD_AUDIO_REPAIR != 0;
    if is_on() {
        return Ok(());
    }
    // pd->clks: HCLK_AUDIO_ROOT + PCLK_AUDIO_ROOT (left on: the I2S needs
    // them afterwards anyway).
    mmio_w(
        CRU_BASE + CRU_CLKGATE_CON_BASE + I2S0_GATE_CON * 4,
        AUDIO_ROOT_GATES << 16,
    );
    let mem_on = || pmu_r(PMU_MEM_STATUS + PD_AUDIO_MEM_OFFSET) & PD_AUDIO_MEM_STATUS == 0;
    let was_mem_on = mem_on();
    pmu_w(PMU_PWR + PD_AUDIO_PWR_OFFSET, PD_AUDIO_PWR << 16);
    if was_mem_on {
        let chain_on = || pmu_r(PMU_CHAIN_STATUS + PD_AUDIO_MEM_OFFSET) & PD_AUDIO_MEM_STATUS != 0;
        if !poll(chain_on) {
            return Err("pd-audio-chain");
        }
        // udelay(20): >= 20 us at any core clock up to 2.4 GHz (one
        // iteration is at least one cycle).
        for _ in 0..100_000u32 {
            core::hint::spin_loop();
        }
        pmu_w(
            PMU_MEM_PWR + PD_AUDIO_PWR_OFFSET,
            PD_AUDIO_PWR | (PD_AUDIO_PWR << 16),
        );
        if !poll(|| !mem_on()) {
            return Err("pd-audio-mem-off");
        }
        pmu_w(PMU_MEM_PWR + PD_AUDIO_PWR_OFFSET, PD_AUDIO_PWR << 16);
        if !poll(mem_on) {
            return Err("pd-audio-mem-on");
        }
    }
    if !poll(is_on) {
        return Err("pd-audio-on");
    }
    pmu_w(PMU_REQ + PD_AUDIO_REQ_OFFSET, PD_AUDIO_REQ << 16);
    if !poll(|| pmu_r(PMU_ACK) & PD_AUDIO_IDLE == 0) {
        return Err("pd-audio-ack");
    }
    if !poll(|| pmu_r(PMU_IDLE) & PD_AUDIO_IDLE == 0) {
        return Err("pd-audio-idle");
    }
    Ok(())
}

/// Bring I2S0_8CH up for the ES8388 (5 Plus / 5 Ultra): PD_AUDIO, resets
/// released, the MCLK chain at 12.288 MHz on the I2S0 MCLK pad.  Returns
/// the plan used.  Program/enable-only: no clock is gated off, no reset is
/// asserted, no PLL is touched.  BOARD-UNVERIFIED.
pub fn enable_i2s0_mclkout() -> Result<I2s0MclkPlan, &'static str> {
    power_on_pd_audio()?;
    let (aupll, gpll) = live_audio_plls_hz();
    let Some(plan) = plan_i2s0_mclk(aupll, gpll) else {
        return Err("i2s0-no-mclk-parent");
    };
    // Bus clocks first (MMIO to the controller and the BIU need them),
    // then release the resets: BIUs, HCLK, both MCLK domains.
    mmio_w(
        CRU_BASE + CRU_CLKGATE_CON_BASE + I2S0_GATE_CON * 4,
        (AUDIO_ROOT_GATES | (1 << 4)) << 16,
    );
    mmio_w(
        CRU_BASE + CRU_SOFTRST_CON_BASE + I2S0_GATE_CON * 4,
        I2S0_RESETS << 16,
    );
    // Rates and muxes while the MCLK gates are still as found, then open
    // the whole chain (as `enable_i2s1_mclkout` orders it).
    for (addr, val) in i2s0_mclk_writes(plan) {
        mmio_w(addr, val);
    }
    mmio_w(
        CRU_BASE + CRU_CLKGATE_CON_BASE + I2S0_GATE_CON * 4,
        I2S0_GATES << 16,
    );
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_mclk_divider_arithmetic_is_exact() {
        // CPLL / src_div * n / m must be exactly 12.288 MHz, no remainder.
        let src = CPLL_HZ / MCLK_SRC_DIV as u64;
        assert_eq!(CPLL_HZ % MCLK_SRC_DIV as u64, 0);
        assert_eq!((src * MCLK_FRAC_N as u64) % MCLK_FRAC_M as u64, 0);
        assert_eq!(src * MCLK_FRAC_N as u64 / MCLK_FRAC_M as u64, MCLK_HZ);
        // Rockchip frac-divider constraints: n < m (output below parent),
        // both fit their 16-bit fields, parent >= 20x output for jitter.
        assert!(MCLK_FRAC_N < MCLK_FRAC_M);
        assert!(MCLK_FRAC_N <= 0xFFFF && MCLK_FRAC_M <= 0xFFFF);
        assert!(src >= 20 * MCLK_HZ);
        // Integer divider value fits the 5-bit CON5 field.
        assert!(MCLK_SRC_DIV >= 1 && (MCLK_SRC_DIV - 1) <= 0x1F);
    }

    // ── I2S0 (5 Plus / 5 Ultra), 2026-12-16 ──────────────────────────────

    /// CON0/CON1/CON2 words of a clk-rk3588.c `RK3588_PLL_RATE(rate, p, m,
    /// s, k)` entry, locked, powered up.
    fn pll(p: u32, m: u32, s: u32, k: i16) -> (u32, u32, u32, u32) {
        (m, p | (s << 6), u32::from(k as u16), 1 << 15)
    }

    #[test]
    fn pll_decode_matches_mainline_recalc() {
        let rate = |(c0, c1, c2, c6): (u32, u32, u32, u32)| rk3588_pll_rate_hz(1, c0, c1, c2, c6);
        // RK3588_PLL_RATE(1188000000, 2, 198, 1, 0) / (594000000, 2, 198, 2, 0)
        assert_eq!(rate(pll(2, 198, 1, 0)), 1_188_000_000);
        assert_eq!(rate(pll(2, 198, 2, 0)), 594_000_000);
        assert_eq!(rate(pll(2, 198, 3, 0)), 297_000_000);
        // RK3588_PLL_RATE(786432000, 2, 262, 2, 9437): recalc_rate's integer
        // steps (24e6*262/2 + div_s64(24e6*9437, 2*65536)) >> 2.
        assert_eq!(rate(pll(2, 262, 2, 9437)), 786_431_991);
        // A negative k (two's complement) lowers the rate.
        assert!(rate(pll(2, 262, 2, -100)) < rate(pll(2, 262, 2, 0)));
        // Slow mode = xin24m; deep slow, powered down, unlocked = unusable.
        let (c0, c1, c2, c6) = pll(2, 198, 1, 0);
        assert_eq!(rk3588_pll_rate_hz(0, c0, c1, c2, c6), 24_000_000);
        assert_eq!(rk3588_pll_rate_hz(2, c0, c1, c2, c6), 0);
        assert_eq!(rk3588_pll_rate_hz(1, c0, c1 | (1 << 13), c2, c6), 0);
        assert_eq!(rk3588_pll_rate_hz(1, c0, c1, c2, 0), 0);
    }

    #[test]
    fn rational_approximation_matches_linux_semantics() {
        // Exact ratios come back reduced.
        assert_eq!(
            rational_best_approximation(12_288_000, 1_188_000_000, 0xFFFF, 0xFFFF),
            (128, 12_375)
        );
        // AUPLL as recalc reports it: the 1/64 convergent, not a huge pair.
        assert_eq!(
            rational_best_approximation(12_288_000, 786_431_991, 0xFFFF, 0xFFFF),
            (1, 64)
        );
        // Bounded: never above the field maximum.
        let (n, d) = rational_best_approximation(1, 1_000_003, 0xFFFF, 0xFFFF);
        assert!(n <= 0xFFFF && d <= 0xFFFF);
    }

    #[test]
    fn i2s0_mclk_plan_prefers_aupll_and_falls_back_to_gpll() {
        // DT rates: AUPLL 786.432 MHz -> 1/64.
        let p = plan_i2s0_mclk(786_431_991, 1_188_000_000).unwrap();
        assert_eq!(p.parent, MclkParent::Aupll);
        assert_eq!((p.num, p.den), (1, 64));
        assert!(p.mclk_hz.abs_diff(MCLK_HZ) <= 1);
        // AUPLL left in slow mode (24 MHz, below 20x): GPLL at any of the
        // rates this board chain has shown.
        for (gpll, num, den) in [
            (1_188_000_000u64, 128, 12_375),
            (594_000_000, 256, 12_375),
            (297_000_000, 512, 12_375),
        ] {
            let p = plan_i2s0_mclk(24_000_000, gpll).unwrap();
            assert_eq!(p.parent, MclkParent::Gpll);
            assert_eq!((p.num, p.den), (num, den));
            assert_eq!(p.mclk_hz, MCLK_HZ);
        }
        // Nothing usable: refused, never guessed.
        assert_eq!(plan_i2s0_mclk(0, 24_000_000), None);
        assert_eq!(plan_i2s0_mclk(0, 200_000_000), None); // < 20 x 12.288 MHz
    }

    #[test]
    fn i2s0_mclk_register_words() {
        let p = plan_i2s0_mclk(786_431_991, 0).unwrap();
        let w = i2s0_mclk_writes(p);
        assert_eq!(w[0], (0xFD7C_0360, 0x03F0_0200)); // CON24: aupll, div 1
        assert_eq!(w[1], (0xFD7C_0364, 0x0001_0040)); // CON25: 1/64
        assert_eq!(w[2], (0xFD7C_0368, 0x00FF_0081)); // CON26: tx frac, rx aupll /1
        assert_eq!(w[3], (0xFD7C_036C, 0x0001_0040)); // CON27: 1/64
        assert_eq!(w[4], (0xFD7C_0370, 0x000F_0001)); // CON28: rx frac, mclkout = tx
        assert_eq!(w[5], (0xFD58_C318, 0x0001_0000)); // SOC_CON6 bit 0 open
        let g = plan_i2s0_mclk(24_000_000, 1_188_000_000).unwrap();
        let w = i2s0_mclk_writes(g);
        assert_eq!(w[0].1, 0x03F0_0000); // gpll, div 1
        assert_eq!(w[1].1, (128 << 16) | 12_375);
        assert_eq!(w[2].1, 0x00FF_0001);
        // Gate / reset words: CLKGATE_CON(7) bits 0,1,4..10; SOFTRST_CON(7)
        // bits 2,3,4,7,10 (de-assert only).
        assert_eq!(I2S0_GATES | AUDIO_ROOT_GATES, 0x07F3);
        assert_eq!(I2S0_RESETS, 0x049C);
    }
}

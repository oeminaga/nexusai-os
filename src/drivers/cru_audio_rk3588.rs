//! RK3588 PMU-CRU — I2S1 audio-clock bring-up (Orange Pi 5B ES8388 path)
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
}

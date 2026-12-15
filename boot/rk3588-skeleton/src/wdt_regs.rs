//! RK3588 watchdog + global-reset register facts (FAULT workstream,
//! 2026-09-29).  Single source of truth shared by the first stage
//! (`mod wdt_regs;`), the kernel (`kernel::wdt_regs` via `#[path]`, like
//! `boot_control`/`boot_measurement`) and the host tests.  Pure: constants
//! and arithmetic only — no MMIO, no asm!, no crate deps.
//!
//! Sources (every value is board-verify — see the FAULT plan's Board batch):
//!   * WDT base `0xFEAF_0000`: TF-A `plat/rockchip/rk3588/rk3588_def.h`
//!     `WDT_NS_BASE`; mainline arch/arm64/boot/dts/rockchip/rk3588-base.dtsi
//!     `wdt: watchdog@feaf0000` ("rockchip,rk3588-wdt", "snps,dw-wdt",
//!     clocks `TCLK_WDT0/PCLK_WDT0`, `GIC_SPI` 315).
//!   * DW-WDT register map + fixed TOPs (period = 2^(16+TOP) tclk cycles),
//!     kick value 0x76: Linux `drivers/watchdog/dw_wdt.c`.
//!   * `tclk_wdt0` parent xin24m, gate `CLKGATE_CON(15)` bit 1; `pclk_wdt0` gate
//!     `CLKGATE_CON(15)` bit 0: Linux drivers/clk/rockchip/clk-rk3588.c.
//!   * CRU `GLB_RST_ST` 0xC04 / `GLB_SRST_FST` 0xC08 (value 0xFDB9) /
//!     `GLB_RST_CON` 0xC10: Linux drivers/clk/rockchip/clk.h `RK3588_GLB`_*,
//!     TF-A soc.h `CRU_GLB`_* + `GLB_SRST_FST_CFG_VAL`.
//!   * `RESET_ROUTING`: verbatim from TF-A soc.c `system_reset_init()` (minus
//!     the TSADC iomux line, which belongs to the SOAK thermal workstream).
//!     BL31 runs it on the BL31 chain; the first stage runs it on BOTH
//!     chains so a WDT expiry resets the `SoC` even when no BL31 is resident
//!     (image-orangepi-5b-llm).
//!   * PMU1GRF `os_reg`[n] at 0x200 + 4n, `rst_sts` at 0x230: U-Boot
//!     arch/arm/include/asm/arch-rockchip/grf_rk3588.h `struct rk3588_pmu1grf`;
//!     `os_reg`[2..5] carry DDR size (U-Boot `drivers/ram/rockchip/sdram_rk3588.c`),
//!     so the kernel uses `os_reg`[7] for its reset scratch word.
#![allow(dead_code)]

pub const WDT_NS_BASE: usize = 0xFEAF_0000;
pub const WDT_CR: usize = 0x00;
pub const WDT_TORR: usize = 0x04;
pub const WDT_CCVR: usize = 0x08;
pub const WDT_CRR: usize = 0x0C;
pub const WDT_STAT: usize = 0x10;
pub const WDT_EOI: usize = 0x14;
pub const WDT_COMP_PARAMS_1: usize = 0xF4;
pub const WDT_CR_EN: u32 = 1 << 0;
/// Response mode: 0 = system reset on expiry (what we want), 1 = IRQ first.
pub const WDT_CR_RMOD: u32 = 1 << 1;
pub const COMP_PARAMS_1_USE_FIX_TOP: u32 = 1 << 6;
pub const DW_WDT_KICK: u32 = 0x76;
pub const DW_WDT_CLK_HZ: u32 = 24_000_000;
/// First-stage timeout: the longest fixed TOP (~89.5 s) — covers SD load,
/// hashing, BL31 and early kmain until the kernel reprograms it.
pub const SKELETON_TOP: u8 = 15;

pub const fn torr_value(top: u8) -> u32 {
    let t = (top & 0xF) as u32;
    t | (t << 4)
}

pub const fn dw_wdt_period_ms(top: u8, clk_hz: u32) -> u64 {
    ((1u64 << (16 + (top & 0xF) as u64)) * 1000) / clk_hz as u64
}

/// Smallest fixed TOP whose period is >= `ms` (TOP 15 when none is).
pub fn dw_wdt_top_for_ms(ms: u32, clk_hz: u32) -> u8 {
    let mut top = 0u8;
    while top < 15 {
        if dw_wdt_period_ms(top, clk_hz) >= u64::from(ms) {
            return top;
        }
        top += 1;
    }
    15
}

pub const CRU_BASE: usize = 0xFD7C_0000;
pub const CRU_GLB_RST_ST: usize = 0xC04;
pub const CRU_GLB_SRST_FST: usize = 0xC08;
pub const CRU_GLB_RST_CON: usize = 0xC10;
pub const GLB_SRST_FST_VALUE: u32 = 0xFDB9;
pub const CRU_CLKGATE_CON15: usize = 0x800 + 15 * 4;
/// HIWORD write-enable for bits 0 (`pclk_wdt0`) and 1 (`tclk_wdt0`), data 0 = ungated.
pub const WDT0_CLK_UNGATE: u32 = 0b11 << 16;

pub const PMU1GRF_BASE: usize = 0xFD58_A000;
pub const PMU1GRF_OS_REG7: usize = 0x200 + 7 * 4;
pub const PMU1GRF_RST_STS: usize = 0x230;
pub const BUSSGRF_BASE: usize = 0xFD58_6000;
pub const PMU1SGRF_BASE: usize = 0xFD58_2000;

/// (absolute address, value) pairs, in TF-A `system_reset_init()` order.
// 2026-10-29 (IEC 62304 §5.5.2): `N * 4` terms are GRF register indices
// documented in the per-line comments; keep the index arithmetic visible.
#[allow(clippy::identity_op)]
pub const RESET_ROUTING: [(usize, u32); 6] = [
    // wdt_ns0~4 + tsadc trigger the FIRST global reset; global reset and
    // wdt trigger the pmu reset.
    (CRU_BASE + CRU_GLB_RST_CON, 0xFFDF),
    // BUSSGRF SGRF_SOC_CON(2): enable wdt_s, wdt_ns reset.
    (BUSSGRF_BASE + 2 * 4, 0x0C00_0C00),
    // PMU1GRF_SOC_CON(1): reset pulse width = 0xffff.
    (PMU1GRF_BASE + 1 * 4, 0xFFFF_FFFF),
    // PMU1SGRF_SOC_CON(0) (offset 0 — written bare, clippy::erasing_op):
    // enable first/tsadc/wdt reset OUTPUT (drives the PMIC reset line —
    // board-verify whether RK806 then restores rails).
    (PMU1SGRF_BASE, 0x0007_0007),
    // PMU1GRF_SOC_CON(7): hold pmu1_grf + pmu1_ioc across the global reset
    // (this is what keeps PMU1GRF_OS_REG7, our scratch word, alive).
    (PMU1GRF_BASE + 7 * 4, 0x3000_3000),
    // PMU1SGRF_SOC_CON(14): pmu1sgrf hold.
    (PMU1SGRF_BASE + 14 * 4, 0x0020_0020),
];

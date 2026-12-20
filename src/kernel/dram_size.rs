//! Runtime DRAM size detection for RK3588 from the Rockchip `sys_reg`
//! encoding the vendor DDR-init blob leaves in PMU1GRF `os_reg[2..5]`.
//!
//! This mirrors U-Boot's `rockchip_sdram_size()` (GPL-2.0,
//! `arch/arm/mach-rockchip/sdram.c`) with the bitfield constants from
//! `arch/arm/include/asm/arch-rockchip/sdram.h` — the same source U-Boot's
//! `drivers/ram/rockchip/sdram_rk3588.c` sums as
//! `size(os_reg[2]) + size(os_reg[4])`.  Why it exists: the high-DRAM model
//! heap clamps its window to the FITTED size (`highdram.rs`), which was a
//! build-time `NEXUSAI_RAM_GB` — a 16 GiB board shipped as an 8 GiB image
//! silently wasted half its DRAM (operator ask 2026-10-08: "let the OS
//! identify the RAM").  The DDR blob's own density decode is the ground
//! truth; the build env stays as fallback when the decode is implausible,
//! and the boot sweep remains the final gate regardless.
//!
//! Pure math, no hardware access — the host test suite links and drives it
//! directly.

/// DDR3 encoding (only used to exclude the DDR4 bank-group path).
const DRAM_TYPE_DDR4: u32 = 0;
/// LPDDR5 encoding (bank count decodes upward on this type).
const DRAM_TYPE_LPDDR5: u32 = 9;

/// One `sys_reg2/sys_reg3` pair covers up to two channels (`ch_num` loop in
/// the C original).  Returns the pair's total capacity in MiB.
fn sdram_size_mb(sys_reg2: u32, sys_reg3: u32) -> u64 {
    let version = (sys_reg3 >> 28) & 0xF;
    let mut dram_type = (sys_reg2 >> 13) & 0x7;
    if version >= 3 {
        dram_type |= ((sys_reg3 >> 12) & 0x3) << 3;
    }
    let ch_num = 1 + ((sys_reg2 >> 12) & 0x1);
    let mut size_mb = 0u64;
    for ch in 0..ch_num {
        let rank = 1 + ((sys_reg2 >> (11 + ch * 16)) & 0x1);
        let cs0_col = 9 + ((sys_reg2 >> (9 + ch * 16)) & 0x3);
        let mut cs1_col = cs0_col;
        let bk = if dram_type == DRAM_TYPE_LPDDR5 {
            3 + ((sys_reg2 >> (8 + ch * 16)) & 0x1)
        } else {
            3 - ((sys_reg2 >> (8 + ch * 16)) & 0x1)
        };
        let (cs0_row, cs1_row);
        if version >= 2 {
            cs1_col = 9 + ((sys_reg3 >> (ch * 2)) & 0x3);
            let lo0 = (sys_reg2 >> (6 + ch * 16)) & 0x3;
            let hi0 = (sys_reg3 >> (5 + ch * 2)) & 0x1;
            let lo1 = (sys_reg2 >> (4 + ch * 16)) & 0x3;
            let hi1 = (sys_reg3 >> (4 + ch * 2)) & 0x1;
            // Mirror of the C special case: (high<<2)+low == 7 encodes 12.
            cs0_row = if (hi0 << 2) + lo0 == 7 {
                12
            } else {
                13 + lo0 + (hi0 << 2)
            };
            cs1_row = if (hi1 << 2) + lo1 == 7 {
                12
            } else {
                13 + lo1 + (hi1 << 2)
            };
        } else {
            cs0_row = 13 + ((sys_reg2 >> (6 + ch * 16)) & 0x3);
            cs1_row = 13 + ((sys_reg2 >> (4 + ch * 16)) & 0x3);
        }
        let bw = 2u32
            .checked_shr((sys_reg2 >> (2 + ch * 16)) & 0x3)
            .unwrap_or(0);
        let row_3_4 = (sys_reg2 >> (30 + ch)) & 0x1;
        let bg = if dram_type == DRAM_TYPE_DDR4 {
            let dbw = (sys_reg2 >> (ch * 16)) & 0x3;
            if dbw == 2 {
                2
            } else {
                1
            }
        } else {
            0
        };
        // chipsize_mb = 1 << (row + col + bk + bg + bw - 20); a shift sum
        // below 20 is an invalid encoding, not a small chip.
        let Some(shift) = (cs0_row + cs0_col + bk + bg + bw).checked_sub(20) else {
            continue;
        };
        let mut chip_mb = 1u64 << shift;
        if rank > 1 && cs1_row <= cs0_row && cs1_col <= cs0_col {
            chip_mb += chip_mb >> ((cs0_row - cs1_row) + (cs0_col - cs1_col));
        }
        if row_3_4 == 1 {
            chip_mb = chip_mb * 3 / 4;
        }
        size_mb += chip_mb;
    }
    size_mb
}

/// Total detected DRAM in bytes from the four PMU1GRF `os_reg` words
/// (`os_reg[2]`, `os_reg[3]`, `os_reg[4]`, `os_reg[5]`).  `None` when the
/// decode is implausible — zero, a non-SKU total (< 2 GiB, no RK3588 board
/// ships less), over the software ceiling (> 4 TiB, `highdram::DRAM_MAP_MAX_GIB`), or not a multiple of
/// 256 MiB.  The caller falls back to the build-time `NEXUSAI_RAM_GB` in
/// that case; the boot sweep stays the final gate either way.
pub fn detected_ram_bytes(r2a: u32, r3a: u32, r2b: u32, r3b: u32) -> Option<u64> {
    const MIN_PLAUSIBLE: u64 = 2 << 30; // 2 GiB

    // 4 TiB (owner, 2026-12-16): no RK3588 board fits more than 32 GiB,
    // but the ceiling follows the map's software limit, not one SoC.
    const MAX_PLAUSIBLE: u64 = 4096 << 30;

    // All-ones / all-zeros scratch defaults are not an encoding.
    if (r2a == 0 && r3a == 0 && r2b == 0 && r3b == 0)
        || (r2a == u32::MAX && r3a == u32::MAX && r2b == u32::MAX && r3b == u32::MAX)
    {
        return None;
    }
    let total = (sdram_size_mb(r2a, r3a) + sdram_size_mb(r2b, r3b)) << 20;
    if !(MIN_PLAUSIBLE..=MAX_PLAUSIBLE).contains(&total) || !total.is_multiple_of(256 << 20) {
        return None;
    }
    Some(total)
}

/// `detected_ram_bytes` floored to whole GiB for `highdram::range_for_ram`.
pub fn detected_ram_gib(r2a: u32, r3a: u32, r2b: u32, r3b: u32) -> Option<usize> {
    detected_ram_bytes(r2a, r3a, r2b, r3b).map(|b| (b >> 30) as usize)
}

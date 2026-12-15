//! Pure SD/DWMMC clock + tuning math, kept kernel-import-free so host tests
//! can `#[path]`-mount the real code (same pattern as
//! `kernel/llm_weight_source.rs`).  Consumed by `drivers/blk_dwmmc.rs`.

#![allow(dead_code)]

/// Smallest DWMMC CLKDIV giving card clock <= `max_hz` (0 = bypass; card
/// clock = cclk/(2*div) otherwise — U-Boot `dw_mmc.c` `dwmci_setup_bus`).
pub fn div_for_max(cclk_hz: u64, max_hz: u64) -> u32 {
    if max_hz == 0 {
        return 255;
    }
    if cclk_hz <= max_hz {
        return 0;
    }
    cclk_hz.div_ceil(2 * max_hz).min(255) as u32
}

/// Mirror of the first-stage skeleton's final `cclk_sd` policy (it programs
/// SCRU `CLKSEL_CON3` right before the kernel handoff; the kernel cannot read
/// the secure CRU back — NS access aborts — so both sides derive the SAME
/// value from the NS-readable GPLL): div = ceil(gpll / 150 MHz), i.e.
/// 148.5 MHz for both GPLL=297 MHz (`BootROM`) and GPLL=1188 MHz (BL31
/// chains).  A zero/implausible GPLL decode falls back to assuming the
/// 150 MHz ceiling so every derived divider stays safe.
pub fn cclk_policy_hz(gpll_hz: u64) -> u64 {
    if gpll_hz == 0 || gpll_hz > 2_000_000_000 {
        return 150_000_000;
    }
    let div = gpll_hz.div_ceil(150_000_000).clamp(1, 64);
    gpll_hz / div
}

/// Clean bytes at a downshifted data clock before stepping one rung back up
/// (consumed by `blk_dwmmc::maybe_upshift_clock`).  Was a CHUNK count (128,
/// doubling to 8192) until the 2026-10-10 board report: at 8 MiB per chunk a
/// single downshift already needed 1 GiB of clean reads to recover, and the
/// five downshifts a marginal SDR104 link produced during a 1 GiB pack load
/// (`errors=6 downshifts=5`, floor rung div 6 = 12.375 MHz ≈ 5.9 MB/s)
/// pushed the threshold to 32 GiB — unreachable, so the clock was a one-way
/// ratchet to the floor for the rest of the boot.  32 MiB is ~4 full chunks:
/// recovery is reachable inside the load that suffered the errors.
pub const CLK_UPSHIFT_BYTES: u64 = 32 * 1024 * 1024;
/// Cap for the per-downshift doubling of the upshift threshold — hysteresis
/// against fast-rung/slow-rung oscillation without making recovery
/// unreachable.  Was 256 MiB until the 2026-10-20 "hold SDR104" rework: with
/// five downshifts the cap alone pinned recovery at ~1 GiB of clean reads
/// (the whole pack load at div 6 ≈ 5.9 MB/s, average sagging to ~46 MB/s).
/// 64 MiB bounds the worst-case floor-to-top climb to ~256 MiB total, and
/// `prev_upshift_threshold` relaxes the threshold again on every successful
/// upshift, so a single transient episode costs seconds, not the load.
pub const CLK_UPSHIFT_BYTES_MAX: u64 = 64 * 1024 * 1024;

/// Per-downshift escalation of the upshift threshold (doubling, capped).
pub fn next_upshift_threshold(cur: u64) -> u64 {
    cur.saturating_mul(2).min(CLK_UPSHIFT_BYTES_MAX)
}

/// Per-upshift relaxation of the upshift threshold (halving, floored at the
/// base): the mirror of `next_upshift_threshold`, applied by
/// `blk_dwmmc::maybe_upshift_clock` after a rung is re-proven, so recovery
/// accelerates as the link demonstrates it can hold the faster clocks.
pub fn prev_upshift_threshold(cur: u64) -> u64 {
    (cur / 2).max(CLK_UPSHIFT_BYTES)
}

/// Plain same-clock retries of a failed chunk before any re-tune or
/// downshift is considered (consumed by the retry ladder in
/// `blk_dwmmc::read_blocks_to`).  Card-internal ECC/GC stalls produce
/// transient data failures that no clock or phase change can fix — without
/// this tier each such stall cost a downshift rung (2026-10-20).
pub const SAME_RUNG_RETRIES: u32 = 2;

/// Clean bytes at the negotiated best rung between proactive CMD19
/// re-tuning sweeps (`blk_dwmmc::maybe_drift_retune`).  The init-time tuned
/// phase drifts with temperature over a sustained burst; re-sweeping while
/// the eye is merely narrowing corrects the phase BEFORE it closes into a
/// CRC error.  64 MiB ≈ 1 s of full-speed SDR104 streaming; the sweep itself
/// is ~ms, so the cost is noise.
pub const RETUNE_INTERVAL_BYTES: u64 = 64 * 1024 * 1024;

/// Drive-phase offset per negotiated timing, from dw_mmc-rockchip.c
/// `dw_mci_rk3288_set_ios`: 90 degrees provides sufficient hold time in
/// almost all cases, but SDR104 (like HS200) uses 180 — at 150 MHz, 90°
/// adds 1.67 ns which only just meets the 0.8 ns min hold time, so the
/// reference takes the extra margin.  RK3588 routes both phases through the
/// CRU (`internal_phase` = false), CON0 = drv, CON1 = sample.
pub fn drv_phase_deg(sdr104: bool) -> u32 {
    if sdr104 {
        180
    } else {
        90
    }
}

/// Encode a Rockchip MMC sample-phase register raw value for `degrees` at
/// `rate_hz` (mirrors drivers/clk/rockchip/clk-mmc-phase.c
/// `rockchip_mmc_set_phase`, including the fine-delay element math
/// `delay = 10_000_000 * remainder / ((rate/1000) * 36 * 6)`; one delay
/// element ~= 60 ps).  Field layout: [1:0] 90-degree quadrant, [9:2] delay
/// elements, [10] fine-delay enable.
pub fn sample_phase_raw(rate_hz: u64, degrees: u32) -> u32 {
    let nineties = (degrees / 90) & 0x3;
    let remainder = u64::from(degrees % 90);
    let denom = (rate_hz / 1000) * 36 * 6;
    let delay_num = if denom == 0 {
        0
    } else {
        ((10_000_000 * remainder + denom / 2) / denom).min(255) as u32
    };
    let mut raw = nineties;
    if delay_num > 0 {
        raw |= (1 << 10) | (delay_num << 2);
    }
    raw
}

/// Pick the tuning phase index: middle of the longest circular run of
/// passing phases (port of dw_mmc-rockchip.c `dw_mci_rk3288_execute_tuning`
/// range logic, including the wrap-around merge).  `None` = every phase
/// failed; all-pass returns index 0 width `n` (keep the default phase,
/// matching the reference's "All phases work" branch).
///
/// Returns `(index, window_width)` — callers use the width to distinguish a
/// confidently-tuned eye from a marginal one.  A warm CRU reset
/// (`GLB_SRST_FST`) doesn't re-run the analog pad/PHY calibration a cold
/// POR gets from BootROM/TF-A, so the post-reboot sweep can pass a narrow
/// window that a cold boot would never have offered — accepting it at
/// SDR104 produces exactly the `errors=6 downshifts=5` CRC floor seen on
/// warm reboot (2026-10-10).
pub fn best_phase_index(ok: &[bool]) -> Option<(usize, usize)> {
    let n = ok.len();
    if n == 0 || !ok.iter().any(|&v| v) {
        return None;
    }
    if ok.iter().all(|&v| v) {
        return Some((0, n));
    }
    // Walk starting after a failing phase so circular runs stay contiguous.
    let start = (0..n).find(|&i| !ok[i]).unwrap();
    let mut best_len = 0usize;
    let mut best_start = 0usize;
    let mut run_len = 0usize;
    let mut run_start = 0usize;
    for j in 1..=n {
        let i = (start + j) % n;
        if ok[i] {
            if run_len == 0 {
                run_start = i;
            }
            run_len += 1;
            if run_len > best_len {
                best_len = run_len;
                best_start = run_start;
            }
        } else {
            run_len = 0;
        }
    }
    Some(((best_start + best_len / 2) % n, best_len))
}

//! One-shot CPU clock boost when NPU/LLM inference starts.
//!
//! The `BootROM` leaves both CPU clusters at their slow boot clocks, and the
//! attention phases (ascore/aaxpy) run on the CPU while the NPU matvecs run
//! on their own already-programmed 1 GHz clock — so token latency is
//! dominated by whatever clock the cores happen to boot at.  `cpu clk`
//! raises the clocks manually; this module applies the same proven sequence
//! automatically the first time inference runs, so LLM throughput does not
//! depend on the operator remembering a bring-up verb.
//!
//! Sequence (mirrors `handle_cpu_clk_command`, cli.rs): raise `vdd_cpu_lit`
//! via RK806 BUCK2 best-effort → big A76 clusters (llm-workers) to the
//! pre-PMIC-safe 816 MHz → LPLL for the A55 cluster we run on to the
//! target.  If the rail write can't be issued (SPI not shifting), the A55
//! target is capped at 816 MHz — the OPP point every plausible boot voltage
//! already satisfies (675 mV), the same fallback the CLI verb uses.
//!
//! One-shot by design: there is no down-scaling policy (no thermal
//! management in this kernel yet), so the boost latches on first inference
//! and stays. `cpu clk` remains available to override either way.

#[cfg(feature = "soc-rk3588")]
use core::sync::atomic::{AtomicBool, Ordering};

/// A55 cluster target once the vdd_cpu_lit rail raise was issued.
/// 1416 MHz @ 762.5 mV (BSP cluster0_opp_table) — one bin below max, so a
/// board whose RK806 MOSI silently failed (readback is dead, we can't
/// verify) still has voltage margin; `cpu clk max` opts into 1800/950 mV.
#[cfg(feature = "soc-rk3588")]
const BOOST_MHZ: u32 = 1416;
#[cfg(feature = "soc-rk3588")]
const BOOST_UV: u32 = 762_500;

/// A55 top OPP (BSP cluster0_opp_table: 1800 MHz @ 950 mV), used only with
/// a readback-verified rail (2026-11-18).
#[cfg(feature = "soc-rk3588")]
const BOOST_TOP_MHZ: u32 = 1800;
#[cfg(feature = "soc-rk3588")]
const BOOST_TOP_UV: u32 = 950_000;

/// A76 big-cluster target once vdd_cpu_big0/1 are raised.  1800 MHz @ 850 mV
/// (BSP cluster1/2 opp) — a well-characterised mid-range OPP (max is
/// ~2.4 GHz @ 1000 mV, regulator ceiling 1050 mV), chosen conservatively
/// because we can't hand-tune per-board.  The A76 cores run the LLM matvec
/// dispatch + attention workers, so this ~2.2x over the pre-PMIC-safe
/// 816 MHz directly cuts the CPU-side (24% attention) and the CPU-bound gaps
/// between NPU matvecs.  RK8602/RK8603 rails HAVE readback verify (unlike the
/// RK806 lit rail), so the boost only clocks up when the raise is confirmed.
#[cfg(feature = "soc-rk3588")]
const BIG_BOOST_MHZ: u32 = 1800;
#[cfg(feature = "soc-rk3588")]
const BIG_BOOST_UV: u32 = 850_000;

#[cfg(feature = "soc-rk3588")]
static BOOSTED: AtomicBool = AtomicBool::new(false);

/// Latched outcome of the one-shot boost, for `npu status` surfacing.
/// 0 = boost never ran.  The RK806 vdd_cpu_lit write has NO readback, so a
/// silently-failed rail raise previously left the A55 cluster at 816 MHz
/// with zero console signal (a silent 1.7× attention penalty, board-
/// diagnosed 2026-10-02); these atomics make the fallback observable.
#[cfg(feature = "soc-rk3588")]
static BOOST_A55_MHZ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
#[cfg(feature = "soc-rk3588")]
static BOOST_A76_MHZ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// True when the vdd_cpu_lit rail raise was at least ISSUED (no readback
/// exists, so this is best-effort, not verified).
#[cfg(feature = "soc-rk3588")]
static BOOST_LIT_RAIL_RAISED: AtomicBool = AtomicBool::new(false);

/// Latched boost outcome: `(a55_mhz, a76_mhz, lit_rail_raised)`, or `None`
/// when the boost has not run yet (or the build is not soc-rk3588).  A MHz
/// value of 0 means the CRU clock write for that cluster FAILED; 816 means
/// the rail raise could not be issued/confirmed and the cluster stayed at
/// the pre-PMIC-safe OPP.  `lit_rail_raised` is best-effort only — the
/// RK806 `vdd_cpu_lit` write has no readback.
pub fn boost_status() -> Option<(u32, u32, bool)> {
    #[cfg(feature = "soc-rk3588")]
    {
        if !BOOSTED.load(Ordering::Relaxed) {
            return None;
        }
        let a55 = BOOST_A55_MHZ.load(Ordering::Relaxed);
        let a76 = BOOST_A76_MHZ.load(Ordering::Relaxed);
        let rail = BOOST_LIT_RAIL_RAISED.load(Ordering::Relaxed);
        Some((a55, a76, rail))
    }
    #[cfg(not(feature = "soc-rk3588"))]
    None
}

/// Raise CPU clocks for inference; first call acts, the rest are free.
/// Called from the LLM engine's inference entry point ("NPU is running").
pub fn boost_for_npu_once() {
    #[cfg(feature = "soc-rk3588")]
    {
        if BOOSTED.swap(true, Ordering::SeqCst) {
            return;
        }
        // Voltage before frequency (never lowered by the helper).  GPLL
        // reading 0 means the CRU window isn't mapped/sane — don't touch
        // anything in that state.
        let cru_sane = crate::drivers::cru_rk3588::gpll_rate_hz() > 0;
        // A55 little cluster.  2026-11-18: 1800 MHz at the 950 mV top OPP
        // when (and only when) the RK806 write reads back VERIFIED -- the
        // dispatching core and, through LPLL/1, the DSU bus ports run
        // faster (board: 19.08 -> 19.52 tok/s, soak in
        // `DSU_PROVEN_MAX_MHZ`).  A rail that cannot be verified keeps the
        // older best-effort 1416 MHz / 762.5 mV step, which has margin for
        // a silently failed write; 1800 MHz on an unraised rail has none.
        let rail_top = cru_sane && crate::drivers::rk806::set_vdd_cpu_lit_uv(BOOST_TOP_UV).is_ok();
        let rail_shifted = rail_top
            || (cru_sane && crate::drivers::rk806::set_vdd_cpu_lit_uv_best_effort(BOOST_UV));
        let a55_target = if rail_top {
            BOOST_TOP_MHZ
        } else if rail_shifted {
            BOOST_MHZ
        } else {
            816
        };
        let lpll_ok = crate::drivers::cru_rk3588::cpul_set_lpll_mhz(a55_target);
        // Shared-cache / bus-port clock.  The boot chain leaves sclk_dsu at
        // GPLL/2 = 297 MHz and its bus ports at half of that, which capped
        // ALL CPU DRAM traffic at 4.75 GB/s whatever the core clocks were
        // (board 2026-11-17: one A76 read 4.1 GB/s, four read 4.7).  Riding
        // LPLL/1 it tracks the A55 rate on the same rail: 22.5 GB/s for four
        // A76s, CPU-only decode 3.7 -> 7.3 tok/s (10.5 with the primary kept
        // out of the pool), prefill 13.0 -> 19.4 tok/s, identical text.
        // Only when LPLL locked, and only up to the board-proven rate.
        if lpll_ok {
            let div = if a55_target > crate::drivers::cru_rk3588::DSU_PROVEN_MAX_MHZ {
                2
            } else {
                1
            };
            crate::drivers::cru_rk3588::dsu_clk_set_lpll_div(div);
        }

        // Bus clocks between the NPU and DRAM.  The boot chain leaves them
        // at ~351 and 375 MHz, which capped every NPU matvec at 5.56 GB/s
        // per NPU port whatever the NPU clock was (board 2026-11-17: NPU
        // decode 7.84 -> 11.98 tok/s with both lifted, identical text).
        // Self-guarded: writes only from the measured boot state and only
        // up to the mainline design rates.
        if cru_sane {
            let _ = crate::drivers::cru_rk3588::npu_bus_clk_set_fast();
        }

        // A76 big clusters (workers do LLM matvec dispatch + attention).
        // vdd_cpu_big0/1 are RK8602/RK8603 with readback verify, so raise
        // then clock up ONLY if the raise is confirmed on BOTH rails —
        // otherwise stay at the pre-PMIC-safe 816 MHz (never undervolt).
        let big_rail_ok = cru_sane && crate::drivers::cru_rk3588::cpub_rail_set_uv(BIG_BOOST_UV);
        let big_target = if big_rail_ok { BIG_BOOST_MHZ } else { 816 };
        let (b0, b1) = crate::drivers::cru_rk3588::cpub_set_mhz(big_target);

        // Keep the automatic boost silent on the console.  The values are
        // implementation details of the inference path; printing them on
        // every first local Python/CLI request makes the user-facing
        // console look like an error stream.  `cpu clk` remains the
        // explicit diagnostic surface, and the latched outcome is recorded
        // for `npu status` (2026-10-02: the no-readback RK806 lit-rail
        // write could fail silently, leaving the A55 at 816 MHz — a 1.7×
        // attention penalty with zero console signal).  0 MHz = the CRU
        // clock write itself failed; 816 = rail raise not issued/confirmed.
        BOOST_A55_MHZ.store(if lpll_ok { a55_target } else { 0 }, Ordering::Relaxed);
        BOOST_A76_MHZ.store(if b0 && b1 { big_target } else { 0 }, Ordering::Relaxed);
        BOOST_LIT_RAIL_RAISED.store(rail_shifted, Ordering::Relaxed);
        let _ = big_rail_ok;
    }
}

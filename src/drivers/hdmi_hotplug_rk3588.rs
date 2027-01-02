//! Runtime HDMI hotplug (HPD) support for the RK3588 native display path.
//!
//! Why this exists (2026-10-23, operator report): the native HDMI bring-up
//! (`main::bring_up_native_hdmi_early`) runs exactly ONCE at boot. A monitor
//! plugged in after boot stayed black forever: the boot EDID read NACK'd (no
//! sink on DDC), the fallback committed 1080p60 — possibly with a FAILED PHY
//! lock, since the TMDS pairs had no sink termination — and nothing at
//! runtime watched the HPD level in RK3588_GRF_SOC_STATUS1 to re-run the
//! link. This module polls the HPD level from the console tick (`cli::poll`),
//! debounces it, and on the attach edge re-runs the boot modeset sequence
//! (EDID → PHY lock → VOP2 modeset → HDMI-QP → SCDC). `vga reprobe` triggers
//! the same sequence manually; `vga hotplug on|off|status` controls the
//! poller.
//!
//! Live re-modeset caveat: a two-pass VOP2 re-modeset is known to NOT latch
//! new VP timing into the active bank on RK3588 (boot comment, verified on
//! hardware: even with the SRST_D_VOP0 dclk reset the read-back kept the old
//! totals). So after `set_mode` we verify the committed VP totals by
//! read-back; on a latch miss we restore the PHY/HDMI-QP link to the PREVIOUS
//! committed mode so the panel still shows a picture (scaled by the sink)
//! instead of a dead link, and say so on the console.
//!
//! board-local-llm: the full EDID/VOP2 modeset is the code path that was
//! crash-gated on the appliance image (2026-07-03: intermittent jump-to-null
//! under BL31 SMP boot, suspected stale-IOMMU trigger). The poller never runs
//! that modeset there on its own (it says to use `vga reprobe`); manual
//! `vga reprobe` is operator intent and still may.
//!
//! Inherited scanout (2026-11-03, operator report: solid BLUE screen after
//! re-plugging the monitor): both boot inherit paths keep U-Boot's / the
//! skeleton's video port + plane and only repoint the framebuffer. A full
//! re-modeset over that re-routed every window to VP0 and showed VP0's blue
//! diagnostic background. On an inherited scanout the re-probe is now
//! LINK-ONLY (`hdmi_hpd_level::reprobe_plan`): VOP2 and the PHY are left
//! untouched (the TMDS serializer keeps running through an unplug) and only
//! the sink-side state an HPD cycle resets — SCDC scrambling / TMDS clock
//! ratio, matched to the controller's SCRAMB_CONFIG0 — is re-programmed.
//! That is safe on board-local-llm (DDC I2C only, no modeset), so the poller
//! now defaults ON on every native image.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::hdmi_hpd_level::{reprobe_plan, ReprobePlan};
use super::uart::Uart;
use super::{
    cru_rk3588, display_rk3588, dw_hdmi_qp_rk3588 as qp, edid_modes, hdptx_rk3588, vga, vop2_rk3588,
};

/// Drive the HDMI0 connector +5 V enable (Orange Pi 5B: GPIO4_B6, the vendor
/// DT's `&hdmi0 { enable-gpios = <&gpio4 RK_PB6 GPIO_ACTIVE_HIGH> }` — a quirk
/// mainline omits because it treats connector +5 V as always-on). Without it
/// the sink's EDID EEPROM is unpowered (DDC reads 0x00) AND the HPD pull-up is
/// dead (GRF level reads 0), so hotplug can never see an attach — root cause
/// pair documented in the skeleton's `board_hdmi0_enable`
/// (boot/rk3588-skeleton/src/main.rs:505+). 2026-10-27: the kernel defined
/// `gpio_rk3588::HDMI_HPD` but never drove it; the boot paths relied on the
/// skeleton/U-Boot having powered the connector, which the hotplug-only
/// (board-local-llm, crash-gated boot modeset) path cannot assume. Mirrors
/// the skeleton: ungate PCLK_GPIO4, mux the pad to GPIO func0, output-high.
///
/// Orange Pi 5 Plus (2026-12-16): the HDMI TX level shifters are enabled by
/// `hdmi0_tx_on_h` = GPIO4_B1 and `hdmi1_tx_on_h` = GPIO4_B2. Nothing drove
/// them: the board reported "no monitor detected" with a readable EDID, i.e.
/// the HPD level never crossed the shifter. BOARD-UNVERIFIED.
///
/// 2026-12-16 (board tables): one body for every board.  Each HDMI TX port
/// whose DT names a `frl-enable-gpios` line gets it driven to TMDS (see
/// `tx_on_tmds`): 5B GPIO4_B6, 5 Plus GPIO4_B1 + GPIO4_B2 - the pins and
/// levels the per-board cfg variants used.  Boards whose DT names none
/// (5 Ultra, AI Station, no board) do nothing, as before.
pub fn wire_connector_power() {
    for tx in crate::boards::current().hdmi_tx {
        let _ = tx_on_tmds(tx.id);
    }
}

/// Drive HDMI TX port `id`'s `frl-enable-gpios` line to TMDS: logical 0
/// (mainline dw_hdmi_qp-rockchip.c "Unconditionally switch to TMDS as FRL is
/// not yet supported"), which on the ACTIVE_LOW lines of the Orange Pi DTs is
/// physical HIGH - the vendor kernel's "tx on" level too.  Ungates the bank,
/// muxes the pad to GPIO (hiword, that nibble only), output, level.
/// `false` = the board names no such line (nothing touched).
pub fn tx_on_tmds(id: u8) -> bool {
    use super::gpio_rk3588::{self, Direction, GpioPin};
    let Some(g) = crate::boards::current()
        .hdmi_tx(id)
        .and_then(|tx| tx.frl_enable)
    else {
        return false;
    };
    if !cru_rk3588::mux_gpio(g) {
        return false;
    }
    let pin = GpioPin::new(g.bank, g.pin);
    gpio_rk3588::set_direction(pin, Direction::Output);
    gpio_rk3588::write_pin(pin, g.physical(false));
    true
}

/// Raw pad levels of HDMI TX0's board-table pads (cec, hpd, scl, sda) and
/// its tx_on line, read from the GPIO input port (which follows the pad
/// whatever its iomux function) - 2026-12-17, 5 Plus: GRF_SOC_STATUS1 bit
/// 16 read low with a monitor showing the picture; this tells whether the
/// HPD pin itself is low (no level reaches the SoC) or the GRF path is.
pub fn write_pad_levels(uart: &mut Uart) {
    use super::gpio_rk3588::{read_pin, GpioPin};
    let Some(tx) = crate::boards::current().hdmi_tx(0) else {
        return;
    };
    let name =
        |bank: u8, pin: u8| alloc::format!("{}{}{}", bank, (b'A' + pin / 8) as char, pin % 8);
    uart.write(b" pads:");
    for p in tx.pads {
        if p.bank == 0 {
            continue;
        }
        cru_rk3588::enable_gpio_bank(p.bank);
        let hi = read_pin(GpioPin::new(p.bank, p.pin));
        uart.write(alloc::format!(" {}={}", name(p.bank, p.pin), u8::from(hi)).as_bytes());
    }
    if let Some(g) = tx.frl_enable {
        cru_rk3588::enable_gpio_bank(g.bank);
        let hi = read_pin(GpioPin::new(g.bank, g.pin));
        uart.write(alloc::format!(" tx_on {}={}", name(g.bank, g.pin), u8::from(hi)).as_bytes());
    }
}

/// Poll rate divider: the console tick is unbounded, so throttle the GRF read
/// to ~5 Hz. HPD is a human-timescale signal; this costs one MMIO read per
/// 200 ms.
const POLL_HZ: u64 = 5;
/// Consecutive identical samples before an ATTACH is believed. HPD bounces
/// for tens of ms on insert; at 5 Hz two samples ≈ 400 ms cover it.
const DEBOUNCE_SAMPLES: u8 = 2;
/// Detach needs a much longer stable run (2026-10-28, board: periodic console
/// + GUI stutters after the bit-16 fix made the poller functional). A reprobe
/// resets the PHY and blacks out TMDS for tens-to-hundreds of ms, and many
/// sinks deassert HPD while the TMDS clock is gone (that is the standard
/// force-retrain mechanism) — with 2-sample detach debounce our own >400 ms
/// TMDS-dark window committed a phantom detach, the sink re-asserted, and the
/// attach edge re-ran the reprobe: a self-sustaining flap at up to ~1 Hz,
/// each cycle blocking the core-0 console tick for 100 ms–1 s (EDID I2C
/// spins + PHY lock polls) and tearing down the GUI flip chain. ~2 s of
/// stable-low is still far below human unplug timescale.
const DETACH_DEBOUNCE_SAMPLES: u8 = 10;
/// Minimum spacing between poller-driven reprobes (2026-10-28): bounds the
/// damage of externally flapping HPD (marginal cable, slow +5 V rail ramp on
/// the 5B's GPIO4_B6-switched connector) to one console-stalling modeset per
/// interval. An attach edge that lands inside the window is DEFERRED, not
/// dropped (the edge re-arms and fires once the window lapses). Manual
/// `vga reprobe` is operator intent and stays unconditional, but it DOES
/// restart the window so the poller never re-does a manual probe.
const REPROBE_COOLDOWN_S: u64 = 10;

/// Poller enable. Default ON for every native display image (2026-11-03: was
/// OFF on board-local-llm; the poller's attach edge there is link-only on the
/// inherited scanout and never runs the crash-gated modeset — see the module
/// header). Runtime-controllable via `vga hotplug on|off`.
static ENABLED: AtomicBool = AtomicBool::new(true);
/// Re-entry guard around the modeset (reprobe prints to the UART and can run
/// from both the poller and the `vga reprobe` command).
static IN_REPROBE: AtomicBool = AtomicBool::new(false);
static LAST_POLL_TICK: AtomicU64 = AtomicU64::new(0);
/// Whether the one-time DDC/HPD io-path wiring has run. The LLM/appliance
/// boot path (inherit_uboot_plane_for_llm) never calls
/// vop2_rk3588::init_hdmi0_io_path, so the HPD level we read could be
/// unrouted garbage until we wire it once here.
static IO_PATH_WIRED: AtomicBool = AtomicBool::new(false);

// Debounce state. 0 = unknown (no stable level yet), 1 = unplugged, 2 =
// plugged. Console-context only (core 0, behind the cli gates), atomics for
// future-proofing rather than real concurrency.
static STABLE_LEVEL: AtomicU8 = AtomicU8::new(0);
static CAND_LEVEL: AtomicU8 = AtomicU8::new(0);
static CAND_COUNT: AtomicU8 = AtomicU8::new(0);
/// Counter value of the last completed reprobe (poller or manual). 0 = none
/// yet this boot. Drives REPROBE_COOLDOWN_S; see the constant's comment.
static LAST_REPROBE_TICK: AtomicU64 = AtomicU64::new(0);
/// `edid_modes::fingerprint` of the EDID the committed mode was chosen from
/// (0 = none read yet), and whether HPD went low for a moment while the
/// monitor stayed attached (2026-12-17: the EDID-changed pulse, see
/// `check_edid_change`).
static EDID_PRINT: AtomicU32 = AtomicU32::new(0);
static SAW_HPD_PULSE: AtomicBool = AtomicBool::new(false);

/// The mode the link was last successfully committed at, as reported by the
/// boot bring-up / a successful reprobe. pix_khz = 0 means "inherited plane,
/// rate unknown" (the U-Boot/skeleton inherit paths never learn the clock).
/// Used to restore the link when a live re-modeset fails to latch.
static COMMITTED_PIX_KHZ: AtomicU32 = AtomicU32::new(0);
static COMMITTED_W: AtomicU32 = AtomicU32::new(0);
static COMMITTED_H: AtomicU32 = AtomicU32::new(0);

/// Scanout reclaim (2026-12-18, owner: "clear bandwidth once it is not
/// needed"; "if the GUI is in use I am fine, an idle GUI must adapt"; "if
/// we do not use the monitor at all we need to reclaim that bandwidth").
/// While a reason of `hdmi_hpd_level::RECLAIM_*` holds, the windows stop
/// reading their framebuffer (`vop2_rk3588::scanout_pause`: enable bits
/// only, link and mode stay).  A GUI in use is never a reason, and since
/// the same evening neither is an inference (owner: no black screen while
/// the model answers) - `RECLAIM_NO_MONITOR` is the only reason set.
/// RAM-only switch `hdmi reclaim on|off`, default on.  BOARD-UNVERIFIED.
static RECLAIM: AtomicBool = AtomicBool::new(true);
static RECLAIM_WHY: AtomicU8 = AtomicU8::new(0);
static RECLAIM_PAUSES: AtomicU32 = AtomicU32::new(0);
static ABSENT_CHECK_TICK: AtomicU64 = AtomicU64::new(0);
static EDID_ANSWERED: AtomicBool = AtomicBool::new(true);

fn reclaim_sync() {
    // Nothing committed = the VOP2 may not even be clocked.
    if COMMITTED_W.load(Ordering::Acquire) == 0 {
        return;
    }
    let why = RECLAIM_WHY.load(Ordering::Acquire);
    if crate::drivers::hdmi_hpd_level::scanout_wanted(RECLAIM.load(Ordering::Acquire), why) {
        vop2_rk3588::scanout_resume();
    } else if vop2_rk3588::scanout_pause() {
        RECLAIM_PAUSES.fetch_add(1, Ordering::Relaxed);
    }
}

fn reclaim_reason(reason: u8, holds: bool) {
    if holds {
        RECLAIM_WHY.fetch_or(reason, Ordering::AcqRel);
    } else {
        RECLAIM_WHY.fetch_and(!reason, Ordering::AcqRel);
    }
    reclaim_sync();
}

pub fn reclaim_enabled() -> bool {
    RECLAIM.load(Ordering::Acquire)
}

pub fn set_reclaim_enabled(on: bool) {
    RECLAIM.store(on, Ordering::Release);
    reclaim_sync();
}

/// (reasons that hold, windows off now, times the windows were switched off).
pub fn reclaim_state() -> (u8, bool, u32) {
    (
        RECLAIM_WHY.load(Ordering::Acquire),
        vop2_rk3588::scanout_paused(),
        RECLAIM_PAUSES.load(Ordering::Relaxed),
    )
}

/// Plug-detect is low: ask the EDID whether a monitor is there at all
/// (`hdmi_hpd_level::no_monitor`), at the period of
/// `absent_check_period_s`.  DDC only, the picture is untouched.
///
/// 2026-12-27 (owner: "move to logging"): the change is a status note - the
/// console log, the console too with `console notices on` - because it runs
/// from the idle tick and landed in the line being typed.
fn check_monitor_absent(now: u64) {
    use crate::drivers::hdmi_hpd_level::{absent_check_period_s, no_monitor, RECLAIM_NO_MONITOR};
    if COMMITTED_W.load(Ordering::Acquire) == 0 {
        return;
    }
    let period = crate::arch::aarch64::counter_frequency_hz()
        * absent_check_period_s(EDID_ANSWERED.load(Ordering::Relaxed));
    let last = ABSENT_CHECK_TICK.load(Ordering::Relaxed);
    if last != 0 && now.wrapping_sub(last) < period {
        return;
    }
    // The read stalls the console: not while somebody types (2027-01-01).
    if !crate::drivers::hdmi_hpd_level::input_quiet(
        now,
        crate::kernel::screensaver::last_activity_ticks(),
        crate::arch::aarch64::counter_frequency_hz(),
    ) {
        return;
    }
    ABSENT_CHECK_TICK.store(now.max(1), Ordering::Relaxed);
    let mut edid = [0u8; 256];
    let answers = qp::ddc_read_edid(&mut edid).is_ok();
    EDID_ANSWERED.store(answers, Ordering::Relaxed);
    let absent = no_monitor(false, answers);
    let was = RECLAIM_WHY.load(Ordering::Acquire) & RECLAIM_NO_MONITOR != 0;
    if absent != was {
        reclaim_reason(RECLAIM_NO_MONITOR, absent);
        if RECLAIM.load(Ordering::Acquire) {
            crate::kernel::console_log::status_note(if absent {
                "nexusai: hdmi: no monitor answers - the screen picture is no longer read from memory (hdmi reclaim off keeps it)"
            } else {
                "nexusai: hdmi: a monitor answers - the screen picture is read again"
            });
        }
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    if on {
        // Re-baseline on (re-)enable so an already-attached monitor does not
        // immediately trigger a redundant reprobe; a fresh attach still will.
        STABLE_LEVEL.store(0, Ordering::Release);
        CAND_COUNT.store(0, Ordering::Release);
    }
}

/// Called by the boot bring-up once a mode is committed so the hotplug path
/// knows what to fall back to if a live re-modeset doesn't latch.
/// `pix_khz == 0` = rate unknown (inherited first-stage plane).
pub fn note_committed_mode(pix_khz: u32, w: usize, h: usize) {
    COMMITTED_PIX_KHZ.store(pix_khz, Ordering::Release);
    COMMITTED_W.store(w as u32, Ordering::Release);
    COMMITTED_H.store(h as u32, Ordering::Release);
}

/// Raw HPD level: true = sink asserting hotplug (monitor attached).
/// RK3588_GRF_SOC_STATUS1 **bit 16** is the HDMI0 HPD level (active-high —
/// the sink pulls HPD up when ready). 2026-10-27 regression fix: this read
/// bit 19 (`hpd_port_level`) until today — an unassigned, always-0 bit, so a
/// post-boot attach never fired. Bit 16 is confirmed by BOTH mainline
/// dw_hdmi_qp-rockchip.c (RK3588_HDMI0_LEVEL_INT = BIT(16)) and the
/// board-verified skeleton HPD poll (`rd32(0xFD58_C384) & (1 << 16)`).
pub fn plugged() -> bool {
    qp::hpd_level_int(qp::read_hpd_status1())
}

/// Throttled poller, called from `cli::poll()` on core 0. MMIO-only and cheap
/// between events; the heavy re-modeset runs once per confirmed attach edge.
pub fn poll(uart: &mut Uart) {
    if !enabled() {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    let interval = crate::arch::aarch64::counter_frequency_hz() / POLL_HZ;
    let last = LAST_POLL_TICK.load(Ordering::Relaxed);
    if now.wrapping_sub(last) < interval {
        return;
    }
    LAST_POLL_TICK.store(now, Ordering::Relaxed);

    if !IO_PATH_WIRED.swap(true, Ordering::AcqRel) {
        // DDC/HPD routing (SCLIN/SDAIN + SET_HPD_PATH). On an inherited
        // scanout ONLY that: the full io-path also forces the HDMI0 mux to
        // VP0, which would yank the panel off the first stage's video port
        // (2026-11-03). The kernel's own modeset already wired the full path.
        if plan() == ReprobePlan::LinkOnly {
            vop2_rk3588::init_hdmi0_ddc_hpd_path();
        } else {
            vop2_rk3588::init_hdmi0_io_path();
        }
        // 2026-10-27: also mux the HDMI0 TX pins (HPD/DDC/TMDS pad funcs).
        // The boot modeset does this via cru_rk3588's HDMI0 clock/pin block,
        // but on board-local-llm that modeset is crash-gated off, so without
        // this the HPD pad never reaches the controller/GRF on the appliance
        // image. Hiword-masked IOC writes — idempotent, safe to repeat.
        cru_rk3588::configure_hdmi0_tx_pins();
        wire_connector_power();
    }

    let level = plugged();
    let level_u8 = if level { 2u8 } else { 1u8 };
    let stable = STABLE_LEVEL.load(Ordering::Relaxed);
    if stable == 0 {
        // First sample after boot/enable: establish the baseline WITHOUT
        // firing. A monitor attached since before boot was already modeset by
        // the boot path; an attached-but-unmodeset state is recoverable via
        // `vga reprobe`.
        STABLE_LEVEL.store(level_u8, Ordering::Relaxed);
        CAND_LEVEL.store(level_u8, Ordering::Relaxed);
        CAND_COUNT.store(0, Ordering::Relaxed);
        // Orange Pi 5 Plus (2026-12-18, board: black screen at every boot of
        // the full image until the operator typed `vga reprobe`, which then
        // locked 3840x2160@60 at once; since 2026-12-19 the boot path runs
        // `boot_first_probe` first and this is the retry when that set no
        // mode).  Its first stage is the vendor SPL,
        // which lights no display, and the full image is `board-local-llm`,
        // whose boot path only inherits a first-stage plane - so NOTHING ever
        // ran a modeset ("no live skeleton plane", "early attempt did not
        // lock").  With no committed mode there is no picture to lose: run
        // the operator's `vga reprobe` once, here on the idle console tick
        // (after boot, not inside it - the 2026-07-03 crash gate is about the
        // boot path).  Not keyed on the HPD level: this board's HDMI0
        // plug-detect has read low with a monitor attached.  5 Plus only;
        // the 5B's skeleton hands over a live plane.  BOARD-UNVERIFIED.
        #[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
        if COMMITTED_W.load(Ordering::Acquire) == 0 {
            uart.write_line(
                "nexusai: hdmi hotplug: no display mode was set at boot - probing the monitor once",
            );
            let ok = reprobe(uart);
            // The boot drew its start screen while no buffer was scanned;
            // draw it again now that one is (idle console tick: no
            // foreground GUI can be up this early).
            if ok {
                vga::show_boot_logo_still();
            }
            uart.write_line(if ok {
                "nexusai: hdmi hotplug: link up"
            } else {
                "nexusai: hdmi hotplug: no picture (see above; `vga reprobe` tries again)"
            });
        }
        return;
    }
    if level_u8 == stable {
        CAND_COUNT.store(0, Ordering::Relaxed);
        if !level {
            check_monitor_absent(now);
        } else if RECLAIM_WHY.load(Ordering::Acquire)
            & crate::drivers::hdmi_hpd_level::RECLAIM_NO_MONITOR
            != 0
        {
            // Plug-detect is high: a monitor is there, whatever path the
            // attach edge took.
            reclaim_reason(crate::drivers::hdmi_hpd_level::RECLAIM_NO_MONITOR, false);
        }
        if level && SAW_HPD_PULSE.load(Ordering::Relaxed) {
            check_edid_change(uart, now);
        }
        return;
    }
    if stable == 2 && !level {
        // A low sample under an attached monitor: either the start of an
        // unplug (committed below after the detach debounce) or the short
        // pulse a sink gives when its EDID changed.
        SAW_HPD_PULSE.store(true, Ordering::Relaxed);
    }
    // Level disagrees with the stable state: count consecutive agreeing
    // candidate samples, then commit the edge.
    if CAND_LEVEL.load(Ordering::Relaxed) != level_u8 {
        CAND_LEVEL.store(level_u8, Ordering::Relaxed);
        CAND_COUNT.store(1, Ordering::Relaxed);
        return;
    }
    let n = CAND_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
    // Asymmetric debounce: attach is cheap to believe, detach must not be
    // committed by the TMDS-dark window of our own reprobe (see
    // DETACH_DEBOUNCE_SAMPLES).
    let needed = if level {
        DEBOUNCE_SAMPLES
    } else {
        DETACH_DEBOUNCE_SAMPLES
    };
    if n < needed {
        return;
    }
    CAND_COUNT.store(0, Ordering::Relaxed);

    let status1 = qp::read_hpd_status1();
    if level {
        // Cooldown: a flapping HPD must not re-run the console-stalling
        // modeset back to back. Defer (do NOT commit the edge) so the attach
        // re-fires once the window lapses.
        let last_rp = LAST_REPROBE_TICK.load(Ordering::Relaxed);
        let cooldown = crate::arch::aarch64::counter_frequency_hz() * REPROBE_COOLDOWN_S;
        if last_rp != 0 && now.wrapping_sub(last_rp) < cooldown {
            return;
        }
        STABLE_LEVEL.store(level_u8, Ordering::Relaxed);
        // board-local-llm: the full modeset stays crash-gated for the poller
        // (module header); say how to run it instead of running it.
        if cfg!(feature = "board-local-llm") && plan() == ReprobePlan::FullModeset {
            uart.write("nexusai: hdmi hotplug: monitor attached (status1=0x".as_bytes());
            uart.write_hex_u64(status1 as u64);
            uart.write_line(
                ") — no inherited link to re-assert; run `vga reprobe` for a full modeset",
            );
            return;
        }
        uart.write("nexusai: hdmi hotplug: monitor attached, re-probing (status1=0x".as_bytes());
        uart.write_hex_u64(status1 as u64);
        uart.write_line(")");
        let ok = reprobe(uart);
        uart.write_line(if ok {
            "nexusai: hdmi hotplug: link up"
        } else {
            "nexusai: hdmi hotplug: re-probe finished with warnings (see above)"
        });
    } else {
        STABLE_LEVEL.store(level_u8, Ordering::Relaxed);
        // A real unplug: the attach edge re-probes whatever comes next.
        SAW_HPD_PULSE.store(false, Ordering::Relaxed);
        // Detach: leave the scanout running (harmless — TMDS keeps toggling,
        // and a quick re-plug of the SAME monitor re-syncs without a modeset).
        uart.write("nexusai: hdmi hotplug: monitor detached (status1=0x".as_bytes());
        uart.write_hex_u64(status1 as u64);
        uart.write_line(")");
    }
}

/// HPD went low for a moment and came back without a detach (2026-12-17,
/// operator: "the OS should adapt to the change in resolution of the
/// monitor").  HDMI asks a sink whose EDID changed to pull HPD low for at
/// least 100 ms - far shorter than the detach debounce, which exists so our
/// own re-probe's TMDS-dark window is not taken for an unplug.  So read the
/// EDID again (DDC only, the picture is untouched) and re-probe only when it
/// differs from the one the committed mode was chosen from: the pulse our
/// own re-probe causes finds the same EDID and does nothing.  Inside the
/// re-probe cooldown the check waits (the flag stays set) instead of being
/// dropped.
fn check_edid_change(uart: &mut Uart, now: u64) {
    let last_rp = LAST_REPROBE_TICK.load(Ordering::Relaxed);
    let cooldown = crate::arch::aarch64::counter_frequency_hz() * REPROBE_COOLDOWN_S;
    if last_rp != 0 && now.wrapping_sub(last_rp) < cooldown {
        return;
    }
    SAW_HPD_PULSE.store(false, Ordering::Relaxed);
    let mut edid = [0u8; 256];
    if qp::ddc_read_edid(&mut edid).is_err() {
        return;
    }
    let print = edid_modes::fingerprint(&edid);
    let old = EDID_PRINT.swap(print, Ordering::Relaxed);
    if old == 0 || old == print {
        return;
    }
    if cfg!(feature = "board-local-llm") && plan() == ReprobePlan::FullModeset {
        uart.write_line(
            "nexusai: hdmi hotplug: the monitor's EDID changed — run `vga reprobe` for a full modeset",
        );
        return;
    }
    uart.write_line("nexusai: hdmi hotplug: the monitor's EDID changed, re-probing");
    let ok = reprobe(uart);
    uart.write_line(if ok {
        "nexusai: hdmi hotplug: link up"
    } else {
        "nexusai: hdmi hotplug: re-probe finished with warnings (see above)"
    });
}

/// `(width, height, pixel clock kHz)` of the mode recorded at bring-up; width 0
/// = nothing recorded, clock 0 with a width = scanout inherited from the first
/// stage.  For the operator line of `hdmi` (the hex line below is for bring-up).
pub fn committed_mode() -> (u32, u32, u32) {
    (
        COMMITTED_W.load(Ordering::Relaxed),
        COMMITTED_H.load(Ordering::Relaxed),
        COMMITTED_PIX_KHZ.load(Ordering::Relaxed),
    )
}

/// One console-readable status line for `vga hotplug status`.
pub fn write_status(uart: &mut Uart) {
    uart.write("vga hotplug: enabled=".as_bytes());
    uart.write(if enabled() { b"1" } else { b"0" });
    uart.write(" hpd=".as_bytes());
    uart.write(if plugged() { b"plugged" } else { b"unplugged" });
    uart.write(" status1=0x".as_bytes());
    uart.write_hex_u64(qp::read_hpd_status1() as u64);
    let w = COMMITTED_W.load(Ordering::Relaxed);
    let h = COMMITTED_H.load(Ordering::Relaxed);
    if w != 0 {
        uart.write(" committed=".as_bytes());
        uart.write_hex_u64(w as u64);
        uart.write("x".as_bytes());
        uart.write_hex_u64(h as u64);
        uart.write(" pixclk_khz=0x".as_bytes());
        uart.write_hex_u64(COMMITTED_PIX_KHZ.load(Ordering::Relaxed) as u64);
    }
    uart.write_line("");
}

/// Re-run the full EDID-driven modeset (the boot bring-up's fallback path) at
/// runtime. Returns true when the link should be live afterwards (including
/// the restored-previous-mode degraded case); false when nothing could be
/// driven (e.g. re-entrant call).
pub fn reprobe(uart: &mut Uart) -> bool {
    if IN_REPROBE.swap(true, Ordering::AcqRel) {
        uart.write_line("vga reprobe: already in progress");
        return false;
    }
    // The monitor question is asked again after this probe; a modeset
    // programs the windows itself, a link-only re-assert needs them on.
    RECLAIM_WHY.fetch_and(
        !crate::drivers::hdmi_hpd_level::RECLAIM_NO_MONITOR,
        Ordering::AcqRel,
    );
    ABSENT_CHECK_TICK.store(0, Ordering::Relaxed);
    reclaim_sync();
    let ok = match plan() {
        ReprobePlan::LinkOnly => reassert_inherited_link(uart),
        ReprobePlan::FullModeset => reprobe_inner(uart),
    };
    IN_REPROBE.store(false, Ordering::Release);
    // Restart the cooldown for BOTH entry points (poller attach edge and the
    // manual `vga reprobe`): the poller must never re-probe on top of a
    // manual probe, and back-to-back manual probes are the operator's choice
    // (reprobe() itself is unconditional — only the poller checks the clock).
    LAST_REPROBE_TICK.store(crate::arch::aarch64::counter_value(), Ordering::Relaxed);
    ok
}

/// Orange Pi 5 Plus full image: the first mode-set, run from the BOOT path
/// (2026-12-19, owner: "why I still have black screen during booting" -
/// the one-time probe of 2026-12-18 in `poll` runs at the first idle console
/// tick, i.e. only after the model packs are loaded, so the whole boot was
/// black).  Same work as that probe, earlier: the pad / level-shifter wiring
/// the poller does on its first tick, then the operator's `vga reprobe`.
/// Call only when the plane inherit found nothing to inherit.
///
/// This puts an EDID mode-set back into the `board-local-llm` boot, which
/// the 2026-07-03 crash gate took out (jump to null on the 5B, root cause
/// never found).  Owner decision 2026-12-19, 5 Plus only; the 5B keeps the
/// gate.  If this boot ever hangs right after the line printed below,
/// this call is the first suspect - remove it and the probe in `poll` takes
/// over again (it still runs when no mode is committed, e.g. the monitor
/// was off during boot).  BOARD-UNVERIFIED.
#[cfg(all(feature = "board-orangepi-5-plus", not(feature = "board-orangepi-5b")))]
pub fn boot_first_probe(uart: &mut Uart) -> bool {
    if COMMITTED_W.load(Ordering::Acquire) != 0 {
        return true;
    }
    uart.write_line("nexusai: hdmi: no first-stage picture - setting a display mode during boot");
    if !IO_PATH_WIRED.swap(true, Ordering::AcqRel) {
        // The mode-set wires the io-path itself; these two are what only the
        // poller did (see `poll`).
        cru_rk3588::configure_hdmi0_tx_pins();
        wire_connector_power();
    }
    let ok = reprobe(uart);
    uart.write_line(if ok {
        "nexusai: hdmi: display mode set during boot"
    } else {
        "nexusai: hdmi: no picture during boot (tried again at the console prompt)"
    });
    ok
}

/// Re-probe plan for the currently committed scanout (see
/// `hdmi_hpd_level::reprobe_plan`).
fn plan() -> ReprobePlan {
    reprobe_plan(
        COMMITTED_PIX_KHZ.load(Ordering::Acquire),
        COMMITTED_W.load(Ordering::Acquire),
    )
}

/// Link-only re-assert for an INHERITED scanout (2026-11-03 blue-screen fix):
/// touch no VOP2 register, no dclk mux, no PHY. The first stage's TMDS
/// serializer kept running through the unplug; what the sink lost on the HPD
/// cycle is its SCDC state, so re-program it to match the scrambler the
/// controller is actually running (HDMI 1.4 sinks NACK SCDC → no-op, they
/// re-lock on the running TMDS by themselves).
fn reassert_inherited_link(uart: &mut Uart) -> bool {
    // Idempotent clock ungate + DDC/HPD routing only (no HDMI0 mux change).
    cru_rk3588::enable_hdmitx0();
    vop2_rk3588::init_hdmi0_ddc_hpd_path();
    let highbr = qp::link_scrambled();
    uart.write_line(if highbr {
        "nexusai: hdmi reprobe: inherited link (HDMI2.0, scrambled) — link-only re-assert, VOP2/PHY untouched"
    } else {
        "nexusai: hdmi reprobe: inherited link (HDMI1.4) — link-only re-assert, VOP2/PHY untouched"
    });
    let s = qp::scdc_force_tmds(highbr);
    if s.supported {
        uart.write("nexusai: hdmi reprobe: SCDC tmds_config before=0x".as_bytes());
        uart.write_hex_u64(s.before as u64);
        uart.write(" after=0x".as_bytes());
        uart.write_hex_u64(s.after as u64);
        uart.write_line("");
        // A failed write leaves a scrambled link unreadable by the sink.
        s.wr == 0 || !highbr
    } else {
        uart.write_line("nexusai: hdmi reprobe: sink has no SCDC (HDMI1.4) — nothing to re-assert");
        true
    }
}

/// HDMI0 output mode policy (2026-12-17, owner request: "the supported max
/// resolution, or set it by hand at boot"). Baked by `make flash
/// HDMI_MODE=auto|max|preferred|<W>x<H>[@<Hz>]` (build.rs ->
/// `NEXUSAI_HDMI_MODE_DEFAULT`, applied by the ONE boot modeset), changed at
/// run time by `hdmi mode ...` (RAM-only, applied by a live re-probe, which
/// may not latch on VOP2 - the re-probe then restores the previous mode).
/// Replaces the `FORCE_1080P` flag (`hdmi mode 1080p` = `1920x1080@60`),
/// added 2026-12-16 after a 5 Plus board run: a monitor whose EDID prefers
/// 1920x2160 (half-4K / split-screen) showed only its blue no-signal screen
/// with that mode.
/// Nothing baked = `auto` (2026-12-18, owner: "make 4k default if it is
/// supported by the monitor"): 3840x2160 when the monitor and the link
/// offer it, else the monitor's preferred mode as before.
pub static MODE_POLICY: AtomicU64 = AtomicU64::new(baked_policy_word());

const fn baked_policy_word() -> u64 {
    match option_env!("NEXUSAI_HDMI_MODE_DEFAULT") {
        Some(s) => match edid_modes::parse_policy(s.as_bytes()) {
            Some(p) => edid_modes::encode(p),
            None => edid_modes::encode(edid_modes::Policy::Auto),
        },
        None => edid_modes::encode(edid_modes::Policy::Auto),
    }
}

/// Draw a 4K-class mode at half size and let the main window's scaler fill
/// the screen (2026-12-18, owner decision "keep 4k and scale from 1080p";
/// rule and board numbers at `vop2_planes::render_source`).  OFF by default
/// since the same day (owner: "reset and make 4k default" - a 4K mode is
/// drawn with every pixel); `make flash HDMI_SCALE=1` bakes it on, `hdmi
/// scale on|off` changes it until reboot with a live re-modeset.
/// BOARD-UNVERIFIED.
pub static RENDER_SCALE: AtomicBool =
    AtomicBool::new(option_env!("NEXUSAI_HDMI_SCALE_ON").is_some());

/// The screen mode was chosen by [`follow_input`] to show the HDMI input
/// 1:1 (owner, 2026-12-18: "for hdmi input" the picture is not scaled).
/// Such a mode is drawn at its own size whatever [`RENDER_SCALE`] says - a
/// 4K source shown through a half-size picture would lose the pixels the
/// follow exists to keep.  Cleared by the next mode anybody else sets
/// ([`set_policy`]).
static INPUT_NATIVE: AtomicBool = AtomicBool::new(false);

/// Whether the current mode is the HDMI input's, drawn at its own size.
pub fn input_native() -> bool {
    INPUT_NATIVE.load(Ordering::Relaxed)
}

pub fn render_scale() -> bool {
    RENDER_SCALE.load(Ordering::Relaxed)
}

pub fn set_render_scale(on: bool) {
    RENDER_SCALE.store(on, Ordering::Relaxed);
}

/// Size the picture is drawn at for a `w` x `h` screen mode under the
/// current setting: `None` = the mode's own size.  The ONE rule shared by
/// the boot modeset and [`reprobe`].
pub fn render_source_for(w: u32, h: u32) -> Option<(u32, u32)> {
    if render_scale() && !input_native() {
        crate::drivers::vop2_planes::render_source(w, h)
    } else {
        None
    }
}

pub fn policy() -> edid_modes::Policy {
    edid_modes::decode(MODE_POLICY.load(Ordering::Relaxed))
}

pub fn set_policy(p: edid_modes::Policy) {
    MODE_POLICY.store(edid_modes::encode(p), Ordering::Relaxed);
    // A mode somebody chose is no longer "the HDMI input's mode"
    // ([`follow_input`] sets the flag again after this call).
    INPUT_NATIVE.store(false, Ordering::Relaxed);
}

/// What this output can drive for a sink (`None` caps = EDID block 1
/// unreadable: only the PHY ceiling).
pub fn limits_for(caps: Option<qp::HdmiCaps>) -> edid_modes::Limits {
    let (w, h) = (vga::VGA_MAX_WIDTH as u32, vga::VGA_MAX_HEIGHT as u32);
    match caps {
        Some(c) => {
            edid_modes::Limits::from_sink(c.max_tmds_khz, c.scdc_present, c.has_cea_ext, w, h)
        }
        None => edid_modes::Limits::from_sink(0, false, false, w, h),
    }
}

/// The last EDID of this boot whose block 0 passed
/// [`edid_modes::block0_valid`].
static LAST_GOOD_EDID: spin::Mutex<Option<[u8; 256]>> = spin::Mutex::new(None);

/// Record an EDID read elsewhere (the boot modeset) when it is a valid one.
pub fn remember_edid(edid: &[u8; 256]) {
    if edid_modes::block0_valid(edid) {
        *LAST_GOOD_EDID.lock() = Some(*edid);
    }
}

/// Read the HDMI0 EDID for a mode decision (2026-12-19).  A read whose
/// block 0 is not an EDID block is tried again, three reads in all; when
/// the monitor answers every time with bytes that are not an EDID, the last
/// valid EDID of this boot is used in their place and the console says so.
/// A read the monitor does not answer stays an error - that is how a pulled
/// cable looks, and it must not be papered over.  With nothing remembered
/// the bytes are passed on as before.  A different monitor plugged in while
/// its own reads all come back damaged would get the old monitor's list;
/// the three tries are what stands against that.
fn read_edid_checked(out: &mut [u8; 256], uart: &mut Uart) -> Result<usize, qp::DdcErr> {
    let mut last = qp::ddc_read_edid(out);
    for _ in 0..2 {
        match last {
            Ok(_) if !edid_modes::block0_valid(out) => last = qp::ddc_read_edid(out),
            _ => break,
        }
    }
    let n = last?;
    if edid_modes::block0_valid(out) {
        *LAST_GOOD_EDID.lock() = Some(*out);
        return Ok(n);
    }
    if let Some(good) = *LAST_GOOD_EDID.lock() {
        *out = good;
        uart.write_line(
            "nexusai: hdmi: the monitor's EDID came back damaged three times - using the one read earlier this boot",
        );
        return Ok(256);
    }
    uart.write_line("nexusai: hdmi: the monitor's EDID is damaged (header or checksum)");
    Ok(n)
}

/// Choose the HDMI0 output mode from the sink's EDID under [`policy`] - the
/// ONE rule shared by the boot modeset (`main::bring_up_native_hdmi_early`)
/// and [`reprobe`]. `None` = the fixed CEA 1080p60 path.
pub fn select_mode(
    edid: &[u8; 256],
    caps: Option<qp::HdmiCaps>,
    uart: &mut Uart,
) -> Option<edid_modes::Mode> {
    EDID_PRINT.store(edid_modes::fingerprint(edid), Ordering::Relaxed);
    let pol = policy();
    let list = edid_modes::list(edid);
    let choice = edid_modes::choose(list.as_slice(), &limits_for(caps), pol);
    let mut txt = [0u8; 24];
    let n = edid_modes::policy_text(pol, &mut txt);
    uart.write(b"nexusai: HDMI mode policy=");
    uart.write(&txt[..n]);
    if choice.fell_back {
        uart.write(b" not offered by this monitor/link - using its preferred mode");
    }
    match choice.mode {
        Some(m) => {
            uart.write(b" -> ");
            uart.write_dec(m.hact);
            uart.write(b"x");
            uart.write_dec(m.vact);
            uart.write(b"@");
            uart.write_dec(m.refresh_hz());
            uart.write(b" pixclk_khz=");
            uart.write_dec(m.pixclk_khz);
            if m.vic != 0 {
                uart.write(b" vic=");
                uart.write_dec(m.vic as u32);
            }
            uart.write_line("");
            if edid_modes::use_fixed_1080p60(pol, &m) {
                None
            } else {
                Some(m)
            }
        }
        None => {
            uart.write_line(" -> no usable EDID mode");
            None
        }
    }
}

fn reprobe_inner(uart: &mut Uart) -> bool {
    const FB: usize = crate::kernel::memory::VGA_MMIO_BASE;
    // End of the reserved scanout region and the boot background - keep equal
    // to `main.rs` (`FB_END` in `inherit_uboot_plane_for_llm`, `BOOT_BG`).
    const FB_END: usize = 0xF000_0000;
    const BOOT_BG: u32 = 0xff10_1018;
    // Same claim as the boot path: the legacy display_rk3588 configurator
    // must not touch the VOP2 (its vop2_write no-ops while this is set).
    display_rk3588::VOP2_HW_OWNED.store(true, Ordering::Release);

    // ── Stage 0 (mirrors boot): clocks + DDC/HPD io-path. All idempotent. ──
    cru_rk3588::enable_vop2();
    cru_rk3588::route_dclk_vop0_to_hdmiphy0();
    cru_rk3588::enable_hdmitx0();
    cru_rk3588::pin_hdptx0_ref_24m();
    vop2_rk3588::init_hdmi0_io_path();
    qp::enable_hdmi_1080p60_regs_only();
    qp::i2cm_init_hw();

    // Committed VP totals BEFORE touching anything: the same-mode fast path
    // skips the VOP2 reprogram entirely, and the latch-miss restore needs the
    // previous mode's rate.
    let pre = vop2_rk3588::probe_state_1080p60();
    let cur_htotal = pre.vp_htotal_hs_end >> 16;
    let cur_vtotal = pre.vp_vtotal_vs_end >> 16;

    // ── Stage 1: EDID → preferred DTD → one target mode (mirrors boot). ────
    let mut edid = [0u8; 256];
    let mut chosen: Option<edid_modes::Mode> = None;
    let mut sink_scdc_ok = true;
    match read_edid_checked(&mut edid, uart) {
        Ok(n) => {
            uart.write("nexusai: hdmi reprobe: EDID OK bytes=0x".as_bytes());
            uart.write_hex_u64(n as u64);
            uart.write_line("");
            let caps = qp::parse_hdmi_caps(&edid);
            chosen = select_mode(&edid, Some(caps), uart);
            // Same SCDC/HIGHBR gate as boot: never scramble a sink that
            // advertised SCDC=no.
            if let Some(m) = &chosen {
                if hdptx_rk3588::is_hdmi20_rate((m.pixclk_khz as u64) * 1000)
                    && caps.has_cea_ext
                    && !caps.scdc_present
                {
                    chosen = None;
                }
            }
            sink_scdc_ok = caps.scdc_present || !caps.has_cea_ext;
        }
        Err(e) => {
            uart.write("nexusai: hdmi reprobe: EDID read FAILED=".as_bytes());
            uart.write(match e {
                qp::DdcErr::Timeout => "TIMEOUT".as_bytes(),
                qp::DdcErr::Nack => "NACK".as_bytes(),
            });
            uart.write(" hpd_status1=0x".as_bytes());
            uart.write_hex_u64(qp::read_hpd_status1() as u64);
            uart.write_line(" — using fixed 1080p60");
        }
    }
    let native = chosen;
    if let Some(d) = &native {
        // Pace the GUI render loop to the panel refresh (mirrors boot).
        let hz = d.refresh_hz();
        if hz != 0 {
            vga::set_display_refresh_hz(hz);
        }
    }

    let (t, rate_khz, w, h, vic, highbr): (vop2_rk3588::Timing, u32, usize, usize, u8, bool) =
        match &native {
            Some(d) => {
                let rate_hz = (d.pixclk_khz as u64) * 1000;
                let highbr = hdptx_rk3588::is_hdmi20_rate(rate_hz) && sink_scdc_ok;
                uart.write("nexusai: hdmi reprobe: native mode w=0x".as_bytes());
                uart.write_hex_u64(d.hact as u64);
                uart.write(" h=0x".as_bytes());
                uart.write_hex_u64(d.vact as u64);
                uart.write(" pixclk_khz=0x".as_bytes());
                uart.write_hex_u64(d.pixclk_khz as u64);
                uart.write_line(if highbr {
                    " link=HDMI2.0 (HIGHBR+scramble)"
                } else {
                    " link=HDMI1.4 (LOWBR)"
                });
                (
                    vop2_rk3588::Timing::from_dtd(
                        d.hact,
                        d.hsync_start,
                        d.hsync_end,
                        d.htotal,
                        d.vact,
                        d.vsync_start,
                        d.vsync_end,
                        d.vtotal,
                        d.hsync_pos,
                        d.vsync_pos,
                    ),
                    d.pixclk_khz,
                    d.hact as usize,
                    d.vact as usize,
                    0u8,
                    highbr,
                )
            }
            None => {
                uart.write_line("nexusai: hdmi reprobe: fixed 1080p60 fallback");
                (
                    vop2_rk3588::T_1080P60,
                    148_500u32,
                    1920usize,
                    1080usize,
                    16u8,
                    false,
                )
            }
        };

    let tgt_htotal = t.hact + t.hfp + t.hsync + t.hbp;
    let tgt_vtotal = t.vact + t.vfp + t.vsync + t.vbp;
    // Same-mode fast path: the VP already rasters the target timing, so skip
    // the VOP2 reprogram (and its live-latch risk) and only re-drive the
    // link. This is the common case for "booted headless → fallback 1080p60 →
    // plugged a 1080p monitor".
    // 2026-12-18: the drawn size is part of "the same mode" - `hdmi scale
    // on|off` changes it under an unchanged timing and must reprogram the
    // window.
    let want_src = render_source_for(t.hact, t.vact);
    let same_mode = cur_htotal == tgt_htotal
        && cur_vtotal == tgt_vtotal
        && cur_htotal != 0
        && vop2_rk3588::primary_source() == want_src;

    // PHY first, then VOP2 (boot order). Re-locking the ROPLL glitches dclk
    // briefly even at the same rate — unavoidable on a re-assert, and a
    // re-lock is exactly what a boot-time FAILED lock (no sink termination)
    // needs.
    let locked = hdptx_rk3588::enable_tmds_for_rate((rate_khz as u64) * 1000, 8);
    uart.write(if locked {
        "nexusai: hdmi reprobe: PHY locked, mux=0x".as_bytes()
    } else {
        "nexusai: hdmi reprobe: PHY lock FAILED, mux=0x".as_bytes()
    });
    uart.write_hex_u64(cru_rk3588::dclk_vop0_mux() as u64);
    uart.write_line("");

    let mut latched = true;
    if same_mode {
        uart.write_line("nexusai: hdmi reprobe: VP timing unchanged — link-only re-assert");
    } else {
        // NOTE: a live re-modeset disturbs any running GUI present / video
        // overlay (set_mode parks Cluster0); hotplug is a rare operator event
        // and the compositor re-arms on the next frame.
        // 2026-12-18 (5 Plus full image, owner: "stars of colors" late in
        // boot, just before the console): this modeset pointed the window at
        // FB without ever writing FB.  On that image nothing lights the
        // display at boot (see `poll`), so the first picture was DRAM nobody
        // had written since power-on; after a size change it is the old
        // picture read at the wrong stride.  Fill the buffer the window is
        // about to read with the boot background first (as both boot paths
        // do), and flush it: VOP2's DMA does not snoop the CPU cache.
        {
            let (cw, ch) = want_src.map_or((w, h), |(sw, sh)| (sw as usize, sh as usize));
            let words = cw.saturating_mul(ch);
            if FB.saturating_add(words.saturating_mul(4)) <= FB_END {
                // SAFETY: [FB, FB_END) is the reserved, identity-mapped
                // scanout region (memory::VGA_MMIO_BASE); `words` u32s fit.
                unsafe {
                    let px = FB as *mut u32;
                    for i in 0..words {
                        px.add(i).write_volatile(BOOT_BG);
                    }
                }
                crate::arch::aarch64::flush_data_cache_range(FB, FB + words * 4);
            }
        }
        let _ = vop2_rk3588::set_mode_src(&t, FB, want_src);
        // Verify the new VP timing actually latched (the known RK3588
        // two-pass re-modeset failure keeps the OLD totals in the active
        // bank).
        // 2026-12-17 (board: `hdmi mode 1920x1080` from a 3840x2160@60 boot
        // stayed at 4K): cfg_done latches at the NEXT frame start - up to one
        // whole frame of the OLD mode later (~17 ms at 60 Hz, 33 ms at 30 Hz,
        // and the dclk just moved to the new rate).  The single read ~1 ms
        // after cfg_done could not see a latch that had not happened yet, and
        // the "not latched" branch then put the PHY back on the old rate under
        // a VP about to raster the new timing.  Look for up to 100 ms.
        let exp_h = (tgt_htotal << 16) | t.hsync;
        let exp_v = (tgt_vtotal << 16) | t.vsync;
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        let start = crate::arch::aarch64::counter_value();
        let mut post = vop2_rk3588::probe_state_1080p60();
        loop {
            latched = post.vp_htotal_hs_end == exp_h && post.vp_vtotal_vs_end == exp_v;
            let waited = crate::arch::aarch64::counter_value().wrapping_sub(start);
            if latched || waited > freq / 10 {
                break;
            }
            post = vop2_rk3588::probe_state_1080p60();
        }
        if !latched {
            uart.write("nexusai: hdmi reprobe: VP re-modeset did NOT latch (got h/v=0x".as_bytes());
            uart.write_hex_u64(post.vp_htotal_hs_end as u64);
            uart.write("/0x".as_bytes());
            uart.write_hex_u64(post.vp_vtotal_vs_end as u64);
            uart.write_line(") — restoring previous link");
        }
    }

    if !latched {
        // The VP still rasters the PREVIOUS timing but the PHY is now at the
        // new rate — a mismatch that guarantees a black screen. Re-lock the
        // PHY at the previous mode's rate and re-assert the link for it.
        // Rate source: the boot/reprobe-recorded pixclk, else an estimate
        // from the committed totals × the current refresh rate.
        let prev_khz = COMMITTED_PIX_KHZ.load(Ordering::Relaxed);
        let prev_khz = if prev_khz != 0 {
            prev_khz
        } else if cur_htotal != 0 && cur_vtotal != 0 {
            let hz = vga::display_refresh_hz().max(1) as u64;
            ((cur_htotal as u64 * cur_vtotal as u64 * hz) / 1000) as u32
        } else {
            0
        };
        if prev_khz == 0 {
            uart.write_line("nexusai: hdmi reprobe: no previous rate known — leaving new link up");
            // Nothing sane to restore to; drive the link for the NEW mode and
            // hope the panel tolerates the un-latched raster. Better than
            // black on some sinks, and the next hotplug cycle re-tries.
            qp::enable_hdmi_regs_only(vic, highbr);
            qp::scdc_force_tmds(highbr);
            return false;
        }
        let prev_highbr = hdptx_rk3588::is_hdmi20_rate((prev_khz as u64) * 1000);
        let re = hdptx_rk3588::enable_tmds_for_rate((prev_khz as u64) * 1000, 8);
        uart.write("nexusai: hdmi reprobe: previous link re-locked pixclk_khz=0x".as_bytes());
        uart.write_hex_u64(prev_khz as u64);
        uart.write(if re { b" (ok)" } else { b" (FAILED)" });
        uart.write_line(" — panel shows the PREVIOUS mode (scaled), not native");
        qp::enable_hdmi_regs_only(if prev_khz == 148_500 { 16 } else { 0 }, prev_highbr);
        qp::scdc_force_tmds(prev_highbr);
        return true;
    }

    // Re-assert the HDMI-QP controller for the committed mode (correct AVI
    // VIC + scrambler), then program the sink SCDC to match (boot order).
    qp::enable_hdmi_regs_only(vic, highbr);
    qp::scdc_force_tmds(highbr);

    // Tell the compositor the real geometry WITHOUT routing through the
    // legacy display_rk3588 configurator: re-registering the handoff FB also
    // tears down any live flip chain (it re-arms lazily against the new mode)
    // and sets mode_width/height + mmio_base, exactly what the inherit paths
    // do at boot. stride = width: set_mode programs Esmart0 VIR = hact.
    // 2026-12-18: under a scaled main window the buffer is the DRAWN size
    // (what the window actually reads, from the register state just
    // committed - on the same-mode path too); the committed mode stays the
    // screen's.
    let (fw, fh) = match vop2_rk3588::primary_source() {
        Some((sw, sh)) => (sw as usize, sh as usize),
        None => (w, h),
    };
    vga::set_native_handoff_fb(FB, fw, fh, fw);
    note_committed_mode(rate_khz, w, h);
    uart.write("nexusai: hdmi reprobe: committed w=0x".as_bytes());
    uart.write_hex_u64(w as u64);
    uart.write(" h=0x".as_bytes());
    uart.write_hex_u64(h as u64);
    if (fw, fh) != (w, h) {
        uart.write(b" drawn at ");
        uart.write_dec(fw as u32);
        uart.write(b"x");
        uart.write_dec(fh as u32);
        uart.write(b" (scaled by the display)");
    }
    uart.write_line("");
    true
}

/// What the HDMI0 monitor offers, read from its EDID: the link it speaks,
/// what this output can drive on it, and every progressive mode it lists.
/// Shared by `hdmi modes` and device Python's `display.modes()`
/// (2026-12-17).
pub struct ModesReport {
    pub caps: qp::HdmiCaps,
    pub lim: edid_modes::Limits,
    pub list: edid_modes::ModeList,
}

/// Read the monitor's EDID (DDC is I2C + HPD only: scanout is not
/// disturbed) into a [`ModesReport`].
pub fn modes_report() -> Result<ModesReport, qp::DdcErr> {
    let mut edid = [0u8; 256];
    qp::ddc_read_edid(&mut edid)?;
    let caps = qp::parse_hdmi_caps(&edid);
    Ok(ModesReport {
        caps,
        lim: limits_for(Some(caps)),
        list: edid_modes::list(&edid),
    })
}

/// Whether `m` is the mode on the screen now: size, clock and refresh
/// (board 2026-12-17: 3840x2160 at 60 and at 50 Hz share the 594 MHz
/// clock, and both were marked).
pub fn is_current(m: &edid_modes::Mode) -> bool {
    let (cw, ch, ckhz) = committed_mode();
    let hz_now = vga::display_refresh_hz();
    m.hact == cw
        && m.vact == ch
        && (ckhz == 0 || m.pixclk_khz.abs_diff(ckhz) <= 1000)
        && (hz_now == 0 || m.refresh_hz() == hz_now)
}

/// `hdmi modes`: every mode the HDMI0 monitor's EDID lists, whether this
/// output can drive it, and what each policy would pick (2026-12-17).
/// DDC is I2C + HPD only, so reading the EDID does not disturb scanout.
pub fn list_modes(uart: &mut Uart) {
    let ModesReport { caps, lim, list } = match modes_report() {
        Ok(r) => r,
        Err(e) => {
            uart.write_line(match e {
                qp::DdcErr::Timeout => {
                    "hdmi modes: no answer from the monitor (EDID read timed out)"
                }
                qp::DdcErr::Nack => "hdmi modes: no monitor answered (EDID read NACK)",
            });
            return;
        }
    };
    uart.write(b"monitor link: ");
    uart.write(match caps.version {
        qp::HdmiVersion::Dvi => b"DVI/HDMI 1.0".as_slice(),
        qp::HdmiVersion::Hdmi14 => b"HDMI 1.4".as_slice(),
        qp::HdmiVersion::Hdmi20 => b"HDMI 2.0".as_slice(),
    });
    uart.write(b", this output drives up to ");
    uart.write_dec(lim.max_pixclk_khz);
    uart.write(b" kHz");
    uart.write_line(if caps.scdc_present {
        ", scrambling supported"
    } else {
        ""
    });
    for m in list.as_slice() {
        uart.write(b"  ");
        uart.write_dec(m.hact);
        uart.write(b"x");
        uart.write_dec(m.vact);
        uart.write(b" @ ");
        uart.write_dec(m.refresh_hz());
        uart.write(b" Hz  ");
        uart.write_dec(m.pixclk_khz);
        uart.write(b" kHz");
        if m.preferred {
            uart.write(b"  preferred");
        }
        if m.vic != 0 {
            uart.write(b"  vic ");
            uart.write_dec(m.vic as u32);
        }
        uart.write(match edid_modes::check(m, &lim) {
            Ok(()) => b"  ok".as_slice(),
            Err(edid_modes::Unusable::TooFast) => b"  too fast for this link".as_slice(),
            Err(edid_modes::Unusable::TooLarge) => b"  larger than 3840x2160".as_slice(),
            Err(edid_modes::Unusable::TooSmall) => b"  too small".as_slice(),
        });
        if is_current(m) {
            uart.write(b"  <- now");
        }
        uart.write_line("");
    }
    if list.as_slice().is_empty() {
        uart.write_line("  (the EDID lists no progressive mode)");
    }
    for (name, p) in [
        ("auto", edid_modes::Policy::Auto),
        ("preferred", edid_modes::Policy::Preferred),
        ("max", edid_modes::Policy::Max),
    ] {
        let c = edid_modes::choose(list.as_slice(), &lim, p);
        uart.write(b"policy ");
        uart.write(name.as_bytes());
        uart.write(b" -> ");
        match c.mode {
            Some(m) => {
                uart.write_dec(m.hact);
                uart.write(b"x");
                uart.write_dec(m.vact);
                uart.write(b"@");
                uart.write_dec(m.refresh_hz());
                uart.write_line("");
            }
            None => uart.write_line("1920x1080@60 (fixed fallback)"),
        }
    }
    let mut txt = [0u8; 24];
    let n = edid_modes::policy_text(policy(), &mut txt);
    uart.write(b"policy now: ");
    uart.write(&txt[..n]);
    uart.write_line("");
}

/// What [`follow_input`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Follow {
    /// The screen already shows that size (and rate, when offered).
    Already,
    /// Switched the output to `w` x `h` at `hz`.
    Switched { w: u32, h: u32, hz: u32 },
    /// The monitor/link offers no mode of that size: nothing changed.
    NotOffered,
    /// No answer from the monitor's EDID: nothing changed.
    NoEdid,
    /// The re-probe did not take (VOP2 live re-modeset); the previous mode
    /// and policy stand.
    Failed,
}

/// Screen follows the input (2026-12-17, owner decision for `camera
/// stream`): switch HDMI0 to the HDMI input's `w` x `h` - at `hz` when the
/// monitor offers it, else the highest rate it offers at that size - so
/// the picture is shown 1:1. A size the monitor/link does not offer
/// changes nothing (never a fall back to "preferred", which would be a
/// pointless re-modeset). Uses the output mode policy + [`reprobe`], so
/// a later hotplug keeps the mode; on failure the old policy is put back.
pub fn follow_input(w: u32, h: u32, hz: u32, uart: &mut Uart) -> Follow {
    let mut edid = [0u8; 256];
    if read_edid_checked(&mut edid, uart).is_err() {
        // 2027-01-01 (board: 4K60 input, "EDID did not answer" although
        // nothing had to change): without the EDID no switch is possible
        // anyway, so a screen this kernel already set to the input's size,
        // drawn at its own size, is "already".  The rate cannot be compared
        // here - the mode list is what names it.
        let (cw, ch, ckhz) = committed_mode();
        if cw == w && ch == h && ckhz != 0 && vop2_rk3588::primary_source().is_none() {
            INPUT_NATIVE.store(true, Ordering::Relaxed);
            return Follow::Already;
        }
        return Follow::NoEdid;
    }
    let caps = qp::parse_hdmi_caps(&edid);
    let lim = limits_for(Some(caps));
    let list = edid_modes::list(&edid);
    let (w16, h16) = (w.min(0xFFFF) as u16, h.min(0xFFFF) as u16);
    let mut pick = None;
    for p in [
        edid_modes::Policy::Exact {
            w: w16,
            h: h16,
            hz: hz.min(240) as u16,
        },
        edid_modes::Policy::Exact {
            w: w16,
            h: h16,
            hz: 0,
        },
    ] {
        let c = edid_modes::choose(list.as_slice(), &lim, p);
        if !c.fell_back {
            if let Some(m) = c.mode {
                pick = Some((p, m));
                break;
            }
        }
    }
    let Some((p, m)) = pick else {
        return Follow::NotOffered;
    };
    let (cw, ch, ckhz) = committed_mode();
    if cw == m.hact
        && ch == m.vact
        && ckhz != 0
        && ckhz.abs_diff(m.pixclk_khz) <= m.pixclk_khz / 500
        // 2026-12-18: the same mode drawn at half size is not "already":
        // the input is shown 1:1 only on a picture of the mode's own size.
        && vop2_rk3588::primary_source().is_none()
    {
        // Keep it at its own size across a later hotplug re-probe too.
        INPUT_NATIVE.store(true, Ordering::Relaxed);
        return Follow::Already;
    }
    let before = MODE_POLICY.load(Ordering::Relaxed);
    let before_native = INPUT_NATIVE.load(Ordering::Relaxed);
    set_policy(p);
    INPUT_NATIVE.store(true, Ordering::Relaxed);
    let ok = reprobe(uart);
    let (nw, nh, _) = committed_mode();
    if ok && nw == m.hact && nh == m.vact {
        Follow::Switched {
            w: m.hact,
            h: m.vact,
            hz: m.refresh_hz(),
        }
    } else {
        MODE_POLICY.store(before, Ordering::Relaxed);
        INPUT_NATIVE.store(before_native, Ordering::Relaxed);
        Follow::Failed
    }
}

/// `hdmi edid`: the HDMI0 monitor's EDID as hex (256 bytes, 16 a line) and
/// what the parser makes of it (2026-12-17: the bench monitor read as HDMI
/// 1.4 while the owner knows it is HDMI 2.0 - the bytes settle it).
pub fn dump_edid(uart: &mut Uart) {
    let mut edid = [0u8; 256];
    if qp::ddc_read_edid(&mut edid).is_err() {
        uart.write_line("hdmi edid: no answer from the monitor");
        return;
    }
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for (row, chunk) in edid.chunks(16).enumerate() {
        let mut line = [b' '; 4 + 16 * 3];
        line[0] = HEX[(row >> 4) & 0xf];
        line[1] = HEX[row & 0xf];
        line[2] = b'0';
        line[3] = b':';
        for (k, b) in chunk.iter().enumerate() {
            line[4 + k * 3 + 1] = HEX[(b >> 4) as usize];
            line[4 + k * 3 + 2] = HEX[(b & 0xf) as usize];
        }
        uart.write(&line);
        uart.write_line("");
    }
    let c = edid_modes::sink_caps(&edid);
    uart.write(b"parsed: HDMI ");
    uart.write(match c.version {
        20 => b"2.0".as_slice(),
        14 => b"1.4".as_slice(),
        _ => b"1.0/DVI".as_slice(),
    });
    uart.write(b", max TMDS ");
    uart.write_dec(c.max_tmds_khz);
    uart.write(b" kHz, SCDC ");
    uart.write_line(if c.scdc_present { "yes" } else { "no" });
}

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
use super::{cru_rk3588, display_rk3588, dw_hdmi_qp_rk3588 as qp, hdptx_rk3588, vga, vop2_rk3588};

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
/// Gated to the 5B — that is the board whose vendor DT carries the quirk;
/// other RK3588 boards keep their previous (firmware-driven) behaviour.
#[cfg(feature = "board-orangepi-5b")]
fn wire_connector_power() {
    use super::gpio_rk3588::{self, Direction, HDMI_HPD};

    cru_rk3588::enable_gpio4();
    cru_rk3588::mux_hdmi0_enable_gpio();
    gpio_rk3588::set_direction(HDMI_HPD, Direction::Output);
    gpio_rk3588::write_pin(HDMI_HPD, true);
}

/// Non-5B RK3588 boards: no vendor enable-gpios quirk is documented, so do
/// nothing (connector +5 V is firmware/board-managed there).
#[cfg(not(feature = "board-orangepi-5b"))]
fn wire_connector_power() {}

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

/// The mode the link was last successfully committed at, as reported by the
/// boot bring-up / a successful reprobe. pix_khz = 0 means "inherited plane,
/// rate unknown" (the U-Boot/skeleton inherit paths never learn the clock).
/// Used to restore the link when a live re-modeset fails to latch.
static COMMITTED_PIX_KHZ: AtomicU32 = AtomicU32::new(0);
static COMMITTED_W: AtomicU32 = AtomicU32::new(0);
static COMMITTED_H: AtomicU32 = AtomicU32::new(0);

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
        return;
    }
    if level_u8 == stable {
        CAND_COUNT.store(0, Ordering::Relaxed);
        return;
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
        // Detach: leave the scanout running (harmless — TMDS keeps toggling,
        // and a quick re-plug of the SAME monitor re-syncs without a modeset).
        uart.write("nexusai: hdmi hotplug: monitor detached (status1=0x".as_bytes());
        uart.write_hex_u64(status1 as u64);
        uart.write_line(")");
    }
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

fn reprobe_inner(uart: &mut Uart) -> bool {
    const FB: usize = crate::kernel::memory::VGA_MMIO_BASE;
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
    let mut dtd: Option<qp::Dtd> = None;
    let mut sink_caps: Option<qp::HdmiCaps> = None;
    match qp::ddc_read_edid(&mut edid) {
        Ok(n) => {
            uart.write("nexusai: hdmi reprobe: EDID OK bytes=0x".as_bytes());
            uart.write_hex_u64(n as u64);
            uart.write_line("");
            sink_caps = Some(qp::parse_hdmi_caps(&edid));
            let mut b0 = [0u8; 128];
            b0.copy_from_slice(&edid[..128]);
            dtd = qp::edid_preferred_dtd(&b0);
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
    // Same acceptance bounds as boot (25..600 MHz, >=640x480); an EDID whose
    // preferred mode IS plain 1080p uses the hardcoded clean CEA timing, not
    // whatever the DTD says.
    let native = dtd.filter(|d| {
        d.hact >= 640
            && d.vact >= 480
            && d.pixclk_khz >= 25_000
            && d.pixclk_khz <= 600_000
            && (d.hact != 1920 || d.vact != 1080)
    });
    if let Some(d) = &native {
        // Pace the GUI render loop to the panel refresh (mirrors boot).
        let denom = (d.htotal as u64) * (d.vtotal as u64);
        if let Some(hz) = (d.pixclk_khz as u64 * 1000 + denom / 2).checked_div(denom) {
            vga::set_display_refresh_hz(hz as u32);
        }
    }

    let (t, rate_khz, w, h, vic, highbr): (vop2_rk3588::Timing, u32, usize, usize, u8, bool) =
        match &native {
            Some(d) => {
                let rate_hz = (d.pixclk_khz as u64) * 1000;
                let highbr = hdptx_rk3588::is_hdmi20_rate(rate_hz)
                    && sink_caps
                        .map(|c| c.scdc_present || !c.has_cea_ext)
                        .unwrap_or(true);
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
    let same_mode = cur_htotal == tgt_htotal && cur_vtotal == tgt_vtotal && cur_htotal != 0;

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
        vop2_rk3588::set_mode(&t, FB);
        // Verify the new VP timing actually latched (the known RK3588
        // two-pass re-modeset failure keeps the OLD totals in the active
        // bank).
        let post = vop2_rk3588::probe_state_1080p60();
        let exp_h = (tgt_htotal << 16) | t.hsync;
        let exp_v = (tgt_vtotal << 16) | t.vsync;
        latched = post.vp_htotal_hs_end == exp_h && post.vp_vtotal_vs_end == exp_v;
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
    vga::set_native_handoff_fb(FB, w, h, w);
    note_committed_mode(rate_khz, w, h);
    uart.write("nexusai: hdmi reprobe: committed w=0x".as_bytes());
    uart.write_hex_u64(w as u64);
    uart.write(" h=0x".as_bytes());
    uart.write_hex_u64(h as u64);
    uart.write_line("");
    true
}

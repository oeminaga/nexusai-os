//! RK3588 HDMI0 HPD level decode — pure leaf (no MMIO), the single source of
//! truth for "monitor attached" shared by the dw-hdmi-qp driver and the
//! runtime hotplug poller, and re-included by the host unit tests.
//!
//! The level lives in `RK3588_GRF_SOC_STATUS1` (SYS_GRF 0xFD58_C000 + 0x384 =
//! 0xFD58_C384) **bit 16**, active-high (the sink pulls HPD up when ready).
//! Two authoritative sources agree: mainline `dw_hdmi_qp-rockchip.c` uses
//! `RK3588_HDMI0_LEVEL_INT = BIT(16)`, and the hardware-verified skeleton
//! polls `rd32(0xFD58_C384) & (1 << 16)` (boot/rk3588-skeleton/src/main.rs,
//! HPD wait loop + the GPIO4_B6 comment at :513).
//!
//! 2026-10-27 regression fix: the hotplug poller (`hdmi_hotplug_rk3588::
//! plugged`) previously read **bit 19** (`RK3588_HDMI0_HPD_PORT_LEVEL`, since
//! removed) — bit 19 is unassigned in the TRM and always reads 0, so no
//! attach edge ever fired and a monitor plugged in after boot stayed black
//! forever. Bit 18 (`RK3588_HDMI0_IHPD_PORT`, kept in `dw_hdmi_qp_rk3588`) is
//! the controller's internal HPD interrupt status, NOT the GRF pad level —
//! don't "simplify" this helper onto it either.

/// `GRF_SOC_STATUS1` bit for the HDMI0 HPD pad level (see module header).
pub const RK3588_HDMI0_LEVEL_INT: u32 = 1 << 16;

/// True when the HDMI0 sink asserts HPD in a raw `GRF_SOC_STATUS1` sample.
pub fn hpd0_plugged(status1: u32) -> bool {
    status1 & RK3588_HDMI0_LEVEL_INT != 0
}

/// What an HDMI re-probe (hotplug attach edge or `vga reprobe`) may do to the
/// display pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReprobePlan {
    /// The scanout was INHERITED from U-Boot / the skeleton: leave VOP2
    /// (video port, overlay routing, plane, dclk) and the PHY exactly as the
    /// first stage left them and only re-assert the sink-side link state an
    /// HPD cycle loses (SCDC scrambling / TMDS clock ratio).
    LinkOnly,
    /// The kernel's own `vop2_rk3588::set_mode` committed this mode (or nothing
    /// is committed yet — headless boot): the full EDID → PHY → VOP2 modeset.
    FullModeset,
}

/// Decide the re-probe plan from what the boot bring-up recorded via
/// `hdmi_hotplug_rk3588::note_committed_mode`. Both inherit paths in main.rs
/// record `pix_khz == 0` with the plane's real geometry; the kernel modeset
/// records its real pixel clock; nothing recorded leaves `w == 0`.
///
/// 2026-11-03 (operator report: solid BLUE screen after re-plugging HDMI):
/// re-probe used to run the full modeset unconditionally. On an inherited
/// scanout the VP0 timing read-back is 0/stale, so it took the "mode changed"
/// branch and `set_mode` re-routed every window to VP0 (`OVL_PORT_SEL` 0x7887,
/// the inherited port switched off) and painted VP0's EL1 diagnostic
/// background blue (`vop2_rk3588::set_mode`, `DSP_BG`) — with the Esmart0
/// window not compositing, only that blue reached the panel, while the
/// latch check passed and the console said "link up".
pub fn reprobe_plan(committed_pix_khz: u32, committed_w: u32) -> ReprobePlan {
    if committed_pix_khz == 0 && committed_w != 0 {
        ReprobePlan::LinkOnly
    } else {
        ReprobePlan::FullModeset
    }
}

/// dw-hdmi-qp `SCRAMB_CONFIG0` bit 0: the controller is scrambling TMDS
/// (HDMI 2.0, > 340 MHz). On an inherited link this is the only trustworthy
/// record of whether the first stage drove an HDMI 2.0 rate, so the sink's
/// SCDC must be re-programmed to match it after an HPD cycle (sinks reset
/// `Scrambling_Enable` / `TMDS_Bit_Clock_Ratio` on unplug → black at 4K60).
pub fn link_scrambled(scramb_config0: u32) -> bool {
    scramb_config0 & 1 != 0
}

/// Why the windows are kept from reading their framebuffer
/// (`hdmi_hotplug_rk3588::reclaim_*`, 2026-12-18): no monitor answers, or a
/// local inference runs while the screen only shows the idle start screen.
pub const RECLAIM_NO_MONITOR: u8 = 1;
pub const RECLAIM_IDLE_INFERENCE: u8 = 2;

/// No monitor: plug-detect is low AND the EDID does not answer.  Never the
/// HPD level alone - the Orange Pi 5 Plus reads it low with a monitor
/// attached and showing the picture (board 2026-12-17).
pub fn no_monitor(hpd_high: bool, edid_answers: bool) -> bool {
    !hpd_high && !edid_answers
}

/// The screen is idle: nothing owns it but the start logo / screensaver.
/// A foreground Python / NXUI / WM session is in use whatever its input
/// activity (it may be a patient monitor) and always keeps its picture.
pub fn screen_idle(interpreter_busy: bool, foreground_gui: bool, wm_window: bool) -> bool {
    !interpreter_busy && !foreground_gui && !wm_window
}

/// Whether the windows read their framebuffer, from the operator switch
/// and the reasons that hold.
pub fn scanout_wanted(reclaim_enabled: bool, reasons: u8) -> bool {
    !reclaim_enabled || reasons == 0
}

/// Seconds between EDID reads while plug-detect is low: quick while no
/// monitor answers (one arriving on a board without a working plug-detect
/// is noticed), slow while one does (each read stalls the console for the
/// length of an I2C block).
pub fn absent_check_period_s(edid_answered_last: bool) -> u64 {
    if edid_answered_last {
        60
    } else {
        10
    }
}

/// Milliseconds without a key or pointer event before a background HDMI job
/// that stalls the console may start (2027-01-01, board: typing was slow).
/// The monitor-absent EDID read and the HDMI input's no-lock retry both run
/// on the console core and read no key while they run; neither is urgent, so
/// both wait for a pause in the typing.  Same length as the worker-pool
/// check's wait.
pub const QUIET_BEFORE_STALL_MS: u64 = 3_000;

/// Nobody typed or moved the pointer for [`QUIET_BEFORE_STALL_MS`].
/// `last_input_ticks` = counter value of the last input, 0 = none this boot.
pub fn input_quiet(now_ticks: u64, last_input_ticks: u64, freq_hz: u64) -> bool {
    last_input_ticks == 0
        || now_ticks.wrapping_sub(last_input_ticks)
            >= freq_hz.saturating_mul(QUIET_BEFORE_STALL_MS) / 1000
}

/// Seconds between two re-inits of an HDMI input that shows no lock, after
/// `fails_in_row` of them found nothing: 20, 40, 80, 160, then 300.  One
/// retry costs the console up to 3 s (300 ms when the source's +5 V is
/// absent); before 2027-01-01 it ran every 20 s for as long as no source was
/// locked.  The count starts again when the +5 V changes, a source locks or
/// leaves - a plug-in is then tried at once, as before.
pub fn rx_retry_period_s(fails_in_row: u32) -> u64 {
    (20u64 << fails_in_row.min(4)).min(300)
}

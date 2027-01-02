//! Runtime HDMI-RX (input) hotplug support for full-RK3588 boards
//! (Orange Pi 5 Plus / 5 Ultra).
//!
//! Why this exists (2026-10-25, operator report): the HDMI-RX capture path
//! ran exactly ONCE at boot (`main::…` → `video_source::hdmi_rx_show_frame`)
//! and the driver itself is IRQ-less by design (`hdmi_rx_rk3588` header: all
//! completion conditions are status-register polls). A source plugged in
//! after boot saw HPD asserted (the EDID sink persists from the boot attempt)
//! and happily drove TMDS into a receiver nobody re-initialised — the panel
//! stayed black forever. This module mirrors the TX-side
//! `hdmi_hotplug_rk3588` design: it polls the receiver's TMDS qp-clock lock
//! (`HdmiRx::is_connected`) from the console tick (`cli::poll`), debounces
//! it, and on the attach edge re-runs `HdmiRx::init` (timing detect +
//! datapath reset), captures one frame into a persistent DMA buffer and
//! presents it via the shared RGA blit (`video_source::blit_captured_frame`)
//! — the same present the boot path does.
//!
//! Detection model: the first poll runs one `init()` to arm the PHY/CMU and
//! assert HPD (idempotent; the boot attempt already did the same). From then
//! on the PHY stays powered with its CDR hunting, so the CMU lock bit tracks
//! a live source in real time and polling is one MMIO read per 200 ms. As a
//! safety net — the whole HDMI-RX path is BOOT-UNVERIFIED (2026-09-29), and
//! whether the lock bit tracks a late plug has never been observed on
//! silicon — a disconnected receiver is re-`init()`'d every
//! 20 s at first, then less often while nothing is found, and only in a
//! pause of the typing (`hdmi_hpd_level::rx_retry_period_s` / `input_quiet`,
//! 2027-01-01; each retry costs the console up to one lock wait); a
//! successful retry is treated as an attach.
//!
//! Scope: attach presents ONE frame (parity with boot). Live video is the
//! camera pipeline's job (`camera hdmi` / `camera stream`); continuously
//! blitting from the console tick would fight the compositor's present path.
//! Note this module keeps its own `HdmiRx` instance, separate from the
//! camera pipeline's (`camera.rs` static HDMI_RX): both run on the core-0
//! console context so they never execute concurrently, and `init()` is
//! idempotent, but a camera session opened on the HDMI backend and a hotplug
//! attach re-init serialise through the same hardware.
//! 2026-12-16: while the camera or `detect on` holds the receiver
//! (`hdmi_rx_rk3588::owner`) this module runs no `init` at all - no arming,
//! no attach, no 20 s retry; `show` refuses with the holder's name. Before,
//! a hotplug attach edge re-ran `init` (ARGB8888) under a running camera
//! stream. The handles' `init` no longer pulses HPD either: the EDID/HPD
//! step is once per boot for the whole receiver (`SINK_READY`).
//! 2026-12-17 (4K60): the failure ladder pulses HPD at most once per
//! plug-in (`HPD_PULSED` in the driver), and this module's arming and 20 s
//! retry use `init_quick` (one lock wait), so a source that never locks
//! costs the console at most one wait per retry. POWERPROVIDED follows the
//! debounced +5 V between inits (`follow_5v`).
//! 2026-12-18 (owner request: the screen follows the input "from boot and
//! when the source changes"): with `camera follow` on (the default) the
//! poller switches the HDMI output to the input's mode
//! (`hdmi_hotplug_rk3588::follow_input`) at the first poll after boot when
//! a source is already there, at every attach, and when the input's size
//! changes while the lock stays up (`hdmi_rx_rk3588::SizeWatch`, which
//! re-runs the attach). One try per event, never a retry loop. All of it
//! runs only here, on the idle console tick - never inside a foreground
//! command or a GUI session - and never while the camera or detection
//! holds the receiver (`camera stream` follows by itself).
//! BOARD-UNVERIFIED, like the live re-modeset it uses.
//!
//! Control: `camera hdmi hotplug [on|off|status|show]`. `show` is the manual
//! single-frame present (analogous to `vga reprobe` on the TX side).

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::hdmi_rx_rk3588::{HdmiInputFormat, HdmiRx, HdmiRxPixelFormat, SizeWatch};
use super::uart::Uart;
use super::video_source;

/// Poll rate divider: the console tick is unbounded, so throttle to ~5 Hz
/// (same as the TX poller). TMDS lock after HPD is a ~100 ms-scale event.
const POLL_HZ: u64 = 5;
/// Consecutive identical samples before a level change is believed
/// (same rationale as TX: cable insertion bounces).
const DEBOUNCE_SAMPLES: u8 = 2;
/// Poller enable. Default ON: unlike the TX re-modeset this path never
/// touches the VOP2 (the crash-gated path on board-local-llm), it only
/// re-inits the receiver and does one RGA blit. Runtime-controllable via
/// `camera hdmi hotplug on|off`.
static ENABLED: AtomicBool = AtomicBool::new(true);
/// Re-entry guard around attach/present (both the poller and the CLI verb
/// can call it).
static IN_ATTACH: AtomicBool = AtomicBool::new(false);
static LAST_POLL_TICK: AtomicU64 = AtomicU64::new(0);
static LAST_RETRY_TICK: AtomicU64 = AtomicU64::new(0);
/// Retries in a row that found no source (2027-01-01): the wait between two
/// grows with it (`hdmi_hpd_level::rx_retry_period_s`). 0 again when the
/// +5 V changes, a source locks or leaves.
static RETRY_FAILS: AtomicU32 = AtomicU32::new(0);
/// Whether the one-shot arming init has run (PHY powered, EDID/HPD asserted).
static ARMED: AtomicBool = AtomicBool::new(false);

// Debounce state. 0 = unknown (no stable level yet), 1 = unplugged,
// 2 = plugged. Console-context only (core 0, behind the cli gates), atomics
// for future-proofing rather than real concurrency.
static STABLE_LEVEL: AtomicU8 = AtomicU8::new(0);
static CAND_LEVEL: AtomicU8 = AtomicU8::new(0);
static CAND_COUNT: AtomicU8 = AtomicU8::new(0);

// The source's +5 V, debounced the same way (2026-12-17, `follow_5v`):
// 0 = unknown, 1 = absent, 2 = present.
static V5_STABLE: AtomicU8 = AtomicU8::new(0);
static V5_CAND: AtomicU8 = AtomicU8::new(0);
static V5_COUNT: AtomicU8 = AtomicU8::new(0);

/// Capture buffer physical address; 0 = not yet allocated. Allocated once on
/// the first successful attach and kept — the buffer is sized for the
/// video_source CAP (1920x1080 ARGB), and repeated alloc/free of 8 MiB of
/// contiguous frames per plug event would fragment the frame allocator.
static CAP_PA: AtomicU64 = AtomicU64::new(0);

/// Last presented input format (for `camera hdmi hotplug status`).
static COMMITTED_W: AtomicU32 = AtomicU32::new(0);
static COMMITTED_H: AtomicU32 = AtomicU32::new(0);
static COMMITTED_PIX_KHZ: AtomicU32 = AtomicU32::new(0);

/// `camera follow` as the console tick last passed it to [`poll`].
static FOLLOW: AtomicBool = AtomicBool::new(true);

/// Input size watch between attach edges. Console-context only, like `RX`.
static mut WATCH: SizeWatch = SizeWatch::new();

#[allow(static_mut_refs)]
fn watch() -> &'static mut SizeWatch {
    unsafe { &mut WATCH }
}

/// Screen follows the input: switch the HDMI output to `fmt`'s mode when
/// the monitor offers it, and say what happened in one line. True when the
/// screen mode was changed. Nothing with `camera follow off`, for an
/// interlaced input, or in a build without the native HDMI output.
#[allow(unused_variables)]
fn follow_screen(fmt: &HdmiInputFormat, uart: &mut Uart) -> bool {
    if !FOLLOW.load(Ordering::Relaxed) || fmt.interlaced {
        return false;
    }
    #[cfg(any(feature = "display-native-rk3588", feature = "display-native-rk3588s"))]
    {
        use super::hdmi_hotplug_rk3588::{follow_input, Follow};
        let (w, h) = (u32::from(fmt.width), u32::from(fmt.height));
        match follow_input(w, h, fmt.refresh_mhz.div_ceil(1000), uart) {
            Follow::Already => {}
            Follow::Switched { w, h, hz } => {
                uart.write_line(&alloc::format!(
                    "nexusai: hdmirx hotplug: screen switched to {w}x{h}@{hz} to match the input (camera follow off keeps the screen mode)"
                ));
                return true;
            }
            Follow::NotOffered => uart.write_line(&alloc::format!(
                "nexusai: hdmirx hotplug: the monitor offers no {w}x{h} mode - screen mode unchanged"
            )),
            Follow::NoEdid => uart.write_line(
                "nexusai: hdmirx hotplug: the monitor's EDID did not answer - screen mode unchanged",
            ),
            Follow::Failed => uart.write_line(
                "nexusai: hdmirx hotplug: the screen did not take the input's mode - previous mode kept",
            ),
        }
    }
    false
}

/// The receiver instance. Console-context only (core 0: cli tick + CLI
/// verbs), same `static mut` pattern as the camera pipeline's HDMI_RX.
static mut RX: Option<HdmiRx> = None;

#[allow(static_mut_refs)]
fn rx() -> &'static mut HdmiRx {
    unsafe {
        if RX.is_none() {
            let mut r = HdmiRx::new();
            r.set_pixel_format(HdmiRxPixelFormat::Argb8888);
            RX = Some(r);
        }
        RX.as_mut().unwrap()
    }
}

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    if on {
        // Re-baseline on (re-)enable so an already-attached source does not
        // immediately trigger a redundant present; a fresh attach still will.
        STABLE_LEVEL.store(0, Ordering::Release);
        CAND_COUNT.store(0, Ordering::Release);
    }
}

/// Arm the receiver once: full `init()` powers the PHY/CMU and asserts HPD
/// to the source (EDID RAM persists afterwards — the once-per-boot
/// `SINK_READY` skips the re-program on later inits). Result deliberately ignored: with no source
/// attached this returns NotLocked after the driver's lock budget but leaves
/// the PHY hunting, which is exactly the state the lock-bit poll needs.
///
/// 2026-12-18: the format of a source that was already there (attached
/// since before boot) is returned, once, so the screen can follow it.
fn arm_once() -> Option<HdmiInputFormat> {
    if ARMED.swap(true, Ordering::AcqRel) {
        return None;
    }
    let fmt = rx().init_quick().ok()?;
    watch().rebase(super::hdmi_rx_rk3588::live_size_word());
    Some(fmt)
}

/// Debounce one +5 V sample (`DEBOUNCE_SAMPLES` agreeing ticks) and let
/// POWERPROVIDED follow a committed change (`hdmi_rx_rk3588::follow_5v`).
/// The first sample after boot is committed at once.
#[cfg(target_os = "none")]
fn track_5v() {
    let Some(v5) = super::hdmi_rx_rk3588::source_5v_now() else {
        return;
    };
    let level = if v5 { 2u8 } else { 1u8 };
    let stable = V5_STABLE.load(Ordering::Relaxed);
    if level == stable {
        V5_COUNT.store(0, Ordering::Relaxed);
        return;
    }
    if stable != 0 {
        if V5_CAND.load(Ordering::Relaxed) != level {
            V5_CAND.store(level, Ordering::Relaxed);
            V5_COUNT.store(1, Ordering::Relaxed);
            return;
        }
        let n = V5_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        if n < DEBOUNCE_SAMPLES {
            return;
        }
    }
    V5_COUNT.store(0, Ordering::Relaxed);
    V5_STABLE.store(level, Ordering::Relaxed);
    RETRY_FAILS.store(0, Ordering::Relaxed);
    super::hdmi_rx_rk3588::follow_5v(v5);
}
#[cfg(not(target_os = "none"))]
fn track_5v() {}

/// Throttled poller, called from `cli::poll()` on core 0. MMIO-only and cheap
/// between events (one CMU status read per 200 ms); the heavy init + capture
/// runs once per confirmed attach edge (plus the slow disconnected retry).
///
/// 2026-12-20 (owner: "show this only in logging"): everything this
/// background path prints - attach / detach edges, the receiver's `locked`
/// and `NO LOCK` lines, the screen-follow result - landed in the middle of
/// the line the operator was typing. The run is captured with the UART
/// intercept and handed to `console_log::status_note` line by line: the
/// console log only, or the console too with `console notices on`. The
/// operator's own verbs (`camera hdmi ...`, `camera hdmi hotplug show`) call
/// `attach` directly and still print.
pub fn poll(uart: &mut Uart, follow: bool) {
    use crate::drivers::uart as u;
    // Under somebody else's capture the single intercept buffer is theirs.
    if u::is_intercept_active() {
        poll_inner(uart, follow);
        return;
    }
    u::intercept_begin();
    poll_inner(uart, follow);
    let overflowed = u::intercept_overflowed();
    let out = u::intercept_end();
    for line in out.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if let Ok(text) = core::str::from_utf8(line) {
            if !text.is_empty() {
                crate::kernel::console_log::status_note(text);
            }
        }
    }
    if overflowed {
        crate::kernel::console_log::status_note("nexusai: hdmirx hotplug: (more lines not kept)");
    }
}

fn poll_inner(uart: &mut Uart, follow: bool) {
    FOLLOW.store(follow, Ordering::Relaxed);
    if !enabled() {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let interval = freq / POLL_HZ;
    let last = LAST_POLL_TICK.load(Ordering::Relaxed);
    if now.wrapping_sub(last) < interval {
        return;
    }
    LAST_POLL_TICK.store(now, Ordering::Relaxed);

    // Absent/fused-off block (RK3588S): probe() is a plain read that returns
    // 0/0xFFFF_FFFF there; it gates every write inside init(). Cheap enough
    // to re-check every tick.
    if !rx().probe() {
        return;
    }

    // A PHY whose config port is dead (boot `init()` printed "PHY cr_para
    // DEAD") cannot be armed or retried from here: each init() busy-spins for
    // seconds on the console path and starved UART RX (board 2026-11-07).
    // `camera hdmi` verbs still re-init on demand and clear the latch.
    if super::hdmi_rx_rk3588::phy_dead() {
        return;
    }

    // The camera or detection drives the receiver (owner token, 2026-12-16):
    // no arming, no level tracking, no retry - each would run `init` under
    // their DMA. Re-baseline so their release is not taken for an edge.
    if super::hdmi_rx_rk3588::owner().is_some() {
        STABLE_LEVEL.store(0, Ordering::Relaxed);
        CAND_COUNT.store(0, Ordering::Relaxed);
        return;
    }

    // Source there since before boot (2026-12-18): the screen follows it
    // now. The boot preview was drawn in the old mode, so a switch is
    // followed by one more preview.
    if let Some(fmt) = arm_once() {
        if follow_screen(&fmt, uart) {
            attach(uart);
        }
    }

    // POWERPROVIDED follows the source's +5 V between inits (review
    // 2026-12-17), before the ratio copy below.
    track_5v();

    // 2026-12-17 (4K60): keep the PHY's TMDS clock ratio on the source's
    // SCDC value between inits, so a scrambled 4K60 source plugged in after
    // boot can make the lock bit rise (`hdmi_rx_rk3588::ratio_follow`).
    let _ = super::hdmi_rx_rk3588::ratio_follow();

    let level = rx().is_connected();
    let level_u8 = if level { 2u8 } else { 1u8 };
    let stable = STABLE_LEVEL.load(Ordering::Relaxed);
    if stable == 0 {
        // First sample after boot/enable: establish the baseline WITHOUT
        // firing. A source attached since before boot was already presented
        // by the boot path; `camera hdmi hotplug show` covers the
        // attached-but-not-presented case manually.
        STABLE_LEVEL.store(level_u8, Ordering::Relaxed);
        CAND_LEVEL.store(level_u8, Ordering::Relaxed);
        CAND_COUNT.store(0, Ordering::Relaxed);
        return;
    }
    if level_u8 == stable {
        CAND_COUNT.store(0, Ordering::Relaxed);
        // Locked steady-state (2026-12-18): the source changed its mode
        // without the lock dropping for two samples - read it again, so
        // the screen follows and the preview is the new picture.
        if stable == 2 && follow {
            if let Some((w, h)) = watch().feed(super::hdmi_rx_rk3588::live_size_word()) {
                uart.write_line(&alloc::format!(
                    "nexusai: hdmirx hotplug: the input changed to {w}x{h}"
                ));
                attach(uart);
            }
        }
        // Disconnected steady-state: slow full-init retry (see header).
        if stable == 1 {
            let lr = LAST_RETRY_TICK.load(Ordering::Relaxed);
            // 2027-01-01 (board: typing was slow): the retry stalls the
            // console for up to 3 s, so it waits for a pause in the typing
            // and comes less often the longer nothing is found.
            use super::hdmi_hpd_level::{input_quiet, rx_retry_period_s};
            let fails = RETRY_FAILS.load(Ordering::Relaxed);
            if now.wrapping_sub(lr) >= freq * rx_retry_period_s(fails)
                && input_quiet(now, crate::kernel::screensaver::last_activity_ticks(), freq)
            {
                LAST_RETRY_TICK.store(now, Ordering::Relaxed);
                RETRY_FAILS.store(fails.saturating_add(1), Ordering::Relaxed);
                if rx().init_quick().is_ok() {
                    RETRY_FAILS.store(0, Ordering::Relaxed);
                    // Lock appeared without the status bit tracking it:
                    // commit the edge here so the normal path re-arms.
                    STABLE_LEVEL.store(2, Ordering::Relaxed);
                    uart.write_line("nexusai: hdmirx hotplug: source found on retry");
                    attach(uart);
                }
            }
        }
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
    if n < DEBOUNCE_SAMPLES {
        return;
    }
    CAND_COUNT.store(0, Ordering::Relaxed);
    STABLE_LEVEL.store(level_u8, Ordering::Relaxed);
    RETRY_FAILS.store(0, Ordering::Relaxed);

    if level {
        uart.write_line("nexusai: hdmirx hotplug: source attached, capturing");
        attach(uart);
    } else {
        // Detach: nothing to stop — capture_frame is one-shot and leaves the
        // DMA disabled. The presented frame stays on screen (the compositor
        // owns what replaces it).
        uart.write_line("nexusai: hdmirx hotplug: source detached");
        LAST_RETRY_TICK.store(now, Ordering::Relaxed);
    }
}

/// Attach edge (or retry hit): re-init to read the live timing and reset the
/// datapath, capture one frame into the persistent buffer, present it.
/// Returns true when a frame landed on the panel.
fn attach(uart: &mut Uart) -> bool {
    if IN_ATTACH.swap(true, Ordering::AcqRel) {
        uart.write_line("hdmirx hotplug: attach already in progress");
        return false;
    }
    let ok = attach_inner(uart);
    IN_ATTACH.store(false, Ordering::Release);
    ok
}

fn attach_inner(uart: &mut Uart) -> bool {
    // Owner token (2026-12-16): never `init` under the camera's or
    // detection's DMA. A refusal, never a wait.
    if let Some(holder) = super::hdmi_rx_rk3588::owner() {
        uart.write("nexusai: hdmirx hotplug: receiver in use by ".as_bytes());
        uart.write_line(holder.name());
        return false;
    }
    let fmt = match rx().init() {
        Ok(f) => f,
        Err(_) => {
            uart.write_line("nexusai: hdmirx hotplug: init failed (no TMDS lock / insane timing)");
            return false;
        }
    };
    // The size this init locked to is the watch's baseline; the screen
    // follows before the preview is drawn (2026-12-18), also for an input
    // larger than the preview buffer.
    watch().rebase(super::hdmi_rx_rk3588::live_size_word());
    follow_screen(&fmt, uart);
    let (sw, sh) = (fmt.width as u32, fmt.height as u32);
    if sw < 2 || sh < 2 || sw as usize > video_source::CAP_W || sh as usize > video_source::CAP_H {
        // 2026-12-17: the EDID now offers 3840x2160 (4K60 by default), so a
        // source is expected to arrive larger than this one-frame preview's
        // 1920x1080 ARGB buffer; say so instead of a generic failure. The
        // camera path (`camera hdmi`) reads 4K.
        uart.write_line(&alloc::format!(
            "nexusai: hdmirx hotplug: input {sw}x{sh} larger than the preview cap {}x{} (camera hdmi reads it)",
            video_source::CAP_W,
            video_source::CAP_H
        ));
        return false;
    }

    let pa = CAP_PA.load(Ordering::Relaxed);
    let pa = if pa != 0 {
        pa as usize
    } else {
        let pages = (video_source::CAP_W * video_source::CAP_H * 4).div_ceil(4096);
        match crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages) {
            Some(p) => {
                CAP_PA.store(p as u64, Ordering::Relaxed);
                p
            }
            None => {
                uart.write_line("nexusai: hdmirx hotplug: capture buffer alloc failed");
                return false;
            }
        }
    };

    // Free-list pages (first attach) or a frame the RGA read: clean before
    // the DMA writes, so no dirty line evicted later lands on the capture
    // (2026-12-16). `convert_blit` cleans + invalidates before reading.
    let cap_len = (video_source::CAP_W * video_source::CAP_H * 4).div_ceil(4096) * 4096;
    crate::arch::aarch64::flush_data_cache_range(pa, pa + cap_len);
    rx().set_capture_buffer(pa, cap_len);
    if rx().capture_frame().is_err() {
        uart.write_line("nexusai: hdmirx hotplug: frame capture failed");
        return false;
    }
    if !video_source::blit_captured_frame(pa, rx().pitch(), sw, sh) {
        uart.write_line("nexusai: hdmirx hotplug: no active display / RGA declined");
        return false;
    }

    COMMITTED_W.store(sw, Ordering::Relaxed);
    COMMITTED_H.store(sh, Ordering::Relaxed);
    COMMITTED_PIX_KHZ.store(fmt.pix_clk_khz, Ordering::Relaxed);
    uart.write("nexusai: hdmirx hotplug: frame presented w=0x".as_bytes());
    uart.write_hex_u64(sw as u64);
    uart.write(" h=0x".as_bytes());
    uart.write_hex_u64(sh as u64);
    uart.write(" pixclk_khz=0x".as_bytes());
    uart.write_hex_u64(fmt.pix_clk_khz as u64);
    uart.write_line("");
    true
}

/// Manual single-frame present (`camera hdmi hotplug show`) — the RX-side
/// analogue of `vga reprobe`: runs the attach path unconditionally.
pub fn present_now(uart: &mut Uart) -> bool {
    if !rx().probe() {
        uart.write_line("hdmirx hotplug: receiver absent (full-RK3588 only)");
        return false;
    }
    if let Some(holder) = super::hdmi_rx_rk3588::owner() {
        uart.write("hdmirx hotplug: receiver in use by ".as_bytes());
        uart.write_line(holder.name());
        return false;
    }
    let _ = arm_once();
    attach(uart)
}

/// One console-readable status line for `camera hdmi hotplug status`.
pub fn write_status(uart: &mut Uart) {
    uart.write("camera hdmi hotplug: enabled=".as_bytes());
    uart.write(if enabled() { b"1" } else { b"0" });
    uart.write(" present=".as_bytes());
    uart.write(if rx().probe() { b"1" } else { b"0" });
    uart.write(" tmds=".as_bytes());
    uart.write(if ARMED.load(Ordering::Relaxed) && rx().is_connected() {
        b"locked"
    } else {
        b"unlocked"
    });
    let w = COMMITTED_W.load(Ordering::Relaxed);
    if w != 0 {
        uart.write(" last=".as_bytes());
        uart.write_hex_u64(w as u64);
        uart.write("x".as_bytes());
        uart.write_hex_u64(COMMITTED_H.load(Ordering::Relaxed) as u64);
        uart.write(" pixclk_khz=0x".as_bytes());
        uart.write_hex_u64(COMMITTED_PIX_KHZ.load(Ordering::Relaxed) as u64);
    }
    uart.write(" buf=".as_bytes());
    uart.write(if CAP_PA.load(Ordering::Relaxed) != 0 {
        b"alloc"
    } else {
        b"none"
    });
    uart.write_line("");
}

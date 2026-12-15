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
//! `RETRY_INIT_SECS`; a successful retry is treated as an attach.
//!
//! Scope: attach presents ONE frame (parity with boot). Live video is the
//! camera pipeline's job (`camera hdmi` / `camera stream`); continuously
//! blitting from the console tick would fight the compositor's present path.
//! Note this module keeps its own `HdmiRx` instance, separate from the
//! camera pipeline's (`camera.rs` static HDMI_RX): both run on the core-0
//! console context so they never execute concurrently, and `init()` is
//! idempotent, but a camera session opened on the HDMI backend and a hotplug
//! attach re-init serialise through the same hardware.
//!
//! Control: `camera hdmi hotplug [on|off|status|show]`. `show` is the manual
//! single-frame present (analogous to `vga reprobe` on the TX side).

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

use super::hdmi_rx_rk3588::{HdmiRx, HdmiRxPixelFormat};
use super::uart::Uart;
use super::video_source;

/// Poll rate divider: the console tick is unbounded, so throttle to ~5 Hz
/// (same as the TX poller). TMDS lock after HPD is a ~100 ms-scale event.
const POLL_HZ: u64 = 5;
/// Consecutive identical samples before a level change is believed
/// (same rationale as TX: cable insertion bounces).
const DEBOUNCE_SAMPLES: u8 = 2;
/// While disconnected, re-run the full `init()` this often as a fallback for
/// the case where the CMU lock bit does not track a late plug on silicon
/// (BOOT-UNVERIFIED path — see header). Each retry costs up to the driver's
/// ~300 ms TMDS-lock budget when nothing is attached.
const RETRY_INIT_SECS: u64 = 20;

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
/// Whether the one-shot arming init has run (PHY powered, EDID/HPD asserted).
static ARMED: AtomicBool = AtomicBool::new(false);

// Debounce state. 0 = unknown (no stable level yet), 1 = unplugged,
// 2 = plugged. Console-context only (core 0, behind the cli gates), atomics
// for future-proofing rather than real concurrency.
static STABLE_LEVEL: AtomicU8 = AtomicU8::new(0);
static CAND_LEVEL: AtomicU8 = AtomicU8::new(0);
static CAND_COUNT: AtomicU8 = AtomicU8::new(0);

/// Capture buffer physical address; 0 = not yet allocated. Allocated once on
/// the first successful attach and kept — the buffer is sized for the
/// video_source CAP (1920x1080 ARGB), and repeated alloc/free of 8 MiB of
/// contiguous frames per plug event would fragment the frame allocator.
static CAP_PA: AtomicU64 = AtomicU64::new(0);

/// Last presented input format (for `camera hdmi hotplug status`).
static COMMITTED_W: AtomicU32 = AtomicU32::new(0);
static COMMITTED_H: AtomicU32 = AtomicU32::new(0);
static COMMITTED_PIX_KHZ: AtomicU32 = AtomicU32::new(0);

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
/// to the source (EDID RAM persists afterwards — `sink_ready` skips the
/// re-program on later inits). Result deliberately ignored: with no source
/// attached this returns NotLocked after the driver's lock budget but leaves
/// the PHY hunting, which is exactly the state the lock-bit poll needs.
fn arm_once() {
    if ARMED.swap(true, Ordering::AcqRel) {
        return;
    }
    let _ = rx().init();
}

/// Throttled poller, called from `cli::poll()` on core 0. MMIO-only and cheap
/// between events (one CMU status read per 200 ms); the heavy init + capture
/// runs once per confirmed attach edge (plus the slow disconnected retry).
pub fn poll(uart: &mut Uart) {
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

    arm_once();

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
        // Disconnected steady-state: slow full-init retry (see header).
        if stable == 1 {
            let lr = LAST_RETRY_TICK.load(Ordering::Relaxed);
            if now.wrapping_sub(lr) >= freq * RETRY_INIT_SECS {
                LAST_RETRY_TICK.store(now, Ordering::Relaxed);
                if rx().init().is_ok() {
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
    let fmt = match rx().init() {
        Ok(f) => f,
        Err(_) => {
            uart.write_line("nexusai: hdmirx hotplug: init failed (no TMDS lock / insane timing)");
            return false;
        }
    };
    let (sw, sh) = (fmt.width as u32, fmt.height as u32);
    if sw < 2 || sh < 2 || sw as usize > video_source::CAP_W || sh as usize > video_source::CAP_H {
        uart.write_line("nexusai: hdmirx hotplug: input mode exceeds capture cap");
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

    rx().set_capture_buffer(pa);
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
    arm_once();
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

//! Interrupt-fed transmit for the ES8388 jack; a child of `audio_es8388`
//! (kept out of the host test crates, which mount the parent without the
//! GIC or the kernel's PCM ring).

// ---------------------------------------------------------------------------
// Live playback (2026-12-13, BOARD-UNVERIFIED): interrupt-fed transmit.
//
// `write_samples` is polled PIO: the caller must sit in the loop for as long
// as the audio lasts, so nothing else runs while the device speaks.  Here
// the main thread only queues samples in `LIVE_RING`; the codec I2S's
// transmit interrupt (FIFO at or below half) moves them into the 32-word
// FIFO.  The
// language model can then keep generating while earlier words are heard.
//
// Register facts, from mainline rockchip_i2s_tdm.h (no TRM excerpt in-repo):
//   INTCR: TXEIE = bit 0, TFT(x) = (x - 1) << 4 (TX FIFO threshold)
//   INTSR: TXEI = bit 0 (level, no clear bit)
// The OFFSETS used here (INTCR 0x10) are NOT mainline's (DMACR 0x10, INTCR
// 0x14, INTSR 0x18): see `i2s_reg::INTCR` - known, kept unchanged on
// 2026-12-16 so the 5B path stayed byte-identical; the interrupt is then
// never armed and live playback latches off to the polled path.
// Interrupt and base: the board table's codec I2S (2026-12-16) - 5B DTS
// i2s@fe480000 `interrupts = <GIC_SPI 0xb5 ...>` = 213 (as before), 5 Plus /
// 5 Ultra i2s@fe470000 GIC_SPI 180 = 212.
//
// Fail-safe: an interrupt that keeps firing without room in the FIFO is
// switched off after `LIVE_IDLE_LIMIT` empty calls and live playback is
// latched off for the boot; callers then use the polled path.
// ---------------------------------------------------------------------------

use super::*;
use crate::kernel::pcm_ring::PcmRing;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

const LIVE_IRQ_PRIORITY: u8 = 0x60;
const INTCR_TXEIE: u32 = 1 << 0;
const INTCR_TFT_HALF: u32 = (16 - 1) << 4;
/// 2^19 samples at 48 kHz mono = 10.9 s of queued speech (1 MiB of .bss).
const LIVE_RING_SAMPLES: usize = 1 << 19;
const LIVE_IDLE_LIMIT: u32 = 2000;

static LIVE_RING: PcmRing<LIVE_RING_SAMPLES> = PcmRing::new();
static LIVE_ACTIVE: AtomicBool = AtomicBool::new(false);
static LIVE_LATCHED_OFF: AtomicBool = AtomicBool::new(false);
static LIVE_IRQS: AtomicU32 = AtomicU32::new(0);
static LIVE_IDLE: AtomicU32 = AtomicU32::new(0);

fn live_reg_write(off: usize, val: u32) {
    // Safety: the board's codec I2S MMIO window (`i2s_base()`, 5B =
    // `memory::RK3588_I2S1_BASE` as before), 32-bit register.  Callers
    // never get here with `i2s_base() == 0` (`live_start` refuses first,
    // `live_stop` checks `live_mmio_ok`).
    unsafe { ((i2s_base() + off) as *mut u32).write_volatile(val) }
}
fn live_reg_read(off: usize) -> u32 {
    // Safety: as `live_reg_write`.
    unsafe { ((i2s_base() + off) as *const u32).read_volatile() }
}

/// May `live_stop` touch the controller?  I2S1 (5B, always-on PMU domain):
/// always, as before 2026-12-16.  I2S0 (`PD_AUDIO)`: only after a successful
/// `init` powered the domain and opened its clocks - `speech_turn` calls
/// `live_stop` before every capture, also before any audio init, and an
/// access to a powered-down domain can stall the bus.
fn live_mmio_ok() -> bool {
    match i2s_ctl(i2s_base()) {
        Some(I2sCtl::I2s1) => true,
        Some(I2sCtl::I2s0) => AUDIO.dev_ref().state() != AudioState::Uninitialised,
        None => false,
    }
}

/// Bring the jack up for interrupt-fed playback (48 kHz stereo 16-bit).
/// False when the audio path is off, init fails or live playback was
/// latched off earlier in this boot.
pub fn live_start() -> bool {
    let Some(irq) = I2S_IRQ_ID else {
        return false; // the board DT names no interrupt for the codec I2S
    };
    if !ENABLED || LIVE_LATCHED_OFF.load(Ordering::Acquire) {
        return false;
    }
    if LIVE_ACTIVE.load(Ordering::Acquire) {
        return true;
    }
    if !audio_init(48_000, 2, 16) {
        return false;
    }
    let _ = audio_set_volume(24); // ~-12 dB, as `JackSink`
    if !audio_play_start() {
        return false;
    }
    LIVE_RING.clear();
    LIVE_IDLE.store(0, Ordering::Release);
    live_reg_write(i2s_reg::INTCR, 0);
    crate::drivers::gic::enable_irq(irq, LIVE_IRQ_PRIORITY);
    LIVE_ACTIVE.store(true, Ordering::Release);
    true
}

/// Queue mono samples; returns how many were taken (0 = ring full, the
/// interrupt is draining it).
pub fn live_push(samples: &[i16]) -> usize {
    if !LIVE_ACTIVE.load(Ordering::Acquire) {
        return 0;
    }
    let n = LIVE_RING.push(samples);
    // Arm (or re-arm: the handler disarms on an empty ring) AFTER the push,
    // so a sample is never left queued with the interrupt off.
    live_reg_write(i2s_reg::INTCR, INTCR_TXEIE | INTCR_TFT_HALF);
    n
}

/// Samples still waiting to be heard.
pub fn live_queued() -> usize {
    LIVE_RING.len()
}

pub fn live_active() -> bool {
    LIVE_ACTIVE.load(Ordering::Acquire)
}

/// (interrupts taken, latched off) for the board check.
pub fn live_stats() -> (u32, bool) {
    (
        LIVE_IRQS.load(Ordering::Relaxed),
        LIVE_LATCHED_OFF.load(Ordering::Acquire),
    )
}

/// Mark live playback unusable for this boot (it never drained).
pub fn live_latch_off() {
    LIVE_LATCHED_OFF.store(true, Ordering::Release);
    live_stop();
}

/// Stop live playback and zero what was queued.  Call before the
/// microphone is opened (capture re-initialises the codec).
pub fn live_stop() {
    if live_mmio_ok() {
        live_reg_write(i2s_reg::INTCR, 0);
    }
    if let Some(irq) = I2S_IRQ_ID {
        crate::drivers::gic::disable_irq(irq);
    }
    if LIVE_ACTIVE.swap(false, Ordering::AcqRel) {
        let _ = audio_play_stop();
    }
    LIVE_RING.clear();
}

/// Codec I2S transmit interrupt: move queued samples into the FIFO.  Touches
/// only the ring, three I2S registers and atomics - no lock, no heap.
pub fn handle_tx_irq() {
    LIVE_IRQS.fetch_add(1, Ordering::Relaxed);
    let mut wrote = 0u32;
    loop {
        if live_reg_read(i2s_reg::TXFIFOLR) & 0x3F >= 31 {
            break;
        }
        match LIVE_RING.pop() {
            Some(s) => {
                live_reg_write(i2s_reg::TXDR, stereo_word(s, s));
                wrote += 1;
            }
            None => {
                // Nothing queued: disarm until the next `live_push`.
                live_reg_write(i2s_reg::INTCR, 0);
                break;
            }
        }
    }
    if wrote == 0 {
        if LIVE_IDLE.fetch_add(1, Ordering::Relaxed) >= LIVE_IDLE_LIMIT {
            live_reg_write(i2s_reg::INTCR, 0);
            if let Some(irq) = I2S_IRQ_ID {
                crate::drivers::gic::disable_irq(irq);
            }
            LIVE_LATCHED_OFF.store(true, Ordering::Release);
        }
    } else {
        LIVE_IDLE.store(0, Ordering::Relaxed);
    }
}

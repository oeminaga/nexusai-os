//! Weight-prefetch slot for streamed disk-blob LLM inference (phase D-2 of
//! the dwmmc-throughput work).
//!
//! Single-slot SPSC state machine: core 0 (the engine) posts the NEXT
//! window's read parameters after serving the current one; a spare
//! `llm_workers` core picks the request up from the idle branch of its
//! mailbox loop (`run_worker`) and performs the storage read while core 0
//! computes; core 0 then adopts the filled buffer with an O(1) `Vec` swap.
//! Core 0 only touches storage itself on a cold miss.
//!
//! ── State machine ───────────────────────────────────────────────────────
//!   IDLE ──`request()`──▶ REQUESTED ──`service_once()` CAS──▶ BUSY
//!   BUSY ──read ok──▶ READY ──`try_take()` match──▶ IDLE   (buffer swapped)
//!   BUSY ──read err─▶ ERROR ──`try_take()`───────▶ IDLE   (caller sync-reads)
//!   REQUESTED ──`try_take()` mismatch──▶ IDLE              (stale, cancelled)
//!
//! Publication order: request parameters are stored Relaxed BEFORE the
//! state moves to REQUESTED (Release); the worker's CAS to BUSY (Acquire)
//! makes them visible.  The worker writes the buffer (DMA + CPU) BEFORE
//! storing READY (Release); core 0's Acquire load of READY makes the bytes
//! visible.  Cache maintenance for the DMA itself is by-VA inside
//! `blk_dwmmc` (inner-shareable broadcast, so it holds across cores).
//!
//! ── Why board-only ──────────────────────────────────────────────────────
//! `blk_virtio` is explicitly single-threaded ("no concurrent access", see
//! `src/drivers/blk_virtio.rs`) — so the real implementation is compiled only
//! for `board-local-llm` builds, whose DWMMC backend serialises all
//! controller access behind a `spin::Mutex`.  Every other build gets no-op
//! stubs (`enabled() == false`), and the engine's cold-miss path is exactly
//! the old synchronous behaviour.

#![allow(dead_code)]

/// Prefetch counters surfaced in `llm status`.
#[derive(Copy, Clone, Default)]
pub struct PrefetchStats {
    /// Windows adopted directly from the prefetch buffer (no storage wait).
    pub hits: u64,
    /// Windows core 0 had to read synchronously (cold miss / stale slot).
    pub misses: u64,
    /// Windows adopted after waiting for an in-flight prefetch to finish.
    pub waits: u64,
    /// Total bytes fetched by the worker.
    pub prefetched_bytes: u64,
    /// Worker cores currently online (0 = prefetch inactive).
    pub workers: usize,
}

#[cfg(all(feature = "board-local-llm", feature = "llm-runtime"))]
mod imp {
    use core::sync::atomic::{AtomicU64, AtomicU8, AtomicUsize, Ordering};

    use alloc::vec::Vec;
    use spin::Mutex;

    use crate::drivers::blk_dwmmc as diskblk;

    pub const IDLE: u8 = 0;
    pub const REQUESTED: u8 = 1;
    pub const BUSY: u8 = 2;
    pub const READY: u8 = 3;
    pub const ERROR: u8 = 4;

    pub static STATE: AtomicU8 = AtomicU8::new(IDLE);
    /// Absolute device LBA of the requested window.
    pub static REQ_LBA: AtomicUsize = AtomicUsize::new(0);
    /// Sector-aligned byte length of the requested window.
    pub static REQ_LEN: AtomicUsize = AtomicUsize::new(0);
    /// The worker-filled window buffer, swapped out by `try_take`.
    pub static BUF: Mutex<Vec<u8>> = Mutex::new(Vec::new());

    pub static HITS: AtomicU64 = AtomicU64::new(0);
    pub static MISSES: AtomicU64 = AtomicU64::new(0);
    pub static WAITS: AtomicU64 = AtomicU64::new(0);
    pub static PREFETCHED_BYTES: AtomicU64 = AtomicU64::new(0);

    /// Bounded spin for "the window I need is already in flight" — sized
    /// like the DWMMC data-spin caps (iteration-counted, no timer).
    pub const WAIT_SPIN: u32 = 200_000_000;

    pub fn service_once() -> bool {
        if STATE
            .compare_exchange(REQUESTED, BUSY, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            return false;
        }
        let lba = REQ_LBA.load(Ordering::Relaxed);
        let read_len = REQ_LEN.load(Ordering::Relaxed);
        let ok = read_len > 0 && {
            let mut buf = BUF.lock();
            let need = read_len.saturating_sub(buf.len());
            let grown = need == 0 || buf.try_reserve_exact(need).is_ok();
            grown && {
                buf.resize(read_len, 0);
                diskblk::read_blocks(lba, &mut buf[..read_len]).is_ok()
            }
        };
        if ok {
            PREFETCHED_BYTES.fetch_add(read_len as u64, Ordering::Relaxed);
            STATE.store(READY, Ordering::Release);
        } else {
            STATE.store(ERROR, Ordering::Release);
        }
        // Wake core 0 if it is WFE-parked in the waits-for-in-flight path.
        crate::arch::aarch64::signal_event();
        true
    }
}

#[cfg(all(feature = "board-local-llm", feature = "llm-runtime"))]
pub use real::*;

#[cfg(all(feature = "board-local-llm", feature = "llm-runtime"))]
mod real {
    use core::sync::atomic::Ordering;

    use alloc::vec::Vec;

    use super::imp::*;
    use super::PrefetchStats;

    /// Prefetch is worth requesting only when a worker core is online to
    /// service it (single_core builds / pre-SMP boot: always false).
    pub fn enabled() -> bool {
        crate::kernel::llm_workers::worker_count() > 0
    }

    /// Post the next window (absolute device `lba`, sector-aligned
    /// `read_len` bytes) for a worker to fetch.  No-op when a request is
    /// already outstanding or no worker is online.
    pub fn request(lba: usize, read_len: usize) {
        if read_len == 0 || !enabled() {
            return;
        }
        if STATE.load(Ordering::Acquire) != IDLE {
            return;
        }
        REQ_LBA.store(lba, Ordering::Relaxed);
        REQ_LEN.store(read_len, Ordering::Relaxed);
        // Publish: params above become visible to the worker's Acquire CAS.
        if STATE
            .compare_exchange(IDLE, REQUESTED, Ordering::Release, Ordering::Relaxed)
            .is_ok()
        {
            crate::arch::aarch64::signal_event();
        }
    }

    /// Outcome of `try_take` — see the state machine in the module doc.
    #[derive(Copy, Clone, PartialEq, Eq)]
    pub enum TakeResult {
        /// `out` now holds the requested window (swapped, len >= read_len).
        Hit,
        /// The exact window is being fetched right now — waited for it.
        HitAfterWait,
        /// Nothing usable; caller performs the synchronous read.
        Miss,
    }

    /// Try to adopt the prefetched window `(lba, read_len)` into `out`.
    /// Single consumer: only the engine core calls this.
    pub fn try_take(lba: usize, read_len: usize, out: &mut Vec<u8>) -> TakeResult {
        let mut waited = false;
        let mut spins: u32 = 0;
        loop {
            let state = STATE.load(Ordering::Acquire);
            let matches = REQ_LBA.load(Ordering::Relaxed) == lba
                && REQ_LEN.load(Ordering::Relaxed) == read_len;
            match state {
                READY => {
                    if matches {
                        {
                            let mut buf = BUF.lock();
                            core::mem::swap(&mut *buf, out);
                        }
                        STATE.store(IDLE, Ordering::Release);
                        if waited {
                            WAITS.fetch_add(1, Ordering::Relaxed);
                        } else {
                            HITS.fetch_add(1, Ordering::Relaxed);
                        }
                        return if waited {
                            TakeResult::HitAfterWait
                        } else {
                            TakeResult::Hit
                        };
                    }
                    // Stale window: discard so the chain can restart.
                    STATE.store(IDLE, Ordering::Release);
                    MISSES.fetch_add(1, Ordering::Relaxed);
                    return TakeResult::Miss;
                }
                ERROR => {
                    STATE.store(IDLE, Ordering::Release);
                    MISSES.fetch_add(1, Ordering::Relaxed);
                    return TakeResult::Miss;
                }
                REQUESTED => {
                    if !matches {
                        // Not claimed yet — cancel the stale request.
                        let _ = STATE.compare_exchange(
                            REQUESTED,
                            IDLE,
                            Ordering::AcqRel,
                            Ordering::Relaxed,
                        );
                        MISSES.fetch_add(1, Ordering::Relaxed);
                        return TakeResult::Miss;
                    }
                    // The right window, not yet claimed: wait — a worker
                    // will pick it up (they SEV on completion).
                }
                BUSY => {
                    if !matches {
                        // Wrong window in flight; can't cancel a worker
                        // mid-read.  Sync-read ours; the stale result is
                        // discarded on the next try_take.
                        MISSES.fetch_add(1, Ordering::Relaxed);
                        return TakeResult::Miss;
                    }
                    // The exact read is in flight — waiting costs less
                    // than doubling the storage traffic.
                }
                _ => {
                    MISSES.fetch_add(1, Ordering::Relaxed);
                    return TakeResult::Miss;
                }
            }
            waited = true;
            spins += 1;
            if spins > WAIT_SPIN {
                // Watchdog: worker wedged?  Fall back to the sync read.
                MISSES.fetch_add(1, Ordering::Relaxed);
                return TakeResult::Miss;
            }
            core::hint::spin_loop();
        }
    }

    /// Worker-side hook — called from the idle branch of
    /// `llm_workers::run_worker`.  Returns true when a request was serviced.
    pub fn service_once() -> bool {
        super::imp::service_once()
    }

    pub fn stats() -> PrefetchStats {
        PrefetchStats {
            hits: HITS.load(Ordering::Relaxed),
            misses: MISSES.load(Ordering::Relaxed),
            waits: WAITS.load(Ordering::Relaxed),
            prefetched_bytes: PREFETCHED_BYTES.load(Ordering::Relaxed),
            workers: crate::kernel::llm_workers::worker_count(),
        }
    }
}

// ── No-op stubs for every other build ───────────────────────────────────
#[cfg(not(all(feature = "board-local-llm", feature = "llm-runtime")))]
mod stub {
    use alloc::vec::Vec;

    use super::PrefetchStats;

    #[derive(Copy, Clone, PartialEq, Eq)]
    pub enum TakeResult {
        Hit,
        HitAfterWait,
        Miss,
    }

    pub fn enabled() -> bool {
        false
    }
    pub fn request(_lba: usize, _read_len: usize) {}
    pub fn try_take(_lba: usize, _read_len: usize, _out: &mut Vec<u8>) -> TakeResult {
        TakeResult::Miss
    }
    pub fn service_once() -> bool {
        false
    }
    pub fn stats() -> PrefetchStats {
        PrefetchStats::default()
    }
}

#[cfg(not(all(feature = "board-local-llm", feature = "llm-runtime")))]
pub use stub::*;

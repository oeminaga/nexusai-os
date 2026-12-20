//! RK3588 memory-bus priority settings — MMIO side (2026-12-18, owner:
//! "read the qos registers and use them" so local decode keeps its rate
//! while the display, the blitter and the capture move memory too).
//!
//! Table, sources and rules are the pure leaf `noc_qos.rs`; read its file
//! head first: the TRM does not describe these words, so nothing here
//! chooses a value.  This file reads them, writes what the operator typed
//! (`qos set`), and holds the operator's per-master values for the length of
//! a local inference (`qos llm`), putting the old ones back afterwards.
//! With nothing typed, no register is ever written.
//!
//! BOARD-UNVERIFIED (never run on a 5B or a 5 Plus).  A master is touched
//! only while the PMU says its power domain is up; whether an up domain with
//! a gated bus clock still answers is not known - the first `qos status` on
//! a board is the test, and a stall there ends in the watchdog reset.

use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use spin::Mutex;

use crate::drivers::cru_rk3588;
use crate::drivers::noc_qos::{self, Scope, MASTERS, N, REG_PRIORITY, WORDS};

/// Bit 32 = a value is present, low half = the value.
const SET: u64 = 1 << 32;

const fn empty() -> [AtomicU64; N] {
    [const { AtomicU64::new(0) }; N]
}

/// Priority word per master as first read this boot (what the boot firmware
/// left) - `qos reset` goes back to it.
static BOOT: [AtomicU64; N] = empty();
/// The operator's value per master for the length of a local inference.
static WANTED: [AtomicU64; N] = empty();
static SCOPE: Mutex<Scope> = Mutex::new(Scope::new());
/// Inference starts that found the scope busy and changed nothing.
static SKIPPED: AtomicU32 = AtomicU32::new(0);

fn up(index: usize) -> bool {
    let (repair, pwr) = cru_rk3588::pmu_power_words();
    noc_qos::domain_up(MASTERS[index].domain, repair, pwr)
}

fn rd(index: usize, off: usize) -> u32 {
    // SAFETY: identity-mapped MMIO inside the TRM's INTERCONNECT range
    // (0xFDF3_0000, 896 KiB); the caller checked the domain is up.
    unsafe { ((MASTERS[index].base + off) as *const u32).read_volatile() }
}

/// The five words of one master, or `None` while its domain is off.
pub fn read(index: usize) -> Option<[u32; 5]> {
    if index >= N || !up(index) {
        return None;
    }
    let mut out = [0u32; 5];
    for (o, off) in out.iter_mut().zip(WORDS) {
        *o = rd(index, off);
    }
    let _ = BOOT[index].compare_exchange(
        0,
        SET | u64::from(out[0]),
        Ordering::AcqRel,
        Ordering::Acquire,
    );
    Some(out)
}

fn read_priority(index: usize) -> Option<u32> {
    read(index).map(|w| w[0])
}

/// Write one master's priority word; `true` when it reads back.
pub fn write_priority(index: usize, value: u32) -> bool {
    // The read also records the boot value before the first write.
    if read_priority(index).is_none() {
        return false;
    }
    // SAFETY: as `rd`; the domain was up a moment ago on this same core.
    unsafe { ((MASTERS[index].base + REG_PRIORITY) as *mut u32).write_volatile(value) };
    rd(index, REG_PRIORITY) == value
}

pub fn boot_value(index: usize) -> Option<u32> {
    let v = BOOT.get(index)?.load(Ordering::Acquire);
    (v & SET != 0).then_some(v as u32)
}

pub fn wanted(index: usize) -> Option<u32> {
    let v = WANTED.get(index)?.load(Ordering::Acquire);
    (v & SET != 0).then_some(v as u32)
}

pub fn set_wanted(index: usize, value: Option<u32>) {
    if let Some(a) = WANTED.get(index) {
        a.store(value.map_or(0, |v| SET | u64::from(v)), Ordering::Release);
    }
}

/// Forget the inference values and put back every priority word first seen
/// this boot.  Returns how many masters were written.
pub fn reset() -> usize {
    let mut n = 0;
    for i in 0..N {
        set_wanted(i, None);
        if let Some(v) = boot_value(i) {
            if read_priority(i).is_some_and(|cur| cur != v) && write_priority(i, v) {
                n += 1;
            }
        }
    }
    n
}

/// `(times a value was put in place for an inference, starts skipped)`.
pub fn counters() -> (u32, u32) {
    let applied = SCOPE.try_lock().map_or(0, |s| s.applied());
    (applied, SKIPPED.load(Ordering::Relaxed))
}

/// A local inference starts (`begin`) or ends.  Called next to the scanout
/// reclaim in `llm_engine`; with no `qos llm` value typed it reads and
/// writes nothing.
pub fn inference_scope(begin: bool) {
    let mut w = [None; N];
    let mut any = false;
    for (i, slot) in w.iter_mut().enumerate() {
        *slot = wanted(i);
        any |= slot.is_some();
    }
    // Never wait here: the console holds this lock only for a status line.
    let Some(mut s) = SCOPE.try_lock() else {
        if begin {
            SKIPPED.fetch_add(1, Ordering::Relaxed);
        }
        return;
    };
    if begin {
        if any {
            s.enter(&w, read_priority, write_priority);
        } else {
            s.enter(&w, |_| None, |_, _| false);
        }
    } else {
        s.leave(write_priority);
    }
}

/// `NPU_GRF_NPU_WQOS_CON` levels of the three cores, `None` while the NPU
/// domain is off.
pub fn npu_wqos() -> Option<[u8; 3]> {
    let (repair, pwr) = cru_rk3588::pmu_power_words();
    noc_qos::domain_up(noc_qos::Domain::NpuTop, repair, pwr)
        .then(|| noc_qos::wqos_levels(cru_rk3588::npu_wqos_read()))
}

/// Set one write-QoS level for all NPU cores; `true` when it reads back.
pub fn set_npu_wqos(level: u8) -> bool {
    let Some(word) = noc_qos::wqos_word(level) else {
        return false;
    };
    if npu_wqos().is_none() {
        return false;
    }
    cru_rk3588::npu_wqos_write(word);
    npu_wqos() == Some([level; 3])
}

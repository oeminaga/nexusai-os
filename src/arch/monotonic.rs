use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::kernel::memory;

type ReadCounterFn = fn() -> u64;
type CommitCounterFn = fn(value: u64) -> bool;

#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq)]
#[allow(dead_code)]
pub enum BackendKind {
    Simulated = 0,
    TpmProfile = 1,
    SecureElementProfile = 2,
    EfuseProfile = 3,
    Custom = 4,
}

static READ_FN_PTR: AtomicUsize = AtomicUsize::new(0);
static COMMIT_FN_PTR: AtomicUsize = AtomicUsize::new(0);
static SIMULATED_COUNTER: AtomicU64 = AtomicU64::new(0);
static SELECTED_BACKEND: AtomicUsize = AtomicUsize::new(BackendKind::Simulated as usize);

#[allow(dead_code)]
fn backend_from_usize(value: usize) -> BackendKind {
    match value {
        1 => BackendKind::TpmProfile,
        2 => BackendKind::SecureElementProfile,
        3 => BackendKind::EfuseProfile,
        4 => BackendKind::Custom,
        _ => BackendKind::Simulated,
    }
}

fn set_backend(kind: BackendKind) {
    SELECTED_BACKEND.store(kind as usize, Ordering::Release);
}

fn tpm_profile_available() -> bool {
    memory::ENABLE_TPM_MONOTONIC_BACKEND && memory::TPM_MONOTONIC_MMIO_BASE != 0
}

fn secure_element_profile_available() -> bool {
    memory::ENABLE_SECURE_ELEMENT_MONOTONIC_BACKEND
        && memory::SECURE_ELEMENT_MONOTONIC_MMIO_BASE != 0
}

fn efuse_profile_available() -> bool {
    memory::ENABLE_EFUSE_MONOTONIC_BACKEND && memory::EFUSE_MONOTONIC_MMIO_BASE != 0
}

// ── TPM 2.0 MMIO backend ──────────────────────────────────────────────────────
//
// Base address: memory::TPM_MONOTONIC_MMIO_BASE (0x0E00_0000)
// Offset 0x010 : NV index holding the 64-bit monotonic counter (read/write)
// Offset 0x000 : Commit trigger — write 0x01 to persist the new counter value

fn tpm_profile_read() -> u64 {
    // Safety: MMIO base is a valid device register address; volatile read is
    // required to prevent the compiler from eliding or reordering the access.
    unsafe {
        let ptr = (memory::TPM_MONOTONIC_MMIO_BASE + 0x010) as *const u64;
        ptr.read_volatile()
    }
}

fn tpm_profile_commit(value: u64) -> bool {
    let current = tpm_profile_read();
    if value <= current {
        return false;
    }
    // Safety: MMIO writes to TPM counter and commit-trigger registers.
    unsafe {
        let counter_ptr = (memory::TPM_MONOTONIC_MMIO_BASE + 0x010) as *mut u64;
        counter_ptr.write_volatile(value);
        // Write 0x01 to offset 0x000 to trigger a commit/persist operation.
        let trigger_ptr = memory::TPM_MONOTONIC_MMIO_BASE as *mut u8;
        trigger_ptr.write_volatile(0x01);
    }
    true
}

// ── Secure Element MMIO backend ───────────────────────────────────────────────
//
// Base address: memory::SECURE_ELEMENT_MONOTONIC_MMIO_BASE (0x0E10_0000)
// Offset 0x00 : SE_COUNTER_REG  — 64-bit hardware-incremented monotonic counter
// Offset 0x08 : SE_COUNTER_LOCK — write 1 to freeze (block increment); write 0 to allow increment

fn secure_element_profile_read() -> u64 {
    // Safety: MMIO volatile read of secure-element counter register.
    unsafe {
        let ptr = memory::SECURE_ELEMENT_MONOTONIC_MMIO_BASE as *const u64;
        ptr.read_volatile()
    }
}

fn secure_element_profile_commit(value: u64) -> bool {
    let current = secure_element_profile_read();
    if value <= current {
        return false;
    }
    // Safety: MMIO writes to secure-element counter and lock registers.
    unsafe {
        let counter_ptr = memory::SECURE_ELEMENT_MONOTONIC_MMIO_BASE as *mut u64;
        counter_ptr.write_volatile(value);
        // Write 1 to SE_COUNTER_LOCK (offset 0x08) to latch/freeze the new value.
        let lock_ptr = (memory::SECURE_ELEMENT_MONOTONIC_MMIO_BASE + 0x08) as *mut u64;
        lock_ptr.write_volatile(1);
    }
    true
}

// ── eFuse MMIO backend ────────────────────────────────────────────────────────
//
// Base address: memory::EFUSE_MONOTONIC_MMIO_BASE (0x0E20_0000)
// Offset 0x00 : EFUSE_COUNTER_ADDR — 32-bit counter (read-only in hardware sense;
//               can only increment, never arbitrary-write)
// Offset 0x04 : Increment trigger  — write 0x01 once per desired increment step
//
// Because eFuse counters are one-way (can only go up), commit() burns
// (value − current) additional pulses when value > current.

fn efuse_profile_read() -> u64 {
    // Safety: MMIO volatile read of eFuse counter register (32-bit, treated as u64).
    unsafe {
        let ptr = memory::EFUSE_MONOTONIC_MMIO_BASE as *const u32;
        u64::from(ptr.read_volatile())
    }
}

fn efuse_profile_commit(value: u64) -> bool {
    let current = efuse_profile_read();
    if value <= current {
        return false;
    }
    let steps = value - current;
    // Safety: MMIO volatile writes to the eFuse increment-trigger register.
    unsafe {
        let trigger_ptr = (memory::EFUSE_MONOTONIC_MMIO_BASE + 0x04) as *mut u32;
        for _ in 0..steps {
            trigger_ptr.write_volatile(0x01);
        }
    }
    true
}

fn simulated_read() -> u64 {
    SIMULATED_COUNTER.load(Ordering::Acquire)
}

fn simulated_commit(value: u64) -> bool {
    let mut current = SIMULATED_COUNTER.load(Ordering::Acquire);
    loop {
        if value <= current {
            return false;
        }
        match SIMULATED_COUNTER.compare_exchange(
            current,
            value,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => return true,
            Err(observed) => current = observed,
        }
    }
}

fn selected_read() -> ReadCounterFn {
    let ptr = READ_FN_PTR.load(Ordering::Acquire);
    if ptr == 0 {
        simulated_read
    } else {
        unsafe { core::mem::transmute::<usize, ReadCounterFn>(ptr) }
    }
}

fn selected_commit() -> CommitCounterFn {
    let ptr = COMMIT_FN_PTR.load(Ordering::Acquire);
    if ptr == 0 {
        simulated_commit
    } else {
        unsafe { core::mem::transmute::<usize, CommitCounterFn>(ptr) }
    }
}

#[allow(dead_code)]
pub fn register_backend(read: ReadCounterFn, commit: CommitCounterFn) {
    READ_FN_PTR.store(read as *const () as usize, Ordering::Release);
    COMMIT_FN_PTR.store(commit as *const () as usize, Ordering::Release);
    set_backend(BackendKind::Custom);
}

pub fn init_auto() -> BackendKind {
    if tpm_profile_available() {
        READ_FN_PTR.store(tpm_profile_read as *const () as usize, Ordering::Release);
        COMMIT_FN_PTR.store(tpm_profile_commit as *const () as usize, Ordering::Release);
        set_backend(BackendKind::TpmProfile);
        return BackendKind::TpmProfile;
    }

    if secure_element_profile_available() {
        READ_FN_PTR.store(
            secure_element_profile_read as *const () as usize,
            Ordering::Release,
        );
        COMMIT_FN_PTR.store(
            secure_element_profile_commit as *const () as usize,
            Ordering::Release,
        );
        set_backend(BackendKind::SecureElementProfile);
        return BackendKind::SecureElementProfile;
    }

    if efuse_profile_available() {
        READ_FN_PTR.store(efuse_profile_read as *const () as usize, Ordering::Release);
        COMMIT_FN_PTR.store(
            efuse_profile_commit as *const () as usize,
            Ordering::Release,
        );
        set_backend(BackendKind::EfuseProfile);
        return BackendKind::EfuseProfile;
    }

    READ_FN_PTR.store(0, Ordering::Release);
    COMMIT_FN_PTR.store(0, Ordering::Release);
    set_backend(BackendKind::Simulated);
    BackendKind::Simulated
}

#[allow(dead_code)]
pub fn backend() -> BackendKind {
    backend_from_usize(SELECTED_BACKEND.load(Ordering::Acquire))
}

pub fn load_counter() -> u64 {
    selected_read()()
}

pub fn commit_counter(value: u64) -> bool {
    selected_commit()(value)
}

pub fn ensure_at_least(min_value: u64) -> u64 {
    let current = load_counter();
    if current >= min_value {
        return current;
    }

    if commit_counter(min_value) {
        min_value
    } else {
        load_counter()
    }
}

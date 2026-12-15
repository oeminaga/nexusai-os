//! Native EL1 module mapping and resident/IRQ lifecycle.
//!
//! Native modules are fully privileged signed code, not a sandbox. One module
//! is live at a time and live replacement is refused. Every lifecycle call is
//! bounded by a fixed-address export table; no dynamic linker is involved.

use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use spin::Mutex;

use super::driver_module::DriverDesc;
use super::el1_module::{parse, El1Metadata, EL1_MODULE_ALIAS_BASE, EL1_MODULE_LOAD_BYTES};
use super::sandbox::capability::{self, Capability, CapabilitySet};
use super::sandbox::manifest;

#[repr(C)]
pub struct KernelApi {
    pub abi_version: u32,
    pub reserved: u32,
    pub log: unsafe extern "C" fn(*const u8, usize),
    pub irq_enable: unsafe extern "C" fn(u32, u8) -> i32,
    pub irq_disable: unsafe extern "C" fn(u32) -> i32,
    pub mmio_read32: unsafe extern "C" fn(usize) -> u32,
    pub mmio_write32: unsafe extern "C" fn(usize, u32),
    pub monotonic_ticks: unsafe extern "C" fn() -> u64,
}

type InitFn = unsafe extern "C" fn(*const KernelApi) -> i32;
type IrqFn = unsafe extern "C" fn(u32);
type PollFn = unsafe extern "C" fn();
type DeinitFn = unsafe extern "C" fn();

struct LoadedEl1 {
    desc: DriverDesc,
    allocation: usize,
    init: InitFn,
    irq: Option<IrqFn>,
    poll: Option<PollFn>,
    deinit: DeinitFn,
    irq_registered: bool,
}

static LOADED: Mutex<Option<LoadedEl1>> = Mutex::new(None);
static IRQ_CALLS: AtomicU32 = AtomicU32::new(0);
static IRQ_DELIVERED: AtomicU32 = AtomicU32::new(0);
static IRQ_BUSY: AtomicU32 = AtomicU32::new(0);
static IRQ_INACTIVE: AtomicU32 = AtomicU32::new(0);
static PENDING_IRQ: AtomicU32 = AtomicU32::new(u32::MAX);

unsafe extern "C" fn api_log(text: *const u8, len: usize) {
    if text.is_null() || len > 256 {
        return;
    }
    let bytes = unsafe { core::slice::from_raw_parts(text, len) };
    crate::drivers::uart::Uart::new().write(bytes);
}

unsafe extern "C" fn api_irq_enable(irq_id: u32, priority: u8) -> i32 {
    if irq_id >= 1020 {
        return -22;
    }
    crate::drivers::gic::enable_irq(irq_id, priority);
    0
}

unsafe extern "C" fn api_irq_disable(irq_id: u32) -> i32 {
    if irq_id == crate::drivers::timer::VIRTUAL_TIMER_IRQ_ID {
        return -1;
    }
    if irq_id >= 1020 {
        return -22;
    }
    crate::drivers::gic::disable_irq(irq_id);
    0
}

unsafe extern "C" fn api_mmio_read32(address: usize) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

unsafe extern "C" fn api_mmio_write32(address: usize, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

unsafe extern "C" fn api_monotonic_ticks() -> u64 {
    crate::arch::aarch64::counter_value()
}

static API: KernelApi = KernelApi {
    abi_version: 1,
    reserved: 0,
    log: api_log,
    irq_enable: api_irq_enable,
    irq_disable: api_irq_disable,
    mmio_read32: api_mmio_read32,
    mmio_write32: api_mmio_write32,
    monotonic_ticks: api_monotonic_ticks,
};

fn manifest_error(error: manifest::ManifestError) -> &'static str {
    match error {
        manifest::ManifestError::Malformed => "driver: malformed NSMF manifest",
        manifest::ManifestError::TrustAnchorMissing => {
            "driver: sandbox signing trust anchor is missing"
        }
        manifest::ManifestError::InvalidSignature => "driver: manifest signature is invalid",
        manifest::ManifestError::ReplayedVersion => "driver: manifest version is a replay/rollback",
        manifest::ManifestError::InvalidScriptId => "driver: manifest script id is invalid",
        manifest::ManifestError::RegistryFull => "driver: capability registry is full",
    }
}

fn verify_grant(
    desc: &DriverDesc,
    package: &[u8],
    manifest_bytes: &[u8],
) -> Result<(), &'static str> {
    if manifest_bytes.len() < 52 {
        return Err("driver: malformed NSMF manifest");
    }
    let script_id = u32::from_le_bytes([
        manifest_bytes[12],
        manifest_bytes[13],
        manifest_bytes[14],
        manifest_bytes[15],
    ]);
    if script_id != desc.script_id {
        return Err("driver: descriptor and manifest script ids differ");
    }
    if manifest_bytes[20..52] != super::crypto::sha256(package) {
        return Err("driver: package hash does not match its manifest");
    }
    let caps_bits = u32::from_le_bytes([
        manifest_bytes[16],
        manifest_bytes[17],
        manifest_bytes[18],
        manifest_bytes[19],
    ]);
    if !CapabilitySet::from_bits(caps_bits).contains(Capability::HwBus) {
        return Err("driver: signed grant must include hw-bus");
    }
    if capability::is_registered(desc.script_id) {
        return Err("driver: script id is already granted to an app");
    }
    manifest::install(manifest_bytes).map_err(manifest_error)?;
    capability::verify_source_hash(desc.script_id, package)
        .map_err(|_| "driver: package hash does not match its manifest")?;
    Ok(())
}

fn map_module(metadata: &El1Metadata, image: &[u8]) -> Result<(usize, usize), &'static str> {
    let pages = EL1_MODULE_LOAD_BYTES / super::memory::PAGE_SIZE_4K;
    let allocation_pages = pages * 2 - 1;
    let allocation = super::frame_allocator::PAGE_FRAMES
        .alloc_frames(allocation_pages)
        .ok_or("driver: not enough memory for native module")?;
    let physical_base = allocation.div_ceil(EL1_MODULE_LOAD_BYTES) * EL1_MODULE_LOAD_BYTES;
    if super::vm::map_region(
        EL1_MODULE_ALIAS_BASE,
        physical_base,
        EL1_MODULE_LOAD_BYTES,
        false,
    )
    .is_err()
    {
        unsafe { super::frame_allocator::PAGE_FRAMES.free_frames(allocation, allocation_pages) };
        return Err("driver: native kernel mapping failed");
    }
    for segment in &metadata.segments {
        let source = &image[segment.file_offset..segment.file_offset + segment.file_size];
        let destination = (physical_base + segment.vaddr - EL1_MODULE_ALIAS_BASE) as *mut u8;
        unsafe {
            // PT_LOAD mem_size includes zero-initialized BSS beyond file_size.
            // Frame pages are recycled, so copying only file bytes leaves stale
            // lifecycle flags (including irq_seen) from an earlier allocation.
            core::ptr::write_bytes(destination, 0, segment.mem_size);
            core::ptr::copy_nonoverlapping(source.as_ptr(), destination, segment.file_size);
        }
    }
    crate::arch::aarch64::clean_data_cache_range(
        physical_base,
        physical_base + EL1_MODULE_LOAD_BYTES,
    );
    unsafe {
        core::arch::asm!("ic iallu", "dsb ish", "isb", options(nomem, nostack));
    }
    Ok((allocation, physical_base))
}

fn unmap_module(allocation: usize) {
    let pages = EL1_MODULE_LOAD_BYTES / super::memory::PAGE_SIZE_4K;
    let _ = super::vm::unmap_region(EL1_MODULE_ALIAS_BASE);
    for page in (0..pages * 2 - 1).rev() {
        unsafe {
            super::frame_allocator::PAGE_FRAMES
                .free_frame(allocation + page * super::memory::PAGE_SIZE_4K)
        };
    }
}

pub fn install(
    desc: DriverDesc,
    package: &[u8],
    manifest_bytes: &[u8],
) -> Result<DriverDesc, &'static str> {
    if LOADED.lock().is_some() {
        return Err("driver: remove the current native module before installing another");
    }
    verify_grant(&desc, package, manifest_bytes)?;
    let result = install_mapped(desc.clone(), package);
    if result.is_err() {
        capability::revoke_script(desc.script_id);
    }
    result
}

fn install_mapped(desc: DriverDesc, package: &[u8]) -> Result<DriverDesc, &'static str> {
    let metadata = parse(package, desc.resident, desc.irq)?;
    let (allocation, _) = map_module(&metadata, package)?;
    let loaded = LoadedEl1 {
        init: unsafe { core::mem::transmute::<usize, InitFn>(metadata.init) },
        irq: metadata
            .irq
            .map(|entry| unsafe { core::mem::transmute::<usize, IrqFn>(entry) }),
        poll: metadata
            .poll
            .map(|entry| unsafe { core::mem::transmute::<usize, PollFn>(entry) }),
        deinit: unsafe { core::mem::transmute::<usize, DeinitFn>(metadata.deinit) },
        desc,
        allocation,
        irq_registered: false,
    };
    let status = unsafe { (loaded.init)(&API as *const KernelApi) };
    if status != 0 {
        unmap_module(loaded.allocation);
        return Err("driver: native module init failed");
    }
    let mut loaded = loaded;
    if loaded.desc.irq {
        let priority = if loaded.desc.address as u32 == crate::drivers::timer::VIRTUAL_TIMER_IRQ_ID
        {
            0x20
        } else {
            0x30
        };
        crate::drivers::gic::enable_irq(loaded.desc.address as u32, priority);
        loaded.irq_registered = true;
    }
    *LOADED.lock() = Some(loaded);
    let desc = LOADED.lock().as_ref().unwrap().desc.clone();
    Ok(desc)
}

pub fn list() -> Vec<DriverDesc> {
    LOADED
        .lock()
        .as_ref()
        .map(|loaded| alloc::vec![loaded.desc.clone()])
        .unwrap_or_default()
}

pub fn run(name: &str) -> Result<(super::process::Pid, i64), &'static str> {
    if LOADED
        .lock()
        .as_ref()
        .is_some_and(|loaded| loaded.desc.name == name)
    {
        return Ok((0, 0));
    }
    Err("driver: no such native module")
}

pub fn remove(name: &str) -> Result<(), &'static str> {
    if !LOADED
        .lock()
        .as_ref()
        .is_some_and(|loaded| loaded.desc.name == name)
    {
        return Err("driver: no such native module");
    }
    let saved = crate::arch::aarch64::save_and_disable_interrupts();
    let Some(loaded) = LOADED.lock().take() else {
        crate::arch::aarch64::restore_daif(saved);
        return Err("driver: native module is already unloaded");
    };
    PENDING_IRQ.store(u32::MAX, Ordering::Relaxed);
    if loaded.irq_registered {
        if loaded.desc.address as u32 == crate::drivers::timer::VIRTUAL_TIMER_IRQ_ID {
            crate::drivers::gic::enable_irq(loaded.desc.address as u32, 0x20);
        } else {
            crate::drivers::gic::disable_irq(loaded.desc.address as u32);
        }
    }
    unsafe { (loaded.deinit)() };
    unmap_module(loaded.allocation);
    capability::revoke_script(loaded.desc.script_id);
    crate::arch::aarch64::restore_daif(saved);
    Ok(())
}

pub fn poll() {
    let saved = crate::arch::aarch64::save_and_disable_interrupts();
    // Native code never runs in the hardware IRQ frame. Direct callbacks
    // corrupted long-running multi-block SFTP transfers under sustained
    // virtual-timer delivery (QEMU, 2026-12-03); the service pump provides a
    // bounded kernel-context callback with the interrupts masked.
    let pending = PENDING_IRQ.swap(u32::MAX, Ordering::AcqRel);
    if pending != u32::MAX {
        let entry = LOADED.lock().as_ref().and_then(|loaded| {
            if loaded.irq_registered && loaded.desc.address as u32 == pending {
                loaded.irq
            } else {
                None
            }
        });
        if let Some(entry) = entry {
            unsafe { entry(pending) };
            IRQ_DELIVERED.fetch_add(1, Ordering::Relaxed);
        } else {
            IRQ_INACTIVE.fetch_add(1, Ordering::Relaxed);
        }
    }
    let poll = LOADED.lock().as_ref().and_then(|loaded| loaded.poll);
    if let Some(poll) = poll {
        unsafe { poll() };
    }
    crate::arch::aarch64::restore_daif(saved);
}

pub struct IrqStatus {
    pub calls: u32,
    pub delivered: u32,
    pub busy: u32,
    pub inactive: u32,
}

pub fn irq_status() -> IrqStatus {
    IrqStatus {
        calls: IRQ_CALLS.load(Ordering::Relaxed),
        delivered: IRQ_DELIVERED.load(Ordering::Relaxed),
        busy: IRQ_BUSY.load(Ordering::Relaxed),
        inactive: IRQ_INACTIVE.load(Ordering::Relaxed),
    }
}

pub fn handle_irq(irq_id: u32) {
    if crate::arch::aarch64::get_core_id() != 0 {
        return;
    }
    IRQ_CALLS.fetch_add(1, Ordering::Relaxed);
    // Console list/run/install paths also inspect LOADED with IRQs enabled.
    // Spinning here when a timer IRQ interrupted one of those paths deadlocks
    // core 0; skipping this tick is safe because the periodic IRQ retriggers.
    let Some(loaded) = LOADED.try_lock() else {
        IRQ_BUSY.fetch_add(1, Ordering::Relaxed);
        return;
    };
    let registered = loaded.as_ref().is_some_and(|loaded| {
        loaded.irq_registered && loaded.desc.address as u32 == irq_id && loaded.irq.is_some()
    });
    drop(loaded);
    if registered {
        PENDING_IRQ.store(irq_id, Ordering::Release);
    } else {
        IRQ_INACTIVE.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
pub fn reset_for_tests() {
    let _ = LOADED.lock().take();
}

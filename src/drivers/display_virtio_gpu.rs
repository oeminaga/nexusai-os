use core::sync::atomic::{fence, AtomicUsize, Ordering};
extern crate alloc;

const VIRTIO_MMIO_START: usize = 0x0A00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_SLOTS: usize = 32;

const REG_MAGIC: usize = 0x000;
const REG_VERSION: usize = 0x004;
const REG_DEVICE_ID: usize = 0x008;
const REG_DEVICE_FEATURES: usize = 0x010;
const REG_DEVICE_FEATURES_SEL: usize = 0x014;
const REG_DRIVER_FEATURES: usize = 0x020;
const REG_DRIVER_FEATURES_SEL: usize = 0x024;
const REG_QUEUE_SEL: usize = 0x030;
const REG_QUEUE_NUM_MAX: usize = 0x034;
const REG_QUEUE_NUM: usize = 0x038;
const REG_QUEUE_READY: usize = 0x044;
const REG_QUEUE_NOTIFY: usize = 0x050;
const REG_STATUS: usize = 0x070;
const REG_QUEUE_DESC_LOW: usize = 0x080;
const REG_QUEUE_DESC_HIGH: usize = 0x084;
const REG_QUEUE_DRIVER_LOW: usize = 0x090;
const REG_QUEUE_DRIVER_HIGH: usize = 0x094;
const REG_QUEUE_DEVICE_LOW: usize = 0x0A0;
const REG_QUEUE_DEVICE_HIGH: usize = 0x0A4;
const REG_DEVICE_CFG_BASE: usize = 0x100;
const REG_GPU_CONFIG_NUM_CAPSETS: usize = 0x00C;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;

const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_GPU_DEVICE_ID: u32 = 16;
const VIRTIO_F_VERSION_1: u32 = 1 << 0;

const VIRTQ_DESC_F_NEXT: u16 = 1;
const VIRTQ_DESC_F_WRITE: u16 = 2;

const QUEUE_SIZE: usize = 8;
const QUEUE_INDEX_CONTROL: u32 = 0;

const VIRTIO_GPU_CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const VIRTIO_GPU_CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const VIRTIO_GPU_CMD_RESOURCE_UNREF: u32 = 0x0102;
const VIRTIO_GPU_CMD_SET_SCANOUT: u32 = 0x0103;
const VIRTIO_GPU_CMD_RESOURCE_FLUSH: u32 = 0x0104;
const VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const VIRTIO_GPU_CMD_GET_CAPSET_INFO: u32 = 0x0107;
const VIRTIO_GPU_CMD_RESOURCE_CREATE_3D: u32 = 0x0108;
const VIRTIO_GPU_CMD_TRANSFER_TO_HOST_3D: u32 = 0x0109;
const VIRTIO_GPU_CMD_TRANSFER_FROM_HOST_3D: u32 = 0x010A;
const VIRTIO_GPU_CMD_CTX_CREATE: u32 = 0x0200;
const VIRTIO_GPU_CMD_CTX_DESTROY: u32 = 0x0201;
const VIRTIO_GPU_CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
const VIRTIO_GPU_CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
const VIRTIO_GPU_CMD_SUBMIT_3D: u32 = 0x0207;

const VIRTIO_GPU_RESP_OK_NODATA: u32 = 0x1100;
const VIRTIO_GPU_RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const VIRTIO_GPU_RESP_OK_CAPSET_INFO: u32 = 0x1102;

const VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM: u32 = 2;
const VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM: u32 = 1;
const VIRTIO_GPU_FORMAT_R8G8B8A8_UNORM: u32 = 67;
const VIRTIO_GPU_F_VIRGL: u32 = 1 << 0;
const VIRTIO_GPU_F_CONTEXT_INIT: u32 = 1 << 4;
const VIRTIO_GPU_CAPSET_VIRGL: u32 = 1;
const VIRTIO_GPU_CAPSET_VIRGL2: u32 = 2;
pub const MAX_SCANOUTS: usize = 2;

/// `VirGL` pipe target types (matches `PIPE_TEXTURE`_* in Gallium/Mesa).
const PIPE_BUFFER: u32 = 0;
const PIPE_TEXTURE_2D: u32 = 2;

/// `VirGL` pipe bind flags.
const PIPE_BIND_RENDER_TARGET: u32 = 1 << 1;
const PIPE_BIND_SAMPLER_VIEW: u32 = 1 << 3;
const PIPE_BIND_DEPTH_STENCIL: u32 = 1 << 6;

#[repr(C)]
#[derive(Copy, Clone)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

#[repr(C)]
struct VirtqAvail {
    flags: u16,
    idx: u16,
    ring: [u16; QUEUE_SIZE],
    used_event: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

#[repr(C)]
struct VirtqUsed {
    flags: u16,
    idx: u16,
    ring: [VirtqUsedElem; QUEUE_SIZE],
    avail_event: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CtrlHdr {
    ctrl_type: u32,
    flags: u32,
    fence_id: u64,
    ctx_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct RespHdr {
    hdr: CtrlHdr,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct GpuRect {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct DisplayOne {
    rect: GpuRect,
    enabled: u32,
    flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct DisplayInfoResp {
    hdr: CtrlHdr,
    pmodes: [DisplayOne; 16],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ResourceCreate2d {
    hdr: CtrlHdr,
    resource_id: u32,
    format: u32,
    width: u32,
    height: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ResourceAttachBacking {
    hdr: CtrlHdr,
    resource_id: u32,
    nr_entries: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct MemEntry {
    addr: u64,
    length: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SetScanout {
    hdr: CtrlHdr,
    rect: GpuRect,
    scanout_id: u32,
    resource_id: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct TransferToHost2d {
    hdr: CtrlHdr,
    rect: GpuRect,
    offset: u64,
    resource_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ResourceFlush {
    hdr: CtrlHdr,
    rect: GpuRect,
    resource_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct ResourceUnref {
    hdr: CtrlHdr,
    resource_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct GetCapsetInfo {
    hdr: CtrlHdr,
    capset_index: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct RespCapsetInfo {
    hdr: CtrlHdr,
    capset_id: u32,
    capset_max_version: u32,
    capset_max_size: u32,
    padding: u32,
}

#[derive(Copy, Clone)]
struct ScanoutState {
    initialized: bool,
    width: u32,
    height: u32,
    fb_addr: usize,
    fb_len: usize,
}

impl ScanoutState {
    const fn new() -> Self {
        Self {
            initialized: false,
            width: 0,
            height: 0,
            fb_addr: 0,
            fb_len: 0,
        }
    }
}

#[derive(Copy, Clone)]
struct VirtioGpuState {
    base: usize,
    device_ready: bool,
    queue_size: u16,
    avail_idx: u16,
    used_idx: u16,
    queue_submits: u32,
    queue_completions: u32,
    queue_timeouts: u32,
    queue_last_desc_count: u16,
    scanouts: [ScanoutState; MAX_SCANOUTS],
    num_capsets: u32,
    virgl_capset_id: u32,
    virgl_capset_version: u32,
    virgl_capset_size: u32,
}

impl VirtioGpuState {
    const fn new() -> Self {
        Self {
            base: 0,
            device_ready: false,
            queue_size: 0,
            avail_idx: 0,
            used_idx: 0,
            queue_submits: 0,
            queue_completions: 0,
            queue_timeouts: 0,
            queue_last_desc_count: 0,
            scanouts: [ScanoutState::new(), ScanoutState::new()],
            num_capsets: 0,
            virgl_capset_id: 0,
            virgl_capset_version: 0,
            virgl_capset_size: 0,
        }
    }
}

const UNINITIALIZED_PTR: usize = usize::MAX;

static STATE_PTR: AtomicUsize = AtomicUsize::new(UNINITIALIZED_PTR);

fn read_state_ptr() -> *mut VirtioGpuState {
    let raw = STATE_PTR.load(Ordering::Relaxed);
    if raw == UNINITIALIZED_PTR {
        core::ptr::null_mut()
    } else {
        raw as *mut VirtioGpuState
    }
}

fn ensure_state_ptr() -> *mut VirtioGpuState {
    let ptr = read_state_ptr();
    if !ptr.is_null() {
        return ptr;
    }
    let boxed = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(VirtioGpuState::new()));
    STATE_PTR.store(boxed as usize, Ordering::Relaxed);
    boxed
}

fn read_state() -> VirtioGpuState {
    let ptr = read_state_ptr();
    if ptr.is_null() {
        VirtioGpuState::new()
    } else {
        // Safety: ptr is the heap-published VirtioGpuState (read_state_ptr null-checked above); volatile read of the live state.
        unsafe { core::ptr::read_volatile(ptr) }
    }
}

fn write_state(state: VirtioGpuState) {
    let ptr = ensure_state_ptr();
    // Safety: ptr is the heap-published VirtioGpuState (ensure_state_ptr); volatile write of the whole state.
    unsafe { core::ptr::write_volatile(ptr, state) }
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum InitStatus {
    Uninitialized,
    Disabled,
    NoDevice,
    MissingVersion1,
    QueueInitFailed,
    CreateResourceFailed,
    AttachBackingFailed,
    SetScanoutFailed,
    TransferFlushFailed,
    Ready,
}

const INIT_UNINITIALIZED: u32 = 0;
const INIT_DISABLED: u32 = 1;
const INIT_NO_DEVICE: u32 = 2;
const INIT_MISSING_VERSION1: u32 = 3;
const INIT_QUEUE_INIT_FAILED: u32 = 4;
const INIT_CREATE_RESOURCE_FAILED: u32 = 5;
const INIT_ATTACH_BACKING_FAILED: u32 = 6;
const INIT_SET_SCANOUT_FAILED: u32 = 7;
const INIT_TRANSFER_FLUSH_FAILED: u32 = 8;
const INIT_READY: u32 = 9;

static LAST_INIT_STATUS: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(INIT_UNINITIALIZED);
static LAST_3D_FEATURE_STATUS: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(THREE_D_STATUS_UNAVAILABLE);
static GUEST_3D_SUBMISSION_READY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static GUEST_3D_RESOURCE_PIPELINE_READY: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
// True only when init_device() actually negotiated VIRTIO_GPU_F_VIRGL back
// to the host.  The 3D probe functions check this to avoid issuing virgl
// commands (CTX_CREATE etc.) against a host that received driver_features=0.
static VIRGL_NEGOTIATED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum ThreeDFeatureStatus {
    Unavailable,
    Virgl,
    VirglContextInit,
}

const THREE_D_STATUS_UNAVAILABLE: u32 = 0;
const THREE_D_STATUS_VIRGL: u32 = 1;
const THREE_D_STATUS_VIRGL_CONTEXT_INIT: u32 = 2;

fn set_init_status(status: u32) {
    LAST_INIT_STATUS.store(status, Ordering::Relaxed);
}

fn set_3d_feature_status(status: u32) {
    LAST_3D_FEATURE_STATUS.store(status, Ordering::Relaxed);
}

pub fn last_init_status() -> InitStatus {
    match LAST_INIT_STATUS.load(Ordering::Relaxed) {
        INIT_DISABLED => InitStatus::Disabled,
        INIT_NO_DEVICE => InitStatus::NoDevice,
        INIT_MISSING_VERSION1 => InitStatus::MissingVersion1,
        INIT_QUEUE_INIT_FAILED => InitStatus::QueueInitFailed,
        INIT_CREATE_RESOURCE_FAILED => InitStatus::CreateResourceFailed,
        INIT_ATTACH_BACKING_FAILED => InitStatus::AttachBackingFailed,
        INIT_SET_SCANOUT_FAILED => InitStatus::SetScanoutFailed,
        INIT_TRANSFER_FLUSH_FAILED => InitStatus::TransferFlushFailed,
        INIT_READY => InitStatus::Ready,
        _ => InitStatus::Uninitialized,
    }
}

pub fn last_init_status_label() -> &'static str {
    match last_init_status() {
        InitStatus::Uninitialized => "uninitialized",
        InitStatus::Disabled => "disabled",
        InitStatus::NoDevice => "no-device",
        InitStatus::MissingVersion1 => "missing-version1",
        InitStatus::QueueInitFailed => "queue-init-failed",
        InitStatus::CreateResourceFailed => "create-resource-failed",
        InitStatus::AttachBackingFailed => "attach-backing-failed",
        InitStatus::SetScanoutFailed => "set-scanout-failed",
        InitStatus::TransferFlushFailed => "transfer-flush-failed",
        InitStatus::Ready => "ready",
    }
}

pub fn last_3d_feature_status() -> ThreeDFeatureStatus {
    match LAST_3D_FEATURE_STATUS.load(Ordering::Relaxed) {
        THREE_D_STATUS_VIRGL => ThreeDFeatureStatus::Virgl,
        THREE_D_STATUS_VIRGL_CONTEXT_INIT => ThreeDFeatureStatus::VirglContextInit,
        _ => ThreeDFeatureStatus::Unavailable,
    }
}

pub fn last_3d_feature_status_label() -> &'static str {
    match last_3d_feature_status() {
        ThreeDFeatureStatus::Unavailable => "unavailable",
        ThreeDFeatureStatus::Virgl => "virgl",
        ThreeDFeatureStatus::VirglContextInit => "virgl+context-init",
    }
}

pub fn driver_supports_3d_submission() -> bool {
    GUEST_3D_SUBMISSION_READY.load(Ordering::Relaxed)
}

fn set_guest_3d_submission_ready(ready: bool) {
    GUEST_3D_SUBMISSION_READY.store(ready, Ordering::Relaxed);
}

pub fn driver_supports_3d_resource_pipeline() -> bool {
    GUEST_3D_RESOURCE_PIPELINE_READY.load(Ordering::Relaxed)
}

fn set_guest_3d_resource_pipeline_ready(ready: bool) {
    GUEST_3D_RESOURCE_PIPELINE_READY.store(ready, Ordering::Relaxed);
}

pub fn is_virgl_negotiated() -> bool {
    VIRGL_NEGOTIATED.load(Ordering::Relaxed)
}

fn set_virgl_negotiated(val: bool) {
    VIRGL_NEGOTIATED.store(val, Ordering::Relaxed);
}

#[repr(align(16))]
struct AlignedDesc([VirtqDesc; QUEUE_SIZE]);

static DESC_PTR: AtomicUsize = AtomicUsize::new(UNINITIALIZED_PTR);
static AVAIL_PTR: AtomicUsize = AtomicUsize::new(UNINITIALIZED_PTR);
static USED_PTR: AtomicUsize = AtomicUsize::new(UNINITIALIZED_PTR);

fn read_desc_ptr() -> *mut AlignedDesc {
    let raw = DESC_PTR.load(Ordering::Relaxed);
    if raw == UNINITIALIZED_PTR || raw == 0 {
        core::ptr::null_mut()
    } else {
        raw as *mut AlignedDesc
    }
}

fn write_desc_ptr(ptr: *mut AlignedDesc) {
    DESC_PTR.store(ptr as usize, Ordering::Relaxed);
}

fn read_avail_ptr() -> *mut VirtqAvail {
    let raw = AVAIL_PTR.load(Ordering::Relaxed);
    if raw == UNINITIALIZED_PTR || raw == 0 {
        core::ptr::null_mut()
    } else {
        raw as *mut VirtqAvail
    }
}

fn write_avail_ptr(ptr: *mut VirtqAvail) {
    AVAIL_PTR.store(ptr as usize, Ordering::Relaxed);
}

fn read_used_ptr() -> *mut VirtqUsed {
    let raw = USED_PTR.load(Ordering::Relaxed);
    if raw == UNINITIALIZED_PTR || raw == 0 {
        core::ptr::null_mut()
    } else {
        raw as *mut VirtqUsed
    }
}

fn write_used_ptr(ptr: *mut VirtqUsed) {
    USED_PTR.store(ptr as usize, Ordering::Relaxed);
}

fn queue_ptrs() -> Option<(*mut AlignedDesc, *mut VirtqAvail, *mut VirtqUsed)> {
    let desc = read_desc_ptr();
    let avail = read_avail_ptr();
    let used = read_used_ptr();
    if desc.is_null() || avail.is_null() || used.is_null() {
        None
    } else {
        Some((desc, avail, used))
    }
}

/// Allocate GPU virtqueue structures from the heap to avoid ROM blob overlay.
fn alloc_gpu_queues() {
    use core::alloc::Layout;
    if queue_ptrs().is_some() {
        return;
    }

    // Safety: valid queue layouts by construction; null checks follow immediately below.
    let (desc, avail, used) = unsafe {
        (
            alloc::alloc::alloc_zeroed(Layout::new::<AlignedDesc>()).cast::<AlignedDesc>(),
            alloc::alloc::alloc_zeroed(Layout::new::<VirtqAvail>()).cast::<VirtqAvail>(),
            alloc::alloc::alloc_zeroed(Layout::new::<VirtqUsed>()).cast::<VirtqUsed>(),
        )
    };
    assert!(
        !desc.is_null() && !avail.is_null() && !used.is_null(),
        "virtio-gpu: DMA queue allocation failed"
    );

    write_desc_ptr(desc);
    write_avail_ptr(avail);
    write_used_ptr(used);
}

fn mmio_read(base: usize, offset: usize) -> u32 {
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    unsafe { ((base + offset) as *const u32).read_volatile() }
}

fn mmio_write(base: usize, offset: usize, value: u32) {
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    unsafe {
        ((base + offset) as *mut u32).write_volatile(value);
    }
}

static PCI_VIRTIO_DEVICE_PTR: AtomicUsize = AtomicUsize::new(UNINITIALIZED_PTR);

fn read_pci_device_ptr() -> *mut crate::drivers::pci::VirtioPciDevice {
    let raw = PCI_VIRTIO_DEVICE_PTR.load(Ordering::Relaxed);
    if raw == UNINITIALIZED_PTR || raw == 0 {
        core::ptr::null_mut()
    } else {
        raw as *mut crate::drivers::pci::VirtioPciDevice
    }
}

fn using_pci_mode() -> bool {
    !read_pci_device_ptr().is_null()
}

fn with_pci_device<R>(f: impl FnOnce(&crate::drivers::pci::VirtioPciDevice) -> R) -> Option<R> {
    let ptr = read_pci_device_ptr();
    if ptr.is_null() {
        None
    } else {
        // Safety: ptr is the live PCI device box (non-null checked above); shared read for the closure.
        unsafe { Some(f(&*ptr)) }
    }
}

fn write_pci_device(device: Option<crate::drivers::pci::VirtioPciDevice>) {
    let new_raw = device.map_or(0, |pci_dev| {
        alloc::boxed::Box::into_raw(alloc::boxed::Box::new(pci_dev)) as usize
    });
    let old_raw = PCI_VIRTIO_DEVICE_PTR.swap(new_raw, Ordering::Relaxed);
    if old_raw != UNINITIALIZED_PTR && old_raw != 0 {
        // Safety: old_raw is a live Box pointer published by a previous write (swap above guarantees single free).
        unsafe {
            drop(alloc::boxed::Box::from_raw(
                old_raw as *mut crate::drivers::pci::VirtioPciDevice,
            ));
        }
    }
}

// Unified register access that works for both MMIO and PCI
fn virtio_read_u32(mmio_base: usize, mmio_offset: usize, pci_offset: usize) -> u32 {
    if using_pci_mode() {
        if let Some(value) =
            with_pci_device(|pci_dev| pci_dev.read_common_u32(pci_offset).unwrap_or(0))
        {
            return value;
        }
    }
    mmio_read(mmio_base, mmio_offset)
}

fn virtio_write_u32(mmio_base: usize, mmio_offset: usize, pci_offset: usize, value: u32) {
    if using_pci_mode() {
        if let Some(result) = with_pci_device(|pci_dev| pci_dev.write_common_u32(pci_offset, value))
        {
            if result.is_none() {
                let mut uart = crate::drivers::uart::Uart::new();
                uart.write_line("nexusai: PANIC - write_common_u32 returned None!");
            }
            return;
        }
    }
    mmio_write(mmio_base, mmio_offset, value);
}

fn virtio_write_u16(mmio_base: usize, mmio_offset: usize, pci_offset: usize, value: u16) {
    if using_pci_mode()
        && with_pci_device(|pci_dev| {
            let _ = pci_dev.write_common_u16(pci_offset, value);
        })
        .is_some()
    {
        return;
    }
    mmio_write(mmio_base, mmio_offset, u32::from(value));
}

fn virtio_write_u64(
    mmio_base: usize,
    mmio_offset_lo: usize,
    mmio_offset_hi: usize,
    pci_offset: usize,
    value: u64,
) {
    if using_pci_mode()
        && with_pci_device(|pci_dev| {
            let _ = pci_dev.write_common_u64(pci_offset, value);
        })
        .is_some()
    {
        return;
    }
    mmio_write(mmio_base, mmio_offset_lo, value as u32);
    mmio_write(mmio_base, mmio_offset_hi, (value >> 32) as u32);
}

fn virtio_read_device_u32(mmio_base: usize, device_offset: usize) -> u32 {
    if using_pci_mode() {
        if let Some(device_base) =
            with_pci_device(super::pci::VirtioPciDevice::get_device_cfg_base).flatten()
        {
            // Safety: device_base is the virtio PCI device-cfg window (capability-derived); device_offset per virtio spec 4.1.4.
            unsafe {
                return core::ptr::read_volatile((device_base + device_offset) as *const u32);
            }
        }
        return 0;
    }
    mmio_read(mmio_base, REG_DEVICE_CFG_BASE + device_offset)
}

fn clear_3d_runtime_state() {
    let mut state = read_state();
    state.num_capsets = 0;
    state.virgl_capset_id = 0;
    state.virgl_capset_version = 0;
    state.virgl_capset_size = 0;
    write_state(state);
    set_guest_3d_submission_ready(false);
    set_guest_3d_resource_pipeline_ready(false);
}

fn probe_gpu_mmio_base() -> Option<usize> {
    // First try MMIO slots (for virtio-gpu-device)
    for index in 0..VIRTIO_MMIO_SLOTS {
        let base = VIRTIO_MMIO_START + index * VIRTIO_MMIO_STRIDE;
        let magic = mmio_read(base, REG_MAGIC);

        if magic == VIRTIO_MAGIC {
            let version = mmio_read(base, REG_VERSION);
            let device_id = mmio_read(base, REG_DEVICE_ID);

            if version == 2 && device_id == VIRTIO_GPU_DEVICE_ID {
                let mut uart = crate::drivers::uart::Uart::new();
                uart.write_line("nexusai: Found virtio-gpu MMIO device");
                write_pci_device(None);
                return Some(base);
            }
        }
    }

    // Try PCI scanning (for virtio-gpu-pci) - requires MMU to be enabled.
    // HVF-unsafe: PCI ECAM config accesses trap with ISV=0 and are
    // unrecoverable, so this fallback is compiled out under qemu-hvf, where the
    // virtio-mmio slot scan above is the only (and HVF-safe) discovery path.
    #[cfg(not(feature = "qemu-hvf"))]
    {
        let scan_result = crate::drivers::pci::scan_pci_bus();

        if let Some(pci_dev) = scan_result {
            if let Some(virtio_pci) = crate::drivers::pci::VirtioPciDevice::new(pci_dev) {
                virtio_pci.enable_device();
                if let Some(common_base) = virtio_pci.get_common_cfg_base() {
                    write_pci_device(Some(virtio_pci));
                    return Some(common_base);
                }
            }
        }
    }

    None
}

fn set_status(base: usize, status: u32) {
    use crate::drivers::pci::VIRTIO_PCI_COMMON_STATUS;
    virtio_write_u32(base, REG_STATUS, VIRTIO_PCI_COMMON_STATUS, status);
}

fn init_queue(base: usize) -> bool {
    use crate::drivers::pci::{
        VIRTIO_PCI_COMMON_Q_AVAILLO, VIRTIO_PCI_COMMON_Q_DESCLO, VIRTIO_PCI_COMMON_Q_ENABLE,
        VIRTIO_PCI_COMMON_Q_SELECT, VIRTIO_PCI_COMMON_Q_SIZE, VIRTIO_PCI_COMMON_Q_USEDLO,
    };

    virtio_write_u16(
        base,
        REG_QUEUE_SEL,
        VIRTIO_PCI_COMMON_Q_SELECT,
        QUEUE_INDEX_CONTROL as u16,
    );
    let queue_num_max = virtio_read_u32(base, REG_QUEUE_NUM_MAX, VIRTIO_PCI_COMMON_Q_SIZE) as usize;

    if queue_num_max < 2 {
        return false;
    }

    let queue_size = core::cmp::min(QUEUE_SIZE, queue_num_max) as u16;
    virtio_write_u16(base, REG_QUEUE_NUM, VIRTIO_PCI_COMMON_Q_SIZE, queue_size);

    let Some((desc, avail, used)) = queue_ptrs() else {
        return false;
    };

    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let desc_addr = unsafe { (&raw const (*desc).0).cast::<VirtqDesc>() as usize as u64 };
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let avail_addr = avail as usize as u64;
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let used_addr = used as usize as u64;

    virtio_write_u64(
        base,
        REG_QUEUE_DESC_LOW,
        REG_QUEUE_DESC_HIGH,
        VIRTIO_PCI_COMMON_Q_DESCLO,
        desc_addr,
    );
    virtio_write_u64(
        base,
        REG_QUEUE_DRIVER_LOW,
        REG_QUEUE_DRIVER_HIGH,
        VIRTIO_PCI_COMMON_Q_AVAILLO,
        avail_addr,
    );
    virtio_write_u64(
        base,
        REG_QUEUE_DEVICE_LOW,
        REG_QUEUE_DEVICE_HIGH,
        VIRTIO_PCI_COMMON_Q_USEDLO,
        used_addr,
    );

    virtio_write_u16(base, REG_QUEUE_READY, VIRTIO_PCI_COMMON_Q_ENABLE, 1);

    let mut state = read_state();
    state.queue_size = queue_size;
    write_state(state);

    true
}

fn queue_submit(base: usize, desc_count: usize) -> bool {
    if desc_count < 2 {
        return false;
    }

    let queue_size = read_state().queue_size as usize;
    if !(2..=QUEUE_SIZE).contains(&queue_size) {
        return false;
    }

    let Some((desc, avail, used)) = queue_ptrs() else {
        return false;
    };

    // Flush D-cache for descriptor table so device DMA sees our writes
    let desc_addr = desc as usize;
    let desc_size = core::mem::size_of::<AlignedDesc>();
    crate::arch::aarch64::flush_data_cache_range(desc_addr, desc_addr + desc_size);

    {
        let mut state = read_state();
        state.queue_submits = state.queue_submits.wrapping_add(1);
        state.queue_last_desc_count = desc_count as u16;
        write_state(state);
    }

    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        let mut state = read_state();
        core::ptr::write_volatile(
            &raw mut (*avail).ring[(state.avail_idx as usize) % queue_size],
            0,
        );
        fence(Ordering::SeqCst);
        state.avail_idx = state.avail_idx.wrapping_add(1);
        core::ptr::write_volatile(&raw mut (*avail).idx, state.avail_idx);
        write_state(state);
    }

    // Flush D-cache for avail ring so device DMA sees the updated index
    let avail_addr = avail as usize;
    let avail_size = core::mem::size_of::<VirtqAvail>();
    crate::arch::aarch64::flush_data_cache_range(avail_addr, avail_addr + avail_size);

    fence(Ordering::SeqCst);

    // Queue notification
    // Safety: MMIO address is valid for this virtio device BAR; single-threaded cooperative kernel prevents concurrent access.
    unsafe {
        if using_pci_mode() {
            if let Some(notify_base) =
                with_pci_device(super::pci::VirtioPciDevice::get_notify_base).flatten()
            {
                // VirtIO PCI spec §4.1.4.4: notify register is 16 bits wide.
                // A u32 write can corrupt adjacent MMIO state or trigger
                // undefined device behaviour.
                core::ptr::write_volatile(notify_base as *mut u16, QUEUE_INDEX_CONTROL as u16);
            } else {
                return false;
            }
        } else {
            mmio_write(base, REG_QUEUE_NOTIFY, QUEUE_INDEX_CONTROL);
        }
    }

    for _ in 0..10_000_000 {
        // Invalidate D-cache for the USED ring so we see DMA writes from
        // the device.  read_volatile prevents compiler reordering but does
        // NOT bypass the CPU data cache; without an explicit invalidation
        // we may read a stale cached copy of USED.idx indefinitely.
        let used_addr = used as usize;
        let used_size = core::mem::size_of::<VirtqUsed>();
        crate::arch::aarch64::flush_data_cache_range(used_addr, used_addr + used_size);

        // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
        let used_idx = unsafe { core::ptr::read_volatile(&raw const (*used).idx) };
        // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
        let done = used_idx != read_state().used_idx;
        if done {
            let mut state = read_state();
            state.used_idx = used_idx;
            state.queue_completions = state.queue_completions.wrapping_add(1);
            write_state(state);
            return true;
        }
        // Yield to other vCPUs so the busy-wait doesn't starve core 0
        crate::arch::aarch64::wait_for_event();
    }

    let mut state = read_state();
    state.queue_timeouts = state.queue_timeouts.wrapping_add(1);
    write_state(state);

    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line(&alloc::format!(
        "virtio-gpu: queue_submit timeout desc_count={} avail_idx={} used_idx={}",
        desc_count,
        read_state().avail_idx,
        read_state().used_idx,
    ));

    false
}

pub fn write_queue_diagnostics(uart: &mut crate::drivers::uart::Uart) {
    let state = read_state();
    let inflight = state.avail_idx.wrapping_sub(state.used_idx);
    uart.write_line(&alloc::format!(
        "virtio-gpu: ready={} qsize={} avail={} used={} inflight={} submits={} complete={} timeouts={} last_descs={}",
        state.device_ready,
        state.queue_size,
        state.avail_idx,
        state.used_idx,
        inflight,
        state.queue_submits,
        state.queue_completions,
        state.queue_timeouts,
        state.queue_last_desc_count,
    ));
}

fn ctrl_header(ctrl_type: u32) -> CtrlHdr {
    CtrlHdr {
        ctrl_type,
        flags: 0,
        fence_id: 0,
        ctx_id: 0,
        padding: 0,
    }
}

fn ctrl_header_with_ctx(ctrl_type: u32, ctx_id: u32) -> CtrlHdr {
    let mut hdr = ctrl_header(ctrl_type);
    hdr.ctx_id = ctx_id;
    hdr
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CtxCreate {
    hdr: CtrlHdr,
    nlen: u32,
    context_init: u32,
    debug_name: [u8; 64],
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CtxDestroy {
    hdr: CtrlHdr,
    ctx_id: u32,
    padding: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CtxResource {
    hdr: CtrlHdr,
    resource_id: u32,
    padding: u32,
}

fn send_two<TReq, TResp>(base: usize, req: &TReq, resp: &mut TResp) -> bool {
    let req_addr = core::ptr::from_ref(req) as usize as u64;
    let resp_addr = core::ptr::from_mut(resp) as usize as u64;

    let Some((desc, _, _)) = queue_ptrs() else {
        return false;
    };

    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        core::ptr::write_volatile(
            &raw mut (*desc).0[0],
            VirtqDesc {
                addr: req_addr,
                len: core::mem::size_of::<TReq>() as u32,
                flags: VIRTQ_DESC_F_NEXT,
                next: 1,
            },
        );
        core::ptr::write_volatile(
            &raw mut (*desc).0[1],
            VirtqDesc {
                addr: resp_addr,
                len: core::mem::size_of::<TResp>() as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
    }

    // Flush request buffer so device DMA sees our data
    crate::arch::aarch64::flush_data_cache_range(
        req_addr as usize,
        req_addr as usize + core::mem::size_of::<TReq>(),
    );

    let ok = queue_submit(base, 2);

    // Invalidate response buffer so CPU sees device DMA writes
    crate::arch::aarch64::flush_data_cache_range(
        resp_addr as usize,
        resp_addr as usize + core::mem::size_of::<TResp>(),
    );

    ok
}

fn send_three<TReq, TExtra, TResp>(
    base: usize,
    req: &TReq,
    extra: &TExtra,
    resp: &mut TResp,
) -> bool {
    let req_addr = core::ptr::from_ref(req) as usize as u64;
    let extra_addr = core::ptr::from_ref(extra) as usize as u64;
    let resp_addr = core::ptr::from_mut(resp) as usize as u64;

    let Some((desc, _, _)) = queue_ptrs() else {
        return false;
    };

    // Safety: pointer and length are derived from a valid allocation; length is bounded to the allocated region.
    unsafe {
        core::ptr::write_volatile(
            &raw mut (*desc).0[0],
            VirtqDesc {
                addr: req_addr,
                len: core::mem::size_of::<TReq>() as u32,
                flags: VIRTQ_DESC_F_NEXT,
                next: 1,
            },
        );
        core::ptr::write_volatile(
            &raw mut (*desc).0[1],
            VirtqDesc {
                addr: extra_addr,
                len: core::mem::size_of::<TExtra>() as u32,
                flags: VIRTQ_DESC_F_NEXT,
                next: 2,
            },
        );
        core::ptr::write_volatile(
            &raw mut (*desc).0[2],
            VirtqDesc {
                addr: resp_addr,
                len: core::mem::size_of::<TResp>() as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
    }

    // Flush request + extra buffers so device DMA sees our data
    crate::arch::aarch64::flush_data_cache_range(
        req_addr as usize,
        req_addr as usize + core::mem::size_of::<TReq>(),
    );
    crate::arch::aarch64::flush_data_cache_range(
        extra_addr as usize,
        extra_addr as usize + core::mem::size_of::<TExtra>(),
    );

    let ok = queue_submit(base, 3);

    // Invalidate response buffer so CPU sees device DMA writes
    crate::arch::aarch64::flush_data_cache_range(
        resp_addr as usize,
        resp_addr as usize + core::mem::size_of::<TResp>(),
    );

    ok
}

fn response_type_ok(resp_type: u32, expected: u32) -> bool {
    resp_type == expected
}

fn resource_id_for(scanout_id: usize) -> u32 {
    1 + scanout_id as u32
}

fn get_display_info(base: usize) -> Option<DisplayInfoResp> {
    let req = RespHdr {
        hdr: ctrl_header(VIRTIO_GPU_CMD_GET_DISPLAY_INFO),
    };
    let mut resp = DisplayInfoResp {
        hdr: ctrl_header(0),
        pmodes: [DisplayOne {
            rect: GpuRect {
                x: 0,
                y: 0,
                width: 0,
                height: 0,
            },
            enabled: 0,
            flags: 0,
        }; 16],
    };

    if !send_two(base, &req, &mut resp) {
        return None;
    }

    if !response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_DISPLAY_INFO) {
        return None;
    }

    Some(resp)
}

fn get_capset_info(base: usize, capset_index: u32) -> Option<RespCapsetInfo> {
    let req = GetCapsetInfo {
        hdr: ctrl_header(VIRTIO_GPU_CMD_GET_CAPSET_INFO),
        capset_index,
        padding: 0,
    };
    let mut resp = RespCapsetInfo {
        hdr: ctrl_header(0),
        capset_id: 0,
        capset_max_version: 0,
        capset_max_size: 0,
        padding: 0,
    };

    if !send_two(base, &req, &mut resp) {
        return None;
    }

    if !response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_CAPSET_INFO) {
        return None;
    }

    Some(resp)
}

fn query_3d_capsets(base: usize) {
    clear_3d_runtime_state();

    let num_capsets = virtio_read_device_u32(base, REG_GPU_CONFIG_NUM_CAPSETS);
    let mut state = read_state();
    state.num_capsets = num_capsets;
    write_state(state);

    for capset_index in 0..num_capsets {
        let Some(info) = get_capset_info(base, capset_index) else {
            continue;
        };
        if info.capset_id == VIRTIO_GPU_CAPSET_VIRGL || info.capset_id == VIRTIO_GPU_CAPSET_VIRGL2 {
            let mut state = read_state();
            state.virgl_capset_id = info.capset_id;
            state.virgl_capset_version = info.capset_max_version;
            state.virgl_capset_size = info.capset_max_size;
            write_state(state);
            break;
        }
    }
}

fn create_3d_context(base: usize, ctx_id: u32, name: &str) -> bool {
    let mut debug_name = [0u8; 64];
    let name_bytes = name.as_bytes();
    let copy_len = core::cmp::min(name_bytes.len(), debug_name.len());
    debug_name[..copy_len].copy_from_slice(&name_bytes[..copy_len]);

    let req = CtxCreate {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_CTX_CREATE, ctx_id),
        nlen: copy_len as u32,
        context_init: 0,
        debug_name,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

fn destroy_3d_context(base: usize, ctx_id: u32) -> bool {
    let req = CtxDestroy {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_CTX_DESTROY, ctx_id),
        ctx_id,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

fn attach_3d_resource_to_context(base: usize, ctx_id: u32, resource_id: u32) -> bool {
    let req = CtxResource {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_CTX_ATTACH_RESOURCE, ctx_id),
        resource_id,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

fn detach_3d_resource_from_context(base: usize, ctx_id: u32, resource_id: u32) -> bool {
    let req = CtxResource {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_CTX_DETACH_RESOURCE, ctx_id),
        resource_id,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

// ── VirGL 3D resource creation ──────────────────────────────────────────

/// `VIRTIO_GPU_CMD_RESOURCE_CREATE_3D` payload.
#[repr(C)]
#[derive(Copy, Clone)]
struct ResourceCreate3d {
    hdr: CtrlHdr,
    resource_id: u32,
    target: u32,
    format: u32,
    bind: u32,
    width: u32,
    height: u32,
    depth: u32,
    array_size: u32,
    last_level: u32,
    nr_samples: u32,
    flags: u32,
    padding: u32,
}

/// `VIRTIO_GPU_CMD_SUBMIT_3D` payload – variable-length command buffer follows.
#[repr(C)]
#[derive(Copy, Clone)]
struct Submit3dHdr {
    hdr: CtrlHdr,
    size: u32,
    padding: u32,
}

/// `VIRTIO_GPU_CMD_TRANSFER_TO_HOST_3D` / `TRANSFER_FROM_HOST_3D` payload.
#[repr(C)]
#[derive(Copy, Clone)]
struct TransferHost3d {
    hdr: CtrlHdr,
    box_x: u32,
    box_y: u32,
    box_z: u32,
    box_w: u32,
    box_h: u32,
    box_d: u32,
    offset: u64,
    resource_id: u32,
    level: u32,
    stride: u32,
    layer_stride: u32,
}

/// Create a 3D resource on the host GPU via `VirGL`.
pub fn create_resource_3d(
    resource_id: u32,
    target: u32,
    format: u32,
    bind: u32,
    width: u32,
    height: u32,
    depth: u32,
) -> bool {
    create_resource_3d_with_levels(resource_id, target, format, bind, width, height, depth, 0)
}

/// Create a 3D resource with an explicit mip level count (`last_level` is
/// zero-based: 0 = level 0 only).  Needed for mipmapped textures so the
/// host allocates storage for the whole chain (`gl_generate_mipmap` path).
#[allow(clippy::too_many_arguments)]
pub fn create_resource_3d_with_levels(
    resource_id: u32,
    target: u32,
    format: u32,
    bind: u32,
    width: u32,
    height: u32,
    depth: u32,
    last_level: u32,
) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    let req = ResourceCreate3d {
        hdr: ctrl_header(VIRTIO_GPU_CMD_RESOURCE_CREATE_3D),
        resource_id,
        target,
        format,
        bind,
        width,
        height,
        depth,
        array_size: 1,
        last_level,
        nr_samples: 0,
        flags: 0,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };
    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

/// Submit a VirGL/Gallium command buffer to the host GPU.
///
/// `ctx_id` is the guest render context.
/// `cmdbuf` must contain valid Gallium/TGSI bytecode that virglrenderer
/// on the host side will interpret and execute on the real GPU.
pub fn submit_3d(ctx_id: u32, cmdbuf: &[u8]) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready || cmdbuf.is_empty() {
        return false;
    }

    let hdr = Submit3dHdr {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_SUBMIT_3D, ctx_id),
        size: cmdbuf.len() as u32,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    // submit_3d uses a 3-descriptor chain: header → command buffer → response.
    let hdr_addr = &raw const hdr as usize as u64;
    let cmd_addr = cmdbuf.as_ptr() as usize as u64;
    let resp_addr = &raw mut resp as usize as u64;

    let Some((desc, _, _)) = queue_ptrs() else {
        return false;
    };

    // Safety: desc is the live queue descriptor table (queue_ptrs); per-field volatile writes per the DMA descriptor contract.
    unsafe {
        core::ptr::write_volatile(
            &raw mut (*desc).0[0],
            VirtqDesc {
                addr: hdr_addr,
                len: core::mem::size_of::<Submit3dHdr>() as u32,
                flags: VIRTQ_DESC_F_NEXT,
                next: 1,
            },
        );
        core::ptr::write_volatile(
            &raw mut (*desc).0[1],
            VirtqDesc {
                addr: cmd_addr,
                len: cmdbuf.len() as u32,
                flags: VIRTQ_DESC_F_NEXT,
                next: 2,
            },
        );
        core::ptr::write_volatile(
            &raw mut (*desc).0[2],
            VirtqDesc {
                addr: resp_addr,
                len: core::mem::size_of::<RespHdr>() as u32,
                flags: VIRTQ_DESC_F_WRITE,
                next: 0,
            },
        );
    }

    crate::arch::aarch64::flush_data_cache_range(
        hdr_addr as usize,
        hdr_addr as usize + core::mem::size_of::<Submit3dHdr>(),
    );
    crate::arch::aarch64::flush_data_cache_range(
        cmd_addr as usize,
        cmd_addr as usize + cmdbuf.len(),
    );

    let ok = queue_submit(base, 3);

    crate::arch::aarch64::flush_data_cache_range(
        resp_addr as usize,
        resp_addr as usize + core::mem::size_of::<RespHdr>(),
    );

    ok && response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

/// Transfer a 3D resource region to the host GPU.
///
/// `offset` is the byte offset into the resource's attached guest backing
/// where the region starts (rows are `stride` bytes apart).  Non-zero
/// offsets are used for uploading mip levels past level 0.
#[allow(clippy::too_many_arguments)]
pub fn transfer_to_host_3d(
    ctx_id: u32,
    resource_id: u32,
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    d: u32,
    level: u32,
    stride: u32,
    layer_stride: u32,
    offset: u64,
) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    let req = TransferHost3d {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_3D, ctx_id),
        box_x: x,
        box_y: y,
        box_z: z,
        box_w: w,
        box_h: h,
        box_d: d,
        offset,
        resource_id,
        level,
        stride,
        layer_stride,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };
    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

/// Transfer a 3D resource region from the host GPU into guest memory.
///
/// This is the readback counterpart of `transfer_to_host_3d` and backs
/// `glReadPixels`: the resource must have guest backing attached via
/// `attach_backing_3d`, and after this call returns the requested region is
/// readable at `backing + offset` with rows `stride` bytes apart.
#[allow(clippy::too_many_arguments)]
pub fn transfer_from_host_3d(
    ctx_id: u32,
    resource_id: u32,
    x: u32,
    y: u32,
    z: u32,
    w: u32,
    h: u32,
    d: u32,
    level: u32,
    stride: u32,
    layer_stride: u32,
    offset: u64,
) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    let req = TransferHost3d {
        hdr: ctrl_header_with_ctx(VIRTIO_GPU_CMD_TRANSFER_FROM_HOST_3D, ctx_id),
        box_x: x,
        box_y: y,
        box_z: z,
        box_w: w,
        box_h: h,
        box_d: d,
        offset,
        resource_id,
        level,
        stride,
        layer_stride,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };
    if !send_two(base, &req, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

/// Set scanout to display a 3D resource (color attachment from an FBO).
pub fn set_scanout_3d(scanout_id: usize, resource_id: u32, width: u32, height: u32) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    set_scanout(base, scanout_id, width, height, resource_id)
}

/// Flush a 3D resource to the display.
pub fn flush_3d_resource(resource_id: u32, width: u32, height: u32) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    let flush = ResourceFlush {
        hdr: ctrl_header(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
        rect: GpuRect {
            x: 0,
            y: 0,
            width,
            height,
        },
        resource_id,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };
    if !send_two(base, &flush, &mut resp) {
        return false;
    }
    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

/// Attach backing memory to a 3D resource (reuses the 2D `attach_backing` function).
pub fn attach_backing_3d(resource_id: u32, addr: usize, len: usize) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    attach_backing(base, resource_id, addr, len)
}

/// Public wrappers for context management used by the render3d hardware path.
pub fn create_virgl_context(ctx_id: u32, name: &str) -> bool {
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    create_3d_context(base, ctx_id, name)
}

pub fn destroy_virgl_context(ctx_id: u32) -> bool {
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    destroy_3d_context(base, ctx_id)
}

pub fn attach_resource_to_virgl_context(ctx_id: u32, resource_id: u32) -> bool {
    let state = read_state();
    let base = state.base;
    if base == 0 || !state.device_ready {
        return false;
    }
    attach_3d_resource_to_context(base, ctx_id, resource_id)
}

/// Convenience: pipe constants for callers.
pub const fn pipe_texture_2d() -> u32 {
    PIPE_TEXTURE_2D
}
pub const fn pipe_buffer() -> u32 {
    PIPE_BUFFER
}
pub const fn pipe_bind_render_target() -> u32 {
    PIPE_BIND_RENDER_TARGET
}
pub const fn pipe_bind_depth_stencil() -> u32 {
    PIPE_BIND_DEPTH_STENCIL
}
pub const fn format_b8g8r8a8_unorm() -> u32 {
    VIRTIO_GPU_FORMAT_B8G8R8A8_UNORM
}
pub const fn format_b8g8r8x8_unorm() -> u32 {
    VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM
}
pub const fn format_r8g8b8a8_unorm() -> u32 {
    VIRTIO_GPU_FORMAT_R8G8B8A8_UNORM
}

pub fn probe_3d_submission() -> bool {
    const TEST_CTX_ID: u32 = 0xC0DE_0001;

    if !cfg!(feature = "display-virtio-gpu") {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }

    let state = read_state();
    let base = state.base;
    let device_ready = state.device_ready;
    if !device_ready || base == 0 {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }

    if last_3d_feature_status() == ThreeDFeatureStatus::Unavailable || !is_virgl_negotiated() {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }

    if !create_3d_context(base, TEST_CTX_ID, "nexusai-virgl-probe") {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }

    let ok = destroy_3d_context(base, TEST_CTX_ID);
    set_guest_3d_submission_ready(ok);

    // virglrenderer (Metal/ANGLE) may not be fully initialised at device-init
    // time, so query_3d_capsets() at boot can return num_capsets=0.  Now that
    // at least one 3D round-trip has succeeded we know the renderer is ready;
    // re-query so capset_id/version/size are populated for callers.
    if ok && virgl_capset_id() == 0 {
        query_3d_capsets(base);
        // query_3d_capsets calls clear_3d_runtime_state which resets the
        // submission-ready flag — restore it since the probe just succeeded.
        set_guest_3d_submission_ready(true);
    }

    ok
}

pub fn probe_3d_resource_pipeline() -> bool {
    const TEST_CTX_ID: u32 = 0xC0DE_0101;

    const TEST_RESOURCE_ID: u32 = 0xC0DE_1001;

    if !cfg!(feature = "display-virtio-gpu") {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }

    let state = read_state();
    let base = state.base;
    let device_ready = state.device_ready;
    if !device_ready
        || base == 0
        || last_3d_feature_status() == ThreeDFeatureStatus::Unavailable
        || !is_virgl_negotiated()
    {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }

    if !create_3d_context(base, TEST_CTX_ID, "nexusai-virgl-resource-probe") {
        set_guest_3d_submission_ready(false);
        set_guest_3d_resource_pipeline_ready(false);
        return false;
    }
    set_guest_3d_submission_ready(true);

    let mut resource_ready = false;
    if create_resource(base, TEST_RESOURCE_ID, 64, 64) {
        let attached = attach_3d_resource_to_context(base, TEST_CTX_ID, TEST_RESOURCE_ID);
        if attached {
            resource_ready = detach_3d_resource_from_context(base, TEST_CTX_ID, TEST_RESOURCE_ID);
        }
        resource_unref(base, TEST_RESOURCE_ID);
    }

    let _ = destroy_3d_context(base, TEST_CTX_ID);
    set_guest_3d_resource_pipeline_ready(resource_ready);

    if resource_ready && virgl_capset_id() == 0 {
        query_3d_capsets(base);
        // query_3d_capsets calls clear_3d_runtime_state which resets both
        // ready flags — restore them since the probes just succeeded.
        set_guest_3d_submission_ready(true);
        set_guest_3d_resource_pipeline_ready(true);
    }

    resource_ready
}

fn create_resource(base: usize, resource_id: u32, width: u32, height: u32) -> bool {
    let req = ResourceCreate2d {
        hdr: ctrl_header(VIRTIO_GPU_CMD_RESOURCE_CREATE_2D),
        resource_id,
        format: VIRTIO_GPU_FORMAT_B8G8R8X8_UNORM,
        width,
        height,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &req, &mut resp) {
        return false;
    }

    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

fn attach_backing(base: usize, resource_id: u32, fb_addr: usize, fb_len: usize) -> bool {
    let req = ResourceAttachBacking {
        hdr: ctrl_header(VIRTIO_GPU_CMD_RESOURCE_ATTACH_BACKING),
        resource_id,
        nr_entries: 1,
    };
    let entry = MemEntry {
        addr: fb_addr as u64,
        length: fb_len as u32,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_three(base, &req, &entry, &mut resp) {
        return false;
    }

    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

fn set_scanout(base: usize, scanout_id: usize, width: u32, height: u32, resource_id: u32) -> bool {
    let req = SetScanout {
        hdr: ctrl_header(VIRTIO_GPU_CMD_SET_SCANOUT),
        rect: GpuRect {
            x: 0,
            y: 0,
            width,
            height,
        },
        scanout_id: scanout_id as u32,
        resource_id,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &req, &mut resp) {
        return false;
    }

    response_type_ok(resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA)
}

fn transfer_and_flush(base: usize, resource_id: u32, width: u32, height: u32) -> bool {
    transfer_rows_and_flush(base, resource_id, width, 0, height)
}

/// Transfer only rows `y_start .. y_start + row_count` of the resource to the
/// host and flush the corresponding rectangle.  For a packed BGRA resource of
/// width `width`, the byte offset into backing memory is `y_start * width * 4`.
/// The rect `{0, y_start, width, row_count}` transfers exactly the right rows
/// because each transfer scanline reads `width * bpp` bytes — matching the
/// resource stride.
fn transfer_rows_and_flush(
    base: usize,
    resource_id: u32,
    width: u32,
    y_start: u32,
    row_count: u32,
) -> bool {
    if row_count == 0 {
        return true;
    }
    let bpp: u64 = 4; // B8G8R8X8_UNORM
    let transfer = TransferToHost2d {
        hdr: ctrl_header(VIRTIO_GPU_CMD_TRANSFER_TO_HOST_2D),
        rect: GpuRect {
            x: 0,
            y: y_start,
            width,
            height: row_count,
        },
        offset: u64::from(y_start) * u64::from(width) * bpp,
        resource_id,
        padding: 0,
    };
    let mut transfer_resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &transfer, &mut transfer_resp) {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("virtio-gpu: transfer_rows_and_flush transfer send failed");
        return false;
    }
    if !response_type_ok(transfer_resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA) {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "virtio-gpu: transfer_rows_and_flush transfer resp=0x{:x}",
            transfer_resp.hdr.ctrl_type,
        ));
        return false;
    }

    let flush = ResourceFlush {
        hdr: ctrl_header(VIRTIO_GPU_CMD_RESOURCE_FLUSH),
        rect: GpuRect {
            x: 0,
            y: y_start,
            width,
            height: row_count,
        },
        resource_id,
        padding: 0,
    };
    let mut flush_resp = RespHdr {
        hdr: ctrl_header(0),
    };

    if !send_two(base, &flush, &mut flush_resp) {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("virtio-gpu: transfer_rows_and_flush flush send failed");
        return false;
    }
    if !response_type_ok(flush_resp.hdr.ctrl_type, VIRTIO_GPU_RESP_OK_NODATA) {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "virtio-gpu: transfer_rows_and_flush flush resp=0x{:x}",
            flush_resp.hdr.ctrl_type,
        ));
        return false;
    }

    true
}

fn resource_unref(base: usize, resource_id: u32) {
    let req = ResourceUnref {
        hdr: ctrl_header(VIRTIO_GPU_CMD_RESOURCE_UNREF),
        resource_id,
        padding: 0,
    };
    let mut resp = RespHdr {
        hdr: ctrl_header(0),
    };
    let _ = send_two(base, &req, &mut resp);
}

pub fn init_device() -> Option<usize> {
    use crate::drivers::pci::{
        VIRTIO_PCI_COMMON_DF, VIRTIO_PCI_COMMON_DFSELECT, VIRTIO_PCI_COMMON_GF,
        VIRTIO_PCI_COMMON_GFSELECT, VIRTIO_PCI_COMMON_STATUS,
    };

    if !cfg!(feature = "display-virtio-gpu") {
        set_init_status(INIT_DISABLED);
        set_3d_feature_status(THREE_D_STATUS_UNAVAILABLE);
        return None;
    }

    let state = read_state();
    if state.device_ready && state.base != 0 {
        return Some(state.base);
    }

    alloc_gpu_queues();

    let Some(base) = probe_gpu_mmio_base() else {
        set_init_status(INIT_NO_DEVICE);
        set_3d_feature_status(THREE_D_STATUS_UNAVAILABLE);
        return None;
    };

    set_status(base, 0);
    set_status(base, STATUS_ACKNOWLEDGE);
    set_status(base, STATUS_DRIVER);

    virtio_write_u32(base, REG_DEVICE_FEATURES_SEL, VIRTIO_PCI_COMMON_DFSELECT, 0);
    let features_lo = virtio_read_u32(base, REG_DEVICE_FEATURES, VIRTIO_PCI_COMMON_DF);
    virtio_write_u32(base, REG_DEVICE_FEATURES_SEL, VIRTIO_PCI_COMMON_DFSELECT, 1);
    let features_hi = virtio_read_u32(base, REG_DEVICE_FEATURES, VIRTIO_PCI_COMMON_DF);

    let three_d_status = if (features_lo & VIRTIO_GPU_F_CONTEXT_INIT) != 0 {
        THREE_D_STATUS_VIRGL_CONTEXT_INIT
    } else if (features_lo & VIRTIO_GPU_F_VIRGL) != 0 {
        THREE_D_STATUS_VIRGL
    } else {
        THREE_D_STATUS_UNAVAILABLE
    };
    set_3d_feature_status(three_d_status);

    // Negotiate virgl/context-init when the host advertises them so 3D probes
    // can execute real CTX_CREATE/SUBMIT_3D command paths.
    let mut driver_features_lo = 0u32;
    if (features_lo & VIRTIO_GPU_F_VIRGL) != 0 {
        driver_features_lo |= VIRTIO_GPU_F_VIRGL;
    }
    if (features_lo & VIRTIO_GPU_F_CONTEXT_INIT) != 0 {
        driver_features_lo |= VIRTIO_GPU_F_CONTEXT_INIT;
    }
    let mut driver_features_hi = 0u32;
    if (features_hi & VIRTIO_F_VERSION_1) != 0 {
        driver_features_hi |= VIRTIO_F_VERSION_1;
    } else {
        set_init_status(INIT_MISSING_VERSION1);
        return None;
    }

    virtio_write_u32(base, REG_DRIVER_FEATURES_SEL, VIRTIO_PCI_COMMON_GFSELECT, 0);
    virtio_write_u32(
        base,
        REG_DRIVER_FEATURES,
        VIRTIO_PCI_COMMON_GF,
        driver_features_lo,
    );
    virtio_write_u32(base, REG_DRIVER_FEATURES_SEL, VIRTIO_PCI_COMMON_GFSELECT, 1);
    virtio_write_u32(
        base,
        REG_DRIVER_FEATURES,
        VIRTIO_PCI_COMMON_GF,
        driver_features_hi,
    );

    set_status(
        base,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
    );
    let status = virtio_read_u32(base, REG_STATUS, VIRTIO_PCI_COMMON_STATUS);

    if (status & STATUS_FEATURES_OK) == 0 {
        set_init_status(INIT_MISSING_VERSION1);
        return None;
    }

    if !init_queue(base) {
        set_init_status(INIT_QUEUE_INIT_FAILED);
        return None;
    }

    // Move DRIVER_OK status set to BEFORE sending commands.
    set_status(
        base,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
    );

    let mut state = read_state();
    state.base = base;
    state.device_ready = true;
    if state.queue_size == 0 {
        state.queue_size = QUEUE_SIZE as u16;
    }
    if state.queue_size == 0 {
        state.queue_size = QUEUE_SIZE as u16;
    }
    if let Some((_, avail, used)) = queue_ptrs() {
        // Safety: avail/used are the live queue rings (queue_ptrs); single-threaded init reads of device-written idx.
        unsafe {
            state.avail_idx = (*avail).idx;
            state.used_idx = (*used).idx;
        }
    }
    write_state(state);

    let virgl_negotiated = (driver_features_lo & VIRTIO_GPU_F_VIRGL) != 0;
    set_virgl_negotiated(virgl_negotiated);
    if virgl_negotiated {
        query_3d_capsets(base);
        let submission_ok = probe_3d_submission();
        if submission_ok {
            let _ = probe_3d_resource_pipeline();
        }
    } else {
        clear_3d_runtime_state();
    }

    Some(base)
}

pub fn capset_count() -> u32 {
    read_state().num_capsets
}

pub fn virgl_capset_id() -> u32 {
    read_state().virgl_capset_id
}

pub fn virgl_capset_version() -> u32 {
    read_state().virgl_capset_version
}

pub fn virgl_capset_size() -> u32 {
    read_state().virgl_capset_size
}

pub fn get_resolution(base: usize) -> Option<(u32, u32)> {
    get_resolution_for_scanout(base, 0)
}

pub fn scanout_count(base: usize) -> usize {
    let Some(resp) = get_display_info(base) else {
        return 1;
    };
    let mut count = 0usize;
    for mode in resp.pmodes.iter().take(MAX_SCANOUTS) {
        if mode.enabled != 0 || (mode.rect.width != 0 && mode.rect.height != 0) {
            count += 1;
        }
    }
    core::cmp::max(count, 1)
}

pub fn get_resolution_for_scanout(base: usize, scanout_id: usize) -> Option<(u32, u32)> {
    let resp = get_display_info(base)?;
    let mode = *resp.pmodes.get(scanout_id)?;
    if mode.enabled == 0 && mode.rect.width == 0 && mode.rect.height == 0 {
        return None;
    }
    let width = if mode.rect.width == 0 {
        640
    } else {
        mode.rect.width
    };
    let height = if mode.rect.height == 0 {
        480
    } else {
        mode.rect.height
    };
    Some((width, height))
}

pub fn setup_scanout(
    base: usize,
    scanout_id: usize,
    width: usize,
    height: usize,
    fb_addr: usize,
    fb_len: usize,
) -> bool {
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line(&alloc::format!(
        "virtio-gpu: setup_scanout id={scanout_id} {width}x{height} fb=0x{fb_addr:x} len=0x{fb_len:x}"
    ));

    if scanout_id >= MAX_SCANOUTS {
        uart.write_line("virtio-gpu: setup_scanout FAIL: scanout_id too large");
        return false;
    }

    let target_w = width as u32;
    let target_h = height as u32;
    let resource_id = resource_id_for(scanout_id);

    // Re-setup (the compositor pixel store GREW and moved, or a mode change
    // re-creates the scanout): a resource with this id is still live on the
    // device, and RESOURCE_CREATE_2D on a live id fails — which previously
    // dropped the display to the software backend mid-session with every
    // counter still looking healthy (2026-11-22, found by the
    // test-gui-resolutions matrix at the 1920x1080→1920x1200 growth). Unref
    // first so the re-create starts clean. Transfers here are synchronous,
    // so no host DMA can still be reading the old backing.
    if read_state().scanouts[scanout_id].initialized {
        resource_unref(base, resource_id);
    }

    if !create_resource(base, resource_id, target_w, target_h) {
        uart.write_line("virtio-gpu: setup_scanout FAIL: create_resource");
        set_init_status(INIT_CREATE_RESOURCE_FAILED);
        return false;
    }
    if !attach_backing(base, resource_id, fb_addr, fb_len) {
        uart.write_line("virtio-gpu: setup_scanout FAIL: attach_backing");
        set_init_status(INIT_ATTACH_BACKING_FAILED);
        resource_unref(base, resource_id);
        return false;
    }
    if !set_scanout(base, scanout_id, target_w, target_h, resource_id) {
        uart.write_line("virtio-gpu: setup_scanout FAIL: set_scanout");
        set_init_status(INIT_SET_SCANOUT_FAILED);
        resource_unref(base, resource_id);
        return false;
    }
    if !transfer_and_flush(base, resource_id, target_w, target_h) {
        uart.write_line("virtio-gpu: setup_scanout FAIL: transfer_and_flush");
        set_init_status(INIT_TRANSFER_FLUSH_FAILED);
        resource_unref(base, resource_id);
        return false;
    }
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let mut state = read_state();
    state.base = base;
    state.device_ready = true;
    state.scanouts[scanout_id] = ScanoutState {
        initialized: true,
        width: target_w,
        height: target_h,
        fb_addr,
        fb_len,
    };
    if let Some((_, avail, used)) = queue_ptrs() {
        // Safety: avail/used are the live queue rings (queue_ptrs); single-threaded init reads of device-written idx.
        unsafe {
            state.avail_idx = (*avail).idx;
            state.used_idx = (*used).idx;
        }
    }
    write_state(state);

    set_init_status(INIT_READY);
    true
}

pub fn flush() -> bool {
    flush_scanout(0)
}

pub fn flush_scanout(scanout_id: usize) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("virtio-gpu: flush_scanout feature disabled");
        return false;
    }

    if scanout_id >= MAX_SCANOUTS {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("virtio-gpu: flush_scanout invalid scanout id");
        return false;
    }

    let state = read_state();
    let base = state.base;
    let scanout = state.scanouts[scanout_id];
    if !scanout.initialized {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "virtio-gpu: flush_scanout uninitialized scanout={scanout_id} base=0x{base:x}",
        ));
        return false;
    }

    // Ensure CPU writes to the framebuffer are visible to the device (DMA)
    if scanout.fb_addr != 0 && scanout.fb_len > 0 {
        crate::arch::aarch64::flush_data_cache_range(
            scanout.fb_addr,
            scanout.fb_addr + scanout.fb_len,
        );
    }

    transfer_and_flush(
        base,
        resource_id_for(scanout_id),
        scanout.width,
        scanout.height,
    )
}

/// Flush only the dirty rows `y_min..y_max` to the host display.
/// D-cache is flushed only for the specified row range (caller must ensure
/// the range was already flushed if `skip_cache` is true).
pub fn flush_scanout_rows(scanout_id: usize, y_min: u32, y_max: u32, skip_cache: bool) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("virtio-gpu: flush_scanout_rows feature disabled");
        return false;
    }
    if scanout_id >= MAX_SCANOUTS {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("virtio-gpu: flush_scanout_rows invalid scanout id");
        return false;
    }
    let state = read_state();
    let base = state.base;
    let scanout = state.scanouts[scanout_id];
    if !scanout.initialized {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "virtio-gpu: flush_scanout_rows uninitialized scanout={scanout_id} base=0x{base:x}",
        ));
        return false;
    }
    let y0 = y_min.min(scanout.height);
    let y1 = y_max.min(scanout.height);
    if y0 >= y1 {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "virtio-gpu: flush_scanout_rows empty range y_min={} y_max={} height={}",
            y_min,
            y_max,
            scanout.height,
        ));
        return false;
    }

    if !skip_cache && scanout.fb_addr != 0 {
        let bpp = 4usize;
        let start = scanout.fb_addr + (y0 as usize) * (scanout.width as usize) * bpp;
        let end = scanout.fb_addr + (y1 as usize) * (scanout.width as usize) * bpp;
        crate::arch::aarch64::flush_data_cache_range(start, end);
    }

    transfer_rows_and_flush(
        base,
        resource_id_for(scanout_id),
        scanout.width,
        y0,
        y1 - y0,
    )
}

/// Flush only the dirty rectangle (x, y, w, h) to the host display.
///
/// `VirtIO` GPU `TRANSFER_TO_HOST_2D` reads backing memory as packed rows of
/// `rect_width * bpp` bytes — it does NOT honour the resource stride.  So a
/// partial transfer with a sub-rect would read wrong pixels from our
/// full-stride framebuffer.  Instead we always upload the *full* resource
/// (offset=0, full width×height) and then tell the host to present only
/// the dirty sub-rect via `RESOURCE_FLUSH`.  This keeps the transfer
/// correct while reducing host-side display-compositing work for small
/// updates such as cursor movement.
pub fn flush_rect(rect_x: u32, rect_y: u32, rect_w: u32, rect_h: u32) -> bool {
    flush_rect_scanout(0, rect_x, rect_y, rect_w, rect_h)
}

pub fn flush_rect_scanout(
    scanout_id: usize,
    rect_x: u32,
    rect_y: u32,
    rect_w: u32,
    rect_h: u32,
) -> bool {
    if !cfg!(feature = "display-virtio-gpu") {
        return false;
    }

    if scanout_id >= MAX_SCANOUTS {
        return false;
    }

    let state = read_state();
    let base = state.base;
    let scanout = state.scanouts[scanout_id];
    if !scanout.initialized {
        return false;
    }

    // Clamp the presentation rect to framebuffer bounds.
    let x = rect_x.min(scanout.width);
    let y = rect_y.min(scanout.height);
    let w = rect_w.min(scanout.width.saturating_sub(x));
    let h = rect_h.min(scanout.height.saturating_sub(y));
    if w == 0 || h == 0 {
        return false;
    }

    // Flush only the dirty rows instead of the entire ~32 MB framebuffer.
    if scanout.fb_addr != 0 {
        let bpp = 4usize;
        let start = scanout.fb_addr + (y as usize) * (scanout.width as usize) * bpp;
        let end = scanout.fb_addr + ((y + h) as usize) * (scanout.width as usize) * bpp;
        crate::arch::aarch64::flush_data_cache_range(start, end);
    }

    // Transfer only the dirty rows to the host.
    // Our resource is packed (stride == width * bpp), so transferring a
    // horizontal span of the full resource width starting at row `y` reads
    // the correct backing memory.
    transfer_rows_and_flush(base, resource_id_for(scanout_id), scanout.width, y, h)
}

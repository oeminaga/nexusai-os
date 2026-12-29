use crate::kernel::memory;
use core::cell::UnsafeCell;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};

// ---------------------------------------------------------------------------
// AArch64 cache-maintenance helpers for DMA-coherent descriptor exchange
// ---------------------------------------------------------------------------
//
// `dc cvac` cleans (writes back) a cache line to the Point of Coherency so a
// device performing a coherent or non-coherent DMA read sees the most recent
// store from the CPU.  `dc ivac` invalidates a cache line so a subsequent CPU
// load sees the latest value written by the device.  `dsb sy` enforces
// completion of all preceding memory operations system-wide.
//
// Cache line size on AArch64 is implementation-defined (commonly 64 bytes for
// Cortex-A and Apple silicon).  We conservatively use 64-byte alignment for
// descriptor slots.
const CACHE_LINE_BYTES: usize = 64;

/// Clean (write-back) a virtual-address range to the Point of Coherency.
/// Use before handing a descriptor or input buffer to a device.
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn cache_clean_range(addr: usize, len: usize) {
    if len == 0 {
        return;
    }
    let start = addr & !(CACHE_LINE_BYTES - 1);
    let end = (addr + len + CACHE_LINE_BYTES - 1) & !(CACHE_LINE_BYTES - 1);
    let mut p = start;
    while p < end {
        // Safety: dc cvac on a cache line inside the caller's live buffer;
        // the range is line-aligned above (ARM ARM D5.10.2 — DC CVAC is a
        // cache maintenance op, no data read/execute side effects).
        unsafe {
            core::arch::asm!("dc cvac, {x}", x = in(reg) p, options(nostack, preserves_flags));
        }
        p += CACHE_LINE_BYTES;
    }
    // Safety: system barriers, no memory operands.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        core::arch::asm!("isb", options(nostack, preserves_flags));
    }
}

/// Invalidate a virtual-address range to the Point of Coherency.
/// Use after a device has finished writing into a buffer (output / completion).
#[cfg(target_arch = "aarch64")]
#[inline]
unsafe fn cache_invalidate_range(addr: usize, len: usize) {
    if len == 0 {
        return;
    }
    let start = addr & !(CACHE_LINE_BYTES - 1);
    let end = (addr + len + CACHE_LINE_BYTES - 1) & !(CACHE_LINE_BYTES - 1);
    let mut p = start;
    while p < end {
        // Safety: dc ivac on a cache line inside the caller's live buffer
        // (line-aligned above). Callers use this only after the device has
        // finished writing the buffer — discarding dirty CPU lines is the
        // intended semantics here (ARM ARM D5.10.2).
        unsafe {
            core::arch::asm!("dc ivac, {x}", x = in(reg) p, options(nostack, preserves_flags));
        }
        p += CACHE_LINE_BYTES;
    }
    // Safety: system barriers, no memory operands.
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        core::arch::asm!("isb", options(nostack, preserves_flags));
    }
}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
unsafe fn cache_clean_range(_addr: usize, _len: usize) {}

#[cfg(not(target_arch = "aarch64"))]
#[inline]
unsafe fn cache_invalidate_range(_addr: usize, _len: usize) {}

/// Translate a kernel VA to a 32-bit physical address suitable for the NPU's
/// descriptor / mailbox registers.
///
/// Uses `kernel::memory::virt_to_phys`, which is backed by `AT S1E1R` on the
/// real hardware path and by an identity mapping on host/test builds. Returns
/// `None` if translation faults or if the PA falls outside the window the NPU
/// mailbox accepts: below the BL31 carve-out floor or above the low 32-bit
/// physical address range (`kernel::memory::dma_pa_ok`).
#[inline]
fn kernel_va_to_pa_u32(va: usize) -> Option<u32> {
    let pa = crate::kernel::memory::virt_to_phys(va)?;
    if crate::kernel::memory::dma_pa_ok(pa as u64) {
        Some(pa as u32)
    } else {
        None
    }
}

/// Allocate a fresh job ID, skipping the reserved value 0 ("no in-flight").
#[inline]
fn alloc_job_id() -> u32 {
    loop {
        let id = NEXT_JOB_ID.fetch_add(1, Ordering::AcqRel);
        if id != 0 {
            return id;
        }
    }
}

pub enum NpuState {
    Unsupported,
    Ready,
    Busy,
    Fault,
}

// ---------------------------------------------------------------------------
// Tensor data types — INT4/INT8/INT16/FP16 hybrid precision support
// ---------------------------------------------------------------------------

/// Arithmetic precision supported by the 6-TOPS embedded NPU.
///
/// The NPU natively supports mixed-precision (hybrid) inference where weights,
/// activations, and outputs may each use a different data type.  INT4 doubles
/// effective throughput vs INT8 at the cost of reduced dynamic range; FP16
/// preserves floating-point semantics for layers that need it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum TensorDataType {
    /// 4-bit signed integer (–8 … 7).  Packed two values per byte.
    /// Highest throughput: 2× INT8 rate.  Best for weight-only quantisation.
    Int4 = 0,
    /// 8-bit signed integer (–128 … 127).  Standard quantised inference.
    Int8 = 1,
    /// 16-bit signed integer (–32768 … 32767).  Accumulator / bias precision.
    Int16 = 2,
    /// IEEE 754 half-precision float (1-5-10).  Used for layers requiring
    /// floating-point semantics (e.g. softmax, layer-norm).
    Fp16 = 3,
}

impl TensorDataType {
    /// Bytes per element (INT4 returns 0 — caller must handle nibble packing).
    pub const fn element_bytes(self) -> usize {
        match self {
            Self::Int4 => 0, // nibble-packed: 2 elements per byte
            Self::Int8 => 1,
            Self::Int16 | Self::Fp16 => 2,
        }
    }

    /// MMIO register encoding for this data type (4-bit field).
    pub const fn to_hw_code(self) -> u32 {
        self as u32
    }

    /// Decode a 4-bit hardware code back to a `TensorDataType`.
    pub const fn from_hw_code(code: u32) -> Option<Self> {
        match code & 0xF {
            0 => Some(Self::Int4),
            1 => Some(Self::Int8),
            2 => Some(Self::Int16),
            3 => Some(Self::Fp16),
            _ => None,
        }
    }
}

/// Per-inference precision configuration for hybrid INT4/INT8/INT16/FP16.
///
/// Each field independently selects the arithmetic type for its role:
///   - `input`  — data type of the input activation tensor
///   - `weight` — data type of the model weights / filters
///   - `output` — data type of the output activation tensor
///
/// The NPU hardware mixes precisions per-layer according to this config.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TensorPrecision {
    pub input: TensorDataType,
    pub weight: TensorDataType,
    pub output: TensorDataType,
}

impl TensorPrecision {
    /// Default: INT8 input × INT8 weights → INT8 output (most common).
    pub const DEFAULT: Self = Self {
        input: TensorDataType::Int8,
        weight: TensorDataType::Int8,
        output: TensorDataType::Int8,
    };

    /// INT4 weights with INT8 activations — best throughput/accuracy trade-off.
    pub const W4A8: Self = Self {
        input: TensorDataType::Int8,
        weight: TensorDataType::Int4,
        output: TensorDataType::Int8,
    };

    /// Full FP16 — highest accuracy, lowest throughput.
    pub const FP16_FULL: Self = Self {
        input: TensorDataType::Fp16,
        weight: TensorDataType::Fp16,
        output: TensorDataType::Fp16,
    };

    /// INT16 accumulation with INT8 inputs — reduces overflow in deep nets.
    pub const A8_ACC16: Self = Self {
        input: TensorDataType::Int8,
        weight: TensorDataType::Int8,
        output: TensorDataType::Int16,
    };

    /// Encode as a 12-bit MMIO register value.
    ///
    /// Layout: `[11:8] output | [7:4] weight | [3:0] input`
    pub const fn to_hw_reg(self) -> u32 {
        (self.output.to_hw_code() << 8) | (self.weight.to_hw_code() << 4) | self.input.to_hw_code()
    }

    /// Decode a 12-bit MMIO register value.
    pub const fn from_hw_reg(val: u32) -> Option<Self> {
        let Some(input) = TensorDataType::from_hw_code(val) else {
            return None;
        };
        let Some(weight) = TensorDataType::from_hw_code(val >> 4) else {
            return None;
        };
        let Some(output) = TensorDataType::from_hw_code(val >> 8) else {
            return None;
        };
        Some(Self {
            input,
            weight,
            output,
        })
    }
}

/// Bitmask of data types supported by a specific NPU backend.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PrecisionCaps(pub u8);

impl PrecisionCaps {
    pub const NONE: Self = Self(0);
    pub const INT4: Self = Self(1 << 0);
    pub const INT8: Self = Self(1 << 1);
    pub const INT16: Self = Self(1 << 2);
    pub const FP16: Self = Self(1 << 3);
    /// Full hybrid: INT4 + INT8 + INT16 + FP16.
    pub const ALL: Self = Self(0x0F);

    pub const fn supports(self, dtype: TensorDataType) -> bool {
        (self.0 >> (dtype as u8)) & 1 != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

pub struct InferenceRequest<'a> {
    pub model_id: &'a str,
    pub input: &'a [u8],
    /// Per-inference precision config.  Defaults to INT8×INT8→INT8.
    pub precision: TensorPrecision,
}

impl<'a> InferenceRequest<'a> {
    /// Convenience constructor with default INT8 precision.
    pub fn new(model_id: &'a str, input: &'a [u8]) -> Self {
        Self {
            model_id,
            input,
            precision: TensorPrecision::DEFAULT,
        }
    }

    /// Builder: set hybrid precision.
    pub fn with_precision(mut self, precision: TensorPrecision) -> Self {
        self.precision = precision;
        self
    }
}

pub struct InferenceResponse {
    pub job_id: u32,
    pub output_len: usize,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LlmOffloadMode {
    Unavailable,
    Emulated,
    Hardware,
}

impl LlmOffloadMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::Emulated => "emulated",
            Self::Hardware => "hardware",
        }
    }
}

pub const LLM_Q4_FP16_PRECISION: TensorPrecision = TensorPrecision {
    input: TensorDataType::Fp16,
    weight: TensorDataType::Int4,
    output: TensorDataType::Fp16,
};

const LLM_Q4_BLOCK_SIZE: usize = 32;
const LLM_Q4_BLOCK_PACKED_BYTES: usize = 16;
const LLM_Q4_BLOCK_BYTES: usize = LLM_Q4_BLOCK_PACKED_BYTES + 4;
const LLM_Q4_MATVEC_MAGIC: u32 = 0x4C4C_4D31;
const LLM_Q4_MATVEC_VERSION: u32 = 1;

pub struct LlmQ4MatVecRequest<'a> {
    pub pack: &'a [u8],
    pub tensor_offset: usize,
    pub row_bytes: usize,
    pub rows: usize,
    pub cols: usize,
    pub row_start: usize,
    pub row_count: usize,
    pub input_fp16: &'a [u16],
    pub output_fp16: &'a mut [u16],
    /// Pre-staged weights in DMA-coherent memory as `(pa, len_bytes)`.
    /// When `Some`, the RKNPU2 dispatcher patches this PA into the blob's
    /// weight slot instead of failing closed on the pre-plumbing sentinel —
    /// the Q4 hot-path win once mode-8 staging lands (weights stage once
    /// per tensor, not once per token).  CONTRACT (mirrors
    /// `LlmInt8MatVecRequest::weights_dma`): the PA must come from a
    /// `rknpu::mem::DmaBuffer` that (a) holds whatever weight layout the
    /// mode-8 blob expects — the layout contract is PER-BLOB and is fixed
    /// by the vendor capture (fp16×int4 mode-8 layout TBD, see
    /// docs/npu/int4-decode-reverse-engineering.md:197-222); this field
    /// transports PA+len only, (b) was `sync_to_device()`d after its last
    /// CPU write, and (c) outlives this call.  The PA covers the FULL
    /// staged tensor; tile requests (`row_start` > 0) keep it unchanged and
    /// the dispatcher advances it by `row_start * row_bytes` exactly like
    /// the INT8 chunked dispatch advances by `int8_chunk_offsets` (row
    /// slices are contiguous in the staged row-major layout).  `None`
    /// (every caller today) fails the RKNPU2 dispatch closed.
    pub weights_dma: Option<(u32, usize)>,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct LlmQ4MatVecDescriptor {
    magic: u32,
    version: u32,
    pack_ptr: u32,
    pack_len: u32,
    tensor_offset: u32,
    row_bytes: u32,
    rows: u32,
    cols: u32,
    row_start: u32,
    row_count: u32,
    output_ptr: u32,
    output_len: u32,
}

// ---------------------------------------------------------------------------
// DMA-coherent descriptor slot pool for the vendor-firmware mailbox path.
//
// Firmware reads the descriptor at the address we hand it in MAILBOX_ARG0
// asynchronously after the submitter returns from `run_llm_q4_matvec`.  If
// that descriptor lived on the submitter's stack, it would be freed before
// the firmware reads it — undefined behaviour and intermittent garbage.
//
// Each slot is 64-byte aligned (cache-line) and parked in BSS so its address
// is stable for the duration of the inference.  `state` is claimed atomically
// before writing into `desc`, and released by the IRQ / completion path or
// by the submit-side timeout.  Up to MAX_INFLIGHT_DESCRIPTORS jobs can be
// outstanding at once.
// ---------------------------------------------------------------------------

const MAX_INFLIGHT_DESCRIPTORS: usize = 8;

const SLOT_FREE: u8 = 0;
const SLOT_BUSY: u8 = 1;

#[repr(C, align(64))]
struct DescriptorSlot {
    desc: UnsafeCell<MaybeUninit<LlmQ4MatVecDescriptor>>,
    state: AtomicU8,
    job_id: AtomicU32,
}

// SAFETY: cross-core access is mediated by `state` (claim with cmpxchg, free
// only after the firmware has finished writing).
unsafe impl Sync for DescriptorSlot {}

impl DescriptorSlot {
    const fn new() -> Self {
        Self {
            desc: UnsafeCell::new(MaybeUninit::uninit()),
            state: AtomicU8::new(SLOT_FREE),
            job_id: AtomicU32::new(0),
        }
    }
}

static DESCRIPTOR_SLOTS: [DescriptorSlot; MAX_INFLIGHT_DESCRIPTORS] = [
    DescriptorSlot::new(),
    DescriptorSlot::new(),
    DescriptorSlot::new(),
    DescriptorSlot::new(),
    DescriptorSlot::new(),
    DescriptorSlot::new(),
    DescriptorSlot::new(),
    DescriptorSlot::new(),
];

/// Single-mailbox lock.  Only one in-flight inference may write to the
/// vendor mailbox argument registers at a time, otherwise two callers race
/// between the READY check and the CMD store.
static MAILBOX_BUSY: AtomicBool = AtomicBool::new(false);

/// Claim a descriptor slot, copy `desc` into it, perform a `dc cvac`-flush
/// and `dsb sy` so the firmware's (possibly non-coherent) DMA reads see the
/// new contents, and return the slot index plus its physical address.
fn descriptor_slot_acquire(desc: LlmQ4MatVecDescriptor, job_id: u32) -> Result<(usize, u32), ()> {
    for (idx, slot) in DESCRIPTOR_SLOTS.iter().enumerate() {
        if slot
            .state
            .compare_exchange(SLOT_FREE, SLOT_BUSY, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            // SAFETY: we hold exclusive ownership of the slot until we set
            // state back to SLOT_FREE.
            unsafe {
                (*slot.desc.get()).write(desc);
            }
            slot.job_id.store(job_id, Ordering::Release);

            let slot_va = slot.desc.get() as usize;
            let Some(slot_pa) = kernel_va_to_pa_u32(slot_va) else {
                slot.state.store(SLOT_FREE, Ordering::Release);
                return Err(());
            };
            // SAFETY: 1:1 EL1 mapping; descriptor has stable BSS storage.
            // Flush the slot bytes from the CPU caches to the Point of
            // Coherency before the firmware reads them.
            unsafe {
                cache_clean_range(slot_va, core::mem::size_of::<LlmQ4MatVecDescriptor>());
            }
            return Ok((idx, slot_pa));
        }
    }
    Err(())
}

/// Release the slot whose `job_id` matches.  Invalidates the slot's cache
/// lines first so any firmware-side writes (status flags inside the
/// descriptor) are visible to the CPU.  Idempotent: a no-op if no slot
/// matches (e.g. when a non-Q4 inference path that did not allocate a slot
/// completes via the regular IRQ).
fn descriptor_slot_release_for_job(job_id: u32) {
    if job_id == 0 {
        return;
    }
    for slot in &DESCRIPTOR_SLOTS {
        if slot.state.load(Ordering::Acquire) == SLOT_BUSY
            && slot.job_id.load(Ordering::Acquire) == job_id
        {
            let slot_va = slot.desc.get() as usize;
            // SAFETY: 1:1 EL1 mapping; descriptor has stable storage.
            unsafe {
                cache_invalidate_range(slot_va, core::mem::size_of::<LlmQ4MatVecDescriptor>());
            }
            slot.state.store(SLOT_FREE, Ordering::Release);
            return;
        }
    }
}

/// Release a slot by index (used on the submit-side timeout path where the
/// caller still has the slot index in hand).
fn descriptor_slot_release_by_index(idx: usize) {
    if let Some(slot) = DESCRIPTOR_SLOTS.get(idx) {
        let slot_va = slot.desc.get() as usize;
        // SAFETY: 1:1 EL1 mapping; descriptor has stable storage.
        unsafe {
            cache_invalidate_range(slot_va, core::mem::size_of::<LlmQ4MatVecDescriptor>());
        }
        slot.state.store(SLOT_FREE, Ordering::Release);
    }
}

// ── VTA instruction-buffer slot pool ────────────────────────────────────────
//
// VTA's instruction stream needs to live in DMA-coherent memory whose
// PA is handed to `VTA_FETCH_INSN_BAR`.  Unlike the Intel/AMD/Coral
// descriptor slot (a single struct), VTA needs a small variable-length
// byte buffer (≤ Q4_MATVEC_INSN_MAX × 16 = 128 bytes).  Same locking
// shape: cmpxchg the state, write the bytes, cache-clean, return the PA.

const MAX_INFLIGHT_VTA_INSN_BUFFERS: usize = 4;
const VTA_INSN_BUFFER_BYTES: usize = crate::drivers::vta_insn::Q4_MATVEC_INSN_MAX
    * core::mem::size_of::<crate::drivers::vta_insn::VtaInsn>();

#[repr(C, align(64))]
struct VtaInsnSlot {
    bytes: UnsafeCell<[u8; VTA_INSN_BUFFER_BYTES]>,
    state: AtomicU8,
    job_id: AtomicU32,
}

// SAFETY: cross-core access is mediated by `state` (claim with cmpxchg,
// free only after the device has retired its read of the buffer).
unsafe impl Sync for VtaInsnSlot {}

impl VtaInsnSlot {
    const fn new() -> Self {
        Self {
            bytes: UnsafeCell::new([0u8; VTA_INSN_BUFFER_BYTES]),
            state: AtomicU8::new(SLOT_FREE),
            job_id: AtomicU32::new(0),
        }
    }
}

static VTA_INSN_SLOTS: [VtaInsnSlot; MAX_INFLIGHT_VTA_INSN_BUFFERS] = [
    VtaInsnSlot::new(),
    VtaInsnSlot::new(),
    VtaInsnSlot::new(),
    VtaInsnSlot::new(),
];

/// Claim a VTA instruction-buffer slot, write the program into it,
/// cache-clean to `PoC`, and return (`slot_idx`, `physical_address`).
fn vta_insn_buffer_acquire(
    program: &[crate::drivers::vta_insn::VtaInsn],
    job_id: u32,
) -> Result<(usize, u32), ()> {
    let insn_size = core::mem::size_of::<crate::drivers::vta_insn::VtaInsn>();
    let payload_bytes = program.len().checked_mul(insn_size).ok_or(())?;
    if payload_bytes > VTA_INSN_BUFFER_BYTES {
        return Err(());
    }
    for (idx, slot) in VTA_INSN_SLOTS.iter().enumerate() {
        if slot
            .state
            .compare_exchange(SLOT_FREE, SLOT_BUSY, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            // SAFETY: we hold exclusive ownership of the slot bytes
            // until we set state back to SLOT_FREE.
            unsafe {
                let dst = (*slot.bytes.get()).as_mut_ptr();
                for (i, insn) in program.iter().enumerate() {
                    let bytes = insn.to_bytes();
                    core::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        dst.add(i * insn_size),
                        insn_size,
                    );
                }
            }
            slot.job_id.store(job_id, Ordering::Release);

            let slot_va = slot.bytes.get() as usize;
            let Some(slot_pa) = kernel_va_to_pa_u32(slot_va) else {
                slot.state.store(SLOT_FREE, Ordering::Release);
                return Err(());
            };
            // SAFETY: 1:1 EL1 mapping; buffer is in stable BSS.  Flush
            // the populated prefix to the Point of Coherency so the
            // VTA's bus reads observe the instruction stream.
            unsafe {
                cache_clean_range(slot_va, payload_bytes);
            }
            return Ok((idx, slot_pa));
        }
    }
    Err(())
}

/// Release a previously acquired VTA insn-buffer slot.
fn vta_insn_buffer_release(idx: usize) {
    if let Some(slot) = VTA_INSN_SLOTS.get(idx) {
        let slot_va = slot.bytes.get() as usize;
        // SAFETY: 1:1 EL1 mapping; buffer is in stable BSS.
        unsafe {
            cache_invalidate_range(slot_va, VTA_INSN_BUFFER_BYTES);
        }
        slot.state.store(SLOT_FREE, Ordering::Release);
    }
}

impl LlmQ4MatVecRequest<'_> {
    fn validate(&self) -> Result<(), ()> {
        if self.pack.is_empty()
            || self.row_bytes == 0
            || self.rows == 0
            || self.cols == 0
            || self.row_count == 0
            || self.input_fp16.len() < self.cols
            || self.output_fp16.len() < self.row_count
            || self.row_start > self.rows
            || self.row_start + self.row_count > self.rows
            || !self.row_bytes.is_multiple_of(LLM_Q4_BLOCK_BYTES)
        {
            return Err(());
        }

        // Enforce that `cols` exactly equals `blocks * LLM_Q4_BLOCK_SIZE`.
        // The scalar fallback iterates over packed nibble bytes assuming the
        // column axis matches the block grid; mismatched column counts
        // would otherwise silently drop or repeat columns relative to the
        // NEON path.
        let blocks = self.row_bytes / LLM_Q4_BLOCK_BYTES;
        if self.cols != blocks * LLM_Q4_BLOCK_SIZE {
            return Err(());
        }

        let bytes = self.rows.checked_mul(self.row_bytes).ok_or(())?;
        let end = self.tensor_offset.checked_add(bytes).ok_or(())?;
        if end > self.pack.len() {
            return Err(());
        }

        // Pre-staged weight PA contract (2026-10-06, plumbed ahead of the
        // vendor mode-8 capture): `Some` must name a non-empty buffer and
        // must NOT carry the 0xFFFF_FFFF sentinel the pre-plumbing dispatch
        // patched into the blob's weight slot — a sentinel-valued PA here
        // would mean a caller re-injected the fail-closed marker as a real
        // address.  The PA must also clear the BL31 carve-out floor
        // (dma_pa_ok; a PA under 0x20_0000 would DMA into TF-A, board
        // 2026-10-09).  `None` is accepted: the CPU/NEON paths never look at
        // the field and the RKNPU2 dispatcher fails closed on it before any
        // scratch is built.
        if let Some((pa, len)) = self.weights_dma {
            if len == 0 || pa == u32::MAX || !crate::kernel::memory::dma_pa_ok(u64::from(pa)) {
                return Err(());
            }
        }
        Ok(())
    }

    fn descriptor(&mut self) -> Result<LlmQ4MatVecDescriptor, ()> {
        self.validate()?;

        let pack_ptr = self.pack.as_ptr() as usize;
        let output_ptr = self.output_fp16.as_mut_ptr() as usize;
        if pack_ptr > u32::MAX as usize
            || self.pack.len() > u32::MAX as usize
            || self.tensor_offset > u32::MAX as usize
            || self.row_bytes > u32::MAX as usize
            || self.rows > u32::MAX as usize
            || self.cols > u32::MAX as usize
            || self.row_start > u32::MAX as usize
            || self.row_count > u32::MAX as usize
            || output_ptr > u32::MAX as usize
            || self.output_fp16.len().saturating_mul(2) > u32::MAX as usize
        {
            return Err(());
        }

        Ok(LlmQ4MatVecDescriptor {
            magic: LLM_Q4_MATVEC_MAGIC,
            version: LLM_Q4_MATVEC_VERSION,
            pack_ptr: pack_ptr as u32,
            pack_len: self.pack.len() as u32,
            tensor_offset: self.tensor_offset as u32,
            row_bytes: self.row_bytes as u32,
            rows: self.rows as u32,
            cols: self.cols as u32,
            row_start: self.row_start as u32,
            row_count: self.row_count as u32,
            output_ptr: output_ptr as u32,
            output_len: (self.row_count * 2) as u32,
        })
    }
}

pub fn f32_to_fp16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 0xFF {
        return if mant == 0 {
            sign | 0x7C00
        } else {
            sign | 0x7E00
        };
    }

    let mut exp16 = exp - 127 + 15;
    if exp16 >= 0x1F {
        return sign | 0x7C00;
    }

    if exp16 <= 0 {
        if exp16 < -10 {
            return sign;
        }
        let mantissa = mant | 0x0080_0000;
        let shift = (14 - exp16) as u32;
        let mut half = (mantissa >> shift) as u16;
        if shift > 0 && ((mantissa >> (shift - 1)) & 1) != 0 {
            half = half.wrapping_add(1);
        }
        return sign | half;
    }

    let mut half_mant = (mant >> 13) as u16;
    if (mant & 0x0000_1000) != 0 {
        half_mant = half_mant.wrapping_add(1);
        if half_mant & 0x0400 != 0 {
            half_mant = 0;
            exp16 += 1;
            if exp16 >= 0x1F {
                return sign | 0x7C00;
            }
        }
    }

    sign | ((exp16 as u16) << 10) | (half_mant & 0x03FF)
}

pub fn fp16_bits_to_f32(bits: u16) -> f32 {
    let sign = (u32::from(bits) & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);

    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut mantissa = mant;
            let mut exponent = -14i32;
            while (mantissa & 0x0400) == 0 {
                mantissa <<= 1;
                exponent -= 1;
            }
            mantissa &= 0x03FF;
            sign | (((exponent + 127) as u32) << 23) | (mantissa << 13)
        }
    } else if exp == 0x1F {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        let exponent = (exp as i32) - 15 + 127;
        sign | ((exponent as u32) << 23) | (mant << 13)
    };

    f32::from_bits(out)
}

// ---------------------------------------------------------------------------
// NEON-accelerated Q4 matvec (AArch64 only)
// ---------------------------------------------------------------------------
//
// Strategy:
//   • Nibble unpacking: 16 packed bytes → 32 signed int8 in ~6 NEON ops.
//   • FP16 → FP32 conversion: FCVTL instruction (4 values/cycle, always
//     available on AArch64; does NOT require the optional FEAT_FP16
//     arithmetic extension).
//   • FMA: 8× FMLA.4S per block of 32 elements, 4 independent accumulators
//     to saturate the NEON FMA pipeline.
//
// The NEON path is selected when the column count is exactly divisible by
// the block size (32).  All real LLM layer shapes satisfy this.

/// Convert 4 consecutive fp16 values (at `ptr`) to a `float32x4_t`.
///
/// Uses the `FCVTL` instruction which is mandatory in the `AArch64` base FP
/// extension — it does NOT require `target_feature = "fp16"` (`FEAT_FP16`),
/// which only covers fp16 *arithmetic*, not conversion.  We load the 4×16-bit
/// values into the lower 64-bit lane of a SIMD register and widen in-place.
///
/// The `.4h` / `.4s` arrangement qualifiers on `{inp}` / `{out}` are
/// intentional and correct for `FCVTL`: the source occupies the lower 64-bit
/// half of a v-register (4×fp16) and the destination is a full 128-bit
/// v-register (4×f32).  The `:d` / `:v` format specifiers on the operands
/// pick the matching register name (`d0` / `v0`) so no `asm_sub_register`
/// warning is emitted.
#[cfg(target_arch = "aarch64")]
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn cvt_4xfp16_to_f32x4(ptr: *const u16) -> core::arch::aarch64::float32x4_t {
    // Safety: callers pass a pointer to 4 readable f16 lanes (8 bytes);
    // read_unaligned covers sub-word alignment.
    let bits: u64 = unsafe { core::ptr::read_unaligned(ptr.cast::<u64>()) };
    let result: core::arch::aarch64::float32x4_t;
    // Safety: register-only FCVTL, nomem + nostack.
    unsafe {
        core::arch::asm!(
            "fcvtl {out:v}.4s, {inp:v}.4h",
            inp = in(vreg) bits,
            out = out(vreg) result,
            options(nostack, pure, nomem),
        );
    }
    result
}

/// NEON inner loop — called only after `validate()` has passed and the column
/// count has been confirmed to be an exact multiple of `LLM_Q4_BLOCK_SIZE`.
///
/// # Safety
/// The caller must guarantee:
/// * `request.validate()` returned `Ok(())`.
/// * `request.cols == (request.row_bytes / LLM_Q4_BLOCK_BYTES) * LLM_Q4_BLOCK_SIZE`.
/// * `request.input_fp16.len() >= request.cols`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn emulate_llm_q4_matvec_neon(request: &mut LlmQ4MatVecRequest<'_>) -> Result<(), ()> {
    // ── Loop-invariant code motion: hoist the input FP16 → F32 conversion
    // out of the per-row loop.  The original code re-ran 8× FCVTL per block
    // for every output row (e.g. 32 000 × 64 = 2 M redundant conversions on
    // the classifier matvec).  Converting once into a scratch buffer turns
    // this into a single linear pass over the input vector.
    //
    // `MAX_INPUT_F32` covers TinyLlama's largest column count (w2 = 5632);
    // larger inputs fall back to the scalar path via `Err(())`.
    //
    // ── Per-core static scratch (NOT on the stack) ────────────────────
    // Secondary cores only get 128 KB of boot stack each; a 32 KB stack
    // array here plus the saved register context of the worker call
    // chain overflowed core 4's stack and corrupted saved return
    // addresses (observed PC alignment fault with float data as PC).
    // Parking the scratch in BSS with per-core disjoint indexing makes
    // concurrent matvec workers safe: each call-site on one core
    // completes before another begins on that same core, and different
    // cores use disjoint array slots.
    const MAX_INPUT_F32: usize = 8192;

    #[repr(align(64))]
    struct Scratch(core::cell::UnsafeCell<[f32; MAX_INPUT_F32]>);

    // SAFETY: per-core disjoint indexing below ensures at most one
    // mutable borrow per `Scratch` at any instant.
    unsafe impl Sync for Scratch {}

    // 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
    #[allow(clippy::declare_interior_mutable_const)]
    const PER_CORE_SCRATCH_INIT: Scratch =
        Scratch(core::cell::UnsafeCell::new([0.0; MAX_INPUT_F32]));

    const MAX_CORES_SCRATCH: usize = 8;

    static INPUT_SCRATCH: [Scratch; MAX_CORES_SCRATCH] = [PER_CORE_SCRATCH_INIT; MAX_CORES_SCRATCH];

    // Compile-time assertions that the per-core scratch array has at least
    // one slot for every CPU core in either of the canonical core-count
    // constants.  Without these, modulo-indexing into INPUT_SCRATCH would
    // alias core N onto core 0 and corrupt its scratch buffer if the SoC
    // ever ships with more cores than scratch slots.
    const _ASSERT_SCRATCH_COVERS_KERNEL_CORES: () = {
        assert!(
            MAX_CORES_SCRATCH >= crate::drivers::timer::MAX_CORES,
            "INPUT_SCRATCH must have a slot for every kernel CPU core; raise MAX_CORES_SCRATCH",
        );
    };

    const _ASSERT_SCRATCH_COVERS_NPU_CORES: () = {
        assert!(
            MAX_CORES_SCRATCH >= MAX_NPU_CORES,
            "INPUT_SCRATCH must have a slot for every NPU dispatch core; raise MAX_CORES_SCRATCH",
        );
    };

    use core::arch::aarch64::{
        vaddq_f32, vaddvq_f32, vdupq_n_f32, vdupq_n_u8, vfmaq_f32, vld1q_f32, vst1q_f32,
    };

    let blocks = request.row_bytes / LLM_Q4_BLOCK_BYTES;
    let (mask_lo, bias) = (vdupq_n_u8(0x0F_u8), vdupq_n_u8(8_u8)); // isolate low nibble / sign-adjust 0-15 → -8..7

    if request.cols > MAX_INPUT_F32 {
        return Err(());
    }

    // Belt-and-suspenders runtime guard: if a future kernel exposes more
    // cores than MAX_CORES_SCRATCH, refuse the dispatch instead of silently
    // aliasing onto an existing core's scratch buffer.
    let raw_core = crate::arch::aarch64::get_core_id() as usize;
    if raw_core >= MAX_CORES_SCRATCH {
        return Err(());
    }
    let core_id = raw_core & (MAX_CORES_SCRATCH - 1);
    // SAFETY: each core uses its own slot; per-core serial execution
    // guarantees no concurrent access to this slot from the same core.
    let input_f32: &mut [f32; MAX_INPUT_F32] = unsafe { &mut *INPUT_SCRATCH[core_id].0.get() };
    {
        let n = request.cols;
        let simd_n = n / 4 * 4;
        let src = request.input_fp16.as_ptr();
        let dst = input_f32.as_mut_ptr();
        let mut i = 0usize;
        while i < simd_n {
            // Safety: i + 4 <= simd_n <= n <= MAX_INPUT_F32; src reads stay
            // inside request.input_fp16 (len >= cols = n per validate()),
            // dst writes inside the scratch slot. Register-only NEON.
            unsafe {
                vst1q_f32(dst.add(i), cvt_4xfp16_to_f32x4(src.add(i)));
            }
            i += 4;
        }
        for j in simd_n..n {
            // Safety: j < n <= MAX_INPUT_F32 / input_fp16.len() (same contract).
            unsafe {
                *dst.add(j) = fp16_bits_to_f32(*src.add(j));
            }
        }
    }
    let input_ptr = input_f32.as_ptr();

    // ── Single-row inner loop (kept after a 2-row register-blocked variant
    // was reverted due to a runtime regression: garbage tokens / hangs in
    // the LLM forward pass).  This single-row form retains:
    //   • LICM input pre-conversion (fp16→f32 once into `input_f32`)
    //   • 4-accumulator NEON FMA chain (saturates the FMA pipeline)
    //   • Out-of-line `decode_q4_block_f32x4x8` helper (compact LLVM IR)
    // Re-introduce 2-row blocking only with a strict numerical-equivalence
    // test against this baseline.
    for row in 0..request.row_count {
        let row_index = request.row_start + row;
        let row_off = request.tensor_offset + row_index * request.row_bytes;
        let row_data = &request.pack[row_off..row_off + request.row_bytes];

        let (mut acc0, mut acc1, mut acc2, mut acc3) = (
            vdupq_n_f32(0.0),
            vdupq_n_f32(0.0),
            vdupq_n_f32(0.0),
            vdupq_n_f32(0.0),
        );

        let mut col = 0usize;
        for block in 0..blocks {
            let bs = block * LLM_Q4_BLOCK_BYTES;
            // Safety: row_data is a full row (row_bytes = blocks *
            // LLM_Q4_BLOCK_BYTES), so bs .. +LLM_Q4_BLOCK_BYTES is a
            // readable block; col + 32 <= blocks * LLM_Q4_BLOCK_SIZE =
            // cols <= MAX_INPUT_F32 covers the input scratch loads.
            // Register-only NEON FMA chain; target_feature neon.
            unsafe {
                let w = decode_q4_block_f32x4x8(row_data.as_ptr().add(bs), mask_lo, bias);

                let i00 = vld1q_f32(input_ptr.add(col));
                let i01 = vld1q_f32(input_ptr.add(col + 4));
                let i10 = vld1q_f32(input_ptr.add(col + 8));
                let i11 = vld1q_f32(input_ptr.add(col + 12));
                let i20 = vld1q_f32(input_ptr.add(col + 16));
                let i21 = vld1q_f32(input_ptr.add(col + 20));
                let i30 = vld1q_f32(input_ptr.add(col + 24));
                let i31 = vld1q_f32(input_ptr.add(col + 28));

                acc0 = vfmaq_f32(acc0, w.0, i00);
                acc1 = vfmaq_f32(acc1, w.1, i01);
                acc2 = vfmaq_f32(acc2, w.2, i10);
                acc3 = vfmaq_f32(acc3, w.3, i11);
                acc0 = vfmaq_f32(acc0, w.4, i20);
                acc1 = vfmaq_f32(acc1, w.5, i21);
                acc2 = vfmaq_f32(acc2, w.6, i30);
                acc3 = vfmaq_f32(acc3, w.7, i31);
            }
            col += LLM_Q4_BLOCK_SIZE;
        }

        let total = vaddvq_f32(vaddq_f32(vaddq_f32(acc0, acc1), vaddq_f32(acc2, acc3)));
        request.output_fp16[row] = f32_to_fp16_bits(total);
    }

    Ok(())
}

/// Decode one Q4 block (4-byte scale + 16 packed nibble bytes = 32 weights)
/// into eight `float32x4_t` register-tiles already multiplied by the scale.
///
/// # Safety
/// `block_ptr` must point to a readable `LLM_Q4_BLOCK_BYTES`-byte slice.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn decode_q4_block_f32x4x8(
    block_ptr: *const u8,
    mask_lo: core::arch::aarch64::uint8x16_t,
    bias: core::arch::aarch64::uint8x16_t,
) -> (
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
    core::arch::aarch64::float32x4_t,
) {
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    unsafe fn widen(src: int8x8_t, scale_v: float32x4_t) -> (float32x4_t, float32x4_t) {
        // Safety: register-only NEON ops; NEON is baseline on aarch64 and
        // the enclosing fn is #[target_feature(enable = "neon")].
        unsafe {
            let s16 = vmovl_s8(src);
            let lof = vcvtq_f32_s32(vmovl_s16(vget_low_s16(s16)));
            let hif = vcvtq_f32_s32(vmovl_s16(vget_high_s16(s16)));
            (vmulq_f32(lof, scale_v), vmulq_f32(hif, scale_v))
        }
    }

    use core::arch::aarch64::{
        float32x4_t, int8x8_t, vandq_u8, vcvtq_f32_s32, vdupq_n_f32, vget_high_s16, vget_high_s8,
        vget_low_s16, vget_low_s8, vld1q_u8, vmovl_s16, vmovl_s8, vmulq_f32, vreinterpretq_s8_u8,
        vshrq_n_u8, vsubq_u8, vzipq_s8,
    };
    // Safety: fn-level contract — block_ptr points to a readable
    // LLM_Q4_BLOCK_BYTES (20-byte) block, so the scale bytes and the 16
    // packed bytes are all in bounds. Register-only NEON otherwise
    // (#[target_feature(enable = "neon")]).
    let (scale_v, zipped) = unsafe {
        let scale = f32::from_le_bytes([
            *block_ptr,
            *block_ptr.add(1),
            *block_ptr.add(2),
            *block_ptr.add(3),
        ]);
        let scale_v = vdupq_n_f32(scale);
        let packed = vld1q_u8(block_ptr.add(4));
        let lo_s8 = vreinterpretq_s8_u8(vsubq_u8(vandq_u8(packed, mask_lo), bias));
        let hi_s8 = vreinterpretq_s8_u8(vsubq_u8(vshrq_n_u8(packed, 4), bias));
        (scale_v, vzipq_s8(lo_s8, hi_s8))
    };

    // Safety: register-only NEON extracts and widen() calls.
    unsafe {
        let (w00, w01) = widen(vget_low_s8(zipped.0), scale_v);
        let (w10, w11) = widen(vget_high_s8(zipped.0), scale_v);
        let (w20, w21) = widen(vget_low_s8(zipped.1), scale_v);
        let (w30, w31) = widen(vget_high_s8(zipped.1), scale_v);
        (w00, w01, w10, w11, w20, w21, w30, w31)
    }
}

// ───────────────────────────────────────────────────────────────────────────
// SDOT-based Q4 matvec  (runtime-gated on FEAT_DotProd)
// ───────────────────────────────────────────────────────────────────────────
//
// Apple A12+ and M-series cores ship dedicated integer-dot-product units.
// The standard FP path above pays for converting every Q4 nibble through
// s8 → s16 → s32 → f32 and an FMA per group of 4 weights.  SDOT collapses
// that to a single `vsdotq_s32` (4 i8×i8 products into 4 i32 lanes), so
// 16 nibble-input products take **one** SDOT vs. 4 FMAs in the FP path —
// roughly 2–3× faster end-to-end after accounting for per-block fp scaling
// and the one-time input quantization.
//
// Numerics: each block's 32 inputs are quantized to i8 with a per-block
// max-abs scale.  Per-element error ≤ scale ≈ block_max / 127, so dot-
// product error ≤ √32 · scale · |weight_max|.  In practice this stays
// below 1e-3 of the FP dot — well under what would flip argmax token
// selection (the dominant numerical risk for autoregressive inference).
//
// Always compiled on aarch64 and runtime-dispatched via
// `cpufeatures::has_dotprod()` (ID_AA64ISAR0_EL1.DP).  The function is
// marked `#[target_feature(enable = "dotprod")]` so the compiler emits
// the SDOT opcode even when the bare-metal CPU baseline (e.g. cortex-a72)
// lacks it.  Executing this path on a non-DotProd CPU would SIGILL, so
// callers MUST check `has_dotprod()` first — the dispatch in
// `emulate_llm_q4_matvec` and `run_q4_matvec_tile` does this.

/// `vdotq_s32` is gated behind the unstable `stdarch_neon_dotprod`
/// feature on Rust 1.95 stable; emit the SDOT instruction via inline
/// asm so the kernel compiles without a nightly toolchain.  The
/// instruction is itself feature-gated on the CPU — callers must
/// guarantee `DotProd` is present (handled by `#[target_feature]` on the
/// enclosing fn and the runtime dispatch gate).
#[cfg(target_arch = "aarch64")]
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn vdotq_s32_asm(
    acc: core::arch::aarch64::int32x4_t,
    a: core::arch::aarch64::int8x16_t,
    b: core::arch::aarch64::int8x16_t,
) -> core::arch::aarch64::int32x4_t {
    let mut result = acc;
    // Safety: register-only SDOT (pure, nomem, nostack); the enclosing
    // #[target_feature(enable = "dotprod")] fn plus the has_dotprod()
    // runtime gate guarantee the opcode is legal on this CPU.
    unsafe {
        core::arch::asm!(
            "sdot {0:v}.4s, {1:v}.16b, {2:v}.16b",
            inout(vreg) result,
            in(vreg) a,
            in(vreg) b,
            options(pure, nomem, nostack)
        );
    }
    result
}

#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn decode_q4_block_i8x32(
    block_ptr: *const u8,
    mask_lo: core::arch::aarch64::uint8x16_t,
    bias: core::arch::aarch64::uint8x16_t,
) -> (
    core::arch::aarch64::int8x16_t,
    core::arch::aarch64::int8x16_t,
) {
    use core::arch::aarch64::{
        vandq_u8, vld1q_u8, vreinterpretq_s8_u8, vshrq_n_u8, vsubq_u8, vzipq_s8,
    };
    // Safety: block_ptr points to a full Q4 block (4-byte scale + 16 packed
    // bytes) per the caller's loop bound; the load reads exactly those 16
    // packed bytes. Remaining ops are register-only NEON.
    unsafe {
        let packed = vld1q_u8(block_ptr.add(4));
        let lo_s8 = vreinterpretq_s8_u8(vsubq_u8(vandq_u8(packed, mask_lo), bias));
        let hi_s8 = vreinterpretq_s8_u8(vsubq_u8(vshrq_n_u8(packed, 4), bias));
        let zipped = vzipq_s8(lo_s8, hi_s8);
        (zipped.0, zipped.1)
    }
}

/// Quantize 32 f32 inputs starting at `src` into 32 i8 values at `dst`
/// using `inv_scale = 127.0 / max_abs` (computed by the caller per block).
/// Saturating-narrow + round-to-nearest-even.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn quantize_block_f32_to_i8(src: *const f32, dst: *mut i8, inv_scale: f32) {
    use core::arch::aarch64::{
        vcombine_s16, vcombine_s8, vcvtnq_s32_f32, vdupq_n_f32, vld1q_f32, vmulq_f32, vqmovn_s16,
        vqmovn_s32, vst1q_s8,
    };
    // Safety: register-only splat; NEON baseline on aarch64.
    let scale_v = unsafe { vdupq_n_f32(inv_scale) };
    // Group of 16 f32 → 16 i8 (twice).
    for half in 0..2usize {
        // Safety: the caller's contract covers src .. +32 f32 readable and
        // dst .. +32 i8 writable (one full Q4 block); conversions are
        // register-only.
        unsafe {
            let base_src = src.add(half * 16);
            let f0 = vld1q_f32(base_src);
            let f1 = vld1q_f32(base_src.add(4));
            let f2 = vld1q_f32(base_src.add(8));
            let f3 = vld1q_f32(base_src.add(12));
            let i0 = vcvtnq_s32_f32(vmulq_f32(f0, scale_v));
            let i1 = vcvtnq_s32_f32(vmulq_f32(f1, scale_v));
            let i2 = vcvtnq_s32_f32(vmulq_f32(f2, scale_v));
            let i3 = vcvtnq_s32_f32(vmulq_f32(f3, scale_v));
            let s01 = vcombine_s16(vqmovn_s32(i0), vqmovn_s32(i1));
            let s23 = vcombine_s16(vqmovn_s32(i2), vqmovn_s32(i3));
            let s8 = vcombine_s8(vqmovn_s16(s01), vqmovn_s16(s23));
            vst1q_s8(dst.add(half * 16), s8);
        }
    }
}

/// Compute max absolute value across 32 f32 values starting at `src`.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn block_max_abs_f32(src: *const f32) -> f32 {
    use core::arch::aarch64::{vabsq_f32, vld1q_f32, vmaxq_f32, vmaxvq_f32};
    // Safety: the caller's contract covers src .. +32 f32 readable (one full
    // Q4 block of inputs); the reduction is register-only NEON.
    unsafe {
        let f0 = vabsq_f32(vld1q_f32(src));
        let f1 = vabsq_f32(vld1q_f32(src.add(4)));
        let f2 = vabsq_f32(vld1q_f32(src.add(8)));
        let f3 = vabsq_f32(vld1q_f32(src.add(12)));
        let f4 = vabsq_f32(vld1q_f32(src.add(16)));
        let f5 = vabsq_f32(vld1q_f32(src.add(20)));
        let f6 = vabsq_f32(vld1q_f32(src.add(24)));
        let f7 = vabsq_f32(vld1q_f32(src.add(28)));
        let m01 = vmaxq_f32(f0, f1);
        let m23 = vmaxq_f32(f2, f3);
        let m45 = vmaxq_f32(f4, f5);
        let m67 = vmaxq_f32(f6, f7);
        let m_ab = vmaxq_f32(m01, m23);
        let m_cd = vmaxq_f32(m45, m67);
        vmaxvq_f32(vmaxq_f32(m_ab, m_cd))
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn emulate_llm_q4_matvec_sdot(request: &mut LlmQ4MatVecRequest<'_>) -> Result<(), ()> {
    // ── Per-core scratch (mirrors the FP NEON path) ─────────────────────
    // Three buffers: f32 input (after fp16→f32 conversion), i8 quantized
    // input, and per-block f32 input scales.  Each core owns disjoint
    // slots so concurrent matvec workers do not collide.
    #[repr(align(64))]
    struct ScratchF32(core::cell::UnsafeCell<[f32; MAX_INPUT]>);

    #[repr(align(64))]
    struct ScratchI8(core::cell::UnsafeCell<[i8; MAX_INPUT]>);

    #[repr(align(64))]
    struct ScratchScales(core::cell::UnsafeCell<[f32; MAX_BLOCKS]>);

    // SAFETY: per-core disjoint indexing below.
    unsafe impl Sync for ScratchF32 {}

    // Safety: per-core disjoint indexing below — same contract as ScratchF32 above.
    unsafe impl Sync for ScratchI8 {}

    // Safety: per-core disjoint indexing below — same contract as ScratchF32 above.
    unsafe impl Sync for ScratchScales {}

    // 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
    #[allow(clippy::declare_interior_mutable_const)]
    const F32_INIT: ScratchF32 = ScratchF32(core::cell::UnsafeCell::new([0.0; MAX_INPUT]));

    // 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
    #[allow(clippy::declare_interior_mutable_const)]
    const I8_INIT: ScratchI8 = ScratchI8(core::cell::UnsafeCell::new([0i8; MAX_INPUT]));

    // 2026-10-29 (IEC 62304 §5.5.2): const used purely as an array-initializer stamp: each element of the `[CONST; N]` repeat is an independent evaluation of the const expression (the intended no_std idiom for large static arrays); no state is shared through the const.
    #[allow(clippy::declare_interior_mutable_const)]
    const SCL_INIT: ScratchScales = ScratchScales(core::cell::UnsafeCell::new([0.0; MAX_BLOCKS]));

    const N: usize = 8;

    static INPUT_F32: [ScratchF32; N] = [F32_INIT; N];

    static INPUT_I8: [ScratchI8; N] = [I8_INIT; N];

    static INPUT_SCALES: [ScratchScales; N] = [SCL_INIT; N];

    use core::arch::aarch64::{vaddvq_s32, vdupq_n_s32, vdupq_n_u8, vld1q_s8, vst1q_f32};

    const MAX_INPUT: usize = 8192;
    const MAX_BLOCKS: usize = MAX_INPUT / LLM_Q4_BLOCK_SIZE;
    if request.cols > MAX_INPUT || !request.cols.is_multiple_of(LLM_Q4_BLOCK_SIZE) {
        return Err(());
    }

    // (vdupq splats are safe calls under this fn's dotprod/neon target
    // feature; no unsafe block needed.)
    let (mask_lo, bias) = (vdupq_n_u8(0x0F_u8), vdupq_n_u8(8_u8));

    let raw_core = crate::arch::aarch64::get_core_id() as usize;
    if raw_core >= N {
        return Err(());
    }
    let core_id = raw_core & (N - 1);
    // Safety: per-core disjoint slots (raw_core < N checked above; masked
    // for belt-and-suspenders); per-core serial execution means no other
    // live &mut to this slot.
    let (input_f32, input_i8, input_scales) = unsafe {
        (
            &mut *INPUT_F32[core_id].0.get(),
            &mut *INPUT_I8[core_id].0.get(),
            &mut *INPUT_SCALES[core_id].0.get(),
        )
    };
    let input_f32: &mut [f32; MAX_INPUT] = input_f32;
    let input_i8: &mut [i8; MAX_INPUT] = input_i8;
    let input_scales: &mut [f32; MAX_BLOCKS] = input_scales;

    // ── 1. fp16 → f32 conversion (LICM-style, once per matvec) ──────────
    {
        let n = request.cols;
        let simd_n = n / 4 * 4;
        let src = request.input_fp16.as_ptr();
        let dst = input_f32.as_mut_ptr();
        let mut i = 0usize;
        while i < simd_n {
            // Safety: i + 4 <= simd_n <= n <= MAX_INPUT; src stays inside
            // request.input_fp16 (len >= cols per validate()), dst inside
            // the per-core scratch slot. Register-only NEON.
            unsafe {
                vst1q_f32(dst.add(i), cvt_4xfp16_to_f32x4(src.add(i)));
            }
            i += 4;
        }
        for j in simd_n..n {
            // Safety: j < n <= MAX_INPUT / input_fp16.len() (same contract).
            unsafe {
                *dst.add(j) = fp16_bits_to_f32(*src.add(j));
            }
        }
    }

    // ── 2. Per-block input quantization (once per matvec, amortized
    // across all rows) ──────────────────────────────────────────────────
    let blocks = request.cols / LLM_Q4_BLOCK_SIZE;
    for (b, item) in input_scales.iter_mut().enumerate().take(blocks) {
        // Safety: b*32 .. +32 <= cols <= MAX_INPUT scratch bounds (fn entry
        // checks), so both helper calls operate inside live scratch.
        let (src, max_abs) = unsafe {
            let src = input_f32.as_ptr().add(b * LLM_Q4_BLOCK_SIZE);
            (src, block_max_abs_f32(src))
        };
        // input_scale: f32 multiplier mapping the i8 sums back to physical f32.
        // inv_scale: i8 = round(f32 * inv_scale), so inv_scale = 127 / max_abs.
        let (input_scale, inv_scale) = if max_abs > 0.0 {
            (max_abs / 127.0, 127.0 / max_abs)
        } else {
            (0.0, 0.0)
        };
        (*item) = input_scale;
        // Safety: src covers 32 readable f32 and the dst scratch slot 32
        // writable i8 (b-bounds per the note above).
        unsafe {
            quantize_block_f32_to_i8(
                src,
                input_i8.as_mut_ptr().add(b * LLM_Q4_BLOCK_SIZE),
                inv_scale,
            );
        }
    }

    // ── 3. Per-row inner loop using SDOT ─────────────────────────────────
    for row in 0..request.row_count {
        let row_index = request.row_start + row;
        let row_off = request.tensor_offset + row_index * request.row_bytes;
        let row_data = &request.pack[row_off..row_off + request.row_bytes];

        let mut row_acc = 0.0f32;
        for (b, item) in input_scales.iter().enumerate().take(blocks) {
            let bs = b * LLM_Q4_BLOCK_BYTES;
            let weight_scale = f32::from_le_bytes([
                row_data[bs],
                row_data[bs + 1],
                row_data[bs + 2],
                row_data[bs + 3],
            ]);
            let input_scale = *item;
            // Safety: bs .. +LLM_Q4_BLOCK_BYTES is a full block inside
            // row_data (row_bytes = blocks * LLM_Q4_BLOCK_BYTES); the input
            // loads stay inside the per-core i8 scratch (b*32+32 <= cols).
            // Register-only SDOT; has_dotprod() gated the dispatch.
            let int_total = unsafe {
                // Decode 32 weight nibbles → 2× int8x16_t.
                let (w_lo, w_hi) = decode_q4_block_i8x32(row_data.as_ptr().add(bs), mask_lo, bias);
                // Load 32 pre-quantized inputs.
                let in_lo = vld1q_s8(input_i8.as_ptr().add(b * LLM_Q4_BLOCK_SIZE));
                let in_hi = vld1q_s8(input_i8.as_ptr().add(b * LLM_Q4_BLOCK_SIZE + 16));
                // SDOT: each call accumulates 16 i8×i8 products into 4 i32 lanes.
                let mut acc32 = vdupq_n_s32(0);
                acc32 = vdotq_s32_asm(acc32, w_lo, in_lo);
                acc32 = vdotq_s32_asm(acc32, w_hi, in_hi);
                vaddvq_s32(acc32) as f32
            };
            row_acc += int_total * weight_scale * input_scale;
        }
        request.output_fp16[row] = f32_to_fp16_bits(row_acc);
    }

    Ok(())
}

fn emulate_llm_q4_matvec(request: &mut LlmQ4MatVecRequest<'_>) -> Result<(), ()> {
    request.validate()?;

    // ── Cross-core fast path ─────────────────────────────────────────────
    // For large matvecs (e.g. classifier 32k rows, FFN 5632 rows), shard
    // tiles across spare CPU cores via the LLM worker pool.  Falls back
    // to the sequential path on Err — same SIMD kernel either way, so
    // the result is bit-identical.
    if crate::kernel::llm_workers::parallel_q4_matvec(request).is_ok() {
        return Ok(());
    }

    // On AArch64, dispatch to the NEON path when the column count is an exact
    // multiple of the block size (guaranteed for all real LLM weight matrices).
    #[cfg(target_arch = "aarch64")]
    {
        let neon_cols = (request.row_bytes / LLM_Q4_BLOCK_BYTES) * LLM_Q4_BLOCK_SIZE;
        if neon_cols == request.cols && neon_cols <= request.input_fp16.len() {
            // SDOT path: takes priority when the host CPU advertises
            // FEAT_DotProd (Apple A12+ / M-series under HVF, ARMv8.2+
            // server cores).  Runtime-dispatched via `cpufeatures::
            // has_dotprod()` so non-DotProd hosts skip straight to the
            // NEON FMA path without SIGILLing on an unrecognised
            // opcode.  Falls through on Err for edge cases (cols out
            // of SDOT scratch range, non-multiple-of-block columns).
            if crate::kernel::cpufeatures::has_dotprod() {
                // Safety: validate() just passed; neon_cols invariant confirmed
                // above; SDOT kernel guarded by runtime DotProd check.
                if let Ok(()) = unsafe { emulate_llm_q4_matvec_sdot(request) } {
                    return Ok(());
                }
            }
            // Safety: validate() just passed; neon_cols invariant confirmed above.
            return unsafe { emulate_llm_q4_matvec_neon(request) };
        }
    }

    let blocks = request.row_bytes / LLM_Q4_BLOCK_BYTES;
    for row in 0..request.row_count {
        let row_index = request.row_start + row;
        let row_start = request.tensor_offset + row_index * request.row_bytes;
        let row_end = row_start + request.row_bytes;
        let row_bytes = &request.pack[row_start..row_end];
        let mut acc = 0.0f32;
        let mut col = 0usize;

        for block in 0..blocks {
            let block_start = block * LLM_Q4_BLOCK_BYTES;
            let scale = f32::from_le_bytes([
                row_bytes[block_start],
                row_bytes[block_start + 1],
                row_bytes[block_start + 2],
                row_bytes[block_start + 3],
            ]);
            let packed = &row_bytes[block_start + 4..block_start + LLM_Q4_BLOCK_BYTES];

            for &byte in packed {
                if col >= request.cols {
                    break;
                }
                let lo = ((byte & 0x0F) as i8) - 8;
                acc += f32::from(lo) * fp16_bits_to_f32(request.input_fp16[col]) * scale;
                col += 1;
                if col >= request.cols {
                    break;
                }
                let hi = (((byte >> 4) & 0x0F) as i8) - 8;
                acc += f32::from(hi) * fp16_bits_to_f32(request.input_fp16[col]) * scale;
                col += 1;
            }
        }

        request.output_fp16[row] = f32_to_fp16_bits(acc);
    }

    Ok(())
}

/// Per-tile matvec entry point for the cross-core worker pool.
///
/// Identical math to `emulate_llm_q4_matvec` but **never** recurses into
/// the parallel dispatcher (callers are themselves worker threads / the
/// primary participating in a parallel job).  Workers construct a
/// disjoint sub-request covering their tile's row range and call this.
pub fn run_q4_matvec_tile(request: &mut LlmQ4MatVecRequest<'_>) -> Result<(), ()> {
    request.validate()?;

    #[cfg(target_arch = "aarch64")]
    {
        let neon_cols = (request.row_bytes / LLM_Q4_BLOCK_BYTES) * LLM_Q4_BLOCK_SIZE;
        if neon_cols == request.cols && neon_cols <= request.input_fp16.len() {
            // SDOT path mirrors `emulate_llm_q4_matvec`'s dispatch so that
            // parallel-tile workers get the same speedup the sequential
            // entry point does.  Without this branch, SMP runs would
            // silently fall back to the slower NEON-FMA kernel on
            // DotProd-capable hosts.
            if crate::kernel::cpufeatures::has_dotprod() {
                // Safety: has_dotprod() gate directly above; request already passed validate() in emulate_llm_q4_matvec.
                if let Ok(()) = unsafe { emulate_llm_q4_matvec_sdot(request) } {
                    return Ok(());
                }
            }
            // Safety: validate() just passed; neon_cols invariant verified.
            return unsafe { emulate_llm_q4_matvec_neon(request) };
        }
    }

    // Scalar fallback (matches the body of emulate_llm_q4_matvec below the
    // NEON branch).  Kept inline so non-aarch64 host builds also link.
    let blocks = request.row_bytes / LLM_Q4_BLOCK_BYTES;
    for row in 0..request.row_count {
        let row_index = request.row_start + row;
        let row_start = request.tensor_offset + row_index * request.row_bytes;
        let row_end = row_start + request.row_bytes;
        let row_bytes = &request.pack[row_start..row_end];
        let mut acc = 0.0f32;
        let mut col = 0usize;
        for block in 0..blocks {
            let block_start = block * LLM_Q4_BLOCK_BYTES;
            let scale = f32::from_le_bytes([
                row_bytes[block_start],
                row_bytes[block_start + 1],
                row_bytes[block_start + 2],
                row_bytes[block_start + 3],
            ]);
            let packed = &row_bytes[block_start + 4..block_start + LLM_Q4_BLOCK_BYTES];
            for &byte in packed {
                if col >= request.cols {
                    break;
                }
                let lo = ((byte & 0x0F) as i8) - 8;
                acc += f32::from(lo) * fp16_bits_to_f32(request.input_fp16[col]) * scale;
                col += 1;
                if col >= request.cols {
                    break;
                }
                let hi = (((byte >> 4) & 0x0F) as i8) - 8;
                acc += f32::from(hi) * fp16_bits_to_f32(request.input_fp16[col]) * scale;
                col += 1;
            }
        }
        request.output_fp16[row] = f32_to_fp16_bits(acc);
    }
    Ok(())
}

pub struct NpuTelemetry {
    pub queue_depth: u32,
    pub queue_drops: u32,
    pub inflight_job_id: u32,
}

pub const NPU_IRQ_ID: u32 = 29;

// Default priority for the NPU IRQ when registering with the GIC.
const NPU_IRQ_PRIORITY: u8 = 0xA0;
const NPU_QUEUE_DEPTH: usize = 8;
/// Maximum number of CPU cores the NPU dispatch path supports.  Used to size
/// per-core scratch arrays (the `AArch64` NEON matvec input scratch); the
/// scratch sizing constants enforce `MAX_CORES_SCRATCH >= MAX_NPU_CORES` at
/// compile time.
const MAX_NPU_CORES: usize = 8;
static NPU_IRQ_PENDING: AtomicBool = AtomicBool::new(false);
static NEXT_JOB_ID: AtomicU32 = AtomicU32::new(1);
static NPU_QUEUE_DEPTH_METRIC: AtomicU32 = AtomicU32::new(0);
static NPU_QUEUE_DROP_COUNT: AtomicU32 = AtomicU32::new(0);
static NPU_INFLIGHT_JOB_ID: AtomicU32 = AtomicU32::new(0);

// PCIe-resolved BAR0 addresses for NPU vendors whose silicon is reached via
// the PCI bus.  Zero means "no PCIe match yet — fall back to the placeholder
// MMIO base baked into kernel::memory".  Populated by `discover_pcie_npus`,
// consumed by `IntelNpu::new` / `AmdXdnaNpu::new` / `CoralEdgeTpuNpu::new`.
static RESOLVED_INTEL_NPU_BAR: AtomicUsize = AtomicUsize::new(0);
static RESOLVED_AMD_XDNA_BAR: AtomicUsize = AtomicUsize::new(0);
static RESOLVED_CORAL_BAR: AtomicUsize = AtomicUsize::new(0);
static PCIE_NPU_DISCOVERY_DONE: AtomicBool = AtomicBool::new(false);
static LAST_NPU_ID: AtomicU32 = AtomicU32::new(0);

/// Raw value read from the NPU ID register by the most recent probe (0 = never
/// probed / absent). Surfaced by the `npu probe` CLI verb to discover the real ID.
pub fn last_npu_id() -> u32 {
    LAST_NPU_ID.load(Ordering::Acquire)
}

/// LIVE, uncached read of the RKNPU2 VERSION (base+0x0) and VERSION_NUM (base+0x4)
/// registers RIGHT NOW — bypasses the boot-time-cached `LAST_NPU_ID`. Use to tell
/// whether the core has come alive AFTER boot (e.g. once clocks/power/rail settle),
/// since the boot probe latches its result once and can lock the backend to Stub.
///
/// Direct volatile read: the NPU base (0xFDAB_0000) is in the SoC high-MMIO band
/// that `safe_mmio_read` rejects for QEMU, so this is gated to real rk3588 silicon
/// where the address decodes (power+clock+reset already up by the time it's used).
#[cfg(feature = "soc-rk3588")]
pub fn live_npu_version() -> (u32, u32) {
    let base = memory::RK3588S_NPU_MMIO_BASE;
    let ver = unsafe { (base as *const u32).read_volatile() };
    let vnum = unsafe { ((base + 0x4) as *const u32).read_volatile() };
    (ver, vnum)
}

/// Diagnostic register dump + write/read-back test for the RKNPU2 at
/// `RK3588S_NPU_MMIO_BASE`. Returns raw register values and, crucially, whether a
/// write to `PC_DATA_ADDR` (0x10) reads back — the definitive test for whether the
/// NPU register block accepts writes at all (writes not taking would indicate an
/// access gate, e.g. RK3588 FW/SGRF). NOTE: `VERSION` reading 0x46495245 ("FIRE"
/// in ASCII) is the GENUINE rk3588 NPU version-register value — independent
/// bring-ups read the same on working hardware (starry-mix-rk3588/rknpu-driver
/// `RK3588_NPU_VERSION`, drivercraft/rk3588-clk on-board test log) — NOT a
/// firewall poison as an earlier session concluded.
/// Post-boot only (NPU MMIO settled). Does NOT strobe OP_EN, so it kicks nothing.
#[cfg(feature = "soc-rk3588")]
pub struct NpuRegDump {
    pub version: u32,
    pub version_num: u32,
    pub int_raw: u32,
    pub int_status: u32,
    pub pc_data_addr_before: u32,
    pub wtest_written: u32,
    pub pc_data_addr_readback: u32,
    pub writes_take: bool,
    /// NPU core-0 IOMMU (rknn_mmu_0) bank 0 @ 0xFDAB9000: STATUS(+0x04) then
    /// DTE_ADDR(+0x00). STATUS bit0 = paging enabled, bit2 = stall active. If
    /// bit0==0 AND DTE_ADDR==0 the IOMMU is in cold bypass (innocent); otherwise
    /// stale paging is stalling NPU DMA and must be bypassed.
    pub mmu0_status: u32,
    pub mmu0_dte: u32,
    pub mmu1_status: u32,
    pub mmu1_dte: u32,
}

#[cfg(feature = "soc-rk3588")]
pub fn npu_regdump() -> NpuRegDump {
    use crate::drivers::rknpu::regs;
    let base = memory::RK3588S_NPU_MMIO_BASE;
    let rd = |off: usize| unsafe { ((base + off) as *const u32).read_volatile() };
    let version = rd(regs::VERSION);
    let version_num = rd(regs::VERSION_NUM);
    let int_raw = rd(regs::INT_RAW_STATUS);
    let int_status = rd(regs::INT_STATUS);
    let pc_data_addr_before = rd(regs::PC_DATA_ADDR);
    // Write a recognizable, page-aligned test value (harmless — OP_EN not strobed)
    // and read it straight back.
    let wtest_written: u32 = 0x1234_5000;
    unsafe {
        ((base + regs::PC_DATA_ADDR) as *mut u32).write_volatile(wtest_written);
    }
    let pc_data_addr_readback = rd(regs::PC_DATA_ADDR);
    // Restore the prior value.
    unsafe {
        ((base + regs::PC_DATA_ADDR) as *mut u32).write_volatile(pc_data_addr_before);
    }
    // NPU core-0 IOMMU banks (read-only). RK_MMU_DTE_ADDR=+0x00, RK_MMU_STATUS=+0x04.
    let mmu = |bank: usize, off: usize| unsafe { ((bank + off) as *const u32).read_volatile() };
    let mmu0_status = mmu(0xFDAB_9000, 0x04);
    let mmu0_dte = mmu(0xFDAB_9000, 0x00);
    let mmu1_status = mmu(0xFDAB_A000, 0x04);
    let mmu1_dte = mmu(0xFDAB_A000, 0x00);
    NpuRegDump {
        version,
        version_num,
        int_raw,
        int_status,
        pc_data_addr_before,
        wtest_written,
        pc_data_addr_readback,
        writes_take: pc_data_addr_readback == wtest_written,
        mmu0_status,
        mmu0_dte,
        mmu1_status,
        mmu1_dte,
    }
}

#[cfg(feature = "soc-rk3588")]
#[derive(Copy, Clone)]
pub struct NpuCoreProbeCore {
    pub base: usize,
    pub version: u32,
    pub version_num: u32,
    pub int_raw: u32,
    pub int_status: u32,
    pub task_status: u32,
    pub pc_data_addr: u32,
}

#[cfg(feature = "soc-rk3588")]
#[derive(Copy, Clone)]
pub struct NpuCoreProbeMmu {
    pub base: usize,
    pub present: bool,
    pub status: u32,
    pub dte: u32,
}

#[cfg(feature = "soc-rk3588")]
pub struct NpuCoreProbe {
    pub power_ok: bool,
    pub cores: [NpuCoreProbeCore; 3],
    pub mmus: [[NpuCoreProbeMmu; 2]; 3],
}

/// Read-only secondary-core diagnostic. It powers/clocks/resets the NPU tree
/// via the bounded bring-up path, then samples each core/MMU register block.
/// It never writes PC_OP_EN and never submits a job.
#[cfg(feature = "soc-rk3588")]
pub fn npu_core_probe() -> NpuCoreProbe {
    use crate::drivers::rknpu::regs;

    let power_ok = crate::drivers::cru_rk3588::power_on_pd_npu();
    crate::drivers::cru_rk3588::enable_npu();

    let mut cores = [NpuCoreProbeCore {
        base: 0,
        version: 0,
        version_num: 0,
        int_raw: 0,
        int_status: 0,
        task_status: 0,
        pc_data_addr: 0,
    }; 3];
    for (i, &base) in memory::RK3588_NPU_CORE_BASES.iter().enumerate() {
        let rd = |off: usize| unsafe { ((base + off) as *const u32).read_volatile() };
        cores[i] = NpuCoreProbeCore {
            base,
            version: rd(regs::VERSION),
            version_num: rd(regs::VERSION_NUM),
            int_raw: rd(regs::INT_RAW_STATUS),
            int_status: rd(regs::INT_STATUS),
            task_status: rd(regs::PC_TASK_STATUS),
            pc_data_addr: rd(regs::PC_DATA_ADDR),
        };
    }

    let mut mmus = [[NpuCoreProbeMmu {
        base: 0,
        present: false,
        status: 0,
        dte: 0,
    }; 2]; 3];
    for (core, banks) in memory::RK3588_NPU_CORE_MMU_BANKS.iter().enumerate() {
        for (bank_index, &bank) in banks.iter().enumerate() {
            if bank == 0 {
                continue;
            }
            let rd = |off: usize| unsafe { ((bank + off) as *const u32).read_volatile() };
            mmus[core][bank_index] = NpuCoreProbeMmu {
                base: bank,
                present: true,
                status: rd(0x04),
                dte: rd(0x00),
            };
        }
    }

    NpuCoreProbe {
        power_ok,
        cores,
        mmus,
    }
}

/// Verbose one-shot INT8 submit that captures what the NPU ACTUALLY does, for
/// debugging why the matvec never retires. Runs the same 64×64 fixture as
/// `npu_int8_selftest` but inline, capturing: VERSION after the per-core enable
/// writes (does enabling the core change the "FIRE" read?), the PC task-status
/// counter before/after the strobe (does it ADVANCE = did the core execute?),
/// the final INT_STATUS / INT_RAW_STATUS, and output[0] vs the CPU-expected
/// value. Post-boot only.
#[cfg(feature = "soc-rk3588")]
pub struct NpuSubmitProbe {
    pub version_after_enable: u32,
    pub task_status_before: u32,
    pub task_status_after: u32,
    pub int_status_final: u32,
    pub int_raw_final: u32,
    pub completed: bool,
    pub out0: i32,
    pub out0_expected: i32,
    pub legacy_retry_used: bool,
}

/// `None` = refused (2026-11-01, UCF SBX-002): while NPU DMA isolation is
/// active, pending, or the NPU is quarantined.  The probe's buffers ARE
/// `alloc_coherent` (mapped), but it kicks `PC_OP_EN` directly — no
/// `iommu_prepare_core`, no post-job IOMMU fault poll — and pulses an NPU
/// reset, so it would bypass the quarantine and leave a fault unaudited.
/// The guard lives here, not in the CLI, so no other caller can skip it.
#[cfg(feature = "soc-rk3588")]
pub fn npu_submit_probe() -> Option<NpuSubmitProbe> {
    if crate::drivers::rknpu::isolation::dma_isolated() {
        return None;
    }
    Some(npu_submit_probe_unguarded())
}

#[cfg(feature = "soc-rk3588")]
fn npu_submit_probe_unguarded() -> NpuSubmitProbe {
    use crate::drivers::rknpu::regs;
    let base = memory::RK3588S_NPU_MMIO_BASE;
    let w = |off: usize, v: u32| unsafe { ((base + off) as *mut u32).write_volatile(v) };
    let r = |off: usize| unsafe { ((base + off) as *const u32).read_volatile() };

    // Soft-reset pulse BEFORE the job (mtx512 does npu_reset before every
    // submit).  Long-settle variant: this probe may run at the ~49.5 MHz
    // boot NPU clock where the tuned short settle is unproven.
    crate::drivers::cru_rk3588::pulse_npu_reset_long();

    // Per-core inner-pipeline enable, then re-read VERSION.
    w(regs::PC_CORE_ENABLE0, regs::PC_CORE_ENABLE_VAL);
    w(regs::PC_CORE_ENABLE1, regs::PC_CORE_ENABLE_VAL);
    let version_after_enable = r(regs::VERSION);

    let mut probe = NpuSubmitProbe {
        version_after_enable,
        task_status_before: 0,
        task_status_after: 0,
        int_status_final: 0,
        int_raw_final: 0,
        completed: false,
        out0: 0,
        out0_expected: 0,
        legacy_retry_used: false,
    };

    // CPU reference for row 0.
    let mut exp = 0i32;
    for c in 0..SELFTEST_COLS {
        exp += selftest_w(0, c) as i32 * selftest_x(c) as i32;
    }
    probe.out0_expected = exp;

    // Build the fixture in DMA-coherent buffers so this probe matches the
    // production submit path.
    let Some(mut weight_dma) =
        crate::drivers::rknpu::mem::alloc_coherent(SELFTEST_ROWS * SELFTEST_COLS)
    else {
        return probe;
    };
    let Some(mut input_dma) = crate::drivers::rknpu::mem::alloc_coherent(SELFTEST_COLS) else {
        return probe;
    };
    let Some(mut out_dma) =
        crate::drivers::rknpu::mem::alloc_coherent(SELFTEST_ROWS * core::mem::size_of::<u64>())
    else {
        return probe;
    };

    let regcmd = match lookup_rknpu2_matvec_regcmd(
        SELFTEST_ROWS,
        SELFTEST_COLS,
        SELFTEST_COLS,
        RKNPU2_INT8_MODE,
    ) {
        Some(b) => b,
        None => return probe,
    };
    let Some(mut scratch_dma) = crate::drivers::rknpu::mem::alloc_coherent(regcmd.len()) else {
        return probe;
    };
    let scratch = unsafe { core::slice::from_raw_parts_mut(scratch_dma.va(), scratch_dma.len()) };
    if regcmd.len() > scratch.len() {
        return probe;
    }

    let weights = unsafe { core::slice::from_raw_parts_mut(weight_dma.va(), weight_dma.len()) };
    let input = unsafe { core::slice::from_raw_parts_mut(input_dma.va(), input_dma.len()) };
    // M=1 INT8→INT32 output is a FLAT i32 array — mtx512's own matmul_int8.c
    // reads `output_data[feature_data(N, 1, 1, 4, n, 1, 1)]`, which degenerates
    // to `i32[n-1]`. Board-confirmed 2026-07-04: the earlier u64-lane decode
    // aliased row r to i32[2r] (row 1 read row 2's 19 instead of -4; exactly
    // 58/64 mismatched). The buffer keeps 8 bytes/row of slack for DMA safety.
    let out = unsafe {
        core::slice::from_raw_parts_mut(
            out_dma.va() as *mut i32,
            out_dma.len() / core::mem::size_of::<i32>(),
        )
    };

    for row in 0..SELFTEST_ROWS {
        for col in 0..SELFTEST_COLS {
            weights[selftest_tiled_index(row, col, SELFTEST_COLS)] = selftest_w(row, col) as u8;
        }
    }
    for col in 0..SELFTEST_COLS {
        input[col] = selftest_x(col) as u8;
    }
    for item in out.iter_mut().take(SELFTEST_ROWS) {
        *item = 0;
    }

    scratch[..regcmd.len()].copy_from_slice(regcmd);
    let input_pa = input_dma.iova();
    let weight_pa = weight_dma.iova();
    let output_pa = out_dma.iova();
    let _ = patch_le32(scratch, INT8_INPUT_ADDR_BYTE, input_pa);
    let _ = patch_le32(scratch, INT8_WEIGHT_ADDR_BYTE, weight_pa);
    let _ = patch_le32(scratch, INT8_OUTPUT_ADDR_BYTE, output_pa);
    let scratch_pa = scratch_dma.iova();
    scratch_dma.sync_to_device();
    input_dma.sync_to_device();
    weight_dma.sync_to_device();
    out_dma.sync_to_device();

    let regcfg_amount = ((regcmd.len() / 8) as u32).saturating_sub(8);
    let pc_data_amount = (regcfg_amount + regs::PC_DATA_EXTRA_AMOUNT + 2 - 1) / 2 - 1;
    let pc_task_control = (0x7u32 << regs::PC_TASK_NUMBER_BITS) | 1;

    probe.task_status_before = r(regs::PC_TASK_STATUS);
    // INT8 regcmd carries absolute patched DMA addresses; task base must be 0.
    // Kernel-faithful commit_pc sequence — INT_CLEAR must be the FULL 0x1ffff
    // so stale per-unit done pairs from a previous command can't satisfy (or
    // confuse) this job's wait.
    w(regs::PC_DATA_ADDR, scratch_pa);
    w(regs::PC_DATA_AMOUNT, pc_data_amount);
    w(regs::INT_MASK, regs::DPU_DONE_MASK);
    w(regs::INT_CLEAR, regs::INT_CLEAR_ALL);
    w(regs::PC_TASK_CONTROL, pc_task_control);
    w(regs::PC_DMA_BASE_ADDR, 0);
    w(regs::PC_OP_EN, 0x1);
    w(regs::PC_OP_EN, 0x0);

    // Completion = the 0x300 DPU-done pair in INT_STATUS, nothing else (see
    // regs.rs).  No raw-status fallbacks, no alternate resubmit: if this
    // times out, the finals below carry the evidence (which unit pairs
    // latched in INT_RAW, whether the task counter advanced) — that is the
    // telemetry that discriminates the next hypothesis, and a resubmit
    // would destroy it.  Board-verified 2026-07-04: out0=-27 exact.
    for _ in 0..5_000_000 {
        let s = r(regs::INT_STATUS);
        if s & regs::DPU_DONE_MASK != 0 {
            probe.completed = true;
            break;
        }
    }
    probe.int_status_final = r(regs::INT_STATUS);
    probe.int_raw_final = r(regs::INT_RAW_STATUS);
    probe.task_status_after = r(regs::PC_TASK_STATUS);
    // Consume the completion like the GPL IRQ handler (clear ALL) so the
    // latched pairs can't leak into the next command's wait window.
    w(regs::INT_CLEAR, regs::INT_CLEAR_ALL);
    out_dma.sync_from_device();
    probe.out0 = out[0];
    probe
}

// ---------------------------------------------------------------------------
// Runtime MMIO probe helpers
// ---------------------------------------------------------------------------

/// Read a u32 from an MMIO address without panicking.
///
/// Returns `None` when:
/// * `addr` is 0 or below the first valid peripheral page (< 0x1000).
/// * The bus returns the all-ones sentinel `0xFFFF_FFFF` that QEMU and most
///   ARM `SoCs` emit for unmapped/no-device addresses.
///
/// # Safety
/// Attempt a safe MMIO read for hardware probing.
///
/// Returns `None` without touching hardware when:
///   - the address is below the minimum valid MMIO base (< 0x1000), or
///   - the address is in the `SoC` high-MMIO band (>= `0x8000_0000`).
///
/// High-memory addresses (`0x8000_0000`+) are SoC-specific and are not present in
/// QEMU's generic virt machine.  On QEMU those accesses cause a Synchronous
/// External Abort rather than returning the all-ones bus sentinel, so they
/// must be guarded by a compile-time feature flag rather than a runtime probe.
/// Low MMIO (< `0x4000_0000`) that QEMU does not populate returns `0xFFFF_FFFF`.
fn safe_mmio_read(addr: usize) -> Option<u32> {
    if !(0x1000..0x8000_0000).contains(&addr) {
        return None;
    }
    // Safety: bare-metal MMIO volatile read; the address is in the low device
    // range where absent devices return all-ones rather than bus-erroring.
    let val = unsafe { (addr as *const u32).read_volatile() };
    if val == 0xFFFF_FFFF {
        None // Bus returned all-ones: no device present
    } else {
        Some(val)
    }
}

/// Returns `true` when the first register of an MMIO peripheral at
/// `mmio_base` yields a value that is neither zero-uninitialised nor the
/// all-ones bus-error sentinel.  Used as a fast pre-filter before committing
/// to a full device probe.
fn runtime_probe_available(mmio_base: usize) -> bool {
    // NOTE: do NOT add a direct read of the rk3588 high-MMIO band here. The NPU
    // bus is not settled this early in boot (auto_select runs from the boot NPU
    // smoke) and a Synchronous External Abort at 0xFDAB_0000 is FATAL (no
    // recovery handler) — it crashes the kernel before the shell. NPU MMIO is
    // only safe POST-BOOT (verified: `npu probe`'s live read works once the
    // shell is up). The real-silicon backend is therefore selected by feature
    // flag in `auto_select` without a boot-time read; the first actual NPU MMIO
    // happens post-boot (e.g. `npu int8-selftest`).
    safe_mmio_read(mmio_base).is_some()
}

// ---------------------------------------------------------------------------
// PCIe NPU discovery
// ---------------------------------------------------------------------------
//
// Intel AI Boost and AMD XDNA appear on the PCIe bus on x86 hosts (and any
// AArch64 host that exposes the same silicon over PCIe).  The placeholder
// MMIO bases in `kernel::memory` are only correct when the device is wired
// at fixed addresses; on a real PCIe host the kernel must enumerate the
// bus, match vendor + device IDs, allocate an MMIO window, program BAR0,
// and enable Memory + Bus Master in the command register before any MMIO
// access succeeds.

/// Intel vendor ID.
const PCI_VENDOR_INTEL: u16 = 0x8086;
/// AMD vendor ID.
const PCI_VENDOR_AMD: u16 = 0x1022;
/// Google Coral vendor ID (Global Unichip Corp — the silicon vendor that
/// fabs the Edge TPU on Google's behalf).
const PCI_VENDOR_CORAL: u16 = 0x1AC1;

/// PCI device IDs for Intel AI Boost VPU silicon.
///
/// Cross-checked against publicly documented IDs for the same parts:
///   * 0x7D1D — Meteor Lake VPU (NPU 3720)
///   * 0x643E — Lunar Lake VPU (NPU 4000)
///   * 0xAD1D — Arrow Lake VPU
const INTEL_VPU_DEVICE_IDS: &[u16] = &[0x7D1D, 0x643E, 0xAD1D];

/// PCI device IDs for AMD XDNA (Ryzen AI) silicon.
///
/// Cross-checked against publicly documented IDs for the same parts:
///   * 0x1502 — Phoenix XDNA (AIE-ML v1)
///   * 0x17F0 — Hawk Point XDNA (AIE-ML v1, refreshed clocks)
///   * 0x1569 — Strix Point XDNA (AIE-ML v2)
const AMD_XDNA_DEVICE_IDS: &[u16] = &[0x1502, 0x17F0, 0x1569];

/// PCI device IDs for Google Coral Edge TPU silicon.
///
/// Cross-checked against publicly documented IDs for the same parts:
///   * 0x089A — Apex Edge TPU (M.2 A+E key and mini-PCIe variants).
///     Same die ships in the dual-TPU Edge TPU M.2 module —
///     each TPU appears as a separate `PCIe` function with this
///     device ID, so a Dual Edge TPU exposes two matches.
const CORAL_DEVICE_IDS: &[u16] = &[0x089A];

/// Walk the `PCIe` bus, match Intel VPU / AMD XDNA vendor+device IDs, and
/// for each match allocate an MMIO window, program BAR0, and enable Bus
/// Master + Memory access.  The resolved BAR0 addresses are stashed in
/// `RESOLVED_INTEL_NPU_BAR` / `RESOLVED_AMD_XDNA_BAR` so subsequent
/// `IntelNpu::new()` / `AmdXdnaNpu::new()` calls pick them up.
///
/// Safe to call multiple times — the `PCIE_NPU_DISCOVERY_DONE` flag
/// suppresses redundant bus scans.  Returns the number of NPU devices
/// that were resolved on this invocation.
///
/// HVF gating: callers MUST gate this on `#[cfg(not(feature = "hvf-runtime"))]`
/// because the QEMU HVF backend traps PCI ECAM reads with ISV=0 and the
/// kernel cannot recover.  See `feedback_qemu_hvf_pci_ecam`.
pub fn discover_pcie_npus() -> usize {
    if PCIE_NPU_DISCOVERY_DONE.swap(true, Ordering::AcqRel) {
        return 0;
    }
    let mut resolved = 0usize;
    crate::drivers::pci::enumerate_devices(|dev| {
        let matched = match dev.vendor_id {
            PCI_VENDOR_INTEL => INTEL_VPU_DEVICE_IDS.contains(&dev.device_id),
            PCI_VENDOR_AMD => AMD_XDNA_DEVICE_IDS.contains(&dev.device_id),
            PCI_VENDOR_CORAL => CORAL_DEVICE_IDS.contains(&dev.device_id),
            _ => false,
        };
        if !matched {
            return true;
        }
        if let Some(bar0) = crate::drivers::pci::alloc_and_program_bar0(&dev) {
            match dev.vendor_id {
                PCI_VENDOR_INTEL => {
                    RESOLVED_INTEL_NPU_BAR.store(bar0, Ordering::Release);
                    resolved += 1;
                }
                PCI_VENDOR_AMD => {
                    RESOLVED_AMD_XDNA_BAR.store(bar0, Ordering::Release);
                    resolved += 1;
                }
                PCI_VENDOR_CORAL
                    // The Dual Edge TPU exposes two functions with the
                    // same vendor/device ID — keep the first BAR0 that
                    // discovery resolves; the second TPU is queued for
                    // a future multi-Coral wiring (analogous to the
                    // multi-core RKNPU dispatch).
                    if RESOLVED_CORAL_BAR.load(Ordering::Acquire) == 0 => {
                        RESOLVED_CORAL_BAR.store(bar0, Ordering::Release);
                        resolved += 1;
                    }
                _ => {}
            }
        }
        true
    });
    resolved
}

/// Returns the PCIe-resolved BAR0 for the first Coral Edge TPU, or 0 if
/// no match was found / discovery has not run.
pub fn resolved_coral_bar() -> usize {
    RESOLVED_CORAL_BAR.load(Ordering::Acquire)
}

/// Returns the PCIe-resolved BAR0 for Intel VPU, or 0 if no match was
/// found / discovery has not run.  Used by boot-banner telemetry.
pub fn resolved_intel_npu_bar() -> usize {
    RESOLVED_INTEL_NPU_BAR.load(Ordering::Acquire)
}

/// Returns the PCIe-resolved BAR0 for AMD XDNA, or 0 if no match was
/// found / discovery has not run.
pub fn resolved_amd_xdna_bar() -> usize {
    RESOLVED_AMD_XDNA_BAR.load(Ordering::Acquire)
}

pub trait NpuDevice {
    fn probe(&mut self) -> NpuState;
    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()>;
    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()>;
    /// Query the precision capabilities of this backend.
    fn precision_caps(&self) -> PrecisionCaps;
}

pub enum NpuBackend {
    Stub(StubNpu),
    Rk3588(Rk3588Npu),
    Rk3588s(Rk3588sNpu),
    Hailo(HailoNpu),
    EthosU(EthosUNpu),
    Nvidia(NvidiaNpu),
    TiTidl(TiTidlNpu),
    VendorFirmware(VendorFirmwareNpu),
    Intel(IntelNpu),
    AmdXdna(AmdXdnaNpu),
    OpenVta(OpenVtaNpu),
    CoralEdgeTpu(CoralEdgeTpuNpu),
}

impl NpuBackend {
    pub fn auto_select() -> Self {
        // Each NPU variant is tried only when the compile-time feature flag is
        // set (explicit opt-in).  The runtime MMIO probe is a confirmation
        // step — it validates that the device actually responds at the expected
        // base address before committing to the driver.  Probing is NOT done
        // without the feature flag because bare-metal SoC addresses vary widely
        // and an absent device may generate a Synchronous External Abort rather
        // than returning the all-ones bus sentinel.

        // Real rk3588 silicon: select by FEATURE FLAG with NO MMIO read.
        // `runtime_probe_available` deliberately refuses the high-MMIO band
        // (addr >= 0x8000_0000 → None) because a boot-time read at
        // 0xFDAB_0000 is a fatal Synchronous External Abort — which meant
        // the probe-gated branches below could NEVER select the rk3588
        // backends on real silicon and the LLM engine silently ran with
        // backend=Stub: zero matvec offloads while `npu int8-sweep`
        // (which constructs the device directly) passed 28/28
        // (board-diagnosed 2026-07-04).  The constructors are pure struct
        // literals (no MMIO), and every runtime dispatch failure already
        // falls back to CPU per matvec, so committing to the driver here is
        // safe even if the NPU is unpowered — the first dispatch just
        // returns Err and increments cpu_fallbacks.
        #[cfg(feature = "soc-rk3588")]
        {
            if memory::ENABLE_RK3588S_NPU_PROBE {
                return Self::Rk3588s(Rk3588sNpu::new());
            }
            if memory::ENABLE_RK3588_NPU_PROBE {
                return Self::Rk3588(Rk3588Npu::new());
            }
        }

        if memory::ENABLE_RK3588_NPU_PROBE && runtime_probe_available(memory::RK3588_NPU_MMIO_BASE)
        {
            let mut backend = Rk3588Npu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::Rk3588(backend);
            }
        }

        if memory::ENABLE_RK3588S_NPU_PROBE
            && runtime_probe_available(memory::RK3588S_NPU_MMIO_BASE)
        {
            let mut backend = Rk3588sNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::Rk3588s(backend);
            }
        }

        if memory::ENABLE_HAILO_NPU_PROBE && runtime_probe_available(memory::HAILO_NPU_MMIO_BASE) {
            let mut backend = HailoNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::Hailo(backend);
            }
        }

        if memory::ENABLE_ETHOSU_NPU_PROBE && runtime_probe_available(memory::ETHOSU_NPU_MMIO_BASE)
        {
            let mut backend = EthosUNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::EthosU(backend);
            }
        }

        if memory::ENABLE_NVIDIA_NPU_PROBE
            && runtime_probe_available(memory::NVIDIA_NVDLA_MMIO_BASE)
        {
            let mut backend = NvidiaNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::Nvidia(backend);
            }
        }

        if memory::ENABLE_TI_TIDL_NPU_PROBE && runtime_probe_available(memory::TI_TIDL_MMIO_BASE) {
            let mut backend = TiTidlNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::TiTidl(backend);
            }
        }

        if memory::ENABLE_VENDOR_FW_NPU_PROBE
            && runtime_probe_available(memory::VENDOR_FW_MAILBOX_BASE)
        {
            let mut backend = VendorFirmwareNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::VendorFirmware(backend);
            }
        }

        // Intel VPU and AMD XDNA are PCIe endpoints; run discovery once
        // (gated off under hvf-runtime where ECAM is unsafe) before the
        // generic MMIO probe so the runtime BAR0 from the bus enumerator
        // takes priority over the AArch64 placeholder constant.
        #[cfg(not(feature = "hvf-runtime"))]
        if memory::ENABLE_INTEL_NPU_PROBE || memory::ENABLE_AMD_XDNA_NPU_PROBE {
            let _ = discover_pcie_npus();
        }

        if memory::ENABLE_INTEL_NPU_PROBE {
            let base = match RESOLVED_INTEL_NPU_BAR.load(Ordering::Acquire) {
                0 => memory::INTEL_NPU_MMIO_BASE,
                bar => bar,
            };
            if runtime_probe_available(base) {
                let mut backend = IntelNpu::new();
                if matches!(
                    backend.probe(),
                    NpuState::Ready | NpuState::Busy | NpuState::Fault
                ) {
                    return Self::Intel(backend);
                }
            }
        }

        if memory::ENABLE_AMD_XDNA_NPU_PROBE {
            let base = match RESOLVED_AMD_XDNA_BAR.load(Ordering::Acquire) {
                0 => memory::AMD_XDNA_NPU_MMIO_BASE,
                bar => bar,
            };
            if runtime_probe_available(base) {
                let mut backend = AmdXdnaNpu::new();
                if matches!(
                    backend.probe(),
                    NpuState::Ready | NpuState::Busy | NpuState::Fault
                ) {
                    return Self::AmdXdna(backend);
                }
            }
        }

        if memory::ENABLE_CORAL_NPU_PROBE {
            let base = match RESOLVED_CORAL_BAR.load(Ordering::Acquire) {
                0 => memory::CORAL_EDGE_TPU_MMIO_BASE,
                bar => bar,
            };
            if runtime_probe_available(base) {
                let mut backend = CoralEdgeTpuNpu::new();
                if matches!(
                    backend.probe(),
                    NpuState::Ready | NpuState::Busy | NpuState::Fault
                ) {
                    return Self::CoralEdgeTpu(backend);
                }
            }
        }

        if memory::ENABLE_OPEN_VTA_NPU_PROBE
            && runtime_probe_available(memory::OPEN_VTA_NPU_MMIO_BASE)
        {
            let mut backend = OpenVtaNpu::new();
            if matches!(
                backend.probe(),
                NpuState::Ready | NpuState::Busy | NpuState::Fault
            ) {
                return Self::OpenVta(backend);
            }
        }

        Self::Stub(StubNpu::new())
    }

    #[allow(dead_code)]
    pub fn backend_name(&self) -> &'static str {
        match self {
            Self::Stub(_) => "stub",
            Self::Rk3588(_) => "rk3588-mmio",
            Self::Rk3588s(_) => "rk3588s-mmio",
            Self::Hailo(_) => "hailo-mmio-bridge",
            Self::EthosU(_) => "ethos-u-mmio",
            Self::Nvidia(_) => "nvidia-nvdla-mmio",
            Self::TiTidl(_) => "ti-tidl-c7x-mma",
            Self::VendorFirmware(_) => "vendor-fw-mailbox",
            Self::Intel(_) => "intel-vpu-mmio",
            Self::AmdXdna(_) => "amd-xdna-mmio",
            Self::OpenVta(_) => "open-vta-mmio",
            Self::CoralEdgeTpu(_) => "coral-edge-tpu-mmio",
        }
    }

    /// Returns true when this backend can run matvec operations on real
    /// silicon (or a firmware coprocessor) rather than CPU emulation.
    /// Callers use this to decide whether to PREFER the NPU dispatch
    /// path over CPU SDOT — under the Stub backend the round-trip
    /// through fp16 conversion + abstract dot-product is strictly
    /// slower than direct CPU SDOT, so we want CPU first for Stub.
    /// For every other backend (real hardware MMIO or vendor-firmware
    /// mailbox), the NPU path is the right default — it either
    /// actually accelerates on silicon, or returns Err and lets us
    /// fall back to CPU SDOT with one mispredicted dispatch.
    pub fn is_hardware_accelerated(&self) -> bool {
        !matches!(self, Self::Stub(_))
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Stub(_) => "stub",
            Self::Rk3588(_) => "rk3588",
            Self::Rk3588s(_) => "rk3588s",
            Self::Hailo(_) => "hailo",
            Self::EthosU(_) => "ethos-u",
            Self::Nvidia(_) => "nvidia",
            Self::TiTidl(_) => "ti-tidl",
            Self::VendorFirmware(_) => "vendor-firmware",
            Self::Intel(_) => "intel-vpu",
            Self::AmdXdna(_) => "amd-xdna",
            Self::OpenVta(_) => "open-vta",
            Self::CoralEdgeTpu(_) => "coral-edge-tpu",
        }
    }

    /// Poll the active backend for a completed inference job and update the
    /// global telemetry atomics in `kernel::metrics`.
    ///
    /// Call this from the scheduler tick or the NPU IRQ bottom-half.
    pub fn poll_and_update_metrics(&mut self) {
        if let Ok(Some(resp)) = self.poll_complete() {
            // A job finished; record it and discard the response value
            // (callers that need the result should call poll_complete directly).
            crate::kernel::metrics::record_npu_job();
            let _ = resp;
        }
        // Sample whether a real backend is active (non-Stub counts as busy).
        let busy = !matches!(self, Self::Stub(_));
        crate::kernel::metrics::record_npu_sample(busy);
    }

    pub fn llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        request.validate()?;
        match self {
            Self::Stub(_) => {
                emulate_llm_q4_matvec(request)?;
                Ok(LlmOffloadMode::Emulated)
            }
            Self::VendorFirmware(device) => device.run_llm_q4_matvec(request),
            // RKNPU2 hardware dispatch (Orange Pi 5 / RK3588 family).
            // Programs the matvec parameters into the documented MMIO
            // register set and waits for the NPU's STATUS_DONE.  Falls
            // back via Err when no compatible firmware/microcode is
            // loaded into the NPU's local SRAM — caller (matvec_q4)
            // then runs the CPU SDOT path.
            Self::Rk3588(device) => device.run_llm_q4_matvec(request),
            Self::Rk3588s(device) => device.run_llm_q4_matvec(request),
            // Remaining hardware backends are not yet wired for the
            // per-matvec dispatch protocol.  Each has full submit/poll
            // plumbing for whole-model inference (the InferenceRequest
            // path), but the per-tile matvec offload is the additional
            // implementation work tracked in the project plan.  Err()
            // here is the correct behavior — the caller's CPU SDOT
            // fallback handles the matvec.
            Self::Hailo(_) | Self::EthosU(_) | Self::Nvidia(_) | Self::TiTidl(_) => Err(()),
            // Intel VPU / AMD XDNA per-matvec offload: a Q4 matvec command
            // descriptor is built and submitted via the device's MMIO
            // command queue.  Returns Err() when STATUS_FAULT is raised
            // (no firmware microcode loaded for the Q4 opcode) so the
            // caller falls back to CPU SDOT.
            Self::Intel(device) => device.run_llm_q4_matvec(request),
            Self::AmdXdna(device) => device.run_llm_q4_matvec(request),
            // Open-source VTA: builds a documented 6-instruction stream
            // (LOAD uops/wgts/inp → GEMM → STORE → FINISH) and submits
            // via VTA_FETCH_INSN_BAR.  Geometry gate: only matvecs that
            // fit in VTA's per-tile SRAM dispatch; larger ones Err so
            // the caller falls back to CPU SDOT.
            Self::OpenVta(device) => device.run_llm_q4_matvec(request),
            // Coral Edge TPU: per-matvec offload uses the documented APEX
            // instruction-stream protocol.  Err on firmware-absent.
            Self::CoralEdgeTpu(device) => device.run_llm_q4_matvec(request),
        }
    }

    /// INT8 (w8a8) per-matvec offload. Only the RKNPU2 silicon variants
    /// execute it today (mode 2); every other backend returns Err so the
    /// caller falls back to CPU SDOT. Mirrors the dispatch shape of
    /// `llm_q4_matvec`; an INT4 route would slot in the same way.
    pub fn llm_int8_matvec(
        &mut self,
        req: &mut LlmInt8MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        // Accumulate wall-clock ticks spent in the NPU dispatch (reset +
        // weight/input/output sync + submit + poll) so `npu status` can show
        // how much of a token's time is genuinely NPU-bound vs CPU-side work
        // (attention/softmax/sampling that never offloads).  Compare
        // npu_us_total against the token wall-clock to know whether multi-core
        // (which only speeds the NPU compute/DMA) is the right next lever.
        let start = crate::arch::aarch64::counter_value();
        let r = match self {
            Self::Rk3588(device) => device.run_llm_int8_matvec(req),
            Self::Rk3588s(device) => device.run_llm_int8_matvec(req),
            _ => Err(()),
        };
        let end = crate::arch::aarch64::counter_value();
        NPU_DISPATCH_TICKS.fetch_add(
            end.wrapping_sub(start),
            core::sync::atomic::Ordering::Relaxed,
        );
        r
    }

    /// Stacked INT8 offload: N same-geometry matvecs against N staged
    /// weight buffers in waves of three cores (2026-11-15, `MoE` experts).
    /// Only the RKNPU2 silicon variants execute it; every other backend
    /// returns Err so the caller keeps its per-task path.
    pub fn llm_int8_stack(
        &mut self,
        req: &mut LlmInt8StackRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        let start = crate::arch::aarch64::counter_value();
        let r = match self {
            Self::Rk3588(device) => device.run_llm_int8_stack(req),
            Self::Rk3588s(device) => device.run_llm_int8_stack(req),
            _ => Err(()),
        };
        NPU_DISPATCH_TICKS.fetch_add(
            crate::arch::aarch64::counter_value().wrapping_sub(start),
            core::sync::atomic::Ordering::Relaxed,
        );
        r
    }

    /// Batched (M>1) INT8 prefill-GEMM offload — the M-aware fork of
    /// `llm_int8_matvec` (`docs/npu/BATCHED_PREFILL_GEMM.md` section 4,
    /// 2026-10-06).  Only the RKNPU2 silicon variants execute it; every
    /// other backend returns Err so the engine's tile loop falls back to
    /// the byte-identical M=1 GEMV path.
    pub fn llm_int8_matvec_batched(
        &mut self,
        req: &mut LlmInt8MatVecBatchedRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        let start = crate::arch::aarch64::counter_value();
        let r = match self {
            Self::Rk3588(device) => device.run_llm_int8_matvec_batched(req),
            Self::Rk3588s(device) => device.run_llm_int8_matvec_batched(req),
            _ => Err(()),
        };
        let end = crate::arch::aarch64::counter_value();
        NPU_DISPATCH_TICKS.fetch_add(
            end.wrapping_sub(start),
            core::sync::atomic::Ordering::Relaxed,
        );
        r
    }
    pub fn llm_int4_matvec(
        &mut self,
        req: &mut LlmInt4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        match self {
            Self::Rk3588(device) => device.run_llm_int4_matvec(req),
            Self::Rk3588s(device) => device.run_llm_int4_matvec(req),
            _ => Err(()),
        }
    }

    /// W4A4 (INT4×INT4→INT16, mode 10) offload via the GENERATED-regcmd path —
    /// no captured blob needed. Only the RKNPU2 silicon variants execute it;
    /// every other backend returns Err so the caller falls back to INT8 / CPU.
    pub fn llm_int4_native_w4a4_matvec(
        &mut self,
        req: &mut LlmInt4NativeW4A4Request<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        let start = crate::arch::aarch64::counter_value();
        let r = match self {
            #[cfg(feature = "soc-rk3588")]
            Self::Rk3588(_) | Self::Rk3588s(_) => run_llm_int4_native_w4a4_matvec(req),
            #[cfg(not(feature = "soc-rk3588"))]
            Self::Rk3588(_) | Self::Rk3588s(_) => Err(()),
            _ => Err(()),
        };
        NPU_DISPATCH_TICKS.fetch_add(
            crate::arch::aarch64::counter_value().wrapping_sub(start),
            core::sync::atomic::Ordering::Relaxed,
        );
        r
    }
}

// ---------------------------------------------------------------------------
// Global NpuBackend singleton
// ---------------------------------------------------------------------------
//
// Cross-cutting consumers (the ONNX path, the LLM engine, the agent runtime)
// must share a single backend so that hardware queue state, in-flight job IDs,
// and the mailbox lock all stay consistent.  Minting fresh
// `NpuBackend::auto_select()` instances at each call site re-runs probes and
// races queue state against an existing in-flight job.
//
// We use a hand-rolled `Once + Mutex` because the kernel does not pull in the
// `spin` crate.  `BACKEND_INIT_STATE` is a 3-state machine:
//   0 = uninitialised, 1 = initialising, 2 = ready.
// `BACKEND_LOCK` then guards mutable access to the backend.
// ---------------------------------------------------------------------------

const BACKEND_UNINIT: u8 = 0;
const BACKEND_INITIALIZING: u8 = 1;
const BACKEND_READY: u8 = 2;

static BACKEND_INIT_STATE: AtomicU8 = AtomicU8::new(BACKEND_UNINIT);
static BACKEND_LOCK: AtomicBool = AtomicBool::new(false);
// SAFETY: only mutated by `with_global_backend` while holding `BACKEND_LOCK`,
// and only after `BACKEND_INIT_STATE` reaches `BACKEND_READY`.
static mut GLOBAL_BACKEND: MaybeUninit<NpuBackend> = MaybeUninit::uninit();

fn ensure_global_backend_initialized() {
    loop {
        match BACKEND_INIT_STATE.load(Ordering::Acquire) {
            BACKEND_READY => return,
            BACKEND_UNINIT => {
                if BACKEND_INIT_STATE
                    .compare_exchange(
                        BACKEND_UNINIT,
                        BACKEND_INITIALIZING,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    let selected = NpuBackend::auto_select();
                    // SAFETY: this branch runs exactly once thanks to the
                    // cmpxchg above; no other thread observes the slot until
                    // we publish BACKEND_READY.
                    unsafe {
                        (*core::ptr::addr_of_mut!(GLOBAL_BACKEND)).write(selected);
                    }
                    BACKEND_INIT_STATE.store(BACKEND_READY, Ordering::Release);
                    return;
                }
                // Lost the race; loop and observe the winning state.
            }
            _ => {
                // INITIALIZING — another core is publishing.  Spin briefly.
                core::hint::spin_loop();
            }
        }
    }
}

/// Run a closure against the process-wide NPU backend, lazily initialised on
/// first use via `NpuBackend::auto_select()`.  Returns the closure's result.
///
/// Callers MUST keep the closure short and non-blocking — the backend lock is
/// held for the whole call so a long-running closure stalls every other
/// inference path that shares this singleton (ONNX, agent runtime, ...).
pub fn with_global_backend<R>(f: impl FnOnce(&mut NpuBackend) -> R) -> R {
    ensure_global_backend_initialized();

    // Acquire the backend lock (cooperative spin: short critical section).
    while BACKEND_LOCK
        .compare_exchange_weak(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        core::hint::spin_loop();
    }

    // SAFETY: the cmpxchg above made us the unique holder of `GLOBAL_BACKEND`
    // for the duration of this call; init guard guarantees the slot is
    // initialised.
    let result = unsafe {
        let slot = core::ptr::addr_of_mut!(GLOBAL_BACKEND);
        let backend: &mut NpuBackend = (*slot).assume_init_mut();
        f(backend)
    };

    BACKEND_LOCK.store(false, Ordering::Release);
    result
}

pub struct BackendBootInfo {
    pub kind: &'static str,
    pub hw_accel: bool,
    pub int8_blobs: usize,
    pub stub_blobs: usize,
}

/// Initialize the process-wide NPU backend at boot and return a snapshot for
/// boot logging. Calling this early means the first LLM token pays no probe
/// cost and the boot log reflects the actual selected backend.
pub fn init_global_backend() -> BackendBootInfo {
    with_global_backend(|b| BackendBootInfo {
        kind: b.kind_label(),
        hw_accel: b.is_hardware_accelerated(),
        int8_blobs: rknpu2_matvec_int8_blob_count(),
        stub_blobs: rknpu2_matvec_stub_count(),
    })
}

pub fn signal_irq_completion() {
    NPU_IRQ_PENDING.store(true, Ordering::Release);
    // Wake any cores currently parked in `WFE` waiting on NPU completion
    // (e.g. the polling loop in `kernel::onnx::run_model_bytes`).
    crate::arch::aarch64::signal_event();
}

pub fn telemetry() -> NpuTelemetry {
    NpuTelemetry {
        queue_depth: NPU_QUEUE_DEPTH_METRIC.load(Ordering::Acquire),
        queue_drops: NPU_QUEUE_DROP_COUNT.load(Ordering::Acquire),
        inflight_job_id: NPU_INFLIGHT_JOB_ID.load(Ordering::Acquire),
    }
}

pub fn irq_completion_pending() -> bool {
    NPU_IRQ_PENDING.load(Ordering::Acquire)
}

pub fn handle_mmio_irq() {
    signal_irq_completion();
    // Forward to the RKNPU2 module's ISR hook for any registered
    // RKNPU base.  Today we only target core 0 (memory::RK3588_NPU_MMIO_BASE);
    // when multi-core dispatch lands, this becomes a loop over the
    // assigned core bases.  On boards without RKNPU2 in the memory
    // map, isr_handle reads INT_RAW_STATUS at the address and finds
    // 0 — no harm done.
    crate::drivers::rknpu::irq::isr_handle(memory::RK3588_NPU_MMIO_BASE);
}

/// Called from the GIC / top-level interrupt dispatcher when the NPU IRQ fires.
///
/// This is the interrupt handler entry point.  It latches `NPU_IRQ_PENDING`
/// so that the next call to `NpuBackend::poll_complete` (or
/// `poll_and_update_metrics`) picks up the completion without needing to
/// spin on the status register.
pub fn on_npu_irq() {
    NPU_IRQ_PENDING.store(true, Ordering::Release);
}

/// Register the NPU IRQ with the interrupt controller.
///
/// Enables `NPU_IRQ_ID` (29) in the GIC distributor with `NPU_IRQ_PRIORITY`
/// so the CPU interface will forward the interrupt to the core.  Call this
/// once during driver initialisation, after `gic::init_distributor()` and
/// `gic::init_cpu_interface()` have been called.
pub fn register_irq_handler() {
    crate::drivers::gic::enable_irq(NPU_IRQ_ID, NPU_IRQ_PRIORITY);
}

impl NpuDevice for NpuBackend {
    fn probe(&mut self) -> NpuState {
        match self {
            Self::Stub(device) => device.probe(),
            Self::Rk3588(device) => device.probe(),
            Self::Rk3588s(device) => device.probe(),
            Self::Hailo(device) => device.probe(),
            Self::EthosU(device) => device.probe(),
            Self::Nvidia(device) => device.probe(),
            Self::TiTidl(device) => device.probe(),
            Self::VendorFirmware(device) => device.probe(),
            Self::Intel(device) => device.probe(),
            Self::AmdXdna(device) => device.probe(),
            Self::OpenVta(device) => device.probe(),
            Self::CoralEdgeTpu(device) => device.probe(),
        }
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        match self {
            Self::Stub(device) => device.submit(request),
            Self::Rk3588(device) => device.submit(request),
            Self::Rk3588s(device) => device.submit(request),
            Self::Hailo(device) => device.submit(request),
            Self::EthosU(device) => device.submit(request),
            Self::Nvidia(device) => device.submit(request),
            Self::TiTidl(device) => device.submit(request),
            Self::VendorFirmware(device) => device.submit(request),
            Self::Intel(device) => device.submit(request),
            Self::AmdXdna(device) => device.submit(request),
            Self::OpenVta(device) => device.submit(request),
            Self::CoralEdgeTpu(device) => device.submit(request),
        }
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        match self {
            Self::Stub(device) => device.poll_complete(),
            Self::Rk3588(device) => device.poll_complete(),
            Self::Rk3588s(device) => device.poll_complete(),
            Self::Hailo(device) => device.poll_complete(),
            Self::EthosU(device) => device.poll_complete(),
            Self::Nvidia(device) => device.poll_complete(),
            Self::TiTidl(device) => device.poll_complete(),
            Self::VendorFirmware(device) => device.poll_complete(),
            Self::Intel(device) => device.poll_complete(),
            Self::AmdXdna(device) => device.poll_complete(),
            Self::OpenVta(device) => device.poll_complete(),
            Self::CoralEdgeTpu(device) => device.poll_complete(),
        }
    }

    fn precision_caps(&self) -> PrecisionCaps {
        match self {
            Self::Stub(device) => device.precision_caps(),
            Self::Rk3588(device) => device.precision_caps(),
            Self::Rk3588s(device) => device.precision_caps(),
            Self::Hailo(device) => device.precision_caps(),
            Self::EthosU(device) => device.precision_caps(),
            Self::Nvidia(device) => device.precision_caps(),
            Self::TiTidl(device) => device.precision_caps(),
            Self::VendorFirmware(device) => device.precision_caps(),
            Self::Intel(device) => device.precision_caps(),
            Self::AmdXdna(device) => device.precision_caps(),
            Self::OpenVta(device) => device.precision_caps(),
            Self::CoralEdgeTpu(device) => device.precision_caps(),
        }
    }
}

pub struct StubNpu {
    queue: [Option<u32>; NPU_QUEUE_DEPTH],
    head: usize,
    len: usize,
}

impl StubNpu {
    pub const fn new() -> Self {
        Self {
            queue: [None; NPU_QUEUE_DEPTH],
            head: 0,
            len: 0,
        }
    }

    fn enqueue(&mut self, job_id: u32) -> Result<(), ()> {
        if self.len >= NPU_QUEUE_DEPTH {
            NPU_QUEUE_DROP_COUNT.fetch_add(1, Ordering::AcqRel);
            return Err(());
        }
        let tail = (self.head + self.len) % NPU_QUEUE_DEPTH;
        self.queue[tail] = Some(job_id);
        self.len += 1;
        NPU_QUEUE_DEPTH_METRIC.store(self.len as u32, Ordering::Release);
        Ok(())
    }

    fn dequeue(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let value = self.queue[self.head].take();
        self.head = (self.head + 1) % NPU_QUEUE_DEPTH;
        self.len -= 1;
        NPU_QUEUE_DEPTH_METRIC.store(self.len as u32, Ordering::Release);
        value
    }
}

impl NpuDevice for StubNpu {
    fn probe(&mut self) -> NpuState {
        NpuState::Unsupported
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        if request.model_id.is_empty() || request.input.is_empty() {
            return Err(());
        }

        let job_id = NEXT_JOB_ID.fetch_add(1, Ordering::AcqRel);
        self.enqueue(job_id)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        if let Some(job_id) = self.dequeue() {
            NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
            Ok(Some(InferenceResponse {
                job_id,
                output_len: 1,
            }))
        } else {
            NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
            Ok(None)
        }
    }

    fn precision_caps(&self) -> PrecisionCaps {
        // Stub emulates all precisions in software.
        PrecisionCaps::ALL
    }
}

#[derive(Copy, Clone)]
struct JobSlot {
    job_id: u32,
    model_ptr: u32,
    input_ptr: u32,
    input_len: u32,
    precision: TensorPrecision,
}

#[derive(Copy, Clone)]
struct MmioRegisterMap {
    base: usize,
    reg_id: usize,
    reg_control: usize,
    reg_status: usize,
    reg_model_ptr: usize,
    reg_input_ptr: usize,
    reg_input_len: usize,
    reg_output_len: usize,
    /// Precision configuration register (0 = no hardware precision register).
    ///
    /// When non-zero, the driver writes a 12-bit encoded value before each
    /// dispatch: `[11:8] output_dtype | [7:4] weight_dtype | [3:0] input_dtype`
    /// where each 4-bit field maps to `TensorDataType::to_hw_code()`.
    reg_precision: usize,
    expected_id: Option<u32>,
    ctrl_start: u32,
    status_ready: u32,
    status_busy: u32,
    status_done: u32,
    status_fault: u32,
    /// Hardware-supported data types for this backend.
    precision_caps: PrecisionCaps,
}

struct MmioNpuCore {
    map: MmioRegisterMap,
    queue: [Option<JobSlot>; NPU_QUEUE_DEPTH],
    head: usize,
    len: usize,
    in_flight: Option<JobSlot>,
}

impl MmioNpuCore {
    const fn new(map: MmioRegisterMap) -> Self {
        Self {
            map,
            queue: [None; NPU_QUEUE_DEPTH],
            head: 0,
            len: 0,
            in_flight: None,
        }
    }

    fn reg32(&self, offset: usize) -> *mut u32 {
        (self.map.base + offset) as *mut u32
    }

    fn read_reg(&self, offset: usize) -> u32 {
        // Safety: `self.map.base` is the NPU MMIO base for this backend; `offset` is
        // within the device register map; volatile prevents the read from being optimized away.
        unsafe { self.reg32(offset).read_volatile() }
    }

    fn write_reg(&self, offset: usize, value: u32) {
        // Safety: `self.map.base` is the NPU MMIO base for this backend; `offset` is
        // within the device register map; single-threaded cooperative kernel prevents
        // concurrent access.
        unsafe {
            self.reg32(offset).write_volatile(value);
        }
    }

    fn enqueue(&mut self, slot: JobSlot) -> Result<(), ()> {
        if self.len >= NPU_QUEUE_DEPTH {
            NPU_QUEUE_DROP_COUNT.fetch_add(1, Ordering::AcqRel);
            return Err(());
        }
        let tail = (self.head + self.len) % NPU_QUEUE_DEPTH;
        self.queue[tail] = Some(slot);
        self.len += 1;
        NPU_QUEUE_DEPTH_METRIC.store(self.len as u32, Ordering::Release);
        Ok(())
    }

    fn dequeue(&mut self) -> Option<JobSlot> {
        if self.len == 0 {
            return None;
        }
        let value = self.queue[self.head].take();
        self.head = (self.head + 1) % NPU_QUEUE_DEPTH;
        self.len -= 1;
        NPU_QUEUE_DEPTH_METRIC.store(self.len as u32, Ordering::Release);
        value
    }

    fn try_dispatch_next(&mut self) {
        if self.in_flight.is_some() {
            return;
        }

        let status = self.read_reg(self.map.reg_status);
        if status & self.map.status_fault != 0 || status & self.map.status_ready == 0 {
            return;
        }

        if let Some(slot) = self.dequeue() {
            self.write_reg(self.map.reg_model_ptr, slot.model_ptr);
            self.write_reg(self.map.reg_input_ptr, slot.input_ptr);
            self.write_reg(self.map.reg_input_len, slot.input_len);
            // Program per-inference precision before starting execution.
            if self.map.reg_precision != 0 {
                self.write_reg(self.map.reg_precision, slot.precision.to_hw_reg());
            }
            self.write_reg(self.map.reg_control, self.map.ctrl_start);
            self.in_flight = Some(slot);
            NPU_INFLIGHT_JOB_ID.store(slot.job_id, Ordering::Release);
            NPU_IRQ_PENDING.store(false, Ordering::Release);
        }
    }

    fn probe(&mut self) -> NpuState {
        let id = self.read_reg(self.map.reg_id);
        LAST_NPU_ID.store(id, Ordering::Release);
        // 0 / all-ones = no device (unpowered, or QEMU which soc-rk3588 already excludes).
        if id == 0 || id == 0xFFFF_FFFF {
            return NpuState::Unsupported;
        }
        // Present. If an expected ID was set and differs, the placeholder is wrong —
        // proceed anyway (don't hard-fail) so a powered NPU activates; the real ID is
        // retained in LAST_NPU_ID for correcting the constant.
        let status = self.read_reg(self.map.reg_status);
        if status & self.map.status_fault != 0 {
            NpuState::Fault
        } else if status & self.map.status_busy != 0 {
            NpuState::Busy
        } else if status & self.map.status_ready != 0 {
            NpuState::Ready
        } else {
            // Present but no ready bit yet — treat as Ready-to-accept on RK3588 (the
            // status-bit map is itself a placeholder; conservative Busy would mask a
            // working device). Report Busy only if the device is actively running.
            NpuState::Ready
        }
    }

    // 2026-10-29 (IEC 62304 §5.5.2): by-value `InferenceRequest` is mandated
    // by the `NpuBackend::submit` trait signature shared by all backends.
    #[allow(clippy::needless_pass_by_value)]
    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        if request.model_id.is_empty() || request.input.is_empty() {
            return Err(());
        }

        let model_ptr = request.model_id.as_ptr() as usize;
        let input_ptr = request.input.as_ptr() as usize;
        let input_len = request.input.len();

        if model_ptr > u32::MAX as usize
            || input_ptr > u32::MAX as usize
            || input_len > u32::MAX as usize
        {
            return Err(());
        }

        // Validate that the requested precision is supported by this backend.
        let prec = request.precision;
        let caps = self.map.precision_caps;
        if !caps.supports(prec.input) || !caps.supports(prec.weight) || !caps.supports(prec.output)
        {
            return Err(());
        }

        let job_id = NEXT_JOB_ID.fetch_add(1, Ordering::AcqRel);
        let slot = JobSlot {
            job_id,
            model_ptr: model_ptr as u32,
            input_ptr: input_ptr as u32,
            input_len: input_len as u32,
            precision: prec,
        };

        self.enqueue(slot)?;
        self.try_dispatch_next();
        Ok(())
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        let status = self.read_reg(self.map.reg_status);
        if status & self.map.status_fault != 0 {
            self.in_flight = None;
            NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
            return Err(());
        }

        if self.in_flight.is_none() {
            self.try_dispatch_next();
            return Ok(None);
        }

        // Only treat the latched IRQ as a completion when STATUS actually
        // reports DONE.  A latched IRQ without DONE is a stale interrupt
        // (cross-backend signal, or the previous job's IRQ being read after
        // a re-arm).  Clear the latch and report "still busy" instead of
        // phantom-completing the in-flight job.
        let irq_latched = NPU_IRQ_PENDING.load(Ordering::Acquire);
        let done = status & self.map.status_done != 0;
        if done {
            let output_len = self.read_reg(self.map.reg_output_len) as usize;
            let job_id = self.in_flight.take().map_or(0, |slot| slot.job_id);
            NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
            NPU_IRQ_PENDING.store(false, Ordering::Release);
            self.try_dispatch_next();
            Ok(Some(InferenceResponse {
                job_id: if job_id == 0 { 1 } else { job_id },
                output_len,
            }))
        } else {
            if irq_latched {
                // Stale IRQ — drop it without completing the job.
                NPU_IRQ_PENDING.store(false, Ordering::Release);
            }
            Ok(None)
        }
    }

    /// Per-tile Q4 matvec dispatch over the generic `MmioRegisterMap` path.
    ///
    /// Builds an `LlmQ4MatVecDescriptor`, parks it in the DMA-coherent
    /// descriptor slot pool, writes its physical address into the device's
    /// `reg_model_ptr`, programs the input pointer / length / precision
    /// registers, asserts `ctrl_start`, and polls until `STATUS_DONE` or
    /// `STATUS_FAULT`.  Used by `IntelNpu`, `AmdXdnaNpu`, and
    /// `CoralEdgeTpuNpu` — backends whose silicon expects a Q4 matvec
    /// command descriptor at the standard model-ptr offset.
    ///
    /// **Contract.** Returns `Err(())` when:
    ///   * The standard submit/poll queue is mid-job (we don't clobber
    ///     in-flight registers — caller falls back to CPU SDOT).
    ///   * `reg_status` reports FAULT or is not READY.
    ///   * Precision capabilities don't cover Q4 + FP16.
    ///   * No descriptor slot is free (host-side back-pressure).
    ///   * Device fails to retire the job inside the 256-poll budget.
    ///
    /// **Firmware activation.** Devices without a Q4 matvec microcode
    /// loaded will raise `STATUS_FAULT` on the first poll — that's the
    /// expected outcome on a stock device.  Per-vendor microcode loading
    /// is tracked as separate follow-up work (vendor toolchains produce
    /// the microcode binary that interprets the descriptor at `model_ptr`).
    fn run_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        request.validate()?;
        let precision = LLM_Q4_FP16_PRECISION;
        let caps = self.map.precision_caps;
        if !caps.supports(precision.input)
            || !caps.supports(precision.weight)
            || !caps.supports(precision.output)
        {
            return Err(());
        }

        // Don't race the async submit/poll path.  If the standard queue
        // has a job in flight, MMIO state belongs to it.
        if self.in_flight.is_some() {
            return Err(());
        }

        let descriptor = request.descriptor()?;
        let input_ptr_usize = request.input_fp16.as_ptr() as usize;
        let output_ptr_usize = request.output_fp16.as_mut_ptr() as usize;
        let input_byte_len = request.cols.checked_mul(2).ok_or(())?;
        let output_byte_len = request.row_count.checked_mul(2).ok_or(())?;
        let input_pa = kernel_va_to_pa_u32(input_ptr_usize).ok_or(())?;
        if input_byte_len > u32::MAX as usize || output_byte_len > u32::MAX as usize {
            return Err(());
        }

        let status = self.read_reg(self.map.reg_status);
        if status & self.map.status_fault != 0 || status & self.map.status_ready == 0 {
            return Err(());
        }

        let job_id = alloc_job_id();
        let (slot_idx, descriptor_pa) = descriptor_slot_acquire(descriptor, job_id)?;

        // Push the FP16 input vector to the Point of Coherency so the
        // device sees the latest CPU stores.  SAFETY: 1:1 EL1 mapping;
        // the buffer outlives this function (caller-provided slice).
        unsafe {
            cache_clean_range(input_ptr_usize, input_byte_len);
        }

        self.write_reg(self.map.reg_model_ptr, descriptor_pa);
        self.write_reg(self.map.reg_input_ptr, input_pa);
        self.write_reg(self.map.reg_input_len, input_byte_len as u32);
        if self.map.reg_precision != 0 {
            self.write_reg(self.map.reg_precision, precision.to_hw_reg());
        }
        self.write_reg(self.map.reg_control, self.map.ctrl_start);
        NPU_INFLIGHT_JOB_ID.store(job_id, Ordering::Release);
        NPU_IRQ_PENDING.store(false, Ordering::Release);

        for _ in 0..256 {
            let s = self.read_reg(self.map.reg_status);
            if s & self.map.status_fault != 0 {
                descriptor_slot_release_by_index(slot_idx);
                NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
                return Err(());
            }
            if s & self.map.status_done != 0 {
                descriptor_slot_release_by_index(slot_idx);
                NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
                // Pull the FP16 output back from the device — SAFETY:
                // 1:1 EL1 mapping, caller-owned slice.
                unsafe {
                    cache_invalidate_range(output_ptr_usize, output_byte_len);
                }
                return Ok(LlmOffloadMode::Hardware);
            }
            crate::arch::aarch64::wait_for_event();
        }

        // Timed out — release slot and surface failure so the caller
        // falls back to CPU SDOT.
        descriptor_slot_release_by_index(slot_idx);
        NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
        Err(())
    }
}

pub struct Rk3588Npu {
    core: MmioNpuCore,
}

impl Rk3588Npu {
    // Rockchip RK3588 RKNN NPU register offsets (core 0 at FDAB_0000).
    // Source: Rockchip RK3588 TRM — NPU CRU / RKNN register map.
    //
    // 0x0000 — NPU_ID:         hardware version / core identification
    // 0x0004 — NPU_PC_CTRL:    program-counter / dispatch control
    // 0x0010 — NPU_STATUS:     core status (ready / busy / done / fault)
    // 0x0020 — NPU_BADDR_CMD:  base address of command (model) buffer
    // 0x0028 — NPU_BADDR_SRC:  base address of source (input) tensor
    // 0x0030 — NPU_SRC_LEN:    source tensor byte length
    // 0x0038 — NPU_DST_LEN:    destination (output) tensor byte length
    //
    // Status register bits:
    //   [0] IDLE — core is idle and ready to accept work
    //   [1] RUNNING — inference in progress
    //   [4] DONE — last job completed normally
    //   [8] FAULT — error / exception detected
    //
    // Control register:
    //   writing bit [0] (RUN) kicks the programmed descriptor.
    //
    // expected_id 0x3588_0001: upper 16 bits = SoC family,
    //   lower 16 bits = NPU core revision.
    // 0x0040 — NPU_PRECISION:   hybrid precision configuration register
    //   [3:0]  input activation data type
    //   [7:4]  weight data type
    //   [11:8] output activation data type
    //   Encoding: 0=INT4, 1=INT8, 2=INT16, 3=FP16
    //
    // The RKNPU2 supports INT4/INT8/INT16/FP16 hybrid computing natively,
    // delivering up to 6 TOPS at INT8 (12 TOPS effective at INT4).
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::RK3588_NPU_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x0004,
            reg_status: 0x0010,
            reg_model_ptr: 0x0020,
            reg_input_ptr: 0x0028,
            reg_input_len: 0x0030,
            reg_output_len: 0x0038,
            reg_precision: 0x0040,
            expected_id: Some(0x3588_0001), // advisory post-relax: no longer gates probe; captured in LAST_NPU_ID
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            precision_caps: PrecisionCaps::ALL, // INT4+INT8+INT16+FP16
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

// ── RKNPU2 register offsets (canonical) ─────────────────────────────
// Source: rockchip-linux/kernel develop-6.6 drivers/rknpu/include/
// rknpu_ioctl.h — these offsets are the documented, GPL-licensed
// register layout the official Rockchip Linux driver uses.  Replaces
// the partially-invented `MmioRegisterMap` field set we used before;
// those fields stay for the generic vendor-firmware-style backends
// (`VendorFirmware`, `Hailo`, etc.) which don't have a published spec.
const RKNPU2_PC_OP_EN: usize = 0x008;
const RKNPU2_PC_DATA_ADDR: usize = 0x010;
const RKNPU2_PC_DATA_AMOUNT: usize = 0x014;
const RKNPU2_INT_MASK: usize = 0x020;
const RKNPU2_INT_CLEAR: usize = 0x024;
const RKNPU2_INT_RAW_STATUS: usize = 0x02c;
const RKNPU2_PC_TASK_CONTROL: usize = 0x030;
const RKNPU2_PC_DMA_BASE_ADDR: usize = 0x034;
const RKNPU2_ENABLE_MASK: usize = 0xf008;
const RKNPU2_INT_CLEAR_ALL: u32 = 0x1ffff;
const RKNPU2_PC_DATA_EXTRA_AMOUNT: u32 = 4;
// PC_TASK_CONTROL: `(0x6 << pc_task_number_bits) | task_number`.
// For RK3588 pc_task_number_bits = 12 (24-bit field, single core).
const RKNPU2_PC_TASK_NUMBER_BITS: u32 = 12;

/// One pre-compiled RKNPU2 matvec instruction-stream blob ("regcmd")
/// plus the matvec geometry it was compiled for.  Bundled into the
/// kernel image as rodata so the dispatcher can look up the right
/// blob in O(N) over a small N at runtime.
///
/// Produced by `tools/rknpu_compile_matvec.py` on a host with
/// `rknn-toolkit2` installed (see `docs/architecture/rknpu-llm-
/// offload.md`).  Each blob's bytes are the raw regcmd instruction
/// stream the NPU's PC unit fetches — the toolkit handles the
/// proprietary instruction encoding so the kernel never has to.
///
/// `mode` matches the `rknn_matmul_type` enum values from the
/// official `rknn_matmul_api.h`:
///   1  `RKNN_FLOAT16_MM_FLOAT16_TO_FLOAT32`
///   2  `RKNN_INT8_MM_INT8_TO_INT32`
///   4  `RKNN_FLOAT16_MM_FLOAT16_TO_FLOAT16`
///   10 `RKNN_INT4_MM_INT4_TO_INT16`          ← used by Q4 LLM matvec
///   11 `RKNN_INT8_MM_INT4_TO_INT32`
pub struct RknpuRegcmdBlob {
    pub rows: u32,
    pub cols: u32,
    pub row_bytes: u32,
    pub mode: u32,
    /// Byte offset of the baked input-activation DMA address in `regcmd`,
    /// or `RKNPU2_NO_PATCH_OFFSET` when unknown (a captured blob with no
    /// `.offsets` sidecar).  The mode-2 INT8 generator bakes 170/242/458;
    /// a captured mode-10 INT4 blob's offsets differ and travel with the
    /// blob via the `.offsets` sidecar (see `build.rs`).
    pub in_off: u32,
    /// Byte offset of the baked weight-tile DMA address in `regcmd`.
    pub wt_off: u32,
    /// Byte offset of the baked output DMA address in `regcmd`.
    pub out_off: u32,
    pub regcmd: &'static [u8],
}

/// Sentinel `*_off` value meaning "this blob's address patch offsets are
/// unknown".  A blob carrying this in any of `in_off/wt_off/out_off` must
/// NOT be dispatched — the runtime fails closed to CPU rather than DMA into
/// the blob's stale baked addresses.
pub const RKNPU2_NO_PATCH_OFFSET: u32 = u32::MAX;

impl RknpuRegcmdBlob {
    /// True when all three address patch offsets are known, i.e. the blob
    /// can be copied into scratch and its baked input/weight/output DMA
    /// addresses patched to runtime PAs before submit.
    #[inline]
    pub fn has_patch_offsets(&self) -> bool {
        self.in_off != RKNPU2_NO_PATCH_OFFSET
            && self.wt_off != RKNPU2_NO_PATCH_OFFSET
            && self.out_off != RKNPU2_NO_PATCH_OFFSET
    }
}

/// Batched (M>1) prefill-GEMM regcmd blob.  Kept in a registry distinct from
/// the M=1 `RKNPU2_MATVEC_BLOBS` so the single-token GEMV path, its lookups,
/// and its tests stay untouched.  `batch` is the matmul M (activation rows)
/// baked into the regcmd's data-cube strides; the three address offsets patch
/// identically to the M=1 blobs (verified on host: same 170/242/458).
/// Populated by `build.rs` from
/// `assets/rknpu_matvec/<R>x<C>x<B>_b<M>_m<mode>.rknnblob`.
pub struct RknpuBatchedRegcmdBlob {
    pub batch: u32,
    pub rows: u32,
    pub cols: u32,
    pub row_bytes: u32,
    pub mode: u32,
    pub in_off: u32,
    pub wt_off: u32,
    pub out_off: u32,
    pub regcmd: &'static [u8],
}

impl RknpuBatchedRegcmdBlob {
    /// True when all three address patch offsets are known (same contract as
    /// `RknpuRegcmdBlob::has_patch_offsets`).
    #[inline]
    pub fn has_patch_offsets(&self) -> bool {
        self.in_off != RKNPU2_NO_PATCH_OFFSET
            && self.wt_off != RKNPU2_NO_PATCH_OFFSET
            && self.out_off != RKNPU2_NO_PATCH_OFFSET
    }
}

// Compile-time registry of all bundled regcmd blobs.  Populated by
// `build.rs` scanning `assets/rknpu_matvec/*.rknnblob` and emitting
// `RKNPU2_MATVEC_BLOBS` (+ `RKNPU2_MATVEC_BLOBS_BATCHED`) into `OUT_DIR`.
// When no host pipeline has
// been run, the generated file declares an empty slice and the NPU
// dispatch silently falls back to CPU SDOT.
//
// Generated content shape:
//
//   pub static RKNPU2_MATVEC_BLOBS: &[RknpuRegcmdBlob] = &[
//       RknpuRegcmdBlob { rows: 8192, cols: 3072, row_bytes: 1920, mode: 10,
//                         regcmd: include_bytes!(".../8192x3072x1920_m10.rknnblob") },
//       ...
//   ];
include!(concat!(env!("OUT_DIR"), "/rknpu2_matvec_blobs.rs"));

/// Number of runtime-synthesised batched program templates (0 or 1).
/// Static generated M>1 blobs are not used.
#[inline]
pub fn rknpu2_batched_blob_count() -> usize {
    usize::from(crate::drivers::rknpu::int8_ork::prefill_m(&[(64, 64)]).is_some())
}

/// Legacy lookup for the board-refuted generated M>1 blobs.  Runtime prefill
/// uses `rknpu::int8_ork::synthesize` instead; this remains only for historical
/// fixtures and must not be used for new dispatch code.
#[inline]
pub fn lookup_rknpu2_batched_blob(
    batch: usize,
    rows: usize,
    cols: usize,
    row_bytes: usize,
    mode: u32,
) -> Option<&'static RknpuBatchedRegcmdBlob> {
    RKNPU2_MATVEC_BLOBS_BATCHED.iter().find(|b| {
        b.batch as usize == batch
            && b.rows as usize == rows
            && b.cols as usize == cols
            && b.row_bytes as usize == row_bytes
            && b.mode == mode
    })
}

/// Look up a pre-compiled RKNPU2 instruction-stream blob for the
/// given matvec geometry + mode.  Returns the regcmd byte slice when
/// the build pipeline has produced a matching blob; otherwise `None`
/// — the caller (`Rk3588Npu::run_llm_q4_matvec`) then returns Err
/// and the LLM engine falls back to CPU SDOT.
///
/// **Why we need an exact match**: the regcmd encodes the entire
/// matmul (loop bounds, tile sizes, address strides) for a SPECIFIC
/// (rows, cols, `row_bytes`) triple.  A blob compiled for 8192×3072
/// cannot be reused for 8192×4096; the strides and loop counts are
/// hard-coded in the instruction stream.  The build pipeline
/// enumerates the matvec shapes each supported model actually uses
/// (see `tools/rknpu_geometries.json`) so the runtime cost stays at
/// "linear scan of < 50 entries".
/// Number of RKNPU2 matvec regcmd blobs bundled into this kernel
/// image.  0 means the host pipeline never produced any — NPU matvec
/// dispatch will return `Err` for every shape and the CPU SDOT path
/// runs instead.  Operators can verify activation readiness via
/// `llm status` (which surfaces this number).
#[inline]
pub fn rknpu2_matvec_blob_count() -> usize {
    RKNPU2_MATVEC_BLOBS.len()
}

/// Sentinel mode value used by stub blobs generated by `build.rs` when
/// the `rknpu-stub-blobs` Cargo feature is active.  The kernel-side
/// `lookup_rknpu2_matvec_regcmd` rejects any blob carrying this mode
/// value so it can never reach NPU dispatch.
const RKNPU2_STUB_MODE: u32 = 0xFFFF_FFFF;

/// RKNPU2 matmul mode codes (subset of `rknn_matmul_type`) used by the
/// regcmd blob lookup.  See the `RknpuRegcmdBlob` doc comment for the
/// full enum.
///
/// `RKNPU2_Q4_MODE` (8 = `RKNN_FLOAT16_MM_INT4_TO_FLOAT16`) is the mode the
/// weight-only-Q4 LLM matvec path requests: it passes FP16 activations
/// (`input_fp16`/`output_fp16`) against INT4 weights, which is exactly what
/// mode 8 computes (FP16 × INT4 → FP16).  This was previously set to 10
/// (`RKNN_INT4_MM_INT4_TO_INT16`), whose int4×int4→int16 contract does NOT
/// match the FP16 activations the path passes — a documented inconsistency
/// (see the NOTE in the Q4 dispatcher).  Corrected to 8: mode now matches
/// the data.  `RKNPU2_INT8_MODE` (2 = `RKNN_INT8_MM_INT8_TO_INT32`) is the
/// INT8 matvec path's mode.  For weight-only Q4 decode (M=1) mode 8 is the
/// natural fit — full int4 weight saving, no activation quantisation.
pub const RKNPU2_Q4_MODE: u32 = 8;
pub const RKNPU2_INT8_MODE: u32 = 2;
/// W4A8 matmul: INT8 activations × INT4 weights → INT32 accumulate
/// (11 = `RKNN_INT8_MM_INT4_TO_INT32`).  This is the mode the INT4 LLM
/// matvec path requests — it reuses the INT8 activation quantisation the
/// mode-2 path already ships and only adds a 4-bit weight buffer, giving
/// the "best throughput/accuracy trade-off" (`TensorPrecision::W4A8`).
pub const RKNPU2_INT4_W4A8_MODE: u32 = 11;

/// Count of INT8 (mode 2) regcmd blobs bundled — the open-source matvec path.
///
/// These blobs are produced by the `make gen-rknpu-int8-blobs` pipeline
/// (vendored GPL-3 `tools/rknpu_int8_gen/` host tool, mtx512-based) and
/// baked into the image by `build.rs`.  A non-zero count means the
/// `rknpu_run_llm_int8_matvec` dispatcher has instruction streams to use
/// for matching geometries.  Surfaced in `llm status` as the `int8=N` field.
#[inline]
pub fn rknpu2_matvec_int8_blob_count() -> usize {
    RKNPU2_MATVEC_BLOBS
        .iter()
        .filter(|b| b.mode == RKNPU2_INT8_MODE)
        .count()
}

pub fn rknpu2_has_int8_matvec_blob(rows: usize, cols: usize) -> bool {
    int8_dispatch_precheck(PrecisionCaps::INT8.0, rows, cols, cols, RKNPU2_MATVEC_BLOBS)
}

/// Count of INT4 W4A8 (mode 11) regcmd blobs bundled — the INT4 weight
/// matvec path.  Mirrors `rknpu2_matvec_int8_blob_count`.  A non-zero count
/// means `rknpu_run_llm_int4_matvec` has an instruction stream for the
/// matching geometry; 0 (the current default until a mode-11 blob is
/// captured on hardware) means the INT4 path returns `Err` and the caller
/// falls back to INT8 / CPU.  Surfaced in `llm status` as the `int4=N` field.
#[inline]
pub fn rknpu2_matvec_int4_blob_count() -> usize {
    RKNPU2_MATVEC_BLOBS
        .iter()
        .filter(|b| b.mode == RKNPU2_INT4_W4A8_MODE)
        .count()
}

pub fn rknpu2_has_int4_matvec_blob(rows: usize, cols: usize) -> bool {
    int4_dispatch_precheck(
        PrecisionCaps::INT4.0,
        rows,
        cols,
        cols / 2,
        RKNPU2_MATVEC_BLOBS,
    )
}

/// Native INT4×INT4→INT16 matmul (10 = `RKNN_INT4_MM_INT4_TO_INT16`). Both
/// activations and weights are int4 — a REAL, board-captured mode (see
/// docs/npu/captured-regcmd-2026-07-14/ and -07-15-multitask/), unlike
/// `RKNPU2_Q4_MODE`/`RKNPU2_INT4_W4A8_MODE` above, for which no working
/// regcmd has ever been captured (mode 8 was never captured; mode 11's
/// librknnrt matmul-API create is rejected, rc=-5 — W4A8 needs a
/// full-model-runtime capture, not yet done). Uses `RknpuMultiTaskRegcmdBlob`
/// (below), not `RknpuRegcmdBlob`: a real int4 matmul submit is MULTIPLE
/// independent tasks (N CNA-only chunk-load tasks + one final task whose DPU
/// epilogue carries the output address) — replaying it means dispatching
/// each task in sequence, not patching one flat blob.
pub const RKNPU2_INT4_NATIVE_MODE: u32 = 10;

/// Maximum tasks in one multi-task blob. Matches the v10 capture module's
/// own `MAX_TASKS` cap (`tools/rknpu_capture_regcmd_mod/rknpu_capture_regcmd.c`)
/// — captures never exceed it, so neither does what we bake.
pub const RKNPU2_MULTITASK_MAX_TASKS: usize = 32;

/// One task's slice of a multi-task regcmd, plus its own address patch
/// offsets (byte offsets into the WHOLE blob's `regcmd`, i.e. already
/// `task.offset`-relative to nothing — direct indices into the parent
/// `RknpuMultiTaskRegcmdBlob::regcmd` slice, exactly like the single-task
/// `RknpuRegcmdBlob::{in,wt,out}_off` convention).
///
/// Discovered by `build.rs` scanning each task's NPUOP entries for the
/// known address-bearing register IDs (ported from
/// `tools/rknpu_scan_task_offsets.py`) rather than assuming a fixed
/// task-index pattern — a CNA-only chunk-load task legitimately has no
/// `out_off` (no DPU section at all); only whichever task(s) carry a DPU
/// epilogue do.
#[derive(Clone, Copy)]
pub struct RknpuTaskDescriptor {
    /// Byte offset of this task's regcmd within the parent blob's `regcmd`.
    pub offset: u32,
    /// Length in bytes of this task's regcmd slice.
    pub len: u32,
    /// `CNA_FEATURE_DATA_ADDR` (0x1070, input) patch offset, or
    /// `RKNPU2_NO_PATCH_OFFSET` if this task has none (shouldn't happen for
    /// a real captured task — every task reprograms its own input address —
    /// but checked explicitly rather than assumed).
    pub in_off: u32,
    /// `CNA_DCOMP_ADDR0` (0x1110, weight) patch offset, or
    /// `RKNPU2_NO_PATCH_OFFSET`.
    pub wt_off: u32,
    /// `DPU_DST_BASE_ADD` (0x4020, output) patch offset, or
    /// `RKNPU2_NO_PATCH_OFFSET` — absent on every task except the one(s)
    /// with a DPU epilogue.
    pub out_off: u32,
    /// CNA `weight_bytes` (reg 0x1030) — the EXACT byte count this task's CNA
    /// fetches from the weight buffer. The tasks are a K-dimension chunk split
    /// (NOT even), so this is the true per-task weight stride: task i's weight
    /// PA = `weight_base` + `sum(weight_bytes`[0..i]). Decoded from a real capture
    /// 2026-07-15; sums to `rows*cols/2` across all tasks (pure packed int4,
    /// no inline scales). 0 if the register wasn't found.
    pub weight_bytes: u32,
    /// CNA `FC_DATA_SIZE1` (reg 0x1088) — this task's K-dimension column count.
    /// Sums to `cols` across all tasks. The per-task INPUT (activation) stride
    /// is `kchunk/2` packed-int4 bytes. 0 if not found.
    pub kchunk: u32,
}

impl RknpuTaskDescriptor {
    #[inline]
    pub fn has_in(&self) -> bool {
        self.in_off != RKNPU2_NO_PATCH_OFFSET
    }
    #[inline]
    pub fn has_wt(&self) -> bool {
        self.wt_off != RKNPU2_NO_PATCH_OFFSET
    }
    #[inline]
    pub fn has_out(&self) -> bool {
        self.out_off != RKNPU2_NO_PATCH_OFFSET
    }
}

/// A captured multi-task RKNPU2 regcmd (mode 10 today; the shape is generic).
/// `regcmd` is every task's bytes concatenated in submit order (exactly what
/// the v10 capture module writes and `tools/rknpu_scan_task_offsets.py`
/// scans); `tasks[i]` describes the `[offset, offset+len)` slice for task i
/// plus that task's own patch offsets.
pub struct RknpuMultiTaskRegcmdBlob {
    pub rows: u32,
    pub cols: u32,
    pub row_bytes: u32,
    pub mode: u32,
    pub tasks: &'static [RknpuTaskDescriptor],
    pub regcmd: &'static [u8],
}

impl RknpuMultiTaskRegcmdBlob {
    /// True when this blob is safe to dispatch: at least one task, every
    /// task has BOTH its input and weight address known (every real task
    /// reprograms both — a task missing either is either mis-scanned or a
    /// race-corrupted capture, and dispatching it would DMA into a stale
    /// baked address), and at least one task has its output address known
    /// (otherwise the program has nowhere to write results at all).
    pub fn has_patch_offsets(&self) -> bool {
        !self.tasks.is_empty()
            && self.tasks.iter().all(|t| t.has_in() && t.has_wt())
            && self.tasks.iter().any(RknpuTaskDescriptor::has_out)
    }

    /// Byte slice of task `i` within `regcmd`.
    #[inline]
    pub fn task_regcmd(&self, i: usize) -> &'static [u8] {
        let t = &self.tasks[i];
        &self.regcmd[t.offset as usize..(t.offset + t.len) as usize]
    }
}

// Compile-time registry of captured multi-task INT4 (mode 10) blobs.
// Populated by `build.rs` from `assets/rknpu_matvec/*_m10.rknnblob` files
// that carry a sibling `.tasklens` sidecar (the v10 capture-script
// convention; see tools/rknpu_capture_int4.sh). Empty by default — no
// on-hardware capture, no risk of dispatching a fake instruction stream.
include!(concat!(env!("OUT_DIR"), "/rknpu2_multitask_blobs.rs"));

/// Count of bundled multi-task INT4 (mode 10) blobs. Surfaced alongside the
/// other `*=N` counts in `llm status`.
#[inline]
pub fn rknpu2_multitask_blob_count() -> usize {
    RKNPU2_MULTITASK_BLOBS.len()
}

/// Look up a captured multi-task blob for an exact (rows, cols, `row_bytes`,
/// mode). As with the single-task lookups the match must be exact — the
/// regcmd bakes the data-cube strides for one specific geometry.
#[inline]
pub fn lookup_rknpu2_multitask_blob(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    mode: u32,
) -> Option<&'static RknpuMultiTaskRegcmdBlob> {
    RKNPU2_MULTITASK_BLOBS.iter().find(|b| {
        b.rows as usize == rows
            && b.cols as usize == cols
            && b.row_bytes as usize == row_bytes
            && b.mode == mode
    })
}

/// Look up a captured multi-task blob by (rows, cols, mode) with a
/// `row_bytes` wildcard — the vendor's int4 row stride carries a per-group
/// scale trailer (5600 = 4480 + 4 B/32-group for 1536x8960), so callers
/// that know only the matmul geometry must not pin it.  Used by
/// `npu_capture_bench`.
#[inline]
pub fn lookup_rknpu2_multitask_blob_geometry(
    rows: usize,
    cols: usize,
    mode: u32,
) -> Option<&'static RknpuMultiTaskRegcmdBlob> {
    RKNPU2_MULTITASK_BLOBS
        .iter()
        .find(|b| b.rows as usize == rows && b.cols as usize == cols && b.mode == mode)
}

/// Count of bundled vendor-captured single-task blobs (the `_cap` grammar
/// suffix — build.rs routes them to this third registry so a captured blob
/// can never serve a generated-table lookup).  2026-10-07: introduced for
/// the vendor-vs-generated int4 A/B experiment; the first occupant is the
/// 2048x2048x1280 type-10 capture (CNA-only, no DPU epilogue — its
/// `has_patch_offsets()` is false by construction and it can never
/// dispatch; it is bundled for the record).
#[inline]
pub fn rknpu2_captured_blob_count() -> usize {
    RKNPU2_MATVEC_BLOBS_CAPTURED.len()
}

/// One pre-compiled RKNPU2 direct-conv `KxK` int8 instruction-stream blob
/// ("regcmd") plus the conv2d geometry it was compiled for.  Parallel
/// registry to `RknpuRegcmdBlob` (matvec): populated by `build.rs` from
/// `assets/rknpu_conv/conv<W>x<H>xc<Cin>x<Cout>k<K>_m<mode>.rknnblob`
/// files generated by the open-source `tools/rknpu_int8_gen --conv2d`
/// host tool (mode 2 = `RKNN_INT8_MM_INT8_TO_INT32`).  Stride 1,
/// pad=same, DPU in all-bypass (no bias/ReLU) — the CNN bring-up gate.
pub struct RknpuConvBlob {
    /// Input/output feature-map width (pad=same, stride 1 ⇒ equal).
    pub width: u32,
    /// Input/output feature-map height.
    pub height: u32,
    /// Input channels (Cin).
    pub cin: u32,
    /// Output channels / kernel count (Cout).
    pub cout: u32,
    /// Square kernel size K (`KxK`).
    pub ksize: u32,
    /// `rknn_matmul_type` mode code — 2 for int8→int32.
    pub mode: u32,
    /// Depthwise (groups == C, `dwconv…` asset): CNA/DPU `conv_mode` 3,
    /// CORE `DW_EN`, one `K*K*C` weight kernel (see `conv_dw_weight_offset`).
    pub depthwise: bool,
    /// Byte offset of the baked input feature-cube DMA address in `regcmd`,
    /// or `RKNPU2_NO_PATCH_OFFSET` when unknown.  The conv generator bakes
    /// 170/242/458 exactly like the mode-2 matvec blobs (same emitter).
    pub in_off: u32,
    /// Byte offset of the baked weight-tile DMA address in `regcmd`.
    pub wt_off: u32,
    /// Byte offset of the baked output-cube DMA address in `regcmd`.
    pub out_off: u32,
    pub regcmd: &'static [u8],
}

impl RknpuConvBlob {
    /// True when all three address patch offsets are known, i.e. the blob
    /// can be copied into scratch and its baked input/weight/output DMA
    /// addresses patched to runtime PAs before submit (same contract as
    /// `RknpuRegcmdBlob::has_patch_offsets` — fail closed otherwise).
    #[inline]
    pub fn has_patch_offsets(&self) -> bool {
        self.in_off != RKNPU2_NO_PATCH_OFFSET
            && self.wt_off != RKNPU2_NO_PATCH_OFFSET
            && self.out_off != RKNPU2_NO_PATCH_OFFSET
    }
}

// Compile-time registry of bundled conv2d regcmd blobs.  Populated by
// `build.rs` scanning `assets/rknpu_conv/*.rknnblob`; empty by default,
// in which case `npu_conv2d_selftest` reports SKIPPED (ran=false).
include!(concat!(env!("OUT_DIR"), "/rknpu2_conv_blobs.rs"));

/// Count of bundled conv2d regcmd blobs (0 until the host generator stages
/// any into `assets/rknpu_conv/`).
#[inline]
pub fn rknpu2_conv_blob_count() -> usize {
    RKNPU2_CONV_BLOBS.len()
}

/// Look up a conv2d regcmd blob for an exact geometry + mode.  As with the
/// matvec lookups the match must be exact — the regcmd bakes the data-cube
/// strides, loop bounds and pad/stride fields for one specific
/// (W, H, Cin, Cout, K) tuple.
#[inline]
pub fn lookup_rknpu2_conv_blob(
    width: usize,
    height: usize,
    cin: usize,
    cout: usize,
    ksize: usize,
    mode: u32,
    depthwise: bool,
) -> Option<&'static RknpuConvBlob> {
    RKNPU2_CONV_BLOBS.iter().find(|b| {
        b.depthwise == depthwise
            && b.width as usize == width
            && b.height as usize == height
            && b.cin as usize == cin
            && b.cout as usize == cout
            && b.ksize as usize == ksize
            && b.mode == mode
    })
}

/// Count of stub (sentinel-mode) regcmd blobs in the bundled set.
/// Returns 0 in a normal build; non-zero when the `rknpu-stub-blobs`
/// feature is active.  Used by the boot path to emit a loud warning
/// so a stub build cannot be confused for a real-NPU build.
#[inline]
pub fn rknpu2_matvec_stub_count() -> usize {
    RKNPU2_MATVEC_BLOBS
        .iter()
        .filter(|b| b.mode == RKNPU2_STUB_MODE)
        .count()
}

#[inline]
fn lookup_rknpu2_matvec_regcmd(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    mode: u32,
) -> Option<&'static [u8]> {
    lookup_rknpu2_matvec_blob(rows, cols, row_bytes, mode).map(|b| b.regcmd)
}

/// Look up the full `RknpuRegcmdBlob` (not just its regcmd bytes) for a
/// geometry + mode.  Callers that need the blob's per-blob address patch
/// offsets (`in_off/wt_off/out_off`) use this; `lookup_rknpu2_matvec_regcmd`
/// is the thin `.regcmd`-only wrapper for callers that don't.
fn lookup_rknpu2_matvec_blob(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    mode: u32,
) -> Option<&'static RknpuRegcmdBlob> {
    // `mode` selects the `rknn_matmul_type` the caller wants: the Q4 LLM
    // path passes `RKNPU2_Q4_MODE` (8 = RKNN_FLOAT16_MM_INT4_TO_FLOAT16);
    // the INT8 path (Task 8) passes `RKNPU2_INT8_MODE` (2 =
    // RKNN_INT8_MM_INT8_TO_INT32).  The host pipeline tags each bundled
    // blob with its mode, so this lookup must match on it.
    let rows = rows as u32;
    let cols = cols as u32;
    let row_bytes = row_bytes as u32;
    for blob in RKNPU2_MATVEC_BLOBS {
        // Defense-in-depth: reject sentinel-mode stub blobs even before
        // the geometry check.  Stub blobs use `mode = 0xFFFF_FFFF` which
        // would never naturally match a real mode code, but a future
        // kernel change that introduces a wildcard match must NOT
        // accidentally promote a stub to a real blob.
        if blob.mode == RKNPU2_STUB_MODE {
            continue;
        }
        if blob.rows == rows
            && blob.cols == cols
            && blob.row_bytes == row_bytes
            && blob.mode == mode
        {
            return Some(blob);
        }
    }
    None
}

/// Copy-free address patcher: write the runtime input/weight/output DMA
/// physical addresses into `scratch` at the blob's own baked-address byte
/// offsets (`in_off/wt_off/out_off`).  This is the single data-driven patch
/// primitive shared by the INT8 and captured-INT4 dispatchers — it replaces
/// the hardcoded 170/242/458 constants for any blob that carries its offsets.
///
/// Fails closed (`Err`) when the blob has no known offsets (a captured blob
/// with no `.offsets` sidecar) or any offset+4 exceeds `scratch` — the caller
/// then falls back to CPU rather than DMA into stale/garbage addresses.
fn patch_blob_addrs(
    scratch: &mut [u8],
    blob: &RknpuRegcmdBlob,
    input_pa: u32,
    weight_pa: u32,
    output_pa: u32,
) -> Result<(), ()> {
    if !blob.has_patch_offsets() {
        return Err(());
    }
    patch_le32(scratch, blob.in_off as usize, input_pa)?;
    patch_le32(scratch, blob.wt_off as usize, weight_pa)?;
    patch_le32(scratch, blob.out_off as usize, output_pa)?;
    Ok(())
}

/// Conv2d twin of `patch_blob_addrs` — same data-driven contract over the
/// `RknpuConvBlob` offset triple (the conv generator bakes the same
/// 170/242/458 sentinel offsets as the mode-2 matvec blobs; they travel
/// with the blob via the `.offsets` sidecar regardless).
#[cfg(feature = "soc-rk3588")]
fn patch_conv_blob_addrs(
    scratch: &mut [u8],
    blob: &RknpuConvBlob,
    input_pa: u32,
    weight_pa: u32,
    output_pa: u32,
) -> Result<(), ()> {
    if !blob.has_patch_offsets() {
        return Err(());
    }
    patch_le32(scratch, blob.in_off as usize, input_pa)?;
    patch_le32(scratch, blob.wt_off as usize, weight_pa)?;
    patch_le32(scratch, blob.out_off as usize, output_pa)?;
    Ok(())
}

/// Shared RKNPU2 Q4 matvec dispatcher used by both `Rk3588Npu` and
/// `Rk3588sNpu` — they're the same silicon at different MMIO bases.
fn rknpu_run_llm_q4_matvec(
    base: usize,
    caps: &PrecisionCaps,
    request: &mut LlmQ4MatVecRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    request.validate()?;
    // Weight-PA plumbing landed 2026-10-06 ahead of the vendor mode-8
    // (fp16×int4) blob capture (docs/npu/int4-decode-reverse-engineering.md:197-222).
    // Fail closed when no pre-staged weight buffer was handed in: no mode-8
    // blob is bundled yet and no caller stages Q4 weights, so this path is
    // still dead by construction — but it now dies HERE, before any scratch
    // copy / DMA setup, instead of after patching a sentinel into the blob.
    let (wt_base_pa, _wt_len) = request.weights_dma.ok_or(())?;
    // IOMMU isolation (2026-11-01, UCF SBX-002): this path hands the NPU a
    // STACK regcmd scratch and the caller's input/output slices — none is a
    // mapped `DmaBuffer`, so behind a translating IOMMU every access would
    // fault and quarantine the NPU.  Refuse (CPU fallback) whenever the NPU
    // translates or will at its next prepare.  The only non-DmaBuffer RKNPU
    // DMA site left; port it to `alloc_coherent` buffers before enabling it.
    if crate::drivers::rknpu::isolation::dma_isolated() {
        return Err(());
    }
    let precision = LLM_Q4_FP16_PRECISION;
    if !caps.supports(precision.input)
        || !caps.supports(precision.weight)
        || !caps.supports(precision.output)
    {
        return Err(());
    }
    // Mode/precision now CONSISTENT: `RKNPU2_Q4_MODE` is 8
    // (`RKNN_FLOAT16_MM_INT4_TO_FLOAT16`), matching the fp16 I/O this path
    // passes (`LLM_Q4_FP16_PRECISION`: input/output Fp16, weight Int4).
    // Previously 10 (INT4_MM_INT4_TO_INT16), whose int4×int4→int16 contract
    // did not match the fp16 activations — that documented inconsistency is
    // resolved.  (The separate W4A8 path uses `RKNPU2_INT4_W4A8_MODE` = 11,
    // int8 activations; the INT8 path uses `RKNPU2_INT8_MODE` = 2.)
    let blob = lookup_rknpu2_matvec_blob(
        request.row_count,
        request.cols,
        request.row_bytes,
        RKNPU2_Q4_MODE,
    )
    .ok_or(())?;
    let regcmd = blob.regcmd;

    // HARDENING: the mode-10 blob bakes absolute DMA addresses. We MUST patch
    // them into a private mutable copy before submit. A captured blob with no
    // `.offsets` sidecar carries `RKNPU2_NO_PATCH_OFFSET` sentinels — fail
    // closed (CPU fallback) rather than DMA into the blob's stale baked
    // addresses.  This is the data-driven replacement for the old global
    // `Q4_ADDR_OFFSETS` const: the offsets now travel with each blob.
    if !blob.has_patch_offsets() {
        return Err(());
    }

    let input_ptr = request.input_fp16.as_ptr() as usize;
    let output_ptr = request.output_fp16.as_mut_ptr() as usize;
    let input_byte_len = request.cols.checked_mul(2).ok_or(())?;
    let output_byte_len = request.row_count.checked_mul(2).ok_or(())?;
    let input_pa = kernel_va_to_pa_u32(input_ptr).ok_or(())?;
    let output_pa = kernel_va_to_pa_u32(output_ptr).ok_or(())?;
    if input_byte_len > u32::MAX as usize || output_byte_len > u32::MAX as usize {
        return Err(());
    }
    let mut scratch = [0u8; 1024];
    let need = blob
        .in_off
        .max(blob.wt_off)
        .max(blob.out_off)
        .saturating_add(4) as usize;
    if regcmd.len() > scratch.len() || regcmd.len() < need {
        return Err(());
    }
    scratch[..regcmd.len()].copy_from_slice(regcmd);
    // Weight slot contract (2026-10-06, replaces the pre-plumbing
    // 0xFFFF_FFFF sentinel patch): `weights_dma` carries the base PA of the
    // FULL staged tensor; a tile request (`row_start` > 0, from the
    // `llm_workers` parallel fan-out) DMAs its rows from
    // `base + row_start * row_bytes`, mirroring the INT8 chunked dispatch's
    // `int8_chunk_offsets` — row slices are contiguous in the staged
    // row-major layout exactly as they are in the pack.  If the captured
    // mode-8 weight layout turns out NOT row-contiguous (e.g. a tiled
    // native layout like mode-2's), THIS offset math is the line to
    // revisit; the field itself transports PA+len only and the layout
    // contract is per-blob (see the field's doc comment).
    let wt_off = request
        .row_start
        .checked_mul(request.row_bytes)
        .and_then(|o| u32::try_from(o).ok())
        .ok_or(())?;
    let wt_pa = wt_base_pa.checked_add(wt_off).ok_or(())?;
    patch_blob_addrs(&mut scratch, blob, input_pa, wt_pa, output_pa)?;
    let scratch_pa = kernel_va_to_pa_u32(scratch.as_ptr() as usize).ok_or(())?;
    // SAFETY: 1:1 EL1 map; scratch + caller slices outlive the blocking submit.
    unsafe {
        cache_clean_range(input_ptr, input_byte_len);
        cache_clean_range(scratch.as_ptr() as usize, regcmd.len());
    }
    let raw = crate::drivers::rknpu::job::submit_and_wait(
        base,
        &scratch[..regcmd.len()],
        scratch_pa,
        input_pa,
        256,
    )?;
    // `submit_and_wait` returns INT_STATUS and only Ok's when the 0x300 DPU-done
    // group is set (fuzz semantics); a returned value with none of those bits is
    // a failure.
    if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
        return Err(());
    }
    // SAFETY: 1:1 EL1 map; caller slice.
    unsafe {
        cache_invalidate_range(output_ptr, output_byte_len);
    }
    Ok(LlmOffloadMode::Hardware)
}

/// INT8 native-layout contract — VERIFIED against the mtx512 generator
/// (`tools/rknpu_int8_gen/vendor/npu_matmul.c`, decoded golden
/// `testdata/16x32_m2.golden`) for `matvec(rows, cols) -> matmul(M=1, K=cols,
/// N=rows)`.  This is the exact byte order the mode-2 regcmd DMAs; Tasks 3/6
/// pack into it, and `int8_layout_oracle_tests` in the host test crate is the
/// ground-truth CPU oracle.
///
/// - `weights_int8`: **TILED** `(rows/32, cols/32, 32, 32)` int8, inner leaf
///   row-major in `[row%32][col%32]`.  From `weight_int8(C=cols, k=row+1,
///   c=col+1)`:
///   `dst = (row/32)*(32*cols) + (col/32)*(32*32) + (col%32) + (row%32)*32`.
///   rows/cols are padded UP to a multiple of 32 inside the buffer.
/// - `input_int8`:   **ROW-MAJOR** `[cols]` int8.  `feature_data` collapses to
///   the identity for M=1 / H=W=1 (consecutive cols → consecutive bytes).
/// - `output_int32`: **ROW-MAJOR** `[rows]` int32 (DPU writes `rows` channels
///   for the 1×1 spatial output).
///
/// The on-silicon golden-vector test (Phase C) is the final arbiter, but the
/// weight tiling is explicit in the generator and selftest-verified, so
/// confidence is HIGH.
///
/// INT8 (w8a8) LLM matvec request: int8 activations × int8 weights →
/// int32 accumulate (mode 2 = `RKNN_INT8_MM_INT8_TO_INT32`).  The
/// caller pre-quantises both operands (see `int8_quant`) and dequants
/// `output_int32` with `a_scale * w_scale` after the NPU writes it.
pub struct LlmInt8MatVecRequest<'a> {
    /// Native tiled `(rows/32, cols/32, 32, 32)` int8 weight buffer (DMA-able);
    /// see the type doc comment for the exact scatter index.  May be empty
    /// when `weights_dma` is `Some` (pre-staged path).
    pub weights_int8: &'a [i8],
    /// Pre-staged weights in DMA-coherent memory as `(pa, len_bytes)`.
    /// When `Some`, the dispatcher uses this PA directly and skips the
    /// per-call weight alloc + full-matrix memcpy — the LLM hot-path win
    /// (weights stage once per tensor, not once per token).  CONTRACT: the
    /// PA must come from a `rknpu::mem::DmaBuffer` that (a) holds the same
    /// TILED layout `weights_int8` would, (b) was `sync_to_device()`d after
    /// its last CPU write, and (c) outlives this call.
    pub weights_dma: Option<(u32, usize)>,
    pub w_scale: f32,
    /// Pre-quantised int8 activations.
    pub input_int8: &'a [i8],
    pub a_scale: f32,
    pub rows: usize,
    pub cols: usize,
    pub row_bytes: usize,
    /// NPU writes int32 accumulators here; caller dequants to f32.
    pub output_int32: &'a mut [i32],
    /// Caller-planned per-core slices for the grouped 3-core submit
    /// (2026-08-21, fused-QKV k/v padding trim — see
    /// `int8_plan::plan_qkv_exact_3core_slices`).  `None` — every caller
    /// except `run_fused_qkv_int8` — lets the dispatcher plan internally
    /// (equal `plan_3core_slices`, then chunked fan-out).  When `Some`, the
    /// slices MUST partition `[0, rows)` contiguously in core order 0/1/2
    /// and each slice must match a bundled mode-2 blob of exactly the
    /// slice's geometry; the dispatcher re-validates both
    /// (`int8_core_slices_servable`) before trusting them and falls back to
    /// its own planning — then to the chunked/sequential path — on any
    /// mismatch or grouped-submit failure, so a bad or unsupported slice
    /// set can never produce wrong output or a wild DMA.
    pub core_slices: Option<[crate::drivers::rknpu::int8_plan::Int8CoreSlice; 3]>,
}

/// Native-layout tile sizes for the INT8 (mode 2) weight scatter, taken from
/// `weight_int8()` in `tools/rknpu_int8_gen/vendor/npu_matmul.c`: the
/// contraction dim K (= cols) and output dim N (= rows) are each tiled by 32,
/// giving a `(rows/32, cols/32, 32, 32)` weight buffer.  Mirrored by
/// `int8_layout_oracle_tests` in the host test crate — keep in sync.
pub const INT8_K_TILE: usize = 32; // cols (contraction / matmul K) tile
pub const INT8_N_TILE: usize = 32; // rows (output / matmul N) tile

// Mode-10 (INT4_MM_INT4_TO_INT16) regcmd address offsets are now DATA-DRIVEN:
// a captured Q4 blob carries its own `in_off/wt_off/out_off` (baked from the
// `.offsets` sidecar `tools/rknpu_capture_int4.sh` produces via differential
// diff). The Q4 dispatcher reads `blob.has_patch_offsets()` and patches via
// `patch_blob_addrs`, failing closed to CPU when a blob lacks its sidecar.
// (Replaces the old global `Q4_ADDR_OFFSETS: Option<[usize;3]>` const.)

// Byte offsets of the 3 absolute-address fields baked into the INT8
// regcmd template (the NPUOP `value` field lives at `op*8 + 2`, a
// 4-byte LE u32).  ops 21/30/57 → input activations / weight tile /
// output buffer.  A build-time blob is a TEMPLATE: these slots carry
// the host-pipeline placeholder PAs and MUST be patched with the
// runtime PAs before submit (see `rknpu_run_llm_int8_matvec`).
const INT8_INPUT_ADDR_BYTE: usize = 170;
const INT8_WEIGHT_ADDR_BYTE: usize = 242;
const INT8_OUTPUT_ADDR_BYTE: usize = 458;

/// Write a 32-bit little-endian value into `buf` at byte offset `off`,
/// bounds-checked.  Used to patch the baked absolute addresses in the
/// INT8 regcmd template.
#[inline]
fn patch_le32(buf: &mut [u8], off: usize, val: u32) -> Result<(), ()> {
    let end = off.checked_add(4).ok_or(())?;
    if end > buf.len() {
        return Err(());
    }
    buf[off..end].copy_from_slice(&val.to_le_bytes());
    Ok(())
}

/// Number of times the grouped 3-core patcher refused a slice blob and the
/// dispatch fell back to the sequential route (2026-10-02, fail-closed
/// hardening for the mixed-geometry QKV group — see
/// `prepare_grouped_int8_regcmd`).  Before this, a blob whose `.offsets`
/// sidecar was missing (`RKNPU2_NO_PATCH_OFFSET` sentinels) or disagreed
/// with the fixed 170/242/458 constants would have been submitted with
/// STALE/WRONG DMA addresses patched at the wrong byte offsets — silent
/// wild DMA, exactly the class of corruption the 2026-08-26 `[HELP] [HELP]`
/// incident investigation could not rule out from the console transcript.
/// Surfaced in `npu status` (`grp_patch_rejects=`) and asserted zero by the
/// `npu int8-group-sweep` board diagnostic.
static RKNPU2_INT8_GROUP_PATCH_REJECTS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// Cumulative count of fail-closed grouped-patch rejections — see
/// `RKNPU2_INT8_GROUP_PATCH_REJECTS`.
pub fn rknpu2_int8_group_patch_rejects() -> u64 {
    RKNPU2_INT8_GROUP_PATCH_REJECTS.load(core::sync::atomic::Ordering::Relaxed)
}

/// Copy one slice's mode-2 regcmd template into `dst` and patch its three
/// baked DMA address slots with the runtime PAs (weight/output advanced by
/// the slice's byte offsets).
///
/// 2026-10-02 hardening (mixed-geometry QKV group investigation, step 2):
/// the patch offsets now come from the SLICE BLOB's own `.offsets` sidecar
/// (`blob.in_off/wt_off/out_off`, same data-driven contract as the int4
/// path's `patch_blob_addrs`) instead of the fixed 170/242/458 constants.
/// All bundled mode-2 sidecars currently agree with the constants (verified
/// 2026-10-02 across `assets/rknpu_matvec`/*_m2.offsets), so this is a no-op
/// for every shipped blob — but a future blob whose sidecar disagrees is
/// now patched at ITS offsets instead of being silently mis-patched, and a
/// blob with NO sidecar (`has_patch_offsets() == false`) fails closed:
/// the caller falls back to the sequential chunked route and never submits
/// a regcmd whose DMA addresses were written at wrong offsets.
fn prepare_grouped_int8_regcmd(
    dst: &mut [u8],
    blob: &RknpuRegcmdBlob,
    slice: &crate::drivers::rknpu::int8_plan::Int8CoreSlice,
    input_pa: u32,
    weight_pa: u32,
    output_pa: u32,
) -> Result<(), ()> {
    if !blob.has_patch_offsets() {
        return Err(());
    }
    let template = blob.regcmd;
    let in_off = blob.in_off as usize;
    let wt_off = blob.wt_off as usize;
    let out_off = blob.out_off as usize;
    let need = in_off.max(wt_off).max(out_off).saturating_add(4);
    if template.len() > dst.len() || template.len() < need {
        return Err(());
    }
    dst[..template.len()].copy_from_slice(template);
    patch_le32(dst, in_off, input_pa)?;
    patch_le32(
        dst,
        wt_off,
        weight_pa
            .checked_add(u32::try_from(slice.weight_offset_bytes).map_err(|_| ())?)
            .ok_or(())?,
    )?;
    patch_le32(
        dst,
        out_off,
        output_pa
            .checked_add(u32::try_from(slice.output_offset_bytes).map_err(|_| ())?)
            .ok_or(())?,
    )?;
    Ok(())
}

/// Per-chunk DMA offsets for chunked / 3-core INT8 dispatch.  Chunk `chunk`
/// (0-based, `chunk_rows` output rows each) reads its weights from byte offset
/// `chunk*chunk_rows*row_bytes` of the TILED weight buffer and writes its
/// flat-i32 accumulators at byte offset `chunk*chunk_rows*4`.  Returns
/// `(weight_off, output_off)` or `None` on overflow.  Shared by the sequential
/// and multi-core chunk paths so both compute byte-identical addresses.
/// Mirrored by `rknpu_int8_lookup_tests` in the host test crate — keep in sync.
fn int8_chunk_offsets(chunk: usize, chunk_rows: usize, row_bytes: usize) -> Option<(u32, u32)> {
    let r0 = chunk.checked_mul(chunk_rows)?;
    let w_off = u32::try_from(r0.checked_mul(row_bytes)?).ok()?;
    let o_off = u32::try_from(r0.checked_mul(4)?).ok()?;
    Some((w_off, o_off))
}

/// Dispatch a tall (chunked) INT8 matvec across all three NPU cores instead of
/// one core sequentially.  Every chunk runs the SAME `regcmd` template with a
/// distinct weight/output offset — byte-for-byte the concurrent-same-template
/// pattern the board-proven `plan_3core_slices` grouped path already uses — so
/// this composes two proven pieces: the per-chunk offset math and
/// `submit_group_and_wait`.  Chunks are submitted in batches of up to three
/// (cores 0/1/2); the final batch may hold one or two.  Returns `Err(())` on
/// any per-batch failure so the caller can disable 3-core and retry the whole
/// matvec on the sequential path.
fn dispatch_int8_chunks_multicore(
    regcmd: &[u8],
    chunk_rows: usize,
    n_chunks: usize,
    row_bytes: usize,
    input_pa: u32,
    weight_pa: u32,
    output_pa: u32,
) -> Result<(), ()> {
    if regcmd.len() < INT8_OUTPUT_ADDR_BYTE + 4 {
        return Err(());
    }
    let core_bases = crate::kernel::memory::RK3588_NPU_CORE_BASES;
    let lease = GroupedRegcmdLease::take([regcmd.len(), regcmd.len(), regcmd.len()]).ok_or(())?;
    let mut chunk = 0;
    while chunk < n_chunks {
        let batch = core::cmp::min(3, n_chunks - chunk);
        for i in 0..batch {
            let (w_off, o_off) = int8_chunk_offsets(chunk + i, chunk_rows, row_bytes).ok_or(())?;
            let buf = lease.buf(i);
            if regcmd.len() > buf.len() {
                return Err(());
            }
            // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
            let dst = unsafe { core::slice::from_raw_parts_mut(buf.va(), buf.len()) };
            dst[..regcmd.len()].copy_from_slice(regcmd);
            patch_le32(dst, INT8_INPUT_ADDR_BYTE, input_pa)?;
            patch_le32(
                dst,
                INT8_WEIGHT_ADDR_BYTE,
                weight_pa.checked_add(w_off).ok_or(())?,
            )?;
            patch_le32(
                dst,
                INT8_OUTPUT_ADDR_BYTE,
                output_pa.checked_add(o_off).ok_or(())?,
            )?;
            buf.sync_to_device_len(regcmd.len());
        }
        let jobs = [
            crate::drivers::rknpu::job::CoreSubmitJob {
                core: 0,
                base: core_bases[0],
                // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                regcmd: unsafe { core::slice::from_raw_parts(lease.buf(0).va(), regcmd.len()) },
                regcmd_pa: lease.buf(0).iova(),
                input_pa,
            },
            crate::drivers::rknpu::job::CoreSubmitJob {
                core: 1,
                base: core_bases[1],
                // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                regcmd: unsafe { core::slice::from_raw_parts(lease.buf(1).va(), regcmd.len()) },
                regcmd_pa: lease.buf(1).iova(),
                input_pa,
            },
            crate::drivers::rknpu::job::CoreSubmitJob {
                core: 2,
                base: core_bases[2],
                // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                regcmd: unsafe { core::slice::from_raw_parts(lease.buf(2).va(), regcmd.len()) },
                regcmd_pa: lease.buf(2).iova(),
                input_pa,
            },
        ];
        crate::drivers::rknpu::job::submit_group_and_wait(&jobs[..batch])?;
        chunk += batch;
    }
    Ok(())
}

/// A stack of same-geometry int8 matvecs, each against its OWN pre-staged
/// weight buffer, dispatched as waves of up to three jobs (one per NPU core)
/// under a single scratch lease, input copy, reset and readback (2026-11-15,
/// `MoE` experts — see `int8_plan::plan_int8_stack`).
pub struct LlmInt8StackRequest<'a> {
    pub rows: usize,
    pub cols: usize,
    pub row_bytes: usize,
    /// One `(iova, len_bytes)` per task: pre-staged TILED int8 weights
    /// reachable from the NPU IOMMU domain — the `weights_dma` contract of
    /// [`LlmInt8MatVecRequest`], per task.  The task count is `len()`.
    pub weights: &'a [(u32, usize)],
    /// Pre-quantised activations.  `shared_input`: `cols` bytes read by
    /// every task.  Otherwise `tasks * cols` bytes, task `i` at
    /// `[i * cols, (i + 1) * cols)`.
    pub input_int8: &'a [i8],
    pub shared_input: bool,
    /// `tasks * rows` int32 accumulators; task `i` owns
    /// `[i * rows, (i + 1) * rows)`.  Fully overwritten on success, not
    /// read on failure.
    pub output_int32: &'a mut [i32],
}

/// Latched when a stacked dispatch fails: the stack route stays off for the
/// boot (callers fall back to one-task-per-call).  Separate from
/// `RKNPU2_INT8_3CORE_DISABLED` on purpose — a failure of this newer route
/// must not take the board-proven dense three-core paths down with it.
static RKNPU2_INT8_STACK_DISABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
/// Stacked dispatches served / tasks they carried, for `npu status`.
static RKNPU2_INT8_STACK_CALLS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
static RKNPU2_INT8_STACK_TASKS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

/// `(disabled latch, stacked calls served, tasks carried)`.
pub fn rknpu2_int8_stack_stats() -> (bool, u64, u64) {
    use core::sync::atomic::Ordering::Relaxed;
    (
        RKNPU2_INT8_STACK_DISABLED.load(core::sync::atomic::Ordering::Acquire),
        RKNPU2_INT8_STACK_CALLS.load(Relaxed),
        RKNPU2_INT8_STACK_TASKS.load(Relaxed),
    )
}

/// Re-arm the stacked route after a latched failure (operator action).
pub fn rknpu2_int8_stack_rearm() {
    RKNPU2_INT8_STACK_DISABLED.store(false, core::sync::atomic::Ordering::Release);
}

/// Dispatch a stack (see [`LlmInt8StackRequest`]).  `Err(())` = not served:
/// nothing in `output_int32` may be used and the caller runs its per-task
/// path.  A failure AFTER hardware was touched latches the route off and
/// pulses the full NPU reset so no job is left running against the scratch.
fn rknpu_run_llm_int8_stack(
    caps: &PrecisionCaps,
    req: &mut LlmInt8StackRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    use crate::drivers::rknpu::int8_plan::{
        int8_first_dispatch_submit_count, int8_stack_task_offsets, plan_int8_stack,
    };
    let dispatch_start = crate::arch::aarch64::counter_value();
    if caps.0 & PrecisionCaps::INT8.0 == 0
        || RKNPU2_INT8_STACK_DISABLED.load(core::sync::atomic::Ordering::Acquire)
        || RKNPU2_INT8_3CORE_DISABLED.load(core::sync::atomic::Ordering::Acquire)
    {
        return Err(());
    }
    let tasks = req.weights.len();
    let (rows, cols) = (req.rows, req.cols);
    let plan = plan_int8_stack(
        tasks,
        rows,
        cols,
        req.row_bytes,
        req.shared_input,
        RKNPU2_SINGLE_TASK_MAX_ROWS,
    )
    .ok_or(())?;
    // Every task is ONE single-task job of exactly this geometry.
    let regcmd =
        lookup_rknpu2_matvec_regcmd(rows, cols, req.row_bytes, RKNPU2_INT8_MODE).ok_or(())?;
    if regcmd.len() < INT8_OUTPUT_ADDR_BYTE + 4 {
        return Err(());
    }
    let weight_bytes = rows.checked_mul(req.row_bytes).ok_or(())?;
    let input_needed = if req.shared_input {
        cols
    } else {
        tasks.checked_mul(cols).ok_or(())?
    };
    if req.weights.iter().any(|&(_, len)| len < weight_bytes)
        || req.input_int8.len() < input_needed
        || req.output_int32.len() < plan.output_rows
    {
        return Err(());
    }

    let output_bytes = plan
        .output_rows
        .checked_mul(core::mem::size_of::<u64>())
        .ok_or(())?;
    let lease = ScratchLease::take(regcmd.len(), plan.input_bytes, output_bytes).ok_or(())?;
    let dma_input = lease.input();
    let dma_output = lease.output();
    if dma_input.len() < plan.input_bytes || dma_output.len() < plan.output_rows * 4 {
        return Err(());
    }
    // Safety: live coherent DMA buffers owned by the lease for this call;
    // va()/len() name their CPU views, and nothing else aliases them while
    // the lease is held.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    let output_buf = unsafe {
        core::slice::from_raw_parts(
            dma_output.va().cast::<i32>(),
            dma_output.len() / core::mem::size_of::<i32>(),
        )
    };
    // Safety: i8 and u8 have identical layout; the slice covers exactly the
    // caller's activation bytes.
    let input_src = unsafe {
        core::slice::from_raw_parts(req.input_int8.as_ptr().cast::<u8>(), req.input_int8.len())
    };
    if req.shared_input {
        input_buf[..cols].copy_from_slice(&input_src[..cols]);
    } else {
        for t in 0..tasks {
            let dst = t * plan.input_stride;
            input_buf[dst..dst + cols].copy_from_slice(&input_src[t * cols..(t + 1) * cols]);
        }
    }
    dma_input.sync_to_device_len(plan.input_bytes);
    let input_pa = dma_input.iova();
    let output_pa = dma_output.iova();

    ensure_npu_clock_once();
    ensure_npu_reset_once();
    let warm_first_of_boot = take_int8_warm_resubmit_once();

    let core_bases = crate::kernel::memory::RK3588_NPU_CORE_BASES;
    let grouped = GroupedRegcmdLease::take([regcmd.len(), regcmd.len(), regcmd.len()]).ok_or(())?;
    let mut served = Ok(());
    let mut task = 0usize;
    while task < tasks {
        let batch = core::cmp::min(3, tasks - task);
        for i in 0..batch {
            let (in_off, out_off) = int8_stack_task_offsets(&plan, task + i, rows).ok_or(())?;
            let buf = grouped.buf(i);
            if regcmd.len() > buf.len() {
                return Err(());
            }
            // Safety: live coherent DMA buffer from the grouped lease;
            // va()/len() name its CPU view, unaliased while leased.
            let dst = unsafe { core::slice::from_raw_parts_mut(buf.va(), buf.len()) };
            dst[..regcmd.len()].copy_from_slice(regcmd);
            patch_le32(
                dst,
                INT8_INPUT_ADDR_BYTE,
                input_pa.checked_add(in_off).ok_or(())?,
            )?;
            patch_le32(dst, INT8_WEIGHT_ADDR_BYTE, req.weights[task + i].0)?;
            patch_le32(
                dst,
                INT8_OUTPUT_ADDR_BYTE,
                output_pa.checked_add(out_off).ok_or(())?,
            )?;
            buf.sync_to_device_len(regcmd.len());
        }
        let job = |i: usize| crate::drivers::rknpu::job::CoreSubmitJob {
            core: i,
            base: core_bases[i],
            // Safety: live coherent DMA buffer from the grouped lease; the
            // slice covers the regcmd bytes written above.
            regcmd: unsafe { core::slice::from_raw_parts(grouped.buf(i).va(), regcmd.len()) },
            regcmd_pa: grouped.buf(i).iova(),
            input_pa,
        };
        let jobs = [job(0), job(1), job(2)];
        // The first dispatch after boot is submitted twice (the documented
        // first-submit wedge); resubmitting is safe — every task is a pure
        // function of its inputs and fully overwrites its output region.
        let passes = if task == 0 {
            int8_first_dispatch_submit_count(warm_first_of_boot)
        } else {
            1
        };
        for _ in 0..passes {
            if crate::drivers::rknpu::job::submit_group_and_wait(&jobs[..batch]).is_err() {
                served = Err(());
                break;
            }
        }
        if served.is_err() {
            break;
        }
        task += batch;
    }
    if served.is_err() {
        RKNPU2_INT8_STACK_DISABLED.store(true, core::sync::atomic::Ordering::Release);
        rearm_npu_reset();
        return Err(());
    }
    dma_output.sync_from_device_len(plan.output_rows * core::mem::size_of::<i32>());
    req.output_int32[..plan.output_rows].copy_from_slice(&output_buf[..plan.output_rows]);
    RKNPU2_INT8_STACK_CALLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    RKNPU2_INT8_STACK_TASKS.fetch_add(tasks as u64, core::sync::atomic::Ordering::Relaxed);
    record_npu_shape_dispatch(
        plan.output_rows,
        cols,
        true,
        crate::arch::aarch64::counter_value().wrapping_sub(dispatch_start),
    );
    Ok(LlmOffloadMode::Hardware)
}

/// Bounds the caller-supplied slices against the geometry the NPU will DMA,
/// mirroring `LlmQ4MatVecRequest::validate`.  The regcmd makes the engine
/// DMA `rows` int32 accumulators OUT to `output_int32` and `rows*row_bytes`
/// weight bytes IN from `weights_int8`; a slice shorter than that geometry
/// would be an out-of-bounds DMA write/read into the surrounding kernel heap.
/// Mirrored by `rknpu_int8_length_tests` in the host test crate — keep in sync.
fn int8_request_lengths_ok(
    rows: usize,
    row_bytes: usize,
    weights_len: usize,
    output_len: usize,
) -> bool {
    if rows == 0 {
        return false;
    }
    match rows.checked_mul(row_bytes) {
        Some(weight_bytes) => output_len >= rows && weights_len >= weight_bytes,
        None => false,
    }
}

/// Hard output-row ceiling for a SINGLE-TASK mtx512-style regcmd.
/// `DPU_DATA_CUBE_CHANNEL` (ops[62]) and `DPU_WDMA_SIZE_0` (ops[69])
/// encode `rows − 1` in a 13-bit field: the DPU computes only
/// `((rows−1) & 0x1FFF) + 1` output channels and silently never writes
/// the rest.  Board-proven 2026-07-04 by `npu int8-sweep`: every bundled
/// shape with rows > 8192 failed with exactly the truncated prefix
/// written (8960→768, 9216→1024, 10240→2048, 32000→7424, 32064→7488 —
/// mismatch counts matched the model bit-for-bit, incl. the mod-11
/// zero-row correction), every shape ≤ 8192 passed 23-geometry sweep.
/// Taller matvecs need chunked dispatch (multiple submits over row
/// slices) — until that lands, reject here so the LLM hot path falls
/// back to CPU SDOT instead of consuming silent garbage.
pub const RKNPU2_SINGLE_TASK_MAX_ROWS: usize = 8192;

/// Tall model shapes served by CHUNKED dispatch (rows above the 13-bit
/// single-task ceiling): each is `k ×` a bundled chunk blob with identical
/// cols.  Listed explicitly so `rknpu2_int8_geometries()` (and therefore
/// `npu int8-sweep`) exercises the chunk path end-to-end on silicon.
pub const RKNPU2_INT8_CHUNKED_SHAPES: &[(usize, usize)] = &[
    (8960, 1536),  // qwen2.5-1.5b w1/w3    = 2 × 4480×1536
    (9216, 2304),  // gemma-2-2b w1/w3      = 2 × 4608×2304
    (10240, 2560), // medgemma-4b w1/w3     = 2 × 5120×2560
    (32000, 2048), // tinyllama classifier  = 4 × 8000×2048
    (32064, 3072), // phi-3.5 classifier    = 6 × 5344×3072
];

/// Find the largest bundled mode-2 blob that tiles `rows` exactly for
/// chunked dispatch: same `cols/row_bytes`, chunk ≤ the 13-bit single-task
/// ceiling, 32-row aligned (TILED-layout contiguity: a chunk starting at
/// row r0 — a multiple of 32 — occupies bytes `r0*row_bytes ..` of the
/// full tiled weight buffer), and `rows % chunk == 0`.  Mirrored by the
/// host test crate — keep in sync.
fn int8_chunk_blob(
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[RknpuRegcmdBlob],
) -> Option<&RknpuRegcmdBlob> {
    blobs
        .iter()
        .filter(|b| {
            let b_rows = b.rows as usize;
            b.mode == RKNPU2_INT8_MODE
                && b.cols as usize == cols
                && b.row_bytes as usize == row_bytes
                && b_rows > 0
                && b_rows <= RKNPU2_SINGLE_TASK_MAX_ROWS
                && b_rows.is_multiple_of(32)
                && rows.is_multiple_of(b_rows)
        })
        .max_by_key(|b| b.rows)
}

/// Fail-closed validator for caller-planned grouped slices
/// (`LlmInt8MatVecRequest::core_slices`, 2026-08-21).  The only producer
/// (`int8_plan::plan_qkv_exact_3core_slices`) already guarantees every
/// property checked here; this re-check sits at the trust boundary because a
/// bad slice becomes a bad DMA address patch — a wrong `blob_index` selects
/// a wrong-geometry regcmd and a wrong weight/output offset makes the NPU
/// DMA outside the staged buffers.  Requires: the three slices partition
/// `[0, rows)` contiguously in core order 0/1/2, each 32-aligned and within
/// the single-task ceiling, offsets following the TILED / flat-i32
/// chunk-offset convention (`int8_chunk_offsets`), and each slice's blob
/// index resolving to a bundled mode-2 blob of exactly the slice geometry.
fn int8_core_slices_servable(
    slices: &[crate::drivers::rknpu::int8_plan::Int8CoreSlice; 3],
    rows: usize,
    cols: usize,
    row_bytes: usize,
) -> bool {
    let mut row_start = 0usize;
    for (core, slice) in slices.iter().enumerate() {
        let (Some(weight_off), Some(output_off)) =
            (row_start.checked_mul(row_bytes), row_start.checked_mul(4))
        else {
            return false;
        };
        // The grouped patcher narrows both offsets to u32 — reject anything
        // that would not survive the conversion instead of failing the
        // submit mid-batch.
        if u32::try_from(weight_off).is_err() || u32::try_from(output_off).is_err() {
            return false;
        }
        if slice.core != core
            || slice.row_start != row_start
            || slice.rows == 0
            || slice.rows % 32 != 0
            || slice.rows > RKNPU2_SINGLE_TASK_MAX_ROWS
            || slice.weight_offset_bytes != weight_off
            || slice.output_offset_bytes != output_off
        {
            return false;
        }
        let Some(blob) = RKNPU2_MATVEC_BLOBS.get(slice.blob_index) else {
            return false;
        };
        if blob.mode != RKNPU2_INT8_MODE
            || blob.rows as usize != slice.rows
            || blob.cols as usize != cols
            || blob.row_bytes as usize != row_bytes
        {
            return false;
        }
        let Some(next) = row_start.checked_add(slice.rows) else {
            return false;
        };
        row_start = next;
    }
    row_start == rows
}

/// Host-testable guard: INT8 is supported AND the geometry is servable —
/// either an exact single-task blob (rows within the 13-bit ceiling) or a
/// chunk blob that tiles it.  Mirrored verbatim by `rknpu_int8_lookup_tests`
/// in the host test crate — keep the two in sync.
fn int8_dispatch_precheck(
    caps_bits: u8,
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[RknpuRegcmdBlob],
) -> bool {
    if caps_bits & PrecisionCaps::INT8.0 == 0 {
        return false;
    }
    let exact = rows <= RKNPU2_SINGLE_TASK_MAX_ROWS
        && blobs.iter().any(|b| {
            b.mode == RKNPU2_INT8_MODE
                && b.rows as usize == rows
                && b.cols as usize == cols
                && b.row_bytes as usize == row_bytes
        });
    exact || int8_chunk_blob(rows, cols, row_bytes, blobs).is_some()
}

/// Split a too-tall INT8 geometry into `(hi, rem)` halves that are EACH
/// independently servable by the existing dispatch: `hi` tiles exactly by
/// some bundled chunk blob (32-row aligned slices stay contiguous in the
/// TILED weight layout, so the second dispatch reads at byte offset
/// `hi * row_bytes`), and `rem` has an exact single-task blob.  Built for
/// the Qwen2.5 classifier 151936x1536 — 151936 = 128 x 1187 (1187 prime)
/// admits no uniform 32-aligned tiling under the 13-bit ceiling, but
/// 18 x 8192 + 1 x 4480 works with bundled blobs.  Returns None when the
/// shape is already servable whole or no split exists.  Pure; greedy over
/// the LARGEST chunk blob so the bulk half stays 3-core-groupable.
pub fn int8_split_rows_for_dispatch(rows: usize, cols: usize) -> Option<(usize, usize)> {
    let blobs = RKNPU2_MATVEC_BLOBS;
    let row_bytes = cols;
    let servable_whole = (rows <= RKNPU2_SINGLE_TASK_MAX_ROWS
        && blobs.iter().any(|b| {
            b.mode == RKNPU2_INT8_MODE
                && b.rows as usize == rows
                && b.cols as usize == cols
                && b.row_bytes as usize == row_bytes
        }))
        || int8_chunk_blob(rows, cols, row_bytes, blobs).is_some();
    if servable_whole {
        return None;
    }
    let exact_blob = |r: usize| {
        r > 0
            && r <= RKNPU2_SINGLE_TASK_MAX_ROWS
            && blobs.iter().any(|b| {
                b.mode == RKNPU2_INT8_MODE
                    && b.rows as usize == r
                    && b.cols as usize == cols
                    && b.row_bytes as usize == row_bytes
            })
    };
    let mut best: Option<(usize, usize)> = None;
    for blob in blobs {
        if blob.mode != RKNPU2_INT8_MODE
            || blob.cols as usize != cols
            || blob.row_bytes as usize != row_bytes
        {
            continue;
        }
        let chunk = blob.rows as usize;
        if chunk == 0 || chunk > RKNPU2_SINGLE_TASK_MAX_ROWS || !chunk.is_multiple_of(32) {
            continue;
        }
        let mut k = rows / chunk;
        while k > 0 {
            let hi = k * chunk;
            let rem = rows - hi;
            if rem > 0 && exact_blob(rem) {
                if best.is_none_or(|(bh, _)| hi > bh) {
                    best = Some((hi, rem));
                }
                break; // larger k already tried first for this chunk size
            }
            k -= 1;
        }
    }
    best
}

/// Compile-time shape-only view of `RKNPU2_MATVEC_BLOBS` for the 3-core
/// planner.  Both hot-path callers (the INT8 dispatch below and
/// `llm_engine::run_int8` via `rknpu2_int8_planner_blob_shapes`) used to
/// rebuild a `Vec<Int8BlobShape>` from the static blob table on EVERY
/// matvec — a heap alloc + free per token per tensor on the decode loop,
/// right next to the per-matvec scratch pooling that exists precisely to
/// keep allocator churn off this path.  The blob table is immutable after
/// `build.rs` emits it, so the field projection is computed at compile
/// time and a per-matvec "lookup" is just a reference copy (2026-08-21).
/// `spin::Once` was considered and rejected: the crate's `spin`
/// dependency is built `default-features = false` with only the mutex
/// features (no `once`), and the tree has no existing Once/lazy-static
/// pattern to match — a const table is simpler than either.
static INT8_PLANNER_BLOB_SHAPES: [crate::drivers::rknpu::int8_plan::Int8BlobShape;
    RKNPU2_MATVEC_BLOBS.len()] = build_int8_planner_blob_shapes();

/// Const-context 1:1 field projection; the old runtime version was an
/// iterator `.map(..).collect()` over the same table.
const fn build_int8_planner_blob_shapes(
) -> [crate::drivers::rknpu::int8_plan::Int8BlobShape; RKNPU2_MATVEC_BLOBS.len()] {
    let mut shapes = [crate::drivers::rknpu::int8_plan::Int8BlobShape {
        rows: 0,
        cols: 0,
        row_bytes: 0,
        mode: 0,
        batch: 1,
    }; RKNPU2_MATVEC_BLOBS.len()];
    let mut i = 0;
    while i < RKNPU2_MATVEC_BLOBS.len() {
        let b = &RKNPU2_MATVEC_BLOBS[i];
        shapes[i] = crate::drivers::rknpu::int8_plan::Int8BlobShape {
            rows: b.rows,
            cols: b.cols,
            row_bytes: b.row_bytes,
            mode: b.mode,
            batch: 1,
        };
        i += 1;
    }
    shapes
}

/// Pure adapter for the 3-core planner: the shape-only view of the bundled
/// mode-2 regcmd blobs used by `rknpu::int8_plan`.  Returns the
/// compile-time-built static slice — callers must NOT rebuild this per
/// matvec (that was the allocator churn this replaced).
pub fn rknpu2_int8_planner_blob_shapes(
) -> &'static [crate::drivers::rknpu::int8_plan::Int8BlobShape] {
    &INT8_PLANNER_BLOB_SHAPES
}

/// Legacy shape-only view of the generated M>1 blob tier.  Runtime prefill
/// uses `int8_ork::prefill_m` instead of these static planners.
static INT8_BATCHED_PLANNER_BLOB_SHAPES: [crate::drivers::rknpu::int8_plan::Int8BlobShape;
    RKNPU2_MATVEC_BLOBS_BATCHED.len()] = build_int8_batched_planner_blob_shapes();

const fn build_int8_batched_planner_blob_shapes(
) -> [crate::drivers::rknpu::int8_plan::Int8BlobShape; RKNPU2_MATVEC_BLOBS_BATCHED.len()] {
    let mut shapes = [crate::drivers::rknpu::int8_plan::Int8BlobShape {
        rows: 0,
        cols: 0,
        row_bytes: 0,
        mode: 0,
        batch: 1,
    }; RKNPU2_MATVEC_BLOBS_BATCHED.len()];
    let mut i = 0;
    while i < RKNPU2_MATVEC_BLOBS_BATCHED.len() {
        let b = &RKNPU2_MATVEC_BLOBS_BATCHED[i];
        shapes[i] = crate::drivers::rknpu::int8_plan::Int8BlobShape {
            rows: b.rows,
            cols: b.cols,
            row_bytes: b.row_bytes,
            mode: b.mode,
            batch: b.batch,
        };
        i += 1;
    }
    shapes
}

/// Shape-only view of the bundled batched (M>1) mode-2 blobs — the prefill
/// tile planner's table.  Compile-time static; see above.
pub fn rknpu2_int8_batched_planner_blob_shapes(
) -> &'static [crate::drivers::rknpu::int8_plan::Int8BlobShape] {
    &INT8_BATCHED_PLANNER_BLOB_SHAPES
}

/// Reset the NPU before EVERY dispatch — exactly as mtx512 does
/// (`npu_reset` before every submit) and the RK3588 hardware requires.
///
/// REVERSED the reset-once "optimization" (3c7405c): board telemetry
/// 2026-07-04 proved it broke REPEATED dispatch.  The int8-sweep passed
/// 28/28 with reset-once ONLY because it dispatches each geometry exactly
/// ONCE; the LLM dispatches each geometry once per token, and the SECOND
/// dispatch of a shape failed (`llm status` showed npu=5 = one success per
/// `TinyLlama` unique geometry, then `cpu_fallbacks` for every repeat).  The
/// CNA/DPU state machine must be reset between jobs or the next job wedges.
/// Correctness over the ~ms/matvec reset cost — the NPU is now actually
/// used across a whole token instead of the first 5 matvecs.
#[inline]
fn ensure_npu_reset_once() {
    // Reset pulse per matvec with a tunable settle (`npu reset-us`, default
    // 20 µs/side — board-bisected 2026-07-10 at 900 MHz: stable and
    // bit-identical output down to 1 µs; the old 200k-spin settle was
    // ~8.4 ms/dispatch ≈ 72% of LLM token time, 0.77 → 2.67 tok/s).  The
    // dispatch path boosts the clock (ensure_npu_clock_once) BEFORE this
    // reset, so the pulse never runs at the ~49.5 MHz boot clock where a
    // short settle previously froze the LLM.  Which reset lines pulse is
    // `npu reset-mask` (default: all six).
    #[cfg(feature = "soc-rk3588")]
    crate::drivers::cru_rk3588::pulse_npu_reset_dispatch();
}

/// Quiesce the NPU after a failed/timed-out dispatch.  Previously a no-op
/// under the assumption "the next dispatch always resets" — but after the
/// LAST dispatch of a sweep/probe nothing ever resets, and a timed-out task
/// (e.g. a DCOMP-misconfigured int4 regcmd that never raises DPU-done) can
/// keep its DMA engines running against the scratch output buffer whose
/// lease the dispatcher has already dropped: rogue DMA into reused kernel
/// memory.  Board-correlated 2026-08-20 (DigiCyst): the UART console wedged
/// shortly after `int4-hw-sweep`/`int4-decode-sweep` runs whose final cases
/// were DISPATCH-ERR timeouts.  Pulse the full NPU reset here so a failed
/// dispatch never leaves hardware running.  The raw interrupt status was
/// already latched by the timeout path (`irq::last_raw_status`) before we
/// get here, so post-mortem diagnostics survive the reset.
#[inline]
fn rearm_npu_reset() {
    #[cfg(feature = "soc-rk3588")]
    crate::drivers::cru_rk3588::pulse_npu_reset();
}

/// Boost the NPU compute clock (CLK_NPU_DSU0) to the fast path exactly
/// ONCE, on the first LLM matvec dispatch.  Boot deliberately leaves the NPU
/// at a safe ~49.5 MHz (raising the clock without the vdd_npu rail set caused
/// all-zero output, 2026-07-02); the model-load path already boosts, but this
/// is the belt-and-suspenders guarantee that ANY route into the NPU dispatch
/// (auto-load, warm model, a load path that skips the boost) still runs the
/// hardware at full rate.  `npu_boost_max()` is idempotent: it raises the
/// vdd_npu rail to 850 mV and forces the 1000 MHz PVTPLL, stepping down to
/// forced 900 MHz (800 mV power-on default) or the GPLL path on failure.
#[cfg(feature = "soc-rk3588")]
static NPU_CLOCK_BOOSTED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Wall-clock ticks accumulated across all `llm_int8_matvec` dispatches.
/// Converted to microseconds by `npu_dispatch_us_total()`; surfaced in
/// `npu status` so a token's NPU-bound time is measurable, not guessed.
static NPU_DISPATCH_TICKS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Runtime fuse for the 3-core INT8 path. Secondary-core bring-up and grouped
/// 6144x2048 dispatch are now board-verified; keep the fuse so any grouped
/// submit failure can immediately fall back to the proven sequential path.
static RKNPU2_INT8_3CORE_DISABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Runtime mode for the fused-QKV exact-slice dispatch (2026-08-21): true =
/// PREFER the balanced 3-way row split (`plan_qkv_balanced_3core_slices`)
/// when the blob table tiles one with a shorter per-core critical path than
/// the per-projection split; false = per-projection only (the board-proven
/// 2026-08-21 default path).  Default true — with the bundled table the
/// only exact 3-way tiling any model has IS the per-projection split
/// (`TinyLlama` 2560 = 2048+256+256), which the chooser's strict-< rule
/// rejects, so the flag is inert until the host blob generator ships e.g.
/// 1024×2048 + 512×2048 blobs; it exists so the board A/B is
/// `npu qkv-split balanced|proj`, no reflash.  Gated
/// behind a toggle at all because the one mixed-blob 3-core board experiment
/// on record (2026-07-05, pre clock-boost) measured slower-than-sequential.
static RKNPU2_INT8_QKV_BALANCED_SPLIT: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

/// Runtime fuse for caller-planned 3-core slices on the fused-QKV dispatch
/// (the "uneven mixed-blob group": different regcmd geometries per core,
/// e.g. Qwen2.5-0.5B 1152 = 896-row Q blob on core 0 + 128-row K/V blobs on
/// cores 1/2).  DEFAULT DISABLED — board-convicted 2026-08-26 on the
/// Orange Pi 5B: with these groups active, greedy decode collapsed to a
/// fixed vocab token ("[HELP] [HELP]"); disabling JUST this route (3core
/// chunk fan-out still on) restored coherent output.  Every blob involved
/// passes `npu int8-sweep` (48/48) AND `npu core-bench` on all three cores
/// individually, and the grouped-submit code reads correct on audit — so
/// this is a mixed-geometry CONCURRENT-submit hardware interaction the
/// driver does not mitigate (the sweep never submits mixed regcmds in one
/// group).  Do not re-enable until `npu int8-sweep` covers caller-planned
/// mixed-geometry slice groups bit-exactly; the toggle exists for exactly
/// that re-validation, no reflash needed.
///
/// 2026-11-18 clearance (`DigiCyst`, branch feat/decode-phase0-bench):
/// `npu int8-group-sweep` -- the mixed-geometry caller-planned sweep asked
/// for above -- routes 9/9 PASS, xroute 3/3 PASS (grouped bit-identical to
/// single on the 0.5B, 1.5B and `TinyLlama` QKV shapes), `patch_rejects`=0;
/// decode with the group on gave coherent text in every run that day and
/// 2048x1536 went 357 -> 295 us per call.  Default ENABLED on this branch
/// at the operator's request; `npu qkv-3core off` restores the single task.
static RKNPU2_INT8_QKV_GROUP_DISABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

const NPU_SHAPE_STATS_SLOTS: usize = 16;

struct NpuShapeStatSlot {
    rows: core::sync::atomic::AtomicU32,
    cols: core::sync::atomic::AtomicU32,
    calls: core::sync::atomic::AtomicU64,
    grouped_calls: core::sync::atomic::AtomicU64,
    ticks: core::sync::atomic::AtomicU64,
    /// Strobe-to-done share of `ticks` (2026-11-17, E7); see
    /// `rknpu::job::device_wait_ticks_total`.
    dev_ticks: core::sync::atomic::AtomicU64,
}

/// `device_wait_ticks_total` as of the previous shape record.  The delta
/// since then is the device time of the dispatch being recorded.  A failed
/// dispatch records no shape, so its device time lands on the next
/// successful one; dispatch failures are rare enough (and visible in
/// `npu status`) that the per-shape average stays usable.
static NPU_SHAPE_DEV_TICKS_SEEN: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);

impl NpuShapeStatSlot {
    const fn new() -> Self {
        Self {
            rows: core::sync::atomic::AtomicU32::new(0),
            cols: core::sync::atomic::AtomicU32::new(0),
            calls: core::sync::atomic::AtomicU64::new(0),
            grouped_calls: core::sync::atomic::AtomicU64::new(0),
            ticks: core::sync::atomic::AtomicU64::new(0),
            dev_ticks: core::sync::atomic::AtomicU64::new(0),
        }
    }
}

static NPU_SHAPE_STATS: [NpuShapeStatSlot; NPU_SHAPE_STATS_SLOTS] =
    [const { NpuShapeStatSlot::new() }; NPU_SHAPE_STATS_SLOTS];

#[derive(Copy, Clone)]
pub struct NpuShapeStat {
    pub rows: u32,
    pub cols: u32,
    pub calls: u64,
    pub grouped_calls: u64,
    pub us_total: u64,
    /// Strobe-to-done microseconds inside `us_total`.
    pub dev_us_total: u64,
}

pub fn rknpu2_int8_3core_enabled() -> bool {
    !RKNPU2_INT8_3CORE_DISABLED.load(core::sync::atomic::Ordering::Acquire)
}

pub fn set_rknpu2_int8_3core_enabled(enabled: bool) {
    RKNPU2_INT8_3CORE_DISABLED.store(!enabled, core::sync::atomic::Ordering::Release);
}

/// `npu qkv-split balanced|proj` toggle state — see
/// `RKNPU2_INT8_QKV_BALANCED_SPLIT`.
pub fn rknpu2_int8_qkv_balanced_split() -> bool {
    RKNPU2_INT8_QKV_BALANCED_SPLIT.load(core::sync::atomic::Ordering::Acquire)
}

pub fn set_rknpu2_int8_qkv_balanced_split(balanced: bool) {
    RKNPU2_INT8_QKV_BALANCED_SPLIT.store(balanced, core::sync::atomic::Ordering::Release);
}

/// `npu qkv-3core on|off` toggle state — see `RKNPU2_INT8_QKV_GROUP_DISABLED`
/// for the 2026-08-26 board conviction behind the DISABLED default.
pub fn rknpu2_int8_qkv_group_enabled() -> bool {
    !RKNPU2_INT8_QKV_GROUP_DISABLED.load(core::sync::atomic::Ordering::Acquire)
}

pub fn set_rknpu2_int8_qkv_group_enabled(enabled: bool) {
    RKNPU2_INT8_QKV_GROUP_DISABLED.store(!enabled, core::sync::atomic::Ordering::Release);
}

// ---------------------------------------------------------------------------
// Batched (M>1) prefill-GEMM runtime controls (2026-10-06,
// docs/npu/BATCHED_PREFILL_GEMM.md bring-up item 5)
// ---------------------------------------------------------------------------

/// Batched prefill-GEMM cube layout — a PAIR of (input activation packing,
/// output accumulator readback order).  Board verdict 2026-10-07
/// (`DigiCyst`, full evidence in `docs/npu/BATCHED_PREFILL_GEMM.md)`: NONE of
/// these layouts — and no other member of the bijective vendor-cube
/// family — describes the generated M>1 blob on silicon: the baked output
/// strides write 16-B atoms at 64-B pitch (~1/4 of the logical cube,
/// aliased), and the written values fit no {input×output×weight-read}
/// permutation offline.  The vendor-derived `KPlaneNPlane` (input
/// [K/32][M][32] from `feature_data`, output [N/32][M][32] from the DPU
/// surface registers) was REFUTED on board 2026-10-07 — it stays in the
/// enum as the documented first hypothesis, not as a validated layout.
/// The runtime-synthesised ork path uses `RowMajor`; the other variants are
/// retained only as historical/generated-blob sweep hypotheses.  The sweep
/// latches a unique mm=0 winner into `npu_int8_prefill_layout`, while the
/// `npu prefill-batch` default remains OFF until that gate passes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Int8BatchedLayout {
    /// in [M][K] flat, out [M][N] flat (the M=1-degenerate identity).
    RowMajor,
    /// in [M][K] flat, out [N][M] flat.
    Interleaved,
    /// Vendor-derived primary: in [K/32][M][32], out [N/32][M][32].
    KPlaneNPlane,
    /// in [K/32][M][32], out [M][N] flat.
    KPlane,
    /// in [M][K] flat, out [N/32][M][32].
    NPlane,
}

/// THE single input-packing index: byte position of logical (token `mi`,
/// contraction `k`) in the `m * cols` int8 activation tile.
/// Mirrored by `int8_batched_layout_tests` in the host test crate — keep in
/// sync.
#[inline]
pub const fn int8_batched_in_index(
    layout: Int8BatchedLayout,
    batch: usize,
    cols: usize,
    mi: usize,
    k: usize,
) -> usize {
    match layout {
        Int8BatchedLayout::RowMajor
        | Int8BatchedLayout::Interleaved
        | Int8BatchedLayout::NPlane => mi * cols + k,
        Int8BatchedLayout::KPlaneNPlane | Int8BatchedLayout::KPlane => {
            (k / 32) * (batch * 32) + mi * 32 + (k % 32)
        }
    }
}

/// THE single output-readback index: position of logical (token `mi`,
/// output row `n`) in the `m * rows` int32 accumulator readback.
/// Mirrored by `int8_batched_layout_tests` in the host test crate — keep in
/// sync.
#[inline]
pub const fn int8_batched_out_index(
    layout: Int8BatchedLayout,
    batch: usize,
    rows: usize,
    mi: usize,
    n: usize,
) -> usize {
    match layout {
        Int8BatchedLayout::RowMajor | Int8BatchedLayout::KPlane => mi * rows + n,
        Int8BatchedLayout::Interleaved => n * batch + mi,
        Int8BatchedLayout::KPlaneNPlane | Int8BatchedLayout::NPlane => {
            (n / 32) * (batch * 32) + mi * 32 + (n % 32)
        }
    }
}

/// True when the layout's OUTPUT cube keeps each token's accumulator row
/// contiguous (the NEON slice-dequant fast path applies); plane-blocked and
/// interleaved orders take the scalar gather.
#[inline]
pub const fn int8_batched_out_row_contiguous(layout: Int8BatchedLayout) -> bool {
    matches!(
        layout,
        Int8BatchedLayout::RowMajor | Int8BatchedLayout::KPlane
    )
}

/// True when the layout's INPUT packing is plain [M][K] row-major (the
/// per-row contiguous quantise fast path applies); plane-blocked orders
/// scatter each quantised row through `int8_batched_in_index`.
#[inline]
pub const fn int8_batched_in_row_major(layout: Int8BatchedLayout) -> bool {
    matches!(
        layout,
        Int8BatchedLayout::RowMajor | Int8BatchedLayout::Interleaved | Int8BatchedLayout::NPlane
    )
}

/// `npu prefill-batch on|off` — DEFAULT OFF, and now PERMANENTLY OFF for
/// the generated-blob route: board run 2 (2026-10-07, `DigiCyst` — full
/// evidence chain in `docs/npu/BATCHED_PREFILL_GEMM.md`) proved the
/// `tools/rknpu_int8_gen` M>1 blobs structurally unusable: the baked DPU
/// output strides write only 16-B atoms at 64-B pitch (128 of 512 logical
/// accumulators at ≥4:1 aliasing — the rest are overwritten/unwritable),
/// so no input packing can yield a correct full cube.  The vendor
/// generator's m>1 stride formulas were never exercised at m>1 upstream
/// (the m=1 vendor captures bake the same degenerate `surf_stride`
/// 0x0FFFFFFD the formula emits at m=1).  The toggle, tile loop, and
/// selftest stay in-tree for a FUTURE capture-derived batched blob
/// The replacement `rknpu::int8_ork` synthesis is now present but remains
/// OFF until its sweep and K-chunk gate pass on silicon; until then the
/// prefill loop is the M=1 GEMV path byte-identically.
static RKNPU2_INT8_PREFILL_BATCH_DISABLED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

pub fn npu_int8_prefill_batch_enabled() -> bool {
    !RKNPU2_INT8_PREFILL_BATCH_DISABLED.load(core::sync::atomic::Ordering::Acquire)
}

pub fn set_npu_int8_prefill_batch_enabled(enabled: bool) {
    // Fail-closed (2026-10-07, generated-blob route board-refuted): arming
    // requires a PROVEN cube layout this boot — the selftest's unique
    // winner latch or an explicit operator `layout` pin.  Arming against
    // the refuted generated blobs would silently miscompute prefill.
    if enabled && !RKNPU2_INT8_BATCHED_LAYOUT_PROVEN.load(core::sync::atomic::Ordering::Acquire) {
        return;
    }
    RKNPU2_INT8_PREFILL_BATCH_DISABLED.store(!enabled, core::sync::atomic::Ordering::Release);
    // An operator verb outranks the load-time self-check for the rest of the
    // boot: `off` stops it re-arming, `on` keeps the pre-2026-12-05 meaning
    // (every servable shape, the operator vouches for it).
    NPU_PREFILL_OPERATOR_SET.store(true, core::sync::atomic::Ordering::Release);
    NPU_PREFILL_ANY_SHAPE.store(enabled, core::sync::atomic::Ordering::Release);
}

// ── Load-time self-arm (2026-12-05) ──────────────────────────────────────
// Batched prefill is ON by default on real silicon, but only per model and
// only after THIS boot's NPU reproduced the scalar reference bit for bit on
// that model's own shapes: the 64x64 layout sweep, then `dim x dim` (the
// full-K route of QKV / wo / gate-up) and `dim x hidden` (the K-chunked down
// projection) at the tile size.  Same idea as `llm_engine::pool_parity_probe`:
// the QEMU gates cannot exercise the NPU, so the board checks itself.  Any
// mismatch latches the path off for the boot (M=1 GEMV prefill, correct but
// slower).  Board evidence for the 1.5B shapes: `docs/npu/
// BATCHED_PREFILL_GEMM.md` runs 4-6 (280 tok/s at 92 tokens).  Build opt-out
// `NEXUSAI_NPU_PREFILL_BATCH=0`; runtime `npu prefill-batch off`.
static NPU_PREFILL_OPERATOR_SET: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static NPU_PREFILL_ANY_SHAPE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
static NPU_PREFILL_SELF_FAILED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);
/// `dim << 32 | hidden` of every model shape verified this boot (0 = empty).
static NPU_PREFILL_VERIFIED: [core::sync::atomic::AtomicU64; 4] =
    [const { core::sync::atomic::AtomicU64::new(0) }; 4];

fn prefill_shape_key(dim: usize, hidden: usize) -> u64 {
    ((dim as u64) << 32) | (hidden as u64 & 0xffff_ffff)
}

/// Engine gate: may a model of this geometry take the batched tier?
pub fn npu_int8_prefill_shape_ok(dim: usize, hidden: usize) -> bool {
    use core::sync::atomic::Ordering;
    if NPU_PREFILL_ANY_SHAPE.load(Ordering::Acquire) {
        return true;
    }
    let key = prefill_shape_key(dim, hidden);
    NPU_PREFILL_VERIFIED
        .iter()
        .any(|s| s.load(Ordering::Acquire) == key)
}

/// `true` when the load-time self-check found a mismatch this boot.
pub fn npu_int8_prefill_self_failed() -> bool {
    NPU_PREFILL_SELF_FAILED.load(core::sync::atomic::Ordering::Acquire)
}

/// Would [`npu_int8_prefill_self_arm`] run its checks for this geometry now?
pub fn npu_int8_prefill_self_arm_pending(dim: usize, hidden: usize) -> bool {
    use core::sync::atomic::Ordering;
    option_env!("NEXUSAI_NPU_PREFILL_BATCH_DEFAULT") != Some("0")
        && !NPU_PREFILL_OPERATOR_SET.load(Ordering::Acquire)
        && !NPU_PREFILL_SELF_FAILED.load(Ordering::Acquire)
        && !npu_int8_prefill_shape_ok(dim, hidden)
}

/// Re-run the K-chunked check for an armed geometry once the worker cores
/// are online.  A boot auto-load arms before `release_secondary_boot`, so its
/// `kchunk` check ran the pipelined dispatcher with no pool (serial
/// fallback); this run has the pool reading back while the NPU works.  None =
/// not applicable; `Some(false)` = mismatch, pipeline switched off (the
/// serial K-chunk loop the load-time check proved stays in use).
pub fn npu_int8_prefill_pipeline_recheck(dim: usize, hidden: usize) -> Option<bool> {
    use crate::drivers::rknpu::int8_ork;
    if !npu_int8_prefill_batch_enabled()
        || !npu_batched_pipeline()
        || !npu_int8_prefill_shape_ok(dim, hidden)
        || int8_ork::k_chunk_count(hidden)? <= 1
        || crate::kernel::llm_workers::worker_count() == 0
    {
        return None;
    }
    let m = npu_int8_prefill_tile_m()
        .min(int8_ork::max_m(dim)?)
        .min(int8_ork::max_m(hidden)?);
    let r = npu_int8_batched_shape_selftest(m, dim, hidden);
    if !r.ran {
        return None;
    }
    if !r.passed {
        set_npu_batched_pipeline(false);
    }
    Some(r.passed)
}

/// Verdict of [`npu_int8_prefill_self_arm`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefillSelfArm {
    /// All three checks passed; the batched tier serves this model at `m`.
    Armed { m: usize },
    /// This geometry was already verified this boot.
    Already,
    /// Not applicable: build opt-out, operator verb this boot, no live NPU,
    /// or a geometry the synthesis cannot serve.
    Skipped,
    /// A check ran and did not match; the path is latched off for the boot.
    Failed {
        stage: &'static str,
        mismatches: usize,
    },
}

/// Run the three bit-exact checks for one model geometry and arm on success.
pub fn npu_int8_prefill_self_arm(dim: usize, hidden: usize) -> PrefillSelfArm {
    use crate::drivers::rknpu::int8_ork;
    use core::sync::atomic::Ordering;
    if option_env!("NEXUSAI_NPU_PREFILL_BATCH_DEFAULT") == Some("0")
        || NPU_PREFILL_OPERATOR_SET.load(Ordering::Acquire)
        || NPU_PREFILL_SELF_FAILED.load(Ordering::Acquire)
    {
        return PrefillSelfArm::Skipped;
    }
    let key = prefill_shape_key(dim, hidden);
    if NPU_PREFILL_VERIFIED
        .iter()
        .any(|s| s.load(Ordering::Acquire) == key)
    {
        return PrefillSelfArm::Already;
    }
    let (Some(m_dim), Some(m_hidden)) = (int8_ork::max_m(dim), int8_ork::max_m(hidden)) else {
        return PrefillSelfArm::Skipped;
    };
    let m = npu_int8_prefill_tile_m().min(m_dim).min(m_hidden);
    if m < 2 {
        return PrefillSelfArm::Skipped;
    }
    let fail = |stage: &'static str, mismatches: usize| {
        NPU_PREFILL_SELF_FAILED.store(true, Ordering::Release);
        RKNPU2_INT8_PREFILL_BATCH_DISABLED.store(true, Ordering::Release);
        PrefillSelfArm::Failed { stage, mismatches }
    };
    if !RKNPU2_INT8_BATCHED_LAYOUT_PROVEN.load(Ordering::Acquire) {
        let sweep = npu_int8_batched_selftest(8, true);
        if !sweep.result.ran {
            return PrefillSelfArm::Skipped;
        }
        if !sweep.result.passed || !RKNPU2_INT8_BATCHED_LAYOUT_PROVEN.load(Ordering::Acquire) {
            return fail("layout", sweep.result.mismatches);
        }
    }
    for (stage, cols) in [("fullk", dim), ("kchunk", hidden)] {
        let r = npu_int8_batched_shape_selftest(m, dim, cols);
        if !r.ran {
            return PrefillSelfArm::Skipped;
        }
        if !r.passed {
            return fail(stage, r.mismatches);
        }
    }
    for slot in &NPU_PREFILL_VERIFIED {
        if slot
            .compare_exchange(0, key, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            RKNPU2_INT8_PREFILL_BATCH_DISABLED.store(false, Ordering::Release);
            return PrefillSelfArm::Armed { m };
        }
    }
    PrefillSelfArm::Skipped
}

/// True once a batched cube layout is PROVEN this boot: the selftest's
/// unique-mm=0 sweep winner latched it, or an operator pinned `layout`
/// by hand (bring-up override for another synthesis/layout).
static RKNPU2_INT8_BATCHED_LAYOUT_PROVEN: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Called by `npu_int8_batched_selftest` when the sweep latches a unique
/// winner (the board-proven layout).
fn mark_npu_int8_batched_layout_proven() {
    RKNPU2_INT8_BATCHED_LAYOUT_PROVEN.store(true, core::sync::atomic::Ordering::Release);
}

/// `npu prefill-batch layout <name>` — the cube layout the engine assumes
/// when packing batched inputs and mapping accumulators to (token, row).
/// The selftest LATCHES the winning layout automatically
/// (`npu_int8_batched_selftest` — unique mm=0 sweep combo only), so the
/// manual setter is the override/bring-up path.  Default `RowMajor`.
static RKNPU2_INT8_PREFILL_LAYOUT: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

impl Int8BatchedLayout {
    fn to_u32(self) -> u32 {
        match self {
            Self::RowMajor => 0,
            Self::Interleaved => 1,
            Self::KPlaneNPlane => 2,
            Self::KPlane => 3,
            Self::NPlane => 4,
        }
    }
    fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Interleaved,
            2 => Self::KPlaneNPlane,
            3 => Self::KPlane,
            4 => Self::NPlane,
            _ => Self::RowMajor,
        }
    }
    /// CLI names (`npu prefill-batch layout <name>`).
    pub fn name(self) -> &'static str {
        match self {
            Self::RowMajor => "rm",
            Self::Interleaved => "il",
            Self::KPlaneNPlane => "kpnp",
            Self::KPlane => "kp",
            Self::NPlane => "np",
        }
    }
    pub fn from_name(name: &[u8]) -> Option<Self> {
        match name {
            b"rm" => Some(Self::RowMajor),
            b"il" => Some(Self::Interleaved),
            b"kpnp" => Some(Self::KPlaneNPlane),
            b"kp" => Some(Self::KPlane),
            b"np" => Some(Self::NPlane),
            _ => None,
        }
    }
}

pub fn npu_int8_prefill_layout() -> Int8BatchedLayout {
    Int8BatchedLayout::from_u32(
        RKNPU2_INT8_PREFILL_LAYOUT.load(core::sync::atomic::Ordering::Acquire),
    )
}

pub fn set_npu_int8_prefill_layout(layout: Int8BatchedLayout) {
    RKNPU2_INT8_PREFILL_LAYOUT.store(layout.to_u32(), core::sync::atomic::Ordering::Release);
    // An explicit operator pin counts as proven (bring-up path for a
    // another synthesis/layout).
    mark_npu_int8_batched_layout_proven();
}

/// `npu irq on|off` toggle for the RKNPU IRQ-hybrid completion wait.
/// DEFAULT OFF — board regression 2026-08-21 (uniform +1.1 ms per submit,
/// decode 108 → 228 ms/tok on the 5B); see `rknpu::job::IRQ_WAIT_OPT_IN`.
pub fn set_irq_wait_opt_in(enabled: bool) {
    crate::drivers::rknpu::job::set_irq_wait_opt_in(enabled);
}

pub fn irq_wait_opt_in() -> bool {
    crate::drivers::rknpu::job::irq_wait_opt_in()
}

/// (`latch_wins`, `poll_wins`) from the IRQ-hybrid wait — live vs dead IRQ line.
pub fn irq_wait_counters() -> (u32, u32) {
    crate::drivers::rknpu::job::irq_wait_counters()
}

fn record_npu_shape_dispatch(rows: usize, cols: usize, grouped: bool, ticks: u64) {
    use core::sync::atomic::Ordering;

    let Ok(rows32) = u32::try_from(rows) else {
        return;
    };
    let Ok(cols32) = u32::try_from(cols) else {
        return;
    };
    let dev_now = crate::drivers::rknpu::job::device_wait_ticks_total();
    let dev_ticks = dev_now.wrapping_sub(NPU_SHAPE_DEV_TICKS_SEEN.swap(dev_now, Ordering::Relaxed));
    // Never report more device time than the dispatch itself took (a
    // concurrent dispatcher or a failed predecessor can inflate the delta).
    let dev_ticks = dev_ticks.min(ticks);

    let mut empty_slot = None;
    for (i, slot) in NPU_SHAPE_STATS.iter().enumerate() {
        let slot_rows = slot.rows.load(Ordering::Acquire);
        let slot_cols = slot.cols.load(Ordering::Acquire);
        if slot_rows == rows32 && slot_cols == cols32 {
            slot.calls.fetch_add(1, Ordering::Relaxed);
            if grouped {
                slot.grouped_calls.fetch_add(1, Ordering::Relaxed);
            }
            slot.ticks.fetch_add(ticks, Ordering::Relaxed);
            slot.dev_ticks.fetch_add(dev_ticks, Ordering::Relaxed);
            return;
        }
        if slot_rows == 0 && empty_slot.is_none() {
            empty_slot = Some(i);
        }
    }

    if let Some(i) = empty_slot {
        let slot = &NPU_SHAPE_STATS[i];
        if slot
            .rows
            .compare_exchange(0, rows32, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            slot.cols.store(cols32, Ordering::Release);
            slot.calls.store(1, Ordering::Release);
            slot.grouped_calls
                .store(u64::from(grouped), Ordering::Release);
            slot.ticks.store(ticks, Ordering::Release);
            slot.dev_ticks.store(dev_ticks, Ordering::Release);
        }
    }
}

pub fn npu_shape_stats() -> [NpuShapeStat; NPU_SHAPE_STATS_SLOTS] {
    use core::sync::atomic::Ordering;

    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let mut out = [NpuShapeStat {
        rows: 0,
        cols: 0,
        calls: 0,
        grouped_calls: 0,
        us_total: 0,
        dev_us_total: 0,
    }; NPU_SHAPE_STATS_SLOTS];
    for (dst, slot) in out.iter_mut().zip(NPU_SHAPE_STATS.iter()) {
        let rows = slot.rows.load(Ordering::Acquire);
        let cols = slot.cols.load(Ordering::Acquire);
        let calls = slot.calls.load(Ordering::Acquire);
        let grouped_calls = slot.grouped_calls.load(Ordering::Acquire);
        let ticks = slot.ticks.load(Ordering::Acquire);
        let dev_ticks = slot.dev_ticks.load(Ordering::Acquire);
        *dst = NpuShapeStat {
            rows,
            cols,
            calls,
            grouped_calls,
            us_total: ticks.saturating_mul(1_000_000) / hz,
            dev_us_total: dev_ticks.saturating_mul(1_000_000) / hz,
        };
    }
    out
}

/// Total microseconds spent inside NPU int8 matvec dispatch since boot.
/// One split's output block for the batched dispatcher's readback: token row
/// `mi` reads `src[mi*split_rows..]` and writes (or adds into, for K chunks
/// after the first) `dst[mi*dst_stride..][..split_rows]` only.
struct BatchedReadbackCtx {
    src: *const i32,
    split_rows: usize,
    dst: *mut i32,
    dst_stride: usize,
    accumulate: bool,
    /// Invalidate this row's source cache lines before reading them (the
    /// dispatcher skipped its whole-buffer invalidate).
    invalidate: bool,
}
// SAFETY: rows touch disjoint destination ranges; both buffers outlive the
// blocking pool call.
unsafe impl Sync for BatchedReadbackCtx {}

fn batched_readback_row(c: &BatchedReadbackCtx, mi: usize) {
    if c.invalidate {
        // The NPU wrote this range; the CPU never writes the output buffer,
        // so dropping the covering lines (shared edge lines included, even
        // ones a neighbouring row already read) loses nothing.
        let start = c.src as usize + mi * c.split_rows * core::mem::size_of::<i32>();
        crate::arch::aarch64::invalidate_data_cache_range(
            start,
            start + c.split_rows * core::mem::size_of::<i32>(),
        );
    }
    // SAFETY: bounds checked by the dispatcher before the fan-out; mi < m.
    let (src, dst) = unsafe {
        (
            core::slice::from_raw_parts(c.src.add(mi * c.split_rows), c.split_rows),
            core::slice::from_raw_parts_mut(c.dst.add(mi * c.dst_stride), c.split_rows),
        )
    };
    if c.accumulate {
        for (d, &v) in dst.iter_mut().zip(src) {
            *d = d.wrapping_add(v);
        }
    } else {
        dst.copy_from_slice(src);
    }
}

/// One token row of a K chunk's activations for the batched dispatcher: copy
/// `len` real columns, zero the padded tail, clean the row for the NPU.
struct BatchedInputCtx {
    src: *const i8,
    cols: usize,
    start: usize,
    len: usize,
    task_len: usize,
    dst: *mut i8,
}
// SAFETY: rows write disjoint destination ranges; both buffers outlive the
// blocking pool call.
unsafe impl Sync for BatchedInputCtx {}

fn batched_input_row(c: &BatchedInputCtx, mi: usize) {
    // SAFETY: the dispatcher checked input_int8.len() >= m * cols and leased
    // m * task_len bytes per half; mi < m, start + len <= cols.
    let (src, row) = unsafe {
        (
            core::slice::from_raw_parts(c.src.add(mi * c.cols + c.start), c.len),
            core::slice::from_raw_parts_mut(c.dst.add(mi * c.task_len), c.task_len),
        )
    };
    row[..c.len].copy_from_slice(src);
    // Padded tail chunk: zero activations against zero weights.
    row[c.len..].fill(0);
    let va = row.as_ptr() as usize;
    crate::arch::aarch64::clean_data_cache_range(va, va + c.task_len);
}

/// One pool job of the pipelined K-chunk loop: read the previous chunk back
/// and pack the next chunk's activations while the NPU runs the current one.
struct BatchedPipeCtx {
    rb: [Option<BatchedReadbackCtx>; 3],
    inp: Option<BatchedInputCtx>,
}

fn batched_pipe_row(c: &BatchedPipeCtx, mi: usize) {
    for rb in c.rb.iter().flatten() {
        batched_readback_row(rb, mi);
    }
    if let Some(inp) = &c.inp {
        batched_input_row(inp, mi);
    }
}

/// Where the batched (M>1) INT8 dispatcher spends its time per K chunk
/// (2026-12-05: 115 of 269 ms of a 92-token prefill's driver time was not
/// hardware wait).  0 input copy + clean, 1 weight address / regcmd
/// synthesis, 2 submit + wait (incl. any retry), 3 output cache invalidate,
/// 4 output readback.  Ticks since boot; `npu_batched_drv_us` converts.
pub const BATCHED_DRV_PHASES: usize = 5;
static NPU_BATCHED_DRV_TICKS: [core::sync::atomic::AtomicU64; BATCHED_DRV_PHASES] =
    [const { core::sync::atomic::AtomicU64::new(0) }; BATCHED_DRV_PHASES];

#[inline]
fn batched_drv_phase(idx: usize, last: &mut u64) {
    let now = crate::arch::aarch64::counter_value();
    NPU_BATCHED_DRV_TICKS[idx].fetch_add(
        now.wrapping_sub(*last),
        core::sync::atomic::Ordering::Relaxed,
    );
    *last = now;
}

/// Microseconds per dispatcher phase since boot (see `NPU_BATCHED_DRV_TICKS`).
pub fn npu_batched_drv_us() -> [u64; BATCHED_DRV_PHASES] {
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    core::array::from_fn(|i| {
        NPU_BATCHED_DRV_TICKS[i]
            .load(core::sync::atomic::Ordering::Relaxed)
            .saturating_mul(1_000_000)
            / hz
    })
}

/// Ticks the batched (M>1) INT8 dispatcher spent between submit and DPU
/// done, and the number of submit groups.  The rest of the dispatch time is
/// input copy, cache sync and the output interleave.
static NPU_BATCHED_WAIT_TICKS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
static NPU_BATCHED_SUBMITS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// `(microseconds waiting on the hardware, submit groups)` since boot.
pub fn npu_batched_wait_totals() -> (u64, u64) {
    let ticks = NPU_BATCHED_WAIT_TICKS.load(core::sync::atomic::Ordering::Relaxed);
    let hz = crate::arch::aarch64::counter_frequency_hz();
    let us = if hz == 0 {
        0
    } else {
        ticks.saturating_mul(1_000_000) / hz
    };
    (
        us,
        NPU_BATCHED_SUBMITS.load(core::sync::atomic::Ordering::Relaxed),
    )
}

/// The M=1 int8 dispatcher's own share of a call (2026-12-19), beside
/// `job::group_phase_totals`: 0 = entry to the first submit (checks, blob
/// lookup, leases, input copy and clean, slice plan, regcmd patch), 1 =
/// last completion to return (output invalidate + copy to the caller).
/// Counted for the two three-core routes only.  Raw counter ticks.
static INT8_CALL_PHASE_TICKS: [core::sync::atomic::AtomicU64; 2] = [
    core::sync::atomic::AtomicU64::new(0),
    core::sync::atomic::AtomicU64::new(0),
];
static INT8_CALL_PHASE_CALLS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn record_int8_call_phases(prep_ticks: u64, read_ticks: u64) {
    use core::sync::atomic::Ordering;
    INT8_CALL_PHASE_TICKS[0].fetch_add(prep_ticks, Ordering::Relaxed);
    INT8_CALL_PHASE_TICKS[1].fetch_add(read_ticks, Ordering::Relaxed);
    INT8_CALL_PHASE_CALLS.fetch_add(1, Ordering::Relaxed);
}

/// Per-call averages in nanoseconds for `npu status`:
/// `(calls, prep, read, group submits, [iommu prepare, program, wait, after])`.
/// The four group figures are per GROUP SUBMIT (a tall shape runs several
/// per call).
pub fn npu_int8_dispatch_phase_ns() -> (u64, u64, u64, u64, [u64; 4]) {
    use core::sync::atomic::Ordering;
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let ns = |ticks: u64, n: u64| -> u64 {
        if n == 0 {
            0
        } else {
            (u128::from(ticks) * 1_000_000_000 / u128::from(hz) / u128::from(n)) as u64
        }
    };
    let calls = INT8_CALL_PHASE_CALLS.load(Ordering::Relaxed);
    let (group, submits) = crate::drivers::rknpu::job::group_phase_totals();
    (
        calls,
        ns(INT8_CALL_PHASE_TICKS[0].load(Ordering::Relaxed), calls),
        ns(INT8_CALL_PHASE_TICKS[1].load(Ordering::Relaxed), calls),
        submits,
        [
            ns(group[0], submits),
            ns(group[1], submits),
            ns(group[2], submits),
            ns(group[3], submits),
        ],
    )
}

pub fn npu_dispatch_us_total() -> u64 {
    let ticks = NPU_DISPATCH_TICKS.load(core::sync::atomic::Ordering::Relaxed);
    let hz = crate::arch::aarch64::counter_frequency_hz();
    if hz == 0 {
        0
    } else {
        ticks.saturating_mul(1_000_000) / hz
    }
}

#[inline]
fn ensure_npu_clock_once() {
    #[cfg(feature = "soc-rk3588")]
    {
        use core::sync::atomic::Ordering;
        if !NPU_CLOCK_BOOSTED.swap(true, Ordering::AcqRel) {
            crate::drivers::cru_rk3588::npu_boost_max();
        }
    }
}

/// Once-flag for the first-of-boot INT8 submit warm-up (board wedge
/// 2026-09-13), covering EVERY dispatch route.  The FIRST submit after
/// boot -- on any route -- can return
/// the 0x300 DPU-done pair while the int32 output buffer reads back all
/// zeros — the compute never ran (docs/npu-session-handoff.md:19).
/// Fingerprint on the Orange Pi 5B: `ai nxgraph selftest` as the first NPU
/// command of a boot fails with matvec 1 all-zero / matvec 2 correct
/// (`max_rel` = 0.616, the exact host-simulated "job 1 zero / job 2
/// correct" value), while the identical dispatcher passes when any earlier
/// submit ran (`npu int8-selftest` first → PASS, and every later dispatch
/// in that boot).  All per-boot one-shots fire inside that first dispatch
/// — the clock boost + `vdd_npu` 800→850 mV ramp + PVTPLL select
/// (`ensure_npu_clock_once` above; its 2026-07-02 note records this exact
/// all-zero signature for a clock raise without the rail), the reset
/// pulse, and the first IOMMU-bypass force (`job::force_mmu_bypass_for_core`)
/// — compressed into the ~ms before the first `PC_OP_EN` strobe, whereas
/// mtx512 and the LLM model-load path boost long before their first
/// strobe.  A wedged job still asserts DPU-done, so the only in-band
/// recovery is to submit the SAME job again: the int8 matvec is a pure
/// function of (input, weights) → output and the readback region is fully
/// overwritten per dispatch (see the no-pre-zero note in
/// `rknpu_run_llm_int8_matvec`), so whichever attempt actually computes
/// leaves correct data — board-proven by the selftest's matvec 2.  This is
/// NOT the removed raw-status-heuristic resubmit (job.rs header): it is
/// unconditional, once per boot, uses the proven program sequence, and
/// completes fully before the dispatch proceeds, so no stale done bits
/// can leak into a later wait window.
///
/// SCOPE (corrected 2026-09-14): this token was originally consumed inside
/// the SEQUENTIAL chunk loop only, which `rknpu_run_llm_int8_matvec` reaches
/// LAST -- the grouped 3-core path returns before it and the chunk fan-out
/// path skips it.  3-core is on by default, so the LLM's first matvec of a
/// boot took an unwarmed route and token 1 still decoded from zeros after
/// the fix was flashed.  It is now taken ONCE at the top of the dispatcher
/// and honoured by all three routes, because the wedge is a property of the
/// first submit after boot, not of any one route.  The token is consumed at
/// decision time even if the submit then fails — the warm-up targets the
/// silent-zero wedge, not timeouts.  A route that warms and then falls
/// through (grouped failure -> sequential) leaves the NPU already warm, so
/// the fallback correctly does not warm again.
static NPU_INT8_FIRST_DISPATCH_PRIMED: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Consume the first-of-boot warm-resubmit token: returns true exactly
/// once per boot.  The steady-state fast path is a single Acquire load —
/// no measurable per-matvec cost on the decode hot loop.
#[inline]
fn take_int8_warm_resubmit_once() -> bool {
    use core::sync::atomic::Ordering;
    if NPU_INT8_FIRST_DISPATCH_PRIMED.load(Ordering::Acquire) {
        return false;
    }
    !NPU_INT8_FIRST_DISPATCH_PRIMED.swap(true, Ordering::AcqRel)
}

/// Reusable DMA scratch for the dispatch hot path (regcmd copy, quantised
/// input, int32 output).  A fresh `alloc_coherent` per matvec pays
/// page-aligned alloc + full zeroing every call; the pool amortises that
/// to once per size high-water mark (regcmd ≤4 KiB, input ≤ cols bytes,
/// output ≤ rows*8 — ~300 KiB total after the classifier shapes).  The
/// mutex guards only the take/return instants; actual buffer use is
/// serialised by `job::MAILBOX_BUSY`.
struct Int8Scratch {
    regcmd: Option<crate::drivers::rknpu::mem::DmaBuffer>,
    input: Option<crate::drivers::rknpu::mem::DmaBuffer>,
    output: Option<crate::drivers::rknpu::mem::DmaBuffer>,
}

static INT8_SCRATCH: spin::Mutex<Int8Scratch> = spin::Mutex::new(Int8Scratch {
    regcmd: None,
    input: None,
    output: None,
});

/// RAII lease over the pooled scratch buffers: buffers return to the pool
/// on Drop, covering every early-`?` exit in the dispatcher.
struct ScratchLease {
    regcmd: Option<crate::drivers::rknpu::mem::DmaBuffer>,
    input: Option<crate::drivers::rknpu::mem::DmaBuffer>,
    output: Option<crate::drivers::rknpu::mem::DmaBuffer>,
}

impl ScratchLease {
    fn take(regcmd_len: usize, input_len: usize, output_len: usize) -> Option<Self> {
        fn get(
            slot: &mut Option<crate::drivers::rknpu::mem::DmaBuffer>,
            need: usize,
        ) -> Option<crate::drivers::rknpu::mem::DmaBuffer> {
            match slot.take() {
                Some(b) if b.len() >= need => Some(b),
                // Too small (or absent): drop the old buffer first, then
                // grow — alloc_coherent zero-fills, so a grown buffer is
                // as clean as a fresh one.
                _ => crate::drivers::rknpu::mem::alloc_coherent(need),
            }
        }
        let mut pool = INT8_SCRATCH.lock();
        let regcmd = get(&mut pool.regcmd, regcmd_len)?;
        let input = get(&mut pool.input, input_len)?;
        let output = get(&mut pool.output, output_len)?;
        Some(ScratchLease {
            regcmd: Some(regcmd),
            input: Some(input),
            output: Some(output),
        })
    }

    #[inline]
    fn regcmd(&self) -> &crate::drivers::rknpu::mem::DmaBuffer {
        self.regcmd.as_ref().expect("lease holds regcmd until drop")
    }
    #[inline]
    fn input(&self) -> &crate::drivers::rknpu::mem::DmaBuffer {
        self.input.as_ref().expect("lease holds input until drop")
    }
    #[inline]
    fn output(&self) -> &crate::drivers::rknpu::mem::DmaBuffer {
        self.output.as_ref().expect("lease holds output until drop")
    }
}

impl Drop for ScratchLease {
    fn drop(&mut self) {
        let mut pool = INT8_SCRATCH.lock();
        if let Some(b) = self.regcmd.take() {
            pool.regcmd = Some(b);
        }
        if let Some(b) = self.input.take() {
            pool.input = Some(b);
        }
        if let Some(b) = self.output.take() {
            pool.output = Some(b);
        }
    }
}

/// Pooled per-core regcmd scratch for the 3-core grouped dispatch — the
/// preferred fast path for the LLM FFN/QKV matvecs.  Each core needs its own
/// regcmd buffer with a distinct PA, so the single-core `Int8Scratch` (one
/// regcmd slot) can't serve it.  Without this pool the grouped path did three
/// fresh `alloc_coherent` calls PER MATVEC — page-aligned alloc + full zeroing
/// + free every time — which is exactly the per-matvec allocation floor the
///   single-core pool (commit 3c7405c) was built to kill, re-introduced on the
///   now-hotter path (dozens of grouped matvecs per token).  The buffers are
///   fully overwritten (`copy_from_slice(template)` + patch) every use, so
///   reuse needs no re-zeroing; the mutex guards only take/return, the buffers'
///   use is serialised by `job::MAILBOX_BUSY`.
struct GroupedRegcmdScratch {
    bufs: [Option<crate::drivers::rknpu::mem::DmaBuffer>; 3],
}

static GROUPED_REGCMD_SCRATCH: spin::Mutex<GroupedRegcmdScratch> =
    spin::Mutex::new(GroupedRegcmdScratch {
        bufs: [None, None, None],
    });

struct GroupedRegcmdLease {
    bufs: [Option<crate::drivers::rknpu::mem::DmaBuffer>; 3],
}

impl GroupedRegcmdLease {
    fn take(lens: [usize; 3]) -> Option<Self> {
        fn get(
            slot: &mut Option<crate::drivers::rknpu::mem::DmaBuffer>,
            need: usize,
        ) -> Option<crate::drivers::rknpu::mem::DmaBuffer> {
            match slot.take() {
                Some(b) if b.len() >= need => Some(b),
                // Too small (or absent): drop the old buffer, then grow.  The
                // whole template is copied over before submit, so a grown
                // buffer needs no extra zeroing.
                _ => crate::drivers::rknpu::mem::alloc_coherent(need),
            }
        }
        let mut pool = GROUPED_REGCMD_SCRATCH.lock();
        let b0 = get(&mut pool.bufs[0], lens[0])?;
        let b1 = get(&mut pool.bufs[1], lens[1])?;
        let b2 = get(&mut pool.bufs[2], lens[2])?;
        Some(GroupedRegcmdLease {
            bufs: [Some(b0), Some(b1), Some(b2)],
        })
    }

    #[inline]
    fn buf(&self, i: usize) -> &crate::drivers::rknpu::mem::DmaBuffer {
        self.bufs[i].as_ref().expect("lease holds buf until drop")
    }
}

impl Drop for GroupedRegcmdLease {
    fn drop(&mut self) {
        let mut pool = GROUPED_REGCMD_SCRATCH.lock();
        for (slot, held) in pool.bufs.iter_mut().zip(self.bufs.iter_mut()) {
            if let Some(b) = held.take() {
                *slot = Some(b);
            }
        }
    }
}

/// Shared RKNPU2 INT8 (w8a8) matvec dispatcher used by both `Rk3588Npu`
/// and `Rk3588sNpu`.  Mirrors `rknpu_run_llm_q4_matvec` but for the
/// `RKNN_INT8_MM_INT8_TO_INT32` mode: it copies the looked-up template
/// blob into a pooled scratch buffer and patches the 3 baked absolute
/// addresses (input/weight/output) with the runtime PAs before submit.
/// Re-entrancy: the pooled scratch is leased per call and the MMIO
/// submit is serialised by `job::MAILBOX_BUSY`.
fn rknpu_run_llm_int8_matvec(
    base: usize,
    caps: &PrecisionCaps,
    req: &mut LlmInt8MatVecRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    let dispatch_start = crate::arch::aarch64::counter_value();
    if !int8_dispatch_precheck(
        caps.0,
        req.rows,
        req.cols,
        req.row_bytes,
        RKNPU2_MATVEC_BLOBS,
    ) {
        return Err(());
    }
    // Bound the caller slices against the DMA geometry BEFORE we hand the
    // engine their physical addresses — a short output_int32/weights_int8
    // would otherwise be an out-of-bounds DMA into the kernel heap.
    let staged_weights_len = req.weights_dma.map(|(_, len)| len);
    if !int8_request_lengths_ok(
        req.rows,
        req.row_bytes,
        staged_weights_len.unwrap_or(req.weights_int8.len()),
        req.output_int32.len(),
    ) {
        return Err(());
    }
    // Resolve the regcmd: exact single-task blob when rows fit the 13-bit
    // ceiling, else the largest chunk blob that tiles `rows` exactly (chunked
    // dispatch = `rows/chunk_rows` sequential submits over 32-aligned row
    // slices; the TILED weight layout makes each slice contiguous).
    let exact = if req.rows <= RKNPU2_SINGLE_TASK_MAX_ROWS {
        lookup_rknpu2_matvec_regcmd(req.rows, req.cols, req.row_bytes, RKNPU2_INT8_MODE)
    } else {
        None
    };
    let (chunk_rows, regcmd) = if let Some(bytes) = exact {
        (req.rows, bytes)
    } else {
        let b = int8_chunk_blob(req.rows, req.cols, req.row_bytes, RKNPU2_MATVEC_BLOBS).ok_or(())?;
        (b.rows as usize, b.regcmd)
    };

    let output_bytes = req
        .rows
        .checked_mul(core::mem::size_of::<u64>())
        .ok_or(())?;
    // Pooled scratch for the small per-call buffers (regcmd/input/output) —
    // amortises page-aligned alloc + zeroing to the size high-water mark.
    let lease = ScratchLease::take(regcmd.len(), req.input_int8.len(), output_bytes).ok_or(())?;
    let dma_regcmd = lease.regcmd();
    let dma_input = lease.input();
    let dma_output = lease.output();
    // Weights: pre-staged callers (the LLM hot path) pass `weights_dma` and
    // we skip the per-call alloc + full-matrix memcpy — for an FFN tensor
    // that copy is megabytes PER TOKEN and dwarfs the NPU compute itself.
    // Unstaged callers (selftest/sweep) still get the copy-in path.
    let dma_weights = match req.weights_dma {
        Some(_) => None,
        None => Some(crate::drivers::rknpu::mem::alloc_coherent(req.weights_int8.len()).ok_or(())?),
    };

    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    // M=1 INT8→INT32 output is a FLAT i32 array (mtx512 matmul_int8.c reads
    // `i32[n-1]` for M=1).  Board-confirmed 2026-07-04: a u64-lane view here
    // aliased row r to i32[2r] — row 0 correct, 58/64 rows wrong, matching the
    // CPU reference exactly under the aliasing model.  The allocation keeps
    // 8 bytes/row of slack for DMA safety.
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let output_buf = unsafe {
        core::slice::from_raw_parts_mut(
            dma_output.va().cast::<i32>(),
            dma_output.len() / core::mem::size_of::<i32>(),
        )
    };

    if regcmd.len() > regcmd_buf.len() || regcmd.len() < INT8_OUTPUT_ADDR_BYTE + 4 {
        return Err(());
    }
    regcmd_buf[..regcmd.len()].copy_from_slice(regcmd);
    // Plain memcpy of the activation bytes (2026-10-06): the old element-wise
    // `*dst = src as u8` zip loop defeated vectorisation and cost several µs
    // per matvec at cols=8960 — pure CPU-side waste on the submit path.
    // Safety: the request slice is live for the call; the cast is a u8 view of the same bytes, input_bytes/weight_bytes were bounded against it above.
    let input_src = unsafe {
        core::slice::from_raw_parts(req.input_int8.as_ptr().cast::<u8>(), req.input_int8.len())
    };
    input_buf[..req.input_int8.len()].copy_from_slice(input_src);
    if let Some(w) = dma_weights.as_ref() {
        // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
        let weights_buf = unsafe { core::slice::from_raw_parts_mut(w.va(), w.len()) };
        // Safety: the request slice is live for the call; the cast is a u8 view of the same bytes, input_bytes/weight_bytes were bounded against it above.
        let weights_src = unsafe {
            core::slice::from_raw_parts(
                req.weights_int8.as_ptr().cast::<u8>(),
                req.weights_int8.len(),
            )
        };
        weights_buf[..req.weights_int8.len()].copy_from_slice(weights_src);
    }
    // NO pre-zero of `output_buf` and NO `dma_output.sync_to_device()`
    // (2026-08-21): the output buffer is WRITE-ONLY for the NPU — every
    // dispatch route below fully overwrites the readback region before the
    // CPU touches it.  Verified per route: the exact single-task regcmd
    // writes all `rows` flat i32 accumulators (rows ≤ 8192, inside the
    // 13-bit DPU_DATA_CUBE_CHANNEL ceiling — taller shapes are rejected,
    // see `RKNPU2_SINGLE_TASK_MAX_ROWS`); chunked dispatch (sequential or
    // 3-core fan-out) submits `rows/chunk_rows` chunk regcmds whose output
    // offsets `r0*4` tile `[0, rows)` exactly (`rows % chunk_rows == 0` is
    // a blob-selection precondition), and any multicore batch failure
    // falls back to the sequential loop which rewrites every chunk; the
    // grouped 3-core path's slices partition `[0, rows)` exactly
    // (`rows % 96 == 0` ⇒ `rows/3` per core, offsets 0 / s·4 / 2s·4 — or,
    // for caller-planned uneven slices (fused-QKV trim, 2026-08-21), by the
    // planner's contiguous construction, re-validated here by
    // `int8_core_slices_servable`).
    // The old `for item { *item = 0 }` + full-buffer clean wrote and
    // pushed `rows*4` bytes to DRAM per matvec for data the DPU was about
    // to overwrite anyway — pure waste on a decode loop that is ~98%
    // DDR-bandwidth-bound (docs/npu/int4-finalize-prompt.md).  Stale lines
    // are harmless: the only CPU read happens after `sync_from_device`
    // (invalidate-only) post-completion, which re-fetches whatever the
    // NPU actually wrote.

    let input_pa = dma_input.iova();
    // Pre-staged weights carry their own PA (sync'd by the owner at staging
    // time); the copy-in path uses the buffer allocated above.
    let weight_pa = match (req.weights_dma, dma_weights.as_ref()) {
        (Some((pa, _)), _) => pa,
        (None, Some(w)) => w.iova(),
        (None, None) => return Err(()),
    };
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();

    // Ranged syncs (2026-10-06): the pooled input/output buffers are sized to
    // a per-boot high-water mark, so a full-buffer sync would clean/invalidate
    // megabytes of untouched lines per matvec — see `sync_to_device_len`.
    dma_input.sync_to_device_len(req.input_int8.len());
    if let Some(w) = dma_weights.as_ref() {
        w.sync_to_device_len(req.weights_int8.len());
    }
    // Deliberately NO `dma_output.sync_to_device()`: write-only buffer, see
    // the full-overwrite rationale above.  Cleaning it would push `rows*4`
    // bytes of soon-to-be-overwritten data to DRAM on every matvec.
    // Guarantee the NPU runs on the fast clock path before the first submit —
    // boot leaves it at a safe ~49.5 MHz and the model-load boost may
    // not have run on every route into dispatch.  One-shot; idempotent.
    ensure_npu_clock_once();
    // Reset ONCE per boot, not per matvec: the GPL driver only resets on
    // timeout, and back-to-back reset-free submits are board-proven
    // (int8-sweep 28/28 incl. multi-chunk tall shapes).  A pulse costs
    // ~ms — per-matvec it was ~8.3 ms of fixed overhead.  Any dispatch
    // error re-arms so the NEXT call starts from a clean reset.
    ensure_npu_reset_once();

    // Planner shapes come from the compile-time static table — the old
    // per-matvec `Vec<Int8BlobShape>` rebuild (heap alloc + free on the
    // decode hot loop) was replaced 2026-08-21; see
    // `INT8_PLANNER_BLOB_SHAPES`.
    let blob_shapes = rknpu2_int8_planner_blob_shapes();
    let three_core = if RKNPU2_INT8_3CORE_DISABLED.load(core::sync::atomic::Ordering::Acquire) {
        None
    } else if let Some(slices) = req.core_slices {
        // Caller-planned UNEVEN slices (fused-QKV k/v trim, 2026-08-21):
        // validated against the blob table and the partition invariant
        // before use; on any mismatch, fail closed to the internal
        // equal-slice planner (then the chunked path below).
        if int8_core_slices_servable(&slices, req.rows, req.cols, req.row_bytes) {
            Some(slices)
        } else {
            crate::drivers::rknpu::int8_plan::plan_3core_slices(
                req.rows,
                req.cols,
                req.row_bytes,
                blob_shapes,
                RKNPU2_INT8_MODE,
                RKNPU2_SINGLE_TASK_MAX_ROWS,
            )
        }
    } else {
        crate::drivers::rknpu::int8_plan::plan_3core_slices(
            req.rows,
            req.cols,
            req.row_bytes,
            blob_shapes,
            RKNPU2_INT8_MODE,
            RKNPU2_SINGLE_TASK_MAX_ROWS,
        )
    };
    // First-of-boot warm-up decision, made ONCE per dispatch and before any
    // route is chosen, so whichever route runs the boot's first submit is the
    // one that warms.  See `NPU_INT8_FIRST_DISPATCH_PRIMED`.
    let warm_first_of_boot = take_int8_warm_resubmit_once();
    let submit_start = crate::arch::aarch64::counter_value();
    let mut grouped_submit_failed = false;
    let grouped_ok = if let Some(slices) = three_core {
        // Slice blobs by reference: the grouped patcher (2026-10-02) reads
        // each blob's own `.offsets` sidecar fields, so the template alone
        // is no longer sufficient here.
        let slice_blobs = [
            &RKNPU2_MATVEC_BLOBS[slices[0].blob_index],
            &RKNPU2_MATVEC_BLOBS[slices[1].blob_index],
            &RKNPU2_MATVEC_BLOBS[slices[2].blob_index],
        ];
        let regcmds = [
            slice_blobs[0].regcmd,
            slice_blobs[1].regcmd,
            slice_blobs[2].regcmd,
        ];
        // Lease the three per-core regcmd buffers from the pool instead of
        // allocating (and freeing) three fresh page-aligned DMA buffers every
        // matvec — see `GroupedRegcmdScratch`.
        match GroupedRegcmdLease::take([regcmds[0].len(), regcmds[1].len(), regcmds[2].len()]) {
            Some(lease) => {
                let (regcmd0, regcmd1, regcmd2) = (lease.buf(0), lease.buf(1), lease.buf(2));
                // Fail-closed patch (2026-10-02): a prepare failure (slice blob
                // without `.offsets` sidecar, or a template shorter than its
                // own offsets) must NOT abort the whole matvec to CPU (the old
                // `?` behaviour) NOR submit a mis-patched regcmd — count it,
                // disable the grouped route for the rest of the boot exactly
                // like a grouped submit failure, and fall through to the
                // sequential chunked dispatch below (correct, single-core).
                let prepared = {
                    let regcmd0_buf =
                        // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                        unsafe { core::slice::from_raw_parts_mut(regcmd0.va(), regcmd0.len()) };
                    let regcmd1_buf =
                        // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                        unsafe { core::slice::from_raw_parts_mut(regcmd1.va(), regcmd1.len()) };
                    let regcmd2_buf =
                        // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                        unsafe { core::slice::from_raw_parts_mut(regcmd2.va(), regcmd2.len()) };
                    prepare_grouped_int8_regcmd(
                        regcmd0_buf,
                        slice_blobs[0],
                        &slices[0],
                        input_pa,
                        weight_pa,
                        output_pa,
                    )
                    .and_then(|()| {
                        prepare_grouped_int8_regcmd(
                            regcmd1_buf,
                            slice_blobs[1],
                            &slices[1],
                            input_pa,
                            weight_pa,
                            output_pa,
                        )
                    })
                    .and_then(|()| {
                        prepare_grouped_int8_regcmd(
                            regcmd2_buf,
                            slice_blobs[2],
                            &slices[2],
                            input_pa,
                            weight_pa,
                            output_pa,
                        )
                    })
                    .is_ok()
                };
                if prepared {
                    let regcmd_pas = [regcmd0.iova(), regcmd1.iova(), regcmd2.iova()];
                    // Ranged cleans: the pooled buffers may be grown past the
                    // template length by a prior larger blob — only the live
                    // `regcmds[i].len()` prefix is DMA-read by the PC unit.
                    regcmd0.sync_to_device_len(regcmds[0].len());
                    regcmd1.sync_to_device_len(regcmds[1].len());
                    regcmd2.sync_to_device_len(regcmds[2].len());
                    let core_bases = crate::kernel::memory::RK3588_NPU_CORE_BASES;
                    let ok = {
                        let jobs = [
                            crate::drivers::rknpu::job::CoreSubmitJob {
                                core: slices[0].core,
                                base: core_bases[slices[0].core],
                                // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                                regcmd: unsafe {
                                    core::slice::from_raw_parts(regcmd0.va(), regcmds[0].len())
                                },
                                regcmd_pa: regcmd_pas[0],
                                input_pa,
                            },
                            crate::drivers::rknpu::job::CoreSubmitJob {
                                core: slices[1].core,
                                base: core_bases[slices[1].core],
                                // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                                regcmd: unsafe {
                                    core::slice::from_raw_parts(regcmd1.va(), regcmds[1].len())
                                },
                                regcmd_pa: regcmd_pas[1],
                                input_pa,
                            },
                            crate::drivers::rknpu::job::CoreSubmitJob {
                                core: slices[2].core,
                                base: core_bases[slices[2].core],
                                // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
                                regcmd: unsafe {
                                    core::slice::from_raw_parts(regcmd2.va(), regcmds[2].len())
                                },
                                regcmd_pa: regcmd_pas[2],
                                input_pa,
                            },
                        ];
                        // First-of-boot warm resubmit: strobe the SAME group
                        // twice.  The regcmds need no re-sync between passes --
                        // nothing touches the buffers and the DRAM copies the
                        // DPUs fetch are unchanged.
                        let passes =
                            crate::drivers::rknpu::int8_plan::int8_first_dispatch_submit_count(
                                warm_first_of_boot,
                            );
                        let mut group_ok = true;
                        for _ in 0..passes {
                            if crate::drivers::rknpu::job::submit_group_and_wait(&jobs).is_err() {
                                group_ok = false;
                                break;
                            }
                        }
                        group_ok
                    };
                    if !ok {
                        grouped_submit_failed = true;
                    }
                    ok
                } else {
                    RKNPU2_INT8_GROUP_PATCH_REJECTS
                        .fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    grouped_submit_failed = true;
                    false
                }
            }
            None => false,
        }
    } else {
        false
    };
    if grouped_ok {
        let read_start = crate::arch::aarch64::counter_value();
        dma_output.sync_from_device_len(req.rows * core::mem::size_of::<i32>());
        req.output_int32[..req.rows].copy_from_slice(&output_buf[..req.rows]);
        // The slice plan and regcmd patch of this route run after
        // `submit_start`, so they are in neither figure: what the per-shape
        // overhead holds beyond prep + read + the group phases is that part.
        record_int8_call_phases(
            submit_start.wrapping_sub(dispatch_start),
            crate::arch::aarch64::counter_value().wrapping_sub(read_start),
        );
        record_npu_shape_dispatch(
            req.rows,
            req.cols,
            true,
            crate::arch::aarch64::counter_value().wrapping_sub(dispatch_start),
        );
        return Ok(LlmOffloadMode::Hardware);
    }
    if grouped_submit_failed {
        RKNPU2_INT8_3CORE_DISABLED.store(true, core::sync::atomic::Ordering::Release);
        rearm_npu_reset();
    }

    // Chunked dispatch.  For the exact-blob case this is a single chunk
    // (chunk_rows == rows).  Chunk r0 is a multiple of 32, so in the TILED
    // weight layout its rows occupy the contiguous byte range
    // `r0*row_bytes ..` and its flat-i32 outputs start at `r0*4`.
    let n_chunks = req.rows / chunk_rows;

    // Multi-chunk shapes (the tall classifier / FFN geometries above the
    // 13-bit single-task ceiling) fan out across all three cores instead of
    // submitting one chunk at a time on core 0 — same regcmd template, disjoint
    // weight/output offsets, exactly the concurrent pattern the grouped path
    // proves.  A batch failure disables 3-core and falls through to the proven
    // sequential loop below (mirroring the grouped-path recovery).
    let mut chunks_done_multicore = false;
    if n_chunks > 1 && !RKNPU2_INT8_3CORE_DISABLED.load(core::sync::atomic::Ordering::Acquire) {
        // First-of-boot warm resubmit: run the SAME batch twice (see
        // `NPU_INT8_FIRST_DISPATCH_PRIMED`).  Each pass rewrites every chunk's
        // output, so the second pass lands correct data even if the first
        // silently computed nothing.
        let passes =
            crate::drivers::rknpu::int8_plan::int8_first_dispatch_submit_count(warm_first_of_boot);
        let mut batch = Ok(());
        for _ in 0..passes {
            batch = dispatch_int8_chunks_multicore(
                &regcmd_buf[..regcmd.len()],
                chunk_rows,
                n_chunks,
                req.row_bytes,
                input_pa,
                weight_pa,
                output_pa,
            );
            if batch.is_err() {
                break;
            }
        }
        if let Ok(()) = batch {
            chunks_done_multicore = true;
        } else {
            RKNPU2_INT8_3CORE_DISABLED.store(true, core::sync::atomic::Ordering::Release);
            rearm_npu_reset();
        }
    }

    if !chunks_done_multicore {
        for chunk in 0..n_chunks {
            let (w_off, o_off) = int8_chunk_offsets(chunk, chunk_rows, req.row_bytes).ok_or(())?;
            patch_le32(regcmd_buf, INT8_INPUT_ADDR_BYTE, input_pa)?;
            patch_le32(
                regcmd_buf,
                INT8_WEIGHT_ADDR_BYTE,
                weight_pa.checked_add(w_off).ok_or(())?,
            )?;
            patch_le32(
                regcmd_buf,
                INT8_OUTPUT_ADDR_BYTE,
                output_pa.checked_add(o_off).ok_or(())?,
            )?;
            dma_regcmd.sync_to_device_len(regcmd.len());
            // First-of-boot warm resubmit (2026-09-13): chunk 0 of the first
            // sequential dispatch of a boot is strobed TWICE — see
            // `NPU_INT8_FIRST_DISPATCH_PRIMED`.  The regcmd needs no re-sync
            // between attempts: nothing touches the buffer and the DRAM copy
            // the DPU fetches is unchanged.
            let attempts = crate::drivers::rknpu::int8_plan::int8_sequential_submit_count(
                chunk,
                chunk == 0 && warm_first_of_boot,
            );
            for _ in 0..attempts {
                let Ok(raw) = crate::drivers::rknpu::job::submit_and_wait(
                    base,
                    &regcmd_buf[..regcmd.len()],
                    scratch_pa,
                    input_pa,
                    256,
                ) else {
                    // Timeout / mailbox failure: mirror the GPL recovery — the
                    // next dispatch pulses a fresh reset before submitting.
                    rearm_npu_reset();
                    return Err(());
                };
                // `submit_and_wait` returns INT_STATUS and only Ok's when the 0x300
                // DPU-done group is set (fuzz semantics); a returned value with none
                // of those bits is a failure.
                if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
                    rearm_npu_reset();
                    return Err(());
                }
            }
        }
    }
    let read_start = crate::arch::aarch64::counter_value();
    dma_output.sync_from_device_len(req.rows * core::mem::size_of::<i32>());
    req.output_int32[..req.rows].copy_from_slice(&output_buf[..req.rows]);
    if chunks_done_multicore {
        record_int8_call_phases(
            submit_start.wrapping_sub(dispatch_start),
            crate::arch::aarch64::counter_value().wrapping_sub(read_start),
        );
    }
    record_npu_shape_dispatch(
        req.rows,
        req.cols,
        chunks_done_multicore,
        crate::arch::aarch64::counter_value().wrapping_sub(dispatch_start),
    );
    Ok(LlmOffloadMode::Hardware)
}

/// Batched (M>1) prefill-GEMM INT8 request.  Each dispatch synthesises its
/// program from (M,N,K), fans N across the three NPU cores and accumulates
/// scheduled K chunks into exact i32 outputs.  Weights retain the native
/// 32×32 tile layout shared with M=1 decode; activations and outputs are
/// row-major.  Large K is repacked one 1024-element chunk at a time so no
/// full-model duplicate weight buffer is required.
pub struct LlmInt8MatVecBatchedRequest<'a> {
    /// Matmul M (activation rows / tokens in this prefill tile).  Any M
    /// within the schedule cap is accepted.  M=1 requests must use the GEMV
    /// dispatcher (`LlmInt8MatVecRequest`) — rejected here, fail closed.
    pub m: usize,
    pub rows: usize,
    pub cols: usize,
    /// == cols for int8 (one byte per element); carried for symmetry with
    /// the GEMV request and the blob-table match.
    pub row_bytes: usize,
    /// Native tiled `(rows/32, cols/32, 32, 32)` int8 weights — SAME layout
    /// the M=1 path proved on silicon (weight DMA is batch-invariant; only
    /// the activation/output cubes grow).  May be empty when
    /// `weights_dma` is `Some`.
    pub weights_int8: &'a [i8],
    /// Pre-staged weights as `(pa, len_bytes)` — same contract as
    /// `LlmInt8MatVecRequest::weights_dma`.
    pub weights_dma: Option<(u32, usize)>,
    /// Device address of the SAME `rows x cols` matrix already repacked by
    /// `int8_kchunk_prepack` (K-chunked shapes only).  `None` = repack into
    /// scratch on every dispatch: correct, but megabytes of copy per call.
    pub weights_kchunk_pa: Option<u32>,
    pub w_scale: f32,
    /// M×K pre-quantised int8 activations, `m * cols` bytes.  Laid out
    /// row-major `[M][K]` by the caller — whether the hardware cube reads
    /// them that way or through the baked `surf_stride` interleave is THE
    /// unresolved byte-order question the `npu int8-batched-selftest`
    /// one-hot gate (2026-10-06) exists to settle on silicon.
    pub input_int8: &'a [i8],
    /// Single activation scale for the whole tile (per-token scales are a
    /// prefill-loop integration decision — bring-up item 5 — not baked in
    /// here).  Dequant stays caller-side exactly like the GEMV path.
    pub a_scale: f32,
    /// NPU writes `m * rows` int32 accumulators here; the caller compares/
    /// dequants.  Order (row-major [M][N] vs interleaved [N][M]) is
    /// resolved by the one-hot selftest, not assumed.
    pub output_int32: &'a mut [i32],
}

/// Tokens per batched-prefill submit (`npu prefill-batch m <n>`, RAM-only).
/// Each shape is still clamped to its own schedule cap (`int8_ork::max_m`).
static NPU_INT8_PREFILL_TILE_M: core::sync::atomic::AtomicUsize =
    core::sync::atomic::AtomicUsize::new(crate::drivers::rknpu::int8_ork::DEFAULT_TILE_M);

pub fn npu_int8_prefill_tile_m() -> usize {
    NPU_INT8_PREFILL_TILE_M.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_npu_int8_prefill_tile_m(m: usize) {
    let m = m.clamp(2, crate::drivers::rknpu::int8_ork::PREFILL_MAX_M);
    NPU_INT8_PREFILL_TILE_M.store(m, core::sync::atomic::Ordering::Relaxed);
}

/// `npu prefill-batch pipeline on|off` (RAM-only A/B, default on): overlap
/// the CPU steps of a K-chunked dispatch with the NPU run of the neighbouring
/// chunk.  See the dispatcher.  BOARD-UNMEASURED as of 2026-12-05.
static NPU_BATCHED_PIPELINE: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

pub fn npu_batched_pipeline() -> bool {
    NPU_BATCHED_PIPELINE.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_npu_batched_pipeline(on: bool) {
    NPU_BATCHED_PIPELINE.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// `npu prefill-batch rowpool on|off` (RAM-only A/B, default on): the per-row
/// quantise, dequant, activation and output readback of a batched tile fan
/// over the worker pool instead of running on the dispatching core.  Same
/// bytes either way.  Unmeasured on silicon as of 2026-12-05: the selftest
/// `npu_us` rose with the pooled readback (8.4 -> 13.9 ms at m=192 fullk)
/// while the prefill total did not move, hence the switch.
static NPU_TILE_ROW_POOL: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(true);

/// `npu prefill-batch inval pool|serial` (RAM-only A/B, default serial =
/// the proven whole-buffer invalidate before the readback).  `pool` moves the
/// invalidate into the pooled readback rows.  It relies on `dc ivac` reaching
/// every core's cache for the range (inner-shareable broadcast), which the
/// pooled readback already relies on, but this form is UNPROVEN on silicon:
/// run `npu int8-batched-selftest <m> fullk` and `kchunk` with it on first.
static NPU_TILE_ROW_INVAL: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

pub fn npu_tile_row_inval() -> bool {
    NPU_TILE_ROW_INVAL.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_npu_tile_row_inval(on: bool) {
    NPU_TILE_ROW_INVAL.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// `npu prefill-batch outzero on|off`: zero + clean the output buffer before
/// each batched dispatch (see the dispatcher).  Default off.
static NPU_BATCHED_OUT_ZERO: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

pub fn npu_batched_out_zero() -> bool {
    NPU_BATCHED_OUT_ZERO.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_npu_batched_out_zero(on: bool) {
    NPU_BATCHED_OUT_ZERO.store(on, core::sync::atomic::Ordering::Relaxed);
}

pub fn npu_tile_row_pool() -> bool {
    NPU_TILE_ROW_POOL.load(core::sync::atomic::Ordering::Relaxed)
}

pub fn set_npu_tile_row_pool(on: bool) {
    NPU_TILE_ROW_POOL.store(on, core::sync::atomic::Ordering::Relaxed);
}

/// Repack one staged native-tiled `rows x cols` int8 matrix into its K chunks
/// in a persistent NPU-visible buffer (`LlmInt8MatVecBatchedRequest::
/// weights_kchunk_pa`).  `None` for full-K shapes (nothing to repack) or when
/// the DMA heap cannot hold a second copy - the caller then dispatches with
/// the per-call scratch repack.  Cost: `rows * cols` bytes per matrix
/// (Qwen2.5-1.5B down projections: 28 x 13.8 MB = 385 MB); `alloc` decides
/// where they go (`llm_budget::staging_places`).
pub fn int8_kchunk_prepack(
    native: &[i8],
    rows: usize,
    cols: usize,
    alloc: impl FnOnce(usize) -> Option<crate::drivers::rknpu::mem::DmaBuffer>,
) -> Option<crate::drivers::rknpu::mem::DmaBuffer> {
    if crate::drivers::rknpu::int8_ork::k_chunk_count(cols)? <= 1 {
        return None;
    }
    let bytes = rows.checked_mul(crate::drivers::rknpu::int8_ork::padded_cols(cols)?)?;
    if native.len() < rows.checked_mul(cols)? {
        return None;
    }
    let buf = alloc(bytes)?;
    // Safety: `buf` is a fresh exclusive DMA allocation of >= `bytes` bytes.
    let out = unsafe { core::slice::from_raw_parts_mut(buf.va().cast::<i8>(), bytes) };
    if !crate::drivers::rknpu::int8_ork::pack_all_k_chunks(native, rows, cols, out) {
        return None;
    }
    buf.sync_to_device_len(bytes);
    Some(buf)
}

/// Batched (M>1) prefill-GEMM dispatcher using the ISC ork-derived synthesis
/// in `rknpu::int8_ork`.  The old generated blobs remain board-refuted and
/// are never consulted.  Every K chunk is a full-K operation; partials are
/// accumulated on the CPU so no cross-task accumulator state is assumed.
fn rknpu_run_llm_int8_matvec_batched(
    base: usize,
    caps: &PrecisionCaps,
    req: &mut LlmInt8MatVecBatchedRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    let dispatch_start = crate::arch::aarch64::counter_value();
    if caps.0 & PrecisionCaps::INT8.0 == 0
        || req.m <= 1
        || req.rows == 0
        || req.rows > crate::drivers::rknpu::int8_ork::MAX_SINGLE_TASK_ROWS
        || req.cols == 0
        || req.row_bytes != req.cols
        || req.m > crate::drivers::rknpu::int8_ork::schedule_max_m(req.cols).ok_or(())?
    {
        return Err(());
    }
    let k_chunks = crate::drivers::rknpu::int8_ork::k_chunk_count(req.cols).ok_or(())?;
    let input_bytes = req.m.checked_mul(req.cols).ok_or(())?;
    let output_rows = req.m.checked_mul(req.rows).ok_or(())?;
    let weight_bytes = req.rows.checked_mul(req.row_bytes).ok_or(())?;
    let staged_weights_len = req.weights_dma.map(|(_, len)| len);
    if req.input_int8.len() < input_bytes
        || staged_weights_len.unwrap_or(req.weights_int8.len()) < weight_bytes
        || req.output_int32.len() < output_rows
        || (k_chunks > 1
            && req.weights_kchunk_pa.is_none()
            && req.weights_int8.len() < weight_bytes)
    {
        return Err(());
    }
    let output_bytes = output_rows
        .checked_mul(core::mem::size_of::<i32>())
        .ok_or(())?;
    let max_k = crate::drivers::rknpu::int8_ork::max_chunk_len(req.cols);

    // Two halves of input and output when the K chunks are pipelined.
    let pipelined = k_chunks > 1 && npu_batched_pipeline() && npu_tile_row_pool();
    let in_half = req.m * max_k;
    let halves = if pipelined { 2 } else { 1 };
    let lease = ScratchLease::take(
        crate::drivers::rknpu::int8_ork::REGCMD_BYTES,
        halves * in_half,
        halves * output_bytes,
    )
    .ok_or(())?;
    let regcmd_lease = GroupedRegcmdLease::take([
        crate::drivers::rknpu::int8_ork::SUBMIT_BYTES,
        crate::drivers::rknpu::int8_ork::SUBMIT_BYTES,
        crate::drivers::rknpu::int8_ork::SUBMIT_BYTES,
    ])
    .ok_or(())?;
    let dma_input = lease.input();
    let dma_output = lease.output();
    let dma_weights = match (k_chunks, req.weights_dma) {
        (1, None) => Some(crate::drivers::rknpu::mem::alloc_coherent(weight_bytes).ok_or(())?),
        _ => None,
    };
    let dma_k_weights = if k_chunks > 1 && req.weights_kchunk_pa.is_none() {
        Some(crate::drivers::rknpu::mem::alloc_coherent(req.rows * max_k).ok_or(())?)
    } else {
        None
    };

    let input_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_input.va().cast::<i8>(), dma_input.len()) };
    let output_buf = unsafe {
        core::slice::from_raw_parts_mut(
            dma_output.va().cast::<i32>(),
            dma_output.len() / core::mem::size_of::<i32>(),
        )
    };
    if k_chunks == 1 {
        if let Some(w) = dma_weights.as_ref() {
            let weights_buf = unsafe { core::slice::from_raw_parts_mut(w.va(), w.len()) };
            let weights_src = unsafe {
                core::slice::from_raw_parts(req.weights_int8.as_ptr().cast::<u8>(), weight_bytes)
            };
            weights_buf[..weight_bytes].copy_from_slice(weights_src);
        }
    }

    let input_pa = dma_input.iova();
    let output_pa = dma_output.iova();
    let splits = crate::drivers::rknpu::int8_ork::n_splits(req.rows).ok_or(())?;
    ensure_npu_clock_once();
    ensure_npu_reset_once();
    let passes = crate::drivers::rknpu::int8_plan::int8_first_dispatch_submit_count(
        take_int8_warm_resubmit_once(),
    );

    let drv_t = core::cell::Cell::new(crate::arch::aarch64::counter_value());
    let drv_phase = |idx: usize| {
        let mut t = drv_t.get();
        batched_drv_phase(idx, &mut t);
        drv_t.set(t);
    };
    // One K chunk on the NPU: weight address, regcmd synthesis for the three
    // cores, submit and wait.  Reads `m * task_len` activations at `in_pa`
    // and writes the dense [M][rows] accumulators at `out_pa`.
    let mut run_chunk = |chunk: crate::drivers::rknpu::int8_ork::KChunk,
                         in_pa: u32,
                         out_pa: u32|
     -> Result<(), ()> {
        let weight_pa = if k_chunks == 1 {
            match (req.weights_dma, dma_weights.as_ref()) {
                (Some((pa, _)), _) => pa,
                (None, Some(w)) => w.iova(),
                (None, None) => return Err(()),
            }
        } else if let Some(packed_pa) = req.weights_kchunk_pa {
            packed_pa
                .checked_add((req.rows * chunk.start) as u32)
                .ok_or(())?
        } else {
            let w = dma_k_weights.as_ref().ok_or(())?;
            let weights_buf =
                unsafe { core::slice::from_raw_parts_mut(w.va().cast::<i8>(), w.len()) };
            if !crate::drivers::rknpu::int8_ork::pack_k_chunk(
                req.weights_int8,
                req.rows,
                req.cols,
                chunk,
                weights_buf,
            ) {
                return Err(());
            }
            w.sync_to_device_len(req.rows * chunk.task_len);
            w.iova()
        };
        if k_chunks == 1 {
            if let Some(w) = dma_weights.as_ref() {
                w.sync_to_device_len(weight_bytes);
            }
        }
        for _ in 0..passes {
            let mut jobs = alloc::vec::Vec::new();
            jobs.try_reserve_exact(3).map_err(|_| ())?;
            for (i, split) in splits.iter().enumerate().filter(|(_, s)| s.rows != 0) {
                let mut rc = [0u32; crate::drivers::rknpu::int8_ork::REGCMD_WORDS];
                let split_weight_pa = weight_pa
                    .checked_add((split.row_start * chunk.task_len) as u32)
                    .ok_or(())?;
                // Each core writes its OWN dense [M][split.rows] block,
                // block i starting at `m * row_start` accumulators; the CPU
                // interleaves them below.  The DST_N_DIMS high half is NOT a
                // row stride (upstream `ork_regs.h`; every upstream caller
                // passes stride == N).  Board 2026-12-05 (DigiCyst) with
                // stride = full rows: token 0 exact, every later token
                // overwritten by the next core (64x64: 67 of 512 right).
                let split_output_pa = out_pa
                    .checked_add((req.m * split.row_start * core::mem::size_of::<i32>()) as u32)
                    .ok_or(())?;
                crate::drivers::rknpu::int8_ork::synthesize(
                    req.m,
                    split.rows,
                    chunk.task_len,
                    split.rows,
                    in_pa,
                    split_weight_pa,
                    split_output_pa,
                    &mut rc,
                )?;
                let buf = regcmd_lease.buf(i);
                let bytes = unsafe { core::slice::from_raw_parts_mut(buf.va(), buf.len()) };
                if !crate::drivers::rknpu::int8_ork::write_bytes(&rc, bytes) {
                    return Err(());
                }
                buf.sync_to_device_len(crate::drivers::rknpu::int8_ork::SUBMIT_BYTES);
                jobs.push(crate::drivers::rknpu::job::CoreSubmitJob {
                    core: i,
                    base: crate::kernel::memory::RK3588_NPU_CORE_BASES[i],
                    // SUBMIT_BYTES, not REGCMD_BYTES: the length programs
                    // PC_DATA_AMOUNT (see `int8_ork::SUBMIT_BYTES`).
                    regcmd: &bytes[..crate::drivers::rknpu::int8_ork::SUBMIT_BYTES],
                    regcmd_pa: buf.iova(),
                    input_pa: in_pa,
                });
            }
            drv_phase(1);
            // Hardware wait only (submit to DPU done), apart from the copies
            // around it — `llm infer` prints both so the next prefill lever
            // is picked from a measurement (2026-12-05).
            let wait_t0 = crate::arch::aarch64::counter_value();
            let grouped = if jobs.len() == 1 {
                match crate::drivers::rknpu::job::submit_and_wait(
                    base,
                    jobs[0].regcmd,
                    jobs[0].regcmd_pa,
                    in_pa,
                    256,
                ) {
                    Ok(raw) if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK != 0 => Ok(()),
                    _ => Err(()),
                }
            } else {
                crate::drivers::rknpu::job::submit_group_and_wait(&jobs)
            };
            NPU_BATCHED_WAIT_TICKS.fetch_add(
                crate::arch::aarch64::counter_value().wrapping_sub(wait_t0),
                core::sync::atomic::Ordering::Relaxed,
            );
            NPU_BATCHED_SUBMITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
            if grouped.is_err() {
                rearm_npu_reset();
                for job in &jobs {
                    // A failed sequential retry must not leave a job running
                    // against scratch buffers whose lease drops on return.
                    let raw = match crate::drivers::rknpu::job::submit_and_wait(
                        base,
                        job.regcmd,
                        job.regcmd_pa,
                        in_pa,
                        256,
                    ) {
                        Ok(raw) if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK != 0 => raw,
                        _ => {
                            rearm_npu_reset();
                            return Err(());
                        }
                    };
                    let _ = raw;
                }
            }
        }
        drv_phase(2);
        Ok(())
    };
    // Raw bases for the row contexts (the pool rows write disjoint ranges).
    let in_base: *mut i8 = input_buf.as_mut_ptr();
    let out_base: *const i32 = output_buf.as_ptr();
    let dst_base: *mut i32 = req.output_int32.as_mut_ptr();
    let pack_input = |chunk: crate::drivers::rknpu::int8_ork::KChunk, half: usize| {
        BatchedInputCtx {
            src: req.input_int8.as_ptr(),
            cols: req.cols,
            start: chunk.start,
            len: chunk.len,
            task_len: chunk.task_len,
            // SAFETY: half < 2 only when the lease holds two halves.
            dst: unsafe { in_base.add(half * in_half) },
        }
    };
    if pipelined {
        // Pipelined K chunks (2026-12-05): the down projection is nine
        // submits in a row, and the dispatcher used to pack, wait, invalidate
        // and read back strictly in turn - the NPU idle during the CPU steps
        // and four A76 idle during the wait.  Input and output are leased as
        // two halves; while the NPU runs chunk k from half k&1 the worker
        // pool reads chunk k-1 back out of the other output half and packs
        // chunk k+1 into the other input half.  Same sums in the same order
        // per accumulator (chunk order is preserved, wrapping i32 add), so
        // the `kchunk` selftest covers it.  `npu prefill-batch pipeline off`
        // restores the serial loop.  BOARD-UNMEASURED.
        if npu_batched_out_zero() {
            output_buf[..2 * output_rows].fill(0);
            dma_output.sync_to_device_len(2 * output_bytes);
        }
        let first = crate::drivers::rknpu::int8_ork::k_chunk(req.cols, 0).ok_or(())?;
        let ctx0 = pack_input(first, 0);
        for mi in 0..req.m {
            batched_input_row(&ctx0, mi);
        }
        drv_phase(0);
        let readback = |half: usize, accumulate: bool| {
            let mut rb = [None, None, None];
            for (slot, split) in rb.iter_mut().zip(splits.iter()) {
                if split.rows != 0 {
                    *slot = Some(BatchedReadbackCtx {
                        // SAFETY: the lease holds 2 * output_rows i32 and
                        // m * (row_start + rows) <= output_rows.
                        src: unsafe { out_base.add(half * output_rows + req.m * split.row_start) },
                        split_rows: split.rows,
                        // SAFETY: row_start + rows <= req.rows and
                        // output_int32.len() >= m * req.rows (checked above).
                        dst: unsafe { dst_base.add(split.row_start) },
                        dst_stride: req.rows,
                        accumulate,
                        invalidate: true,
                    });
                }
            }
            rb
        };
        let tile = req.m.div_ceil(16).max(1);
        for ki in 0..k_chunks {
            let chunk = crate::drivers::rknpu::int8_ork::k_chunk(req.cols, ki).ok_or(())?;
            let half = ki & 1;
            let ctx = BatchedPipeCtx {
                rb: if ki > 0 {
                    readback(half ^ 1, ki - 1 != 0)
                } else {
                    [None, None, None]
                },
                inp: match crate::drivers::rknpu::int8_ork::k_chunk(req.cols, ki + 1) {
                    Some(next) => Some(pack_input(next, half ^ 1)),
                    None => None,
                },
            };
            let in_pa = input_pa.checked_add((half * in_half) as u32).ok_or(())?;
            let out_pa = output_pa
                .checked_add((half * output_bytes) as u32)
                .ok_or(())?;
            let mut res = Err(());
            let mut side = || res = run_chunk(chunk, in_pa, out_pa);
            let ran = crate::kernel::llm_workers::with_primary_side(&mut side, || {
                if crate::kernel::llm_workers::parallel_for_each(
                    req.m,
                    tile,
                    2,
                    &ctx,
                    batched_pipe_row,
                )
                .is_err()
                {
                    for mi in 0..req.m {
                        batched_pipe_row(&ctx, mi);
                    }
                }
            });
            if !ran {
                side();
            }
            res?;
        }
        let ctx = BatchedPipeCtx {
            rb: readback((k_chunks - 1) & 1, true),
            inp: None,
        };
        if crate::kernel::llm_workers::parallel_for_each(req.m, tile, 2, &ctx, batched_pipe_row)
            .is_err()
        {
            for mi in 0..req.m {
                batched_pipe_row(&ctx, mi);
            }
        }
        drv_phase(4);
    } else {
        for ki in 0..k_chunks {
            let chunk = crate::drivers::rknpu::int8_ork::k_chunk(req.cols, ki).ok_or(())?;
            let ctx = pack_input(chunk, 0);
            for mi in 0..req.m {
                batched_input_row(&ctx, mi);
            }
            drv_phase(0);
            // Pre-zeroing the output is defensive only: the three splits cover
            // every row and each job writes its whole dense [M][rows] block (the
            // selftests compare every accumulator), and a failed job returns Err
            // before anything is read.  Board 2026-12-05: this fill + clean of up
            // to 1.6 MB per call on the dispatching A55 was most of the 57 ms
            // `regcmd` share of a 381 ms 92-token prefill.  `npu prefill-batch
            // outzero on` restores it (RAM-only A/B; skipping is unproven on
            // silicon until the m=192 selftests pass with it off).
            if ki == 0 && npu_batched_out_zero() {
                output_buf[..output_rows].fill(0);
                dma_output.sync_to_device_len(output_bytes);
            }
            run_chunk(chunk, input_pa, output_pa)?;

            // `npu prefill-batch inval pool`: each readback row invalidates its
            // own source range on the core that reads it, instead of one serial
            // pass over megabytes on the dispatching core.
            let row_inval = npu_tile_row_inval() && npu_tile_row_pool() && req.m >= 2;
            if !row_inval {
                dma_output.sync_from_device_len(output_bytes);
            }
            drv_phase(3);
            for split in splits.iter().filter(|s| s.rows != 0) {
                let block =
                    &output_buf[req.m * split.row_start..req.m * (split.row_start + split.rows)];
                // Bounds for the raw row slots below: the last row ends at
                // (m-1)*rows + row_start + split.rows <= m*rows.
                if req.output_int32.len() < req.m * req.rows || block.len() < req.m * split.rows {
                    return Err(());
                }
                let ctx = BatchedReadbackCtx {
                    src: block.as_ptr(),
                    split_rows: split.rows,
                    dst: req.output_int32[split.row_start..].as_mut_ptr(),
                    dst_stride: req.rows,
                    accumulate: ki != 0,
                    invalidate: row_inval,
                };
                // Megabytes per layer at 64..192 tokens: fan the rows over the
                // worker pool instead of the dispatching A55 (2026-12-05).
                let pooled = npu_tile_row_pool()
                    && req.m >= 2
                    && req.m * split.rows >= 32 * 1024
                    && crate::kernel::llm_workers::parallel_for_each(
                        req.m,
                        req.m.div_ceil(16).max(1),
                        2,
                        &ctx,
                        batched_readback_row,
                    )
                    .is_ok();
                if !pooled {
                    for mi in 0..req.m {
                        batched_readback_row(&ctx, mi);
                    }
                }
            }
            drv_phase(4);
        }
    }
    record_npu_shape_dispatch(
        req.rows,
        req.cols,
        true,
        crate::arch::aarch64::counter_value().wrapping_sub(dispatch_start),
    );
    Ok(LlmOffloadMode::Hardware)
}

/// INT4 LLM matvec request for the open-source mode-11 blob.  NOTE (board
/// finding 2026-08-20): with the regenerated blob (proc=6 + CORE `qd_en=1` +
/// CNA `in_precision=6`, exactly the vendor type-10 capture's `CONV_CON1=0x360`)
/// the MAC is an INT4×INT4 engine — activations must be int4-PACKED
/// (two signed nibbles per byte, even k low), NOT int8.  The original W4A8
/// (int8 activation × int4 weight) contract is unreachable with the
/// generated blob: the activation fetch is nibble-granular.  Callers that
/// still pass int8 activations get silently wrong results — use the mode-10
/// native W4A4 path (`LlmInt4NativeW4A4Request`) or pack activations as
/// int4 first.  `output_int32` is dequantised with `a_scale * w_scale`.
pub struct LlmInt4MatVecRequest<'a> {
    /// Native tiled INT4 weight buffer (DMA-able), two signed 4-bit values
    /// per byte; length == `int4_weight_bytes(rows, cols)`. May be empty
    /// when `weights_dma` is `Some` (pre-staged path).
    pub weights_int4: &'a [u8],
    /// Pre-staged weights in DMA-coherent memory as `(pa, len_bytes)`.
    /// Same contract as `LlmInt8MatVecRequest::weights_dma`.
    pub weights_dma: Option<(u32, usize)>,
    pub w_scale: f32,
    /// Activation bytes.  With the current blob these are read as PACKED
    /// INT4 (see struct doc): two signed nibbles per byte, even k → low
    /// nibble, length >= cols/2 (the buffer may be cols long; only the
    /// nibble region is consumed).
    pub input_int8: &'a [i8],
    pub a_scale: f32,
    pub rows: usize,
    pub cols: usize,
    /// Packed int4 row stride in bytes (== cols / 2 for 32-aligned cols).
    pub row_bytes: usize,
    /// NPU writes int32 accumulators here; caller dequants to f32.
    pub output_int32: &'a mut [i32],
}

/// Native tiled INT4 weight buffer length (bytes) for an (rows, cols) matvec.
/// Same `(rows/32, cols/32, 32, 32)` tiling as the INT8 path but two signed
/// 4-bit values share one byte, so it is half the INT8 length.  Rows are
/// padded up to a 32 multiple; `cols` must already be a 32 multiple.
#[inline]
pub fn int4_weight_bytes(rows: usize, cols: usize) -> usize {
    ((rows.div_ceil(32) * 32) * cols) / 2
}

/// Native INT4×INT4→INT16 LLM matvec request (mode 10, `RKNPU2_INT4_NATIVE_MODE`
/// — a REAL board-captured multi-task program, unlike the never-captured
/// mode-8/mode-11 paths). Deliberately narrow in scope: this struct carries
/// only already-packed int4 bytes and the NPU submission mechanics dispatch
/// them task-by-task. It does NOT decide how an LLM engine quantises
/// activations down to int4 — that is a separate, explicit integration
/// decision left for the caller/a later change, not baked in here.
///
/// K-chunking caveat: the one clean capture on file
/// (docs/npu/captured-regcmd-2026-07-15-multitask/1536x8960x5600_m10.rknnblob)
/// shows the vendor splitting the reduction (`cols`) dimension across tasks —
/// each task loads its own weight/input K-chunk, and only the final task's
/// DPU epilogue writes output. No board test has yet confirmed the exact
/// chunk byte stride the hardware expects; this dispatcher assumes an EVEN
/// split of `weights_int4`/`input_packed` across `tasks.len()` chunks (the
/// only split consistent with the one confirmed capture, where both tasks
/// carried equal-sized CNA preambles). Treat as unverified until a board run
/// confirms bit-exact output against a CPU reference.
pub struct LlmInt4NativeMatVecRequest<'a> {
    /// Native tiled INT4 weight buffer (DMA-able), two signed 4-bit values
    /// per byte; length == `int4_weight_bytes(rows, cols)`. May be empty
    /// when `weights_dma` is `Some` (pre-staged path).
    pub weights_int4: &'a [u8],
    /// Pre-staged weights in DMA-coherent memory as `(pa, len_bytes)`.
    /// Same contract as `LlmInt8MatVecRequest::weights_dma`.
    pub weights_dma: Option<(u32, usize)>,
    /// Pre-packed INT4 activations, same two-signed-4-bit-values-per-byte
    /// tiling as `weights_int4`; caller-owned quantisation/packing — this
    /// dispatcher only moves the bytes, it never interprets them.
    pub input_packed: &'a [u8],
    pub rows: usize,
    pub cols: usize,
    /// Packed int4 row stride in bytes (== cols / 2 for 32-aligned cols).
    pub row_bytes: usize,
    /// NPU writes int16 accumulators here (mode 10 = INT4×INT4→INT16).
    pub output_int16: &'a mut [i16],
}

/// Host-testable guard: INT4 is supported AND a matching multi-task mode-10
/// blob is bundled and carries usable patch offsets on every task. Mirrors
/// `int4_dispatch_precheck` but returns the matched blob directly since the
/// caller needs it to iterate tasks.
fn int4_native_dispatch_precheck(
    caps_bits: u8,
    rows: usize,
    cols: usize,
    row_bytes: usize,
) -> Option<&'static RknpuMultiTaskRegcmdBlob> {
    if caps_bits & PrecisionCaps::INT4.0 == 0 {
        return None;
    }
    let blob = lookup_rknpu2_multitask_blob(rows, cols, row_bytes, RKNPU2_INT4_NATIVE_MODE)?;
    if !blob.has_patch_offsets() {
        return None;
    }
    Some(blob)
}

/// True when `lookup_rknpu2_multitask_blob` has a dispatchable mode-10 blob
/// for this exact geometry. Mirrors `rknpu2_has_int4_matvec_blob`; surfaced
/// so callers/LLM wiring can probe availability before building a request.
pub fn rknpu2_has_int4_native_matvec_blob(rows: usize, cols: usize, row_bytes: usize) -> bool {
    int4_native_dispatch_precheck(PrecisionCaps::INT4.0, rows, cols, row_bytes).is_some()
}

/// A W4A4 (INT4 weight × INT4 activation → INT16, mode 10) matvec request served
/// by the GENERATED-regcmd path — no captured blob required (unlike
/// `LlmInt4NativeMatVecRequest`, which replays a bundled capture). Weights are
/// pre-staged in DMA in the board-proven native `(N/64, K/32, 64, 32)` layout;
/// activations are int4, packed two-per-byte in LINEAR-k order (board-confirmed
/// 2026-07-20). The dispatcher writes the reconstructed INT32 accumulator; the
/// caller dequantises with `a_scale · w_scale[r]` exactly like the INT8 path.
pub struct LlmInt4NativeW4A4Request<'a> {
    /// Native-layout INT4 weights in DMA-coherent memory as `(pa, len_bytes)`,
    /// `len == int4_weight_bytes(rows, cols)` in `(N/64,K/32,64,32)` order.
    pub weights_dma: (u32, usize),
    /// INT4 activations packed two-per-byte, linear-k (even k → low nibble);
    /// length `cols / 2`.
    pub input_packed_int4: &'a [u8],
    pub rows: usize,
    pub cols: usize,
    /// The NPU (via generated regcmds) writes the reconstructed INT32 dot
    /// products here (accumulator ≈ Σ `q_w·q_a`; low `shift` bits truncated).
    pub output_int32: &'a mut [i32],
}

/// True when the GENERATED W4A4 path can serve this geometry: INT4 supported and
/// `rows % 64 == 0`, `cols % 32 == 0` (N-tiling + native layout requirements).
/// No captured blob needed — the regcmd is generated. Bounds keep the geometry
/// within the generator's field widths.
pub fn rknpu2_can_int4_native_w4a4(rows: usize, cols: usize) -> bool {
    let (_base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    caps.0 & PrecisionCaps::INT4.0 != 0
        && rows != 0
        && rows.is_multiple_of(64)
        && rows <= 0x1FFF
        && cols != 0
        && cols.is_multiple_of(32)
}

/// GENERATE-path W4A4 dispatcher (mode 10). For each 64-row N-block × K-chunk of
/// a computed K-split it generates a complete int4 regcmd (native weights,
/// linear-k activations, INT16 output with a saturation-safe `CORE_CLIP_TRUNCATE`
/// right-shift), submits it, and CPU-accumulates the shifted INT16 partials;
/// the accumulator is then reconstructed to INT32 (`<< shift`). Weights and
/// activations are addressed by their offsets WITHIN the caller's full-matrix
/// native buffers (no per-dispatch repack). Board-proven bit-exact
/// (`npu int4-native-generated-tiled`) + activation-layout-confirmed
/// (`npu int4-native-actlayout-probe`) + clamp-characterised
/// (`npu int4-native-clamp-probe`). Fails closed (`Err`) on any cap/geometry/
/// allocation/submit problem so the caller runs INT8 / CPU.
///
/// N-tiles are independent (distinct output slices, no shared accumulator), so
/// when 3-core is enabled and the extra NPU cores are powered they are fanned
/// across cores 0/1/2 via `submit_group_and_wait` — the same board-proven
/// grouped path the INT8 multicore path uses. Falls back per-K-chunk to the
/// single-core batched-strobe path if the group submit fails (e.g. an unpowered
/// core), which `submit_group_and_wait` rejects BEFORE any MMIO touch.
///
/// Dispatch ONE K-chunk's independent N-tiles across cores 0/1/2 (one 64-row
/// tile per core per group, `task_number=1` — the proven single-task submit),
/// each tile writing its own output slice. `Err` on any group-submit failure so
/// the caller retries that chunk single-core.
#[cfg(feature = "soc-rk3588")]
fn dispatch_int4_chunk_multicore(
    n_tiles: usize,
    cols: usize,
    kchunk: usize,
    k_start: usize,
    shift: u8,
    weight_pa: u32,
    task_input_pa: u32,
    output_pa: u32,
) -> Result<(), ()> {
    let core_bases = crate::kernel::memory::RK3588_NPU_CORE_BASES;
    let block_bytes = (crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS
        + RKNPU2_PC_FRAMING_TRAILER.len())
        * 8;
    let lease = GroupedRegcmdLease::take([block_bytes; 3]).ok_or(())?;
    let mut tile = 0usize;
    while tile < n_tiles {
        let batch = core::cmp::min(3, n_tiles - tile);
        for i in 0..batch {
            let nt = tile + i;
            let wt_pa = weight_pa.wrapping_add((nt * (cols / 2) * 64 + (k_start / 2) * 64) as u32);
            let out_pa = output_pa.wrapping_add((nt * INT4_GEN_N_TILE * 2) as u32);
            let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                INT4_GEN_N_TILE as u32,
                kchunk as u32,
                task_input_pa,
                wt_pa,
                out_pa,
                7,
                shift,
            );
            let buf = lease.buf(i);
            if block_bytes > buf.len() {
                return Err(());
            }
            let dst = unsafe { core::slice::from_raw_parts_mut(buf.va(), buf.len()) };
            for (j, w) in ops.iter().enumerate() {
                dst[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            let cfg = ops.len() * 8;
            for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                dst[cfg + j * 8..cfg + j * 8 + 8].copy_from_slice(&tw.to_le_bytes());
            }
            buf.sync_to_device();
        }
        let jobs = [
            crate::drivers::rknpu::job::CoreSubmitJob {
                core: 0,
                base: core_bases[0],
                regcmd: unsafe { core::slice::from_raw_parts(lease.buf(0).va(), block_bytes) },
                regcmd_pa: lease.buf(0).iova(),
                input_pa: task_input_pa,
            },
            crate::drivers::rknpu::job::CoreSubmitJob {
                core: 1,
                base: core_bases[1],
                regcmd: unsafe { core::slice::from_raw_parts(lease.buf(1).va(), block_bytes) },
                regcmd_pa: lease.buf(1).iova(),
                input_pa: task_input_pa,
            },
            crate::drivers::rknpu::job::CoreSubmitJob {
                core: 2,
                base: core_bases[2],
                regcmd: unsafe { core::slice::from_raw_parts(lease.buf(2).va(), block_bytes) },
                regcmd_pa: lease.buf(2).iova(),
                input_pa: task_input_pa,
            },
        ];
        crate::drivers::rknpu::job::submit_group_and_wait(&jobs[..batch])?;
        tile += batch;
    }
    Ok(())
}

#[cfg(feature = "soc-rk3588")]
pub fn run_llm_int4_native_w4a4_matvec(
    req: &mut LlmInt4NativeW4A4Request<'_>,
) -> Result<LlmOffloadMode, ()> {
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let rows = req.rows;
    let cols = req.cols;
    if caps.0 & PrecisionCaps::INT4.0 == 0
        || rows == 0
        || rows % INT4_GEN_N_TILE != 0
        || rows > 0x1FFF
        || cols == 0
        || cols % 32 != 0
        || req.output_int32.len() < rows
        || req.input_packed_int4.len() < cols / 2
    {
        return Err(());
    }
    let (weight_pa, weight_len) = req.weights_dma;
    if weight_len < int4_weight_bytes(rows, cols) {
        return Err(());
    }
    let kchunks = int4_split_kchunks(cols).ok_or(())?;

    // ADAPTIVE output shift (CORE_CLIP_TRUNCATE). Start at 0 for FULL precision
    // and only raise it when a partial actually saturates the INT16 rail. The old
    // fixed worst-case shift (`kchunk·8·8` fits ⇒ no saturation ever) quantised
    // EVERY accumulator to coarse `2^shift` steps even though real partials are
    // far smaller — the dominant precision loss (board 2026-07-20
    // `npu int4-w4a4-selftest`: `got = exp + 2^shift`). `max_shift` (the
    // worst-case-safe bound) caps the retry and guarantees termination.
    let max_k = kchunks.iter().copied().max().unwrap_or(cols);
    let mut max_shift: u8 = 0;
    while ((max_k as u64) * 64) >> max_shift > 16384 {
        max_shift += 1;
        if max_shift >= 31 {
            return Err(());
        }
    }

    let n_tiles = rows / INT4_GEN_N_TILE;
    // Batch independent N-tiles into ONE multi-task strobe (board-proven
    // 2026-07-20, `npu int4-native-nstrobe-probe`), collapsing the per-tile
    // submit overhead that made the per-tile path submit-bound. Cap the batch
    // at the vendor's observed MAX_TASKS (32) — larger `task_number` values are
    // unproven, and ceil(n_tiles/32) submits per K-chunk is already 24–96× fewer
    // than one-per-tile.
    let batch = n_tiles.min(INT4_GEN_MAX_STROBE_TILES);
    let block_bytes = (crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS
        + RKNPU2_PC_FRAMING_TRAILER.len())
        * 8;
    let regcmd_bytes = block_bytes * batch;
    let in_bytes = cols / 2;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(regcmd_bytes),
        crate::drivers::rknpu::mem::alloc_coherent(in_bytes),
        crate::drivers::rknpu::mem::alloc_coherent(rows * 2),
    ) else {
        return Err(());
    };
    // Stage activations (linear-k) into DMA.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..in_bytes].copy_from_slice(&req.input_packed_int4[..in_bytes]);
    dma_input.sync_to_device();
    ensure_npu_clock_once();

    let input_base_pa = dma_input.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    let output_view = unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, rows) };

    // Full-matrix native `(N/64,K/32,64,32)` addressing: N-block nb=nt occupies a
    // `(cols/2)·64`-byte slab; within it, the K-chunk starting at global k lives
    // at `(k/2)·64` bytes. Linear-k activations: chunk at byte `k/2`. Each K-chunk
    // is one (or a few) batched N-tile strobe(s), summed on the CPU.
    let mut acc = alloc::vec![0i32; rows];
    let mut shift: u8 = 0;
    loop {
        for a in acc.iter_mut() {
            *a = 0;
        }
        let mut saturated = false;
        ensure_npu_reset_once();
        // Fan the independent N-tiles across NPU cores 0/1/2 when 3-core is
        // enabled (shared policy with the INT8 path). Disabled per-run the first
        // time a group submit fails (e.g. an unpowered core), after which the
        // chunk — and the rest — run on the single-core batched-strobe path.
        let mut use_multicore = rknpu2_int8_3core_enabled();
        let mut k_start = 0usize;
        for &kchunk in kchunks.iter() {
            let task_input_pa = input_base_pa.wrapping_add((k_start / 2) as u32);
            // NO pre-zero of `output_view` and NO `dma_output.sync_to_device()`
            // (2026-08-21): write-only buffer, fully overwritten EVERY K-chunk
            // before readback.  Verified: each K-chunk dispatches ALL `n_tiles`
            // N-tiles (the 3-core fan-out loops `tile .. n_tiles`; on its
            // failure the single-core batched-strobe loop below re-runs
            // `group .. n_tiles`), and each tile's regcmd writes its own
            // 64×i16 slice at `output_pa + nt*64*2` — the slices tile the
            // whole `rows*2`-byte buffer exactly.  Any submit failure returns
            // Err before the `sync_from_device` readback, so no partial-output
            // state is ever consumed.  The old zero+clean pushed `rows*2`
            // bytes of soon-to-be-overwritten data to DRAM per K-chunk on the
            // hottest loop (decode is ~98% DDR-bandwidth-bound —
            // docs/npu/int4-finalize-prompt.md).  Stale lines are harmless:
            // the accumulator read below runs after `sync_from_device`
            // (invalidate-only), which re-fetches the NPU-written data.

            let mut done_multicore = false;
            if use_multicore {
                match dispatch_int4_chunk_multicore(
                    n_tiles,
                    cols,
                    kchunk,
                    k_start,
                    shift,
                    weight_pa,
                    task_input_pa,
                    output_pa,
                ) {
                    Ok(()) => done_multicore = true,
                    Err(()) => {
                        use_multicore = false;
                        rearm_npu_reset();
                        ensure_npu_reset_once();
                    }
                }
            }

            let mut group = 0usize;
            while !done_multicore && group < n_tiles {
                let gsize = batch.min(n_tiles - group);
                let regcmd_buf =
                    unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
                for g in 0..gsize {
                    let nt = group + g;
                    let wt_off = nt * (cols / 2) * 64 + (k_start / 2) * 64;
                    let task_weight_pa = weight_pa.wrapping_add(wt_off as u32);
                    let out_pa = output_pa.wrapping_add((nt * INT4_GEN_N_TILE * 2) as u32);
                    let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                        INT4_GEN_N_TILE as u32,
                        kchunk as u32,
                        task_input_pa,
                        task_weight_pa,
                        out_pa,
                        7,
                        shift,
                    );
                    let blk = g * block_bytes;
                    for (j, w) in ops.iter().enumerate() {
                        regcmd_buf[blk + j * 8..blk + j * 8 + 8].copy_from_slice(&w.to_le_bytes());
                    }
                    let cfg = blk + ops.len() * 8;
                    for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                        regcmd_buf[cfg + j * 8..cfg + j * 8 + 8].copy_from_slice(&tw.to_le_bytes());
                    }
                }
                dma_regcmd.sync_to_device();
                let raw = match crate::drivers::rknpu::job::submit_multitask_and_wait(
                    base,
                    &regcmd_buf[..gsize * block_bytes],
                    scratch_pa,
                    gsize as u32,
                    256,
                ) {
                    Ok(v) => v,
                    Err(()) => {
                        rearm_npu_reset();
                        return Err(());
                    }
                };
                if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
                    rearm_npu_reset();
                    return Err(());
                }
                group += gsize;
            }

            dma_output.sync_from_device();
            for (a, &p) in acc.iter_mut().zip(output_view.iter()) {
                if p == i16::MAX || p == i16::MIN {
                    saturated = true;
                }
                *a += p as i32;
            }
            k_start += kchunk;
        }
        // Retry the whole matvec at a higher shift ONLY if a partial actually hit
        // the INT16 rail; otherwise the low shift (usually 0 — full precision)
        // stands. `max_shift` is guaranteed non-saturating, so this terminates.
        if !saturated || shift >= max_shift {
            break;
        }
        shift += 1;
    }
    // Reconstruct the INT32 accumulator (undo the per-task output shift).
    for (dst, &a) in req.output_int32[..rows].iter_mut().zip(acc.iter()) {
        *dst = a << shift;
    }
    Ok(LlmOffloadMode::Hardware)
}

/// Result of `npu int4-w4a4-selftest`.
pub struct Int4W4A4SelftestResult {
    pub ran: bool,
    pub rows: usize,
    pub cols: usize,
    pub shift: u32,
    /// Output rows whose reconstructed int32 != CPU reference.
    pub pos_mismatches: usize,
    pub first_bad_row: usize,
    pub first_bad_got: i32,
    pub first_bad_exp: i32,
    /// out[0..8] vs ref[0..8] for eyeballing.
    pub got_head: [i32; 8],
    pub exp_head: [i32; 8],
}

/// `npu int4-w4a4-selftest` — bit-exact check of the PRODUCTION W4A4 dispatcher
/// (`run_llm_int4_native_w4a4_matvec`) itself: its full-matrix native weight
/// ADDRESSING, K-split, N-tiling, multicore fan-out, output shift, and int32
/// reconstruction — none of which the `generated-tiled` selftest covered (that
/// used the selftest's own per-chunk packing + dispatch loop). Isolates a weight
/// /addressing bug from activation-precision loss: stages KNOWN int4 weights
/// (native full-matrix, the proven packing) and activations, drives the real
/// dispatcher, and compares its int32 output against a CPU reference that models
/// the exact per-K-chunk shift. `pos=0` ⇒ the production weight path is correct
/// and the decode garbage is purely W4A4 activation precision; `pos>0` ⇒ a real
/// addressing/shift bug (the row0 `got`/`exp` locate it). Geometry 192×8960
/// (3 N-tiles → multicore group of 3; K-split 8192+768).
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_w4a4_selftest() -> Int4W4A4SelftestResult {
    const ROWS: usize = 192;
    const COLS: usize = 8960;
    let mut res = Int4W4A4SelftestResult {
        ran: false,
        rows: ROWS,
        cols: COLS,
        shift: 0,
        pos_mismatches: 0,
        first_bad_row: usize::MAX,
        first_bad_got: 0,
        first_bad_exp: 0,
        got_head: [0; 8],
        exp_head: [0; 8],
    };
    let (_b, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if caps.0 & PrecisionCaps::INT4.0 == 0 || !rknpu2_can_int4_native_w4a4(ROWS, COLS) {
        return res;
    }
    let Some(kchunks) = int4_split_kchunks(COLS) else {
        return res;
    };
    res.ran = true;

    // Known int4 weights w[n][k] (depends on BOTH n and k → catches N- and
    // K-addressing bugs) and activations a[k], all in {-1,0,1} so every K-chunk
    // partial stays well within INT16 → the ADAPTIVE dispatcher runs at shift=0
    // (no quantisation), and the reference is the EXACT integer matvec.
    let w = |n: usize, k: usize| -> i8 { ((n + k) % 3) as i8 - 1 };
    let a = |k: usize| -> i8 { (k % 3) as i8 - 1 };
    let _ = &kchunks; // geometry validated above; adaptive shift makes the split transparent
    res.shift = 0;
    let mut reference = alloc::vec![0i32; ROWS];
    for n in 0..ROWS {
        let mut s: i32 = 0;
        for k in 0..COLS {
            s += (w(n, k) as i32) * (a(k) as i32);
        }
        reference[n] = s;
    }

    // Stage weights native full-matrix (the proven NativeN64K32 packing).
    let packing = Int4SelftestPacking::TwosLow;
    let wt_bytes = int4_weight_bytes(ROWS, COLS);
    let mut weights = alloc::vec![0u8; wt_bytes];
    for n in 0..ROWS {
        for k in 0..COLS {
            store_int4_selftest_nibble(
                &mut weights,
                n,
                k,
                COLS,
                w(n, k),
                packing,
                Int4SelftestLayout::NativeN64K32,
            );
        }
    }
    // Activations linear-k packed (even k low nibble).
    let mut input = alloc::vec![0u8; COLS / 2];
    for k in 0..COLS {
        let nib = packing.nibble(a(k));
        if k % 2 == 0 {
            input[k / 2] = (input[k / 2] & 0xF0) | nib;
        } else {
            input[k / 2] = (input[k / 2] & 0x0F) | (nib << 4);
        }
    }

    let Some(dma_weights) = crate::drivers::rknpu::mem::alloc_coherent(wt_bytes) else {
        return res;
    };
    unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), wt_bytes) }
        .copy_from_slice(&weights);
    dma_weights.sync_to_device();

    let mut output = alloc::vec![0i32; ROWS];
    let mut req = LlmInt4NativeW4A4Request {
        weights_dma: (dma_weights.iova(), wt_bytes),
        input_packed_int4: &input,
        rows: ROWS,
        cols: COLS,
        output_int32: &mut output,
    };
    if run_llm_int4_native_w4a4_matvec(&mut req).is_err() {
        res.pos_mismatches = ROWS; // dispatch failed
        return res;
    }

    let mut mism = 0usize;
    for (n, (&got, &exp)) in output.iter().zip(reference.iter()).enumerate() {
        if got != exp {
            if mism == 0 {
                res.first_bad_row = n;
                res.first_bad_got = got;
                res.first_bad_exp = exp;
            }
            mism += 1;
        }
    }
    res.pos_mismatches = mism;
    for i in 0..8 {
        res.got_head[i] = output[i];
        res.exp_head[i] = reference[i];
    }
    res
}

/// Max independent N-tiles batched into one multi-task strobe. Conservatively 2
/// — the only count board-validated so far. Assuming it scaled to 32 STALLED
/// live decode (board 2026-07-20): a `task_number` the PC won't iterate never
/// asserts DPU-done, so each strobe hits the 3 s poll timeout before falling
/// back. Raise this ONLY to the largest count `npu int4-native-nstrobe-probe`
/// reports as `PASS` through the production `submit_multitask_and_wait` path.
#[cfg(feature = "soc-rk3588")]
const INT4_GEN_MAX_STROBE_TILES: usize = 2;

/// 2026-10-07 bench diagnostics: the last multi-task replay failure's task
/// index and `INT_RAW_STATUS` snapshot (`npu bench-capture` prints them for the
/// composed side; `u32::MAX` = no failure recorded this boot).
static INT4_MT_LAST_FAIL_TASK: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(u32::MAX);
static INT4_MT_LAST_FAIL_RAW: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(u32::MAX);

/// Shared RKNPU2 native INT4×INT4→INT16 (mode 10) LLM matvec dispatcher.
/// The captured program is N independent tasks (see
/// `RknpuMultiTaskRegcmdBlob`), each only the register-config PAYLOAD the
/// vendor driver DMAs — the v9/v10 kprobe never grabbed the PC-framing
/// wrapper mtx512's own blobs embed. Board bring-up 2026-07-15 established
/// (via `npu int4-native-selftest` → DISPATCH-ERR/zero activity, then
/// `npu int4-native-framed-probe` → both tasks done=1) that each task's
/// config must have the fixed 8-entry `RKNPU2_PC_FRAMING_TRAILER` appended
/// to become a self-executing regcmd. So per task: copy config + append
/// trailer, patch that task's own input/weight (and output only where
/// `has_out()`) at task-relative offsets, and submit the framed buffer via
/// the SAME proven single-task `job::submit_and_wait` the INT8 path uses.
/// (An earlier revision tried a single chained `submit_multitask_and_wait`
/// of the raw concatenated payload — that failed identically to the
/// per-task raw submit, because the missing trailer, not the submission
/// shape, was the root cause.) Returns `Err` (clean fallback) on any missing
/// capability, geometry mismatch, short caller slice, or submit failure.
fn rknpu_run_llm_int4_native_matvec(
    base: usize,
    caps: &PrecisionCaps,
    req: &mut LlmInt4NativeMatVecRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    let dispatch_start = crate::arch::aarch64::counter_value();
    let blob = int4_native_dispatch_precheck(caps.0, req.rows, req.cols, req.row_bytes).ok_or(())?;
    let task_count = blob.tasks.len();
    if task_count == 0 || task_count > RKNPU2_MULTITASK_MAX_TASKS {
        return Err(());
    }

    let weights_total_len = req
        .weights_dma
        .map_or(req.weights_int4.len(), |(_, len)| len);
    if !int4_request_lengths_ok(
        req.rows,
        req.row_bytes,
        weights_total_len,
        req.output_int16.len(),
    ) {
        return Err(());
    }
    // The tasks are a K-DIMENSION chunk split (NOT even) — decoded from a real
    // capture 2026-07-15 (e.g. 8192/768 cols for cols=8960). Each task's own
    // regcmd carries the exact byte count its CNA fetches: `weight_bytes`
    // (reg 0x1030) and `kchunk` (reg 0x1088, K cols; the input/activation
    // stride is `kchunk/2` packed-int4 bytes). So task i's weight/input PA is
    // the base plus the ACCUMULATED sizes of the preceding tasks, not an even
    // division. Require every task to carry both (0 ⇒ a capture without these
    // fields ⇒ fail closed), and that the accumulated totals fit the caller
    // buffers (weight total == rows*cols/2, input total == cols/2).
    let mut wt_total = 0usize;
    let mut in_total = 0usize;
    for t in blob.tasks {
        if t.weight_bytes == 0 || t.kchunk == 0 || t.kchunk % 2 != 0 {
            return Err(());
        }
        wt_total = wt_total.checked_add(t.weight_bytes as usize).ok_or(())?;
        in_total = in_total.checked_add((t.kchunk / 2) as usize).ok_or(())?;
    }
    if wt_total > weights_total_len || in_total > req.input_packed.len() {
        return Err(());
    }

    let output_bytes = req
        .rows
        .checked_mul(core::mem::size_of::<i16>())
        .ok_or(())?;
    // Regcmd scratch must hold the LARGEST single task PLUS the 8-entry
    // PC-framing trailer appended per task (see below / RKNPU2_PC_FRAMING_TRAILER).
    let trailer_bytes = RKNPU2_PC_FRAMING_TRAILER.len() * 8;
    let max_task_regcmd =
        blob.tasks.iter().map(|t| t.len as usize).max().ok_or(())? + trailer_bytes;
    let lease =
        ScratchLease::take(max_task_regcmd, req.input_packed.len(), output_bytes).ok_or(())?;
    let dma_regcmd = lease.regcmd();
    let dma_input = lease.input();
    let dma_output = lease.output();
    let dma_weights = match req.weights_dma {
        Some(_) => None,
        None => Some(crate::drivers::rknpu::mem::alloc_coherent(req.weights_int4.len()).ok_or(())?),
    };

    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..req.input_packed.len()].copy_from_slice(req.input_packed);
    if let Some(w) = dma_weights.as_ref() {
        // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
        let weights_buf = unsafe { core::slice::from_raw_parts_mut(w.va(), w.len()) };
        weights_buf[..req.weights_int4.len()].copy_from_slice(req.weights_int4);
    }
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let output_buf = unsafe {
        core::slice::from_raw_parts_mut(dma_output.va().cast::<i16>(), dma_output.len() / 2)
    };
    for item in output_buf.iter_mut().take(req.rows) {
        *item = 0;
    }

    let input_base_pa = dma_input.iova();
    let weight_base_pa = match (req.weights_dma, dma_weights.as_ref()) {
        (Some((pa, _)), _) => pa,
        (None, Some(w)) => w.iova(),
        (None, None) => return Err(()),
    };
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();

    dma_input.sync_to_device();
    if let Some(w) = dma_weights.as_ref() {
        w.sync_to_device();
    }
    dma_output.sync_to_device();
    ensure_npu_clock_once();

    // Per-task framed submission — board-proven 2026-07-15 (`npu
    // int4-native-framed-probe`: both tasks done=1 raw=0x100).  A captured
    // mode-10 task's regcmd is only the register-config payload; the v9/v10
    // kprobe never grabbed the PC-framing wrapper that mtx512's own blobs
    // embed.  So for EACH task we copy its config slice, APPEND the fixed
    // 8-entry `RKNPU2_PC_FRAMING_TRAILER` (which re-supplies the embedded
    // PC_OP_EN self-execute trigger and makes `pc_data_amount`'s `-8` count
    // correct), patch that task's own addresses at task-relative offsets, and
    // submit the framed buffer through the SAME proven single-task
    // `job::submit_and_wait` the INT8 path uses — each framed task is now a
    // structurally valid standalone regcmd.  Tasks run in sequence; only the
    // task(s) with a DPU epilogue (`has_out()`) carry the output address.
    // `wt_acc`/`in_acc` track the accumulated per-task byte offsets (the
    // K-chunk split is uneven — see the validation above).
    // Reset ONCE before the whole sequence, NOT per task. The tasks are a
    // K-dimension chunk split whose partial sums must ACCUMULATE across tasks:
    // task0 (CNA-only) computes its K-chunk partial into the DPU/CBUF
    // accumulator and writes no output; the final task adds its own K-chunk
    // and its DPU epilogue writes the TOTAL. A reset pulse between tasks wipes
    // that accumulator, so only the last task's partial reaches the output —
    // board-observed 2026-07-19 (`npu int4-native-bitexact` twos-low: out =
    // 768*w = task1's 768-col partial only, weights decoded bit-exactly).
    ensure_npu_reset_once();
    let mut wt_acc = 0usize;
    let mut in_acc = 0usize;
    for (i, task) in blob.tasks.iter().enumerate() {
        let task_bytes = task.len as usize;
        let framed_len = task_bytes + trailer_bytes;
        let regcmd_buf =
            // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
            unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
        regcmd_buf[..task_bytes].copy_from_slice(blob.task_regcmd(i));
        for (j, entry) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
            regcmd_buf[task_bytes + j * 8..task_bytes + j * 8 + 8]
                .copy_from_slice(&entry.to_le_bytes());
        }
        // Task-relative offsets: we copied only this task's slice, so subtract
        // the task's blob-relative base.
        let in_rel = (task.in_off as usize)
            .checked_sub(task.offset as usize)
            .ok_or(())?;
        let wt_rel = (task.wt_off as usize)
            .checked_sub(task.offset as usize)
            .ok_or(())?;
        let task_input_pa = input_base_pa.wrapping_add(in_acc as u32);
        let task_weight_pa = weight_base_pa.wrapping_add(wt_acc as u32);
        in_acc += (task.kchunk / 2) as usize;
        wt_acc += task.weight_bytes as usize;
        patch_le32(regcmd_buf, in_rel, task_input_pa)?;
        patch_le32(regcmd_buf, wt_rel, task_weight_pa)?;
        if task.has_out() {
            let out_rel = (task.out_off as usize)
                .checked_sub(task.offset as usize)
                .ok_or(())?;
            patch_le32(regcmd_buf, out_rel, output_pa)?;
        }

        dma_regcmd.sync_to_device();
        let Ok(raw) = crate::drivers::rknpu::job::submit_and_wait(
            base,
            &regcmd_buf[..framed_len],
            scratch_pa,
            task_input_pa,
            256,
        ) else {
            // 2026-10-07: record which task hung + the raw IRQ status for
            // the bench-capture composed-blob diagnostics (the failure
            // otherwise surfaces as an opaque "dispatch failed").
            INT4_MT_LAST_FAIL_TASK.store(i as u32, core::sync::atomic::Ordering::Relaxed);
            // Safety: base is the live NPU core MMIO; base + INT_RAW_STATUS is its TRM interrupt-raw-status register.
            let raw_status = unsafe {
                core::ptr::read_volatile(
                    (base + crate::drivers::rknpu::regs::INT_RAW_STATUS) as *const u32,
                )
            };
            INT4_MT_LAST_FAIL_RAW.store(raw_status, core::sync::atomic::Ordering::Relaxed);
            rearm_npu_reset();
            return Err(());
        };
        if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
            INT4_MT_LAST_FAIL_TASK.store(i as u32, core::sync::atomic::Ordering::Relaxed);
            INT4_MT_LAST_FAIL_RAW.store(raw, core::sync::atomic::Ordering::Relaxed);
            rearm_npu_reset();
            return Err(());
        }
    }

    dma_output.sync_from_device();
    req.output_int16[..req.rows].copy_from_slice(&output_buf[..req.rows]);
    record_npu_shape_dispatch(
        req.rows,
        req.cols,
        false,
        crate::arch::aarch64::counter_value().wrapping_sub(dispatch_start),
    );
    Ok(LlmOffloadMode::Hardware)
}

/// Smoke-test result for the native mode-10 multi-task dispatcher.
///
/// Deliberately NOT a `SelftestResult`: that type's `passed`/`mismatches`
/// fields claim a bit-exact CPU reference, which is not possible here yet.
/// `assets/rknpu_matvec/1536x8960x5600_m10.rknnblob`'s `row_bytes` (5600)
/// decomposes exactly as `int4_weight_bytes(1536, 8960)` (6,881,280/1536 =
/// 4480 packed-nibble bytes/row) **plus** 4 bytes per 32-element group
/// (1120 = 280 groups × 4) — i.e. a per-group fp32 scale trailer alongside
/// the packed weights (consistent with the QServe/W4A8 `group_size=32`
/// literature already in [[int4-npu-status]]). The exact byte-for-byte
/// interleaving of those scales inside the row is NOT reverse-engineered,
/// so there is no known-good CPU reference to diff against yet. This smoke
/// test only proves the DISPATCH MECHANISM: multi-task looping, per-task
/// address patching, and that real silicon completes every task without a
/// DPU fault — not that the arithmetic is correct.
pub struct NativeMatvecSmokeResult {
    /// `true` when a bundled multi-task blob existed and dispatch was
    /// actually attempted (INT4 cap set, geometry matched, offsets usable).
    pub ran: bool,
    /// `true` when every task in the sequence completed with the DPU-done
    /// bits set (i.e. `rknpu_run_llm_int4_native_matvec` returned `Ok`).
    pub dispatch_ok: bool,
    pub rows: usize,
    pub cols: usize,
    pub row_bytes: usize,
    pub tasks: usize,
    pub npu_ticks: u64,
    /// First (up to) 4 raw NPU output values — printed for visual
    /// inspection only, never compared against a reference.
    pub sample_output: [i16; 4],
}

/// `npu int4-native-selftest` — dispatch the first bundled native mode-10
/// multi-task blob (see `RKNPU2_MULTITASK_BLOBS`) with deterministic filler
/// bytes and confirm every task completes on real silicon. See
/// `NativeMatvecSmokeResult` for why this cannot yet claim numeric
/// correctness the way `npu_int4_selftest` does for mode 11.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_selftest() -> NativeMatvecSmokeResult {
    let mut res = NativeMatvecSmokeResult {
        ran: false,
        dispatch_ok: false,
        rows: 0,
        cols: 0,
        row_bytes: 0,
        tasks: 0,
        npu_ticks: 0,
        sample_output: [0; 4],
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res; // nothing bundled — see assets/rknpu_matvec/
    };
    res.rows = blob.rows as usize;
    res.cols = blob.cols as usize;
    res.row_bytes = blob.row_bytes as usize;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, res.rows, res.cols, res.row_bytes).is_none() {
        return res; // cap off / geometry mismatch / missing patch offsets
    }
    res.ran = true;

    let weight_bytes = match res.rows.checked_mul(res.row_bytes) {
        Some(n) => n,
        None => return res,
    };
    // Deterministic non-zero filler — exercises the DMA/patch/submit path
    // only; see the doc comment on `NativeMatvecSmokeResult` for why this
    // isn't (yet) checked against a CPU reference.
    let mut weights = alloc::vec![0u8; weight_bytes];
    for (i, b) in weights.iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(0x9E37_79B1).to_le_bytes()[0];
    }
    // Any positive length divisible by the task count works for this smoke
    // test (the dispatcher only chunks it evenly across tasks); `row_bytes`
    // is already known to divide evenly (captured geometry has 2 tasks).
    let input_bytes = res.row_bytes;
    let mut input = alloc::vec![0u8; input_bytes];
    for (i, b) in input.iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(0x85EB_CA77).to_le_bytes()[0];
    }
    let mut output = alloc::vec![0i16; res.rows];
    let mut req = LlmInt4NativeMatVecRequest {
        weights_int4: &weights,
        weights_dma: None,
        input_packed: &input,
        rows: res.rows,
        cols: res.cols,
        row_bytes: res.row_bytes,
        output_int16: &mut output,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let disp = rknpu_run_llm_int4_native_matvec(base, &caps, &mut req);
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    res.dispatch_ok = disp.is_ok();
    for (dst, src) in res.sample_output.iter_mut().zip(output.iter().copied()) {
        *dst = src;
    }
    res
}

/// Result of one `npu_int4_native_bitexact_selftest` run (one nibble packing).
///
/// This is the FIRST harness that checks native mode-10 output against a known
/// CPU reference. It uses the constant-activation trick from [[int4-npu-status]]
/// step 3: every activation = `ACT_CONST`, so `out[n] = ACT_CONST · Σ_k W[n][k]`
/// is INDEPENDENT of the activation K-layout (the one piece still un-RE'd). The
/// weights are SPARSE — one nonzero column per K-chunk task (task0 = +3, later
/// tasks = (n%7)−3, spans negative so sign is exercised) — so the row sum stays
/// tiny (avoiding the DPU output clamp that saturated full-K sums on the board)
/// while still testing cross-task ACCUMULATION. Correct `out[n] = ACT_CONST ·
/// Σ_task contribution_task(n)`; a dropped task shows as a missing term.
///
/// What this CAN detect: wrong nibble sign/encoding, wrong per-layer CVT scale,
/// wrong N (output-row) mapping/permutation, gross compute failure. What it
/// CANNOT (by construction — a row sum is invariant to within-row permutation):
/// the k-position mapping. That is the activation-layout problem, deliberately
/// isolated OUT here and left for a later, separate test.
///
/// `positional_mismatches` vs `multiset_match` is the key diagnostic: if
/// positional mismatches > 0 but the sorted multiset of outputs equals the
/// sorted reference, the compute is RIGHT but the output rows are permuted (an
/// N-mapping to solve); if the multiset also differs, the arithmetic/sign/scale
/// is wrong (iterate `packing`).
pub struct Int4NativeBitExactResult {
    pub ran: bool,
    pub dispatch_ok: bool,
    pub rows: usize,
    pub cols: usize,
    pub tasks: usize,
    pub npu_ticks: u64,
    /// Count of rows where `out[n] != reference[n]`.
    pub positional_mismatches: usize,
    /// `true` when the sorted output multiset equals the sorted reference —
    /// i.e. the right VALUES were produced, possibly in a permuted row order.
    pub multiset_match: bool,
    /// First mismatching row and its (got, expected) — 0/0/0 when none.
    pub first_bad_row: usize,
    pub first_bad_got: i32,
    pub first_bad_exp: i32,
}

/// The constant int4 activation value used by the bit-exact selftest (see
/// `Int4NativeBitExactResult`). 1 keeps `out = Σ_k W` and stays trivially in
/// the valid int4 range [−8, 7].
#[cfg(feature = "soc-rk3588")]
const INT4_NATIVE_BITEXACT_ACT_CONST: i8 = 1;

/// `npu int4-native-bitexact` — the numerical correctness gate for the native
/// mode-10 dispatcher. Packs a known weight matrix into per-task K-chunk native
/// (N/64,K/32,64,32) blocks, drives it with constant int4 activations, and
/// compares the int16 output to a CPU row-sum reference. A `packing` argument
/// lets the caller sweep the candidate nibble encodings on the board (the sign
/// convention is not yet confirmed for mode 10). Returns `ran=false` when no
/// bundled multi-task blob matches / the geometry is unsupported.
#[cfg(feature = "soc-rk3588")]
fn npu_int4_native_bitexact_selftest(packing: Int4SelftestPacking) -> Int4NativeBitExactResult {
    let mut res = Int4NativeBitExactResult {
        ran: false,
        dispatch_ok: false,
        rows: 0,
        cols: 0,
        tasks: 0,
        npu_ticks: 0,
        positional_mismatches: 0,
        multiset_match: false,
        first_bad_row: 0,
        first_bad_got: 0,
        first_bad_exp: 0,
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res; // nothing bundled — see assets/rknpu_matvec/
    };
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    res.rows = rows;
    res.cols = cols;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none() {
        return res;
    }
    // Native tiling requires rows a multiple of 64 and every task's K-chunk a
    // multiple of 32; bail cleanly (ran=false) rather than mis-pack otherwise.
    if rows % 64 != 0 {
        return res;
    }
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || (t.kchunk as usize) % 32 != 0 || t.weight_bytes == 0 {
            return res;
        }
    }
    res.ran = true;

    // SPARSE weights: exactly ONE nonzero column per task — its first
    // (k_local == 0) — every other weight is 0. Full-K constant weights
    // overflowed the DPU output clamp (board 2026-07-19: 1536×8960 row sums of
    // ±26880 saturated to −8192 (twos) / −32768 (offset)), so the row sum here
    // is kept tiny while STILL exercising cross-task K-chunk ACCUMULATION:
    // task0 contributes a constant (+3); every later task contributes a signed
    // n-dependent value ((n%7)−3) so sign handling and the N-mapping are still
    // tested. Correct `out[n] = ACT_CONST · Σ_task contribution_task(n)`; a
    // dropped task's partial shows up as a missing term (e.g. only task1 ⇒
    // out = ACT_CONST·((n%7)−3); only task0 ⇒ out = ACT_CONST·3).
    let c = INT4_NATIVE_BITEXACT_ACT_CONST as i32;
    let mut reference = alloc::vec![0i32; rows];
    // Buffer must satisfy `int4_request_lengths_ok` (rows*row_bytes, using the
    // filename's red-herring row_bytes=5600), even though the HW only DMAs the
    // per-task `weight_bytes` (summing to rows*cols/2) from the start. Pack the
    // per-task native blocks into that leading region; the tail is unused pad.
    let weight_total: usize = blob.tasks.iter().map(|t| t.weight_bytes as usize).sum();
    let buf_bytes = match rows.checked_mul(row_bytes) {
        Some(n) => n.max(weight_total),
        None => return res,
    };
    let mut weights = alloc::vec![0u8; buf_bytes];
    let mut wt_acc = 0usize;
    for (t_idx, t) in blob.tasks.iter().enumerate() {
        let kchunk = t.kchunk as usize;
        let wbytes = t.weight_bytes as usize;
        let block = &mut weights[wt_acc..wt_acc + wbytes];
        for n in 0..rows {
            let contribution: i8 = if t_idx == 0 { 3 } else { ((n % 7) as i8) - 3 };
            // Only the first column of this task's K-chunk carries a weight.
            store_int4_selftest_nibble(
                block,
                n,
                0,
                kchunk,
                contribution,
                packing,
                Int4SelftestLayout::NativeN64K32,
            );
            reference[n] += c * (contribution as i32);
        }
        wt_acc += wbytes;
    }

    // Constant activation: every int4 activation nibble = ACT_CONST, so the
    // per-task input slice's byte layout is irrelevant — a uniform fill is
    // correct regardless of how the HW tiles activations.
    let input_len: usize = blob.tasks.iter().map(|t| (t.kchunk as usize) / 2).sum();
    let act_nib = packing.nibble(INT4_NATIVE_BITEXACT_ACT_CONST);
    let act_byte = act_nib | (act_nib << 4);
    let input = alloc::vec![act_byte; input_len];

    let mut output = alloc::vec![0i16; rows];
    let mut req = LlmInt4NativeMatVecRequest {
        weights_int4: &weights,
        weights_dma: None,
        input_packed: &input,
        rows,
        cols,
        row_bytes,
        output_int16: &mut output,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let disp = rknpu_run_llm_int4_native_matvec(base, &caps, &mut req);
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    res.dispatch_ok = disp.is_ok();
    if !res.dispatch_ok {
        return res;
    }

    // `reference` was built alongside packing (out[n] = ACT_CONST · Σ_task
    // contribution_task(n)); compare it to the NPU output.
    let mut mism = 0usize;
    for (n, (&got, &exp)) in output.iter().zip(reference.iter()).enumerate() {
        if got as i32 != exp {
            if mism == 0 {
                res.first_bad_row = n;
                res.first_bad_got = got as i32;
                res.first_bad_exp = exp;
            }
            mism += 1;
        }
    }
    res.positional_mismatches = mism;

    // Sorted-multiset comparison: distinguishes "compute correct but rows
    // permuted" (multiset matches) from "arithmetic wrong" (it doesn't).
    let mut got_sorted: alloc::vec::Vec<i32> = output.iter().map(|&v| v as i32).collect();
    let mut ref_sorted = reference.clone();
    got_sorted.sort_unstable();
    ref_sorted.sort_unstable();
    res.multiset_match = got_sorted == ref_sorted;

    res
}

/// Run `npu_int4_native_bitexact_selftest` across all four candidate nibble
/// packings, returning each labelled result. The mode-10 sign/nibble
/// convention is not yet board-confirmed, so the CLI sweeps them and the
/// operator reads which (if any) produces a positional or multiset match.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_bitexact_sweep() -> [(&'static str, Int4NativeBitExactResult); 4] {
    [
        (
            "twos-low",
            npu_int4_native_bitexact_selftest(Int4SelftestPacking::TwosLow),
        ),
        (
            "twos-high",
            npu_int4_native_bitexact_selftest(Int4SelftestPacking::TwosHigh),
        ),
        (
            "offset-low",
            npu_int4_native_bitexact_selftest(Int4SelftestPacking::OffsetLow),
        ),
        (
            "offset-high",
            npu_int4_native_bitexact_selftest(Int4SelftestPacking::OffsetHigh),
        ),
    ]
}

/// One candidate `PC_DATA_AMOUNT` value tried by `npu_int4_native_amount_sweep`
/// against the same real captured regcmd, and what happened when submitted.
#[derive(Clone, Copy)]
pub struct AmountSweepEntry {
    pub name: &'static str,
    pub amount: u32,
    /// `true` when the DPU-done pair asserted within the short poll window.
    pub done: bool,
    /// `INT_RAW_STATUS` at completion (if `done`) or at the short timeout —
    /// nonzero low bits (ignoring the permanently-sticky top two) mean SOME
    /// pipeline unit latched even if the DPU pair specifically didn't.
    pub raw_status: u32,
}

/// `npu int4-native-amount-sweep` — board-diagnostic ONLY (not a dispatch
/// path): `job::pc_data_amount()`'s `-8`-preamble formula was reverse
/// engineered against mtx512's own open-source-generated single-task blobs
/// (the working INT8/mode-2 path) and has never been independently verified
/// against a REAL librknnrt-compiled regcmd — which is what every captured
/// mode-10 blob is. Board-proven 2026-07-15: both the original per-task
/// submit loop AND the corrected single chained-submission
/// (`submit_multitask_and_wait`) produced IDENTICAL zero pipeline activity
/// (`INT_RAW_STATUS` showing only the two permanently-sticky top bits, i.e.
/// not even the CNA stage latched) — consistent with the PC unit never
/// validly starting the fetch, which is what a wrong `PC_DATA_AMOUNT` would
/// cause regardless of the task_number/completion-mask question that fix
/// addressed. This tries several plausible amount encodings against the
/// SAME patched buffer/addresses the real dispatcher would use, with a
/// short (~0.5s) poll per candidate instead of the normal 3s, and reports
/// which (if any) makes ANY pipeline unit latch.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_amount_sweep() -> Option<[AmountSweepEntry; 6]> {
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let blob = RKNPU2_MULTITASK_BLOBS.first()?;
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    let task_count = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none() {
        return None;
    }
    let weight_bytes = rows.checked_mul(row_bytes)?;
    let input_bytes = row_bytes;
    if task_count == 0 || weight_bytes % task_count != 0 || input_bytes % task_count != 0 {
        return None;
    }
    let per_task_weight_len = weight_bytes / task_count;
    let per_task_input_len = input_bytes / task_count;

    // Same deterministic filler as `npu_int4_native_selftest` — content
    // doesn't matter for this diagnostic, only whether the PC unit starts.
    let mut weights = alloc::vec![0u8; weight_bytes];
    for (i, b) in weights.iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(0x9E37_79B1).to_le_bytes()[0];
    }
    let mut input = alloc::vec![0u8; input_bytes];
    for (i, b) in input.iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(0x85EB_CA77).to_le_bytes()[0];
    }

    let dma_regcmd = crate::drivers::rknpu::mem::alloc_coherent(blob.regcmd.len())?;
    let dma_input = crate::drivers::rknpu::mem::alloc_coherent(input_bytes)?;
    let dma_weights = crate::drivers::rknpu::mem::alloc_coherent(weight_bytes)?;

    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    regcmd_buf[..blob.regcmd.len()].copy_from_slice(blob.regcmd);

    let input_base_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    for (i, task) in blob.tasks.iter().enumerate() {
        let task_input_pa = input_base_pa.wrapping_add((i * per_task_input_len) as u32);
        let task_weight_pa = weight_base_pa.wrapping_add((i * per_task_weight_len) as u32);
        let _ = patch_le32(regcmd_buf, task.in_off as usize, task_input_pa);
        let _ = patch_le32(regcmd_buf, task.wt_off as usize, task_weight_pa);
        // Output address deliberately left unpatched — this diagnostic only
        // checks whether the PC unit starts, not whether results are right.
    }

    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();
    ensure_npu_reset_once();

    let regcmd_slice = &regcmd_buf[..blob.regcmd.len()];
    let scratch_pa = dma_regcmd.iova();
    let len8 = (blob.regcmd.len() / 8) as u32;
    let candidates: [(&'static str, u32); 6] = [
        (
            "current(-8,scale2)",
            crate::drivers::rknpu::job::pc_data_amount(regcmd_slice),
        ),
        ("no_minus8", (len8 + 4 + 2 - 1) / 2 - 1),
        ("entries_minus1", len8.saturating_sub(1)),
        ("entries", len8),
        ("entries_div2_minus1", (len8 / 2).saturating_sub(1)),
        (
            "entries_x2_minus1",
            len8.saturating_mul(2).saturating_sub(1),
        ),
    ];

    let mut out = [AmountSweepEntry {
        name: "",
        amount: 0,
        done: false,
        raw_status: 0,
    }; 6];
    let poll_budget = crate::arch::aarch64::counter_frequency_hz().max(1) / 2; // ~0.5s/candidate
    for (slot, (name, amount)) in out.iter_mut().zip(candidates.iter()) {
        // Despite the name, `ensure_npu_reset_once` pulses a REAL reset every
        // call (only the clock boost is gated to run once) — re-arm before
        // EVERY candidate so a wedged pipeline from a wrong prior amount
        // can't make every later candidate look identically dead.
        ensure_npu_reset_once();
        dma_regcmd.sync_to_device();
        let (done, raw) = match crate::drivers::rknpu::job::debug_submit_with_amount(
            base,
            regcmd_slice,
            scratch_pa,
            task_count as u32,
            *amount,
            poll_budget,
        ) {
            Ok(status) => (true, status),
            Err(raw) => (false, raw),
        };
        *slot = AmountSweepEntry {
            name,
            amount: *amount,
            done,
            raw_status: raw,
        };
    }
    Some(out)
}

/// One candidate in `npu_int4_native_chained_probe`: a `PC_DATA_AMOUNT`
/// encoding tried against the WHOLE concatenated multi-task regcmd submitted as
/// ONE chained program (`task_number = N`, single trailer), with the sparse
/// bit-exact vectors so the output reveals whether cross-task K-chunk
/// accumulation now works.
#[derive(Clone, Copy)]
pub struct Int4ChainedProbeEntry {
    pub name: &'static str,
    pub amount: u32,
    /// DPU-done asserted within the poll window.
    pub done: bool,
    /// Raw output row 0 — for the sparse vectors, `n%7` (=0 at n=0) means both
    /// tasks accumulated; `3` means task0 only; `(n%7)-3` (=-3 at n=0) task1
    /// only.
    pub row0_got: i32,
    /// Rows where output != reference (`out[n] = ACT_CONST*(n%7)`); 0 = PASS.
    pub pos_mismatches: usize,
}

/// `npu int4-native-chained-probe` — test whether submitting all K-chunk tasks
/// as ONE chained PC program (the whole captured `blob.regcmd` + a SINGLE
/// PC-framing trailer, `task_number = tasks.len()`, one strobe) makes the
/// partial sums ACCUMULATE, unlike per-task framed submission which was proven
/// to keep only one task's contribution (board 2026-07-19; see
/// docs/npu/int4-native-bitexact-selftest.md). Uses the sparse bit-exact
/// vectors (twos-low, the confirmed packing) so the output reveals the
/// accumulation state directly, and sweeps candidate `PC_DATA_AMOUNT` encodings
/// (the multi-task amount is not yet validated). A candidate with
/// `pos_mismatches == 0` is the working chained dispatch.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_chained_probe() -> Option<[Int4ChainedProbeEntry; 6]> {
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let blob = RKNPU2_MULTITASK_BLOBS.first()?;
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    let task_count = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none() {
        return None;
    }
    if rows % 64 != 0 {
        return None;
    }
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || (t.kchunk as usize) % 32 != 0 || t.weight_bytes == 0 {
            return None;
        }
    }

    // Same sparse vectors as the bit-exact selftest (twos-low), so out[n] should
    // be ACT_CONST*(n%7) if both tasks accumulate.
    let packing = Int4SelftestPacking::TwosLow;
    let c = INT4_NATIVE_BITEXACT_ACT_CONST as i32;
    let mut reference = alloc::vec![0i32; rows];
    let weight_total: usize = blob.tasks.iter().map(|t| t.weight_bytes as usize).sum();
    let buf_bytes = rows.checked_mul(row_bytes)?.max(weight_total);
    let mut weights = alloc::vec![0u8; buf_bytes];
    let mut wt_pack = 0usize;
    for (t_idx, t) in blob.tasks.iter().enumerate() {
        let kchunk = t.kchunk as usize;
        let wbytes = t.weight_bytes as usize;
        let block = &mut weights[wt_pack..wt_pack + wbytes];
        for n in 0..rows {
            let contribution: i8 = if t_idx == 0 { 3 } else { ((n % 7) as i8) - 3 };
            store_int4_selftest_nibble(
                block,
                n,
                0,
                kchunk,
                contribution,
                packing,
                Int4SelftestLayout::NativeN64K32,
            );
            reference[n] += c * (contribution as i32);
        }
        wt_pack += wbytes;
    }
    let input_len: usize = blob.tasks.iter().map(|t| (t.kchunk as usize) / 2).sum();
    let act_nib = packing.nibble(INT4_NATIVE_BITEXACT_ACT_CONST);
    let act_byte = act_nib | (act_nib << 4);
    let input = alloc::vec![act_byte; input_len];

    // ONE chained program: the whole captured (already-concatenated) blob.regcmd
    // + a SINGLE trailer at the end. Task in/wt/out offsets are blob-relative,
    // so they patch directly into this buffer.
    let trailer_bytes = RKNPU2_PC_FRAMING_TRAILER.len() * 8;
    let regcmd_len = blob.regcmd.len() + trailer_bytes;
    let dma_regcmd = crate::drivers::rknpu::mem::alloc_coherent(regcmd_len)?;
    let dma_input = crate::drivers::rknpu::mem::alloc_coherent(input.len())?;
    let dma_weights = crate::drivers::rknpu::mem::alloc_coherent(weights.len())?;
    let dma_output = crate::drivers::rknpu::mem::alloc_coherent(rows.checked_mul(2)?)?;

    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    regcmd_buf[..blob.regcmd.len()].copy_from_slice(blob.regcmd);
    for (j, entry) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
        let at = blob.regcmd.len() + j * 8;
        regcmd_buf[at..at + 8].copy_from_slice(&entry.to_le_bytes());
    }

    let input_base_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let mut wt_acc = 0usize;
    let mut in_acc = 0usize;
    for task in blob.tasks.iter() {
        let task_input_pa = input_base_pa.wrapping_add(in_acc as u32);
        let task_weight_pa = weight_base_pa.wrapping_add(wt_acc as u32);
        patch_le32(regcmd_buf, task.in_off as usize, task_input_pa).ok()?;
        patch_le32(regcmd_buf, task.wt_off as usize, task_weight_pa).ok()?;
        if task.has_out() {
            patch_le32(regcmd_buf, task.out_off as usize, output_pa).ok()?;
        }
        in_acc += (task.kchunk / 2) as usize;
        wt_acc += task.weight_bytes as usize;
    }

    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();

    let scratch_pa = dma_regcmd.iova();
    let full = &regcmd_buf[..regcmd_len];
    let len8 = (regcmd_len / 8) as u32;
    let candidates: [(&'static str, u32); 6] = [
        (
            "trailer(-8,scale2)",
            crate::drivers::rknpu::job::pc_data_amount(full),
        ),
        (
            "blob_only(-8)",
            crate::drivers::rknpu::job::pc_data_amount(blob.regcmd),
        ),
        ("no_minus8", (len8 + 4 + 2 - 1) / 2 - 1),
        ("entries_minus1", len8.saturating_sub(1)),
        ("entries", len8),
        ("entries_div2_minus1", (len8 / 2).saturating_sub(1)),
    ];

    let mut out = [Int4ChainedProbeEntry {
        name: "",
        amount: 0,
        done: false,
        row0_got: 0,
        pos_mismatches: rows,
    }; 6];
    let poll_budget = crate::arch::aarch64::counter_frequency_hz().max(1); // ~1s/candidate
    let output_view = unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, rows) };
    for (slot, (name, amount)) in out.iter_mut().zip(candidates.iter()) {
        ensure_npu_reset_once();
        for v in output_view.iter_mut() {
            *v = 0;
        }
        dma_output.sync_to_device();
        dma_regcmd.sync_to_device();
        let done = crate::drivers::rknpu::job::debug_submit_with_amount(
            base,
            full,
            scratch_pa,
            task_count as u32,
            *amount,
            poll_budget,
        )
        .is_ok();
        dma_output.sync_from_device();
        let mut mism = 0usize;
        for (n, (&got, &exp)) in output_view.iter().zip(reference.iter()).enumerate() {
            let _ = n;
            if got as i32 != exp {
                mism += 1;
            }
        }
        *slot = Int4ChainedProbeEntry {
            name,
            amount: *amount,
            done,
            row0_got: output_view[0] as i32,
            pos_mismatches: mism,
        };
    }
    Some(out)
}

/// Find the value-field byte offset of the NPUOP that writes register `reg` in
/// a regcmd stream. Each 8-byte NPUOP is `op<<48 | value<<16 | reg` (LE): the
/// register id is bytes `[base, base+1]`, the 32-bit value at `base+2`. Returns
/// the LAST match (the active write when a register is programmed more than
/// once). `None` if the register is never written.
#[cfg(feature = "soc-rk3588")]
fn find_reg_value_offset(regcmd: &[u8], reg: u16) -> Option<usize> {
    let mut found = None;
    let n = regcmd.len() / 8;
    for i in 0..n {
        let base = i * 8;
        let entry_reg = u16::from_le_bytes([regcmd[base], regcmd[base + 1]]);
        if entry_reg == reg {
            found = Some(base + 2);
        }
    }
    found
}

/// CNA register ids used by the software-partial-sum probe.
#[cfg(feature = "soc-rk3588")]
const CNA_WEIGHT_BYTES_REG: u16 = 0x1030; // total weight byte count this task fetches
#[cfg(feature = "soc-rk3588")]
const CNA_FC_DATA_SIZE1_REG: u16 = 0x1088; // this task's K-dimension column count

/// Result of the software-partial-sum probe (`npu int4-native-swsum-probe`).
#[derive(Clone, Copy)]
pub struct Int4SwSumResult {
    pub ran: bool,
    /// Every per-task dispatch completed with DPU-done.
    pub all_tasks_ok: bool,
    pub rows: usize,
    pub tasks: usize,
    /// Rows where the CPU sum of per-task partials != reference (`out=n%7`).
    pub pos_mismatches: usize,
    /// `true` when the sorted multiset of the summed output equals the sorted
    /// reference (values right, rows possibly permuted).
    pub multiset_match: bool,
    pub first_bad_row: usize,
    pub first_bad_got: i32,
    pub first_bad_exp: i32,
    /// Summed output row 0 (`n%7`=0 correct).
    pub row0_sum: i32,
    /// Per-task partial at output row 0, for the first up-to-4 tasks (padded
    /// with 0). task0 should be +3, task1 −3 (=0%7−3) for the sparse vectors.
    pub task_p_row0: [i32; 4],
    /// Same at output row 1: task0 +3, task1 −2 (=1%7−3). A task1 value of −3
    /// here (same as row 0) means the per-row (N-dimension) mapping is stuck.
    pub task_p_row1: [i32; 4],
    /// Summed output for rows 0..16 — reference is `n%7` = 0,1,2,3,4,5,6,0,1,...
    /// Reveals the output-row (N) tiling/permutation pattern.
    pub sum_sample: [i32; 16],
    /// The LAST (DPU-template) task's raw partial for rows 0..16 — isolates the
    /// N-mapping of the write-enabled task from the CPU sum.
    pub last_task_sample: [i32; 16],
    /// Count of nonzero values across the LAST task's FULL output buffer. 8 ⇒
    /// only one output atom computed; ~rows ⇒ all rows computed (check the
    /// positions for a stride).
    pub last_nonzero_count: usize,
    /// First up-to-8 nonzero output indices in the last task's buffer (−1
    /// padded). A regular gap after index 7 reveals the output N-tiling stride.
    pub last_nz_idx: [i32; 8],
}

/// `npu int4-native-swsum-probe` — SOFTWARE partial-sum: since per-task
/// hardware accumulation could not be reproduced (per-task framed keeps only
/// one partial; single-buffer chaining never completes — see
/// docs/npu/int4-native-bitexact-selftest.md), compute each K-chunk task's
/// partial INDEPENDENTLY and add them on the CPU.
///
/// Only the task(s) carrying a DPU epilogue (`has_out`) can write output, so
/// that task's regcmd is used as a TEMPLATE for every task: for task `t` we
/// copy the DPU-capable template, patch its `WEIGHT_BYTES` (0x1030) and
/// `FC_DATA_SIZE1` (0x1088) to `t`'s K-chunk, point its weight/input addresses
/// at `t`'s data, frame + submit, and read `t`'s partial into its own buffer.
/// The CPU then sums the partials. Uses the sparse bit-exact vectors (twos-low)
/// so the summed output should be `ACT_CONST*(n%7)`; `pos_mismatches == 0` means
/// the partials are correct and their sum is bit-exact — i.e. int4 mode-10 is
/// numerically usable via software accumulation.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_swsum_probe() -> Int4SwSumResult {
    let mut res = Int4SwSumResult {
        ran: false,
        all_tasks_ok: false,
        rows: 0,
        tasks: 0,
        pos_mismatches: 0,
        multiset_match: false,
        first_bad_row: 0,
        first_bad_got: 0,
        first_bad_exp: 0,
        row0_sum: 0,
        task_p_row0: [0; 4],
        task_p_row1: [0; 4],
        sum_sample: [0; 16],
        last_task_sample: [0; 16],
        last_nonzero_count: 0,
        last_nz_idx: [-1; 8],
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res;
    };
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    res.rows = rows;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none() || rows % 64 != 0 {
        return res;
    }
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || (t.kchunk as usize) % 32 != 0 || t.weight_bytes == 0 {
            return res;
        }
    }
    // Need a DPU-capable task to use as the write-enabled template.
    let Some(tmpl_idx) = blob.tasks.iter().position(|t| t.has_out()) else {
        return res;
    };
    let tmpl = &blob.tasks[tmpl_idx];
    let tmpl_regcmd = blob.task_regcmd(tmpl_idx);
    // Locate the K-chunk register value offsets WITHIN the template slice.
    let (Some(wb_off), Some(fc_off)) = (
        find_reg_value_offset(tmpl_regcmd, CNA_WEIGHT_BYTES_REG),
        find_reg_value_offset(tmpl_regcmd, CNA_FC_DATA_SIZE1_REG),
    ) else {
        return res;
    };
    let tmpl_in_rel = (tmpl.in_off as usize).checked_sub(tmpl.offset as usize);
    let tmpl_wt_rel = (tmpl.wt_off as usize).checked_sub(tmpl.offset as usize);
    let tmpl_out_rel = (tmpl.out_off as usize).checked_sub(tmpl.offset as usize);
    let (Some(in_rel), Some(wt_rel), Some(out_rel)) = (tmpl_in_rel, tmpl_wt_rel, tmpl_out_rel)
    else {
        return res;
    };
    res.ran = true;

    // Sparse bit-exact vectors (twos-low): task0 contributes +3, task1 (n%7)-3;
    // correct summed out[n] = ACT_CONST*(n%7).
    let packing = Int4SelftestPacking::TwosLow;
    let c = INT4_NATIVE_BITEXACT_ACT_CONST as i32;
    let mut reference = alloc::vec![0i32; rows];
    let weight_total: usize = blob.tasks.iter().map(|t| t.weight_bytes as usize).sum();
    let buf_bytes = match rows.checked_mul(row_bytes) {
        Some(n) => n.max(weight_total),
        None => return res,
    };
    let mut weights = alloc::vec![0u8; buf_bytes];
    let mut wt_pack = 0usize;
    for (t_idx, t) in blob.tasks.iter().enumerate() {
        let kchunk = t.kchunk as usize;
        let wbytes = t.weight_bytes as usize;
        let block = &mut weights[wt_pack..wt_pack + wbytes];
        for n in 0..rows {
            let contribution: i8 = if t_idx == 0 { 3 } else { ((n % 7) as i8) - 3 };
            store_int4_selftest_nibble(
                block,
                n,
                0,
                kchunk,
                contribution,
                packing,
                Int4SelftestLayout::NativeN64K32,
            );
            reference[n] += c * (contribution as i32);
        }
        wt_pack += wbytes;
    }
    let input_len: usize = blob.tasks.iter().map(|t| (t.kchunk as usize) / 2).sum();
    let act_nib = packing.nibble(INT4_NATIVE_BITEXACT_ACT_CONST);
    let act_byte = act_nib | (act_nib << 4);
    let input = alloc::vec![act_byte; input_len];

    // NOTE: reconstructing + splicing the missing DPU output tail
    // (`build_int4_dpu_output_tail`) was tried and FAULTS the pipeline
    // (TASK-DISPATCH-ERR) — inserting ANY ops after the captured DPU_DST_BASE
    // desyncs the PC register-group / PC_REGISTER_AMOUNTS (reg 0x14) framing the
    // fixed trailer hardcodes for the exact captured length. So swsum runs the
    // captured template + trailer AS-IS (the 8-row diagnostic baseline). The
    // output-DMA fix needs either the PC-amounts protocol decoded, or a
    // re-capture of the complete/contextual regcmd. See the doc + memory.
    let _ = build_int4_dpu_output_tail; // kept for reference; not spliced
    let trailer_bytes = RKNPU2_PC_FRAMING_TRAILER.len() * 8;
    let framed_len = tmpl_regcmd.len() + trailer_bytes;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(framed_len),
        crate::drivers::rknpu::mem::alloc_coherent(input.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weights.len()),
        crate::drivers::rknpu::mem::alloc_coherent(rows * 2),
    ) else {
        return res;
    };
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();

    let input_base_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    let output_view = unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, rows) };

    // Accumulate each task's partial on the CPU.
    let mut sum = alloc::vec![0i32; rows];
    let mut all_ok = true;
    let mut wt_acc = 0usize;
    let mut in_acc = 0usize;
    for (t_idx, t) in blob.tasks.iter().enumerate() {
        ensure_npu_reset_once();
        let regcmd_buf =
            unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
        regcmd_buf[..tmpl_regcmd.len()].copy_from_slice(tmpl_regcmd);
        for (j, entry) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
            let at = tmpl_regcmd.len() + j * 8;
            regcmd_buf[at..at + 8].copy_from_slice(&entry.to_le_bytes());
        }
        // Re-shape the template to THIS task's K-chunk.
        if patch_le32(regcmd_buf, wb_off, t.weight_bytes).is_err()
            || patch_le32(regcmd_buf, fc_off, t.kchunk).is_err()
        {
            all_ok = false;
            break;
        }
        let task_input_pa = input_base_pa.wrapping_add(in_acc as u32);
        let task_weight_pa = weight_base_pa.wrapping_add(wt_acc as u32);
        if patch_le32(regcmd_buf, in_rel, task_input_pa).is_err()
            || patch_le32(regcmd_buf, wt_rel, task_weight_pa).is_err()
            || patch_le32(regcmd_buf, out_rel, output_pa).is_err()
        {
            all_ok = false;
            break;
        }
        in_acc += (t.kchunk / 2) as usize;
        wt_acc += t.weight_bytes as usize;

        for v in output_view.iter_mut() {
            *v = 0;
        }
        dma_output.sync_to_device();
        dma_regcmd.sync_to_device();
        // NOTE: setting the DPU to write > 8 output rows — whether by splicing
        // the missing DPU output-config ops into the regcmd OR by MMIO
        // pre-write of WDMA_SIZE_0/DATA_CUBE_CHANNEL/etc here — BOTH fault the
        // pipeline (TASK-DISPATCH-ERR; board 2026-07-19). The captured 63-op
        // task is structurally a single 8-row output atom; the vendor writes all
        // N rows via output-channel ITERATION (CBUF/CACC setup) not present in
        // this task. Making it write N needs a COMPLETE generated regcmd (port
        // tools/rknpu_int8_gen/vendor/npu_matmul.c to Rust with the decoded int4
        // precision fields), not replay-plus-patch of the partial capture. So
        // swsum runs the captured task AS-IS: proves per-task compute is
        // bit-exact on the 8 rows it writes; full-N is a separate generate-path.
        let raw = match crate::drivers::rknpu::job::submit_and_wait(
            base,
            &regcmd_buf[..framed_len],
            scratch_pa,
            task_input_pa,
            256,
        ) {
            Ok(v) => v,
            Err(()) => {
                all_ok = false;
                break;
            }
        };
        if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
            all_ok = false;
            break;
        }
        dma_output.sync_from_device();
        if t_idx < 4 {
            res.task_p_row0[t_idx] = output_view[0] as i32;
            if rows > 1 {
                res.task_p_row1[t_idx] = output_view[1] as i32;
            }
        }
        // Snapshot the DPU-template (has_out) task's raw N-mapping + the full
        // nonzero footprint (stride detection).
        if t_idx == tmpl_idx {
            for (s, &v) in res.last_task_sample.iter_mut().zip(output_view.iter()) {
                *s = v as i32;
            }
            let mut nz = 0usize;
            let mut slot = 0usize;
            for (idx, &v) in output_view.iter().enumerate() {
                if v != 0 {
                    nz += 1;
                    if slot < res.last_nz_idx.len() {
                        res.last_nz_idx[slot] = idx as i32;
                        slot += 1;
                    }
                }
            }
            res.last_nonzero_count = nz;
        }
        for (acc, &partial) in sum.iter_mut().zip(output_view.iter()) {
            *acc += partial as i32;
        }
    }
    res.all_tasks_ok = all_ok;
    if !all_ok {
        return res;
    }

    let mut mism = 0usize;
    for (n, (&got, &exp)) in sum.iter().zip(reference.iter()).enumerate() {
        if got != exp {
            if mism == 0 {
                res.first_bad_row = n;
                res.first_bad_got = got;
                res.first_bad_exp = exp;
            }
            mism += 1;
        }
    }
    res.pos_mismatches = mism;
    res.row0_sum = sum[0];
    for (s, &v) in res.sum_sample.iter_mut().zip(sum.iter()) {
        *s = v;
    }
    let mut got_sorted = sum.clone();
    let mut ref_sorted = reference.clone();
    got_sorted.sort_unstable();
    ref_sorted.sort_unstable();
    res.multiset_match = got_sorted == ref_sorted;
    res
}

/// One `out_size_e` candidate's result from `npu int4-native-generated-bitexact`.
#[derive(Clone, Copy)]
pub struct Int4GenBitExactEntry {
    /// `DPU_BS_OW_CFG` `size_e` code swept for this run (INT16 output — the one
    /// value the truncated capture could not pin down).
    pub size_e: u8,
    /// Every per-task generated dispatch completed with DPU-done.
    pub all_tasks_ok: bool,
    /// Rows where the CPU sum of per-task partials != reference (`out=c·n%7`).
    pub pos_mismatches: usize,
    /// Sorted output multiset equals sorted reference (values right, rows maybe
    /// permuted).
    pub multiset_match: bool,
    pub row0_sum: i32,
    pub first_bad_row: usize,
    pub first_bad_got: i32,
    pub first_bad_exp: i32,
    /// Nonzero count in the LAST task's full N-row output buffer. `~rows*6/7`
    /// ⇒ all N rows written (the generate-path goal); `8` ⇒ still a single
    /// output atom (generated tail didn't take).
    pub last_nonzero_count: usize,
    /// First up-to-8 nonzero output indices in the last task's buffer.
    pub last_nz_idx: [i32; 8],
    /// Highest nonzero output index in the last task's buffer. With a
    /// contiguous write cap this is `≈ last_nonzero_count*7/6`; if the write
    /// is strided/permuted it reaches `≈ rows-1` despite a low nonzero count.
    pub last_nz_max: i32,
    /// The LAST task's raw partial for rows 0..16 (`(n%7)-3` when written).
    pub last_task_sample: [i32; 16],
    /// CPU-summed output for rows 0..16 (reference `n%7`).
    pub sum_sample: [i32; 16],
}

/// Result of `npu int4-native-generated-bitexact`.
pub struct Int4GenBitExactResult {
    pub ran: bool,
    pub rows: usize,
    pub tasks: usize,
    pub entries: [Int4GenBitExactEntry; 3],
}

/// `out_size_e` candidates swept for the INT16 output (int8-out used 7, fp16
/// used 1; the int16 value is the on-silicon unknown).
#[cfg(feature = "soc-rk3588")]
const INT4_GEN_SIZE_E_CANDIDATES: [u8; 3] = [1, 3, 7];

/// `npu int4-native-generated-bitexact` — the GENERATE path (vs replay-and-patch
/// of the truncated capture, which is a dead end — see
/// docs/npu/int4-native-bitexact-selftest.md). For each K-chunk task of the
/// bundled mode-10 blob, GENERATE a complete, self-framed int4 regcmd via
/// `int4_gen::gen_int4_native_matmul_config` (the INT4 generator built from the decoded
/// int4 precision/layout fields — including the full DPU
/// output-DMA tail the capture lacked, so each task writes ALL N rows), append
/// the fixed PC-framing trailer, submit it, and CPU-accumulate the per-task
/// partials. Uses the sparse bit-exact vectors (twos-low) so the summed output
/// should be `ACT_CONST·(n%7)`.
///
/// Success = `pos_mismatches == 0` AND `last_nonzero_count ≈ rows*6/7` (all N
/// rows written, not just the 8-row atom the truncated capture produced). The
/// `out_size_e` sweep resolves the one INT16-output field the capture truncated
/// before.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_generated_bitexact() -> Int4GenBitExactResult {
    let blank = Int4GenBitExactEntry {
        size_e: 0,
        all_tasks_ok: false,
        pos_mismatches: 0,
        multiset_match: false,
        row0_sum: 0,
        first_bad_row: 0,
        first_bad_got: 0,
        first_bad_exp: 0,
        last_nonzero_count: 0,
        last_nz_idx: [-1; 8],
        last_nz_max: -1,
        last_task_sample: [0; 16],
        sum_sample: [0; 16],
    };
    let mut res = Int4GenBitExactResult {
        ran: false,
        rows: 0,
        tasks: 0,
        entries: [blank; 3],
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res;
    };
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    res.rows = rows;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none()
        || rows % 64 != 0
        || rows == 0
        || rows > 0x1FFF
    {
        return res;
    }
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || (t.kchunk as usize) % 32 != 0 || t.weight_bytes == 0 {
            return res;
        }
    }
    res.ran = true;

    // Sparse bit-exact vectors (twos-low): task0 contributes +3, task1 (n%7)-3;
    // correct summed out[n] = ACT_CONST*(n%7). Identical to the swsum probe.
    let packing = Int4SelftestPacking::TwosLow;
    let c = INT4_NATIVE_BITEXACT_ACT_CONST as i32;
    let mut reference = alloc::vec![0i32; rows];
    let weight_total: usize = blob.tasks.iter().map(|t| t.weight_bytes as usize).sum();
    let buf_bytes = match rows.checked_mul(row_bytes) {
        Some(n) => n.max(weight_total),
        None => return res,
    };
    let mut weights = alloc::vec![0u8; buf_bytes];
    let mut wt_pack = 0usize;
    for (t_idx, t) in blob.tasks.iter().enumerate() {
        let kchunk = t.kchunk as usize;
        let wbytes = t.weight_bytes as usize;
        let block = &mut weights[wt_pack..wt_pack + wbytes];
        for n in 0..rows {
            let contribution: i8 = if t_idx == 0 { 3 } else { ((n % 7) as i8) - 3 };
            store_int4_selftest_nibble(
                block,
                n,
                0,
                kchunk,
                contribution,
                packing,
                Int4SelftestLayout::NativeN64K32,
            );
            reference[n] += c * (contribution as i32);
        }
        wt_pack += wbytes;
    }
    let input_len: usize = blob.tasks.iter().map(|t| (t.kchunk as usize) / 2).sum();
    let act_nib = packing.nibble(INT4_NATIVE_BITEXACT_ACT_CONST);
    let act_byte = act_nib | (act_nib << 4);
    let input = alloc::vec![act_byte; input_len];

    // A generated program is exactly 104 config ops + the 8-entry trailer = 112
    // ops (896 bytes) — same length as the working INT8 blobs.
    let framed_len = (crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS
        + RKNPU2_PC_FRAMING_TRAILER.len())
        * 8;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(framed_len),
        crate::drivers::rknpu::mem::alloc_coherent(input.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weights.len()),
        crate::drivers::rknpu::mem::alloc_coherent(rows * 2),
    ) else {
        return res;
    };
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();

    let input_base_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    let output_view = unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, rows) };
    let tmpl_idx = blob.tasks.len() - 1;

    for (cand_idx, &size_e) in INT4_GEN_SIZE_E_CANDIDATES.iter().enumerate() {
        let entry = &mut res.entries[cand_idx];
        entry.size_e = size_e;
        let mut sum = alloc::vec![0i32; rows];
        let mut all_ok = true;
        let mut wt_acc = 0usize;
        let mut in_acc = 0usize;
        // One NPU reset before the loop (not between tasks — per-task reset
        // wipes nothing here since each task is CPU-accumulated, but a single
        // clean reset per sweep candidate keeps the pipeline sane).
        ensure_npu_reset_once();
        for (t_idx, t) in blob.tasks.iter().enumerate() {
            let task_input_pa = input_base_pa.wrapping_add(in_acc as u32);
            let task_weight_pa = weight_base_pa.wrapping_add(wt_acc as u32);
            in_acc += (t.kchunk / 2) as usize;
            wt_acc += t.weight_bytes as usize;

            let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                rows as u32,
                t.kchunk,
                task_input_pa,
                task_weight_pa,
                output_pa,
                size_e,
                0, // no output shift — sparse selftest sums stay in int16 range
            );
            let regcmd_buf =
                unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
            for (j, w) in ops.iter().enumerate() {
                regcmd_buf[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            let cfg_bytes = ops.len() * 8;
            for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                let at = cfg_bytes + j * 8;
                regcmd_buf[at..at + 8].copy_from_slice(&tw.to_le_bytes());
            }

            for v in output_view.iter_mut() {
                *v = 0;
            }
            dma_output.sync_to_device();
            dma_regcmd.sync_to_device();
            let raw = match crate::drivers::rknpu::job::submit_and_wait(
                base,
                &regcmd_buf[..framed_len],
                scratch_pa,
                task_input_pa,
                256,
            ) {
                Ok(v) => v,
                Err(()) => {
                    all_ok = false;
                    break;
                }
            };
            if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
                all_ok = false;
                break;
            }
            dma_output.sync_from_device();
            if t_idx == tmpl_idx {
                let mut nz = 0usize;
                let mut slot = 0usize;
                for (idx, &v) in output_view.iter().enumerate() {
                    if v != 0 {
                        nz += 1;
                        entry.last_nz_max = idx as i32;
                        if slot < entry.last_nz_idx.len() {
                            entry.last_nz_idx[slot] = idx as i32;
                            slot += 1;
                        }
                    }
                }
                entry.last_nonzero_count = nz;
                for (s, &v) in entry.last_task_sample.iter_mut().zip(output_view.iter()) {
                    *s = v as i32;
                }
            }
            for (acc, &partial) in sum.iter_mut().zip(output_view.iter()) {
                *acc += partial as i32;
            }
        }
        entry.all_tasks_ok = all_ok;
        if !all_ok {
            continue;
        }
        let mut mism = 0usize;
        for (n, (&got, &exp)) in sum.iter().zip(reference.iter()).enumerate() {
            if got != exp {
                if mism == 0 {
                    entry.first_bad_row = n;
                    entry.first_bad_got = got;
                    entry.first_bad_exp = exp;
                }
                mism += 1;
            }
        }
        entry.pos_mismatches = mism;
        entry.row0_sum = sum[0];
        for (s, &v) in entry.sum_sample.iter_mut().zip(sum.iter()) {
            *s = v;
        }
        let mut got_sorted = sum.clone();
        let mut ref_sorted = reference.clone();
        got_sorted.sort_unstable();
        ref_sorted.sort_unstable();
        entry.multiset_match = got_sorted == ref_sorted;
    }
    res
}

/// Native N-block: one generated matmul task computes exactly this many output
/// rows correctly (board 2026-07-19: a single task wrote 432 rows but only the
/// first 64 — one native N-block — carried correct values; the rest are stale
/// CACC data because the vendor iterates output channels across N-blocks and a
/// single task does not). So the generate path tiles N at 64.
#[cfg(feature = "soc-rk3588")]
const INT4_GEN_N_TILE: usize = 64;

/// Result of `npu int4-native-generated-tiled`.
pub struct Int4GenTiledResult {
    pub ran: bool,
    pub rows: usize,
    pub tasks: usize,
    pub n_tiles: usize,
    /// Every (N-tile × K-task) generated dispatch completed with DPU-done.
    pub all_ok: bool,
    pub pos_mismatches: usize,
    pub multiset_match: bool,
    pub row0_sum: i32,
    pub first_bad_row: usize,
    pub first_bad_got: i32,
    pub first_bad_exp: i32,
    /// Nonzero count across the whole CPU-summed output (`~rows*6/7` when all
    /// N rows land).
    pub nonzero_count: usize,
    pub sum_sample: [i32; 16],
}

/// `npu int4-native-generated-tiled` — the full GENERATE path with N tiled at
/// `INT4_GEN_N_TILE` (64). For each 64-row N-block and each K-chunk task, GENERATE
/// a complete single-block int4 regcmd (rows=64, the block's own weight/output
/// slice), submit it, and CPU-accumulate the K partials into that block's output
/// rows. Because one generated task is bit-exact for exactly one native N-block
/// (board-proven), tiling N makes ALL rows correct. Uses the sparse bit-exact
/// vectors (twos-low, size_e=7 — both board-confirmed); `pos_mismatches == 0`
/// AND `nonzero_count ≈ rows*6/7` ⇒ int4 mode-10 is numerically bit-exact for
/// the full geometry via generated regcmds. This is the production-shaped path
/// (replaces captured-blob replay in the live int4 matvec once it passes).
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_generated_tiled() -> Int4GenTiledResult {
    let mut res = int4_gen_tiled_blank();
    let (_base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res;
    };
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    res.rows = rows;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none() {
        return res;
    }
    // Reuse the captured blob's own K-chunk split so this stays a like-for-like
    // check of the generate path against the geometry we have ground truth for.
    let mut kchunks = alloc::vec::Vec::with_capacity(blob.tasks.len());
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || t.weight_bytes == 0 {
            return res;
        }
        kchunks.push(t.kchunk as usize);
    }
    int4_gen_tiled_bitexact_run(rows, cols, &kchunks)
}

/// `npu int4-native-generated-shape` — the CAPTURE-FREE generate path: bit-exact
/// check for a geometry with NO bundled blob (proves we can generate for the
/// fused decode shapes the vendor never let us capture). Validates INT4 caps +
/// geometry, computes its own K-split (chunks of ≤ `INT4_GEN_MAX_KCHUNK`), and
/// runs the same sparse bit-exact vectors through `int4_gen_tiled_bitexact_run`.
/// `pos=0` ⇒ generation is correct for this shape without any capture.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_generated_shape(rows: usize, cols: usize) -> Int4GenTiledResult {
    let mut res = int4_gen_tiled_blank();
    res.rows = rows;
    let (_base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if caps.0 & PrecisionCaps::INT4.0 == 0
        || rows == 0
        || rows % INT4_GEN_N_TILE != 0
        || rows > 0x1FFF
        || cols == 0
        || cols % 32 != 0
    {
        return res;
    }
    let Some(kchunks) = int4_split_kchunks(cols) else {
        return res;
    };
    res.tasks = kchunks.len();
    int4_gen_tiled_bitexact_run(rows, cols, &kchunks)
}

/// Largest single-task K-chunk the generate path uses. The captured vendor
/// program split K=8960 as 8192+768, and the bit-exact selftest board-proved a
/// single generated task computes a K=8192 chunk correctly, so 8192 is a known
/// safe bound (also `cols/2 ≤ 32768` keeps `weight_bytes_per_kernel` within one
/// CBUF bank, the generator's own limit).
#[cfg(feature = "soc-rk3588")]
const INT4_GEN_MAX_KCHUNK: usize = 8192;

/// Split `cols` into 32-aligned K-chunks each ≤ `INT4_GEN_MAX_KCHUNK`. Returns
/// `None` if `cols` is not a positive multiple of 32. Mirrors the captured
/// vendor split (8960 → 8192 + 768); most real decode shapes (cols ≤ 5632) are
/// a single chunk.
#[cfg(feature = "soc-rk3588")]
fn int4_split_kchunks(cols: usize) -> Option<alloc::vec::Vec<usize>> {
    if cols == 0 || cols % 32 != 0 {
        return None;
    }
    let mut chunks = alloc::vec::Vec::new();
    let mut remaining = cols;
    while remaining > 0 {
        let take = remaining.min(INT4_GEN_MAX_KCHUNK);
        chunks.push(take);
        remaining -= take;
    }
    Some(chunks)
}

#[cfg(feature = "soc-rk3588")]
fn int4_gen_tiled_blank() -> Int4GenTiledResult {
    Int4GenTiledResult {
        ran: false,
        rows: 0,
        tasks: 0,
        n_tiles: 0,
        all_ok: false,
        pos_mismatches: 0,
        multiset_match: false,
        row0_sum: 0,
        first_bad_row: 0,
        first_bad_got: 0,
        first_bad_exp: 0,
        nonzero_count: 0,
        sum_sample: [0; 16],
    }
}

/// Sparse bit-exact per-K-chunk contribution at output row `n` (column 0). One
/// chunk ⇒ `n%7`; multi-chunk ⇒ first chunk `+3`, last chunk `(n%7)-3`, middle
/// chunks `0`, so the K-accumulated reference is `n%7` for any chunk count.
#[cfg(feature = "soc-rk3588")]
#[inline]
fn int4_bitexact_contribution(t_idx: usize, t_count: usize, n: usize) -> i8 {
    let r = (n % 7) as i8;
    if t_count <= 1 {
        r
    } else if t_idx == 0 {
        3
    } else if t_idx == t_count - 1 {
        r - 3
    } else {
        0
    }
}

/// Core of the generate+tile+CPU-accumulate bit-exact check, keyed on an
/// explicit K-split (`kchunks`, summing to `cols`) rather than a captured blob.
/// For each 64-row N-block × K-chunk it GENERATES a complete single-block int4
/// regcmd (rows=64, that block's weight/output slice, size_e=7, shift=0),
/// submits it, and CPU-accumulates the K partials. Weights use the sparse
/// vectors (`int4_bitexact_contribution`) so the summed output is `ACT_CONST·
/// (n%7)`; `pos_mismatches == 0` ⇒ generation is bit-exact for this geometry.
/// Shared by `npu_int4_native_generated_tiled` (blob geometry) and
/// `npu_int4_native_generated_shape` (capture-free geometry).
#[cfg(feature = "soc-rk3588")]
fn int4_gen_tiled_bitexact_run(rows: usize, cols: usize, kchunks: &[usize]) -> Int4GenTiledResult {
    let mut res = int4_gen_tiled_blank();
    res.rows = rows;
    res.tasks = kchunks.len();
    if rows == 0 || rows % INT4_GEN_N_TILE != 0 || rows > 0x1FFF || cols == 0 || kchunks.is_empty()
    {
        return res;
    }
    let mut ksum = 0usize;
    for &k in kchunks.iter() {
        if k == 0 || k % 32 != 0 || k / 2 > 32768 {
            return res;
        }
        ksum += k;
    }
    if ksum != cols {
        return res;
    }
    let n_tiles = rows / INT4_GEN_N_TILE;
    res.n_tiles = n_tiles;
    res.ran = true;

    let (base, _caps) = Rk3588sNpu::new().rk3588_base_caps();
    let t_count = kchunks.len();

    // Sparse bit-exact vectors (twos-low). Weights packed per K-chunk as a
    // full-N native (N/64, K/32, 64, 32) block — an N-tile sub-task reads the
    // contiguous 64-row sub-block at offset nt*(kchunk/2)*64 within that block.
    let packing = Int4SelftestPacking::TwosLow;
    let c = INT4_NATIVE_BITEXACT_ACT_CONST as i32;
    let mut reference = alloc::vec![0i32; rows];
    let weight_total: usize = kchunks.iter().map(|&k| (k / 2) * rows).sum();
    let mut weights = alloc::vec![0u8; weight_total.max(1)];
    let mut wt_pack = 0usize;
    // Byte size of one K-chunk's weight block per N-tile (64 kernels).
    let mut tile_wbytes = alloc::vec![0usize; t_count];
    let mut task_wt_base = alloc::vec![0usize; t_count];
    for (t_idx, &kchunk) in kchunks.iter().enumerate() {
        let wbytes = (kchunk / 2) * rows;
        task_wt_base[t_idx] = wt_pack;
        tile_wbytes[t_idx] = (kchunk / 2) * INT4_GEN_N_TILE;
        let block = &mut weights[wt_pack..wt_pack + wbytes];
        for n in 0..rows {
            let contribution = int4_bitexact_contribution(t_idx, t_count, n);
            store_int4_selftest_nibble(
                block,
                n,
                0,
                kchunk,
                contribution,
                packing,
                Int4SelftestLayout::NativeN64K32,
            );
            reference[n] += c * (contribution as i32);
        }
        wt_pack += wbytes;
    }
    // Activations: one packed int4 stream per K-chunk (kchunk/2 bytes), constant.
    let input_len: usize = kchunks.iter().map(|&k| k / 2).sum();
    let act_nib = packing.nibble(INT4_NATIVE_BITEXACT_ACT_CONST);
    let act_byte = act_nib | (act_nib << 4);
    let input = alloc::vec![act_byte; input_len.max(1)];

    let framed_len = (crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS
        + RKNPU2_PC_FRAMING_TRAILER.len())
        * 8;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(framed_len),
        crate::drivers::rknpu::mem::alloc_coherent(input.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weights.len()),
        crate::drivers::rknpu::mem::alloc_coherent(INT4_GEN_N_TILE * 2),
    ) else {
        return res;
    };
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();

    let input_base_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    // The output buffer holds ONE N-tile (64 rows); each sub-task overwrites it
    // and we copy the 64 rows into the CPU accumulator at the tile's offset.
    let output_view =
        unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, INT4_GEN_N_TILE) };

    // Per-K-chunk input PA (constant across N-tiles — activations don't depend
    // on N).
    let mut task_in_base = alloc::vec![0u32; t_count];
    {
        let mut in_acc = 0usize;
        for (t_idx, &kchunk) in kchunks.iter().enumerate() {
            task_in_base[t_idx] = input_base_pa.wrapping_add(in_acc as u32);
            in_acc += kchunk / 2;
        }
    }

    let mut sum = alloc::vec![0i32; rows];
    let mut all_ok = true;
    ensure_npu_reset_once();
    'outer: for nt in 0..n_tiles {
        for (t_idx, &kchunk) in kchunks.iter().enumerate() {
            let task_input_pa = task_in_base[t_idx];
            // Weight slice for this N-block within this K-chunk's native block.
            let wt_off = task_wt_base[t_idx] + nt * tile_wbytes[t_idx];
            let task_weight_pa = weight_base_pa.wrapping_add(wt_off as u32);

            let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                INT4_GEN_N_TILE as u32,
                kchunk as u32,
                task_input_pa,
                task_weight_pa,
                output_pa,
                7, // size_e for INT16 output (board-confirmed)
                0, // no output shift — sparse selftest sums stay in int16 range
            );
            let regcmd_buf =
                unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
            for (j, w) in ops.iter().enumerate() {
                regcmd_buf[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            let cfg_bytes = ops.len() * 8;
            for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                let at = cfg_bytes + j * 8;
                regcmd_buf[at..at + 8].copy_from_slice(&tw.to_le_bytes());
            }

            for v in output_view.iter_mut() {
                *v = 0;
            }
            dma_output.sync_to_device();
            dma_regcmd.sync_to_device();
            let raw = match crate::drivers::rknpu::job::submit_and_wait(
                base,
                &regcmd_buf[..framed_len],
                scratch_pa,
                task_input_pa,
                256,
            ) {
                Ok(v) => v,
                Err(()) => {
                    all_ok = false;
                    break 'outer;
                }
            };
            if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
                all_ok = false;
                break 'outer;
            }
            dma_output.sync_from_device();
            let base_row = nt * INT4_GEN_N_TILE;
            for (i, &partial) in output_view.iter().enumerate() {
                sum[base_row + i] += partial as i32;
            }
        }
    }
    res.all_ok = all_ok;
    if !all_ok {
        return res;
    }

    let mut mism = 0usize;
    let mut nz = 0usize;
    for (n, (&got, &exp)) in sum.iter().zip(reference.iter()).enumerate() {
        if got != 0 {
            nz += 1;
        }
        if got != exp {
            if mism == 0 {
                res.first_bad_row = n;
                res.first_bad_got = got;
                res.first_bad_exp = exp;
            }
            mism += 1;
        }
    }
    res.pos_mismatches = mism;
    res.nonzero_count = nz;
    res.row0_sum = sum[0];
    for (s, &v) in res.sum_sample.iter_mut().zip(sum.iter()) {
        *s = v;
    }
    let mut got_sorted = sum.clone();
    let mut ref_sorted = reference.clone();
    got_sorted.sort_unstable();
    ref_sorted.sort_unstable();
    res.multiset_match = got_sorted == ref_sorted;
    res
}

/// One (weight, activation, shift) point of the output-clamp characterisation.
#[derive(Clone, Copy)]
pub struct Int4ClampEntry {
    pub w: i8,
    pub a: i8,
    pub shift: u8,
    /// Both K-tasks dispatched with DPU-done.
    pub all_ok: bool,
    /// CPU-summed output at row 0 (all rows equal for constant vectors).
    pub row0: i32,
    /// A per-task DPU output hit the INT16 rail (±32767/−32768) ⇒ clamped.
    pub saturated: bool,
    /// Analytic pre-shift sum per row: `cols * w * a`.
    pub raw_sum: i64,
    /// Expected post-shift value `raw_sum >> shift` (arithmetic), for comparison
    /// against `row0` — reveals the DPU shift's rounding/sign semantics.
    pub expected_shifted: i64,
}

/// Result of `npu int4-native-clamp-probe`.
pub struct Int4ClampResult {
    pub ran: bool,
    pub rows: usize,
    pub cols: usize,
    pub tasks: usize,
    pub entries: [Int4ClampEntry; 8],
}

/// `(weight, activation)` magnitude cases × output-shift sweep for the clamp probe.
#[cfg(feature = "soc-rk3588")]
const INT4_CLAMP_CASES: [(i8, i8); 2] = [(7, 7), (-8, 7)];
#[cfg(feature = "soc-rk3588")]
const INT4_CLAMP_SHIFTS: [u8; 4] = [0, 2, 4, 6];

/// `npu int4-native-clamp-probe` — characterise the INT16 output clamp/scale for
/// LARGE matvec sums (the gate before wiring int4 into live decode: the
/// bit-exact selftest kept sums in `0..6`, but real matvecs over `cols≈9000`
/// with int4 operands reach `cols*w*a ≈ ±500K`, far past INT16 `±32768`).
///
/// Uses CONSTANT full-K vectors (weight `w`, activation `a`) so every output row
/// equals `cols*w*a` pre-shift, sweeping `out_shift` (→ `CORE_CLIP_TRUNCATE`,
/// the accumulator right-shift). Runs only N-tile 0 (output is row-independent
/// for constant vectors) × both K-tasks with CPU accumulation. Per point it
/// reports `row0` (got), whether any per-task write hit the INT16 rail
/// (`saturated`), and `expected_shifted = (cols*w*a) >> shift` — so the board
/// output reveals the smallest non-saturating shift AND the shift's
/// rounding/sign behaviour (does `row0 == expected_shifted`?). That fixes the
/// per-layer output shift the live W4A4 decode path will need.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_clamp_probe() -> Int4ClampResult {
    let blank = Int4ClampEntry {
        w: 0,
        a: 0,
        shift: 0,
        all_ok: false,
        row0: 0,
        saturated: false,
        raw_sum: 0,
        expected_shifted: 0,
    };
    let mut res = Int4ClampResult {
        ran: false,
        rows: 0,
        cols: 0,
        tasks: 0,
        entries: [blank; 8],
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res;
    };
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    res.rows = rows;
    res.cols = cols;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none()
        || rows % INT4_GEN_N_TILE != 0
        || rows == 0
    {
        return res;
    }
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || (t.kchunk as usize) % 32 != 0 || t.weight_bytes == 0 {
            return res;
        }
    }
    res.ran = true;

    // Only N-tile 0 is exercised (constant vectors ⇒ every row is identical), so
    // pack COMPACTLY: one 64-kernel weight tile per K-task + its activation
    // stream. Offsets are recomputed per case since the fill value changes.
    let tile_wbytes: alloc::vec::Vec<usize> = blob
        .tasks
        .iter()
        .map(|t| (t.kchunk as usize / 2) * INT4_GEN_N_TILE)
        .collect();
    let in_bytes: alloc::vec::Vec<usize> =
        blob.tasks.iter().map(|t| t.kchunk as usize / 2).collect();
    let wt_total: usize = tile_wbytes.iter().sum();
    let in_total: usize = in_bytes.iter().sum();

    let framed_len = (crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS
        + RKNPU2_PC_FRAMING_TRAILER.len())
        * 8;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(framed_len),
        crate::drivers::rknpu::mem::alloc_coherent(in_total.max(1)),
        crate::drivers::rknpu::mem::alloc_coherent(wt_total.max(1)),
        crate::drivers::rknpu::mem::alloc_coherent(INT4_GEN_N_TILE * 2),
    ) else {
        return res;
    };
    ensure_npu_clock_once();
    let scratch_pa = dma_regcmd.iova();
    let output_pa = dma_output.iova();
    let output_view =
        unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, INT4_GEN_N_TILE) };

    let mut entry_idx = 0usize;
    'cases: for &(w, a) in INT4_CLAMP_CASES.iter() {
        // Constant vectors: every packed nibble is the same, so every byte is a
        // uniform fill (layout-independent). twos-low nibble of the value.
        let w_nib = (w as u8) & 0x0F;
        let a_nib = (a as u8) & 0x0F;
        let w_byte = w_nib | (w_nib << 4);
        let a_byte = a_nib | (a_nib << 4);
        let weights_buf =
            unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
        for b in weights_buf[..wt_total].iter_mut() {
            *b = w_byte;
        }
        let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
        for b in input_buf[..in_total].iter_mut() {
            *b = a_byte;
        }
        dma_weights.sync_to_device();
        dma_input.sync_to_device();
        let raw_sum = (cols as i64) * (w as i64) * (a as i64);

        for &shift in INT4_CLAMP_SHIFTS.iter() {
            let e = &mut res.entries[entry_idx];
            e.w = w;
            e.a = a;
            e.shift = shift;
            e.raw_sum = raw_sum;
            e.expected_shifted = raw_sum >> shift;

            let mut sum0: i32 = 0;
            let mut all_ok = true;
            let mut saturated = false;
            ensure_npu_reset_once();
            let mut wt_off = 0usize;
            let mut in_off = 0usize;
            for (t_idx, t) in blob.tasks.iter().enumerate() {
                let task_weight_pa = dma_weights.iova().wrapping_add(wt_off as u32);
                let task_input_pa = dma_input.iova().wrapping_add(in_off as u32);
                wt_off += tile_wbytes[t_idx];
                in_off += in_bytes[t_idx];

                let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                    INT4_GEN_N_TILE as u32,
                    t.kchunk,
                    task_input_pa,
                    task_weight_pa,
                    output_pa,
                    7,
                    shift,
                );
                let regcmd_buf =
                    unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
                for (j, wop) in ops.iter().enumerate() {
                    regcmd_buf[j * 8..j * 8 + 8].copy_from_slice(&wop.to_le_bytes());
                }
                let cfg_bytes = ops.len() * 8;
                for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                    let at = cfg_bytes + j * 8;
                    regcmd_buf[at..at + 8].copy_from_slice(&tw.to_le_bytes());
                }
                for v in output_view.iter_mut() {
                    *v = 0;
                }
                dma_output.sync_to_device();
                dma_regcmd.sync_to_device();
                let raw = match crate::drivers::rknpu::job::submit_and_wait(
                    base,
                    &regcmd_buf[..framed_len],
                    scratch_pa,
                    task_input_pa,
                    256,
                ) {
                    Ok(v) => v,
                    Err(()) => {
                        all_ok = false;
                        break;
                    }
                };
                if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
                    all_ok = false;
                    break;
                }
                dma_output.sync_from_device();
                let p = output_view[0];
                if p == i16::MAX || p == i16::MIN {
                    saturated = true;
                }
                sum0 += p as i32;
            }
            e.all_ok = all_ok;
            e.row0 = sum0;
            e.saturated = saturated;
            entry_idx += 1;
            if !all_ok {
                // A dispatch failure invalidates the rest of this sweep row but
                // keep going to the next case for coverage.
                continue 'cases;
            }
        }
    }
    res
}

/// Result of `npu int4-native-actlayout-probe`.
pub struct Int4ActLayoutResult {
    pub ran: bool,
    pub cols: usize,
    pub tasks: usize,
    /// All K-chunk dispatches completed with DPU-done.
    pub all_ok: bool,
    /// CPU reference `Σ_k ws(k)·as(k)` (same for every output row — the weights
    /// are row-independent so the probe isolates the activation K-pairing).
    pub reference: i32,
    /// The NPU's summed output at row 0.
    pub row0: i32,
    /// All 64 output rows of the N-tile equal `reference` (⇒ linear-k activation
    /// packing pairs correctly with the native weight k-order).
    pub all_rows_match: bool,
    /// First output row whose value != reference (`usize::MAX` if none).
    pub first_bad_row: usize,
    pub first_bad_got: i32,
}

/// Linear-k activation pack value at reduction position `k` (twos-low nibble,
/// even k → low). Period-3 so it co-varies with the weight's period-5 pattern —
/// their product's sum is sensitive to any k-permutation.
#[cfg(feature = "soc-rk3588")]
#[inline]
fn actlayout_as(k: usize) -> i8 {
    (k % 3) as i8 - 1 // {-1, 0, 1}
}
#[cfg(feature = "soc-rk3588")]
#[inline]
fn actlayout_ws(k: usize) -> i8 {
    (k % 5) as i8 - 2 // {-2, -1, 0, 1, 2}
}

/// `npu int4-native-actlayout-probe` — validate the ACTIVATION K-layout, the one
/// piece the bit-exact selftest deliberately isolated out (it used a CONSTANT
/// activation, which is permutation-invariant, so it never checked that a real
/// non-constant activation pairs with the correct weight along K). This is the
/// final gate before live W4A4 decode.
///
/// Uses NON-constant, k-dependent weights `ws(k)` and activations `as(k)`
/// (row-independent, so the N-mapping — already proven — is factored out) packed
/// with the hypothesised LINEAR-k order (2 int4/byte, even k → low nibble,
/// exactly the weight nibble convention). If the NPU output equals the CPU
/// reference `Σ_k ws(k)·as(k)` on every row, the linear-k packing is correct and
/// real activations can be fed. A mismatch means the DPU reads activations in a
/// different k-order (a permutation still to reverse-engineer).
///
/// Runs one N-tile (64 rows, all expected equal) × the blob's K-chunks with CPU
/// accumulation; shift=0 keeps the small sums in INT16 range.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_actlayout_probe() -> Int4ActLayoutResult {
    let mut res = Int4ActLayoutResult {
        ran: false,
        cols: 0,
        tasks: 0,
        all_ok: false,
        reference: 0,
        row0: 0,
        all_rows_match: false,
        first_bad_row: usize::MAX,
        first_bad_got: 0,
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(blob) = RKNPU2_MULTITASK_BLOBS.first() else {
        return res;
    };
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    res.cols = cols;
    res.tasks = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none()
        || rows < INT4_GEN_N_TILE
    {
        return res;
    }
    let mut kchunks = alloc::vec::Vec::with_capacity(blob.tasks.len());
    for t in blob.tasks.iter() {
        if t.kchunk == 0 || (t.kchunk as usize) % 32 != 0 || t.weight_bytes == 0 {
            return res;
        }
        kchunks.push(t.kchunk as usize);
    }
    res.ran = true;

    // CPU reference: Σ_k ws(k)·as(k) over global k (row-independent).
    let mut reference: i32 = 0;
    for k in 0..cols {
        reference += (actlayout_ws(k) as i32) * (actlayout_as(k) as i32);
    }
    res.reference = reference;

    // Pack ONE N-tile (64 rows) of weights per K-chunk (native layout) with the
    // k-dependent ws(k), and the activation stream per K-chunk with the linear-k
    // as(k). Weights are the same for all 64 rows (ws depends only on k).
    let packing = Int4SelftestPacking::TwosLow;
    let wt_total: usize = kchunks.iter().map(|&k| (k / 2) * INT4_GEN_N_TILE).sum();
    let in_total: usize = kchunks.iter().map(|&k| k / 2).sum();
    let mut weights = alloc::vec![0u8; wt_total.max(1)];
    let mut input = alloc::vec![0u8; in_total.max(1)];
    let mut wt_off = 0usize;
    let mut in_off = 0usize;
    let mut k_base = 0usize;
    let mut wt_base = alloc::vec![0usize; kchunks.len()];
    let mut in_base = alloc::vec![0usize; kchunks.len()];
    for (t_idx, &kchunk) in kchunks.iter().enumerate() {
        wt_base[t_idx] = wt_off;
        in_base[t_idx] = in_off;
        let wblock = &mut weights[wt_off..wt_off + (kchunk / 2) * INT4_GEN_N_TILE];
        for n in 0..INT4_GEN_N_TILE {
            for c in 0..kchunk {
                store_int4_selftest_nibble(
                    wblock,
                    n,
                    c,
                    kchunk,
                    actlayout_ws(k_base + c),
                    packing,
                    Int4SelftestLayout::NativeN64K32,
                );
            }
        }
        // Linear-k activation packing: k → byte k/2, even k low nibble.
        let iblock = &mut input[in_off..in_off + kchunk / 2];
        for c in 0..kchunk {
            let nib = packing.nibble(actlayout_as(k_base + c));
            let byte = &mut iblock[c / 2];
            if c % 2 == 0 {
                *byte = (*byte & 0xF0) | nib;
            } else {
                *byte = (*byte & 0x0F) | (nib << 4);
            }
        }
        wt_off += (kchunk / 2) * INT4_GEN_N_TILE;
        in_off += kchunk / 2;
        k_base += kchunk;
    }

    let framed_len = (crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS
        + RKNPU2_PC_FRAMING_TRAILER.len())
        * 8;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(framed_len),
        crate::drivers::rknpu::mem::alloc_coherent(input.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weights.len()),
        crate::drivers::rknpu::mem::alloc_coherent(INT4_GEN_N_TILE * 2),
    ) else {
        return res;
    };
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();

    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    let output_view =
        unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, INT4_GEN_N_TILE) };

    let mut sum = alloc::vec![0i32; INT4_GEN_N_TILE];
    let mut all_ok = true;
    ensure_npu_reset_once();
    for (t_idx, &kchunk) in kchunks.iter().enumerate() {
        let task_weight_pa = dma_weights.iova().wrapping_add(wt_base[t_idx] as u32);
        let task_input_pa = dma_input.iova().wrapping_add(in_base[t_idx] as u32);
        let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
            INT4_GEN_N_TILE as u32,
            kchunk as u32,
            task_input_pa,
            task_weight_pa,
            output_pa,
            7,
            0,
        );
        let regcmd_buf =
            unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
        for (j, w) in ops.iter().enumerate() {
            regcmd_buf[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
        }
        let cfg_bytes = ops.len() * 8;
        for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
            let at = cfg_bytes + j * 8;
            regcmd_buf[at..at + 8].copy_from_slice(&tw.to_le_bytes());
        }
        for v in output_view.iter_mut() {
            *v = 0;
        }
        dma_output.sync_to_device();
        dma_regcmd.sync_to_device();
        let raw = match crate::drivers::rknpu::job::submit_and_wait(
            base,
            &regcmd_buf[..framed_len],
            scratch_pa,
            task_input_pa,
            256,
        ) {
            Ok(v) => v,
            Err(()) => {
                all_ok = false;
                break;
            }
        };
        if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
            all_ok = false;
            break;
        }
        dma_output.sync_from_device();
        for (acc, &p) in sum.iter_mut().zip(output_view.iter()) {
            *acc += p as i32;
        }
    }
    res.all_ok = all_ok;
    if !all_ok {
        return res;
    }
    res.row0 = sum[0];
    let mut matched = true;
    for (i, &v) in sum.iter().enumerate() {
        if v != reference {
            if matched {
                res.first_bad_row = i;
                res.first_bad_got = v;
            }
            matched = false;
        }
    }
    res.all_rows_match = matched;
    res
}

/// One tile-count point of the N-tile single-strobe scaling probe.
#[derive(Clone, Copy)]
pub struct Int4NStrobeEntry {
    /// Number of independent N-tiles batched into this strobe (= `task_number`).
    pub tiles: usize,
    /// The strobe completed (DPU-done) within the PRODUCTION poll window.
    pub done: bool,
    /// Rows (of tiles*64) whose output != reference `n%7`.
    pub pos_mismatches: usize,
    /// Nonzero count in the LAST tile's 64-row slice (0 ⇒ it never ran — the PC
    /// stopped iterating before the final task).
    pub last_tile_nz: usize,
    /// Wall-clock microseconds for the single strobe (a TIMEOUT shows ~3s).
    pub us: u64,
}

/// Result of `npu int4-native-nstrobe-probe`.
pub struct Int4NStrobeResult {
    pub ran: bool,
    pub candidates: [Int4NStrobeEntry; 5],
    pub used: usize,
}

/// `npu int4-native-nstrobe-probe` — find how many independent N-tiles run
/// correctly in ONE multi-task strobe via the PRODUCTION `submit_multitask_and
/// _wait` primitive (not the diagnostic `debug_submit_with_amount`). Board
/// 2026-07-20 proved `task_number=2` works; the live-decode wiring assumed the
/// batch scales to 32 and STALLED, so this sweeps `task_number ∈ {2,4,8,16,32}`
/// and reports, per count, `done`, `pos` (mismatches vs `n%7` over the tiles it
/// should have written), `last_tile_nz` (0 ⇒ the PC stopped before the last
/// task), and `us` (a ~3s value = the production poll TIMEOUT). The largest
/// count with `done pos=0` is the safe `INT4_GEN_MAX_STROBE_TILES`. Synthetic
/// 2048×2048, sparse vectors so `out[n]=n%7`.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_nstrobe_probe() -> Int4NStrobeResult {
    const ROWS: usize = 2048; // up to 32 N-tiles
    const COLS: usize = 2048; // single K-chunk (2048/2=1024 ≤ CBUF bank)
    const MAX_TILES: usize = ROWS / INT4_GEN_N_TILE;
    let blank = Int4NStrobeEntry {
        tiles: 0,
        done: false,
        pos_mismatches: 0,
        last_tile_nz: 0,
        us: 0,
    };
    let mut res = Int4NStrobeResult {
        ran: false,
        candidates: [blank; 5],
        used: 0,
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if caps.0 & PrecisionCaps::INT4.0 == 0 {
        return res;
    }
    res.ran = true;

    // Sparse weights: col 0 = n%7, activation const 1 → out[n]=n%7.
    let packing = Int4SelftestPacking::TwosLow;
    let mut reference = [0i32; ROWS];
    let wt_bytes = ROWS * COLS / 2;
    let mut weights = alloc::vec![0u8; wt_bytes];
    for n in 0..ROWS {
        let v = (n % 7) as i8;
        store_int4_selftest_nibble(
            &mut weights,
            n,
            0,
            COLS,
            v,
            packing,
            Int4SelftestLayout::NativeN64K32,
        );
        reference[n] = v as i32;
    }
    let act_nib = packing.nibble(1);
    let act_byte = act_nib | (act_nib << 4);
    let input = alloc::vec![act_byte; COLS / 2];

    let block_ops =
        crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS + RKNPU2_PC_FRAMING_TRAILER.len();
    let block_bytes = block_ops * 8;
    let total_bytes = block_bytes * MAX_TILES;

    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(total_bytes),
        crate::drivers::rknpu::mem::alloc_coherent(input.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weights.len()),
        crate::drivers::rknpu::mem::alloc_coherent(ROWS * 2),
    ) else {
        return res;
    };
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();

    let input_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    let output_view = unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, ROWS) };
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);

    let counts: [usize; 5] = [2, 4, 8, 16, 32];
    for (i, &tiles) in counts.iter().enumerate() {
        if tiles > MAX_TILES {
            break;
        }
        let e = &mut res.candidates[i];
        e.tiles = tiles;
        let regcmd_buf =
            unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
        for nt in 0..tiles {
            let wt_pa = weight_base_pa.wrapping_add((nt * (COLS / 2) * 64) as u32);
            let out_pa = output_pa.wrapping_add((nt * INT4_GEN_N_TILE * 2) as u32);
            let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                INT4_GEN_N_TILE as u32,
                COLS as u32,
                input_pa,
                wt_pa,
                out_pa,
                7,
                0,
            );
            let blk = nt * block_bytes;
            for (j, w) in ops.iter().enumerate() {
                regcmd_buf[blk + j * 8..blk + j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            let cfg = blk + ops.len() * 8;
            for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                regcmd_buf[cfg + j * 8..cfg + j * 8 + 8].copy_from_slice(&tw.to_le_bytes());
            }
        }
        for v in output_view.iter_mut() {
            *v = 0;
        }
        dma_output.sync_to_device();
        dma_regcmd.sync_to_device();
        ensure_npu_reset_once();
        let start = crate::arch::aarch64::counter_value();
        // PRODUCTION primitive — exactly what run_llm_int4_native_w4a4_matvec uses.
        let ok = crate::drivers::rknpu::job::submit_multitask_and_wait(
            base,
            &regcmd_buf[..tiles * block_bytes],
            scratch_pa,
            tiles as u32,
            256,
        )
        .is_ok();
        e.us = crate::arch::aarch64::counter_value().wrapping_sub(start) * 1_000_000 / hz;
        e.done = ok;
        if !ok {
            rearm_npu_reset();
        }
        dma_output.sync_from_device();
        let n_rows = tiles * INT4_GEN_N_TILE;
        let mut mism = 0usize;
        for n in 0..n_rows {
            if (output_view[n] as i32) != reference[n] {
                mism += 1;
            }
        }
        e.pos_mismatches = mism;
        let last0 = (tiles - 1) * INT4_GEN_N_TILE;
        e.last_tile_nz = output_view[last0..last0 + INT4_GEN_N_TILE]
            .iter()
            .filter(|&&v| v != 0)
            .count();
    }
    res.used = counts.len().min(MAX_TILES.max(1));
    res
}

/// One candidate of the multi-task framing probe (`tiles=4` fixed).
#[derive(Clone, Copy)]
pub struct Int4NFrameEntry {
    pub label: &'static str,
    /// The `PC_REGISTER_AMOUNTS` (reg 0x14) value written in each block's
    /// trailer (`NO_TRAILER`/config-only when `u32::MAX`).
    pub reg14: u32,
    pub done: bool,
    /// Mismatches vs `n%7` over the 4×64 output rows.
    pub pos_mismatches: usize,
    pub us: u64,
}

/// Result of `npu int4-native-nframe-probe`.
pub struct Int4NFrameResult {
    pub ran: bool,
    pub candidates: [Int4NFrameEntry; 6],
    pub used: usize,
}

/// `npu int4-native-nframe-probe` — crack the multi-task framing for >2 tiles.
/// Board 2026-07-20: `task_number=4..32` EXECUTES every task (last tile writes
/// correct output) but never asserts `DPU_DONE`, so the poll times out — a
/// PC-framing detail, not a task-count limit. The prime suspect is
/// `PC_REGISTER_AMOUNTS` (reg 0x14, "register amount for each task"), which the
/// single-task trailer leaves 0. This fixes `tiles=4` and sweeps candidate reg
/// 0x14 values (0 = baseline; the per-task op counts; the whole/per-task
/// amounts) plus a config-only-blocks + single-trailer variant. A candidate
/// with `done pos=0` is the correct >2-tile framing to wire in (then raise
/// `INT4_GEN_MAX_STROBE_TILES`). Synthetic 256×2048, `out[n]=n%7`.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_nframe_probe() -> Int4NFrameResult {
    const TILES: usize = 4;
    const ROWS: usize = TILES * 64;
    const COLS: usize = 2048;
    let blank = Int4NFrameEntry {
        label: "",
        reg14: 0,
        done: false,
        pos_mismatches: 0,
        us: 0,
    };
    let mut res = Int4NFrameResult {
        ran: false,
        candidates: [blank; 6],
        used: 0,
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if caps.0 & PrecisionCaps::INT4.0 == 0 {
        return res;
    }
    res.ran = true;

    let packing = Int4SelftestPacking::TwosLow;
    let mut reference = [0i32; ROWS];
    let mut weights = alloc::vec![0u8; ROWS * COLS / 2];
    for n in 0..ROWS {
        let v = (n % 7) as i8;
        store_int4_selftest_nibble(
            &mut weights,
            n,
            0,
            COLS,
            v,
            packing,
            Int4SelftestLayout::NativeN64K32,
        );
        reference[n] = v as i32;
    }
    let act_nib = packing.nibble(1);
    let input = alloc::vec![act_nib | (act_nib << 4); COLS / 2];

    let cfg_ops = crate::drivers::rknpu::int4_gen::INT4_GEN_CONFIG_OPS;
    let block_ops = cfg_ops + RKNPU2_PC_FRAMING_TRAILER.len();
    let block_bytes = block_ops * 8;
    let cap_bytes = block_bytes * TILES;

    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(cap_bytes),
        crate::drivers::rknpu::mem::alloc_coherent(input.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weights.len()),
        crate::drivers::rknpu::mem::alloc_coherent(ROWS * 2),
    ) else {
        return res;
    };
    unsafe { core::slice::from_raw_parts_mut(dma_input.va(), input.len()) }.copy_from_slice(&input);
    unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), weights.len()) }
        .copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    ensure_npu_clock_once();
    let input_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    let output_view = unsafe { core::slice::from_raw_parts_mut(dma_output.va() as *mut i16, ROWS) };
    let hz = crate::arch::aarch64::counter_frequency_hz().max(1);
    let npuop =
        |op: u64, val: u32, reg: u16| -> u64 { (op << 48) | ((val as u64) << 16) | (reg as u64) };

    // reg14 candidates: NO_TRAILER sentinel = config-only blocks + one shared
    // trailer at the end (vendor-style). Others patch each block's trailer
    // reg-0x14 (PC_REGISTER_AMOUNTS) to the value.
    const NO_TRAILER: u32 = u32::MAX;
    let candidates: [(&'static str, u32); 6] = [
        ("reg14=0 (baseline)", 0),
        ("reg14=cfg_ops", cfg_ops as u32),
        ("reg14=block_ops", block_ops as u32),
        ("reg14=cfg_ops-1", (cfg_ops as u32).saturating_sub(1)),
        ("reg14=block_ops-1", (block_ops as u32).saturating_sub(1)),
        ("config-only+1trailer", NO_TRAILER),
    ];

    for (i, &(label, reg14)) in candidates.iter().enumerate() {
        let e = &mut res.candidates[i];
        e.label = label;
        e.reg14 = reg14;
        let regcmd_buf =
            unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
        let program_len;
        if reg14 == NO_TRAILER {
            // N config-only blocks (cfg_ops each) + ONE trailer at the end.
            for nt in 0..TILES {
                let wt_pa = weight_base_pa.wrapping_add((nt * (COLS / 2) * 64) as u32);
                let out_pa = output_pa.wrapping_add((nt * 64 * 2) as u32);
                let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                    64,
                    COLS as u32,
                    input_pa,
                    wt_pa,
                    out_pa,
                    7,
                    0,
                );
                let blk = nt * cfg_ops * 8;
                for (j, w) in ops.iter().enumerate() {
                    regcmd_buf[blk + j * 8..blk + j * 8 + 8].copy_from_slice(&w.to_le_bytes());
                }
            }
            let tail = TILES * cfg_ops * 8;
            for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                regcmd_buf[tail + j * 8..tail + j * 8 + 8].copy_from_slice(&tw.to_le_bytes());
            }
            program_len = tail + RKNPU2_PC_FRAMING_TRAILER.len() * 8;
        } else {
            // N self-framed blocks; patch each trailer's reg-0x14 value.
            for nt in 0..TILES {
                let wt_pa = weight_base_pa.wrapping_add((nt * (COLS / 2) * 64) as u32);
                let out_pa = output_pa.wrapping_add((nt * 64 * 2) as u32);
                let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                    64,
                    COLS as u32,
                    input_pa,
                    wt_pa,
                    out_pa,
                    7,
                    0,
                );
                let blk = nt * block_bytes;
                for (j, w) in ops.iter().enumerate() {
                    regcmd_buf[blk + j * 8..blk + j * 8 + 8].copy_from_slice(&w.to_le_bytes());
                }
                let cfg = blk + cfg_ops * 8;
                for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                    // Entry index 1 is the reg-0x14 NPUOP; rewrite its value.
                    let word = if j == 1 {
                        npuop(0x0101, reg14, 0x14)
                    } else {
                        *tw
                    };
                    regcmd_buf[cfg + j * 8..cfg + j * 8 + 8].copy_from_slice(&word.to_le_bytes());
                }
            }
            program_len = TILES * block_bytes;
        }
        for v in output_view.iter_mut() {
            *v = 0;
        }
        dma_output.sync_to_device();
        dma_regcmd.sync_to_device();
        ensure_npu_reset_once();
        let start = crate::arch::aarch64::counter_value();
        let ok = crate::drivers::rknpu::job::submit_multitask_and_wait(
            base,
            &regcmd_buf[..program_len],
            scratch_pa,
            TILES as u32,
            256,
        )
        .is_ok();
        e.us = crate::arch::aarch64::counter_value().wrapping_sub(start) * 1_000_000 / hz;
        e.done = ok;
        if !ok {
            rearm_npu_reset();
        }
        dma_output.sync_from_device();
        let mut mism = 0usize;
        for n in 0..ROWS {
            if (output_view[n] as i32) != reference[n] {
                mism += 1;
            }
        }
        e.pos_mismatches = mism;
    }
    res.used = candidates.len();
    res
}

/// The fixed 8-entry PC-framing trailer that terminates every mtx512-generated
/// regcmd (byte-identical across all bundled `*_m2.rknnblob` INT8 blobs —
/// 64x64, 1536x1536, 2048x2048 verified). Each u64 is one NPUOP
/// (`op<<48 | value<<16 | reg`); the load-bearing entries write the PC unit's
/// OWN registers from inside the stream: `reg=0x14` (`PC_DATA_AMOUNT` block,
/// op=0x0101) and `reg=0x08` (`PC_OP_EN` block, op=0x0081, value=0xd) — the
/// embedded self-execute trigger. A REAL librknnrt-captured regcmd (every
/// `*_m10.rknnblob`) is missing this trailer (the v9/v10 kprobe grabbed only
/// the register-config payload the driver DMAs, not the framing), which is
/// why replaying it produced ZERO pipeline activity on the board 2026-07-15.
const RKNPU2_PC_FRAMING_TRAILER: [u64; 8] = [
    0x0000_0000_0000_0000,
    0x0101_0000_0000_0014,
    0x0041_0000_0000_0000,
    0x0081_0000_000d_0008,
    0x0000_0000_0000_0000,
    0x0000_0000_0000_0000,
    0x0000_0000_0000_0000,
    0x0000_0000_0000_0000,
];

/// Build the DPU output write-DMA tail (generator ops[58]..[91]) missing from
/// the truncated mode-10 captures, which end at `DPU_DST_BASE_ADD` (0x4020).
/// Without these the DPU writes only one 8-row output atom (board 2026-07-19).
/// Reconstructed from `tools/rknpu_int8_gen/vendor/npu_matmul.c` for the matvec
/// case M=1 (so `dataout_width−1 = dataout_height−1 = 0`) with N output rows:
/// the load-bearing register is `DPU_WDMA_SIZE_0` (0x4058) = channel_wdma =
/// N−1, which drives writing all N channels. Each entry is one NPUOP
/// `(op<<48)|(val<<16)|reg` with `op = 0x1001` for the DPU register block.
/// Returns raw little-endian bytes ready to splice in before the PC trailer.
/// The LUT block (ops[92]..[103], all 0, EW/LUT-bypassed) is deliberately
/// omitted — add it if the DPU stalls.
#[cfg(feature = "soc-rk3588")]
fn build_int4_dpu_output_tail(rows: usize) -> alloc::vec::Vec<u8> {
    const DPU_OP: u64 = 0x1001;
    let ch = (rows.saturating_sub(1)) as u64 & 0x1FFF; // dataout_channel = N-1
    let npuop = |reg: u64, val: u64| -> u64 { (DPU_OP << 48) | ((val & 0xFFFF_FFFF) << 16) | reg };
    // MINIMAL tail: only the output-DMA GEOMETRY registers that control how many
    // channels the DPU writes. The CNA side already computes all N (captured
    // CNA_WEIGHT_SIZE2 0x1038=0x01010600, weight_kernels=1536), and the 8-row
    // dispatch completed fine WITHOUT any BS/BN/EW mode configs — so those
    // (0x4040/50/60/70…) are omitted here to avoid conflicting with the captured
    // DPU_FEATURE_MODE_CFG (0x1E4) and faulting the pipeline. If this still caps
    // rows, add the mode/bypass configs incrementally.
    let entries: [(u64, u64); 6] = [
        (0x4024, 1 << 4),          // DST_SURF_STRIDE = dst_surf_stride(1)<<4
        (0x4030, 0),               // DATA_CUBE_WIDTH  = width-1 = 0
        (0x4034, 0),               // DATA_CUBE_HEIGHT = M-1 = 0
        (0x403C, (ch << 16) | ch), // DATA_CUBE_CHANNEL = (N-1)|(N-1)
        (0x4058, ch),              // WDMA_SIZE_0 = channel_wdma = N-1  (THE fix)
        (0x40C0, 2 << 4),          // SURFACE_ADD = surf_add<<4 (int16 stride*2)
    ];
    let mut out = alloc::vec::Vec::with_capacity(entries.len() * 8);
    for (reg, val) in entries.iter() {
        out.extend_from_slice(&npuop(*reg, *val).to_le_bytes());
    }
    out
}

/// `npu int4-native-framed-probe` — HYPOTHESIS TEST for the missing-trailer
/// root cause (see `RKNPU2_PC_FRAMING_TRAILER`). For each populated task of
/// the bundled mode-10 blob, builds `[task config][8-entry framing trailer]`,
/// patches that task's own addresses (task-relative), submits it as a
/// single-task program, and reports the raw INT_STATUS/INT_RAW result.
///
/// The decisive signal: even task0 is CNA-only (no DPU epilogue) so it will
/// NOT assert `DPU_DONE_MASK` (0x300) — but if the trailer makes the PC unit
/// actually execute, its `raw_status` should now carry LOW pipeline-done bits
/// (e.g. the CNA pair) BEYOND the permanently-sticky `0xc0000000`, instead of
/// the bare `0xc0000000` every un-framed attempt produced. That would confirm
/// the trailer hypothesis before the production dispatcher is rewired to it.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_native_framed_probe() -> Option<[AmountSweepEntry; 2]> {
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let blob = RKNPU2_MULTITASK_BLOBS.first()?;
    let rows = blob.rows as usize;
    let cols = blob.cols as usize;
    let row_bytes = blob.row_bytes as usize;
    let task_count = blob.tasks.len();
    if int4_native_dispatch_precheck(caps.0, rows, cols, row_bytes).is_none() {
        return None;
    }
    let weight_bytes = rows.checked_mul(row_bytes)?;
    let input_bytes = row_bytes;
    if task_count == 0 || weight_bytes % task_count != 0 || input_bytes % task_count != 0 {
        return None;
    }
    let per_task_weight_len = weight_bytes / task_count;
    let per_task_input_len = input_bytes / task_count;

    let mut weights = alloc::vec![0u8; weight_bytes];
    for (i, b) in weights.iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(0x9E37_79B1).to_le_bytes()[0];
    }
    let mut input = alloc::vec![0u8; input_bytes];
    for (i, b) in input.iter_mut().enumerate() {
        *b = (i as u32).wrapping_mul(0x85EB_CA77).to_le_bytes()[0];
    }

    // One DMA buffer per resource; the regcmd buffer is re-filled per task.
    let trailer_bytes = RKNPU2_PC_FRAMING_TRAILER.len() * 8;
    let max_task_len = blob.tasks.iter().map(|t| t.len as usize).max()? + trailer_bytes;
    let dma_regcmd = crate::drivers::rknpu::mem::alloc_coherent(max_task_len)?;
    let dma_input = crate::drivers::rknpu::mem::alloc_coherent(input_bytes)?;
    let dma_weights = crate::drivers::rknpu::mem::alloc_coherent(weight_bytes)?;
    let dma_output = crate::drivers::rknpu::mem::alloc_coherent(rows * 2)?;

    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf[..input.len()].copy_from_slice(&input);
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf[..weights.len()].copy_from_slice(&weights);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();

    let input_base_pa = dma_input.iova();
    let weight_base_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    ensure_npu_clock_once();

    let mut out = [AmountSweepEntry {
        name: "",
        amount: 0,
        done: false,
        raw_status: 0,
    }; 2];
    let poll_budget = crate::arch::aarch64::counter_frequency_hz().max(1); // ~1s/task
    for (idx, task) in blob.tasks.iter().take(2).enumerate() {
        ensure_npu_reset_once();
        let task_bytes = task.len as usize;
        let framed_len = task_bytes + trailer_bytes;
        let regcmd_buf =
            unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
        // [task config bytes] then [trailer].
        regcmd_buf[..task_bytes].copy_from_slice(blob.task_regcmd(idx));
        for (j, entry) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
            regcmd_buf[task_bytes + j * 8..task_bytes + j * 8 + 8]
                .copy_from_slice(&entry.to_le_bytes());
        }
        // Patch this task's own addresses at TASK-RELATIVE offsets (we copied
        // only this task's slice, so subtract the task's base offset).
        let in_rel = (task.in_off as usize).checked_sub(task.offset as usize)?;
        let wt_rel = (task.wt_off as usize).checked_sub(task.offset as usize)?;
        let task_input_pa = input_base_pa.wrapping_add((idx * per_task_input_len) as u32);
        let task_weight_pa = weight_base_pa.wrapping_add((idx * per_task_weight_len) as u32);
        let _ = patch_le32(regcmd_buf, in_rel, task_input_pa);
        let _ = patch_le32(regcmd_buf, wt_rel, task_weight_pa);
        if task.has_out() {
            if let Some(out_rel) = (task.out_off as usize).checked_sub(task.offset as usize) {
                let _ = patch_le32(regcmd_buf, out_rel, output_pa);
            }
        }
        dma_regcmd.sync_to_device();
        let framed = &regcmd_buf[..framed_len];
        let amount = crate::drivers::rknpu::job::pc_data_amount(framed);
        let (done, raw) = match crate::drivers::rknpu::job::debug_submit_with_amount(
            base,
            framed,
            scratch_pa,
            1,
            amount,
            poll_budget,
        ) {
            Ok(status) => (true, status),
            Err(raw) => (false, raw),
        };
        out[idx] = AmountSweepEntry {
            name: if idx == 0 { "task0" } else { "task1" },
            amount,
            done,
            raw_status: raw,
        };
    }
    Some(out)
}

/// Bounds the caller-supplied slices against the geometry the NPU will DMA,
/// mirroring `int8_request_lengths_ok`.  The regcmd makes the engine DMA
/// `rows` int32 accumulators OUT to `output_int32` and `rows*row_bytes`
/// packed-int4 weight bytes IN from `weights_int4`; a slice shorter than that
/// geometry would be an out-of-bounds DMA into the surrounding kernel heap.
fn int4_request_lengths_ok(
    rows: usize,
    row_bytes: usize,
    weights_len: usize,
    output_len: usize,
) -> bool {
    if rows == 0 {
        return false;
    }
    match rows.checked_mul(row_bytes) {
        Some(weight_bytes) => output_len >= rows && weights_len >= weight_bytes,
        None => false,
    }
}

/// Host-testable guard: INT4 is supported AND a mode-11 blob matches the
/// requested geometry.  Mirrors `int8_dispatch_precheck`, including the
/// 13-bit single-task row ceiling (same DPU fields, same truncation).
fn int4_dispatch_precheck(
    caps_bits: u8,
    rows: usize,
    cols: usize,
    row_bytes: usize,
    blobs: &[RknpuRegcmdBlob],
) -> bool {
    if caps_bits & PrecisionCaps::INT4.0 == 0 {
        return false;
    }
    if rows > RKNPU2_SINGLE_TASK_MAX_ROWS {
        return false;
    }
    blobs.iter().any(|b| {
        b.mode == RKNPU2_INT4_W4A8_MODE
            && b.rows as usize == rows
            && b.cols as usize == cols
            && b.row_bytes as usize == row_bytes
    })
}

/// Shared RKNPU2 INT4 W4A8 matvec dispatcher used by both `Rk3588Npu` and
/// `Rk3588sNpu`.  Mirrors `rknpu_run_llm_int8_matvec` for the
/// `RKNN_INT8_MM_INT4_TO_INT32` mode: it copies the looked-up template blob
/// into a stack scratch buffer and patches the 3 baked absolute addresses
/// (input/weight/output) with the runtime PAs before submit.  Returns `Err`
/// (clean CPU/INT8 fallback) when the INT4 caps bit is clear, no mode-11 blob
/// matches the geometry, the caller slices are too short for the DMA, or
/// `INT4_ADDR_OFFSETS` is still `None` (mode-11 layout not yet captured).
fn rknpu_run_llm_int4_matvec(
    base: usize,
    caps: PrecisionCaps,
    req: &mut LlmInt4MatVecRequest<'_>,
) -> Result<LlmOffloadMode, ()> {
    rknpu_run_llm_int4_matvec_patched_output_rows(base, caps, req, None, req.rows)
}

fn rknpu_run_llm_int4_matvec_patched(
    base: usize,
    caps: PrecisionCaps,
    req: &mut LlmInt4MatVecRequest<'_>,
    reg_patch: Option<Int4RegcmdPatch>,
) -> Result<LlmOffloadMode, ()> {
    rknpu_run_llm_int4_matvec_patched_output_rows(base, caps, req, reg_patch, req.rows)
}

fn rknpu_run_llm_int4_matvec_patched_output_rows(
    base: usize,
    caps: PrecisionCaps,
    req: &mut LlmInt4MatVecRequest<'_>,
    reg_patch: Option<Int4RegcmdPatch>,
    output_rows: usize,
) -> Result<LlmOffloadMode, ()> {
    let dispatch_start = crate::arch::aarch64::counter_value();
    if !int4_dispatch_precheck(
        caps.0,
        req.rows,
        req.cols,
        req.row_bytes,
        RKNPU2_MATVEC_BLOBS,
    ) {
        return Err(());
    }
    // Bound the caller slices against the DMA geometry BEFORE we hand the
    // engine their physical addresses — a short output_int32/weights_int4
    // would otherwise be an out-of-bounds DMA into the kernel heap.
    let staged_weights_len = req.weights_dma.map(|(_, len)| len);
    if !int4_request_lengths_ok(
        req.rows,
        req.row_bytes,
        staged_weights_len.unwrap_or(req.weights_int4.len()),
        req.output_int32.len(),
    ) {
        return Err(());
    }
    // The mode-11 regcmd bakes absolute DMA addresses.  Refuse to submit
    // unless the matching blob carries captured/generated address offsets,
    // so we never DMA into the blob's stale baked addresses.
    let blob = lookup_rknpu2_matvec_blob(req.rows, req.cols, req.row_bytes, RKNPU2_INT4_W4A8_MODE)
        .ok_or(())?;
    if !blob.has_patch_offsets() {
        return Err(());
    }
    let regcmd = blob.regcmd;

    let output_rows = output_rows.max(req.rows);
    if req.output_int32.len() < output_rows {
        return Err(());
    }
    let output_bytes = output_rows
        .checked_mul(core::mem::size_of::<u64>())
        .ok_or(())?;
    let lease = ScratchLease::take(regcmd.len(), req.input_int8.len(), output_bytes).ok_or(())?;
    let dma_regcmd = lease.regcmd();
    let dma_input = lease.input();
    let dma_output = lease.output();
    let dma_weights = match req.weights_dma {
        Some(_) => None,
        None => Some(crate::drivers::rknpu::mem::alloc_coherent(req.weights_int4.len()).ok_or(())?),
    };

    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let output_buf = unsafe {
        core::slice::from_raw_parts_mut(
            dma_output.va().cast::<i32>(),
            dma_output.len() / core::mem::size_of::<i32>(),
        )
    };
    regcmd_buf[..regcmd.len()].copy_from_slice(regcmd);
    for (dst, src) in input_buf.iter_mut().zip(req.input_int8.iter().copied()) {
        *dst = src as u8;
    }
    if let Some(w) = dma_weights.as_ref() {
        // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
        let weights_buf = unsafe { core::slice::from_raw_parts_mut(w.va(), w.len()) };
        for (dst, src) in weights_buf.iter_mut().zip(req.weights_int4.iter().copied()) {
            *dst = src;
        }
    }
    for item in output_buf.iter_mut().take(output_rows) {
        *item = 0;
    }

    let input_pa = dma_input.iova();
    let weight_pa = match (req.weights_dma, dma_weights.as_ref()) {
        (Some((pa, _)), _) => pa,
        (None, Some(w)) => w.iova(),
        (None, None) => return Err(()),
    };
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    patch_blob_addrs(regcmd_buf, blob, input_pa, weight_pa, output_pa)?;
    if let Some(patch) = reg_patch {
        patch_int4_regcmd_knobs(regcmd_buf, patch)?;
    }

    dma_regcmd.sync_to_device();
    dma_input.sync_to_device();
    if let Some(w) = dma_weights.as_ref() {
        w.sync_to_device();
    }
    dma_output.sync_to_device();
    ensure_npu_clock_once();
    // Reset once per boot + rearm-on-error, same policy as the INT8 path.
    ensure_npu_reset_once();
    let Ok(raw) = crate::drivers::rknpu::job::submit_and_wait(
        base,
        &regcmd_buf[..regcmd.len()],
        scratch_pa,
        input_pa,
        256,
    ) else {
        rearm_npu_reset();
        return Err(());
    };
    if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
        rearm_npu_reset();
        return Err(());
    }
    dma_output.sync_from_device();
    req.output_int32[..output_rows].copy_from_slice(&output_buf[..output_rows]);
    record_npu_shape_dispatch(
        req.rows,
        req.cols,
        false,
        crate::arch::aarch64::counter_value().wrapping_sub(dispatch_start),
    );
    Ok(LlmOffloadMode::Hardware)
}

/// Q4 LLM matvec via the RKNPU2 module port.  Delegates to
/// `drivers::rknpu::job::submit_and_wait` which programs the MMIO
/// per `rknpu_job_subcore_commit_pc` from the GPL kernel driver and
/// blocks on IRQ-driven completion (polling fallback when IRQ isn't
/// wired).  Activation gate: needs a pre-compiled regcmd blob for
/// the requested geometry — see `lookup_rknpu2_matvec_regcmd` and
/// `tools/rknpu_compile_matvec.py`.
impl Rk3588Npu {
    pub fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_q4_matvec(self.core.map.base, &self.core.map.precision_caps, request)
    }

    /// INT8 (w8a8) LLM matvec — same RKNPU2 silicon, mode 2.  Delegates
    /// to the shared `rknpu_run_llm_int8_matvec` dispatcher.
    pub fn run_llm_int8_matvec(
        &mut self,
        req: &mut LlmInt8MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int8_matvec(self.core.map.base, &self.core.map.precision_caps, req)
    }

    /// Stacked INT8 dispatch (2026-11-15) — shared dispatcher.
    pub fn run_llm_int8_stack(
        &mut self,
        req: &mut LlmInt8StackRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int8_stack(&self.core.map.precision_caps, req)
    }

    /// Batched (M>1) INT8 prefill-GEMM — delegates to the shared
    /// `rknpu_run_llm_int8_matvec_batched` dispatcher (2026-10-06).
    pub fn run_llm_int8_matvec_batched(
        &mut self,
        req: &mut LlmInt8MatVecBatchedRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int8_matvec_batched(self.core.map.base, &self.core.map.precision_caps, req)
    }

    /// INT4 (W4A8) LLM matvec — same RKNPU2 silicon, mode 11.  Delegates
    /// to the shared `rknpu_run_llm_int4_matvec` dispatcher.
    pub fn run_llm_int4_matvec(
        &mut self,
        req: &mut LlmInt4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int4_matvec(self.core.map.base, self.core.map.precision_caps, req)
    }

    /// Return the MMIO base address and precision capabilities for this device.
    /// Used by `npu_int8_selftest` to avoid making private fields public.
    pub(crate) fn rk3588_base_caps(&self) -> (usize, PrecisionCaps) {
        (self.core.map.base, self.core.map.precision_caps)
    }
}

/// Raw 32-bit MMIO write — kept as a small helper so the
/// register-programming sequence above reads close to the
/// `writel(value, base + offset)` shape of the GPL driver source it
/// mirrors.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn mmio_write32(addr: usize, value: u32) {
    // Safety: callers pass base + TRM register offsets of the live NPU core MMIO window.
    unsafe {
        core::ptr::write_volatile(addr as *mut u32, value);
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn mmio_read32(addr: usize) -> u32 {
    // Safety: callers pass base + TRM register offsets of the live NPU core MMIO window.
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

impl NpuDevice for Rk3588Npu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

/// RK3588S NPU — single-die variant of the RK3588.
/// Same RKNPU2 silicon (6 TOPS × 3 cores = 18 TOPS), same MMIO base address.
/// `expected_id` is None because the `SoC` revision ID may differ from the RK3588.
pub struct Rk3588sNpu {
    core: MmioNpuCore,
}

impl Rk3588sNpu {
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::RK3588S_NPU_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x0004,
            reg_status: 0x0010,
            reg_model_ptr: 0x0020,
            reg_input_ptr: 0x0028,
            reg_input_len: 0x0030,
            reg_output_len: 0x0038,
            reg_precision: 0x0040,
            expected_id: None, // Accept any non-fault ID; revision varies
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            precision_caps: PrecisionCaps::ALL, // Same RKNPU2 silicon as RK3588
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

/// RK3588S Q4 matvec — same RKNPU2 silicon as RK3588 at a
/// different MMIO base.  Delegates to the same shared dispatcher.
impl Rk3588sNpu {
    pub fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_q4_matvec(self.core.map.base, &self.core.map.precision_caps, request)
    }

    /// INT8 (w8a8) LLM matvec — same RKNPU2 silicon as RK3588 at a
    /// different MMIO base.  Delegates to the shared dispatcher.
    pub fn run_llm_int8_matvec(
        &mut self,
        req: &mut LlmInt8MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int8_matvec(self.core.map.base, &self.core.map.precision_caps, req)
    }

    /// Stacked INT8 dispatch (2026-11-15) — shared dispatcher.
    pub fn run_llm_int8_stack(
        &mut self,
        req: &mut LlmInt8StackRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int8_stack(&self.core.map.precision_caps, req)
    }

    /// Batched (M>1) INT8 prefill-GEMM — same silicon via the shared
    /// batched dispatcher (2026-10-06).
    pub fn run_llm_int8_matvec_batched(
        &mut self,
        req: &mut LlmInt8MatVecBatchedRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int8_matvec_batched(self.core.map.base, &self.core.map.precision_caps, req)
    }

    /// INT4 (W4A8) LLM matvec — same RKNPU2 silicon as RK3588 at a
    /// different MMIO base.  Delegates to the shared dispatcher.
    pub fn run_llm_int4_matvec(
        &mut self,
        req: &mut LlmInt4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        rknpu_run_llm_int4_matvec(self.core.map.base, self.core.map.precision_caps, req)
    }

    /// Return the MMIO base address and precision capabilities for this device.
    /// Used by `npu_int8_selftest` to avoid making private fields public.
    pub(crate) fn rk3588_base_caps(&self) -> (usize, PrecisionCaps) {
        (self.core.map.base, self.core.map.precision_caps)
    }
}

impl NpuDevice for Rk3588sNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

pub struct HailoNpu {
    core: MmioNpuCore,
}

impl HailoNpu {
    // Hailo-8 / Hailo-8L NPU register offsets.
    // Source: Hailo HailoRT integration guide — PCIe BAR0 register layout.
    //
    // Hailo devices are typically PCIe endpoints; in embedded (M.2) form
    // factors the host maps BAR0 into physical address space.  The kernel
    // accesses them as standard MMIO.
    //
    // 0x0000 — HAILO_FW_ID:       firmware identification word
    // 0x0020 — HAILO_CTRL:        control register (write RUN bit to dispatch)
    // 0x0024 — HAILO_STATUS:      operational status
    // 0x0060 — HAILO_CONTEXT_PTR: pointer to compiled HEF (model) context
    // 0x0068 — HAILO_INPUT_PTR:   DMA base address of input tensor
    // 0x0070 — HAILO_INPUT_LEN:   input tensor byte length
    // 0x0078 — HAILO_OUTPUT_LEN:  output tensor byte length (written by FW)
    //
    // HAILO_STATUS bits:
    //   [0] FW_READY — firmware booted and accepting contexts
    //   [1] CONTEXT_ACTIVE — inference in progress
    //   [4] INFER_DONE — last inference completed
    //   [8] FW_ERROR — firmware-level error (requires reset)
    //
    // HAILO_CTRL bits:
    //   [0] RUN — submit the configured context for inference
    //   [1] ABORT — cancel the current inference (if CONTEXT_ACTIVE)
    // 0x0080 — HAILO_PRECISION: hybrid precision register
    //   Same 12-bit encoding as RKNN (input/weight/output × 4-bit dtype code).
    //   Hailo-8 supports INT4/INT8/INT16/FP16 natively (26 TOPS at INT8).
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::HAILO_NPU_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x0020,
            reg_status: 0x0024,
            reg_model_ptr: 0x0060,
            reg_input_ptr: 0x0068,
            reg_input_len: 0x0070,
            reg_output_len: 0x0078,
            reg_precision: 0x0080,
            expected_id: None,
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            precision_caps: PrecisionCaps::ALL, // INT4+INT8+INT16+FP16
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

impl NpuDevice for HailoNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

pub struct EthosUNpu {
    core: MmioNpuCore,
}

impl EthosUNpu {
    // ARM Ethos-U55 / U65 NPU register offsets.
    // Source: ARM Ethos-U55 Technical Reference Manual (DDI 0586) §3.3.
    //
    // 0x0000 — ID:       Product ID + architecture version
    // 0x0004 — STATUS:   core operational status
    // 0x0008 — CMD:      command register (write to trigger actions)
    // 0x0010 — BASEP0:   base address pointer 0 (command stream / model)
    // 0x0014 — BASEP1:   base address pointer 1 (input tensor region)
    // 0x0018 — BASEP2:   input region byte length
    // 0x001C — BASEP3:   output / result byte length
    //
    // STATUS register bits (§3.3.2):
    //   [0] STATUS_IDLE — core idle, ready for new command stream
    //   [1] STATUS_RUNNING — currently executing
    //   [4] STATUS_CMD_DONE — last command stream finished
    //   [8] STATUS_ERR — bus / configuration error
    //
    // CMD register bits (§3.3.3):
    //   [0] CMD_RUN — start execution of the command stream
    //   [1] CMD_STOP — abort current execution
    //
    // Ethos-U55 ID word: architecture (bits[31:28]) = 1 (Ethos-U),
    //   feature set depends on variant; we accept any non-zero value.
    // 0x0020 — ETHOSU_QCONFIG: quantisation configuration register
    //   [3:0]  input dtype, [7:4] weight dtype, [11:8] output dtype
    //   Ethos-U55 supports INT8/INT16; Ethos-U65 adds FP16.
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::ETHOSU_NPU_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x0008,
            reg_status: 0x0004,
            reg_model_ptr: 0x0010,
            reg_input_ptr: 0x0014,
            reg_input_len: 0x0018,
            reg_output_len: 0x001C,
            reg_precision: 0x0020,
            expected_id: None,
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            // Ethos-U55: INT8+INT16; Ethos-U65 adds FP16.
            // Enable all; unsupported combos fault at hardware level.
            precision_caps: PrecisionCaps(
                PrecisionCaps::INT8.0 | PrecisionCaps::INT16.0 | PrecisionCaps::FP16.0,
            ),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

impl NpuDevice for EthosUNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

pub struct NvidiaNpu {
    core: MmioNpuCore,
}

impl NvidiaNpu {
    // NVIDIA NVDLA (open-source Deep Learning Accelerator) register offsets.
    // Source: NVDLA Hardware Specification v1.0, §6 (register chapter).
    //
    // The NVDLA register space is partitioned into functional sub-units;
    // we use the CFGROM and GLB (global) blocks for probe and control,
    // and the MCIF (memory client interface) block for DMA pointers.
    //
    // 0x0000 — CFGROM_REVISION:  silicon revision ID (CFGROM block)
    // 0x5014 — GLB_S_INTR_STATUS: status / interrupt register (GLB block)
    // 0x5010 — GLB_S_INTR_MASK:  interrupt mask / launch control
    // 0x6000 — MCIF_CFG_WR_BADDR: model / weight DMA base address
    // 0x6008 — MCIF_CFG_RD_BADDR: input tensor DMA base address
    // 0x6010 — MCIF_CFG_RD_SIZE:  input tensor byte length
    // 0x6018 — MCIF_CFG_WR_SIZE:  output tensor byte length
    //
    // GLB_S_INTR_STATUS bits (§6.3.2):
    //   [0] SDP_DONE — single data processor pipeline complete
    //   [1] CDP_DONE — channel data processor pipeline complete
    //   [16] CACC_DONE — convolution accumulator finished → job done
    //   [20] GLB_FAULT — fatal configuration or bus error
    //   [31] GLB_IDLE — all sub-units idle, ready for new work
    //
    // GLB_S_INTR_MASK bit [0] set → enable SDP launch (used as start trigger).
    // 0x5018 — SDP_D_DATA_FORMAT: data precision register (SDP sub-unit)
    //   [3:0]  input precision, [7:4] weight precision, [11:8] output precision
    //   NVDLA supports INT8/INT16/FP16.
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::NVIDIA_NVDLA_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x5010,
            reg_status: 0x5014,
            reg_model_ptr: 0x6000,
            reg_input_ptr: 0x6008,
            reg_input_len: 0x6010,
            reg_output_len: 0x6018,
            reg_precision: 0x5018,
            expected_id: None,
            ctrl_start: 1 << 0,
            status_ready: 1u32 << 31,
            status_busy: 1 << 1,
            status_done: 1 << 16,
            status_fault: 1 << 20,
            precision_caps: PrecisionCaps(
                PrecisionCaps::INT8.0 | PrecisionCaps::INT16.0 | PrecisionCaps::FP16.0,
            ),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

impl NpuDevice for NvidiaNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

pub struct VendorFirmwareNpu {
    base: usize,
    queue: [Option<u32>; NPU_QUEUE_DEPTH],
    head: usize,
    len: usize,
}

impl VendorFirmwareNpu {
    // Mailbox register offsets (relative to VENDOR_FW_MAILBOX_BASE = 0x0D00_0000)
    const MAILBOX_STATUS: usize = 0x00; // bit0=ready, bit1=result_ready, bit2=fault
    const MAILBOX_CMD: usize = 0x04; // write command code here
    const MAILBOX_ARG0: usize = 0x08; // model_ptr (low 32-bit)
    const MAILBOX_ARG1: usize = 0x0C; // input_ptr (low 32-bit)
    const MAILBOX_ARG2: usize = 0x10; // input_len
    const MAILBOX_RESULT: usize = 0x14; // output length after completion
    const MAILBOX_JOB_ID: usize = 0x18; // job ID echoed back by firmware
    const MAILBOX_PRECISION: usize = 0x1C; // 12-bit precision config (same encoding)

    // Mailbox command codes
    const CMD_INFERENCE: u32 = 0x0001;
    const CMD_RESET: u32 = 0x0002;
    const CMD_IDENTIFY: u32 = 0x0003; // firmware responds with version in MAILBOX_RESULT

    // Status register bit masks
    const STATUS_READY: u32 = 1 << 0;
    const STATUS_RESULT_READY: u32 = 1 << 1;
    const STATUS_FAULT: u32 = 1 << 2;

    pub const fn new() -> Self {
        Self {
            base: memory::VENDOR_FW_MAILBOX_BASE,
            queue: [None; NPU_QUEUE_DEPTH],
            head: 0,
            len: 0,
        }
    }

    const CMD_LLM_Q4_MATVEC: u32 = 0x0101;

    fn reg32(&self, offset: usize) -> *mut u32 {
        (self.base + offset) as *mut u32
    }

    fn write_reg(&self, offset: usize, value: u32) {
        // Safety: `self.base` is the vendor firmware mailbox MMIO base; `offset` is
        // within the mailbox register map; single-threaded cooperative kernel prevents
        // concurrent access.
        unsafe {
            self.reg32(offset).write_volatile(value);
        }
    }

    fn read_reg(&self, offset: usize) -> u32 {
        // Safety: `self.base` is the vendor firmware mailbox MMIO base; `offset` is
        // within the mailbox register map; volatile prevents the read from being optimized away.
        unsafe { self.reg32(offset).read_volatile() }
    }

    fn enqueue(&mut self, job_id: u32) -> Result<(), ()> {
        if self.len >= NPU_QUEUE_DEPTH {
            NPU_QUEUE_DROP_COUNT.fetch_add(1, Ordering::AcqRel);
            return Err(());
        }
        let tail = (self.head + self.len) % NPU_QUEUE_DEPTH;
        self.queue[tail] = Some(job_id);
        self.len += 1;
        NPU_QUEUE_DEPTH_METRIC.store(self.len as u32, Ordering::Release);
        Ok(())
    }

    fn dequeue(&mut self) -> Option<u32> {
        if self.len == 0 {
            return None;
        }
        let value = self.queue[self.head].take();
        self.head = (self.head + 1) % NPU_QUEUE_DEPTH;
        self.len -= 1;
        NPU_QUEUE_DEPTH_METRIC.store(self.len as u32, Ordering::Release);
        value
    }

    fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        request.validate()?;

        // Build the descriptor up front (this also re-runs validate).  The
        // values inside the descriptor refer to the caller's input buffer,
        // so we still need its raw VA to compute the cache range below.
        let precision = LLM_Q4_FP16_PRECISION;
        let descriptor = request.descriptor()?;
        let input_ptr_usize = request.input_fp16.as_ptr() as usize;
        let output_ptr_usize = request.output_fp16.as_mut_ptr() as usize;
        let input_byte_len = request.cols.checked_mul(2).ok_or(())?;
        let output_byte_len = request.row_count.checked_mul(2).ok_or(())?;
        let input_pa = kernel_va_to_pa_u32(input_ptr_usize).ok_or(())?;
        if input_byte_len > u32::MAX as usize {
            return Err(());
        }

        // Claim the single mailbox.  If another caller already holds it the
        // caller will retry; we deliberately do NOT spin here so we stay
        // cooperative with the rest of the kernel.
        if MAILBOX_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(());
        }

        // From here on, every error path must release MAILBOX_BUSY.
        let status = self.read_reg(Self::MAILBOX_STATUS);
        if status & Self::STATUS_FAULT != 0 || status & Self::STATUS_READY == 0 {
            MAILBOX_BUSY.store(false, Ordering::Release);
            return Err(());
        }

        let job_id = alloc_job_id();

        // Park the descriptor in a static slot and obtain the firmware-
        // visible physical address.  This replaces the previous
        // stack-locally-addressed descriptor (UB once the function returned).
        let Ok((slot_idx, descriptor_pa)) = descriptor_slot_acquire(descriptor, job_id) else {
            MAILBOX_BUSY.store(false, Ordering::Release);
            return Err(());
        };

        if let Err(()) = self.enqueue(job_id) {
            descriptor_slot_release_by_index(slot_idx);
            MAILBOX_BUSY.store(false, Ordering::Release);
            return Err(());
        }

        // Push the input fp16 vector to the Point of Coherency so the device
        // sees the latest CPU stores.  SAFETY: 1:1 EL1 mapping; the buffer
        // outlives this function call (caller-provided slice).
        unsafe {
            cache_clean_range(input_ptr_usize, input_byte_len);
        }

        self.write_reg(Self::MAILBOX_ARG0, descriptor_pa);
        self.write_reg(Self::MAILBOX_ARG1, input_pa);
        self.write_reg(Self::MAILBOX_ARG2, input_byte_len as u32);
        self.write_reg(Self::MAILBOX_JOB_ID, job_id);
        self.write_reg(Self::MAILBOX_PRECISION, precision.to_hw_reg());
        self.write_reg(Self::MAILBOX_CMD, Self::CMD_LLM_Q4_MATVEC);

        NPU_INFLIGHT_JOB_ID.store(job_id, Ordering::Release);
        NPU_IRQ_PENDING.store(false, Ordering::Release);

        for _ in 0..256 {
            match self.poll_complete() {
                Ok(Some(_)) => {
                    // poll_complete already released the descriptor slot,
                    // MAILBOX_BUSY, and the in-flight tracking.  Invalidate
                    // the output buffer so the caller sees the
                    // firmware-written result.
                    // SAFETY: 1:1 EL1 mapping; caller-owned slice.
                    unsafe {
                        cache_invalidate_range(output_ptr_usize, output_byte_len);
                    }
                    return Ok(LlmOffloadMode::Hardware);
                }
                Ok(None) => {}
                Err(()) => {
                    descriptor_slot_release_by_index(slot_idx);
                    MAILBOX_BUSY.store(false, Ordering::Release);
                    return Err(());
                }
            }
        }

        // Timeout — drain the queue, release the slot, reset the firmware,
        // and unlock the mailbox.
        self.dequeue();
        descriptor_slot_release_by_index(slot_idx);
        NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
        self.write_reg(Self::MAILBOX_CMD, Self::CMD_RESET);
        MAILBOX_BUSY.store(false, Ordering::Release);
        Err(())
    }
}

impl NpuDevice for VendorFirmwareNpu {
    /// Probe by issuing `CMD_IDENTIFY` via the mailbox and inspecting the status.
    ///
    /// Protocol:
    ///   1. Check that the mailbox base address is accessible (safe read).
    ///   2. Write `CMD_IDENTIFY` to `MAILBOX_CMD`.
    ///   3. Poll `MAILBOX_STATUS`:
    ///      - bit2 (fault) set  → firmware present but in error state → Fault
    ///      - bit0 (ready) set AND bit1 (`result_ready`) set → firmware identified → Ready
    ///      - otherwise         → no firmware loaded → Unsupported
    fn probe(&mut self) -> NpuState {
        // Fast pre-filter: make sure the mailbox MMIO is actually mapped.
        if safe_mmio_read(self.base).is_none() {
            return NpuState::Unsupported;
        }

        // Issue the identify command.
        self.write_reg(Self::MAILBOX_CMD, Self::CMD_IDENTIFY);

        // Read the status register once (cooperative kernel, no spin-loop).
        let status = self.read_reg(Self::MAILBOX_STATUS);

        if status & Self::STATUS_FAULT != 0 {
            // Firmware is present but reported a fault.
            NpuState::Fault
        } else if status & Self::STATUS_READY != 0 && status & Self::STATUS_RESULT_READY != 0 {
            // Firmware acknowledged the identify command and is ready.
            NpuState::Ready
        } else {
            // Mailbox is mapped but firmware has not set the ready bit — no
            // firmware is loaded or the device is still initialising.
            NpuState::Unsupported
        }
    }

    /// Submit an inference request via the vendor mailbox.
    ///
    /// Writes the model pointer, input pointer, and input length into the
    /// argument registers, then issues `CMD_INFERENCE`.  The job ID is stored
    /// in the software queue so `poll_complete` can match it back.
    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        if request.model_id.is_empty() || request.input.is_empty() {
            return Err(());
        }

        let model_ptr = request.model_id.as_ptr() as usize;
        let input_ptr = request.input.as_ptr() as usize;
        let input_len = request.input.len();

        if model_ptr > u32::MAX as usize
            || input_ptr > u32::MAX as usize
            || input_len > u32::MAX as usize
        {
            return Err(());
        }

        // Single-mailbox lock: only one submit/run may have arguments in
        // flight at a time.  poll_complete clears this when the firmware
        // signals STATUS_RESULT_READY.
        if MAILBOX_BUSY
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(());
        }

        // Wait for the mailbox to be ready before submitting (single-read check;
        // not a spin-loop to remain cooperative).
        let status = self.read_reg(Self::MAILBOX_STATUS);
        if status & Self::STATUS_FAULT != 0 || status & Self::STATUS_READY == 0 {
            MAILBOX_BUSY.store(false, Ordering::Release);
            return Err(());
        }

        let job_id = alloc_job_id();
        if let Err(()) = self.enqueue(job_id) {
            MAILBOX_BUSY.store(false, Ordering::Release);
            return Err(());
        }

        // Write arguments then trigger execution.
        self.write_reg(Self::MAILBOX_ARG0, model_ptr as u32);
        self.write_reg(Self::MAILBOX_ARG1, input_ptr as u32);
        self.write_reg(Self::MAILBOX_ARG2, input_len as u32);
        self.write_reg(Self::MAILBOX_JOB_ID, job_id);
        self.write_reg(Self::MAILBOX_PRECISION, request.precision.to_hw_reg());
        self.write_reg(Self::MAILBOX_CMD, Self::CMD_INFERENCE);

        NPU_INFLIGHT_JOB_ID.store(job_id, Ordering::Release);
        NPU_IRQ_PENDING.store(false, Ordering::Release);
        Ok(())
    }

    /// Poll `MAILBOX_STATUS` for a completed result.
    ///
    /// Returns `Ok(Some(_))` when bit1 (`result_ready`) is set, reading the
    /// output length from `MAILBOX_RESULT` and the echoed job ID from
    /// `MAILBOX_JOB_ID`.  Returns `Err(())` on fault, `Ok(None)` when still busy.
    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        let status = self.read_reg(Self::MAILBOX_STATUS);

        if status & Self::STATUS_FAULT != 0 {
            // Firmware signalled a fault; clear in-flight tracking and
            // release the mailbox so the caller can retry.
            self.dequeue();
            NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
            MAILBOX_BUSY.store(false, Ordering::Release);
            return Err(());
        }

        // Only the STATUS_RESULT_READY bit is authoritative for "this job is
        // done".  A latched IRQ with the bit clear is a stale interrupt from
        // another backend (or a previous job's IRQ landing after the mailbox
        // was reset).  Drop the latch and report "still busy".
        let irq_latched = NPU_IRQ_PENDING.load(Ordering::Acquire);

        if status & Self::STATUS_RESULT_READY != 0 {
            // Firmware completed the job.  Use the echoed job ID from the
            // mailbox when available; fall back to the software queue head.
            let fw_job_id = self.read_reg(Self::MAILBOX_JOB_ID);
            let output_len = self.read_reg(Self::MAILBOX_RESULT) as usize;

            // Release the descriptor slot for the Q4 matvec path; idempotent
            // when the inference path didn't allocate one (regular submit).
            descriptor_slot_release_for_job(fw_job_id);

            // Drain the matching entry from the software queue.
            let job_id = self.dequeue().unwrap_or(fw_job_id);

            NPU_INFLIGHT_JOB_ID.store(0, Ordering::Release);
            NPU_IRQ_PENDING.store(false, Ordering::Release);
            MAILBOX_BUSY.store(false, Ordering::Release);

            // Issue CMD_RESET to clear the result_ready flag in the mailbox.
            self.write_reg(Self::MAILBOX_CMD, Self::CMD_RESET);

            Ok(Some(InferenceResponse {
                job_id: if job_id == 0 {
                    fw_job_id.max(1)
                } else {
                    job_id
                },
                output_len,
            }))
        } else {
            if irq_latched {
                // Stale IRQ from another backend / queued job — clear without
                // completing.
                NPU_IRQ_PENDING.store(false, Ordering::Release);
            }
            Ok(None)
        }
    }

    fn precision_caps(&self) -> PrecisionCaps {
        // Vendor firmware may support any precision; assume all until
        // firmware capability negotiation is implemented.
        PrecisionCaps::ALL
    }
}

// ---------------------------------------------------------------------------
// TI AM62x C7x+MMA (TIDL) NPU backend
// ---------------------------------------------------------------------------

pub struct TiTidlNpu {
    core: MmioNpuCore,
}

impl TiTidlNpu {
    // Texas Instruments AM62x / AM68x C7x DSP + MMA (Matrix Multiply Accelerator).
    // Source: TI AM62x Technical Reference Manual (SPRUJ40), §12.
    //
    // The MMA accelerator is part of the C7x DSP subsystem.  When TIDL
    // firmware is loaded on the C7x, the host communicates through the MMA
    // control register block exposed via MMIO.
    //
    // 0x0000 — MMA_PID:        peripheral identification (revision) register
    // 0x0010 — MMA_CTRL:       control register (write RUN bit to start)
    // 0x0014 — MMA_STATUS:     accelerator status
    // 0x0040 — MMA_NETWORK_PTR: base address of compiled TIDL network (model)
    // 0x0048 — MMA_INPUT_PTR:   base address of input tensor buffer
    // 0x0050 — MMA_INPUT_LEN:   input tensor byte length
    // 0x0058 — MMA_OUTPUT_LEN:  output tensor byte length (set by firmware)
    //
    // MMA_STATUS bits:
    //   [0] MMA_IDLE — accelerator idle, ready for new dispatch
    //   [1] MMA_BUSY — inference in progress
    //   [4] MMA_DONE — last inference completed successfully
    //   [8] MMA_ERR  — configuration or bus error
    //
    // MMA_CTRL bits:
    //   [0] MMA_RUN  — begin execution of the configured network
    //   [1] MMA_STOP — abort current execution
    //
    // MMA_PID expected value: 0x6B7A_0001 (TI IP revision encoding:
    //   upper 16 bits = IP identifier for C7x+MMA, lower 16 = rev 1).
    // 0x0060 — MMA_PRECISION:   inference precision configuration
    //   [3:0] input, [7:4] weight, [11:8] output  (same encoding)
    //   TI C7x+MMA supports INT8 and INT16 natively.
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::TI_TIDL_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x0010,
            reg_status: 0x0014,
            reg_model_ptr: 0x0040,
            reg_input_ptr: 0x0048,
            reg_input_len: 0x0050,
            reg_output_len: 0x0058,
            reg_precision: 0x0060,
            expected_id: Some(0x6B7A_0001),
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            precision_caps: PrecisionCaps(PrecisionCaps::INT8.0 | PrecisionCaps::INT16.0),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

impl NpuDevice for TiTidlNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

// ---------------------------------------------------------------------------
// Intel NPU (AI Boost — Meteor Lake / Lunar Lake / Arrow Lake)
// ---------------------------------------------------------------------------

pub struct IntelNpu {
    core: MmioNpuCore,
}

impl IntelNpu {
    // Intel NPU 3720 (Meteor Lake) / 4000 (Lunar Lake) — VPU register layout
    // exposed via PCIe BAR0.  Intel does not publish a public TRM for the
    // VPU; the register map below was reverse-derived from public sources
    // that document the same silicon (`ivpu_hw_37xx_reg.h`,
    // `ivpu_hw_40xx_reg.h`).  The implementation is NexusAI's own driver
    // on top of the kernel's `MmioNpuCore` abstraction.
    //
    // The VPU presents a host-interface (HIF) doorbell + IPC mailbox model.
    // We map the most common subset onto the MmioNpuCore submit/poll path:
    //
    // 0x0000 — TIM_GEN_CONFIG / VPU_HW_HOST_SS_ID:  host-readable ID word.
    //          Intel encodes silicon revision in the upper 16 bits; we accept
    //          any non-zero value (probe sentinel).
    // 0x0040 — HOST_SS_AON_PWR_ISLAND_STATUS0:  ready when power island is up.
    //          We re-purpose this as STATUS_READY/BUSY/DONE for the generic path.
    // 0x0100 — HOST_SS_NOC_QREQN:  control register (write START bit to
    //          schedule the job-descriptor on the VPU command queue).
    // 0x0200 — HIF_JOBQ_DESC_BAR:   job-descriptor DMA base address.
    // 0x0208 — HIF_JOBQ_INPUT_BAR:  input tensor DMA base address.
    // 0x0210 — HIF_JOBQ_INPUT_LEN:  input tensor byte length.
    // 0x0218 — HIF_JOBQ_OUTPUT_LEN: output tensor byte length (written by FW).
    // 0x0220 — HIF_JOBQ_PRECISION:  same 12-bit encoding as RKNN/Hailo.
    //          Intel VPU 3720 supports INT8/INT16/FP16; VPU 4000 adds BF16
    //          and INT4 weight-only quantization.
    //
    // STATUS bits (HOST_SS_AON_PWR_ISLAND_STATUS0):
    //   [0] PWR_ISLAND_READY — VPU island powered + clock stable → READY
    //   [1] JOB_ACTIVE       — command queue currently executing
    //   [4] JOB_DONE         — last job retired (HIF irq raised)
    //   [8] FW_FAULT         — firmware reported an unrecoverable error
    pub fn new() -> Self {
        // Prefer a runtime-resolved BAR0 from the PCIe enumerator; fall back
        // to the AArch64 placeholder constant when discovery has not run
        // (e.g. under the hvf-runtime feature where PCIe ECAM is unsafe).
        let resolved = RESOLVED_INTEL_NPU_BAR.load(Ordering::Acquire);
        let base = if resolved != 0 {
            resolved
        } else {
            memory::INTEL_NPU_MMIO_BASE
        };
        let map = MmioRegisterMap {
            base,
            reg_id: 0x0000,
            reg_control: 0x0100,
            reg_status: 0x0040,
            reg_model_ptr: 0x0200,
            reg_input_ptr: 0x0208,
            reg_input_len: 0x0210,
            reg_output_len: 0x0218,
            reg_precision: 0x0220,
            expected_id: None,
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            // VPU 3720: INT8/INT16/FP16.  VPU 4000 additionally supports
            // INT4 weights and BF16 activations — INT4 is enabled here so
            // Lunar Lake hosts can dispatch Q4 matvecs.  Hosts that lack
            // hardware support will surface a fault via STATUS_ERR, which
            // the MmioNpuCore poll path already handles.
            precision_caps: PrecisionCaps(
                PrecisionCaps::INT4.0
                    | PrecisionCaps::INT8.0
                    | PrecisionCaps::INT16.0
                    | PrecisionCaps::FP16.0,
            ),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

impl IntelNpu {
    /// Per-tile Q4 matvec dispatch over the Intel VPU's job-descriptor
    /// command queue.  Builds an `LlmQ4MatVecDescriptor`, programs the
    /// `HIF_JOBQ_DESC_BAR` / `INPUT_BAR` / `INPUT_LEN` / PRECISION registers,
    /// triggers `HOST_SS_NOC_QREQN`, and waits for `JOB_DONE`.
    ///
    /// Returns `Err` on FAULT / timeout / unsupported geometry so the
    /// caller falls back to CPU SDOT.  Activation requires a Q4 matvec
    /// kernel preloaded into the VPU's local SRAM — without it the VPU
    /// raises `FW_FAULT` on first poll (vendor toolchain produces the
    /// kernel binary; not part of the kernel image).
    pub fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        self.core.run_q4_matvec(request)
    }
}

impl NpuDevice for IntelNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

// ---------------------------------------------------------------------------
// AMD XDNA NPU (Ryzen AI — Phoenix / Hawk Point / Strix Point)
// ---------------------------------------------------------------------------

pub struct AmdXdnaNpu {
    core: MmioNpuCore,
}

impl AmdXdnaNpu {
    // AMD XDNA (AI Engine ML) — built around the AIE-ML array first shipped
    // in Phoenix (16 TOPS), refreshed in Hawk Point (16 TOPS, same silicon
    // with a higher boost clock), and uplifted to AIE-ML v2 in Strix Point
    // (50 TOPS).  AMD does not publish a public TRM for the XDNA array; the
    // register map below was reverse-derived from public sources that
    // document the same silicon (`amdxdna_pci_drv.h`, `aie2_pci.c`).  The
    // implementation is NexusAI's own driver on top of `MmioNpuCore`.
    //
    // XDNA exposes a "PSP" (Platform Security Processor) mailbox + a per-tile
    // command queue.  We map the host-visible mailbox to the generic submit
    // path; whole-XCLBIN dispatch goes through the same registers.
    //
    // 0x0000 — XDNA_REG_ID:           silicon identification word.  Phoenix
    //          reports 0x0001_4AE0; Strix reports 0x0002_4AE0.  We accept
    //          any non-zero value here so Hawk Point variants probe cleanly.
    // 0x0010 — XDNA_REG_MBOX_CTRL:    mailbox control (write CMD_SUBMIT bit).
    // 0x0014 — XDNA_REG_MBOX_STATUS:  mailbox status (READY/BUSY/DONE/ERR).
    // 0x0040 — XDNA_REG_CMD_DESC:     command-descriptor DMA address.
    // 0x0048 — XDNA_REG_INPUT_BAR:    input tensor DMA address.
    // 0x0050 — XDNA_REG_INPUT_LEN:    input tensor byte length.
    // 0x0058 — XDNA_REG_OUTPUT_LEN:   output tensor byte length.
    // 0x0060 — XDNA_REG_PRECISION:    12-bit input/weight/output dtype.
    //          XDNA AIE-ML supports INT8/INT16/BF16; AIE-ML v2 (Strix) adds
    //          INT4 weight-only and FP16.
    //
    // XDNA_REG_MBOX_STATUS bits:
    //   [0] MBOX_READY — mailbox owned by host, ready for next CMD_SUBMIT.
    //   [1] MBOX_BUSY  — firmware processing the previous descriptor.
    //   [4] MBOX_DONE  — last descriptor completed; result available.
    //   [8] MBOX_ERR   — firmware reported a fault; requires reset via
    //                    PSP mailbox (out of scope for the generic core).
    pub fn new() -> Self {
        // PCIe-discovered BAR0 takes priority; fall back to the AArch64
        // placeholder constant when no PCIe match has been resolved.
        let resolved = RESOLVED_AMD_XDNA_BAR.load(Ordering::Acquire);
        let base = if resolved != 0 {
            resolved
        } else {
            memory::AMD_XDNA_NPU_MMIO_BASE
        };
        let map = MmioRegisterMap {
            base,
            reg_id: 0x0000,
            reg_control: 0x0010,
            reg_status: 0x0014,
            reg_model_ptr: 0x0040,
            reg_input_ptr: 0x0048,
            reg_input_len: 0x0050,
            reg_output_len: 0x0058,
            reg_precision: 0x0060,
            expected_id: None,
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            // INT4 included so Strix-class silicon can accept Q4 weights.
            // Phoenix/Hawk Point report STATUS_ERR on INT4 dispatch which
            // the generic poll path handles as a fault and surfaces to the
            // caller (then CPU SDOT fallback runs).
            precision_caps: PrecisionCaps(
                PrecisionCaps::INT4.0
                    | PrecisionCaps::INT8.0
                    | PrecisionCaps::INT16.0
                    | PrecisionCaps::FP16.0,
            ),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }
}

impl AmdXdnaNpu {
    /// Per-tile Q4 matvec dispatch over the XDNA mailbox protocol.
    /// Builds an `LlmQ4MatVecDescriptor`, programs `CMD_DESC` / `INPUT_BAR` /
    /// `INPUT_LEN` / PRECISION, asserts `MBOX_CTRL.CMD_SUBMIT`, and waits
    /// for `MBOX_DONE`.
    ///
    /// Activation requires an AIE-ML kernel preloaded into the per-tile
    /// instruction memory.  Without it `MBOX_ERR` is set on first poll and
    /// the caller falls back to CPU SDOT.  AMD's vendor toolchain emits
    /// the kernel as part of an XCLBIN — loading that into the array is
    /// the separate firmware-load step.
    pub fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        self.core.run_q4_matvec(request)
    }
}

impl NpuDevice for AmdXdnaNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

// ---------------------------------------------------------------------------
// Open-source NPU — Versatile Tensor Accelerator (VTA from Apache TVM)
// ---------------------------------------------------------------------------

/// Host-staged VTA UOP kernel location, in 8-byte DRAM words. `None` = no
/// staging support plumbed yet; `OpenVtaNpu::run_llm_q4_matvec` fails closed
/// on it rather than pointing the VTA fetch engine at DRAM word 0 (PA 0x0,
/// inside the TF-A BL31 carve-out) as the old bring-up stub did. When a real
/// host-staged UOP buffer lands, return `Some(word)` here — the call site
/// range-checks the PA against `kernel::memory::DMA_FLOOR_PA` before use.
fn staged_uop_dram_word() -> Option<u32> {
    None
}

pub struct OpenVtaNpu {
    core: MmioNpuCore,
}

impl OpenVtaNpu {
    // Versatile Tensor Accelerator (VTA) — open-source NPU IP from the Apache
    // TVM project.  Fully open RTL + ISA; commonly instantiated on Xilinx
    // PYNQ-Z2 / Ultra96-V2 FPGAs but the same register interface is reused by
    // a handful of open silicon experiments (e.g. ETH Zurich's PULP-NN drop-in
    // and the open-source CHIPS Alliance tensor cores).  Reference: the
    // upstream RTL + Python control bindings published with the open VTA
    // hardware design — `vta/hardware/xilinx/scripts/zynq_register.tcl` and
    // `vta/python/vta/environment.py` (VTA_FETCH_HANDLE control regs).
    //
    // Register layout (offsets from the VTA AXI-Lite control block):
    //
    // 0x0000 — VTA_FETCH_ID:        IP identification word.  Open RTL emits
    //          0x76746130 ("vta0" in ASCII LE) at this offset.
    // 0x0004 — VTA_FETCH_CTRL:      control register.  Bit[0] = AP_START
    //          (assert to begin executing the instruction buffer).
    // 0x0008 — VTA_FETCH_STATUS:    status register.  Bit[0] = AP_IDLE,
    //          Bit[1] = AP_BUSY, Bit[2] = AP_DONE; we remap to the generic
    //          READY/BUSY/DONE layout (DONE at bit 4 via FETCH_DONE_LATCH at
    //          offset 0x000C).  See VTA `xpr` register block.
    // 0x0010 — VTA_FETCH_INSN_BAR:  base address of the instruction stream
    //          (compiled VTA micro-ops — load/gemm/alu/store).
    // 0x0018 — VTA_FETCH_INPUT_BAR: base address of the input tensor.
    // 0x0020 — VTA_FETCH_INPUT_LEN: input tensor byte length.
    // 0x0028 — VTA_FETCH_OUTPUT_LEN: output tensor byte length written back
    //          by the VTA runtime after AP_DONE.
    // 0x0030 — VTA_FETCH_PRECISION: input/weight/accumulator widths.  VTA's
    //          default config is INT8 weights + INT8 inputs + INT32 accum;
    //          parameterised builds also support INT4 / INT16.
    //
    // VTA_FETCH_STATUS bits in this driver (after AP→generic remap):
    //   [0] STATUS_READY — AP_IDLE: VTA idle, accepting new instr. stream.
    //   [1] STATUS_BUSY  — AP_BUSY: executing the current instr. stream.
    //   [4] STATUS_DONE  — AP_DONE latched after instruction stream retires.
    //   [8] STATUS_FAULT — bus error or instruction-stream protocol fault
    //                       (open-RTL extension, not in stock VTA).
    pub fn new() -> Self {
        let map = MmioRegisterMap {
            base: memory::OPEN_VTA_NPU_MMIO_BASE,
            reg_id: 0x0000,
            reg_control: 0x0004,
            reg_status: 0x0008,
            reg_model_ptr: 0x0010,
            reg_input_ptr: 0x0018,
            reg_input_len: 0x0020,
            reg_output_len: 0x0028,
            reg_precision: 0x0030,
            // Stock VTA emits "vta0" little-endian at the ID offset.  Builds
            // with a customised IDENT generic will fail this check; operators
            // can fork the driver if they re-brand the IP.
            expected_id: Some(0x7674_6130),
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            // Stock VTA: INT8.  Parameterised builds add INT4 / INT16 — we
            // advertise the superset; unsupported widths fault at hardware
            // level which the core poll path surfaces as Err to the caller.
            precision_caps: PrecisionCaps(
                PrecisionCaps::INT4.0 | PrecisionCaps::INT8.0 | PrecisionCaps::INT16.0,
            ),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }

    /// Per-tile Q4 matvec dispatch on VTA.  Builds a 6-instruction
    /// program (LOAD uop / LOAD weights / LOAD input / GEMM / STORE /
    /// FINISH) in the static DMA-coherent insn buffer, programs
    /// `VTA_FETCH_INSN_BAR` with its PA, triggers `AP_START`, and waits
    /// for `AP_DONE` via the generic `MmioNpuCore` poll.
    ///
    /// **Activation gate.**  Unlike Intel/AMD/Coral (which need a
    /// vendor-firmware microcode pre-loaded), VTA's instruction stream
    /// is generated in-kernel by the encoder.  The remaining external
    /// dependency is the UOP kernel staged at `uop_dram` — a tiny
    /// per-element accumulator program that the host stages once into
    /// DMA memory and reuses across all matvecs.  Without it the GEMM
    /// instruction faults; without VTA SRAM capacity for the geometry
    /// we return Err immediately (most LLM matvecs exceed VTA's 32
    /// KiB INP / 64 KiB WGT default).
    ///
    /// For real LLM workloads VTA's per-tile SRAM is typically too
    /// small to hold a full matvec — production deployments tile in
    /// userspace and submit each tile separately.  This single-tile
    /// path is correct for small matvecs (decoder LM head fragments
    /// after layer-wise projection, ≤ 16×16 blocks) and serves as the
    /// reference dispatch protocol.
    pub fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        request.validate()?;

        let rows = request.row_count;
        let cols = request.cols;

        // Geometry gate: only proceed when the full matvec fits in VTA
        // SRAM at the standard PYNQ config.  Larger geometries fall
        // back to CPU SDOT — VTA tiling is a userspace concern in the
        // upstream stack and out of scope here.
        if !crate::drivers::vta_insn::geometry_fits_in_sram(rows, cols) {
            return Err(());
        }

        // Source DRAM offsets — derived from caller's slice pointers.
        let weight_ptr = request.input_fp16.as_ptr() as usize; // placeholder
        let input_ptr = request.input_fp16.as_ptr() as usize;
        let output_ptr = request.output_fp16.as_mut_ptr() as usize;
        let weight_pa = kernel_va_to_pa_u32(weight_ptr).ok_or(())?;
        let input_pa = kernel_va_to_pa_u32(input_ptr).ok_or(())?;
        let output_pa = kernel_va_to_pa_u32(output_ptr).ok_or(())?;
        // VTA addresses DMA buffers in 8-byte words; reject pointers
        // that aren't 8-byte aligned (rare on AArch64 but possible
        // when caller passes a non-aligned slice).
        if weight_pa & 0x7 != 0 || input_pa & 0x7 != 0 || output_pa & 0x7 != 0 {
            return Err(());
        }
        let weight_dram = weight_pa / 8;
        let input_dram = input_pa / 8;
        let output_dram = output_pa / 8;
        // UOP kernel staging is not wired in this tree. The bring-up stub
        // pointed the VTA fetch engine at DRAM word 0 (PA 0x0) — inside the
        // TF-A BL31 secure carve-out (0x0..0x110000) — and relied on the
        // GEMM instruction faulting. DMA masters bypass the CPU MMU, so that
        // "expected fault" is a real hardware access into the carve-out
        // (the 2026-10-09 PSCI-abort incident class), not a safe no-op.
        // Fail closed instead: refuse to submit until a real host-staged
        // UOP buffer is plumbed through, and range-check any future staged
        // PA against the DMA floor before encoding it.
        let uop_dram: u32 = match staged_uop_dram_word() {
            Some(word) => {
                crate::kernel::memory::dma_pa_assert(u64::from(word) * 8);
                word
            }
            None => return Err(()),
        };

        // Encode the instruction stream into the static DMA buffer.
        let mut program = [crate::drivers::vta_insn::VtaInsn::default();
            crate::drivers::vta_insn::Q4_MATVEC_INSN_MAX];
        let n = crate::drivers::vta_insn::build_q4_matvec_program(
            rows,
            cols,
            uop_dram,
            weight_dram,
            input_dram,
            output_dram,
            &mut program,
        )
        .ok_or(())?;

        // Spill the program into the static DMA-coherent buffer so the
        // device sees a stable PA.  Use the same descriptor-slot pool
        // that the Intel/AMD/Coral path uses — slot acquire returns a
        // PA and reserves the slot until poll retires the job.
        let job_id = alloc_job_id();
        let (slot_idx, prog_pa) = vta_insn_buffer_acquire(&program[..n], job_id)?;

        // Drive the standard MmioNpuCore submit/poll path with the
        // insn-buffer PA as model_ptr (= VTA_FETCH_INSN_BAR).
        let status = self.core.read_reg(self.core.map.reg_status);
        if status & self.core.map.status_fault != 0 || status & self.core.map.status_ready == 0 {
            vta_insn_buffer_release(slot_idx);
            return Err(());
        }

        self.core.write_reg(self.core.map.reg_model_ptr, prog_pa);
        self.core.write_reg(self.core.map.reg_input_ptr, input_pa);
        self.core
            .write_reg(self.core.map.reg_input_len, (cols * 2) as u32);
        self.core
            .write_reg(self.core.map.reg_control, self.core.map.ctrl_start);

        for _ in 0..256 {
            let s = self.core.read_reg(self.core.map.reg_status);
            if s & self.core.map.status_fault != 0 {
                vta_insn_buffer_release(slot_idx);
                return Err(());
            }
            if s & self.core.map.status_done != 0 {
                vta_insn_buffer_release(slot_idx);
                let _ = job_id;
                return Ok(LlmOffloadMode::Hardware);
            }
            crate::arch::aarch64::wait_for_event();
        }

        vta_insn_buffer_release(slot_idx);
        Err(())
    }
}

impl NpuDevice for OpenVtaNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

// ---------------------------------------------------------------------------
// Google Coral Edge TPU (Apex M.2 / mini-PCIe accelerator)
// ---------------------------------------------------------------------------

pub struct CoralEdgeTpuNpu {
    core: MmioNpuCore,
}

impl CoralEdgeTpuNpu {
    // Apex Edge TPU ASIC — Google's first-generation Edge TPU silicon,
    // 4 TOPS at INT8 (peak), 2 W typical, designed for sustained
    // edge inference on TFLite int8 quantized models.  Reference: Google
    // does not publish a TRM; the register map below was reverse-derived
    // from the open-source `google-coral/libedgetpu` userspace driver
    // (apex_register_helper.h) which is the only public documentation
    // of the APEX register layout.  Implementation is NexusAI's own
    // driver on top of `MmioNpuCore`.
    //
    // PCIe BAR0 register layout (4 KiB control region):
    //
    // 0x0000 — APEX_OMC0:        device identification word.  Apex stamps
    //          this register with 0x0089_1AC1 (device ID 0x089A << 16 |
    //          vendor 0x1AC1 truncated).  We accept any non-zero value
    //          here so future revisions probe cleanly.
    // 0x0014 — APEX_SCALAR_CORE_CSR_RUN_CTRL: control register; bit[0] =
    //          SCALAR_CORE_RUN (asserting kicks off the loaded
    //          instruction stream on the scalar core).
    // 0x001C — APEX_SCALAR_CORE_CSR_RUN_STATUS: status register;
    //          bit[0] = IDLE, bit[1] = BUSY, bit[4] = DONE, bit[8] =
    //          ERROR.  Same layout the generic poll path expects.
    // 0x0040 — APEX_INSTRUCTION_QUEUE_BASE: physical address of the
    //          compiled Edge TPU instruction stream (the firmware
    //          microcode emitted by `edgetpu_compiler`).  Pre-loaded
    //          model parameters are referenced from inside the
    //          instruction stream — Edge TPU does not expose a
    //          separate weights pointer at this register level.
    // 0x0048 — APEX_INPUT_BUFFER_BASE: input activations DMA base.
    // 0x0050 — APEX_INPUT_BUFFER_SIZE: input byte length.
    // 0x0058 — APEX_OUTPUT_BUFFER_SIZE: output byte length (written
    //          back by the device on retirement).
    // 0x0060 — APEX_DATA_TYPE: 12-bit precision register
    //          [3:0] input, [7:4] weight, [11:8] output.  Edge TPU
    //          natively supports INT8 only; INT16 and FP16 are
    //          rejected with STATUS_ERROR.
    //
    // STATUS_RUN bits:
    //   [0] SCALAR_CORE_IDLE — accelerator idle, accepting new IQ_BASE
    //   [1] SCALAR_CORE_BUSY — executing the queued instruction stream
    //   [4] SCALAR_CORE_DONE — last instruction retired
    //   [8] SCALAR_CORE_ERROR — bus / decoder / type-mismatch fault
    pub fn new() -> Self {
        // PCIe-discovered BAR0 takes priority; fall back to the placeholder.
        let resolved = RESOLVED_CORAL_BAR.load(Ordering::Acquire);
        let base = if resolved != 0 {
            resolved
        } else {
            memory::CORAL_EDGE_TPU_MMIO_BASE
        };
        let map = MmioRegisterMap {
            base,
            reg_id: 0x0000,
            reg_control: 0x0014,
            reg_status: 0x001C,
            reg_model_ptr: 0x0040,
            reg_input_ptr: 0x0048,
            reg_input_len: 0x0050,
            reg_output_len: 0x0058,
            reg_precision: 0x0060,
            expected_id: None,
            ctrl_start: 1 << 0,
            status_ready: 1 << 0,
            status_busy: 1 << 1,
            status_done: 1 << 4,
            status_fault: 1 << 8,
            // Edge TPU: INT8 only at the silicon level.  Other widths
            // raise SCALAR_CORE_ERROR which the generic core surfaces
            // as a fault — caller falls back to CPU SDOT.
            precision_caps: PrecisionCaps(PrecisionCaps::INT8.0),
        };
        Self {
            core: MmioNpuCore::new(map),
        }
    }

    /// Per-tile Q4 matvec dispatch on the Edge TPU APEX.  Builds a Q4
    /// matvec descriptor, parks it at `APEX_INSTRUCTION_QUEUE_BASE`, and
    /// triggers `SCALAR_CORE_RUN`.  Returns `Err` immediately if no Q4
    /// kernel is preloaded into the instruction stream (Edge TPU
    /// rejects unrecognized opcodes via `SCALAR_CORE_ERROR`).
    ///
    /// Activation gate: needs a Q4 matvec kernel compiled by Google's
    /// `edgetpu_compiler` and loaded into the Edge TPU before this call.
    /// Without it the device raises `SCALAR_CORE_ERROR` and CPU SDOT
    /// fallback runs — same contract as Intel/AMD.
    pub fn run_llm_q4_matvec(
        &mut self,
        request: &mut LlmQ4MatVecRequest<'_>,
    ) -> Result<LlmOffloadMode, ()> {
        self.core.run_q4_matvec(request)
    }
}

impl NpuDevice for CoralEdgeTpuNpu {
    fn probe(&mut self) -> NpuState {
        self.core.probe()
    }

    fn submit(&mut self, request: InferenceRequest<'_>) -> Result<(), ()> {
        self.core.submit(request)
    }

    fn poll_complete(&mut self) -> Result<Option<InferenceResponse>, ()> {
        self.core.poll_complete()
    }

    fn precision_caps(&self) -> PrecisionCaps {
        self.core.map.precision_caps
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// w8a8 symmetric INT8 quant / dequant helpers
// ─────────────────────────────────────────────────────────────────────────────
pub mod int8_quant {
    // mirror of test quantize_symmetric_int8 — keep in sync
    /// Symmetric per-tensor int8 quantisation. Writes `q_out[i]` and returns
    /// `scale` such that dequant(x) ≈ `q_out`[i] * scale. scale = max|x| / 127
    /// (all-zero input → scale 1.0). `q_out.len()` must be >= `xs.len()`.
    pub fn quantize_symmetric_int8(xs: &[f32], q_out: &mut [i8]) -> f32 {
        let scale = symmetric_int8_scale(max_abs_f32(xs));
        quantize_int8_with_inv(xs, q_out, 1.0 / scale);
        scale
    }

    /// Scale for a max-abs: the single place the `max / 127` rule lives.
    #[inline]
    pub fn symmetric_int8_scale(max_abs: f32) -> f32 {
        if max_abs > 0.0 {
            max_abs / 127.0
        } else {
            1.0
        }
    }

    /// Step 2 of `quantize_symmetric_int8` alone: quantize with a given
    /// `inv = 1 / scale`.  Split out 2026-11-18 so the engine can run the
    /// two steps as pool jobs over tiles (`llm_engine` `pack_input_pooled`):
    /// element-wise, so any tiling whose tile starts are multiples of 16
    /// writes the same bytes as one call over the whole slice.
    pub fn quantize_int8_with_inv(xs: &[f32], q_out: &mut [i8], inv: f32) {
        // Scalar reference — the exact contract the NEON path must reproduce
        // bit-for-bit (round-half-away-from-zero via `(v±0.5) as i32`, clamp
        // ±127).  Kept as the tail/fallback and as the spec.
        // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
        #[allow(clippy::inline_always)]
        #[inline(always)]
        fn quant_one(x: f32, inv: f32) -> i8 {
            let v = x * inv;
            let rounded = if v >= 0.0 {
                (v + 0.5) as i32
            } else {
                (v - 0.5) as i32
            };
            if rounded > 127 {
                127
            } else if rounded < -127 {
                -127
            } else {
                rounded as i8
            }
        }

        quantize_int8_body(xs, q_out, inv, quant_one);
    }

    /// Step 1 of `quantize_symmetric_int8` alone: max|x|.  The maximum of
    /// per-tile maxima equals the maximum over the whole slice.
    pub fn max_abs_f32(xs: &[f32]) -> f32 {
        // 1. max|x| over all inputs.
        let mut max_abs = 0.0f32;
        #[cfg(target_arch = "aarch64")]
        // Safety: register-only NEON over xs; vld1q loads stay within n/4*4 <= xs.len().
        unsafe {
            use core::arch::aarch64::{vabsq_f32, vdupq_n_f32, vld1q_f32, vmaxq_f32, vmaxvq_f32};
            let n = xs.len();
            let simd = n / 4 * 4;
            if simd >= 4 {
                let mut acc = vdupq_n_f32(0.0);
                let mut i = 0usize;
                while i < simd {
                    acc = vmaxq_f32(acc, vabsq_f32(vld1q_f32(xs.as_ptr().add(i))));
                    i += 4;
                }
                max_abs = vmaxvq_f32(acc);
            }
            for &x in &xs[simd..] {
                let a = if x < 0.0 { -x } else { x };
                if a > max_abs {
                    max_abs = a;
                }
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        for &x in xs {
            let a = if x < 0.0 { -x } else { x };
            if a > max_abs {
                max_abs = a;
            }
        }

        max_abs
    }

    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn quantize_int8_body(xs: &[f32], q_out: &mut [i8], inv: f32, quant_one: fn(f32, f32) -> i8) {
        // 2. Quantize.  BIT-EXACT with `quant_one`: same `x*inv` multiply, and
        // copysign(0.5)+truncate-toward-zero (`vcvtq_s32_f32` = FCVTZS) matches
        // `(v±0.5) as i32`.  Clamp ±127 before the i8 store.  Gate on
        // `npu int8-selftest` — a rounding-mode drift would shift int8 codes and
        // change NPU output.
        let n = q_out.len().min(xs.len());
        #[cfg(target_arch = "aarch64")]
        // Safety: register-only NEON quantization; loads/stores stay within the n-bounded slices (n = min above).
        unsafe {
            // One 4-wide quant step; the arithmetic is IDENTICAL to the old
            // per-lane loop (multiply, copysign-add, FCVTZS, clamp).
            // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
            #[allow(clippy::inline_always)]
            #[inline(always)]
            unsafe fn quant4(
                p: *const f32,
                inv_v: float32x4_t,
                half: float32x4_t,
                sign: uint32x4_t,
                hi: int32x4_t,
                lo: int32x4_t,
            ) -> int32x4_t {
                // Safety: p names 4 readable f32 lanes — the caller strides by 4 within n.
                unsafe {
                    let v = vmulq_f32(vld1q_f32(p), inv_v);
                    // copysign(0.5, v): sign bit of v, magnitude of 0.5.
                    let sh = vreinterpretq_f32_u32(vorrq_u32(
                        vandq_u32(vreinterpretq_u32_f32(v), sign),
                        vreinterpretq_u32_f32(half),
                    ));
                    let iv = vcvtq_s32_f32(vaddq_f32(v, sh));
                    vmaxq_s32(vminq_s32(iv, hi), lo)
                }
            }

            use core::arch::aarch64::{
                float32x4_t, int32x4_t, uint32x4_t, vaddq_f32, vandq_u32, vcvtq_s32_f32,
                vdupq_n_f32, vdupq_n_s32, vdupq_n_u32, vgetq_lane_s32, vld1q_f32, vmaxq_s32,
                vminq_s32, vmulq_f32, vorrq_u32, vqmovn_high_s16, vqmovn_high_s32, vqmovn_s16,
                vqmovn_s32, vreinterpretq_f32_u32, vreinterpretq_u32_f32, vst1q_s8,
            };
            let inv_v = vdupq_n_f32(inv);
            let half = vdupq_n_f32(0.5);
            let sign = vdupq_n_u32(0x8000_0000);
            let hi = vdupq_n_s32(127);
            let lo = vdupq_n_s32(-127);
            // 16-wide main loop with a SINGLE 16-byte store per iteration
            // (2026-10-06): the old loop extracted each s32 lane and stored
            // four scalar bytes per vector (~4× the store µops, and the lane
            // extracts serialised the FP pipe — PHASE_QUANT measured
            // 2.4 ms/token on the 5B).  The clamp to ±127 happens BEFORE the
            // saturating narrows, so `vqmovn*` never saturates and the bytes
            // are bit-identical to the lane-store path.
            let simd16 = n / 16 * 16;
            let mut i = 0usize;
            while i < simd16 {
                let q0 = quant4(xs.as_ptr().add(i), inv_v, half, sign, hi, lo);
                let q1 = quant4(xs.as_ptr().add(i + 4), inv_v, half, sign, hi, lo);
                let q2 = quant4(xs.as_ptr().add(i + 8), inv_v, half, sign, hi, lo);
                let q3 = quant4(xs.as_ptr().add(i + 12), inv_v, half, sign, hi, lo);
                let s16a = vqmovn_high_s32(vqmovn_s32(q0), q1);
                let s16b = vqmovn_high_s32(vqmovn_s32(q2), q3);
                let s8 = vqmovn_high_s16(vqmovn_s16(s16a), s16b);
                vst1q_s8(q_out.as_mut_ptr().add(i), s8);
                i += 16;
            }
            let simd = n / 4 * 4;
            while i < simd {
                let iv = quant4(xs.as_ptr().add(i), inv_v, half, sign, hi, lo);
                *q_out.get_unchecked_mut(i) = vgetq_lane_s32(iv, 0) as i8;
                *q_out.get_unchecked_mut(i + 1) = vgetq_lane_s32(iv, 1) as i8;
                *q_out.get_unchecked_mut(i + 2) = vgetq_lane_s32(iv, 2) as i8;
                *q_out.get_unchecked_mut(i + 3) = vgetq_lane_s32(iv, 3) as i8;
                i += 4;
            }
            for j in simd..n {
                *q_out.get_unchecked_mut(j) = quant_one(*xs.get_unchecked(j), inv);
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        for (o, &x) in q_out[..n].iter_mut().zip(&xs[..n]) {
            *o = quant_one(x, inv);
        }
    }

    // mirror of test dequant_int32_to_f32 — keep in sync
    #[inline]
    pub fn dequant_int32_to_f32(acc: i32, a_scale: f32, w_scale: f32) -> f32 {
        acc as f32 * a_scale * w_scale
    }

    /// Vectorised dequant of a whole matvec output slice:
    /// `out[i] = acc[i] as f32 * a_scale * w_scale[i]`.  Processes `len =
    /// min(out, acc, w_scale)` elements.  BIT-EXACT with the scalar
    /// `dequant_int32_to_f32`: same left-associative `(acc*a_scale)*w_scale`
    /// order, and i32→f32 uses round-to-nearest-even on both paths (`as f32`
    /// and `vcvtq_f32_s32`).  Replaces the per-row scalar loops that measured
    /// ~22 ms/token (`PHASE_DEQUANT`) on RK3588.
    #[inline]
    pub fn dequant_int32_slice(acc: &[i32], a_scale: f32, w_scale: &[f32], out: &mut [f32]) {
        let n = out.len().min(acc.len()).min(w_scale.len());
        #[cfg(target_arch = "aarch64")]
        // Safety: register-only NEON dequant; lane pointers stride by 4 within n = min(acc, w_scale, out).
        unsafe {
            // 16-wide main loop (2026-10-06): four independent cvt→mul→mul→store
            // chains per iteration so the FP/load pipes overlap instead of
            // serialising on one vector's latency chain — PHASE_DEQUANT still
            // measured 6.8 ms/token on the 5B (~15 cy/elem) with the 4-wide
            // loop, i.e. dependency/latency-bound, not bandwidth-bound.
            // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: NPU/NEON hot-path helper (matvec/quant kernels).
            #[allow(clippy::inline_always)]
            #[inline(always)]
            unsafe fn dequant4(
                acc_p: *const i32,
                ws_p: *const f32,
                out_p: *mut f32,
                a_v: float32x4_t,
            ) {
                // Safety: acc_p/ws_p/out_p each name 4 readable/writable lanes within the n-bounded stride.
                unsafe {
                    let f = vcvtq_f32_s32(vld1q_s32(acc_p));
                    let f = vmulq_f32(f, a_v);
                    let ws = vld1q_f32(ws_p);
                    vst1q_f32(out_p, vmulq_f32(f, ws));
                }
            }

            use core::arch::aarch64::{
                float32x4_t, vcvtq_f32_s32, vdupq_n_f32, vld1q_f32, vld1q_s32, vmulq_f32, vst1q_f32,
            };
            let a_v = vdupq_n_f32(a_scale);
            let simd16 = n / 16 * 16;
            let mut i = 0usize;
            while i < simd16 {
                dequant4(
                    acc.as_ptr().add(i),
                    w_scale.as_ptr().add(i),
                    out.as_mut_ptr().add(i),
                    a_v,
                );
                dequant4(
                    acc.as_ptr().add(i + 4),
                    w_scale.as_ptr().add(i + 4),
                    out.as_mut_ptr().add(i + 4),
                    a_v,
                );
                dequant4(
                    acc.as_ptr().add(i + 8),
                    w_scale.as_ptr().add(i + 8),
                    out.as_mut_ptr().add(i + 8),
                    a_v,
                );
                dequant4(
                    acc.as_ptr().add(i + 12),
                    w_scale.as_ptr().add(i + 12),
                    out.as_mut_ptr().add(i + 12),
                    a_v,
                );
                i += 16;
            }
            let simd = n / 4 * 4;
            while i < simd {
                dequant4(
                    acc.as_ptr().add(i),
                    w_scale.as_ptr().add(i),
                    out.as_mut_ptr().add(i),
                    a_v,
                );
                i += 4;
            }
            for j in simd..n {
                out[j] = acc[j] as f32 * a_scale * w_scale[j];
            }
        }
        #[cfg(not(target_arch = "aarch64"))]
        for i in 0..n {
            out[i] = acc[i] as f32 * a_scale * w_scale[i];
        }
    }
}

// ---------------------------------------------------------------------------
// INT8 NPU self-test — bit-exact NPU-vs-CPU proof
// ---------------------------------------------------------------------------

/// Result returned by `npu_int8_selftest` / `npu_int8_selftest_geometry`.
#[derive(Clone, Copy)]
pub struct SelftestResult {
    /// `true` when the active global backend is RK3588 or RK3588S and the NPU
    /// matvec dispatch was actually attempted.
    pub ran: bool,
    /// `true` when every output row matched the CPU int32 reference exactly.
    pub passed: bool,
    /// Value from `last_npu_id()` at the time of the call.
    pub npu_id: u32,
    /// Number of output rows tested.
    pub rows: usize,
    /// Number of rows where NPU output differed from the CPU reference.
    pub mismatches: usize,
    /// CPU-reference value for the first mismatched row (0 when no mismatch).
    pub first_expected: i32,
    /// NPU output value for the first mismatched row (0 when no mismatch).
    pub first_got: i32,
    /// `true` when the run never produced comparable output: fixture
    /// allocation failed, no matching blob, or NPU dispatch returned Err
    /// (timeout / mailbox).  Distinguishes "couldn't run" from "ran and
    /// computed wrong values" in the sweep report.
    pub dispatch_err: bool,
    /// CNTVCT ticks spent inside the NPU dispatch call (DMA staging +
    /// submit(s) + completion poll + readback) — excludes fixture build
    /// and the CPU reference.  Convert with `counter_frequency_hz()`.
    pub npu_ticks: u64,
}

/// One candidate for the currently-unverified RK3588 mode-11 INT4 weight
/// encoding.  The regcmd blob fixes the hardware precision selector; these
/// variants only change how each signed 4-bit weight is represented in memory.
#[derive(Clone, Copy)]
pub struct Int4SweepCaseResult {
    pub name: &'static str,
    pub result: SelftestResult,
}

#[derive(Clone, Copy)]
pub struct Int4HwSweepCaseResult {
    pub p4: u32,
    pub dcomp_ctrl: u32,
    pub dcomp_regnum: u32,
    pub dcomp_amount0: u32,
    pub packing: &'static str,
    pub result: SelftestResult,
}

#[derive(Clone, Copy)]
pub struct Int4HwSweepCase {
    pub p4: u32,
    pub dcomp_ctrl: u32,
    pub dcomp_regnum: u32,
    pub dcomp_amount0: u32,
}

#[derive(Clone, Copy)]
pub struct Int4LayoutSweepCaseResult {
    pub layout: &'static str,
    pub p4: u32,
    pub full_weight_counts: bool,
    pub packing: &'static str,
    pub result: SelftestResult,
}

/// One case of the `conv_mode` sweep: the vendor int4 datatype selectors live
/// in `CNA_CONV_CON1`[3:0] (`conv_mode`), which the generator has always left at
/// 0 (direct). `proc_precision` is pinned to int8 (the board sweep proved it
/// only encodes int8/fp16/int32/fp32 — no int4 slot), so this isolates the
/// `conv_mode` nibble as the int4-weight selector.
#[derive(Clone, Copy)]
pub struct Int4ConvModeSweepCaseResult {
    pub conv_mode: u32,
    pub p4: u32,
    pub packing: &'static str,
    pub result: SelftestResult,
}

/// One case of the precision-6 sweep — see `npu_int4_precision6_sweep`.
#[derive(Clone, Copy)]
pub struct Int4Precision6SweepCaseResult {
    pub in_precision: u32,
    pub packing: &'static str,
    pub result: SelftestResult,
}

#[derive(Clone, Copy)]
pub struct Int4TraceRow {
    pub row: usize,
    pub expected: i32,
    pub got: i32,
}

pub struct Int4TraceResult {
    pub layout: &'static str,
    pub p4: u32,
    pub full_weight_counts: bool,
    pub packing: &'static str,
    pub result: SelftestResult,
    pub rows: alloc::vec::Vec<Int4TraceRow>,
}

pub struct Int4OnehotTraceCase {
    pub layout: &'static str,
    pub p4: u32,
    pub full_weight_counts: bool,
    pub channel_count: u32,
    pub packing: &'static str,
    pub col: usize,
    pub result: SelftestResult,
    pub rows: alloc::vec::Vec<Int4TraceRow>,
}

const SELFTEST_ROWS: usize = 64;
const SELFTEST_COLS: usize = 64;

#[inline]
fn selftest_w(r: usize, c: usize) -> i8 {
    (((r * 7 + c * 3) % 11) as i32 - 5) as i8
}

#[inline]
fn selftest_x(c: usize) -> i8 {
    ((c % 7) as i32 - 3) as i8
}

#[inline]
fn selftest_tiled_index(r: usize, c: usize, cols: usize) -> usize {
    (r / 32) * 32 * cols + (c / 32) * 1024 + (c % 32) + (r % 32) * 32
}

#[cfg(feature = "soc-rk3588")]
#[derive(Clone, Copy)]
enum Int4SelftestPacking {
    TwosLow,
    TwosHigh,
    OffsetLow,
    OffsetHigh,
}

#[cfg(feature = "soc-rk3588")]
#[derive(Clone, Copy)]
enum Int4SelftestLayout {
    Tile32ColPair,
    Tile64ColPair,
    Tile32RowPair,
    ExpandedSignedByte,
    ExpandedNibbleByte,
    RowMajorSignedByte,
    RowMajorNibbleByte,
    /// Vendor native layout for RK3588 int4, from rknn_matmul_api.h:
    /// `(N/64, K/32, 64, 32)` — outer N in blocks of 64, K in blocks of 32,
    /// then 64 N-rows, then 32 K-cols innermost, two int4 per byte along K.
    /// This is the layout `rknn_B_normal_layout_to_native_layout` produces
    /// and the ONLY one the CNA reads as int4 (all the tiled/row-major
    /// guesses above were why the sweep read our nibbles as int8). Paired
    /// with an `Offset*` packing (unsigned int4 + zero-point) per the W4A8
    /// literature (QServe). Requires K%32==0 and N%64==0.
    NativeN64K32,
}

#[cfg(feature = "soc-rk3588")]
impl Int4SelftestPacking {
    const fn name(self) -> &'static str {
        match self {
            Self::TwosLow => "twos-low",
            Self::TwosHigh => "twos-high",
            Self::OffsetLow => "offset-low",
            Self::OffsetHigh => "offset-high",
        }
    }

    #[inline]
    fn nibble(self, value: i8) -> u8 {
        match self {
            Self::TwosLow | Self::TwosHigh => (value as u8) & 0x0F,
            Self::OffsetLow | Self::OffsetHigh => ((value as i32 + 8) & 0x0F) as u8,
        }
    }

    #[inline]
    fn even_goes_low(self) -> bool {
        matches!(self, Self::TwosLow | Self::OffsetLow)
    }
}

#[cfg(feature = "soc-rk3588")]
impl Int4SelftestLayout {
    const fn name(self) -> &'static str {
        match self {
            Self::Tile32ColPair => "tile32-colpair",
            Self::Tile64ColPair => "tile64-colpair",
            Self::Tile32RowPair => "tile32-rowpair",
            Self::ExpandedSignedByte => "expanded-signed-byte",
            Self::ExpandedNibbleByte => "expanded-nibble-byte",
            Self::RowMajorSignedByte => "rowmajor-signed-byte",
            Self::RowMajorNibbleByte => "rowmajor-nibble-byte",
            Self::NativeN64K32 => "native-n64k32",
        }
    }

    #[inline]
    fn is_expanded(self) -> bool {
        matches!(
            self,
            Self::ExpandedSignedByte
                | Self::ExpandedNibbleByte
                | Self::RowMajorSignedByte
                | Self::RowMajorNibbleByte
        )
    }

    #[inline]
    fn is_signed_byte(self) -> bool {
        matches!(self, Self::ExpandedSignedByte | Self::RowMajorSignedByte)
    }

    #[inline]
    fn storage_bytes(self, rows: usize, cols: usize) -> usize {
        if self.is_expanded() {
            rows.saturating_mul(cols)
        } else {
            int4_weight_bytes(rows, cols)
        }
    }

    #[inline]
    fn byte_and_pair_bit(self, r: usize, c: usize, cols: usize) -> (usize, bool) {
        let rblk = r / 32;
        let rin = r % 32;
        let row_block_bytes = 32 * cols / 2;
        match self {
            Self::Tile32ColPair => {
                let elem = selftest_tiled_index(r, c, cols);
                (elem / 2, elem & 1 != 0)
            }
            Self::Tile64ColPair => {
                let cblk = c / 64;
                let cin = c % 64;
                (
                    rblk * row_block_bytes + cblk * 1024 + rin * 32 + cin / 2,
                    cin & 1 != 0,
                )
            }
            Self::Tile32RowPair => {
                let cblk = c / 32;
                let cin = c % 32;
                (
                    rblk * row_block_bytes + cblk * 512 + cin * 16 + rin / 2,
                    rin & 1 != 0,
                )
            }
            Self::ExpandedSignedByte | Self::ExpandedNibbleByte => {
                (selftest_tiled_index(r, c, cols), false)
            }
            Self::RowMajorSignedByte | Self::RowMajorNibbleByte => (r * cols + c, false),
            Self::NativeN64K32 => {
                // Vendor native layout (N/64, K/32, 64, 32); rows=N, cols=K.
                // Enumerate: for nb, for kb, for n_in(64), for k_in(32);
                // two int4/byte along k_in (even→low, odd→high, per the
                // decoded nibble order). Requires cols%32==0 && rows%64==0.
                let nb = r / 64;
                let n_in = r % 64;
                let kb = c / 32;
                let k_in = c % 32;
                let k_blocks = cols / 32;
                let elem = ((nb * k_blocks + kb) * 64 + n_in) * 32 + k_in;
                (elem / 2, elem & 1 != 0)
            }
        }
    }
}

#[cfg(feature = "soc-rk3588")]
#[inline]
fn store_int4_selftest_nibble(
    weights: &mut [u8],
    r: usize,
    c: usize,
    cols: usize,
    value: i8,
    packing: Int4SelftestPacking,
    layout: Int4SelftestLayout,
) {
    let (byte, second) = layout.byte_and_pair_bit(r, c, cols);
    if layout.is_expanded() {
        weights[byte] = if layout.is_signed_byte() {
            value as u8
        } else {
            packing.nibble(value)
        };
        return;
    }
    let nib = packing.nibble(value);
    let low = !second == packing.even_goes_low();
    if low {
        weights[byte] = (weights[byte] & 0xF0) | nib;
    } else {
        weights[byte] = (weights[byte] & 0x0F) | (nib << 4);
    }
}

#[derive(Clone, Copy)]
pub struct Int4RegcmdPatch {
    p4: u32,
    /// `CNA_CONV_CON1`[6:4] — `in_precision` (activation datatype). The vendor
    /// W4A8 generator always sets this to int8(0), matching activations
    /// staying int8 while only weights go int4. 0 = leave at that default
    /// (a no-op for every existing caller). Real vendor int4-x-int4 (type-10)
    /// captures (docs/npu/captured-regcmd-2026-07-14/) show
    /// `CNA_CONV_CON1=0x360` -> `proc_precision=6`, `in_precision=6`, `conv_mode=0`
    /// — i.e. `in_precision=6` (int4) whenever `proc_precision=6` (int4) for a
    /// matched-precision op. Whether W4A8's genuinely-mixed op (int8
    /// activations x int4 weights) needs `in_precision=6` too, or can stay 0,
    /// is the untested question this field exists to sweep.
    in_precision: u32,
    /// `CNA_CONV_CON1`[3:0] — the convolution-mode nibble. The open int8/int4
    /// generator always sets this to 0 (`direct_convolution`); confirmed by
    /// the same real captures above (`conv_mode=0` in every one). 0 = leave at
    /// direct (a no-op for every existing caller).
    conv_mode: u32,
    dcomp_ctrl: u32,
    dcomp_regnum: u32,
    dcomp_amount0: u32,
    weight_bytes_total: u32,
    weight_bytes_per_kernel: u32,
    channel_count: u32,
}

#[inline]
fn regcmd_value_offset(op_index: usize) -> usize {
    op_index * core::mem::size_of::<u64>() + 2
}

fn read_le32(buf: &[u8], off: usize) -> Result<u32, ()> {
    if off
        .checked_add(4)
        .as_ref()
        .is_none_or(|&end| end > buf.len())
    {
        return Err(());
    }
    Ok(u32::from(buf[off])
        | (u32::from(buf[off + 1]) << 8)
        | (u32::from(buf[off + 2]) << 16)
        | (u32::from(buf[off + 3]) << 24))
}

fn patch_int4_regcmd_knobs(buf: &mut [u8], patch: Int4RegcmdPatch) -> Result<(), ()> {
    // gen_matmul_task layout:
    //   op 1  CNA_CONV_CON1: proc_precision lives in value bits [9:7]
    //   op 8  CNA_WEIGHT_SIZE0: total weight count
    //   op 9  CNA_WEIGHT_SIZE1: per-kernel weight count
    //   op 10 CNA_WEIGHT_SIZE2: lower bits carry weight_kernels
    //   op 51 CORE_DATAOUT_SIZE_1: dataout_channel = weight_kernels - 1
    //   op 62 DPU_DATA_CUBE_CHANNEL: lower/upper channel fields
    //   op 28 CNA_DCOMP_CTRL
    //   op 29 CNA_DCOMP_REGNUM
    //   op 31 CNA_DCOMP_AMOUNT0
    let conv = regcmd_value_offset(1);
    let mut v = read_le32(buf, conv)?;
    v = (v & !(0x7 << 7)) | ((patch.p4 & 0x7) << 7);
    // CNA_CONV_CON1[6:4] in_precision — 0 (generator default) is a no-op for
    // every existing caller that passes in_precision: 0.
    v = (v & !(0x7 << 4)) | ((patch.in_precision & 0x7) << 4);
    // CNA_CONV_CON1[3:0] conv_mode — the vendor int4 mode selector. 0 leaves
    // it at direct_convolution (generator default), so this is a no-op for
    // every existing caller that passes conv_mode: 0.
    v = (v & !0xF) | (patch.conv_mode & 0xF);
    patch_le32(buf, conv, v)?;
    if patch.weight_bytes_total != 0 {
        patch_le32(buf, regcmd_value_offset(8), patch.weight_bytes_total)?;
    }
    if patch.weight_bytes_per_kernel != 0 {
        patch_le32(buf, regcmd_value_offset(9), patch.weight_bytes_per_kernel)?;
    }
    if patch.channel_count != 0 {
        let channels = patch.channel_count.saturating_sub(1);
        let weight_size2 = read_le32(buf, regcmd_value_offset(10))?;
        patch_le32(
            buf,
            regcmd_value_offset(10),
            (weight_size2 & !0x3FFF) | (patch.channel_count & 0x3FFF),
        )?;
        patch_le32(buf, regcmd_value_offset(51), channels & 0xFFFF)?;
        let dpu_channels = ((channels & 0x1FFF) << 16) | (channels & 0x1FFF);
        patch_le32(buf, regcmd_value_offset(62), dpu_channels)?;
    }
    patch_le32(buf, regcmd_value_offset(28), patch.dcomp_ctrl)?;
    patch_le32(buf, regcmd_value_offset(29), patch.dcomp_regnum)?;
    patch_le32(buf, regcmd_value_offset(31), patch.dcomp_amount0)?;
    Ok(())
}

/// All NPU-servable INT8 (mode-2) matvec geometries as `(rows, cols)`:
/// every bundled blob shape plus the tall `RKNPU2_INT8_CHUNKED_SHAPES`
/// whose chunk blob is actually bundled (those dispatch as several row
/// slices).  Sorted smallest-first so a sweep fails fast on cheap shapes
/// before committing to the ~100 MB fixtures.  `row_bytes == cols` for
/// every mode-2 shape (one byte per int8 element).
pub fn rknpu2_int8_geometries() -> alloc::vec::Vec<(usize, usize)> {
    let mut v: alloc::vec::Vec<(usize, usize)> = RKNPU2_MATVEC_BLOBS
        .iter()
        .filter(|b| b.mode == RKNPU2_INT8_MODE)
        .map(|b| (b.rows as usize, b.cols as usize))
        .collect();
    for &(rows, cols) in RKNPU2_INT8_CHUNKED_SHAPES {
        if int8_chunk_blob(rows, cols, cols, RKNPU2_MATVEC_BLOBS).is_some() {
            v.push((rows, cols));
        }
    }
    v.sort_unstable_by_key(|&(r, c)| r.saturating_mul(c));
    v.dedup();
    v
}

/// Run a known 64×64 INT8 matvec on the NPU and compare to a CPU int32
/// reference.  Bit-exact (integer matmul).  Board-verified PASS on the
/// Orange Pi 5B 2026-07-04.
pub fn npu_int8_selftest() -> SelftestResult {
    npu_int8_selftest_geometry(SELFTEST_ROWS, SELFTEST_COLS)
}

/// Run a deterministic INT8 matvec of the given geometry on the NPU and
/// compare every output row to a CPU int32 reference.  Bit-exact
/// (integer matmul).  Requires a bundled mode-2 blob for
/// `(rows, cols, row_bytes=cols)` — enumerate valid shapes via
/// `rknpu2_int8_geometries()`.
///
/// On real rk3588 silicon this runs against a DIRECT `Rk3588sNpu` rather than the
/// global backend: the global backend is intentionally `Stub` there (we skip the
/// fatal boot-time NPU probe — see `runtime_probe_available`), and this command
/// only runs POST-BOOT, when NPU MMIO is settled and safe. Off-silicon it uses
/// whatever the global backend is (so host builds report `ran=false`).
pub fn npu_int8_selftest_geometry(rows: usize, cols: usize) -> SelftestResult {
    let mut res = SelftestResult {
        ran: false,
        passed: false,
        npu_id: last_npu_id(),
        rows,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
    };

    // Resolve the NPU MMIO base + precision caps.
    #[cfg(feature = "soc-rk3588")]
    let base_caps: Option<(usize, PrecisionCaps)> = {
        // Live version read for the report (last_npu_id is Stub-era 0).
        res.npu_id = live_npu_version().0;
        Some(Rk3588sNpu::new().rk3588_base_caps())
    };
    #[cfg(not(feature = "soc-rk3588"))]
    let base_caps: Option<(usize, PrecisionCaps)> = with_global_backend(|backend| match backend {
        NpuBackend::Rk3588(d) => Some(d.rk3588_base_caps()),
        NpuBackend::Rk3588s(d) => Some(d.rk3588_base_caps()),
        _ => None,
    });

    let Some((base, caps)) = base_caps else {
        return res;
    };
    res.ran = true;

    // Heap-build the fixture — the LLM-sized geometries reach ~100 MB of
    // weights, far beyond any stack budget.  try_reserve keeps a heap-full
    // condition from panicking a diagnostics verb: it reports dispatch_err
    // instead.
    let n = match rows.checked_mul(cols) {
        Some(n) if rows > 0 && cols > 0 => n,
        _ => {
            res.dispatch_err = true;
            res.mismatches = rows;
            return res;
        }
    };
    let mut weights: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
    let mut input: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
    let mut out: alloc::vec::Vec<i32> = alloc::vec::Vec::new();
    if weights.try_reserve_exact(n).is_err()
        || input.try_reserve_exact(cols).is_err()
        || out.try_reserve_exact(rows).is_err()
    {
        res.dispatch_err = true;
        res.mismatches = rows;
        return res;
    }
    weights.resize(n, 0);
    input.resize(cols, 0);
    out.resize(rows, 0);

    // Tiled weights (TILED layout, rows/cols multiples of 32) + row-major input.
    for r in 0..rows {
        for c in 0..cols {
            weights[selftest_tiled_index(r, c, cols)] = selftest_w(r, c);
        }
    }
    for (c, slot) in input.iter_mut().enumerate() {
        *slot = selftest_x(c);
    }
    let mut row0_expected = 0i32;
    for c in 0..cols {
        row0_expected += i32::from(selftest_w(0, c)) * i32::from(selftest_x(c));
    }
    let mut req = LlmInt8MatVecRequest {
        weights_int8: &weights,
        weights_dma: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        rows,
        cols,
        row_bytes: cols,
        output_int32: &mut out,
        core_slices: None,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let dispatch = rknpu_run_llm_int8_matvec(base, &caps, &mut req);
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if dispatch.is_err() {
        // ran=true, passed=false — dispatch failed (blob/HW/geometry).
        // Surface a non-zero mismatch count and row-0 expectation so the CLI
        // does not print the misleading "FAIL mismatches=0" state.
        res.dispatch_err = true;
        res.mismatches = rows;
        res.first_expected = row0_expected;
        res.first_got = out[0];
        return res;
    }
    // CPU int32 reference over row-major W, x; bit-exact compare.
    let mut mism = 0usize;
    let mut first_exp = 0i32;
    let mut first_got = 0i32;
    for (r, &got) in out.iter().enumerate() {
        let mut acc = 0i32;
        for c in 0..cols {
            acc += i32::from(selftest_w(r, c)) * i32::from(selftest_x(c));
        }
        if acc != got {
            if mism == 0 {
                first_exp = acc;
                first_got = got;
            }
            mism += 1;
        }
    }
    res.mismatches = mism;
    res.first_expected = first_exp;
    res.first_got = first_got;
    res.passed = mism == 0;
    res
}

// ---------------------------------------------------------------------------
// INT8 BATCHED (M>1) prefill-GEMM self-test — the byte-order layout gate
// (docs/npu/BATCHED_PREFILL_GEMM.md section 5, landed 2026-10-06; sweep
// rewrite same day after the DigiCyst board FAIL proved the row-major INPUT
// hypothesis wrong: mm_rm=473 / mm_il=474 of 512, first_got=7 exceeding the
// single-marker |acc|<=5 bound ⇒ the hardware mixed markers across logical
// rows ⇒ input cube is NOT [M][K]).
//
// 2026-10-07 VERDICT (DigiCyst, run 2 + raw dumps): the sweep's 9-combo
// grid FAILED in full (all mm ≈ 461–474/512 one-hot, ≈510/512 full), and
// the raw dumps closed the question — the generated b8 blob writes only
// 16-B atoms at 64-B pitch (~1/4 of the logical output cube, aliased), so
// NO correct full-cube result exists under this blob regardless of input
// packing.  The sweep is the acceptance gate for the runtime-synthesised
// ork path.
// ---------------------------------------------------------------------------

/// Input-packing hypotheses probed by the batched selftest sweep.  The
/// engine-supported ones map to an `Int8BatchedLayout` via
/// `batched_layout_for_combo`.  (2026-10-06 host analysis: the seemingly
/// distinct 4-row-blocked and channel-major-plane variants —
/// (mi/4)*128+(mi%4)*32 etc. — are arithmetic ALIASES of the flat/plane
/// maps, and genuinely interleaved m/4 variants alias each other under the
/// one-hot probe's row-relabel symmetry, so the discriminating set is
/// exactly these three.)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BatchedInHyp {
    /// [M][K] flat row-major (M=1 identity).
    Rm,
    /// [K][M] flat channel-major.
    Km,
    /// [K/32][M][32] — vendor `feature_data` (C=K, H=M, W=1, C2=32).
    KPlane,
}

/// Output-readback hypotheses probed by the sweep.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum BatchedOutHyp {
    /// [M][N] flat row-major.
    Rm,
    /// [N][M] flat interleaved.
    Il,
    /// [N/32][M][32] — vendor DPU surface semantics (`surf_add = m*128` B
    /// per 32-channel plane, `dst_surf_stride = m*16` B per row).
    NPlane,
}

impl BatchedInHyp {
    const ALL: [Self; 3] = [Self::Rm, Self::Km, Self::KPlane];
    fn name(self) -> &'static str {
        match self {
            Self::Rm => "rm",
            Self::Km => "km",
            Self::KPlane => "kp",
        }
    }
    /// Byte index of logical (mi, k) in the m*cols input tile.
    fn idx(self, m: usize, cols: usize, mi: usize, k: usize) -> usize {
        match self {
            Self::Rm => mi * cols + k,
            Self::Km => k * m + mi,
            Self::KPlane => (k / 32) * (m * 32) + mi * 32 + (k % 32),
        }
    }
}

impl BatchedOutHyp {
    const ALL: [Self; 3] = [Self::Rm, Self::Il, Self::NPlane];
    fn name(self) -> &'static str {
        match self {
            Self::Rm => "rm",
            Self::Il => "il",
            Self::NPlane => "np",
        }
    }
    /// i32 index of logical (mi, n) in the m*rows accumulator readback.
    fn idx(self, m: usize, rows: usize, mi: usize, n: usize) -> usize {
        match self {
            Self::Rm => mi * rows + n,
            Self::Il => n * m + mi,
            Self::NPlane => (n / 32) * (m * 32) + mi * 32 + (n % 32),
        }
    }
}

/// Map a sweep-winning (in, out) combo to the engine layout implementing
/// it; every combo in the 3x3 sweep has a mapping EXCEPT the two with a
/// channel-major input (km in) — if one of those wins on silicon, the
/// engine follow-up is a new `Int8BatchedLayout` variant (one line per
/// helper) rather than a silent wrong layout.
fn batched_layout_for_combo(i: BatchedInHyp, o: BatchedOutHyp) -> Option<Int8BatchedLayout> {
    match (i, o) {
        (BatchedInHyp::Rm, BatchedOutHyp::Rm) => Some(Int8BatchedLayout::RowMajor),
        (BatchedInHyp::Rm, BatchedOutHyp::Il) => Some(Int8BatchedLayout::Interleaved),
        (BatchedInHyp::KPlane, BatchedOutHyp::NPlane) => Some(Int8BatchedLayout::KPlaneNPlane),
        (BatchedInHyp::KPlane, BatchedOutHyp::Rm) => Some(Int8BatchedLayout::KPlane),
        (BatchedInHyp::Rm, BatchedOutHyp::NPlane) => Some(Int8BatchedLayout::NPlane),
        // (Kp, Il) and (Km, *): no engine variant yet — report unmapped.
        _ => None,
    }
}

/// One (input, output) hypothesis combination's score in the sweep.
#[derive(Clone, Copy)]
pub struct Int8BatchedSweepEntry {
    pub in_name: &'static str,
    pub out_name: &'static str,
    /// Accumulator positions where the hardware readback disagreed with the
    /// CPU reference computed under THIS combo's input-read model.
    pub mismatches: usize,
    /// First disagreeing position's reference / readback values (0,0 when
    /// none) — the board fingerprint (2026-10-06: -5/7 convicted [M][K]).
    pub first_expected: i32,
    pub first_got: i32,
}

/// Result of `npu_int8_batched_selftest`.  `result.mismatches` is the BEST
/// combo's mismatch count; `sweep` carries every combination so one board
/// run discriminates all of them.  `winner` is Some(layout) iff EXACTLY
/// one combination scored zero — only then is the engine layout latched.
pub struct Int8BatchedSelftestResult {
    pub result: SelftestResult,
    /// Batch (matmul M) the run dispatched at.
    pub m: usize,
    /// true = one-hot marker input (layout probe); false = full fixture
    /// (bit-exact vs the CPU GEMM reference under the same sweep).
    pub one_hot: bool,
    /// Back-compat summary counts: the in=rm/out=rm and in=rm/out=il
    /// combos (the original 2026-10-06 two-order probe).
    pub mismatches_row_major: usize,
    pub mismatches_interleaved: usize,
    /// Every probed combination, in (in, out) order.
    pub sweep: alloc::vec::Vec<Int8BatchedSweepEntry>,
    /// The uniquely-zero combo's engine layout (latched into
    /// `npu_int8_prefill_layout`); None when zero or multiple combos
    /// matched, or the winner has no engine mapping yet.
    pub winner: Option<Int8BatchedLayout>,
}

/// INT8 BATCHED (M>1) 64x64 golden test — the ON-BOARD GATE for prefill
/// GEMM, now an input-order × output-order SWEEP (2026-10-06 rewrite after
/// the first board run convicted the [M][K] input hypothesis).  For each
/// input hypothesis the marker/fixture tile is packed per that hypothesis,
/// dispatched once through `rknpu_run_llm_int8_matvec_batched`, and the
/// readback is scored against the CPU reference under EVERY output
/// hypothesis — the reference computes `acc(mi,n) = Σ_k w(n,k)·x(mi,k)`
/// with `x(mi,k)` read back through the SAME input index map, so even
/// non-bijective hypotheses score honestly (they can never reach zero).
///
/// `one_hot=true`: input row mi carries only `e_mi` — each marker's landing
/// position reveals the cube walk.  `one_hot=false`: full fixture with
/// DISTINCT per-row values (identical rows alias under row-relabel maps),
/// the bit-exact gate the M=1 bring-up used.
///
/// Needs a bundled `64x64x64_b<M>_m2` blob; without one the result is
/// `ran=false` ("SKIPPED"), never a false FAIL.  Latching: exactly one
/// mm=0 combo with an engine mapping flips `npu_int8_prefill_layout`;
/// zero or multiple winners leave it untouched (a multi-winner would be a
/// degenerate-marker artifact, not evidence).
pub fn npu_int8_batched_selftest(m: usize, one_hot: bool) -> Int8BatchedSelftestResult {
    const R: usize = 64; // N (output channels)
    const C: usize = 64; // K (contraction)
    let mut res = Int8BatchedSelftestResult {
        result: SelftestResult {
            ran: false,
            passed: false,
            npu_id: last_npu_id(),
            rows: R,
            mismatches: 0,
            first_expected: 0,
            first_got: 0,
            dispatch_err: false,
            npu_ticks: 0,
        },
        m,
        one_hot,
        mismatches_row_major: usize::MAX,
        mismatches_interleaved: usize::MAX,
        sweep: alloc::vec::Vec::new(),
        winner: None,
    };

    // Resolve the NPU MMIO base + precision caps — same post-boot direct
    // `Rk3588sNpu` route as `npu_int8_selftest_geometry` (the global
    // backend is intentionally Stub on silicon; off-silicon this reports
    // ran=false).
    #[cfg(feature = "soc-rk3588")]
    let base_caps: Option<(usize, PrecisionCaps)> = {
        res.result.npu_id = live_npu_version().0;
        Some(Rk3588sNpu::new().rk3588_base_caps())
    };
    #[cfg(not(feature = "soc-rk3588"))]
    let base_caps: Option<(usize, PrecisionCaps)> = with_global_backend(|backend| match backend {
        NpuBackend::Rk3588(d) => Some(d.rk3588_base_caps()),
        NpuBackend::Rk3588s(d) => Some(d.rk3588_base_caps()),
        _ => None,
    });
    let Some((base, caps)) = base_caps else {
        return res;
    };

    // The runtime synthesiser supports arbitrary M within the small-K cap.
    if m <= 1 || m > crate::drivers::rknpu::int8_ork::max_m(C).unwrap_or(0) {
        return res;
    }
    res.result.ran = true;

    // Fixture sizes are tiny (m <= 64, 64x64): < 32 KiB total, but keep the
    // try_reserve fail-closed pattern of the M=1 selftest.
    let mut weights: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
    let mut input: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
    let mut out: alloc::vec::Vec<i32> = alloc::vec::Vec::new();
    let n_combos = BatchedInHyp::ALL.len() * BatchedOutHyp::ALL.len();
    if weights.try_reserve_exact(R * C).is_err()
        || input.try_reserve_exact(m * C).is_err()
        || out.try_reserve_exact(m * R).is_err()
        || res.sweep.try_reserve_exact(n_combos).is_err()
    {
        res.result.dispatch_err = true;
        res.result.mismatches = R;
        return res;
    }
    weights.resize(R * C, 0);
    input.resize(m * C, 0);
    out.resize(m * R, 0);

    // Weights: same 32x32 TILED layout the M=1 path proved (weight DMA is
    // batch-invariant — the generator changes only the activation/output
    // cube dims).
    for r in 0..R {
        for c in 0..C {
            weights[selftest_tiled_index(r, c, C)] = selftest_w(r, c);
        }
    }

    // Logical fixture: token mi's row.  one_hot = single marker e_mi.
    // full = DISTINCT per-row pattern (2026-10-06: the first cut reused
    // `selftest_x((mi*C+k)%C)` — IDENTICAL rows, which alias under the
    // probe's row-relabel symmetries and cannot discriminate; the
    // mi*k cross-term below makes every (mi,k) cell distinct enough that
    // only the exact cube order scores zero, host-verified over all 9
    // hypothesis truths at m=4 and m=8).
    let logical_x = |mi: usize, k: usize| -> i8 {
        if one_hot {
            i8::from(k == mi % C)
        } else {
            ((mi * 31 + k * 17 + mi * k * 3) % 11) as i8 - 5
        }
    };

    for in_hyp in BatchedInHyp::ALL {
        // Pack the SAME logical fixture through this hypothesis' index map.
        input.fill(0);
        for mi in 0..m {
            for k in 0..C {
                input[in_hyp.idx(m, C, mi, k)] = logical_x(mi, k);
            }
        }
        let mut req = LlmInt8MatVecBatchedRequest {
            m,
            rows: R,
            cols: C,
            row_bytes: C,
            weights_int8: &weights,
            weights_dma: None,
            weights_kchunk_pa: None,
            w_scale: 1.0,
            input_int8: &input,
            a_scale: 1.0,
            output_int32: &mut out,
        };
        let t0 = crate::arch::aarch64::counter_value();
        let dispatch = rknpu_run_llm_int8_matvec_batched(base, &caps, &mut req);
        res.result.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
        if dispatch.is_err() {
            res.result.dispatch_err = true;
            res.result.mismatches = R;
            return res;
        }
        // Score the readback against every output hypothesis.  The
        // reference reads the PACKED input back through this combo's input
        // map (`input[in_idx]`), so a hypothesis whose map is not the
        // hardware's computes the WRONG logical rows and scores nonzero —
        // bijectivity is not assumed.
        for out_hyp in BatchedOutHyp::ALL {
            let mut mm = 0usize;
            let mut first_exp = 0i32;
            let mut first_got = 0i32;
            let mut first_seen = false;
            for mi in 0..m {
                for r in 0..R {
                    let mut acc = 0i32;
                    for k in 0..C {
                        acc +=
                            i32::from(selftest_w(r, k)) * i32::from(input[in_hyp.idx(m, C, mi, k)]);
                    }
                    let got = out[out_hyp.idx(m, R, mi, r)];
                    if got != acc {
                        if !first_seen {
                            first_seen = true;
                            first_exp = acc;
                            first_got = got;
                        }
                        mm += 1;
                    }
                }
            }
            res.sweep.push(Int8BatchedSweepEntry {
                in_name: in_hyp.name(),
                out_name: out_hyp.name(),
                mismatches: mm,
                first_expected: first_exp,
                first_got,
            });
            if in_hyp == BatchedInHyp::Rm && out_hyp == BatchedOutHyp::Rm {
                res.mismatches_row_major = mm;
            }
            if in_hyp == BatchedInHyp::Rm && out_hyp == BatchedOutHyp::Il {
                res.mismatches_interleaved = mm;
            }
        }
    }

    // Verdict: the uniquely-zero combination names the hardware cube order.
    // Exactly-one-winner required — zero winners = no hypothesis explains
    // the readback (keep iterating), multiple = degenerate probe (cannot
    // discriminate; do NOT latch a guess).  The layout toggle only flips
    // when the winner has an engine mapping (`batched_layout_for_combo`).
    let zeros: alloc::vec::Vec<usize> = res
        .sweep
        .iter()
        .enumerate()
        .filter(|(_, e)| e.mismatches == 0)
        .map(|(i, _)| i)
        .collect();
    let best = res.sweep.iter().map(|e| e.mismatches).min().unwrap_or(R);
    res.result.mismatches = best;
    res.result.passed = best == 0;
    if let [only] = zeros.as_slice() {
        let e = &res.sweep[*only];
        res.result.first_expected = e.first_expected;
        res.result.first_got = e.first_got;
        let in_hyp = BatchedInHyp::ALL[*only / BatchedOutHyp::ALL.len()];
        let out_hyp = BatchedOutHyp::ALL[*only % BatchedOutHyp::ALL.len()];
        res.winner = batched_layout_for_combo(in_hyp, out_hyp);
        if let Some(layout) = res.winner {
            set_npu_int8_prefill_layout(layout);
            // ^ also marks the layout proven, so `npu prefill-batch on`
            // may arm from this point on (fail-closed gate, 2026-10-07).
        }
    } else if let Some(e) = res.sweep.iter().min_by_key(|e| e.mismatches) {
        res.result.first_expected = e.first_expected;
        res.result.first_got = e.first_got;
    }
    res
}

/// Full Qwen down-projection shape: M>1, three-way N split and nine K chunks.
/// The output is compared as exact i32 against the scalar reference, covering
/// both K-chunk weight repacking and partial-sum accumulation.
pub fn npu_int8_batched_kchunk_selftest(m: usize) -> SelftestResult {
    npu_int8_batched_shape_selftest(m, 1536, 8960)
}

/// Full-K Qwen shape (`npu int8-batched-selftest <m> fullk`): 1536x1536 is
/// one scheduled task per core with no K chunking - the route QKV, the
/// attention output and gate/up take.  The 64x64 sweep does not cover the
/// scheduled CBUF constants, and `kchunk` only covers K=1024 and the tail.
pub fn npu_int8_batched_fullk_selftest(m: usize) -> SelftestResult {
    npu_int8_batched_shape_selftest(m, 1536, 1536)
}

#[allow(non_snake_case)]
fn npu_int8_batched_shape_selftest(m: usize, R: usize, C: usize) -> SelftestResult {
    let mut res = SelftestResult {
        ran: false,
        passed: false,
        npu_id: last_npu_id(),
        rows: R,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
    };
    #[cfg(feature = "soc-rk3588")]
    let base_caps: Option<(usize, PrecisionCaps)> = {
        res.npu_id = live_npu_version().0;
        Some(Rk3588sNpu::new().rk3588_base_caps())
    };
    #[cfg(not(feature = "soc-rk3588"))]
    let base_caps: Option<(usize, PrecisionCaps)> = with_global_backend(|backend| match backend {
        NpuBackend::Rk3588(d) => Some(d.rk3588_base_caps()),
        NpuBackend::Rk3588s(d) => Some(d.rk3588_base_caps()),
        _ => None,
    });
    let Some((base, caps)) = base_caps else {
        return res;
    };
    if m <= 1 || m > crate::drivers::rknpu::int8_ork::max_m(C).unwrap_or(0) {
        return res;
    }
    res.ran = true;
    let mut weights = alloc::vec::Vec::new();
    let mut input = alloc::vec::Vec::new();
    let mut out = alloc::vec::Vec::new();
    if weights.try_reserve_exact(R * C).is_err()
        || input.try_reserve_exact(m * C).is_err()
        || out.try_reserve_exact(m * R).is_err()
    {
        res.dispatch_err = true;
        res.mismatches = R;
        return res;
    }
    weights.resize(R * C, 0);
    input.resize(m * C, 0);
    out.resize(m * R, 0);
    for r in 0..R {
        for c in 0..C {
            weights[selftest_tiled_index(r, c, C)] = selftest_w(r, c);
        }
    }
    for mi in 0..m {
        for k in 0..C {
            input[mi * C + k] = ((mi * 31 + k * 17 + mi * k * 3) % 11) as i8 - 5;
        }
    }
    let mut req = LlmInt8MatVecBatchedRequest {
        m,
        rows: R,
        cols: C,
        row_bytes: C,
        weights_int8: &weights,
        weights_dma: None,
        weights_kchunk_pa: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        output_int32: &mut out,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let dispatch = rknpu_run_llm_int8_matvec_batched(base, &caps, &mut req);
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if dispatch.is_err() {
        res.dispatch_err = true;
        res.mismatches = R;
        return res;
    }
    let mut first_seen = false;
    for mi in 0..m {
        for r in 0..R {
            let mut acc = 0i32;
            for k in 0..C {
                acc += i32::from(selftest_w(r, k)) * i32::from(input[mi * C + k]);
            }
            let got = out[mi * R + r];
            if got != acc {
                if !first_seen {
                    first_seen = true;
                    res.first_expected = acc;
                    res.first_got = got;
                }
                res.mismatches += 1;
            }
        }
    }
    res.passed = res.mismatches == 0;
    res
}

// ---------------------------------------------------------------------------
// INT8 BATCHED raw readback dump (`npu int8-batched-selftest <m> dump`,
// 2026-10-07).  The 9-combo sweep failed EVERY hypothesis on DigiCyst
// (grid in docs/npu/BATCHED_PREFILL_GEMM.md), and the offline fit proved
// no bijective {input × output} permutation of the vendor cube layouts
// explains even slot 0 (rm-probe got=7 needs multi-marker mixing no
// permutation produces).  mm counts + 3 scalars cannot identify the map —
// the full 512-word raw readback can (each slot's value constrains the
// logical (token, channel) it holds; the one-hot and full fixtures
// together pin the permutation).  This verb returns the unscored raw
// buffer for offline fitting (tools/npu_batched_layout_fit.py).
// ---------------------------------------------------------------------------

/// Result of `npu_int8_batched_rawdump`: the RAW m*64 int32 readback of one
/// rm-packed probe dispatch, unscored.
pub struct Int8BatchedRawDump {
    pub result: SelftestResult,
    pub m: usize,
    pub one_hot: bool,
    /// The unscored output readback (`m * 64` int32 words).
    pub raw: alloc::vec::Vec<i32>,
}

/// One rm-packed batched probe dispatch returning the raw readback.
/// `one_hot=true`: marker rows (`e_mi`).  `one_hot=false`: the distinct-row full
/// fixture — the fixture that gives every slot a large, nearly-unique
/// value, which is what makes the offline permutation solve decisive.
pub fn npu_int8_batched_rawdump(m: usize, one_hot: bool) -> Int8BatchedRawDump {
    const R: usize = 64;
    const C: usize = 64;
    let mut res = Int8BatchedRawDump {
        result: SelftestResult {
            ran: false,
            passed: false,
            npu_id: last_npu_id(),
            rows: R,
            mismatches: 0,
            first_expected: 0,
            first_got: 0,
            dispatch_err: false,
            npu_ticks: 0,
        },
        m,
        one_hot,
        raw: alloc::vec::Vec::new(),
    };
    #[cfg(feature = "soc-rk3588")]
    let base_caps: Option<(usize, PrecisionCaps)> = {
        res.result.npu_id = live_npu_version().0;
        Some(Rk3588sNpu::new().rk3588_base_caps())
    };
    #[cfg(not(feature = "soc-rk3588"))]
    let base_caps: Option<(usize, PrecisionCaps)> = with_global_backend(|backend| match backend {
        NpuBackend::Rk3588(d) => Some(d.rk3588_base_caps()),
        NpuBackend::Rk3588s(d) => Some(d.rk3588_base_caps()),
        _ => None,
    });
    let Some((base, caps)) = base_caps else {
        return res;
    };
    if m <= 1 || m > crate::drivers::rknpu::int8_ork::max_m(C).unwrap_or(0) {
        return res;
    }
    res.result.ran = true;
    let mut weights: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
    let mut input: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
    let mut out: alloc::vec::Vec<i32> = alloc::vec::Vec::new();
    if weights.try_reserve_exact(R * C).is_err()
        || input.try_reserve_exact(m * C).is_err()
        || out.try_reserve_exact(m * R).is_err()
    {
        res.result.dispatch_err = true;
        return res;
    }
    weights.resize(R * C, 0);
    input.resize(m * C, 0);
    out.resize(m * R, 0);
    for r in 0..R {
        for c in 0..C {
            weights[selftest_tiled_index(r, c, C)] = selftest_w(r, c);
        }
    }
    // rm-packed probe (same logical fixture as the sweep).
    for mi in 0..m {
        for k in 0..C {
            input[mi * C + k] = if one_hot {
                i8::from(k == mi % C)
            } else {
                ((mi * 31 + k * 17 + mi * k * 3) % 11) as i8 - 5
            };
        }
    }
    let mut req = LlmInt8MatVecBatchedRequest {
        m,
        rows: R,
        cols: C,
        row_bytes: C,
        weights_int8: &weights,
        weights_dma: None,
        weights_kchunk_pa: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        output_int32: &mut out,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let dispatch = rknpu_run_llm_int8_matvec_batched(base, &caps, &mut req);
    res.result.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if dispatch.is_err() {
        res.result.dispatch_err = true;
        return res;
    }
    res.raw = out;
    res
}

// ---------------------------------------------------------------------------
// INT8 mixed-geometry 3-core group sweep (`npu int8-group-sweep`, 2026-10-02)
// ---------------------------------------------------------------------------
// Step 1 of the fused-QKV grouped-dispatch investigation: the 2026-08-26
// board incident (Qwen2.5-0.5B greedy decode collapsing to constant
// `[HELP] [HELP]` tokens with `RKNPU2_INT8_QKV_GROUP_DISABLED` open, commit
// 668a0ce) was convicted as a MIXED-geometry concurrent-submit interaction —
// the QKV group is the only group whose three cores run DIFFERENT regcmd
// geometries (1536-row Q blob + 256-row K + 256-row V on Qwen2.5-1.5B),
// while every FFN group is same-geometry.  Every involved blob passes
// `npu int8-sweep` and `npu core-bench` individually, so only a side-by-side
// dispatch of the SAME staged weights through all three routes can convict
// the group itself.  The known confounder is the first-of-boot silent-zero
// wedge (2026-09-13 commit 1a0655b sequential / 2026-09-14 commit da9eeec
// grouped — both POSTDATE the incident): the LLM's first matvec of a boot is
// layer-0 QKV, which with the gate open took the grouped route, and all-zero
// QKV at pos 0 poisons the KV cache persistently.  This sweep therefore
// discriminates on the transcript: grouped-only STEADY mismatch ⇒ the
// concurrent-submit interaction; ALL-ZERO rows on rep=0 of a fresh boot only
// ⇒ the wedge.

/// Route identifiers in `Int8GroupSweepEntry::routes` — printed by the CLI
/// as `route=single` / `route=group-proj` / `route=group-balanced`.
pub const INT8_GROUP_ROUTE_SINGLE: usize = 0;
pub const INT8_GROUP_ROUTE_GROUP_PROJ: usize = 1;
pub const INT8_GROUP_ROUTE_GROUP_BALANCED: usize = 2;
pub const INT8_GROUP_ROUTE_COUNT: usize = 3;

/// One dispatch route of the mixed-geometry group sweep.  Bit-exact compare
/// against the CPU int32 reference; `zeros` discriminates the first-of-boot
/// silent-zero wedge from a steady compute mismatch.
#[derive(Clone, Copy)]
pub struct Int8GroupRouteResult {
    /// The route's slice plan resolved (false ⇒ CLI prints SKIP — e.g. the
    /// balanced planner found no exact 3-way tiling in the bundled table).
    pub planned: bool,
    /// The dispatch was attempted through `rknpu_run_llm_int8_matvec`.
    pub ran: bool,
    /// Every int32 accumulator row matched the CPU reference bit-exactly.
    pub passed: bool,
    /// Rows differing from the CPU reference.
    pub mismatches: usize,
    /// First row index differing from the CPU reference (0 when none).
    pub first_idx: usize,
    /// CPU-reference value at `first_idx`.
    pub first_expected: i32,
    /// NPU value at `first_idx`.
    pub first_got: i32,
    /// Output rows that read back 0.  `zeros == rows` after a completed
    /// dispatch is the all-zero wedge fingerprint (2026-09-13).
    pub zeros: usize,
    /// Allocation failure / blob miss / dispatch error — "couldn't run",
    /// not "computed wrong values".
    pub dispatch_err: bool,
    /// CNTVCT ticks inside the dispatch (staging + submit + poll + readback).
    pub npu_ticks: u64,
}

impl Int8GroupRouteResult {
    const fn skipped() -> Self {
        Self {
            planned: false,
            ran: false,
            passed: false,
            mismatches: 0,
            first_idx: 0,
            first_expected: 0,
            first_got: 0,
            zeros: 0,
            dispatch_err: false,
            npu_ticks: 0,
        }
    }
}

/// One (geometry, repeat) sweep row: all three routes over the SAME staged
/// weights and input, plus the cross-route bit-identity verdict.
pub struct Int8GroupSweepEntry {
    pub name: &'static str,
    pub rows: usize,
    pub cols: usize,
    pub q_rows: usize,
    pub k_rows: usize,
    pub v_rows: usize,
    pub repeat: usize,
    pub routes: [Int8GroupRouteResult; INT8_GROUP_ROUTE_COUNT],
    /// First output row where a grouped route's accumulators differ from the
    /// single-core route's, `usize::MAX` when every route that ran agrees
    /// bit-exactly.  Only meaningful when `xroute_compared` is set.
    pub xroute_first_diff: usize,
    /// False when the single-core reference route itself failed to run —
    /// the cross-route verdict is then meaningless and the CLI prints
    /// `xroute SKIP` instead of a misleading PASS.
    pub xroute_compared: bool,
    /// `RKNPU2_INT8_GROUP_PATCH_REJECTS` value after this entry's routes —
    /// a delta against the entry line above means the fail-closed patcher
    /// rejected a slice blob and forced the sequential route (2026-10-02).
    pub patch_rejects_after: u64,
}

pub struct Int8GroupSweepResult {
    /// False ⇒ no NPU backend resolved (off-silicon build) — CLI prints SKIPPED.
    pub ran: bool,
    /// `npu qkv-3core` toggle state at entry, recorded for the transcript:
    /// the sweep temporarily enables the grouped route for its OWN dispatch
    /// and restores the flag on exit, so it runs on a default-OFF image.
    pub group_toggle_at_entry: bool,
    pub entries: alloc::vec::Vec<Int8GroupSweepEntry>,
}

/// Bundled-model fused-QKV geometries `(name, q_rows, k_rows, v_rows, cols)`,
/// confirmed against `assets/rknpu_matvec/` 2026-10-02: Qwen2.5-1.5B fuses
/// 2048 = 1536 q + 256 k + 256 v rows at cols 1536; Qwen2.5-0.5B fuses
/// 1152 = 896 + 128 + 128 at cols 896; `TinyLlama` fuses 2560 = 2048 + 256 +
/// 256 at cols 2048.  A geometry is swept only when the fused single-task
/// blob AND the per-projection exact blobs are all bundled (checked per
/// geometry at run time), so an image with a partial blob table degrades to
/// the geometries it can actually dispatch three ways.
const INT8_GROUP_SWEEP_GEOMETRIES: &[(&str, usize, usize, usize, usize)] = &[
    ("qwen2.5-0.5b-qkv", 896, 128, 128, 896),
    ("qwen2.5-1.5b-qkv", 1536, 256, 256, 1536),
    ("tinyllama-qkv", 2048, 256, 256, 2048),
];

/// Upper bound on the CLI repeat argument — mid-session repeats are the
/// steady-state discrimination run; 64 repeats × ~3 grouped+single LLM-sized
/// dispatches per geometry is already minutes of UART-bound runtime.
const INT8_GROUP_SWEEP_MAX_REPEATS: usize = 64;

/// Dispatch one route of the group sweep and compare bit-exactly against the
/// precomputed CPU int32 reference.  Returns the route result plus the raw
/// accumulators (empty on alloc failure) so the caller can cross-diff routes.
#[allow(clippy::too_many_arguments)] // mirror of the dispatch contract
fn int8_group_sweep_route(
    base: usize,
    caps: PrecisionCaps,
    rows: usize,
    cols: usize,
    weights: &[i8],
    input: &[i8],
    reference: &[i32],
    core_slices: Option<[crate::drivers::rknpu::int8_plan::Int8CoreSlice; 3]>,
) -> (Int8GroupRouteResult, alloc::vec::Vec<i32>) {
    let mut res = Int8GroupRouteResult {
        planned: true,
        ..Int8GroupRouteResult::skipped()
    };
    let mut out: alloc::vec::Vec<i32> = alloc::vec::Vec::new();
    if out.try_reserve_exact(rows).is_err() {
        res.dispatch_err = true;
        return (res, out);
    }
    out.resize(rows, 0);
    let mut req = LlmInt8MatVecRequest {
        weights_int8: weights,
        weights_dma: None,
        w_scale: 1.0,
        input_int8: input,
        a_scale: 1.0,
        rows,
        cols,
        row_bytes: cols,
        output_int32: &mut out,
        core_slices,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let dispatch = rknpu_run_llm_int8_matvec(base, &caps, &mut req);
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if dispatch.is_err() {
        res.ran = true;
        res.dispatch_err = true;
        res.mismatches = rows;
        return (res, out);
    }
    res.ran = true;
    let mut mism = 0usize;
    let mut zeros = 0usize;
    for (r, &got) in out.iter().enumerate() {
        if got == 0 {
            zeros += 1;
        }
        if got != reference[r] {
            if mism == 0 {
                res.first_idx = r;
                res.first_expected = reference[r];
                res.first_got = got;
            }
            mism += 1;
        }
    }
    res.mismatches = mism;
    res.zeros = zeros;
    res.passed = mism == 0;
    (res, out)
}

/// `npu int8-group-sweep` driver (2026-10-02): for each bundled fused-QKV
/// geometry, stage ONE deterministic weight set + input (the same
/// `selftest_w`/`selftest_x` fixture family as `npu int8-sweep`, so the
/// transcripts cross-reference) and dispatch it three ways —
/// (single) the exact fused single-task blob on one core with the 3-core
/// routes forced off, (group-proj) the per-projection mixed-geometry 3-core
/// group via caller `core_slices`, (group-balanced) the balanced planner's
/// group where the blob table tiles one.  Every route's int32 accumulators
/// are compared bit-exactly against the CPU reference AND cross-diffed
/// against the single-core route.  The `npu qkv-3core` / `npu 3core` toggles
/// are saved, set per route, and restored on exit — the sweep runs its
/// grouped dispatch on a default-OFF image without changing operator state.
pub fn npu_int8_group_sweep(repeats: usize) -> Int8GroupSweepResult {
    let repeats = repeats.clamp(1, INT8_GROUP_SWEEP_MAX_REPEATS);
    let mut res = Int8GroupSweepResult {
        ran: false,
        group_toggle_at_entry: rknpu2_int8_qkv_group_enabled(),
        entries: alloc::vec::Vec::new(),
    };

    // Same backend resolution as `npu_int8_selftest_geometry`: a DIRECT
    // Rk3588sNpu on real silicon (global backend stays Stub there), the
    // global backend elsewhere (host builds report ran=false).
    #[cfg(feature = "soc-rk3588")]
    let base_caps: Option<(usize, PrecisionCaps)> = Some(Rk3588sNpu::new().rk3588_base_caps());
    #[cfg(not(feature = "soc-rk3588"))]
    let base_caps: Option<(usize, PrecisionCaps)> = with_global_backend(|backend| match backend {
        NpuBackend::Rk3588(d) => Some(d.rk3588_base_caps()),
        NpuBackend::Rk3588s(d) => Some(d.rk3588_base_caps()),
        _ => None,
    });
    let Some((base, caps)) = base_caps else {
        return res;
    };
    res.ran = true;
    // Bound the entry vector up front (≤ 3 geometries × repeats): a heap-full
    // condition must report an empty sweep, never abort a diagnostics verb.
    if res
        .entries
        .try_reserve(INT8_GROUP_SWEEP_GEOMETRIES.len() * repeats)
        .is_err()
    {
        return res;
    }

    let saved_3core = rknpu2_int8_3core_enabled();
    let saved_group = rknpu2_int8_qkv_group_enabled();
    let blob_shapes = rknpu2_int8_planner_blob_shapes();

    for &(name, q_rows, k_rows, v_rows, cols) in INT8_GROUP_SWEEP_GEOMETRIES {
        let rows = q_rows + k_rows + v_rows;
        // Servable gate: the fused single-task blob (route single) and an
        // exact per-projection slice set (route group-proj) must BOTH exist;
        // the balanced route degrades to SKIP per entry when untileable.
        let fused_ok = lookup_rknpu2_matvec_blob(rows, cols, cols, RKNPU2_INT8_MODE).is_some();
        let proj_slices = crate::drivers::rknpu::int8_plan::plan_qkv_exact_3core_slices(
            q_rows,
            k_rows,
            v_rows,
            cols,
            cols,
            blob_shapes,
            RKNPU2_INT8_MODE,
            RKNPU2_SINGLE_TASK_MAX_ROWS,
        );
        if !fused_ok || proj_slices.is_none() {
            continue;
        }
        let balanced_slices = crate::drivers::rknpu::int8_plan::plan_qkv_balanced_3core_slices(
            rows,
            cols,
            cols,
            blob_shapes,
            RKNPU2_INT8_MODE,
            RKNPU2_SINGLE_TASK_MAX_ROWS,
        );

        // One deterministic fixture per geometry, shared by every route and
        // repeat: TILED weights + row-major input + the CPU int32 reference.
        let n = rows * cols;
        let mut weights: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
        let mut input: alloc::vec::Vec<i8> = alloc::vec::Vec::new();
        let mut reference: alloc::vec::Vec<i32> = alloc::vec::Vec::new();
        if weights.try_reserve_exact(n).is_err()
            || input.try_reserve_exact(cols).is_err()
            || reference.try_reserve_exact(rows).is_err()
        {
            continue;
        }
        weights.resize(n, 0);
        input.resize(cols, 0);
        reference.resize(rows, 0);
        for r in 0..rows {
            let mut acc = 0i32;
            for c in 0..cols {
                let w = selftest_w(r, c);
                weights[selftest_tiled_index(r, c, cols)] = w;
                acc += i32::from(w) * i32::from(selftest_x(c));
            }
            reference[r] = acc;
        }
        for (c, slot) in input.iter_mut().enumerate() {
            *slot = selftest_x(c);
        }

        for repeat in 0..repeats {
            // Route single: force BOTH grouped routes off so the fused blob
            // dispatches as one single-task submit on one core (deterministic
            // even if a future blob table tiles an equal 3-way split).
            set_rknpu2_int8_3core_enabled(false);
            let (r_single, out_single) =
                int8_group_sweep_route(base, caps, rows, cols, &weights, &input, &reference, None);
            // Grouped routes: arm both toggles for the sweep's own dispatch
            // (the driver path honours RKNPU2_INT8_3CORE_DISABLED; the QKV
            // group flag gates only the engine call site, but is set here so
            // the invariant "grouped route active during these dispatches"
            // holds for both flags and any future driver-side gate).  Re-arm
            // before EACH grouped route: a failed grouped submit trips the
            // dispatcher's fail-safe (`RKNPU2_INT8_3CORE_DISABLED` = true for
            // the rest of the boot), which would otherwise silently degrade
            // the NEXT grouped route to the sequential path and report a
            // misleading PASS.
            set_rknpu2_int8_3core_enabled(true);
            set_rknpu2_int8_qkv_group_enabled(true);
            let (r_proj, out_proj) = int8_group_sweep_route(
                base,
                caps,
                rows,
                cols,
                &weights,
                &input,
                &reference,
                proj_slices,
            );
            set_rknpu2_int8_3core_enabled(true);
            set_rknpu2_int8_qkv_group_enabled(true);
            let (r_bal, out_bal) = match balanced_slices {
                Some(slices) => int8_group_sweep_route(
                    base,
                    caps,
                    rows,
                    cols,
                    &weights,
                    &input,
                    &reference,
                    Some(slices),
                ),
                None => (Int8GroupRouteResult::skipped(), alloc::vec::Vec::new()),
            };
            // Cross-route bit-identity: a grouped route must reproduce the
            // single-core route's accumulators EXACTLY (same staged weights,
            // same input, row-independent compute).
            let mut xroute_first_diff = usize::MAX;
            let xroute_compared = r_single.ran && !r_single.dispatch_err;
            if xroute_compared {
                for other in [&out_proj, &out_bal] {
                    if other.len() != out_single.len() {
                        continue;
                    }
                    for (i, (&a, &b)) in out_single.iter().zip(other.iter()).enumerate() {
                        if a != b {
                            xroute_first_diff = i;
                            break;
                        }
                    }
                    if xroute_first_diff != usize::MAX {
                        break;
                    }
                }
            }
            res.entries.push(Int8GroupSweepEntry {
                name,
                rows,
                cols,
                q_rows,
                k_rows,
                v_rows,
                repeat,
                routes: [r_single, r_proj, r_bal],
                xroute_first_diff,
                xroute_compared,
                patch_rejects_after: rknpu2_int8_group_patch_rejects(),
            });
        }
    }

    set_rknpu2_int8_3core_enabled(saved_3core);
    set_rknpu2_int8_qkv_group_enabled(saved_group);
    res
}

// ---------------------------------------------------------------------------
// INT8 conv2d self-test — bit-exact NPU-vs-CPU proof for the CNN path
// ---------------------------------------------------------------------------
//
// DRAM layout contracts for the direct-conv blob — mirror the doc comment on
// `gen_conv2d_int8` in `tools/rknpu_int8_gen/vendor/npu_matmul.c`; keep them
// in sync.  History: the 2026-08-21 first guess (32-channel atoms, W*32 line
// stride) failed `npu conv2d-selftest` on silicon; `npu conv2d-probe`
// (2026-10-16) plus Mesa Rocket's working generator resolved the layouts
// below.  `npu conv2d-sweep` is the bit-exact gate for the remaining
// register uncertainties (feature_grains, surface stride).

/// Feature atom: 16 int8 channels per 16-byte pixel atom (Rocket
/// `FEATURE_ATOMIC_SIZE`; BOARD-RESOLVED via the line-stride row-cap symptom).
pub const CONV_FEATURE_ATOM: usize = 16;

/// Byte offset of int8 input element (c, h, w) in the feature cube —
/// 16-channel atom planes: `pos = (c/16)*H*W*16 + (h*W + w)*16 + (c%16)`.
#[inline]
pub fn conv_feature_offset(c: usize, h: usize, w: usize, height: usize, width: usize) -> usize {
    let a = CONV_FEATURE_ATOM;
    (c / a) * height * width * a + (h * width + w) * a + (c % a)
}

/// Byte offset of int8 weight element (k, c, ky, kx) — Rocket
/// `rkt_fill_weights` order: 32-kernel group, 32-channel group, tap, then a
/// 32x32 (kernel-major, channel-minor) tile:
/// `dst = (k/32)*(ceil(Cin/32)*K*K*1024) + (c/32)*(K*K*1024)
///      + (ky*K+kx)*1024 + (k%32)*32 + (c%32)`.
/// Identical to the first guess for Cin <= 32 (confirmed by the probe's
/// centre-tap response); the group order differs only for Cin > 32.
#[inline]
pub fn conv_weight_offset(
    k: usize,
    c: usize,
    ky: usize,
    kx: usize,
    ksize: usize,
    cin: usize,
) -> usize {
    let taps = ksize * ksize;
    let cin_groups = cin.div_ceil(32);
    (k / 32) * (cin_groups * taps * 1024)
        + (c / 32) * (taps * 1024)
        + (ky * ksize + kx) * 1024
        + (k % 32) * 32
        + (c % 32)
}

/// BOARD-RESOLVED (2026-10-16, `npu conv2d-probe`): the DPU writes int32
/// output in 16-byte atoms — 4 channels per pixel, pixels 16 B apart; one
/// surface (4 channels) is `H*W*16` bytes:
/// `pos(c,h,w) = (c/4)*H*W*16 + (h*W + w)*16 + (c%4)*4`.
#[inline]
pub fn conv_out_offset(c: usize, h: usize, w: usize, height: usize, width: usize) -> usize {
    (c / 4) * height * width * 16 + (h * width + w) * 16 + (c % 4) * 4
}

/// Depthwise output: BOARD-DECODED 2026-10-16/17/18 (`npu conv2d-probe … dw`
/// + `dwconv2d-sweep` rounds 1-3).  The DW path writes a 32-byte atom per
///   pixel (8 channel slots, upper 4 zero) and one 16 KiB surface carries only
///   H/2 rows at that pitch.  With the doubled DPU channel count (Rocket
///   recipe — without it rows H/2.. are never emitted at all, round 2) the
///   engine runs TWO sweeps: sweep 1 = rows 0..H/2-1 of every 4-channel
///   group, surfaces packed contiguously at 16 KiB (`dst_surf_stride = H*W`);
///   sweep 2 = rows H/2..H-1 of every group, starting at `base + SURFACE_ADD`.
///   The blob bakes `SURFACE_ADD` = the sweep-1 span ((C/4) x 16 KiB), so the
///   cube is one contiguous 2C/4-surface block:
///   `pos(c,h,w) = (h<H/2 ? 0 : (C/4)*(H/2)*W*32) + (c/4)*(H/2)*W*32
///             + ((h%(H/2))*W + w)*32 + (c%4)*4`.
///   Round-3 proof: delta probe at input h=20 returned the tap response at
///   exactly the sweep-2 positions with correct values, and the old reader's
///   `first_bad=(0,16,0)` read got=-28 — precisely channel 4's out(0,0), i.e.
///   sweep-1 surface k holds GROUP k (not pixel-interleaved pairs).
///   BOARD-PROVEN 2026-10-18 (round 4): `npu dwconv2d-sweep` baseline PASS,
///   bit-exact vs `dwconv2d_int8_cpu_ref`.  Verified for C = 32 (the only
///   bundled geometry); the (C/4)-surfaces-per-sweep law is unverified for
///   other channel counts.
#[inline]
pub fn conv_dw_out_offset(
    c: usize,
    h: usize,
    w: usize,
    height: usize,
    width: usize,
    channels: usize,
) -> usize {
    let half = height / 2;
    let half_surface = half * width * 32;
    let sweep2_base = (channels / 4) * half_surface;
    (if h < half { 0 } else { sweep2_base })
        + (c / 4) * half_surface
        + ((h % half) * width + w) * 32
        + (c % 4) * 4
}

/// Rewrite the VALUE field of every regcmd op whose register matches an
/// override: op = target<<48 | value<<16 | reg.  Register 0 never matches.
/// Shared by the conv selftest/sweep/probe so one flash can test several
/// register hypotheses against the bit-exact reference.
#[cfg(feature = "soc-rk3588")]
pub fn apply_regcmd_overrides(regcmd: &mut [u8], overrides: &[(u16, u32)]) {
    for chunk in regcmd.chunks_exact_mut(8) {
        let op = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let reg = (op & 0xFFFF) as u16;
        if reg == 0 {
            continue;
        }
        if let Some(&(_, v)) = overrides.iter().find(|(r, _)| *r == reg) {
            let n = (op & !(0xFFFF_FFFFu64 << 16)) | (u64::from(v) << 16);
            chunk.copy_from_slice(&n.to_le_bytes());
        }
    }
}

/// Byte offset of int8 DEPTHWISE weight element (c, ky, kx) — Rocket
/// `rkt_fill_weights` with `depthwise`: one kernel, channel groups of 64,
/// tap-major inside a group, channel-minor:
/// `dst = (c/64)*(K*K*64) + (ky*K+kx)*min(C,64) + (c%64)`.
#[inline]
pub fn conv_dw_weight_offset(c: usize, ky: usize, kx: usize, ksize: usize, cin: usize) -> usize {
    let inner = cin.min(64);
    (c / 64) * (ksize * ksize * 64) + (ky * ksize + kx) * inner + (c % 64)
}

/// Scalar CPU int8 depthwise conv2d reference (groups == C, stride 1, zero
/// padding, i32 accumulate) — the bit-exact baseline for
/// `npu_dwconv2d_selftest`.  Logical layouts: `x[c][h][w]`,
/// `w[c][ky][kx]` at `(c*K + ky)*K + kx`, output `[c][h][w]`.
pub fn dwconv2d_int8_cpu_ref(
    x: &[i8],
    w: &[i8],
    height: usize,
    width: usize,
    channels: usize,
    ksize: usize,
    pad: usize,
) -> alloc::vec::Vec<i32> {
    let mut out = alloc::vec![0i32; channels * height * width];
    for c in 0..channels {
        for h in 0..height {
            for ow in 0..width {
                let mut acc = 0i32;
                for ky in 0..ksize {
                    for kx in 0..ksize {
                        let Some(ih) = (h + ky).checked_sub(pad) else {
                            continue;
                        };
                        let Some(iw) = (ow + kx).checked_sub(pad) else {
                            continue;
                        };
                        if ih >= height || iw >= width {
                            continue;
                        }
                        acc += i32::from(x[(c * height + ih) * width + iw])
                            * i32::from(w[(c * ksize + ky) * ksize + kx]);
                    }
                }
                out[(c * height + h) * width + ow] = acc;
            }
        }
    }
    out
}

/// Scalar CPU int8 conv2d reference (stride 1, zero padding, i32
/// accumulate) — the bit-exact comparison baseline for
/// `npu_conv2d_selftest`.  Uses LOGICAL layouts, not the DMA layouts:
/// `x[ci][h][w]` at `(ci*H + h)*W + w`, `w[co][ci][ky][kx]` at
/// `((co*Cin + ci)*K + ky)*K + kx`, output `[co][h][w]` same as input.
/// Packing into the DMA layout is a separate step (`conv_*_offset`).
/// Integer arithmetic is exact — no tolerances.
pub fn conv2d_int8_cpu_ref(
    x: &[i8],
    w: &[i8],
    height: usize,
    width: usize,
    cin: usize,
    cout: usize,
    ksize: usize,
    pad: usize,
) -> alloc::vec::Vec<i32> {
    let mut out = alloc::vec![0i32; cout * height * width];
    for co in 0..cout {
        for h in 0..height {
            for ow in 0..width {
                let mut acc = 0i32;
                for ci in 0..cin {
                    for ky in 0..ksize {
                        for kx in 0..ksize {
                            // Zero padding: out-of-range taps contribute 0.
                            let Some(ih) = (h + ky).checked_sub(pad) else {
                                continue;
                            };
                            let Some(iw) = (ow + kx).checked_sub(pad) else {
                                continue;
                            };
                            if ih >= height || iw >= width {
                                continue;
                            }
                            acc += i32::from(x[(ci * height + ih) * width + iw])
                                * i32::from(w[((co * cin + ci) * ksize + ky) * ksize + kx]);
                        }
                    }
                }
                out[(co * height + h) * width + ow] = acc;
            }
        }
    }
    out
}

/// Result returned by `npu_conv2d_selftest` — mirrors `SelftestResult`
/// conventions, with the first mismatch reported as a (c, h, w) coordinate
/// so a layout stride error is directly visible in the console output.
#[derive(Clone, Copy)]
pub struct ConvSelftestResult {
    /// `true` when running on rk3588 silicon AND a matching conv blob with
    /// known patch offsets was found — i.e. the dispatch was attempted.
    pub ran: bool,
    /// `true` when every output element matched the CPU int32 reference.
    pub passed: bool,
    /// Number of (c,h,w) output elements that differed from the reference.
    pub mismatches: usize,
    /// Coordinates of the first mismatched element (0,0,0 when none).
    pub first_bad_c: usize,
    pub first_bad_h: usize,
    pub first_bad_w: usize,
    /// CPU-reference value at the first mismatch (0 when no mismatch).
    pub first_expected: i32,
    /// NPU output value at the first mismatch (0 when no mismatch).
    pub first_got: i32,
    /// `true` when the run never produced comparable output: allocation
    /// failure or NPU dispatch error (timeout / mailbox).  Distinguishes
    /// "couldn't run" from "ran and computed wrong values".
    pub dispatch_err: bool,
    /// CNTVCT ticks spent in the dispatch (sync + submit + completion poll
    /// + readback) — excludes fixture build and the CPU reference.
    pub npu_ticks: u64,
    /// Output words written beyond the logical cube (bounds-overrun
    /// detector; the 2026-08 blob wrote 3x past its buffer).
    pub overrun_words: usize,
    /// Depthwise only: words the DPU wrote into the doubled-channel region
    /// (channels C..2C) — expected hardware behaviour, reported for the
    /// buffer-sizing contract, not a failure.
    pub extra_words: usize,
}

/// Run a known 32×32×32→32 int8 3×3 (stride 1, pad 1) conv2d on the NPU and
/// compare every output element to the CPU int32 reference.  Bit-exact.
/// Requires a bundled mode-2 conv blob for the exact geometry
/// (`assets/rknpu_conv/conv32x32xc32x32k3_m2.rknnblob`); without one the
/// result is `ran=false` (CLI prints SKIPPED).
///
/// Like `npu_int8_selftest_geometry` this runs against a DIRECT
/// `Rk3588sNpu` on real silicon (the global backend stays `Stub` there —
/// see `runtime_probe_available`), and only runs POST-BOOT.
#[cfg(feature = "soc-rk3588")]
pub fn npu_conv2d_selftest() -> ConvSelftestResult {
    npu_conv2d_selftest_with(&[])
}

/// One register-hypothesis entry for `npu conv2d-sweep`: a name plus the
/// regcmd overrides applied on top of the bundled blob.
#[cfg(feature = "soc-rk3588")]
pub struct ConvSweepVariant {
    pub name: &'static [u8],
    pub overrides: &'static [(u16, u32)],
}

/// `npu conv2d-sweep` table.  Baseline = the regenerated blob as bundled;
/// the other rows isolate the registers Rocket and our proven matmul law
/// disagree on (feature_grains) or that no probe has pinned (16-channel
/// surface stride, pad value encoding, CBUF data banks).  Register ids per
/// npu_hw.h: 0x1010 CNA_CONV_CON2 (grains<<4), 0x1040 CBUF_CON0
/// (weight_bank<<4|data_bank), 0x1080 CNA_DMA_CON2 (surf stride),
/// 0x1184 CNA_PAD_CON1.  Values are for the 32x32x32->32 k3 geometry.
#[cfg(feature = "soc-rk3588")]
pub const CONV_SWEEP_VARIANTS: &[ConvSweepVariant] = &[
    // Board verdict 2026-10-16 (Orange Pi 5B): baseline PASS bit-exact;
    // grains 33 PASS (any value >= H), data_bank 2 PASS; grains=2 FAIL,
    // every other surface stride FAIL, pad_con1=0xffff8080 FAIL.  The
    // failing rows were dropped; the passing alternates stay as regression
    // witnesses for the "law, not magic number" claims.
    ConvSweepVariant {
        name: b"baseline(rocket grains=52,surf=896)",
        overrides: &[],
    },
    ConvSweepVariant {
        name: b"grains=33(H+1)",
        overrides: &[(0x1010, 33 << 4)],
    },
    ConvSweepVariant {
        name: b"data_bank=2",
        overrides: &[(0x1040, (10 << 4) | 2)],
    },
];

/// `npu dwconv2d-sweep` table.  BOARD-PROVEN 2026-10-18 (DigiCyst, round 4):
/// baseline **PASS bit-exact**, mismatches=0 overrun=0, 227 µs.  The decode
/// chain: rounds 1-3 + `npu conv2d-probe … dw` established that the
/// doubled-channel blob is correct and the only bug was SURFACE_ADD
/// (0x40C0), which is the sweep-2 base offset, not a pair stride — halved
/// to the sweep-1 span in the regenerated blob, and `conv_dw_out_offset`
/// reads the two-sweep layout.  Round-3 verdicts: cube_w*2 / cube_h*2 HANG
/// the DPU (3 s DISPATCH-ERR, same class as Rocket's size_e=3) — never
/// re-add; qd_en is a no-op for this path (round-1 identical result
/// with/without).  The table keeps just the baseline as the regression
/// witness; a FAIL here after a known-good flash means the blob on the
/// image is stale (old SURFACE_ADD → rows 16..31 read poison and
/// `extra=32768` reappears).
#[cfg(feature = "soc-rk3588")]
pub const DWCONV_SWEEP_VARIANTS: &[ConvSweepVariant] = &[ConvSweepVariant {
    name: b"baseline(ch=64,surf_add=sweep1-span)",
    overrides: &[],
}];

/// Selftest core with runtime regcmd overrides (see `apply_regcmd_overrides`).
#[cfg(feature = "soc-rk3588")]
pub fn npu_conv2d_selftest_with(overrides: &[(u16, u32)]) -> ConvSelftestResult {
    const W: usize = 32;
    const H: usize = 32;
    const CIN: usize = 32;
    const COUT: usize = 32;
    const K: usize = 3;
    const PAD: usize = 1;
    let mut res = ConvSelftestResult {
        ran: false,
        passed: false,
        mismatches: 0,
        first_bad_c: 0,
        first_bad_h: 0,
        first_bad_w: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
        overrun_words: 0,
        extra_words: 0,
    };
    let total = COUT * H * W;

    // Known deterministic vectors.  Small ranges (x ∈ [-6,6], w ∈ [-4,4])
    // so no accumulator stress — the point is layout validation.
    let x_at = |c: usize, h: usize, w: usize| (((c + 3 * h + 5 * w) % 13) as i32 - 6) as i8;
    let w_at = |co: usize, ci: usize, ky: usize, kx: usize| {
        (((co + 2 * ci + 3 * ky + kx) % 9) as i32 - 4) as i8
    };

    // CPU reference over logical-layout vectors (see conv2d_int8_cpu_ref).
    let mut x_log = alloc::vec![0i8; CIN * H * W];
    for c in 0..CIN {
        for h in 0..H {
            for w in 0..W {
                x_log[(c * H + h) * W + w] = x_at(c, h, w);
            }
        }
    }
    let mut w_log = alloc::vec![0i8; COUT * CIN * K * K];
    for co in 0..COUT {
        for ci in 0..CIN {
            for ky in 0..K {
                for kx in 0..K {
                    w_log[((co * CIN + ci) * K + ky) * K + kx] = w_at(co, ci, ky, kx);
                }
            }
        }
    }
    let expected = conv2d_int8_cpu_ref(&x_log, &w_log, H, W, CIN, COUT, K, PAD);

    let (base, _caps) = Rk3588sNpu::new().rk3588_base_caps();
    // Exact geometry + mode match, and known patch offsets — fail closed to
    // SKIPPED (ran=false) otherwise, same convention as the int4 selftest.
    let Some(blob) = lookup_rknpu2_conv_blob(W, H, CIN, COUT, K, RKNPU2_INT8_MODE, false) else {
        return res;
    };
    if !blob.has_patch_offsets() {
        return res;
    }
    res.ran = true;

    // DMA staging: regcmd scratch + packed feature cube + packed weights +
    // output cube (Cout*H*W int32, rounded up to 16 bytes).
    // 4x the logical footprint, poisoned: a wrong surface stride must be
    // caught (`overrun_words`) rather than corrupt whatever DMA memory follows.
    let out_bytes = ((COUT * H * W * core::mem::size_of::<i32>() + 15) & !15) * 4;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(blob.regcmd.len()),
        crate::drivers::rknpu::mem::alloc_coherent(CIN * H * W),
        crate::drivers::rknpu::mem::alloc_coherent(COUT * K * K * CIN),
        crate::drivers::rknpu::mem::alloc_coherent(out_bytes),
    ) else {
        res.dispatch_err = true;
        res.mismatches = total;
        return res;
    };

    // Pack the known vectors into the (TUNE) DMA layouts.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    for c in 0..CIN {
        for h in 0..H {
            for w in 0..W {
                input_buf[conv_feature_offset(c, h, w, H, W)] = x_at(c, h, w) as u8;
            }
        }
    }
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    for co in 0..COUT {
        for ci in 0..CIN {
            for ky in 0..K {
                for kx in 0..K {
                    weights_buf[conv_weight_offset(co, ci, ky, kx, K, CIN)] =
                        w_at(co, ci, ky, kx) as u8;
                }
            }
        }
    }
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    if blob.regcmd.len() > regcmd_buf.len() {
        res.dispatch_err = true;
        res.mismatches = total;
        return res;
    }
    regcmd_buf[..blob.regcmd.len()].copy_from_slice(blob.regcmd);

    let input_pa = dma_input.iova();
    let weight_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    if patch_conv_blob_addrs(regcmd_buf, blob, input_pa, weight_pa, output_pa).is_err() {
        res.dispatch_err = true;
        res.mismatches = total;
        return res;
    }
    apply_regcmd_overrides(&mut regcmd_buf[..blob.regcmd.len()], overrides);
    {
        let out_w = unsafe { core::slice::from_raw_parts_mut(dma_output.va(), dma_output.len()) };
        out_w.fill(0xA5);
    }

    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    dma_output.sync_to_device();
    dma_regcmd.sync_to_device();
    // Same one-shot clock/reset policy as the matvec dispatchers (see
    // rknpu_run_llm_int8_matvec); any dispatch error re-arms the reset.
    ensure_npu_clock_once();
    ensure_npu_reset_once();

    let t0 = crate::arch::aarch64::counter_value();
    let dispatch = crate::drivers::rknpu::job::submit_and_wait(
        base,
        &regcmd_buf[..blob.regcmd.len()],
        scratch_pa,
        input_pa,
        256,
    );
    let ok = matches!(dispatch, Ok(raw) if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK != 0);
    if !ok {
        // Timeout / mailbox failure: mirror the GPL recovery — the next
        // dispatch pulses a fresh reset before submitting.
        rearm_npu_reset();
        res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
        res.dispatch_err = true;
        res.mismatches = total;
        res.first_expected = expected[0];
        return res;
    }
    dma_output.sync_from_device();
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);

    // Unpack via the (TUNE) output-cube layout; bit-exact compare.
    let out_buf = unsafe { core::slice::from_raw_parts(dma_output.va(), dma_output.len()) };
    let mut mism = 0usize;
    for c in 0..COUT {
        for h in 0..H {
            for w in 0..W {
                let off = conv_out_offset(c, h, w, H, W);
                let got = i32::from_le_bytes([
                    out_buf[off],
                    out_buf[off + 1],
                    out_buf[off + 2],
                    out_buf[off + 3],
                ]);
                let exp = expected[(c * H + h) * W + w];
                if got != exp {
                    if mism == 0 {
                        res.first_bad_c = c;
                        res.first_bad_h = h;
                        res.first_bad_w = w;
                        res.first_expected = exp;
                        res.first_got = got;
                    }
                    mism += 1;
                }
            }
        }
    }
    // Any non-poison word beyond the logical 128 KiB cube = the blob wrote
    // out of bounds (the pre-fix blob reached 400 KiB).
    let logical_words = COUT * H * W;
    res.overrun_words = out_buf[logical_words * 4..]
        .chunks_exact(4)
        .filter(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) != 0xA5A5_A5A5)
        .count();
    res.mismatches = mism;
    res.passed = mism == 0 && res.overrun_words == 0;
    res
}

/// Depthwise twin of `npu_conv2d_selftest_with`: 32x32, C=32, 3x3, pad 1,
/// groups == C, against `dwconv2d_int8_cpu_ref`.  Uses the `dwconv…` blob
/// (Rocket depthwise deltas on the board-proven dense programming); the DPU
/// is told 64 channels (Rocket doubles C <= 32) because the DW engine emits
/// rows H/2..H-1 only as the doubled channels' surfaces (round 2/3 decode —
/// see `conv_dw_out_offset`).  The logical footprint is therefore 2x the
/// dense cube (256 KiB, contiguous once SURFACE_ADD = the sweep-1 span);
/// non-poison words in the NEXT 256 KiB band are reported as `extra_words`
/// (not a failure) — that band is exactly where a STALE pre-2026-10-18 blob
/// (SURFACE_ADD = 256 KiB) puts sweep 2, so extra=32768 with rows 16..31
/// all-poison means the flashed image carries the old blob.
#[cfg(feature = "soc-rk3588")]
pub fn npu_dwconv2d_selftest_with(overrides: &[(u16, u32)]) -> ConvSelftestResult {
    const W: usize = 32;
    const H: usize = 32;
    const CIN: usize = 32;
    const COUT: usize = 32;
    const K: usize = 3;
    const PAD: usize = 1;
    let mut res = ConvSelftestResult {
        ran: false,
        passed: false,
        mismatches: 0,
        first_bad_c: 0,
        first_bad_h: 0,
        first_bad_w: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
        overrun_words: 0,
        extra_words: 0,
    };
    let total = COUT * H * W;

    // Known deterministic vectors.  Small ranges (x ∈ [-6,6], w ∈ [-4,4])
    // so no accumulator stress — the point is layout validation.
    let x_at = |c: usize, h: usize, w: usize| (((c + 3 * h + 5 * w) % 13) as i32 - 6) as i8;
    let w_at = |c: usize, ky: usize, kx: usize| (((c + 3 * ky + kx) % 9) as i32 - 4) as i8;

    // CPU reference over logical-layout vectors (see conv2d_int8_cpu_ref).
    let mut x_log = alloc::vec![0i8; CIN * H * W];
    for c in 0..CIN {
        for h in 0..H {
            for w in 0..W {
                x_log[(c * H + h) * W + w] = x_at(c, h, w);
            }
        }
    }
    let mut w_log = alloc::vec![0i8; CIN * K * K];
    for c in 0..CIN {
        for ky in 0..K {
            for kx in 0..K {
                w_log[(c * K + ky) * K + kx] = w_at(c, ky, kx);
            }
        }
    }
    let expected = dwconv2d_int8_cpu_ref(&x_log, &w_log, H, W, CIN, K, PAD);

    let (base, _caps) = Rk3588sNpu::new().rk3588_base_caps();
    // Exact geometry + mode match, and known patch offsets — fail closed to
    // SKIPPED (ran=false) otherwise, same convention as the int4 selftest.
    let Some(blob) = lookup_rknpu2_conv_blob(W, H, CIN, COUT, K, RKNPU2_INT8_MODE, true) else {
        return res;
    };
    if !blob.has_patch_offsets() {
        return res;
    }
    res.ran = true;

    // DMA staging: regcmd scratch + packed feature cube + packed weights +
    // output cube (Cout*H*W int32, rounded up to 16 bytes).
    // Depthwise footprint is 2x the dense cube (32 B pixel atoms, two
    // sweeps): 256 KiB here.  Allocate 4x that, poisoned: writes in
    // [footprint, 2*footprint) are `extra_words` (the stale-blob detector,
    // see the fn doc), anything beyond is an overrun (fail).
    let out_bytes = ((COUT * H * W * core::mem::size_of::<i32>() + 15) & !15) * 8;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(blob.regcmd.len()),
        crate::drivers::rknpu::mem::alloc_coherent(CIN * H * W),
        crate::drivers::rknpu::mem::alloc_coherent(K * K * CIN),
        crate::drivers::rknpu::mem::alloc_coherent(out_bytes),
    ) else {
        res.dispatch_err = true;
        res.mismatches = total;
        return res;
    };

    // Pack the known vectors into the (TUNE) DMA layouts.
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    for c in 0..CIN {
        for h in 0..H {
            for w in 0..W {
                input_buf[conv_feature_offset(c, h, w, H, W)] = x_at(c, h, w) as u8;
            }
        }
    }
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    for c in 0..CIN {
        for ky in 0..K {
            for kx in 0..K {
                weights_buf[conv_dw_weight_offset(c, ky, kx, K, CIN)] = w_at(c, ky, kx) as u8;
            }
        }
    }
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    if blob.regcmd.len() > regcmd_buf.len() {
        res.dispatch_err = true;
        res.mismatches = total;
        return res;
    }
    regcmd_buf[..blob.regcmd.len()].copy_from_slice(blob.regcmd);

    let input_pa = dma_input.iova();
    let weight_pa = dma_weights.iova();
    let output_pa = dma_output.iova();
    let scratch_pa = dma_regcmd.iova();
    if patch_conv_blob_addrs(regcmd_buf, blob, input_pa, weight_pa, output_pa).is_err() {
        res.dispatch_err = true;
        res.mismatches = total;
        return res;
    }
    apply_regcmd_overrides(&mut regcmd_buf[..blob.regcmd.len()], overrides);
    {
        let out_w = unsafe { core::slice::from_raw_parts_mut(dma_output.va(), dma_output.len()) };
        out_w.fill(0xA5);
    }

    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    dma_output.sync_to_device();
    dma_regcmd.sync_to_device();
    // Same one-shot clock/reset policy as the matvec dispatchers (see
    // rknpu_run_llm_int8_matvec); any dispatch error re-arms the reset.
    ensure_npu_clock_once();
    ensure_npu_reset_once();

    let t0 = crate::arch::aarch64::counter_value();
    let dispatch = crate::drivers::rknpu::job::submit_and_wait(
        base,
        &regcmd_buf[..blob.regcmd.len()],
        scratch_pa,
        input_pa,
        256,
    );
    let ok = matches!(dispatch, Ok(raw) if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK != 0);
    if !ok {
        // Timeout / mailbox failure: mirror the GPL recovery — the next
        // dispatch pulses a fresh reset before submitting.
        rearm_npu_reset();
        res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
        res.dispatch_err = true;
        res.mismatches = total;
        res.first_expected = expected[0];
        return res;
    }
    dma_output.sync_from_device();
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);

    // Unpack via the (TUNE) output-cube layout; bit-exact compare.
    let out_buf = unsafe { core::slice::from_raw_parts(dma_output.va(), dma_output.len()) };
    let mut mism = 0usize;
    for c in 0..COUT {
        for h in 0..H {
            for w in 0..W {
                let off = conv_dw_out_offset(c, h, w, H, W, COUT);
                let got = i32::from_le_bytes([
                    out_buf[off],
                    out_buf[off + 1],
                    out_buf[off + 2],
                    out_buf[off + 3],
                ]);
                let exp = expected[(c * H + h) * W + w];
                if got != exp {
                    if mism == 0 {
                        res.first_bad_c = c;
                        res.first_bad_h = h;
                        res.first_bad_w = w;
                        res.first_expected = exp;
                        res.first_got = got;
                    }
                    mism += 1;
                }
            }
        }
    }
    // Any non-poison word beyond the logical 128 KiB cube = the blob wrote
    // out of bounds (the pre-fix blob reached 400 KiB).
    let logical_words = COUT * H * W;
    let non_poison = |bytes: &[u8]| {
        bytes
            .chunks_exact(4)
            .filter(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]) != 0xA5A5_A5A5)
            .count()
    };
    // 32 B pixel atoms: the logical footprint is 8 bytes per logical word.
    res.extra_words = non_poison(&out_buf[logical_words * 8..logical_words * 16]);
    res.overrun_words = non_poison(&out_buf[logical_words * 16..]);
    res.mismatches = mism;
    res.passed = mism == 0 && res.overrun_words == 0;
    res
}

/// Probe-only feature packer: `atom`-channel planes, `atom` bytes per pixel
/// (`atom` = 32 reproduces `conv_feature_offset`; 16 is Mesa Rocket's int8
/// feature atom).
#[cfg(feature = "soc-rk3588")]
fn probe_feat_off(atom: usize, c: usize, h: usize, w: usize) -> usize {
    (c / atom) * 32 * 32 * atom + (h * 32 + w) * atom + (c % atom)
}

/// Layout probe for the 32x32x32→32 3x3 conv blob (2026-10-16, after
/// `npu conv2d-selftest` FAILed on silicon with first_bad=(0,0,0)
/// expected=18 got=-38 — the NPU ran but the first-guess DMA layouts are
/// wrong).  A single-pixel delta input (x[ci][h][w] = 1, everything else 0)
/// and one output channel `co` with tap weights `1 + ky*3 + kx` (every
/// other channel's weights 0) makes the logical output exactly nine
/// nonzero values: `out[co][h+1-ky][w+1-kx] = 1 + ky*3 + kx` (pad 1).
/// Returns the raw output buffer as little-endian i32 words so the caller
/// can print WHERE those nine values landed — that decodes the output
/// layout (and, through which taps appear, the weight layout) directly
/// instead of guessing from a mismatch count.  Input/weights are packed with
/// the current TUNE helpers; a wrong feature layout shows up as a shifted,
/// missing or duplicated delta response.  Returns `None` when no blob is
/// bundled / the dispatch failed.
#[cfg(feature = "soc-rk3588")]
pub fn npu_conv2d_probe(
    ci: usize,
    dh: usize,
    dw: usize,
    co: usize,
    mode: u32,
    atom: usize,
    overrides: &[(u16, u32)],
    depthwise: bool,
) -> Option<alloc::vec::Vec<i32>> {
    const W: usize = 32;
    const H: usize = 32;
    const CIN: usize = 32;
    const COUT: usize = 32;
    const K: usize = 3;
    if ci >= CIN || dh >= H || dw >= W || co >= COUT {
        return None;
    }
    let (base, _caps) = Rk3588sNpu::new().rk3588_base_caps();
    let blob = lookup_rknpu2_conv_blob(W, H, CIN, COUT, K, RKNPU2_INT8_MODE, depthwise)?;
    if !blob.has_patch_offsets() {
        return None;
    }
    // 4x the logical output size: a surface stride that overshoots must be
    // caught as poison-overwritten words, not as silent corruption of
    // whatever DMA memory follows the buffer.
    let out_bytes = ((COUT * H * W * core::mem::size_of::<i32>() + 15) & !15) * 4;
    let (Some(dma_regcmd), Some(dma_input), Some(dma_weights), Some(dma_output)) = (
        crate::drivers::rknpu::mem::alloc_coherent(blob.regcmd.len()),
        crate::drivers::rknpu::mem::alloc_coherent(CIN * H * W),
        crate::drivers::rknpu::mem::alloc_coherent(COUT * K * K * CIN),
        crate::drivers::rknpu::mem::alloc_coherent(out_bytes),
    ) else {
        return None;
    };
    let input_buf = unsafe { core::slice::from_raw_parts_mut(dma_input.va(), dma_input.len()) };
    input_buf.fill(0);
    // mode 0: delta input + taps 1..9 (default)   mode 1: zero input, zero weights
    // mode 2: zero input + taps                  mode 3: delta input, zero weights
    // mode 4: all-ones input (every channel), centre tap = 1 on (co,ci) only
    // mode 5: all-ones input, centre tap = c+1 on EVERY channel (diagonal for
    //         dense) — every output word should read its own channel number,
    //         which decodes the channel->surface mapping and pixel pitch at once
    // Modes 1-3 isolate WHERE the nonzero garbage seen in mode 0 comes from
    // (stale memory / pad value / input-offset conversion).
    if matches!(mode, 0 | 3) {
        input_buf[probe_feat_off(atom, ci, dh, dw)] = 1;
    }
    if matches!(mode, 4 | 5) {
        for c in 0..CIN {
            for h in 0..H {
                for w in 0..W {
                    input_buf[probe_feat_off(atom, c, h, w)] = 1;
                }
            }
        }
    }
    let weights_buf =
        unsafe { core::slice::from_raw_parts_mut(dma_weights.va(), dma_weights.len()) };
    weights_buf.fill(0);
    // Weight packer: dense (k, c, ky, kx) or depthwise (c, ky, kx); the dw
    // blob has one kernel, so `co` is ignored and taps live on channel `ci`.
    let woff = |k: usize, c: usize, ky: usize, kx: usize| {
        if depthwise {
            conv_dw_weight_offset(c, ky, kx, K, CIN)
        } else {
            conv_weight_offset(k, c, ky, kx, K, CIN)
        }
    };
    if matches!(mode, 0 | 2) {
        for ky in 0..K {
            for kx in 0..K {
                weights_buf[woff(co, ci, ky, kx)] = (1 + ky * 3 + kx) as u8;
            }
        }
    }
    if mode == 4 {
        weights_buf[woff(co, ci, 1, 1)] = 1;
    }
    if mode == 5 {
        for c in 0..CIN {
            weights_buf[woff(c, c, 1, 1)] = (c + 1) as u8;
        }
    }
    // Poison the output so words the NPU never writes are distinguishable
    // from a genuine zero result.
    let out_buf_w = unsafe { core::slice::from_raw_parts_mut(dma_output.va(), dma_output.len()) };
    out_buf_w.fill(0xA5);
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(dma_regcmd.va(), dma_regcmd.len()) };
    if blob.regcmd.len() > regcmd_buf.len() {
        return None;
    }
    regcmd_buf[..blob.regcmd.len()].copy_from_slice(blob.regcmd);
    let (input_pa, weight_pa, output_pa, scratch_pa) = (
        dma_input.iova(),
        dma_weights.iova(),
        dma_output.iova(),
        dma_regcmd.iova(),
    );
    if patch_conv_blob_addrs(regcmd_buf, blob, input_pa, weight_pa, output_pa).is_err() {
        return None;
    }
    apply_regcmd_overrides(&mut regcmd_buf[..blob.regcmd.len()], overrides);
    dma_input.sync_to_device();
    dma_weights.sync_to_device();
    dma_output.sync_to_device();
    dma_regcmd.sync_to_device();
    ensure_npu_clock_once();
    ensure_npu_reset_once();
    let dispatch = crate::drivers::rknpu::job::submit_and_wait(
        base,
        &regcmd_buf[..blob.regcmd.len()],
        scratch_pa,
        input_pa,
        256,
    );
    let ok = matches!(dispatch, Ok(raw) if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK != 0);
    if !ok {
        rearm_npu_reset();
        return None;
    }
    dma_output.sync_from_device();
    let out = unsafe { core::slice::from_raw_parts(dma_output.va(), dma_output.len()) };
    Some(
        out.chunks_exact(4)
            .map(|c| i32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect(),
    )
}

/// INT4 64×64 self-test — the ON-BOARD correctness gate for the open-source
/// int4 path.  Packs int4 weights (native (N/64,K/32,64,32), twos-low),
/// int4-packed activations, runs the NPU int4 matvec, and compares to a CPU
/// int32 reference.  The encoding is BOARD-RESOLVED (2026-08-20, bit-exact
/// PASS): proc_precision=6 + CORE qd_en=1 + in_precision=6 make the MAC an
/// INT4×INT4 engine — the generated "mode-11 (W4A8)" blob really computes
/// W4A4; int8 activations are misread as nibble pairs.  Never let an int4
/// blob reach the LLM hot path until this passes bit-exact, exactly like the
/// int8 bring-up.
#[cfg(feature = "soc-rk3588")]
fn npu_int4_selftest_with_packing_and_patch(
    packing: Int4SelftestPacking,
    reg_patch: Option<Int4RegcmdPatch>,
) -> SelftestResult {
    npu_int4_selftest_with_layout_packing_and_patch(
        Int4SelftestLayout::Tile32ColPair,
        packing,
        reg_patch,
    )
}

#[cfg(feature = "soc-rk3588")]
fn npu_int4_selftest_with_layout_packing_and_patch(
    layout: Int4SelftestLayout,
    packing: Int4SelftestPacking,
    reg_patch: Option<Int4RegcmdPatch>,
) -> SelftestResult {
    const R: usize = 64;
    const C: usize = 64;
    let mut res = SelftestResult {
        ran: false,
        passed: false,
        npu_id: live_npu_version().0,
        rows: R,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    // Needs the INT4 cap bit AND a bundled mode-11 blob for this geometry
    // (row_bytes = cols/2 for int4).
    if !int4_dispatch_precheck(caps.0, R, C, C / 2, RKNPU2_MATVEC_BLOBS) {
        return res; // ran=false: no int4 blob / cap — nothing to validate yet
    }
    res.ran = true;

    // int4 weights in [-8,7]; selftest_w is [-5,5] so it fits.  Pack two
    // candidate nibbles per byte at the tiled element index.  `int4-sweep`
    // iterates the plausible signed representation / nibble-order choices.
    let patched_weight_bytes = reg_patch
        .map(|p| p.weight_bytes_total as usize)
        .unwrap_or(0);
    let mut weights = alloc::vec![0u8; layout.storage_bytes(R, C).max(patched_weight_bytes)];
    for r in 0..R {
        for c in 0..C {
            store_int4_selftest_nibble(&mut weights, r, c, C, selftest_w(r, c), packing, layout);
        }
    }
    let mut input = alloc::vec![0i8; C];
    for (c, s) in input.iter_mut().enumerate() {
        *s = selftest_x(c);
    }
    let mut out = alloc::vec![0i32; R];
    let mut req = LlmInt4MatVecRequest {
        weights_int4: &weights,
        weights_dma: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        rows: R,
        cols: C,
        row_bytes: C / 2,
        output_int32: &mut out,
    };
    let mut row0 = 0i32;
    for c in 0..C {
        row0 += selftest_w(0, c) as i32 * selftest_x(c) as i32;
    }
    let t0 = crate::arch::aarch64::counter_value();
    let disp = rknpu_run_llm_int4_matvec_patched(base, caps, &mut req, reg_patch);
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if disp.is_err() {
        res.dispatch_err = true;
        res.mismatches = R;
        res.first_expected = row0;
        res.first_got = out[0];
        return res;
    }
    let mut mism = 0usize;
    for (r, &got) in out.iter().enumerate() {
        let mut acc = 0i32;
        for c in 0..C {
            acc += selftest_w(r, c) as i32 * selftest_x(c) as i32;
        }
        if acc != got {
            if mism == 0 {
                res.first_expected = acc;
                res.first_got = got;
            }
            mism += 1;
        }
    }
    res.mismatches = mism;
    res.passed = mism == 0;
    res
}

#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_selftest() -> SelftestResult {
    // BOARD-PROVEN 2026-08-20 (DigiCyst, bit-exact): the proc=6/qd_en=1 blob
    // is an INT4×INT4 engine — weights native (N/64,K/32,64,32) twos-low,
    // activations int4-packed even-low, CNA in_precision=6 (the exact vendor
    // type-10 capture CONV_CON1=0x360).  The W4A8 (int8-activation) contract
    // this test originally assumed is unreachable with the generated blob:
    // the activation fetch is nibble-granular whenever proc=6+qd_en=1.
    npu_int4_a4_case(6, true)
}

#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_sweep() -> alloc::vec::Vec<Int4SweepCaseResult> {
    let cases = [
        Int4SelftestPacking::TwosLow,
        Int4SelftestPacking::TwosHigh,
        Int4SelftestPacking::OffsetLow,
        Int4SelftestPacking::OffsetHigh,
    ];
    let mut out = alloc::vec::Vec::with_capacity(cases.len());
    for packing in cases {
        out.push(Int4SweepCaseResult {
            name: packing.name(),
            result: npu_int4_selftest_with_packing_and_patch(packing, None),
        });
    }
    out
}

#[cfg(feature = "soc-rk3588")]
pub const INT4_HW_SWEEP_CASES: [Int4HwSweepCase; 12] = [
    Int4HwSweepCase {
        p4: 1,
        dcomp_ctrl: 0,
        dcomp_regnum: 0,
        dcomp_amount0: 0,
    },
    Int4HwSweepCase {
        p4: 3,
        dcomp_ctrl: 0,
        dcomp_regnum: 0,
        dcomp_amount0: 0,
    },
    Int4HwSweepCase {
        p4: 7,
        dcomp_ctrl: 0,
        dcomp_regnum: 0,
        dcomp_amount0: 0,
    },
    Int4HwSweepCase {
        p4: 1,
        dcomp_ctrl: 1,
        dcomp_regnum: 1,
        dcomp_amount0: 2048,
    },
    Int4HwSweepCase {
        p4: 3,
        dcomp_ctrl: 1,
        dcomp_regnum: 1,
        dcomp_amount0: 2048,
    },
    Int4HwSweepCase {
        p4: 7,
        dcomp_ctrl: 1,
        dcomp_regnum: 1,
        dcomp_amount0: 2048,
    },
    Int4HwSweepCase {
        p4: 1,
        dcomp_ctrl: 1,
        dcomp_regnum: 1,
        dcomp_amount0: 32,
    },
    Int4HwSweepCase {
        p4: 3,
        dcomp_ctrl: 1,
        dcomp_regnum: 1,
        dcomp_amount0: 32,
    },
    Int4HwSweepCase {
        p4: 7,
        dcomp_ctrl: 1,
        dcomp_regnum: 1,
        dcomp_amount0: 32,
    },
    Int4HwSweepCase {
        p4: 1,
        dcomp_ctrl: 3,
        dcomp_regnum: 1,
        dcomp_amount0: 2048,
    },
    Int4HwSweepCase {
        p4: 3,
        dcomp_ctrl: 3,
        dcomp_regnum: 1,
        dcomp_amount0: 2048,
    },
    Int4HwSweepCase {
        p4: 7,
        dcomp_ctrl: 3,
        dcomp_regnum: 1,
        dcomp_amount0: 2048,
    },
];

#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_hw_probe(case: Int4HwSweepCase) -> Int4HwSweepCaseResult {
    const PACKINGS: [Int4SelftestPacking; 4] = [
        Int4SelftestPacking::TwosLow,
        Int4SelftestPacking::TwosHigh,
        Int4SelftestPacking::OffsetLow,
        Int4SelftestPacking::OffsetHigh,
    ];
    let patch = Int4RegcmdPatch {
        p4: case.p4,
        in_precision: 0,
        conv_mode: 0,
        dcomp_ctrl: case.dcomp_ctrl,
        dcomp_regnum: case.dcomp_regnum,
        dcomp_amount0: case.dcomp_amount0,
        weight_bytes_total: 0,
        weight_bytes_per_kernel: 0,
        channel_count: 0,
    };
    let mut best: Option<(&'static str, SelftestResult)> = None;
    for packing in PACKINGS {
        let result = npu_int4_selftest_with_packing_and_patch(packing, Some(patch));
        if result.passed {
            best = Some((packing.name(), result));
            break;
        }
        let better = best
            .map(|(_, r)| result.mismatches < r.mismatches)
            .unwrap_or(true);
        if better {
            best = Some((packing.name(), result));
        }
    }
    let (packing, result) = best.unwrap_or((
        "none",
        SelftestResult {
            ran: false,
            passed: false,
            npu_id: live_npu_version().0,
            rows: SELFTEST_ROWS,
            mismatches: SELFTEST_ROWS,
            first_expected: 0,
            first_got: 0,
            dispatch_err: true,
            npu_ticks: 0,
        },
    ));
    Int4HwSweepCaseResult {
        p4: case.p4,
        dcomp_ctrl: case.dcomp_ctrl,
        dcomp_regnum: case.dcomp_regnum,
        dcomp_amount0: case.dcomp_amount0,
        packing,
        result,
    }
}

#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_hw_sweep() -> alloc::vec::Vec<Int4HwSweepCaseResult> {
    let mut out = alloc::vec::Vec::with_capacity(INT4_HW_SWEEP_CASES.len());
    for case in INT4_HW_SWEEP_CASES {
        out.push(npu_int4_hw_probe(case));
    }
    out
}

#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_layout_sweep() -> alloc::vec::Vec<Int4LayoutSweepCaseResult> {
    const LAYOUTS: [Int4SelftestLayout; 8] = [
        // Native first — it's the literature-derived favourite (rknn header:
        // the ONLY layout the CNA reads as int4); the tiled/row-major ones
        // below are the earlier exhausted guesses, kept for contrast.
        Int4SelftestLayout::NativeN64K32,
        Int4SelftestLayout::Tile32ColPair,
        Int4SelftestLayout::Tile64ColPair,
        Int4SelftestLayout::Tile32RowPair,
        Int4SelftestLayout::ExpandedSignedByte,
        Int4SelftestLayout::ExpandedNibbleByte,
        Int4SelftestLayout::RowMajorSignedByte,
        Int4SelftestLayout::RowMajorNibbleByte,
    ];
    const PACKINGS: [Int4SelftestPacking; 4] = [
        Int4SelftestPacking::TwosLow,
        Int4SelftestPacking::TwosHigh,
        Int4SelftestPacking::OffsetLow,
        Int4SelftestPacking::OffsetHigh,
    ];
    const P4S: [u32; 3] = [1, 3, 7];
    const FULL_WEIGHT_COUNTS: [bool; 2] = [false, true];

    let mut out =
        alloc::vec::Vec::with_capacity(LAYOUTS.len() * P4S.len() * FULL_WEIGHT_COUNTS.len());
    for layout in LAYOUTS {
        for p4 in P4S {
            for full_weight_counts in FULL_WEIGHT_COUNTS {
                let patch = Int4RegcmdPatch {
                    p4,
                    in_precision: 0,
                    conv_mode: 0,
                    dcomp_ctrl: 0,
                    dcomp_regnum: 0,
                    dcomp_amount0: 0,
                    weight_bytes_total: if full_weight_counts {
                        (SELFTEST_ROWS * SELFTEST_COLS) as u32
                    } else {
                        0
                    },
                    weight_bytes_per_kernel: if full_weight_counts {
                        SELFTEST_COLS as u32
                    } else {
                        0
                    },
                    channel_count: 0,
                };
                let mut best: Option<(&'static str, SelftestResult)> = None;
                for packing in PACKINGS {
                    let result = npu_int4_selftest_with_layout_packing_and_patch(
                        layout,
                        packing,
                        Some(patch),
                    );
                    if result.passed {
                        best = Some((packing.name(), result));
                        break;
                    }
                    let better = best
                        .map(|(_, r)| result.mismatches < r.mismatches)
                        .unwrap_or(true);
                    if better {
                        best = Some((packing.name(), result));
                    }
                }
                let (packing, result) = best.unwrap_or((
                    "none",
                    SelftestResult {
                        ran: false,
                        passed: false,
                        npu_id: live_npu_version().0,
                        rows: SELFTEST_ROWS,
                        mismatches: SELFTEST_ROWS,
                        first_expected: 0,
                        first_got: 0,
                        dispatch_err: true,
                        npu_ticks: 0,
                    },
                ));
                out.push(Int4LayoutSweepCaseResult {
                    layout: layout.name(),
                    p4,
                    full_weight_counts,
                    packing,
                    result,
                });
                if result.passed {
                    return out;
                }
            }
        }
    }
    out
}

/// `npu int4-decode-sweep` — precision × packing sweep on the AS-GENERATED
/// int4 blob (docs/npu/int4-decode-reverse-engineering.md).
///
/// IMPORTANT (learned 2026-07-12): `gen_matmul_int4` in the host generator
/// ALREADY halves the weight bytes (`weight_bytes_per_kernel = w*h*ch / 2`)
/// and computes the CBUF bank split from that halved size — so the bundled
/// mode-11 blob is already int4-correct in weight_bytes AND CBUF.  An earlier
/// version of this sweep re-halved `weight_bytes` at runtime, DOUBLE-halving
/// it and producing garbage (the p4=7 overflow).  Fixed: leave weight_bytes
/// = 0 in the patch (0 = "don't override", keep the generator's correct
/// value), so this cleanly isolates the ONE remaining unknown — the
/// precision-field value that selects int4 weight decode.  DCOMP stays off
/// (the reframe: DCOMP is NVDLA's sparse engine, not the int4 datatype path).
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_decode_sweep() -> alloc::vec::Vec<Int4LayoutSweepCaseResult> {
    const LAYOUT: Int4SelftestLayout = Int4SelftestLayout::NativeN64K32;
    // Cover both sign conventions: offset = unsigned+zero-point (W4A8
    // literature), twos = signed two's-complement (in case the HW int4
    // datatype is signed).
    const PACKINGS: [Int4SelftestPacking; 4] = [
        Int4SelftestPacking::OffsetLow,
        Int4SelftestPacking::OffsetHigh,
        Int4SelftestPacking::TwosLow,
        Int4SelftestPacking::TwosHigh,
    ];
    const P4S: [u32; 4] = [1, 3, 6, 7];
    let mut out = alloc::vec::Vec::with_capacity(P4S.len() * PACKINGS.len());
    for p4 in P4S {
        for packing in PACKINGS {
            let patch = Int4RegcmdPatch {
                p4,
                in_precision: 0,
                conv_mode: 0,
                dcomp_ctrl: 0, // DCOMP OFF — the reframe's central claim
                dcomp_regnum: 0,
                dcomp_amount0: 0,
                weight_bytes_total: 0, // 0 = don't override (generator already halved)
                weight_bytes_per_kernel: 0,
                channel_count: 0,
            };
            let result =
                npu_int4_selftest_with_layout_packing_and_patch(LAYOUT, packing, Some(patch));
            out.push(Int4LayoutSweepCaseResult {
                layout: LAYOUT.name(),
                p4,
                full_weight_counts: true, // weight_bytes are set (to the halved value)
                packing: packing.name(),
                result,
            });
            if result.passed {
                return out;
            }
        }
    }
    out
}

/// `npu int4-precision6-sweep` — the follow-on from a REAL vendor capture
/// (docs/npu/captured-regcmd-2026-07-14/), not a guess. 9 genuine librknnrt
/// type-10 (INT4xINT4->INT16) regcmd captures ALL show CNA_CONV_CON1=0x360:
/// proc_precision=6, in_precision=6, conv_mode=0. Every prior on-silicon
/// sweep only ever tried proc_precision in {1,3,7} — 6 was never tested with
/// in_precision also set to 6 (int4-decode-sweep tried p4=6 but always with
/// in_precision left at its generator default of 0/int8, and got
/// DISPATCH-ERR every time — a different, untested field combination).
///
/// Our real target is W4A8 (mode-11: int8 activations x int4 weights, a
/// genuinely mixed-precision op), not type-10's matched int4/int4 — so
/// whether in_precision must ALSO become 6 for W4A8, or can stay 0 (matching
/// the true int8 activation type), is exactly the open question this sweep
/// answers. Native layout, DCOMP off, generator-halved weight_bytes,
/// proc_precision pinned to the confirmed value (6) throughout — only
/// in_precision varies.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_precision6_sweep() -> alloc::vec::Vec<Int4Precision6SweepCaseResult> {
    const LAYOUT: Int4SelftestLayout = Int4SelftestLayout::NativeN64K32;
    const PACKINGS: [Int4SelftestPacking; 4] = [
        Int4SelftestPacking::OffsetLow,
        Int4SelftestPacking::OffsetHigh,
        Int4SelftestPacking::TwosLow,
        Int4SelftestPacking::TwosHigh,
    ];
    const PROC_PRECISION_INT4: u32 = 6; // confirmed from the real capture
    const IN_PRECISIONS: [u32; 2] = [0, 6]; // int8 (true activation type) vs int4 (matches capture)
    let mut out = alloc::vec::Vec::with_capacity(IN_PRECISIONS.len() * PACKINGS.len());
    for in_precision in IN_PRECISIONS {
        for packing in PACKINGS {
            let patch = Int4RegcmdPatch {
                p4: PROC_PRECISION_INT4,
                in_precision,
                conv_mode: 0,  // confirmed 0 (direct_convolution) in every real capture
                dcomp_ctrl: 0, // confirmed 0 in every real capture
                dcomp_regnum: 0,
                dcomp_amount0: 0,
                weight_bytes_total: 0, // 0 = don't override (generator already halved)
                weight_bytes_per_kernel: 0,
                channel_count: 0,
            };
            let result =
                npu_int4_selftest_with_layout_packing_and_patch(LAYOUT, packing, Some(patch));
            out.push(Int4Precision6SweepCaseResult {
                in_precision,
                packing: packing.name(),
                result,
            });
            if result.passed {
                return out;
            }
        }
    }
    out
}

/// `npu int4-convmode-sweep` — the follow-on after the decode sweep refuted
/// proc_precision as the int4 selector.  On the board, sweeping
/// proc_precision {1,3,6,7} only ever produced int8/fp16/int32/fp32 behaviour
/// (1≡3 int8, 6 dispatch-err/int32, 7 fp32) — there is no int4 code in that
/// 3-bit field.  The vendor int4 "modes" (7,8,10,11,12,15) are 4-bit values,
/// and CNA_CONV_CON1[3:0] (conv_mode) is a 4-bit field the open generator has
/// ALWAYS left at 0 (direct_convolution).  This sweep sets conv_mode to each
/// vendor mode with proc_precision pinned to int8, native layout, DCOMP off,
/// generator-halved weight_bytes — isolating conv_mode as the int4 selector.
/// See docs/npu/int4-decode-reverse-engineering.md.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_convmode_sweep() -> alloc::vec::Vec<Int4ConvModeSweepCaseResult> {
    const LAYOUT: Int4SelftestLayout = Int4SelftestLayout::NativeN64K32;
    const PACKINGS: [Int4SelftestPacking; 4] = [
        Int4SelftestPacking::OffsetLow,
        Int4SelftestPacking::OffsetHigh,
        Int4SelftestPacking::TwosLow,
        Int4SelftestPacking::TwosHigh,
    ];
    // The RKNN int4-weight datatype modes (rknn_matmul_api.h): 7=FP16->FP32,
    // 8=FP16->FP16, 10=INT4->INT16, 11=INT8->INT32 (W4A8), 12=FP16->BF16,
    // 15=INT8->FP16. All 4-bit; all candidates for the conv_mode nibble.
    const CONV_MODES: [u32; 6] = [11, 8, 10, 7, 12, 15];
    // proc_precision pinned to int8 (0): W4A8 computes int8 activations against
    // int4 weights; the datatype-ness of the weights is what conv_mode selects.
    const PROC_INT8: u32 = 0;
    let mut out = alloc::vec::Vec::with_capacity(CONV_MODES.len() * PACKINGS.len());
    for conv_mode in CONV_MODES {
        for packing in PACKINGS {
            let patch = Int4RegcmdPatch {
                p4: PROC_INT8,
                in_precision: 0,
                conv_mode,
                dcomp_ctrl: 0, // DCOMP OFF — int4 is a datatype, not compression
                dcomp_regnum: 0,
                dcomp_amount0: 0,
                weight_bytes_total: 0, // 0 = keep generator's halved value
                weight_bytes_per_kernel: 0,
                channel_count: 0,
            };
            let result =
                npu_int4_selftest_with_layout_packing_and_patch(LAYOUT, packing, Some(patch));
            out.push(Int4ConvModeSweepCaseResult {
                conv_mode,
                p4: PROC_INT8,
                packing: packing.name(),
                result,
            });
            if result.passed {
                return out;
            }
        }
    }
    out
}

#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_trace() -> Int4TraceResult {
    // Current best candidate config (2026-08-20): native vendor layout,
    // twos-high was the near-miss on board (row0 -26 vs -27 — its per-row
    // deltas classify bias vs mapping), p4=6 (decoded from the type-10
    // capture; the patch rewrites the same value, so this also shields the
    // trace from a stale baked blob).
    const LAYOUT: Int4SelftestLayout = Int4SelftestLayout::NativeN64K32;
    const PACKING: Int4SelftestPacking = Int4SelftestPacking::TwosHigh;
    const P4: u32 = 6;
    const FULL_WEIGHT_COUNTS: bool = false;
    const TRACE_ROWS: usize = 16;
    const R: usize = SELFTEST_ROWS;
    const C: usize = SELFTEST_COLS;

    let mut result = SelftestResult {
        ran: false,
        passed: false,
        npu_id: live_npu_version().0,
        rows: R,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
    };
    let mut rows = alloc::vec::Vec::new();
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if !int4_dispatch_precheck(caps.0, R, C, C / 2, RKNPU2_MATVEC_BLOBS) {
        return Int4TraceResult {
            layout: LAYOUT.name(),
            p4: P4,
            full_weight_counts: FULL_WEIGHT_COUNTS,
            packing: PACKING.name(),
            result,
            rows,
        };
    }
    result.ran = true;

    let mut weights = alloc::vec![0u8; LAYOUT.storage_bytes(R, C)];
    for r in 0..R {
        for c in 0..C {
            store_int4_selftest_nibble(&mut weights, r, c, C, selftest_w(r, c), PACKING, LAYOUT);
        }
    }
    let mut input = alloc::vec![0i8; C];
    for (c, s) in input.iter_mut().enumerate() {
        *s = selftest_x(c);
    }
    let mut out = alloc::vec![0i32; R];
    let mut req = LlmInt4MatVecRequest {
        weights_int4: &weights,
        weights_dma: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        rows: R,
        cols: C,
        row_bytes: C / 2,
        output_int32: &mut out,
    };
    let patch = Int4RegcmdPatch {
        p4: P4,
        in_precision: 0,
        conv_mode: 0,
        dcomp_ctrl: 0,
        dcomp_regnum: 0,
        dcomp_amount0: 0,
        weight_bytes_total: if FULL_WEIGHT_COUNTS {
            (R * C) as u32
        } else {
            0
        },
        weight_bytes_per_kernel: if FULL_WEIGHT_COUNTS { C as u32 } else { 0 },
        channel_count: 0,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let disp = rknpu_run_llm_int4_matvec_patched(base, caps, &mut req, Some(patch));
    result.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);

    let mut mism = 0usize;
    for (r, &got) in out.iter().enumerate() {
        let mut expected = 0i32;
        for c in 0..C {
            expected += selftest_w(r, c) as i32 * selftest_x(c) as i32;
        }
        if r < TRACE_ROWS {
            rows.push(Int4TraceRow {
                row: r,
                expected,
                got,
            });
        }
        if expected != got {
            if mism == 0 {
                result.first_expected = expected;
                result.first_got = got;
            }
            mism += 1;
        }
    }
    if disp.is_err() {
        result.dispatch_err = true;
        result.mismatches = R;
        if let Some(first) = rows.first() {
            result.first_expected = first.expected;
            result.first_got = first.got;
        }
        return Int4TraceResult {
            layout: LAYOUT.name(),
            p4: P4,
            full_weight_counts: FULL_WEIGHT_COUNTS,
            packing: PACKING.name(),
            result,
            rows,
        };
    }
    result.mismatches = mism;
    result.passed = mism == 0;
    Int4TraceResult {
        layout: LAYOUT.name(),
        p4: P4,
        full_weight_counts: FULL_WEIGHT_COUNTS,
        packing: PACKING.name(),
        result,
        rows,
    }
}

#[cfg(feature = "soc-rk3588")]
#[derive(Clone, Copy)]
struct Int4OnehotTraceSpec {
    layout: Int4SelftestLayout,
    packing: Int4SelftestPacking,
    p4: u32,
    full_weight_counts: bool,
    channel_count: u32,
    col: usize,
}

#[cfg(feature = "soc-rk3588")]
fn npu_int4_onehot_trace_case(spec: Int4OnehotTraceSpec) -> Int4OnehotTraceCase {
    const TRACE_ROWS: usize = 16;
    const R: usize = SELFTEST_ROWS;
    const C: usize = SELFTEST_COLS;

    let mut result = SelftestResult {
        ran: false,
        passed: false,
        npu_id: live_npu_version().0,
        rows: R,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
    };
    let mut rows = alloc::vec::Vec::new();
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if spec.col >= C || !int4_dispatch_precheck(caps.0, R, C, C / 2, RKNPU2_MATVEC_BLOBS) {
        return Int4OnehotTraceCase {
            layout: spec.layout.name(),
            p4: spec.p4,
            full_weight_counts: spec.full_weight_counts,
            channel_count: spec.channel_count,
            packing: spec.packing.name(),
            col: spec.col,
            result,
            rows,
        };
    }
    result.ran = true;

    let storage_rows = (spec.channel_count as usize).max(R);
    let patched_weight_bytes = if spec.full_weight_counts {
        storage_rows * C
    } else {
        0
    };
    let mut weights = alloc::vec![
        0u8;
        spec.layout
            .storage_bytes(storage_rows, C)
            .max(patched_weight_bytes)
    ];
    for r in 0..storage_rows {
        for c in 0..C {
            store_int4_selftest_nibble(
                &mut weights,
                r,
                c,
                C,
                selftest_w(r % R, c),
                spec.packing,
                spec.layout,
            );
        }
    }
    let mut input = alloc::vec![0i8; C];
    input[spec.col] = 1;
    let output_rows = (spec.channel_count as usize).max(R);
    let mut out = alloc::vec![0i32; output_rows];
    let mut req = LlmInt4MatVecRequest {
        weights_int4: &weights,
        weights_dma: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        rows: R,
        cols: C,
        row_bytes: C / 2,
        output_int32: &mut out,
    };
    let patch = Int4RegcmdPatch {
        p4: spec.p4,
        in_precision: 0,
        conv_mode: 0,
        dcomp_ctrl: 0,
        dcomp_regnum: 0,
        dcomp_amount0: 0,
        weight_bytes_total: patched_weight_bytes as u32,
        weight_bytes_per_kernel: if spec.full_weight_counts { C as u32 } else { 0 },
        channel_count: spec.channel_count,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let disp = rknpu_run_llm_int4_matvec_patched_output_rows(
        base,
        caps,
        &mut req,
        Some(patch),
        output_rows,
    );
    result.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);

    let mut mism = 0usize;
    for (r, &got) in out.iter().enumerate() {
        let expected = selftest_w(r, spec.col) as i32;
        if r < TRACE_ROWS {
            rows.push(Int4TraceRow {
                row: r,
                expected,
                got,
            });
        }
        if expected != got {
            if mism == 0 {
                result.first_expected = expected;
                result.first_got = got;
            }
            mism += 1;
        }
    }
    if disp.is_err() {
        result.dispatch_err = true;
        result.mismatches = R;
        if let Some(first) = rows.first() {
            result.first_expected = first.expected;
            result.first_got = first.got;
        }
    } else {
        result.mismatches = mism;
        result.passed = mism == 0;
    }

    Int4OnehotTraceCase {
        layout: spec.layout.name(),
        p4: spec.p4,
        full_weight_counts: spec.full_weight_counts,
        channel_count: spec.channel_count,
        packing: spec.packing.name(),
        col: spec.col,
        result,
        rows,
    }
}

/// One-hot INT4 W4A8 probe.  Each run sets exactly one activation byte to 1,
/// so a correct matvec returns the selected weight column for every row.  This
/// separates "wrong INT4 byte/nibble mapping" from "regcmd is not really W4A8".
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_onehot_trace() -> alloc::vec::Vec<Int4OnehotTraceCase> {
    const COLS: [usize; 7] = [0, 1, 2, 31, 32, 33, 63];
    // Resolved-constant candidates only (2026-08-20): native vendor layout,
    // both nibble orders, p4=6 (capture-decoded) plus p4=1 (the sweep's
    // fewest-mismatches value) as a control.
    const SPECS: [(Int4SelftestLayout, Int4SelftestPacking, u32, bool, u32); 4] = [
        (
            Int4SelftestLayout::NativeN64K32,
            Int4SelftestPacking::TwosLow,
            6,
            false,
            0,
        ),
        (
            Int4SelftestLayout::NativeN64K32,
            Int4SelftestPacking::TwosHigh,
            6,
            false,
            0,
        ),
        (
            Int4SelftestLayout::NativeN64K32,
            Int4SelftestPacking::TwosLow,
            1,
            false,
            0,
        ),
        (
            Int4SelftestLayout::NativeN64K32,
            Int4SelftestPacking::TwosHigh,
            1,
            false,
            0,
        ),
    ];

    let mut out = alloc::vec::Vec::with_capacity(COLS.len() * SPECS.len());
    for &(layout, packing, p4, full_weight_counts, channel_count) in &SPECS {
        for &col in &COLS {
            out.push(npu_int4_onehot_trace_case(Int4OnehotTraceSpec {
                layout,
                packing,
                p4,
                full_weight_counts,
                channel_count,
                col,
            }));
        }
    }
    out
}

/// One result of the weight-one-hot mapping probe (`npu int4-wprobe`).
#[cfg(feature = "soc-rk3588")]
pub struct Int4WProbeResult {
    /// Row of the single nonzero weight nibble.
    pub r0: usize,
    /// Column of the single nonzero weight nibble.
    pub c0: usize,
    /// Output row that came back nonzero; -1 when no output row fired (the
    /// nibble landed outside the region the CNA reads for this geometry).
    pub hit_row: i32,
    /// Value at `hit_row`: with x[c] = c+1 this is (hardware k index) + 1.
    pub hit_val: i32,
    /// Dispatch failed (timeout / precheck) — no data.
    pub dispatch_err: bool,
}

/// Weight-one-hot W4A8 mapping probe — the alias-free layout readback.
///
/// Exactly one weight nibble is set to 1 at (r0, c0) in the native
/// (N/64,K/32,64,32) twos-low packing; the activation vector is x[c] = c+1
/// (all-distinct, in int8 range).  If the hardware reads that nibble as the
/// weight of output row r' at reduction position k', the output is
/// out[r'] = k'+1 and zero everywhere else — so each dispatch returns the
/// EXACT (row, k) the CNA assigned to that byte/nibble.  This replaces the
/// activation-one-hot `int4-onehot-trace` for layout work: the 2026-08-20
/// board run showed selftest_w's period-11 column pattern aliases (k=10 vs
/// k=32 indistinguishable, etc.), while value 1 decodes identically under
/// every signed/unsigned nibble convention, so the mapping readback is exact.
/// p4 comes from the baked blob (6, capture-decoded) — no regcmd patch.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_wprobe() -> alloc::vec::Vec<Int4WProbeResult> {
    const R: usize = SELFTEST_ROWS;
    const C: usize = SELFTEST_COLS;
    // Probe every k for row 0, plus a few other rows to pin the row stride.
    const ROWS_TO_PROBE: [usize; 4] = [0, 1, 32, 33];
    let mut results = alloc::vec::Vec::new();
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if !int4_dispatch_precheck(caps.0, R, C, C / 2, RKNPU2_MATVEC_BLOBS) {
        return results;
    }
    for &r0 in &ROWS_TO_PROBE {
        for c0 in 0..C {
            let mut res = Int4WProbeResult {
                r0,
                c0,
                hit_row: -1,
                hit_val: 0,
                dispatch_err: false,
            };
            let mut weights = alloc::vec![0u8; int4_weight_bytes(R, C)];
            store_int4_selftest_nibble(
                &mut weights,
                r0,
                c0,
                C,
                1,
                Int4SelftestPacking::TwosLow,
                Int4SelftestLayout::NativeN64K32,
            );
            let mut input = alloc::vec![0i8; C];
            for (c, s) in input.iter_mut().enumerate() {
                *s = (c + 1) as i8;
            }
            let mut out = alloc::vec![0i32; R];
            let mut req = LlmInt4MatVecRequest {
                weights_int4: &weights,
                weights_dma: None,
                w_scale: 1.0,
                input_int8: &input,
                a_scale: 1.0,
                rows: R,
                cols: C,
                row_bytes: C / 2,
                output_int32: &mut out,
            };
            if rknpu_run_llm_int4_matvec_patched(base, caps, &mut req, None).is_err() {
                res.dispatch_err = true;
                results.push(res);
                continue;
            }
            for (r, &v) in out.iter().enumerate() {
                if v != 0 {
                    res.hit_row = r as i32;
                    res.hit_val = v;
                    break;
                }
            }
            results.push(res);
        }
    }
    results
}

/// One case of the W4A4 hypothesis selftest (`npu int4-a4-selftest`).
#[cfg(feature = "soc-rk3588")]
pub struct Int4A4CaseResult {
    /// CNA_CONV_CON1 in_precision the case ran with (6 = int4, 0 = int8).
    pub in_precision: u32,
    /// true = even k in the low nibble of the packed activation byte.
    pub act_even_low: bool,
    pub result: SelftestResult,
}

/// Single W4A4 selftest case at a given geometry: int4-packed weights
/// (native twos-low) and int4-packed activations, run against the mode-11
/// blob with the given CNA in_precision, compared to an int4×int4→int32 CPU
/// reference.
#[cfg(feature = "soc-rk3588")]
fn npu_int4_a4_case_geom(
    rows: usize,
    cols: usize,
    in_precision: u32,
    act_even_low: bool,
) -> SelftestResult {
    let mut res = SelftestResult {
        ran: false,
        passed: false,
        npu_id: live_npu_version().0,
        rows,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        npu_ticks: 0,
    };
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if !int4_dispatch_precheck(caps.0, rows, cols, cols / 2, RKNPU2_MATVEC_BLOBS) {
        return res;
    }
    res.ran = true;
    // Weights: proven native (N/64,K/32,64,32) twos-low packing.
    let mut weights = alloc::vec![0u8; int4_weight_bytes(rows, cols)];
    for r in 0..rows {
        for c in 0..cols {
            store_int4_selftest_nibble(
                &mut weights,
                r,
                c,
                cols,
                selftest_w(r, c),
                Int4SelftestPacking::TwosLow,
                Int4SelftestLayout::NativeN64K32,
            );
        }
    }
    // Activations: int4 nibble-packed into the first cols/2 bytes; the buffer
    // stays cols bytes so the (int8-sized) feature DMA can never read past
    // the end.
    let mut input = alloc::vec![0i8; cols];
    for c in 0..cols {
        let nib = (selftest_x(c) as u8) & 0x0F;
        let byte = c / 2;
        let cur = input[byte] as u8;
        let new = if (c % 2 == 0) == act_even_low {
            (cur & 0xF0) | nib
        } else {
            (cur & 0x0F) | (nib << 4)
        };
        input[byte] = new as i8;
    }
    let mut out = alloc::vec![0i32; rows];
    let mut req = LlmInt4MatVecRequest {
        weights_int4: &weights,
        weights_dma: None,
        w_scale: 1.0,
        input_int8: &input,
        a_scale: 1.0,
        rows,
        cols,
        row_bytes: cols / 2,
        output_int32: &mut out,
    };
    let patch = Int4RegcmdPatch {
        p4: 6, // keep the baked capture-decoded value
        in_precision,
        conv_mode: 0,
        dcomp_ctrl: 0,
        dcomp_regnum: 0,
        dcomp_amount0: 0,
        weight_bytes_total: 0,
        weight_bytes_per_kernel: 0,
        channel_count: 0,
    };
    let t0 = crate::arch::aarch64::counter_value();
    let disp = rknpu_run_llm_int4_matvec_patched(base, caps, &mut req, Some(patch));
    res.npu_ticks = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if disp.is_err() {
        res.dispatch_err = true;
        res.mismatches = rows;
        return res;
    }
    let mut mism = 0usize;
    for (r, &got) in out.iter().enumerate() {
        let mut acc = 0i32;
        for c in 0..cols {
            acc += selftest_w(r, c) as i32 * selftest_x(c) as i32;
        }
        if acc != got {
            if mism == 0 {
                res.first_expected = acc;
                res.first_got = got;
            }
            mism += 1;
        }
    }
    res.mismatches = mism;
    res.passed = mism == 0;
    res
}

/// Single 64×64 W4A4 selftest case — thin wrapper over
/// `npu_int4_a4_case_geom` for the canonical geometry.
#[cfg(feature = "soc-rk3588")]
fn npu_int4_a4_case(in_precision: u32, act_even_low: bool) -> SelftestResult {
    npu_int4_a4_case_geom(SELFTEST_ROWS, SELFTEST_COLS, in_precision, act_even_low)
}

/// `npu int4-a4-selftest` — W4A4 hypothesis test for the mode-11 blob.
///
/// The 2026-08-20 `int4-wprobe` readback showed the proc=6/qd_en=1 blob
/// decodes BOTH operands as int4: every weight nibble of a row is read (the
/// native layout is right), but the activation fetch is nibble-granular too —
/// driving x = 8 came back as -8 = s4(8), i.e. the input is treated as
/// packed int4, not int8.  So the blob is effectively an INT4×INT4 engine
/// (same arithmetic contract as the board-proven mode-10 path).
///
/// BOARD RESULT 2026-08-20: **in_precision=6 + even-low activations PASSes
/// bit-exact** (mismatches=0); the other three combinations FAIL.  That
/// configuration is now the canonical `npu int4-selftest`.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_a4_selftest() -> alloc::vec::Vec<Int4A4CaseResult> {
    let mut out_cases = alloc::vec::Vec::new();
    for in_precision in [6u32, 0] {
        for act_even_low in [true, false] {
            out_cases.push(Int4A4CaseResult {
                in_precision,
                act_even_low,
                result: npu_int4_a4_case(in_precision, act_even_low),
            });
        }
    }
    out_cases
}

/// One geometry of `npu int4-a4-selftest-large`.
#[cfg(feature = "soc-rk3588")]
pub struct Int4A4LargeCaseResult {
    pub rows: usize,
    pub cols: usize,
    pub result: SelftestResult,
}

/// `npu int4-a4-selftest-large` — the pre-decode gate for every bundled
/// mode-11 geometry: runs the board-proven W4A4 configuration (in_precision=6,
/// even-low activations, native twos-low weights) at EACH mode-11 blob's
/// shape, bit-exact against the CPU reference.  The TinyLlama shapes
/// (2048×2048, 5632×2048, 6144×2048, 2048×5632) exercise the generator's
/// large-N/K CBUF banking that 64×64 cannot; decode must not prefer the
/// mode-11 route until every geometry passes here.
#[cfg(feature = "soc-rk3588")]
pub fn npu_int4_a4_selftest_large() -> alloc::vec::Vec<Int4A4LargeCaseResult> {
    let mut geoms: alloc::vec::Vec<(usize, usize)> = RKNPU2_MATVEC_BLOBS
        .iter()
        .filter(|b| b.mode == RKNPU2_INT4_W4A8_MODE)
        .map(|b| (b.rows as usize, b.cols as usize))
        .collect();
    geoms.sort_unstable();
    geoms.dedup();
    let mut out = alloc::vec::Vec::with_capacity(geoms.len());
    for (rows, cols) in geoms {
        out.push(Int4A4LargeCaseResult {
            rows,
            cols,
            result: npu_int4_a4_case_geom(rows, cols, 6, true),
        });
    }
    out
}

/// Result of `npu_matvec_bench`.
pub struct MatvecBenchResult {
    pub ran: bool,
    pub rows: usize,
    pub cols: usize,
    pub iters: usize,
    /// Mean wall-clock per submit (weights PRE-STAGED, so this is the pure
    /// NPU dispatch: input sync + submit + completion poll + output copy —
    /// exactly what the LLM hot path pays per matvec).
    pub per_submit_us: u64,
    /// Effective weight-read bandwidth = rows*cols bytes / `per_submit`.
    pub mib_per_s: u64,
}

/// Result of `npu_core_matvec_bench`: one exact INT8 blob submitted to one
/// selected RK3588 NPU core. This isolates secondary-core execution from the
/// grouped 3-core scheduler.
pub struct CoreMatvecBenchResult {
    pub ran: bool,
    pub core: usize,
    pub rows: usize,
    pub cols: usize,
    pub iters: usize,
    pub per_submit_us: u64,
    pub mib_per_s: u64,
    pub passed: bool,
    pub mismatches: usize,
    pub first_expected: i32,
    pub first_got: i32,
    pub dispatch_err: bool,
    pub core_enable: u32,
    pub int_status: u32,
    pub int_raw: u32,
    pub task_status: u32,
    pub pc_data_addr: u32,
    pub pc_data_amount: u32,
}

/// Micro-benchmark the PURE NPU matvec: stage the weight matrix into DMA
/// memory ONCE (as the LLM's int8 cache does), then loop `iters` submits
/// timing only the dispatch.  Isolates NPU throughput from the sweep's
/// per-call weight copy AND from all CPU-side transformer glue, so a slow
/// token can be attributed: fast here ⇒ bottleneck is CPU-side
/// (attention/dequant/sampling) or per-token re-staging; slow here ⇒ NPU
/// weight-read DMA (ACLK_NPU, a different clock than CLK_NPU_DSU0) is the
/// wall.  Requires a bundled mode-2 blob for the geometry.
#[cfg(feature = "soc-rk3588")]
pub fn npu_matvec_bench(rows: usize, cols: usize, iters: usize) -> MatvecBenchResult {
    let mut res = MatvecBenchResult {
        ran: false,
        rows,
        cols,
        iters,
        per_submit_us: 0,
        mib_per_s: 0,
    };
    if rows == 0 || cols == 0 || iters == 0 {
        return res;
    }
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    // Precheck the geometry is servable (exact or chunkable) before we
    // allocate hundreds of MB for a shape that would just Err.
    if !int8_dispatch_precheck(caps.0, rows, cols, cols, RKNPU2_MATVEC_BLOBS) {
        return res;
    }
    let n = match rows.checked_mul(cols) {
        Some(n) => n,
        None => return res,
    };
    // Stage weights ONCE into DMA-coherent memory (TILED layout), exactly
    // like the LLM int8 weight cache — the benched loop then reuses the PA.
    let Some(mut w_dma) = crate::drivers::rknpu::mem::alloc_coherent(n) else {
        return res;
    };
    let w_buf = unsafe { core::slice::from_raw_parts_mut(w_dma.va() as *mut i8, w_dma.len()) };
    for r in 0..rows {
        for c in 0..cols {
            w_buf[selftest_tiled_index(r, c, cols)] = selftest_w(r, c);
        }
    }
    w_dma.sync_to_device();
    let weights_pa = w_dma.iova();

    let mut input = alloc::vec![0i8; cols];
    for (c, slot) in input.iter_mut().enumerate() {
        *slot = selftest_x(c);
    }
    let mut out = alloc::vec![0i32; rows];
    res.ran = true;

    let t0 = crate::arch::aarch64::counter_value();
    for _ in 0..iters {
        let mut req = LlmInt8MatVecRequest {
            weights_int8: &[],
            weights_dma: Some((weights_pa, n)),
            w_scale: 1.0,
            input_int8: &input,
            a_scale: 1.0,
            rows,
            cols,
            row_bytes: cols,
            output_int32: &mut out,
            core_slices: None,
        };
        if rknpu_run_llm_int8_matvec(base, &caps, &mut req).is_err() {
            return res; // ran=true but per_submit stays 0 = dispatch failure
        }
    }
    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    res.per_submit_us = elapsed.saturating_mul(1_000_000) / freq / iters as u64;
    // Effective bandwidth over the weight matrix (the dominant DMA read).
    let total_bytes = (n as u64).saturating_mul(iters as u64);
    if elapsed > 0 {
        res.mib_per_s = total_bytes.saturating_mul(freq) / elapsed / (1024 * 1024);
    }
    res
}

/// Stage one `rows x cols` int8 weight matrix into DMA memory, then hand
/// `body` a `submit` closure that runs ONE matvec over it (the dispatcher
/// plans the 3-core split itself, exactly as decode does) and returns
/// whether the dispatch succeeded.  For benches that need to interleave NPU
/// submits with other work (`membench mix`).  `false` = no bundled blob for
/// the geometry or the allocation failed; `body` was not called.
#[cfg(feature = "soc-rk3588")]
pub fn npu_matvec_bench_session(
    rows: usize,
    cols: usize,
    body: &mut dyn FnMut(&mut dyn FnMut() -> bool),
) -> bool {
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    let Some(n) = rows.checked_mul(cols).filter(|n| *n > 0) else {
        return false;
    };
    if !int8_dispatch_precheck(caps.0, rows, cols, cols, RKNPU2_MATVEC_BLOBS) {
        return false;
    }
    let Some(mut w_dma) = crate::drivers::rknpu::mem::alloc_coherent(n) else {
        return false;
    };
    // SAFETY: `w_dma` owns `len()` bytes at `va()` for its lifetime.
    let w_buf = unsafe { core::slice::from_raw_parts_mut(w_dma.va() as *mut i8, w_dma.len()) };
    // Timing only: any non-trivial pattern will do, no golden is checked.
    for (i, w) in w_buf.iter_mut().enumerate() {
        *w = (i % 7) as i8 - 3;
    }
    w_dma.sync_to_device();
    let weights_pa = w_dma.iova();
    let input = alloc::vec![1i8; cols];
    let mut out = alloc::vec![0i32; rows];
    let mut submit = || {
        let mut req = LlmInt8MatVecRequest {
            weights_int8: &[],
            weights_dma: Some((weights_pa, n)),
            w_scale: 1.0,
            input_int8: &input,
            a_scale: 1.0,
            rows,
            cols,
            row_bytes: cols,
            output_int32: &mut out,
            core_slices: None,
        };
        rknpu_run_llm_int8_matvec(base, &caps, &mut req).is_ok()
    };
    body(&mut submit);
    true
}

// ---------------------------------------------------------------------------
// `npu bench-capture` — vendor-captured vs generated int4 A/B (2026-10-07)
// ---------------------------------------------------------------------------
// The decisive experiment for the int4-slowness question (background:
// docs/npu/int4-decode-reverse-engineering.md:203-222 — our generated int4
// blobs are bit-exact but stream weights at ~5.3 GB/s vs ~14 GB/s int8,
// 2026-08-20 telemetry).  One command times, on the same silicon in the
// same boot:
//   * the VENDOR's own captured type-10 program (RKNPU2_MULTITASK_BLOBS —
//     the 1536x8960x5600_m10 librknnrt capture, K-split across 2 tasks)
//     replayed through the board-proven `rknpu_run_llm_int4_native_matvec`;
//   * OUR generated int4 blob for the same N×K (1536x8960x4480_m11 —
//     single task, mode-11 family) through `rknpu_run_llm_int4_matvec`.
// vendor-fast ⇒ a perf-relevant register differs (diff the blobs);
// vendor-slow-or-equal ⇒ the int4 element-rate walk is hardware.
// Buffers carry garbage (timing only); weights are staged once and both
// loops reuse the PA (`weights_dma`), so the measured loop is the pure
// dispatch + submit + poll the decode hot path pays.

/// Per-side result of the capture bench.
#[derive(Clone, Copy)]
pub struct CaptureBenchSide {
    /// This side had a bundled blob for the geometry and every submit
    /// completed (DPU-done) for all `iters`.
    pub ok: bool,
    /// Why the side did not run ("no bundled blob", "dispatch failed",
    /// "capture incomplete: no DPU epilogue", "ok").
    pub note: &'static str,
    /// Tasks per matmul (vendor captures are K-chunked multi-task).
    pub tasks: usize,
    /// Weight bytes DMA'd per matmul (the vendor trailer-inclusive stride
    /// makes this ~25% larger than the generated side — rates are computed
    /// against each side's OWN bytes).
    pub weight_bytes: u64,
    /// Mean wall-clock per full matmul (µs).
    pub us_per_matmul: u64,
    /// Effective weight-read bandwidth (MiB/s).
    pub mib_per_s: u64,
    /// 2026-10-07 diagnostics: on a multitask replay failure, the task index
    /// that hung and the `INT_RAW_STATUS` snapshot at failure time
    /// (`u32::MAX` = no failure / not a multitask side).
    pub fail_task: u32,
    pub fail_int_raw: u32,
}

/// Direct patch+submit timing loop for a single-task blob from EITHER
/// registry (used for the experiment side-table's pre-fix reference blob,
/// which has no main-registry home and therefore no dispatcher route).
/// Same `job::submit_and_wait` core the dispatchers use; ranged syncs per
/// the 2026-10-06 convention.
fn bench_single_task_blob_direct(
    base: usize,
    blob: &RknpuRegcmdBlob,
    rows: usize,
    row_bytes: usize,
    iters: usize,
) -> CaptureBenchSide {
    let mut side = CaptureBenchSide {
        ok: false,
        note: "dispatch failed",
        tasks: 1,
        weight_bytes: 0,
        us_per_matmul: 0,
        mib_per_s: 0,
        fail_task: u32::MAX,
        fail_int_raw: u32::MAX,
    };
    if !blob.has_patch_offsets() {
        side.note = "blob lacks patch offsets";
        return side;
    }
    let weight_len = rows * row_bytes;
    let (Some(regcmd_dma), Some(w_dma), Some(in_dma), Some(out_dma)) = (
        crate::drivers::rknpu::mem::alloc_coherent(blob.regcmd.len()),
        crate::drivers::rknpu::mem::alloc_coherent(weight_len),
        crate::drivers::rknpu::mem::alloc_coherent(row_bytes),
        crate::drivers::rknpu::mem::alloc_coherent(rows * core::mem::size_of::<i32>()),
    ) else {
        side.note = "alloc failed";
        return side;
    };
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(regcmd_dma.va(), regcmd_dma.len()) };
    regcmd_buf[..blob.regcmd.len()].copy_from_slice(blob.regcmd);
    if patch_le32(regcmd_buf, blob.in_off as usize, in_dma.iova()).is_err()
        || patch_le32(regcmd_buf, blob.wt_off as usize, w_dma.iova()).is_err()
        || patch_le32(regcmd_buf, blob.out_off as usize, out_dma.iova()).is_err()
    {
        side.note = "patch failed";
        return side;
    }
    regcmd_dma.sync_to_device_len(blob.regcmd.len());
    w_dma.sync_to_device_len(weight_len);
    in_dma.sync_to_device_len(row_bytes);
    ensure_npu_clock_once();
    ensure_npu_reset_once();
    let t0 = crate::arch::aarch64::counter_value();
    for _ in 0..iters {
        match crate::drivers::rknpu::job::submit_and_wait(
            base,
            &regcmd_buf[..blob.regcmd.len()],
            regcmd_dma.iova(),
            in_dma.iova(),
            256,
        ) {
            Ok(raw) if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK != 0 => {}
            _ => {
                rearm_npu_reset();
                return side;
            }
        }
    }
    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    side.ok = true;
    side.note = "ok";
    side.weight_bytes = weight_len as u64;
    side.us_per_matmul = elapsed.saturating_mul(1_000_000) / freq / iters as u64;
    let total = (weight_len as u64).saturating_mul(iters as u64);
    if elapsed > 0 {
        side.mib_per_s = total.saturating_mul(freq) / elapsed / (1024 * 1024);
    }
    side
}

pub struct CaptureBenchResult {
    /// Geometry was sane and the NPU caps allow INT4 (ran=false off-silicon
    /// or on nonsensical input — nothing was attempted).
    pub ran: bool,
    pub rows: usize,
    pub cols: usize,
    pub iters: usize,
    pub vendor: CaptureBenchSide,
    pub generated: CaptureBenchSide,
    /// The 2026-10-07 generated 2-task side: pure `int4_gen` tasks in the
    /// vendor's structure (CNA-only K=8192 chunk + full K=768 epilogue
    /// task) — the structure-vs-register discriminator for the int4
    /// slowness, built WITHOUT capture content because splicing into a
    /// captured task is the 2026-07-19 protocol-wall dead end.
    pub composed: CaptureBenchSide,
    /// task0 (CNA-only K=8192 chunk) ALONE — the control that tells whether
    /// a CNA-only task genuinely streams its 6.3 MB weights at vendor rate
    /// or short-circuits the weight DMA (2026-10-07).
    pub gen_cna: CaptureBenchSide,
    /// task0, pulse reset, task1 — reset breaks CACC accumulation (timing
    /// only), discriminating "continuation-state hang" from "task1 config
    /// hang" (2026-10-07).
    pub gen_2tr: CaptureBenchSide,
    /// Side selector from the CLI (0 = all).  A hung task pollutes NPU
    /// state for the rest of the boot (the 2026-10-07 vendor/generated
    /// alternation), so bisect runs select ONE side per boot.
    pub selected: u8,
}

/// Generated 2-task experiment driver (2026-10-07).  `variant`:
///   0 = task0 (CNA-only K=8192 accumulate) then task1 (full config, K rem)
///   1 = task0 only — times the CNA-side weight stream alone
///   2 = task0, pulse reset, task1 — discriminates "CACC continuation state"
///       (hang without reset) from "task1 config" (hangs either way); the
///       reset breaks CACC accumulation, so variant 2 measures TIMING only.
/// The 2026-10-07 board runs: vendor replay 447 µs/18.3 GB/s vs generated
/// single-task ~1046 µs/6.3 GB/s; gen-2task hangs at task1 with
/// `int_raw=0xc000007e` (six pipeline units done, DPU pair never asserts) —
/// the DPU readout after a CNA-only task needs continuation state the
/// vendor sets outside the task (docs/npu/int4-native-bitexact-selftest.md:271).
fn gen_2task_bench_side(
    base: usize,
    rows: usize,
    cols: usize,
    iters: usize,
    variant: u8,
) -> CaptureBenchSide {
    let mut side = CaptureBenchSide {
        ok: false,
        note: "dispatch failed",
        tasks: 2,
        weight_bytes: 0,
        us_per_matmul: 0,
        mib_per_s: 0,
        fail_task: u32::MAX,
        fail_int_raw: u32::MAX,
    };
    let gen_row_bytes = cols / 2;
    let k0 = cols.min(8192);
    let k1 = cols - k0;
    if k1 == 0 || !k1.is_multiple_of(2) || rows == 0 || iters == 0 {
        side.note = "geometry needs even K > 8192 for the 2-task split";
        return side;
    }
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    // task0 streams rows*k0/2 weight bytes; the full pair streams rows*cols/2.
    let weight_len = rows * gen_row_bytes;
    let stream_bytes = if variant == 1 {
        rows * (k0 / 2)
    } else {
        weight_len
    };
    let (Some(w_dma), Some(i_dma), Some(o_dma), Some(r_dma)) = (
        crate::drivers::rknpu::mem::alloc_coherent(weight_len),
        crate::drivers::rknpu::mem::alloc_coherent(gen_row_bytes),
        crate::drivers::rknpu::mem::alloc_coherent(rows * 2),
        crate::drivers::rknpu::mem::alloc_coherent(112 * 8),
    ) else {
        side.note = "scratch alloc failed";
        return side;
    };
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let in_buf = unsafe { core::slice::from_raw_parts_mut(i_dma.va(), i_dma.len()) };
    for b in in_buf.iter_mut().take(gen_row_bytes) {
        *b = 0xA5;
    }
    i_dma.sync_to_device();
    w_dma.sync_to_device();
    o_dma.sync_to_device();
    ensure_npu_clock_once();
    ensure_npu_reset_once();
    // Safety: this is a live coherent DMA buffer from alloc_coherent/the submit lease; va()/len() name its CPU view, which is exclusively ours for the dispatch.
    let regcmd_buf = unsafe { core::slice::from_raw_parts_mut(r_dma.va(), r_dma.len()) };
    let mut ok = true;
    let t0 = crate::arch::aarch64::counter_value();
    'bench: for _ in 0..iters {
        // task0: CNA+CORE only (ops[0..54] — no DPU block); task1: full
        // config (all 104 ops) for the K remainder with the DPU readout.
        for (task_i, kchunk, in_off, wt_off, cfg_ops) in [
            (0usize, k0, 0usize, 0usize, 54usize),
            (1usize, k1, k0 / 2, rows * k0 / 2, 104usize),
        ] {
            if variant == 1 && task_i == 1 {
                break; // CNA-only side: task0 carries the whole measurement
            }
            if variant == 2 && task_i == 1 {
                // cru_rk3588 is board-gated; the bench only runs on hardware,
                // so off-silicon builds simply skip the reset pulse.
                #[cfg(feature = "soc-rk3588")]
                crate::drivers::cru_rk3588::pulse_npu_reset();
            }
            let ops = crate::drivers::rknpu::int4_gen::gen_int4_native_matmul_config(
                rows as u32,
                kchunk as u32,
                i_dma.iova().wrapping_add(in_off as u32),
                w_dma.iova().wrapping_add(wt_off as u32),
                o_dma.iova(),
                7, // size_e for INT16 output (board-confirmed)
                0,
            );
            for (j, w) in ops.iter().take(cfg_ops).enumerate() {
                regcmd_buf[j * 8..j * 8 + 8].copy_from_slice(&w.to_le_bytes());
            }
            let cfg = cfg_ops * 8;
            for (j, tw) in RKNPU2_PC_FRAMING_TRAILER.iter().enumerate() {
                regcmd_buf[cfg + j * 8..cfg + j * 8 + 8].copy_from_slice(&tw.to_le_bytes());
            }
            let framed_len = cfg + RKNPU2_PC_FRAMING_TRAILER.len() * 8;
            r_dma.sync_to_device();
            let Ok(raw) = crate::drivers::rknpu::job::submit_and_wait(
                base,
                &regcmd_buf[..framed_len],
                r_dma.iova(),
                i_dma.iova().wrapping_add(in_off as u32),
                256,
            ) else {
                side.fail_task = task_i as u32;
                // Safety: base is the live NPU core MMIO; base + INT_RAW_STATUS is its TRM interrupt-raw-status register.
                side.fail_int_raw = unsafe {
                    core::ptr::read_volatile(
                        (base + crate::drivers::rknpu::regs::INT_RAW_STATUS) as *const u32,
                    )
                };
                ok = false;
                break 'bench;
            };
            if raw & crate::drivers::rknpu::regs::DPU_DONE_MASK == 0 {
                side.fail_task = task_i as u32;
                side.fail_int_raw = raw;
                ok = false;
                break 'bench;
            }
        }
    }
    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    if ok {
        side.ok = true;
        side.note = "ok";
        side.weight_bytes = stream_bytes as u64;
        side.us_per_matmul = elapsed.saturating_mul(1_000_000) / freq / iters as u64;
        let total = (stream_bytes as u64).saturating_mul(iters as u64);
        if elapsed > 0 {
            side.mib_per_s = total.saturating_mul(freq) / elapsed / (1024 * 1024);
        }
    } else {
        side.note = "dispatch failed";
    }
    side
}

pub fn npu_capture_bench(rows: usize, cols: usize, iters: usize, sel: u8) -> CaptureBenchResult {
    const SKIP: CaptureBenchSide = CaptureBenchSide {
        ok: false,
        note: "not attempted",
        tasks: 0,
        weight_bytes: 0,
        us_per_matmul: 0,
        mib_per_s: 0,
        fail_task: u32::MAX,
        fail_int_raw: u32::MAX,
    };
    let mut res = CaptureBenchResult {
        ran: false,
        rows,
        cols,
        iters,
        vendor: SKIP,
        generated: SKIP,
        composed: SKIP,
        gen_cna: SKIP,
        gen_2tr: SKIP,
        selected: sel,
    };
    if rows == 0 || cols == 0 || !cols.is_multiple_of(2) || iters == 0 {
        return res;
    }
    let (base, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if caps.0 & PrecisionCaps::INT4.0 == 0 {
        return res;
    }
    res.ran = true;
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let in_packed_len = cols / 2;
    let input: alloc::vec::Vec<u8> = alloc::vec![0xA5u8; in_packed_len];
    let input_i8: alloc::vec::Vec<i8> = alloc::vec![0x5Ai8; in_packed_len];

    // ── Vendor captured type-10 program (multi-task replay) ─────────────
    // 2026-10-07: EXACT row_bytes lookup — the composed blob shares the
    // (rows, cols, mode) geometry with row_bytes = cols/2, and the
    // geometry wildcard lookup returns the first match, which let the
    // composed blob SHADOW this side (both sides then ran the same blob —
    // the "vendor SKIP" that day was the composed blob hanging).  The
    // vendor weight stride carries the per-group fp32 scale trailer:
    // row_bytes = cols/2 + cols/32*4 = cols/2 + cols/8.
    let vendor_row_bytes = cols / 2 + cols / 8;
    let vendor_blob = if sel == 0 || sel == 1 {
        match lookup_rknpu2_multitask_blob(rows, cols, vendor_row_bytes, RKNPU2_INT4_NATIVE_MODE) {
            Some(b) => Some(b),
            // Fallback for geometries where the trailer formula doesn't
            // hold: geometry match, preferring the LARGEST row_bytes (the
            // trailer-carrying capture) so the composed blob can't shadow.
            None => RKNPU2_MULTITASK_BLOBS
                .iter()
                .filter(|b| {
                    b.rows as usize == rows
                        && b.cols as usize == cols
                        && b.mode == RKNPU2_INT4_NATIVE_MODE
                })
                .max_by_key(|b| b.row_bytes),
        }
    } else {
        None
    };
    match vendor_blob {
        None => {
            res.vendor.note = "no bundled vendor capture for geometry";
        }
        Some(blob) if !blob.has_patch_offsets() => {
            // e.g. the 2048x2048x1280 capture family: the DPU epilogue task
            // was raced out at capture time — nothing to time end-to-end.
            res.vendor.note = "capture incomplete: no DPU epilogue";
            res.vendor.tasks = blob.tasks.len();
        }
        Some(blob) => {
            res.vendor.tasks = blob.tasks.len();
            let weight_len = rows * blob.row_bytes as usize;
            let mut out: alloc::vec::Vec<i16> = alloc::vec![0i16; rows];
            let staged = crate::drivers::rknpu::mem::alloc_coherent(weight_len);
            match staged {
                None => {
                    res.vendor.note = "weight staging alloc failed";
                }
                Some(w_dma) => {
                    w_dma.sync_to_device();
                    let mut ok = true;
                    let t0 = crate::arch::aarch64::counter_value();
                    for _ in 0..iters {
                        let mut req = LlmInt4NativeMatVecRequest {
                            weights_int4: &[],
                            weights_dma: Some((w_dma.iova(), weight_len)),
                            input_packed: &input,
                            rows,
                            cols,
                            row_bytes: blob.row_bytes as usize,
                            output_int16: &mut out,
                        };
                        if rknpu_run_llm_int4_native_matvec(base, &caps, &mut req).is_err() {
                            ok = false;
                            break;
                        }
                    }
                    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(t0);
                    if ok {
                        res.vendor.ok = true;
                        res.vendor.note = "ok";
                        res.vendor.weight_bytes = weight_len as u64;
                        res.vendor.us_per_matmul =
                            elapsed.saturating_mul(1_000_000) / freq / iters as u64;
                        let total = (weight_len as u64).saturating_mul(iters as u64);
                        if elapsed > 0 {
                            res.vendor.mib_per_s =
                                total.saturating_mul(freq) / elapsed / (1024 * 1024);
                        }
                    } else {
                        res.vendor.note = "dispatch failed";
                        res.vendor.fail_task =
                            INT4_MT_LAST_FAIL_TASK.load(core::sync::atomic::Ordering::Relaxed);
                        res.vendor.fail_int_raw =
                            INT4_MT_LAST_FAIL_RAW.load(core::sync::atomic::Ordering::Relaxed);
                    }
                }
            }
        }
    }

    // ── Our generated int4 blob for the same N×K (single-task) ──────────
    let gen_row_bytes = cols / 2;
    let gen_blob = if sel == 0 || sel == 2 {
        lookup_rknpu2_matvec_blob(rows, cols, gen_row_bytes, RKNPU2_INT4_W4A8_MODE)
    } else {
        None
    };
    match gen_blob {
        None => {
            res.generated.note = "no bundled generated blob for geometry";
        }
        Some(blob) if !blob.has_patch_offsets() => {
            res.generated.note = "generated blob lacks .offsets";
        }
        Some(_) => {
            res.generated.tasks = 1;
            let weight_len = rows * gen_row_bytes;
            let mut out: alloc::vec::Vec<i32> = alloc::vec![0i32; rows];
            let staged = crate::drivers::rknpu::mem::alloc_coherent(weight_len);
            match staged {
                None => {
                    res.generated.note = "weight staging alloc failed";
                }
                Some(w_dma) => {
                    w_dma.sync_to_device();
                    let mut ok = true;
                    let t0 = crate::arch::aarch64::counter_value();
                    for _ in 0..iters {
                        let mut req = LlmInt4MatVecRequest {
                            weights_int4: &[],
                            weights_dma: Some((w_dma.iova(), weight_len)),
                            w_scale: 1.0,
                            input_int8: &input_i8,
                            a_scale: 1.0,
                            rows,
                            cols,
                            row_bytes: gen_row_bytes,
                            output_int32: &mut out,
                        };
                        if rknpu_run_llm_int4_matvec(base, caps, &mut req).is_err() {
                            ok = false;
                            break;
                        }
                    }
                    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(t0);
                    if ok {
                        res.generated.ok = true;
                        res.generated.note = "ok";
                        res.generated.weight_bytes = weight_len as u64;
                        res.generated.us_per_matmul =
                            elapsed.saturating_mul(1_000_000) / freq / iters as u64;
                        let total = (weight_len as u64).saturating_mul(iters as u64);
                        if elapsed > 0 {
                            res.generated.mib_per_s =
                                total.saturating_mul(freq) / elapsed / (1024 * 1024);
                        }
                    } else {
                        res.generated.note = "dispatch failed";
                    }
                }
            }
        }
    }

    // ── Generated 2-task structure experiments (pure int4_gen) ─────────
    // 2026-10-07: three variants share gen_2task_bench_side (above).
    // `composed` = task0+task1; `gen_cna` = task0 only (CNA-side streaming
    // control); `gen_2tr` = reset between tasks (continuation-state
    // discriminator).  `sel` picks one side per boot — a hung task pollutes
    // NPU state for subsequent submits (the vendor/generated alternation).
    if sel == 0 || sel == 3 {
        res.composed = gen_2task_bench_side(base, rows, cols, iters, 0);
    }
    if sel == 0 || sel == 4 {
        res.gen_cna = gen_2task_bench_side(base, rows, cols, iters, 1);
    }
    if sel == 0 || sel == 5 {
        res.gen_2tr = gen_2task_bench_side(base, rows, cols, iters, 2);
    }
    res
}

/// Diagnostic-only targeted-core INT8 submit. Unlike `npu_matvec_bench`, this
/// does not use the automatic dispatcher or chunked/tall-shape path: it looks
/// up one exact mode-2 blob, patches the three runtime PAs, and submits it to
/// the requested core base. Use it to prove core1/core2 can complete a known
/// single-core job before re-enabling grouped dispatch.
#[cfg(feature = "soc-rk3588")]
pub fn npu_core_matvec_bench(
    core: usize,
    rows: usize,
    cols: usize,
    iters: usize,
) -> CoreMatvecBenchResult {
    let mut res = CoreMatvecBenchResult {
        ran: false,
        core,
        rows,
        cols,
        iters,
        per_submit_us: 0,
        mib_per_s: 0,
        passed: false,
        mismatches: 0,
        first_expected: 0,
        first_got: 0,
        dispatch_err: false,
        core_enable: 0,
        int_status: 0,
        int_raw: 0,
        task_status: 0,
        pc_data_addr: 0,
        pc_data_amount: 0,
    };
    if core >= crate::kernel::memory::RK3588_NPU_CORE_BASES.len()
        || rows == 0
        || cols == 0
        || iters == 0
        || rows > RKNPU2_SINGLE_TASK_MAX_ROWS
    {
        return res;
    }
    let (_, caps) = Rk3588sNpu::new().rk3588_base_caps();
    if caps.0 & PrecisionCaps::INT8.0 == 0 {
        return res;
    }
    let Some(template) = lookup_rknpu2_matvec_regcmd(rows, cols, cols, RKNPU2_INT8_MODE) else {
        return res;
    };
    let n = match rows.checked_mul(cols) {
        Some(n) => n,
        None => return res,
    };
    let output_bytes = match rows.checked_mul(core::mem::size_of::<u64>()) {
        Some(n) => n,
        None => return res,
    };
    let (Some(mut regcmd_dma), Some(mut weight_dma), Some(mut input_dma), Some(mut output_dma)) = (
        crate::drivers::rknpu::mem::alloc_coherent(template.len()),
        crate::drivers::rknpu::mem::alloc_coherent(n),
        crate::drivers::rknpu::mem::alloc_coherent(cols),
        crate::drivers::rknpu::mem::alloc_coherent(output_bytes),
    ) else {
        res.ran = true;
        res.dispatch_err = true;
        res.mismatches = rows;
        return res;
    };

    let regcmd = unsafe { core::slice::from_raw_parts_mut(regcmd_dma.va(), regcmd_dma.len()) };
    let weights = unsafe { core::slice::from_raw_parts_mut(weight_dma.va() as *mut i8, n) };
    let input = unsafe { core::slice::from_raw_parts_mut(input_dma.va() as *mut i8, cols) };
    let output = unsafe {
        core::slice::from_raw_parts_mut(
            output_dma.va() as *mut i32,
            output_dma.len() / core::mem::size_of::<i32>(),
        )
    };
    if template.len() > regcmd.len() || template.len() < INT8_OUTPUT_ADDR_BYTE + 4 {
        res.ran = true;
        res.dispatch_err = true;
        res.mismatches = rows;
        return res;
    }
    regcmd[..template.len()].copy_from_slice(template);
    for r in 0..rows {
        for c in 0..cols {
            weights[selftest_tiled_index(r, c, cols)] = selftest_w(r, c);
        }
    }
    for (c, slot) in input.iter_mut().enumerate() {
        *slot = selftest_x(c);
    }
    if patch_le32(regcmd, INT8_INPUT_ADDR_BYTE, input_dma.iova()).is_err()
        || patch_le32(regcmd, INT8_WEIGHT_ADDR_BYTE, weight_dma.iova()).is_err()
        || patch_le32(regcmd, INT8_OUTPUT_ADDR_BYTE, output_dma.iova()).is_err()
    {
        res.ran = true;
        res.dispatch_err = true;
        res.mismatches = rows;
        return res;
    }

    weight_dma.sync_to_device();
    input_dma.sync_to_device();
    regcmd_dma.sync_to_device();
    ensure_npu_clock_once();

    res.ran = true;
    let base = crate::kernel::memory::RK3588_NPU_CORE_BASES[core];
    res.core_enable = crate::drivers::rknpu::job::pc_core_enable_value(core).unwrap_or(0);
    let snapshot = |res: &mut CoreMatvecBenchResult| {
        use crate::drivers::rknpu::regs;
        res.int_status = unsafe { ((base + regs::INT_STATUS) as *const u32).read_volatile() };
        res.int_raw = unsafe { ((base + regs::INT_RAW_STATUS) as *const u32).read_volatile() };
        res.task_status = unsafe { ((base + regs::PC_TASK_STATUS) as *const u32).read_volatile() };
        res.pc_data_addr = unsafe { ((base + regs::PC_DATA_ADDR) as *const u32).read_volatile() };
        res.pc_data_amount =
            unsafe { ((base + regs::PC_DATA_AMOUNT) as *const u32).read_volatile() };
    };
    let t0 = crate::arch::aarch64::counter_value();
    for _ in 0..iters {
        for item in output.iter_mut().take(rows) {
            *item = 0;
        }
        output_dma.sync_to_device();
        ensure_npu_reset_once();
        if crate::drivers::rknpu::job::submit_and_wait(
            base,
            &regcmd[..template.len()],
            regcmd_dma.iova(),
            input_dma.iova(),
            2_000_000,
        )
        .is_err()
        {
            res.dispatch_err = true;
            res.mismatches = rows;
            snapshot(&mut res);
            return res;
        }
    }
    let elapsed = crate::arch::aarch64::counter_value().wrapping_sub(t0);
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    res.per_submit_us = elapsed.saturating_mul(1_000_000) / freq / iters as u64;
    if elapsed > 0 {
        res.mib_per_s =
            (n as u64).saturating_mul(iters as u64).saturating_mul(freq) / elapsed / (1024 * 1024);
    }
    snapshot(&mut res);
    output_dma.sync_from_device();

    let mut mism = 0usize;
    let mut first_exp = 0i32;
    let mut first_got = 0i32;
    for (r, &got) in output.iter().take(rows).enumerate() {
        let mut acc = 0i32;
        for c in 0..cols {
            acc += selftest_w(r, c) as i32 * selftest_x(c) as i32;
        }
        if acc != got {
            if mism == 0 {
                first_exp = acc;
                first_got = got;
            }
            mism += 1;
        }
    }
    res.mismatches = mism;
    res.first_expected = first_exp;
    res.first_got = first_got;
    res.passed = mism == 0;
    res
}

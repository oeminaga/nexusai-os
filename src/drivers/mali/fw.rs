//! CSF firmware blob parsing (PURE: no `crate::` refs) + MCU boot (#[cfg none], Task 11).
//! Source: panthor `panthor_fw.c`. Magic 0xc3f13a6e.
//!
//! Layout (real panthor binary format):
//!   header(20): magic@0, minor@4, major@5, pad@6..8, version_hash@8, pad@12..16, size@16
//!   entries from offset 20, walked until off>=size stepping by entry_size=(ehdr>>8)&0xff
//!   entry type = ehdr & 0xff; IFACE type = 0
//!   IFACE body: flags@+4, va.start@+8, va.end@+12, data.start@+16, data.end@+20
//!
//!   PURE half (host-mountable): FwError / FwSection / FwHeader / parse_header / SectionIter
//!   HARDWARE half (#[cfg(target_os = "none")]): load_and_boot / read_glb_version / global_init

pub const FW_MAGIC: u32 = 0xc3f1_3a6e;
/// Shared-region MCU virtual base; the IFACE section mapped here holds the
/// global control interface (panthor CSF_MCU_SHARED_REGION_START).
pub const CSF_MCU_SHARED_REGION_START: u32 = 0x0400_0000;
/// IFACE entry flags (panthor CSF_FW_BINARY_IFACE_ENTRY_*).
pub const IFACE_FLAG_RD: u32 = 1 << 0;
pub const IFACE_FLAG_WR: u32 = 1 << 1;
pub const IFACE_FLAG_EX: u32 = 1 << 2;
pub const IFACE_FLAG_SHARED: u32 = 1 << 30;
pub const IFACE_FLAG_ZERO: u32 = 1 << 31;

const ENTRY_TYPE_IFACE: u32 = 0; // CSF_FW_BINARY_ENTRY_TYPE_IFACE
const HEADER_SIZE: usize = 20; // magic,minor,major,pad16,version_hash,pad32,size
const IFACE_ENTRY_SIZE: usize = 24; // 4-byte ehdr + 5 u32 body fields

#[derive(Debug, PartialEq, Eq)]
pub enum FwError {
    BadMagic,
    Truncated,
    BadSection,
}

#[derive(Copy, Clone, Debug)]
pub struct FwSection {
    /// MCU virtual address (va.start).
    pub va: u32,
    /// Mapped size = va.end - va.start (BO size to allocate).
    pub map_size: u32,
    /// Byte offset of the section data within the blob (data.start).
    pub data_off: u32,
    /// Bytes of real data = data.end - data.start (rest is zero-fill).
    pub data_size: u32,
    pub flags: u32,
}

impl FwSection {
    pub fn is_shared(&self) -> bool {
        self.flags & IFACE_FLAG_SHARED != 0 && self.va == CSF_MCU_SHARED_REGION_START
    }
    pub fn is_zero(&self) -> bool {
        self.flags & IFACE_FLAG_ZERO != 0
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FwHeader {
    pub version_hash: u32,
    total_size: usize,
    entries_off: usize,
}

fn rd_u32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

pub fn parse_header(blob: &[u8]) -> Result<FwHeader, FwError> {
    let magic = rd_u32(blob, 0).ok_or(FwError::Truncated)?;
    if magic != FW_MAGIC {
        return Err(FwError::BadMagic);
    }
    let version_hash = rd_u32(blob, 8).ok_or(FwError::Truncated)?;
    let total_size = rd_u32(blob, 16).ok_or(FwError::Truncated)? as usize;
    if total_size > blob.len() || total_size < HEADER_SIZE {
        return Err(FwError::Truncated);
    }
    // Walk entries once to validate bounds (variable stride = entry_size byte).
    let mut off = HEADER_SIZE;
    while off + 4 <= total_size {
        let ehdr = rd_u32(blob, off).ok_or(FwError::Truncated)?;
        let entry_size = ((ehdr >> 8) & 0xff) as usize;
        if entry_size < 4 || off + entry_size > total_size {
            return Err(FwError::BadSection);
        }
        if (ehdr & 0xff) == ENTRY_TYPE_IFACE {
            if entry_size < IFACE_ENTRY_SIZE {
                return Err(FwError::BadSection);
            }
            let data_start = rd_u32(blob, off + 16).ok_or(FwError::Truncated)?;
            let data_end = rd_u32(blob, off + 20).ok_or(FwError::Truncated)?;
            if data_end < data_start || data_end as usize > blob.len() {
                return Err(FwError::BadSection);
            }
        }
        off += entry_size;
    }
    Ok(FwHeader {
        version_hash,
        total_size,
        entries_off: HEADER_SIZE,
    })
}

impl FwHeader {
    pub fn sections<'a>(&self, blob: &'a [u8]) -> SectionIter<'a> {
        SectionIter {
            blob,
            off: self.entries_off,
            end: self.total_size,
        }
    }
}

pub struct SectionIter<'a> {
    blob: &'a [u8],
    off: usize,
    end: usize,
}

impl<'a> Iterator for SectionIter<'a> {
    type Item = FwSection;
    fn next(&mut self) -> Option<FwSection> {
        while self.off + 4 <= self.end {
            let base = self.off;
            let ehdr = rd_u32(self.blob, base)?;
            let entry_size = ((ehdr >> 8) & 0xff) as usize;
            if entry_size < 4 {
                return None;
            }
            self.off += entry_size;
            if (ehdr & 0xff) == ENTRY_TYPE_IFACE && entry_size >= IFACE_ENTRY_SIZE {
                let flags = rd_u32(self.blob, base + 4)?;
                let va_start = rd_u32(self.blob, base + 8)?;
                let va_end = rd_u32(self.blob, base + 12)?;
                let data_start = rd_u32(self.blob, base + 16)?;
                let data_end = rd_u32(self.blob, base + 20)?;
                return Some(FwSection {
                    va: va_start,
                    map_size: va_end.saturating_sub(va_start),
                    data_off: data_start,
                    data_size: data_end.saturating_sub(data_start),
                    flags,
                });
            }
            // non-IFACE entry: skip
        }
        None
    }
}

/// Pure global-interface helpers (offsets + address math). Field offsets are
/// CONFIRM anchors vs panthor `panthor_fw_global_control/input/output_iface`.
pub mod glb {
    use super::CSF_MCU_SHARED_REGION_START;

    // Offsets within the global CONTROL block — derived from panthor
    // `struct panthor_fw_global_control_iface` (all u32, in order):
    //   version@0x0, features@0x4, input_va@0x8, output_va@0xC, ...
    pub const GLB_VERSION_OFF: usize = 0x0; // control->version
    pub const GLB_INPUT_VA_OFF: usize = 0x8; // control->input_va
    pub const GLB_OUTPUT_VA_OFF: usize = 0xC; // control->output_va

    // Offsets within the INPUT block — panthor `panthor_fw_global_input_iface`
    // (naturally packed; u64 core_en_mask is 8-aligned at 0x18):
    //   req@0x0, ack_irq_mask@0x4, doorbell_req@0x8, ack@0xC,
    //   progress_timer@0x10, poweroff_timer@0x14, core_en_mask(u64)@0x18,
    //   ... idle_timer@0x80.
    pub const GLB_REQ_OFF: usize = 0x0; // input->req
    pub const GLB_ACK_IRQ_MASK_OFF: usize = 0x4; // input->ack_irq_mask
    pub const GLB_DOORBELL_REQ_OFF: usize = 0x8; // input->doorbell_req (CSG slot bitmask)
    /// Host ack of MCU-initiated event requests. Must be written to mirror
    /// `GLB_MCU_REQ_OFF`; follow with a global doorbell ring to unblock the MCU.
    pub const GLB_HOST_ACK_OFF: usize = 0x0C; // input->ack (host acks MCU→Host events)
    pub const GLB_PROGRESS_TIMER_OFF: usize = 0x10; // input->progress_timer
    pub const GLB_POWEROFF_TIMER_OFF: usize = 0x14; // input->poweroff_timer
    pub const GLB_CORE_EN_MASK_OFF: usize = 0x18; // input->core_en_mask (u64)
    pub const GLB_IDLE_TIMER_OFF: usize = 0x80; // input->idle_timer

    // Offset within the OUTPUT block — panthor `panthor_fw_global_output_iface`:
    //   ack@0x0, fault_status@0x4, doorbell_ack@0x8, req@0xC, ...
    pub const GLB_ACK_OFF: usize = 0x0; // output->ack
    pub const GLB_DOORBELL_ACK_OFF: usize = 0x8; // output->doorbell_ack (echoes doorbell_req)
    /// MCU-initiated event requests to the host (e.g. SYNC_UPDATE, IDLE_EVENT).
    /// Poll this after every global doorbell ring; if non-zero, write the value
    /// into `GLB_HOST_ACK_OFF` and ring the global doorbell to unblock the MCU.
    pub const GLB_MCU_REQ_OFF: usize = 0x0C; // output->req (MCU→Host events)

    // GLB_REQ config/enable bits — panthor `GLB_*` #defines (verbatim).
    pub const GLB_CFG_PROGRESS_TIMER: u32 = 1 << 1;
    pub const GLB_CFG_ALLOC_EN: u32 = 1 << 2;
    pub const GLB_CFG_POWEROFF_TIMER: u32 = 1 << 3;
    pub const GLB_COUNTER_EN: u32 = 1 << 7;
    pub const GLB_PING: u32 = 1 << 8;
    pub const GLB_IDLE_EN: u32 = 1 << 10;

    /// Map an MCU virtual address in the shared region to a CPU address, given
    /// the shared section's MCU base and its CPU mapping base. None if `va` is
    /// below the shared base (outside the mapped region).
    pub fn mcu_va_to_cpu(va: u32, shared_va_base: u32, shared_cpu_base: usize) -> Option<usize> {
        if va < shared_va_base {
            return None;
        }
        let _ = CSF_MCU_SHARED_REGION_START;
        shared_cpu_base.checked_add((va - shared_va_base) as usize)
    }

    /// Decode a CSF interface version: (major, minor, patch).
    pub fn glb_version_parts(v: u32) -> (u8, u8, u16) {
        (
            ((v >> 24) & 0xff) as u8,
            ((v >> 16) & 0xff) as u8,
            (v & 0xffff) as u16,
        )
    }
}

// ── Hardware-only: MCU boot + global interface init ───────────────────────────
// All code below is gated on bare-metal (`target_os = "none"`).
// Global-interface address is discovered from the firmware interface entries at
// load time — finalise against panthor_fw.c during on-silicon bring-up.
// These stubs are the accepted M0 state; they will time out on real hardware
// until global-iface discovery is wired in Task 13 / bring-up.

#[cfg(target_os = "none")]
use super::{mem::Bo, power::MaliError, regs};

#[cfg(target_os = "none")]
use core::sync::atomic::{AtomicUsize, Ordering};

#[cfg(target_os = "none")]
/// CPU address of the firmware shared section (global control block), set by
/// `load_and_boot` once the shared IFACE section is mapped.
static GLB_CONTROL_CPU: AtomicUsize = AtomicUsize::new(0);

/// Load CSF firmware sections into mapped BOs, boot the MCU, and return the
/// firmware version read from the global interface (non-zero => boot succeeded).
///
/// `base`         — GPU MMIO base (e.g. `memory::RK3588_MALI_GPU_BASE`).
/// `mcu_sections` — pre-allocated BOs (one per section-load entry, same order
///                  as the firmware blob's entry table), already mapped into the
///                  MCU address space by the caller (Task 13).
/// `blob`         — raw firmware blob bytes (from `super::blobs::csf_firmware()`).
///
/// # Errors
/// * `FirmwareAbsent`  — `mali-stub-blobs` sentinel is active; no real firmware.
/// * `FirmwareBad`     — parse_header failed, or section count > BO array length,
///                       or section payload out-of-bounds in the blob.
/// * `McuBootFailed`   — MCU did not reach boot-done within the poll cap.
///
/// Boot-done is detected by polling `read_glb_version` until non-zero (panthor's
/// firmware-booted signal). The poll is bounded (2 000 000 iterations) to avoid an
/// infinite hang. Requires a real `mali_csffw.bin` and the per-section AS0
/// page-table mapping (see `init()` Step 5) for the MCU to fetch the firmware.
/// Silicon-verified on an Orange Pi 5B 2026-06-29 (see the `mali::init` banner).
#[cfg(target_os = "none")]
pub fn load_and_boot(base: usize, mcu_sections: &[Bo], blob: &[u8]) -> Result<u32, MaliError> {
    // 1. Refuse to proceed with stub blobs — no real firmware to load.
    if super::blobs::is_stub() {
        return Err(MaliError::FirmwareAbsent);
    }

    // 2. Parse the firmware header (pure fn — no MMIO, host-safe).
    let hdr = parse_header(blob).map_err(|_| MaliError::FirmwareBad)?;

    // 3. Copy each section's bytes into its mapped BO.
    //    Both bounds are checked: BO array membership and source slice within blob.
    for (i, sec) in hdr.sections(blob).enumerate() {
        let bo = mcu_sections.get(i).ok_or(MaliError::FirmwareBad)?;
        let src_end = (sec.data_off as usize)
            .checked_add(sec.data_size as usize)
            .ok_or(MaliError::FirmwareBad)?;
        let src = blob
            .get(sec.data_off as usize..src_end)
            .ok_or(MaliError::FirmwareBad)?;
        if src.len() > bo.len {
            return Err(MaliError::FirmwareBad);
        }
        // SAFETY: bo.cpu_va is a coherent DRAM region allocated by
        // mem::alloc_bo (Task 10 / Task 13) and src is within blob bounds.
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), bo.cpu_va as *mut u8, src.len());
        }
        // The BO is a CACHED coherent mapping (rknpu::mem::alloc_coherent uses manual
        // cache maintenance). The MCU fetches firmware from DRAM via the GPU, so the
        // CPU's copied bytes AND the zero-fill must be cleaned to DRAM before the MCU
        // starts — otherwise the MCU reads stale/zero firmware (MCU_STATUS=ENABLED but
        // the global interface never comes up). DC CIVAC + DSB SY over the whole BO.
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
        if sec.is_shared() {
            GLB_CONTROL_CPU.store(bo.cpu_va, Ordering::Release);
        }
    }

    // 4. Boot the MCU exactly as panthor `panthor_fw_start`: clear stale JOB IRQ,
    //    unmask JOB_INT_GLOBAL_IF (the MCU may require the IRQ enabled to proceed),
    //    then kick MCU_CONTROL = AUTO.
    // SAFETY: base is the GPU MMIO base (bare-metal only).
    unsafe {
        ((base + regs::JOB_INT_CLEAR) as *mut u32).write_volatile(0xFFFF_FFFF);
        ((base + regs::JOB_INT_MASK) as *mut u32).write_volatile(regs::JOB_INT_GLOBAL_IF);
        ((base + regs::MCU_CONTROL) as *mut u32).write_volatile(regs::MCU_CONTROL_AUTO);
    }

    // 5. Wait for boot-done. Primary signal (panthor): the MCU raises
    //    JOB_INT_GLOBAL_IF in the JOB IRQ block — an MMIO bit, so it is immune to
    //    the DRAM cache-coherency issues that make control->version unreliable.
    //    Bounded cheap poll; on fire, ack the IRQ and return the (now-published)
    //    global-interface version. Fall back to a non-zero control->version once if
    //    the IRQ never arrives (covers an offset still being tuned).
    for _ in 0..5_000_000_u32 {
        // SAFETY: MMIO read of the JOB IRQ raw status.
        let st = unsafe { ((base + regs::JOB_INT_RAWSTAT) as *const u32).read_volatile() };
        if st & regs::JOB_INT_GLOBAL_IF != 0 {
            unsafe {
                ((base + regs::JOB_INT_CLEAR) as *mut u32).write_volatile(regs::JOB_INT_GLOBAL_IF);
            }
            return Ok(unsafe { read_glb_version(base) });
        }
        core::hint::spin_loop();
    }
    // Fallback: maybe the boot-done IRQ path needs tuning — check version directly.
    let ver = unsafe { read_glb_version(base) };
    if ver != 0 {
        return Ok(ver);
    }

    Err(MaliError::McuBootFailed)
}

/// Read `control->version` from the firmware global-interface control block.
///
/// The control block is the shared IFACE section (`va == CSF_MCU_SHARED_REGION_START`),
/// whose CPU address `load_and_boot` stashed in `GLB_CONTROL_CPU`. Returns 0 if the
/// shared section hasn't been mapped yet (so `load_and_boot` times out rather than
/// dereferencing a null/stale pointer). Non-zero version = firmware booted.
#[cfg(target_os = "none")]
unsafe fn read_glb_version(_base: usize) -> u32 {
    let ctrl = GLB_CONTROL_CPU.load(Ordering::Acquire);
    if ctrl == 0 {
        return 0; // shared section not mapped yet
    }
    // The shared control block is a CACHED coherent mapping; invalidate before
    // reading so we observe the MCU's DRAM write rather than a stale cached 0.
    // DC CIVAC won't write back a clean line (the CPU never writes version).
    crate::arch::aarch64::flush_data_cache_range(ctrl, ctrl + 0x40);
    core::ptr::read_volatile((ctrl + glb::GLB_VERSION_OFF) as *const u32)
}

/// CPU address of the shared global-interface control block (0 if no shared
/// section was identified during `load_and_boot`). Diagnostic accessor.
#[cfg(target_os = "none")]
pub fn glb_control_cpu() -> usize {
    GLB_CONTROL_CPU.load(Ordering::Acquire)
}

/// Initialise the global interface: set GLB_REQ bits (enable cores + timers),
/// ring the global doorbell, poll GLB_ACK.
///
/// Resolves the input/output blocks from `control->input_va`/`output_va` (via the
/// stashed shared-section pointer), sets `core_en_mask` + timers + `ack_irq_mask`,
/// toggles the GLB_REQ enable bits (ALLOC_EN | POWEROFF/PROGRESS timer | IDLE_EN |
/// COUNTER_EN), rings the global doorbell, and bounded-polls `output->ack`.
/// Offsets/bits are the panthor-grounded `glb::*` consts. Silicon-verified on an
/// Orange Pi 5B 2026-06-29 (MCU_CONTROL=AUTO, CSF_DOORBELL=0x80000, timer values
/// all pinned on silicon; see the `mali::init` banner).
#[cfg(target_os = "none")]
pub fn global_init(base: usize) -> Result<(), MaliError> {
    let ctrl = GLB_CONTROL_CPU.load(Ordering::Acquire);
    if ctrl == 0 {
        return Err(MaliError::FirmwareBad);
    }
    // SAFETY: ctrl is the mapped shared control block (set in load_and_boot).
    unsafe {
        // Resolve input/output blocks from control->input_va / output_va (MCU VAs).
        let input_va = core::ptr::read_volatile((ctrl + glb::GLB_INPUT_VA_OFF) as *const u32);
        let output_va = core::ptr::read_volatile((ctrl + glb::GLB_OUTPUT_VA_OFF) as *const u32);
        let input = glb::mcu_va_to_cpu(input_va, CSF_MCU_SHARED_REGION_START, ctrl)
            .ok_or(MaliError::FirmwareBad)?;
        let output = glb::mcu_va_to_cpu(output_va, CSF_MCU_SHARED_REGION_START, ctrl)
            .ok_or(MaliError::FirmwareBad)?;

        let want = glb::GLB_CFG_ALLOC_EN
            | glb::GLB_CFG_POWEROFF_TIMER
            | glb::GLB_CFG_PROGRESS_TIMER
            | glb::GLB_IDLE_EN
            | glb::GLB_COUNTER_EN;

        // Enable all present shader cores. CONFIRM anchor: panthor sets
        // core_en_mask = gpu_info.shader_present; all-ones lets the firmware mask
        // to the cores actually present until SHADER_PRESENT is wired.
        core::ptr::write_volatile((input + glb::GLB_CORE_EN_MASK_OFF) as *mut u64, u64::MAX);
        // Timers disabled (0) for the minimal bring-up. CONFIRM: panthor programs
        // hysteresis values; 0 = disabled, tolerated for first boot.
        core::ptr::write_volatile((input + glb::GLB_PROGRESS_TIMER_OFF) as *mut u32, 0);
        core::ptr::write_volatile((input + glb::GLB_POWEROFF_TIMER_OFF) as *mut u32, 0);
        core::ptr::write_volatile((input + glb::GLB_IDLE_TIMER_OFF) as *mut u32, 0);
        // Tell the firmware which acks we care about.
        core::ptr::write_volatile((input + glb::GLB_ACK_IRQ_MASK_OFF) as *mut u32, want);

        // Toggle GLB_REQ enable bits (ack starts 0, so set == toggle for init).
        let req_ptr = (input + glb::GLB_REQ_OFF) as *mut u32;
        let cur = core::ptr::read_volatile(req_ptr);
        core::ptr::write_volatile(req_ptr, cur | want);

        // CRITICAL: the GLB input block is in the shared region which the GPU/MCU
        // accesses non-coherently; we wrote it through the CACHED CPU mapping, so it
        // must be cleaned to DRAM before the MCU reads the request — else the MCU
        // sees a stale request and never acks (GlbAckTimeout). Flush the whole input
        // block (DC CIVAC + DSB SY) before ringing the doorbell.
        crate::arch::aarch64::flush_data_cache_range(input, input + 0x100);

        // Ring the global doorbell (CONFIRM: CSF_DOORBELL offset + value).
        ((base + regs::CSF_DOORBELL) as *mut u32).write_volatile(1);

        // Bounded-poll output->ack until the requested bits are acknowledged.
        // Invalidate before each read so we observe the MCU's DRAM write to ack
        // (the output block is cached on the CPU side; the MCU writes it via DRAM).
        let ack_ptr = (output + glb::GLB_ACK_OFF) as *const u32;
        for _ in 0..2_000_000_u32 {
            crate::arch::aarch64::flush_data_cache_range(output, output + 0x40);
            if core::ptr::read_volatile(ack_ptr) & want == want {
                // Clear the JOB_INT_GLOBAL_IF bit the MCU raised to signal ACK.
                // Without this the MCU has a pending unacknowledged global IRQ which
                // prevents it from servicing subsequent group-management doorbells
                // (CSG START rings arrive but the MCU never processes them —
                // evidenced by JOB_INT_RAWSTAT=0x80000000 at CSG kick time on silicon).
                ((base + regs::JOB_INT_CLEAR) as *mut u32).write_volatile(regs::JOB_INT_GLOBAL_IF);
                return Ok(());
            }
            core::hint::spin_loop();
        }
    }
    Err(MaliError::GlbAckTimeout)
}

/// Mali-G610 MP4 GPU — thin probe/caps shim (JM model retired; CSF model in src/drivers/mali/).
///
/// The Job-Manager (JM) register block and all JM methods (`submit_job`,
/// `poll_job_slot`, `soft_stop`, `hard_stop`, `JobSlot`, `JOB_IRQ_*`,
/// `JS0_BASE` / `JS_SLOT_STRIDE` / `JS_*`) have been DELETED as part of the
/// JM→CSF migration (Task 13, 2026-06-19).
///
/// The CSF model lives in `src/drivers/mali/` (panthor-derived).
///
/// What remains here: `GpuId`, `GpuCaps`, `probe` (the pre-CSF probe that
/// validated the MMIO window) — kept for backwards-compatibility with any code
/// that checked ENABLE_MALI_GPU before the CSF flag was introduced.
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_MALI_GPU;

// ---------------------------------------------------------------------------
// Register map — GPU control block only (JM block 0x1000–0x17FF removed).
// ---------------------------------------------------------------------------
mod gpu_reg {
    pub const GPU_ID: usize = 0x0000;
    pub const L2_FEATURES: usize = 0x0004;
    pub const TILER_FEATURES: usize = 0x000C;
    pub const MEM_FEATURES: usize = 0x0010;
    pub const MMU_FEATURES: usize = 0x0014;
    pub const AS_PRESENT: usize = 0x0018;
    pub const GPU_STATUS: usize = 0x0034;
    pub const GPU_IRQ_RAWSTAT: usize = 0x0020;
    pub const GPU_IRQ_CLEAR: usize = 0x0024;
    pub const GPU_IRQ_MASK: usize = 0x0028;
    pub const SHADER_PRESENT_LO: usize = 0x0100;
    pub const L2_PRESENT_LO: usize = 0x0120;
    pub const L2_READY_LO: usize = 0x0160;
    pub const L2_PWRON_LO: usize = 0x01A0;
    pub const SHADER_READY_LO: usize = 0x0140;
    pub const TILER_PRESENT_LO: usize = 0x0110;
    pub const TILER_READY_LO: usize = 0x0150;
    pub const SHADER_PWRON_LO: usize = 0x0180;
    pub const TILER_PWRON_LO: usize = 0x0190;
    pub const SHADER_PWROFF_LO: usize = 0x01C0;
    pub const TILER_PWROFF_LO: usize = 0x01D0;
    pub const L2_PWROFF_LO: usize = 0x01E0;
    // MMU registers
    pub const MMU_IRQ_RAWSTAT: usize = 0x2000;
    pub const MMU_IRQ_CLEAR: usize = 0x2004;
    pub const MMU_IRQ_MASK: usize = 0x2008;
    pub const AS0_BASE: usize = 0x2400;
    pub const AS_STRIDE: usize = 0x0040;
    pub const AS_TRANSTAB_LO: usize = 0x00;
    pub const AS_TRANSTAB_HI: usize = 0x04;
    pub const AS_MEMATTR_LO: usize = 0x08;
    pub const AS_MEMATTR_HI: usize = 0x0C;
    pub const AS_COMMAND: usize = 0x18;
    pub const AS_FAULTSTATUS: usize = 0x1C;
    pub const AS_FAULTADDRESS_LO: usize = 0x20;
    pub const AS_FAULTADDRESS_HI: usize = 0x24;
    pub const AS_STATUS: usize = 0x28;
}

// GPU_COMMAND register offset and values (non-JM subset kept for soft-reset / cache flush)
const GPU_COMMAND: usize = 0x0030;
const GPU_CMD_SOFT_RESET: u32 = 0x01;
const GPU_CMD_CLEAN_INV_CACHES: u32 = 0x09;

// GPU_IRQ bits
const GPU_IRQ_RESET_COMPLETED: u32 = 1 << 8;
const GPU_IRQ_CLEAN_CACHES_COMPLETED: u32 = 1 << 17;

// AS_COMMAND values
const AS_CMD_UPDATE: u32 = 0x01;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// GPU product ID decoded from GPU_ID register.
#[derive(Copy, Clone, Debug)]
pub struct GpuId {
    pub product_id: u16,
    pub version_major: u8,
    pub version_minor: u8,
    pub version_status: u8,
}

impl GpuId {
    fn from_raw(raw: u32) -> Self {
        Self {
            product_id: ((raw >> 16) & 0xFFFF) as u16,
            version_major: ((raw >> 12) & 0xF) as u8,
            version_minor: ((raw >> 4) & 0xFF) as u8,
            version_status: (raw & 0xF) as u8,
        }
    }

    pub fn is_g610(&self) -> bool {
        self.product_id != 0 && self.product_id != 0xFFFF
    }
}

/// GPU power state.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GpuPowerState {
    Off,
    Booting,
    Ready,
    Active,
    Fault,
}

/// Capabilities reported by the GPU hardware.
#[derive(Copy, Clone, Debug)]
pub struct GpuCaps {
    pub id: GpuId,
    pub num_shader_cores: u8,
    pub num_l2_slices: u8,
    pub num_address_spaces: u8,
    pub l2_line_size: u32,
    pub tiler_features: u32,
}

/// GPU controller instance (CSF model; JM methods removed).
pub struct MaliGpu {
    base: usize,
    state: GpuPowerState,
    caps: GpuCaps,
}

impl MaliGpu {
    pub const fn new() -> Self {
        Self {
            base: 0,
            state: GpuPowerState::Off,
            caps: GpuCaps {
                id: GpuId {
                    product_id: 0,
                    version_major: 0,
                    version_minor: 0,
                    version_status: 0,
                },
                num_shader_cores: 0,
                num_l2_slices: 0,
                num_address_spaces: 0,
                l2_line_size: 0,
                tiler_features: 0,
            },
        }
    }

    unsafe fn read32(&self, off: usize) -> u32 {
        ((self.base + off) as *const u32).read_volatile()
    }

    unsafe fn write32(&self, off: usize, val: u32) {
        ((self.base + off) as *mut u32).write_volatile(val);
    }

    fn count_bits(mask: u32) -> u8 {
        let mut n = 0u8;
        let mut m = mask;
        while m != 0 {
            n += 1;
            m &= m - 1;
        }
        n
    }

    /// Probe whether the Mali GPU is present at the expected MMIO address.
    pub fn probe() -> bool {
        if !ENABLED {
            return false;
        }
        let base = memory::RK3588_MALI_GPU_BASE;
        let val = unsafe { (base as *const u32).read_volatile() };
        val != 0 && val != 0xFFFF_FFFF
    }

    /// Initialise the GPU: soft reset, power on L2 → read capabilities.
    ///
    /// JM step 4 (shader/tiler power-on) and step 5 (job manager config)
    /// have been REMOVED — the CSF model in `src/drivers/mali/` owns bring-up.
    /// This thin init reads topology caps and leaves the GPU in a known state.
    pub fn init(&mut self) -> Result<GpuCaps, ()> {
        if !ENABLED {
            return Err(());
        }
        self.base = memory::RK3588_MALI_GPU_BASE;
        self.state = GpuPowerState::Booting;

        unsafe {
            // Step 1: Read GPU ID
            let id_raw = self.read32(gpu_reg::GPU_ID);
            self.caps.id = GpuId::from_raw(id_raw);

            // Step 2: Soft reset
            self.write32(gpu_reg::GPU_IRQ_CLEAR, 0xFFFF_FFFF);
            self.write32(gpu_reg::GPU_IRQ_MASK, GPU_IRQ_RESET_COMPLETED);
            ((self.base + GPU_COMMAND) as *mut u32).write_volatile(GPU_CMD_SOFT_RESET);
            let mut done = false;
            for _ in 0..1_000_000 {
                let raw = self.read32(gpu_reg::GPU_IRQ_RAWSTAT);
                if raw & GPU_IRQ_RESET_COMPLETED != 0 {
                    done = true;
                    break;
                }
                core::hint::spin_loop();
            }
            if !done {
                self.state = GpuPowerState::Fault;
                return Err(());
            }
            self.write32(gpu_reg::GPU_IRQ_CLEAR, GPU_IRQ_RESET_COMPLETED);

            // Step 3: Read topology
            let shader_present = self.read32(gpu_reg::SHADER_PRESENT_LO);
            let l2_present = self.read32(gpu_reg::L2_PRESENT_LO);
            let as_present = self.read32(gpu_reg::AS_PRESENT);
            let l2_features = self.read32(gpu_reg::L2_FEATURES);
            let tiler_features = self.read32(gpu_reg::TILER_FEATURES);

            self.caps.num_shader_cores = Self::count_bits(shader_present);
            self.caps.num_l2_slices = Self::count_bits(l2_present);
            self.caps.num_address_spaces = Self::count_bits(as_present);
            self.caps.l2_line_size = 1 << ((l2_features & 0xFF) + 2);
            self.caps.tiler_features = tiler_features;
            // NOTE: JM step 4 (shader/tiler/L2 power-on) and step 5 (JM IRQ config)
            // REMOVED — owned by the CSF bring-up path in src/drivers/mali/.
        }

        self.state = GpuPowerState::Ready;
        Ok(self.caps)
    }

    /// Set up an MMU address space with a page table base.
    pub fn setup_address_space(&self, as_idx: u8, transtab: u64, memattr: u64) -> Result<(), ()> {
        if self.state != GpuPowerState::Ready && self.state != GpuPowerState::Active {
            return Err(());
        }
        if as_idx >= self.caps.num_address_spaces {
            return Err(());
        }
        let as_base = gpu_reg::AS0_BASE + (as_idx as usize) * gpu_reg::AS_STRIDE;
        unsafe {
            self.write32(as_base + gpu_reg::AS_TRANSTAB_LO, transtab as u32);
            self.write32(as_base + gpu_reg::AS_TRANSTAB_HI, (transtab >> 32) as u32);
            self.write32(as_base + gpu_reg::AS_MEMATTR_LO, memattr as u32);
            self.write32(as_base + gpu_reg::AS_MEMATTR_HI, (memattr >> 32) as u32);
            self.write32(as_base + gpu_reg::AS_COMMAND, AS_CMD_UPDATE);
        }
        Ok(())
    }

    /// Flush and invalidate all GPU caches.
    pub fn flush_caches(&self) -> Result<(), ()> {
        unsafe {
            self.write32(gpu_reg::GPU_IRQ_CLEAR, GPU_IRQ_CLEAN_CACHES_COMPLETED);
            ((self.base + GPU_COMMAND) as *mut u32).write_volatile(GPU_CMD_CLEAN_INV_CACHES);
            for _ in 0..500_000 {
                if self.read32(gpu_reg::GPU_IRQ_RAWSTAT) & GPU_IRQ_CLEAN_CACHES_COMPLETED != 0 {
                    self.write32(gpu_reg::GPU_IRQ_CLEAR, GPU_IRQ_CLEAN_CACHES_COMPLETED);
                    return Ok(());
                }
                core::hint::spin_loop();
            }
        }
        Err(())
    }

    /// Power down the GPU: shader cores → tiler → L2 cache.
    pub fn shutdown(&mut self) {
        if self.state == GpuPowerState::Off {
            return;
        }
        unsafe {
            let shader_present = self.read32(gpu_reg::SHADER_PRESENT_LO);
            self.write32(gpu_reg::SHADER_PWROFF_LO, shader_present);
            for _ in 0..100_000 {
                if self.read32(gpu_reg::SHADER_READY_LO) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            let tiler_present = self.read32(gpu_reg::TILER_PRESENT_LO);
            self.write32(gpu_reg::TILER_PWROFF_LO, tiler_present);
            for _ in 0..100_000 {
                if self.read32(gpu_reg::TILER_READY_LO) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            let l2_present = self.read32(gpu_reg::L2_PRESENT_LO);
            self.write32(gpu_reg::L2_PWROFF_LO, l2_present);
            for _ in 0..100_000 {
                if self.read32(gpu_reg::L2_READY_LO) == 0 {
                    break;
                }
                core::hint::spin_loop();
            }
            self.write32(gpu_reg::GPU_IRQ_MASK, 0);
            self.write32(gpu_reg::MMU_IRQ_MASK, 0);
        }
        self.state = GpuPowerState::Off;
    }

    pub fn power_state(&self) -> GpuPowerState {
        self.state
    }

    pub fn caps(&self) -> &GpuCaps {
        &self.caps
    }
}

// ---------------------------------------------------------------------------
// Global state
// ---------------------------------------------------------------------------
static mut GPU: MaliGpu = MaliGpu::new();

pub fn gpu() -> &'static mut MaliGpu {
    unsafe { &mut GPU }
}

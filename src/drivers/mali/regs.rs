//! Mali-G610 (Valhall CSF) register-map constants.
//!
//! PURE: no `crate::` refs — host-`#[path]`-includable.
//! Source: panthor `panthor_gpu_regs.h` / `panthor_fw_regs.h` / `panthor_mmu_regs.h`
//! (Linux drivers/gpu/drm/panthor). Offsets are from the GPU base 0xFB00_0000.

// ── GPU control block ───────────────────────────────────────────────────────
pub const GPU_ID: usize = 0x0000;
pub const GPU_L2_FEATURES: usize = 0x0004;
pub const GPU_CSF_ID: usize = 0x001C;
pub const GPU_IRQ_RAWSTAT: usize = 0x0020;
pub const GPU_IRQ_CLEAR: usize = 0x0024;
pub const GPU_IRQ_MASK: usize = 0x0028;
pub const GPU_COMMAND: usize = 0x0030;
pub const GPU_STATUS: usize = 0x0034;
pub const GPU_FAULT_STATUS: usize = 0x003C;
pub const GPU_FAULT_ADDRESS_LO: usize = 0x0040;
pub const SHADER_PRESENT_LO: usize = 0x0100;
pub const SHADER_PRESENT_HI: usize = 0x0104;
pub const TILER_PRESENT_LO: usize = 0x0110;
pub const TILER_PRESENT_HI: usize = 0x0114;
pub const L2_PRESENT_LO: usize = 0x0120;
pub const SHADER_READY_LO: usize = 0x0140; // shader cores powered and ready (panthor_gpu_regs.h)
pub const TILER_READY_LO: usize = 0x0150; // tiler cores powered and ready
pub const L2_READY_LO: usize = 0x0160;
pub const SHADER_PWRON_LO: usize = 0x0180; // host-side shader power-on (panthor_gpu_regs.h SHADER_PWRON)
pub const TILER_PWRON_LO: usize = 0x0190; // host-side tiler power-on (panthor_gpu_regs.h TILER_PWRON)
pub const L2_PWRON_LO: usize = 0x01A0;

// GPU_COMMAND values.
// Valhall CSF encodes commands as GPU_CMD_DEF(type, payload) = type | (payload << 8)
// (panthor_gpu_regs.h), NOT the flat Job-Manager values. SOFT_RESET = GPU_CMD_DEF(1, 1)
// = 0x101 (type 1 = reset, payload 1 = soft); the old flat 0x01 is payload 0 → the GPU
// ignores it and GPU_IRQ_RESET_COMPLETED never fires (on-silicon ResetTimeout).
pub const GPU_CMD_SOFT_RESET: u32 = 0x101; // GPU_CMD_DEF(1, 1)
                                           // CSF cache flush is GPU_CMD_DEF(4, l2 | lsc<<4 | oth<<8) with
                                           // CACHE_CLEAN=1 / CACHE_INV=2 per domain (panthor_gpu_regs.h
                                           // GPU_FLUSH_CACHES): clean+invalidate on L2/LSC/other = payload
                                           // 0x333 → 4 | 0x333<<8. The old flat 0x09 was the stale
                                           // Job-Manager value (fixed 2026-10-25 against panthor_gpu_regs.h).
                                           // Only used by the deferred compute self-test (Step 6).
pub const GPU_CMD_CLEAN_INV_CACHES: u32 = 0x3_3304;

// GPU_IRQ bits
pub const GPU_IRQ_RESET_COMPLETED: u32 = 1 << 8;
pub const GPU_IRQ_POWER_CHANGED: u32 = 1 << 9;
pub const GPU_IRQ_CLEAN_CACHES_COMPLETED: u32 = 1 << 17;

// ── MMU / address-space block (AS register offsets filled in Task 3) ─────────
pub const MMU_AS0_BASE: usize = 0x2400; // AS0; stride AS_STRIDE between slots
pub const AS_STRIDE: usize = 0x0040;

// ── MMU address-space register offsets (relative to MMU_AS0_BASE + n*AS_STRIDE) ──
// Source: panthor panthor_mmu_regs.h (Linux drivers/gpu/drm/panthor).
pub const AS_TRANSTAB_LO: usize = 0x00;
pub const AS_TRANSTAB_HI: usize = 0x04;
pub const AS_MEMATTR_LO: usize = 0x08;
pub const AS_MEMATTR_HI: usize = 0x0C;
pub const AS_COMMAND: usize = 0x18;
pub const AS_FAULTSTATUS: usize = 0x1C;
pub const AS_FAULTADDRESS_LO: usize = 0x20; // AS fault VA low (panthor_mmu_regs.h)
pub const AS_FAULTADDRESS_HI: usize = 0x24;
pub const AS_STATUS: usize = 0x28;
pub const AS_TRANSCFG_LO: usize = 0x30; // verified: AS_TRANSCFG(as) = MMU_AS(as) + 0x30
pub const AS_TRANSCFG_HI: usize = 0x34; // (panthor_mmu_regs.h, 2026-10-25)

// AS_COMMAND values
pub const AS_CMD_UPDATE: u32 = 0x01;

// AS_STATUS bits
pub const AS_STATUS_ACTIVE: u32 = 1 << 0;

// ── CSF MCU control + global interface ───────────────────────────────────────
// Transcribed from panthor `panthor_fw_regs.h`
// (Linux drivers/gpu/drm/panthor, DRM panthor driver).
// Mark uncertain offsets with // CONFIRM — finalise vs panthor_fw_regs.h on hardware.
// panthor_fw_regs.h: MCU_CONTROL_BASE = 0x700; MCU_CONTROL @ +0x0, MCU_STATUS @ +0x4.
pub const MCU_CONTROL: usize = 0x0700;
pub const MCU_STATUS: usize = 0x0704;
// MCU_CONTROL values (panthor_fw_regs.h): DISABLE=0, ENABLE=1, AUTO=2.
// panthor fw_start writes AUTO. Our previous 0x01 was ENABLE — the wrong mode,
// so the MCU never auto-booted the global interface (on-silicon McuBootFailed).
pub const MCU_CONTROL_DISABLE: u32 = 0;
pub const MCU_CONTROL_ENABLE: u32 = 1;
pub const MCU_CONTROL_AUTO: u32 = 2;
// MCU_STATUS values (panthor_fw_regs.h).
pub const MCU_STATUS_DISABLED: u32 = 0;
pub const MCU_STATUS_ENABLED: u32 = 1;
pub const MCU_STATUS_HALT: u32 = 2;
pub const MCU_STATUS_FATAL: u32 = 3;

// Global interface (GLB) offsets are within the firmware-described shared
// memory region, NOT fixed MMIO — discovered from firmware interface entries
// at load time (panthor_fw.c: panthor_fw_load → glb_iface pointer).
// Field offsets live in `fw::glb` (verified against panthor_fw.h
// panthor_fw_global_{control,input,output}_iface: version@control+0x0,
// req@input+0x0, ack@output+0x0). The wrong CONFIRM-tagged duplicates that
// used to live here (req=0x08/ack=0x0C) were removed 2026-10-25 — nothing
// referenced them.

// JOB interrupt block (panthor panthor_fw_regs.h: JOB_INT_BASE=0x1000) — the MCU
// raises JOB_INT_GLOBAL_IF when the global interface is ready (boot-done). This is
// an MMIO bit, cache-immune, and is how panthor_fw_start detects boot (NOT polling
// control->version in DRAM). Per-block IRQ offsets (panthor_device.h):
// INT_RAWSTAT=0x0, INT_CLEAR=0x4, INT_MASK=0x8, INT_STAT=0xc.
pub const JOB_INT_BASE: usize = 0x1000;
pub const JOB_INT_RAWSTAT: usize = JOB_INT_BASE; // +0x0
pub const JOB_INT_CLEAR: usize = JOB_INT_BASE + 0x4;
pub const JOB_INT_MASK: usize = JOB_INT_BASE + 0x8;
pub const JOB_INT_STAT: usize = JOB_INT_BASE + 0xc;
pub const JOB_INT_GLOBAL_IF: u32 = 1 << 31;

// CSF doorbell register (MMIO, relative to GPU base).
// panthor_fw_regs.h: CSF_DOORBELL(i) = 0x80000 + i*0x10000; the global doorbell is
// id 0 (CSF_GLB_DOORBELL_ID). Previous 0x0800 was wrong by ~256x.
pub const CSF_DOORBELL: usize = 0x80000;

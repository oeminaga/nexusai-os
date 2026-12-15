//! Mali-G610 (Valhall CSF) GPU driver — in-house, studying panthor/Tyr/Mesa.
//! See docs/superpowers/specs/2026-06-19-mali-g610-m0-compute-skeleton-design.md

pub mod blobs {
    include!(concat!(env!("OUT_DIR"), "/mali_blobs.rs"));
}
pub mod csf;
pub mod desc;
pub mod fw;
/// Auto-generated v10 (Valhall CSF) descriptor packers (tools/mali_genxml_to_rust.py).
pub mod genxml_v10;
pub mod graphics;
pub mod mem;
pub mod mmu;
pub mod power;
pub mod regs;
pub mod tiler;

#[cfg(target_os = "none")]
pub mod compute;

pub use power::MaliError;

#[cfg(target_os = "none")]
use crate::kernel::memory;

use core::sync::atomic::{AtomicBool, Ordering};

/// Set once `init()` completes successfully (MCU booted, global init done).
/// Read by the GL acceleration layer (`kernel::glaccel`) to decide whether
/// compute offload is usable.  Never cleared — the driver has no teardown.
static INITIALIZED: AtomicBool = AtomicBool::new(false);

/// True after a successful `mali::init()` (silicon-verified compute path).
pub fn is_ready() -> bool {
    INITIALIZED.load(Ordering::Acquire)
}

/// Probe whether a Mali GPU responds at the expected MMIO base.
/// Host builds (no MMIO) always return false.
#[cfg(target_os = "none")]
pub fn probe() -> bool {
    if !memory::ENABLE_MALI_CSF {
        return false;
    }
    let v = unsafe { (memory::RK3588_MALI_GPU_BASE as *const u32).read_volatile() };
    v != 0 && v != 0xFFFF_FFFF
}

#[cfg(not(target_os = "none"))]
pub fn probe() -> bool {
    false
}

/// Full CSF bring-up: power → reset → L2 → firmware sections + AS0 → MCU
/// boot → global init → compute self-test.
///
/// Called from `src/main.rs` (added by the controller, gated on `mali-csf` feature).
/// A GPU failure **never** blocks boot — the caller uses `let _ = mali::init(&mut uart)`.
///
/// Silicon status (Orange Pi 5B, 2026-06-29): MCU boot + global_init, CSG/CS
/// submit/fence, GPU MMU AS1, and the RUN_COMPUTE fill/rect/blit paths are
/// verified working.  The tiler/IDVS graphics path (RUN_FULLSCREEN) remains
/// blocked — see docs/superpowers/plans/2026-06-28-mali-compute-fb-fill.md.
#[cfg(target_os = "none")]
pub fn init(uart: &mut crate::drivers::uart::Uart) -> Result<(), power::MaliError> {
    use core::fmt::Write as _;

    if !memory::ENABLE_MALI_CSF {
        uart.write_line("mali: init skipped (mali-csf feature not enabled)");
        return Err(power::MaliError::FirmwareAbsent);
    }

    let base = memory::RK3588_MALI_GPU_BASE;

    // ── Step 1: Power + clocks ────────────────────────────────────────────────
    power::bring_up(uart)?;

    // ── Step 2: Read GPU_ID FIRST — the real proof the rail + clocks are live ──
    // A valid Valhall product id (Mali-G610 reads ~0xa867_xxxx) means VDD_GPU is
    // powered and the GPU MMIO @0xFB00_0000 is accessible; 0x0000_0000 or
    // 0xFFFF_FFFF means it is NOT powered (rail off / domain off). Read BEFORE
    // soft_reset so the id ALWAYS prints — previously a non-responding GPU made
    // soft_reset time out and return via `?` before the GPU_ID line ever ran,
    // which is why the boot log showed no id.
    uart.write_line("mali: reading GPU_ID @0xFB000000 (rail/clock proof) ...");
    let id = unsafe { (base as *const u32).read_volatile() };
    let _ = write!(uart, "mali: GPU_ID={:#010x}\n", id);
    if id == 0 || id == 0xFFFF_FFFF {
        // Not powered/accessible: programming the rail over SPI2 is genuinely
        // required (our boot chain has no U-Boot to honor `regulator-boot-on`).
        // Bail cleanly instead of timing out in soft_reset against a dead GPU.
        uart.write_line("mali: GPU not responding (rail off?) — aborting bring-up");
        return Err(power::MaliError::PowerTimeout);
    }

    // ── Step 3: Soft reset ────────────────────────────────────────────────────
    match power::soft_reset(base) {
        Ok(()) => uart.write_line("mali: soft_reset OK"),
        Err(e) => {
            let _ = write!(uart, "mali: soft_reset FAILED ({:?})\n", e);
            return Err(e);
        }
    }

    // ── Step 4: L2 power-on (CSF: best-effort, MCU owns L2) ────────────────────
    // On Valhall CSF the L2/shader cores are powered by the MCU firmware via the
    // global interface (core_en_mask in global_init), NOT by host L2_PWRON poking
    // — that L2_PRESENT/L2_PWRON/L2_READY path is the old Job-Manager (Bifrost)
    // model. Probe L2_PRESENT for info and try the host power-on, but do NOT block
    // CSF bring-up if it doesn't complete: the MCU takes over power management once
    // it boots. (First-silicon evidence: GPU_ID reads but host L2 poll never
    // satisfies, which kept the AS0 step unreached.)
    // kbase (the RK3588 BSP driver) host-powers L2 before enabling the MCU (part of
    // its PM poweron). Keep the host L2 power-on; best-effort so a non-completing
    // poll never blocks bring-up.
    let l2_present = unsafe { ((base + regs::L2_PRESENT_LO) as *const u32).read_volatile() };
    let _ = write!(uart, "mali: L2_PRESENT_LO={:#010x}\n", l2_present);
    if power::l2_power_on(base).is_err() {
        uart.write_line("mali: WARN — host L2 power-on did not complete, proceeding");
    } else {
        uart.write_line("mali: L2 powered (host)");
    }

    // Power on shader + tiler cores before MCU boot so the MCU finds them ready.
    // On Valhall CSF the host writes SHADER_PWRON_LO / TILER_PWRON_LO; the MCU
    // manages power-DOWN but NOT power-UP.  Without this, RUN_FRAGMENT stalls
    // because SHADER_READY_LO stays 0 (confirmed on-silicon 2026-06-24).
    let shader_present =
        unsafe { ((base + regs::SHADER_PRESENT_LO) as *const u32).read_volatile() };
    let tiler_present = unsafe { ((base + regs::TILER_PRESENT_LO) as *const u32).read_volatile() };
    let _ = write!(
        uart,
        "mali: SHADER_PRESENT={:#010x} TILER_PRESENT={:#010x}\n",
        shader_present, tiler_present
    );
    match power::shader_tiler_power_on(base, shader_present, tiler_present) {
        Ok(()) => {
            let sr = unsafe { ((base + regs::SHADER_READY_LO) as *const u32).read_volatile() };
            let tr = unsafe { ((base + regs::TILER_READY_LO) as *const u32).read_volatile() };
            let _ = write!(
                uart,
                "mali: shader/tiler powered: SHADER_READY={:#010x} TILER_READY={:#010x}\n",
                sr, tr
            );
        }
        Err(_) => {
            let sr = unsafe { ((base + regs::SHADER_READY_LO) as *const u32).read_volatile() };
            let tr = unsafe { ((base + regs::TILER_READY_LO) as *const u32).read_volatile() };
            let _ = write!(
                uart,
                "mali: WARN — shader/tiler power-on timeout: SHADER_READY={:#010x} TILER_READY={:#010x}, proceeding\n",
                sr, tr
            );
        }
    }

    // ── Step 5: Firmware section mapping + AS0 + MCU boot + global-init ────────
    let blob = blobs::csf_firmware().ok_or(power::MaliError::FirmwareAbsent)?;
    let hdr = fw::parse_header(blob).map_err(|_| power::MaliError::FirmwareBad)?;

    // Back each FW section with coherent DRAM and record sec.va -> bo.pa.
    // (gpu BO allocator window is scratch for the BO backing; section placement
    // uses the firmware-specified sec.va, not a bump-allocated address.)
    let mut bo_alloc = mem::GpuVaAllocator::new(0x0400_0000, 0x0400_0000);
    let mut section_bos: [mem::Bo; 16] = [mem::Bo::null(); 16];
    let mut mapped: [mem::MappedSection; 16] = [mem::MappedSection {
        va: 0,
        pa: 0,
        map_size: 0,
        flags: 0,
    }; 16];
    let mut n_sec = 0usize;
    for sec in hdr.sections(blob) {
        if n_sec >= section_bos.len() {
            return Err(power::MaliError::FirmwareBad);
        }
        let bo = mem::alloc_bo(&mut bo_alloc, sec.map_size as usize)
            .ok_or(power::MaliError::FirmwareBad)?;
        section_bos[n_sec] = bo;
        mapped[n_sec] = mem::MappedSection {
            va: sec.va as u64,
            pa: bo.pa,
            map_size: sec.map_size,
            flags: sec.flags,
        };
        // Dump the firmware section layout once, so we can see each section's VA,
        // mapped size, data size, and flags (cache mode bits[4:3], RD/WR/EX bits
        // [2:0], SHARED bit30, ZERO bit31) — to verify the MCU's view of memory.
        let _ = write!(
            uart,
            "mali: sec[{}] va={:#x} sz={:#x} data={:#x} flags={:#x}\n",
            n_sec, sec.va, sec.map_size, sec.data_size, sec.flags
        );
        n_sec += 1;
    }

    // Dedicated queue-interface (QIF) page for the CSF ring-buffer insert/extract
    // counters. Place it in AS0 ABOVE every firmware section so the counters can
    // never alias a CS/CSG firmware interface (the old cs_*_va+0xC0 scheme overran
    // CS0's output iface and crashed the MCU into FATAL). RW + non-cacheable
    // (flags bits[4:3]=0 ⇒ MEMATTR_IDX_NC), matching the coherent iface treatment.
    if n_sec >= mapped.len() {
        return Err(power::MaliError::FirmwareBad);
    }
    let mut qif_top = 0u64;
    for m in &mapped[..n_sec] {
        let end = m.va + m.map_size as u64;
        if end > qif_top {
            qif_top = end;
        }
    }
    // QIF is two 4 KiB pages (input page 0, output page 1) per panthor's
    // queue-iface layout.
    const QIF_SIZE: usize = 0x2000;
    // CSG suspend buffers, AS0-resident (firmware advertises ~0x6400; 64 KiB each
    // is a comfortable margin and far smaller than the 1 MiB AS1 BOs).
    const FW_SUSPEND_SIZE: usize = 0x1_0000;
    if n_sec + 3 > mapped.len() {
        return Err(power::MaliError::FirmwareBad);
    }
    let qif_va = (qif_top + 0xFFF) & !0xFFF; // page-align above all firmware sections
    let qif_bo = mem::alloc_bo(&mut bo_alloc, QIF_SIZE).ok_or(power::MaliError::FirmwareBad)?;
    unsafe {
        core::ptr::write_bytes(qif_bo.cpu_va as *mut u8, 0, QIF_SIZE);
    }
    crate::arch::aarch64::flush_data_cache_range(qif_bo.cpu_va, qif_bo.cpu_va + QIF_SIZE);
    mapped[n_sec] = mem::MappedSection {
        va: qif_va,
        pa: qif_bo.pa,
        map_size: QIF_SIZE as u32,
        flags: mmu::FW_RD | mmu::FW_WR,
    };
    n_sec += 1;
    csf::set_qif(qif_bo.cpu_va, qif_va as u32);

    // AS0 suspend + protm-suspend buffers, contiguous above the QIF page.
    let suspend_va = qif_va + QIF_SIZE as u64;
    let suspend_bo =
        mem::alloc_bo(&mut bo_alloc, FW_SUSPEND_SIZE).ok_or(power::MaliError::FirmwareBad)?;
    mapped[n_sec] = mem::MappedSection {
        va: suspend_va,
        pa: suspend_bo.pa,
        map_size: FW_SUSPEND_SIZE as u32,
        flags: mmu::FW_RD | mmu::FW_WR,
    };
    n_sec += 1;
    let protm_va = suspend_va + FW_SUSPEND_SIZE as u64;
    let protm_bo =
        mem::alloc_bo(&mut bo_alloc, FW_SUSPEND_SIZE).ok_or(power::MaliError::FirmwareBad)?;
    mapped[n_sec] = mem::MappedSection {
        va: protm_va,
        pa: protm_bo.pa,
        map_size: FW_SUSPEND_SIZE as u32,
        flags: mmu::FW_RD | mmu::FW_WR,
    };
    n_sec += 1;
    csf::set_fw_suspend(
        suspend_va as u32,
        suspend_bo.len,
        protm_va as u32,
        protm_bo.len,
    );
    let _ = write!(
        uart,
        "mali: QIF va={:#x} | suspend va={:#x} | protm va={:#x}\n",
        qif_va, suspend_va, protm_va
    );

    // Build AS0 page tables (sec.va -> bo.pa) and activate them.
    let mmu_features = unsafe { ((base + 0x14) as *const u32).read_volatile() };
    let va_bits = mmu_features & 0xFF;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x1000_0000, 0x0100_0000); // table backing scratch
    let l0_pa = mmu::map_mcu_sections(&mut tbl_alloc, &mapped[..n_sec])?;
    mmu::program_as0(base, l0_pa, mmu::transcfg(va_bits, true), mmu::memattr())?;
    let _ = write!(
        uart,
        "mali: AS0 programmed (l0={:#x}, va_bits={})\n",
        l0_pa, va_bits
    );
    // Baseline AS_FAULTSTATUS BEFORE the MCU boots — if it already equals the value
    // we see after the boot attempt, the fault is stale/pre-existing; if it's 0 here
    // and non-zero after, the MCU caused a fresh fault during firmware fetch.
    let fs_pre = unsafe {
        ((base + regs::MMU_AS0_BASE + regs::AS_FAULTSTATUS) as *const u32).read_volatile()
    };
    let _ = write!(uart, "mali: AS_FAULTSTATUS pre-boot={:#010x}\n", fs_pre);

    let ver = match fw::load_and_boot(base, &section_bos[..n_sec], blob) {
        Ok(v) => v,
        Err(e) => {
            // MCU_STATUS tells us whether the AUTO kick actually started the MCU
            // (DISABLED=0/ENABLED=1/HALT=2/FATAL=3); AS_FAULTSTATUS/ADDR localizes
            // any MMU fault during the firmware fetch for the next iteration.
            unsafe {
                let mcu_st = ((base + regs::MCU_STATUS) as *const u32).read_volatile();
                let fs = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTSTATUS) as *const u32)
                    .read_volatile();
                let fa_lo = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTADDRESS_LO) as *const u32)
                    .read_volatile();
                let fa_hi = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTADDRESS_HI) as *const u32)
                    .read_volatile();
                let irq = ((base + regs::GPU_IRQ_RAWSTAT) as *const u32).read_volatile();
                let job_irq = ((base + regs::JOB_INT_RAWSTAT) as *const u32).read_volatile();
                let _ = write!(
                    uart,
                    "mali: MCU boot failed ({:?}); MCU_STATUS={:#x} JOB_INT_RAWSTAT={:#x} GPU_IRQ_RAWSTAT={:#x} AS_FAULTSTATUS={:#010x} FAULTADDR={:#010x}{:08x}\n",
                    e, mcu_st, job_irq, irq, fs, fa_hi, fa_lo
                );
                // Comprehensive global-interface dump: ctrl=0 → is_shared() matched no
                // section; else the 8 control words show what the firmware/MCU
                // populated (version@0, features@4, input_va@8, output_va@C,
                // group_num@10, group_stride@14, ...). A delayed re-read of version
                // tells us whether the MCU is just slow (poll too short).
                let ctrl = fw::glb_control_cpu();
                if ctrl != 0 {
                    crate::arch::aarch64::flush_data_cache_range(ctrl, ctrl + 0x40);
                    let _ = write!(uart, "mali: glb_control_cpu={:#x} ctrl[0..8]=", ctrl);
                    for i in 0..8usize {
                        let w = core::ptr::read_volatile((ctrl + i * 4) as *const u32);
                        let _ = write!(uart, "{:#x} ", w);
                    }
                    let _ = write!(uart, "\n");
                    // Wait ~100 ms and re-read version in case the MCU boot is slow.
                    crate::arch::aarch64::wait_cycles(
                        crate::arch::aarch64::counter_frequency_hz() / 10,
                    );
                    crate::arch::aarch64::flush_data_cache_range(ctrl, ctrl + 0x40);
                    let v_after = core::ptr::read_volatile(ctrl as *const u32);
                    let st_after = ((base + regs::MCU_STATUS) as *const u32).read_volatile();
                    let _ = write!(
                        uart,
                        "mali: after ~100ms: version={:#x} MCU_STATUS={:#x}\n",
                        v_after, st_after
                    );
                } else {
                    let _ = write!(
                        uart,
                        "mali: glb_control_cpu=0 (no shared section identified)\n"
                    );
                }
            }
            return Err(e);
        }
    };
    // load_and_boot only returns Ok if JOB_INT_GLOBAL_IF fired or version!=0 — i.e.
    // the CSF firmware MCU completed boot. Announce it before the global-interface
    // handshake so a global_init failure no longer hides the boot success.
    let _ = write!(uart, "mali: *** MCU BOOTED *** glb_version={:#x}\n", ver);
    match fw::global_init(base) {
        Ok(()) => {
            uart.write_line("mali: global_init OK — CSF firmware fully operational");
        }
        Err(e) => {
            let _ = write!(uart, "mali: global_init FAILED ({:?})\n", e);
            // Dump the global-interface state to characterize the handshake failure:
            // control[0..8] (version/features/input_va/output_va/group_num/stride/...)
            // and, if resolvable, output->ack vs input->req.
            let ctrl = fw::glb_control_cpu();
            if ctrl != 0 {
                crate::arch::aarch64::flush_data_cache_range(ctrl, ctrl + 0x40);
                let _ = write!(uart, "mali: ctrl[0..8]=");
                for i in 0..8usize {
                    let w = unsafe { core::ptr::read_volatile((ctrl + i * 4) as *const u32) };
                    let _ = write!(uart, "{:#x} ", w);
                }
                let _ = write!(uart, "\n");
            }
            return Err(e);
        }
    }

    // ── Step 6: Compute self-test ─────────────────────────────────────────────
    let mut va2 = mem::GpuVaAllocator::new(0x0100_0000, 0x0100_0000); // app VM window
    match compute::run_selftest(base, &mut va2) {
        Ok(()) => {
            uart.write_line("mali: compute self-test PASS");
            INITIALIZED.store(true, Ordering::Release);
            Ok(())
        }
        Err(power::MaliError::FirmwareAbsent) => {
            // sqr_i32 compute shader blob not staged (MCU firmware itself is real and
            // running). Run `make stage-mali-compute-shaders` to populate the blob.
            uart.write_line(
                "mali: compute self-test SKIP — sqr_i32 shader blob not staged (MCU OK)",
            );
            INITIALIZED.store(true, Ordering::Release);
            Ok(())
        }
        Err(e) => {
            let _ = write!(uart, "mali: compute self-test FAIL ({:?})\n", e);
            // Dump GPU_FAULT_STATUS + AS_FAULTSTATUS to aid hardware iteration.
            unsafe {
                let fs = ((base + regs::GPU_FAULT_STATUS) as *const u32).read_volatile();
                let _ = write!(uart, "mali: GPU_FAULT_STATUS={:#010x}\n", fs);
                let afs = ((base + regs::MMU_AS0_BASE + regs::AS_FAULTSTATUS) as *const u32)
                    .read_volatile();
                let _ = write!(uart, "mali: AS_FAULTSTATUS={:#010x}\n", afs);
            }
            Err(e)
        }
    }
}

/// Clear the display to `color` (ARGB / XRGB 32-bit word) using the Mali GPU,
/// then flip the VOP2 plane to the GPU-rendered render target.
///
/// Returns `true` on success, `false` if the GPU clear fails or no active VOP2
/// plane is found (e.g. U-Boot did not initialise one).
///
/// # Hardware-iteration note
/// This is the end-to-end scaffold for the "GPU clears a framebuffer → VOP2
/// scanout" milestone.  The first on-silicon run should succeed once
/// `clear_to_color` converges on the correct FBD / RT descriptor field layout
/// (see `graphics.rs` `// HW-ITER:` anchors and the grounding doc).
///
/// HARDWARE-UNVERIFIED — requires an Orange Pi 5 boot test.
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
pub fn gpu_clear(color: u32, uart: &mut crate::drivers::uart::Uart) -> bool {
    // Geometry: inherit whatever plane U-Boot configured.
    let (w, h, stride_bytes, yrgb_off, stride_raw) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (
                p.width as u16,
                p.height as u16,
                (p.stride as u32) * 4, // VIR stores stride-in-pixels; *4 = bytes for XRGB8888
                p.yrgb_off,
                p.stride as u32,
            ),
            None => {
                uart.write_line(
                    "mali: gpu_clear ERR — no active VOP2 plane (probe_uboot_plane None)",
                );
                return false;
            }
        };
    csf::log_kv(uart, "mali: plane w      ", w as u64);
    csf::log_kv(uart, "mali: plane h      ", h as u64);
    csf::log_kv(uart, "mali: VIR raw(px)  ", stride_raw as u64);
    csf::log_kv(uart, "mali: stride_bytes ", stride_bytes as u64);
    csf::log_kv(uart, "mali: plane yrgboff", yrgb_off as u64);

    // Read the existing VOP2 framebuffer PA from YRGB_MST. VOP2 is already
    // scanning this address, so the GPU clear must target this physical range
    // directly. Do not full-frame CPU-fill; that masks GPU writeback failures.
    let fb_pa = unsafe {
        let vop2_base = 0xFDD9_0000usize;
        ((vop2_base + yrgb_off) as *const u32).read_volatile() as usize
    };
    csf::log_kv(uart, "mali: vop2_fb_pa   ", fb_pa as u64);
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_clear ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }

    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    match graphics::clear_physical_to_color(
        base,
        &mut va,
        w,
        h,
        stride_bytes,
        color,
        fb_pa,
        fb_pa as u64,
        uart,
    ) {
        Ok((rt_pa, samples)) => {
            csf::log_kv(uart, "mali: rt_pa        ", rt_pa);
            csf::log_kv(uart, "mali: RT pixel[0]  ", samples[0] as u64);
            csf::log_kv(uart, "mali: RT pixel[mid]", samples[1] as u64);
            csf::log_kv(uart, "mali: RT pixel[last]", samples[2] as u64);
            if graphics::clear_samples_match(samples, color) {
                uart.write_line("mali: GPU render verified on live VOP2 framebuffer");
                true
            } else {
                uart.write_line(
                    "mali: GPU render FAILED pixel verification — CSF drained/sync signalled but RT unchanged",
                );
                uart.write_line(
                    "mali: clear-only RUN_FRAGMENT path produced no color writeback on RK3588/G610",
                );
                false
            }
        }
        Err(e) => {
            uart.write(b"mali: GPU render FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}

/// Fullscreen fragment-shader clear of the display to `color` (ARGB / XRGB 32-bit
/// word) using the Mali GPU, then verify the render target pixels.
///
/// Returns `true` on success, `false` if the fullscreen pass fails.
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
pub fn gpu_fullscreen_clear(color: u32, uart: &mut crate::drivers::uart::Uart) -> bool {
    let (w, h, stride_bytes, yrgb_off, stride_raw) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (
                p.width as u16,
                p.height as u16,
                (p.stride as u32) * 4,
                p.yrgb_off,
                p.stride as u32,
            ),
            None => {
                uart.write_line(
                    "mali: gpu_fullscreen_clear ERR — no active VOP2 plane (probe_uboot_plane None)",
                );
                return false;
            }
        };
    csf::log_kv(uart, "mali: fullscreen plane w      ", w as u64);
    csf::log_kv(uart, "mali: fullscreen plane h      ", h as u64);
    csf::log_kv(uart, "mali: fullscreen VIR raw(px)  ", stride_raw as u64);
    csf::log_kv(uart, "mali: fullscreen stride_bytes ", stride_bytes as u64);
    csf::log_kv(uart, "mali: fullscreen plane yrgboff", yrgb_off as u64);

    let fb_pa = unsafe {
        let vop2_base = 0xFDD9_0000usize;
        ((vop2_base + yrgb_off) as *const u32).read_volatile() as usize
    };
    csf::log_kv(uart, "mali: fullscreen vop2_fb_pa   ", fb_pa as u64);
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_fullscreen_clear ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }

    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    match graphics::fullscreen_physical_to_color(
        base,
        &mut va,
        w,
        h,
        stride_bytes,
        color,
        fb_pa,
        fb_pa as u64,
        uart,
    ) {
        Ok((rt_pa, samples)) => {
            csf::log_kv(uart, "mali: fullscreen rt_pa        ", rt_pa);
            csf::log_kv(uart, "mali: fullscreen RT pixel[0]  ", samples[0] as u64);
            csf::log_kv(uart, "mali: fullscreen RT pixel[mid]", samples[1] as u64);
            csf::log_kv(uart, "mali: fullscreen RT pixel[last]", samples[2] as u64);
            if graphics::clear_samples_match(samples, color) {
                uart.write_line("mali: fullscreen GPU render verified on live VOP2 framebuffer");
                true
            } else {
                uart.write_line(
                    "mali: fullscreen GPU render FAILED pixel verification — CSF drained/sync signalled but RT unchanged",
                );
                false
            }
        }
        Err(e) => {
            uart.write(b"mali: fullscreen GPU render FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fullscreen shader missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}

/// Compute-shader framebuffer fill of the display to `color` (XRGB 32-bit word) using the Mali
/// GPU, then verify the render target pixels. A RUN_COMPUTE dispatch writes the colour to every
/// pixel directly — sidestepping the (blocked) tiler that `gpu_fullscreen_clear` depends on.
///
/// Returns `true` on success, `false` if the compute pass fails.
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
pub fn gpu_compute_clear(color: u32, uart: &mut crate::drivers::uart::Uart) -> bool {
    let (w, h, stride_bytes, yrgb_off, stride_raw) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (
                p.width as u16,
                p.height as u16,
                (p.stride as u32) * 4,
                p.yrgb_off,
                p.stride as u32,
            ),
            None => {
                uart.write_line(
                    "mali: gpu_compute_clear ERR — no active VOP2 plane (probe_uboot_plane None)",
                );
                return false;
            }
        };
    csf::log_kv(uart, "mali: compute plane w      ", w as u64);
    csf::log_kv(uart, "mali: compute plane h      ", h as u64);
    csf::log_kv(uart, "mali: compute VIR raw(px)  ", stride_raw as u64);
    csf::log_kv(uart, "mali: compute stride_bytes ", stride_bytes as u64);
    csf::log_kv(uart, "mali: compute plane yrgboff", yrgb_off as u64);

    let fb_pa = unsafe {
        let vop2_base = 0xFDD9_0000usize;
        ((vop2_base + yrgb_off) as *const u32).read_volatile() as usize
    };
    csf::log_kv(uart, "mali: compute vop2_fb_pa   ", fb_pa as u64);
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_compute_clear ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }

    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    match graphics::compute_physical_to_color(
        base,
        &mut va,
        w,
        h,
        stride_bytes,
        color,
        fb_pa,
        fb_pa as u64,
        uart,
    ) {
        Ok((rt_pa, samples)) => {
            csf::log_kv(uart, "mali: compute rt_pa        ", rt_pa);
            csf::log_kv(uart, "mali: compute RT pixel[0]  ", samples[0] as u64);
            csf::log_kv(uart, "mali: compute RT pixel[mid]", samples[1] as u64);
            csf::log_kv(uart, "mali: compute RT pixel[last]", samples[2] as u64);
            if graphics::clear_samples_match(samples, color) {
                uart.write_line("mali: compute GPU render verified on live VOP2 framebuffer");
                true
            } else {
                uart.write_line(
                    "mali: compute GPU render FAILED pixel verification — CSF drained/sync signalled but RT unchanged",
                );
                false
            }
        }
        Err(e) => {
            uart.write(b"mali: compute GPU render FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fb_fill_cs shader missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}

/// Compute rectangle-fill of a framebuffer sub-region to `color` via the Mali GPU. Fills FB
/// pixels [rx, rx+rw) × [ry, ry+rh) (clamped to the live plane) with a 2D RUN_COMPUTE dispatch.
/// Same VOP2-plane discovery + 0xE0000000 guard as [`gpu_compute_clear`]. Returns true on success.
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
pub fn gpu_compute_fill(
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    let (w, h, stride_bytes, yrgb_off) = match crate::drivers::vop2_rk3588::probe_uboot_plane() {
        Some(p) => (
            p.width as u16,
            p.height as u16,
            (p.stride as u32) * 4,
            p.yrgb_off,
        ),
        None => {
            uart.write_line("mali: gpu_compute_fill ERR — no active VOP2 plane");
            return false;
        }
    };
    let fb_pa = unsafe { ((0xFDD9_0000usize + yrgb_off) as *const u32).read_volatile() as usize };
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_compute_fill ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }
    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    match graphics::compute_rect_fill_physical(
        base,
        &mut va,
        w,
        h,
        stride_bytes,
        rx,
        ry,
        rw,
        rh,
        color,
        fb_pa,
        fb_pa as u64,
        uart,
    ) {
        Ok(rt_pa) => {
            csf::log_kv(uart, "mali: compute-fill rt_pa  ", rt_pa);
            uart.write_line("mali: compute-fill OK");
            true
        }
        Err(e) => {
            uart.write(b"mali: compute-fill FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fb_rect_cs missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}

/// Compute BLIT to the live scanout: copies a w×h source (currently a synthetic gradient — the
/// real-time-video path will pass a camera/decoder frame) onto the framebuffer at (dst_x, dst_y)
/// via 2D RUN_COMPUTE. The GPU does the per-pixel move (LOAD src → STORE dst); the CPU never
/// touches the pixels. Same VOP2-plane probe + 0xE0000000 guard as the fill paths.
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
pub fn gpu_compute_blit(
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    let (fb_w, fb_h, stride_bytes, yrgb_off) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (
                p.width as u16,
                p.height as u16,
                (p.stride as u32) * 4,
                p.yrgb_off,
            ),
            None => {
                uart.write_line("mali: gpu_compute_blit ERR — no active VOP2 plane");
                return false;
            }
        };
    let fb_pa = unsafe { ((0xFDD9_0000usize + yrgb_off) as *const u32).read_volatile() as usize };
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_compute_blit ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }
    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    match graphics::compute_blit_physical(
        base,
        &mut va,
        fb_w,
        fb_h,
        stride_bytes,
        dst_x,
        dst_y,
        w,
        h,
        fb_pa,
        fb_pa as u64,
        false,
        uart,
    ) {
        Ok(rt_pa) => {
            csf::log_kv(uart, "mali: compute-blit rt_pa  ", rt_pa);
            uart.write_line("mali: compute-blit OK");
            true
        }
        Err(e) => {
            uart.write(b"mali: compute-blit FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fb_blit_cs missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}

/// Compute blit+scale from a REAL source frame in DRAM (camera/decoder/AI-annotated) to the live
/// scanout rect at (dst_x,dst_y), nearest-neighbour scaled — the general real-time-video call.
/// `src_pa` is the source frame's physical address, `src_stride_px` its row stride in pixels. The
/// GPU does the move+scale; the CPU never touches the pixels (frame is DRAM→DRAM, on-device only).
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
#[allow(clippy::too_many_arguments)]
pub fn gpu_compute_blit_from(
    src_pa: u64,
    src_w: u32,
    src_h: u32,
    src_stride_px: u32,
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
    quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    let (fb_w, fb_h, stride_bytes, yrgb_off) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (
                p.width as u16,
                p.height as u16,
                (p.stride as u32) * 4,
                p.yrgb_off,
            ),
            None => {
                uart.write_line("mali: gpu_compute_blit_from ERR — no active VOP2 plane");
                return false;
            }
        };
    let fb_pa = unsafe { ((0xFDD9_0000usize + yrgb_off) as *const u32).read_volatile() as usize };
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_compute_blit_from ERR — live VOP2 FB is not 0xE0000000");
        return false;
    }
    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
    // src_cpu_va = src_pa (identity DRAM mapping — only the GPU reads the source).
    match graphics::compute_blit_from_physical(
        base,
        &mut va,
        fb_w,
        fb_h,
        stride_bytes,
        src_pa,
        src_pa as usize,
        src_w,
        src_h,
        src_stride_px.saturating_mul(4),
        dst_x,
        dst_y,
        w,
        h,
        fb_pa,
        fb_pa as u64,
        quiet,
        uart,
    ) {
        Ok(rt_pa) => {
            if !quiet {
                csf::log_kv(uart, "mali: blit-from rt_pa     ", rt_pa);
                uart.write_line("mali: blit-from OK");
            }
            true
        }
        Err(e) => {
            uart.write(b"mali: blit-from FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fb_blit_cs missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            false
        }
    }
}

/// Persistent-context blit loop: create ONE [`graphics::BlitContext`] (pay alloc+map+program_as
/// once), then submit `n` frames through it with the hot path fully silenced. Proves the per-frame
/// setup (5.5–7 ms) is gone: the reported `perframe_us` should converge on the bare `run_group_clear`
/// floor (~0.7 ms @ a small rect) with NO per-frame allocation (no DMA-pool leak, no UART).
///
/// `sync` chooses the submit path: true = synchronous (block per frame); false = async
/// (`cs_kick` then wait at the next frame boundary, so the CPU does not stall between frames).
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
#[allow(clippy::too_many_arguments)]
pub fn gpu_blit_loop(
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
    n: u32,
    sync: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    let (fb_w, fb_h, stride_bytes, yrgb_off) =
        match crate::drivers::vop2_rk3588::probe_uboot_plane() {
            Some(p) => (
                p.width as u16,
                p.height as u16,
                (p.stride as u32) * 4,
                p.yrgb_off,
            ),
            None => {
                uart.write_line("mali: gpu_blit_loop ERR — no active VOP2 plane");
                return false;
            }
        };
    let fb_pa = unsafe { ((0xFDD9_0000usize + yrgb_off) as *const u32).read_volatile() as usize };
    if fb_pa != 0xE000_0000 {
        uart.write_line("mali: gpu_blit_loop ERR — live VOP2 FB is not expected 0xE0000000");
        return false;
    }
    let base = memory::RK3588_MALI_GPU_BASE;
    let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);

    // ── Create the persistent context ONCE (alloc + map_bos + program_as) ──────────────────────
    let t0 = crate::arch::aarch64::counter_value();
    let mut ctx = match graphics::blit_context_create_synthetic(
        base,
        &mut va,
        fb_w,
        fb_h,
        stride_bytes,
        dst_x,
        dst_y,
        w,
        h,
        fb_pa,
        fb_pa as u64,
        uart,
    ) {
        Ok(c) => c,
        Err(e) => {
            uart.write(b"mali: blit-loop create FAILED: ");
            uart.write_line(match e {
                power::MaliError::FirmwareAbsent => "FirmwareAbsent/fb_blit_cs missing",
                power::MaliError::FirmwareBad => "FirmwareBad",
                power::MaliError::GlbAckTimeout => "GlbAckTimeout",
                power::MaliError::CsTimeout => "CsTimeout",
                _ => "other",
            });
            return false;
        }
    };
    let t1 = crate::arch::aarch64::counter_value();

    // ── Per-frame loop — fully silent, ZERO per-frame alloc/map/program_as ──────────────────────
    let frames = n.max(1);
    let mut ok = true;
    let mut completed = 0u32;
    for _ in 0..frames {
        // sync: bind+kick+wait+terminate per frame (blocks). async: kick then wait — the split lets
        // the CPU overlap other work (NPU AI) between kick and wait in the real pipeline (Task 5).
        let r = if sync {
            graphics::blit_context_submit(&mut ctx, None, true, uart)
        } else {
            match graphics::blit_context_submit_async(&mut ctx, None, true, uart) {
                Ok(()) => graphics::blit_context_wait(&mut ctx, true, uart),
                Err(e) => Err(e),
            }
        };
        if r.is_err() {
            ok = false;
            break;
        }
        completed += 1;
    }
    let t2 = crate::arch::aarch64::counter_value();

    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let setup_us = (t1.wrapping_sub(t0)).wrapping_mul(1_000_000) / freq;
    let total_us = (t2.wrapping_sub(t1)).wrapping_mul(1_000_000) / freq;
    let per_frame_us = total_us / (completed.max(1) as u64);
    csf::log_kv(uart, "mali: blit-loop frames    ", completed as u64);
    csf::log_kv(uart, "mali: blit-loop sync      ", sync as u64);
    csf::log_kv(uart, "mali: blit-loop setup_us  ", setup_us);
    csf::log_kv(uart, "mali: blit-loop total_us  ", total_us);
    csf::log_kv(uart, "mali: blit-loop perframe_us", per_frame_us);
    ok
}

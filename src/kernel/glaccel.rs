//! GL ↔ Mali-compute acceleration bridge (RK3588 boards).
//!
//! Offloads the software GL backend's per-frame bandwidth hog — the
//! `gl_swap_buffers` present — to the Mali-G610's silicon-verified compute
//! path: a persistent `BlitContext` blits the GL color buffer straight into
//! the VOP2 scanout framebuffer at `memory::VGA_MMIO_BASE` (~0.7 ms/frame,
//! vs a multi-ms CPU convert+copy).
//!
//! Phase 4 (2026-09-25) adds the GUI present path: `present_compose` copies
//! the vga compose buffer (or a dirty row band of it) into a scanout buffer —
//! the page-flip chain's BACK buffer — through a persistent
//! `ComposeBlitContext` (`mali::graphics`), so the GUI's per-frame
//! compose→scanout copy can be owned by the GPU instead of RGA2/the CPU.
//!
//! Why present-only: the one-shot compute fill/blit wrappers reprogram the
//! GPU's AS1 page table per call, which would clobber the persistent blit
//! context's mapping (see `mmu::AS1_PROGRAM_GENERATION`).  Offloading
//! `glClear` needs a persistent fill context — a follow-up.  Triangle
//! rasterization stays on the CPU (the Mali tiler path is blocked on
//! silicon; a compute rasterizer is a separate project).
//!
//! Everything hardware-facing lives behind `#[cfg(all(target_os = "none",
//! feature = "mali-csf"))]`; host builds get inert stubs so the GL code and
//! its unit tests compile and run unchanged.

extern crate alloc;

/// True when Mali compute offload is live for the current GL context.
pub fn active() -> bool {
    imp::active()
}

/// Probe whether offload is possible (Mali driver up + native VOP2 scanout
/// with a 32-bit pixel format).  Cheap; safe to call at any time.
pub fn probe() -> bool {
    imp::probe()
}

/// Allocate the GPU-visible GL color buffer (page-aligned, PA-known,
/// CPU-writable).  Returns `(cpu_ptr, len)` for the software rasterizer to
/// render into.  Called once from `gles2::gl_init` when `probe()` is true.
///
/// The allocation is a Mali BO and deliberately never freed (driver
/// convention — BOs are leak-by-design, one per GL context lifetime).
pub fn alloc_color_buffer(w: u32, h: u32) -> Option<(*mut u8, usize)> {
    imp::alloc_color_buffer(w, h)
}

/// `(ptr, len)` of the accel color buffer for rasterizer target setup.
/// Null/0 when not active.
pub fn color_buffer_parts() -> (*mut u8, usize) {
    imp::color_buffer_parts()
}

/// Blit the GL color buffer to the scanout.  Returns false when the GPU
/// path failed (caller falls back to the CPU present).
pub fn present() -> bool {
    crate::drivers::vga::note_gui_plane_write();
    imp::present()
}

/// Blit the GL color buffer to the scanout surface at `dst_pa` (w×h,
/// physically addressed, < 4 GiB).  `present()` is the legacy wrapper pinning
/// `memory::VGA_MMIO_BASE`; a different destination forces a one-time
/// `GlOpsContext` rebuild (BOs leak-by-design, same convention as creation).
pub fn present_to(dst_pa: usize, w: u32, h: u32) -> bool {
    crate::drivers::vga::note_gui_plane_write();
    imp::present_to(dst_pa, w, h)
}

/// Phase 4 (2026-09-25): Mali compute copy of an XRGB8888 compose surface to
/// a scanout surface (both physically addressed, < 4 GiB, packed at `w`
/// pixels/row).  Called from the vga present path with either the full frame
/// or a dirty band (band-offset base PAs + band height `h` — a full-width row
/// band of a packed surface is itself such a surface).  Returns false when
/// the GPU path is unavailable or failed; the caller then falls back to the
/// RGA2 → CPU chain.  Exactly one owner completes each present.
pub fn present_compose(src_pa: usize, dst_pa: usize, w: u32, h: u32) -> bool {
    crate::drivers::vga::note_gui_plane_write();
    imp::present_compose(src_pa, dst_pa, w, h)
}

/// GPU fill of the whole GL color buffer.  `color` is the raw 32-bit pixel
/// in the buffer's memory order (BGRX).  Full-buffer only; false → CPU path.
pub fn clear(color: u32) -> bool {
    imp::clear(color)
}

// ── NXUI view3d shading on the Mali (2026-12-13, stage B) ─────────────────
//
// The textured `view3d` models resolve visibility on the CPU and write one
// two-word record per pixel; these entry points let `kernel::view3d_draw`
// hand the last step (records + baked atlas -> colours, the integer steps of
// `view3d_shade::shade_record`) to a compute program that lives in the
// compose-present context.  It is NOT hardware 3D: no triangle reaches the
// GPU.  Everything here returns "no" on a build without the Mali compute
// path, and the caller shades on the CPU.  BOARD-UNTESTED.

/// The two buffers the GPU reads for a view3d frame.  Fixed physical ranges
/// below 4 GiB, allocated once per boot and never freed.
#[derive(Clone, Copy)]
pub struct View3dBuffers {
    /// Records, two words a pixel; room for `record_cap` pixels.
    pub records: *mut [u32; 2],
    pub record_cap: usize,
    /// Atlas texels (all levels); room for `atlas_cap` texels.
    pub atlas: *mut u32,
    pub atlas_cap: usize,
}

/// Counters for `gpu view3d status`.
#[derive(Clone, Copy, Debug, Default)]
pub struct View3dCounts {
    /// Times the present context was built since the buffers exist (each
    /// build maps them again).
    pub rebuilds: u32,
    pub submits_ok: u64,
    pub submits_failed: u32,
    /// A failed submit latched the shade program off (`view3d_reset` clears).
    pub latched: bool,
}

/// True on a build that carries the Mali compute path at all.
pub fn view3d_supported() -> bool {
    imp::VIEW3D_SUPPORTED
}

/// The record and atlas ranges, allocated at the first call (24 MiB of low
/// DRAM).  None when there is no Mali compute path, the driver is not up,
/// the allocation failed, or mapping them into the present context failed.
pub fn view3d_buffers() -> Option<View3dBuffers> {
    imp::view3d_buffers()
}

/// Tell the GPU side that the first `texels` atlas texels were rewritten by
/// the CPU (cleans them to DRAM).
pub fn view3d_atlas_written(texels: usize) {
    imp::view3d_atlas_written(texels);
}

/// Shade the box at (`x`, `y`), `w` x `h`, straight into the GUI compose
/// buffer at `compose_pa` (`mode_w` x `mode_h`, packed) from the first
/// `w * h` records.  False when nothing was submitted or the submit failed:
/// the caller shades this frame on the CPU.  Call it only from inside
/// `vga::shade_rows` (it does not touch the vga state itself).
#[allow(clippy::too_many_arguments)]
pub fn shade_view3d(
    compose_pa: usize,
    mode_w: u32,
    mode_h: u32,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    atlas_w: u32,
    atlas_texels: u32,
) -> bool {
    imp::shade_view3d(
        compose_pa,
        mode_w,
        mode_h,
        x,
        y,
        w,
        h,
        atlas_w,
        atlas_texels,
    )
}

/// The self-check's shade: the first `w * h` records are shaded into the
/// record range right after them (no visible pixel).  Returns the `w * h`
/// colours FOLLOWED by `view3d_shade::SELFCHECK_SPILL` pixels that were
/// zeroed before the submit and must still be zero, or None when nothing
/// was submitted or the submit failed.
pub fn shade_view3d_selfcheck(
    w: u32,
    h: u32,
    atlas_w: u32,
    atlas_texels: u32,
) -> Option<&'static [u32]> {
    imp::shade_view3d_selfcheck(w, h, atlas_w, atlas_texels)
}

/// Why the last `shade_view3d*` call returned "no" (a fixed word).
pub fn view3d_last_refusal() -> &'static str {
    imp::view3d_last_refusal()
}

pub fn view3d_counts() -> View3dCounts {
    imp::view3d_counts()
}

/// Clear the failed-submit latch (operator `gpu view3d on`).
pub fn view3d_reset() {
    imp::view3d_reset();
}

// ═══════════════════════════════════════════════════════════════════════════
//  Host / non-Mali builds: inert stubs
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(not(all(target_os = "none", feature = "mali-csf")))]
mod imp {
    pub fn active() -> bool {
        false
    }
    pub fn probe() -> bool {
        false
    }
    pub fn alloc_color_buffer(_w: u32, _h: u32) -> Option<(*mut u8, usize)> {
        None
    }
    pub fn color_buffer_parts() -> (*mut u8, usize) {
        (core::ptr::null_mut(), 0)
    }
    pub fn present() -> bool {
        false
    }
    pub fn present_to(_dst_pa: usize, _w: u32, _h: u32) -> bool {
        false
    }
    pub fn present_compose(_src_pa: usize, _dst_pa: usize, _w: u32, _h: u32) -> bool {
        false
    }
    pub fn clear(_color: u32) -> bool {
        false
    }

    pub const VIEW3D_SUPPORTED: bool = false;
    pub fn view3d_buffers() -> Option<super::View3dBuffers> {
        None
    }
    pub fn view3d_atlas_written(_texels: usize) {}
    #[allow(clippy::too_many_arguments)]
    pub fn shade_view3d(
        _compose_pa: usize,
        _mode_w: u32,
        _mode_h: u32,
        _x: u32,
        _y: u32,
        _w: u32,
        _h: u32,
        _atlas_w: u32,
        _atlas_texels: u32,
    ) -> bool {
        false
    }
    pub fn shade_view3d_selfcheck(
        _w: u32,
        _h: u32,
        _atlas_w: u32,
        _atlas_texels: u32,
    ) -> Option<&'static [u32]> {
        None
    }
    pub fn view3d_last_refusal() -> &'static str {
        "no-mali"
    }
    pub fn view3d_counts() -> super::View3dCounts {
        super::View3dCounts::default()
    }
    pub fn view3d_reset() {}
}

// ═══════════════════════════════════════════════════════════════════════════
//  RK3588 + mali-csf: real path
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(all(target_os = "none", feature = "mali-csf"))]
mod imp {
    use crate::drivers::mali::{self, graphics, mem, mmu};
    use crate::drivers::{uart::Uart, vga, vop2_rk3588};
    use crate::kernel::memory;
    use core::sync::atomic::Ordering;

    struct HwAccel {
        /// GL color buffer BO (CPU-writable, GPU-visible).
        color: mem::Bo,
        w: u32,
        h: u32,
        /// Scanout destination the GlOpsContext was baked for (physical base;
        /// the GL legacy path pins VGA_MMIO_BASE, Phase 4 made it a
        /// parameter of `present_to`).
        fb_pa: usize,
        /// Scanout FB geometry the GlOpsContext was baked for.
        scanout_w: u32,
        scanout_h: u32,
        scanout_stride_bytes: u32,
        /// GPU-VA window for all glaccel BOs (matches the app-VM convention
        /// used by the mali mod.rs wrappers).
        va: mem::GpuVaAllocator,
        ops: Option<graphics::GlOpsContext>,
        /// Latched create/submit failure — stay on the CPU path.
        failed: bool,
    }

    // Safety: single-threaded cooperative kernel; the GL context (and thus
    // these entry points) is only driven from the main CPU.
    static mut HW: Option<HwAccel> = None;

    pub fn active() -> bool {
        unsafe { HW.as_ref().is_some_and(|h| !h.failed) }
    }

    pub fn probe() -> bool {
        if !mali::is_ready() {
            return false;
        }
        let Some(plane) = vop2_rk3588::probe_uboot_plane() else {
            return false;
        };
        // The blit kernel is 32bpp-only; the scanout must be XRGB/ARGB8888.
        let st = vga::status();
        matches!(
            st.format,
            vga::VgaPixelFormat::Xrgb8888 | vga::VgaPixelFormat::Argb8888
        ) && plane.width >= 64
            && plane.height >= 64
    }

    pub fn alloc_color_buffer(w: u32, h: u32) -> Option<(*mut u8, usize)> {
        if !probe() {
            return None;
        }
        unsafe {
            if HW.is_some() {
                return None; // one GL context; single allocation by design
            }
        }
        let plane = vop2_rk3588::probe_uboot_plane()?;
        let bytes = (w as usize) * (h as usize) * 4;
        let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
        let color = mem::alloc_bo(&mut va, bytes)?;
        let ptr = color.cpu_va as *mut u8;
        unsafe {
            HW = Some(HwAccel {
                color,
                w,
                h,
                fb_pa: memory::VGA_MMIO_BASE,
                scanout_w: plane.width as u32,
                scanout_h: plane.height as u32,
                scanout_stride_bytes: plane.stride as u32 * 4,
                va,
                ops: None,
                failed: false,
            });
        }
        Some((ptr, bytes))
    }

    pub fn color_buffer_parts() -> (*mut u8, usize) {
        unsafe {
            match HW.as_ref() {
                Some(h) if !h.failed => (h.color.cpu_va as *mut u8, h.color.len),
                _ => (core::ptr::null_mut(), 0),
            }
        }
    }

    /// Lazily (re)create the GlOps context: first use, after a one-shot
    /// compute op reprogrammed AS1 underneath (generation mismatch), or when
    /// the present destination/geometry changed (`present_to` — the old
    /// context is dropped, its BOs leak-by-design, same convention as the
    /// initial creation).
    fn ensure_ops(hw: &mut HwAccel, fb_pa: usize, w: u32, h: u32, uart: &mut Uart) -> bool {
        let gen = mmu::AS1_PROGRAM_GENERATION.load(Ordering::Acquire);
        let stale = hw.ops.as_ref().map_or(true, |o| o.gen() != gen)
            || hw.fb_pa != fb_pa
            || hw.scanout_w != w
            || hw.scanout_h != h;
        if !stale {
            return true;
        }
        hw.fb_pa = fb_pa;
        hw.scanout_w = w;
        hw.scanout_h = h;
        // A non-legacy destination is one of the packed flip buffers (stride
        // == w, enforced by vga_scanout::flip_geometry_ok); the legacy
        // VGA_MMIO_BASE scanout keeps the probed VIR stride.
        if fb_pa != memory::VGA_MMIO_BASE {
            hw.scanout_stride_bytes = w.saturating_mul(4);
        }
        let scanout = match mem::fixed_physical_bo(
            &mut hw.va,
            fb_pa, // identity-mapped scanout
            fb_pa as u64,
            (hw.scanout_stride_bytes as usize) * (h as usize),
        ) {
            Some(bo) => bo,
            None => {
                hw.failed = true;
                return false;
            }
        };
        match graphics::glops_context_create(
            memory::RK3588_MALI_GPU_BASE,
            &mut hw.va,
            hw.color,
            hw.w,
            hw.h,
            scanout,
            hw.scanout_w,
            hw.scanout_h,
            hw.scanout_stride_bytes,
            uart,
        ) {
            Ok(ctx) => {
                hw.ops = Some(ctx);
                true
            }
            Err(_) => {
                hw.failed = true;
                false
            }
        }
    }

    pub fn present() -> bool {
        // Thin wrapper pinning the legacy fixed scanout target (Phase 4 split
        // the destination out into `present_to`; the GL color-BO caller —
        // gles2::sw_present — keeps its exact old behaviour).
        let hw = unsafe { HW.as_mut() };
        let Some(hw) = hw else { return false };
        let (w, h) = (hw.scanout_w, hw.scanout_h);
        present_to_hw(hw, memory::VGA_MMIO_BASE, w, h)
    }

    pub fn present_to(dst_pa: usize, w: u32, h: u32) -> bool {
        let hw = unsafe { HW.as_mut() };
        let Some(hw) = hw else { return false };
        present_to_hw(hw, dst_pa, w, h)
    }

    fn present_to_hw(hw: &mut HwAccel, dst_pa: usize, w: u32, h: u32) -> bool {
        if hw.failed || dst_pa == 0 || w == 0 || h == 0 {
            return false;
        }

        // CPU rasterizer dirtied the color buffer; push it to DRAM for the
        // GPU (no CPU↔GPU coherency on RK3588).
        crate::arch::aarch64::flush_data_cache_range(
            hw.color.cpu_va,
            hw.color.cpu_va + hw.color.len,
        );

        let mut uart = Uart::new();
        if !ensure_ops(hw, dst_pa, w, h, &mut uart) {
            return false;
        }
        let Some(ctx) = hw.ops.as_mut() else {
            return false;
        };
        match graphics::glops_submit_present(ctx, &mut uart) {
            Ok(()) => true,
            Err(_) => {
                hw.failed = true;
                false
            }
        }
    }

    /// GPU fill of the GL color buffer (full buffer, `color` in the BO's
    /// memory order — BGRX).  Returns false → caller uses the CPU clear.
    pub fn clear(color: u32) -> bool {
        let hw = unsafe { HW.as_mut() };
        let Some(hw) = hw else { return false };
        if hw.failed {
            return false;
        }
        let mut uart = Uart::new();
        // Fill targets the color BO, not the scanout — pass the baked scanout
        // geometry through unchanged so a fill never forces a context rebuild.
        let (fb_pa, w, h) = (hw.fb_pa, hw.scanout_w, hw.scanout_h);
        if !ensure_ops(hw, fb_pa, w, h, &mut uart) {
            return false;
        }
        let Some(ctx) = hw.ops.as_mut() else {
            return false;
        };
        match graphics::glops_submit_fill(ctx, color, &mut uart) {
            Ok(()) => true,
            Err(_) => {
                hw.failed = true;
                false
            }
        }
    }

    // ── Phase 4 (2026-09-25): GUI compose→scanout present ────────────────────
    // The vga present path (flip_present / flush_mmio) hands its dirty-band
    // copy to the Mali compute engine through here.  One persistent
    // ComposeBlitContext maps the compose buffer plus up to two scanout
    // surfaces (the flip chain's front0 + back), so a present never re-maps
    // or reallocates; AS1 clobbers are self-healed inside compose_blit_submit
    // (the GL GlOpsContext keeps its own rebuild-on-mismatch machinery — the
    // generation counter arbitrates the two contexts; they simply must not
    // interleave per frame, which no current workload does).
    //
    // Surface-base contract with vga: the FIRST present to any scanout buffer
    // after a chain (re)arm / teardown / mode change is a full-frame copy
    // (the flip bands are initialised fully dirty), so full-height calls name
    // surface bases and can create/extend the mapped set; sub-band calls
    // resolve against it and otherwise return false (caller falls back).

    struct ComposeAccel {
        ctx: Option<graphics::ComposeBlitContext>,
        /// Compose surface base PA + its GPU VA, and the full-surface geometry
        /// (from the live VOP2 plane at creation; a mode change re-creates).
        src_base: usize,
        src_gpu_va: u64,
        surf_w: u32,
        surf_h: u32,
        surf_bytes: usize,
        /// Registered scanout surfaces: (base PA, GPU VA); (0, 0) = free slot.
        dsts: [(usize, u64); 2],
        /// Latched create/submit failure — stay on the RGA2/CPU path.
        failed: bool,
    }

    // Safety: single-threaded cooperative kernel; the vga present path runs
    // on the main CPU only.
    static mut COMPOSE: Option<ComposeAccel> = None;

    /// Build the persistent context over the compose surface + the given dst
    /// bases (1 or 2).  A FRESH GPU-VA window per build is safe: the dead
    /// context's page tables are never live again (AS1 is re-programmed at
    /// build; only one mapping is active at a time), so its VAs may be reused.
    fn compose_build(
        src_base: usize,
        dst_bases: &[usize],
        surf_w: u32,
        surf_h: u32,
        uart: &mut Uart,
    ) -> Option<ComposeAccel> {
        let surf_bytes = surf_w as usize * surf_h as usize * 4;
        let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
        // Identity mapping makes the surface PAs double as cpu_va.
        let src_bo = mem::fixed_physical_bo(&mut va, src_base, src_base as u64, surf_bytes)?;
        let mut dst_bos = [mem::Bo::null(); 2];
        let mut dsts = [(0usize, 0u64); 2];
        for (i, &base) in dst_bases.iter().enumerate() {
            let bo = mem::fixed_physical_bo(&mut va, base, base as u64, surf_bytes)?;
            dst_bos[i] = bo;
            dsts[i] = (base, bo.gpu_va);
        }
        // The view3d record + atlas ranges ride in every build once they
        // exist (same physical ranges, a fresh GPU VA per build).
        let view3d = unsafe {
            match VIEW3D.mem {
                Some(m) if !VIEW3D.unmappable => {
                    VIEW3D.counts.rebuilds = VIEW3D.counts.rebuilds.saturating_add(1);
                    match (
                        mem::fixed_physical_bo(&mut va, m.rec_cpu, m.rec_pa, m.rec_bytes),
                        mem::fixed_physical_bo(&mut va, m.atlas_cpu, m.atlas_pa, m.atlas_bytes),
                    ) {
                        (Some(r), Some(a)) => Some((r, a)),
                        _ => None,
                    }
                }
                _ => None,
            }
        };
        let ctx = graphics::compose_blit_context_create(
            memory::RK3588_MALI_GPU_BASE,
            &mut va,
            src_bo,
            &dst_bos[..dst_bases.len()],
            surf_w,
            surf_h,
            view3d,
            uart,
        )
        .ok()?;
        Some(ComposeAccel {
            ctx: Some(ctx),
            src_base,
            src_gpu_va: src_bo.gpu_va,
            surf_w,
            surf_h,
            surf_bytes,
            dsts,
            failed: false,
        })
    }

    fn compose_latch_failure() -> ComposeAccel {
        ComposeAccel {
            ctx: None,
            src_base: 0,
            src_gpu_va: 0,
            surf_w: 0,
            surf_h: 0,
            surf_bytes: 0,
            dsts: [(0, 0); 2],
            failed: true,
        }
    }

    pub fn present_compose(src_pa: usize, dst_pa: usize, w: u32, h: u32) -> bool {
        unsafe {
            if COMPOSE.as_ref().is_some_and(|c| c.failed) {
                return false;
            }
        }
        if !mali::is_ready() {
            return false;
        }
        // Geometry from the live plane — NOT vga::status(): present_compose
        // runs inside vga's display-state borrow (flip_present holds
        // &mut PerDisplayState), so re-entering the vga state would alias it.
        // The 32bpp check probe() does via vga::status is unneeded here: the
        // vga copy machinery this replaces already hard-assumes 4-byte pixels.
        let Some(plane) = vop2_rk3588::probe_uboot_plane() else {
            return false;
        };
        let (surf_w, surf_h) = (plane.width as u32, plane.height as u32);
        // Bands are full-width rows of the packed mode surface (vga contract —
        // flip_geometry_ok pins the plane VIR stride to the mode width).
        if w != surf_w || h == 0 || h > surf_h {
            return false;
        }
        let row_bytes = w as usize * 4;
        let band_bytes = h as usize * row_bytes;
        // A full-height band starts at row 0, so its PAs ARE the surface
        // bases; only full-frame calls can create/extend the mapped set (a
        // sub-band's surface base is not recoverable from its start PA).
        let full = h == surf_h;

        let mut uart = Uart::new();
        unsafe {
            // (Re)create on first use, on a mode change, or when the compose
            // source escapes the mapped surface — all need full-frame PAs.
            let need_create = match COMPOSE.as_ref() {
                None => true,
                Some(c) => {
                    c.surf_w != surf_w
                        || c.surf_h != surf_h
                        || src_pa < c.src_base
                        || src_pa + band_bytes > c.src_base + c.surf_bytes
                }
            };
            if need_create {
                if !full {
                    return false;
                }
                COMPOSE = Some(
                    match compose_build(src_pa, &[dst_pa], surf_w, surf_h, &mut uart) {
                        Some(c) => c,
                        None => compose_latch_failure(),
                    },
                );
            }
            let Some(c) = COMPOSE.as_mut() else {
                return false;
            };

            // Resolve the dst band against the registered scanout surfaces.
            let dst_idx = (0..2).find(|&i| {
                c.dsts[i].0 != 0
                    && dst_pa >= c.dsts[i].0
                    && dst_pa + band_bytes <= c.dsts[i].0 + c.surf_bytes
            });
            let dst_idx = match dst_idx {
                Some(i) => i,
                None => {
                    if !full {
                        // Unregistered surface, unrecoverable base — stay on
                        // the RGA2/CPU fallback until a full-frame present
                        // names it (chain setup/teardown guarantees one).
                        return false;
                    }
                    // Register the new surface: free slot, else FIFO-evict the
                    // older one (a mode change can retire a buffer).  The
                    // rebuild re-maps src + both dsts in one new AS1 table.
                    let keep = if c.dsts[1].0 == 0 {
                        c.dsts[0].0
                    } else {
                        c.dsts[1].0
                    };
                    match compose_build(c.src_base, &[keep, dst_pa], surf_w, surf_h, &mut uart) {
                        Some(newc) => *c = newc,
                        None => {
                            *c = compose_latch_failure();
                            return false;
                        }
                    }
                    1 // dst_pa was appended last
                }
            };

            // Band bases must sit on a surface row boundary (the kernel steps
            // whole rows from the base immediate).
            if (src_pa - c.src_base) % row_bytes != 0
                || (dst_pa - c.dsts[dst_idx].0) % row_bytes != 0
            {
                return false;
            }
            let Some(src_va) = graphics::sub_surface_va(
                c.src_gpu_va,
                c.src_base as u64,
                c.surf_bytes as u64,
                src_pa as u64,
                band_bytes as u64,
            ) else {
                return false;
            };
            let Some(dst_va) = graphics::sub_surface_va(
                c.dsts[dst_idx].1,
                c.dsts[dst_idx].0 as u64,
                c.surf_bytes as u64,
                dst_pa as u64,
                band_bytes as u64,
            ) else {
                return false;
            };
            let Some(ctx) = c.ctx.as_mut() else {
                return false;
            };
            // CPU-authored compose rows must reach DRAM before the GPU reads
            // them (no CPU↔GPU coherency on RK3588).
            crate::arch::aarch64::flush_data_cache_range(src_pa, src_pa + band_bytes);
            match graphics::compose_blit_submit(ctx, src_va, dst_va, h, &mut uart) {
                Ok(()) => {
                    // Drop stale CPU lines over the dst band: a later RGA2/CPU
                    // fallback present writes this buffer, and partial-line
                    // stores against stale clean lines would write pre-GPU
                    // data back over the band's edge lines on eviction.  (No
                    // pre-submit dst clean: every CPU/RGA2 writer of these
                    // buffers already flushes after writing, so no dirty lines
                    // can be in flight — same invariant blit_context_submit
                    // relies on.)
                    crate::arch::aarch64::invalidate_data_cache_range(dst_pa, dst_pa + band_bytes);
                    true
                }
                Err(_) => {
                    c.failed = true;
                    false
                }
            }
        }
    }

    // ── NXUI view3d shade (2026-12-13, stage B; BOARD-UNTESTED) ──────────────

    pub const VIEW3D_SUPPORTED: bool = true;

    /// Record range: one frame of the largest box the textured path draws.
    const VIEW3D_REC_BYTES: usize = crate::kernel::view3d_shade::MAX_FRAME_PIXELS * 8;
    /// Atlas range: 2 Mi texels (a 1024x1024 atlas with all its levels is
    /// about 1.4 Mi).
    const VIEW3D_ATLAS_BYTES: usize = 2 * 1024 * 1024 * 4;

    #[derive(Clone, Copy)]
    struct View3dMem {
        rec_cpu: usize,
        rec_pa: u64,
        rec_bytes: usize,
        atlas_cpu: usize,
        atlas_pa: u64,
        atlas_bytes: usize,
    }

    struct View3dState {
        mem: Option<View3dMem>,
        /// The allocation was tried and failed: never again this boot (the
        /// low heap does not give memory back).
        alloc_failed: bool,
        /// A present-context build WITH the ranges failed and one without
        /// them worked: keep them out of every later build.
        unmappable: bool,
        counts: super::View3dCounts,
        refusal: &'static str,
    }

    // Safety: single-threaded cooperative kernel; like COMPOSE, only the GUI
    // draw/present path on the main CPU touches this.
    static mut VIEW3D: View3dState = View3dState {
        mem: None,
        alloc_failed: false,
        unmappable: false,
        counts: super::View3dCounts {
            rebuilds: 0,
            submits_ok: 0,
            submits_failed: 0,
            latched: false,
        },
        refusal: "none",
    };

    pub fn view3d_buffers() -> Option<super::View3dBuffers> {
        // SAFETY: see VIEW3D.
        unsafe {
            if VIEW3D.mem.is_none() {
                if VIEW3D.alloc_failed || !mali::is_ready() {
                    return None;
                }
                // Low DRAM, never freed (the GPU addresses it through its own
                // MMU with 32-bit immediates in the shader).  A throwaway VA
                // allocator: only the physical backing is kept, each context
                // build wraps it with a GPU VA of its own.
                let mut va = mem::GpuVaAllocator::new(0x1000_0000, 0x1000_0000);
                let rec = mem::alloc_bo(&mut va, VIEW3D_REC_BYTES);
                let atlas = rec.and_then(|_| mem::alloc_bo(&mut va, VIEW3D_ATLAS_BYTES));
                let (Some(rec), Some(atlas)) = (rec, atlas) else {
                    VIEW3D.alloc_failed = true;
                    return None;
                };
                VIEW3D.mem = Some(View3dMem {
                    rec_cpu: rec.cpu_va,
                    rec_pa: rec.pa,
                    rec_bytes: VIEW3D_REC_BYTES,
                    atlas_cpu: atlas.cpu_va,
                    atlas_pa: atlas.pa,
                    atlas_bytes: VIEW3D_ATLAS_BYTES,
                });
                // A present context that already exists does not map them:
                // build it again over the same surfaces.  If that fails,
                // build it once more WITHOUT them - the present must not
                // lose its GPU path to a widget.
                if let Some(c) = COMPOSE.as_mut() {
                    if c.ctx.is_some() {
                        let mut uart = Uart::new();
                        let mut bases = [0usize; 2];
                        let mut n = 0;
                        for d in c.dsts {
                            if d.0 != 0 {
                                bases[n] = d.0;
                                n += 1;
                            }
                        }
                        let (src, sw, sh) = (c.src_base, c.surf_w, c.surf_h);
                        match compose_build(src, &bases[..n], sw, sh, &mut uart) {
                            Some(b) => {
                                // Built, but without the shade program
                                // (blob not staged, a range above 4 GiB):
                                // stop mapping the ranges.
                                if !b.ctx.as_ref().is_some_and(graphics::compose_has_shade) {
                                    VIEW3D.unmappable = true;
                                }
                                *c = b;
                            }
                            None => {
                                VIEW3D.unmappable = true;
                                *c = compose_build(src, &bases[..n], sw, sh, &mut uart)
                                    .unwrap_or_else(compose_latch_failure);
                            }
                        }
                    }
                }
            }
            if VIEW3D.unmappable {
                return None;
            }
            let m = VIEW3D.mem?;
            Some(super::View3dBuffers {
                records: m.rec_cpu as *mut [u32; 2],
                record_cap: m.rec_bytes / 8,
                atlas: m.atlas_cpu as *mut u32,
                atlas_cap: m.atlas_bytes / 4,
            })
        }
    }

    pub fn view3d_atlas_written(texels: usize) {
        // SAFETY: see VIEW3D.
        unsafe {
            if let Some(m) = VIEW3D.mem {
                let bytes = texels.saturating_mul(4).min(m.atlas_bytes);
                crate::arch::aarch64::flush_data_cache_range(m.atlas_cpu, m.atlas_cpu + bytes);
            }
        }
    }

    /// The checks every shade shares.  `Ok` = the context to submit to.
    ///
    /// SAFETY: caller is on the GUI thread (see VIEW3D / COMPOSE).
    unsafe fn view3d_ready(
        n: usize,
    ) -> Result<(&'static mut ComposeAccel, View3dMem), &'static str> {
        if VIEW3D.counts.latched {
            return Err("latched");
        }
        let Some(m) = VIEW3D.mem else {
            return Err("no-buffers");
        };
        if VIEW3D.unmappable || n == 0 || n > m.rec_bytes / 8 {
            return Err("no-buffers");
        }
        if !mali::is_ready() {
            return Err("no-context");
        }
        let Some(c) = COMPOSE.as_mut() else {
            return Err("no-context");
        };
        if c.failed || !c.ctx.as_ref().is_some_and(graphics::compose_has_shade) {
            return Err("no-context");
        }
        Ok((c, m))
    }

    /// Book a submit result.  A failed submit latches the shade program off:
    /// a GPU that faulted or timed out on this kernel is not asked again
    /// until the operator says so.  The present keeps its own latch.
    ///
    /// SAFETY: as `view3d_ready`.
    unsafe fn view3d_book(r: Result<(), mali::power::MaliError>) -> bool {
        match r {
            Ok(()) => {
                VIEW3D.counts.submits_ok += 1;
                VIEW3D.refusal = "none";
                true
            }
            Err(_) => {
                VIEW3D.counts.submits_failed = VIEW3D.counts.submits_failed.saturating_add(1);
                VIEW3D.counts.latched = true;
                VIEW3D.refusal = "submit";
                false
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn shade_view3d(
        compose_pa: usize,
        mode_w: u32,
        mode_h: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        atlas_w: u32,
        atlas_texels: u32,
    ) -> bool {
        let n = w as usize * h as usize;
        // SAFETY: GUI thread only (called from inside the vga display borrow).
        unsafe {
            let (c, m) = match view3d_ready(n) {
                Ok(v) => v,
                Err(why) => {
                    VIEW3D.refusal = why;
                    return false;
                }
            };
            // The buffer the GUI draws into must be the surface the present
            // context maps as its source, with the same geometry - else the
            // box address means nothing.
            if compose_pa != c.src_base || mode_w != c.surf_w || mode_h != c.surf_h {
                VIEW3D.refusal = "surface";
                return false;
            }
            if x.checked_add(w).is_none_or(|e| e > mode_w)
                || y.checked_add(h).is_none_or(|e| e > mode_h)
            {
                VIEW3D.refusal = "box";
                return false;
            }
            let Some(ctx) = c.ctx.as_mut() else {
                VIEW3D.refusal = "no-context";
                return false;
            };
            // No CPU<->GPU coherency on RK3588: the records must be in DRAM
            // before the GPU reads them, and so must every CPU-written pixel
            // in the cache lines of the box (their other pixels belong to
            // neighbours and would be lost by the invalidate below).
            crate::arch::aarch64::flush_data_cache_range(m.rec_cpu, m.rec_cpu + n * 8);
            let row_bytes = mode_w as usize * 4;
            let first = compose_pa + y as usize * row_bytes + x as usize * 4;
            let box_bytes = w as usize * 4;
            for r in 0..h as usize {
                let a = first + r * row_bytes;
                crate::arch::aarch64::flush_data_cache_range(a, a + box_bytes);
            }
            let mut uart = Uart::new();
            let r = graphics::compose_shade_submit(
                ctx,
                graphics::ShadeDst::Compose { x, y },
                w,
                h,
                atlas_w,
                atlas_texels,
                &mut uart,
            );
            // Drop the CPU's lines over the box so the next reader (a CPU
            // or RGA2 present, a screenshot) sees what the GPU wrote.
            for r in 0..h as usize {
                let a = first + r * row_bytes;
                crate::arch::aarch64::invalidate_data_cache_range(a, a + box_bytes);
            }
            view3d_book(r)
        }
    }

    pub fn shade_view3d_selfcheck(
        w: u32,
        h: u32,
        atlas_w: u32,
        atlas_texels: u32,
    ) -> Option<&'static [u32]> {
        let n = w as usize * h as usize;
        // SAFETY: GUI thread only.
        unsafe {
            let (c, m) = match view3d_ready(n) {
                Ok(v) => v,
                Err(why) => {
                    VIEW3D.refusal = why;
                    return None;
                }
            };
            // Records, then the colours, then the spill pixels: all inside
            // the range.
            let spill = crate::kernel::view3d_shade::SELFCHECK_SPILL;
            let total = n + spill;
            if n.checked_mul(12)
                .and_then(|b| b.checked_add(spill * 4))
                .is_none_or(|b| b > m.rec_bytes)
            {
                VIEW3D.refusal = "no-buffers";
                return None;
            }
            let ctx = c.ctx.as_mut()?;
            let out = m.rec_cpu + n * 8;
            // Zero the destination so a pixel the shader skips reads as 0
            // (what `shade_record` returns for it) and a thread that leaves
            // the box shows in the spill pixels; then everything to DRAM.
            core::ptr::write_bytes(out as *mut u32, 0, total);
            crate::arch::aarch64::flush_data_cache_range(m.rec_cpu, out + total * 4);
            let mut uart = Uart::new();
            let r = graphics::compose_shade_submit(
                ctx,
                graphics::ShadeDst::RecordTail,
                w,
                h,
                atlas_w,
                atlas_texels,
                &mut uart,
            );
            crate::arch::aarch64::invalidate_data_cache_range(out, out + total * 4);
            if !view3d_book(r) {
                return None;
            }
            Some(core::slice::from_raw_parts(out as *const u32, total))
        }
    }

    pub fn view3d_last_refusal() -> &'static str {
        // SAFETY: see VIEW3D.
        unsafe { VIEW3D.refusal }
    }

    pub fn view3d_counts() -> super::View3dCounts {
        // SAFETY: see VIEW3D.
        unsafe { VIEW3D.counts }
    }

    pub fn view3d_reset() {
        // SAFETY: see VIEW3D.
        unsafe {
            VIEW3D.counts.latched = false;
            VIEW3D.refusal = "none";
        }
    }
}

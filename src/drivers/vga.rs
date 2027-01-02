extern crate alloc;

use super::display_native;
use super::display_virtio_gpu;
use super::vga_scanout;
use crate::kernel::{bootinfo, branding, memory};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

pub const VGA_MAX_WIDTH: usize = 3840; // Max supported resolution (4K)
pub const VGA_MAX_HEIGHT: usize = 2160;
pub const VGA_DEFAULT_WIDTH: usize = 3840;
pub const VGA_DEFAULT_HEIGHT: usize = 2160;

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum VgaBackend {
    Software,
    BootHandoff,
    VirtioGpu,
    NativeRaspberryPi,
    NativeRk3588,
    NativeTiAm62x,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum VgaPixelFormat {
    Xrgb8888,
    Argb8888,
    Rgb565,
    Unknown,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum VgaHandoffSource {
    None,
    DtSimpleFramebuffer,
}

#[derive(Copy, Clone)]
pub struct VgaStatus {
    pub width: usize,
    pub height: usize,
    pub mode_width: usize,
    pub mode_height: usize,
    pub mmio_enabled: bool,
    pub frames_rendered: u32,
    pub frames_flushed: u32,
    pub last_flush_ok: bool,
    pub backend: VgaBackend,
    pub handoff_source: VgaHandoffSource,
    pub accelerated_scanout: bool,
    pub supports_4k: bool,
    pub supports_8k: bool,
    pub format: VgaPixelFormat,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum VgaModeError {
    Unsupported,
    InvalidMode,
    NoScanoutMemory,
}

#[derive(Copy, Clone)]
struct HandoffFb {
    base: usize,
    size: usize,
    width: usize,
    height: usize,
    stride: usize,
    format: VgaPixelFormat,
    source: VgaHandoffSource,
    accelerated_scanout: bool,
}

struct PerDisplayState {
    display_idx: usize,
    frames_rendered: u32,
    frames_flushed: u32,
    last_flush_ok: bool,
    handoff: Option<HandoffFb>,
    native: Option<display_native::NativeDisplayState>,
    virtio_gpu_active: bool,
    boot_splash_drawn: bool,
    boot_logo_animated: bool,
    boot_progress: u8,
    /// This display is the extended screen on the second HDMI output
    /// (2026-12-18): no handoff FB, no native device, no virtio scanout -
    /// every present goes through [`secondary_present`].
    secondary_out: bool,
    mode_width: usize,
    mode_height: usize,
    batch_active: bool,
    mmio_base: Option<usize>,
    flip: FlipState,
}

/// Page-flip double-buffered scanout state (Phase 2, RK3588 native path).
///
/// The chain's two buffers are `front0` (the inherited handoff FB, which the
/// plane already scans at setup time) and `back_phys` (one heap-allocated
/// scanout-sized buffer). The plane VIR stride is inherited from U-Boot and
/// never reprogrammed, so both buffers are packed at `mode_width` — setup
/// refuses padded planes via `vga_scanout::flip_geometry_ok`.
// Most fields are only read by the RK3588-gated flip machinery; on other
// builds the chain is carried inert (never active).
#[allow(dead_code)]
struct FlipState {
    chain: vga_scanout::FlipChain,
    /// Byte offset (from VOP2 base) of the live plane's FB-address register.
    yrgb_off: usize,
    /// VP0..VP3 the live plane composites to (for the `cfg_done` latch wait).
    vp: u8,
    /// Heap back buffer address (chain buffer identity 1); 0 = not allocated.
    back_phys: usize,
    /// Back buffer allocation size in bytes (`mode_w`*`mode_h`*4 at setup time).
    back_bytes: usize,
    /// The original handoff FB base (chain buffer identity 0). `handoff.base`
    /// and `mmio_base` are rewritten to track the scanned buffer on every
    /// flip, so the original is kept here for teardown (`gpu flip off`,
    /// mode change).
    front0: usize,
    /// A repoint was issued whose frame-boundary latch has not been awaited
    /// yet — the next present must wait for it before copying into the buffer
    /// that flip retired (that buffer may still be scanned until the latch).
    pending: bool,
    /// One-shot setup guard (mirrors `DIRECT_SCANOUT_TRIED)`: a failed probe or
    /// allocation permanently declines the flip chain, never re-probing per
    /// frame.
    tried: bool,
}

impl FlipState {
    const fn new() -> Self {
        Self {
            chain: vga_scanout::FlipChain::inactive(),
            yrgb_off: 0,
            vp: 0,
            back_phys: 0,
            back_bytes: 0,
            front0: 0,
            pending: false,
            tried: false,
        }
    }
}

impl PerDisplayState {
    const fn new(idx: usize) -> Self {
        Self {
            display_idx: idx,
            frames_rendered: 0,
            frames_flushed: 0,
            last_flush_ok: false,
            handoff: None,
            native: None,
            virtio_gpu_active: false,
            boot_splash_drawn: false,
            boot_logo_animated: false,
            boot_progress: 0,
            secondary_out: false,
            mode_width: VGA_DEFAULT_WIDTH,
            mode_height: VGA_DEFAULT_HEIGHT,
            batch_active: false,
            mmio_base: None,
            flip: FlipState::new(),
        }
    }

    /// Return a shared reference to this display's pixel buffer.  The slice
    /// spans the ALLOCATED capacity (≥ `mode_width×mode_height`, packed
    /// layout); draw paths index it with a `mode_width` stride.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn pixels(&self) -> &'static [u32] {
        let (ptr, cap) = read_display_pixels(self.display_idx);
        let (ptr, cap) = if ptr.is_null() {
            // First-touch allocation (draw before any mode-set path ran —
            // e.g. the early boot splash).  Sized to the current mode.
            let needed = self.mode_width.saturating_mul(self.mode_height).max(1);
            let (p, c, _) = ensure_display_pixels(self.display_idx, needed);
            (p, c)
        } else {
            (ptr, cap)
        };
        // SAFETY: `ptr`/`cap` name a live allocation of `cap` u32 pixels
        // owned by this display's store; the store outlives the boot and is
        // never freed without replacement (growth reallocates).
        unsafe { core::slice::from_raw_parts(ptr, cap) }
    }

    /// Return a mutable reference to this display's pixel buffer.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn pixels_mut(&mut self) -> &'static mut [u32] {
        // Every GUI-plane write is counted (live pane path A, 2026-12-10):
        // the VOP2 overlay sits ABOVE this plane, so a writer the NXUI
        // engine did not bracket must turn it off (`gui_plane_writes`).
        GUI_PLANE_WRITES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        let (ptr, cap) = read_display_pixels(self.display_idx);
        let (ptr, cap) = if ptr.is_null() {
            let needed = self.mode_width.saturating_mul(self.mode_height).max(1);
            let (p, c, _) = ensure_display_pixels(self.display_idx, needed);
            (p, c)
        } else {
            (ptr, cap)
        };
        // SAFETY: as above; the cooperative kernel serialises display use,
        // so no other slice into this store is live at call sites.
        unsafe { core::slice::from_raw_parts_mut(ptr, cap) }
    }

    /// Physical base address of this display's working buffer.
    ///
    /// The kernel identity-maps DRAM, so the buffer's virtual address equals
    /// its physical address (the same assumption the virtio resource path
    /// already relies on). Used to point VOP2 at the buffer for direct scanout.
    // 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn pixels_phys(&self) -> usize {
        self.pixels().as_ptr() as usize
    }
}

/// Maximum number of independent physical displays supported.
pub const MAX_DISPLAYS: usize = 2;

struct GlobalDisplays {
    states: [UnsafeCell<PerDisplayState>; MAX_DISPLAYS],
    count: UnsafeCell<usize>,
}

// Safety: single-threaded cooperative kernel serializes every PerDisplayState access through with_display_*; no cross-core aliasing.
unsafe impl Sync for GlobalDisplays {}

impl GlobalDisplays {
    const fn new() -> Self {
        Self {
            states: [
                UnsafeCell::new(PerDisplayState::new(0)),
                UnsafeCell::new(PerDisplayState::new(1)),
            ],
            count: UnsafeCell::new(1),
        }
    }

    fn with_display_mut<R>(&self, id: usize, f: impl FnOnce(&mut PerDisplayState) -> R) -> R {
        // Safety: single-threaded cooperative kernel; id is clamped to MAX_DISPLAYS.
        let idx = id.min(MAX_DISPLAYS - 1);
        // Safety: idx clamped above; single-threaded cooperative kernel — exclusive borrow for the closure's duration.
        let state = unsafe { &mut *self.states[idx].get() };
        f(state)
    }

    fn with_display_ref<R>(&self, id: usize, f: impl FnOnce(&PerDisplayState) -> R) -> R {
        // Safety: single-threaded cooperative kernel; id is clamped to MAX_DISPLAYS.
        let idx = id.min(MAX_DISPLAYS - 1);
        // Safety: idx clamped above; single-threaded cooperative kernel — shared borrow for the closure's duration.
        let state = unsafe { &*self.states[idx].get() };
        f(state)
    }

    fn get_count(&self) -> usize {
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        unsafe { *self.count.get() }
    }
    fn set_count(&self, n: usize) {
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        unsafe {
            *self.count.get() = n.clamp(1, MAX_DISPLAYS);
        }
    }
}

static DISPLAYS: GlobalDisplays = GlobalDisplays::new();

const UNINITIALIZED_DISPLAY_PIXELS_PTR: usize = usize::MAX;

/// Per-display compositor pixel store (2026-10-02: mode-fit, replacing the
/// boot-time worst-case `[[u32; 3840×2160]; 2]` = 66.4 MB of low heap
/// regardless of panel — that worst-case store was part of the low-heap
/// fill behind the planner staging OOM).  Buffers are PACKED at the
/// display's current mode (stride == `mode_width`, matching the `VirtIO`
/// tightly-packed-lines convention) and GROW — never shrink — to the
/// largest mode ever set on that display (max-of-seen-modes): a 1080p
/// mode costs 8.3 MB per display instead of 33.2 MB.  Growth happens at
/// the mode-set paths via `sync_pixel_store`, never mid-draw; callers must
/// not hold a `pixels()` slice across a mode change.
///
/// Pixel buffers live on the heap rather than `.bss` because large framebuffer
/// state has been observed to alias under QEMU TCG when stored in zero-init
/// globals. The pointer is kept in non-BSS storage via a non-zero sentinel.
static DISPLAY_PIXELS_PTR: [AtomicUsize; MAX_DISPLAYS] = [
    AtomicUsize::new(UNINITIALIZED_DISPLAY_PIXELS_PTR),
    AtomicUsize::new(UNINITIALIZED_DISPLAY_PIXELS_PTR),
];
/// Allocated capacity of each display's store, in pixels (0 = never allocated).
static DISPLAY_PIXELS_CAP: [AtomicUsize; MAX_DISPLAYS] = [AtomicUsize::new(0), AtomicUsize::new(0)];

fn read_display_pixels(display: usize) -> (*mut u32, usize) {
    let di = display.min(MAX_DISPLAYS - 1);
    let raw = DISPLAY_PIXELS_PTR[di].load(Ordering::Relaxed);
    let cap = DISPLAY_PIXELS_CAP[di].load(Ordering::Relaxed);
    if raw == UNINITIALIZED_DISPLAY_PIXELS_PTR || raw == 0 || cap == 0 {
        (core::ptr::null_mut(), 0)
    } else {
        (raw as *mut u32, cap)
    }
}

/// Byte size of a pixel-store allocation (page-rounded; the buffer doubles
/// as a VOP2 linear scanout base under zero-copy direct scanout).
fn pixel_store_bytes(pixels: usize) -> usize {
    (pixels.saturating_mul(core::mem::size_of::<u32>()) + 4095) & !4095
}

/// Ensure display `di`'s pixel store holds at least `needed` pixels,
/// allocating on first use and GROWING (reallocating, contents preserved)
/// when `needed` exceeds the current capacity.  Never shrinks.  Returns
/// `(ptr, cap_pixels, moved)` — `moved` is true when an existing store was
/// reallocated to a new address (callers with scanout engines pointing at
/// the old base must rebind; see `sync_pixel_store`).
fn ensure_display_pixels(di: usize, needed: usize) -> (*mut u32, usize, bool) {
    let di = di.min(MAX_DISPLAYS - 1);
    let (ptr, cap) = read_display_pixels(di);
    if !ptr.is_null() && cap >= needed {
        return (ptr, cap, false);
    }
    let new_cap = needed.max(cap).max(1);
    // Page-align the framebuffer storage so it can serve as a VOP2 linear
    // scanout base (direct/zero-copy scanout).
    let bytes = pixel_store_bytes(new_cap);
    let layout =
        core::alloc::Layout::from_size_align(bytes, 4096).expect("vga: pixel buffer layout");
    // Safety: layout is a valid 4 KiB-aligned pixel-buffer layout built above; the null assert follows immediately.
    let new_ptr = unsafe { alloc::alloc::alloc_zeroed(layout) }.cast::<u32>();
    assert!(!new_ptr.is_null(), "vga: display pixel allocation failed");
    if !ptr.is_null() {
        // SAFETY: both are live u32 stores; the copy is bounded by the
        // smaller capacity, so the (packed, mode-shaped) surviving prefix
        // carries over.
        unsafe { core::ptr::copy_nonoverlapping(ptr, new_ptr, cap.min(new_cap)) };
        let old_layout = core::alloc::Layout::from_size_align(pixel_store_bytes(cap), 4096)
            .expect("vga: old pixel buffer layout");
        // SAFETY: `ptr` was allocated with `old_layout` here and is freed
        // exactly once, now.
        unsafe { alloc::alloc::dealloc(ptr.cast::<u8>(), old_layout) };
    }
    // Diagnostic: log the framebuffer range so it can be compared against the
    // `GC_HEAP ...` window printed at MicroPython init — an overlap means the
    // framebuffer and GC heap alias in the shared Rust allocator, which would
    // explain pixel-fill bytes corrupting live GC blocks. Remove with the
    // GC-heap canary instrumentation.  (2026-10-02: per-display, and the size
    // now tracks the configured mode instead of a fixed 3840×2160 worst case.)
    {
        let base = new_ptr as usize;
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line(&alloc::format!(
            "VGA_FB{} base=0x{:016x} end=0x{:016x} size=0x{:x} cap={}px (mode-fit, cmp vs GC_HEAP window)",
            di,
            base,
            base + bytes,
            bytes,
            new_cap
        ));
    }
    #[cfg(feature = "memory-agent")]
    if ptr.is_null() {
        // First allocation only: the registry accumulates slots, so a
        // growth-time re-registration would leave the freed range
        // registered and flag phantom overlaps.
        let tag: &[u8; 7] = if di == 0 { b"vga_fb0" } else { b"vga_fb1" };
        let fb_base = new_ptr as u64;
        let fb_end = fb_base + bytes as u64;
        let overlap = unsafe {
            crate::kernel::memory_agent::nexusai_memagent_register_region(
                tag.as_ptr(),
                7,
                fb_base,
                fb_end,
            )
        };
        if overlap == 1 {
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write_line("memory-agent: WARNING VGA_FB overlaps a registered region (aliasing)");
        }
    }
    DISPLAY_PIXELS_PTR[di].store(new_ptr as usize, Ordering::Relaxed);
    DISPLAY_PIXELS_CAP[di].store(new_cap, Ordering::Relaxed);
    (new_ptr, new_cap, !ptr.is_null())
}

/// Grow the display's pixel store to its CURRENT mode (packed
/// `mode_width×mode_height`), rebinding any scanout engine that was pointing
/// at the old store when the allocation MOVED.  Called from every mode-set
/// path (`set_mode`, `set_native_mode_dims`, `set_native_handoff_fb`) so
/// the store tracks the max of seen modes; first-touch allocation
/// additionally happens lazily in the `pixels()` accessors.
fn sync_pixel_store(state: &mut PerDisplayState) {
    let needed = state.mode_width.saturating_mul(state.mode_height);
    if needed == 0 {
        return;
    }
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    let (ptr, _, moved) = ensure_display_pixels(di, needed);
    if !moved {
        return;
    }
    // The store moved to a new address: every engine still pointing at the
    // old (now freed) buffer must be told.
    //
    // Zero-copy direct scanout: VOP2 is scanning the OLD base.  Drop the
    // display back to the copy path for the rest of this boot (TRIED stays
    // latched, so the one-shot probe does not re-arm mid-stream); the
    // page-flip chain re-arms lazily on the next flush (`flip.chain` was
    // already torn down by the mode-set caller and re-reads `pixels()`
    // fresh per present) — a permanent copy-path fallback, never a black
    // screen.
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        DIRECT_SCANOUT[di] = false;
    }
    // VirtIO GPU: the host-side 2D resource still backs the OLD buffer.
    // Re-create the scanout resource against the new base (`init_device` is
    // idempotent and returns the live device).
    #[cfg(feature = "display-virtio-gpu")]
    if state.virtio_gpu_active {
        if let Some(base) = display_virtio_gpu::init_device() {
            state.virtio_gpu_active = display_virtio_gpu::setup_scanout(
                base,
                di,
                state.mode_width,
                state.mode_height,
                ptr as usize,
                needed.saturating_mul(core::mem::size_of::<u32>()),
            );
        }
    }
}

/// Currently active display index (single-threaded kernel: no atomic needed).
static mut ACTIVE_DISPLAY: usize = 0;

#[inline]
fn active() -> usize {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe { ACTIVE_DISPLAY }
}

pub fn active_display() -> usize {
    active()
}

/// Switch subsequent draw calls to the given display (0-based).
/// Used by the Python FFI to route `_gui.*` calls to the correct framebuffer.
pub fn set_active_display(id: usize) {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        ACTIVE_DISPLAY = id.min(MAX_DISPLAYS - 1);
    }
}

/// Number of successfully initialised displays (always ≥ 1).
pub fn display_count() -> usize {
    DISPLAYS.get_count()
}

/// Make the extended screen on the second HDMI output this layer's display 1
/// (`Some((w, h))`) or take it away (`None`) - 2026-12-18, owner: "our
/// graphic engine should have access and use these monitors".  Called by
/// `hdmi1_rk3588` on every state change, so display 1 exists exactly while
/// HDMI1 is an extended display.
///
/// While attached, everything that draws through this layer reaches the
/// second monitor by selecting display 1 (`set_active_display(1)`, Python
/// `gui.App(display=1)` / `_gui.set_display(1)`): the draw lands in display
/// 1's own compose buffer and a present copies it whole to the hidden HDMI1
/// buffer and flips at the frame boundary.  The window manager's desktop,
/// the hardware cursor and the console stay on display 0.
///
/// Detaching returns drawing to display 0, so a GUI that was on display 1
/// keeps running on the main monitor rather than drawing nowhere.
pub fn secondary_set(mode: Option<(usize, usize)>) {
    let was = DISPLAYS.with_display_ref(1, |st| st.secondary_out);
    match mode {
        Some((w, h)) if w > 0 && h > 0 && w <= VGA_MAX_WIDTH && h <= VGA_MAX_HEIGHT => {
            DISPLAYS.with_display_mut(1, |st| {
                st.secondary_out = true;
                st.handoff = None;
                st.native = None;
                st.virtio_gpu_active = false;
                st.mmio_base = None;
                st.mode_width = w;
                st.mode_height = h;
                sync_pixel_store(st);
                st.pixels_mut()[..w * h].fill(0);
            });
            DISPLAYS.set_count(2);
        }
        _ => {
            if !was {
                return; // never ours: leave a virtio second scanout alone
            }
            DISPLAYS.with_display_mut(1, |st| st.secondary_out = false);
            DISPLAYS.set_count(1);
            if active() == 1 {
                set_active_display(0);
            }
        }
    }
}

/// True while display 1 is the extended screen on the second HDMI output.
pub fn secondary_attached() -> bool {
    DISPLAYS.with_display_ref(1, |st| st.secondary_out)
}

/// Present display 1: its whole compose buffer into the hidden HDMI1 buffer,
/// then a flip.  Whole-frame (8 MiB at 1080p) - no dirty-row bands yet.
fn secondary_present(state: &mut PerDisplayState) -> bool {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        DIRTY_Y_MIN = usize::MAX;
        DIRTY_Y_MAX = 0;
    }
    #[cfg(all(feature = "board-orangepi-5-plus", feature = "soc-rk3588"))]
    {
        let (w, h) = (state.mode_width, state.mode_height);
        let px = state.pixels();
        if w.saturating_mul(h) > px.len() {
            return false;
        }
        let drawn = super::hdmi1_rk3588::with_back(|s| s.copy_from(px, w, h)).is_some();
        return drawn && super::hdmi1_rk3588::flip(false);
    }
    #[allow(unreachable_code)]
    {
        let _ = state;
        false
    }
}

fn backend_from_state(state: &PerDisplayState) -> VgaBackend {
    if let Some(native) = state.native {
        return match native.backend {
            display_native::NativeDisplayBackend::RaspberryPi => VgaBackend::NativeRaspberryPi,
            display_native::NativeDisplayBackend::Rk3588 => VgaBackend::NativeRk3588,
            display_native::NativeDisplayBackend::TiAm62x => VgaBackend::NativeTiAm62x,
        };
    }
    if state.virtio_gpu_active {
        return VgaBackend::VirtioGpu;
    }
    if state.handoff.is_some() {
        VgaBackend::BootHandoff
    } else {
        VgaBackend::Software
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn use_direct_handoff_fb(state: &PerDisplayState) -> bool {
    state.handoff.is_some() && !state.virtio_gpu_active
}

fn clean_handoff_framebuffer(fb: HandoffFb) -> bool {
    let fb_size = fb.stride.saturating_mul(fb.height);
    if fb.base == 0 || fb_size == 0 || fb_size > fb.size {
        return false;
    }
    crate::arch::aarch64::clean_data_cache_range(fb.base, fb.base + fb_size);
    true
}

fn map_format(format: bootinfo::PixelFormat) -> VgaPixelFormat {
    match format {
        bootinfo::PixelFormat::Xrgb8888 => VgaPixelFormat::Xrgb8888,
        bootinfo::PixelFormat::Argb8888 => VgaPixelFormat::Argb8888,
        bootinfo::PixelFormat::Rgb565 => VgaPixelFormat::Rgb565,
        bootinfo::PixelFormat::Unknown => VgaPixelFormat::Unknown,
    }
}

fn map_source(source: bootinfo::HandoffSource) -> VgaHandoffSource {
    match source {
        bootinfo::HandoffSource::DtSimpleFramebuffer => VgaHandoffSource::DtSimpleFramebuffer,
    }
}

fn tier_resolution(name: &str) -> Option<(usize, usize)> {
    match name {
        "hd" => Some((1280, 720)),
        "wxga" => Some((1280, 800)),
        "fwxga" => Some((1366, 768)),
        "fhd" => Some((1920, 1080)),
        "wuxga" => Some((1920, 1200)),
        "4k" => Some((3840, 2160)),
        "8k" => Some((7680, 4320)),
        _ => None,
    }
}

fn select_preconfigured_resolution(host_w: usize, host_h: usize) -> (usize, usize) {
    let host_w = host_w.clamp(640, VGA_MAX_WIDTH);
    let host_h = host_h.clamp(480, VGA_MAX_HEIGHT);

    if branding::DISPLAY_RESOLUTION_POLICY == "native" {
        return (host_w, host_h);
    }

    for tier in branding::DISPLAY_RESOLUTION_PREFERENCE {
        if let Some((tw, th)) = tier_resolution(tier) {
            if tw <= host_w && th <= host_h && tw <= VGA_MAX_WIDTH && th <= VGA_MAX_HEIGHT {
                return (tw, th);
            }
        }
    }

    // If no preferred tier fits, use host-reported mode bounded by our limits.
    (host_w, host_h)
}

pub fn init() {
    init_display(0);

    #[cfg(feature = "display-virtio-gpu")]
    {
        let has_virtio = DISPLAYS.with_display_ref(0, |state| state.virtio_gpu_active);
        if has_virtio {
            if let Some(base) = display_virtio_gpu::init_device() {
                let count = core::cmp::min(display_virtio_gpu::scanout_count(base), MAX_DISPLAYS);
                for display in 1..count {
                    init_display(display);
                }
            }
            set_active_display(0);
        }
    }
}

/// Initialise a specific display slot.  Call once per physical output at boot.
pub fn init_display(display: usize) {
    DISPLAYS.with_display_mut(display, |state| {
        state.native = display_native::detect_native_backend();

        if let Some(handoff) = bootinfo::detect_framebuffer_handoff() {
            state.handoff = Some(HandoffFb {
                base: handoff.base,
                size: handoff.size,
                width: handoff.width,
                height: handoff.height,
                stride: handoff.stride,
                format: map_format(handoff.format),
                source: map_source(handoff.source),
                accelerated_scanout: handoff.accelerated_scanout,
            });

            state.mode_width = handoff.width;
            state.mode_height = handoff.height;

            if let Some(mut native) = state.native {
                let target_w = core::cmp::min(native.current_width, handoff.width);
                let target_h = core::cmp::min(native.current_height, handoff.height);
                if display_native::set_mode(&mut native, target_w, target_h).is_ok() {
                    state.mode_width = native.current_width;
                    state.mode_height = native.current_height;
                }
                state.native = Some(native);
            }

            // When virtio-gpu is also present (e.g. QEMU with a boot handoff
            // framebuffer), switch the live scanout backing to our software
            // compositor buffer. Keeping the handoff memory as the active
            // render target splits drawing across two buffers: some widget
            // primitives update `state.pixels()`, others update the handoff
            // framebuffer, and captures end up showing only the old splash.
            #[cfg(feature = "display-virtio-gpu")]
            {
                if let Some(base) = display_virtio_gpu::init_device() {
                    state.virtio_gpu_active = display_virtio_gpu::setup_scanout(
                        base,
                        display,
                        state.mode_width,
                        state.mode_height,
                        state.pixels().as_ptr() as usize,
                        state.mode_width * state.mode_height * core::mem::size_of::<u32>(),
                    );
                }
            }
        } else {
            state.handoff = None;
            state.mode_width = VGA_DEFAULT_WIDTH;
            state.mode_height = VGA_DEFAULT_HEIGHT;
            if let Some(native) = state.native {
                if native.current_width > 0 && native.current_height > 0 {
                    state.mode_width = native.current_width.min(VGA_MAX_WIDTH);
                    state.mode_height = native.current_height.min(VGA_MAX_HEIGHT);
                }
            }
            #[cfg(feature = "display-virtio-gpu")]
            {
                let mut uart = crate::drivers::uart::Uart::new();
                uart.write_line("nexusai: init_display non-handoff: trying virtio-gpu");
                if let Some(base) = display_virtio_gpu::init_device() {
                    uart.write_line(&alloc::format!(
                        "nexusai: virtio-gpu init_device OK, base=0x{:x}",
                        base
                    ));
                    // Try to get resolution from the host/device
                    if let Some((dw, dh)) =
                        display_virtio_gpu::get_resolution_for_scanout(base, display)
                    {
                        if dw >= 640 && dh >= 480 {
                            let (selected_w, selected_h) =
                                select_preconfigured_resolution(dw as usize, dh as usize);
                            state.mode_width = selected_w;
                            state.mode_height = selected_h;
                            uart.write_line(&alloc::format!(
                                "nexusai: display policy={} host={}x{} selected={}x{}",
                                branding::DISPLAY_RESOLUTION_POLICY,
                                dw,
                                dh,
                                selected_w,
                                selected_h
                            ));
                        }
                    } else {
                        uart.write_line("nexusai: no display resolution from host, using defaults");
                    }

                    // Setup scanout with the DETECTED (or default) mode dimensions.
                    // IMPORTANT: The backing buffer is VGA_MAX_WIDTH (max) wide, but the
                    // scanout resource will be mode_width wide.
                    // We must ensure that the VirtIO resource created matches strictly
                    // the contiguous memory layout we govern here.
                    //
                    // Since our static buffer is linear [0..MAX], passing it as-is
                    // to a smaller resolution resource is tricky if we want 2D indexing to work naturally.
                    //
                    // SIMPLIFICATION: We will tell VirtIO that the resource has stride = mode_width.
                    // This means we must pack our drawing into the first (mode_width * mode_height) pixels
                    // of the static buffer, effectively ignoring the rest of the static array.
                    //
                    // We do NOT use the full VGA_MAX_WIDTH as stride, because VirtIO 2D resources
                    // assume tightly packed lines.

                    state.virtio_gpu_active = display_virtio_gpu::setup_scanout(
                        base,
                        display,
                        state.mode_width,
                        state.mode_height,
                        state.pixels().as_ptr() as usize,
                        state.mode_width * state.mode_height * core::mem::size_of::<u32>(),
                    );
                } else {
                    uart.write_line("nexusai: virtio-gpu init_device FAILED");
                    state.virtio_gpu_active = false;
                }
            }
        }
    });

    if display == 0 {
        DISPLAYS.set_count(1);
        // Set MMIO base for display 0 (if MMIO is enabled)
        DISPLAYS.with_display_mut(display, |state| {
            if memory::ENABLE_VGA_MMIO {
                state.mmio_base = Some(memory::VGA_MMIO_BASE);
            }
        });
    } else {
        let cur = DISPLAYS.get_count();
        if display + 1 > cur {
            DISPLAYS.set_count(display + 1);
        }
        // Display 1+ default to no MMIO support (no base address configured)
    }

    // Draw boot screen - this will render to software buffer
    set_active_display(display);
    draw_boot_screen(0);

    // Force an initial flush to activate the display after the boot splash.
    // Native RK3588/RPi backends need the software compositor copied to the
    // hardware scanout buffer; direct firmware handoff framebuffers need their
    // cache lines cleaned so display DMA sees the new pixels.
    DISPLAYS.with_display_mut(display, |state| {
        let ok = if use_direct_handoff_fb(state) {
            state.handoff.is_some_and(clean_handoff_framebuffer)
        } else {
            flush_outputs(display, state)
        };
        state.last_flush_ok = ok;
        if ok {
            state.frames_flushed = state.frames_flushed.saturating_add(1);
        }
    });

    // Force an initial flush to activate virtio-gpu display if available
    #[cfg(feature = "display-virtio-gpu")]
    {
        DISPLAYS.with_display_mut(display, |state| {
            if state.virtio_gpu_active {
                let _ = display_virtio_gpu::flush_scanout(display);
            }
        });
    }
}

pub fn status() -> VgaStatus {
    status_for_display(active())
}

/// Cheap hot-path accessor: the active display's mode dimensions without
/// assembling a full `VgaStatus` (which the GUI input/cursor paths were
/// rebuilding several times per mouse move).
pub fn mode_dims() -> (usize, usize) {
    DISPLAYS.with_display_ref(active(), |state| (state.mode_width, state.mode_height))
}

/// Display mode generation (2026-12-17, "the OS should adapt to the change in
/// resolution of the monitor"): bumped every time a mode setter runs
/// (`set_mode`, `set_native_mode_dims`, `set_native_handoff_fb` - the last
/// is what an HDMI re-probe, `hdmi mode` and `camera follow` reach).  A
/// screen owner that laid itself out for one size (the window manager, an
/// NXUI window, the idle start-logo screen) compares it with the value it
/// drew for and lays itself out again.  A counter rather than the dims
/// alone: a re-probe can also replace the scanout buffer at the same size.
static MODE_GENERATION: AtomicUsize = AtomicUsize::new(0);

pub fn mode_generation() -> usize {
    MODE_GENERATION.load(Ordering::Acquire)
}

/// Something else had the screen: NXUI windows and the desktop draw
/// themselves again in full (2026-12-24, the release panel).
pub fn screen_was_taken() {
    bump_mode_generation();
}

/// Nobody may copy the screen now: it shows a sign-in or patient data that
/// goes into no recording (2026-12-24, `kernel::release_panel_ui`).
static PRIVATE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn set_private(on: bool) {
    PRIVATE.store(on, Ordering::Release);
}

#[must_use]
pub fn is_private() -> bool {
    PRIVATE.load(Ordering::Acquire)
}

fn bump_mode_generation() {
    MODE_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn status_for_display(display: usize) -> VgaStatus {
    DISPLAYS.with_display_ref(display, |state| VgaStatus {
        width: state.handoff.map_or(VGA_DEFAULT_WIDTH, |fb| fb.width),
        height: state.handoff.map_or(VGA_DEFAULT_HEIGHT, |fb| fb.height),
        mode_width: state.mode_width,
        mode_height: state.mode_height,
        mmio_enabled: memory::ENABLE_VGA_MMIO,
        frames_rendered: state.frames_rendered,
        frames_flushed: state.frames_flushed,
        last_flush_ok: state.last_flush_ok,
        backend: backend_from_state(state),
        handoff_source: state.handoff.map_or(VgaHandoffSource::None, |fb| fb.source),
        accelerated_scanout: state.native.is_some_and(|native| native.caps.accelerated)
            || state.virtio_gpu_active
            || state.handoff.is_some_and(|fb| fb.accelerated_scanout),
        supports_4k: state
            .native
            .is_some_and(|native| display_native::supports_4k(native.caps))
            || state
                .handoff
                .is_some_and(|fb| fb.width >= 3840 && fb.height >= 2160),
        supports_8k: state
            .native
            .is_some_and(|native| display_native::supports_8k(native.caps))
            || state
                .handoff
                .is_some_and(|fb| fb.width >= 7680 && fb.height >= 4320),
        format: state
            .handoff
            .map_or(VgaPixelFormat::Argb8888, |fb| fb.format),
    })
}

/// Set ONLY the compositor's mode width/height — no VOP2 reprogramming. The RK3588
/// native HDMI bring-up owns the VOP2 scanout (`VOP2_HW_OWNED`); it must still tell the
/// software compositor the real resolution so `draw_boot_screen` / `flush_mmio` use the
/// right size + stride. Calling the full `set_mode()` would route through
/// `display_rk3588` (avoided); leaving the mode unset leaves `mode_width/height` at 0,
/// which makes `draw_boot_screen` divide/index by zero and panic (→ lost HDMI signal).
pub fn set_native_mode_dims(width: usize, height: usize) {
    if width == 0 || height == 0 {
        return;
    }
    DISPLAYS.with_display_mut(active(), |state| {
        state.mode_width = width.min(VGA_MAX_WIDTH);
        state.mode_height = height.min(VGA_MAX_HEIGHT);
        sync_pixel_store(state);
    });
    bump_mode_generation();
}

/// Register an already-live framebuffer — one the platform bring-up is *already*
/// scanning out (e.g. the RK3588 plane inherited from Rockchip U-Boot and repointed at
/// our buffer) — as a direct-handoff FB. `draw_boot_screen` then renders the boot UI
/// straight into `base` via the handoff path, which honours `stride_px` (the plane's
/// VIR stride in pixels) for the row pitch and performs NO VOP2 reprogramming and NO
/// compositor flush. That is exactly what is required when the bring-up owns the
/// scanout (`VOP2_HW_OWNED)`: routing the boot UI through the normal flush path is what
/// previously dropped the HDMI signal, because the native flush swaps/reprograms the
/// VOP2. Also sets the compositor mode dims. `base` must be the FB the hardware scans.
pub fn set_native_handoff_fb(base: usize, width: usize, height: usize, stride_px: usize) {
    crate::drivers::vga::note_gui_plane_write();
    if base == 0 || width == 0 || height == 0 {
        return;
    }
    // VIR stride is in 4-byte words (== pixels for XRGB8888); HandoffFb wants bytes.
    let stride_bytes = stride_px.max(width).saturating_mul(4);
    DISPLAYS.with_display_mut(active(), |state| {
        // Re-registering the scanout FB invalidates any live flip chain (the
        // chain's front0/mmio_base bookkeeping names the OLD FB). Tear it
        // down first; the chain re-arms lazily at the next present against
        // the new FB.
        teardown_flip_chain_locked(state);
        state.flip.tried = false;
        let w = width.min(VGA_MAX_WIDTH);
        let h = height.min(VGA_MAX_HEIGHT);
        state.mode_width = w;
        state.mode_height = h;
        state.handoff = Some(HandoffFb {
            base,
            size: stride_bytes.saturating_mul(h),
            width: w,
            height: h,
            stride: stride_bytes,
            format: VgaPixelFormat::Xrgb8888,
            source: VgaHandoffSource::DtSimpleFramebuffer,
            accelerated_scanout: false,
        });
        // Route the pixel-buffer → MMIO blit (flush_mmio) to the handoff FB
        // so that drawing functions that write to the pixel buffer (fill_gradient_v,
        // fill_rounded_rect, draw_shadow, etc.) also reach the physical scanout buffer.
        state.mmio_base = Some(base);
        sync_pixel_store(state);
    });
    bump_mode_generation();
}

pub fn set_mode(width: usize, height: usize) -> Result<(), VgaModeError> {
    let r = set_mode_locked(width, height);
    if r.is_ok() {
        bump_mode_generation();
    }
    r
}

fn set_mode_locked(width: usize, height: usize) -> Result<(), VgaModeError> {
    DISPLAYS.with_display_mut(active(), |state| {
        if width == 0 || height == 0 {
            return Err(VgaModeError::InvalidMode);
        }

        // The VGA_MAX 4K ceiling bounds the software / virtio-gpu / handoff
        // paths; a native backend may advertise beyond it (the RK3588 VOP2 is
        // 8K-capable, see display_rk3588 caps), and then ITS caps are the
        // acceptance bound (2026-10-28: test-vga-cli-rk3588 expects
        // `vga mode 7680x4320` accepted on native-rk3588 and rejected on
        // native-rpi whose caps top out at 4096x2160).  The handoff branch
        // below still clamps to the actual handoff FB size.
        let (max_w, max_h) = match state.native {
            Some(native) => (
                core::cmp::max(VGA_MAX_WIDTH, native.caps.max_width),
                core::cmp::max(VGA_MAX_HEIGHT, native.caps.max_height),
            ),
            None => (VGA_MAX_WIDTH, VGA_MAX_HEIGHT),
        };
        if width > max_w || height > max_h {
            return Err(VgaModeError::InvalidMode);
        }

        // A mode change invalidates a previous direct-scanout decline (the
        // one-shot probe may have run at boot-splash geometry): allow the next
        // flush to re-attempt. Never touched once scanout is live.
        let di = state.display_idx.min(MAX_DISPLAYS - 1);
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        unsafe {
            if !DIRECT_SCANOUT[di] {
                DIRECT_SCANOUT_TRIED[di] = false;
            }
        }

        // A mode change also invalidates a live flip chain: its buffers are
        // sized for the old mode. Tear down onto the original handoff FB
        // (always FB-sized, so it can scan any mode the FB fits) and re-arm
        // the lazy setup for the new mode.
        teardown_flip_chain_locked(state);
        state.flip.tried = false;

        if let Some(mut native) = state.native {
            display_native::set_mode(&mut native, width, height)
                .map_err(|_| VgaModeError::InvalidMode)?;

            if let Some(handoff) = state.handoff {
                if width > handoff.width || height > handoff.height {
                    return Err(VgaModeError::InvalidMode);
                }
                state.mode_width = width;
                state.mode_height = height;
                state.native = Some(native);
                sync_pixel_store(state);
                return Ok(());
            }

            state.mode_width = width;
            state.mode_height = height;
            state.native = Some(native);
            sync_pixel_store(state);
            return Ok(());
        }

        if let Some(handoff) = state.handoff {
            if width > handoff.width || height > handoff.height {
                return Err(VgaModeError::InvalidMode);
            }
            state.mode_width = width;
            state.mode_height = height;
            sync_pixel_store(state);
            return Ok(());
        }

        if width <= VGA_MAX_WIDTH && height <= VGA_MAX_HEIGHT {
            state.mode_width = width;
            state.mode_height = height;
            sync_pixel_store(state);
            return Ok(());
        }

        Err(VgaModeError::Unsupported)
    })
}

// ── GUI frame-rate cap (vsync-like present pacing) ──────────────────────────
// The GUI render path is now far faster than the panel refresh (present ~ms),
// so without pacing it spins at hundreds of fps on a 60 Hz panel — wasted cycles
// and tearing.  Pace presents to the panel refresh using the architected
// counter directly (CNTFRQ = 24 MHz, set by the skeleton _start — reliable,
// unlike the Python `ticks_ms`).  The cap rate is DERIVED FROM THE MONITOR: the
// boot EDID parse computes refresh = pixclk / (htotal*vtotal) for the live mode
// (e.g. 277250 kHz / (2080*2222) = 60 Hz for the 1920x2160 panel) and stores it
// via `set_display_refresh_hz`.  Only throttles presents FASTER than the refresh
// — slower content (video/camera ≤ refresh) never waits.
static mut FRAME_CAP_PERIOD: u64 = 0; // counter ticks per refresh period (0 = uninit)
static mut FRAME_CAP_LAST: u64 = 0; // counter value at the last paced present
static mut DISPLAY_REFRESH_HZ: u32 = 60; // panel refresh; set from EDID at boot

/// Record the panel's refresh rate (Hz), derived from the EDID-parsed display
/// mode at boot (`refresh = pixclk / (htotal*vtotal)`).  Used to pace the GUI
/// render loop to the monitor.  Clamped to a sane range; defaults to 60 Hz until
/// set.  Call before the GUI loop starts (the cap caches the period on first
/// present).
pub fn set_display_refresh_hz(hz: u32) {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        DISPLAY_REFRESH_HZ = hz.clamp(24, 240);
    }
}

/// The panel's refresh rate (Hz), as recorded from EDID at boot (or the 60 Hz
/// default).  Exposed to the GUI so animation timers can pace themselves to the
/// monitor instead of a hardcoded interval.
pub fn display_refresh_hz() -> u32 {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe { DISPLAY_REFRESH_HZ }
}

/// Busy-wait until ~one panel-refresh period has elapsed since the previous
/// paced present (caches the period + logs it on first use).  Never blocks
/// longer than one period (so the first/a slow frame can't stall) and never
/// throttles content already slower than the refresh.
unsafe fn gui_present_cap() {
    // Safety: single-threaded cooperative GUI path — the FRAME_CAP_* statics
    // are only touched from present pacing on the primary core.
    if unsafe { FRAME_CAP_PERIOD } == 0 {
        let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
        // Safety: same statics contract.
        let hz = u64::from(unsafe { DISPLAY_REFRESH_HZ }.max(1));
        // Safety: same statics contract.
        unsafe { FRAME_CAP_PERIOD = (freq / hz).max(1) };
        // (One-time "GUI present cap = N Hz" UART line removed — it was boot
        // diagnostic noise. The period is still computed and cached here.)
    }
    let now = crate::arch::aarch64::counter_value();
    // Safety: same statics contract as above.
    let (last, period) = unsafe { (FRAME_CAP_LAST, FRAME_CAP_PERIOD) };
    let target = last.wrapping_add(period);
    if now < target && target - now <= period {
        // Doze instead of busy-spinning: WFE wakes on the timer IRQ / input
        // IRQs / SEV (the same events the WM idle loop relies on), so on the
        // single-core cooperative kernel the pacing wait no longer burns the
        // core that the MicroPython interpreter and input polling need. The
        // recheck bounds oversleep to one wake-event granularity, and the
        // outer `target - now <= FRAME_CAP_PERIOD` guard already bounds the
        // total wait to one refresh period.
        while crate::arch::aarch64::counter_value() < target {
            crate::arch::aarch64::wait_for_event();
        }
        // Safety: same statics contract as above.
        unsafe { FRAME_CAP_LAST = target };
    } else {
        // Safety: same statics contract as above.
        unsafe { FRAME_CAP_LAST = now };
    }
}

/// Count of mutable accesses to the GUI plane (`pixels_mut`,
/// `framebuffer_direct_ptr`).  The one central "GUI plane write" signal:
/// the live pane's hardware overlay (path A) is allowed only while every
/// increment since its own last draw came from that draw (fail closed - a
/// read-mostly accessor counted here only ever turns the overlay off).
static GUI_PLANE_WRITES: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Count a GUI-plane write made through a raw pointer or scanout address
/// handed out by a display path (fix round 2: every such entry point calls
/// this; see the live pane task-5 report for the list).
pub fn note_gui_plane_write() {
    GUI_PLANE_WRITES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// See `GUI_PLANE_WRITES`.
#[must_use]
pub fn gui_plane_writes() -> u64 {
    GUI_PLANE_WRITES.load(core::sync::atomic::Ordering::Acquire)
}

/// Begin a batch frame: suppress per-call flushes until `end_frame()`.
pub fn begin_frame() {
    DISPLAYS.with_display_mut(active(), |state| {
        state.batch_active = true;
    });
}

/// Forget a batch frame a script left open, on every display, without
/// presenting what it drew (interpreter reset, 2026-12-24): under an open
/// frame no later drawing reaches the screen.
pub fn drop_open_frames() {
    for id in 0..MAX_DISPLAYS {
        DISPLAYS.with_display_mut(id, |state| state.batch_active = false);
    }
}

/// End a batch frame: flush once and re-enable per-call flushing.
pub fn end_frame() {
    DISPLAYS.with_display_mut(active(), |state| {
        state.batch_active = false;
        let ok = if state.virtio_gpu_active {
            display_virtio_gpu::flush_scanout(active())
        } else {
            // Unified flush: copy pixel buffer → physical scanout FB (flush_mmio)
            // then clean the D-cache so the VOP2 DMA sees the new frame.
            // flush_mmio uses state.mmio_base which is set to fb.base in
            // set_native_handoff_fb(), so this covers the RK3588 handoff path too.
            // Functions that wrote to the pixel buffer (fill_gradient_v,
            // fill_rounded_rect, draw_shadow, fill_rect, clear, …) all land here.
            flush_outputs(active(), state)
        };
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        if ok {
            state.frames_flushed = state.frames_flushed.saturating_add(1);
        }
    });
    // Pace this present to the panel refresh (derived from the monitor; only
    // throttles when we're rendering faster than the refresh). See gui_present_cap.
    // Safety: gui_present_cap's statics contract — single-threaded GUI present path.
    unsafe {
        gui_present_cap();
    }
}

/// End a batch frame flushing ONLY the given rectangles instead of the whole
/// framebuffer — the partial-redraw analogue of `end_frame()`.  Used by scene
/// fast paths (e.g. the dashboard detail-sheet slide animation) that repaint a
/// bounded region and must not pay the full-screen copy + D-cache clean.
pub fn end_frame_rects(rects: &[(usize, usize, usize, usize)]) {
    DISPLAYS.with_display_mut(active(), |state| {
        state.batch_active = false;
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        state.frames_flushed = state.frames_flushed.saturating_add(1);
    });
    flush_rects(rects);
    // Consume the row-band dirty accumulation: the rects above are the
    // authoritative flush for this frame. Without this, the NEXT plain
    // end_frame would flush the accumulated full-width band anyway,
    // re-introducing the screen-wide stripe the exact rects avoid.
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        DIRTY_Y_MIN = usize::MAX;
        DIRTY_Y_MAX = 0;
    }
    // NO pacing wait here (unlike end_frame): exact-rect presents are all
    // timer/event-driven — they cannot free-run — and gui_present_cap
    // advances its slot a FULL period per present, so a loop step with two
    // presents (animation tick + queued partials) serialized to ~33 ms,
    // halving animation FPS exactly when input added extra presents (the
    // "mouse movement slows the animation" symptom). Full-frame end_frame
    // keeps the cap: it is the only present that can free-run.
}

// ── Deferred scanout flush (for camstream rate-limiting) ──────────────
// This flag skips ONLY the virtio-gpu flush_scanout call (the expensive
// DMA transfer + busy-wait).  D-cache flushing still happens so the
// framebuffer is ready for DMA whenever the caller triggers a manual
// flush.  Unlike batch_active, this does NOT affect draw_rgb_buffer or
// any other VGA function — only draw_rgb_buffer_scaled checks it.
static mut DEFER_SCANOUT_FLUSH: bool = false;

/// Dirty-rect tracker for deferred flush: accumulates the bounding box
/// of all draw calls since the last flush so that `flush_scanout_now()`
/// can transfer only the modified rows instead of the full ~32 MB FB.
static mut DIRTY_Y_MIN: usize = usize::MAX;
static mut DIRTY_Y_MAX: usize = 0; // exclusive: one past last dirty row

/// Direct (zero-copy) scanout state, per display. Module statics mirror the
/// `DIRTY_Y_MIN`/`DIRTY_Y_MAX` / `DEFER_SCANOUT_FLUSH` pattern (single-threaded
/// cooperative kernel), so `flush_outputs` keeps its `&PerDisplayState`
/// signature and all ~15 call sites stay unchanged.
///
/// `DIRECT_SCANOUT[d]` true ⇒ VOP2 scans display `d`'s working buffer directly;
/// `end_frame` only cleans dirty rows (no copy). `DIRECT_SCANOUT_TRIED[d]`
/// makes the lazy enable a one-shot (no per-frame VOP2 probe on fallback).
static mut DIRECT_SCANOUT: [bool; MAX_DISPLAYS] = [false; MAX_DISPLAYS];
static mut DIRECT_SCANOUT_TRIED: [bool; MAX_DISPLAYS] = [false; MAX_DISPLAYS];

/// Opt-in gate for zero-copy direct scanout, default OFF. Verified working on
/// the 5B (2026-07-16) but single-buffered: the panel scans the compose buffer
/// live, so mid-frame intermediate states leak on cache eviction (small square
/// artifacts at click/redraw sites). Until page-flip double buffering lands,
/// the dirty-row copy path (`flush_mmio`) is the artifact-free default.
/// Enable for experiments with `gpu scanout on` before `gui run`.
static DIRECT_SCANOUT_OPT_IN: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Request (or un-request) the zero-copy direct-scanout experiment. Takes
/// effect at the next flush; turning it off after enable requires a reboot
/// (the plane repoint is not reverted).
pub fn set_direct_scanout_opt_in(on: bool) {
    DIRECT_SCANOUT_OPT_IN.store(on, core::sync::atomic::Ordering::Release);
}

/// Whether the opt-in is set (not whether scanout is live; see `gpu scanout`).
pub fn direct_scanout_opt_in() -> bool {
    DIRECT_SCANOUT_OPT_IN.load(core::sync::atomic::Ordering::Acquire)
}

/// Whether zero-copy scanout is live on the active display.
pub fn direct_scanout_active() -> bool {
    let di = active().min(MAX_DISPLAYS - 1);
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe { DIRECT_SCANOUT[di] }
}

// ── Page-flip double buffering (Phase 2, RK3588 native handoff path) ─────────
// The single-buffered flush_mmio path copies the compose buffer into the FB
// WHILE the VOP2 plane scans it → frames tear on the board. The flip chain
// instead copies into the non-scanned buffer and flips the plane's FB address
// at the frame boundary (cfg_done latches on FS), which is tear-free. Module
// statics mirror the DIRTY_Y_* / DIRECT_SCANOUT pattern (single-threaded
// cooperative kernel); the chain itself lives in PerDisplayState.
//
// Per-display, per-flip-buffer dirty row bands. Every draw marks BOTH bands:
// each scanout buffer must receive every change before it is flipped on
// screen again — resetting one global band per present (the flush_mmio model)
// would starve whichever buffer was not the target and flicker the stale rows
// on alternating frames (the classic double-buffer divergence bug). Index 0 =
// the original handoff FB (FlipState.front0), index 1 = the heap back buffer.
static mut FLIP_BAND_MIN: [[usize; 2]; MAX_DISPLAYS] = [[usize::MAX; 2]; MAX_DISPLAYS];
static mut FLIP_BAND_MAX: [[usize; 2]; MAX_DISPLAYS] = [[0; 2]; MAX_DISPLAYS];

/// Runtime escape hatch for the flip chain (`gpu flip off`), default ON.
/// Unlike the direct-scanout experiment this is the intended production path;
/// disabling reverts to the legacy flush-into-scanned-FB behavior (tears).
static FLIP_ENABLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(true);

/// Throttle for the flip-latch timeout UART note (a dead/halted VP would
/// otherwise spam once per present).
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
static mut FLIP_TIMEOUT_LOGS: u32 = 0;
/// Consecutive latch-timeout streak per display (2026-10-04, 5B perf
/// regression): a board whose VP latch bit never clears (wrong VP resolved,
/// dead dclk) otherwise pays the full wait on EVERY present — up to 50 ms of
/// busy-spin per frame inside the display lock, which starved NPU inference
/// and SD/memory benchmarks ~10x. Three strikes and the chain tears itself
/// down to the legacy copy path; a single successful latch resets the streak.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
static mut FLIP_TIMEOUT_STREAK: [u32; MAX_DISPLAYS] = [0; MAX_DISPLAYS];

/// Enable/disable the page-flip chain (`gpu flip on|off`). Turning it OFF
/// while a chain is live repoints the plane at the original handoff FB
/// (always FB-sized, so safe under any mode) and reverts to the legacy
/// single-buffer flush; the back buffer is kept for a later re-enable.
/// Turning it ON re-arms the one-shot lazy setup (it re-runs at the next
/// present).
pub fn set_flip_enabled(on: bool) {
    FLIP_ENABLED.store(on, Ordering::Release);
    if on {
        DISPLAYS.with_display_mut(active(), |state| {
            state.flip.tried = false;
        });
    } else {
        teardown_flip_chain();
    }
}

/// Whether the flip chain is enabled (not whether it is live; see
/// [`flip_active`]). Default ON.
pub fn flip_enabled() -> bool {
    FLIP_ENABLED.load(Ordering::Acquire)
}

/// Whether page-flip double buffering is live on the active display.
pub fn flip_active() -> bool {
    DISPLAYS.with_display_ref(active(), |state| state.flip.chain.is_active())
}

/// Tear down a live flip chain: repoint the plane at the original handoff FB
/// (sized fb.width × fb.height, so it is always a safe scanout target
/// regardless of mode), restore `handoff.base`/`mmio_base` to it, and force
/// the next legacy flush to repaint the full frame (the FB is stale by all
/// the presents that went to the back buffer).
fn teardown_flip_chain() {
    DISPLAYS.with_display_mut(active(), |state| {
        teardown_flip_chain_locked(state);
    });
}

/// Inner teardown, callable with the display state already borrowed.
/// The cfg gate keeps non-RK3588 builds free of the VOP2 repoint; elsewhere
/// a flip chain can never be live, so the default body is a no-op.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
fn teardown_flip_chain_locked(state: &mut PerDisplayState) {
    if !state.flip.chain.is_active() {
        return;
    }
    let front0 = state.flip.front0;
    crate::drivers::vop2_rk3588::repoint_plane_fb(state.flip.yrgb_off, front0);
    // Wait (bounded) for the teardown repoint to latch so the plane is back
    // on front0 deterministically before legacy presents resume writing it.
    let _ = crate::drivers::vop2_rk3588::wait_flip_latched(state.flip.vp, 50_000);
    state.flip.chain.deactivate();
    state.flip.pending = false;
    // Presents write the scanned buffer directly from here on.
    unsafe {
        DIRECT_FLIP_BARS[state.display_idx.min(MAX_DISPLAYS - 1)] = [None; 2];
    }
    if let Some(mut fb) = state.handoff {
        fb.base = front0;
        state.handoff = Some(fb);
    }
    state.mmio_base = Some(front0);
    // Full repaint of the restored scanout buffer on the next present.
    mark_dirty_rows(0, state.mode_height);
}

#[cfg(not(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
)))]
fn teardown_flip_chain_locked(_state: &mut PerDisplayState) {}

/// Record that rows `y .. y+h` were modified.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn mark_dirty_rows(y: usize, h: usize) {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        if y < DIRTY_Y_MIN {
            DIRTY_Y_MIN = y;
        }
        let bottom = y + h;
        if bottom > DIRTY_Y_MAX {
            DIRTY_Y_MAX = bottom;
        }
        // Fold into both flip-buffer bands (see FLIP_BAND_MIN comment). The
        // bands are consumed only while a flip chain is live; otherwise they
        // harmlessly saturate at the full-screen band.
        let di = active().min(MAX_DISPLAYS - 1);
        for b in 0..2 {
            if y < FLIP_BAND_MIN[di][b] {
                FLIP_BAND_MIN[di][b] = y;
            }
            if bottom > FLIP_BAND_MAX[di][b] {
                FLIP_BAND_MAX[di][b] = bottom;
            }
        }
    }
}

pub fn set_defer_scanout_flush(defer: bool) {
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    unsafe {
        DEFER_SCANOUT_FLUSH = defer;
    }
    // Deferred-flush video writes the scanned FB directly through
    // framebuffer_direct_ptr* — incompatible with the flip chain's
    // copy-then-repoint protocol (the direct writes would land in whichever
    // buffer the plane happens to scan, and the next flip would present a
    // compose buffer without them). Video mode wins: tear the chain down.
    if defer {
        teardown_flip_chain();
    }
}

/// Return a raw pointer to the handoff framebuffer for zero-copy writes.
///
/// Returns `Some((ptr, stride_px, width, height))` when:
///  - deferred scanout flush is active
///  - a 32-bpp handoff FB exists
///  - the display dimensions match `expected_w × expected_h`
///  - the FB is packed (`stride_px` == width), so row-major ARGB output
///    from the JPEG decoder can be written directly
///
/// The caller MUST call `mark_frame_rendered()` after writing pixels.
pub fn framebuffer_direct_ptr(expected_w: usize, expected_h: usize) -> Option<(*mut u32, usize)> {
    GUI_PLANE_WRITES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    if !unsafe { DEFER_SCANOUT_FLUSH } {
        return None;
    }
    DISPLAYS.with_display_ref(active(), |state| {
        if state.virtio_gpu_active {
            if state.mode_width != expected_w || state.mode_height != expected_h {
                return None;
            }
            let pixel_count = expected_w * expected_h;
            return Some((state.pixels().as_ptr().cast_mut(), pixel_count));
        }

        let fb = state.handoff?;
        let bpp = handoff_bpp(fb.format);
        if bpp != 4 {
            return None;
        }
        let stride_px = fb.stride / 4;
        if state.mode_width != expected_w || state.mode_height != expected_h {
            return None;
        }
        if stride_px != expected_w {
            return None; // padded stride — can't do row-major direct write
        }
        let pixel_count = expected_w * expected_h;
        let fb_size = fb.stride * fb.height;
        if fb_size == 0 || fb_size > fb.size {
            return None;
        }
        Some((fb.base as *mut u32, pixel_count))
    })
}

/// Return a raw pointer to a specific row within the handoff framebuffer,
/// plus the row stride in pixels.  This enables zero-copy JPEG decode at a
/// centred position inside a larger display (e.g. 1080p video centred in a
/// 4K framebuffer) — the JPEG decoder writes rows using `stride_px` spacing
/// instead of its own image width, placing pixels in the correct FB columns.
///
/// Returns `Some((ptr_at_row, stride_px))` on success.
/// `ptr_at_row` points to pixel (`x_off`, `y_off`) in the framebuffer.
///
/// The caller MUST call `mark_frame_rendered(y_off, height)` after writing.
pub fn framebuffer_direct_ptr_at(
    x_off: usize,
    y_off: usize,
    width: usize,
    height: usize,
) -> Option<(*mut u32, usize)> {
    crate::drivers::vga::note_gui_plane_write();
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    if !unsafe { DEFER_SCANOUT_FLUSH } {
        return None;
    }
    DISPLAYS.with_display_ref(active(), |state| {
        if state.virtio_gpu_active {
            if x_off + width > state.mode_width {
                return None;
            }
            if y_off + height > state.mode_height {
                return None;
            }
            let stride_px = state.mode_width;
            let offset = y_off * stride_px + x_off;
            return Some((
                // Safety: offset = y_off*stride_px + x_off was bounds-checked against mode geometry above; pixels() is the live scanout store.
                unsafe { state.pixels().as_ptr().cast_mut().add(offset) },
                stride_px,
            ));
        }

        let fb = state.handoff?;
        let bpp = handoff_bpp(fb.format);
        if bpp != 4 {
            return None;
        }
        let stride_px = fb.stride / 4;
        // Bounds check
        if x_off + width > state.mode_width {
            return None;
        }
        if y_off + height > state.mode_height {
            return None;
        }
        let fb_size = fb.stride * fb.height;
        if fb_size == 0 || fb_size > fb.size {
            return None;
        }
        let offset = y_off * stride_px + x_off;
        // Safety: offset bounds derive from the fb_size/stride checks above; fb.base is the handoff scanout buffer.
        Some((unsafe { (fb.base as *mut u32).add(offset) }, stride_px))
    })
}

/// Record that a frame was decoded directly into the handoff framebuffer,
/// bypassing `draw_argb_buffer`.  Updates frame counter and dirty-row tracker.
pub fn mark_frame_rendered(y: usize, h: usize) {
    DISPLAYS.with_display_mut(active(), |state| {
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        state.last_flush_ok = true;
    });
    mark_dirty_rows(y, h);
}

/// Manually flush the framebuffer to the host display right now.
/// Uses the dirty-row tracker to limit D-cache flush and DMA transfer
/// to only the modified region of the framebuffer.
pub fn flush_scanout_now() {
    DISPLAYS.with_display_mut(active(), |state| {
        if state.secondary_out {
            state.last_flush_ok = secondary_present(state);
            return;
        }
        // See `flush_outputs`: a held present leaves the rows dirty.
        if gui_present_held() {
            return;
        }
        overlay_layer_drop_stale();
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        let (dy_min, dy_max) = unsafe { (DIRTY_Y_MIN, DIRTY_Y_MAX) };
        // Reset dirty tracker for next batch
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        unsafe {
            DIRTY_Y_MIN = usize::MAX;
            DIRTY_Y_MAX = 0;
        }

        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            let fb_size = fb.stride * fb.height;
            if fb_size == 0 || fb_size > fb.size {
                return;
            }
            if dy_min < dy_max {
                let clamped_max = dy_max.min(fb.height);

                // For virtio-gpu: the host reads our backing memory via a
                // software memcpy (no hardware DMA controller involved).
                // On Apple Silicon HVF the CPU caches are hardware-coherent
                // across all cores, so the QEMU host thread sees our stores
                // immediately — the expensive per-cache-line DC CVAC walk
                // over the entire 33 MB 4K framebuffer is unnecessary.
                // A store-release fence ensures ordering.
                if state.virtio_gpu_active {
                    core::sync::atomic::fence(core::sync::atomic::Ordering::Release);
                } else {
                    let start = fb.base + dy_min * fb.stride;
                    let end = fb.base + clamped_max * fb.stride;
                    crate::arch::aarch64::clean_data_cache_range(start, end);
                }

                // Transfer only the dirty rows to the host GPU — avoids
                // DMA-ing the full ~32 MB resource for partial updates.
                if state.virtio_gpu_active {
                    let _ = display_virtio_gpu::flush_scanout_rows(
                        active(),
                        dy_min as u32,
                        clamped_max as u32,
                        true,
                    );
                }
            } else if !state.virtio_gpu_active {
                // No dirty region known — flush entire FB as fallback
                crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + fb_size);
            } else {
                // No dirty rows — full transfer as fallback
                crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + fb_size);
                let _ = display_virtio_gpu::flush_scanout(active());
            }
        } else if state.virtio_gpu_active {
            if dy_min < dy_max {
                let clamped_max = dy_max.min(state.mode_height);
                let _ = display_virtio_gpu::flush_scanout_rows(
                    active(),
                    dy_min as u32,
                    clamped_max as u32,
                    false,
                );
            } else {
                let _ = display_virtio_gpu::flush_scanout(active());
            }
        }
    });
}

/// Save a rectangular region from the software pixel buffer into `buf`.
/// Returns the number of pixels written to `buf`.
/// For handoff framebuffers, reads directly from video memory.
pub fn save_rect(x: usize, y: usize, w: usize, h: usize, buf: &mut [u32]) -> usize {
    if w == 0 || h == 0 {
        return 0;
    }
    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        let cw = core::cmp::min(w, mode_w.saturating_sub(x));
        let ch = core::cmp::min(h, mode_h.saturating_sub(y));
        if cw == 0 || ch == 0 || buf.len() < cw * ch {
            return 0;
        }

        // ALWAYS the shadow pixel buffer: every draw primitive composes into
        // state.pixels() (see clear()), and under zero-copy direct scanout
        // VOP2 scans pixels() itself — the original handoff FB is stale and
        // off-screen. Reading the handoff FB here returned garbage backing
        // (the ghost-cursor "tails" seen on the 5B at 4K).
        for row in 0..ch {
            let src_start = (y + row) * mode_w + x;
            let dst_start = row * cw;
            buf[dst_start..dst_start + cw]
                .copy_from_slice(&state.pixels()[src_start..src_start + cw]);
        }
        cw * ch
    })
}

/// Scale a physical XRGB8888 buffer into `[x, y, w, h]` of the GUI's shadow
/// pixel buffer with RGA2 (2026-11-21, demo video stream: a native-size
/// stream frame into the `video` pane).  Writes the SAME surface as
/// [`restore_rect`] and marks the same dirty rows, so the flip chain and the
/// partial present carry it to the panel like any other draw.
///
/// Returns false - nothing drawn - when the rectangle leaves the mode, when
/// RGA2 is not built or declines (unavailable, geometry outside its 8x
/// range), or when the shadow buffer is not addressable by it; the caller
/// then draws another way.
///
/// The SOURCE must already be in memory, not in the CPU cache: the stream
/// buffers are written by RGA2 (their CPU-written bars are flushed when
/// written) and the small picture is flushed when its job is submitted.  So
/// the source is not flushed again here - at 4K that is a 33 MB cache walk
/// per frame on the core that draws the vitals (final review I6).
#[allow(clippy::too_many_arguments)]
pub fn blit_scaled_phys(
    src_pa: usize,
    src_stride: usize,
    src_w: u32,
    src_h: u32,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
) -> bool {
    crate::drivers::vga::note_gui_plane_write();
    #[cfg(all(target_os = "none", feature = "rga-2d"))]
    {
        DISPLAYS.with_display_mut(active(), |state| {
            let (mode_w, mode_h) = (state.mode_width, state.mode_height);
            if w < 2 || h < 2 || x + w > mode_w || y + h > mode_h {
                return false;
            }
            let dst = state.pixels_mut().as_mut_ptr() as usize;
            let end = dst + mode_w * mode_h * core::mem::size_of::<u32>();
            if !crate::kernel::memory::dma_pa_ok(dst as u64)
                || !crate::kernel::memory::dma_pa_ok(end as u64)
            {
                return false;
            }
            if !crate::drivers::rga_rk3588::blit_src_presynced(
                src_pa,
                src_stride,
                src_w,
                src_h,
                dst,
                mode_w * core::mem::size_of::<u32>(),
                x as u32,
                y as u32,
                w as u32,
                h as u32,
            ) {
                return false;
            }
            // (first row, row count)
            mark_dirty_rows(y, h);
            true
        })
    }
    #[cfg(not(all(target_os = "none", feature = "rga-2d")))]
    {
        let _ = (src_pa, src_stride, src_w, src_h, x, y, w, h);
        false
    }
}

/// Restore a rectangular region from `buf` into the software pixel buffer
/// (and/or handoff framebuffer). Does NOT flush; caller should use
/// `end_frame()` or `flush_rects()`.
pub fn restore_rect(x: usize, y: usize, w: usize, h: usize, buf: &[u32]) {
    if w == 0 || h == 0 {
        return;
    }
    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        let cw = core::cmp::min(w, mode_w.saturating_sub(x));
        let ch = core::cmp::min(h, mode_h.saturating_sub(y));
        if cw == 0 || ch == 0 || buf.len() < cw * ch {
            return;
        }

        // ALWAYS the shadow pixel buffer (see save_rect) — writing the
        // handoff FB directly left the composed pixels() untouched, so the
        // old cursor image was never actually erased from what the panel
        // shows under direct scanout.
        // Large restores (the full-screen desktop background cache) fan out
        // across the worker cores; small ones (cursor/menu backs) stay serial.
        if !parallel_copy_rect_rows(
            buf.as_ptr(),
            cw,
            state.pixels_mut().as_mut_ptr(),
            mode_w,
            x,
            y,
            cw,
            ch,
        ) {
            for row in 0..ch {
                let dst_start = (y + row) * mode_w + x;
                let src_start = row * cw;
                state.pixels_mut()[dst_start..dst_start + cw]
                    .copy_from_slice(&buf[src_start..src_start + cw]);
            }
        }
        // Rows `y .. y+ch` (2026-12-18: this passed `y + ch` as the height, so
        // taking a pointer off a 4K screen marked up to half of it dirty and
        // the next present copied all of that).
        mark_dirty_rows(y, ch);
    });
}

/// Flush only the rows covering small dirty rectangles. Much faster than
/// full-screen flushes for cursor-only updates.
pub fn flush_rects(rects: &[(usize, usize, usize, usize)]) {
    DISPLAYS.with_display_mut(active(), |state| {
        let di = state.display_idx.min(MAX_DISPLAYS - 1);
        if state.secondary_out {
            state.last_flush_ok = secondary_present(state);
            return;
        }
        // See `flush_outputs`: a held present leaves the rows dirty.
        if gui_present_held() {
            mark_dirty_rows(0, state.mode_height);
            return;
        }
        overlay_layer_drop_stale();

        // ── Zero-copy direct scanout: VOP2 scans state.pixels() itself ──────
        // The draw already landed in the scanned buffer; just clean the
        // D-cache for the touched rows (VOP2's DMA does not snoop the CPU
        // cache — unflushed writes appear only on random eviction: ghost
        // "tails" and a cursor frozen between evictions).
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        if unsafe { DIRECT_SCANOUT[di] } {
            let row_bytes = state.mode_width * core::mem::size_of::<u32>();
            let base = state.pixels_phys();
            for &(_, ry, _, rh) in rects {
                let y0 = core::cmp::min(ry, state.mode_height);
                let y1 = core::cmp::min(ry.saturating_add(rh), state.mode_height);
                if y1 > y0 {
                    crate::arch::aarch64::clean_data_cache_range(
                        base + y0 * row_bytes,
                        base + y1 * row_bytes,
                    );
                }
            }
            return;
        }

        // ── Page-flip chain: a rect present is a normal present whose dirty
        // set is the rect rows. Fold the rects into BOTH buffer bands (each
        // buffer must receive every change before its next flip on screen)
        // and let flip_present do the copy-into-back + boundary flip. This is
        // what keeps end_frame_rects partial presents tear-free too.
        #[cfg(any(
            feature = "display-native-rk3588",
            feature = "display-native-rk3588s",
            feature = "board-orangepi-ai-station"
        ))]
        {
            if state.flip.chain.is_active() {
                for &(rx, ry, rw, rh) in rects {
                    if rx < state.mode_width && rw > 0 && rh > 0 {
                        mark_dirty_rows(ry, rh);
                    }
                }
                state.last_flush_ok = flip_present(state);
                return;
            }
        }

        // ── Handoff FB still scanned (no direct scanout yet): copy the rect
        // rows pixels() → FB respecting the FB's byte stride, then clean.
        if use_direct_handoff_fb(state) && state.mmio_base.is_none() {
            if let Some(fb) = state.handoff {
                let bpp = handoff_bpp(fb.format);
                let needed = fb.stride.saturating_mul(fb.height);
                if bpp == 4 && needed > 0 && needed <= fb.size {
                    let mode_w = state.mode_width;
                    let mode_h = state.mode_height;
                    for &(rx, ry, rw, rh) in rects {
                        let x0 = core::cmp::min(rx, mode_w);
                        let x1 = core::cmp::min(rx.saturating_add(rw), mode_w);
                        let y0 = core::cmp::min(ry, core::cmp::min(mode_h, fb.height));
                        let y1 = core::cmp::min(
                            ry.saturating_add(rh),
                            core::cmp::min(mode_h, fb.height),
                        );
                        if x1 <= x0 || y1 <= y0 {
                            continue;
                        }
                        for row in y0..y1 {
                            let src = &state.pixels()[row * mode_w + x0..row * mode_w + x1];
                            let dst = fb.base + row * fb.stride + x0 * 4;
                            // Safety: dst = fb.base + row*stride + x0*4 with rects clamped to mode_w/mode_h above; src is the live pixel store.
                            unsafe {
                                core::ptr::copy_nonoverlapping(
                                    src.as_ptr(),
                                    dst as *mut u32,
                                    x1 - x0,
                                );
                            }
                        }
                        crate::arch::aarch64::clean_data_cache_range(
                            fb.base + y0 * fb.stride,
                            fb.base + y1 * fb.stride,
                        );
                    }
                }
            }
            if state.virtio_gpu_active {
                let _ = display_virtio_gpu::flush_scanout(active());
            }
            return;
        }

        if let Some(base) = state.mmio_base {
            let base_ptr = base as *mut u32;
            let mode_w = state.mode_width;
            let mode_h = state.mode_height;
            for &(rx, ry, rw, rh) in rects {
                let x0 = core::cmp::min(rx, mode_w);
                let y0 = core::cmp::min(ry, mode_h);
                let x1 = core::cmp::min(rx + rw, mode_w);
                let y1 = core::cmp::min(ry + rh, mode_h);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                let span = x1 - x0;
                // Hardware path: RGA2 blits big rects (menu popups, sheets)
                // pixels() → FB with its own cache maintenance; small rects
                // (cursor tiles) stay on the cheaper CPU span copy.
                #[cfg(feature = "rga-2d")]
                {
                    let row_bytes = mode_w * core::mem::size_of::<u32>();
                    if y1 - y0 >= 64
                        && span >= 64
                        && crate::drivers::rga_rk3588::blit(
                            state.pixels().as_ptr() as usize + y0 * row_bytes + x0 * 4,
                            row_bytes,
                            span as u32,
                            (y1 - y0) as u32,
                            base + y0 * row_bytes + x0 * 4,
                            row_bytes,
                            0,
                            0,
                            span as u32,
                            (y1 - y0) as u32,
                        )
                    {
                        continue;
                    }
                }
                // Copy each row as a contiguous span; much faster than per-pixel volatile.
                // Safety: all indices are bounded by mode_w/mode_h and the pixels/MMIO arrays.
                for row in y0..y1 {
                    let off = row * mode_w + x0;
                    // Safety: row span bounded by the y0..y1/x0..x1 clamps above; base_ptr is the scanout target.
                    unsafe {
                        core::ptr::copy_nonoverlapping(
                            state.pixels().as_ptr().add(off),
                            base_ptr.add(off),
                            span,
                        );
                    }
                }
                // Flush D-cache for this rect's rows so DMA sees the update.
                let row_bytes = mode_w * core::mem::size_of::<u32>();
                crate::arch::aarch64::flush_data_cache_range(
                    base + y0 * row_bytes,
                    base + y1 * row_bytes,
                );
            }
            return;
        }

        // Virtio-GPU: upload only the dirty rows for each rect.  The GPU
        // driver expands horizontal spans to full rows so the packed backing
        // memory is read correctly, but this still avoids a full-screen DMA
        // transfer on cursor-only updates.
        if state.virtio_gpu_active {
            let scanout_id = active();
            let mode_w = state.mode_width;
            let mode_h = state.mode_height;
            let mut flushed_any = false;
            let mut all_ok = true;
            for &(rx, ry, rw, rh) in rects {
                let x0 = core::cmp::min(rx, mode_w);
                let x1 = core::cmp::min(rx.saturating_add(rw), mode_w);
                let y0 = core::cmp::min(ry, mode_h);
                let y1 = core::cmp::min(ry.saturating_add(rh), mode_h);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                flushed_any = true;
                all_ok &= display_virtio_gpu::flush_rect_scanout(
                    scanout_id,
                    0,
                    y0 as u32,
                    mode_w as u32,
                    (y1 - y0) as u32,
                );
            }
            if flushed_any {
                state.last_flush_ok = all_ok;
                if all_ok {
                    state.frames_flushed = state.frames_flushed.saturating_add(1);
                }
            }
        }
    });
}

pub fn clear(argb: u32) {
    DISPLAYS.with_display_mut(active(), |state| {
        // No handoff fast path: write to the pixel buffer so flush_mmio (called
        // by flush_outputs / end_frame) copies a consistent frame to the physical
        // scanout buffer. A separate fast path that wrote to fb.base would be
        // overwritten by flush_mmio at end_frame with the stale pixel buffer.

        let width = state.mode_width;
        let height = state.mode_height;

        state.pixels_mut()[..width * height].fill(argb);
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(0, height);
        // Respect batch mode: suppress the flush here so that a begin_frame() /
        // clear() / draw widgets / end_frame() sequence results in exactly one
        // GPU transfer at end_frame(), not two (one for the clear and one at the
        // end).  Without this guard the background color was flushed to the
        // display before any widgets were painted, causing a visible "flatten"
        // flash on every hover-triggered redraw.
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

/// Read a single pixel at `(x, y)` from the compositing buffer.
/// Returns 0 (transparent black) if out of bounds.
#[allow(dead_code)]
pub fn get_pixel(x: usize, y: usize) -> u32 {
    DISPLAYS.with_display_ref(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x >= mode_w || y >= mode_h {
            return 0;
        }
        let stride = state.mode_width;
        state.pixels()[y * stride + x]
    })
}

/// Set a single pixel at `(x, y)` to `argb`.
pub fn set_pixel(x: usize, y: usize, argb: u32) {
    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x >= mode_w || y >= mode_h {
            return;
        }

        let stride = state.mode_width;
        state.pixels_mut()[y * stride + x] = argb;
        mark_dirty_rows(y, 1);
    });
}

/// Lend the active display's pixel buffer for a single batched draw: calls `f`
/// with `(pixels, stride, mode_w, mode_h)` inside one `with_display_mut`. Does
/// NOT flush or touch the dirty tracker — the caller marks dirty via
/// `mark_dirty_rect` and the frame is presented by `end_frame`. Leaf lend: `f`
/// must not call back into other `vga::` draw functions.
pub fn with_pixels_mut<R>(f: impl FnOnce(&mut [u32], usize, usize, usize) -> R) -> R {
    DISPLAYS.with_display_mut(active(), |state| {
        let stride = state.mode_width;
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        f(state.pixels_mut(), stride, mode_w, mode_h)
    })
}

/// Mark rows `y .. y+h` dirty for the next present (pub wrapper over the internal
/// dirty-row tracker, for callers that draw via `with_pixels_mut`).
pub fn mark_dirty_rect(y: usize, h: usize) {
    mark_dirty_rows(y, h);
}

/// Which opaque fills `fill_rect` hands to RGA2 (2027-01-01).
///
/// Owner, 5 Plus photo of the `ward-round` example: every input kept the
/// caret of an earlier keystroke under its text, and a corrected first digit
/// showed both digits.  QEMU draws the same window correctly, so the drawing
/// rules are right; what differs on the board is that an NXUI partial redraw
/// clears the node with ONE fill of more than 64x64 pixels - the only
/// `fill_rect` of that size such a window makes (the window background is
/// `clear`, on the CPU) - and then blends the glyphs over what it reads back.
/// A fill that has not reached the buffer when the CPU reads it leaves the
/// old pixels in exactly the cache lines the text touches.  The cause inside
/// the RGA2 path is NOT found (its own comment says a coloured fill was never
/// verified on silicon).
///
/// `Large` (default): RGA2 only from `RGA_FILL_LARGE_PX` up.  Owner, same
/// day: "4k full screen should be fastest as possible" - a screen-size fill
/// stays on the hardware.  Below that the CPU is the cheaper path anyway: an
/// RGA2 fill cleans the cache of the rect's FULL-WIDTH rows twice and
/// programs a job, for a span the CPU writes in well under a millisecond.
/// `All` = every fill from 64x64 up, as before this date (the A/B state);
/// `Off` = CPU only.  RAM-only, `gpu fill large|all|off`.  BOARD-UNVERIFIED
/// in every state; if `Large` still shows old pixels after a big fill, the
/// RGA2 fill itself is at fault and `off` is the way out.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RgaFill {
    Off = 0,
    Large = 1,
    All = 2,
}

/// A fill of at least this many pixels is "large": an eighth of a 4K screen,
/// half of a 1080p one.  A design value, not a measurement.
pub const RGA_FILL_LARGE_PX: usize = 1 << 20;

static RGA_FILL: core::sync::atomic::AtomicU8 =
    core::sync::atomic::AtomicU8::new(RgaFill::Large as u8);

pub fn set_rga_fill(mode: RgaFill) {
    RGA_FILL.store(mode as u8, core::sync::atomic::Ordering::Relaxed);
}

pub fn rga_fill() -> RgaFill {
    match RGA_FILL.load(core::sync::atomic::Ordering::Relaxed) {
        0 => RgaFill::Off,
        2 => RgaFill::All,
        _ => RgaFill::Large,
    }
}

/// Whether a `w` x `h` opaque fill goes to RGA2 under the current setting.
fn rga_fill_wanted(w: usize, h: usize) -> bool {
    match rga_fill() {
        RgaFill::Off => false,
        RgaFill::Large => w.saturating_mul(h) >= RGA_FILL_LARGE_PX,
        RgaFill::All => true,
    }
}

pub fn fill_rect(x_start: usize, y_start: usize, width: usize, height: usize, argb: u32) {
    if width == 0 || height == 0 {
        return;
    }

    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x_start >= mode_w || y_start >= mode_h {
            return;
        }

        let draw_w = core::cmp::min(width, mode_w - x_start);
        let draw_h = core::cmp::min(height, mode_h - y_start);
        if draw_w == 0 || draw_h == 0 {
            return;
        }

        // No handoff fast path: always write to the pixel buffer so every draw
        // function contributes to the same backing store. flush_outputs (called
        // by end_frame or the non-batch path below) blits pixel-buffer →
        // state.mmio_base (= handoff FB physical address) and cleans the D-cache.
        // Try RGA2 solid-fill for large opaque rectangles. RGA2 bypasses the CPU
        // cache and is much faster than a CPU memset at 4K; it only supports
        // opaque XRGB fills, so transparent or small rects stay on the CPU path.
        #[cfg(feature = "rga-2d")]
        let rga_ok = {
            let opaque = (argb >> 24) & 0xFF == 0xFF;
            opaque
                && rga_fill_wanted(draw_w, draw_h)
                && crate::drivers::rga_rk3588::should_offload(draw_w as u32, draw_h as u32)
                && crate::drivers::rga_rk3588::fill_rect(
                    state.pixels_phys(),
                    state.mode_width * core::mem::size_of::<u32>(),
                    x_start as u32,
                    y_start as u32,
                    draw_w as u32,
                    draw_h as u32,
                    argb,
                )
        };
        #[cfg(not(feature = "rga-2d"))]
        let rga_ok = false;

        if !rga_ok {
            let stride = state.mode_width;
            fill_pixels_rect(
                state.pixels_mut(),
                stride,
                mode_w,
                mode_h,
                x_start,
                y_start,
                draw_w,
                draw_h,
                argb,
            );
        }

        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(y_start, draw_h);
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

/// Write whole rows of finished ARGB pixels (rows of `w`, at (`x`, `y`))
/// into the active display's pixel buffer, clipped to the mode like
/// `fill_rect`; a pixel equal to 0 is "not drawn" and leaves what is there.
///
/// 2026-12-13: the textured `view3d` models handed `fill_rect` one call per
/// run of a colour - about 167,000 calls for a 1000x396 colon frame, each
/// with its own display-state borrow.  A frame is one call here.  Rows are
/// marked dirty and flushed exactly as `fill_rect` does, so the present
/// path sees no difference.
pub fn write_rows(x: usize, y: usize, w: usize, pixels: &[u32]) {
    DISPLAYS.with_display_mut(active(), |state| {
        let Some((cols, rows)) = crate::kernel::view3d_shade::clip_rows(
            x,
            y,
            w,
            pixels.len(),
            state.mode_width,
            state.mode_height,
        ) else {
            return;
        };
        let stride = state.mode_width;
        let buf = state.pixels_mut();
        for (r, src) in pixels.chunks_exact(w).take(rows).enumerate() {
            let src = &src[..cols];
            let at = (y + r) * stride + x;
            let Some(dst) = buf.get_mut(at..at + cols) else {
                break;
            };
            if src.contains(&0) {
                for (d, s) in dst.iter_mut().zip(src) {
                    if *s != 0 {
                        *d = *s;
                    }
                }
            } else {
                dst.copy_from_slice(src);
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(y, rows);
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

/// Let `shade` write rows `y .. y + h` of the active display's pixel buffer
/// by other means than the CPU (2026-12-13: the Mali shade step of the
/// textured `view3d` models, `kernel::glaccel::shade_view3d`).
///
/// `shade` gets the buffer's address and the mode size and says whether it
/// wrote.  When it did, the rows are counted, marked dirty and flushed
/// exactly as `write_rows` does; when it did not, nothing changes and the
/// caller draws the rows itself.  `shade` runs inside the display-state
/// borrow: it must not call back into this module.
pub fn shade_rows(y: usize, h: usize, shade: impl FnOnce(usize, usize, usize) -> bool) -> bool {
    DISPLAYS.with_display_mut(active(), |state| {
        if h == 0 || y.checked_add(h).is_none_or(|end| end > state.mode_height) {
            return false;
        }
        let (mode_w, mode_h) = (state.mode_width, state.mode_height);
        let buf = state.pixels_mut();
        if buf.len() < mode_w.saturating_mul(mode_h) {
            return false;
        }
        if !shade(buf.as_ptr() as usize, mode_w, mode_h) {
            return false;
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(y, h);
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
        true
    })
}

// ---------------------------------------------------------------------------
// Fast-path internal helpers — write directly into PerDisplayState pixels.
// Callers are already inside with_display_mut; avoiding re-entry eliminates
// one closure call + bounds check per row/span (critical in hot loops).
// ---------------------------------------------------------------------------

/// Fill a rectangle directly into a software pixel buffer.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn fill_pixels_rect(
    pixels: &mut [u32],
    stride: usize,
    mode_w: usize,
    mode_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    argb: u32,
) {
    if x >= mode_w || y >= mode_h {
        return;
    }
    let dw = w.min(mode_w - x);
    let dh = h.min(mode_h - y);
    if parallel_fill_rows(pixels.as_mut_ptr(), stride, x, y, dw, dh, argb) {
        return;
    }
    for row in 0..dh {
        let base = (y + row) * stride + x;
        pixels[base..base + dw].fill(argb);
    }
}

/// SMP fan-out for large solid fills: each work item fills one row span.
/// Returns false when the caller must fill sequentially (pool absent/busy or
/// the rect is below the parallel floor). Rows are disjoint across items.
struct RowFillCtx {
    dst: usize, // *mut u32 as usize (Sync: raw address only)
    stride: usize,
    x: usize,
    y: usize,
    dw: usize,
    argb: u32,
}

fn parallel_fill_rows(
    dst: *mut u32,
    stride: usize,
    x: usize,
    y: usize,
    dw: usize,
    dh: usize,
    argb: u32,
) -> bool {
    fn fill_one_row(ctx: &RowFillCtx, i: usize) {
        let base = (ctx.y + i) * ctx.stride + ctx.x;
        // Safety: caller validated x+dw <= mode_w and y+dh <= mode_h against
        // the pixel buffer before dispatch; rows are disjoint across items.
        unsafe {
            core::slice::from_raw_parts_mut((ctx.dst as *mut u32).add(base), ctx.dw).fill(ctx.argb);
        }
    }

    // Only worth dispatching for genuinely large areas (full-scene clears,
    // window bodies at 1080p+); small chips/buttons stay on the primary core.
    const MIN_PARALLEL_ROWS: usize = 128;
    const ROWS_PER_TILE: usize = 64;
    if dh < MIN_PARALLEL_ROWS || dw < 256 {
        return false;
    }
    let ctx = RowFillCtx {
        dst: dst as usize,
        stride,
        x,
        y,
        dw,
        argb,
    };
    crate::kernel::llm_workers::parallel_for_each(
        dh,
        ROWS_PER_TILE,
        MIN_PARALLEL_ROWS,
        &ctx,
        fill_one_row,
    )
    .is_ok()
}

/// Fill a single horizontal span directly into the pixel buffer.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn fill_pixels_span(
    pixels: &mut [u32],
    stride: usize,
    mode_w: usize,
    mode_h: usize,
    x: usize,
    y: usize,
    w: usize,
    argb: u32,
) {
    if y >= mode_h || x >= mode_w || w == 0 {
        return;
    }
    let dw = w.min(mode_w - x);
    let base = y * stride + x;
    pixels[base..base + dw].fill(argb);
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn blend_over(dst: u32, src: u32, alpha: u32) -> u32 {
    if alpha == 0 {
        return dst;
    }
    if alpha >= 255 {
        return 0xFF_00_00_00 | (src & 0x00FF_FFFF);
    }

    let inv = 255 - alpha;
    let sr = (src >> 16) & 0xFF;
    let sg = (src >> 8) & 0xFF;
    let sb = src & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let r = (sr * alpha + dr * inv + 127) / 255;
    let g = (sg * alpha + dg * inv + 127) / 255;
    let b = (sb * alpha + db * inv + 127) / 255;

    0xFF_00_00_00 | (r << 16) | (g << 8) | b
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn blend_pixel_coverage(
    pixels: &mut [u32],
    stride: usize,
    mode_w: usize,
    mode_h: usize,
    x: usize,
    y: usize,
    argb: u32,
    coverage: u8,
) {
    if coverage == 0 || x >= mode_w || y >= mode_h {
        return;
    }

    let src_alpha = (argb >> 24) & 0xFF;
    if src_alpha == 0 {
        return;
    }

    let eff_alpha = (src_alpha * u32::from(coverage) + 127) / 255;
    if eff_alpha == 0 {
        return;
    }

    let idx = y * stride + x;
    let src_rgb = 0xFF_00_00_00 | (argb & 0x00FF_FFFF);
    if eff_alpha >= 255 {
        pixels[idx] = src_rgb;
    } else {
        pixels[idx] = blend_over(pixels[idx], src_rgb, eff_alpha);
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn fill_pixels_rect_argb(
    pixels: &mut [u32],
    stride: usize,
    mode_w: usize,
    mode_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    argb: u32,
) {
    if x >= mode_w || y >= mode_h {
        return;
    }

    let dw = w.min(mode_w - x);
    let dh = h.min(mode_h - y);
    if dw == 0 || dh == 0 {
        return;
    }

    let src_alpha = (argb >> 24) & 0xFF;
    if src_alpha == 0 {
        return;
    }
    if src_alpha >= 255 {
        fill_pixels_rect(pixels, stride, mode_w, mode_h, x, y, dw, dh, argb);
        return;
    }

    let src_rgb = 0xFF_00_00_00 | (argb & 0x00FF_FFFF);
    if parallel_blend_rows(
        pixels.as_mut_ptr(),
        stride,
        x,
        y,
        dw,
        dh,
        src_rgb,
        src_alpha,
    ) {
        return;
    }
    for row in 0..dh {
        let base = (y + row) * stride + x;
        let dst = &mut pixels[base..base + dw];
        for pixel in dst.iter_mut() {
            *pixel = blend_over(*pixel, src_rgb, src_alpha);
        }
    }
}

/// SMP fan-out for large translucent fills (window shadows, glass overlays):
/// each work item alpha-blends one row span. The per-pixel `blend_over` makes
/// this the most CPU-expensive fill, so the parallel floor is lower than for
/// solid fills. Returns false when the caller must blend sequentially.
struct BlendFillCtx {
    dst: usize, // *mut u32 as usize (Sync: raw address only)
    stride: usize,
    x: usize,
    y: usize,
    dw: usize,
    src_rgb: u32,
    alpha: u32,
}

#[allow(clippy::too_many_arguments)]
fn parallel_blend_rows(
    dst: *mut u32,
    stride: usize,
    x: usize,
    y: usize,
    dw: usize,
    dh: usize,
    src_rgb: u32,
    alpha: u32,
) -> bool {
    fn blend_one_row(ctx: &BlendFillCtx, i: usize) {
        let base = (ctx.y + i) * ctx.stride + ctx.x;
        // Safety: bounds validated by fill_pixels_rect_argb before dispatch;
        // rows are disjoint across work items.
        let row =
            unsafe { core::slice::from_raw_parts_mut((ctx.dst as *mut u32).add(base), ctx.dw) };
        for pixel in row.iter_mut() {
            *pixel = blend_over(*pixel, ctx.src_rgb, ctx.alpha);
        }
    }

    const MIN_PARALLEL_ROWS: usize = 64;
    const ROWS_PER_TILE: usize = 32;
    if dh < MIN_PARALLEL_ROWS || dw < 128 {
        return false;
    }
    let ctx = BlendFillCtx {
        dst: dst as usize,
        stride,
        x,
        y,
        dw,
        src_rgb,
        alpha,
    };
    crate::kernel::llm_workers::parallel_for_each(
        dh,
        ROWS_PER_TILE,
        MIN_PARALLEL_ROWS,
        &ctx,
        blend_one_row,
    )
    .is_ok()
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: pixel-span fill/blend helper on the compositor hot path.
#[allow(clippy::inline_always)]
#[inline(always)]
fn fill_rounded_rect_pixels(
    pixels: &mut [u32],
    stride: usize,
    mode_w: usize,
    mode_h: usize,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    argb: u32,
) {
    if w == 0 || h == 0 {
        return;
    }

    let r = radius.min(w / 2).min(h / 2);
    if r == 0 {
        fill_pixels_rect_argb(pixels, stride, mode_w, mode_h, x, y, w, h, argb);
        return;
    }

    let mid_h = h.saturating_sub(r * 2);
    let mid_w = w.saturating_sub(r * 2);

    if mid_h > 0 {
        fill_pixels_rect_argb(pixels, stride, mode_w, mode_h, x, y + r, w, mid_h, argb);
    }
    if mid_w > 0 {
        fill_pixels_rect_argb(pixels, stride, mode_w, mode_h, x + r, y, mid_w, r, argb);
        fill_pixels_rect_argb(
            pixels,
            stride,
            mode_w,
            mode_h,
            x + r,
            y + h - r,
            mid_w,
            r,
            argb,
        );
    }

    let samples = [64i64, 192i64];
    let r_fp = (r as i64) * 256;
    let r_sq = r_fp * r_fp;

    for py in 0..r {
        for px in 0..r {
            let mut tl_hits = 0u8;
            let mut tr_hits = 0u8;
            let mut bl_hits = 0u8;
            let mut br_hits = 0u8;

            for sy in samples {
                for sx in samples {
                    let lx = (px as i64) * 256 + sx;
                    let ly = (py as i64) * 256 + sy;

                    let tl_dx = r_fp - lx;
                    let tl_dy = r_fp - ly;
                    if tl_dx * tl_dx + tl_dy * tl_dy <= r_sq {
                        tl_hits += 1;
                    }

                    let tr_dx = lx;
                    let tr_dy = r_fp - ly;
                    if tr_dx * tr_dx + tr_dy * tr_dy <= r_sq {
                        tr_hits += 1;
                    }

                    let bl_dx = r_fp - lx;
                    let bl_dy = ly;
                    if bl_dx * bl_dx + bl_dy * bl_dy <= r_sq {
                        bl_hits += 1;
                    }

                    let br_dx = lx;
                    let br_dy = ly;
                    if br_dx * br_dx + br_dy * br_dy <= r_sq {
                        br_hits += 1;
                    }
                }
            }

            let coverage = |hits: u8| -> u8 {
                match hits {
                    0 => 0,
                    1 => 64,
                    2 => 128,
                    3 => 191,
                    _ => 255,
                }
            };

            let tl_cov = coverage(tl_hits);
            if tl_cov != 0 {
                blend_pixel_coverage(pixels, stride, mode_w, mode_h, x + px, y + py, argb, tl_cov);
            }

            let tr_cov = coverage(tr_hits);
            if tr_cov != 0 {
                blend_pixel_coverage(
                    pixels,
                    stride,
                    mode_w,
                    mode_h,
                    x + w - r + px,
                    y + py,
                    argb,
                    tr_cov,
                );
            }

            let bl_cov = coverage(bl_hits);
            if bl_cov != 0 {
                blend_pixel_coverage(
                    pixels,
                    stride,
                    mode_w,
                    mode_h,
                    x + px,
                    y + h - r + py,
                    argb,
                    bl_cov,
                );
            }

            let br_cov = coverage(br_hits);
            if br_cov != 0 {
                blend_pixel_coverage(
                    pixels,
                    stride,
                    mode_w,
                    mode_h,
                    x + w - r + px,
                    y + h - r + py,
                    argb,
                    br_cov,
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Modern drawing primitives
// ---------------------------------------------------------------------------

/// Draw a filled rounded rectangle.  `radius` is clamped so the arcs fit.
/// Optimized: single `with_display_mut` call — no per-span re-entry overhead.
pub fn fill_rounded_rect(x: usize, y: usize, w: usize, h: usize, radius: usize, argb: u32) {
    if w == 0 || h == 0 {
        return;
    }

    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x >= mode_w || y >= mode_h {
            return;
        }

        let stride = mode_w;
        let pixels = state.pixels_mut();

        fill_rounded_rect_pixels(pixels, stride, mode_w, mode_h, x, y, w, h, radius, argb);

        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(y, h.min(mode_h - y));
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

/// Draw a soft drop shadow behind a rectangle.
/// Optimized: single `with_display_mut` across all layers.
pub fn draw_shadow(x: usize, y: usize, w: usize, h: usize, offset: usize, layers: usize) {
    if layers == 0 || w == 0 || h == 0 {
        return;
    }
    // Global cost cap: each layer alpha-blends ~the whole (w×h) area, so
    // layers × area is the cost. On large widgets (panels, tab panes, page
    // backdrops) many layers cost hundreds of ms for a shadow that reads the
    // same as 2 layers. Cap by area: big widgets get 1-2 layers, small ones
    // keep the requested softness.
    // Each layer alpha-blends ~the whole (w×h) area, so cost = layers × area.
    // On the board a tall card's shadow (~1.2M px) at 2 layers cost ~90 ms per
    // card and dominated every full redraw (board TABVIEW_DRAW: ~100 ms/dirty
    // card). Large widgets read the same with a single soft layer, so cap
    // aggressively by area; small widgets keep the requested softness.
    let area = w.saturating_mul(h);
    let cap = if area > 600_000 {
        1
    } else if area > 150_000 {
        2
    } else {
        layers
    };
    let layers = layers.min(cap);
    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        let stride = mode_w;
        let pixels = state.pixels_mut();

        let shadow_x = x.saturating_add(offset);
        let shadow_y = y.saturating_add(offset);
        for layer in 0..layers {
            let spread = layers - layer;
            let alpha = 8u32 + ((layer as u32 + 1) * 28 / layers as u32);
            let sx = shadow_x.saturating_sub(spread);
            let sy = shadow_y.saturating_sub(spread);
            let sw = w.saturating_add(spread * 2);
            let sh = h.saturating_add(spread * 2);
            let _radius = (offset.saturating_add(spread).saturating_add(4))
                .min(sw / 2)
                .min(sh / 2);
            let shadow = (alpha.min(72) << 24) & 0xFF_00_00_00;
            // Ring-only fill: the opaque widget body (x,y,w,h) is drawn on top
            // of this shadow, so filling the shadow's interior is pure waste —
            // it dominated full-redraw cost on large cards (~90 ms/card). Fill
            // only the four bands of the shadow rect that fall OUTSIDE the
            // body. Cost drops from O(area) to O(perimeter × spread). The
            // shadow's rounded corners become soft square bands — imperceptible
            // behind the card's own rounded corners for a subtle drop shadow.
            let sx1 = (sx + sw).min(mode_w);
            let sy1 = (sy + sh).min(mode_h);
            let (ox0, oy0, ox1, oy1) = (x, y, x + w, y + h);
            // Top band: shadow rows above the body.
            let t1 = oy0.min(sy1);
            if t1 > sy {
                fill_pixels_rect_argb(
                    pixels,
                    stride,
                    mode_w,
                    mode_h,
                    sx,
                    sy,
                    sx1 - sx,
                    t1 - sy,
                    shadow,
                );
            }
            // Bottom band: shadow rows below the body.
            let b0 = oy1.max(sy);
            if sy1 > b0 {
                fill_pixels_rect_argb(
                    pixels,
                    stride,
                    mode_w,
                    mode_h,
                    sx,
                    b0,
                    sx1 - sx,
                    sy1 - b0,
                    shadow,
                );
            }
            // Left/right bands: only the rows alongside the body.
            let my0 = oy0.max(sy);
            let my1 = oy1.min(sy1);
            if my1 > my0 {
                let l1 = ox0.min(sx1);
                if l1 > sx {
                    fill_pixels_rect_argb(
                        pixels,
                        stride,
                        mode_w,
                        mode_h,
                        sx,
                        my0,
                        l1 - sx,
                        my1 - my0,
                        shadow,
                    );
                }
                let r0 = ox1.max(sx);
                if sx1 > r0 {
                    fill_pixels_rect_argb(
                        pixels,
                        stride,
                        mode_w,
                        mode_h,
                        r0,
                        my0,
                        sx1 - r0,
                        my1 - my0,
                        shadow,
                    );
                }
            }
        }

        state.frames_rendered = state.frames_rendered.saturating_add(1);
        let dirty_y = shadow_y.saturating_sub(layers);
        if dirty_y < mode_h {
            let dirty_h = h
                .saturating_add(offset)
                .saturating_add(layers * 2)
                .min(mode_h - dirty_y);
            mark_dirty_rows(dirty_y, dirty_h);
        }
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

/// Draw a horizontal line.
pub fn draw_hline(x: usize, y: usize, len: usize, argb: u32) {
    if len > 0 {
        fill_rect(x, y, len, 1, argb);
    }
}

/// Draw a vertical line.
pub fn draw_vline(x: usize, y: usize, len: usize, argb: u32) {
    if len > 0 {
        fill_rect(x, y, 1, len, argb);
    }
}

/// Linear gradient fill (top to bottom).
/// Optimized: single `with_display_mut` + incremental per-row accumulation —
/// eliminates 3 integer divisions per row (was O(h×3) `idiv` at 4K).
/// SMP fan-out for large vertical gradients (see `parallel_fill_rows`); the
/// per-row color is recomputed from the row index so bands are independent.
struct GradientFillCtx {
    dst: usize,
    stride: usize,
    x: usize,
    y: usize,
    dw: usize,
    top: (i32, i32, i32),
    delta: (i32, i32, i32),
}

#[allow(clippy::too_many_arguments)]
fn parallel_fill_gradient_rows(
    dst: *mut u32,
    stride: usize,
    x: usize,
    y: usize,
    dw: usize,
    dh: usize,
    top: (i32, i32, i32),
    delta: (i32, i32, i32),
) -> bool {
    fn fill_one_row(ctx: &GradientFillCtx, i: usize) {
        let r = ((ctx.top.0 * 256 + ctx.delta.0 * i as i32) / 256).clamp(0, 255);
        let g = ((ctx.top.1 * 256 + ctx.delta.1 * i as i32) / 256).clamp(0, 255);
        let b = ((ctx.top.2 * 256 + ctx.delta.2 * i as i32) / 256).clamp(0, 255);
        let col = 0xFF_00_00_00 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
        let base = (ctx.y + i) * ctx.stride + ctx.x;
        // Safety: bounds validated by fill_gradient_v before dispatch; rows
        // are disjoint across work items.
        unsafe {
            core::slice::from_raw_parts_mut((ctx.dst as *mut u32).add(base), ctx.dw).fill(col);
        }
    }

    const MIN_PARALLEL_ROWS: usize = 128;
    const ROWS_PER_TILE: usize = 64;
    if dh < MIN_PARALLEL_ROWS || dw < 256 {
        return false;
    }
    let ctx = GradientFillCtx {
        dst: dst as usize,
        stride,
        x,
        y,
        dw,
        top,
        delta,
    };
    crate::kernel::llm_workers::parallel_for_each(
        dh,
        ROWS_PER_TILE,
        MIN_PARALLEL_ROWS,
        &ctx,
        fill_one_row,
    )
    .is_ok()
}

pub fn fill_gradient_v(x: usize, y: usize, w: usize, h: usize, top_argb: u32, bot_argb: u32) {
    if w == 0 || h == 0 {
        return;
    }
    if top_argb == bot_argb {
        fill_rect(x, y, w, h, top_argb);
        return;
    }

    let tr = ((top_argb >> 16) & 0xFF) as i32;
    let tg = ((top_argb >> 8) & 0xFF) as i32;
    let tb = (top_argb & 0xFF) as i32;
    let br = ((bot_argb >> 16) & 0xFF) as i32;
    let bg = ((bot_argb >> 8) & 0xFF) as i32;
    let bb = (bot_argb & 0xFF) as i32;

    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x >= mode_w || y >= mode_h {
            return;
        }
        let stride = mode_w;
        let dw = w.min(mode_w - x);
        let dh = h.min(mode_h - y);
        let steps = (dh as i32 - 1).max(1);

        // Fixed-point accumulators (×256) to avoid division in the loop.
        let dr = ((br - tr) * 256) / steps;
        let dg = ((bg - tg) * 256) / steps;
        let db = ((bb - tb) * 256) / steps;

        // Row color is a pure function of the row index, so large gradients
        // fan out across the worker cores exactly like solid fills.
        if !parallel_fill_gradient_rows(
            state.pixels_mut().as_mut_ptr(),
            stride,
            x,
            y,
            dw,
            dh,
            (tr, tg, tb),
            (dr, dg, db),
        ) {
            let mut r_acc = tr * 256;
            let mut g_acc = tg * 256;
            let mut b_acc = tb * 256;
            for row in 0..dh {
                let col = 0xFF_00_00_00
                    | (((r_acc / 256) as u32) << 16)
                    | (((g_acc / 256) as u32) << 8)
                    | ((b_acc / 256) as u32);
                let base = (y + row) * stride + x;
                state.pixels_mut()[base..base + dw].fill(col);
                r_acc += dr;
                g_acc += dg;
                b_acc += db;
            }
        }

        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(y, dh);
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

pub fn draw_test_pattern() {
    note_gui_plane_write();
    DISPLAYS.with_display_mut(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            draw_pattern_handoff(fb, state.mode_width, state.mode_height);
            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            state.frames_flushed = state.frames_flushed.saturating_add(1);
            return;
        }

        let width = state.mode_width;
        let height = state.mode_height;

        // Guard against divide-by-zero when mode is 1×N or N×1.
        if width <= 1 || height <= 1 {
            return;
        }

        for y in 0..height {
            for x in 0..width {
                let r = ((x * 255) / (width - 1)) as u32;
                let g = ((y * 255) / (height - 1)) as u32;
                let b = (((x + y) * 255) / (width + height - 2)) as u32;
                state.pixels_mut()[y * width + x] = 0xFF00_0000 | (r << 16) | (g << 8) | b;
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(0, height);
        state.last_flush_ok = flush_outputs(active(), state);
        if state.last_flush_ok {
            state.frames_flushed = state.frames_flushed.saturating_add(1);
        }
    });
}

/// Play the `NexusAI` OS boot logo animation (8 frames).
/// Unlike `draw_boot_screen(100)` this ignores the `boot_logo_animated` guard
/// and can be called at any time (e.g. as a transition screen on GUI exit).
///
/// Always renders through the software (pixel-buffer) path — even on direct
/// handoff displays.  Rationale: after the backing-store unification, every GUI
/// draw goes pixel-buffer → `flush_outputs` (blit to `mmio_base` = handoff
/// `fb.base` + DC clean), which is the path proven to render on the Orange Pi 5B.
/// The old `animate_boot_logo_handoff` wrote *directly* to `fb.base`, bypassing
/// the pixel buffer; that left the buffer holding the stale GUI frame, so the
/// next `flush_outputs` could re-blit it over the logo (and the direct write was
/// the unproven path on real hardware).  Going through the software path keeps
/// the pixel buffer == scanout consistent and does a clean full-frame repaint,
/// so the exit logo is stable and leaves no residual.
pub fn play_boot_logo_animation() {
    DISPLAYS.with_display_mut(active(), |state| {
        animate_boot_logo_software(state);
    });
}

/// The start logo screen as one still frame: the last frame of
/// `animate_boot_logo_software`, through the same pixel-buffer path, without
/// the 8-frame fade.  For agent panels that close back to the logo (Refine
/// picker, forms, "GUI ready" chooser): they used to paint their own
/// "`NexusAI` OS" text splash, which was not the start logo screen the rest of
/// the OS returns to (operator, board 2026-11-04).
pub fn show_boot_logo_still() {
    note_gui_plane_write();
    const FRAMES: usize = 8;
    DISPLAYS.with_display_mut(active(), |state| {
        if state.mode_width <= 1 || state.mode_height <= 1 {
            return;
        }
        draw_boot_background_software(state);
        draw_boot_logo_software(state, 0, FRAMES - 1, FRAMES);
        mark_dirty_rows(0, state.mode_height);
        state.last_flush_ok = flush_outputs(active(), state);
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        if state.last_flush_ok {
            state.frames_flushed = state.frames_flushed.saturating_add(1);
        }
    });
}

/// Monotonic tick (CNTPCT) of the last completed GUI-exit logo restore.
/// `u64::MAX` = never restored yet.
static LAST_GUI_EXIT_LOGO_TICKS: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(u64::MAX);

/// Invalidate the GUI-exit logo-restore recency guard: call whenever a GUI
/// frame is presented.  The 2 s dedupe window in
/// `restore_logo_screen_after_gui_exit` exists to collapse STACKED restores of
/// the same exit — but a present proves the screen shows GUI content again
/// (exit → re-enter GUI → exit within 2 s), so the previous restore timestamp
/// must no longer suppress the next restore (2026-10-27: without this, a
/// quick GUI re-entry left the last GUI frame frozen on screen).
pub fn note_gui_frame_presented() {
    LAST_GUI_EXIT_LOGO_TICKS.store(u64::MAX, Ordering::Release);
}

/// Restore the `NexusAI` logo screen after a GUI exits — the single entry point
/// every GUI-exit path (CLI `gui` subcommands, agent GUI sessions, camera
/// stream teardown, and the `MicroPython` exec epilogue for `gui.App` scripts)
/// funnels through.
///
/// Deduplicated: several exit paths stack (e.g. `gui widgets` restores in the
/// Python exec epilogue AND in the CLI wrapper right after), and playing the
/// 8-frame full-screen animation twice back-to-back costs ~2× the 4K repaint
/// time for zero visual difference.  A restore that completed within the last
/// ~2 s is therefore treated as still on screen and the replay is skipped.
pub fn restore_logo_screen_after_gui_exit() {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let now = crate::arch::aarch64::counter_value();
    let last = LAST_GUI_EXIT_LOGO_TICKS.load(Ordering::Acquire);
    if last != u64::MAX && now.saturating_sub(last) < freq.saturating_mul(2) {
        return;
    }
    play_boot_logo_animation();
    LAST_GUI_EXIT_LOGO_TICKS.store(crate::arch::aarch64::counter_value(), Ordering::Release);
}

pub fn draw_boot_screen(progress_percent: u8) {
    DISPLAYS.with_display_mut(active(), |state| {
        // Skip entirely when no display backend is wired AND no
        // handoff framebuffer is available.  Under `qemu-hvf` we
        // intentionally omit virtio-gpu (PCI ECAM probes trap HVF),
        // so every boot_module_step() call would otherwise emit a
        // "draw_boot_screen flush FAILED" line and the operator
        // sees ~15 lines of noise that obscure real boot progress.
        // No display = no splash work to do; just return cleanly.
        let has_display =
            state.handoff.is_some() || state.virtio_gpu_active || state.mmio_base.is_some();
        if !has_display {
            state.boot_progress = core::cmp::min(progress_percent, 100);
            return;
        }

        let progress = core::cmp::min(progress_percent, 100);

        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            if progress == 100 {
                if !state.boot_logo_animated {
                    animate_boot_logo_handoff(fb, state.mode_width, state.mode_height);
                    state.boot_logo_animated = true;
                }
            } else if !state.boot_splash_drawn {
                draw_boot_panel_handoff(fb, state.mode_width, state.mode_height, progress);
                state.boot_splash_drawn = true;
            } else if progress != state.boot_progress {
                animate_boot_progress_handoff(
                    fb,
                    state.mode_width,
                    state.mode_height,
                    state.boot_progress,
                    progress,
                );
            }
            state.boot_progress = progress;
            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            state.frames_flushed = state.frames_flushed.saturating_add(1);
            return;
        }

        let _ = state.mode_width;
        let height = state.mode_height;

        if !state.boot_splash_drawn {
            draw_boot_background_software(state);
            state.boot_splash_drawn = true;
        }

        if progress == 100 {
            if !state.boot_logo_animated {
                animate_boot_logo_software(state);
                state.boot_logo_animated = true;
            }
        } else {
            draw_boot_progress_software(state, progress);
        }
        state.boot_progress = progress;
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(0, height);
        state.last_flush_ok = flush_outputs(active(), state);
        if state.last_flush_ok {
            state.frames_flushed = state.frames_flushed.saturating_add(1);
        } else {
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write_line(&alloc::format!(
                "nexusai: draw_boot_screen flush FAILED (virtio_gpu_active={} mmio={:?})",
                state.virtio_gpu_active,
                state.mmio_base.is_some()
            ));
        }
    });
}

fn draw_boot_progress_software(state: &mut PerDisplayState, progress: u8) {
    note_gui_plane_write();
    let width = state.mode_width;
    let height = state.mode_height;

    let bar_width = (width * 3) / 5;
    let bar_height = 10usize;
    let bar_x = (width - bar_width) / 2;
    let bar_y = (height * 3) / 4;
    let filled = (bar_width * progress as usize) / 100;

    for y in 0..bar_height {
        for x in 0..bar_width {
            let border = y == 0 || y == bar_height - 1 || x == 0 || x == bar_width - 1;
            let inside_fill =
                x > 0 && x < bar_width - 1 && y > 0 && y < bar_height - 1 && x <= filled;

            let argb = if border {
                0xFFFF_A500
            } else if inside_fill {
                0xFFFF_8C00
            } else {
                0xFF00_0000
            };

            let px = bar_x + x;
            let py = bar_y + y;
            state.pixels_mut()[py * width + px] = argb;
        }
    }
}

fn draw_boot_background_software(state: &mut PerDisplayState) {
    let width = state.mode_width;
    let height = state.mode_height;

    // Try custom background BMP first
    if let Some(bg) = crate::kernel::bmp::get_boot_background() {
        bg.draw_to_framebuffer(state.pixels_mut(), width, height);
    } else {
        state.pixels_mut()[..width * height].fill(0xFF00_0000);
    }
}

fn draw_boot_background_handoff(fb: HandoffFb, width: usize, height: usize) {
    // Try custom background BMP first
    if let Some(bg) = crate::kernel::bmp::get_boot_background() {
        let bpp = handoff_bpp(fb.format);
        let needed = fb.stride.saturating_mul(fb.height);
        if needed > 0 && needed <= fb.size {
            // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
            let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, needed) };
            // Draw BMP to handoff framebuffer line by line.
            // Minimum safe read range: offsets 0..30 (last read: info_header+14 = byte 28, u16).
            if bg.data.len() < 30 {
                return;
            }
            // Safety: bg.data.len() >= 30 checked above; header field reads stay within the BMP header.
            unsafe {
                // file_header read is present for structural validation only; value unused.
                let _file_header = &*bg.data.as_ptr().cast::<u32>();
                let data_offset = *bg.data.as_ptr().add(10).cast::<u32>() as usize;
                let info_header_ptr = bg.data.as_ptr().add(14);
                let bmp_bpp = *info_header_ptr.add(14).cast::<u16>() as usize;
                let bmp_bytes_per_pixel = bmp_bpp / 8;
                let bmp_row_size = (bg.width as usize * bmp_bytes_per_pixel).div_ceil(4) * 4;
                let pixel_data = &bg.data[data_offset..];
                let bmp_height_i32 = *info_header_ptr.add(8).cast::<i32>();
                let is_bottom_up = bmp_height_i32 > 0;

                for y in 0..height {
                    let bmp_y_src = y % bg.height as usize;
                    let bmp_row = if is_bottom_up {
                        bg.height as usize - 1 - bmp_y_src
                    } else {
                        bmp_y_src
                    };
                    let row_start = y.saturating_mul(fb.stride);
                    for x in 0..width {
                        let bmp_x_src = x % bg.width as usize;
                        let bmp_offset = bmp_row * bmp_row_size + bmp_x_src * bmp_bytes_per_pixel;
                        let (r, g, b) = if bmp_offset + bmp_bytes_per_pixel <= pixel_data.len() {
                            (
                                pixel_data[bmp_offset + 2],
                                pixel_data[bmp_offset + 1],
                                pixel_data[bmp_offset],
                            )
                        } else {
                            (0, 0, 0)
                        };
                        let argb =
                            0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                        let off = row_start.saturating_add(x.saturating_mul(bpp));
                        if off.saturating_add(bpp) <= needed {
                            write_pixel(mem, off, fb.format, argb);
                        }
                    }
                }
            }
            return;
        }
    }

    // Fallback: solid black
    #[cfg(feature = "rga-2d")]
    {
        if handoff_bpp(fb.format) == 4
            && crate::drivers::rga_rk3588::fill_rect(
                fb.base,
                fb.stride, // byte-oriented path: fb.stride is in BYTES
                0,
                0,
                width as u32,
                height as u32,
                0xFF00_0000,
            )
        {
            return;
        }
    }
    let bpp = handoff_bpp(fb.format);
    let needed = fb.stride.saturating_mul(fb.height);
    if needed == 0 || needed > fb.size {
        return;
    }

    // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
    let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, needed) };
    for y in 0..height {
        let row_start = y.saturating_mul(fb.stride);
        for x in 0..width {
            let off = row_start.saturating_add(x.saturating_mul(bpp));
            if off.saturating_add(bpp) > needed {
                return;
            }
            write_pixel(mem, off, fb.format, 0xFF00_0000);
        }
    }
}

fn animate_boot_logo_software(state: &mut PerDisplayState) {
    const FRAMES: usize = 8;
    let timer = crate::drivers::timer::Timer::new();

    for frame in 0..FRAMES {
        draw_boot_background_software(state);
        let y_offset = ((FRAMES - 1 - frame) * 4) as isize;
        draw_boot_logo_software(state, y_offset, frame, FRAMES);
        // 2026-10-27: mark the whole frame dirty before flushing. Under the
        // page-flip chain (default-on since 4c84c821) `flip_present` skips the
        // flip entirely when the dirty band is empty, and this animation draws
        // straight into the compose buffer without going through any
        // dirty-marking primitive — so every restore frame was dropped and the
        // last GUI frame stayed on screen after GUI exit (field-confirmed on
        // the Orange Pi 5B). `draw_boot_screen` already does this for the boot
        // path; the exit/restore path must too.
        mark_dirty_rows(0, state.mode_height);
        state.last_flush_ok = flush_outputs(active(), state);
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        if state.last_flush_ok {
            state.frames_flushed = state.frames_flushed.saturating_add(1);
        }
        timer.delay_ms(24);
    }
}

fn animate_boot_logo_handoff(fb: HandoffFb, width: usize, height: usize) {
    const FRAMES: usize = 16;

    // Smooth logo fade-in. The old version redrew the FULL 4K background on every
    // frame (a ~33 MB fill each time) -> slow, choppy. Instead: paint the background
    // ONCE, then only re-draw the (small, fixed-position) logo each frame with a
    // rising glow. Per-frame work is tiny, so the fade is smooth. Paced by the timer
    // (~60 fps). Logo stays fixed (y_offset=0) so each frame cleanly overdraws the
    // previous one with no need to repaint the background underneath.
    let needed = fb.stride.saturating_mul(fb.height);
    draw_boot_background_handoff(fb, width, height);
    crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + needed);

    let timer = crate::drivers::timer::Timer::new();
    for frame in 0..FRAMES {
        draw_boot_logo_handoff(fb, width, height, 0, frame, FRAMES);
        crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + needed);
        timer.delay_ms(16);
    }
}

fn draw_boot_logo_software(
    state: &mut PerDisplayState,
    y_offset: isize,
    frame: usize,
    total_frames: usize,
) {
    note_gui_plane_write();
    let width = state.mode_width;
    let height = state.mode_height;
    draw_boot_logo_core(
        width,
        height,
        (width.saturating_mul(50) / 100).clamp(200, 480),
        (height.saturating_mul(50) / 100).clamp(200, 480),
        y_offset,
        frame,
        total_frames,
        &mut |x, y, argb| {
            if x < width && y < height {
                state.pixels_mut()[y * width + x] = argb;
            }
        },
    );
}

/// Render a persistent `NexusAI` / `DigiCyst` login screen to the active display's
/// handoff framebuffer. Called once at the end of boot so it stays on the panel
/// (the boot splash is a one-shot animation that then clears). Visual only for
/// now — credential entry stays on the serial console until USB-HID is wired.
pub fn draw_login_screen() {
    note_gui_plane_write();
    DISPLAYS.with_display_mut(active(), |state| {
        const BG: u32 = 0xFF0A_0E1A; // deep navy

        const PANEL: u32 = 0xFF14_1C2E;

        const BORDER: u32 = 0xFF2E_6CA8;

        const FIELD: u32 = 0xFF0E_1422;

        const FIELD_BD: u32 = 0xFF3A_557A;

        const FG: u32 = 0xFFE6_EEF6;

        const MUTED: u32 = 0xFF8A_9AB0;

        let Some(fb) = state.handoff else { return };
        let bpp = handoff_bpp(fb.format);
        let needed = fb.stride.saturating_mul(fb.height);
        if needed == 0 || needed > fb.size {
            return;
        }
        let width = core::cmp::min(state.mode_width, fb.width);
        let height = core::cmp::min(state.mode_height, fb.height);
        if width == 0 || height == 0 {
            return;
        }
        // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
        let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, needed) };
        let mut put = |x: usize, y: usize, argb: u32| {
            if x < width && y < height {
                let off = y
                    .saturating_mul(fb.stride)
                    .saturating_add(x.saturating_mul(bpp));
                if off.saturating_add(bpp) <= needed {
                    write_pixel(mem, off, fb.format, argb);
                }
            }
        };

        // Background.
        for y in 0..height {
            for x in 0..width {
                put(x, y, BG);
            }
        }

        // Centered panel + border.
        let pw = core::cmp::min(width * 60 / 100, 1000);
        let ph = core::cmp::min(height * 55 / 100, 640);
        let px = (width - pw) / 2;
        let py = (height - ph) / 2;
        for y in py..py + ph {
            for x in px..px + pw {
                put(x, y, PANEL);
            }
        }
        for t in 0..4 {
            for x in px..px + pw {
                put(x, py + t, BORDER);
                put(x, py + ph - 1 - t, BORDER);
            }
            for y in py..py + ph {
                put(px + t, y, BORDER);
                put(px + pw - 1 - t, y, BORDER);
            }
        }

        let scale = core::cmp::max(2, width / 960);
        let title_scale = scale + 2;
        let ch = crate::kernel::font::CHAR_H;

        // Title.
        let title = "NEXUSAI";
        let tw = crate::kernel::font::str_width(title, title_scale);
        let tx = px + pw.saturating_sub(tw) / 2;
        let ty = py + ph / 8;
        crate::kernel::font::for_each_text_pixel(tx, ty, title, title_scale, |x, y| put(x, y, FG));

        // Subtitle.
        let sub = "DigiCyst - Secure Sign In";
        let sw = crate::kernel::font::str_width(sub, scale);
        let sx = px + pw.saturating_sub(sw) / 2;
        let sy = ty + ch * title_scale + 12 * scale;
        crate::kernel::font::for_each_text_pixel(sx, sy, sub, scale, |x, y| put(x, y, MUTED));

        // Username / Password fields.
        let field_w = pw * 70 / 100;
        let field_h = ch * scale + 16 * scale;
        let field_x = px + (pw - field_w) / 2;
        let mut fy = sy + ch * scale + 40 * scale;
        for label in ["Username", "Password"] {
            crate::kernel::font::for_each_text_pixel(field_x, fy, label, scale, |x, y| {
                put(x, y, FG);
            });
            let by = fy + ch * scale + 6 * scale;
            for y in by..by + field_h {
                for x in field_x..field_x + field_w {
                    put(x, y, FIELD);
                }
            }
            for x in field_x..field_x + field_w {
                put(x, by, FIELD_BD);
                put(x, by + field_h - 1, FIELD_BD);
            }
            for y in by..by + field_h {
                put(field_x, y, FIELD_BD);
                put(field_x + field_w - 1, y, FIELD_BD);
            }
            fy = by + field_h + 30 * scale;
        }

        // Footer hint.
        let hint = "Enter credentials on the serial console";
        let hw = crate::kernel::font::str_width(hint, scale);
        let hx = px + pw.saturating_sub(hw) / 2;
        let hy = (py + ph).saturating_sub(ch * scale + 24 * scale);
        crate::kernel::font::for_each_text_pixel(hx, hy, hint, scale, |x, y| put(x, y, MUTED));

        // MMU + D-cache are on, so our writes sit in cache while the VOP2 scanout
        // DMA reads DRAM. Flush the framebuffer region to DRAM so the login screen
        // is actually visible and persists (without this it flickers / never shows).
        crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + needed);
    });
}

fn draw_boot_logo_handoff(
    fb: HandoffFb,
    width: usize,
    height: usize,
    y_offset: isize,
    frame: usize,
    total_frames: usize,
) {
    note_gui_plane_write();
    let bpp = handoff_bpp(fb.format);
    let needed = fb.stride.saturating_mul(fb.height);
    if needed == 0 || needed > fb.size {
        return;
    }

    // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
    let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, needed) };
    draw_boot_logo_core(
        width,
        height,
        (width.saturating_mul(36) / 100).clamp(160, 320),
        (height.saturating_mul(36) / 100).clamp(160, 320),
        y_offset,
        frame,
        total_frames,
        &mut |x, y, argb| {
            if x >= width || y >= height {
                return;
            }
            let off = y
                .saturating_mul(fb.stride)
                .saturating_add(x.saturating_mul(bpp));
            if off.saturating_add(bpp) <= needed {
                write_pixel(mem, off, fb.format, argb);
            }
        },
    );
}

fn draw_boot_logo_core(
    width: usize,
    height: usize,
    max_logo_w: usize,
    max_logo_h: usize,
    y_offset: isize,
    frame: usize,
    total_frames: usize,
    put_pixel: &mut impl FnMut(usize, usize, u32),
) {
    note_gui_plane_write();
    let Some((logo_w, logo_h)) =
        crate::kernel::bmp::nexusai_os_logo_scaled_dimensions(max_logo_w, max_logo_h)
    else {
        draw_boot_logo_fallback(width, height, y_offset, frame, total_frames, put_pixel);
        return;
    };

    let logo_x = width.saturating_sub(logo_w) / 2;
    let logo_y = (height.saturating_sub(logo_h) / 2) as isize + y_offset - (height / 12) as isize;
    let center_x = logo_x + logo_w / 2;
    let center_y = logo_y.max(0) as usize + logo_h / 2;
    let logo_radius = (core::cmp::min(logo_w, logo_h) as isize / 2).saturating_sub(1);
    let feather_px = 3isize;
    let clip_outer_sq = logo_radius * logo_radius;
    let clip_inner = logo_radius.saturating_sub(feather_px);
    let clip_inner_sq = clip_inner * clip_inner;
    let ring_radius = core::cmp::max(logo_w, logo_h) / 2 + 10 + frame;
    let ring_inner = ring_radius.saturating_sub(4);
    let ring_outer_sq = (ring_radius * ring_radius) as isize;
    let ring_inner_sq = (ring_inner * ring_inner) as isize;
    let glow = 48 + ((frame * 100) / core::cmp::max(1, total_frames.saturating_sub(1))) as u32;

    let min_x = center_x.saturating_sub(ring_radius + 2);
    let max_x = core::cmp::min(width, center_x + ring_radius + 3);
    let min_y = center_y.saturating_sub(ring_radius + 2);
    let max_y = core::cmp::min(height, center_y + ring_radius + 3);

    for y in min_y..max_y {
        for x in min_x..max_x {
            let dx = x as isize - center_x as isize;
            let dy = y as isize - center_y as isize;
            let dist_sq = dx * dx + dy * dy;
            if dist_sq >= ring_inner_sq && dist_sq <= ring_outer_sq {
                let color = 0xFF00_0000
                    | ((24 + glow / 6) << 16)
                    | ((100 + glow / 5) << 8)
                    | (182 + glow / 4);
                put_pixel(x, y, color);
            }
        }
    }

    let _ = crate::kernel::bmp::for_each_nexusai_os_logo_pixel_scaled(
        logo_w,
        logo_h,
        |lx, ly, argb| {
            let px = logo_x + lx;
            let py = logo_y + ly as isize;
            if px < width && py >= 0 && (py as usize) < height {
                let rel_x = lx as isize - (logo_w as isize / 2);
                let rel_y = ly as isize - (logo_h as isize / 2);
                let rel_sq = rel_x * rel_x + rel_y * rel_y;
                if rel_sq > clip_outer_sq {
                    return;
                }

                if rel_sq > clip_inner_sq && clip_outer_sq > clip_inner_sq {
                    let alpha = ((clip_outer_sq - rel_sq) as u32).saturating_mul(256)
                        / (clip_outer_sq - clip_inner_sq) as u32;
                    let r = (((argb >> 16) & 0xFF) * alpha) >> 8;
                    let g = (((argb >> 8) & 0xFF) * alpha) >> 8;
                    let b = ((argb & 0xFF) * alpha) >> 8;
                    let softened = 0xFF00_0000 | (r << 16) | (g << 8) | b;
                    put_pixel(px, py as usize, softened);
                } else {
                    put_pixel(px, py as usize, argb);
                }
            }
        },
    );

    draw_boot_wordmark(
        width,
        height,
        logo_x,
        logo_y,
        logo_w,
        logo_h,
        frame,
        total_frames,
        put_pixel,
    );
}

fn draw_boot_logo_fallback(
    width: usize,
    height: usize,
    y_offset: isize,
    frame: usize,
    total_frames: usize,
    put_pixel: &mut impl FnMut(usize, usize, u32),
) {
    note_gui_plane_write();
    let size = core::cmp::max(64usize, core::cmp::min(width, height) / 6);
    let radius = (size / 2) as isize;
    let center_x = (width / 2) as isize;
    let center_y = (height / 2) as isize + y_offset - (height / 12) as isize;
    let ring_radius = radius + 10 + frame as isize;
    let ring_inner = ring_radius.saturating_sub(4);
    let glow = 40 + ((frame * 90) / core::cmp::max(1, total_frames.saturating_sub(1))) as u32;

    let min_x = center_x.saturating_sub(ring_radius + 2).max(0) as usize;
    let max_x = core::cmp::min(width, (center_x + ring_radius + 3).max(0) as usize);
    let min_y = center_y.saturating_sub(ring_radius + 2).max(0) as usize;
    let max_y = core::cmp::min(height, (center_y + ring_radius + 3).max(0) as usize);

    let radius_sq = radius * radius;
    let ring_outer_sq = ring_radius * ring_radius;
    let ring_inner_sq = ring_inner * ring_inner;

    for y in min_y..max_y {
        for x in min_x..max_x {
            let dx = x as isize - center_x;
            let dy = y as isize - center_y;
            let dist_sq = dx * dx + dy * dy;

            let color = if dist_sq <= radius_sq {
                let warmth =
                    ((radius_sq - dist_sq) as u32 * 36) / core::cmp::max(1, radius_sq as u32);
                0xFF00_0000
                    | ((255u32) << 16)
                    | ((140 + core::cmp::min(60, warmth / 2)) << 8)
                    | (12 + core::cmp::min(40, warmth / 3))
            } else if dist_sq >= ring_inner_sq && dist_sq <= ring_outer_sq {
                0xFF00_0000 | ((20 + glow / 6) << 16) | ((90 + glow / 5) << 8) | (180 + glow / 3)
            } else {
                continue;
            };

            put_pixel(x, y, color);
        }
    }
}

fn draw_boot_wordmark(
    width: usize,
    height: usize,
    logo_x: usize,
    logo_y: isize,
    logo_w: usize,
    logo_h: usize,
    frame: usize,
    total_frames: usize,
    put_pixel: &mut impl FnMut(usize, usize, u32),
) {
    let primary_label = {
        let wm = crate::kernel::branding::BOOT_WORDMARK;
        if wm.is_empty() {
            crate::kernel::branding::DEVICE_NAME
        } else {
            wm
        }
    };
    let scale = if width >= 2560 {
        4
    } else if width >= 1600 {
        3
    } else {
        2
    };
    let text_w = crate::kernel::font::str_width(primary_label, scale);
    let text_x = logo_x + logo_w.saturating_sub(text_w) / 2;
    let text_y = logo_y + logo_h as isize + (16 * scale) as isize;
    let text_y = text_y.max(0) as usize;
    if text_y >= height {
        return;
    }

    let glow = 170 + ((frame * 80) / core::cmp::max(1, total_frames.saturating_sub(1))) as u32;
    let fg = 0xFF00_0000 | (0xFF << 16) | (glow.min(235) << 8) | 0xD2;
    let shadow = 0xFF00_0000 | (0x10 << 16) | (0x12 << 8) | 0x1C;
    let halo = 0xFF00_0000 | (0x50 << 16) | (0x60 << 8) | 0x7E;

    let offsets: [(isize, isize); 8] = [
        (-1, 0),
        (1, 0),
        (0, -1),
        (0, 1),
        (-1, -1),
        (-1, 1),
        (1, -1),
        (1, 1),
    ];
    for (dx, dy) in offsets {
        let hx = (text_x as isize + dx).max(0) as usize;
        let hy = (text_y as isize + dy).max(0) as usize;
        crate::kernel::font::for_each_text_pixel(hx, hy, primary_label, scale, |x, y| {
            if x < width && y < height {
                put_pixel(x, y, halo);
            }
        });
    }

    crate::kernel::font::for_each_text_pixel(
        text_x + scale,
        text_y + scale,
        primary_label,
        scale,
        |x, y| {
            if x < width && y < height {
                put_pixel(x, y, shadow);
            }
        },
    );
    crate::kernel::font::for_each_text_pixel(text_x, text_y, primary_label, scale, |x, y| {
        if x < width && y < height {
            put_pixel(x, y, fg);
        }
    });

    let secondary_scale = 1;
    let secondary_label_buf = boot_company_signature();
    // Find the actual length (up to first zero byte)
    let secondary_len = secondary_label_buf
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(secondary_label_buf.len());
    let secondary_label = core::str::from_utf8(&secondary_label_buf[..secondary_len]).unwrap_or("");
    let secondary_w = crate::kernel::font::str_width(secondary_label, secondary_scale);
    let secondary_x = logo_x + logo_w.saturating_sub(secondary_w) / 2;
    let secondary_y = text_y + crate::kernel::font::CHAR_H * scale + 6 * scale;
    if secondary_y < height {
        let secondary_fg = 0xFF00_0000 | (0xD6 << 16) | (0xE0 << 8) | 0xE8;
        let secondary_shadow = 0xFF00_0000 | (0x0A << 16) | (0x0C << 8) | 0x12;
        crate::kernel::font::for_each_text_pixel(
            secondary_x + 1,
            secondary_y + 1,
            secondary_label,
            secondary_scale,
            |x, y| {
                if x < width && y < height {
                    put_pixel(x, y, secondary_shadow);
                }
            },
        );
        crate::kernel::font::for_each_text_pixel(
            secondary_x,
            secondary_y,
            secondary_label,
            secondary_scale,
            |x, y| {
                if x < width && y < height {
                    put_pixel(x, y, secondary_fg);
                }
            },
        );
    }
}

fn boot_company_signature() -> [u8; 64] {
    let company = crate::kernel::branding::BOOT_COMPANY.as_bytes();
    let mut label = [0u8; 64];
    let mut pos = 0usize;
    // Copy company name (up to 58 chars to leave room for " " + 4-digit year)
    let max_name = core::cmp::min(company.len(), 58);
    while pos < max_name {
        label[pos] = company[pos];
        pos += 1;
    }
    if pos > 0 {
        label[pos] = b' ';
        pos += 1;
    }
    // Copyright year: wall clock when set, else the build year — never the
    // old fabricated 2026-01-01 (UCF TIME-001).
    let date = crate::kernel::time_civil::iso8601_utc(
        crate::kernel::wallclock::now_unix_secs()
            .unwrap_or(crate::kernel::wallclock::BUILD_FLOOR_UNIX),
    );
    label[pos] = date[0];
    pos += 1;
    label[pos] = date[1];
    pos += 1;
    label[pos] = date[2];
    pos += 1;
    label[pos] = date[3];
    label
}

fn draw_boot_panel_handoff(fb: HandoffFb, width: usize, height: usize, progress: u8) {
    draw_boot_background_handoff(fb, width, height);
    draw_boot_progress_handoff(fb, width, height, progress);
    // Caches are ON and the VOP2 scanout DMA is not coherent, so the freshly
    // drawn splash must be written back to RAM or the scanout reads stale lines
    // (the "scattered" splash). Flush the whole FB once for this initial frame.
    let needed = fb.stride.saturating_mul(fb.height);
    crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + needed);
}

/// Smoothly sweep the boot progress bar from `from` to `to`.
///
/// Two fixes vs. the old single-shot `draw_boot_progress_handoff` call:
///  1. **Coherency**: each frame is followed by a D-cache flush of the bar's
///     scanlines. Caches are ON and the VOP2 scanout DMA has no hardware
///     coherency, so without the flush the scanout sees only whatever cache
///     lines happened to evict — the "scattered" fragments. Only the bar's rows
///     are flushed (a few hundred KB), so it stays cheap.
///  2. **Smoothness**: boot progress arrives in ~10% jumps (one per module);
///     stepping 1% per frame turns each jump into a smooth fill.
fn animate_boot_progress_handoff(fb: HandoffFb, width: usize, height: usize, from: u8, to: u8) {
    let bar_height = core::cmp::max(8, height / 30);
    let bar_y = (height * 3) / 4;

    // Byte range covering just the bar's rows, clamped to the framebuffer.
    let needed = fb.stride.saturating_mul(fb.height);
    let row_lo = bar_y.min(fb.height);
    let row_hi = (bar_y + bar_height + 1).min(fb.height);
    let flush_start = fb.base + row_lo.saturating_mul(fb.stride);
    let flush_end = core::cmp::min(fb.base + row_hi.saturating_mul(fb.stride), fb.base + needed);

    let from = i32::from(core::cmp::min(from, 100));
    let to = i32::from(core::cmp::min(to, 100));
    if to == from {
        return;
    }
    let dir: i32 = if to > from { 1 } else { -1 };

    let timer = crate::drivers::timer::Timer::new();
    let mut p = from;
    loop {
        p += dir;
        draw_boot_progress_handoff(fb, width, height, p as u8);
        crate::arch::aarch64::flush_data_cache_range(flush_start, flush_end);
        if p == to {
            break;
        }
        timer.delay_ms(6);
    }
}

fn draw_boot_progress_handoff(fb: HandoffFb, width: usize, height: usize, progress: u8) {
    note_gui_plane_write();
    let bar_width = core::cmp::max(120, (width * 3) / 5);
    let bar_height = core::cmp::max(8, height / 30);
    let bar_x = (width.saturating_sub(bar_width)) / 2;
    let bar_y = (height * 3) / 4;
    let filled = (bar_width * progress as usize) / 100;

    let bpp = handoff_bpp(fb.format);
    let needed = fb.stride.saturating_mul(fb.height);
    if needed == 0 || needed > fb.size {
        return;
    }

    // Safety: `fb.base` is the bootloader-provided framebuffer physical address,
    // identity-mapped into kernel virtual space; `needed` equals `stride * height`
    // and is bounded to `fb.size` by the check above; pointer is non-null and
    // the region does not alias any Rust reference.
    let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, needed) };
    for y in 0..bar_height {
        let yy = bar_y + y;
        if yy >= height {
            break;
        }
        let row_start = yy.saturating_mul(fb.stride);
        for x in 0..bar_width {
            let xx = bar_x + x;
            if xx >= width {
                break;
            }

            let border = y == 0 || y == bar_height - 1 || x == 0 || x == bar_width - 1;
            let inside_fill =
                x > 0 && x < bar_width - 1 && y > 0 && y < bar_height - 1 && x <= filled;
            let argb = if border {
                0xFFFF_A500
            } else if inside_fill {
                0xFFFF_8C00
            } else {
                0xFF2A_1B35
            };

            let off = row_start.saturating_add(xx.saturating_mul(bpp));
            if off.saturating_add(bpp) > needed {
                return;
            }
            write_pixel(mem, off, fb.format, argb);
        }
    }
}

fn flush_outputs(display: usize, state: &mut PerDisplayState) -> bool {
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    if state.secondary_out {
        return secondary_present(state);
    }
    // A direct frame with its drawing is on screen (`hold_gui_present`):
    // the pixel buffer does not hold it, so it is not presented over it.
    if gui_present_held() {
        return true;
    }
    overlay_layer_drop_stale();

    // ── Zero-copy direct scanout (page-flip Increment 1) ──────────────────
    // Once enabled, VOP2 scans state.pixels() directly: skip the full-FB copy
    // and only clean the dirty rows so the (non-coherent) VOP2 DMA sees the
    // new pixels.
    // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
    if unsafe { DIRECT_SCANOUT[di] } {
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        let (dy_min, dy_max) = unsafe { (DIRTY_Y_MIN, DIRTY_Y_MAX) };
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        unsafe {
            DIRTY_Y_MIN = usize::MAX;
            DIRTY_Y_MAX = 0;
        }
        if let Some((start, end)) = vga_scanout::dirty_clean_range(
            state.pixels_phys(),
            dy_min,
            dy_max,
            state.mode_height,
            state.mode_width,
        ) {
            crate::arch::aarch64::clean_data_cache_range(start, end);
        }
        return true;
    }

    // ── Page-flip double buffering (Increment 2, RK3588 native handoff) ────
    // Copy the compose buffer into the NON-scanned buffer, then flip the
    // plane's FB address at the frame boundary — the single-buffer
    // flush_mmio path below writes the scanned FB mid-frame and tears.
    // Deferred-flush video writes the scanned FB directly and takes
    // precedence (it tears down the chain; see set_defer_scanout_flush).
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        if flip_enabled() && !unsafe { DEFER_SCANOUT_FLUSH } {
            if !state.flip.chain.is_active() && !state.flip.tried {
                maybe_enable_flip_chain(state);
            }
            if state.flip.chain.is_active() {
                return flip_present(state);
            }
        }
    }

    // When the RK3588 handoff FB (or the MMIO shadow path) owns scanout, the
    // native DisplayDevice flush must NOT run: its flush memcpys the frame to
    // the QEMU-era hard-coded native FB address, which on real boards is
    // unreserved DRAM (live kernel heap). Dormant today only because the
    // panel-size check fails — any mode where dims match would silently
    // corrupt the heap 8+ MB per frame.
    let native_ok = if state.handoff.is_some() || state.mmio_base.is_some() {
        false
    } else if let Some(mut native) = state.native {
        let pixel_count = state.mode_width.saturating_mul(state.mode_height);
        if pixel_count == 0 || pixel_count > state.pixels().len() {
            false
        } else {
            // Safety: pixel_count <= pixels().len() checked just above; reading the live scanout store as bytes.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    state.pixels().as_ptr().cast::<u8>(),
                    pixel_count.saturating_mul(core::mem::size_of::<u32>()),
                )
            };
            display_native::DisplayDevice::flush(&mut native, bytes).is_ok()
        }
    } else {
        false
    };
    let mmio_ok = flush_mmio(
        state.pixels(),
        state.mode_width,
        state.mode_height,
        state.mmio_base,
    );
    let virtio_ok = if state.virtio_gpu_active {
        // Use dirty-row tracking to flush only the modified region,
        // avoiding the 33 MB full-frame DMA at 4K resolution.
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        let (dy_min, dy_max) = unsafe { (DIRTY_Y_MIN, DIRTY_Y_MAX) };
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        unsafe {
            DIRTY_Y_MIN = usize::MAX;
            DIRTY_Y_MAX = 0;
        }

        if dy_min < dy_max {
            let clamped_max = dy_max.min(state.mode_height);
            // Dirty-row partial presents must clean the backing buffer range
            // so QEMU's virtio-gpu transfer sees the latest guest pixels.
            // A release fence alone leaves the old boot splash resident on
            // TCG because the guest D-cache is never walked for those rows.
            display_virtio_gpu::flush_scanout_rows(
                display,
                dy_min as u32,
                clamped_max as u32,
                false,
            )
        } else {
            // No dirty tracking info — fall back to full flush.
            display_virtio_gpu::flush_scanout(display)
        }
    } else {
        false
    };
    // The copy above already put this frame on the live FB (continuity). Try to
    // switch to zero-copy scanout for subsequent frames (one-shot, HW-gated).
    // Opt-in only: single-buffer scanout shows mid-compose states (squares).
    if direct_scanout_opt_in() {
        maybe_enable_direct_scanout(state);
    }

    native_ok || mmio_ok || virtio_ok
}

/// One-shot, hardware-gated attempt to switch this display to zero-copy direct
/// scanout: point VOP2 at the working buffer (a tear-safe address swap +
/// `cfg_done`) and from then on clean only dirty rows in `flush_outputs`.
///
/// Only attempted on a `soc-rk3588` build, because `probe_uboot_plane` reads
/// RK3588 VOP2 MMIO. Any failed condition leaves the display on the copy path
/// permanently (CPU fallback — never a black screen).
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
fn maybe_enable_direct_scanout(state: &PerDisplayState) {
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    if unsafe { DIRECT_SCANOUT[di] || DIRECT_SCANOUT_TRIED[di] } {
        return;
    }
    // Mutually exclusive with the page-flip chain (Increment 2): both repoint
    // the same plane's FB address. The flip chain is the default-on, tear-free
    // path; the single-buffered zero-copy experiment must not hijack the plane
    // from under it. Checked before the TRIED latch so `gpu flip off` followed
    // by `gpu scanout on` can still enable the experiment.
    if state.flip.chain.is_active() {
        return;
    }
    // Only the RK3588 inherited-plane/handoff path (not virtio) is a candidate.
    // Checked BEFORE latching TRIED: early boot flushes run before the plane
    // inherit registers the handoff, and latching there spent the one-shot
    // while handoff was still None — permanently (and silently) declining.
    if state.handoff.is_none() || state.virtio_gpu_active {
        return;
    }
    unsafe {
        DIRECT_SCANOUT_TRIED[di] = true;
    }
    let (found, pw, ph, pstride, yrgb_off) = match crate::drivers::vop2_rk3588::probe_uboot_plane()
    {
        Some(p) => (true, p.width, p.height, p.stride, p.yrgb_off),
        None => (false, 0, 0, 0, 0),
    };
    let pixels_phys = state.pixels_phys();
    if !vga_scanout::can_direct_scanout(
        state.handoff.is_some(),
        state.virtio_gpu_active,
        found,
        pw,
        ph,
        pstride,
        state.mode_width,
        state.mode_height,
        pixels_phys,
    ) {
        // Say WHY so a silent permanent fallback to the copy path is
        // diagnosable from the boot log alone (no debugger on the board).
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write(b"nexusai: VGA: direct scanout declined: plane_found=");
        uart.write(if found { b"1" } else { b"0" });
        uart.write(b" plane=");
        uart.write_dec(pw as u32);
        uart.write(b"x");
        uart.write_dec(ph as u32);
        uart.write(b" stride=");
        uart.write_dec(pstride as u32);
        uart.write(b" mode=");
        uart.write_dec(state.mode_width as u32);
        uart.write(b"x");
        uart.write_dec(state.mode_height as u32);
        uart.write(b" phys=0x");
        uart.write_hex_u64(pixels_phys as u64);
        uart.write_line("");
        return;
    }
    // Clean the whole working buffer once so the VOP2 DMA sees the current
    // frame, then point VOP2 at it (tear-safe address swap + cfg_done) and
    // start fresh dirty-row tracking.
    let full = state
        .mode_width
        .saturating_mul(state.mode_height)
        .saturating_mul(4);
    crate::arch::aarch64::clean_data_cache_range(pixels_phys, pixels_phys + full);
    crate::drivers::vop2_rk3588::repoint_plane_fb(yrgb_off, pixels_phys);
    unsafe {
        DIRECT_SCANOUT[di] = true;
        DIRTY_Y_MIN = usize::MAX;
        DIRTY_Y_MAX = 0;
    }
    let mut uart = crate::drivers::uart::Uart::new();
    uart.write_line("nexusai: VGA: direct scanout enabled (zero-copy)");
}

/// Non-RK3588 display-native builds never attempt direct scanout (no VOP2 to probe).
#[cfg(not(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
)))]
fn maybe_enable_direct_scanout(_state: &PerDisplayState) {}

/// One-shot, hardware-gated attempt to set up page-flip double buffering on
/// the RK3588 inherited-plane path: keep the handoff FB as the chain's front
/// buffer, allocate one scanout-sized heap buffer as the back, and remember
/// the plane's FB-address register for the per-present repoint. Any failed
/// condition leaves the display on the legacy `flush_mmio` path permanently
/// (CPU fallback — never a black screen), with a UART note saying WHY (no
/// debugger on the board).
///
/// Only compiled on the native RK3588 builds: it reads VOP2 MMIO via
/// `probe_uboot_plane`. Environment preconditions (native backend + handoff +
/// no conflicting scanout mode) are checked BEFORE latching `tried` — early
/// boot flushes run before the plane inherit registers the handoff, and
/// latching there would spend the one-shot permanently (same hazard the
/// direct-scanout probe hit).
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
fn maybe_enable_flip_chain(state: &mut PerDisplayState) {
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    if state.flip.chain.is_active() || state.flip.tried {
        return;
    }
    // Mutually exclusive with the zero-copy direct-scanout experiment
    // (opt-in) — whichever is live first keeps the plane.
    if state.virtio_gpu_active || unsafe { DIRECT_SCANOUT[di] } {
        return;
    }
    let native_rk3588 = matches!(
        state.native.map(|native| native.backend),
        Some(display_native::NativeDisplayBackend::Rk3588)
    );
    if !vga_scanout::can_flip(
        native_rk3588,
        state.mode_width,
        state.mode_height,
        state.handoff.is_some() && state.mmio_base.is_some(),
    ) {
        return; // environment not there yet (or never will be) — do not latch
    }
    state.flip.tried = true;

    let mut uart = crate::drivers::uart::Uart::new();
    let mode_w = state.mode_width;
    let mode_h = state.mode_height;
    let Some(plane) = crate::drivers::vop2_rk3588::probe_uboot_plane() else {
        // 2026-12-27 (owner): log only, like the "enabled" line below - no
        // live plane is the normal state of a boot without a picture yet, and
        // the line landed in the operator's prompt.
        crate::kernel::console_log::status_note(
            "nexusai: VGA: page-flip declined: no live U-Boot plane",
        );
        return;
    };

    // Back buffer: one scanout-sized heap allocation (page-aligned; the heap
    // ends below VGA_MMIO_BASE so it always lands < 4 GiB — YRGB_MST is a
    // 32-bit register). Kept allocated forever once made (also across
    // `gpu flip off`), so a re-enable never re-allocates.
    let bytes = mode_w.saturating_mul(mode_h).saturating_mul(4);
    if state.flip.back_phys == 0 || state.flip.back_bytes < bytes {
        let layout = match core::alloc::Layout::from_size_align(bytes, 4096) {
            Ok(l) => l,
            Err(_) => {
                uart.write_line("nexusai: VGA: page-flip declined: bad layout");
                return;
            }
        };
        let ptr = unsafe { alloc::alloc::alloc_zeroed(layout) } as usize;
        if ptr == 0 {
            uart.write_line("nexusai: VGA: page-flip declined: back-buffer alloc failed");
            return;
        }
        // 2026-11-30 (5B, dashed black rows on the first GUI window): the
        // zero fill above leaves DIRTY zero lines in the CPU caches. The Mali
        // compose present does no pre-submit clean of its destination — it
        // relies on "every CPU writer of a scanout buffer flushes after
        // writing" (glaccel::present_compose) — so a zero line evicted after
        // the GPU wrote the first frame landed on top of it: black segments
        // of whole cache lines (16 px) that stay until those rows are
        // redrawn. Push the zeros to DRAM and drop the lines once, here, so
        // this writer keeps that invariant too.
        crate::arch::aarch64::flush_data_cache_range(ptr, ptr + bytes);
        state.flip.back_phys = ptr;
        state.flip.back_bytes = bytes;
    }
    let back = state.flip.back_phys;

    if !vga_scanout::flip_geometry_ok(
        plane.width,
        plane.height,
        plane.stride,
        mode_w,
        mode_h,
        back,
    ) {
        uart.write(b"nexusai: VGA: page-flip declined: plane=");
        uart.write_dec(plane.width as u32);
        uart.write(b"x");
        uart.write_dec(plane.height as u32);
        uart.write(b" stride=");
        uart.write_dec(plane.stride as u32);
        uart.write(b" mode=");
        uart.write_dec(mode_w as u32);
        uart.write(b"x");
        uart.write_dec(mode_h as u32);
        uart.write(b" back=0x");
        uart.write_hex_u64(back as u64);
        uart.write_line("");
        return;
    }

    // The handoff FB (what the plane scans today) is the chain's front; the
    // heap buffer is the back. Both bands start fully dirty: the back buffer
    // is freshly zeroed and the handoff FB may have missed frames, so the
    // first present to EACH buffer must be a full-frame copy.
    let front = state.mmio_base.unwrap();
    state.flip.front0 = front;
    state.flip.yrgb_off = plane.yrgb_off;
    state.flip.vp = crate::drivers::vop2_rk3588::live_plane_vp(plane.yrgb_off);

    // Validate the latch semantics BEFORE committing (2026-10-04, 5B perf
    // regression): repoint the plane at the address it already scans (a
    // visual no-op) and require VP `vp`'s cfg_done bit to clear within
    // ~6 frames (100 ms even at 24 Hz). A board where the bit never clears
    // (wrong VP resolved, dead dclk, DMA-incompatible back buffer) would
    // otherwise pay the full latch timeout on EVERY present forever —
    // measured as NPU 6.9→5.9 tok/s and SD/memory 70→6 MB/s. Declining here
    // costs one 100 ms probe at the first GUI present instead.
    crate::drivers::vop2_rk3588::repoint_plane_fb(plane.yrgb_off, front);
    if !crate::drivers::vop2_rk3588::wait_flip_latched(state.flip.vp, 100_000) {
        uart.write_line(
            "nexusai: VGA: page-flip declined: latch never cleared on probe flip (vp mismatch?)",
        );
        return;
    }

    state.flip.pending = false;
    state.flip.chain = vga_scanout::FlipChain::new(front, back);
    unsafe {
        for b in 0..2 {
            FLIP_BAND_MIN[di][b] = 0;
            FLIP_BAND_MAX[di][b] = mode_h;
        }
    }
    // 2026-12-20 (owner): log only - it came up in the operator's prompt
    // after boot; `console notices on` shows it again. The other
    // "declined" lines above stay on the console: they are failures.
    crate::kernel::console_log::status_note(&alloc::format!(
        "nexusai: VGA: page-flip double buffering enabled, front=0x{:016X} back=0x{:016X} vp={}",
        front,
        back,
        state.flip.vp
    ));
}

/// Present one frame through the flip chain (RK3588 native path):
///
/// 1. If the previous present's repoint has not been confirmed latched yet,
///    wait for it now (bounded — a dead pipeline can never hang the GUI).
///    Until that latch the plane may still scan the OLD front = our new back,
///    so this wait is what makes the copy below race-free. Paying the wait at
///    the START of the next present (instead of at the end of this one) keeps
///    presents at-or-below the refresh rate non-blocking; only presents that
///    outpace the panel refresh backpressure onto the frame boundary.
/// 2. Copy the back buffer's accumulated dirty band compose → back (Phase 4
///    owner policy: Mali CSF compute first, then the same copy machinery as
///    flush_mmio — RGA2 fast path, CPU fallback).
/// 3. Repoint the plane at the back buffer (cfg_done latches at the next
///    frame boundary — the flip itself is therefore tear-free by hardware).
/// 4. Swap front/back roles and re-point `handoff.base`/`mmio_base` at the
///    newly scanned buffer, keeping the invariant that those fields always
///    name the buffer on screen — so the direct-to-FB video/boot paths
///    (draw_rgb_buffer*, blit_rgb888_to_handoff, framebuffer_direct_ptr, …)
///    keep working unchanged, with the same single-buffered semantics they
///    had before (they bypass the compose buffer by design).
///
/// The per-buffer dirty bands (`FLIP_BAND_MIN`/`FLIP_BAND_MAX`) are what make
/// partial updates correct under double buffering: a single global dirty range
/// consumed per present would starve the buffer that was not the target and
/// show stale rows on alternating frames.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
fn flip_present(state: &mut PerDisplayState) -> bool {
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    let mode_w = state.mode_width;
    let mode_h = state.mode_height;

    // Defense in depth: the chain is sized for the mode captured at setup.
    // set_mode() tears the chain down, so this can only trip on a bug — fall
    // back to the legacy path rather than scribbling past the back buffer.
    if mode_w.saturating_mul(mode_h).saturating_mul(4) > state.flip.back_bytes {
        teardown_flip_chain_locked(state);
        return false;
    }

    // (1) Complete the previous flip before touching the buffer it retired.
    if state.flip.pending {
        state.flip.pending = false;
        // ~2 refresh periods: the latch arrives at the next frame boundary at
        // worst; anything longer means a dead/halted pipeline.
        let hz = display_refresh_hz().max(24) as u64;
        let timeout_us = ((2_000_000u64 / hz) as u32).clamp(8_000, 50_000);
        if !crate::drivers::vop2_rk3588::wait_flip_latched(state.flip.vp, timeout_us) {
            unsafe {
                FLIP_TIMEOUT_LOGS = FLIP_TIMEOUT_LOGS.saturating_add(1);
                if FLIP_TIMEOUT_LOGS <= 3 {
                    let mut uart = crate::drivers::uart::Uart::new();
                    uart.write_line(
                        "nexusai: VGA: page-flip latch timeout (VP stalled?); continuing",
                    );
                }
                FLIP_TIMEOUT_STREAK[di] = FLIP_TIMEOUT_STREAK[di].saturating_add(1);
                if FLIP_TIMEOUT_STREAK[di] >= 3 {
                    // 2026-10-04 (5B): a latch that never clears makes every
                    // present busy-spin up to 50 ms inside the display lock —
                    // measured on the 5B as NPU 6.9→5.9 tok/s and SD/memory
                    // 70→6 MB/s. The chain is a strict loss there: tear it
                    // down once and serve the legacy flush path instead of
                    // taxing every frame forever.
                    let mut uart = crate::drivers::uart::Uart::new();
                    uart.write_line(
                        "nexusai: VGA: page-flip latch never clears — disabling flip chain (legacy flush)",
                    );
                    teardown_flip_chain_locked(state);
                    return false;
                }
            }
        } else {
            unsafe {
                FLIP_TIMEOUT_STREAK[di] = 0;
            }
        }
    }

    // (2) The band accumulated for THIS back buffer since it was last
    // presented; index 0 = original handoff FB, 1 = the heap back buffer.
    let back = state.flip.chain.back();
    let bi = usize::from(back == state.flip.back_phys);
    let (bmin, bmax) = unsafe { (FLIP_BAND_MIN[di][bi], FLIP_BAND_MAX[di][bi]) };
    unsafe {
        FLIP_BAND_MIN[di][bi] = usize::MAX;
        FLIP_BAND_MAX[di][bi] = 0;
        // The legacy global band is vestigial under the flip chain (flush_mmio
        // never runs) — keep it reset so a later `gpu flip off` starts fresh.
        DIRTY_Y_MIN = usize::MAX;
        DIRTY_Y_MAX = 0;
    }
    if bmin >= bmax {
        return true; // nothing new to present — skip the flip entirely
    }
    // GUI pixels go into this buffer: a direct video draw may no longer
    // take its surround for black (`direct_flip_target`).
    unsafe {
        DIRECT_FLIP_BARS[di][bi] = None;
    }
    let y0 = bmin.min(mode_h);
    let y1 = bmax.min(mode_h);
    if y0 >= y1 {
        return true;
    }
    // Present-owner policy (Phase 4, 2026-09-25): try the Mali CSF compute
    // blit first, then copy_band_to_fb's RGA2 → CPU chain — exactly one owner
    // completes the present (a failed Mali attempt is idempotent: the band
    // copy below rewrites the whole band).  The destination is the chain's
    // BACK buffer selected above, never a fixed address.
    #[cfg(all(
        feature = "mali-csf",
        any(
            feature = "display-native-rk3588",
            feature = "display-native-rk3588s",
            feature = "board-orangepi-ai-station"
        )
    ))]
    let copy_ok = mali_present_band(state.pixels_phys(), mode_w, y0, y1, back)
        || copy_band_to_fb(state.pixels(), mode_w, y0, y1, back);
    #[cfg(not(all(
        feature = "mali-csf",
        any(
            feature = "display-native-rk3588",
            feature = "display-native-rk3588s",
            feature = "board-orangepi-ai-station"
        )
    )))]
    let copy_ok = copy_band_to_fb(state.pixels(), mode_w, y0, y1, back);

    // (3)+(4) Flip at the frame boundary, then track the scanned buffer.
    crate::drivers::vop2_rk3588::repoint_plane_fb(state.flip.yrgb_off, back);
    state.flip.pending = true;
    state.flip.chain.swap();
    let now_front = state.flip.chain.front();
    if let Some(mut fb) = state.handoff {
        fb.base = now_front;
        state.handoff = Some(fb);
    }
    state.mmio_base = Some(now_front);
    copy_ok
}

/// One-shot RGA2 self-test: fill a known magenta box top-left of the handoff FB.
/// Returns true if RGA2 handled it. Used at boot to confirm bring-up and to
/// resolve the fill-color channel order (risk R3) visually.
#[cfg(feature = "rga-2d")]
pub fn rga_selftest() -> bool {
    note_gui_plane_write();
    DISPLAYS.with_display_ref(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            crate::drivers::rga_rk3588::fill_rect(fb.base, fb.stride, 64, 64, 256, 128, 0xFFFF_00FF)
        } else {
            false
        }
    })
}

/// Blit a CPU-authored RGB color-bar pattern into a framebuffer window via RGA2.
/// The source is a `static` (identity-mapped => phys == &, in the kernel image so
/// < 4 GiB). Matching src/dst format => verbatim copy => correct colors. Returns
/// true if RGA2 handled it. Used at boot to prove the blit path on-screen.
/// Off-screen RGA2 blit self-check: BITBLT a small color pattern into a scratch
/// buffer and verify the bytes copied verbatim. Returns true iff RGA2 handled it
/// AND the output matches the source. Silently proves the blit path every boot —
/// the on-screen color bars were validated visually on 2026-06-15 and retired so
/// boots stay clean. Both buffers are `static` (identity-mapped, < 4 GiB).
#[cfg(feature = "rga-2d")]
pub fn rga_blit_selfcheck() -> bool {
    const BW: usize = 64;
    const BH: usize = 16;
    static mut SRC: [u32; BW * BH] = [0; BW * BH];
    static mut DST: [u32; BW * BH] = [0; BW * BH];
    // R, G, B, White in 0xAARRGGBB.
    const BARS: [u32; 4] = [0xFFFF_0000, 0xFF00_FF00, 0xFF00_00FF, 0xFFFF_FFFF];

    unsafe {
        let s = core::ptr::addr_of_mut!(SRC) as *mut u32;
        let d = core::ptr::addr_of_mut!(DST) as *mut u32;
        for y in 0..BH {
            for x in 0..BW {
                s.add(y * BW + x)
                    .write_volatile(BARS[(x * BARS.len()) / BW]);
                d.add(y * BW + x).write_volatile(0);
            }
        }
        let src_phys = s as usize;
        let dst_phys = d as usize;
        let stride = BW * 4;
        crate::arch::aarch64::flush_data_cache_range(src_phys, src_phys + BH * stride);
        crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + BH * stride);
        if !crate::drivers::rga_rk3588::blit(
            src_phys, stride, BW as u32, BH as u32, dst_phys, stride, 0, 0, BW as u32, BH as u32,
        ) {
            return false;
        }
        crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + BH * stride);
        // Verify one pixel from each bar copied verbatim.
        for k in 0..BARS.len() {
            let x = (k * BW) / BARS.len() + 1;
            if d.add(x).read_volatile() != BARS[k] {
                return false;
            }
        }
        true
    }
}

/// Off-screen RGA2 SCALE self-check: 2x-downscale a two-zone (left red / right
/// blue) source and verify the output keeps each zone's colour. Proves the RGA
/// scaler on the real path every boot (silent, off-screen).
#[cfg(feature = "rga-2d")]
pub fn rga_scale_selfcheck() -> bool {
    const SW: usize = 64;
    const SH: usize = 16;
    const DW: usize = 32; // 2x downscale
    const DH: usize = 8;
    static mut SSRC: [u32; SW * SH] = [0; SW * SH];
    static mut SDST: [u32; DW * DH] = [0; DW * DH];
    const RED: u32 = 0xFFFF_0000;
    const BLUE: u32 = 0xFF00_00FF;

    unsafe {
        let s = core::ptr::addr_of_mut!(SSRC) as *mut u32;
        let d = core::ptr::addr_of_mut!(SDST) as *mut u32;
        for y in 0..SH {
            for x in 0..SW {
                s.add(y * SW + x)
                    .write_volatile(if x < SW / 2 { RED } else { BLUE });
            }
        }
        for i in 0..(DW * DH) {
            d.add(i).write_volatile(0);
        }
        let src_phys = s as usize;
        let dst_phys = d as usize;
        let src_stride = SW * 4;
        let dst_stride = DW * 4;
        crate::arch::aarch64::flush_data_cache_range(src_phys, src_phys + SH * src_stride);
        crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + DH * dst_stride);
        if !crate::drivers::rga_rk3588::blit(
            src_phys, src_stride, SW as u32, SH as u32, dst_phys, dst_stride, 0, 0, DW as u32,
            DH as u32,
        ) {
            return false;
        }
        crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + DH * dst_stride);
        // Deep inside each zone (avoid the centre boundary): left=red, right=blue.
        d.add(2).read_volatile() == RED && d.add(DW - 3).read_volatile() == BLUE
    }
}

/// Off-screen RGA2 CSC self-check: author an NV12 (YUV420SP, BT.601-limited)
/// source with a left=white / right=red split, convert to RGB via RGA, and
/// verify each output zone is the right colour (tolerance — CSC isn't bit-exact).
/// Output is XRGB (u32 0xXXRRGGBB). Proves the NV12->RGB path on the real engine.
#[cfg(feature = "rga-2d")]
pub fn rga_csc_selfcheck() -> bool {
    const W: usize = 64;
    const H: usize = 32;
    static mut Y: [u8; W * H] = [0; W * H];
    static mut UV: [u8; (W * H) / 2] = [0; (W * H) / 2];
    static mut OUT: [u32; W * H] = [0; W * H];
    // BT.601 limited: white = Y235,U128,V128 ; red = Y82,Cb90,Cr240.
    const Y_WHITE: u8 = 235;
    const Y_RED: u8 = 82;

    unsafe {
        let yp = core::ptr::addr_of_mut!(Y) as *mut u8;
        let uvp = core::ptr::addr_of_mut!(UV) as *mut u8;
        let op = core::ptr::addr_of_mut!(OUT) as *mut u32;
        for row in 0..H {
            for x in 0..W {
                yp.add(row * W + x)
                    .write_volatile(if x < W / 2 { Y_WHITE } else { Y_RED });
            }
        }
        // UV plane: H/2 rows, each W bytes = W/2 interleaved (Cb,Cr) chroma pairs.
        for cy in 0..H / 2 {
            for cx in 0..W / 2 {
                let (cb, cr) = if cx < W / 4 {
                    (128u8, 128u8)
                } else {
                    (90u8, 240u8)
                };
                uvp.add(cy * W + 2 * cx).write_volatile(cb);
                uvp.add(cy * W + 2 * cx + 1).write_volatile(cr);
            }
        }
        for i in 0..(W * H) {
            op.add(i).write_volatile(0);
        }
        let y_phys = yp as usize;
        let uv_phys = uvp as usize;
        let dst_phys = op as usize;
        let lstride = W; // luma byte stride (packed NV12)
        let dstride = W * 4;
        crate::arch::aarch64::flush_data_cache_range(y_phys, y_phys + H * lstride);
        crate::arch::aarch64::flush_data_cache_range(uv_phys, uv_phys + (H / 2) * lstride);
        crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + H * dstride);
        let check_output = || {
            crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + H * dstride);
            // Sample mid-height pixels deep in each zone. XRGB: R=[23:16] G=[15:8] B=[7:0].
            let left = op.add(16 * W + 8).read_volatile();
            let right = op.add(16 * W + 56).read_volatile();
            let (lr, lg, lb) = ((left >> 16) & 0xFF, (left >> 8) & 0xFF, left & 0xFF);
            let (rr, rg, rb) = ((right >> 16) & 0xFF, (right >> 8) & 0xFF, right & 0xFF);
            // white: all channels bright; red: R bright, G/B dark (generous tolerance).
            lr > 180 && lg > 180 && lb > 180 && rr > 150 && rg < 80 && rb < 80
        };
        if crate::drivers::rga_rk3588::csc_blit_nv12(
            y_phys, uv_phys, lstride, W as u32, H as u32, dst_phys, dstride, 0, 0, W as u32,
            H as u32,
        ) && check_output()
        {
            return true;
        }

        for i in 0..(W * H) {
            op.add(i).write_volatile(0);
        }
        crate::arch::aarch64::flush_data_cache_range(dst_phys, dst_phys + H * dstride);
        crate::drivers::rga_rk3588::csc_blit_nv12_cfg(
            y_phys,
            uv_phys,
            lstride,
            W as u32,
            H as u32,
            dst_phys,
            dstride,
            0,
            0,
            W as u32,
            H as u32,
            crate::drivers::rga_rk3588::RGA2_CSC_INFO_NV12_BT601,
            crate::drivers::rga_rk3588::RGA2_DST_INFO_XRGB8888,
        ) && check_output()
    }
}

/// Run `f(fb_base, fb_stride_bytes, width, height)` with the active direct-handoff
/// framebuffer, if one is active. Returns `f`'s result, or `None` if there is no
/// handoff FB. Used by `video_source` to target the panel with RGA and by the
/// camera CLI preview/stream scale-to-fit path (cli.rs) — both need the raw
/// handoff geometry, so this is compiled whenever the (unconditional)
/// handoff state exists rather than being tied to the RGA/hdmi-rx consumers.
pub fn with_active_handoff<R>(f: impl FnOnce(usize, usize, u32, u32) -> R) -> Option<R> {
    crate::drivers::vga::note_gui_plane_write();
    DISPLAYS.with_display_ref(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            Some(f(
                fb.base,
                fb.stride,
                state.mode_width as u32,
                state.mode_height as u32,
            ))
        } else {
            None
        }
    })
}

pub fn read_row_rgb888(row: usize, out: &mut [u8]) -> Result<usize, ()> {
    if is_private() {
        return Err(());
    }
    DISPLAYS.with_display_ref(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            return read_row_handoff(fb, state.mode_width, state.mode_height, row, out);
        }

        if row >= state.mode_height {
            return Err(());
        }
        let needed = state.mode_width * 3;
        if out.len() < needed {
            return Err(());
        }

        let start = row * state.mode_width;
        for x in 0..state.mode_width {
            let pixel = state.pixels()[start + x];
            out[x * 3] = ((pixel >> 16) & 0xFF) as u8;
            out[x * 3 + 1] = ((pixel >> 8) & 0xFF) as u8;
            out[x * 3 + 2] = (pixel & 0xFF) as u8;
        }

        Ok(needed)
    })
}

fn draw_fill_handoff(fb: HandoffFb, width: usize, height: usize, argb: u32) {
    note_gui_plane_write();
    let bpp = handoff_bpp(fb.format);
    let fb_size = fb.stride * fb.height;
    if fb_size == 0 || fb_size > fb.size {
        return;
    }

    if bpp == 4 {
        // Fast path: u32 writes, ~4× fewer memory ops than byte writes
        let base = fb.base as *mut u32;
        let stride_px = fb.stride / 4;
        for y in 0..height {
            let row_off = y * stride_px;
            for x in 0..width {
                // Safety: row_off + x stays inside the caller's framebuffer (width/height geometry checked by the caller; stride_px = stride/4).
                unsafe {
                    core::ptr::write_volatile(base.add(row_off + x), argb);
                }
            }
        }
        return;
    }

    // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
    let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, fb_size) };
    for y in 0..height {
        let row_start = y * fb.stride;
        for x in 0..width {
            let pixel_off = row_start + x * bpp;
            if pixel_off + bpp > fb_size {
                return;
            }
            write_pixel(mem, pixel_off, fb.format, argb);
        }
    }
}

fn draw_pattern_handoff(fb: HandoffFb, width: usize, height: usize) {
    let bpp = handoff_bpp(fb.format);
    let needed = fb.stride.saturating_mul(fb.height);
    if needed == 0 || needed > fb.size {
        return;
    }

    // Safety: `fb.base` is the bootloader-provided framebuffer physical address,
    // identity-mapped into kernel virtual space; `needed` equals `stride * height`
    // and is bounded to `fb.size` by the check above; pointer is non-null and
    // the region does not alias any Rust reference.
    let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, needed) };
    let w_denom = core::cmp::max(1, width.saturating_sub(1));
    let h_denom = core::cmp::max(1, height.saturating_sub(1));
    let s_denom = core::cmp::max(1, width.saturating_add(height).saturating_sub(2));

    for y in 0..height {
        let row_start = y.saturating_mul(fb.stride);
        for x in 0..width {
            let r = ((x * 255) / w_denom) as u32;
            let g = ((y * 255) / h_denom) as u32;
            let b = (((x + y) * 255) / s_denom) as u32;
            let argb = 0xFF00_0000 | (r << 16) | (g << 8) | b;
            let pixel_off = row_start.saturating_add(x.saturating_mul(bpp));
            if pixel_off.saturating_add(bpp) > needed {
                return;
            }
            write_pixel(mem, pixel_off, fb.format, argb);
        }
    }
}

fn handoff_bpp(format: VgaPixelFormat) -> usize {
    match format {
        VgaPixelFormat::Rgb565 => 2,
        VgaPixelFormat::Xrgb8888 | VgaPixelFormat::Argb8888 | VgaPixelFormat::Unknown => 4,
    }
}

fn write_pixel(mem: &mut [u8], offset: usize, format: VgaPixelFormat, argb: u32) {
    match format {
        VgaPixelFormat::Rgb565 => {
            let r = ((argb >> 19) & 0x1F) as u16;
            let g = ((argb >> 10) & 0x3F) as u16;
            let b = ((argb >> 3) & 0x1F) as u16;
            let pixel = (r << 11) | (g << 5) | b;
            let bytes = pixel.to_le_bytes();
            mem[offset] = bytes[0];
            mem[offset + 1] = bytes[1];
        }
        VgaPixelFormat::Xrgb8888 | VgaPixelFormat::Argb8888 | VgaPixelFormat::Unknown => {
            let bytes = argb.to_le_bytes();
            mem[offset] = bytes[0];
            mem[offset + 1] = bytes[1];
            mem[offset + 2] = bytes[2];
            mem[offset + 3] = bytes[3];
        }
    }
}

fn read_row_handoff(
    fb: HandoffFb,
    width: usize,
    height: usize,
    row: usize,
    out: &mut [u8],
) -> Result<usize, ()> {
    if row >= height {
        return Err(());
    }
    let needed = width.saturating_mul(3);
    if out.len() < needed {
        return Err(());
    }

    let row_start = row.saturating_mul(fb.stride);
    let map_len = fb.stride.saturating_mul(fb.height);
    if map_len == 0 || map_len > fb.size {
        return Err(());
    }

    // Safety: `fb.base` is the bootloader-provided framebuffer physical address,
    // identity-mapped into kernel virtual space; `map_len` equals `stride * height`
    // and is bounded to `fb.size` by the check above; pointer is non-null and aligned;
    // the shared reference is used only for reading within this function's scope.
    let mem = unsafe { core::slice::from_raw_parts(fb.base as *const u8, map_len) };
    let bpp = handoff_bpp(fb.format);

    for x in 0..width {
        let src = row_start.saturating_add(x.saturating_mul(bpp));
        if src.saturating_add(bpp) > map_len {
            return Err(());
        }

        let (r, g, b) = match fb.format {
            VgaPixelFormat::Rgb565 => {
                let raw = u16::from_le_bytes([mem[src], mem[src + 1]]);
                let r = ((raw >> 11) & 0x1F) as u8;
                let g = ((raw >> 5) & 0x3F) as u8;
                let b = (raw & 0x1F) as u8;
                (
                    (r << 3) | (r >> 2),
                    (g << 2) | (g >> 4),
                    (b << 3) | (b >> 2),
                )
            }
            _ => (mem[src + 2], mem[src + 1], mem[src]),
        };

        let dst = x * 3;
        out[dst] = r;
        out[dst + 1] = g;
        out[dst + 2] = b;
    }

    Ok(needed)
}

fn flush_mmio(pixels: &[u32], mode_w: usize, mode_h: usize, mmio_base: Option<usize>) -> bool {
    let Some(base) = mmio_base else { return false };

    let count = mode_w.saturating_mul(mode_h);
    if count == 0 || count > pixels.len() {
        return false;
    }

    // Damage-tracked copy: copy only the rows changed since the last present
    // (DIRTY_Y_MIN/MAX, populated by mark_dirty_rows on every draw primitive),
    // reusing the same dirty-row mechanism the virtio + direct-scanout paths
    // already use.  VOP2 scans `mmio_base` continuously and the unchanged rows
    // still hold the previous frame, so a partial copy is correct — and it turns
    // the full-FB copy (~17.7 ms at 1080p, the dominant frame-time term once the
    // GUI draw was made cheap) into ~ms for a few animated rows.  Read + reset
    // the range here; only reached when mmio_base is Some (the RK3588 handoff
    // path), and on that path the virtio branch never runs, so there is no
    // double-consume of the dirty range.
    // Safety: single-threaded cooperative kernel — display state statics are
    // only touched from the GUI/draw path on the primary core.
    let (dy_min, dy_max) = unsafe { (DIRTY_Y_MIN, DIRTY_Y_MAX) };
    // Safety: same statics contract.
    unsafe {
        DIRTY_Y_MIN = usize::MAX;
        DIRTY_Y_MAX = 0;
    }
    // If a valid dirty range was tracked, copy just [y0, y1); otherwise (first
    // frame / nothing tracked) copy the whole surface so the FB is established.
    let (y0, y1) = if dy_min < dy_max {
        (dy_min.min(mode_h), dy_max.min(mode_h))
    } else {
        (0, mode_h)
    };
    if y0 >= y1 {
        return true; // nothing changed this frame
    }
    // Phase 4 owner policy on the legacy single-buffer path: same Mali-first
    // order as flip_present; here `base` (mmio_base) IS the scanned FB.
    #[cfg(all(
        feature = "mali-csf",
        any(
            feature = "display-native-rk3588",
            feature = "display-native-rk3588s",
            feature = "board-orangepi-ai-station"
        )
    ))]
    {
        if mali_present_band(pixels.as_ptr() as usize, mode_w, y0, y1, base) {
            return true;
        }
    }
    copy_band_to_fb(pixels, mode_w, y0, y1, base)
}

/// Phase 4 (2026-09-25) — Mali CSF compute present owner.  Hands the dirty
/// band's copy compose→scanout to the Mali-G610 compute engine; returns false
/// when unavailable (the caller falls back to copy_band_to_fb's RGA2 → CPU
/// chain — exactly one owner per present).  The band is passed as a full-width
/// sub-surface: base pointers offset to row y0, height = band rows — both
/// buffers are packed at mode_w (flip_geometry_ok pins the plane VIR stride to
/// the mode width), so a row band IS an XRGB8888 surface of that geometry.
/// `dst` must be the buffer being composed into: the flip chain's BACK buffer
/// in flip_present, the scanned FB (mmio_base) on the legacy single-buffer
/// path.  Gated exactly like the native RK3588 flip path + mali-csf, so QEMU
/// and non-Mali builds never see this symbol.
#[cfg(all(
    feature = "mali-csf",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )
))]
fn mali_present_band(pixels_phys: usize, mode_w: usize, y0: usize, y1: usize, dst: usize) -> bool {
    let row_bytes = mode_w * core::mem::size_of::<u32>();
    crate::kernel::glaccel::present_compose(
        pixels_phys + y0 * row_bytes,
        dst + y0 * row_bytes,
        mode_w as u32,
        (y1 - y0) as u32,
    )
}

/// Copy rows `[y0, y1)` of the packed compose buffer into a scanout FB at
/// `base` (both packed at `mode_w` pixels/row, 4 bytes/pixel) and make the
/// writes visible to the (non-coherent) VOP2 DMA.  Hardware present: RGA2
/// DMA-blits the band `pixels()` → scanout FB, freeing the CPU entirely (it also
/// owns the cache maintenance for both sides — clean src band, clean+invalidate
/// dst band). Identity mapping makes `pixels.as_ptr()` the physical address RGA
/// needs (see `pixels_phys`).  Shared by `flush_mmio` (legacy single-buffer
/// present onto the scanned FB) and `flip_present` (same copy, onto the
/// NOT-currently-scanned back buffer — which is what makes the flip tear-free).
/// Since Phase 4 (2026-09-25) both callers try `mali_present_band` (Mali CSF
/// compute) first and land here only when the GPU path declines or fails.
fn copy_band_to_fb(pixels: &[u32], mode_w: usize, y0: usize, y1: usize, base: usize) -> bool {
    #[cfg(feature = "rga-2d")]
    {
        let rows = y1 - y0;
        let row_bytes = mode_w * core::mem::size_of::<u32>();
        if rows >= 64
            && mode_w >= 2
            && crate::drivers::rga_rk3588::blit(
                pixels.as_ptr() as usize + y0 * row_bytes,
                row_bytes,
                mode_w as u32,
                rows as u32,
                base + y0 * row_bytes,
                row_bytes,
                0,
                0,
                mode_w as u32,
                rows as u32,
            )
        {
            return true;
        }
    }

    // Fan the row copy + cache maintenance out across the A76 worker cores
    // (falls back to the single-core copy when the pool is idle/absent or the
    // dirty region is small). Rows are disjoint, so bands never overlap.
    if parallel_copy_rows(pixels.as_ptr(), base as *mut u32, mode_w, y0, y1) {
        return true;
    }
    let row_off = y0.saturating_mul(mode_w);
    let row_count = (y1 - y0).saturating_mul(mode_w);
    // Safety: `base` is the identity-mapped scanout FB; row_off + row_count =
    // y1*mode_w <= mode_h*mode_w <= pixels.len() (checked by the caller), so the
    // slice and the FB window both contain the range; single-threaded kernel.
    unsafe {
        core::ptr::copy_nonoverlapping(
            pixels.as_ptr().add(row_off),
            (base as *mut u32).add(row_off),
            row_count,
        );
    }
    let byte0 = base + row_off * core::mem::size_of::<u32>();
    crate::arch::aarch64::flush_data_cache_range(
        byte0,
        byte0 + row_count * core::mem::size_of::<u32>(),
    );
    true
}

/// SMP fan-out of a packed-buffer → strided-rect copy (e.g. the full-screen
/// desktop background-cache restore). Each work item copies one row span.
/// Returns false when the caller must copy sequentially.
struct RectCopyCtx {
    src: usize, // *const u32 as usize, packed at `span` px/row
    dst: usize, // *mut u32 as usize, strided at dst_stride
    dst_stride: usize,
    x: usize,
    y: usize,
    span: usize,
}

#[allow(clippy::too_many_arguments)]
fn parallel_copy_rect_rows(
    src: *const u32,
    src_span: usize,
    dst: *mut u32,
    dst_stride: usize,
    x: usize,
    y: usize,
    span: usize,
    rows: usize,
) -> bool {
    fn copy_one_row(ctx: &RectCopyCtx, i: usize) {
        // Safety: caller validated x+span <= dst_stride width and y+rows
        // against the destination buffer; rows are disjoint across items.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (ctx.src as *const u32).add(i * ctx.span),
                (ctx.dst as *mut u32).add((ctx.y + i) * ctx.dst_stride + ctx.x),
                ctx.span,
            );
        }
    }

    const MIN_PARALLEL_ROWS: usize = 128;
    const ROWS_PER_TILE: usize = 64;
    if rows < MIN_PARALLEL_ROWS || span < 256 || src_span != span {
        return false;
    }
    let ctx = RectCopyCtx {
        src: src as usize,
        dst: dst as usize,
        dst_stride,
        x,
        y,
        span,
    };
    crate::kernel::llm_workers::parallel_for_each(
        rows,
        ROWS_PER_TILE,
        MIN_PARALLEL_ROWS,
        &ctx,
        copy_one_row,
    )
    .is_ok()
}

/// SMP fan-out of the pixels()→FB dirty-row copy: each work item copies one
/// row and cleans its cache lines. Returns false when the caller must copy
/// sequentially (worker pool absent/busy or region below the parallel floor).
struct RowCopyCtx {
    src: usize, // *const u32 as usize (Sync: raw addresses only)
    dst: usize, // *mut u32 as usize
    mode_w: usize,
    y0: usize,
}

fn parallel_copy_rows(src: *const u32, dst: *mut u32, mode_w: usize, y0: usize, y1: usize) -> bool {
    fn copy_one_row(ctx: &RowCopyCtx, i: usize) {
        let off = (ctx.y0 + i) * ctx.mode_w;
        // Safety: row (y0+i) < y1 <= mode_h; bounds were validated by
        // flush_mmio before dispatch; rows are disjoint across work items.
        unsafe {
            core::ptr::copy_nonoverlapping(
                (ctx.src as *const u32).add(off),
                (ctx.dst as *mut u32).add(off),
                ctx.mode_w,
            );
        }
        let byte0 = ctx.dst + off * core::mem::size_of::<u32>();
        crate::arch::aarch64::flush_data_cache_range(
            byte0,
            byte0 + ctx.mode_w * core::mem::size_of::<u32>(),
        );
    }

    // Below ~128 rows the dispatch overhead beats the copy win.
    const MIN_PARALLEL_ROWS: usize = 128;
    const ROWS_PER_TILE: usize = 64;
    let rows = y1.saturating_sub(y0);
    if rows < MIN_PARALLEL_ROWS {
        return false;
    }
    let ctx = RowCopyCtx {
        src: src as usize,
        dst: dst as usize,
        mode_w,
        y0,
    };
    crate::kernel::llm_workers::parallel_for_each(
        rows,
        ROWS_PER_TILE,
        MIN_PARALLEL_ROWS,
        &ctx,
        copy_one_row,
    )
    .is_ok()
}

/// Fast RGB888 → handoff-FB blit.  Uses 32-bit stores (one per pixel)
/// instead of four byte stores, eliminating the `write_pixel` call overhead
/// and most per-pixel bounds checks.  Returns `true` if the handoff path was
/// used, `false` if there is no handoff FB (caller should fall back to the
/// generic `draw_rgb_buffer`).
pub fn blit_rgb888_to_handoff(
    x_start: usize,
    y_start: usize,
    width: usize,
    height: usize,
    data: &[u8],
) -> bool {
    crate::drivers::vga::note_gui_plane_write();
    DISPLAYS.with_display_mut(active(), |state| {
        let Some(fb) = state.handoff else {
            return false;
        };
        let bpp = handoff_bpp(fb.format);
        if bpp != 4 {
            return false; // RGB565 not handled here
        }

        let fb_w = state.mode_width;
        let fb_h = state.mode_height;
        let fb_size = fb.stride * fb.height;
        if fb_size == 0 || fb_size > fb.size {
            return false;
        }

        let draw_w = width.min(fb_w.saturating_sub(x_start));
        let draw_h = height.min(fb_h.saturating_sub(y_start));
        if draw_w == 0 || draw_h == 0 {
            return true; // nothing to draw, but handoff path is active
        }
        let needed_src = width * height * 3;
        if data.len() < needed_src {
            return true;
        }

        let base = fb.base as *mut u32;

        for row in 0..draw_h {
            let sy = y_start + row;
            // row_off is in u32 units (pixel count from fb base)
            let row_off = sy * (fb.stride / 4);
            let src_row = row * width * 3;

            for col in 0..draw_w {
                let sx = x_start + col;
                let si = src_row + col * 3;
                let r = u32::from(data[si]);
                let g = u32::from(data[si + 1]);
                let b = u32::from(data[si + 2]);
                let pixel = 0xFF00_0000 | (r << 16) | (g << 8) | b;

                // Safety: bounds validated above; fb.base is identity-mapped,
                // non-null, and does not alias any Rust reference.
                unsafe {
                    core::ptr::write_volatile(base.add(row_off + sx), pixel);
                }
            }
        }

        state.frames_rendered = state.frames_rendered.saturating_add(1);
        state.last_flush_ok = true;

        // Flush the D-cache so DMA-based display controllers see the new pixels,
        // then issue a virtio-gpu transfer+flush if the GPU scanout is backed by
        // this same handoff memory.
        let fb_size = fb.stride * fb.height;
        crate::arch::aarch64::flush_data_cache_range(fb.base, fb.base + fb_size);
        #[cfg(feature = "display-virtio-gpu")]
        if state.virtio_gpu_active && !state.batch_active {
            let _ = display_virtio_gpu::flush_scanout(active());
        }

        true
    })
}

/// Copy a w×h region within the active handoff framebuffer from (sx,sy) to (dx,dy).
/// XRGB8888 / ARGB8888 (4 bpp) only. Uses RGA2 BITBLT when available (non-overlapping
/// copies only); falls back to row-wise CPU memmove that handles overlap correctly.
/// Returns true iff the copy was performed.
pub fn copy_rect(sx: usize, sy: usize, w: usize, h: usize, dx: usize, dy: usize) -> bool {
    DISPLAYS.with_display_mut(active(), |state| {
        let Some(fb) = state.handoff else {
            return false;
        };
        if w == 0 || h == 0 || handoff_bpp(fb.format) != 4 {
            return false;
        }
        // fbw in pixels; fb.stride is in bytes.
        let fbw = fb.stride / 4;
        if sx + w > fbw || dx + w > fbw || sy + h > fb.height || dy + h > fb.height {
            return false;
        }
        #[cfg(feature = "rga-2d")]
        {
            let src_phys = fb.base + sy * fb.stride + sx * 4;
            let dst_phys = fb.base + dy * fb.stride + dx * 4;
            // RGA2 BITBLT does not define behavior for overlapping src/dst regions.
            // Only offload non-overlapping copies.
            let overlap = (dy < sy + h && sy < dy + h) && (dx < sx + w && sx < dx + w);
            if !overlap
                && crate::drivers::rga_rk3588::blit(
                    src_phys, fb.stride, w as u32, h as u32, dst_phys, fb.stride, dx as u32,
                    dy as u32, w as u32, h as u32,
                )
            {
                return true;
            }
        }
        // CPU fallback: row-wise memmove (handles overlap correctly via copy_within).
        let mem_len = fb.stride * fb.height;
        // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
        let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, mem_len) };
        if dy <= sy {
            for row in 0..h {
                let s = (sy + row) * fb.stride + sx * 4;
                let d = (dy + row) * fb.stride + dx * 4;
                mem.copy_within(s..s + w * 4, d);
            }
        } else {
            for row in (0..h).rev() {
                let s = (sy + row) * fb.stride + sx * 4;
                let d = (dy + row) * fb.stride + dx * 4;
                mem.copy_within(s..s + w * 4, d);
            }
        }
        // Flush D-cache for the written destination rows so VOP2 DMA sees the
        // new pixels (mirrors the flush in blit_rgb888_to_handoff).
        let flush_start = fb.base + dy * fb.stride;
        let flush_end = flush_start + h * fb.stride;
        crate::arch::aarch64::flush_data_cache_range(flush_start, flush_end);
        true
    })
}

/// Returns the current display resolution (width, height).
pub fn display_resolution() -> (usize, usize) {
    DISPLAYS.with_display_ref(active(), |state| (state.mode_width, state.mode_height))
}

pub fn draw_rgb_buffer(x_start: usize, y_start: usize, width: usize, height: usize, data: &[u8]) {
    DISPLAYS.with_display_mut(active(), |state| {
        // If we have a hardware/handoff framebuffer, write directly to it
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            let bpp = handoff_bpp(fb.format);
            let fb_size = fb.stride * fb.height;
            if fb_size == 0 || fb_size > fb.size {
                return;
            }

            let draw_w = width.min(state.mode_width.saturating_sub(x_start));
            let draw_h = height.min(state.mode_height.saturating_sub(y_start));
            if draw_w == 0 || draw_h == 0 {
                return;
            }
            // The hidden flip buffer inside a video loop (2026-12-18), else
            // the scanned one.
            let hidden = if bpp == 4 {
                video_flip_target(state, fb.stride, (x_start, y_start, draw_w, draw_h))
            } else {
                None
            };
            let fb_base = hidden.unwrap_or(fb.base);

            if bpp == 4 {
                // RGA2 offload (RK3588 board builds): DMA format-convert the
                // frame in one shot instead of the per-pixel CPU loop below.
                // convert_blit cleans the written dst range itself, so the
                // full-FB cache flush after the CPU loop is skipped on this
                // path. Falls through to the CPU loop on any refusal.
                #[cfg(feature = "rga-2d")]
                {
                    let converted = crate::drivers::rga_rk3588::rgb888_convert_blit(
                        data,
                        width * 3,
                        draw_w as u32,
                        draw_h as u32,
                        fb_base,
                        fb.stride,
                        x_start as u32,
                        y_start as u32,
                    );
                    if converted {
                        video_flip_commit(state, hidden);
                        state.frames_rendered = state.frames_rendered.saturating_add(1);
                        state.last_flush_ok = true;
                        let defer = unsafe { DEFER_SCANOUT_FLUSH };
                        if !defer && state.virtio_gpu_active && !state.batch_active {
                            let _ = display_virtio_gpu::flush_scanout(active());
                        }
                        return;
                    }
                }
                // Fast path: convert a row of RGB → ARGB into a staging buffer
                // then write 32-bit stores per pixel.  Volatile stores are
                // required for MMIO framebuffers.
                let base = fb_base as *mut u32;
                let stride_px = fb.stride / 4;

                for y in 0..draw_h {
                    let dst_start = (y_start + y) * stride_px + x_start;
                    let src_row = y * width * 3;

                    // Bounds check the source data once per row
                    let src_end = src_row + draw_w * 3;
                    if src_end > data.len() {
                        break;
                    }
                    let src = &data[src_row..src_end];

                    for x in 0..draw_w {
                        let si = x * 3;
                        let pixel = 0xFF00_0000
                            | (u32::from(src[si]) << 16)
                            | (u32::from(src[si + 1]) << 8)
                            | u32::from(src[si + 2]);
                        // Safety: dst_start + x stays inside the FB row (draw_w clamped above).
                        unsafe {
                            core::ptr::write_volatile(base.add(dst_start + x), pixel);
                        }
                    }
                }
            } else {
                // Safety: fb.base is the live framebuffer (handoff or allocated scanout); the size/stride geometry was bounds-checked just above.
                let mem = unsafe { core::slice::from_raw_parts_mut(fb.base as *mut u8, fb_size) };
                for y in 0..draw_h {
                    let row_start = (y_start + y) * fb.stride;
                    for x in 0..draw_w {
                        let si = (y * width + x) * 3;
                        if si + 2 >= data.len() {
                            break;
                        }
                        let r = data[si];
                        let g = data[si + 1];
                        let b = data[si + 2];
                        let argb =
                            0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
                        let pixel_off = row_start + (x_start + x) * bpp;
                        if pixel_off + bpp <= fb_size {
                            write_pixel(mem, pixel_off, fb.format, argb);
                        }
                    }
                }
            }

            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            // When deferred scanout flush is active (camstream rate-limits
            // to ~30Hz), skip the expensive per-frame D-cache flush and
            // DMA transfer — flush_scanout_now() handles both.
            // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
            let defer = unsafe { DEFER_SCANOUT_FLUSH };
            if !defer {
                crate::arch::aarch64::flush_data_cache_range(fb_base, fb_base + fb_size);
                video_flip_commit(state, hidden);
                if state.virtio_gpu_active && !state.batch_active {
                    let _ = display_virtio_gpu::flush_scanout(active());
                }
            }
            return;
        }

        // Software buffer fallback
        for y in 0..height {
            let screen_y = y_start + y;
            if screen_y >= state.mode_height {
                break;
            }

            for x in 0..width {
                let screen_x = x_start + x;
                if screen_x >= state.mode_width {
                    break;
                }

                let data_offset = (y * width + x) * 3;
                if data_offset + 2 >= data.len() {
                    break;
                }

                let r = data[data_offset];
                let g = data[data_offset + 1];
                let b = data[data_offset + 2];

                // Use mode_width for stride, not VGA_WIDTH, to match the packed format
                // expected by the GPU resource.
                state.pixels_mut()[screen_y * state.mode_width + screen_x] =
                    0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(
            y_start,
            height.min(state.mode_height.saturating_sub(y_start)),
        );
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
        }
    });
}

/// Blit a packed ARGB (0xFFRRGGBB) u32 buffer directly to the framebuffer.
/// Eliminates per-pixel RGB→ARGB conversion — already in the right format.
pub fn draw_argb_buffer(x_start: usize, y_start: usize, width: usize, height: usize, data: &[u32]) {
    DISPLAYS.with_display_mut(active(), |state| {
        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            let bpp = handoff_bpp(fb.format);
            let fb_size = fb.stride * fb.height;
            if fb_size == 0 || fb_size > fb.size || bpp != 4 {
                return;
            }

            let draw_w = width.min(state.mode_width.saturating_sub(x_start));
            let draw_h = height.min(state.mode_height.saturating_sub(y_start));
            if draw_w == 0 || draw_h == 0 {
                return;
            }

            let base = fb.base as *mut u32;
            let stride_px = fb.stride / 4;

            // Fast path: row-level memcpy when possible
            for y in 0..draw_h {
                let dst_start = (y_start + y) * stride_px + x_start;
                let src_start = y * width;
                let src_end = src_start + draw_w;
                if src_end > data.len() {
                    break;
                }

                // Safety: src_start + draw_w <= data.len() checked above; base + dst_start + draw_w stays inside the FB row.
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        data.as_ptr().add(src_start),
                        base.add(dst_start),
                        draw_w,
                    );
                }
            }

            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
            let defer = unsafe { DEFER_SCANOUT_FLUSH };
            if defer {
                mark_dirty_rows(y_start, draw_h);
            } else {
                // Flush only the rows that were actually written instead of
                // the entire ~32 MB framebuffer.  Each row is `stride` bytes;
                // we touched rows y_start .. y_start + draw_h.
                let dirty_start = fb.base + y_start * fb.stride;
                let dirty_end = fb.base + (y_start + draw_h) * fb.stride;
                crate::arch::aarch64::flush_data_cache_range(dirty_start, dirty_end);
                if state.virtio_gpu_active && !state.batch_active {
                    let _ = display_virtio_gpu::flush_scanout(active());
                }
            }
            return;
        }

        // Software buffer fallback
        for y in 0..height {
            let screen_y = y_start + y;
            if screen_y >= state.mode_height {
                break;
            }
            for x in 0..width {
                let screen_x = x_start + x;
                if screen_x >= state.mode_width {
                    break;
                }
                let idx = y * width + x;
                if idx >= data.len() {
                    break;
                }
                state.pixels_mut()[screen_y * state.mode_width + screen_x] = data[idx];
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(
            y_start,
            height.min(state.mode_height.saturating_sub(y_start)),
        );
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
        }
    });
}

/// What lies outside the picture box in each flip-chain buffer during a
/// direct video draw (index = buffer identity as in `FLIP_BAND_*`): the box
/// `(x, y, w, h)` whose surround was painted black, `None` = unknown (the
/// GUI presented into it since). Only read and written under the display
/// lock by `direct_flip_target` / `flip_present`.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
static mut DIRECT_FLIP_BARS: [[Option<(usize, usize, usize, usize)>; 2]; MAX_DISPLAYS] =
    [[None; 2]; MAX_DISPLAYS];

/// The buffer a direct video frame is drawn into when the flip chain is
/// live: the chain's BACK buffer, never the one on screen (2026-12-18,
/// board: a 4K `camera stream` showed a horizontal line across fast-changing
/// pictures - the RGA2 job takes milliseconds at 4K and wrote the scanned
/// buffer, so the scanout passed the write position once a frame; with the
/// screen following the input both run at one rate and the tear stood
/// still, mid-screen). Waits (bounded) for the previous flip's latch first:
/// until then the plane may still scan this buffer. `None` = no live chain
/// or the latch did not arrive; the caller then draws the scanned buffer as
/// before. The surround of box `(x, y, w, h)` is painted black once per
/// buffer, because the back buffer still holds whatever the GUI last put
/// there.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
fn direct_flip_target(
    state: &mut PerDisplayState,
    stride: usize,
    bx: (usize, usize, usize, usize),
) -> Option<usize> {
    if !flip_enabled() || unsafe { DEFER_SCANOUT_FLUSH } || !state.flip.chain.is_active() {
        return None;
    }
    let (mode_w, mode_h) = (state.mode_width, state.mode_height);
    let bytes = mode_w.saturating_mul(mode_h).saturating_mul(4);
    if bytes > state.flip.back_bytes || stride != mode_w * 4 {
        return None;
    }
    if state.flip.pending {
        let hz = u64::from(display_refresh_hz().max(24));
        let timeout_us = ((2_000_000u64 / hz) as u32).clamp(8_000, 50_000);
        if !crate::drivers::vop2_rk3588::wait_flip_latched(state.flip.vp, timeout_us) {
            return None;
        }
        state.flip.pending = false;
    }
    let back = state.flip.chain.back();
    let di = state.display_idx.min(MAX_DISPLAYS - 1);
    let bi = usize::from(back == state.flip.back_phys);
    let (x, y, w, h) = bx;
    if (x, y, w, h) != (0, 0, mode_w, mode_h) && unsafe { DIRECT_FLIP_BARS[di][bi] } != Some(bx) {
        // Safety: `back..back + bytes` is the chain's back buffer (identity
        // mapped, `bytes <= back_bytes` checked above, the handoff FB is the
        // same size by `flip_geometry_ok`), not scanned after the latch
        // wait above; the box lies inside the mode (checked by the caller).
        unsafe {
            let px = back as *mut u32;
            for row in 0..mode_h {
                let line = px.add(row * mode_w);
                if row < y || row >= y + h {
                    core::slice::from_raw_parts_mut(line, mode_w).fill(0xFF00_0000);
                } else {
                    core::slice::from_raw_parts_mut(line, x).fill(0xFF00_0000);
                    core::slice::from_raw_parts_mut(line.add(x + w), mode_w - x - w)
                        .fill(0xFF00_0000);
                }
            }
            // Every CPU writer of a scanout buffer flushes after writing
            // (`maybe_enable_flip_chain` note, 2026-11-30).
            crate::arch::aarch64::flush_data_cache_range(back, back + bytes);
            DIRECT_FLIP_BARS[di][bi] = Some(bx);
        }
    }
    Some(back)
}

/// Show the back buffer a direct video frame was drawn into: repoint the
/// plane (latched at the next frame boundary, so the change itself cannot
/// tear), swap the roles and keep `handoff.base` / `mmio_base` naming the
/// buffer on screen - steps (3)+(4) of `flip_present`. Both buffers are
/// marked wholly dirty so the GUI repaints all of each after the video.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
fn direct_flip_commit(state: &mut PerDisplayState, back: usize) {
    crate::drivers::vop2_rk3588::repoint_plane_fb(state.flip.yrgb_off, back);
    state.flip.pending = true;
    state.flip.chain.swap();
    let now_front = state.flip.chain.front();
    if let Some(mut fb) = state.handoff {
        fb.base = now_front;
        state.handoff = Some(fb);
    }
    state.mmio_base = Some(now_front);
    mark_dirty_rows(0, state.mode_height);
}

/// Set while a full-screen video loop (`camera stream`) is drawing: the
/// CPU-path frame draws (`draw_rgb_buffer`, `draw_rgb_frame_fit`) then go
/// into the hidden flip buffer too (`video_flip_target`). Off for every
/// other caller of those two (GL present, `imshow`, the video player),
/// whose pictures share the screen with pixels this would hide.
static DIRECT_VIDEO_FLIP: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

/// Held by a full-screen video loop; dropping it ends the mode.
pub struct DirectVideoFlip(());

impl Drop for DirectVideoFlip {
    fn drop(&mut self) {
        DIRECT_VIDEO_FLIP.store(false, Ordering::Release);
    }
}

/// Begin drawing CPU-path video frames tear-free (2026-12-18: the line
/// across a 4K stream, same cause as the RGA2 direct path - see
/// `direct_flip_target`). The caller owns the whole screen until the
/// returned guard is dropped.
pub fn direct_video_flip() -> DirectVideoFlip {
    DIRECT_VIDEO_FLIP.store(true, Ordering::Release);
    DirectVideoFlip(())
}

/// `direct_flip_target` for the CPU-path frame draws: only inside a
/// `direct_video_flip` scope.
#[allow(unused_variables)]
fn video_flip_target(
    state: &mut PerDisplayState,
    stride: usize,
    bx: (usize, usize, usize, usize),
) -> Option<usize> {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    if DIRECT_VIDEO_FLIP.load(Ordering::Acquire) {
        return direct_flip_target(state, stride, bx);
    }
    None
}

/// Show the buffer `video_flip_target` handed out, if it handed one out.
#[allow(unused_variables)]
fn video_flip_commit(state: &mut PerDisplayState, hidden: Option<usize>) {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    if let Some(back) = hidden {
        direct_flip_commit(state, back);
    }
}

/// Draw a packed B,G,R frame that another DMA engine wrote (the HDMI
/// receiver's ring, `camera::read_hdmi_slot`) into screen rectangle `r`
/// (`img_ops::fit_rect`: source crop + destination box), with RGA2 and no
/// CPU pass over the source (2026-12-17: 4K `camera stream` held at 30 fps
/// by the CPU copy; same day, centred / filled placement, `camera fit`).
/// False when RGA2 or the direct framebuffer is not there, or the geometry
/// is out of its range: the caller then reads the frame through the CPU
/// path.
#[allow(unused_variables)]
pub fn draw_bgr888_dma_fit(
    src_phys: usize,
    src_stride: usize,
    r: &crate::kernel::img_ops::FitRect,
) -> bool {
    draw_bgr888_dma_fit_inner(src_phys, src_stride, r, None)
}

/// What a painter of [`draw_bgr888_dma_fit_painted`] is given: the hidden
/// buffer the frame was just drawn into and the window's pixel buffer (both
/// `stride` pixels a row, XRGB), and the mode's height.
pub struct DirectFrame {
    pub hidden: usize,
    pub pixels: usize,
    pub stride: usize,
    pub rows: usize,
}

/// [`draw_bgr888_dma_fit`], then `paint` draws over the frame IN THE HIDDEN
/// BUFFER before it is shown (2026-12-18, owner: a drawing over the live
/// input has a transparent background and the frame is not copied for it).
/// The frame passes RGA2 once, exactly as in `camera stream`; `paint`
/// touches only the pixels of its shapes and returns the screen rows
/// `[y0, y1)` it wrote, whose cache lines are then cleaned for the scanout.
/// Picture and drawing appear together at the flip.  Only with the flip
/// chain live: without a hidden buffer the drawing would be painted on the
/// screen after the picture, so this returns false and draws nothing.
/// BOARD-UNVERIFIED.
pub fn draw_bgr888_dma_fit_painted(
    src_phys: usize,
    src_stride: usize,
    r: &crate::kernel::img_ops::FitRect,
    paint: &mut dyn FnMut(&DirectFrame) -> Option<(usize, usize)>,
) -> bool {
    draw_bgr888_dma_fit_inner(src_phys, src_stride, r, Some(paint))
}

// The overlay plane (`vop2_rk3588::OwnPlane::Overlay`, 2026-12-19): a
// transparent ARGB picture of the screen's size that the display controller
// blends over the main picture.  `false` / `None` on every display that has
// none - the caller then paints its drawing into the picture.

/// Operator switch for the overlay and pointer planes of this kernel's own
/// mode (`gpu overlay on|off`, RAM-only).  Off turns both planes off now;
/// the painted drawing and the software pointer take over.
#[allow(unused_variables)]
pub fn own_planes_allow(on: bool) {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        use crate::drivers::vop2_rk3588 as vop2;
        if !on {
            vop2::overlay_layer_off();
            // Through the window manager, which then draws the pointer
            // itself (its own "active" flag goes off with the plane).
            #[cfg(feature = "soc-rk3588")]
            crate::kernel::wm::hw_cursor_disable();
        }
        vop2::own_planes_allow(on);
    }
}

/// The values behind "usable" (see `vop2_rk3588::own_mode_facts`).
pub fn own_planes_facts() -> (bool, u32, u32, usize) {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        crate::drivers::vop2_rk3588::own_mode_facts()
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    (false, 0, 0, 0)
}

/// (switch on, the display's routing allows the planes, overlay plane on,
/// pointer plane on).  All false on a display that has none.
pub fn own_planes_status() -> (bool, bool, bool, bool) {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        use crate::drivers::vop2_rk3588 as vop2;
        (
            vop2::own_planes_allowed(),
            vop2::own_mode_routing(),
            vop2::own_plane_is_on(vop2::OwnPlane::Overlay),
            vop2::own_plane_is_on(vop2::OwnPlane::Pointer),
        )
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    (false, false, false, false)
}

/// This display can show an overlay plane right now.
pub fn overlay_layer_available() -> bool {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        active() == 0 && crate::drivers::vop2_rk3588::own_mode_routing()
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    false
}

/// The plane's hidden buffer for a `w` x `h` screen: (address, index); `w`
/// ARGB pixels a row.  Paint, clean the cache, then [`overlay_layer_show`].
#[allow(unused_variables)]
pub fn overlay_layer_hidden(w: usize, h: usize) -> Option<(usize, usize)> {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        crate::drivers::vop2_rk3588::overlay_layer_hidden(w, h)
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    None
}

#[allow(unused_variables)]
pub fn overlay_layer_show(index: usize) -> bool {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        crate::drivers::vop2_rk3588::overlay_layer_show(index)
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    false
}

pub fn overlay_layer_on() -> bool {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    {
        crate::drivers::vop2_rk3588::overlay_layer_on()
    }
    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    false
}

pub fn overlay_layer_off() {
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    crate::drivers::vop2_rk3588::overlay_layer_off();
}

/// A GUI present is going out, so no direct frame owns the screen (it would
/// be held, `gui_present_held`): a drawing still on the overlay plane
/// belongs to a picture that is gone - a window that closed, a script that
/// ended without closing its widget.  One atomic load when there is none.
fn overlay_layer_drop_stale() {
    if overlay_layer_on() {
        overlay_layer_off();
    }
}

/// GUI presents are skipped while a direct frame is on screen: the frame
/// and its drawing are in the flip buffers and the window's pixel buffer
/// does not hold them.  Set by the caller of
/// [`draw_bgr888_dma_fit_painted`] for every frame it drew; the rows stay
/// dirty, so the first present that is not held repaints the whole screen.
///
/// A TIME, not a one-frame flag (board 2026-12-19: with a one-frame flag a
/// pointer move between two frames presented the stale pixel buffer and the
/// whole-screen picture flashed white): held until `GUI_HOLD_MS` after the
/// last direct frame, so a picture that stops gives the screen back by
/// itself, or until [`release_gui_present`].
static GUI_PRESENT_HOLD_UNTIL: core::sync::atomic::AtomicU64 =
    core::sync::atomic::AtomicU64::new(0);
const GUI_HOLD_MS: u64 = 300;

pub fn hold_gui_present() {
    let until = crate::kernel::wallclock::monotonic_ms().saturating_add(GUI_HOLD_MS);
    GUI_PRESENT_HOLD_UNTIL.store(until, Ordering::Release);
}

/// A direct frame owns the screen right now: no GUI present, no software
/// pointer.
pub fn gui_present_held() -> bool {
    let until = GUI_PRESENT_HOLD_UNTIL.load(Ordering::Acquire);
    until != 0 && crate::kernel::wallclock::monotonic_ms() < until
}

/// The window that drew direct frames is gone: the next present repaints.
pub fn release_gui_present() {
    GUI_PRESENT_HOLD_UNTIL.store(0, Ordering::Release);
}

/// Microseconds on the generic timer, for the stage times below.
fn stage_us() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return 0;
    }
    ((u128::from(crate::arch::aarch64::counter_value()) * 1_000_000) / u128::from(f)) as u64
}

/// Where a direct frame's time goes (board 2026-12-19: the whole-screen live
/// picture lagged and nothing said which step): sums in microseconds of the
/// RGA2 blit, the overlay paint + cache clean, and the flip, since the last
/// [`direct_stage_take`].  Read by `camera status`.
static DIRECT_STAGE_US: [core::sync::atomic::AtomicU64; 3] = [
    core::sync::atomic::AtomicU64::new(0),
    core::sync::atomic::AtomicU64::new(0),
    core::sync::atomic::AtomicU64::new(0),
];

/// (blit, paint, flip) microsecond sums since the last call.
/// Direct frames that had no hidden buffer and were blitted into the buffer
/// ON SCREEN since the last call (a line across fast motion): no live flip
/// chain, or the last flip's latch did not come in time.
pub fn direct_scanned_take() -> u64 {
    DIRECT_SCANNED.swap(0, Ordering::Relaxed)
}

static DIRECT_SCANNED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

pub fn direct_stage_take() -> (u64, u64, u64) {
    (
        DIRECT_STAGE_US[0].swap(0, Ordering::Relaxed),
        DIRECT_STAGE_US[1].swap(0, Ordering::Relaxed),
        DIRECT_STAGE_US[2].swap(0, Ordering::Relaxed),
    )
}

#[allow(unused_variables, unused_mut)]
fn draw_bgr888_dma_fit_inner(
    src_phys: usize,
    src_stride: usize,
    r: &crate::kernel::img_ops::FitRect,
    mut paint: Option<&mut dyn FnMut(&DirectFrame) -> Option<(usize, usize)>>,
) -> bool {
    #[cfg(all(feature = "rga-2d", target_os = "none"))]
    {
        let mut done = false;
        DISPLAYS.with_display_mut(active(), |state| {
            if r.x + r.w > state.mode_width || r.y + r.h > state.mode_height {
                return;
            }
            if !use_direct_handoff_fb(state) {
                return;
            }
            let fb = state.handoff.unwrap();
            let fb_size = fb.stride * fb.height;
            if fb_size == 0 || fb_size > fb.size || handoff_bpp(fb.format) != 4 {
                return;
            }
            // Into the hidden buffer when the flip chain is live, shown at
            // the frame boundary (2026-12-18, the line across a 4K stream);
            // else the scanned buffer as before.
            #[cfg(any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            ))]
            let hidden = direct_flip_target(state, fb.stride, (r.x, r.y, r.w, r.h));
            #[cfg(not(any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            )))]
            let hidden: Option<usize> = None;
            if paint.is_some() && hidden.is_none() {
                return;
            }
            if hidden.is_none() {
                DIRECT_SCANNED.fetch_add(1, Ordering::Relaxed);
            }
            let t_blit = stage_us();
            if !crate::drivers::rga_rk3588::bgr888_dma_scale_blit(
                src_phys + r.sy * src_stride + r.sx * 3,
                src_stride,
                r.sw as u32,
                r.sh as u32,
                hidden.unwrap_or(fb.base),
                fb.stride,
                r.x as u32,
                r.y as u32,
                r.w as u32,
                r.h as u32,
            ) {
                return;
            }
            let t_paint = stage_us();
            DIRECT_STAGE_US[0].fetch_add(t_paint.saturating_sub(t_blit), Ordering::Relaxed);
            if let (Some(paint), Some(back)) = (paint.as_mut(), hidden) {
                let frame = DirectFrame {
                    hidden: back,
                    pixels: state.pixels_mut().as_ptr() as usize,
                    stride: fb.stride / 4,
                    rows: state.mode_height,
                };
                if let Some((y0, y1)) = paint(&frame) {
                    let (y0, y1) = (y0.min(frame.rows), y1.min(frame.rows));
                    if y0 < y1 {
                        // Every CPU writer of a scanout buffer flushes
                        // after writing.
                        crate::arch::aarch64::flush_data_cache_range(
                            back + y0 * fb.stride,
                            back + y1 * fb.stride,
                        );
                    }
                }
            }
            #[cfg(any(
                feature = "display-native-rk3588",
                feature = "display-native-rk3588s",
                feature = "board-orangepi-ai-station"
            ))]
            let t_flip = stage_us();
            DIRECT_STAGE_US[1].fetch_add(t_flip.saturating_sub(t_paint), Ordering::Relaxed);
            if let Some(back) = hidden {
                direct_flip_commit(state, back);
            }
            DIRECT_STAGE_US[2].fetch_add(stage_us().saturating_sub(t_flip), Ordering::Relaxed);
            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            let defer = unsafe { DEFER_SCANOUT_FLUSH };
            if !defer && state.virtio_gpu_active && !state.batch_active {
                let _ = display_virtio_gpu::flush_scanout(active());
            }
            done = true;
        });
        done
    }
    #[cfg(not(all(feature = "rga-2d", target_os = "none")))]
    false
}

/// A packed B,G,R frame that another DMA engine wrote (the HDMI receiver's
/// ring) scaled by RGA2 into the active display's PIXEL buffer - the buffer
/// every fill and glyph of a GUI frame goes to - at rectangle `r`
/// (2026-12-18, owner: a live picture with a drawing over it must run at
/// 4K).  Unlike [`draw_bgr888_dma_fit`] nothing reaches the screen here:
/// the caller paints over the picture and the frame's ordinary present
/// shows both together.  No CPU pass over the source or the picture.
///
/// The destination rows are cleaned and dropped from the D-cache first:
/// lines the CPU wrote there earlier (the last frame's drawing) would be
/// written back over RGA2's pixels later, and would be read stale by a
/// tint.  False when RGA2 is not there, the buffer is above 4 GiB (RGA2
/// addresses are 32-bit), or the geometry is outside what RGA2 takes; the
/// caller then scales on the CPU.  BOARD-UNVERIFIED.
#[allow(unused_variables)]
pub fn blit_bgr888_dma_into_pixels(
    src_phys: usize,
    src_stride: usize,
    r: &crate::kernel::img_ops::FitRect,
) -> bool {
    #[cfg(all(feature = "rga-2d", target_os = "none"))]
    {
        let mut done = false;
        DISPLAYS.with_display_mut(active(), |state| {
            if state.virtio_gpu_active || state.secondary_out {
                return;
            }
            let (mw, mh) = (state.mode_width, state.mode_height);
            if r.w == 0 || r.h == 0 || r.x + r.w > mw || r.y + r.h > mh {
                return;
            }
            let buf = state.pixels_mut();
            if buf.len() < mw.saturating_mul(mh) {
                return;
            }
            let base = buf.as_ptr() as usize;
            let stride = mw * 4;
            if base % 4 != 0 || base.saturating_add(stride * mh) > 0x1_0000_0000 {
                return;
            }
            crate::arch::aarch64::flush_data_cache_range(
                base + r.y * stride,
                base + (r.y + r.h) * stride,
            );
            if !crate::drivers::rga_rk3588::bgr888_dma_scale_blit(
                src_phys + r.sy * src_stride + r.sx * 3,
                src_stride,
                r.sw as u32,
                r.sh as u32,
                base,
                stride,
                r.x as u32,
                r.y as u32,
                r.w as u32,
                r.h as u32,
            ) {
                return;
            }
            state.frames_rendered = state.frames_rendered.saturating_add(1);
            mark_dirty_rows(r.y, r.h);
            done = true;
        });
        done
    }
    #[cfg(not(all(feature = "rga-2d", target_os = "none")))]
    false
}

/// Draw a packed R,G,B `w` x `h` frame into screen rectangle `r`
/// (`img_ops::fit_rect`, 2026-12-17 `camera fit`): RGA2 when it takes the
/// geometry, else a CPU nearest-neighbour loop. Without the direct
/// framebuffer (software display) the crop and offset are not applied:
/// the whole frame is scaled to `r.w` x `r.h` at the origin.
pub fn draw_rgb_frame_fit(data: &[u8], w: usize, h: usize, r: &crate::kernel::img_ops::FitRect) {
    if w == 0 || h == 0 || r.w == 0 || r.h == 0 || data.len() < w * h * 3 {
        return;
    }
    if r.sx + r.sw > w || r.sy + r.sh > h {
        return;
    }
    let mut handled = false;
    DISPLAYS.with_display_mut(active(), |state| {
        if !use_direct_handoff_fb(state) {
            return;
        }
        let fb = state.handoff.unwrap();
        let fb_size = fb.stride * fb.height;
        if fb_size == 0 || fb_size > fb.size || handoff_bpp(fb.format) != 4 {
            return;
        }
        if r.x + r.w > state.mode_width || r.y + r.h > state.mode_height {
            return;
        }
        handled = true;
        let off = (r.sy * w + r.sx) * 3;
        // The hidden flip buffer inside a video loop, else the scanned one.
        let hidden = video_flip_target(state, fb.stride, (r.x, r.y, r.w, r.h));
        let fb_base = hidden.unwrap_or(fb.base);
        #[cfg(all(feature = "rga-2d", target_os = "none"))]
        {
            let src = data[off..].as_ptr() as usize;
            // RGA2 addresses are 32-bit: a frame held above 4 GiB (device
            // Python's `imshow(fit=...)` hands its own buffer here since
            // 2026-12-17) takes the CPU loop below.
            let src_end = data.as_ptr() as usize + w * h * 3;
            if (w * 3) % 4 == 0
                && src % 4 == 0
                && src_end <= 0x1_0000_0000
                && crate::drivers::rga_rk3588::geometry_ok(
                    r.sw as u32,
                    r.sh as u32,
                    r.w as u32,
                    r.h as u32,
                )
                && crate::drivers::rga_rk3588::convert_blit(
                    crate::drivers::rga_rk3588::RGA2_SRC_INFO_RGB888,
                    crate::drivers::rga_rk3588::RGA2_DST_INFO_XRGB8888,
                    src,
                    w * 3,
                    r.sw as u32,
                    r.sh as u32,
                    fb_base,
                    fb.stride,
                    r.x as u32,
                    r.y as u32,
                    r.w as u32,
                    r.h as u32,
                )
            {
                video_flip_commit(state, hidden);
                state.frames_rendered = state.frames_rendered.saturating_add(1);
                state.last_flush_ok = true;
                let defer = unsafe { DEFER_SCANOUT_FLUSH };
                if !defer && state.virtio_gpu_active && !state.batch_active {
                    let _ = display_virtio_gpu::flush_scanout(active());
                }
                return;
            }
        }
        let base = fb_base as *mut u32;
        let stride_px = fb.stride / 4;
        for dy in 0..r.h {
            let sy = r.sy + dy * r.sh / r.h;
            let srow = (sy * w + r.sx) * 3;
            let drow = (r.y + dy) * stride_px + r.x;
            for dx in 0..r.w {
                let si = srow + (dx * r.sw / r.w) * 3;
                let pixel = 0xFF00_0000
                    | (u32::from(data[si]) << 16)
                    | (u32::from(data[si + 1]) << 8)
                    | u32::from(data[si + 2]);
                // Safety: r lies inside the mode (checked above), which lies
                // inside the handoff FB (fb_size check).
                unsafe { core::ptr::write_volatile(base.add(drow + dx), pixel) };
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        state.last_flush_ok = true;
        // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
        let defer = unsafe { DEFER_SCANOUT_FLUSH };
        if hidden.is_some() {
            // The flush must precede the flip (never under `defer`: the
            // chain is not live then).
            let a = fb_base + r.y * fb.stride;
            crate::arch::aarch64::flush_data_cache_range(a, a + r.h * fb.stride);
            video_flip_commit(state, hidden);
        } else if defer {
            mark_dirty_rows(r.y, r.h);
        } else {
            let a = fb.base + r.y * fb.stride;
            crate::arch::aarch64::flush_data_cache_range(a, a + r.h * fb.stride);
            if state.virtio_gpu_active && !state.batch_active {
                let _ = display_virtio_gpu::flush_scanout(active());
            }
        }
    });
    if !handled {
        draw_rgb_buffer_scaled(w, h, r.w, r.h, data);
    }
}

/// Blit an RGB888 source buffer to the framebuffer with nearest-neighbor
/// upscaling to fill `dst_w × dst_h` pixels on screen.
/// `src_w, src_h` are the dimensions of `data`, `dst_w, dst_h` the output.
pub fn draw_rgb_buffer_scaled(src_w: usize, src_h: usize, dst_w: usize, dst_h: usize, data: &[u8]) {
    // Pre-compute source X offsets (byte offset into src row for each dst column).
    // Avoids per-pixel integer division in the inner loop.
    // Stack-allocate for common sizes up to 4K, heap-allocate for very wide displays.
    const INLINE_COLS: usize = 3840;

    // Pre-compute source Y row base offsets (byte offset into src data for each dst row).
    // Eliminates per-row integer division.
    const INLINE_ROWS: usize = 2160;

    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }
    // Fast path: no scaling needed
    if src_w == dst_w && src_h == dst_h {
        draw_rgb_buffer(0, 0, src_w, src_h, data);
        return;
    }

    let mut col_map_inline = [0u32; INLINE_COLS];
    let col_map: &[u32] = if dst_w <= INLINE_COLS {
        for (dx, item) in col_map_inline.iter_mut().enumerate().take(dst_w) {
            (*item) = ((dx * src_w / dst_w) * 3) as u32;
        }
        &col_map_inline[..dst_w]
    } else {
        // Fallback: compute inline per-pixel (rare path)
        &col_map_inline[..0]
    };

    let mut row_map_inline = [0u32; INLINE_ROWS];
    let row_map: &[u32] = if dst_h <= INLINE_ROWS {
        for (dy, item) in row_map_inline.iter_mut().enumerate().take(dst_h) {
            let sy = dy * src_h / dst_h;
            (*item) = (sy * src_w * 3) as u32;
        }
        &row_map_inline[..dst_h]
    } else {
        &row_map_inline[..0]
    };

    DISPLAYS.with_display_mut(active(), |state| {
        let draw_w = dst_w.min(state.mode_width);
        let draw_h = dst_h.min(state.mode_height);

        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            let bpp = handoff_bpp(fb.format);
            let fb_size = fb.stride * fb.height;
            if fb_size == 0 || fb_size > fb.size || bpp != 4 {
                return;
            }

            // RGA2 scales and converts in one DMA pass (2026-12-07); the
            // CPU loop below stays as the fallback for any refusal.
            #[cfg(feature = "rga-2d")]
            if draw_w == dst_w && draw_h == dst_h {
                let scaled = crate::drivers::rga_rk3588::rgb888_scale_blit(
                    data,
                    src_w * 3,
                    src_w as u32,
                    src_h as u32,
                    fb.base,
                    fb.stride,
                    dst_w as u32,
                    dst_h as u32,
                );
                if scaled {
                    state.frames_rendered = state.frames_rendered.saturating_add(1);
                    state.last_flush_ok = true;
                    let defer = unsafe { DEFER_SCANOUT_FLUSH };
                    if !defer && state.virtio_gpu_active && !state.batch_active {
                        let _ = display_virtio_gpu::flush_scanout(active());
                    }
                    return;
                }
            }

            let base = fb.base as *mut u32;
            let stride_px = fb.stride / 4;

            for dy in 0..draw_h {
                let dst_row = dy * stride_px;
                let src_row_base = if row_map.is_empty() {
                    (dy * src_h / dst_h) * src_w * 3
                } else {
                    row_map[dy] as usize
                };
                if col_map.is_empty() {
                    for dx in 0..draw_w {
                        let sx = dx * src_w / dst_w;
                        let si = src_row_base + sx * 3;
                        if si + 2 >= data.len() {
                            break;
                        }
                        let pixel = 0xFF00_0000
                            | (u32::from(data[si]) << 16)
                            | (u32::from(data[si + 1]) << 8)
                            | u32::from(data[si + 2]);
                        // Safety: dst_row + dx stays inside the FB row (draw_w clamped above).
                        unsafe {
                            core::ptr::write_volatile(base.add(dst_row + dx), pixel);
                        }
                    }
                } else {
                    for (dx, item) in col_map.iter().enumerate().take(draw_w) {
                        let si = src_row_base + (*item) as usize;
                        if si + 2 >= data.len() {
                            break;
                        }
                        let pixel = 0xFF00_0000
                            | (u32::from(data[si]) << 16)
                            | (u32::from(data[si + 1]) << 8)
                            | u32::from(data[si + 2]);
                        // Safety: dst_row + dx stays inside the FB row (draw_w clamped above).
                        unsafe {
                            core::ptr::write_volatile(base.add(dst_row + dx), pixel);
                        }
                    }
                }
            }

            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            // Skip the expensive DMA scanout transfer when the caller has
            // requested deferred flushing (camstream rate-limits to 60Hz).
            // In deferred mode, flush_scanout_now() will handle both the cache
            // maintenance and the DMA handoff.
            // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
            let defer = unsafe { DEFER_SCANOUT_FLUSH };
            if defer {
                mark_dirty_rows(0, draw_h);
            } else {
                // Flush only the rows actually written (0..draw_h).
                let dirty_start = fb.base;
                let dirty_end = fb.base + draw_h * fb.stride;
                crate::arch::aarch64::flush_data_cache_range(dirty_start, dirty_end);
                if state.virtio_gpu_active && !state.batch_active {
                    let _ = display_virtio_gpu::flush_scanout(active());
                }
            }
            return;
        }

        // Software buffer fallback with scaling
        let pixels = state.pixels_mut();
        let mode_w = state.mode_width;
        for dy in 0..draw_h {
            let dst_row = dy * mode_w;
            let src_row_base = if row_map.is_empty() {
                (dy * src_h / dst_h) * src_w * 3
            } else {
                row_map[dy] as usize
            };
            if col_map.is_empty() {
                for dx in 0..draw_w {
                    let sx = dx * src_w / dst_w;
                    let si = src_row_base + sx * 3;
                    if si + 2 >= data.len() {
                        break;
                    }
                    pixels[dst_row + dx] = 0xFF00_0000
                        | (u32::from(data[si]) << 16)
                        | (u32::from(data[si + 1]) << 8)
                        | u32::from(data[si + 2]);
                }
            } else {
                for dx in 0..draw_w {
                    let si = src_row_base + col_map[dx] as usize;
                    if si + 2 >= data.len() {
                        break;
                    }
                    pixels[dst_row + dx] = 0xFF00_0000
                        | (u32::from(data[si]) << 16)
                        | (u32::from(data[si + 1]) << 8)
                        | u32::from(data[si + 2]);
                }
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
        }
    });
}

/// Scaled blit of a packed ARGB (0xFFRRGGBB) u32 buffer into the framebuffer.
/// Avoids the per-pixel RGB→ARGB conversion of `draw_rgb_buffer_scaled`.
pub fn draw_argb_buffer_scaled(
    src_w: usize,
    src_h: usize,
    dst_w: usize,
    dst_h: usize,
    data: &[u32],
) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return;
    }

    // Fixed-point 16.16 scale factors for bilinear interpolation.
    let x_ratio = ((src_w.saturating_sub(1)) << 16) / dst_w.max(1);
    let y_ratio = ((src_h.saturating_sub(1)) << 16) / dst_h.max(1);

    DISPLAYS.with_display_mut(active(), |state| {
        let draw_w = dst_w.min(state.mode_width);
        let draw_h = dst_h.min(state.mode_height);

        if use_direct_handoff_fb(state) {
            let fb = state.handoff.unwrap();
            let bpp = handoff_bpp(fb.format);
            let fb_size = fb.stride * fb.height;
            if fb_size == 0 || fb_size > fb.size || bpp != 4 {
                return;
            }

            let base = fb.base as *mut u32;
            let stride_px = fb.stride / 4;

            for dy in 0..draw_h {
                let dst_off = dy * stride_px;
                let y_fp = dy * y_ratio;
                let sy = y_fp >> 16;
                let y_frac = (y_fp & 0xFFFF) as u32;
                let sy0 = sy.min(src_h - 1);
                let sy1 = (sy + 1).min(src_h - 1);
                let row0_off = sy0 * src_w;
                let row1_off = sy1 * src_w;
                for dx in 0..draw_w {
                    let x_fp = dx * x_ratio;
                    let sx = x_fp >> 16;
                    let x_frac = (x_fp & 0xFFFF) as u32;
                    let sx0 = sx.min(src_w - 1);
                    let sx1 = (sx + 1).min(src_w - 1);
                    let p00 = data[row0_off + sx0];
                    let p10 = data[row0_off + sx1];
                    let p01 = data[row1_off + sx0];
                    let p11 = data[row1_off + sx1];
                    let px = bilerp_argb(p00, p10, p01, p11, x_frac, y_frac);
                    // Safety: dst_off + dx stays inside the FB row (draw geometry clamped above).
                    unsafe {
                        core::ptr::write_volatile(base.add(dst_off + dx), px);
                    }
                }
            }

            state.frames_rendered = state.frames_rendered.saturating_add(1);
            state.last_flush_ok = true;
            // Safety: single-threaded cooperative kernel — display state statics are only touched from the GUI/draw path on the primary core.
            let defer = unsafe { DEFER_SCANOUT_FLUSH };
            if defer {
                mark_dirty_rows(0, draw_h);
            } else {
                let dirty_start = fb.base;
                let dirty_end = fb.base + draw_h * fb.stride;
                crate::arch::aarch64::flush_data_cache_range(dirty_start, dirty_end);
                if state.virtio_gpu_active && !state.batch_active {
                    let _ = display_virtio_gpu::flush_scanout(active());
                }
            }
            return;
        }

        // Software buffer fallback with bilinear scaling
        let pixels = state.pixels_mut();
        let mode_w = state.mode_width;
        for dy in 0..draw_h {
            let dst_off = dy * mode_w;
            let y_fp = dy * y_ratio;
            let sy = y_fp >> 16;
            let y_frac = (y_fp & 0xFFFF) as u32;
            let sy0 = sy.min(src_h - 1);
            let sy1 = (sy + 1).min(src_h - 1);
            let row0_off = sy0 * src_w;
            let row1_off = sy1 * src_w;
            for dx in 0..draw_w {
                let x_fp = dx * x_ratio;
                let sx = x_fp >> 16;
                let x_frac = (x_fp & 0xFFFF) as u32;
                let sx0 = sx.min(src_w - 1);
                let sx1 = (sx + 1).min(src_w - 1);
                let p00 = data[row0_off + sx0];
                let p10 = data[row0_off + sx1];
                let p01 = data[row1_off + sx0];
                let p11 = data[row1_off + sx1];
                pixels[dst_off + dx] = bilerp_argb(p00, p10, p01, p11, x_frac, y_frac);
            }
        }
        state.frames_rendered = state.frames_rendered.saturating_add(1);
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
        }
    });
}

/// Bilinear interpolation of four ARGB u32 pixels.
/// `xf` and `yf` are 0..65535 fixed-point fractional weights.
#[inline]
fn bilerp_argb(p00: u32, p10: u32, p01: u32, p11: u32, xf: u32, yf: u32) -> u32 {
    let b00 = p00.to_le_bytes();
    let b10 = p10.to_le_bytes();
    let b01 = p01.to_le_bytes();
    let b11 = p11.to_le_bytes();
    let ixf = 65536 - xf;
    let iyf = 65536 - yf;
    let mut out = [0u8; 4];
    for i in 0..4 {
        let top = (u32::from(b00[i]) * ixf + u32::from(b10[i]) * xf) >> 16;
        let bot = (u32::from(b01[i]) * ixf + u32::from(b11[i]) * xf) >> 16;
        out[i] = ((top * iyf + bot * yf) >> 16) as u8;
    }
    u32::from_le_bytes(out)
}

/// Fill a gradient with ONLY top corners rounded.
pub fn fill_top_rounded_gradient_v(
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    radius: usize,
    top_argb: u32,
    bot_argb: u32,
) {
    if w == 0 || h == 0 {
        return;
    }
    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x >= mode_w || y >= mode_h {
            return;
        }

        let stride = mode_w;
        let pixels = state.pixels_mut();

        let r = radius.min(w / 2).min(h);

        let tr = ((top_argb >> 16) & 0xFF) as i32;
        let tg = ((top_argb >> 8) & 0xFF) as i32;
        let tb = (top_argb & 0xFF) as i32;
        let br = ((bot_argb >> 16) & 0xFF) as i32;
        let bg = ((bot_argb >> 8) & 0xFF) as i32;
        let bb = (bot_argb & 0xFF) as i32;

        let dw = w.min(mode_w - x);
        let dh = h.min(mode_h - y);
        let steps = (dh as i32).max(1);

        for row in 0..dh {
            let py = row;
            let col = if row == 0 {
                top_argb
            } else {
                let factor = (row as i32 * 256) / steps;
                let c_r = tr + ((br - tr) * factor) / 256;
                let c_g = tg + ((bg - tg) * factor) / 256;
                let c_b = tb + ((bb - tb) * factor) / 256;
                0xFF_00_00_00 | ((c_r as u32) << 16) | ((c_g as u32) << 8) | (c_b as u32)
            };

            // Middle section
            if py >= r {
                fill_pixels_rect_argb(pixels, stride, mode_w, mode_h, x, y + py, dw, 1, col);
            } else {
                let mid_w = dw.saturating_sub(r * 2);
                if mid_w > 0 {
                    fill_pixels_rect_argb(
                        pixels,
                        stride,
                        mode_w,
                        mode_h,
                        x + r,
                        y + py,
                        mid_w,
                        1,
                        col,
                    );
                }
            }
        }

        // Corners
        if r > 0 {
            let r_fp = (r as i64) * 256;
            let r_sq = r_fp * r_fp;
            let samples = [64i64, 192i64];

            for py in 0..r {
                let row = py;
                let col = if row == 0 {
                    top_argb
                } else {
                    let factor = (row as i32 * 256) / steps;
                    let c_r = tr + ((br - tr) * factor) / 256;
                    let c_g = tg + ((bg - tg) * factor) / 256;
                    let c_b = tb + ((bb - tb) * factor) / 256;
                    0xFF_00_00_00 | ((c_r as u32) << 16) | ((c_g as u32) << 8) | (c_b as u32)
                };

                for px in 0..r {
                    let mut tl_hits = 0u8;
                    let mut tr_hits = 0u8;
                    for sy in samples {
                        for sx in samples {
                            let lx = (px as i64) * 256 + sx;
                            let ly = (py as i64) * 256 + sy;

                            let tl_dx = r_fp - lx;
                            let tl_dy = r_fp - ly;
                            if tl_dx * tl_dx + tl_dy * tl_dy <= r_sq {
                                tl_hits += 1;
                            }

                            let tr_dx = lx;
                            let tr_dy = r_fp - ly;
                            if tr_dx * tr_dx + tr_dy * tr_dy <= r_sq {
                                tr_hits += 1;
                            }
                        }
                    }

                    let coverage = |hits: u8| -> u8 {
                        match hits {
                            0 => 0,
                            1 => 64,
                            2 => 128,
                            3 => 191,
                            _ => 255,
                        }
                    };

                    let tl_cov = coverage(tl_hits);
                    if tl_cov > 0 {
                        blend_pixel_coverage(
                            pixels,
                            stride,
                            mode_w,
                            mode_h,
                            x + px,
                            y + py,
                            col,
                            tl_cov,
                        );
                    }
                    let tr_cov = coverage(tr_hits);
                    if tr_cov > 0 {
                        blend_pixel_coverage(
                            pixels,
                            stride,
                            mode_w,
                            mode_h,
                            x + w - r + px,
                            y + py,
                            col,
                            tr_cov,
                        );
                    }
                }
            }
        }

        state.frames_rendered = state.frames_rendered.saturating_add(1);
        mark_dirty_rows(y, (y + h).min(mode_h - y));
        if !state.batch_active {
            state.last_flush_ok = flush_outputs(active(), state);
            if state.last_flush_ok {
                state.frames_flushed = state.frames_flushed.saturating_add(1);
            }
        }
    });
}

pub fn fill_bottom_rounded_rect(x: usize, y: usize, w: usize, h: usize, radius: usize, argb: u32) {
    if w == 0 || h == 0 || argb & 0xFF_00_00_00 == 0 {
        return;
    }
    DISPLAYS.with_display_mut(active(), |state| {
        let mode_w = state.mode_width;
        let mode_h = state.mode_height;
        if x >= mode_w || y >= mode_h {
            return;
        }

        let stride = mode_w;
        let pixels = state.pixels_mut();

        let r = radius.min(w / 2).min(h);
        let dw = w.min(mode_w - x);
        let dh = h.min(mode_h - y);

        // Body above bottom corners
        if dh > r {
            fill_pixels_rect_argb(pixels, stride, mode_w, mode_h, x, y, dw, dh - r, argb);
        }

        // Bottom Corners
        if r > 0 && dh > r {
            let r_fp = (r as i64) * 256;
            let r_sq = r_fp * r_fp;
            let samples = [64i64, 192i64];

            for py in (dh - r)..dh {
                let cy = r as i64 - (dh - py) as i64;
                let cy_fp = cy * 256;
                let cy_sq = cy_fp * cy_fp;
                let _ = r_sq - cy_sq;

                // find coverage
                let mut lx = 0;
                while lx < r {
                    let mut hits = 0;
                    for sy in &samples {
                        let dy = cy_fp + sy;
                        let d_sq = dy * dy;
                        for sx in &samples {
                            let dx = ((r - 1 - lx) as i64 * 256) + sx;
                            if d_sq + dx * dx <= r_sq {
                                hits += 1;
                            }
                        }
                    }
                    if hits == 4 {
                        break;
                    }
                    let cov = (hits * 64) as u8;
                    if cov > 0 {
                        blend_pixel_coverage(
                            pixels,
                            stride,
                            mode_w,
                            mode_h,
                            x + lx,
                            y + py,
                            argb,
                            cov,
                        );
                        blend_pixel_coverage(
                            pixels,
                            stride,
                            mode_w,
                            mode_h,
                            x + w - 1 - lx,
                            y + py,
                            argb,
                            cov,
                        );
                    }
                    lx += 1;
                }

                let mid_w = dw.saturating_sub(lx * 2);
                if mid_w > 0 {
                    fill_pixels_rect_argb(
                        pixels,
                        stride,
                        mode_w,
                        mode_h,
                        x + lx,
                        y + py,
                        mid_w,
                        1,
                        argb,
                    );
                }
            }
        }
    });
}

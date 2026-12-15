//! Drawing the textured `view3d` models (2026-12-13): the glue between the
//! pure renderer (`ui_view3d::prepare` / `Prepared::records_rows`), the
//! colour definition (`view3d_shade`) and the display.
//!
//! Why a module of its own: the per-pixel texture path spent 84 ms on a
//! 1000x396 colon frame (host, one core) and handed `fill_rect` one call per
//! pixel run.  A frame is now
//!
//! 1. `prepare` - project and light the model once (serial, small);
//! 2. records - visibility, one two-word record per pixel;
//! 3. shade - records + baked atlas -> ARGB (`shade_record`);
//! 4. write - whole rows into the display's pixel buffer with one
//!    display borrow (`vga::write_rows`).
//!
//! Steps 2 and 3 run as bands of `BAND_ROWS` rows on the `llm_workers` pool
//! (any split gives the serial bytes - host test
//! `row_split_gives_the_same_records`); when the pool refuses (busy with
//! inference, or a single-core build such as every QEMU/HVF image) the same
//! rows run serially.  They are two dispatches, not one, so the frame time
//! splits into visibility and shading: that split decides whether shading
//! moves to the Mali compute path (spec
//! `docs/superpowers/specs/2026-12-13-view3d-gpu-shading-design.md`, B6).
//!
//! The baked models and the two frame buffers live in one cache for the
//! life of the boot: baking the colon is about a million texture
//! evaluations, and reopening a window must not pay it again.  GUI thread
//! only; the lock is `try_lock` and a contended frame is simply not drawn
//! by this path (the caller falls back to the flat span path).
//!
//! Stage B (same day): on a board with the Mali compute path, step 3 can
//! run on the GPU and write the box straight into the GUI compose buffer
//! (`glaccel::shade_view3d`; the records then live in a fixed low-DRAM
//! range the GPU maps).  It is used only after the GPU shaded the 64x64
//! self-check block (`view3d_shade::selfcheck_block`) to exactly the
//! colours `shade_record` gives - checked at the first textured frame
//! after the operator typed `gpu view3d on`; every boot starts with it OFF
//! until board gate G1 passes - and it is dropped at the first failed submit
//! (`view3d_shade::GpuGate`).  Any frame the GPU does not take is shaded on
//! the CPU from the same records, so the picture never depends on it.
//! Visibility stays on the CPU: this is not hardware 3D.
//!
//! Board-untested: the pool speed-up, the GPU path and every number below
//! are unmeasured on the 5B (gate
//! `docs/evidence/board/2026-12-13-view3d-gpu-g1.md`).

use alloc::vec::Vec;
use spin::Mutex;

use super::glaccel;
use super::ui_view3d::{self, Prepared, Surface, Textured, Unbaked, View};
use super::view3d_shade::{box_fits, selfcheck_block, shade_record, Atlas, GpuGate};

/// Rows per worker-pool tile: small enough that four A76 and four A55 cores
/// finish together, large enough that a tile is worth a claim.
const BAND_ROWS: usize = 16;

struct Cache {
    models: Vec<(&'static str, Textured)>,
    records: Vec<[u32; 2]>,
    pixels: Vec<u32>,
    /// The model whose atlas is in the GPU's atlas range (the self-check
    /// and every other model overwrite it).
    gpu_atlas: Option<&'static str>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache {
    models: Vec::new(),
    records: Vec::new(),
    pixels: Vec::new(),
    gpu_atlas: None,
});

/// Whether the GPU shades (rule in `view3d_shade::GpuGate`).  Its own lock
/// so the console switch never waits for a frame.
static GATE: Mutex<GpuGate> = Mutex::new(GpuGate::new());

/// The gate's word for the status line (`on`, `unchecked`, `mismatch`, ...).
pub fn gpu_word() -> &'static str {
    GATE.try_lock().map_or("busy", |g| g.word())
}

/// Operator switch (`gpu view3d on|off`, RAM-only).  `on` clears a latched
/// failure and the self-check runs again at the next textured frame.  False
/// when a frame holds the gate right now (try again).
pub fn set_gpu(on: bool) -> bool {
    let Some(mut g) = GATE.try_lock() else {
        return false;
    };
    g.set(on);
    if on {
        glaccel::view3d_reset();
    }
    true
}

/// Counters and the last frame's times, for `gpu view3d status`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Stats {
    /// Frames shaded on the CPU / frames shaded on the GPU / frames whose
    /// visibility rows ran on the worker pool.
    pub frames_cpu: u64,
    pub frames_gpu: u64,
    pub frames_pooled: u64,
    /// Armed frames the GPU did not take, and the last reason.
    pub gpu_refused: u64,
    pub gpu_refusal: &'static str,
    /// Last frame: box and microseconds per step.
    pub w: u32,
    pub h: u32,
    pub prepare_us: u32,
    pub records_us: u32,
    pub shade_us: u32,
    pub write_us: u32,
    /// Microseconds the last model bake took (once per model per boot).
    pub bake_us: u32,
}

static STATS: Mutex<Stats> = Mutex::new(Stats {
    frames_cpu: 0,
    frames_gpu: 0,
    frames_pooled: 0,
    gpu_refused: 0,
    gpu_refusal: "none",
    w: 0,
    h: 0,
    prepare_us: 0,
    records_us: 0,
    shade_us: 0,
    write_us: 0,
    bake_us: 0,
});

pub fn stats() -> Stats {
    *STATS.lock()
}

fn now_us() -> u64 {
    let f = crate::arch::aarch64::counter_frequency_hz().max(1);
    (u128::from(crate::arch::aarch64::counter_value()) * 1_000_000 / u128::from(f)) as u64
}

fn since(t0: u64) -> u32 {
    u32::try_from(now_us().saturating_sub(t0)).unwrap_or(u32::MAX)
}

/// One frame's shared state for the band workers.  The two buffers are
/// raw addresses: bands write disjoint row ranges of them.
struct Frame<'a> {
    prep: &'a Prepared,
    atlas: &'a Atlas,
    records: usize,
    pixels: usize,
    w: usize,
    h: usize,
}

// SAFETY: `Prepared` and `Atlas` are plain data read by every band; the two
// addresses are only ever turned into disjoint row slices.
unsafe impl Sync for Frame<'_> {}

impl Frame<'_> {
    fn rows(&self, tile: usize) -> Option<(usize, usize)> {
        let y0 = tile * BAND_ROWS;
        let y1 = (y0 + BAND_ROWS).min(self.h);
        (y0 < y1).then_some((y0, y1))
    }
}

/// Rows `y0..y1` of a `w`-wide buffer at address `base`.
///
/// SAFETY: the caller owns a buffer of at least `y1 * w` elements at `base`
/// for the lifetime it picks, and no other live slice covers these rows
/// (the band workers take disjoint row ranges).
unsafe fn rows_mut<'a, T>(base: usize, w: usize, y0: usize, y1: usize) -> &'a mut [T] {
    core::slice::from_raw_parts_mut((base as *mut T).add(y0 * w), (y1 - y0) * w)
}

fn records_band(f: &Frame, tile: usize) {
    if let Some((y0, y1)) = f.rows(tile) {
        // SAFETY: `draw` holds the cache lock (and so both buffers, `w * h`
        // elements each) for the whole dispatch; tiles are disjoint rows.
        let out = unsafe { rows_mut::<[u32; 2]>(f.records, f.w, y0, y1) };
        f.prep.records_rows(
            i32::try_from(y0).unwrap_or(0),
            i32::try_from(y1).unwrap_or(0),
            out,
        );
    }
}

fn shade_band(f: &Frame, tile: usize) {
    if let Some((y0, y1)) = f.rows(tile) {
        // SAFETY: as `records_band`; the records of these rows were written
        // by the dispatch before this one and are only read here.
        let (rec, px) = unsafe {
            (
                rows_mut::<[u32; 2]>(f.records, f.w, y0, y1),
                rows_mut::<u32>(f.pixels, f.w, y0, y1),
            )
        };
        ui_view3d::shade_rows(f.atlas, rec, px);
    }
}

/// One model bake's shared state for the band workers (rows of the atlas).
struct Bake<'a> {
    model: &'a Unbaked,
    acc: usize,
    seen: usize,
    w: usize,
    h: usize,
}

// SAFETY: `Unbaked` is plain data plus a `fn`; the two addresses are only
// ever turned into disjoint row slices.
unsafe impl Sync for Bake<'_> {}

fn bake_band(b: &Bake, tile: usize) {
    let y0 = tile * BAND_ROWS;
    let y1 = (y0 + BAND_ROWS).min(b.h);
    if y0 >= y1 {
        return;
    }
    // SAFETY: `bake` owns both buffers (`w * h` elements) for the whole
    // dispatch and tiles are disjoint row ranges.
    let (acc, seen) = unsafe {
        (
            rows_mut::<u32>(b.acc, b.w, y0, y1),
            rows_mut::<u8>(b.seen, b.w, y0, y1),
        )
    };
    b.model.bake_rows(
        u32::try_from(y0).unwrap_or(0),
        u32::try_from(y1).unwrap_or(0),
        acc,
        seen,
    );
}

/// Bake model `name`: four texture evaluations per texel (about four
/// million for the colon; 0.9 s serial on the development host), in row
/// bands on the pool when it takes the work.  Once per model per boot.
fn bake(name: &str) -> Option<Textured> {
    let model = ui_view3d::unbaked(name)?;
    let (w, h) = (
        usize::try_from(model.w).ok()?,
        usize::try_from(model.h).ok()?,
    );
    let (mut acc, mut seen) = (Vec::new(), Vec::new());
    if acc.try_reserve_exact(w * h).is_err() || seen.try_reserve_exact(w * h).is_err() {
        return None;
    }
    acc.resize(w * h, 0u32);
    seen.resize(w * h, 0u8);
    let b = Bake {
        model: &model,
        acc: acc.as_mut_ptr() as usize,
        seen: seen.as_mut_ptr() as usize,
        w,
        h,
    };
    let tiles = h.div_ceil(BAND_ROWS);
    if crate::kernel::llm_workers::parallel_for_each(tiles, 1, 2, &b, bake_band).is_err() {
        model.bake_rows(0, model.h, &mut acc, &mut seen);
    }
    model.finish(&acc, &seen)
}

/// Run `band` over every tile of the frame: on the pool when it takes the
/// work, else here, tile after tile.  True when the pool ran it.
fn run(f: &Frame, band: fn(&Frame, usize)) -> bool {
    let tiles = f.h.div_ceil(BAND_ROWS);
    if crate::kernel::llm_workers::parallel_for_each(tiles, 1, 2, f, band).is_ok() {
        return true;
    }
    for tile in 0..tiles {
        band(f, tile);
    }
    false
}

/// The self-check: the GPU shades the first 61x64 records of the fixed
/// block (a width that leaves three guarded-off threads per row), every
/// colour must equal `shade_record` and the pixels after the box must still
/// be zero.  `Err` carries the gate's reason word;
/// `no-context` / `no-buffers` mean "could not run yet".
fn selfcheck(buf: &glaccel::View3dBuffers) -> Result<(), &'static str> {
    use super::view3d_shade::{SELFCHECK_H, SELFCHECK_SPILL, SELFCHECK_W};
    let (atlas, atlas_w, mut records) = selfcheck_block();
    let n = SELFCHECK_W * SELFCHECK_H;
    if records.len() < n {
        return Err("no-buffers");
    }
    records.truncate(n);
    let (cw, ch) = (
        u32::try_from(SELFCHECK_W).unwrap_or(0),
        u32::try_from(SELFCHECK_H).unwrap_or(0),
    );
    let Ok(texels) = u32::try_from(atlas.len()) else {
        return Err("no-buffers");
    };
    if atlas.len() > buf.atlas_cap || n * 12 + SELFCHECK_SPILL * 4 > buf.record_cap * 8 {
        return Err("no-buffers");
    }
    // SAFETY: `buf` names two live ranges of at least `atlas_cap` texels and
    // `record_cap` records (glaccel owns them for the boot); only this
    // thread writes them, and no GPU job is running.
    unsafe {
        core::ptr::copy_nonoverlapping(atlas.as_ptr(), buf.atlas, atlas.len());
        core::ptr::copy_nonoverlapping(records.as_ptr(), buf.records, n);
    }
    glaccel::view3d_atlas_written(atlas.len());
    let Some(out) = glaccel::shade_view3d_selfcheck(cw, ch, atlas_w, texels) else {
        return Err(match glaccel::view3d_last_refusal() {
            "no-context" => "no-context",
            "no-buffers" => "no-buffers",
            _ => "submit",
        });
    };
    if out.len() != n + SELFCHECK_SPILL {
        return Err("mismatch");
    }
    let (colours, spill) = out.split_at(n);
    if spill.iter().any(|&p| p != 0) {
        // A thread past the right edge wrote: the guards do not hold here.
        return Err("spill");
    }
    let same = colours
        .iter()
        .zip(&records)
        .all(|(got, r)| *got == shade_record(&atlas, atlas_w, *r));
    if same {
        Ok(())
    } else {
        Err("mismatch")
    }
}

/// The GPU's buffers for this frame when the GPU may shade it: the gate is
/// armed (running the self-check first when it is due), the box and the
/// model's atlas fit the ranges, and the atlas is the one loaded.
fn gpu_target(cache: &mut Cache, at: usize, n: usize) -> Option<glaccel::View3dBuffers> {
    if !glaccel::view3d_supported() {
        return None;
    }
    let mut gate = GATE.try_lock()?;
    if !gate.armed() && !gate.wants_check() {
        return None;
    }
    let buf = glaccel::view3d_buffers();
    if gate.wants_check() {
        let result = match buf.as_ref() {
            Some(b) => selfcheck(b),
            None => Err("no-buffers"),
        };
        // The check used the atlas range.
        cache.gpu_atlas = None;
        if gate.checked(result) {
            crate::kernel::console_log::status_note(match result {
                Ok(()) => "view3d: GPU shading on (self-check block matches the CPU bit for bit)",
                Err("mismatch") => {
                    "view3d: GPU shading OFF for this boot: self-check block differs from the CPU"
                }
                Err("spill") => {
                    "view3d: GPU shading OFF for this boot: self-check wrote outside its box"
                }
                Err("no-context" | "no-buffers") => {
                    "view3d: GPU shading waiting (no present context or buffers yet); CPU shading"
                }
                Err(_) => "view3d: GPU shading OFF for this boot: self-check submit failed",
            });
        }
    }
    if !gate.armed() {
        return None;
    }
    let buf = buf?;
    let (name, model) = (cache.models[at].0, &cache.models[at].1);
    let texels = &model.atlas.texels;
    if n > buf.record_cap || texels.len() > buf.atlas_cap || u32::try_from(texels.len()).is_err() {
        return None;
    }
    if cache.gpu_atlas != Some(name) {
        // SAFETY: as in `selfcheck`; the length was checked just above.
        unsafe {
            core::ptr::copy_nonoverlapping(texels.as_ptr(), buf.atlas, texels.len());
        }
        glaccel::view3d_atlas_written(texels.len());
        cache.gpu_atlas = Some(name);
    }
    Some(buf)
}

/// Grow `v` to at least `n` elements.  Fallible: a full heap must cost this
/// frame its texture, never fault the kernel from a widget draw.
fn grow<T: Clone>(v: &mut Vec<T>, n: usize, zero: T) -> bool {
    if v.len() < n {
        if v.try_reserve_exact(n - v.len()).is_err() {
            return false;
        }
        v.resize(n, zero);
    }
    true
}

/// Draw builtin model `name` with its generated surface into the box at
/// (`x`, `y`), `w` x `h` display pixels.  False when this path drew nothing
/// (not a textured model, a box `prepare` refuses, an origin off the
/// screen, a contended cache): the caller then draws the model flat.
pub fn draw(
    name: &'static str,
    view: View,
    surface: Surface,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> bool {
    let (Ok(xu), Ok(yu), Ok(wu), Ok(hu)) = (
        usize::try_from(x),
        usize::try_from(y),
        usize::try_from(w),
        usize::try_from(h),
    ) else {
        return false;
    };
    // Bounded buffers (review 2026-12-13): `prepare` takes sides up to
    // 4096, which would be 200 MB held for the boot.
    if !box_fits(wu, hu) {
        return false;
    }
    let Some(mut guard) = CACHE.try_lock() else {
        return false;
    };
    let cache = &mut *guard;
    let mut bake_us = None;
    let at = match cache.models.iter().position(|(n, _)| *n == name) {
        Some(i) => i,
        None => {
            let t0 = now_us();
            let Some(t) = bake(name) else {
                return false;
            };
            bake_us = Some(since(t0));
            cache.models.push((name, t));
            cache.models.len() - 1
        }
    };
    let t0 = now_us();
    let Some(prep) = ui_view3d::prepare(&cache.models[at].1, view, w, h, surface) else {
        return false;
    };
    let prepare_us = since(t0);
    let n = wu * hu;
    // Records go where the shader of this frame reads them: the GPU's fixed
    // range when it may shade, else the heap buffer.
    let gpu = gpu_target(cache, at, n);
    let records = match gpu.as_ref() {
        Some(b) => b.records as usize,
        None => {
            if !grow(&mut cache.records, n, [0, 0]) {
                return false;
            }
            cache.records.as_mut_ptr() as usize
        }
    };
    let model = &cache.models[at].1;
    let mut frame = Frame {
        prep: &prep,
        atlas: &model.atlas,
        records,
        pixels: 0,
        w: wu,
        h: hu,
    };
    let t0 = now_us();
    let pooled = run(&frame, records_band);
    let records_us = since(t0);

    let t0 = now_us();
    let mut on_gpu = false;
    let mut asked = false;
    let mut refusal = None;
    if gpu.is_some() {
        let aw = model.atlas.w;
        if let (Ok(bx), Ok(by), Ok(bw), Ok(bh), Ok(texels)) = (
            u32::try_from(xu),
            u32::try_from(yu),
            u32::try_from(wu),
            u32::try_from(hu),
            u32::try_from(model.atlas.texels.len()),
        ) {
            on_gpu = crate::drivers::vga::shade_rows(yu, hu, |pa, mode_w, mode_h| {
                asked = true;
                match (u32::try_from(mode_w), u32::try_from(mode_h)) {
                    (Ok(mw), Ok(mh)) => {
                        glaccel::shade_view3d(pa, mw, mh, bx, by, bw, bh, aw, texels)
                    }
                    _ => false,
                }
            });
        }
        if !on_gpu {
            // Not this frame (the box leaves the screen, another surface) or
            // never again (a failed submit): the CPU shades it below from
            // the same records.
            // glaccel's word is only about a call that happened: when the
            // rows leave the screen `shade_rows` never asks it.
            let why = if asked {
                glaccel::view3d_last_refusal()
            } else {
                "box"
            };
            refusal = Some(why);
            if GATE.try_lock().is_some_and(|mut g| g.frame_refused(why)) {
                crate::kernel::console_log::status_note(
                    "view3d: GPU shading OFF for this boot: a shade submit failed; CPU shading",
                );
            }
        }
    }
    let mut shade_us = since(t0);
    let mut write_us = 0;
    if !on_gpu {
        if !grow(&mut cache.pixels, n, 0) {
            return false;
        }
        frame.pixels = cache.pixels.as_mut_ptr() as usize;
        let t0 = now_us();
        run(&frame, shade_band);
        shade_us = since(t0);
        let t0 = now_us();
        crate::drivers::vga::write_rows(xu, yu, wu, &cache.pixels[..n]);
        write_us = since(t0);
    }
    if let Some(mut s) = STATS.try_lock() {
        if on_gpu {
            s.frames_gpu += 1;
        } else {
            s.frames_cpu += 1;
        }
        if let Some(why) = refusal {
            s.gpu_refused += 1;
            s.gpu_refusal = why;
        }
        s.frames_pooled += u64::from(pooled);
        (s.w, s.h) = (
            u32::try_from(wu).unwrap_or(0),
            u32::try_from(hu).unwrap_or(0),
        );
        (s.prepare_us, s.records_us, s.shade_us, s.write_us) =
            (prepare_us, records_us, shade_us, write_us);
        if let Some(b) = bake_us {
            s.bake_us = b;
        }
    }
    true
}

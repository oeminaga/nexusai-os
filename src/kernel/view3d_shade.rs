//! `view3d` pixel record, texture atlas and THE colour definition
//! (2026-12-13).
//!
//! Why this leaf exists: the textured `view3d` models (colon, bladder)
//! evaluated a procedural solid texture (about 16 value-noise lookups) for
//! every pixel of every frame, on one core - 84 ms per 1000x396 colon frame
//! on the host, where the spin wants one every 25 ms.  The renderer is now
//! split in two steps:
//!
//! 1. visibility (`ui_view3d::Prepared::records_rows`) writes a two-word
//!    RECORD per pixel;
//! 2. shading turns a record plus a baked texture ATLAS into a colour.
//!
//! `shade_record` below is the one definition of step 2.  The CPU path calls
//! it; the Mali compute shader (`assets/mali/shaders/view3d_shade_cs.vasm`)
//! must equal it bit for bit and is checked against it at first use per boot
//! with the fixed block of `selfcheck_block` (any mismatch latches the GPU
//! path off).  Change the arithmetic here and the shader together, then
//! update `SELFCHECK_SHA256` on purpose.
//!
//! Atlas storage: all levels in one buffer, level 0 first.  Level `l` of an
//! atlas `w` x `h` (powers of two) is `(w >> l) + 1` texels wide and
//! `(h >> l) + 1` rows high: one extra column (a copy of column 0, the
//! texture wraps in u) and one extra row (a copy of the last row, clamped in
//! v), so the right and lower neighbours of every texel a record may name
//! exist and the shader needs no wrap logic.  Levels stop when either side
//! reaches one texel, so `w >> l` is never 0.
//!
//! Pure alloc-only leaf, integer only, never panics on any input.

#![allow(dead_code)]

use alloc::vec::Vec;

/// Most levels an atlas carries (the record has 3 bits for the level).
pub const MAX_LEVELS: usize = 8;

/// A baked texture with its half-size levels.  `w`/`h` are the UNPADDED
/// size of level 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Atlas {
    pub w: u32,
    pub h: u32,
    pub levels: u32,
    pub texels: Vec<u32>,
}

/// Row length (stride) of level `level` of an atlas `atlas_w` wide: the
/// level's width plus the wrap column.  The shader computes exactly this.
pub fn level_stride(atlas_w: u32, level: u32) -> u32 {
    (atlas_w >> level.min(31)) + 1
}

impl Atlas {
    /// Build from the `w * h` texels of level 0 (row-major, 0xRRGGBB; the
    /// top byte is ignored).  `None` unless both sides are powers of two up
    /// to 4096 and the texel count matches.
    pub fn from_level0(w: u32, h: u32, texels: Vec<u32>) -> Option<Atlas> {
        if !w.is_power_of_two() || !h.is_power_of_two() || w > 4096 || h > 4096 {
            return None;
        }
        let (wu, hu) = (w as usize, h as usize);
        if texels.len() != wu * hu {
            return None;
        }
        let mut levels = 1u32;
        while (levels as usize) < MAX_LEVELS && (w >> levels) >= 1 && (h >> levels) >= 1 {
            levels += 1;
        }
        let mut out: Vec<u32> = Vec::new();
        // The unpadded texels of the level being stored.
        let mut cur = texels;
        let (mut cw, mut ch) = (wu, hu);
        for level in 0..levels {
            for y in 0..=ch {
                let row = y.min(ch - 1) * cw;
                out.extend_from_slice(&cur[row..row + cw]);
                out.push(cur[row]);
            }
            if level + 1 == levels {
                break;
            }
            // Box filter: the mean of each 2x2 block, per channel.
            let (nw, nh) = (cw / 2, ch / 2);
            let mut next = Vec::with_capacity(nw * nh);
            for y in 0..nh {
                for x in 0..nw {
                    let at = |dx: usize, dy: usize| cur[(y * 2 + dy) * cw + x * 2 + dx];
                    let four = [at(0, 0), at(1, 0), at(0, 1), at(1, 1)];
                    let mut px = 0u32;
                    for shift in [16u32, 8, 0] {
                        let sum: u32 = four.iter().map(|t| (t >> shift) & 0xFF).sum();
                        px |= (sum >> 2) << shift;
                    }
                    next.push(px);
                }
            }
            cur = next;
            (cw, ch) = (nw, nh);
        }
        Some(Atlas {
            w,
            h,
            levels,
            texels: out,
        })
    }

    /// (width, height) of level `level` without the padding.
    pub fn level_size(&self, level: u32) -> (u32, u32) {
        let l = level.min(self.levels.saturating_sub(1));
        ((self.w >> l).max(1), (self.h >> l).max(1))
    }

    /// Index of the first texel of level `level` in `texels`.
    pub fn level_base(&self, level: u32) -> u32 {
        let mut base = 0u32;
        for l in 0..level.min(self.levels.saturating_sub(1)) {
            let (w, h) = self.level_size(l);
            base += (w + 1) * (h + 1);
        }
        base
    }

    /// Index of texel (`x`, `y`) of level `level`; coordinates are clamped
    /// into the level, so the index always has a right and a lower
    /// neighbour.
    pub fn texel_index(&self, level: u32, x: u32, y: u32) -> u32 {
        let (w, h) = self.level_size(level);
        self.level_base(level) + y.min(h - 1) * (w + 1) + x.min(w - 1)
    }
}

/// One pixel's record, unpacked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record {
    /// Absolute index of the top-left texel in `Atlas::texels`.
    pub texel: u32,
    /// Light level, 0..=1024 (Q10).
    pub light: u32,
    /// Finished highlight term, 0..=255 (see `gloss_add`).
    pub gloss_add: u32,
    /// Blend weights toward the right / lower texel, sixteenths (0..=15).
    pub fx: u32,
    pub fy: u32,
    /// Atlas level, 0..=7.
    pub level: u32,
    pub drawn: bool,
}

// word1, low bit first: drawn 1, level 3, fy 4, fx 4, gloss_add 8, light 11.
const LEVEL_SHIFT: u32 = 1;
const FY_SHIFT: u32 = 4;
const FX_SHIFT: u32 = 8;
const GLOSS_SHIFT: u32 = 12;
const LIGHT_SHIFT: u32 = 20;

/// Pack a record; out-of-range fields are clamped (`light` to 1024).
pub fn pack(r: Record) -> [u32; 2] {
    let w1 = u32::from(r.drawn)
        | (r.level.min(7) << LEVEL_SHIFT)
        | (r.fy.min(15) << FY_SHIFT)
        | (r.fx.min(15) << FX_SHIFT)
        | (r.gloss_add.min(255) << GLOSS_SHIFT)
        | (r.light.min(1024) << LIGHT_SHIFT);
    [r.texel, w1]
}

pub fn unpack(w: [u32; 2]) -> Record {
    Record {
        texel: w[0],
        drawn: w[1] & 1 != 0,
        level: (w[1] >> LEVEL_SHIFT) & 7,
        fy: (w[1] >> FY_SHIFT) & 15,
        fx: (w[1] >> FX_SHIFT) & 15,
        gloss_add: (w[1] >> GLOSS_SHIFT) & 255,
        light: (w[1] >> LIGHT_SHIFT) & 0x7FF,
    }
}

/// The highlight term of a Q10 highlight level: `gloss^32 * 150 / 1024`, a
/// small bright spot on a wet surface.  Computed on the CPU per pixel so the
/// shader needs no power loop.  (The loop `tissue_lit` had until this date.)
pub fn gloss_add(gloss_q10: i64) -> u32 {
    let mut s = gloss_q10.clamp(0, 1024);
    for _ in 0..5 {
        s = (s * s) >> 10;
    }
    u32::try_from(s * 150 / 1024).unwrap_or(0)
}

/// THE colour of a record: 0 when not drawn, else opaque ARGB.
///
/// Per channel, all in u32: the four texels at `texel`, `+1`, `+stride`,
/// `+stride+1` are blended with `fx`/`fy` in sixteenths (one `>> 8` at the
/// end), multiplied by `light` (`>> 10`), the highlight is added, the result
/// is clamped to 255 and its two low bits are cleared (as the per-pixel
/// path did, so near-equal neighbours stay equal).  A texel index outside
/// `atlas` reads as 0 - the visibility step never produces one.
pub fn shade_record(atlas: &[u32], atlas_w: u32, w: [u32; 2]) -> u32 {
    let r = unpack(w);
    if !r.drawn {
        return 0;
    }
    let stride = level_stride(atlas_w, r.level);
    let at = |off: u32| {
        atlas
            .get(r.texel.wrapping_add(off) as usize)
            .copied()
            .unwrap_or(0)
    };
    let (t00, t10, t01, t11) = (at(0), at(1), at(stride), at(stride.wrapping_add(1)));
    let light = r.light.min(1024);
    let mut out = 0xFF00_0000u32;
    for shift in [16u32, 8, 0] {
        let c = |t: u32| (t >> shift) & 0xFF;
        let top = c(t00) * (16 - r.fx) + c(t10) * r.fx;
        let bot = c(t01) * (16 - r.fx) + c(t11) * r.fx;
        let tex = (top * (16 - r.fy) + bot * r.fy) >> 8;
        let v = ((tex * light) >> 10) + r.gloss_add;
        out |= (v.min(255) & 0xFC) << shift;
    }
    out
}

// ── The same steps on the Mali (stage B, 2026-12-13, BOARD-UNTESTED) ───────
//
// `assets/mali/shaders/view3d_shade_cs.vasm` is `shade_record` written with
// the ops the board-proven blit kernel uses.  Line by line (registers as in
// the shader's header):
//
//   step                         register   formula
//   guard                        r15        col < w AND row < h
//   record words                 r26, r27   [rec_base + (row*w + col)*8], +4
//   drawn                        r40        (w1 * 2^31) >> 31        = w1 & 1
//   level                        r41        (w1 * 2^28) >> 29        = (w1 >> 1) & 7
//   fy                           r42        (w1 * 2^24) >> 28        = (w1 >> 4) & 15
//   fx                           r43        (w1 * 2^20) >> 28        = (w1 >> 8) & 15
//   gloss_add                    r44        (w1 * 2^12) >> 24        = (w1 >> 12) & 255
//   light                        r45        min((w1 * 2) >> 21, 1024) = min((w1 >> 20) & 0x7FF, 1024)
//   stride                       r32        (atlas_w >> level) + 1   = level_stride
//   guard                        r15        AND drawn AND texel < atlas_texels
//                                           AND texel + stride + 1 < atlas_texels
//   t00, t10, t01, t11           r28..r31   [atlas_base + (texel + {0, 1, stride, stride+1})*4]
//   16-fx, 16-fy                 r46, r47   f * 0xFFFFFFFF + 16
//   weights                      r0 r2 r4 r6  (16-fx)(16-fy), fx(16-fy), (16-fx)fy, fx*fy
//   channel c of a texel         r16..r22   (t * 2^(24-shift)) >> 24  = (t >> shift) & 0xFF
//   tex                          r16        (c00*w00 + c10*w10 + c01*w01 + c11*w11) >> 8
//   v                            r16        ((tex * light) >> 10) + gloss_add
//   clamp, low bits              r16        v < 256 ? v : 255, then (v >> 2) * 4
//   colour                       r8         ((red*256 + green)*256 + blue) + 0xFF000000
//   store                                   [dst_base + (row*dst_row_pixels + col)*4], or scratch
//
// `tex`: `shade_record` blends the two rows first, `(top*(16-fy) + bot*fy)
// >> 8` with `top = c00*(16-fx) + c10*fx`.  Multiplied out that is the sum of
// the four weighted texels above; nothing is rounded in between, so the two
// forms are the same integer.  The largest value in any step is
// 255 * 256 * 1024 < 2^32.
//
// Two places where the shader does not do what the function does, both
// unreachable from the visibility step: a pixel that is not drawn is not
// stored at all (the function returns 0, which every caller treats as "keep
// what is under it"), and a record whose four texels are not all inside the
// atlas is skipped whole (the function reads 0 for the missing ones) - a
// read outside the mapped atlas would be a GPU page fault.

/// The values patched into the shade shader for one frame.  Addresses are
/// 32-bit GPU addresses (the shader builds each address in one register).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View3dShadeParams {
    /// First record word of the box (two words a pixel, rows of `w`).
    pub rec_base: u32,
    /// First texel of the atlas buffer (all levels).
    pub atlas_base: u32,
    /// Level-0 atlas width in texels.
    pub atlas_w: u32,
    /// The destination pixel of the box's top-left corner.
    pub dst_base: u32,
    /// Destination row length in pixels.
    pub dst_row_pixels: u32,
    pub w: u32,
    pub h: u32,
    /// A small buffer every guarded-off thread reads and writes instead.
    pub scratch: u32,
    /// Texels in the atlas buffer (all levels): the shader's bound.
    pub atlas_texels: u32,
}

/// Sentinel immediates in `view3d_shade_cs.valhallblob`, in the field order
/// of [`View3dShadeParams`].
pub const SHADE_PARAM_SENTINELS: [u32; 9] = [
    0xB5B0_0000,
    0xB5B1_0000,
    0xB5B2_0000,
    0xB5B3_0000,
    0xB5B4_0000,
    0xB5B5_0000,
    0xB5B6_0000,
    0xB5B7_0000,
    0xB5B8_0000,
];

/// Byte offset of each sentinel in a PRISTINE shade shader blob.  `None`
/// when any sentinel is missing or appears twice - a shader that is only
/// partly patched must never run.  The glue calls this once and writes the
/// values at the offsets each frame ([`write_shade_params`]).
pub fn shade_param_offsets(blob: &[u8]) -> Option<[usize; 9]> {
    let mut offs = [0usize; 9];
    for (k, s) in SHADE_PARAM_SENTINELS.iter().enumerate() {
        let le = s.to_le_bytes();
        let mut found = None;
        for (i, w) in blob.windows(4).enumerate() {
            if w == le {
                if found.is_some() {
                    return None;
                }
                found = Some(i);
            }
        }
        offs[k] = found?;
    }
    Some(offs)
}

/// Write `p` at `offs` (from [`shade_param_offsets`] of the same blob).
/// False, and nothing written, when an offset does not fit the blob.
pub fn write_shade_params(blob: &mut [u8], offs: &[usize; 9], p: &View3dShadeParams) -> bool {
    if offs
        .iter()
        .any(|&o| o.checked_add(4).is_none_or(|e| e > blob.len()))
    {
        return false;
    }
    let vals = [
        p.rec_base,
        p.atlas_base,
        p.atlas_w,
        p.dst_base,
        p.dst_row_pixels,
        p.w,
        p.h,
        p.scratch,
        p.atlas_texels,
    ];
    for (o, v) in offs.iter().zip(vals) {
        blob[*o..*o + 4].copy_from_slice(&v.to_le_bytes());
    }
    true
}

/// Patch a pristine shade shader blob.  False (nothing written) when a
/// sentinel is missing or doubled.
pub fn patch_view3d_shade_params(blob: &mut [u8], p: &View3dShadeParams) -> bool {
    match shade_param_offsets(blob) {
        Some(offs) => write_shade_params(blob, &offs, p),
        None => false,
    }
}

/// Most pixels one textured frame may have (1920x1080).  The glue keeps a
/// record and a pixel buffer of the largest box seen for the whole boot
/// (12 bytes a pixel), and stage B's fixed GPU record range has this size;
/// a larger box is not drawn by the textured path.
pub const MAX_FRAME_PIXELS: usize = 1920 * 1080;

/// Whether a `w` x `h` box may be drawn by the textured path.
pub fn box_fits(w: usize, h: usize) -> bool {
    w > 0 && h > 0 && w.checked_mul(h).is_some_and(|n| n <= MAX_FRAME_PIXELS)
}

/// Whether `[va, va + bytes)` is a non-empty range below 4 GiB.  The shade
/// shader builds every address in one 32-bit register, so each range it is
/// given must pass this.
pub fn range_is_32bit(va: u64, bytes: u64) -> bool {
    bytes > 0 && va.checked_add(bytes).is_some_and(|end| end <= 1 << 32)
}

/// Where the GPU writes a `w` x `h` box at (`x`, `y`) of a packed 32-bit
/// surface of `surf_w` x `surf_h` pixels mapped at GPU address `surf_va`:
/// `(address of the box's first pixel, row length in pixels)`.  `None` when
/// the box is empty, over the frame cap ([`box_fits`]), not wholly inside
/// the surface, or the surface is not wholly below 4 GiB - the caller then
/// shades on the CPU, whose write clips.
pub fn view3d_dst(
    surf_w: u32,
    surf_h: u32,
    surf_va: u64,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
) -> Option<(u32, u32)> {
    if !box_fits(w as usize, h as usize) {
        return None;
    }
    if x.checked_add(w)? > surf_w || y.checked_add(h)? > surf_h {
        return None;
    }
    // Up to 2^66 for a hostile size: checked.
    let bytes = (u64::from(surf_w) * u64::from(surf_h)).checked_mul(4)?;
    if !range_is_32bit(surf_va, bytes) {
        return None;
    }
    let first = (u64::from(y) * u64::from(surf_w) + u64::from(x)) * 4;
    Some((u32::try_from(surf_va + first).ok()?, surf_w))
}

/// Destination of the boot self-check: `n` pixels right after the first `n`
/// records of the record range (at `rec_va`, `rec_cap` records long), so the
/// check never writes a visible pixel.  `None` when both do not fit.
pub fn tail_dst(rec_va: u64, rec_cap: usize, n: usize) -> Option<u32> {
    let cap_bytes = u64::try_from(rec_cap).ok()?.checked_mul(8)?;
    let n = u64::try_from(n).ok()?;
    let need = n.checked_mul(12)?;
    if n == 0 || need > cap_bytes || !range_is_32bit(rec_va, cap_bytes) {
        return None;
    }
    u32::try_from(rec_va + n * 8).ok()
}

/// Whether the textured path may shade on the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuState {
    /// The self-check has not run (or could not run yet): CPU shading, and
    /// the next textured frame tries the check.
    Unchecked,
    /// The self-check block came back bit for bit: GPU shading.
    Armed,
    /// The GPU gave a wrong colour or a submit failed: CPU shading until the
    /// operator switches it on again.
    Failed(&'static str),
    /// Off: the state of every boot until the operator types `gpu view3d
    /// on` (the shader has never run on a Mali; board gate G1 decides
    /// whether a later release starts in `Unchecked`).
    Off,
}

/// The rule for [`GpuState`], apart from the hardware (2026-12-13).
///
/// The GPU is used only after it reproduced the self-check block exactly,
/// and only when the operator switched it on, and is dropped for the boot
/// at the first failed submit.  Reasons that
/// say nothing about the GPU - no present context yet, no buffers, a box
/// that leaves the screen - neither arm nor latch.
#[derive(Clone, Copy, Debug)]
pub struct GpuGate {
    state: GpuState,
    /// Why the check could not run last time (for the status line, and so
    /// one reason is reported once).
    waiting: Option<&'static str>,
}

impl Default for GpuGate {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuGate {
    pub const fn new() -> Self {
        Self {
            state: GpuState::Off,
            waiting: None,
        }
    }

    pub fn state(&self) -> GpuState {
        self.state
    }

    pub fn armed(&self) -> bool {
        self.state == GpuState::Armed
    }

    pub fn wants_check(&self) -> bool {
        self.state == GpuState::Unchecked
    }

    /// A reason that is about the moment, not about the GPU.
    fn passing(why: &str) -> bool {
        matches!(why, "no-context" | "no-buffers" | "box" | "surface")
    }

    /// Book the self-check's result.  True when it is news worth one status
    /// line (armed, a failure, or a new reason for waiting).
    pub fn checked(&mut self, result: Result<(), &'static str>) -> bool {
        if self.state != GpuState::Unchecked {
            return false;
        }
        match result {
            Ok(()) => {
                self.state = GpuState::Armed;
                self.waiting = None;
                true
            }
            Err(why) if Self::passing(why) => {
                let news = self.waiting != Some(why);
                self.waiting = Some(why);
                news
            }
            Err(why) => {
                self.state = GpuState::Failed(why);
                self.waiting = None;
                true
            }
        }
    }

    /// An armed frame the GPU did not shade, with the reason.  True when
    /// this latched the GPU off (worth one status line).
    pub fn frame_refused(&mut self, why: &'static str) -> bool {
        // Only the two words that mean "a GPU job failed": any other word,
        // known or not, is about this frame (review 2026-12-13: a stale
        // `none` latched the GPU off for a box past the bottom edge).
        if self.state != GpuState::Armed || !matches!(why, "submit" | "latched") {
            return false;
        }
        self.state = GpuState::Failed("submit");
        true
    }

    /// The operator's switch.  On always asks for the check again.
    pub fn set(&mut self, on: bool) {
        self.state = if on {
            GpuState::Unchecked
        } else {
            GpuState::Off
        };
        self.waiting = None;
    }

    /// One word (or two) for the status line.
    pub fn word(&self) -> &'static str {
        match (self.state, self.waiting) {
            (GpuState::Armed, _) => "on",
            (GpuState::Off, _) => "off",
            (GpuState::Failed(why), _) => why,
            (GpuState::Unchecked, Some("no-context")) => "waiting (no-context)",
            (GpuState::Unchecked, Some("no-buffers")) => "waiting (no-buffers)",
            (GpuState::Unchecked, _) => "unchecked",
        }
    }
}

/// Clip for a whole-row write (`vga::write_rows`): `len` pixels in rows of
/// `w`, placed at (`x`, `y`) in a `mode_w` x `mode_h` mode.  `Some((columns,
/// rows))` to copy from each source row and how many rows; `None` when
/// nothing lands inside the mode.  A trailing part row is dropped.
pub fn clip_rows(
    x: usize,
    y: usize,
    w: usize,
    len: usize,
    mode_w: usize,
    mode_h: usize,
) -> Option<(usize, usize)> {
    if w == 0 || x >= mode_w || y >= mode_h {
        return None;
    }
    let cols = w.min(mode_w - x);
    let rows = (len / w).min(mode_h - y);
    (rows > 0).then_some((cols, rows))
}

/// Side of the square self-check block, in records.
pub const SELFCHECK_SIDE: usize = 64;

/// The box of the block the board shades before arming: the first
/// `SELFCHECK_W * SELFCHECK_H` records as rows of `SELFCHECK_W`.  The width
/// is deliberately no multiple of the workgroup width (8), so threads past
/// the right edge run - and must write nothing - before a real frame does
/// (review 2026-12-13; real boxes almost always have such threads).
pub const SELFCHECK_W: usize = 61;
pub const SELFCHECK_H: usize = 64;

/// Pixels the self-check keeps zero right after its destination and reads
/// back: a thread that escapes the right edge of the last row lands here.
pub const SELFCHECK_SPILL: usize = 8;

/// Word 0 of the shade program's `SHADER_PROGRAM` descriptor: the blit's
/// (type and stage bits) with register allocation 0 = 64 PER THREAD.  The
/// blit declares 2 = 32 per thread, which is r0-r15 and r48-r63 only; the
/// shade shader uses r16-r47 (review 2026-12-13 - `fb_blit4_cs` named r16+
/// under the 32-register word and wrote wild on the board).  The 64-register
/// file has NOT run on this board either.
pub const SHADE_SPD_WORD0: u32 = 8 | (1 << 4);

/// The fixed block the board self-check and the host test both shade: a
/// 16x16 atlas with its levels, its width, and 64x64 records from a fixed
/// integer sequence.  The first records are the edges by hand: not drawn,
/// full weights, light 0 and 1024, the full highlight, first and last level.
pub fn selfcheck_block() -> (Vec<u32>, u32, Vec<[u32; 2]>) {
    let mut seed = 0x1234_5678u32;
    let mut next = move || {
        // Numerical Recipes LCG: fixed, so host and board see one block.
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 8
    };
    let level0: Vec<u32> = (0..256).map(|_| next() & 0x00FF_FFFF).collect();
    let Some(atlas) = Atlas::from_level0(16, 16, level0) else {
        return (Vec::new(), 16, Vec::new());
    };
    let last = atlas.levels - 1;
    let rec = |level: u32, x: u32, y: u32, fx: u32, fy: u32, light: u32, gloss: u32, drawn| {
        pack(Record {
            texel: atlas.texel_index(level, x, y),
            light,
            gloss_add: gloss,
            fx,
            fy,
            level,
            drawn,
        })
    };
    let mut records = Vec::with_capacity(SELFCHECK_SIDE * SELFCHECK_SIDE);
    records.push(rec(0, 0, 0, 0, 0, 1024, 0, true));
    records.push(rec(0, 3, 5, 15, 15, 1024, 0, false));
    records.push(rec(0, 15, 15, 15, 15, 1024, 150, true));
    records.push(rec(0, 7, 2, 15, 0, 0, 150, true));
    records.push(rec(0, 2, 7, 0, 15, 0, 0, true));
    records.push(rec(last, 0, 0, 8, 8, 1024, 0, true));
    records.push(rec(last, 0, 0, 15, 15, 512, 255, true));
    while records.len() < SELFCHECK_SIDE * SELFCHECK_SIDE {
        let level = next() % atlas.levels;
        let (lw, lh) = atlas.level_size(level);
        let (x, y) = (next() % lw, next() % lh);
        let (fx, fy) = (next() & 15, next() & 15);
        let light = next() % 1025;
        let gloss = if next() & 3 == 0 { next() % 151 } else { 0 };
        let drawn = next() % 9 != 0;
        records.push(rec(level, x, y, fx, fy, light, gloss, drawn));
    }
    (atlas.texels, 16, records)
}

/// sha256 of the shaded self-check block (each colour little-endian, in
/// record order).  Pinned by `view3d_shade_tests::selfcheck_block_is_pinned`.
pub const SELFCHECK_SHA256: [u8; 32] = [
    0xEC, 0xA1, 0xE0, 0x06, 0x8E, 0xEC, 0x4C, 0x00, 0x89, 0xDE, 0xF3, 0x2C, 0x98, 0x6B, 0x17, 0xF0,
    0x4D, 0x78, 0x30, 0xBA, 0x84, 0x4A, 0x61, 0x7B, 0xA3, 0xA3, 0xED, 0x68, 0xC0, 0x23, 0x88, 0xB2,
];

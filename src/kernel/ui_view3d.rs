//! NXUI `view3d` widget core (2026-11-28): meshes, the camera and a flat
//! shaded software rasterizer that emits horizontal spans.
//!
//! Why its own rasterizer when the kernel has a GLES stack (`gles2.rs`,
//! `glsw.rs`): GL owns the whole scanout and presents with its own swap, so
//! it cannot draw into one widget's rectangle between `begin_frame` and
//! `end_frame` next to labels and buttons.  A widget needs triangles inside
//! its own box, drawn with the same `fill_rect` every other widget uses, on
//! QEMU and on the board alike.  Visibility is resolved per pixel by a
//! scanline depth buffer (two rows of the box width, never a frame).
//!
//! Integer only: a Q14 sine table and Q10 model coordinates.  The same
//! mesh, view and box give the same spans on the host and on the device, so
//! `tests/nxui_tests.rs` pins the picture without a display.
//!
//! No back-face culling: a mesh a script supplies (`obj:` text) has no
//! guaranteed winding.  Every face goes through the depth test, and the
//! normal is turned toward the viewer before lighting, so the picture is
//! right for either winding.
//!
//! Pure alloc-only leaf over `ui_markup` (the model name list); never
//! panics on any mesh, view or box.

#![allow(dead_code)]

use alloc::vec::Vec;

use super::ui_markup::VIEW3D_MODELS;
use super::view3d_shade::{gloss_add, pack, shade_record, Atlas, Record, MAX_LEVELS};

/// One model unit in Q10.  Every mesh fits a sphere of this radius.
pub const ONE: i32 = 1024;
/// Mesh caps: a preview widget, not a CAD viewer.  4096 faces of ~15 rows
/// each is the most one frame should hand to `fill_rect`.
pub const MAX_VERTS: usize = 2048;
pub const MAX_TRIS: usize = 4096;
/// Cap on the OBJ text a script may pass (`app.set(id, 'obj:...')`).
pub const MAX_OBJ_BYTES: usize = 32 * 1024;

/// Zoom range in percent; 100 fits the unit sphere in the box with a margin.
pub const ZOOM_MIN: i32 = 25;
pub const ZOOM_MAX: i32 = 400;
/// Pitch is clamped so the model never flips over the pole.
pub const PITCH_MAX: i32 = 90;

/// A triangle mesh.  `verts` are Q10 model coordinates (x right, y up,
/// z toward the viewer at yaw 0); `tris` index into `verts`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mesh {
    pub verts: Vec<[i32; 3]>,
    pub tris: Vec<[u16; 3]>,
}

/// How the model is looked at.  Angles in degrees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    pub yaw: i32,
    pub pitch: i32,
    pub zoom: i32,
    pub wire: bool,
}

/// sin(0..=90 degrees) in Q14.
const SIN_Q14: [i32; 91] = [
    0, 286, 572, 857, 1143, 1428, 1713, 1997, 2280, 2563, 2845, 3126, 3406, 3686, 3964, 4240, 4516,
    4790, 5063, 5334, 5604, 5872, 6138, 6402, 6664, 6924, 7182, 7438, 7692, 7943, 8192, 8438, 8682,
    8923, 9162, 9397, 9630, 9860, 10087, 10311, 10531, 10749, 10963, 11174, 11381, 11585, 11786,
    11982, 12176, 12365, 12551, 12733, 12911, 13085, 13255, 13421, 13583, 13741, 13894, 14044,
    14189, 14330, 14466, 14598, 14726, 14849, 14968, 15082, 15191, 15296, 15396, 15491, 15582,
    15668, 15749, 15826, 15897, 15964, 16026, 16083, 16135, 16182, 16225, 16262, 16294, 16322,
    16344, 16362, 16374, 16382, 16384,
];

/// sin of any whole degree, Q14.
pub fn sin_q14(deg: i32) -> i32 {
    let d = usize::try_from(deg.rem_euclid(360)).unwrap_or(0);
    match d {
        0..=90 => SIN_Q14[d],
        91..=180 => SIN_Q14[180 - d],
        181..=270 => -SIN_Q14[d - 180],
        _ => -SIN_Q14[360 - d],
    }
}

/// cos of any whole degree, Q14.
pub fn cos_q14(deg: i32) -> i32 {
    sin_q14(deg.rem_euclid(360) + 90)
}

fn isqrt(v: i64) -> i64 {
    if v <= 0 {
        return 0;
    }
    // Newton from above: converges in < 40 steps for any i64.
    let mut x = v;
    let mut y = x.midpoint(1);
    while y < x {
        x = y;
        y = i64::midpoint(x, v / x);
    }
    x
}

fn idx16(i: usize) -> u16 {
    u16::try_from(i).unwrap_or(u16::MAX)
}

/// Point on a circle of radius `r` in the x/z plane, `step` of `steps`.
fn ring(r: i32, step: usize, steps: usize) -> (i32, i32) {
    let deg = i32::try_from(step * 360 / steps.max(1)).unwrap_or(0);
    ((r * cos_q14(deg)) >> 14, (r * sin_q14(deg)) >> 14)
}

fn cube() -> Mesh {
    // Corner distance = ONE: 1024 / sqrt(3).
    let a = 591;
    let mut verts = Vec::with_capacity(8);
    for i in 0..8 {
        let s = |bit: i32| if i & bit == 0 { -a } else { a };
        verts.push([s(1), s(2), s(4)]);
    }
    let quads: [[u16; 4]; 6] = [
        [0, 1, 3, 2],
        [4, 6, 7, 5],
        [0, 4, 5, 1],
        [2, 3, 7, 6],
        [0, 2, 6, 4],
        [1, 5, 7, 3],
    ];
    let mut tris = Vec::with_capacity(12);
    for q in quads {
        tris.push([q[0], q[1], q[2]]);
        tris.push([q[0], q[2], q[3]]);
    }
    Mesh { verts, tris }
}

fn pyramid() -> Mesh {
    let (a, base, top) = (600, -500, 700);
    let verts = alloc::vec![
        [-a, base, -a],
        [a, base, -a],
        [a, base, a],
        [-a, base, a],
        [0, top, 0],
    ];
    let tris = alloc::vec![
        [0, 1, 2],
        [0, 2, 3],
        [0, 4, 1],
        [1, 4, 2],
        [2, 4, 3],
        [3, 4, 0],
    ];
    Mesh { verts, tris }
}

/// A closed surface of revolution: `profile` is (radius, y) from top to
/// bottom; a radius of 0 at either end closes it with a single vertex.
fn lathe(profile: &[(i32, i32)], seg: usize) -> Mesh {
    let mut verts = Vec::new();
    let mut tris = Vec::new();
    // First vertex index and vertex count of each profile ring.
    let mut rings: Vec<(usize, usize)> = Vec::with_capacity(profile.len());
    for &(r, y) in profile {
        let first = verts.len();
        if r == 0 {
            verts.push([0, y, 0]);
            rings.push((first, 1));
        } else {
            for s in 0..seg {
                let (x, z) = ring(r, s, seg);
                verts.push([x, y, z]);
            }
            rings.push((first, seg));
        }
    }
    for pair in rings.windows(2) {
        let ((a, an), (b, bn)) = (pair[0], pair[1]);
        for s in 0..seg {
            let n = (s + 1) % seg;
            match (an, bn) {
                (1, 1) => {}
                (1, _) => tris.push([idx16(a), idx16(b + s), idx16(b + n)]),
                (_, 1) => tris.push([idx16(a + s), idx16(b), idx16(a + n)]),
                _ => {
                    tris.push([idx16(a + s), idx16(b + s), idx16(b + n)]);
                    tris.push([idx16(a + s), idx16(b + n), idx16(a + n)]);
                }
            }
        }
    }
    Mesh { verts, tris }
}

fn sphere() -> Mesh {
    let stacks = 12;
    let r = ONE - 24;
    let mut profile = Vec::with_capacity(stacks + 1);
    for i in 0..=stacks {
        let deg = i32::try_from(i * 180 / stacks).unwrap_or(0);
        // Exact zero at the poles so `lathe` closes them with one vertex.
        let ring_r = if i == 0 || i == stacks {
            0
        } else {
            (r * sin_q14(deg)) >> 14
        };
        profile.push((ring_r, (r * cos_q14(deg)) >> 14));
    }
    lathe(&profile, 20)
}

fn cylinder() -> Mesh {
    lathe(&[(0, 760), (640, 760), (640, -760), (0, -760)], 24)
}

fn cone() -> Mesh {
    lathe(&[(0, 750), (700, -650), (0, -650)], 24)
}

fn torus() -> Mesh {
    let (major, minor, seg, tube) = (640, 300, 24usize, 12usize);
    let mut verts = Vec::with_capacity(seg * tube);
    for s in 0..seg {
        for t in 0..tube {
            // Tube circle: `a` is the distance from the axis, `y` the height.
            let (off, y) = ring(minor, t, tube);
            let (x, z) = ring(major + off, s, seg);
            verts.push([x, y, z]);
        }
    }
    let mut tris = Vec::with_capacity(seg * tube * 2);
    for s in 0..seg {
        let sn = (s + 1) % seg;
        for t in 0..tube {
            let tn = (t + 1) % tube;
            let (a, b, c, d) = (
                idx16(s * tube + t),
                idx16(sn * tube + t),
                idx16(sn * tube + tn),
                idx16(s * tube + tn),
            );
            tris.push([a, b, c]);
            tris.push([a, c, d]);
        }
    }
    Mesh { verts, tris }
}

/// Integer lattice hash for the value noise below: the same number on the
/// host and on the device for the same cell.
fn lattice(x: i32, y: i32, z: i32, seed: u32) -> i32 {
    let mut h = (x.cast_unsigned()).wrapping_mul(0x9E37_79B1)
        ^ (y.cast_unsigned()).wrapping_mul(0x85EB_CA77)
        ^ (z.cast_unsigned()).wrapping_mul(0xC2B2_AE3D)
        ^ seed.wrapping_mul(0x27D4_EB2F);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^= h >> 12;
    h = h.wrapping_mul(0x297A_2D39);
    h ^= h >> 15;
    i32::try_from(h & 0xFF).unwrap_or(0)
}

/// 3D value noise, 0..=255, with one lattice cell every `cell` model units
/// (smoothstep-blended, so there are no creases at the cell walls).
fn noise3(p: [i32; 3], cell: i32, seed: u32) -> i32 {
    let cell = cell.max(1);
    let mut base = [0i32; 3];
    let mut frac = [0i32; 3];
    for a in 0..3 {
        base[a] = p[a].div_euclid(cell);
        // Position inside the cell in Q8, then smoothstep 3t^2 - 2t^3.
        let t = p[a].rem_euclid(cell) * 256 / cell;
        frac[a] = (t * t * (768 - 2 * t)) >> 16;
    }
    let corner =
        |dx: i32, dy: i32, dz: i32| lattice(base[0] + dx, base[1] + dy, base[2] + dz, seed);
    let mix = |a: i32, b: i32, t: i32| a + (((b - a) * t) >> 8);
    let x00 = mix(corner(0, 0, 0), corner(1, 0, 0), frac[0]);
    let x10 = mix(corner(0, 1, 0), corner(1, 1, 0), frac[0]);
    let x01 = mix(corner(0, 0, 1), corner(1, 0, 1), frac[0]);
    let x11 = mix(corner(0, 1, 1), corner(1, 1, 1), frac[0]);
    mix(mix(x00, x10, frac[1]), mix(x01, x11, frac[1]), frac[2]).clamp(0, 255)
}

/// A urinary bladder (2026-12-06): a pear-shaped body of revolution, the
/// dome on top and the neck at the bottom, a little flatter front to back
/// and with a slow wobble so it does not look turned on a lathe.  Drawn
/// with the tissue surface (`Surface::Tissue`).  A generated illustration:
/// no scan, no patient, not an anatomical reference.
fn bladder() -> Mesh {
    let profile = [
        (0, 800),
        (260, 770),
        (480, 690),
        (640, 560),
        (740, 400),
        (790, 220),
        (790, 40),
        (740, -140),
        (650, -310),
        (520, -460),
        (380, -580),
        (250, -680),
        (160, -760),
        (120, -840),
        (110, -930),
        (0, -930),
    ];
    let mut mesh = lathe(&profile, 32);
    for v in &mut mesh.verts {
        // +-5 % of the radius, changing over about half the body.  The
        // neck keeps its round rings: a wobble there made its end ring
        // non-convex, which showed as a notch in the outline.
        let k = if v[1] < -700 {
            1024
        } else {
            1024 + (noise3(*v, 520, 7) - 128) * 51 / 128
        };
        v[0] = v[0] * k / 1024;
        v[2] = v[2] * k / 1024 * 88 / 100;
    }
    mesh
}

/// Eye of the inside view, on the colon's axis just outside its near end.
const COLON_EYE_Z: i32 = 990;

/// A piece of colon seen from inside (2026-12-06): a tube along z, open at
/// the near end (+z, where the eye is) and closed far away, that bends out
/// of sight.  The wall is pinched into haustral folds: every fold covers
/// about a third of the way round and neighbouring folds are turned against
/// each other, which gives the lumen its three-cornered look.  A generated
/// illustration: no scan, no patient, not an anatomical reference.
fn colon() -> Mesh {
    let (rings, seg) = (48usize, 40usize);
    let (near, far, radius) = (840, -840, 450);
    let mut verts = Vec::with_capacity(rings * seg + 1);
    for r in 0..rings {
        let i = i32::try_from(r).unwrap_or(0);
        let last = i32::try_from(rings - 1).unwrap_or(1);
        let z = near + (far - near) * i / last;
        // The bend: nothing over the first third, then it swings to +x and
        // a little up, so the far end hides behind the wall.
        let along = (i * 1024 / last - 340).max(0);
        let (bend_x, bend_y) = (along * along / 2200, along * along / 5200);
        // Fold strength along the tube, 0..=256: a narrow ridge every 7
        // rings, strongest in the middle of it.
        let phase = r % 7;
        let ridge = match phase {
            3 => 256,
            2 | 4 => 120,
            _ => 0,
        };
        let turn = i32::try_from(r / 7).unwrap_or(0) * 60;
        // Narrower with distance where the bend needs room in the unit
        // sphere.
        let body = radius - along * 150 / 684;
        for s in 0..seg {
            let deg = i32::try_from(s * 360 / seg).unwrap_or(0);
            // How far this part of the ring is pulled in: three lobes.
            let lobe = (cos_q14(deg * 3 + turn * 3) + 16384) / 2;
            let pinch = ridge * lobe / 16384 * 34 / 256;
            let wobble = (noise3([deg * 4, z, turn], 300, 83) - 128) * 4 / 128;
            let rad = body * (100 - pinch + wobble) / 100;
            verts.push([
                bend_x + ((rad * cos_q14(deg)) >> 14),
                bend_y + ((rad * sin_q14(deg)) >> 14),
                z,
            ]);
        }
    }
    let mut tris = Vec::with_capacity(rings * seg * 2);
    for r in 0..rings - 1 {
        for s in 0..seg {
            let n = (s + 1) % seg;
            let (a, b) = (r * seg, (r + 1) * seg);
            tris.push([idx16(a + s), idx16(b + s), idx16(b + n)]);
            tris.push([idx16(a + s), idx16(b + n), idx16(a + n)]);
        }
    }
    // Far end: closed, so no background shows through the lumen.
    let end = (rings - 1) * seg;
    let mut mid = [0i32; 3];
    for v in &verts[end..] {
        for k in 0..3 {
            mid[k] += v[k];
        }
    }
    let count = i32::try_from(seg).unwrap_or(1);
    verts.push(mid.map(|c| c / count));
    let centre = verts.len() - 1;
    for s in 0..seg {
        tris.push([idx16(end + s), idx16(centre), idx16(end + (s + 1) % seg)]);
    }
    Mesh { verts, tris }
}

/// How a model's surface is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Surface {
    /// One colour (the widget's accent), one shade per face.
    Flat,
    /// Generated bladder-wall tissue: mottled mucosa, a branching vessel
    /// pattern and a wet highlight, lit smoothly across faces.
    Tissue,
    /// The inside of a colon (2026-12-06): the camera sits in the lumen and
    /// looks along it, lit like an endoscope (a light at the eye that falls
    /// off with distance), with the lining's own colours.
    Lining,
}

/// The surface the builtin model `name` is drawn with.
pub fn surface_of(name: &str) -> Surface {
    match name {
        "bladder" => Surface::Tissue,
        "colon" => Surface::Lining,
        _ => Surface::Flat,
    }
}

/// Tissue colour (0xRRGGBB) at model point `p`.  A solid texture: it is a
/// function of the point on the model, so it needs no texture coordinates
/// and turns with the model.
pub fn tissue_rgb(p: [i32; 3]) -> u32 {
    mucosa_rgb(
        p,
        [236, 164, 150],
        [206, 112, 108],
        [142, 26, 38],
        &[
            (360, 29, 6, 215),
            (330, 41, 5, 200),
            (170, 31, 4, 150),
            (150, 43, 4, 140),
            (80, 47, 3, 90),
        ],
    )
}

/// Colon-lining colour (0xRRGGBB) at model point `p`: a lighter, more
/// orange-pink mucosa than the bladder with a finer, fainter vessel net.
pub fn lining_rgb(p: [i32; 3]) -> u32 {
    mucosa_rgb(
        p,
        [244, 178, 150],
        [222, 128, 108],
        [168, 46, 44],
        &[
            (210, 59, 5, 150),
            (190, 61, 5, 140),
            (110, 67, 4, 120),
            (95, 71, 4, 110),
            (55, 73, 3, 80),
        ],
    )
}

/// Shared mucosa texture: `pale`/`deep` are the two wall colours, `blood`
/// the vessel colour, `families` the vessel sets as (cell, seed, half-width
/// in noise levels, strength 0..=256).
fn mucosa_rgb(
    p: [i32; 3],
    pale: [i32; 3],
    deep: [i32; 3],
    blood: [i32; 3],
    families: &[(i32, u32, i32, i32)],
) -> u32 {
    // Mucosa: two pinks blended by a slow noise, with a fine grain.
    let slow = noise3(p, 420, 11);
    let grain = noise3(p, 46, 13) - 128;
    let mut rgb = [0i32; 3];
    for c in 0..3 {
        rgb[c] = pale[c] + (((deep[c] - pale[c]) * slow) >> 8) + grain * 10 / 128;
    }
    // Vessels: the level lines of a warped noise are thin curves.  Two
    // families of them cross and so branch like a network; a slow mask per
    // family thins each one out to nothing in places, so a vessel tapers
    // and ends and is not a closed loop.  Trunks, then finer branches.
    let warp = [
        p[0] + (noise3(p, 260, 17) - 128) * 2,
        p[1] + (noise3(p, 260, 19) - 128) * 2,
        p[2] + (noise3(p, 260, 23) - 128) * 2,
    ];
    let mut vessel = 0;
    for &(cell, seed, width, strength) in families {
        let off = (noise3(warp, cell, seed) - 128).abs();
        // 0..=256 across the vessel, widest where the mask is high.
        let mask = (noise3(p, cell * 2, seed + 100) - 96).clamp(0, 64);
        let reach = width * mask / 64;
        if off < reach {
            vessel = vessel.max((reach - off) * strength / reach.max(1));
        }
    }
    for c in 0..3 {
        rgb[c] += ((blood[c] - rgb[c]) * vessel) >> 8;
    }
    let ch = |v: i32| u32::try_from(v.clamp(0, 255)).unwrap_or(0);
    (ch(rgb[0]) << 16) | (ch(rgb[1]) << 8) | ch(rgb[2])
}

/// The builtin model `name` (one of `ui_markup::VIEW3D_MODELS`).
pub fn builtin(name: &str) -> Option<Mesh> {
    Some(match name {
        "cube" => cube(),
        "pyramid" => pyramid(),
        "sphere" => sphere(),
        "cylinder" => cylinder(),
        "cone" => cone(),
        "torus" => torus(),
        "bladder" => bladder(),
        "colon" => colon(),
        _ => return None,
    })
}

/// One whole turn / the whole length in atlas coordinates (Q16).
pub const UV_ONE: i32 = 65536;

/// A builtin model with a baked texture (2026-12-13): the same geometry as
/// `builtin(name)`, re-indexed so every vertex has ONE atlas coordinate.
///
/// Why re-indexed: a ring of the tube closes on itself, so its first vertex
/// would need u = 0 for one face and u = 1 for the next.  Every ring here
/// has `seg + 1` vertices (the first position twice), and a ring that is a
/// single point in the source (a pole, the colon's far cap centre) becomes
/// `seg + 1` copies of that point, so no triangle spans the wrap and the
/// triangles tile the whole atlas.  `weld[i]` is the source vertex of
/// vertex `i`: lighting sums face normals per SOURCE vertex, so the seam
/// and the poles are lit as before.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Textured {
    pub mesh: Mesh,
    /// Per vertex (u, v), Q16 over the atlas: u round the model, v along it.
    pub uv: Vec<[i32; 2]>,
    pub weld: Vec<u16>,
    pub atlas: Atlas,
}

/// One ring of a source mesh: (first vertex, vertex count, v in Q16).
type Ring = (usize, usize, i32);

/// Rebuild `src` (rings of `seg` vertices or single points, joined ring to
/// ring) with atlas coordinates.  `rings` is (first source vertex, vertex
/// count, v) per ring.
fn retexture(src: &Mesh, rings: &[Ring], seg: usize) -> Option<(Mesh, Vec<[i32; 2]>, Vec<u16>)> {
    let cols = seg + 1;
    let mut verts = Vec::with_capacity(rings.len() * cols);
    let mut uv = Vec::with_capacity(rings.len() * cols);
    let mut weld = Vec::with_capacity(rings.len() * cols);
    for &(first, count, v) in rings {
        for s in 0..cols {
            let from = if count == 1 { first } else { first + s % seg };
            verts.push(*src.verts.get(from)?);
            let u = i32::try_from(s * 65536 / seg.max(1)).unwrap_or(UV_ONE);
            uv.push([u, v]);
            weld.push(idx16(from));
        }
    }
    let mut tris = Vec::with_capacity((rings.len().saturating_sub(1)) * seg * 2);
    for r in 0..rings.len().saturating_sub(1) {
        let (a, b) = (r * cols, (r + 1) * cols);
        for s in 0..seg {
            // Next to a single-point ring one of the two is a zero-area
            // sliver on the screen (never drawn) but a real triangle in
            // the atlas, where it fills the wedge beside the fan.
            tris.push([idx16(a + s), idx16(b + s), idx16(b + s + 1)]);
            tris.push([idx16(a + s), idx16(b + s + 1), idx16(a + s + 1)]);
        }
    }
    if verts.len() > MAX_VERTS || tris.len() > MAX_TRIS {
        return None;
    }
    Some((Mesh { verts, tris }, uv, weld))
}

/// The model point under atlas position (`uc`, `vc`) (Q16) if it lies in
/// triangle `tri` of the atlas-space mesh (edges included, so neighbours
/// leave no gap).
fn atlas_point(mesh: &Mesh, uv: &[[i32; 2]], tri: [u16; 3], uc: i64, vc: i64) -> Option<[i32; 3]> {
    let at = |k: usize| usize::from(tri[k]);
    let c = |k: usize| uv.get(at(k)).map(|p| (i64::from(p[0]), i64::from(p[1])));
    let (a, b, d) = (c(0)?, c(1)?, c(2)?);
    let cross = |p: (i64, i64), q: (i64, i64), r: (i64, i64)| {
        (q.0 - p.0) * (r.1 - p.1) - (q.1 - p.1) * (r.0 - p.0)
    };
    let area = cross(a, b, d);
    if area == 0 {
        return None;
    }
    let p = (uc, vc);
    let sign = area.signum();
    let e = [
        cross(b, d, p) * sign,
        cross(d, a, p) * sign,
        cross(a, b, p) * sign,
    ];
    if e.iter().any(|v| *v < 0) {
        return None;
    }
    let area = area * sign;
    let mut out = [0i32; 3];
    for (axis, slot) in out.iter_mut().enumerate() {
        let mut sum = 0i64;
        for (k, weight) in e.iter().enumerate() {
            sum += weight * i64::from(mesh.verts.get(at(k))?[axis]);
        }
        *slot = i32::try_from(sum / area).unwrap_or(0);
    }
    Some(out)
}

/// Atlas position (Q16) of the centre of sample `i` of `n` along one side.
fn sample_centre(i: u32, n: u32) -> i64 {
    (2 * i64::from(i) + 1) * 32768 / i64::from(n.max(1))
}

/// The model point under bake sample (`sx`, `sy`).  Level 0 is baked from
/// 2x2 samples per texel, so samples run over twice the atlas size: texel
/// (x, y) is the mean of samples (2x..2x+1, 2y..2y+1).
pub fn sample_point(t: &Textured, sx: u32, sy: u32) -> Option<[i32; 3]> {
    let (uc, vc) = (
        sample_centre(sx, t.atlas.w * 2),
        sample_centre(sy, t.atlas.h * 2),
    );
    t.mesh
        .tris
        .iter()
        .find_map(|tri| atlas_point(&t.mesh, &t.uv, *tri, uc, vc))
}

/// A textured model before its atlas is filled: geometry, coordinates and
/// the solid texture to bake.  Baking is the slow part (four texture
/// evaluations per texel, about four million for the colon), and it is a
/// pure function of the rows asked for, so the kernel runs `bake_rows` in
/// row bands on the worker pool; `textured` is the serial form.
pub struct Unbaked {
    mesh: Mesh,
    uv: Vec<[i32; 2]>,
    weld: Vec<u16>,
    /// Atlas size (level 0, unpadded).
    pub w: u32,
    pub h: u32,
    colour: fn([i32; 3]) -> u32,
}

impl Unbaked {
    /// Bake texel rows `y0..y1` into `acc` / `seen` (both `(y1 - y0) * w`
    /// long, zeroed by the caller).  `acc` sums the samples of a texel,
    /// 10 bits per channel; `seen` has one bit per sample taken.
    ///
    /// Why 2x2 samples: one sample per texel broke the thin vessels (under
    /// a texel wide) into dashes where the near wall magnifies the atlas
    /// (seen on the first QEMU run, 2026-12-13).  Each sample is the colour
    /// of the model point under it, found by walking the mesh's own
    /// triangles in atlas space, so texture and geometry agree by
    /// construction; the first triangle that covers a sample wins (the
    /// order `sample_point` searches in), whatever the row split.
    pub fn bake_rows(&self, y0: u32, y1: u32, acc: &mut [u32], seen: &mut [u8]) {
        let (w2, h2) = (i64::from(self.w) * 2, i64::from(self.h) * 2);
        let (s0, s1) = (i64::from(y0) * 2, (i64::from(y1) * 2).min(h2));
        let width = usize::try_from(self.w).unwrap_or(0);
        if s0 >= s1 || width == 0 {
            return;
        }
        for tri in &self.mesh.tris {
            let (mut lo, mut hi) = ([i64::MAX; 2], [i64::MIN; 2]);
            let mut ok = true;
            for i in tri {
                let Some(p) = self.uv.get(usize::from(*i)) else {
                    ok = false;
                    break;
                };
                for k in 0..2 {
                    lo[k] = lo[k].min(i64::from(p[k]));
                    hi[k] = hi[k].max(i64::from(p[k]));
                }
            }
            if !ok {
                continue;
            }
            // Samples whose centre can lie inside, one spare on each side.
            let xa = (((lo[0] * w2) >> 16) - 1).clamp(0, w2 - 1);
            let xb = (((hi[0] * w2) >> 16) + 1).clamp(0, w2 - 1);
            let ya = (((lo[1] * h2) >> 16) - 1).max(s0);
            let yb = (((hi[1] * h2) >> 16) + 1).min(s1 - 1);
            for sy in ya..=yb {
                let row = usize::try_from((sy - s0) / 2).unwrap_or(0) * width;
                let vc = (2 * sy + 1) * 32768 / h2;
                for sx in xa..=xb {
                    let slot = row + usize::try_from(sx / 2).unwrap_or(0);
                    let bit = 1u8 << ((sy & 1) * 2 + (sx & 1));
                    let (Some(sum), Some(flags)) = (acc.get_mut(slot), seen.get_mut(slot)) else {
                        continue;
                    };
                    if *flags & bit != 0 {
                        continue;
                    }
                    let uc = (2 * sx + 1) * 32768 / w2;
                    if let Some(p) = atlas_point(&self.mesh, &self.uv, *tri, uc, vc) {
                        let c = (self.colour)(p);
                        *sum += (((c >> 16) & 0xFF) << 20) | (((c >> 8) & 0xFF) << 10) | (c & 0xFF);
                        *flags |= bit;
                    }
                }
            }
        }
    }

    /// The finished model from the sums of ALL rows (`w * h` each).
    pub fn finish(self, acc: &[u32], seen: &[u8]) -> Option<Textured> {
        let texels: Vec<u32> = acc
            .iter()
            .zip(seen)
            .map(|(sum, flags)| {
                let n = flags.count_ones();
                if n == 0 {
                    // Not covered by the mesh: left 0, "unfilled".
                    return 0;
                }
                let ch = |shift: u32| ((sum >> shift) & 0x3FF) / n;
                // The top byte marks "filled": a colour may be black.
                0xFF00_0000 | (ch(20) << 16) | (ch(10) << 8) | ch(0)
            })
            .collect();
        let atlas = Atlas::from_level0(self.w, self.h, texels)?;
        Some(Textured {
            mesh: self.mesh,
            uv: self.uv,
            weld: self.weld,
            atlas,
        })
    }
}

/// Builtin `name` ready to bake: `Some` for the two models with a
/// generated surface (`colon`, `bladder`), `None` for every other name.
pub fn unbaked(name: &str) -> Option<Unbaked> {
    let src = builtin(name)?;
    let (rings, seg, size, colour): (Vec<Ring>, usize, u32, fn([i32; 3]) -> u32) = match name {
        "colon" => {
            // 48 rings of 40, then the far cap's centre.  The tube
            // takes 15/16 of the atlas length, the cap the rest.
            let (n, seg) = (48usize, 40usize);
            let tube = UV_ONE / 16 * 15;
            let mut rings: Vec<Ring> = (0..n)
                .map(|r| {
                    let v = i32::try_from(r).unwrap_or(0) * tube / 47;
                    (r * seg, seg, v)
                })
                .collect();
            rings.push((n * seg, 1, UV_ONE));
            (rings, seg, 1024, lining_rgb)
        }
        "bladder" => {
            // `lathe` of a 16-point profile with 32 segments: a pole,
            // 14 rings, a pole.
            let (n, seg) = (16usize, 32usize);
            let mut rings = Vec::with_capacity(n);
            let mut first = 0usize;
            for r in 0..n {
                let count = if r == 0 || r == n - 1 { 1 } else { seg };
                let v = i32::try_from(r).unwrap_or(0) * UV_ONE / 15;
                rings.push((first, count, v));
                first += count;
            }
            // 1024 since the review of 2026-12-13: at 512 the vessels
            // beaded at zoom 400 (the atlas was magnified about 6x).
            (rings, seg, 1024, tissue_rgb)
        }
        _ => return None,
    };
    let (mesh, uv, weld) = retexture(&src, &rings, seg)?;
    Some(Unbaked {
        mesh,
        uv,
        weld,
        w: size,
        h: size,
        colour,
    })
}

/// The textured form of builtin `name`, baked here and now (serial).
/// Callers keep the result.
pub fn textured(name: &str) -> Option<Textured> {
    let u = unbaked(name)?;
    let n = usize::try_from(u.w).ok()? * usize::try_from(u.h).ok()?;
    let mut acc = alloc::vec![0u32; n];
    let mut seen = alloc::vec![0u8; n];
    u.bake_rows(0, u.h, &mut acc, &mut seen);
    u.finish(&acc, &seen)
}

/// Index of `name` in the builtin list.
pub fn model_index(name: &str) -> Option<usize> {
    VIEW3D_MODELS.iter().position(|m| *m == name)
}

/// A decimal number as Q10, clamped to +-1e6 units so squared distances
/// stay inside i64.  Accepts `-1.5`, `.25`, `3`, `1e-3`.
fn parse_q10(s: &str) -> Option<i64> {
    const LIMIT: i64 = 1_000_000;
    let (mant, exp) = match s.find(['e', 'E']) {
        Some(i) => (&s[..i], s[i + 1..].parse::<i32>().ok()?),
        None => (s, 0),
    };
    // Clamped before it is negated below: `1e-2147483648` would overflow
    // the negation (security review 2026-11-28; script-supplied text).
    let exp = exp.clamp(-12, 12);
    let (neg, body) = match mant.as_bytes().first()? {
        b'-' => (true, &mant[1..]),
        b'+' => (false, &mant[1..]),
        _ => (false, mant),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    if int.is_empty() && frac.is_empty() {
        return None;
    }
    if !int.bytes().chain(frac.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    // Value in millionths, saturating: more digits than that cannot matter.
    let mut micro: i64 = 0;
    for b in int.bytes() {
        micro = (micro * 10 + i64::from(b - b'0') * 1_000_000).min(LIMIT * 1_000_000 * 10);
    }
    let mut place = 100_000;
    for b in frac.bytes().take(6) {
        micro += i64::from(b - b'0') * place;
        place /= 10;
    }
    for _ in 0..exp.clamp(0, 12) {
        micro = (micro * 10).min(LIMIT * 1_000_000 * 10);
    }
    for _ in 0..(-exp).clamp(0, 12) {
        micro /= 10;
    }
    let q10 = (micro.min(LIMIT * 1_000_000) * i64::from(ONE)) / 1_000_000;
    Some(if neg { -q10 } else { q10 })
}

/// Parse Wavefront OBJ text: `v x y z` and `f a b c ...` lines (polygons
/// are fanned; `a/b/c` tokens use the first index; negative indices count
/// from the end).  Every other line is ignored.  The result is centred and
/// scaled into the unit sphere.  Errors are stable kebab codes.
pub fn parse_obj(text: &str) -> Result<Mesh, &'static str> {
    if text.len() > MAX_OBJ_BYTES {
        return Err("obj-too-large");
    }
    let mut raw: Vec<[i64; 3]> = Vec::new();
    let mut tris: Vec<[u16; 3]> = Vec::new();
    for line in text.lines() {
        let mut parts = line.split_ascii_whitespace();
        match parts.next() {
            Some("v") => {
                let mut p = [0i64; 3];
                for slot in &mut p {
                    *slot = parts.next().and_then(parse_q10).ok_or("obj-bad-vertex")?;
                }
                if raw.len() == MAX_VERTS {
                    return Err("obj-too-large");
                }
                raw.push(p);
            }
            Some("f") => {
                let mut ids: Vec<u16> = Vec::new();
                for tok in parts {
                    let first = tok.split('/').next().unwrap_or("");
                    let n: i64 = first.parse().map_err(|_| "obj-bad-face")?;
                    let count = i64::try_from(raw.len()).unwrap_or(0);
                    let at = if n < 0 { count + n } else { n - 1 };
                    if at < 0 || at >= count {
                        return Err("obj-bad-face");
                    }
                    ids.push(u16::try_from(at).map_err(|_| "obj-bad-face")?);
                }
                if ids.len() < 3 {
                    return Err("obj-bad-face");
                }
                for i in 1..ids.len() - 1 {
                    if tris.len() == MAX_TRIS {
                        return Err("obj-too-large");
                    }
                    tris.push([ids[0], ids[i], ids[i + 1]]);
                }
            }
            _ => {}
        }
    }
    if raw.is_empty() || tris.is_empty() {
        return Err("obj-empty");
    }
    // Centre on the bounding box, then scale the farthest vertex to the
    // unit sphere (with the same margin as the builtin sphere).
    let mut lo = raw[0];
    let mut hi = raw[0];
    for p in &raw {
        for a in 0..3 {
            lo[a] = lo[a].min(p[a]);
            hi[a] = hi[a].max(p[a]);
        }
    }
    let mid = [
        lo[0].midpoint(hi[0]),
        lo[1].midpoint(hi[1]),
        lo[2].midpoint(hi[2]),
    ];
    let mut far: i64 = 0;
    for p in &raw {
        let d: i64 = (0..3).map(|a| (p[a] - mid[a]) * (p[a] - mid[a])).sum();
        far = far.max(d);
    }
    let radius = isqrt(far).max(1);
    let target = i64::from(ONE - 24);
    let verts = raw
        .iter()
        .map(|p| {
            let c = |a: usize| i32::try_from((p[a] - mid[a]) * target / radius).unwrap_or(0);
            [c(0), c(1), c(2)]
        })
        .collect();
    Ok(Mesh { verts, tris })
}

/// Light direction (toward the light), Q10 unit vector: up, left, front.
const LIGHT: [i64; 3] = [-310, 517, 827];
/// Ambient share of the colour, Q10; the rest follows the light.
const AMBIENT: i64 = 300;
/// Camera distance in model units.
const CAMERA: i64 = 4096;

fn shade(base: u32, level: i64) -> u32 {
    let l = level.clamp(0, 1024);
    let ch = |shift: u32| {
        let v = i64::from((base >> shift) & 0xFF) * l / 1024;
        u32::try_from(v).unwrap_or(0) & 0xFF
    };
    0xFF00_0000 | (ch(16) << 16) | (ch(8) << 8) | ch(0)
}

/// Sub-pixel bits of a projected vertex: 1/16 px, so a slow rotation moves
/// the edges smoothly and not a whole pixel at a time.
const SUB: i64 = 16;
/// Projected vertices are held inside +-4095 px and inverse depths below
/// 2^27, which keeps `edge * inverse depth` (2^35 * 2^27) inside an i64.
const SCREEN_MAX: i64 = 4095 * SUB;
const INV_ONE: i64 = 1 << 38;

/// A projected face ready for the scanline pass: vertices in 1/16 px with
/// their inverse depths, wound so the inside is on the positive side of
/// every edge.
struct Face {
    p: [(i64, i64); 3],
    inv: [i64; 3],
    area: i64,
    rows: (i64, i64),
    color: u32,
}

/// Halfway between the light and the viewer, Q10 unit vector: a surface
/// facing it shows the highlight.
const HALFWAY: [i64; 3] = [-163, 272, 974];

/// The pixels of one row a face covers: columns `l..=r`, and per edge the
/// edge value at the centre of pixel 0 and its step per pixel.
struct Cover {
    l: usize,
    r: usize,
    at_zero: [i64; 3],
    step: [i64; 3],
}

impl Face {
    /// `p`, `inv` and (for a textured face) `tex` are swapped together when
    /// the winding is turned, so the caller's corner order stays aligned.
    fn new<T>(
        p: [(i64, i64); 3],
        inv: [i64; 3],
        h: i32,
        color: u32,
        tex: &mut [T; 3],
    ) -> Option<Face> {
        let (mut p, mut inv) = (p, inv);
        let cross = |a: (i64, i64), b: (i64, i64), c: (i64, i64)| {
            (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0)
        };
        let mut area = cross(p[0], p[1], p[2]);
        if area < 0 {
            p.swap(1, 2);
            inv.swap(1, 2);
            tex.swap(1, 2);
            area = -area;
        }
        // Edge-on to the viewer: covers no pixel centre.
        if area == 0 {
            return None;
        }
        // Rows whose centre (y * 16 + 8) can lie inside.
        let lo = p[0].1.min(p[1].1).min(p[2].1);
        let hi = p[0].1.max(p[1].1).max(p[2].1);
        let first = (lo - SUB / 2 + SUB - 1).div_euclid(SUB).max(0);
        let last = (hi - SUB / 2).div_euclid(SUB).min(i64::from(h) - 1);
        if first > last {
            return None;
        }
        Some(Face {
            p,
            inv,
            area,
            rows: (first, last),
            color,
        })
    }

    /// Pixels of row `y` (of a box `w` wide) whose centre is inside.
    ///
    /// Coverage is by pixel centre with one tie rule for a centre exactly on
    /// an edge, so two faces that share an edge leave no gap and no pixel
    /// to both.  A hidden face therefore never reaches outside the
    /// silhouette edge it shares with a visible one, where its plane would
    /// win the depth test.
    #[allow(clippy::many_single_char_names)]
    fn cover(&self, y: i64, w: i64) -> Option<Cover> {
        let py = y * SUB + SUB / 2;
        let (mut l, mut r) = (0i64, w - 1);
        // Edge i runs from vertex i+1 to vertex i+2 and weighs vertex i.
        // value(x) = k - dy * 16 * x at the centre of pixel x.
        let mut at_zero = [0i64; 3];
        let mut step = [0i64; 3];
        for i in 0..3 {
            let (a, b) = (self.p[(i + 1) % 3], self.p[(i + 2) % 3]);
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let k = dx * (py - a.1) - dy * (SUB / 2 - a.0);
            // A centre exactly on the edge belongs to one of the two faces
            // that share it: the rule flips with the edge's direction.
            let need = i64::from(!(dy > 0 || (dy == 0 && dx > 0)));
            at_zero[i] = k;
            step[i] = -dy * SUB;
            match dy.cmp(&0) {
                core::cmp::Ordering::Equal => {
                    if k < need {
                        return None;
                    }
                }
                core::cmp::Ordering::Less => {
                    l = l.max(-((k - need).div_euclid(-dy * SUB)));
                }
                core::cmp::Ordering::Greater => {
                    r = r.min((k - need).div_euclid(dy * SUB));
                }
            }
        }
        if l > r {
            return None;
        }
        Some(Cover {
            l: usize::try_from(l).unwrap_or(0),
            r: usize::try_from(r).unwrap_or(0),
            at_zero,
            step,
        })
    }

    /// Inverse depth at the centre of pixel `c.l` times the area, and its
    /// step per pixel: linear on the screen, the weighted sum of the three
    /// corners, exact up to the final division.
    fn depth_walk(&self, c: &Cover) -> (i64, i64) {
        let l = i64::try_from(c.l).unwrap_or(0);
        let num = (0..3)
            .map(|i| (c.at_zero[i] + c.step[i] * l) * self.inv[i])
            .sum();
        let dnum = (0..3).map(|i| c.step[i] * self.inv[i]).sum();
        (num, dnum)
    }

    /// Row `y` into the row's depth and colour buffers where this face is
    /// the nearest so far (one colour per face).
    fn scan(&self, y: i64, depth: &mut [i64], colour: &mut [u32]) {
        let Some(c) = self.cover(y, i64::try_from(depth.len()).unwrap_or(0)) else {
            return;
        };
        let (mut num, dnum) = self.depth_walk(&c);
        for x in c.l..=c.r {
            let z = num / self.area;
            if z > depth[x] {
                depth[x] = z;
                colour[x] = self.color;
            }
            num += dnum;
        }
    }
}

/// A 2 px line as spans clipped to the box (runs on one row are merged).
// Geometry: x/y/w/h and a/b/c are the names the math is written in.
#[allow(clippy::many_single_char_names)]
fn line(
    a: (i32, i32),
    b: (i32, i32),
    w: i32,
    h: i32,
    color: u32,
    span: &mut impl FnMut(i32, i32, i32, u32),
) {
    let (mut x, mut y) = (i64::from(a.0), i64::from(a.1));
    let (bx, by) = (i64::from(b.0), i64::from(b.1));
    let (dx, dy) = ((bx - x).abs(), -(by - y).abs());
    let (sx, sy) = (if x < bx { 1 } else { -1 }, if y < by { 1 } else { -1 });
    // A line far outside the box is skipped whole: no per-pixel walk over
    // thousands of clipped pixels at a high zoom.
    let (bw, bh) = (i64::from(w), i64::from(h));
    if (x < 0 && bx < 0) || (y < 0 && by < 0) || (x >= bw && bx >= bw) || (y >= bh && by >= bh) {
        return;
    }
    let mut err = dx + dy;
    let (mut run_y, mut run_l, mut run_r) = (y, x, x);
    let mut flush = |ry: i64, l: i64, r: i64| {
        let (l, r) = (l.max(0), (r + 1).min(bw - 1));
        for row in ry..=ry + 1 {
            if row >= 0 && row < bh && l <= r {
                span(
                    i32::try_from(row).unwrap_or(0),
                    i32::try_from(l).unwrap_or(0),
                    i32::try_from(r + 1).unwrap_or(0),
                    color,
                );
            }
        }
    };
    // Bounded walk: a projected edge is at most a few thousand pixels.
    for _ in 0..16_384 {
        if y == run_y {
            run_l = run_l.min(x);
            run_r = run_r.max(x);
        } else {
            flush(run_y, run_l, run_r);
            (run_y, run_l, run_r) = (y, x, x);
        }
        if x == bx && y == by {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x += sx;
        }
        if e2 <= dx {
            err += dx;
            y += sy;
        }
    }
    flush(run_y, run_l, run_r);
}

/// Draw `mesh` as seen by `view` into a `w` x `h` box.  `span(y, x0, x1,
/// argb)` receives each run of pixels: row `y`, columns `x0..x1`, always
/// inside the box.  `base` is the model colour (ARGB).
// Geometry: x/y/w/h and a/b/c are the names the math is written in.
#[allow(clippy::many_single_char_names)]
pub fn render(
    mesh: &Mesh,
    view: View,
    w: i32,
    h: i32,
    base: u32,
    mut span: impl FnMut(i32, i32, i32, u32),
) {
    if w <= 0 || h <= 0 || mesh.verts.len() > MAX_VERTS || mesh.tris.len() > MAX_TRIS {
        return;
    }
    let (sy, cy) = (i64::from(sin_q14(view.yaw)), i64::from(cos_q14(view.yaw)));
    let pitch = view.pitch.clamp(-PITCH_MAX, PITCH_MAX);
    let (sp, cp) = (i64::from(sin_q14(pitch)), i64::from(cos_q14(pitch)));
    let zoom = i64::from(view.zoom.clamp(ZOOM_MIN, ZOOM_MAX));
    // Pixels per model unit at the model's centre: the unit sphere takes
    // 84 % of the smaller side at zoom 100.
    let half = i64::from(w.min(h)) * 42 * zoom / 10_000;
    let (cx, cyc) = (i64::from(w) / 2, i64::from(h) / 2);

    // Rotated model coordinates, their screen positions in 1/16 px and
    // their inverse depths.
    let mut world: Vec<[i64; 3]> = Vec::with_capacity(mesh.verts.len());
    let mut screen: Vec<(i64, i64)> = Vec::with_capacity(mesh.verts.len());
    let mut inv: Vec<i64> = Vec::with_capacity(mesh.verts.len());
    for v in &mesh.verts {
        // Clamp: a hand-built `Mesh` may hold anything.
        let [x, y, z] = v.map(|c| i64::from(c.clamp(-4 * ONE, 4 * ONE)));
        let x1 = (x * cy + z * sy) >> 14;
        let z1 = (z * cy - x * sy) >> 14;
        let y2 = (y * cp - z1 * sp) >> 14;
        let z2 = (y * sp + z1 * cp) >> 14;
        world.push([x1, y2, z2]);
        let depth = (CAMERA - z2).max(i64::from(ONE) / 4);
        let px = cx * SUB + x1 * half * SUB * CAMERA / (depth * i64::from(ONE));
        let py = cyc * SUB - y2 * half * SUB * CAMERA / (depth * i64::from(ONE));
        screen.push((
            px.clamp(-SCREEN_MAX, SCREEN_MAX),
            py.clamp(-SCREEN_MAX, SCREEN_MAX),
        ));
        inv.push((INV_ONE / depth).min(1 << 27));
    }
    let corners = |t: [u16; 3]| {
        let at = |k: usize| usize::from(t[k]);
        (at(0) < world.len() && at(1) < world.len() && at(2) < world.len())
            .then(|| (at(0), at(1), at(2)))
    };

    if view.wire {
        // Every edge shows in a wireframe, so the order does not matter.
        let px = |p: (i64, i64)| {
            let c = |v: i64| i32::try_from(v.div_euclid(SUB)).unwrap_or(0);
            (c(p.0), c(p.1))
        };
        for t in &mesh.tris {
            let Some((ia, ib, ic)) = corners(*t) else {
                continue;
            };
            let pts = [px(screen[ia]), px(screen[ib]), px(screen[ic])];
            line(pts[0], pts[1], w, h, base, &mut span);
            line(pts[1], pts[2], w, h, base, &mut span);
            line(pts[2], pts[0], w, h, base, &mut span);
        }
        return;
    }

    // Solid: light every face, then resolve visibility per pixel, one row
    // at a time (a scanline depth buffer: two rows of `w`, no frame-sized
    // allocation).  Ordering whole faces by centroid depth, as this did
    // until 2026-11-28, let a hidden face of even a cube paint over a
    // visible one ("missing triangles"): a centroid says nothing about
    // which of two overlapping faces is in front at a given pixel.
    let mut faces: Vec<Face> = Vec::with_capacity(mesh.tris.len());
    for t in &mesh.tris {
        let Some((ia, ib, ic)) = corners(*t) else {
            continue;
        };
        let (a, b, c) = (world[ia], world[ib], world[ic]);
        let (u, v) = (
            [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
            [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
        );
        let mut n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let len = isqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]);
        if len == 0 {
            continue;
        }
        // Toward the viewer, whatever the winding.  The test is against
        // the ray from the face to the camera, not the z axis: under
        // perspective a visible face near the silhouette leans away from
        // the axis and would be lit from behind.
        if -n[0] * a[0] - n[1] * a[1] + n[2] * (CAMERA - a[2]) < 0 {
            n = [-n[0], -n[1], -n[2]];
        }
        let dot = (n[0] * LIGHT[0] + n[1] * LIGHT[1] + n[2] * LIGHT[2]) / len;
        let level = AMBIENT + dot.max(0) * (1024 - AMBIENT) / 1024;
        if let Some(f) = Face::new(
            [screen[ia], screen[ib], screen[ic]],
            [inv[ia], inv[ib], inv[ic]],
            h,
            shade(base, level),
            &mut [(); 3],
        ) {
            faces.push(f);
        }
    }
    resolve(&faces, w, h, &mut span);
}

/// Draw `mesh` flat or as a wireframe: `render`.  Until 2026-12-13 this
/// also coloured `Surface::Tissue` / `Surface::Lining` per pixel inside the
/// depth loop (84 ms for a 1000x396 colon frame); those surfaces now go
/// through `prepare` -> `Prepared::records_rows` -> `shade_rows` with a
/// baked atlas, and a span sink can no longer be asked for a texture.
pub fn render_surface(
    mesh: &Mesh,
    view: View,
    w: i32,
    h: i32,
    base: u32,
    _surface: Surface,
    span: impl FnMut(i32, i32, i32, u32),
) {
    render(mesh, view, w, h, base, span);
}

/// Nearest depth (model units along the view axis) a corner of a drawn
/// face may have in the inside view; a face with a nearer corner is left
/// out whole.  The view limits below keep every such face off the screen.
const INSIDE_NEAR: i64 = 40;
/// The inside view tilts at most this far, and zooms 100..=200 %.
const INSIDE_PITCH: i32 = 15;
/// Distance at which the eye's light has fallen to a half.
const INSIDE_REACH: i64 = 820;

/// Largest box side `prepare` takes (projected vertices are held inside
/// +-4095 px).
pub const MAX_BOX: i32 = 4096;

/// What the visibility step needs to know of the atlas.
struct AtlasGeo {
    w: i64,
    h: i64,
    levels: u32,
    base: [u32; MAX_LEVELS],
}

/// A textured face: per corner (u, v) in Q16, the light level and the
/// highlight level (both Q10), and the atlas level the face samples.
struct TexFace {
    face: Face,
    tex: [[i64; 4]; 3],
    level: u32,
}

impl TexFace {
    /// Row `y` into the row's depth buffer and records where this face is
    /// the nearest so far.
    #[allow(clippy::many_single_char_names)]
    fn scan(&self, y: i64, depth: &mut [i64], out: &mut [[u32; 2]], geo: &AtlasGeo) {
        let f = &self.face;
        let Some(c) = f.cover(y, i64::try_from(depth.len()).unwrap_or(0)) else {
            return;
        };
        let (mut num, dnum) = f.depth_walk(&c);
        let level = self.level.min(geo.levels.saturating_sub(1));
        let (lw, lh) = ((geo.w >> level).max(1), (geo.h >> level).max(1));
        let base = i64::from(geo.base[level as usize % MAX_LEVELS]);
        let t = &self.tex;
        for x in c.l..=c.r.min(out.len().saturating_sub(1)) {
            let z = num / f.area;
            num += dnum;
            if z <= depth[x] {
                continue;
            }
            depth[x] = z;
            // Perspective-correct: corner values weighted by edge value *
            // inverse depth.  The shift keeps weight (< 2^38) * value
            // (<= 2^16) inside an i64.
            let col = i64::try_from(x).unwrap_or(0);
            let wgt: [i64; 3] = core::array::from_fn(|i| {
                ((c.at_zero[i] + c.step[i] * col).max(0) * f.inv[i]) >> 24
            });
            let sum = wgt[0] + wgt[1] + wgt[2];
            let at = |k: usize| {
                if sum == 0 {
                    t[0][k]
                } else {
                    (wgt[0] * t[0][k] + wgt[1] * t[1][k] + wgt[2] * t[2][k]) / sum
                }
            };
            // Texel position in sixteenths, measured from texel centres:
            // u wraps (the atlas has a wrap column), v is clamped (it has
            // a repeated last row).
            let xs = ((at(0).clamp(0, 65536) * lw) >> 12) - 8;
            let ys = (((at(1).clamp(0, 65536) * lh) >> 12) - 8).max(0);
            let tx = xs.div_euclid(16).rem_euclid(lw);
            let ty = (ys / 16).min(lh - 1);
            let field = |v: i64| u32::try_from(v).unwrap_or(0);
            out[x] = pack(Record {
                texel: field(base + ty * (lw + 1) + tx),
                light: field(at(2).clamp(0, 1024)),
                gloss_add: gloss_add(at(3)),
                fx: field(xs.rem_euclid(16)),
                fy: field(ys % 16),
                level,
                drawn: true,
            });
        }
    }
}

/// A textured model projected for one view and box: everything the
/// visibility step needs, computed once per frame.  Rows can then be
/// resolved in any split (row bands on several cores, or a GPU rasterizer
/// later) and give the same records.
pub struct Prepared {
    faces: Vec<TexFace>,
    geo: AtlasGeo,
    w: i32,
    h: i32,
}

/// Screen positions (1/16 px), inverse depths and the positions lighting
/// is computed in, per vertex.
struct Projected {
    space: Vec<[i64; 3]>,
    screen: Vec<(i64, i64)>,
    inv: Vec<i64>,
}

/// The outside view of `render`: the model turned by yaw and pitch in
/// front of a camera at `CAMERA`.
#[allow(clippy::many_single_char_names)]
fn project_outside(mesh: &Mesh, view: View, w: i32, h: i32) -> Projected {
    let (sy, cy) = (i64::from(sin_q14(view.yaw)), i64::from(cos_q14(view.yaw)));
    let pitch = view.pitch.clamp(-PITCH_MAX, PITCH_MAX);
    let (sp, cp) = (i64::from(sin_q14(pitch)), i64::from(cos_q14(pitch)));
    let zoom = i64::from(view.zoom.clamp(ZOOM_MIN, ZOOM_MAX));
    let half = i64::from(w.min(h)) * 42 * zoom / 10_000;
    let (cx, cyc) = (i64::from(w) / 2, i64::from(h) / 2);
    let count = mesh.verts.len();
    let mut out = Projected {
        space: Vec::with_capacity(count),
        screen: Vec::with_capacity(count),
        inv: Vec::with_capacity(count),
    };
    for v in &mesh.verts {
        let [x, y, z] = v.map(|c| i64::from(c.clamp(-4 * ONE, 4 * ONE)));
        let x1 = (x * cy + z * sy) >> 14;
        let z1 = (z * cy - x * sy) >> 14;
        let y2 = (y * cp - z1 * sp) >> 14;
        let z2 = (y * sp + z1 * cp) >> 14;
        out.space.push([x1, y2, z2]);
        let depth = (CAMERA - z2).max(i64::from(ONE) / 4);
        let px = cx * SUB + x1 * half * SUB * CAMERA / (depth * i64::from(ONE));
        let py = cyc * SUB - y2 * half * SUB * CAMERA / (depth * i64::from(ONE));
        out.screen.push((
            px.clamp(-SCREEN_MAX, SCREEN_MAX),
            py.clamp(-SCREEN_MAX, SCREEN_MAX),
        ));
        out.inv.push((INV_ONE / depth).min(1 << 27));
    }
    out
}

/// The inside view of `Surface::Lining`: the eye is on the tube's axis at
/// `COLON_EYE_Z` and looks toward -z with a 90 degree field of view across
/// the longer side of the box.  `yaw` rolls the view about that axis (the
/// scope is twisted), `pitch` tilts it a little, `zoom` narrows the field.
/// `space` is eye space: x right, y up, depth along the view axis.
#[allow(clippy::many_single_char_names)]
fn project_inside(mesh: &Mesh, view: View, w: i32, h: i32) -> Projected {
    let (sr, cr) = (i64::from(sin_q14(view.yaw)), i64::from(cos_q14(view.yaw)));
    let pitch = view.pitch.clamp(-INSIDE_PITCH, INSIDE_PITCH);
    let (sp, cp) = (i64::from(sin_q14(pitch)), i64::from(cos_q14(pitch)));
    let zoom = i64::from(view.zoom.clamp(100, 200));
    // Pixels per unit of x/depth: 90 degrees across the longer side.
    let focal = i64::from(w.max(h)) * zoom / 200;
    let (cx, cyc) = (i64::from(w) / 2, i64::from(h) / 2);
    let count = mesh.verts.len();
    let mut out = Projected {
        space: Vec::with_capacity(count),
        screen: Vec::with_capacity(count),
        inv: Vec::with_capacity(count),
    };
    for v in &mesh.verts {
        let [x, y, z] = v.map(|c| i64::from(c.clamp(-4 * ONE, 4 * ONE)));
        let d0 = i64::from(COLON_EYE_Z) - z;
        // Roll about the axis, then tilt about x.
        let x1 = (x * cr - y * sr) >> 14;
        let y1 = (x * sr + y * cr) >> 14;
        let y2 = (y1 * cp - d0 * sp) >> 14;
        let depth = (y1 * sp + d0 * cp) >> 14;
        out.space.push([x1, y2, depth]);
        let d = depth.max(INSIDE_NEAR);
        let px = cx * SUB + x1 * focal * SUB / d;
        let py = cyc * SUB - y2 * focal * SUB / d;
        out.screen.push((
            px.clamp(-SCREEN_MAX, SCREEN_MAX),
            py.clamp(-SCREEN_MAX, SCREEN_MAX),
        ));
        // Depth in 1/16 units: the nearest corner stays under 2^27.
        out.inv.push((INV_ONE / (d * 16)).min(1 << 27));
    }
    out
}

/// Project and light textured model `t` for `view` in a `w` x `h` box.
/// `None` for a box with no pixels or a side over `MAX_BOX`, for
/// `Surface::Flat` and for a wireframe view (those are `render`).
///
/// `Surface::Tissue` is the outside view, lit smoothly from per-vertex
/// normals by the fixed light; `Surface::Lining` is the inside view, lit
/// like an endoscope: the light is at the eye and fades with distance, so
/// the far lumen is dark.
#[allow(clippy::many_single_char_names)]
pub fn prepare(t: &Textured, view: View, w: i32, h: i32, surface: Surface) -> Option<Prepared> {
    let mesh = &t.mesh;
    let count = mesh.verts.len();
    if w <= 0 || h <= 0 || w > MAX_BOX || h > MAX_BOX || surface == Surface::Flat || view.wire {
        return None;
    }
    if count > MAX_VERTS || mesh.tris.len() > MAX_TRIS || t.uv.len() != count {
        return None;
    }
    if t.weld.len() != count || t.atlas.levels == 0 {
        return None;
    }
    let inside = surface == Surface::Lining;
    let pr = if inside {
        project_inside(mesh, view, w, h)
    } else {
        project_outside(mesh, view, w, h)
    };
    let corners = |tri: [u16; 3]| {
        let at = |k: usize| usize::from(tri[k]);
        (at(0) < count && at(1) < count && at(2) < count).then(|| [at(0), at(1), at(2)])
    };
    // Vertex normals: the sum of the normals of the faces around a vertex
    // (larger faces weigh more), summed per SOURCE vertex so the copies at
    // the seam and the poles share one normal.
    let weld = |i: usize| usize::from(t.weld[i]).min(count - 1);
    let mut normal: Vec<[i64; 3]> = alloc::vec![[0; 3]; count];
    for tri in &mesh.tris {
        let Some(ids) = corners(*tri) else {
            continue;
        };
        let (a, b, c) = (pr.space[ids[0]], pr.space[ids[1]], pr.space[ids[2]]);
        let (u, v) = (
            [b[0] - a[0], b[1] - a[1], b[2] - a[2]],
            [c[0] - a[0], c[1] - a[1], c[2] - a[2]],
        );
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        for id in ids {
            for k in 0..3 {
                normal[weld(id)][k] += n[k];
            }
        }
    }
    // (light, highlight) per vertex, both Q10.
    let lit: Vec<(i64, i64)> = if inside {
        // The light is at the eye, so "toward the light" is "toward the
        // eye"; the normal is turned to the side the eye is on.
        (0..count)
            .map(|i| {
                let (n, p) = (normal[weld(i)], pr.space[i]);
                let len = isqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).max(1);
                let dist = isqrt(p[0] * p[0] + p[1] * p[1] + p[2] * p[2]).max(1);
                // Cosine between the normal and the ray to the eye, Q10.
                let facing = (-(n[0] * p[0] + n[1] * p[1] + n[2] * p[2]) / len * 1024 / dist).abs();
                let reach = INSIDE_REACH * INSIDE_REACH;
                let fade = 1024 * reach / (reach + dist * dist);
                let level = (260 + facing.min(1024) * 1500 / 1024) * fade / 1024;
                (level.min(1024), facing.min(1024) * fade / 1024)
            })
            .collect()
    } else {
        // The mesh's winding is consistent but its direction is not known,
        // so the whole set of normals is turned outward once.
        let mut mid = [0i64; 3];
        for p in &pr.space {
            for k in 0..3 {
                mid[k] += p[k];
            }
        }
        let div = i64::try_from(count.max(1)).unwrap_or(1);
        let mid = mid.map(|s| s / div);
        let outward: i64 = (0..count)
            .map(|i| {
                let (p, n) = (pr.space[i], normal[weld(i)]);
                ((0..3).map(|k| (p[k] - mid[k]) * (n[k] >> 10)).sum::<i64>()).signum()
            })
            .sum();
        let flip = if outward < 0 { -1 } else { 1 };
        (0..count)
            .map(|i| {
                let n = normal[weld(i)].map(|c| c * flip);
                let len = isqrt(n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).max(1);
                let toward = |d: [i64; 3]| ((n[0] * d[0] + n[1] * d[1] + n[2] * d[2]) / len).max(0);
                (
                    AMBIENT + toward(LIGHT) * (1024 - AMBIENT) / 1024,
                    toward(HALFWAY),
                )
            })
            .collect()
    };
    let mut geo = AtlasGeo {
        w: i64::from(t.atlas.w),
        h: i64::from(t.atlas.h),
        levels: t.atlas.levels.min(u32::try_from(MAX_LEVELS).unwrap_or(8)),
        base: [0; MAX_LEVELS],
    };
    for (l, slot) in geo.base.iter_mut().enumerate() {
        *slot = t.atlas.level_base(u32::try_from(l).unwrap_or(0));
    }
    let mut faces: Vec<TexFace> = Vec::with_capacity(mesh.tris.len());
    for tri in &mesh.tris {
        let Some([ia, ib, ic]) = corners(*tri) else {
            continue;
        };
        if inside
            && (pr.space[ia][2] < INSIDE_NEAR
                || pr.space[ib][2] < INSIDE_NEAR
                || pr.space[ic][2] < INSIDE_NEAR)
        {
            continue;
        }
        let corner = |i: usize| {
            [
                i64::from(t.uv[i][0]),
                i64::from(t.uv[i][1]),
                lit[i].0,
                lit[i].1,
            ]
        };
        let mut tex = [corner(ia), corner(ib), corner(ic)];
        let Some(face) = Face::new(
            [pr.screen[ia], pr.screen[ib], pr.screen[ic]],
            [pr.inv[ia], pr.inv[ib], pr.inv[ic]],
            h,
            0,
            &mut tex,
        ) else {
            continue;
        };
        // The level whose texels are nearest one pixel in size: twice the
        // face's area in level-0 texels against twice its area in pixels
        // (`face.area` is in 1/16 px squared).  One level per face: far
        // rings of the colon sample a smaller level and do not crawl while
        // the view rolls.
        let uv_area = ((tex[1][0] - tex[0][0]) * (tex[2][1] - tex[0][1])
            - (tex[1][1] - tex[0][1]) * (tex[2][0] - tex[0][0]))
            .abs();
        let texels = ((uv_area >> 8) * geo.w * geo.h) >> 24;
        let mut level = 0u32;
        while level + 1 < geo.levels && texels * 256 >= (face.area * 2) << (2 * level) {
            level += 1;
        }
        faces.push(TexFace { face, tex, level });
    }
    Some(Prepared { faces, geo, w, h })
}

impl Prepared {
    /// The box this was prepared for.
    pub fn size(&self) -> (i32, i32) {
        (self.w, self.h)
    }

    /// Records of rows `y0..y1` into `out`, row after row (`w` records
    /// each), depth-resolved; a pixel no face covers is `[0, 0]` (not
    /// drawn).  Pure: any split of the rows gives the same records.  Rows
    /// outside the box are skipped and a row `out` has no room for is not
    /// started.
    pub fn records_rows(&self, y0: i32, y1: i32, out: &mut [[u32; 2]]) {
        let (y0, y1) = (y0.max(0), y1.min(self.h));
        let width = usize::try_from(self.w).unwrap_or(0);
        if y0 >= y1 || width == 0 {
            return;
        }
        let mut depth: Vec<i64> = alloc::vec![0; width];
        for (y, row) in (i64::from(y0)..i64::from(y1)).zip(out.chunks_exact_mut(width)) {
            row.fill([0, 0]);
            depth.fill(0);
            for f in &self.faces {
                if f.face.rows.0 <= y && y <= f.face.rows.1 {
                    f.scan(y, &mut depth, row, &self.geo);
                }
            }
        }
    }
}

/// The colours of `records` into `out` (`shade_record` per pixel; the
/// shorter of the two slices decides how many).
pub fn shade_rows(atlas: &Atlas, records: &[[u32; 2]], out: &mut [u32]) {
    for (px, rec) in out.iter_mut().zip(records) {
        *px = shade_record(&atlas.texels, atlas.w, *rec);
    }
}

/// The scanline pass: per row, every face that crosses it goes through the
/// depth test, then the row leaves as one span per run of a colour.
fn resolve(faces: &[Face], w: i32, h: i32, span: &mut impl FnMut(i32, i32, i32, u32)) {
    let width = usize::try_from(w).unwrap_or(0);
    let mut depth: Vec<i64> = alloc::vec![0; width];
    let mut colour: Vec<u32> = alloc::vec![0; width];
    for y in 0..i64::from(h) {
        let mut any = false;
        for f in faces {
            if f.rows.0 <= y && y <= f.rows.1 {
                f.scan(y, &mut depth, &mut colour);
                any = true;
            }
        }
        if !any {
            continue;
        }
        // One span per run of a colour; 0 is "nothing drawn" (every shade
        // is opaque).
        let row = i32::try_from(y).unwrap_or(0);
        let mut x = 0;
        while x < width {
            let c = colour[x];
            let start = x;
            while x < width && colour[x] == c {
                x += 1;
            }
            if c != 0 {
                span(
                    row,
                    i32::try_from(start).unwrap_or(0),
                    i32::try_from(x).unwrap_or(0),
                    c,
                );
            }
        }
        depth.fill(0);
        colour.fill(0);
    }
}

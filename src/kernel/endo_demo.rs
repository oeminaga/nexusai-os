//! Synthetic endoscopy video for the medical GUI demos (2026-11-07, operator:
//! "add GUI for endoscopy and uro-endoscopy ... videos and some AI demos").
//!
//! Pure leaf - no hardware, no clock, no allocation beyond the caller's
//! buffer - so the host tests pin it.  Two scripted scope views, both a
//! circular field of view on a 320x240 luminance frame:
//!
//! * `Gi`  - a lumen fly-through (folds ring past the camera) with a polyp
//!   and an erosion that come into view during the loop;
//! * `Uro` - a bladder survey (wall with vessels) with a ureteric orifice, a
//!   papillary lesion and a calculus.
//!
//! The lesion positions come from ONE function (`findings`) that both the
//! renderer draws from and the overlay reads, so the "AI" boxes sit exactly on
//! what the picture shows.  This is a scripted demonstration, NOT inference:
//! every screen that shows the overlay says so.

/// Frame geometry (luminance, one byte per pixel).
pub const W: usize = 320;
pub const H: usize = 240;
/// Frames per scripted loop (10 fps -> 120 s).
pub const LOOP_FRAMES: u32 = 1200;
/// The scripts below are written in 0.2-second script ticks (600 per loop);
/// a real frame is half a tick, so every finding dwells twice as long (a scope
/// lingers on a lesion) and the loop is two minutes.
const TICK_DIV: u32 = 2;
/// Radius of the circular field of view.
const FOV_R: i32 = 118;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    Gi,
    Uro,
    /// Gastroscopy: oesophagus -> stomach (ulcer, antral polyp) -> pylorus -> duodenum.
    Gastro,
    /// Colonoscopy: rectum -> sigmoid (diverticulum) -> polyp -> caecum.
    Colon,
    /// Urethrocystoscopy: bladder survey with orifice and papillary tumour.
    Cysto,
    /// TURBT: papillary tumour resected with a loop, then the resection bed.
    Turbt,
    /// TURP: prostatic urethra, lobes, verumontanum, resection bed.
    Turp,
}

impl Style {
    /// Lumen fly-through (true) or open-wall survey (false).
    fn tunnel(self) -> bool {
        matches!(self, Style::Gi | Style::Gastro | Style::Colon | Style::Turp)
    }
}

/// Display palette for a luminance frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Palette {
    #[default]
    Gray,
    /// Mucosa: dark red -> salmon -> pale yellow-pink.
    Gi,
    /// Bladder under saline: dark slate -> pink-white with a cool cast.
    Uro,
    // Procedure palettes: the widget's `palette=` also selects the scripted
    // procedure for the AI overlay (see `style`).
    Gastro,
    Colon,
    Cysto,
    Turbt,
    Turp,
}

impl Palette {
    /// The scripted procedure a palette stands for (`None` = plain gray).
    pub fn style(self) -> Option<Style> {
        match self {
            Palette::Gray => None,
            Palette::Gi => Some(Style::Gi),
            Palette::Uro => Some(Style::Uro),
            Palette::Gastro => Some(Style::Gastro),
            Palette::Colon => Some(Style::Colon),
            Palette::Cysto => Some(Style::Cysto),
            Palette::Turbt => Some(Style::Turbt),
            Palette::Turp => Some(Style::Turp),
        }
    }
}

/// One scripted finding in frame coordinates (box = centre +- radius).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finding {
    pub cx: i32,
    pub cy: i32,
    pub r: i32,
    pub label: &'static str,
    /// Confidence in percent (a scripted ramp, not a measurement).
    pub conf: u8,
}

/// At most this many findings are visible at once.
pub const MAX_FINDINGS: usize = 2;

fn lerp(a: i32, b: i32, num: i32, den: i32) -> i32 {
    a + (b - a) * num / den.max(1)
}

/// Findings visible at `frame_no` (any value; wraps at `LOOP_FRAMES`).
pub fn findings(style: Style, frame_no: u32) -> [Option<Finding>; MAX_FINDINGS] {
    let f = ((frame_no % LOOP_FRAMES) / TICK_DIV) as i32;
    let mut out = [None; MAX_FINDINGS];
    match style {
        Style::Gi => {
            // Polyp: drifts toward the camera, growing as it is approached.
            if (100..230).contains(&f) {
                let t = f - 100;
                out[0] = Some(Finding {
                    cx: lerp(225, 190, t, 130),
                    cy: lerp(150, 135, t, 130),
                    r: lerp(10, 36, t, 130),
                    label: "Polyp",
                    conf: lerp(61, 95, t, 130) as u8,
                });
            }
            // Erosion on the far wall.
            if (340..440).contains(&f) {
                let t = f - 340;
                out[1] = Some(Finding {
                    cx: lerp(115, 105, t, 100),
                    cy: 100,
                    r: lerp(18, 24, t, 100),
                    label: "Erosion",
                    conf: lerp(74, 88, t, 100) as u8,
                });
            }
        }
        Style::Uro => {
            if (40..140).contains(&f) {
                out[0] = Some(Finding {
                    cx: 120,
                    cy: 132,
                    r: 15,
                    label: "Ureteric orifice",
                    conf: lerp(82, 93, f - 40, 100) as u8,
                });
            }
            if (200..320).contains(&f) {
                let t = f - 200;
                out[0] = Some(Finding {
                    cx: lerp(215, 190, t, 120),
                    cy: lerp(105, 112, t, 120),
                    r: lerp(22, 32, t, 120),
                    label: "Papillary lesion",
                    conf: lerp(66, 92, t, 120) as u8,
                });
            }
            if (400..520).contains(&f) {
                out[0] = Some(Finding {
                    cx: 150,
                    cy: 150,
                    r: 17,
                    label: "Calculus",
                    conf: lerp(80, 91, f - 400, 120) as u8,
                });
            }
        }
        Style::Gastro => {
            if (150..260).contains(&f) {
                let t = f - 150;
                out[0] = Some(Finding {
                    cx: lerp(205, 185, t, 110),
                    cy: lerp(140, 132, t, 110),
                    r: lerp(14, 30, t, 110),
                    label: "Gastric ulcer",
                    conf: lerp(70, 93, t, 110) as u8,
                });
            }
            if (260..360).contains(&f) {
                let t = f - 260;
                out[0] = Some(Finding {
                    cx: lerp(205, 175, t, 100),
                    cy: lerp(145, 135, t, 100),
                    r: lerp(10, 30, t, 100),
                    label: "Polyp",
                    conf: lerp(64, 92, t, 100) as u8,
                });
            }
        }
        Style::Colon => {
            if (80..170).contains(&f) {
                out[0] = Some(Finding {
                    cx: 110,
                    cy: 150,
                    r: 16,
                    label: "Diverticulum",
                    conf: lerp(78, 90, f - 80, 90) as u8,
                });
            }
            if (220..340).contains(&f) {
                let t = f - 220;
                out[0] = Some(Finding {
                    cx: lerp(225, 190, t, 120),
                    cy: lerp(150, 135, t, 120),
                    r: lerp(10, 36, t, 120),
                    label: "Polyp",
                    conf: lerp(61, 95, t, 120) as u8,
                });
            }
        }
        Style::Cysto => {
            if (40..140).contains(&f) {
                out[0] = Some(Finding {
                    cx: 120,
                    cy: 132,
                    r: 15,
                    label: "Ureteric orifice",
                    conf: lerp(82, 93, f - 40, 100) as u8,
                });
            }
            if (200..330).contains(&f) {
                let t = f - 200;
                out[0] = Some(Finding {
                    cx: lerp(215, 190, t, 130),
                    cy: lerp(105, 112, t, 130),
                    r: lerp(22, 32, t, 130),
                    label: "Papillary tumour",
                    conf: lerp(66, 92, t, 130) as u8,
                });
            }
        }
        Style::Turbt => {
            // The tumour is approached, then shrinks as the loop resects it.
            if (40..250).contains(&f) {
                let r = if f < 130 {
                    lerp(26, 36, f - 40, 90)
                } else {
                    lerp(36, 10, f - 130, 120)
                };
                out[0] = Some(Finding {
                    cx: 190,
                    cy: 115,
                    r,
                    label: "Papillary tumour",
                    conf: lerp(70, 93, (f - 40).min(90), 90) as u8,
                });
            }
            if (250..420).contains(&f) {
                out[0] = Some(Finding {
                    cx: 190,
                    cy: 115,
                    r: 28,
                    label: "Resection bed",
                    conf: lerp(80, 90, f - 250, 170) as u8,
                });
            }
        }
        Style::Turp => {
            if (40..220).contains(&f) {
                let t = f - 40;
                let r = lerp(26, 48, t, 180);
                let conf = lerp(80, 92, t, 180) as u8;
                out[0] = Some(Finding {
                    cx: 92,
                    cy: 125,
                    r,
                    label: "Prostatic lobe",
                    conf,
                });
                out[1] = Some(Finding {
                    cx: 228,
                    cy: 125,
                    r,
                    label: "Prostatic lobe",
                    conf,
                });
            }
            if (220..300).contains(&f) {
                out[0] = Some(Finding {
                    cx: 160,
                    cy: 172,
                    r: 14,
                    label: "Verumontanum",
                    conf: lerp(84, 92, f - 220, 80) as u8,
                });
            }
            if (300..470).contains(&f) {
                out[0] = Some(Finding {
                    cx: 160,
                    cy: 120,
                    r: lerp(20, 40, f - 300, 170),
                    label: "Resection bed",
                    conf: lerp(78, 90, f - 300, 170) as u8,
                });
            }
        }
    }
    out
}

/// Scripted procedure stage for the case log, by frame (seconds = frame/10).
pub fn stage(style: Style, frame_no: u32) -> &'static str {
    let f = (frame_no % LOOP_FRAMES) / TICK_DIV;
    match (style, f) {
        (Style::Gi, 0..=99) => "Advancing",
        (Style::Gi, 100..=229) => "Polyp in view",
        (Style::Gi, 230..=339) => "Survey",
        (Style::Gi, 340..=439) => "Erosion in view",
        (Style::Gi, _) => "Withdrawal",
        (Style::Uro, 0..=39) => "Entering bladder",
        (Style::Uro, 40..=139) => "Ureteric orifice",
        (Style::Uro, 140..=199) => "Wall survey",
        (Style::Uro, 200..=319) => "Papillary lesion",
        (Style::Uro, 320..=399) => "Wall survey",
        (Style::Uro, 400..=519) => "Calculus",
        (Style::Uro, _) => "Withdrawal",
        (Style::Gastro, 0..=79) => "Oesophagus",
        (Style::Gastro, 80..=149) => "Gastric body",
        (Style::Gastro, 150..=259) => "Ulcer in view",
        (Style::Gastro, 260..=359) => "Antral polyp",
        (Style::Gastro, 360..=439) => "Pylorus",
        (Style::Gastro, 440..=539) => "Duodenum",
        (Style::Gastro, _) => "Withdrawal",
        (Style::Colon, 0..=79) => "Rectum",
        (Style::Colon, 80..=169) => "Sigmoid colon",
        (Style::Colon, 170..=219) => "Descending colon",
        (Style::Colon, 220..=339) => "Polyp in view",
        (Style::Colon, 340..=439) => "Transverse colon",
        (Style::Colon, 440..=519) => "Caecum",
        (Style::Colon, _) => "Withdrawal",
        (Style::Cysto, 0..=39) => "Urethra",
        (Style::Cysto, 40..=139) => "Ureteric orifice",
        (Style::Cysto, 140..=199) => "Wall survey",
        (Style::Cysto, 200..=329) => "Tumour in view",
        (Style::Cysto, 330..=419) => "Wall survey",
        (Style::Cysto, _) => "Withdrawal",
        (Style::Turbt, 0..=39) => "Inspection",
        (Style::Turbt, 40..=129) => "Tumour in view",
        (Style::Turbt, 130..=249) => "Resecting",
        (Style::Turbt, 250..=419) => "Resection bed",
        (Style::Turbt, _) => "Haemostasis check",
        (Style::Turp, 0..=39) => "Urethra",
        (Style::Turp, 40..=219) => "Prostatic lobes",
        (Style::Turp, 220..=299) => "Verumontanum",
        (Style::Turp, 300..=469) => "Resecting",
        (Style::Turp, _) => "Haemostasis check",
    }
}

// ── pixels ──────────────────────────────────────────────────────────────

fn hash(x: u32, y: u32, seed: u32) -> u32 {
    let mut v = x
        .wrapping_mul(2_654_435_761)
        .wrapping_add(y.wrapping_mul(40_503))
        .wrapping_mul(977)
        .wrapping_add(seed.wrapping_mul(31));
    v ^= v << 13;
    v ^= v >> 17;
    v ^= v << 5;
    v
}

/// Triangle wave 0..=255 with the given period.
fn tri(p: i32, period: i32) -> i32 {
    let q = p.rem_euclid(period.max(2));
    let half = period / 2;
    let d = if q < half { q } else { period - q };
    d * 255 / half.max(1)
}

/// Smooth-ish value noise, 0..=255, on a `cell`-pixel grid (bilinear).
fn vnoise(x: i32, y: i32, cell: i32, seed: u32) -> i32 {
    let (gx, gy) = (x.div_euclid(cell), y.div_euclid(cell));
    let (fx, fy) = (x.rem_euclid(cell), y.rem_euclid(cell));
    let n = |ix: i32, iy: i32| (hash(ix as u32, iy as u32, seed) & 0xff) as i32;
    let top = n(gx, gy) * (cell - fx) + n(gx + 1, gy) * fx;
    let bot = n(gx, gy + 1) * (cell - fx) + n(gx + 1, gy + 1) * fx;
    (top * (cell - fy) + bot * fy) / (cell * cell)
}

/// Render one frame of `style` at `frame_no` into `buf` (`W * H` bytes).
/// Deterministic from `(style, frame_no, seed)`.
pub fn render(buf: &mut [u8], style: Style, frame_no: u32, seed: u32) {
    render_sized(buf, W, H, style, frame_no, 0, 1, seed);
}

/// Sub-frame motion offsets for the stream render (2026-11-21).  All zero
/// at phase 0, so the unphased frame is reproduced bit for bit.
#[derive(Clone, Copy, Default)]
struct Sub {
    /// Added to the tunnel depth term `z * 4`: the camera advances 12 such
    /// units per 10 fps frame, so 12 * phase / phases is the in-between.
    z4: i32,
    /// Added to the irrigation-particle drift (2 px per frame).
    part: i32,
}

/// `render` at any size, with sub-frame motion (2026-11-21, the demo video
/// stream: 30 / 60 fps from a script written in 10 fps frames).
///
/// The script keeps its 320x240 coordinate space: every output pixel is the
/// script pixel it maps back to (nearest), so `findings()` stays valid for
/// any size and a 320x240 phase-0 render is byte-identical to the original.
/// Enlarging adds no detail - the stream's hardware scaler would only blur
/// what a costlier per-pixel render produced - so a script pixel is computed
/// once and reused across the run of output pixels and rows that map to it;
/// the cost stays that of the 320x240 frame whatever the output size.
///
/// `phase` in `0..phases` subdivides the 100 ms between `frame_no` and
/// `frame_no + 1`: the tunnel advance, the camera sway and the irrigation
/// drift are interpolated, so each stream frame is a new picture.  Lesion
/// positions stay keyed on the 10 fps frame (they come from `findings`).
#[allow(clippy::too_many_arguments)]
pub fn render_sized(
    buf: &mut [u8],
    w: usize,
    h: usize,
    style: Style,
    frame_no: u32,
    phase: u32,
    phases: u32,
    seed: u32,
) {
    if w == 0 || h == 0 || buf.len() < w * h {
        return;
    }
    Frame::new(w, h, style, frame_no, phase, phases, seed).rows(&mut buf[..w * h], 0);
}

/// One stream frame's per-frame terms, so its rows can be rendered in
/// independent tiles (2026-11-23).
///
/// Board gate G0 measured the whole-frame render at 14.07 ms on the boot
/// A55 (budget 4 ms; a 60 fps frame is 16.7 ms), so the board renders row
/// tiles on the worker pool (`demo_stream_hd`).  A pixel depends only on
/// these terms and its own position, never on a neighbour, so any cut into
/// tiles reproduces `render_sized` byte for byte
/// (`frame_rendered_in_row_tiles_equals_the_whole_frame`).
pub struct Frame {
    w: usize,
    h: usize,
    style: Style,
    f: i32,
    seed: u32,
    fnd: [Option<Finding>; MAX_FINDINGS],
    sway_x: i32,
    sway_y: i32,
    sub: Sub,
}

impl Frame {
    pub fn new(
        w: usize,
        h: usize,
        style: Style,
        frame_no: u32,
        phase: u32,
        phases: u32,
        seed: u32,
    ) -> Frame {
        let n = phases.max(1) as i32;
        let p = (phase as i32).clamp(0, n - 1);
        let f = (frame_no % LOOP_FRAMES) as i32;
        let f1 = ((frame_no + 1) % LOOP_FRAMES) as i32;
        // Camera sway: the field centre wanders a little.
        let sway = |f: i32| {
            (
                (tri(f * 5, 120) - 128) / 12,
                (tri(f * 4 + 40, 90) - 128) / 14,
            )
        };
        let (ax, ay) = sway(f);
        let (bx, by) = sway(f1);
        Frame {
            w,
            h,
            style,
            f,
            seed,
            fnd: findings(style, frame_no),
            sway_x: lerp(ax, bx, p, n),
            sway_y: lerp(ay, by, p, n),
            sub: Sub {
                z4: 12 * p / n,
                part: 2 * p / n,
            },
        }
    }

    /// Render output rows `oy0 ..` into `out`, which holds whole rows
    /// (`w` bytes each).  Rows past the frame, or a slice that is not a
    /// whole number of rows, leave `out` untouched.
    pub fn rows(&self, out: &mut [u8], oy0: usize) {
        let (w, h) = (self.w, self.h);
        if w == 0 || !out.len().is_multiple_of(w) || oy0 + out.len() / w > h {
            return;
        }
        let mut prev_y = usize::MAX;
        for (i, oy) in (oy0..oy0 + out.len() / w).enumerate() {
            let y = oy * H / h;
            let row = i * w;
            if y == prev_y {
                // Same script row as the output row above: copy it.  (The
                // first row of a tile is always computed, never copied from
                // another tile's memory.)
                out.copy_within(row - w..row, row);
                continue;
            }
            prev_y = y;
            let mut prev_x = usize::MAX;
            for ox in 0..w {
                let x = ox * W / w;
                if x == prev_x {
                    out[row + ox] = out[row + ox - 1];
                    continue;
                }
                prev_x = x;
                let (x, y) = (x as i32, y as i32);
                let dx = x - (W as i32 / 2);
                let dy = y - (H as i32 / 2);
                let r2 = dx * dx + dy * dy;
                let v = if r2 > FOV_R * FOV_R {
                    0
                } else {
                    scene_px(
                        self.style,
                        x,
                        y,
                        dx - self.sway_x,
                        dy - self.sway_y,
                        self.f,
                        self.seed,
                        &self.fnd,
                        self.sub,
                    )
                };
                // Soft vignette toward the edge of the field.
                let edge = (FOV_R * FOV_R - r2).max(0);
                let vig = if edge < 900 {
                    120 + edge * 135 / 900
                } else {
                    255
                };
                out[row + ox] = (v * vig / 255).clamp(0, 255) as u8;
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn scene_px(
    style: Style,
    x: i32,
    y: i32,
    dx: i32,
    dy: i32,
    f: i32,
    seed: u32,
    fnd: &[Option<Finding>; MAX_FINDINGS],
    sub: Sub,
) -> i32 {
    let r = ((dx * dx + dy * dy) as u32).isqrt() as i32;
    let mut v = match style {
        st if st.tunnel() => {
            // Tunnel: depth coordinate falls off with radius; folds are rings
            // that stream outward as the camera advances.
            // Domain-warped so the folds are organic, not concentric circles.
            let warp = (vnoise(dx + 300, dy + 300, 46, seed) - 128) / 5;
            let pulse = (tri(f * 3, 240) - 128) / 14; // slow peristaltic breathing
            let z = 9000 / (r + 12) + f * 3 + warp + pulse;
            // Fold period/contrast per organ: colonic haustra are deep and
            // close, the stomach is smoother, the prostatic urethra smoother still.
            let (period, amp) = match st {
                Style::Colon => (130, 110),
                Style::Gastro => (230, 55),
                Style::Turp => (320, 30),
                _ => (150, 80),
            };
            let ring = tri(z * 4 + sub.z4, period);
            let shade = 255 - amp + ring * amp / 255;
            let base = (28 + r * 3 / 2).min(215);
            let mucosa = base * shade / 255 + (vnoise(x, y, 5, seed) - 128) / 10;
            // A faint vessel net on the wall.
            let ves = (vnoise(x * 2 + f, y * 2, 13, seed ^ 0x55) - 128).abs();
            if ves < 3 && r > 40 {
                mucosa - 14
            } else {
                mucosa
            }
        }
        _ => {
            let wall = 178 + (vnoise(x + f / 2, y, 36, seed) - 128) / 5;
            // Vessels: thin soft branching lines, a little darker.
            let v1 = (vnoise(x + f / 2, y, 19, seed ^ 0x77) - 128).abs();
            let pat = if v1 < 2 {
                -18
            } else if v1 < 4 {
                -7
            } else {
                0
            };
            wall + pat + (vnoise(x, y, 3, seed ^ 3) - 128) / 20
        }
    };
    for fi in fnd.iter().flatten() {
        v = lesion_px(v, x, y, f, fi);
    }
    // Wet-tissue sheen: sparse specular glints that slide with the camera.
    if vnoise(x * 2 + f * 3, y * 2 - f, 7, seed ^ 0x99) > 242 {
        v += 55;
    }
    // Saline/irrigation: drifting bright particles in the urological views.
    if matches!(
        style,
        Style::Uro | Style::Cysto | Style::Turbt | Style::Turp
    ) && hash(
        ((x + f * 2 + sub.part) / 2) as u32,
        ((y + f) / 2) as u32,
        seed ^ 0x5a,
    )
    .is_multiple_of(900)
    {
        v += 45;
    }
    // Resection loop: a bright wire ring working on the target.
    if loop_active(style, f / TICK_DIV as i32) {
        if let Some(fi) = fnd.iter().flatten().next() {
            let lx = fi.cx + (tri(f * 6, 60) - 128) / 8;
            let ly = fi.cy + (tri(f * 5 + 20, 50) - 128) / 8;
            let d = (((x - lx) * (x - lx) + (y - ly) * (y - ly)) as u32).isqrt() as i32;
            if (d - 15).abs() <= 1 {
                v = 250;
            }
        }
    }
    v
}

/// The loop is in view while tissue is being resected.
fn loop_active(style: Style, f: i32) -> bool {
    match style {
        Style::Turbt => (130..250).contains(&f),
        Style::Turp => (300..470).contains(&f),
        _ => false,
    }
}

/// Lesion appearance at pixel (x, y); `v` is the background luminance.
fn lesion_px(v: i32, x: i32, y: i32, f: i32, fi: &Finding) -> i32 {
    let (dx, dy) = (x - fi.cx, y - fi.cy);
    let d2 = dx * dx + dy * dy;
    let r2 = fi.r * fi.r;
    match fi.label {
        "Polyp" | "Prostatic lobe" | "Verumontanum" => {
            if d2 > r2 {
                return v;
            }
            // Dome: lit centre, shaded lower-right flank, specular highlight
            // up-left.  Clearly paler than the wall so it reads as a mass.
            let flank = ((dx + dy).max(0) * 55) / (2 * fi.r).max(1);
            let shade = (255 - d2 * 60 / r2.max(1) - flank).max(120);
            let hx = dx + fi.r / 3;
            let hy = dy + fi.r / 3;
            let spec = if hx * hx + hy * hy < (fi.r * fi.r) / 18 {
                55
            } else {
                0
            };
            (v + 80) * shade / 255 + spec
        }
        "Erosion" | "Resection bed" => {
            // Erosion: irregular dark patch with a pale rim.
            let wob = (vnoise(x, y, 4, 9) - 128) / 8;
            let rr = fi.r + wob;
            if d2 < rr * rr * 70 / 100 {
                (v - 55).max(45)
            } else if d2 < rr * rr {
                v + 30
            } else {
                v
            }
        }
        "Gastric ulcer" => {
            // Crater: pale fibrin base, dark margin, raised pale rim.
            let wob = (vnoise(x, y, 4, 11) - 128) / 10;
            let rr = fi.r + wob;
            if d2 < rr * rr * 30 / 100 {
                v + 60
            } else if d2 < rr * rr * 75 / 100 {
                v - 50
            } else if d2 < rr * rr {
                v + 25
            } else {
                v
            }
        }
        "Diverticulum" => {
            // Round dark mouth with a soft collar.
            if d2 < r2 * 55 / 100 {
                v - 95
            } else if d2 < r2 {
                v + 15
            } else {
                v
            }
        }
        "Ureteric orifice" => {
            // Dark oval hole with a lighter collar.
            let hole =
                dx * dx * 100 / (fi.r * fi.r / 2).max(1) + dy * dy * 100 / (fi.r * fi.r / 5).max(1);
            if hole < 100 {
                v - 95
            } else if d2 < r2 {
                v + 22
            } else {
                v
            }
        }
        "Papillary lesion" | "Papillary tumour" => {
            // Fronds: several bright blobs that sway.
            let mut add = 0;
            for k in 0..6i32 {
                let ang = (k * 53 + f) % 360;
                let ox = (tri(ang, 360) - 128) * fi.r / 200;
                let oy = (tri(ang + 90, 360) - 128) * fi.r / 200;
                let (bx, by) = (x - fi.cx - ox, y - fi.cy - oy);
                let br = fi.r / 3 + 2;
                if bx * bx + by * by < br * br {
                    add = add.max(70 - (bx * bx + by * by) * 50 / (br * br));
                }
            }
            v + add
        }
        "Calculus" => {
            // Calculus: hard bright ellipse with a sharp edge.
            let e = dx * dx * 100 / (fi.r * fi.r).max(1) + dy * dy * 160 / (fi.r * fi.r).max(1);
            if e < 100 {
                (205 + (255 - 205) * (100 - e) / 100).min(255)
            } else {
                v
            }
        }
        _ => v,
    }
}

/// Luminance -> ARGB for `palette`.
pub fn colorize(p: Palette, v: u8) -> u32 {
    // Zero (outside the circular field) is always black.
    if v == 0 {
        return 0xFF00_0000;
    }
    let l = u32::from(v);
    let (r, g, b) = match p {
        Palette::Gray => (l, l, l),
        // dark red -> salmon -> pale pink
        Palette::Gi | Palette::Gastro | Palette::Colon => {
            ((40 + l * 215 / 255).min(255), l * 150 / 255, l * 125 / 255)
        }
        // dark rose -> pale pink-beige (saline-lit bladder wall)
        Palette::Uro | Palette::Cysto | Palette::Turbt | Palette::Turp => (
            (65 + l * 190 / 255).min(255),
            35 + l * 175 / 255,
            40 + l * 170 / 255,
        ),
    };
    0xFF00_0000 | (r << 16) | (g << 8) | b
}

/// `colorize` for every luminance, so a stream frame is coloured with one
/// table load per pixel instead of a match and three multiplies.
pub fn lut(p: Palette) -> [u32; 256] {
    let mut t = [0u32; 256];
    for (v, slot) in t.iter_mut().enumerate() {
        *slot = colorize(p, v as u8);
    }
    t
}

/// Colour of the scripted AI-style finding boxes (the same amber the GUI
/// overlay draws).
pub const BOX_COLOR: u32 = 0xFFFF_C400;

/// Draw the finding boxes of `frame_no` as outlines into the picture
/// rectangle (`ox`, `oy`, `pw` x `ph`) of a DISPLAY buffer `buf` of
/// `stride` pixels per row.  Positions come from `findings`, scaled from
/// the 320x240 script space; boxes are clipped to the rectangle and the
/// buffer.  `touched(y, x0, x1)` is called for every row span written, so
/// the caller can flush exactly those bytes to a scanout.
///
/// Source-image integrity (2026-12-10): this draws into the display copy
/// (the scaled stream buffer), never into the picture the stream is made
/// from.  Before, `burn_boxes` wrote the boxes into that source picture,
/// because the VOP2 overlay window that shows the stream sits above the
/// GUI plane and would hide boxes the GUI drew (2026-11-21).
#[allow(clippy::too_many_arguments)]
pub fn draw_boxes(
    buf: &mut [u32],
    stride: usize,
    ox: usize,
    oy: usize,
    pw: usize,
    ph: usize,
    style: Style,
    frame_no: u32,
    touched: &mut dyn FnMut(usize, usize, usize),
) {
    if pw == 0 || ph == 0 || stride < ox + pw {
        return;
    }
    let rows = buf.len() / stride;
    let (x_end, y_end) = (ox + pw, (oy + ph).min(rows));
    // 2 px at 320 wide, scaled with the picture.
    let t = (2 * pw / W).max(2) as i32;
    let mut bar = |x0: i32, y0: i32, bw: i32, bh: i32| {
        let xa = (ox as i32 + x0).max(ox as i32) as usize;
        let xb = ((ox as i32 + x0 + bw).max(0) as usize).min(x_end);
        let ya = (oy as i32 + y0).max(oy as i32) as usize;
        let yb = ((oy as i32 + y0 + bh).max(0) as usize).min(y_end);
        if xa >= xb {
            return;
        }
        for y in ya..yb {
            buf[y * stride + xa..y * stride + xb].fill(BOX_COLOR);
            touched(y, xa, xb);
        }
    };
    for fi in findings(style, frame_no).iter().flatten() {
        let bx = (fi.cx - fi.r) * pw as i32 / W as i32;
        let by = (fi.cy - fi.r) * ph as i32 / H as i32;
        let bw = (2 * fi.r * pw as i32 / W as i32).max(8);
        let bh = (2 * fi.r * ph as i32 / H as i32).max(8);
        bar(bx, by, bw, t);
        bar(bx, by + bh - t, bw, t);
        bar(bx, by, t, bh);
        bar(bx + bw - t, by, t, bh);
    }
}

/// Labels of the findings in view, for the video pane's title row (the
/// overlay window leaves no room for text on the picture).
pub fn finding_labels(style: Style, frame_no: u32) -> [Option<&'static str>; MAX_FINDINGS] {
    let mut out = [None; MAX_FINDINGS];
    for (slot, fi) in out.iter_mut().zip(findings(style, frame_no).iter()) {
        *slot = fi.map(|f| f.label);
    }
    out
}

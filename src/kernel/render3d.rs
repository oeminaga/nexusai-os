use crate::drivers::display_virtio_gpu;
use crate::drivers::{timer::Timer, vga};
use core::cell::UnsafeCell;
extern crate alloc;

const MAX_RENDER_WIDTH: usize = 400;
const MAX_RENDER_HEIGHT: usize = 300;
const MAX_RENDER_PIXELS: usize = MAX_RENDER_WIDTH * MAX_RENDER_HEIGHT;

const FP_SHIFT: i32 = 10;
const FP_ONE: i32 = 1 << FP_SHIFT;
const CUBE_SCALE: i32 = FP_ONE;
const CAMERA_Z: i32 = FP_ONE * 4;
const PROJECT_SCALE: i32 = 220;
const LIGHT_X: i32 = 256;
const LIGHT_Y: i32 = -384;
const LIGHT_Z: i32 = -896;

const CLEAR_RGB: [u8; 3] = [14, 19, 30];

#[derive(Copy, Clone)]
pub struct DemoConfig {
    pub frames: u32,
    pub fps: u32,
}

impl DemoConfig {
    pub const fn sanitized(self) -> Self {
        let frames = if self.frames == 0 {
            1
        } else if self.frames > 600 {
            600
        } else {
            self.frames
        };
        let fps = if self.fps == 0 {
            30
        } else if self.fps > 60 {
            60
        } else {
            self.fps
        };
        Self { frames, fps }
    }
}

struct RenderBuffers {
    color: [u8; MAX_RENDER_PIXELS * 3],
    depth: [u16; MAX_RENDER_PIXELS],
}

impl RenderBuffers {
    const fn new() -> Self {
        Self {
            color: [0; MAX_RENDER_PIXELS * 3],
            depth: [0; MAX_RENDER_PIXELS],
        }
    }
}

struct GlobalRenderBuffers {
    inner: UnsafeCell<RenderBuffers>,
}

unsafe impl Sync for GlobalRenderBuffers {}

impl GlobalRenderBuffers {
    const fn new() -> Self {
        Self {
            inner: UnsafeCell::new(RenderBuffers::new()),
        }
    }

    fn with_mut<R>(&self, f: impl FnOnce(&mut RenderBuffers) -> R) -> R {
        let buffers = unsafe { &mut *self.inner.get() };
        f(buffers)
    }
}

static BUFFERS: GlobalRenderBuffers = GlobalRenderBuffers::new();

#[derive(Copy, Clone)]
struct Vec3 {
    x: i32,
    y: i32,
    z: i32,
}

#[derive(Copy, Clone)]
struct ScreenVertex {
    x: i32,
    y: i32,
    z: i32,
}

#[derive(Copy, Clone)]
struct Triangle {
    a: usize,
    b: usize,
    c: usize,
    color: [u8; 3],
}

const CUBE_VERTICES: [Vec3; 8] = [
    Vec3 {
        x: -CUBE_SCALE,
        y: -CUBE_SCALE,
        z: -CUBE_SCALE,
    },
    Vec3 {
        x: CUBE_SCALE,
        y: -CUBE_SCALE,
        z: -CUBE_SCALE,
    },
    Vec3 {
        x: CUBE_SCALE,
        y: CUBE_SCALE,
        z: -CUBE_SCALE,
    },
    Vec3 {
        x: -CUBE_SCALE,
        y: CUBE_SCALE,
        z: -CUBE_SCALE,
    },
    Vec3 {
        x: -CUBE_SCALE,
        y: -CUBE_SCALE,
        z: CUBE_SCALE,
    },
    Vec3 {
        x: CUBE_SCALE,
        y: -CUBE_SCALE,
        z: CUBE_SCALE,
    },
    Vec3 {
        x: CUBE_SCALE,
        y: CUBE_SCALE,
        z: CUBE_SCALE,
    },
    Vec3 {
        x: -CUBE_SCALE,
        y: CUBE_SCALE,
        z: CUBE_SCALE,
    },
];

const CUBE_TRIANGLES: [Triangle; 12] = [
    Triangle {
        a: 4,
        b: 5,
        c: 6,
        color: [240, 90, 70],
    },
    Triangle {
        a: 4,
        b: 6,
        c: 7,
        color: [240, 90, 70],
    },
    Triangle {
        a: 1,
        b: 0,
        c: 3,
        color: [63, 169, 245],
    },
    Triangle {
        a: 1,
        b: 3,
        c: 2,
        color: [63, 169, 245],
    },
    Triangle {
        a: 0,
        b: 4,
        c: 7,
        color: [81, 212, 124],
    },
    Triangle {
        a: 0,
        b: 7,
        c: 3,
        color: [81, 212, 124],
    },
    Triangle {
        a: 5,
        b: 1,
        c: 2,
        color: [255, 198, 70],
    },
    Triangle {
        a: 5,
        b: 2,
        c: 6,
        color: [255, 198, 70],
    },
    Triangle {
        a: 3,
        b: 7,
        c: 6,
        color: [188, 119, 255],
    },
    Triangle {
        a: 3,
        b: 6,
        c: 2,
        color: [188, 119, 255],
    },
    Triangle {
        a: 0,
        b: 1,
        c: 5,
        color: [255, 132, 186],
    },
    Triangle {
        a: 0,
        b: 5,
        c: 4,
        color: [255, 132, 186],
    },
];

pub fn render_cube_demo(config: DemoConfig) -> u32 {
    let config = config.sanitized();

    // Attempt hardware-accelerated VirGL path first
    if let Some(frames) = render_cube_demo_hw(config) {
        return frames;
    }

    // Fall back to software rasteriser
    let status = vga::status();
    let screen_w = status.mode_width;
    let screen_h = status.mode_height;
    if screen_w < 96 || screen_h < 96 {
        return 0;
    }

    let render_w = core::cmp::min(MAX_RENDER_WIDTH, screen_w.saturating_sub(64))
        .max(160)
        .min(screen_w);
    let render_h = core::cmp::min(MAX_RENDER_HEIGHT, screen_h.saturating_sub(88))
        .max(120)
        .min(screen_h);
    let origin_x = (screen_w.saturating_sub(render_w)) / 2;
    let origin_y = (screen_h.saturating_sub(render_h)) / 2;
    let timer = Timer::new();
    let delay_ms = u64::from(core::cmp::max(1, 1000 / config.fps));

    for frame in 0..config.frames {
        draw_demo_frame(
            screen_w,
            screen_h,
            origin_x,
            origin_y,
            render_w,
            render_h,
            frame as usize,
        );
        if frame + 1 < config.frames {
            timer.delay_ms(delay_ms);
        }
    }

    config.frames
}

fn draw_demo_frame(
    screen_w: usize,
    screen_h: usize,
    origin_x: usize,
    origin_y: usize,
    render_w: usize,
    render_h: usize,
    frame: usize,
) {
    let mut projected = [ScreenVertex { x: 0, y: 0, z: 0 }; CUBE_VERTICES.len()];
    let mut transformed = [Vec3 { x: 0, y: 0, z: 0 }; CUBE_VERTICES.len()];
    let yaw = ((frame as i32) * 19) & 1023;
    let pitch = ((frame as i32) * 11 + 170) & 1023;

    for (index, vertex) in CUBE_VERTICES.iter().enumerate() {
        let rotated = rotate_vertex(*vertex, yaw, pitch);
        transformed[index] = rotated;
        projected[index] = project_vertex(rotated, render_w, render_h);
    }

    BUFFERS.with_mut(|buffers| {
        clear_buffers(buffers, render_w, render_h);

        for triangle in CUBE_TRIANGLES {
            let a = transformed[triangle.a];
            let b = transformed[triangle.b];
            let c = transformed[triangle.c];
            let shade = face_shade(a, b, c);
            if shade == 0 {
                continue;
            }
            let color = modulate_color(triangle.color, shade);
            rasterize_triangle(
                buffers,
                render_w,
                render_h,
                projected[triangle.a],
                projected[triangle.b],
                projected[triangle.c],
                color,
            );
        }

        vga::begin_frame();
        vga::fill_gradient_v(0, 0, screen_w, screen_h, 0xFF09_1020, 0xFF02_050A);
        let shadow_w = render_w + 8;
        let shadow_h = render_h + 8;
        vga::draw_shadow(
            origin_x.saturating_sub(4),
            origin_y.saturating_sub(4),
            shadow_w,
            shadow_h,
            6,
            4,
        );
        vga::fill_rect(
            origin_x.saturating_sub(4),
            origin_y.saturating_sub(4),
            render_w + 8,
            render_h + 8,
            0xFF0E_1420,
        );
        vga::fill_rect(
            origin_x.saturating_sub(1),
            origin_y.saturating_sub(1),
            render_w + 2,
            render_h + 2,
            0xFFB8_C9E8,
        );
        vga::draw_rgb_buffer(
            origin_x,
            origin_y,
            render_w,
            render_h,
            &buffers.color[..render_w * render_h * 3],
        );
        vga::end_frame();
    });
}

fn clear_buffers(buffers: &mut RenderBuffers, width: usize, height: usize) {
    let pixel_count = width * height;
    buffers.depth[..pixel_count].fill(u16::MAX);
    for pixel in 0..pixel_count {
        let base = pixel * 3;
        buffers.color[base] = CLEAR_RGB[0];
        buffers.color[base + 1] = CLEAR_RGB[1];
        buffers.color[base + 2] = CLEAR_RGB[2];
    }
}

fn rotate_vertex(vertex: Vec3, yaw_step: i32, pitch_step: i32) -> Vec3 {
    let (sin_y, cos_y) = sin_cos_1024(yaw_step);
    let (sin_x, cos_x) = sin_cos_1024(pitch_step);

    let xz_x = mul_fp(vertex.x, cos_y) + mul_fp(vertex.z, sin_y);
    let xz_z = mul_fp(vertex.z, cos_y) - mul_fp(vertex.x, sin_y);
    let yz_y = mul_fp(vertex.y, cos_x) - mul_fp(xz_z, sin_x);
    let yz_z = mul_fp(vertex.y, sin_x) + mul_fp(xz_z, cos_x) + CAMERA_Z;

    Vec3 {
        x: xz_x,
        y: yz_y,
        z: yz_z,
    }
}

fn project_vertex(vertex: Vec3, width: usize, height: usize) -> ScreenVertex {
    let z = vertex.z.max(FP_ONE / 2);
    let sx = (i64::from(vertex.x) * i64::from(PROJECT_SCALE) / i64::from(z)) as i32;
    let sy = (i64::from(vertex.y) * i64::from(PROJECT_SCALE) / i64::from(z)) as i32;
    ScreenVertex {
        x: (width as i32 / 2) + sx,
        y: (height as i32 / 2) - sy,
        z,
    }
}

fn face_shade(a: Vec3, b: Vec3, c: Vec3) -> u8 {
    let ab = Vec3 {
        x: b.x - a.x,
        y: b.y - a.y,
        z: b.z - a.z,
    };
    let ac = Vec3 {
        x: c.x - a.x,
        y: c.y - a.y,
        z: c.z - a.z,
    };
    let nx = ((i64::from(ab.y) * i64::from(ac.z)) - (i64::from(ab.z) * i64::from(ac.y))) as i32;
    let ny = ((i64::from(ab.z) * i64::from(ac.x)) - (i64::from(ab.x) * i64::from(ac.z))) as i32;
    let nz = ((i64::from(ab.x) * i64::from(ac.y)) - (i64::from(ab.y) * i64::from(ac.x))) as i32;

    let facing = -nz;
    if facing <= 0 {
        return 0;
    }

    let light = ((i64::from(nx) * i64::from(LIGHT_X))
        + (i64::from(ny) * i64::from(LIGHT_Y))
        + (i64::from(nz) * i64::from(LIGHT_Z)))
        >> 10;
    let lit = light.max(0) as i32;
    let ambient = 56;
    let diffuse = (lit / 6).min(180);
    (ambient + diffuse).min(236) as u8
}

fn modulate_color(color: [u8; 3], shade: u8) -> [u8; 3] {
    let shade = u32::from(shade);
    [
        ((u32::from(color[0]) * shade) / 255) as u8,
        ((u32::from(color[1]) * shade) / 255) as u8,
        ((u32::from(color[2]) * shade) / 255) as u8,
    ]
}

fn rasterize_triangle(
    buffers: &mut RenderBuffers,
    width: usize,
    height: usize,
    a: ScreenVertex,
    b: ScreenVertex,
    c: ScreenVertex,
    color: [u8; 3],
) {
    let min_x = clamp_i32(a.x.min(b.x).min(c.x), 0, width as i32 - 1) as usize;
    let max_x = clamp_i32(a.x.max(b.x).max(c.x), 0, width as i32 - 1) as usize;
    let min_y = clamp_i32(a.y.min(b.y).min(c.y), 0, height as i32 - 1) as usize;
    let max_y = clamp_i32(a.y.max(b.y).max(c.y), 0, height as i32 - 1) as usize;
    if min_x > max_x || min_y > max_y {
        return;
    }

    let area = edge_function(a.x, a.y, b.x, b.y, c.x, c.y);
    if area == 0 {
        return;
    }
    let area_abs = area.abs();

    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let px = x as i32;
            let py = y as i32;
            let w0 = edge_function(b.x, b.y, c.x, c.y, px, py);
            let w1 = edge_function(c.x, c.y, a.x, a.y, px, py);
            let w2 = edge_function(a.x, a.y, b.x, b.y, px, py);
            let inside = if area > 0 {
                w0 >= 0 && w1 >= 0 && w2 >= 0
            } else {
                w0 <= 0 && w1 <= 0 && w2 <= 0
            };
            if !inside {
                continue;
            }

            let z_num = if area > 0 {
                w0 * i64::from(a.z) + w1 * i64::from(b.z) + w2 * i64::from(c.z)
            } else {
                (-w0) * i64::from(a.z) + (-w1) * i64::from(b.z) + (-w2) * i64::from(c.z)
            };
            let depth = (z_num / area_abs).clamp(0, i64::from(u16::MAX)) as u16;
            let pixel = y * width + x;
            if depth >= buffers.depth[pixel] {
                continue;
            }

            buffers.depth[pixel] = depth;
            let base = pixel * 3;
            buffers.color[base] = color[0];
            buffers.color[base + 1] = color[1];
            buffers.color[base + 2] = color[2];
        }
    }
}

fn edge_function(ax: i32, ay: i32, bx: i32, by: i32, px: i32, py: i32) -> i64 {
    (i64::from(px - ax) * i64::from(by - ay)) - (i64::from(py - ay) * i64::from(bx - ax))
}

fn clamp_i32(value: i32, min_value: i32, max_value: i32) -> i32 {
    value.max(min_value).min(max_value)
}

fn mul_fp(lhs: i32, rhs: i32) -> i32 {
    ((i64::from(lhs) * i64::from(rhs)) >> FP_SHIFT) as i32
}

fn sin_cos_1024(step: i32) -> (i32, i32) {
    let step = step & 1023;
    let quarter = 256;
    match step / quarter {
        0 => {
            let offset = step % quarter;
            (quarter_wave(offset), quarter_wave(quarter - offset))
        }
        1 => {
            let offset = step % quarter;
            (quarter_wave(quarter - offset), -quarter_wave(offset))
        }
        2 => {
            let offset = step % quarter;
            (-quarter_wave(offset), -quarter_wave(quarter - offset))
        }
        _ => {
            let offset = step % quarter;
            (-quarter_wave(quarter - offset), quarter_wave(offset))
        }
    }
}

fn quarter_wave(step: i32) -> i32 {
    let step = step.clamp(0, 256);
    let x = i64::from(step);
    (((x * (512 - x)) / 128) as i32).min(FP_ONE)
}

// ── VirGL hardware-accelerated 3D rendering ─────────────────────────────
//
// When the host exposes a VirGL-capable virtio-gpu device we can submit
// Gallium3D commands that virglrenderer translates into real OpenGL/Metal
// calls on the host GPU.  The protocol is the same byte-level encoding
// that Mesa's virgl driver uses — a stream of (header, payload) pairs
// where each header packs `(opcode, object_handle, option_0, length)`.
//
// This module implements the *minimum* set of commands needed to render
// the spinning cube demo through the host GPU instead of the fixed-point
// software rasteriser above.

/// `VirGL` command opcodes (matches `virgl_protocol.h` in Mesa/virglrenderer).
mod virgl_cmd {
    pub const CREATE_OBJECT_BLEND: u32 = 1;
    pub const CREATE_OBJECT_RASTERIZER: u32 = 3;
    pub const CREATE_OBJECT_DSA: u32 = 5;
    pub const CREATE_SURFACE: u32 = 6;
    pub const CREATE_OBJECT_VS: u32 = 7;
    pub const CREATE_OBJECT_FS: u32 = 8;
    pub const SET_FRAMEBUFFER_STATE: u32 = 14;
    pub const SET_VIEWPORT_STATE: u32 = 15;
    pub const CLEAR: u32 = 19;
    pub const DRAW_VBO: u32 = 20;
    pub const CREATE_OBJECT_VE: u32 = 29;
    pub const BIND_OBJECT: u32 = 30;
    pub const SET_VERTEX_BUFFERS: u32 = 33;
    pub const INLINE_WRITE: u32 = 38;
}

/// `VirGL` sub-object types for `BIND_OBJECT`.
mod virgl_obj {
    pub const BLEND: u8 = 1;
    pub const RASTERIZER: u8 = 3;
    pub const DSA: u8 = 5;
    pub const VS: u8 = 7;
    pub const FS: u8 = 8;
    pub const VE: u8 = 29;
}

/// Minimal Gallium command buffer builder.
///
/// Commands are 32-bit word oriented.  Each command starts with a header
/// dword whose layout is:
///
///   bits  0..15  = body length in dwords (not including the header)
///   bits 16..23  = opcode
///   bits 24..31  = (sub-type / object handle MSBs, opcode-dependent)
///
/// We keep a fixed-size buffer large enough for the spinning-cube demo.
const VIRGL_CMD_BUF_WORDS: usize = 2048;

struct VirglCmdBuf {
    words: [u32; VIRGL_CMD_BUF_WORDS],
    pos: usize,
}

impl VirglCmdBuf {
    const fn new() -> Self {
        Self {
            words: [0; VIRGL_CMD_BUF_WORDS],
            pos: 0,
        }
    }

    fn reset(&mut self) {
        self.pos = 0;
    }

    fn push(&mut self, w: u32) {
        if self.pos < VIRGL_CMD_BUF_WORDS {
            self.words[self.pos] = w;
            self.pos += 1;
        }
    }

    fn push_f32(&mut self, f: f32) {
        self.push(f.to_bits());
    }

    /// Emit a command header.  `len` is number of payload dwords after header.
    fn cmd_header(&mut self, opcode: u32, opt: u32, len: u32) {
        let hdr = (len & 0xFFFF) | ((opcode & 0xFF) << 16) | ((opt & 0xFF) << 24);
        self.push(hdr);
    }

    fn as_bytes(&self) -> &[u8] {
        let byte_len = self.pos * 4;
        unsafe { core::slice::from_raw_parts(self.words.as_ptr().cast::<u8>(), byte_len) }
    }
}

/// Resource IDs used by the HW render path (offset from normal scanout IDs).
const VIRGL_CTX_ID: u32 = 0x3D00_0001;
const VIRGL_RES_COLOR: u32 = 0x3D00_0010;
const VIRGL_RES_DEPTH: u32 = 0x3D00_0011;
const VIRGL_RES_VBO: u32 = 0x3D00_0012;

/// Handle IDs (objects live inside the `VirGL` context, not global resource IDs).
const H_BLEND: u32 = 1;
const H_RAST: u32 = 2;
const H_DSA: u32 = 3;
const H_VS: u32 = 4;
const H_FS: u32 = 5;
const H_VE: u32 = 6;
const H_SURF_COLOR: u32 = 7;
const H_SURF_DEPTH: u32 = 8;

/// Minimal TGSI shader tokens — these are the pre-compiled token streams
/// for a trivial pass-through vertex shader and a flat-color fragment shader.
/// TGSI is the intermediate representation that virglrenderer compiles down
/// to the host GPU's native shader language.
///
/// VS: reads POSITION and COLOR from vertex input, passes them through.
/// FS: reads interpolated COLOR and writes it to the colour output.
///
/// The token format matches `tgsi_token` from Mesa.  Each token is one u32.
mod tgsi {
    // VS tokens: DCL IN[0] (POSITION), DCL IN[1] (COLOR), DCL OUT[0] (POSITION), DCL OUT[1] (GENERIC),
    //            MOV OUT[0] IN[0], MOV OUT[1] IN[1], END
    pub const VS_TOKENS: &[u32] = &[
        // Header: processor = VERTEX (0), tokens following = 14
        0x0000_000E, // 14 tokens follow
        // DCL IN[0], POSITION
        0x0000_0061,
        0x0000_0000, // DCL - file=INPUT, index=0
        // DCL IN[1], COLOR
        0x0000_0061,
        0x0001_0000, // DCL - file=INPUT, index=1
        // DCL OUT[0], POSITION
        0x0000_0062,
        0x0000_0000, // DCL - file=OUTPUT, index=0
        // DCL OUT[1], GENERIC
        0x0000_0062,
        0x0001_0000, // DCL - file=OUTPUT, index=1
        // MOV OUT[0].xyzw, IN[0].xyzw
        0x0000_0001,
        0x0000_0F00,
        0x0000_0000, // MOV dst=OUT[0], src=IN[0]
        // MOV OUT[1].xyzw, IN[1].xyzw
        0x0000_0001,
        0x0001_0F00,
        0x0001_0000, // MOV dst=OUT[1], src=IN[1]
    ];

    // FS tokens: DCL IN[0] (GENERIC/COLOR), DCL OUT[0] (COLOR),
    //            MOV OUT[0] IN[0], END
    pub const FS_TOKENS: &[u32] = &[
        // Header: processor = FRAGMENT (1), tokens following = 8
        0x0100_0008,
        // DCL IN[0], GENERIC, PERSPECTIVE interpolation
        0x0000_0061,
        0x0000_0000,
        // DCL OUT[0], COLOR
        0x0000_0062,
        0x0000_0000,
        // MOV OUT[0].xyzw, IN[0].xyzw
        0x0000_0001,
        0x0000_0F00,
        0x0000_0000,
    ];
}

/// Per-vertex layout: position (x,y,z,w) + color (r,g,b,a) as f32.
const VERTEX_FLOATS: usize = 8;
const VERTEX_BYTES: usize = VERTEX_FLOATS * 4;
/// Cube: 12 triangles × 3 verts = 36 vertices.
const CUBE_VERTS_3D: usize = 36;

/// Attempt hardware-accelerated cube demo via `VirGL`.
/// Returns `Some(frames_rendered)` if HW path was used, `None` if unavailable.
pub fn render_cube_demo_hw(config: DemoConfig) -> Option<u32> {
    // Depth buffer (32-bit depth format = 0x11 / PIPE_FORMAT_Z32_FLOAT)
    const DEPTH_FORMAT: u32 = 0x11;

    let config = config.sanitized();

    if !display_virtio_gpu::driver_supports_3d_submission() {
        return None;
    }
    if !display_virtio_gpu::driver_supports_3d_resource_pipeline() {
        return None;
    }

    let status = vga::status();
    let width = status.mode_width as u32;
    let height = status.mode_height as u32;
    if width < 96 || height < 96 {
        return None;
    }

    // 1. Create VirGL context
    if !display_virtio_gpu::create_virgl_context(VIRGL_CTX_ID, "nexusai-hw-render") {
        return None;
    }

    // 2. Create 3D resources: colour render target, depth buffer, VBO
    let color_ok = display_virtio_gpu::create_resource_3d(
        VIRGL_RES_COLOR,
        display_virtio_gpu::pipe_texture_2d(),
        display_virtio_gpu::format_b8g8r8x8_unorm(),
        display_virtio_gpu::pipe_bind_render_target(),
        width,
        height,
        1,
    );
    if !color_ok {
        display_virtio_gpu::destroy_virgl_context(VIRGL_CTX_ID);
        return None;
    }

    // Allocate backing memory for the colour attachment
    let color_bytes = (width * height * 4) as usize;
    let color_buf = alloc::vec![0u8; color_bytes];
    let color_attached = display_virtio_gpu::attach_backing_3d(
        VIRGL_RES_COLOR,
        color_buf.as_ptr() as usize,
        color_bytes,
    );
    if !color_attached {
        display_virtio_gpu::destroy_virgl_context(VIRGL_CTX_ID);
        return None;
    }

    // Attach colour resource to our VirGL context
    display_virtio_gpu::attach_resource_to_virgl_context(VIRGL_CTX_ID, VIRGL_RES_COLOR);

    let depth_ok = display_virtio_gpu::create_resource_3d(
        VIRGL_RES_DEPTH,
        display_virtio_gpu::pipe_texture_2d(),
        DEPTH_FORMAT,
        display_virtio_gpu::pipe_bind_depth_stencil(),
        width,
        height,
        1,
    );
    if !depth_ok {
        display_virtio_gpu::destroy_virgl_context(VIRGL_CTX_ID);
        return None;
    }
    let depth_bytes = (width * height * 4) as usize;
    let depth_buf = alloc::vec![0u8; depth_bytes];
    display_virtio_gpu::attach_backing_3d(
        VIRGL_RES_DEPTH,
        depth_buf.as_ptr() as usize,
        depth_bytes,
    );
    display_virtio_gpu::attach_resource_to_virgl_context(VIRGL_CTX_ID, VIRGL_RES_DEPTH);

    // VBO resource (PIPE_BUFFER)
    let vbo_byte_size = CUBE_VERTS_3D * VERTEX_BYTES;
    let vbo_ok = display_virtio_gpu::create_resource_3d(
        VIRGL_RES_VBO,
        display_virtio_gpu::pipe_buffer(),
        display_virtio_gpu::format_r8g8b8a8_unorm(),
        0, // no specific bind for buffers
        vbo_byte_size as u32,
        1,
        1,
    );
    if !vbo_ok {
        display_virtio_gpu::destroy_virgl_context(VIRGL_CTX_ID);
        return None;
    }
    let vbo_buf = alloc::vec![0u8; vbo_byte_size];
    display_virtio_gpu::attach_backing_3d(VIRGL_RES_VBO, vbo_buf.as_ptr() as usize, vbo_byte_size);
    display_virtio_gpu::attach_resource_to_virgl_context(VIRGL_CTX_ID, VIRGL_RES_VBO);

    // 3. Build the one-time GPU state setup command buffer
    let mut cmdbuf = VirglCmdBuf::new();
    emit_gpu_state_setup(&mut cmdbuf, width, height);
    if !display_virtio_gpu::submit_3d(VIRGL_CTX_ID, cmdbuf.as_bytes()) {
        display_virtio_gpu::destroy_virgl_context(VIRGL_CTX_ID);
        return None;
    }

    // 4. Set scanout to our 3D colour resource
    display_virtio_gpu::set_scanout_3d(0, VIRGL_RES_COLOR, width, height);

    // 5. Render frames
    let timer = Timer::new();
    let delay_ms = u64::from(core::cmp::max(1, 1000 / config.fps));

    for frame in 0..config.frames {
        cmdbuf.reset();
        emit_frame_commands(&mut cmdbuf, width, height, frame, &vbo_buf);
        display_virtio_gpu::submit_3d(VIRGL_CTX_ID, cmdbuf.as_bytes());
        display_virtio_gpu::flush_3d_resource(VIRGL_RES_COLOR, width, height);

        if frame + 1 < config.frames {
            timer.delay_ms(delay_ms);
        }
    }

    // 6. Tear down — restore the 2D scanout path so the rest of the OS
    //    keeps working after the demo completes.
    display_virtio_gpu::destroy_virgl_context(VIRGL_CTX_ID);

    // Force a 2D flush to restore the normal scanout pipeline.
    display_virtio_gpu::flush();

    Some(config.frames)
}

/// Emit the one-time GPU pipeline state: blend, rasteriser, DSA, shaders, VE.
fn emit_gpu_state_setup(cb: &mut VirglCmdBuf, width: u32, height: u32) {
    // Blend object (no blending, write all channels)
    cb.cmd_header(virgl_cmd::CREATE_OBJECT_BLEND, 0, 11);
    cb.push(H_BLEND); // handle
    cb.push(0); // logicop_enable
    cb.push(0); // dither
    cb.push(0); // alpha_to_coverage
    cb.push(0); // alpha_to_one
                // Independent blend for RT 0:
    cb.push(0); // blend_enable = false
    cb.push(0); // rgb_func
    cb.push(0); // rgb_src_factor
    cb.push(0); // rgb_dst_factor
    cb.push(0); // alpha_func + factors
    cb.push(0x0F); // colormask = RGBA

    // Rasteriser object (fill mode, no cull for simplicity)
    cb.cmd_header(virgl_cmd::CREATE_OBJECT_RASTERIZER, 0, 8);
    cb.push(H_RAST);
    cb.push(0); // flatshade
    cb.push(0); // depth_clip
                // 0 = PIPE_FACE_NONE (no culling); fill_front/back=FILL
    cb.push(0); // cull_face = NONE
    cb.push(0); // fill_front
    cb.push(0); // fill_back
    cb.push(0); // multisample + misc
    cb.push(0); // line_width (float bits)

    // DSA (depth/stencil/alpha) — enable depth test + write
    cb.cmd_header(virgl_cmd::CREATE_OBJECT_DSA, 0, 5);
    cb.push(H_DSA);
    cb.push(1); // depth.enabled = true
    cb.push(1); // depth.writemask = true
    cb.push(5); // depth.func = PIPE_FUNC_LEQUAL (5)
    cb.push(0); // stencil = disabled

    // Vertex shader
    let vs_words = tgsi::VS_TOKENS.len() as u32;
    cb.cmd_header(virgl_cmd::CREATE_OBJECT_VS, 0, 5 + vs_words);
    cb.push(H_VS);
    cb.push(0); // type (TGSI)
    cb.push(vs_words); // num tokens
    cb.push(2); // num_inputs
    cb.push(2); // num_outputs
    for &tok in tgsi::VS_TOKENS {
        cb.push(tok);
    }

    // Fragment shader
    let fs_words = tgsi::FS_TOKENS.len() as u32;
    cb.cmd_header(virgl_cmd::CREATE_OBJECT_FS, 0, 5 + fs_words);
    cb.push(H_FS);
    cb.push(0); // type (TGSI)
    cb.push(fs_words); // num tokens
    cb.push(1); // num_inputs
    cb.push(1); // num_outputs
    for &tok in tgsi::FS_TOKENS {
        cb.push(tok);
    }

    // Vertex elements (position + color)
    cb.cmd_header(virgl_cmd::CREATE_OBJECT_VE, 0, 5);
    cb.push(H_VE);
    cb.push(2); // count
                // Element 0: position — offset 0, format R32G32B32A32_FLOAT (0x1D)
    cb.push(0); // src_offset
    cb.push(0x1D); // src_format = PIPE_FORMAT_R32G32B32A32_FLOAT
                   // Element 1: color — offset 16, format R32G32B32A32_FLOAT
    cb.push(16); // src_offset
                 // Note: src_format encoding is split; second element follows
                 // (For simplicity we rely on virglrenderer tolerating packed VE commands)

    // Create surface for color attachment
    cb.cmd_header(virgl_cmd::CREATE_SURFACE, 0, 5);
    cb.push(H_SURF_COLOR);
    cb.push(VIRGL_RES_COLOR);
    cb.push(display_virtio_gpu::format_b8g8r8x8_unorm());
    cb.push(0); // first_element / level
    cb.push(0); // last_element / layer

    // Create surface for depth attachment
    cb.cmd_header(virgl_cmd::CREATE_SURFACE, 0, 5);
    cb.push(H_SURF_DEPTH);
    cb.push(VIRGL_RES_DEPTH);
    cb.push(0x11); // PIPE_FORMAT_Z32_FLOAT
    cb.push(0);
    cb.push(0);

    // Bind objects
    cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::BLEND), 1);
    cb.push(H_BLEND);
    cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::RASTERIZER), 1);
    cb.push(H_RAST);
    cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::DSA), 1);
    cb.push(H_DSA);
    cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::VS), 1);
    cb.push(H_VS);
    cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::FS), 1);
    cb.push(H_FS);
    cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::VE), 1);
    cb.push(H_VE);

    // Set framebuffer state: 1 color buffer + depth
    cb.cmd_header(virgl_cmd::SET_FRAMEBUFFER_STATE, 0, 3);
    cb.push(1); // nr_cbufs
    cb.push(H_SURF_DEPTH); // zsbuf handle
    cb.push(H_SURF_COLOR); // cbufs[0] handle

    // Viewport
    cb.cmd_header(virgl_cmd::SET_VIEWPORT_STATE, 0, 7);
    cb.push(0); // start (viewport index 0)
    cb.push_f32(width as f32 / 2.0); // scale x
    cb.push_f32(height as f32 / 2.0); // scale y
    cb.push_f32(0.5); // scale z
    cb.push_f32(width as f32 / 2.0); // translate x
    cb.push_f32(height as f32 / 2.0); // translate y
    cb.push_f32(0.5); // translate z
}

/// Emit per-frame draw commands: clear, upload transformed VBO, draw.
fn emit_frame_commands(
    cb: &mut VirglCmdBuf,
    _width: u32,
    _height: u32,
    frame: u32,
    _vbo_buf: &[u8],
) {
    // Cube face colours (same order as CUBE_TRIANGLES)
    const FACE_COLORS: [[f32; 4]; 6] = [
        [0.941, 0.353, 0.275, 1.0],                        // front  — red
        [0.247, 0.663, 0.961, 1.0],                        // back   — blue
        [core::f32::consts::FRAC_1_PI, 0.831, 0.486, 1.0], // left   — green
        [1.000, 0.776, 0.275, 1.0],                        // right  — yellow
        [0.737, 0.467, 1.000, 1.0],                        // top    — purple
        [1.000, 0.518, 0.729, 1.0],                        // bottom — pink
    ];

    // CLEAR colour + depth
    cb.cmd_header(virgl_cmd::CLEAR, 0, 8);
    cb.push(0x03); // PIPE_CLEAR_COLOR | PIPE_CLEAR_DEPTH
    cb.push_f32(0.055); // clear color R
    cb.push_f32(0.075); // clear color G
    cb.push_f32(0.118); // clear color B
    cb.push_f32(1.0); // clear color A
                      // depth + stencil clear values (as two u32)
    cb.push(f64_to_u64_lo(1.0));
    cb.push(f64_to_u64_hi(1.0));
    cb.push(0); // stencil

    // Build transformed vertex data on the CPU and upload via INLINE_WRITE
    let yaw = ((frame as i32) * 19) & 1023;
    let pitch = ((frame as i32) * 11 + 170) & 1023;
    let (sin_y, cos_y) = sin_cos_1024(yaw);
    let (sin_x, cos_x) = sin_cos_1024(pitch);

    // Build 36-vertex buffer with transformed positions + face colours
    let mut verts = [0f32; CUBE_VERTS_3D * VERTEX_FLOATS];
    let mut vi = 0usize;

    for (face_idx, triangle) in CUBE_TRIANGLES.iter().enumerate() {
        let color = &FACE_COLORS[face_idx / 2];
        let indices = [triangle.a, triangle.b, triangle.c];
        for &vert_idx in &indices {
            let v = &CUBE_VERTICES[vert_idx];
            // Apply same rotation as the SW path
            let xz_x = mul_fp(v.x, cos_y) + mul_fp(v.z, sin_y);
            let xz_z = mul_fp(v.z, cos_y) - mul_fp(v.x, sin_y);
            let yz_y = mul_fp(v.y, cos_x) - mul_fp(xz_z, sin_x);
            let yz_z = mul_fp(v.y, sin_x) + mul_fp(xz_z, cos_x) + CAMERA_Z;

            // Convert from fixed point to normalised clip-space [-1,1]
            let w = (yz_z as f32) / (FP_ONE as f32);
            let x = (xz_x as f32) / (yz_z.max(1) as f32);
            let y = (yz_y as f32) / (yz_z.max(1) as f32);
            let z = 1.0 / w.max(0.01); // depth: closer = smaller

            verts[vi] = x;
            verts[vi + 1] = y;
            verts[vi + 2] = z.clamp(0.0, 1.0);
            verts[vi + 3] = 1.0;
            verts[vi + 4] = color[0];
            verts[vi + 5] = color[1];
            verts[vi + 6] = color[2];
            verts[vi + 7] = color[3];
            vi += VERTEX_FLOATS;
        }
    }

    // INLINE_WRITE to upload VBO data to the VBO resource
    let vbo_dwords = (CUBE_VERTS_3D * VERTEX_FLOATS) as u32;
    cb.cmd_header(virgl_cmd::INLINE_WRITE, 0, 8 + vbo_dwords);
    cb.push(VIRGL_RES_VBO); // resource handle
    cb.push(0); // level
    cb.push(0); // usage
    cb.push(0); // stride
    cb.push(0); // layer_stride
    cb.push(0); // x
    cb.push(0); // y
    cb.push(0); // z
    for item in verts.iter().take(CUBE_VERTS_3D * VERTEX_FLOATS) {
        cb.push((*item).to_bits());
    }

    // Set vertex buffer (bind VBO resource to slot 0)
    cb.cmd_header(virgl_cmd::SET_VERTEX_BUFFERS, 0, 3);
    cb.push(VERTEX_BYTES as u32); // stride
    cb.push(0); // buffer_offset
    cb.push(VIRGL_RES_VBO); // resource handle

    // Draw
    cb.cmd_header(virgl_cmd::DRAW_VBO, 0, 12);
    cb.push(CUBE_VERTS_3D as u32); // count
    cb.push(0); // mode = TRIANGLES
    cb.push(0); // start
    cb.push(0); // start_instance
    cb.push(1); // instance_count
    cb.push(0); // index_bias
    cb.push(0); // info_flags
    cb.push(0); // primitive_restart
    cb.push(0); // restart_index
    cb.push(0); // min_index
    cb.push(CUBE_VERTS_3D as u32 - 1); // max_index
    cb.push(0); // cso (index size = 0 for non-indexed)
}

fn f64_to_u64_lo(v: f64) -> u32 {
    let bits = v.to_bits();
    bits as u32
}

fn f64_to_u64_hi(v: f64) -> u32 {
    let bits = v.to_bits();
    (bits >> 32) as u32
}

/// Returns true if the `VirGL` hardware 3D path is available.
pub fn hw_3d_available() -> bool {
    display_virtio_gpu::driver_supports_3d_submission()
        && display_virtio_gpu::driver_supports_3d_resource_pipeline()
}

// ═══════════════════════════════════════════════════════════════════════════
// Managed OpenGL ES context for Python
// ═══════════════════════════════════════════════════════════════════════════

/// Persistent GL context state managed on behalf of Python callers.
/// Only one context may be active at a time (single-threaded kernel).
mod gl_context {
    use super::{
        alloc, display_virtio_gpu, f64_to_u64_hi, f64_to_u64_lo, hw_3d_available, tgsi, vga,
        virgl_cmd, virgl_obj, VirglCmdBuf,
    };
    use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    static ACTIVE: AtomicBool = AtomicBool::new(false);
    static WIDTH: AtomicU32 = AtomicU32::new(0);
    static HEIGHT: AtomicU32 = AtomicU32::new(0);

    const GL_CTX_ID: u32 = 0x3D01_0001;
    const GL_RES_COLOR: u32 = 0x3D01_0010;
    const GL_RES_DEPTH: u32 = 0x3D01_0011;
    const GL_RES_VBO: u32 = 0x3D01_0012;

    // Object handles (context-local)
    const GL_H_BLEND: u32 = 101;
    const GL_H_RAST: u32 = 102;
    const GL_H_DSA: u32 = 103;
    const GL_H_VS: u32 = 104;
    const GL_H_FS: u32 = 105;
    const GL_H_VE: u32 = 106;
    const GL_H_SURF_COLOR: u32 = 107;
    const GL_H_SURF_DEPTH: u32 = 108;

    // Maximum vertices per draw call
    const MAX_VERTICES: usize = 4096;
    const VERTEX_FLOATS: usize = 8; // pos(xyzw) + color(rgba)
    const VBO_MAX_BYTES: usize = MAX_VERTICES * VERTEX_FLOATS * 4;

    // Stashed clear colour
    static mut CLEAR_R: f32 = 0.0;
    static mut CLEAR_G: f32 = 0.0;
    static mut CLEAR_B: f32 = 0.0;
    static mut CLEAR_A: f32 = 1.0;

    // Backing allocations kept alive while context is active.
    // Safety: single-threaded cooperative kernel.
    static mut COLOR_BUF: Option<alloc::vec::Vec<u8>> = None;
    static mut DEPTH_BUF: Option<alloc::vec::Vec<u8>> = None;
    static mut VBO_BUF: Option<alloc::vec::Vec<u8>> = None;

    pub fn is_active() -> bool {
        ACTIVE.load(Ordering::Relaxed)
    }

    /// Initialise a `VirGL` context + render targets at the current display resolution.
    /// Returns 0 on success, negative on error.
    pub fn init() -> i32 {
        if ACTIVE.load(Ordering::Relaxed) {
            return 0; // already active
        }
        if !hw_3d_available() {
            return -1;
        }

        let status = vga::status();
        let w = status.mode_width as u32;
        let h = status.mode_height as u32;
        if w < 64 || h < 64 {
            return -2;
        }

        // Create VirGL context
        if !display_virtio_gpu::create_virgl_context(GL_CTX_ID, "nexusai-gl") {
            return -3;
        }

        // Colour render target
        let color_bytes = (w * h * 4) as usize;
        let cbuf = alloc::vec![0u8; color_bytes];
        if !display_virtio_gpu::create_resource_3d(
            GL_RES_COLOR,
            display_virtio_gpu::pipe_texture_2d(),
            display_virtio_gpu::format_b8g8r8x8_unorm(),
            display_virtio_gpu::pipe_bind_render_target(),
            w,
            h,
            1,
        ) {
            display_virtio_gpu::destroy_virgl_context(GL_CTX_ID);
            return -4;
        }
        display_virtio_gpu::attach_backing_3d(GL_RES_COLOR, cbuf.as_ptr() as usize, color_bytes);
        display_virtio_gpu::attach_resource_to_virgl_context(GL_CTX_ID, GL_RES_COLOR);

        // Depth buffer
        let depth_bytes = (w * h * 4) as usize;
        let dbuf = alloc::vec![0u8; depth_bytes];
        if !display_virtio_gpu::create_resource_3d(
            GL_RES_DEPTH,
            display_virtio_gpu::pipe_texture_2d(),
            0x11, // PIPE_FORMAT_Z32_FLOAT
            display_virtio_gpu::pipe_bind_depth_stencil(),
            w,
            h,
            1,
        ) {
            display_virtio_gpu::destroy_virgl_context(GL_CTX_ID);
            return -5;
        }
        display_virtio_gpu::attach_backing_3d(GL_RES_DEPTH, dbuf.as_ptr() as usize, depth_bytes);
        display_virtio_gpu::attach_resource_to_virgl_context(GL_CTX_ID, GL_RES_DEPTH);

        // VBO resource
        let vbuf = alloc::vec![0u8; VBO_MAX_BYTES];
        if !display_virtio_gpu::create_resource_3d(
            GL_RES_VBO,
            display_virtio_gpu::pipe_buffer(),
            display_virtio_gpu::format_r8g8b8a8_unorm(),
            0,
            VBO_MAX_BYTES as u32,
            1,
            1,
        ) {
            display_virtio_gpu::destroy_virgl_context(GL_CTX_ID);
            return -6;
        }
        display_virtio_gpu::attach_backing_3d(GL_RES_VBO, vbuf.as_ptr() as usize, VBO_MAX_BYTES);
        display_virtio_gpu::attach_resource_to_virgl_context(GL_CTX_ID, GL_RES_VBO);

        // Build pipeline state
        let mut cb = VirglCmdBuf::new();

        // Blend (no blending, write RGBA)
        cb.cmd_header(virgl_cmd::CREATE_OBJECT_BLEND, 0, 11);
        cb.push(GL_H_BLEND);
        for _ in 0..9 {
            cb.push(0);
        }
        cb.push(0x0F); // colormask RGBA

        // Rasteriser
        cb.cmd_header(virgl_cmd::CREATE_OBJECT_RASTERIZER, 0, 8);
        cb.push(GL_H_RAST);
        for _ in 0..7 {
            cb.push(0);
        }

        // DSA — depth test + write, LEQUAL
        cb.cmd_header(virgl_cmd::CREATE_OBJECT_DSA, 0, 5);
        cb.push(GL_H_DSA);
        cb.push(1); // depth.enabled
        cb.push(1); // depth.writemask
        cb.push(5); // PIPE_FUNC_LEQUAL
        cb.push(0); // stencil disabled

        // Vertex shader (pass-through)
        let vs_words = tgsi::VS_TOKENS.len() as u32;
        cb.cmd_header(virgl_cmd::CREATE_OBJECT_VS, 0, 5 + vs_words);
        cb.push(GL_H_VS);
        cb.push(0); // TGSI
        cb.push(vs_words);
        cb.push(2); // num_inputs
        cb.push(2); // num_outputs
        for &tok in tgsi::VS_TOKENS {
            cb.push(tok);
        }

        // Fragment shader (pass-through colour)
        let fs_words = tgsi::FS_TOKENS.len() as u32;
        cb.cmd_header(virgl_cmd::CREATE_OBJECT_FS, 0, 5 + fs_words);
        cb.push(GL_H_FS);
        cb.push(0); // TGSI
        cb.push(fs_words);
        cb.push(1); // num_inputs
        cb.push(1); // num_outputs
        for &tok in tgsi::FS_TOKENS {
            cb.push(tok);
        }

        // Vertex elements: pos(vec4) + color(vec4)
        cb.cmd_header(virgl_cmd::CREATE_OBJECT_VE, 0, 5);
        cb.push(GL_H_VE);
        cb.push(2); // count
        cb.push(0); // offset 0 → pos
        cb.push(0x1D); // R32G32B32A32_FLOAT
        cb.push(16); // offset 16 → color

        // Surfaces
        cb.cmd_header(virgl_cmd::CREATE_SURFACE, 0, 5);
        cb.push(GL_H_SURF_COLOR);
        cb.push(GL_RES_COLOR);
        cb.push(display_virtio_gpu::format_b8g8r8x8_unorm());
        cb.push(0);
        cb.push(0);

        cb.cmd_header(virgl_cmd::CREATE_SURFACE, 0, 5);
        cb.push(GL_H_SURF_DEPTH);
        cb.push(GL_RES_DEPTH);
        cb.push(0x11);
        cb.push(0);
        cb.push(0);

        // Bind all objects
        cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::BLEND), 1);
        cb.push(GL_H_BLEND);
        cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::RASTERIZER), 1);
        cb.push(GL_H_RAST);
        cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::DSA), 1);
        cb.push(GL_H_DSA);
        cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::VS), 1);
        cb.push(GL_H_VS);
        cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::FS), 1);
        cb.push(GL_H_FS);
        cb.cmd_header(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::VE), 1);
        cb.push(GL_H_VE);

        // Framebuffer
        cb.cmd_header(virgl_cmd::SET_FRAMEBUFFER_STATE, 0, 3);
        cb.push(1);
        cb.push(GL_H_SURF_DEPTH);
        cb.push(GL_H_SURF_COLOR);

        // Viewport
        cb.cmd_header(virgl_cmd::SET_VIEWPORT_STATE, 0, 7);
        cb.push(0);
        cb.push_f32(w as f32 / 2.0);
        cb.push_f32(h as f32 / 2.0);
        cb.push_f32(0.5);
        cb.push_f32(w as f32 / 2.0);
        cb.push_f32(h as f32 / 2.0);
        cb.push_f32(0.5);

        if !display_virtio_gpu::submit_3d(GL_CTX_ID, cb.as_bytes()) {
            display_virtio_gpu::destroy_virgl_context(GL_CTX_ID);
            return -7;
        }

        // Set scanout to our 3D colour resource
        display_virtio_gpu::set_scanout_3d(0, GL_RES_COLOR, w, h);

        // Store state
        WIDTH.store(w, Ordering::Relaxed);
        HEIGHT.store(h, Ordering::Relaxed);
        // Safety: single-threaded cooperative kernel
        unsafe {
            COLOR_BUF = Some(cbuf);
            DEPTH_BUF = Some(dbuf);
            VBO_BUF = Some(vbuf);
            CLEAR_R = 0.0;
            CLEAR_G = 0.0;
            CLEAR_B = 0.0;
            CLEAR_A = 1.0;
        }
        ACTIVE.store(true, Ordering::Relaxed);
        0
    }

    pub fn shutdown() {
        if !ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        ACTIVE.store(false, Ordering::Relaxed);
        display_virtio_gpu::destroy_virgl_context(GL_CTX_ID);
        display_virtio_gpu::flush();
        // Safety: single-threaded cooperative kernel
        unsafe {
            COLOR_BUF = None;
            DEPTH_BUF = None;
            VBO_BUF = None;
        }
    }

    pub fn clear_color(r: f32, g: f32, b: f32, a: f32) {
        // Safety: single-threaded cooperative kernel
        unsafe {
            CLEAR_R = r;
            CLEAR_G = g;
            CLEAR_B = b;
            CLEAR_A = a;
        }
    }

    /// Execute a clear.  `mask`: bit0 = color, bit1 = depth.
    pub fn clear(mask: u32) {
        if !ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        let mut cb = VirglCmdBuf::new();

        let pipe_mask = {
            let mut m = 0u32;
            if mask & 1 != 0 {
                m |= 0x01;
            } // PIPE_CLEAR_COLOR
            if mask & 2 != 0 {
                m |= 0x02;
            } // PIPE_CLEAR_DEPTH
            m
        };
        // Safety: single-threaded cooperative kernel
        let (cr, cg, cb_val, ca) = unsafe { (CLEAR_R, CLEAR_G, CLEAR_B, CLEAR_A) };

        cb.cmd_header(virgl_cmd::CLEAR, 0, 8);
        cb.push(pipe_mask);
        cb.push_f32(cr);
        cb.push_f32(cg);
        cb.push_f32(cb_val);
        cb.push_f32(ca);
        cb.push(f64_to_u64_lo(1.0));
        cb.push(f64_to_u64_hi(1.0));
        cb.push(0);

        display_virtio_gpu::submit_3d(GL_CTX_ID, cb.as_bytes());
    }

    pub fn viewport(x: u32, y: u32, w: u32, h: u32) {
        if !ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        let mut cb = VirglCmdBuf::new();
        cb.cmd_header(virgl_cmd::SET_VIEWPORT_STATE, 0, 7);
        cb.push(0);
        cb.push_f32(w as f32 / 2.0);
        cb.push_f32(h as f32 / 2.0);
        cb.push_f32(0.5);
        cb.push_f32(x as f32 + w as f32 / 2.0);
        cb.push_f32(y as f32 + h as f32 / 2.0);
        cb.push_f32(0.5);
        display_virtio_gpu::submit_3d(GL_CTX_ID, cb.as_bytes());
    }

    /// Draw an array of vertices.
    /// `mode`: 0=POINTS, 1=LINES, `2=LINE_STRIP`, `3=LINE_LOOP`,
    ///         4=TRIANGLES, `5=TRIANGLE_STRIP`, `6=TRIANGLE_FAN`
    /// `vertices`: flat f32 array [x,y,z,w, r,g,b,a, ...] — 8 floats per vtx
    pub fn draw_arrays(mode: u32, vertices: &[f32]) -> i32 {
        if !ACTIVE.load(Ordering::Relaxed) {
            return -1;
        }
        let vert_count = vertices.len() / VERTEX_FLOATS;
        if vert_count == 0 || vert_count > MAX_VERTICES {
            return -2;
        }

        let dword_count = vert_count * VERTEX_FLOATS;
        let mut cb = VirglCmdBuf::new();

        // Upload vertex data via INLINE_WRITE
        cb.cmd_header(virgl_cmd::INLINE_WRITE, 0, 8 + dword_count as u32);
        cb.push(GL_RES_VBO);
        cb.push(0);
        cb.push(0);
        cb.push(0);
        cb.push(0);
        cb.push(0);
        cb.push(0);
        cb.push(0);
        for item in vertices.iter().take(dword_count) {
            cb.push((*item).to_bits());
        }

        // Bind VBO
        cb.cmd_header(virgl_cmd::SET_VERTEX_BUFFERS, 0, 3);
        cb.push((VERTEX_FLOATS * 4) as u32); // stride = 32
        cb.push(0);
        cb.push(GL_RES_VBO);

        // Draw
        cb.cmd_header(virgl_cmd::DRAW_VBO, 0, 12);
        cb.push(vert_count as u32);
        cb.push(mode);
        cb.push(0); // start
        cb.push(0); // start_instance
        cb.push(1); // instance_count
        cb.push(0); // index_bias
        cb.push(0); // info_flags
        cb.push(0); // primitive_restart
        cb.push(0); // restart_index
        cb.push(0); // min_index
        cb.push(vert_count as u32 - 1);
        cb.push(0); // cso

        if !display_virtio_gpu::submit_3d(GL_CTX_ID, cb.as_bytes()) {
            return -3;
        }
        vert_count as i32
    }

    /// Present the current frame to the display.
    pub fn swap_buffers() {
        if !ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        let w = WIDTH.load(Ordering::Relaxed);
        let h = HEIGHT.load(Ordering::Relaxed);
        display_virtio_gpu::flush_3d_resource(GL_RES_COLOR, w, h);
    }

    pub fn get_width() -> u32 {
        WIDTH.load(Ordering::Relaxed)
    }
    pub fn get_height() -> u32 {
        HEIGHT.load(Ordering::Relaxed)
    }
}

// Public wrappers for Python FFI
pub fn gl_init() -> i32 {
    gl_context::init()
}
pub fn gl_shutdown() {
    gl_context::shutdown();
}
pub fn gl_is_active() -> bool {
    gl_context::is_active()
}
pub fn gl_clear_color(r: f32, g: f32, b: f32, a: f32) {
    gl_context::clear_color(r, g, b, a);
}
pub fn gl_clear(mask: u32) {
    gl_context::clear(mask);
}
pub fn gl_viewport(x: u32, y: u32, w: u32, h: u32) {
    gl_context::viewport(x, y, w, h);
}
pub fn gl_draw_arrays(mode: u32, vertices: &[f32]) -> i32 {
    gl_context::draw_arrays(mode, vertices)
}
pub fn gl_swap_buffers() {
    gl_context::swap_buffers();
}
pub fn gl_get_width() -> u32 {
    gl_context::get_width()
}
pub fn gl_get_height() -> u32 {
    gl_context::get_height()
}

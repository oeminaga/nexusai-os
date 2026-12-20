//! OpenGL ES 2.0 / 3.0 / 3.2 implementation backed by `VirGL`.
//!
//! This module provides the full GLES API surface.  Each GL call updates
//! internal state and/or emits `VirGL` Gallium commands that are submitted
//! to the host GPU via the `VirtIO` GPU 3D path.
//!
//! Architecture:
//!   `glXxx()` → state update → dirty-flag set
//!   `glDrawArrays/Elements()` → flush dirty state → emit `VirGL` `DRAW_VBO`
//!   `glFlush()/swap_buffers()` → `submit_3d()` to `VirtIO` GPU
//!
//! Limitations:
//!   - Single GL context (bare-metal kernel, no threading)
//!   - Fixed max resource counts (textures, buffers, programs, etc.)
//!   - GLSL compiler supports common GLES shader patterns; exotic
//!     constructs may fail at compile time with a clear error.

extern crate alloc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::display_virtio_gpu;
use crate::drivers::vga;
use crate::kernel::gl_mipmap::{align_up, box_filter_rgba8, mip_chain_layout, mip_chain_levels};
use crate::kernel::glsw;

// ═══════════════════════════════════════════════════════════════════════════
//  GL constants  (OpenGL ES 2.0 / 3.0 / 3.2)
// ═══════════════════════════════════════════════════════════════════════════

// --- Boolean ---
pub const GL_FALSE: u32 = 0;
pub const GL_TRUE: u32 = 1;

// --- Errors ---
pub const GL_NO_ERROR: u32 = 0;
pub const GL_INVALID_ENUM: u32 = 0x0500;
pub const GL_INVALID_VALUE: u32 = 0x0501;
pub const GL_INVALID_OPERATION: u32 = 0x0502;
pub const GL_OUT_OF_MEMORY: u32 = 0x0505;
pub const GL_INVALID_FRAMEBUFFER_OPERATION: u32 = 0x0506;

// --- Primitive modes ---
pub const GL_POINTS: u32 = 0x0000;
pub const GL_LINES: u32 = 0x0001;
pub const GL_LINE_LOOP: u32 = 0x0002;
pub const GL_LINE_STRIP: u32 = 0x0003;
pub const GL_TRIANGLES: u32 = 0x0004;
pub const GL_TRIANGLE_STRIP: u32 = 0x0005;
pub const GL_TRIANGLE_FAN: u32 = 0x0006;

// --- Data types ---
pub const GL_BYTE: u32 = 0x1400;
pub const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub const GL_SHORT: u32 = 0x1402;
pub const GL_UNSIGNED_SHORT: u32 = 0x1403;
pub const GL_INT: u32 = 0x1404;
pub const GL_UNSIGNED_INT: u32 = 0x1405;
pub const GL_FLOAT: u32 = 0x1406;
pub const GL_HALF_FLOAT: u32 = 0x140B;

// --- Enable/Disable caps ---
pub const GL_CULL_FACE: u32 = 0x0B44;
pub const GL_DEPTH_TEST: u32 = 0x0B71;
pub const GL_STENCIL_TEST: u32 = 0x0B90;
pub const GL_DITHER: u32 = 0x0BD0;
pub const GL_BLEND: u32 = 0x0BE2;
pub const GL_SCISSOR_TEST: u32 = 0x0C11;
pub const GL_POLYGON_OFFSET_FILL: u32 = 0x8037;
pub const GL_SAMPLE_ALPHA_TO_COVERAGE: u32 = 0x809E;
pub const GL_SAMPLE_COVERAGE: u32 = 0x80A0;

// --- Blend factors ---
pub const GL_ZERO: u32 = 0;
pub const GL_ONE: u32 = 1;
pub const GL_SRC_COLOR: u32 = 0x0300;
pub const GL_ONE_MINUS_SRC_COLOR: u32 = 0x0301;
pub const GL_SRC_ALPHA: u32 = 0x0302;
pub const GL_ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
pub const GL_DST_ALPHA: u32 = 0x0304;
pub const GL_ONE_MINUS_DST_ALPHA: u32 = 0x0305;
pub const GL_DST_COLOR: u32 = 0x0306;
pub const GL_ONE_MINUS_DST_COLOR: u32 = 0x0307;
pub const GL_SRC_ALPHA_SATURATE: u32 = 0x0308;
pub const GL_CONSTANT_COLOR: u32 = 0x8001;
pub const GL_ONE_MINUS_CONSTANT_COLOR: u32 = 0x8002;
pub const GL_CONSTANT_ALPHA: u32 = 0x8003;
pub const GL_ONE_MINUS_CONSTANT_ALPHA: u32 = 0x8004;

// --- Blend equations ---
pub const GL_FUNC_ADD: u32 = 0x8006;
pub const GL_FUNC_SUBTRACT: u32 = 0x800A;
pub const GL_FUNC_REVERSE_SUBTRACT: u32 = 0x800B;
pub const GL_MIN: u32 = 0x8007;
pub const GL_MAX: u32 = 0x8008;

// --- Depth/stencil functions ---
pub const GL_NEVER: u32 = 0x0200;
pub const GL_LESS: u32 = 0x0201;
pub const GL_EQUAL: u32 = 0x0202;
pub const GL_LEQUAL: u32 = 0x0203;
pub const GL_GREATER: u32 = 0x0204;
pub const GL_NOTEQUAL: u32 = 0x0205;
pub const GL_GEQUAL: u32 = 0x0206;
pub const GL_ALWAYS: u32 = 0x0207;

// --- Stencil ops ---
pub const GL_KEEP: u32 = 0x1E00;
pub const GL_REPLACE: u32 = 0x1E01;
pub const GL_INCR: u32 = 0x1E02;
pub const GL_DECR: u32 = 0x1E03;
pub const GL_INVERT: u32 = 0x150A;
pub const GL_INCR_WRAP: u32 = 0x8507;
pub const GL_DECR_WRAP: u32 = 0x8508;

// --- Face culling ---
pub const GL_FRONT: u32 = 0x0404;
pub const GL_BACK: u32 = 0x0405;
pub const GL_FRONT_AND_BACK: u32 = 0x0408;
pub const GL_CW: u32 = 0x0900;
pub const GL_CCW: u32 = 0x0901;

// --- Clear bits ---
pub const GL_DEPTH_BUFFER_BIT: u32 = 0x0000_0100;
pub const GL_STENCIL_BUFFER_BIT: u32 = 0x0000_0400;
pub const GL_COLOR_BUFFER_BIT: u32 = 0x0000_4000;

// --- Texture target/type ---
pub const GL_TEXTURE_2D: u32 = 0x0DE1;
pub const GL_TEXTURE_CUBE_MAP: u32 = 0x8513;
pub const GL_TEXTURE_3D: u32 = 0x806F;
pub const GL_TEXTURE_2D_ARRAY: u32 = 0x8C1A;

// --- Texture params ---
pub const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
pub const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
pub const GL_TEXTURE_WRAP_S: u32 = 0x2802;
pub const GL_TEXTURE_WRAP_T: u32 = 0x2803;
pub const GL_TEXTURE_WRAP_R: u32 = 0x8072;

pub const GL_NEAREST: u32 = 0x2600;
pub const GL_LINEAR: u32 = 0x2601;
pub const GL_NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
pub const GL_LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
pub const GL_NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
pub const GL_LINEAR_MIPMAP_LINEAR: u32 = 0x2703;

pub const GL_REPEAT: u32 = 0x2901;
pub const GL_CLAMP_TO_EDGE: u32 = 0x812F;
pub const GL_MIRRORED_REPEAT: u32 = 0x8370;

// --- Texture units ---
pub const GL_TEXTURE0: u32 = 0x84C0;
pub const GL_TEXTURE1: u32 = 0x84C1;
pub const GL_TEXTURE2: u32 = 0x84C2;
pub const GL_TEXTURE3: u32 = 0x84C3;
pub const GL_TEXTURE4: u32 = 0x84C4;
pub const GL_TEXTURE5: u32 = 0x84C5;
pub const GL_TEXTURE6: u32 = 0x84C6;
pub const GL_TEXTURE7: u32 = 0x84C7;
pub const GL_TEXTURE8: u32 = 0x84C8;
pub const GL_TEXTURE9: u32 = 0x84C9;
pub const GL_TEXTURE10: u32 = 0x84CA;
pub const GL_TEXTURE11: u32 = 0x84CB;
pub const GL_TEXTURE12: u32 = 0x84CC;
pub const GL_TEXTURE13: u32 = 0x84CD;
pub const GL_TEXTURE14: u32 = 0x84CE;
pub const GL_TEXTURE15: u32 = 0x84CF;

// --- Internal formats / pixel formats ---
pub const GL_ALPHA: u32 = 0x1906;
pub const GL_RGB: u32 = 0x1907;
pub const GL_RGBA: u32 = 0x1908;
pub const GL_LUMINANCE: u32 = 0x1909;
pub const GL_LUMINANCE_ALPHA: u32 = 0x190A;
pub const GL_DEPTH_COMPONENT: u32 = 0x1902;
pub const GL_DEPTH_COMPONENT16: u32 = 0x81A5;
pub const GL_DEPTH_COMPONENT24: u32 = 0x81A6;
pub const GL_DEPTH_COMPONENT32F: u32 = 0x8CAC;
pub const GL_DEPTH24_STENCIL8: u32 = 0x88F0;
pub const GL_RGB8: u32 = 0x8051;
pub const GL_RGBA8: u32 = 0x8058;
pub const GL_RGB565: u32 = 0x8D62;
pub const GL_RGBA4: u32 = 0x8056;
pub const GL_RGB5_A1: u32 = 0x8057;
pub const GL_R8: u32 = 0x8229;
pub const GL_RG8: u32 = 0x822B;
pub const GL_R16F: u32 = 0x822D;
pub const GL_RG16F: u32 = 0x822F;
pub const GL_RGBA16F: u32 = 0x881A;
pub const GL_R32F: u32 = 0x822E;
pub const GL_RG32F: u32 = 0x8230;
pub const GL_RGBA32F: u32 = 0x8814;
pub const GL_R8I: u32 = 0x8231;
pub const GL_R8UI: u32 = 0x8232;
pub const GL_R16I: u32 = 0x8233;
pub const GL_R16UI: u32 = 0x8234;
pub const GL_R32I: u32 = 0x8235;
pub const GL_R32UI: u32 = 0x8236;
pub const GL_RG8I: u32 = 0x8237;
pub const GL_RG8UI: u32 = 0x8238;

// --- Buffer targets ---
pub const GL_ARRAY_BUFFER: u32 = 0x8892;
pub const GL_ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
pub const GL_UNIFORM_BUFFER: u32 = 0x8A11;

// --- Buffer usage ---
pub const GL_STREAM_DRAW: u32 = 0x88E0;
pub const GL_STATIC_DRAW: u32 = 0x88E4;
pub const GL_DYNAMIC_DRAW: u32 = 0x88E8;

// --- Shader types ---
pub const GL_VERTEX_SHADER: u32 = 0x8B31;
pub const GL_FRAGMENT_SHADER: u32 = 0x8B30;
pub const GL_COMPUTE_SHADER: u32 = 0x91B9;

// --- Shader params (GetShaderiv) ---
pub const GL_SHADER_TYPE: u32 = 0x8B4F;
pub const GL_COMPILE_STATUS: u32 = 0x8B81;
pub const GL_DELETE_STATUS: u32 = 0x8B80;
pub const GL_INFO_LOG_LENGTH: u32 = 0x8B84;
pub const GL_SHADER_SOURCE_LENGTH: u32 = 0x8B88;

// --- Program params (GetProgramiv) ---
pub const GL_LINK_STATUS: u32 = 0x8B82;
pub const GL_VALIDATE_STATUS: u32 = 0x8B83;
pub const GL_ATTACHED_SHADERS: u32 = 0x8B85;
pub const GL_ACTIVE_ATTRIBUTES: u32 = 0x8B89;
pub const GL_ACTIVE_ATTRIBUTE_MAX_LENGTH: u32 = 0x8B8A;
pub const GL_ACTIVE_UNIFORMS: u32 = 0x8B86;
pub const GL_ACTIVE_UNIFORM_MAX_LENGTH: u32 = 0x8B87;

// --- Framebuffer ---
pub const GL_FRAMEBUFFER: u32 = 0x8D40;
pub const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
pub const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
pub const GL_RENDERBUFFER: u32 = 0x8D41;
pub const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
pub const GL_COLOR_ATTACHMENT1: u32 = 0x8CE1;
pub const GL_COLOR_ATTACHMENT2: u32 = 0x8CE2;
pub const GL_COLOR_ATTACHMENT3: u32 = 0x8CE3;
pub const GL_DEPTH_ATTACHMENT: u32 = 0x8D00;
pub const GL_STENCIL_ATTACHMENT: u32 = 0x8D20;
pub const GL_DEPTH_STENCIL_ATTACHMENT: u32 = 0x821A;
pub const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;

// --- GetString names ---
pub const GL_VENDOR: u32 = 0x1F00;
pub const GL_RENDERER: u32 = 0x1F01;
pub const GL_VERSION: u32 = 0x1F02;
pub const GL_SHADING_LANGUAGE_VERSION: u32 = 0x8B8C;
pub const GL_EXTENSIONS: u32 = 0x1F03;

// --- GetIntegerv / GetFloatv pnames ---
pub const GL_MAX_TEXTURE_SIZE: u32 = 0x0D33;
pub const GL_MAX_CUBE_MAP_TEXTURE_SIZE: u32 = 0x851C;
pub const GL_MAX_TEXTURE_IMAGE_UNITS: u32 = 0x8872;
pub const GL_MAX_VERTEX_ATTRIBS: u32 = 0x8869;
pub const GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS: u32 = 0x8B4C;
pub const GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS: u32 = 0x8B4D;
pub const GL_MAX_RENDERBUFFER_SIZE: u32 = 0x84E8;
pub const GL_MAX_VIEWPORT_DIMS: u32 = 0x0D3A;
pub const GL_MAX_DRAW_BUFFERS: u32 = 0x8824;
pub const GL_MAX_COLOR_ATTACHMENTS: u32 = 0x8CDF;

// --- ES 3.0: Vertex Array Objects ---
pub const GL_VERTEX_ARRAY_BINDING: u32 = 0x85B5;

// --- Pixel store (glPixelStorei) ---
pub const GL_PACK_ALIGNMENT: u32 = 0x0D05;
pub const GL_UNPACK_ALIGNMENT: u32 = 0x0CF5;

// --- ES 3.1/3.2: compute shaders + shader storage buffers ---
pub const GL_SHADER_STORAGE_BUFFER: u32 = 0x90D2;
pub const GL_MAX_COMPUTE_WORK_GROUP_COUNT: u32 = 0x91BE;
pub const GL_MAX_SHADER_STORAGE_BUFFER_BINDINGS: u32 = 0x90DD;
pub const GL_SHADER_STORAGE_BARRIER_BIT: u32 = 0x0000_2000;
pub const GL_BUFFER_UPDATE_BARRIER_BIT: u32 = 0x0000_0200;
pub const GL_ALL_BARRIER_BITS: u32 = 0xFFFF_FFFF;

// ═══════════════════════════════════════════════════════════════════════════
//  VirGL command opcodes + pipe constants
// ═══════════════════════════════════════════════════════════════════════════

mod virgl_cmd {
    pub const CREATE_OBJECT: u32 = 1;
    pub const BIND_OBJECT: u32 = 30;
    pub const DESTROY_OBJECT: u32 = 2;
    pub const CREATE_OBJECT_BLEND: u32 = 1;
    pub const CREATE_OBJECT_RASTERIZER: u32 = 3;
    pub const CREATE_OBJECT_DSA: u32 = 5;
    pub const CREATE_SURFACE: u32 = 6;
    pub const CREATE_OBJECT_SHADER_VS: u32 = 7;
    pub const CREATE_OBJECT_SHADER_FS: u32 = 8;
    pub const CREATE_OBJECT_SHADER_GS: u32 = 9;
    pub const CREATE_OBJECT_SHADER_TCS: u32 = 10;
    pub const CREATE_OBJECT_SHADER_TES: u32 = 11;
    pub const CREATE_OBJECT_SHADER_CS: u32 = 12;
    pub const SET_FRAMEBUFFER_STATE: u32 = 14;
    pub const SET_VIEWPORT_STATE: u32 = 15;
    pub const SET_SAMPLER_VIEWS: u32 = 16;
    pub const SET_SAMPLER_STATE: u32 = 17;
    pub const CLEAR: u32 = 19;
    pub const DRAW_VBO: u32 = 20;
    pub const SET_CONSTANT_BUFFER: u32 = 21;
    pub const SET_INDEX_BUFFER: u32 = 22;
    pub const SET_STENCIL_REF: u32 = 23;
    pub const SET_BLEND_COLOR: u32 = 24;
    pub const SET_SCISSOR_STATE: u32 = 25;
    pub const CREATE_OBJECT_VE: u32 = 29;
    pub const SET_VERTEX_BUFFERS: u32 = 33;
    pub const INLINE_WRITE: u32 = 38;
    pub const CREATE_SAMPLER_VIEW: u32 = 31;
    pub const CREATE_SAMPLER_STATE: u32 = 32;
    // ES 3.1+ compute support. These follow this tree's VirGL command
    // dialect (the opcodes above are already renumbered relative to upstream
    // virgl_protocol.h), so they need a renderer build that understands this
    // dialect; on stock virglrenderer the commands are ignored/unknown.
    pub const SET_SHADER_BUFFERS: u32 = 39;
    pub const LAUNCH_GRID: u32 = 40;
    pub const MEMORY_BARRIER: u32 = 41;
}

mod virgl_obj {
    pub const BLEND: u8 = 1;
    pub const RASTERIZER: u8 = 3;
    pub const DSA: u8 = 5;
    pub const VS: u8 = 7;
    pub const FS: u8 = 8;
    pub const CS: u8 = 12;
    pub const VE: u8 = 29;
    pub const SAMPLER_VIEW: u8 = 31;
    pub const SAMPLER_STATE: u8 = 32;
}

// Gallium pipe format constants.
mod pipe_fmt {
    pub const B8G8R8A8_UNORM: u32 = 1;
    pub const B8G8R8X8_UNORM: u32 = 2;
    pub const R8G8B8A8_UNORM: u32 = 67;
    pub const R8_UNORM: u32 = 64;
    pub const R8G8_UNORM: u32 = 65;
    pub const R16_FLOAT: u32 = 91;
    pub const R16G16_FLOAT: u32 = 93;
    pub const R16G16B16A16_FLOAT: u32 = 94;
    pub const R32_FLOAT: u32 = 28;
    pub const R32G32_FLOAT: u32 = 29;
    pub const R32G32B32A32_FLOAT: u32 = 31;
    pub const Z16_UNORM: u32 = 16;
    pub const Z32_FLOAT: u32 = 17;
    pub const Z24_UNORM_S8_UINT: u32 = 18;
    pub const Z32_FLOAT_S8X24_UINT: u32 = 19;
    pub const R5G6B5_UNORM: u32 = 7;
    pub const R5G5B5A1_UNORM: u32 = 8;
    pub const R4G4B4A4_UNORM: u32 = 10;
    pub const L8_UNORM: u32 = 51;
    pub const L8A8_UNORM: u32 = 53;
    pub const A8_UNORM: u32 = 55;
}

const PIPE_BUFFER: u32 = 0;
const PIPE_TEXTURE_2D: u32 = 2;
const PIPE_TEXTURE_3D: u32 = 10;
const PIPE_TEXTURE_CUBE: u32 = 6;
const PIPE_TEXTURE_2D_ARRAY: u32 = 14;

const PIPE_BIND_RENDER_TARGET: u32 = 1 << 1;
const PIPE_BIND_SAMPLER_VIEW: u32 = 1 << 3;
const PIPE_BIND_DEPTH_STENCIL: u32 = 1 << 6;
const PIPE_BIND_VERTEX_BUFFER: u32 = 1 << 4;
const PIPE_BIND_INDEX_BUFFER: u32 = 1 << 5;
const PIPE_BIND_CONSTANT_BUFFER: u32 = 1 << 7;
const PIPE_BIND_SHADER_BUFFER: u32 = 1 << 8;

// Gallium comparison functions (PIPE_FUNC_*).
fn gl_func_to_pipe(f: u32) -> u32 {
    match f {
        GL_NEVER => 0,
        GL_LESS => 1,
        GL_EQUAL => 2,
        GL_LEQUAL => 3,
        GL_GREATER => 4,
        GL_NOTEQUAL => 5,
        GL_GEQUAL => 6,
        _ => 7,
    }
}

// Gallium blend factors (PIPE_BLENDFACTOR_*).
fn gl_blend_factor_to_pipe(f: u32) -> u32 {
    match f {
        GL_ZERO => 0x11,
        GL_SRC_COLOR => 0x02,
        GL_ONE_MINUS_SRC_COLOR => 0x12,
        GL_SRC_ALPHA => 0x04,
        GL_ONE_MINUS_SRC_ALPHA => 0x14,
        GL_DST_ALPHA => 0x05,
        GL_ONE_MINUS_DST_ALPHA => 0x15,
        GL_DST_COLOR => 0x03,
        GL_ONE_MINUS_DST_COLOR => 0x13,
        GL_SRC_ALPHA_SATURATE => 0x06,
        GL_CONSTANT_COLOR => 0x0D,
        GL_ONE_MINUS_CONSTANT_COLOR => 0x1D,
        GL_CONSTANT_ALPHA => 0x0E,
        GL_ONE_MINUS_CONSTANT_ALPHA => 0x1E,
        _ => 0x01,
    }
}

// Gallium blend equations (PIPE_BLEND_*).
fn gl_blend_eq_to_pipe(eq: u32) -> u32 {
    match eq {
        GL_FUNC_SUBTRACT => 1,
        GL_FUNC_REVERSE_SUBTRACT => 2,
        GL_MIN => 3,
        GL_MAX => 4,
        _ => 0,
    }
}

// Gallium stencil ops.
fn gl_stencil_op_to_pipe(op: u32) -> u32 {
    match op {
        GL_ZERO => 1,
        GL_REPLACE => 2,
        GL_INCR => 3,
        GL_DECR => 4,
        GL_INCR_WRAP => 5,
        GL_DECR_WRAP => 6,
        GL_INVERT => 7,
        _ => 0,
    }
}

// Map GL internal format to Gallium pipe format.
fn gl_format_to_pipe(internal: u32, _format: u32, _type: u32) -> u32 {
    match internal {
        GL_RGB565 => pipe_fmt::R5G6B5_UNORM,
        GL_RGBA4 => pipe_fmt::R4G4B4A4_UNORM,
        GL_RGB5_A1 => pipe_fmt::R5G5B5A1_UNORM,
        GL_R8 => pipe_fmt::R8_UNORM,
        GL_RG8 => pipe_fmt::R8G8_UNORM,
        GL_R16F => pipe_fmt::R16_FLOAT,
        GL_RG16F => pipe_fmt::R16G16_FLOAT,
        GL_RGBA16F => pipe_fmt::R16G16B16A16_FLOAT,
        GL_R32F => pipe_fmt::R32_FLOAT,
        GL_RG32F => pipe_fmt::R32G32_FLOAT,
        GL_RGBA32F => pipe_fmt::R32G32B32A32_FLOAT,
        GL_DEPTH_COMPONENT16 => pipe_fmt::Z16_UNORM,
        GL_DEPTH_COMPONENT24 | GL_DEPTH24_STENCIL8 => pipe_fmt::Z24_UNORM_S8_UINT,
        GL_DEPTH_COMPONENT32F => pipe_fmt::Z32_FLOAT,
        GL_LUMINANCE => pipe_fmt::L8_UNORM,
        GL_LUMINANCE_ALPHA => pipe_fmt::L8A8_UNORM,
        GL_ALPHA => pipe_fmt::A8_UNORM,
        _ => pipe_fmt::R8G8B8A8_UNORM, // GL_RGB/GL_RGBA families: 3-channel input padded to RGBA
    }
}

fn pipe_format_bytes_per_pixel(fmt: u32) -> u32 {
    match fmt {
        pipe_fmt::R8_UNORM | pipe_fmt::A8_UNORM | pipe_fmt::L8_UNORM => 1,
        pipe_fmt::R8G8_UNORM
        | pipe_fmt::L8A8_UNORM
        | pipe_fmt::R5G6B5_UNORM
        | pipe_fmt::R5G5B5A1_UNORM
        | pipe_fmt::R4G4B4A4_UNORM
        | pipe_fmt::Z16_UNORM
        | pipe_fmt::R16_FLOAT => 2,
        pipe_fmt::R32G32_FLOAT | pipe_fmt::R16G16B16A16_FLOAT | pipe_fmt::Z32_FLOAT_S8X24_UINT => 8,
        pipe_fmt::R32G32B32A32_FLOAT => 16,
        _ => 4,
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  VirGL command buffer
// ═══════════════════════════════════════════════════════════════════════════

const CMD_BUF_WORDS: usize = 16384; // 64 KB — enough for complex scenes

struct CmdBuf {
    words: Vec<u32>,
}

impl CmdBuf {
    fn new() -> Self {
        Self {
            words: Vec::with_capacity(CMD_BUF_WORDS),
        }
    }
    fn reset(&mut self) {
        self.words.clear();
    }
    fn push(&mut self, w: u32) {
        self.words.push(w);
    }
    fn push_f32(&mut self, f: f32) {
        self.words.push(f.to_bits());
    }

    /// Emit command header: bits 0..15 = len, bits 16..23 = opcode, bits 24..31 = opt.
    fn cmd(&mut self, opcode: u32, opt: u32, len: u32) {
        self.push((len & 0xFFFF) | ((opcode & 0xFF) << 16) | ((opt & 0xFF) << 24));
    }

    fn as_bytes(&self) -> &[u8] {
        let ptr = self.words.as_ptr().cast::<u8>();
        let len = self.words.len() * 4;
        // Safety: self.words is a live Vec<u32>; the byte view covers len*4 bytes of the same allocation.
        unsafe { core::slice::from_raw_parts(ptr, len) }
    }

    fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Internal limits
// ═══════════════════════════════════════════════════════════════════════════

const MAX_TEXTURES: usize = 256;
const MAX_BUFFERS: usize = 256;
const MAX_SHADERS: usize = 128;
const MAX_PROGRAMS: usize = 64;
const MAX_FBOS: usize = 32;
const MAX_RBOS: usize = 64;
const MAX_VAOS: usize = 64;
const MAX_ATTRIBS: usize = 16;
const MAX_TEX_UNITS: usize = 16;
const MAX_UNIFORM_LOCS: usize = 256;
const MAX_MRT: usize = 4;
const MAX_SSBO_BINDINGS: usize = 8;
/// Payloads above this go to the host via `TRANSFER_TO_HOST_3D` (DMA) instead
/// of being inlined dword-by-dword into the `VirGL` command stream.
const INLINE_WRITE_MAX: usize = 256;

// ═══════════════════════════════════════════════════════════════════════════
//  Object types
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Clone)]
struct TexObject {
    alive: bool,
    target: u32,   // GL_TEXTURE_2D, etc.
    pipe_fmt: u32, // Gallium format
    width: u32,
    height: u32,
    depth: u32,
    levels: u32,
    res_id: u32,         // VirGL resource ID
    sampler_view_h: u32, // VirGL sampler view handle (0 = not created)
    min_filter: u32,
    mag_filter: u32,
    wrap_s: u32,
    wrap_t: u32,
    wrap_r: u32,
    sampler_state_h: u32, // VirGL sampler state handle (0 = not created)
    dirty_sampler: bool,
    backing_buf: Option<Vec<u8>>,
}

impl TexObject {
    const fn empty() -> Self {
        Self {
            alive: false,
            target: GL_TEXTURE_2D,
            pipe_fmt: 0,
            width: 0,
            height: 0,
            depth: 1,
            levels: 1,
            res_id: 0,
            sampler_view_h: 0,
            min_filter: GL_NEAREST_MIPMAP_LINEAR,
            mag_filter: GL_LINEAR,
            wrap_s: GL_REPEAT,
            wrap_t: GL_REPEAT,
            wrap_r: GL_REPEAT,
            sampler_state_h: 0,
            dirty_sampler: true,
            backing_buf: None,
        }
    }
}

#[derive(Clone)]
struct BufObject {
    alive: bool,
    target: u32, // GL_ARRAY_BUFFER, etc.
    usage: u32,
    size: usize,
    res_id: u32, // VirGL resource
    backing_buf: Option<Vec<u8>>,
}

impl BufObject {
    const fn empty() -> Self {
        Self {
            alive: false,
            target: 0,
            usage: GL_STATIC_DRAW,
            size: 0,
            res_id: 0,
            backing_buf: None,
        }
    }
}

#[derive(Clone)]
struct ShaderObject {
    alive: bool,
    shader_type: u32, // GL_VERTEX_SHADER / GL_FRAGMENT_SHADER
    source: String,
    compiled: bool,
    info_log: String,
    tgsi_tokens: Vec<u32>, // compiled TGSI
    num_inputs: u32,
    num_outputs: u32,
}

impl ShaderObject {
    fn new(stype: u32) -> Self {
        Self {
            alive: true,
            shader_type: stype,
            source: String::new(),
            compiled: false,
            info_log: String::new(),
            tgsi_tokens: Vec::new(),
            num_inputs: 0,
            num_outputs: 0,
        }
    }
}

#[derive(Clone)]
struct UniformInfo {
    name: String,
    location: i32,
    gl_type: u32,
    count: u32,     // array size
    cb_offset: u32, // offset in constant buffer (in f32 units)
}

#[derive(Clone)]
struct AttribInfo {
    name: String,
    location: u32,
    gl_type: u32,
    size: u32,
}

#[derive(Clone)]
struct ProgramObject {
    alive: bool,
    vs_id: u32,
    fs_id: u32,
    cs_id: u32, // ES 3.1+: compute shader (0 = none)
    linked: bool,
    info_log: String,
    virgl_vs_handle: u32,
    virgl_fs_handle: u32,
    virgl_cs_handle: u32,
    uniforms: Vec<UniformInfo>,
    attribs: Vec<AttribInfo>,
    uniform_data: Vec<f32>, // CPU-side constant buffer
    dirty_uniforms: bool,
}

impl ProgramObject {
    fn empty() -> Self {
        Self {
            alive: false,
            vs_id: 0,
            fs_id: 0,
            cs_id: 0,
            linked: false,
            info_log: String::new(),
            virgl_vs_handle: 0,
            virgl_fs_handle: 0,
            virgl_cs_handle: 0,
            uniforms: Vec::new(),
            attribs: Vec::new(),
            uniform_data: Vec::new(),
            dirty_uniforms: false,
        }
    }
}

#[derive(Clone, Copy)]
struct VertexAttribState {
    enabled: bool,
    size: u32,  // 1–4
    atype: u32, // GL_FLOAT, etc.
    normalized: bool,
    stride: u32,
    offset: usize,
    buffer_id: u32, // bound VBO at time of glVertexAttribPointer
}

impl VertexAttribState {
    const fn default() -> Self {
        Self {
            enabled: false,
            size: 4,
            atype: GL_FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
            buffer_id: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct VaoObject {
    alive: bool,
    attribs: [VertexAttribState; MAX_ATTRIBS],
    ibo: u32,
    virgl_ve_handle: u32,
    dirty: bool,
}

impl VaoObject {
    const fn empty() -> Self {
        Self {
            alive: false,
            attribs: [VertexAttribState::default(); MAX_ATTRIBS],
            ibo: 0,
            virgl_ve_handle: 0,
            dirty: true,
        }
    }
}

#[derive(Clone, Copy)]
struct FboAttachment {
    tex_id: u32,
    rbo_id: u32,
    level: u32,
    layer: u32,
    surface_handle: u32,
}

impl FboAttachment {
    const fn none() -> Self {
        Self {
            tex_id: 0,
            rbo_id: 0,
            level: 0,
            layer: 0,
            surface_handle: 0,
        }
    }
    fn is_attached(&self) -> bool {
        self.tex_id != 0 || self.rbo_id != 0
    }
}

#[derive(Clone)]
struct FboObject {
    alive: bool,
    color: [FboAttachment; MAX_MRT],
    depth: FboAttachment,
    stencil: FboAttachment,
}

impl FboObject {
    fn empty() -> Self {
        Self {
            alive: false,
            color: [FboAttachment::none(); MAX_MRT],
            depth: FboAttachment::none(),
            stencil: FboAttachment::none(),
        }
    }
}

#[derive(Clone)]
struct RboObject {
    alive: bool,
    pipe_fmt: u32,
    width: u32,
    height: u32,
    res_id: u32,
    backing_buf: Option<Vec<u8>>,
}

impl RboObject {
    fn empty() -> Self {
        Self {
            alive: false,
            pipe_fmt: 0,
            width: 0,
            height: 0,
            res_id: 0,
            backing_buf: None,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Dirty flags
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Clone, Copy)]
struct DirtyFlags {
    blend: bool,
    rasterizer: bool,
    dsa: bool, // depth/stencil/alpha
    viewport: bool,
    scissor: bool,
    framebuffer: bool,
    vertex_elements: bool,
    vertex_buffers: bool,
    index_buffer: bool,
    samplers: bool,
    shader_vs: bool,
    shader_fs: bool,
    blend_color: bool,
    stencil_ref: bool,
    constant_buffer_vs: bool,
    constant_buffer_fs: bool,
}

impl DirtyFlags {
    const fn all() -> Self {
        Self {
            blend: true,
            rasterizer: true,
            dsa: true,
            viewport: true,
            scissor: true,
            framebuffer: true,
            vertex_elements: true,
            vertex_buffers: true,
            index_buffer: true,
            samplers: true,
            shader_vs: true,
            shader_fs: true,
            blend_color: true,
            stencil_ref: true,
            constant_buffer_vs: true,
            constant_buffer_fs: true,
        }
    }

    fn clear(&mut self) {
        *self = Self {
            blend: false,
            rasterizer: false,
            dsa: false,
            viewport: false,
            scissor: false,
            framebuffer: false,
            vertex_elements: false,
            vertex_buffers: false,
            index_buffer: false,
            samplers: false,
            shader_vs: false,
            shader_fs: false,
            blend_color: false,
            stencil_ref: false,
            constant_buffer_vs: false,
            constant_buffer_fs: false,
        };
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  GL context (global singleton)
// ═══════════════════════════════════════════════════════════════════════════

/// Rendering backend selected at `gl_init`.
///
/// `Virgl` submits command buffers to the host GPU (QEMU virtio-gpu 3D);
/// `Software` rasterizes on the CPU via `glsw` into the scanout framebuffer
/// — the only option on real boards, where no host GPU exists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum GlBackend {
    Virgl,
    Software,
}

struct GlContext {
    // --- lifecycle ---
    active: bool,
    backend: GlBackend,
    virgl_ctx_id: u32,
    next_res_id: u32,
    next_handle: u32,
    error: u32,
    screen_w: u32,
    screen_h: u32,

    // --- objects ---
    textures: Vec<TexObject>,
    buffers: Vec<BufObject>,
    shaders: Vec<ShaderObject>,
    programs: Vec<ProgramObject>,
    fbos: Vec<FboObject>,
    rbos: Vec<RboObject>,
    vaos: Vec<VaoObject>,

    // --- bindings ---
    current_program: u32,
    bound_array_buffer: u32,
    bound_element_buffer: u32,
    bound_uniform_buffer: u32,
    bound_ssbo: u32,
    bound_fbo_draw: u32,
    bound_fbo_read: u32,
    bound_rbo: u32,
    bound_vao: u32,
    active_texture_unit: u32,
    bound_textures: [u32; MAX_TEX_UNITS],

    // --- blend state ---
    blend_enabled: bool,
    blend_src_rgb: u32,
    blend_dst_rgb: u32,
    blend_src_alpha: u32,
    blend_dst_alpha: u32,
    blend_eq_rgb: u32,
    blend_eq_alpha: u32,
    blend_color: [f32; 4],
    color_mask: [bool; 4],

    // --- depth state ---
    depth_test: bool,
    depth_func: u32,
    depth_mask: bool,
    depth_range_near: f32,
    depth_range_far: f32,

    // --- stencil state ---
    stencil_test: bool,
    stencil_func_front: u32,
    stencil_ref_front: i32,
    stencil_mask_front: u32,
    stencil_writemask_front: u32,
    stencil_op_sfail_front: u32,
    stencil_op_dpfail_front: u32,
    stencil_op_dppass_front: u32,
    stencil_func_back: u32,
    stencil_ref_back: i32,
    stencil_mask_back: u32,
    stencil_writemask_back: u32,
    stencil_op_sfail_back: u32,
    stencil_op_dpfail_back: u32,
    stencil_op_dppass_back: u32,

    // --- raster state ---
    cull_face: bool,
    cull_mode: u32,
    front_face: u32,
    scissor_test: bool,
    scissor: [i32; 4],
    polygon_offset_fill: bool,
    polygon_offset_factor: f32,
    polygon_offset_units: f32,
    line_width: f32,
    sample_alpha_to_coverage: bool,
    sample_coverage: bool,
    dither: bool,

    // --- viewport ---
    viewport: [i32; 4],

    // --- clear values ---
    clear_color: [f32; 4],
    clear_depth: f32,
    clear_stencil: i32,

    // --- VirGL handles for state objects ---
    h_blend: u32,
    h_rasterizer: u32,
    h_dsa: u32,

    // --- default framebuffer resources ---
    default_color_res: u32,
    default_depth_res: u32,
    default_color_surface: u32,
    default_depth_surface: u32,
    default_color_buf: Option<Vec<u8>>,
    default_depth_buf: Option<Vec<u8>>,

    // --- pixel store (glPixelStorei) ---
    pack_alignment: u32,
    unpack_alignment: u32,

    // --- software-backend render targets ---
    // RGBA8 color + f32 depth for the default framebuffer, plus a reusable
    // RGB888 staging buffer for `vga::draw_rgb_buffer` presents and a
    // scratch depth buffer for FBO render-to-texture.
    // When `sw_accel` is set the color buffer lives in a Mali BO owned by
    // `glaccel` (BGRX memory order so the GPU present blit needs no pixel
    // conversion); `sw_color` is empty then and `sw_accel_ptr/len` address it.
    sw_color: Vec<u8>,
    sw_depth: Vec<f32>,
    sw_present: Vec<u8>,
    sw_fbo_depth: Vec<f32>,
    sw_accel: bool,
    sw_accel_ptr: *mut u8,
    sw_accel_len: usize,

    // --- ES 3.1+: SSBO indexed bindings + generic vertex attrib values ---
    ssbo_bindings: [u32; MAX_SSBO_BINDINGS],
    const_attrib: [[f32; 4]; MAX_ATTRIBS],

    // --- command buffer ---
    cmd: CmdBuf,
    dirty: DirtyFlags,
}

// Safety: single-threaded cooperative kernel.
static mut CTX: Option<GlContext> = None;

fn ctx() -> &'static mut GlContext {
    // Safety: CTX is the single GL context owned by the single-threaded GLES FFI path (see the static's Safety note).
    unsafe { CTX.as_mut().expect("GL context not initialised") }
}

fn alloc_handle() -> u32 {
    let c = ctx();
    c.next_handle += 1;
    c.next_handle
}

fn alloc_res_id() -> u32 {
    let c = ctx();
    c.next_res_id += 1;
    c.next_res_id
}

fn set_error(e: u32) {
    let c = ctx();
    if c.error == GL_NO_ERROR {
        c.error = e;
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Initialisation / shutdown
// ═══════════════════════════════════════════════════════════════════════════

/// Initialise the GLES context.  Returns 0 on success, negative on error.
///
/// Backend selection: `VirGL` (host GPU via virtio-gpu 3D, QEMU only) when the
/// device offers it, otherwise the CPU software rasterizer — which is the
/// normal path on real boards.  Only the absence of a usable display mode is
/// fatal for both.
pub fn gl_init() -> i32 {
    // Safety: CTX is the single GL context owned by the single-threaded GLES FFI path (see the static's Safety note).
    if unsafe { CTX.is_some() } {
        return 0;
    }

    let st = vga::status();
    let w = st.mode_width as u32;
    let h = st.mode_height as u32;
    if w < 64 || h < 64 {
        return -3;
    }

    let virgl_ok = display_virtio_gpu::driver_supports_3d_submission()
        && display_virtio_gpu::driver_supports_3d_resource_pipeline();
    let backend = if virgl_ok {
        GlBackend::Virgl
    } else {
        GlBackend::Software
    };

    let virgl_ctx = 0x4700_0001u32;
    if backend == GlBackend::Virgl
        && !display_virtio_gpu::create_virgl_context(virgl_ctx, "gles-ctx")
    {
        return -4;
    }

    let mut c = GlContext {
        active: true,
        backend,
        virgl_ctx_id: virgl_ctx,
        next_res_id: 0x4700_0100,
        next_handle: 0x4700_1000,
        error: GL_NO_ERROR,
        screen_w: w,
        screen_h: h,

        textures: vec![
            TexObject {
                alive: false,
                target: 0,
                pipe_fmt: 0,
                width: 0,
                height: 0,
                depth: 1,
                levels: 1,
                res_id: 0,
                sampler_view_h: 0,
                min_filter: GL_NEAREST_MIPMAP_LINEAR,
                mag_filter: GL_LINEAR,
                wrap_s: GL_REPEAT,
                wrap_t: GL_REPEAT,
                wrap_r: GL_REPEAT,
                sampler_state_h: 0,
                dirty_sampler: true,
                backing_buf: None
            };
            MAX_TEXTURES
        ],
        buffers: vec![
            BufObject {
                alive: false,
                target: 0,
                usage: GL_STATIC_DRAW,
                size: 0,
                res_id: 0,
                backing_buf: None
            };
            MAX_BUFFERS
        ],
        shaders: Vec::new(),
        programs: Vec::new(),
        fbos: Vec::new(),
        rbos: Vec::new(),
        vaos: Vec::new(),

        current_program: 0,
        bound_array_buffer: 0,
        bound_element_buffer: 0,
        bound_uniform_buffer: 0,
        bound_ssbo: 0,
        bound_fbo_draw: 0,
        bound_fbo_read: 0,
        bound_rbo: 0,
        bound_vao: 0,
        active_texture_unit: 0,
        bound_textures: [0; MAX_TEX_UNITS],

        blend_enabled: false,
        blend_src_rgb: GL_ONE,
        blend_dst_rgb: GL_ZERO,
        blend_src_alpha: GL_ONE,
        blend_dst_alpha: GL_ZERO,
        blend_eq_rgb: GL_FUNC_ADD,
        blend_eq_alpha: GL_FUNC_ADD,
        blend_color: [0.0; 4],
        color_mask: [true; 4],

        depth_test: false,
        depth_func: GL_LESS,
        depth_mask: true,
        depth_range_near: 0.0,
        depth_range_far: 1.0,

        stencil_test: false,
        stencil_func_front: GL_ALWAYS,
        stencil_ref_front: 0,
        stencil_mask_front: 0xFFFF_FFFF,
        stencil_writemask_front: 0xFFFF_FFFF,
        stencil_op_sfail_front: GL_KEEP,
        stencil_op_dpfail_front: GL_KEEP,
        stencil_op_dppass_front: GL_KEEP,
        stencil_func_back: GL_ALWAYS,
        stencil_ref_back: 0,
        stencil_mask_back: 0xFFFF_FFFF,
        stencil_writemask_back: 0xFFFF_FFFF,
        stencil_op_sfail_back: GL_KEEP,
        stencil_op_dpfail_back: GL_KEEP,
        stencil_op_dppass_back: GL_KEEP,

        cull_face: false,
        cull_mode: GL_BACK,
        front_face: GL_CCW,
        scissor_test: false,
        scissor: [0, 0, w as i32, h as i32],
        polygon_offset_fill: false,
        polygon_offset_factor: 0.0,
        polygon_offset_units: 0.0,
        line_width: 1.0,
        sample_alpha_to_coverage: false,
        sample_coverage: false,
        dither: true,

        viewport: [0, 0, w as i32, h as i32],
        clear_color: [0.0, 0.0, 0.0, 0.0],
        clear_depth: 1.0,
        clear_stencil: 0,

        h_blend: 0,
        h_rasterizer: 0,
        h_dsa: 0,

        default_color_res: 0,
        default_depth_res: 0,
        default_color_surface: 0,
        default_depth_surface: 0,
        default_color_buf: None,
        default_depth_buf: None,

        pack_alignment: 4,
        unpack_alignment: 4,
        sw_color: Vec::new(),
        sw_depth: Vec::new(),
        sw_present: Vec::new(),
        sw_fbo_depth: Vec::new(),
        sw_accel: false,
        sw_accel_ptr: core::ptr::null_mut(),
        sw_accel_len: 0,
        ssbo_bindings: [0; MAX_SSBO_BINDINGS],
        const_attrib: [[0.0, 0.0, 0.0, 1.0]; MAX_ATTRIBS],

        cmd: CmdBuf::new(),
        dirty: DirtyFlags::all(),
    };

    // Create default framebuffer resources (colour + depth).
    if backend == GlBackend::Virgl {
        let color_res = alloc_gles_res_id(&mut c);
        let depth_res = alloc_gles_res_id(&mut c);
        let cbytes = (w * h * 4) as usize;
        let cbuf = vec![0u8; cbytes];
        let dbuf = vec![0u8; cbytes];

        display_virtio_gpu::create_resource_3d(
            color_res,
            PIPE_TEXTURE_2D,
            pipe_fmt::B8G8R8X8_UNORM,
            PIPE_BIND_RENDER_TARGET,
            w,
            h,
            1,
        );
        display_virtio_gpu::attach_backing_3d(color_res, cbuf.as_ptr() as usize, cbytes);
        display_virtio_gpu::attach_resource_to_virgl_context(virgl_ctx, color_res);

        display_virtio_gpu::create_resource_3d(
            depth_res,
            PIPE_TEXTURE_2D,
            pipe_fmt::Z32_FLOAT,
            PIPE_BIND_DEPTH_STENCIL,
            w,
            h,
            1,
        );
        display_virtio_gpu::attach_backing_3d(depth_res, dbuf.as_ptr() as usize, cbytes);
        display_virtio_gpu::attach_resource_to_virgl_context(virgl_ctx, depth_res);

        let color_surf = alloc_gles_handle(&mut c);
        let depth_surf = alloc_gles_handle(&mut c);

        c.default_color_res = color_res;
        c.default_depth_res = depth_res;
        c.default_color_surface = color_surf;
        c.default_depth_surface = depth_surf;
        c.default_color_buf = Some(cbuf);
        c.default_depth_buf = Some(dbuf);

        // Create surfaces + default pipeline state via VirGL commands.
        {
            let cmd = &mut c.cmd;
            // Colour surface
            cmd.cmd(virgl_cmd::CREATE_SURFACE, 0, 5);
            cmd.push(color_surf);
            cmd.push(color_res);
            cmd.push(pipe_fmt::B8G8R8X8_UNORM);
            cmd.push(0);
            cmd.push(0);

            // Depth surface
            cmd.cmd(virgl_cmd::CREATE_SURFACE, 0, 5);
            cmd.push(depth_surf);
            cmd.push(depth_res);
            cmd.push(pipe_fmt::Z32_FLOAT);
            cmd.push(0);
            cmd.push(0);
        }
    } else {
        // Software backend: RGBA8 color + f32 depth, presented to the vga
        // scanout at gl_swap_buffers.  When the Mali compute path is up
        // (RK3588 + mali-csf), the color buffer lives in a GPU-visible BO in
        // BGRX order so presents blit without CPU pixel conversion.
        if let Some((ptr, len)) = crate::kernel::glaccel::alloc_color_buffer(w, h) {
            c.sw_accel = true;
            c.sw_accel_ptr = ptr;
            c.sw_accel_len = len;
        } else {
            c.sw_color = vec![0u8; (w * h * 4) as usize];
        }
        c.sw_depth = vec![1.0f32; (w * h) as usize];
        c.sw_present = vec![0u8; (w * h * 3) as usize];
    }

    // Create default VAO (id=0).
    c.vaos.push(VaoObject {
        alive: true,
        ..VaoObject::empty()
    });

    // Submit setup commands.
    if !c.cmd.is_empty() {
        display_virtio_gpu::submit_3d(virgl_ctx, c.cmd.as_bytes());
        c.cmd.reset();
    }

    // Set scanout to our colour resource (VirGL only; the software backend
    // presents through vga::draw_rgb_buffer instead).
    if backend == GlBackend::Virgl {
        display_virtio_gpu::set_scanout_3d(0, c.default_color_res, w, h);
    }

    // Safety: CTX is the single GL context owned by the single-threaded GLES FFI path (see the static's Safety note).
    unsafe {
        CTX = Some(c);
    }
    0
}

fn alloc_gles_res_id(c: &mut GlContext) -> u32 {
    c.next_res_id += 1;
    c.next_res_id
}
fn alloc_gles_handle(c: &mut GlContext) -> u32 {
    c.next_handle += 1;
    c.next_handle
}

pub fn gl_shutdown() {
    // Safety: CTX is the single GL context owned by the single-threaded GLES FFI path (see the static's Safety note).
    let c = unsafe { CTX.take() };
    if let Some(c) = c {
        if c.backend == GlBackend::Virgl {
            display_virtio_gpu::destroy_virgl_context(c.virgl_ctx_id);
            display_virtio_gpu::flush();
        }
    }
}

pub fn gl_is_active() -> bool {
    // Safety: CTX is the single GL context owned by the single-threaded GLES FFI path (see the static's Safety note).
    unsafe { CTX.as_ref().is_some_and(|c| c.active) }
}

// ═══════════════════════════════════════════════════════════════════════════
//  State flush — emit dirty VirGL state before draw calls
// ═══════════════════════════════════════════════════════════════════════════

fn flush_state() {
    let c = ctx();
    if c.backend == GlBackend::Software {
        // Software rasterization reads GlContext state directly at draw
        // time — there is no host-side state to flush.
        c.dirty.clear();
        return;
    }
    let d = c.dirty;

    if d.blend {
        emit_blend_state(c);
        c.dirty.blend = false;
    }
    if d.rasterizer {
        emit_rasterizer_state(c);
        c.dirty.rasterizer = false;
    }
    if d.dsa {
        emit_dsa_state(c);
        c.dirty.dsa = false;
    }
    if d.viewport {
        emit_viewport(c);
        c.dirty.viewport = false;
    }
    if d.scissor {
        emit_scissor(c);
        c.dirty.scissor = false;
    }
    if d.framebuffer {
        emit_framebuffer(c);
        c.dirty.framebuffer = false;
    }
    if d.shader_vs || d.shader_fs {
        emit_shaders(c);
        c.dirty.shader_vs = false;
        c.dirty.shader_fs = false;
    }
    if d.blend_color {
        emit_blend_color(c);
        c.dirty.blend_color = false;
    }
    if d.stencil_ref {
        emit_stencil_ref(c);
        c.dirty.stencil_ref = false;
    }
    if d.vertex_elements {
        emit_vertex_elements(c);
        c.dirty.vertex_elements = false;
    }
    if d.vertex_buffers {
        emit_vertex_buffers(c);
        c.dirty.vertex_buffers = false;
    }
    if d.index_buffer {
        emit_index_buffer(c);
        c.dirty.index_buffer = false;
    }
    if d.samplers {
        emit_sampler_state(c);
        c.dirty.samplers = false;
    }
    if d.constant_buffer_vs {
        emit_constant_buffer(c, 0);
        c.dirty.constant_buffer_vs = false;
    }
    if d.constant_buffer_fs {
        emit_constant_buffer(c, 1);
        c.dirty.constant_buffer_fs = false;
    }
}

fn submit_cmd(c: &mut GlContext) {
    if c.backend == GlBackend::Software {
        // Defensive: software mode never emits VirGL commands; drop anything
        // a shared code path queued by mistake.
        c.cmd.reset();
        return;
    }
    if !c.cmd.is_empty() {
        display_virtio_gpu::submit_3d(c.virgl_ctx_id, c.cmd.as_bytes());
        c.cmd.reset();
    }
}

// ── Blend ──
fn emit_blend_state(c: &mut GlContext) {
    let h = alloc_gles_handle(c);
    c.cmd.cmd(virgl_cmd::CREATE_OBJECT_BLEND, 0, 11);
    c.cmd.push(h);
    c.cmd.push(0); // logicop_enable
    c.cmd.push(u32::from(c.dither));
    c.cmd.push(u32::from(c.sample_alpha_to_coverage));
    c.cmd.push(0); // alpha_to_one
    c.cmd.push(u32::from(c.blend_enabled));
    c.cmd.push(gl_blend_eq_to_pipe(c.blend_eq_rgb));
    c.cmd.push(gl_blend_factor_to_pipe(c.blend_src_rgb));
    c.cmd.push(gl_blend_factor_to_pipe(c.blend_dst_rgb));
    c.cmd.push(
        gl_blend_eq_to_pipe(c.blend_eq_alpha)
            | (gl_blend_factor_to_pipe(c.blend_src_alpha) << 8)
            | (gl_blend_factor_to_pipe(c.blend_dst_alpha) << 16),
    );
    let cm = u32::from(c.color_mask[0])
        | (if c.color_mask[1] { 2 } else { 0 })
        | (if c.color_mask[2] { 4 } else { 0 })
        | (if c.color_mask[3] { 8 } else { 0 });
    c.cmd.push(cm);

    c.cmd
        .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::BLEND), 1);
    c.cmd.push(h);
    c.h_blend = h;
}

// ── Rasterizer ──
fn emit_rasterizer_state(c: &mut GlContext) {
    let h = alloc_gles_handle(c);
    c.cmd.cmd(virgl_cmd::CREATE_OBJECT_RASTERIZER, 0, 8);
    c.cmd.push(h);
    c.cmd.push(0); // flatshade
    c.cmd.push(1); // depth_clip
                   // cull_face: 0=NONE, 1=FRONT, 2=BACK
    let cull = if c.cull_face {
        match c.cull_mode {
            GL_FRONT => 1,
            GL_BACK => 2,
            GL_FRONT_AND_BACK => 3,
            _ => 0,
        }
    } else {
        0
    };
    c.cmd.push(cull);
    c.cmd.push(0); // fill_front (FILL)
    c.cmd.push(0); // fill_back (FILL)
    let front_ccw = u32::from(c.front_face == GL_CCW);
    let scissor_bit = if c.scissor_test { 1u32 << 1 } else { 0 };
    c.cmd.push(front_ccw | scissor_bit);
    c.cmd.push(c.line_width.to_bits());

    c.cmd
        .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::RASTERIZER), 1);
    c.cmd.push(h);
    c.h_rasterizer = h;
}

// ── Depth / Stencil / Alpha ──
fn emit_dsa_state(c: &mut GlContext) {
    let h = alloc_gles_handle(c);
    c.cmd.cmd(virgl_cmd::CREATE_OBJECT_DSA, 0, 5);
    c.cmd.push(h);
    c.cmd.push(u32::from(c.depth_test));
    c.cmd.push(u32::from(c.depth_mask));
    c.cmd.push(gl_func_to_pipe(c.depth_func));
    // Stencil: pack front + back into one word
    let s_enable = u32::from(c.stencil_test);
    let s_front = s_enable
        | (gl_func_to_pipe(c.stencil_func_front) << 1)
        | (gl_stencil_op_to_pipe(c.stencil_op_sfail_front) << 4)
        | (gl_stencil_op_to_pipe(c.stencil_op_dpfail_front) << 7)
        | (gl_stencil_op_to_pipe(c.stencil_op_dppass_front) << 10)
        | ((c.stencil_mask_front & 0xFF) << 16)
        | ((c.stencil_writemask_front & 0xFF) << 24);
    c.cmd.push(s_front);

    c.cmd
        .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::DSA), 1);
    c.cmd.push(h);
    c.h_dsa = h;
}

// ── Viewport ──
fn emit_viewport(c: &mut GlContext) {
    let x = c.viewport[0] as f32;
    let y = c.viewport[1] as f32;
    let w = c.viewport[2] as f32;
    let h = c.viewport[3] as f32;
    c.cmd.cmd(virgl_cmd::SET_VIEWPORT_STATE, 0, 7);
    c.cmd.push(0); // start index
    c.cmd.push_f32(w / 2.0);
    c.cmd.push_f32(h / 2.0);
    c.cmd
        .push_f32((c.depth_range_far - c.depth_range_near) / 2.0);
    c.cmd.push_f32(x + w / 2.0);
    c.cmd.push_f32(y + h / 2.0);
    c.cmd
        .push_f32(c.depth_range_far.midpoint(c.depth_range_near));
}

// ── Scissor ──
fn emit_scissor(c: &mut GlContext) {
    c.cmd.cmd(virgl_cmd::SET_SCISSOR_STATE, 0, 3);
    c.cmd.push(0); // start index
    let x0 = c.scissor[0].max(0) as u32;
    let y0 = c.scissor[1].max(0) as u32;
    let x1 = (c.scissor[0] + c.scissor[2]).max(0) as u32;
    let y1 = (c.scissor[1] + c.scissor[3]).max(0) as u32;
    c.cmd.push(x0 | (y0 << 16));
    c.cmd.push(x1 | (y1 << 16));
}

// ── Framebuffer ──
fn emit_framebuffer(c: &mut GlContext) {
    if c.bound_fbo_draw == 0 {
        // Default framebuffer.
        c.cmd.cmd(virgl_cmd::SET_FRAMEBUFFER_STATE, 0, 3);
        c.cmd.push(1); // nr_cbufs
        c.cmd.push(c.default_depth_surface);
        c.cmd.push(c.default_color_surface);
    } else {
        let fbo = &c.fbos[c.bound_fbo_draw as usize - 1];
        let mut nr = 0u32;
        for a in &fbo.color {
            if a.is_attached() {
                nr += 1;
            } else {
                break;
            }
        }
        nr = nr.max(1);
        c.cmd.cmd(virgl_cmd::SET_FRAMEBUFFER_STATE, 0, 2 + nr);
        c.cmd.push(nr);
        c.cmd.push(if fbo.depth.is_attached() {
            fbo.depth.surface_handle
        } else {
            0
        });
        for i in 0..nr as usize {
            c.cmd.push(fbo.color[i].surface_handle);
        }
    }
}

// ── Shaders ──
fn emit_shaders(c: &mut GlContext) {
    if c.current_program == 0 {
        return;
    }
    let prog = &c.programs[c.current_program as usize - 1];
    if !prog.linked {
        return;
    }
    if prog.virgl_vs_handle != 0 {
        c.cmd
            .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::VS), 1);
        c.cmd.push(prog.virgl_vs_handle);
    }
    if prog.virgl_fs_handle != 0 {
        c.cmd
            .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::FS), 1);
        c.cmd.push(prog.virgl_fs_handle);
    }
}

// ── Blend colour ──
fn emit_blend_color(c: &mut GlContext) {
    c.cmd.cmd(virgl_cmd::SET_BLEND_COLOR, 0, 4);
    c.cmd.push_f32(c.blend_color[0]);
    c.cmd.push_f32(c.blend_color[1]);
    c.cmd.push_f32(c.blend_color[2]);
    c.cmd.push_f32(c.blend_color[3]);
}

// ── Stencil ref ──
fn emit_stencil_ref(c: &mut GlContext) {
    c.cmd.cmd(virgl_cmd::SET_STENCIL_REF, 0, 1);
    c.cmd
        .push((c.stencil_ref_front as u32 & 0xFF) | ((c.stencil_ref_back as u32 & 0xFF) << 8));
}

// ── Vertex elements ──
fn emit_vertex_elements(c: &mut GlContext) {
    let vao_idx = c.bound_vao as usize;
    let vao = &c.vaos[vao_idx];
    let mut n = 0u32;
    for a in &vao.attribs {
        if a.enabled {
            n += 1;
        }
    }
    if n == 0 {
        return;
    }
    let h = alloc_gles_handle(c);
    c.cmd.cmd(virgl_cmd::CREATE_OBJECT_VE, 0, 1 + n * 4);
    c.cmd.push(h);
    for a in &c.vaos[vao_idx].attribs {
        if !a.enabled {
            continue;
        }
        c.cmd.push(a.offset as u32); // src_offset
        c.cmd.push(0); // instance_divisor
        c.cmd.push(0); // vertex_buffer_index
        let fmt = vertex_attrib_pipe_format(a.size, a.atype, a.normalized);
        c.cmd.push(fmt);
    }
    c.cmd
        .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::VE), 1);
    c.cmd.push(h);
    // Store new handle.
    let vao = &mut c.vaos[vao_idx];
    vao.virgl_ve_handle = h;
    vao.dirty = false;
}

fn vertex_attrib_pipe_format(size: u32, atype: u32, _norm: bool) -> u32 {
    match (atype, size) {
        (GL_FLOAT, 1) => pipe_fmt::R32_FLOAT,
        (GL_FLOAT, 2) => pipe_fmt::R32G32_FLOAT,
        (GL_FLOAT, 3) => 30, // PIPE_FORMAT_R32G32B32_FLOAT
        (GL_UNSIGNED_BYTE, 4) => pipe_fmt::R8G8B8A8_UNORM,
        (GL_SHORT, 2) => 39, // R16G16_SNORM
        _ => pipe_fmt::R32G32B32A32_FLOAT,
    }
}

// ── Vertex buffers ──
fn emit_vertex_buffers(c: &mut GlContext) {
    let vao_idx = c.bound_vao as usize;
    let vao = &c.vaos[vao_idx];
    // Collect unique VBO bindings from enabled attribs.
    let mut buf_ids: [u32; MAX_ATTRIBS] = [0; MAX_ATTRIBS];
    let mut n = 0usize;
    for a in &vao.attribs {
        if a.enabled && a.buffer_id != 0 {
            let bid = a.buffer_id;
            if !buf_ids[..n].contains(&bid) {
                buf_ids[n] = bid;
                n += 1;
            }
        }
    }
    if n == 0 {
        return;
    }
    c.cmd.cmd(virgl_cmd::SET_VERTEX_BUFFERS, 0, (n * 3) as u32);
    for &bid in &buf_ids[..n] {
        let bo = &c.buffers[bid as usize - 1];
        let stride = vao
            .attribs
            .iter()
            .find(|a| a.enabled && a.buffer_id == bid)
            .map_or(0, |a| a.stride);
        c.cmd.push(stride); // stride
        c.cmd.push(0); // buffer_offset
        c.cmd.push(bo.res_id); // resource
    }
}

// ── Index buffer ──
fn emit_index_buffer(c: &mut GlContext) {
    let ibo = c.vaos[c.bound_vao as usize].ibo;
    if ibo == 0 {
        return;
    }
    let bo = &c.buffers[ibo as usize - 1];
    c.cmd.cmd(virgl_cmd::SET_INDEX_BUFFER, 0, 3);
    c.cmd.push(bo.res_id);
    c.cmd.push(2); // index_size = 2 (GL_UNSIGNED_SHORT) — default
    c.cmd.push(0); // offset
}

// ── Sampler state ──
fn emit_sampler_state(c: &mut GlContext) {
    // For each bound texture unit, ensure sampler view + sampler state exist.
    for unit in 0..MAX_TEX_UNITS {
        let tid = c.bound_textures[unit];
        if tid == 0 {
            continue;
        }
        let tex = &mut c.textures[tid as usize - 1];
        if !tex.alive || tex.res_id == 0 {
            continue;
        }

        // Create sampler view if needed.
        if tex.sampler_view_h == 0 {
            let h = alloc_handle();
            c.cmd.cmd(virgl_cmd::CREATE_SAMPLER_VIEW, 0, 6);
            c.cmd.push(h);
            c.cmd.push(tex.res_id);
            c.cmd.push(tex.pipe_fmt);
            c.cmd.push(0); // first_element
            c.cmd.push(tex.levels.saturating_sub(1)); // last_element
            c.cmd.push(0); // swizzle (identity)
            tex.sampler_view_h = h;
        }

        // Create sampler state if needed.
        if tex.dirty_sampler || tex.sampler_state_h == 0 {
            let h = alloc_handle();
            c.cmd.cmd(virgl_cmd::CREATE_SAMPLER_STATE, 0, 6);
            c.cmd.push(h);
            let wrap_s = gl_wrap_to_pipe(tex.wrap_s);
            let wrap_t = gl_wrap_to_pipe(tex.wrap_t);
            let wrap_r = gl_wrap_to_pipe(tex.wrap_r);
            c.cmd.push(wrap_s | (wrap_t << 3) | (wrap_r << 6));
            let min = gl_filter_to_pipe_min(tex.min_filter);
            let mag = gl_filter_to_pipe_mag(tex.mag_filter);
            c.cmd.push(min | (mag << 3));
            c.cmd.push(0); // lod_bias (float bits)
            c.cmd.push(0); // min_lod
            c.cmd.push(0x7F80_0000); // max_lod = INF
            tex.sampler_state_h = h;
            tex.dirty_sampler = false;
        }
    }

    // Bind sampler views and states for fragment shader stage (stage=1).
    let mut view_handles = [0u32; MAX_TEX_UNITS];
    let mut state_handles = [0u32; MAX_TEX_UNITS];
    let mut max_unit = 0;
    for unit in 0..MAX_TEX_UNITS {
        let tid = c.bound_textures[unit];
        if tid == 0 {
            continue;
        }
        let tex = &c.textures[tid as usize - 1];
        view_handles[unit] = tex.sampler_view_h;
        state_handles[unit] = tex.sampler_state_h;
        max_unit = unit + 1;
    }
    if max_unit > 0 {
        c.cmd
            .cmd(virgl_cmd::SET_SAMPLER_VIEWS, 1, 2 + max_unit as u32);
        c.cmd.push(max_unit as u32);
        c.cmd.push(0); // start
        for item in view_handles.iter().take(max_unit) {
            c.cmd.push(*item);
        }

        c.cmd
            .cmd(virgl_cmd::SET_SAMPLER_STATE, 1, 2 + max_unit as u32);
        c.cmd.push(max_unit as u32);
        c.cmd.push(0); // start
        for item in state_handles.iter().take(max_unit) {
            c.cmd.push(*item);
        }
    }
}

fn gl_wrap_to_pipe(w: u32) -> u32 {
    match w {
        GL_CLAMP_TO_EDGE => 2,
        GL_MIRRORED_REPEAT => 4,
        _ => 0,
    }
}

fn gl_filter_to_pipe_min(f: u32) -> u32 {
    match f {
        GL_NEAREST => 0,
        GL_NEAREST_MIPMAP_NEAREST => 2,
        GL_LINEAR_MIPMAP_NEAREST => 3,
        GL_NEAREST_MIPMAP_LINEAR => 4,
        GL_LINEAR_MIPMAP_LINEAR => 5,
        _ => 1,
    }
}

fn gl_filter_to_pipe_mag(f: u32) -> u32 {
    match f {
        GL_NEAREST => 0,
        _ => 1,
    }
}

// ── Constant buffer ──
fn emit_constant_buffer(c: &mut GlContext, shader_stage: u32) {
    if c.current_program == 0 {
        return;
    }
    let prog = &c.programs[c.current_program as usize - 1];
    if prog.uniform_data.is_empty() {
        return;
    }
    let n = prog.uniform_data.len() as u32;
    c.cmd
        .cmd(virgl_cmd::SET_CONSTANT_BUFFER, shader_stage, 2 + n);
    c.cmd.push(shader_stage);
    c.cmd.push(0); // index (inline constant buffer)
    for &v in &prog.uniform_data {
        c.cmd.push(v.to_bits());
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Public GLES API  — State management
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_get_error() -> u32 {
    let c = ctx();
    let e = c.error;
    c.error = GL_NO_ERROR;
    e
}

pub fn gl_enable(cap: u32) {
    gl_set_cap(cap, true);
}
pub fn gl_disable(cap: u32) {
    gl_set_cap(cap, false);
}

fn gl_set_cap(cap: u32, val: bool) {
    let c = ctx();
    match cap {
        GL_BLEND => {
            c.blend_enabled = val;
            c.dirty.blend = true;
        }
        GL_DEPTH_TEST => {
            c.depth_test = val;
            c.dirty.dsa = true;
        }
        GL_STENCIL_TEST => {
            c.stencil_test = val;
            c.dirty.dsa = true;
        }
        GL_CULL_FACE => {
            c.cull_face = val;
            c.dirty.rasterizer = true;
        }
        GL_SCISSOR_TEST => {
            c.scissor_test = val;
            c.dirty.rasterizer = true;
        }
        GL_POLYGON_OFFSET_FILL => {
            c.polygon_offset_fill = val;
            c.dirty.rasterizer = true;
        }
        GL_DITHER => {
            c.dither = val;
            c.dirty.blend = true;
        }
        GL_SAMPLE_ALPHA_TO_COVERAGE => {
            c.sample_alpha_to_coverage = val;
            c.dirty.blend = true;
        }
        GL_SAMPLE_COVERAGE => {
            c.sample_coverage = val;
        }
        _ => set_error(GL_INVALID_ENUM),
    }
}

pub fn gl_blend_func(sfactor: u32, dfactor: u32) {
    gl_blend_func_separate(sfactor, dfactor, sfactor, dfactor);
}

pub fn gl_blend_func_separate(src_rgb: u32, dst_rgb: u32, src_a: u32, dst_a: u32) {
    let c = ctx();
    c.blend_src_rgb = src_rgb;
    c.blend_dst_rgb = dst_rgb;
    c.blend_src_alpha = src_a;
    c.blend_dst_alpha = dst_a;
    c.dirty.blend = true;
}

pub fn gl_blend_equation(mode: u32) {
    gl_blend_equation_separate(mode, mode);
}

pub fn gl_blend_equation_separate(rgb: u32, alpha: u32) {
    let c = ctx();
    c.blend_eq_rgb = rgb;
    c.blend_eq_alpha = alpha;
    c.dirty.blend = true;
}

pub fn gl_blend_color(r: f32, g: f32, b: f32, a: f32) {
    let c = ctx();
    c.blend_color = [r, g, b, a];
    c.dirty.blend_color = true;
}

// 2026-10-29 (IEC 62304 §5.5.2): the four bools are the GLES2
// glColorMask(red, green, blue, alpha) ABI — parity with the API matters
// more than the bool-param shape here.
#[allow(clippy::fn_params_excessive_bools)]
pub fn gl_color_mask(r: bool, g: bool, b: bool, a: bool) {
    let c = ctx();
    c.color_mask = [r, g, b, a];
    c.dirty.blend = true;
}

pub fn gl_depth_func(func: u32) {
    let c = ctx();
    c.depth_func = func;
    c.dirty.dsa = true;
}
pub fn gl_depth_mask(flag: bool) {
    let c = ctx();
    c.depth_mask = flag;
    c.dirty.dsa = true;
}
pub fn gl_depth_rangef(n: f32, f: f32) {
    let c = ctx();
    c.depth_range_near = n;
    c.depth_range_far = f;
    c.dirty.viewport = true;
}

pub fn gl_stencil_func(func: u32, ref_val: i32, mask: u32) {
    gl_stencil_func_separate(GL_FRONT_AND_BACK, func, ref_val, mask);
}

pub fn gl_stencil_func_separate(face: u32, func: u32, ref_val: i32, mask: u32) {
    let c = ctx();
    if face == GL_FRONT || face == GL_FRONT_AND_BACK {
        c.stencil_func_front = func;
        c.stencil_ref_front = ref_val;
        c.stencil_mask_front = mask;
    }
    if face == GL_BACK || face == GL_FRONT_AND_BACK {
        c.stencil_func_back = func;
        c.stencil_ref_back = ref_val;
        c.stencil_mask_back = mask;
    }
    c.dirty.dsa = true;
    c.dirty.stencil_ref = true;
}

pub fn gl_stencil_op(sfail: u32, dpfail: u32, dppass: u32) {
    gl_stencil_op_separate(GL_FRONT_AND_BACK, sfail, dpfail, dppass);
}

pub fn gl_stencil_op_separate(face: u32, sfail: u32, dpfail: u32, dppass: u32) {
    let c = ctx();
    if face == GL_FRONT || face == GL_FRONT_AND_BACK {
        c.stencil_op_sfail_front = sfail;
        c.stencil_op_dpfail_front = dpfail;
        c.stencil_op_dppass_front = dppass;
    }
    if face == GL_BACK || face == GL_FRONT_AND_BACK {
        c.stencil_op_sfail_back = sfail;
        c.stencil_op_dpfail_back = dpfail;
        c.stencil_op_dppass_back = dppass;
    }
    c.dirty.dsa = true;
}

pub fn gl_stencil_mask(mask: u32) {
    gl_stencil_mask_separate(GL_FRONT_AND_BACK, mask);
}
pub fn gl_stencil_mask_separate(face: u32, mask: u32) {
    let c = ctx();
    if face == GL_FRONT || face == GL_FRONT_AND_BACK {
        c.stencil_writemask_front = mask;
    }
    if face == GL_BACK || face == GL_FRONT_AND_BACK {
        c.stencil_writemask_back = mask;
    }
    c.dirty.dsa = true;
}

pub fn gl_cull_face(mode: u32) {
    let c = ctx();
    c.cull_mode = mode;
    c.dirty.rasterizer = true;
}
pub fn gl_front_face(mode: u32) {
    let c = ctx();
    c.front_face = mode;
    c.dirty.rasterizer = true;
}
pub fn gl_line_width(w: f32) {
    let c = ctx();
    c.line_width = w;
    c.dirty.rasterizer = true;
}

pub fn gl_polygon_offset(factor: f32, units: f32) {
    let c = ctx();
    c.polygon_offset_factor = factor;
    c.polygon_offset_units = units;
    c.dirty.rasterizer = true;
}

pub fn gl_viewport(x: i32, y: i32, w: i32, h: i32) {
    let c = ctx();
    c.viewport = [x, y, w, h];
    c.dirty.viewport = true;
}

pub fn gl_scissor(x: i32, y: i32, w: i32, h: i32) {
    let c = ctx();
    c.scissor = [x, y, w, h];
    c.dirty.scissor = true;
}

pub fn gl_clear_color(r: f32, g: f32, b: f32, a: f32) {
    ctx().clear_color = [r, g, b, a];
}

pub fn gl_clear_depthf(d: f32) {
    ctx().clear_depth = d;
}
pub fn gl_clear_stencil(s: i32) {
    ctx().clear_stencil = s;
}

pub fn gl_clear(mask: u32) {
    let c = ctx();
    if c.backend == GlBackend::Software {
        sw_clear(c, mask);
        return;
    }
    // Flush framebuffer state first.
    if c.dirty.framebuffer {
        emit_framebuffer(c);
        c.dirty.framebuffer = false;
    }

    let mut pipe_mask = 0u32;
    if mask & GL_COLOR_BUFFER_BIT != 0 {
        pipe_mask |= 0x01;
    }
    if mask & GL_DEPTH_BUFFER_BIT != 0 {
        pipe_mask |= 0x02;
    }
    if mask & GL_STENCIL_BUFFER_BIT != 0 {
        pipe_mask |= 0x04;
    }

    c.cmd.cmd(virgl_cmd::CLEAR, 0, 8);
    c.cmd.push(pipe_mask);
    c.cmd.push_f32(c.clear_color[0]);
    c.cmd.push_f32(c.clear_color[1]);
    c.cmd.push_f32(c.clear_color[2]);
    c.cmd.push_f32(c.clear_color[3]);
    // Depth as f64 bits.
    let d = f64::from(c.clear_depth);
    let dbits = d.to_bits();
    c.cmd.push(dbits as u32);
    c.cmd.push((dbits >> 32) as u32);
    c.cmd.push(c.clear_stencil as u32);

    submit_cmd(c);
}

// ═══════════════════════════════════════════════════════════════════════════
//  Buffer objects
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_gen_buffers(n: i32, ids: &mut [u32]) {
    let c = ctx();
    for item in ids.iter_mut().take(n as usize) {
        if let Some(slot) = c.buffers.iter().position(|b| !b.alive) {
            c.buffers[slot].alive = true;
            (*item) = (slot + 1) as u32;
        } else if c.buffers.len() < MAX_BUFFERS {
            c.buffers.push(BufObject {
                alive: true,
                ..BufObject::empty()
            });
            (*item) = c.buffers.len() as u32;
        } else {
            set_error(GL_OUT_OF_MEMORY);
            (*item) = 0;
        }
    }
}

pub fn gl_delete_buffers(ids: &[u32]) {
    let c = ctx();
    for &id in ids {
        if id == 0 {
            continue;
        }
        let idx = id as usize - 1;
        if idx < c.buffers.len() && c.buffers[idx].alive {
            c.buffers[idx].alive = false;
            c.buffers[idx].backing_buf = None;
        }
    }
}

pub fn gl_bind_buffer(target: u32, buffer: u32) {
    let c = ctx();
    match target {
        GL_ARRAY_BUFFER => {
            c.bound_array_buffer = buffer;
            c.dirty.vertex_buffers = true;
        }
        GL_ELEMENT_ARRAY_BUFFER => {
            c.bound_element_buffer = buffer;
            c.vaos[c.bound_vao as usize].ibo = buffer;
            c.dirty.index_buffer = true;
        }
        GL_UNIFORM_BUFFER => {
            c.bound_uniform_buffer = buffer;
        }
        GL_SHADER_STORAGE_BUFFER => {
            c.bound_ssbo = buffer;
        }
        _ => set_error(GL_INVALID_ENUM),
    }
    if buffer != 0 {
        let idx = buffer as usize - 1;
        if idx < c.buffers.len() {
            c.buffers[idx].target = target;
        }
    }
}

/// ES 3.0/3.1: bind a buffer to an indexed target (SSBO bindings are
/// plumbed through to `gl_dispatch_compute`).
pub fn gl_bind_buffer_base(target: u32, index: u32, buffer: u32) {
    let c = ctx();
    match target {
        GL_SHADER_STORAGE_BUFFER => {
            if index as usize >= MAX_SSBO_BINDINGS {
                set_error(GL_INVALID_VALUE);
                return;
            }
            c.ssbo_bindings[index as usize] = buffer;
            if buffer != 0 {
                let idx = buffer as usize - 1;
                if idx < c.buffers.len() {
                    c.buffers[idx].target = target;
                }
            }
        }
        GL_UNIFORM_BUFFER => {
            // Indexed UBO bindings are accepted but not yet plumbed to the
            // host — uniform data currently flows through the constant
            // buffer assembled from the compiler's uniform metadata.
        }
        _ => set_error(GL_INVALID_ENUM),
    }
}

/// ES 3.0/3.1: ranged variant — this tree's `VirGL` dialect has no offset/size
/// fields on shader-buffer bindings, so a range bind collapses to a
/// full-buffer bind.
pub fn gl_bind_buffer_range(target: u32, index: u32, buffer: u32, _offset: usize, _size: usize) {
    gl_bind_buffer_base(target, index, buffer);
}

pub fn gl_buffer_data(target: u32, size: usize, data: Option<&[u8]>, usage: u32) {
    let c = ctx();
    let bid = match target {
        GL_ARRAY_BUFFER => c.bound_array_buffer,
        GL_ELEMENT_ARRAY_BUFFER => c.bound_element_buffer,
        GL_UNIFORM_BUFFER => c.bound_uniform_buffer,
        GL_SHADER_STORAGE_BUFFER => c.bound_ssbo,
        _ => {
            set_error(GL_INVALID_ENUM);
            return;
        }
    };
    if bid == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let idx = bid as usize - 1;
    c.buffers[idx].usage = usage;
    c.buffers[idx].size = size;

    // Create VirGL resource (software backend keeps only the guest backing).
    let res_id = alloc_res_id();
    let bind_flags = match target {
        GL_ARRAY_BUFFER => PIPE_BIND_VERTEX_BUFFER,
        GL_ELEMENT_ARRAY_BUFFER => PIPE_BIND_INDEX_BUFFER,
        GL_UNIFORM_BUFFER => PIPE_BIND_CONSTANT_BUFFER,
        GL_SHADER_STORAGE_BUFFER => PIPE_BIND_SHADER_BUFFER,
        _ => 0,
    };
    let virgl = c.backend == GlBackend::Virgl;
    if virgl {
        display_virtio_gpu::create_resource_3d(
            res_id,
            PIPE_BUFFER,
            pipe_fmt::R8_UNORM,
            bind_flags,
            size as u32,
            1,
            1,
        );
    }
    let backing = if let Some(d) = data {
        let mut buf = vec![0u8; size];
        buf[..d.len().min(size)].copy_from_slice(&d[..d.len().min(size)]);
        buf
    } else {
        vec![0u8; size]
    };
    if virgl {
        display_virtio_gpu::attach_backing_3d(res_id, backing.as_ptr() as usize, size);
        display_virtio_gpu::attach_resource_to_virgl_context(c.virgl_ctx_id, res_id);
    }

    // Upload data via INLINE_WRITE if provided (small) or DMA (large).
    if data.is_some() && virgl {
        if size > INLINE_WRITE_MAX {
            crate::arch::aarch64::flush_data_cache_range(
                backing.as_ptr() as usize,
                backing.as_ptr() as usize + size,
            );
            display_virtio_gpu::transfer_to_host_3d(
                c.virgl_ctx_id,
                res_id,
                0,
                0,
                0,
                size as u32,
                1,
                1,
                0,
                0,
                0,
                0,
            );
        } else {
            let dwords = size.div_ceil(4);
            c.cmd.cmd(virgl_cmd::INLINE_WRITE, 0, 8 + dwords as u32);
            c.cmd.push(res_id);
            for _ in 0..7 {
                c.cmd.push(0);
            }
            let src = backing.as_slice();
            for i in 0..dwords {
                let off = i * 4;
                let mut w = u32::from(src.get(off).copied().unwrap_or(0));
                if off + 1 < size {
                    w |= u32::from(src[off + 1]) << 8;
                }
                if off + 2 < size {
                    w |= u32::from(src[off + 2]) << 16;
                }
                if off + 3 < size {
                    w |= u32::from(src[off + 3]) << 24;
                }
                c.cmd.push(w);
            }
            submit_cmd(c);
        }
    }

    c.buffers[idx].res_id = res_id;
    c.buffers[idx].backing_buf = Some(backing);
    c.dirty.vertex_buffers = true;
}

pub fn gl_buffer_sub_data(target: u32, offset: usize, data: &[u8]) {
    let c = ctx();
    let bid = match target {
        GL_ARRAY_BUFFER => c.bound_array_buffer,
        GL_ELEMENT_ARRAY_BUFFER => c.bound_element_buffer,
        GL_UNIFORM_BUFFER => c.bound_uniform_buffer,
        GL_SHADER_STORAGE_BUFFER => c.bound_ssbo,
        _ => {
            set_error(GL_INVALID_ENUM);
            return;
        }
    };
    if bid == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let idx = bid as usize - 1;
    let bo = &mut c.buffers[idx];
    if bo.res_id == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }

    // Update backing.
    if let Some(ref mut buf) = bo.backing_buf {
        let end = (offset + data.len()).min(buf.len());
        buf[offset..end].copy_from_slice(&data[..end - offset]);
    }

    // Upload via INLINE_WRITE (small) or DMA (large) — VirGL backend only;
    // the software backend samples the guest backing updated above.
    if c.backend == GlBackend::Virgl {
        if data.len() > INLINE_WRITE_MAX {
            let Some(backing) = bo.backing_buf.as_ref() else {
                return;
            };
            crate::arch::aarch64::flush_data_cache_range(
                backing.as_ptr() as usize,
                backing.as_ptr() as usize + backing.len(),
            );
            display_virtio_gpu::transfer_to_host_3d(
                c.virgl_ctx_id,
                bo.res_id,
                offset as u32,
                0,
                0,
                data.len() as u32,
                1,
                1,
                0,
                0,
                0,
                offset as u64,
            );
            return;
        }
        let dwords = data.len().div_ceil(4);
        c.cmd.cmd(virgl_cmd::INLINE_WRITE, 0, 8 + dwords as u32);
        c.cmd.push(bo.res_id);
        c.cmd.push(0); // level
        c.cmd.push(0); // usage
        c.cmd.push(0); // stride
        c.cmd.push(0); // layer_stride
        c.cmd.push(offset as u32); // x
        c.cmd.push(0);
        c.cmd.push(0);
        for i in 0..dwords {
            let off = i * 4;
            let mut w = u32::from(data.get(off).copied().unwrap_or(0));
            if off + 1 < data.len() {
                w |= u32::from(data[off + 1]) << 8;
            }
            if off + 2 < data.len() {
                w |= u32::from(data[off + 2]) << 16;
            }
            if off + 3 < data.len() {
                w |= u32::from(data[off + 3]) << 24;
            }
            c.cmd.push(w);
        }
        submit_cmd(c);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Texture objects
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_gen_textures(n: i32, ids: &mut [u32]) {
    let c = ctx();
    for item in ids.iter_mut().take(n as usize) {
        if let Some(slot) = c.textures.iter().position(|t| !t.alive) {
            c.textures[slot] = TexObject {
                alive: true,
                ..TexObject::empty()
            };
            (*item) = (slot + 1) as u32;
        } else {
            set_error(GL_OUT_OF_MEMORY);
            (*item) = 0;
        }
    }
}

pub fn gl_delete_textures(ids: &[u32]) {
    let c = ctx();
    for &id in ids {
        if id == 0 {
            continue;
        }
        let idx = id as usize - 1;
        if idx < c.textures.len() {
            c.textures[idx] = TexObject {
                alive: false,
                ..TexObject::empty()
            };
        }
    }
}

pub fn gl_active_texture(unit: u32) {
    let c = ctx();
    let idx = unit.wrapping_sub(GL_TEXTURE0);
    if idx as usize >= MAX_TEX_UNITS {
        set_error(GL_INVALID_ENUM);
        return;
    }
    c.active_texture_unit = idx;
}

pub fn gl_bind_texture(target: u32, texture: u32) {
    let c = ctx();
    c.bound_textures[c.active_texture_unit as usize] = texture;
    if texture != 0 {
        let idx = texture as usize - 1;
        if idx < c.textures.len() {
            c.textures[idx].target = target;
        }
    }
    c.dirty.samplers = true;
}

pub fn gl_tex_image_2d(
    target: u32,
    level: i32,
    internal: u32,
    width: i32,
    height: i32,
    _border: i32,
    format: u32,
    type_: u32,
    data: Option<&[u8]>,
) {
    let c = ctx();
    let tid = c.bound_textures[c.active_texture_unit as usize];
    if tid == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let idx = tid as usize - 1;

    let pfmt = gl_format_to_pipe(internal, format, type_);
    let w = width as u32;
    let h = height as u32;
    let bpp = pipe_format_bytes_per_pixel(pfmt);
    let total_bytes = (w * h * bpp) as usize;

    // Create VirGL resource (software backend keeps only the guest backing).
    let pipe_target = match target {
        GL_TEXTURE_CUBE_MAP => PIPE_TEXTURE_CUBE,
        _ => PIPE_TEXTURE_2D,
    };
    let res_id = alloc_res_id();
    let virgl = c.backend == GlBackend::Virgl;
    if virgl {
        display_virtio_gpu::create_resource_3d(
            res_id,
            pipe_target,
            pfmt,
            PIPE_BIND_SAMPLER_VIEW | PIPE_BIND_RENDER_TARGET,
            w,
            h,
            1,
        );
    }
    let backing = if let Some(d) = data {
        let mut buf = vec![0u8; total_bytes];
        let row = (w * bpp) as usize;
        let src_stride = align_up(w * bpp, c.unpack_alignment) as usize;
        if src_stride != row && d.len() >= src_stride * (h as usize - 1) + row {
            // Client rows are padded to GL_UNPACK_ALIGNMENT — de-stride into
            // the tightly packed backing the host expects.
            for yy in 0..h as usize {
                let s = yy * src_stride;
                let dd = yy * row;
                buf[dd..dd + row].copy_from_slice(&d[s..s + row]);
            }
        } else {
            buf[..d.len().min(total_bytes)].copy_from_slice(&d[..d.len().min(total_bytes)]);
        }
        buf
    } else {
        vec![0u8; total_bytes]
    };
    if virgl {
        display_virtio_gpu::attach_backing_3d(res_id, backing.as_ptr() as usize, total_bytes);
        display_virtio_gpu::attach_resource_to_virgl_context(c.virgl_ctx_id, res_id);
    }

    if data.is_some() && total_bytes > 0 && virgl {
        if total_bytes > INLINE_WRITE_MAX {
            // Large upload: DMA the attached backing to the host instead of
            // inlining every dword into the command stream.
            crate::arch::aarch64::flush_data_cache_range(
                backing.as_ptr() as usize,
                backing.as_ptr() as usize + total_bytes,
            );
            display_virtio_gpu::transfer_to_host_3d(
                c.virgl_ctx_id,
                res_id,
                0,
                0,
                0,
                w,
                h,
                1,
                level as u32,
                w * bpp,
                0,
                0,
            );
        } else {
            let dwords = total_bytes.div_ceil(4);
            c.cmd.cmd(virgl_cmd::INLINE_WRITE, 0, 8 + dwords as u32);
            c.cmd.push(res_id);
            for _ in 0..7 {
                c.cmd.push(0);
            }
            let src = backing.as_slice();
            for i in 0..dwords {
                let off = i * 4;
                let mut word = u32::from(src.get(off).copied().unwrap_or(0));
                if off + 1 < total_bytes {
                    word |= u32::from(src[off + 1]) << 8;
                }
                if off + 2 < total_bytes {
                    word |= u32::from(src[off + 2]) << 16;
                }
                if off + 3 < total_bytes {
                    word |= u32::from(src[off + 3]) << 24;
                }
                c.cmd.push(word);
            }
            submit_cmd(c);
        }
    }

    c.textures[idx].pipe_fmt = pfmt;
    c.textures[idx].width = w;
    c.textures[idx].height = h;
    c.textures[idx].levels = (level + 1) as u32;
    c.textures[idx].res_id = res_id;
    c.textures[idx].sampler_view_h = 0; // force recreation
    c.textures[idx].backing_buf = Some(backing);
    c.dirty.samplers = true;
}

pub fn gl_tex_sub_image_2d(
    _target: u32,
    _level: i32,
    xoff: i32,
    yoff: i32,
    width: i32,
    height: i32,
    _fmt: u32,
    _type: u32,
    data: &[u8],
) {
    let c = ctx();
    let unpack = c.unpack_alignment;
    let tid = c.bound_textures[c.active_texture_unit as usize];
    if tid == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let idx = tid as usize - 1;
    let (res_id, pfmt, tex_w, tex_h) = {
        let tex = &c.textures[idx];
        (
            tex.res_id,
            tex.pipe_fmt,
            tex.width as usize,
            tex.height as usize,
        )
    };
    if res_id == 0 && c.backend == GlBackend::Virgl {
        set_error(GL_INVALID_OPERATION);
        return;
    }

    // Keep the guest backing in sync — the software backend samples from it
    // and the VirGL readback path lands in it.
    let bpp = pipe_format_bytes_per_pixel(pfmt) as usize;
    let (sub_w, sub_h) = (width.max(0) as usize, height.max(0) as usize);
    let (xo, yo) = (xoff.max(0) as usize, yoff.max(0) as usize);
    let src_stride = align_up((sub_w * bpp) as u32, unpack) as usize;
    if sub_w > 0 && sub_h > 0 && xo < tex_w && yo < tex_h {
        if let Some(backing) = c.textures[idx].backing_buf.as_mut() {
            for row in 0..sub_h.min(tex_h - yo) {
                let so = row * src_stride;
                let se = (so + sub_w * bpp).min(data.len());
                if so >= se {
                    break;
                }
                let doff = ((yo + row) * tex_w + xo) * bpp;
                let dend = (doff + (se - so)).min(backing.len());
                if doff < dend {
                    backing[doff..dend].copy_from_slice(&data[so..so + (dend - doff)]);
                }
            }
        }
    }

    if c.backend == GlBackend::Virgl {
        if data.len() > INLINE_WRITE_MAX {
            // DMA from the (just-updated) attached backing: box at
            // (xoff,yoff), rows tex_w*bpp apart in guest memory.
            if let Some(backing) = c.textures[idx].backing_buf.as_ref() {
                crate::arch::aarch64::flush_data_cache_range(
                    backing.as_ptr() as usize,
                    backing.as_ptr() as usize + backing.len(),
                );
            }
            display_virtio_gpu::transfer_to_host_3d(
                c.virgl_ctx_id,
                res_id,
                xo as u32,
                yo as u32,
                0,
                sub_w as u32,
                sub_h as u32,
                1,
                0,
                (tex_w * bpp) as u32,
                0,
                ((yo * tex_w + xo) * bpp) as u64,
            );
            return;
        }
        let dwords = data.len().div_ceil(4);
        c.cmd.cmd(virgl_cmd::INLINE_WRITE, 0, 8 + dwords as u32);
        c.cmd.push(res_id);
        c.cmd.push(0); // level
        c.cmd.push(0); // usage
                       // Row pitch of the client data, padded per GL_UNPACK_ALIGNMENT.
        c.cmd.push(align_up((width as u32) * bpp as u32, unpack));
        c.cmd.push(0); // layer_stride
        c.cmd.push(xoff as u32);
        c.cmd.push(yoff as u32);
        c.cmd.push(0); // z
        for i in 0..dwords {
            let off = i * 4;
            let mut w = u32::from(data.get(off).copied().unwrap_or(0));
            if off + 1 < data.len() {
                w |= u32::from(data[off + 1]) << 8;
            }
            if off + 2 < data.len() {
                w |= u32::from(data[off + 2]) << 16;
            }
            if off + 3 < data.len() {
                w |= u32::from(data[off + 3]) << 24;
            }
            c.cmd.push(w);
        }
        submit_cmd(c);
    }
}

pub fn gl_tex_parameteri(target: u32, pname: u32, param: u32) {
    let c = ctx();
    let tid = c.bound_textures[c.active_texture_unit as usize];
    if tid == 0 {
        return;
    }
    let tex = &mut c.textures[tid as usize - 1];
    match pname {
        GL_TEXTURE_MIN_FILTER => tex.min_filter = param,
        GL_TEXTURE_MAG_FILTER => tex.mag_filter = param,
        GL_TEXTURE_WRAP_S => tex.wrap_s = param,
        GL_TEXTURE_WRAP_T => tex.wrap_t = param,
        GL_TEXTURE_WRAP_R => tex.wrap_r = param,
        _ => {
            set_error(GL_INVALID_ENUM);
            return;
        }
    }
    tex.dirty_sampler = true;
    c.dirty.samplers = true;
    let _ = target;
}

pub fn gl_generate_mipmap(target: u32) {
    let c = ctx();
    let tid = c.bound_textures[c.active_texture_unit as usize];
    if tid == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let idx = tid as usize - 1;
    let tex = &c.textures[idx];
    if !tex.alive || tex.target != target || tex.res_id == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    // Mip generation runs on the CPU (2x2 box filter) from the guest-cached
    // level-0 pixels, so it is only available for RGBA8 textures that were
    // uploaded with data.  Immutable-storage / float / depth textures have
    // no cached source to filter from.
    if tex.pipe_fmt != pipe_fmt::R8G8B8A8_UNORM || tex.width == 0 || tex.height == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let Some(level0) = tex.backing_buf.clone() else {
        set_error(GL_INVALID_OPERATION);
        return;
    };
    let w0 = tex.width;
    let h0 = tex.height;
    let levels = mip_chain_levels(w0, h0);
    if levels <= 1 {
        return;
    }

    // Build the whole chain guest-side.
    let layout = mip_chain_layout(w0, h0);
    let total = layout
        .last()
        .map_or(0usize, |&(lw, lh, off)| (off + lw * lh * 4) as usize);
    let mut chain = vec![0u8; total];
    let n0 = level0.len().min(total);
    chain[..n0].copy_from_slice(&level0[..n0]);
    for i in 1..layout.len() {
        let (sw, sh, soff) = layout[i - 1];
        let (dw, dh, doff) = layout[i];
        let prev = chain[soff as usize..(soff + sw * sh * 4) as usize].to_vec();
        box_filter_rgba8(
            &prev,
            sw,
            sh,
            &mut chain[doff as usize..(doff + dw * dh * 4) as usize],
            dw,
            dh,
        );
    }

    // Re-create the host resource with the full level count, then upload
    // each level from its offset in the chain backing.  (VirGL only — the
    // software backend samples the chain backing directly.)
    if c.backend == GlBackend::Virgl {
        let res_id = alloc_res_id();
        display_virtio_gpu::create_resource_3d_with_levels(
            res_id,
            PIPE_TEXTURE_2D,
            pipe_fmt::R8G8B8A8_UNORM,
            PIPE_BIND_SAMPLER_VIEW | PIPE_BIND_RENDER_TARGET,
            w0,
            h0,
            1,
            levels - 1,
        );
        display_virtio_gpu::attach_backing_3d(res_id, chain.as_ptr() as usize, total);
        display_virtio_gpu::attach_resource_to_virgl_context(c.virgl_ctx_id, res_id);
        for (level, &(lw, lh, off)) in layout.iter().enumerate() {
            display_virtio_gpu::transfer_to_host_3d(
                c.virgl_ctx_id,
                res_id,
                0,
                0,
                0,
                lw,
                lh,
                1,
                level as u32,
                lw * 4,
                0,
                u64::from(off),
            );
        }
        c.textures[idx].res_id = res_id;
    }

    let tex = &mut c.textures[idx];
    tex.levels = levels;
    tex.sampler_view_h = 0; // force recreation with the new level range
    tex.dirty_sampler = true;
    tex.backing_buf = Some(chain);
    c.dirty.samplers = true;
}

pub fn gl_pixel_storei(pname: u32, param: i32) {
    let c = ctx();
    match pname {
        GL_PACK_ALIGNMENT | GL_UNPACK_ALIGNMENT => match param {
            1 | 2 | 4 | 8 => {
                if pname == GL_PACK_ALIGNMENT {
                    c.pack_alignment = param as u32;
                } else {
                    c.unpack_alignment = param as u32;
                }
            }
            _ => set_error(GL_INVALID_VALUE),
        },
        _ => set_error(GL_INVALID_ENUM),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Shader objects
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_create_shader(shader_type: u32) -> u32 {
    let c = ctx();
    match shader_type {
        GL_VERTEX_SHADER | GL_FRAGMENT_SHADER | GL_COMPUTE_SHADER => {}
        _ => {
            set_error(GL_INVALID_ENUM);
            return 0;
        }
    }
    c.shaders.push(ShaderObject::new(shader_type));
    c.shaders.len() as u32
}

pub fn gl_delete_shader(shader: u32) {
    let c = ctx();
    let idx = shader as usize - 1;
    if idx < c.shaders.len() {
        c.shaders[idx].alive = false;
    }
}

pub fn gl_shader_source(shader: u32, source: &str) {
    let c = ctx();
    let idx = shader as usize - 1;
    if idx < c.shaders.len() && c.shaders[idx].alive {
        c.shaders[idx].source = String::from(source);
        c.shaders[idx].compiled = false;
    }
}

pub fn gl_compile_shader(shader: u32) {
    let c = ctx();
    let idx = shader as usize - 1;
    if idx >= c.shaders.len() || !c.shaders[idx].alive {
        return;
    }

    let stype = c.shaders[idx].shader_type;
    let source = c.shaders[idx].source.clone();
    match crate::kernel::glsl::compile(&source, stype) {
        Ok(result) => {
            c.shaders[idx].tgsi_tokens = result.tgsi_tokens;
            c.shaders[idx].num_inputs = result.num_inputs;
            c.shaders[idx].num_outputs = result.num_outputs;
            c.shaders[idx].compiled = true;
            c.shaders[idx].info_log = String::new();
        }
        Err(msg) => {
            c.shaders[idx].compiled = false;
            c.shaders[idx].info_log = msg;
        }
    }
}

pub fn gl_get_shaderiv(shader: u32, pname: u32) -> i32 {
    let c = ctx();
    let idx = shader as usize - 1;
    if idx >= c.shaders.len() {
        return 0;
    }
    let s = &c.shaders[idx];
    match pname {
        GL_SHADER_TYPE => s.shader_type as i32,
        GL_COMPILE_STATUS => {
            if s.compiled {
                GL_TRUE as i32
            } else {
                GL_FALSE as i32
            }
        }
        GL_DELETE_STATUS => {
            if s.alive {
                GL_FALSE as i32
            } else {
                GL_TRUE as i32
            }
        }
        GL_INFO_LOG_LENGTH => s.info_log.len() as i32,
        GL_SHADER_SOURCE_LENGTH => s.source.len() as i32,
        _ => 0,
    }
}

pub fn gl_get_shader_info_log(shader: u32) -> String {
    let c = ctx();
    let idx = shader as usize - 1;
    if idx < c.shaders.len() {
        c.shaders[idx].info_log.clone()
    } else {
        String::new()
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Program objects
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_create_program() -> u32 {
    let c = ctx();
    c.programs.push(ProgramObject {
        alive: true,
        ..ProgramObject::empty()
    });
    c.programs.len() as u32
}

pub fn gl_delete_program(program: u32) {
    let c = ctx();
    let idx = program as usize - 1;
    if idx < c.programs.len() {
        c.programs[idx].alive = false;
    }
}

pub fn gl_attach_shader(program: u32, shader: u32) {
    let c = ctx();
    let pidx = program as usize - 1;
    let sidx = shader as usize - 1;
    if pidx >= c.programs.len() || sidx >= c.shaders.len() {
        return;
    }
    match c.shaders[sidx].shader_type {
        GL_VERTEX_SHADER => c.programs[pidx].vs_id = shader,
        GL_FRAGMENT_SHADER => c.programs[pidx].fs_id = shader,
        GL_COMPUTE_SHADER => c.programs[pidx].cs_id = shader,
        _ => {}
    }
}

pub fn gl_detach_shader(program: u32, shader: u32) {
    let c = ctx();
    let pidx = program as usize - 1;
    if pidx >= c.programs.len() {
        return;
    }
    let p = &mut c.programs[pidx];
    if p.vs_id == shader {
        p.vs_id = 0;
    }
    if p.fs_id == shader {
        p.fs_id = 0;
    }
    if p.cs_id == shader {
        p.cs_id = 0;
    }
}

pub fn gl_link_program(program: u32) {
    let c = ctx();
    let pidx = program as usize - 1;
    if pidx >= c.programs.len() || !c.programs[pidx].alive {
        return;
    }

    let vs_id = c.programs[pidx].vs_id;
    let fs_id = c.programs[pidx].fs_id;
    let cs_id = c.programs[pidx].cs_id;

    // ES 3.1: a compute-only program (compute shader, no graphics shaders)
    // is valid and links to a single CS object.
    if cs_id != 0 && vs_id == 0 && fs_id == 0 {
        let cs_idx = cs_id as usize - 1;
        if cs_idx >= c.shaders.len() || !c.shaders[cs_idx].compiled {
            c.programs[pidx].info_log = String::from("compute shader not compiled");
            return;
        }
        let cs_h = alloc_handle();
        if c.backend == GlBackend::Virgl {
            let cs_nwords = c.shaders[cs_idx].tgsi_tokens.len() as u32;
            c.cmd
                .cmd(virgl_cmd::CREATE_OBJECT_SHADER_CS, 0, 5 + cs_nwords);
            c.cmd.push(cs_h);
            c.cmd.push(4); // type = COMPUTE
            c.cmd.push(cs_nwords);
            c.cmd.push(c.shaders[cs_idx].num_inputs);
            c.cmd.push(c.shaders[cs_idx].num_outputs);
            let cs_tokens = &c.shaders[cs_idx].tgsi_tokens;
            for &tok in cs_tokens {
                c.cmd.push(tok);
            }
            submit_cmd(c);
        }

        c.programs[pidx].virgl_cs_handle = cs_h;
        c.programs[pidx].linked = true;
        c.programs[pidx].info_log = String::new();
        c.programs[pidx].uniform_data = vec![0.0f32; MAX_UNIFORM_LOCS];
        return;
    }

    // Validate shaders compiled.
    if vs_id == 0 || fs_id == 0 {
        c.programs[pidx].info_log = String::from("missing shader");
        return;
    }
    let vs_idx = vs_id as usize - 1;
    let fs_idx = fs_id as usize - 1;
    if !c.shaders[vs_idx].compiled || !c.shaders[fs_idx].compiled {
        c.programs[pidx].info_log = String::from("shader not compiled");
        return;
    }

    // Create VirGL shader objects (the software backend interprets the TGSI
    // tokens guest-side via `glsw`, no host objects needed).
    let vs_h = alloc_handle();
    let fs_h = alloc_handle();
    if c.backend == GlBackend::Virgl {
        let vs_tokens = &c.shaders[vs_idx].tgsi_tokens;
        let vs_nwords = vs_tokens.len() as u32;
        c.cmd
            .cmd(virgl_cmd::CREATE_OBJECT_SHADER_VS, 0, 5 + vs_nwords);
        c.cmd.push(vs_h);
        c.cmd.push(0); // type = TGSI
        c.cmd.push(vs_nwords);
        c.cmd.push(c.shaders[vs_idx].num_inputs);
        c.cmd.push(c.shaders[vs_idx].num_outputs);
        for &tok in vs_tokens {
            c.cmd.push(tok);
        }

        let fs_tokens = &c.shaders[fs_idx].tgsi_tokens;
        let fs_nwords = fs_tokens.len() as u32;
        c.cmd
            .cmd(virgl_cmd::CREATE_OBJECT_SHADER_FS, 0, 5 + fs_nwords);
        c.cmd.push(fs_h);
        c.cmd.push(1); // type = FRAGMENT
        c.cmd.push(fs_nwords);
        c.cmd.push(c.shaders[fs_idx].num_inputs);
        c.cmd.push(c.shaders[fs_idx].num_outputs);
        for &tok in fs_tokens {
            c.cmd.push(tok);
        }

        submit_cmd(c);
    }

    c.programs[pidx].virgl_vs_handle = vs_h;
    c.programs[pidx].virgl_fs_handle = fs_h;
    c.programs[pidx].linked = true;
    c.programs[pidx].info_log = String::new();

    // Extract uniform/attrib metadata from compiler output.
    // For now, allocate a 256-float constant buffer for uniforms.
    c.programs[pidx].uniform_data = vec![0.0f32; MAX_UNIFORM_LOCS];

    // Build attrib list from VS inputs.
    let glsl_meta = crate::kernel::glsl::extract_metadata(&c.shaders[vs_idx].source);
    c.programs[pidx].attribs = glsl_meta
        .attribs
        .iter()
        .enumerate()
        .map(|(i, name)| AttribInfo {
            name: name.clone(),
            location: i as u32,
            gl_type: GL_FLOAT,
            size: 4,
        })
        .collect();
    c.programs[pidx].uniforms = glsl_meta
        .uniforms
        .iter()
        .enumerate()
        .map(|(i, (name, count))| UniformInfo {
            name: name.clone(),
            location: i as i32,
            gl_type: GL_FLOAT,
            count: *count,
            cb_offset: (i * 4) as u32,
        })
        .collect();
}

pub fn gl_use_program(program: u32) {
    let c = ctx();
    c.current_program = program;
    c.dirty.shader_vs = true;
    c.dirty.shader_fs = true;
    c.dirty.constant_buffer_vs = true;
    c.dirty.constant_buffer_fs = true;
}

pub fn gl_get_programiv(program: u32, pname: u32) -> i32 {
    let c = ctx();
    let idx = program as usize - 1;
    if idx >= c.programs.len() {
        return 0;
    }
    let p = &c.programs[idx];
    match pname {
        GL_LINK_STATUS => {
            if p.linked {
                GL_TRUE as i32
            } else {
                GL_FALSE as i32
            }
        }
        GL_DELETE_STATUS => {
            if p.alive {
                GL_FALSE as i32
            } else {
                GL_TRUE as i32
            }
        }
        GL_ATTACHED_SHADERS => i32::from(p.vs_id != 0) + i32::from(p.fs_id != 0),
        GL_ACTIVE_UNIFORMS => p.uniforms.len() as i32,
        GL_ACTIVE_ATTRIBUTES => p.attribs.len() as i32,
        GL_INFO_LOG_LENGTH => p.info_log.len() as i32,
        _ => 0,
    }
}

pub fn gl_get_program_info_log(program: u32) -> String {
    let c = ctx();
    let idx = program as usize - 1;
    if idx < c.programs.len() {
        c.programs[idx].info_log.clone()
    } else {
        String::new()
    }
}

pub fn gl_get_attrib_location(program: u32, name: &str) -> i32 {
    let c = ctx();
    let idx = program as usize - 1;
    if idx >= c.programs.len() {
        return -1;
    }
    c.programs[idx]
        .attribs
        .iter()
        .position(|a| a.name == name)
        .map_or(-1, |i| i as i32)
}

pub fn gl_get_uniform_location(program: u32, name: &str) -> i32 {
    let c = ctx();
    let idx = program as usize - 1;
    if idx >= c.programs.len() {
        return -1;
    }
    c.programs[idx]
        .uniforms
        .iter()
        .position(|u| u.name == name)
        .map_or(-1, |i| i as i32)
}

pub fn gl_bind_attrib_location(program: u32, index: u32, name: &str) {
    let c = ctx();
    let idx = program as usize - 1;
    if idx >= c.programs.len() {
        return;
    }
    if let Some(a) = c.programs[idx].attribs.iter_mut().find(|a| a.name == name) {
        a.location = index;
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Uniform setters
// ═══════════════════════════════════════════════════════════════════════════

fn set_uniform_f32(loc: i32, vals: &[f32]) {
    let c = ctx();
    if c.current_program == 0 || loc < 0 {
        return;
    }
    let pidx = c.current_program as usize - 1;
    let offset = loc as usize * 4;
    let ud = &mut c.programs[pidx].uniform_data;
    for (i, &v) in vals.iter().enumerate() {
        if offset + i < ud.len() {
            ud[offset + i] = v;
        }
    }
    c.dirty.constant_buffer_vs = true;
    c.dirty.constant_buffer_fs = true;
}

pub fn gl_uniform1f(loc: i32, v0: f32) {
    set_uniform_f32(loc, &[v0, 0.0, 0.0, 0.0]);
}
pub fn gl_uniform2f(loc: i32, v0: f32, v1: f32) {
    set_uniform_f32(loc, &[v0, v1, 0.0, 0.0]);
}
pub fn gl_uniform3f(loc: i32, v0: f32, v1: f32, v2: f32) {
    set_uniform_f32(loc, &[v0, v1, v2, 0.0]);
}
pub fn gl_uniform4f(loc: i32, v0: f32, v1: f32, v2: f32, v3: f32) {
    set_uniform_f32(loc, &[v0, v1, v2, v3]);
}

pub fn gl_uniform1i(loc: i32, v0: i32) {
    set_uniform_f32(loc, &[f32::from_bits(v0 as u32), 0.0, 0.0, 0.0]);
}
pub fn gl_uniform2i(loc: i32, v0: i32, v1: i32) {
    set_uniform_f32(
        loc,
        &[
            f32::from_bits(v0 as u32),
            f32::from_bits(v1 as u32),
            0.0,
            0.0,
        ],
    );
}

pub fn gl_uniform_matrix4fv(loc: i32, _count: i32, _transpose: bool, values: &[f32]) {
    let c = ctx();
    if c.current_program == 0 || loc < 0 {
        return;
    }
    let pidx = c.current_program as usize - 1;
    let offset = loc as usize * 4;
    let ud = &mut c.programs[pidx].uniform_data;
    for (i, &v) in values.iter().enumerate() {
        if offset + i < ud.len() {
            ud[offset + i] = v;
        }
    }
    c.dirty.constant_buffer_vs = true;
    c.dirty.constant_buffer_fs = true;
}

pub fn gl_uniform_matrix3fv(loc: i32, count: i32, transpose: bool, values: &[f32]) {
    gl_uniform_matrix4fv(loc, count, transpose, values);
}

pub fn gl_uniform_matrix2fv(loc: i32, count: i32, transpose: bool, values: &[f32]) {
    gl_uniform_matrix4fv(loc, count, transpose, values);
}

// ═══════════════════════════════════════════════════════════════════════════
//  Vertex attrib state
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_enable_vertex_attrib_array(index: u32) {
    let c = ctx();
    let vao = &mut c.vaos[c.bound_vao as usize];
    if (index as usize) < MAX_ATTRIBS {
        vao.attribs[index as usize].enabled = true;
        vao.dirty = true;
        c.dirty.vertex_elements = true;
    }
}

pub fn gl_disable_vertex_attrib_array(index: u32) {
    let c = ctx();
    let vao = &mut c.vaos[c.bound_vao as usize];
    if (index as usize) < MAX_ATTRIBS {
        vao.attribs[index as usize].enabled = false;
        vao.dirty = true;
        c.dirty.vertex_elements = true;
    }
}

pub fn gl_vertex_attrib_pointer(
    index: u32,
    size: i32,
    type_: u32,
    normalized: bool,
    stride: i32,
    offset: usize,
) {
    let c = ctx();
    let vao = &mut c.vaos[c.bound_vao as usize];
    if (index as usize) < MAX_ATTRIBS {
        let a = &mut vao.attribs[index as usize];
        a.size = size as u32;
        a.atype = type_;
        a.normalized = normalized;
        a.stride = stride as u32;
        a.offset = offset;
        a.buffer_id = c.bound_array_buffer;
        vao.dirty = true;
        c.dirty.vertex_elements = true;
        c.dirty.vertex_buffers = true;
    }
}

pub fn gl_vertex_attrib4f(index: u32, x: f32, y: f32, z: f32, w: f32) {
    let c = ctx();
    if index as usize >= MAX_ATTRIBS {
        set_error(GL_INVALID_VALUE);
        return;
    }
    // Generic (non-array) attribute value, consumed by attributes whose
    // array is disabled.  Gallium has no constant-attribute concept, so the
    // value is tracked in state here; draws currently source only enabled
    // arrays — constant feeding would need a per-draw constant VBO.
    c.const_attrib[index as usize] = [x, y, z, w];
}

/// Current generic vertex attribute value set via `gl_vertex_attrib4f`.
pub fn gl_get_vertex_attrib4f(index: u32) -> [f32; 4] {
    let c = ctx();
    if index as usize >= MAX_ATTRIBS {
        return [0.0, 0.0, 0.0, 1.0];
    }
    c.const_attrib[index as usize]
}

// ═══════════════════════════════════════════════════════════════════════════
//  VAO (Vertex Array Objects — ES 3.0)
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_gen_vertex_arrays(n: i32, ids: &mut [u32]) {
    let c = ctx();
    for item in ids.iter_mut().take(n as usize) {
        c.vaos.push(VaoObject {
            alive: true,
            ..VaoObject::empty()
        });
        (*item) = c.vaos.len() as u32 - 1; // 0 = default VAO, 1+ = user VAOs
    }
}

pub fn gl_delete_vertex_arrays(ids: &[u32]) {
    let c = ctx();
    for &id in ids {
        if id == 0 {
            continue;
        }
        if (id as usize) < c.vaos.len() {
            c.vaos[id as usize].alive = false;
        }
    }
}

pub fn gl_bind_vertex_array(vao: u32) {
    let c = ctx();
    if (vao as usize) < c.vaos.len() {
        c.bound_vao = vao;
        c.dirty.vertex_elements = true;
        c.dirty.vertex_buffers = true;
        c.dirty.index_buffer = true;
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Framebuffer objects
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_gen_framebuffers(n: i32, ids: &mut [u32]) {
    let c = ctx();
    for item in ids.iter_mut().take(n as usize) {
        c.fbos.push(FboObject {
            alive: true,
            ..FboObject::empty()
        });
        (*item) = c.fbos.len() as u32;
    }
}

pub fn gl_delete_framebuffers(ids: &[u32]) {
    let c = ctx();
    for &id in ids {
        if id == 0 {
            continue;
        }
        let idx = id as usize - 1;
        if idx < c.fbos.len() {
            c.fbos[idx].alive = false;
        }
    }
}

pub fn gl_bind_framebuffer(target: u32, fbo: u32) {
    let c = ctx();
    match target {
        GL_FRAMEBUFFER | GL_DRAW_FRAMEBUFFER => {
            c.bound_fbo_draw = fbo;
        }
        GL_READ_FRAMEBUFFER => {
            c.bound_fbo_read = fbo;
        }
        _ => {
            set_error(GL_INVALID_ENUM);
            return;
        }
    }
    c.dirty.framebuffer = true;
}

pub fn gl_framebuffer_texture_2d(
    _target: u32,
    attachment: u32,
    _tex_target: u32,
    texture: u32,
    level: i32,
) {
    let c = ctx();
    if c.bound_fbo_draw == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let fbo = &mut c.fbos[c.bound_fbo_draw as usize - 1];
    let aslot = match attachment {
        GL_COLOR_ATTACHMENT0 => Some(&mut fbo.color[0]),
        GL_COLOR_ATTACHMENT1 => Some(&mut fbo.color[1]),
        GL_COLOR_ATTACHMENT2 => Some(&mut fbo.color[2]),
        GL_COLOR_ATTACHMENT3 => Some(&mut fbo.color[3]),
        GL_DEPTH_ATTACHMENT | GL_DEPTH_STENCIL_ATTACHMENT => Some(&mut fbo.depth),
        GL_STENCIL_ATTACHMENT => Some(&mut fbo.stencil),
        _ => {
            set_error(GL_INVALID_ENUM);
            None
        }
    };
    if let Some(a) = aslot {
        a.tex_id = texture;
        a.rbo_id = 0;
        a.level = level as u32;
        // Create VirGL surface for this attachment (software rendering
        // targets the texture's guest backing directly).
        if texture != 0 && c.backend == GlBackend::Virgl {
            let tex = &c.textures[texture as usize - 1];
            let h = alloc_handle();
            c.cmd.cmd(virgl_cmd::CREATE_SURFACE, 0, 5);
            c.cmd.push(h);
            c.cmd.push(tex.res_id);
            c.cmd.push(tex.pipe_fmt);
            c.cmd.push(level as u32);
            c.cmd.push(0);
            a.surface_handle = h;
            submit_cmd(c);
        } else {
            a.surface_handle = 0;
        }
    }
    c.dirty.framebuffer = true;
}

pub fn gl_check_framebuffer_status(_target: u32) -> u32 {
    let c = ctx();
    if c.bound_fbo_draw == 0 {
        return GL_FRAMEBUFFER_COMPLETE;
    }
    let fbo = &c.fbos[c.bound_fbo_draw as usize - 1];
    if fbo.color[0].is_attached() {
        GL_FRAMEBUFFER_COMPLETE
    } else {
        0x8CD6 /* INCOMPLETE_ATTACHMENT */
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Renderbuffer objects
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_gen_renderbuffers(n: i32, ids: &mut [u32]) {
    let c = ctx();
    for item in ids.iter_mut().take(n as usize) {
        c.rbos.push(RboObject::empty());
        c.rbos.last_mut().unwrap().alive = true;
        (*item) = c.rbos.len() as u32;
    }
}

pub fn gl_delete_renderbuffers(ids: &[u32]) {
    let c = ctx();
    for &id in ids {
        if id == 0 {
            continue;
        }
        let idx = id as usize - 1;
        if idx < c.rbos.len() {
            c.rbos[idx].alive = false;
        }
    }
}

pub fn gl_bind_renderbuffer(_target: u32, rbo: u32) {
    ctx().bound_rbo = rbo;
}

pub fn gl_renderbuffer_storage(_target: u32, internal_format: u32, width: i32, height: i32) {
    let c = ctx();
    if c.bound_rbo == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let idx = c.bound_rbo as usize - 1;
    let rbo = &mut c.rbos[idx];
    let pfmt = gl_format_to_pipe(internal_format, 0, 0);
    rbo.pipe_fmt = pfmt;
    rbo.width = width as u32;
    rbo.height = height as u32;

    let res_id = alloc_res_id();
    let bpp = pipe_format_bytes_per_pixel(pfmt);
    let total = (width as u32 * height as u32 * bpp) as usize;
    let backing = vec![0u8; total];
    if c.backend == GlBackend::Virgl {
        let bind = if is_depth_format(internal_format) {
            PIPE_BIND_DEPTH_STENCIL
        } else {
            PIPE_BIND_RENDER_TARGET
        };
        display_virtio_gpu::create_resource_3d(
            res_id,
            PIPE_TEXTURE_2D,
            pfmt,
            bind,
            width as u32,
            height as u32,
            1,
        );
        display_virtio_gpu::attach_backing_3d(res_id, backing.as_ptr() as usize, total);
        display_virtio_gpu::attach_resource_to_virgl_context(c.virgl_ctx_id, res_id);
    }
    let rbo = &mut c.rbos[idx];
    rbo.res_id = res_id;
    rbo.backing_buf = Some(backing);
}

pub fn gl_framebuffer_renderbuffer(_target: u32, attachment: u32, _rb_target: u32, rbo: u32) {
    let c = ctx();
    if c.bound_fbo_draw == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let fbo = &mut c.fbos[c.bound_fbo_draw as usize - 1];
    let aslot = match attachment {
        GL_COLOR_ATTACHMENT0 => Some(&mut fbo.color[0]),
        GL_DEPTH_ATTACHMENT | GL_DEPTH_STENCIL_ATTACHMENT => Some(&mut fbo.depth),
        GL_STENCIL_ATTACHMENT => Some(&mut fbo.stencil),
        _ => {
            set_error(GL_INVALID_ENUM);
            None
        }
    };
    if let Some(a) = aslot {
        a.rbo_id = rbo;
        a.tex_id = 0;
        if rbo != 0 {
            let rb = &c.rbos[rbo as usize - 1];
            let h = alloc_handle();
            c.cmd.cmd(virgl_cmd::CREATE_SURFACE, 0, 5);
            c.cmd.push(h);
            c.cmd.push(rb.res_id);
            c.cmd.push(rb.pipe_fmt);
            c.cmd.push(0);
            c.cmd.push(0);
            a.surface_handle = h;
            submit_cmd(c);
        }
    }
    c.dirty.framebuffer = true;
}

fn is_depth_format(f: u32) -> bool {
    matches!(
        f,
        GL_DEPTH_COMPONENT
            | GL_DEPTH_COMPONENT16
            | GL_DEPTH_COMPONENT24
            | GL_DEPTH_COMPONENT32F
            | GL_DEPTH24_STENCIL8
    )
}

// ═══════════════════════════════════════════════════════════════════════════
//  Draw calls
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_draw_arrays(mode: u32, first: i32, count: i32) {
    if count <= 0 || first < 0 {
        return;
    }
    if ctx().backend == GlBackend::Software {
        sw_draw(ctx(), mode, first as usize, count as usize, None);
        return;
    }
    flush_state();
    let c = ctx();
    c.cmd.cmd(virgl_cmd::DRAW_VBO, 0, 12);
    c.cmd.push(count as u32); // count
    c.cmd.push(mode); // mode
    c.cmd.push(first as u32); // start
    c.cmd.push(0); // start_instance
    c.cmd.push(1); // instance_count
    c.cmd.push(0); // index_bias
    c.cmd.push(0); // info_flags (non-indexed)
    c.cmd.push(0); // primitive_restart
    c.cmd.push(0); // restart_index
    c.cmd.push(0); // min_index
    c.cmd.push((first + count - 1).max(0) as u32); // max_index
    c.cmd.push(0); // cso (index_size=0 for non-indexed)
    submit_cmd(c);
}

pub fn gl_draw_elements(mode: u32, count: i32, type_: u32, _offset: usize) {
    let index_size = match type_ {
        GL_UNSIGNED_BYTE => 1u32,
        GL_UNSIGNED_SHORT => 2,
        GL_UNSIGNED_INT => 4,
        _ => {
            set_error(GL_INVALID_ENUM);
            return;
        }
    };
    if count <= 0 {
        return;
    }
    if ctx().backend == GlBackend::Software {
        sw_draw(ctx(), mode, 0, count as usize, Some(index_size as usize));
        return;
    }
    flush_state();
    let c = ctx();
    c.cmd.cmd(virgl_cmd::DRAW_VBO, 0, 12);
    c.cmd.push(count as u32);
    c.cmd.push(mode);
    c.cmd.push(0); // start
    c.cmd.push(0); // start_instance
    c.cmd.push(1); // instance_count
    c.cmd.push(0); // index_bias
    c.cmd.push(1); // info_flags = indexed
    c.cmd.push(0); // primitive_restart
    c.cmd.push(0); // restart_index
    c.cmd.push(0); // min_index
    c.cmd.push(count as u32 - 1); // max_index
    c.cmd.push(index_size); // cso (index size)
    submit_cmd(c);
}

/// ES 3.0: Instanced drawing.
pub fn gl_draw_arrays_instanced(mode: u32, first: i32, count: i32, instance_count: i32) {
    if count <= 0 || first < 0 {
        return;
    }
    if ctx().backend == GlBackend::Software {
        // Software backend renders each instance identically (no
        // gl_InstanceID in the GLSL subset), so instance 0 suffices.
        sw_draw(ctx(), mode, first as usize, count as usize, None);
        return;
    }
    flush_state();
    let c = ctx();
    c.cmd.cmd(virgl_cmd::DRAW_VBO, 0, 12);
    c.cmd.push(count as u32);
    c.cmd.push(mode);
    c.cmd.push(first as u32);
    c.cmd.push(0);
    c.cmd.push(instance_count as u32);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push((first + count - 1).max(0) as u32);
    c.cmd.push(0);
    submit_cmd(c);
}

pub fn gl_draw_elements_instanced(
    mode: u32,
    count: i32,
    type_: u32,
    _offset: usize,
    instance_count: i32,
) {
    let idx_sz = match type_ {
        GL_UNSIGNED_BYTE => 1u32,
        GL_UNSIGNED_INT => 4,
        _ => 2,
    };
    if count <= 0 {
        return;
    }
    if ctx().backend == GlBackend::Software {
        sw_draw(ctx(), mode, 0, count as usize, Some(idx_sz as usize));
        return;
    }
    flush_state();
    let c = ctx();
    c.cmd.cmd(virgl_cmd::DRAW_VBO, 0, 12);
    c.cmd.push(count as u32);
    c.cmd.push(mode);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push(instance_count as u32);
    c.cmd.push(0);
    c.cmd.push(1);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push(0);
    c.cmd.push(count as u32 - 1);
    c.cmd.push(idx_sz);
    submit_cmd(c);
}

// ═══════════════════════════════════════════════════════════════════════════
//  Sync / present
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_flush() {
    let c = ctx();
    submit_cmd(c);
}

pub fn gl_finish() {
    gl_flush();
}

pub fn gl_swap_buffers() {
    let c = ctx();
    if c.backend == GlBackend::Software {
        sw_present(c);
        return;
    }
    submit_cmd(c);
    display_virtio_gpu::flush_3d_resource(c.default_color_res, c.screen_w, c.screen_h);
}

// ═══════════════════════════════════════════════════════════════════════════
//  Read / query
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_read_pixels(x: i32, y: i32, w: i32, h: i32, fmt: u32, type_: u32, buf: &mut [u8]) {
    // Only RGBA/UNSIGNED_BYTE is supported (the mandatory GLES readback
    // combination for an RGBA8 framebuffer).
    if fmt != GL_RGBA || type_ != GL_UNSIGNED_BYTE {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    if w < 0 || h < 0 {
        set_error(GL_INVALID_VALUE);
        return;
    }
    if w == 0 || h == 0 {
        return;
    }
    let (w, h) = (w as u32, h as u32);

    let c = ctx();
    // Resolve the read source: the READ_FRAMEBUFFER binding's color
    // attachment 0, or the default framebuffer when no FBO is bound.
    // `bgrx` marks sources whose backing is B8G8R8X8 (channel swap + opaque
    // alpha on the way out).
    let (res_id, src_w, src_h, bgrx) = if c.bound_fbo_read != 0 {
        let fidx = c.bound_fbo_read as usize - 1;
        if fidx >= c.fbos.len() {
            set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        let att = c.fbos[fidx].color[0];
        if !att.is_attached() {
            set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        if att.tex_id != 0 {
            let tidx = att.tex_id as usize - 1;
            if tidx >= c.textures.len() || c.textures[tidx].res_id == 0 {
                set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
                return;
            }
            let t = &c.textures[tidx];
            (t.res_id, t.width, t.height, false)
        } else {
            let ridx = att.rbo_id as usize - 1;
            if ridx >= c.rbos.len() || c.rbos[ridx].res_id == 0 {
                set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
                return;
            }
            let r = &c.rbos[ridx];
            (
                r.res_id,
                r.width,
                r.height,
                r.pipe_fmt == pipe_fmt::B8G8R8X8_UNORM || r.pipe_fmt == pipe_fmt::B8G8R8A8_UNORM,
            )
        }
    } else {
        // The VirGL default framebuffer is B8G8R8X8; the Mali-accelerated
        // software one is BGRX (blit-direct); the plain software one is
        // RGBA8.  Both BGRX forms need the swap on readback.
        (
            c.default_color_res,
            c.screen_w,
            c.screen_h,
            c.backend == GlBackend::Virgl || c.sw_accel,
        )
    };
    let pack_align = c.pack_alignment;
    let dst_stride = align_up(w * 4, pack_align) as usize;
    let need = dst_stride * (h as usize - 1) + (w * 4) as usize;
    if buf.len() < need {
        set_error(GL_INVALID_OPERATION);
        return;
    }

    if c.backend == GlBackend::Software {
        // No host round-trip: read the CPU-side backing directly (the accel
        // BO in Mali mode, the heap buffer otherwise).
        let accel_buf: &[u8] = if c.sw_accel && !c.sw_accel_ptr.is_null() {
            let (ptr, len) = (c.sw_accel_ptr, c.sw_accel_len);
            // Safety: see SwColorStorage::Raw — the BO outlives the context.
            unsafe { core::slice::from_raw_parts(ptr, len) }
        } else {
            &[]
        };
        let backing: &[u8] = if c.bound_fbo_read != 0 {
            let att = c.fbos[c.bound_fbo_read as usize - 1].color[0];
            if att.tex_id != 0 {
                c.textures[att.tex_id as usize - 1].backing_buf.as_deref()
            } else {
                c.rbos[att.rbo_id as usize - 1].backing_buf.as_deref()
            }
        } else if c.sw_accel {
            Some(accel_buf)
        } else {
            Some(c.sw_color.as_slice())
        }
        .unwrap_or(&[]);
        if backing.len() < (src_w * src_h * 4) as usize {
            set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
            return;
        }
        copy_readback(backing, src_w, src_h, bgrx, x, y, w, h, pack_align, buf);
        return;
    }
    if res_id == 0 {
        set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
        return;
    }

    // Flush pending draws so the host image is up to date, then read the
    // whole source surface back into its attached guest backing.
    submit_cmd(c);
    let c = ctx();
    if !display_virtio_gpu::transfer_from_host_3d(
        c.virgl_ctx_id,
        res_id,
        0,
        0,
        0,
        src_w,
        src_h,
        1,
        0,
        src_w * 4,
        0,
        0,
    ) {
        set_error(GL_INVALID_OPERATION);
        return;
    }

    // The host just wrote the backing store — invalidate guest cache lines
    // before reading it.
    let backing: &[u8] = if c.bound_fbo_read != 0 {
        let att = c.fbos[c.bound_fbo_read as usize - 1].color[0];
        if att.tex_id != 0 {
            c.textures[att.tex_id as usize - 1].backing_buf.as_deref()
        } else {
            c.rbos[att.rbo_id as usize - 1].backing_buf.as_deref()
        }
    } else {
        c.default_color_buf.as_deref()
    }
    .unwrap_or(&[]);
    if backing.len() < (src_w * src_h * 4) as usize {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    crate::arch::aarch64::invalidate_data_cache_range(
        backing.as_ptr() as usize,
        backing.as_ptr() as usize + backing.len(),
    );

    // Copy the requested rectangle out (shared with the software backend).
    copy_readback(backing, src_w, src_h, bgrx, x, y, w, h, pack_align, buf);
}

pub fn gl_get_string(name: u32) -> &'static str {
    // Safety: CTX is the single GL context owned by the single-threaded GLES FFI path (see the static's Safety note).
    let sw = unsafe { CTX.as_ref() }.is_some_and(|c| c.backend == GlBackend::Software);
    match name {
        GL_VENDOR                   => "NexusAI OS",
        GL_RENDERER                 => if sw { "NexusAI SoftGL" } else { "VirGL / Mali-G610" },
        GL_VERSION                  => if sw { "OpenGL ES 2.0 NexusAI SoftGL 1.0" } else { "OpenGL ES 3.2 NexusAI 1.0" },
        GL_SHADING_LANGUAGE_VERSION => "OpenGL ES GLSL ES 3.20",
        GL_EXTENSIONS               => "GL_OES_vertex_array_object GL_OES_depth_texture GL_OES_element_index_uint GL_OES_texture_float GL_OES_texture_half_float GL_EXT_draw_instanced",
        _ => "",
    }
}

pub fn gl_get_integerv(pname: u32) -> i32 {
    match pname {
        GL_MAX_TEXTURE_IMAGE_UNITS | GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS => MAX_TEX_UNITS as i32,
        GL_MAX_VERTEX_ATTRIBS => MAX_ATTRIBS as i32,
        GL_MAX_VERTEX_TEXTURE_IMAGE_UNITS => 4,
        GL_MAX_TEXTURE_SIZE | GL_MAX_CUBE_MAP_TEXTURE_SIZE | GL_MAX_RENDERBUFFER_SIZE => 4096,
        GL_MAX_DRAW_BUFFERS | GL_MAX_COLOR_ATTACHMENTS => MAX_MRT as i32,
        GL_MAX_COMPUTE_WORK_GROUP_COUNT => 65535,
        GL_MAX_SHADER_STORAGE_BUFFER_BINDINGS => MAX_SSBO_BINDINGS as i32,
        GL_VERTEX_ARRAY_BINDING => ctx().bound_vao as i32,
        _ => 0,
    }
}

pub fn gl_get_floatv(pname: u32) -> f32 {
    match pname {
        0x0B73 /* GL_DEPTH_CLEAR_VALUE */ => ctx().clear_depth,
        _ => 0.0,
    }
}

pub fn gl_get_screen_width() -> u32 {
    ctx().screen_w
}
pub fn gl_get_screen_height() -> u32 {
    ctx().screen_h
}

// ═══════════════════════════════════════════════════════════════════════════
//  ES 3.1/3.2: Compute shader dispatch
//
//  Note: the SET_SHADER_BUFFERS / LAUNCH_GRID / MEMORY_BARRIER opcodes follow
//  this tree's VirGL command dialect (see the `virgl_cmd` table header).
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_dispatch_compute(num_groups_x: u32, num_groups_y: u32, num_groups_z: u32) {
    let c = ctx();
    if c.backend == GlBackend::Software {
        // No compute execution in the software backend (TGSI compute has no
        // shared-memory/thread-group model in the scalar interpreter).
        set_error(GL_INVALID_OPERATION);
        return;
    }
    if c.current_program == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let pidx = c.current_program as usize - 1;
    if pidx >= c.programs.len() || !c.programs[pidx].linked || c.programs[pidx].virgl_cs_handle == 0
    {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    if num_groups_x == 0 || num_groups_y == 0 || num_groups_z == 0 {
        return; // zero-sized dispatch is a no-op per spec
    }
    let cs_h = c.programs[pidx].virgl_cs_handle;

    // Bind the compute shader.
    c.cmd
        .cmd(virgl_cmd::BIND_OBJECT, u32::from(virgl_obj::CS), 1);
    c.cmd.push(cs_h);

    // Plumb indexed shader-storage-buffer bindings:
    //   word 0: binding count, then per binding { index, res_id, offset, size }.
    let mut n = 0u32;
    for &b in &c.ssbo_bindings {
        if b != 0 {
            n += 1;
        }
    }
    if n > 0 {
        c.cmd.cmd(virgl_cmd::SET_SHADER_BUFFERS, 0, 1 + n * 4);
        c.cmd.push(n);
        for (i, &b) in c.ssbo_bindings.iter().enumerate() {
            if b == 0 {
                continue;
            }
            let bidx = b as usize - 1;
            let (res_id, size) = if bidx < c.buffers.len() && c.buffers[bidx].alive {
                (c.buffers[bidx].res_id, c.buffers[bidx].size as u32)
            } else {
                (0, 0)
            };
            c.cmd.push(i as u32);
            c.cmd.push(res_id);
            c.cmd.push(0); // offset
            c.cmd.push(size);
        }
    }

    // Launch: grid dims, then block dims.  The block (local work-group) size
    // is fixed at 1x1x1 — the on-device GLSL front-end does not parse
    // `layout(local_size_*)` yet, so work distribution is grid-only.
    c.cmd.cmd(virgl_cmd::LAUNCH_GRID, 0, 6);
    c.cmd.push(num_groups_x);
    c.cmd.push(num_groups_y);
    c.cmd.push(num_groups_z);
    c.cmd.push(1);
    c.cmd.push(1);
    c.cmd.push(1);
    submit_cmd(c);
}

pub fn gl_memory_barrier(barriers: u32) {
    let c = ctx();
    c.cmd.cmd(virgl_cmd::MEMORY_BARRIER, 0, 1);
    c.cmd.push(barriers);
    submit_cmd(c);
}

// ═══════════════════════════════════════════════════════════════════════════
//  ES 3.0: Texture storage
// ═══════════════════════════════════════════════════════════════════════════

pub fn gl_tex_storage_2d(target: u32, levels: i32, internal_format: u32, width: i32, height: i32) {
    // Allocate immutable texture with given levels.
    gl_tex_image_2d(
        target,
        0,
        internal_format,
        width,
        height,
        0,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        None,
    );
    let c = ctx();
    let tid = c.bound_textures[c.active_texture_unit as usize];
    if tid != 0 {
        c.textures[tid as usize - 1].levels = levels as u32;
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Software backend (`glsw`) integration
//
//  On targets without VirGL the same GlContext state is consumed directly by
//  the CPU rasterizer.  Buffer/texture backing stores are kept guest-side
//  regardless of backend, so the software path never needs a host round-trip.
// ═══════════════════════════════════════════════════════════════════════════

fn sw_depth_func(f: u32) -> glsw::DepthFunc {
    match f {
        GL_NEVER => glsw::DepthFunc::Never,
        GL_LESS => glsw::DepthFunc::Less,
        GL_EQUAL => glsw::DepthFunc::Equal,
        GL_LEQUAL => glsw::DepthFunc::Lequal,
        GL_GREATER => glsw::DepthFunc::Greater,
        GL_NOTEQUAL => glsw::DepthFunc::NotEqual,
        GL_GEQUAL => glsw::DepthFunc::Gequal,
        _ => glsw::DepthFunc::Always,
    }
}

fn sw_blend_factor(f: u32) -> glsw::BlendFactor {
    match f {
        GL_ZERO => glsw::BlendFactor::Zero,
        GL_SRC_COLOR => glsw::BlendFactor::SrcColor,
        GL_ONE_MINUS_SRC_COLOR => glsw::BlendFactor::OneMinusSrcColor,
        GL_SRC_ALPHA => glsw::BlendFactor::SrcAlpha,
        GL_ONE_MINUS_SRC_ALPHA => glsw::BlendFactor::OneMinusSrcAlpha,
        GL_DST_ALPHA => glsw::BlendFactor::DstAlpha,
        GL_ONE_MINUS_DST_ALPHA => glsw::BlendFactor::OneMinusDstAlpha,
        GL_DST_COLOR => glsw::BlendFactor::DstColor,
        GL_ONE_MINUS_DST_COLOR => glsw::BlendFactor::OneMinusDstColor,
        GL_SRC_ALPHA_SATURATE => glsw::BlendFactor::SrcAlphaSaturate,
        GL_CONSTANT_COLOR => glsw::BlendFactor::ConstantColor,
        GL_ONE_MINUS_CONSTANT_COLOR => glsw::BlendFactor::OneMinusConstantColor,
        GL_CONSTANT_ALPHA => glsw::BlendFactor::ConstantAlpha,
        GL_ONE_MINUS_CONSTANT_ALPHA => glsw::BlendFactor::OneMinusConstantAlpha,
        _ => glsw::BlendFactor::One,
    }
}

fn sw_blend_eq(e: u32) -> glsw::BlendEq {
    match e {
        GL_FUNC_SUBTRACT => glsw::BlendEq::Subtract,
        GL_FUNC_REVERSE_SUBTRACT => glsw::BlendEq::ReverseSubtract,
        GL_MIN => glsw::BlendEq::Min,
        GL_MAX => glsw::BlendEq::Max,
        _ => glsw::BlendEq::Add,
    }
}

fn sw_prim_mode(m: u32) -> Option<glsw::PrimMode> {
    match m {
        GL_TRIANGLES => Some(glsw::PrimMode::Triangles),
        GL_TRIANGLE_STRIP => Some(glsw::PrimMode::TriangleStrip),
        GL_TRIANGLE_FAN => Some(glsw::PrimMode::TriangleFan),
        // Points/lines are not rasterized by the software backend.
        _ => None,
    }
}

/// Who owns the buffers the software rasterizer is currently drawing into.
enum SwTargetOwner {
    Default,
    /// Index into `ctx.textures`.
    Texture(usize),
}

/// Color-buffer storage handed to the software rasterizer.
enum SwColorStorage {
    /// Heap buffer temporarily moved out of the context (borrow-split).
    Owned(Vec<u8>),
    /// Mali BO owned by `glaccel` (never freed, never moved) — referenced
    /// raw because the owner is a driver-level static, not the GL context.
    /// BGRX memory order (see `glsw::Target::bgrx`).
    Raw(*mut u8, usize),
}

/// A taken-out draw target, ready to wrap in a `glsw::Target`.
struct SwTakenTarget {
    color: SwColorStorage,
    depth: Vec<f32>,
    w: usize,
    h: usize,
    bgrx: bool,
    owner: SwTargetOwner,
}

impl SwTakenTarget {
    fn target(&mut self) -> glsw::Target<'_> {
        let color: &mut [u8] = match &mut self.color {
            SwColorStorage::Owned(v) => v.as_mut_slice(),
            // Safety: the glaccel BO outlives the GL context; only the GL
            // context renders into it, on the main CPU, single-threaded.
            SwColorStorage::Raw(p, l) => unsafe { core::slice::from_raw_parts_mut(*p, *l) },
        };
        glsw::Target {
            color,
            depth: &mut self.depth,
            width: self.w,
            height: self.h,
            bgrx: self.bgrx,
        }
    }
}

/// Move the active draw target's backing out of the context so the rasterizer
/// can write it while the rest of the context is borrowed immutably
/// (attributes, textures, uniforms).  `None` = no usable color attachment.
fn sw_take_target(c: &mut GlContext) -> Option<SwTakenTarget> {
    if c.bound_fbo_draw == 0 {
        let depth = core::mem::take(&mut c.sw_depth);
        let color = if c.sw_accel && !c.sw_accel_ptr.is_null() {
            SwColorStorage::Raw(c.sw_accel_ptr, c.sw_accel_len)
        } else {
            let v = core::mem::take(&mut c.sw_color);
            if v.is_empty() {
                return None;
            }
            SwColorStorage::Owned(v)
        };
        return Some(SwTakenTarget {
            color,
            depth,
            w: c.screen_w as usize,
            h: c.screen_h as usize,
            bgrx: c.sw_accel,
            owner: SwTargetOwner::Default,
        });
    }
    let fidx = c.bound_fbo_draw as usize - 1;
    if fidx >= c.fbos.len() {
        return None;
    }
    let att = c.fbos[fidx].color[0];
    if att.tex_id == 0 {
        return None;
    }
    let tidx = att.tex_id as usize - 1;
    if tidx >= c.textures.len() {
        return None;
    }
    let (tw, th) = (
        c.textures[tidx].width as usize,
        c.textures[tidx].height as usize,
    );
    let color = c.textures[tidx].backing_buf.take()?;
    // Depth for render-to-texture comes from a shared scratch buffer (RBO
    // depth attachments are not yet wired into the software path).
    if c.sw_fbo_depth.len() != tw * th {
        c.sw_fbo_depth = vec![1.0f32; tw * th];
    }
    let depth = core::mem::take(&mut c.sw_fbo_depth);
    Some(SwTakenTarget {
        color: SwColorStorage::Owned(color),
        depth,
        w: tw,
        h: th,
        bgrx: false, // FBO texture targets stay RGBA
        owner: SwTargetOwner::Texture(tidx),
    })
}

fn sw_restore_target(c: &mut GlContext, taken: SwTakenTarget) {
    match taken.owner {
        SwTargetOwner::Default => {
            if let SwColorStorage::Owned(v) = taken.color {
                c.sw_color = v;
            }
            c.sw_depth = taken.depth;
        }
        SwTargetOwner::Texture(tidx) => {
            if let SwColorStorage::Owned(v) = taken.color {
                c.textures[tidx].backing_buf = Some(v);
            }
            c.sw_fbo_depth = taken.depth;
        }
    }
}

fn sw_texture_ref(t: &TexObject) -> Option<glsw::TextureRef<'_>> {
    let pixels = t.backing_buf.as_deref()?;
    if t.width == 0 || t.height == 0 || !t.alive {
        return None;
    }
    Some(glsw::TextureRef {
        pixels,
        width: t.width,
        height: t.height,
        bpp: pipe_format_bytes_per_pixel(t.pipe_fmt),
        mipmapped: t.levels > 1,
        mag_linear: t.mag_filter == GL_LINEAR,
        wrap_clamp: t.wrap_s == GL_CLAMP_TO_EDGE,
    })
}

/// Software-backend draw: fetch → VS → rasterize → FS → blend, all on CPU.
/// `idx_bytes` is `Some(index element size)` for glDrawElements-style draws.
fn sw_draw(c: &mut GlContext, mode: u32, first: usize, count: usize, idx_bytes: Option<usize>) {
    let Some(prim) = sw_prim_mode(mode) else {
        set_error(GL_INVALID_OPERATION);
        return;
    };
    if c.current_program == 0 || count == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let pidx = c.current_program as usize - 1;
    if pidx >= c.programs.len() || !c.programs[pidx].linked {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let (vs_id, fs_id) = (c.programs[pidx].vs_id, c.programs[pidx].fs_id);
    if vs_id == 0 || fs_id == 0 {
        set_error(GL_INVALID_OPERATION);
        return;
    }
    let Ok(vs) = glsw::parse_shader(&c.shaders[vs_id as usize - 1].tgsi_tokens) else {
        set_error(GL_INVALID_OPERATION);
        return;
    };
    let Ok(fs) = glsw::parse_shader(&c.shaders[fs_id as usize - 1].tgsi_tokens) else {
        set_error(GL_INVALID_OPERATION);
        return;
    };

    let Some(mut taken) = sw_take_target(c) else {
        set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
        return;
    };

    {
        let ci: &GlContext = c;
        let vao = &ci.vaos[ci.bound_vao as usize];
        let mut slots = [glsw::AttribSlot::EMPTY; MAX_ATTRIBS];
        for (i, slot) in slots.iter_mut().enumerate() {
            let a = &vao.attribs[i];
            let data = if a.buffer_id != 0 {
                ci.buffers
                    .get(a.buffer_id as usize - 1)
                    .and_then(|b| b.backing_buf.as_deref())
                    .unwrap_or(&[])
            } else {
                &[]
            };
            *slot = glsw::AttribSlot {
                enabled: a.enabled,
                size: a.size as usize,
                atype: match (a.atype, a.normalized) {
                    (GL_UNSIGNED_BYTE, true) => glsw::AttribType::UbyteNorm,
                    _ => glsw::AttribType::Float,
                },
                stride: a.stride as usize,
                offset: a.offset,
                data,
                const_val: ci.const_attrib[i],
            };
        }

        let mut tex_refs: Vec<Option<glsw::TextureRef<'_>>> = Vec::with_capacity(MAX_TEX_UNITS);
        for unit in 0..MAX_TEX_UNITS {
            let tid = ci.bound_textures[unit];
            tex_refs.push(if tid != 0 && (tid as usize) <= ci.textures.len() {
                sw_texture_ref(&ci.textures[tid as usize - 1])
            } else {
                None
            });
        }

        let indices = idx_bytes.map(|sz| {
            let ibo = vao.ibo;
            let data = if ibo != 0 {
                ci.buffers
                    .get(ibo as usize - 1)
                    .and_then(|b| b.backing_buf.as_deref())
                    .unwrap_or(&[])
            } else {
                &[]
            };
            (data, sz)
        });

        let pstate = glsw::PipelineState {
            mode: prim,
            viewport: ci.viewport,
            scissor: if ci.scissor_test {
                Some(ci.scissor)
            } else {
                None
            },
            depth_test: ci.depth_test,
            depth_func: sw_depth_func(ci.depth_func),
            depth_mask: ci.depth_mask,
            depth_range: (ci.depth_range_near, ci.depth_range_far),
            blend: if ci.blend_enabled {
                Some(glsw::BlendState {
                    src_rgb: sw_blend_factor(ci.blend_src_rgb),
                    dst_rgb: sw_blend_factor(ci.blend_dst_rgb),
                    src_alpha: sw_blend_factor(ci.blend_src_alpha),
                    dst_alpha: sw_blend_factor(ci.blend_dst_alpha),
                    eq_rgb: sw_blend_eq(ci.blend_eq_rgb),
                    eq_alpha: sw_blend_eq(ci.blend_eq_alpha),
                    constant: ci.blend_color,
                })
            } else {
                None
            },
            color_mask: ci.color_mask,
            cull: if ci.cull_face {
                match ci.cull_mode {
                    GL_FRONT => glsw::CullMode::Front,
                    GL_FRONT_AND_BACK => glsw::CullMode::FrontAndBack,
                    _ => glsw::CullMode::Back,
                }
            } else {
                glsw::CullMode::Off
            },
            front_ccw: ci.front_face == GL_CCW,
            textures: &tex_refs,
            uniforms: &ci.programs[pidx].uniform_data,
        };

        let mut target = taken.target();
        glsw::draw(
            &mut target,
            &vs,
            Some(&fs),
            &slots,
            indices,
            first,
            count,
            &pstate,
        );
    }

    sw_restore_target(c, taken);
}

/// Software-backend clear of the active draw target.
fn sw_clear(c: &mut GlContext, mask: u32) {
    // GPU fast path for the color fill (full buffer, no scissor, full color
    // mask, default framebuffer).  Depth/stencil still clear on the CPU.
    let mut mask = mask;
    if c.sw_accel
        && mask & GL_COLOR_BUFFER_BIT != 0
        && !c.scissor_test
        && c.color_mask == [true; 4]
        && c.bound_fbo_draw == 0
    {
        let cc = c.clear_color;
        let (r, g, b) = (
            (cc[0].clamp(0.0, 1.0) * 255.0) as u32,
            (cc[1].clamp(0.0, 1.0) * 255.0) as u32,
            (cc[2].clamp(0.0, 1.0) * 255.0) as u32,
        );
        // The glaccel buffer is BGRX in memory: LE word = X<<24|R<<16|G<<8|B.
        let word = 0xFF00_0000 | (r << 16) | (g << 8) | b;
        if crate::kernel::glaccel::clear(word) {
            mask &= !GL_COLOR_BUFFER_BIT;
        }
    }
    if mask & (GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT | GL_STENCIL_BUFFER_BIT) == 0 {
        return;
    }
    let Some(mut taken) = sw_take_target(c) else {
        set_error(GL_INVALID_FRAMEBUFFER_OPERATION);
        return;
    };
    let (cc, cd, cm) = (c.clear_color, c.clear_depth, c.color_mask);
    let sc = if c.scissor_test {
        Some(c.scissor)
    } else {
        None
    };
    {
        let mut t = taken.target();
        glsw::clear(
            &mut t,
            if mask & GL_COLOR_BUFFER_BIT != 0 {
                Some((cc, cm))
            } else {
                None
            },
            if mask & GL_DEPTH_BUFFER_BIT != 0 {
                Some(cd)
            } else {
                None
            },
            sc,
        );
    }
    sw_restore_target(c, taken);
}

/// Software-backend present.  With Mali compute acceleration the persistent
/// blit context copies the (BGRX) color BO straight into the scanout FB;
/// otherwise RGBA8 → RGB888 conversion + `vga::draw_rgb_buffer` (the same
/// mechanism the render3d software demo and the window manager use).
fn sw_present(c: &mut GlContext) {
    // The Mali present writes the MAIN monitor's scanout; a frame for the
    // extended screen (display 1, 2026-12-18) takes the vga path below.
    if c.sw_accel && vga::active_display() == 0 && crate::kernel::glaccel::present() {
        return;
    }
    let (w, h) = (c.screen_w as usize, c.screen_h as usize);
    // Source: the accel BO (BGRX) or the heap RGBA8 buffer.
    let (src, bgrx): (&[u8], bool) = if c.sw_accel && !c.sw_accel_ptr.is_null() {
        let (ptr, len) = (c.sw_accel_ptr, c.sw_accel_len);
        // Safety: see SwColorStorage::Raw — the BO outlives the GL context.
        (unsafe { core::slice::from_raw_parts(ptr, len) }, true)
    } else {
        (c.sw_color.as_slice(), false)
    };
    if src.len() != w * h * 4 || c.sw_present.len() != w * h * 3 {
        return;
    }
    for i in 0..w * h {
        let (r, g, b) = if bgrx {
            (src[i * 4 + 2], src[i * 4 + 1], src[i * 4])
        } else {
            (src[i * 4], src[i * 4 + 1], src[i * 4 + 2])
        };
        c.sw_present[i * 3] = r;
        c.sw_present[i * 3 + 1] = g;
        c.sw_present[i * 3 + 2] = b;
    }
    vga::begin_frame();
    vga::draw_rgb_buffer(0, 0, w, h, &c.sw_present);
    vga::end_frame();
}

/// Shared glReadPixels copy-out: GL bottom-up rows, BGRX→RGBA swap for the
/// `VirGL` default framebuffer, `GL_PACK_ALIGNMENT` row padding, edge clamping.
#[allow(clippy::too_many_arguments)]
fn copy_readback(
    backing: &[u8],
    src_w: u32,
    src_h: u32,
    bgrx: bool,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pack_align: u32,
    buf: &mut [u8],
) {
    let sstride = (src_w * 4) as usize;
    let dst_stride = align_up(w * 4, pack_align) as usize;
    let x0 = x.max(0) as u32;
    let y0 = y.max(0) as u32;
    for row in 0..h {
        let gy = (y0 + row).min(src_h - 1);
        let sy = (src_h - 1 - gy) as usize;
        let srow = &backing[sy * sstride..sy * sstride + sstride];
        let drow = row as usize * dst_stride;
        for px in 0..w as usize {
            let sx = ((x0 + px as u32).min(src_w - 1)) as usize;
            let p = &srow[sx * 4..sx * 4 + 4];
            let (r, g, b, a) = if bgrx {
                (p[2], p[1], p[0], 255)
            } else {
                (p[0], p[1], p[2], p[3])
            };
            let d = drow + px * 4;
            buf[d] = r;
            buf[d + 1] = g;
            buf[d + 2] = b;
            buf[d + 3] = a;
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Self-contained GLES demo (`vga gl-demo`)
//
//  Exercises the full pipeline end to end: GLSL compile → link → 3D indexed
//  draw with depth → 2D blended textured-quad overlay (with mipmapped
//  texture) → glReadPixels readback of the centre pixel.
// ═══════════════════════════════════════════════════════════════════════════

/// Outcome of [`gl_demo`]: frames rendered, the centre pixel read back via
/// `gl_read_pixels` (packed 0xRRGGBBAA), and the final `gl_get_error`.
pub struct GlDemoResult {
    pub frames: u32,
    pub center_pixel: u32,
    pub gl_error: u32,
    /// True when the software backend presented via the Mali compute path.
    pub accel_mali: bool,
}

const DEMO_VS: &str = "attribute vec3 a_pos;\n\
attribute vec3 a_color;\n\
uniform mat4 u_mvp;\n\
varying vec3 v_color;\n\
void main() {\n\
    v_color = a_color;\n\
    gl_Position = u_mvp * vec4(a_pos, 1.0);\n\
}\n";

const DEMO_FS: &str = "varying vec3 v_color;\n\
void main() {\n\
    gl_FragColor = vec4(v_color, 1.0);\n\
}\n";

const QUAD_VS: &str = "attribute vec2 a_pos;\n\
attribute vec2 a_uv;\n\
varying vec2 v_uv;\n\
void main() {\n\
    v_uv = a_uv;\n\
    gl_Position = vec4(a_pos, 0.0, 1.0);\n\
}\n";

const QUAD_FS: &str = "uniform sampler2D u_tex;\n\
varying vec2 v_uv;\n\
void main() {\n\
    vec4 t = texture2D(u_tex, v_uv);\n\
    gl_FragColor = vec4(t.rgb, 0.75);\n\
}\n";

/// Column-major 4x4 multiply: out = a * b.
fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut acc = 0.0f32;
            for k in 0..4 {
                acc += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = acc;
        }
    }
    out
}

fn demo_perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> [f32; 16] {
    let f = 1.0 / libm::tanf(fov_y / 2.0);
    let mut m = [0.0f32; 16];
    m[0] = f / aspect;
    m[5] = f;
    m[10] = (far + near) / (near - far);
    m[11] = -1.0;
    m[14] = 2.0 * far * near / (near - far);
    m
}

fn demo_rotation(a_y: f32, a_x: f32) -> [f32; 16] {
    let (sy, cy) = (libm::sinf(a_y), libm::cosf(a_y));
    let (sx, cx) = (libm::sinf(a_x), libm::cosf(a_x));
    // Ry * Rx, column-major, homogeneous.
    [
        cy,
        sx * sy,
        -cx * sy,
        0.0,
        0.0,
        cx,
        sx,
        0.0,
        sy,
        -sx * cy,
        cx * cy,
        0.0,
        0.0,
        0.0,
        -2.5, // translate away from the camera
        1.0,
    ]
}

/// Compile + link a program; returns 0 (and sets the GL error) on failure.
fn demo_build_program(vs_src: &str, fs_src: &str) -> u32 {
    let vs = gl_create_shader(GL_VERTEX_SHADER);
    gl_shader_source(vs, vs_src);
    gl_compile_shader(vs);
    if gl_get_shaderiv(vs, GL_COMPILE_STATUS) == GL_FALSE as i32 {
        set_error(GL_INVALID_OPERATION);
        return 0;
    }
    let fs = gl_create_shader(GL_FRAGMENT_SHADER);
    gl_shader_source(fs, fs_src);
    gl_compile_shader(fs);
    if gl_get_shaderiv(fs, GL_COMPILE_STATUS) == GL_FALSE as i32 {
        set_error(GL_INVALID_OPERATION);
        return 0;
    }
    let prog = gl_create_program();
    gl_attach_shader(prog, vs);
    gl_attach_shader(prog, fs);
    gl_link_program(prog);
    if gl_get_programiv(prog, GL_LINK_STATUS) == GL_FALSE as i32 {
        set_error(GL_INVALID_OPERATION);
        return 0;
    }
    prog
}

/// Run the demo for `frames` frames.  Returns `Err(code)` with the
/// (negative) `gl_init` status when `VirGL` is unavailable.
pub fn gl_demo(frames: u32) -> Result<GlDemoResult, i32> {
    let rc = gl_init();
    if rc != 0 {
        return Err(rc);
    }

    // ── Programs ──
    let cube_prog = demo_build_program(DEMO_VS, DEMO_FS);
    let quad_prog = demo_build_program(QUAD_VS, QUAD_FS);
    if cube_prog == 0 || quad_prog == 0 {
        return Ok(GlDemoResult {
            frames: 0,
            center_pixel: 0,
            gl_error: gl_get_error(),
            accel_mali: ctx().sw_accel,
        });
    }

    // ── Cube geometry: interleaved pos(3) + color(3), 8 verts, 36 indices ──
    #[rustfmt::skip]
    let cube_verts: [f32; 48] = [
        -0.5, -0.5,  0.5,   1.0, 0.0, 0.0,
         0.5, -0.5,  0.5,   0.0, 1.0, 0.0,
         0.5,  0.5,  0.5,   0.0, 0.0, 1.0,
        -0.5,  0.5,  0.5,   1.0, 1.0, 0.0,
        -0.5, -0.5, -0.5,   1.0, 0.0, 1.0,
         0.5, -0.5, -0.5,   0.0, 1.0, 1.0,
         0.5,  0.5, -0.5,   1.0, 1.0, 1.0,
        -0.5,  0.5, -0.5,   0.2, 0.2, 0.2,
    ];
    #[rustfmt::skip]
    let cube_idx: [u16; 36] = [
        0, 1, 2, 0, 2, 3, // front
        5, 4, 7, 5, 7, 6, // back
        4, 0, 3, 4, 3, 7, // left
        1, 5, 6, 1, 6, 2, // right
        3, 2, 6, 3, 6, 7, // top
        4, 5, 1, 4, 1, 0, // bottom
    ];
    let vbo_bytes: &[u8] =
        // Safety: cube_verts is the live 48-f32 stack array above; the u8 view covers exactly its bytes.
        unsafe { core::slice::from_raw_parts(cube_verts.as_ptr().cast::<u8>(), 48 * 4) };
    let ibo_bytes: &[u8] =
        // Safety: cube_idx is the live 36-u16 stack array above; the u8 view covers exactly its bytes.
        unsafe { core::slice::from_raw_parts(cube_idx.as_ptr().cast::<u8>(), 36 * 2) };

    let mut ids = [0u32; 2];
    gl_gen_buffers(2, &mut ids);
    let (cube_vbo, cube_ibo) = (ids[0], ids[1]);
    gl_bind_buffer(GL_ARRAY_BUFFER, cube_vbo);
    gl_buffer_data(
        GL_ARRAY_BUFFER,
        vbo_bytes.len(),
        Some(vbo_bytes),
        GL_STATIC_DRAW,
    );
    gl_bind_buffer(GL_ELEMENT_ARRAY_BUFFER, cube_ibo);
    gl_buffer_data(
        GL_ELEMENT_ARRAY_BUFFER,
        ibo_bytes.len(),
        Some(ibo_bytes),
        GL_STATIC_DRAW,
    );

    // ── 2D overlay quad (triangle strip, NDC positions) + checker texture ──
    #[rustfmt::skip]
    let quad_verts: [f32; 16] = [
        -1.0, -1.0,  0.0, 0.0,
        -0.2, -1.0,  1.0, 0.0,
        -1.0, -0.2,  0.0, 1.0,
        -0.2, -0.2,  1.0, 1.0,
    ];
    let quad_bytes: &[u8] =
        // Safety: quad_verts is the live 16-f32 stack array above; the u8 view covers exactly its bytes.
        unsafe { core::slice::from_raw_parts(quad_verts.as_ptr().cast::<u8>(), 16 * 4) };
    let mut qid = [0u32; 1];
    gl_gen_buffers(1, &mut qid);
    let quad_vbo = qid[0];

    let mut tex_id = [0u32; 1];
    gl_gen_textures(1, &mut tex_id);
    gl_bind_texture(GL_TEXTURE_2D, tex_id[0]);
    let mut checker = [0u8; 8 * 8 * 4];
    for py in 0..8usize {
        for px in 0..8usize {
            let on = (px / 2 + py / 2) % 2 == 0;
            let o = (py * 8 + px) * 4;
            checker[o] = if on { 255 } else { 32 };
            checker[o + 1] = if on { 255 } else { 32 };
            checker[o + 2] = if on { 255 } else { 96 };
            checker[o + 3] = 255;
        }
    }
    gl_pixel_storei(GL_UNPACK_ALIGNMENT, 4);
    gl_tex_image_2d(
        GL_TEXTURE_2D,
        0,
        GL_RGBA8,
        8,
        8,
        0,
        GL_RGBA,
        GL_UNSIGNED_BYTE,
        Some(&checker),
    );
    // Exercise the CPU mip-chain path (uploads levels 1..3 to the host).
    gl_generate_mipmap(GL_TEXTURE_2D);
    gl_tex_parameteri(
        GL_TEXTURE_2D,
        GL_TEXTURE_MIN_FILTER,
        GL_NEAREST_MIPMAP_NEAREST,
    );

    let proj = demo_perspective(
        1.1,
        gl_get_screen_width() as f32 / gl_get_screen_height() as f32,
        0.1,
        10.0,
    );
    let mvp_loc = gl_get_uniform_location(cube_prog, "u_mvp");
    let tex_loc = gl_get_uniform_location(quad_prog, "u_tex");

    gl_enable(GL_DEPTH_TEST);

    let mut drawn = 0u32;
    for f in 0..frames {
        let angle = f as f32 * 0.05;

        gl_clear_color(0.05, 0.05, 0.10, 1.0);
        gl_clear(GL_COLOR_BUFFER_BIT | GL_DEPTH_BUFFER_BIT);

        // ── 3D pass: rotating cube ──
        gl_use_program(cube_prog);
        let mvp = mat4_mul(&proj, &demo_rotation(angle, angle * 0.7));
        gl_uniform_matrix4fv(mvp_loc, 1, false, &mvp);
        gl_bind_buffer(GL_ARRAY_BUFFER, cube_vbo);
        gl_bind_buffer(GL_ELEMENT_ARRAY_BUFFER, cube_ibo);
        gl_enable_vertex_attrib_array(0);
        gl_vertex_attrib_pointer(0, 3, GL_FLOAT, false, 24, 0);
        gl_enable_vertex_attrib_array(1);
        gl_vertex_attrib_pointer(1, 3, GL_FLOAT, false, 24, 12);
        gl_draw_elements(GL_TRIANGLES, 36, GL_UNSIGNED_SHORT, 0);

        // ── 2D pass: blended textured quad over the lower-left corner ──
        gl_use_program(quad_prog);
        gl_disable(GL_DEPTH_TEST);
        gl_enable(GL_BLEND);
        gl_blend_func(GL_SRC_ALPHA, GL_ONE_MINUS_SRC_ALPHA);
        gl_active_texture(GL_TEXTURE0);
        gl_bind_texture(GL_TEXTURE_2D, tex_id[0]);
        gl_uniform1i(tex_loc, 0);
        gl_bind_buffer(GL_ARRAY_BUFFER, quad_vbo);
        gl_buffer_data(
            GL_ARRAY_BUFFER,
            quad_bytes.len(),
            Some(quad_bytes),
            GL_STATIC_DRAW,
        );
        gl_enable_vertex_attrib_array(0);
        gl_vertex_attrib_pointer(0, 2, GL_FLOAT, false, 16, 0);
        gl_enable_vertex_attrib_array(1);
        gl_vertex_attrib_pointer(1, 2, GL_FLOAT, false, 16, 8);
        gl_draw_arrays(GL_TRIANGLE_STRIP, 0, 4);
        gl_disable(GL_BLEND);
        gl_enable(GL_DEPTH_TEST);

        gl_swap_buffers();
        drawn += 1;
    }

    // ── Readback: centre pixel through the new glReadPixels path ──
    let cx = (gl_get_screen_width() / 2) as i32;
    let cy = (gl_get_screen_height() / 2) as i32;
    let mut px = [0u8; 4];
    gl_read_pixels(cx, cy, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, &mut px);
    let center = (u32::from(px[0]) << 24)
        | (u32::from(px[1]) << 16)
        | (u32::from(px[2]) << 8)
        | u32::from(px[3]);

    Ok(GlDemoResult {
        frames: drawn,
        center_pixel: center,
        gl_error: gl_get_error(),
        accel_mali: ctx().sw_accel,
    })
}

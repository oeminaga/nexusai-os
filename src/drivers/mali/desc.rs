//! v10 (Valhall CSF) descriptor packers (PURE). Source: Mesa genxml/v10.xml.
//! Offsets below are the M0 subset; confirm/extend against v10.xml during impl.

pub const SHADER_PROGRAM_SIZE: usize = 32;
pub const COMPUTE_DESC_SIZE: usize = 64;

#[derive(Copy, Clone, Debug)]
pub struct ShaderProgramDesc {
    pub code_gpu_va: u64,
    pub reg_count: u8,
}

#[derive(Copy, Clone, Debug)]
pub struct ComputeDesc {
    pub shader_program_gpu_va: u64,
    pub workgroup_size: [u16; 3],
    pub workgroup_count: [u32; 3],
}

fn wr_u64(b: &mut [u8], off: usize, v: u64) {
    b[off..off + 8].copy_from_slice(&v.to_le_bytes());
}
fn rd_u64(b: &[u8], off: usize) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[off..off + 8]);
    u64::from_le_bytes(a)
}
fn wr_u32(b: &mut [u8], off: usize, v: u32) {
    b[off..off + 4].copy_from_slice(&v.to_le_bytes());
}
fn rd_u32(b: &[u8], off: usize) -> u32 {
    let mut a = [0u8; 4];
    a.copy_from_slice(&b[off..off + 4]);
    u32::from_le_bytes(a)
}

pub fn pack_shader_program(d: &ShaderProgramDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    wr_u64(out, 0, d.code_gpu_va); // CONFIRM offset/field vs v10.xml
    out[8] = d.reg_count;
}
pub fn unpack_shader_program(b: &[u8]) -> ShaderProgramDesc {
    ShaderProgramDesc {
        code_gpu_va: rd_u64(b, 0),
        reg_count: b[8],
    }
}

pub fn pack_compute(d: &ComputeDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    wr_u64(out, 0, d.shader_program_gpu_va); // CONFIRM vs v10.xml
    out[8..10].copy_from_slice(&d.workgroup_size[0].to_le_bytes());
    out[10..12].copy_from_slice(&d.workgroup_size[1].to_le_bytes());
    out[12..14].copy_from_slice(&d.workgroup_size[2].to_le_bytes());
    wr_u32(out, 16, d.workgroup_count[0]);
    wr_u32(out, 20, d.workgroup_count[1]);
    wr_u32(out, 24, d.workgroup_count[2]);
}
pub fn unpack_compute(b: &[u8]) -> ComputeDesc {
    ComputeDesc {
        shader_program_gpu_va: rd_u64(b, 0),
        workgroup_size: [
            u16::from_le_bytes([b[8], b[9]]),
            u16::from_le_bytes([b[10], b[11]]),
            u16::from_le_bytes([b[12], b[13]]),
        ],
        workgroup_count: [rd_u32(b, 16), rd_u32(b, 20), rd_u32(b, 24)],
    }
}

pub const GRAPHICS_SHADER_PROGRAM_SIZE: usize = 32;
pub const SHADER_ENV_SIZE: usize = 64;
/// v10 `Draw No CS` unpacked memory layout is 128 bytes:
/// flags @byte0, sample/RT mask @bytes4-7, blend @bytes48-55,
/// Shader Environment @bytes64-127.
pub const DRAW_DESC_SIZE: usize = 128;
/// v10 `Blend` descriptor is 16 bytes (size="4" words).
pub const BLEND_DESC_SIZE: usize = 16;

#[derive(Copy, Clone, Debug)]
pub struct GraphicsShaderProgramDesc {
    pub binary_gpu_va: u64,
    pub register_allocation: u8,
}

#[derive(Copy, Clone, Debug)]
pub struct ShaderEnvDesc {
    pub resources_gpu_va: u64,
    pub shader_program_gpu_va: u64,
    pub thread_storage_gpu_va: u64,
    pub fau_gpu_va: u64,
}

#[derive(Copy, Clone, Debug)]
pub struct DrawDesc {
    pub clean_fragment_write: bool,
    pub sample_mask: u16,
    pub render_target_mask: u8,
    pub blend_gpu_va: u64,
    pub blend_count: u8,
    pub shader: ShaderEnvDesc,
}

#[derive(Copy, Clone, Debug)]
pub struct BlendDesc {
    pub enable: bool,
    pub mode: u8,
    pub color_mask: u8,
    pub num_components: u8,
    pub memory_format: u32,
    pub register_format: u8,
}

impl Default for BlendDesc {
    fn default() -> Self {
        Self {
            enable: true,
            mode: 2,            // Fixed-Function
            color_mask: 0xF,    // RGBA
            num_components: 3,  // minus(1): 4 components
            memory_format: 10,  // R8G8B8A8
            register_format: 1, // F32
        }
    }
}

pub fn pack_graphics_shader_program(d: &GraphicsShaderProgramDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    let descriptor_type_shader = 8u32;
    let stage_fragment = 2u32;
    let reg_alloc = ((d.register_allocation as u32) & 0x3) << 30;
    wr_u32(
        out,
        0,
        descriptor_type_shader | (stage_fragment << 4) | reg_alloc,
    );
    wr_u64(out, 8, d.binary_gpu_va);
}

pub fn pack_shader_env(d: &ShaderEnvDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    // v10 Shader Environment pointer layout (Mesa v10.xml, Valhall CSF):
    //   +0:  Resources pointer (64-bit)
    //   +8:  Shader Program pointer (64-bit)
    //   +16: Thread Local Storage pointer (64-bit)
    //   +24: FAU pointer (64-bit)
    wr_u64(out, 0, d.resources_gpu_va);
    wr_u64(out, 8, d.shader_program_gpu_va);
    wr_u64(out, 16, d.thread_storage_gpu_va);
    wr_u64(out, 24, d.fau_gpu_va);
}

pub fn pack_draw(d: &DrawDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    let flags0 = if d.clean_fragment_write { 1u32 << 9 } else { 0 };
    wr_u32(out, 0, flags0);
    // Sample mask @bytes4-5, render target mask @bytes6-7 (v10 Draw No CS).
    out[4..6].copy_from_slice(&d.sample_mask.to_le_bytes());
    out[6] = d.render_target_mask;
    // Blend count + pointer @bytes48-55.
    let blend = ((d.blend_gpu_va >> 4) << 4) | ((d.blend_count as u64) & 0xF);
    wr_u64(out, 48, blend);
    // Shader Environment @bytes64-127.
    pack_shader_env(&d.shader, &mut out[64..64 + SHADER_ENV_SIZE]);
}

/// Pack a v10 `Blend` descriptor for fixed-function replace blending.
/// Layout (words, little-endian):
///   word0: Enable(@9)=1
///   word1: RGB/Alpha blend equation = replace, ColorMask
///   word2: Mode(@0-1)=FixedFunction, NumComps(@3-4)=n-1, RT(@16-19)=0
///   word3: MemoryFormat(@0-21), Raw(@22)=0; bits24-26 reserved=0 (no Register Format in v10.xml)
pub fn pack_blend(d: &BlendDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    // Replace equation: A=Src(2), B=Src(2), C=Zero(1).
    let func = 2u32 | (2u32 << 4) | (1u32 << 8);
    let equation = func | (func << 12) | ((d.color_mask as u32) << 28);
    let word0 = if d.enable { 1u32 << 9 } else { 0 };
    let word2 =
        ((d.mode as u32) & 0x3) | (((d.num_components.saturating_sub(1) as u32) & 0x3) << 3);
    // v10.xml `Internal Conversion` struct: Memory Format (bits 0-21) + Raw (bit 22) only.
    // No Register Format field in v10 (existed in v6/v7 only); bits 24-26 must be 0.
    // BlendDesc.register_format is retained for API stability but NOT written to the descriptor.
    let word3 = d.memory_format & 0x3F_FFFF;
    wr_u32(out, 0, word0);
    wr_u32(out, 4, equation);
    wr_u32(out, 8, word2);
    wr_u32(out, 12, word3);
}

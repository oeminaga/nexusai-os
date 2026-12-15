//! Software rasterizer backend for the kernel GLES stack (`gles2.rs`).
//!
//! Used on targets without `VirGL` (real boards — RK3588 VOP2 scanout) where
//! the host-GPU path cannot exist.  The module is deliberately free of any
//! kernel/driver dependencies: everything operates on plain slices so the
//! whole pipeline is host-testable in `tests/kernel_unit_tests.rs`.
//!
//! Pipeline: TGSI vertex shader (interpreted) → perspective divide →
//! viewport transform → edge-function triangle rasterizer with z-buffer →
//! TGSI fragment shader (interpreted) → blend → RGBA8 target.
//!
//! Limitations (documented contract, by design):
//!   - `GL_POINTS` / `GL_LINES` are not rasterized (triangle primitives only).
//!   - No polygon clipping against the frustum: triangles with any w <= 0
//!     are dropped wholesale.
//!   - Texture sampling is scalar (no quads), so mipmapped min filters
//!     sample level 0 — derivatives (DDX/DDY) evaluate to 0.
//!   - No SIMD; the demo resolutions are the target, not 4K.

extern crate alloc;

use alloc::vec::Vec;

// ═══════════════════════════════════════════════════════════════════════════
//  TGSI binary interpreter
//
//  Consumes the exact token encoding emitted by `glsl.rs` (see its code
//  generator header comment): token type in bits 0..8, instruction opcode in
//  bits 8..16, token count in bits 16..31; register tokens are
//  `file | index << 4 | (mask|swizzle) << 16`.
// ═══════════════════════════════════════════════════════════════════════════

mod tgsi {
    pub const FILE_INPUT: u32 = 1;
    pub const FILE_OUTPUT: u32 = 2;
    pub const FILE_TEMPORARY: u32 = 3;
    pub const FILE_CONSTANT: u32 = 5;
    pub const FILE_SAMPLER: u32 = 6;
    pub const FILE_IMMEDIATE: u32 = 7;

    pub const OP_END: u32 = 0;
    pub const OP_MOV: u32 = 1;
    pub const OP_MUL: u32 = 3;
    pub const OP_ADD: u32 = 4;
    pub const OP_DP3: u32 = 5;
    pub const OP_DP4: u32 = 6;
    pub const OP_DST: u32 = 7;
    pub const OP_MIN: u32 = 8;
    pub const OP_MAX: u32 = 9;
    pub const OP_SLT: u32 = 10;
    pub const OP_SGE: u32 = 11;
    pub const OP_MAD: u32 = 12;
    pub const OP_RCP: u32 = 14;
    pub const OP_RSQ: u32 = 15;
    pub const OP_LRP: u32 = 18;
    pub const OP_SQRT: u32 = 19;
    pub const OP_FRC: u32 = 21;
    pub const OP_FLR: u32 = 26;
    pub const OP_ROUND: u32 = 27;
    pub const OP_EX2: u32 = 28;
    pub const OP_LG2: u32 = 29;
    pub const OP_POW: u32 = 30;
    pub const OP_ABS: u32 = 33;
    pub const OP_SIN: u32 = 35;
    pub const OP_COS: u32 = 36;
    pub const OP_DDX: u32 = 37;
    pub const OP_DDY: u32 = 38;
    pub const OP_KILL: u32 = 39;
    pub const OP_SEQ: u32 = 45;
    pub const OP_SNE: u32 = 48;
    pub const OP_TEX: u32 = 53;
    pub const OP_IF: u32 = 56;
    pub const OP_ELSE: u32 = 57;
    pub const OP_ENDIF: u32 = 58;
    pub const OP_BRK: u32 = 62;
    pub const OP_BGNLOOP: u32 = 63;
    pub const OP_ENDLOOP: u32 = 65;
    pub const OP_CONT: u32 = 96;

    pub const SEMANTIC_POSITION: u32 = 0;
    pub const SEMANTIC_COLOR: u32 = 1;

    pub const PROCESSOR_VERTEX: u32 = 0;
    pub const PROCESSOR_FRAGMENT: u32 = 1;
}

const MAX_TEMPS: usize = 64;
const MAX_REGS: usize = 32; // per file: inputs/outputs/immediates/samplers
const MAX_INSTS: usize = 4096;
/// Bail-out for runaway `while` loops in shader code (compiler-emitted
/// `for` loops are bounded by their condition, but a broken condition must
/// not hang the kernel's cooperative scheduler).
const MAX_LOOP_BACKJUMPS: usize = 100_000;

#[derive(Clone, Copy, Default)]
struct Reg {
    file: u32,
    idx: u32,
    /// Source: 2 bits per channel (x|y<<2|z<<4|w<<6).  Dest: writemask.
    mask_or_swizzle: u32,
}

#[derive(Clone, Copy)]
struct Inst {
    op: u32,
    dst: Option<Reg>,
    srcs: [Reg; 3],
    nsrcs: usize,
    /// Structured-flow link: IF→ELSE/ENDIF, ELSE→ENDIF, BGNLOOP→ENDLOOP,
    /// ENDLOOP→BGNLOOP, BRK/CONT→enclosing ENDLOOP.
    link: usize,
}

/// One parsed shader (vertex or fragment), ready to execute.
pub struct Shader {
    pub processor: u32,
    insts: Vec<Inst>,
    immediates: Vec<[f32; 4]>,
    pub num_inputs: usize,
    /// OUTPUT register index carrying the POSITION semantic (VS) or the
    /// COLOR semantic (FS); `None` if undeclared.
    pub special_output: Option<usize>,
    /// OUTPUT indices that are varyings (everything except the VS position
    /// output), in register order — the FS input i reads varying i.
    pub varying_outputs: Vec<usize>,
}

/// Parse TGSI tokens as emitted by `glsl.rs`.  Returns Err on malformed
/// token streams (bad type, truncated operands, register overflow).
pub fn parse_shader(tokens: &[u32]) -> Result<Shader, &'static str> {
    if tokens.is_empty() {
        return Err("empty shader");
    }
    let processor = tokens[0];
    let mut decls_done = false;
    let mut immediates: Vec<[f32; 4]> = Vec::new();
    let mut insts: Vec<Inst> = Vec::new();
    let mut num_inputs = 0usize;
    let mut special_output = None;
    let mut varying_outputs = Vec::new();

    let mut i = 1usize;
    while i < tokens.len() {
        let word = tokens[i];
        let ttype = word & 0xFF;
        let nrt = ((word >> 16) & 0xFFFF) as usize;
        if nrt == 0 || i + nrt > tokens.len() {
            return Err("truncated token block");
        }
        match ttype {
            1 => {
                // Declaration.
                if decls_done || nrt < 3 {
                    return Err("declaration after instructions");
                }
                let file = tokens[i + 1] & 0xF;
                let first = (tokens[i + 1] >> 16) & 0xFFFF;
                let last = tokens[i + 2] & 0xFFFF;
                if last < first || last as usize >= 1024 {
                    return Err("bad declaration range");
                }
                match file {
                    tgsi::FILE_INPUT => num_inputs = num_inputs.max(last as usize + 1),
                    tgsi::FILE_OUTPUT => {
                        if nrt >= 4 {
                            let sem = tokens[i + 3] & 0xFF;
                            let want = if processor == tgsi::PROCESSOR_VERTEX {
                                tgsi::SEMANTIC_POSITION
                            } else {
                                tgsi::SEMANTIC_COLOR
                            };
                            if sem == want && special_output.is_none() {
                                special_output = Some(first as usize);
                            }
                        }
                        for r in first..=last {
                            // Everything that is not the special output is a
                            // varying candidate; filtered below once the
                            // special output is known.
                            varying_outputs.push(r as usize);
                        }
                    }
                    _ => {}
                }
                i += nrt;
            }
            3 => {
                // Immediate: dtype + 4 f32 words.  NB: glsl.rs encodes the
                // immediate nrtokens as the *body* word count (5), unlike
                // declarations/instructions where nrtokens includes the
                // header word.
                if nrt != 5 || i + nrt + 1 > tokens.len() || immediates.len() >= MAX_REGS {
                    return Err("bad immediate");
                }
                immediates.push([
                    f32::from_bits(tokens[i + 1 + 1]),
                    f32::from_bits(tokens[i + 2 + 1]),
                    f32::from_bits(tokens[i + 3 + 1]),
                    f32::from_bits(tokens[i + 4 + 1]),
                ]);
                i += nrt + 1;
            }
            2 => {
                // Instruction.
                decls_done = true;
                if insts.len() >= MAX_INSTS {
                    return Err("too many instructions");
                }
                let op = (word >> 8) & 0xFF;
                let mut inst = Inst {
                    op,
                    dst: None,
                    srcs: [Reg::default(); 3],
                    nsrcs: 0,
                    link: usize::MAX,
                };
                let mut body = &tokens[i + 1..i + nrt];
                let has_dst = !matches!(
                    op,
                    tgsi::OP_END
                        | tgsi::OP_IF
                        | tgsi::OP_ELSE
                        | tgsi::OP_ENDIF
                        | tgsi::OP_BGNLOOP
                        | tgsi::OP_ENDLOOP
                        | tgsi::OP_BRK
                        | tgsi::OP_CONT
                        | tgsi::OP_KILL
                );
                if has_dst {
                    if body.is_empty() {
                        return Err("missing dst");
                    }
                    inst.dst = Some(parse_reg(body[0], true));
                    body = &body[1..];
                }
                for (k, &tok) in body.iter().enumerate().take(3) {
                    inst.srcs[k] = parse_reg(tok, false);
                    inst.nsrcs += 1;
                }
                insts.push(inst);
                i += nrt;
            }
            _ => return Err("unknown token type"),
        }
    }
    if let Some(sp) = special_output {
        varying_outputs.retain(|&r| r != sp);
    }
    let mut shader = Shader {
        processor,
        insts,
        immediates,
        num_inputs,
        special_output,
        varying_outputs,
    };
    link_shader(&mut shader);
    Ok(shader)
}

fn parse_reg(tok: u32, is_dst: bool) -> Reg {
    Reg {
        file: tok & 0xF,
        idx: (tok >> 4) & 0xFFF,
        mask_or_swizzle: (tok >> 16) & 0xFFFF,
    }
}

/// Texture view handed to TEX instructions (and to the rasterizer's FS env).
#[derive(Clone, Copy)]
pub struct TextureRef<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// Bytes per pixel of `pixels`; 4 = RGBA8, 2 = RG8/LA8, 1 = R8/L8/A8.
    pub bpp: u32,
    /// True when `pixels` holds the full mip chain (see `gl_mipmap`);
    /// sampling still uses level 0 only (scalar pipeline, no derivatives).
    pub mipmapped: bool,
    pub mag_linear: bool,
    pub wrap_clamp: bool,
}

/// Execution environment for one shader invocation.
pub struct ExecEnv<'a> {
    /// INPUT registers (vertex attribs for VS, interpolated varyings for FS).
    pub inputs: &'a [[f32; 4]],
    /// Uniform data as flat f32s; CONSTANT register i = `consts[i*4..i*4+4]`
    /// (mirrors the `gles2.rs` constant-buffer layout convention).
    pub consts: &'a [f32],
    /// Sampler index → texture.
    pub samplers: &'a [Option<TextureRef<'a>>],
}

/// Result of one shader invocation.
pub struct ExecOut {
    pub outputs: Vec<[f32; 4]>,
    /// FS only: the shader executed `discard` (KILL).
    pub killed: bool,
}

fn swizzle_src(v: [f32; 4], sw: u32) -> [f32; 4] {
    [
        v[(sw & 3) as usize],
        v[((sw >> 2) & 3) as usize],
        v[((sw >> 4) & 3) as usize],
        v[((sw >> 6) & 3) as usize],
    ]
}

/// Sample a texture at normalized (u, v).  Returns RGBA in 0.0–1.0.
pub fn sample_texture(tex: &TextureRef, u: f32, v: f32) -> [f32; 4] {
    let (w, h, bpp) = (tex.width as usize, tex.height as usize, tex.bpp as usize);
    if w == 0 || h == 0 || bpp == 0 {
        return [0.0, 0.0, 0.0, 1.0];
    }
    let wrap = |c: f32, max: usize| -> f32 {
        if tex.wrap_clamp {
            c.clamp(0.0, (max - 1) as f32)
        } else {
            // manual rem_euclid (no_std: f32::rem_euclid is std-only)
            c - libm::floorf(c / max as f32) * max as f32
        }
    };
    // Map normalized coords to texel space (center-shifted by half a texel).
    let fx = wrap(u * w as f32 - 0.5, w);
    let fy = wrap(v * h as f32 - 0.5, h);

    let fetch = |tx: usize, ty: usize| -> [f32; 4] {
        let off = (ty * w + tx) * bpp;
        let p = &tex.pixels[off..off + bpp];
        match bpp {
            4 => [
                f32::from(p[0]) / 255.0,
                f32::from(p[1]) / 255.0,
                f32::from(p[2]) / 255.0,
                f32::from(p[3]) / 255.0,
            ],
            2 => [f32::from(p[0]) / 255.0, f32::from(p[1]) / 255.0, 0.0, 1.0],
            _ => [f32::from(p[0]) / 255.0, 0.0, 0.0, 1.0],
        }
    };

    if !tex.mag_linear {
        let tx = (libm::floorf(fx + 0.5) as usize) % w;
        let ty = (libm::floorf(fy + 0.5) as usize) % h;
        return fetch(tx, ty);
    }
    let x0 = libm::floorf(fx) as usize;
    let y0 = libm::floorf(fy) as usize;
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;
    let (x0, y0) = (x0 % w, y0 % h);
    let (x1, y1) = ((x0 + 1) % w, (y0 + 1) % h);
    let c00 = fetch(x0, y0);
    let c10 = fetch(x1, y0);
    let c01 = fetch(x0, y1);
    let c11 = fetch(x1, y1);
    let mut out = [0.0f32; 4];
    for ch in 0..4 {
        let top = c00[ch] + (c10[ch] - c00[ch]) * tx;
        let bot = c01[ch] + (c11[ch] - c01[ch]) * tx;
        out[ch] = top + (bot - top) * ty;
    }
    out
}

/// Execute a parsed shader once (one vertex or one fragment).
// 2026-10-29 (IEC 62304 §5.5.2): exact float comparisons retained
// deliberately: TGSI `OP_SEQ`/`OP_SNE` are specified as exact IEEE-754
// equality ops — an epsilon here breaks shader conformance.
#[allow(clippy::float_cmp)]
pub fn exec_shader(shader: &Shader, env: &ExecEnv) -> ExecOut {
    let mut temps = [[0.0f32; 4]; MAX_TEMPS];
    let mut outputs = [[0.0f32; 4]; MAX_REGS];
    let mut killed = false;
    let mut backjumps = 0usize;

    let read_reg = |reg: &Reg, temps: &[[f32; 4]], outputs: &[[f32; 4]]| -> [f32; 4] {
        let v = match reg.file {
            tgsi::FILE_INPUT => env
                .inputs
                .get(reg.idx as usize)
                .copied()
                .unwrap_or([0.0; 4]),
            tgsi::FILE_OUTPUT => outputs.get(reg.idx as usize).copied().unwrap_or([0.0; 4]),
            tgsi::FILE_TEMPORARY => temps.get(reg.idx as usize).copied().unwrap_or([0.0; 4]),
            tgsi::FILE_CONSTANT => {
                let base = reg.idx as usize * 4;
                let get = |k: usize| env.consts.get(base + k).copied().unwrap_or(0.0);
                [get(0), get(1), get(2), get(3)]
            }
            tgsi::FILE_IMMEDIATE => shader
                .immediates
                .get(reg.idx as usize)
                .copied()
                .unwrap_or([0.0; 4]),
            // OP_DDX/OP_DDY (screen-space derivatives) land here too: the
            // scalar pipeline has no quads, so they read as zero.
            _ => [0.0; 4],
        };
        swizzle_src(v, reg.mask_or_swizzle)
    };

    let mut pc = 0usize;
    while pc < shader.insts.len() {
        let inst = &shader.insts[pc];
        match inst.op {
            tgsi::OP_END => break,
            tgsi::OP_KILL => {
                killed = true;
                break;
            }
            tgsi::OP_IF => {
                let cond = read_reg(&inst.srcs[0], &temps, &outputs);
                if cond[0] == 0.0 {
                    // Skip to the matching ELSE (execute else body) or ENDIF.
                    pc = inst.link;
                }
            }
            tgsi::OP_ELSE => {
                // Reached after the taken then-body: skip to ENDIF.
                pc = inst.link;
            }
            tgsi::OP_ENDIF | tgsi::OP_BGNLOOP => {}
            tgsi::OP_ENDLOOP => {
                backjumps += 1;
                if backjumps > MAX_LOOP_BACKJUMPS {
                    break; // runaway shader loop — terminate, keep outputs
                }
                pc = inst.link; // back to the instruction after BGNLOOP
            }
            tgsi::OP_BRK | tgsi::OP_CONT => {
                // Both link to the enclosing ENDLOOP; BRK jumps past it,
                // CONT lands on it (which jumps back to loop top).
                pc = if inst.op == tgsi::OP_BRK {
                    inst.link + 1
                } else {
                    inst.link
                };
                continue;
            }
            _ => {
                let s = [
                    read_reg(&inst.srcs[0], &temps, &outputs),
                    read_reg(&inst.srcs[1], &temps, &outputs),
                    read_reg(&inst.srcs[2], &temps, &outputs),
                ];
                let n = inst.nsrcs;
                let val: [f32; 4] = match inst.op {
                    tgsi::OP_MOV => s[0],
                    tgsi::OP_ADD => std4(s, |a, b, _| a + b, n),
                    tgsi::OP_MUL => std4(s, |a, b, _| a * b, n),
                    tgsi::OP_MAD => std4(s, |a, b, c| a * b + c, n),
                    tgsi::OP_MIN => std4(s, |a, b, _| a.min(b), n),
                    tgsi::OP_MAX => std4(s, |a, b, _| a.max(b), n),
                    tgsi::OP_SLT => std4(s, |a, b, _| if a < b { 1.0 } else { 0.0 }, n),
                    tgsi::OP_SGE => std4(s, |a, b, _| if a >= b { 1.0 } else { 0.0 }, n),
                    tgsi::OP_SEQ => std4(s, |a, b, _| if a == b { 1.0 } else { 0.0 }, n),
                    tgsi::OP_SNE => std4(s, |a, b, _| if a == b { 0.0 } else { 1.0 }, n),
                    tgsi::OP_LRP => std4(s, |a, b, c| a * b + (1.0 - a) * c, n),
                    tgsi::OP_DP3 => {
                        let d = s[0][0] * s[1][0] + s[0][1] * s[1][1] + s[0][2] * s[1][2];
                        [d; 4]
                    }
                    tgsi::OP_DP4 => {
                        let d = s[0][0] * s[1][0]
                            + s[0][1] * s[1][1]
                            + s[0][2] * s[1][2]
                            + s[0][3] * s[1][3];
                        [d; 4]
                    }
                    tgsi::OP_DST => [1.0, s[0][1] * s[1][1], s[0][2], s[1][3]],
                    tgsi::OP_ABS => map1(s[0], f32::abs),
                    tgsi::OP_FLR => map1(s[0], libm::floorf),
                    tgsi::OP_FRC => map1(s[0], |x| x - libm::floorf(x)),
                    tgsi::OP_ROUND => map1(s[0], libm::roundf),
                    tgsi::OP_SQRT => map1(s[0], libm::sqrtf),
                    tgsi::OP_RSQ => map1(s[0], |x| 1.0 / libm::sqrtf(x)),
                    tgsi::OP_RCP => map1(s[0], |x| 1.0 / x),
                    tgsi::OP_EX2 => map1(s[0], libm::exp2f),
                    tgsi::OP_LG2 => map1(s[0], libm::log2f),
                    tgsi::OP_POW => map2(s[0], s[1], libm::powf),
                    tgsi::OP_SIN => map1(s[0], libm::sinf),
                    tgsi::OP_COS => map1(s[0], libm::cosf),
                    // scalar pipeline: no quads
                    tgsi::OP_TEX => {
                        let unit = inst.srcs.get(1).map_or(0, |r| r.idx as usize);
                        match env.samplers.get(unit).copied().flatten() {
                            Some(tex) => sample_texture(&tex, s[0][0], s[0][1]),
                            None => [0.0, 0.0, 0.0, 1.0],
                        }
                    }
                    _ => [0.0; 4], // unknown opcode: treat as NOP
                };
                if let Some(dst) = &inst.dst {
                    let mask = dst.mask_or_swizzle;
                    let slot = match dst.file {
                        tgsi::FILE_TEMPORARY => temps.get_mut(dst.idx as usize),
                        tgsi::FILE_OUTPUT => outputs.get_mut(dst.idx as usize),
                        _ => None,
                    };
                    if let Some(slot) = slot {
                        for ch in 0..4 {
                            if mask & (1 << ch) != 0 {
                                slot[ch] = val[ch];
                            }
                        }
                    }
                }
            }
        }
        pc += 1;
    }

    ExecOut {
        outputs: outputs.to_vec(),
        killed,
    }
}

fn std4(s: [[f32; 4]; 3], f: impl Fn(f32, f32, f32) -> f32, n: usize) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for ch in 0..4 {
        out[ch] = f(
            s[0][ch],
            if n > 1 { s[1][ch] } else { 0.0 },
            if n > 2 { s[2][ch] } else { 0.0 },
        );
    }
    out
}

fn map1(a: [f32; 4], f: impl Fn(f32) -> f32) -> [f32; 4] {
    [f(a[0]), f(a[1]), f(a[2]), f(a[3])]
}

fn map2(a: [f32; 4], b: [f32; 4], f: impl Fn(f32, f32) -> f32) -> [f32; 4] {
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])]
}

/// Precompute structured-flow links (IF↔ELSE/ENDIF, BGNLOOP↔ENDLOOP,
/// BRK/CONT→enclosing ENDLOOP).  Called once from `parse_shader`.
pub fn link_shader(shader: &mut Shader) {
    enum Frame {
        If(usize),
        Else(usize),
        /// BGNLOOP index + indices of BRK/CONT instructions inside it.
        Loop(usize, Vec<usize>),
    }
    let mut stack: Vec<Frame> = Vec::new();
    for i in 0..shader.insts.len() {
        match shader.insts[i].op {
            tgsi::OP_IF => stack.push(Frame::If(i)),
            tgsi::OP_ELSE => {
                if let Some(Frame::If(ifi)) = stack.pop() {
                    shader.insts[ifi].link = i; // IF false → jump to ELSE
                    stack.push(Frame::Else(i));
                }
            }
            tgsi::OP_ENDIF => match stack.pop() {
                Some(Frame::If(ifi)) => shader.insts[ifi].link = i,
                Some(Frame::Else(ei)) => shader.insts[ei].link = i,
                _ => {}
            },
            tgsi::OP_BGNLOOP => stack.push(Frame::Loop(i, Vec::new())),
            tgsi::OP_BRK | tgsi::OP_CONT => {
                if let Some(pos) = stack.iter().rposition(|f| matches!(f, Frame::Loop(..))) {
                    if let Frame::Loop(_, pending) = &mut stack[pos] {
                        pending.push(i);
                    }
                }
            }
            tgsi::OP_ENDLOOP => {
                let Some(pos) = stack.iter().rposition(|f| matches!(f, Frame::Loop(..))) else {
                    continue;
                };
                let Frame::Loop(li, pending) = stack.remove(pos) else {
                    continue;
                };
                shader.insts[i].link = li; // ENDLOOP → back to BGNLOOP
                for p in pending {
                    shader.insts[p].link = i; // BRK/CONT → this ENDLOOP
                }
            }
            _ => {}
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Rasterizer pipeline
// ═══════════════════════════════════════════════════════════════════════════

/// Primitive topology for a draw call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PrimMode {
    Triangles,
    TriangleStrip,
    TriangleFan,
}

/// Depth comparison.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DepthFunc {
    Never,
    Less,
    Equal,
    Lequal,
    Greater,
    NotEqual,
    Gequal,
    Always,
}

/// Blend factor (GL enum values translated by the caller).
#[derive(Clone, Copy)]
pub enum BlendFactor {
    Zero,
    One,
    SrcColor,
    OneMinusSrcColor,
    SrcAlpha,
    OneMinusSrcAlpha,
    DstAlpha,
    OneMinusDstAlpha,
    DstColor,
    OneMinusDstColor,
    SrcAlphaSaturate,
    ConstantColor,
    OneMinusConstantColor,
    ConstantAlpha,
    OneMinusConstantAlpha,
}

/// Blend equation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BlendEq {
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

/// Blend state (active when `PipelineState.blend` is `Some`).
#[derive(Clone, Copy)]
pub struct BlendState {
    pub src_rgb: BlendFactor,
    pub dst_rgb: BlendFactor,
    pub src_alpha: BlendFactor,
    pub dst_alpha: BlendFactor,
    pub eq_rgb: BlendEq,
    pub eq_alpha: BlendEq,
    pub constant: [f32; 4],
}

/// Face-culling mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CullMode {
    Off,
    Back,
    Front,
    FrontAndBack,
}

/// Vertex attribute element type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AttribType {
    Float,
    /// Unsigned byte, normalized to 0.0–1.0 (common for packed colors).
    UbyteNorm,
}

/// One vertex attribute slot.
#[derive(Clone, Copy)]
pub struct AttribSlot<'a> {
    pub enabled: bool,
    /// Components per element (1–4).
    pub size: usize,
    pub atype: AttribType,
    /// Byte stride between elements (0 = tightly packed).
    pub stride: usize,
    /// Byte offset of the first element.
    pub offset: usize,
    /// Vertex buffer contents (guest backing of the bound VBO).
    pub data: &'a [u8],
    /// Constant value used when `enabled` is false (glVertexAttrib4f state).
    pub const_val: [f32; 4],
}

impl AttribSlot<'_> {
    pub const EMPTY: AttribSlot<'static> = AttribSlot {
        enabled: false,
        size: 4,
        atype: AttribType::Float,
        stride: 0,
        offset: 0,
        data: &[],
        const_val: [0.0, 0.0, 0.0, 1.0],
    };
}

/// Render target: RGBA8 color + f32 depth.
///
/// When `bgrx` is set the color buffer is stored B,G,R,X in memory instead —
/// used when the buffer is blitted verbatim into an XRGB8888 scanout (the
/// Mali present path), where memory order is B,G,R,X.  Blending reads are
/// un-swizzled accordingly; everything upstream stays logical RGBA.
pub struct Target<'a> {
    pub color: &'a mut [u8],
    pub depth: &'a mut [f32],
    pub width: usize,
    pub height: usize,
    pub bgrx: bool,
}

/// Fixed pipeline state for one draw.
pub struct PipelineState<'a> {
    pub mode: PrimMode,
    /// x, y, w, h in framebuffer pixels (GL convention: y up from bottom).
    pub viewport: [i32; 4],
    pub scissor: Option<[i32; 4]>,
    pub depth_test: bool,
    pub depth_func: DepthFunc,
    pub depth_mask: bool,
    pub depth_range: (f32, f32),
    pub blend: Option<BlendState>,
    pub color_mask: [bool; 4],
    pub cull: CullMode,
    /// True = counter-clockwise front faces (GL default).
    pub front_ccw: bool,
    pub textures: &'a [Option<TextureRef<'a>>],
    /// Uniform / constant-buffer data (TGSI CONSTANT file backing).
    pub uniforms: &'a [f32],
}

fn fetch_attrib(slot: &AttribSlot, vertex: usize) -> [f32; 4] {
    if !slot.enabled {
        return slot.const_val;
    }
    let elem_size = match slot.atype {
        AttribType::Float => 4,
        AttribType::UbyteNorm => 1,
    };
    let stride = if slot.stride == 0 {
        slot.size * elem_size
    } else {
        slot.stride
    };
    let base = slot.offset + vertex * stride;
    let mut out = [0.0f32; 4];
    out[3] = 1.0;
    for (c, o) in out.iter_mut().enumerate().take(slot.size.min(4)) {
        let p = base + c * elem_size;
        match slot.atype {
            AttribType::Float => {
                if p + 4 <= slot.data.len() {
                    *o = f32::from_le_bytes([
                        slot.data[p],
                        slot.data[p + 1],
                        slot.data[p + 2],
                        slot.data[p + 3],
                    ]);
                }
            }
            AttribType::UbyteNorm => {
                if p < slot.data.len() {
                    *o = f32::from(slot.data[p]) / 255.0;
                }
            }
        }
    }
    out
}

struct RasterVertex {
    /// Screen-space x, y (pixels, y down), mapped depth, 1/w.
    sx: f32,
    sy: f32,
    z: f32,
    inv_w: f32,
    /// VS outputs (varyings only), premultiplied by 1/w for perspective
    /// interpolation.
    varyings: Vec<[f32; 4]>,
}

fn viewport_map(
    clip: [f32; 4],
    vp: [i32; 4],
    fb_h: usize,
    depth_range: (f32, f32),
) -> Option<(f32, f32, f32, f32)> {
    let w = clip[3];
    if w <= 0.0 {
        return None; // behind the eye — drop (no frustum clipping)
    }
    let inv_w = 1.0 / w;
    let ndc_x = clip[0] * inv_w;
    let ndc_y = clip[1] * inv_w;
    let ndc_z = clip[2] * inv_w;
    let sx = vp[0] as f32 + (ndc_x + 1.0) * 0.5 * vp[2] as f32;
    // GL window y grows upward; framebuffer row 0 is the top.
    let sy = fb_h as f32 - (vp[1] as f32 + (ndc_y + 1.0) * 0.5 * vp[3] as f32);
    let (n, f) = depth_range;
    let z = (ndc_z + 1.0) * 0.5 * (f - n) + n;
    Some((sx, sy, z, inv_w))
}

// 2026-10-29 (IEC 62304 §5.5.2): exact float comparisons retained
// deliberately: GL `DepthFunc::Equal`/`NotEqual` are specified as exact
// depth-buffer equality — an epsilon changes rasterizer conformance.
#[allow(clippy::float_cmp)]
fn depth_pass(func: DepthFunc, new: f32, old: f32) -> bool {
    match func {
        DepthFunc::Never => false,
        DepthFunc::Less => new < old,
        DepthFunc::Equal => new == old,
        DepthFunc::Lequal => new <= old,
        DepthFunc::Greater => new > old,
        DepthFunc::NotEqual => new != old,
        DepthFunc::Gequal => new >= old,
        DepthFunc::Always => true,
    }
}

fn blend_factor(
    f: BlendFactor,
    src: [f32; 4],
    dst: [f32; 4],
    constant: [f32; 4],
    ch: usize,
) -> f32 {
    match f {
        BlendFactor::Zero => 0.0,
        BlendFactor::One => 1.0,
        BlendFactor::SrcColor => src[ch],
        BlendFactor::OneMinusSrcColor => 1.0 - src[ch],
        BlendFactor::SrcAlpha => src[3],
        BlendFactor::OneMinusSrcAlpha => 1.0 - src[3],
        BlendFactor::DstAlpha => dst[3],
        BlendFactor::OneMinusDstAlpha => 1.0 - dst[3],
        BlendFactor::DstColor => dst[ch],
        BlendFactor::OneMinusDstColor => 1.0 - dst[ch],
        BlendFactor::SrcAlphaSaturate => {
            if ch == 3 {
                1.0
            } else {
                src[3].min(1.0 - dst[3])
            }
        }
        BlendFactor::ConstantColor => constant[ch],
        BlendFactor::OneMinusConstantColor => 1.0 - constant[ch],
        BlendFactor::ConstantAlpha => constant[3],
        BlendFactor::OneMinusConstantAlpha => 1.0 - constant[3],
    }
}

/// Clear color and/or depth over the whole target (or scissor rect).
pub fn clear(
    target: &mut Target,
    color: Option<([f32; 4], [bool; 4])>,
    depth: Option<f32>,
    scissor: Option<[i32; 4]>,
) {
    let (w, h) = (target.width, target.height);
    let (x0, y0, x1, y1) = clip_rect(scissor, w, h);
    // Scissor/window rects are GL bottom-up; convert to top-down rows.
    let (ry0, ry1) = (h - y1, h - y0);
    let rgba = color.map(|(c, _)| {
        let (r, g, b, a) = (
            (c[0].clamp(0.0, 1.0) * 255.0) as u8,
            (c[1].clamp(0.0, 1.0) * 255.0) as u8,
            (c[2].clamp(0.0, 1.0) * 255.0) as u8,
            (c[3].clamp(0.0, 1.0) * 255.0) as u8,
        );
        if target.bgrx {
            [b, g, r, a]
        } else {
            [r, g, b, a]
        }
    });
    for row in ry0..ry1 {
        for col in x0..x1 {
            let off = (row * w + col) * 4;
            if let (Some(px), Some((_, mask))) = (rgba, color) {
                for ch in 0..4 {
                    if mask[ch] {
                        target.color[off + ch] = px[ch];
                    }
                }
            }
            if let Some(d) = depth {
                target.depth[row * w + col] = d;
            }
        }
    }
}

/// Intersection of the scissor rect (GL bottom-up coords) with the target.
/// Returns (x0, y0, x1, y1) exclusive, still in GL coords.
fn clip_rect(scissor: Option<[i32; 4]>, w: usize, h: usize) -> (usize, usize, usize, usize) {
    match scissor {
        Some([x, y, sw, sh]) => {
            let x0 = x.max(0).min(w as i32) as usize;
            let y0 = y.max(0).min(h as i32) as usize;
            let x1 = (x + sw).max(0).min(w as i32) as usize;
            let y1 = (y + sh).max(0).min(h as i32) as usize;
            (x0, y0, x1.max(x0), y1.max(y0))
        }
        None => (0, 0, w, h),
    }
}

/// Draw indexed or sequential primitives through the full pipeline.
///
/// Returns the number of fragments written.  `indices` is the bound element
/// buffer plus its index element size in bytes (1/2/4); `first`/`count` are
/// the draw range (vertex indices for arrays, index-buffer elements for
/// indexed draws).
#[allow(clippy::too_many_arguments)]
pub fn draw(
    target: &mut Target,
    vs: &Shader,
    fs: Option<&Shader>,
    attribs: &[AttribSlot],
    indices: Option<(&[u8], usize)>,
    first: usize,
    count: usize,
    state: &PipelineState,
) -> usize {
    // ── Vertex stage ──
    let index_of = |i: usize| -> usize {
        match indices {
            Some((buf, sz)) => {
                let off = (first + i) * sz;
                match sz {
                    1 => buf.get(off).copied().unwrap_or(0) as usize,
                    2 => u16::from_le_bytes([buf[off], buf[off + 1]]) as usize,
                    _ => u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
                        as usize,
                }
            }
            None => first + i,
        }
    };

    let mut verts: Vec<RasterVertex> = Vec::with_capacity(count);
    for i in 0..count {
        let vi = index_of(i);
        let mut inputs = [[0.0f32; 4]; MAX_REGS];
        for (a, slot) in attribs.iter().enumerate().take(MAX_REGS) {
            inputs[a] = fetch_attrib(slot, vi);
        }
        let env = ExecEnv {
            inputs: &inputs[..vs.num_inputs.max(attribs.len())],
            consts: state.uniforms,
            samplers: state.textures,
        };
        let out = exec_shader(vs, &env);
        let pos = vs
            .special_output
            .and_then(|p| out.outputs.get(p))
            .copied()
            .unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let Some((sx, sy, z, inv_w)) =
            viewport_map(pos, state.viewport, target.height, state.depth_range)
        else {
            verts.push(RasterVertex {
                sx: f32::NAN, // marker: dropped vertex
                sy: f32::NAN,
                z: 0.0,
                inv_w: 0.0,
                varyings: Vec::new(),
            });
            continue;
        };
        let varyings = vs
            .varying_outputs
            .iter()
            .map(|&oi| {
                let v = out.outputs.get(oi).copied().unwrap_or([0.0; 4]);
                [v[0] * inv_w, v[1] * inv_w, v[2] * inv_w, v[3] * inv_w]
            })
            .collect();
        verts.push(RasterVertex {
            sx,
            sy,
            z,
            inv_w,
            varyings,
        });
    }

    // ── Primitive assembly ──
    let mut tris: Vec<(usize, usize, usize)> = Vec::new();
    match state.mode {
        PrimMode::Triangles => {
            for t in 0..count / 3 {
                tris.push((t * 3, t * 3 + 1, t * 3 + 2));
            }
        }
        PrimMode::TriangleStrip => {
            for t in 0..count.saturating_sub(2) {
                if t % 2 == 0 {
                    tris.push((t, t + 1, t + 2));
                } else {
                    tris.push((t + 1, t, t + 2)); // keep winding consistent
                }
            }
        }
        PrimMode::TriangleFan => {
            for t in 0..count.saturating_sub(2) {
                tris.push((0, t + 1, t + 2));
            }
        }
    }

    // ── Rasterize ──
    let mut written = 0usize;
    let (w, h) = (target.width, target.height);
    let (scx0, scy0, scx1, scy1) = clip_rect(state.scissor, w, h);
    let (sry0, sry1) = (h - scy1, h - scy0); // to top-down rows

    for &(ia, ib, ic) in &tris {
        let (a, b, cv) = (&verts[ia], &verts[ib], &verts[ic]);
        if a.sx.is_nan() || b.sx.is_nan() || cv.sx.is_nan() {
            continue;
        }
        let area = (b.sx - a.sx) * (cv.sy - a.sy) - (cv.sx - a.sx) * (b.sy - a.sy);
        if area == 0.0 {
            continue;
        }
        // Screen space is y-down, so a GL-CCW front face has negative
        // signed area here.
        let front = if state.front_ccw {
            area < 0.0
        } else {
            area > 0.0
        };
        match state.cull {
            CullMode::FrontAndBack => continue,
            CullMode::Back if !front => continue,
            CullMode::Front if front => continue,
            _ => {}
        }
        let (v0, v1, v2) = (a, b, cv);

        let min_x = libm::floorf(v0.sx.min(v1.sx).min(v2.sx)).max(scx0 as f32) as usize;
        let max_x = libm::ceilf(v0.sx.max(v1.sx).max(v2.sx)).min(scx1 as f32) as usize;
        let min_y = libm::floorf(v0.sy.min(v1.sy).min(v2.sy)).max(sry0 as f32) as usize;
        let max_y = libm::ceilf(v0.sy.max(v1.sy).max(v2.sy)).min(sry1 as f32) as usize;

        let edge = |p: &RasterVertex, q: &RasterVertex, x: f32, y: f32| -> f32 {
            (x - p.sx) * (q.sy - p.sy) - (y - p.sy) * (q.sx - p.sx)
        };

        for py in min_y..max_y {
            for px in min_x..max_x {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                // edge(p,q,P) = (P-p) × (q-p); with that sign convention a
                // point inside (v0,v1,v2) has all three edges matching the
                // sign of -area.
                let w0 = edge(v1, v2, fx, fy);
                let w1 = edge(v2, v0, fx, fy);
                let w2 = edge(v0, v1, fx, fy);
                let inside = if area > 0.0 {
                    w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0
                } else {
                    w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0
                };
                if !inside {
                    continue;
                }
                let aabs = area.abs();
                let (l0, l1, l2) = (w0.abs() / aabs, w1.abs() / aabs, w2.abs() / aabs);

                let inv_w = l0 * v0.inv_w + l1 * v1.inv_w + l2 * v2.inv_w;
                if inv_w <= 0.0 {
                    continue;
                }
                let z = l0 * v0.z + l1 * v1.z + l2 * v2.z;
                let di = py * w + px;
                if state.depth_test && !depth_pass(state.depth_func, z, target.depth[di]) {
                    continue;
                }

                // Perspective-correct varyings.
                let nvar = v0.varyings.len();
                let mut fs_inputs = [[0.0f32; 4]; MAX_REGS];
                for (vi, fin) in fs_inputs.iter_mut().enumerate().take(nvar.min(MAX_REGS)) {
                    for (ch, f) in fin.iter_mut().enumerate() {
                        let s = l0 * v0.varyings[vi][ch]
                            + l1 * v1.varyings[vi][ch]
                            + l2 * v2.varyings[vi][ch];
                        *f = s / inv_w;
                    }
                }

                let mut rgba = match fs {
                    Some(fs) => {
                        let env = ExecEnv {
                            inputs: &fs_inputs[..fs.num_inputs.max(nvar)],
                            consts: state.uniforms,
                            samplers: state.textures,
                        };
                        let out = exec_shader(fs, &env);
                        if out.killed {
                            continue;
                        }
                        match fs.special_output.and_then(|ci| out.outputs.get(ci)) {
                            Some(c) => *c,
                            None => continue,
                        }
                    }
                    None => *fs_inputs.first().unwrap_or(&[1.0, 1.0, 1.0, 1.0]),
                };
                for v in &mut rgba {
                    *v = v.clamp(0.0, 1.0);
                }

                let off = di * 4;
                let raw = [
                    target.color[off],
                    target.color[off + 1],
                    target.color[off + 2],
                    target.color[off + 3],
                ];
                // Logical dst color (un-swizzle BGRX targets for blending).
                let dst = if target.bgrx {
                    [
                        f32::from(raw[2]) / 255.0,
                        f32::from(raw[1]) / 255.0,
                        f32::from(raw[0]) / 255.0,
                        f32::from(raw[3]) / 255.0,
                    ]
                } else {
                    [
                        f32::from(raw[0]) / 255.0,
                        f32::from(raw[1]) / 255.0,
                        f32::from(raw[2]) / 255.0,
                        f32::from(raw[3]) / 255.0,
                    ]
                };
                let out_f = if let Some(bl) = &state.blend {
                    let mut o = [0.0f32; 4];
                    for (ch, oc) in o[..3].iter_mut().enumerate() {
                        let sf = blend_factor(bl.src_rgb, rgba, dst, bl.constant, ch);
                        let df = blend_factor(bl.dst_rgb, rgba, dst, bl.constant, ch);
                        *oc = blend_apply(bl.eq_rgb, rgba[ch] * sf, dst[ch] * df);
                    }
                    let sf = blend_factor(bl.src_alpha, rgba, dst, bl.constant, 3);
                    let df = blend_factor(bl.dst_alpha, rgba, dst, bl.constant, 3);
                    o[3] = blend_apply(bl.eq_alpha, rgba[3] * sf, dst[3] * df);
                    o
                } else {
                    rgba
                };

                // Logical RGBA → memory order (BGRX when presenting direct).
                let mem_order = if target.bgrx {
                    [out_f[2], out_f[1], out_f[0], out_f[3]]
                } else {
                    out_f
                };
                for (ch, v) in mem_order.iter().enumerate() {
                    if state.color_mask[ch] {
                        target.color[off + ch] = (v.clamp(0.0, 1.0) * 255.0) as u8;
                    }
                }
                if state.depth_mask && state.depth_test {
                    target.depth[di] = z;
                }
                written += 1;
            }
        }
    }
    written
}

fn blend_apply(eq: BlendEq, s: f32, d: f32) -> f32 {
    match eq {
        BlendEq::Add => s + d,
        BlendEq::Subtract => s - d,
        BlendEq::ReverseSubtract => d - s,
        BlendEq::Min => s.min(d),
        BlendEq::Max => s.max(d),
    }
}

//! v10 (Valhall CSF) graphics: FRAMEBUFFER + RGB Render Target descriptor packers
//! and the clear-only RUN_FRAGMENT command stream, for the GPU-clear->VOP2 milestone.
//! Field offsets/values: docs/superpowers/research/2026-06-21-mali-v10-genxml-grounding.md
//! Pure packing is host-testable; the submit/clear entry is #[cfg(target_os="none")].

#![allow(dead_code)]

use super::csf;
use super::genxml_v10 as gx;
#[cfg(target_os = "none")]
use super::mem;

/// FRAGMENT staging registers — Mesa v10.xml `FRAGMENT SR` enum.
/// Source: src/panfrost/genxml/v10.xml (gitlab.freedesktop.org/mesa/mesa, main).
const SR_FBD_POINTER: u8 = 40; // FRAGMENT SR FBD_POINTER = 40
const SR_BBOX_MIN: u8 = 42; // FRAGMENT SR BBOX_MIN = 42
const SR_BBOX_MAX: u8 = 43; // FRAGMENT SR BBOX_MAX = 43
const SR_SYNC_ADDR: u8 = 48; // scratch register for syncobj GPU VA
const SR_SYNC_VAL: u8 = 50; // scratch register for sync increment value

/// IDVS staging registers — Mesa v10.xml `IDVS SR` enum.
/// Source: src/panfrost/genxml/v10.xml (gitlab.freedesktop.org/mesa/mesa, main).
/// Note: IDVS.TILER_CTX = 40 aliases FRAGMENT.FBD_POINTER = 40 (same physical register).
/// The tiler pass uses reg 40 as TILER_CTX; the fragment pass re-reads it as FBD_POINTER.
/// IDVS.SCISSOR_BOX = 42 aliases FRAGMENT.BBOX_MIN/BBOX_MAX (42,43).
const IDVS_TILER_CTX_REG: u8 = 40; // IDVS SR TILER_CTX = 40
const IDVS_SCISSOR_BOX_REG: u8 = 42; // IDVS SR SCISSOR_BOX = 42 (64-bit pair: 42+43)
const IDVS_TILER_FLAGS_REG: u8 = 56; // IDVS SR TILER_FLAGS = 56

// IDVS State Registers that drive geometry generation — RUN_FULLSCREEN runs the IDVS
// pipeline which reads its position shader + vertex count from these. panvk's
// get_render_ctx/prepare_vs/prepare_fs load them; ours never did, so VERTEX_POS_SPD=0 and
// INDEX_COUNT=0 → no position shader, zero vertices → tiler binned nothing (the 14-boot
// empty-geom_buf wall). Source: v10.xml `IDVS SR` enum (SPD_0=16/SPD_1=18/SPD_2=20,
// INDEX_COUNT=33, INSTANCE_COUNT=34); panvk_vX_cmd_draw.c prepare_vs/prepare_fs.
const IDVS_VERTEX_POS_SPD_REG: u8 = 16; // SPD_0 — vertex POSITION shader program descriptor
const IDVS_VERTEX_VARY_SPD_REG: u8 = 18; // SPD_1 — vertex VARYING (secondary) shader; 0 = none
const IDVS_FRAGMENT_SPD_REG: u8 = 20; // SPD_2 — fragment shader program descriptor
const IDVS_INDEX_COUNT_REG: u8 = 33; // INDEX_COUNT — vertex count (3 for a fullscreen triangle)
const IDVS_INSTANCE_COUNT_REG: u8 = 34; // INSTANCE_COUNT — instance count (1)
                                        // Thread Storage Descriptor (LOCAL_STORAGE) register. On PAN_ARCH<12 panvk's update_tls sets
                                        // a single TSD_0 (r24) shared by vertex+fragment; a shader CANNOT launch a thread without a
                                        // valid LOCAL_STORAGE descriptor here (even with zero TLS) → no shader runs → no geometry, no
                                        // fault (boot #16: the VS .end change was a no-op ⇒ the VS never launched). v10.xml IDVS SR TSD_0=24.
const IDVS_TSD_0_REG: u8 = 24;

// Additional IDVS State Registers for a real RUN_IDVS draw — values from v10.xml `IDVS SR` enum.
// panvk's cs_run_idvs path sets the full register file (SRTs, DCD0/1/2, ZSD, BLEND, depth clamps,
// offsets) as SR registers rather than via a DCD pointer. Source: v10.xml IDVS SR enum +
// the captured panvk reference trace (docs/superpowers/research/mali-panvk-trace).
const IDVS_VERTEX_SRT_REG: u8 = 0; // SRT_0 — vertex shader resource table (0 = none)
const IDVS_FRAGMENT_SRT_REG: u8 = 4; // SRT_2 — fragment shader resource table (0 = none)
                                     // Fast-Access-Uniform registers. panvk ALWAYS initializes FAU_0 (varying) + FAU_2 (fragment);
                                     // RUN_IDVS reads them at dispatch. If we leave them unset, the CS register file holds garbage
                                     // → the FW reads a bad FAU pointer/count → DATA_INVALID. Our shaders use no uniforms, so we set
                                     // both to 0 (null pointer, count 0). Each is a 64-bit pair: rN=ptr_lo, rN+1=(count<<24)|ptr_hi.
const IDVS_FAU_0_REG: u8 = 8; // FAU_0 — varying/vertex fast-access uniforms
const IDVS_FAU_2_REG: u8 = 12; // FAU_2 — fragment fast-access uniforms
const IDVS_GLOBAL_ATTR_OFFSET_REG: u8 = 32; // GLOBAL_ATTRIBUTE_OFFSET
const IDVS_INDEX_OFFSET_REG: u8 = 35; // INDEX_OFFSET
const IDVS_VERTEX_OFFSET_REG: u8 = 36; // VERTEX_OFFSET
const IDVS_INSTANCE_OFFSET_REG: u8 = 37; // INSTANCE_OFFSET
const IDVS_DCD2_REG: u8 = 38; // DCD2 flag word
const IDVS_LOW_DEPTH_CLAMP_REG: u8 = 44; // LOW_DEPTH_CLAMP (min_z)
const IDVS_HIGH_DEPTH_CLAMP_REG: u8 = 45; // HIGH_DEPTH_CLAMP (max_z)
const IDVS_VARY_SIZE_REG: u8 = 48; // VARY_SIZE
const IDVS_BLEND_DESC_REG: u8 = 50; // BLEND_DESC (blend descriptor VA | blend_count)
const IDVS_ZSD_REG: u8 = 52; // ZSD (depth/stencil descriptor VA)
const IDVS_DCD0_REG: u8 = 57; // DCD0 flag word
const IDVS_DCD1_REG: u8 = 58; // DCD1 flag word

// ── COMPUTE State Registers (Mesa v10.xml `COMPUTE SR` enum, confirmed 2026-06-29) ──
// RUN_COMPUTE reads its entire dispatch state from the COMPUTE SR file: SRT_0/FAU_0/SPD_0/TSD_0
// (64-bit pairs, same base numbers as IDVS SR), GLOBAL_ATTRIBUTE_OFFSET=32, WG_SIZE=33,
// JOB_OFFSET_{X,Y,Z}=34/35/36, JOB_SIZE_{X,Y,Z}=37/38/39. The dispatch SIZE (workgroup count)
// comes from JOB_SIZE; WG_SIZE packs the per-workgroup thread dimensions.
const COMPUTE_SRT_0_REG: u8 = 0; // SRT_0 — shader resource table (res_table_va | res_count)
const COMPUTE_FAU_0_REG: u8 = 8; // FAU_0 — fast-access uniforms (pair: lo, (count<<24)|hi)
const COMPUTE_SPD_0_REG: u8 = 16; // SPD_0 — compute SHADER_PROGRAM descriptor VA
const COMPUTE_TSD_0_REG: u8 = 24; // TSD_0 — LOCAL_STORAGE (thread storage) descriptor VA
const COMPUTE_GLOBAL_ATTR_OFFSET_REG: u8 = 32; // GLOBAL_ATTRIBUTE_OFFSET
const COMPUTE_WG_SIZE_REG: u8 = 33; // WG_SIZE — packed per-workgroup thread dims
const COMPUTE_JOB_OFFSET_X_REG: u8 = 34; // JOB_OFFSET_X
const COMPUTE_JOB_OFFSET_Y_REG: u8 = 35; // JOB_OFFSET_Y
const COMPUTE_JOB_OFFSET_Z_REG: u8 = 36; // JOB_OFFSET_Z
const COMPUTE_JOB_SIZE_X_REG: u8 = 37; // JOB_SIZE_X — workgroup COUNT along X
const COMPUTE_JOB_SIZE_Y_REG: u8 = 38; // JOB_SIZE_Y — workgroup COUNT along Y
const COMPUTE_JOB_SIZE_Z_REG: u8 = 39; // JOB_SIZE_Z — workgroup COUNT along Z

/// Scratch register for the DCD (Draw Call Descriptor) pointer.
/// RUN_FULLSCREEN.DCD field (bits[47:40]) selects a staging register that holds
/// the DCD pointer. Register 44 is used as a scratch (it is outside the
/// CS_RUN_FULLSCREEN_SR_MASK IDVS range and unaliased in the fragment SR).
const SR_DCD_POINTER: u8 = 44; // scratch DCD pointer register

/// Scratch register for the HEAP_SET kernel heap context VA (register 46).
///
/// Used to load `heap_ctx_gpu_va` immediately before the HEAP_SET CS instruction.
/// Register 46 is chosen as a scratch: it does not alias any IDVS SR (40–56) or
/// FRAGMENT SR (40–50) staging-register used in this CS sequence.
///
/// Source: Mesa cs_builder.h `cs_heap_set` uses any free register; 46 chosen by
///   analogy with panvk's helper-register conventions (non-IDVS, non-FRAGMENT).
const SR_HEAP_CTX: u8 = 46; // scratch heap context register for HEAP_SET
/// Scratch register holding the FLUSH_CACHE2 "latest flush id" (loaded with 0 to force a
/// flush). Register 52: not an IDVS/FRAGMENT SR and not aliased by any reg used above.
const SR_FLUSH_ID: u8 = 52;

/// v10 `Framebuffer pointer` low-6-bit flags OR'd into r40.
/// Struct from v10.xml: bit0=Type(always 1), bit1=ZS CRC Extension, bits[5:2]=RT count minus(1).
/// For 1 RT, no ZS CRC: flags = 0x01. GPU decodes r40 as: addr=(r40>>6)<<6, flags=r40&0x3F.
const FBD_POINTER_FLAGS_1RT: u64 = 0x01; // Type=1, ZS CRC=0, RT count-1=0

/// IDVS TILER_FLAGS (PRIMITIVE_FLAGS) value for a single-layer triangle draw.
///
/// Grounded against the captured panvk reference trace (RUN_IDVS draw): the working driver emits
/// `r56 = 0x430008`. Decode (v10.xml PRIMITIVE_FLAGS / Draw mode enum):
///   Draw mode = Triangles(8)  → bits[3:0] = 8
///   Low Depth Cull            → bit16
///   High Depth Cull           → bit17
///   Unk                       → bit22
/// = 0x0043_0008. The prior RUN_FULLSCREEN path used 0x0 (Draw mode = None) so the tiler had no
/// primitive type to assemble and binned nothing — the root cause the trace exposed.
const IDVS_TILER_FLAGS_TRIANGLES: u32 = 0x0043_0008;

#[derive(Copy, Clone, Debug)]
pub struct ClearCs {
    pub fbd_gpu_va: u64,
    pub width: u16,
    pub height: u16,
    pub syncobj_gpu_va: u64,
}

/// Parameters for the tiler-backed fullscreen draw command stream.
///
/// Replaces the old stub that only had `fbd_gpu_va + draw_gpu_va + syncobj_gpu_va`.
/// The tiler-backed stream requires TILER_CTX, SCISSOR_BOX, TILER_FLAGS, and HEAP_SET
/// staging registers in addition to FBD, DCD, and the sync tail.
#[derive(Copy, Clone, Debug)]
pub struct FullscreenCs {
    /// GPU VA of the packed FRAMEBUFFER + RT descriptor (FBD pointer, FRAGMENT SR r40).
    pub fbd_gpu_va: u64,
    /// GPU VA of the packed Draw Call Descriptor (DCD pointer, scratch SR r44).
    pub dcd_gpu_va: u64,
    /// GPU VA of the Tiler Context descriptor (IDVS SR TILER_CTX, r40).
    pub tiler_ctx_gpu_va: u64,
    /// GPU VA of the kernel heap context BO for HEAP_SET (scratch SR r46).
    ///
    /// This is the GPU VA of a zeroed 32-byte BO that acts as the kernel heap context
    /// placeholder for the HEAP_SET CS instruction. In the panthor/Mesa path this would
    /// be the kernel-opaque VA from `DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE`; for our
    /// bare-metal single-chunk approach we provide a zeroed BO so the HEAP_SET binding
    /// succeeds without requiring the kernel driver's heap-context allocator.
    ///
    /// Source: Mesa cs_builder.h `cs_heap_set(b, address)` — emits HEAP_SET with the
    ///   kernel heap context VA; called once at queue init before any tiler draw.
    pub heap_ctx_gpu_va: u64,
    /// GPU VA of the sync object (scratch SR r48).
    pub syncobj_gpu_va: u64,
    /// Framebuffer width in pixels (used to compute SCISSOR_BOX and BBOX_MAX).
    pub width: u16,
    /// Framebuffer height in pixels.
    pub height: u16,
    /// GPU VA of the per-subqueue context BO (CS reg pair r90:r91,
    /// panvk `PANVK_CS_REG_SUBQUEUE_CTX_START`). The tiler/fragment endpoints read
    /// iter_sb / syncobjs / oom_ctx through this; without it RUN_FULLSCREEN
    /// generates no geometry on silicon.
    pub subqueue_ctx_va: u64,
    /// GPU VA of the vertex POSITION Shader Program Descriptor (IDVS SR VERTEX_POS_SPD, r16).
    /// RUN_FULLSCREEN runs the IDVS pipeline; this shader emits the fullscreen-triangle
    /// clip-space positions from gl_VertexID. Without it the tiler bins nothing.
    pub vs_pos_spd_gpu_va: u64,
    /// GPU VA of the FRAGMENT Shader Program Descriptor (IDVS SR FRAGMENT_SPD, r20).
    /// panvk sets the FS in both the DCD `shader` field and FRAGMENT_SPD; we mirror that.
    pub fs_spd_gpu_va: u64,
    /// GPU VA of the LOCAL_STORAGE (thread storage) descriptor (IDVS SR TSD_0, r24).
    /// A shader cannot launch a thread without a valid thread-storage descriptor here, even
    /// with zero TLS. panvk's update_tls sets TSD_0 + the DCD thread_storage to this.
    pub tsd_gpu_va: u64,
    /// GPU VA of the Blend descriptor, OR'd with the blend count (IDVS SR BLEND_DESC, r50).
    /// RUN_IDVS reads the blend descriptor from this SR, not from a DCD pointer.
    pub blend_gpu_va: u64,
    /// GPU VA of the DEPTH_STENCIL descriptor (IDVS SR ZSD, r52).
    pub zsd_gpu_va: u64,
    /// DCD0 flag word (IDVS SR DCD0, r57) — pixel-kill / forward / front-face / scissor flags.
    pub dcd0: u32,
    /// DCD1 flag word (IDVS SR DCD1, r58).
    pub dcd1: u32,
    /// DCD2 flag word (IDVS SR DCD2, r38).
    pub dcd2: u32,
    /// Shader Resource Table register value = resource_table_va | res_count(4); RUN_IDVS
    /// dereferences VERTEX_SRT/FRAGMENT_SRT at dispatch — a null (0) SRT faults DATA_INVALID.
    pub srt_gpu_va: u64,
}

/// Assemble the tiler-backed RUN_FULLSCREEN command stream.
///
/// Emits the single-ring sequence that sets up IDVS staging registers for
/// RUN_FULLSCREEN (tiler pass), then re-loads FRAGMENT staging registers for
/// RUN_FRAGMENT (fragment pass), followed by a sync tail.
///
/// Register numbers are grounded against Mesa v10.xml and panvk_vX_cmd_draw.c:
///   r40  IDVS.TILER_CTX / FRAGMENT.FBD_POINTER (aliased)
///   r42  IDVS.SCISSOR_BOX (word0) / FRAGMENT.BBOX_MIN (aliased)
///   r43  IDVS.SCISSOR_BOX (word1) / FRAGMENT.BBOX_MAX (aliased)
///   r44  scratch DCD pointer (RUN_FULLSCREEN DCD field)
///   r46  scratch heap context register for HEAP_SET
///   r48  scratch syncobj GPU VA
///   r50  scratch sync increment value
///   r56  IDVS.TILER_FLAGS (PRIMITIVE_FLAGS word)
///
/// Sequence (HEAP_SET + VERTEX_TILER bracket restored 2026-06-27 — grounded in
/// `docs/superpowers/research/2026-06-27-mali-fw-heap-registration-grounding.md`: there is NO
/// FW heap-registration command; the FW learns the heap from the CS via HEAP_SET binding a
/// zeroed 32-byte context, and every tiler pass MUST be bracketed by vt_start/vt_end):
///   [0]  MOV    r90, subqueue_ctx_va    — panvk PANVK_CS_REG_SUBQUEUE_CTX_START (r90:r91)
///   [1]  MOV48  r46, heap_ctx_gpu_va    — load zeroed heap context VA for HEAP_SET
///   [2]  HEAP_SET r46                   — bind the heap context (panvk does this once at init)
///   [3]  MOV48  r40, tiler_ctx_gpu_va   — IDVS.TILER_CTX
///        ... full IDVS SR file (SRTs, SPDs, TSD, BLEND, ZSD, TILER_FLAGS=0x430008, DCD0/1/2,
///        depth clamps, GLOBAL_ATTR_OFFSET, INDEX/INSTANCE counts + offsets, SCISSOR_BOX) ...
///        the working RUN_IDVS recipe from the captured panvk reference trace.
///   [.]  SET_SB_ENTRY{ep=3, other=0}   — endpoint tasks signal SB slot 3 (cs_select_endpoint_sb)
///   [.]  HEAP_OPERATION VERTEX_TILER_STARTED — open the vertex/tiler render pass (cs_vt_start)
///   [.]  ENDPT  IDVS|tiler|fragment (0x0E) — RUN_IDVS is an IDVS task (needs IDVS+tiler)
///   [.]  RUN_IDVS(flags=0, malloc=0, frag_srt=1) — tiler pass (signals endpoint SB slot 3)
///   [12] FINISH_TILING                  — drain tiler (panvk flush_tiling emits this first)
///   [13] HEAP_OPERATION VERTEX_TILER_COMPLETED, DEFERRED(wait 1<<3, signal slot 1) — cs_vt_end
///   [14] WAIT   1<<1 (0x02)             — gate fragment on vt_end's DEFERRED_SYNC (slot 1)
///   [15] MOV48  r40, fbd_gpu_va|flags   — FRAGMENT.FBD_POINTER (re-load after tiler)
///   [16] MOV32  r42, 0                  — FRAGMENT.BBOX_MIN (minX=0, minY=0)
///   [17] MOV32  r43, (h-1)<<16|(w-1)   — FRAGMENT.BBOX_MAX
///   [18] RUN_FRAGMENT                   — fragment pass (signals endpoint SB slot 3)
///   [19] MOV48  r48, syncobj_gpu_va     — sync object address
///   [20] MOV48  r50, 1                  — sync increment value
///   [21] WAIT   1<<3 (0x08)             — fragment endpoint done (RT written)
///   [22] MOV32  r52, 0                  — flush_id (FLUSH_CACHE2 Latest Flush ID)
///   [23] FLUSH_CACHE2 L2=Clean,LSC=Clean — push RT+polygon-list to DRAM (signals SB slot 2)
///   [24] WAIT   1<<2 (0x04)             — flush complete before sync
///   [25] SYNC_ADD64 [r48], r50          — signal completion
///   [26] ERROR_BARRIER                  — completion fence + scoreboard flush
///
/// Faithful single-stream port of panvk's render-pass tail (PAN_ARCH<11): vertex/tiler does
/// FINISH_TILING then deferred vt_end signalling DEFERRED_SYNC; the fragment phase gates on
/// that signal (panvk uses a cross-subqueue SYNC_WAIT64 on the VT sync object — collapsed to a
/// same-stream WAIT here). Grounded: panvk_vX_cmd_draw.c flush_tiling / wait_finish_tiling.
/// Returns the number of u64 words written.
pub fn build_fullscreen_cs(p: &FullscreenCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);

    // [0] MOV r90:r91 ← subqueue context VA (panvk PANVK_CS_REG_SUBQUEUE_CTX_START) — the
    //     tiler/fragment endpoints read iter_sb/syncobjs/oom_ctx through this; without it
    //     RUN_FULLSCREEN generates no geometry.
    cb.mov(csf::SUBQUEUE_CTX_REG, p.subqueue_ctx_va);

    // ── HEAP_SET: bind the (zeroed) heap context before any tiler instruction ───
    // Grounded 2026-06-27 (mali-fw-heap-registration-grounding): there is NO firmware
    // command to register a tiler heap (neither panthor nor kbase issues one). The FW
    // learns the heap purely from the command stream — HEAP_SET binds a zeroed 32-byte
    // context that the FW self-initialises on first use. panvk emits cs_heap_set once at
    // subqueue init; a self-contained one-shot stream must emit it itself before any tiler
    // work. (#3's stall was HEAP_SET with no following vt_start, leaving the pass un-opened.)
    // [1] Load the zeroed heap context GPU VA into scratch register r46.
    cb.mov(SR_HEAP_CTX, p.heap_ctx_gpu_va);
    // [2] HEAP_SET r46: write the heap context VA into the CSF hardware heap register.
    cb.heap_set(SR_HEAP_CTX);

    // ── Tiler-phase staging registers ──────────────────────────────────────────
    // [3] IDVS.TILER_CTX (reg 40): pointer to the Tiler Context descriptor.
    //     Source: v10.xml `IDVS SR` enum TILER_CTX=40.
    cb.mov(IDVS_TILER_CTX_REG, p.tiler_ctx_gpu_va);

    // ── IDVS State Register file for a real RUN_IDVS triangle draw ──────────────
    // RUN_IDVS reads ALL draw state from the IDVS State Registers (NOT a DCD pointer): SRTs,
    // SPDs, TSD, TILER_CTX, BLEND, ZSD, TILER_FLAGS, DCD0/1/2, depth clamps, offsets, counts.
    // The order/values mirror the captured panvk reference trace (mali-panvk-trace).
    //   d0  VERTEX_SRT   = resource_table_va | res_count(4)
    //   d4  FRAGMENT_SRT = resource_table_va | res_count(4)
    //   RUN_IDVS dereferences both at dispatch — a null (0) SRT faults DATA_INVALID
    //   (unlike RUN_FULLSCREEN/meta which allows res_table=0). Both shaders share one
    //   resource table (resource-less shaders → entry[0]=driver set, rest zero).
    cb.mov(IDVS_VERTEX_SRT_REG, p.srt_gpu_va);
    cb.mov(IDVS_FRAGMENT_SRT_REG, p.srt_gpu_va);
    // FAU_0 (r8/r9) + FAU_2 (r12/r13) = 0 (no fast-access uniforms). panvk always sets these;
    // leaving them unset → garbage in the CS reg file → RUN_IDVS reads a bad FAU at dispatch →
    // DATA_INVALID. The ONLY draw-state register gap vs the panvk reference trace (2026-06-28).
    cb.mov32(IDVS_FAU_0_REG, 0);
    cb.mov32(IDVS_FAU_0_REG + 1, 0);
    cb.mov32(IDVS_FAU_2_REG, 0);
    cb.mov32(IDVS_FAU_2_REG + 1, 0);

    //   d16 VERTEX_POS_SPD  = fullscreen-triangle position shader (gl_VertexID → clip pos)
    //   d18 VERTEX_VARY_SPD = 0 (position-only clear: no secondary/varying shader)
    //   d20 FRAGMENT_SPD    = fullscreen_solid fragment shader
    cb.mov(IDVS_VERTEX_POS_SPD_REG, p.vs_pos_spd_gpu_va);
    cb.mov(IDVS_VERTEX_VARY_SPD_REG, 0);
    cb.mov(IDVS_FRAGMENT_SPD_REG, p.fs_spd_gpu_va);

    // r24 TSD_0 = LOCAL_STORAGE (thread storage) descriptor. Without a valid TSD a shader
    // cannot launch a thread (even with zero TLS) → no VS/FS runs → no geometry, no fault.
    cb.mov(IDVS_TSD_0_REG, p.tsd_gpu_va);

    //   d50 BLEND_DESC = blend descriptor VA | blend_count (caller pre-OR's the count)
    //   d52 ZSD        = depth/stencil descriptor VA
    cb.mov(IDVS_BLEND_DESC_REG, p.blend_gpu_va);
    cb.mov(IDVS_ZSD_REG, p.zsd_gpu_va);

    //   r56 TILER_FLAGS = 0x430008 (Draw mode=Triangles | low/high depth cull | unk) — the
    //       root-cause fix. RUN_FULLSCREEN with TILER_FLAGS=0 (Draw mode=None) binned nothing.
    cb.mov32(IDVS_TILER_FLAGS_REG, IDVS_TILER_FLAGS_TRIANGLES);

    //   r48 VARY_SIZE = 0
    cb.mov32(IDVS_VARY_SIZE_REG, 0);

    //   r57 DCD0 / r58 DCD1 / r38 DCD2 — fragment-stage flag words (match the trace).
    cb.mov32(IDVS_DCD0_REG, p.dcd0);
    cb.mov32(IDVS_DCD1_REG, p.dcd1);
    cb.mov32(IDVS_DCD2_REG, p.dcd2);

    //   r44 LOW_DEPTH_CLAMP = 0.0   r45 HIGH_DEPTH_CLAMP = 1.0 (0x3F800000)
    cb.mov32(IDVS_LOW_DEPTH_CLAMP_REG, 0);
    cb.mov32(IDVS_HIGH_DEPTH_CLAMP_REG, 0x3F80_0000);

    // ── SCISSOR_BOX (reg pair 42/43) + GLOBAL_ATTRIBUTE_OFFSET + counts + offsets ─
    // The 64-bit SCISSOR_BOX spans a consecutive register pair (42, 43); Mesa cs_move64_to
    // splits the immediate into two MOVE32s. Source: v10.xml `Scissor` struct.
    let w = (p.width.max(1) - 1) as u32;
    let h = (p.height.max(1) - 1) as u32;
    //   r32 GLOBAL_ATTRIBUTE_OFFSET = 0
    cb.mov32(IDVS_GLOBAL_ATTR_OFFSET_REG, 0);
    //   r33 INDEX_COUNT = 3 (one oversized triangle covers the viewport)
    //   r34 INSTANCE_COUNT = 1
    cb.mov32(IDVS_INDEX_COUNT_REG, 3);
    cb.mov32(IDVS_INSTANCE_COUNT_REG, 1);
    //   r35 INDEX_OFFSET / r36 VERTEX_OFFSET / r37 INSTANCE_OFFSET = 0
    cb.mov32(IDVS_INDEX_OFFSET_REG, 0);
    cb.mov32(IDVS_VERTEX_OFFSET_REG, 0);
    cb.mov32(IDVS_INSTANCE_OFFSET_REG, 0);
    //   r42 SCISSOR_BOX word0: MinX=0 | MinY=0   r43 word1: MaxX | MaxY<<16
    cb.mov32(IDVS_SCISSOR_BOX_REG, 0u32);
    cb.mov32(IDVS_SCISSOR_BOX_REG + 1, w | (h << 16));

    // ── Select the endpoint scoreboard entry ────────────────────────────────────
    // [8] SET_SB_ENTRY{endpoint=3, other=0}: RUN_FULLSCREEN / FINISH_TILING / RUN_FRAGMENT
    //     are "endpoint tasks" that signal whichever scoreboard slot SET_SB_ENTRY selects.
    //     A fresh CS has NO defined endpoint entry, so a WAIT would hang on a slot nothing
    //     signals (HW 2026-06-27 #7: WAIT 0xFF after FINISH_TILING hung at extract=0x78).
    //     endpoint=SB_ITER(0)=3, other=SB_LS=0 (panvk_cmd_buffer.h). Source: cs_builder.h
    //     cs_select_endpoint_sb (PAN_ARCH=10 → cs_set_scoreboard_entry(ep, ls_sb_slot)).
    cb.set_sb_entry(csf::ENDPOINT_SB_SLOT, csf::LS_SB_SLOT);

    // ── Open the vertex/tiler render pass on the bound heap ─────────────────────
    // [9] HEAP_OPERATION VERTEX_TILER_STARTED (cs_vt_start). panvk emits this at the end of
    //     get_tiler_desc, before the tiler run. Without it the FW's per-pass heap state is
    //     never opened and the tiler faults CS_CONFIG_FAULT (0x40). Source: cs_builder.h
    //     cs_vt_start(b, cs_now()); arch-10 encoding = (0x31<<56).
    cb.vt_start();

    // ── Endpoint + tiler pass ──────────────────────────────────────────────────
    // [10] REQ_RESOURCE (ENDPT): IDVS(bit3)|Tiler(bit2)|Fragment(bit1) = 0x0E.
    //     RUN_FULLSCREEN is an IDVS task → needs IDVS|Tiler (panvk VERTEX_TILER queue holds
    //     CS_IDVS_RES|CS_TILER_RES). Prior 0x06 omitted IDVS → RUN_FULLSCREEN parked,
    //     CSG_EP_CURRENT=0, bins nothing, no fault. Fragment(bit1) kept for RUN_FRAGMENT.
    cb.endpt_idvs_tiler_fragment();

    // [11] RUN_IDVS: execute the index-driven draw. All draw state comes from the IDVS SR file
    //      set above (no DCD pointer). flags_override=0, malloc_enable=TRUE, frag_srt_select=true
    //      (frag_srt1). The panvk reference passes malloc_enable=true (FW-managed tiler-heap
    //      growth) — we previously passed false; that was the last RUN_IDVS-encoding deviation
    //      vs the trace (the descriptors already match). Source: panvk_vX_cmd_draw.c
    //      cs_trace_run_idvs(... flags_override, /*malloc_enable*/ true, ...); v10 CS RUN_IDVS.
    cb.run_idvs(0, true, true);

    // [12] FINISH_TILING: drain the tiler pass. panvk `flush_tiling` emits this FIRST
    //      (before vt_end). v10.xml CS FINISH_TILING opcode=0x09; csf.rs finish_tiling().
    cb.finish_tiling();

    // [13] HEAP_OPERATION VERTEX_TILER_COMPLETED — DEFERRED (panvk flush_tiling, PAN_ARCH<11):
    //      cs_vt_end(b, cs_defer(SB_WAIT_ITER(0), SB_ID(DEFERRED_SYNC))). It waits on the tiler
    //      endpoint slot (1<<3) to drain, then signals DEFERRED_SYNC (slot 1). Emitting vt_end
    //      AFTER finish_tiling (was reversed pre-#8) + as a deferred wait is the grounded order;
    //      the prior `vt_end (cs_now) then finish_tiling` + bare WAIT(slot3) hung at the tiler.
    cb.vt_end_deferred(1u16 << csf::ENDPOINT_SB_SLOT, csf::DEFERRED_SYNC_SB_SLOT);

    // [14] WAIT DEFERRED_SYNC (slot 1 = 0x02): gate the fragment on vt_end completing — the
    //      single-stream equivalent of panvk's cross-subqueue SYNC_WAIT64 on the vertex/tiler
    //      sync object (wait_finish_tiling). vt_end signals slot 1 once the tiler slot drained.
    cb.wait(1u16 << csf::DEFERRED_SYNC_SB_SLOT);

    // ── Fragment-phase staging registers ──────────────────────────────────────
    // [15] FRAGMENT.FBD_POINTER (reg 40): GPU VA of the FRAMEBUFFER descriptor.
    //      Re-uses the same physical register as IDVS.TILER_CTX (both = 40); written after the
    //      tiler gate to override the tiler_ctx value. v10.xml FRAGMENT SR FBD_POINTER=40.
    cb.mov(SR_FBD_POINTER, p.fbd_gpu_va | FBD_POINTER_FLAGS_1RT);

    // [16] FRAGMENT.BBOX_MIN (reg 42): packed (minY<<16)|minX = 0 for full-frame.
    cb.mov32(SR_BBOX_MIN, 0);

    // [17] FRAGMENT.BBOX_MAX (reg 43): packed (maxY<<16)|maxX = (h-1)<<16|(w-1).
    let bbox_max = (h << 16) | w;
    cb.mov32(SR_BBOX_MAX, bbox_max);

    // [18] RUN_FRAGMENT: launch the fragment pass (signals endpoint slot 3).
    //      Source: v10.xml opcode=0x07; csf.rs run_fragment().
    cb.run_fragment();

    // ── Cache flush + sync tail ─────────────────────────────────────────────────
    // [19] MOV48 r48 ← syncobj_gpu_va
    cb.mov(SR_SYNC_ADDR, p.syncobj_gpu_va);
    // [20] MOV48 r50 ← 1 (increment value)
    cb.mov(SR_SYNC_VAL, 1);
    // [21] WAIT slot 3 — fragment endpoint done (RT written to the tile buffer + RT store).
    cb.wait(1u16 << csf::ENDPOINT_SB_SLOT);
    // [22] MOV32 r52 ← 0 — flush_id (FLUSH_CACHE2 Latest Flush ID register; 0 forces a flush).
    cb.mov32(SR_FLUSH_ID, 0);
    // [23] FLUSH_CACHE2(L2=Clean, LSC=Clean): push RT + polygon-list writes out of the GPU L2 to
    //      DRAM so the VOP2 scanout at 0xE0000000 sees the cleared color. Mirrors panvk
    //      cs_flush_caches(CLEAN, CLEAN, NONE, ...). Always async → signals SB slot 2 (DEFERRED_FLUSH).
    cb.flush_cache2(1, 1, SR_FLUSH_ID, 2);
    // [24] WAIT slot 2 — flush complete before signalling the host syncobj.
    cb.wait(1u16 << 2);
    // [25] SYNC_ADD64 [r48], r50 — atomically signal completion
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    // [26] ERROR_BARRIER — completion fence + scoreboard flush
    cb.error_barrier();

    cb.len()
}

/// Parameters for the VERTEX_TILER subqueue command stream (panvk-faithful RUN_IDVS pass).
///
/// Carries the full IDVS State Register file (identical to `FullscreenCs`'s tiler-phase
/// fields) — the VT subqueue runs the SAME proven `RUN_IDVS` draw as `build_fullscreen_cs`,
/// then hands off to the FRAGMENT subqueue via `SYNC_ADD64 +1` on `syncobjs[VT]`.
pub struct VtCs {
    /// subqueue-context BO VA → loaded into r90:r91
    pub vt_ctx_va: u64,
    /// zeroed heap context for HEAP_SET (FW self-initialises; panthor only zeroes it)
    pub heap_set_ctx_va: u64,
    /// CPU-packed TilerContext descriptor (IDVS.TILER_CTX, reg 40)
    pub tiler_ctx_va: u64,
    /// VS position SPD (IDVS.VERTEX_POS_SPD, reg 16)
    pub vs_pos_spd_gpu_va: u64,
    /// FS SPD (IDVS.FRAGMENT_SPD, reg 20)
    pub fs_spd_gpu_va: u64,
    /// LOCAL_STORAGE / thread-storage descriptor (IDVS.TSD_0, reg 24)
    pub tsd_gpu_va: u64,
    /// BLEND descriptor VA | blend_count (IDVS.BLEND_DESC, reg 50)
    pub blend_gpu_va: u64,
    /// DEPTH_STENCIL descriptor VA (IDVS.ZSD, reg 52)
    pub zsd_gpu_va: u64,
    /// Shader resource table VA | res_count (IDVS.SRT_0 + SRT_2, regs 0/4)
    pub srt_gpu_va: u64,
    /// DCD0/1/2 flag words (IDVS regs 57/58/38)
    pub dcd0: u32,
    pub dcd1: u32,
    pub dcd2: u32,
    /// sync-object array — VT slot 0 (this subqueue SIGNALS it after the tiler drains)
    pub syncobjs_vt_va: u64,
    pub width: u16,
    pub height: u16,
}

/// Build the VERTEX_TILER CS: panvk root preamble (subqueue-ctx reg + SET_SB_ENTRY + HEAP_SET)
/// then the tiler pass (RUN_FULLSCREEN + FINISH_TILING bracketed by vt_start/vt_end) then
/// SYNC_ADD64 +1 to syncobjs[VT=slot0] to hand off to the FRAGMENT subqueue.
///
/// Register usage (grounded against Mesa v10.xml + panvk cs_builder.h, identical to
/// `build_fullscreen_cs` for the tiler-phase registers):
///   r90:r91  PANVK_CS_REG_SUBQUEUE_CTX_START — subqueue context VA
///   r46      scratch heap context register for HEAP_SET
///   r40      IDVS.TILER_CTX
///   r56      IDVS.TILER_FLAGS (PRIMITIVE_FLAGS = 0 for fullscreen)
///   r42/r43  IDVS.SCISSOR_BOX (word0 / word1)
///   r44      scratch DCD pointer (RUN_FULLSCREEN DCD field)
///   r48/r50  scratch syncobj addr / increment value
///
/// Returns the number of u64 words written.
pub fn build_vt_cs(p: &VtCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);
    let w = (p.width.max(1) - 1) as u32;
    let h = (p.height.max(1) - 1) as u32;

    // ── Root preamble ──
    cb.mov(csf::SUBQUEUE_CTX_REG, p.vt_ctx_va); // r90:r91 = subqueue context
    cb.mov(SR_HEAP_CTX, p.heap_set_ctx_va); // r46 = zeroed heap context VA
    cb.heap_set(SR_HEAP_CTX); // bind heap context

    // ── Full IDVS State Register file (identical to build_fullscreen_cs:253-323) ──
    cb.mov(IDVS_TILER_CTX_REG, p.tiler_ctx_va);
    cb.mov(IDVS_VERTEX_SRT_REG, p.srt_gpu_va);
    cb.mov(IDVS_FRAGMENT_SRT_REG, p.srt_gpu_va);
    cb.mov32(IDVS_FAU_0_REG, 0);
    cb.mov32(IDVS_FAU_0_REG + 1, 0);
    cb.mov32(IDVS_FAU_2_REG, 0);
    cb.mov32(IDVS_FAU_2_REG + 1, 0);
    cb.mov(IDVS_VERTEX_POS_SPD_REG, p.vs_pos_spd_gpu_va);
    cb.mov(IDVS_VERTEX_VARY_SPD_REG, 0);
    cb.mov(IDVS_FRAGMENT_SPD_REG, p.fs_spd_gpu_va);
    cb.mov(IDVS_TSD_0_REG, p.tsd_gpu_va);
    cb.mov(IDVS_BLEND_DESC_REG, p.blend_gpu_va);
    cb.mov(IDVS_ZSD_REG, p.zsd_gpu_va);
    cb.mov32(IDVS_TILER_FLAGS_REG, IDVS_TILER_FLAGS_TRIANGLES); // r56 = 0x430008 (Triangles)
    cb.mov32(IDVS_VARY_SIZE_REG, 0);
    cb.mov32(IDVS_DCD0_REG, p.dcd0);
    cb.mov32(IDVS_DCD1_REG, p.dcd1);
    cb.mov32(IDVS_DCD2_REG, p.dcd2);
    cb.mov32(IDVS_LOW_DEPTH_CLAMP_REG, 0);
    cb.mov32(IDVS_HIGH_DEPTH_CLAMP_REG, 0x3F80_0000);
    cb.mov32(IDVS_GLOBAL_ATTR_OFFSET_REG, 0);
    cb.mov32(IDVS_INDEX_COUNT_REG, 3);
    cb.mov32(IDVS_INSTANCE_COUNT_REG, 1);
    cb.mov32(IDVS_INDEX_OFFSET_REG, 0);
    cb.mov32(IDVS_VERTEX_OFFSET_REG, 0);
    cb.mov32(IDVS_INSTANCE_OFFSET_REG, 0);
    cb.mov32(IDVS_SCISSOR_BOX_REG, 0u32);
    cb.mov32(IDVS_SCISSOR_BOX_REG + 1, w | (h << 16));

    // ── Tiler pass ──
    cb.set_sb_entry(csf::ENDPOINT_SB_SLOT, csf::LS_SB_SLOT);
    cb.vt_start(); // VERTEX_TILER_STARTED
    cb.endpt_idvs_tiler(); // ENDPT IDVS|tiler 0x0C — NO fragment (fragment is a separate pass)
    cb.run_idvs(0, true, true); // flags=0, malloc_enable=true, frag_srt_select=true
    cb.finish_tiling();
    // DEFERRED vt_end: wait the tiler endpoint slot (1<<3) to drain, then signal DEFERRED_SYNC.
    cb.vt_end_deferred(1u16 << csf::ENDPOINT_SB_SLOT, csf::DEFERRED_SYNC_SB_SLOT);

    // ── Hand off to FRAGMENT: wait the tiler drain, then SYNC_ADD64 +1 → syncobjs[VT] ──
    // The wait gates the cross-queue signal on the tiler ACTUALLY draining (vt_end's
    // DEFERRED_SYNC), so FRAG's SYNC_WAIT64 only unblocks once the polygon list is complete.
    cb.wait(1u16 << csf::DEFERRED_SYNC_SB_SLOT);
    cb.mov(SR_SYNC_ADDR, p.syncobjs_vt_va); // r48 = VT syncobj addr
    cb.mov(SR_SYNC_VAL, 1); // r50 = 1
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL); // signal VT syncobj; FRAG unblocks

    cb.len()
}

/// Parameters for the FRAGMENT subqueue command stream (panvk-faithful).
pub struct FragCs {
    /// subqueue-context BO VA → r90:r91
    pub frag_ctx_va: u64,
    /// zeroed heap context for HEAP_SET
    pub heap_set_ctx_va: u64,
    /// FRAMEBUFFER+RT descriptor
    pub fbd_va: u64,
    /// VT slot 0 sync object — FRAG waits on this
    pub vt_syncobj_va: u64,
    /// FRAG slot 1 sync object — FRAG signals this (host waits)
    pub frag_syncobj_va: u64,
    pub width: u16,
    pub height: u16,
}

/// FRAGMENT CS: root preamble (subqueue-ctx reg + SET_SB_ENTRY + HEAP_SET), then SYNC_WAIT64
/// (GREATER, ref=0) on the VT sync object (waits for the tiler to finish), then the fragment
/// pass (FBD/BBOX + ENDPT fragment + RUN_FRAGMENT), then FLUSH_CACHE2 (push RT to DRAM), then
/// SYNC_ADD64 +1 to the FRAG sync object (host completion), then ERROR_BARRIER.
///
/// Register usage (grounded against Mesa v10.xml + panvk cs_builder.h):
///   r90:r91  PANVK_CS_REG_SUBQUEUE_CTX_START — subqueue context VA
///   r46      scratch heap context register for HEAP_SET
///   r48/r50  scratch syncobj addr / value (also reused for SYNC_WAIT64 base/ref)
///   r40      FRAGMENT.FBD_POINTER
///   r42/r43  FRAGMENT.BBOX_MIN / BBOX_MAX
///   r52      FLUSH_CACHE2 flush id
///
/// Returns the number of u64 words written.
pub fn build_frag_cs(p: &FragCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);
    let w = (p.width.max(1) - 1) as u32;
    let h = (p.height.max(1) - 1) as u32;

    // ── Root preamble ──
    // [0] MOVE48 r90:r91 ← subqueue context VA (<4 GiB → r91 stays 0).
    cb.mov(csf::SUBQUEUE_CTX_REG, p.frag_ctx_va);
    // [1] SET_SB_ENTRY{endpoint=SB_ITER(0)=3, other=LS=0}.
    cb.set_sb_entry(csf::ENDPOINT_SB_SLOT, csf::LS_SB_SLOT);
    // [2] MOVE48 r46 ← zeroed heap context VA. [3] HEAP_SET r46.
    cb.mov(SR_HEAP_CTX, p.heap_set_ctx_va);
    cb.heap_set(SR_HEAP_CTX);

    // ── Wait for VT (tiler) to signal: SYNC_WAIT64(GREATER, ref=0) on VT slot 0 ──
    // [4] MOVE48 r48 ← VT sync addr. [5] MOVE48 r50 ← ref value 0 (seqno>0 after VT add).
    cb.mov(SR_SYNC_ADDR, p.vt_syncobj_va);
    cb.mov(SR_SYNC_VAL, 0);
    // [6] SYNC_WAIT64 [r48] GREATER r50 — block until VT seqno > 0.
    cb.sync_wait64(SR_SYNC_ADDR, SR_SYNC_VAL);

    // ── Fragment pass ──
    // [7] MOVE48 r40 ← FBD pointer | flags. [8] BBOX_MIN=0. [9] BBOX_MAX=(h<<16)|w.
    cb.mov(SR_FBD_POINTER, p.fbd_va | FBD_POINTER_FLAGS_1RT);
    cb.mov32(SR_BBOX_MIN, 0);
    cb.mov32(SR_BBOX_MAX, (h << 16) | w);
    // [10] ENDPT fragment (Fragment=bit1=0x02). [11] RUN_FRAGMENT.
    cb.endpt_fragment();
    cb.run_fragment();

    // ── Flush RT → DRAM ──
    // [12] MOVE32 r52 ← 0 (flush id). [13] FLUSH_CACHE2(L2=Clean, LSC=Clean) → SB slot 2.
    cb.mov32(SR_FLUSH_ID, 0);
    cb.flush_cache2(1, 1, SR_FLUSH_ID, 2);
    // [14] WAIT slot 2 — flush complete before signalling.
    cb.wait(1u16 << 2);

    // ── Completion: SYNC_ADD64 +1 → FRAG slot 1 (host polls this) ──
    // [15] MOVE48 r48 ← FRAG sync addr. [16] MOVE48 r50 ← 1.
    cb.mov(SR_SYNC_ADDR, p.frag_syncobj_va);
    cb.mov(SR_SYNC_VAL, 1);
    // [17] SYNC_ADD64 [r48], r50. [18] ERROR_BARRIER.
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    cb.error_barrier();

    cb.len()
}

/// Assemble the clear-only command stream. Returns the number of u64 words.
///
/// Sequence per panthor_sched.c (panthor does NOT emit ENDPT — endpoint binding
/// is done at CSG configuration time via endpoint_req; ENDPT is Mesa/panvk only):
///   [0] MOV48  r40, fbd_gpu_va       — FBD pointer (reg 40 = 0x28)
///   [1] MOV32  r42, 0                — bbox_min (miny<<16|minx = 0)
///   [2] MOV32  r43, (h-1)<<16|(w-1) — bbox_max
///   [3] ENDPT  fragment              — enable fragment endpoint (0x2200000000000002; fragment=bit1)
///   [4] RUN_FRAGMENT                 — launch clear pass
///   [5] MOV48  r48, syncobj_gpu_va   — sync object address
///   [6] MOV48  r50, #1               — increment value
///   [7] WAIT   0xFF                  — wait all 8 scoreboards (v10 max)
///   [8] SYNC_ADD64 [r48], r50        — signal completion
///   [9] ERROR_BARRIER                — fence + scoreboard flush
/// Words [10..15] are zeroed (NOP padding to 128-byte cache line).
/// ENDPT required per icecream95 CSF ISA: "If a CS tries to execute a disallowed job type,
/// it will hang." HW-confirmed 2026-06-24: RUN_FRAGMENT at ring[3] (no ENDPT) stalls forever
/// even with SHADER_READY=0x50005. ENDPT added at ring[3].
pub fn build_clear_cs(p: &ClearCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);
    // r40 encodes a `Framebuffer pointer` (v10.xml): low 6 bits are flags (Type=1 etc.),
    // bits[63:6] = gpu_va>>6. Since gpu_va is 64-byte aligned (low 6 bits=0), we just OR flags.
    cb.mov(SR_FBD_POINTER, p.fbd_gpu_va | FBD_POINTER_FLAGS_1RT);
    cb.mov32(SR_BBOX_MIN, 0);
    let w = (p.width.max(1) - 1) as u32;
    let h = (p.height.max(1) - 1) as u32;
    cb.mov32(SR_BBOX_MAX, (h << 16) | w);
    // ENDPT must appear before RUN_FRAGMENT: enables the fragment endpoint.
    // REQ_RESOURCE (opcode 0x22) bits, per Mesa decode.c + icecream95 interpret.py:
    // compute=bit0, fragment=bit1, tiler=bit2, idvs=bit3. A clear-only RUN_FRAGMENT
    // needs only fragment (modes=0x02); requesting tiler with no tiler heap faults.
    cb.endpt_fragment();
    cb.run_fragment();
    // Do not emit FINISH_FRAGMENT in this no-tiler/no-heap clear-only stream.
    // HW-confirmed on RK3588/G610: FINISH_FRAGMENT opcode 0x0B faults immediately
    // at QIF_OUT_EXTRACT=0x28 with CS_FATAL=0x0B49 after RUN_FRAGMENT. Mesa uses
    // FINISH_FRAGMENT as part of a real fragment/tiler workflow with heap chunk
    // bookkeeping; this diagnostic path has no tiler heap chunks to finish.
    cb.mov(SR_SYNC_ADDR, p.syncobj_gpu_va);
    cb.mov(SR_SYNC_VAL, 1);
    // v10 has CS_MAX_SB_COUNT=8 — mask field is 8 bits at [23:16]. 0xFF = all scoreboards.
    // HW-FATAL: 0xFFFF overflows into reserved bits → CS_FATAL_CALL_STACK_UNDERFLOW (0x349).
    cb.wait(0x00FF);
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    cb.error_barrier();
    cb.len()
}

/// Compute FB-fill kernel blob stem (assets/mali/shaders/fb_fill_cs.valhallblob). Each thread
/// writes the clear colour to one RT pixel: addr = RT_base + global_id*4 (r60 = GLOBAL_ID_0).
pub const FB_FILL_COMPUTE_SHADER_NAME: &str = "fb_fill_cs";

/// Per-workgroup thread dimensions for the compute FB-fill dispatch. 256 threads (X) × 1 × 1.
pub const COMPUTE_FB_FILL_WG_X: u32 = 256;

/// Pack the COMPUTE SR `WG_SIZE` register (mali_compute_size_workgroup):
///   (wg_x-1) | (wg_y-1)<<10 | (wg_z-1)<<20 | allow_merge<<31.
/// allow_merge=0 (each workgroup is distinct). Source: Mesa v10.xml `Compute Size Workgroup`.
pub fn compute_wg_size_packed(wg_x: u32, wg_y: u32, wg_z: u32) -> u32 {
    (wg_x.max(1) - 1) | ((wg_y.max(1) - 1) << 10) | ((wg_z.max(1) - 1) << 20)
}

/// Sentinel immediates baked into fb_rect_cs.valhallblob, patched per fill call:
/// [base' lo, row_pixels, width, scratch lo, color, height]. Each is a unique 4-byte LE value.
pub const RECT_PARAM_SENTINELS: [u32; 6] = [
    0xBBBB_0000,
    0xCCCC_0000,
    0xDDDD_0000,
    0xEEEE_0000,
    0xAAAA_0000,
    0x9999_0000,
];

/// Replace each sentinel's single 4-byte little-endian occurrence in `blob` with the runtime
/// value. Returns false (patches nothing) if ANY sentinel is missing or appears more than once —
/// the caller must not submit a half-patched shader. Order matches [`RECT_PARAM_SENTINELS`]:
/// base_lo, row_pixels, width, scratch_lo, color, height. (`row_pixels` = framebuffer stride in
/// PIXELS = stride_bytes/4; the shader computes the linear word index py*row_pixels + px and
/// masks writes to px<width AND py<height.)
pub fn patch_rect_params(
    blob: &mut [u8],
    base_lo: u32,
    row_pixels: u32,
    width: u32,
    scratch_lo: u32,
    color: u32,
    height: u32,
) -> bool {
    patch_sentinels(
        blob,
        &RECT_PARAM_SENTINELS,
        &[base_lo, row_pixels, width, scratch_lo, color, height],
    )
}

/// Generic shader-param patcher: for each `sentinels[k]`, replace its single 4-byte little-endian
/// occurrence in `blob` with `vals[k]`. Returns false (patches nothing) if `sentinels.len() !=
/// vals.len()` or ANY sentinel is missing or appears more than once — the caller must not submit a
/// half-patched shader. Used by both the rect-fill and blit paths.
pub fn patch_sentinels(blob: &mut [u8], sentinels: &[u32], vals: &[u32]) -> bool {
    if sentinels.len() != vals.len() {
        return false;
    }
    // First pass: locate each sentinel's unique offset; bail if any is absent/duplicated.
    let mut offsets = [0usize; 16];
    if sentinels.len() > offsets.len() {
        return false;
    }
    for (k, &sent) in sentinels.iter().enumerate() {
        let le = sent.to_le_bytes();
        let mut found: Option<usize> = None;
        let mut i = 0;
        while i + 4 <= blob.len() {
            if blob[i..i + 4] == le {
                if found.is_some() {
                    return false; // duplicate sentinel — ambiguous
                }
                found = Some(i);
            }
            i += 1;
        }
        match found {
            Some(o) => offsets[k] = o,
            None => return false,
        }
    }
    // Second pass: write the real values.
    for (k, &v) in vals.iter().enumerate() {
        blob[offsets[k]..offsets[k] + 4].copy_from_slice(&v.to_le_bytes());
    }
    true
}

/// Sentinel immediates baked into fb_blit_cs.valhallblob, patched per blit call: [src_base lo,
/// src_row_pixels, dst_base' lo, dst_row_pixels, dst_w, dst_h, scratch lo, x_ratio, y_ratio].
pub const BLIT_PARAM_SENTINELS: [u32; 9] = [
    0xB177_0000,
    0xB171_0000,
    0xB172_0000,
    0xB173_0000,
    0xB174_0000,
    0xB175_0000,
    0xB176_0000,
    0xB178_0000,
    0xB179_0000,
];

/// Patch the 9 fb_blit_cs params (order matches [`BLIT_PARAM_SENTINELS`]). `x_ratio`/`y_ratio` are
/// 16.16 fixed-point source-step per dest pixel = (src_dim<<16)/dst_dim (0x10000 = 1:1).
#[allow(clippy::too_many_arguments)]
pub fn patch_blit_params(
    blob: &mut [u8],
    src_base_lo: u32,
    src_row_pixels: u32,
    dst_base_lo: u32,
    dst_row_pixels: u32,
    dst_w: u32,
    dst_h: u32,
    scratch_lo: u32,
    x_ratio: u32,
    y_ratio: u32,
) -> bool {
    patch_sentinels(
        blob,
        &BLIT_PARAM_SENTINELS,
        &[
            src_base_lo,
            src_row_pixels,
            dst_base_lo,
            dst_row_pixels,
            dst_w,
            dst_h,
            scratch_lo,
            x_ratio,
            y_ratio,
        ],
    )
}

/// Sentinels for fb_blit4_cs (wide 1:1 scalar-4x blit): [src_base lo, src_row_pixels, dst_base' lo,
/// dst_row_pixels, w4 (= dst_w/4 = group-of-4 columns), h, scratch lo]. Strides are in PIXELS (the
/// scalar-4x kernel addresses via word index + SHADDX shift:2, like fb_blit_cs — NOT byte strides;
/// the abandoned i128 kernel used byte strides).
pub const BLIT4_PARAM_SENTINELS: [u32; 7] = [
    0xB4B7_0000,
    0xB4B1_0000,
    0xB4B2_0000,
    0xB4B3_0000,
    0xB4B4_0000,
    0xB4B5_0000,
    0xB4B6_0000,
];

/// Patch the 7 fb_blit4_cs params (order matches [`BLIT4_PARAM_SENTINELS`]). Strides are in PIXELS;
/// `w4` = dst_w/4 (each thread copies 4 consecutive px via 4x scalar i32). 1:1 only (no scaling).
#[allow(clippy::too_many_arguments)]
pub fn patch_blit4_params(
    blob: &mut [u8],
    src_base_lo: u32,
    src_row_pixels: u32,
    dst_base_lo: u32,
    dst_row_pixels: u32,
    w4: u32,
    h: u32,
    scratch_lo: u32,
) -> bool {
    patch_sentinels(
        blob,
        &BLIT4_PARAM_SENTINELS,
        &[
            src_base_lo,
            src_row_pixels,
            dst_base_lo,
            dst_row_pixels,
            w4,
            h,
            scratch_lo,
        ],
    )
}

/// Parameters for the tiler-free compute FB-fill command stream.
#[derive(Copy, Clone, Debug)]
pub struct ComputeClearCs {
    /// subqueue-context BO VA → r90:r91 (PANVK_CS_REG_SUBQUEUE_CTX_START).
    pub subqueue_ctx_va: u64,
    /// compute SHADER_PROGRAM descriptor VA → COMPUTE SR SPD_0 (r16).
    pub spd_va: u64,
    /// LOCAL_STORAGE descriptor VA → COMPUTE SR TSD_0 (r24).
    pub tsd_va: u64,
    /// Shader resource table VA | res_count → COMPUTE SR SRT_0 (r0).
    pub srt_va: u64,
    /// Completion syncobj VA — host polls this; SYNC_ADD64 +1 signals it.
    pub sync_va: u64,
    /// WG_SIZE packed value (see [`compute_wg_size_packed`]).
    pub wg_size_packed: u32,
    /// JOB_SIZE_X — workgroup COUNT along X (total wg; Y=Z=1 for a 1D dispatch).
    pub job_size_x: u32,
    /// RUN_COMPUTE task increment (workgroups per task; HW clamps the last task to JOB_SIZE_X,
    /// so any value in [1, JOB_SIZE_X] dispatches all workgroups — it is a scheduling hint).
    pub task_increment: u32,
}

/// Assemble the tiler-free compute FB-fill command stream (RUN_COMPUTE).
///
/// Sidesteps the (blocked) tiler entirely: a compute dispatch writes the clear colour directly to
/// RT memory. Mirrors the proven preamble/sync-tail shape of `build_frag_cs`/`build_clear_cs`,
/// substituting the COMPUTE SR file + ENDPT compute + RUN_COMPUTE for the fragment machinery.
///
/// Register usage (grounded against Mesa v10.xml `COMPUTE SR` + cs_builder.h `cs_run_compute`):
///   r90:r91  PANVK_CS_REG_SUBQUEUE_CTX_START — subqueue context VA
///   r0       SRT_0   r8:r9 FAU_0   r16 SPD_0   r24 TSD_0
///   r32 GLOBAL_ATTRIBUTE_OFFSET  r33 WG_SIZE  r34/35/36 JOB_OFFSET  r37/38/39 JOB_SIZE
///   r48/r50  scratch syncobj addr / value     r52 FLUSH_CACHE2 flush id
///
/// Sequence:
///   [0]  MOV    r90, subqueue_ctx_va         — subqueue context
///   [1]  SET_SB_ENTRY{ep=3, other=0}         — endpoint task signals SB slot 3
///        (no HEAP_SET — compute has no tiler heap)
///   [.]  MOV    SPD_0/TSD_0/SRT_0; MOV32 FAU_0=0, GLOBAL_ATTR=0, WG_SIZE, JOB_OFFSET=0, JOB_SIZE
///   [.]  ENDPT  compute (0x01)
///   [.]  RUN_COMPUTE(task_increment, X, 0,0,0,0)
///   [.]  WAIT   0x00FF                        — drain compute endpoint (dispatch complete)
///   [.]  MOV32  r52, 0; FLUSH_CACHE2(L2=Clean, LSC=Clean) → slot 2 (push STOREs to DRAM)
///   [.]  WAIT   1<<2                          — flush complete
///   [.]  MOV    r48, sync_va; MOV r50, 1; SYNC_ADD64 [r48], r50; ERROR_BARRIER
///
/// Returns the number of u64 words written.
pub fn build_compute_clear_cs(p: &ComputeClearCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);

    // ── Root preamble ──
    // [0] MOVE48 r90:r91 ← subqueue context VA.
    cb.mov(csf::SUBQUEUE_CTX_REG, p.subqueue_ctx_va);
    // [1] SET_SB_ENTRY{endpoint=SB_ITER(0)=3, other=LS=0}: RUN_COMPUTE is an endpoint task that
    //     signals the selected slot; a fresh CS has no defined entry so a later WAIT would hang.
    cb.set_sb_entry(csf::ENDPOINT_SB_SLOT, csf::LS_SB_SLOT);
    // NOTE: no HEAP_SET — compute has no tiler/polygon-list heap (build_clear_cs likewise omits
    // it for the no-tiler fragment clear). Binding a heap is only needed for tiler passes.

    // ── COMPUTE State Register file ──
    cb.mov(COMPUTE_SPD_0_REG, p.spd_va);
    cb.mov(COMPUTE_TSD_0_REG, p.tsd_va);
    // SRT_0 = resource table | res_count. RUN_IDVS faulted DATA_INVALID on a null SRT; provide a
    // zeroed empty table for the resource-less compute shader (belt-and-suspenders).
    cb.mov(COMPUTE_SRT_0_REG, p.srt_va);
    // FAU_0 (r8:r9) = 0 — no fast-access uniforms (the shader hardcodes RT base + colour).
    cb.mov32(COMPUTE_FAU_0_REG, 0);
    cb.mov32(COMPUTE_FAU_0_REG + 1, 0);
    // GLOBAL_ATTRIBUTE_OFFSET (r32) = 0.
    cb.mov32(COMPUTE_GLOBAL_ATTR_OFFSET_REG, 0);
    // WG_SIZE (r33) = packed per-workgroup thread dims (256,1,1 → 255).
    cb.mov32(COMPUTE_WG_SIZE_REG, p.wg_size_packed);
    // JOB_OFFSET_{X,Y,Z} (r34/35/36) = 0 (dispatch starts at workgroup 0).
    cb.mov32(COMPUTE_JOB_OFFSET_X_REG, 0);
    cb.mov32(COMPUTE_JOB_OFFSET_Y_REG, 0);
    cb.mov32(COMPUTE_JOB_OFFSET_Z_REG, 0);
    // JOB_SIZE_{X,Y,Z} (r37/38/39) = workgroup count (job_size_x, 1, 1 → 1D dispatch).
    cb.mov32(COMPUTE_JOB_SIZE_X_REG, p.job_size_x);
    cb.mov32(COMPUTE_JOB_SIZE_Y_REG, 1);
    cb.mov32(COMPUTE_JOB_SIZE_Z_REG, 1);

    // ── Dispatch ──
    // ENDPT compute (Compute=bit0=0x01), then RUN_COMPUTE(task_increment, X, sel=0,0,0,0).
    cb.endpt_compute();
    cb.run_compute(p.task_increment, 0 /* MALI_TASK_AXIS_X */, 0, 0, 0, 0);
    // WAIT all scoreboards (0xFF) — drain the compute endpoint slot (RUN_COMPUTE done). Unused
    // slots are already at 0 so this blocks only on slot 3. (0xFFFF would overflow → CS_FATAL.)
    cb.wait(0x00FF);

    // ── Flush LSC + L2 → DRAM ──
    // Compute STORE writes go through the load-store cache; an explicit FLUSH_CACHE2(LSC=Clean)
    // is required for the pixels to reach DRAM before the CPU reads them back (the fragment clear
    // relied on the tile-buffer writeback instead). r52 = flush id (0 forces a flush).
    cb.mov32(SR_FLUSH_ID, 0);
    cb.flush_cache2(1, 1, SR_FLUSH_ID, 2);
    cb.wait(1u16 << 2);

    // ── Completion: SYNC_ADD64 +1 → host polls this ──
    cb.mov(SR_SYNC_ADDR, p.sync_va);
    cb.mov(SR_SYNC_VAL, 1);
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    cb.error_barrier();

    cb.len()
}

/// Parameters for the 2D compute rectangle-fill command stream.
#[derive(Copy, Clone, Debug)]
pub struct ComputeRectCs {
    /// subqueue-context BO VA → r90:r91.
    pub subqueue_ctx_va: u64,
    /// compute SHADER_PROGRAM descriptor VA → COMPUTE SR SPD_0 (r16).
    pub spd_va: u64,
    /// LOCAL_STORAGE descriptor VA → COMPUTE SR TSD_0 (r24).
    pub tsd_va: u64,
    /// Shader resource table VA | res_count → COMPUTE SR SRT_0 (r0).
    pub srt_va: u64,
    /// Completion syncobj VA — host polls this; SYNC_ADD64 +1 signals it.
    pub sync_va: u64,
    /// WG_SIZE packed value (see [`compute_wg_size_packed`]).
    pub wg_size_packed: u32,
    /// JOB_SIZE_X — workgroup COUNT along X (ceil(rect_w / wg_x)).
    pub job_size_x: u32,
    /// JOB_SIZE_Y — workgroup COUNT along Y (the rect's row count, since wg_y=1).
    pub job_size_y: u32,
    /// RUN_COMPUTE task increment (workgroups per task; HW clamps the last task to JOB_SIZE_X).
    pub task_increment: u32,
}

/// Assemble the 2D compute rect-fill command stream (RUN_COMPUTE). Identical to
/// [`build_compute_clear_cs`] except it sets JOB_SIZE_Y = `p.job_size_y` (the rect's row count)
/// instead of hard-coding 1, for a 2D dispatch (GLOBAL_ID_0→r60=px, GLOBAL_ID_1→r61=py).
///
/// Returns the number of u64 words written.
pub fn build_compute_rect_cs(p: &ComputeRectCs, words: &mut [u64]) -> usize {
    let mut cb = csf::CsBuilder::new(words);

    // ── Root preamble ──
    cb.mov(csf::SUBQUEUE_CTX_REG, p.subqueue_ctx_va);
    cb.set_sb_entry(csf::ENDPOINT_SB_SLOT, csf::LS_SB_SLOT);

    // ── COMPUTE State Register file ──
    cb.mov(COMPUTE_SPD_0_REG, p.spd_va);
    cb.mov(COMPUTE_TSD_0_REG, p.tsd_va);
    cb.mov(COMPUTE_SRT_0_REG, p.srt_va);
    cb.mov32(COMPUTE_FAU_0_REG, 0);
    cb.mov32(COMPUTE_FAU_0_REG + 1, 0);
    cb.mov32(COMPUTE_GLOBAL_ATTR_OFFSET_REG, 0);
    cb.mov32(COMPUTE_WG_SIZE_REG, p.wg_size_packed);
    cb.mov32(COMPUTE_JOB_OFFSET_X_REG, 0);
    cb.mov32(COMPUTE_JOB_OFFSET_Y_REG, 0);
    cb.mov32(COMPUTE_JOB_OFFSET_Z_REG, 0);
    cb.mov32(COMPUTE_JOB_SIZE_X_REG, p.job_size_x);
    cb.mov32(COMPUTE_JOB_SIZE_Y_REG, p.job_size_y);
    cb.mov32(COMPUTE_JOB_SIZE_Z_REG, 1);

    // ── Dispatch + flush + completion (mirrors build_compute_clear_cs) ──
    cb.endpt_compute();
    cb.run_compute(p.task_increment, 0 /* MALI_TASK_AXIS_X */, 0, 0, 0, 0);
    cb.wait(0x00FF);
    cb.mov32(SR_FLUSH_ID, 0);
    cb.flush_cache2(1, 1, SR_FLUSH_ID, 2);
    cb.wait(1u16 << 2);
    cb.mov(SR_SYNC_ADDR, p.sync_va);
    cb.mov(SR_SYNC_VAL, 1);
    cb.sync_add64(SR_SYNC_ADDR, SR_SYNC_VAL);
    cb.error_barrier();

    cb.len()
}

pub const FULLSCREEN_FRAGMENT_SHADER_NAME: &str = "fullscreen_solid";
/// Vertex (position) shader blob stem for the IDVS fullscreen draw. Emits the oversized
/// clip-space triangle from gl_VertexID (assets/mali/shaders/fullscreen_vs.valhallblob).
pub const FULLSCREEN_VERTEX_SHADER_NAME: &str = "fullscreen_vs";

pub fn fullscreen_shader_ready(shader: Option<&[u8]>) -> bool {
    match shader {
        Some(s) => !s.is_empty(),
        None => false,
    }
}

/// Input addresses for `pack_fullscreen_dcd`.
#[derive(Copy, Clone, Debug)]
pub struct FullscreenDcd {
    /// GPU VA of the ShaderProgram sub-descriptor (DCD+144).
    /// Written into `ShaderEnvironment.shader` (the DrawNoCs pointer to the
    /// ShaderProgram struct) and into `ShaderProgram.binary` would be wrong —
    /// see `shader_binary_gpu_va` for the actual code pointer.
    pub shader_program_gpu_va: u64,
    /// GPU VA of the actual shader binary (Valhall ISA `.valhallblob` bytes).
    /// Written into `ShaderProgram.binary` (bit-64 of the 32-byte descriptor).
    pub shader_binary_gpu_va: u64,
    pub resources_gpu_va: u64,
    pub thread_storage_gpu_va: u64,
    pub fau_gpu_va: u64,
    pub blend_gpu_va: u64,
    /// GPU VA of the 32-byte DEPTH_STENCIL (ZSD) descriptor. panvk's clear/barrier path
    /// ALWAYS points the DCD at a ZSD (depth test ALWAYS, no write); a NULL `depth_stencil`
    /// diverges from the reference and can make the draw produce nothing.
    pub depth_stencil_gpu_va: u64,
}

/// Total size of the DCD buffer produced by `pack_fullscreen_dcd`.
pub const FULLSCREEN_DCD_SIZE: usize = 176;
/// Byte offset of the DrawNoCs region within the DCD buffer (128 bytes).
pub const FULLSCREEN_DCD_DRAW_OFFSET: usize = 0;
/// Byte offset of the Blend descriptor within the DCD buffer (16 bytes).
pub const FULLSCREEN_DCD_BLEND_OFFSET: usize = 128;
/// Byte offset of the ShaderProgram descriptor within the DCD buffer (32 bytes).
pub const FULLSCREEN_DCD_SP_OFFSET: usize = 144;

/// Size of a v10 `panvk_cs_subqueue_context` (aligned 64, 192 bytes total).
pub const SUBQUEUE_CTX_SIZE: usize = 192;
/// Per-subqueue slot stride in the sync-object array (panvk `ALIGN_POT(16, 64) = 64`).
pub const SYNC64_STRIDE: usize = 64;

/// Pack a v10 `panvk_cs_subqueue_context` (192 bytes, aligned 64). Only the fields the tiler/
/// fragment bookkeeping reads are set; the rest are zero (matching panvk's partial init).
///   syncobjs@0 = VA of the sync-object array; iter_sb@8 = SB_ITER(0)=3;
///   render.tiler_heap@48 = TILER_HEAP descriptor VA; render.geom_buf@56 = encoded geom-buf VA.
/// Source: panvk_cmd_buffer.h panvk_cs_subqueue_context (PAN_ARCH=10 offsets).
/// Panics if out.len() < SUBQUEUE_CTX_SIZE.
pub fn pack_subqueue_context(
    syncobjs_va: u64,
    tiler_heap_desc_va: u64,
    geom_buf_encoded: u64,
    out: &mut [u8],
) {
    for b in out[..SUBQUEUE_CTX_SIZE].iter_mut() {
        *b = 0;
    }
    out[0..8].copy_from_slice(&syncobjs_va.to_le_bytes());
    out[8..12].copy_from_slice(&3u32.to_le_bytes()); // iter_sb = SB_ITER(0)
    out[48..56].copy_from_slice(&tiler_heap_desc_va.to_le_bytes());
    out[56..64].copy_from_slice(&geom_buf_encoded.to_le_bytes());
}

/// Build the 176-byte Draw Call Descriptor (DCD) buffer that `RUN_FULLSCREEN`'s
/// `dcd` register points at.
///
/// Buffer layout:
///   [  0..128] DrawNoCs (v10 genxml, 128 bytes) — clean_fragment_write set,
///              sample_mask=0xFFFF, render_target_mask=1, blend_count=1,
///              blend ptr → DCD+128, ShaderEnvironment embedded at byte 64
///   [128..144] Blend descriptor (16 bytes) — enable=true, fixed-function
///              replace equation packed by hand per v10.xml (see below)
///   [144..176] ShaderProgram (v10 genxml, 32 bytes) — type=8, stage=2
///              (fragment), register_allocation=1, binary → shader binary GPU VA
///
/// Blend equation words (v10.xml `Blend` sub-struct, hand-packed):
///   word0 (@byte  0): enable(@9)=1
///   word1 (@byte  4): replace func | color_mask  (RGB+Alpha = src passthrough)
///   word2 (@byte  8): 0x0000_0019 (panvk drm-shim reference; earlier hand-packed 2|(3<<3)=26 caused DATA_INVALID)
///   word3 (@byte 12): 0x000E_D000 (panvk drm-shim reference)
///
/// ShaderEnvironment field offsets within the full DCD buffer:
///   resources      → DCD byte  96 (SE+32)
///   shader         → DCD byte 104 (SE+40)
///   thread_storage → DCD byte 112 (SE+48)
///   fau            → DCD byte 120 (SE+56)
pub fn pack_fullscreen_dcd(p: &FullscreenDcd, out: &mut [u8; FULLSCREEN_DCD_SIZE]) -> usize {
    // Zero the entire buffer.
    for b in out.iter_mut() {
        *b = 0;
    }

    // ── DrawNoCs (bytes 0..128) ──────────────────────────────────────────────
    let draw = gx::DrawNoCs {
        clean_fragment_write: true,
        sample_mask: 0xFFFF,
        render_target_mask: 0x01,
        // Viewport depth range [min_z, max_z] as IEEE-754 f32 bits. panvk's clear sets
        // minimum_z=0.0, maximum_z=1.0; we were leaving maximum_z=0 → a DEGENERATE [0,0]
        // range that depth-clips the RUN_FULLSCREEN quad away, so the tiler binned NO
        // primitive (HW #10: Completed top==bottom, empty polygon list). 1.0f = 0x3F80_0000.
        minimum_z: 0x0000_0000,
        maximum_z: 0x3F80_0000,
        // panvk build_dcd_flags sets this unconditionally for the clear (clip the primitive
        // to the render bounding box / scissor).
        scissor_to_bounding_box: true,
        blend_count: 1,
        // blend field stores the GPU VA of the Blend descriptor.
        blend: p.blend_gpu_va,
        shader: gx::ShaderEnvironment {
            resources: p.resources_gpu_va,
            // ShaderEnvironment.shader = pointer to the ShaderProgram descriptor.
            shader: p.shader_program_gpu_va,
            thread_storage: p.thread_storage_gpu_va,
            fau: p.fau_gpu_va,
            ..gx::ShaderEnvironment::default()
        },
        // panvk's clear DCD always points at a DEPTH_STENCIL descriptor (depth test ALWAYS,
        // no write). Draw word10 (bit 320), 64-bit address. NULL here = divergence.
        depth_stencil: p.depth_stencil_gpu_va,
        ..gx::DrawNoCs::default()
    };
    draw.pack(
        &mut out[FULLSCREEN_DCD_DRAW_OFFSET..FULLSCREEN_DCD_DRAW_OFFSET + gx::DrawNoCs::SIZE],
    );

    // ── DCD Flags 2 (Draw word5 @ byte 20) ───────────────────────────────────
    // panvk sets `packed_dcd->opaque[5] = dcd_flags.flags_2` with write_mask = rt_written.
    // v10.xml `DCD Flags 2`: Read Mask [11:0], Write Mask [23:12]. For 1 RT written:
    // write_mask = 0x1 → 0x1 << 12 = 0x0000_1000. Our DrawNoCs packer has no Flags 2 field,
    // so write it by hand (the buffer was zeroed above). A zero write_mask suppresses RT writes.
    {
        let flags2: u32 = 0x1u32 << 12; // Write Mask = RT0
        out[20..24].copy_from_slice(&flags2.to_le_bytes());
    }

    // ── Blend descriptor (bytes 128..144) — panvk's exact bytes for an opaque
    //    R8G8B8A8 RT (from the drm-shim reference trace; our hand-packed word2/word3
    //    were malformed → DATA_INVALID at RUN_IDVS dispatch).
    {
        let bo = FULLSCREEN_DCD_BLEND_OFFSET;
        out[bo..bo + 4].copy_from_slice(&0x0000_0A00u32.to_le_bytes());
        out[bo + 4..bo + 8].copy_from_slice(&0xF012_2122u32.to_le_bytes());
        out[bo + 8..bo + 12].copy_from_slice(&0x0000_0019u32.to_le_bytes());
        out[bo + 12..bo + 16].copy_from_slice(&0x000E_D000u32.to_le_bytes());
    }

    // ── ShaderProgram (bytes 144..176) — hand-packed per v10.xml ──────────────
    // The genxml-generated `ShaderProgram` packer is WRONG (it dropped the 16-bit `Preload`
    // word and invented a non-existent `primary_shader` bit), so pack the 4 words directly.
    //
    // v10.xml `Shader Program` (32 bytes):
    //   word0: Type(0:0)=Shader(8) | Stage(0:4)=Fragment(2) | Fragment coverage bitmask type
    //          (0:8)=GL(1) | Register allocation(0:30)=32-per-thread(2). (suppress nan/inf,
    //          ftz, helper-threads, jump_ex all 0.)
    //        = 8 | (2<<4) | (1<<8) | (2<<30) = 0x8000_0128
    //   word1: Preload (1:0, 16b) = R60(bit12)|R61(bit13) = 0x0000_3000. The Valhall FS
    //          epilogue (ATEST/BLEND @r60) requires R60(cumulative coverage)+R61 preloaded
    //          (Mesa compiler sets info.preload |= BIT(60)|BIT(61) for arch>=9). With 0,
    //          r60 is garbage → ATEST.discard kills every fragment → zero output + zero bins.
    //   word2/3: Binary (2:0, 64b) = shader binary GPU VA.
    // register_allocation=1 (our old value) is a RESERVED enum value (valid: 0=64/thread,
    // 2=32/thread) — another reason the draw produced nothing.
    {
        let sp_off = FULLSCREEN_DCD_SP_OFFSET;
        let word0: u32 = 8 | (2 << 4) | (1 << 8) | (2u32 << 30); // 0x80000128
        let word1: u32 = 0x0000_3000; // Preload R60|R61
        let bin = p.shader_binary_gpu_va;
        out[sp_off..sp_off + 4].copy_from_slice(&word0.to_le_bytes());
        out[sp_off + 4..sp_off + 8].copy_from_slice(&word1.to_le_bytes());
        out[sp_off + 8..sp_off + 12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        out[sp_off + 12..sp_off + 16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }

    FULLSCREEN_DCD_SIZE
}

/// FRAMEBUFFER aggregate before the contiguous RT descriptor array.
///
/// Official Mesa v10.xml defines `Framebuffer` as 64-byte Parameters plus a
/// 16-byte Padding section. RT0 is therefore contiguous at `fbd+0x50`.
pub const FBD_SIZE: usize = 80;

#[derive(Copy, Clone, Debug)]
pub struct FbDesc {
    pub width: u16,
    pub height: u16,
}

#[inline]
fn wr_u32(b: &mut [u8], word: usize, v: u32) {
    let o = word * 4;
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

/// Pack the v10 FRAMEBUFFER for a single LINEAR color target, 1 sample, no
/// depth/stencil, no tiler (clear-only).
///
/// Field offsets from the G610-fork v10.xml (Saikatsaha1996/mesa-Panfrost-G610):
///   Width/Height    @word8  (start="8:0"/"8:16", minus(1)) — G610-fork layout.
///                   Also mirrored to upstream-main word6 as a hardware diagnostic:
///                   prior runs completed cleanly but produced no writeback.
///   Bound Min X/Y   @word9  (start="9:0"/"9:16") — pixel bbox min, 0 for full frame.
///   Bound Max X/Y   @word10 (start="10:0"/"10:16") — pixel bbox max = (w-1, h-1).
///   Effective Tile Size @word11[12:9] = 4 (16×16).
///   Render Target Count @word11[22:19] minus(1) = 0 (1 RT).
///   Color Buffer Allocation @word11[31:24] = 1 (1024 bytes, encoded shr(10)).
///   Tiler @word14   = 0 (clear-only pass, no geometry rendered by tiler).
///
/// With Width/Height=0 at word8 the GPU sees a 0×0 tile grid and faults with
/// TILE_RANGE_FAULT 0x59 on every tile access (fault_info=0x20=32).
/// With Bound Max=(0,0) at word10 the per-tile bbox check also fails immediately.
pub fn pack_framebuffer(d: &FbDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    let w = (d.width.max(1) - 1) as u32;
    let h = (d.height.max(1) - 1) as u32;
    let dims = w | (h << 16);
    // word6: upstream-main Width/Height mirror. This was zero in the no-writeback
    // runs; keeping word8 populated preserves the G610-fork layout that avoids
    // TILE_RANGE_FAULT while testing whether hardware consumes the upstream field.
    wr_u32(out, 6, dims);
    // word8: Width-1 (bits[15:0]) | Height-1 (bits[31:16]) — G610-fork layout @8:0/8:16.
    wr_u32(out, 8, dims);
    // word9: Bound Min X (bits[15:0]) | Bound Min Y (bits[31:16]) — full-frame = 0.
    wr_u32(out, 9, 0);
    // word10: Bound Max X = width-1 (bits[15:0]) | Bound Max Y = height-1 (bits[31:16]).
    wr_u32(out, 10, w | (h << 16));
    // word11: Effective Tile Size(@11:9,log2)=4 (16×16), Render Target
    // Count(@11:19,minus1)=0, Color Buffer Allocation(@11:24,shr(10))=1
    // for one 4-byte/pixel 16×16 tile = 1024 bytes.
    wr_u32(out, 11, (4 << 9) | (1 << 24));
    // word12 (Z/S/CRC) = 0 (no depth/stencil); word13 Z Clear = 0; word14/15 Tiler = 0.
}

/// RGB Render Target descriptor, 64-byte aligned.
pub const RT_DESC_SIZE: usize = 64;

#[derive(Copy, Clone, Debug)]
pub struct RtDesc {
    pub surface_gpu_va: u64,
    pub row_stride_bytes: u32,
    pub surface_stride_bytes: u32,
    pub clear_color: u32,
}

fn wr_u64(b: &mut [u8], word: usize, v: u64) {
    let o = word * 4;
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Pack the v10 RGB Render Target for a LINEAR XRGB8888 color surface with a clear
/// color. Offsets from the grounding doc: Internal Format @0:26=1 (R8G8B8A8),
/// Write Enable @1:0=1, Writeback Format @1:3=19, Writeback Block Format @1:8=2
/// (Linear), Clean Pixel Write Enable @1:31=1, RT Buffer {Base @word8, Row
/// Stride @word10, Surface Stride @word11}, RT Clear Color0 @word12.
pub fn pack_render_target(d: &RtDesc, out: &mut [u8]) {
    for x in out.iter_mut() {
        *x = 0;
    }
    // word0: Internal Format (6 bits @26) = R8G8B8A8 = 1
    wr_u32(out, 0, 1u32 << 26);
    // word1: Write Enable(@0)=1 | Writeback Format(@3)=19 | Writeback Block
    // Format(@8)=2 | Clean Pixel Write Enable(@31)=1. Without clean-pixel
    // writeback, RK3588 completes the clear-only fragment pass but leaves the RT
    // unchanged.
    let w1 = 1u32 | (19u32 << 3) | (2u32 << 8) | (1u32 << 31);
    wr_u32(out, 1, w1);
    // RT Buffer @word8: Base (64-bit), Row Stride @word10, Surface Stride @word11
    wr_u64(out, 8, d.surface_gpu_va);
    wr_u32(out, 10, d.row_stride_bytes);
    wr_u32(out, 11, d.surface_stride_bytes);
    // RT Clear @word12: Color0 (format-packed clear) // HW-ITER: pan_pack_color order
    // User arg is ARGB (0x00RRGGBB); pass through as-is since for VOP2 XRGB8888 LE
    // the R channel lives at byte2 and so does the GPU R8G8B8A8 B channel —
    // confirmed by memory file: 0x00FF0000 → GPU writes B=0xFF → VOP2 shows red.
    wr_u32(out, 12, d.clear_color);
}

/// Byte offsets for post-clear verification: first, center, last visible pixel.
pub fn clear_sample_offsets(width: u16, height: u16, stride_bytes: u32) -> Option<[usize; 3]> {
    if width == 0 || height == 0 || stride_bytes < (width as u32).checked_mul(4)? {
        return None;
    }
    let w = width as usize;
    let h = height as usize;
    let stride = stride_bytes as usize;
    Some([
        0,
        (h / 2)
            .checked_mul(stride)?
            .checked_add((w / 2).checked_mul(4)?)?,
        (h - 1)
            .checked_mul(stride)?
            .checked_add((w - 1).checked_mul(4)?)?,
    ])
}

/// True only when every sampled pixel equals the requested clear color.
pub fn clear_samples_match(samples: [u32; 3], expected_color: u32) -> bool {
    samples.iter().all(|&p| p == expected_color)
}

// ── Hardware-gated: alloc/map/submit/poll ────────────────────────────────────
// Requires AArch64 bare-metal (target_os = "none"); excluded from host builds.

/// Allocate BOs, pack descriptors, build the clear CS, submit via the CSF queue,
/// and poll for completion.  Returns the render-target physical address for VOP2.
///
/// # Errors
/// - `FirmwareBad`  — BO allocation failed (GPU-VA window exhausted).
/// - `CsTimeout`    — CSF submission or firmware drain timed out.
///
/// # Hardware-iteration notes
/// - AS0 page-table entries (gpu_va → pa) for every allocated BO must be installed
///   before the GPU can access them.  As in `compute::run_selftest`, that wiring is
///   the caller's responsibility.
///   // HW-ITER: install AS0 page-table entries (mmu::block_desc + program_as0 in
///   // mali::init) for rt_bo, fbd_bo, rtd_bo, ring_bo, iface_bo, sync_bo before
///   // calling clear_to_color.
/// - The FBD→RT descriptor array pointer is not yet wired (field offset TBD from
///   genxml on-silicon capture).
///   // HW-ITER: write rtd_bo.gpu_va into the FBD at the RT descriptor pointer field
///   // once the field offset is confirmed against a pandecode capture.
/// - doorbell_id=1 and iface offsets are provisional transcription anchors.
///   // HW-ITER: assign doorbell_id from csg_slot_id + 1; confirm iface offsets vs
///   // panthor_sched.c.
#[cfg(target_os = "none")]
pub fn clear_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, u32), super::power::MaliError> {
    use super::power::MaliError;

    let surf_bytes = (stride_bytes as usize).saturating_mul(height as usize);
    let rt_bo = mem::alloc_bo(va, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    let (rt_pa, samples) =
        clear_bo_to_color(base, va, rt_bo, width, height, stride_bytes, color, uart)?;
    Ok((rt_pa, samples[0]))
}

#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn clear_physical_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, [u32; 3]), super::power::MaliError> {
    use super::power::MaliError;

    let surf_bytes = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    clear_bo_to_color(base, va, rt_bo, width, height, stride_bytes, color, uart)
}

#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn clear_bo_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, [u32; 3]), super::power::MaliError> {
    use super::power::MaliError;

    let surf_bytes = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let sample_offsets =
        clear_sample_offsets(width, height, stride_bytes).ok_or(MaliError::FirmwareBad)?;

    // Write only diagnostic sentinels, not a full-frame CPU fill. This proves
    // later sample matches came from the GPU clear, not pre-existing display data.
    let sentinel = color ^ 0x00FF_FFFF;
    unsafe {
        for off in sample_offsets {
            ((rt_bo.cpu_va + off) as *mut u32).write_volatile(sentinel);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);

    // FBD→RT linkage is POSITIONAL, not a pointer (Mesa pan_csf.c csf_emit_fbds:
    // `.rts = framebuffer.cpu + pan_size(FRAMEBUFFER)`): the RGB Render Target
    // descriptor array sits CONTIGUOUSLY in the SAME buffer immediately after the
    // 80-byte FBD aggregate (Parameters 64 + Padding 16).
    let fbd_rt_bo = mem::alloc_bo(va, FBD_SIZE + RT_DESC_SIZE).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    // CS ring index pages: ringbuf_input {insert,extract}, ringbuf_output {extract,active}.
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    // CSG suspend buffers (sized generously; run_group_clear rejects if < the
    // firmware-advertised suspend_size, so an undersize is reported, not corrupting).
    const SUSPEND_BUF_SIZE: usize = 0x10_0000; // 1 MiB
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    // Sample positions BO: the FramebufferParameters `sample_locations` field points
    // here. For a single-sampled clear, Mali expects the sample at the pixel centre,
    // packed as a fixed-point (x,y) pair = (128,128) → u32 0x0080_0080. Mesa writes
    // the sample-position table at offset 0 and the origin at offset 128.
    let sample_pos_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    unsafe {
        ((sample_pos_bo.cpu_va) as *mut u32).write_volatile(0x0080_0080);
        ((sample_pos_bo.cpu_va + 128) as *mut u32).write_volatile(0x0080_0080);
    }
    crate::arch::aarch64::flush_data_cache_range(
        sample_pos_bo.cpu_va,
        sample_pos_bo.cpu_va + sample_pos_bo.len,
    );

    // Pack the FBD (offset 0) and, contiguously, the RGB Render Target (offset 80)
    // using the authoritative Mesa v10 genxml packers (genxml_v10.rs). Layout is
    // unchanged from the hand-rolled packers: FramebufferParameters @0 (64 B),
    // 16 B padding [64..80], RenderTarget @80 (64 B).
    unsafe {
        let buf =
            core::slice::from_raw_parts_mut(fbd_rt_bo.cpu_va as *mut u8, FBD_SIZE + RT_DESC_SIZE);
        for b in buf.iter_mut() {
            *b = 0;
        }
        let fb_params = gx::FramebufferParameters {
            width: width as u16,
            height: height as u16,
            bound_min_x: 0,
            bound_min_y: 0,
            bound_max_x: (width.max(1) - 1) as u16,
            bound_max_y: (height.max(1) - 1) as u16,
            sample_count: 1,
            sample_pattern: 0,
            tie_break_rule: 2,
            effective_tile_size: 16,
            point_sprite_coord_origin_max_y: true,
            render_target_count: 1,
            color_buffer_allocation: 1024,
            sample_locations: sample_pos_bo.gpu_va,
            frame_shader_dcds: 0,
            tiler: 0,
            ..Default::default()
        };
        let rt = gx::RenderTarget {
            internal_format: 1,
            write_enable: true,
            writeback_format: 19,
            writeback_block_format: 2,
            dithering_enable: true,
            clean_pixel_write_enable: true,
            rgb: gx::RtBuffer {
                base: rt_bo.gpu_va,
                row_stride: stride_bytes,
                surface_stride: surf_bytes as u32,
            },
            clear: gx::RtClear {
                color_0: color,
                ..Default::default()
            },
            ..Default::default()
        };
        fb_params.pack(&mut buf[0..gx::FramebufferParameters::SIZE]);
        rt.pack(&mut buf[FBD_SIZE..FBD_SIZE + gx::RenderTarget::SIZE]);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }

    // Build the clear CS into the ring BO.
    let mut words = [0u64; 16];
    let n = build_clear_cs(
        &ClearCs {
            fbd_gpu_va: fbd_rt_bo.gpu_va,
            width,
            height,
            syncobj_gpu_va: sync_bo.gpu_va,
        },
        &mut words,
    );

    // Clean all CPU-written BOs to DRAM before the GPU reads them. (The CS ring +
    // ring index pages are flushed inside run_group_clear.)
    for bo in [&rt_bo, &fbd_rt_bo, &sync_bo] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // Build the GROUP address space: map every job BO (gpu_va -> pa) into a fresh
    // page table and program it into MMU AS slot 1 (AS0 is the MCU firmware VM).
    // Without this the GPU cannot resolve the clear's BOs and RUN_FRAGMENT faults.
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo,
        fbd_rt_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        sample_pos_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[])?;
    csf::log_kv(uart, "mali: group_l0_pa  ", l0_pa);
    csf::log_kv(uart, "mali: rt_bo.gpu_va ", rt_bo.gpu_va);
    csf::log_kv(uart, "mali: rt_bo.pa     ", rt_bo.pa as u64);
    csf::log_kv(uart, "mali: fbd_rt.gpu_va", fbd_rt_bo.gpu_va);
    csf::log_kv(uart, "mali: ring_bo.gpuva", ring_bo.gpu_va);
    csf::log_kv(uart, "mali: sync_bo.gpuva", sync_bo.gpu_va);
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    uart.write_line("mali: group AS programmed (slot 1)");

    // ── Diagnostic: FBD hexdump (first 256 bytes) ───────────────────────────
    // Print the packed FBD+RT descriptor bytes before submission so we can
    // verify field layout against the grounding doc.
    unsafe {
        use core::fmt::Write as _;
        uart.write_line("mali: FBD dump (first 256 bytes of fbd_rt_bo):");
        let p = fbd_rt_bo.cpu_va as *const u8;
        for row in 0..16usize {
            let _ = write!(uart, "  fbd+{:#04x}:", row * 16);
            for col in 0..16usize {
                let b = p.add(row * 16 + col).read_volatile();
                let _ = write!(uart, " {:02x}", b);
            }
            uart.write_line("");
        }
    }

    // ── Diagnostic: AS1 GPU-VA → PA walk for key BOs ──────────────────────
    // Walk the 4-level (L0..L3) page table to verify GPU-VA→PA mapping.
    // AS1_TRANSTAB_LO holds the physical address of the L0 table.
    {
        use core::fmt::Write as _;
        // Read AS1 TRANSTAB to get L0 PA (bits [47:12] of the descriptor).
        let as1_transtab = unsafe {
            ((base
                + super::regs::MMU_AS0_BASE
                + super::regs::AS_STRIDE
                + super::regs::AS_TRANSTAB_LO) as *const u32)
                .read_volatile()
        };
        let l0_phys = (as1_transtab as usize) & !0xFFF;
        let _ = write!(
            uart,
            "mali: AS1 TRANSTAB_LO={:#010x} l0_phys={:#010x}\n",
            as1_transtab, l0_phys
        );

        let vas = [
            (fbd_rt_bo.gpu_va, "fbd_rt_bo"),
            (rt_bo.gpu_va, "rt_bo    "),
            (sync_bo.gpu_va, "sync_bo  "),
        ];
        for (gpu_va, label) in vas {
            // 48-bit VA, 4 KiB pages: 9+9+9+9+12.
            let l0_idx = ((gpu_va >> 39) & 0x1FF) as usize;
            let l1_idx = ((gpu_va >> 30) & 0x1FF) as usize;
            let l2_idx = ((gpu_va >> 21) & 0x1FF) as usize;
            let l3_idx = ((gpu_va >> 12) & 0x1FF) as usize;
            unsafe {
                let l0_desc = ((l0_phys + l0_idx * 8) as *const u64).read_volatile();
                let _ = write!(
                    uart,
                    "  ptw {}: gpu_va={:#010x} L0[{}]={:#018x}",
                    label, gpu_va, l0_idx, l0_desc
                );
                if l0_desc & 3 == 3 {
                    let l1_phys = (l0_desc as usize) & 0xFFFF_FFFF_F000;
                    let l1_desc = ((l1_phys + l1_idx * 8) as *const u64).read_volatile();
                    let _ = write!(uart, " L1[{}]={:#018x}", l1_idx, l1_desc);
                    if l1_desc & 3 == 3 {
                        let l2_phys = (l1_desc as usize) & 0xFFFF_FFFF_F000;
                        let l2_desc = ((l2_phys + l2_idx * 8) as *const u64).read_volatile();
                        let _ = write!(uart, " L2[{}]={:#018x}", l2_idx, l2_desc);
                        if l2_desc & 3 == 3 {
                            let l3_phys = (l2_desc as usize) & 0xFFFF_FFFF_F000;
                            let l3_desc = ((l3_phys + l3_idx * 8) as *const u64).read_volatile();
                            let pa = (l3_desc as usize) & 0xFFFF_FFFF_F000;
                            let _ = write!(
                                uart,
                                " L3[{}]={:#018x} => PA={:#010x}",
                                l3_idx, l3_desc, pa
                            );
                        }
                    }
                }
                uart.write_line("");
            }
        }
    }

    // Bind CSG slot 0 to the group AS + CS slot 0 to the ring, kick, wait syncobj.
    // Clear-only path has no tiler heap → pass 0 (no OOM servicing).
    csf::run_group_clear(
        base,
        group_as,
        &ring_bo,
        &ring_in_bo,
        &ring_out_bo,
        &suspend_bo,
        &protm_suspend_bo,
        &sync_bo,
        &words[..n],
        0,
        uart,
    )?;

    // Invalidate the CPU view of the render target before VOP2 reads it.
    crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);
    let samples = unsafe {
        [
            ((rt_bo.cpu_va + sample_offsets[0]) as *const u32).read_volatile(),
            ((rt_bo.cpu_va + sample_offsets[1]) as *const u32).read_volatile(),
            ((rt_bo.cpu_va + sample_offsets[2]) as *const u32).read_volatile(),
        ]
    };
    Ok((rt_bo.pa, samples))
}

/// Public entry: GPU compute-shader framebuffer fill at a fixed physical address.
///
/// Sidesteps the (blocked) tiler: a RUN_COMPUTE dispatch writes `color` to every RT pixel.
/// Returns (rt_pa, [3 sampled pixels]) so the caller can prove the GPU wrote the colour.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn compute_physical_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, [u32; 3]), super::power::MaliError> {
    use super::power::MaliError;
    let surf_bytes = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    compute_clear_bo(base, va, rt_bo, width, height, stride_bytes, color, uart)
}

/// Compute FB-fill into an already-allocated RT BO via a single RUN_COMPUTE dispatch.
///
/// Tiler-free: one thread per pixel writes `color` to `RT_base + global_id*4`. Allocates the
/// compute SPD/TSD/SRT descriptors + ring/suspend/sync BOs, maps everything into group AS slot 1,
/// submits through the proven `run_group_clear` path, then samples three pixels.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn compute_clear_bo(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, [u32; 3]), super::power::MaliError> {
    use super::power::MaliError;

    // Compute FB-fill kernel blob (assets/mali/shaders/fb_fill_cs.valhallblob).
    let shader = super::blobs::shader(FB_FILL_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: compute-clear SKIP — fb_fill_cs shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();

    let surf_bytes = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let sample_offsets =
        clear_sample_offsets(width, height, stride_bytes).ok_or(MaliError::FirmwareBad)?;

    // ── Dispatch geometry: total pixels = total threads = wg_x * wg_count ─────
    // Each thread writes one pixel; pixel count = width*height (tightly packed RT). We dispatch
    // wg_count workgroups of wg_x threads. The VOP2 FB (1920×2160, wg_x=256) is an exact fit
    // (4 147 200 % 256 == 0) so global_id ∈ [0, W*H) maps 1:1 to a pixel with no bound check.
    let pixels = (width as u32)
        .checked_mul(height as u32)
        .ok_or(MaliError::FirmwareBad)?;
    let wg_x = COMPUTE_FB_FILL_WG_X;
    let wg_count = (pixels + wg_x - 1) / wg_x;
    if wg_count > 0x3FFF {
        // task_increment is a 14-bit field; a single-X-axis dispatch can't exceed 16383
        // workgroups. The VOP2 framebuffer (→16200) fits; larger surfaces would need a 2D job.
        uart.write_line("mali: compute-clear SKIP — wg_count exceeds single-axis 14-bit limit");
        return Err(MaliError::FirmwareBad);
    }

    // ── Sentinels so a GPU-written match is provable ─────────────────────────
    let sentinel = color ^ 0x00FF_FFFF;
    unsafe {
        for off in sample_offsets {
            ((rt_bo.cpu_va + off) as *mut u32).write_volatile(sentinel);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);

    // ── Allocate BOs (no tiler/FBD/blend/zsd — compute writes RT memory directly) ─
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000; // 1 MiB
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;

    // ── Pack CPU-written BOs ─────────────────────────────────────────────────
    // shader_code: copy the Valhall ISA binary (zero-pad the 64-byte alignment tail).
    unsafe {
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(
            shader.as_ptr(),
            shader_code_bo.cpu_va as *mut u8,
            shader.len(),
        );
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // spd_bo: compute SHADER_PROGRAM (v10.xml, 32 bytes), hand-packed (the genxml packer drops
    // the 16-bit Preload). Grounded vs panvk_vX_shader.c compute SPD packing + v10.xml enums:
    //   word0 = Type=Shader(8) | Stage=Compute(1)<<4 | RegAlloc=32-per-thread(2)<<30 = 0x80000018
    //     (work_reg_count ~11 ≤ 32 → pan_register_allocation = 32-per-thread; compute has no
    //      vertex_warp_limit / fragment_coverage 0:8 field; Suppress NaN/Inf + FTZ = 0).
    //   word1 = Preload = R60(bit12) = 0x1000  (GLOBAL_ID_0 → r60; compiler.h BI_PRELOAD arch≥9).
    //   word2/3 = Binary = shader_code_bo GPU VA.
    unsafe {
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30); // 0x80000018
        let word1: u32 = 0x0000_1000; // Preload R60 (GLOBAL_ID_0)
        let bin = shader_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);

    // local_storage_bo: minimal LOCAL_STORAGE (zero TLS, "No Workgroup Mem" → word1=0x1F). Same
    // as the graphics path: our compute kernel uses no shared memory / no spilling.
    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(
        local_storage_bo.cpu_va,
        local_storage_bo.cpu_va + local_storage_bo.len,
    );

    // driver_set_bo + res_table_bo: zeroed empty resource table (SRT_0 = res_table | 4). The
    // kernel is resource-less (hardcodes RT base + colour) but a null SRT faulted DATA_INVALID on
    // RUN_IDVS, so we hand the dispatch a valid empty table (belt-and-suspenders).
    unsafe {
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
    }
    crate::arch::aarch64::flush_data_cache_range(
        driver_set_bo.cpu_va,
        driver_set_bo.cpu_va + driver_set_bo.len,
    );
    crate::arch::aarch64::flush_data_cache_range(
        res_table_bo.cpu_va,
        res_table_bo.cpu_va + res_table_bo.len,
    );

    // subqueue_ctx_bo: syncobjs@0 + iter_sb@8=3; no tiler heap for compute → tiler/geom = 0.
    unsafe {
        let sq =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
    }
    crate::arch::aarch64::flush_data_cache_range(
        subqueue_ctx_bo.cpu_va,
        subqueue_ctx_bo.cpu_va + subqueue_ctx_bo.len,
    );

    // Zero the per-subqueue sync-object array + the completion sync object (seqno 0).
    unsafe {
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(syncobjs_bo.cpu_va, syncobjs_bo.cpu_va + 128);
    crate::arch::aarch64::flush_data_cache_range(sync_bo.cpu_va, sync_bo.cpu_va + sync_bo.len);

    // ── Build the compute CS into a stack buffer ─────────────────────────────
    let wg_size_packed = compute_wg_size_packed(wg_x, 1, 1);
    let mut words = [0u64; 32];
    let n = build_compute_clear_cs(
        &ComputeClearCs {
            subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
            spd_va: spd_bo.gpu_va,
            tsd_va: local_storage_bo.gpu_va,
            srt_va: res_table_bo.gpu_va | 4,
            sync_va: sync_bo.gpu_va,
            wg_size_packed,
            job_size_x: wg_count,
            // One task spans the whole job; the HW clamps the final task to JOB_SIZE_X. wg_count
            // is guaranteed ≤ 0x3FFF (14-bit task-increment field) by the guard above.
            task_increment: wg_count,
        },
        &mut words,
    );

    // ── Map BOs into group AS slot 1, submit, poll sync ──────────────────────
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo,
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    // The shader code BO must be EXECUTABLE (the shader cores fetch instructions); rest are RW.
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo])?;
    csf::log_kv(uart, "mali: cclear group_l0_pa ", l0_pa);
    csf::log_kv(uart, "mali: cclear rt_bo.gpu_va ", rt_bo.gpu_va);
    csf::log_kv(uart, "mali: cclear rt_bo.pa     ", rt_bo.pa as u64);
    csf::log_kv(uart, "mali: cclear shader.gpu_va", shader_code_bo.gpu_va);
    csf::log_kv(uart, "mali: cclear spd.gpu_va   ", spd_bo.gpu_va);
    csf::log_kv(uart, "mali: cclear sync.gpu_va  ", sync_bo.gpu_va);
    csf::log_kv(uart, "mali: cclear wg_count     ", wg_count as u64);
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    uart.write_line("mali: compute-clear group AS programmed (slot 1)");

    // Submit (chunk=0 — no tiler heap / no OOM servicing) and poll the completion syncobj.
    csf::run_group_clear(
        base,
        group_as,
        &ring_bo,
        &ring_in_bo,
        &ring_out_bo,
        &suspend_bo,
        &protm_suspend_bo,
        &sync_bo,
        &words[..n],
        0,
        uart,
    )?;

    // Invalidate the CPU view and sample three pixels (the GPU + FLUSH_CACHE2 pushed them to DRAM).
    crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);
    let samples = unsafe {
        [
            ((rt_bo.cpu_va + sample_offsets[0]) as *const u32).read_volatile(),
            ((rt_bo.cpu_va + sample_offsets[1]) as *const u32).read_volatile(),
            ((rt_bo.cpu_va + sample_offsets[2]) as *const u32).read_volatile(),
        ]
    };
    Ok((rt_bo.pa, samples))
}

/// 2D compute rect-fill kernel blob stem (assets/mali/shaders/fb_rect_cs.valhallblob).
pub const FB_RECT_COMPUTE_SHADER_NAME: &str = "fb_rect_cs";
/// Per-workgroup X thread count for the rect fill: 8 = exactly one G610 compute-warp X width.
/// The dispatch uses WG=(8,1,1): wg_x=8 avoids dropping extra X-warps (wg_x>8 does), and wg_y=1
/// avoids the 8x2-warp "y=1 lane drops its store" bug — verified solid on HW 2026-06-29.
pub const COMPUTE_RECT_WG_X: u32 = 8;

/// Public entry: GPU compute rectangle-fill at a fixed framebuffer physical address.
///
/// Fills FB pixels [rx, rx+rw) × [ry, ry+rh) with `color` (clamped to the fb_w×fb_h surface) via
/// a 2D RUN_COMPUTE dispatch. Returns the RT physical address on success.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn compute_rect_fill_physical(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    color: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;
    let surf_bytes = (stride_bytes as usize)
        .checked_mul(fb_h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    compute_rect_bo(
        base,
        va,
        rt_bo,
        fb_w,
        fb_h,
        stride_bytes,
        rx,
        ry,
        rw,
        rh,
        color,
        uart,
    )
}

/// Fill a rectangle of an already-allocated RT BO via a 2D RUN_COMPUTE dispatch. Clamps the rect
/// to the framebuffer, folds base' = RT_base + ry*stride + rx*4, patches fb_rect_cs, and submits
/// through the proven `run_group_clear`. X-overshoot threads (JOB_SIZE_X rounds w up to wg_x)
/// sink to a scratch BO via the shader's branchless `px<w` CSEL.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn compute_rect_bo(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    rx: u32,
    ry: u32,
    rw: u32,
    rh: u32,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;

    // Clamp the rect to the framebuffer (reject empty / fully-out-of-bounds).
    let fbw = fb_w as u32;
    let fbh = fb_h as u32;
    if rx >= fbw || ry >= fbh {
        uart.write_line("mali: compute-fill SKIP — rect origin outside framebuffer");
        return Err(MaliError::FirmwareBad);
    }
    let w = rw.min(fbw - rx);
    let h = rh.min(fbh - ry);
    if w == 0 || h == 0 {
        uart.write_line("mali: compute-fill SKIP — empty rect");
        return Err(MaliError::FirmwareBad);
    }

    // base' = RT_base(0x10000000) + ry*stride + rx*4 (folded; < 0x11000000 so hi=0).
    let base_off = (ry as u64) * (stride_bytes as u64) + (rx as u64) * 4;
    let base_prime = rt_bo.gpu_va + base_off;
    if base_prime >> 32 != 0 {
        uart.write_line("mali: compute-fill SKIP — base' exceeds 32-bit (unexpected RT VA)");
        return Err(MaliError::FirmwareBad);
    }

    // 2D dispatch with ONE-ROW-TALL workgroups: WG=(8,1,1), JOB_SIZE=(ceil(w/8), h, 1). wg_y=1
    // avoids the G610 8x2-warp "y=1 lane drops its store" bug — each row is its own workgroup
    // (py = WORKGROUP_ID_1). wg_x=8 = one X-warp (wg_x>8 drops the extra X-warps).
    let wg_x = COMPUTE_RECT_WG_X;
    let job_x = (w + wg_x - 1) / wg_x;
    let job_y = h; // one workgroup per framebuffer row
    let task_increment = job_x.min(0x3FFF);

    // Shader blob (a private copy is patched per-call).
    let shader = super::blobs::shader(FB_RECT_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: compute-fill SKIP — fb_rect_cs shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();

    // ── Allocate BOs ─────────────────────────────────────────────────────────
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let scratch_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?; // out-of-bounds sink
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000; // 1 MiB
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;

    // scratch_bo VA must also be < 4 GiB (hi=0) for the shader's 32-bit scratch_lo immediate.
    if scratch_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: compute-fill SKIP — scratch VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // ── Copy + patch the shader blob ─────────────────────────────────────────
    unsafe {
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(
            shader.as_ptr(),
            shader_code_bo.cpu_va as *mut u8,
            shader.len(),
        );
        let blob = core::slice::from_raw_parts_mut(shader_code_bo.cpu_va as *mut u8, shader.len());
        // row_pixels = framebuffer stride in PIXELS (stride_bytes/4); the shader builds the
        // linear word index py*row_pixels + px and adds it to base' via a shift:2 SHADDX.
        if !patch_rect_params(
            blob,
            base_prime as u32,
            stride_bytes / 4,
            w,
            scratch_bo.gpu_va as u32,
            color,
            h,
        ) {
            uart.write_line("mali: compute-fill SKIP — shader param patch failed (sentinel)");
            return Err(MaliError::FirmwareBad);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // ── Compute SPD: word0=0x80000018, word1=Preload R60=0x1000 (1D global id), binary=shader VA ─
    unsafe {
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30); // 0x80000018
                                                      // Preload R60 (GLOBAL_ID_0=px) | R58 (WORKGROUP_ID_1=py, since wg_y=1). NOT GLOBAL_ID_1
                                                      // (r61) — broken on G610. Bits: R58=10, R60=12 → 0x1400.
        let word1: u32 = 0x0000_1400;
        let bin = shader_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);

    // ── TSD (minimal LOCAL_STORAGE word1=0x1F), SRT table, scratch, subqueue ctx, sync ─
    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(scratch_bo.cpu_va as *mut u8, 0, 64);
        let sq =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    for bo in [
        &local_storage_bo,
        &driver_set_bo,
        &res_table_bo,
        &scratch_bo,
        &subqueue_ctx_bo,
        &syncobjs_bo,
        &sync_bo,
    ] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // ── Build the 2D CS ──────────────────────────────────────────────────────
    let wg_size_packed = compute_wg_size_packed(wg_x, 1, 1);
    let mut words = [0u64; 32];
    let n = build_compute_rect_cs(
        &ComputeRectCs {
            subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
            spd_va: spd_bo.gpu_va,
            tsd_va: local_storage_bo.gpu_va,
            srt_va: res_table_bo.gpu_va | 4,
            sync_va: sync_bo.gpu_va,
            wg_size_packed,
            job_size_x: job_x,
            job_size_y: job_y,
            task_increment,
        },
        &mut words,
    );

    // ── Map BOs into group AS slot 1, submit, poll sync ──────────────────────
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo,
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo])?;
    csf::log_kv(uart, "mali: crect base_prime  ", base_prime);
    csf::log_kv(uart, "mali: crect job_x       ", job_x as u64);
    csf::log_kv(uart, "mali: crect job_y(h)    ", h as u64);
    csf::log_kv(uart, "mali: crect scratch.va  ", scratch_bo.gpu_va);
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    uart.write_line("mali: compute-fill group AS programmed (slot 1)");

    csf::run_group_clear(
        base,
        group_as,
        &ring_bo,
        &ring_in_bo,
        &ring_out_bo,
        &suspend_bo,
        &protm_suspend_bo,
        &sync_bo,
        &words[..n],
        0,
        uart,
    )?;
    crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);

    // Sanity-sample the rect's top-left and bottom-right pixels (proves the GPU wrote the region).
    let s0 = unsafe { ((rt_bo.cpu_va + base_off as usize) as *const u32).read_volatile() };
    let last_off =
        base_off as usize + ((h - 1) as usize) * (stride_bytes as usize) + ((w - 1) as usize) * 4;
    let s1 = unsafe { ((rt_bo.cpu_va + last_off) as *const u32).read_volatile() };
    csf::log_kv(uart, "mali: crect px[0,0]      ", s0 as u64);
    csf::log_kv(uart, "mali: crect px[w-1,h-1]  ", s1 as u64);

    Ok(rt_bo.pa)
}

/// 1:1 compute blit kernel blob stem (assets/mali/shaders/fb_blit_cs.valhallblob).
pub const FB_BLIT_COMPUTE_SHADER_NAME: &str = "fb_blit_cs";
/// Wide 1:1 i128 blit kernel (4 px/thread) — the 4K60 fast path when src dims == dst dims.
pub const FB_BLIT4_COMPUTE_SHADER_NAME: &str = "fb_blit4_cs";

/// Public entry: GPU compute blit — copy a w×h source surface to the scanout at (dst_x, dst_y).
///
/// For now the source is a synthetic gradient allocated + filled here (proves the GPU reads a
/// source BO and writes scanout — the real-time-video path replaces it with the camera/decoder
/// frame's physical address). Returns the RT physical address on success.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn compute_blit_physical(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;
    let surf_bytes = (stride_bytes as usize)
        .checked_mul(fb_h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    // Synthetic four-quadrant source (TL red/TR green/BL blue/BR white) at the SAME size as the dst
    // rect, so this is a genuine 1:1 blit (src_w==w, src_h==h) — exercising the wide scalar-4x fast
    // path in compute_blit_bo when w%4==0 (3840 is 4-aligned). The quadrants still fill the rect, so
    // the Task-0 visual stride check is preserved. NOTE: the source BO is alloc_bo (leaked, M0 — no
    // free), so for a 4K rect this leaks ~33 MB of heap per call; this is a manual diagnostic command,
    // not a per-frame path (the real-time path is the persistent BlitContext / blit-from).
    let src_w = w;
    let src_h = h;
    let src_bo = mem::alloc_bo(va, (src_w * src_h * 4) as usize).ok_or(MaliError::FirmwareBad)?;
    unsafe {
        let src = core::slice::from_raw_parts_mut(
            src_bo.cpu_va as *mut u32,
            (src_w as usize) * (src_h as usize),
        );
        let (hw, hh) = (src_w / 2, src_h / 2);
        for y in 0..src_h {
            for x in 0..src_w {
                src[(y as usize) * (src_w as usize) + (x as usize)] = match (x < hw, y < hh) {
                    (true, true) => 0x00FF_0000,
                    (false, true) => 0x0000_FF00,
                    (true, false) => 0x0000_00FF,
                    (false, false) => 0x00FF_FFFF,
                };
            }
        }
    }
    crate::arch::aarch64::flush_data_cache_range(src_bo.cpu_va, src_bo.cpu_va + src_bo.len);
    compute_blit_bo(
        base,
        va,
        rt_bo,
        fb_w,
        fb_h,
        stride_bytes,
        src_bo,
        src_w,
        src_h,
        src_w,
        dst_x,
        dst_y,
        w,
        h,
        quiet,
        uart,
    )
}

/// Public entry: GPU compute blit+scale from a SOURCE FRAME at a fixed physical address (a camera
/// or decoder frame in DRAM) onto the scanout rect at (dst_x,dst_y), nearest-neighbour scaled.
/// This is the real-time-video path — the GPU moves+scales the frame; the CPU never touches it.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn compute_blit_from_physical(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    src_pa: u64,
    src_cpu_va: usize,
    src_w: u32,
    src_h: u32,
    src_stride_bytes: u32,
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;
    let surf_bytes = (stride_bytes as usize)
        .checked_mul(fb_h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    let src_bytes = (src_stride_bytes as usize)
        .checked_mul(src_h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let src_bo =
        mem::fixed_physical_bo(va, src_cpu_va, src_pa, src_bytes).ok_or(MaliError::FirmwareBad)?;
    compute_blit_bo(
        base,
        va,
        rt_bo,
        fb_w,
        fb_h,
        stride_bytes,
        src_bo,
        src_w,
        src_h,
        src_stride_bytes / 4,
        dst_x,
        dst_y,
        w,
        h,
        quiet,
        uart,
    )
}

/// Blit+scale a caller-provided source BO onto the scanout rect at (dst_x,dst_y) via 2D
/// RUN_COMPUTE (nearest-neighbour). The shader LOADs each scaled source pixel and STOREs it to the
/// dest. Source-agnostic: `compute_blit_physical` passes a synthetic 64×64 test image,
/// `compute_blit_from_physical` passes a real DRAM frame.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn compute_blit_bo(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    src_bo: mem::Bo,
    src_w: u32,
    src_h: u32,
    src_row_pixels: u32,
    dst_x: u32,
    dst_y: u32,
    rw: u32,
    rh: u32,
    quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<u64, super::power::MaliError> {
    use super::power::MaliError;

    // Clamp the dest rect to the framebuffer.
    let fbw = fb_w as u32;
    let fbh = fb_h as u32;
    if dst_x >= fbw || dst_y >= fbh {
        uart.write_line("mali: compute-blit SKIP — dest origin outside framebuffer");
        return Err(MaliError::FirmwareBad);
    }
    let w = rw.min(fbw - dst_x);
    let h = rh.min(fbh - dst_y);
    if w == 0 || h == 0 {
        uart.write_line("mali: compute-blit SKIP — empty rect");
        return Err(MaliError::FirmwareBad);
    }

    // Latency instrumentation (real-time budget): t_setup = alloc+map+program_as (amortizable by a
    // persistent context); t_submit = run_group_clear (irreducible firmware handshake + GPU + wait).
    let t0 = crate::arch::aarch64::counter_value();

    // dst_base' = RT_base + dst_y*stride + dst_x*4 (folded; < 0x11000000 so hi=0).
    let dst_off = (dst_y as u64) * (stride_bytes as u64) + (dst_x as u64) * 4;
    let dst_base = rt_bo.gpu_va + dst_off;
    if dst_base >> 32 != 0 {
        uart.write_line("mali: compute-blit SKIP — dst_base exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // WIDE 1:1 fast path (fb_blit4_cs scalar-4x, 4 px/thread) — DISABLED, blocked by a G610 dispatch
    // quirk that the shader cannot guard against (HW 2026-06-29).
    //
    // History on this path: i128 kernel hung (abandoned); scalar-4x at job_x=120 first MMU-faulted on
    // a SRC address (0x1BF40000); after adding CSEL src guards it now faults on a DST *write*
    // (ASx_FAULTSTATUS=0x250003C2, access-type bits[9:8]=3=WRITE) at 0x1FF00000. That address decodes
    // to dst_word≈66.8M (≈8x the max valid 8.29M) — i.e. the faulting thread has t≥960 or dy≥2160.
    // BUT both src and dst addresses are CSEL-guarded (t<w4=960 AND dy<h=2160 -> real, else scratch),
    // every immediate is patch-verified (patch_blit4_params returns true), and every instruction is
    // byte-identical to the PROVEN per-pixel kernel (fb_blit_cs, which renders 4K cleanly at job_x=480).
    // The only variable left is job_x=120: the G610 appears to issue threads whose addressing input
    // does NOT match the r60/r58 the shader reads for the guard, so an r60/r58-keyed CSEL cannot stop
    // them. Pinning this needs a thread-id readback diagnostic (store (dy,t) per output cell, decode on
    // CPU) — a multi-flash HW-iterate loop. Until then, fall back to the PROVEN per-pixel kernel
    // (4K ≈ 26.6 ms ≈ 37 fps = 4K30, renders clean). Re-enable by dropping `false &&` for a HW retry.
    let wide = false && src_w == w && src_h == h && (w % 4 == 0);
    let shader_name = if wide {
        FB_BLIT4_COMPUTE_SHADER_NAME
    } else {
        FB_BLIT_COMPUTE_SHADER_NAME
    };
    let shader = super::blobs::shader(shader_name);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: compute-blit SKIP — blit shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();

    let wg_x = COMPUTE_RECT_WG_X; // 8
                                  // Wide path: one thread per i128 (4 px), so the X work count is w/4, not w.
    let x_work = if wide { w / 4 } else { w };
    let job_x = (x_work + wg_x - 1) / wg_x;
    let job_y = h;
    let task_increment = job_x.min(0x3FFF);

    // x/y_ratio = (src_dim<<16)/dst_dim steps the source per dest pixel (16.16 fixed-point; the
    // shader does sx=(dx*x_ratio)>>16). The caller-provided source must have a < 4 GiB GPU VA
    // (the shader's src_base immediate is 32-bit, hi=0).
    let x_ratio = (src_w << 16) / w.max(1);
    let y_ratio = (src_h << 16) / h.max(1);
    if src_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: compute-blit SKIP — src VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }
    // ── Allocate the remaining BOs ───────────────────────────────────────────
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let scratch_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000;
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;
    if scratch_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: compute-blit SKIP — scratch VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // (The source BO is filled/owned by the caller — synthetic test image or a real DRAM frame.)

    // Copy + patch the shader blob.
    unsafe {
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(
            shader.as_ptr(),
            shader_code_bo.cpu_va as *mut u8,
            shader.len(),
        );
        let blob = core::slice::from_raw_parts_mut(shader_code_bo.cpu_va as *mut u8, shader.len());
        let patched = if wide {
            // scalar-4x kernel: strides in PIXELS (word-index + SHADDX shift:2), w4 = w/4 (groups of 4).
            patch_blit4_params(
                blob,
                src_bo.gpu_va as u32, // src_base lo
                src_row_pixels,       // src_row_pixels
                dst_base as u32,      // dst_base' lo
                stride_bytes / 4,     // dst_row_pixels
                w / 4,                // w4
                h,
                scratch_bo.gpu_va as u32,
            )
        } else {
            patch_blit_params(
                blob,
                src_bo.gpu_va as u32, // src_base lo
                src_row_pixels,       // src stride in pixels
                dst_base as u32,      // dst_base' lo
                stride_bytes / 4,     // dst_row_pixels
                w,                    // dst_w
                h,                    // dst_h
                scratch_bo.gpu_va as u32,
                x_ratio,
                y_ratio,
            )
        };
        if !patched {
            uart.write_line("mali: compute-blit SKIP — shader param patch failed (sentinel)");
            return Err(MaliError::FirmwareBad);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // Compute SPD: word1 = Preload R58 (WORKGROUP_ID_1=dy) | R60 (GLOBAL_ID_0=dx) = 0x1400.
    unsafe {
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30);
        let word1: u32 = 0x0000_1400;
        let bin = shader_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);

    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(scratch_bo.cpu_va as *mut u8, 0, 64);
        let sq =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    for bo in [
        &local_storage_bo,
        &driver_set_bo,
        &res_table_bo,
        &scratch_bo,
        &subqueue_ctx_bo,
        &syncobjs_bo,
        &sync_bo,
    ] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // Build the CS (shader-agnostic: SPD/TSD/SRT + 2D dispatch). wg=(8,1,1), job=(ceil(w/8), h).
    let wg_size_packed = compute_wg_size_packed(wg_x, 1, 1);
    let mut words = [0u64; 32];
    let n = build_compute_rect_cs(
        &ComputeRectCs {
            subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
            spd_va: spd_bo.gpu_va,
            tsd_va: local_storage_bo.gpu_va,
            srt_va: res_table_bo.gpu_va | 4,
            sync_va: sync_bo.gpu_va,
            wg_size_packed,
            job_size_x: job_x,
            job_size_y: job_y,
            task_increment,
        },
        &mut words,
    );

    // Map BOs (incl. the source) into group AS slot 1; shader BO executable.
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo,
        src_bo,
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo])?;
    // Hot-path silence: a per-frame loop must emit ZERO UART (each line is ~ms over serial). When
    // `quiet`, skip the cblit src/dst/job + setup/submit diagnostics and the group-AS line.
    if !quiet {
        csf::log_kv(uart, "mali: cblit src.gpu_va   ", src_bo.gpu_va);
        csf::log_kv(uart, "mali: cblit dst_base     ", dst_base);
        csf::log_kv(uart, "mali: cblit job_x        ", job_x as u64);
        csf::log_kv(uart, "mali: cblit job_y(h)     ", h as u64);
    }
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    if !quiet {
        uart.write_line("mali: compute-blit group AS programmed (slot 1)");
    }
    // Silence the per-submit diagnostic dump for the timed (real-time hot-path) submit — the UART
    // dump costs tens of ms; the quiet submit reflects the true per-frame GPU+firmware floor.
    let t1 = crate::arch::aarch64::counter_value();
    csf::CSF_QUIET.store(true, core::sync::atomic::Ordering::Relaxed);
    let rgc = csf::run_group_clear(
        base,
        group_as,
        &ring_bo,
        &ring_in_bo,
        &ring_out_bo,
        &suspend_bo,
        &protm_suspend_bo,
        &sync_bo,
        &words[..n],
        0,
        uart,
    );
    csf::CSF_QUIET.store(false, core::sync::atomic::Ordering::Relaxed);
    let t2 = crate::arch::aarch64::counter_value();
    rgc?;
    crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);

    // Sanity: the dest top-left should equal the source top-left.
    let d0 = unsafe { ((rt_bo.cpu_va + dst_off as usize) as *const u32).read_volatile() };
    if !quiet {
        csf::log_kv(uart, "mali: cblit dst px[0,0]   ", d0 as u64);
    }

    // Latency report (µs): setup (alloc+map+program_as) vs submit+wait (run_group_clear). The
    // first is what a persistent per-frame context would eliminate; the second is the per-frame
    // floor. Decides whether real-time (no-delay) needs the persistent-context refactor.
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let setup_us = (t1.wrapping_sub(t0)).wrapping_mul(1_000_000) / freq;
    let submit_us = (t2.wrapping_sub(t1)).wrapping_mul(1_000_000) / freq;
    if !quiet {
        csf::log_kv(uart, "mali: cblit setup_us     ", setup_us);
        csf::log_kv(uart, "mali: cblit submit_us    ", submit_us);
    }
    Ok(rt_bo.pa)
}

/// Persistent compute-blit context: holds every BO + the mapped group AS + the built CS so the
/// expensive per-call setup (BO alloc + map_bos + program_as ≈ 5.5–7 ms) is paid **once**. Per-frame
/// [`blit_context_submit`] is just (optional src re-patch) + zero-syncobj + `run_group_clear`
/// (~0.7 ms = bind + kick + wait + terminate). No allocation, no mapping, no program_as per frame.
///
/// This is the real-time-video enabler AND a memory-safety requirement: `mem::alloc_bo` leaks its
/// `DmaBuffer` (the GPU-VA bump allocator never frees), so a per-frame loop that re-ran the one-shot
/// `compute_blit_bo` would permanently consume ~2–3.5 MB of the DMA pool every frame and exhaust it
/// within a few hundred frames. The persistent context allocates once and reuses.
///
/// SELF-CONTAINED: it does not touch the verified one-shot `compute_blit_bo` (it mirrors that setup).
/// The held BOs keep the leaked DmaBuffer pages live; many are never read again after mapping (hence
/// `dead_code`) — they document the owned resources.
#[cfg(target_os = "none")]
#[allow(dead_code)]
pub struct BlitContext {
    base: usize,
    group_as: u32,
    rt_bo: mem::Bo,
    src_bo: mem::Bo,
    shader_code_bo: mem::Bo,
    spd_bo: mem::Bo,
    local_storage_bo: mem::Bo,
    driver_set_bo: mem::Bo,
    res_table_bo: mem::Bo,
    scratch_bo: mem::Bo,
    ring_bo: mem::Bo,
    ring_in_bo: mem::Bo,
    ring_out_bo: mem::Bo,
    suspend_bo: mem::Bo,
    protm_suspend_bo: mem::Bo,
    sync_bo: mem::Bo,
    syncobjs_bo: mem::Bo,
    subqueue_ctx_bo: mem::Bo,
    l0_pa: u64,
    /// Built compute-dispatch CS, re-loaded into the ring by `run_group_clear` each submit.
    words: [u64; 32],
    n_words: usize,
    /// Dest byte offset into rt_bo (for the post-submit sanity read).
    dst_off: u64,
    /// Byte offset of the src_base low-word immediate in shader_code_bo (rotating-source re-patch).
    src_base_off: usize,
    /// Async (Task 4): the bound group between `blit_context_submit_async` and `blit_context_wait`.
    bound: Option<csf::BoundGroup>,
    /// Saved CSF_QUIET state captured at `blit_context_submit_async`, restored at `blit_context_wait`
    /// (the quiet state must span the kick → wait gap during which the CPU does other work).
    bound_quiet_prev: bool,
}

/// Build a persistent [`BlitContext`]: do the one-shot `compute_blit_bo` setup (alloc + patch SPD/
/// shader + pack descriptors + build CS + map_bos + program_as) ONCE, but do NOT submit. Uses the
/// per-pixel kernel (`fb_blit_cs`); the wide scalar-4x 1:1 path lives in `compute_blit_bo` (wiring it
/// into the persistent context for a 1:1 camera→scanout loop is a follow-up). The
/// caller owns `rt_bo` / `src_bo` (a synthetic test image or a real DRAM frame) and the `va`
/// allocator (only used during creation).
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn blit_context_create(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    src_bo: mem::Bo,
    src_w: u32,
    src_h: u32,
    src_row_pixels: u32,
    dst_x: u32,
    dst_y: u32,
    rw: u32,
    rh: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<BlitContext, super::power::MaliError> {
    use super::power::MaliError;

    // Clamp the dest rect to the framebuffer (identical bounds to compute_blit_bo).
    let fbw = fb_w as u32;
    let fbh = fb_h as u32;
    if dst_x >= fbw || dst_y >= fbh {
        uart.write_line("mali: blit-ctx SKIP — dest origin outside framebuffer");
        return Err(MaliError::FirmwareBad);
    }
    let w = rw.min(fbw - dst_x);
    let h = rh.min(fbh - dst_y);
    if w == 0 || h == 0 {
        uart.write_line("mali: blit-ctx SKIP — empty rect");
        return Err(MaliError::FirmwareBad);
    }

    // dst_base' = RT_base + dst_y*stride + dst_x*4 (folded; < 0x11000000 so hi=0).
    let dst_off = (dst_y as u64) * (stride_bytes as u64) + (dst_x as u64) * 4;
    let dst_base = rt_bo.gpu_va + dst_off;
    if dst_base >> 32 != 0 {
        uart.write_line("mali: blit-ctx SKIP — dst_base exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // Persistent context uses the per-pixel kernel; the wide scalar-4x 1:1 path is in compute_blit_bo.
    let shader = super::blobs::shader(FB_BLIT_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: blit-ctx SKIP — blit shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();

    let wg_x = COMPUTE_RECT_WG_X; // 8
    let job_x = (w + wg_x - 1) / wg_x;
    let job_y = h;
    let task_increment = job_x.min(0x3FFF);
    let x_ratio = (src_w << 16) / w.max(1);
    let y_ratio = (src_h << 16) / h.max(1);
    if src_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: blit-ctx SKIP — src VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // Allocate every BO ONCE — these are the leaked DmaBuffers amortised across all frames.
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let scratch_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000;
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;
    if scratch_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: blit-ctx SKIP — scratch VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // Record the src_base immediate's byte offset BEFORE patching so a rotating source (camera path)
    // can be re-pointed via a direct 4-byte write, without a fresh sentinel search.
    let src_base_off = {
        let le = BLIT_PARAM_SENTINELS[0].to_le_bytes();
        let mut found = None;
        let mut i = 0;
        while i + 4 <= shader.len() {
            if shader[i..i + 4] == le {
                found = Some(i);
                break;
            }
            i += 1;
        }
        found.ok_or(MaliError::FirmwareBad)?
    };

    // Copy + patch the shader blob (per-pixel kernel only).
    unsafe {
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(
            shader.as_ptr(),
            shader_code_bo.cpu_va as *mut u8,
            shader.len(),
        );
        let blob = core::slice::from_raw_parts_mut(shader_code_bo.cpu_va as *mut u8, shader.len());
        let patched = patch_blit_params(
            blob,
            src_bo.gpu_va as u32, // src_base lo
            src_row_pixels,       // src stride in pixels
            dst_base as u32,      // dst_base' lo
            stride_bytes / 4,     // dst_row_pixels
            w,                    // dst_w
            h,                    // dst_h
            scratch_bo.gpu_va as u32,
            x_ratio,
            y_ratio,
        );
        if !patched {
            uart.write_line("mali: blit-ctx SKIP — shader param patch failed (sentinel)");
            return Err(MaliError::FirmwareBad);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // Compute SPD: word1 = Preload R58 (WORKGROUP_ID_1=dy) | R60 (GLOBAL_ID_0=dx) = 0x1400.
    unsafe {
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30);
        let word1: u32 = 0x0000_1400;
        let bin = shader_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);

    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(scratch_bo.cpu_va as *mut u8, 0, 64);
        let sq =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    for bo in [
        &local_storage_bo,
        &driver_set_bo,
        &res_table_bo,
        &scratch_bo,
        &subqueue_ctx_bo,
        &syncobjs_bo,
        &sync_bo,
    ] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // Build the compute-dispatch CS ONCE. wg=(8,1,1), job=(ceil(w/8), h).
    let wg_size_packed = compute_wg_size_packed(wg_x, 1, 1);
    let mut words = [0u64; 32];
    let n_words = build_compute_rect_cs(
        &ComputeRectCs {
            subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
            spd_va: spd_bo.gpu_va,
            tsd_va: local_storage_bo.gpu_va,
            srt_va: res_table_bo.gpu_va | 4,
            sync_va: sync_bo.gpu_va,
            wg_size_packed,
            job_size_x: job_x,
            job_size_y: job_y,
            task_increment,
        },
        &mut words,
    );

    // Map every BO into group AS slot 1 ONCE; shader BO executable. program_as ONCE.
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo,
        src_bo,
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo])?;
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    uart.write_line("mali: blit-ctx created (alloc+map+program_as paid ONCE)");

    Ok(BlitContext {
        base,
        group_as,
        rt_bo,
        src_bo,
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
        l0_pa,
        words,
        n_words,
        dst_off,
        src_base_off,
        bound: None,
        bound_quiet_prev: false,
    })
}

/// Submit one frame through a persistent [`BlitContext`] and block until it completes. Optionally
/// re-points the source (camera path) by overwriting the shader's src_base immediate, then zeroes
/// the syncobj and runs `run_group_clear` (~0.7 ms). NO allocation, NO mapping, NO program_as.
/// `quiet` silences the per-submit firmware dump (true on the real-time hot path). `new_src_va` must
/// be < 4 GiB and already mapped in this context's AS; pass None to reuse the baked source.
#[cfg(target_os = "none")]
pub fn blit_context_submit(
    ctx: &mut BlitContext,
    new_src_va: Option<u64>,
    quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    blit_context_repatch_src(ctx, new_src_va, uart)?;
    blit_context_arm_syncobj(ctx);

    // Silence the per-submit firmware dump for the timed hot-path submit (tens of ms over UART).
    let prev = csf::CSF_QUIET.swap(quiet, core::sync::atomic::Ordering::Relaxed);
    let r = csf::run_group_clear(
        ctx.base,
        ctx.group_as,
        &ctx.ring_bo,
        &ctx.ring_in_bo,
        &ctx.ring_out_bo,
        &ctx.suspend_bo,
        &ctx.protm_suspend_bo,
        &ctx.sync_bo,
        &ctx.words[..ctx.n_words],
        0,
        uart,
    );
    csf::CSF_QUIET.store(prev, core::sync::atomic::Ordering::Relaxed);
    r?;
    // NO per-frame rt cache invalidate on the hot path: the loop never reads rt back on the CPU, the
    // CS's FLUSH_CACHE2 already pushed the GPU writes to DRAM, and VOP2 scans DRAM directly. The
    // one-shot compute_blit_bo invalidates only for its sanity readback — invalidating the full
    // ~33 MB 4K surface every frame was ~5 ms of pure overhead (HW-measured: perframe 5.6→~0.7 ms).
    Ok(())
}

/// Optional rotating-source re-patch: overwrite the shader's src_base low-word immediate + reflush.
#[cfg(target_os = "none")]
fn blit_context_repatch_src(
    ctx: &mut BlitContext,
    new_src_va: Option<u64>,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    if let Some(va) = new_src_va {
        if va >> 32 != 0 {
            uart.write_line("mali: blit-ctx submit SKIP — new src VA exceeds 32-bit");
            return Err(super::power::MaliError::FirmwareBad);
        }
        unsafe {
            let p = (ctx.shader_code_bo.cpu_va + ctx.src_base_off) as *mut u8;
            core::ptr::copy_nonoverlapping((va as u32).to_le_bytes().as_ptr(), p, 4);
        }
        crate::arch::aarch64::flush_data_cache_range(
            ctx.shader_code_bo.cpu_va,
            ctx.shader_code_bo.cpu_va + ctx.shader_code_bo.len,
        );
    }
    Ok(())
}

/// Re-arm the syncobj before a submit: `run_group_clear` / `cs_wait` do NOT zero it, and `cs_wait`
/// returns immediately if it is already non-zero (a stale 1 from the previous frame → false
/// completion). MUST be zeroed each frame.
#[cfg(target_os = "none")]
fn blit_context_arm_syncobj(ctx: &mut BlitContext) {
    unsafe {
        (ctx.sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(
        ctx.sync_bo.cpu_va,
        ctx.sync_bo.cpu_va + ctx.sync_bo.len,
    );
}

/// Async submit (Task 4): re-patch the source + arm the syncobj + `csg_bind_once` + `cs_kick`, then
/// RETURN without waiting on the syncobj. The CSG stays bound with the frame in flight; the caller
/// runs other work (e.g. the NPU AI for the next frame) and then calls [`blit_context_wait`] to
/// retire it. This is the "no-delay" overlap: blit(N) on the GPU runs while AI(N+1) runs on the NPU.
///
/// One frame may be in flight at a time (single CSG slot). Call [`blit_context_wait`] before the next
/// `blit_context_submit_async`; double-buffer the dst (two scanout buffers + flip) if tearing matters.
#[cfg(target_os = "none")]
pub fn blit_context_submit_async(
    ctx: &mut BlitContext,
    new_src_va: Option<u64>,
    quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    if ctx.bound.is_some() {
        uart.write_line("mali: blit-ctx async SKIP — a frame is already in flight (wait first)");
        return Err(super::power::MaliError::FirmwareBad);
    }
    blit_context_repatch_src(ctx, new_src_va, uart)?;
    blit_context_arm_syncobj(ctx);

    // Silence both the bind and the kick; the matching restore is in blit_context_wait.
    ctx.bound_quiet_prev = csf::CSF_QUIET.swap(quiet, core::sync::atomic::Ordering::Relaxed);
    let bg = match csf::csg_bind_once(
        ctx.base,
        ctx.group_as,
        &ctx.ring_bo,
        &ctx.sync_bo,
        &ctx.words[..ctx.n_words],
        uart,
    ) {
        Ok(b) => b,
        Err(e) => {
            csf::CSF_QUIET.store(ctx.bound_quiet_prev, core::sync::atomic::Ordering::Relaxed);
            return Err(e);
        }
    };
    csf::cs_kick(ctx.base, &bg, &ctx.ring_bo, 0, uart);
    ctx.bound = Some(bg);
    Ok(())
}

/// Retire the in-flight async frame (Task 4): poll the syncobj + TERMINATE the CSG ([`cs_wait`]),
/// restore the quiet state, then clear the bound slot. Pairs with [`blit_context_submit_async`];
/// errors if no frame is in flight. `_quiet` is accepted for call-site symmetry (the quiet state is
/// carried from the matching async submit).
#[cfg(target_os = "none")]
pub fn blit_context_wait(
    ctx: &mut BlitContext,
    _quiet: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    let bg = match ctx.bound.take() {
        Some(b) => b,
        None => {
            uart.write_line("mali: blit-ctx wait SKIP — no frame in flight");
            return Err(super::power::MaliError::FirmwareBad);
        }
    };
    let r = csf::cs_wait(ctx.base, &bg, &ctx.sync_bo, true, uart);
    csf::CSF_QUIET.store(ctx.bound_quiet_prev, core::sync::atomic::Ordering::Relaxed);
    r?;
    // No per-frame rt cache invalidate (see blit_context_submit): the display reads DRAM directly.
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════════
//  GlOpsContext — persistent dual-op compute context for the GL backend
//  (`kernel::glaccel`): ONE AS1 mapping + one ring set, two prebuilt command
//  streams over two patched copies of the verified fb_blit_cs kernel:
//    FILL    1×1 color-pixel BO → GL color BO (nearest-scale sends every dst
//            pixel to src(0,0); a glClear becomes a 4-byte CPU write+flush),
//    PRESENT GL color BO → VOP2 scanout FB (per-frame path).
//  One mapping for both ops matters: one-shot compute ops rebuild AS1 per
//  call (see mmu::AS1_PROGRAM_GENERATION) and would clobber a second
//  persistent context's page table.
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(target_os = "none")]
#[allow(dead_code)]
pub struct GlOpsContext {
    base: usize,
    group_as: u32,
    // Caller-owned surfaces (kept alive here).
    color_bo: mem::Bo,    // GL color buffer (fill dst / present src)
    scanout_bo: mem::Bo,  // VOP2 scanout FB (present dst)
    colorpix_bo: mem::Bo, // 1×1 clear-color source
    fill_shader_bo: mem::Bo,
    present_shader_bo: mem::Bo,
    fill_spd_bo: mem::Bo,
    present_spd_bo: mem::Bo,
    local_storage_bo: mem::Bo,
    driver_set_bo: mem::Bo,
    res_table_bo: mem::Bo,
    scratch_bo: mem::Bo,
    ring_bo: mem::Bo,
    ring_in_bo: mem::Bo,
    ring_out_bo: mem::Bo,
    suspend_bo: mem::Bo,
    protm_suspend_bo: mem::Bo,
    sync_bo: mem::Bo,
    syncobjs_bo: mem::Bo,
    subqueue_ctx_bo: mem::Bo,
    l0_pa: u64,
    fill_words: [u64; 32],
    fill_n: usize,
    present_words: [u64; 32],
    present_n: usize,
    /// `mmu::AS1_PROGRAM_GENERATION` at creation — callers compare against
    /// the live counter and rebuild the context when a one-shot compute op
    /// reprogrammed AS1 underneath.
    gen: u32,
}

#[cfg(target_os = "none")]
impl GlOpsContext {
    pub fn gen(&self) -> u32 {
        self.gen
    }
}

/// Patch one copy of fb_blit_cs for one direction (fill or present) and pack
/// its compute SPD.  Returns the patched shader BO + SPD BO.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn glops_setup_kernel(
    va: &mut mem::GpuVaAllocator,
    shader: &[u8],
    src_base_lo: u32,
    src_row_pixels: u32,
    dst_base_lo: u32,
    dst_row_pixels: u32,
    dst_w: u32,
    dst_h: u32,
    scratch_lo: u32,
    x_ratio: u32,
    y_ratio: u32,
) -> Result<(mem::Bo, mem::Bo), super::power::MaliError> {
    use super::power::MaliError;
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    unsafe {
        core::ptr::write_bytes(shader_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(shader.as_ptr(), shader_bo.cpu_va as *mut u8, shader.len());
        let blob = core::slice::from_raw_parts_mut(shader_bo.cpu_va as *mut u8, shader.len());
        if !patch_blit_params(
            blob,
            src_base_lo,
            src_row_pixels,
            dst_base_lo,
            dst_row_pixels,
            dst_w,
            dst_h,
            scratch_lo,
            x_ratio,
            y_ratio,
        ) {
            return Err(MaliError::FirmwareBad);
        }
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30);
        let word1: u32 = 0x0000_1400; // Preload R58 (WG_ID_1=dy) | R60 (GLOBAL_ID_0=dx)
        let bin = shader_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_bo.cpu_va,
        shader_bo.cpu_va + shader_bo.len,
    );
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);
    Ok((shader_bo, spd_bo))
}

/// Create the persistent dual-op context.  All allocation + mapping + AS1
/// programming happen here; submits are alloc-free.  `color_bo` /
/// `scanout_bo` are caller-owned (wrapped via `mem::fixed_physical_bo`).
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn glops_context_create(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    color_bo: mem::Bo,
    color_w: u32,
    color_h: u32,
    scanout_bo: mem::Bo,
    scanout_w: u32,
    scanout_h: u32,
    scanout_stride_bytes: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<GlOpsContext, super::power::MaliError> {
    use super::power::MaliError;

    let shader = super::blobs::shader(FB_BLIT_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: glops SKIP — blit shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();
    for (name, v) in [("color", color_bo.gpu_va), ("scanout", scanout_bo.gpu_va)] {
        if v >> 32 != 0 {
            uart.write_line("mali: glops SKIP — surface VA exceeds 32-bit");
            let _ = name;
            return Err(MaliError::FirmwareBad);
        }
    }

    // Shared housekeeping BOs (same roles/sizes as blit_context_create).
    let colorpix_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let scratch_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000;
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;
    if scratch_bo.gpu_va >> 32 != 0 || colorpix_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: glops SKIP — scratch/colorpix VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // Fill kernel: 1×1 colorpix source → full color BO (nearest: all pixels
    // read src(0,0); the 16.16 ratio truncates to 0 for every dst pixel).
    let (fill_shader_bo, fill_spd_bo) = glops_setup_kernel(
        va,
        shader,
        colorpix_bo.gpu_va as u32,
        1, // src_row_pixels: 1×1
        color_bo.gpu_va as u32,
        color_w, // tightly packed RGBA8 → row stride in pixels = width
        color_w,
        color_h,
        scratch_bo.gpu_va as u32,
        (1u64 << 16).div_ceil(color_w as u64) as u32,
        (1u64 << 16).div_ceil(color_h as u64) as u32,
    )?;
    // Present kernel: color BO → scanout (scale if dims differ).
    let (present_shader_bo, present_spd_bo) = glops_setup_kernel(
        va,
        shader,
        color_bo.gpu_va as u32,
        color_w,
        scanout_bo.gpu_va as u32,
        scanout_stride_bytes / 4,
        scanout_w,
        scanout_h,
        scratch_bo.gpu_va as u32,
        (((color_w as u64) << 16) / (scanout_w as u64).max(1)).max(1) as u32,
        (((color_h as u64) << 16) / (scanout_h as u64).max(1)).max(1) as u32,
    )?;

    // Housekeeping BO contents (zeroed tables, subqueue ctx, sync seqno 0).
    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(scratch_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(colorpix_bo.cpu_va as *mut u8, 0, 64);
        let sq =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    for bo in [
        &local_storage_bo,
        &driver_set_bo,
        &res_table_bo,
        &scratch_bo,
        &colorpix_bo,
        &subqueue_ctx_bo,
        &syncobjs_bo,
        &sync_bo,
    ] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // Prebuild both command streams (same wg geometry: (8,1,1), 2D job).
    let wg_size_packed = compute_wg_size_packed(COMPUTE_RECT_WG_X, 1, 1);
    let mk_cs = |spd_va: u64, dst_w: u32, dst_h: u32, words: &mut [u64; 32]| -> usize {
        let job_x = dst_w.div_ceil(COMPUTE_RECT_WG_X);
        build_compute_rect_cs(
            &ComputeRectCs {
                subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
                spd_va,
                tsd_va: local_storage_bo.gpu_va,
                srt_va: res_table_bo.gpu_va | 4,
                sync_va: sync_bo.gpu_va,
                wg_size_packed,
                job_size_x: job_x,
                job_size_y: dst_h,
                task_increment: job_x.min(0x3FFF),
            },
            words,
        )
    };
    let mut fill_words = [0u64; 32];
    let fill_n = mk_cs(fill_spd_bo.gpu_va, color_w, color_h, &mut fill_words);
    let mut present_words = [0u64; 32];
    let present_n = mk_cs(
        present_spd_bo.gpu_va,
        scanout_w,
        scanout_h,
        &mut present_words,
    );

    // ONE mapping for everything; both shader BOs executable.
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        color_bo,
        scanout_bo,
        colorpix_bo,
        fill_shader_bo,
        present_shader_bo,
        fill_spd_bo,
        present_spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[fill_shader_bo, present_shader_bo])?;
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    let gen = super::mmu::AS1_PROGRAM_GENERATION.load(core::sync::atomic::Ordering::Acquire);
    uart.write_line("mali: glops context created (fill+present, one mapping)");

    Ok(GlOpsContext {
        base,
        group_as,
        color_bo,
        scanout_bo,
        colorpix_bo,
        fill_shader_bo,
        present_shader_bo,
        fill_spd_bo,
        present_spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
        l0_pa,
        fill_words,
        fill_n,
        present_words,
        present_n,
        gen,
    })
}

#[cfg(target_os = "none")]
fn glops_run(
    ctx: &mut GlOpsContext,
    words: &[u64],
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    // Re-arm the syncobj (cs_wait returns instantly on a stale non-zero).
    unsafe {
        (ctx.sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(
        ctx.sync_bo.cpu_va,
        ctx.sync_bo.cpu_va + ctx.sync_bo.len,
    );
    let prev = csf::CSF_QUIET.swap(true, core::sync::atomic::Ordering::Relaxed);
    let r = csf::run_group_clear(
        ctx.base,
        ctx.group_as,
        &ctx.ring_bo,
        &ctx.ring_in_bo,
        &ctx.ring_out_bo,
        &ctx.suspend_bo,
        &ctx.protm_suspend_bo,
        &ctx.sync_bo,
        words,
        0,
        uart,
    );
    csf::CSF_QUIET.store(prev, core::sync::atomic::Ordering::Relaxed);
    r
}

/// Fill the GL color BO with `color` (raw 32-bit pixel in the BO's memory
/// order — BGRX for the glaccel buffer).  4-byte CPU write + flush + one
/// dispatch; no allocation, no remapping.
#[cfg(target_os = "none")]
pub fn glops_submit_fill(
    ctx: &mut GlOpsContext,
    color: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    unsafe {
        (ctx.colorpix_bo.cpu_va as *mut u32).write_volatile(color);
    }
    crate::arch::aarch64::flush_data_cache_range(
        ctx.colorpix_bo.cpu_va,
        ctx.colorpix_bo.cpu_va + 4,
    );
    let (words, n) = (ctx.fill_words, ctx.fill_n); // detach from the &mut ctx borrow
    glops_run(ctx, &words[..n], uart)?;
    // The GPU wrote the color BO; drop stale CPU cache lines so the next
    // CPU rasterization pass can't write them back over the fill.
    crate::arch::aarch64::invalidate_data_cache_range(
        ctx.color_bo.cpu_va,
        ctx.color_bo.cpu_va + ctx.color_bo.len,
    );
    Ok(())
}

/// Blit the GL color BO to the scanout.  The caller (glaccel) flushes the
/// color BO before calling.
#[cfg(target_os = "none")]
pub fn glops_submit_present(
    ctx: &mut GlOpsContext,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    // NO dst cache maintenance: FLUSH_CACHE2 in the CS pushes GPU writes to
    // DRAM and VOP2 scans DRAM directly (see blit_context_submit).
    let (words, n) = (ctx.present_words, ctx.present_n);
    glops_run(ctx, &words[..n], uart)
}

// ═══════════════════════════════════════════════════════════════════════════
//  ComposeBlitContext — persistent compute-copy context for the GUI present
//  path (Phase 4, 2026-09-25): copies the vga compose buffer — or a dirty row
//  band of it — into a scanout buffer (the flip chain's BACK buffer) through
//  the silicon-verified per-pixel fb_blit_cs kernel at 1:1 (x/y_ratio =
//  0x10000).  One AS1 mapping covers the compose source plus up to two
//  scanout destinations, because the flip chain alternates front/back per
//  present and per-frame re-mapping would both clobber AS1 for the other
//  persistent contexts and drain the leak-by-design DMA pool.
//
//  Two deliberate differences from GlOpsContext:
//   * the src_base / dst_base / dst_h immediates are RE-PATCHED per submit and
//     the command stream is rebuilt for the band height, so partial-row
//     presents stay proportional to the dirty band (a full-frame 4K dispatch
//     per cursor blink would cap the GUI at ~37 fps);
//   * a clobbered AS1 (one-shot compute op, or the GL GlOpsContext) is healed
//     by re-programming the SAME page table — every BO and table page here is
//     leak-by-design, so l0_pa stays valid forever — instead of GlOps'
//     reallocating rebuild.
// ═══════════════════════════════════════════════════════════════════════════

/// Locate the single 4-byte little-endian occurrence of `sentinel` in
/// `shader`.  Same uniqueness discipline as [`patch_sentinels`]: returns None
/// when absent or duplicated (a half-patched shader must never run).
#[cfg(target_os = "none")]
fn blit_sentinel_off(shader: &[u8], sentinel: u32) -> Option<usize> {
    let le = sentinel.to_le_bytes();
    let mut found: Option<usize> = None;
    let mut i = 0;
    while i + 4 <= shader.len() {
        if shader[i..i + 4] == le {
            if found.is_some() {
                return None;
            }
            found = Some(i);
        }
        i += 1;
    }
    found
}

/// Resolve the GPU VA of a sub-region (e.g. a dirty row band) inside a mapped
/// surface BO: the region must lie fully within `[bo_pa, bo_pa + bo_len)` and
/// the resulting VA must stay 32-bit (the blit kernel's base immediates are
/// 32-bit, hi = 0).  Pure; host-tested.  Returns None when the region escapes
/// the BO — the caller must fall back, never submit a wild VA.
pub fn sub_surface_va(
    bo_gpu_va: u64,
    bo_pa: u64,
    bo_len: u64,
    region_pa: u64,
    region_len: u64,
) -> Option<u64> {
    if region_len == 0 || region_len > bo_len || region_pa < bo_pa {
        return None;
    }
    let off = region_pa - bo_pa;
    if off + region_len > bo_len {
        return None;
    }
    let va = bo_gpu_va.checked_add(off)?;
    if va >> 32 != 0 {
        return None;
    }
    Some(va)
}

#[cfg(target_os = "none")]
#[allow(dead_code)]
pub struct ComposeBlitContext {
    base: usize,
    group_as: u32,
    /// Compose source surface (full frame; bands are sub-regions of it).
    src_bo: mem::Bo,
    /// Scanout destination surfaces (flip front/back); slot 1 may be absent.
    /// Non-owning wrappers (fixed_physical_bo) — kept to document the mapping.
    dst_bos: [mem::Bo; 2],
    shader_code_bo: mem::Bo,
    spd_bo: mem::Bo,
    local_storage_bo: mem::Bo,
    driver_set_bo: mem::Bo,
    res_table_bo: mem::Bo,
    scratch_bo: mem::Bo,
    ring_bo: mem::Bo,
    ring_in_bo: mem::Bo,
    ring_out_bo: mem::Bo,
    suspend_bo: mem::Bo,
    protm_suspend_bo: mem::Bo,
    sync_bo: mem::Bo,
    syncobjs_bo: mem::Bo,
    subqueue_ctx_bo: mem::Bo,
    l0_pa: u64,
    gen: u32,
    /// Full-surface height in rows — the upper bound for the per-submit band
    /// height written into the shader's dst_h guard immediate.
    surf_h: u32,
    /// Full-surface width in pixels (packed rows) — the view3d shade program
    /// addresses its box inside the compose surface with it.
    surf_w: u32,
    /// NXUI view3d shade program (2026-12-13), when its buffers were handed
    /// in at creation and its shader blob is staged.  None = CPU shading.
    shade: Option<ShadeProg>,
    /// Shader-immediate byte offsets re-patched per submit (band bases/height).
    src_base_off: usize,
    dst_base_off: usize,
    dst_h_off: usize,
    /// CS template; job_size_y is overwritten with the band height per submit.
    cs: ComputeRectCs,
    words: [u64; 32],
    n_words: usize,
}

/// Create the persistent compose-present context: allocate + map everything
/// ONCE (one AS1 program), patch the blit kernel 1:1 for the full surface
/// against `dst_bos[0]`, and record the immediate offsets the per-submit band
/// re-patch needs.  `src_bo` / `dst_bos` are caller-wrapped
/// (`mem::fixed_physical_bo`) full surfaces, all packed XRGB8888 at `w`
/// pixels/row, `w*h*4` bytes each; `dst_bos` carries 1 or 2 entries (the flip
//  chain's two buffers — map_bos' 96-table cap was sized for exactly this
//  double-buffered 4K footprint, ~99 MiB ≈ 52 L3 tables).
#[cfg(target_os = "none")]
pub fn compose_blit_context_create(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    src_bo: mem::Bo,
    dst_bos: &[mem::Bo],
    w: u32,
    h: u32,
    view3d: Option<(mem::Bo, mem::Bo)>,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<ComposeBlitContext, super::power::MaliError> {
    use super::power::MaliError;

    if w == 0 || h == 0 || dst_bos.is_empty() || dst_bos.len() > 2 {
        return Err(MaliError::FirmwareBad);
    }
    let shader = super::blobs::shader(FB_BLIT_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: compose-blit SKIP — blit shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();
    for bo in core::iter::once(&src_bo).chain(dst_bos.iter()) {
        if bo.gpu_va >> 32 != 0 {
            uart.write_line("mali: compose-blit SKIP — surface VA exceeds 32-bit");
            return Err(MaliError::FirmwareBad);
        }
    }

    // Record the per-submit re-patch offsets on the PRISTINE blob (sentinel
    // search); the creation patch below writes in place, so these offsets
    // stay valid for the context's lifetime.
    let src_base_off =
        blit_sentinel_off(shader, BLIT_PARAM_SENTINELS[0]).ok_or(MaliError::FirmwareBad)?;
    let dst_base_off =
        blit_sentinel_off(shader, BLIT_PARAM_SENTINELS[2]).ok_or(MaliError::FirmwareBad)?;
    let dst_h_off =
        blit_sentinel_off(shader, BLIT_PARAM_SENTINELS[5]).ok_or(MaliError::FirmwareBad)?;

    // Housekeeping BOs (same roles/sizes as blit_context_create).
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;
    let spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let scratch_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000;
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;
    if scratch_bo.gpu_va >> 32 != 0 {
        uart.write_line("mali: compose-blit SKIP — scratch VA exceeds 32-bit");
        return Err(MaliError::FirmwareBad);
    }

    // Copy + patch the shader blob: 1:1 copy, full surface, dst = dst_bos[0]
    // (re-patched per submit when the flip chain alternates to the other
    // buffer).  src/dst row strides are both `w` (packed, same on the vga
    // compose buffer and the scanout buffers — enforced by the caller).
    unsafe {
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(
            shader.as_ptr(),
            shader_code_bo.cpu_va as *mut u8,
            shader.len(),
        );
        let blob = core::slice::from_raw_parts_mut(shader_code_bo.cpu_va as *mut u8, shader.len());
        if !patch_blit_params(
            blob,
            src_bo.gpu_va as u32,     // src_base lo
            w,                        // src_row_pixels (packed)
            dst_bos[0].gpu_va as u32, // dst_base' lo
            w,                        // dst_row_pixels (packed)
            w,                        // dst_w
            h,                        // dst_h (full surface; bands re-patch)
            scratch_bo.gpu_va as u32, // scratch lo (OOB guard target)
            1 << 16,                  // x_ratio: 1:1
            1 << 16,                  // y_ratio: 1:1
        ) {
            uart.write_line("mali: compose-blit SKIP — shader param patch failed (sentinel)");
            return Err(MaliError::FirmwareBad);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // Compute SPD: word1 = Preload R58 (WORKGROUP_ID_1=dy) | R60 (GLOBAL_ID_0=dx) = 0x1400.
    unsafe {
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = 8 | (1 << 4) | (2u32 << 30);
        let word1: u32 = 0x0000_1400;
        let bin = shader_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);

    // Housekeeping BO contents (zeroed tables, subqueue ctx, sync seqno 0).
    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes());
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
        core::ptr::write_bytes(res_table_bo.cpu_va as *mut u8, 0, 64);
        core::ptr::write_bytes(scratch_bo.cpu_va as *mut u8, 0, 64);
        let sq =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(syncobjs_bo.gpu_va, 0, 0, sq);
        core::ptr::write_bytes(syncobjs_bo.cpu_va as *mut u8, 0, 128);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    for bo in [
        &local_storage_bo,
        &driver_set_bo,
        &res_table_bo,
        &scratch_bo,
        &subqueue_ctx_bo,
        &syncobjs_bo,
        &sync_bo,
    ] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // CS template: wg=(8,1,1), job=(ceil(w/8), h); job_size_y is rewritten
    // with the band height per submit (build_compute_rect_cs is pure CPU).
    let wg_size_packed = compute_wg_size_packed(COMPUTE_RECT_WG_X, 1, 1);
    let job_x = w.div_ceil(COMPUTE_RECT_WG_X);
    let cs = ComputeRectCs {
        subqueue_ctx_va: subqueue_ctx_bo.gpu_va,
        spd_va: spd_bo.gpu_va,
        tsd_va: local_storage_bo.gpu_va,
        srt_va: res_table_bo.gpu_va | 4,
        sync_va: sync_bo.gpu_va,
        wg_size_packed,
        job_size_x: job_x,
        job_size_y: h,
        task_increment: job_x.min(0x3FFF),
    };
    let mut words = [0u64; 32];
    let n_words = build_compute_rect_cs(&cs, &mut words);

    // The view3d shade program rides in the same mapping (one AS1 program
    // for present and shade, so the two never re-program each other's
    // address space per frame).  Its absence never fails the present.
    let shade = match view3d {
        Some((rec_bo, atlas_bo)) => shade_prog_create(va, rec_bo, atlas_bo, &scratch_bo, uart),
        None => None,
    };
    let (shade_rec, shade_atlas, shade_code, shade_spd) = match shade.as_ref() {
        Some(p) => (p.rec_bo, p.atlas_bo, p.code_bo, p.spd_bo),
        None => (
            mem::Bo::null(),
            mem::Bo::null(),
            mem::Bo::null(),
            mem::Bo::null(),
        ),
    };

    // ONE mapping for everything; shader BOs executable.  Null slots are
    // skipped by map_bos (len == 0).
    let group_as: u32 = 1;
    let dst1 = dst_bos.get(1).copied().unwrap_or(mem::Bo::null());
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        src_bo,
        dst_bos[0],
        dst1,
        shade_rec,
        shade_atlas,
        shade_code,
        shade_spd,
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo, shade_code])?;
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    let gen = super::mmu::AS1_PROGRAM_GENERATION.load(core::sync::atomic::Ordering::Acquire);
    // Log, not console (owner 2026-12-20): a routine line that landed on the
    // operator's prompt; `console notices on` shows it again.
    crate::kernel::console_log::status_note(
        "mali: compose-blit context created (src + dst set, one mapping)",
    );

    Ok(ComposeBlitContext {
        base,
        group_as,
        src_bo,
        dst_bos: [dst_bos[0], dst1],
        shader_code_bo,
        spd_bo,
        local_storage_bo,
        driver_set_bo,
        res_table_bo,
        scratch_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
        l0_pa,
        gen,
        surf_h: h,
        surf_w: w,
        shade,
        src_base_off,
        dst_base_off,
        dst_h_off,
        cs,
        words,
        n_words,
    })
}

/// Self-heal a clobbered AS1 (one-shot compute op, or the GL GlOpsContext
/// being (re)created): re-program the SAME page table — every BO and page
/// table here is leak-by-design, so l0_pa is still live.  This is what lets
/// the compose context survive interleaving without GlOps' reallocating
/// rebuild (and without leaking a context per transition).
#[cfg(target_os = "none")]
fn compose_heal_as(ctx: &mut ComposeBlitContext) -> Result<(), super::power::MaliError> {
    let gen = super::mmu::AS1_PROGRAM_GENERATION.load(core::sync::atomic::Ordering::Acquire);
    if gen != ctx.gen {
        super::mmu::program_as(
            ctx.base,
            ctx.group_as,
            ctx.l0_pa,
            super::mmu::transcfg(48, true),
            super::mmu::memattr(),
        )?;
        ctx.gen = super::mmu::AS1_PROGRAM_GENERATION.load(core::sync::atomic::Ordering::Acquire);
    }
    Ok(())
}

// ───────────────────────────────────────────────────────────────────────────
//  NXUI view3d shade program (2026-12-13, stage B of
//  docs/superpowers/specs/2026-12-13-view3d-gpu-shading-design.md).
//
//  The CPU resolves visibility and writes one two-word record per pixel;
//  this program turns records + the baked atlas into colours on the GPU
//  (shader view3d_shade_cs, the integer steps of
//  kernel::view3d_shade::shade_record).  It is NOT a triangle pipeline.
//
//  It lives INSIDE the compose-present context: own code + SPD BOs, the
//  context's housekeeping BOs, ring and syncobj (submits are synchronous and
//  never overlap a present), and the same AS1 mapping — the destination is
//  the compose surface the present already maps as its source.
//
//  BOARD-UNTESTED.  kernel::view3d_draw arms it only after a 64x64 block
//  shaded here equals shade_record bit for bit.
// ───────────────────────────────────────────────────────────────────────────

pub const VIEW3D_SHADE_COMPUTE_SHADER_NAME: &str = "view3d_shade_cs";

#[cfg(target_os = "none")]
#[allow(dead_code)]
struct ShadeProg {
    code_bo: mem::Bo,
    spd_bo: mem::Bo,
    /// Record range (two words a pixel) and atlas range (texels): fixed
    /// physical ranges owned by glaccel, wrapped per context build.
    rec_bo: mem::Bo,
    atlas_bo: mem::Bo,
    /// Byte offsets of the nine param immediates in the code BO.
    offs: [usize; 9],
    shader_len: usize,
    scratch_va: u32,
}

/// Where a shade submit writes.
#[derive(Clone, Copy, Debug)]
pub enum ShadeDst {
    /// The box at (`x`, `y`) of the compose surface.
    Compose { x: u32, y: u32 },
    /// Right after the box's own records in the record range: the boot
    /// self-check, which must not write a visible pixel.
    RecordTail,
}

/// Build the shade program's own BOs.  None (and the present goes on
/// without it) when the shader blob is not staged, a sentinel is missing,
/// an allocation fails or a range is not below 4 GiB.
#[cfg(target_os = "none")]
fn shade_prog_create(
    va: &mut mem::GpuVaAllocator,
    rec_bo: mem::Bo,
    atlas_bo: mem::Bo,
    scratch_bo: &mem::Bo,
    uart: &mut crate::drivers::uart::Uart,
) -> Option<ShadeProg> {
    use crate::kernel::view3d_shade as vs;
    let shader = super::blobs::shader(VIEW3D_SHADE_COMPUTE_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: view3d shade SKIP — shader blob not staged");
        return None;
    }
    let shader = shader?;
    let offs = vs::shade_param_offsets(shader)?;
    if !vs::range_is_32bit(rec_bo.gpu_va, rec_bo.len as u64)
        || !vs::range_is_32bit(atlas_bo.gpu_va, atlas_bo.len as u64)
        || !vs::range_is_32bit(scratch_bo.gpu_va, scratch_bo.len as u64)
    {
        uart.write_line("mali: view3d shade SKIP — a range exceeds 32-bit");
        return None;
    }
    let shader_len_alloc = ((shader.len() + 63) & !63).max(64);
    let code_bo = mem::alloc_bo(va, shader_len_alloc)?;
    let spd_bo = mem::alloc_bo(va, 32)?;
    // SAFETY: both BOs were just allocated with at least these lengths and
    // are not yet visible to the GPU.
    unsafe {
        core::ptr::write_bytes(code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(shader.as_ptr(), code_bo.cpu_va as *mut u8, shader.len());
        // Compute SPD, as the blit's EXCEPT the register file: word0 bits
        // 30..31 = 0 (64 registers per thread) where the blit has 2 (32 per
        // thread = r0-r15 + r48-r63); this shader uses r16-r47.  word1 =
        // Preload R58 (WORKGROUP_ID_1 = row) | R60 (GLOBAL_ID_0 = column).
        let sp = core::slice::from_raw_parts_mut(spd_bo.cpu_va as *mut u8, 32);
        for b in sp.iter_mut() {
            *b = 0;
        }
        let word0: u32 = vs::SHADE_SPD_WORD0;
        let word1: u32 = 0x0000_1400;
        let bin = code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
    }
    crate::arch::aarch64::flush_data_cache_range(code_bo.cpu_va, code_bo.cpu_va + code_bo.len);
    crate::arch::aarch64::flush_data_cache_range(spd_bo.cpu_va, spd_bo.cpu_va + spd_bo.len);
    Some(ShadeProg {
        code_bo,
        spd_bo,
        rec_bo,
        atlas_bo,
        offs,
        shader_len: shader.len(),
        scratch_va: scratch_bo.gpu_va as u32,
    })
}

/// True when the context carries the view3d shade program.
#[cfg(target_os = "none")]
pub fn compose_has_shade(ctx: &ComposeBlitContext) -> bool {
    ctx.shade.is_some()
}

/// Shade a `w` x `h` box: the first `w * h` records of the record range and
/// the atlas range (`atlas_w` texels a level-0 row, `atlas_texels` in all)
/// become colours at `dst`.  Synchronous (bind + kick + wait); no
/// allocation, no mapping.  The caller (glaccel) owns the cache
/// maintenance: records, atlas and the destination rows clean in DRAM
/// before, destination lines invalidated after.
///
/// Every refusal is an `Err` with nothing submitted: no shade program, an
/// empty box, more pixels than the record range holds, more texels than the
/// atlas range holds, a box that leaves the compose surface.
#[cfg(target_os = "none")]
pub fn compose_shade_submit(
    ctx: &mut ComposeBlitContext,
    dst: ShadeDst,
    w: u32,
    h: u32,
    atlas_w: u32,
    atlas_texels: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    use super::power::MaliError;
    use crate::kernel::view3d_shade as vs;
    let Some(shade) = ctx.shade.as_ref() else {
        return Err(MaliError::FirmwareAbsent);
    };
    let n = (w as usize)
        .checked_mul(h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rec_cap = shade.rec_bo.len / 8;
    if n == 0
        || n > rec_cap
        || atlas_w == 0
        || atlas_texels == 0
        || atlas_texels as usize > shade.atlas_bo.len / 4
    {
        return Err(MaliError::FirmwareBad);
    }
    let (dst_base, dst_row_pixels) = match dst {
        ShadeDst::Compose { x, y } => {
            vs::view3d_dst(ctx.surf_w, ctx.surf_h, ctx.src_bo.gpu_va, x, y, w, h)
        }
        ShadeDst::RecordTail => vs::tail_dst(shade.rec_bo.gpu_va, rec_cap, n).map(|a| (a, w)),
    }
    .ok_or(MaliError::FirmwareBad)?;
    let params = vs::View3dShadeParams {
        rec_base: shade.rec_bo.gpu_va as u32,
        atlas_base: shade.atlas_bo.gpu_va as u32,
        atlas_w,
        dst_base,
        dst_row_pixels,
        w,
        h,
        scratch: shade.scratch_va,
        atlas_texels,
    };
    let (code_bo, spd_va, offs, shader_len) = (
        shade.code_bo,
        shade.spd_bo.gpu_va,
        shade.offs,
        shade.shader_len,
    );

    compose_heal_as(ctx)?;

    // SAFETY: the code BO holds `shader_len` bytes (shade_prog_create) and
    // no GPU job is running (submits are synchronous).
    let patched = unsafe {
        let blob = core::slice::from_raw_parts_mut(code_bo.cpu_va as *mut u8, shader_len);
        vs::write_shade_params(blob, &offs, &params)
    };
    if !patched {
        return Err(MaliError::FirmwareBad);
    }
    crate::arch::aarch64::flush_data_cache_range(code_bo.cpu_va, code_bo.cpu_va + code_bo.len);

    // Dispatch: wg=(8,1,1), job=(ceil(w/8), h) — one-row workgroups, as the
    // blit (no G610 8x2-warp row drop).  Own words: the present rebuilds its
    // own per submit, so nothing of its template is touched.
    let job_x = w.div_ceil(COMPUTE_RECT_WG_X);
    let mut cs = ctx.cs;
    cs.spd_va = spd_va;
    cs.job_size_x = job_x;
    cs.job_size_y = h;
    cs.task_increment = job_x.min(0x3FFF);
    let mut words = [0u64; 32];
    let n_words = build_compute_rect_cs(&cs, &mut words);

    // SAFETY: sync_bo is a live 64-byte BO of this context.
    unsafe {
        (ctx.sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(
        ctx.sync_bo.cpu_va,
        ctx.sync_bo.cpu_va + ctx.sync_bo.len,
    );
    let prev = csf::CSF_QUIET.swap(true, core::sync::atomic::Ordering::Relaxed);
    let r = csf::run_group_clear(
        ctx.base,
        ctx.group_as,
        &ctx.ring_bo,
        &ctx.ring_in_bo,
        &ctx.ring_out_bo,
        &ctx.suspend_bo,
        &ctx.protm_suspend_bo,
        &ctx.sync_bo,
        &words[..n_words],
        0,
        uart,
    );
    csf::CSF_QUIET.store(prev, core::sync::atomic::Ordering::Relaxed);
    r
}

/// Submit one band copy compose→scanout through the context (~0.7 ms floor:
/// bind + kick + wait + terminate; NO allocation, NO mapping).  `src_va` /
/// `dst_va` are the GPU VAs of the band's first row inside the mapped
/// surfaces (glaccel resolves them from the band's physical address via
/// [`sub_surface_va`]); `rows` is the band height in pixels.  The src/dst
/// base + height immediates are re-patched and the dispatch rebuilt for
/// `rows`, so partial-row presents stay proportional to the dirty band.
///
/// NO dst cache maintenance: FLUSH_CACHE2 in the CS pushes the GPU writes to
/// DRAM and VOP2 scans DRAM directly; the caller (glaccel) owns the src-band
/// pre-flush and the dst-band post-invalidate.
#[cfg(target_os = "none")]
pub fn compose_blit_submit(
    ctx: &mut ComposeBlitContext,
    src_va: u64,
    dst_va: u64,
    rows: u32,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), super::power::MaliError> {
    use super::power::MaliError;
    if rows == 0 || rows > ctx.surf_h || src_va >> 32 != 0 || dst_va >> 32 != 0 {
        return Err(MaliError::FirmwareBad);
    }

    compose_heal_as(ctx)?;

    // Per-band re-patch: src/dst band base + band height (the dst_h guard).
    unsafe {
        let p = ctx.shader_code_bo.cpu_va as *mut u8;
        core::ptr::copy_nonoverlapping(
            (src_va as u32).to_le_bytes().as_ptr(),
            p.add(ctx.src_base_off),
            4,
        );
        core::ptr::copy_nonoverlapping(
            (dst_va as u32).to_le_bytes().as_ptr(),
            p.add(ctx.dst_base_off),
            4,
        );
        core::ptr::copy_nonoverlapping(rows.to_le_bytes().as_ptr(), p.add(ctx.dst_h_off), 4);
    }
    crate::arch::aarch64::flush_data_cache_range(
        ctx.shader_code_bo.cpu_va,
        ctx.shader_code_bo.cpu_va + ctx.shader_code_bo.len,
    );

    // Rebuild the dispatch for the band height (pure CPU packing; the words
    // are re-loaded into the ring by run_group_clear each submit).
    let mut cs = ctx.cs;
    cs.job_size_y = rows;
    ctx.n_words = build_compute_rect_cs(&cs, &mut ctx.words);

    // Re-arm the syncobj (cs_wait returns instantly on a stale non-zero, so a
    // leftover 1 from the previous frame would false-complete this one).
    unsafe {
        (ctx.sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(
        ctx.sync_bo.cpu_va,
        ctx.sync_bo.cpu_va + ctx.sync_bo.len,
    );
    // Quiet the per-submit firmware dump — this is the per-frame hot path.
    let prev = csf::CSF_QUIET.swap(true, core::sync::atomic::Ordering::Relaxed);
    let r = csf::run_group_clear(
        ctx.base,
        ctx.group_as,
        &ctx.ring_bo,
        &ctx.ring_in_bo,
        &ctx.ring_out_bo,
        &ctx.suspend_bo,
        &ctx.protm_suspend_bo,
        &ctx.sync_bo,
        &ctx.words[..ctx.n_words],
        0,
        uart,
    );
    csf::CSF_QUIET.store(prev, core::sync::atomic::Ordering::Relaxed);
    r
}

/// Build a persistent [`BlitContext`] around a SYNTHETIC 64×64 four-quadrant source (the same test
/// image `compute_blit_physical` uses for `gpu blit`) scaled to the dst rect — a self-contained
/// source for `gpu blit-loop` that proves per-frame setup is amortised without a live camera frame.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn blit_context_create_synthetic(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    fb_w: u16,
    fb_h: u16,
    stride_bytes: u32,
    dst_x: u32,
    dst_y: u32,
    w: u32,
    h: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<BlitContext, super::power::MaliError> {
    use super::power::MaliError;
    let surf_bytes = (stride_bytes as usize)
        .checked_mul(fb_h as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    let src_w = 64u32;
    let src_h = 64u32;
    let src_bo = mem::alloc_bo(va, (src_w * src_h * 4) as usize).ok_or(MaliError::FirmwareBad)?;
    unsafe {
        let src =
            core::slice::from_raw_parts_mut(src_bo.cpu_va as *mut u32, (src_w * src_h) as usize);
        let (hw, hh) = (src_w / 2, src_h / 2);
        for y in 0..src_h {
            for x in 0..src_w {
                src[(y * src_w + x) as usize] = match (x < hw, y < hh) {
                    (true, true) => 0x00FF_0000,
                    (false, true) => 0x0000_FF00,
                    (true, false) => 0x0000_00FF,
                    (false, false) => 0x00FF_FFFF,
                };
            }
        }
    }
    crate::arch::aarch64::flush_data_cache_range(src_bo.cpu_va, src_bo.cpu_va + src_bo.len);
    blit_context_create(
        base,
        va,
        rt_bo,
        fb_w,
        fb_h,
        stride_bytes,
        src_bo,
        src_w,
        src_h,
        src_w,
        dst_x,
        dst_y,
        w,
        h,
        uart,
    )
}

#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn fullscreen_physical_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    rt_cpu_va: usize,
    rt_pa: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, [u32; 3]), super::power::MaliError> {
    use super::power::MaliError;

    let shader = super::blobs::shader(FULLSCREEN_FRAGMENT_SHADER_NAME);
    if !fullscreen_shader_ready(shader) {
        uart.write_line("mali: fullscreen diagnostic SKIP — fragment shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let shader = shader.unwrap();

    let surf_bytes = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let rt_bo =
        mem::fixed_physical_bo(va, rt_cpu_va, rt_pa, surf_bytes).ok_or(MaliError::FirmwareBad)?;
    fullscreen_bo_to_color(
        base,
        va,
        rt_bo,
        width,
        height,
        stride_bytes,
        color,
        shader,
        uart,
    )
}

/// Tiler-backed fullscreen GPU clear: allocates all required BOs, packs the
/// tiler heap / context / DCD / FBD chain, builds the CS, maps everything into
/// AS1, submits via `run_group_clear`, and verifies sampled pixels.
///
/// # BO inventory
///
/// | BO                  | Size                   | Purpose                         |
/// |---------------------|------------------------|---------------------------------|
/// | rt_bo               | stride × h             | Render target surface           |
/// | fbd_rt_bo           | FBD_SIZE + RT_DESC_SIZE| Framebuffer + RenderTarget       |
/// | tiler_heap_chunk_bo | CHUNK_SIZE_BYTES (256K)| Single tiler heap chunk         |
/// | tiler_heap_ctx_bo   | 32 B                   | TilerHeap context descriptor    |
/// | tiler_ctx_bo        | TILER_CONTEXT_SIZE (192 B)| TilerContext descriptor      |
/// | dcd_bo              | FULLSCREEN_DCD_SIZE (176 B)| Draw Call Descriptor         |
/// | shader_code_bo      | shader blob len        | Valhall ISA fragment binary     |
/// | sample_pos_bo       | 256 B                  | Sample position table           |
/// | ring_bo             | 4096 B                 | CS ring buffer                  |
/// | ring_in_bo          | 4096 B                 | CS ring input page              |
/// | ring_out_bo         | 4096 B                 | CS ring output page             |
/// | suspend_bo          | 1 MiB                  | CSG suspend buffer              |
/// | protm_suspend_bo    | 1 MiB                  | CSG protected-mode suspend buf  |
/// | sync_bo             | 64 B                   | Sync object                     |
///
/// # DCD pointer wiring
///
/// The DCD is a single 176-byte buffer (`dcd_bo`), laid out as:
///   [  0..128] DrawNoCs: `blend` → dcd_bo.gpu_va+128, `shader` → dcd_bo.gpu_va+144
///   [128..144] Blend descriptor (fixed-function replace, R8G8B8A8)
///   [144..176] ShaderProgram: `binary` → shader_code_bo.gpu_va
///
/// `resources_gpu_va = 0` — a solid-colour fragment shader (no uniforms, no
/// textures) does not require a resource descriptor.  Null is safe for this
/// diagnostic; HW-ITER if more complex shaders require a table.
///
/// `thread_storage_gpu_va = 0` — the fullscreen_solid shader uses no thread-
/// local storage (no stack-allocated variables beyond register file).  Mali
/// silently ignores a null TLS pointer when the shader never spills.
/// HW-ITER if CS_FATAL indicates a TLS fault.
///
/// `fau_gpu_va = 0` — no uniform FAU push-constants; solid colour is baked
/// into the clear-color field in the Render Target descriptor, not a FAU.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
fn fullscreen_bo_to_color(
    base: usize,
    va: &mut mem::GpuVaAllocator,
    rt_bo: mem::Bo,
    width: u16,
    height: u16,
    stride_bytes: u32,
    color: u32,
    shader: &[u8],
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(u64, [u32; 3]), super::power::MaliError> {
    use super::power::MaliError;
    use super::tiler;

    // Vertex POSITION shader for the IDVS draw (emits the fullscreen triangle from
    // gl_VertexID). RUN_FULLSCREEN's IDVS pipeline needs it in VERTEX_POS_SPD (r16);
    // without a position shader the tiler bins nothing (the 14-boot empty-geom_buf wall).
    let vs_shader = super::blobs::shader(FULLSCREEN_VERTEX_SHADER_NAME);
    if !fullscreen_shader_ready(vs_shader) {
        uart.write_line("mali: fullscreen diagnostic SKIP — vertex shader blob not staged");
        return Err(MaliError::FirmwareAbsent);
    }
    let vs_shader = vs_shader.unwrap();

    let surf_bytes = (stride_bytes as usize)
        .checked_mul(height as usize)
        .ok_or(MaliError::FirmwareBad)?;
    let sample_offsets =
        clear_sample_offsets(width, height, stride_bytes).ok_or(MaliError::FirmwareBad)?;

    // ── Write diagnostic sentinels so GPU-written matches are provable ───────
    let sentinel = color ^ 0x00FF_FFFF;
    unsafe {
        for off in sample_offsets {
            ((rt_bo.cpu_va + off) as *mut u32).write_volatile(sentinel);
        }
    }
    crate::arch::aarch64::flush_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);

    // ── Allocate all BOs ─────────────────────────────────────────────────────
    // Shader code: align to 64 bytes (Valhall ISA binary alignment).
    let shader_len_aligned = (shader.len() + 63) & !63;
    let shader_len_alloc = shader_len_aligned.max(64);
    let shader_code_bo = mem::alloc_bo(va, shader_len_alloc).ok_or(MaliError::FirmwareBad)?;

    // Vertex (position) shader code + its Shader Program Descriptor (SPD).
    let vs_len_alloc = ((vs_shader.len() + 63) & !63).max(64);
    let vs_code_bo = mem::alloc_bo(va, vs_len_alloc).ok_or(MaliError::FirmwareBad)?;
    // VS SPD: 32-byte SHADER_PROGRAM descriptor (v10.xml align=32).
    let vs_spd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    // LOCAL_STORAGE (thread storage) descriptor, 32 bytes. Required for any shader to launch
    // a thread (TSD_0 r24 + DCD thread_storage). Packed below: zero TLS, No Workgroup Mem.
    let local_storage_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;

    // Tiler heap chunk (256 KiB): single chunk, next=0 (no chaining).
    let tiler_heap_chunk_bo =
        mem::alloc_bo(va, tiler::CHUNK_SIZE_BYTES as usize).ok_or(MaliError::FirmwareBad)?;
    // Tiler heap descriptor + geometry buffer (contiguous, page-aligned):
    //   bytes [0..4096)    — TilerHeap descriptor (32 bytes packed, rest MBZ)
    //   bytes [4096..4096+64KiB) — geometry buffer scratch (64 KiB)
    // Mesa allocates these contiguously (panvk_vX_gpu_queue.c lines 79-85):
    //   `alloc_info.size = (64 * 1024) + 4096` — 4096-byte-aligned.
    // The TilerContext.scratch (geom_buf) field encodes the geometry buffer as:
    //   `(tiler_heap_ctx_bo.gpu_va + 4096) | ((64*1024) >> 12)` = `... | 0x10`
    // Source: panvk_vX_gpu_queue.c lines 440-444 (fetched 2026-06-27).
    let tiler_heap_ctx_bo =
        mem::alloc_bo(va, 4096 + tiler::GEOM_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    // Tiler context (192 bytes: TilerContext descriptor).
    let tiler_ctx_bo =
        mem::alloc_bo(va, tiler::TILER_CONTEXT_SIZE).ok_or(MaliError::FirmwareBad)?;
    // Kernel heap context placeholder for HEAP_SET (32 bytes, zeroed).
    //
    // In the panthor/Mesa production path this is the kernel-opaque VA returned by
    // DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE. For our bare-metal single-chunk approach
    // we cannot call that ioctl, so we provide a zeroed 32-byte BO whose GPU VA is
    // written to the CSF hardware heap register via the HEAP_SET CS instruction.
    // The GPU uses this register for OOM chunk management, which is irrelevant for a
    // single-chunk RUN_FULLSCREEN diagnostic (no polygon list overflow can occur).
    // Source: Mesa panvk_vX_gpu_queue.c `cs_heap_set(heap_ctx_addr)` at queue init.
    let heap_set_ctx_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    // Shader Resource Table for RUN_IDVS: a zeroed 256-byte "driver set" buffer plus a
    // 64-byte resource table (4 RESOURCE entries × 16 bytes). RUN_IDVS dereferences
    // VERTEX_SRT/FRAGMENT_SRT at dispatch; a null SRT faults DATA_INVALID (0x58).
    let driver_set_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    let res_table_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    // DCD buffer: 176 bytes (DrawNoCs 128 + Blend 16 + ShaderProgram 32).
    let dcd_bo = mem::alloc_bo(va, FULLSCREEN_DCD_SIZE).ok_or(MaliError::FirmwareBad)?;
    // ZSD (DEPTH_STENCIL) descriptor, 32 bytes. panvk's clear DCD always points at one; a NULL
    // depth_stencil diverges from the reference. Packed below (depth test ALWAYS, no write).
    let zsd_bo = mem::alloc_bo(va, 32).ok_or(MaliError::FirmwareBad)?;
    // FBD + RT descriptor (contiguous: Parameters 64 + Padding 16 + RT 64).
    let fbd_rt_bo = mem::alloc_bo(va, FBD_SIZE + RT_DESC_SIZE).ok_or(MaliError::FirmwareBad)?;
    // Sample position table (256 bytes: entry@0 + origin@128).
    let sample_pos_bo = mem::alloc_bo(va, 256).ok_or(MaliError::FirmwareBad)?;
    // CSF ring + bookkeeping BOs.
    let ring_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_in_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    let ring_out_bo = mem::alloc_bo(va, 4096).ok_or(MaliError::FirmwareBad)?;
    const SUSPEND_BUF_SIZE: usize = 0x10_0000; // 1 MiB
    let suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let protm_suspend_bo = mem::alloc_bo(va, SUSPEND_BUF_SIZE).ok_or(MaliError::FirmwareBad)?;
    let sync_bo = mem::alloc_bo(va, 64).ok_or(MaliError::FirmwareBad)?;
    // Per-subqueue sync-object array (128 bytes, zeroed → seqno 0). The subqueue context's
    // syncobjs@0 field points at this; the tiler/fragment endpoints reference it.
    let syncobjs_bo = mem::alloc_bo(va, 128).ok_or(MaliError::FirmwareBad)?;
    // Per-subqueue context BO (panvk panvk_cs_subqueue_context, 192 bytes). Its GPU VA is loaded
    // into CS reg pair r90:r91 (PANVK_CS_REG_SUBQUEUE_CTX_START) — the r90 hypothesis under test.
    let subqueue_ctx_bo = mem::alloc_bo(va, SUBQUEUE_CTX_SIZE).ok_or(MaliError::FirmwareBad)?;

    // ── Pack all CPU-written BOs ─────────────────────────────────────────────

    // sample_pos_bo: fixed-point (x=128, y=128) = pixel centre (0x0080_0080).
    // Mesa writes the table at offset 0 and the origin at offset 128.
    unsafe {
        ((sample_pos_bo.cpu_va) as *mut u32).write_volatile(0x0080_0080);
        ((sample_pos_bo.cpu_va + 128) as *mut u32).write_volatile(0x0080_0080);
    }
    crate::arch::aarch64::flush_data_cache_range(
        sample_pos_bo.cpu_va,
        sample_pos_bo.cpu_va + sample_pos_bo.len,
    );

    // shader_code_bo: copy the Valhall ISA binary.
    unsafe {
        // Zero the padded region first, then copy.
        core::ptr::write_bytes(shader_code_bo.cpu_va as *mut u8, 0, shader_len_alloc);
        core::ptr::copy_nonoverlapping(
            shader.as_ptr(),
            shader_code_bo.cpu_va as *mut u8,
            shader.len(),
        );
    }
    crate::arch::aarch64::flush_data_cache_range(
        shader_code_bo.cpu_va,
        shader_code_bo.cpu_va + shader_code_bo.len,
    );

    // vs_code_bo: copy the vertex (position) shader Valhall ISA binary.
    unsafe {
        core::ptr::write_bytes(vs_code_bo.cpu_va as *mut u8, 0, vs_len_alloc);
        core::ptr::copy_nonoverlapping(
            vs_shader.as_ptr(),
            vs_code_bo.cpu_va as *mut u8,
            vs_shader.len(),
        );
    }
    crate::arch::aarch64::flush_data_cache_range(
        vs_code_bo.cpu_va,
        vs_code_bo.cpu_va + vs_code_bo.len,
    );

    // vs_spd_bo: pack the VERTEX-stage SHADER_PROGRAM descriptor (v10.xml Shader Program,
    // 32 bytes). Hand-packed (the genxml ShaderProgram packer is broken — drops Preload,
    // mishandles the stage-dependent 0:8 field). Grounded vs panvk_vX_shader.c pos_triangles
    // SPD packing + v10.xml enums:
    //   word0 = Type=Shader(8) | Stage=Vertex(3)<<4 | Vertex warp limit=Half(1)<<8 |
    //           Register allocation=32-per-thread(2)<<30  = 0x8000_0138
    //     (panvk sets cfg.vertex_warp_limit=MALI_WARP_LIMIT_HALF for the position SPD on
    //      PAN_ARCH<12; the 0:8 field is "Vertex warp limit" for vertex stage, NOT the old
    //      "Primary shader" name. Suppress NaN/Inf, FTZ, JUMP_EX all 0.)
    //   word1 = Preload (1:0, 16b) = R59(bit11) | R60(bit12) = 0x0000_1800
    //     (R60 = gl_VertexID; R59 = IDVS position-buffer Linear ID for LEA_BUF_IMM.)
    //   word2/3 = Binary (2:0, 64b) = vs_code_bo GPU VA.
    unsafe {
        let sp = core::slice::from_raw_parts_mut(vs_spd_bo.cpu_va as *mut u8, 32);
        let word0: u32 = 8 | (3 << 4) | (1 << 8) | (2u32 << 30); // 0x80000138
        let word1: u32 = 0x0000_1800; // Preload R59|R60
        let bin = vs_code_bo.gpu_va;
        sp[0..4].copy_from_slice(&word0.to_le_bytes());
        sp[4..8].copy_from_slice(&word1.to_le_bytes());
        sp[8..12].copy_from_slice(&((bin & 0xFFFF_FFFF) as u32).to_le_bytes());
        sp[12..16].copy_from_slice(&((bin >> 32) as u32).to_le_bytes());
        for b in sp.iter_mut().skip(16) {
            *b = 0;
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        vs_spd_bo.cpu_va,
        vs_spd_bo.cpu_va + vs_spd_bo.len,
    );

    // local_storage_bo: minimal LOCAL_STORAGE (thread storage) descriptor for a zero-TLS shader.
    // Grounded vs Mesa GENX(pan_emit_tls) (pan_desc.c): with tls.size==0 every field stays at its
    // default → TLS Size=0, TLS/WLS base pointers=0, and WLS Instances = default "No Workgroup
    // Mem" = log2(0x80000000) = 31 = 0x1F (v10.xml Local Storage: WLS Instances size 5 @1:0,
    // modifier=log2). So the only non-zero word is word1 = 0x1F.
    unsafe {
        let ls = core::slice::from_raw_parts_mut(local_storage_bo.cpu_va as *mut u8, 32);
        for b in ls.iter_mut() {
            *b = 0;
        }
        ls[4..8].copy_from_slice(&0x0000_001Fu32.to_le_bytes()); // word1: WLS Instances=31
    }
    crate::arch::aarch64::flush_data_cache_range(
        local_storage_bo.cpu_va,
        local_storage_bo.cpu_va + local_storage_bo.len,
    );

    // tiler_heap_chunk_bo: single-chunk header (next=0).
    unsafe {
        let chunk_buf = core::slice::from_raw_parts_mut(
            tiler_heap_chunk_bo.cpu_va as *mut u8,
            tiler::CHUNK_SIZE_BYTES as usize,
        );
        tiler::pack_chunk_header(0, tiler::CHUNK_SIZE_BYTES, chunk_buf);
    }
    crate::arch::aarch64::flush_data_cache_range(
        tiler_heap_chunk_bo.cpu_va,
        tiler_heap_chunk_bo.cpu_va + tiler_heap_chunk_bo.len,
    );

    // tiler_heap_ctx_bo: TilerHeap context descriptor at offset 0 (32 bytes);
    //   geometry buffer at offset 4096 (64 KiB, zeroed — no geometry for this diagnostic).
    // Zero the entire BO first, then pack the 32-byte descriptor into the first page.
    unsafe {
        core::ptr::write_bytes(
            tiler_heap_ctx_bo.cpu_va as *mut u8,
            0,
            4096 + tiler::GEOM_BUF_SIZE,
        );
        let ctx_buf = core::slice::from_raw_parts_mut(tiler_heap_ctx_bo.cpu_va as *mut u8, 32);
        tiler::pack_heap_context(tiler_heap_chunk_bo.gpu_va, tiler::CHUNK_SIZE_BYTES, ctx_buf);
    }
    crate::arch::aarch64::flush_data_cache_range(
        tiler_heap_ctx_bo.cpu_va,
        tiler_heap_ctx_bo.cpu_va + tiler_heap_ctx_bo.len,
    );

    // heap_set_ctx_bo: zeroed 32-byte kernel heap context placeholder for HEAP_SET.
    // The GPU uses this only for OOM chunk management — irrelevant for RUN_FULLSCREEN.
    unsafe {
        core::ptr::write_bytes(heap_set_ctx_bo.cpu_va as *mut u8, 0, 32);
    }
    crate::arch::aarch64::flush_data_cache_range(
        heap_set_ctx_bo.cpu_va,
        heap_set_ctx_bo.cpu_va + heap_set_ctx_bo.len,
    );

    // driver_set_bo: zeroed 256-byte driver-set buffer (RESOURCE entry[0] points here).
    unsafe {
        core::ptr::write_bytes(driver_set_bo.cpu_va as *mut u8, 0, 256);
    }
    crate::arch::aarch64::flush_data_cache_range(
        driver_set_bo.cpu_va,
        driver_set_bo.cpu_va + driver_set_bo.len,
    );

    // res_table_bo: 4 RESOURCE entries × 16 bytes, all fully zero (address=0,
    // contains_descriptors=false, size=0) — a valid EMPTY resource table, matching
    // panvk's unused entries. (Previously entry[0] set contains_descriptors=true over a
    // ZEROED driver-set buffer, so the FW read zeroed bytes as descriptors → DATA_INVALID.)
    // For resource-less shaders res_count = ALIGN_POT(1+0, 4) = 4, so srt_gpu_va keeps the
    // | 4. Grounded vs Mesa genxml `Resource` + panvk_vX_cmd_desc_state.c.
    unsafe {
        let rt = core::slice::from_raw_parts_mut(res_table_bo.cpu_va as *mut u8, 64);
        for b in rt.iter_mut() {
            *b = 0;
        }
    }
    crate::arch::aarch64::flush_data_cache_range(
        res_table_bo.cpu_va,
        res_table_bo.cpu_va + res_table_bo.len,
    );

    // Compute the TilerContext Scratch (geom_buf) value:
    //   geom_buf = (tiler_heap_ctx_bo.gpu_va + 4096) | ((64*1024) >> 12)
    //            = (desc_va + 4096) | 0x10
    // Source: Mesa panvk_vX_gpu_queue.c lines 440-444 (fetched 2026-06-27).
    let geom_buf = tiler::encode_geom_buf(tiler_heap_ctx_bo.gpu_va + 4096);

    // tiler_ctx_bo: TilerContext descriptor.
    // select_hierarchy_mask budget = CHUNK_SIZE_BYTES − 64 (64-byte chunk header).
    let hierarchy_mask =
        tiler::select_hierarchy_mask(width as u32, height as u32, tiler::CHUNK_SIZE_BYTES - 64);
    unsafe {
        let tc_buf = core::slice::from_raw_parts_mut(
            tiler_ctx_bo.cpu_va as *mut u8,
            tiler::TILER_CONTEXT_SIZE,
        );
        tiler::pack_tiler_context(
            width,
            height,
            hierarchy_mask,
            tiler_heap_ctx_bo.gpu_va,
            geom_buf,
            tc_buf,
        );
    }
    crate::arch::aarch64::flush_data_cache_range(
        tiler_ctx_bo.cpu_va,
        tiler_ctx_bo.cpu_va + tiler_ctx_bo.len,
    );

    // subqueue_ctx_bo: pack the v10 panvk_cs_subqueue_context (192 bytes).
    //   syncobjs@0   = syncobjs_bo.gpu_va (per-subqueue sync-object array, seqno 0)
    //   iter_sb@8    = SB_ITER(0)=3
    //   tiler_heap@48 = tiler_heap_ctx_bo.gpu_va (TILER_HEAP descriptor VA)
    //   geom_buf@56  = the same encoded geom-buf value wired into the TilerContext.
    // This is the BO whose VA is loaded into r90:r91 — the panvk subqueue-context hypothesis.
    unsafe {
        let sq_buf =
            core::slice::from_raw_parts_mut(subqueue_ctx_bo.cpu_va as *mut u8, SUBQUEUE_CTX_SIZE);
        pack_subqueue_context(
            syncobjs_bo.gpu_va,
            tiler_heap_ctx_bo.gpu_va,
            geom_buf,
            sq_buf,
        );
    }
    crate::arch::aarch64::flush_data_cache_range(
        subqueue_ctx_bo.cpu_va,
        subqueue_ctx_bo.cpu_va + subqueue_ctx_bo.len,
    );

    // dcd_bo: pack the 176-byte Draw Call Descriptor using pack_fullscreen_dcd.
    //
    // Pointer wiring:
    //   shader_program_gpu_va = dcd_bo.gpu_va + FULLSCREEN_DCD_SP_OFFSET (144)
    //     → ShaderEnvironment.shader points at the ShaderProgram sub-descriptor
    //       (bytes 144..176 within the same dcd_bo).
    //   shader_binary_gpu_va  = shader_code_bo.gpu_va
    //     → ShaderProgram.binary points at the Valhall ISA blob.
    //   blend_gpu_va          = dcd_bo.gpu_va + FULLSCREEN_DCD_BLEND_OFFSET (128)
    //     → DrawNoCs.blend points at the Blend sub-descriptor (bytes 128..144).
    //   resources_gpu_va = 0 — solid-colour shader has no resource descriptor.
    //   thread_storage_gpu_va = 0 — shader does not spill; TLS pointer unused.
    //   fau_gpu_va = 0 — no push-constant uniforms; colour lives in RT clear field.
    let sp_gpu_va = dcd_bo.gpu_va + FULLSCREEN_DCD_SP_OFFSET as u64;
    let blend_gpu_va = dcd_bo.gpu_va + FULLSCREEN_DCD_BLEND_OFFSET as u64;
    unsafe {
        let dcd_buf =
            core::slice::from_raw_parts_mut(dcd_bo.cpu_va as *mut u8, FULLSCREEN_DCD_SIZE);
        // pack_fullscreen_dcd takes &mut [u8; FULLSCREEN_DCD_SIZE]; cast from slice.
        let dcd_arr: &mut [u8; FULLSCREEN_DCD_SIZE] =
            dcd_buf.try_into().expect("dcd_bo wrong size");
        pack_fullscreen_dcd(
            &FullscreenDcd {
                shader_program_gpu_va: sp_gpu_va,
                shader_binary_gpu_va: shader_code_bo.gpu_va,
                resources_gpu_va: 0,
                // LOCAL_STORAGE descriptor: required for the fragment shader to launch a thread
                // (panvk sets DCD thread_storage = the TSD). Was 0 (no shader could launch).
                thread_storage_gpu_va: local_storage_bo.gpu_va,
                fau_gpu_va: 0,
                blend_gpu_va,
                depth_stencil_gpu_va: zsd_bo.gpu_va,
            },
            dcd_arr,
        );
    }
    crate::arch::aarch64::flush_data_cache_range(dcd_bo.cpu_va, dcd_bo.cpu_va + dcd_bo.len);

    // zsd_bo: pack a v10 DEPTH_STENCIL descriptor with depth/stencil test effectively OFF,
    // matching panvk's minimal clear ZSD (cmd_fb_barrier): Type=Depth/stencil(7),
    // depth_function=ALWAYS(7), depth_write=0, stencil_test_enable=0; genxml defaults retained
    // (depth_cull_enable=true, depth_clamp_mode=[0,1]=1, depth_source=FixedFunction=2).
    //   word0 = Type(7)
    //   word4 = (cull_en<<22)|([0,1]<<23)|(FixedFunction<<25)|(ALWAYS<<29)
    //         = 0x00400000 | 0x00800000 | 0x04000000 | 0xE0000000 = 0xE4C00000
    unsafe {
        let z = core::slice::from_raw_parts_mut(zsd_bo.cpu_va as *mut u32, 8);
        for w in z.iter_mut() {
            *w = 0;
        }
        z[0] = 0x0000_0007; // Type = Depth/stencil
        z[4] = 0xE4C0_0000; // depth_function=ALWAYS, cull_en, clamp[0,1], source=FixedFunction
    }
    crate::arch::aarch64::flush_data_cache_range(zsd_bo.cpu_va, zsd_bo.cpu_va + zsd_bo.len);

    // fbd_rt_bo: pack FramebufferParameters (with tiler = tiler_ctx_bo.gpu_va)
    // and the RenderTarget contiguously, using the authoritative genxml packers.
    unsafe {
        let buf =
            core::slice::from_raw_parts_mut(fbd_rt_bo.cpu_va as *mut u8, FBD_SIZE + RT_DESC_SIZE);
        for b in buf.iter_mut() {
            *b = 0;
        }
        let fb_params = gx::FramebufferParameters {
            width: width as u16,
            height: height as u16,
            bound_min_x: 0,
            bound_min_y: 0,
            bound_max_x: (width.max(1) - 1) as u16,
            bound_max_y: (height.max(1) - 1) as u16,
            sample_count: 1,
            sample_pattern: 0,
            tie_break_rule: 2,
            effective_tile_size: 16,
            point_sprite_coord_origin_max_y: true,
            render_target_count: 1,
            color_buffer_allocation: 1024,
            sample_locations: sample_pos_bo.gpu_va,
            frame_shader_dcds: 0,
            // Wire the Tiler Context descriptor into word14 of the FBD so the
            // GPU can locate the tiler heap during the RUN_FULLSCREEN tiler pass.
            tiler: tiler_ctx_bo.gpu_va,
            ..Default::default()
        };
        let rt = gx::RenderTarget {
            internal_format: 1,
            write_enable: true,
            writeback_format: 19,
            writeback_block_format: 2,
            dithering_enable: true,
            clean_pixel_write_enable: true,
            rgb: gx::RtBuffer {
                base: rt_bo.gpu_va,
                row_stride: stride_bytes,
                surface_stride: surf_bytes as u32,
            },
            clear: gx::RtClear {
                color_0: color,
                ..Default::default()
            },
            ..Default::default()
        };
        fb_params.pack(&mut buf[0..gx::FramebufferParameters::SIZE]);
        rt.pack(&mut buf[FBD_SIZE..FBD_SIZE + gx::RenderTarget::SIZE]);
        (sync_bo.cpu_va as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(
        fbd_rt_bo.cpu_va,
        fbd_rt_bo.cpu_va + fbd_rt_bo.len,
    );

    // ── Build the CS into the ring BO ────────────────────────────────────────
    // The full RUN_IDVS SR file (SRTs, SPDs, TSD, BLEND, ZSD, TILER_FLAGS, DCD0/1/2, depth
    // clamps, GLOBAL_ATTR_OFFSET, INDEX/INSTANCE counts + offsets, SCISSOR_BOX) is ~46 words;
    // the buffer is sized generously to avoid silent truncation (a prior bug — the builder
    // drops words past the buffer length).
    // ── Two-subqueue SEQUENTIAL submission (panvk VERTEX_TILER + FRAGMENT split) ──
    // A single CS holding IDVS|Tiler|Fragment never completes FINISH_TILING (syncobj
    // timeout every boot, geometry-independent). Split into two passes that share the
    // syncobjs array (slot0=VT @+0, slot1=FRAG @+64): VT runs RUN_IDVS + tiler and
    // SYNC_ADD64 +1 → slot0; FRAG SYNC_WAIT64 on slot0 (persists) + RUN_FRAGMENT +
    // SYNC_ADD64 +1 → slot1. run_group_clear (unchanged) is called once per pass and
    // polls the syncobj BO it's handed. Zero BOTH slots ONCE here (do NOT re-zero
    // between passes — FRAG's wait needs VT's slot0 signal to persist).
    unsafe {
        (syncobjs_bo.cpu_va as *mut u64).write_volatile(0);
        ((syncobjs_bo.cpu_va + SYNC64_STRIDE) as *mut u64).write_volatile(0);
    }
    crate::arch::aarch64::flush_data_cache_range(syncobjs_bo.cpu_va, syncobjs_bo.cpu_va + 128);
    let mut vt_words = [0u64; 64];
    let n_vt = build_vt_cs(
        &VtCs {
            vt_ctx_va: subqueue_ctx_bo.gpu_va,
            heap_set_ctx_va: heap_set_ctx_bo.gpu_va,
            tiler_ctx_va: tiler_ctx_bo.gpu_va,
            vs_pos_spd_gpu_va: vs_spd_bo.gpu_va,
            fs_spd_gpu_va: dcd_bo.gpu_va + FULLSCREEN_DCD_SP_OFFSET as u64,
            tsd_gpu_va: local_storage_bo.gpu_va,
            blend_gpu_va: (dcd_bo.gpu_va + FULLSCREEN_DCD_BLEND_OFFSET as u64) | 1,
            zsd_gpu_va: zsd_bo.gpu_va,
            srt_gpu_va: res_table_bo.gpu_va | 4,
            dcd0: 0x0081_002B,
            dcd1: 0x0001_FFFF,
            dcd2: 0x0000_1000,
            syncobjs_vt_va: syncobjs_bo.gpu_va,
            width,
            height,
        },
        &mut vt_words,
    );
    let mut frag_words = [0u64; 32];
    let n_frag = build_frag_cs(
        &FragCs {
            frag_ctx_va: subqueue_ctx_bo.gpu_va,
            heap_set_ctx_va: heap_set_ctx_bo.gpu_va,
            fbd_va: fbd_rt_bo.gpu_va,
            vt_syncobj_va: syncobjs_bo.gpu_va,
            frag_syncobj_va: syncobjs_bo.gpu_va + SYNC64_STRIDE as u64,
            width,
            height,
        },
        &mut frag_words,
    );

    // ── Flush remaining CPU-written BOs ──────────────────────────────────────
    for bo in [&ring_bo, &ring_in_bo, &ring_out_bo, &sync_bo, &syncobjs_bo] {
        crate::arch::aarch64::flush_data_cache_range(bo.cpu_va, bo.cpu_va + bo.len);
    }

    // ── Build the group AS and program it into MMU AS slot 1 ─────────────────
    // Map every BO the GPU will access.  The page-table allocator uses a
    // separate VA window (0x3000_0000) so it doesn't collide with job BOs.
    let group_as: u32 = 1;
    let mut tbl_alloc = mem::GpuVaAllocator::new(0x3000_0000, 0x0100_0000);
    let bos = [
        rt_bo,
        fbd_rt_bo,
        tiler_heap_chunk_bo,
        tiler_heap_ctx_bo,
        tiler_ctx_bo,
        heap_set_ctx_bo,
        driver_set_bo,
        res_table_bo,
        dcd_bo,
        zsd_bo,
        shader_code_bo,
        vs_code_bo,
        vs_spd_bo,
        local_storage_bo,
        sample_pos_bo,
        ring_bo,
        ring_in_bo,
        ring_out_bo,
        suspend_bo,
        protm_suspend_bo,
        sync_bo,
        syncobjs_bo,
        subqueue_ctx_bo,
    ];
    // Shader code BOs must be EXECUTABLE (read-only + exec); the others are RW non-exec.
    // The GPU shader cores fetch VS/FS instructions — a non-exec mapping faults
    // PERMISSION_FAULT/EXECUTE (HW boot 2026-06-28: ASx_FAULTSTATUS=0x1CB at vs_code 0x10FD3000).
    let l0_pa = super::mmu::map_bos(&mut tbl_alloc, &bos, &[shader_code_bo, vs_code_bo])?;
    csf::log_kv(uart, "mali: fullscreen group_l0_pa      ", l0_pa);
    csf::log_kv(uart, "mali: fullscreen rt_bo.gpu_va     ", rt_bo.gpu_va);
    csf::log_kv(uart, "mali: fullscreen rt_bo.pa         ", rt_bo.pa as u64);
    csf::log_kv(uart, "mali: fullscreen fbd_rt.gpu_va    ", fbd_rt_bo.gpu_va);
    csf::log_kv(
        uart,
        "mali: fullscreen tiler_ctx.gpu_va ",
        tiler_ctx_bo.gpu_va,
    );
    csf::log_kv(
        uart,
        "mali: fullscreen tiler_heap.gpu_va",
        tiler_heap_chunk_bo.gpu_va,
    );
    csf::log_kv(
        uart,
        "mali: fullscreen heap_desc.gpu_va ",
        tiler_heap_ctx_bo.gpu_va,
    );
    csf::log_kv(
        uart,
        "mali: fullscreen geom_buf.gpu_va  ",
        tiler_heap_ctx_bo.gpu_va + 4096,
    );
    csf::log_kv(uart, "mali: fullscreen geom_buf_encoded ", geom_buf);
    csf::log_kv(
        uart,
        "mali: fullscreen heap_set_ctx.va  ",
        heap_set_ctx_bo.gpu_va,
    );
    csf::log_kv(uart, "mali: fullscreen dcd_bo.gpu_va    ", dcd_bo.gpu_va);
    csf::log_kv(
        uart,
        "mali: fullscreen shader_code.gpuva",
        shader_code_bo.gpu_va,
    );
    csf::log_kv(uart, "mali: fullscreen sync_bo.gpu_va   ", sync_bo.gpu_va);
    csf::log_kv(
        uart,
        "mali: fullscreen subqueue_ctx.va  ",
        subqueue_ctx_bo.gpu_va,
    );
    csf::log_kv(
        uart,
        "mali: fullscreen syncobjs.va      ",
        syncobjs_bo.gpu_va,
    );
    csf::log_kv(
        uart,
        "mali: fullscreen hierarchy_mask   ",
        hierarchy_mask as u64,
    );
    super::mmu::program_as(
        base,
        group_as,
        l0_pa,
        super::mmu::transcfg(48, true),
        super::mmu::memattr(),
    )?;
    uart.write_line("mali: fullscreen group AS programmed (slot 1)");

    // ── Diagnostic: FBD hexdump (first 144 bytes: FBD + RT header) ───────────
    unsafe {
        use core::fmt::Write as _;
        uart.write_line("mali: fullscreen FBD dump (first 144 bytes of fbd_rt_bo):");
        let p = fbd_rt_bo.cpu_va as *const u8;
        for row in 0..9usize {
            let _ = write!(uart, "  fbd+{:#04x}:", row * 16);
            for col in 0..16usize {
                let b = p.add(row * 16 + col).read_volatile();
                let _ = write!(uart, " {:02x}", b);
            }
            uart.write_line("");
        }
    }

    // ── Diagnostic: AS1 GPU-VA → PA walk for key BOs ─────────────────────────
    {
        use core::fmt::Write as _;
        let as1_transtab = unsafe {
            ((base
                + super::regs::MMU_AS0_BASE
                + super::regs::AS_STRIDE
                + super::regs::AS_TRANSTAB_LO) as *const u32)
                .read_volatile()
        };
        let l0_phys = (as1_transtab as usize) & !0xFFF;
        let _ = write!(
            uart,
            "mali: fullscreen AS1 TRANSTAB_LO={:#010x} l0_phys={:#010x}\n",
            as1_transtab, l0_phys
        );

        let vas = [
            (fbd_rt_bo.gpu_va, "fbd_rt_bo  "),
            (rt_bo.gpu_va, "rt_bo      "),
            (tiler_ctx_bo.gpu_va, "tiler_ctx  "),
            (tiler_heap_chunk_bo.gpu_va, "tiler_heap "),
            (tiler_heap_ctx_bo.gpu_va, "heap_desc  "),
            (tiler_heap_ctx_bo.gpu_va + 4096, "geom_buf   "),
            (heap_set_ctx_bo.gpu_va, "heap_set   "),
            (dcd_bo.gpu_va, "dcd_bo     "),
            (shader_code_bo.gpu_va, "shader_code"),
            (sync_bo.gpu_va, "sync_bo    "),
            (subqueue_ctx_bo.gpu_va, "subq_ctx   "),
            (syncobjs_bo.gpu_va, "syncobjs   "),
        ];
        for (gpu_va, label) in vas {
            let l0_idx = ((gpu_va >> 39) & 0x1FF) as usize;
            let l1_idx = ((gpu_va >> 30) & 0x1FF) as usize;
            let l2_idx = ((gpu_va >> 21) & 0x1FF) as usize;
            let l3_idx = ((gpu_va >> 12) & 0x1FF) as usize;
            unsafe {
                let l0_desc = ((l0_phys + l0_idx * 8) as *const u64).read_volatile();
                let _ = write!(
                    uart,
                    "  ptw {}: gpu_va={:#010x} L0[{}]={:#018x}",
                    label, gpu_va, l0_idx, l0_desc
                );
                if l0_desc & 3 == 3 {
                    let l1_phys = (l0_desc as usize) & 0xFFFF_FFFF_F000;
                    let l1_desc = ((l1_phys + l1_idx * 8) as *const u64).read_volatile();
                    let _ = write!(uart, " L1[{}]={:#018x}", l1_idx, l1_desc);
                    if l1_desc & 3 == 3 {
                        let l2_phys = (l1_desc as usize) & 0xFFFF_FFFF_F000;
                        let l2_desc = ((l2_phys + l2_idx * 8) as *const u64).read_volatile();
                        let _ = write!(uart, " L2[{}]={:#018x}", l2_idx, l2_desc);
                        if l2_desc & 3 == 3 {
                            let l3_phys = (l2_desc as usize) & 0xFFFF_FFFF_F000;
                            let l3_desc = ((l3_phys + l3_idx * 8) as *const u64).read_volatile();
                            let pa = (l3_desc as usize) & 0xFFFF_FFFF_F000;
                            let _ = write!(
                                uart,
                                " L3[{}]={:#018x} => PA={:#010x}",
                                l3_idx, l3_desc, pa
                            );
                        }
                    }
                }
                uart.write_line("");
            }
        }
    }

    // ── Diagnostic: tiler context first 32 bytes ──────────────────────────────
    unsafe {
        use core::fmt::Write as _;
        uart.write_line("mali: fullscreen TilerContext dump (first 32 bytes):");
        let p = tiler_ctx_bo.cpu_va as *const u8;
        for row in 0..2usize {
            let _ = write!(uart, "  tctx+{:#04x}:", row * 16);
            for col in 0..16usize {
                let b = p.add(row * 16 + col).read_volatile();
                let _ = write!(uart, " {:02x}", b);
            }
            uart.write_line("");
        }
    }

    // ── Diagnostic: DCD first 32 bytes (DrawNoCs header) ─────────────────────
    unsafe {
        use core::fmt::Write as _;
        uart.write_line("mali: fullscreen DCD dump (first 32 bytes):");
        let p = dcd_bo.cpu_va as *const u8;
        for row in 0..2usize {
            let _ = write!(uart, "  dcd+{:#04x}:", row * 16);
            for col in 0..16usize {
                let b = p.add(row * 16 + col).read_volatile();
                let _ = write!(uart, " {:02x}", b);
            }
            uart.write_line("");
        }
    }

    // ── Submit and wait ───────────────────────────────────────────────────────
    // run_group_clear handles ENDPT + RUN_FULLSCREEN + RUN_FRAGMENT via the CS
    // ring.  The CS itself (built by build_fullscreen_cs) already emits
    // endpt_fragment_tiler() requesting both endpoints.  The chunk VA lets
    // run_group_clear service the FW's TILER_OOM request (seed the first chunk).
    // Pass 1: VERTEX_TILER (RUN_IDVS + tiler) — polls syncobjs[slot0]; seeds the first
    // tiler-heap chunk for the FW's TILER_OOM.
    let vt_res = csf::run_group_clear(
        base,
        group_as,
        &ring_bo,
        &ring_in_bo,
        &ring_out_bo,
        &suspend_bo,
        &protm_suspend_bo,
        &syncobjs_bo,
        &vt_words[..n_vt],
        tiler_heap_chunk_bo.gpu_va,
        uart,
    );
    uart.write_line("mali: --- VERTEX_TILER pass returned; starting FRAGMENT pass ---");
    // Pass 2: FRAGMENT (RUN_FRAGMENT) — polls syncobjs[slot1] via a slot-1 view BO; no
    // tiler this pass (chunk=0, no OOM). FRAG's SYNC_WAIT64 on slot0 passes immediately
    // (VT signalled it; syncobjs_bo is NOT re-zeroed). Reuses the same ring (sequential).
    let syncobjs_slot1 = mem::Bo {
        cpu_va: syncobjs_bo.cpu_va + SYNC64_STRIDE,
        pa: syncobjs_bo.pa + SYNC64_STRIDE as u64,
        gpu_va: syncobjs_bo.gpu_va + SYNC64_STRIDE as u64,
        len: SYNC64_STRIDE,
    };
    let frag_res = csf::run_group_clear(
        base,
        group_as,
        &ring_bo,
        &ring_in_bo,
        &ring_out_bo,
        &suspend_bo,
        &protm_suspend_bo,
        &syncobjs_slot1,
        &frag_words[..n_frag],
        0,
        uart,
    );
    let run_res = vt_res.and(frag_res);

    // ── Post-stall evidence: did the tiler actually bin? ──────────────────────
    // The CS hangs at the tiler→fragment gate because the tiler endpoint slot never
    // drains (HW #9). To decide whether RUN_FULLSCREEN's tiler work ran at all, re-read
    // the HW-written TilerContext fields (heap_start@word10/40, heap_end@word12/48,
    // completed top/bottom) and the heap chunk (a non-zero polygon list after the 64-byte
    // header = the tiler wrote bins). All-zero ⇒ the tiler never binned (draw/DCD/ctx
    // problem, not scoreboard); non-zero ⇒ tiler ran but the completion signal is stuck.
    unsafe {
        use core::fmt::Write as _;
        let inv = crate::arch::aarch64::invalidate_data_cache_range;
        inv(tiler_ctx_bo.cpu_va, tiler_ctx_bo.cpu_va + 64);
        uart.write_line("mali: POST-STALL TilerContext (64B; HW fills heap_start/end/completed):");
        let p = tiler_ctx_bo.cpu_va as *const u8;
        for row in 0..4usize {
            let _ = write!(uart, "  tctx+{:#04x}:", row * 16);
            for col in 0..16usize {
                let _ = write!(uart, " {:02x}", p.add(row * 16 + col).read_volatile());
            }
            uart.write_line("");
        }
        inv(tiler_heap_chunk_bo.cpu_va, tiler_heap_chunk_bo.cpu_va + 128);
        uart.write_line("mali: POST-STALL tiler heap chunk (128B; non-zero past +0x40 = binned):");
        let c = tiler_heap_chunk_bo.cpu_va as *const u8;
        for row in 0..8usize {
            let _ = write!(uart, "  chunk+{:#04x}:", row * 16);
            for col in 0..16usize {
                let _ = write!(uart, " {:02x}", c.add(row * 16 + col).read_volatile());
            }
            uart.write_line("");
        }
        // geom_buf (tiler_heap_ctx_bo + 4096): RUN_FULLSCREEN writes its generated fullscreen
        // geometry here. Non-zero ⇒ the draw ran the vertex/position stage (binning is the
        // stuck part); all-zero ⇒ RUN_FULLSCREEN produced nothing (draw rejected / hung at start).
        let gbo = tiler_heap_ctx_bo.cpu_va + 4096;
        inv(gbo, gbo + 64);
        uart.write_line(
            "mali: POST-STALL geom_buf (64B; non-zero = RUN_FULLSCREEN generated geometry):",
        );
        let g = gbo as *const u8;
        for row in 0..4usize {
            let _ = write!(uart, "  geom+{:#04x}:", row * 16);
            for col in 0..16usize {
                let _ = write!(uart, " {:02x}", g.add(row * 16 + col).read_volatile());
            }
            uart.write_line("");
        }
        // shader_code first 16 bytes: confirm a real Valhall fragment shader is staged (a
        // zero/stub binary could make the GPU reject the draw before binning).
        inv(shader_code_bo.cpu_va, shader_code_bo.cpu_va + 16);
        let _ = write!(uart, "mali: POST-STALL shader_code+0x00:");
        let s = shader_code_bo.cpu_va as *const u8;
        for col in 0..16usize {
            let _ = write!(uart, " {:02x}", s.add(col).read_volatile());
        }
        uart.write_line("");
    }

    run_res?;

    // ── Invalidate CPU view and sample pixels ─────────────────────────────────
    crate::arch::aarch64::invalidate_data_cache_range(rt_bo.cpu_va, rt_bo.cpu_va + rt_bo.len);
    let samples = unsafe {
        [
            ((rt_bo.cpu_va + sample_offsets[0]) as *const u32).read_volatile(),
            ((rt_bo.cpu_va + sample_offsets[1]) as *const u32).read_volatile(),
            ((rt_bo.cpu_va + sample_offsets[2]) as *const u32).read_volatile(),
        ]
    };
    Ok((rt_bo.pa, samples))
}

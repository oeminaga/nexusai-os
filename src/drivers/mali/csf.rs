//! CSF command stream: instruction encoder + ring bookkeeping (PURE);
//! ring write / doorbell / wait live behind #[cfg(target_os = "none")] (Task 12).
//! Source: icecream95 CSF ISA + Mesa cs_builder.h. Each instruction = 8 bytes (u64).

// Opcodes — TRANSCRIBED from the icecream95 CSF ISA reference and cross-checked
// against Mesa src/panfrost/lib/genxml/cs_builder.h.
// NOTE: these are provisional transcription anchors; confirm against hardware
// bring-up output before treating as production values (Task 6/12).
pub const OP_NOP: u8 = 0x00;
pub const OP_MOVE: u8 = 0x01; // MOVE48 reg, imm48
                              // Fragment-path opcodes (grounding doc, G610-fork CS opcode inventory):
                              // 0x02=MOVE32, 0x03=WAIT, 0x07=Fragment(RUN_FRAGMENT), 0x33=EVADD64 (completion).
pub const OP_MOVE32: u8 = 0x02;
pub const OP_WAIT: u8 = 0x03;
/// LDR/STR — the REAL memory load/store of the CSF ISA (opcodes 0x14/0x15).
/// Register-list form: `0x<opc><base> <Xn>00 <register mask> <simm16>` — base is
/// the first 32-bit (w-index) register of the list, the 16-bit mask selects up to
/// 16 consecutive registers, Xn holds the address, simm16 is 4-aligned. WAIT 0
/// must follow before an LDR result may be read (scoreboard 0).
/// Source: icecream95 CSF ISA. The previous OP_LOAD/OP_STORE = 0x02/0x03 aliases
/// were WRONG — those slots are MOVE32/WAIT, so load64/store64 emitted an
/// immediate-move / a scoreboard-wait instead of touching memory (2026-10-25).
pub const OP_LDR: u8 = 0x14;
pub const OP_STR: u8 = 0x15;
pub const OP_RUN_COMPUTE: u8 = 0x04;
pub const OP_EVADD: u8 = 0x05; // event/seqno add (completion signal)
/// RUN_IDVS: opcode 0x06 per Mesa v10 genxml. Runs an index-driven vertex-shading draw.
pub const OP_RUN_IDVS: u8 = 0x06;
pub const OP_RUN_FRAGMENT: u8 = 0x07;
/// RUN_FULLSCREEN: opcode 0x08 per Mesa v10 genxml. Hardware-confirmed via design spec:
/// first clean run processed 2 instructions cleanly before ENDPT stall (not an IDVS fault).
/// The CS_FATAL=0x40 with QIF=0 seen in dirty-CSG runs is from carry-over fault state, not
/// this opcode. Source: Mesa v10.xml + docs/superpowers/specs/2026-06-26-mali-run-fullscreen.md
pub const OP_RUN_FULLSCREEN: u8 = 0x08;
/// FINISH_TILING: complete the tiler pass before RUN_FULLSCREEN (opcode 0x09, Mesa v10 genxml).
/// CS FINISH_TILING field layout: Progress Increment@bit32, Opcode@bits[63:56].
/// Requests CS_TILER_RES alongside RUN_FULLSCREEN for tiler-backed fullscreen draws.
pub const OP_FINISH_TILING: u8 = 0x09;
/// FINISH_FRAGMENT: opcode 0x0B in official Mesa v10.xml.
pub const OP_FINISH_FRAGMENT: u8 = 0x0B;
/// SLOT: icecream95's name for the instruction Mesa v10.xml calls SET_SB_ENTRY
/// (opcode 0x17 = decimal 23 — the old 0x23 was a decimal/hex transcription slip;
/// no CS instruction exists at 0x23). Alias of OP_SET_SB_ENTRY; see its comment
/// for the field layout. Corrected 2026-10-25.
pub const OP_SLOT: u8 = OP_SET_SB_ENTRY;
/// ENDPT: enable endpoint types for this CS (opcode 0x22).
/// Low bits: bit0=compute, bit1=fragment, bit2=vertex1, bit3=vertex2.
/// Source: icecream95 Mali CSF ISA — https://icecream95.gitlab.io/the-mali-csf-command-stream-instruction-set.html
/// NOTE: an earlier external review mis-labelled this as BRANCH; icecream95 is authoritative.
pub const OP_ENDPT: u8 = 0x22;
/// ERROR_BARRIER: flush scoreboard + signal completion fence (opcode 0x2F).
/// Source: panthor_sched.c (CSF_INSTR_TYPE_ERROR_BARRIER).
pub const OP_ERROR_BARRIER: u8 = 0x2F;
/// FLUSH_CACHE2 (opcode 36 = 0x24): clean/invalidate GPU caches so writes land in DRAM.
/// v10.xml `CS FLUSH_CACHE2`: L2 Flush Mode@[3:0], LSC Flush Mode@[7:4], Other Flush Mode@[11:8],
/// Wait Mask@[31:16], Latest Flush ID@[47:40] (register), Signal slot@[51:48], Opcode@[63:56].
/// CS Flush Mode: None=0, Clean=1, Clean+Invalidate=3. FLUSH_CACHE2 is ALWAYS asynchronous —
/// it signals `signal_slot` on completion, so the CS must WAIT on that slot.
pub const OP_FLUSH_CACHE2: u8 = 0x24;
/// HEAP_SET: bind a kernel heap context to the CSF hardware heap register (opcode 0x30 = 48).
///
/// CS HEAP_SET field layout (Mesa v10.xml `CS HEAP_SET` struct, confirmed 2026-06-27):
///   Address @ bits [47:40] — staging register number holding the 64-bit kernel heap context VA
///   Opcode  @ bits [63:56] — 0x30 (= 48 decimal; value "HEAP_SET" in v10.xml CS Opcode enum)
///
/// Source: Mesa src/panfrost/genxml/v10.xml — `<value name="HEAP_SET" value="48"/>` and
///   `<struct name="CS HEAP_SET" size="2">` with `<field name="Address" size="8" start="40">`.
/// Usage: `cs_heap_set(b, address_reg)` in Mesa cs_builder.h; emitted once per queue init
///   before any draw that uses tiling. The register must be loaded with the kernel heap context
///   VA (our `heap_set_ctx_bo.gpu_va`) via a preceding MOV48.
pub const OP_HEAP_SET: u8 = 0x30;
/// HEAP_OPERATION — vertex/tiler/fragment render-pass markers on the bound heap.
///
/// CS HEAP_OPERATION field layout (Mesa v10.xml `CS HEAP_OPERATION` struct, confirmed
/// 2026-06-27):
///   Wait Mask   @ bits [31:16]
///   Operation   @ bits [34:32] — `CS Heap Operation`: VERTEX_TILER_STARTED=0,
///                                 VERTEX_TILER_COMPLETED=1, FRAGMENT_COMPLETED=3
///   Signal slot @ bits [51:48]
///   Opcode      @ bits [63:56] — 0x31 (= 49 decimal; value "HEAP_OPERATION")
///
/// Source: Mesa src/panfrost/genxml/v10.xml `<value name="HEAP_OPERATION" value="49"/>` +
///   `<struct name="CS HEAP_OPERATION" size="2">`; cs_builder.h `cs_heap_operation`/`cs_vt_*`.
pub const OP_HEAP_OPERATION: u8 = 0x31;
/// `CS Heap Operation` enum values (v10.xml).
pub const HEAP_OP_VERTEX_TILER_STARTED: u8 = 0;
pub const HEAP_OP_VERTEX_TILER_COMPLETED: u8 = 1;
/// SET_SB_ENTRY — select which scoreboard entry the endpoint tasks (RUN_FULLSCREEN,
/// FINISH_TILING, RUN_FRAGMENT) signal on completion (opcode 23 = 0x17). Mandatory before
/// the first endpoint task: a fresh CS has no defined endpoint SB entry, so a WAIT would
/// hang on a slot nothing signals. v10.xml `CS SET_SB_ENTRY`: Endpoint entry@bits[3:0],
/// Other Entry@bits[7:4], Opcode@bits[63:56].
pub const OP_SET_SB_ENTRY: u8 = 0x17;
/// Endpoint scoreboard slot for the single-CS draw = `SB_ITER(0)` = `PANVK_SB_ITER_START`
/// (panvk_cmd_buffer.h: LS=0, DEFERRED_SYNC=1, DEFERRED_FLUSH=2, ITER_START=3). The endpoint
/// tasks signal this slot; the tiler→fragment and pre-sync WAITs drain `1<<3 = 0x08`.
pub const ENDPOINT_SB_SLOT: u8 = 3;
/// Load/store ("other") scoreboard slot = `SB_ID(LS)` = 0 (panvk_cmd_buffer.h).
pub const LS_SB_SLOT: u8 = 0;
/// Deferred-sync scoreboard slot = `SB_ID(DEFERRED_SYNC)` = 1 (panvk_cmd_buffer.h). panvk's
/// `vt_end` defers on the tiler iter slot and signals this slot; the fragment gate waits on it.
pub const DEFERRED_SYNC_SB_SLOT: u8 = 1;
pub const OP_EVADD64: u8 = 0x33;
pub const OP_SYNC_WAIT64: u8 = 0x35;
/// panvk PANVK_CS_REG_SUBQUEUE_CTX_START — CS reg pair r90:r91 holds the subqueue-context VA.
pub const SUBQUEUE_CTX_REG: u8 = 90;

fn enc(opcode: u8, dst: u8, payload: u64) -> u64 {
    ((opcode as u64) << 56) | ((dst as u64) << 48) | (payload & 0x0000_FFFF_FFFF_FFFF)
}

pub struct CsBuilder<'a> {
    buf: &'a mut [u64],
    n: usize,
}

impl<'a> CsBuilder<'a> {
    pub fn new(buf: &'a mut [u64]) -> Self {
        Self { buf, n: 0 }
    }
    fn push(&mut self, w: u64) {
        if self.n < self.buf.len() {
            self.buf[self.n] = w;
            self.n += 1;
        }
    }
    pub fn nop(&mut self) {
        self.push(enc(OP_NOP, 0, 0));
    }
    pub fn mov(&mut self, reg: u8, imm: u64) {
        self.push(enc(OP_MOVE, reg, imm));
    }
    /// LDR {dst pair}, [X(addr_reg)]: load 64 bits into w[dst_reg]:w[dst_reg+1]
    /// (register-list encoding: base=dst_reg, mask=0b11, simm16=0). Follow with
    /// WAIT on scoreboard 0 before reading the result.
    pub fn load64(&mut self, dst_reg: u8, addr_reg: u8) {
        self.push(
            ((OP_LDR as u64) << 56)
                | ((dst_reg as u64) << 48)
                | ((addr_reg as u64) << 40)
                | (0b11u64 << 16),
        );
    }
    /// STR {src pair}, [X(addr_reg)]: store 64 bits from w[src_reg]:w[src_reg+1].
    pub fn store64(&mut self, src_reg: u8, addr_reg: u8) {
        self.push(
            ((OP_STR as u64) << 56)
                | ((src_reg as u64) << 48)
                | ((addr_reg as u64) << 40)
                | (0b11u64 << 16),
        );
    }
    pub fn evadd(&mut self, addr_reg: u8, value: u32) {
        self.push(enc(OP_EVADD, addr_reg, value as u64));
    }
    /// RUN_COMPUTE (opcode 0x04): dispatch the bound compute task. Fields per v10.xml
    /// `CS RUN_COMPUTE` (NOT a register operand — the prior `enc(.., srt_reg, ..)` was wrong):
    ///   Task Increment @[13:0], Task Axis @[15:14], SRT Select @[41:40], SPD Select @[43:42],
    ///   TSD Select @[45:44], FAU Select @[47:46], Opcode @[63:56].
    /// `task_axis`: X=0/Y=1/Z=2. Resource selects index the COMPUTE SR file (panvk uses 0,0,0,0).
    /// The dispatch size comes from the COMPUTE SR registers WG_SIZE(33) + JOB_SIZE_X/Y/Z(37/38/39).
    /// Source: Mesa src/panfrost/genxml/cs_builder.h `cs_run_compute`; v10.xml CS RUN_COMPUTE.
    pub fn run_compute(
        &mut self,
        task_increment: u32,
        task_axis: u8,
        srt_sel: u8,
        spd_sel: u8,
        tsd_sel: u8,
        fau_sel: u8,
    ) {
        self.push(
            ((OP_RUN_COMPUTE as u64) << 56)
                | ((task_increment as u64) & 0x3FFF)
                | (((task_axis & 0x3) as u64) << 14)
                | (((srt_sel & 0x3) as u64) << 40)
                | (((spd_sel & 0x3) as u64) << 42)
                | (((tsd_sel & 0x3) as u64) << 44)
                | (((fau_sel & 0x3) as u64) << 46),
        );
    }
    /// MOVE32 reg <- imm32 (opcode 0x02; dst @55:48, imm @31:0).
    pub fn mov32(&mut self, reg: u8, imm: u32) {
        self.push(((OP_MOVE32 as u64) << 56) | ((reg as u64) << 48) | (imm as u64));
    }
    /// WAIT on scoreboard mask (opcode 0x03; mask @23:16, 8 bits for v10).
    /// v10 CS_MAX_SB_COUNT=8 → use 0xFF for "all scoreboards". Passing 0xFFFF
    /// overflows into reserved bits and triggers CS_FATAL (0x349 underflow).
    pub fn wait(&mut self, mask: u16) {
        self.push(((OP_WAIT as u64) << 56) | (((mask & 0xFF) as u64) << 16));
    }
    /// RUN_FRAGMENT: launch the clear-only fragment pass.
    ///
    /// CS RUN_FRAGMENT field layout (Mesa v10 genxml / cs_builder.h):
    ///   Enable TEM (Tile Enable Map)  @ bit 0
    ///   Tile Order                    @ bits 4..7  (0 = Z order)
    ///   Progress Increment            @ bit 32
    ///   Opcode                        @ bits 56..63
    /// panvk `cs_run_fragment` sets neither TEM nor progress for a clear, so emit
    /// ONLY the opcode: Tile Order = Z order = 0, Enable TEM = 0, no progress bit.
    /// (Keep TEM clear: RK3588 faults/stalls when TEM is set without a tile
    /// enable-map payload. The previous `1<<32` was a stray Progress Increment bit.)
    pub fn run_fragment(&mut self) {
        self.push((OP_RUN_FRAGMENT as u64) << 56);
    }
    /// RUN_FULLSCREEN: run a fullscreen draw using a DCD staging register.
    ///
    /// CS RUN_FULLSCREEN field layout (Mesa v10 genxml / cs_builder.h `cs_run_fullscreen`):
    ///   Flags Override      @ bits [31:0]   — pipeline flags written over descriptor defaults
    ///   Progress Increment  @ bit 32        — NOT set here; no progress tracking for clear use
    ///   DCD                 @ bits [47:40]  — staging register number holding the DCD pointer
    ///   Opcode              @ bits [63:56]  — 0x08
    ///
    /// Encoding: `(0x08 << 56) | (dcd_reg << 40) | flags_override`
    pub fn run_fullscreen(&mut self, flags_override: u32, dcd_reg: u8) {
        self.push(
            ((OP_RUN_FULLSCREEN as u64) << 56) | ((dcd_reg as u64) << 40) | (flags_override as u64),
        );
    }
    /// RUN_IDVS (opcode 0x06): run an index-driven vertex-shading draw. Reads draw state from the
    /// IDVS State Registers (TILER_CTX/SCISSOR/TILER_FLAGS/SPDs/DCD0..2/ZSD/BLEND/counts), NOT a DCD
    /// pointer. Encoding (v10 genxml CS RUN_IDVS): Opcode@56, flags_override@0, malloc_enable@33,
    /// frag_srt_select@38. Grounded vs panvk cs_run_idvs + the captured reference trace.
    pub fn run_idvs(&mut self, flags_override: u32, malloc_enable: bool, frag_srt_select: bool) {
        let mut w = (OP_RUN_IDVS as u64) << 56 | (flags_override as u64);
        if malloc_enable {
            w |= 1u64 << 33;
        }
        if frag_srt_select {
            w |= 1u64 << 38;
        }
        self.push(w);
    }
    /// FINISH_TILING: signal that the tiler pass is complete (opcode 0x09, Mesa v10 genxml).
    ///
    /// CS FINISH_TILING field layout:
    ///   Progress Increment  @ bit 32        — NOT set here
    ///   Opcode              @ bits [63:56]  — 0x09
    ///
    /// Encoding: `0x09 << 56`
    pub fn finish_tiling(&mut self) {
        self.push((OP_FINISH_TILING as u64) << 56);
    }
    /// REQ_RESOURCE / ENDPT for a tiler-backed fullscreen pass (opcode 0x22).
    ///
    /// CS REQ_RESOURCE (ENDPT) resource bits (Mesa v10.xml):
    ///   bit0 = Compute, bit1 = Fragment, bit2 = Tiler, bit3 = IDVS
    ///
    /// For RUN_FULLSCREEN we need Fragment (bit1) + Tiler (bit2) = 0x06.
    /// Encoding: `0x2200000000000006`
    pub fn endpt_fragment_tiler(&mut self) {
        self.push(((OP_ENDPT as u64) << 56) | 0x6);
    }
    /// REQ_RESOURCE / ENDPT for the combined RUN_FULLSCREEN + RUN_FRAGMENT stream (opcode 0x22).
    ///
    /// `RUN_FULLSCREEN` is an **IDVS** task: it runs through the IDVS pipeline to generate the
    /// fullscreen primitive and feed the tiler, so it needs **IDVS(bit3) | Tiler(bit2)**
    /// (panvk's VERTEX_TILER subqueue holds `CS_IDVS_RES | CS_TILER_RES`, and `cs_run_fullscreen`
    /// adds Tiler). The subsequent `RUN_FRAGMENT` needs **Fragment(bit1)**. Our prior `0x06`
    /// (Fragment|Tiler) OMITTED IDVS → RUN_FULLSCREEN had no granted endpoint and parked with
    /// `CSG_EP_CURRENT=0`, binning nothing, no fault. bits: IDVS|Tiler|Fragment = 0x0E.
    pub fn endpt_idvs_tiler_fragment(&mut self) {
        self.push(((OP_ENDPT as u64) << 56) | 0x0E);
    }
    /// REQ_RESOURCE / ENDPT for a VERTEX_TILER-only pass: IDVS(bit3) | Tiler(bit2) = 0x0C.
    /// Used by the two-subqueue split (build_vt_cs) — the VT pass runs RUN_IDVS + the tiler
    /// and must NOT hold the Fragment endpoint (that lives on the separate FRAGMENT pass).
    /// A single CS holding all of IDVS|Tiler|Fragment (0x0E) does not complete FINISH_TILING
    /// (syncobj timeout every boot); panvk keeps the fragment endpoint on its own subqueue.
    pub fn endpt_idvs_tiler(&mut self) {
        self.push(((OP_ENDPT as u64) << 56) | 0x0C);
    }
    /// FINISH_FRAGMENT: complete the launched fragment pass.
    ///
    /// Official Mesa v10.xml: opcode 0x0B; bit0 increments Fragment Completed.
    /// Wait mask, heap chunk fields, and signal slot are left zero for this
    /// clear-only diagnostic.
    pub fn finish_fragment(&mut self) {
        self.push(((OP_FINISH_FRAGMENT as u64) << 56) | 1);
    }
    /// FLUSH_CACHE2: clean GPU L2 + LSC so render-target/polygon-list writes reach DRAM.
    /// Mirrors panvk `cs_flush_caches(CLEAN, CLEAN, NONE, flush_id, async)`. Always asynchronous:
    /// signals `signal_slot` on completion (the caller must WAIT on it). `flush_id_reg` holds the
    /// last-seen flush id (0 forces a flush). `l2`/`lsc`: 0=None, 1=Clean, 3=Clean+invalidate.
    /// Encoding: (0x24<<56)|(signal_slot<<48)|(flush_id_reg<<40)|(wait_mask<<16)|(other<<8)|(lsc<<4)|l2.
    pub fn flush_cache2(&mut self, l2: u8, lsc: u8, flush_id_reg: u8, signal_slot: u8) {
        self.push(
            ((OP_FLUSH_CACHE2 as u64) << 56)
                | (((signal_slot & 0xF) as u64) << 48)
                | ((flush_id_reg as u64) << 40)
                | (((lsc & 0xF) as u64) << 4)
                | ((l2 & 0xF) as u64),
        );
    }
    /// REQ_RESOURCE / ENDPT for fragment-only clear pass (opcode 0x22, Fragment=bit1=2).
    /// v10.xml CS REQ_RESOURCE: bit0=Compute, bit1=Fragment, bit2=Tiler, bit3=IDVS.
    /// Clear-only pass: Fragment=1 only — do NOT set Tiler=bit2; the CSG has no tiler
    /// descriptor allocated (tiler addr=0). Requesting tiler resources with no tiler
    /// context causes TILE_RANGE_FAULT. panvk: cs_req_res(b, CS_FRAG_RES=BITFIELD_BIT(1)).
    /// Encoding: 0x2200000000000002
    pub fn endpt_fragment(&mut self) {
        self.push(((OP_ENDPT as u64) << 56) | 0x2);
    }
    /// REQ_RESOURCE / ENDPT for a compute-only dispatch (opcode 0x22, Compute=bit0=0x01).
    /// v10.xml CS REQ_RESOURCE: bit0=Compute, bit1=Fragment, bit2=Tiler, bit3=IDVS.
    /// A RUN_COMPUTE dispatch needs ONLY Compute (modes=0x01) — no tiler/fragment/IDVS. The
    /// CSG already grants the compute endpoint (CSG_IN_ALLOW_COMPUTE = shader_present,
    /// ep_req compute=shader_cores), so this ENDPT binds it for the stream. panvk: the COMPUTE
    /// subqueue holds CS_COMPUTE_RES = BITFIELD_BIT(0). Encoding: 0x2200000000000001.
    pub fn endpt_compute(&mut self) {
        self.push(((OP_ENDPT as u64) << 56) | 0x1);
    }
    /// HEAP_SET: bind a kernel heap context VA to the CSF heap register (opcode 0x30).
    ///
    /// CS HEAP_SET field layout (Mesa v10.xml `CS HEAP_SET`, confirmed 2026-06-27):
    ///   Address @ bits [47:40] — register number holding the 64-bit heap context GPU VA
    ///   Opcode  @ bits [63:56] — 0x30 (HEAP_SET = 48)
    ///
    /// Encoding: `(0x30 << 56) | (addr_reg << 40)`.
    /// The register must have been loaded with the heap context VA via a preceding MOV48.
    /// Emit this once per CS queue init, before the first ENDPT + RUN_FULLSCREEN.
    ///
    /// Source: Mesa src/panfrost/genxml/v10.xml CS Opcode enum "HEAP_SET" value=48 and
    ///   CS HEAP_SET struct Address@40; cs_builder.h `cs_heap_set()`.
    pub fn heap_set(&mut self, addr_reg: u8) {
        self.push(((OP_HEAP_SET as u64) << 56) | ((addr_reg as u64) << 40));
    }
    /// HEAP_OPERATION (opcode 0x31): emit a render-pass heap marker (`operation` =
    /// `HEAP_OP_*`) on the currently-bound heap (the context set by [`Self::heap_set`]).
    ///
    /// Encoding (v10.xml `CS HEAP_OPERATION`): Operation@bits[34:32], Opcode@bits[63:56].
    /// `cs_now()` semantics (the synchronous panvk default): Wait Mask = 0, Signal slot = 0.
    /// On PAN_ARCH=10 `cs_apply_async` treats HEAP_OPERATION with wait_mask==0 as synchronous,
    /// so the signal slot is forced to 0 (cs_builder.h `cs_apply_async`).
    ///
    /// Source: Mesa cs_builder.h `cs_heap_operation(b, op, cs_now())`.
    pub fn heap_operation(&mut self, operation: u8) {
        self.push(((OP_HEAP_OPERATION as u64) << 56) | (((operation & 0x7) as u64) << 32));
    }
    /// `cs_vt_start`: open the vertex/tiler render pass on the bound heap. Must precede the
    /// tiler run (RUN_FULLSCREEN); panvk emits it at the end of `get_tiler_desc`.
    pub fn vt_start(&mut self) {
        self.heap_operation(HEAP_OP_VERTEX_TILER_STARTED);
    }
    /// `cs_vt_end`: close the vertex/tiler render pass (synchronous form, `cs_now`).
    pub fn vt_end(&mut self) {
        self.heap_operation(HEAP_OP_VERTEX_TILER_COMPLETED);
    }
    /// HEAP_OPERATION with an async (deferred) scoreboard op — `cs_defer(wait_mask, signal_slot)`.
    ///
    /// Encoding (v10.xml `CS HEAP_OPERATION`): Wait Mask@[31:16], Operation@[34:32],
    /// Signal slot@[51:48], Opcode@[63:56]. With wait_mask != 0 the op is asynchronous: it
    /// waits for `wait_mask` scoreboard slots to drain, executes, then signals `signal_slot`.
    pub fn heap_operation_deferred(&mut self, operation: u8, wait_mask: u16, signal_slot: u8) {
        self.push(
            ((OP_HEAP_OPERATION as u64) << 56)
                | (((signal_slot & 0xF) as u64) << 48)
                | (((operation & 0x7) as u64) << 32)
                | ((wait_mask as u64) << 16),
        );
    }
    /// `cs_vt_end(b, cs_defer(SB_WAIT_ITER(x), SB_ID(DEFERRED_SYNC)))` — panvk's `flush_tiling`
    /// form (PAN_ARCH<11): wait on the tiler endpoint slot, signal DEFERRED_SYNC. Must be
    /// emitted AFTER `finish_tiling` (panvk order). The subsequent WAIT on `signal_slot` gates
    /// the fragment phase on the tiler completing — the single-stream equivalent of panvk's
    /// cross-subqueue SYNC_WAIT64 on the vertex/tiler sync object.
    pub fn vt_end_deferred(&mut self, tiler_wait_mask: u16, signal_slot: u8) {
        self.heap_operation_deferred(HEAP_OP_VERTEX_TILER_COMPLETED, tiler_wait_mask, signal_slot);
    }
    /// SET_SB_ENTRY (opcode 0x17): select the endpoint + "other"(LS) scoreboard entries.
    ///
    /// Encoding (v10.xml `CS SET_SB_ENTRY`): Endpoint entry@[3:0], Other Entry@[7:4],
    /// Opcode@[63:56]. On v10 both entries are set together (cs_set_scoreboard_entry).
    /// Emit once before the first endpoint task so RUN_FULLSCREEN/FINISH_TILING/RUN_FRAGMENT
    /// signal a defined slot that the subsequent WAIT can drain.
    pub fn set_sb_entry(&mut self, endpoint: u8, other: u8) {
        self.push(
            ((OP_SET_SB_ENTRY as u64) << 56)
                | (((other & 0xF) as u64) << 4)
                | ((endpoint & 0xF) as u64),
        );
    }
    /// ERROR_BARRIER: completion fence + scoreboard flush (opcode 0x2F).
    pub fn error_barrier(&mut self) {
        self.push((OP_ERROR_BARRIER as u64) << 56);
    }
    /// SYNC_ADD64: atomically add the value in `val_reg` to the u64 at `[addr_reg]`.
    /// SYNC_ADD64: atomically add the value in `val_reg` to the u64 at `[addr_reg]`.
    /// Encoding per panthor_sched.c (panthor_cs_emit_sync_add64, authoritative kernel driver):
    ///   [63:56]=0x33 [55:48]=0x00 [47:40]=addr_reg [39:32]=val_reg [31:0]=1
    /// byte[55:48] is 0x00, NOT 0x01 — icecream95 ISA note was wrong; panthor source confirmed.
    pub fn sync_add64(&mut self, addr_reg: u8, val_reg: u8) {
        self.push(
            ((OP_EVADD64 as u64) << 56) | ((addr_reg as u64) << 40) | ((val_reg as u64) << 32) | 1,
        );
    }
    /// SYNC_WAIT64 (opcode 0x35): block the CS until the u64 at [addr_reg:addr_reg+1] is GREATER
    /// than the value in ref_reg. v10.xml CS SYNC_WAIT64: Error Reject@0, Condition@28 (GREATER=1),
    /// Data(ref reg)@32, Address(base reg)@40, Opcode@56. Synchronous (no scoreboard fields).
    /// Source: Mesa src/panfrost/genxml/v10.xml `CS SYNC_WAIT64`; cs_builder.h cs_sync64_wait.
    pub fn sync_wait64(&mut self, addr_reg: u8, ref_reg: u8) {
        const COND_GREATER: u64 = 1;
        self.push(
            ((OP_SYNC_WAIT64 as u64) << 56)
                | ((addr_reg as u64) << 40)
                | ((ref_reg as u64) << 32)
                | (COND_GREATER << 28),
        );
    }
    /// EVADD64 (legacy single-register form).
    pub fn evadd64(&mut self, addr_reg: u8) {
        self.push(((OP_EVADD64 as u64) << 56) | ((addr_reg as u64) << 40) | 1);
    }
    pub fn len(&self) -> usize {
        self.n
    }
    pub fn is_empty(&self) -> bool {
        self.n == 0
    }
}

/// CSF queue ring bookkeeping. `insert`/`extract` are byte offsets that wrap at
/// `size_bytes`. Source: panthor `panthor_sched.c` queue iface (input.insert,
/// output.extract). One slot is kept reserved so insert==extract means empty.
#[derive(Copy, Clone, Debug)]
pub struct Ring {
    pub size_bytes: u32,
    pub insert: u32,
    pub extract: u32,
}

impl Ring {
    pub fn is_empty(&self) -> bool {
        self.insert == self.extract
    }
    pub fn space_bytes(&self) -> u32 {
        // usable space = size - 1 - used
        let used = self.insert.wrapping_sub(self.extract) % self.size_bytes;
        self.size_bytes - 1 - used
    }
    pub fn advance_insert(&mut self, bytes: u32) {
        self.insert = (self.insert + bytes) % self.size_bytes;
    }
    pub fn doorbell_pending(&self) -> bool {
        !self.is_empty()
    }
}

/// CSF scheduling-interface field offsets and request bits — TRANSCRIBED
/// VERBATIM from panthor `panthor_fw.h` (torvalds/linux master). These are the
/// nested Global -> CSG -> CS interfaces; see the grounding memory
/// `mali-csf-csg-as-grounding-2026-06-22`. PURE constants (host-mountable).
pub mod iface {
    // CSF_GROUP_CONTROL_OFFSET / CSF_STREAM_CONTROL_OFFSET (panthor_fw.c).
    pub const GROUP_CONTROL_OFFSET: usize = 0x1000;
    pub const STREAM_CONTROL_OFFSET: usize = 0x40;

    // panthor_fw_global_control_iface (version-first): input_va@8, output_va@C.
    pub const GLB_CTRL_GROUP_NUM: usize = 0x10;
    pub const GLB_CTRL_GROUP_STRIDE: usize = 0x14;

    // panthor_fw_csg_control_iface (features-first): input_va@4, output_va@8.
    pub const CSG_CTRL_INPUT_VA: usize = 0x4;
    pub const CSG_CTRL_OUTPUT_VA: usize = 0x8;
    pub const CSG_CTRL_SUSPEND_SIZE: usize = 0xC;
    pub const CSG_CTRL_PROTM_SUSPEND_SIZE: usize = 0x10;
    pub const CSG_CTRL_STREAM_NUM: usize = 0x14;
    pub const CSG_CTRL_STREAM_STRIDE: usize = 0x18;

    // panthor_fw_cs_control_iface (features-first): input_va@4, output_va@8.
    pub const CS_CTRL_INPUT_VA: usize = 0x4;
    pub const CS_CTRL_OUTPUT_VA: usize = 0x8;

    // panthor_fw_csg_input_iface byte offsets (panthor_fw.h, corrected 2026-06-23):
    // 0x00 req, 0x04 ack_irq_mask, 0x08 doorbell_req, 0x0C cs_irq_ack,
    // 0x10 reserved[4], 0x20 allow_compute(u64), 0x28 allow_fragment(u64),
    // 0x30 allow_other(u32), 0x34 endpoint_req(u32), 0x38 endpoint_req2(u64),
    // 0x40 suspend_buf(u64), 0x48 protm_suspend_buf(u64),
    // 0x50 config(u32)=AS-slot, 0x54 iter_trace_config(u32).
    // History: writing to 0x0C set cs_irq_ack, not config → firmware saw config=0
    // → always used AS0 for ring fetch → AS0 translation fault at ring VA.
    pub const CSG_IN_REQ: usize = 0x00;
    pub const CSG_IN_ACK_IRQ_MASK: usize = 0x04;
    pub const CSG_IN_DOORBELL_REQ: usize = 0x08;
    pub const CSG_IN_CS_IRQ_ACK: usize = 0x0C; // read-back only; do not write
    pub const CSG_IN_ALLOW_COMPUTE: usize = 0x20; // u64
    pub const CSG_IN_ALLOW_FRAGMENT: usize = 0x28; // u64
    pub const CSG_IN_ALLOW_OTHER: usize = 0x30; // u32
    pub const CSG_IN_ENDPOINT_REQ: usize = 0x34; // u32 (legacy, iface < 4.0)
    pub const CSG_IN_ENDPOINT_REQ2: usize = 0x38; // u64 (iface >= 4.0)
    pub const CSG_IN_SUSPEND_BUF: usize = 0x40; // u64
    pub const CSG_IN_PROTM_SUSPEND_BUF: usize = 0x48; // u64
    pub const CSG_IN_CONFIG: usize = 0x50; // u32 — AS slot index (panthor_vm_as())
    pub const CSG_IN_ITER_TRACE_CONFIG: usize = 0x54; // u32

    // panthor_fw_csg_output_iface byte offsets (panthor_fw.h, confirmed from kernel source):
    // ack@0x00, reserved1@0x04, doorbell_ack@0x08, cs_irq_req@0x0C,
    // status_endpoint_current@0x10, status_endpoint_req@0x14, status_state@0x18, resource_dep@0x1C
    pub const CSG_OUT_ACK: usize = 0x00;
    pub const CSG_OUT_DOORBELL_ACK: usize = 0x08;
    pub const CSG_OUT_STATUS_EP_CURRENT: usize = 0x10; // granted endpoints (same fmt as endpoint_req)
    pub const CSG_OUT_STATUS_EP_REQ: usize = 0x14; // requested endpoints (echo from MCU)
    pub const CSG_OUT_STATUS_STATE: usize = 0x18;
    pub const CSG_STATUS_STATE_IS_IDLE: u32 = 1 << 0;

    // CSG req bits (panthor CSG_*).
    pub const CSG_STATE_MASK: u32 = 0x7;
    pub const CSG_STATE_START: u32 = 1;
    pub const CSG_STATE_TERMINATE: u32 = 0; // INACTIVE — panthor CSG_STATE_INACTIVE; requesting INACTIVE is the terminate request
    pub const CSG_ENDPOINT_CONFIG: u32 = 1 << 4;
    pub const CSG_STATUS_UPDATE: u32 = 1 << 5; // PANTHOR_FW_CSG_REQ_STATUS_UPDATE

    /// Return `(want, mask)` for polling `CSG_OUT_ACK` after writing `CSG_IN_REQ`.
    ///
    /// `CSG_ENDPOINT_CONFIG` is a toggle/event bit. If the current ACK already has
    /// the bit set, the next request clears it; waiting unconditionally for the bit
    /// to be set again reports a false `GlbAckTimeout` even when firmware accepted
    /// the request.
    pub const fn csg_ack_expectation(csg_req: u32) -> (u32, u32) {
        let mask = CSG_STATE_MASK | CSG_ENDPOINT_CONFIG;
        (csg_req & mask, mask)
    }

    /// endpoint_req encode (panthor CSG_EP_REQ_COMPUTE/FRAGMENT/TILER/PRIORITY).
    pub fn ep_req(compute: u8, fragment: u8, tiler: u8, priority: u8) -> u32 {
        (compute as u32)
            | (((fragment as u32) << 8) & 0x0000_FF00)
            | (((tiler as u32) << 16) & 0x000F_0000)
            | (((priority as u32) << 28) & 0xF000_0000)
    }

    // panthor_fw_cs_input_iface byte offsets (panthor_fw.h, VERBATIM):
    //   req@0x00 config@0x04 reserved1@0x08 ack_irq_mask@0x0C
    //   ringbuf_base@0x10(u64) ringbuf_size@0x18(u32) reserved2@0x1C
    //   heap_start@0x20(u64) heap_end@0x28(u64)
    //   ringbuf_input@0x30(u64,FW VA) ringbuf_output@0x38(u64,FW VA)
    // NOTE: there is NO `insert` field in cs_input — insert/extract live in the
    // ringbuf_input/output (QIF) pages. The earlier layout (input@0x18,
    // output@0x20, insert@0x28, size@0x30, ack_irq@0x08) was scrambled and
    // corrupted the firmware-owned heap_start/heap_end/ringbuf_* fields → MCU FATAL.
    pub const CS_IN_REQ: usize = 0x00;
    pub const CS_IN_CONFIG: usize = 0x04;
    pub const CS_IN_ACK_IRQ_MASK: usize = 0x0C; // u32
    pub const CS_IN_RINGBUF_BASE: usize = 0x10; // u64 — GPU VA of ring buffer (group AS)
    pub const CS_IN_RINGBUF_SIZE: usize = 0x18; // u32 — ring buffer size in bytes
    pub const CS_IN_HEAP_START: usize = 0x20; // u64 — tiler heap start (0 = none)
    pub const CS_IN_HEAP_END: usize = 0x28; // u64 — tiler heap end (0 = none)
    pub const CS_IN_RINGBUF_INPUT: usize = 0x30; // u64 — FW VA of insert/extract page (AS0)
    pub const CS_IN_RINGBUF_OUTPUT: usize = 0x38; // u64 — FW VA of extract/active page (AS0)

    // panthor_fw_cs_output_iface byte offsets (panthor_fw.h, panthor_sched.c).
    // Layout: ack@0x00, status_cmd_ptr@0x40(u64), status_wait@0x48, status_req_resource@0x4C,
    // status_wait_sync_ptr@0x50(u64), status_wait_sync_value@0x58, status_scoreboards@0x5C,
    // status_blocked_reason@0x60, fault@0x80, fatal@0x84, fault_info@0x88(u64),
    // fatal_info@0x90(u64). Note: 0x10/0x14 are reserved — fault/fatal are at 0x80/0x84.
    pub const CS_OUT_ACK: usize = 0x00;
    pub const CS_OUT_STATUS_CMD_PTR: usize = 0x40; // u64
    pub const CS_OUT_STATUS_WAIT: usize = 0x48; // u32
    pub const CS_OUT_STATUS_REQ_RESOURCE: usize = 0x4C; // u32
    pub const CS_OUT_WAIT_SYNC_PTR: usize = 0x50; // u64 — ptr when blocked=SYNC_WAIT
    pub const CS_OUT_WAIT_SYNC_VALUE: usize = 0x58; // u32
    pub const CS_OUT_STATUS_SCOREBOARDS: usize = 0x5C; // u32
    pub const CS_OUT_STATUS_BLOCKED_REASON: usize = 0x60; // u32
    pub const CS_OUT_FAULT: usize = 0x80; // was wrongly 0x10 — real fault record at 0x80
    pub const CS_OUT_FATAL: usize = 0x84; // was wrongly 0x14 — real fatal record at 0x84
    pub const CS_OUT_FAULT_INFO: usize = 0x88; // u64
    pub const CS_OUT_FATAL_INFO: usize = 0x90; // u64
                                               // CS_FATAL event bit in CS_OUT_ACK (observed: 0x40000011 = CS_FATAL|CS_STATE_START).
    pub const CS_FATAL_EVENT: u32 = 1 << 30;
    /// CS_TILER_OOM event bit in CS_OUT_ACK / CS_IN_REQ (panthor `CS_TILER_OOM`,
    /// kbase `CS_REQ_TILER_OOM` shift 26). The FW raises this (ack bit toggles vs req)
    /// when the bound tiler heap needs a chunk; the host writes a chunk into
    /// CS_IN_HEAP_START/END and acks by matching the req bit, then re-rings the doorbell.
    pub const CS_TILER_OOM: u32 = 1 << 26;
    /// CS output: FW-reported heap context VA at OOM time (kbase CS_HEAP_ADDRESS=0xD0). u64.
    pub const CS_OUT_HEAP_ADDRESS: usize = 0xD0;

    // CS req bits (panthor CS_*, panthor_fw.h).
    pub const CS_STATE_MASK: u32 = 0x7;
    pub const CS_STATE_START: u32 = 1;
    pub const CS_EXTRACT_EVENT: u32 = 1 << 4; // BIT(4) — was wrongly 1<<8 (that is IDLE_SYNC_WAIT)
    pub const CS_IDLE_SYNC_WAIT: u32 = 1 << 8; // BIT(8)
    pub const CS_IDLE_EMPTY: u32 = 1 << 10; // BIT(10)

    /// config field encoders (panthor CS_CONFIG_PRIORITY/DOORBELL).
    pub fn cs_config(priority: u8, doorbell_id: u8) -> u32 {
        (priority as u32 & 0xF) | (((doorbell_id as u32) << 8) & 0x0000_FF00)
    }

    // ringbuf index iface (panthor_fw_ringbuf_input/output_iface).
    pub const RINGBUF_IN_INSERT: usize = 0x00; // u64
    pub const RINGBUF_IN_EXTRACT: usize = 0x08; // u64
    pub const RINGBUF_OUT_EXTRACT: usize = 0x00; // u64
    /// QIF page layout (panthor_fw_alloc_queue_iface_mem): input half on page 0,
    /// output half on the next 4 KiB page.
    pub const QIF_OUTPUT_PAGE_OFF: usize = 0x1000;

    /// CSF_DOORBELL(i) = 0x80000 + i*0x10000; per-group id = csg_idx + 1.
    pub const DOORBELL_STRIDE: usize = 0x10000;
}

// ── Hardware-gated: ring write / doorbell / wait ─────────────────────────────
// MMIO + cache-maintenance paths require AArch64 bare-metal (target_os = "none").
// The PURE half above (OP_*, enc, CsBuilder, Ring) remains crate-free and
// host-mountable; do NOT gate or modify it.

#[cfg(target_os = "none")]
use super::{mem::Bo, power::MaliError, regs};

#[cfg(target_os = "none")]
use core::sync::atomic::{AtomicUsize, Ordering};

// Dedicated AS0 queue-interface page (ringbuf input/output insert/extract
// counters), allocated + mapped in `mali::init` ABOVE all firmware sections so
// the counters cannot alias any CS/CSG firmware interface. Writing the counters
// inside the FW iface region (the old cs_*_va+0xC0 scheme) corrupted CS0's
// output interface and put the MCU into the FATAL state (MCU_STATUS=3).
#[cfg(target_os = "none")]
static QIF_CPU: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "none")]
static QIF_FW_VA: AtomicUsize = AtomicUsize::new(0);

/// Record the dedicated queue-interface page: CPU mapping + its AS0 (MCU) VA.
#[cfg(target_os = "none")]
pub fn set_qif(cpu_va: usize, fw_va: u32) {
    QIF_CPU.store(cpu_va, Ordering::Release);
    QIF_FW_VA.store(fw_va as usize, Ordering::Release);
}

/// (cpu_va, fw_va) of the queue-interface page, or None if init never set it.
#[cfg(target_os = "none")]
fn qif() -> Option<(usize, u32)> {
    let cpu = QIF_CPU.load(Ordering::Acquire);
    let fw = QIF_FW_VA.load(Ordering::Acquire);
    if cpu == 0 || fw == 0 {
        None
    } else {
        Some((cpu, fw as u32))
    }
}

// CSG normal/protected-mode suspend buffers. panthor allocates these in the FW
// VM (ptdev->fw->vm), so CSG_IN_SUSPEND_BUF / PROTM_SUSPEND_BUF must be AS0 (MCU)
// VAs. Previously we passed the group-VM (AS1) gpu_va of BOs the MCU's AS0 can't
// resolve; the firmware rejects an out-of-FW-VM suspend buffer and goes FATAL
// (semantic error — no MMU fault). Allocated + mapped in mali::init.
#[cfg(target_os = "none")]
static SUSPEND_FW_VA: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "none")]
static SUSPEND_LEN: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "none")]
static PROTM_FW_VA: AtomicUsize = AtomicUsize::new(0);
#[cfg(target_os = "none")]
static PROTM_LEN: AtomicUsize = AtomicUsize::new(0);

/// Record the AS0-resident CSG suspend buffers (FW VA + byte length, each).
#[cfg(target_os = "none")]
pub fn set_fw_suspend(suspend_fw_va: u32, suspend_len: usize, protm_fw_va: u32, protm_len: usize) {
    SUSPEND_FW_VA.store(suspend_fw_va as usize, Ordering::Release);
    SUSPEND_LEN.store(suspend_len, Ordering::Release);
    PROTM_FW_VA.store(protm_fw_va as usize, Ordering::Release);
    PROTM_LEN.store(protm_len, Ordering::Release);
}

/// (suspend_fw_va, suspend_len, protm_fw_va, protm_len) or None if init never set.
#[cfg(target_os = "none")]
fn fw_suspend() -> Option<(u32, usize, u32, usize)> {
    let sv = SUSPEND_FW_VA.load(Ordering::Acquire);
    let pv = PROTM_FW_VA.load(Ordering::Acquire);
    if sv == 0 || pv == 0 {
        None
    } else {
        Some((
            sv as u32,
            SUSPEND_LEN.load(Ordering::Acquire),
            pv as u32,
            PROTM_LEN.load(Ordering::Acquire),
        ))
    }
}

/// CSF submission queue: ring buffer BO, iface page BO, bookkeeping state, doorbell.
/// Consumed by Task 13 (panthor_sched.c queue submission path).
#[cfg(target_os = "none")]
pub struct Queue {
    /// Ring buffer BO: CS words are written here at ring.insert (byte offset).
    pub ring_bo: Bo,
    /// Queue-iface (QIF) BO: panthor layout is TWO 4 KiB pages — kernel writes
    /// input.insert @ page 0 + `iface::RINGBUF_IN_INSERT`; firmware writes
    /// output.extract @ page 1 (`iface::QIF_OUTPUT_PAGE_OFF`) + 0. Offsets
    /// verified against panthor_fw.h 2026-10-25.
    pub iface_bo: Bo,
    /// Ring bookkeeping (insert/extract byte offsets, size).
    pub ring: Ring,
    /// Doorbell slot index (0-based); written to CSF_DOORBELL to kick the MCU.
    pub doorbell_id: u8,
}

/// Copy `cs` words into the ring BO at the current insert offset, publish
/// input.insert into the iface page, then ring the CSF doorbell.
///
/// Returns `Err(MaliError::CsTimeout)` if the ring has insufficient space.
///
/// Safety invariants:
/// - `q.ring_bo.cpu_va` is a valid, writable mapping of at least `ring_bo.len` bytes.
/// - `q.iface_bo.cpu_va` is a valid, writable mapping of at least 64 bytes.
/// - The MMIO region at `base + CSF_DOORBELL` is mapped and accessible.
#[cfg(target_os = "none")]
pub fn submit(base: usize, q: &mut Queue, cs: &[u64]) -> Result<(), MaliError> {
    let bytes = cs.len().checked_mul(8).unwrap_or(usize::MAX) as u32;

    // Guard: ring must have space; also ensure destination write stays within ring_bo.
    if q.ring.space_bytes() < bytes
        || (q.ring.insert as usize).saturating_add(bytes as usize) > q.ring_bo.len
    {
        return Err(MaliError::CsTimeout);
    }

    unsafe {
        // Copy CS words into the ring BO at the current insert offset (wrap-aware:
        // M0 guard above ensures no wrap; a full wrap-split copy is a follow-on TODO).
        let dst = (q.ring_bo.cpu_va + q.ring.insert as usize) as *mut u64;
        core::ptr::copy_nonoverlapping(cs.as_ptr(), dst, cs.len());

        // DC CIVAC (clean+invalidate): push ring BO writes to DRAM so the MCU/GPU
        // DMA sees them. Note: flush_data_cache_range uses DC CIVAC which is both
        // clean AND invalidate — correct here; use clean_data_cache_range if a
        // clean-only (DC CVAC) variant is ever preferred for write-only buffers.
        crate::arch::aarch64::flush_data_cache_range(
            q.ring_bo.cpu_va,
            q.ring_bo.cpu_va + q.ring_bo.len,
        );

        // Advance insert bookkeeping after the copy is coherent.
        q.ring.advance_insert(bytes);

        // Publish new INSERT into the QIF input page: panthor_fw_ringbuf_input_iface
        // { u64 insert @ +0 } (panthor_fw.h, iface::RINGBUF_IN_INSERT). Full u64
        // write; the upper half was zero-init and must stay zero.
        (q.iface_bo.cpu_va as *mut u64).write_volatile(u64::from(q.ring.insert));

        // Flush iface page so the MCU sees the updated insert pointer.
        crate::arch::aarch64::flush_data_cache_range(q.iface_bo.cpu_va, q.iface_bo.cpu_va + 64);

        // Ring the CSF doorbell: write doorbell_id to the MMIO doorbell register.
        // CSF_DOORBELL already defined in regs.rs (Task 11); do NOT re-declare.
        ((base + regs::CSF_DOORBELL) as *mut u32).write_volatile(q.doorbell_id as u32);
    }
    Ok(())
}

/// Poll until the ring is drained (firmware EXTRACT reaches INSERT) or timeout.
///
/// On each iteration: cache-invalidate the iface page to read firmware-written
/// EXTRACT, then check ring.is_empty().  Bounded to 5 000 000 spins.
///
/// Returns `Err(MaliError::CsTimeout)` if the ring is not drained in time.
///
/// Note on cache op: now uses `invalidate_data_cache_range` (DC IVAC) — the
/// iface output half is firmware-written and the CPU has not dirtied it, so a
/// plain invalidate (IVAC) is correct and avoids the redundant clean of CIVAC.
#[cfg(target_os = "none")]
pub fn wait_idle(_base: usize, q: &mut Queue) -> Result<(), MaliError> {
    const MAX_POLLS: u32 = 5_000_000;
    for _ in 0..MAX_POLLS {
        unsafe {
            // Invalidate (DC IVAC) the QIF OUTPUT page so the next read fetches
            // firmware-written EXTRACT from DRAM rather than a stale CPU cache line.
            crate::arch::aarch64::invalidate_data_cache_range(
                q.iface_bo.cpu_va + iface::QIF_OUTPUT_PAGE_OFF,
                q.iface_bo.cpu_va + iface::QIF_OUTPUT_PAGE_OFF + 64,
            );

            // Read output.extract from the QIF output page:
            // panthor_fw_ringbuf_output_iface { u64 extract @ +0 } on the second
            // 4 KiB page (iface::QIF_OUTPUT_PAGE_OFF). The old +4 read landed on
            // the high half of input.insert — it always saw 0, so this poll could
            // never observe drain (fixed 2026-10-25 vs panthor_fw.h).
            let extract =
                ((q.iface_bo.cpu_va + iface::QIF_OUTPUT_PAGE_OFF) as *const u64).read_volatile();
            q.ring.extract = extract as u32;
        }
        if q.ring.is_empty() {
            return Ok(());
        }
        core::hint::spin_loop();
    }
    Err(MaliError::CsTimeout)
}

// ── CSG/AS scheduling layer: bind a group to an AS + a CS slot, then kick ─────
// Implements the panthor minimal kick (grounding memory
// `mali-csf-csg-as-grounding-2026-06-22`): the bare `submit` above only writes a
// ring + doorbell with no group/AS binding, so the GPU cannot reach the job BOs.
// `run_group_clear` programs CSG slot 0 (bound to MMU AS `as_id`, whose page
// table maps every job BO) and CS slot 0, then waits on the clear's syncobj.
// Silicon-verified 2026-06-29 (CSG/CS submit + fence — see the `mali::init`
// banner). On failure the fault dump in `mod.rs::gpu_clear` (GPU_FAULT_STATUS /
// AS_FAULTSTATUS / CS output) is the first stop.

#[cfg(target_os = "none")]
#[inline]
unsafe fn rd32(p: usize) -> u32 {
    (p as *const u32).read_volatile()
}
#[cfg(target_os = "none")]
#[inline]
unsafe fn wr32(p: usize, v: u32) {
    (p as *mut u32).write_volatile(v);
}
#[cfg(target_os = "none")]
#[inline]
unsafe fn wr64(p: usize, v: u64) {
    (p as *mut u64).write_volatile(v);
}

/// Ring the CSF doorbell `id` (per-group id = csg_idx + 1, global = 0).
#[cfg(target_os = "none")]
unsafe fn ring_doorbell(base: usize, id: usize) {
    wr32(base + regs::CSF_DOORBELL + id * iface::DOORBELL_STRIDE, 1);
}

/// When true, the per-submit diagnostic logging (`log_kv` + the run_group_clear dump blocks) is
/// suppressed. The verbose register dumps cost milliseconds each over UART — fatal for a real-time
/// per-frame submit. Set this for the hot path (e.g. video blit); leave false for one-shot debug.
pub static CSF_QUIET: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

#[inline]
pub fn csf_quiet() -> bool {
    CSF_QUIET.load(core::sync::atomic::Ordering::Relaxed)
}

/// Diagnostic: print `label=0x<hex>` on one line.
#[cfg(target_os = "none")]
pub fn log_kv(uart: &mut crate::drivers::uart::Uart, label: &str, v: u64) {
    if csf_quiet() {
        return;
    }
    uart.write(label.as_bytes());
    uart.write(b"=0x");
    uart.write_hex_u64(v);
    uart.write(b"\r\n");
}

/// Diagnostic: dump the GPU + per-AS fault registers to characterise a stall.
#[cfg(target_os = "none")]
unsafe fn dump_faults(base: usize, as_id: u32, uart: &mut crate::drivers::uart::Uart) {
    // Faults are rare + critical — force them visible even on the quiet hot path (CSF_QUIET gates
    // log_kv). Save/restore so the caller's quiet state is preserved.
    let was_quiet = CSF_QUIET.swap(false, core::sync::atomic::Ordering::Relaxed);
    let asb = base + regs::MMU_AS0_BASE + (as_id as usize) * regs::AS_STRIDE;
    let as0b = base + regs::MMU_AS0_BASE;
    uart.write_line("mali: --- fault dump ---");
    log_kv(
        uart,
        "  GPU_FAULT_STATUS",
        rd32(base + regs::GPU_FAULT_STATUS) as u64,
    );
    log_kv(
        uart,
        "  GPU_FAULT_ADDRLO",
        rd32(base + regs::GPU_FAULT_ADDRESS_LO) as u64,
    );
    log_kv(
        uart,
        "  GPU_STATUS      ",
        rd32(base + regs::GPU_STATUS) as u64,
    );
    log_kv(
        uart,
        "  MCU_STATUS      ",
        rd32(base + regs::MCU_STATUS) as u64,
    );
    log_kv(
        uart,
        "  JOB_INT_RAWSTAT ",
        rd32(base + regs::JOB_INT_RAWSTAT) as u64,
    );
    log_kv(
        uart,
        "  ASx_FAULTSTATUS ",
        rd32(asb + regs::AS_FAULTSTATUS) as u64,
    );
    log_kv(
        uart,
        "  ASx_FAULTADDR_LO",
        rd32(asb + regs::AS_FAULTADDRESS_LO) as u64,
    );
    log_kv(
        uart,
        "  ASx_FAULTADDR_HI",
        rd32(asb + regs::AS_FAULTADDRESS_HI) as u64,
    );
    log_kv(
        uart,
        "  ASx_STATUS      ",
        rd32(asb + regs::AS_STATUS) as u64,
    );
    log_kv(
        uart,
        "  AS0_FAULTSTATUS ",
        rd32(as0b + regs::AS_FAULTSTATUS) as u64,
    );
    log_kv(
        uart,
        "  AS0_FAULTADDR_LO",
        rd32(as0b + regs::AS_FAULTADDRESS_LO) as u64,
    );
    CSF_QUIET.store(was_quiet, core::sync::atomic::Ordering::Relaxed);
}

// ── CSF submit, split into bind → kick → wait ─────────────────────────────────────────────────
// The monolithic clear/blit submission is factored into three phases so a persistent per-frame
// blit context can re-submit without re-binding and the async path can kick without blocking. The
// public `run_group_clear` below recomposes them (csg_bind_once + cs_submit_and_wait) byte-for-byte
// so the one-shot paths (gpu compute-clear / fill / blit) are unchanged. Full doc: run_group_clear.

/// Resolved CSG/CS firmware-interface state produced by [`csg_bind_once`] and consumed by
/// [`cs_kick`] / [`cs_wait`]. Splitting the monolithic submit into **bind → kick → wait** lets a
/// persistent per-frame blit context re-submit without re-binding, and lets the async path kick the
/// doorbell without blocking on the syncobj. All pointer fields are stable CPU addresses into the
/// MCU shared firmware-interface pages (they do not move for the life of the GPU).
#[cfg(target_os = "none")]
#[derive(Copy, Clone)]
pub struct BoundGroup {
    pub as_id: u32,
    csg_idx: usize,
    cs_idx: usize,
    glb_in: usize,
    glb_out: usize,
    csg_in: usize,
    csg_out: usize,
    cs_in: usize,
    cs_out: usize,
    qif_cpu: usize,
    /// Padded ring byte-count of the work packet loaded into `ring_bo` (QIF insert target).
    pub n_bytes: u64,
}

/// Phase 1 of the CSF submit: resolve the firmware interfaces, defensively TERMINATE a stale CSG,
/// load `cs_words` into the ring, program the CSG/CS slots, START the group, power the cores, and
/// poll until the CS reaches STARTED. Returns the resolved [`BoundGroup`]; the work packet is then
/// posted by [`cs_kick`] and awaited by [`cs_wait`]. `sync_bo` is referenced only by the disabled
/// `SYNC_SMOKE_TEST` ring path (kept for compile parity).
#[cfg(target_os = "none")]
pub fn csg_bind_once(
    base: usize,
    as_id: u32,
    ring_bo: &Bo,
    sync_bo: &Bo,
    cs_words: &[u64],
    uart: &mut crate::drivers::uart::Uart,
) -> Result<BoundGroup, MaliError> {
    use super::fw::{
        glb::{
            mcu_va_to_cpu, GLB_DOORBELL_ACK_OFF, GLB_DOORBELL_REQ_OFF, GLB_HOST_ACK_OFF,
            GLB_INPUT_VA_OFF, GLB_MCU_REQ_OFF, GLB_OUTPUT_VA_OFF,
        },
        glb_control_cpu, CSF_MCU_SHARED_REGION_START as SHARED,
    };
    let flush = crate::arch::aarch64::flush_data_cache_range;
    let inv = crate::arch::aarch64::invalidate_data_cache_range;

    if !csf_quiet() {
        uart.write_line("mali: run_group_clear: begin");
    }
    // Checkpoint A: MCU state on entry. If this is already 3 the firmware crashed
    // during boot/global_init and the submission below is moot. (1=enabled,
    // 2=halt, 3=FATAL per panthor MCU_STATUS.)
    unsafe {
        log_kv(
            uart,
            "  MCU_STATUS_BEGIN",
            rd32(base + regs::MCU_STATUS) as u64,
        )
    };
    let ctrl = glb_control_cpu();
    if ctrl == 0 {
        uart.write_line("mali: ERR glb_control_cpu()==0 (firmware iface not mapped)");
        return Err(MaliError::FirmwareBad);
    }
    log_kv(uart, "  glb_ctrl_cpu    ", ctrl as u64);
    let csg_idx: usize = 0;
    let cs_idx: usize = 0;
    let doorbell_id = csg_idx + 1;

    // Resolve the global input/output blocks (needed for GLB_PING after CSG kick).
    let (glb_in, glb_out) = unsafe {
        flush(ctrl, ctrl + 0x10);
        let in_va = rd32(ctrl + GLB_INPUT_VA_OFF);
        let out_va = rd32(ctrl + GLB_OUTPUT_VA_OFF);
        let gi = mcu_va_to_cpu(in_va, SHARED, ctrl).ok_or(MaliError::FirmwareBad)?;
        let go = mcu_va_to_cpu(out_va, SHARED, ctrl).ok_or(MaliError::FirmwareBad)?;
        (gi, go)
    };

    // Checkpoint: confirm GLB_CFG_ALLOC_EN (bit2) is set in both glb_in->req and
    // glb_out->ack. If glb_out->ack does not have bit2, the firmware never processed
    // global_init's ALLOC_EN toggle → endpoint allocation will always grant 0.
    // Also drain any pending MCU→Host events BEFORE writing CSG/CS ifaces: an
    // unacknowledged MCU→Host event (e.g. IDLE_EVENT left from global_init) can
    // prevent the firmware from processing subsequent group-management requests.
    unsafe {
        flush(glb_in, glb_in + 0x10);
        flush(glb_out, glb_out + 0x10);
        let glb_req = rd32(glb_in + super::fw::glb::GLB_REQ_OFF);
        let glb_ack = rd32(glb_out + super::fw::glb::GLB_ACK_OFF);
        let mcu_req = rd32(glb_out + super::fw::glb::GLB_MCU_REQ_OFF);
        let host_ack = rd32(glb_in + super::fw::glb::GLB_HOST_ACK_OFF);
        log_kv(uart, "  GLB_REQ_ENTRY   ", glb_req as u64);
        log_kv(uart, "  GLB_ACK_ENTRY   ", glb_ack as u64);
        log_kv(uart, "  MCU_REQ_ENTRY   ", mcu_req as u64);
        log_kv(uart, "  HOST_ACK_ENTRY  ", host_ack as u64);
        // Drain any pending MCU→Host events before writing CSG/CS iface fields.
        if mcu_req != host_ack {
            uart.write_line("mali: draining pending MCU events at run_group_clear entry");
            wr32(glb_in + super::fw::glb::GLB_HOST_ACK_OFF, mcu_req);
            flush(glb_in, glb_in + 0x10);
            ring_doorbell(base, 0);
            for _ in 0..100_000_u32 {
                core::hint::spin_loop();
            }
            flush(glb_in, glb_in + 0x10);
            flush(glb_out, glb_out + 0x10);
            log_kv(
                uart,
                "  MCU_REQ_POST_DR ",
                rd32(glb_out + super::fw::glb::GLB_MCU_REQ_OFF) as u64,
            );
            log_kv(
                uart,
                "  HOST_ACK_POST_DR",
                rd32(glb_in + super::fw::glb::GLB_HOST_ACK_OFF) as u64,
            );
        }
    }

    // Discover layout from the firmware control pages (FW-written, read-only).
    let (
        group_num,
        group_stride,
        csg_in,
        csg_out,
        cs_in,
        cs_out,
        cs_in_va,
        cs_out_va,
        suspend_sz,
        protm_sz,
    ) = unsafe {
        flush(ctrl, ctrl + 0x40);
        let group_num = rd32(ctrl + iface::GLB_CTRL_GROUP_NUM);
        let group_stride = rd32(ctrl + iface::GLB_CTRL_GROUP_STRIDE) as usize;
        log_kv(uart, "  group_num       ", group_num as u64);
        log_kv(uart, "  group_stride    ", group_stride as u64);
        if group_num == 0 || group_stride == 0 {
            uart.write_line("mali: ERR group_num/group_stride==0");
            return Err(MaliError::FirmwareBad);
        }
        let csg_ctrl = ctrl + iface::GROUP_CONTROL_OFFSET + csg_idx * group_stride;
        flush(csg_ctrl, csg_ctrl + 0x20);
        let csg_in_va = rd32(csg_ctrl + iface::CSG_CTRL_INPUT_VA);
        let csg_out_va = rd32(csg_ctrl + iface::CSG_CTRL_OUTPUT_VA);
        let suspend_sz = rd32(csg_ctrl + iface::CSG_CTRL_SUSPEND_SIZE);
        let protm_sz = rd32(csg_ctrl + iface::CSG_CTRL_PROTM_SUSPEND_SIZE);
        let stream_num = rd32(csg_ctrl + iface::CSG_CTRL_STREAM_NUM);
        let stream_stride = rd32(csg_ctrl + iface::CSG_CTRL_STREAM_STRIDE) as usize;
        log_kv(uart, "  csg_in_va       ", csg_in_va as u64);
        log_kv(uart, "  csg_out_va      ", csg_out_va as u64);
        log_kv(uart, "  suspend_sz      ", suspend_sz as u64);
        log_kv(uart, "  protm_sz        ", protm_sz as u64);
        log_kv(uart, "  stream_num      ", stream_num as u64);
        log_kv(uart, "  stream_stride   ", stream_stride as u64);
        if stream_num == 0 {
            uart.write_line("mali: ERR stream_num==0");
            return Err(MaliError::FirmwareBad);
        }
        let cs_ctrl = csg_ctrl + iface::STREAM_CONTROL_OFFSET + cs_idx * stream_stride;
        flush(cs_ctrl, cs_ctrl + 0x10);
        let cs_in_va = rd32(cs_ctrl + iface::CS_CTRL_INPUT_VA);
        let cs_out_va = rd32(cs_ctrl + iface::CS_CTRL_OUTPUT_VA);
        log_kv(uart, "  cs_in_va        ", cs_in_va as u64);
        log_kv(uart, "  cs_out_va       ", cs_out_va as u64);

        let csg_in = mcu_va_to_cpu(csg_in_va, SHARED, ctrl).ok_or_else(|| {
            uart.write_line("mali: ERR csg_in_va not in shared region");
            MaliError::FirmwareBad
        })?;
        let csg_out = mcu_va_to_cpu(csg_out_va, SHARED, ctrl).ok_or(MaliError::FirmwareBad)?;
        let cs_in = mcu_va_to_cpu(cs_in_va, SHARED, ctrl).ok_or(MaliError::FirmwareBad)?;
        let cs_out = mcu_va_to_cpu(cs_out_va, SHARED, ctrl).ok_or(MaliError::FirmwareBad)?;
        log_kv(uart, "  csg_in_cpu      ", csg_in as u64);
        log_kv(uart, "  csg_out_cpu     ", csg_out as u64);
        log_kv(uart, "  cs_in_cpu       ", cs_in as u64);
        log_kv(uart, "  cs_out_cpu      ", cs_out as u64);
        (
            group_num,
            group_stride,
            csg_in,
            csg_out,
            cs_in,
            cs_out,
            cs_in_va,
            cs_out_va,
            suspend_sz,
            protm_sz,
        )
    };
    let _ = group_num;
    let _ = group_stride;

    // Defensive TERMINATE: if CSG slot 0 is still ACTIVE from a previous run
    // (e.g. prior `gpu clear` allocated the fragment endpoint and never released it),
    // send TERMINATE before reprogramming. Without this, the next ENDPT instruction
    // in the new CS blocks indefinitely because the endpoint is still owned by the
    // prior CSG instance. Must use the full GLB doorbell toggle protocol (same as
    // the CSG START kick) — ring_doorbell() alone is ignored by the MCU because it
    // doesn't see the GLB_DOORBELL_REQ toggle in the shared firmware interface page.
    unsafe {
        inv(csg_out, csg_out + 8);
        let prev_ack = rd32(csg_out + iface::CSG_OUT_ACK);
        let prev_state = prev_ack & iface::CSG_STATE_MASK;
        log_kv(uart, "  CSG_PREV_STATE  ", prev_state as u64);
        if prev_state != 0 {
            uart.write_line("mali: CSG active from prior run — sending TERMINATE");
            // Clear STATE and EP_CFG so ACK lands at 0x00; next START then XOR-toggles
            // EP_CFG 0→1 which the MCU treats as an endpoint allocation request.
            // Preserving EP_CFG=1 causes the next START to toggle 1→0 (deallocation).
            let term_req = (prev_ack & !(iface::CSG_STATE_MASK | iface::CSG_ENDPOINT_CONFIG))
                | iface::CSG_STATE_TERMINATE;
            wr32(csg_in + iface::CSG_IN_REQ, term_req);
            flush(csg_in, csg_in + 8);
            // Full GLB doorbell protocol: toggle CSG bit in GLB_DOORBELL_REQ, then ring.
            let entry_csg_mask: u32 = 1 << csg_idx;
            flush(glb_in, glb_in + 0x10);
            flush(glb_out, glb_out + 0x10);
            let cur_db = rd32(glb_in + GLB_DOORBELL_REQ_OFF);
            let db_ack = rd32(glb_out + GLB_DOORBELL_ACK_OFF);
            let new_db = (cur_db & !entry_csg_mask) | ((db_ack ^ entry_csg_mask) & entry_csg_mask);
            let want_db = new_db & entry_csg_mask;
            wr32(glb_in + GLB_DOORBELL_REQ_OFF, new_db);
            flush(glb_in, glb_in + 0x10);
            ring_doorbell(base, 0);
            // Phase 1: poll GLB_DOORBELL_ACK to confirm MCU received the doorbell ring.
            let mut term_db_ok = false;
            for _ in 0..2_000_000_u32 {
                flush(glb_out, glb_out + 0x10);
                if rd32(glb_out + GLB_DOORBELL_ACK_OFF) & entry_csg_mask == want_db {
                    term_db_ok = true;
                    break;
                }
                core::hint::spin_loop();
            }
            log_kv(uart, "  TERM_ENTRY_DBOK ", term_db_ok as u64);
            // Phase 2: poll CSG_OUT_ACK for STATE=INACTIVE(0) — the MCU echoes back
            // the written TERMINATE request (STATE=0) when complete.
            // GLB_DOORBELL_ACK matching means the MCU received the ring; the CSG
            // state update is a second async step that may take additional cycles.
            let mut term_ok = false;
            for _ in 0..5_000_000_u32 {
                inv(csg_out, csg_out + 8);
                let s = rd32(csg_out + iface::CSG_OUT_ACK) & iface::CSG_STATE_MASK;
                if s == iface::CSG_STATE_TERMINATE || s == 0 {
                    term_ok = true;
                    break;
                }
                core::hint::spin_loop();
            }
            inv(csg_out, csg_out + 8);
            log_kv(
                uart,
                "  TERM_ENTRY_ACK  ",
                (rd32(csg_out + iface::CSG_OUT_ACK) & iface::CSG_STATE_MASK) as u64,
            );
            if !term_ok {
                uart.write_line("mali: WARN entry TERMINATE timed out");
            }
        }
    }

    let (suspend_fw_va, suspend_len, protm_fw_va, protm_len) = fw_suspend().ok_or_else(|| {
        uart.write_line("mali: ERR AS0 suspend buffers not initialised (mali::init)");
        MaliError::FirmwareBad
    })?;
    // Reject undersized suspend buffers rather than letting the GPU write OOB.
    if (suspend_len as u32) < suspend_sz || (protm_len as u32) < protm_sz {
        uart.write_line("mali: ERR AS0 suspend buffer smaller than firmware-advertised size");
        log_kv(uart, "  suspend_len     ", suspend_len as u64);
        log_kv(uart, "  protm_len       ", protm_len as u64);
        log_kv(uart, "  suspend_sz      ", suspend_sz as u64);
        log_kv(uart, "  protm_sz        ", protm_sz as u64);
        return Err(MaliError::FirmwareBad);
    }

    // ISOLATION: when true, START the CSG/CS only (QIF insert stays 0) and skip the
    // work submission below — validates group/queue config independently of the
    // render stream. Now that group start is HW-verified, default false: populate the
    // ring, start the group, then post the work via the CS user doorbell.
    const STARTUP_ONLY: bool = false;
    // SYNC_SMOKE_TEST: HW-VERIFIED 2026-06-23 — QIF_OUT_EXTRACT=0x40, syncobj=1.
    const SYNC_SMOKE_TEST: bool = false;
    // NOP_RING_TEST: HW-VERIFIED 2026-06-23 — QIF_OUT_EXTRACT=0x80 with 3 MOVs + NOPs.
    // Proved ring transport is healthy; RUN_FRAGMENT (0x07..) was the blocker.
    const NOP_RING_TEST: bool = false;
    // ENDPT_ONLY_TEST: HW-VERIFIED 2026-06-23 — QIF_OUT_EXTRACT=0x80. ENDPT(0x02) accepted.
    const ENDPT_ONLY_TEST: bool = false;
    // ENDPT_FULL_TEST: inject ENDPT(fragment=0x02) at ring[3], then original cs_words
    // starting from the RUN_FRAGMENT word (cs_words[3]=0x07..) at ring[4], then the
    // sync tail at ring[5..9], NOPs at ring[10..15]. Total = 16 qwords = 0x80 bytes.
    // Expected good path: extract advances past 0x20 → 0x28 (RUN_FRAGMENT retired) →
    // 0x50 (sync tail) → syncobj=1. Any AS1 fault = FBD/RT mapping issue (next layer).
    const ENDPT_FULL_TEST: bool = false;
    // NO_FRAG_TEST: HW-VERIFIED 2026-06-24 — sync tail fires without RUN_FRAGMENT.
    // QIF_OUT_EXTRACT=0x80, syncobj=1. Confirmed: RUN_FRAGMENT is the sole blocker.
    // Set false to run the real production ring (cs_words as-is, RUN_FRAGMENT at [3]).
    const NO_FRAG_TEST: bool = false;

    // CS_IN_RINGBUF_BASE must be the AS1 (group VM) GPU VA. The MCU resolves ring
    // addresses via the group AS selected by CSG_IN_CONFIG. HW-confirmed 2026-06-23:
    // the fault migrated from AS0 to ASx (AS1) once CSG_IN_CONFIG was fixed to 0x50;
    // using fw_ring_fw_va (0x4032000) caused an AS1 translation fault at that address.
    // Copy the clear CS into ring_bo (AS1) and flush to DRAM for the MCU. panthor
    // rounds each submission to a full 64-byte cache line (zeroed trailing slots)
    // "to please the prefetcher" and publishes the padded end. Consumption is gated
    // by the QIF insert + doorbell below.
    let (raw_bytes, n_bytes) = if SYNC_SMOKE_TEST {
        // Override: 4-instruction sync smoke test padded to 64 bytes (8 qwords).
        // WAIT removed — with no prior in-flight work WAIT(all) blocks indefinitely.
        // Encoding per panthor_sched.c (authoritative):
        //   [0] MOV48 r48:r49, sync_gpu_va  (0x01, dst=0x30, imm=sync_va)
        //   [1] MOV48 r50:r51, #1           (0x01, dst=0x32, imm=1)
        //   [2] SYNC_ADD64 [r48], r50       (0x33 00 30 32 00000001 — byte[55:48]=0x00)
        //   [3] ERROR_BARRIER               (0x2F 00 00 00 00000000)
        //   [4..7] NOP padding
        let sync_va = sync_bo.gpu_va;
        unsafe {
            let r = ring_bo.cpu_va as *mut u64;
            r.add(0).write_volatile(
                (0x01u64 << 56) | (0x30u64 << 48) | (sync_va & 0x0000_FFFF_FFFF_FFFF),
            );
            r.add(1)
                .write_volatile((0x01u64 << 56) | (0x32u64 << 48) | 1u64);
            // SYNC_ADD64: byte[55:48]=0x00 per panthor_sched.c (NOT 0x01)
            r.add(2)
                .write_volatile((0x33u64 << 56) | (0x30u64 << 40) | (0x32u64 << 32) | 1u64);
            r.add(3).write_volatile(0x2Fu64 << 56);
            r.add(4).write_volatile(0);
            r.add(5).write_volatile(0);
            r.add(6).write_volatile(0);
            r.add(7).write_volatile(0);
        }
        uart.write_line("mali: SYNC_SMOKE_TEST ring loaded (4 instrs, padded to 64 B)");
        (32u64, 64u64) // 4 * 8 = 32 raw; 64 padded
    } else if NOP_RING_TEST {
        // Keep cs_words[0..3] (MOV FBD, MOV bbox_min, MOV bbox_max), replace
        // cs_words[3..] and all padding with NOP (0x00). The ring is still 128 bytes
        // (16 qwords = 0x80) so QIF_INSERT=0x80 remains valid. Do NOT wait for syncobj.
        const KEEP: usize = 3; // keep first 3 real instructions
        unsafe {
            let r = ring_bo.cpu_va as *mut u64;
            let keep = KEEP.min(cs_words.len());
            core::ptr::copy_nonoverlapping(cs_words.as_ptr(), r, keep);
            core::ptr::write_bytes(r.add(keep) as *mut u8, 0, (16 - keep) * 8);
        }
        uart.write_line("mali: NOP_RING_TEST: kept 3 MOVs, replaced RUN_FRAGMENT+rest with NOP");
        (24u64, 128u64) // 3 instrs raw, 16 qwords padded
    } else if ENDPT_ONLY_TEST {
        // 3 MOVs + ENDPT(fragment) + 12 NOPs. Skip RUN_FRAGMENT.
        // ENDPT encoding per icecream95 CSF ISA + expert: opcode=0x22, modes in low byte.
        // Fragment mode = bit 2 (value 0x2 per expert's exact encoding 0x2200000000000002).
        const ENDPT_FRAGMENT: u64 = 0x2200_0000_0000_0002; // fragment mode=0x02
        unsafe {
            let r = ring_bo.cpu_va as *mut u64;
            let keep = 3usize.min(cs_words.len());
            core::ptr::copy_nonoverlapping(cs_words.as_ptr(), r, keep);
            r.add(3).write_volatile(ENDPT_FRAGMENT);
            core::ptr::write_bytes(r.add(4) as *mut u8, 0, 12 * 8); // NOPs
        }
        uart.write_line("mali: ENDPT_ONLY_TEST: 3 MOVs + ENDPT(frag) + 12 NOPs");
        (32u64, 128u64) // 4 instrs raw (3 MOVs + ENDPT), 16 qwords padded
    } else if ENDPT_FULL_TEST {
        // Full clear ring with ENDPT inserted before RUN_FRAGMENT:
        //   ring[0..3]  = cs_words[0..3]  (3 MOVs: FBD ptr, bbox_min, bbox_max)
        //   ring[3]     = ENDPT(fragment=0x02)
        //   ring[4..13] = cs_words[3..12] (RUN_FRAGMENT + sync tail + ERROR_BARRIER)
        //   ring[13..16] = NOP padding
        const ENDPT_FRAGMENT: u64 = 0x2200_0000_0000_0002;
        let n_cs = cs_words.len(); // should be 9
        if n_cs < 4 || 1 + n_cs > 16 {
            return Err(MaliError::CsTimeout);
        }
        unsafe {
            let r = ring_bo.cpu_va as *mut u64;
            // [0..3]: setup MOVs
            core::ptr::copy_nonoverlapping(cs_words.as_ptr(), r, 3);
            // [3]: ENDPT fragment
            r.add(3).write_volatile(ENDPT_FRAGMENT);
            // [4..4+(n_cs-3)]: RUN_FRAGMENT + sync tail (cs_words[3..])
            core::ptr::copy_nonoverlapping(cs_words.as_ptr().add(3), r.add(4), n_cs - 3);
            // NOP padding
            let used = 4 + (n_cs - 3);
            core::ptr::write_bytes(r.add(used) as *mut u8, 0, (16 - used) * 8);
        }
        uart.write_line("mali: ENDPT_FULL_TEST: 3 MOVs + ENDPT + RUN_FRAGMENT + sync tail");
        (((1 + n_cs) * 8) as u64, 128u64)
    } else if NO_FRAG_TEST {
        // Replace RUN_FRAGMENT (cs_words[3]) with a NOP (0x00), keep everything else.
        // Layout: [0..3]=setup MOVs, [3]=NOP, [4..end]=sync tail (cs_words[4..9]).
        // If syncobj fires → RUN_FRAGMENT / endpoint allocation is the sole blocker.
        // If extract stalls at 0x18 → something upstream of RUN_FRAGMENT is blocking.
        let n_cs = cs_words.len(); // 9: 3 MOVs + RUN_FRAG + MOV + MOV + WAIT + SYNC_ADD + ERR_BARRIER
        if n_cs < 5 {
            return Err(MaliError::CsTimeout);
        }
        unsafe {
            let r = ring_bo.cpu_va as *mut u64;
            // [0..3]: FBD MOV + bbox_min MOV + bbox_max MOV
            core::ptr::copy_nonoverlapping(cs_words.as_ptr(), r, 3);
            // [3]: NOP (replaces RUN_FRAGMENT at cs_words[3])
            r.add(3).write_volatile(0u64);
            // [4..4+(n_cs-4)]: sync tail (cs_words[4..] = MOV r48, MOV r50, WAIT, SYNC_ADD64, ERROR_BARRIER)
            core::ptr::copy_nonoverlapping(cs_words.as_ptr().add(4), r.add(4), n_cs - 4);
            // NOP padding
            let used = 4 + (n_cs - 4);
            core::ptr::write_bytes(r.add(used) as *mut u8, 0, (16 - used) * 8);
        }
        uart.write_line("mali: NO_FRAG_TEST: 3 MOVs + NOP (no RUN_FRAGMENT) + sync tail");
        ((n_cs as u64) * 8, 128u64)
    } else {
        let rb = (cs_words.len() * 8) as u64;
        let nb = (rb + 63) & !63;
        if nb as usize > ring_bo.len {
            return Err(MaliError::CsTimeout);
        }
        unsafe {
            core::ptr::copy_nonoverlapping(
                cs_words.as_ptr(),
                ring_bo.cpu_va as *mut u64,
                cs_words.len(),
            );
            core::ptr::write_bytes(
                (ring_bo.cpu_va + rb as usize) as *mut u8,
                0,
                (nb - rb) as usize,
            );
        }
        (rb, nb)
    };
    flush(ring_bo.cpu_va, ring_bo.cpu_va + n_bytes as usize);

    // ── Ring-buffer tracking: insert/extract counters in a DEDICATED AS0 page ────
    // ringbuf_input/output must be FW VAs in the MCU's AS0. They live in the QIF
    // page (allocated in mali::init, mapped ABOVE every firmware section) so they
    // cannot alias any CS/CSG firmware interface. The previous scheme placed them
    // at cs_*_va+0xC0, which overran CS0's 0xD8-byte output iface (0x40072C0 inside
    // 0x4007200..0x40072D7) and crashed the MCU into FATAL.
    // Layout per panthor_fw_alloc_queue_iface_mem: input at page 0, output at the
    // next 4 KiB page (total 0x2000). input { insert@+0, extract@+8 }; output
    // { extract@+0 } at QIF_OUT_OFF.
    const QIF_IN_OFF: usize = 0x0;
    const QIF_OUT_OFF: usize = 0x1000;
    let (qif_cpu, qif_fw_va) = qif().ok_or_else(|| {
        uart.write_line("mali: ERR QIF page not initialised (mali::init)");
        MaliError::FirmwareBad
    })?;
    // Group START with an empty queue: insert=extract=0. The work packet is posted
    // afterwards by bumping insert + ringing the CS user doorbell (panthor model).
    unsafe {
        wr64(qif_cpu + QIF_IN_OFF + iface::RINGBUF_IN_INSERT, 0u64);
        wr64(qif_cpu + QIF_IN_OFF + iface::RINGBUF_IN_EXTRACT, 0u64);
        wr64(qif_cpu + QIF_OUT_OFF + iface::RINGBUF_OUT_EXTRACT, 0u64); // MCU advances
    }
    flush(qif_cpu + QIF_IN_OFF, qif_cpu + QIF_IN_OFF + 16);
    flush(qif_cpu + QIF_OUT_OFF, qif_cpu + QIF_OUT_OFF + 16);
    let ring_in_fw_va = qif_fw_va as u64 + QIF_IN_OFF as u64;
    let ring_out_fw_va = qif_fw_va as u64 + QIF_OUT_OFF as u64;

    // ── Program CSG + CS slot ifaces, then ONE combined global doorbell ring ────
    // panthor's csg_slot_prog_once() writes ALL input fields (CSG_IN.req=CSG_STATE_START
    // AND CS_IN.req=CS_STATE_START) and then calls panthor_fw_ring_csg_doorbells() ONCE.
    // Two separate rings do not work: the second ring finds CSG_IN.req already acked and
    // the MCU only acks the global doorbell toggle without processing CS slot changes.
    // Read the GPU's real topology. panthor validates that allow_compute/fragment
    // are subsets of shader_present and allow_other is a subset of tiler_present;
    // advertising all-ones (64 nonexistent cores) is a contract violation the MCU
    // rejects → FATAL. For a minimal fragment clear, grant the single lowest shader
    // core (fragment) + the single lowest tiler.
    let shader_present = unsafe {
        (rd32(base + regs::SHADER_PRESENT_LO) as u64)
            | ((rd32(base + regs::SHADER_PRESENT_HI) as u64) << 32)
    };
    let tiler_present = unsafe {
        (rd32(base + regs::TILER_PRESENT_LO) as u64)
            | ((rd32(base + regs::TILER_PRESENT_HI) as u64) << 32)
    };
    log_kv(uart, "  GPU_SHADER_PRES ", shader_present);
    log_kv(uart, "  GPU_TILER_PRES  ", tiler_present);
    if shader_present == 0 || tiler_present == 0 {
        uart.write_line("mali: ERR zero shader/tiler topology");
        return Err(MaliError::FirmwareBad);
    }
    let first_shader = shader_present & shader_present.wrapping_neg(); // lowest set bit (SHADER_READY poll)

    unsafe {
        // CSG input iface fields (panthor_fw_csg_input_iface, correct offsets):
        // allow_compute/fragment are u64; allow_other and endpoint_req are u32.
        // panthor csg_slot_prog: allow_compute/fragment = the FULL shader_present mask,
        // allow_other = the FULL tiler_present mask, and endpoint_req encodes the core COUNTS
        // (popcount), not a boolean. Our prior single-core masks + boolean counts left the FW
        // granting NO usable endpoint (on-silicon CSG_EP_CURRENT=0 → RUN_FULLSCREEN generated
        // zero geometry, geom_buf empty). Use the present masks + popcount counts.
        let shader_cores = shader_present.count_ones() as u8; // 0x50005 → 4
        let tiler_cores = tiler_present.count_ones() as u8; // 0x1 → 1
        wr64(csg_in + iface::CSG_IN_ALLOW_COMPUTE, shader_present);
        wr64(csg_in + iface::CSG_IN_ALLOW_FRAGMENT, shader_present);
        wr32(csg_in + iface::CSG_IN_ALLOW_OTHER, tiler_present as u32);
        let ep_req_val = iface::ep_req(shader_cores, shader_cores, tiler_cores, 0);
        log_kv(uart, "  EP_REQ_WR       ", ep_req_val as u64);
        // iface >= 4.0.0 → endpoint_req2 (u64 @0x38); < 4.0.0 → endpoint_req (u32 @0x34).
        let iface_ver = rd32(ctrl + 0x0);
        log_kv(uart, "  GLB_IFACE_VER   ", iface_ver as u64);
        if iface_ver >= 0x0400_0000 {
            wr64(csg_in + iface::CSG_IN_ENDPOINT_REQ2, ep_req_val as u64);
        } else {
            wr32(csg_in + iface::CSG_IN_ENDPOINT_REQ, ep_req_val);
        }
        wr64(csg_in + iface::CSG_IN_SUSPEND_BUF, suspend_fw_va as u64);
        wr64(csg_in + iface::CSG_IN_PROTM_SUSPEND_BUF, protm_fw_va as u64);
        // CSG_IN_CONFIG @0x50: raw AS slot index. Was written to 0x0C (cs_irq_ack)
        // previously → firmware saw config=0 → used AS0 for all ring fetches.
        wr32(csg_in + iface::CSG_IN_CONFIG, as_id as u32);
        wr32(csg_in + iface::CSG_IN_ACK_IRQ_MASK, 0xFFFF_FFFF);
        wr32(csg_in + iface::CSG_IN_DOORBELL_REQ, 1u32 << cs_idx);
        // Combined CSG_STATE_START + CSG_ENDPOINT_CONFIG in one request.
        // CSG_ENDPOINT_CONFIG is a toggle/event bit — XOR with the current ACK so the
        // MCU sees a transition. panthor: csg_slot_prog_once writes both in one doorbell
        // ring; splitting them into two phases caused CS_OUT_ACK=0x10 (no STATE_START).
        let cur_csg_ack = rd32(csg_out + iface::CSG_OUT_ACK);
        let csg_req_val = iface::CSG_STATE_START
            | ((cur_csg_ack ^ iface::CSG_ENDPOINT_CONFIG) & iface::CSG_ENDPOINT_CONFIG);
        log_kv(uart, "  CUR_CSG_ACK     ", cur_csg_ack as u64);
        wr32(csg_in + iface::CSG_IN_REQ, csg_req_val);
        flush(csg_in, csg_in + 0x60);
        log_kv(uart, "  CSG_IN_REQ_WR   ", csg_req_val as u64);

        // CS_IN_RINGBUF_BASE must be the AS1 (group VM) GPU VA. The MCU uses
        // CSG_IN_CONFIG (AS slot index = 1) to translate ring_bo.gpu_va via the
        // group page table. Using an AS0 FW VA caused an AS1 translation fault.
        wr64(cs_in + iface::CS_IN_RINGBUF_BASE, ring_bo.gpu_va);
        wr32(cs_in + iface::CS_IN_RINGBUF_SIZE, ring_bo.len as u32);
        wr64(cs_in + iface::CS_IN_HEAP_START, 0);
        wr64(cs_in + iface::CS_IN_HEAP_END, 0);
        wr64(cs_in + iface::CS_IN_RINGBUF_INPUT, ring_in_fw_va);
        wr64(cs_in + iface::CS_IN_RINGBUF_OUTPUT, ring_out_fw_va);
        wr32(
            cs_in + iface::CS_IN_CONFIG,
            iface::cs_config(0, doorbell_id as u8),
        );
        wr32(cs_in + iface::CS_IN_ACK_IRQ_MASK, 0xFFFF_FFFF);
        // panthor uses START | EXTRACT_EVENT | IDLE_SYNC_WAIT | IDLE_EMPTY = 0x511.
        // CS_EXTRACT_EVENT (BIT4) enables extract-pointer advance tracking in CS_OUT_ACK.
        let cs_req_val = iface::CS_STATE_START
            | iface::CS_EXTRACT_EVENT
            | iface::CS_IDLE_SYNC_WAIT
            | iface::CS_IDLE_EMPTY;
        wr32(cs_in + iface::CS_IN_REQ, cs_req_val);
        flush(cs_in, cs_in + 0xD0);

        log_kv(uart, "  CS_IN_REQ_WR    ", cs_req_val as u64);
        log_kv(uart, "  CS_IN_RINGBUF_BA", ring_bo.gpu_va);
        log_kv(uart, "  CS_IN_RINGBUF_SZ", ring_bo.len as u64);
        log_kv(uart, "  QIF_INSERT      ", n_bytes);
        log_kv(uart, "  CS_IN_RB_IN_FWV ", ring_in_fw_va);
        log_kv(uart, "  CS_IN_RB_OUT_FWV", ring_out_fw_va);

        // Config readback dump: read what the MCU will actually see in the iface
        // pages (after our flush) so a semantic FATAL can be traced to a field.
        log_kv(uart, "  RB_QIF_DELTA    ", ring_out_fw_va - ring_in_fw_va);
        log_kv(
            uart,
            "  CSG_IN_CONFIG_RB",
            rd32(csg_in + iface::CSG_IN_CONFIG) as u64, // expect raw AS (1)
        );
        log_kv(
            uart,
            "  CSG_ALLOW_C_RB  ",
            rd32(csg_in + iface::CSG_IN_ALLOW_COMPUTE) as u64,
        );
        log_kv(
            uart,
            "  CSG_ALLOW_F_RB  ",
            rd32(csg_in + iface::CSG_IN_ALLOW_FRAGMENT) as u64,
        );
        log_kv(
            uart,
            "  CSG_ALLOW_O_RB  ",
            rd32(csg_in + iface::CSG_IN_ALLOW_OTHER) as u64,
        );
        log_kv(
            uart,
            "  CSG_SUSPEND_RB  ",
            ((csg_in + iface::CSG_IN_SUSPEND_BUF) as *const u64).read_volatile(),
        );
        log_kv(
            uart,
            "  CSG_PROTM_RB    ",
            ((csg_in + iface::CSG_IN_PROTM_SUSPEND_BUF) as *const u64).read_volatile(),
        );
        log_kv(
            uart,
            "  CS_IN_CONFIG_RB ",
            rd32(cs_in + iface::CS_IN_CONFIG) as u64,
        );
        log_kv(
            uart,
            "  EP_REQ32_RB     ",
            rd32(csg_in + iface::CSG_IN_ENDPOINT_REQ) as u64,
        );
        log_kv(
            uart,
            "  EP_REQ2_RB      ",
            rd32(csg_in + iface::CSG_IN_ENDPOINT_REQ2) as u64,
        );
        log_kv(
            uart,
            "  CSG_ACK_IRQ_RB  ",
            rd32(csg_in + iface::CSG_IN_ACK_IRQ_MASK) as u64,
        );
        log_kv(
            uart,
            "  CS_ACK_IRQ_RB   ",
            rd32(cs_in + iface::CS_IN_ACK_IRQ_MASK) as u64,
        );

        // RAW CSG iface dump at key offsets — confirms what the firmware will actually
        // see. Critical: +0x50 must == as_id (e.g. 1 for AS1).
        let csg32 = csg_in as *const u32;
        log_kv(uart, "  RAW CSG+0x20    ", (*csg32.add(0x20 / 4)) as u64); // allow_compute_lo
        log_kv(uart, "  RAW CSG+0x28    ", (*csg32.add(0x28 / 4)) as u64); // allow_fragment_lo
        log_kv(uart, "  RAW CSG+0x30    ", (*csg32.add(0x30 / 4)) as u64); // allow_other
        log_kv(uart, "  RAW CSG+0x34    ", (*csg32.add(0x34 / 4)) as u64); // endpoint_req
        log_kv(uart, "  RAW CSG+0x40    ", (*csg32.add(0x40 / 4)) as u64); // suspend_buf_lo
        log_kv(uart, "  RAW CSG+0x48    ", (*csg32.add(0x48 / 4)) as u64); // protm_suspend_lo
        log_kv(uart, "  RAW CSG+0x50    ", (*csg32.add(0x50 / 4)) as u64); // config / AS index
        log_kv(uart, "  RAW CSG+0x54    ", (*csg32.add(0x54 / 4)) as u64); // iter_trace_config

        // AS0 + AS1 full diagnostic: TRANSTAB_LO, TRANSCFG_LO, MEMATTR, STATUS.
        // AS0 = firmware/MCU VM; AS1 = group/data VM. Both must be properly configured.
        let as_base = |slot: usize| base + regs::MMU_AS0_BASE + slot * regs::AS_STRIDE;
        for (label_tt, label_tc, label_ma, label_st, label_fa, label_fl, slot) in [
            (
                "AS0_TRANSTAB_LO ",
                "AS0_TRANSCFG_LO ",
                "AS0_MEMATTR     ",
                "AS0_STATUS      ",
                "AS0_FAULTSTATUS ",
                "AS0_FAULTADDR_LO",
                0usize,
            ),
            (
                "AS1_TRANSTAB_LO ",
                "AS1_TRANSCFG_LO ",
                "AS1_MEMATTR     ",
                "AS1_STATUS      ",
                "AS1_FAULTSTATUS ",
                "AS1_FAULTADDR_LO",
                1usize,
            ),
        ] {
            let ab = as_base(slot);
            log_kv(uart, label_tt, rd32(ab + regs::AS_TRANSTAB_LO) as u64);
            log_kv(uart, label_tc, rd32(ab + regs::AS_TRANSCFG_LO) as u64);
            log_kv(uart, label_ma, rd32(ab + regs::AS_MEMATTR_LO) as u64);
            log_kv(uart, label_st, rd32(ab + regs::AS_STATUS) as u64);
            log_kv(uart, label_fa, rd32(ab + regs::AS_FAULTSTATUS) as u64);
            log_kv(uart, label_fl, rd32(ab + regs::AS_FAULTADDRESS_LO) as u64);
        }

        // Toggle GLB_IN.doorbell_req for CSG slot 0 and ring the global doorbell ONCE.
        // panthor's csg_slot_prog_once does NOT write CSG_IN.doorbell_req here — the MCU
        // scans CS_IN.req directly when processing a CSG via the global doorbell.
        // CSG_IN.doorbell_req is for ongoing work within an already-running CSG only.
        let csg_mask: u32 = 1 << csg_idx;
        flush(glb_in, glb_in + 0x10);
        flush(glb_out, glb_out + 0x10);
        let cur_db_req = rd32(glb_in + GLB_DOORBELL_REQ_OFF);
        let db_ack = rd32(glb_out + GLB_DOORBELL_ACK_OFF);
        let new_db_req = (cur_db_req & !csg_mask) | ((db_ack ^ csg_mask) & csg_mask);
        log_kv(uart, "  cur_glb_db      ", cur_db_req as u64);
        log_kv(uart, "  glb_db_ack      ", db_ack as u64);
        log_kv(uart, "  new_glb_db      ", new_db_req as u64);
        wr32(glb_in + GLB_DOORBELL_REQ_OFF, new_db_req);
        flush(glb_in, glb_in + 0x10);
        // Checkpoint B: MCU state after all CSG/CS iface writes, before the ring.
        // If BEGIN was 1 and this is 3, our interface writes crashed the MCU.
        log_kv(
            uart,
            "  MCU_STATUS_PREDB",
            rd32(base + regs::MCU_STATUS) as u64,
        );
        ring_doorbell(base, 0); // global doorbell id=0 — covers CSG + CS in one shot

        // Poll GLB_OUT.doorbell_ack for the CSG mask bit.
        if !csf_quiet() {
            uart.write_line("mali: CSG+CS kicked (combined ring), polling acks...");
        }
        let want_db_bit = new_db_req & csg_mask;
        for _ in 0..1_000_000_u32 {
            flush(glb_out, glb_out + 0x10);
            if rd32(glb_out + GLB_DOORBELL_ACK_OFF) & csg_mask == want_db_bit {
                break;
            }
            core::hint::spin_loop();
        }
        log_kv(
            uart,
            "  GLB_DB_ACK      ",
            rd32(glb_out + GLB_DOORBELL_ACK_OFF) as u64,
        );
        ((base + regs::JOB_INT_CLEAR) as *mut u32).write_volatile(regs::JOB_INT_GLOBAL_IF);

        // Drain MCU→Host events (panthor_fw_handle_global() equivalent).
        for _ in 0..128_u32 {
            flush(glb_out, glb_out + 0x10);
            flush(glb_in, glb_in + 0x10);
            let mcu_req = rd32(glb_out + GLB_MCU_REQ_OFF);
            let host_ack = rd32(glb_in + GLB_HOST_ACK_OFF);
            if mcu_req == host_ack {
                break;
            }
            log_kv(uart, "  MCU_REQ_EVT     ", mcu_req as u64);
            wr32(glb_in + GLB_HOST_ACK_OFF, mcu_req);
            flush(glb_in, glb_in + 0x10);
            ring_doorbell(base, 0);
            for _ in 0..10_000_u32 {
                core::hint::spin_loop();
            }
        }
        log_kv(
            uart,
            "  GLB_MCU_REQ     ",
            rd32(glb_out + GLB_MCU_REQ_OFF) as u64,
        );

        // Poll CSG_OUT_ACK for the exact state/toggle bits written in CSG_IN_REQ.
        // CSG_ENDPOINT_CONFIG is a toggle/event bit: if CUR_CSG_ACK already had
        // it set, csg_req_val clears the bit and the valid ACK is START without
        // ENDPOINT_CONFIG. Waiting unconditionally for 0x11 false-times out.
        // FW v1.5.0: drain PROTM_ENTER / MCU events every 64K iters so MCU can proceed.
        let (want_csg, mask_csg) = iface::csg_ack_expectation(csg_req_val);
        let mut csg_acked = false;
        for iter in 0..20_000_000_u32 {
            if iter & 0xFFFF == 0 {
                flush(glb_out, glb_out + 0x10);
                flush(glb_in, glb_in + 0x10);
                let mcu_req = rd32(glb_out + GLB_MCU_REQ_OFF);
                let host_ack = rd32(glb_in + GLB_HOST_ACK_OFF);
                if mcu_req != host_ack {
                    wr32(glb_in + GLB_HOST_ACK_OFF, mcu_req);
                    flush(glb_in, glb_in + 0x10);
                    ring_doorbell(base, 0);
                }
            }
            inv(csg_out, csg_out + 0x20);
            if rd32(csg_out + iface::CSG_OUT_ACK) & mask_csg == want_csg {
                csg_acked = true;
                break;
            }
            core::hint::spin_loop();
        }
        // MCU_STATUS: 1=enabled, 2=halt, 3=FATAL (firmware crashed). Compare with
        // MCU_STATUS_BEGIN / MCU_STATUS_PREDB to locate when it went fatal.
        log_kv(
            uart,
            "  MCU_STATUS_FINAL",
            rd32(base + regs::MCU_STATUS) as u64,
        );
        log_kv(
            uart,
            "  GLB_MCU_REQ_FIN ",
            rd32(glb_out + GLB_MCU_REQ_OFF) as u64,
        );
        log_kv(
            uart,
            "  GLB_HOST_ACK_FIN",
            rd32(glb_in + GLB_HOST_ACK_OFF) as u64,
        );
        log_kv(
            uart,
            "  CSG_OUT_ACK     ",
            rd32(csg_out + iface::CSG_OUT_ACK) as u64,
        );
        log_kv(
            uart,
            "  CSG_OUT_DB_ACK  ",
            rd32(csg_out + iface::CSG_OUT_DOORBELL_ACK) as u64,
        );
        log_kv(
            uart,
            "  CSG_STATUS_STATE",
            rd32(csg_out + iface::CSG_OUT_STATUS_STATE) as u64,
        );
        if !csg_acked {
            uart.write_line("mali: ERR CSG not acked (GlbAckTimeout)");
            // FATAL-reason probe: the firmware may report why it halted via the
            // global output iface and/or the CSG output words. Dump the global
            // output ack + first words and the full CSG output block + GPU IRQ.
            flush(glb_out, glb_out + 0x20);
            log_kv(uart, "  GLB_OUT_ACK     ", rd32(glb_out + 0x00) as u64);
            log_kv(uart, "  GLB_OUT_W04     ", rd32(glb_out + 0x04) as u64);
            log_kv(uart, "  GLB_OUT_W08     ", rd32(glb_out + 0x08) as u64);
            log_kv(uart, "  GLB_OUT_W0C     ", rd32(glb_out + 0x0C) as u64);
            // GLB output: ack@0, doorbell_ack@8, halt_status@0x10.
            // Firmware halt codes: 0x4e=panic, 0x4f=watchdog (may be 0 on bare FATAL).
            log_kv(uart, "  GLB_OUT_HALT    ", rd32(glb_out + 0x10) as u64);
            log_kv(
                uart,
                "  GPU_IRQ_RAWSTAT ",
                rd32(base + regs::GPU_IRQ_RAWSTAT) as u64,
            );
            inv(csg_out, csg_out + 0x20);
            log_kv(uart, "  CSG_OUT_W04     ", rd32(csg_out + 0x04) as u64);
            log_kv(uart, "  CSG_OUT_CS_IRQ  ", rd32(csg_out + 0x0C) as u64);
            log_kv(uart, "  CSG_OUT_RES_DEP ", rd32(csg_out + 0x1C) as u64);
            dump_faults(base, as_id, uart);
            return Err(MaliError::GlbAckTimeout);
        }
        if !csf_quiet() {
            uart.write_line("mali: CSG ACKED (STATE_START + ENDPOINT_CONFIG combined)");
        }

        // Wait for the MCU to power up the shader and tiler cores.
        // EP_CURRENT stays 0 and RUN_FRAGMENT stalls indefinitely until
        // SHADER_READY_LO has the requested cores (allow_fragment mask).
        // Core power-on after CSG_STATE_START can take 10–50 ms.
        // Poll SHADER_READY_LO until bit 0 (first_shader=0x1) is set.
        for _ in 0..50_000_000_u32 {
            if rd32(base + regs::SHADER_READY_LO) & (first_shader as u32) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        log_kv(
            uart,
            "  SHADER_READY_LO ",
            rd32(base + regs::SHADER_READY_LO) as u64,
        );
        log_kv(
            uart,
            "  TILER_READY_LO  ",
            rd32(base + regs::TILER_READY_LO) as u64,
        );

        // Log endpoint state for diagnostic visibility.
        log_kv(
            uart,
            "  CSG_EP_CURRENT  ",
            rd32(csg_out + iface::CSG_OUT_STATUS_EP_CURRENT) as u64,
        );
        log_kv(
            uart,
            "  CSG_EP_REQ_ECHO ",
            rd32(csg_out + iface::CSG_OUT_STATUS_EP_REQ) as u64,
        );
        log_kv(
            uart,
            "  CSG_DB_ACK      ",
            rd32(csg_out + iface::CSG_OUT_DOORBELL_ACK) as u64,
        );

        // Poll CS_OUT_ACK for CS_STATE_START. Required checkpoint: CS_OUT_ACK=0x11
        // (STATE_START | EXTRACT_EVENT) AND QIF_OUT_ACTIVE=1 before submitting work.
        let want_cs = iface::CS_STATE_START;
        for _ in 0..2_000_000_u32 {
            inv(cs_out, cs_out + 0x10);
            if rd32(cs_out + iface::CS_OUT_ACK) & iface::CS_STATE_MASK == want_cs {
                break;
            }
            core::hint::spin_loop();
        }
        inv(cs_out, cs_out + 0x60);
        log_kv(
            uart,
            "  CS_OUT_ACK      ",
            rd32(cs_out + iface::CS_OUT_ACK) as u64,
        );
        log_kv(
            uart,
            "  QIF_OUT_ACTIVE  ",
            rd32(cs_out + iface::CS_OUT_STATUS_SCOREBOARDS) as u64, // ACTIVE @0x44 (QIF_OUT offset 4)
        );
        // Read QIF_OUT.active directly (offset 4 in the QIF output page).
        {
            crate::arch::aarch64::invalidate_data_cache_range(
                qif_cpu + QIF_OUT_OFF,
                qif_cpu + QIF_OUT_OFF + 16,
            );
            let qif_active = unsafe { ((qif_cpu + QIF_OUT_OFF + 8) as *const u32).read_volatile() };
            log_kv(uart, "  QIF_OUT_ACTIVE_P", qif_active as u64);
        }
    } // close the bind's combined CSG/CS programming `unsafe` block

    // Bind complete: the CSG/CS are STARTED and the cores are powered. Hand the resolved firmware
    // interface pointers + the loaded ring's byte-count to `cs_kick` / `cs_wait`.
    Ok(BoundGroup {
        as_id,
        csg_idx,
        cs_idx,
        glb_in,
        glb_out,
        csg_in,
        csg_out,
        cs_in,
        cs_out,
        qif_cpu,
        n_bytes,
    })
}

/// Phase 2 of the CSF submit: publish the ring insert pointer and ring the user + CSG + global
/// doorbells so the MCU consumes the already-loaded work packet, servicing one tiler-heap OOM if the
/// firmware requests a chunk. Does **not** wait on the syncobj — that is [`cs_wait`]. The async path
/// calls this, runs other work (e.g. NPU AI on the next frame), then calls [`cs_wait`].
#[cfg(target_os = "none")]
pub fn cs_kick(
    base: usize,
    bg: &BoundGroup,
    ring_bo: &Bo,
    tiler_heap_chunk_gpu_va: u64,
    uart: &mut crate::drivers::uart::Uart,
) {
    use super::fw::glb::{GLB_DOORBELL_ACK_OFF, GLB_DOORBELL_REQ_OFF};
    let flush = crate::arch::aarch64::flush_data_cache_range;
    let inv = crate::arch::aarch64::invalidate_data_cache_range;
    const STARTUP_ONLY: bool = false;
    const QIF_IN_OFF: usize = 0x0;
    const QIF_OUT_OFF: usize = 0x1000;
    let csg_idx = bg.csg_idx;
    let cs_idx = bg.cs_idx;
    let glb_in = bg.glb_in;
    let glb_out = bg.glb_out;
    let csg_in = bg.csg_in;
    let csg_out = bg.csg_out;
    let cs_in = bg.cs_in;
    let cs_out = bg.cs_out;
    let qif_cpu = bg.qif_cpu;
    let n_bytes = bg.n_bytes;
    // CSG slot bitmask for the global doorbell toggle (was a bind local; recompute here).
    let csg_mask: u32 = 1 << csg_idx;
    unsafe {
        // ── Submit the work packet ───────────────────────────────────────────────
        // HW-LEARNED: this bare-metal MCU does NOT consume the ring from the direct
        // user doorbell (route A produced QIF_OUT_EXT_A=0); it advances only via the
        // CSG_IN.doorbell_req toggle + global doorbell 0 (route B gave 0x18). So that
        // is THE submission wake here, not a fallback. Publish insert, dump the ring
        // (top byte = opcode) so any stall instruction is identifiable, then wake.
        if !STARTUP_ONLY && n_bytes > 0 {
            let read_extract = |q: usize| -> u64 {
                crate::arch::aarch64::invalidate_data_cache_range(q, q + 16);
                unsafe { (q as *const u64).read_volatile() }
            };
            let qif_out = qif_cpu + QIF_OUT_OFF;
            let fw_extract = read_extract(qif_out + iface::RINGBUF_OUT_EXTRACT);
            wr64(qif_cpu + QIF_IN_OFF + iface::RINGBUF_IN_EXTRACT, fw_extract);
            wr64(qif_cpu + QIF_IN_OFF + iface::RINGBUF_IN_INSERT, n_bytes);
            flush(qif_cpu + QIF_IN_OFF, qif_cpu + QIF_IN_OFF + 16);
            log_kv(uart, "  QIF_IN_INSERT   ", n_bytes);

            // Dump all ring qwords up to n_bytes; high byte = CSF opcode.
            // Previously capped at 8 while QIF_INSERT=0x80 (16 qwords) — mismatch.
            let n_qwords = (n_bytes as usize / 8).min(16);
            for i in 0..n_qwords {
                let w = ((ring_bo.cpu_va + i * 8) as *const u64).read_volatile();
                log_kv(uart, "  ring_qword      ", w);
            }

            // AS diagnostic snapshot immediately before the user-doorbell write.
            // Expect: AS0_FAULTSTATUS=0 (no MCU fault), AS1_TRANSTAB_LO != 0 (group
            // page table programmed), AS1_FAULTSTATUS=0 (no group fault yet).
            {
                let as0 = base + regs::MMU_AS0_BASE;
                let as1 = base + regs::MMU_AS0_BASE + regs::AS_STRIDE;
                log_kv(
                    uart,
                    "  AS0_FAULTSTATUS ",
                    rd32(as0 + regs::AS_FAULTSTATUS) as u64,
                );
                log_kv(
                    uart,
                    "  AS0_FAULTADDR_LO",
                    rd32(as0 + regs::AS_FAULTADDRESS_LO) as u64,
                );
                log_kv(
                    uart,
                    "  AS1_TRANSTAB_LO ",
                    rd32(as1 + regs::AS_TRANSTAB_LO) as u64,
                );
                log_kv(
                    uart,
                    "  AS1_TRANSCFG_LO ",
                    rd32(as1 + regs::AS_TRANSCFG_LO) as u64,
                );
                log_kv(
                    uart,
                    "  AS1_STATUS      ",
                    rd32(as1 + regs::AS_STATUS) as u64,
                );
                log_kv(
                    uart,
                    "  AS1_FAULTSTATUS ",
                    rd32(as1 + regs::AS_FAULTSTATUS) as u64,
                );
                log_kv(
                    uart,
                    "  AS1_FAULTADDR_LO",
                    rd32(as1 + regs::AS_FAULTADDRESS_LO) as u64,
                );
            }

            // HW-LEARNED wake = the COMBINATION (observed: user-DB-then-CSG/global gave
            // extract=0x18; CSG/global alone gave 0). The user doorbell marks "this CS
            // has new work"; the CSG_IN.doorbell_req toggle + global ring make the MCU
            // scan. Write the user doorbell FIRST, then the CSG/global ring.
            let user_db = ((rd32(cs_in + iface::CS_IN_CONFIG) >> 8) & 0xff) as usize;
            let db_addr = base + regs::CSF_DOORBELL + user_db * iface::DOORBELL_STRIDE;
            log_kv(uart, "  USER_DB_ADDR    ", db_addr as u64);
            (db_addr as *mut u32).write_volatile(1);
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));

            // Toggle CSG_IN.doorbell_req for the CS slot, then GLB doorbell_req(csg) +
            // ring global doorbell 0.
            let cs_mask = 1u32 << cs_idx;
            inv(csg_out, csg_out + 0x10);
            let cs_db_ack = rd32(csg_out + iface::CSG_OUT_DOORBELL_ACK);
            wr32(
                csg_in + iface::CSG_IN_DOORBELL_REQ,
                (cs_db_ack & !cs_mask) | ((cs_db_ack ^ cs_mask) & cs_mask),
            );
            flush(csg_in, csg_in + 0x10);
            flush(glb_in, glb_in + 0x10);
            flush(glb_out, glb_out + 0x10);
            let cur = rd32(glb_in + GLB_DOORBELL_REQ_OFF);
            let gack = rd32(glb_out + GLB_DOORBELL_ACK_OFF);
            wr32(
                glb_in + GLB_DOORBELL_REQ_OFF,
                (cur & !csg_mask) | ((gack ^ csg_mask) & csg_mask),
            );
            flush(glb_in, glb_in + 0x10);
            ring_doorbell(base, 0);
            core::arch::asm!("dsb sy", options(nostack, preserves_flags));
            // TILER_OOM responder state: the FW raises CS_OUT_ACK bit 26 when the bound
            // (zeroed) heap needs a chunk to bin into (HW 2026-06-27 #5: CS blocked at
            // HEAP_SET with CS_OUT_ACK=0x04000011). We have ONE pre-allocated chunk; hand
            // it over via CS_IN_HEAP_START/END + ack bit 26 + re-ring, matching panthor
            // cs_slot_process_tiler_oom_event_locked / kbase handle_oom_event.
            let chunk_encoded = if tiler_heap_chunk_gpu_va != 0 {
                (tiler_heap_chunk_gpu_va & !0xFFF) | ((super::tiler::CHUNK_SIZE_BYTES >> 12) as u64)
            } else {
                0
            };
            let mut oom_serviced = 0u32;
            let mut consumed = 0u64;
            let mut diag_ticks = 0u32;
            for tick in 0..5_000_000_u32 {
                consumed = read_extract(qif_out + iface::RINGBUF_OUT_EXTRACT);
                if consumed >= n_bytes {
                    break;
                }
                // Service a tiler-heap OOM if the FW is requesting a chunk. Checked on a
                // coarse cadence (the OOM blocks the CS and persists until serviced, so we
                // need only catch it within the timeout window, not instantly).
                if chunk_encoded != 0 && tick % 20_000 == 0 {
                    inv(cs_out, cs_out + 0x4);
                    let cs_ack = rd32(cs_out + iface::CS_OUT_ACK);
                    let cs_req = rd32(cs_in + iface::CS_IN_REQ);
                    if (cs_ack ^ cs_req) & iface::CS_TILER_OOM != 0 {
                        if oom_serviced == 0 {
                            inv(cs_out, cs_out + 0xE0);
                            log_kv(uart, "  TILER_OOM HEAP_ADDR", unsafe {
                                ((cs_out + iface::CS_OUT_HEAP_ADDRESS) as *const u64)
                                    .read_volatile()
                            });
                            // Provide our single chunk (encoded: VA[63:12] | pages[11:0]).
                            // panthor writes the same encoded value to both heap_start/end.
                            unsafe {
                                ((cs_in + iface::CS_IN_HEAP_START) as *mut u64)
                                    .write_volatile(chunk_encoded);
                                ((cs_in + iface::CS_IN_HEAP_END) as *mut u64)
                                    .write_volatile(chunk_encoded);
                            }
                            flush(cs_in, cs_in + 0x30);
                            // Ack TILER_OOM: match CS_IN_REQ bit 26 to CS_OUT_ACK bit 26.
                            wr32(
                                cs_in + iface::CS_IN_REQ,
                                (cs_req & !iface::CS_TILER_OOM) | (cs_ack & iface::CS_TILER_OOM),
                            );
                            flush(cs_in, cs_in + 0x10);
                            // Re-ring the doorbell so the MCU re-scans this CS (same wake
                            // sequence as the initial kick: user DB + CSG doorbell_req toggle
                            // + global doorbell ring).
                            let cs_mask = 1u32 << cs_idx;
                            let csg_mask = 1u32 << csg_idx;
                            unsafe {
                                (db_addr as *mut u32).write_volatile(1);
                                core::arch::asm!("dsb sy", options(nostack, preserves_flags));
                            }
                            inv(csg_out, csg_out + 0x10);
                            let cs_db_ack = rd32(csg_out + iface::CSG_OUT_DOORBELL_ACK);
                            wr32(
                                csg_in + iface::CSG_IN_DOORBELL_REQ,
                                (cs_db_ack & !cs_mask) | ((cs_db_ack ^ cs_mask) & cs_mask),
                            );
                            flush(csg_in, csg_in + 0x10);
                            let cur = rd32(glb_in + GLB_DOORBELL_REQ_OFF);
                            let gack = rd32(glb_out + GLB_DOORBELL_ACK_OFF);
                            wr32(
                                glb_in + GLB_DOORBELL_REQ_OFF,
                                (cur & !csg_mask) | ((gack ^ csg_mask) & csg_mask),
                            );
                            flush(glb_in, glb_in + 0x10);
                            ring_doorbell(base, 0);
                            unsafe {
                                core::arch::asm!("dsb sy", options(nostack, preserves_flags))
                            };
                            oom_serviced = 1;
                            log_kv(uart, "  TILER_OOM serviced ", chunk_encoded);
                        } else {
                            // A second OOM means one 256 KiB chunk did not hold the
                            // fullscreen primitive — single-chunk path exhausted. Log once.
                            if oom_serviced == 1 {
                                oom_serviced = 2;
                                uart.write_line(
                                    "  TILER_OOM #2 — single chunk exhausted (need >1 chunk)",
                                );
                            }
                        }
                    }
                }
                // Emit one diagnostic snapshot every 500k iterations (up to 10 lines).
                if tick % 500_000 == 0 && diag_ticks < 10 {
                    diag_ticks += 1;
                    inv(csg_out, csg_out + 0x40);
                    inv(cs_out, cs_out + 0x20);
                    log_kv(uart, "  DIAG_EXT        ", consumed);
                    log_kv(
                        uart,
                        "  DIAG_EP_CURRENT ",
                        rd32(csg_out + iface::CSG_OUT_STATUS_EP_CURRENT) as u64,
                    );
                    log_kv(
                        uart,
                        "  DIAG_EP_REQ_ECHO",
                        rd32(csg_out + iface::CSG_OUT_STATUS_EP_REQ) as u64,
                    );
                    log_kv(
                        uart,
                        "  DIAG_CSG_STATE  ",
                        rd32(csg_out + iface::CSG_OUT_STATUS_STATE) as u64,
                    );
                    log_kv(
                        uart,
                        "  DIAG_CS_FAULT   ",
                        rd32(cs_out + iface::CS_OUT_FAULT) as u64,
                    );
                    log_kv(
                        uart,
                        "  DIAG_CS_FATAL   ",
                        rd32(cs_out + iface::CS_OUT_FATAL) as u64,
                    );
                }
                core::hint::spin_loop();
            }
            log_kv(uart, "  QIF_OUT_EXTRACT ", consumed);
            log_kv(uart, "  QIF_OUT_ACTIVE  ", read_extract(qif_out + 8));
            log_kv(
                uart,
                "  CS_OUT_ACK_SUB  ",
                rd32(cs_out + iface::CS_OUT_ACK) as u64,
            );
            // Post-stall endpoint + resource dump: flush both firmware-owned output
            // pages, then log all fields that localise why the CS is stuck.
            // Per panthor_fw.h: CSG status_endpoint_current@0x30(u32),
            // status_endpoint_req@0x34(u32), resource_dep@0x1C(u32).
            // Per panthor_fw.h: CS fault@0x80, fatal@0x84 (not 0x10/0x14).
            // Invalidate (DC IVAC) firmware-owned output pages — firmware has written
            // them to DRAM; DC CIVAC would dirty-clean stale CPU lines back to DRAM
            // and hide the FW-written data.
            let inv = crate::arch::aarch64::invalidate_data_cache_range;
            inv(csg_out, csg_out + 0x40);
            inv(cs_out, cs_out + 0xA0); // cover through fatal_info@0x90+8
            if !csf_quiet() {
                uart.write_line("mali: post-stall CSG+CS dump");
            }
            log_kv(
                uart,
                "  PS_EP_CURRENT   ",
                rd32(csg_out + iface::CSG_OUT_STATUS_EP_CURRENT) as u64,
            );
            log_kv(
                uart,
                "  PS_EP_REQ_ECHO  ",
                rd32(csg_out + iface::CSG_OUT_STATUS_EP_REQ) as u64,
            );
            log_kv(
                uart,
                "  PS_CSG_STATE    ",
                rd32(csg_out + iface::CSG_OUT_STATUS_STATE) as u64,
            );
            log_kv(uart, "  PS_RESOURCE_DEP ", rd32(csg_out + 0x1C) as u64);
            log_kv(
                uart,
                "  PS_CS_FAULT     ",
                rd32(cs_out + iface::CS_OUT_FAULT) as u64,
            );
            log_kv(
                uart,
                "  PS_CS_FATAL     ",
                rd32(cs_out + iface::CS_OUT_FATAL) as u64,
            );
            // Raw CS output dump (0x00..0x9C) — emitted on CS_FATAL_EVENT for full decode.
            let cs_ack = rd32(cs_out + iface::CS_OUT_ACK);
            if cs_ack & iface::CS_FATAL_EVENT != 0 {
                uart.write_line("mali: CS_FATAL_EVENT set — raw CS output dump:");
                let mut off = 0usize;
                while off < 0xA0 {
                    log_kv(
                        uart,
                        "  CS_OUT_RAW      ",
                        ((off as u64) << 32) | rd32(cs_out + off) as u64,
                    );
                    off += 4;
                }
            }
            // Full CS output 0x40–0x90 block — re-invalidate before reading.
            inv(cs_out, cs_out + 0xA0);
            log_kv(uart, "  PS_CS_CMDPTR    ", unsafe {
                ((cs_out + iface::CS_OUT_STATUS_CMD_PTR) as *const u64).read_volatile()
            });
            log_kv(
                uart,
                "  PS_CS_WAIT      ",
                rd32(cs_out + iface::CS_OUT_STATUS_WAIT) as u64,
            );
            log_kv(
                uart,
                "  PS_CS_REQ_RES   ",
                rd32(cs_out + iface::CS_OUT_STATUS_REQ_RESOURCE) as u64,
            );
            log_kv(uart, "  PS_CS_WSYNC_PTR ", unsafe {
                ((cs_out + iface::CS_OUT_WAIT_SYNC_PTR) as *const u64).read_volatile()
            });
            log_kv(
                uart,
                "  PS_CS_WSYNC_VAL ",
                rd32(cs_out + iface::CS_OUT_WAIT_SYNC_VALUE) as u64,
            );
            log_kv(
                uart,
                "  PS_CS_SCOREBOARDS",
                rd32(cs_out + iface::CS_OUT_STATUS_SCOREBOARDS) as u64,
            );
            log_kv(
                uart,
                "  PS_CS_BLOCKED   ",
                rd32(cs_out + iface::CS_OUT_STATUS_BLOCKED_REASON) as u64,
            );
            log_kv(uart, "  PS_CS_FAULT_INFO", unsafe {
                ((cs_out + iface::CS_OUT_FAULT_INFO) as *const u64).read_volatile()
            });
            log_kv(uart, "  PS_CS_FATAL_INFO", unsafe {
                ((cs_out + iface::CS_OUT_FATAL_INFO) as *const u64).read_volatile()
            });
            // Power-state snapshot: SHADER_READY/TILER_READY must be non-zero for
            // RUN_FRAGMENT to dispatch. If zero, the MCU never powered the shader cores
            // (e.g. core_en_mask not propagated, or ALLOC_EN not effective yet).
            log_kv(
                uart,
                "  PS_SHADER_READY ",
                unsafe { rd32(base + regs::SHADER_READY_LO) } as u64,
            );
            log_kv(
                uart,
                "  PS_TILER_READY  ",
                unsafe { rd32(base + regs::TILER_READY_LO) } as u64,
            );
            log_kv(
                uart,
                "  PS_L2_READY     ",
                unsafe { rd32(base + regs::L2_READY_LO) } as u64,
            );
            log_kv(
                uart,
                "  PS_GPU_STATUS   ",
                unsafe { rd32(base + regs::GPU_STATUS) } as u64,
            );
        }
    } // close cs_kick's `unsafe` block
}

/// Phase 3 of the CSF submit: poll the syncobj BO until the GPU signals completion, then (when
/// `terminate`) TERMINATE the CSG so the next bind gets a clean endpoint. `terminate=false` keeps
/// the group resident; [`run_group_clear`] always passes true so the one-shot paths
/// (gpu compute-clear / fill / blit) are byte-for-byte identical.
#[cfg(target_os = "none")]
pub fn cs_wait(
    base: usize,
    bg: &BoundGroup,
    sync_bo: &Bo,
    terminate: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), MaliError> {
    use super::fw::glb::{GLB_DOORBELL_ACK_OFF, GLB_DOORBELL_REQ_OFF};
    let flush = crate::arch::aarch64::flush_data_cache_range;
    let inv = crate::arch::aarch64::invalidate_data_cache_range;
    const NOP_RING_TEST: bool = false;
    const ENDPT_ONLY_TEST: bool = false;
    const QIF_OUT_OFF: usize = 0x1000;
    let as_id = bg.as_id;
    let csg_idx = bg.csg_idx;
    let glb_in = bg.glb_in;
    let glb_out = bg.glb_out;
    let csg_in = bg.csg_in;
    let csg_out = bg.csg_out;
    let cs_out = bg.cs_out;
    let qif_cpu = bg.qif_cpu;

    // ── Wait for the clear's syncobj (EVADD64 writes 1) ───────────────────────
    if NOP_RING_TEST || ENDPT_ONLY_TEST {
        uart.write_line("mali: transport/ENDPT test: skip syncobj wait");
        return Ok(());
    }
    // NO_FRAG_TEST, ENDPT_FULL_TEST, and production path all wait for syncobj.
    if !csf_quiet() {
        uart.write_line("mali: waiting for syncobj...");
    }
    for _ in 0..5_000_000_u32 {
        crate::arch::aarch64::invalidate_data_cache_range(sync_bo.cpu_va, sync_bo.cpu_va + 64);
        let v = unsafe { (sync_bo.cpu_va as *const u64).read_volatile() };
        if v != 0 {
            if !csf_quiet() {
                uart.write_line("mali: syncobj SIGNALLED — clear complete");
            }
            // `terminate=false` (the persistent / async path) keeps the CSG resident for the next
            // submit; run_group_clear passes true so the one-shot paths terminate exactly as before.
            if !terminate {
                return Ok(());
            }
            // Terminate CSG to release fragment endpoint before the next run.
            // Without TERMINATE the next gpu_clear/gpu_fullscreen-clear blocks
            // at ENDPT because the endpoint is still owned by this CSG instance.
            // Must use the full GLB doorbell toggle protocol — bare ring_doorbell()
            // is ignored by the MCU because it doesn't see a GLB_DOORBELL_REQ toggle.
            unsafe {
                inv(csg_out, csg_out + 8);
                let cur_ack = rd32(csg_out + iface::CSG_OUT_ACK);
                // Clear STATE and EP_CFG so ACK lands at 0x00; next START XOR-toggles EP_CFG 0→1.
                let term_req = (cur_ack & !(iface::CSG_STATE_MASK | iface::CSG_ENDPOINT_CONFIG))
                    | iface::CSG_STATE_TERMINATE;
                wr32(csg_in + iface::CSG_IN_REQ, term_req);
                flush(csg_in, csg_in + 8);
                // Full GLB doorbell protocol: toggle CSG bit, then ring.
                let exit_csg_mask: u32 = 1 << csg_idx;
                flush(glb_in, glb_in + 0x10);
                flush(glb_out, glb_out + 0x10);
                let cur_db = rd32(glb_in + GLB_DOORBELL_REQ_OFF);
                let db_ack = rd32(glb_out + GLB_DOORBELL_ACK_OFF);
                let new_db = (cur_db & !exit_csg_mask) | ((db_ack ^ exit_csg_mask) & exit_csg_mask);
                let want_db = new_db & exit_csg_mask;
                wr32(glb_in + GLB_DOORBELL_REQ_OFF, new_db);
                flush(glb_in, glb_in + 0x10);
                ring_doorbell(base, 0);
                // Phase 1: poll GLB_DOORBELL_ACK to confirm MCU received the doorbell ring.
                let mut term_db_ok = false;
                for _ in 0..2_000_000_u32 {
                    flush(glb_out, glb_out + 0x10);
                    if rd32(glb_out + GLB_DOORBELL_ACK_OFF) & exit_csg_mask == want_db {
                        term_db_ok = true;
                        break;
                    }
                    core::hint::spin_loop();
                }
                log_kv(uart, "  TERM_EXIT_DBOK  ", term_db_ok as u64);
                // Phase 2: poll CSG_OUT_ACK for STATE=INACTIVE(0) — MCU echoes back
                // the written TERMINATE (STATE=0) request when complete.
                let mut term_ok = false;
                for _ in 0..5_000_000_u32 {
                    inv(csg_out, csg_out + 8);
                    let s = rd32(csg_out + iface::CSG_OUT_ACK) & iface::CSG_STATE_MASK;
                    if s == iface::CSG_STATE_TERMINATE || s == 0 {
                        term_ok = true;
                        break;
                    }
                    core::hint::spin_loop();
                }
                inv(csg_out, csg_out + 8);
                log_kv(
                    uart,
                    "  TERM_EXIT_ACK   ",
                    (rd32(csg_out + iface::CSG_OUT_ACK) & iface::CSG_STATE_MASK) as u64,
                );
                if !term_ok {
                    uart.write_line("mali: WARN exit TERMINATE timed out");
                }
            }
            return Ok(());
        }
        core::hint::spin_loop();
    }
    // Syncobj never signalled: dump the live ring + CS state + faults.
    uart.write_line("mali: ERR syncobj timeout (CsTimeout)");
    unsafe {
        crate::arch::aarch64::invalidate_data_cache_range(sync_bo.cpu_va, sync_bo.cpu_va + 64);
        log_kv(
            uart,
            "  syncobj_val     ",
            (sync_bo.cpu_va as *const u64).read_volatile(),
        );
        crate::arch::aarch64::invalidate_data_cache_range(
            qif_cpu + QIF_OUT_OFF,
            qif_cpu + QIF_OUT_OFF + 16,
        );
        log_kv(
            uart,
            "  cs_out_extract  ",
            ((qif_cpu + QIF_OUT_OFF) as *const u64).read_volatile(),
        );
        log_kv(
            uart,
            "  CS_OUT_ACK      ",
            rd32(cs_out + iface::CS_OUT_ACK) as u64,
        );
        log_kv(
            uart,
            "  CSG_STATUS_STATE",
            rd32(csg_out + iface::CSG_OUT_STATUS_STATE) as u64,
        );
        dump_faults(base, as_id, uart);
    }
    Err(MaliError::CsTimeout)
}

/// Submit an already-bound group's work packet and block until it completes: [`cs_kick`] then
/// [`cs_wait`]. `terminate` releases the CSG on completion (the one-shot paths pass true).
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn cs_submit_and_wait(
    base: usize,
    bg: &BoundGroup,
    ring_bo: &Bo,
    sync_bo: &Bo,
    tiler_heap_chunk_gpu_va: u64,
    terminate: bool,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), MaliError> {
    cs_kick(base, bg, ring_bo, tiler_heap_chunk_gpu_va, uart);
    cs_wait(base, bg, sync_bo, terminate, uart)
}

/// Bind CSG slot 0 to MMU address space `as_id`, bind CS slot 0 to the ring, kick, and poll the
/// clear's syncobj until the job signals it. Defined as `csg_bind_once` + `cs_submit_and_wait` so the
/// one-shot paths (`gpu compute-clear` / `fill` / `blit`) are byte-for-byte identical to the prior
/// monolithic implementation (regression guard); the persistent / async blit context reaches into
/// the three phases directly.
///
/// Pre-conditions (caller / `graphics::compute_*`):
/// - The MCU is booted and `global_init` has committed `GLB_CFG_ALLOC_EN`.
/// - `as_id` (1-31) is already programmed (`mmu::program_as`) with a page table mapping `sync_bo`,
///   the FBD/RT + render-target BOs (group AS1 data BOs).
/// - `cs_words` is the command stream (copied into the AS0 FW ring here).
/// - `ring_in_bo` / `ring_out_bo` / `suspend_bo` / `protm_suspend_bo` are ignored — the AS0-resident
///   counterparts initialised in `mali::init` are used instead.
/// - All those BOs have been DC-CIVAC-flushed by the caller (except the ring, copied + flushed here).
///
/// # Errors
/// - `FirmwareBad`   — global iface not mapped, group/stream count 0, or undersized suspend BOs.
/// - `GlbAckTimeout` — CSG START not acknowledged within the poll cap.
/// - `CsTimeout`     — CS START not acknowledged, or the syncobj never signalled.
#[cfg(target_os = "none")]
#[allow(clippy::too_many_arguments)]
pub fn run_group_clear(
    base: usize,
    as_id: u32,
    ring_bo: &Bo,
    ring_in_bo: &Bo,
    ring_out_bo: &Bo,
    suspend_bo: &Bo,
    protm_suspend_bo: &Bo,
    sync_bo: &Bo,
    cs_words: &[u64],
    tiler_heap_chunk_gpu_va: u64,
    uart: &mut crate::drivers::uart::Uart,
) -> Result<(), MaliError> {
    // ring_in/out_bo + suspend/protm_suspend_bo are ignored (AS0-resident counterparts from
    // mali::init are used); kept in the signature for call-site compatibility.
    let _ = (ring_in_bo, ring_out_bo, suspend_bo, protm_suspend_bo);
    let bg = csg_bind_once(base, as_id, ring_bo, sync_bo, cs_words, uart)?;
    cs_submit_and_wait(
        base,
        &bg,
        ring_bo,
        sync_bo,
        tiler_heap_chunk_gpu_va,
        true,
        uart,
    )
}

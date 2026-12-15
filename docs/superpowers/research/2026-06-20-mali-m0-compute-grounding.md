# Mali-G610 M0 Compute Self-Test — Research Grounding (2026-06-20)

Primary-source grounding for the Mali-G610 3D track's first milestone (M0 compute
self-test). From two focused research passes (Mesa standalone compiler; panthor
CSF compute submission), cited to Mesa source (`src/panfrost`, genxml `v10.xml`),
the mainline `panthor` kernel driver, panvk, and Collabora/icecream95 RE work.
A broader end-to-end *graphics* deep-research is running separately. Confidence
flags inline; verify version-specific items against the actual cloned trees.

## A. Valhall shader compiler (host, offline)

- **Tool:** `bifrost_compiler` (the Bifrost backend handles Valhall too).
- **Build:** Mesa meson `-Dtools=panfrost` → `ninja bifrost_compiler`. Minimal,
  **LLVM NOT required** for panfrost. Deps: meson/ninja/python3-mako/flex/bison/
  pkg-config/libdrm/expat/zlib + Mesa's libglsl (glslang). Build in a Linux
  container (docker/podman) on the Mac.
  ```
  meson setup build -Dgallium-drivers=panfrost -Dvulkan-drivers= -Dllvm=disabled \
    -Dtools=panfrost -Degl=disabled -Dgles2=disabled -Dglx=disabled -Dgbm=disabled
  ninja -C build bifrost_compiler
  ```
- **Invoke:** `bifrost_compiler -g G610 compile square.comp` → writes `square_0.bin`.
  Disasm: `bifrost_compiler -g G610 disasm square_0.bin`. Input is **GLSL directly**
  (`.comp`), no external SPIR-V step (cmdline.c uses `glsl_to_nir`).
- **Output binary:** a **raw, flat instruction stream** — NO header/container.
  Valhall instructions are **8 bytes each (64-bit LE)**. Must be **64-byte aligned**
  in GPU memory; entry point = offset 0.
- **Shader metadata:** `struct pan_shader_info` (`src/panfrost/util/pan_ir.h`) —
  `work_reg_count`, `tls_size`, `wls_size`, `preload` (u64 bitmask),
  `push.count` (FAU word count), `cs.allow_merging_workgroups`. These fill the
  descriptors below. The standalone tool's `compile` path computes these (also
  available via disasm/stats). **NOTE:** the `bifrost_compiler` cmdline writes only
  the binary; to capture `pan_shader_info` we likely need a tiny patch to dump it
  (or parse disasm stats). CONFIRM when building.
- Dir may be `src/panfrost/bifrost/` (≤24.x) or `src/panfrost/compiler/` (25+/KRAID).

## B. Descriptors a compute dispatch needs (Mesa v10.xml)

- **Shader Program (SPD)** — 32 B, align 32: word0 Type=8(Shader)/Stage=1(Compute)
  + `Register allocation`[31:30] (0=64 regs/thread, 2=32; from work_reg_count) +
  NaN/Inf/FTZ flags; word1 `Preload`[15:0]; words2-3 `Binary`[55:0]=shader code GPU VA.
- **Local Storage (TSD)** — 32 B, align 64: TLS size, `WLS Instances`=0x80000000
  (= no workgroup mem) for a trivial kernel, TLS base ptr.
- **Resource table (SRT)** — array of 32-B `Resource` {addr[55:0], contains-desc bit,
  size[63:0]} pointing at SSBOs/UBOs/textures.
- **FAU** — packed pointer: `push_uniforms_gpu_va | (fau_count << 56)`.
- **Workgroup size** — packed: X[9:0],Y[19:10],Z[29:20] each (value-1), merge bit[31].

## C. CSF compute submission (panthor model)

- **Objects:** one CSG (queue group) + one CS queue + ring buffer (GPU+CPU VA) +
  two iface pages: `ringbuf_input_iface{u64 insert@0, u64 extract@8}` (host writes
  insert), `ringbuf_output_iface{u64 extract@0, u32 active@8}` (FW writes extract).
- **Doorbell:** MMIO `CSF_DOORBELL(id) = 0x80000 + id*0x10000`, write `1`.
  `doorbell_id = csg_slot_id + 1` (0 reserved for MCU). Submit = write CS words →
  cache-clean → set `input.insert` → clean → ring doorbell.
- **CS opcodes (v10.xml, 8-byte instrs, opcode in bits[63:56]):** NOP=0x00,
  MOVE48=0x01 (imm[47:0],dst[55:48]), MOVE32=0x02 (imm[31:0],dst[55:48]), WAIT=0x03
  (mask[31:16]), RUN_COMPUTE=0x04 (task_incr[13:0],task_axis[15:14],srt_sel[41:40],
  spd_sel[43:42],tsd_sel[45:44],fau_sel[47:46]), CALL=0x20, REQ_RESOURCE=0x22
  (compute=bit0), FLUSH_CACHE2=0x24, SYNC_ADD32=0x25, SYNC_ADD64=0x33, LOAD_MULTIPLE=0x14,
  ERROR_BARRIER=0x2F.
- **COMPUTE SR staging registers (the dispatch params):** r0:r1=SRT, r8:r9=FAU,
  r16:r17=SPD, r24:r25=TSD, r32=GLOBAL_ATTRIBUTE_OFFSET, r33=WG_SIZE,
  r34-36=JOB_OFFSET_X/Y/Z(=0), r37/38/39=JOB_SIZE_X/Y/Z (workgroup counts, direct).
- **Minimal CS:** FLUSH_CACHE2(clean+inv, signal) → WAIT → MOVE48/32 the staging
  regs r0..r39 → RUN_COMPUTE → WAIT(all) → SYNC_ADD64(scope=CSG, addr=syncobj, +1).
- **Completion:** poll the syncobj u64 (DC IVAC before read) `>= seqno`; OR poll
  `output.extract == input.insert`. Optional JOB_INT_CSG_IF interrupt.
- **Memory/coherency (RK3588 non-coherent walker):** map CS ring, iface pages,
  SPD/TSD/SRT/FAU, shader code, in/out buffers into AS0 (separate VA window from FW
  sections @0x0400_0000; reuse `GpuVaAllocator` ~0x0100_0000). CPU writes → DC CIVAC
  + DSB SY before doorbell; GPU output → DC IVAC + DSB SY before readback.

## D. Confirmed bugs in the existing scaffolding (FIX in M0)

1. **`csf::wait_idle()` reads `extract` at offset +4** → wrong. `ringbuf_output_iface.extract`
   is a **u64 at offset 0**. Fix: `(iface.cpu_va as *const u64).read_volatile()`.
2. **`csf::submit()`** insert write: `ringbuf_input_iface.insert` is a **u64 at offset 0**
   (current +0 is right, but ensure a u64 write).
3. **`desc.rs` opcodes partly wrong:** OP_LOAD/OP_STORE at 0x02/0x03 are actually
   MOVE32(0x02)/WAIT(0x03); real LOAD is LOAD_MULTIPLE=0x14. CsBuilder opcodes must be
   re-derived from v10.xml (table in §C).
4. **`compute.rs` writes staging reg r0x40 (=r64)** → outside the COMPUTE SR range.
   Compute SR is r0–r39 (see §C): output/SRT in r0:r1, SPD r16:r17, TSD r24:r25,
   WG_SIZE r33, JOB_SIZE r37-39.

## E. Effort note
Compute-only M0 = produce the blob (build bifrost_compiler, compile square.comp,
capture binary+metadata) + correct the 4 wiring bugs + the descriptor packing per
v10.xml + on-silicon iteration. The graphics path (IDVS/tiler/FBD/RUN_FRAGMENT) is
a much larger separate effort — see the end-to-end graphics deep-research.

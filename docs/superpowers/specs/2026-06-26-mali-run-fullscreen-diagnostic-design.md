# Mali-G610 RUN_FULLSCREEN Diagnostic — Design

**Date:** 2026-06-26
**Status:** Approved for planning after clear-only `RUN_FRAGMENT` was hardware-disproved
**Target:** RK3588 Mali-G610 CSF on Orange Pi 5B, writing to the live VOP2 framebuffer at physical `0xE0000000`

## Goal

Build the next minimal GPU-rendering diagnostic after the clear-only `RUN_FRAGMENT` path. The diagnostic should issue `RUN_FULLSCREEN` with a valid draw-control descriptor path instead of relying on framebuffer clear metadata alone.

Success is not “the CSF ring drained.” Success requires sampled pixels in the live VOP2 framebuffer to change from sentinel values to the requested color.

## Background

Current hardware evidence:

- The CSF group and stream start successfully.
- The command ring drains to `QIF_OUT_EXTRACT=0x80`.
- The sync object is signalled.
- `ASx_FAULTSTATUS`, `DIAG_CS_FAULT`, and `DIAG_CS_FATAL` remain zero.
- The RT page-table walk resolves to physical `0xE0000000`.
- The RT pixels remain the sentinel `0x0000FFFF`.
- Adding `FINISH_FRAGMENT` opcode `0x0B` faults immediately at `QIF_OUT_EXTRACT=0x28` with `CS_FATAL=0x0B49`.

Therefore, the queue, address-space, descriptor-buffer placement, and display scanout are functioning. The failed part is the no-shader/no-draw clear architecture: it launches and completes as a command stream, but has no real fragment workload that writes color.

## Chosen approach

Implement a `RUN_FULLSCREEN` diagnostic first, before a full IDVS/tiler path.

This is the smallest next architecture that matches the official v10 command model:

- `RUN_FULLSCREEN` opcode is `0x08`.
- It carries `Flags override` bits `[31:0]`.
- It carries `Progress increment` bit `32`.
- It carries a `DCD` register selector in bits `[47:40]`.
- The selected register points to a 64-byte-aligned `Draw` descriptor.
- The `Draw` descriptor contains render-target mask/blend state and a `Shader Environment`.
- The `Shader Environment` points to a `Shader Program`.
- The `Shader Program` points to a real Valhall fragment shader binary.

The existing clear-only path remains in the tree as a transport/display diagnostic. It must not be treated as a render-success path unless pixels change.

## Scope

In scope:

- Pure packers for the minimum descriptors required by `RUN_FULLSCREEN`.
- CS instruction encoder support for `RUN_FULLSCREEN`.
- Host tests for descriptor fields and command-stream layout.
- A hardware-gated diagnostic stream that can submit `RUN_FULLSCREEN` against the existing live-scanout RT.
- Logging that distinguishes:
  - descriptor/CS fault;
  - clean drain with unchanged pixels;
  - verified pixel writeback.

Out of scope for this slice:

- Full GLES pipeline integration.
- General draw submission.
- IDVS/tiler heap and tile-list generation.
- Arbitrary inherited framebuffer physical addresses.
- Double buffering or vblank synchronization.

## Components

### CS builder

Add `CsBuilder::run_fullscreen(flags_override: u32, progress_increment: bool, dcd_reg: u8)`.

Encoding:

- opcode `0x08` at bits `[63:56]`;
- DCD register selector at bits `[47:40]`;
- progress bit at bit `32`;
- flags override at bits `[31:0]`.

The first diagnostic should use `flags_override = 0`, `progress_increment = true`, and a dedicated DCD register.

### Fullscreen descriptor packers

Add focused packers for:

- `Draw` descriptor minimum fields:
  - clean fragment write bit;
  - sample mask;
  - render-target mask;
  - blend count/pointer;
  - embedded fragment `Shader Environment`.
- `Shader Environment`:
  - resources pointer;
  - shader program pointer;
  - thread storage pointer;
  - FAU pointer.
- `Shader Program`:
  - descriptor type `8`;
  - stage `2` for fragment;
  - binary pointer.

Packers must be host-testable and should use explicit word offsets derived from official Mesa v10 genxml.

### Shader blob handling

The diagnostic requires a real Valhall fragment shader binary.

If no fragment shader blob is available at build time, the diagnostic must fail clearly before submission with a message such as:

```text
mali: fullscreen diagnostic SKIP — fragment shader blob not staged
```

The code should not submit a draw descriptor that points to zero shader code. A clean CSF drain with no shader would create another ambiguous false positive.

### Hardware diagnostic stream

Build a new stream alongside the current clear-only diagnostic:

1. Move framebuffer pointer into the established FBD register.
2. Move DCD/draw descriptor pointer into the selected DCD register.
3. Request/enable the fragment endpoint.
4. Emit `RUN_FULLSCREEN`.
5. Emit the existing sync tail.
6. Verify sampled pixels after completion.

The stream should reuse the existing fixed-scanout mapping, FBD/RT descriptor packing, page-table diagnostics, sentinel writes, cache maintenance, and sync-object polling.

### CLI behavior

Do not silently replace the existing `gpu clear` behavior until the fullscreen path is verified on hardware.

Acceptable first exposure:

- a feature-gated internal path used by `gpu clear` only when explicitly selected at compile time; or
- a new diagnostic command such as `gpu fullscreen-clear 0xff0000`.

The implementation plan should choose the lowest-risk option based on the existing CLI shape.

## Error handling

- Reject zero dimensions, invalid stride, unaligned descriptor buffers, or missing shader blob before submission.
- Preserve current CS/MMU/fatal dumps on timeout or fault.
- Continue to report failure when sync signals but samples remain at sentinel values.
- Never CPU-fill the framebuffer as fallback.

## Testing

Host tests must cover:

- `RUN_FULLSCREEN` opcode and field encoding.
- Draw descriptor alignment/field packing.
- Shader environment pointer packing.
- Fragment shader program descriptor packing.
- Fullscreen command-stream sequence and sync-tail placement.
- Missing shader blob classification, if implemented as a pure helper.

Hardware validation:

1. Build for `board-orangepi-5b,single_core,mali-csf`.
2. Boot Orange Pi 5B with VOP2 scanning physical `0xE0000000`.
3. Run the fullscreen diagnostic.
4. Confirm the ring includes opcode `0x08`.
5. Confirm no CS/MMU/fatal fault.
6. Confirm sampled pixels changed from sentinel to the requested packed color.

## Hardware results

Captured on Orange Pi 5B / RK3588 Mali-G610 after landing the code changes.

### `gpu clear 0xff0000` — clear-only `RUN_FRAGMENT` control

The transport path is healthy: group/stream start, ring drain, sync signal, and page-table walk all succeed.

Key log signatures:

```text
mali: vop2_fb_pa   =0x00000000E0000000
mali: group AS programmed (slot 1)
mali: FBD dump (first 256 bytes of fbd_rt_bo):
  fbd+0x20: ... 7f 07 6f 08 00 00 00 00 7f 07 6f 08 00 08 00 01
  fbd+0x50: 00 00 00 04 99 02 00 80 00 00 00 00 00 00 00 00
  fbd+0x70: 00 00 00 10 00 00 00 00 00 1e 00 00 00 20 fd 00
  fbd+0x80: 00 00 ff 00 00 00 00 00 ...
mali: AS1_TRANSTAB_LO=0x092f3000 l0_phys=0x092f3000
  ptw rt_bo    : ... => PA=0xe0000000
mali: CSG+CS kicked (combined ring), polling acks...
  ring_qword      =0x0128000010FD2001   ; MOV48 r40, fbd_gpu_va
  ring_qword      =0x022A000000000000   ; MOV32 r42, bbox_min
  ring_qword      =0x022B0000086F077F   ; MOV32 r43, bbox_max
  ring_qword      =0x2200000000000002   ; ENDPT fragment
  ring_qword      =0x0700000100000000   ; RUN_FRAGMENT
  ...
mali: syncobj SIGNALLED — clear complete
mali: RT pixel[0]  =0x000000000000FFFF
mali: RT pixel[mid]=0x000000000000FFFF
mali: RT pixel[last]=0x000000000000FFFF
mali: GPU render FAILED pixel verification — CSF drained/sync signalled but RT unchanged
mali: clear-only RUN_FRAGMENT path produced no color writeback on RK3588/G610
gpu clear 0xff0000: FAILED
```

Interpretation:

- `AS0_FAULTSTATUS`, `AS1_FAULTSTATUS`, `DIAG_CS_FAULT`, and `DIAG_CS_FATAL` all remained `0x00000000`.
- `QIF_OUT_EXTRACT=0x00000080` and `QIF_OUT_ACTIVE=0x00000001` confirm the ring drained.
- Sampled pixels stayed at `0x0000FFFF`, which is the sentinel (`color ^ 0x00FF_FFFF` for `0xFF0000`).
- This confirms the earlier hypothesis: a no-shader clear-only fragment pass is not a real color-write workload on Valhall CSF.

### `gpu fullscreen-clear 0xff0000` — shader-blob gating

The shader blob is not yet staged, so the diagnostic correctly refuses to submit:

```text
mali: fullscreen diagnostic SKIP — fragment shader blob not staged
mali: fullscreen GPU render FAILED: FirmwareAbsent/fullscreen shader missing
gpu fullscreen-clear 0xff0000: FAILED
```

This is the expected first-run outcome. The next step is to stage a real Valhall fragment shader binary named `fullscreen_solid` and re-run.

### Staged `fullscreen_solid` fragment blob

A minimal Valhall fragment shader was assembled offline from Mesa's `src/panfrost/bifrost/valhall/asm.py` (Saikatsaha1996/mesa-Panfrost-G610 fork) and placed at:

- `assets/mali/shaders/fullscreen_solid.vasm` (source)
- `assets/mali/shaders/fullscreen_solid.valhallblob` (binary, embedded by `build.rs`)

Source:

```text
MOV.i32 r0, 0x3F800000
MOV.i32 r1, 0x00000000
MOV.i32 r2, 0x00000000
MOV.i32 r3, 0x3F800000
ATEST.discard @r60, r60, 0x3F800000, atest_datum.w0
BLEND.slot0.v4.f32.end @r0:r1:r2:r3, blend_descriptor_0.w0, r60, target:0x0
```

It outputs opaque red (`1.0, 0.0, 0.0, 1.0`) to render target 0. The binary is 48 bytes. `cargo check` for `board-orangepi-5b,single_core,mali-csf` succeeds and `mali_blobs.rs` now includes the blob.

### First on-silicon `gpu fullscreen-clear 0xff0000` — `CsTimeout`

After staging the shader blob, the fullscreen path submitted and the CS ring showed the expected `RUN_FULLSCREEN` opcode (`0x08002C0100000000`). However, the GPU stalled with these signatures:

```text
  ring_qword      =0x0128000010FD9001   ; MOV48 r40, fbd_gpu_va
  ring_qword      =0x012C000010FD8000   ; MOV48 r44, draw_gpu_va
  ring_qword      =0x2200000000000002   ; ENDPT fragment
  ring_qword      =0x08002C0100000000   ; RUN_FULLSCREEN
  ...
  DIAG_EXT        =0x0000000000000010   ; consumed only 16 bytes (2 qwords)
  QIF_OUT_EXTRACT =0x0000000000000010
  QIF_OUT_ACTIVE  =0x0000000000000001
  ...
mali: ERR syncobj timeout (CsTimeout)
  JOB_INT_RAWSTAT =0x0000000000000001
  AS0_FAULTSTATUS =0x0000000000000000
  AS1_FAULTSTATUS =0x0000000000000000
  GPU_FAULT_STATUS=0x0000000000000000
  DIAG_CS_FAULT   =0x0000000000000000
  DIAG_CS_FATAL   =0x0000000000000000
```

Root causes identified and fixed:

1. **Draw descriptor size/layout bug.** The code used `DRAW_DESC_SIZE = 96` with the Shader Environment at byte 32. Mesa v10 genxml defines `Draw No CS` (the memory layout) as 128 bytes with the Shader Environment at byte 64. The 96-byte buffer truncated the shader environment and corrupted the blend pointer, so the GPU read invalid descriptor state and stalled. Fixed `DRAW_DESC_SIZE` to 128 and corrected `pack_draw` offsets.
2. **Blend descriptor was all zeros.** The BLEND instruction references `blend_descriptor_0`; a zero blend descriptor puts the GPU in `Mode=0` (Shader blend) with a zero PC, causing a hang. Added `BlendDesc` + `pack_blend` that configures fixed-function replace mode (`Mode=2`, replace equation, R8G8B8A8/F32 conversion).

### Second on-silicon `gpu fullscreen-clear 0xff0000` — ENDPT stall at `QIF_OUT_EXTRACT=0x10`

After staging the shader blob and the draw-descriptor fix (commit 2aac870), the CS submitted and two instructions executed (`QIF_OUT_EXTRACT=0x10` = 2 qwords), then the GPU stalled at the ENDPT instruction indefinitely — `CsTimeout`, no CS/MMU/fatal faults.

Two speculative fixes were attempted and committed as `b38abe8` (preserve CSG-ACK upper
bits in the START request; change ENDPT to `modes=0x06` for `RUN_FULLSCREEN`). **Both were
reverted (`c912b44`)** after a deep review against authoritative sources disproved them. See
the corrected root-cause analysis below.

### Verified root cause — `RUN_FULLSCREEN` opcode `0x08` does not exist in the CSF ISA

A review against two independent authoritative CSF references settled this:

- **Mesa `decode.c`** (`.state/mesa`, 23.0.0-devel) `pandecode_cs_command` opcode switch
  decodes exactly: `0=nop 1=mov.x 2=mov.w 3=wait 4=compute 6=idvs 7=fragment 9=flush_tiler
  16/17=add 20/21=ldr/str 22=branch 23=slot 32/33=call/tailcall 34=resources 37/38/51/52=
  evadd/evstr 39/53=evwait 40=str 48=heapctx 49=heapinc`. **There is no `case 8`.**
- **icecream95 `interpret.py`** (Saikatsaha1996/mesa-Panfrost-G610, the G610 fork already
  used for the shader assembler) lists the same set and explicitly: *"No opcode 0x08 appears
  in the code."* Draw opcodes are `0x06 = IDVS` and `0x07 = FRAGMENT`.

The draw model in the real ISA is **`IDVS` (0x06)** for vertex + tiler, followed by
**`FRAGMENT` (0x07)** for the fragment/tiling pass. There is no single fused
"fullscreen" draw opcode. The kernel's `OP_RUN_FULLSCREEN = 0x08` and `run_fullscreen()`
emit an instruction that is not part of the ISA; the firmware's CS parser blocks on it
(stall without fault, unlike the invalid `FINISH_FRAGMENT 0x0B` which faulted with
`CS_FATAL=0x0B49`). The previous `b38abe8` fixes tuned the bytes *around* this phantom
instruction and could never make it execute.

Both references also agree on **REQ_RESOURCE (opcode `0x22`) bits: `compute=bit0,
fragment=bit1, tiler=bit2, idvs=bit3`** ("idvs implies tiler"). The reverted change's
claim that `bit2 = vertex1` was wrong (`bit2 = tiler`); several in-tree comments repeated
the same "vertex1" error and were corrected.

### Why the original premise was also wrong

The pivot to `RUN_FULLSCREEN` assumed a clear "needs a real fragment shader workload."
That is not how a CSF clear works: `RUN_FRAGMENT` (0x07) runs the per-tile load/clear/store
governed by the **FRAMEBUFFER + render-target descriptor**, with no draws and no shader.
The `gpu clear` path already issues a valid `RUN_FRAGMENT`, drains, and signals — it just
does not change pixels. That points the remaining bug at the **FBD / render-target
clear-color + store configuration**, not at the choice of run instruction.

### Recommended next step (not yet implemented — needs a design decision)

Do **not** flash a `RUN_FULLSCREEN` build. Two viable directions, in increasing effort:

1. **Fix the existing `RUN_FRAGMENT` + FBD clear path** (lowest risk). Audit the v10
   FRAMEBUFFER and RGB render-target descriptor against `v10.xml` — specifically the
   render-target clear-color encoding, the AFBC/linear memory layout, and the
   load/store ("write enable") flags — so the existing valid `RUN_FRAGMENT` actually
   writes the cleared color to `0xE0000000`.
2. **Implement a real draw** (`IDVS` 0x06 + `FRAGMENT` 0x07) with a tiler heap, a
   fullscreen-triangle vertex shader, and the existing fragment shader. Larger surface
   (tiler context, heap chunks, vertex pipeline) and a bigger correctness risk.

The `pack_draw` / `pack_shader_env` / `pack_blend` descriptor packers (commit `2aac870`)
remain in tree and are correct per `v10.xml`; they are unused until a real draw path
(direction 2) exists.

## References

- Mesa v10 genxml: `.state/mesa/src/panfrost/lib/genxml/v10.xml`
- Mesa CS decoder (authoritative opcode list): `.state/mesa/src/panfrost/lib/genxml/decode.c`
- icecream95 CSF ISA: `Saikatsaha1996/mesa-Panfrost-G610` → `src/panfrost/csf_test/interpret.py`
- Existing local diagnostic: `src/drivers/mali/graphics.rs`
- Existing local CSF submission path: `src/drivers/mali/csf.rs`

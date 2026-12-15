# Mali-G610 FW-managed tiler heap + TILER_OOM — Design

**Date:** 2026-06-27
**Status:** Draft for approval (follow-on to the RUN_FULLSCREEN tiler-backed clear)
**Target:** RK3588 Mali-G610 CSF, Orange Pi 5B, `gpu fullscreen-clear` → VOP2 framebuffer at PA `0xE0000000`

## Goal

Make the tiler-backed `RUN_FULLSCREEN` clear actually bin its one fullscreen primitive and write color, by providing a **working tiler heap** the FW/tiler accepts — replacing the hand-packed v10 "Tiler Heap" descriptor that the hardware rejected.

Success = sampled pixels at `0xE0000000` change from sentinel to the requested color.

## Background — the hardware result that drove this

The full tiler-backed path (RUN_FULLSCREEN + tiler context + heap + DCD + shader, SDD commits `ef39112..ef6da5a`) was flashed on 2026-06-27. The tiler is now **engaged** (vs the earlier silent no-write with `tiler=0`): the CS executed `MOV TILER_CTX/FLAGS/SCISSOR/DCD → ENDPT(0x06) → RUN_FULLSCREEN → FINISH_TILING`, then faulted:

- `DIAG_CS_FAULT = 0x58` = `DRM_PANTHOR_EXCEPTION_DATA_INVALID_FAULT` (panthor_device.h:443)
- `PS_CS_FAULT_INFO = tiler_ctx_va`; `CS_OUT_ACK = 0x80000011` (bit31 = fault)
- No MMU/AS fault — all descriptors readable; tiler-ctx/FBD/RT dumps byte-correct.

**Root cause (grounded):** we hand-packed the 32-byte heap context as a v10 "Tiler Heap" descriptor (`Type=Buffer(9)`, Base/Bottom/Top). But panthor's `panthor_heap_create` (`drivers/gpu/drm/panthor/panthor_heap.c` ~335-337) **`memset`s the heap context to 0** — it is not a packed descriptor. The non-zero `Type`/format is the invalid data the tiler rejects.

## What the reference actually does (grounded facts)

- **panthor** (`panthor_heap.c`): `panthor_heap_create(initial_chunk_count, chunk_size [128K–8M], max_chunks, ...)` allocates `initial_chunk_count` chunks (each a `chunk_size` BO whose first 64 bytes are a header: `u64 next = (next_gpuva & GENMASK(63,12)) | (chunk_size>>12)`, rest MBZ; the last chunk's `next=0`), **zeroes** a 32-byte heap context, and returns `heap_ctx_gpu_va` (the zeroed context) + `first_chunk_gpu_va` separately. No FW command is issued at create time. Chunks grow on demand via a **TILER_OOM** exception.
- **panvk** (`panvk_queue.h`): `struct panvk_tiler_heap { uint32_t chunk_size; panvk_priv_mem desc; panvk_priv_mem oom_fbd; struct { uint32_t handle; uint64_t dev_addr; } context; }` — i.e. the heap is **chunk_size + a `desc` BO + an `oom_fbd` BO + the kernel context (handle + dev_addr)**.
- **panvk** (`panvk_cmd_buffer.h:154-155`): subqueue context `render.tiler_heap` → tiler-ctx **Heap@word6**; `render.geom_buf` → tiler-ctx **Scratch@word8** (we currently set Scratch=0).
- **panvk** (`issue_fragment_jobs` in `panvk_vX_cmd_draw.c`): before the fragment work it calls `setup_tiler_oom_ctx(cmdbuf)` and `cs_set_exception_handler(b, MALI_CS_EXCEPTION_TYPE_TILER_OOM, handler_addr, handler_stride)`, then disables it after. So **TILER_OOM is handled by a CS exception-handler program** that provides chunks and resumes.

## Open questions to resolve first (during implementation, via the gitlab API)

These are grounding tasks, not guesses — each names where to look:

1. **Heap@word6 source — `desc` or the zeroed `context`?** Find where `render.tiler_heap` is assigned (search current mesa csf for `tiler_heap =` / the subqueue-context init that consumes `device->tiler_heap`). If it's `context.dev_addr` (zeroed), our descriptor is wrong-format → zero it. If it's `desc`, our descriptor is right-format-wrong-value → fix the value. (Strong prior: zeroed `context`, because panthor zeroes it and the `desc`/`oom_fbd` are the OOM machinery.)
2. **What is `desc` / `oom_fbd`?** Read how `device->tiler_heap.desc` and `.oom_fbd` are built (likely in `panvk_vX_device.c` tiler-heap init). These feed the OOM handler.
3. **`geom_buf` size/content** for Scratch@word8.
4. **The TILER_OOM CS handler program**: what `setup_tiler_oom_ctx` builds and what the handler CS does to hand the tiler a chunk + resume (the `MALI_CS_EXCEPTION_TYPE_TILER_OOM` value, the handler ABI: input regs = requested size / current chunk, output = new chunk VA).

## Approaches

### A. Minimal one-chunk, no-OOM (try first)

A single fullscreen primitive needs very little tiler memory. If the tiler can be given one pre-allocated chunk such that it never OOMs, we avoid the exception-handler machinery. Concretely: zero the heap context (match panthor) and determine whether wiring the first chunk + a sufficiently-large single chunk lets the tiler bin one primitive without raising OOM. **Risk:** the FW may always OOM on the first chunk request regardless (the zeroed context has no chunk), making the handler unavoidable. Resolve via open-question 1/4 before committing.

### B. Full TILER_OOM exception handler (production path)

Port `setup_tiler_oom_ctx` + the OOM handler CS program: register a `MALI_CS_EXCEPTION_TYPE_TILER_OOM` handler that, when the tiler runs out of chunks, supplies the next chunk VA (from a pre-allocated pool) and resumes. This is the correct, general mechanism and matches panvk exactly. Larger surface (a second CS program, the OOM handler ABI, an `oom_fbd`).

**Recommendation:** investigate the open questions, then prefer **A** if a one-chunk path is viable; fall back to **B**. The investigation is cheap (gitlab API reads) and decides it.

## Scope

In scope: zeroing/correcting the heap context; wiring `geom_buf`→Scratch; the chunk-provision mechanism (A or B); keeping the existing tiler context / DCD / shader / FBD path. Out of scope: multi-chunk growth beyond what one fullscreen primitive needs; real geometry; performance.

## Components (anticipated, pending open-question answers)

- `src/drivers/mali/tiler.rs`: `pack_heap_context` → zero (or correct) per finding #1; add `geom_buf` handling; chunk pool helpers.
- `src/drivers/mali/csf.rs`: `SET_EXCEPTION_HANDLER` CS opcode + the `MALI_CS_EXCEPTION_TYPE_TILER_OOM` constant (if B).
- `src/drivers/mali/graphics.rs`: wire Scratch=geom_buf; the OOM handler CS program (if B); allocate `oom_fbd` + chunk pool BOs and map into AS1.

## Error handling / diagnostics

Keep the existing FBD/tiler-ctx/DCD hexdumps + page-table walks. Add: dump the heap context bytes, the OOM-handler registration, and on fault decode `DIAG_CS_FAULT` against the panthor exception table (0x58=DATA_INVALID, 0x59=TILE_RANGE, etc.). Diagnostic-driven: one grounded change per boot.

## Testing

Host: pure packers (zeroed/!context, geom_buf, chunk header, OOM-handler CS encoding) with byte-offset assertions vs the reference. Hardware: flash, run `gpu fullscreen-clear 0xff0000`, expect either pixels-change (done) or a *new* fault that advances the diagnosis (e.g. from DATA_INVALID to a chunk/OOM-related signature).

## References

- panthor heap: `drivers/gpu/drm/panthor/panthor_heap.c`; exceptions: `panthor_device.h`
- panvk csf: `src/panfrost/vulkan/csf/{panvk_vX_cmd_draw.c (issue_fragment_jobs, get_tiler_desc, setup_tiler_oom_ctx), panvk_queue.h (panvk_tiler_heap), panvk_cmd_buffer.h (render.tiler_heap/geom_buf)}`
- CS opcodes / exception handler: `src/panfrost/genxml/{cs_builder.h, v10.xml}`
- Fetch via gitlab API (HTML bot-walled): `API=https://gitlab.freedesktop.org/api/v4/projects/176/repository`; `curl -s "$API/files/<url-encoded-path>/raw?ref=main"`.
- Prior memory: `mali_run_fullscreen_opcode_phantom_2026_06_26.md` (full saga + the 2026-06-27 DATA_INVALID result).

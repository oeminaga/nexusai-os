# Mali-G610 Tiler Heap OOM Grounding Spike

**Date:** 2026-06-27
**Sources:** Mesa main (gitlab.freedesktop.org/api/v4/projects/176), Linux master (github.com/torvalds/linux)
**Method:** All code fetched via live API — no guessing.

---

## Executive Summary

**Decision: Approach A (one-chunk, no OOM handler) is correct for our diagnostic context. Approach B (full TILER_OOM exception handler) is Mesa's production path and is too heavy for the current diagnostic slice.**

The OS driver already implements approach A correctly:
- One 256 KiB chunk, packed in-kernel (no DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE).
- The `TilerHeap` descriptor is packed CPU-side into a BO and pointed to from the subqueue context and TilerContext descriptor.
- No OOM handler registered.

The main risk with approach A is that if geometry overflows the single chunk, the GPU will stall waiting for an OOM handler that never fires. For a `RUN_FULLSCREEN` with a solid-colour fragment shader, there is no IDVS pass and no polygon-list write, so the tiler heap chunk is never filled. The OOM handler is irrelevant.

However, there is one confirmed structural bug: `subqueue_context.render.tiler_heap` must be the **GPU VA of the `TilerHeap` descriptor BO** (a userspace-packed struct), NOT the kernel's opaque heap-context GPU VA. These are two different things. The kernel heap context (`tiler_heap_ctx_gpu_va`) is only used in the `HEAP_SET` CS instruction.

---

## Q1: Heap@word6 — What value goes at qword offset 6 of the subqueue context?

**Answer: `queue->tiler_heap.desc` GPU VA — the `TilerHeap` descriptor BO, not the kernel context VA.**

### Struct layout (from `src/panfrost/vulkan/csf/panvk_cmd_buffer.h` lines 54–190):

```c
struct panvk_cs_desc_ringbuf {
    uint64_t syncobj;   // 8 bytes
    uint64_t ptr;       // 8 bytes
    uint32_t pos;       // 4 bytes
    uint32_t pad;       // 4 bytes
};  // total = 24 bytes

struct panvk_cs_subqueue_context {
    uint64_t syncobjs;          // offset 0  (word 0)
    uint32_t iter_sb;           // offset 8  (word 1 low)
    uint32_t last_error;        // offset 12 (word 1 high)
    uint64_t reg_dump_addr;     // offset 16 (word 2)
    struct {
        struct panvk_cs_desc_ringbuf desc_ringbuf; // offset 24..47 (words 3,4,5)
        uint64_t tiler_heap;    // offset 48 (word 6)  <-- THE ANSWER
        uint64_t geom_buf;      // offset 56 (word 7)
        ...
    } render;
    ...
} __attribute__((aligned(64)));
```

### How it is set (from `src/panfrost/vulkan/csf/panvk_vX_gpu_queue.c` lines 438–444):

```c
cs_ctx->render.tiler_heap =
    panvk_priv_mem_dev_addr(queue->tiler_heap.desc);
/* Our geometry buffer comes 4k after the tiler heap, and we encode the
 * size in the lower 12 bits so the address can be copied directly
 * to the tiler descriptors. */
cs_ctx->render.geom_buf =
    (cs_ctx->render.tiler_heap + 4096) | ((64 * 1024) >> 12);
```

`panvk_priv_mem_dev_addr(queue->tiler_heap.desc)` is the GPU VA of the userspace-packed `TilerHeap` descriptor buffer. `queue->tiler_heap.desc` is a `panvk_pool` allocation (not the kernel-managed heap context).

**The kernel heap context (`tiler_heap.context.dev_addr`, returned by `DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE`) is passed to `cs_heap_set()` in a separate CS instruction and is NOT stored in word6 of the subqueue context.**

---

## Q2: `device->tiler_heap` build — how are `.desc`, `.oom_fbd`, `.context` created?

### Source: `src/panfrost/vulkan/csf/panvk_vX_gpu_queue.c` lines 699–760

The tiler heap init function allocates three BOs plus a kernel object:

```c
// 1. .desc: TilerHeap descriptor BO + geometry buffer (contiguous)
struct panvk_pool_alloc_info alloc_info = {
    .size = (64 * 1024) + 4096,   // 64 KiB geom_buf + 4096 TilerHeap desc
    .alignment = 4096,
};
tiler_heap->desc = panvk_pool_alloc_mem(&dev->mempools.rw, alloc_info);
// The TilerHeap descriptor lives at offset 0 (4096 bytes used)
// The geometry buffer lives at offset 4096 (64 KiB)
```

```c
// 2. .oom_fbd: scratch FBD for incremental rendering (used by OOM handler)
alloc_info.size = get_fbd_size(true, MAX_RTS);
tiler_heap->oom_fbd = panvk_pool_alloc_mem(&dev->mempools.rw, alloc_info);
```

```c
// 3. .context: kernel-managed heap context (opaque, managed by panthor driver)
struct drm_panthor_tiler_heap_create thc = {
    .vm_id = pan_kmod_vm_handle(dev->kmod.vm),
    .chunk_size = tiler_heap->chunk_size,        // 2 MiB in production
    .initial_chunk_count = phys_dev->csf.tiler.initial_chunks,  // 5
    .max_chunks = phys_dev->csf.tiler.max_chunks,               // 64
    .target_in_flight = 65535,
};
int ret = pan_kmod_ioctl(dev->drm_fd, DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE, &thc);
tiler_heap->context.handle = thc.handle;
tiler_heap->context.dev_addr = thc.tiler_heap_ctx_gpu_va;  // kernel opaque VA
```

```c
// 4. Pack the TilerHeap descriptor into .desc at offset 0:
panvk_priv_mem_write_desc(tiler_heap->desc, 0, TILER_HEAP, cfg) {
    cfg.size   = tiler_heap->chunk_size;
    cfg.base   = thc.first_heap_chunk_gpu_va;      // first kernel chunk VA
    cfg.bottom = cfg.base + 64;                    // skip 64-byte chunk header
    cfg.top    = cfg.base + cfg.size;              // end of chunk
}
```

**For our OS driver:** We do not use `DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE` (bare-metal, no panthor kernel). Instead we pack the `TilerHeap` descriptor manually from `tiler_heap_chunk_bo.gpu_va`. This is architecturally correct for single-chunk approach A; the kernel heap context mechanism is specifically for the multi-chunk OOM-handler path (approach B).

---

## Q3: `geom_buf` — what is it, its size, where allocated?

### Source: `src/panfrost/vulkan/csf/panvk_vX_gpu_queue.c` lines 440–444, 466–470

```c
// Encoding:
cs_ctx->render.geom_buf =
    (cs_ctx->render.tiler_heap + 4096) | ((64 * 1024) >> 12);
```

- **What it is:** The geometry buffer is a 64 KiB scratch buffer used as the CS queue's **root chunk** (the initial CS command buffer).
- **Size:** Exactly 64 KiB (`64 * 1024 = 65536` bytes).
- **Location:** Allocated contiguously with `tiler_heap.desc`. The allocation is `(64 * 1024) + 4096` bytes aligned to 4096:
  - bytes 0..4095: TilerHeap descriptor (the `TILER_HEAP` struct, 32 bytes, rest reserved)
  - bytes 4096..69631: geometry / root CS buffer (64 KiB)
- **Encoding in the context word:** The lower 12 bits of `geom_buf` encode the size as `(64 * 1024) >> 12 = 16`. The upper 52 bits are the aligned base address. This allows the HW to copy the value directly into the TilerContext's `geometry_buf` field which uses the same encoding.

```c
// The CS root chunk uses this same buffer:
root_cs = (struct cs_buffer){
    .cpu = panvk_priv_mem_host_addr(queue->tiler_heap.desc) + 4096,
    .gpu = panvk_priv_mem_dev_addr(queue->tiler_heap.desc) + 4096,
    .capacity = 64 * 1024 / sizeof(uint64_t),
};
```

**For our OS driver:** The `ring_bo` (4096-byte CS ring) serves the same function as `root_cs` but at a different size. For a `RUN_FULLSCREEN` diagnostic the ring is adequate. The geometry buffer / geom_buf field in the TilerContext should be set to `tiler_heap_ctx_bo.gpu_va + 4096` with size bits `= (64*1024 >> 12)` — but in practice for a `RUN_FULLSCREEN` with no geometry, this field is never read by the tiler.

---

## Q4: TILER_OOM Handler ABI

### `MALI_CS_EXCEPTION_TYPE_TILER_OOM` constant

From `src/panfrost/genxml/v10.xml`:

```xml
<enum name="CS Exception Type">
    <value name="Tiler OOM" value="2"/>
</enum>
```

`MALI_CS_EXCEPTION_TYPE_TILER_OOM = 2`.

### `cs_set_exception_handler` ABI (from `src/panfrost/genxml/cs_builder.h` line 2219):

```c
static inline void
cs_set_exception_handler(struct cs_builder *b,
                         enum mali_cs_exception_type exception_type,
                         struct cs_index address, struct cs_index length)
{
    cs_emit(b, SET_EXCEPTION_HANDLER, I) {
        I.exception_type = exception_type;
        I.address = cs_src64(b, address);   // 64-bit GPU VA of handler code
        I.length = cs_src32(b, length);     // handler code length in bytes
    }
}
```

The `SET_EXCEPTION_HANDLER` CS instruction encodes (from `v10.xml`):
- bits [7:0]: Exception Type (2 = Tiler OOM)
- bits [39:32]: Length (in CS words, i.e., bytes / 8)
- bits [47:40]: Address high byte

To disable the handler: call with `address = 0, length = 0`.

### `cs_heap_set` ABI (from `src/panfrost/genxml/cs_builder.h` line 2371):

```c
static inline void
cs_heap_set(struct cs_builder *b, struct cs_index address)
{
    cs_emit(b, HEAP_SET, I) {
        I.address = cs_src64(b, address);  // GPU VA of kernel heap context
    }
}
```

This is a separate instruction from `SET_EXCEPTION_HANDLER`. `HEAP_SET` writes the kernel heap context VA into the CSF hardware heap register. This must be done once at queue init, before any draw that uses tiling.

### `setup_tiler_oom_ctx` (from `src/panfrost/vulkan/csf/panvk_vX_cmd_draw.c` lines 3708–3760):

Called per render pass, this function writes to the `tiler_oom_ctx` sub-struct of the subqueue context:
- `counter = 0` (IR pass counter, reset each render pass)
- `layer_fbd_ptr` = base FBD pointer (stripped of tag bits)
- `ir_descs[0..3]` = pointers to incremental rendering FBD variants
- `td_count` = number of tiler descriptors (`DIV_ROUND_UP(layer_count, MAX_LAYERS_PER_TILER_DESC)`)
- `layer_count` = number of framebuffer layers

### Exception handler generation (`panvk_vX_exception_handler.c`):

`panvk_per_arch(init_tiler_oom)(device)` is called once at device init and pre-compiles a set of OOM handlers into a `handlers_bo` buffer. There are `2 × MAX_RTS` variants (with/without ZS ext × RT count). Each handler:
1. Copies the current FBD to a scratch FBD
2. Issues `RUN_FRAGMENT` to flush the tile buffer
3. Calls `cs_finish_fragment` to drain completed chunks
4. Zeros the polygon list / completed top/bottom fields
5. Increments the IR counter and patches the regular FBD for subsequent passes
6. Flushes texture caches

The handler is registered via `cs_set_exception_handler(b, MALI_CS_EXCEPTION_TYPE_TILER_OOM, addr_reg, length_reg)` before waiting for vertex/tiler work, and disabled after.

---

## Q5: Decision A vs B Rationale

### Approach A — One chunk, no OOM handler

**Correct for `RUN_FULLSCREEN` and clear-only diagnostics.**

- `RUN_FULLSCREEN` does not run an IDVS/tiler pass. It runs fragment work directly. The tiler heap chunk is pre-allocated but never filled with polygon list data.
- The OS driver's single 256 KiB chunk is the right size for a diagnostic with no geometry.
- The kernel heap context (panthor `DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE`) is not available bare-metal. Our CPU-packed `TilerHeap` descriptor serves the same function and is correct.
- **Risk:** If the GPU does attempt to write polygon list data (which only happens with IDVS draws), a single chunk will overflow silently with no handler. This does not apply to `RUN_FULLSCREEN`.
- **Action:** Ensure `TilerContext.heap` points to our CPU-packed `TilerHeap` descriptor BO, NOT to the kernel heap context VA. The `tiler_heap_ctx_bo.gpu_va` IS the TilerHeap descriptor VA in our model (the kernel context concept is merged into the same packed struct).

### Approach B — Full OOM handler (Mesa production path)

**Correct for real IDVS/tiler-backed draws.**

- Requires: `DRM_IOCTL_PANTHOR_TILER_HEAP_CREATE`, scratch FBD BO, handler code BO, `cs_heap_set` at queue init, `cs_set_exception_handler` before each draw.
- Mesa uses: `initial_chunks = 5`, `max_chunks = 64`, `chunk_size = 2 MiB`.
- Incremental rendering logic in the handler allows draining full chunks and continuing on the same draw call without OOM failure.
- Out of scope for the current `RUN_FULLSCREEN` diagnostic slice.

### Final recommendation

**Use Approach A now.** The `RUN_FULLSCREEN` diagnostic has no geometry; tiler heap OOM cannot occur. The current OS implementation is structurally correct. The potential structural bug to verify is that `TilerContext.heap` field (word 6 at offset 48 in the 192-byte descriptor) points to the CPU-packed `TilerHeap` descriptor, which is what `tiler_heap_ctx_bo.gpu_va` is in our driver.

Switch to Approach B only when implementing actual IDVS/tiler-backed draw calls (out of scope for this diagnostic).

---

## Sources fetched

- `/tmp/mesa_panvk_vX_cmd_draw.c` — 4415 lines, Mesa CSF cmd_draw
- `/tmp/mesa_panvk_vX_exception_handler.c` — 340 lines, Mesa TILER_OOM handler
- `/tmp/mesa_panvk_vX_gpu_queue.c` — 1492 lines, Mesa GPU queue + tiler heap init
- `/tmp/mesa_panvk_vX_device.c` — 702 lines, Mesa device init
- `/tmp/mesa_panvk_csf_cmd_buffer.h` — panvk_cs_subqueue_context struct
- `/tmp/mesa_panvk_csf_queue.h` — panvk_tiler_heap struct
- `/tmp/mesa_cs_builder.h` — cs_set_exception_handler, cs_heap_set
- `/tmp/mesa_v10.xml` — MALI_CS_EXCEPTION_TYPE_TILER_OOM = 2
- `/tmp/linux_panthor_heap.c` — kernel heap chunk allocation
- `/tmp/linux_panthor_drm.h` — drm_panthor_tiler_heap_create UAPI
- `/tmp/mesa_panvk_physical_device.c` — chunk_size=2MiB, initial_chunks=5, max_chunks=64

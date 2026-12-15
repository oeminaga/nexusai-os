# Video Streaming & Live Frame Processing — Roadmap (decomposition)

**Date:** 2026-06-15
**Status:** Agreed decomposition. Each sub-project below gets its own spec → plan → impl.
**Driver:** heavy video streaming + live frame processing is a primary OS workload
(endoscopic AI / ambient AI: show live video + run on-device inference per frame).

Scope chosen by the user is broad — **all sources** (network/file, camera, HDMI-in,
raw-in-RAM) and **all sinks** (display, NPU inference, encode-out). That is a full
bare-metal media framework, so it is decomposed rather than specced as one unit.

## Architecture: one common spine, pluggable ends

```
 FRONT-ENDS (sources)        COMMON SPINE                 BACK-ENDS (sinks)
 ├ RKVDEC  (net/file) ─┐                                  ┌─▶ VOP2  (display)
 ├ RKISP   (camera)   ─┤   DMA frame-buffer pool          ├─▶ NPU   (inference)
 ├ HDMI-RX (capture)  ─┼─▶ + RGA (CSC/scale/rotate)  ─────┼─▶ RKVENC(encode out)
 └ raw-in-RAM         ─┘   + cache-coherent handoff       └─▶ overlay/compose
                          + IRQ-driven frame sync
```

**Core principles**
1. **Zero-copy**: frames live in DMA-able physical buffers; engines pass buffers by
   physical address; the CPU never touches pixels at frame rate. Only orchestration.
2. **Hardware per per-pixel stage**: decode=RKVDEC/RKISP/HDMI-RX, CSC/scale/rotate=RGA,
   inference=RKNPU2, scanout/compose=VOP2 overlay planes, encode=RKVENC.
3. **IRQ-driven sync** (not busy-poll) — required at 30–60 fps.
4. **VOP2 scans YUV/NV12 directly** — *displaying* a frame often needs no RGA; RGA's
   main video job is producing the **NPU input** (resized RGB) + preprocessing/overlay.

The middle is identical regardless of source/sink: build the spine once, prove it
with the cheapest end-to-end slice, then add ends incrementally.

## Build order (sequencing approved 2026-06-15)

| Phase | Deliverable | Spec |
|------|-------------|------|
| **P0** | **RGA bring-up via the solid-fill walking-skeleton** — PD_VDPU power, clocks, reset, command submission, coherency, dispatcher, CPU fallback. The first (simplest) RGA op; de-risks the bus-hang before any video complexity. | `2026-06-15-rga2-fill-accelerator-design.md` |
| **P1** | **Frame-pipeline spine** — DMA frame-buffer pool + RGA **CSC/scale/blit** (NV12→RGB, resize) + cache-coherent handoff, proven by the simplest vertical slice: **raw-frame-in-RAM → RGA → {VOP2 display + NPU inference}**. "Live AI on video" minus the real source. Mostly adds CSC/scale command variants to the P0 RGA driver. | (future) |
| **P2** | **IRQ-driven frame sync** — wire the RK3588 system timer + interrupts (the previously-deferred item; mandatory at frame rate). | (future) |
| **P3** | **Real source #1** (highest value first) — e.g. RKVDEC (network/file decode) or HDMI-RX (scope capture). | (future) |
| **P4+** | Remaining sources (RKISP MIPI camera), then **RKVENC** encode-out, then overlay/compose. | (future) |

## Why P0 (fills) is not a detour

P0's bring-up — powering `PD_VDPU`, ungating RGA clocks, reset, command submission,
cache-coherent DMA handoff, the engine/dispatcher abstraction, CPU fallback — is
reused ~wholesale by P1's CSC/scale path. P1 is largely "add blit + CSC + scale
command variants" to the same `src/drivers/rga_rk3588.rs`. RGA2 already does
CSC+scale+rotate with no IOMMU, so the first video pipeline does **not** need RGA3
(RGA3 = later throughput upgrade; OpenGL/Mali = separate 3D axis — see the fill spec's
graphics-accel roadmap).

## Cross-cutting concerns to carry into each phase

- **Cache coherency** at every buffer boundary (engines bypass CPU cache; same issue
  handled for RGA fills via `flush_data_cache_range`).
- **Buffer lifetime / ownership** handoff between stages (a pool + ring, no aliasing).
- **PHI**: video frames are PHI (endoscopic/ambient). All processing on-device; the
  HIPAA gate applies only to off-device flows (local inference is compliant by
  construction). Audit at capture/export boundaries.
- **<4 GiB phys** for RGA2 dst (RGA2 internal-MMU limit); RGA3/NPU are 40-bit.

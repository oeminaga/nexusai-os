# OpenCV Graphics Assessment for NexusAI OS Kernel

## Current Fit
- Direct in-kernel OpenCV integration is **not feasible** in current NexusAI OS shape (`no_std`, bare-metal, no userspace, no dynamic loader/libc, no display stack).
- OpenCV assumes a hosted runtime (libc, heap-heavy allocators, filesystem APIs, threading, SIMD/runtime dispatch, often OS services).
- Current drivers include UART, timer, GIC, and NPU scaffolding; there is no framebuffer/GPU/display/camera driver path yet.

## Recommended Architecture
1. Keep the kernel minimal and deterministic.
2. Add graphics primitives in kernel only for:
   - framebuffer allocation/mapping,
   - basic blit/composition,
   - DMA/camera ingest handoff.
3. Run OpenCV in a companion userspace/runtime partition (Linux sidecar or secure co-processor OS).
4. Exchange frames/tensors through shared memory + mailbox/RPC.
5. Keep ONNX inference split as currently designed (CPU fallback + NPU acceleration), with OpenCV doing pre/post processing outside kernel.

## Why Not OpenCV in Kernel
- Large binary footprint and unstable latency for kernel timing paths.
- Exception/error handling model mismatch with kernel reliability goals.
- Broad dependency surface (codecs, image IO, backends) increases attack surface.
- Harder verification and recovery if vision pipeline faults.

## MVP Path for Graphical Content
- Phase A: Add framebuffer driver (e.g., simple linear framebuffer + flush API).
- Phase B: Add kernel display command (`display blit`, `display test-pattern`).
- Phase C: Add userspace bridge protocol for frame upload/download.
- Phase D: Run OpenCV pipeline externally and stream rendered overlays to kernel framebuffer.

## Optional Future
- If strict in-kernel CV is required, implement a tiny fixed-function image library (resize, colorspace convert, threshold, box draw) instead of full OpenCV.
- Keep full OpenCV as an offline toolchain or sidecar runtime only.

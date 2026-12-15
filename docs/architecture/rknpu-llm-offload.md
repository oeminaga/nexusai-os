# RKNPU2 LLM matvec offload — architecture and activation gate

> Status note (2026-12-13). This page was written in May 2026 and its
> "deferred" and "current code state" sections are of that date. Since then:
> INT8 regcmd blobs are committed under `assets/rknpu_matvec/` and baked into
> the image, so the lookup below no longer returns `None`; INT8 chunks are
> dispatched across the three NPU cores (`dispatch_int8_chunks_multicore` in
> `src/drivers/npu.rs`); IOMMU isolation is implemented (item B); M>1 INT8
> regcmds are synthesised at run time (`src/drivers/rknpu/int8_ork.rs`). The
> vendored generator `tools/rknpu_int8_gen/` was removed from the repository
> on 2026-10-31 (commit 7b04b303), so the `make gen-rknpu-int8-*` targets
> that call it no longer work; the committed blobs are unchanged. The current
> description is in `AGENTS.md` and `docs/npu/`.

## Goal

Run LLM Q4 matvecs on the Rockchip RK3588/RK3588S NPU (RKNPU2, 6 TOPS INT8) from bare-metal NexusAI — no Linux underlay — so the primary CPU stays free for medical-device workloads (camera, FHIR, MLLP, GUI, agent runtime).

## The three-layer reality

The Rockchip stack splits cleanly into three layers. Only one is closed.

| Layer | Sourced from | License | Status in NexusAI |
|---|---|---|---|
| **`librknnrt.so` / `librkllmrt.so`** — userspace runtime that parses `.rknn`/`.rkllm` files, encodes NPU instruction streams, manages KV cache | Rockchip binary (~7.4 MB) | **CLOSED** | Not portable. Replacing it for bare-metal requires either RE'ing the instruction encoder (months) or pre-compiling all needed instruction streams on host (the path we picked) |
| **`drivers/rknpu/*`** — Linux kernel driver: MMIO, IRQ, IOMMU, DMA-coherent buffers, DRM-based `ioctl` interface | `rockchip-linux/kernel` develop-6.6 | **GPL-2.0** | Source available; the register-programming sequence and ioctl protocol are public. Port target. |
| **RKNPU2 silicon** — accepts pre-compiled instruction streams via DMA, executes them | Rockchip hardware | hardware | The thing we want to drive |

The closed `.so` is not a fundamental blocker. It only matters because it contains the **instruction encoder**. Once you have a pre-compiled instruction stream (`regcmd`) for a given matrix-multiply geometry, the runtime needed to submit it is small and the kernel driver is GPL.

## Protocol (canonical)

Source: `rockchip-linux/kernel/develop-6.6/drivers/rknpu/`.

### MMIO register set (RKNPU2 core 0, base TBD per board DT)

| Offset | Name | Purpose |
|---|---|---|
| `0x008` | `PC_OP_EN` | Strobe (write `1` then `0`) to kick the next pre-programmed task |
| `0x010` | `PC_DATA_ADDR` | Physical address of the **regcmd** instruction stream |
| `0x014` | `PC_DATA_AMOUNT` | `(regcfg_amount + 4 + scale − 1) / scale − 1` — instruction-word count |
| `0x020` | `INT_MASK` | Enable mask for completion interrupts |
| `0x024` | `INT_CLEAR` | Write to clear pending interrupts |
| `0x028` | `INT_STATUS` | Latched interrupt status |
| `0x02c` | `INT_RAW_STATUS` | Live status bits — what the polling loop reads |
| `0x030` | `PC_TASK_CONTROL` | `(0x6 << pc_task_number_bits) \| task_number` — task mode + count |
| `0x034` | `PC_DMA_BASE_ADDR` | Root physical address of the DMA buffer set (inputs/weights) |
| `0xf008` | `ENABLE_MASK` | Master enable — must be set non-zero to activate the core |

Status bit `0x1` = DONE. Any other bit in `INT_RAW_STATUS[0..17]` = fault — abort and fall back to CPU.

### Submission sequence (per `rknpu_job_subcore_commit_pc`)

```text
1. Allocate DMA-coherent buffers for: regcmd, input, weights, output.
2. Cache-clean the input + regcmd to PoC (the NPU reads via system memory).
3. Build a rknpu_task descriptor with regcmd_addr → regcmd PA.
4. PC_DATA_ADDR ← regcmd PA
5. PC_DATA_AMOUNT ← (regcfg_amount + 4 + scale − 1) / scale − 1
6. INT_MASK ← 0  (enable all interrupts)
7. INT_CLEAR ← 0x1ffff
8. PC_TASK_CONTROL ← ((0x6 | task_pp_en) << pc_task_number_bits) | task_number
9. PC_DMA_BASE_ADDR ← input PA  (root of the DMA buffer set)
10. PC_OP_EN ← 0x1
11. PC_OP_EN ← 0x0   (strobe — kicks execution)
12. ENABLE_MASK ← 0xffffffff
13. Poll INT_RAW_STATUS until DONE bit set, or fault bits set, or timeout.
14. INT_CLEAR ← raw status (acknowledge)
15. Cache-invalidate the output buffer.
16. Read output.
```

This is what [`src/drivers/npu.rs::Rk3588Npu::run_llm_q4_matvec`](../../src/drivers/npu.rs) implements today.

### Userspace ioctl protocol (for comparison — NOT used directly)

The Linux kernel driver exposes the protocol above via DRM ioctls:
- `DRM_IOCTL_RKNPU_MEM_CREATE` — allocate DMA buffer via GEM
- `DRM_IOCTL_RKNPU_MEM_MAP` — get usable mmap offset
- `DRM_IOCTL_RKNPU_MEM_SYNC` — cache management
- `DRM_IOCTL_RKNPU_SUBMIT` — submit a task + wait via DMA fence
- `DRM_IOCTL_RKNPU_MEM_DESTROY` — free

NexusAI doesn't go through these — we drive the same MMIO registers directly because we're the kernel.

## Activation gate

The kernel-side code path is in place. It activates iff three conditions are met:

1. **A non-Stub backend is loaded** at boot (`NpuBackend::is_hardware_accelerated()` returns true) — already wired in `matvec_q4` dispatch order.
2. **The board's RKNPU2 base address is in our memory map** — wired for `memory::RK3588_NPU_MMIO_BASE` and `RK3588S_NPU_MMIO_BASE`.
3. **A pre-compiled regcmd blob exists for the requested matvec geometry** — `lookup_rknpu2_matvec_regcmd()` scans the blobs baked from `assets/rknpu_matvec/` and returns `None` for a geometry that has none. (When this page was written no blob existed, and this was the last gate.)

When all three are true, `Rk3588Npu::run_llm_q4_matvec` programs the registers above and the NPU runs the matvec. When (3) is unmet, the function returns `Err(())` cleanly and the matvec runs on CPU SDOT — same speed as before this work landed.

## Open-source INT8 path (mode 2)

In parallel with the closed-runtime INT4 capture pipeline (mode 10, `RKNN_INT4_MM_INT4_TO_INT16`), NexusAI ships a fully open-source INT8 matvec path (mode 2, `RKNN_INT8_MM_INT8_TO_INT32`).

### Host-side tool isolation

`tools/rknpu_int8_gen/` is a vendored GPL-3 host tool based on **mtx512**, an open-source regcmd generator for RKNPU2 INT8 matmul.  It runs on the dev host — no Orange Pi 5 hardware, no `librknnrt.so`, no bpftrace.  Only the resulting instruction-stream *bytes* are bundled into the kernel image; the GPL tool itself stays in `tools/` and never touches the kernel or the Rust crate.

Run the generation pipeline with:

```bash
make gen-rknpu-int8-blobs
# or equivalently: python3 tools/gen_int8_blobs.py
```

This produced 22 `assets/rknpu_matvec/*_m2.rknnblob` files (the blobs are committed today, and the generator is no longer in the tree, see the status note at the top) covering the INT8 geometries enumerated in `tools/rknpu_int8_geometries.json`.  `build.rs::generate_rknpu2_matvec_blobs` bakes them into rodata exactly as it does with mode-10 blobs.

### Runtime address patching

An INT8 regcmd produced by the mtx512 path bakes absolute input/weight/output DMA addresses at three fixed offsets in the 896-byte instruction stream:

| Byte offset | Field |
|-------------|-------|
| 170 | Input buffer physical address |
| 242 | Weight buffer physical address |
| 458 | Output buffer physical address |

At submission time `rknpu_run_llm_int8_matvec` copies the blob into a per-call stack scratch buffer and calls `patch_le32` three times to overwrite those slots with the runtime physical addresses of the actual input, weight, and output tensors.  The patched copy is then submitted to the RKNPU2 hardware via the standard register sequence.

### `regcfg_amount` convention

The mtx512 tool records `regcfg_amount = (number_of_register_config_words) - 8`.  This matches the convention in `rknpu_job.c` line 352 from the GPL kernel driver: `PC_DATA_AMOUNT` is written as `(regcfg_amount + 4 + scale − 1) / scale − 1`, where `scale = 2` on RK3588.  The kernel uses `regcfg_amount` from the blob's header field directly without re-deriving it.

### Relationship to the INT4 path

INT4 (mode 10, `RKNN_INT4_MM_INT4_TO_INT16`) stays the closed-runtime/capture path.  The precision constant for INT4 mode-10 is not published in any open-source Rockchip repository, so generating those blobs requires `librknnrt.so` and the Orange Pi 5 bpftrace capture pipeline.  The two paths coexist in `RKNPU2_MATVEC_BLOBS`: `lookup_rknpu2_matvec_regcmd` selects the correct blob by matching `(rows, cols, row_bytes, mode)`, so INT4 and INT8 blobs for the same geometry do not interfere.

`llm status` reports both counts: `rknpu2_blobs=N (int8=M)` where `N` is the total and `M` is the INT8 (mode 2) subset.

## What's deferred (and well-defined)

Each item below is bounded. None require reverse-engineering the proprietary instruction encoder — that's done for us by `rknn-toolkit2` running on the host.

### A. Host-side regcmd capture pipeline (~1–2 days with hardware in hand)

The closed `librknnrt.so` IS the instruction encoder.  We don't need to RE it — we just need to capture what it emits when we ask it to do a matmul.  Two tools work together:

1. **`tools/rknpu_compile_matvec.py`** — Python ctypes harness.  For each `(rows, cols, mode)` triple in `tools/rknpu_geometries.json`:
   - `rknn_matmul_create(&ctx, &info, &io_attr)` with `mode = RKNN_INT4_MM_INT4_TO_INT16`
   - allocate placeholder DMA buffers via `rknn_create_mem` and bind them via `rknn_matmul_set_io_mem`
   - write `begin <basename>` to a marker file
   - `rknn_matmul_run(ctx)` — this is when librknnrt builds the regcmd and submits it via `DRM_IOCTL_RKNPU_SUBMIT`
   - write `end <basename>`, destroy the context

2. **`tools/rknpu_capture_regcmd.sh`** — bpftrace kprobe on the kernel's `rknpu_submit` that walks `submit→task_obj_addr→task→{regcfg_amount, regcmd_addr}` and dumps the buffer.  The marker file tells it which geometry the just-captured buffer belongs to.

When `/dev/mem` reads are blocked (`CONFIG_STRICT_DEVMEM=y`), use **`tools/rknpu_capture_regcmd_mod/`** instead — a small out-of-tree kernel module that does the same kprobe + memcpy in-kernel and exposes the buffer via `/sys/kernel/debug/rknpu_capture/last_regcmd`.

The previous version of this section described a different approach (build an ONNX MatMul graph → `rknn.build()` → export `.rknn` → parse the container).  That approach is rejected because the `.rknn` container format is undocumented and goes through a heavier compiler path that doesn't always reach the matmul fast-path.  Going through `rknn_matmul_api` directly is both simpler and gets us the actually-correct regcmd.

**Geometries to cover**: 29 distinct shapes across our six supported models, enumerated in `tools/rknpu_geometries.json` (TinyLlama 1.1B / Qwen 2.5 1.5B / Phi-3.5 mini / Llama 3.2 3B / Gemma 2 2B / MedGemma 4B).  One capture run per shape.

Build system bakes blobs into rodata via `build.rs::generate_rknpu2_matvec_blobs`; `lookup_rknpu2_matvec_regcmd` is already a linear scan over the bundled `RKNPU2_MATVEC_BLOBS` slice — no kernel changes needed once the blobs exist.

### B. IOMMU port (~1-2 weeks)

`rknpu_iommu.c` (15 KB) ports to Rust. RKNPU2 has its own IOMMU; without it we're stuck with 1:1 PA addressing (slower bandwidth, smaller addressable range). Worth the work for production.

**Status (2026-11-01): IOMMU isolation implemented, board verification pending.** On RK3588/RK3588S the three NPU cores translate every DMA through one shared IOMMU domain (`src/kernel/iommu.rs` pure Rockchip two-level page table, `src/drivers/rknpu/{iommu,isolation}.rs` register sequences and wiring) that maps only buffers from `rknpu::mem::alloc_coherent`, with identity IOVAs so regcmd and weight addresses are unchanged; anything else faults. Faults are polled after every job (the fault SPI appears to be shared with the job-done line per mainline DT — to be confirmed on board — so no ISR), audited as `IOMMU_FAULT`, the job result is discarded (CPU fallback) and the NPU is quarantined until reboot. Probe/enable failure falls back to the old 1:1 bypass with a console line and a `CONFIG_CHANGE` audit row (fail-open); QEMU reports `iommu status` as `mode=bypass reason=NoHardware`. Direct-kick diagnostics (`npu submit-probe`) refuse while isolation is active. Control: UCF SBX-002; spec `docs/superpowers/specs/2026-11-01-iommu-isolation-design.md`.

### C. DMA-coherent buffer allocator (~3 days)

Mirror `rknpu_mem.c` / `rknpu_gem.c` — give us `npu_alloc_coherent(size) -> (va, pa)` semantics. Today we rely on `kernel_va_to_pa_u32` which assumes 1:1.

### D. IRQ-driven completion — ✅ DONE (landed 2026-05-16)

`rknpu::irq::wait_completion` blocks on WFE; `npu::handle_mmio_irq` forwards into `rknpu::irq::isr_handle` which ACKs and signals.  `submit_and_wait` falls back to `poll_completion` on IRQ-wait timeout (host tests and single-core HVF don't have GIC routing).

### E. SRAM / NBUF allocation (~3 days)

RK3588 has on-chip SRAM the NPU can access without going through DDR. Storing the regcmd + weight cache there gives a measurable bandwidth win. The kernel driver's `RKNPU_MEM_TRY_ALLOC_SRAM` flag is the hook.

### F. Multi-core dispatch (~3 days)

RKNPU2 has 3 cores per chip. Current code targets core 0 only. Round-robin or core-affinity scheduling across all three would give 3× throughput for back-to-back matvecs.

## Expected real performance

After all of A–F (~5-7 weeks total), measured ceilings on Orange Pi 5 / RK3588:

| Model | Pi 5 ceiling (mem-bw bound) | Notes |
|---|---|---|
| TinyLlama 1.1B Q4 (0.7 GB) | ~22 tok/s | mem-bw cap at 17 GB/s; CPU stays mostly idle |
| Qwen 2.5 1.5B Q4 (0.8 GB) | ~18 tok/s | same |
| Phi-3.5 mini Q4 (2.2 GB) | ~7 tok/s | weights don't fit on-chip → DRAM bound |

**Why memory bandwidth is still the binding constraint**: every matvec must stream weights from DRAM at least once. At 17 GB/s, a 2.2 GB Q4 model is 130 ms/token minimum regardless of compute speed.

## Current code state (2026-05-25)

- ✅ `Rk3588Npu::run_llm_q4_matvec` programs the real RKNPU2 register set per the GPL driver source.
- ✅ Same for `Rk3588sNpu`.
- ✅ Register map independently verified against [phhusson/rknpu-reverse-engineering](https://github.com/phhusson/rknpu-reverse-engineering) — every offset in `src/drivers/rknpu/regs.rs` matches their `RKNPU_OFFSET_*` constants verbatim.
- ✅ `NpuBackend::llm_q4_matvec` routes RK3588/RK3588S to the new dispatch.
- ✅ `matvec_q4` in `llm_engine.rs` tries NPU first when a hardware backend is loaded.
- ✅ IRQ-driven completion wired: `npu::handle_mmio_irq` → `rknpu::irq::isr_handle` → WFE wake; polling fallback for host tests.
- ✅ Capture pipeline scaffolded:
  - `tools/rknpu_compile_matvec.py` — Python ctypes harness against `rknn_matmul_api`
  - `tools/rknpu_capture_regcmd.sh` — bpftrace + `/dev/mem` primary path
  - `tools/rknpu_capture_regcmd_mod/` — kernel-module fallback for STRICT_DEVMEM boards
- ❌ `lookup_rknpu2_matvec_regcmd` returns `None` — no captured blobs yet (needs Orange Pi 5 hardware run).
- ❌ IOMMU not configured.
- ❌ Multi-core dispatch not implemented.

## Bring-up on Orange Pi 5

One-time, on the Pi (Ubuntu/Armbian/Debian):

```bash
sudo apt install bpftrace
# If using kernel module fallback instead:
sudo apt install linux-headers-$(uname -r)
(cd tools/rknpu_capture_regcmd_mod && make && sudo insmod rknpu_capture_regcmd.ko)
```

Per-session capture (29 geometries × ~1 second each):

```bash
# Terminal 1:
sudo tools/rknpu_capture_regcmd.sh

# Terminal 2:
sudo python3 tools/rknpu_compile_matvec.py
# → assets/rknpu_matvec/*.rknnblob populated (one per geometry)
```

Back on the dev host:

```bash
rsync orangepi:OS/assets/rknpu_matvec/ assets/rknpu_matvec/
cargo build              # build.rs bakes the blobs into the kernel image
# llm status will now report rknpu2_blobs=29 instead of 0
```

## References (canonical sources used)

- [`rockchip-linux/kernel`](https://github.com/rockchip-linux/kernel/tree/develop-6.6/drivers/rknpu) — develop-6.6 — GPL kernel driver source (register layout, ioctl protocol, submission sequence)
- [`airockchip/rknn-toolkit2`](https://github.com/airockchip/rknn-toolkit2) — official Rockchip toolkit (host-side model compiler; `rknn_matmul_api.h` defines the matmul-only API)
- [`airockchip/rknn-llm`](https://github.com/airockchip/rknn-llm) — official RKLLM stack (closed `.so` + open driver bundle; reference for the full LLM pipeline)
- [`Pelochus/ezrknpu`](https://github.com/Pelochus/ezrknpu) — community wrapper for `rknn-toolkit2` + `rknn-llm` (easier model conversion; same closed runtime)
- [`Pelochus/ezrknn-llm`](https://github.com/Pelochus/ezrknn-llm) — community wrapper for RKLLM (same underlying closed runtime)

# Mali-G610 GPU acceleration — M0: "Hello Compute" walking skeleton

- **Date:** 2026-06-19
- **Status:** Design approved; ready for implementation plan
- **Scope of this spec:** M0 only (the GPU compute walking skeleton). M1–M3 are
  documented as roadmap context and each gets its own spec → plan → cycle.
- **Target hardware:** Rockchip RK3588 / Orange Pi 5 family, Arm **Mali-G610**
  (Valhall, 5th-gen **CSF** GPU, Mesa genxml `v10`).

---

## 1. Motivation & framing

The user request was "GUI is slow and no mouse recognition — implement OpenGL."
Investigation reshaped this into three independent facts:

1. **"No mouse" is a USB-HID problem, not graphics.** It is already being fixed
   in the working tree: `src/drivers/usb2phy_rk3588.rs` adds
   `HOST_LS_DET_ENABLE`/`HOST_LS_DET_CLR`, the exact blocker (PORTSC `CCS` never
   asserts → device never enumerates). The chain below it
   (`usb_xhci` → `usb_hid::decode_boot_mouse` → `virtio_input::inject_mouse` →
   `wm` hit-testing) already exists. **Out of scope here** — separate track.
2. **"GUI is slow" is real.** The GUI is 100% CPU-rasterized into a static
   3840×2160 (~33 MB) framebuffer, copied wholesale to the VOP2 scanout plane
   per frame: per-pixel `set_pixel()` for text (with a read-back per AA edge),
   2×2 supersampling per rounded-corner pixel, per-pixel RGB→ARGB blits, no
   NEON/SIMD. At 4K this is brutal regardless of GPU.
3. **The accelerator drivers exist but are mis-modeled or unwired.**
   `gpu_mali_g610.rs` models the **wrong submission interface** (see §2);
   `rga_rk3588.rs` blit works but fill is disabled; VOP2's hardware compositor
   drives a single window.

**Decision (user):** build a real in-house OpenGL/GLES + GPU-acceleration stack
on the Mali-G610, **studying the Linux/Mesa references and re-implementing in
NexusAI (no forking/patching of Mesa)**, **2D first then 3D**. Because that is
person-years of upstream work, it is decomposed into milestones; **this spec is
M0**, the lowest-risk walking skeleton that proves the entire GPU submission
stack end-to-end before any GL or display semantics are layered on.

---

## 2. Critical hardware finding — the existing driver models the wrong GPU

The Mali-G610 is a **Valhall CSF (Command Stream Frontend)** GPU. It has an
**on-GPU Cortex-M7 MCU** that runs an **Arm-supplied firmware blob**
(`mali_csffw.bin`); work is submitted via firmware-scheduled **command-stream
queues** (queue groups / "CSGs", `INSERT`/`EXTRACT` ring pointers, doorbells).
In mainline Linux it is driven by **panthor** (DRM, since 6.10) + **Mesa
panfrost/panvk** — **not** the older Job-Manager (JM) path.

The existing `src/drivers/gpu_mali_g610.rs`:

- **Correct (keep):** GPU-control register block `0x0000–0x0210` (matches
  panthor `panthor_gpu_regs.h`): `GPU_ID`, soft-reset via `GPU_COMMAND` + poll
  `GPU_IRQ_RESET_COMPLETED`, L2 power-on + `L2_READY`. `GpuId`/`GpuCaps`,
  `probe()`.
- **Wrong (delete/rework):**
  - The **Job-Manager block** — `JOB_IRQ_*` at `0x1000`, `JS0_BASE=0x1800`,
    `JS_SLOT_STRIDE=0x80`, `JobSlot {Fragment, VertexCompute, Tiler}`,
    `submit_job`, `poll_job_slot`, `soft_stop`, `hard_stop`. This is literally
    panfrost's JM layout (`JS_BASE=0x1800`) and **does not exist on the G610**.
  - **Direct shader/tiler power-on** in `init()` Step 4 — on CSF the **firmware**
    powers cores via the Global interface (`GLB_REQ`), the driver does not write
    `SHADER_PWRON`/`TILER_PWRON` directly.
  - The **MMU AS block** must gain `AS_TRANSCFG` (Valhall LPAE-S1 requires it;
    the old kbase layout in the file omits it).

> Trap: the RK3588 DTS still names a GPU IRQ `"job"` — on CSF that is the
> doorbell/CS-completion line, **not** a JM job-slot interrupt. Do not let the
> DTS name pull the design back to the JM model.

---

## 3. Reference codebases (study, do not fork — "Linux → NexusAI, no patching")

| Layer | Codebase | License | What we port the *concepts* from |
|---|---|---|---|
| Kernel bring-up | **panthor** (mainline Linux DRM, 6.10+) | GPL-2.0 **OR MIT** | `panthor_gpu` (power/reset), `panthor_mmu` (LPAE-S1 + AS slots), `panthor_fw` (MCU boot), `panthor_sched` (queue submission). MIT option = clean reuse. |
| Kernel bring-up, in Rust | **Tyr** (Rust panthor, Linux 6.18) + Collabora "Building Tyr in Rust: CSF & booting the MCU" | GPL/MIT | A Rust reference for the identical CSF bring-up + MCU boot. |
| Descriptors + cmd-stream | **Mesa `src/panfrost/`** — `lib/genxml/v10.xml`, `lib/genxml/cs_builder.h`, `lib/genxml/decode_csf.c` (pandecode) | MIT | RSD/FBD/attribute/varying/texture/sampler descriptors; the CS builder; pandecode = executable documentation of the binary formats. |
| Shader ISA + offline compile | **Mesa `src/panfrost/valhall/`** — `ISA.xml`, `asm.py`, `disasm.py`; Collabora Valhall ISA PDF | MIT | The Valhall shader ISA + a standalone assembler/disassembler. Collabora compiles the entire Valhall corpus offline on x86 — proving the offline-shader plan. |
| RK3588-specific userspace | **panfork-mesa** (gitlab.com/panfork/mesa) | MIT | The fork that first brought up G610; concrete reference incl. firmware-load requirement. |
| 2D-over-GL GUI (M2) | **wlroots `render/gles2/`**, **Weston `gl-renderer`** (MIT); **NanoVG/fontstash** (zlib) | MIT/zlib | Windows = textured quads, glyph-atlas text, premultiplied-alpha blend, scissor clip. Defines the minimal GL surface. |
| Firmware blob | `arm/mali/arch10.8/mali_csffw.bin` (linux-firmware) | **Redistributable** (`binary-redist-Arm-CSF`) | Mandatory MCU firmware. |

**Documentation-quality tiers (drives risk):** shader ISA (well documented) ≫
descriptor formats (documented via genxml + pandecode; read code) ≫ **CSF
command-stream + firmware handshake (least documented / partly proprietary — the
real risk).** Mitigation: capture **pandecode traces from a real RK3588**
running a known compute job and mirror the exact bytes.

Key URLs:
- panthor: https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/drivers/gpu/drm/panthor
- panthor regs: https://github.com/torvalds/linux/blob/master/drivers/gpu/drm/panthor/panthor_gpu_regs.h
- Tyr CSF/MCU boot: https://www.collabora.com/news-and-blog/blog/2026/05/14/building-tyr-in-rust-csf-architecture-and-booting-the-mcu/
- Mesa Panfrost docs: https://docs.mesa3d.org/drivers/panfrost.html
- Valhall ISA RE: https://www.collabora.com/news-and-blog/news-and-events/reverse-engineering-the-mali-g78.html
- panfork-mesa: https://github.com/leangangchen/panfork-mesa (upstream https://gitlab.com/panfork/mesa)
- CSF instruction set RE (icecream95): https://icecream95.gitlab.io/the-mali-csf-command-stream-instruction-set.html
- firmware: https://gitlab.com/kernel-firmware/linux-firmware (`arm/mali/arch10.8/`)
- wlroots renderer: https://github.com/swaywm/wlroots/blob/master/render/gles2/renderer.c
- RK3588 GPU DTS node: https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588-base.dtsi

---

## 4. Milestone roadmap (context — only M0 is specced here)

- **M0 — GPU "hello compute" walking skeleton (THIS SPEC).** Power/clock/reset →
  GPU MMU AS0 → load & boot the CSF firmware MCU → read a non-zero Global-
  interface version → submit **one compute dispatch** that writes a known
  pattern to a buffer → **CPU verifies the bytes**. No display, no GL. Reworks
  the JM driver to CSF.
- **M1 — First GPU pixels on screen.** Build v10 descriptors (FBD/RSD/
  attributes/texture) + CS to render a textured quad into a RAM framebuffer,
  scanned out via a VOP2 Esmart plane. Offline-compiled textured-quad +
  solid-fill shader blobs.
- **M2 — Minimal GLES2-for-2D API + GUI compositor backend.** Implement the
  ~40-entry-point minimal GL surface (Mesa dispatch-table model) over M1; port
  the wlroots/Weston "windows = textured quads + glyph atlas + cursor quad"
  model; route the WM through it. **This is where "GUI is slow" gets fixed**, and
  the cursor becomes smooth. (Minimal 2D surface needs no VBOs/stencil/depth/FBO.)
- **M3 — 3D (separate spec, later).** Depth/cull/perspective, richer shaders,
  possibly a richer offline or on-device shader pipeline.

Throughout: shaders compiled **offline on host → staged as blobs** (no on-device
compiler); hardware activation **feature-gated** behind host-verifiable
scaffolding — identical to the RKNPU regcmd methodology.

---

## 5. M0 architecture & module layout

New module tree mirroring the `src/drivers/rknpu/` convention; retire the
JM-based `gpu_mali_g610.rs` into it:

```
src/drivers/mali/
  mod.rs        # MaliGpu facade, init() orchestration, global instance, probe()
  regs.rs       # CSF register map — ported from panthor_{gpu,fw,mmu}_regs.h
  power.rs      # PD_GPU + 3 clocks (CLK_GPU/COREGROUP/STACKS) + VDD_GPU regulator + soft-reset + L2 power-on
  mmu.rs        # GPU MMU: ARM_64_LPAE_S1 page tables + AS-slot programming (AS_TRANSTAB/TRANSCFG/MEMATTR/COMMAND/STATUS)
  fw.rs         # CSF firmware: header parse, section map into MCU VM, MCU boot (MCU_CONTROL/MCU_STATUS), Global interface (GLB_REQ/ACK)
  csf.rs        # CSF submission: one queue group (CSG) + one kernel-mode ring + INSERT/EXTRACT + doorbell
  mem.rs        # GPU buffer objects over rknpu::mem::alloc_coherent → { cpu_va, pa, gpu_va } + cache sync
  compute.rs    # M0 path: build the compute CS, submit, wait, read-back, verify
  blobs.rs      # generated: CSF firmware + Valhall shader blob lookup (build.rs, mirrors rknpu blob staging)
```

**Decisions taken:** new `src/drivers/mali/` directory (not growing the single
file); firmware blob shipped in-repo under `assets/mali/` (matching
`assets/rknpu_matvec/`); PD_GPU + the 3 GPU clocks treated as "verify-then-add"
during planning (confirm whether the CRU/power driver already exposes them).

**Gating (two layers — matches existing conventions):**
- *Compile-time:* keep the `gpu-mali-rk3588` feature + `ENABLE_MALI_GPU` /
  `RK3588_MALI_GPU_BASE` (already in `src/kernel/memory.rs`). The CSF path
  additionally requires the firmware blob present at build time, else
  `mali::init()` is a no-op stub that logs and returns `Err` (same hard-guard
  posture as the llm-runtime compile guard).
- *Runtime/hardware:* `soc-rk3588`-gated, behind a `mali-csf` feature, **off by
  default**; activation only on real hardware. Boot prints a diagnostic banner
  (GPU_ID, MCU boot result, GLB iface version, self-test result) — the RKNPU
  three-layer safety model. A `mali-stub-blobs` CI feature emits sentinel blobs
  so CI builds compile without ever risking a runtime dispatch.

---

## 6. M0 bring-up sequence

`mali::init()` (panthor/Tyr-derived order; **every** hardware wait is a bounded
poll → `Err` on timeout, never an infinite spin):

1. **Power/clock.** Enable VDD_GPU regulator **first**, then power up
   `RK3588_PD_GPU`, then ungate `CLK_GPU` / `CLK_GPU_COREGROUP` /
   `CLK_GPU_STACKS`. (Regulator-before-PD is the documented RK3588 trap fixed by
   Collabora; enabling PD_GPU without the regulator fails.) *Planning
   prerequisite: confirm CRU/power driver exposes PD_GPU + these clocks, or add.*
2. **Soft reset + probe.** `GPU_COMMAND=SOFT_RESET`; poll
   `GPU_IRQ_RESET_COMPLETED`. Read `GPU_ID`/`GPU_CSF_ID`, confirm Valhall-CSF.
   Power on L2, poll `L2_READY`.
3. **GPU MMU, AS0.** Allocate LPAE-S1 page tables (4K/2M descriptors — same
   format as our AArch64 stage-1 tables); program AS0
   `TRANSTAB`/`TRANSCFG`/`MEMATTR`; `AS_COMMAND=UPDATE`; poll `AS_STATUS`. The
   firmware VM is pinned to AS0 with a 4 GB VA window.
4. **Load & boot CSF firmware.** Parse the blob header (magic `0xc3f13a6e`); map
   each section as a GPU BO into the MCU VM at its declared VA with declared
   flags; write `MCU_CONTROL=AUTO`; poll `MCU_STATUS` for boot-done. Read the
   **Global interface** and assert a **non-zero firmware version** (zero = boot
   failed).
5. **Global init.** Set `GLB_REQ` bits to enable shader cores + timers; ring the
   global doorbell; poll `GLB_ACK`.

**Firmware blob staging** (mirrors `build.rs` + `assets/` + `*-stub-blobs`):
ship `arm/mali/arch10.8/mali_csffw.bin` under `assets/mali/`; `build.rs` embeds
it and generates `blobs.rs`. Absent + `mali-stub-blobs` → sentinel/no-op.

---

## 7. M0 memory model, compute dispatch & data flow

**Memory.** A `mali::mem` BO type over `rknpu::mem::alloc_coherent`
(page-aligned, coherent, explicit `sync_to_device`/`sync_from_device`). Unlike
RKNPU, the GPU addresses memory through its own MMU, so each BO carries
`{ cpu_va, pa, gpu_va }`, and allocating a BO also installs a GPU-VA→PA entry in
AS0 (`mali::mmu`). For M0, a simple bump allocator over a fixed GPU-VA window
suffices (no general allocator yet).

M0 allocates exactly five BOs:
1. firmware sections (mapped into the MCU VM, AS0),
2. the CSG ring buffer (kernel writes CS instructions here),
3. the queue input/output interface pages (the `INSERT`/`EXTRACT` pointers),
4. the compute shader binary (offline-compiled Valhall blob),
5. the result buffer (shader writes; CPU reads back).

**The compute shader.** A trivial Valhall kernel — `out[gid] = gid*gid`, N=256.
Compiled **offline on host** (Mesa standalone / `src/panfrost/valhall/asm.py`),
disassembled with `disasm.py` to confirm, staged as a `.valhallblob` under
`assets/mali/shaders/`, embedded via `build.rs`. **No on-device compiler.**

**Data flow — `mali::compute::run_selftest()`:**
```
alloc 5 BOs → write shader binary + compute/thread descriptors (sync_to_device)
  → mali::csf: append CS instructions to the ring
       (set registers, COMPUTE dispatch, FLUSH + event-add/seqno)
  → bump INSERT, ring the CSG doorbell
  → poll EXTRACT == INSERT and the CS completion fence/seqno (bounded timeout)
  → flush_caches + sync_from_device(result BO)
  → CPU compares result[0..N] to expected; return Ok/Err + UART dump
```

**Hardest surface:** the CS-instruction encoding and the compute/thread
descriptors. Ported from Mesa `genxml/v10.xml` + `cs_builder.h`, and validated
byte-for-byte against **pandecode traces captured from a real RK3588** running a
known compute job. *Planning prerequisite: capture that trace.*

---

## 8. Testing strategy

Maximize host-verifiable coverage (`cargo test-host`) before hardware — pure
logic tested, MMIO hardware-gated:

- **Firmware header parser** — canned headers (good magic, bad magic, truncated,
  each section-flag combo) → assert section list / rejection.
- **LPAE-S1 page-table builder** — map a GPU-VA→PA, assert descriptor bytes vs.
  the ARMv8 stage-1 reference encoding (cross-check with the existing walker).
- **CS encoder / `cs_builder` port** — build the M0 compute stream, assert bytes
  against a golden vector captured via pandecode.
- **Compute/thread descriptor packers** — round-trip pack/unpack vs. `genxml/v10`
  field layouts.
- **Ring bookkeeping** — INSERT/EXTRACT wrap, full/empty, doorbell math.
- **Blob lookup** — `blobs.rs` returns the right firmware/shader by name;
  `mali-stub-blobs` sentinel path.

Everything touching MMIO stays behind `mali-csf` + `soc-rk3588` and is exercised
only by the on-hardware self-test surfaced in the boot banner. Target: all
encoders/parsers/table-builders green on host CI; only the register pokes are
hardware-unverified.

---

## 9. Error handling & risks

**Error handling:** every hardware wait is a **bounded poll → `Err`** (never an
infinite spin — consistent with the recent console-freeze fixes); fail-closed if
the firmware blob is absent; decode `GPU_FAULT_STATUS` / `AS_FAULTSTATUS` / CS
fault fields into the UART dump on failure; `mali::init()` failure leaves the GPU
powered down and the rest of the system unaffected (the GUI keeps using the CPU
path).

**Risks (carried into the plan):**
1. **No bare-metal CSF precedent anywhere** — we are first. Everything is
   HARDWARE-UNVERIFIED until it runs on the Orange Pi 5 (explicit, like RKNPU).
2. **CS/descriptor encoding is the least-documented surface** — mitigated by
   pandecode ground-truth capture; the step most likely to need hardware
   iteration.
3. **Firmware boot handshake** (MCU VM mapping + section flags) — second-hardest;
   mitigated by Tyr (Rust) + panthor as line-by-line references.
4. **PD_GPU/regulator ordering** — documented RK3588 trap; follow the Collabora
   fix.
5. **Firmware license for a medical device** — `mali_csffw.bin` is
   "Redistributable" (`binary-redist-Arm-CSF`), but **the exact
   `LICENCE.mali_csffw` text must be verified for field-of-use/warranty clauses
   before any regulated release.** Action item, not assumed.

---

## 10. Scope boundaries

**Explicitly NOT in M0 (deferred to M1+):** any display/VOP2 output; any
GL/GLES API; textured quads; 2D compositing; the WM rewrite; multi-queue /
multi-CSG scheduling; an on-device shader compiler; 3D. M0 is purely "GPU runs
our compute and we verify the result in RAM."

**Also out of scope (separate track):** the USB-HID mouse fix (already in the
working tree via `usb2phy_rk3588.rs`).

---

## 11. Definition of Done

- Host CI green for all encoders/parsers/table-builders (§8).
- On real hardware, the boot banner shows: `GPU_ID` + `MCU booted` + non-zero
  `GLB iface version` + **`mali: compute self-test PASS`** with the read-back
  buffer matching the expected `out[gid] = gid*gid` pattern.
- The JM-based code in `gpu_mali_g610.rs` is removed/reworked to the CSF model;
  no `JS_BASE=0x1800` job-slot paths remain.

A single on-hardware PASS de-risks M1–M3.

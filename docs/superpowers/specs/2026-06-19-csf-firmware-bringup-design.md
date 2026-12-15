# Mali CSF firmware functional bring-up (GPU executes command streams) — design

- **Date:** 2026-06-19
- **Status:** Design approved; ready for implementation plan
- **Target:** RK3588 / Orange Pi 5B, Mali-G610 (Valhall CSF), bare-metal AArch64
  kernel booting skeleton → BL31 → kernel (NOT U-Boot).
- **Goal:** Make the on-die GPU MCU actually **load + run ARM's CSF firmware**,
  expose its **global interface**, and complete **global-init**, so the GPU can
  execute a command stream (the M0 compute self-test PASSES instead of timing
  out). This is **sub-project 2 of "Mali OpenGL 2D + 3D"** — the unlock that the
  2D-GL backend (M2) and 3D sit on top of.

---

## 1. Motivation

The Mali-G610 is a Valhall **CSF** GPU: an on-die Cortex-M MCU must run ARM's
signed `mali_csffw.bin` before it will accept *any* command stream. M0 powers and
soft-resets the GPU (after the RK806 VDD_GPU driver), and has the firmware header
parser, page-table mapper (`program_as0`), CSF instruction encoder + ring, and a
`load_and_boot` that maps sections and writes `MCU_CONTROL=AUTO`. But the
**global-interface discovery is stubbed**: `read_glb_version` returns 0 and
`global_init` is a no-op, so the firmware-booted check can never pass and the GPU
never reaches a state where it executes work (the compute self-test `CsTimeout`s).
This sub-project replaces those stubs with the real panthor-grounded boot protocol.

---

## 2. Approach — port the panthor CSF boot sequence, bare-metal (poll, not IRQ)

Studied from mainline `drivers/gpu/drm/panthor/panthor_fw.c` (the "study refs,
never guess" rule). The one bare-metal adaptation: panthor uses a job IRQ to learn
boot-done and ack; we **poll** the same status bits (no GPU IRQ infrastructure).

### 2.1 Parse IFACE entries (extend `fw.rs`, pure / host-testable)
Firmware binary header: magic `0xc3f1_3a6e`, `minor`(u8), `major`(u8), `version_hash`,
`size`. Entries are walked by a u32 entry-header: `type = ehdr & 0xff`
(IFACE=0, CONFIG=1, BUILD_INFO=6), `size = (ehdr >> 8) & 0xff`, `UPDATE = bit30`,
`OPTIONAL = bit31`. An **IFACE** entry body is: `flags`(u32), `va.start`(u32),
`va.end`(u32), `data.start`(u32), `data.end`(u32). Flags: `RD=bit0`, `WR=bit1`,
`EX=bit2`, cache mode `bits[4:3]`, `PROT=bit5`, `SHARED=bit30`, `ZERO=bit31`.
**Identify the shared section**: the IFACE entry with `va.start ==
0x0400_0000` (`CSF_MCU_SHARED_REGION_START`) and the `SHARED` flag — its memory
holds the global control interface.

### 2.2 Map sections into the MCU address space (wire the existing `init()` sketch)
For each IFACE section: alloc a BO sized `va.end - va.start`, copy `data.start..end`
from the blob (zero-fill if `ZERO`), install L3 page-table entries via
`mmu::block_desc` honoring RD/WR/EX + cache flags, then `program_as0(base,
table_pa, transcfg, memattr)`. The **shared** section additionally keeps a
**CPU-visible** mapping — that pointer is the global interface control block.

### 2.3 Boot the MCU + detect boot-done (poll)
`MCU_CONTROL = MCU_CONTROL_AUTO` (already written). Then **poll
`INT_STAT & JOB_INT_GLOBAL_IF`** with a bounded spin (panthor waits on this as an
IRQ with a 1 s timeout; we poll). Stop path (for reset/cleanup): `MCU_CONTROL =
MCU_CONTROL_DISABLE`, poll `MCU_STATUS == MCU_STATUS_DISABLED`.

### 2.4 Discover the global interface (replaces the `read_glb_version` stub)
Read the control block at the shared section's CPU mapping:
- `control->version` — **non-zero ⇒ firmware booted** (this is the real check;
  version encodes `(major<<24)|(minor<<16)|patch`). Zero ⇒ boot failed.
- `control->input_va` / `control->output_va` — MCU virtual addresses of the input
  and output blocks; convert MCU-VA → CPU address (the shared section maps
  `0x0400_0000 + off` → its CPU base + off). Group control is at `+0x1000`,
  per-stream at `+0x40` (needed by later sub-projects, not global-init).

### 2.5 Global-init handshake (replaces the `global_init` stub)
In the input block: set `core_en_mask = shader_present` (read from GPU_INFO /
SHADER_PRESENT), the `poweroff_timer` (`PWROFF_HYSTERESIS_US = 10000`),
`progress_timer`, `idle_timer` (`IDLE_HYSTERESIS_US = 800`), and `ack_irq_mask`.
Then **toggle `GLB_REQ`** bits — `GLB_CFG_ALLOC_EN | GLB_CFG_POWEROFF_TIMER |
GLB_CFG_PROGRESS_TIMER | GLB_IDLE_EN | GLB_COUNTER_EN` — **ring the global
doorbell** (`CSF_GLB_DOORBELL_ID`), and **poll `output->ack`** until the toggled
bits match (bounded). (A later `GLB_PING` toggle is the liveness check; out of
scope here.)

---

## 3. Failure stance

Every poll is bounded; failures return `MaliError::{McuBootFailed, FirmwareBad,
FirmwareAbsent, GlbInitTimeout}` and propagate so `mali::init` returns `Err`
without claiming the GPU is up. Fail-closed: the GUI keeps software GLES; no
panics. The `mali-stub-blobs` sentinel still hard-refuses (`FirmwareAbsent`) — the
real blob is mandatory.

---

## 4. Hard prerequisites (block implementation/testing; design needs neither)

1. **Real `mali_csffw.bin`** — G610 is `arch10.8`; source from
   `linux-firmware/arm/mali/arch10.8/mali_csffw.bin`, stage in `assets/mali/`
   (build.rs already includes it when present). Proprietary ARM firmware — the
   accepted QMS/licensing cost of the GPU path (user decision; no open source
   exists for a CSF GPU MCU).
2. **VDD_GPU / soft-reset confirmed on silicon** (the flashed `mali-csf` boot
   test): if the GPU doesn't power + reset, there is no MCU to boot.

---

## 5. Testing & DoD

- **Host-testable (`cargo test-host`)** — the pure firmware-entry parser (mounted
  via `#[path]`, crate-free): header magic/version decode; entry walk
  (type/size/UPDATE/OPTIONAL); IFACE flag decode (RD/WR/EX/cache/SHARED/ZERO);
  shared-section identification (`va.start == 0x0400_0000` + SHARED); MCU-VA→CPU
  offset conversion; `(major<<24)|(minor<<16)|patch` version encode. Tested
  against synthetic firmware headers (no blob needed).
- **Build gates:** `cargo check` (default), `--features mali-csf`,
  `--features soc-rk3588`, `cargo test-host` green.
- **On-device DoD (Orange Pi 5B, `mali-csf` build, real blob staged):**
  - `control->version != 0` after `MCU_CONTROL=AUTO` (firmware booted).
  - global-init `output->ack` matches the toggled `GLB_REQ` bits.
  - **the M0 compute self-test PASSES** (ring submit + doorbell + wait runs a real
    job) — the proof the GPU executes command streams.
  All CSF register offsets used (MCU_CONTROL/STATUS, INT_STAT, JOB_INT_GLOBAL_IF,
  doorbell, GLB_* field offsets) are CONFIRM anchors validated by this boot.

---

## 6. Risks

1. **Firmware-entry byte layout / size-field units** must match panthor exactly —
   mitigated by host tests against real `mali_csffw.bin` header bytes once staged,
   and by reading `panthor_fw.c` entry-walk verbatim.
2. **Global-iface field offsets** (`version`, `input_va`, `output_va`, `req`/`ack`,
   the input timer/mask fields) are CONFIRM anchors — pin against panthor's
   `panthor_fw_global_control_iface` / `*_global_input_iface` /
   `*_global_output_iface` structs in the plan.
3. **MCU-VA→CPU mapping** correctness (the shared section must be identity-friendly
   so `0x0400_0000 + off` → known CPU base).
4. **No GPU IRQ** — polling `INT_STAT` must observe `JOB_INT_GLOBAL_IF`; if the bit
   is IRQ-latch-only, may need `INT_RAWSTAT`. CONFIRM on silicon.
5. HARDWARE-UNVERIFIED + bare-metal CSF is unprecedented — expect on-silicon
   iteration.

---

## 7. Scope boundaries

**In scope:** IFACE-entry parsing (flags + shared-section id), section mapping into
MCU AS0 (wire the `init()` sketch), MCU boot-done poll, global-interface discovery
(real `read_glb_version`), global-init handshake (`global_init`), and proving a
compute command stream executes (self-test PASS). Host tests for the pure parser.

**Out of scope (later sub-projects):** M2 2D-GL backend; 3D (shaders, Valhall ISA);
GUI GLES→Mali wiring; per-CSG/per-CS scheduling beyond the single self-test queue;
GLB_PING liveness watchdog; DVFS.

---

## 8. References (studied, cited)

- mainline `drivers/gpu/drm/panthor/panthor_fw.c` (firmware binary format,
  `panthor_fw_binary_hdr` magic `0xc3f13a6e`, entry types, IFACE section header,
  `panthor_fw_init_ifaces`, `panthor_fw_start`/`_stop`, `panthor_fw_init_global_iface`,
  `panthor_fw_glb_wait_acks`); CSF_MCU_SHARED_REGION_START `0x04000000`,
  CSF_GROUP_CONTROL_OFFSET `0x1000`, CSF_STREAM_CONTROL_OFFSET `0x40`.
- Existing in-tree scaffolding: `src/drivers/mali/{fw,csf,mmu,mem,regs}.rs`,
  `src/drivers/mali/mod.rs` `init()` (the section-map sketch).
- Predecessor: `docs/superpowers/specs/2026-06-19-rk806-vdd-gpu-pmic-design.md`
  (VDD_GPU rail). Mali landscape: memory `mali_g610_opengl_effort_2026_06_19`.

---

## 9. Definition of Done

Host tests green for the firmware-entry parser; `mali-csf` + default build; and on
the Orange Pi 5B (real `mali_csffw.bin` staged, VDD_GPU confirmed) the MCU boots
(`control->version != 0`), global-init acks, and the compute self-test PASSES —
the GPU executes a command stream. That unblocks M2 (2D-GL) and, later, 3D.

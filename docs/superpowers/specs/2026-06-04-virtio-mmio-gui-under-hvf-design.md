# virtio-mmio GUI Stack under HVF (display + input)

- **Date:** 2026-06-04
- **Status:** Approved design, pending implementation plan
- **Scope:** Make the NexusAI OS GUI subsystem — display (incl. multi-display + resolution change) **and** input (keyboard + mouse) — work under QEMU **HVF** by activating the kernel's existing **virtio-mmio** drivers, instead of the PCI transport that traps under HVF. No new device drivers; this is activation + correct cfg-gating + a run target.
- **References (do not duplicate):**
  - `src/drivers/display_virtio_gpu.rs` — `probe_gpu_mmio_base()` (MMIO slot scan first, then `scan_pci_bus()` fallback at :696), `init_device()`, `scanout_count()`, `set_scanout(scanout_id,w,h,resource_id)`, `setup_scanout()`, `get_resolution_for_scanout()`. `VIRTIO_MMIO_START=0x0A00_0000`, `STRIDE=0x200`, `SLOTS=32`, `MAX_SCANOUTS=2`.
  - `src/drivers/virtio_input.rs` — `init()` (MMIO slot scan first at :1077, then PCI `enumerate_devices` at :1097), `init_mmio_device()`, per-device `is_pci` (drives `notify_mmio` vs `notify_pci`).
  - `src/drivers/vga.rs` — `init_display()` reads `scanout_count(base)` (:343) → `set_count()`, per-display `get_resolution_for_scanout()` (:417), `virtio_gpu_active` flag (:83) that satisfies the accel gate.
  - `src/main.rs` — virtio-input init blanket-skipped under `hvf-runtime` (:1253–1265); the `ENFORCE_VGA_ACCELERATION` gate (:1470).
  - `src/kernel/cli.rs` — `vga mode <w> <h>` → `set_mode` → `set_scanout` (:19241) = resolution change (already a verb).
  - `Cargo.toml` — `qemu-hvf = ["single_core","early-exception-trace","hvf-runtime"]`; `display-virtio-gpu`.
  - Memory: PCI ECAM is HVF-unsafe (ISV=0, unrecoverable); virtio-mmio is ordinary MMIO and is HVF-safe.

---

## 1. Goal & key facts

Every requirement — GUI render, **multiple displays**, **resolution change**, **keyboard/mouse input** — is **already implemented in the kernel over virtio-mmio**. It runs over **PCI** today (TCG only). Under HVF the PCI paths are skipped/trap, so the GUI is dropped (`run-hvf` even omits `display-virtio-gpu`). This feature lights up the existing virtio-mmio paths under HVF.

**Why it works under HVF:** virtio-mmio devices are plain memory-mapped registers in the `0x0A00_0000` region; HVF handles those. Only PCI **ECAM config-space** accesses trap (ISV=0). So the only requirement is: under HVF, **never touch PCI** — use the MMIO transport, which both drivers scan **first**.

## 2. Changes (small, surgical)

**C1 — GPU: gate the PCI fallback off under HVF.**
`probe_gpu_mmio_base()` (display_virtio_gpu.rs): the MMIO slot scan runs first and returns on a hit. Wrap the trailing PCI fallback (the `scan_pci_bus()` block, :696) in `#[cfg(not(feature = "qemu-hvf"))]`. Under HVF: MMIO-only (no ECAM). Under TCG: unchanged.

**C2 — Input: un-gate init + gate its PCI fallback.**
- main.rs (:1253–1265): replace the `#[cfg(not(feature="hvf-runtime"))]` blanket skip so `virtio_input::init()` **runs** under HVF too. (Keep `set_screen_size` + the "online" log.) The old `#[cfg(feature="hvf-runtime")]` "skipped" message is removed/updated.
- virtio_input.rs (:1097): wrap the PCI `enumerate_devices(...)` fallback in `#[cfg(not(feature = "qemu-hvf"))]`, so under HVF only the MMIO slot scan runs. The MMIO scan + `init_mmio_device` + `notify_mmio` path is already complete.

**C3 — GPU init in the HVF build.**
No code change in vga.rs (the display init is already gated only on `display-virtio-gpu`, and `init_device()` runs whenever that feature is compiled). The fix is purely **building the HVF image with `display-virtio-gpu`** (today's `run-hvf` omits it). Provided by the run target (C4).

**C4 — `run-hvf-gui` Make target.**
Build `--features qemu-hvf,display-virtio-gpu` (+ the provisioned-seed env vars already used by run targets), then:
`qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 1 -m <mem> -device virtio-gpu-device,max_outputs=2 -device virtio-keyboard-device -device virtio-tablet-device -display default …`
(`virtio-gpu-device`/`virtio-keyboard-device`/`virtio-tablet-device` = the **virtio-mmio** transport; the `-pci` variants are the trapping ones.) Falls back to TCG with the same `-device …-device` set when the HVF entitlement is absent (mirror the existing `run-hvf` fallback).

**C5 — Multi-display count (verify, likely no-op).**
`init_display` already does `count = min(scanout_count(base), MAX_DISPLAYS)` and `set_count`. Confirm `scanout_count()` reads the device's `num_scanouts` config (so `max_outputs=2` yields 2). If it hardcodes 1, add the config read. No change expected.

## 3. Data flow (under HVF, after the change)

```
boot → vga::init_display → display_virtio_gpu::init_device
     → probe_gpu_mmio_base: MMIO slot scan finds virtio-gpu (device_id, version 2) → returns MMIO base (NO PCI)
     → virtio-gpu negotiated over MMIO; scanout_count → set_count(N); setup_scanout per display → virtio_gpu_active=true
     → ENFORCE_VGA_ACCELERATION satisfied (virtio_gpu_active) → boot continues
     → virtio_input::init: MMIO slot scan finds keyboard+tablet → init_mmio_device → input online (NO PCI)
GUI: widgets draw → flush_scanout (MMIO) → host window;  `vga mode w h` → set_scanout(w,h);  set_active_display(1) → second output
```

## 4. Error handling
- No virtio-gpu MMIO device offered → `init_device()` returns `None` → accel gate fails (same as today on a non-GUI HVF run); the operator uses a GUI run target. Never panics.
- No virtio-input MMIO device → `is_available()` false → GUI renders but isn't pointer/keyboard-driven (console still works). Never panics.
- Under HVF the PCI fallbacks are compiled out, so a missing MMIO device cannot fall through to an ECAM access.

## 5. Testing
- **QEMU is the gate** (these are device/integration behaviors):
  - **HVF GUI run** (`run-hvf-gui`): serial shows `Found virtio-gpu MMIO device`, `provisioned root seed verified`, reaches the CLI (accel gate passed via virtio_gpu_active), and `virtio-input online`. `gui demo`/`gui firewall` render in the QEMU window; keyboard/mouse drive it; `vga mode 1024 768` resizes; with `max_outputs=2`, `display status` / `set_active_display(1)` shows two outputs.
  - **TCG regression** (`run-tcg-max`): GUI + input still work over PCI/virtio-gpu-pci (the `#[cfg(not(qemu-hvf))]` fallbacks are still compiled under TCG).
- **Host tests** (`cargo test-host`, thin): a unit check that the MMIO-first probe ordering is preserved (reimplement the slot-scan predicate); the gating is cfg-only and verified by `cargo build --features qemu-hvf,display-virtio-gpu` succeeding + the HVF boot.
- **Build matrix:** `--features qemu-hvf,display-virtio-gpu` (the new GUI-HVF build) must compile and link; `--features display-virtio-gpu` (TCG) unchanged; default build unchanged.

## 6. Out of scope (v1)
- Any device that is PCI-only under HVF (none needed here).
- New resolutions beyond what virtio-gpu negotiates; HiDPI/scale; GL/virgl under HVF.
- The x0/FDT-pointer capture fix (the DTB simplefb path) — independent.
- ramfb (the earlier approach) — dropped in favor of this, since virtio-gpu-mmio already provides multi-display + resolution change.

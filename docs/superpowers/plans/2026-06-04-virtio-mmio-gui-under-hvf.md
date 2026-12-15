# virtio-mmio GUI under HVF — Implementation Plan

> **For agentic workers:** Small surgical feature — activation + cfg-gating + a run target. Steps use `- [ ]`. QEMU is the real verification (HVF boot + MMIO device detection). Spec: `docs/superpowers/specs/2026-06-04-virtio-mmio-gui-under-hvf-design.md`.

**Goal:** Light up the existing virtio-mmio GUI stack (virtio-gpu + virtio-input) under QEMU HVF so display, multi-display, resolution change, and keyboard/mouse all work without any HVF-unsafe PCI ECAM access.

**Architecture:** Both drivers already scan virtio-mmio slots *first* and fall back to PCI. Under `qemu-hvf`, compile out the two PCI fallbacks and un-gate virtio-input init; everything else (multi-scanout, `vga mode`, input) already works. Add a `run-hvf-gui` target. (Note: `qemu-hvf` pulls `hvf-runtime`, which disables `ENFORCE_VGA_ACCELERATION`, so there's no accel gate to satisfy — boot proceeds and the GUI renders over MMIO.)

**Tech Stack:** Rust `no_std`; QEMU `virt` + `-accel hvf` + `-device virtio-gpu-device/virtio-keyboard-device/virtio-tablet-device` (virtio-mmio transport).

---

## Conventions
- HVF GUI build: `NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac NEXUSAI_FS_KEY_SEED_PATH=.state/fs_key_seed.bin cargo build --target aarch64-unknown-none --features qemu-hvf,display-virtio-gpu`.
- TCG (regression) build: `--features display-virtio-gpu` (or the default). Default build (no display feature) must still compile.
- Commit on `main`, `cargo fmt`, trailer `Co-Authored-By: Claude Opus 4.8 (1M context) <noreply@anthropic.com>`.

## Task 1: Gate the virtio-gpu PCI fallback off under HVF

**File:** `src/drivers/display_virtio_gpu.rs` (`probe_gpu_mmio_base`, ~:695).

- [ ] Wrap the PCI fallback in `#[cfg(not(feature = "qemu-hvf"))]`:
```rust
    // Try PCI scanning (for virtio-gpu-pci) - requires MMU to be enabled.
    // HVF-unsafe (PCI ECAM ISV=0 trap); compiled out under qemu-hvf, where the
    // MMIO slot scan above is the only path.
    #[cfg(not(feature = "qemu-hvf"))]
    {
        let scan_result = crate::drivers::pci::scan_pci_bus();
        if let Some(pci_dev) = scan_result {
            if let Some(virtio_pci) = crate::drivers::pci::VirtioPciDevice::new(pci_dev) {
                virtio_pci.enable_device();
                if let Some(common_base) = virtio_pci.get_common_cfg_base() {
                    write_pci_device(Some(virtio_pci));
                    return Some(common_base);
                }
            }
        }
    }

    None
```
- [ ] `cargo build --features qemu-hvf,display-virtio-gpu` and `cargo build --features display-virtio-gpu` both compile (no unused-import errors from the gated `scan_pci_bus`/`VirtioPciDevice`; if any, gate the `use` too or qualify inline as shown).
- [ ] Commit: `feat(display): gate virtio-gpu PCI fallback off under qemu-hvf (MMIO-only)`.

## Task 2: Un-gate virtio-input init + gate its PCI fallback

**Files:** `src/main.rs` (~:1253), `src/drivers/virtio_input.rs` (~:1096).

- [ ] **main.rs:** replace the `#[cfg(not(feature="hvf-runtime"))]{…}` + `#[cfg(feature="hvf-runtime")] boot_info("…skipped…")` pair with an unconditional block:
```rust
    // Initialize virtio-input (tablet/keyboard) after VGA. Uses the virtio-mmio
    // transport, which is HVF-safe; the PCI fallback inside init() is compiled
    // out under qemu-hvf (see virtio_input.rs).
    {
        let vs = drivers::vga::status();
        drivers::virtio_input::set_screen_size(vs.mode_width, vs.mode_height);
        drivers::virtio_input::init();
        if drivers::virtio_input::is_available() {
            boot_info(&mut uart, "nexusai: virtio-input online");
        }
    }
```
- [ ] **virtio_input.rs:** gate the PCI scan. Put `#[cfg(not(feature = "qemu-hvf"))]` on the `enumerate_devices` statement:
```rust
    // Scan PCI for virtio-input devices (HVF-unsafe ECAM; MMIO scan above is the
    // only path under qemu-hvf).
    #[cfg(not(feature = "qemu-hvf"))]
    crate::drivers::pci::enumerate_devices(|dev| {
        // … unchanged body …
        true
    });
```
- [ ] Both builds compile (`qemu-hvf,display-virtio-gpu` and `display-virtio-gpu`). If `uart`/`init_pci_device`/`PCI_INPUT_DEVICES` become unused under qemu-hvf, gate or `#[allow(dead_code)]` minimally.
- [ ] Commit: `feat(input): run virtio-input over MMIO under HVF; gate PCI fallback off`.

## Task 3: `run-hvf-gui` Make target

**File:** `Makefile`.

- [ ] Add a target that builds the HVF GUI image (provisioned seed + `qemu-hvf,display-virtio-gpu`) and runs QEMU with the virtio-mmio GUI + input devices, with a TCG fallback if the HVF entitlement is absent (mirror the existing `run-hvf` fallback shape). Core invocation:
```
qemu-system-aarch64 -M virt -accel hvf -cpu host -smp 1 -m $(QEMU_MEM) \
  -device virtio-gpu-device,max_outputs=2 \
  -device virtio-keyboard-device -device virtio-tablet-device \
  -display default -kernel $(KERNEL_ELF)
```
(Use `$(STATE_DIR)/fs_key_seed.bin`, creating it with 32 random bytes if absent, exactly like the LLM-real targets.)
- [ ] `make run-hvf-gui` builds and launches (manual visual check).
- [ ] Commit: `feat(make): run-hvf-gui — GUI + input under HVF via virtio-mmio`.

## Task 4: Verify in QEMU + regression

- [ ] **Build matrix:** `--features qemu-hvf,display-virtio-gpu` ✓, `--features display-virtio-gpu` ✓, default ✓.
- [ ] **HVF (or TCG fallback) GUI boot** — headless serial capture: confirm `Found virtio-gpu MMIO device`, reaches `root@DigiCyst ~ %`, and `virtio-input online` (or the device-count line). Drive `vga mode 1024 768` and confirm it returns success; `display status` shows the scanout count.
- [ ] **TCG regression** (`-device virtio-gpu-pci` path / default features): GUI + input still init over PCI (the `#[cfg(not(qemu-hvf))]` fallbacks are present under TCG).
- [ ] **Visual check** (the real proof): in the QEMU window under `run-hvf-gui`, `gui demo` / `gui firewall` render and respond to keyboard/mouse; `max_outputs=2` exposes a second display.
- [ ] Update memory with the result + the boot/verify status.

## Self-review
- Spec coverage: C1→Task1, C2→Task2, C3+C4→Task3, C5 (already wired via `scanout_count`)→verified in Task4. Multi-display + resolution change reuse existing code (no new tasks).
- Risk: unused-symbol warnings under `qemu-hvf` from the gated PCI code — handle by gating the `use`/helpers or a minimal `#[allow]`; the build matrix step catches it.
- QEMU is the verification gate; host tests are thin (cfg-only change).

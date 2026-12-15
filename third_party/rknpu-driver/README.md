# Rockchip RKNPU2 kernel driver — GPL-2.0 reference source

This directory is **vendored reference source**, not built into NexusAI.  The actual port lives at `src/drivers/rknpu/`.

## Provenance

- **Upstream**: `rockchip-linux/kernel develop-6.6` branch, `drivers/rknpu/` directory.
- **Distributed bundle**: `rknpu_driver_0.9.8_20241009.tar.bz2` from `airockchip/rknn-llm/rknpu-driver/`.
- **License**: GPL-2.0 (see SPDX header in each .c / .h file).
- **Version**: 0.9.8 (`DRIVER_MAJOR=0, MINOR=9, PATCHLEVEL=8` in `include/rknpu_drv.h`).
- **Date**: October 2024.

## Why it's tracked

So contributors working on the NexusAI port can diff our Rust modules against the canonical C driver without setting up a separate clone:

| NexusAI (`src/drivers/rknpu/`) | Reference (`third_party/rknpu-driver/drivers/rknpu/`) |
|---|---|
| `regs.rs` — MMIO offset constants | `include/rknpu_ioctl.h` — `RKNPU_OFFSET_*` macros |
| `mem.rs` — DmaBuffer alloc + sync | `rknpu_mem.c` + `rknpu_gem.c` (DRM/GEM stripped) |
| `job.rs` — `submit_and_wait` | `rknpu_job.c::rknpu_job_subcore_commit_pc` |
| `irq.rs` — ISR + WFE completion | `rknpu_drv.c` IRQ path |

See `docs/architecture/rknpu-llm-offload.md` for the architecture-level mapping and the deferred work that hasn't been ported yet (IOMMU, DVFS, multi-core dispatch, SRAM allocation).

## Not built

This directory has no `build.rs` hook and isn't referenced by any Rust source.  Bare-metal `cargo check` ignores it entirely.  It's purely a reading aid.

## Updating

When syncing to a newer Rockchip driver release:
1. Download the new bundle from `airockchip/rknn-llm/rknpu-driver/`.
2. Extract over this directory.
3. Diff each file against the prior version.
4. Mirror any register-offset or submission-sequence changes into `src/drivers/rknpu/`.
5. Re-run `cargo test-host` — the `rknpu_port_tests` module pins `PC_DATA_AMOUNT` math + `INT_RAW_STATUS` decode against the GPL source and will flag protocol drift.

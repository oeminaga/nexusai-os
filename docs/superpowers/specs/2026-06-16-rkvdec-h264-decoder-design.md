# RKVDEC2 H.264 Decoder — Roadmap + Phase 0 Design Spec

**Date:** 2026-06-16
**Status:** Approved design — Phase 0 ready for implementation plan; Phases 1–4 roadmap
**Target:** RK3588 **and RK3588S** (the decoder IS on the 5B — testable on-board, unlike HDMI-RX). Bare-metal, `no_std`, feature `rkvdec`.
**Parent:** the highest-value P3 source for `docs/superpowers/specs/2026-06-15-video-pipeline-roadmap.md`. Output NV12 feeds the HW-verified `rga_rk3588::csc_blit_nv12` → display.

## Goal

Open-source bare-metal H.264 (later H.265) hardware decode on the RK3588 RKVDEC2 ("VDPU381"): compressed bitstream → NV12 frames → RGA CSC→RGB → display/NPU. This spec delivers **Phase 0 (de-risk + bring-up + golden vector)** and records the full roadmap.

## Feasibility: YES — fully open, no closed blob

Verified against primary sources. The complete decode path is open in **two** independent implementations:
- **Mainline Linux** `drivers/media/platform/rockchip/rkvdec/` (GPL-2.0) — explicit RK3588 VDPU381 support: `rkvdec-vdpu381-h264.c`, `rkvdec-vdpu381-regs.h` (register layout), `rkvdec-cabac.c` (CABAC table, derived from the H.264 spec), `rkvdec-rcb.c`, `rkvdec.c`. **Struct-based register image** (fill `repr(C)` structs, memcpy to MMIO in order) — directly portable to Rust.
- **Rockchip MPP** (Apache-2.0) — open H.264/H.265 bitstream parsers (`mpp/codec/dec/h264`) + HAL register builders (`mpp/hal/rkdec/h264d/`).

**No `request_firmware`, no blob, no secret constant** anywhere in the path (contrast the NPU INT4 case). This is a "port two open references" effort.

## Hardware (confirmed from mainline `rk3588-base.dtsi`)

`vdec0: video-codec@fdc38000`, compatible `rockchip,rk3588-vdec`:
- 3 MMIO regions: link/control `0xfdc38000` (0x100), **codec/function `0xfdc38100` (0x500)**, cache `0xfdc38600` (0x100).
- **IRQ** GIC SPI **95**; **power domain** `RK3588_PD_RKVDEC0`; **5 clocks** (`ACLK_RKVDEC0` 800M, `HCLK_RKVDEC0`, `CLK_RKVDEC0_CA` cabac 600M, `CLK_RKVDEC0_CORE` 1000M, `CLK_RKVDEC0_HEVC_CA`); **IOMMU** `vdec0_mmu`; RCB scratch SRAM (`vdec0_sram`, optional — DRAM scratch works).
- (vdec1 @ `0xfdc40000`, IRQ 97, PD_RKVDEC1 — Phase 4 dual-core.)

## Decomposition (each phase its own spec/plan; multi-month overall)

- **Phase 0 — De-risk + bring-up + golden vector (THIS spec).** Testable on the 5B.
- **Phase 1 — Walking skeleton:** no_std bit-reader + NAL/SPS/PPS/I-slice parser → VDPU381 register image → DMA buffers (IOMMU off) → trigger → poll → **one NV12 frame** → verify pixel/CRC vs the golden vector → `csc_blit_nv12` → display. The YES/NO proof.
- **Phase 2 — Real H.264:** CABAC main profile, P-frames, DPB + reference-list construction (port MPP `h264d`), multiple resolutions, IRQ-driven completion, optional IOMMU programming, SRAM RCB.
- **Phase 3 — HEVC** (second parser + `rkvdec-vdpu381-hevc.c` builder + RPS).
- **Phase 4 — dual-core (vdec0+vdec1) / VP9.**

## First codec: H.264 **Constrained Baseline**, single IDR slice
CAVLC (no CABAC needed for the first frame), no B-frames, no references, flat scaling — the minimal SPS/PPS/slice surface; universally encodable (`x264 --profile baseline`).

## Phase 0 — components (this spec's deliverables)

| File | Change | Responsibility |
|------|--------|----------------|
| `src/drivers/cru_rk3588.rs` | add | `power_on_pd_rkvdec0() -> bool` (clone of `power_on_pd_vdpu`: PMU PD_RKVDEC0 on, mem/BIU as needed) + `ungate_reset_rkvdec0()` (the 5 CLKGATE bits + SOFTRST). **Plan pins the exact PMU bit + CON#/bits from `pm-domains.c`/`clk-rk3588.c`** (same method as PD_VDPU — the dt-binding index is NOT the PMU bit). |
| `src/drivers/rkvdec/mod.rs` | create | feature-gated module root + `init()`: bring up the domain/clocks, read the **RKVDEC version register** (in the codec block) and log it → on-board proof of bring-up. |
| `src/drivers/rkvdec/regs.rs` | create | `#[repr(C)]` register-block structs transcribed from mainline `rkvdec-vdpu381-regs.h` (common / codec_params / addr / poc blocks). Host-compilable (pure layout); host-test field offsets/sizes. |
| `src/drivers/mod.rs` | modify | `#[cfg(feature = "rkvdec")] pub mod rkvdec;` |
| `src/main.rs` | modify | call `rkvdec::init()` at boot under `rkvdec`; log version + bring-up status. |
| `Cargo.toml` | modify | add `rkvdec = []` (default off). |
| `tools/rkvdec_golden.py` | create | host tool: encode a tiny H.264 Constrained-Baseline IDR (ffmpeg/x264), emit the bitstream + the expected decoded **NV12** (+ a CRC) as a bundled Rust `const` / asset for Phase 1's verify. |
| `tests/kernel_unit_tests.rs` | modify | host tests for `regs.rs` (struct sizes/offsets) + any pure Phase-0 helper. |

### Phase 0 also pins (documented in this spec / the plan), the 5 unknowns:
1. **IOMMU bypass** — leave `vdec0_mmu` disabled/passthrough and feed **physical** DMA buffers (Phase-1 path); find the SYSMMU enable bit; note Collabora's "reset wipes mappings" footgun.
2. **Bring-up sequence** — power-domain on → ungate 5 clocks → deassert resets → (order from vendor `mpp_rkvdec2.c` + CRU).
3. **Mandatory register subset + completion** — which register words are required for a minimal IDR; **poll the status register (codec block @ ~0x380)** first rather than IRQ 95.
4. **RCB sizing** — port the width/height-derived row/col-cache size table from `rkvdec-rcb.c`.
5. **Golden vector** — the bundled IDR + expected NV12/CRC (the `rkvdec_golden.py` output).

## Testing

- **Host** (`cargo test-host`): `regs.rs` struct layout (sizes/offsets match the VDPU381 blocks); `rkvdec_golden.py` produces a deterministic bitstream + NV12 + CRC.
- **HW (5B, `rkvdec`):** boot logs `rkvdec0: version=0x........, bring-up OK` (or a clear failure) — **real on-board verification** that the power/clock/reset path is correct (the first RKVDEC signal on silicon). Bounded waits; failure → log + skip (no hang).
- Phases 1+ add the actual decode + pixel/CRC verify + RGA→display.

## Risks
- **R-VDEC-1** — PD_RKVDEC0 PMU bit / CON offsets: pin from `pm-domains.c`/`clk-rk3588.c` (the dt-binding enum ≠ PMU bit — the PD_VDPU lesson); bounded waits so a wrong bit → clean "bring-up failed", not a hang.
- **R-VDEC-2** — register-image exactness (Phase 1): "write everything, in order, including defaults" — a silent wrong field = garbage/hang. Mitigated by transcribing mainline `repr(C)` verbatim.
- **R-VDEC-3** — IOMMU/DMA addressing (Phase 1): bypass + physical buffers first.

## Out of scope (Phase 0)
The actual decode, the bitstream parser, CABAC use, DPB/references, HEVC/VP9, dual-core. Phase 0 = bring-up proof + register/skeleton scaffolding + the golden vector that makes Phase 1 verifiable.

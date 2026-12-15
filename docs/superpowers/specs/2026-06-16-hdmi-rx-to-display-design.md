# HDMI-RX Source → RGA → Display — Design Spec

**Date:** 2026-06-16
**Status:** Approved design — ready for implementation plan
**Target:** Full **RK3588** boards with an HDMI input (Orange Pi 5 / 5 Plus / 5 Ultra). **NOT the RK3588S / Orange Pi 5B** (no HDMI-RX block). Build now, **BOOT-UNVERIFIED until a full-RK3588 board is available** (the 5B can't capture HDMI in).
**Parent:** a P3 source front-end for `docs/superpowers/specs/2026-06-15-video-pipeline-roadmap.md`. Consumes the HW-verified RGA blit/scale path (`2026-06-15-rga2-blit-display-design.md`).

## Goal

Capture an external HDMI input (e.g. an endoscope/scope's HDMI output), scale/convert it via RGA, and show it on the panel — the first real *external* video source through the pipeline. Live loop: capture → RGA scale-convert → display.

## Why this is mostly wiring

The hardware driver already exists: `src/drivers/hdmi_rx_rk3588.rs` is a real MMIO driver (PHY lock, DMA, timing auto-detect) with `init() -> HdmiInputFormat{w,h,..}`, `set_capture_buffer(phys)`, `capture_frame()`, `start_continuous()`, `is_connected()`. The RGA scale/blit path is HW-proven. The work is: a capture→RGA→display glue module, a small RGA source-format extension, and feature wiring.

## Architecture / data flow

```
HDMI input ─▶ hdmi_rx (DMA) ─▶ capture buffer (ARGB8888, src W×H)
                                      │  clean cache
                                      ▼
                          RGA blit + scale + format-convert
                                      │  (src W×H ARGB → dst displayW×displayH XRGB)
                                      ▼
                          inherited VOP framebuffer ─▶ HDMI output ─▶ panel
```
The capture buffer is a `frame_allocator` physical buffer (< 4 GiB). RGA reads it (IOMMU-off physical), scales the captured resolution to the display, converts ARGB→XRGB, writes the FB. Repeat for live.

## Components

| File | Change | Responsibility |
|------|--------|----------------|
| `src/drivers/rga_rk3588.rs` | modify | extend the blit to accept an arbitrary **source pixel format** (today src is hardcoded XBGR8888): add `build_blit_regs_fmt(src_format, ...)` (pure, host-tested) + a `convert_blit(src_phys, src_stride, src_format, src_w, src_h, dst_phys, dst_stride, dst_x, dst_y, dst_w, dst_h)` dispatcher. Existing `blit` delegates with `src_format = RGA2_BLIT_INFO_XBGR8888`. |
| `src/drivers/video_source.rs` | create | `hdmi_rx_show_frame()` (capture one frame → `convert_blit` → FB) and `hdmi_rx_run(frames)` (live loop). Allocates the capture buffer, drives `hdmi_rx`. |
| `src/drivers/hdmi_rx_rk3588.rs` | minimal | confirm/set capture format = ARGB8888; expose detected `(w,h)`. |
| `src/main.rs` / `src/kernel/cli.rs` | modify | a `video hdmi` CLI verb (and/or a boot demo) behind `hdmi-rx`, to capture+display. |
| `Cargo.toml` | modify | ensure `hdmi-rx` feature exists + a board (5-Ultra) enables it; the 5B does NOT. |
| `tests/kernel_unit_tests.rs` | modify | host test for `build_blit_regs_fmt` (src/dst format fields). |

### RGA source-format extension (the one real code change)

RGA's source format is the `SRC_INFO` format[0:3]+swap[4:6] field. To consume an ARGB8888 capture and output XRGB to the FB:
- **src** ARGB8888 = `ABGR8888(0) | RB_SWAP(1<<4)` = `0x10` (memory [B,G,R,A] = u32 0xAARRGGBB).
- **dst** XRGB8888 = `0x11` (the CSC dst value we already use).
- Both describe [B,G,R,*] memory; the blit copies the RGB channels correctly (alpha vs X is the only diff). If src==dst format for a same-format capture, it's a verbatim scale.

`build_blit_regs_fmt` takes `src_format` and `dst_format` params; `build_blit_regs` (1:1/verbatim RGB) keeps its current behavior by delegating with src==dst==XBGR8888. The scale-factor + act + base math is unchanged (reused).

**Risk R-HDMI-1 (resolve on a full-RK3588 board):** the exact `hdmi_rx` ARGB byte order vs our FB — the `src_format`/`dst_format` pairing is the empirical knob (like the CSC R/B order was). Parameterized so it's a constant tweak, not a redesign.

## Error handling
Feature-gated (`hdmi-rx`, default off; 5B unaffected). `hdmi_rx::is_connected()` gate before capture; capture timeout → skip frame; RGA failure → log + skip. No source connected → log "no HDMI input".

## Testing
- **Host** (`cargo test-host`): `build_blit_regs_fmt` — assert `src_info`/`dst_info` carry the requested format+swap and scale fields; the existing `build_blit_regs` tests still pass (delegation unchanged).
- **HW (deferred, full-RK3588 board):** plug an HDMI source into the 5-Ultra, `video hdmi`, confirm the captured image appears scaled on the panel with correct colors. Resolve R-HDMI-1 there.
- **5B:** builds with `hdmi-rx` off are byte-identical; with `hdmi-rx` on it compiles but the path is inert (no HDMI-in hardware) — marked BOOT-UNVERIFIED.

## Risks
- **R-HDMI-1** — ARGB byte order / src-format pairing: empirical, parameterized.
- **R-HDMI-2** — the `hdmi_rx` driver itself is not confirmed silicon-tested; first bring-up on a real board may need its own debugging (PHY lock, timing).
- **R-HDMI-3** — 4 GiB: capture buffer must be < 4 GiB phys for RGA (frame_allocator satisfies on-board).

## Out of scope
HDMI **audio**, **HDCP** input, **YUV/NV12 HDMI capture** (use the CSC path if the capture is YUV — a later variant), resolution hot-switch, and multi-stream. Single ARGB8888 capture → scaled RGB display only.

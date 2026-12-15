# RKVDEC Phase 1a — H.264 IDR Bitstream Parser — Design Spec

**Date:** 2026-06-16
**Status:** Approved design — ready for implementation plan
**Target:** `no_std` (`aarch64-unknown-none`), host-testable on `aarch64-apple-darwin`. Pure code (no MMIO) — first chunk of RKVDEC Phase 1.
**Parent:** Phase 1 of `docs/superpowers/specs/2026-06-16-rkvdec-h264-decoder-design.md`. Feeds the (future) 1b VDPU381 register image.

## Goal

Parse an H.264 **Constrained-Baseline, single-IDR** Annex-B bitstream into a small `ParsedFrame` struct (dimensions + the syntax the hardware register image needs), entirely in `no_std`, and verify it on the host against the golden `idr.h264` (320×240, baseline, CAVLC) we already generate. No board, no MMIO — pure, fully unit-testable.

## Scope (YAGNI)

Constrained-Baseline **IDR only**: CAVLC (no CABAC parsing), no B-frames, no references/DPB, `frame_mbs_only_flag=1` (progressive), no scaling-list parsing (flat). Just enough to drive one intra frame. CABAC tables, P/B slices, references, scaling lists, interlace, and HEVC are explicitly later phases.

## Architecture

One pure module **`src/drivers/rkvdec/h264.rs`** (no `crate::` MMIO refs), `#[path]`-included by the host test harness — same split pattern as `rga_rk3588.rs`'s pure section. Layers, each independently testable:

1. **`BitReader<'a>`** — MSB-first bit reader over `&[u8]`:
   - `u(n) -> u32` (n ≤ 32), `flag() -> bool`, `ue() -> u32` (Exp-Golomb unsigned), `se() -> i32` (signed), `byte_aligned()`, `bits_left()`.
   - Every read is bounded; reading past the end returns `0`/`None` via an internal error flag (no panic, no overrun). A `had_error()` accessor lets parsers bail.

2. **NAL layer** — `nal_units(annexb: &[u8])` yields `NalUnit { nal_ref_idc: u8, nal_unit_type: u8, rbsp: &[u8] }`:
   - Scan for Annex-B start codes (`00 00 01`, with leading `00 00 00 01` tolerated).
   - **Strip emulation-prevention**: copy the NAL payload into a caller-provided scratch buffer, replacing `00 00 03` → `00 00` (the `03` after two zero bytes removed). RBSP points into that scratch. (No alloc — caller passes a `&mut [u8]` scratch sized to the bitstream.)
   - `nal_unit_type`: 7 = SPS, 8 = PPS, 5 = IDR slice.

3. **Syntax structs + parsers:**
   - **`Sps`**: `profile_idc: u8`, `level_idc: u8`, `seq_parameter_set_id: u32`, `chroma_format_idc: u32` (default 1 = 4:2:0 when profile implies), `log2_max_frame_num: u32`, `pic_order_cnt_type: u32`, `max_num_ref_frames: u32`, `pic_width_in_mbs: u32`, `pic_height_in_map_units: u32`, `frame_mbs_only_flag: bool`, crop `{left,right,top,bottom}: u32`, derived `width: u32`, `height: u32`.
     - `width = pic_width_in_mbs*16 - crop_x*(left+right)`, `height = (2-frame_mbs_only)*pic_height_in_map_units*16 - crop_y*(top+bottom)` with chroma-based crop units (4:2:0 → crop_x=2, crop_y=2).
     - For baseline (`profile_idc` in {66,77,88} or constrained), `chroma_format_idc` is NOT in the SPS → default 1; the high-profile `scaling_matrix`/`bit_depth` branch is skipped.
   - **`Pps`**: `pic_parameter_set_id: u32`, `seq_parameter_set_id: u32`, `entropy_coding_mode_flag: bool` (false=CAVLC), `num_ref_idx_l0_default: u32`, `num_ref_idx_l1_default: u32`.
   - **`SliceHeader`**: `first_mb_in_slice: u32`, `slice_type: u32` (I = 2 or 7), `pic_parameter_set_id: u32`, `frame_num: u32`, `idr_pic_id: u32` (present for IDR).

4. **Top-level `parse(annexb: &[u8], scratch: &mut [u8]) -> Option<ParsedFrame>`** — walks NALs, stores the first SPS + PPS, parses the IDR slice header against them, returns:
   ```rust
   pub struct ParsedFrame {
       pub sps: Sps,
       pub pps: Pps,
       pub slice: SliceHeader,
       pub width: u32,
       pub height: u32,
       pub is_idr: bool,
       pub is_cavlc: bool,
   }
   ```
   Returns `None` if SPS/PPS/IDR-slice are missing, CABAC is signalled (out of scope), or any read errors.

## Data flow
```
Annex-B bytes ──▶ nal_units (start-code split + emulation-prevention strip into scratch)
   ├─ type 7 ─▶ parse_sps  ─▶ Sps  (+ derived width/height)
   ├─ type 8 ─▶ parse_pps  ─▶ Pps
   └─ type 5 ─▶ parse_slice_header(&sps,&pps) ─▶ SliceHeader
                                   └─▶ ParsedFrame
```

## Testing (host, no board)

- Commit the golden frame as a fixture: **`tests/fixtures/rkvdec/idr.h264`** (the 5350-byte `tools/rkvdec_golden.py` output), `include_bytes!`-ed.
- **Parser integration test**: parse the fixture → assert `width==320`, `height==240`, `profile_idc==66`, `is_cavlc==true`, `slice.slice_type` is I (2 or 7), `is_idr==true`, `sps.frame_mbs_only_flag==true`.
- **Unit tests**: `BitReader::ue` on known Exp-Golomb codes (`1`→0, `010`→1, `011`→2, `00100`→3); `se` mapping (0→0,1→1,2→-1,3→2…); emulation-prevention strip (`00 00 03 00` → `00 00 00`).
- All run under `cargo test-host`.

## Error handling

No panics, no allocation, no overruns: `BitReader` clamps + flags errors; `parse` returns `None` on malformed/out-of-scope input. This code will later run on bitstreams from storage/network, so robustness is required from the start.

## Out of scope (later phases)
CABAC parsing (2), P/B slices + references/DPB (2), scaling-list/high-profile SPS, POC types 1/2 detail beyond what an IDR needs, interlace/MBAFF, multiple slices per frame, HEVC (Phase 3). The register image (1b), DMA/IOMMU/decode (1c), and integration/verify+display (1d) are separate specs.

## Risks
- **R-PARSE-1** — SPS/PPS field order must match the H.264 spec exactly (a wrong `ue`/`flag` order corrupts everything downstream). Mitigation: cross-check against the spec + MPP `h264d` parser; the golden-fixture test catches gross errors (width/height/profile must come out right).
- **R-PARSE-2** — emulation-prevention edge cases (sequences spanning reads). Mitigation: strip once up front into scratch, then parse the clean RBSP; unit-tested.

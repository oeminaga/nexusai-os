# RKVDEC Phase 1b — VDPU381 H.264 IDR Register Image + DMA Priv-Table — Design Spec

**Date:** 2026-06-16
**Status:** Approved design — ready for implementation plan
**Target:** `no_std` (`aarch64-unknown-none`), host-testable on `aarch64-apple-darwin`. Builds the hardware control structures for one H.264 Constrained-Baseline IDR; consumed by 1c (DMA + decode).
**Parent:** Phase 1 of `docs/superpowers/specs/2026-06-16-rkvdec-h264-decoder-design.md`. Consumes 1a's `ParsedFrame` (`src/drivers/rkvdec/h264.rs`).

## Goal

Define, in Rust, the exact data the RKVDEC2 (VDPU381) hardware consumes to decode one IDR, and fill its **syntax-derived** parts from 1a's `ParsedFrame`. Host-testable for layout + values; no board (the actual decode/submit is 1c).

## Critical architecture: state lives in TWO places (mainline `rkvdec-vdpu381-*`)

1. **5 MMIO register blocks** — `#[repr(C, packed)]` structs `memcpy`'d (ascending 32-bit writes) to fixed offsets in the RKVDEC register window, then a single `DEC_E` strobe:

   | Block | Reg base | Byte offset | Size (u32) |
   |---|---|---|---|
   | `common` | reg008 | **0x020** | 25 |
   | `h264_params` (codec) | reg064 | **0x100** | 49 |
   | `common_addr` | reg128 | **0x200** | 15 |
   | `h26x_addr` (codec addr) | reg160 | **0x280** | 40 |
   | `poc_highbit` | reg200 | **0x320** | 5 |

2. **A DMA "priv table"** (a separate DRAM buffer) pointed to by `reg161_pps_base`, holding: the **`rkvdec_sps`/`rkvdec_pps` bitfield structs** (32 B per param-set entry, indexed by pps_id), the **CABAC table** (`[4][464][2]` = **3712 B**, copied unconditionally — even for CAVLC), the **scaling list**, and the **RPS**. *Most H.264 syntax (pic_width/height_in_mbs, chroma_format_idc, bit_depth, log2_max_frame_num, pic_order_cnt_type, entropy_coding_mode) is read by the hardware via DMA from this struct — NOT from MMIO registers.* (`rkvdec-vdpu381-h264.c:18-65`, `assemble_hw_pps`.)

> Consequence: 1a's parsed SPS/PPS fields map mostly into the **DMA priv-table** struct; only geometry strides + a few flags are MMIO register fields.

## Components (this chunk = layout + syntax fill; addresses = 1c)

`src/drivers/rkvdec/vdpu381.rs`:
- **`#[repr(C, packed)]` register-block structs** transcribed **verbatim** from mainline `rkvdec-vdpu381-regs.h` (the bit positions + reserved gaps matter — must be copied field-by-field, not summarized). At minimum the fields the minimal IDR set touches (below); the rest zero-initialised.
- **`#[repr(C, packed)]` `RkvdecSps` / `RkvdecPps`** transcribed verbatim from `rkvdec-vdpu381-h264.c:18-65`.
- **`build_idr_image(parsed: &ParsedFrame, geom: &FrameGeom) -> Vdpu381Image`** — fills the **syntax-derived** fields; leaves address fields zero (1c fills them). `FrameGeom { bytesperline, height_px }` (aligned pixel geometry).
  - Register fields set (mainline `rkvdec-vdpu381-h264.c`): `common.reg009 dec_mode=1 (H264)`; `reg011` clkgate_e/timeout_e/buf_empty_en/pix_range_det_e (NOT dec_irq_dis); `reg012 scanlist_addr_valid_en`; `reg013 cur_pic_is_idr=1`; `reg016 stream_len=payload_bytes`; `reg017 slice_num=0x3fff`; `reg018/019 y/uv_hor_virstride=bytesperline/16`; `reg020 y_virstride=bytesperline*height/16`; `reg026 block_gating`; `reg032 timeout=0xefffff`.
  - DMA priv SPS/PPS fields: `sps.pic_width_in_mbs`, `pic_height_in_mbs`, `profile_idc`, `chroma_format_idc=1`, `bit_depth_luma/chroma_minus8=0`, `frame_mbs_only_flag`, `log2_max_frame_num_minus4`, `pic_order_cnt_type` (+ lsb), `pps.entropy_coding_mode_flag=0` (CAVLC), qp/deblock defaults.
- **CABAC table** — `pub const RKVDEC_H264_CABAC_TABLE: [u8; 3712]` transcribed from mainline `rkvdec-cabac.c` (or generated from the H.264 spec Table 9-12…9-33). Copied into the priv table in 1c.
- **RCB sizes** — `rcb_sizes(w_px, h_px) -> [usize; 10]` per `rkvdec-rcb.c` multipliers: `[6w, 1w, 1h, 3w, 6w, 3h, 22w, 6w, 11w, 67h]`. (1c allocates these DRAM scratch buffers.)
- **Constants:** `DEC_E_OFFSET=0x028` (write `1` to start), `STA_INT_OFFSET=0x380` (bit2=DEC_RDY success, bit4=error, bit5=timeout, bit9=softreset).

## Data flow (full Phase 1, for context)
```
ParsedFrame (1a) ─▶ build_idr_image ─▶ Vdpu381Image{regs[5 blocks], priv{sps,pps,cabac,scaling,rps}}
                                              │  (1c) fill addresses: rlc(input), decout(NV12 out),
                                              │       rcb[0..9], colmv, ref[*]=decout, reg161=priv
                                              ▼
                                      memcpy 5 blocks (ascending) ─▶ DEC_E=1 ─▶ poll STA_INT bit2
                                              ▼
                                      NV12 frame ─▶ csc_blit_nv12 ─▶ display (1d)
```

## Testing (host, no board)
- **Layout tests:** `assert_eq!(size_of::<RegCommon>(), 100)` (25 u32), `size_of::<RkvdecSps>()+size_of::<RkvdecPps>() == 32` per entry, offsets of `reg013/reg016/reg018` within the common block match the mainline word indices.
- **Syntax-fill test:** `build_idr_image(golden_parsed, geom)` → assert `common.reg009==1`, `reg013.cur_pic_is_idr==1`, `reg016==payload_len`, `reg018==bytesperline/16`, `reg020==bytesperline*height/16`; `priv.sps.pic_width_in_mbs==20` (320/16), `pic_height_in_mbs==15` (240/16), `pps.entropy_coding_mode_flag==0`. (Golden = 1a's `ParsedFrame` for `idr.h264`.)
- **RCB test:** `rcb_sizes(320,240) == [1920,320,240,960,1920,720,7040,1920,3520,16080]`.
- **CABAC table test:** length == 3712 and a couple of known entries.

## Error handling
Pure data assembly — no panics; `build_idr_image` is total over a valid `ParsedFrame`. Validation that the frame is in-scope (baseline/CAVLC/IDR) already happened in 1a (`parse` returns `None` otherwise).

## Risks
- **R-1B-1 (exact bitfield layout) — must transcribe VERBATIM** from `rkvdec-vdpu381-regs.h` + `rkvdec-vdpu381-h264.c:18-65`; reserved gaps + bit positions are load-bearing (a wrong bit = garbage/hang at 1c). The implementation step fetches the headers and copies field-by-field — NOT from the research summary. The layout host-tests (struct sizes/offsets) catch gross errors.
- **R-1B-2 (stride `/16` semantics)** — `reg018/019/020 = bytes/16`; literal in source but verify against a decoded frame at 1c.
- **R-1B-3 (board-only correctness)** — host tests prove the *transcription matches mainline*, not that the image decodes; true validation is 1c (DEC_E → STA_INT bit2 + CRC vs golden NV12 `0x58657d78`).

## Out of scope (1c / later)
DMA buffer allocation (RCB, output NV12+colmv, priv table), filling the address registers, the CABAC-table memcpy into the priv buffer, IOMMU-bypass, `DEC_E` strobe + completion poll, and the NV12→display hand-off — all **1c/1d**. P-frames/references/CABAC parsing — Phase 2. The full (non-minimal) register image — added only if the minimal set garbages at 1c.

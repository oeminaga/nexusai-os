# HANDOFF — RK3588 Video Acceleration (resume point, 2026-06-16)

Single entry point to resume cold. Working tree is **clean**; everything below is committed on `main`. Board = **Orange Pi 5B (RK3588S)**; user runs their own UART monitor on `/dev/cu.usbserial-0001` and flashes (sudo). Work on `main`, no branches; targeted `git commit --only <file>`; `rustfmt --edition 2021` before commit (pre-commit hook enforces fmt + `cargo check --no-default-features`).

## Mission
Hardware video pipeline on RK3588: **decode (RKVDEC2) → RGA (CSC/scale) → display (VOP2) / NPU**, zero-copy. Driven by heavy video + per-frame on-device AI (endoscopic/ambient). See `docs/superpowers/specs/2026-06-15-video-pipeline-roadmap.md`.

## Status (commits)
**HW-VERIFIED on the 5B:**
- RGA2 2D engine: fill (gated off — color-fill miscalibrated), **blit/scale/CSC NV12→RGB** working, correct colors. `src/drivers/rga_rk3588.rs` (feature `rga-2d`). Self-checks at boot.
- SD load **2×** (`CLKDIV_DATA=1`, 2849 KB/s). `boot/rk3588-skeleton/src/sdmmc.rs`.
- RKVDEC2 **Phase 0** bring-up: `rkvdec0: bring-up OK, hw-id=0x…FEDCBA98`. `src/drivers/rkvdec/{mod,regs}.rs` + `cru_rk3588::power_on_pd_rkvdec0/reset_rkvdec0` (feature `rkvdec`).
- RKVDEC2 **Phase 1c FULL DECODE** ✅ (2026-06-17): `decode_golden_idr` decodes the bundled 320×240 baseline IDR end-to-end — `STA_INT=0x104` (bit2 DEC_RDY; ERROR/TIMEOUT clear; bit8 benign) and **NV12 CRC = `0x58657d78` bit-exact vs golden**. `rkvdec0: decode: PASS - first HW-decoded frame!`. Whole-stream input + raster NV12 both correct (no fallback). `src/drivers/rkvdec/mod.rs::decode_golden_idr`, commit `20c940b` (now HW-VERIFIED).

**HOST-VERIFIED (no board):** all in `cargo test-host` (20 rkvdec + RGA tests, 903 total):
- H.264 IDR parser (Phase 1a, extended + hardened by 1c-host): `src/drivers/rkvdec/h264.rs` → `ParsedFrame`. Parses golden `tests/fixtures/rkvdec/idr.h264` (320×240 baseline CAVLC IDR); full SPS/PPS field capture + `BitReader::more_rbsp_data()`. Malformed-input hardened (`6bef65a`): `ue()` leading-zero guard `>=31` (no `1u32<<32` UB); NAL split trims 4-byte-start-code zero_byte padding.
- VDPU381 register image + DMA priv-table SPS/PPS packer (Phase 1b): `src/drivers/rkvdec/vdpu381.rs` — `build_idr_image`, `build_priv_sps/pps/sps_pps`, `rcb_sizes`. **Verified against a compiled C reference** of the verbatim mainline structs.
- Priv-table host-side (Phase 1c host, commit `04c64da`): `cabac.rs` `RKVDEC_H264_CABAC_TABLE[3712]`; `vdpu381::{map_priv, assemble_priv_table, priv_addrs}` + `PRIV_*` layout consts (offsets verified vs a compiled C reference; `PRIV_TABLE_BYTES=16992`).
- Address-block builders + buffer planner (Phase 1c host, commit `6f600e5`): `vdpu381::{build_common_addr_block, build_h26x_addr_block_idr, decode_output_layout}` + `H26X_*_WORD` consts. **Fixed a latent bug: `H26X_ADDR_WORDS` is 38, not 40** — `ref_base`/`colmv_base` are `[16]`, so field word offsets drift (scanlist@20, colmv@21–36, cabactbl@37). All verified vs the compiled `rkvdec_vdpu381_regs_h26x_addr` struct.
- **Transcription audit done** (adversarial Rust-vs-mainline workflow): 6 surfaces (register bits, priv SPS/PPS packing, priv-table layout, address blocks, buffer planner/RCB, CABAC) verified byte-for-byte CLEAN; the 2 parser findings above were the only deviations, now fixed.

**BUILT, BOOT-UNVERIFIED (needs full-RK3588 board, no HDMI-in on 5B):**
- HDMI-RX → RGA → display: `src/drivers/video_source.rs` + `rga_rk3588::convert_blit` (feature `all(hdmi-rx, rga-2d)`).

## CRITICAL PATH — first decoded frame ✅ ACHIEVED (2026-06-17)
**ALL of 1–6 DONE and HW-VERIFIED on the 5B** (NV12 CRC `0x58657d78` bit-exact). Host 1–3 `04c64da`, builders/planner `6f600e5`, parser hardening `6bef65a`, decode path `20c940b`. **Next = 1d** (NV12 → `csc_blit_nv12` → panel; CSC already HW-verified) → then Phase 2 (IRQ-driven sync, zero-copy ring, P-frames/refs/CABAC/HEVC).
1. ✅ **CABAC table** — `src/drivers/rkvdec/cabac.rs` `RKVDEC_H264_CABAC_TABLE: [i8; 4*464*2]`, generated from a host C dump of mainline `rkvdec-cabac.c` (H.264 §9.3.1.1 Tables 9-12…9-33), flat `s8[4][464][2]` index `model*928+ctx*2+k`. Spot-checked vs spec.
2. ✅ **`ParsedFrame → PrivSps/PrivPps` mapping** (`vdpu381::map_priv`, mirrors mainline `assemble_hw_pps`) + **`h264.rs` extended** — full PPS parse (`pic_init_qp/qs_minus26`, `chroma_qp_index_offset`, `num_ref_idx_*`, deblock/constrained-intra/redundant/`transform_8x8`/scaling flags, `second_chroma_qp`) gated by new `BitReader::more_rbsp_data()`; extended SPS (constraint_set3/bit-depth/poc-lsb/mb_adaptive/direct_8x8). FMO + pic-scaling-matrix → `None`.
3. ✅ **Priv-table assembly** — layout consts **verified vs a compiled C reference**: offsets `cabac=0, scaling_list=3712, param_set=4320, rps=16608`, `PRIV_TABLE_BYTES=16992`, entry stride 48. `vdpu381::assemble_priv_table(buf, priv_phys, &sps, &pps)` fills CABAC ++ zeroed scaling-list ++ `param_set[pps_id]` (patches `scaling_list_address=priv_phys+3712`) ++ zeroed RPS. `vdpu381::priv_addrs(priv_phys)` → `{pps_base(reg161), rps_base(reg163), scanlist_addr(reg181), cabac_base(reg199)}`.
4. **DMA buffers (board):** input bitstream; the **decode output** (NV12 + colmv tail) sized by `vdpu381::decode_output_layout(w,h)` → `{nv12_size, colmv_offset(==nv12_size), colmv_size, total_size}` (alloc `total_size`); the **10 RCB** scratch (`vdpu381::rcb_sizes()`); the priv table (`vdpu381::PRIV_TABLE_BYTES` = 16992 B). All **< 4 GiB phys**, 4K-aligned. Use `frame_allocator::PAGE_FRAMES.alloc_frames`. Build the priv table with `vdpu381::assemble_priv_table`.
5. **Fill address registers** — call `vdpu381::build_common_addr_block(input, decout, colmv_offset, &rcb)` (→ `common_addr` block @0x200) and `vdpu381::build_h26x_addr_block_idr(&priv_addrs(priv_phys), decout, colmv_offset)` (→ `h26x_addr` block @0x280). Both encode the verified field word offsets + IDR fill semantics. **IOMMU-bypass** (vdec0_mmu @0xFDC38700 left off → physical addrs).
6. ✅ **Submit + verify** — `decode_golden_idr` (mod.rs): writes the 5 blocks (`build_idr_image` common + `build_common_addr_block` + `build_h26x_addr_block_idr`, ascending; `h26x_addr` is **38 words**) to `FUNCTION_BASE` 0xFDC38100 → `DC CIVAC` clean → strobe `DEC_E` (0x028=1) → poll `STA_INT` (0x380) bit2 → invalidate + `crypto::crc32` (=IEEE/zlib) the NV12 vs `0x58657d78`. **HW-VERIFIED PASS.** IOMMU left off (physical DMA). Golden regen: `python3 tools/rkvdec_golden.py`.
- **1d (NEXT):** `csc_blit_nv12(NV12 → XRGB FB)` → panel (the CSC path is already HW-verified). The decode output is raster NV12 at `decout_phys`, `nv12_size` = 115200 B for 320×240.

## Key references (read these to resume)
- **Specs:** `docs/superpowers/specs/2026-06-16-rkvdec-{h264-decoder,vdpu381-register-image,h264-parser}-design.md`, `2026-06-16-hdmi-rx-to-display-design.md`, `2026-06-15-{rga2-fill-accelerator,video-pipeline-roadmap}-design.md`.
- **Plans:** `docs/superpowers/plans/2026-06-16-rkvdec-{phase0,h264-parser}.md`, `2026-06-16-hdmi-rx-to-display.md`, `2026-06-15-rga2-blit-display.md`.
- **Memory (~/.claude):** `graphics_video_accel_roadmap_2026_06_15.md` (master roadmap + HW status), `rkvdec_vdpu381_verbatim_structs_2026_06_16.md` (verbatim SPS/PPS + addr structs + register bit corrections — DO NOT re-fetch), `nexusai_our_boot_on_5b_2026_06_15.md` (boot chain).

## Gotchas / methods that worked
- **C-reference method for bitfield layout:** to get a `__packed` C-bitfield byte layout exactly right, compile the verbatim structs on the host (`cc`), dump golden bytes, make the Rust packer match. Do NOT hand-calc `__packed` packing.
- **Verbatim-fetch before transcribing registers:** caught 2 silent bit-bugs (`pix_range_det_e`/`cur_pic_is_idr` = bit24, not the summary's 26/22). Always verify register bit positions verbatim.
- **Flash:** the SD card **re-enumerates its disk number** (disk28→disk27…); the auto-classifier blocks agent-inferred disk targets and `sudo` needs cached creds — so the **user runs the flash**. To avoid the user's parallel `.state` rebuild clobbering the image, build to a distinct name (e.g. `nexusai-5b-rkvdec.img`).
- **Build a feature-on image:** temporarily append the feature to the `image-orangepi-5b` recipe's `kernel-bin BOARD_FEATURE=` line (**Makefile ~4387**, the *effective* target — there are two `image-orangepi-5b:` rules; 4376 wins), `make image-orangepi-5b`, then revert. Self-identify boots by enabling `rga-2d,rkvdec` together.
- Features default OFF; the 5B normal boot is unaffected. RKVDEC is on RK3588S (testable); HDMI-RX is not.

## Wider roadmap (after first frame)
P2 IRQ-driven frame sync; zero-copy buffer pool/ring; RKVDEC Phase 2 (P-frames/refs/CABAC/HEVC); NPU-vision sink (no image-inference path yet — big); RKISP camera; RKVENC; HDMI-RX board verify; RGA color-fill calibration; bigger SD lever; RK3588 system counter. (Details in the roadmap memory.)

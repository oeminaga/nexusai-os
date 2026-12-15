# RK3588 EDID-driven native 4K60 display — Design

**Date:** 2026-06-14
**Board:** Orange Pi 5B (RK3588S), sink = Samsung U32R59 (native 3840×2160@60, 594 MHz pixel clock)
**Component:** `boot/rk3588-skeleton/src/main.rs` (the full-control bare-metal boot, Sub-project 3)
**Depends on:** EDID reader (HW-confirmed working 2026-06-14, see memory `hdmi-edid-pinmux-2026-06-14`)

---

## Goal

Drive the monitor at its **EDID preferred mode** (native 3840×2160 @ 60 Hz, 594 MHz TMDS) by making every display block read its geometry/timing/clock from the parsed EDID DTD instead of the current hardcoded `1920×2160 @ 277.25 MHz`. This simultaneously fixes the long-standing "shear" — which is a geometry/stride mismatch (VOP2 scanning a 1920-wide window/timing into a 3840-native sink), not a true stride-register bug.

Acceptance: clean, correctly-aligned color bars at native 3840×2160 on the monitor, no shear/wobble; serial log shows the EDID-derived timing driving the PHY/VOP2/TX, PHY locked at 594 MHz, and SCDC scrambling negotiated.

---

## Problem statement / current state

- The skeleton hardcodes `1920×2160 @ 277.25 MHz` everywhere: `paint_bars(.., 1920, 2160)`, `vop2::setup_hdmi_window(.., 1920, 2160)`, the VOP2 POST timing block, and `hdptx::write_ropll_277250()`. There is **no 594 MHz path**.
- `1920×2160` is half the real 3840-wide panel — the prior "native 1920×2160" belief (memory `hdmi_monitor_2160_native_root_cause`) was a misdiagnosis; the live EDID says `3840×2160 @ 594 MHz`.
- Stride is internally self-consistent today (`region0_vir = width`, paint pitch = `width*4`); the visible defect is the **resolution/geometry mismatch**, which this design removes by making one width (the DTD `hact`) flow through every block.

594 MHz > the 340 MHz HDMI-1.4 ceiling, so native 4K60 additionally requires HDMI-2.0 **scrambling + SCDC** and the PHY **HIGHBR** lane sequence.

---

## Architecture — one source of truth

Parse the preferred DTD once into a `DisplayMode`; every block reads from it.

```
EDID blk0 ─► edid::preferred_mode() ─► DisplayMode {
                hact, vact,
                htotal, hs_start, hs_end,
                vtotal, vs_start, vs_end,
                hsync_pos, vsync_pos,
                pixclk_khz }                       (stride_bytes = hact*4)
   ├─► framebuffer:  paint_bars(fb, hact, vact); line pitch = hact*4
   ├─► VOP2:         POST dsp_htotal/hact/vtotal/vact + pre_scan from DTD;
   │                 ESmart vir=hact, act/dsp_info=(vact-1)<<16|(hact-1);
   │                 dclk = pixclk_khz             ← the geometry/stride fix
   └─► PHY + TX:     ROPLL selected by rate (594 MHz table entry);
                     HIGHBR lntop seq when pixclk_khz>340000;
                     dw-hdmi SCRAMB_CONFIG0=1; SCDC(0x54): 1/40 + scramble on;
                     AVI VIC 97 (3840×2160@60)
```

If the PHY fails to lock at 594 MHz, the design degrades cleanly: the EDID-driven geometry + stride path is independent and already validated at ≤340 MHz; only the rate/scrambling/SCDC tail is at risk.

---

## Components (all in `boot/rk3588-skeleton/src/main.rs`)

### 1. `edid::preferred_mode() -> Option<DisplayMode>`
Full DTD parse (port the kernel `dw_hdmi_qp_rk3588::edid_preferred_dtd` logic): pixel clock (×10 kHz), hact/hblank/hfp/hsw, vact/vblank/vfp/vsw, and sync polarities from the features byte (offset 17, digital-separate bits[4:3]==0b11 → bit2=vsync, bit1=hsync). Derive `htotal=hact+hblank`, `hs_start=hact+hfp`, `hs_end=hs_start+hsw`, same for vertical. Replaces the inline px/hact/vact snippet in `dump()`. Returns `None` on bad header / monitor descriptor (pclk==0).

### 2. VOP2 timing computed from `DisplayMode`
Recompute the POST timing registers (`dsp_htotal_hs_end`, `dsp_hact_st_end`, `dsp_vtotal_vs_end`, `dsp_vact_st_end`, `pre_scan_*`) — **keep the exact register encodings already in the hardcoded block**, but feed them values derived from the DTD (`hact`, `htotal`, `hs_start`, `hs_end`, and vertical equivalents) instead of the literal 1920/2160/277 constants. Log each computed register value for verification against the DTD.
- `clk_ctrl`: keep 2-px/cycle since the 594 MHz core exceeds the single-pixel rate.
- polarity (`dsp_inface_pol` / VO1_GRF) driven from `hsync_pos`/`vsync_pos`.
- ESmart window: `vir=hact`, `act_info=dsp_info=(vact-1)<<16|(hact-1)` — **the stride fix is that `hact` (3840) is the single width used by paint pitch, `vir`, and `act`.**

### 3. PHY: rate-selected ROPLL
Generalize the 277.25-only path. Add the 594 MHz `ropll_config` (from `linux-hdptx.c:438`):
`rate=594000000, mdiv=124, mdiv_afc=124, pdiv=1, refdiv=1, sdiv=0, sdm_en=1, sdm_deno=62, sdm_num_sign=1, sdm_num=16, sdc_n=5, sdc_num=0, sdc_deno=1`
(Note 594 = 297 with `sdiv=0`; same CMN register mapping the existing `write_ropll_277250` uses, different field values.) Select config by `pixclk_khz`.

### 4. PHY: HIGHBR lane sequence
When `pixclk_khz > 340000`, use `rk_hdptx_tmds_lntop_highbr_seq` instead of the low-BR seq:
`LNTOP_REG(0x201)=0x00, (0x202)=0x00, (0x203)=0x0f, (0x204)=0xff, (0x205)=0xff` (`linux-hdptx.c:701`). The skeleton currently writes the low-BR variant unconditionally — make it rate-conditional.

### 5. dclk
Set VOP2 dclk (`set_dclk_from_phy`) to the DTD pixel clock; the PHY supplies the TMDS clock and the VOP core runs at pixclk with 2-px/cycle.

### 6. dw-hdmi-qp scrambling + SCDC
- `SCRAMB_CONFIG0 (0x0960) = 1`.
- Add SCDC write over the (now working) I2C master to sink slave **0x54**: source version = 1, then `SCDC_TMDS_CONFIG (0x20) = 0x03` (bit0 Scrambling_Enable, bit1 TMDS_Bit_Clock_Ratio=1/40). Port `scdc_read`/`scdc_write` from the kernel `dw_hdmi_qp_rk3588`. Gate on `pixclk_khz > 340000`.

### 7. AVI infoframe
Set VIC **97** (3840×2160@60) in the AVI (currently VIC 16). Picture aspect 16:9.

### 8. Cleanup
Remove the redundant post-PHY EDID retry + `diag()` block (kept only for diagnosis; the primary pre-PHY read works). Keep the GPIO4_B6 enable and the pinmux/unmask (the working EDID path). Keep key readbacks for observability.

---

## Data / memory

Framebuffer at `0x2000_0000`, size `3840*2160*4 = 0x01FE_A000` (~33 MB) → ends `~0x221F_A000`. Stack at `0xC000_0000`, code/DDR blob far below — no collision.

---

## Risks & mitigations

1. **594 MHz won't lock / black screen.** HIGHBR lanes + scrambling + SCDC must all agree. Mitigation: incremental bring-up with serial readbacks at each step (PLL_LOCK_DONE, SCDC before/after, SCRAMB_CONFIG0, PKT_EN); the `scdc_force_tmds`-style before/after capture. Budget several reflash iterations.
2. **SCDC NACK** (sink claims no SCDC). Then 594 MHz isn't legal for this sink/cable — fall back and report; re-check EDID HF-VSDB SCDC_Present (parse CEA block 1).
3. **Wrong VOP2 timing math** → shifted/!locked image. Mitigation: log computed `htotal/vtotal/hact/vact` and compare to DTD; cross-check against Armbian's values if needed.
4. **HPD still low** (observed) — non-blocking for output; note and proceed.

---

## Acceptance criteria

1. Serial log: `preferred_mode` prints `3840x2160 @ 594000 kHz`, and the SAME numbers drive VOP2 (`vir=3840`, `act=086f0eff`) and the PHY (ROPLL 594 entry, HIGHBR seq, SCDC 0x03 after).
2. PHY `ROPLL LOCKED` at 594 MHz; `SCRAMB_CONFIG0=1`; SCDC read-back `after=0x03`.
3. Monitor shows **full-screen 3840×2160 color bars, correctly aligned, no shear/wobble.**
4. Cleanup: no spurious `EDID header magic BAD` (retry block removed).

---

## Out of scope

- 4K30/other fallback modes, multi-VP, scaling, AFBC, audio, CEC, HDCP.
- HPD-interrupt-driven hotplug (HPD level still reads low; not required for output).
- Parsing the CEA extension block beyond what SCDC_Present gating needs.

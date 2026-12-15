# RK3588 USB2 PHY Host-Mode Bring-Up — Spec

**Status:** in progress (2026-06-17). Implements plan Appendix A of `2026-06-17-rk3588-usb-hid-keyboard-mouse.md`.

## Problem (confirmed on-silicon, Orange Pi 5B)

The read-only `usb_dwc3::diagnostic()` shows all 4 controllers present; `usb_dwc3::active_probe()` runs DWC3/xHCI `init()` successfully, but every port stays `CCS=0` (no-connect) with a keyboard plugged in. Decode: ports sit at PORTSC `0x2A0` (PP=1, PLS=5 RxDetect, CCS=0). The skeleton boot does no USB init and DWC3 `init()` only clears the UTMI *suspend* bit — it never configures the RK3588 USB2 PHY (GRF + clock switch). So the PHY never senses the device pull-up.

## Verified register data (deep-research, 3-0 adversarial votes)

Sources: mainline Linux `phy-rockchip-inno-usb2.c`, `rk3588-base.dtsi`/`rk3588-extra.dtsi`, U-Boot rk3588 USB patches (Kwiboo/Collabora), HW-tested on RK3588 Tiger.

### GRF bases (silicon-fixed)
| Block | Base | Serves |
|-------|------|--------|
| usb2phy0_grf | `0xFD5D0000` | usbdrd3 DWC3 OTG0 @ `0xFC000000` (OTG port) |
| usb2phy1_grf | `0xFD5D4000` | usbdrd3 DWC3 OTG1 @ `0xFC400000` (OTG port) |
| usb2phy2_grf | `0xFD5D8000` | EHCI host0 @ `0xFC800000` (host port) |
| usb2phy3_grf | `0xFD5DC000` | EHCI host1 @ `0xFC880000` (host port) |
| USB3OTG_GRF | `0xFD5AC000` | usbdrd3 wrapper (U3 disable / clock mux) |

The `.reg` selectors `0x0000/0x4000/0x8000/0xc000` in the driver are the per-PHY GRF bases above — **not** offsets into one window. Internal field offsets (0x0008/0x000C/0x0080/0x00C0) are added to each distinct base.

### Hiword write convention
`BIT_WRITEABLE_SHIFT = 16`. Every GRF write: `val = (value << bitstart) | (GENMASK(bitend,bitstart) << 16)`. Low 16 = field value, high 16 = per-bit write-enable mask. Omitting the high mask = write silently ignored.

### OTG-port field tuples `{offset, bitend, bitstart, disable, enable}`
- `phy_sus = {0x000C, 11, 11, 0, 1}` — enable=1 → suspend; disable=0 → **active**. To resume: write `(0<<11) | (1<<(11+16))` = `0x0800_0000` to `grf+0x000C`.
- `bvalid_det_en = {0x0080,1,1,0,1}`, `ls_det_en = {0x0080,0,0,0,1}`, `disrise_en = {0x0080,5,5,0,1}`, `disfall_en = {0x0080,6,6,0,1}` — enable all: write `0x63 | (0x63<<16)` = `0x0063_0063` to `grf+0x0080`. Status mirror `0x0084`, clear `0x0088`.
- UTMI status (read-only) `0x00C0`: `utmi_bvalid` bit6, `utmi_avalid` bit7, `utmi_linestate` bits10:9.
- (Host-port variant — u2phy2/u2phy3 — `phy_sus = {0x0008, 2, 2, 0, 1}`; other host detection offsets NOT individually verified.)

### USB2-without-combo-PHY (the key enabler)
A USB2 (HS/FS/LS) device enumerates on the DWC3 OTG port **without** USBDP combo PHY init, IF U3 is disabled and the usb3otg clock source is switched PIPE→UTMI. Verbatim U-Boot write (per controller):
- `writel(0xFFFF0188, 0xFD5AC000 + 0x1C)` — USB3OTG0_CON1
- `writel(0xFFFF0188, 0xFD5AC000 + 0x34)` — USB3OTG1_CON1

## Approach (incremental, instrumented)

New `src/drivers/usb2phy_rk3588.rs`, `pub fn bring_up_otg(uart)`:
1. USB3OTG_GRF clock switch (both OTG controllers) — `0xFFFF0188` to `+0x1C` and `+0x34`.
2. For u2phy0 + u2phy1: clear OTG `phy_sus` (`0x0800_0000` to `grf+0x000C`); enable detection (`0x0063_0063` to `grf+0x0080`).
3. Settle ~5 ms.
4. Read + log UTMI status (`grf+0x00C0`) per PHY: bvalid/avalid/linestate.

Wired in `main.rs` BEFORE `usb_dwc3::diagnostic`/`active_probe`, after CRU clocks. `active_probe` then runs DWC3 `init()` + re-reads PORTSC — win condition is a port going `CONNECTED speed=High`.

GRF/USB3OTG_GRF are always-on syscons → these writes can't hang on a missing clock.

## CRU soft-resets (added — rst-rk3588.c LUT, HIGH confidence)
Sourced from mainline `drivers/clk/rockchip/rst-rk3588.c` (LUT macro `RESET_OFFSET(id, reg, bit)` → byte offset = bank_base + 0x0A00 + reg×4):
| Reset | Bank | Abs addr | Bit | Action |
|-------|------|----------|-----|--------|
| SRST_P_USB2PHY_U3_0_GRF0 (u2phy0 APB) | main CRU 0xFD7C0000 | `0xFD7C0B20` (CON72) | 8 | deassert before GRF write |
| SRST_P_USB2PHY_U3_1_GRF0 (u2phy1 APB) | main CRU | `0xFD7C0B20` | 9 | deassert before GRF write |
| SRST_OTGPHY_U3_0 (u2phy0 core) | PMU1CRU 0xFD7F0000 | `0xFD7F0A10` (CON04) | 7 | pulse assert→deassert |
| SRST_OTGPHY_U3_1 (u2phy1 core) | PMU1CRU | `0xFD7F0A10` | 8 | pulse assert→deassert |

(u2phy2/u2phy3 host APB = CON72 bits 10/11; core = PMU1 CON04 bits 9/10 — not used yet.) **No `_POR/_OTG/_CON` resets exist on RK3588** (that's the older RK356x scheme); each PHY has exactly these two.

Sequence now implemented in `bring_up_otg`: deassert APB reset → USB3OTG clock switch + GRF phy_sus/detection → pulse PHY-core reset (assert→15µs→deassert) → 5 ms settle → read UTMI.

## USB2-PHY reference clock (PINNED + enabled — clk-rk3588.c L2278, HIGH confidence)
On-silicon test of the GRF+reset build gave `u2phy0 utmi=0x8C0` → **bvalid=1, avalid=1, linestate=0** (analog VBUS sensing works, clocked digital path dead) — pointing at the gated PHY ref clock. Pinned verbatim:
- `CLK_USB2PHY_HDPTXRXPHY_REF` (id 672) — `COMPOSITE(... RK3588_PMU_CLKGATE_CON(4), 7, GFLAGS)`, `CLK_IS_CRITICAL`.
- Gate is in the **PMU CRU** (`0xFD7F0000`), `PMU_CLKGATE_CON(4)` = `4*4 + 0x30000 + 0x800` → abs **`0xFD7F0810`, bit 7**.
- `GFLAGS = HIWORD_MASK | SET_TO_DISABLE` → enable = write `(1<<(7+16))|(0<<7)` = **`0x0080_0000`**.
- Sole USB2PHY clock (no separate 480M gate). Sibling id 673 (USBDP ref) at same reg bit 3 — not needed (combo PHY disabled).

`bring_up_otg` now enables this gate as step 0 (clocks first). If `linestate` becomes non-zero / a port goes `CONNECTED` after this, the bring-up is complete. If `linestate` stays 0 with `bvalid=1`, suspect host VBUS power (GPIO/regulator-gated 5V to the Type-A port) rather than the PHY.

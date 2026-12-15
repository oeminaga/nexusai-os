# RK3588 USB2 Host PHY Bring-up (Phase A) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the RK3588 host USB2 PHY (`u2phy2`/`u2phy3`) bring-up so a device on any Type-A port is sensed (`utmi_ls linestate != 0`), unblocking the blue USB3.0 Type-A keyboard through the existing xHCI `host2` driver.

**Architecture:** All work is in `src/drivers/usb2phy_rk3588.rs::bring_up_host`. The current sequence has three concrete defects (verified against mainline `phy-rockchip-inno-usb2.c`): it reads the wrong UTMI-status register, writes `ls_det_en`/`ls_det_clr` to the wrong offsets, and never runs the rk3588 `phy_tuning` (so SIDDQ stays asserted and the analog block is powered down). We replace the constants and the sequence with reference-exact values. Pure-logic (hiword encoding, linestate decode) is host-tested; the MMIO bring-up is verified on the Orange Pi 5B serial console.

**Tech Stack:** Rust `no_std` bare-metal AArch64; Rockchip RK3588S GRF/CRU MMIO; hiword-masked GRF registers; host test target `aarch64-apple-darwin`.

## Global Constraints

- Build (board): `make image-orangepi-5b` (skeleton recipe at Makefile:4376 — NOT the U-Boot recipe at 2695). Image: `.state/rk3588-boot/nexusai-5b.img`.
- Flash: `make flash-skeleton SKEL_DISK=/dev/rdiskNN SKEL_IMG=.state/rk3588-boot/nexusai-5b.img` (destructive `sudo dd`; confirm the disk).
- Host tests: `cargo test-host` (alias for `cargo test --target aarch64-apple-darwin`). Currently 953 passing — must stay green.
- Bare-metal check: `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
- Work on `main`, commit directly, no feature branches. `cargo fmt` before commit. Do not push unless asked.
- Never guess PHY register bits — every value below is transcribed from mainline `phy-rockchip-inno-usb2.c` (rk3588 `reg=0x8000` HOST `port_cfg`, lines ~2207-2218, and `rk3588_usb2phy_tuning`).
- All GRF registers here are **hiword-masked**: write `(GENMASK(bitend,bitstart) << 16) | (value << bitstart)`; the high half is the per-bit write-enable, so independent writes to the same offset never clobber each other and **no read-modify-write is needed**.

## Reference values (u2phy2 GRF = 0xFD5D8000, u2phy3 GRF = 0xFD5DC000)

| Purpose | GRF offset | Field (data) | Write value (hiword) |
|---|---|---|---|
| clear `phy_sus` (resume) | 0x0008 | bit2 = 0 | `0x0004_0000` |
| deassert **SIDDQ** (power-on analog) | 0x0008 | bit13 = 0 (WE bit29) | `0x2000_0000` |
| suspend cfg (host opmode/termsel) | 0x000C | [20:16] = 0x14 | `0x001F_0014` |
| HS DC voltage level (+5.89%) | 0x0004 | [27:24] = 0x9 | `0x0F00_0900` |
| HS pre-emphasis (2×) | 0x0008 | [20:19] = 0b10 | `0x0018_0010` |
| `ls_det_clr` (clear stale status) | 0x0088 | bit0 = 1 | `0x0001_0001` |
| `ls_det_en` (enable linestate detect) | 0x0080 | bit0 = 1 | `0x0001_0001` |
| `utmi_ls` readback (linestate) | 0x00C0 | [10:9] | read; `linestate = (val >> 9) & 3` |

Driver order: SIDDQ (0x2000_0000) → PHY reset pulse → clear phy_sus (0x0004_0000) → suspend cfg → DC level → pre-emphasis → ls_det_clr → ls_det_en → wait ≥2 ms → read `utmi_ls`.

> **Caveat to verify on HW:** these offsets are the *mainline* layout. The existing working OTG path in this file already uses mainline-style offsets (`utmi` at 0x00C0 `>>9`), so mainline is the right tree for this codebase. The SIDDQ write (0x0008 bit13/WE bit29) is identical in mainline and the vendor 6.6 BSP.

---

## File Structure

- **Modify:** `src/drivers/usb2phy_rk3588.rs`
  - Replace the wrong HOST constants block (`HOST_LS_DET_EN_REG`, `HOST_LS_DET_CLR_REG`, `HOST_UTMI_STATUS`, `HOST_LS_DET_ENABLE`, `HOST_LS_DET_CLR`) and the stale comment block above it.
  - Add SIDDQ + tuning constants and a `const fn hiword`.
  - Rewrite `bring_up_host`'s write sequence and the readback offset.
- **Modify (tests):** `tests/kernel_unit_tests.rs` — add host tests for the hiword encoding and linestate decode (pattern: reimplement the pure logic locally and assert).

---

### Task 1: Host-tested hiword encoder, corrected host constants, and linestate decode

**Files:**
- Modify: `src/drivers/usb2phy_rk3588.rs` (HOST constants region, ~lines 78-106)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces (used by Task 2):
  - `const fn hiword(value: u32, bitstart: u32, bitend: u32) -> u32`
  - `HOST_SIDDQ_DEASSERT: u32 = 0x2000_0000`
  - `HOST_PHY_SUS_RESUME: u32 = 0x0004_0000` (rename of existing `PHY_SUS_RESUME_HOST`)
  - `HOST_SUSPEND_CFG: u32 = 0x001F_0014` at offset `HOST_SUSPEND_CFG_REG = 0x000C`
  - `HOST_HS_DC_LEVEL: u32 = 0x0F00_0900` at offset `HOST_HS_DC_LEVEL_REG = 0x0004`
  - `HOST_PRE_EMPHASIS: u32 = 0x0018_0010` at offset 0x0008
  - `HOST_LS_DET_EN_REG = 0x0080`, `HOST_LS_DET_ENABLE = 0x0001_0001`
  - `HOST_LS_DET_CLR_REG = 0x0088`, `HOST_LS_DET_CLR = 0x0001_0001`
  - `HOST_UTMI_STATUS = 0x00C0`, `fn host_linestate(utmi: u32) -> u32` returning `(utmi >> 9) & 3`

- [ ] **Step 1: Write the failing host test**

In `tests/kernel_unit_tests.rs`, add (reimplementing the pure logic locally, matching the file's existing pattern):

```rust
#[test]
fn rk3588_host_phy_hiword_constants_match_reference() {
    // Local reimplementation of the hiword encoder (mask in [31:16], value in [15:0]).
    const fn hiword(value: u32, bitstart: u32, bitend: u32) -> u32 {
        let mask = if bitend >= 31 { 0xFFFF_FFFF } else { (1u32 << (bitend + 1)) - 1 };
        let mask = mask & !((1u32 << bitstart) - 1); // GENMASK(bitend,bitstart)
        ((mask >> bitstart) << (bitstart + 16)) | (value << bitstart)
    }
    // phy_sus clear: offset 0x0008 bit2 = 0
    assert_eq!(hiword(0, 2, 2), 0x0004_0000);
    // SIDDQ deassert: data bit13 = 0, write-enable bit29
    assert_eq!(hiword(0, 13, 13), 0x2000_0000);
    // suspend cfg: [20:16] = 0x14
    assert_eq!(hiword(0x14, 16, 20), 0x001F_0014);
    // HS DC level: [27:24] = 0x9
    assert_eq!(hiword(0x9, 24, 27), 0x0F00_0900);
    // pre-emphasis: [20:19] = 0b10
    assert_eq!(hiword(0b10, 19, 20), 0x0018_0010);
    // ls_det_en / ls_det_clr: bit0 = 1
    assert_eq!(hiword(1, 0, 0), 0x0001_0001);
}

#[test]
fn rk3588_host_phy_linestate_decode() {
    fn host_linestate(utmi: u32) -> u32 { (utmi >> 9) & 3 }
    assert_eq!(host_linestate(0x0000_0000), 0); // SE0 / no device
    assert_eq!(host_linestate(0x0000_0200), 1); // J/FS (bit9)
    assert_eq!(host_linestate(0x0000_0400), 2); // K/LS (bit10)
    assert_eq!(host_linestate(0x0000_0600), 3);
    // bits outside [10:9] must not leak in
    assert_eq!(host_linestate(0x0000_08C0), 0);
}
```

- [ ] **Step 2: Run tests to verify they fail/pass as new tests**

Run: `cargo test-host rk3588_host_phy`
Expected: both new tests PASS immediately (they validate the constant arithmetic). If `hiword`/decode math is wrong, they FAIL — fix the expected constants to match the table above before proceeding.

- [ ] **Step 3: Add the `const fn hiword` and corrected constants to the driver**

In `src/drivers/usb2phy_rk3588.rs`, delete the stale HOST comment block and the wrong constants (`HOST_LS_DET_EN_REG = 0x0000`, `HOST_LS_DET_CLR_REG = 0x0008`, `HOST_UTMI_STATUS = 0x0010`, `HOST_LS_DET_ENABLE`, `HOST_LS_DET_CLR`), and add:

```rust
/// Rockchip hiword-masked GRF write: data in [15:0], per-bit write-enable in
/// [31:16]. Independent writes to the same register never clobber each other.
const fn hiword(value: u32, bitstart: u32, bitend: u32) -> u32 {
    let full = if bitend >= 31 { 0xFFFF_FFFF } else { (1u32 << (bitend + 1)) - 1 };
    let mask = full & !((1u32 << bitstart) - 1); // GENMASK(bitend, bitstart)
    ((mask >> bitstart) << (bitstart + 16)) | (value << bitstart)
}

// ── inno-usb2 HOST-port regs (rk3588 reg=0x8000 port_cfg + phy_tuning) ───────
// All hiword-masked. Values transcribed from mainline phy-rockchip-inno-usb2.c.
/// Host phy_sus: offset 0x0008 bit2 (clear → PHY active).
const HOST_PHY_SUS: usize = 0x0008;
const HOST_PHY_SUS_RESUME: u32 = hiword(0, 2, 2); // 0x0004_0000
/// Deassert SIDDQ (power on analog block): offset 0x0008 data bit13 = 0.
const HOST_SIDDQ_DEASSERT: u32 = hiword(0, 13, 13); // 0x2000_0000
/// Suspend cfg (host opmode/termsel): offset 0x000C [20:16] = 0x14.
const HOST_SUSPEND_CFG_REG: usize = 0x000C;
const HOST_SUSPEND_CFG: u32 = hiword(0x14, 16, 20); // 0x001F_0014
/// HS DC voltage level +5.89%: offset 0x0004 [27:24] = 0x9.
const HOST_HS_DC_LEVEL_REG: usize = 0x0004;
const HOST_HS_DC_LEVEL: u32 = hiword(0x9, 24, 27); // 0x0F00_0900
/// HS pre-emphasis 2x: offset 0x0008 [20:19] = 0b10.
const HOST_PRE_EMPHASIS: u32 = hiword(0b10, 19, 20); // 0x0018_0010
/// ls_det_en: offset 0x0080 bit0 = 1 (enable linestate/connect detect).
const HOST_LS_DET_EN_REG: usize = 0x0080;
const HOST_LS_DET_ENABLE: u32 = hiword(1, 0, 0); // 0x0001_0001
/// ls_det_clr: offset 0x0088 bit0 = 1 (W1C clear stale status).
const HOST_LS_DET_CLR_REG: usize = 0x0088;
const HOST_LS_DET_CLR: u32 = hiword(1, 0, 0); // 0x0001_0001
/// utmi_ls linestate readback: offset 0x00C0 bits[10:9].
const HOST_UTMI_STATUS: usize = 0x00C0;

#[inline]
fn host_linestate(utmi: u32) -> u32 { (utmi >> 9) & 3 }
```

> If `PHY_SUS_RESUME_HOST` is referenced elsewhere, keep a `const PHY_SUS_RESUME_HOST: u32 = HOST_PHY_SUS_RESUME;` alias or rename the use site in Task 2.

- [ ] **Step 4: Verify the driver compiles for the board target**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b`
Expected: `Finished` with no errors (unused-const warnings are acceptable until Task 2 wires them).

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add src/drivers/usb2phy_rk3588.rs tests/kernel_unit_tests.rs
git commit -m "feat(usb-phy): reference-exact rk3588 host U2 PHY constants + host tests"
```

---

### Task 2: Rewrite `bring_up_host` with the correct ordered sequence

**Files:**
- Modify: `src/drivers/usb2phy_rk3588.rs::bring_up_host` (~lines 221-281)

**Interfaces:**
- Consumes (from Task 1): `hiword`, `HOST_SIDDQ_DEASSERT`, `HOST_PHY_SUS_RESUME`, `HOST_SUSPEND_CFG(_REG)`, `HOST_HS_DC_LEVEL(_REG)`, `HOST_PRE_EMPHASIS`, `HOST_LS_DET_ENABLE`/`_REG`, `HOST_LS_DET_CLR`/`_REG`, `HOST_UTMI_STATUS`, `host_linestate`.
- Produces: corrected `pub fn bring_up_host(uart)` (same signature; no callers change).

- [ ] **Step 1: Replace the write sequence in `bring_up_host`**

Replace the body between the ref-clock/reset-deassert and the readback loop with this ordered sequence (keep the existing `PMU_CLKGATE_CON04` ref-clock enable and the APB reset-deassert that precede it):

```rust
        // 1) phy_tuning: deassert SIDDQ FIRST to power on the analog front-end.
        //    Without this the host PHY is in IDDQ power-down and never senses
        //    linestate (root cause of the all-zero utmi reads). Then pulse the
        //    PHY-core reset (rockchip_usb2phy_reset runs right after SIDDQ-off).
        for grf in [USB2PHY2_GRF, USB2PHY3_GRF] {
            w32(grf + HOST_PHY_SUS, HOST_SIDDQ_DEASSERT); // 0x0008 bit13 -> 0
        }
        cru_reset_assert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY2);
        cru_reset_assert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY3);
        delay_us(15);
        cru_reset_deassert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY2);
        cru_reset_deassert(PMU1CRU_SOFTRST_CON04, PHY_RST_BIT_U2PHY3);
        delay_us(200);

        // 2) Remaining phy_tuning + resume + linestate detect (all hiword writes,
        //    independent — order within this block is not load-bearing).
        for grf in [USB2PHY2_GRF, USB2PHY3_GRF] {
            w32(grf + HOST_PHY_SUS, HOST_PHY_SUS_RESUME);     // clear phy_sus bit2
            w32(grf + HOST_SUSPEND_CFG_REG, HOST_SUSPEND_CFG); // 0x000C [20:16]=0x14
            w32(grf + HOST_HS_DC_LEVEL_REG, HOST_HS_DC_LEVEL); // 0x0004 [27:24]=0x9
            w32(grf + HOST_PHY_SUS, HOST_PRE_EMPHASIS);        // 0x0008 [20:19]=0b10
            w32(grf + HOST_LS_DET_CLR_REG, HOST_LS_DET_CLR);   // clear stale status
            w32(grf + HOST_LS_DET_EN_REG, HOST_LS_DET_ENABLE); // enable detect
        }
```

- [ ] **Step 2: Fix the readback to use the correct UTMI register and decode**

Replace the readback loop so it reads `HOST_UTMI_STATUS` (0x00C0) and uses `host_linestate`:

```rust
    delay_us(5000); // utmi_clk settle (reference waits 1.5-2 ms after power_on)

    for (name, grf) in [("u2phy2", USB2PHY2_GRF), ("u2phy3", USB2PHY3_GRF)] {
        let sus = unsafe { r32(grf + HOST_PHY_SUS) };
        let utmi = unsafe { r32(grf + HOST_UTMI_STATUS) };
        let linestate = host_linestate(utmi);
        uart.write(b"  ");
        uart.write(name.as_bytes());
        uart.write(b": phy_sus=0x");
        uart.write_hex_u64(sus as u64);
        uart.write(b" utmi=0x");
        uart.write_hex_u64(utmi as u64);
        uart.write(b" linestate=");
        uart.write_dec(linestate);
        uart.write_line("");
    }
    uart.write_line("  (host linestate!=0 => PHY senses device on a Type-A port)");
```

- [ ] **Step 3: Verify it compiles for the board target**

Run: `cargo check --target aarch64-unknown-none --features board-orangepi-5b`
Expected: `Finished`, no errors, no remaining references to deleted constants.

- [ ] **Step 4: Verify host tests still green**

Run: `cargo test-host`
Expected: `953` (+2 new from Task 1) passing; `0 failed`.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add src/drivers/usb2phy_rk3588.rs
git commit -m "fix(usb-phy): correct rk3588 host U2 PHY bring-up (SIDDQ+tuning+ls_det+utmi)"
```

---

### Task 3: On-silicon verification (Orange Pi 5B)

**Files:** none (hardware validation).

This task has no host test — it is the hardware gate. The keyboard must be in the **blue USB3.0 Type-A** port, plugged in **before** power-on.

- [ ] **Step 1: Build the board image**

Run: `make image-orangepi-5b`
Expected: `image-orangepi-5b: .state/rk3588-boot/nexusai-5b.img`

- [ ] **Step 2: Flash to the SD card**

Identify the SD card with `diskutil list external physical`, then:
Run: `make flash-skeleton SKEL_DISK=/dev/rdiskNN SKEL_IMG=.state/rk3588-boot/nexusai-5b.img`
Expected: `dd` reports bytes transferred; disk ejected.

- [ ] **Step 3: Boot and read the host-PHY line on serial**

Expected (success): in the `usb2-phy HOST bring-up` block,
`u2phy2: ... linestate=2` (Low-speed) or `linestate=1` (Full-speed) — **non-zero** — for whichever PHY the blue port muxes to. (One of u2phy2/u2phy3 should now be non-zero with the keyboard plugged in; the other may stay 0.)

- [ ] **Step 4: Confirm the device enumerates via existing xHCI**

Expected: the `usb-host2 (blue Type-A)` active-probe shows `port CONNECTED`, and the `xhci Phase-2 bring-up` for `RK3588_USB_HOST2_XHCI_BASE` reaches `xhci: device vid=... pid=...` → `SET_CONFIGURATION ok` → `xhci: HID online`. Type — keys echo to the console.

- [ ] **Step 5: Record the outcome**

- If `linestate != 0` and the keyboard echoes → Phase A done; update the `usb_hid_rk3588_2026_06_17` memory and proceed to the Phase B (OHCI) plan.
- If BOTH u2phy2 and u2phy3 stay `linestate=0` → the PHY is still powered down or the offsets are the BSP layout, not mainline. Diagnose with: which `grf` shows a changed `phy_sus` readback; whether `utmi` is still `0x0` (suggests wrong base/offset) vs non-zero-but-linestate-0 (suggests squelch/detection). Re-open the reference (BSP `reg=0x8000` port_cfg) before changing values — do not guess.
- If `linestate != 0` but xHCI still says no-connect → the blue port muxes to the *other* host PHY or needs the usb_host2 root-hub port-routing; capture the `usb-host2` PORTSC values for the Phase B planning.

---

## Self-Review

**Spec coverage (Phase A of `2026-06-19-rk3588-usb2-ehci-ohci-phy-design.md` §4.1, §8 Phase A, §9.1-9.2):**
- §4.1 corrected register sequence (SIDDQ/tuning/ls_det/UTMI offset) → Tasks 1-2. ✓
- §8 Phase A win (blue-port keyboard via existing xHCI) → Task 3 Steps 3-4. ✓
- §9.1 exact PHY register sequence → reference-extracted, in the values table. ✓
- §9.2 blue-port PHY muxing (u2phy2 vs u2phy3) → resolved empirically in Task 3 Step 3/5. ✓
- §6 gating: `bring_up_host` already guards on `memory::ENABLE_USB_DWC3`; unchanged. ✓

**Placeholder scan:** No TBD/TODO; every code and test step shows complete content; all register values are concrete. ✓

**Type consistency:** `hiword`, `host_linestate`, and all `HOST_*` constant names are defined in Task 1 and consumed verbatim in Task 2. ✓

**Out of scope (later plans):** OHCI (Phase B) and EHCI (Phase C) get their own plans after Task 3 verifies on silicon, since their tasks depend on the muxing/PORTSC facts Task 3 captures.

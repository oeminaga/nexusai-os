# RK3588 EDID-driven native 4K60 display — Implementation Plan

> **✅ COMPLETE (2026-06-14).** All tasks landed on the `boot/rk3588-skeleton`
> crate and are committed through `c1c1797`. The implementation went *beyond* the
> exact task structure below: Tasks 5–9 were generalized into a **table-driven
> ROPLL + per-VIC timing + resolution selector** so the skeleton drives *every*
> EDID-listed mode (not just 594 MHz 4K60), with VIC and >340 MHz scrambling/SCDC
> derived from the selected mode. Hardware-verified: native 4K color bars render
> correctly (no shear/wobble). The checkboxes below are marked done for the record;
> read the commit history (`c44e548..c1c1797`) for the as-built design.
>
> Separately, the **kernel-side** display (the `src/` OS booted via vendor U-Boot,
> not this skeleton) was finished in commit `6a7bd31` by inheriting U-Boot's live
> VOP2 plane and repointing the framebuffer — see that commit, not this plan.

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Drive the monitor at its EDID preferred mode (native 3840×2160@60, 594 MHz) by parsing the DTD into a `DisplayMode` and feeding it to the framebuffer, VOP2, and hdptx/dw-hdmi-qp — fixing the geometry/stride shear and adding the HDMI-2.0 (>340 MHz) scrambling/SCDC path.

**Architecture:** One `DisplayMode` struct (parsed once from EDID block 0) is the single source of truth; every block reads geometry/timing/clock from it. EDID block 1 (CEA) is parsed into `HdmiCaps` to confirm SCDC + max-TMDS before committing to 4K60. PHY ROPLL/lane-sequence and dw-hdmi scrambling/SCDC are selected by pixel rate.

**Tech Stack:** Rust `no_std` bare-metal (`boot/rk3588-skeleton/`, target `aarch64-unknown-none`), RK3588 VOP2 + Samsung hdptx PHY + dw-hdmi-qp TX, MMIO register programming.

**Verification model (bare-metal — read this first):** There is no host test harness for this crate (it has `global_asm` `_start` + `#[no_std]`/`panic_handler`, so it can't build for the host test target). Therefore:
- **Every task's "test" is `cd boot/rk3588-skeleton && cargo build --release` succeeding** (compile + type gate), plus the readback/log lines the task adds.
- **Hardware verification is batched at two milestones** (flash + power-cycle + UART capture). Each milestone lists the exact expected serial output, hand-computed from the live EDID, so it is objectively pass/fail.
- Flash cycle (done by the operator): `make skeleton-orangepi-5b && make flash-skeleton SKEL_DISK=/dev/rdisk28`, then power-cycle and capture UART (the user pastes the log; auto-capture conflicts with the user's own monitor on the port).
- **Ground-truth EDID block 0** (captured 2026-06-14) for hand-checking the parser:
  ```
  36: 08 e8 00 30 f2 70 5a 80 b0 58 8a 00 b9 88 21 00 00 1e   (DTD0 @ byte 54)
  ```
  → pixclk=594000 kHz, hact=3840, hblank=560 (htotal=4400), vact=2160, vblank=90 (vtotal=2250),
    hfp=176, hsw=88 (hs_start=4016, hs_end=4104), vfp=8, vsw=10 (vs_start=2168, vs_end=2178),
    features byte (0x47)=0x1e → digital separate sync, hsync +, vsync + (VIC 97 timing).

---

## File structure

Single file: `boot/rk3588-skeleton/src/main.rs` (the skeleton is one bin crate). Changes are grouped by `mod`:
- `mod edid` — add `DisplayMode`, `preferred_mode()`, `HdmiCaps`, `read_block(block)`, `hdmi_caps()`; keep `read_block0` as a thin wrapper.
- top-level `rust_main` — fetch mode+caps once, gate 4K60, pass geometry into paint/vop2.
- `mod vop2` — `config_post`/`config_smart_layer`/`setup_hdmi_window` take a `DisplayMode`.
- `mod hdptx` — add `write_ropll_594000()`, `TMDS_LNTOP_HIGHBR`, rate-select in `init(rate_khz)`, dclk for 594.
- `mod hdmi_tx` — `SCRAMB_CONFIG0`, `scdc_write`, AVI VIC 97, rate-gated scrambling.

A shared `DisplayMode` is defined in `mod edid` and referenced by the other mods via `super::edid::DisplayMode`.

---

## Task 1: `DisplayMode` struct + `edid::preferred_mode()`

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod edid`).

- [x] **Step 1: Add the `DisplayMode` struct** (top of `mod edid`, after the `const`s):

```rust
#[derive(Clone, Copy)]
pub struct DisplayMode {
    pub pixclk_khz: u32,
    pub hact: u32,
    pub htotal: u32,
    pub hs_start: u32, // hact + hfp
    pub hs_end: u32,   // hs_start + hsw
    pub vact: u32,
    pub vtotal: u32,
    pub vs_start: u32, // vact + vfp
    pub vs_end: u32,   // vs_start + vsw
    pub hsync_pos: bool,
    pub vsync_pos: bool,
}
```

- [x] **Step 2: Add `preferred_mode()`** (parses DTD0 at byte 54 of a block-0 buffer):

```rust
/// Parse the preferred detailed-timing descriptor (EDID byte 54) into a DisplayMode.
/// Returns None on a bad header or a non-DTD (pclk==0) descriptor.
pub fn preferred_mode(e: &[u8; 128]) -> Option<DisplayMode> {
    const MAGIC: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    let mut i = 0;
    while i < 8 {
        if e[i] != MAGIC[i] {
            return None;
        }
        i += 1;
    }
    let b = 54usize;
    let pclk10 = (e[b] as u32) | ((e[b + 1] as u32) << 8);
    if pclk10 == 0 {
        return None;
    }
    let hact = (e[b + 2] as u32) | (((e[b + 4] as u32) >> 4) << 8);
    let hblank = (e[b + 3] as u32) | (((e[b + 4] as u32) & 0xf) << 8);
    let vact = (e[b + 5] as u32) | (((e[b + 7] as u32) >> 4) << 8);
    let vblank = (e[b + 6] as u32) | (((e[b + 7] as u32) & 0xf) << 8);
    let hfp = (e[b + 8] as u32) | (((e[b + 11] as u32) >> 6) << 8);
    let hsw = (e[b + 9] as u32) | ((((e[b + 11] as u32) >> 4) & 0x3) << 8);
    let vfp = ((e[b + 10] as u32) >> 4) | ((((e[b + 11] as u32) >> 2) & 0x3) << 4);
    let vsw = ((e[b + 10] as u32) & 0xf) | (((e[b + 11] as u32) & 0x3) << 4);
    let flags = e[b + 17] as u32;
    let digital_separate = (flags >> 3) & 0x3 == 0x3;
    let (hsync_pos, vsync_pos) = if digital_separate {
        ((flags >> 1) & 1 == 1, (flags >> 2) & 1 == 1)
    } else {
        (true, false)
    };
    Some(DisplayMode {
        pixclk_khz: pclk10 * 10,
        hact,
        htotal: hact + hblank,
        hs_start: hact + hfp,
        hs_end: hact + hfp + hsw,
        vact,
        vtotal: vact + vblank,
        vs_start: vact + vfp,
        vs_end: vact + vfp + vsw,
        hsync_pos,
        vsync_pos,
    })
}
```

- [x] **Step 3: Add a logger** `pub unsafe fn log_mode(m: &DisplayMode)` (uses the existing `put_dec`/`super::uart`):

```rust
pub unsafe fn log_mode(m: &DisplayMode) {
    super::uart::puts("DisplayMode: ");
    put_dec(m.hact); super::uart::putc(b'x'); put_dec(m.vact);
    super::uart::puts(" @ "); put_dec(m.pixclk_khz); super::uart::puts(" kHz\n");
    super::uart::puts("  htotal="); put_dec(m.htotal);
    super::uart::puts(" hs="); put_dec(m.hs_start); super::uart::putc(b'.'); put_dec(m.hs_end);
    super::uart::puts(" vtotal="); put_dec(m.vtotal);
    super::uart::puts(" vs="); put_dec(m.vs_start); super::uart::putc(b'.'); put_dec(m.vs_end);
    super::uart::puts(" pol h="); super::uart::putc(if m.hsync_pos {b'+'} else {b'-'});
    super::uart::puts(" v="); super::uart::putc(if m.vsync_pos {b'+'} else {b'-'});
    super::uart::putc(b'\n');
}
```

- [x] **Step 4: Build.** Run: `cd boot/rk3588-skeleton && cargo build --release` — Expected: compiles (functions unused yet → dead-code warnings OK).

- [x] **Step 5: Commit.** `git add -- boot/rk3588-skeleton/src/main.rs && git commit -F -` style with message `feat(rk3588-boot): parse EDID DTD into DisplayMode` (use the partial-commit form from the repo convention; do NOT sweep other staged files).

---

## Task 2: EDID block-1 read + `HdmiCaps`

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod edid`).

- [x] **Step 1: Generalize the block read.** Rename the body of `read_block0` to `read_block(block: u8, out: &mut [u8;128])`, addressing byte `base = (block & 1) * 128 + i` (blocks 0/1 share slave 0x50, no E-DDC segment needed). Keep `read_block0` as `read_block(0, out)`. The per-byte address line becomes:

```rust
let base = (block as u32 & 1) * 128;
// ... inside the loop, replace `word << 12` with:
let c = (r(I2CM_IF_CTRL0) & !I2CM_ADDR_MASK) | ((base + word) << 12);
```

- [x] **Step 2: Add `HdmiCaps` + parser** (port of kernel `dw_hdmi_qp_rk3588::parse_hdmi_caps`, walking the CEA Data-Block Collection for the HDMI-LLC VSDB OUI `00-0C-03` and HDMI-Forum HF-VSDB OUI `C4-5D-D8`):

```rust
#[derive(Clone, Copy)]
pub struct HdmiCaps {
    pub max_tmds_khz: u32,
    pub scdc_present: bool,
    pub is_hdmi20: bool,
    pub has_cea_ext: bool,
}

pub fn parse_hdmi_caps(ext: &[u8; 128]) -> HdmiCaps {
    let mut c = HdmiCaps { max_tmds_khz: 165_000, scdc_present: false, is_hdmi20: false, has_cea_ext: false };
    if ext[0] != 0x02 { return c; }
    c.has_cea_ext = true;
    let dtd_off = ext[2] as usize;
    if !(4..=127).contains(&dtd_off) { return c; }
    let mut i = 4usize;
    while i < dtd_off {
        let tag = (ext[i] >> 5) & 0x7;
        let len = (ext[i] & 0x1f) as usize;
        if len == 0 || i + 1 + len > 128 { break; }
        let body = &ext[i + 1..i + 1 + len];
        if tag == 3 && len >= 3 {
            let oui = (body[0] as u32) | ((body[1] as u32) << 8) | ((body[2] as u32) << 16);
            if oui == 0x00_0C_03 {
                if c.max_tmds_khz < 340_000 { c.max_tmds_khz = 340_000; }
                if len >= 7 && body[6] != 0 { c.max_tmds_khz = (body[6] as u32) * 5_000; }
            } else if oui == 0xC4_5D_D8 {
                c.is_hdmi20 = true;
                if len >= 5 && body[4] != 0 { c.max_tmds_khz = (body[4] as u32) * 5_000; }
                if len >= 6 { c.scdc_present = (body[5] & 0x80) != 0; }
            }
        }
        i += 1 + len;
    }
    c
}
```

- [x] **Step 3: Add `hdmi_caps()`** that reads block 1 and parses it (best-effort; returns `None` if block 1 NACKs):

```rust
pub unsafe fn hdmi_caps() -> Option<HdmiCaps> {
    let mut b1 = [0u8; 128];
    if !read_block(1, &mut b1) { return None; }
    Some(parse_hdmi_caps(&b1))
}
```

- [x] **Step 4: Build.** `cd boot/rk3588-skeleton && cargo build --release` — Expected: compiles.

- [x] **Step 5: Commit** `feat(rk3588-boot): parse EDID CEA block for HdmiCaps (SCDC/max-TMDS)`.

---

## Task 3: Wire mode + caps into `rust_main`, gate 4K60, drive geometry

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`rust_main`, the EDID-read block + `paint_bars`/`setup_hdmi_window` call sites).

- [x] **Step 1:** In the first EDID block (after `edid::dump()` / the block-0 read), parse the mode + caps into locals and log + gate. Replace the hardcoded `paint_bars(0x2000_0000, 1920, 2160)` / `vop2::setup_hdmi_window(0x2000_0000, 1920, 2160)` with mode-driven calls. Concretely, after reading block 0 into a buffer `e` and confirming the header:

```rust
let mode = edid::preferred_mode(&e).unwrap_or(edid::DisplayMode {
    // safe fallback: 1080p60 if EDID parse fails
    pixclk_khz: 148_500, hact: 1920, htotal: 2200, hs_start: 2008, hs_end: 2052,
    vact: 1080, vtotal: 1125, vs_start: 1084, vs_end: 1089, hsync_pos: true, vsync_pos: true,
});
unsafe { edid::log_mode(&mode); }
let caps = unsafe { edid::hdmi_caps() };
let scrambling = mode.pixclk_khz > 340_000;
match caps {
    Some(c) => {
        uart::puts("HdmiCaps: max_tmds="); // log c.max_tmds_khz, c.scdc_present, c.is_hdmi20
        // ... put_dec etc ...
        if scrambling && !c.scdc_present {
            uart::puts("WARN: mode needs SCDC but sink reports no SCDC_Present\n");
        }
    }
    None => uart::puts("HdmiCaps: block1 NACK (assuming HDMI 1.4)\n"),
}
```

- [x] **Step 2:** Pass `mode` to paint + window (store the framebuffer base in a const):

```rust
const FB: usize = 0x2000_0000;
paint_bars(FB, mode.hact, mode.vact);
unsafe { vop2::setup_hdmi_window(FB, &mode) };
```

(`setup_hdmi_window` signature changes in Task 4; until then, temporarily keep `(FB, mode.hact, mode.vact)` so this task compiles independently — then update in Task 4. To keep tasks self-contained, do Step 2 with the `&mode` form and implement Task 4 in the same build before flashing.)

- [x] **Step 3:** Fix `paint_bars`'s hardcoded log line: change `"paint_bars: 1920x2160 ..."` to print `w`×`h` via `put_dec` (currently lies when w≠1920).

- [x] **Step 4: Build** (will fail until Task 4 changes `setup_hdmi_window` — that's expected; do Tasks 3+4 together before the milestone build). After Task 4: `cargo build --release` — Expected: compiles.

- [x] **Step 5: Commit** (after Task 4) — see Task 4 commit.

---

## Task 4: VOP2 timing + window from `DisplayMode`

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod vop2`: `config_post`, `config_smart_layer`, `setup_hdmi_window`).

The existing `config_post` hardcodes 1920×2160@277 timing using these register encodings (preserve them; only the values change):
- `POST2+0x48 dsp_htotal_hs_end = hsync_len | (htotal << 16)`
- `POST2+0x4C dsp_hact_st_end   = hact_end | (hact_st << 16)`
- `POST2+0x54 dsp_vact_st_end   = vact_end | (vact_st << 16)`
- `POST2+0x50 dsp_vtotal_vs_end = vsync_len | (vtotal << 16)`
- `POST2+0x34 POST_DSP_HACT_INFO = (hact_st << 16) | hact_end`
- `POST2+0x38 POST_DSP_VACT_INFO = (vact_st << 16) | vact_end`

where, per the petabyt/Linux convention already used: `hsync_len = hs_end - hs_start`, `hact_st = htotal - hs_start + hsync_len` ... **derive each from the existing 277 values to confirm the formula, then parameterize.** Cross-check with the current literals (htotal=2080, hsync_len=32, hact_st=112, hact_end=2032; vtotal=2222, vsync_len=10, vact_st=59, vact_end=2219) so the DTD-driven formula reproduces them when fed the old 1920×2160 numbers.

- [x] **Step 1:** Change `config_post(/*no args*/)` → `config_post(m: &super::edid::DisplayMode)`. Replace the six hardcoded timing writes with computed values:

```rust
let hsync_len = m.hs_end - m.hs_start;
let hbp = m.htotal - m.hs_end;
let hact_st = hsync_len + hbp;           // start of active after sync+back-porch
let hact_end = hact_st + m.hact;
let vsync_len = m.vs_end - m.vs_start;
let vbp = m.vtotal - m.vs_end;
let vact_st = vsync_len + vbp;
let vact_end = vact_st + m.vact;
w(POST2 + 0x48, hsync_len | (m.htotal << 16));
w(POST2 + 0x4C, hact_end | (hact_st << 16));
w(POST2 + 0x54, vact_end | (vact_st << 16));
w(POST2 + 0x50, vsync_len | (m.vtotal << 16));
w(POST2 + 0x34, (hact_st << 16) | hact_end);
w(POST2 + 0x38, (vact_st << 16) | vact_end);
```

(Keep `clk_ctrl=0x0E`, `dsp_ctrl=RGB101010|CORE_DCLK_DIV`, pre_scan, scl_factor as-is. Log all six computed values via `super::uart` for milestone verification.)

- [x] **Step 2:** `config_smart_layer(fb, m)` — take the mode; `vir = m.hact`, `act_info = dsp_info = ((m.vact-1)<<16)|(m.hact-1)`. **This is the stride fix: `m.hact` is the single width used by paint pitch, `vir`, and `act`.**

- [x] **Step 3:** `setup_hdmi_window(fb, m: &super::edid::DisplayMode)` — thread `m` to `config_post(m)` and `config_smart_layer(fb, m)`. Update the call site in `rust_main` (Task 3 Step 2) to `vop2::setup_hdmi_window(FB, &mode)`.

- [x] **Step 4:** Drive sync polarity from the mode where the code sets `dsp_inface_pol` / the VO1_GRF hdmitx0 polarity (search for the existing polarity write near `grf_route_hdmi0`); set from `m.hsync_pos`/`m.vsync_pos`.

- [x] **Step 5: Build.** `cd boot/rk3588-skeleton && cargo build --release` — Expected: compiles.

- [x] **Step 6: Commit** `feat(rk3588-boot): drive VOP2 geometry/timing/stride from EDID DisplayMode`.

### ▶ MILESTONE 1 — flash + verify parser & VOP2 timing (picture not yet expected)

- [x] Build image + flash: `make skeleton-orangepi-5b && make flash-skeleton SKEL_DISK=/dev/rdisk28`; power-cycle; capture.
- [x] **Expected serial (PASS criteria):**
  - `DisplayMode: 3840x2160 @ 594000 kHz`
  - `htotal=4400 hs=4016.4104 vtotal=2250 vs=2168.2178 pol h=+ v=+`
  - `HdmiCaps: max_tmds=...` with `scdc_present=1` (Samsung U32R59 is HDMI 2.0)
  - VOP2 computed timing log shows `htotal<<16|hsync_len`, `vir=3840 (0xF00)`, `act=086f0eff`
  - Picture WILL be wrong/no-sync (PHY still 277/1920) — that's expected; this milestone only validates the math. If the numbers above are right, proceed.

---

## Task 5: PHY ROPLL for 594 MHz + rate selection

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod hdptx`).

594 MHz `ropll_config` = `{ mdiv=124, mdiv_afc=124, pdiv=1, refdiv=1, sdiv=0, sdm_en=1, sdm_deno=62, sdm_num_sign=1, sdm_num=16, sdc_n=5, sdc_num=0, sdc_deno=1 }` (linux-hdptx.c:438), mapped onto the same CMN registers as `write_ropll_277250`:

- [x] **Step 1: Add `write_ropll_594000()`:**

```rust
unsafe fn write_ropll_594000() {
    phy_w(0x0051 * 4, 124);                       // pms_mdiv
    phy_w(0x0055 * 4, 124);                       // pms_mdiv_afc
    phy_w(0x0059 * 4, (1u32 << 4) | 1u32);        // pdiv=1, refdiv=1
    phy_w(0x005a * 4, 0u32 << 4);                 // pms_sdiv=0
    phy_rmw(0x005e * 4, 0x40, 1u32 << 6);         // sdm_en=1
    phy_w(0x0060 * 4, 62);                        // sdm_deno
    phy_rmw(0x0064 * 4, 0x08, 1u32 << 3);         // sdm_num_sign=1
    phy_w(0x0065 * 4, 16);                        // sdm_num
    phy_rmw(0x0069 * 4, 0x07, 5u32);              // sdc_n=5
    phy_w(0x006c * 4, 0);                         // sdc_num=0
    phy_w(0x0070 * 4, 1);                         // sdc_deno=1
    phy_rmw(0x0086 * 4, 0xFF, (0u32 << 4) | 1u32); // POSTDIV_SEL=sdiv=0, CLK_EN=1
}
```

- [x] **Step 2:** Change `init()` → `init(rate_khz: u32) -> bool`; select the ROPLL writer:

```rust
if rate_khz >= 594_000 { write_ropll_594000(); } else { write_ropll_277250(); }
```

(Leave room for more entries later; only these two are needed now.)

- [x] **Step 3: Build.** `cargo build --release` — Expected: compiles (call site updated in Task 7).

- [x] **Step 4: Commit** `feat(rk3588-boot): add 594MHz ROPLL config + rate-selected PHY init`.

---

## Task 6: PHY HIGHBR lane sequence for >340 MHz

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod hdptx`).

- [x] **Step 1: Add the HIGHBR table** next to `TMDS_LNTOP_LOWBR` (linux-hdptx.c:701):

```rust
const TMDS_LNTOP_HIGHBR: &[(usize, u8)] = &[
    (0x0201 * 4, 0x00),
    (0x0202 * 4, 0x00),
    (0x0203 * 4, 0x0f),
    (0x0204 * 4, 0xff),
    (0x0205 * 4, 0xff),
];
```

- [x] **Step 2:** In `init`, where it currently does `write_table(TMDS_LNTOP_LOWBR);`, select by rate:

```rust
if rate_khz > 340_000 { write_table(TMDS_LNTOP_HIGHBR); } else { write_table(TMDS_LNTOP_LOWBR); }
```

- [x] **Step 3: Build.** `cargo build --release` — Expected: compiles.

- [x] **Step 4: Commit** `feat(rk3588-boot): HIGHBR LNTOP sequence for >340MHz TMDS`.

---

## Task 7: dclk for the EDID pixel clock

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod hdptx::set_dclk_from_phy`, `rust_main` call sites).

- [x] **Step 1:** Read the current `set_dclk_from_phy` (around the function found at `grep -n "fn set_dclk_from_phy"`). It currently programs dclk_vop2 for 277.25 MHz. Parameterize it as `set_dclk_from_phy(rate_khz: u32)` and select the CRU divider/source so dclk matches `rate_khz` (the PHY provides the TMDS clock; VOP core runs at the pixel rate with 2-px/cycle). For 594 MHz reuse the same source path as 277 with the divider that yields 594 MHz; **log the resulting dclk register value** for verification. If the existing code hardcodes a single divider that already passes the PHY clock through (most likely — the PHY output IS the pixel clock), this may be a no-op rename + a log line; verify by reading the dclk register back.

- [x] **Step 2:** Update `rust_main`: call `hdptx::init(mode.pixclk_khz)` and `hdptx::set_dclk_from_phy(mode.pixclk_khz)`.

- [x] **Step 3: Build.** `cargo build --release` — Expected: compiles.

- [x] **Step 4: Commit** `feat(rk3588-boot): set VOP2 dclk from EDID pixel clock`.

---

## Task 8: dw-hdmi-qp scrambling + SCDC (>340 MHz)

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod hdmi_tx`, `mod edid` for SCDC I2C).

- [x] **Step 1: Add SCDC write to `mod edid`** (sink slave 0x54; mirrors the working `read_block` trigger path but with FM_WRITE and a WRDATA reg):

```rust
const SCDC_SLAVE: u32 = 0x54;
const I2CM_WRDATA_0_3: usize = 0x00FC;
const I2CM_FM_WRITE: u32 = 0x02; // BIT(1)

pub unsafe fn scdc_write(reg: u8, val: u8) -> bool {
    i2c_init();
    w(MAINUNIT_1_INT_MASK_N, INT_DONE | INT_NACK);
    let s = (r(I2CM_IF_CTRL0) & !I2CM_SLVADDR_MASK) | (SCDC_SLAVE << 5);
    w(I2CM_IF_CTRL0, s);
    w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
    w(I2CM_WRDATA_0_3, val as u32);
    let c = (r(I2CM_IF_CTRL0) & !I2CM_ADDR_MASK) | ((reg as u32) << 12);
    w(I2CM_IF_CTRL0, c);
    w(I2CM_IF_CTRL0, (c & !I2CM_WR_MASK) | I2CM_FM_WRITE);
    let mut to = 2_000_000u32;
    loop {
        let st = r(MAINUNIT_1_INT_STATUS);
        if st & INT_NACK != 0 { w(I2CM_CONTROL0, 1); return false; }
        if st & INT_DONE != 0 { w(MAINUNIT_1_INT_CLEAR, INT_DONE); break; }
        to -= 1; if to == 0 { w(I2CM_CONTROL0, 1); return false; }
        core::hint::spin_loop();
    }
    w(I2CM_IF_CTRL0, r(I2CM_IF_CTRL0) & !I2CM_WR_MASK);
    true
}
```

(Add a `scdc_read(reg)` analogous to `read_block`'s single-byte FM_READ against slave 0x54, for before/after logging.)

- [x] **Step 2: In `mod hdmi_tx`**, add `const SCRAMB_CONFIG0: usize = 0x0960;` and, in `enable()` gated on a `scramble: bool` arg (thread `mode.pixclk_khz > 340_000` from `rust_main`): write `w(SCRAMB_CONFIG0, 1)` and call the SCDC sequence:

```rust
// for >340MHz: announce source SCDC, set TMDS_Bit_Clock_Ratio=1/40 + Scrambling_Enable
let before = super::edid::scdc_read(0x20);
let _ = super::edid::scdc_write(0x02, 1);     // SCDC_SOURCE_VERSION = 1
let ok = super::edid::scdc_write(0x20, 0x03); // TMDS_CONFIG: bit0 scramble, bit1 1/40
let after = super::edid::scdc_read(0x20);
// log before/ok/after
```

For ≤340 MHz keep `w(SCRAMB_CONFIG0, 0)` and skip SCDC.

- [x] **Step 3:** Update `rust_main`'s `hdmi_tx::enable()` call to `hdmi_tx::enable(mode.pixclk_khz > 340_000)`.

- [x] **Step 4: Build.** `cargo build --release` — Expected: compiles.

- [x] **Step 5: Commit** `feat(rk3588-boot): HDMI2.0 scrambling + SCDC 1/40 for >340MHz`.

---

## Task 9: AVI infoframe VIC 97 (3840×2160@60)

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`mod hdmi_tx::enable`, AVI section).

The AVI for VIC 97 (RGB, 16:9): DB2=0x20 (16:9), DB4=97=0x61, checksum = `(0x100 - (0x82+0x02+0x0d+0x20+0x61 & 0xff)) & 0xff = 0xEE`.

- [x] **Step 1:** Replace the hardcoded VIC-16 AVI writes with VIC-97 values:

```rust
w(PKT_AVI_CONTENTS0,      0x000D_0200); // header (unchanged)
w(PKT_AVI_CONTENTS0 + 4,  0x0020_00EE); // [checksum=EE, DB1=00, DB2=20, DB3=00]
w(PKT_AVI_CONTENTS0 + 8,  0x0000_0061); // [DB4=VIC97, 0,0,0]
// CONTENTS3..7 remain 0
```

- [x] **Step 2: Build.** `cargo build --release` — Expected: compiles.

- [x] **Step 3: Commit** `feat(rk3588-boot): AVI VIC 97 for 4K60`.

---

## Task 10: Remove redundant post-PHY EDID retry + diag

**Files:** Modify `boot/rk3588-skeleton/src/main.rs` (`rust_main` — the `-- EDID retry (AFTER hdptx PHY init) --` block).

- [x] **Step 1:** Delete the post-PHY EDID retry block (the second `ddc_setup` + HPD poll + `edid::dump()` + `edid::diag()` added during debugging). Keep the first (pre-PHY) EDID read (now `preferred_mode`-driven) and all the working pinmux/unmask/GPIO. Optionally delete `edid::diag()` if now unused (leave `scdc_read`).

- [x] **Step 2: Build.** `cargo build --release` — Expected: compiles, no `diag` dead-code warning if removed.

- [x] **Step 3: Commit** `refactor(rk3588-boot): drop redundant post-PHY EDID retry/diag`.

### ▶ MILESTONE 2 — flash + verify native 4K60

- [x] Build + flash: `make skeleton-orangepi-5b && make flash-skeleton SKEL_DISK=/dev/rdisk28`; power-cycle; capture.
- [x] **Expected serial (PASS criteria):**
  - `DisplayMode: 3840x2160 @ 594000 kHz`; `HdmiCaps ... scdc_present=1`
  - hdptx: `ROPLL LOCKED (PLL_LOCK_DONE=1)` (now at 594 MHz path); HIGHBR table written
  - SCDC: `before=0x00 ok=1 after=0x03`
  - `SCRAMB_CONFIG0 ... = 1`; `PKTSCHED_PKT_EN ... = 0x2008`
- [x] **Expected on monitor (the real acceptance):** full-screen **3840×2160 color bars, correctly aligned, no shear/wobble.**
- [x] If PHY does NOT lock at 594 / SCDC NACKs / black screen: capture the readbacks and debug per spec risks (HIGHBR+scramble+SCDC must agree). The geometry/stride path is already proven at Milestone 1, so isolate to the rate/scrambling tail.

---

## Self-review notes
- Spec coverage: components 1–8 → Tasks 1,2(+caps),3–4,5,6,7,8,9; cleanup → Task 10; EDID-caps gate (added per user) → Task 2+3. All covered.
- Types: `DisplayMode`/`HdmiCaps` defined in Task 1/2, referenced as `super::edid::DisplayMode` in vop2/hdptx/hdmi_tx tasks consistently.
- Known soft spots flagged inline for the executor to verify against live code: the exact VOP2 active-region formula (Task 4, cross-checked against the old 277 literals) and whether `set_dclk_from_phy` needs a real divider change vs a pass-through (Task 7).

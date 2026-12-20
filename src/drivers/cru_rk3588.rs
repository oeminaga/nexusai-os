/// RK3588 CRU (Clock Reset Unit) driver
///
/// The CRU controls all peripheral clocks and software resets on the RK3588.
/// This driver provides the minimal clock gating needed to bring up the
/// peripherals used by the OS: I2C, SPI, eMMC, SDMMC, GPIO, HDMI RX, VOP2,
/// USB.
///
/// Clock/reset blocks: main CRU at 0xFD7C_0000, PMU1 CRU ("pmucru") at
/// 0xFD7F_0000 (holds clk_cr_para and the i2c0/gpio0 gates). 0xFD7D_0000 is
/// the SECURE CRU — writes there never reach PMU-CRU space (the i2c0
/// 2026-10-23 SError class, and the hdmirx clk_cr_para 2026-10-25
/// "PHY cr_para DEAD" bug). No clock programming may go through it.
///
/// Register layout follows RK3588 TRM §5 (CRU).

const CRU_BASE: usize = 0xFD7C_0000;
const IOC_BASE: usize = 0xFD5F_0000;

// ── Clock gate register offsets (CRU_CLKGATE_CON) ────────────────────────────
// Each register controls 16 clock gates.  Writing bit[n+16]=1 enables writing
// to bit[n].  bit[n]=0 → clock enabled, bit[n]=1 → clock gated.

/// CLKGATE_CON base offset.
const CLKGATE_CON_BASE: usize = 0x0800;
/// Soft-reset register base offset.
const SOFTRST_CON_BASE: usize = 0x0A00;

// Clock gate indices (register, bit) derived from RK3588 TRM §5.3:
// VOP2:       CLKGATE_CON[34], bit 8  (aclk_vop)
// HDMI TX:    CLKGATE_CON[36], bit 0  (clk_hdmitx0_ref)   ← see enable_hdmi_tx
// HDMI RX:    see enable_hdmi_rx — CON59/61/65 + PMU CON4 (mainline tables)
// I2C0:       PMU1_CRU CLKGATE_CON[2], bits 1 (pclk) + 2 (clk) — see enable_i2c0
// I2C1–I2C8:  PCLK CLKGATE_CON[10] bits 8–15, CLK CLKGATE_CON[11] bits 0–7
//             (corrected 2026-11-04; see enable_i2c)
// GPIO0:      PMU_CRU CLKGATE_CON[3], bit 0
// GPIO1–GPIO4: CLKGATE_CON[20], bits 0–3
// eMMC:       CLKGATE_CON[31], bit 0
// SDMMC0:     CLKGATE_CON[30], bit 0
// SPI0:       CLKGATE_CON[12], bit 0

#[inline]
fn cru_write(offset: usize, val: u32) {
    unsafe {
        ((CRU_BASE + offset) as *mut u32).write_volatile(val);
    }
}

#[inline]
fn cru_read(offset: usize) -> u32 {
    unsafe { ((CRU_BASE + offset) as *const u32).read_volatile() }
}

#[inline]
fn ioc_write(offset: usize, val: u32) {
    unsafe {
        ((IOC_BASE + offset) as *mut u32).write_volatile(val);
    }
}

/// Enable a clock gate: gate register index, bit position.
fn clk_enable(gate_reg: usize, bit: u32) {
    let offset = CLKGATE_CON_BASE + gate_reg * 4;
    // Write-enable mask: set bit[n+16] = 1 to allow writing bit[n].
    // Set bit[n] = 0 to enable the clock.
    let val = (1u32 << (bit + 16)) | 0; // bit[n] = 0 → enable
    cru_write(offset, val);
}

/// Disable (gate off) a clock gate: gate register index, bit position.
fn clk_disable(gate_reg: usize, bit: u32) {
    let offset = CLKGATE_CON_BASE + gate_reg * 4;
    // Write-enable mask bit[n+16]=1; bit[n]=1 → gate the clock off.
    let val = (1u32 << (bit + 16)) | (1u32 << bit);
    cru_write(offset, val);
}

/// De-assert a soft reset.
fn softrst_deassert(rst_reg: usize, bit: u32) {
    let offset = SOFTRST_CON_BASE + rst_reg * 4;
    let val = (1u32 << (bit + 16)) | 0; // bit = 0 → de-assert
    cru_write(offset, val);
}

/// Assert a soft reset (hold the block in reset).
fn softrst_assert(rst_reg: usize, bit: u32) {
    let offset = SOFTRST_CON_BASE + rst_reg * 4;
    let val = (1u32 << (bit + 16)) | (1u32 << bit); // mask + bit = 1 → assert
    cru_write(offset, val);
}

fn ungate_all(gate_reg: usize) {
    cru_write(CLKGATE_CON_BASE + gate_reg * 4, 0xffff_0000);
}

/// Program a CRU `CLKSEL_CON<con>` mux + divider in one HIWORD-masked write.
/// `con` is the CLKSEL_CON index; the mux field is `mux_w` bits at `mux_sh`,
/// the divider field is `div_w` bits at `div_sh`. The divider register value is
/// `actual_divider - 1` (rockchip standard divider). Other bits are untouched
/// because the upper 16 bits act as a per-bit write-enable mask.
fn clksel_set(
    con: usize,
    mux_sh: u32,
    mux_w: u32,
    mux_val: u32,
    div_sh: u32,
    div_w: u32,
    div_val: u32,
) {
    let mux_mask = ((1u32 << mux_w) - 1) << mux_sh;
    let div_mask = ((1u32 << div_w) - 1) << div_sh;
    let mask = mux_mask | div_mask;
    let val = (mux_val << mux_sh) | (div_val << div_sh);
    cru_write(CLKSEL_CON_BASE + con * 4, (mask << 16) | val);
}

// ── Public API: enable clocks for all Orange Pi 5 peripherals ────────────────

/// Enable VOP2 display controller clocks and take the controller out of reset.
///
/// CRITICAL: the GATE register and the RESET register are DIFFERENT banks and
/// must NOT share the "52". The clock gates are CLKGATE_CON52 (`clk-rk3588.c`
/// DCLK_VOP0 = RK3588_CLKGATE_CON(52) bit13); the resets are SOFTRST_CON25/26.
/// Decoded from the RK3588 dt-bindings reset IDs via the rockchip softrst core
/// (`drivers/clk/rockchip/softrst.c`: bank = id/16, bit = id%16 for HIWORD-mask,
/// no LUT; SOFTRST_CON(0) = 0xA00):
///   gates  (CLKGATE_CON52): hclk_vop b8, aclk_vop b9, dclk_vop0 b13
///   resets (SOFTRST_CON25):  SRST_H_VOP=411→b11, SRST_A_VOP=412→b12,
///                            SRST_D_VOP0=413→b13, SRST_D_VOP2HDMI_BRIDGE0=414→b14
///
/// The whole VOP reset group (SRST_*VOP* = 407..418) clusters in CON25 b7..b15 /
/// CON26 b0..b2. The previous code wrote SOFTRST_CON52 b8/9/13/14 — those bit
/// positions (ids 840/841/845/846) are UNDEFINED resets, so every VOP reset
/// write was a no-op. aclk/hclk/bridge happen to be released by U-Boot/POR so a
/// picture still appears, but the dclk-domain reset never fired (see
/// pulse_dclk_vop0_reset). Now targets the real SOFTRST_CON25 bits.
pub fn enable_vop2() {
    // Power up PD_VOP + ungate its internal line-buffer SRAM (memory power-gate) FIRST —
    // the step ATF skips that leaves the window unable to composite while the background
    // (no SRAM) renders. Must precede clock/reset bring-up.
    power_on_pd_vop();
    // ROOT clocks FIRST (CLKGATE_CON52 bits 0-3, from clk-rk3588.c). The leaf
    // aclk_vop/hclk_vop are DOWNSTREAM of these: aclk_vop ← aclk_vop_sub_src ←
    // aclk_vop_root. A gated root kills the leaf — so the window's AXI FETCH clock
    // (aclk_vop) is dead and the window composites NOTHING, even though the VP
    // rasteriser (dclk) still paints the background and register access (pclk/hclk)
    // works. THIS is why the window was absent in every routing/FB/alpha config: it
    // never had a DMA clock. The vendor's clk_enable_bulk turns these on from the DTS;
    // petabyt assumed "all clocks enabled on reset"; we had only the leaves.
    // aclk_vop_root rate (2026-12-16, 5 Plus: window never fetched while the
    // dclk background ran). Nothing set CLKSEL_CON(110) - on the 5B U-Boot
    // does; on a cold 5 Plus it keeps its reset value. clk-rk3588.c:
    // COMPOSITE(ACLK_VOP_ROOT, gpll_cpll_dmyaupll_npll_spll_p, CLKSEL_CON(110),
    // mux [7:5], div [4:0]). BOARD-UNVERIFIED.
    // 5 Plus only: the 5B keeps the rate its first stage scans out with.
    #[cfg(feature = "board-orangepi-5-plus")]
    // Linux DT / U-Boot run ACLK_VOP at 500 MHz (cpll/3); the vendor SPL is not
    // known to start cpll, so use gpll (always running: the SPL clocks the bus
    // from it) / 3 = 396 MHz - under 500, ample for one 1080p/2160-line plane.
    cru_write(CLKSEL_CON_BASE + 110 * 4, (0xFFu32 << 16) | (0 << 5) | 2);
    clk_enable(52, 0); // aclk_vop_root   ← parent of aclk_vop (window AXI DMA)
    clk_enable(52, 1); // aclk_vop_low_root
    clk_enable(52, 2); // hclk_vop_root
    clk_enable(52, 3); // pclk_vop_root
    clk_enable(52, 8); // hclk_vop  gate (CLKGATE_CON52)
    clk_enable(52, 9); // aclk_vop  gate
    clk_enable(52, 13); // dclk_vop0 gate
                        // VOP RESETS live in SOFTRST_CON52 — per the AUTHORITATIVE reset map in Linux
                        // got-rst-rk3588.c (RK3588_CRU_RESET_OFFSET(SRST_*_VOP, 52, bit)). The reset
                        // dt-binding IDs do NOT map to hardware via bank=id/16; they go through a lookup
                        // table, so the previous SOFTRST_CON25 b11-14 writes hit the WRONG register and
                        // every real VOP reset stayed at whatever U-Boot left it. The window's AXI DMA path
                        // needs the AXI bus-interface + AXI master resets DE-ASSERTED; with SRST_A_VOP /
                        // SRST_A_VOP_BIU held asserted the Esmart fetch is dead → the window composites
                        // NOTHING in every config, while the dclk-only background still paints (no AXI). THIS
                        // is the association the clock+reset dependency graph exposes.
    softrst_deassert(52, 4); // SRST_A_VOP_BIU       ← AXI bus-interface (window DMA)
    softrst_deassert(52, 5); // SRST_A_VOP_LOW_BIU
    softrst_deassert(52, 6); // SRST_H_VOP_BIU
    softrst_deassert(52, 8); // SRST_H_VOP
    softrst_deassert(52, 9); // SRST_A_VOP          ← AXI master reset (window DMA)
    softrst_deassert(52, 13); // SRST_D_VOP0         ← VP0 dclk domain
    softrst_deassert(52, 14); // SRST_D_VOP2HDMI_BRIDGE0
}

/// Pulse the VP0 pixel-clock (dclk) reset to re-initialise the dclk domain's
/// line/pixel counters to a freshly-written VP timing. Faithful port of mainline
/// `rockchip_drm_vop2.c` `vop2_clk_reset()` (`reset_assert -> udelay(10) ->
/// reset_deassert` on `dclk_vp0`), invoked per modeset in
/// `vop2_crtc_atomic_enable` right after the `VP_DSP_CTRL` write and BEFORE the
/// commit (`cfg_done()`, issued in `atomic_flush`). Omitting it leaves the VOP in
/// an undefined state where the HDMI signal is lost or does not match the selected
/// mode — i.e. a dclk rate-change modeset whose new VP timing never latches.
pub fn pulse_dclk_vop0_reset() {
    // SRST_D_VOP0 = SOFTRST_CON25 bit13 (dt-binding id 413, decoded via
    // softrst.c bank=id/16). The previous (52,13) targeted an UNDEFINED reset bit
    // (id 845) so this pulse was a NO-OP — which is why reordering it earlier
    // never changed the on-screen shear: the dclk-domain counters were never
    // actually re-initialised to the reparented clk_hdmiphy_pixel0, leaving a
    // persistent VP-raster-vs-TMDS phase offset that crawls.
    softrst_assert(25, 13); // SRST_D_VOP0 assert
    for _ in 0..100_000 {
        // ~20 us hold at boot CPU clock; exact width is non-critical.
        core::hint::spin_loop();
    }
    softrst_deassert(25, 13); // SRST_D_VOP0 deassert
}

/// Enable HDMI TX clock (output).
pub fn enable_hdmi_tx() {
    clk_enable(36, 0); // clk_hdmitx0_ref
    softrst_deassert(36, 0);
}

/// Enable HDMI RX (input capture) clocks/resets and power up PD_VO1.
///
/// 2026-09: rewritten against the mainline `clk-rk3588.c` / `rst-rk3588.c`
/// tables. The previous version targeted CLKGATE_CON36 bit4 / SOFTRST_CON36
/// bit4, which mainline does not map to any HDMI RX gate/reset at all (the
/// writes were no-ops on undefined bits; the block worked only because
/// nothing here was needed yet). Real locations:
///   VO1 root gates  CLKGATE_CON59 bits 0-5  (aclk_hdcp1/hdmirx_root,
///                  hclk/pclk_vo1[_s]_root — parents of every hdmirx leaf)
///   hdmirx leaves   CLKGATE_CON61 bits 9/10/11 (aclk/pclk/clk_hdmirx_ref),
///                   CLKGATE_CON65 bit 8 (pclk_s_hdmirx)
///   clk_cr_para     PMU1 CLKGATE_CON4 bit 11 (24 MHz PHY config-port clock —
///                   lives in the PMU1 CRU at 0xFD7F0000, not the main CRU)
/// 2026-12-16 (all-zero frames on the 5 Plus, image 154ed1ec): the other
/// three clocks of the DT node (rk3588-extra.dtsi `hdmi_receiver` clocks)
/// are ungated too, as mainline `clk_bulk_prepare_enable` does for every
/// listed clock (snps_hdmirx.c:2501): HCLK_VO1 (CLKGATE_CON59 b9, GATE_LINK
/// clk-rk3588.c:2441), PCLK_VO1GRF (CON59 b12, :2446; the VO1_GRF holding
/// the DDC route) and CLK_HDMIRX_AUD src/frac/gate (CON61 b12/13/14,
/// :1960-1969). Until then the audio clock was deliberately left gated (its
/// frac divider has no rate config here; it still has none - ungating a
/// clock whose parent rate is unset only lets it run at whatever rate the
/// boot chain left). The HDMI TX bring-up covered hclk_vo1/pclk_vo1grf in
/// practice. Very weak suspect for black pixels; idempotent hiword writes.
/// BOARD-UNVERIFIED.
/// Resets: SRST_A_HDMIRX_BIU=SOFTRST_CON59 b7, SRST_A/P/HDMIRX_REF=
/// SOFTRST_CON61 b9/10/11, SRST_P_S_HDMIRX=SOFTRST_CON65 b8,
/// SRST_HDPTX0_HDMIRXPHY_SET=SOFTRST_CON73 b2 (PHY config-port reset).
///
/// 2026-10-25 first silicon bring-up (5 Plus): controller probe + swenable
/// readback OK, but every cr_para access timed out ("hdmirx: PHY cr_para
/// DEAD"). Root cause: the clk_cr_para ungate was written through the
/// secure-CRU window at 0xFD7D0000 (old `pmu_clk_enable`) instead of the
/// PMU1 CRU at 0xFD7F0000, so the PHY config-port clock stayed gated —
/// same wrong-base disease as the i2c0/gpio0 fixes. The helper below is the
/// board-proven pmu1cru_clk_enable.
pub fn enable_hdmi_rx() {
    power_on_pd_vo1();
    // VO1 root clocks first — the hdmirx leaves are downstream of these.
    for bit in 0..=5u32 {
        clk_enable(59, bit);
    }
    clk_enable(59, 9); // hclk_vo1 (DT "hclk_vo1", 2026-12-16)
    clk_enable(59, 12); // pclk_vo1grf (VO1_GRF: DDC route, 2026-12-16)
    clk_enable(61, 9); // aclk_hdmirx
    clk_enable(61, 10); // pclk_hdmirx
    clk_enable(61, 11); // clk_hdmirx_ref
    clk_enable(61, 12); // clk_hdmirx_aud_src (DT "audio", 2026-12-16)
    clk_enable(61, 13); // clk_hdmirx_aud_frac
    clk_enable(61, 14); // clk_hdmirx_aud
    clk_enable(65, 8); // pclk_s_hdmirx
                       // clk_cr_para source: PMU_CLKSEL_CON(15) mux [6:5] = 0 (xin24m), div
                       // [4:0] = 0 -> 24 MHz, the rate the PHY_CONFIG REFFREQ_SEL(0) write
                       // assumes (2026-12-16: the gate alone left whatever mux/div the boot
                       // chain had; on the vendor-SPL path that may be a PLL that is off).
                       // SAFETY: HIWORD-masked MMIO write to the PMU1 CRU select register.
    unsafe {
        ((PMU1CRU_BASE + CLKSEL_CON_BASE + 15 * 4) as *mut u32).write_volatile(0x007F_0000);
    }
    pmu1cru_clk_enable(4, 11); // clk_cr_para (PMU1 CRU — see header note)
    softrst_deassert(59, 7); // SRST_A_HDMIRX_BIU
    softrst_deassert(61, 9); // SRST_A_HDMIRX
    softrst_deassert(61, 10); // SRST_P_HDMIRX
    softrst_deassert(61, 11); // SRST_HDMIRX_REF
    softrst_deassert(65, 8); // SRST_P_S_HDMIRX
    softrst_deassert(73, 2); // SRST_HDPTX0_HDMIRXPHY_SET
}

/// Assert (`true`) or release the four resets of the DT `hdmi_receiver`
/// node ("axi", "apb", "ref", "biu" = SRST_A_HDMIRX SOFTRST_CON61 b9,
/// SRST_P_HDMIRX b10, SRST_HDMIRX_REF b11, SRST_A_HDMIRX_BIU SOFTRST_CON59
/// b7; rst-rk3588.c:580, 602-604). 2026-12-16: mainline `hdmirx_enable`
/// pulses all four for 150 us before the controller is programmed
/// (snps_hdmirx.c:2505-2510); we only ever released them. The caller does
/// the timing (`hdmi_rx_rk3588`). The pulse resets the EDID RAM and the HPD
/// state, so it must never run once the sink is set up. BOARD-UNVERIFIED.
pub fn hdmi_rx_resets(assert: bool) {
    let f = if assert {
        softrst_assert
    } else {
        softrst_deassert
    };
    f(61, 9); // SRST_A_HDMIRX ("axi")
    f(61, 10); // SRST_P_HDMIRX ("apb")
    f(61, 11); // SRST_HDMIRX_REF ("ref")
    f(59, 7); // SRST_A_HDMIRX_BIU ("biu")
}

/// Assert (`true`) or release SRST_A_HDMIRX alone (SOFTRST_CON61 b9): the
/// receiver's DMA/AXI reset, BSP `hdmirx_reset_dma` (rk_hdmirx.c:555-563,
/// assert + deassert after every lock at :1834). Mainline's function of the
/// same name (snps_hdmirx.c:201-206) calls `reset_control_reset`, which the
/// Rockchip CRU does not implement (softrst.c ops = assert/deassert only:
/// -ENOTSUPP), so on RK3588 mainline never pulses it. 2026-12-16.
/// BOARD-UNVERIFIED.
pub fn hdmi_rx_axi_reset(assert: bool) {
    if assert {
        softrst_assert(61, 9);
    } else {
        softrst_deassert(61, 9);
    }
}

/// Read-only snapshot of the CRU / PMU1 CRU words the HDMI receiver depends
/// on, for `camera hdmi regs` (2026-12-16 black-frame investigation). Gates
/// read 1 = gated (clock off); resets 1 = held in reset. Plain reads of
/// clock-controller registers: nothing changes.
pub fn hdmi_rx_clock_regs() -> [(&'static str, u32); 16] {
    let pmu1 = |off: usize| -> u32 {
        // SAFETY: aligned read of a PMU1 CRU register (mapped; written by
        // `enable_hdmi_rx` / `pmu1cru_clk_enable`).
        unsafe { ((PMU1CRU_BASE + off) as *const u32).read_volatile() }
    };
    [
        // clk_hdmirx_ref source/divider (rate vs GLOBAL_TIMER_REF_BASE).
        ("cru clksel128", cru_read(CLKSEL_CON_BASE + 128 * 4)),
        ("cru clksel129", cru_read(CLKSEL_CON_BASE + 129 * 4)),
        ("cru clksel157", cru_read(CLKSEL_CON_BASE + 157 * 4)),
        ("cru mode_con0", cru_read(0x280)),
        ("cru cpll_con0", cru_read(0x1A0)),
        ("cru cpll_con1", cru_read(0x1A4)),
        ("cru cpll_con6", cru_read(0x1B8)),
        (
            "cru gate59 (b0-5 vo1 roots, b9 hclk_vo1, b12 pclk_vo1grf)",
            cru_read(CLKGATE_CON_BASE + 59 * 4),
        ),
        ("cru gate60", cru_read(CLKGATE_CON_BASE + 60 * 4)),
        (
            "cru gate61 (b9 a, b10 p, b11 ref, b12-14 aud)",
            cru_read(CLKGATE_CON_BASE + 61 * 4),
        ),
        (
            "cru gate65 (b8 pclk_s)",
            cru_read(CLKGATE_CON_BASE + 65 * 4),
        ),
        ("cru gate74", cru_read(CLKGATE_CON_BASE + 74 * 4)),
        (
            "cru softrst59 (b7 biu)",
            cru_read(SOFTRST_CON_BASE + 59 * 4),
        ),
        (
            "cru softrst61 (b9 a, b10 p, b11 ref)",
            cru_read(SOFTRST_CON_BASE + 61 * 4),
        ),
        (
            "cru softrst65 (b8 p_s) / 73 (b2 phy set)",
            (cru_read(SOFTRST_CON_BASE + 65 * 4) & 0xFFFF)
                | (cru_read(SOFTRST_CON_BASE + 73 * 4) << 16),
        ),
        (
            "pmu1cru gate4 (b11 cr_para) | clksel15 << 16",
            (pmu1(CLKGATE_CON_BASE + 4 * 4) & 0xFFFF) | (pmu1(CLKSEL_CON_BASE + 15 * 4) << 16),
        ),
    ]
}

/// Enable I2C0 clocks (PMU domain — PMIC bus).
///
/// Mainline clk-rk3588.c: PCLK_I2C0 = PMU1 CLKGATE_CON(2) bit 1, CLK_I2C0 =
/// PMU1 CLKGATE_CON(2) bit 2, PMU1 CRU = 0xFD7F0000.  The previous
/// version wrote bit 0 through the secure-CRU window
/// (0xFD7D0000) — a no-op that never ungated anything; the rail-boost path
/// only worked when a predecessor boot stage had already ungated i2c0 (BL31
/// programs the always-on big-core rails over i2c0).  Booting the DigiCyst
/// skeleton chain without that stage left clk_i2c0/pclk_i2c0 gated, and the
/// first I2C0 MMIO touch in `cpub_rail_set_uv` took an SError (asynchronous
/// external abort, FAR=0, imprecise — surfaced at the IPD readback after the
/// CON write): fatal trap on core 3 during `boost_for_npu_once`,
/// 2026-10-23.
pub fn enable_i2c0() {
    pmu1cru_clk_enable(2, 1); // pclk_i2c0
    pmu1cru_clk_enable(2, 2); // clk_i2c0
}

/// Pulse the NPU core soft-resets (assert → delay → deassert → delay), mirroring
/// the kernel's `rknpu_soft_reset` (assert all core resets, udelay(10), deassert,
/// udelay(10)). mtx512 issues this (RKNPU_ACT_RESET / npu_reset) BEFORE every
/// submit; our boot only deasserts once, never pulses. The pulse re-initializes
/// the CNA/DPU state machines so a fresh job actually computes — without it the
/// PC fetches the regcmd (task counter advances) but the DPU stays inert (no
/// output, no completion IRQ). The 6 resets are the rknpu DT set
/// (srst_a0/1/2 + srst_h0/1/2): CON30 b6/b8 (core0 A/H), CON27 b0/b2 (core1),
/// CON28 b0/b2 (core2). Post-boot only (touches CRU, safe any time).
/// Per-side reset settle in microseconds for the per-matvec pulse.
/// 0 = legacy 200k-spin delay (~4 ms/side, CPU-clock dependent).  Runtime
/// tunable via `npu reset-us <n>`.
///
/// Default 1 µs.  Board-bisected 2026-07-10 at 900 MHz PVTPLL: LLM output is
/// bit-identical from 20 µs/side down to 1 µs/side, so ship the fast settle.
/// The legacy spin default cost ~8.4 ms per dispatch (~72% of token time,
/// 0.77 tok/s); 20 µs ran 2.67 tok/s and below 20 µs gained a further <1.5%.
/// Raise via `npu reset-us <n>` if a board proves unstable at 1 µs.  An earlier
/// short-settle attempt (`pulse_npu_reset_hot`) froze the LLM, but that was at
/// the ~49.5 MHz boot NPU clock; reset settle shrinks as the clock rises.
static NPU_RESET_SETTLE_US: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(1);

pub fn set_npu_reset_settle_us(us: u32) {
    NPU_RESET_SETTLE_US.store(us, core::sync::atomic::Ordering::Relaxed);
}

pub fn npu_reset_settle_us() -> u32 {
    NPU_RESET_SETTLE_US.load(core::sync::atomic::Ordering::Relaxed)
}

/// Full-strength reset pulse with the legacy ~4 ms/side spin settle,
/// regardless of the `reset-us` tuning.  For one-shot diagnostic paths
/// (`npu probe`) that may run at the ~49.5 MHz boot NPU clock, where the
/// short settle is unproven and latency does not matter.
pub fn pulse_npu_reset_long() {
    pulse_npu_reset_delays(200_000);
}

pub fn pulse_npu_reset() {
    let us = npu_reset_settle_us();
    if us == 0 {
        pulse_npu_reset_delays(200_000);
        return;
    }
    let settle = crate::arch::aarch64::counter_frequency_hz().saturating_mul(us as u64) / 1_000_000;
    npu_reset_assert_all();
    crate::arch::aarch64::wait_cycles(settle);
    npu_reset_deassert_all();
    crate::arch::aarch64::wait_cycles(settle);
}

/// Which of the six NPU soft-reset lines the PER-DISPATCH pulse toggles
/// (2026-11-15 experiment knob, `npu reset-mask`): bit 0 = core0 A (AXI),
/// bit 1 = core0 H (AHB), bits 2/3 = core1 A/H, bits 4/5 = core2 A/H.
/// `0x3F` = all six, the default from the 2026-07-04 reset-once revert
/// until 2026-11-18 (see the note on the static below).
///
/// Why a knob: a reset before every job is required (reset-once wedged the
/// second dispatch of every shape), but it is unverified WHICH lines the
/// CNA/DPU state machines need.  The per-core IOMMU registers sit behind
/// the same reset set, and the isolation layer re-arms a core's IOMMU
/// (DTE write + IOTLB zap + enable poll) whenever its bank state is gone —
/// thousands of times per run on the board.  If the A lines alone keep
/// dispatch correct and the IOMMU state survives, every NPU job gets
/// cheaper.  Only the hot-path pulse honours the mask; diagnostic and
/// failed-dispatch quiesce pulses always reset everything.
///
/// Default `0x2A` (the three H lines) since 2026-11-18, operator decision
/// after a board soak: 15,000 tokens of Qwen2.5-1.5B int8 decode (about
/// 2.2 million dispatches) with every reply byte-identical and zero IOMMU
/// faults.  NOT covered by that soak: MoE expert staging, NXGraph, conv
/// and int4 dispatch -- `npu reset-mask full` restores all six lines if
/// any of them misbehaves.
static NPU_RESET_MASK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0x2A);

pub fn set_npu_reset_mask(mask: u32) {
    NPU_RESET_MASK.store(mask & 0x3F, core::sync::atomic::Ordering::Relaxed);
}

pub fn npu_reset_mask() -> u32 {
    NPU_RESET_MASK.load(core::sync::atomic::Ordering::Relaxed)
}

/// (CRU SOFTRST_CON index, bit) of reset-mask bit `i`.
const NPU_RESET_LINES: [(usize, u32); 6] = [
    (30, 6), // SRST_A_RKNN0
    (30, 8), // SRST_H_RKNN0
    (27, 0), // SRST_A_RKNN1
    (27, 2), // SRST_H_RKNN1
    (28, 0), // SRST_A_RKNN2
    (28, 2), // SRST_H_RKNN2
];

/// The per-dispatch reset pulse: `pulse_npu_reset` restricted to the lines
/// selected by `npu reset-mask`.  A mask of 0 skips the pulse entirely.
pub fn pulse_npu_reset_dispatch() {
    let mask = npu_reset_mask();
    if mask == 0x3F {
        pulse_npu_reset();
        return;
    }
    if mask == 0 {
        return;
    }
    let us = npu_reset_settle_us().max(1);
    let settle = crate::arch::aarch64::counter_frequency_hz().saturating_mul(us as u64) / 1_000_000;
    for (i, &(con, bit)) in NPU_RESET_LINES.iter().enumerate() {
        if mask & (1 << i) != 0 {
            softrst_assert(con, bit);
        }
    }
    crate::arch::aarch64::wait_cycles(settle);
    for (i, &(con, bit)) in NPU_RESET_LINES.iter().enumerate() {
        if mask & (1 << i) != 0 {
            softrst_deassert(con, bit);
        }
    }
    crate::arch::aarch64::wait_cycles(settle);
}

/// Hot-path NPU reset for the per-matvec dispatch path.  mtx512 uses
/// `udelay(10)` around its `npu_reset`; the boot/probe `pulse_npu_reset`
/// spins ~200k iterations (~sub-ms) which is fine once but is paid on
/// EVERY matvec in the LLM hot path (~155/token) after the reset-once
/// revert.  This variant holds reset for ~20 µs each side (2× mtx512's
/// margin) via the architected counter, so a whole token's resets cost a
/// few ms instead of >100.  Assert/deassert set identical to the full
/// reset — only the settle delay differs.
pub fn pulse_npu_reset_hot() {
    // ~20 µs at the 24 MHz CNTFRQ (deterministic, unlike a spin count).
    let settle = crate::arch::aarch64::counter_frequency_hz() / 50_000;
    npu_reset_assert_all();
    crate::arch::aarch64::wait_cycles(settle);
    npu_reset_deassert_all();
    crate::arch::aarch64::wait_cycles(settle);
}

/// The 6 resets are the rknpu DT set (srst_a0/1/2 + srst_h0/1/2):
/// CON30 b6/b8 (core0 A/H), CON27 b0/b2 (core1), CON28 b0/b2 (core2).
fn npu_reset_assert_all() {
    softrst_assert(30, 6); // SRST_A_RKNN0
    softrst_assert(30, 8); // SRST_H_RKNN0
    softrst_assert(27, 0); // SRST_A_RKNN1
    softrst_assert(27, 2); // SRST_H_RKNN1
    softrst_assert(28, 0); // SRST_A_RKNN2
    softrst_assert(28, 2); // SRST_H_RKNN2
}

fn npu_reset_deassert_all() {
    softrst_deassert(30, 6);
    softrst_deassert(30, 8);
    softrst_deassert(27, 0);
    softrst_deassert(27, 2);
    softrst_deassert(28, 0);
    softrst_deassert(28, 2);
}

fn pulse_npu_reset_delays(spins: u32) {
    npu_reset_assert_all();
    for _ in 0..spins {
        core::hint::spin_loop();
    }
    npu_reset_deassert_all();
    for _ in 0..spins {
        core::hint::spin_loop();
    }
}

/// Mux the I2C2 m0 pins (GPIO0_B7=SCL, GPIO0_C0=SDA) to func 9 so the i2c2
/// controller actually reaches the bus. Needed for the vdd_npu RK8602 buck at
/// i2c2 0x42 — our skeleton boot leaves these pins unmuxed (an `npu rail` read
/// NAKs/times out otherwise).
///
/// RK3588 routing (mainline pinctrl-rockchip.c `rockchip_set_mux`, ctrl==RK3588,
/// bank 0, pin in RK_PB4..RK_PD7, mux>=8): write route value 8 into PMU2_IOC AND
/// the real func into BUS_IOC. IOC regmap base = 0xFD5F0000 (`IOC_BASE`):
///   PMU2_IOC = +0x4000, BUS_IOC = +0x8000. Per-group 4bit SEL base:
///   GPIO0B = 0x08 (+0x04 → _H half for B4-7), GPIO0C = 0x10.
///   PMU2 group offset = group_reg + 0x4000 - 0xC.
///   SCL GPIO0_B7: group_reg 0x0C (B_H), field bit 12 → PMU2 0x4000, BUS 0x800C.
///   SDA GPIO0_C0: group_reg 0x10 (C_L), field bit  0 → PMU2 0x4004, BUS 0x8010.
/// HIWORD-masked: data = (0xf<<(bit+16)) | (val<<bit).
/// Mux the I2C2 pins (SCL = GPIO0_B7, SDA = GPIO0_C0) to plain GPIO for
/// bit-bang bus recovery; `enable_i2c2_pins()` restores the I2C function.
pub fn i2c2_pins_to_gpio() {
    ioc_write(0x4000, 0xfu32 << 28); // PMU2 B_H: B7 route = 0 (gpio)
    ioc_write(0x800C, 0xfu32 << 28); // BUS  B_H: B7 func = 0
    ioc_write(0x4004, 0xfu32 << 16); // PMU2 C_L: C0 route = 0
    ioc_write(0x8010, 0xfu32 << 16); // BUS  C_L: C0 func = 0
}

/// Mux the I2C0 M2 pins (SCL = GPIO0_D1, SDA = GPIO0_D2) to the i2c0
/// function.  These reach the big-core regulators (vdd_cpu_big0/1 @ i2c0
/// 0x42/0x43) — BL31 mux'd them on a full TF-A boot, but DigiCyst's skeleton
/// chain does not, so `cpub_rail_set_uv` sets them here (board-observed
/// 2026-07-12: without this the rail write's readback fails → boost stays at
/// 816 MHz).
///
/// i2c0m2 = mux 3 (rk3588s-pinctrl.dtsi i2c0_{scl,sda}_m2).  RK3588 GPIO0 has
/// a SPLIT iomux (mainline pinctrl-rockchip.c): for mux < 8 the func-select
/// register is in PMU2_IOC at `reg + 0x4000 - 0xC`, NOT BUS_IOC.  (BUS_IOC is
/// only for mux >= 8, where PMU2 gets a route marker of 8 and BUS gets the
/// real mux — that is the i2c2 mux-9 path, and the bank-4 i2c6m3 case which
/// is BUS-domain.)  i2c0 is the PMU-domain i2c, so its low-mux func correctly
/// lives in the PMU IOC.  The first version wrote BUS_IOC 0x8018 and the boost
/// stayed at 816 MHz on-board (attention per-position cost unchanged, 92→98
/// us/pos = same clock); this is the corrected register.  GPIO0_D_L PMU2 =
/// 0x400C; D1 field bit 4, D2 field bit 8.  HIWORD-masked so D0/D3 untouched.
/// Fails safe (a wrong mux only makes the rail readback fail → 816 MHz).
pub fn enable_i2c0m2_pins() {
    ioc_write(0x400C, (0xfu32 << 20) | (3u32 << 4)); // PMU2 D_L: D1 mux=3 (i2c0_scl_m2)
    ioc_write(0x400C, (0xfu32 << 24) | (3u32 << 8)); // PMU2 D_L: D2 mux=3 (i2c0_sda_m2)
}

// `enable_i2c6m3_pins` (removed 2026-12-16; the I2C users now mux their
// controller's pads from the board table, `apply_pads(dev.bus_pads)`).
// History kept: DigiCyst's skeleton+BL31 boot chain muxes NO pins (same
// rationale as `enable_i2c0m2_pins`, board-proven by 9917f2a), so the 5B
// codec answered no-ACK until the i2c6m3 pads (GPIO4_B1 scl / GPIO4_B0 sda,
// func 9, BUS_IOC GPIO4B_L 0x8088) were muxed here.  The 5B table yields the
// same two writes.  On the 5 Plus those two pads are the USB-C VBUS enable
// and HDMI0 tx_on, which is why a hard-coded 5B mux had to become a no-op
// there - the board table now names each board's own I2C6 pads instead.

// `enable_i2s1m0_pins` (removed 2026-12-16; `audio_es8388` now muxes the
// board DT's `&i2s1_8ch` pinctrl-0 from the board table with `apply_pads`).
// History kept: silicon round 3 (2026-07-12) - `say probe` ACKed but `say
// tone` gave "write failed", the I2S1 TX FIFO never drained because the
// codec got no MCLK (the skeleton boot chain muxes no pins, as for i2c0m2
// 9917f2a and i2c6m3).  The helper muxed mclk GPIO4_A0, sclk A1, lrck A2 and
// sdo3 B4 to func 3 (BUS_IOC GPIO4A_L 0x8080, GPIO4B_H 0x808C) - the table
// gives the same four writes.  Its capture pin (added 2026-12-13) was WRONG:
// it muxed GPIO4_B6 (0x808C [11:8]) as i2s1m0_sdi1, but the DT line is
// `<4 RK_PA6 3>` (vendor DTS `<0x04 0x06 0x03 ..>`: pin 6 = A6, BUS_IOC
// GPIO4A_H 0x8084 [11:8]).  GPIO4_B6 is the 5B's HDMI0 tx_on /
// `frl-enable-gpios` line, so each audio init took it away from GPIO.

pub fn enable_i2c2_pins() {
    // SCL = GPIO0_B7, field at bit 12.
    ioc_write(0x4000, (0xfu32 << 28) | (8u32 << 12)); // PMU2 B_H: route=8
    ioc_write(0x800C, (0xfu32 << 28) | (9u32 << 12)); // BUS  B_H: func=9
                                                      // SDA = GPIO0_C0, field at bit 0.
    ioc_write(0x4004, (0xfu32 << 16) | 8u32); // PMU2 C_L: route=8
    ioc_write(0x8010, (0xfu32 << 16) | 9u32); // BUS  C_L: func=9
}

pub use crate::drivers::iomux_rk3588::{i2c_clock_bits, spi_clock_bits, ClkBits};

fn enable_with_bits(b: ClkBits) {
    clk_enable(b.pclk.0, b.pclk.1);
    clk_enable(b.clk.0, b.clk.1);
    softrst_deassert(b.srst_p.0, b.srst_p.1);
    softrst_deassert(b.srst.0, b.srst.1);
}

/// Enable I2C1–I2C8 clocks (main CRU domain) and deassert their resets.
///
/// 2026-11-04 fix: buses 1-5 previously gated/reset CLKGATE_CON10/SOFTRST_CON10
/// bit (bus-1), i.e. the wrong clocks (the true bits are PCLK = CON10 bit 7+bus,
/// CLK = CON11 bit bus-1). I2C2 (NPU rail) only worked because the boot chain
/// leaves those gates open. Buses 6-8 gates were already right but had no reset
/// deassert. All bits now come from `iomux_rk3588::i2c_clock_bits`, traced to
/// mainline clk-rk3588.c:1108-1147 and got-rst-rk3588.c:109-126. Gate writes
/// are HIWORD-masked single-bit, so I2C6 (codec) / I2C2 (NPU rail) neighbours
/// are untouched. The func-clock mux (CLKSEL_CON38, default 0 = 200 MHz) is
/// left as is, matching `i2c_rk3588::init()`'s 200 MHz assumption.
pub fn enable_i2c(bus: u8) {
    if bus == 0 {
        enable_i2c0();
        return;
    }
    if let Some(b) = i2c_clock_bits(bus) {
        enable_with_bits(b);
    }
}

/// Enable SPI0 or SPI4 (200 MHz source, PCLK + CLK gate, resets deasserted).
/// Bits: `iomux_rk3588::spi_clock_bits` / `spi_clksel_shift` (clk-rk3588.c
/// 1166-1190, got-rst-rk3588.c:160-169). Other controllers are not verified
/// against the board and return Err rather than guessing.
pub fn enable_spi(n: u8) -> Result<(), &'static str> {
    let (Some(b), Some(sh)) = (
        spi_clock_bits(n),
        crate::drivers::iomux_rk3588::spi_clksel_shift(n),
    ) else {
        return Err("spi: only controllers 0 and 4 are supported");
    };
    // CLKSEL_CON59 2-bit mux = 0 -> clk_200m_src (clk-rk3588.c:455,1176-1189).
    clksel_set(59, sh, 2, 0, 0, 0, 0);
    enable_with_bits(b);
    Ok(())
}

/// Enable a header UART (2026-11-30, sensor sources): functional clock from
/// the 24 MHz crystal, gates open, resets released.  Only UART0 and UART3
/// are wired to header pin groups (`hw_bus_policy`); any other controller
/// returns Err rather than guessing.  Authoritative
/// (.state/hdmi-ref/clk-rk3588.c, got-rst-rk3588.c):
/// * UART3 (main CRU): `CLK_UART3` mux `CLKSEL_CON(47)` bits 1:0, 2 = xin24m
///   (clk-rk3588.c:616-618, parents `clk_uart3_p`:491); `PCLK_UART3` =
///   `CLKGATE_CON(12)` bit 4 (:1204); `SCLK_UART3` = `CLKGATE_CON(13)` bit 3
///   (:1244); `SRST_P_UART3` = (12, 4), `SRST_S_UART3` = (13, 3)
///   (got-rst-rk3588.c:140,151).
/// * UART0 (PMU1 CRU): `CLK_UART0` mux `PMU_CLKSEL_CON(5)` bits 1:0, 2 =
///   xin24m (:604-606); `SCLK_UART0` = `PMU_CLKGATE_CON(2)` bit 5,
///   `PCLK_UART0` = bit 6 (:2266-2269); `SRST_S_UART0` = PMU1 (2, 5),
///   `SRST_P_UART0` = (2, 6) (got-rst-rk3588.c:778-779).
/// BOARD-VERIFY: not run on silicon yet.
pub fn enable_uart(n: u8) -> Result<(), &'static str> {
    match n {
        3 => {
            clksel_set(47, 0, 2, 2, 0, 0, 0);
            clk_enable(12, 4);
            clk_enable(13, 3);
            softrst_deassert(12, 4);
            softrst_deassert(13, 3);
            Ok(())
        }
        0 => {
            // HIWORD-masked writes into the PMU1 CRU.
            pmu1_cru_write(CLKSEL_CON_BASE + 5 * 4, (0b11 << 16) | 0b10);
            pmu1cru_clk_enable(2, 5);
            pmu1cru_clk_enable(2, 6);
            pmu1_cru_write(
                SOFTRST_CON_BASE + 2 * 4,
                (1u32 << (5 + 16)) | (1u32 << (6 + 16)),
            );
            Ok(())
        }
        _ => Err("uart: only controllers 0 and 3 are supported"),
    }
}

/// REAL PMU1 CRU base (TF-A rk3588_def.h: PMU1CRU_BASE = 0xFD7F0000).
/// The old 0xFD7D0000 "PMU CRU" constant was actually the SECURE CRU —
/// writes through it never reached PMU-CRU space (latent; masked by
/// reset-default gate states until the i2c0 SError of 2026-10-23 and the
/// hdmirx clk_cr_para cr_para-DEAD bring-up of 2026-10-25).
const PMU1CRU_BASE: usize = 0xFD7F_0000;

fn pmu1cru_clk_enable(reg: usize, bit: u32) {
    // SAFETY: HIWORD-masked MMIO write to the PMU1 CRU gate register.
    unsafe {
        ((PMU1CRU_BASE + CLKGATE_CON_BASE + reg * 4) as *mut u32)
            .write_volatile(1u32 << (bit + 16));
    }
}

/// Enable GPIO clocks for all banks.
pub fn enable_gpio_all() {
    // GPIO0: PCLK_GPIO0 = PMU_CLKGATE_CON(5) bit 5 in the PMU1 CRU
    // (clk-rk3588.c; the previous secure-CRU write targeted HCLK_VAD
    // — and through the wrong base entirely).
    pmu1cru_clk_enable(5, 5);
    // GPIO1-GPIO4 pclk gates per mainline clk-rk3588.c (the previous
    // CLKGATE_CON20 bits 0-3 were WRONG — banks 1-4 were never actually
    // clocked, and the first MMIO access to an unclocked bank stalls the
    // bus with no abort; hardware-hit 2026-07-02 via the SD vmmc
    // power-cycle touching GPIO4_B5):
    //   PCLK_GPIO1 = CLKGATE_CON(16) bit 14
    //   PCLK_GPIO2 = CLKGATE_CON(17) bit 0
    //   PCLK_GPIO3 = CLKGATE_CON(17) bit 2
    //   PCLK_GPIO4 = CLKGATE_CON(17) bit 4
    clk_enable(16, 14);
    clk_enable(17, 0);
    clk_enable(17, 2);
    clk_enable(17, 4);
}

/// Ungate PCLK_GPIO4 alone (CLKGATE_CON(17) bit 4, clk-rk3588.c) — called
/// defensively before any GPIO4 access on paths that cannot assume
/// `enable_all_peripherals` ran (e.g. the SD vmmc power-cycle).
pub fn enable_gpio4() {
    clk_enable(17, 4);
}

/// Ungate one bank's PCLK_GPIOn (the bits `enable_gpio_all` lists), so a
/// board-table GPIO can be driven without assuming which bank it is in.
pub fn enable_gpio_bank(bank: u8) {
    match bank {
        0 => pmu1cru_clk_enable(5, 5),
        1 => clk_enable(16, 14),
        2 => clk_enable(17, 0),
        3 => clk_enable(17, 2),
        4 => clk_enable(17, 4),
        _ => {}
    }
}

/// Mux every pad of a board-table pinctrl group (2026-12-16, `crate::boards`,
/// generated from the board's DT).  Same register writes as the hand-coded
/// helpers this replaces: `iomux_rk3588` computes them with the mainline
/// `rk3588_set_mux` formula (banks 1-4 one hiword BUS_IOC write; GPIO0_B4+
/// the PMU2/BUS split).  A GPIO0_A0..B3 pad (PMU1_IOC, not mapped here) is
/// REFUSED: nothing is written for it and the result is `false`, so a caller
/// can report the board as not fully set up instead of guessing a register.
pub fn apply_pads(pads: &[crate::boards::Pad]) -> bool {
    use crate::boards::IocDomain;
    let mut all = true;
    for p in pads {
        if p.domain() == IocDomain::Pmu1 {
            all = false;
            continue;
        }
        crate::drivers::iomux_rk3588::set_iomux(p.bank, p.pin, p.func);
    }
    all
}

/// Mux a board-table GPIO's pad to GPIO (func 0) and open its bank clock.
pub fn mux_gpio(g: crate::boards::Gpio) -> bool {
    enable_gpio_bank(g.bank);
    apply_pads(&[g.pad()])
}

/// Enable eMMC host controller clocks.
pub fn enable_emmc() {
    clk_enable(31, 0); // cclk_emmc
    clk_enable(31, 1); // hclk_emmc
    softrst_deassert(31, 0);
}

/// Enable SDMMC0 (TF card slot) clocks.
pub fn enable_sdmmc() {
    clk_enable(30, 0); // cclk_sdmmc0
    clk_enable(30, 1); // hclk_sdmmc0
    softrst_deassert(30, 0);
}

/// Enable SPI0 controller clock (NOR Flash).
pub fn enable_spi0() {
    clk_enable(12, 0);
    softrst_deassert(12, 0);
}

/// Enable SDIO3 clock (WiFi module).
pub fn enable_sdio3() {
    clk_enable(32, 0);
    softrst_deassert(32, 0);
}

// ── GMAC1 (onboard wired Ethernet: DWMAC EQoS 4.20a + RTL8211F RGMII PHY) ──
//
// All indices below are authoritative from mainline
// `drivers/clk/rockchip/clk-rk3588.c` (reference copy at
// .state/hdmi-ref/clk-rk3588.c) and `drivers/net/ethernet/stmicro/stmmac/
// dwmac-rk.c` `rk3588_ops`/`rk3588_set_to_rgmii`; board wiring from the
// decompiled 5B DTS (.state/tmp/rk3588s-orangepi-5b.dts `ethernet@fe1c0000`).

/// PHP_GRF base (5B DTS `syscon@fd5b0000` "rockchip,rk3588-php-grf") — GMAC1
/// interface select (GMAC_CON0 0x0008) and clock select/divider/gate
/// (CLK_CON1 0x0070) live here (dwmac-rk.c `gmac_grf_reg_in_php`,
/// `clock_grf_reg_in_php`).
const PHP_GRF_BASE: usize = 0xFD5B_0000;
/// SYS_GRF base (5B DTS `syscon@fd58c000` "rockchip,rk3588-sys-grf", the
/// gmac node's `rockchip,grf`).  The RGMII delaylines GMAC_CON7 (0x031C) and
/// GMAC_CON9 (0x0324) are SYS_GRF registers — dwmac-rk.c
/// `rk3588_set_to_rgmii` writes both through `bsp_priv->grf`.  Until
/// 2026-11-20 this file wrote them into PHP_GRF at the same offsets, so the
/// TX delay never applied and two unrelated PHP_GRF words were clobbered
/// (found during the first 5B wired-Ethernet bring-up).
const SYS_GRF_BASE: usize = 0xFD58_C000;
/// GPIO3 bank base (5B DTS `gpio@fec40000`) — the RTL8211F reset line is
/// GPIO3_B2, active low (`reset-gpios = <&gpio3 10 GPIO_ACTIVE_LOW>`,
/// reset-assert-us = 20000, reset-deassert-us = 100000).
const GPIO3_BASE: usize = 0xFEC4_0000;

#[inline]
fn php_grf_write(offset: usize, val: u32) {
    unsafe {
        ((PHP_GRF_BASE + offset) as *mut u32).write_volatile(val);
    }
}

#[inline]
fn sys_grf_write(offset: usize, val: u32) {
    unsafe {
        ((SYS_GRF_BASE + offset) as *mut u32).write_volatile(val);
    }
}

/// GMAC1 GRF readback for `gmac diag`: (PHP CON0, PHP CLK_CON1, SYS CON7,
/// SYS CON9) — the low 16 bits are the live values.
pub fn gmac1_grf_readback() -> (u32, u32, u32, u32) {
    unsafe {
        (
            ((PHP_GRF_BASE + 0x0008) as *const u32).read_volatile(),
            ((PHP_GRF_BASE + 0x0070) as *const u32).read_volatile(),
            ((SYS_GRF_BASE + 0x031C) as *const u32).read_volatile(),
            ((SYS_GRF_BASE + 0x0324) as *const u32).read_volatile(),
        )
    }
}

/// Program CLK_GMAC_125M (CLKSEL_CON(83): mux bit 15, 1 = CPLL / 0 = GPLL;
/// div [14:8] = div-1) and CLK_GMAC_50M (CLKSEL_CON(84): mux bit 7, div
/// [6:0] = div-1).  `enable_gmac1` writes the TF-A-era fixed values
/// (CPLL/12, CPLL/30, assuming CPLL = 1500 MHz); the GMAC probe re-plans
/// them from the LIVE PLL rates (`net_gmac_rk3588::gmac_clk_plan`, board
/// 2026-11-20) because a skeleton boot does not guarantee that rate.
pub fn gmac1_set_ref_clocks(cpll_125: bool, div_125: u32, cpll_50: bool, div_50: u32) {
    clksel_set(
        83,
        15,
        1,
        u32::from(cpll_125),
        8,
        7,
        div_125.clamp(1, 128) - 1,
    );
    clksel_set(84, 7, 1, u32::from(cpll_50), 0, 7, div_50.clamp(1, 128) - 1);
}

/// Bring CPLL up to 1500 MHz (clk-rk3588.c rk3588_pll_rates
/// `RK3588_PLL_RATE(1500000000, 2, 250, 1, 0)`), following clk-pll.c
/// `rockchip_rk3588_pll_set_params`: mode slow → power down → m/p/s/k →
/// power up → wait PLL_CON(110) bit 15 LOCK → mode normal.  Registers:
/// PLL_CON(104..110) at CRU + n*4, MODE_CON0 (0x280) CPLL field [9:8].
/// Only called when CPLL is NOT already running (slow mode or powered
/// down), so no clock currently fed by a running CPLL changes rate.
/// Returns false on lock timeout (CPLL is then left in slow mode).
pub fn cpll_bring_up_1500() -> bool {
    cru_write(0x280, 0x3 << (8 + 16)); // slow (24 MHz bypass)
    cru_write(105 * 4, (1 << (13 + 16)) | (1 << 13)); // power down
    cru_write(104 * 4, (0x3FF << 16) | 250); // m
    cru_write(105 * 4, ((0x3F | (0x7 << 6)) << 16) | 2 | (1 << 6)); // p=2, s=1
    cru_write(106 * 4, 0xFFFF << 16); // k = 0
    cru_write(105 * 4, 1 << (13 + 16)); // power up
    let start = crate::arch::aarch64::counter_value();
    let to = crate::arch::aarch64::counter_frequency_hz() / 50; // 20 ms
    while cru_read(110 * 4) & (1 << 15) == 0 {
        if crate::arch::aarch64::counter_value().wrapping_sub(start) > to {
            return false;
        }
        core::hint::spin_loop();
    }
    cru_write(0x280, (0x3 << (8 + 16)) | (1 << 8)); // normal
    true
}

/// CPLL mode field (MODE_CON0 [9:8]: 0 slow, 1 normal, 2 deep slow) and
/// PWRDOWN bit, for the GMAC clock report.
pub fn cpll_running() -> bool {
    (cru_read(0x280) >> 8) & 0x3 == 1 && cru_read(105 * 4) & (1 << 13) == 0
}

/// Live CLKSEL_CON(83)/(84) words (GMAC 125M / 50M) for `gmac diag`.
pub fn gmac1_ref_clock_regs() -> (u32, u32) {
    (
        cru_read(CLKSEL_CON_BASE + 83 * 4),
        cru_read(CLKSEL_CON_BASE + 84 * 4),
    )
}

/// RGMII delaylines (SYS_GRF GMAC_CON7 enables + GMAC_CON9 values, gmac1),
/// as dwmac-rk.c `rk3588_set_to_rgmii`: TX [7:0], RX [15:8].  Runtime
/// adjustable from `gmac delay` / `gmac sweep`.
pub fn gmac1_set_delays(tx: u8, rx: u8, tx_en: bool, rx_en: bool) {
    sys_grf_write(
        0x031C,
        (1u32 << (4 + 16)) | (u32::from(tx_en) << 4) | (1u32 << (5 + 16)) | (u32::from(rx_en) << 5),
    );
    sys_grf_write(
        0x0324,
        (0xFFFFu32 << 16) | u32::from(tx) | (u32::from(rx) << 8),
    );
}

/// Set the GMAC1 RGMII TX-clock divider in PHP_GRF `GRF_CLK_CON1` (0x0070),
/// field bits [8:7] (dwmac-rk.c `rk3588_init` case 1 `gmii_clk_sel_mask =
/// GENMASK_U16(8,7)`; encoding from `rk_gmac_rgmii_clk_div`: 0 = DIV1/125 MHz
/// for 1000M, 3 = DIV5/25 MHz for 100M, 2 = DIV50/2.5 MHz for 10M). The GMAC
/// TX clock must track the negotiated link speed; called by the net_gmac
/// driver after every PHY link readback.
pub fn gmac1_set_rgmii_clk_div(div: u32) {
    php_grf_write(0x0070, (0b11u32 << (7 + 16)) | ((div & 0b11) << 7));
}

/// Ungate the PCIe 2.1 x1 lane-2 root-complex clocks (pcie@fe190000 —
/// "pcie2x1l2" in the 5B DTS, mainline PCIE_1L2 numbering) and release its
/// resets. This is the port the Orange Pi 5B's OEM AP6275P WiFi module is
/// soldered onto. Clock/reset indices from mainline clk-rk3588.c /
/// got-rst-rk3588.c, cross-checked against the 5B DTS clock ids
/// (aclk_mst=324, aclk_slv=329, aclk_dbi=319, pclk=334, aux=339=CLK_PCIE_AUX4,
/// pipe=371=CLK_PCIE1L2_PIPE) and resets <298, 303> (pwr, pipe).
/// The aclk_pcie_root/bridge parents are CLK_IS_CRITICAL in mainline
/// (always-on), so only the per-controller gates are touched here.
pub fn enable_pcie1l2() {
    clk_enable(33, 6); // ACLK_PCIE_1L2_MSTR  = CLKGATE_CON(33) bit 6
    clk_enable(33, 11); // ACLK_PCIE_1L2_SLV = CLKGATE_CON(33) bit 11
    clk_enable(33, 1); // ACLK_PCIE_1L2_DBI  = CLKGATE_CON(33) bit 1
    clk_enable(34, 0); // PCLK_PCIE_1L2      = CLKGATE_CON(34) bit 0
    clk_enable(34, 5); // CLK_PCIE_AUX4      = CLKGATE_CON(34) bit 5
                       // SRST_PCIE4_POWER_UP = SOFTRST_CON(33) bit 1, SRST_P_PCIE4 =
                       // SOFTRST_CON(34) bit 0 (Rockchip numbers the 1L2 controller "PCIE4";
                       // got-rst-rk3588.c). Pulse so LTSSM starts clean.
    softrst_assert(33, 1);
    softrst_deassert(33, 1);
    softrst_assert(34, 0);
    softrst_deassert(34, 0);
}

/// Orange Pi 5 Plus PCIe 2.0 x1 controllers (2026-12-16, BOARD-UNVERIFIED).
/// `idx` 0 = pcie2x1l0 (Wi-Fi, combphy1), 1 = pcie2x1l1 (right RJ45,
/// combphy2), 2 = pcie2x1l2 (left RJ45, combphy0). Gate/reset positions from
/// mainline clk-rk3588.c / rst-rk3588.c (indices in the 5 Plus DTS):
///   DBI 32/15 33/0 33/1, MSTR 33/4..6, SLV 33/9..11, PCLK 33/14 33/15 34/0,
///   AUX 34/3..5, PIPE l2 38/13 l0 38/14 l1 38/15.
#[cfg(feature = "board-orangepi-5-plus")]
const PCIE_X1_GATES: [[(usize, u32); 6]; 4] = [
    [(32, 15), (33, 4), (33, 9), (33, 14), (34, 3), (38, 14)],
    [(33, 0), (33, 5), (33, 10), (33, 15), (34, 4), (38, 15)],
    [(33, 1), (33, 6), (33, 11), (34, 0), (34, 5), (38, 13)],
    // pcie3x4: DTS ids dbi 315, mst 320, slv 325, pclk 330, aux 335 follow
    // the same rows; CLK_PCIE_4L_PIPE = CLKGATE_CON(39) b0.
    [(32, 13), (33, 2), (33, 7), (33, 12), (34, 1), (39, 0)],
];
/// (power-up reset, pipe reset) per controller: SRST_PCIEn_POWER_UP and
/// SRST_P_PCIEn (rst-rk3588.c).
#[cfg(feature = "board-orangepi-5-plus")]
const PCIE_X1_RESETS: [[(usize, u32); 2]; 4] = [
    [(32, 15), (33, 14)],
    [(33, 0), (33, 15)],
    [(33, 1), (34, 0)],
    [(32, 13), (33, 12)],
];

#[cfg(feature = "board-orangepi-5-plus")]
pub fn pcie_x1_reset(idx: usize, assert: bool) {
    for &(r, b) in &PCIE_X1_RESETS[idx] {
        if assert {
            softrst_assert(r, b);
        } else {
            softrst_deassert(r, b);
        }
    }
}

#[cfg(feature = "board-orangepi-5-plus")]
pub fn pcie_x1_clocks_on(idx: usize) {
    for &(r, b) in &PCIE_X1_GATES[idx] {
        clk_enable(r, b);
    }
    // Shared PCIe DMA path (2026-12-16 research, clk-rk3588.c /
    // rst-rk3588.c): ACLK_PCIE_BRIDGE CLKGATE_CON(32) b8 and ACLK_MMU_PCIE
    // CLKGATE_CON(34) b7, reset SOFTRST_CON(34) b7. Not needed for DBI, needed
    // for endpoint DMA (NVMe queues, NIC rings). Idempotent.
    clk_enable(32, 8);
    clk_enable(34, 7);
    softrst_deassert(34, 7);
}

/// Combo PHY `phy` (0..=2) clocks for PCIe: PCLK_PHP_ROOT 32/0, the PHY APB
/// gate PHP_CLKGATE_CON(0) bit 5+phy, the pipe-PHY gates CON(38) b3..8 and
/// CON(37) b0..2, and the reference: PPLL/div when `pll_div` is `Some`
/// (CLKSEL_CON(176)[5:0] PHY0, [11:6] PHY1, CLKSEL_CON(177)[5:0] PHY2, gate
/// CON(77) b3+phy, mux CLKSEL_CON(177) b6+phy = 1), else xin24m (gate CON(77)
/// b phy, mux 0). The divider is set before the mux moves.
#[cfg(feature = "board-orangepi-5-plus")]
pub fn combphy_pcie_clocks_on(phy: u32, pll_div: Option<u32>) {
    clk_enable(32, 0);
    cru_write(PHP_CRU_OFFSET + CLKGATE_CON_BASE, 1u32 << (5 + phy + 16));
    for b in 3..=8 {
        clk_enable(38, b);
    }
    for b in 0..=2 {
        clk_enable(37, b);
    }
    match pll_div {
        Some(div) => {
            let v = div.saturating_sub(1) & 0x3F;
            let (reg, shift) = match phy {
                0 => (176, 0),
                1 => (176, 6),
                _ => (177, 0),
            };
            cru_write(
                CLKSEL_CON_BASE + reg * 4,
                (0x3F << (shift + 16)) | (v << shift),
            );
            clk_enable(77, 3 + phy);
            cru_write(
                CLKSEL_CON_BASE + 177 * 4,
                (1u32 << (6 + phy + 16)) | (1 << (6 + phy)),
            );
        }
        None => {
            clk_enable(77, phy);
            cru_write(CLKSEL_CON_BASE + 177 * 4, 1u32 << (6 + phy + 16));
        }
    }
}

/// SNPS pcie30phy: PCLK_PCIE30PHY = PHP_CLKGATE_CON(0) b8, SRST_PCIE30_PHY
/// = PHP SOFTRST_CON(0) b10, SRST_P_PCIE3_PHY (apb) b8 kept released.
/// Also CLK_PHP_ROOT pipe gate 32/0. Positions after the combphy rows of the
/// same registers (clk/rst-rk3588.c); BOARD-UNVERIFIED.
#[cfg(feature = "board-orangepi-5-plus")]
pub fn pcie30phy_clock_reset(assert: bool) {
    clk_enable(32, 0);
    cru_write(PHP_CRU_OFFSET + CLKGATE_CON_BASE, 1u32 << (8 + 16));
    cru_write(PHP_CRU_OFFSET + SOFTRST_CON_BASE, 1u32 << (8 + 16));
    let v = if assert { 1u32 << 10 } else { 0 };
    cru_write(PHP_CRU_OFFSET + SOFTRST_CON_BASE, (1u32 << (10 + 16)) | v);
}

/// Combo PHY resets: SRST_REF_PIPE_PHYn = SOFTRST_CON(77) b6+n ("phy"),
/// SRST_P_PCIE2_PHYn = PHP SOFTRST_CON(0) b5+n ("apb", always released so
/// the registers can be written with the PHY held in reset).
#[cfg(feature = "board-orangepi-5-plus")]
pub fn combphy_pcie_reset(phy: u32, assert: bool) {
    cru_write(PHP_CRU_OFFSET + SOFTRST_CON_BASE, 1u32 << (5 + phy + 16));
    if assert {
        softrst_assert(77, 6 + phy);
    } else {
        softrst_deassert(77, 6 + phy);
    }
}

/// Full GMAC1 board bring-up: clocks, reset, PHP_GRF interface/delay select,
/// RGMII pinmux, and the RTL8211F reset pulse. Must run BEFORE any GMAC1 MMIO
/// access (net_gmac_rk3588::probe) — touching the block with gated clocks
/// stalls the bus with no abort (same failure class as the unclocked-GPIO
/// hang, hardware-hit 2026-07-02).
pub fn enable_gmac1() {
    // 1. Functional clocks (clk-rk3588.c "php" section):
    //    CLK_GMAC_125M: COMPOSITE at CLKSEL_CON(83), mux bit 15
    //    (gpll_cpll_p: 1 = CPLL = 1500 MHz), div bits [14:8] reg = div-1 →
    //    1500/12 = 125 MHz; gate CLKGATE_CON(35) bit 5.
    //    CLK_GMAC_50M (DTS clk_mac_ref): CLKSEL_CON(84) mux bit 7 = CPLL,
    //    div bits [6:0] = 30-1 → 1500/30 = 50 MHz; gate CLKGATE_CON(35) bit 6.
    clksel_set(83, 15, 1, 1, 8, 7, 11);
    clk_enable(35, 5);
    clksel_set(84, 7, 1, 1, 0, 7, 29);
    clk_enable(35, 6);
    //    Bus clocks: PCLK_GMAC1 = CLKGATE_CON(32) bit 4,
    //    ACLK_GMAC1 = CLKGATE_CON(32) bit 11 (parents pclk_php_root /
    //    aclk_mmu_php are CLK_IS_CRITICAL upstream roots).
    clk_enable(32, 4);
    clk_enable(32, 11);
    //    SRST_A_GMAC1 = SOFTRST_CON(32) bit 11 (got-rst-rk3588.c
    //    `RK3588_CRU_RESET_OFFSET(SRST_A_GMAC1, 32, 11)`); pulse it so the
    //    block starts from a known state regardless of loader leftovers.
    softrst_assert(32, 11);
    softrst_deassert(32, 11);

    // 2. PHP_GRF: interface select + clock select + RGMII delaylines
    //    (dwmac-rk.c rk3588_ops, gmac1 = id 1).
    //    GRF_GMAC_CON0 (0x0008): PHY intf sel field bits [11:9], RGMII = 1
    //    (common.h PHY_INTF_SEL_RGMII; mask GENMASK_U16(11,9)).
    php_grf_write(0x0008, (0b111u32 << (9 + 16)) | (1u32 << 9));
    //    GRF_CLK_CON1 (0x0070): io_clksel bit 9 = 1 → TX clock from the CRU
    //    (5B DTS clock_in_out = "output"; rk3588 encodes 0=IO,1=CRU via
    //    io_clksel_cru_mask BIT_U16(9)); gmii clk div bits [8:7] = 0 (DIV1,
    //    125 MHz initial); rmii_gate_en bit 6 = 0 (clock UNGATED —
    //    dwmac-rk.c `gmac_clk_enable` runs `rk_ungate_rmii_clock` right
    //    after the io_clksel write; this file never cleared it before
    //    2026-11-20, a candidate for the board's zero-frames TX); rmii_mode
    //    bit 5 = 0 (RGMII, not RMII).
    php_grf_write(
        0x0070,
        (1u32 << (9 + 16))
            | (1u32 << 9)
            | (0b11u32 << (7 + 16))
            | (1u32 << (6 + 16))
            | (1u32 << (5 + 16)),
    );
    //    GRF_GMAC_CON7 (0x031C): enable the TX (bit 2*id+2 = 4) and RX
    //    (bit 2*id+3 = 5) delaylines — mainline enables both unconditionally;
    //    the RX value below is 0 so the PHY's internal delay dominates.
    sys_grf_write(
        0x031C,
        (1u32 << (4 + 16)) | (1u32 << 4) | (1u32 << (5 + 16)) | (1u32 << 5),
    );
    //    GRF_GMAC_CON9 (0x0324, gmac1): TX delay = 0x42 (5B DTS tx_delay —
    //    phy-mode = "rgmii-rxid" puts the RX delay inside the RTL8211F, the
    //    MAC supplies TX), RX delay = 0. Fields: TX [7:0], RX [15:8]
    //    (RK3588_GMAC_CLK_TX_DL_CFG / _RX_DL_CFG).
    sys_grf_write(0x0324, (0xFFu32 << 16) | 0x42 | (0xFFu32 << 24));

    // 3. RGMII pinmux — exactly the 5B DTS pinctrl-0 set (gmac1-miim,
    //    gmac1-tx-bus2, gmac1-rx-bus2, gmac1-rgmii-clk, gmac1-rgmii-bus):
    //    GPIO3 pins 0-5, 7-9, 11-13, 18-19, ALL mux function 1
    //    (rockchip,pins = <3 RK_PAx 1 0x111> …). Pins 6, 10, 14-17 belong to
    //    groups NOT in pinctrl-0 (txer/clkinout/PTP) and stay unmuxed.
    //    BUS_IOC convention per this file (0x20 per bank): GPIO3A_L = 0x8060.
    ioc_write(0x8060, (0xFFFFu32 << 16) | 0x1111); // A_L: pins 0-3 (rgmii-bus) func 1
    ioc_write(0x8064, (0xF0FFu32 << 16) | 0x1011); // A_H: pins 4,5,7 (rgmii-clk, rx-bus2 bit0)
    ioc_write(0x8068, (0xF0FFu32 << 16) | 0x1011); // B_L: pins 8,9,11 (rx-bus2, tx-bus2 bit0)
    ioc_write(0x806C, (0x00FFu32 << 16) | 0x0011); // B_H: pins 12,13 (tx-bus2)
    ioc_write(0x8070, (0xFF00u32 << 16) | 0x1100); // C_L: pins 18,19 = C2/C3 (MDC/MDIO)

    // 4. RTL8211F reset pulse: GPIO3_B2 (pin 10), ACTIVE LOW, 20 ms assert /
    //    100 ms deassert per the 5B DTS. Defensive PCLK_GPIO3 ungate first
    //    (CLKGATE_CON(17) bit 2 — MMIO on an unclocked bank hangs the bus).
    //    GPIO v2 register scheme (gpio_rk3588.rs): DR_L = +0x00, DDR_L =
    //    +0x08, HIWORD write-enable in bits [31:16].
    clk_enable(17, 2);
    unsafe {
        let dr = (GPIO3_BASE + 0x00) as *mut u32;
        let ddr = (GPIO3_BASE + 0x08) as *mut u32;
        ddr.write_volatile((1u32 << (10 + 16)) | (1u32 << 10)); // pin 10 = output
        dr.write_volatile(1u32 << (10 + 16)); // drive LOW (assert reset)
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 50); // 20 ms
        dr.write_volatile((1u32 << (10 + 16)) | (1u32 << 10)); // drive HIGH (release)
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 10);
        // 100 ms
    }
}

/// Ungate the USB host clock tree (TRM §5; mainline `clk-rk3588.c` "usb"
/// section and the usb3otg2 entries). The kernel previously never touched
/// these gates — each USB controller worked only because the boot chain
/// happened to leave its clocks ungated, which is exactly how "only one USB
/// port works" happens once a loader gates the unused ones.
///
/// Main CRU CLKGATE_CON42 (GATE_SET_TO_DISABLE: data bit 0 = clock on):
///   0  aclk_usb_root          7  aclk_usb3otg1
///   1  hclk_usb_root          8  suspend_clk_usb3otg1
///   2  aclk_usb (link)        9  ref_clk_usb3otg1
///   3  hclk_usb (link)       10  hclk_host0
///   4  aclk_usb3otg0         11  hclk_host_arb0
///   5  suspend_clk_usb3otg0  12  hclk_host1
///   6  ref_clk_usb3otg0      13  hclk_host_arb1
/// CLKGATE_CON35 (usb3otg2 = the host-only DWC3 @ 0xFCD0_0000, blue Type-A):
///   7  aclk_usb3otg2   8  suspend_clk_usb3otg2
///   9  ref_clk_usb3otg2   10  clk_utmi_otg2
pub fn enable_usb() {
    // One hiword-masked write per register: bits [16+n] are the per-bit
    // write enables, data bits stay 0 (ungated).
    cru_write(CLKGATE_CON_BASE + 42 * 4, 0x3FFF_0000);
    cru_write(CLKGATE_CON_BASE + 35 * 4, 0x0780_0000);
}

/// PHP-top CRU ("PHPTOPCRU") — the block at CRU + 0x8000 that holds PPLL and
/// the combo-PHY APB gates/resets (clk.h `RK3588_PHP_CRU_BASE`).
const PHP_CRU_OFFSET: usize = 0x8000;

/// PPLL state for the combo-PHY reference choice: (locked, CON0, CON1, CON2).
/// `RK3588_PMU_PLL_CON(128)` = PHP CRU + 128×4 (clk-rk3588.c `[ppll]`);
/// lock = CON6 bit 15 (clk-pll.c `RK3588_PLLCON6_LOCK_STATUS`). Read-only.
#[cfg(feature = "soc-rk3588")]
pub fn ppll_state() -> (bool, u32, u32, u32) {
    let base = PHP_CRU_OFFSET + 128 * 4;
    (
        cru_read(base + 6 * 4) & (1 << 15) != 0,
        cru_read(base),
        cru_read(base + 4),
        cru_read(base + 8),
    )
}

/// Clocks of combphy2 and of the host2 controller's pipe input (2026-12-07,
/// BOARD-UNVERIFIED). Positions from mainline clk-rk3588.c:
///   PCLK_PHP_ROOT              CLKGATE_CON(32) b0   (PHY "pipe" clock)
///   PCLK_PCIE_COMBO_PIPE_PHY2  PHP_CLKGATE_CON(0) b7 (PHY "apb")
///   CLK_REF_PIPE_PHY2_OSC_SRC  CLKGATE_CON(77) b2   (xin24m)
///   CLK_REF_PIPE_PHY2_PLL_SRC  CLKSEL_CON(177)[5:0] div, CLKGATE_CON(77) b5
///   CLK_REF_PIPE_PHY2          CLKSEL_CON(177) b8 mux, 0 = osc, 1 = pll
///   CLK_PIPEPHY2_PIPE_U3_G     CLKGATE_CON(38) b9   (dwc3 "pipe")
/// The source is ungated and its divider set BEFORE the mux moves to it.
#[cfg(feature = "board-orangepi-5b")]
pub fn combphy2_clocks_on(plan: crate::drivers::combphy_rk3588::RefClk) {
    use crate::drivers::combphy_rk3588::RefClk;
    clk_enable(32, 0);
    cru_write(PHP_CRU_OFFSET + CLKGATE_CON_BASE, 1u32 << (7 + 16));
    match plan {
        RefClk::Pll100 { div } => {
            cru_write(
                CLKSEL_CON_BASE + 177 * 4,
                (0x3F << 16) | (div.saturating_sub(1) & 0x3F),
            );
            clk_enable(77, 5);
            cru_write(CLKSEL_CON_BASE + 177 * 4, (1u32 << (8 + 16)) | (1 << 8));
        }
        RefClk::Osc24 => {
            clk_enable(77, 2);
            cru_write(CLKSEL_CON_BASE + 177 * 4, 1u32 << (8 + 16));
        }
    }
    clk_enable(38, 9);
}

/// combphy2 resets (rst-rk3588.c): SRST_REF_PIPE_PHY2 = SOFTRST_CON(77) b8
/// ("phy"), SRST_P_PCIE2_PHY2 = PHP SOFTRST_CON(0) b7 ("apb"). The APB reset
/// is always released here — the PHY registers must be writable while the
/// PHY itself is held in reset.
#[cfg(feature = "board-orangepi-5b")]
pub fn combphy2_phy_reset(assert: bool) {
    cru_write(PHP_CRU_OFFSET + SOFTRST_CON_BASE, 1u32 << (7 + 16));
    if assert {
        softrst_assert(77, 8);
    } else {
        softrst_deassert(77, 8);
    }
}

/// Hardware JPEG decoder (`jpegd@fdb90000`, 2026-12-07) clocks. Gates from
/// mainline clk-rk3588.c: ACLK_VDPU_ROOT CON(44) b0, HCLK_VDPU_ROOT CON(44)
/// b2, ACLK_JPEG_DECODER_ROOT CON(44) b3, ACLK_JPEG_DECODER_PRE (link)
/// CON(44) b7, ACLK_JPEG_DECODER CON(45) b2, HCLK_JPEG_DECODER CON(45) b3.
/// The rate is left as the boot loader set it. PD_VDPU is shared with RGA2,
/// which the display path already runs. BOARD-UNVERIFIED.
pub fn jpegd_clocks_on() {
    for (reg, bit) in [(44, 0), (44, 2), (44, 3), (44, 7), (45, 2), (45, 3)] {
        clk_enable(reg, bit);
    }
}

/// Pulse the decoder's resets (rst-rk3588.c: SRST_A_JPEG_DECODER CON(45) b2,
/// SRST_H_JPEG_DECODER CON(45) b3; the bus-interface reset
/// SRST_A_JPEG_DECODER_BIU CON(44) b7 is only released).
pub fn jpegd_reset() {
    softrst_deassert(44, 7);
    softrst_assert(45, 2);
    softrst_assert(45, 3);
    for _ in 0..20_000 {
        core::hint::spin_loop();
    }
    softrst_deassert(45, 2);
    softrst_deassert(45, 3);
    for _ in 0..20_000 {
        core::hint::spin_loop();
    }
}

/// Enable the RK3588 NPU clock tree (all 3 cores) + power domain.
///
/// Register facts are taken VERBATIM from mainline `drivers/clk/rockchip/
/// clk-rk3588.c` (the NPU subtree). The previous implementation ungated
/// `CLKGATE_CON25` bits 0/1 — but RK3588 has **no NPU clock gates in CON25**
/// (those bits belong to other peripherals). With every real NPU gate left
/// closed the core never clocks, so the NPU version/id register reads 0 even
/// after the power domain reports ON. The correct gates, in parent→child order:
///
///   CON29 b0  HCLK_NPU_ROOT          (hclk root)
///   CON29 b1  CLK_NPU_DSU0           (scalable compute clock; parent of aclk_npuN)
///   CON29 b4  PCLK_NPU_ROOT          (apb root — register access)
///   CON30 b1  HCLK_NPU_CM0_ROOT      (cm0 root)
///   CON30 b6  ACLK_NPU0  / CON30 b8  HCLK_NPU0   (core 0, inside PD_NPUTOP)
///   CON27 b0  ACLK_NPU1  / CON27 b2  HCLK_NPU1   (core 1)
///   CON28 b0  ACLK_NPU2  / CON28 b2  HCLK_NPU2   (core 2)
///
/// SOFT-RESET: the NPU cores + bus-interface units are held in reset out of POR,
/// so even with power + clocks up the version/id register at base+0 reads 0 until
/// they are released. Reset bits are taken VERBATIM from mainline
/// `drivers/clk/rockchip/rst-rk3588.c` (`RK3588_CRU_RESET_OFFSET(SRST_*, reg, bit)`,
/// where `reg` is the SOFTRST_CON index, mirroring the gate-register layout):
///   CON29 b3 SRST_A_RKNN_DSU0  b5 SRST_P_NPUTOP_BIU  b13 SRST_P_NPU_GRF
///   CON30 b6 SRST_A_RKNN0 b7 _BIU  b8 SRST_H_RKNN0 b9 _BIU
///         b2 SRST_H_NPU_CM0_BIU  b3 SRST_F_NPU_CM0_CORE
///   CON27 b0 SRST_A_RKNN1 b1 _BIU  b2 SRST_H_RKNN1 b3 _BIU
///   CON28 b0 SRST_A_RKNN2 b1 _BIU  b2 SRST_H_RKNN2 b3 _BIU
/// The version read specifically needs SRST_P_NPUTOP_BIU (CON29 b5) released.
pub fn enable_npu() {
    let _ = power_on_pd_npu(); // power domain first; bounded polls, never hangs

    // NPU BODY/COMPUTE CLOCK SOURCE. The cores' ACLK (ACLK_NPU0/1/2) descend from
    // CLK_NPU_DSU0 (clk-rk3588.c: their parent is "clk_npu_dsu0"). On Linux this
    // scalable clock is owned by ATF via the SCMI mailbox (the rknpu dtsi lists
    // `clk_npu = <&scmi_clk SCMI_CLK_NPU>` @200MHz as its FIRST clock). Our
    // skeleton boot has NO ATF/PSCI at EL3, so there is no SCMI server to ask —
    // we must program the underlying CRU clock node directly, exactly what SCMI
    // would do. Without a running source on CLK_NPU_DSU0, the core logic (and the
    // VERSION register at base+0) is unclocked and reads 0 even with power,
    // PCLK/HCLK register-access clocks, and all soft-resets up.
    //
    // CLK_NPU_DSU0 = COMPOSITE(CLKSEL_CON73, mux@[9:7] w3, div@[6:2] w5,
    //   parents gpll_cpll_aupll_npll_spll_p). Select gpll (mux idx 0 — always
    //   running, it is the OS's general PLL) with a divider computed from the
    //   LIVE GPLL rate for a ~200 MHz default (the dtsi's SCMI_CLK_NPU
    //   target).  The previous fixed /6 assumed TF-A's GPLL=1188 MHz; on
    //   skeleton boots the BootROM leaves GPLL at 297 MHz, so the NPU was
    //   silently running at 49.5 MHz (2026-07-02 dwmmc-throughput finding).
    //   BOOT-SAFE target: <= 50 MHz (297 -> 49.5, 1188 -> 49.5) — the same
    //   effective rate the NPU has always run (and been validated) at on
    //   skeleton boots.  Nothing in this chain programs the RK8602 vdd_npu
    //   buck, so at boot the rail sits at its power-on default (unknown);
    //   raising the clock without voltage produced all-zero NPU job output
    //   on the 5B (2026-07-02 int8-selftest).  `npu clk <mhz>` is the
    //   explicit fast path — it sequences the OPP voltage FIRST.
    let gpll = gpll_rate_hz();
    let div = gpll.div_ceil(50_000_000).clamp(1, 32) as u32;
    clksel_set(73, 7, 3, 0 /* gpll */, 2, 5, div - 1);

    // Roots first — children inherit these as parents.
    clk_enable(29, 0); // HCLK_NPU_ROOT
    clk_enable(29, 1); // CLK_NPU_DSU0
    clk_enable(29, 4); // PCLK_NPU_ROOT
    clk_enable(30, 1); // HCLK_NPU_CM0_ROOT
                       // Per-core ACLK/HCLK.
    clk_enable(30, 6); // ACLK_NPU0
    clk_enable(30, 8); // HCLK_NPU0
    clk_enable(27, 0); // ACLK_NPU1
    clk_enable(27, 2); // HCLK_NPU1
    clk_enable(28, 0); // ACLK_NPU2
    clk_enable(28, 2); // HCLK_NPU2
                       // Release cores + BIUs from soft reset (mainline rst-rk3588.c).
    softrst_deassert(29, 3); // SRST_A_RKNN_DSU0
    softrst_deassert(29, 5); // SRST_P_NPUTOP_BIU  ← version-register access path
    softrst_deassert(29, 13); // SRST_P_NPU_GRF
    softrst_deassert(30, 6); // SRST_A_RKNN0
    softrst_deassert(30, 7); // SRST_A_RKNN0_BIU
    softrst_deassert(30, 8); // SRST_H_RKNN0
    softrst_deassert(30, 9); // SRST_H_RKNN0_BIU
    softrst_deassert(30, 2); // SRST_H_NPU_CM0_BIU
    softrst_deassert(30, 3); // SRST_F_NPU_CM0_CORE
    softrst_deassert(27, 0); // SRST_A_RKNN1
    softrst_deassert(27, 1); // SRST_A_RKNN1_BIU
    softrst_deassert(27, 2); // SRST_H_RKNN1
    softrst_deassert(27, 3); // SRST_H_RKNN1_BIU
    softrst_deassert(28, 0); // SRST_A_RKNN2
    softrst_deassert(28, 1); // SRST_A_RKNN2_BIU
    softrst_deassert(28, 2); // SRST_H_RKNN2
    softrst_deassert(28, 3); // SRST_H_RKNN2_BIU
}

/// Raise CLK_NPU_DSU0 to the fastest rate reachable WITHOUT touching the
/// RK8602 vdd_npu rail — the rail sits at its 800 mV power-on default
/// (npu_opp_table: 800 mV covers up to 900 MHz).  We request the 900 MHz OPP:
/// if the PVTPLL monitor is alive this uses PVTPLL, otherwise the set-rate
/// path falls back to measured-good GPLL/1 instead of muxing the NPU onto a
/// silent ring.  Boot leaves the NPU at the safe 49.5 MHz; the LLM engine
/// calls this at model-load so the first inference already runs fast.
/// Returns the achieved MHz.  Idempotent; safe post-boot only.
///
/// Does NOT raise voltage (needs the board's RK8602 rail bus, see
/// `with_npu_rail`, and could fail on a busy bus); a rail already at 800 mV
/// supports the 900 MHz OPP.
pub fn npu_boost_gpll_max() -> u32 {
    let selected = npu_pvtpll_selected_mhz();
    let mux_is_pvtpll = cru_read(CLKSEL_CON_BASE + 74 * 4) & 0x1 != 0;
    if crate::drivers::rknpu::clock_plan::npu_should_preserve_selected_pvtpll(
        selected,
        mux_is_pvtpll,
    ) {
        return selected;
    }
    npu_set_clk_mhz(900)
}

/// Run `f` on the I2C bus of the board's NPU core supply (`vdd_npu_s0`,
/// `boards::current().vdd_npu`): controller clocks on, the bus pads muxed
/// from the board table, controller initialised, all under that bus's lock.
/// `f` gets the bus and the table entry (address = `dev.addr`).  `None` =
/// the board names no rail (`vdd_npu: None`), a pad the IOC helpers cannot
/// mux, or the bus lock was not available: every caller reads that as "no
/// rail control".
///
/// 2026-12-17 (Orange Pi 5 Plus NPU at 12.9 tok/s): this used to be I2C2 +
/// `enable_i2c2_pins()` on every board.  That is the 5B/5 wiring (i2c2m0,
/// GPIO0_B7/C0); the 5 Plus / 5 Ultra put the same RK8602 on I2C1 (i2c1m2,
/// GPIO0_D4/D5, mainline rk3588-orangepi-5.dtsi), so every rail write there
/// went to an empty bus and `npu_boost_max` fell back to the 900 MHz
/// no-rail OPP at whatever voltage the buck powered up with.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub fn with_npu_rail<R>(
    f: impl FnOnce(&crate::drivers::i2c_rk3588::I2cBus, &crate::boards::I2cDev) -> R,
) -> Option<R> {
    let dev = crate::boards::current().vdd_npu?;
    enable_i2c(dev.bus); // pclk+clk gates, resets deasserted (idempotent)
    if !apply_pads(dev.bus_pads) {
        return None;
    }
    crate::drivers::i2c_rk3588::with_bus(dev.bus, |bus| {
        bus.init();
        f(bus, &dev)
    })
    .ok()
}

/// Set vdd_npu_s0 (the board table's RK8602, `with_npu_rail`) to `uv` and
/// enable, with readback verify.  fan53555.c recipe for
/// `fcs,suspend-voltage-selector = <1>` (checked by the table generator):
/// vsel reg 0x06 = (uv-500000)/6250, enable = reg 0x01 bit 7.  Returns false
/// on any comms/verify failure, on a board with no rail entry, or when the
/// i2c driver is compiled out.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub fn npu_rail_set_uv(uv: u32) -> bool {
    if !(500_000..=1_200_000).contains(&uv) {
        return false;
    }
    let vsel = ((uv - 500_000) / 6_250) as u8;
    // Whole set+enable+ramp+verify sequence under ONE bus lock section
    // (2026-11-04 hw-bus task 3): the ~2 ms ramp busy-wait is held inside so
    // no other user of the bus can interleave between program and readback.
    // Lock failure (Busy/InvalidBus) = comms failure = false, as before.
    let ok = with_npu_rail(|bus, dev| {
        let a = dev.addr;
        if bus.write_reg(a, 0x06, &[vsel]).is_err() {
            return false;
        }
        let mut en = [0u8; 1];
        let cur = bus.read_reg(a, 0x01, &mut en).is_ok();
        let en_val = if cur { en[0] | 0x80 } else { 0x80 };
        let _ = bus.write_reg(a, 0x01, &[en_val]);
        // Ramp 2300 uV/us per DTS; wait ~2 ms, then verify.
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 500);
        let mut vr = [0u8; 1];
        let mut er = [0u8; 1];
        bus.read_reg(a, 0x06, &mut vr).is_ok()
            && vr[0] == vsel
            && bus.read_reg(a, 0x01, &mut er).is_ok()
            && er[0] & 0x80 != 0
    })
    .unwrap_or(false);
    if ok {
        NPU_RAIL_SET_UV.store(uv, core::sync::atomic::Ordering::Relaxed);
    }
    ok
}

/// Last vdd_npu voltage `npu_rail_set_uv` programmed AND read back this
/// boot, in uV (0 = never set: the rail sits at its power-on value).
/// Reported by `npu status` as `rail_mv=` (2026-12-17).
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
static NPU_RAIL_SET_UV: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// See `NPU_RAIL_SET_UV`.
#[cfg(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
))]
pub fn npu_rail_set_uv_last() -> u32 {
    NPU_RAIL_SET_UV.load(core::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
)))]
pub fn npu_rail_set_uv(_uv: u32) -> bool {
    false
}

#[cfg(not(any(
    feature = "display-native-rk3588",
    feature = "display-native-rk3588s",
    feature = "board-orangepi-ai-station"
)))]
pub fn npu_rail_set_uv_last() -> u32 {
    0
}

/// Boost the NPU to the maximum OPP: vdd_npu → 850 mV, then the 1000 MHz
/// PVTPLL via the forced TF-A mux path.  Board evidence 2026-07-10: the
/// NPUGRF+0x24 status diagnostic reads 0 even when the ring is healthy
/// (forced 900 MHz passed the bit-exact int8-sweep 33/33 and full LLM
/// inference), so the checked `npu_set_clk_mhz` gate is a false negative
/// and would strand the NPU on the 594 MHz GPLL fallback.
///
/// Fallback ladder: rail set fails → forced 900 MHz PVTPLL (the 800 mV
/// power-on default covers that OPP); forced mux itself unavailable →
/// `npu_boost_gpll_max()`.  Returns the achieved MHz.  Idempotent; safe
/// post-boot only.
pub fn npu_boost_max() -> u32 {
    let selected = npu_pvtpll_selected_mhz();
    let mux_is_pvtpll = cru_read(CLKSEL_CON_BASE + 74 * 4) & 0x1 != 0;
    if mux_is_pvtpll && selected >= 1000 {
        return selected;
    }
    if npu_rail_set_uv(850_000) {
        let set = npu_set_clk_mhz_pvtpll_unchecked(1000);
        if set >= 1000 {
            return set;
        }
    }
    // Rail at its 800 mV power-on default → 900 MHz OPP, forced PVTPLL
    // (board-proven at this voltage).
    let set = npu_set_clk_mhz_pvtpll_unchecked(900);
    if set >= 900 {
        return set;
    }
    npu_boost_gpll_max()
}

// ── HDMI hdptx0 PHY clocks + resets ─────────────────────────────────────────
const PMU1_CRU_BASE: usize = CRU_BASE + 0x30000;

#[inline]
fn pmu1_cru_write(offset: usize, val: u32) {
    unsafe {
        ((PMU1_CRU_BASE + offset) as *mut u32).write_volatile(val);
    }
}

#[derive(Clone, Copy)]
pub enum Hdptx0Reset {
    Apb,
    Init,
    Cmn,
    Lane,
}

pub fn enable_hdptx0() {
    pmu1_cru_write(CLKGATE_CON_BASE + 4 * 4, 1u32 << (7 + 16)); // ungate ref (PMU CON4 b7)
    cru_write(CLKGATE_CON_BASE + 72 * 4, 1u32 << (5 + 16)); // ungate apb (CON72 b5)
}

/// Pin the HDPTX0 PHY reference clock (`CLK_USB2PHY_HDPTXRXPHY_REF`) to
/// `xin24m ÷ 1` = exactly 24.000 MHz, and return the prior register value.
///
/// Per the RK3588 CRU (`clk-rk3588.c`: `COMPOSITE(CLK_USB2PHY_HDPTXRXPHY_REF,
/// mux_24m_ppll_p, …, PMU_CLKSEL_CON(14), 14, 1 MFLAGS, 9, 5 DFLAGS, …)`) this
/// clock's source mux is `PMU_CLKSEL_CON14` bit 14 (0 = xin24m, 1 = ppll) and its
/// divider is bits [13:9]. The HDPTX ROPLL math HARDCODES FREF = 24 MHz in both
/// the mainline PHY driver (`rk_phy_hdptx_hdmi.c` `PLL_REF_CLK = 24000000`) and our
/// `hdptx_rk3588::ropll_calc` (`FREF = 24000`). We ungate this clock but the
/// boot-ROM / U-Boot can leave its mux on `ppll` or its divider != 1 — then FREF is
/// NOT 24 MHz, every ROPLL divider we program is correct for the WRONG reference,
/// and the TMDS lands a fraction of a percent off the target pixel clock. The PLL
/// still LOCKS (relative to its actual reference) and colours are correct, but the
/// monitor's recovered pixel clock is slightly wrong so the frame phase walks
/// continuously — the exact skew + crawl symptom that no PHY-register comparison
/// can catch. Armbian's clock framework sets this mux for us; our bare-metal path
/// must do it explicitly. Hi-word masked clear of bit14 + bits[13:9].
pub fn pin_hdptx0_ref_24m() -> u32 {
    let off = CLKSEL_CON_BASE + 14 * 4; // PMU_CLKSEL_CON14 (0x338)
    let before = unsafe { ((PMU1_CRU_BASE + off) as *const u32).read_volatile() };
    let mask = (1u32 << 14) | (0x1fu32 << 9);
    pmu1_cru_write(off, mask << 16); // write-enable mask in [31:16], value 0 in [15:0]
    before
}

fn hdptx0_reset(line: Hdptx0Reset, assert: bool) {
    // NOTE: this reset register mapping is UNVERIFIED. The OPi5B DTS lists the PHY
    // reset *logical* IDs (apb=538, init=611, cmn=612, lane=613), but RK3588 maps
    // those to physical SOFTRST_CON registers through rockchip_register_softrst's
    // table — NOT a simple id/16,id%16 decode (e.g. SRST_D_VOP0 = logical 413 but
    // sits at CON52.13). Without the verified LUT we leave the original mapping
    // unchanged: the PHY already locks + outputs correct colours from U-Boot/POR
    // state, so a clean reset is not required, and writing the wrong SOFTRST bits
    // would risk a regression. Revisit only with the decoded RK3588 reset table.
    let (pmu, reg, bit) = match line {
        Hdptx0Reset::Apb => (false, 72usize, 5u32),
        Hdptx0Reset::Init => (true, 3, 11),
        Hdptx0Reset::Cmn => (true, 3, 12),
        Hdptx0Reset::Lane => (true, 3, 13),
    };
    let offset = SOFTRST_CON_BASE + reg * 4;
    let val = (1u32 << (bit + 16)) | if assert { 1u32 << bit } else { 0 };
    if pmu {
        pmu1_cru_write(offset, val);
    } else {
        cru_write(offset, val);
    }
}

pub fn hdptx0_reset_assert(line: Hdptx0Reset) {
    hdptx0_reset(line, true);
}

pub fn hdptx0_reset_deassert(line: Hdptx0Reset) {
    hdptx0_reset(line, false);
}

const CLKSEL_CON_BASE: usize = 0x0300;

// ── HDMI TX1 / hdptx1 PHY (Orange Pi 5 Plus second HDMI output) ────────────
// 2026-12-16, BOARD-UNVERIFIED. Every line below is read from mainline Linux
// master (`drivers/clk/rockchip/clk-rk3588.c`, `rst-rk3588.c`), not guessed:
//   PCLK_HDPTX1            CLKGATE_CON72 b6      (pclk_top_root child)
//   CLK_USB2PHY_HDPTXRXPHY_REF  PMU_CLKGATE_CON4 b7 — the SAME 24 MHz ref clock
//                          both PHYs list as "ref" (already ungated for PHY0)
//   SRST_P_HDPTX1          SOFTRST_CON72 b6      (apb)
//   SRST_HDPTX1_INIT       PMU1 SOFTRST_CON3 b15
//   SRST_HDPTX1_CMN        PMU1 SOFTRST_CON4 b0
//   SRST_HDPTX1_LANE       PMU1 SOFTRST_CON4 b1
// The HDPTX0 entries in the same table (SRST_P_HDPTX0 72/5, PMU1 3/11..13) are
// exactly what `hdptx0_reset` already writes, so the PHY1 mapping follows the
// same, now table-checked, decode.

/// Ungate the HDPTX1 PHY clocks (ref = shared PMU CON4 b7, apb = CON72 b6).
pub fn enable_hdptx1() {
    pmu1_cru_write(CLKGATE_CON_BASE + 4 * 4, 1u32 << (7 + 16)); // ref (shared with PHY0)
    cru_write(CLKGATE_CON_BASE + 72 * 4, 1u32 << (6 + 16)); // PCLK_HDPTX1 (CON72 b6)
}

/// Assert / de-assert one HDPTX1 PHY reset line (see the table above).
pub fn hdptx1_reset(line: Hdptx0Reset, assert: bool) {
    let (pmu, reg, bit) = match line {
        Hdptx0Reset::Apb => (false, 72usize, 6u32),
        Hdptx0Reset::Init => (true, 3, 15),
        Hdptx0Reset::Cmn => (true, 4, 0),
        Hdptx0Reset::Lane => (true, 4, 1),
    };
    let offset = SOFTRST_CON_BASE + reg * 4;
    let val = (1u32 << (bit + 16)) | if assert { 1u32 << bit } else { 0 };
    if pmu {
        pmu1_cru_write(offset, val);
    } else {
        cru_write(offset, val);
    }
}

/// Clocks, resets and pins of the HDMI TX1 controller (`hdmi1: hdmi@fdea0000`).
/// Mainline clocks for the node (rk3588-extra.dtsi): PCLK_HDMITX1 CON61 b2,
/// CLK_HDMITX1_EARC CON61 b6, CLK_HDMITX1_REF CON61 b7, CLK_HDMIHDP1 CON73 b13,
/// HCLK_VO1 (the VO1 root, opened by `enable_hdmitx0`). Resets SRST_P_HDMITX1
/// 61/2, SRST_HDMITX1_REF 61/7, SRST_HDMIHDP1 73/13. The VO1 power domain and
/// the VO1 root gates are shared with TX0, so this runs `enable_hdmitx0` first
/// (idempotent: gate/reset writes are hiword-masked and only ever OPEN TX0 —
/// nothing TX0 depends on is closed here).
pub fn enable_hdmitx1() {
    enable_hdmitx0();
    configure_hdmi1_tx_pins();
    clk_enable(61, 2); // PCLK_HDMITX1
    clk_enable(61, 6); // CLK_HDMITX1_EARC
    clk_enable(61, 7); // CLK_HDMITX1_REF
    clk_enable(73, 13); // CLK_HDMIHDP1
    softrst_deassert(61, 2); // SRST_P_HDMITX1
    softrst_deassert(61, 7); // SRST_HDMITX1_REF
    softrst_deassert(73, 13); // SRST_HDMIHDP1
    softrst_deassert(52, 15); // SRST_D_VOP2HDMI_BRIDGE1 (rst-rk3588.c 52/15)
}

/// HDMI TX1 pads from the board table (2026-12-16: the board DT's `&hdmi1`
/// `pinctrl-0`).  On the 5 Plus that is hdmim2_tx1_cec GPIO3_C4, hdmim0_tx1_hpd
/// GPIO1_A6, hdmim1_tx1_scl GPIO3_C6, hdmim1_tx1_sda GPIO3_C5, all func 5 -
/// the same nibbles the hand-coded version wrote (0x8024 0x0f00_0500, GPIO3C_H
/// 0x8074 0x0fff_0555).  No drive-strength/pull programming (pcfg_* left at
/// reset) - BOARD-UNVERIFIED.  A board without HDMI1 in its DT muxes nothing.
pub fn configure_hdmi1_tx_pins() -> bool {
    configure_hdmi_tx_pins(1)
}

/// Mux one HDMI TX port's pads (board table; `false` = port not on this board
/// or a pad refused, see `apply_pads`).
pub fn configure_hdmi_tx_pins(id: u8) -> bool {
    match crate::boards::current().hdmi_tx(id) {
        Some(tx) => apply_pads(tx.pads),
        None => false,
    }
}

/// Reparent dclk_vop1 onto clk_hdmiphy_pixel1 (HDPTX1's PLL output), gating it
/// across the switch like `route_dclk_vop0_to_hdmiphy0`. Mainline
/// `clk-rk3588.c`: `COMPOSITE_NODIV(DCLK_VOP1, "dclk_vop1", dclk_vop1_p, ...,
/// RK3588_CLKSEL_CON(112), 9, 2, ..., RK3588_CLKGATE_CON(53), 0)` with
/// `dclk_vop1_p = { dclk_vop1_src, clk_hdmiphy_pixel0, clk_hdmiphy_pixel1 }`
/// → CLKSEL_CON112[10:9] = 2. SRST_D_VOP1 (53/0) is released afterwards.
/// 2026-12-16, BOARD-UNVERIFIED.
pub fn route_dclk_vop1_to_hdmiphy1() {
    clk_disable(53, 0);
    cru_write(
        CLKSEL_CON_BASE + 112 * 4,
        ((0x3u32 << 9) << 16) | (2u32 << 9),
    );
    clk_enable(53, 0);
    softrst_deassert(53, 0); // SRST_D_VOP1
}

/// Read back the dclk_vop1 mux (CLKSEL_CON112[10:9]); 2 = clk_hdmiphy_pixel1.
pub fn dclk_vop1_mux() -> u32 {
    (cru_read(CLKSEL_CON_BASE + 112 * 4) >> 9) & 0x3
}

/// Gate dclk_vop1 off (used by `hdmi1 off`).
pub fn gate_dclk_vop1() {
    clk_disable(53, 0);
}

pub fn route_dclk_vop0_to_hdmiphy0() {
    // Gate dclk_vop0 (CLKGATE_CON52 bit13) OFF before switching its parent mux,
    // so the CLKSEL_CON112[8:7] flip (dclk_vop0_src -> clk_hdmiphy_pixel0) lands
    // while the downstream pixel clock is PARKED. Switching the mux on a live,
    // running dclk is NOT glitch-free: it shifts the VOP2 pixel-emit phase by a
    // fraction of a line, which on hardware shows as a per-line shear (static
    // phase error) + flutter (phase drift / relock) even though the mean pixel
    // rate stays 148.5 MHz and the monitor still locks. Re-gate ON afterwards so
    // VP0 gets a clean clock on the new parent.
    clk_disable(52, 13);
    cru_write(
        CLKSEL_CON_BASE + 112 * 4,
        ((0x3u32 << 7) << 16) | (1u32 << 7),
    );
    clk_enable(52, 13);
}

/// Read back the dclk_vop0 mux selection (CLKSEL_CON112 bits [8:7]).
///   0b01 = clk_hdmiphy_pixel0  (correct: phase-locked to the HDMI TMDS)
///   0b00 = dclk_vop0_src (gpll/8) — free-running, NOT locked to TMDS → shear/flutter
/// Diagnostic: confirms `route_dclk_vop0_to_hdmiphy0`'s hiword-masked mux write
/// physically took effect.
pub fn dclk_vop0_mux() -> u32 {
    (cru_read(CLKSEL_CON_BASE + 112 * 4) >> 7) & 0x3
}

/// HDMI TX0 pads from the board table (2026-12-16: the board DT's `&hdmi0`
/// `pinctrl-0`, hdmim0_tx0_{cec,hpd,scl,sda} = GPIO4_C1, GPIO1_A5, GPIO4_B7,
/// GPIO4_C0, func 5 on the 5B / 5 Plus / AI Station).  Identical register
/// state to the hand-coded writes it replaces (0x8024 0x00f0_0050, 0x808C
/// 0xf000_5000, 0x8090 0x00ff_0055 - C0 and C1 now as two hiword writes).
/// A board whose DT leaves HDMI0 disabled (5 Ultra) muxes nothing.
pub fn configure_hdmi0_tx_pins() -> bool {
    configure_hdmi_tx_pins(0)
}

// `mux_hdmi0_enable_gpio` / `mux_hdmi1_enable_gpio` /
// `mux_opi5plus_hdmi_tx_on_gpio` (removed 2026-12-16): the HDMI TX enable
// ("tx_on") pins are now the board table's `HdmiTx::frl_enable` and are muxed
// with `mux_gpio` (`hdmi_hotplug_rk3588::tx_on_tmds`).  History kept: the 5B
// pin GPIO4_B6 (vendor DT `enable-gpios = <&gpio4 RK_PB6 GPIO_ACTIVE_HIGH>`,
// mainline `frl-enable-gpios = <&gpio4 RK_PB6 GPIO_ACTIVE_LOW>` - the same
// physical HIGH for TMDS) mirrors the board-verified skeleton
// `board_hdmi0_enable` (boot/rk3588-skeleton/src/main.rs:527): BUS_IOC
// GPIO4B_H 0x808C, B6 nibble [11:8] only, so the B7 hdmitx nibble is never
// touched; the 5 Plus pins are GPIO4_B1 / GPIO4_B2 (GPIO4B_L 0x8088).  The
// runtime hotplug path needs the mux on images whose boot modeset is
// crash-gated off (board-local-llm, 2026-10-27).

const PMU_BASE: usize = 0xFD8D_8000;
const PMU_PWR: usize = 0x14c;
const PMU_REQ: usize = 0x10c;
const PMU_IDLE: usize = 0x120;
const PMU_ACK: usize = 0x118;
const PMU_REPAIR_STATUS: usize = 0x290;

#[inline]
fn pmu_r(off: usize) -> u32 {
    unsafe { ((PMU_BASE + off) as *const u32).read_volatile() }
}

#[inline]
fn pmu_w(off: usize, val: u32) {
    unsafe { ((PMU_BASE + off) as *mut u32).write_volatile(val) }
}

/// PMU power words for the bus-priority up-check (`noc_qos::domain_up`):
/// `(repair_status 0x290, pwr_gate_sts 0x180)`.  Read-only.
pub fn pmu_power_words() -> (u32, u32) {
    (pmu_r(PMU_REPAIR_STATUS), pmu_r(0x180))
}

/// VOP2 bring-up diagnostics (`vga vop`): PMU BIU idle request / ack / idle
/// status words and CRU CLKGATE_CON52 / SOFTRST_CON52 (VOP clocks + resets).
pub fn vop_power_diag() -> [u32; 6] {
    [
        pmu_r(PMU_REQ),
        pmu_r(PMU_ACK),
        pmu_r(PMU_IDLE),
        cru_read(CLKGATE_CON_BASE + 52 * 4),
        cru_read(SOFTRST_CON_BASE + 52 * 4),
        cru_read(CLKSEL_CON_BASE + 110 * 4),
    ]
}

pub fn pd_vo1_repair_status() -> u32 {
    pmu_r(PMU_REPAIR_STATUS)
}

pub fn power_on_pd_vo1() {
    const ON: u32 = 1 << 18;
    if pmu_r(PMU_REPAIR_STATUS) & ON != 0 {
        return;
    }
    pmu_w(PMU_PWR + 0x4, 1u32 << (3 + 16));
    let mut spins = 0u32;
    while pmu_r(PMU_REPAIR_STATUS) & ON == 0 {
        spins += 1;
        if spins > 1_000_000 {
            break;
        }
        core::hint::spin_loop();
    }
    pmu_w(PMU_REQ + 0x4, 1u32 << (0 + 16));
    spins = 0;
    while (pmu_r(PMU_ACK) & (1 << 16)) != 0 || (pmu_r(PMU_IDLE) & (1 << 16)) != 0 {
        spins += 1;
        if spins > 1_000_000 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Power up the SoC-level PD_VOP domain via the PMU AND power-cycle its INTERNAL MEMORY
/// (the VOP2 window line-buffer SRAM). ATF powers the domain LOGIC (registers respond, the
/// dclk background renders, HDMI carries signal) but leaves the line-buffer SRAM gated, so
/// the window composites NOTHING while the background works — and once a window is *enabled*
/// (via the hiword-masked WIN_ENABLE) its fetch has nowhere to buffer, stalling the whole
/// pipeline → no signal. This is a FAITHFUL port of petabyt's rk3588_init_power_domains +
/// power_up(PD_VOP) + power_up_memory. The previous version had three bugs vs that
/// reference: it polled bisr_sts (0x290 b16) instead of pwr_gate_sts[0] (0x180 b17) for the
/// domain-up wait, never enabled hardware SRAM self-repair (bisr_con) or automatic BIU
/// (biu_auto_con), and only ungated (no power-cycle) the memory. Offsets relative to
/// PMU_BASE (0xFD8D8000); sftcon/gate-con regs are HIWORD-masked, status/con regs are full.
pub fn power_on_pd_vop() {
    // GLOBAL (petabyt does this ONCE before any power-up; full 32-bit writes):
    //  - bisr_con[1..3]=0xffffffff : enable hardware built-in self-repair of on-chip SRAM.
    //    Without it the VOP line-buffer powers up UNREPAIRED and the fetch stalls.
    //  - biu_auto_con[0..1]=0xffffffff : automatic bus-interface-unit idle/clock management,
    //    replacing the by-hand bus-idle de-assert the old code did (and which fought ATF).
    pmu_w(0x204, 0xffff_ffff); // bisr_con[1]
    pmu_w(0x208, 0xffff_ffff); // bisr_con[2]
    pmu_w(0x20c, 0xffff_ffff); // bisr_con[3]
    pmu_w(0x128, 0xffff_ffff); // biu_auto_con[0]
    pmu_w(0x12c, 0xffff_ffff); // biu_auto_con[1]

    // POWER UP PD_VOP domain logic (idempotent if ATF already did): clear the HW and SW
    // power-down request bits (hiword-masked), then wait pwr_gate_sts[0] bit17 == 0 (up).
    pmu_w(0x144, 1u32 << (1 + 16)); // pwr_gate_con[1]    bit1 = 0 (disable HW power-down)
    pmu_w(0x150, 1u32 << (1 + 16)); // pwr_gate_sftcon[1] bit1 = 0 (disable SW power-down)
    let mut spins = 0u32;
    while pmu_r(0x180) & (1 << 17) != 0 {
        spins += 1;
        if spins > 1_000_000 {
            break;
        }
        core::hint::spin_loop();
    }

    // POWER-CYCLE the VOP line-buffer SRAM. ATF leaves the domain LOGIC on but the memory
    // gated, so we force the cycle regardless of the domain-up state (petabyt skips it when
    // the domain is already on — we must NOT, that is exactly our case): gate → settle ~1ms
    // → ungate → wait pwr_mem_sts[0] bit25 == 0 (memory up).
    pmu_w(0x1a4, (1u32 << (1 + 16)) | (1u32 << 1)); // mem_pwr_gate_sftcon[1] bit1 = 1 (gate)
    let mut d = 0u32;
    while d < 500_000 {
        d += 1;
        core::hint::spin_loop();
    } // ~1ms settle (petabyt's usleep(1000))
    pmu_w(0x1a4, 1u32 << (1 + 16)); // mem_pwr_gate_sftcon[1] bit1 = 0 (ungate)
    spins = 0;
    while pmu_r(0x1f8) & (1 << 25) != 0 {
        spins += 1;
        if spins > 1_000_000 {
            break;
        }
        core::hint::spin_loop();
    }

    // EXPLICITLY de-assert the PD_VOP BIU (bus-interface-unit) idle request. biu_auto_con
    // (above) only AUTO-manages the BIU on a fresh power-up; if the vendor U-Boot left the
    // VOP BIU with its idle request asserted on teardown, the VOP AXI master stays fenced
    // off from the DDR scheduler and every fetch gets NO completion → HANG. Clearing
    // biu_idle_sftcon[0] bit13 and polling biu_idle_ack/sts bit13 clear re-connects the
    // bus (mirrors petabyt enable_biu / pm-domains set_idle_request(false); PD_VOP BIU =
    // reg0 bit0xd). This is the step that un-hangs the AXI path on a boot-via-U-Boot.
    // 2026-12-16 (5 Plus, window never fetched with every VOP2 register
    // right): also release bit 14, the VOP channel BIU (mainline pm-domains
    // rk3588 PD_VOP idle mask covers the vop and vop_channel NIUs). Releasing
    // an idle request is benign for any unit. BOARD-UNVERIFIED.
    pmu_w(PMU_REQ, (1u32 << (13 + 16)) | (1u32 << (14 + 16))); // biu_idle_sftcon[0] clear bits 13,14
    spins = 0;
    while (pmu_r(PMU_ACK) & (3 << 13)) != 0 || (pmu_r(PMU_IDLE) & (3 << 13)) != 0 {
        spins += 1;
        if spins > 1_000_000 {
            break;
        }
        core::hint::spin_loop();
    }
}

/// Power up `PD_VDPU` (the video-decoder power island that contains RGA2) and
/// ungate its full clock tree, following mainline `rockchip_pd_power()` order:
/// clocks -> power -> mem power-cycle -> BIU bus-idle de-assert. Returns `true`
/// only when the PMU repair-status confirms the domain is up, so a failed
/// bring-up yields a clean CPU fallback rather than an unpowered-MMIO abort.
///
/// Register facts (mainline `drivers/pmdomain/rockchip/pm-domains.c`
/// `rk3588_pm_domains[PD_VDPU]` + `clk-rk3588.c`), PMU base 0xFD8D8000:
///  - VDPU pwr = `BIT(10)` in `pwr_gate_con[0]/sftcon[0]` (0x140 / 0x14c).
///    (The dt-binding `RK3588_PD_VDPU = 21` is the ENUM index, NOT the PMU bit —
///    bit 21 is PD_GMAC, which is up, hence the old spurious "already on".)
///  - up-check = repair_status `0x290` bit 9 == 1 (1 = ON; opposite polarity to
///    `pwr_gate_sts`).
///  - mem = `pwr_mem_sts[0]` (0x1f8) bit 18; mem gate bit 10 @ `mem_pwr_gate_sftcon[0]` (0x1a0).
///  - BIU idle = bit 8 @ `biu_idle_sftcon[0]` (0x10c); ack 0x118 / sts 0x120 bit 8.
///  - clocks: VDPU roots CON44 bits 0/1/2 (parents of the RGA2 leaves) MUST be
///    ungated too, or `HCLK_RGA2` (the APB register clock) stays dead.
#[cfg(feature = "rga-2d")]
pub fn power_on_pd_vdpu() -> bool {
    const CAP: u32 = 1_000_000;
    // Globals (idempotent; same as power_on_pd_vop): HW self-repair + auto-BIU.
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);

    // 1. Ungate clocks FIRST (mainline order). VDPU roots (CON44) are the parents
    //    of the RGA2 leaves (CON45); without hclk_vdpu_root the APB regs die.
    clk_enable(44, 0); // ACLK_VDPU_ROOT
    clk_enable(44, 1); // ACLK_VDPU_LOW_ROOT
    clk_enable(44, 2); // HCLK_VDPU_ROOT
    clk_enable(45, 7); // HCLK_RGA2
    clk_enable(45, 8); // ACLK_RGA2
    clk_enable(45, 9); // CLK_RGA2_CORE

    // 2. Power up the domain: clear HW + SW power-down (pwr bit 10, con/sftcon[0]).
    pmu_w(0x140, 1u32 << (10 + 16)); // pwr_gate_con[0] bit10 = 0
    pmu_w(0x14c, 1u32 << (10 + 16)); // pwr_gate_sftcon[0] bit10 = 0
    let mut spins = 0u32;
    while pmu_r(0x290) & (1 << 9) == 0 {
        // repair_status bit9: 1 = ON
        spins += 1;
        if spins > CAP {
            return false; // never came up -> caller stays on CPU fallback
        }
        core::hint::spin_loop();
    }

    // 3. Memory power-cycle: gate -> ~1ms settle -> ungate -> wait memory up.
    pmu_w(0x1a0, (1u32 << (10 + 16)) | (1u32 << 10)); // mem_pwr_gate_sftcon[0] bit10 = 1 (gate)
    let mut d = 0u32;
    while d < 500_000 {
        d += 1;
        core::hint::spin_loop();
    }
    pmu_w(0x1a0, 1u32 << (10 + 16)); // bit10 = 0 (ungate)
    spins = 0;
    while pmu_r(0x1f8) & (1 << 18) != 0 {
        spins += 1;
        if spins > CAP {
            return false;
        }
        core::hint::spin_loop();
    }

    // 4. De-assert the VDPU BIU bus-idle request (un-fence RGA2's AXI/APB path).
    pmu_w(0x10c, 1u32 << (8 + 16)); // biu_idle_sftcon[0] bit8 = 0
    spins = 0;
    while (pmu_r(0x118) & (1 << 8)) != 0 || (pmu_r(0x120) & (1 << 8)) != 0 {
        spins += 1;
        if spins > CAP {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Pulse the RGA2 soft-resets (SOFTRST_CON45 bits 7=H, 8=A, 9=CORE). Clocks +
/// power are handled by `power_on_pd_vdpu`; call this after it returns `true`.
#[cfg(feature = "rga-2d")]
pub fn reset_rga2() {
    softrst_assert(45, 7);
    softrst_assert(45, 8);
    softrst_assert(45, 9);
    let mut d = 0u32;
    while d < 2000 {
        d += 1;
        core::hint::spin_loop();
    }
    softrst_deassert(45, 7);
    softrst_deassert(45, 8);
    softrst_deassert(45, 9);
}

// RK3588 NPU power-domain bits — sourced from mainline Linux
// `drivers/pmdomain/rockchip/pm-domains.c` `rk3588_pm_domains[]`. The
// `DOMAIN_RK3588(name, p_offset, pwr, status, m_offset, m_status, r_status,
// r_offset, req, idle, ...)` field order was cross-checked against the proven
// in-repo `power_on_pd_vdpu`, whose entry is
// `DOMAIN_RK3588("vdpu", 0x0, BIT(10), 0, 0x0, BIT(18), BIT(9), 0x0, BIT(8),
// BIT(8), ...)` and maps EXACTLY to this code's pwr=10 / mem_sts=18 /
// repair=9 / biu=8. Applying the same mapping to the NPU rows:
//   PD_NPUTOP = DOMAIN_RK3588("nputop", 0x0, BIT(3), 0, 0x0, BIT(11), BIT(2),
//                             0x0, BIT(1), BIT(1), ...)
//   PD_NPU1   = DOMAIN_RK3588("npu1",   0x0, BIT(4), 0, 0x0, BIT(12), BIT(3),
//                             0x0, BIT(2), BIT(2), ...)
//   PD_NPU2   = DOMAIN_RK3588("npu2",   0x0, BIT(5), 0, 0x0, BIT(13), BIT(4),
//                             0x0, BIT(3), BIT(3), ...)
// gives:  pwr -> pwr_gate_con/sftcon bit;  r_status -> repair_status (0x290)
// up-check bit;  m_status -> pwr_mem_sts (0x1f8) bit;  req/idle -> BIU idle bit
// (0x10c / 0x118 / 0x120).
//
// CONFIDENCE (validate on-board via `npu power-on`/`npu probe`, Task 5/6):
//  - PWR / STS(repair) / MEM_STS / BIU bits: HIGH — taken verbatim from the
//    mainline table, same fields the working VDPU path uses.
//  - MEM (mem-gate bit @ 0x1a0): MEDIUM — the kernel table does not encode a
//    mem-gate bit (its mem power-cycle uses a different mechanism). We mirror
//    the in-repo VDPU convention (mem-gate bit == pwr bit) as the best
//    estimate; if the domain hangs at the mem-up poll, this is the first bit
//    to re-check on silicon.
const PD_NPUTOP_PWR_BIT: u32 = 3; // pwr_gate_con[0]/sftcon[0] bit (mainline pwr=BIT(3)) — HIGH
const PD_NPUTOP_STS_BIT: u32 = 2; // repair_status (0x290) bit (mainline r_status=BIT(2)) — HIGH
const PD_NPUTOP_MEM_BIT: u32 = 3; // mem_pwr_sftcon (0x1a0) gate bit == pwr bit — MEDIUM (estimate)
const PD_NPUTOP_MEM_STS_BIT: u32 = 11; // mem_pwr_sts (0x1f8) bit (mainline m_status=BIT(11)) — HIGH
const PD_NPUTOP_BIU_BIT: u32 = 1; // biu_idle_sftcon (0x10c) bit (mainline req/idle=BIT(1)) — HIGH
const PD_NPU1_PWR_BIT: u32 = 4; // mainline pwr=BIT(4) — HIGH
const PD_NPU1_STS_BIT: u32 = 3; // mainline r_status=BIT(3) — HIGH
const PD_NPU1_MEM_BIT: u32 = 4; // mem-gate bit == pwr bit — MEDIUM (estimate)
const PD_NPU1_MEM_STS_BIT: u32 = 12; // mainline m_status=BIT(12) — HIGH
const PD_NPU1_BIU_BIT: u32 = 2; // mainline req/idle=BIT(2) — HIGH
const PD_NPU2_PWR_BIT: u32 = 5; // mainline pwr=BIT(5) — HIGH
const PD_NPU2_STS_BIT: u32 = 4; // mainline r_status=BIT(4) — HIGH
const PD_NPU2_MEM_BIT: u32 = 5; // mem-gate bit == pwr bit — MEDIUM (estimate)
const PD_NPU2_MEM_STS_BIT: u32 = 13; // mainline m_status=BIT(13) — HIGH
const PD_NPU2_BIU_BIT: u32 = 3; // mainline req/idle=BIT(3) — HIGH

/// Power up the RK3588 NPU power domain (parent + NPUTOP + NPU1, with a
/// best-effort NPU2 bring-up for diagnostics).
/// Returns false if any step's bounded poll times out (caller/probe then
/// reports Stub — no hang).
/// Mirrors the pd_vdpu-proven PMU sequence; NOT `#[cfg]`-gated so the board build
/// always has it (the NPU is core to the product, unlike the rga-2d-gated VDPU).
pub fn power_on_pd_npu() -> bool {
    // Legacy contract preserved: true iff the parent + NPUTOP (core 0) and NPU1
    // (core 1) islands are up.  Delegates to the mask builder so there is a
    // single power-up sequence and NPU2's real status is no longer discarded.
    let mask = power_on_pd_npu_mask();
    mask & (NPU_CORE0_BIT | NPU_CORE1_BIT) == (NPU_CORE0_BIT | NPU_CORE1_BIT)
}

/// Per-core power bits returned by [`power_on_pd_npu_mask`].
pub const NPU_CORE0_BIT: u8 = 1 << 0;
pub const NPU_CORE1_BIT: u8 = 1 << 1;
pub const NPU_CORE2_BIT: u8 = 1 << 2;

/// Bring up the RK3588 NPU power tree and report which cores' power islands are
/// actually up, one bit per core (bit0=core0/NPUTOP, bit1=core1/NPU1,
/// bit2=core2/NPU2).
///
/// Unlike the old `power_on_pd_npu`, this NEVER discards a sub-domain's result:
/// multicore dispatch MUST know the true per-core state, because an MMIO access
/// to an *unpowered* NPU island does not bus-error — it stalls the AXI fabric
/// and wedges the CPU forever, below any deadline poll.  Core 0 lives in
/// PD_NPUTOP; cores 1 and 2 live in the separate PD_NPU1 / PD_NPU2 islands.
///
/// Returns 0 (no cores usable) if the parent VD_NPU domain or NPUTOP fails,
/// since NPU1/NPU2 sit under NPUTOP in the genpd hierarchy.
pub fn power_on_pd_npu_mask() -> u8 {
    const CAP: u32 = 1_000_000;
    // Globals: HW self-repair + auto-BIU (idempotent; same as pd_vop/pd_vdpu).
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);
    // PD_NPU PARENT (VD_NPU) domain FIRST. In the genpd hierarchy
    // PD_NPU -> PD_NPUTOP -> {PD_NPU1,PD_NPU2}; mainline pm-domains.c gives
    // RK3588_PD_NPU pwr=BIT(1) @ pwr_sftcon 0x14c, with its power-up status in
    // status_offset 0x180 bit1 (0 == ON) because its repair_status_mask is 0 (so
    // it does NOT show up in 0x290 like NPUTOP/NPU1 do). It has no mem/biu step.
    // Powering NPUTOP without its parent up can leave the core unresponsive
    // (version reg reads 0). Idempotent: if already on, the poll passes at once.
    if !power_on_npu_parent(CAP) {
        return 0;
    }
    // Power up each sub-domain top->core, mirroring power_on_pd_vdpu steps 2-4.
    // NPUTOP holds core 0; without it, none of the cores are reachable.
    if !power_on_one_domain(
        PD_NPUTOP_PWR_BIT,
        PD_NPUTOP_STS_BIT,
        PD_NPUTOP_MEM_BIT,
        PD_NPUTOP_MEM_STS_BIT,
        PD_NPUTOP_BIU_BIT,
        CAP,
    ) {
        return 0;
    }
    let mut mask = NPU_CORE0_BIT;
    if power_on_one_domain(
        PD_NPU1_PWR_BIT,
        PD_NPU1_STS_BIT,
        PD_NPU1_MEM_BIT,
        PD_NPU1_MEM_STS_BIT,
        PD_NPU1_BIU_BIT,
        CAP,
    ) {
        mask |= NPU_CORE1_BIT;
    }
    if power_on_one_domain(
        PD_NPU2_PWR_BIT,
        PD_NPU2_STS_BIT,
        PD_NPU2_MEM_BIT,
        PD_NPU2_MEM_STS_BIT,
        PD_NPU2_BIU_BIT,
        CAP,
    ) {
        mask |= NPU_CORE2_BIT;
    }
    mask
}

/// Power up the PD_NPU PARENT (VD_NPU) domain: clear pwr bit1 in 0x14c and poll
/// status 0x180 bit1 == 0 (ON). No mem/biu phase (mainline RK3588_PD_NPU has
/// m_status=0 / req=0). Returns false if the bounded poll times out.
fn power_on_npu_parent(cap: u32) -> bool {
    const PD_NPU_PWR_BIT: u32 = 1;
    pmu_w(0x14c, 1u32 << (PD_NPU_PWR_BIT + 16)); // mask=bit1, value=0 -> power on
    let mut spins = 0u32;
    while pmu_r(0x180) & (1 << PD_NPU_PWR_BIT) != 0 {
        spins += 1;
        if spins > cap {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// One power domain's bring-up: power-logic -> poll on -> mem power-cycle -> BIU idle.
/// Extracted so NPUTOP and NPU1 share the exact pd_vdpu-proven sequence.
fn power_on_one_domain(
    pwr_bit: u32,
    sts_bit: u32,
    mem_bit: u32,
    mem_sts_bit: u32,
    biu_bit: u32,
    cap: u32,
) -> bool {
    // 2. power-logic on (clear HW + SW power-down)
    pmu_w(0x140, 1u32 << (pwr_bit + 16));
    pmu_w(0x14c, 1u32 << (pwr_bit + 16));
    let mut spins = 0u32;
    while pmu_r(0x290) & (1 << sts_bit) == 0 {
        spins += 1;
        if spins > cap {
            return false;
        }
        core::hint::spin_loop();
    }
    // 3. memory power-cycle: gate -> ~1ms settle -> ungate -> wait up
    pmu_w(0x1a0, (1u32 << (mem_bit + 16)) | (1u32 << mem_bit));
    let mut d = 0u32;
    while d < 500_000 {
        d += 1;
        core::hint::spin_loop();
    }
    pmu_w(0x1a0, 1u32 << (mem_bit + 16));
    spins = 0;
    while pmu_r(0x1f8) & (1 << mem_sts_bit) != 0 {
        spins += 1;
        if spins > cap {
            return false;
        }
        core::hint::spin_loop();
    }
    // 4. de-assert BIU bus-idle
    pmu_w(0x10c, 1u32 << (biu_bit + 16));
    spins = 0;
    while (pmu_r(0x118) & (1 << biu_bit)) != 0 || (pmu_r(0x120) & (1 << biu_bit)) != 0 {
        spins += 1;
        if spins > cap {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Power up `PD_RKVDEC0` (the RKVDEC2 vdec0 video-decoder domain) + ungate its
/// clock tree, mirroring `power_on_pd_vdpu`. Returns true only when the PMU
/// repair-status confirms the domain is up. Register facts: mainline
/// pm-domains.c rk3588_pm_domains[PD_RKVDEC0] (pwr BIT(8), repair 0x290 bit7,
/// mem 0x1f8 bit16, BIU 0x10c/0x118/0x120 bit6) + clk-rk3588.c CLKGATE_CON40.
#[cfg(feature = "rkvdec")]
pub fn power_on_pd_rkvdec0() -> bool {
    const CAP: u32 = 1_000_000;
    // Globals (idempotent): HW self-repair + auto-BIU.
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);

    // 1. Clocks FIRST (CON40): roots 0/1/2 + leaves 3/4 + 7/8/9 (parents incl.).
    for b in [0u32, 1, 2, 3, 4, 7, 8, 9] {
        clk_enable(40, b);
    }

    // 2. Power up: clear HW + SW power-down (pwr bit 8, con/sftcon[0]).
    pmu_w(0x140, 1u32 << (8 + 16)); // pwr_gate_con[0] bit8 = 0
    pmu_w(0x14c, 1u32 << (8 + 16)); // pwr_gate_sftcon[0] bit8 = 0
    let mut n = 0u32;
    while pmu_r(0x290) & (1 << 7) == 0 {
        // repair_status bit7: 1 = ON
        n += 1;
        if n > CAP {
            return false;
        }
        core::hint::spin_loop();
    }

    // 3. Memory power-cycle: gate -> ~1ms -> ungate -> wait mem up.
    pmu_w(0x1a0, (1u32 << (8 + 16)) | (1u32 << 8)); // mem gate bit8 = 1
    let mut d = 0u32;
    while d < 500_000 {
        d += 1;
        core::hint::spin_loop();
    }
    pmu_w(0x1a0, 1u32 << (8 + 16)); // bit8 = 0 (ungate)
    n = 0;
    while pmu_r(0x1f8) & (1 << 16) != 0 {
        n += 1;
        if n > CAP {
            return false;
        }
        core::hint::spin_loop();
    }

    // 4. De-assert the BIU bus-idle request.
    pmu_w(0x10c, 1u32 << (6 + 16)); // biu_idle_sftcon[0] bit6 = 0
    n = 0;
    while (pmu_r(0x118) & (1 << 6)) != 0 || (pmu_r(0x120) & (1 << 6)) != 0 {
        n += 1;
        if n > CAP {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Pulse the RKVDEC0 soft-resets (SOFTRST_CON40 bits 3=A,4=H,7=CABAC,8=HEVC_CA,
/// 9=CORE). Clocks + power are handled by `power_on_pd_rkvdec0`.
#[cfg(feature = "rkvdec")]
pub fn reset_rkvdec0() {
    for b in [3u32, 4, 7, 8, 9] {
        softrst_assert(40, b);
    }
    let mut d = 0u32;
    while d < 2000 {
        d += 1;
        core::hint::spin_loop();
    }
    for b in [3u32, 4, 7, 8, 9] {
        softrst_deassert(40, b);
    }
}

pub fn enable_hdmitx0() {
    power_on_pd_vo1();
    configure_hdmi0_tx_pins();
    clk_enable(74, 0);
    clk_enable(74, 2);
    clk_enable(59, 0);
    clk_enable(59, 2);
    clk_enable(59, 3);
    clk_enable(59, 4);
    clk_enable(59, 5);
    clk_enable(59, 6);
    clk_enable(59, 9);
    clk_enable(59, 12);
    clk_enable(60, 4);
    clk_enable(60, 5);
    clk_enable(60, 6);
    clk_enable(60, 7);
    clk_enable(60, 11);
    clk_enable(61, 0);
    clk_enable(73, 12);
    softrst_deassert(74, 1);
    softrst_deassert(74, 3);
    softrst_deassert(59, 6);
    softrst_deassert(59, 8);
    softrst_deassert(59, 12);
    softrst_deassert(59, 13);
    softrst_deassert(60, 4);
    softrst_deassert(60, 5);
    softrst_deassert(60, 6);
    softrst_deassert(60, 8);
    softrst_deassert(60, 11);
    softrst_deassert(61, 0);
    softrst_deassert(73, 12);
    ungate_all(52);
    ungate_all(58);
    ungate_all(59);
    ungate_all(60);
    ungate_all(61);
    ungate_all(62);
    softrst_deassert(52, 14);
    softrst_deassert(64, 12);
}

/// Register snapshot for the `npu probe` CLI verb. Gate registers are the REAL
/// NPU clock gates (CON27/28/29/30); in each, a SET bit == clock GATED (off),
/// so all-clear low bits across these four == NPU clock tree fully open.
pub struct NpuPowerDiag {
    pub clkgate27: u32,
    pub clkgate28: u32,
    pub clkgate29: u32,
    pub clkgate30: u32,
    /// SOFTRST_CON29/30 — a SET bit == block held in RESET. Core-0 + DSU + NPUTOP
    /// BIU live here; all-clear low bits == cores released.
    pub softrst29: u32,
    pub softrst30: u32,
    /// CLKSEL_CON73 — CLK_NPU_DSU0 source: mux @ bits[9:7], divider @ bits[6:2].
    /// After our fix this should read mux=0 (gpll), div=5 (/6). If it reads
    /// something else, the body clock has no running source → id stays 0.
    pub clksel73: u32,
    /// CLKSEL_CON74 bit0 — 0 = normal PLL path from CON73, 1 = PVTPLL path.
    pub clksel74: u32,
    pub pmu_repair: u32,
    pub pmu_mem_sts: u32,
    pub pmu_biu_sts: u32,
    /// PMU 0x180 — power status for repair_mask==0 domains (e.g. the PD_NPU
    /// parent, status bit1, 0==ON). Not visible in 0x290.
    pub pmu_status: u32,
}

/// Snapshot the CRU/PMU registers relevant to NPU power for the `npu probe` dump.
pub fn npu_power_diagnostics() -> NpuPowerDiag {
    NpuPowerDiag {
        clkgate27: cru_read(CLKGATE_CON_BASE + 27 * 4),
        clkgate28: cru_read(CLKGATE_CON_BASE + 28 * 4),
        clkgate29: cru_read(CLKGATE_CON_BASE + 29 * 4),
        clkgate30: cru_read(CLKGATE_CON_BASE + 30 * 4),
        softrst29: cru_read(SOFTRST_CON_BASE + 29 * 4),
        softrst30: cru_read(SOFTRST_CON_BASE + 30 * 4),
        clksel73: cru_read(CLKSEL_CON_BASE + 73 * 4),
        clksel74: cru_read(CLKSEL_CON_BASE + 74 * 4),
        pmu_repair: pmu_r(0x290),
        pmu_mem_sts: pmu_r(0x1f8),
        pmu_biu_sts: pmu_r(0x118),
        pmu_status: pmu_r(0x180),
    }
}

/// Enable all peripheral clocks needed for the Orange Pi 5 Ultra.
///
/// Called early in boot after DRAM is available but before driver probing.
pub fn enable_all_peripherals() {
    enable_vop2();
    enable_hdmi_tx();
    enable_hdmi_rx();
    enable_gpio_all();
    enable_i2c0();
    for bus in 1..=5 {
        enable_i2c(bus);
    }
    enable_emmc();
    enable_sdmmc();
    enable_spi0();
    enable_sdio3();
    #[cfg(feature = "net-gmac-rk3588")]
    enable_gmac1();
    enable_usb();
    enable_npu();
}

// ── Mali-G610 GPU power / clock helpers ──────────────────────────────────────
//
// PD_GPU bits derived from mainline Linux
// `drivers/pmdomain/rockchip/pm-domains.c` `rk3588_pm_domains[]`:
//   DOMAIN_RK3588("gpu", 0x0, BIT(0), 0, 0x0, BIT(8), BIT(1), 0x0, BIT(0), BIT(0), true)
// Field mapping (validated against the proven VDPU entry which uses BIT(10)/9/18/8):
//   p_offset=0x0  pwr=BIT(0)   r_status=BIT(1)  m_status=BIT(8)  req/idle=BIT(0)
// mem-gate bit (0x1a0): mainline table does not encode it explicitly; mirroring
//   the convention used by VDPU (mem-gate bit == pwr bit == 0). MEDIUM confidence;
//   first thing to re-check if the mem-up poll hangs on silicon.
// GPU clock-gate bits derived from mainline `drivers/clk/rockchip/clk-rk3588.c`:
//   CLK_GPU (core):       CLKGATE_CON[9] bit 0   — CONFIRM vs clk-rk3588.c GATE()
//   CLK_GPU_COREGROUP:    CLKGATE_CON[9] bit 1   — CONFIRM vs clk-rk3588.c GATE()
//   CLK_GPU_STACKS:       CLKGATE_CON[9] bit 2   — CONFIRM vs clk-rk3588.c GATE()
// All three match the DTS clock-names = "core\0coregroup\0stacks" (rk3588s OPi 5B DTS).

/// Enable the VDD_GPU rail via the RK806 PMIC (DCDC-REG1) on SPI2.
///
/// VDD_GPU (`vdd_gpu_s0` in the RK3588S DTS, `mali-supply = <&vdd_gpu_s0>`) is an
/// external PMIC rail with no CRU/PMU toggle — it is RK806 DCDC-REG1 on SPI2
/// (`/spi@feb20000/pmic@0`). This programs the BUCK1 voltage + enables DCDC1 and
/// verifies by readback (see `crate::drivers::rk806`).
///
/// MUST run before PD_GPU power-on (RK3588 "VDD before PD" trap). Returns
/// `Err(())` if the PMIC transaction or its readback verification fails; the
/// caller treats that as a GPU power-up failure (fail-closed).
#[cfg(feature = "gpu-mali-rk3588")]
pub fn enable_vdd_gpu(uart: &mut crate::drivers::uart::Uart) -> Result<(), ()> {
    #[cfg(target_os = "none")]
    {
        crate::drivers::rk806::enable_vdd_gpu_rail(uart)
    }
    #[cfg(not(target_os = "none"))]
    {
        let _ = uart;
        Ok(())
    }
}

/// Power up `PD_GPU` (the Mali-G610 GPU power domain).
///
/// Mirrors `power_on_pd_vdpu` + the `power_on_one_domain` pattern.
/// Returns `true` when the PMU repair-status confirms the domain is on,
/// `false` if any bounded poll times out (caller maps to `MaliError::PowerTimeout`).
///
/// This is the SINGLE clock-enable site for the GPU clocks: clocks are ungated
/// here (step 1) before the power domain is switched on, because the mem-repair
/// cycle (step 3) may require the GPU clock to be running.  On every early-return
/// false path the clocks are re-gated so a failed domain bring-up never leaves GPU
/// clocks ungated for an unpowered domain (matches the panthor reference behaviour).
///
/// // CONFIRM on silicon: clock-vs-domain power ordering (mainline pm-domains enables
/// // clocks within domain power-on; panthor RK3588 bringup uses clocks-first).
///
/// Register sources:
///  - pwr_bit=0 / repair_sts_bit=1 / mem_sts_bit=8 / biu_bit=0:
///    mainline pm-domains.c `DOMAIN_RK3588("gpu", ...)` — HIGH confidence.
///  - mem_gate_bit=0 (== pwr_bit, mirrors VDPU convention): MEDIUM confidence
///    (not encoded in the mainline pm-domains table; first check on silicon).
#[cfg(feature = "gpu-mali-rk3588")]
pub fn power_on_pd_gpu() -> bool {
    const CAP: u32 = 1_000_000;
    // Globals (idempotent; same as pd_vdpu/pd_npu): HW self-repair + auto-BIU.
    pmu_w(0x204, 0xffff_ffff);
    pmu_w(0x208, 0xffff_ffff);
    pmu_w(0x20c, 0xffff_ffff);
    pmu_w(0x128, 0xffff_ffff);
    pmu_w(0x12c, 0xffff_ffff);

    // 1. Ungate clocks first (clocks-first ordering; re-gated on every failure path
    //    below so a failed domain bring-up never leaves GPU clocks ungated).
    //    CONFIRM vs clk-rk3588.c: CLK_GPU/COREGROUP/STACKS in CLKGATE_CON[9] bits 0/1/2.
    clk_enable(9, 0); // CLK_GPU (core)        — CONFIRM vs clk-rk3588.c
    clk_enable(9, 1); // CLK_GPU_COREGROUP     — CONFIRM vs clk-rk3588.c
    clk_enable(9, 2); // CLK_GPU_STACKS        — CONFIRM vs clk-rk3588.c

    // 2. Power-logic on: clear HW + SW power-down (pwr_bit=0, con[0]/sftcon[0]).
    pmu_w(0x140, 1u32 << (0 + 16)); // pwr_gate_con[0]    bit0 = 0
    pmu_w(0x14c, 1u32 << (0 + 16)); // pwr_gate_sftcon[0] bit0 = 0
    let mut spins = 0u32;
    while pmu_r(0x290) & (1 << 1) == 0 {
        // repair_status bit1: 1 = ON (r_status=BIT(1))
        spins += 1;
        if spins > CAP {
            // Re-gate clocks: domain never powered on, don't leave clocks ungated.
            clk_disable(9, 0);
            clk_disable(9, 1);
            clk_disable(9, 2);
            return false;
        }
        core::hint::spin_loop();
    }

    // 3. Memory power-cycle: gate → ~1 ms settle → ungate → wait memory up.
    //    mem_gate_bit=0 (mirrors pwr_bit, MEDIUM confidence — CONFIRM on silicon).
    pmu_w(0x1a0, (1u32 << (0 + 16)) | (1u32 << 0)); // mem_pwr_gate_sftcon[0] bit0 = 1
    let mut d = 0u32;
    while d < 500_000 {
        d += 1;
        core::hint::spin_loop();
    }
    pmu_w(0x1a0, 1u32 << (0 + 16)); // bit0 = 0 (ungate)
    spins = 0;
    while pmu_r(0x1f8) & (1 << 8) != 0 {
        // pwr_mem_sts (0x1f8) bit8: 0 = mem up (m_status=BIT(8))
        spins += 1;
        if spins > CAP {
            // Re-gate clocks: mem repair failed, don't leave GPU clocks ungated.
            clk_disable(9, 0);
            clk_disable(9, 1);
            clk_disable(9, 2);
            return false;
        }
        core::hint::spin_loop();
    }

    // 4. De-assert BIU bus-idle (biu_bit=0, req/idle=BIT(0)).
    pmu_w(0x10c, 1u32 << (0 + 16)); // biu_idle_sftcon[0] bit0 = 0
    spins = 0;
    while (pmu_r(0x118) & (1 << 0)) != 0 || (pmu_r(0x120) & (1 << 0)) != 0 {
        spins += 1;
        if spins > CAP {
            // Re-gate clocks: BIU failed to de-assert, don't leave clocks ungated.
            clk_disable(9, 0);
            clk_disable(9, 1);
            clk_disable(9, 2);
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// Ungate the three GPU clocks required for the Mali-G610 (core / coregroup / stacks).
///
/// Normally called from `power_on_pd_gpu` before powering the domain.
/// Exposed separately so it can be called again if clocks are re-gated after
/// a domain-level power save.
///
/// HARDWARE/TRANSCRIPTION ANCHOR — CONFIRM vs mainline `clk-rk3588.c` GATE()
/// entries: CLK_GPU, CLK_GPU_COREGROUP, CLK_GPU_STACKS should be in
/// CLKGATE_CON[9] bits 0/1/2.  Cross-check the register index by grepping for
/// `CLK_GPU` in `clk-rk3588.c` and following the GATE() macro.
#[cfg(feature = "gpu-mali-rk3588")]
pub fn ungate_gpu_clocks() {
    clk_enable(9, 0); // CLK_GPU (core)        — CONFIRM vs clk-rk3588.c
    clk_enable(9, 1); // CLK_GPU_COREGROUP     — CONFIRM vs clk-rk3588.c
    clk_enable(9, 2); // CLK_GPU_STACKS        — CONFIRM vs clk-rk3588.c
}

// ── Live GPLL decode + NPU compute-clock control (PVTPLL) ───────────────────

/// Decode the LIVE GPLL rate from the main CRU.  Registers per Linux
/// clk-rk3588.c (`RK3588_PLL_CON(112)` = CRU+0x1C0, MODE_CON0 = 0x280 with
/// the GPLL mode field at bits [3:2]); formula per clk-pll.c
/// `rockchip_rk3588_pll_get_params`/`_recalc_rate`:
///   m = CON0[9:0]; p = CON1[5:0]; s = CON1[8:6]; k = CON2[15:0]
///   rate = 24 MHz * (m + k/65535) / p >> s
/// CON1 bit 13 = PWRDOWN; mode 0 = slow (24 MHz), 1 = normal.  Without BL31
/// the BootROM leaves GPLL at 297 MHz, NOT TF-A's 1188 MHz — every fixed
/// divider that assumed 1188 ran 4x slow (2026-07-02 on-silicon finding).
pub fn gpll_rate_hz() -> u64 {
    let mode = (cru_read(0x280) >> 2) & 0x3;
    let con0 = cru_read(112 * 4);
    let con1 = cru_read(113 * 4);
    let con2 = cru_read(114 * 4);
    if mode != 1 || con1 & (1 << 13) != 0 {
        return 24_000_000;
    }
    let m = (con0 & 0x3ff) as u64;
    let p = (con1 & 0x3f) as u64;
    let s = (con1 >> 6) & 0x7;
    let k = (con2 & 0xffff) as u64;
    if p == 0 {
        return 0;
    }
    let mut rate = 24_000_000 * m / p;
    if k != 0 {
        rate += 24_000_000 * k / (p * 65_535);
    }
    rate >> s
}

/// NPU GRF block (TF-A rk3588_def.h `NPUGRF_BASE`) — hosts the NPU PVTPLL.
const NPUGRF_BASE: usize = 0xFD5A_2000;
// PVTPLL register offsets (TF-A rk3588_clk.h).
const NPU_PVTPLL_CON0_L: usize = 0x0C;
const NPU_PVTPLL_CON0_H: usize = 0x10;
const NPU_PVTPLL_CON1: usize = 0x14;
const NPU_PVTPLL_CON2: usize = 0x18;
const NPU_PVTPLL_STATUS: usize = 0x24;

static NPU_PVTPLL_SELECTED_MHZ: core::sync::atomic::AtomicU32 =
    core::sync::atomic::AtomicU32::new(0);

#[inline]
fn npugrf_write(off: usize, val: u32) {
    // SAFETY: identity-mapped MMIO write to the NPU GRF (HIWORD-masked regs).
    unsafe { ((NPUGRF_BASE + off) as *mut u32).write_volatile(val) }
}

/// `NPU_GRF_NPU_WQOS_CON` (RK3588 TRM Part 1 p. 769): write QoS of the three
/// NPU cores.  The caller has checked that the NPU domain is up (its GRF
/// clock and reset are released by the NPU bring-up).
const NPU_WQOS_CON: usize = 0x48;

pub fn npu_wqos_read() -> u32 {
    // SAFETY: identity-mapped MMIO read of the NPU GRF.
    unsafe { ((NPUGRF_BASE + NPU_WQOS_CON) as *const u32).read_volatile() }
}

/// `word` carries its own write-enable half (`noc_qos::wqos_word`).
pub fn npu_wqos_write(word: u32) {
    npugrf_write(NPU_WQOS_CON, word);
}

/// Raw NPU-GRF PVTPLL diagnostic dump. Unlike the CPU PVTPLL paths, TF-A
/// `clk_scmi_npu_get_rate` does not read a measured NPU status register; when
/// CON74 selects PVTPLL it returns the SCMI-selected NPU rate.
pub fn npu_pvtpll_dump() -> [u32; 5] {
    // Access-only bring-up: power domain + the two pclks the GRF needs.
    // Deliberately NOT enable_npu(): that reprograms the CLKSEL_CON73
    // divider and would silently downclock an NPU running on the GPLL
    // path every time `npu clk status` is typed.
    if !power_on_pd_npu() {
        return [0; 5];
    }
    clk_enable(29, 4); // PCLK_NPU_ROOT
    clk_enable(29, 13); // PCLK_NPU_GRF
    let rd = |off: usize| -> u32 {
        // SAFETY: identity-mapped MMIO read behind enable_npu().
        unsafe { ((NPUGRF_BASE + off) as *const u32).read_volatile() }
    };
    [
        rd(NPU_PVTPLL_CON0_L),
        rd(NPU_PVTPLL_CON0_H),
        rd(NPU_PVTPLL_CON1),
        rd(NPU_PVTPLL_CON2),
        rd(NPU_PVTPLL_STATUS),
    ]
}

/// Raw NPUGRF+0x24 diagnostic bits masked like a MHz counter. This is not the
/// authoritative NPU rate; Rockchip TF-A reports the selected rate for NPU
/// PVTPLL instead.
pub fn npu_pvtpll_status_mhz() -> u32 {
    // SAFETY: identity-mapped MMIO read.
    unsafe { ((NPUGRF_BASE + NPU_PVTPLL_STATUS) as *const u32).read_volatile() & 0x3FFF }
}

pub fn npu_pvtpll_selected_mhz() -> u32 {
    NPU_PVTPLL_SELECTED_MHZ.load(core::sync::atomic::Ordering::Relaxed)
}

/// Effective CLK_NPU_DSU0 compute rate in MHz — the ACTUAL NPU clock,
/// whichever path is live.  `clk_scmi_npu_get_rate` in reverse: read
/// CLKSEL_CON74[0] to see if the mux is on the PVTPLL (→ STATUS ring
/// count) or the normal PLL path (→ decode CON73 parent PLL + divider).
/// This is what `npu clk status` should report: if the PVTPLL ring stays
/// silent, the conservative set-rate path still reports the normal-PLL
/// fallback. The forced PVTPLL diagnostic path reports the cached selected
/// table rate, matching TF-A's NPU SCMI behavior.
/// True when the NPU runs from its PVTPLL ring.  The ring's frequency is set
/// by the vdd_npu voltage, not by the requested rate (the 800/900/1000 MHz
/// table rows are the same ring setting), and nothing on this board reads it
/// back: NPUGRF+0x24 returns 0.  Board 2026-11-17: every NPU matvec shape
/// took the same time on the ring labelled "1000 MHz" at 850 mV as on the
/// known 594 MHz GPLL path at 700 mV (1705 vs 1705 us for 18432x1536; 297
/// MHz cost only 18%), so the label must never be reported as a frequency.
pub fn npu_clk_is_unmeasured_ring() -> bool {
    cru_read(CLKSEL_CON_BASE + 74 * 4) & 0x1 != 0
}

pub fn npu_dsu0_rate_mhz() -> u32 {
    // CON74[0]: 1 = PVTPLL, 0 = normal PLL divider path.
    if cru_read(CLKSEL_CON_BASE + 74 * 4) & 0x1 != 0 {
        return npu_pvtpll_selected_mhz();
    }
    // CON73: mux @ [9:7], div @ [6:2].
    let con73 = cru_read(CLKSEL_CON_BASE + 73 * 4);
    let mux = (con73 >> 7) & 0x7;
    let div = ((con73 >> 2) & 0x1F) + 1;
    crate::drivers::rknpu::clock_plan::npu_normal_parent_rate_hz(mux, gpll_rate_hz())
        .map(|hz| (hz / div as u64 / 1_000_000) as u32)
        .unwrap_or(0)
}

/// Set the NPU compute clock (CLK_NPU_DSU0 subtree) — faithful port of TF-A
/// plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c `clk_npu_set_rate`:
/// rates >= 300 MHz run on the NPU PVTPLL (configure ring + enable + start
/// monitor + mux CLKSEL_CON74[0] to pvtpll); lower rates divide the live
/// GPLL on CLKSEL_CON73 and mux back to the normal PLL path.  The CALLER
/// must raise vdd_npu_s0 to the OPP voltage FIRST (BSP rk3588s.dtsi
/// npu_opp_table: <=700 MHz @ 700 mV, 800 @ 750 mV, 900 @ 800 mV,
/// 1000 @ 850 mV).  Returns the table rate actually selected (MHz).
pub fn npu_set_clk_mhz(rate_mhz: u32) -> u32 {
    // The NPU GRF (PVTPLL registers) sits inside PD_NPU behind
    // PCLK_NPU_ROOT — touching it with the domain/pclk down stalls the bus
    // with no abort (same failure class as the GPIO4 freeze, 2026-07-02).
    // enable_npu() is idempotent: power domain + clock gates + reset
    // deasserts only.
    enable_npu();
    // enable_npu() tolerates a power-domain timeout (boot path must not
    // fail hard) — but the GRF writes below MUST NOT run in that case:
    // an unpowered-block access is the documented no-trap bus stall.
    if !power_on_pd_npu() {
        return 0;
    }
    npu_prepare_pvtpll_access();
    if rate_mhz >= 300 {
        // Largest table entry <= request (TF-A matches exact rates; our
        // callers pass table rates, anything else rounds down).
        let (mhz, ring_sel, length) =
            crate::drivers::rknpu::clock_plan::npu_pvtpll_table_entry(rate_mhz).unwrap();
        // TF-A sequence, verbatim register values:
        npugrf_write(NPU_PVTPLL_CON2, 0x0004_0000); // clock-gating interval
        npugrf_write(NPU_PVTPLL_CON0_L, 0x0700_0000 | (ring_sel << 8)); // ring sel
        npugrf_write(NPU_PVTPLL_CON0_H, 0x003F_0000 | length); // ring length
        npugrf_write(NPU_PVTPLL_CON1, 0x18); // cal cnt = 24, T = 1 us
        npugrf_write(NPU_PVTPLL_CON0_L, 0x0002_0002); // enable pvtpll
        npugrf_write(NPU_PVTPLL_CON0_L, 0x0001_0001); // start monitor

        // Conservative gate before switching the NPU onto the ring. TF-A does
        // not use this raw diagnostic for NPU get_rate, so `npu clk pvtpll`
        // exists to test the exact TF-A mux path separately.
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 2000);
        if npu_pvtpll_status_mhz() == 0 {
            // Ring silent — do not mux the NPU onto a dead PVTPLL.  Use the
            // measured-good GPLL path.  NPLL/1 reports 850 MHz on RK3588 but
            // benchmarked far slower on this board, so it is not an automatic
            // fallback.
            let (mux, div, achieved_mhz) =
                crate::drivers::rknpu::clock_plan::npu_pvtpll_fallback_mhz(
                    rate_mhz,
                    gpll_rate_hz(),
                );
            clksel_set(73, 7, 3, mux, 2, 5, div - 1);
            cru_write(CLKSEL_CON_BASE + 74 * 4, 1 << 16);
            NPU_PVTPLL_SELECTED_MHZ.store(0, core::sync::atomic::Ordering::Relaxed);
            return achieved_mhz;
        }
        // Mux CLK_NPU_DSU0 to the PVTPLL: CLKSEL_CON74 bit 0 = 1
        // (TF-A NPU_CLK_PATH_PVTPLL = BIT_WITH_WMSK(0)).
        cru_write(CLKSEL_CON_BASE + 74 * 4, (1 << 16) | 1);
        NPU_PVTPLL_SELECTED_MHZ.store(mhz, core::sync::atomic::Ordering::Relaxed);
        mhz
    } else {
        // Normal path: GPLL divider on CON73 + mux back (CON74 bit 0 = 0).
        let gpll = gpll_rate_hz();
        let div = gpll
            .div_ceil((rate_mhz.max(1) as u64) * 1_000_000)
            .clamp(1, 32) as u32;
        clksel_set(73, 7, 3, 0 /* gpll */, 2, 5, div - 1);
        cru_write(CLKSEL_CON_BASE + 74 * 4, 1 << 16);
        NPU_PVTPLL_SELECTED_MHZ.store(0, core::sync::atomic::Ordering::Relaxed);
        (gpll / div as u64 / 1_000_000) as u32
    }
}

fn npu_prepare_pvtpll_access() -> bool {
    enable_npu();
    if !power_on_pd_npu() {
        return false;
    }
    // PVTPLL support clocks (clk-rk3588.c): PCLK_NPU_PVTM = CON29 b12,
    // PCLK_NPU_GRF = CON29 b13, CLK_NPU_PVTM (xin24m, feeds the monitor
    // counter) = CON29 b14, CLK_CORE_NPU_PVTM = CON29 b15.
    clk_enable(29, 12);
    clk_enable(29, 13);
    clk_enable(29, 14);
    clk_enable(29, 15);
    softrst_deassert(29, 12); // SRST_P_NPU_PVTM
    softrst_deassert(29, 13); // SRST_P_NPU_GRF
    softrst_deassert(29, 14); // SRST_NPU_PVTM
    softrst_deassert(30, 0); // SRST_NPU_PVTPLL
    true
}

/// Force the TF-A NPU PVTPLL path without using the guessed NPUGRF status
/// register as a gate. Rockchip SCMI does not read an NPU PVTPLL status
/// register for `get_rate`; it returns the selected SCMI rate when
/// CLKSEL_CON74[0] is on the PVTPLL path. Use this only from diagnostics until
/// the board benchmark confirms the path is healthy.
pub fn npu_set_clk_mhz_pvtpll_unchecked(rate_mhz: u32) -> u32 {
    if rate_mhz < 300 || !npu_prepare_pvtpll_access() {
        return 0;
    }
    let Some((mhz, ring_sel, length)) =
        crate::drivers::rknpu::clock_plan::npu_pvtpll_table_entry(rate_mhz)
    else {
        return 0;
    };
    npugrf_write(NPU_PVTPLL_CON2, 0x0004_0000);
    npugrf_write(NPU_PVTPLL_CON0_L, 0x0700_0000 | (ring_sel << 8));
    npugrf_write(NPU_PVTPLL_CON0_H, 0x003F_0000 | length);
    npugrf_write(NPU_PVTPLL_CON1, 0x18);
    npugrf_write(NPU_PVTPLL_CON0_L, 0x0002_0002);
    npugrf_write(NPU_PVTPLL_CON0_L, 0x0001_0001);
    cru_write(CLKSEL_CON_BASE + 74 * 4, (1 << 16) | 1);
    NPU_PVTPLL_SELECTED_MHZ.store(mhz, core::sync::atomic::Ordering::Relaxed);
    mhz
}

// ── CPU little-cluster (A55 x4) compute clock — TF-A clk_cpul_set_rate ──

/// DSU/little-core CRU (TF-A rk3588_def.h `DSUCRU_BASE`) — hosts the CPUL
/// clock muxes/dividers.  In the DDR-CRU region, NOT the secure 0xFD7Dx
/// block.
const DSUCRU_BASE: usize = 0xFD81_8000;
/// Little-core GRF (TF-A rk3588_def.h `LITCOREGRF_BASE`) — CPUL PVTPLL.
const LITCOREGRF_BASE: usize = 0xFD59_4000;
// CPUL PVTPLL register offsets (TF-A rk3588_clk.c).
const CPUL_PVTPLL_CON0_L: usize = 0x40;
const CPUL_PVTPLL_CON0_H: usize = 0x44;
const CPUL_PVTPLL_CON1: usize = 0x48;
const CPUL_PVTPLL_CON2: usize = 0x4C;
const CPUL_PVTPLL_STATUS: usize = 0x60;

/// TF-A `rk3588_cpul_pvtpll_table` — (rate MHz, ring_sel, length); rates
/// below 816 MHz use the plain GPLL divider path.
const CPUL_PVTPLL_TABLE: [(u32, u32, u32); 7] = [
    (1800, 1, 15),
    (1704, 1, 15),
    (1608, 1, 15),
    (1416, 1, 15),
    (1200, 1, 17),
    (1008, 1, 22),
    (816, 1, 32),
];

#[inline]
fn litgrf_write(off: usize, val: u32) {
    // SAFETY: identity-mapped MMIO write (HIWORD-masked GRF register).
    unsafe { ((LITCOREGRF_BASE + off) as *mut u32).write_volatile(val) }
}

#[inline]
fn dsucru_write(off: usize, val: u32) {
    // SAFETY: identity-mapped MMIO write (HIWORD-masked CRU register).
    unsafe { ((DSUCRU_BASE + off) as *mut u32).write_volatile(val) }
}

/// `sclk_dsu` — the clock of the DynamIQ shared unit: the 4 MiB L3 and
/// the bus ports every core's DRAM traffic leaves through.  TF-A
/// `rk3588_clk.c` `clk_scmi_dsu_get_rate` / `clk_dsu_set_rate`: DSUCRU
/// CLKSEL_CON(0) [13:12] = source (0 B0PLL, 1 B1PLL, 2 LPLL, 3 GPLL),
/// [11:7] = divider - 1; CLKSEL_CON(1) bit 0 = 1 selects the DSU PVTPLL
/// ring instead.  Under Linux the SCMI clock driver programs it; nothing
/// in this kernel ever did, so it stayed at whatever the boot chain left
/// (board 2026-11-17: every core shares one ~4.7 GB/s DRAM ceiling and a
/// cache-resident 256 KiB window reads no faster than DRAM).
///
/// Returns `(source, divider, pvtpll_selected, rate_hz)`; `rate_hz` is 0
/// when the source rate is not known here (big-core PLLs, PVTPLL).
pub fn dsu_clk_state() -> (u32, u32, bool, u64) {
    // SAFETY: identity-mapped MMIO reads of the always-on DSUCRU.
    let rd = |off: usize| unsafe { ((DSUCRU_BASE + off) as *const u32).read_volatile() };
    let con0 = rd(CLKSEL_CON_BASE);
    let con1 = rd(CLKSEL_CON_BASE + 4);
    let src = (con0 >> 12) & 0x3;
    let div = ((con0 >> 7) & 0x1F) + 1;
    let pvtpll = con1 & 1 != 0;
    let src_hz = match src {
        2 => lpll_rate_hz(),
        3 => gpll_rate_hz(),
        _ => 0,
    };
    let rate = if pvtpll { 0 } else { src_hz / u64::from(div) };
    (src, div, pvtpll, rate)
}

/// Divider from `sclk_dsu` to `aclkm_dsu`, the clock of the two bus ports
/// the cores reach DRAM through, plus the raw CLKSEL_CON(1)/(2) words.
/// Field position is the mainline Linux `clk-rk3588.c` ACLKM_DSU entry
/// (DSU CLKSEL_CON(1) [5:1]).  Board 2026-11-17: sclk_dsu = GPLL 594 / 2 =
/// 297 MHz and this divider = 2, so the ports ran at 148.5 MHz; two ports
/// x 16 bytes per beat x 148.5 MHz = 4.75 GB/s, the measured ceiling.
pub fn dsu_aclkm_div_raw() -> (u32, u32, u32) {
    // SAFETY: identity-mapped MMIO reads of the always-on DSUCRU.
    let rd = |off: usize| unsafe { ((DSUCRU_BASE + off) as *const u32).read_volatile() };
    let con1 = rd(CLKSEL_CON_BASE + 4);
    (((con1 >> 1) & 0x1F) + 1, con1, rd(CLKSEL_CON_BASE + 8))
}

/// LPLL output (the A55 cluster PLL, DSUCRU PLL_CON(16..18)), same integer
/// formula as [`gpll_rate_hz`]; 24 MHz when the PLL is in slow mode or
/// powered down.
pub fn lpll_rate_hz() -> u64 {
    // SAFETY: identity-mapped MMIO reads of the always-on DSUCRU.
    let rd = |off: usize| unsafe { ((DSUCRU_BASE + off) as *const u32).read_volatile() };
    let mode = rd(0x280) & 0x3;
    let con0 = rd(16 * 4);
    let con1 = rd(17 * 4);
    if mode != 1 || con1 & (1 << 13) != 0 {
        return 24_000_000;
    }
    let m = u64::from(con0 & 0x3ff);
    let p = u64::from(con1 & 0x3f);
    let s = (con1 >> 6) & 0x7;
    if p == 0 {
        return 0;
    }
    (24_000_000 * m / p) >> s
}

/// Highest `sclk_dsu` rate run on silicon.  No vendor OPP for the DSU is
/// sourced, so this is board evidence only: 1416 MHz at 762.5 mV
/// (Orange Pi 5B, 2026-11-17), then 1800 MHz at the 950 mV vdd_cpu_lit
/// OPP (same board, 2026-11-18: `llm soak` 15,000 tokens of Qwen2.5-1.5B
/// decode with every reply byte-identical, per-token time flat at
/// 51.4-51.9 ms, 19.3 tok/s).  ONE board: a rate above 1416 is only ever
/// selected together with a readback-VERIFIED 950 mV rail
/// (`cpu_boost::boost_for_npu_once`, `cpu clk`).
pub const DSU_PROVEN_MAX_MHZ: u32 = 1800;

/// Put `sclk_dsu` back on the boot-chain setting (GPLL / 2): the A/B
/// baseline for `cpu clk dsu boot`.
pub fn dsu_clk_set_boot_default() {
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    dsucru_write(CLKSEL_CON_BASE, wm(3, 0x3, 12));
    dsucru_write(CLKSEL_CON_BASE, wm(1, 0x1F, 7));
}

/// Put `sclk_dsu` on LPLL / `div` (1..=8).  Bench switch: the DSU sits on
/// the vdd_cpu_lit rail with the A55 cluster, so LPLL/1 runs it at the
/// A55's own rate and voltage; no OPP for a faster DSU is sourced, so this
/// never selects anything above LPLL.  Divider is written before the mux
/// (TF-A order), and the PVTPLL path is deselected last.
pub fn dsu_clk_set_lpll_div(div: u32) {
    let div = div.clamp(1, 8);
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    dsucru_write(CLKSEL_CON_BASE, wm(div - 1, 0x1F, 7));
    dsucru_write(CLKSEL_CON_BASE, wm(2, 0x3, 12));
    dsucru_write(CLKSEL_CON_BASE + 4, wm(0, 0x1, 0));
}

// ── Bus clocks between the NPU and DRAM ─────────────────────────────────────
//
// Board 2026-11-17 (Orange Pi 5B, Qwen2.5-1.5B int8 on the NPU): every NPU
// matvec ran at 5.56 GB/s per NPU port whatever the NPU's own clock was
// (PVTPLL ring labels 300..1000 and GPLL 594 all gave 1705 us for the
// 18432x1536 call).  The cap was two bus clocks the kernel never programmed:
//
//   * `aclk_center_root` (CLKSEL_CON(165) [1:0] = 0 -> `clk_700m_src`).  The
//     boot chain leaves `clk_700m_src` (CLKSEL_CON(6): mux bit 5, div [4:0])
//     on SPLL/1, and SPLL runs at half the Linux rate like GPLL and CPLL do,
//     so "700m" is ~351 MHz: 16 bytes per beat x 351 MHz = 5.6 GB/s.
//     Proof by slowing: center mux -> 400m source (198 MHz) took decode from
//     7.84 to 4.79 tok/s (NPU time x1.73; 351/198 = 1.77).
//   * `aclk_top_root` (CLKSEL_CON(8): mux [6:5] = 1 CPLL, div [4:0] = 1) =
//     CPLL 750 / 2 = 375 MHz, the next limit once the first is lifted.
//
// With `clk_700m_src` on GPLL (594 MHz) and `aclk_top_root` at CPLL/1
// (750 MHz, the Linux rate): 7.84 -> 8.32 -> 11.98 tok/s, identical text.
// Both rates are at or below the design rates in mainline clk-rk3588.c
// (702 and 750 MHz).  Field positions are from that file and were confirmed
// on silicon by the readbacks 0x820 / 0x421 / 0x0 and by the measured effect
// of each write.  `aclk_top_root` mux value 2 clocked the bus at ~12 MHz on
// this board (decode 0.32 tok/s) -- never select it.

const CLKSEL_700M_SRC: usize = CLKSEL_CON_BASE + 6 * 4;
const CLKSEL_ACLK_TOP_ROOT: usize = CLKSEL_CON_BASE + 8 * 4;
const CLKSEL_CENTER_ROOT: usize = CLKSEL_CON_BASE + 165 * 4;
/// Design ceilings (mainline Linux rates) the fast setting must not exceed.
const CLK_700M_SRC_MAX_HZ: u64 = 702_000_000;
const ACLK_TOP_ROOT_MAX_HZ: u64 = 750_000_000;

/// Live CPLL rate, same decode as [`gpll_rate_hz`] without the fractional
/// term (`RK3588_PLL_CON(104)` = CRU+0x1A0, mode field MODE_CON0 [9:8] per
/// clk-rk3588.c).  24 MHz in slow mode / powered down, 0 when unreadable.
pub fn cpll_rate_hz() -> u64 {
    let mode = (cru_read(0x280) >> 8) & 0x3;
    let con0 = cru_read(104 * 4);
    let con1 = cru_read(105 * 4);
    if mode != 1 || con1 & (1 << 13) != 0 {
        return 24_000_000;
    }
    let m = u64::from(con0 & 0x3ff);
    let p = u64::from(con1 & 0x3f);
    let s = (con1 >> 6) & 0x7;
    if p == 0 {
        return 0;
    }
    (24_000_000 * m / p) >> s
}

/// Raw words `(CLKSEL_CON(6), CLKSEL_CON(8), CLKSEL_CON(165))` for
/// `npu clk bus`.
pub fn npu_bus_clk_raw() -> (u32, u32, u32) {
    (
        cru_read(CLKSEL_700M_SRC),
        cru_read(CLKSEL_ACLK_TOP_ROOT),
        cru_read(CLKSEL_CENTER_ROOT),
    )
}

/// Lift the two bus clocks between the NPU and DRAM to their design rates:
/// `clk_700m_src` SPLL -> GPLL, `aclk_top_root` CPLL/2 -> CPLL/1.  Each
/// write happens only when the live state is exactly the one measured on
/// the board AND the resulting rate is at or below the mainline rate, so a
/// different boot chain (e.g. GPLL already at 1188 MHz) is left alone.
/// Returns `(center_lifted, top_lifted)`.
pub fn npu_bus_clk_set_fast() -> (bool, bool) {
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    let (c6, c8, c165) = npu_bus_clk_raw();
    let gpll = gpll_rate_hz();
    // aclk_center_root on the 700m source, 700m source undivided.
    let center =
        c165 & 0x3 == 0 && c6 & 0x1F == 0 && gpll > 24_000_000 && gpll <= CLK_700M_SRC_MAX_HZ;
    if center && c6 & (1 << 5) != 0 {
        cru_write(CLKSEL_700M_SRC, wm(0, 0x1, 5));
    }
    let cpll = cpll_rate_hz();
    let top = (c8 >> 5) & 0x3 == 1 && cpll > 24_000_000 && cpll <= ACLK_TOP_ROOT_MAX_HZ;
    if top && c8 & 0x1F != 0 {
        cru_write(CLKSEL_ACLK_TOP_ROOT, wm(0, 0x1F, 0));
    }
    (center, top)
}

/// Back to the boot-chain setting measured on the Orange Pi 5B (SPLL
/// source, CPLL/2): the A/B baseline for `npu clk bus boot`.
pub fn npu_bus_clk_set_boot_default() {
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    if (cru_read(CLKSEL_ACLK_TOP_ROOT) >> 5) & 0x3 == 1 {
        cru_write(CLKSEL_ACLK_TOP_ROOT, wm(1, 0x1F, 0));
    }
    cru_write(CLKSEL_700M_SRC, wm(1, 0x1, 5));
}

/// Measured CPUL PVTPLL output in MHz (STATUS & 0x3FFF).
pub fn cpul_pvtpll_status_mhz() -> u32 {
    // SAFETY: identity-mapped MMIO read; the little cluster (this CPU) is
    // by definition powered and clocked.
    unsafe { ((LITCOREGRF_BASE + CPUL_PVTPLL_STATUS) as *const u32).read_volatile() & 0x3FFF }
}

/// Raw CPUL PVTPLL dump [CON0_L, CON0_H, CON1, CON2, STATUS].
pub fn cpul_pvtpll_dump() -> [u32; 5] {
    let rd = |off: usize| -> u32 {
        // SAFETY: identity-mapped MMIO read of the always-on lit-core GRF.
        unsafe { ((LITCOREGRF_BASE + off) as *const u32).read_volatile() }
    };
    [
        rd(CPUL_PVTPLL_CON0_L),
        rd(CPUL_PVTPLL_CON0_H),
        rd(CPUL_PVTPLL_CON1),
        rd(CPUL_PVTPLL_CON2),
        rd(CPUL_PVTPLL_STATUS),
    ]
}

/// Program LPLL (the A55 cluster PLL, in the DSUCRU) to 816 MHz and mux
/// the cluster onto it — a verbatim port of U-Boot clk_pll.c
/// `rk3588_pll_set_rate` (pll_id == 2 / LPLL), the sequence Armbian's SPL
/// runs on every Orange Pi 5B boot at pre-PMIC voltage, i.e. proven safe
/// with NO rail interaction (BSP OPP: 816 MHz needs 675 mV; every
/// plausible boot voltage exceeds that).  PLL params for 816 MHz from
/// U-Boot's rk3588 auto solver: p=2, m=272, s=2 → VCO 3264 MHz (within
/// the 2.25–4.5 GHz window), 3264 >> 2 = 816.
/// Sequence: mode slow (PLL mode-con AND cluster mux) → powerdown →
/// program m/p/s → powerup → poll CON6 lock bit → mode normal → mux
/// cluster to LPLL with zeroed core dividers.  We execute ON this
/// cluster: it briefly runs at 24 MHz during the relock, exactly as it
/// does under U-Boot.
pub fn cpul_set_lpll_816mhz() -> bool {
    cpul_set_lpll_mhz(816)
}

/// LPLL (m, p, s) for a target MHz — integer PLL math, VCO 2.25-4.5 GHz:
/// rate = 24 MHz * m / p >> s.  Covers the BSP cluster0 OPP rates.
/// Verified: 816=24*272/2>>2, 1008=24*336/2>>2, 1416=24*236/2>>1,
/// 1608=24*268/2>>1, 1800=24*300/2>>1 — every VCO in range.
fn lpll_params(target_mhz: u32) -> (u32, u32, u32, u32) {
    match target_mhz {
        m if m >= 1800 => (300, 2, 1, 1800),
        m if m >= 1608 => (268, 2, 1, 1608),
        m if m >= 1416 => (236, 2, 1, 1416),
        m if m >= 1008 => (336, 2, 2, 1008),
        _ => (272, 2, 2, 816),
    }
}

/// Program LPLL (the A55 cluster PLL) directly to `target_mhz` (rounded
/// down to a table rate) and mux the cluster onto it — the U-Boot
/// clk_pll.c rk3588_pll_set_rate sequence, extended past 816 MHz.  A REAL
/// PLL (unlike the silent PVTPLL ring), so this reaches 1.8 GHz on the
/// board.  The CALLER must have raised vdd_cpu_lit to the OPP voltage
/// first.  Returns true on PLL lock.
pub fn cpul_set_lpll_mhz(target_mhz: u32) -> bool {
    const LPLL_CON0: usize = 16 * 4; // DSUCRU PLL_CON(16)
    const LPLL_CON1: usize = 17 * 4;
    const LPLL_CON6: usize = 22 * 4; // lock status (CON6 rel. = PLL_CON(22))
    const MODE_CON: usize = 0x280;
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    let (mm, pp, ss, rate) = lpll_params(target_mhz);
    // sclk_dsu may be riding this PLL (`dsu_clk_set_lpll_div`).  The only
    // DSU rate proven on a board is 1416 MHz (2026-11-17), so a faster
    // LPLL target halves the DSU first rather than dragging it to an
    // untested rate.
    let (dsu_src, _, dsu_pvtpll, _) = dsu_clk_state();
    if dsu_src == 2 && !dsu_pvtpll {
        dsu_clk_set_lpll_div(if rate > DSU_PROVEN_MAX_MHZ { 2 } else { 1 });
    }

    // Slow mode: PLL mode-con field [1:0] = 0 AND cluster mux CON5
    // [15:14] = 0 (U-Boot sets both for LPLL).
    dsucru_write(MODE_CON, wm(0, 0x3, 0));
    dsucru_write(CLKSEL_CON_BASE + 5 * 4, wm(0, 0x3, 14));
    // Power down.
    dsucru_write(LPLL_CON1, wm(1, 0x1, 13));
    // m (CON0 [9:0]); p (CON1 [5:0]), s (CON1 [8:6]).
    dsucru_write(LPLL_CON0, wm(mm, 0x3FF, 0));
    dsucru_write(LPLL_CON1, wm(pp, 0x3F, 0) | wm(ss, 0x7, 6));
    // Power up + wait for lock (CON6 bit 15).
    dsucru_write(LPLL_CON1, wm(0, 0x1, 13));
    let mut locked = false;
    for _ in 0..2_000_000 {
        // SAFETY: identity-mapped MMIO read of the DSUCRU lock status.
        let v = unsafe { ((DSUCRU_BASE + LPLL_CON6) as *const u32).read_volatile() };
        if v & (1 << 15) != 0 {
            locked = true;
            break;
        }
        core::hint::spin_loop();
    }
    if !locked {
        // Leave the cluster on the (safe) slow mode rather than an
        // unlocked PLL; caller reports the failure.
        return false;
    }
    // Normal mode + cluster mux to LPLL (CON5 [15:14] = 2), core
    // dividers 0 on CON6/CON7 (fields [4:0] and [11:7]), path fields 0.
    dsucru_write(MODE_CON, wm(1, 0x3, 0));
    dsucru_write(CLKSEL_CON_BASE + 5 * 4, wm(2, 0x3, 14));
    let divf = |d: u32, s: u32| ((0x1Fu32 << s) << 16) | (d << s);
    dsucru_write(CLKSEL_CON_BASE + 6 * 4, divf(0, 0) | divf(0, 7));
    dsucru_write(CLKSEL_CON_BASE + 7 * 4, divf(0, 0) | divf(0, 7));
    dsucru_write(CLKSEL_CON_BASE + 6 * 4, wm(0, 0x3, 5) | wm(0, 0x3, 12));
    dsucru_write(CLKSEL_CON_BASE + 7 * 4, wm(0, 0x3, 5) | wm(0, 0x3, 12));
    true
}

/// Program the big-core PLLs (B0PLL = A76 cores 4/5, B1PLL = A76 cores
/// 6/7) to 816 MHz — the same U-Boot clk_pll.c `rk3588_pll_set_rate`
/// sequence Armbian's SPL runs on every boot (pll_id 0/1 branches),
/// executed from core 0 exactly as U-Boot does (it programs these PLLs
/// before the big cores are even powered).  Register bases from U-Boot
/// cru_rk3588.h: BIGCORE0CRU = main CRU + 0x50000 (B0PLL at PLL_CON(0)),
/// BIGCORE1CRU = +0x52000 (B1PLL at PLL_CON(8) — the offsets differ per
/// cluster, verbatim from U-Boot's PLL table).  On the SMP image this
/// takes the llm-worker A76s from their BootROM clock to 816 MHz at
/// pre-PMIC voltage (proven-safe operating point).
pub fn cpub_set_816mhz() -> (bool, bool) {
    cpub_set_mhz(816)
}

/// B0PLL/B1PLL (m, p, s) for an A76 target MHz — integer PLL math, VCO in
/// [2.25, 4.5] GHz: rate = 24 MHz * m / p >> s.  Covers the BSP big-core OPP
/// rates.  Verified VCOs: 816=24*272/2>>2 (3264), 1416=24*236/2>>1 (2832),
/// 1608=24*268/2>>1 (3216), 1800=24*300/2>>1 (3600), 2016=24*336/2>>1 (4032)
/// — all in the 2.25-4.5 GHz window.
fn cpub_params(target_mhz: u32) -> (u32, u32, u32, u32) {
    match target_mhz {
        m if m >= 2016 => (336, 2, 1, 2016),
        m if m >= 1800 => (300, 2, 1, 1800),
        m if m >= 1608 => (268, 2, 1, 1608),
        m if m >= 1416 => (236, 2, 1, 1416),
        _ => (272, 2, 2, 816),
    }
}

/// Program both big-core PLLs (B0PLL = A76 cores 4/5, B1PLL = cores 6/7) to
/// `target_mhz` (rounded down to a table rate) and mux the clusters onto them
/// — the U-Boot clk_pll.c `rk3588_pll_set_rate` sequence, parameterised past
/// 816 MHz.  Executed from core 0 (it programs these PLLs before the big
/// cores run their workload).  The CALLER must have raised vdd_cpu_big0/1 to
/// the OPP voltage first for rates above the pre-PMIC-safe 816 MHz.  Returns
/// (b0_ok, b1_ok) on PLL lock.
pub fn cpub_set_mhz(target_mhz: u32) -> (bool, bool) {
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    let divf = |d: u32, s: u32| ((0x1Fu32 << s) << 16) | (d << s);
    let (mm, pp, ss, _rate) = cpub_params(target_mhz);
    let mut ok = [false, false];
    // (cru base, PLL_CON0 offset within that CRU)
    const CLUSTERS: [(usize, usize); 2] = [(0xFD81_0000, 0x00), (0xFD81_2000, 0x20)];
    for (i, &(cru, con0)) in CLUSTERS.iter().enumerate() {
        let wr = |off: usize, val: u32| {
            // SAFETY: identity-mapped MMIO write (HIWORD-masked CRU regs).
            unsafe { ((cru + off) as *mut u32).write_volatile(val) }
        };
        // Slow mode: PLL mode-con (+0x280, field [1:0]) AND the cluster
        // uclk mux CLKSEL_CON(0) bits [7:6].
        wr(0x280, wm(0, 0x3, 0));
        wr(0x300, wm(0, 0x3, 6));
        // Power down; program m/p/s; power up.
        wr(con0 + 0x4, wm(1, 0x1, 13));
        wr(con0, wm(mm, 0x3FF, 0));
        // (con0 is per-cluster: B0PLL PLL_CON(0), B1PLL PLL_CON(8).)
        wr(con0 + 0x4, wm(pp, 0x3F, 0) | wm(ss, 0x7, 6));
        wr(con0 + 0x4, wm(0, 0x1, 13));
        // Lock poll: PLL_CON(6) bit 15.
        let mut locked = false;
        for _ in 0..2_000_000 {
            // SAFETY: identity-mapped MMIO read of the lock-status reg.
            let v = unsafe { ((cru + con0 + 0x18) as *const u32).read_volatile() };
            if v & (1 << 15) != 0 {
                locked = true;
                break;
            }
            core::hint::spin_loop();
        }
        if !locked {
            continue; // cluster stays in slow mode; caller reports
        }
        // Normal mode; mux uclk back (value 2); zero the core dividers
        // (U-Boot: CON(0) B02 field [12:8], CON(1) B13 field [4:0]).
        wr(0x280, wm(1, 0x3, 0));
        wr(0x300, wm(2, 0x3, 6));
        wr(0x300, divf(0, 8));
        wr(0x304, divf(0, 0));
        ok[i] = true;
    }
    (ok[0], ok[1])
}

/// Raise the A76 big-core rails vdd_cpu_big0_s0 (RK8602 @ i2c0 0x42, cores
/// 4/5) and vdd_cpu_big1_s0 (RK8603 @ i2c0 0x43, cores 6/7) to `uv` — the
/// fan53555 buck recipe (vsel reg 0x06 = (uv-500000)/6250, enable reg 0x01
/// bit 7), same chip family as the vdd_npu rail.  Board rail map from the
/// Orange Pi 5B DTS; regulator range 550-1050 mV (rejected outside).  When
/// BL31 is in the boot chain it has already muxed the pins (i2c0m2 =
/// GPIO0_D1/D2) and ungated i2c0 while programming these always-on/boot-on
/// regulators; DigiCyst's skeleton chain has no such stage, so we ungate
/// i2c0 (`enable_i2c0`) and mux the pins (`enable_i2c0m2_pins`) ourselves.  Returns true only if BOTH rails write + read back the target
/// vsel with enable set; false on any comms/verify failure (→ caller keeps
/// the pre-PMIC-safe 816 MHz).  Post-boot only.
#[cfg(feature = "soc-rk3588")]
pub fn cpub_rail_set_uv(uv: u32) -> bool {
    if !(550_000..=1_050_000).contains(&uv) {
        return false;
    }
    let vsel = ((uv - 500_000) / 6_250) as u8;
    enable_i2c0();
    enable_i2c0m2_pins(); // DigiCyst's skeleton chain doesn't mux these; BL31 would

    // Both rails (0x42 + 0x43) programmed, ramped and verified under ONE
    // i2c0 lock section (2026-11-04 hw-bus task 3); Busy/InvalidBus = false.
    crate::drivers::i2c_rk3588::with_bus(0, |bus| {
        bus.init();
        let mut all_ok = true;
        for addr in [0x42u8, 0x43u8] {
            if bus.write_reg(addr, 0x06, &[vsel]).is_err() {
                all_ok = false;
                continue;
            }
            let mut en = [0u8; 1];
            let cur = bus.read_reg(addr, 0x01, &mut en).is_ok();
            let en_val = if cur { en[0] | 0x80 } else { 0x80 };
            let _ = bus.write_reg(addr, 0x01, &[en_val]);
        }
        // Ramp 2300 uV/us per DTS; wait ~2 ms, then verify both rails.
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 500);
        for addr in [0x42u8, 0x43u8] {
            let mut vr = [0u8; 1];
            let mut er = [0u8; 1];
            let ok = bus.read_reg(addr, 0x06, &mut vr).is_ok()
                && vr[0] == vsel
                && bus.read_reg(addr, 0x01, &mut er).is_ok()
                && er[0] & 0x80 != 0;
            all_ok = all_ok && ok;
        }
        all_ok
    })
    .unwrap_or(false)
}

#[cfg(not(feature = "soc-rk3588"))]
pub fn cpub_rail_set_uv(_uv: u32) -> bool {
    false
}

/// Set the A55 little-cluster clock — faithful port of TF-A rk3588_clk.c
/// `clk_cpul_set_rate` (we execute ON this cluster, exactly as TF-A does):
/// >= 816 MHz configures the CPUL PVTPLL in the lit-core GRF, verifies the
/// ring is alive (same dead-ring hazard as the NPU: muxing the cluster we
/// are running on onto a silent ring is fatal), then muxes DSUCRU
/// CLKSEL_CON5/6/7 to the pvtpll path; lower rates use the GPLL divider
/// path.  The CALLER must raise vdd_cpu_lit_s0 to the OPP voltage FIRST
/// (BSP cluster0_opp_table: 1008 MHz @ 675 mV, 1416 @ 762.5 mV,
/// 1608 @ 850 mV, 1800 @ 950 mV).  Returns the rate actually applied.
pub fn cpul_set_clk_mhz(rate_mhz: u32) -> u32 {
    // BITS_WITH_WMASK(v, m, s) == ((m << s) << 16) | (v << s)
    let wm = |v: u32, m: u32, s: u32| ((m << s) << 16) | (v << s);
    if rate_mhz >= 816 {
        let (mhz, ring_sel, length) = *CPUL_PVTPLL_TABLE
            .iter()
            .find(|(m, _, _)| *m <= rate_mhz)
            .unwrap_or(&CPUL_PVTPLL_TABLE[CPUL_PVTPLL_TABLE.len() - 1]);
        // TF-A sequence, register values verbatim.
        litgrf_write(CPUL_PVTPLL_CON2, 0x0004_0000);
        litgrf_write(CPUL_PVTPLL_CON0_L, 0x0700_0000 | (ring_sel << 8));
        litgrf_write(CPUL_PVTPLL_CON0_H, 0x003F_0000 | length);
        litgrf_write(CPUL_PVTPLL_CON1, 0x18);
        litgrf_write(CPUL_PVTPLL_CON0_L, 0x0002_0002);
        litgrf_write(CPUL_PVTPLL_CON0_L, 0x0001_0001);
        crate::arch::aarch64::wait_cycles(crate::arch::aarch64::counter_frequency_hz() / 2000);
        if cpul_pvtpll_status_mhz() == 0 {
            // Ring silent — take the GPLL divider path instead (below).
        } else {
            // corel mux -> pvtpll (TF-A: CON7 PVTPLL_PATH, CON6+CON7
            // CLK_PATH_PVTPLL).
            dsucru_write(CLKSEL_CON_BASE + 7 * 4, wm(1, 0x1, 14));
            dsucru_write(CLKSEL_CON_BASE + 6 * 4, wm(2, 0x3, 5) | wm(2, 0x3, 12));
            dsucru_write(CLKSEL_CON_BASE + 7 * 4, wm(2, 0x3, 5) | wm(2, 0x3, 12));
            return mhz;
        }
    }
    // Normal path: GPLL divider on CON6/CON7 + mux CON5 to GPLL
    // (TF-A `clk_cpul_set_rate` non-pvtpll branch, div = ceil(GPLL/rate)-1).
    let gpll = gpll_rate_hz();
    let div = gpll
        .div_ceil((rate_mhz.max(1) as u64) * 1_000_000)
        .clamp(1, 32) as u32
        - 1;
    let divf = |d: u32, s: u32| ((0x1Fu32 << s) << 16) | (d << s);
    // TF-A rockchip_clock_init: "set gpll src div to 0 for cpul" —
    // DSUCRU CON5 bits [13:9].  The BootROM leaves this at /2, which
    // halved the GPLL path on the board (594 -> 296 MHz measured).
    dsucru_write(CLKSEL_CON_BASE + 5 * 4, divf(0, 9));
    dsucru_write(CLKSEL_CON_BASE + 6 * 4, divf(div, 0) | divf(div, 7));
    dsucru_write(CLKSEL_CON_BASE + 7 * 4, divf(div, 0) | divf(div, 7));
    dsucru_write(CLKSEL_CON_BASE + 5 * 4, wm(1, 0x3, 14)); // NOR_GPLL
    dsucru_write(CLKSEL_CON_BASE + 6 * 4, wm(0, 0x3, 5) | wm(0, 0x3, 12));
    dsucru_write(CLKSEL_CON_BASE + 7 * 4, wm(0, 0x3, 5) | wm(0, 0x3, 12));
    (gpll / (div + 1) as u64 / 1_000_000) as u32
}

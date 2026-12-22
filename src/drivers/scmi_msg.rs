//! Pure SCMI (Arm System Control and Management Interface) message math for
//! the RK3588 TF-A clock server, kernel-import-free so host tests can
//! `#[path]`-mount it (same pattern as `drivers/sd_math.rs`).  The MMIO/SMC
//! glue is `drivers/scmi_rk3588.rs`.
//!
//! Why it exists (2026-12-17, Orange Pi 5 Plus): the 5 Plus boots through the
//! vendor SPL in its SPI flash straight into our TF-A BL31 + kernel, so the
//! first stage that programs the SD controller's source clock on the 5B
//! (`boot/rk3588-skeleton` `program_cclk_sd`, secure EL3) never runs.
//! `cclk_sd` stays where the vendor SPL left it (~50 MHz), the kernel's
//! `cclk_policy_hz` mirror still assumes 148.5 MHz at the card, and a model
//! pack loads at 3.1 MB/s (board, 2026-12-17: `disk mode=hs
//! cclk_khz=148500 div=2` -> real card clock 6.2 MHz).  The kernel cannot
//! touch the secure CRU (any NS access aborts), so it asks BL31 over SCMI
//! exactly like Linux (`clocks = <&scmi_clk SCMI_CCLK_SD>`).
//!
//! Layouts are TF-A v2.12 (`drivers/scmi-msg/smt.c`, `clock.h`,
//! `plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c`), pinned in
//! `tools/build_rk3588_bl31.sh`.

#![allow(dead_code)]

/// Rockchip `SiP` function id that makes BL31 process SCMI agent 0's shared
/// memory channel (`rockchip_sip_svc.h` `RK_SIP_SCMI_AGENT0`; Linux
/// rk3588-base.dtsi `arm,smc-id = <0x82000010>`).
pub const RK_SIP_SCMI_AGENT0: u32 = 0x8200_0010;

/// Agent 0 shared-memory channel: `SCMI_SHARE_MEM_BASE` = `DDR_SHARE_MEM`
/// (1 MiB) + 15 x 4 KiB = 0x10F000, 4 KiB (`rk3588_def.h`; Linux
/// `scmi_shmem: sram@0` under `sram@10f000`).  Non-secure DRAM: TF-A's DDR
/// firewall secures only [0, 1 MiB) (`secure.c` `ddr_fw_rgn_config(0, 1, 0)`).
pub const SHMEM_BASE: u64 = 0x0010_F000;
pub const SHMEM_SIZE: usize = 0x1000;

/// `struct smt_header` byte offsets.
pub const SMT_STATUS: usize = 0x04;
pub const SMT_FLAGS: usize = 0x10;
pub const SMT_LENGTH: usize = 0x14;
pub const SMT_MSG_HEADER: usize = 0x18;
pub const SMT_PAYLOAD: usize = 0x1C;
/// Channel status bits: FREE = the platform finished (agent clears it to
/// post a message), ERROR = the platform refused the channel.
pub const SMT_STATUS_FREE: u32 = 1 << 0;
pub const SMT_STATUS_ERROR: u32 = 1 << 1;

/// Clock management protocol and the two messages used here.
pub const PROTOCOL_CLOCK: u32 = 0x14;
pub const CLOCK_RATE_SET: u32 = 0x5;
pub const CLOCK_RATE_GET: u32 = 0x6;

/// RK3588 SCMI clock id of the SD controller source clock
/// (`rk3588_clk.h` `SCMI_CCLK_SD`, Linux `rockchip,rk3588-cru.h`).
pub const SCMI_CCLK_SD: u32 = 9;

/// SCMI status 0 = success; negatives are SCMI error codes.
pub const SCMI_SUCCESS: i32 = 0;

/// Message header: id [7:0], type [9:8] (0 = command), protocol [17:10],
/// token [27:18].
pub const fn msg_header(protocol: u32, message_id: u32, token: u32) -> u32 {
    (message_id & 0xFF) | ((protocol & 0xFF) << 10) | ((token & 0x3FF) << 18)
}

/// The constants TF-A's `clk_scmi_cclk_sdmmc_{get,set}_rate` compute with
/// (they are NOT read from the PLLs: `GPLL_RATE`, `SPLL_RATE`, `OSC_HZ`).
pub const TFA_GPLL_HZ: u64 = 1_188_000_000;
pub const TFA_SPLL_HZ: u64 = 702_000_000;
pub const TFA_OSC_HZ: u64 = 24_000_000;

/// `cclk_sd` parent as TF-A encodes it in SCRU `CLKSEL_CON(3)` [13:12].
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum CclkParent {
    Gpll,
    Spll,
    Osc,
}

/// The rate to ask TF-A for so it programs `cclk_sd = GPLL / n` with the
/// SAME divider the 5B's first stage picks (`n = ceil(gpll_half_hz /
/// 150 MHz)`, `gpll_half_hz` = `blk_dwmmc::gpll_hz`, which carries the
/// project's 2x convention) — so `sd_math::cclk_policy_hz` stays the true
/// card base clock afterwards.
///
/// TF-A's `set_rate` takes the 24 MHz branch when `24 MHz % rate == 0`, the
/// SPLL branch when `702 MHz % rate == 0`, else GPLL with `div =
/// ceil(1188 MHz / rate)`.  Asking for exactly `1188 MHz / n` gives `div =
/// n`; the two divisibility traps only bite for n >= 50 (rate <= 24 MHz) or
/// when 702 MHz is a multiple, which no n in 1..=8 hits.  `None` when no
/// safe request exists.
pub fn cclk_sd_request_hz(gpll_half_hz: u64) -> Option<u64> {
    if gpll_half_hz == 0 || gpll_half_hz > 2_000_000_000 {
        return None;
    }
    let n = gpll_half_hz.div_ceil(150_000_000).clamp(1, 64);
    let rate = TFA_GPLL_HZ / n;
    if rate == 0 || TFA_OSC_HZ.is_multiple_of(rate) || TFA_SPLL_HZ.is_multiple_of(rate) {
        return None;
    }
    // TF-A divides back: the request must land on exactly `n`.
    if TFA_GPLL_HZ.div_ceil(rate) != n {
        return None;
    }
    Some(rate)
}

/// Undo TF-A's `get_rate` (`parent_const / (field + 1)`) into the register
/// state it read: the parent and the divider `field + 1`.  GPLL is tried
/// first (it is what every loader programs); a rate that is an exact
/// quotient of none of the three constants is `None`.
pub fn decode_cclk_sd_rate(rate: u64) -> Option<(CclkParent, u64)> {
    if rate == 0 {
        return None;
    }
    for (parent, base) in [
        (CclkParent::Gpll, TFA_GPLL_HZ),
        (CclkParent::Spll, TFA_SPLL_HZ),
        (CclkParent::Osc, TFA_OSC_HZ),
    ] {
        if base % rate == 0 {
            let div = base / rate;
            if (1..=64).contains(&div) {
                return Some((parent, div));
            }
        }
    }
    None
}

/// Card base clock (CLKDIV = 0) for a decoded `cclk_sd`: the RK3288-style
/// `dw_mmc` glue halves the CIU input (`RK3288_CLKGEN_DIV` = 2).  For a GPLL
/// parent the TRUE GPLL is used (`2 * gpll_half_hz`, the project's
/// convention), not TF-A's constant; SPLL/OSC are TF-A's constants (SPLL is
/// fixed by the DDR/secure firmware, OSC is the crystal).
pub fn card_base_hz(parent: CclkParent, div: u64, gpll_half_hz: u64) -> u64 {
    if div == 0 {
        return 0;
    }
    let parent_hz = match parent {
        CclkParent::Gpll => gpll_half_hz.saturating_mul(2),
        CclkParent::Spll => TFA_SPLL_HZ,
        CclkParent::Osc => TFA_OSC_HZ,
    };
    parent_hz / div / 2
}

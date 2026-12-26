/// Audio driver — RK3588 I2S0/I2S1 controller + ES8388 codec (Orange Pi 5B,
/// 5 Plus, 5 Ultra)
///
/// 2026-12-16: the controller, its pads, lane routes, clock master, trcm
/// mode and interrupt come from the board table (`crate::boards`, generated
/// from the board's mainline DT), and the build selects this driver with the
/// CODEC feature `codec-es8388` (no longer `board-orangepi-5b`):
///
///   * 5B: I2S1 (`i2s@fe480000`), the ES8388 is the clock master, MCLK from
///     the PMU1CRU I2S1 chain - the path described below, unchanged.
///   * 5 Plus / 5 Ultra: I2S0 (`i2s@fe470000`, `PD_AUDIO`, main CRU), the `SoC`
///     is the clock master (`simple-audio-card,bitclock-master = <&daicpu>`,
///     rk3588-orangepi-5.dtsi), so I2S0 runs as MASTER (CKR/CLKDIV as
///     mainline `rockchip_i2s_tdm.c` `rockchip_i2s_tdm_hw_params` computes
///     them) and the codec as SLAVE (MASTERMODE.MSC = 0, es8328.c), MCLK from
///     `cru_audio_rk3588::enable_i2s0_mclkout`.  BOARD-UNVERIFIED.
///
/// Original 5B notes follow.
///
/// The Orange Pi 5B routes its 3.5 mm headphone jack through an **ES8388**
/// codec. The differences below
/// are all taken from the board device tree
/// (.state/tmp/rk3588s-orangepi-5b.dts) cross-checked against the mainline
/// rk3588-base.dtsi:
///
///   * Codec:   compatible "everest,es8388", I2C addr **0x10**  (dts 3611/3612)
///   * Bus:     i2c@fec80000 = **I2C6**                          (dts 3597)
///   * I2S:     i2s@fe480000 = I2S1 (base already correct)       (dts 2417)
///   * Clocking: the sound card's `bitclock-master`/`frame-master` point at
///     the CODEC node (dts 7164/7166) → the **ES8388 is the I2S master** and
///     our I2S1 controller must run as **slave**. MCLK 12.288 MHz is fed to
///     the codec from I2S1's MCLKOUT (codec `assigned-clock-rates = 0xbb8000`,
///     dts 3620). See `cru_audio_rk3588::enable_i2s1_mclkout`.
///   * Route:   `rockchip,i2s-tx-route = <3 2 1 0>` (dts 2432) — the codec is
///     wired to **SDO3**, so I2S1's TX path must be routed 3→2→1→0.
///
/// The audio path is:
///
///   CPU → I2S1 controller (`0xFE48_0000`, slave) → ES8388 (I2C6 @ 0x10) → jack
///   (Orange Pi 5B; bus, address and pads come from the board table,
///   `crate::boards`, since 2026-12-16)
///                     └── MCLKOUT 12.288 MHz ──────────┘
///
/// Public surface mirrors `audio_es8316` so the `audio_out` facade can select
/// between the two at compile time.
///
/// Source: Rockchip RK3588 TRM §12 — I2S/TDM Controller
///         Everest Semiconductor ES8388 Datasheet
///         Linux sound/soc/codecs/es8328.c (ES8388 shares the ES8328 map)
use crate::boards::{ClockMaster, Trcm};
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_AUDIO;

/// The board's ES8388 (2026-12-16, board tables): the board DT's
/// `everest,es8388` node via `crate::boards` - 5B: I2C6 @ 0x10 on the
/// i2c6m3 pads, I2S1 (the values this driver hard-coded before); 5 Plus and
/// 5 Ultra: I2C7 @ 0x11 on the i2c7m0 pads, I2S0.  `None` = no ES8388 in the
/// board's DT: probe/init refuse with last-err "no-es8388-on-board".
const CODEC: Option<crate::boards::Codec> = match crate::boards::current().codec {
    Some(c) if matches!(c.kind, crate::boards::CodecKind::Es8388) => Some(c),
    _ => None,
};

/// I2C bus of the board's ES8388 (0 when the board has none).
pub const fn codec_bus() -> u8 {
    match CODEC {
        Some(c) => c.dev.bus,
        None => 0,
    }
}

/// 7-bit I2C address of the board's ES8388 (0 when the board has none).
pub const fn codec_addr() -> u8 {
    match CODEC {
        Some(c) => c.dev.addr,
        None => 0,
    }
}

/// The I2S controller the board's sound card joins to the ES8388.
const LINK: Option<crate::boards::I2sLink> = match CODEC {
    Some(c) => c.i2s,
    None => None,
};

/// MMIO base of that controller (0 = none; nothing touches MMIO then:
/// `init` refuses first).  5B: `0xFE48_0000` = `memory::RK3588_I2S1_BASE`,
/// the base this driver hard-coded before 2026-12-16.
pub const fn i2s_base() -> usize {
    match LINK {
        Some(l) => l.base,
        None => 0,
    }
}

/// GIC interrupt id of that controller (its DT `interrupts`): 5B I2S1
/// `GIC_SPI` 181 = 213 (the former `I2S1_IRQ_ID`), 5 Plus / 5 Ultra I2S0
/// `GIC_SPI` 180 = 212.  `None`: live playback is unavailable.
pub const I2S_IRQ_ID: Option<u32> = match LINK {
    Some(l) => l.gic_irq(),
    None => None,
};

/// The two RK3588 8-channel I2S/TDM controllers this driver can clock.
/// Bases: rk3588-base.dtsi `i2s0_8ch: i2s@fe470000`,
/// `i2s1_8ch: i2s@fe480000`.  Their MCLK chains differ (I2S0: main CRU +
/// `PD_AUDIO`; I2S1: PMU1CRU), so any other controller is refused.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum I2sCtl {
    I2s0,
    I2s1,
}

pub const fn i2s_ctl(base: usize) -> Option<I2sCtl> {
    match base {
        memory::RK3588_I2S0_BASE => Some(I2sCtl::I2s0),
        memory::RK3588_I2S1_BASE => Some(I2sCtl::I2s1),
        _ => None,
    }
}

/// Maximum sample rate (Hz).
pub const MAX_SAMPLE_RATE: u32 = 96_000;
/// Default sample rate (Hz).
pub const DEFAULT_SAMPLE_RATE: u32 = 48_000;
/// Maximum channels (stereo).
pub const MAX_CHANNELS: u8 = 2;

// ---------------------------------------------------------------------------
// I2S/TDM controller registers (offset from I2S base)
// Source: Rockchip RK3588 TRM §12.4 — I2S register map.  I2S0_8CH and
// I2S1_8CH are the same block (rk3588-base.dtsi: both
// `compatible = "rockchip,rk3588-i2s-tdm"`), so one map serves both.
// ---------------------------------------------------------------------------
mod i2s_reg {
    pub const TXCR: usize = 0x0000;
    pub const RXCR: usize = 0x0004;
    pub const CKR: usize = 0x0008;
    pub const TXFIFOLR: usize = 0x000C;
    /// KNOWN WRONG, kept on purpose (2026-12-16): mainline
    /// `rockchip_i2s_tdm.h` has `I2S_DMACR 0x0010` and `I2S_INTCR 0x0014`
    /// (INTSR 0x0018), so the live-playback interrupt arm in
    /// `audio_es8388_live.rs` writes DMACR and the TX interrupt is never
    /// enabled (live playback then latches off and the polled path plays).
    /// Not corrected in the change that generalised this driver to I2S0,
    /// which had to keep the 5B path byte-identical; fixing it is one line
    /// here and needs a board check of `listen talk`.
    pub const INTCR: usize = 0x0010;
    pub const XFER: usize = 0x001C;
    pub const CLR: usize = 0x0020;
    pub const TXDR: usize = 0x0024;
    pub const RXDR: usize = 0x0028;
    pub const RXFIFOLR: usize = 0x002C;
    pub const CLKDIV: usize = 0x0038;
}

// XFER register bits
const XFER_TXS: u32 = 1 << 0; // TX start
const XFER_RXS: u32 = 1 << 1; // RX start

// CLR register bits
const CLR_TXC: u32 = 1 << 0; // Clear TX FIFO
const CLR_RXC: u32 = 1 << 1; // Clear RX FIFO

// TXCR / RXCR bits
const CR_VDW_16BIT: u32 = 0x0F; // Valid Data Width: 16-bit
const CR_VDW_24BIT: u32 = 0x17; // Valid Data Width: 24-bit
const CR_CSR_2CH: u32 = 0 << 15; // Channel Select: 2 channels

// CKR bits (mainline rockchip_i2s_tdm.h).  5B: the ES8388 is the
// bit/frame clock master, so I2S1 is SLAVE; 5 Plus / 5 Ultra: I2S0 is the
// MASTER (board table `clock_master`).
const CKR_MSS_SLAVE: u32 = 1 << 27; // I2S_CKR_MSS_SLAVE: external BCLK/LRCK
const CKR_MSS_MASTER: u32 = 0 << 27; // I2S_CKR_MSS_MASTER
const CKR_CKP_NORMAL: u32 = 0 << 26; // I2S_CKR_CKP_NORMAL (TLP/RLP normal = 0)
/// `rockchip,trcm-sync-tx-only` (5B DTS 2428; rk3588-orangepi-5.dtsi
/// `&i2s0_8ch`): RX runs on the TX LRCK/BCLK.
/// `rockchip_i2s_tdm.h`: `I2S_CKR_TRCM_TXONLY` = 1 << 28.
const CKR_TRCM_TXONLY: u32 = 1 << 28;
/// `I2S_CKR_TSD(x)` = (x - 1) << 0, `I2S_CKR_RSD(x)` = (x - 1) << 8: BCLKs per
/// LRCK frame in master mode.
const CKR_TSD_SHIFT: u32 = 0;
const CKR_RSD_SHIFT: u32 = 8;
/// `I2S_CLKDIV_TXM(x)` = (x - 1) << 0, `I2S_CLKDIV_RXM(x)` = (x - 1) << 8:
/// MCLK per BCLK in master mode.
const CLKDIV_TXM_SHIFT: u32 = 0;
const CLKDIV_RXM_SHIFT: u32 = 8;

/// Master-mode frame (2026-12-16, 5 Plus / 5 Ultra): the numbers mainline
/// `rockchip_i2s_tdm_hw_params` computes for 48 kHz S16 stereo on these
/// boards - `frame_width = 64` (`rockchip_i2s_tdm.c` probe; simple-card sets
/// no TDM slots here), MCLK = `simple-audio-card,mclk-fs = <256>` x 48 kHz =
/// 12.288 MHz (the rate `cru_audio_rk3588::enable_i2s0_mclkout` programs),
/// `div_bclk = DIV_ROUND_CLOSEST(mclk, frame_width * rate)` = 4,
/// `div_lrck = bclk / rate` = 64, written by `rockchip_i2s_trcm_mode` as
/// CLKDIV TXM|RXM and CKR TSD|RSD.  The frame is FIXED at 48 kHz, as it is on
/// the 5B (codec master at 256 fs from a fixed 12.288 MHz MCLK): every
/// in-kernel caller asks for 48 kHz; another rate plays at 48 kHz.
pub const MASTER_MCLK_HZ: u32 = 12_288_000;
pub const MASTER_RATE_HZ: u32 = 48_000;
pub const MASTER_FRAME_WIDTH: u32 = 64;

/// Lanes of one direction as programmed (2026-12-16): the board table's
/// `rockchip,i2s-tx-route` / `-rx-route`.  Mainline
/// `rockchip_i2s_tdm_path_prepare` takes exactly `CH_GRP_MAX` = 4 entries,
/// each 0..=3 and all different (`rockchip_i2s_tdm_path_check`), and
/// refuses anything else; with no property it writes nothing, and the
/// binding (rockchip,i2s-tdm.yaml) says the lanes are then "mapped
/// one-to-one" - so an empty table route is the identity [0, 1, 2, 3]
/// (we write the whole TXCR/RXCR word, so the default must be spelled out).
/// `None` = a route Linux would refuse: `init` refuses it too.
pub const fn route4(route: &[u8]) -> Option<[u8; 4]> {
    if route.is_empty() {
        return Some([0, 1, 2, 3]);
    }
    if route.len() != 4 {
        return None;
    }
    let mut i = 0;
    while i < 4 {
        if route[i] > 3 {
            return None;
        }
        let mut j = i + 1;
        while j < 4 {
            if route[i] == route[j] {
                return None;
            }
            j += 1;
        }
        i += 1;
    }
    Some([route[0], route[1], route[2], route[3]])
}

/// TX path routing, e.g. the 5B's `rockchip,i2s-tx-route = <3 2 1 0>` (codec
/// on SDO3).
///
/// CONFIDENCE: best-effort. No RK3588 TRM I2S/TDM excerpt exists in-repo
/// (grep of docs/ and .state/ for the TXCR PATH layout found only the DTS
/// requirement itself), so the field layout is taken from the mainline Linux
/// driver `sound/soc/rockchip/rockchip_i2s_tdm.c`:
///
///     #define I2S_TXCR_PATH(x, v)  ((v) << (I2S_TXCR_PATH_SHIFT + (x) * 2))
///     I2S_TXCR_PATH_SHIFT = 23      // PATH0=[24:23] PATH1=[26:25] …
///
/// The driver programs `for i in 0..4: val |= PATH(i, route[i])`, so for
/// route `<3 2 1 0>`:
///   PATH(0,3)=3<<23 | PATH(1,2)=2<<25 | PATH(2,1)=1<<27 | PATH(3,0)=0<<29.
/// If silicon shows audio on the wrong SDO / silence, verify this against the
/// RK3588 TRM I2S-TDM chapter — this field and the SLAVE bit are the two
/// board-routing assumptions the diag path (`say probe`) exists to falsify.
const I2S_TXCR_PATH_SHIFT: u32 = 23;

/// Pure helper: build the TXCR path-route field from a 4-entry route table.
/// Kept as a `const fn` so the host tests can pin the exact bit pattern.
const fn txcr_route(route: [u8; 4]) -> u32 {
    path_route(route, I2S_TXCR_PATH_SHIFT)
}

/// RX path routing, e.g. the 5B's `rockchip,i2s-rx-route = <1 3 2 0>` (DTS
/// 2433).  `rockchip_i2s_tdm.h`: `I2S_RXCR_PATH(x`, v) = v << (17 + 2x).  Same
/// best-effort confidence as the TX route above; `audio rec-probe` style
/// board checks (RX FIFO level rising, non-zero RMS) falsify it.
const I2S_RXCR_PATH_SHIFT: u32 = 17;

const fn rxcr_route(route: [u8; 4]) -> u32 {
    path_route(route, I2S_RXCR_PATH_SHIFT)
}

const fn path_route(route: [u8; 4], shift: u32) -> u32 {
    let mut val = 0u32;
    let mut i = 0;
    while i < 4 {
        val |= (route[i] as u32) << (shift + (i as u32) * 2);
        i += 1;
    }
    val
}

/// CKR for the link (2026-12-16).  Codec master (5B): SLAVE | trcm tx-only,
/// exactly the word this driver wrote before (no TSD/RSD: unused in slave
/// mode).  CPU master (5 Plus / 5 Ultra): MASTER | trcm tx-only | TSD(64) |
/// RSD(64), the bits mainline `rockchip_i2s_tdm_set_fmt` (MSS, CKP/TLP/RLP
/// normal for "i2s" `NB_NF`) and `rockchip_i2s_trcm_mode` set.  `None` for a
/// trcm mode other than tx-only: the XFER start rules below (capture starts
/// TXS | RXS; TX keeps running while recording) and the codec's shared-LRCK
/// write (DACCONTROL21) are written for one LRCK driven by TX, and no board
/// table has another mode.
pub const fn ckr_value(master: ClockMaster, trcm: Trcm) -> Option<u32> {
    let trcm_bits = match trcm {
        Trcm::TxOnly => CKR_TRCM_TXONLY,
        Trcm::Independent | Trcm::RxOnly => return None,
    };
    match master {
        ClockMaster::Codec => Some(CKR_MSS_SLAVE | CKR_CKP_NORMAL | trcm_bits),
        ClockMaster::Cpu => Some(
            CKR_MSS_MASTER
                | CKR_CKP_NORMAL
                | trcm_bits
                | ((MASTER_FRAME_WIDTH - 1) << CKR_RSD_SHIFT)
                | ((MASTER_FRAME_WIDTH - 1) << CKR_TSD_SHIFT),
        ),
    }
}

/// CLKDIV for the link (2026-12-16).  Codec master (5B): the nominal
/// divider this driver always wrote, `max(1, 12.288 MHz / (rate * 256))`
/// (unused in slave mode).  CPU master: `TXM(div_bclk)` | `RXM(div_bclk)` with
/// `div_bclk` = `DIV_ROUND_CLOSEST(MASTER_MCLK_HZ`, `MASTER_FRAME_WIDTH` *
/// `MASTER_RATE_HZ`) = 4, i.e. 0x0303 (see [`MASTER_MCLK_HZ`]).
pub const fn clkdiv_value(master: ClockMaster, sample_rate: u32) -> u32 {
    match master {
        ClockMaster::Codec => {
            let div = 12_288_000u32 / (sample_rate * 256);
            if div == 0 {
                1
            } else {
                div
            }
        }
        ClockMaster::Cpu => {
            let bclk = MASTER_FRAME_WIDTH * MASTER_RATE_HZ;
            let div_bclk = (MASTER_MCLK_HZ + bclk / 2) / bclk;
            ((div_bclk - 1) << CLKDIV_RXM_SHIFT) | ((div_bclk - 1) << CLKDIV_TXM_SHIFT)
        }
    }
}

// ---------------------------------------------------------------------------
// ES8388 codec registers (accessed via I2C). ES8388 shares the ES8328 map.
// Source: Everest Semiconductor ES8388 Datasheet / Linux es8328.c
// ---------------------------------------------------------------------------
#[allow(dead_code)]
mod es8388 {
    pub const CONTROL1: u8 = 0x00; // chip control / ref
    pub const CONTROL2: u8 = 0x01;
    pub const CHIPPOWER: u8 = 0x02; // ADC/DAC/analog power sequencing
    pub const ADCPOWER: u8 = 0x03;
    pub const DACPOWER: u8 = 0x04; // LOUT1/ROUT1 + DAC L/R enables
    pub const MASTERMODE: u8 = 0x08; // MSC (master) + BCLK divider
    pub const ADCCONTROL1: u8 = 0x09; // mic PGA gain, L[7:4] R[3:0] x 3 dB
    pub const ADCCONTROL2: u8 = 0x0A; // input select: LINSEL[7:6] RINSEL[5:4]
    pub const ADCCONTROL3: u8 = 0x0B; // differential / mono mix
    pub const ADCCONTROL4: u8 = 0x0C; // ADC serial format + word length
    pub const ADCCONTROL5: u8 = 0x0D; // ADC MCLK/LRCK ratio
    pub const ADCCONTROL8: u8 = 0x10; // left ADC digital volume
    pub const ADCCONTROL9: u8 = 0x11; // right ADC digital volume
    pub const DACCONTROL1: u8 = 0x17; // serial format + word length
    pub const DACCONTROL2: u8 = 0x18; // MCLK/LRCK ratio (fs)
    pub const DACCONTROL3: u8 = 0x19; // DAC (un)mute — written last
    pub const LDACVOL: u8 = 0x1A; // left DAC digital volume
    pub const RDACVOL: u8 = 0x1B; // right DAC digital volume
    pub const DACCONTROL16: u8 = 0x26; // mixer select (LIN/RIN passthrough)
    pub const DACCONTROL17: u8 = 0x27; // left mixer: DAC→LOUT1 enable/gain
    pub const DACCONTROL20: u8 = 0x2A; // right mixer: DAC→ROUT1 enable/gain
    pub const DACCONTROL21: u8 = 0x2B; // bit 7 SLRCK: ADC uses the DAC LRCK
    pub const LOUT1VOL: u8 = 0x2E; // headphone L analog volume
    pub const ROUT1VOL: u8 = 0x2F; // headphone R analog volume
    pub const LOUT2VOL: u8 = 0x30;
    pub const ROUT2VOL: u8 = 0x31;
}

// ---------------------------------------------------------------------------
// ES8388 playback bring-up sequence (fixed, 16-bit I2S, master codec).
//
// Ported from the canonical ES8388/ES8328 playback bring-up (Linux es8328.c
// power sequencing + esp-adf/U-Boot register recipes). Order matters:
//   1. Put the codec in master mode and power the chip DOWN.
//   2. Enable the internal reference and bias.
//   3. Power the ADC down (playback only), power the DAC + LOUT1/ROUT1 up.
//   4. Configure the serial port (16-bit I2S) and 256fs ratio.
//   5. Set digital + analog volumes and route DAC→OUT1 (LIN passthrough off).
//   6. Power the chip UP, then UN-MUTE the DAC last (avoids the power pop).
//
// Each step carries a stage label; on an I2C NACK `init()` records it in
// AUDIO_LAST_ERR so a single serial `say probe` pinpoints the failing write
// without reflashing extra diagnostics.
// ---------------------------------------------------------------------------
#[derive(Copy, Clone)]
pub struct InitStep {
    pub reg: u8,
    pub val: u8,
    pub stage: &'static str,
}

const fn step(reg: u8, val: u8, stage: &'static str) -> InitStep {
    InitStep { reg, val, stage }
}

pub const ES8388_INIT_SEQ: &[InitStep] = &[
    // -- master mode + power down for a clean bring-up --
    step(es8388::MASTERMODE, 0x80, "mastermode"), // MSC=1 (codec is I2S master)
    step(es8388::CHIPPOWER, 0xF3, "chippower-down"), // power all down first
    // -- reference / bias --
    step(es8388::CONTROL1, 0x05, "control1"), // enable ref, soft-start
    step(es8388::CONTROL2, 0x40, "control2"), // default analog bias
    // -- playback power: ADC off, DAC + LOUT1/ROUT1 on --
    step(es8388::ADCPOWER, 0xFF, "adcpower"), // ADC fully powered down
    step(es8388::DACPOWER, 0x3C, "dacpower"), // DACL/DACR + LOUT1/ROUT1 on
    // -- serial format: 16-bit I2S, 256fs --
    step(es8388::DACCONTROL1, 0x18, "fmt"), // I2S, 16-bit word length
    step(es8388::DACCONTROL2, 0x02, "ratio"), // MCLK/LRCK = 256fs
    // -- digital volume 0 dB --
    step(es8388::LDACVOL, 0x00, "ldacvol"),
    step(es8388::RDACVOL, 0x00, "rdacvol"),
    // -- mixer: route DAC→OUT1, disable LIN/RIN passthrough --
    step(es8388::DACCONTROL16, 0x00, "mixsel"), // no LIN/RIN into output mixer
    step(es8388::DACCONTROL17, 0xB8, "lmixer"), // LDAC→left mixer enable + gain
    step(es8388::DACCONTROL20, 0xB8, "rmixer"), // RDAC→right mixer enable + gain
    // -- analog output volumes (~ -3 dB headphone default) --
    step(es8388::LOUT1VOL, 0x1E, "lout1vol"),
    step(es8388::ROUT1VOL, 0x1E, "rout1vol"),
    step(es8388::LOUT2VOL, 0x1E, "lout2vol"),
    step(es8388::ROUT2VOL, 0x1E, "rout2vol"),
    // -- one LRCK for ADC and DAC: I2S1 runs trcm tx-only (DTS 2428) --
    step(es8388::DACCONTROL21, 0x80, "slrck"),
    // -- power the chip up, then unmute last --
    step(es8388::CHIPPOWER, 0x00, "chippower-up"),
    step(es8388::DACCONTROL3, 0x00, "unmute"), // DAC unmuted (normal operation)
];

/// Capture on (2026-12-02, BOARD-UNVERIFIED): the Orange Pi 5B's onboard
/// microphone sits on LINPUT2/RINPUT2 and the headset mic on
/// LINPUT1/RINPUT1 (DTS simple-audio-card routing, line 7169).  Values from
/// Linux es8328.c / the esp-adf ES8388 recipe.  The ADC stays powered down
/// outside recording (init powers it off), so playback never pays for it.
pub const ES8388_CAPTURE_ON: &[InitStep] = &[
    step(es8388::ADCCONTROL1, 0x88, "adc-pga"), // +24 dB mic PGA, L and R
    step(es8388::ADCCONTROL2, 0x50, "adc-insel"), // LINPUT2/RINPUT2 (onboard)
    step(es8388::ADCCONTROL3, 0x02, "adc-ctl3"), // stereo, no mono mix
    step(es8388::ADCCONTROL4, 0x0C, "adc-fmt"), // I2S, 16-bit
    step(es8388::ADCCONTROL5, 0x02, "adc-ratio"), // 256fs (= DAC, 48 kHz)
    step(es8388::ADCCONTROL8, 0x00, "adc-lvol"), // 0 dB digital
    step(es8388::ADCCONTROL9, 0x00, "adc-rvol"),
    step(es8388::ADCPOWER, 0x00, "adc-power-on"), // ADC L/R + mic bias on
];

/// Capture off: ADC and mic bias back down.
pub const ES8388_CAPTURE_OFF: &[InitStep] = &[step(es8388::ADCPOWER, 0xFF, "adc-power-off")];

/// The value a sequence step writes on this link (2026-12-16).  The tables
/// above are the 5B's: the ES8388 is the clock master (MASTERMODE.MSC = 1)
/// and divides its 12.288 MHz MCLK by 256 (DACCONTROL2 / ADCCONTROL5 ratio
/// 0x02).  With the `SoC` as master (5 Plus / 5 Ultra) the codec is a
/// consumer, and mainline es8328.c programs it so: `es8328_set_dai_fmt`
/// `CBC_CFC` clears `ES8328_MASTERMODE_MSC` (bit 7), `es8328_hw_params` with
/// `!provider` writes `mclkdiv2 = 0` (`ES8328_MASTERMODE_MCLKDIV2`, bit 6) and
/// `ratio = 0` into `ES8328_RATEMASK` (bits [4:0]) of DACCONTROL2 (playback)
/// and ADCCONTROL5 (capture) - es8328.h.  Every other step is the same on
/// both, and a codec-master link gets every value unchanged.
pub const fn codec_step_value(master: ClockMaster, reg: u8, val: u8) -> u8 {
    match master {
        ClockMaster::Codec => val,
        ClockMaster::Cpu => match reg {
            es8388::MASTERMODE => val & !((1 << 7) | (1 << 6)),
            es8388::DACCONTROL2 | es8388::ADCCONTROL5 => val & !0x1F,
            _ => val,
        },
    }
}

/// One 16-bit stereo frame as the FIFO word (HWT = 0): left low, right high.
#[must_use]
pub const fn stereo_word(l: i16, r: i16) -> u32 {
    (l as u16 as u32) | ((r as u16 as u32) << 16)
}

/// The two samples of one received FIFO word (see [`stereo_word`]).
#[must_use]
pub const fn split_stereo_word(w: u32) -> (i16, i16) {
    (w as u16 as i16, (w >> 16) as u16 as i16)
}

/// One I2S frame (left, right) to `channels` interleaved 16-bit LE samples
/// in `out`; mono averages the two.  Returns bytes written.
fn pack_frame(l: i16, r: i16, channels: u8, out: &mut [u8]) -> usize {
    if channels == 1 {
        let m = ((i32::from(l) + i32::from(r)) / 2) as i16;
        out[..2].copy_from_slice(&m.to_le_bytes());
        2
    } else {
        out[..2].copy_from_slice(&l.to_le_bytes());
        out[2..4].copy_from_slice(&r.to_le_bytes());
        4
    }
}

// ---------------------------------------------------------------------------
// Last-error diagnostics (single-threaded cooperative kernel — same safety
// argument as `GlobalAudio` below).
// ---------------------------------------------------------------------------
use core::cell::UnsafeCell;

struct LastErr(UnsafeCell<&'static str>);
// Safety: single-threaded cooperative kernel; no concurrent access.
unsafe impl Sync for LastErr {}
static AUDIO_LAST_ERR: LastErr = LastErr(UnsafeCell::new("none"));

fn set_last_err(s: &'static str) {
    // Safety: single-threaded cooperative kernel; no concurrent access.
    unsafe { *AUDIO_LAST_ERR.0.get() = s }
}

/// Last recorded init failure stage (e.g. "i2c-open", "i2c-nack@fmt"),
/// "none" before any init, or "ok" after a successful bring-up.
pub fn audio_last_err() -> &'static str {
    // Safety: single-threaded cooperative kernel; no concurrent access.
    unsafe { *AUDIO_LAST_ERR.0.get() }
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AudioState {
    Uninitialised,
    Ready,
    Playing,
    /// Capture running, no playback (2026-12-02).
    Recording,
    Fault,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SampleBits {
    Bits16,
    Bits24,
}

#[derive(Copy, Clone, Debug)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u8,
    pub bits: SampleBits,
}

impl AudioConfig {
    pub const fn default_stereo() -> Self {
        Self {
            sample_rate: DEFAULT_SAMPLE_RATE,
            channels: 2,
            bits: SampleBits::Bits16,
        }
    }
}

pub struct AudioDevice {
    i2s_base: usize,
    i2c_bus: u8,
    codec_addr: u8,
    state: AudioState,
    config: AudioConfig,
    /// I2S RX running (independent of TX: `say` may play while recording).
    recording: bool,
}

impl AudioDevice {
    pub const fn new(i2s_base: usize, i2c_bus: u8, codec_addr: u8) -> Self {
        Self {
            i2s_base,
            i2c_bus,
            codec_addr,
            state: AudioState::Uninitialised,
            config: AudioConfig::default_stereo(),
            recording: false,
        }
    }

    // -- I2S MMIO helpers --

    unsafe fn read32(&self, off: usize) -> u32 {
        // Safety: i2s_base is the SoC's I2S controller MMIO window (board
        // device tree); off is a TRM register offset within it.
        unsafe { ((self.i2s_base + off) as *const u32).read_volatile() }
    }

    unsafe fn write32(&self, off: usize, val: u32) {
        // Safety: same I2S MMIO window contract as read32.
        unsafe { ((self.i2s_base + off) as *mut u32).write_volatile(val) };
    }

    // -- I2C helpers (delegate to the I2C driver) --

    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    ))]
    fn codec_write(&self, reg: u8, val: u8) -> Result<(), ()> {
        // One locked transaction per register (2026-11-04 hw-bus): no
        // nesting, the lock is released before the next codec access.
        match crate::drivers::i2c_rk3588::with_bus(self.i2c_bus, |i2c| {
            i2c.write_reg(self.codec_addr, reg, &[val])
        }) {
            Ok(Ok(())) => Ok(()),
            _ => Err(()),
        }
    }

    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    ))]
    fn codec_read(&self, reg: u8) -> Result<u8, ()> {
        let mut buf = [0u8; 1];
        match crate::drivers::i2c_rk3588::with_bus(self.i2c_bus, |i2c| {
            i2c.read_reg(self.codec_addr, reg, &mut buf)
        }) {
            Ok(Ok(())) => Ok(buf[0]),
            _ => Err(()),
        }
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    )))]
    // 2026-10-29 (IEC 62304 §5.5.2): cfg-stub method mirrors the feature-enabled I2C codec implementation's signature; the stub has no instance state.
    #[allow(clippy::unused_self)]
    fn codec_write(&self, _reg: u8, _val: u8) -> Result<(), ()> {
        Err(())
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    )))]
    // 2026-10-29 (IEC 62304 §5.5.2): cfg-stub method mirrors the feature-enabled I2C codec implementation's signature; the stub has no instance state.
    #[allow(clippy::unused_self)]
    fn codec_read(&self, _reg: u8) -> Result<u8, ()> {
        Err(())
    }

    // -- Public API --

    /// Route the I2C6 controller to the codec pins and un-gate its clocks.
    ///
    /// DigiCyst's skeleton+BL31 boot chain muxes NO pins and leaves peripheral
    /// clock gates at reset defaults (board-proven pattern: 9917f2a had to mux
    /// i2c0m2 for the A76 rail boost). First silicon test of this driver
    /// confirmed the same failure here: `say probe` → no-ACK with the correct
    /// I2C6 base/addr, because the i2c6m3 pins (GPIO4_B0/B1, DTS
    /// rk3588s-orangepi-5b.dts:5045-5048) were never routed and the I2C6
    /// pclk/clk gates never opened. Mirrors how `cpub_rail_set_uv` calls
    /// `enable_i2c0` + `enable_i2c0m2_pins`. Idempotent; called before the
    /// first I2C transaction in both `probe()` and `init()`.
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    fn bus_bringup(&self) {
        use crate::drivers::{cru_rk3588, i2c_rk3588};
        let Some(codec) = CODEC else {
            return;
        };
        cru_rk3588::enable_i2c(self.i2c_bus); // pclk+clk gates (CON10/CON11)

        // The codec's I2C controller pads from the board table (5B: i2c6m3,
        // GPIO4_B1/B0 → func 9, the two writes `enable_i2c6m3_pins` made).
        let _ = cru_rk3588::apply_pads(codec.dev.bus_pads);

        // Legacy CLKDIV (~50 kHz real; needs the gates open first), under the
        // i2c6 lock.
        let _ = i2c_rk3588::with_bus(self.i2c_bus, i2c_rk3588::I2cBus::init);
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    // 2026-10-29 (IEC 62304 §5.5.2): cfg-stub method mirrors the feature-enabled I2C codec implementation's signature; the stub has no instance state.
    #[allow(clippy::unused_self)]
    fn bus_bringup(&self) {}

    /// Probe the ES8388 codec on I2C.
    ///
    /// The ES8388 has **no chip-ID register**, so we write a benign register
    /// (LDACVOL) and read it back: a matching value proves both the I2C6 base
    /// and the 0x10 address are correct and the codec is `ACKing`.
    pub fn probe(&self) -> bool {
        if !ENABLED {
            return false;
        }
        if CODEC.is_none() {
            set_last_err("no-es8388-on-board");
            return false;
        }
        self.bus_bringup();
        let ok = probe_with(
            |reg, val| self.codec_write(reg, val),
            |reg| self.codec_read(reg),
        );
        // Surface the mux+gate state through `say probe`'s last-err line
        // without touching the CLI: a no-ACK *after* this bring-up means the
        // failure is past the pin/gate stage (address, wiring, codec power).
        if !ok {
            set_last_err("probe-nack-after-mux+gate");
        }
        ok
    }

    /// The MCLK chain of the board's controller (2026-12-16).  Ok = the
    /// last-err text for a successful bring-up, Err = the stage that failed.
    ///   * I2S1 (5B): `enable_i2s1_mclkout`, PMU1CRU, exactly as before.
    ///   * I2S0 (5 Plus / 5 Ultra): `enable_i2s0_mclkout` - PD_AUDIO on,
    ///     resets released, 12.288 MHz from AUPLL or GPLL (BOARD-UNVERIFIED).
    ///     An Err here means no I2S0 register may be touched (the domain or
    ///     its clocks may be off), so `init` stops before any MMIO.
    #[cfg(any(
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    ))]
    fn mclk_bringup(ctl: I2sCtl) -> Result<&'static str, &'static str> {
        use crate::drivers::cru_audio_rk3588 as cru;
        match ctl {
            I2sCtl::I2s1 => {
                cru::enable_i2s1_mclkout();
                // Success marker doubles as the MCLK-plan diag for `say
                // probe` (static string keeps the CLI untouched).
                Ok("ok (mclk=cpll/2*256/15625=12.288MHz, pmu-cru)")
            }
            I2sCtl::I2s0 => match cru::enable_i2s0_mclkout() {
                Ok(plan) => Ok(match plan.parent {
                    cru::MclkParent::Aupll => {
                        "ok (i2s0 master, mclk=aupll frac 12.288MHz, cru+pd-audio)"
                    }
                    cru::MclkParent::Gpll => {
                        "ok (i2s0 master, mclk=gpll frac 12.288MHz, cru+pd-audio)"
                    }
                }),
                Err(stage) => Err(stage),
            },
        }
    }

    /// Without the CRU helper compiled (`ENABLED` is false then, so `init`
    /// never gets here): I2S1 proceeds as it always did without the call;
    /// I2S0 refuses, its power domain was never switched on.
    #[cfg(not(any(
        feature = "board-orangepi-ai-station",
        feature = "board-orangepi-5-ultra",
        feature = "audio-rk3588"
    )))]
    fn mclk_bringup(ctl: I2sCtl) -> Result<&'static str, &'static str> {
        match ctl {
            I2sCtl::I2s1 => Ok("ok (mclk=cpll/2*256/15625=12.288MHz, pmu-cru)"),
            I2sCtl::I2s0 => Err("i2s0-clock-path-not-built"),
        }
    }

    /// Headphone amplifier enable (2026-12-16; board table `hp_amp`, the
    /// `simple-audio-amplifier` the card routes the headphones through - 5
    /// Plus GPIO3_A7, active high; none on the 5B and the 5 Ultra).  Linux
    /// (simple-amplifier.c `drv_event`) raises it at SND_SOC_DAPM_POST_PMU,
    /// after the codec outputs power up, and lowers it when they power down;
    /// here it goes high once, after the codec init, and stays high.
    /// False = the pad was refused (`cru_rk3588::mux_gpio`).
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    ))]
    fn hp_amp_on(amp: Option<crate::boards::Gpio>) -> bool {
        use crate::drivers::gpio_rk3588::{self, Direction, GpioPin};
        let Some(g) = amp else {
            return true;
        };
        if !crate::drivers::cru_rk3588::mux_gpio(g) {
            return false;
        }
        let pin = GpioPin::new(g.bank, g.pin);
        gpio_rk3588::set_direction(pin, Direction::Output);
        gpio_rk3588::write_pin(pin, g.physical(true));
        true
    }

    #[cfg(not(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station"
    )))]
    fn hp_amp_on(amp: Option<crate::boards::Gpio>) -> bool {
        amp.is_none()
    }

    /// Initialise the I2S controller and the ES8388 codec, as the board
    /// table's link says: 5B I2S1 slave + codec master, 5 Plus / 5 Ultra
    /// I2S0 master + codec slave (2026-12-16, BOARD-UNVERIFIED for I2S0).
    pub fn init(&mut self, cfg: AudioConfig) -> Result<(), ()> {
        if !ENABLED {
            set_last_err("disabled");
            return Err(());
        }
        // Everything below comes from the board table, and every value is
        // checked BEFORE the first write: a link this driver cannot clock
        // is refused instead of programming the wrong block.
        let Some(codec) = CODEC else {
            set_last_err("no-es8388-on-board");
            return Err(());
        };
        let link = match codec.i2s {
            Some(link) if link.base == self.i2s_base => link,
            _ => {
                set_last_err("codec-i2s-missing");
                return Err(());
            }
        };
        let Some(ctl) = i2s_ctl(link.base) else {
            set_last_err("codec-i2s-not-i2s0-or-i2s1");
            return Err(());
        };
        let Some(ckr) = ckr_value(link.clock_master, link.trcm) else {
            set_last_err("i2s-trcm-not-tx-only");
            return Err(());
        };
        let (Some(tx_route), Some(rx_route)) = (route4(link.tx_route), route4(link.rx_route))
        else {
            set_last_err("i2s-route-invalid");
            return Err(());
        };
        self.config = cfg;

        // I2C pin-mux + clock gates first — the skeleton boot chain routes
        // nothing (see `bus_bringup`).
        self.bus_bringup();

        // I2S pin mux, then the MCLK chain.  5B round-3 silicon evidence:
        // probe ACKed but the TX FIFO never drained — the codec had no MCLK,
        // so it generated no BCLK for our slave-mode I2S1.
        //
        // 2026-12-16: the pads are the board DT's `&i2s1_8ch` pinctrl-0 from
        // the board table (5B: mclk GPIO4_A0, sclk A1, lrck A2, sdi1 A6, sdo3
        // B4, all func 3).  The former `enable_i2s1m0_pins` muxed sdi1 at
        // GPIO4_B6 instead: the DT line is `<4 RK_PA6 3>` (vendor DTS
        // `<0x04 0x06 0x03 ..>`, pin 6 = A6), and GPIO4_B6 is the 5B's HDMI0
        // tx_on / `frl-enable-gpios` line, so every audio init (and every
        // `listen mic`) took that pad away from GPIO.  BOARD-UNVERIFIED: the
        // 2026-12-13 "0 samples" capture may have had this cause; HDMI after
        // an audio init has not been re-checked either.  5 Plus / 5 Ultra:
        // `&i2s0_8ch` pinctrl-0 (i2s0 lrck/mclk/sclk/sdi0/sdo0, GPIO1_C2..D4).
        #[cfg(any(
            feature = "display-native-rk3588",
            feature = "display-native-rk3588s",
            feature = "board-orangepi-ai-station"
        ))]
        let _ = crate::drivers::cru_rk3588::apply_pads(link.pads);
        let ok_msg = match Self::mclk_bringup(ctl) {
            Ok(msg) => msg,
            Err(stage) => {
                set_last_err(stage);
                // Uninitialised, not Fault: Fault means the controller is
                // powered and clocked and only the codec failed, and
                // `rx_diag` / `live_stop` read Uninitialised as "do not
                // touch the I2S0 registers" (PD_AUDIO or HCLK may be off).
                self.state = AudioState::Uninitialised;
                return Err(());
            }
        };

        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // ── I2S controller setup ────────────────────────────────────
            self.write32(i2s_reg::XFER, 0);
            self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }

            let vdw = match cfg.bits {
                SampleBits::Bits16 => CR_VDW_16BIT,
                SampleBits::Bits24 => CR_VDW_24BIT,
            };
            // TX: data width + 2ch + the DT tx-route (5B: codec on SDO3).
            self.write32(i2s_reg::TXCR, vdw | CR_CSR_2CH | txcr_route(tx_route));
            // RX: same width + 2ch + the DT rx-route (capture, 2026-12-02).
            self.write32(i2s_reg::RXCR, vdw | CR_CSR_2CH | rxcr_route(rx_route));

            // 5B slave mode: BCLK/LRCK are driven by the ES8388 master; RX
            // runs on the TX clocks (trcm tx-only, as Linux programs this
            // board).  CPU master: I2S0 drives them, 64 BCLK per frame.
            self.write32(i2s_reg::CKR, ckr);

            // 5B: nominal only — in slave mode the codec supplies the
            // frame/bit clocks; MCLKOUT itself is fixed 12.288 MHz by the
            // CRU.  CPU master: MCLK / 4 = BCLK 3.072 MHz = 48 kHz x 64.
            self.write32(
                i2s_reg::CLKDIV,
                clkdiv_value(link.clock_master, cfg.sample_rate),
            );
        }

        // ── ES8388 codec setup ──────────────────────────────────────
        for st in ES8388_INIT_SEQ {
            // 24-bit override for the serial-format register only.
            let val = if st.reg == es8388::DACCONTROL1 && cfg.bits == SampleBits::Bits24 {
                0x00 // I2S, 24-bit word length
            } else {
                codec_step_value(link.clock_master, st.reg, st.val)
            };
            if self.codec_write(st.reg, val).is_err() {
                // Stage strings match the DTS-evidence task spec: "i2c-nack@<stage>".
                match st.stage {
                    "mastermode" => set_last_err("i2c-nack@mastermode"),
                    "chippower-down" => set_last_err("i2c-nack@reset"),
                    "fmt" => set_last_err("i2c-nack@fmt"),
                    "dacpower" => set_last_err("i2c-nack@dacpower"),
                    "unmute" => set_last_err("i2c-nack@unmute"),
                    _ => set_last_err("i2c-nack@init"),
                }
                self.state = AudioState::Fault;
                return Err(());
            }
        }

        // After the outputs are powered and unmuted (POST_PMU order).  A
        // refused amp pad still leaves the codec usable (line level at the
        // jack may be audible), so it is reported, not fatal.
        if Self::hp_amp_on(codec.hp_amp) {
            set_last_err(ok_msg);
        } else {
            set_last_err("ok, but the headphone amp pad was refused (no GPIO mux)");
        }
        self.state = AudioState::Ready;
        self.recording = false;
        Ok(())
    }

    /// Start playback. Call `write_samples()` to feed data.
    pub fn play_start(&mut self) -> Result<(), ()> {
        if !matches!(
            self.state,
            AudioState::Ready | AudioState::Playing | AudioState::Recording
        ) {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // Keep a running capture (this used to clear RXS).
            let xfer = self.read32(i2s_reg::XFER);
            self.write32(i2s_reg::XFER, xfer | XFER_TXS);
        }
        self.state = AudioState::Playing;
        Ok(())
    }

    /// Stop playback.
    pub fn play_stop(&mut self) -> Result<(), ()> {
        if self.state != AudioState::Playing {
            return Err(());
        }
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            // While a capture runs, TX must keep running (it clocks RX).
            if !self.recording {
                let xfer = self.read32(i2s_reg::XFER);
                self.write32(i2s_reg::XFER, xfer & !XFER_TXS);
                self.write32(i2s_reg::CLR, CLR_TXC);
            }
        }
        self.state = if self.recording {
            AudioState::Recording
        } else {
            AudioState::Ready
        };
        Ok(())
    }

    /// Write PCM samples to the I2S TX FIFO. Returns frames written.
    pub fn write_samples(&self, samples: &[u8]) -> usize {
        if self.state != AudioState::Playing {
            return 0;
        }
        let bytes_per_sample = match self.config.bits {
            SampleBits::Bits16 => 2,
            SampleBits::Bits24 => 3,
        };
        let frame_bytes = bytes_per_sample * self.config.channels as usize;
        let mut written = 0;
        let mut offset = 0;
        // Safety: I2S register writes/reads via write32/read32 — i2s_base is the SoC's I2S controller MMIO window, offsets per the RK3588 TRM I2S chapter.
        unsafe {
            while offset + frame_bytes <= samples.len() {
                let fifo_lvl = self.read32(i2s_reg::TXFIFOLR) & 0x3F;
                if fifo_lvl >= 32 {
                    break;
                }
                let word = match bytes_per_sample {
                    // 16-bit, HWT = 0 (our TXCR): ONE word is a whole frame,
                    // left in [15:0] and right in [31:16].  Writing only the
                    // low half (as before 2026-12-13) left the right ear
                    // silent.  Mono input goes to both ears.
                    2 => {
                        let l = u16::from_le_bytes([samples[offset], samples[offset + 1]]);
                        let r = if frame_bytes >= 4 {
                            u16::from_le_bytes([samples[offset + 2], samples[offset + 3]])
                        } else {
                            l
                        };
                        u32::from(l) | (u32::from(r) << 16)
                    }
                    3 => {
                        u32::from(samples[offset])
                            | (u32::from(samples[offset + 1]) << 8)
                            | (u32::from(samples[offset + 2]) << 16)
                    }
                    _ => 0,
                };
                self.write32(i2s_reg::TXDR, word);
                offset += frame_bytes;
                written += 1;
            }
        }
        written
    }

    /// Start capture: power the ADC/mic path and start the I2S RX side.
    /// Works alongside playback (the TX start bit is preserved).
    pub fn record_start(&mut self) -> Result<(), ()> {
        if !matches!(
            self.state,
            AudioState::Ready | AudioState::Playing | AudioState::Recording
        ) {
            return Err(());
        }
        let master = match LINK {
            Some(l) => l.clock_master,
            None => return Err(()),
        };
        for st in ES8388_CAPTURE_ON {
            // ADCCONTROL5's ratio is 0 with the SoC as master (see
            // `codec_step_value`); the 5B gets the table value unchanged.
            if self
                .codec_write(st.reg, codec_step_value(master, st.reg, st.val))
                .is_err()
            {
                set_last_err(st.stage);
                return Err(());
            }
        }
        // Safety: I2S MMIO as in `init` (TRM I2S chapter offsets).
        unsafe {
            let xfer = self.read32(i2s_reg::XFER);
            // The FIFOs may only be cleared while nothing runs
            // (rockchip_i2s_tdm.c clears before the start, never during).
            if xfer & (XFER_TXS | XFER_RXS) == 0 {
                self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            }
            // trcm tx-only: RX is clocked by the TX frame logic, so Linux
            // starts BOTH directions for either stream
            // (rockchip_i2s_tdm_trcm xfer start = TXS | RXS).  RXS alone
            // never filled the RX FIFO: board 2026-12-13, `listen mic`
            // captured 0 samples.  An idle TX side sends silence.
            self.write32(i2s_reg::XFER, xfer | XFER_TXS | XFER_RXS);
        }
        self.recording = true;
        if self.state == AudioState::Ready {
            self.state = AudioState::Recording;
        }
        Ok(())
    }

    /// Stop capture and power the ADC back down.
    pub fn record_stop(&mut self) -> Result<(), ()> {
        if !self.recording {
            return Err(());
        }
        // Safety: I2S MMIO as in `init`.
        unsafe {
            let xfer = self.read32(i2s_reg::XFER);
            if self.state == AudioState::Playing {
                // Playback goes on: only the RX side stops.
                self.write32(i2s_reg::XFER, xfer & !XFER_RXS);
            } else {
                // Capture started TX with it (trcm); stop both, then clear.
                self.write32(i2s_reg::XFER, xfer & !(XFER_TXS | XFER_RXS));
                self.write32(i2s_reg::CLR, CLR_TXC | CLR_RXC);
            }
        }
        for st in ES8388_CAPTURE_OFF {
            let _ = self.codec_write(st.reg, st.val);
        }
        self.recording = false;
        if self.state == AudioState::Recording {
            self.state = AudioState::Ready;
        }
        Ok(())
    }

    /// Drain captured frames from the RX FIFO into `buf` as 16-bit LE PCM
    /// with `config.channels` channels (mono = L/R average).  Returns bytes
    /// written (0 when the FIFO is empty).  The I2S link always carries two
    /// slots; 24-bit capture is not offered.
    pub fn read_samples(&self, buf: &mut [u8]) -> usize {
        if !self.recording {
            return 0;
        }
        let out_frame = if self.config.channels == 1 { 2 } else { 4 };
        let mut n = 0;
        // Safety: I2S MMIO as in `init`.
        unsafe {
            while n + out_frame <= buf.len() {
                // 16-bit, HWT = 0 (our RXCR): ONE word is a whole frame,
                // left in [15:0], right in [31:16] (the same packing Linux
                // relies on: 4-byte DMA width for an S16 stereo frame).
                // Reading two words per frame (before 2026-12-13) took two
                // consecutive frames as left/right, so speech came out at
                // twice the speed.  BOARD-UNVERIFIED.
                if self.read32(i2s_reg::RXFIFOLR) & 0x3F == 0 {
                    break;
                }
                let (l, r) = split_stereo_word(self.read32(i2s_reg::RXDR));
                n += pack_frame(l, r, self.config.channels, &mut buf[n..]);
            }
        }
        n
    }

    /// I2S state for the capture board check: (XFER, CKR, RX FIFO level,
    /// TX FIFO level).  Read-only.
    pub fn rx_diag(&self) -> (u32, u32, u32, u32) {
        // Never before a successful init (2026-12-16): I2S0 sits in
        // PD_AUDIO, and a read with the domain or HCLK off can stall the
        // bus.  The only caller (`listen mic`) reads it after a started
        // capture, so the 5B diag is unchanged.
        if self.state == AudioState::Uninitialised || self.i2s_base == 0 {
            return (0, 0, 0, 0);
        }
        // Safety: I2S MMIO reads as in `init`.
        unsafe {
            (
                self.read32(i2s_reg::XFER),
                self.read32(i2s_reg::CKR),
                self.read32(i2s_reg::RXFIFOLR),
                self.read32(i2s_reg::TXFIFOLR),
            )
        }
    }

    /// Set the DAC (playback) volume. 0 = 0 dB (max), 192 = mute.
    pub fn set_volume(&self, level: u8) -> Result<(), ()> {
        self.codec_write(es8388::LDACVOL, level)?;
        self.codec_write(es8388::RDACVOL, level)?;
        Ok(())
    }

    pub fn state(&self) -> AudioState {
        self.state
    }
}

/// Pure readback predicate for `probe()` — extracted so host tests can pin it.
fn probe_readback_ok(written: u8, read: u8) -> bool {
    written == read
}

/// Generic probe over write/read closures. Writes a benign LDACVOL value and
/// verifies the readback. Structured this way so the host tests can drive it
/// with mock closures (no MMIO/I2C).
fn probe_with<W, R>(mut w: W, mut r: R) -> bool
where
    W: FnMut(u8, u8) -> Result<(), ()>,
    R: FnMut(u8) -> Result<u8, ()>,
{
    const REG: u8 = es8388::LDACVOL;
    const VAL: u8 = 0x1E;
    if w(REG, VAL).is_err() {
        return false;
    }
    match r(REG) {
        Ok(v) => probe_readback_ok(VAL, v),
        Err(()) => false,
    }
}

// ─── Global audio device (single instance, cooperatively scheduled) ──────────
// Same single-threaded-cooperative-kernel safety argument as camera.rs/vga.rs.

struct GlobalAudio {
    dev: UnsafeCell<AudioDevice>,
}

// Safety: single-threaded cooperative kernel; no concurrent access.
unsafe impl Sync for GlobalAudio {}

impl GlobalAudio {
    const fn new() -> Self {
        Self {
            // The board table's controller (2026-12-16; 5B = I2S1 =
            // `memory::RK3588_I2S1_BASE`, the base used before).
            dev: UnsafeCell::new(AudioDevice::new(i2s_base(), codec_bus(), codec_addr())),
        }
    }
    // Safety: single-threaded cooperative kernel; no concurrent access.
    // Declared `unsafe fn` so the invariant is part of the call contract
    // (and so clippy's mut_from_ref sees an explicit opt-in, not a lint
    // to suppress — nothing is allow-ed here).
    unsafe fn dev_mut(&self) -> &'static mut AudioDevice {
        // Safety: fn-level contract above (single-threaded cooperative kernel; exclusive by construction).
        unsafe { &mut *self.dev.get() }
    }
    fn dev_ref(&self) -> &AudioDevice {
        // Safety: fn-level contract above (single-threaded cooperative kernel).
        unsafe { &*self.dev.get() }
    }
}

static AUDIO: GlobalAudio = GlobalAudio::new();

/// Probe the codec on I2C and return true if the ES8388 is present.
pub fn audio_probe() -> bool {
    AUDIO.dev_ref().probe()
}

/// Initialise the audio device. Returns true on success.
pub fn audio_init(sample_rate: u32, channels: u8, bits: u8) -> bool {
    if !ENABLED {
        return false;
    }
    if sample_rate == 0 || sample_rate > MAX_SAMPLE_RATE {
        return false;
    }
    if channels == 0 || channels > MAX_CHANNELS {
        return false;
    }
    let sb = match bits {
        16 => SampleBits::Bits16,
        24 => SampleBits::Bits24,
        _ => return false,
    };
    let cfg = AudioConfig {
        sample_rate,
        channels,
        bits: sb,
    };
    // Safety: single-threaded cooperative kernel; the UnsafeCell access is
    // exclusive by construction (see GlobalAudio::dev_mut).
    unsafe { AUDIO.dev_mut() }.init(cfg).is_ok()
}

pub fn audio_play_start() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.play_start().is_ok()
}
pub fn audio_play_stop() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.play_stop().is_ok()
}
pub fn audio_write_samples(buf: &[u8]) -> usize {
    AUDIO.dev_ref().write_samples(buf)
}
pub fn audio_set_volume(level: u8) -> bool {
    AUDIO.dev_ref().set_volume(level).is_ok()
}
/// Capture (2026-12-02, board-unverified): onboard mic, 48 kHz codec clock.
pub fn audio_record_start() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.record_start().is_ok()
}
pub fn audio_record_stop() -> bool {
    // Safety: GlobalAudio accessor contract (single-threaded cooperative kernel — see dev_mut).
    unsafe { AUDIO.dev_mut() }.record_stop().is_ok()
}
pub fn audio_recording() -> bool {
    AUDIO.dev_ref().recording
}
/// Bytes of 16-bit LE PCM written to `buf` (not frames: the caller's frame
/// size depends on the channel count it asked `audio_init` for).
pub fn audio_read_samples(buf: &mut [u8]) -> usize {
    AUDIO.dev_ref().read_samples(buf)
}
/// See [`AudioDevice::rx_diag`].
pub fn audio_rx_diag() -> (u32, u32, u32, u32) {
    AUDIO.dev_ref().rx_diag()
}

// ---------------------------------------------------------------------------
// Host tests — pure logic only (const table invariants + probe readback).
// MMIO/I2C paths are silicon-verified and not exercised here.
// ---------------------------------------------------------------------------
// Live (interrupt-fed) playback lives in a child file: the host test crates
// mount this driver without the GIC or `kernel::pcm_ring`.
#[cfg(not(test))]
#[path = "audio_es8388_live.rs"]
mod live;
#[cfg(not(test))]
pub use live::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_seq_regs_in_range_and_terminated_by_unmute() {
        assert!(!ES8388_INIT_SEQ.is_empty());
        // First step must put the codec in master mode.
        assert_eq!(ES8388_INIT_SEQ[0].reg, es8388::MASTERMODE);
        assert_eq!(ES8388_INIT_SEQ[0].val & 0x80, 0x80, "MSC master bit set");
        // Last step must unmute the DAC (DACCONTROL3) — pop-free bring-up.
        let last = ES8388_INIT_SEQ[ES8388_INIT_SEQ.len() - 1];
        assert_eq!(last.reg, es8388::DACCONTROL3);
        assert_eq!(last.stage, "unmute");
        // Every register address is a valid ES8388 register (<= 0x53).
        for st in ES8388_INIT_SEQ {
            assert!(st.reg <= 0x53, "reg {:#x} out of range", st.reg);
            assert!(!st.stage.is_empty());
        }
    }

    #[test]
    fn init_seq_powers_dac_and_outputs() {
        // DACPOWER must enable DACL/DACR + LOUT1/ROUT1 (0x3C).
        let dp = ES8388_INIT_SEQ
            .iter()
            .find(|s| s.reg == es8388::DACPOWER)
            .expect("DACPOWER present");
        assert_eq!(dp.val, 0x3C);
        // ADC must be fully powered down for the playback path.
        let ap = ES8388_INIT_SEQ
            .iter()
            .find(|s| s.reg == es8388::ADCPOWER)
            .expect("ADCPOWER present");
        assert_eq!(ap.val, 0xFF);
    }

    #[test]
    fn init_seq_chippower_down_then_up() {
        let idxs: std::vec::Vec<(usize, u8)> = ES8388_INIT_SEQ
            .iter()
            .enumerate()
            .filter(|(_, s)| s.reg == es8388::CHIPPOWER)
            .map(|(i, s)| (i, s.val))
            .collect();
        assert_eq!(idxs.len(), 2, "power down then power up");
        assert_eq!(idxs[0].1, 0xF3, "first CHIPPOWER powers down");
        assert_eq!(idxs[1].1, 0x00, "second CHIPPOWER powers up");
        assert!(idxs[0].0 < idxs[1].0, "down precedes up");
    }

    #[test]
    fn txcr_route_matches_sdo3_wiring() {
        // route <3 2 1 0> per rockchip_i2s_tdm.c PATH(x,v)=v<<(23+2x).
        let expected = (3u32 << 23) | (2u32 << 25) | (1u32 << 27) | (0u32 << 29);
        // The 5B table's route gives the word the former TXCR_TX_ROUTE
        // constant held (2026-12-16).
        assert_eq!(txcr_route(route4(link_5b().tx_route).unwrap()), expected);
        assert_eq!(txcr_route([3, 2, 1, 0]), expected);
        // A single non-zero SDO0 route occupies only the low PATH field.
        assert_eq!(txcr_route([1, 0, 0, 0]), 1u32 << 23);
    }

    #[test]
    fn probe_readback_logic() {
        assert!(probe_readback_ok(0x1E, 0x1E));
        assert!(!probe_readback_ok(0x1E, 0x00));
        // Mock a healthy codec: write stores, read returns the last write.
        let cell = core::cell::Cell::new(0u8);
        let ok = probe_with(
            |_reg, val| {
                cell.set(val);
                Ok(())
            },
            |_reg| Ok(cell.get()),
        );
        assert!(ok);
        // Mock a NACKing codec: writes fail.
        let nack = probe_with(|_r, _v| Err(()), |_r| Ok(0));
        assert!(!nack);
        // Mock a codec that ACKs writes but returns garbage on read.
        let garbage = probe_with(|_r, _v| Ok(()), |_r| Ok(0xA5));
        assert!(!garbage);
    }

    // ── Capture (2026-12-02, board-unverified) ────────────────────────────

    #[test]
    fn rxcr_route_matches_dts_rx_route() {
        // rockchip,i2s-rx-route = <1 3 2 0>; PATH(x,v) = v << (17 + 2x).
        let expected = (1u32 << 17) | (3u32 << 19) | (2u32 << 21);
        // = the former RXCR_RX_ROUTE constant, now from the 5B table.
        assert_eq!(rxcr_route(route4(link_5b().rx_route).unwrap()), expected);
    }

    #[test]
    fn capture_seq_powers_adc_and_selects_onboard_mic() {
        let get = |reg| {
            ES8388_CAPTURE_ON
                .iter()
                .find(|s| s.reg == reg)
                .map(|s| s.val)
        };
        assert_eq!(get(es8388::ADCPOWER), Some(0x00), "ADC + mic bias on");
        assert_eq!(
            get(es8388::ADCCONTROL2),
            Some(0x50),
            "LINPUT2/RINPUT2 = onboard mic"
        );
        assert_eq!(get(es8388::ADCCONTROL4), Some(0x0C), "I2S, 16-bit");
        assert_eq!(
            get(es8388::ADCCONTROL5),
            Some(0x02),
            "256fs, same as the DAC"
        );
        // Off powers the ADC back down.
        assert_eq!(
            ES8388_CAPTURE_OFF.last().map(|s| (s.reg, s.val)),
            Some((es8388::ADCPOWER, 0xFF))
        );
        // Playback init shares one LRCK between ADC and DAC (trcm tx-only).
        assert!(ES8388_INIT_SEQ
            .iter()
            .any(|s| s.reg == es8388::DACCONTROL21 && s.val & 0x80 != 0));
    }

    // ── Board-table links (2026-12-16) ────────────────────────────────────

    fn link_5b() -> crate::boards::I2sLink {
        crate::boards::orangepi_5b::BOARD
            .codec
            .unwrap()
            .i2s
            .unwrap()
    }

    fn links_i2s0() -> [(&'static str, crate::boards::I2sLink); 2] {
        [
            (
                "5 Plus",
                crate::boards::orangepi_5_plus::BOARD
                    .codec
                    .unwrap()
                    .i2s
                    .unwrap(),
            ),
            (
                "5 Ultra",
                crate::boards::orangepi_5_ultra::BOARD
                    .codec
                    .unwrap()
                    .i2s
                    .unwrap(),
            ),
        ]
    }

    /// The 5B path is byte-identical: every word `init` derives from the 5B
    /// table equals what this driver hard-coded before 2026-12-16.
    #[test]
    fn five_b_link_reproduces_the_former_constants() {
        let l = link_5b();
        assert_eq!(l.base, memory::RK3588_I2S1_BASE);
        assert_eq!(i2s_ctl(l.base), Some(I2sCtl::I2s1));
        assert_eq!(l.gic_irq(), Some(32 + 181), "former I2S1_IRQ_ID");
        // Former CKR write: CKR_MSS_SLAVE | CKR_CKP_NORMAL | CKR_TRCM_TXONLY.
        assert_eq!(
            ckr_value(l.clock_master, l.trcm),
            Some((1 << 27) | (1 << 28))
        );
        // Former CLKDIV write: max(1, 12_288_000 / (rate * 256)).
        for rate in [8_000u32, 16_000, 22_050, 44_100, 48_000, 96_000] {
            let old = (12_288_000 / (rate * 256)).max(1);
            assert_eq!(clkdiv_value(l.clock_master, rate), old, "rate {rate}");
        }
        // Former TXCR / RXCR words (16-bit, 2ch).
        let tx = route4(l.tx_route).unwrap();
        let rx = route4(l.rx_route).unwrap();
        assert_eq!(
            CR_VDW_16BIT | CR_CSR_2CH | txcr_route(tx),
            0x0F | (3 << 23) | (2 << 25) | (1 << 27)
        );
        assert_eq!(
            CR_VDW_16BIT | CR_CSR_2CH | rxcr_route(rx),
            0x0F | (1 << 17) | (3 << 19) | (2 << 21)
        );
        // Every codec write unchanged (codec master).
        for st in ES8388_INIT_SEQ.iter().chain(ES8388_CAPTURE_ON) {
            assert_eq!(codec_step_value(l.clock_master, st.reg, st.val), st.val);
        }
    }

    /// 5 Plus / 5 Ultra: I2S0 as master at 48 kHz x 64, lanes one-to-one,
    /// the codec a consumer - the values mainline rockchip_i2s_tdm.c and
    /// es8328.c program for these DTs.
    #[test]
    fn i2s0_cpu_master_links() {
        for (name, l) in links_i2s0() {
            assert_eq!(l.base, memory::RK3588_I2S0_BASE, "{name}");
            assert_eq!(i2s_ctl(l.base), Some(I2sCtl::I2s0), "{name}");
            assert_eq!(l.gic_irq(), Some(32 + 180), "{name}: GIC_SPI 180");
            assert_eq!(l.clock_master, crate::boards::ClockMaster::Cpu, "{name}");
            // TRCM_TXONLY | MSS_MASTER | CKP normal | RSD(64) | TSD(64).
            assert_eq!(
                ckr_value(l.clock_master, l.trcm),
                Some(0x1000_3F3F),
                "{name}"
            );
            // TXM(4) | RXM(4) whatever the caller asked for: 48 kHz frame.
            for rate in [16_000u32, 44_100, 48_000] {
                assert_eq!(clkdiv_value(l.clock_master, rate), 0x0303, "{name}");
            }
            // No route property: identity.
            let tx = route4(l.tx_route).unwrap();
            let rx = route4(l.rx_route).unwrap();
            assert_eq!(tx, [0, 1, 2, 3], "{name}");
            assert_eq!(rx, [0, 1, 2, 3], "{name}");
            assert_eq!(txcr_route(tx), (1 << 25) | (2 << 27) | (3 << 29));
            assert_eq!(rxcr_route(rx), (1 << 19) | (2 << 21) | (3 << 23));
            // Codec consumer: MSC + MCLKDIV2 cleared, both ratios 0.
            let m = l.clock_master;
            assert_eq!(codec_step_value(m, es8388::MASTERMODE, 0x80), 0x00);
            assert_eq!(codec_step_value(m, es8388::DACCONTROL2, 0x02), 0x00);
            assert_eq!(codec_step_value(m, es8388::ADCCONTROL5, 0x02), 0x00);
            for st in ES8388_INIT_SEQ.iter().chain(ES8388_CAPTURE_ON) {
                if ![es8388::MASTERMODE, es8388::DACCONTROL2, es8388::ADCCONTROL5].contains(&st.reg)
                {
                    assert_eq!(codec_step_value(m, st.reg, st.val), st.val);
                }
            }
        }
        // The master-mode divider is the one mainline computes:
        // DIV_ROUND_CLOSEST(12.288 MHz, 64 * 48 kHz) = 4.
        assert_eq!(MASTER_MCLK_HZ, MASTER_FRAME_WIDTH * MASTER_RATE_HZ * 4);
    }

    #[test]
    fn route_and_trcm_refusals() {
        assert_eq!(route4(&[]), Some([0, 1, 2, 3]));
        assert_eq!(route4(&[3, 2, 1, 0]), Some([3, 2, 1, 0]));
        assert_eq!(route4(&[3]), None, "Linux wants exactly CH_GRP_MAX = 4");
        assert_eq!(route4(&[0, 1, 2, 2]), None, "duplicate lane");
        assert_eq!(route4(&[0, 1, 2, 4]), None, "lane past 3");
        use crate::boards::{ClockMaster as M, Trcm as T};
        for m in [M::Cpu, M::Codec] {
            assert_eq!(ckr_value(m, T::Independent), None);
            assert_eq!(ckr_value(m, T::RxOnly), None);
        }
        assert_eq!(i2s_ctl(0xFE49_0000), None, "I2S2 is not clocked here");
        assert_eq!(i2s_ctl(0), None);
    }

    #[test]
    fn stereo_words_pack_to_requested_channels() {
        let mut out = [0u8; 8];
        // mono: (L + R) / 2, little endian
        assert_eq!(pack_frame(1000, 3000, 1, &mut out), 2);
        assert_eq!(&out[..2], &2000i16.to_le_bytes());
        assert_eq!(pack_frame(-32768, -32768, 1, &mut out), 2);
        assert_eq!(&out[..2], &(-32768i16).to_le_bytes());
        // stereo keeps both
        assert_eq!(pack_frame(1, -1, 2, &mut out), 4);
        assert_eq!(&out[..4], &[1, 0, 0xFF, 0xFF]);
    }
}

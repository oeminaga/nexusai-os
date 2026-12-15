//! FUSB302 Type-C port controller: register map and pure decode (2026-11-16,
//! USB MTP board transport plan 3 Task 2; feature `usb-mtp`).  Host-tested in
//! `tests/fusb302_tests.rs`; the I2C transport is `typec_fusb302.rs`.
//!
//! Source: onsemi FUSB302 datasheet (Rev. 5, Table 16 register map and the
//! SWITCHES0 / MEASURE / CONTROL2 / STATUS0 / STATUS1A bit definitions),
//! cross-checked against Linux `drivers/usb/typec/tcpm/fusb302_reg.h`.  The
//! attach / detach rules follow Linux `fusb302.c`
//! (`fusb302_handle_togdone_snk` / `fusb302_handle_togdone_src`): toggling
//! stops on TOGDONE, the driver re-applies the found pull on the found CC,
//! confirms it with one measurement, then disables toggling.  Linux detaches
//! a sink on the VBUS comparator and a source on the COMP comparator going
//! open; here both are polled (200 ms) and need two consecutive misses
//! (`DETACH_MISSES`), because one 200 ms read is not a debounce.
//!
//! What a decode here decides: `SourceFound` (we see Rd) is the ONLY reading
//! that can end with 5 V on the port (`usb_role`), so a sink-side or open
//! code must never decode as `SourceFound`.

use crate::kernel::usb_role::Cc;

// ── Register addresses (datasheet Table 16) ─────────────────────────────────
pub const DEVICE_ID: u8 = 0x01;
pub const SWITCHES0: u8 = 0x02;
pub const MEASURE: u8 = 0x04;
pub const CONTROL2: u8 = 0x08;
pub const MASK: u8 = 0x0A;
pub const POWER: u8 = 0x0B;
pub const RESET: u8 = 0x0C;
pub const MASKA: u8 = 0x0E;
pub const MASKB: u8 = 0x0F;
pub const STATUS1A: u8 = 0x3D;
/// Read-to-clear; read once when toggling restarts (Linux `set_toggling`).
pub const INTERRUPTA: u8 = 0x3E;
pub const STATUS0: u8 = 0x40;

// ── Values ──────────────────────────────────────────────────────────────────
/// CONTROL2: TOGGLE (bit 0) | MODE = 01 DRP (bits [2:1]).
pub const TOGGLE_DRP: u8 = 0x03;
/// CONTROL2 with toggling stopped and MODE = none (Linux `TOGGLING_MODE_OFF`).
pub const TOGGLE_OFF: u8 = 0x00;
/// POWER: bandgap + receiver + measure + internal oscillator (PWR[3:0]);
/// the oscillator is required for autonomous toggling.
pub const POWER_ALL: u8 = 0x0F;
/// RESET: `SW_RES` (bit 0) — every register back to its default.
pub const SW_RESET: u8 = 0x01;
/// MASK / MASKA / MASKB: every interrupt masked (v1 polls; `INT_N` on
/// `GPIO0_D3` is not wired up).
pub const MASK_ALL: u8 = 0xFF;
/// MEASURE MDAC code for the Rd-present threshold at default USB current:
/// 38 x 42 mV = 1.596 V (Linux `rd_mda_value[SRC_CURRENT_DEFAULT]`).  CC
/// above it while sourcing Rp = nothing (or Ra only) on the line.
pub const MDAC_RD_DEFAULT: u8 = 38;

// SWITCHES0 bits.
pub const SW0_PDWN1: u8 = 1 << 0;
pub const SW0_PDWN2: u8 = 1 << 1;
pub const SW0_MEAS_CC1: u8 = 1 << 2;
pub const SW0_MEAS_CC2: u8 = 1 << 3;
pub const SW0_PU_EN1: u8 = 1 << 6;
pub const SW0_PU_EN2: u8 = 1 << 7;

// STATUS0 bits.
pub const ST0_VBUSOK: u8 = 1 << 7;
pub const ST0_COMP: u8 = 1 << 5;
pub const ST0_BC_LVL_MASK: u8 = 0x03;

/// Consecutive 200 ms misses before a detach.
pub const DETACH_MISSES: u8 = 2;

/// `DEVICE_ID[7:4]` is the version: 0x8 = A, 0x9 = B, 0xA = C, 0xB = (later
/// FUSB302B silicon).  0x00 / 0xFF are a floating or absent bus.
pub fn id_ok(dev_id: u8) -> bool {
    (0x8..=0xB).contains(&(dev_id >> 4))
}

/// One DEVICE_ID read attempt (2026-11-16 review fix 2).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IdRead {
    /// Nobody acknowledged 0x22 (`I2cError::NakAddr`).
    Nak,
    /// Timeout / data NAK / any other transfer failure: inconclusive.
    Bus,
    /// I2C6 lock held by another driver.
    Busy,
    /// A byte was read.
    Id(u8),
}

/// What one DEVICE_ID sample means for the role machine.  `Absent` (whose
/// second consecutive sample means Fallback, VBUS always on) comes ONLY
/// from THIS sample's address NAK or non-FUSB302 ID, and only while no
/// valid ID was ever seen — nothing is latched, so the machine's "two
/// Absent samples" are two real samples.  After a valid ID every failure is
/// a `ReadError` (→ Degraded, never Fallback).  A valid ID is `Open`: the
/// caller continues with the init sequence.
pub fn classify_probe(id_seen_before: bool, r: IdRead) -> Cc {
    match r {
        IdRead::Id(id) if id_ok(id) => Cc::Open,
        IdRead::Nak | IdRead::Id(_) if !id_seen_before => Cc::Absent,
        IdRead::Busy => Cc::Busy,
        _ => Cc::ReadError,
    }
}

/// STATUS1A.TOGSS (bits [5:3]): where autonomous DRP toggling stopped.
/// `SRC_ON_CCx` = the chip was presenting Rp and saw Rd: a sink (peripheral)
/// is attached and we would be its source.  `SNK_ON_CCx` = the chip was
/// presenting Rd and saw Rp: a source (PC / charger) is attached.
pub fn togss(status1a: u8) -> Cc {
    match (status1a >> 3) & 0x7 {
        0b001 | 0b010 => Cc::SourceFound,
        0b101 | 0b110 => Cc::SinkFound,
        0b111 => Cc::Audio,
        _ => Cc::Open,
    }
}

/// The TOGSS code names CC2 (orientation).
pub fn togss_cc2(status1a: u8) -> bool {
    matches!((status1a >> 3) & 0x7, 0b010 | 0b110)
}

/// STATUS0.VBUSOK: VBUS above vSafe5V-ish (~4.0 V) — whoever drives it.
pub fn vbusok(status0: u8) -> bool {
    status0 & ST0_VBUSOK != 0
}

/// SWITCHES0 for an attached state.  Sink: Rd on BOTH CCs (Type-C requires
/// Rd on each), measure the found one.  Source: Rp on the found CC only
/// (VCONN is never offered), measure it.  Anything else: all switches open,
/// which is also what toggling requires (Linux `set_toggling` clears the
/// pulls before setting TOGGLE).
pub fn switches_for(cc: Cc, cc2: bool) -> u8 {
    let meas = if cc2 { SW0_MEAS_CC2 } else { SW0_MEAS_CC1 };
    match cc {
        Cc::SinkFound => SW0_PDWN1 | SW0_PDWN2 | meas,
        Cc::SourceFound => (if cc2 { SW0_PU_EN2 } else { SW0_PU_EN1 }) | meas,
        _ => 0,
    }
}

/// `togdone_src` confirm: with Rp applied and MDAC at `MDAC_RD_DEFAULT`,
/// COMP low means the CC is pulled under 1.6 V — Rd is really there.
pub fn confirm_source(status0: u8) -> bool {
    status0 & ST0_COMP == 0
}

/// `togdone_snk` confirm: `BC_LVL` non-zero means Rp is really there (CC above
/// 200 mV with our Rd applied).
pub fn confirm_sink(status0: u8) -> bool {
    status0 & ST0_BC_LVL_MASK != 0
}

// ── Try.SNK (2026-11-16 review fix, ruling R7) ──────────────────────────────
// USB Type-C spec §4.5.2.2.10 (Try.SNK) / §4.11.2 timing.  Most laptop USB-C
// ports are DRP, and DRP-to-DRP toggling resolves at random: without Try.SNK
// about half of all laptop plugs land as SRC_ON_CCx, and we would power the
// laptop instead of offering it the share.  While sharing is enabled the
// driver answers a SRC_ON_CCx toggle-done by presenting Rd on both CCs for
// tDRPTry; a DRP partner then becomes the source (Rp, usually VBUS) and we
// attach as sink.  A pure sink (stick, keyboard) shows no Rp and the normal
// source attach resumes.

/// tDRPTry (75-150 ms).
pub const T_DRP_TRY_MS: u64 = 100;
/// tTryCCDebounce (10-20 ms).
pub const T_TRY_CC_DEBOUNCE_MS: u64 = 15;

/// SWITCHES0 during Try.SNK: Rd on both CCs, measure the toggled CC.
pub fn switches_try_snk(cc2: bool) -> u8 {
    switches_for(Cc::SinkFound, cc2)
}

/// Rp seen during Try.SNK: `BC_LVL` above vRa on the measured CC.
///
/// Final-review minor 1 (2026-11-16): VBUSOK alone no longer counts.  Our
/// own VBUS decays slowly after `VbusOff` (tVBUSOFF up to 650 ms), so a
/// stick or keyboard replugged quickly while sharing is enabled would read
/// VBUSOK with no Rp, attach as a sink, go `Device` and queue a sign-in
/// window for a keyboard.  A PC (or any source) always presents Rp, which
/// with our Rd on both CCs is `BC_LVL != 0` — so requiring `BC_LVL` keeps
/// Try.SNK working against every real source and needs no timer.
pub fn try_snk_rp(status0: u8) -> bool {
    confirm_sink(status0)
}

/// Try.SNK result: Rp seen on both samples (after tDRPTry and again after
/// tTryCCDebounce) = sink; otherwise resume the source attach (`Rd` is still
/// confirmed by the caller before `SourceFound` is reported).
pub fn try_snk_outcome(rp_debounced: bool) -> Cc {
    if rp_debounced {
        Cc::SinkFound
    } else {
        Cc::SourceFound
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Attached {
    /// We are the sink (a PC / charger presents Rp).
    Sink,
    /// We are the source (a peripheral presents Rd).
    Source,
}

/// Detach filter over one STATUS0 read per poll.
///
/// * Source: COMP high (no Rd under our Rp) on `DETACH_MISSES` consecutive
///   reads.  VBUSOK is ignored: it is our own VBUS.
/// * Sink: once VBUSOK has been seen, VBUSOK low on `DETACH_MISSES`
///   consecutive reads (Linux: the sink detaches on the VBUS comparator).
///   Before the first VBUSOK (the PC raises VBUS up to tVBUSON after
///   attach), `BC_LVL` = 0 (Rp gone) on `DETACH_MISSES` consecutive reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DetachFilter {
    kind: Attached,
    misses: u8,
    vbus_seen: bool,
}

impl DetachFilter {
    pub const fn new(kind: Attached) -> Self {
        Self {
            kind,
            misses: 0,
            vbus_seen: false,
        }
    }

    pub fn kind(self) -> Attached {
        self.kind
    }

    /// Feed one STATUS0 read; true = the partner is gone.
    pub fn detached(&mut self, status0: u8) -> bool {
        let miss = match self.kind {
            Attached::Source => !confirm_source(status0),
            Attached::Sink => {
                if vbusok(status0) {
                    self.vbus_seen = true;
                }
                if self.vbus_seen {
                    !vbusok(status0)
                } else {
                    !confirm_sink(status0)
                }
            }
        };
        if miss {
            self.misses = self.misses.saturating_add(1);
        } else {
            self.misses = 0;
        }
        self.misses >= DETACH_MISSES
    }
}

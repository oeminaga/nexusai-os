//! Types of the signal table.  The data (`generated.rs`) is compiled from the
//! medical catalog by `tools/gen_safety_signal_table.py`; nothing here or
//! there is written by hand.
//!
//! A signal's index is its position in `crates/nxsafe-link/safety_signals.json`
//! and is what travels on the wire (`signal_idx`).  Values are x10 fixed
//! point, as in `medical_catalog`.

use crate::generated::SIGNALS;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Numeric,
    Wave,
    Group,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    Low = 1,
    Medium = 2,
    High = 3,
}

/// The range an operator may move a limit within, and whether the limit may
/// be switched off.  The MCU enforces this whatever a host proposes.  When
/// the catalog gives no hard bounds, min == max == the default: fixed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HardBounds {
    pub lo_min_x10: i32,
    pub lo_max_x10: i32,
    pub hi_min_x10: i32,
    pub hi_max_x10: i32,
    pub can_disable: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LimitDef {
    /// Index into `SignalDef::parts`, or `0xFF` for a plain numeric.
    pub part: u8,
    pub prio: Priority,
    pub lo_x10: Option<i32>,
    pub hi_x10: Option<i32>,
    pub hard: HardBounds,
}

/// An alternative display unit: `display = round(value * num / den) + add`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AltDef {
    pub label: &'static str,
    pub num: i64,
    pub den: i64,
    pub add_x10: i32,
    pub digits: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuantityDef {
    pub name: &'static str,
    pub base: &'static str,
    pub alts: &'static [AltDef],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignalDef {
    pub id: &'static str,
    pub kind: Kind,
    pub label: &'static str,
    pub unit: &'static str,
    pub digits: u8,
    pub rate_hz: u16,
    /// Index into `generated::QUANTITIES`, or `0xFF` when the unit is fixed.
    pub quantity: u8,
    pub stale_ms: u32,
    pub parts: &'static [&'static str],
    pub limits: &'static [LimitDef],
}

/// Priority and display text of one technical alarm code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TechDef {
    pub code: u16,
    pub prio: Priority,
    pub text: &'static str,
}

/// Values the alarm core needs that the medical catalog does not carry.
///
/// They come from the `clinical` block of `safety_signals.json`.  Until
/// `signoff` is true they are DESIGN VALUES: engineering proposals, unverified
/// against IEC 60601-1-8 / 60601-2-27 and not signed by the catalog's signer.
/// A release firmware build must refuse to compile while it is false.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Clinical {
    pub signoff: bool,
    /// No beat for this long, leads on: asystole.
    pub asystole_ms: u32,
    /// No breath for this long while respiration is measured: apnea.
    pub apnea_ms: u32,
    /// How long a limit must be violated before its alarm exists.
    pub limit_delay_ms: u32,
    pub pause_duration_s: u16,
    /// How long a staged settings change waits for the hardware CONFIRM key.
    pub confirm_timeout_s: u16,
    /// Display failure for this long: ask for a host reset.
    pub ap_reset_after_ms: u32,
    /// No display-failure alarm for this long after start-up or a host reset.
    pub host_boot_grace_ms: u32,
    pub max_ap_resets: u8,
    /// The host must show at least this many alarms when that many exist.
    pub min_alarm_slots: u8,
    /// A high-priority alarm stays latched until acknowledged.
    pub latch_high: bool,
    /// Signal whose lead-off state gates asystole.
    pub beat_source: u16,
    /// Signal whose sensor-off state gates apnea.
    pub breath_source: u16,
    /// Signals whose numerics the host must have on screen.
    pub required_numerics: &'static [u16],
    pub asystole_prio: Priority,
    pub asystole_text: &'static str,
    pub apnea_prio: Priority,
    pub apnea_text: &'static str,
    pub tech: &'static [TechDef],
}

/// Everything the alarm core reads: passed to it as a parameter, so tests
/// can use a fixture table while the firmware and the emulator pass
/// `generated::TABLE`, whose `digest` the link handshake compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Table {
    pub signals: &'static [SignalDef],
    pub quantities: &'static [QuantityDef],
    pub clinical: Clinical,
    pub digest: [u8; 32],
}

impl Table {
    pub fn signal(&self, idx: u16) -> Option<&SignalDef> {
        self.signals.get(usize::from(idx))
    }

    pub fn index_of(&self, id: &str) -> Option<u16> {
        let at = self.signals.iter().position(|s| s.id == id)?;
        u16::try_from(at).ok()
    }

    pub fn tech(&self, code: u16) -> Option<&TechDef> {
        self.clinical.tech.iter().find(|t| t.code == code)
    }
}

pub fn signal(idx: u16) -> Option<&'static SignalDef> {
    SIGNALS.get(usize::from(idx))
}

pub fn index_of(id: &str) -> Option<u16> {
    let at = SIGNALS.iter().position(|s| s.id == id)?;
    u16::try_from(at).ok()
}

//! Alarm core of the ICU monitor's safety MCU (2026-11-17).
//!
//! Spec: `docs/superpowers/specs/2026-11-17-safety-mcu-alarm-core-design.md`;
//! reference: `docs/architecture/safety-mcu-alarm-core.md`.
//!
//! This crate is the part of the MCU firmware that DECIDES: which alarms
//! exist, what must sound and light, what the host is told, whether the host
//! can still be trusted, and which settings are in force.  It is IEC 62304
//! Class C.  It does nothing itself: drivers (or the host emulator) feed it
//! measurements, beat and breath events, technical conditions, key presses,
//! link frames and the time, and act on what it returns.  That split is what
//! lets the same code run in the firmware and in `tools/safety_mcu_emu`, so
//! no second implementation of alarm logic exists anywhere (the repo rule
//! "never write a replica").
//!
//! Rules of this crate:
//! - `no_std`, no `alloc`, no `unsafe`; `nxsafe-link` is the only dependency.
//! - It never reads a clock.  Every entry point takes `now_ms` and all time
//!   arithmetic saturates, so a clock that jumps cannot raise or hide an alarm
//!   by underflow.
//! - No input may panic (clippy denies below; `make test-safety-link`).
//! - No clinical value is written here.  Times, priorities and texts come
//!   from the `Table` the caller passes in (`table.clinical`), which is
//!   compiled from signed-off data.
//! - Nothing a host frame carries can change an alarm, the audio pause or a
//!   setting.  A host can stage a settings proposal; only the hardware
//!   CONFIRM key applies it (a compromised host is in scope).

#![no_std]
#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

pub mod alarms;
pub mod conditions;
pub mod engine;
pub mod hostwatch;
pub mod settings;
pub mod signals;
pub mod storage;

/// Fixed capacities (no allocation anywhere).
pub const MAX_SIGNALS: usize = 32;
pub const MAX_PARTS: usize = 3;
pub const MAX_LIMITS: usize = 32;
pub const MAX_QUANTITIES: usize = 8;
pub const MAX_TECH_SLOTS: usize = 32;

//! Safety link protocol (2026-11-17): the wire format and link state machine
//! shared by the NexusAI host (RK3588) and the safety MCU of the ICU monitor.
//!
//! Spec: `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md`
//! (section 5.3 protocol, 5.4 failure behaviour); reference:
//! `docs/architecture/safety-link-protocol.md`.
//!
//! Why a separate crate: the MCU owns sensor acquisition and the standard
//! alarms (IEC 62304 Class C) and the host is a supervised display, AI and
//! network processor (target Class B).  IEC 62304 section 5.3.5 asks for the
//! segregation between such items to be identified and shown effective; the
//! two processors meet only on this link, so the link code is ONE codebase,
//! developed under the Class C process and compiled into both ends.
//!
//! Rules of this crate (spec section 7):
//! - `no_std`, no `alloc`, no dependencies, no `unsafe`.
//! - Sans-IO: no hardware, clock or RNG.  Callers pass bytes, `now_ms` and a
//!   `Platform`.
//! - No input may panic: slices are only reached through checked accessors
//!   (the clippy denies below are the gate; `make test-safety-link` runs it).
//! - The link is a black channel in the IEC 61784-3 sense: corruption,
//!   repetition, wrong sequence, loss, delay, insertion, masquerade and
//!   mis-addressing are all detected here, never assumed away.
//! - Host messages carry no authority: there is no message that pauses,
//!   acknowledges or applies a setting (a compromised host is in scope).

#![no_std]
#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

pub mod alarm_id;
pub mod auth;
pub mod crc;
pub mod endpoint;
pub mod frame;
// Tool output (tools/gen_safety_signal_table.py): formatted by the tool, and
// `--check` compares it byte for byte, so rustfmt must leave it alone.
#[rustfmt::skip]
pub mod generated;
pub mod msg;
pub mod table;
pub mod text;
pub mod token;

/// Every way a frame, payload or call can be refused.  Each rejected frame
/// maps to exactly one `LinkStats` counter (see `endpoint`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkError {
    TooShort,
    TooLong,
    BadMagic,
    BadVersion,
    BadLength,
    BadCrc,
    WrongAddress,
    WrongDirection,
    UnknownType,
    NoSession,
    WrongSession,
    BadTag,
    Replay,
    BadPayload,
    BufferTooSmall,
    PayloadTooLarge,
    SeqExhausted,
    NotEstablished,
    WrongRole,
}

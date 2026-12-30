//! Device management profile `nxmdm 2` (2026-12-25): every format and every
//! decision, shared by the kernel and by `server/certsvc` so that both read a
//! profile the same way.  No I/O, no clock, no signature check: the caller
//! supplies the bytes a signature already covered, the time and what the
//! device is doing.  Version 1 (2026-12-13) is refused; only its state file is
//! still read.
//!
//! Spec: `docs/superpowers/specs/2026-12-25-nxmdm-2-design.md`.  The Python
//! mirror `tools/nxmdm.py` is held to this parser by `tests/fixtures/mdm/`.
#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

pub mod bluetooth;
pub mod idle;
pub mod lock;
pub mod profile;
pub mod report;
pub mod state;
pub mod sync;
pub mod time;

pub use profile::{Action, Command, Profile, Refusal, Required, Startup};
pub use state::{Entry, Lock, Next, State, Status};

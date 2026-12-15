//! Compliance evidence emission (UCF EVD-001).
//!
//! This module exposes a Rust-side API that the OS calls to emit
//! continuous-control evidence. Each control registers a check function;
//! the runtime invokes them on a schedule and stores the signed result
//! for the customer-facing /compliance/v1/* HTTP API (planned in SP-7).
//!
//! Design constraints:
//! - `no_std` friendly (this kernel does not link std)
//! - No allocation in the hot path; pre-sized buffers only
//! - Evidence packs are signed offline (in the release build) using cosign
//!   keyless OIDC; the kernel only emits the raw pack
//!
//! Frameworks: SOC2 CC4.1 + CC4.2, ISO 27001 §9.1 + §9.2, IEC 81001-5-1 §9.5.

pub mod collector;
pub mod runtime;

pub use collector::{collect_recent, EvidencePack};
pub use runtime::{register_control, run_due_checks, ControlCheck, ControlResult};

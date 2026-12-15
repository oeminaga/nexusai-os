//! Authentication primitives — session management, MFA (TOTP), step-up
//! auth for high-privilege operations.
//!
//! Frameworks: SOC2 CC6.1, ISO 27001 A.5.17 + A.8.5,
//!             HIPAA §164.312(a)(2)(iii) + §164.312(d),
//!             IEC 81001-5-1 §5.4.1.

pub mod mfa;
pub mod peer_pin;
pub mod session;
pub mod step_up;

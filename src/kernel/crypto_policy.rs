//! Build-time migration policy for classical cryptographic compatibility.
//!
//! Production defaults require a post-quantum component in every negotiated
//! key exchange and every accepted artifact signature. `NEXUSAI_ALLOW_CLASSICAL=1`
//! is an explicit, whole-image N-1 migration override for legacy peers and
//! fixtures; it is never selected automatically after negotiation failure.

#![allow(dead_code)]

/// True only for an explicit legacy-migration build.
pub const ALLOW_CLASSICAL: bool = option_env!("NEXUSAI_ALLOW_CLASSICAL").is_some();

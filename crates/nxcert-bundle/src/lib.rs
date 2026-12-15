//! Certificate trust bundle (NXCB0001, 2026-11-24; NXCB0002 client policy, 2026-12-01): the signed per-hospital
//! trust bundle shared by the NexusAI certificate service (`certsvc`, plan C)
//! and the kernel.  A bundle distributes the tenant's issuing-CA
//! certificates, the USB-export recipient list (workstation + recovery
//! certificates), revoked serials and renewed board identity certificates.
//!
//! Plan: `docs/superpowers/plans/2026-11-24-cert-bundle-board.md`; spec:
//! `docs/superpowers/specs/2026-11-24-certificate-service-design.md`
//! (sections "Trust bundle", "Delivery -> Offline").
//!
//! Trust chain (spec "Calls made after the builder check" 1): a compiled-in
//! NexusAI root key pair (hybrid Ed25519 + ML-DSA-65, the same pair the
//! kernel verifies for OTA) signs a short-lived signer certificate; the
//! signer signs bundles.  Every bundle file carries its signer certificate,
//! so rotation is a new signer certificate, not a re-flash.  This crate owns
//! the byte format, the encoder (behind `alloc`, used by the server and the
//! `mkbundle` dev CLI) and the zero-copy parser; Task 2 adds the
//! root -> signer -> bundle verification on top of [`parse`].
//!
//! Rules of this crate (plan Global Constraints), same posture as
//! `crates/nxsafe-link`:
//! - `no_std`, `#![forbid(unsafe_code)]`, no dependencies; `alloc` only for
//!   the encoder.
//! - No input may panic: the parser is a bounds-checked cursor over `&[u8]`
//!   (the clippy denies below are the gate) and allocates nothing.
//! - Everything here is wire protocol: byte layouts, domain-separation
//!   strings, limits and `Refusal::label` strings are pinned by host tests
//!   and grepped by the QEMU scenario (`cert load` refusal lines).  Change
//!   them only with a new format version.

#![no_std]
#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic
)]

#[cfg(feature = "alloc")]
extern crate alloc;

#[cfg(feature = "alloc")]
pub mod encode;
pub mod format;
pub mod parse;
pub mod verify;

#[cfg(feature = "alloc")]
pub use encode::{assemble, bundle_message, encode_body, encode_signer, signer_message};
pub use format::{
    BodyFields, ClientIn, Kind, RecipientIn, Refusal, SignerFields, Version, BUNDLE_DOMAIN,
    BUNDLE_DOMAIN_V2, ED25519_PK_LEN, ED25519_SIG_LEN, FUTURE_SLACK_S, MAGIC, MAGIC_V2, MAX_CERT,
    MAX_CLIENTS, MAX_FILE, MAX_NAME, MAX_RECIPIENTS, MAX_REVOKED_FP, MAX_SERIAL, MLDSA65_PK_LEN,
    MLDSA65_SIG_LEN, SIGNER_DOMAIN, SIGNER_FIELDS_LEN, SIGNER_LEN,
};
pub use parse::{parse, Body, Parsed, Recipient, Signer};
pub use verify::{verify, Pinned, RootKey, SigVerify, State, Verified};

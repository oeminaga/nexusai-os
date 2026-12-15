//! Authenticated NXCB0001 verification: root -> signer -> bundle.
//!
//! Signature primitives belong to the caller (the kernel uses Ed25519 Dalek
//! plus `pqc_sig::verify_mldsa65`), so this module stays dependency-free and
//! `no_std`.  The fixed refusal order is part of the format's security
//! contract: unauthenticated claims never take precedence over a bad
//! signature, and anti-rollback/revocation checks cannot be hidden by later
//! policy failures.

use crate::format::{
    Kind, Refusal, Version, BUNDLE_DOMAIN, BUNDLE_DOMAIN_V2, FUTURE_SLACK_S, MAGIC, MAX_FILE,
    SIGNER_DOMAIN, SIGNER_FIELDS_LEN,
};
use crate::parse::{parse, Parsed};

const SIGNER_MESSAGE_LEN: usize = SIGNER_DOMAIN.len() + SIGNER_FIELDS_LEN;
const BUNDLE_MESSAGE_CAPACITY: usize = BUNDLE_DOMAIN.len() + 4 + MAX_FILE;
// The v2 domain must not outgrow the scratch sized from the v1 one.
const _: () = assert!(BUNDLE_DOMAIN_V2.len() <= BUNDLE_DOMAIN.len());
const SIGNER_FIELDS_START: usize = MAGIC.len() + 4;
// The spec caps signer validity at one year without assigning it a seconds
// value; 366 days admits a window that spans a leap day.
const MAX_SIGNER_VALIDITY_S: u64 = 366 * 86_400;

/// Hybrid signature verification supplied by the caller.  Both algorithms
/// must accept the same message; a valid half never compensates for a bad one.
pub trait SigVerify {
    fn ed25519(&self, pk: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool;
    fn mldsa65(&self, pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool;
}

/// The compiled-in hybrid root public key.
#[derive(Clone, Copy, Debug)]
pub struct RootKey<'a> {
    pub ed25519: &'a [u8; 32],
    pub mldsa65: &'a [u8; 1952],
}

/// Tenant and board-group identities provisioned into the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pinned {
    pub tenant: [u8; 16],
    pub group: [u8; 16],
}

/// Durable anti-rollback and signer-revocation state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct State {
    pub seq: u64,
    pub revokes_below: u32,
    /// Highest bundle format version ever accepted; a lower one is refused
    /// (`VersionDowngrade`) so a v2 policy bundle cannot be replaced by a v1
    /// bundle that silently drops the client policy.
    pub min_version: Version,
}

/// A verified file plus the state the caller must persist with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Verified<'a> {
    pub parsed: Parsed<'a>,
    pub next_state: State,
}

/// Verify a complete bundle and return its borrowed parsed representation.
///
/// Signer validity is `not_before <= now < not_after`; both ends map to
/// `SignerExpired`.  The one-year validity cap is always enforced, while the
/// clock-dependent signer and bundle time checks are skipped when the board
/// clock is unset (`now == None`).  All other checks, including both hybrid
/// signature layers, revocation and rollback, remain mandatory.
pub fn verify<'a, V: SigVerify>(
    v: &V,
    file: &'a [u8],
    root: &RootKey<'_>,
    pin: &Pinned,
    state: &State,
    now: Option<u64>,
) -> Result<Verified<'a>, Refusal> {
    // parse checks MAX_FILE before magic or any variable-length field.
    let parsed = parse(file)?;

    verify_signer(v, file, &parsed, root)?;

    if parsed.signer.key_id < state.revokes_below {
        return Err(Refusal::SignerRevoked);
    }
    // This is a property of the signed fields, not of the board clock.
    if parsed.signer.not_after
        > parsed
            .signer
            .not_before
            .saturating_add(MAX_SIGNER_VALIDITY_S)
    {
        return Err(Refusal::SignerExpired);
    }
    if let Some(now) = now {
        if now < parsed.signer.not_before || now >= parsed.signer.not_after {
            return Err(Refusal::SignerExpired);
        }
    }

    verify_bundle(v, &parsed)?;

    if parsed.body.tenant != &pin.tenant {
        return Err(Refusal::WrongTenant);
    }
    if parsed.body.group != &pin.group {
        return Err(Refusal::WrongGroup);
    }
    if parsed.body.seq <= state.seq {
        return Err(Refusal::Rollback);
    }
    if parsed.version < state.min_version {
        return Err(Refusal::VersionDowngrade);
    }
    if parsed
        .body
        .recipients()
        .filter(|recipient| recipient.kind == Kind::Recovery)
        .count()
        != 1
    {
        return Err(Refusal::RecoveryCount);
    }
    if let Some(now) = now {
        if parsed.body.issued_at > now.saturating_add(FUTURE_SLACK_S) {
            return Err(Refusal::IssuedInFuture);
        }
        if now >= parsed.body.not_after {
            return Err(Refusal::Expired);
        }
    }

    Ok(Verified {
        parsed,
        next_state: State {
            seq: parsed.body.seq,
            revokes_below: state.revokes_below.max(parsed.signer.revokes_below),
            min_version: state.min_version.max(parsed.version),
        },
    })
}

#[inline(never)]
fn verify_signer<V: SigVerify>(
    v: &V,
    file: &[u8],
    parsed: &Parsed<'_>,
    root: &RootKey<'_>,
) -> Result<(), Refusal> {
    let fields_end = SIGNER_FIELDS_START
        .checked_add(SIGNER_FIELDS_LEN)
        .ok_or(Refusal::Malformed)?;
    let fields = file
        .get(SIGNER_FIELDS_START..fields_end)
        .ok_or(Refusal::Malformed)?;

    // The domain is not adjacent to the signer fields in the file.  Rebuild
    // the exact signed bytes in bounded scratch rather than requiring alloc.
    let mut message = [0u8; SIGNER_MESSAGE_LEN];
    message
        .get_mut(..SIGNER_DOMAIN.len())
        .ok_or(Refusal::Malformed)?
        .copy_from_slice(SIGNER_DOMAIN);
    message
        .get_mut(SIGNER_DOMAIN.len()..)
        .ok_or(Refusal::Malformed)?
        .copy_from_slice(fields);

    let ed_ok = v.ed25519(root.ed25519, &message, parsed.signer.root_ed25519_sig);
    let ml_ok = v.mldsa65(root.mldsa65, &message, parsed.signer.root_mldsa65_sig);
    if !ed_ok || !ml_ok {
        return Err(Refusal::SignerSig);
    }
    Ok(())
}

/// Reconstruct the domain-separated bundle message for hybrid verification.
///
/// The frame is ~512 KiB here (MAX_FILE is now 524_288, so the scratch message
/// buffer is sized for it; it was ~262 KiB before v2), plus ~75 KiB in the
/// downstream ML-DSA wrapper.  That is acceptable only because the kernel
/// console/boot path runs on core 0 with a 4 MiB stack
/// (`src/kernel/boot_stack_layout.rs`).  Secondary stacks are 1 MiB, so the
/// core-0-only caller rule is now load-bearing: calling this from a secondary
/// core would overflow the stack.  Do not call it from secondary cores or deep
/// GUI/Python call chains without a fresh stack analysis.
#[inline(never)]
fn verify_bundle<V: SigVerify>(v: &V, parsed: &Parsed<'_>) -> Result<(), Refusal> {
    // MAX_FILE bounds the body, so this scratch is sufficient for every
    // structurally valid input and no attacker-controlled allocation occurs.
    let domain = parsed.version.bundle_domain();
    let mut message = [0u8; BUNDLE_MESSAGE_CAPACITY];
    let prefix_len = domain.len() + 4;
    let message_len = prefix_len
        .checked_add(parsed.body_bytes.len())
        .ok_or(Refusal::TooLarge)?;
    let message = message.get_mut(..message_len).ok_or(Refusal::TooLarge)?;
    message
        .get_mut(..domain.len())
        .ok_or(Refusal::Malformed)?
        .copy_from_slice(domain);
    message
        .get_mut(domain.len()..prefix_len)
        .ok_or(Refusal::Malformed)?
        .copy_from_slice(&parsed.signer.key_id.to_le_bytes());
    message
        .get_mut(prefix_len..)
        .ok_or(Refusal::Malformed)?
        .copy_from_slice(parsed.body_bytes);

    let ed_ok = v.ed25519(parsed.signer.ed25519_pk, message, parsed.ed_sig);
    let ml_ok = v.mldsa65(parsed.signer.mldsa65_pk, message, parsed.ml_sig);
    if !ed_ok || !ml_ok {
        return Err(Refusal::BundleSig);
    }
    Ok(())
}

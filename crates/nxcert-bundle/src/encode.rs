//! Encoder side of NXCB0001 (server bundle builder, `mkbundle` dev CLI).
//! `alloc`-gated: the board only parses.  Every limit the parser enforces is
//! enforced here first, so an encoder refusal always names the rule the
//! input broke.

use alloc::vec::Vec;

use crate::format::{
    valid_board_serial, valid_name, BodyFields, Refusal, SignerFields, Version, MAX_CERT,
    MAX_CLIENTS, MAX_RECIPIENTS, MAX_REVOKED_FP, MAX_SERIAL, SIGNER_DOMAIN, SIGNER_LEN,
};

/// `b"NXCB-SIGNER-v1" | key_id | not_before | not_after | revokes_below |
/// ed25519_pk | mldsa65_pk` — the message the ROOT signs over a signer
/// certificate (all integers little-endian).
pub fn signer_message(f: &SignerFields) -> Vec<u8> {
    let mut v = Vec::with_capacity(SIGNER_DOMAIN.len() + crate::format::SIGNER_FIELDS_LEN);
    v.extend_from_slice(SIGNER_DOMAIN);
    push_signer_fields(&mut v, f);
    v
}

/// The whole signer certificate section (fixed [`SIGNER_LEN`] bytes):
/// fields + the root's Ed25519 and ML-DSA-65 signatures over
/// [`signer_message`].
pub fn encode_signer(f: &SignerFields, root_ed: &[u8; 64], root_ml: &[u8; 3309]) -> Vec<u8> {
    let mut v = Vec::with_capacity(SIGNER_LEN);
    push_signer_fields(&mut v, f);
    v.extend_from_slice(root_ed);
    v.extend_from_slice(root_ml);
    v
}

fn push_signer_fields(v: &mut Vec<u8>, f: &SignerFields) {
    v.extend_from_slice(&f.key_id.to_le_bytes());
    v.extend_from_slice(&f.not_before.to_le_bytes());
    v.extend_from_slice(&f.not_after.to_le_bytes());
    v.extend_from_slice(&f.revokes_below.to_le_bytes());
    v.extend_from_slice(&f.ed25519_pk);
    v.extend_from_slice(&f.mldsa65_pk);
}

/// `b"NXCB-BUNDLE-v1|v2" | key_id u32 | body` — the message the SIGNER signs
/// (hybrid: Ed25519 and ML-DSA-65 over the same bytes, both must verify).
pub fn bundle_message(version: Version, key_id: u32, body: &[u8]) -> Vec<u8> {
    let domain = version.bundle_domain();
    let mut v = Vec::with_capacity(domain.len() + 4 + body.len());
    v.extend_from_slice(domain);
    v.extend_from_slice(&key_id.to_le_bytes());
    v.extend_from_slice(body);
    v
}

/// Encode a bundle body.  Refuses (before writing a byte) a body the parser
/// would reject: too many recipients, bad or duplicate names, oversized
/// certificates, oversized serials, bad board serials.
pub fn encode_body(b: &BodyFields<'_>) -> Result<Vec<u8>, Refusal> {
    check_body(b)?;

    let mut v = Vec::new();
    v.extend_from_slice(&b.tenant);
    v.extend_from_slice(&b.group);
    v.extend_from_slice(&b.seq.to_le_bytes());
    v.extend_from_slice(&b.issued_at.to_le_bytes());
    v.extend_from_slice(&b.not_after.to_le_bytes());

    // Counts were range-checked in check_body; the try_from failure arms are
    // unreachable but kept instead of a lossy `as` cast.
    let ca_n = u16::try_from(b.ca.len()).map_err(|_| Refusal::Malformed)?;
    v.extend_from_slice(&ca_n.to_le_bytes());
    for der in b.ca {
        let len = u16::try_from(der.len()).map_err(|_| Refusal::CertTooLarge)?;
        v.extend_from_slice(&len.to_le_bytes());
        v.extend_from_slice(der);
    }

    let n_recip = u8::try_from(b.recipients.len()).map_err(|_| Refusal::TooManyRecipients)?;
    v.push(n_recip);
    for r in b.recipients {
        v.push(r.kind.to_byte());
        let name_len = u8::try_from(r.name.len()).map_err(|_| Refusal::BadName)?;
        v.push(name_len);
        v.extend_from_slice(r.name.as_bytes());
        let der_len = u16::try_from(r.der.len()).map_err(|_| Refusal::CertTooLarge)?;
        v.extend_from_slice(&der_len.to_le_bytes());
        v.extend_from_slice(r.der);
    }

    let rev_n = u16::try_from(b.revoked.len()).map_err(|_| Refusal::Malformed)?;
    v.extend_from_slice(&rev_n.to_le_bytes());
    for serial in b.revoked {
        let len = u8::try_from(serial.len()).map_err(|_| Refusal::Malformed)?;
        v.push(len);
        v.extend_from_slice(serial);
    }

    let id_n = u16::try_from(b.identities.len()).map_err(|_| Refusal::Malformed)?;
    v.extend_from_slice(&id_n.to_le_bytes());
    for (serial, der) in b.identities {
        let slen = u8::try_from(serial.len()).map_err(|_| Refusal::BadName)?;
        v.push(slen);
        v.extend_from_slice(serial.as_bytes());
        let dlen = u16::try_from(der.len()).map_err(|_| Refusal::CertTooLarge)?;
        v.extend_from_slice(&dlen.to_le_bytes());
        v.extend_from_slice(der);
    }
    if b.version == Version::V2 {
        let cn = u16::try_from(b.clients.len()).map_err(|_| Refusal::TooManyClients)?;
        v.extend_from_slice(&cn.to_le_bytes());
        for c in b.clients {
            v.extend_from_slice(&c.fp);
            v.extend_from_slice(&c.scope_mask.to_le_bytes());
            v.extend_from_slice(&c.client_id.to_le_bytes());
        }
        let rn = u16::try_from(b.revoked_fp.len()).map_err(|_| Refusal::Malformed)?;
        v.extend_from_slice(&rn.to_le_bytes());
        for fp in b.revoked_fp {
            v.extend_from_slice(fp);
        }
    }
    Ok(v)
}

/// Every encoder limit, checked up front so a refusal never depends on how
/// far the write got.  The parser re-checks the same rules on decode.
fn check_body(b: &BodyFields<'_>) -> Result<(), Refusal> {
    if b.ca.len() > u16::MAX as usize {
        return Err(Refusal::Malformed);
    }
    for der in b.ca {
        if der.len() > MAX_CERT {
            return Err(Refusal::CertTooLarge);
        }
    }
    if b.recipients.len() > MAX_RECIPIENTS {
        return Err(Refusal::TooManyRecipients);
    }
    for (i, r) in b.recipients.iter().enumerate() {
        if !valid_name(r.name) {
            return Err(Refusal::BadName);
        }
        // Names are unique within a bundle (plan Global Constraints) so the
        // console and the USB export can key on them.  Cap is 16, so the
        // quadratic scan costs at most 120 byte comparisons.
        if b.recipients.iter().take(i).any(|p| p.name == r.name) {
            return Err(Refusal::DuplicateName);
        }
        if r.der.len() > MAX_CERT {
            return Err(Refusal::CertTooLarge);
        }
    }
    if b.revoked.len() > u16::MAX as usize {
        return Err(Refusal::Malformed);
    }
    for serial in b.revoked {
        // No dedicated variant for an over-long serial: the file cannot
        // encode it within the protocol bounds, so it is Malformed.
        if serial.len() > MAX_SERIAL {
            return Err(Refusal::Malformed);
        }
    }
    if b.identities.len() > u16::MAX as usize {
        return Err(Refusal::Malformed);
    }
    for (serial, der) in b.identities {
        if !valid_board_serial(serial) {
            return Err(Refusal::BadName);
        }
        if der.len() > MAX_CERT {
            return Err(Refusal::CertTooLarge);
        }
    }
    if b.version == Version::V1 {
        // A v1 body has no room for policy; refusing here keeps a caller
        // from believing a v1 file carries clients.
        if !b.clients.is_empty() || !b.revoked_fp.is_empty() {
            return Err(Refusal::Malformed);
        }
        return Ok(());
    }
    if b.clients.len() > MAX_CLIENTS {
        return Err(Refusal::TooManyClients);
    }
    if b.revoked_fp.len() > MAX_REVOKED_FP {
        return Err(Refusal::Malformed);
    }
    // Same bounded O(n^2) scans as the parser (caps keep them finite).
    for (i, c) in b.clients.iter().enumerate() {
        if b.clients.iter().take(i).any(|p| p.fp == c.fp) {
            return Err(Refusal::DuplicateClient);
        }
        if b.revoked_fp.iter().any(|r| *r == c.fp) {
            return Err(Refusal::ClientRevokedConflict);
        }
    }
    Ok(())
}

/// Assemble the file: magic, length-prefixed signer and body sections, then
/// the signer's two signatures over [`bundle_message`].
pub fn assemble(
    version: Version,
    signer: &[u8],
    body: &[u8],
    ed: &[u8; 64],
    ml: &[u8; 3309],
) -> Vec<u8> {
    let (Ok(signer_len), Ok(body_len)) = (u32::try_from(signer.len()), u32::try_from(body.len()))
    else {
        // Unreachable for protocol-sized inputs (signer is fixed at 5381
        // bytes, bodies are bounded by MAX_FILE); never panic on it.
        return Vec::new();
    };
    let mut v = Vec::with_capacity(8 + 4 + signer.len() + 4 + body.len() + 64 + 3309);
    v.extend_from_slice(version.magic());
    v.extend_from_slice(&signer_len.to_le_bytes());
    v.extend_from_slice(signer);
    v.extend_from_slice(&body_len.to_le_bytes());
    v.extend_from_slice(body);
    v.extend_from_slice(ed);
    v.extend_from_slice(ml);
    v
}

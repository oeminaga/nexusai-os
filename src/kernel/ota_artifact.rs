// src/kernel/ota_artifact.rs — OTA signed-artifact wire format parser
//
// RFC 0002 Phase 1 (2026-08-13): defines the on-disk format for signed OTA
// artifacts and the pure parser for it.  Until this module existed,
// `ota::verify_artifact` consumed an in-memory `SignedArtifact` that no code
// path could construct — there was no wire format and no parser at all.
//
// The module is deliberately dependency-light (`core` + `sha2`) so the host
// test crate can include it via `#[path]` and round-trip against artifacts
// produced by `tools/sign_ota_manifest.py`.  All parsing is bounds-checked
// and total: any structural defect returns an error, never a panic, and
// trailing garbage is rejected (a signed-prefix + appended-data pattern must
// not parse — see the streaming-hash incident note on
// `ota::compute_manifest_hash`).
//
// Wire format (all integers little-endian):
//
//   offset  size  field
//   0       8     magic "NXOTAMF1"
//   8       4     key_id            — security.rs trusted-key registry slot
//                                     (0xD604 = Ed25519, 0xE705 = ECDSA-P256)
//   12      4     manifest_version  — anti-rollback floor compared by
//                                     ota::verify_artifact
//   16      1     algorithm         — 1 = Ed25519, 2 = ECDSA-P256
//                                     (0 = HMAC-SHA256 is NOT accepted for
//                                     artifacts; see ota::algorithm_supported)
//   17      4     payload_len
//   21      N     payload (NXOTAPL1, below)
//   21+N    32    manifest_hash     — SHA-256(version_BE4 ‖ len_BE8 ‖ payload),
//                                     identical construction to
//                                     ota::compute_manifest_hash
//   53+N    64    signature         — Ed25519 (R‖S, RFC 8032) or ECDSA-P256
//                                     (r‖s raw, prehashed) over manifest_hash
//   117+N   32    image_sha256      — MUST equal the payload's image_sha256
//                                     field (binding consistency is checked
//                                     here; authenticity comes from the
//                                     signature over the payload)
//
//   Total: 149 + N bytes, exact — no trailing bytes permitted.
//
// Payload format (magic "NXOTAPL1"):
//
//   offset  size  field
//   0       8     magic "NXOTAPL1"
//   8       32    image_sha256      — SHA-256 of the firmware image bytes
//   40      8     image_len         — byte length of the firmware image
//   48      16    target            — ASCII board target, NUL-padded
//                                     (e.g. "orangepi-5b"); informational
//   64      8     timestamp_unix    — informational only; the device has no
//                                     trusted clock at parse time, so this
//                                     MUST NOT be used for freshness
//   72      ..    notes             — optional UTF-8 operator notes
//
// Authenticity flow: `ota::verify_artifact` re-derives the manifest hash,
// looks up `key_id` in the trusted-key registry, and verifies the signature;
// only then does it re-bind `image_sha256` against the actual image bytes.
// This parser additionally re-computes the manifest hash and checks the
// payload↔trailer image-hash binding so malformed artifacts are rejected
// before any registry lookup.

use sha2::{Digest, Sha256};

pub const ARTIFACT_MAGIC: &[u8; 8] = b"NXOTAMF1";
pub const PAYLOAD_MAGIC: &[u8; 8] = b"NXOTAPL1";

/// 8 magic + 4 `key_id` + 4 version + 1 algorithm + 4 `payload_len`.
pub const ARTIFACT_HEADER_BYTES: usize = 21;
/// 32 `manifest_hash` + 64 signature + 32 `image_sha256`.
pub const ARTIFACT_TRAILER_BYTES: usize = 128;
/// Fixed payload prefix: 8 magic + 32 image hash + 8 len + 16 target + 8 ts.
pub const PAYLOAD_HEADER_BYTES: usize = 72;

/// Mirrors `ota::MAX_MANIFEST_PAYLOAD`; duplicated here so this module stays
/// free of kernel-internal dependencies (host-test includable).
pub const MAX_MANIFEST_PAYLOAD: usize = 64 * 1024;

pub const ALG_ED25519: u8 = 1;
pub const ALG_ECDSA_P256: u8 = 2;

// ── PQC-4a (2026-10-11): hybrid envelope NXOTAMF2 ───────────────────────────
// Ed25519 AND ML-DSA-65 (FIPS 204) over the same manifest hash; both must
// verify (docs/superpowers/specs/2026-10-11-ota-hybrid-mldsa-design.md).
//   offset  size  field
//   0       8     magic "NXOTAMF2"
//   8       4     key_id            — Ed25519 slot (0xD604)
//   12      4     manifest_version
//   16      1     algorithm         — 3 = hybrid (the only MF2 value)
//   17      4     pq_key_id         — ML-DSA-65 anchor slot (0xF706)
//   21      4     payload_len
//   25      N     payload (NXOTAPL1)
//   25+N    32    manifest_hash
//   57+N    64    ed25519 signature
//   121+N   3309  ML-DSA-65 signature (pure mode, empty context)
//   3430+N  32    image_sha256 — last, as in MF1
//   Total: 25 + N + 3437 bytes, exact.  NXOTAMF1 stays accepted (N-1 rule).
pub const ARTIFACT_MAGIC_V2: &[u8; 8] = b"NXOTAMF2";
/// 8 magic + 4 `key_id` + 4 version + 1 algorithm + 4 `pq_key_id` + 4 `payload_len`.
pub const ARTIFACT_HEADER_BYTES_V2: usize = 25;
/// FIPS 204 ML-DSA-65 signature size.
pub const MLDSA65_SIG_BYTES: usize = 3309;
/// 32 `manifest_hash` + 64 ed25519 + 3309 ml-dsa-65 + 32 `image_sha256`.
pub const ARTIFACT_TRAILER_BYTES_V2: usize = 32 + 64 + MLDSA65_SIG_BYTES + 32;
pub const ALG_HYBRID_ED25519_MLDSA65: u8 = 3;
/// Largest artifact either envelope can be: the fetch / `ota install` cap.
pub const MAX_ARTIFACT_BYTES_ANY: usize =
    ARTIFACT_HEADER_BYTES_V2 + MAX_MANIFEST_PAYLOAD + ARTIFACT_TRAILER_BYTES_V2;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ArtifactParseError {
    TooShort,
    BadArtifactMagic,
    BadPayloadMagic,
    UnsupportedAlgorithm,
    LengthMismatch,
    PayloadTooLarge,
    PayloadTooShort,
    DigestMismatch,
    ImageBindingMismatch,
}

#[derive(Debug)]
pub struct ParsedArtifact<'a> {
    pub key_id: u32,
    pub manifest_version: u32,
    pub algorithm: u8,
    pub payload: &'a [u8],
    pub manifest_hash: [u8; 32],
    pub signature: [u8; 64],
    /// PQC-4a: ML-DSA-65 anchor slot named by an MF2 artifact (0 for MF1).
    pub pq_key_id: u32,
    /// PQC-4a: the 3309-byte ML-DSA-65 signature of an MF2 artifact.
    pub pq_signature: Option<&'a [u8]>,
    pub image_sha256: [u8; 32],
    pub image_len: u64,
    /// 16-byte NUL-padded ASCII board target, informational.
    pub target: &'a [u8],
    pub timestamp_unix: u64,
    /// Operator notes (payload bytes past the fixed header); may be empty.
    pub notes: &'a [u8],
}

fn read_u32_le(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn read_u64_le(bytes: &[u8], at: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&bytes[at..at + 8]);
    u64::from_le_bytes(b)
}

/// SHA-256 over `version_BE4 ‖ payload_len_BE8 ‖ payload` — byte-identical to
/// `ota::compute_manifest_hash`.  Keep the two in sync: the big-endian length
/// prefix is what stops trailing-data forgery on the signed region.
pub fn compute_manifest_hash(payload: &[u8], manifest_version: u32) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(manifest_version.to_be_bytes());
    hasher.update((payload.len() as u64).to_be_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Parse and structurally validate a signed artifact blob.
///
/// This performs NO cryptographic verification — it validates structure,
/// re-computes the manifest digest, and checks the payload↔trailer image-hash
/// binding.  Signature verification against the trusted-key registry is
/// `ota::verify_artifact`'s job.
pub fn parse_artifact(bytes: &[u8]) -> Result<ParsedArtifact<'_>, ArtifactParseError> {
    if bytes.len() < 8 {
        return Err(ArtifactParseError::TooShort);
    }
    // PQC-4a: the magic selects the envelope; everything else is shared.
    let v2 = if &bytes[..8] == ARTIFACT_MAGIC {
        false
    } else if &bytes[..8] == ARTIFACT_MAGIC_V2 {
        true
    } else {
        return Err(ArtifactParseError::BadArtifactMagic);
    };
    let (header_len, trailer_len) = if v2 {
        (ARTIFACT_HEADER_BYTES_V2, ARTIFACT_TRAILER_BYTES_V2)
    } else {
        (ARTIFACT_HEADER_BYTES, ARTIFACT_TRAILER_BYTES)
    };
    if bytes.len() < header_len + trailer_len {
        return Err(ArtifactParseError::TooShort);
    }
    let key_id = read_u32_le(bytes, 8);
    let manifest_version = read_u32_le(bytes, 12);
    let algorithm = bytes[16];
    let (pq_key_id, payload_len) = if v2 {
        // MF2 exists for exactly one algorithm: the hybrid.
        if algorithm != ALG_HYBRID_ED25519_MLDSA65 {
            return Err(ArtifactParseError::UnsupportedAlgorithm);
        }
        (read_u32_le(bytes, 17), read_u32_le(bytes, 21) as usize)
    } else {
        if algorithm != ALG_ED25519 && algorithm != ALG_ECDSA_P256 {
            return Err(ArtifactParseError::UnsupportedAlgorithm);
        }
        (0, read_u32_le(bytes, 17) as usize)
    };
    if payload_len > MAX_MANIFEST_PAYLOAD {
        return Err(ArtifactParseError::PayloadTooLarge);
    }
    // Exact-length check: no truncation, no trailing garbage.
    if bytes.len() != header_len + payload_len + trailer_len {
        return Err(ArtifactParseError::LengthMismatch);
    }

    let payload = &bytes[header_len..header_len + payload_len];
    if payload_len < PAYLOAD_HEADER_BYTES {
        return Err(ArtifactParseError::PayloadTooShort);
    }
    if &payload[..8] != PAYLOAD_MAGIC {
        return Err(ArtifactParseError::BadPayloadMagic);
    }

    let mut payload_image_sha256 = [0u8; 32];
    payload_image_sha256.copy_from_slice(&payload[8..40]);
    let image_len = read_u64_le(payload, 40);
    let target = &payload[48..64];
    let timestamp_unix = read_u64_le(payload, 64);
    let notes = &payload[PAYLOAD_HEADER_BYTES..];

    let trailer = &bytes[header_len + payload_len..];
    let mut manifest_hash = [0u8; 32];
    manifest_hash.copy_from_slice(&trailer[..32]);
    let mut signature = [0u8; 64];
    signature.copy_from_slice(&trailer[32..96]);
    // PQC-4a: MF2 carries the ML-DSA-65 signature between the Ed25519 one
    // and image_sha256, which stays the last field of both envelopes.
    let pq_signature = v2.then(|| &trailer[96..96 + MLDSA65_SIG_BYTES]);
    let image_at = if v2 { 96 + MLDSA65_SIG_BYTES } else { 96 };
    let mut image_sha256 = [0u8; 32];
    image_sha256.copy_from_slice(&trailer[image_at..image_at + 32]);

    // Structural digest check (authenticity is the signature's job, but a
    // mismatched embedded hash proves the blob is malformed/corrupt).
    if compute_manifest_hash(payload, manifest_version) != manifest_hash {
        return Err(ArtifactParseError::DigestMismatch);
    }
    // The trailer image hash must be the one bound inside the signed payload;
    // otherwise an attacker could swap the trailer to re-point the artifact
    // at a different image without touching the signature.
    if image_sha256 != payload_image_sha256 {
        return Err(ArtifactParseError::ImageBindingMismatch);
    }

    Ok(ParsedArtifact {
        key_id,
        manifest_version,
        algorithm,
        payload,
        manifest_hash,
        signature,
        pq_key_id,
        pq_signature,
        image_sha256,
        image_len,
        target,
        timestamp_unix,
        notes,
    })
}

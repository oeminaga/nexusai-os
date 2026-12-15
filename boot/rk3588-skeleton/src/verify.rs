// boot/rk3588-skeleton/src/verify.rs — signed boot-image verification (RFC 0002 Phase 2)
//
// Until now the first stage authenticated BL31 and the kernel with nothing
// more than a magic word + size cap — anyone with SD/eMMC write access could
// replace either image.  This module implements the signed 512-byte image
// header ("v2") alongside the legacy unsigned one ("v1"), and — PQC-4b
// (2026-10-11) — the 4096-byte hybrid Ed25519 + ML-DSA-65 header ("v3"):
//
//   offset  size  field                           v2      v3
//   0       4     magic ("NXKL" kernel / "BL31")  yes     yes
//   4       4     image_size (bytes after header) yes     yes
//   8       1     header_version                  2       3
//   9       1     flags: bit0 sig, bit1 pq sig    0x01    0x03 (exactly)
//   10      2     reserved (zero)                 yes     yes
//   12      4     key_id (Ed25519 slot id)        yes     yes
//   16      4     image_version (anti-rollback)   yes     yes
//   20      32    image_sha256                    yes     yes
//   52      64    Ed25519 signature               yes     yes
//   116     4     pq_key_id (ML-DSA-65 anchor id)  —      yes
//   120     1     algorithm = 3 (hybrid)           —      yes
//   121     7     reserved (zero)                  —      yes
//   128     3309  ML-DSA-65 signature              —      yes
//   ...           zero padding                    →512    →4096
//
// The header length is a pure function of header_version (v0/v2 = 1 sector,
// v3 = 8 sectors): the loader reads sector 0, asks `header_len_for_version`,
// and only then reads the rest / the image.  Unknown versions are refused
// before any further read.
//
// Signed digests (sign-a-hash, mirrors ota.rs):
//   v2: SHA-256("NXKL2SIG" ‖ key_id_LE ‖ image_version_LE ‖ image_size_LE ‖ image_sha256)
//   v3: SHA-256("NXKL3SIG" ‖ magic_LE ‖ header_version ‖ algorithm ‖ key_id_LE
//               ‖ pq_key_id_LE ‖ image_version_LE ‖ image_size_LE ‖ image_sha256)
// Both v3 halves sign the SAME 32-byte digest (ML-DSA-65 pure mode, empty
// context — identical to the OTA `NXOTAMF2` half so one verifier serves
// both).  The v3 digest names the envelope, the algorithm and both key ids:
// a v3 Ed25519 half is not a v2 signature and vice versa, and neither can be
// moved under another key id / algorithm.  (PQC-4a lesson: the OTA manifest
// hash omits these and its Ed25519 half re-wraps between MF1 and MF2.)
//
// Policy: a v3 header is NEVER accepted on its Ed25519 half alone.  A build
// with no pinned ML-DSA key refuses v3 (`PqKeyNotPinned`); `require_pq`
// (feature `verified-boot-pq`) refuses v2 (`ClassicalHeaderRefused`).
//
// The module is pure (`core` + `sha2`); both primitives are injected as
// function pointers (same pattern as ota.rs verifier registration) so the
// skeleton wires ed25519-compact + ml-dsa while host tests wire
// ed25519-dalek + the kernel's pqc_sig against tools/sign_boot_image.py
// fixtures.

use sha2::{Digest, Sha256};

pub const HDR_VERSION_LEGACY: u8 = 0;
pub const HDR_VERSION_SIGNED: u8 = 2;
/// PQC-4b (2026-10-11): hybrid Ed25519 + ML-DSA-65, 4096-byte header.
pub const HDR_VERSION_HYBRID: u8 = 3;
pub const FLAG_SIGNATURE: u8 = 1;
pub const FLAG_PQ_SIGNATURE: u8 = 2;

/// Domain separator for the v2 signed digest.
pub const SIG_DOMAIN: &[u8; 8] = b"NXKL2SIG";
/// Domain separator for the v3 signed digest.
pub const SIG_DOMAIN_V3: &[u8; 8] = b"NXKL3SIG";
/// Same algorithm code as `ota_artifact::ALG_HYBRID_ED25519_MLDSA65`.
pub const ALG_HYBRID_ED25519_MLDSA65: u8 = 3;

pub const HDR_BYTES_V2: usize = 512;
pub const HDR_BYTES_V3: usize = 4096;
/// FIPS 204 Table 2: ML-DSA-65 public key and signature sizes.
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const MLDSA65_SIG_BYTES: usize = 3309;
const V3_PQ_SIG_AT: usize = 128;

/// Header length for a `header_version` byte, or `None` for a version this
/// build does not know (refuse before reading more).
pub fn header_len_for_version(v: u8) -> Option<usize> {
    match v {
        HDR_VERSION_LEGACY | HDR_VERSION_SIGNED => Some(HDR_BYTES_V2),
        HDR_VERSION_HYBRID => Some(HDR_BYTES_V3),
        _ => None,
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BootImageError {
    /// magic mismatch, zero/over-cap size, or a buffer shorter than the
    /// header its version byte announces.
    BadHeader,
    /// header_version/flags/algorithm/reserved combination this build does
    /// not accept.
    UnsupportedHeader,
    /// require_signed was set but the header carries no signature.
    UnsignedNotAllowed,
    /// image bytes do not match the header's image_sha256.
    HashMismatch,
    /// Ed25519 or ML-DSA-65 verification failed (wrong key or forged/
    /// tampered header).
    SignatureMismatch,
    /// `require_pq` policy (feature `verified-boot-pq`) and the header is
    /// classical v2: refused.
    ClassicalHeaderRefused,
    /// v3 header but this build has no ML-DSA-65 anchor or primitive —
    /// fail closed rather than fall back to the Ed25519 half.
    PqKeyNotPinned,
}

#[derive(Debug)]
pub struct BootImageHeader {
    pub magic: u32,
    pub image_size: u32,
    pub header_version: u8,
    pub signed: bool,
    pub key_id: u32,
    pub image_version: u32,
    pub image_sha256: [u8; 32],
    pub signature: [u8; 64],
    /// v3 only; 0 / 0 / zeros for v0 and v2.
    pub algorithm: u8,
    pub pq_key_id: u32,
    pub pq_signature: [u8; MLDSA65_SIG_BYTES],
}

/// Structural parse of an image header.  `hdr` must hold at least the
/// header its version byte announces (512 for v0/v2, 4096 for v3).
/// `max_size` is the caller's sanity cap (slot capacity minus header for
/// the kernel, 4 MiB for BL31).
pub fn parse_header(
    hdr: &[u8],
    magic: u32,
    max_size: u32,
) -> Result<BootImageHeader, BootImageError> {
    if hdr.len() < HDR_BYTES_V2 {
        return Err(BootImageError::BadHeader);
    }
    let read_u32 = |at: usize| u32::from_le_bytes([hdr[at], hdr[at + 1], hdr[at + 2], hdr[at + 3]]);
    if read_u32(0) != magic {
        return Err(BootImageError::BadHeader);
    }
    let image_size = read_u32(4);
    if image_size == 0 || image_size > max_size {
        return Err(BootImageError::BadHeader);
    }
    let header_version = hdr[8];
    let flags = hdr[9];
    let mut h = BootImageHeader {
        magic,
        image_size,
        header_version,
        signed: false,
        key_id: 0,
        image_version: 0,
        image_sha256: [0u8; 32],
        signature: [0u8; 64],
        algorithm: 0,
        pq_key_id: 0,
        pq_signature: [0u8; MLDSA65_SIG_BYTES],
    };
    match header_version {
        HDR_VERSION_LEGACY => {
            // Legacy headers are zero past byte 8 (rk3588_make_sdimage.py
            // writes 8 bytes + zero pad).  Treat any flag bits as a downgrade
            // attempt against a signed-only build — the caller decides via
            // require_signed.
            Ok(h)
        }
        HDR_VERSION_SIGNED => {
            if flags & FLAG_SIGNATURE == 0 {
                return Err(BootImageError::UnsupportedHeader);
            }
            h.signed = true;
            h.key_id = read_u32(12);
            h.image_version = read_u32(16);
            h.image_sha256.copy_from_slice(&hdr[20..52]);
            h.signature.copy_from_slice(&hdr[52..116]);
            Ok(h)
        }
        HDR_VERSION_HYBRID => {
            if hdr.len() < HDR_BYTES_V3 {
                return Err(BootImageError::BadHeader);
            }
            // Both halves present and nothing else, reserved bytes zero,
            // exactly one algorithm: anything else is a format we do not
            // know, not a header to half-accept.
            if flags != FLAG_SIGNATURE | FLAG_PQ_SIGNATURE
                || hdr[10] != 0
                || hdr[11] != 0
                || hdr[120] != ALG_HYBRID_ED25519_MLDSA65
                || hdr[121..V3_PQ_SIG_AT].iter().any(|&b| b != 0)
            {
                return Err(BootImageError::UnsupportedHeader);
            }
            h.signed = true;
            h.key_id = read_u32(12);
            h.image_version = read_u32(16);
            h.image_sha256.copy_from_slice(&hdr[20..52]);
            h.signature.copy_from_slice(&hdr[52..116]);
            h.pq_key_id = read_u32(116);
            h.algorithm = hdr[120];
            h.pq_signature
                .copy_from_slice(&hdr[V3_PQ_SIG_AT..V3_PQ_SIG_AT + MLDSA65_SIG_BYTES]);
            Ok(h)
        }
        _ => Err(BootImageError::UnsupportedHeader),
    }
}

/// The digest the signature(s) cover: domain-separated hash of the header's
/// security-relevant fields, dispatched on `header_version`.  Byte-identical
/// constructions live in tools/sign_boot_image.py — keep in sync.
pub fn signed_digest(h: &BootImageHeader) -> [u8; 32] {
    let mut hasher = Sha256::new();
    if h.header_version == HDR_VERSION_HYBRID {
        hasher.update(SIG_DOMAIN_V3);
        hasher.update(h.magic.to_le_bytes());
        hasher.update([h.header_version, h.algorithm]);
        hasher.update(h.key_id.to_le_bytes());
        hasher.update(h.pq_key_id.to_le_bytes());
    } else {
        hasher.update(SIG_DOMAIN);
        hasher.update(h.key_id.to_le_bytes());
    }
    hasher.update(h.image_version.to_le_bytes());
    hasher.update(h.image_size.to_le_bytes());
    hasher.update(h.image_sha256);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// What the build demands of a header.
#[derive(Debug, Copy, Clone)]
pub struct Policy {
    /// Feature `verified-boot`: legacy unsigned headers are rejected.
    pub require_signed: bool,
    /// Feature `verified-boot-pq`: classical v2 headers are rejected too.
    pub require_pq: bool,
}

/// Compile-time pinned public keys.  `mldsa65` is `None` when the build
/// carries no ML-DSA-65 anchor; v3 headers are then refused, never
/// half-verified.
#[derive(Copy, Clone)]
pub struct TrustAnchors<'a> {
    pub ed25519: &'a [u8; 32],
    pub mldsa65: Option<&'a [u8; MLDSA65_PUBKEY_BYTES]>,
}

/// `(pubkey, digest, signature) -> ok`.
pub type Ed25519Verify = fn(&[u8; 32], &[u8; 32], &[u8; 64]) -> bool;
/// `(pubkey, message, signature) -> ok` — same shape as
/// `kernel::pqc_sig::verify_mldsa65`.
pub type MlDsa65Verify = fn(&[u8; MLDSA65_PUBKEY_BYTES], &[u8], &[u8; MLDSA65_SIG_BYTES]) -> bool;

/// Full verification of a loaded image against its header (v0 / v2 / v3).
///
/// Order: policy (cheap) → image length + SHA-256 (up to 32 MiB) →
/// Ed25519 → ML-DSA-65 (v3).  A v3 header passes only when BOTH halves
/// verify against the pinned anchors.
pub fn verify_image_hybrid(
    h: &BootImageHeader,
    image: &[u8],
    policy: Policy,
    anchors: TrustAnchors<'_>,
    verify_ed25519: Ed25519Verify,
    verify_mldsa65: Option<MlDsa65Verify>,
) -> Result<(), BootImageError> {
    // Hash only when every pre-hash check would pass; otherwise hand over a
    // dummy digest - verify_digest_hybrid returns its policy/key/length
    // refusal before it ever reads the digest (same "no hash spent" order).
    let would_hash = h.signed
        && !(policy.require_pq && h.header_version != HDR_VERSION_HYBRID)
        && (h.header_version != HDR_VERSION_HYBRID
            || (anchors.mldsa65.is_some() && verify_mldsa65.is_some()))
        && image.len() == h.image_size as usize;
    let mut digest = [0u8; 32];
    if would_hash {
        let mut hasher = Sha256::new();
        hasher.update(image);
        digest.copy_from_slice(&hasher.finalize());
    }
    verify_digest_hybrid(
        h,
        image.len(),
        &digest,
        policy,
        anchors,
        verify_ed25519,
        verify_mldsa65,
    )
}

/// Same checks as [`verify_image_hybrid`], given the SHA-256 of the image
/// the caller already computed over exactly the `image_len` bytes it will
/// run (board 2026-12-05: the skeleton hashed the 23 MiB kernel twice,
/// ~11 s each; the measurement digest is now reused).  The caller must hash
/// the same bytes it executes - the digest is the only binding to them.
#[allow(clippy::too_many_arguments)]
pub fn verify_digest_hybrid(
    h: &BootImageHeader,
    image_len: usize,
    image_digest: &[u8; 32],
    policy: Policy,
    anchors: TrustAnchors<'_>,
    verify_ed25519: Ed25519Verify,
    verify_mldsa65: Option<MlDsa65Verify>,
) -> Result<(), BootImageError> {
    if !h.signed {
        return if policy.require_signed {
            Err(BootImageError::UnsignedNotAllowed)
        } else {
            Ok(())
        };
    }
    if policy.require_pq && h.header_version != HDR_VERSION_HYBRID {
        return Err(BootImageError::ClassicalHeaderRefused);
    }
    // Decide the PQ question before hashing the image: a build that cannot
    // check the ML-DSA half must not spend the hash and then accept.
    let pq = if h.header_version == HDR_VERSION_HYBRID {
        match (anchors.mldsa65, verify_mldsa65) {
            (Some(k), Some(f)) => Some((k, f)),
            _ => return Err(BootImageError::PqKeyNotPinned),
        }
    } else {
        None
    };
    if image_len != h.image_size as usize {
        return Err(BootImageError::HashMismatch);
    }
    if image_digest[..] != h.image_sha256[..] {
        return Err(BootImageError::HashMismatch);
    }
    let signed = signed_digest(h);
    if !verify_ed25519(anchors.ed25519, &signed, &h.signature) {
        return Err(BootImageError::SignatureMismatch);
    }
    if let Some((k, f)) = pq {
        if !f(k, &signed, &h.pq_signature) {
            return Err(BootImageError::SignatureMismatch);
        }
    }
    Ok(())
}

/// Classical entry point kept for the v2 callers and tests: no PQ anchor,
/// so a v3 header is refused with `PqKeyNotPinned`.
///
/// * `require_signed` — set when the skeleton is built with `verified-boot`:
///   legacy unsigned headers are rejected (fail-closed).
/// * `verify_ed25519(pubkey, digest, signature)` — injected primitive.
pub fn verify_image(
    h: &BootImageHeader,
    image: &[u8],
    require_signed: bool,
    pubkey: &[u8; 32],
    verify_ed25519: Ed25519Verify,
) -> Result<(), BootImageError> {
    verify_image_hybrid(
        h,
        image,
        Policy {
            require_signed,
            require_pq: false,
        },
        TrustAnchors {
            ed25519: pubkey,
            mldsa65: None,
        },
        verify_ed25519,
        None,
    )
}

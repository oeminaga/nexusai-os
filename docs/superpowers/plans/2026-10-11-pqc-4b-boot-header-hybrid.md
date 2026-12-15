# PQC-4b — Hybrid verified-boot header (v3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The RK3588 skeleton verifies a 4096-byte "v3" boot header carrying both an Ed25519 and an ML-DSA-65 signature over a domain-separated digest, with v2 still accepted (N-1) and a `verified-boot-pq` feature that refuses classical headers.

**Architecture:** `verify.rs` stays a pure `core` + `sha2` leaf that parses v0/v2/v3 and takes both signature primitives as injected function pointers; `main.rs` reads 1 or 8 header sectors by version, pins the ML-DSA key via a tiny `build.rs`, and wires the `ml-dsa` crate; the Python signer emits v3 and the packer places it. Host tests mount the real `verify.rs` plus `pqc_sig.rs`.

**Tech Stack:** Rust 1.95 (`aarch64-unknown-none`, `+strict-align`, MMU-off EL3), `ml-dsa` 0.1.1 (`default-features = false`), `ed25519-compact`, `sha2`; Python 3 + OpenSSL ≥ 3.5 + `cryptography`.

**Spec:** `docs/superpowers/specs/2026-10-11-boot-header-hybrid-mldsa-design.md`

## Global Constraints

- No commits unless the operator asks (harness rule); work in the root tree on `main`.
- Never edit other engineers' in-flight files; do not touch `HANDBOOK.md` (RAG index budget: 4 bytes of headroom).
- Fixture private keys are seeded and never committed; seeds are stated in README files ("public by construction").
- `verify.rs` must stay `core` + `sha2` only (it is mounted by the host test crate and compiled MMU-off at EL3).
- The skeleton is a separate crate (`boot/rk3588-skeleton`, own `Cargo.lock`); build it with `cargo build --release --features …` from that directory.
- v2 headers keep verifying byte-for-byte as today; a v3 header is never accepted on one signature half.
- OpenSSL ML-DSA signing is pure mode, empty context (`pkeyutl -sign -rawin`), identical to PQC-4a.

## Review Focus

1. A v3 header whose Ed25519 half verifies but whose ML-DSA bytes are tampered must be `SignatureMismatch` — Task 2 `v3_tampered_mldsa_half_rejects`.
2. A v3 header's Ed25519 signature re-wrapped into a v2 header (and a v2 signature placed in a v3 header) must be `SignatureMismatch` — Task 2 `v3_and_v2_signatures_do_not_rewrap`.
3. A `verified-boot` build with no pinned ML-DSA key must refuse v3 (`PqKeyNotPinned`) rather than verify Ed25519 only — Task 2 `v3_without_pinned_pq_key_is_refused`.
4. A `verified-boot-pq` policy must refuse v2 (`ClassicalHeaderRefused`) while plain `verified-boot` still accepts it — Task 2 `require_pq_refuses_v2_but_plain_accepts_both`.
5. The loader must read the image from `hdr_lba + 8` for v3 and `+1` for v0/v2, and the packer must agree — Task 2 `header_len_for_version_table`, Task 5 `test_sign_boot_image.py::test_sdimage_places_v3_image_at_plus_eight_sectors`.

---

### Task 1: `verify.rs` — v3 parse, digest, policy, hybrid verification

**Files:**
- Modify: `boot/rk3588-skeleton/src/verify.rs`
- Test: `tests/kernel_unit_tests.rs` (`skeleton_verify_tests`, line ~37909)

**Interfaces:**
- Consumes: nothing new.
- Produces (all `pub` in `verify.rs`):
  - `HDR_VERSION_HYBRID: u8 = 3`, `FLAG_PQ_SIGNATURE: u8 = 2`, `SIG_DOMAIN_V3: &[u8; 8] = b"NXKL3SIG"`, `ALG_HYBRID_ED25519_MLDSA65: u8 = 3`, `HDR_BYTES_V2: usize = 512`, `HDR_BYTES_V3: usize = 4096`, `MLDSA65_PUBKEY_BYTES: usize = 1952`, `MLDSA65_SIG_BYTES: usize = 3309`
  - `fn header_len_for_version(v: u8) -> Option<usize>`
  - `BootImageError::{ClassicalHeaderRefused, PqKeyNotPinned}` (new variants)
  - `BootImageHeader { …, pub algorithm: u8, pub pq_key_id: u32, pub pq_signature: [u8; 3309] }`
  - `fn parse_header(hdr: &[u8], magic: u32, max_size: u32) -> Result<BootImageHeader, BootImageError>` (slice, not `&[u8; 512]`)
  - `fn signed_digest(h: &BootImageHeader) -> [u8; 32]` (dispatches on `header_version`)
  - `pub struct Policy { pub require_signed: bool, pub require_pq: bool }`
  - `pub struct TrustAnchors<'a> { pub ed25519: &'a [u8; 32], pub mldsa65: Option<&'a [u8; 1952]> }`
  - `pub type Ed25519Verify = fn(&[u8; 32], &[u8; 32], &[u8; 64]) -> bool;`
  - `pub type MlDsa65Verify = fn(&[u8; 1952], &[u8], &[u8; 3309]) -> bool;`
  - `fn verify_image_hybrid(h, image, policy: Policy, anchors: TrustAnchors, ed: Ed25519Verify, mldsa: Option<MlDsa65Verify>) -> Result<(), BootImageError>`
  - `fn verify_image(h, image, require_signed, pubkey, ed)` kept as a wrapper (`require_pq: false`, `mldsa65: None`, `mldsa: None`).

- [ ] **Step 1: Write the failing tests (synthesized v3, no fixture yet)**

Add inside `mod skeleton_verify_tests` (keep the existing tests; update the `use` line):

```rust
    use super::skeleton_verify::{
        header_len_for_version, parse_header, signed_digest, verify_image, verify_image_hybrid,
        BootImageError, Policy, TrustAnchors, ALG_HYBRID_ED25519_MLDSA65, FLAG_PQ_SIGNATURE,
        HDR_BYTES_V2, HDR_BYTES_V3, HDR_VERSION_HYBRID, HDR_VERSION_SIGNED, MLDSA65_SIG_BYTES,
        SIG_DOMAIN_V3,
    };

    /// Build an UNSIGNED v3 header skeleton over `IMAGE` (both signature
    /// fields zero) — enough for parse/digest/policy tests.
    fn v3_header_unsigned() -> Vec<u8> {
        use sha2::{Digest, Sha256};
        let mut h = vec![0u8; HDR_BYTES_V3];
        h[..4].copy_from_slice(&NXKL_MAGIC.to_le_bytes());
        h[4..8].copy_from_slice(&(IMAGE.len() as u32).to_le_bytes());
        h[8] = HDR_VERSION_HYBRID;
        h[9] = 1 | FLAG_PQ_SIGNATURE;
        h[12..16].copy_from_slice(&0xD604u32.to_le_bytes());
        h[16..20].copy_from_slice(&5u32.to_le_bytes());
        h[20..52].copy_from_slice(&Sha256::digest(IMAGE));
        h[116..120].copy_from_slice(&0xF706u32.to_le_bytes());
        h[120] = ALG_HYBRID_ED25519_MLDSA65;
        h
    }

    fn always_true_mldsa(_pk: &[u8; 1952], _msg: &[u8], _sig: &[u8; MLDSA65_SIG_BYTES]) -> bool {
        true
    }

    #[test]
    fn header_len_for_version_table() {
        assert_eq!(header_len_for_version(0), Some(HDR_BYTES_V2));
        assert_eq!(header_len_for_version(2), Some(HDR_BYTES_V2));
        assert_eq!(header_len_for_version(3), Some(HDR_BYTES_V3));
        assert_eq!(header_len_for_version(1), None);
        assert_eq!(header_len_for_version(4), None);
        assert_eq!(HDR_BYTES_V3, 8 * 512);
    }

    #[test]
    fn v3_header_parses_and_digest_is_domain_separated() {
        let h = parse_header(&v3_header_unsigned(), NXKL_MAGIC, MAX_KERNEL).expect("v3 parse");
        assert_eq!(h.header_version, HDR_VERSION_HYBRID);
        assert!(h.signed);
        assert_eq!(h.algorithm, ALG_HYBRID_ED25519_MLDSA65);
        assert_eq!(h.pq_key_id, 0xF706);
        // Explicit reconstruction of the v3 digest: domain ‖ magic ‖ version ‖ alg ‖ key_id ‖ pq_key_id ‖ image_version ‖ image_size ‖ image_sha256
        use sha2::{Digest, Sha256};
        let mut hs = Sha256::new();
        hs.update(SIG_DOMAIN_V3);
        hs.update(NXKL_MAGIC.to_le_bytes());
        hs.update([HDR_VERSION_HYBRID, ALG_HYBRID_ED25519_MLDSA65]);
        hs.update(0xD604u32.to_le_bytes());
        hs.update(0xF706u32.to_le_bytes());
        hs.update(5u32.to_le_bytes());
        hs.update((IMAGE.len() as u32).to_le_bytes());
        hs.update(h.image_sha256);
        assert_eq!(signed_digest(&h)[..], hs.finalize()[..]);
        // and it differs from what the same fields would hash to under v2
        let v2 = parse_header(&fixture_header(), NXKL_MAGIC, MAX_KERNEL).unwrap();
        assert_ne!(signed_digest(&h), signed_digest(&v2));
    }

    #[test]
    fn v3_short_buffer_and_bad_fields_reject() {
        let good = v3_header_unsigned();
        assert_eq!(
            parse_header(&good[..HDR_BYTES_V2], NXKL_MAGIC, MAX_KERNEL).unwrap_err(),
            BootImageError::BadHeader,
            "v3 needs all 4096 bytes"
        );
        for (at, val) in [(9usize, 1u8), (9, 2), (120, 1), (10, 1), (121, 1)] {
            let mut h = good.clone();
            h[at] = val;
            assert_eq!(
                parse_header(&h, NXKL_MAGIC, MAX_KERNEL).unwrap_err(),
                BootImageError::UnsupportedHeader,
                "byte {at} = {val} must be refused"
            );
        }
    }

    #[test]
    fn v3_without_pinned_pq_key_is_refused() {
        let h = parse_header(&v3_header_unsigned(), NXKL_MAGIC, MAX_KERNEL).unwrap();
        let pubk: &[u8; 32] = PUB.try_into().unwrap();
        let anchors = TrustAnchors { ed25519: pubk, mldsa65: None };
        assert_eq!(
            verify_image_hybrid(&h, IMAGE, Policy { require_signed: true, require_pq: false }, anchors, dalek_verify, Some(always_true_mldsa)),
            Err(BootImageError::PqKeyNotPinned)
        );
        // Old wrapper has no PQ anchor at all → same refusal, never Ed25519-only.
        assert_eq!(verify_image(&h, IMAGE, true, pubk, dalek_verify), Err(BootImageError::PqKeyNotPinned));
    }

    #[test]
    fn require_pq_refuses_v2_but_plain_accepts_both() {
        let v2 = parse_header(&fixture_header(), NXKL_MAGIC, MAX_KERNEL).unwrap();
        let pubk: &[u8; 32] = PUB.try_into().unwrap();
        let pq = [0u8; 1952];
        let anchors = TrustAnchors { ed25519: pubk, mldsa65: Some(&pq) };
        assert_eq!(
            verify_image_hybrid(&v2, IMAGE, Policy { require_signed: true, require_pq: true }, anchors, dalek_verify, Some(always_true_mldsa)),
            Err(BootImageError::ClassicalHeaderRefused)
        );
        assert_eq!(
            verify_image_hybrid(&v2, IMAGE, Policy { require_signed: true, require_pq: false }, anchors, dalek_verify, Some(always_true_mldsa)),
            Ok(())
        );
    }
```

- [ ] **Step 2: Run them to watch them fail**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests skeleton_verify_tests 2>&1 | grep -E "^error|^test |test result" | head -30`
Expected: compile error — `header_len_for_version`, `verify_image_hybrid`, `Policy`, `TrustAnchors`, `HDR_VERSION_HYBRID` … not found in `skeleton_verify`.

- [ ] **Step 3: Implement in `verify.rs`**

Replace the module header comment's table with the v2 + v3 tables from the spec §2.1 and add the digest description from §2.2. Then:

```rust
pub const HDR_VERSION_LEGACY: u8 = 0;
pub const HDR_VERSION_SIGNED: u8 = 2;
/// PQC-4b (2026-10-11): hybrid Ed25519 + ML-DSA-65, 4096-byte header.
pub const HDR_VERSION_HYBRID: u8 = 3;
pub const FLAG_SIGNATURE: u8 = 1;
pub const FLAG_PQ_SIGNATURE: u8 = 2;
pub const SIG_DOMAIN: &[u8; 8] = b"NXKL2SIG";
pub const SIG_DOMAIN_V3: &[u8; 8] = b"NXKL3SIG";
/// Same algorithm code as `ota_artifact::ALG_HYBRID_ED25519_MLDSA65`.
pub const ALG_HYBRID_ED25519_MLDSA65: u8 = 3;
pub const HDR_BYTES_V2: usize = 512;
pub const HDR_BYTES_V3: usize = 4096;
pub const MLDSA65_PUBKEY_BYTES: usize = 1952;
pub const MLDSA65_SIG_BYTES: usize = 3309;
const V3_PQ_SIG_AT: usize = 128;

/// The header length is a pure function of `header_version` — the loader
/// reads sector 0, calls this, and only then reads the rest (v3) or the
/// image (v0/v2).  `None` = unknown version: refuse before reading more.
pub fn header_len_for_version(v: u8) -> Option<usize> {
    match v {
        HDR_VERSION_LEGACY | HDR_VERSION_SIGNED => Some(HDR_BYTES_V2),
        HDR_VERSION_HYBRID => Some(HDR_BYTES_V3),
        _ => None,
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BootImageError {
    BadHeader,
    UnsupportedHeader,
    UnsignedNotAllowed,
    HashMismatch,
    SignatureMismatch,
    /// `require_pq` policy (feature `verified-boot-pq`) and the header is
    /// v2: classical-only images are refused.
    ClassicalHeaderRefused,
    /// v3 header but this build has no ML-DSA-65 anchor (or primitive):
    /// fail closed — a v3 is NEVER accepted on its Ed25519 half alone.
    PqKeyNotPinned,
}

#[derive(Debug)]
pub struct BootImageHeader {
    pub image_size: u32,
    pub header_version: u8,
    pub signed: bool,
    pub key_id: u32,
    pub image_version: u32,
    pub image_sha256: [u8; 32],
    pub signature: [u8; 64],
    /// v3 only (0 / 0 / zeros otherwise).
    pub algorithm: u8,
    pub pq_key_id: u32,
    pub pq_signature: [u8; MLDSA65_SIG_BYTES],
}

pub fn parse_header(hdr: &[u8], magic: u32, max_size: u32) -> Result<BootImageHeader, BootImageError> {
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
    let blank = BootImageHeader {
        image_size, header_version, signed: false, key_id: 0, image_version: 0,
        image_sha256: [0u8; 32], signature: [0u8; 64], algorithm: 0, pq_key_id: 0,
        pq_signature: [0u8; MLDSA65_SIG_BYTES],
    };
    match header_version {
        HDR_VERSION_LEGACY => Ok(blank),
        HDR_VERSION_SIGNED => {
            if flags & FLAG_SIGNATURE == 0 {
                return Err(BootImageError::UnsupportedHeader);
            }
            let mut h = blank;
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
            // Both halves present, nothing else; reserved bytes zero; one
            // algorithm.  Anything else is a format we do not know.
            if flags != FLAG_SIGNATURE | FLAG_PQ_SIGNATURE
                || hdr[10] != 0 || hdr[11] != 0
                || hdr[120] != ALG_HYBRID_ED25519_MLDSA65
                || hdr[121..V3_PQ_SIG_AT].iter().any(|&b| b != 0)
            {
                return Err(BootImageError::UnsupportedHeader);
            }
            let mut h = blank;
            h.signed = true;
            h.key_id = read_u32(12);
            h.image_version = read_u32(16);
            h.image_sha256.copy_from_slice(&hdr[20..52]);
            h.signature.copy_from_slice(&hdr[52..116]);
            h.pq_key_id = read_u32(116);
            h.algorithm = hdr[120];
            h.pq_signature.copy_from_slice(&hdr[V3_PQ_SIG_AT..V3_PQ_SIG_AT + MLDSA65_SIG_BYTES]);
            Ok(h)
        }
        _ => Err(BootImageError::UnsupportedHeader),
    }
}

/// v2: SHA-256("NXKL2SIG" ‖ key_id ‖ image_version ‖ image_size ‖ image_sha256).
/// v3: SHA-256("NXKL3SIG" ‖ magic ‖ header_version ‖ algorithm ‖ key_id ‖
///     pq_key_id ‖ image_version ‖ image_size ‖ image_sha256) — the envelope,
///     algorithm and both key ids are inside the digest, so a v3 Ed25519
///     half is not a v2 signature and vice versa (PQC-4a lesson: the OTA
///     manifest hash omitted these and its halves re-wrap).
pub fn signed_digest(h: &BootImageHeader) -> [u8; 32] { … dispatch on h.header_version; v3 needs the magic: store it — add `pub magic: u32` to BootImageHeader (set from read_u32(0)) … }

pub struct Policy { pub require_signed: bool, pub require_pq: bool }
pub struct TrustAnchors<'a> { pub ed25519: &'a [u8; 32], pub mldsa65: Option<&'a [u8; MLDSA65_PUBKEY_BYTES]> }
pub type Ed25519Verify = fn(&[u8; 32], &[u8; 32], &[u8; 64]) -> bool;
pub type MlDsa65Verify = fn(&[u8; MLDSA65_PUBKEY_BYTES], &[u8], &[u8; MLDSA65_SIG_BYTES]) -> bool;

pub fn verify_image_hybrid(h, image, policy, anchors, ed, mldsa) -> Result<(), BootImageError> {
    if !h.signed { return if policy.require_signed { Err(UnsignedNotAllowed) } else { Ok(()) }; }
    if policy.require_pq && h.header_version != HDR_VERSION_HYBRID { return Err(ClassicalHeaderRefused); }
    // Cheap policy checks before the (up to 32 MiB) image hash.
    let pq = if h.header_version == HDR_VERSION_HYBRID {
        match (anchors.mldsa65, mldsa) { (Some(k), Some(f)) => Some((k, f)), _ => return Err(PqKeyNotPinned) }
    } else { None };
    … image length + SHA-256 check → HashMismatch (unchanged) …
    let digest = signed_digest(h);
    if !ed(anchors.ed25519, &digest, &h.signature) { return Err(SignatureMismatch); }
    if let Some((k, f)) = pq { if !f(k, &digest, &h.pq_signature) { return Err(SignatureMismatch); } }
    Ok(())
}

pub fn verify_image(h, image, require_signed, pubkey, ed) -> Result<(), BootImageError> {
    verify_image_hybrid(h, image, Policy { require_signed, require_pq: false }, TrustAnchors { ed25519: pubkey, mldsa65: None }, ed, None)
}
```

(`magic` added to `BootImageHeader` so the v3 digest can include it; the existing test `bad_version[8] = 3` in `malformed_headers_reject` now expects `BadHeader` — the buffer is 512 bytes — update that assertion.)

- [ ] **Step 4: Run the module's tests**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests skeleton_verify_tests 2>&1 | grep -E "^test |test result"`
Expected: all existing + 5 new tests PASS (one existing assertion updated as noted).

- [ ] **Step 5: Ledger line (no commit — Global Constraints)**

---

### Task 2: Fixtures + end-to-end host tests (both halves real)

**Files:**
- Create: `tests/fixtures/bootimage/fixture_boot_mldsa65.pub` (1952 B), `tests/fixtures/bootimage/kernel_signed_v3.bin`, `tests/fixtures/bootimage/README.md`
- Modify: `tools/sign_boot_image.py` (v3 emission + `--verify-blob`), `tests/kernel_unit_tests.rs`

**Interfaces:**
- Consumes: Task 1 API; `sign_ota_manifest.mldsa_keygen / mldsa_sign / mldsa_verify / MLDSA65_SPKI_PREFIX` (import from the sibling module); `pqc_sig::verify_mldsa65` (already mounted in the test crate as `super::pqc_sig`).
- Produces: fixture files; tool CLI `--mldsa-key PEM --pq-key-id 0xF706` and `--verify-blob BLOB --pubkey RAW32 [--mldsa-pubkey RAW1952]`.

- [ ] **Step 1: Extend `sign_boot_image.py`**

Docstring: add the v3 table. Code:

```python
sys.path.insert(0, str(Path(__file__).resolve().parent))
from sign_ota_manifest import mldsa_sign, mldsa_verify, MLDSA65_PK_LEN, MLDSA65_SIG_LEN  # noqa: E402

HDR_VERSION_HYBRID = 3
FLAG_PQ_SIGNATURE = 2
SIG_DOMAIN_V3 = b"NXKL3SIG"
ALG_HYBRID = 3
HDR_BYTES = {2: 512, 3: 4096}

def signed_digest_v3(magic: bytes, key_id, pq_key_id, image_version, image_size, image_sha256) -> bytes:
    h = hashlib.sha256()
    h.update(SIG_DOMAIN_V3); h.update(magic); h.update(bytes([HDR_VERSION_HYBRID, ALG_HYBRID]))
    h.update(struct.pack("<I", key_id)); h.update(struct.pack("<I", pq_key_id))
    h.update(struct.pack("<I", image_version)); h.update(struct.pack("<I", image_size)); h.update(image_sha256)
    return h.digest()

def build_header(kind, image, key, key_id, image_version, mldsa_key=None, pq_key_id=0xF706) -> bytes:
    magic = MAGICS[kind]; image_hash = hashlib.sha256(image).digest()
    if mldsa_key is None:
        digest = signed_digest(key_id, image_version, len(image), image_hash)
        header = magic + struct.pack("<I", len(image)) + struct.pack("BBH", HDR_VERSION_SIGNED, FLAG_SIGNATURE, 0) \
            + struct.pack("<I", key_id) + struct.pack("<I", image_version) + image_hash + key.sign(digest)
        return header.ljust(512, b"\0")
    digest = signed_digest_v3(magic, key_id, pq_key_id, image_version, len(image), image_hash)
    pq_sig = mldsa_sign(Path(mldsa_key), digest)
    assert len(pq_sig) == MLDSA65_SIG_LEN
    header = magic + struct.pack("<I", len(image)) + struct.pack("BBH", HDR_VERSION_HYBRID, FLAG_SIGNATURE | FLAG_PQ_SIGNATURE, 0) \
        + struct.pack("<I", key_id) + struct.pack("<I", image_version) + image_hash + key.sign(digest) \
        + struct.pack("<I", pq_key_id) + bytes([ALG_HYBRID]) + b"\0" * 7 + pq_sig
    assert len(header) == 3437
    return header.ljust(4096, b"\0")

def verify_blob(blob: bytes, pub_raw: bytes, mldsa_pub: bytes | None) -> str:
    version = blob[8]; hlen = HDR_BYTES.get(version)
    if hlen is None: raise SystemExit(f"unsupported header_version {version}")
    hdr, image = blob[:hlen], blob[hlen:]
    magic = hdr[:4]; size, = struct.unpack_from("<I", hdr, 4)
    if size != len(image): raise SystemExit("image_size mismatch")
    key_id, image_version = struct.unpack_from("<II", hdr, 12); image_hash = hdr[20:52]; sig = hdr[52:116]
    if hashlib.sha256(image).digest() != image_hash: raise SystemExit("image_sha256 mismatch")
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    if version == 2: digest = signed_digest(key_id, image_version, size, image_hash)
    else:
        pq_key_id, = struct.unpack_from("<I", hdr, 116)
        if hdr[9] != 3 or hdr[120] != ALG_HYBRID: raise SystemExit("bad v3 flags/algorithm")
        digest = signed_digest_v3(magic, key_id, pq_key_id, image_version, size, image_hash)
    Ed25519PublicKey.from_public_bytes(pub_raw).verify(sig, digest)   # raises InvalidSignature
    if version == 3:
        if mldsa_pub is None: raise SystemExit("v3 blob: --mldsa-pubkey required")
        if not mldsa_verify(mldsa_pub, digest, hdr[128:128 + MLDSA65_SIG_LEN]): raise SystemExit("ML-DSA-65 signature INVALID")
    return f"OK: v{version} {magic!r} image={size} key_id=0x{key_id:04X} image_version={image_version}"
```

CLI: make `--key/--kind/--image-version/--out` not `required`; add `--mldsa-key`, `--pq-key-id` (default 0xF706), `--verify-blob`, `--pubkey`, `--mldsa-pubkey`; `--verify-blob` path prints `verify_blob(...)` and returns 0, otherwise the sign path requires the four args (error otherwise). The sign path prints `public key (build with NEXUSAI_BOOT_PUBKEY=…)` and, for v3, `ML-DSA-65 anchor: build with NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=<raw .pub next to the PEM>`.

- [ ] **Step 2: Generate fixtures (seeded, public by construction)**

```bash
cd /path/to/nexusai-os && T=$(mktemp -d) && \
python3 - <<'EOF' "$T"
import sys, pathlib
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
t = pathlib.Path(sys.argv[1])
k = Ed25519PrivateKey.from_private_bytes(bytes([0x03]*32))   # same key as fixture_boot.pub
(t/"boot.pem").write_bytes(k.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
EOF
python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 --seed $(python3 -c "print('06'*32)") --out "$T/boot_mldsa65.pem" && \
cp "$T/boot_mldsa65.pub" tests/fixtures/bootimage/fixture_boot_mldsa65.pub && \
python3 tools/sign_boot_image.py --key "$T/boot.pem" --mldsa-key "$T/boot_mldsa65.pem" --image tests/fixtures/bootimage/kernel_payload.bin --kind kernel --image-version 5 --out tests/fixtures/bootimage/kernel_signed_v3.bin && \
python3 tools/sign_boot_image.py --verify-blob tests/fixtures/bootimage/kernel_signed_v3.bin --pubkey tests/fixtures/bootimage/fixture_boot.pub --mldsa-pubkey tests/fixtures/bootimage/fixture_boot_mldsa65.pub && \
python3 tools/sign_boot_image.py --verify-blob tests/fixtures/bootimage/kernel_signed.bin --pubkey tests/fixtures/bootimage/fixture_boot.pub && \
ls -l tests/fixtures/bootimage/ && rm -rf "$T"
```

Expected: `OK: v3 b'NXKL' image=96 key_id=0xD604 image_version=5`, `OK: v2 …`, `fixture_boot_mldsa65.pub` 1952 B, `kernel_signed_v3.bin` 4192 B. (Check the `keygen` argument names in `sign_ota_manifest.py` — `--out` / `--seed` spelling — before running; adjust the command, not the tool.)

Write `tests/fixtures/bootimage/README.md`: Ed25519 seed `03…03` (existing), ML-DSA-65 seed `06…06`, "PUBLIC BY CONSTRUCTION — fixtures only, never a trust anchor", regeneration commands above.

- [ ] **Step 3: Write the failing fixture tests**

```rust
    const SIGNED_V3: &[u8] = include_bytes!("fixtures/bootimage/kernel_signed_v3.bin");
    const PUB_MLDSA: &[u8] = include_bytes!("fixtures/bootimage/fixture_boot_mldsa65.pub");

    fn anchors() -> TrustAnchors<'static> {
        TrustAnchors { ed25519: PUB.try_into().unwrap(), mldsa65: Some(PUB_MLDSA.try_into().unwrap()) }
    }
    fn plain() -> Policy { Policy { require_signed: true, require_pq: false } }
    fn real_mldsa(pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool { super::pqc_sig::verify_mldsa65(pk, msg, sig) }

    #[test]
    fn v3_fixture_verifies_with_both_halves() {
        assert_eq!(SIGNED_V3.len(), HDR_BYTES_V3 + IMAGE.len());
        let h = parse_header(&SIGNED_V3[..HDR_BYTES_V3], NXKL_MAGIC, MAX_KERNEL).expect("parse");
        assert_eq!((h.key_id, h.pq_key_id, h.image_version), (0xD604, 0xF706, 5));
        assert_eq!(verify_image_hybrid(&h, IMAGE, plain(), anchors(), dalek_verify, Some(real_mldsa)), Ok(()));
        assert_eq!(verify_image_hybrid(&h, IMAGE, Policy { require_signed: true, require_pq: true }, anchors(), dalek_verify, Some(real_mldsa)), Ok(()));
    }

    #[test]
    fn v3_tampered_mldsa_half_rejects() {
        let mut hdr = SIGNED_V3[..HDR_BYTES_V3].to_vec();
        hdr[128 + 100] ^= 0x01;
        let h = parse_header(&hdr, NXKL_MAGIC, MAX_KERNEL).unwrap();
        assert_eq!(verify_image_hybrid(&h, IMAGE, plain(), anchors(), dalek_verify, Some(real_mldsa)), Err(BootImageError::SignatureMismatch));
        let mut hdr = SIGNED_V3[..HDR_BYTES_V3].to_vec();
        hdr[52 + 7] ^= 0x01;
        let h = parse_header(&hdr, NXKL_MAGIC, MAX_KERNEL).unwrap();
        assert_eq!(verify_image_hybrid(&h, IMAGE, plain(), anchors(), dalek_verify, Some(real_mldsa)), Err(BootImageError::SignatureMismatch));
        let h = parse_header(&SIGNED_V3[..HDR_BYTES_V3], NXKL_MAGIC, MAX_KERNEL).unwrap();
        let mut img = IMAGE.to_vec(); img[3] ^= 0x80;
        assert_eq!(verify_image_hybrid(&h, &img, plain(), anchors(), dalek_verify, Some(real_mldsa)), Err(BootImageError::HashMismatch));
    }

    #[test]
    fn v3_and_v2_signatures_do_not_rewrap() {
        // v3 Ed25519 half moved into a v2 header over the same fields.
        let mut v2 = fixture_header();
        v2[52..116].copy_from_slice(&SIGNED_V3[52..116]);
        let h = parse_header(&v2, NXKL_MAGIC, MAX_KERNEL).unwrap();
        let pubk: &[u8; 32] = PUB.try_into().unwrap();
        assert_eq!(verify_image(&h, IMAGE, true, pubk, dalek_verify), Err(BootImageError::SignatureMismatch));
        // v2 signature placed in the v3 header (ML-DSA half intact).
        let mut v3 = SIGNED_V3[..HDR_BYTES_V3].to_vec();
        v3[52..116].copy_from_slice(&SIGNED_BLOB[52..116]);
        let h = parse_header(&v3, NXKL_MAGIC, MAX_KERNEL).unwrap();
        assert_eq!(verify_image_hybrid(&h, IMAGE, plain(), anchors(), dalek_verify, Some(real_mldsa)), Err(BootImageError::SignatureMismatch));
    }

    #[test]
    fn v3_wrong_pq_anchor_rejects() {
        let h = parse_header(&SIGNED_V3[..HDR_BYTES_V3], NXKL_MAGIC, MAX_KERNEL).unwrap();
        let other: &[u8; 1952] = include_bytes!("fixtures/ota/fixture_mldsa65.pub").try_into().unwrap();
        let a = TrustAnchors { ed25519: PUB.try_into().unwrap(), mldsa65: Some(other) };
        assert_eq!(verify_image_hybrid(&h, IMAGE, plain(), a, dalek_verify, Some(real_mldsa)), Err(BootImageError::SignatureMismatch));
    }
```

- [ ] **Step 4: Run — fail, then pass**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests skeleton_verify_tests 2>&1 | grep -E "^test |test result"`
Expected before fixtures exist: compile error on `include_bytes!`; after Step 2 + Task 1: all PASS (≥ 14 tests in the module).

- [ ] **Step 5: Ledger line**

---

### Task 3: Skeleton — `build.rs`, ML-DSA primitive, 8-sector header, `verified-boot-pq`

**Files:**
- Create: `boot/rk3588-skeleton/build.rs`
- Modify: `boot/rk3588-skeleton/Cargo.toml` (feature `verified-boot-pq = ["verified-boot"]`, dep `ml-dsa = { version = "0.1", default-features = false }`, `build = "build.rs"`), `boot/rk3588-skeleton/Cargo.lock` (resolved), `boot/rk3588-skeleton/src/main.rs`

**Interfaces:**
- Consumes: Task 1 API.
- Produces: env `NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH`; UART lines `verified-boot: kernel signature OK (hybrid)` / `(ed25519)`; error strings `classical header refused (verified-boot-pq)` and `v3 header but no ML-DSA-65 key pinned`.

- [ ] **Step 1: `build.rs`**

```rust
// boot/rk3588-skeleton/build.rs — PQC-4b: embed the optional ML-DSA-65 boot
// anchor.  Without build.rs, `include_bytes!` cannot be conditional on an
// env var; an empty file keeps `verified-boot` builds working (they refuse
// v3 headers at runtime) and `verified-boot-pq` const-asserts the length.
use std::{env, fs, path::PathBuf};
fn main() {
    println!("cargo:rerun-if-env-changed=NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("boot_mldsa65.pub");
    let bytes = match env::var("NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH") {
        Ok(p) if !p.is_empty() => {
            println!("cargo:rerun-if-changed={p}");
            let b = fs::read(&p).unwrap_or_else(|e| panic!("NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH={p}: {e}"));
            assert!(b.len() == 1952, "NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH must be a raw 1952-byte ML-DSA-65 public key, got {} bytes", b.len());
            b
        }
        _ => Vec::new(),
    };
    fs::write(&out, bytes).expect("write boot_mldsa65.pub");
}
```

- [ ] **Step 2: `main.rs` — pinned key, primitive, error strings** (next to the Ed25519 block, all `#[cfg(feature = "verified-boot")]`)

```rust
const BOOT_MLDSA65_PUBKEY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/boot_mldsa65.pub"));
#[cfg(feature = "verified-boot-pq")]
const _: () = assert!(BOOT_MLDSA65_PUBKEY.len() == verify::MLDSA65_PUBKEY_BYTES,
    "verified-boot-pq requires NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=<raw 1952-byte ML-DSA-65 key> at build time");
fn boot_mldsa65_pubkey() -> Option<&'static [u8; verify::MLDSA65_PUBKEY_BYTES]> { BOOT_MLDSA65_PUBKEY.try_into().ok() }
fn mldsa65_verify_impl(pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool {
    use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, VerifyingKey};
    let Ok(enc_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else { return false };
    let Ok(enc_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else { return false };
    let Some(signature) = Signature::<MlDsa65>::decode(enc_sig) else { return false };
    VerifyingKey::<MlDsa65>::decode(enc_pk).verify_with_context(msg, &[], &signature)
}
fn boot_policy() -> verify::Policy { verify::Policy { require_signed: true, require_pq: cfg!(feature = "verified-boot-pq") } }
```
Add the two new arms to `boot_verify_error_str`.

- [ ] **Step 3: `main.rs` — kernel header read** (replace lines ~1277–1296 and the `MAX_KERNEL` const)

```rust
        // PQC-4b: sector 0 says how long the header is (v0/v2 = 1 sector,
        // v3 = 8).  Unknown versions halt here, before any further read.
        let mut hdr = [0u8; verify::HDR_BYTES_V3];
        if let Err(e) = sd.read_block(hdr_lba, &mut hdr[..512]) { … halt }
        let hdr_len = match verify::header_len_for_version(hdr[8]) {
            Some(n) => n,
            None => { uart::puts("sdmmc: unsupported kernel header version "); uart::put_hex(hdr[8] as u32); halt(); }
        };
        let hdr_sectors = (hdr_len / 512) as u64;
        let mut s = 1u64;
        while s < hdr_sectors {
            let at = (s as usize) * 512;
            if let Err(e) = sd.read_block(hdr_lba + s, &mut hdr[at..at + 512]) { … halt }
            s += 1;
        }
        let max_kernel: u32 = (bootctl::SLOT_CAPACITY_BYTES as u32) - hdr_len as u32;
        … magic/ksize checks use max_kernel …
        … image read: sd.read_blocks_to(hdr_lba + hdr_sectors + done as u64, …) …
        … verified-boot: verify::parse_header(&hdr[..hdr_len], MAGIC, max_kernel) and
           verify::verify_image_hybrid(&parsed, image, boot_policy(),
               verify::TrustAnchors { ed25519: &boot_pubkey(), mldsa65: boot_mldsa65_pubkey() },
               ed25519_verify_impl, Some(mldsa65_verify_impl))
           → on Ok print "verified-boot: kernel signature OK (hybrid)\n" when parsed.header_version == 3 else "(ed25519)".
```
`sd.read_block` takes `&mut [u8]`? — check `sdmmc.rs`; if it takes `&mut [u8; 512]`, read into a local `[u8; 512]` and copy. Keep the `MAX_KERNEL` comment (OTA-7) and extend it with the v3 note. BL31 path (lines ~1530–1600): same pattern with `BL31_HDR_LBA`, data at `BL31_HDR_LBA + hdr_sectors`, cap `MAX_BL31`.

- [ ] **Step 4: Build the skeleton three ways**

```bash
cd /path/to/nexusai-os/boot/rk3588-skeleton && \
cargo build --release --features boot-kernel,bl31-boot 2>&1 | tail -2 && \
NEXUSAI_BOOT_PUBKEY=$(python3 -c "print(open('../../tests/fixtures/bootimage/fixture_boot.pub','rb').read().hex())") \
cargo build --release --features boot-kernel,bl31-boot,verified-boot 2>&1 | tail -2 && \
NEXUSAI_BOOT_PUBKEY=$(python3 -c "print(open('../../tests/fixtures/bootimage/fixture_boot.pub','rb').read().hex())") \
NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=$PWD/../../tests/fixtures/bootimage/fixture_boot_mldsa65.pub \
cargo build --release --features boot-kernel,bl31-boot,verified-boot,verified-boot-pq 2>&1 | tail -2 && \
ls -l target/aarch64-unknown-none/release/rk3588-skeleton && \
NEXUSAI_BOOT_PUBKEY=$(python3 -c "print(open('../../tests/fixtures/bootimage/fixture_boot.pub','rb').read().hex())") \
cargo build --release --features boot-kernel,verified-boot,verified-boot-pq 2>&1 | grep -E "requires NEXUSAI_BOOT_MLDSA65" | head -1
```
Expected: three `Finished` lines; binary well under 4 MiB; the last build FAILS with the const-assert message (no key). Record size in the ledger. Note `cargo build` may need `--offline` is NOT required — the registry cache has ml-dsa 0.1.1; if resolution tries the network and fails, use `cargo update -p ml-dsa --offline` once and ledger it.

- [ ] **Step 5: Ledger line**

---

### Task 4: Packer + Makefile wiring

**Files:**
- Modify: `tools/rk3588_make_sdimage.py`, `Makefile` (four skeleton build recipes near lines 5020/5081/5185/5312 + `SKELETON_WDT` block ~5113)

- [ ] **Step 1: `rk3588_make_sdimage.py --signed` honours the header length**

```python
HDR_BYTES_BY_VERSION = {2: 512, 3: 4096}   # keep in sync with verify.rs header_len_for_version

def _split_signed(blob: bytes, what: str) -> tuple[bytes, bytes]:
    if len(blob) < 512:
        raise SystemExit(f"ERROR: signed {what} blob must be header + image")
    hlen = HDR_BYTES_BY_VERSION.get(blob[8])
    if hlen is None:
        raise SystemExit(f"ERROR: signed {what} blob has unsupported header_version {blob[8]} (expected 2 or 3)")
    if len(blob) <= hlen:
        raise SystemExit(f"ERROR: signed {what} blob must be header({hlen}) + image")
    return blob[:hlen], blob[hlen:]
```
Use it for the kernel and BL31; replace every `+ 512` in the guards and the `total` computation with the actual header length (`kern_hlen`, `bl31_hlen`, 512 for unsigned); `_MAX_BL31 = BL31_BYTE_OFF - 4096` (conservative for both). Update the module docstring table (header = 1 or 8 sectors).

- [ ] **Step 2: Makefile**

```make
# PQC-4b (2026-10-11): verified boot on the skeleton.  0 = off (lab default),
# 1 = Ed25519 v2 + hybrid v3 accepted (NEXUSAI_BOOT_PUBKEY required, ML-DSA key
# optional), pq = v3 only (both keys required).  Keys are pinned at build time:
# NEXUSAI_BOOT_PUBKEY=<64 hex>, NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=<raw 1952 B>.
SKELETON_VERIFIED_BOOT ?= 0
SKEL_VB_ARGS := $(if $(filter 1,$(SKELETON_VERIFIED_BOOT)),--features verified-boot,)$(if $(filter pq,$(SKELETON_VERIFIED_BOOT)),--features verified-boot$(comma)verified-boot-pq,)
```
(check how the Makefile spells a literal comma — `comma := ,` may already exist) and append `$(SKEL_VB_ARGS)` after `$(SKEL_WDT_ARGS)` on the four recipes.

- [ ] **Step 3: Verify**

Run: `cd /path/to/nexusai-os && make -n skeleton-orangepi-5b SKELETON_VERIFIED_BOOT=pq | grep -o "cargo build.*"` → Expected: `--features boot-kernel --features verified-boot,verified-boot-pq` present. Then `python3 tools/rk3588_make_sdimage.py --signed boot/rk3588-skeleton/target/aarch64-unknown-none/release/rk3588-skeleton tests/fixtures/bootimage/kernel_signed_v3.bin /tmp/claude-501/…/scratchpad/v3.img` → Expected: exit 0; `python3 - <<EOF` reading the image at byte `8*1024*1024` shows `NXKL`, byte 8 == 3, and bytes at `8 MiB + 4096` equal `kernel_payload.bin[:16]`.

- [ ] **Step 4: Ledger line**

---

### Task 5: Python tests for the tool and packer

**Files:**
- Create: `tests/python/test_sign_boot_image.py` (HOST_ONLY, pytest)
- Modify: `tests/python/run_python_tests.sh` (add to `HOST_ONLY_TESTS`)

- [ ] **Step 1: Write the tests**

```python
"""HOST_ONLY pytest for tools/sign_boot_image.py (v2 + PQC-4b v3) and the
--signed path of tools/rk3588_make_sdimage.py."""
import pathlib, struct, subprocess, sys, hashlib
import pytest
REPO = pathlib.Path(__file__).resolve().parents[2]
FIX = REPO / "tests/fixtures/bootimage"
TOOL = REPO / "tools/sign_boot_image.py"
PACK = REPO / "tools/rk3588_make_sdimage.py"

def run(*a):
    return subprocess.run([sys.executable, *map(str, a)], capture_output=True, text=True)

def test_verify_blob_accepts_v2_and_v3_fixtures():
    r = run(TOOL, "--verify-blob", FIX/"kernel_signed.bin", "--pubkey", FIX/"fixture_boot.pub")
    assert r.returncode == 0 and r.stdout.startswith("OK: v2"), r.stderr
    r = run(TOOL, "--verify-blob", FIX/"kernel_signed_v3.bin", "--pubkey", FIX/"fixture_boot.pub", "--mldsa-pubkey", FIX/"fixture_boot_mldsa65.pub")
    assert r.returncode == 0 and r.stdout.startswith("OK: v3"), r.stderr

def test_verify_blob_v3_needs_mldsa_pubkey_and_rejects_tamper(tmp_path):
    r = run(TOOL, "--verify-blob", FIX/"kernel_signed_v3.bin", "--pubkey", FIX/"fixture_boot.pub")
    assert r.returncode != 0 and "mldsa-pubkey" in (r.stderr + r.stdout)
    b = bytearray((FIX/"kernel_signed_v3.bin").read_bytes()); b[128+50] ^= 1
    (tmp_path/"t.bin").write_bytes(b)
    r = run(TOOL, "--verify-blob", tmp_path/"t.bin", "--pubkey", FIX/"fixture_boot.pub", "--mldsa-pubkey", FIX/"fixture_boot_mldsa65.pub")
    assert r.returncode != 0 and "ML-DSA" in (r.stderr + r.stdout)

def test_v3_header_layout():
    b = (FIX/"kernel_signed_v3.bin").read_bytes()
    assert b[:4] == b"NXKL" and b[8] == 3 and b[9] == 3 and b[120] == 3
    assert struct.unpack_from("<I", b, 4)[0] == len(b) - 4096
    assert struct.unpack_from("<I", b, 116)[0] == 0xF706
    assert b[121:128] == b"\0"*7 and b[3437:4096] == b"\0"*(4096-3437)
    assert hashlib.sha256(b[4096:]).digest() == b[20:52]

def test_sdimage_places_v3_image_at_plus_eight_sectors(tmp_path):
    skel = tmp_path/"skel.bin"; skel.write_bytes(b"\x7fSKEL" + b"\0"*1020)
    out = tmp_path/"out.img"
    r = run(PACK, "--signed", skel, FIX/"kernel_signed_v3.bin", out)
    assert r.returncode == 0, r.stderr
    img = out.read_bytes(); K = 8*1024*1024
    assert img[K:K+4] == b"NXKL" and img[K+8] == 3
    assert img[K+4096:K+4096+96] == (FIX/"kernel_payload.bin").read_bytes()
    r = run(PACK, "--signed", skel, FIX/"kernel_signed.bin", out)
    assert r.returncode == 0 and out.read_bytes()[K+512:K+512+96] == (FIX/"kernel_payload.bin").read_bytes()

def test_sdimage_rejects_unknown_signed_header_version(tmp_path):
    skel = tmp_path/"skel.bin"; skel.write_bytes(b"\0"*1024)
    bad = bytearray((FIX/"kernel_signed.bin").read_bytes()); bad[8] = 4
    (tmp_path/"bad.bin").write_bytes(bad)
    r = run(PACK, "--signed", skel, tmp_path/"bad.bin", tmp_path/"o.img")
    assert r.returncode != 0 and "header_version" in r.stderr
```

- [ ] **Step 2: Run** — `python3 -m pytest -q tests/python/test_sign_boot_image.py` → Expected: 5 passed. Also `python3 -m pytest -q tests/python/test_rk3588_sdimage.py` still passes.

- [ ] **Step 3: Ledger line**

---

### Task 6: Docs, compliance, full verification

**Files:** `docs/rfcs/0002-hardware-rot-verified-ota.md` (Phase 2 addendum "v3 hybrid header — PQC-4b"), `docs/deployment/VERIFIED_BOOT_PER_BOARD.md` (Common requirements: env vars, `SKELETON_VERIFIED_BOOT`, lab-only / board-verification pending; 5B section one line), `docs/deployment/AB_PARTITION_LAYOUT.md` (row 16384: "1-sector v2 or 8-sector v3 header"), `docs/architecture/persisted-formats.md` (entry 5: boot image header v0/v2/v3 + N-1 + digest domain separation), `docs/security/KEY_ROLES.md` (row "compile-time pinned — skeleton: Ed25519 `NEXUSAI_BOOT_PUBKEY`, ML-DSA-65 `NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH`"), `docs/compliance/CRYPTO_MODULE_STATEMENT.md` (§2.1 row 13 uses + "boot header v3"; §8 phase 4 row: 4b done 2026-10-11 lab-only), `docs/compliance/risks.yaml` R-035 notes + current_controls entry (no re-score), `docs/compliance/UCF_CONTROLS.yaml` CR-007 notes, `SECURITY.md` (Secure Boot bullet), `AGENTS.md` (the PQC paragraph: boot header hybrid since 4b; config/pins/manifests still classical).

- [ ] **Step 1: Apply the edits**, then `python3 tools/compliance/ucf_export.py --emit && python3 tools/compliance/ucf_export.py --check && python3 tests/python/test_ucf_export.py && python3 tools/docs/doc_truth.py --check && python3 tools/ci/check_tree_hygiene.py` → all OK.

- [ ] **Step 2: Full verification (fresh)**

```bash
cd /path/to/nexusai-os && cargo fmt --check && (cd boot/rk3588-skeleton && cargo fmt --check) && \
cargo check --locked --target aarch64-unknown-none && cargo check --locked --target aarch64-unknown-none --no-default-features && \
cargo clippy --locked --target host-tuple --tests -- -D clippy::correctness && \
cargo test --locked --target host-tuple --tests --no-fail-fast 2>&1 | grep -E "^test result|FAILED" && \
python3 -m pytest -q tests/python/test_sign_boot_image.py tests/python/test_rk3588_sdimage.py && \
(cd boot/rk3588-skeleton && cargo clippy --release --features boot-kernel,bl31-boot,verified-boot,verified-boot-pq -- -D clippy::correctness) && \
make test-flash-tools 2>&1 | tail -1
```
Expected: all green (the skeleton clippy needs the two env vars as in Task 3 Step 4).

- [ ] **Step 3: Ledger line; final fresh-reviewer pass per executing-plans.**

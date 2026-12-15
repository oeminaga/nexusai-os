# PQC-4b — Hybrid Ed25519 + ML-DSA-65 verified-boot header (v3) — design

**Date:** 2026-10-11  **Status:** approved for planning (autonomous continuation of PQC-4a)
**Scope:** the RK3588 first-stage skeleton's signed image header
(`boot/rk3588-skeleton/src/verify.rs`, RFC 0002 Phase 2 "v2") gains a
post-quantum hybrid successor ("v3") with envelope/algorithm domain
separation, the signing tool emits it, the SD-image packer places it, host
tests prove it, and the skeleton verifies it MMU-off at EL3.
**Out of scope:** signed config (`NXSC`), pin / revocation files
(`ZTPN` / `ZTRV`), policy manifests, attestation quotes (PQC-4c/4d); the
OTA `NXOTAMF1` refusal policy flip; a key ceremony for the ML-DSA root;
on-board (silicon) verification — the lab board is not reachable from this
session, so the skeleton side ships **board-verification pending**.

## 1. Problem

PQC-4a left verified boot as a single 64-byte Ed25519 signature in a
512-byte header. A forge-later adversary (NIST IR 8547: classical
signatures disallowed 2035) who recovers the boot signing key can sign an
arbitrary kernel for every fielded board; the boot chain is the one place
a forged signature cannot be revoked by a later update because it runs
before the kernel. PQC-4a also showed the cost of a signed digest that does
not name its envelope: its Ed25519 half re-wraps between formats. The boot
header must not repeat that.

## 2. Design

### 2.1 Header v3 (4096 bytes = 8 sectors)

The first 52 bytes keep the v2 layout so legacy tooling that only reads
magic/size keeps working and the loader can decide the header length from
one sector.

| offset | size | field |
|---|---|---|
| 0 | 4 | magic (`NXKL` kernel / `BL31` bl31 — unchanged) |
| 4 | 4 | image_size (bytes following the header) |
| 8 | 1 | header_version = **3** |
| 9 | 1 | flags: bit0 = signature present, **bit1 = pq signature present** (both must be set) |
| 10 | 2 | reserved (zero) |
| 12 | 4 | key_id (Ed25519 slot id; fixture / lab use 0xD604) |
| 16 | 4 | image_version |
| 20 | 32 | image_sha256 |
| 52 | 64 | Ed25519 signature |
| 116 | 4 | pq_key_id (ML-DSA-65 anchor id; lab 0xF706) |
| 120 | 1 | algorithm = 3 (`hybrid-ed25519-mldsa65`, same code as OTA) |
| 121 | 7 | reserved (zero) |
| 128 | 3309 | ML-DSA-65 signature |
| 3437 | 659 | zero padding to 4096 |

Header length is derived from `header_version`: 0 and 2 → 512 bytes
(image at `hdr_lba + 1`), 3 → 4096 bytes (image at `hdr_lba + 8`). No
length field is added: the version IS the length, and a version the
skeleton does not know is `UnsupportedHeader` before any further read.

### 2.2 Signed digest with domain separation

```
v3 digest = SHA-256("NXKL3SIG" ‖ magic_LE ‖ header_version(1) ‖ algorithm(1)
                    ‖ key_id_LE ‖ pq_key_id_LE ‖ image_version_LE
                    ‖ image_size_LE ‖ image_sha256)
```

Both signatures cover this 32-byte digest: Ed25519 directly (as v2 does
over its own `NXKL2SIG` digest), ML-DSA-65 in pure mode with the empty
context (`openssl pkeyutl -sign -rawin`, identical to OTA so
`pqc_sig::verify_mldsa65` is reused unchanged). The digest names the
envelope (`NXKL3SIG`, header_version), the algorithm and both key ids, so:

- a v3 Ed25519 half is not a valid v2 signature (different domain string
  and field set) and a v2 signature is not a valid v3 half — no re-wrap in
  either direction;
- the ML-DSA half cannot be moved under a different key id or algorithm
  code without invalidating the Ed25519 half and vice versa;
- an OTA manifest-hash signature (`NXOTAMF2`) cannot be presented as a boot
  signature: the digest constructions share no prefix.

### 2.3 Verification policy (skeleton)

| build | v0 legacy | v2 (Ed25519) | v3 (hybrid) |
|---|---|---|---|
| no `verified-boot` | accept (size/magic only) | accept, unverified | accept, unverified |
| `verified-boot` (today) | reject | verify Ed25519 | verify **both** halves if an ML-DSA key is pinned, else reject (`PqKeyNotPinned`) |
| `verified-boot-pq` (new) | reject | reject (`ClassicalHeaderRefused`) | verify both halves (ML-DSA key mandatory, compile-checked) |

A v3 header is never accepted on one half. There is no "Ed25519-only v3"
path, so a build without a pinned ML-DSA key fails closed on v3 instead
of silently degrading. `verified-boot-pq` is the boot-chain equivalent of
the OTA MF1-refusal flip and ships now so the policy is a feature flip,
not a format change.

Pinned keys: `NEXUSAI_BOOT_PUBKEY` (64 hex, unchanged) and new
`NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH` (path to the raw 1952-byte key). A new
`boot/rk3588-skeleton/build.rs` copies the file into `OUT_DIR` (empty file
when unset), emits `cargo:rerun-if-env-changed`, and the skeleton
`include_bytes!`s it; `verified-boot-pq` const-asserts the length is 1952.

### 2.4 Skeleton load path

For both the kernel slot and BL31: read sector 0 → `parse_header_v3_probe`
returns the header length → read the remaining 7 sectors for v3 → image
read starts at `hdr_lba + header_sectors`. Size caps become
`SLOT_CAPACITY_BYTES - header_len` (kernel) and `MAX_BL31` with data at
`BL31_HDR_LBA + header_sectors`. The ML-DSA primitive is injected as a
function pointer exactly like Ed25519 (`verify.rs` stays `core` + `sha2`),
implemented in `main.rs` with the `ml-dsa` crate
(`default-features = false`: the verify path is alloc-free; `signing`,
`pkcs8` and the debug `String` are the only `alloc` users).

MMU-off / `+strict-align` / 1 MiB stack risks: ML-DSA-65 verification
expands the key and signature into `u32` arrays (~70 KiB peak stack in
RustCrypto's implementation) and Keccak uses `u64` state words — all
naturally aligned; the encoded key/signature are read as `&[u8]`. Decoding
and verifying ~60 KB more code at EL3 with caches off costs tens of ms,
which is negligible next to the 32 MiB image hash. These are expectations,
not measurements: the first board boot of a `verified-boot-pq` skeleton
must confirm no alignment abort and report the timing; until then the
feature is documented as lab-only.

### 2.5 Tooling

- `tools/sign_boot_image.py`: `--mldsa-key PEM [--pq-key-id 0xF706]`
  emits a v3 4096-byte header; without it the tool emits v2 unchanged.
  ML-DSA signing via OpenSSL ≥ 3.5 (`pkeyutl -sign -rawin`), the same
  helper pattern as `sign_ota_manifest.py`. Adds `verify --image BLOB
  --pubkey RAW32 [--mldsa-pubkey RAW1952]` so operators can check a blob
  without a board.
- `tools/rk3588_make_sdimage.py --signed`: detects the header length from
  byte 8 (2 → 512, 3 → 4096), applies it to the slot-capacity and BL31
  guards, and rejects any other version.
- Makefile: `SKELETON_VERIFIED_BOOT ?= 0 | 1 | pq` → `SKEL_VB_ARGS`
  (`--features verified-boot` / `verified-boot,verified-boot-pq`) on the
  four skeleton build recipes; documented in VERIFIED_BOOT_PER_BOARD.md.
- OTA: the doorbell is byte-agnostic (writes the blob verbatim from the
  slot header LBA), so an OTA payload simply becomes
  `4096-byte v3 header + kernel`; no kernel change.

### 2.6 Fixtures and tests

Fixtures (public by construction, seeds in the README):
`tests/fixtures/bootimage/fixture_boot_mldsa65.pub` (1952 B, seed
`06…06`), `kernel_signed_v3.bin` (4096 + `kernel_payload.bin`), signed
with the existing `fixture_boot` Ed25519 key.

Host tests (`skeleton_verify_tests`, mounting the real `verify.rs`, ML-DSA
via `pqc_sig::verify_mldsa65`, Ed25519 via dalek):

1. v3 fixture parses; both halves verify; `header_len == 4096`.
2. Tampered ML-DSA byte → `SignatureMismatch`; tampered Ed25519 byte →
   `SignatureMismatch`; tampered image byte → `HashMismatch`.
3. v3 under `verified-boot` without a pinned ML-DSA key → `PqKeyNotPinned`.
4. v2 fixture under `require_pq` → `ClassicalHeaderRefused`; v3 under
   plain `require_signed` with key → Ok (N-1).
5. Domain separation: a v2 header rebuilt from the v3 fields with the v3
   Ed25519 signature → `SignatureMismatch`; a v3 header carrying a v2
   signature → `SignatureMismatch`.
6. flags without bit1, algorithm ≠ 3, nonzero reserved bytes →
   `UnsupportedHeader`; header_version 4 → `UnsupportedHeader`;
   `header_len_for_version` table.
7. Python: `tests/python/test_sign_boot_image.py` — v2 and v3 round trip
   through the tool's own `verify`, and `rk3588_make_sdimage.py --signed`
   places a v3 blob with the image at `+8` sectors.

Skeleton builds (cross, no board): `cargo build --release --features
boot-kernel,verified-boot` and `…,verified-boot,verified-boot-pq` with the
fixture keys; binary size and `.bss` reported in the ledger.

### 2.7 Documents

RFC 0002 (Phase 2 addendum: v3), `docs/deployment/VERIFIED_BOOT_PER_BOARD.md`
(common requirements + 5B section: env vars, feature, lab-only until
board-verified), `docs/deployment/AB_PARTITION_LAYOUT.md` (8-sector
header), `docs/architecture/persisted-formats.md` (new entry 5: boot image
header v0/v2/v3, N-1 rule), `docs/security/KEY_ROLES.md` (compile-time
pinned boot keys row), `CRYPTO_MODULE_STATEMENT.md` §8 phase 4b done,
`risks.yaml` R-035 notes (no re-score: OTA MF1 and 4c/4d still open),
UCF CR-007, SECURITY.md, AGENTS.md, HANDBOOK.md untouched (RAG budget).

## 3. Alternatives considered

- **Keep 512-byte header, append the ML-DSA signature after the image.**
  Rejected: the signature would sit at a variable offset derived from an
  unauthenticated size field, the doorbell readback digest and
  `image_sha256` would have to exclude a tail, and every slot-capacity
  guard would need a second term.
- **Carry the ML-DSA public key in the header, pin only its hash.** Saves
  nothing in the skeleton (the hash check needs code anyway), adds 1952
  bytes to every image and a second failure mode. The skeleton already pins
  the Ed25519 key verbatim; pin the ML-DSA key verbatim too.
- **ML-DSA context string for domain separation instead of the digest
  prefix.** Would need a second verify entry point and OpenSSL
  `-pkeyopt context-string`; the digest prefix already separates every
  envelope and keeps one verifier for OTA and boot.

## 4. Risks

- Alignment / stack at EL3 are unmeasured (see 2.4) — lab-only feature,
  board-verification pending; fail mode is a halt with a UART message,
  never a silent accept.
- `ml-dsa` 0.1 is pre-1.0; the skeleton gets its own Cargo.lock entry
  pinned to the same 0.1.1 the kernel uses (SOUP row already exists).
- Skeleton binary growth must stay under the 4 MiB `_MAX_SKEL` guard
  (today ~100 KB).

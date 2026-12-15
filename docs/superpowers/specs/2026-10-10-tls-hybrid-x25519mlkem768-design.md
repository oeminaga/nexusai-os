# TLS 1.3 Hybrid Key Agreement `X25519MLKEM768` — PQC phase 3

Date: 2026-10-10
Status: draft for review. Implementation proceeds in the working tree
(nothing committed) under the operator's "continue" after PQC phases 1–2;
every design choice below is reversible and listed for review.
Scope: the in-kernel TLS 1.3 server (`src/kernel/tls.rs`, shared by the
HTTPS/FHIR 8443, gRPC 50051, MLLP 2575, DICOM 11112 and IEEE 11073
listeners) and the outbound client (`src/kernel/tls_client.rs`, used by
`https_client`, `grpc_client` and `miot`). Out of scope: signatures
(phase 4), HPKE/ECH KEMs (no ML-KEM HPKE KEM is standardised yet),
P-384/x448, HelloRetryRequest for the hybrid, CMVP modules.

## Problem (evidence-backed)

`docs/compliance/CRYPTO_MODULE_STATEMENT.md` §8 and risk R-035: every TLS
key agreement is classical X25519 (P-256 only after HelloRetryRequest on
the client). NIST IR 8547 deprecates it in 2030 and disallows it in 2035,
exempting hybrids; RFC 10024 (2026-08) standardises `X25519MLKEM768`
(NamedGroup 0x11EC) and OpenSSL ≥ 3.5, browsers and CDNs negotiate it by
default. Today (HEAD b0390f7, verified 2026-10-10):

- Server `handle_client_hello` (`tls.rs:1013-1053`) walks all key_share
  entries, skips 0x11EC silently, takes the first X25519 share (32 B) and
  otherwise sends fatal `handshake_failure` (`:1083-1086`). A client that
  offers only the hybrid (`openssl s_client -groups X25519MLKEM768`) fails.
  Everything after the walk is tied to 32 bytes (`:1135-1143`, `:1182-1186`,
  `derive_handshake_keys(&[u8; 32])` at `:1268`); `hkdf_extract` already
  takes an IKM slice (`ssh_crypto.rs:147`).
- Server first flight is queued whole into `tx_buf: [u8; 4096]` before any
  drain; with the hybrid it is 1,744 B with the Ed25519 fixture cert
  (402 + cert DER today, 1,490 + cert DER with the hybrid), so it fits. But
  `send_record` silently drops a record that does not fit and
  `send_encrypted_handshake` silently truncates one (`tls.rs:1897-1920`)
  — a wire-corrupting failure mode rather than a closed session.
- gRPC listener pops ≤ 2,048 B per poll and calls `process_record` directly
  (`grpc.rs:733-759`); a partial record is discarded. A ≈1.5 KB hybrid
  ClientHello split across two TCP segments never completes. OpenSSL 3.5+
  clients already send that ClientHello today. The other four listeners use
  `feed_data`, which reassembles.
- Client offers supported_groups GREASE/X25519/P-256 and one real
  key_share (`tls_client.rs:1917-1993`); `shared_secret: [u8; 32]` (`:324`)
  doubles as handshake-secret storage (`:1775`, `:1783`) and the P-256 path
  `copy_from_slice`s into it (`:1079`); `process_server_hello` reads the
  key_share group bytes before checking the extension length (`:950`,
  remote panic → reset); neither side performs the RFC 8446 §7.4.2 X25519
  all-zero check; the client's audit label hard-codes `tls13:x25519:`.
- `tests/tls_client_certverify.rs:308-327` pins the exact supported_groups
  and key_share bytes; `tests/real_modules.rs` mounts the real `tls.rs`
  but its `device_identity` stub returns `None`, so no server handshake
  test exists.

## Wire format (RFC 10024, normative)

| Item | Bytes | Layout |
|---|---|---|
| NamedGroup | 2 | `0x11EC` (4588) |
| Client key_share | 1216 | ML-KEM-768 encapsulation key (1184) ‖ X25519 public key (32) |
| Server key_share | 1120 | ML-KEM-768 ciphertext (1088) ‖ X25519 public key (32) |
| Shared secret (HKDF IKM) | 64 | ML-KEM shared secret (32) ‖ X25519 shared secret (32) |

Mandatory checks: server performs the FIPS 203 §7.2 encapsulation-key
check and aborts with `illegal_parameter` on failure; client checks the
ciphertext length (`illegal_parameter`); both perform the X25519 all-zero
check (`illegal_parameter`); any other decapsulation failure is
`internal_error`.

## Design

### 1. `src/kernel/tls_pqc.rs` — pure hybrid KEM module (new)

Leaf module (alloc + `ml-kem` + `x25519-dalek` + `zeroize` only; no
`crate::` imports) so both host crates mount it and the fuzz crate can.
Randomness is **supplied by the caller**: the module uses ml-kem's
`deterministic` feature (`generate_deterministic(d, z)`,
`encapsulate_deterministic(m)`), which is exactly what the crate's
randomized API does after drawing `d`, `z`, `m` from its RNG. The kernel
draws them from `rng::getrandom` (the ChaCha20 DRBG that already feeds the
X25519 ephemerals). This avoids a `rand_core` adapter (not a direct
dependency today) and makes every host test repeatable.

```rust
pub const NAMED_GROUP_X25519MLKEM768: u16 = 0x11EC;
pub const CLIENT_SHARE_LEN: usize = 1216;  // EK_LEN 1184 + 32
pub const SERVER_SHARE_LEN: usize = 1120;  // CT_LEN 1088 + 32
pub const SECRET_LEN: usize = 64;

pub enum PqcError { BadLength, InvalidEncapsulationKey, NonContributory, DecapsulationFailed }
impl PqcError { pub fn alert(&self) -> u8 }   // 47 illegal_parameter / 80 internal_error

/// FIPS 203 §7.2 "encapsulation key check": ByteEncode12(ByteDecode12(ek)) == ek.
/// ml-kem 0.2.3 `from_bytes` cannot fail and reduces mod q, so this is a
/// re-encode-and-compare on the first 1152 bytes.
pub fn ek_check(ek: &[u8; 1184]) -> bool;

/// Server side: validate the client share, encapsulate with coins `m`,
/// X25519 with ephemeral `x_secret`, build ct‖pk and ss_pq‖ss_x.
pub fn server_respond(client_share: &[u8], m: &[u8; 32], x_secret: &[u8; 32])
    -> Result<ServerResponse, PqcError>;
pub struct ServerResponse { pub share: [u8; 1120], pub secret: Zeroizing<[u8; 64]> }

/// Client side: keygen from coins (d, z) + X25519 secret; share = ek‖pk.
pub struct ClientKem { dk: DecapsulationKey<MlKem768Params>, x_secret: [u8; 32], share: [u8; 1216] }
impl ClientKem {
    pub fn generate(d: &[u8; 32], z: &[u8; 32], x_secret: &[u8; 32]) -> Self;
    pub fn share(&self) -> &[u8; 1216];
    pub fn finish(self, server_share: &[u8]) -> Result<Zeroizing<[u8; 64]>, PqcError>;
}
```

`ClientKem` zeroizes `x_secret` on drop; `DecapsulationKey` zeroizes via
ml-kem's `zeroize` feature. The X25519 part reuses `x25519_dalek::StaticSecret`
(clamping is the crate's) and `SharedSecret::was_contributory()`.

### 2. `tls_hello_ext::select_key_share` — pure, strict key_share parser

```rust
pub struct KeyShareSel<'a> { pub group: u16, pub key: &'a [u8] }
/// Parses a key_share extension body (client_shares vector). Structure must
/// tile exactly (decode_error otherwise). Returns the preferred usable share:
/// 0x11EC with a 1216-byte key if present, else 0x001D with 32 bytes, else None.
/// A share of a known group with a wrong length is `Err(BadShareLength)` →
/// illegal_parameter (RFC 8446 §4.2.8), not silently skipped.
pub fn select_key_share(body: &[u8]) -> Result<Option<KeyShareSel<'_>>, HelloExtError>;
```

`tls.rs` replaces its inline walk with this function. Unknown groups
(GREASE, P-256, future) are skipped. Duplicate known groups →
`illegal_parameter`. The fuzz target `fuzz/fuzz_targets/tls_hello_ext.rs`
gains a call so the parser stays fuzzed.

### 3. Server (`tls.rs`)

- After `parse_extensions`, call `select_key_share`. `Err` → the alert the
  error maps to; `None` → `handshake_failure` (as today).
- Hybrid branch (`#[cfg(feature = "tls-pqc")]`): draw `m` and the X25519
  ephemeral from `rng::getrandom`; `tls_pqc::server_respond`; `Err` → its
  alert (`illegal_parameter` / `internal_error`), before any ServerHello
  byte is written. Build ServerHello key_share with group 0x11EC, length
  1120. `derive_handshake_keys(&[u8])` takes a slice; IKM is the 64-byte
  secret (zeroized after use).
- X25519 branch: unchanged except the `was_contributory()` check
  (`illegal_parameter`) and `server_secret_bytes` zeroized.
- Record `negotiated_group: u16` in the session (const-initialisable `0`),
  exposed by `negotiated_group() -> Option<u16>` like `negotiated_alpn()`.
- Fail closed on transmit overflow: `send_record` / `send_encrypted_handshake`
  / `send_alert` / `send_app_data` that cannot fit the whole record set
  `state = TlsState::Error` and write nothing (today: silent drop or
  truncated ciphertext). The listeners already tear down `Error` sessions.
- No HelloRetryRequest: the server answers whichever usable share the
  client sent; OpenSSL and browsers send both the hybrid and X25519 shares.

### 4. gRPC listener (`grpc.rs`)

`process_tls_data` calls `tls.feed_data(data)` instead of looping
`process_record`, and the poll drains the TCP ring in 512-byte pops like
`https.rs:548-558` until empty, so a ClientHello (hybrid or not) split
across segments or polls is reassembled. Behaviour for complete records is
unchanged.

### 5. Client (`tls_client.rs`)

- New field `pq: Option<Box<tls_pqc::ClientKem>>` (≈2.5 KB boxed; the
  session lives on the caller's stack). `refresh_client_key_share` for
  X25519 also generates the ML-KEM key (d, z from `rng::getrandom`) when
  the feature is on; HRR to P-256 drops it.
- ClientHello: supported_groups = GREASE, 0x11EC, X25519, P-256 (list_len
  computed, not hard-coded); key_share = GREASE dummy, hybrid share (1216),
  X25519 share (32) — Chrome's order. After HRR to P-256 only the P-256
  share is sent, as today. ClientHello grows from ≈ 332 + N to ≈ 1554 + N
  bytes (two TCP segments; `TCP_TX_CAP` 4096 and `send_all` cover it).
- `process_server_hello`: bounds-check the key_share extension before
  indexing (fixes the remote panic); accept group 0x11EC with
  `kl == 1120` → `pq.finish(share)`; wrong length → send
  `illegal_parameter` and `Error`; decapsulation failure → `internal_error`;
  the selected group must be one we offered a share for in the latest
  ClientHello (else `illegal_parameter`). X25519 branch gains the
  all-zero check.
- Key schedule: `shared_secret` becomes `[u8; 64]` plus `shared_secret_len`
  (32 or 64); `derive_handshake_keys` feeds the full IKM to
  `hkdf_extract` and stores `hs_secret` in a dedicated `hs_secret: [u8; 32]`
  field instead of overwriting `shared_secret`. The `private_key_bytes` /
  `public_key_bytes` reuse for traffic secrets stays (documented), and
  `pq` is dropped (zeroized) in the same block that zeroizes the rest.
- Audit label: `tls13:x25519mlkem768:` / `tls13:x25519:` / `tls13:p256:`
  from the negotiated group (fixing the P-256 mislabel).

### 6. Feature flag and dependencies

`Cargo.toml`: `tls-pqc = ["dep:ml-kem"]` in `default`, with
`ml-kem = { version = "0.2", default-features = false, features = ["zeroize", "deterministic"], optional = true }`.
`ssh-pqc` (phase 1) already pulls the same crates, so the lockfile does not
change. With `--no-default-features` the hybrid code is compiled out and
both sides behave exactly as today. Kill switch: build without `tls-pqc`.
Clippy correctness gate and `cargo deny` (all-features graph since phase 2)
cover the new crate use.

### 7. Observability and compliance

- Server: `negotiated_group()` accessor (used by tests; listeners may log
  it later). Client: audit label carries the group.
- `CRYPTO_MODULE_STATEMENT.md` §8 row 3 → Done with evidence; R-035
  `current_controls` gains the TLS hybrid and residual is re-scored;
  UCF CR-007 notes updated; SOUP rows already exist (phase 2).

## Validation matrix

| Condition | Side | Response |
|---|---|---|
| key_share body does not tile / truncated | server | `decode_error` (50) |
| known group with wrong key length, duplicate known group | server | `illegal_parameter` (47) |
| no usable share | server | `handshake_failure` (40) (unchanged) |
| FIPS 203 §7.2 check fails | server | `illegal_parameter` (47) |
| X25519 all-zero output | both | `illegal_parameter` (47) |
| server share length ≠ 1120 for 0x11EC | client | `illegal_parameter` (47) |
| server selects a group we did not share | client | `illegal_parameter` (47) |
| decapsulation error | client | `internal_error` (80) |
| record does not fit `tx_buf` | server | session `Error`, nothing written |

## Testing

Host (run with `cargo test --locked --target <host> --tests`):

1. `tls_pqc` in `tests/kernel_unit_tests.rs`: deterministic round trip
   (client share → server_respond → client finish ⇒ equal 64-byte secrets;
   ML-KEM half first); `ek_check` accepts a generated key and rejects a
   coefficient ≥ q and the all-`0xFF` key; wrong share lengths; tampered
   ciphertext still "succeeds" by implicit rejection but secrets differ;
   all-zero X25519 peer → `NonContributory`.
2. `select_key_share` in `tests/kernel_unit_tests.rs` next to the existing
   `tls_hello_ext_tests`: hybrid preferred over X25519 regardless of order;
   X25519 only; GREASE/P-256 skipped; wrong-length hybrid → error; bad
   tiling → `Truncated`; duplicate → error; fuzz target extended.
3. Server handshake in `tests/real_modules.rs` (real HKDF, real
   `tls.rs`): the `device_identity` stub gains a fixed Ed25519 identity; a
   hand-built ClientHello carrying a hybrid share + X25519 share is fed via
   `feed_data`; assert ServerHello selects 0x11EC with a 1120-byte share,
   decapsulate on the test side and recompute the server handshake
   traffic key through the same HKDF functions — it must equal the key the
   session derived (new `#[doc(hidden)] pub fn test_handshake_write_key()`
   accessor, same precedent as `test_build_client_hello`); X25519-only
   ClientHello still negotiates X25519; hybrid share with an invalid
   encapsulation key → alert 47 and no ServerHello; tx overflow → `Error`.
4. Client in `tests/tls_client_certverify.rs`: update the pinned
   supported_groups / key_share assertions to the new shape; new test
   injects a fake ServerHello built with `tls_pqc::server_respond` against
   the client's own share and asserts the state advances; wrong ciphertext
   length → `illegal_parameter` alert in `drain_tx()`; a 2-byte key_share
   extension no longer panics.

QEMU / end-to-end:

5. `tools/medical_test_env/run_e2e.sh` (`make test-medical-e2e`): two new
   `openssl s_client` probes per listener (8443, 2575, 11112, 11073):
   `-groups X25519MLKEM768` must complete and print
   `Negotiated TLS1.3 group: X25519MLKEM768`; `-groups X25519` must still
   complete. Host OpenSSL is 3.6.2.
6. Outbound (stretch, reported honestly if it does not land): a QEMU
   scenario with a host `openssl s_server -groups X25519MLKEM768 -trace`
   that the kernel's client reaches; the trace must show the client's
   Finished after a 0x11EC ServerHello.

## Rollout, risk, rollback

- Risk: a 1.5 KB ClientHello from our client against third-party servers
  is what every browser sends today; the GREASE-ECH outer hello doubles the
  share under real ECH (≈3.2 KB), still within every limit here.
- Risk: ML-KEM encapsulation uses ≈10–15 KB of stack; listeners and the
  client run on core 0's 4 MiB boot stack or 1 MiB worker stacks.
- Rollback: build without `tls-pqc`; no on-disk format or key material
  changes.

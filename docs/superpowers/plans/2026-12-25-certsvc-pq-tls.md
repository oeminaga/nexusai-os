# Post-quantum TLS on the certsvc board listener

**Goal:** a default device build completes `cert sync` against `certsvc`.

**Architecture:** the default TLS provider moves from ring to aws-lc-rs, which
has X25519MLKEM768 and ML-DSA-65. The board listener gets an ML-DSA-65
certificate, which devices pin. The device code does not change.

**Spec:** `docs/superpowers/specs/2026-12-25-nxmdm-2-design.md` (sections 2, 9
and step 1 of 12). The other steps get their own plans.

## Global constraints

- The device is not weakened: no change under `src/`.
- Exactly one TLS provider per build; the ring-free build has neither ring nor
  aws-lc-rs in its normal dependency graph.
- certsvc is hosted only; the Apache-2.0 exception in `deny.toml` says so.
- TLS 1.3 only on the board listener. Migration devices (classical) still connect.

## Review focus

1. Listener started with an old P-256 certificate: default devices cannot
   connect, so start-up says it plainly (task 2).
2. Ring-free build: the board listener refuses to start, with the reason (task 2).
3. A private key in the format `openssl genpkey` writes by default (task 3).
4. Classical migration devices after the change (task 2).
5. A revoked board is still refused in the handshake (task 3, existing step 7).

## Tasks

- [x] **1. Provider.** `Cargo.toml` (`tls-aws-lc` replaces `tls-ring`; sqlx uses
  the process default in both builds; rcgen on aws-lc-rs), `src/tls.rs`,
  `deny.toml`, `scripts/ring-free-check.sh`.
  Check: `cargo test --lib`; `scripts/ring-free-check.sh`;
  `scripts/supply-chain.sh`.
- [x] **2. Listener.** `src/board_api.rs`: `BoardApi::new` returns
  `BoardApiError::NoPostQuantum` when the provider lacks X25519MLKEM768, and
  logs `event=board_listener_classical_certificate` for a leaf that is not
  ML-DSA-65. Unit tests there: a client offering only X25519MLKEM768 and
  ML-DSA-65 completes a mutual handshake; a classical X25519 client also gets
  the key exchange; the leaf check tells the two kinds apart.
- [x] **3. End to end.** `tools/cert_e2e/`: ML-DSA-65 service leaf, probes on
  Python's OpenSSL instead of the system curl; `cert_sync.py` oversize limit.
  Check: `make test-cert-sync` in a default build.
- [x] **4. Documents.** certsvc README, `CRYPTO_MODULE_STATEMENT.md`,
  `PRODUCTION_READINESS.md`, `docs/architecture/cert-sync.md`, AGENTS.md.
  Then `make test-certsvc` and one review of the whole change.

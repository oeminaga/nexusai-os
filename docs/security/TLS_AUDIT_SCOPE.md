# External TLS and crypto audit - scope and auditor package

Prepared 2026-12-12 for release gate blocker 1
(`docs/PRODUCTION_READINESS.md`).  Result goes in
[`TLS_EXTERNAL_AUDIT.md`](TLS_EXTERNAL_AUDIT.md).  Controls: SOC 2 CC7.1,
ISO 27001 A.8.29, IEC 81001-5-1 5.7.5 (security testing), FDA premarket
cybersecurity guidance section V.C (third-party testing).

## Why an audit

NexusAI OS implements TLS 1.3 itself (no OpenSSL, no rustls) in a `no_std`
AArch64 kernel.  The primitives come from reviewed RustCrypto / dalek
crates; the protocol code, the record layer, the state machines, the
hybrid post-quantum integration and the X.509 path validation are our own.
That code is what the audit is for.

## Target

- Repository commit: fixed when the audit is booked (record it in
  `TLS_EXTERNAL_AUDIT.md`; fixes land on a branch the auditor re-tests).
- Product: the NexusAI OS kernel, deployed on RK3588 boards and testable
  under QEMU `virt` without hardware.
- Deployment posture: medical / clinical-adjacent devices handling PHI;
  threat model `SECURITY.md` and `docs/compliance/THREAT_MODEL.md`.

## In scope (core, about 10,000 lines)

| Area | Files | What to look at |
|---|---|---|
| TLS 1.3 server | `src/kernel/tls.rs` | handshake state machine, key schedule, record layer, alerts, mTLS client authentication, ECH acceptance |
| TLS 1.3 client | `src/kernel/tls_client.rs` | outbound HTTPS/gRPC/cloud mounts: state machine, CertificateVerify, server authentication decision |
| Hybrid key exchange | `src/kernel/tls_pqc.rs` | X25519MLKEM768 share encoding, length checks, shared-secret combination |
| Post-quantum signatures | `src/kernel/pqc_sig.rs` | ML-DSA-65 CertificateVerify identities, context and message construction |
| HPKE / ECH | `src/kernel/hpke.rs`, `src/kernel/ech.rs` | HPKE ML-KEM-768 mode, ECH config and inner ClientHello handling |
| Certificate validation | `src/kernel/x509_chain.rs`, `src/kernel/server_pin.rs` | chain building to a pinned anchor, name constraints, basicConstraints/pathLen, key usage, SAN matching, validity, pin precedence (`decide_server_auth`) |
| Randomness | `src/kernel/rng/` (`mod.rs`, `drbg.rs`, `health.rs`, `jitter.rs`, `policy.rs`), `src/drivers/trng_rk3588.rs` | DRBG seeding and reseeding, SP 800-90B-style health tests, fail-closed behaviour, the `getrandom` hooks in `src/main.rs` |

Questions we most want answered:
1. Can a network peer reach a panic, out-of-bounds index or unbounded
   allocation?  The kernel aborts on panic, so each one is a remote DoS.
2. Can any handshake message be skipped, repeated or reordered so that
   authentication (CertificateVerify, Finished, client certificate) is not
   enforced?
3. Is every secret comparison constant time, and are keys zeroized?
4. Is the hybrid combination and the ML-DSA-65 usage correct against the
   current IETF drafts and FIPS 203 / 204?
5. Does the chain validator accept anything RFC 5280 says to refuse?

## Optional scope (quote separately)

| Area | Files |
|---|---|
| SSH server, hybrid `mlkem768x25519-sha256` + `ssh-mldsa-65` | `src/kernel/ssh.rs`, `src/kernel/sshd.rs`, vendored `third_party/sunset` (NexusAI patch hunks marked `// NexusAI patch:`) |
| Medical listeners over mTLS | `src/kernel/fhir.rs` (8443), `mllpd.rs` (2575), `dicom_scp.rs` (11112), `ieee11073d.rs` (11073) |
| Zero-trust client policy from the trust bundle | `src/kernel/zt_policy.rs`, `zt_bundle.rs`, `crates/nxcert-bundle/` |

## Out of scope

The RustCrypto / dalek primitives themselves (audited upstream), physical
access and side channels other than timing (`SECURITY.md`), the
certificate service `server/certsvc/` (host software, separate audit),
OTA and verified boot (separate review).

## Known limitations (tell the auditor up front)

- No certificate revocation checking (no OCSP/CRL) in `x509_chain.rs`. The
  only revocation input is an operator deny list of certificate hashes
  (`server-pin revoke-cert`, `server_pin.rs`, 2026-12-12); the device
  fetches no revocation data.
- No CA bundle by design: outbound trust is a per-host pin or a configured
  anchor; strict mode is the boot default.
- Classical algorithms only in an explicit migration build
  (`NEXUSAI_ALLOW_CLASSICAL=1`); the default build refuses them.
- Not FIPS 140-3 validated (`docs/compliance/CRYPTO_MODULE_STATEMENT.md` section 3).
- Board-level evidence is incomplete; QEMU is the reference test target.

## Auditor package

Build and run (macOS or arm64 Linux, Rust pinned by `rust-toolchain.toml`):

```bash
make deps-macos            # or install qemu-system-aarch64 + Python 3
make run                   # boots the kernel under QEMU, console on the terminal
make test-medical-e2e      # mTLS e2e to the four medical listeners from host clients
make test-sshd-pqc         # hybrid SSH key exchange with OpenSSH >= 9.9
cargo test --locked --target "$(rustc -vV | sed -n 's/host: //p')" \
    --test x509_chain_tests --test tls_client_certverify --test real_modules
cd fuzz && cargo fuzz run tls_hello_ext     # also x509_cert_info, cert_bundle
```

Documents to read first: `SECURITY.md`, `docs/compliance/THREAT_MODEL.md`,
`docs/compliance/CRYPTO_MODULE_STATEMENT.md`,
`docs/security/OUTBOUND_TLS_SERVER_AUTH.md`,
`docs/security/ZERO_TRUST_USAGE.md`, `docs/security/KEY_ROLES.md`.

## Deliverables we ask for

- A report with every finding rated (critical / high / medium / low /
  info), its location and a reproduction.
- A re-test of our fixes against a named commit.
- A final letter or summary we may publish, stating scope, commit and
  outcome.

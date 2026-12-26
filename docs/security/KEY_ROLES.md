# Key roles, device identity and signed configuration

Status: implemented by the KEYS workstream (2026-09-29 gap review
[security-crypto-trust-02/-v01/-03/-04/-v04/-11/-12/-15/-16],
[platform-boot-time-power-16]). Plan:
`docs/superpowers/plans/2026-09-29-gap-keys-identity.md`.

## 1. Trusted-key registry (`src/kernel/security.rs`, contract C-KEYROLES)

Every slot answers only lookups that name its role. Slots ship all-zero
(fail closed), are provisioned during boot and the registry is locked
before services start (`keyroles` shows `key-registry locked=yes`).

| Slot | Role | Alg | Material | Dev/test source | Production source |
|---|---|---|---|---|---|
| 0xD604 | ota-verify | Ed25519 | public | `NEXUSAI_OTA_TRUSTED_PUBKEY` | OTP ceremony (ROT) |
| 0xE705 | ota-verify | ECDSA-P256 | public | — | OTP ceremony (ROT) |
| 0xF706 | ota-verify | ML-DSA-65 (FIPS 204, 1952-byte anchor) | public | `NEXUSAI_OTA_TRUSTED_MLDSA65_PUBKEY_PATH` (raw key file) | OTP ceremony (ROT) — PQC-4a, post-quantum half of `NXOTAMF2` |
| — (compile-time, RK3588 skeleton) | boot-verify | Ed25519 + ML-DSA-65 (v3 header, PQC-4b) | public | `NEXUSAI_BOOT_PUBKEY` (64 hex) + `NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH` (raw 1952 B) at skeleton build | OTP ceremony (ROT) — pinned verbatim in the first-stage binary, not in the kernel registry |
| 0xA501 (+0xB502/0xC503 legacy) | ota-state-hmac | HMAC-SHA256 | secret | derived from FS seed | same |

Default policy since 2026-12-03: OTA accepts only `NXOTAMF2`, so both the
0xD604 and 0xF706 anchors must be provisioned. `NEXUSAI_OTA_ALLOW_CLASSICAL=1`
is an explicit N-1 migration override, not an automatic fallback. RK3588
skeleton image recipes default to `SKELETON_VERIFIED_BOOT=pq` and require both
boot signing inputs; `=1` permits v2/v3 migration and `=0` explicitly disables
verification. Hybrid boot remains lab-only and board-unverified.
| 0xD605 | pin-manifest-verify | Ed25519 | public | `NEXUSAI_PIN_VERIFY_PUBKEY` | OTP ceremony (ROT) |
| 0xF707 | pin-manifest-verify | ML-DSA-65 | public | `NEXUSAI_PIN_MLDSA65_PUBKEY_PATH` (raw key) | OTP ceremony (ROT) |
| 0xF708 | config-verify | ML-DSA-65 | public | `NEXUSAI_CONF_MLDSA65_PUBKEY_PATH` (raw key) | OTP ceremony (ROT) |
| 0xF709 | miot-ca-verify | ML-DSA-65 | public | `NEXUSAI_MIOT_MLDSA65_PUBKEY_PATH` (raw key) | OTP ceremony (ROT); reserved for a future MIoT v2 |
| 0xF70A | net-policy-verify | ML-DSA-65 | public | `NEXUSAI_NETPOLICY_MLDSA65_PUBKEY_PATH` (raw key) | OTP ceremony (ROT) |
| 0xF70B | sandbox-manifest-verify | ML-DSA-65 | public | `NEXUSAI_SANDBOX_MLDSA65_PUBKEY_PATH` (raw key) | OTP ceremony (ROT) |
| 0xF70C | ssh-admin-pubkey | ML-DSA-65 | public | `NEXUSAI_SSH_ADMIN_MLDSA65_PUBKEY_PATH` (raw key) | provisioning |
| 0xD606 | ssh-admin-pubkey | Ed25519 | public | `NEXUSAI_SSH_ADMIN_PUBKEY` | migration-only provisioning |
| 0xD607 | config-verify | Ed25519 | public | `NEXUSAI_CONF_VERIFY_PUBKEY` | OTP ceremony (ROT) |
| 0xD609, 0xF70D | management-verify | Ed25519 + ML-DSA-65 | public | `NEXUSAI_MGMT_VERIFY_PUBKEY`, `NEXUSAI_MGMT_MLDSA65_PUBKEY_PATH` (raw key) | per site; private halves stay with the site |
| 0xD60A, 0xF70E | management-verify-next | Ed25519 + ML-DSA-65 | public | `NEXUSAI_MGMT_NEXT_PUBKEY`, `NEXUSAI_MGMT_NEXT_MLDSA65_PUBKEY_PATH` (raw key) | same; the next pair during a key change |
| 0xD608 | miot-ca-verify | Ed25519 | public | `NEXUSAI_MIOT_CA_PUBKEY` | migration-only provisioning |
| 0xA510 | ssh-policy-hmac | HMAC-SHA256 | secret | derived from FS seed | same |
| — | tls-server-identity | ML-DSA-65 (Ed25519 / P-256 migration only) | **private** | `NEXUSAI_TLS_KEY_PEM_PATH` + `NEXUSAI_TLS_CERT_PEM_PATH` | `tools/provision_device.py` bundle; hardware sealing: ROT |

The TLS server identity is not in the registry: `src/kernel/device_identity.rs`
holds it and only returns signatures. Without it every TLS listener refuses
handshakes (`tls-identity: not-provisioned` at boot, `servers diagnose`).

## 2. SSH identity

Host key: `ssh_host_key` / `NEXUSAI_SSH_HOST_KEY_PATH` (PKCS#8 ML-DSA-65 by
default; OpenSSH Ed25519 only in a migration build) > HKDF-derived ML-DSA-65
from the provisioned FS seed > ephemeral ML-DSA-65 (WARNING). The boot log
prints `sshd: host key SHA256:<fp> source=<provisioned|seed-derived|ephemeral>`.
User authentication requires the `ssh-mldsa-65` key in slot 0xF70C. The legacy
`ssh auth add <hex>` + `ssh auth save` list is migration-only; v1 files are refused.
Console password: ≥ 15 characters, stored only as a keyed verifier.

## 3. Signed configuration (contract C-SIGNEDCONF)

`/etc/agentic/server-pins.conf` and `/etc/zt_cert_scopes.bin` are applied only
with a valid detached `<file>.sig` (NXSC record, `src/kernel/signed_conf_format.rs`)
signed by the pin-manifest key; `strict off` is refused while HIPAA mode is on.
Sign hybrid v2 with `python3 tools/sign_config.py sign --key K.pem --mldsa-key PQ.pem --file F --device-path /etc/... --role pin-manifest`; provision the raw ML-DSA public key at 0xF707. `--allow-classical` is required for legacy v1.
Management profiles (`/var/nxmdm/incoming/profile.conf`) use the same record with
role `management` and the management key alone: the current pair or the next one,
never Ed25519 of one with ML-DSA-65 of the other (`docs/development/mdm.md`).
`/etc/agentic/hipaa-mode-override` is honoured only by `DEV_FEATURE=dev-config-overrides`
builds. Anti-rollback floors are per boot; persisting them needs the ROT
monotonic counter. No `peer-pins.conf` loader exists in the kernel; any future
loader must use `signed_conf::load_verified`.

## 4. Not consumed

`ca_cert_pem` / `CA_CERT_PEM` is embedded if set but not read (the build
warns). Inbound mTLS trust is the signed pin manifest (up to 128 pins);
CA-anchored client-chain validation needs trusted time (TIME) and is planned
with the hardware root of trust (ROT).
Since 2026-12-01 (feature `cert-bundle`) an NXCB v2 trust bundle that carries
client policy replaces the pin manifest as the grantor of mTLS clients; the
legacy pins and scopes are then ignored (`ZERO_TRUST_USAGE.md`).

## 5. Rotation duty — slot 0xD604 disclosure (2026-09-29)

Before KEYS-5/KEYS-6 the TLS server placed the 32 bytes of slot 0xD604 in the
certificate it sent to every client and used the same bytes as its
CertificateVerify signing seed; the pin-manifest verifier and the SSH policy
HMAC key were the same bytes too.

- **Any device or environment where 0xD604 held a secret** (for example the
  medical e2e harness before KEYS-6, which set `NEXUSAI_OTA_TRUSTED_PUBKEY` to
  the device seed S, or any build that did the same) must treat that value as
  publicly disclosed:
  1. retire it as a TLS identity; issue a new identity key + certificate and
     remove the old certificate from every client trust store;
  2. generate a new pin-manifest signing key, set `NEXUSAI_PIN_VERIFY_PUBKEY`,
     re-sign `zt_client_pins.bin`, `zt_client_revoked.bin`, `zt_cert_scopes.bin`
     and `server-pins.conf`, and bump their counters;
  3. if the same 32 bytes were ever the seed of an OTA signing key, rotate the
     OTA signing key, re-sign pending manifests and provision the new public
     key into 0xD604 (the OTA role only);
  4. re-save SSH policy (`ssh_acl.bin` v2 files are refused after upgrade) and
     authorized keys (`ssh auth save`);
  5. record the rotation in the anomaly log (COMPLY workstream) and the key
     ceremony record (`docs/compliance/KEY_CEREMONY.md` §7).
- **Devices where 0xD604 held only the committed public test fixture**
  (`tests/fixtures/ota/fixture_ed.pub`, e.g. `make test-ota-delivery` images)
  disclosed nothing secret, but their TLS CertificateVerify was forgeable by
  anyone; such images must never have been deployed and need no key rotation.

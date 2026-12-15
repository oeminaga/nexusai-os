# Production Gate Checklist

This document enumerates every remaining gate between the current code and a
production release that `make verify-production-readiness` will accept.  All
mechanical (code-level) gates pass as of 2026-05-09.  The five remaining
gates are **operator actions** — they cannot be closed by automation.
Gate 6 (EFS2 format v6 rollout rule, 2026-11-27) is a release-engineering
sign-off the script does not check.

Scope note (reviewed against the tree 2026-12-13): the paragraph above is the
2026-05-09 state. This checklist covers only the audit and provisioning
gates (blockers 1 and 2 of [`docs/PRODUCTION_READINESS.md`](../PRODUCTION_READINESS.md))
and the EFS2 rule. That file is the release-gate source of truth; its status
is "Blocked - not production-ready" and it lists further blockers (3 to 15)
that this checklist does not cover. The gate script
(`scripts/production-readiness-checks.sh`) also raises blockers that are not
listed here: a self-signed device certificate, no generated SBOM, no passing
CI evidence for the release commit, and missing board evidence for the
platform safety checks. Per-device procedure:
[`docs/deployment/FACTORY_PROVISIONING.md`](../deployment/FACTORY_PROVISIONING.md).

Run the gate yourself any time:

```sh
make verify-production-readiness
```

Expected output once every blocker is closed (the pass count is an example
from 2026-05-09 and changes as checks are added):

```
== Production Readiness Summary ==
Passed: 51
Warnings: 0
Failures: 0
Release blockers: 0
STATUS: READY for production release.
```

---

## 1. External TLS audit evidence

**Marker:** `BLOCKER: missing passing external TLS audit evidence at docs/security/TLS_EXTERNAL_AUDIT.md`

**What to do**

1. Engage a qualified external security firm to audit the TLS implementation
   (`src/kernel/tls.rs`, `src/kernel/tls_client.rs`, `src/kernel/server_pin.rs`,
   `src/kernel/x509_spki.rs`). The current file list, questions and auditor
   package are in [`TLS_AUDIT_SCOPE.md`](TLS_AUDIT_SCOPE.md) (2026-12-12); it
   adds `tls_pqc.rs`, `pqc_sig.rs`, `hpke.rs`, `ech.rs`, `x509_chain.rs` and
   the RNG.
2. Have the audit cover at minimum:
   - TLS 1.3 record-layer correctness, replay protection, version downgrade
   - Cipher-suite negotiation (the server offers CHACHA20-POLY1305 only; the
     outbound client also offers AES-GCM)
   - Server certificate pinning and chain validation under strict mode
   - Client mTLS path: cert verification, scope policy, peer-binding
   - HKDF key schedule, the X25519MLKEM768 hybrid key agreement and the
     ML-DSA-65 signature path (default); Ed25519 / ECDSA-P-256 exist only in
     a `NEXUSAI_ALLOW_CLASSICAL=1` migration build
3. Receive a written audit report concluding **PASS** (no critical findings
   open).
4. Record the result in `docs/security/TLS_EXTERNAL_AUDIT.md`. The gate
   passes this blocker only when that file's status line reads `Passed`,
   `Complete` or `Accepted`.

**Why it cannot be automated:** the gate exists to ensure an *independent*
human reviewer signs off on cryptographic correctness — the kernel itself
cannot vouch for its own audit.

---

## 2. FDE provisioning seed strategy

**Marker:** `BLOCKER: production images need fs_key_persistence_strategy=provisioned-hmac with manufacturing-time seed injection`

**What to do**

1. Generate a per-device 256-bit random seed at manufacturing time.
2. Inject it into the provisioning blob consumed by
   `kernel::branding::FS_KEY_PROVISIONING_SEED` (see
   [tools/stage_nexusai_fs_image.py](../../tools/stage_nexusai_fs_image.py)
   for the staging tool that mirrors the kernel's HKDF-SHA256 derivation).
3. Update `branding.yaml`:
   ```yaml
   fs_key_persistence_strategy: provisioned-hmac
   ```
4. Rebuild the image: `make build` will pick up the new strategy and
   embed the seed.

**Why it cannot be automated:** every device needs a unique seed, and the
seed must be generated in a controlled environment outside the source
repo.  Committing seeds to git would make every device equivalent.

---

## 3. Device-specific TLS server certificate

**Marker:** `BLOCKER: tls_cert_pem is empty; production must not use fallback/self-signed TLS identity`

**What to do**

Algorithm note (2026-12-13): [`KEY_ROLES.md`](KEY_ROLES.md) lists the TLS
server identity as ML-DSA-65, with Ed25519 / P-256 for migration builds
(`NEXUSAI_ALLOW_CLASSICAL=1`) only. The P-256 commands below and the P-256
leaf that `tools/provision_device.py` writes are the classical form.

1. Generate a TLS certificate signing request (CSR) for the device:
   ```sh
   openssl req -new -newkey ec:<(openssl ecparam -name prime256v1) \
       -nodes -keyout dev.key -out dev.csr \
       -subj "/CN=<device-fqdn>"
   ```
2. Submit the CSR to your operational CA (internal or commercial).
3. Point `branding.yaml` at the issued certificate file (the field is a
   PATH, embedded at build time), or pass it per device without editing
   branding: `NEXUSAI_TLS_CERT_PEM_PATH=provisioning/<serial>/tls_cert.pem`.
   The kernel verifies at boot that the certificate's public key matches
   `tls_key_pem` and prints `tls-identity: ready scheme=...`; with no identity
   every TLS listener refuses handshakes (there is no fallback certificate).
4. Verify the matching key is also embedded (gate #4 below).

**Why it cannot be automated:** PKI requires a CA the kernel doesn't
control.  Any cert the build itself could generate would be self-signed
and indistinguishable from a development image.

---

## 4. Device-specific TLS private key

**Marker:** `BLOCKER: tls_key_pem is empty; production must use a device-specific TLS key`

**What to do**

1. The `dev.key` produced in #3 is the corresponding private key.
2. Point `tls_key_pem` in `branding.yaml` at the key FILE (like
   `tls_cert_pem`, the field is a path that `build.rs` embeds at build time;
   it is not inline PEM), or pass it per device without editing branding:
   `NEXUSAI_TLS_KEY_PEM_PATH=provisioning/<serial>/tls_key.pem`. Encrypted
   keys are refused.
3. Protect the key file and the built image — the key is compiled into the
   image.  Use a per-device key path (or the `NEXUSAI_*` overrides) if you
   ship more than one device from the same build host.

**Why it cannot be automated:** each device must have a *distinct* key.
Sharing a key across the fleet defeats the purpose of pinning + mTLS.

---

## Recommended: use `tools/provision_device.py`

Gates 2–5 are all closed in a single command per device by
[`tools/provision_device.py`](../../tools/provision_device.py).  The tool
handles three CA flows and writes a complete bundle (TLS cert+key, SSH
host key, FDE seed, manifest) to a per-device output directory, with
`branding.yaml` rewritten to point at the generated paths.

### Single-step manufacturer-CA flow (recommended)

For closed fleets where you operate an internal CA:

```sh
make provision \
    SERIAL=DEV-0001 \
    HOSTNAME=device.example.com \
    CA_CERT=manufacturing/ca.crt \
    CA_KEY=manufacturing/ca.key
make verify-production-readiness
```

This produces `provisioning/DEV-0001/` containing:
- `tls_cert.pem`, `tls_key.pem` — device leaf cert signed by your CA, P-256.
- `ca_cert.pem` — copy of your CA cert. The kernel does not consume
  `ca_cert_pem` (embedded if set, the build warns; `KEY_ROLES.md` section 4).
- `ssh_host_ed25519`, `ssh_host_ed25519.pub` — Ed25519 SSH host key.
- `fs_key_seed.bin` — 32-byte CSPRNG FDE seed.
- `manifest.json` — SHA-256 fingerprints of all of the above + metadata.

`branding.yaml` is rewritten in place so the next `cargo build` picks
up the per-device material.

### External-CA two-step flow

When a commercial CA must sign each cert:

```sh
make provision-csr  SERIAL=DEV-0001 HOSTNAME=device.example.com
# ... submit provisioning/DEV-0001/tls.csr to your CA ...
make provision-merge SERIAL=DEV-0001 SIGNED_CERT=path/to/signed.pem
make verify-production-readiness
```

The tool generates the private key + CSR + SSH host key + FDE seed in
step 1; step 2 splices the externally-signed cert in and updates
`branding.yaml`.

### Bench / staging (NOT for production)

```sh
make provision SERIAL=DEV-DEV01 HOSTNAME=dev01.local
```

Without `CA_CERT` / `CA_KEY` the tool falls back to **self-signed**
identity and prints a loud warning.  The production-readiness gate
**will still fail** the audit blocker (#1), but the cert/key/host-key/
seed blockers (#2–#5) will pass — useful for developer images.

### Subcommands the Makefile wraps

| Make target          | Tool subcommand | Purpose |
|----------------------|-----------------|---------|
| `make provision`     | `ca-signed` (or `self-signed` if no CA) | Default flow. |
| `make provision-csr` | `csr`            | Stage 1 of external-CA flow. |
| `make provision-merge` | `merge-cert`   | Stage 2 of external-CA flow. |
| `make provision-revoke` | `revoke --confirm` | Delete a device's bundle. |
| `make provision-inspect` | `inspect`     | Print a device's manifest. |
| `make test-provision` | (n/a, runs unittest) | Smoke-test the tool itself. |

### Multi-device fleet provisioning

For a CSV of `serial,hostname` pairs:

```sh
while IFS=, read -r serial hostname; do
    make provision \
        SERIAL="$serial" HOSTNAME="$hostname" \
        CA_CERT=manufacturing/ca.crt \
        CA_KEY=manufacturing/ca.key
    cargo build --release
    cp target/aarch64-unknown-none/release/nexusai \
        out/nexusai-$serial.elf
done < fleet.csv
```

Each device gets its own bundle in `provisioning/<serial>/` AND its own
image in `out/`.  Archive both for revocation + audit.

### Operator safety

- Bundles are chmod 700 directories with chmod 600 private keys.
- The tool **refuses** to overwrite existing material without `--force`.
- `revoke` requires `--confirm` and writes a row to `revoked.log` for
  audit trails.
- Serial input is validated `[A-Za-z0-9_-]{1,64}` to keep paths safe.
- Hostname input is validated against an RFC 1035-style regex.

---

## 5. Persistent SSH host key

**Marker:** `BLOCKER: ssh_host_key is empty; production must not generate an ephemeral SSH host identity every boot`

**What to do**

Algorithm note (2026-12-13): a default build takes a PKCS#8 ML-DSA-65 host
key. An OpenSSH Ed25519 key, as generated below and by
`tools/provision_device.py`, is accepted only in a
`NEXUSAI_ALLOW_CLASSICAL=1` migration build; a default build refuses it
(`host-key-algorithm-refused-by-pq-policy`) and sshd stays down
(`src/kernel/sshd.rs` `load_host_key`). With a provisioned filesystem seed
and no `ssh_host_key`, the host key is derived from the seed
([`KEY_ROLES.md`](KEY_ROLES.md) section 2).

1. Generate an Ed25519 SSH host key:
   ```sh
   ssh-keygen -t ed25519 -f host_ed25519 -N ""
   ```
2. Point `ssh_host_key` at the private key FILE (a path, embedded at build
   time), or pass `NEXUSAI_SSH_HOST_KEY_PATH=provisioning/<serial>/ssh_host_ed25519`.
   The key must be unencrypted (`-N ""`); the boot log prints
   `sshd: host key SHA256:... source=provisioned` — compare it with
   `ssh-keygen -lf host_ed25519.pub`.
3. Distribute `host_ed25519.pub` to administrators so they can
   pre-populate their `known_hosts`.

**Why it cannot be automated:** an ephemeral key changes on every boot,
which (a) breaks operator `known_hosts` entries and (b) hides
host-substitution attacks.  The fix is a stable identity, which means a
key generated outside the build.

---

## 6. EFS2 format v6 rollout rule (release engineering, 2026-11-27)

**Marker:** none — `make verify-production-readiness` does not check this;
it is a manual sign-off per release.

**What to do**

Before the first release that writes EFS2 on-disk format v6 goes to a
device, confirm that BOTH A/B slots of that device hold a never-format
release (built at or after c5acdf3f), or that the v6 release is confirmed
in both slots.  Procedure and reasoning: `docs/development/releases.md`
("Gating item: EFS2 on-disk format v6 rollout rule").

**Why it cannot be automated:** a kernel older than c5acdf3f formats a
volume it cannot read; the boot-control block records only manifest
versions, so the kernel cannot tell which build the other slot holds; and
the first-stage skeleton boots slot A on ANY failure to read the boot-control
block, so on a device whose active slot is B a single storage glitch can
run the other slot's kernel without any failed OTA.  The kernel's migration
gate narrows the window but is not a substitute (host/QEMU-tested only).

---

## Mechanical gates (already passing)

The following gates pass as of the current commit — listed here for
visibility and so a regression to any of them is immediately recognisable
in `make verify-production-readiness` output:

- Toolchain (cargo, rustup, aarch64-unknown-none target, qemu, expect)
- Agentic QEMU kernel feature set compiles cleanly
- README + production / threat-model / SECURITY docs all present
- `branding.yaml` exists; device_name / display_name / encryption set
- Quiet boot logs, autoplay disabled, supervisor fault injection disabled
- Rust `getrandom` hook routes to `kernel::rng`
- Server TLS advertises CHACHA20-POLY1305, tracks client-cert verification
- **Outbound TLS server-cert pinning enforced** (was a blocker; closed by
  `kernel::server_pin` integration into `tls_client::process_server_certificate`)
- SSH auth threshold = 3, lockout = 300s, constant-time credential cmp
- OTA persistence + rollback markers
- FS encryption uses ChaCha20
- Cargo.lock + SBOM/SPDX + audit docs all committed
- Makefile targets `verify-production-readiness` + `test-production-readiness`

## Re-running the gate after operator actions

```sh
# 1. After embedding cert/key/host-key/seed in branding.yaml + obtaining audit:
make verify-production-readiness

# 2. Once the above prints "READY for production release":
make test-production-readiness   # exercises the LLM + cloud paths too
```

If anything goes wrong, the JSON in `$(STATE_DIR)/reports/` records the
exact gate that failed for triage.

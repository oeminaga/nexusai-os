# Production Deployment Guide for NexusAI OS MVP

**Document revision:** 1.1 (not a firmware version — see CHANGELOG.md)
**Date:** April 24, 2026 (commands and file names re-checked against the tree 2026-12-13)
**Status:** Draft runbook only - not current production sign-off
**Current Release Gate:** [docs/PRODUCTION_READINESS.md](PRODUCTION_READINESS.md)

---

## Executive Summary

This guide is an intended deployment runbook, not proof that NexusAI OS is release-ready today. As of 2026-04-24, the current production gate remains blocked by the custom TLS audit requirement, incomplete production provisioning inputs, and release evidence gaps documented in [docs/PRODUCTION_READINESS.md](PRODUCTION_READINESS.md).

**What exists:** a monolithic kernel with A/B OTA and anti-replay, SSH key-only auth, filesystem encryption (confidentiality only; see [SECURITY.md](../SECURITY.md)) and a cooperative scheduler. None of it is production sign-off.

**Risk Level:** BLOCKED until TLS audit and release-verification gaps are closed.

---

## 1. Pre-Deployment Security Checklist

### A. Mandatory Configuration (branding.yaml)

```yaml
# Must be set before production build
device_name: "<YourProductName>"              # No spaces or special chars
display_name: "<Legal Medical Device Name>"   # Per FDA labeling
version: "{cargo_version}"                    # Derived from Cargo.toml; do not hand-edit

# Encryption at rest (HIPAA §164.312(a)(2)(iv))
enable_fs_encryption: true                    # ChaCha20-based block encryption
fs_encryption: true                           # Current kernel-facing flag
fs_key_persistence_strategy: "provisioned-hmac" # Stable per-device root key
enable_tls_hardening: true                    # Additional TLS checks
enable_audit_logging: true                    # SSH/OTA audit trails

# Security keys (must be unique per device)
tls_cert_pem: "<path/to/cert.pem>"            # X.509, device-specific
tls_key_pem: "<path/to/key.pem>"              # Device-specific private key
ca_cert_pem: "<path/to/ca.pem>"               # Deployment CA bundle where used
ssh_host_key: "<path/to/ssh_host_ed25519>"    # Persistent host identity
```

`branding.yaml` has no keys for SSH authorized keys, OTA trusted key ids or the
OTA manifest floor (an earlier revision of this guide listed
`ssh_authorized_keys_b64`, `ota_trusted_key_ids` and `ota_min_manifest_version`;
they do not exist). Authorized SSH keys are managed on the device with
`ssh auth add|del|save|load` (`/etc/ssh_authkeys.bin`). The per-device inputs and
the `NEXUSAI_*` build overrides are described in
[deployment/FACTORY_PROVISIONING.md](deployment/FACTORY_PROVISIONING.md)
(template `deploy/production/device.env.example`). With `provisioned-hmac` the
root seed is compiled into the kernel image on the same medium as the volume
(release blocker 8 in [PRODUCTION_READINESS.md](PRODUCTION_READINESS.md)).

### B. Compile-Time Hardening (src/main.rs)

```rust
// src/main.rs, near lines 240-249 (checked 2026-12-13)
const QUIET_BOOT_LOGS: bool = true;           // Suppress debug output (checked-in value: false)
const ENABLE_BOOT_VIDEO_AUTOPLAY: bool = false; // No auto-exec on boot (checked-in value: false)
const ENABLE_RUNTIME_HEARTBEAT_LOGS: bool = false; // Disable telemetry logs (checked-in value: false)
```

There is no `SUPERVISOR_FAULT_INJECT_EVERY` constant any more. The `fault inject`
verbs exist only in builds with the `fault-injection` Cargo feature; a release
image must not enable it (nor `lab-no-mfa`, `fault-halt-debug` or the
`*-stub-blobs` features).

### C. Network Hardening (kernel/net.rs checks)

- [ ] SSH reachable only through the QEMU host forward for initial deployment (`make run-ssh`). `sshd` is initialised at boot and opens port 22 only when the SSH key policy is satisfied; `sshd status` shows the listener state
- [ ] Firewall deny-by-default policy enabled
- [ ] TLS 1.3 minimum version enforced (no downgrade)
- [ ] Cipher suite: `TLS_CHACHA20_POLY1305_SHA256` only (0x1303); key agreement `X25519MLKEM768` by default
- [ ] Certificate verification: `client_cert_verified` check present

### D. Storage Hardening (kernel/fs.rs checks)

- [ ] Filesystem encryption key derived from CSPRNG ✅ (`init_encryption()` called post-boot)
- [ ] Block-level ChaCha20 XOR enabled (`FS_CRYPTO.enabled` set to `true`)
- [ ] All `/ota/` persistence data encrypted at rest
- [ ] Filesystem backend: boot log shows `nexusai: fs backend virtio-blk` (QEMU) or `nexusai: fs backend dwmmc-sd` (RK3588), not `ram` or `persistent-stub`

### E. OTA Update System (kernel/ota.rs checks)

- [ ] Active slot != candidate slot (enforced, no self-upgrades)
- [ ] Rollback guard armed before reboot
- [ ] Monotonic counter sequenced (`PERSISTENCE_SEQUENCE_COUNTER` increments per export)
- [ ] Anti-replay: sequence floor checked on import
- [ ] Artifact signatures: hybrid Ed25519 + ML-DSA-65 (`NXOTAMF2`) required by default; classical `NXOTAMF1` refused unless the build sets `NEXUSAI_OTA_ALLOW_CLASSICAL=1`
- [ ] Artifact manifest version >= `MIN_ACCEPTED_MANIFEST_VERSION`

### F. SSH Access Control (kernel/sshd.rs checks)

- [ ] Key-only authentication enforced (`password_enabled = false`)
- [ ] Brute-force throttle active (3 failures → 300-second lockout)
- [ ] Max 4 concurrent sessions enforced
- [ ] Audit logging: login attempts, throttle events, session lifecycle tracked
- [ ] Constant-time comparison used for key verification

---

## 2. Deployment Verification Steps

### Step 1: Build & Boot Validation

```bash
# Release-profile build (there is no ENABLE_PRODUCTION_HARDENING switch and no
# `tls-hardening` / `audit-logging` Cargo feature; those were never real)
make clean
make build KERNEL_PROFILE=release

# Verify build output
file target/aarch64-unknown-none/release/nexusai
# Expected: ELF 64-bit LSB executable, ARM aarch64, version 1 (SYSV)

# Boot QEMU with logging capture
make run 2>&1 | tee qemu-boot.log

# Check the boot log (status notes are quiet by default; build with
# NEXUSAI_CONSOLE_NOTICES=1 to see them on the UART)
grep -E "nexusai: (fs backend|filesystem initialized|sshd initialized|ota )" qemu-boot.log
```

The encryption and key state is read on the device with `security` and `status`
(for example `encryption=on mode=provisioned-hmac`), not from the boot log.

### Step 2: SSH Authentication Test

```bash
# From another terminal (after QEMU boots)
ssh -v -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 "status"

# Expected: Successful login without password prompt
# Audit log entry: "SSH auth success: root from 127.0.0.1"

# Negative test: Attempt with wrong key
ssh -i ~/.ssh/wrong_key -p 2222 root@127.0.0.1 "status" 2>&1 | grep "Permission denied"
# Verify throttle after 3 failures
for i in {1..4}; do ssh -i ~/.ssh/wrong_key -p 2222 root@127.0.0.1 "status" 2>&1; done
# Expected: 4th attempt blocked with "Too many authentication failures"
```

### Step 3: Filesystem Encryption Verification

```bash
# SSH into device
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 << 'EOF'
# Check encryption status (there is no /proc; these are console verbs)
security
status
# Expected: encryption=on and the key mode (provisioned-hmac for a persistent volume)

# Write test file (synthetic text only, never real patient data; /var is writable by default)
write /var/test.txt synthetic-test-12345
cat /var/test.txt
# Expected: Decrypted on read

# Verify persistence across reboot (if applicable)
EOF
```

### Step 4: OTA Verification Dry Run

```bash
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 << 'EOF'
# OTA state. The console OTA verbs are `ota`, `ota status` and
# `ota fetch <ipv4> <port> <artifact-path> <image-path>`; there is no
# dry-run verify or rollback-log command yet (OTA workstream).
ota status
EOF
```

### Step 5: Audit Logging Validation

```bash
# SSH daemon state, including auth-throttled IPs
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 "sshd status"
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 "sshd throttle list"
# Verify the hash chain on the device (also run at every boot):
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 "audit verify"
# `audit verify` is the only `audit` console verb. Entries are read from
# Python with `_audit.count()` / `_audit.export(n)` (RbacChange capability
# required); `log show console|event [n]` and `log io` show the other logs.
```

### Step 6: TLS/gRPC Health Check

```bash
# Test TLS handshake (if gRPC server enabled)
openssl s_client -connect 127.0.0.1:50051 -cert client.crt -key client.key << 'EOF'
  # TLS handshake should complete successfully
  # Cipher: TLS_CHACHA20_POLY1305_SHA256
EOF
```

---

## 3. Hardening Configuration Reference

### Memory Protection
- EL1 MMU: L2 page tables (2MB blocks)
- Text segment: RX (read-execute, not writable)
- Data/heap: RW (read-write)
- IOMMU: the RK3588 NPU is isolated behind the IOMMU by default (2026-11-01; board verification pending). Every other DMA-capable device (display, video decoder, USB, Ethernet, PCI) can still reach all RAM, and QEMU `virt` has no IOMMU in use
- **Compensating Control:** limit the device set to trusted hardware (see [SECURITY.md](../SECURITY.md), Known Limitations)

### Cryptography
- SHA-256: Hardware-accelerated via NEON (if available)
- HMAC-SHA256: Constant-time implementation with DIT mode
- ChaCha20-Poly1305 AEAD for TLS and SSH; the filesystem data area uses a ChaCha20 keystream without a per-sector tag (confidentiality only)
- RNG: ChaCha20 CSPRNG seeded from the RK3588 TRNG or FEAT_RNG; it fails closed without a hardware source (the TRNG path is not board-verified)

### Scheduler
- Cooperative (no preemption): Prevents priority inversion
- Fixed-capacity tasks (no dynamic allocation)
- Periodic dispatch: Timer-driven every ~1000 cycles

### Supervisor
- Service health monitoring: NpuRuntime, OtaManager, Telemetry
- Restart backoff: exponential (1s, 3s, 10s, 30s, quarantine)
- Fault injection testing: `fault inject` console verbs, only in `fault-injection` test builds

---

## 4. Compliance Statements

### FDA 21 CFR Part 11 (Electronic Records; Electronic Signatures)
- Audit trail: SSH/OTA events are written to a hash-chained log (`audit verify`). No Part 11 assessment has been done
- System validation: `scripts/production-readiness-checks.sh` (`make verify-production-readiness`) reports release blockers; it is a gate script, not a validation report
- Change control: OTA signed artifacts with manifest version + trusted key verification (QEMU-verified; no board rehearsal)
- ⚠️ **TODO:** Hand-written audit trails (ink/paper backup) not implemented in MVP

### HIPAA §164.312(e)(1) (Transmission Security)
- Encryption in transit: TLS 1.3 on the HTTPS, gRPC and medical listeners and SSH for the shell. Exception: `ota fetch` downloads over plain HTTP (the artifact signature is verified, the transport is not authenticated)
- Encryption at rest: ChaCha20 filesystem encryption, confidentiality only; integrity of data extents is not protected, and on `provisioned-hmac` images the key seed is on the same medium (SECURITY.md)
- Authentication: SSH key-only by default (no password); the gRPC, HTTPS and medical listeners require client certificates (mTLS)
- ⚠️ **TODO:** VPN/IPSec for WAN transport (out of scope for QEMU virt MVP)

### ISO 27001:2022 (Information Security Management)
- Access control: SSH key-only auth, 4-session limit
- Cryptographic controls: SHA-256, ChaCha20-Poly1305, X25519 with ML-KEM-768, Ed25519 with ML-DSA-65. No FIPS 140 validation exists, and ChaCha20-Poly1305 and X25519 are not FIPS-approved algorithms (`docs/compliance/CRYPTO_MODULE_STATEMENT.md`)
- Incident response: Audit logging with timestamp sequence
- ⚠️ **TODO:** Network segmentation (VLAN/firewall rules tenant-specific)

---

## 5. Risk Assessment

| Risk | Severity | Status | Compensating Control |
|------|----------|--------|----------------------|
| Custom TLS (not audited) | HIGH | ⚠️ Open: follows RFC 8446 by design, not externally audited (release blocker 1) | External audit before any production use |
| Monolithic kernel (IOMMU covers the NPU only) | MEDIUM | Design choice | Deny untrusted drivers in base image |
| Monotonic counter simulated | MEDIUM | 🟡 Fallback-only | Will upgrade to TPM backend in Phase 2 |
| SSH brute-force | LOW | ✅ 3-strike throttle | Max 4 failures per 300s per IP |
| OTA anti-replay | LOW | ✅ Sequence checked | Monotonic counter enforces strict ordering |

---

## 6. Post-Deployment Monitoring

### Daily Health Checks
```bash
# SSH into device daily
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 << 'EOF'
status                      # Uptime, task counts, service health
sshd status                 # auth-throttled IPs, active sessions
fs                          # filesystem status (no fsck exists yet — EFS2 workstream)
EOF
```

### Monthly Security Review
- Audit trail export and retention
- SSH key rotation (if multi-operator)
- OTA manifest version bump + redeployment
- Patch application checklist

---

## 7. Rollback & Recovery

### If Deployment Fails

1. **SSH Access Lost:**
   - QEMU console fallback: Direct UART access to kernel CLI
   - Verify brute-force throttle not triggered: `sshd throttle list`
   - Regenerate SSH key pair and redeploy if key lost

2. **OTA Rollback Triggered:**
   - Automatic rollback is performed by the RK3588 first-stage skeleton when it boots a slot on probation with no tries left, and by the kernel when the boot-confirmation health gate rejects a slot on probation (it abandons the slot and resets). QEMU-verified only; no board rehearsal yet (OTA workstream)
   - Check the serial log for `ota:` lines (for example `ota: pending-boot armed`) and run `ota status`
   - Verify the active slot and manifest version in `ota status`
   - Verification failures are printed by `ota fetch` itself (for example `manifest version below anti-rollback floor`); nothing is stored for later retrieval

3. **Filesystem Corruption:**
   - No backup/restore tooling exists yet (COMPLY runbooks). A persistent volume that fails to mount is never formatted: the device boots with storage OFF. `fs salvage` at the local console reads inline files back read-only; `format fs CONFIRM` (local console only) wipes the volume deliberately. With the default per-boot key the volume is formatted at every boot
   - Verify encryption key derivation succeeded post-boot (serial log `fs` lines)

---

## 8. External Audit Preparation

**Deliverables for Security Auditor (2-3 weeks post-deployment):**

1. **Source Code Review**
   - [src/kernel/tls.rs](../src/kernel/tls.rs) — RFC 8446 compliance
   - [src/kernel/sshd.rs](../src/kernel/sshd.rs) — Authentication & throttle logic
   - [src/kernel/ota.rs](../src/kernel/ota.rs) — OTA verification + anti-replay
   - [src/kernel/crypto.rs](../src/kernel/crypto.rs) — Crypto primitives

2. **Threat Model & Risk Assessment**
   - [docs/compliance/COMPLIANCE_THREAT_MODEL.md](compliance/COMPLIANCE_THREAT_MODEL.md) — Current version

3. **Test Coverage & Logs**
   - Boot logs with hardening flags enabled
   - SSH audit trails (10+ logins, throttle event, session lifecycle)
   - `ota fetch` / `ota status` logs (successful + failed; there is no dry-run command)

4. **System Configuration**
   - [branding.yaml](../branding.yaml) — As deployed
   - [src/main.rs](../src/main.rs) debug flags (all disabled)

---

## 9. Success Criteria

Deployment is **COMPLETE** only when:
1. ✅ Pre-deployment checklist passed (all 6 categories)
2. ✅ Verification steps 1-6 executed with expected output
3. ✅ Audit logs show 0 unauthorized access attempts
4. ✅ `ota status` is clean (there is no dry-run verify command yet)
5. ✅ System uptime > 24 hours without service faults
6. ✅ `make verify-production-readiness` passes without release blockers

---

## Appendix A: Build Commands

```bash
# Production candidate build for the main agentic QEMU feature set
cargo build --release --target aarch64-unknown-none --features agentic-os,display-virtio-gpu

# Strict release gate. This is expected to fail until blockers in
# docs/PRODUCTION_READINESS.md are closed.
make verify-production-readiness

# Non-gating visibility report for CI and local iteration
make test-production-readiness

# Full QEMU boot with SSH forwarding
make run-ssh
```

## Appendix B: File Locations

- Firmware image: `target/aarch64-unknown-none/release/nexusai`
- OTA slots: raw regions on the boot medium outside the filesystem (layout in `docs/deployment/AB_PARTITION_LAYOUT.md`); OTA state: `/ota/state.bin`
- Audit chain: `/var/log/audit.chain` (+ `.prev`); console tee: `/var/log/console.log`; interaction log: `/var/log/interaction.log`
- TLS certificate and key: built in from the `tls_cert_pem` / `tls_key_pem` paths in `branding.yaml` (there is no `/etc/ssl/certs/`)
- SSH authorized keys: `/etc/ssh_authkeys.bin` (`ssh auth save|load`)

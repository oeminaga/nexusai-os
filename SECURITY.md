# NexusAI OS Security

## Threat Model

NexusAI OS is a bare-metal ARM64 kernel for edge AI devices. It is designed to resist
attacks from the network while assuming physical security of the device.

### In Scope
- Remote exploitation via network services (SSH, gRPC/TLS, HTTPS)
- Malformed protobuf / TLS / SSH input causing kernel panics or memory corruption
- OTA rollback attacks or tampered firmware artifacts
- Brute-force SSH authentication
- Replay of stale OTA state files
- DNS responses and SNTP replies (spoofing, rebinding, clock steps)
- Python executed on the device, including code the agent synthesises from LLM output (prompt injection)
- The outbound trust-bundle check-in to the certificate service (`cert sync`, 2026-11-26): a spoofed or compromised service, hostile or oversized responses, replayed older bundles; the board certificate is presented only to the build-pinned host, and fetched bundles pass the same signature, pin and rollback checks as an offline `cert load` (`docs/architecture/cert-sync.md`)

### Out of Scope
- Physical access to the device (JTAG, UART console, bus probing)
- Side-channel attacks (timing, power analysis)
- Attacks on the QEMU hypervisor or host OS
- Supply-chain compromise of third-party crates

---

## Trust Boundaries

| Component | Trust Level | Rationale |
|---|---|---|
| Boot firmware (PSCI / EL3) | Trusted | Executes before NexusAI OS. Orange Pi 5B skeleton images default to hybrid v3 kernel/BL31 verification (signing keys required), but the mask ROM does not verify the skeleton. The first board run (2026-12-05) failed on a hash fault, since fixed; no successful verified boot is on record. The Orange Pi 5 Plus image boots through the vendor loader without verified boot |
| OTA signed artifacts | Trusted after verification | Hybrid Ed25519 + ML-DSA-65 signatures and manifest version check by default; classical signatures require an explicit migration override |
| SSH public keys | Trusted once enrolled | Must be pre-enrolled; key-only auth by default |
| UART serial console | Trusted | Physical access required; treated as operator interface |
| Network input (SSH, TLS, gRPC, DHCP, DNS, SNTP) | Untrusted | Parsed and bounded before use. SSH requires authentication; HTTPS and gRPC enforce client certificates per route or service; DHCP, DNS and SNTP are unauthenticated |
| USB / PCIe peripherals | Untrusted | Enumerated but not authenticated; only the NPU is behind an IOMMU, so other DMA-capable devices can reach all RAM |
| Filesystem contents | Confidential only without the key; not integrity-protected | ChaCha20 XOR keystream per data sector; metadata HMAC-tagged; data extents carry no tag (Known Limitations). With a persistent key, the seed is on the same card (in the kernel image, or in clear with `DEVICE_SEED=1`), so a card holder can read the files |

---

## Security Features

### Secure Boot
- `kernel::security` maintains a key trust database and a revocation list.
- Secure boot policy is set at boot via `security::set_secure_boot(true)`.
- Revoked key IDs are rejected during OTA artifact verification.
- OTA artifacts must carry a hybrid Ed25519 + ML-DSA-65 (FIPS 204) signature (`NXOTAMF2`) by default; both halves must verify and the ML-DSA anchor is a separate 1952-byte registry slot (0xF706). Cargo feature `ota-pqc` is on by default. Classical `NXOTAMF1` is refused unless the build explicitly sets `NEXUSAI_OTA_ALLOW_CLASSICAL=1` for N-1 migration.
- The RK3588 first-stage skeleton (`boot/rk3588-skeleton`) verifies a v3 4096-byte boot header carrying Ed25519 + ML-DSA-65 signatures over a digest that names the envelope, algorithm and key ids, so classical and hybrid signatures cannot be re-wrapped. Skeleton image recipes default to `SKELETON_VERIFIED_BOOT=pq` (v3 only, both keys required); `=1` is an explicit v2/v3 migration mode and `=0` explicitly disables verification. Missing signing inputs fail the image build. Lab-only until verified on silicon.
- The kernel's secure-boot policy flag does not itself verify the kernel image. See the Boot firmware row above.

### OTA Firmware Updates (A/B Slots)
- Artifacts must carry a valid hybrid Ed25519 + ML-DSA-65 pair (`NXOTAMF2`) by default. Refusing `NXOTAMF1` prevents an attacker from re-wrapping the Ed25519 half without its ML-DSA half; `NEXUSAI_OTA_ALLOW_CLASSICAL=1` is a deliberate legacy migration exception, not a fallback.
- Manifest version pinning prevents rollback to older firmware.
- Monotonic counter integration detects replay of persisted OTA state.
- OTA state is persisted with HMAC-SHA256 integrity protection.
- Key rotation is supported with legacy fallback for in-field devices.

### SSH Daemon
- `sshd` is initialised at boot (`src/main.rs`). The listener opens on port 22 only when the SSH key policy is satisfied (a required key is enrolled and usable); otherwise it stays closed and the boot log says `listener gated by SSH key policy`. `sshd start|stop|status` control it at run time.
- Key-based authentication only by default (password auth disabled).
- Post-quantum hybrid key exchange `mlkem768x25519-sha256` and ML-DSA-65 host/user authentication (`ssh-mldsa-65`) are mandatory by default. Classical KEX and Ed25519 keys are confined to an explicit `NEXUSAI_ALLOW_CLASSICAL=1` migration image. Evidence: Sunset's authenticated KEX tests and `make test-sshd-pqc` (negotiation and refusal; stock OpenSSH does not provide an ML-DSA login client).
- Per-IP brute-force throttle: 3 failures in 300 s → 300 s lockout.
- Agent (`staged`, `full`): 3 failures of one address within a minute or 10 within an hour → SSH closed for
  that address for 15 minutes; 10 within an hour from four or more addresses (at most 3 of each count) → SSH port closed for everyone
  for 15 minutes, except the addresses on the operator's `fw ssh-allow` list. Both work with the firewall switched
  off (`fw off`), which the agent never switches back on. Refused clients of other services do not count. Computers
  behind one router share an address and are blocked together.
- Up to 16 tracked IP slots; constant-time credential comparison.
- Maximum 4 concurrent SSH sessions.
- SFTP enabled for file transfer; CLI output captured per-session.
- OpenSSH private/public key import is Ed25519-only. RSA wire/signature support uses RSA 0.10 directly; the older `ssh-key` 0.6 RSA path is disabled because it would reintroduce RUSTSEC-2023-0071.

### EL0 process and driver isolation (implemented; host/QEMU only)
- Raw physical-frame allocation/free and user-supplied page-table roots are refused; production ELF mappings are kernel-constructed.
- Every legacy EL0 buffer passes a TTBR0 walk and EL0 permission check before a direct slice is created, closing kernel-alias reads/writes.
- Signed driver capabilities are recorded per process and enforced centrally. Filesystem/network operations require their specific grants, path ACLs still apply, and unrelated hardware interfaces are denied.
- EL0-to-EL1 return restores both the kernel address space and `PID_KERNEL`, preventing subsequent interrupts from resuming an exited driver context.

### TLS 1.3
- gRPC server and HTTPS server use TLS 1.3.
- Key agreement: `X25519MLKEM768` hybrid (RFC 10024) is required by default on every listener and the outbound client. ML-DSA-65 CertificateVerify identities and ML-KEM-768 HPKE/ECH are also default; classical groups/signatures require the explicit migration build. The FIPS 203 §7.2 encapsulation-key check and X25519 all-zero check are enforced (fatal `illegal_parameter`).
- Server-side client certificate pinning/revocation hooks exist for mTLS-style trust decisions.
- The outbound TLS client authenticates each server by an operator leaf pin or by full certificate-chain validation to an operator trust anchor (`docs/security/OUTBOUND_TLS_SERVER_AUTH.md`); a host with neither is refused by default. There is no CA bundle and no CRL/OCSP; the operator can revoke a certificate by fingerprint (`server-pin revoke-cert`, a device-held deny list).
- FHIR patient reads can additionally require an access token from the hospital's SMART authorization server (since 2026-12-23, off by default). The device checks signature, times, audience, scopes and that the token belongs to the client certificate on the connection; it signs nobody in and issues no tokens. The tokens cover the FHIR patient routes only: DICOM queries, the worklist and C-GET rely on the client certificate and their switches. QEMU-tested, never used with a hospital's server (`docs/development/medical-listeners.md`).
- **Note:** The TLS implementation is custom (not externally audited). See Known Limitations.

### Cryptographic Primitives
- HMAC-SHA256 via the `hmac` + `sha2` crates (externally maintained).
- ChaCha20-Poly1305 authenticated encryption via `chacha20poly1305` crate.
- X25519 key exchange via `x25519-dalek` crate.
- ML-KEM-768 (FIPS 203) via the `ml-kem` crate for SSH/TLS hybrids and HPKE/ECH. ML-DSA-65 (FIPS 204) via the `ml-dsa` crate authenticates SSH/TLS, OTA and verified boot, signed config, pins/revocations, policy manifests, attestation and SMART-on-FHIR by default (see `docs/compliance/CRYPTO_MODULE_STATEMENT.md` §8).
- Ed25519 key handling via `ssh_crypto` module.
- Sensitive buffers zeroed via the `zeroize` crate.
- SSH protocol handled by the `sunset` crate (externally maintained).

### Filesystem Encryption at Rest
- Length-preserving ChaCha20 XOR keystream on every 512-byte data sector (confidentiality only).
- The metadata log and superblock are HMAC-SHA256 tagged; data extents carry no per-sector tag, and rewriting a data sector in place reuses its keystream (storage-fs-ota-v02; EFS2 workstream, still open — planned AEAD work). `src/kernel/disk_crypto.rs` (AES-256-GCM) exists but has no caller.
- **A card holder can derive the keys on `provisioned-hmac` images (pre-existing; release blocker, `docs/PRODUCTION_READINESS.md` item 8).** The root seed is compiled into the kernel image on the same card (`build.rs` `FS_KEY_PROVISIONING_SEED`, README "Persistence"). Pulling the card and reading the kernel yields the seed, and HKDF with the branding ids (also in the image) yields both EFS2 keys: every name, file, inline record, the audit chain and the user store can be read and forged, in format v6 too. `.state/fs_key_seed.bin` is created once per build host and the HKDF info is the same for every board of one branding file, so all boards flashed from one build host share one key: the data area is a cross-card two-time pad (same LBA, same keystream). **At-rest encryption therefore gives no confidentiality against a stolen card on these images.** Only moving the seed off the medium (secure element / eFuse / TPM, unique per device) fixes this; it is not done. Physical access stays out of scope (below), but the at-rest claims here are only claims against someone WITHOUT the key.
- **Per-card seed (`device-seed`, 2026-12-21, `DEVICE_SEED=1`; published images use it).** The image carries no seed: the first boot draws 32 bytes from the kernel CSPRNG and writes them to two raw sectors of the card (`src/kernel/device_seed.rs`). Cards therefore no longer share a key, and the image alone opens no card. It does NOT protect a stolen card: the seed is stored in clear on it. Local image builds still default to the baked `provisioned-hmac` seed. `fs key` shows the strategy; `fs key reset CONFIRM` (local console) blanks the seed, and the next boot makes a new key and formats the volume (`docs/deployment/FLASHING.md`).
- **Metadata keystream flaw in on-disk format v5 (2026-08-31 to 2026-11-26), fixed in v6 by in-place migration.** Format v5 encrypted the superblock and every log record with one constant nonce and a positional counter that made neighbouring log slots, and the superblock's zero padding, share keystream. Mostly-zero padding put that keystream on the card in clear, so anyone holding the card (or an image of it) could recover, **without the key**, every EFS2 file and directory name, the record headers (inode/parent ids, sizes, types, extent lists) and the content of every inline small file (up to 3993 bytes: configs, OTA state, user store, certificate state, small logs). The exposed extent lists also tell an attacker which data sectors to compare across two images for the still-open data-area rewrite keystream reuse. A slot rewritten after a log wrap also reused its keystream. Format v6 (`src/kernel/efs2_siv.rs`) derives each metadata write's keystream from an HMAC-SHA256 synthetic IV over the plaintext (the generic SIV composition, not AES-SIV/RFC 5297): two different metadata plaintexts share keystream only on a 114-bit IV collision (probability at most q^2/2^115 for q writes under one key, under 2^-35 for 2^40 writes), the data-area and v5 nonce domains are disjoint, and the same plaintext written twice gives the same ciphertext (equality is visible, no keystream is). The tag authenticates each metadata write against corruption and against forgery by someone WITHOUT the key, and since 2026-11-27 also its position: a record is bound to its log slot and to a random per-volume id, and replay requires consecutive seqs, so a record moved or duplicated within the volume, or copied from another volume under the same key, is rejected (`docs/architecture/efs2-format-v6.md`, "Replay rule"). It does not protect against a party holding the key (see the item above), and it cannot detect truncation of the newest records or a whole-image rollback. A v5 volume is migrated in place on its first mount by a v6 kernel (power-cut safe; one UART line and one `fs/on_disk_format_migrated` audit row): every live record is re-encrypted under v6 and every other log sector and superblock sectors 2-7 are zeroed (sector 1 holds a clear scrub marker, no secret). Since 2026-11-27 every format also zeroes the whole metadata log (I-1: a FORMATTED v5 volume used to stay readable without the key) — the per-boot-key boot format, `format fs CONFIRM`, the format of a blank or other-key region, a degraded-volume resolution. So the card no longer holds v5 metadata keystream material after a migration or after any format by a kernel from 2026-11-27 on; it still does while the migration is deferred (below), on cards last written by an older kernel, and in sectors wear levelling retired. `format fs CONFIRM` does NOT overwrite data extents: they stay encrypted under the data key, unreachable without metadata, until overwritten, and can be decrypted sector by sector by whoever holds a persistent key. **The migration waits for a confirmed boot (R1, 2026-11-26):** on an OTA probation boot (the boot-control block shows a candidate the first stage granted a trial boot) a v6 kernel keeps a v5 volume v5 and writes v5, so a fallback to the previous slot finds a volume its kernel can mount (a kernel older than c5acdf3f formats any volume it cannot read); the first boot after the slot is confirmed migrates. Deferral needs positive evidence of a trial boot; an unknown boot-control state defers at most 3 boots, and `fs migrate CONFIRM` at the local console asks for the migration at the next boot. **During probation the v5 leak above therefore persists for everything written then.** A device not under OTA (no boot-control block) migrates at its first mount. After migration, a LATER fallback to a pre-c5acdf3f kernel in the other slot would still format the volume: the first v6 release must be preceded by a release at or after c5acdf3f in both slots (`docs/deployment/AB_PARTITION_LAYOUT.md`). The first-stage skeleton boots slot A on ANY failure to read the boot-control block, so on a device whose active slot is B a single storage glitch can run the other slot's kernel; no failed OTA is needed. The rollout rule (never-format release at or after c5acdf3f in BOTH slots, or confirmed in both) is a release gate (`docs/development/releases.md`). The kernel's migration gate defers on any boot whose running slot is not the BCB's active slot, and on any boot it knows to be a trial, but it cannot see the other slot's build. **What remains:** a copy or image of a card taken before the migration still reveals all of the above as of that moment; flash wear levelling or remapped blocks on SD/eMMC can retain pre-migration sectors the kernel cannot reach; data-extent contents were and are not affected by this flaw (different nonce, no neighbour overlap) but keep the in-place-rewrite reuse above. The key itself is not exposed by the flaw (only keystream of the metadata domain), so no re-keying is required; a card known to have been imaged before migration should be treated as having disclosed its file names and inline files.
- 256-bit key from the kernel CSPRNG for ephemeral mode, or derived from a provisioned root secret when `fs_key_persistence_strategy: "provisioned-hmac"` is configured.
- Configurable via `fs_encryption: true` in `branding.yaml`.
- Addresses the confidentiality half of HIPAA §164.312(a)(2)(iv); integrity of ePHI at rest (§164.312(c)(1)) is not met yet.

---

## Fault Response (2026-09-29)

- Panics are formatted without the heap and a nested panic skips formatting; every panic, fatal synchronous exception (BRK, trapped system-register access, FP exception, aborts) and SError persists a reset record and resets. Only FP-enable, WFI/WFE hint skip and single-step are recovered in place.
- A hardware watchdog is armed on every boot by the RK3588 first stage and re-armed by the kernel. It is petted from the timer IRQ only while the main loop proves progress.
- Five consecutive fault resets (above the three OTA probation boots, so a failed update still rolls back), or HIPAA mode without a provisioned seed, park the device in a documented safe hold: no network services, root key scrubbed, watchdog petted, status every 30 s.
- The next boot audits why the previous one ended (`SYSTEM_RESET`, cause + reset status, no message text).
- `fault inject …` verbs exist only in `fault-injection` test builds and are Staged-tier (never agent-executable).

## Known Limitations

| Limitation | Impact | Mitigation |
|---|---|---|
| Custom TLS 1.3 implementation | Not externally audited; may contain bugs | Plan audit before production deployment |
| Outbound TLS server authentication is per host, opt-in | A host is authenticated by a leaf-certificate pin or, since 2026-12-06, by full chain validation to an operator trust anchor (`server-pin add-ca`: signatures, host name, validity, CA constraints; see `docs/security/OUTBOUND_TLS_SERVER_AUTH.md`). There is no CA bundle and no CRL or OCSP check (only an operator-maintained deny list of certificate fingerprints, `server-pin revoke-cert`); P-521 issuers and directoryName name constraints are refused. A host with neither pin nor anchor is refused in every compliance mode unless the operator switches strict mode off for the boot (`server-pin strict off`, audited, refused under HIPAA mode), which accepts such a host unchecked. Host-tested and QEMU-tested (`make test-tls-client-pqc`), no board run; not externally audited | Configure a pin or anchor per endpoint and leave strict mode on; external TLS audit |
| OTA is not board-rehearsed; its download is plain HTTP | Delivery and boot-control (BCB) I/O reach the RK3588 boot SD through `block_dev::boot_medium()` and boot confirmation has a health gate, but only QEMU has run them. `ota fetch` downloads over plain HTTP: the signed artifact is verified, the transport is not authenticated. The first stage has no fallback when a slot fails to load | OTA workstream (OTA-10, OTA-11, board rehearsal) |
| mTLS support not externally audited | Server-side client certificate trust decisions need independent review | Complete the external TLS audit; host-driven mTLS e2e tests (`make test-medical-e2e`) run in CI |
| Development filesystem key mode | Default `branding.yaml` uses per-boot ephemeral encryption keys | Use `fs_key_persistence_strategy: "provisioned-hmac"` with manufacturing-time root secret injection |
| DNS is plain UDP (no DNSSEC, DoT or DoH) | An on-path attacker between the device and its resolver can spoof answers; mitigated by random TXID + source port, answer validation, rebinding guard and post-resolve NetPolicy IP check. Resolvers come only from DHCP option 6 or the operator's static config; there is no public fallback | Use a resolver on the managed clinical network; TLS endpoints still authenticate the server |
| SNTP unauthenticated | No NTS (RFC 8915); a spoofed reply could step the clock | Origin-timestamp nonce, agreement of ≥ 2 sources, 1-day unquorate step limit and a persisted floor (TIME-001) |
| Field networking verified only under QEMU | Routing by the DHCP lease (NET), the service pump that keeps the listeners serviced during GUI/Python/LLM work and half-open SYN expiry (SVC) are QEMU-verified; Orange Pi 5B verification is pending | NET / SVC board batches |
| IPv4 only | No IPv6 stack; AAAA answers are refused | — |
| Radio support is partial | Orange Pi 5 Plus: the RTL8852BE Wi-Fi station has run on the board, but Enterprise (802.1X) sign-in is host-tested only; Bluetooth LE is tested against a simulated controller only, its USB transport has never run on a board, and the radio is off until switched on. Orange Pi 5B: the AP6275P Wi-Fi has no data path. Cellular is a scaffold | Use wired Ethernet where Wi-Fi is not verified; NETSTK workstream |
| RK3588 hardware entropy unverified on silicon | The CSPRNG seeds from the RK3588 TRNG (or FEAT_RNG) and fails closed without it; the TRNG path awaits the board batch | ENT workstream |
| IOMMU covers the NPU only | Other DMA-capable devices (display, video decoder, USB, Ethernet, PCI) can reach all RAM | Limit PCI device set to trusted hardware |
| Monolithic kernel trust boundary | EL1 services and native EL1 driver modules are fully privileged and share kernel memory; signed EL0 RTOS/driver processes have separate address spaces but only a narrow syscall surface, and EL0 isolation is QEMU-verified only | Strict code review, signed driver scopes, and separate EL0 address spaces. Operator scripts and LLM-generated Python execute at EL1 (Assumption 5) under one shared capability set; the Python memory sandbox is off by default |
| Trust-bundle check-in blocks core 0 | A scheduled check-in holds the console and screen for up to 15 s; it never starts over live content, so an always-on live screen never checks in online and its bundle expires | Offline `cert load`; `cert status` and the past-cap audit row show the deferral. QEMU-verified only, board gate G6 pending |
| UART console is unsandboxed | Anyone with physical access has full control | Physical security of device required |

---

## Security Assumptions

1. **Cooperative EL1 services on core 0** — no TOCTOU races within a single operation; secondary cores run only the lock-free worker pool, and interrupt handlers touch only ISR-safe state.
2. **Physical security** — the deployment environment physically restricts access to UART, JTAG, and PCIe slots.
3. **Trusted boot chain** — EL3 firmware is assumed correct and unmodified.
4. **Trusted crates** — `sunset`, `hmac`, `sha2`, `chacha20poly1305`, `x25519-dalek`, `zeroize` are assumed correct; keep them up to date.
5. **Code execution is in scope** — NexusAI OS executes MicroPython scripts, `pip`-installed modules and Python that the on-device agent synthesises from LLM output (`micropython_port/agent_os.py` `exec`, `src/kernel/cli.rs` `run_generated_python_inline`). They run at EL1 through FFI. Controls today: the agent's source scanner and autonomy tier gate, and a per-exec wall-clock budget (SVC). The Python FFI checks a capability set before each privileged call (`src/kernel/sandbox/`), but every console and agent-generated script runs under one shared default identity whose set includes file read/write, outbound network, header buses, the microphone and the medical message channels; where a script may write is decided by the operator filesystem ACL, and agent-origin calls are refused or tier-gated at several of those interfaces. The Python memory sandbox (`python sandbox on`) is off by default. Per-program identities with signed grants exist only for Wasm apps and loadable drivers. A human approval step exists only where an installed package policy asks for it (`agent approve <tool>`, one use; QEMU-tested, board-untested); there is no general approval before generated Python runs (AGENT / PYGUI workstreams). OTA updates replace the whole kernel image.

---

## Reporting Vulnerabilities

Please report security vulnerabilities by opening a **private** GitHub Security Advisory at:

> https://github.com/oeminaga/nexusai-os/security/advisories/new

Include:
- A description of the vulnerability and its impact
- Steps to reproduce (if applicable)
- Affected component (SSH, OTA, TLS, etc.)

Do not disclose vulnerabilities publicly until a fix is available.

---

## Coordinated Disclosure

NexusAI follows a coordinated vulnerability-disclosure process aligned with
ISO/IEC 29147, ISO/IEC 30111, IEC 81001-5-1 §9.6, and FDA premarket
cybersecurity guidance §VI.G.

The full policy — reporting channels (including PGP and Signal options for
sensitive reports), SLAs (2 business days acknowledgment, 5 business days
triage, severity-keyed patch deadlines), the 90-day disclosure timeline,
researcher safe-harbor terms, and the advisory format — is documented at:

> [docs/compliance/VULN_DISCLOSURE.md](docs/compliance/VULN_DISCLOSURE.md)

Related compliance documents:

- [Anomaly resolution log](docs/compliance/ANOMALY_LOG.md) — IEC 62304 §6.2 + §9
- [Post-market surveillance plan](docs/compliance/POST_MARKET_SURVEILLANCE.md) —
  ISO 14971 §10, FDA postmarket cybersecurity guidance
- [Privacy notice](docs/compliance/PRIVACY_NOTICE.md) — HIPAA §164.520, GDPR Art. 13/14
- [Data subject rights handling](docs/compliance/DSR_HANDLING.md) — HIPAA §164.524/526, GDPR Art. 12-22
- [DPIA template](docs/compliance/DPIA_TEMPLATE.md) — GDPR Art. 35, ISO 27701 A.7.2.5

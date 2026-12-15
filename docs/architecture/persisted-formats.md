# Persisted-format registry (OTA-13)

Every format listed here is read back by a kernel (or skeleton) that may be
**older** than the one that wrote it — either because an A/B rollback
reverted to the previous slot, or because a candidate under OTA probation
(`src/kernel/ota_probation.rs`) is still being evaluated and must not have
committed anything the slot it might roll back to cannot read.

**The rule (D8, `docs/superpowers/plans/2026-09-29-gap-ota-real-media.md`
§D8):** a candidate on probation must keep every persisted format it touches
readable by the slot it might still roll back to. Concretely: when a format
owned by this registry next bumps its `format_version` (or equivalent), the
new version's **reader** must still accept the immediately preceding
version (N-1), or the bump must ship with a documented, explicit reason why
graceful degradation (not acceptance) is the right answer instead. Any
**format upgrade** step that is not purely about *reading* an old format —
i.e. anything that writes on-disk state in a *newer* format version than
the one it read — happens only in `ota_probation::on_confirmed()`, never
speculatively during probation and never at boot. See that function's doc
comment in `src/kernel/ota_probation.rs` for the hook point.

**Scope of "never at boot" (final whole-branch review, 2026-10-10):** the
kernel DOES rewrite `/ota/state.bin` during boot, in the same format
version it read. Those rewrites are the atomic-switch persists of state
transitions (initialisation / reset-to-defaults, `ota::adopt_boot_verdict`
effects such as an adopted BCB slot or a cancelled stale `PendingBoot`), and
one re-key: when `import_persistent_state()` accepted a blob tagged with a
legacy `OtaStateHmac` key slot (`0xB502`/`0xC503`),
`ota::persistence_migration_required()` is true and `main.rs` immediately
re-exports it under the active slot (`0xA501`). That re-key keeps
`format_version = 3` — no format upgrade — but it is a boot-time write that
happens during probation, so it only stays rollback-safe while every slot
that can be rolled back to accepts the active key id (true of every kernel
in this tree's history — `0xA501` has been the active id since the initial
commit; the key material itself lives in the keystore, not the image).
A future change to `OTA_PERSISTENCE_ACTIVE_KEY_ID` must move that re-key
behind `on_confirmed()` as well.

## OTA-owned formats

### 1. OTA state blob — `src/kernel/ota.rs`

- **File**: `/ota/state.bin` (kernel filesystem, EFS2).
- **Writer**: `export_persistent_state()` (`src/kernel/ota.rs`).
- **Reader**: `import_persistent_state()` (`src/kernel/ota.rs`; search
  for the `format_version != 3` check — a line number here went stale
  within one task, so none is given).
- **Current version**: `format_version = 3`, a `u16` at payload offset
  22..24 (post-decrypt), written via
  `out[38..40].copy_from_slice(&3u16.to_be_bytes())` in the encrypted
  region and read back as `decrypted[22..24]` after
  `crypt_payload_section` removes the stream cipher.
- **Compatibility today**: **hard equality check, no migration path.** A
  blob with any `format_version` other than exactly `3` — including a
  hypothetical future `4` — is rejected outright as
  `PersistenceImportError::BadMetadata`, and the importing kernel falls
  back to its compiled-in defaults (active/candidate slot, stage, etc. all
  reset). This is a real gap this document records, not a model to copy.
- **N-1 rule for the next bump (v3 → v4)**: when a v4 field is ever added,
  `import_persistent_state()` must keep decoding a v3 blob (accept
  `format_version == 3` with the pre-v4 field layout, defaulting whatever
  new field(s) v4 introduces) in addition to a genuine v4 blob, OR the
  change must document, in the commit and in this file, a specific reason
  N-1 cannot be read (e.g. a security-critical field whose absence cannot
  be safely defaulted) and what graceful-degradation path is substituted
  (e.g. treat as "migration required" and force a confirmed-boot-gated
  resync rather than importing partial state). It must NOT silently reset
  to defaults the way the current hard-equality check does. The write side
  of any such migration belongs in `ota_probation::on_confirmed()` (see
  below) — never during probation, since a rollback mid-probation must
  still find a state blob the OLD kernel can read.

### 2. BCB (boot-control block) — `boot/rk3588-skeleton/src/bootctl.rs`

- **File**: fixed 512-byte sectors, two mirrored copies (`BCB_LBA` =
  16383, `BCB_MIRROR_LBA` = 16382).
- **Writer/reader**: `BootControlBlock::encode()` / `::decode()`
  (`boot/rk3588-skeleton/src/bootctl.rs`); shared into the kernel via
  `#[path]` as `boot_control` and into the host test suite the same way.
- **Current version**: `BCB_FORMAT_VERSION = 2` (`format_version` byte at
  offset 4). `BCB_FORMAT_VERSION_V1 = 1` is the prior format.
- **Compatibility today — THE MODEL TO FOLLOW**: `decode()` has a real
  migration path. It matches on `sector[4]`: a `BCB_FORMAT_VERSION_V1`
  sector decodes under the v1 layout (CRC over bytes 0..20, no `seq`/
  `flags` fields) and synthesizes `seq = 0, flags = 0` for the in-memory
  struct; a `BCB_FORMAT_VERSION` (v2) sector decodes under the v2 layout
  (CRC over bytes 0..28, real `seq`/`flags`). Any other byte is
  `BcbError::BadVersion`. `encode()` always writes v2 — there is no writer
  for v1 left — so the N-1 acceptance is purely a reader-side concession
  to a card that has never seen the v2-writing software. This is exactly
  the discipline the OTA state blob (#1) needs to adopt for its next bump.

### 3. Measured-boot handoff — `boot/rk3588-skeleton/src/measurement.rs`

- **File**: fixed 128-byte block at `MEASUREMENT_HANDOFF_ADDR` in DRAM
  (not disk-persisted, but format-versioned the same way and shared via
  `#[path]` the same way as the BCB, so it belongs in this registry).
- **Writer/reader**: `MeasurementHandoff::encode()` / `::decode()`
  (`boot/rk3588-skeleton/src/measurement.rs`).
- **Current version**: `HANDOFF_VERSION = 2` (byte at offset 4).
  `HANDOFF_VERSION_V1 = 1` is the prior format.
- **Compatibility today — SAME MODEL AS THE BCB**: `decode()` accepts
  both `HANDOFF_VERSION` (2) and `HANDOFF_VERSION_V1` (1); any other value
  is `HandoffError::BadVersion`. v1 bytes are a strict subset of v2's
  layout (v1 never set the v2-only flag bits `FLAG_PROBATIONARY`,
  `FLAG_ROLLED_BACK`, `FLAG_FALLBACK`, `FLAG_BCB_INVALID`), so no field
  ever had to move between the two layouts — a new kernel still boots
  behind an old skeleton that only ever wrote v1. Like the BCB, this is a
  real N-1 reader, not a hard-equality gate. (The current skeleton writes
  v2 with all four of those flags still false; the kernel derives
  probation from the BCB plus `booted_slot` — final whole-branch review,
  2026-10-10, I1.)

### 4. OTA signed-artifact wire format — `src/kernel/ota_artifact.rs`

- **File**: in-memory artifact bytes (not itself persisted on-device;
  produced off-device by `tools/sign_ota_manifest.py` and consumed once by
  `ota::verify_artifact`), magic `NXOTAMF1` wrapping a payload magic
  `NXOTAPL1`.
- **Writer**: `tools/sign_ota_manifest.py` (host-side, outside this repo's
  kernel).
- **Reader**: `ota_artifact::parse()` (the module's pure parser) +
  `ota::verify_artifact`.
- **Current version scheme**: **there is no `format_version` field in
  this wire format at all.** The artifact header has `key_id`,
  `manifest_version` (an anti-rollback floor, not a format version), and
  `algorithm`; the payload is unconditionally `NXOTAPL1` with a fixed
  72-byte header. `ARTIFACT_MAGIC` (`NXOTAMF1`) and `PAYLOAD_MAGIC`
  (`NXOTAPL1`) are themselves the only format discriminants — a different
  magic is rejected (`BadArtifactMagic`/`BadPayloadMagic`), there is no
  numeric version to compare N vs N-1 against.
- **Planned, not yet implemented**: the design
  (`docs/superpowers/plans/2026-09-29-gap-ota-real-media.md` §D7/§D8)
  describes a future
  `NXOTAPL2` payload adding `image_kind`, `min_bootloader_abi`, and
  `state_format_{min,max}` fields, with `NXOTAPL1` remaining accepted only
  in non-production builds once `NXOTAPL2` lands. **This has not been
  built** — `grep -n NXOTAPL2 src/kernel/ota_artifact.rs src/kernel/ota.rs`
  finds nothing as of this writing. When it is built, the same N-1 rule
  applies: a production reader must still accept `NXOTAPL1` (or explicitly
  refuse it with a documented reason, per the design doc's
  non-production-only carve-out) rather than hard-failing on magic alone.
- **PQC-4a (2026-10-11) — second envelope `NXOTAMF2`** (hybrid Ed25519 +
  ML-DSA-65; header 25 B with `pq_key_id`, trailer 3437 B with both
  signatures, `image_sha256` still last; spec
  `docs/superpowers/specs/2026-10-11-ota-hybrid-mldsa-design.md`). The
  envelope magic is the discriminant, orthogonal to the payload magic.
  **N-1 rule applied:** `NXOTAMF1` stays accepted by the same parser and
  verifier (`test-net-routing` fetches it; `test-ota-delivery` fetches
  MF2); a later "post-quantum required" policy that refuses MF1 must
  ship with a documented reason, per the rule at the top of this file.
  Built without the `ota-pqc` feature, MF2 is refused with
  `CryptoBackendUnavailable` and MF1 keeps working.
  **Downgrade caveat (final review 2026-10-11):** `manifest_hash` covers
  version ‖ length ‖ payload only — not the envelope magic, algorithm or
  `pq_key_id` — so the Ed25519 half of an MF2 artifact is also a valid
  MF1 signature. While MF1 is accepted, an adversary who breaks Ed25519
  re-wraps as MF1 and never meets the ML-DSA check: MF2 delivers
  post-quantum forgery resistance only once the MF1-refusal policy is
  switched on. The 4b–4d design must bind envelope + algorithm into the
  signed message (domain separation) so the flip does not need a third
  envelope.

### 5. Boot image header — `boot/rk3588-skeleton/src/verify.rs`

- **v0** (legacy): magic + image_size + zeros, 512 bytes, unsigned.
- **v2** (RFC 0002 Phase 2): 512 bytes, Ed25519 over
  SHA-256(`NXKL2SIG` ‖ key_id ‖ image_version ‖ image_size ‖ image_sha256).
- **v3** (PQC-4b, 2026-10-11): 4096 bytes (8 sectors), hybrid Ed25519 +
  ML-DSA-65; both over SHA-256(`NXKL3SIG` ‖ magic ‖ header_version ‖
  algorithm ‖ key_id ‖ pq_key_id ‖ image_version ‖ image_size ‖
  image_sha256). The envelope, algorithm and both key ids are inside the
  digest — the PQC-4a lesson applied — so a v3 Ed25519 half is not a v2
  signature and vice versa. Spec
  `docs/superpowers/specs/2026-10-11-boot-header-hybrid-mldsa-design.md`.
- The header length is a pure function of the version byte
  (`header_len_for_version`: v0/v2 → 1 sector, v3 → 8); the image starts
  right after. `tools/rk3588_make_sdimage.py --signed` and the loader
  derive it the same way; unknown versions are refused before any further
  read. The OTA doorbell is byte-agnostic (writes the blob verbatim), so an
  OTA payload for a v3 image is simply `4096-byte header + kernel`.
- **N-1 rule applied:** `verified-boot` accepts v2 and v3; the new
  `verified-boot-pq` skeleton feature refuses v2 (`ClassicalHeaderRefused`)
  and is the boot-chain policy flip. A v3 header is never accepted on one
  half: a build without a pinned ML-DSA anchor refuses it
  (`PqKeyNotPinned`). Writer: `tools/sign_boot_image.py` (`--mldsa-key`
  → v3). Lab-only until the EL3 path is board-verified.

## Non-goal note

This task does not implement an OTA state blob v4, an `NXOTAPL2` payload,
or any other new format version. It documents the compatibility rule above
and the hook point (`ota_probation::on_confirmed()`) where a future
migration's *write* side belongs.

## Unversioned config files (not yet in this registry's discipline)

The following device-side config files are **not** format-versioned at
all — no `format_version` field, no N-1 reader — and should eventually
adopt the same discipline once OTA updates can touch them. Verified by
grep against this tree; owners are the module that defines the file's
constant path, corrected against the brief's paraphrase where the actual
name or owner differed:

| File | Owning module | Notes |
| --- | --- | --- |
| `/etc/agentic/agent.conf` | `src/kernel/agent_control.rs` (`CONFIG_PATH`) | Agent control-plane config; AGENT workstream. Matches the brief as given. |
| `/etc/agentic/server-pins.conf` | `src/kernel/server_pin.rs` (`PIN_FILE_PATH`) | TLS server certificate pinning; EGRESS workstream. **Correction**: there is no separate `peer-pins.conf` file — `src/kernel/auth/peer_pin.rs` (the in-memory `PEER_PIN_REGISTRY`, used for mTLS client/SSH peer pinning) has no file-backed config of its own today, so only `server-pins.conf` exists on disk. |
| `/etc/agentic/hipaa-mode-override` | `src/kernel/security_config.rs` (`HIPAA_MODE_OVERRIDE_PATH`, owner KEYS/security) | A single boot-time override flag file, not a structured multi-field format; `security_config`'s actual runtime config (`CONFIG_MANAGER` / `SecureConfigManager`) is in-memory only in this tree and has no separate persisted "security_config" conf file beyond this override flag. |
| `/etc/agentic/llm.conf`, `/etc/agentic/llm-models.conf` | `src/kernel/llm_runtime.rs` (`CONFIG_PATH`, `MODEL_REGISTRY_PATH`) | LLM runtime priority/profile/quant settings and the model registry; CONSOLE/AI workstream. **Correction**: the brief's `nexusai.conf` does not exist as a literal path anywhere in `src/kernel` — the only in-code mention is a doc comment in `llm_runtime.rs:563` using "`nexusai.conf`" informally to refer to this same `llm.conf` persist step. Listed here under its real path/name instead. |
| `/etc/agentic/llm-remote.conf` | `src/kernel/llm_remote.rs` (`CONFIG_PATH`) | Remote LLM endpoint config (never bakes API keys into an image per `AGENTS.md`). |
| `/etc/agentic/web-search.conf` | `src/kernel/web_search.rs` (`CONFIG_PATH`) | Web-search tool config. |
| `/etc/net.conf` | `src/kernel/net_conf.rs` (`NET_CONF_PATH`) | Network configuration persisted by `netcfg.rs`. |
| `/etc/nexusai/ota.conf` | `src/kernel/ota_probation.rs` (`OTA_CONF_PATH`) | Signed operator-mode config for probation confirm/reject behavior; read via `signed_conf.rs` (`KeyRole::ConfigVerify`). Already OTA-adjacent but still unversioned as a *format* (it is a signed line-oriented conf, not a binary struct with a version field). |

RBAC (`src/kernel/rbac.rs`) was checked explicitly: it owns no file path
of its own (`grep -n '"/etc' src/kernel/rbac.rs` finds nothing); it reads
`max_attempts` and similar policy knobs out of `security_config`'s
in-memory config, so it is not a separate unversioned-format entry — it
rides on whatever `security_config` eventually persists.

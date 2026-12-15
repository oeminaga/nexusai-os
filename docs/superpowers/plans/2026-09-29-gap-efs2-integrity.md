# EFS2 At-Rest Integrity, Fail-Closed Mount, fsck and Durability — Outline Plan

> **Status:** Outline. Expand into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** Make the single EFS2 volume (`src/kernel/fs.rs`) something a HIPAA-bound device can
trust with PHI and the audit trail. The device must never destroy the volume on its own
initiative. At-rest encryption must never reuse a keystream. Metadata and sealed files
must be authenticated. Writes must be ordered and retried. Operators need a way to see,
check, salvage, back up, migrate and crypto-erase the volume, and every one of these
events must leave evidence.

**Architecture:** The work is phased. **Phase A** is a v5-compatible "bridge release": it
adds an error taxonomy, a fail-closed mount policy with a mount report and audit event, a
PHI-store gate and a blob-overlap guard, without changing the on-disk format. It ships
first so that no kernel the device can be rolled back to will auto-format a newer volume.
**Phase B** introduces on-disk format v6:
- A/B superblock copies with a per-format random volume salt.
- A ping-pong log whose checkpoint is committed by the superblock.
- AES-256-GCM-sealed log records with a fresh random nonce per write.
- XTS-AES-256 data sectors.
- HMAC digests on sealed (whole-file) objects.
- A read-only legacy-v5 mount for the upgrade path.

**Phase C** adds ordered flushes, write retry and verify through the `C-BLK` block trait,
plus DWMMC card-status, retry-ladder and card-detect work. **Phase D** covers operations:
quota and reserved system space, on-device `fs fsck/verify/salvage`, a host
`tools/efs2_tool.py`, key epochs with `fs rekey` and crypto-erase on format, a QEMU
power-cut loop, and docs/UCF truth.

**Spec:** docs/OS_GAP_REVIEW_2026-09-29.md + docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md

**Entry criteria (by workstream key / contract):**
- **CI** — the host `kernel_unit_tests` job runs on every PR. `C-AUDITSHIM` is needed for the audit-event assertions in EFS2-2 and EFS2-10. Python `cryptography` must be installed in the CI image, because `tools/stage_nexusai_fs_image.py` v6 and `tools/efs2_tool.py` need it.
- **TRUTH** — the interim corrections of the false at-rest claims (DP-001, CR-001, THREAT_MODEL R-007 rows, README "never the volume") have landed and `C-UCFCHECK` exists. EFS2-19 then writes the final truthful state.
- **ENT (`C-ENTROPY`)** — needed before Phase B. Volume salts and GCM record nonces call `rng::require_healthy()?`.
- **TIME (`C-TIME`)** — needed before EFS2-16 (persisted mtimes). Phase B can land with the mtime field present and zero-filled if TIME slips.
- **FAULT (`C-FAULT`)** — `supervisor::heartbeat`/`report_fault` and a `ServiceId::Storage` for the read-only/degraded escalation in EFS2-2, EFS2-8 and EFS2-10.
- **OTA (`C-BLK`)** — needed before Phase C (EFS2-8). OTA also decides the virtio partition map (storage-fs-ota-04) before EFS2-6 freezes where the v6 region starts on virtio.
- **SVC (`C-SVC`)** — needed before EFS2-20 (FS re-entrancy guard for the new pump origins).

Phase A has **no hard dependency** beyond CI's host job and can start as soon as Tier 1 lands.

---

## Findings covered

Every assigned id was re-verified against the current tree on 2026-09-29. Line numbers are the current ones.

| Finding | Sev | Status in current tree (verified evidence) | Planned task(s) |
|---|---|---|---|
| storage-fs-ota-v02 | high | **confirmed, and worse than stated.** The keystream is (key, fixed nonce, sector index) at `src/kernel/fs.rs:276-299`. RMW re-encrypts the same LBA at `fs.rs:1403-1409`. Log slot reuse is at `fs.rs:1010`. New: `zero_fill_range` (`fs.rs:1434-1437`) and inline→extent promotion (`fs.rs:2474-2478`) write *encrypted zeros*, i.e. the raw keystream, before the data lands in the same sector. An audit append RMWs a zero-padded tail sector, so XORing two versions of it yields the appended bytes in the clear. | EFS2-5, EFS2-6 |
| storage-fs-ota-05 | high | **confirmed, and worse than stated.** `mount_or_format` formats on any `Err` (`fs.rs:2767-2775`). `checkpoint_log` writes the new-generation superblock first (`fs.rs:1043-1044`). Replay then finds slot 0 still in the old generation and mounts an **empty** volume (or a partial one if k checkpoint records landed) *silently*, with every extent freed (`fs.rs:1863-1901`). That is not the "format" the doc comment at `fs.rs:1019-1021` claims. A single bad record mid-log silently truncates everything after it (`read_record` → `Ok(None)` at `fs.rs:1201-1204`, scan stops at `fs.rs:1873-1877`). `README.md:202-203` still says "never the volume". No fsck tool exists. | EFS2-2, EFS2-6, EFS2-11 |
| storage-fs-ota-06 | medium | **confirmed.** `blk_virtio` negotiates only `VIRTIO_F_VERSION_1` (`src/drivers/blk_virtio.rs:188-191`) and knows only `T_IN`/`T_OUT` (`blk_virtio.rs:30-31`). The DWMMC write path never checks R1 card status or sends CMD13 after a write (`src/drivers/blk_dwmmc.rs:2017-2071`). The only crash test is `fs_torn_tail_loses_only_last_record` (`tests/kernel_unit_tests.rs:40206`). | EFS2-8, EFS2-9, EFS2-18 |
| storage-fs-ota-07 | high | **confirmed.** `disk_crypto` has no callers: `src/kernel/mod.rs:49` plus a comment at `ai_memory.rs:134`. `docs/compliance/UCF_CONTROLS.yaml:1092-1094` (DP-001 `partial`) cites it and describes the deterministic nonce it removed. CR-001 claims "AES-256-GCM at rest … implemented" (`UCF_CONTROLS.yaml:439-474`). | EFS2-5, EFS2-6, EFS2-19 |
| storage-fs-ota-09 | high | **partially-fixed.** The HIPAA seed gate halts boot without a seed (`src/main.rs:2453-2477`, `hipaa_mode` default true). What remains: `fs.rs:142-148` decides persistence from the *strategy string* only (`branding.yaml:215` default `ephemeral-random`), while `key_hierarchy.rs:62-68` makes the seed the root. So seed + default strategy passes the gate and reformats every boot. The retention and shipper half (`audit.rs:498-501`, `611-622`) is **reassigned → AUDIT**. | EFS2-2, EFS2-3, EFS2-4 |
| storage-fs-ota-10 | medium | **confirmed.** `format()` only resets tables and writes one superblock (`fs.rs:1950-1956`), so old ciphertext stays decryptable under the unchanged provisioned key. There is no rekey, erase or backup path. `HANDBOOK.md:627` calls format a wipe. | EFS2-13, EFS2-11, EFS2-19 |
| storage-fs-ota-11 | medium | **confirmed.** `chown_path` is a no-op (`fs.rs:3058-3070`) with zero callers; `chown` is listed at `cli.rs:2277` but has no handler. Modes are stored but never checked. Caps are at `fs.rs:339-346` (32-byte names). mtime is uptime-relative, never persisted (`fs.rs:604-622`, `745-749`). New consequence: DICOM stores `/rec/dicom/<SOP UID>.dcm` (`dicom_scp.rs:1294-1297`), UIDs are ≤ 64 characters, so most real C-STOREs fail `NameTooLong`. Enforcing permissions on audit files is **reassigned → AUDIT** (audit-20) and **AGENT/PYGUI** (sandbox FsWrite); EFS2 supplies `path_class()`. | EFS2-6, EFS2-16 |
| storage-fs-ota-v04 | medium | **confirmed.** `audit.rs:660-664`: an append error increments `PERSIST_DROPPED` and breaks. `dicom_scp.rs:1294-1297` stores into the shared volume. `MAX_FILES = 4096` is shared (`fs.rs:339`), with no reservation or quota. | EFS2-10 (the escalation half is shared with AUDIT) |
| storage-fs-ota-12 | low | **confirmed.** There is no discard/erase in `fs.rs`, `blk_virtio.rs` or `blk_dwmmc.rs`, no CID capture (`blk_dwmmc.rs:1780`, where CMD2's response is discarded), and no write counters. | EFS2-14, EFS2-13 |
| storage-fs-ota-18 | low | **confirmed.** `storage::mount` only creates `/mnt/<name>` plus a meta file (`src/kernel/storage.rs:462-500`). `README.md:112` says "Plug-and-play storage manager". | EFS2-17 |
| reliability-resilience-v01 | high | **confirmed, and worse than stated.** Besides the superblock read, any *log-slot* read error propagates through `read_record`'s `?` (`fs.rs:1158`, `1873`), so `replay_log` returns Err and the volume formats. `disk_read` maps every driver error to `UnsupportedBackend` (`fs.rs:786-802`). Boot prints only "Mounted (or reformatted)" (`main.rs:2516`). | EFS2-1, EFS2-2 |
| reliability-resilience-14 | medium | **confirmed.** `fs.rs:791/794/799/809/812/825` map everything to `UnsupportedBackend`. `FsError` has no Io variant (`fs.rs:425-443`), and there is no read-only state. | EFS2-1, EFS2-8 |
| documentation-dx-09 | high | **confirmed.** `fs.rs:368-370`: "v5 magic mismatch → fresh format; no data migration". `read_superblock` rejects a version mismatch (`fs.rs:866-868`), which leads to an unlogged format. There is no upgrade runbook in `docs/deployment/`. The OTA manifest/state compatibility half is **reassigned → OTA**. | EFS2-2, EFS2-7, EFS2-19 |
| security-crypto-trust-08 | high | **confirmed.** The live cipher is XOR only, with metadata-only HMAC (`fs.rs:86-93`). `CRYPTO_MODULE_STATEMENT.md:125` claims AES-256-GCM at rest; `SECURITY.md:72-77` claims ChaCha20; `THREAT_MODEL.md:207-208` claims an AEAD tag. The `keystore::wrap/unwrap` dead-consumer half is **reassigned → ROT**. | EFS2-5, EFS2-6, EFS2-19 |
| drivers-hardware-19 | medium | **confirmed.** `blk_dwmmc.rs:16-24` and `2032-2036` document "no retry ladder, rely on the FS reformat". `fs.rs:815-826` has no FS-level retry. The mount-time path (reliability-v01) is the dangerous one (synthesis §7 item 5). | EFS2-8, EFS2-9 |
| medical-protocols-compliance-v02 | medium | **confirmed.** `mllpd::init`/`dicom_scp::init`/`ieee11073d::init` (`main.rs:3907-3953`) never check FS persistence. A grep for `ephemeral` or `key_persistence` in the four listener modules returns nothing. | EFS2-4 (MED wires any further listeners) |
| audit-logging-observability-01 | medium | **partially-fixed.** Same gate as storage-fs-ota-09 (HIPAA posture halts). Still open: the seed/strategy mismatch; non-HIPAA mode emits no audit or management-visible flag; `HANDBOOK.md:75` claims "tamper-evident across a reboot" without the provisioned-hmac caveat. | EFS2-2, EFS2-3, EFS2-19 |
| APPX:reliability-resilience-v03 (@4739) | high | **confirmed** (duplicate of storage-fs-ota-05 / reliability-v01). `format()` emits nothing (`fs.rs:1950-1956`). `blk_dwmmc.rs:20-24` relies on the reformat. | EFS2-2, EFS2-11 |
| APPX:drivers-hardware-v04 (@4969) | medium | **confirmed** for the microSD slot. There is no `CDETECT` (DW `0x050`) or `WRTPRT` (`0x054`) read, and CID is not captured. Mainline `rk3588s-orangepi-5.dtsi` `&sdmmc` has **no `cd-gpios`** and has `disable-wp`, so card-detect goes through the controller's CDETECT and a write-protect switch does not apply; the CSD TMP/PERM_WRITE_PROTECT bits do. eMMC EXT_CSD life-time and NVMe SMART are **reassigned → BOARD** (those backends are not live). | EFS2-9, EFS2-14 |
| APPX:storage-fs-ota-v03 (@5122) | medium | **confirmed.** There is no mount-outcome state. `handle_format_command` (`cli.rs:25378-25396`) emits no audit entry. | EFS2-2 |
| APPX:storage-fs-ota-v04 (@5132) | medium | **confirmed.** The only guards are kernel-vs-LLM (`Makefile:4944-4952`), planner-vs-primary (`Makefile:4958-4964`) and TTS-vs-LLM (`Makefile:5008-5024`). Nothing bounds a blob's end against LBA 8388608. `tools/append_pack_to_image.py:129` computes `end_lba` but never checks it. `fs.rs:348-351` cites a guard that does not exist. | EFS2-15 |

---

## Design

### D1. Fail-closed mount: the device never destroys a volume on its own initiative

The current policy at `fs.rs:2767-2775` is "any `Err` → `self.format()`". It is replaced by a
**pure decision table**, `efs2_policy::decide_mount(...)`, in the new host-mountable module
`src/kernel/efs2_policy.rs`.

Inputs to the table:
- The superblock read result per copy: `Io`, `Blank`, `Foreign`, `AuthFailed`, `Valid{version, sb_seq, key_mode_marker}`.
- The replay result: `Clean`, `TornTail`, `MidLogCorruption{slot}`, `ValidationFailed{record_index}`, `Io`.
- The configured key mode.
- The `hipaa_mode` flag.

Outputs:

| Condition | Outcome |
|---|---|
| Superblock valid, replay clean or torn tail | **Mount** |
| Superblock valid, mid-log corruption or validation failure | **DegradedReadOnly**: the longest consistent prefix is mounted read-only (salvage-lite) |
| v5 superblock under a v6 kernel | **LegacyReadOnly** |
| Region blank (every sector all 0x00 or all 0xFF) | **FormatBlank** |
| Ephemeral key mode, and the region carries no "provisioned" marker | **FormatEphemeralScratch** |
| Everything else: I/O error after three retries, auth failure under provisioned mode, foreign or unknown format | **Volatile(reason)** |

In the **Volatile** case the RAM volume is used, `FsHealth` is degraded, the PHI gate is
closed, and the SD region is untouched until an operator runs `format fs CONFIRM` or
`fs salvage`.

Rejected alternatives:
- **Halt boot in HIPAA mode on any mount problem.** Rejected because it bricks a remote device on one bad sector and interacts badly with FAULT's reset loop.
- **Keep auto-format but log it.** Rejected because the audit trail that would evidence the format is on the formatted volume.

The v5 bridge cannot tell "last boot's ephemeral scratch" from "a provisioned volume under
a mis-flashed image". Both look like undecryptable ciphertext. The bridge therefore writes
a cleartext 8-byte marker (`PROV` or `EPHM` plus version) into the unused tail of the
4 KiB superblock sector *after* encryption (bytes 4088..4096). Nothing covers that region:
the HMAC covers `buf[..32]` (`fs.rs:849`) and the v5 reader never inspects it. An
ephemeral-mode boot that sees `PROV` refuses to auto-format. An attacker who flips the
marker only causes a refusal, which is safe.

### D2. Error taxonomy and a health contract

- `FsError` gains the following variants. `UnsupportedBackend` stays reserved for "no such backend".

  | Variant | Value | Meaning |
  |---|---|---|
  | `Io` | 17 | retryable media error |
  | `ReadOnly` | 18 | |
  | `Integrity` | 19 | AEAD or seal digest mismatch on read |
  | `QuotaExceeded` | 20 | |
  | `Busy` | 21 | re-entrant call |
  | `NoLogSpace` | 22 | replaces the `NoDirentSpace` overload at `fs.rs:1040-1042` |

- The exhaustive matches that must change are `fs_error_name` (`fs.rs:446-466`), `syscall.rs:1476-1489` (`fs_err_to_errno`: EIO, EROFS, EBADMSG, EDQUOT/ENOSPC, EBUSY) and `cli.rs:34189-34208` (`fs_error_label`, plus hints at `cli.rs:34229`). The arms at `cli.rs:15039`, `15190`, `15231` and `22799` that treat `UnsupportedBackend` as "storage unavailable" are reviewed so that they now also cover `Io` and `ReadOnly`.
- Health is published through the new contract **C-FSHEALTH** (see Contracts): `fs::health()`, `fs::last_mount_report()`, `fs::io_counters()` and `fs::phi_store_ready()`.
- `fs.rs` does **not** call `audit` internally. Audit's flush path writes back into the FS (`audit.rs:517-519` warns about this re-entrancy). Instead, `main.rs` emits the audit event and UART line from the `MountReport` after `audit::init_persist()`. AUDIT moves that call to right after `fs::init`. A pure `fs::mount_report_audit_fields()` makes the mapping host-testable.

### D3. At-rest cryptography: XTS-AES-256 for data, AES-256-GCM for metadata (the scope decision)

The scope asked for a decision between "wire disk_crypto AES-GCM" and "XChaCha20-Poly1305
per extent". Both were evaluated and **neither is taken as-is**.

- **Wire `disk_crypto.rs` — rejected.**
  - Its sectors are 4096→4124 bytes (12-byte nonce plus 16-byte tag). They do not map onto 512-byte LBAs without a translation layer.
  - An in-place AEAD rewrite is not crash-atomic. EFS2 rewrites the audit tail sector on every append (`op_write_file_chunk` → `write_data_at` RMW, `fs.rs:2380-2394`). A torn 8-sector write fails authentication and loses the *already committed* bytes in that block, which is a durability regression.
  - Its key lifecycle depends on `keystore::wrap` with a software backend (ROT scope).
- **Per-extent XChaCha20-Poly1305 or AES-GCM — rejected for Phase B.** It needs copy-on-write, otherwise it has the same torn-rewrite problem. CoW of a 64 KiB unit per audit append means about 64 KiB of SD writes per entry, which is unacceptable microSD wear. CoW at 4 KiB fragments the 64 KiB unit allocator (`alloc_units`, `fs.rs:1268-1285`) and every file's extent list. It stays open as an owner decision (O1) if physical-tamper integrity of *live* random-access files becomes in scope. `SECURITY.md` currently puts physical access out of scope.
- **Per-write IV range map in records — rejected.** A crash between the data write and the record leaves the RMW'd sector decryptable only under the uncommitted IV, which garbles committed bytes. RAM also grows with the number of writes.
- **Chosen: XTS-AES-256 per 512-byte sector for data.**
  - Tweak = data-area sector index, as 128-bit little-endian (IEEE 1619-2007; NIST SP 800-38E).
  - It is length-preserving and needs no metadata, so crash semantics stay sector-atomic exactly as today.
  - The P1⊕P2 leak disappears. A rewrite only reveals *which* 16-byte blocks changed, the industry-standard FDE residual (dm-crypt, FileVault).
  - A ciphertext bit-flip garbles its 16-byte block unpredictably instead of flipping a chosen plaintext bit.
- **Chosen: AES-256-GCM with a fresh random 96-bit nonce per metadata write** (superblock copies and every log record; SP 800-38D).
  - The nonce is stored in the cleartext record header.
  - AAD = magic ‖ version ‖ key_epoch ‖ slot.
  - It replaces both the ChaCha XOR and the HMAC on metadata, and the tag is 16 instead of 32 bytes.
  - A GCM invocation counter per key epoch lives in the superblock; `fs rekey` is forced at 2^30.
- **Why AES rather than ChaCha.**
  - `rustc --print cfg --target aarch64-unknown-none -C target-cpu=cortex-a72` (the flag set in `.cargo/config.toml:7`) reports `target_feature="aes"` and `"sha2"`. The already-locked RustCrypto `aes 0.8.4` and `polyval` therefore compile to ARMv8 AES/PMULL instructions. RK3588's A76/A55 implement FEAT_AES (board-verify: EFS2-5 `fs bench`).
  - AES-XTS and AES-GCM are FIPS-approved algorithms, which matches what `CRYPTO_MODULE_STATEMENT.md:125` and CR-001 already promise. ChaCha20-Poly1305 is flagged "not FIPS" at `CRYPTO_MODULE_STATEMENT.md:42`.
  - It removes the scalar `chacha20_block` loop and the `enable_dit()` call (`fs.rs:283`), which is a no-op on A76 anyway (review critic, DIT row).
- **Key schedule.** The IKM comes from `key_hierarchy::derive_key_32(b"nexusai-efs2-v6-root")`, or is random in ephemeral mode. `HKDF-SHA256(salt = volume_salt[32] ‖ key_epoch, ikm)` expands to `xts-k1`, `xts-k2`, `meta-gcm` and `seal-hmac`. The superblock body is GCM-sealed under a salt-independent key, `derive_key_32(b"nexusai-efs2-v6-sb")`, so the salt can be read before the volume keys exist.
- **Format = logical crypto-erase.** `format` draws a new salt and overwrites **both** superblock copies, so the old volume keys cannot be re-derived even under the same provisioned seed. Residual risk: stale FTL pages of an old superblock, together with the root seed that is currently compiled into the kernel image on the same card (storage-fs-ota-08, ROT), defeat this against a chip-off attacker. The plan says so plainly instead of claiming a secure wipe.
- **Implementation.** A new pure module `src/kernel/efs2_crypto.rs` depends only on `aes`, `aes-gcm`, `hkdf` and `sha2`/`hmac` (all already in `Cargo.lock`) plus an injected RNG, so it is host-mountable. `disk_crypto.rs` is deleted (O11); its UCF evidence is re-pointed.

### D4. Integrity of file data: sealed-object digests instead of per-sector tags

Small files (≤ `INLINE_MAX`: `/etc/*`, `/ota/state.bin`, agent tools) already live *inside*
log records (`fs.rs:2133-2148`), so under v6 they are GCM-authenticated.

Extent-backed whole-file writes get a **seal**: `HMAC-SHA256(seal_key, size ‖ plaintext)`
stored in the committing record. These are `write_large_fresh` (`fs.rs:2163`),
`op_write_file_fresh` (`fs.rs:2230`, reached from `upsert_file_path`, which is exactly the
DICOM `store_dataset` path at `dicom_scp.rs:1297`) and a new explicit
`fs::seal_path(path)` for chunk-written objects after staging completes.

Rules:
- Any later chunk write, truncate or extend clears the seal in `apply_record`.
- A whole-file read (`op_read_file`, `fs.rs:2519`) of a sealed file verifies the digest and returns `FsError::Integrity` on mismatch.
- `read_file_chunk*` does not verify (documented); `fs verify` does.
- The live `audit.chain` segment stays unsealed. It has its own hash chain (AUDIT); AUDIT seals `.prev` on rotation.

### D5. Format v6 on-disk layout (outline; byte offsets fixed during expansion)

```text
region = [SB-A 4 KiB][SB-B 4 KiB][log half 0][log half 1][extent data area]
SB   : cleartext hdr {magic "EFS2", version 6, key_mode marker, sb_seq u64, nonce[12]}
       ‖ GCM(sb_key){region_sectors, log_records_per_half, active_half, generation,
                     volume_salt[32], key_epochs[2], gcm_invocations, format_count,
                     last_format_reason, prev_volume_id[8], lifetime bytes/records written}
       ‖ tag[16]                       (written alternately A/B; mount picks highest valid sb_seq)
REC  : cleartext hdr {magic "EFR6", nonce[12]} ‖ GCM(meta_key, AAD=magic‖epoch‖half‖slot){
         seq, generation, type, flags, inode, parent, name_len, name[MAX_NAME_LEN=80],
         size, mode, mtime_unix u64 (0 = unknown), key_epoch, seal_flag, seal[32]?,
         inline | extents | rename payload } ‖ tag[16]
DATA : XTS-AES-256(k1,k2), tweak = (lba - data_base) as u128 LE
```

The log is split into two halves. Records append to the active half. When it fills,
`checkpoint_log` writes the live state into the **other** half under `generation + 1`,
flushes, and only then writes a superblock copy naming the new half, which is the atomic
commit. A crash before that superblock write leaves the old half fully intact.

This replaces the current order, superblock first (`fs.rs:1043-1044`), which is the source
of the silent empty/partial mount. Effective log capacity halves: 64 MiB, or 16384 records
per half at the 128 MiB cap, still ≥ `MAX_DIRENTS` plus fragmentation chains. The
live-state guard at `fs.rs:1031-1042` compares against the half and returns `NoLogSpace`.

`MAX_NAME_LEN` rises from 32 to 80 so that DICOM SOP-UID filenames (≤ 64 + ".dcm") fit.
The RAM cost is 8192 dirents × about 90 B, roughly 740 KiB.

### D6. v5 → v6: read-only legacy mount plus an export/reformat runbook, no in-place migration

A v6 kernel keeps the v5 decoder (ChaCha XOR + HMAC, the current `crypt_sectors`,
`read_superblock` and `read_record`) in `src/kernel/efs2_legacy_v5.rs`, **read-only**.
Operators pull `/var/log/audit.chain*`, `/rec/dicom/*` and `/etc/*` over SFTP (or with
`tools/efs2_tool.py extract` against a card image), then run `format fs CONFIRM`, which
creates v6 with a fresh salt, and restore.

In-place streaming re-encryption is rejected. It is not idempotent (an XTS-vs-XOR sector
cannot be told apart after a crash) and it needs a journalled cursor, while no production
PHI volumes exist yet.

Sequencing rule: **Phase A ships in a v5 release before v6.** An OTA rollback from v6
then lands on a bridge kernel that never auto-formats a non-v5 or foreign region, and the
v6 cleartext header is recognised as `Foreign`. Without the bridge, a rollback to today's
kernel would format a v6 volume.

### D7. Durability: ordered flushes, re-driven writes, read-back verify

This consumes **C-BLK** `flush()`. Ordering: data sectors → `flush` → record → `flush`
before a mutation returns `Ok`. A checkpoint is records → `flush` → superblock copy →
`flush`. Backend semantics:

| Backend | `flush()` |
|---|---|
| virtio | negotiates `VIRTIO_BLK_F_FLUSH` (feature bit 9) and issues `VIRTIO_BLK_T_FLUSH` (type 4) |
| DWMMC | waits for DAT0 not-busy, then sends CMD13 and checks the R1 bits: `READY_FOR_DATA` (8), `CURRENT_STATE` = tran, and no `OUT_OF_RANGE`/`ADDRESS_ERROR`/`WP_VIOLATION`/`CC_ERROR`/`ERROR`. The driver never enables the SD cache extension (CMD48/49), so "programmed" means committed. |

FS-level retry: a failed write re-drives the **identical** ciphertext buffer up to twice.
XTS is deterministic and each record is a whole-slot replace, so the retry is idempotent.
Log records and superblock copies are read back and compared after writing (O12).

A three-strikes counter of consecutive write failures moves the volume to
`ReadOnly(WriteFailures)` and calls `supervisor::report_fault(ServiceId::Storage)`.
Read-only persists until `fs remount rw`.

### D8. Quota and reserved system space

A compile-time policy table in `fs.rs`, overridable through new `branding.yaml` keys:
- **System class** (`/var/log`, `/ota`, `/etc`): may draw from a reserve of 256 inodes and 64 MiB of units.
- **`/rec`**: capped at 80 % of data units and 3500 inodes.
- **Everything else**: shares the remainder.

Accounting is per top-level directory. It is rebuilt at replay by walking dirents and
maintained in `op_create_node`, `op_delete_node` and the growth paths. Exceeding a limit
returns `FsError::QuotaExceeded`. DICOM already maps any store failure to
`STATUS_REFUSED_OUT_OF_RESOURCES` (`dicom_scp.rs:1215`), so MED needs no change.

### D9. fsck, salvage and the host tool

- **On-device `fs fsck [--data]`** re-runs `replay_log` plus `validate_replayed_state` read-only. It reports orphan extents, the torn tail, mid-log gaps and unsealed or unverifiable files. `--data` verifies every seal.
- **`fs salvage`** replays past bad slots, applying only records that validate against the running state, and mounts the result read-only.
- **`fs salvage commit CONFIRM`** writes that state as a checkpoint into the other log half. It reuses the D5 checkpoint path exactly, so there is no second writer.
- **`tools/efs2_tool.py`** (`fsck | dump | extract | corrupt`) works on a dd image of the region, with the seed and identity (reusing `derive_provisioned_fs_key` from `tools/stage_nexusai_fs_image.py:134`) and Python `cryptography` AES-XTS/AES-GCM. It serves as the backup/restore and forensic tool, and as the offline fsck.

### D10. Permissions: declare a single-principal store

EFS2 is a kernel-privileged, single-principal store. `chmod` bits remain advisory metadata
(documented as such). `chown_path` (`fs.rs:3058-3070`) has **no callers** anywhere in `src/`
or `micropython_port/`. The only other `chown` reference is the command-name list at
`cli.rs:2277`, and there is no handler behind it. So the pretend-success API is deleted, and
`chown` gets an explicit refusal line in place of an unhandled name (O8).

A new `fs::path_class(path) -> PathClass {System, Audit, Phi, User}` is the hook that
AUDIT (protect `/var/log/audit.*`), AGENT/PYGUI (sandbox FsWrite policy) and CONSOLE use to
refuse writes to protected paths. Enforcing Unix modes keyed to RBAC subjects is rejected:
there is one kernel principal and every caller runs at EL1.

### D11. Things deliberately not done

- TRIM on every extent free. SD discard below allocation-unit granularity is ignored or slow, so it is done only for runs ≥ 4 MiB, batched at checkpoint.
- Rotating the log start per format. SD FTLs level wear internally; the real lever is write amplification: the audit sidecar delete+create costs two records per flush (AUDIT).
- Per-file keys (FBE-style), deferred to ROT, because without non-remanent key storage they do not give real per-file crypto-erase.

---

## Contracts

**Produced — C-FSHEALTH (new; owner EFS2; module `src/kernel/fs.rs`, pure policy in `src/kernel/efs2_policy.rs`):**
```rust
pub enum FsHealth { Healthy, ReadOnly(RoReason), Volatile(VolatileReason), LegacyReadOnly }
pub enum RoReason { WriteFailures, MidLogCorruption, ReplayValidation, MediaRemoved,
                    WriteProtected, BlobOverlap, RngUnhealthy, Operator }
pub enum VolatileReason { EphemeralKeyMode, NoPersistentBackend, SuperblockIo,
                          SuperblockAuthFailed, ForeignRegion }
pub enum MountOutcome { Mounted, FormattedBlank, FormattedEphemeralScratch, FormattedOperator,
                        LegacyReadOnly, DegradedReadOnly(RoReason), Volatile(VolatileReason) }
pub struct MountReport { pub backend: StorageBackendKind, pub outcome: MountOutcome,
    pub sb_copy: u8, pub generation: u32, pub records_replayed: u32, pub torn_tail: bool,
    pub io_retries: u16, pub format_count: u32, pub prev_volume_id: [u8; 8] }
pub struct FsIoCounters { pub read_errors: u32, pub write_errors: u32, pub retries: u32,
    pub flushes: u32, pub bytes_written: u64, pub records_written: u64 }
pub fn health() -> FsHealth;
pub fn last_mount_report() -> MountReport;
pub fn io_counters() -> FsIoCounters;
pub fn phi_store_ready() -> Result<(), FsHealth>;   // Ok only: Healthy + persistent backend + provisioned key mode
pub fn mount_report_audit_fields(r: &MountReport) -> (AuditActionTag, &'static str, bool); // pure
pub fn seal_path(path: &str) -> Result<[u8; 32], FsError>;
pub fn verify_path(path: &str) -> Result<(), FsError>;          // Integrity on mismatch
pub fn path_class(path: &str) -> PathClass;                       // System | Audit | Phi | User
// FsError gains Io=17, ReadOnly=18, Integrity=19, QuotaExceeded=20, Busy=21, NoLogSpace=22
```
Consumers:
- **AUDIT**: health, the error classes, the `/var/log` reserve and `seal_path` for `.prev`.
- **MED**: `phi_store_ready`.
- **FAULT**: the degraded escalation.
- **CONSOLE/AGENT**: add `format`, `fs salvage commit`, `fs rekey` and `fs remount` to the privileged, never-delegable verb set.
- **OTA**: `path_class` for `/ota`.

**Consumed:**
- **C-BLK (owner OTA).** EFS2 needs `read_blocks`, `write_blocks`, `flush` and `capacity_sectors` as sketched, with `BlkError::{Io, Timeout, OutOfRange, NotPresent}` mapped to `FsError::{Io, Io, Corrupted, Io + VolatileReason/RoReason::MediaRemoved}`. **Adaptation requested:** two *defaulted* trait methods, so existing implementors are unaffected:
  - `fn discard_blocks(&self, lba: u64, count: u64) -> Result<(), BlkError> { Ok(()) }` — used for TRIM (EFS2-14) and erase (EFS2-13);
  - `fn media_state(&self) -> MediaState { MediaState::Present }`, with `MediaState { Present, Removed, WriteProtected }` — CDETECT and CSD write-protect (EFS2-9).

  EFS2 also needs `flush()` to carry the *real* semantics listed in D7, not a no-op. If OTA lands C-BLK with flush as a no-op, EFS2-8 implements the virtio and DWMMC bodies. The RAM disk (`fs.rs:700-732`) and the host mocks (`tests/kernel_unit_tests.rs:2377-2594`) implement the trait.
- **C-TIME (owner TIME).** `wallclock::now_unix_secs()` and `quality()` feed the persisted `mtime_unix` (0 when `Unset`) in EFS2-16. `fs_clock` (`fs.rs:745-749`, `2084-2090`) is deleted.
- **C-ENTROPY (owner ENT).** `rng::require_healthy()?` is called before drawing a volume salt (format), a GCM nonce (every record and superblock write) and a rekey. If it fails, the volume is `ReadOnly(RngUnhealthy)` rather than writing with a weak nonce.
- **C-FAULT (owner FAULT).** `supervisor::report_fault`/`heartbeat` with a new `ServiceId::Storage`. `supervisor.rs:4-11` currently has no storage id, so FAULT adds it or EFS2-2 adds it under FAULT's module layout.
- **C-SVC (owner SVC).** EFS2-20 adds an FS re-entrancy guard, because `service_pump` from `PythonVmHook`/`InferenceCallback` creates new paths into `fs::*` (for example a DICOM C-STORE during a script).
- **C-UCFCHECK (owner TRUTH)** for EFS2-19. **C-AUDITSHIM (owner CI)** for the host audit-event assertions.

---

## Tasks

### Phase A — v5-compatible bridge release (no on-disk format change)

**EFS2-1 — Error taxonomy: `FsError::Io`/`ReadOnly`/…, and never format on an I/O error**
- **Files:** `src/kernel/fs.rs` (`FsError`, `fs_error_name`, `disk_read`/`disk_write` at 786-828, `read_superblock` 862, `replay_log` 1863, `mount_or_format` 2767), `src/kernel/syscall.rs:1476-1489`, `src/kernel/cli.rs:34189-34240` (plus the `UnsupportedBackend` arms at 15039/15190/15231/22799), `tests/kernel_unit_tests.rs` (mock `blk_virtio`/`blk_dwmmc` at 2377-2594).
- **Approach:**
  - Add the six variants from D2.
  - Map driver `Err(())` to `FsError::Io`; keep `UnsupportedBackend` only for "no backend".
  - In `mount_or_format`, distinguish `Io` from `Corrupted`. On `Io`, retry the failing read up to three times; if it persists, return `Err(Io)` *without* calling `format()`.
  - `set_backend` records a pending persistent backend so `format fs CONFIRM` can still target it (see EFS2-2).
  - Add fault-injection hooks to the host mocks: `test_fail_reads_at(lba, n)`, `test_fail_writes_after(n)` and `test_cut_power_after_writes(n)`. The last one silently drops all later writes and returns errors, simulating a power cut.
- **Tests (host):** `fs_mount_read_error_does_not_format`, `fs_log_slot_read_error_does_not_format`, `fs_io_error_maps_to_io_not_unsupported_backend`, `fs_errno_mapping_covers_new_variants`.
- **Size:** M. **Depends on:** — (CI host job).

**EFS2-2 — Mount policy, MountReport, bridge marker, degraded read-only / volatile modes, format audit**
- **Files:** new `src/kernel/efs2_policy.rs` (pure); `src/kernel/fs.rs` (`mount_or_format` → `decide_mount`; the `read_only` flag checked by every `op_*` mutator; mid-log probe in `replay_log`; `format()` carries `format_count`/`prev_volume_id` forward when the old superblock is readable; cleartext `PROV`/`EPHM` marker in superblock bytes 4088..4096 at `write_superblock` `fs.rs:842-854`); `src/main.rs:2504-2545` (boot: print `nexusai: fs mount outcome=<...> backend=<...> gen=<...> replayed=<...>`, replacing the ambiguous comment at 2516; on `Volatile`, fall back to RAM *without* losing the pending SD backend; emit the audit event after `audit::init_persist()` at 2602); `src/kernel/cli.rs` (new top-level `fs` command with `status`; `handle_format_command` 25378-25396 emits an audit event and prints the outcome); `tests/kernel_unit_tests.rs` (register `efs2_policy.rs` via `#[path]`; a `#[cfg(test)]` key-mode override beside `TEST_LOG_SECTORS_OVERRIDE`, `fs.rs:912`).
- **Approach:**
  - Implement the D1 decision table as a pure function over plain enums, so it is exhaustively table-tested.
  - **Mid-log detection:** after the first invalid slot k, probe slots k+1..k+8. A valid current-generation record with seq > last means `MidLogCorruption`. Re-run replay limited to the prefix before k and mount it read-only if `validate_replayed_state` passes.
  - `validate_record` failure → `DegradedReadOnly(ReplayValidation)` on the valid prefix.
  - The audit event uses a new `AuditAction::StorageLifecycle` variant, agreed with AUDIT; the fallback is `DataDelete` with resource `fs:volume-format`. It is emitted for every non-`Mounted` outcome and for operator formats.
  - `supervisor::report_fault(ServiceId::Storage)` fires on `ReadOnly`/`Volatile`.
  - `ephemeral-random` mode keeps formatting scratch volumes every boot, but with a visible line `fs: ephemeral key mode — volume is scratch, formatted`, and it refuses when the marker reads `PROV`.
- **Tests:**
  - Host: `efs2_policy_decision_table_exhaustive`, `fs_mid_log_corruption_mounts_prefix_read_only`, `fs_invalid_nonblank_superblock_is_not_formatted`, `fs_blank_region_formats_with_report`, `fs_ephemeral_mode_formats_scratch_and_reports`, `fs_ephemeral_mode_refuses_prov_marker`, `fs_read_only_mode_rejects_mutations`, `fs_operator_format_targets_pending_backend`, `fs_mount_report_audit_fields_mapping`.
  - QEMU: EFS2-18.
- **Size:** M. **Depends on:** EFS2-1; FAULT (`ServiceId::Storage`, soft); AUDIT (`init_persist` ordering, soft).

**EFS2-3 — Key-mode / seed consistency (resolves synthesis contradiction #2)**
- **Files:** `build.rs:93-94` and its strategy/seed handling; `src/kernel/fs.rs:142-148` (`configured_key_persistence_mode`), `fs.rs:172-213` (`init_encryption`); `tests/kernel_unit_tests.rs`.
- **Approach:**
  - `build.rs` refuses to build when a provisioning seed is embedded but the strategy is not `provisioned-hmac`, unless the explicit dev escape `NEXUSAI_ALLOW_SEED_WITH_EPHEMERAL_FS=1` is set (O7).
  - At runtime, `init_encryption` in `hipaa_mode` returns `Err` for `EphemeralRandom`. The HIPAA gate (`main.rs:2453`) currently checks only seed presence, and this closes the strategy gap.
  - `key_persistence_boot_note` (`fs.rs:240-249`) gains `hipaa=<0|1>`.
- **Tests (host):** `fs_key_mode_seed_strategy_matrix` covers the four seed-by-strategy combinations × `hipaa_mode`, with the override hooks from EFS2-2.
- **Size:** S. **Depends on:** EFS2-2.

**EFS2-4 — PHI-store gate for the medical listeners**
- **Files:** `src/kernel/fs.rs` (`phi_store_ready()`), `src/main.rs:3900-3960` (before `mllpd::init`, `dicom_scp::init`, `ieee11073d::init`, and the FHIR init site behind `fhir-r4`), `docs/ondevice_handbook/medical.md`.
- **Approach:**
  - Under `hipaa_mode`, a listener whose feature is enabled does not bind unless `phi_store_ready()` is Ok. The boot prints `nexusai: <listener> not started — PHI store not persistent (<health>)` and emits a `ConfigChange` audit entry.
  - Outside HIPAA mode it binds with a warning line.
  - MED owns any later listener, and is asked to call the same API.
- **Tests:**
  - Host: `fs_phi_store_ready_matrix`.
  - QEMU: `make test-medical-e2e` must still pass. It uses a virtio disk and a provisioned seed (`tools/medical_test_env/run_e2e.sh:104-113`).
  - New negative QEMU case in EFS2-18: boot without a disk, then grep for the refusal line.
- **Size:** S. **Depends on:** EFS2-2; MED (coordination).

**EFS2-15 — Disk-blob / FS-region overlap guard (APPX storage-fs-ota-v04)**
- **Files:** `tools/append_pack_to_image.py` (new `--fs-base-lba`, default 8388608; hard error when `end_lba` > base, computed at line 129); the `Makefile` image targets at 4917-4969 and 5049-5090 plus `stage-tts-blob` 5004-5030, which pass the flag explicitly; `build.rs:1270-1301` (compile-time error if any `NEXUSAI_*_BLOB_LBA` ≥ 8388608); `src/kernel/fs.rs:348-353` (fix the comment to name the real guards) and `set_backend(DwmmcSd)` (read the header sector at each build-time blob LBA, compute its end, and mount `ReadOnly(BlobOverlap)` if any end > `FS_SD_BASE_LBA`); new `tests/python/test_append_pack_fs_guard.py`.
- **Tests:** Python unit test of the tool; host `fs_blob_overlap_forces_read_only` with the mock `blk_dwmmc` holding a fake blob header.
- **Size:** S. **Depends on:** —.

**EFS2-17 — `storage.rs` honesty (storage-fs-ota-18)**
- **Files:** `src/kernel/storage.rs:462-500` (`mount` output names `simulated (no block attach)`), `src/kernel/cli.rs` (storage help text), `README.md:99,112-113`, `Makefile:3744` (the test-cli grep already expects `kind=simulated`; it is extended to the new wording).
- **Tests:** QEMU `make test-cli`.
- **Size:** S. **Depends on:** TRUTH (wording coordination).

**EFS2-20 — FS re-entrancy guard**
- **Files:** `src/kernel/fs.rs:2843-2936` (`GlobalFs::with_mut`/`with_ref`, `with_mut_commit`).
- **Approach:** An `FS_BUSY` atomic makes a re-entrant `with_mut` return `FsError::Busy` instead of aliasing the `UnsafeCell` (`fs.rs:2856-2864`). Callers reached through SVC's `service_pump` from a VM hook or inference callback (DICOM/MLLP store) already treat store failure as a retryable refusal.
- **Tests (host):** `fs_reentrant_mutation_returns_busy`.
- **Size:** S. **Depends on:** SVC (`C-SVC` origins).

**EFS2-18 — QEMU `make test-efs2` (created in Phase A, extended later)**
- **Files:** `Makefile` (new target modelled on `test-ota-delivery` at 3803-3857: provisioned seed, a 64 MiB scratch virtio image in `$(STATE_DIR)`, several QEMU boots on the same image), `tools/efs2_tool.py` (`corrupt` subcommand for the image; full tool in EFS2-11).
- **Approach and expected output by phase:**
  - **Phase A:**
    - Boot 1 writes `/t/a` and prints `fs status`; the transcript shows `outcome=formatted-blank`.
    - Boot 2 reads it back with `outcome=mounted`.
    - The host then flips a byte in log slot 1 via `efs2_tool.py corrupt --slot 1`.
    - Boot 3 must print `outcome=degraded-read-only reason=mid-log-corruption` and `cat /t/a` must still work.
    - The host zeroes the superblock sector plus garbage; boot 4 must print `outcome=volatile reason=superblock-auth-failed` and not rewrite the region, verified by a host SHA-256 of the region before and after.
    - A disk-less boot checks the EFS2-4 refusal line.
  - **Phase C** adds a kill -9 power-cut loop: 20 iterations of 400 `append /t/log <n>` lines, QEMU killed at a random time with `-drive cache=directsync`. After each kill, the next boot's `fs fsck` must print `fsck: clean`, and the host checks that `/t/log` is a *prefix* of the sent sequence.
- **Size:** M. **Depends on:** EFS2-2 (initial), EFS2-6/EFS2-8/EFS2-11 (extensions).

### Phase B — crypto and on-disk format v6

**EFS2-5 — `efs2_crypto.rs`: XTS-AES-256 sectors, AES-256-GCM records, HKDF volume keys**
- **Files:** new `src/kernel/efs2_crypto.rs`, `src/kernel/mod.rs`, `tests/kernel_unit_tests.rs` (`#[path]` mount in the host `kernel` shim module, beside `crypto`/`rng` at 2104-2309), `src/kernel/cli.rs` (`fs bench [MiB]`, which times XTS and GCM over a RAM buffer).
- **Approach:**
  - `xts_encrypt_sector(k1, k2, tweak, &mut [u8; 512])` / `xts_decrypt_sector`, a local implementation over `aes::Aes256` (no ciphertext stealing is needed for 512-byte units; O3).
  - `seal_record(key, aad, &mut body) -> (nonce, tag)` / `open_record(...)` via `aes_gcm::Aes256Gcm::encrypt_in_place_detached`, so no Vec is allocated. The existing `crypto::encrypt_aes256_gcm` (`crypto.rs:230`) allocates.
  - `derive_volume_keys(ikm, salt, epoch) -> VolumeKeys` (HKDF-SHA256, `Zeroize` on drop).
  - The nonce source is an injected `fn(&mut [u8]) -> Result<(), RngError>` that wraps `rng::require_healthy` plus `getrandom`.
- **Tests (host):** `efs2_crypto_xts_ieee1619_vectors_10_to_14` (XTS-AES-256, 512-byte data units, IEEE Std 1619-2007 Annex B), `efs2_crypto_xts_rewrite_does_not_leak_xor` (C1⊕C2 ≠ P1⊕P2 for an append-style RMW), `efs2_crypto_zero_sector_not_keystream`, `efs2_crypto_gcm_tamper_and_aad_slot_binding`, `efs2_crypto_nonce_fresh_per_seal`, `efs2_crypto_volume_keys_salt_separation`.
- **Board:** `fs bench 64` throughput.
- **Size:** M. **Depends on:** ENT (`C-ENTROPY`).

**EFS2-6 — On-disk format v6 (superblock A/B, ping-pong log, AEAD records, XTS data, name length 80, seal and mtime fields)**
- **Files:** `src/kernel/fs.rs`, throughout:
  - superblock (`fs.rs:835-891`);
  - record encode/decode (`fs.rs:945-1224`);
  - checkpoint (`fs.rs:1027-1151`);
  - data I/O (`fs.rs:1346-1489`), which switches from `crypt_sectors` to `efs2_crypto`;
  - `configure_region` (`fs.rs:2750-2758`);
  - constants (`fs.rs:316-410`; `FS_STATE_VERSION` → 6);
  - `DirEntry`/`DirListEntry` `name: [u8; MAX_NAME_LEN]`.

  Also: `src/kernel/cli.rs:46289-46326` (tab completion sized on `MAX_NAME_LEN`); `tools/stage_nexusai_fs_image.py` (v6 emitter via `cryptography` AES-XTS/AESGCM; keep `--efs-version 5` only to generate legacy fixtures); `tests/kernel_unit_tests.rs:39879-40360`, where every existing `fs_*` test must pass unchanged in intent.
- **Approach:** implement D5.
  - `write_superblock` alternates copies by `sb_seq` parity. `read_superblock` reads both and picks the highest valid.
  - `format` draws a new salt, then writes B and then A.
  - `checkpoint_log` writes into the inactive half, flushes, then commits with a superblock copy.
  - `replay_log` scans only the active half.
  - The free-list rebuild is unchanged.
  - The virtio `region_base` comes from OTA's partition decision (storage-fs-ota-04) rather than the hard 0 at `fs.rs:2799`.
- **Tests (host):**
  - All existing `fs_*` tests.
  - `fs_v6_checkpoint_power_cut_at_every_write_is_atomic`: for k in 0..N, cut power after k writes during a forced wrap; remount must equal the pre-state or the post-state exactly.
  - `fs_v6_superblock_torn_write_uses_other_copy`, `fs_v6_record_slot_reuse_fresh_nonce`, `fs_v6_format_rotates_salt_old_ciphertext_undecryptable`, `fs_v6_dicom_uid_filename_64_chars`, `fs_staged_image_mounts` (v6), `fs_v6_bridge_marker_and_foreign_detection`.
- **Size:** XL. **Depends on:** EFS2-5, EFS2-2; OTA (virtio region base); TIME (the mtime field can be zero-filled).

**EFS2-7 — Legacy v5 read-only mount and the upgrade runbook**
- **Files:** new `src/kernel/efs2_legacy_v5.rs` (the v5 superblock/record decode and ChaCha XOR moved out of `fs.rs`, read paths only); `src/kernel/fs.rs` (`LegacyReadOnly` outcome dispatches reads to the legacy decoder); new `docs/deployment/EFS2_UPGRADE.md` (export over SFTP or `efs2_tool.py extract` → flash → `format fs CONFIRM` → restore → `fs fsck`; also the version-compatibility matrix per release); `docs/ondevice_handbook/storage.md`.
- **Approach:** No automatic migration (D6). `fs status` prints `legacy-v5 read-only — export, then format fs CONFIRM (see docs/deployment/EFS2_UPGRADE.md)`.
- **Tests (host):** `fs_legacy_v5_image_mounts_read_only`, using a v5 image generated at test time by `stage_nexusai_fs_image.py --efs-version 5`, and `fs_legacy_v5_rejects_mutation`.
- **Board:** board check B1.
- **Size:** M. **Depends on:** EFS2-6.

**EFS2-12 — Sealed-object digests (data integrity for whole-file objects)**
- **Files:** `src/kernel/fs.rs` (`write_large_fresh` 2163, `op_write_file_fresh` 2230, `apply_record` 1627-1703 clears the seal, `op_read_file` 2519 verifies, new `seal_path`/`verify_path`), `src/kernel/cli.rs` (`fs verify <path>|all`).
- **Approach:** Implement D4. `upsert_file_path` (DICOM) and `create_file_path` of large content are sealed automatically. AUDIT calls `seal_path` on `audit.chain.prev`, AI on staged blobs, OTA on staged artifacts when they live in the FS.
- **Tests (host):** `fs_sealed_file_bitflip_detected_on_read`, `fs_seal_cleared_by_chunk_write`, `fs_verify_all_reports_unsealed_and_corrupt`.
- **Size:** M. **Depends on:** EFS2-6.

**EFS2-16 — Timestamps, ownership honesty, path classes (storage-fs-ota-11)**
- **Files:** `src/kernel/fs.rs` (`now_secs` 609-622 and `fs_clock` replaced by `wallclock::now_unix_secs()`; the v6 record `mtime_unix`; delete the caller-less `chown_path` 3058-3070; new `path_class`), `src/kernel/cli.rs` (`ls -l` shows ISO-8601 or `unknown`; the `chown` name at 2277 gets a handler that prints `chown: ownership not supported (single-principal kernel store)`), `docs/ondevice_handbook/storage.md`.
- **Tests (host):** `fs_mtime_persists_across_remount_when_time_set`, `fs_mtime_unknown_when_time_unset`, `fs_path_class_table`.
- **Size:** S. **Depends on:** EFS2-6; TIME (`C-TIME`).

### Phase C — media durability

**EFS2-8 — Consume C-BLK: ordered flush, re-drive, read-back verify, read-only after repeated failures**
- **Files:** `src/kernel/fs.rs` (`disk_read`/`disk_write` become calls on `&'static dyn BlockDevice`; `commit` 2333 and checkpoint get flush points; retry/verify wrapper; `FsIoCounters`); `src/drivers/blk_virtio.rs` (if OTA's C-BLK flush is a stub: negotiate feature bit 9 at `init_driver` 188-191, add `VIRTIO_BLK_T_FLUSH = 4` to the request builder at 265-285 with a zero-length data descriptor, and check the status byte); `tests/kernel_unit_tests.rs` (mocks become `BlockDevice` implementors recording an op log).
- **Approach:** implement D7.
- **Tests (host):** `fs_flush_ordering_data_then_record` (asserts the mock op log `W(data)… F W(rec) F`), `fs_checkpoint_flush_before_superblock`, `fs_write_retry_redrives_identical_buffer`, `fs_record_readback_mismatch_is_io`, `fs_three_write_failures_go_read_only`.
- **QEMU:** the EFS2-18 power-cut loop.
- **Size:** M. **Depends on:** OTA (`C-BLK`), EFS2-1, EFS2-6.

**EFS2-9 — DWMMC: write status checks, retry and downshift ladder, card detect, CSD write-protect, CID**
- **Files:** `src/drivers/blk_dwmmc.rs`:
  - header comment 16-24, replacing "rely on reformat";
  - `send_cmd_write_data` 813-878 decodes R1 error bits from `resp[0]`;
  - `write_blocks_from` 2037-2071 gets post-write CMD13 plus a retry, and CMD12 on failure;
  - reuse the read path's `next_clkdiv_rung`/`prev_clkdiv_rung` downshift (host-mirrored at `tests/kernel_unit_tests.rs:33534`, `33976`) with at most 3 attempts per chunk;
  - `CDETECT` at 0x050 (bit 0, active low) read in `media_state()`;
  - CSD bits 12/13 in `resp[3]` → `WriteProtected`;
  - store the CMD2 CID (line 1780) and decode MID/OID/PNM/PSN/MDT;
  - `DwmmcInfo` (2140) gains `write_errors`, `write_retries`, `write_downshifts`, `cdetect`, `cid`.

  Also: `src/kernel/cli.rs` (`dwmmc info` prints them). Pure R1/CID/CSD decoders are split into `src/drivers/sd_regs.rs` so they are host-mountable.
- **Tests:**
  - Host: `sd_regs_r1_error_bits`, `sd_regs_cid_decode_known_card`, `sd_regs_csd_write_protect_bits`, `dwmmc_write_retry_rung_sequence`.
  - Board: B3, B4, B5.
- **Evidence (board-verify for all):**
  - DW `CDETECT = 0x050`, `WRTPRT = 0x054`, `STATUS = 0x048`: https://github.com/torvalds/linux/blob/master/drivers/mmc/host/dw_mmc.h.
  - Card present = bit 0 clear: `dw_mci_get_cd` in `drivers/mmc/host/dw_mmc.c`.
  - Orange Pi 5/5B `&sdmmc` has no `cd-gpios` and has `disable-wp`: https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588s-orangepi-5.dtsi.
  - R1 bits (§4.10.1), CSD WP bits and CMD13: SD Physical Layer Simplified Specification, https://www.sdcard.org/downloads/pls/.
  - Whether TF-A/the skeleton pinmuxes `sdmmc_det` onto the controller is unverified; if CDETECT reads constant, `media_state` falls back to "Present".
- **Size:** L. **Depends on:** EFS2-8.

**EFS2-14 — Wear and health telemetry, batched discard (storage-fs-ota-12, APPX drivers-hardware-v04)**
- **Files:** `src/kernel/fs.rs` (lifetime `bytes_written`/`records_written` persisted in the superblock at checkpoint and on clean events; discard of freed runs ≥ 4 MiB batched at checkpoint through `discard_blocks`); `src/drivers/blk_virtio.rs` (optional `VIRTIO_BLK_F_DISCARD` bit 13 / `T_DISCARD` 11 when negotiated); `src/kernel/cli.rs` (`fs status` shows the counters, CID and an endurance estimate against the branding key `sd_endurance_tbw`); `docs/ondevice_handbook/storage.md`.
- **Reference:** virtio 1.2 §5.2, https://docs.oasis-open.org/virtio/virtio/v1.2/virtio-v1.2.html.
- **Tests (host):** `fs_counters_persist_across_remount`, `fs_discard_batched_only_for_large_runs`.
- **Size:** S. **Depends on:** EFS2-6, EFS2-9.

### Phase D — operations

**EFS2-10 — Quota and reserved system space (storage-fs-ota-v04)**
- **Files:** `src/kernel/fs.rs` (policy table, per-top-level accounting rebuilt in `replay_log` and maintained in `op_create_node` 2092, `op_delete_node` 2642, `grow_to_size` 2283, `write_large_fresh`; `capacity_summary` 2971 reports per class); `branding.yaml` + `build.rs` (keys `fs_reserve_system_inodes`, `fs_reserve_system_mib`, `fs_quota_rec_pct`, `fs_quota_rec_inodes`); `src/kernel/cli.rs` (`rec df` and `fs status` show quota use).
- **Approach:** implement D8. AUDIT turns `FsError::{Io, ReadOnly, QuotaExceeded}` from `append_file_path` (`audit.rs:660-664`) into `supervisor::report_fault` plus a UART alarm. EFS2 guarantees the reserve covers `/var/log` even when `/rec` is full.
- **Tests (host):** `fs_quota_rec_refuses_new_dataset`, `fs_reserve_lets_audit_append_when_rec_full`, `fs_quota_accounting_survives_remount`.
- **Size:** M. **Depends on:** EFS2-1; AUDIT (coordination).

**EFS2-11 — `fs fsck` / `fs salvage` and `tools/efs2_tool.py`**
- **Files:** `src/kernel/fs.rs` (fsck report struct; salvage replay that skips invalid slots and non-validating records; `salvage_commit` reuses `checkpoint_log`), `src/kernel/cli.rs` (`fs fsck [--data]`, `fs salvage`, `fs salvage commit CONFIRM`, `fs remount rw`), new `tools/efs2_tool.py` (`fsck`, `dump`, `extract --out dir`, `corrupt --slot/--sb`; keys from `--fs-key-seed` plus the identity args shared with `stage_nexusai_fs_image.py`), new `tests/python/test_efs2_tool.py`.
- **Tests:**
  - Host: `fs_fsck_clean_volume`, `fs_fsck_reports_mid_log_gap`, `fs_salvage_recovers_records_after_bad_slot`, `fs_salvage_commit_then_remount_clean`, and `fs_image_roundtrip_with_host_tool`: a Rust-written mock image is dumped to a temp file, `efs2_tool.py fsck` must print `clean` and `extract` must match (the reverse of `fs_staged_image_mounts`).
  - QEMU: EFS2-18 runs `fs fsck` after every power-cut iteration.
- **Size:** L. **Depends on:** EFS2-6, EFS2-2.

**EFS2-13 — Key epochs, `fs rekey`, crypto-erase on format, optional media erase**
- **Files:** `src/kernel/fs.rs` (superblock `key_epochs[2]`; per-inode `key_epoch`; `rekey` copies every extent-backed file into fresh extents under the new epoch with an `EXTEND(FULL)` commit, then drops the old salt; forced when `gcm_invocations` ≥ 2^30), `src/kernel/cli.rs` (`fs rekey CONFIRM`; `format fs CONFIRM ERASE` additionally issues `discard_blocks` over the whole region), `src/drivers/blk_dwmmc.rs` (CMD32/CMD33/CMD38 erase behind `discard_blocks`; board-verify erase timeout and `DATA_STAT_AFTER_ERASE` from the SCR), `docs/deployment/EFS2_UPGRADE.md` (a backup/restore and decommissioning drill: `efs2_tool.py extract` → restore via SFTP → `fs verify all`).
- **Approach:** Rekey is crash-safe because it only writes fresh extents and commits per file. Inline files re-key at the next checkpoint. The docs must state that this is logical erasure (see D3 residual) until ROT provides non-remanent key storage.
- **Tests (host):** `fs_rekey_rewrites_files_and_drops_old_epoch`, `fs_rekey_power_cut_midway_is_consistent`, `fs_format_erase_calls_discard_over_region`.
- **Size:** L. **Depends on:** EFS2-6, EFS2-9; ROT (hardware-backed follow-on only).

**EFS2-19 — Docs and UCF truth for the final state**
- **Files:**
  - `README.md:196-243` — the "never the volume" wording, the region/flash notes and the format semantics;
  - `HANDBOOK.md:75` (provisioned-hmac caveat), `HANDBOOK.md:112` ("per-block keys" → XTS/GCM wording), `HANDBOOK.md:627`;
  - `SECURITY.md:33`, `SECURITY.md:72-77`, `SECURITY.md:89` (state that audit-chain and PHI volatility under the ephemeral key are refused in HIPAA mode);
  - `docs/compliance/CRYPTO_MODULE_STATEMENT.md:125`, `docs/compliance/THREAT_MODEL.md:207-208` (AEAD applies to metadata and sealed files; XTS elsewhere);
  - `docs/compliance/LOG_RETENTION_POLICY.md`, `docs/ondevice_handbook/storage.md`;
  - `docs/compliance/UCF_CONTROLS.yaml` DP-001 (1067-1100: implementation and evidence re-pointed from `disk_crypto.rs` to `efs2_crypto.rs` plus host test names; status stays `partial` until ROT seals keys) and CR-001 (439-474: description "AES-256-XTS data / AES-256-GCM metadata"), regenerated with `python3 tools/compliance/ucf_export.py --emit` (never hand-edit `COMPLIANCE_*_CONTROLS.md`);
  - delete `src/kernel/disk_crypto.rs` and `src/kernel/mod.rs:49` (O11).
- **Tests:** `python3 tools/compliance/ucf_export.py --check` (C-UCFCHECK: evidence paths must exist).
- **Size:** M. **Depends on:** TRUTH (`C-UCFCHECK`); EFS2-6, EFS2-12, EFS2-13.

**Execution order:** EFS2-1 → EFS2-2 → {EFS2-3, EFS2-4, EFS2-15, EFS2-17, EFS2-18 (Phase A part)} → **bridge release** → EFS2-5 → EFS2-6 → {EFS2-7, EFS2-12, EFS2-16} → EFS2-8 → EFS2-9 → EFS2-14 → {EFS2-10, EFS2-11, EFS2-13} → EFS2-19. EFS2-20 lands whenever SVC's pump lands.

**Commits:** small, conventional-commit style (`fix(fs): …`, `feat(fs): …`, `test(fs): …`, `docs(fs): …`), each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. The format bump (EFS2-6) is a single commit that also updates `tools/stage_nexusai_fs_image.py` and the host tests, so no intermediate tree has a tool/kernel format mismatch.

---

## Board verification needs

Everything above except the listed items is verified on the host (fault-injecting mock block devices, the real `fs.rs`) or in QEMU (`make test-efs2`, `make test-cli`, `make test-medical-e2e`). Board time is batched into **two flashes**.

**Flash 1 — the bridge release (end of Phase A).**
- **Recipe:** `make image-orangepi-5b-llm`, using the *same* `.state/fs_key_seed.bin` as the card's current image; the seed persists across builds, `Makefile:4930-4932`. Flash with `make flash-orangepi-5b-llm`.
- **Precondition:** the image stays below LBA 8388608, so the existing v5 FS region survives the flash.

| # | Console command | Expected output | Failure means |
|---|---|---|---|
| A1 | (boot) | `nexusai: fs mount outcome=mounted backend=dwmmc-sd` and existing files present (`ls /etc/agentic`, `cat /var/log/audit.seed` works) | "formatted" → the bridge policy is wrong; do not ship |
| A2 | `fs status` | health=healthy, key mode provisioned-hmac, marker PROV, io counters 0 | |
| A3 | `format fs CONFIRM`, then `fs status`, then power-cycle | the format audit event appears first in the new chain; after the power cycle, `outcome=mounted` with `format_count` incremented | |
| A4 | the audit trail shows the format event (`cat /var/log/audit.chain \| wc` or AUDIT's verify command) | event present | the MountReport audit wiring is broken |

**Flash 2 — v6 (end of Phase C).** Same recipe on the same card; the region still holds the v5 volume from Flash 1.

| # | Console command | Expected output | Failure means |
|---|---|---|---|
| B1 | (boot), then `fs status`, then `cat /etc/agentic/agent.conf` | `outcome=legacy-v5-read-only`; `fs status` names the runbook; the cat works | a v6-writes-over-v5 regression |
| B1b | after exporting per `EFS2_UPGRADE.md`: `format fs CONFIRM`, then power-cycle | `outcome=mounted`, version 6 | |
| B2 | `fs bench 64` | XTS read and write ≥ 150 MB/s each (at least 2× the SD's 69.7 MB/s read rate), GCM ≥ 100 MB/s | HW AES not used; check the `aes` target feature and the crate backend |
| B3 | `dwmmc info` | `cdetect=0x0` with the card inserted, CID decoded (MID/PNM/serial/date plausible for the card), `write_errors=0` | constant CDETECT → `sdmmc_det` is not pinmuxed; `media_state` stays "Present"; record it |
| B4 | `dwmmc bench` data-divider override forced one rung faster than tuned, then `fs torture 64` (a debug verb, compiled in only with a new `fs-test-hooks` Cargo feature that the board image target adds for this flash only), then `dwmmc info` | `write_retries` > 0 and `write_downshifts` ≥ 0, with `fs fsck` printing `fsck: clean` | the retry ladder is not engaging, or data corruption |
| B5 | `fs torture 16` in a loop while pulling power 10 times (manual, or SOAK's relay once available); after each boot `fs fsck` | `fsck: clean` and `outcome=mounted` every time | any other result is a durability bug; archive the transcript under SOAK's evidence path |
| B6 | `format fs CONFIRM ERASE` | completes within the erase timeout; a subsequent `fs status` works | erase timeout, or the card rejects CMD38 |
| B7 | medical build only (`LLM_BOARD_FEATURE` plus `medical-device`, coordinated with MED's 5B image) | listeners bind with a healthy FS; after `fs remount ro` (test hook) and a reboot with the provisioned mode forced off, `dicom_scp not started — PHI store not persistent` | |

A single transcript per flash is archived by SOAK's evidence mechanism (board-v04).

---

## Open decisions for the owner

1. **O1 — Data cipher.** XTS-AES-256 per sector plus sealed-object digests (recommended; D3/D4), versus per-4 KiB-block AEAD with CoW (integrity on live random-access files; about XL; microSD wear and fragmentation), versus Adiantum/HCTR2 wide-block. *Recommend XTS now; revisit CoW-AEAD only if physical tamper enters the threat model.*
2. **O2 — Metadata AEAD.** AES-256-GCM with random nonce (recommended: FIPS-approved algorithm, HW AES, matches CR-001) versus XChaCha20-Poly1305 (no nonce budget, not FIPS) versus AES-GCM-SIV (nonce-misuse resistant, needs a new crate).
3. **O3 — XTS implementation.** A local 512-byte-unit XTS over the already-vendored `aes` crate, verified by IEEE 1619 vectors 10–14 (recommended; no new SOUP), versus the `xts-mode` crate (new SOUP and cargo-deny entry).
4. **O4 — v5→v6 path.** Read-only legacy mount plus the export/reformat runbook (recommended), versus in-place streaming re-encryption (crash-unsafe without a journal; no production PHI volumes exist).
5. **O5 — Auto-format policy.** Blank media and ephemeral scratch only; everything else operator-gated (recommended).
6. **O6 — Behaviour on an unmountable volume.** RAM volatile volume with a degraded health flag and closed PHI gate (recommended), versus halting boot in HIPAA mode.
7. **O7 — Seed/strategy mismatch.** A build-time error with an explicit dev escape variable (recommended), versus silently deriving the FS mode from the root key source.
8. **O8 — Permissions model.** Single-principal store plus `path_class()` enforced by the consumers (recommended), versus RBAC-keyed owner/mode enforcement in `fs.rs`.
9. **O9 — `MAX_NAME_LEN` 80 in v6** (recommended; DICOM UID filenames), versus hashing UIDs to 32-byte names in `dicom_scp.rs`, which loses operator readability.
10. **O10 — Quota defaults.** Reserve 256 inodes and 64 MiB for `/var/log`, `/ota`, `/etc`; `/rec` ≤ 80 % of units and ≤ 3500 inodes (recommended; tunable in `branding.yaml`).
11. **O11 — `disk_crypto.rs`.** Delete it (recommended; dead, and its format does not fit), versus keeping it as a reference for ROT's future wrapped volume key.
12. **O12 — Read-back verification of records and superblock.** On by default (recommended; about one 4 KiB read per mutation, catches silent SD write failures), versus debug-only.
13. **O13 — Ping-pong log halves**, which halve effective log capacity. Accept (recommended); the alternative is a separate checkpoint area sized to `MAX_DIRENTS`.

---

## Risks

- **Format bump invalidates every existing volume.** Models staged in the FS, provisioned `/etc` configs and audit history must be exported and restored (EFS2-7 runbook). On the owner's board this costs one re-stage cycle.
- **OTA rollback across the format boundary.** An older kernel that auto-formats would destroy a v6 volume. The mitigation is strictly sequencing Phase A first (D6); OTA should also add a minimum-compatible-kernel field (documentation-dx-09's OTA half, reassigned to OTA).
- **The interim window stays open until v6 lands.** Until EFS2-6 lands, a crash mid-checkpoint still mounts an empty or partial volume silently. Phase A only detects mid-log corruption. The window is one checkpoint every log wrap; with the 32768-record log and the audit sidecar's two records per flush, that is roughly every 10k audit entries.
- **Dependence on ENT.** GCM nonces and volume salts need a healthy RNG. If ENT slips, HIPAA-mode formats and writes would be refused (`ReadOnly(RngUnhealthy)`), which is the correct fail-closed behaviour but a usability hit.
- **Performance is assumed, not measured.** HW AES is assumed from `target_feature="aes"` at cortex-a72, but the `aes` crate's aarch64 backend selection on `target_os = "none"` goes through `cpufeatures`' compile-time path and must be confirmed (EFS2-5 `fs bench`, board check B2). Sealing a multi-GiB staged blob costs one SHA-256 pass.
- **Coupling to OTA.** `C-BLK` and the virtio partition map (storage-fs-ota-04) must land before EFS2-6 freezes where the region starts on virtio. Otherwise EFS2 would ship a v6 layout that overlaps the BCB at LBA 16383 on QEMU disks.
- **CI and toolchain coupling.** `tools/stage_nexusai_fs_image.py` v6 and `tools/efs2_tool.py` require Python `cryptography`. The host test `fs_staged_image_mounts` currently *skips* when `python3` is missing (`tests/kernel_unit_tests.rs:40323-40325`); CI must install the package or the cross-implementation check silently disappears.
- **Residual integrity gap.** Unsealed, live, random-access files (the live `audit.chain`, recordings in progress) have confidentiality and non-malleability (XTS garbling) but no tamper detection. This must be written into THREAT_MODEL/UCF (EFS2-19), not implied away.
- **Crypto-erase is logical only.** Stale FTL pages plus the root seed compiled into the kernel on the same card (storage-fs-ota-08) defeat it against a chip-off attacker until ROT lands OTP/RPMB-backed keys.
- **CDETECT may be unusable.** The `sdmmc_det` pinmux may not be configured by TF-A/the skeleton, so card-removal detection may degrade to "detect on I/O error" (board check B3).
- **New re-entrant call paths.** SVC's new service-pump origins can re-enter `fs::*`. Until EFS2-20 lands, an `UnsafeCell` aliasing bug is possible (`fs.rs:2856-2864`).
- **RAM growth.** `MAX_NAME_LEN` 80 costs about +500 KiB in dirents, and the salvage/prefix re-replay briefly doubles table memory at a failed mount.

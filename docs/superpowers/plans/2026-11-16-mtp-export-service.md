# MTP Export Service Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Everything above the USB driver for the clinician recording export: the read-only MTP protocol, the WinZip AE-2 encrypted package, the export folder, the sign-in-gated export session with per-file audit, plain mode, session revocation, and an in-kernel loopback so all of it is proven in QEMU before any device-mode hardware exists.

**Architecture:** Three pure, host-tested leaves (`zip_aes.rs`, `mtp_proto.rs`, `usb_export_rules.rs`) carry every byte format and rule. One service (`usb_export.rs`) owns the session, the export manifest and the streaming reads, and implements `mtp_proto::ExportStore`. Console verbs live in `usb_export_cli.rs`. A loopback (`usb share selftest`) plays the PC side through the same `mtp_proto::Responder` that plan 3's DWC3 gadget will drive. Everything except the pure leaves sits behind the new feature `usb-mtp`, default off.

**Tech Stack:** `no_std` Rust; RustCrypto `aes` 0.8 + `ctr` 0.9 (already in `Cargo.lock` via `aes-gcm`), `sha1` 0.10 (new), `hmac`, `pbkdf2`, `sha2`; plan 1's `user_store::verify_credentials`; `auth::session::SESSION_TABLE`; `AUDIT_LOG` + `logging::log_event`; `tools/qemu_harness`; `pyzipper` on the host for interop checks.

**Spec:** `docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md` §3–§8 and Testing. This is plan 2 of 3. Plan 1 (device users) is on main at 534cad29. Plan 3 covers the Type-C role switch, the DWC3 device mode, the NXUI sign-in window and the board checklist.

## Global Constraints

- Feature `usb-mtp = []`, default off, not in any board bundle. Add it to `tools/ci/feature_matrix.json` as `{"id": "usb-mtp", "mode": "check", "args": ["--features", "usb-mtp"]}`. The pure leaves are declared in `kernel/mod.rs` under `#[cfg(feature = "usb-mtp")]` as well; the host tests mount them by `#[path]`.
- Without the feature, boot and every existing verb behave exactly as today.
- Only `Admin` and `Clinician` may export or start a session. `Patient` is refused even though it holds `ExportPatientData`.
- Read-only: `SendObjectInfo` 0x100C, `SendObject` 0x100D, `DeleteObject` 0x100B, `FormatStore` 0x100F, `MoveObject` 0x1019, `CopyObject` 0x101A, `SetObjectPropValue` 0x9804, `SetDevicePropValue` 0x1016 and `ResetDevicePropValue` 0x1017 all answer `Operation_Not_Supported` 0x2005, with or without a session. Unknown ops get the same answer.
- No storage, handle or metadata before sign-in: `GetStorageIDs` returns an empty array; storage, handle and object ops return `Invalid_StorageID` 0x2008 or `Invalid_ObjectHandle` 0x2009.
- One storage: id `0x00010001`, description `Recordings`, volume label `NexusAI Recordings`, access capability `0x0001` (read-only without deletion), backed by `/export/`. The folder is flat: directories under `/export` are not listed.
- Encrypted mode is the default. Each file is served as `<name>.zip`: one WinZip AE-2 entry (method 99, AES-256, inner method 0 = stored, CRC field 0, PBKDF2-HMAC-SHA1 with 1000 iterations, 16-byte salt per object per session, 2-byte verifier, AES-CTR with a little-endian counter starting at 1, a 10-byte HMAC-SHA1 tag over the ciphertext). No Zip64: files over `zip_aes::MAX_PLAIN` = `0xFFFF_FFFF - 28` bytes are refused at `rec export`.
- Passphrase: 30 symbols from `0123456789abcdefghjkmnpqrstvwxyz` (150 bits), six groups of 5 joined by `-`, random per session. It is printed only on a line that contains the word `secret` (redacted from `/var/log/console.log` by `console_line::contains_sensitive`). It is never stored, never audited, never sent over the transport.
- No copy of an export is made per session, encrypted or plain. Only `rec export` writes, once, to `/export/<name>`.
- Paths: export folder `/export`; manifest `/etc/agentic/export.db`; settings `/etc/agentic/usb_export.conf`. Both `/etc` files go into `fs_write_policy::KERNEL_ONLY_PATHS` and carry an HMAC-SHA256 trailer under `key_hierarchy::derive_key_32(b"usb-export-manifest-v1")` and `derive_key_32(b"usb-export-conf-v1")`.
- Timeouts: idle `IDLE_S = 600`, maximum `MAX_S = 3600` (monotonic seconds, `wallclock::monotonic_secs()`).
- Audit: `AuditAction::UsbExport = 35` (append-only; label `USB_EXPORT`). Each event writes one chain row: `resource` is `usb_export/<event>`, `data_hash` is the CRC32 of the event's detail string. It also writes one `logging::log_event` with `category: Security`, `actor: "usb-export:<user>"`, `action: <event>`, `reason: <detail>`. The events are `export`, `unexport`, `session_start`, `session_denied`, `object_read`, `session_end`, `settings`. Details never contain a password, code or passphrase.
- Credentials: every privileged verb takes plan 1's trailing `--by <user> <password> <code>`, checked with `user_store::verify_credentials`. Every `usb ...` line, and every `rec export` / `rec unexport` line, is excluded from CLI history, and its command audit row hashes as 0 (`should_store_history` returns false).
- Agent-origin callers are refused by every new verb (`user_store_codec::verbs_allowed(Caller::Agent) == false`).
- `cli.rs`, `main.rs`, `Cargo.toml` and `Makefile` may carry uncommitted edits from other sessions. Stage only your own hunks (`git add -p`), never `git add -A`.

## Plan rulings (deviations from the spec, decided here)

- `/export/` stays at the default ACL (`ro`). The spec says it should be operator-writable, but `rec export` is the only writer, because it records the sha256 the audit rows cite; it writes as a kernel-internal path. Cost if wrong: a site that wants to drop files in by SFTP must run `fs acl set rw /export/`, and such files are still not served unless they are in the manifest.
- `object_read` is written once per object per session, *before* the first byte of that object is served. Later partial reads of the same object fold into the `session_end` totals (files, bytes). The spec folds into "one row per object with total bytes". Writing first guarantees that no byte leaves without a chain row, even if the board crashes mid-transfer. Cost if wrong: per-object byte totals live only in `session_end`.
- An idle or maximum expiry is detected on the next MTP operation, `usb share status` or `usb share selftest`, not by a background timer. With no operation running, no byte can leave, so the cut-off is the same. The `session_end` row is written when the expiry is detected. Plan 3's gadget poll loop adds a periodic check.
- Headless sign-in uses `usb share start --by <user> <password> <code>`, plan 1's argument convention (the console has no masked prompt), not an interactive prompt.
- `user remove`, `user reset-password` and `user reset-mfa` all end that user's live export session (`user_removed` / `credentials_reset`). This is the revocation deferred from plan 1.

## Review Focus

1. A PC that skips `OpenSession`, or sends `GetObject` with a guessed handle before sign-in, must get no bytes. Task 2 tests `no_storage_until_visible` and `ops_before_open_session_refused`.
2. A recording removed (`rec unexport`) during a session, or replaced on disk with a different size, must give `Invalid_ObjectHandle`, not stale or mixed bytes. Task 4 checks the manifest entry and the size on every read; the Task 4 scenario unexports mid-session.
3. `GetPartialObject` in random order across the header, ciphertext and tag regions must produce the same bytes as one `GetObject`, including a read that starts exactly at the tag. Task 1 `random_access_equals_whole`; Task 5 selftest `partial ok`.
4. A 4 GiB+ recording must be refused at `rec export` with a clear message, not served as a corrupt zip. Task 1 `layout_refuses_over_4gib`; Task 4 maps it to `rec: too large for encrypted export (4 GiB limit)`.
5. A patient account (which has `ExportPatientData`) must not be able to export or start a session. Task 3 `export_allowed_admin_and_clinician_only`; Task 4 scenario `--by pat1`.

---

### Task 1: `zip_aes.rs` — streamed WinZip AE-2 entry (pure)

**Files:**
- Create: `src/kernel/zip_aes.rs`, `tests/zip_aes_tests.rs`, `tests/fixtures/zip_aes/hello.zip`, `tools/zip_aes_check.py`, `tests/python/test_zip_aes_fixture.py`
- Modify: `Cargo.toml` (deps `aes = { version = "0.8", default-features = false }`, `ctr = { version = "0.9", default-features = false }`, `sha1 = { version = "0.10", default-features = false }`; `[[test]] zip_aes_tests`, `required-features = ["host-unit-tests"]`), `src/kernel/mod.rs`, `docs/compliance/SOUP_ANNOTATIONS.yaml` (entries for `aes`, `ctr`, `sha1`, in the shape of the `aes-gcm` entry)

**Interfaces:**
- Produces:
  - `pub const SALT_LEN: usize = 16; pub const TAG_LEN: usize = 10; pub const KDF_ITERATIONS: u32 = 1000; pub const MAX_PLAIN: u64 = 0xFFFF_FFFF - 28;`
  - `pub fn pbkdf2_sha1(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8])`
  - `pub struct EntryKeys { enc: [u8; 32], mac: [u8; 32], pub verifier: [u8; 2] }`: zeroized on drop; built by `pub fn derive_keys(passphrase: &[u8], salt: &[u8; 16]) -> EntryKeys` (66-byte PBKDF2 output split as enc | mac | verifier)
  - `pub struct Layout { pub name_len: u64, pub plain_len: u64 }` with `pub fn layout(name: &str, plain_len: u64) -> Option<Layout>` (None if the name is empty, over 255 bytes or non-ASCII, or `plain_len > MAX_PLAIN`), `fn total_len(&self) -> u64` (= `148 + 2*name_len + plain_len`), `fn data_start(&self) -> u64` (= `30 + name_len + 11 + 18`), `fn tag_start(&self) -> u64` (= `data_start + plain_len`)
  - `pub fn local_header(name: &str, plain_len: u64, dos: (u16, u16), salt: &[u8; 16], verifier: [u8; 2]) -> Vec<u8>`: the bytes `0..data_start`
  - `pub fn trailer(name: &str, plain_len: u64, dos: (u16, u16), tag: &[u8; 10]) -> Vec<u8>`: the bytes `tag_start..total_len` (tag, central directory, end-of-central-directory record)
  - `pub fn ctr_apply(keys: &EntryKeys, offset: u64, buf: &mut [u8])`: XOR the keystream at plaintext offset `offset`
  - `pub struct TagState`: `pub fn new(keys: &EntryKeys) -> Self`, `pub fn update(&mut self, ciphertext: &[u8])`, `pub fn finish(self) -> [u8; 10]`
  - `pub fn dos_datetime(unix: u64) -> (u16, u16)` (time, date); anything before 1980 clamps to 1980-01-01 00:00:00
  - `pub fn encrypt_whole(name: &str, plain: &[u8], passphrase: &[u8], salt: &[u8; 16], unix: u64) -> Option<Vec<u8>>`: reference assembly used by the tests and the loopback

Exact header fields:
- Local header: signature `0x04034b50`, version needed 51, flags `0x0001`, method 99, CRC 0, compressed size `plain+28`, uncompressed size `plain`.
- Extra field `0x9901`, length 7: `0x0002` (AE-2), `"AE"`, strength `3`, method `0x0000`.
- Central directory: signature `0x02014b50`, version made by `0x0033`, the same extra field, relative offset 0.
- End record: signature `0x06054b50`, 1/1 entries, central-directory size `46+n+11`, central-directory offset `data_start + plain + 10`.

- [ ] **Step 1: Write the failing tests** in `tests/zip_aes_tests.rs`:
  - `pbkdf2_sha1_rfc6070`: `pbkdf2_sha1(b"password", b"salt", 4096, &mut [0u8; 20])` equals hex `4b007901b765489abead49d926f721d065a429c1`.
  - `ctr_counter_little_endian_from_one`: `ctr_apply` on 32 zero bytes equals `AES-256-ECB(enc, [1,0,..0]) || AES-256-ECB(enc, [2,0,..0])`, computed with `aes::Aes256` directly. Expose `#[doc(hidden)] pub fn enc_key(&EntryKeys) -> &[u8; 32]` for this test only.
  - `ctr_apply_is_seekable`: applying over 10 000 bytes in one call equals applying in chunks split at 7, 16, 4093 and 9999.
  - `layout_total_len_matches_encrypt_whole` for plain lengths 0, 1, 15, 16, 17, 4096.
  - `random_access_equals_whole`: for a 300-byte plain, assembling `local_header` + `ctr_apply` slices + `trailer` at random cut points (deterministic LCG, 200 rounds, including cuts exactly at `data_start` and `tag_start`) equals `encrypt_whole`.
  - `tag_is_hmac_sha1_of_ciphertext_truncated_to_10`.
  - `layout_refuses_over_4gib`: `layout("a", MAX_PLAIN)` is Some; `layout("a", MAX_PLAIN + 1)`, `layout("", 1)` and `layout("é", 1)` are None.
  - `dos_datetime_values`: `dos_datetime(0)` equals `(0, (0 << 9) | (1 << 5) | 1)`; `dos_datetime(1_763_000_000)` (2025-11-13 02:13:20 UTC) equals `(4522, 23405)`.
  - `fixture_bytes_exact`: `encrypt_whole("hello.txt", b"NexusAI zip_aes fixture\n", b"abcde-fghjk-mnpqr-stvwx-yz012-34567", &[1,2,..,16], 1_763_000_000)` equals `include_bytes!("fixtures/zip_aes/hello.zip")`. If `NEXUSAI_REGEN_FIXTURES=1`, the test writes the file instead.

- [ ] **Step 2: Run them to see them fail**
Run: `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --test zip_aes_tests`
Expected: FAIL to compile (`zip_aes` missing).

- [ ] **Step 3: Implement `src/kernel/zip_aes.rs`** to the interface above, with `ctr::Ctr128LE<aes::Aes256>` and `cipher::StreamCipherSeek` for `ctr_apply`, and `hmac::Hmac<sha1::Sha1>` for the tag and the PBKDF2.

- [ ] **Step 4: Generate the fixture, then check that it opens in a real unzip implementation**
Run: `NEXUSAI_REGEN_FIXTURES=1 cargo test ... --test zip_aes_tests fixture_bytes_exact && .venv/bin/pip install pyzipper && .venv/bin/python3 tools/zip_aes_check.py tests/fixtures/zip_aes/hello.zip abcde-fghjk-mnpqr-stvwx-yz012-34567`
Expected: `zip_aes_check: hello.txt OK 24 bytes`. `zip_aes_check.py <zip> <passphrase> [--expect-file F]` opens the archive with `pyzipper.AESZipFile`, prints each entry, compares with F when given, and exits 1 on any mismatch or bad password. `tests/python/test_zip_aes_fixture.py` runs it on the fixture and asserts the plaintext. It skips with `pip install pyzipper` when the module is missing.

- [ ] **Step 5: Run every zip_aes test, then cargo deny**
Run: `cargo test ... --test zip_aes_tests && .venv/bin/python3 -m pytest tests/python/test_zip_aes_fixture.py -q && cargo deny check`
Expected: all pass; deny reports no license or advisory errors for `sha1`, `aes`, `ctr`.

- [ ] **Step 6: Commit** `zip_aes: streamed WinZip AE-2 AES-256 entry (pure, pyzipper-verified fixture)`.

### Task 2: `mtp_proto.rs` — read-only PTP/MTP responder (pure) + fuzz target

**Files:**
- Create: `src/kernel/mtp_proto.rs`, `tests/mtp_proto_tests.rs`, `fuzz/fuzz_targets/mtp_container.rs`
- Modify: `Cargo.toml` (`[[test]] mtp_proto_tests`), `src/kernel/mod.rs`, `fuzz/Cargo.toml` (`[[bin]] mtp_container`), `.github/workflows/fuzz-nightly.yml` (add `mtp_container` to `matrix.target`)

**Interfaces:**
- Produces:
  - Op and response code constants with the spec's names (`OP_GET_DEVICE_INFO = 0x1001` … `OP_GET_OBJECT_PROP_LIST = 0x9805`; `RC_OK = 0x2001`, `RC_GENERAL_ERROR = 0x2002`, `RC_SESSION_NOT_OPEN = 0x2003`, `RC_OPERATION_NOT_SUPPORTED = 0x2005`, `RC_INVALID_STORAGE_ID = 0x2008`, `RC_INVALID_OBJECT_HANDLE = 0x2009`, `RC_DEVICE_PROP_NOT_SUPPORTED = 0x200A`, `RC_INVALID_PARAMETER = 0x201D`, `RC_SESSION_ALREADY_OPEN = 0x201E`, `RC_INVALID_OBJECT_PROP_CODE = 0xA801`, `RC_SPEC_BY_GROUP_UNSUPPORTED = 0xA807`), `pub const STORAGE_ID: u32 = 0x0001_0001;`, `pub const WRITE_OPS: &[u16]` (the nine codes in Global Constraints)
  - `pub struct Container { pub kind: u16, pub code: u16, pub tid: u32, pub params: Vec<u32> }`; `pub enum ParseError { Short, BadLength, TooManyParams }`; `pub fn parse(bytes: &[u8]) -> Result<Container, ParseError>`
  - `pub fn encode_response(code: u16, tid: u32, params: &[u32]) -> Vec<u8>`; `pub fn data_header(code: u16, tid: u32, payload_len: u64) -> [u8; 12]` (the length field is `0xFFFF_FFFF` when `12 + payload_len > u32::MAX`)
  - `pub struct ObjectMeta { pub name: String, pub size: u64, pub modified_unix: u64 }`
  - `pub trait ExportStore { fn visible(&mut self) -> bool; fn handles(&mut self) -> Vec<u32>; fn meta(&mut self, handle: u32) -> Option<ObjectMeta>; }`
  - `pub enum DataPhase { None, Bytes(Vec<u8>), Object { handle: u32, offset: u64, len: u64 } }`; `pub struct Reply { pub data: DataPhase, pub response: Vec<u8> }`
  - `pub struct Responder`: `pub fn new(friendly_name: &str, version: &str, serial: &str) -> Self`; `pub fn handle(&mut self, cmd: &[u8], store: &mut dyn ExportStore) -> Reply`; `pub fn session_open(&self) -> bool`

Rules not settled by the constants:
- A parse error, or a container kind other than 1, gives `RC_GENERAL_ERROR` (tid from the container if it parsed, else 0). The check order is: write op or unknown op, then session, then parameters.
- `GetDeviceInfo` works without a session:
  - standard version 100, vendor extension id 6, version 100, description `microsoft.com: 1.0;`;
  - operations: only the supported read ops;
  - events: none; device properties: `[0xD402]`; capture formats: none; playback formats: `[0x3000]`;
  - manufacturer `NexusAI`, model `NexusAI OS`.
- `OpenSession(0)` gives `RC_INVALID_PARAMETER`.
- `GetObjectHandles` and `GetNumObjects` accept storage `STORAGE_ID` or `0xFFFF_FFFF`, and format 0 or `0x3000`. Parent 0 or `0xFFFF_FFFF` lists the flat root; any other parent gives an empty list.
- `GetObjectInfo` follows the PTP ObjectInfo dataset: format `0x3000`, protection `0x0001`, compressed size `min(size, 0xFFFF_FFFF)`, parent 0, dates as `YYYYMMDDThhmmss` from `modified_unix`.
- `GetPartialObject(h, offset, max)`:
  - `offset > size` gives `RC_INVALID_PARAMETER`;
  - otherwise the data phase is `len = min(max, size - offset)`, with the response parameter `len`.
- Object properties: `0xDC01` u32, `0xDC02` u16, `0xDC03` u16, `0xDC04` u64, `0xDC07` string, `0xDC09` string, `0xDC0B` u32, `0xDC41` u128 (handle in the low 32 bits), `0xDC44` string.
  - `GetObjectPropList` with prop `0xFFFF_FFFF` lists all nine properties for the handle, or for all handles if the handle is `0xFFFF_FFFF`.
  - A non-zero group code gives `RC_SPEC_BY_GROUP_UNSUPPORTED`.
- Device property `0xD402` (friendly name) is a string, get-only. Any other device property gives `RC_DEVICE_PROP_NOT_SUPPORTED`.

- [ ] **Step 1: Write the failing tests** in `tests/mtp_proto_tests.rs`, with a `FakeStore { visible: bool, objects: Vec<(u32, ObjectMeta)> }`:
  - `parse_roundtrip`, `short_container_rejected` (< 12 bytes), `length_field_mismatch_rejected`, `six_params_rejected`, `non_command_kind_general_error`
  - `get_device_info_without_session`; `device_info_does_not_advertise_write_ops` (no code from `WRITE_OPS` in its operations array)
  - `ops_before_open_session_refused` (`GetStorageIDs` and `GetObject` give 0x2003), `open_session_twice_already_open`, `open_session_zero_invalid`
  - `every_write_op_refused`: each `WRITE_OPS` code gives 0x2005, both before and after `OpenSession`
  - `no_storage_until_visible`: with `visible = false` and an open session, `GetStorageIDs` gives count 0, `GetStorageInfo(STORAGE_ID)` gives 0x2008, `GetObjectInfo(1)` and `GetObject(1)` give 0x2009, and no `DataPhase::Object` comes back
  - `storage_info_read_only_without_deletion` (access capability 0x0001, description `Recordings`)
  - `get_object_maps_to_object_read` (`DataPhase::Object { handle, offset: 0, len: size }`)
  - `partial_object_clamps_to_size`, `partial_object_offset_past_end_invalid`
  - `removed_object_invalid_handle` (a handle that is no longer in the store gives 0x2009)
  - `object_info_filename_utf16` (`scan1.zip` encoded as count + UTF-16LE + NUL)
  - `prop_list_all_props_for_one_object` (element count 9), `prop_list_group_code_unsupported`
  - `unknown_op_not_supported` (0x9999), `data_header_large_object_uses_ffffffff`
  - `random_containers_never_panic` (20 000 LCG-generated byte strings of 0..64 bytes, through `handle`)

- [ ] **Step 2: Run them to see them fail**: `cargo test ... --test mtp_proto_tests`. Expected: FAIL to compile.

- [ ] **Step 3: Implement `src/kernel/mtp_proto.rs`** to the interface and rules above. No FS, no allocation of object data: object bytes leave only as `DataPhase::Object`.

- [ ] **Step 4: Add the fuzz target.** `fuzz/fuzz_targets/mtp_container.rs` mounts `../../src/kernel/mtp_proto.rs` by `#[path]` at the crate root (as `hl7_parser.rs` does), opens a session with a two-object fake store, and feeds the fuzz input to `Responder::handle` split into containers at each length prefix.
Run: `cd fuzz && cargo +nightly fuzz build mtp_container` (if no nightly is installed, `cargo check --manifest-path fuzz/Cargo.toml --bin mtp_container`).
Expected: builds.

- [ ] **Step 5: Run the tests**: `cargo test ... --test mtp_proto_tests`. Expected: all pass.

- [ ] **Step 6: Commit** `mtp_proto: read-only PTP/MTP responder (pure) + fuzz target`.

### Task 3: `usb_export_rules.rs` — settings, manifest, roles, passphrase, timing (pure)

**Files:**
- Create: `src/kernel/usb_export_rules.rs`, `tests/usb_export_rules_tests.rs`
- Modify: `Cargo.toml` (`[[test]] usb_export_rules_tests`), `src/kernel/mod.rs`

**Interfaces:**
- Produces:
  - `pub enum ExportMode { Encrypted, Plain }`; `pub struct Settings { pub enabled: bool, pub mode: ExportMode }`, where `Settings::default()` is `{ enabled: false, mode: Encrypted }`
  - `pub fn encode_settings(s: &Settings, key: &[u8; 32]) -> Vec<u8>` (`b"NXUSBX01"`, u8 enabled, u8 mode, HMAC-SHA256 trailer); `pub fn decode_settings(bytes: &[u8], key: &[u8; 32]) -> Option<Settings>`
  - `pub struct ExportEntry { pub name: String, pub size: u64, pub sha256: [u8; 32], pub exported_unix: u64, pub by: u32 }`; `pub const MAX_EXPORTS: usize = 256;`
  - `pub fn encode_manifest(entries: &[ExportEntry], key: &[u8; 32]) -> Vec<u8>` (`b"NXEXP001"`, u16 count, records, HMAC trailer); `pub fn decode_manifest(bytes: &[u8], key: &[u8; 32]) -> Result<Vec<ExportEntry>, ManifestError>`, with `ManifestError { BadMagic, Truncated, Digest, TooMany, Duplicate, BadName }`. Names use the `rec` name rule: ASCII `[A-Za-z0-9._-]`, 1..=64 bytes, not starting with `.`.
  - `pub fn export_allowed(role_code: u8) -> bool`: true only for 0 (admin) and 1 (clinician)
  - `pub const PASSPHRASE_ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";` `pub fn passphrase_from(random: &[u8; 30]) -> String` (each byte `& 31` selects a symbol; groups of 5 joined by `-`; 35 chars)
  - `pub const IDLE_S: u64 = 600; pub const MAX_S: u64 = 3600;`
  - `pub enum EndReason { Stopped, Idle, MaxDuration, Unplugged, UserRemoved, CredentialsReset, Disabled }` with `pub fn label(self) -> &'static str` (`stopped`, `idle`, `max_duration`, `unplugged`, `user_removed`, `credentials_reset`, `disabled`)
  - `pub fn expiry(started_s: u64, last_s: u64, now_s: u64) -> Option<EndReason>` (`MaxDuration` if `now - started >= MAX_S`, else `Idle` if `now - last >= IDLE_S`, else None)
  - `pub struct ReadTally` (`new()`, `pub fn first_read(&mut self, handle: u32) -> bool` returns true the first time it sees a handle, `pub fn add_bytes(&mut self, n: u64)`, `pub fn files(&self) -> usize`, `pub fn bytes(&self) -> u64`)

- [ ] **Step 1: Write the failing tests:**
  - `settings_roundtrip`, `settings_tampered_rejected` (one flipped bit gives None), `settings_wrong_key_rejected`
  - `manifest_roundtrip`, `manifest_tampered_rejected`, `manifest_duplicate_name_rejected`, `manifest_too_many_rejected`, `manifest_bad_name_rejected` (`../x`, `.hidden`, empty)
  - `export_allowed_admin_and_clinician_only` (0 and 1 true; 2, 3, 4 and 9 false)
  - `passphrase_shape` (`passphrase_from(&[0; 30])` equals `"00000-00000-00000-00000-00000-00000"`; `[31; 30]` gives all `z`; bytes `0..30` map to the alphabet in order; length 35)
  - `expiry_boundaries` (599 s idle gives None, 600 gives Idle, 3600 total gives MaxDuration even with fresh activity)
  - `tally_first_read_once_per_handle`

- [ ] **Step 2: Run them to see them fail**: `cargo test ... --test usb_export_rules_tests`. Expected: FAIL to compile.
- [ ] **Step 3: Implement `src/kernel/usb_export_rules.rs`.** The HMAC trailer uses the same constant-time compare as `user_store_codec`.
- [ ] **Step 4: Run the tests**: all pass.
- [ ] **Step 5: Commit** `usb_export_rules: settings, manifest, role gate, passphrase, timeouts (pure)`.

### Task 4: `usb_export` service, console verbs, audit, revocation

**Files:**
- Create: `src/kernel/usb_export.rs`, `src/kernel/usb_export_cli.rs`, `tools/qemu_harness/user_helpers.py`, `tools/qemu_harness/scenarios/usb_mtp.py`
- Modify:
  - `Cargo.toml` (feature `usb-mtp`), `tools/ci/feature_matrix.json`, `src/kernel/mod.rs`
  - `src/kernel/audit.rs` (`UsbExport = 35`, label `USB_EXPORT`, every exhaustive match), `src/kernel/fs_write_policy.rs` (two `KERNEL_ONLY_PATHS`)
  - `src/kernel/user_store.rs` (`remove` / `reset_password` / `reset_mfa` call `usb_export::revoke_user` under the feature)
  - `src/kernel/cli.rs` (`usb share|export` → `usb_export_cli::handle_usb`; `rec export|unexport|exported` → `usb_export_cli::handle_rec`; `should_store_history`; `help usb` rows)
  - `src/main.rs` (boot `usb_export::load()` after the user store, under the feature)
  - `tools/qemu_harness/scenarios/user_admin.py` (import the helpers from `user_helpers.py`)
  - `Makefile` (`test-usb-mtp`, added to `test-qemu-ci`), `tests/kernel_unit_tests.rs` (KERNEL_ONLY test extended)

**Interfaces:**
- Consumes: `zip_aes::{layout, local_header, trailer, ctr_apply, TagState, derive_keys, dos_datetime, MAX_PLAIN}`, `mtp_proto::{ExportStore, ObjectMeta}`, `usb_export_rules::*`, `user_store::{verify_credentials, VerifiedUser}`, `user_store_codec::{Caller, verbs_allowed}`, `auth::session::{SESSION_TABLE, Session}`
- Produces:
  - `pub const PEER_BINDING_LOCAL_USB: [u8; 32] = [0xAB; 32];` (in `auth/session.rs`, next to `PEER_BINDING_LOCAL_SYSCALL`, excluded from `current_peer_binding_from_*` the same way)
  - `pub enum ExportError { Disabled, RoleNotAllowed, NotFound, AlreadyExported, NotExported, TooLarge, Busy, NoSession, Store, NeedsProvisionedKey }`, where `message()` gives the console line, e.g. `usb: sharing is disabled`, `usb: role not allowed to export`, `rec: too large for encrypted export (4 GiB limit)`, `usb: a share session is already active`
  - `pub fn load()`: prints `usb export: sharing <enabled|disabled>, mode <encrypted|plain>, <N> exported`
  - `pub fn export(name: &str, by: &VerifiedUser) -> Result<ExportEntry, ExportError>`: copies `/rec/<name>` to `/export/<name>` in 64 KiB chunks (`read_file_chunk_path` → `create_file_path` + `append_file_path`), hashing sha256 as it goes, then commits the manifest; on any error it deletes the partial `/export/<name>`
  - `pub fn unexport(name: &str, by: &VerifiedUser) -> Result<(), ExportError>`
  - `pub fn set_enabled(on: bool, by: &VerifiedUser) -> Result<(), ExportError>` (Admin only; `disable` ends a live session with `Disabled`); `pub fn set_mode(mode: ExportMode, by: &VerifiedUser) -> Result<(), ExportError>` (Admin only; the `settings` row records `PLAIN_ATTESTATION = "site workstations are full-disk encrypted"` when the mode is set to Plain)
  - `pub fn start_session(by: &VerifiedUser) -> Result<Option<String>, ExportError>`: `Some(passphrase)` in encrypted mode, `None` in plain mode. It registers a `Session` in `SESSION_TABLE` and binds it to `PEER_BINDING_LOCAL_USB`.
  - `pub fn note_denied(user: &str, reason: &str)`: a `session_denied` row
  - `pub fn stop(reason: EndReason) -> bool`; `pub fn revoke_user(user_id: u32, reason: EndReason)`: ends the session if it belongs to that user, and revokes the token
  - `pub struct Status { pub user: Option<String>, pub mode: ExportMode, pub enabled: bool, pub files: usize, pub bytes: u64, pub last_end: Option<EndReason> }`; `pub fn status() -> Status`
  - `pub struct View;` implementing `mtp_proto::ExportStore`. `visible()` checks `expiry` and ends an expired session. Handles are 1-based and assigned per session in manifest order; a name keeps its handle for the whole session. In encrypted mode `meta` returns `<name>.zip` with `layout(..).total_len()`; in plain mode, the name and size.
  - `pub fn read_object(handle: u32, offset: u64, out: &mut [u8]) -> Result<usize, ExportError>`:
    - checks that the manifest entry still exists and that `stat_path` equals the manifest size (else `NotExported`, which the transport maps to `Invalid_ObjectHandle`);
    - writes the `object_read` row when `ReadTally::first_read` is true, before copying any byte;
    - in encrypted mode it assembles the header, ciphertext and trailer regions. The per-handle `TagState` follows a `mac_pos`; a read that needs the tag while `mac_pos < plain_len` first runs a catch-up pass over the file from `mac_pos`, and the tag is cached per handle. The per-handle salt comes from `rng::getrandom` the first time the handle is read in the session.
- Console (in `usb_export_cli.rs`):
  - `usb share status`
  - `usb share start --by <user> <password> <code>`
  - `usb share stop`
  - `usb share enable|disable --by <admin> <password> <code>`
  - `usb export mode [encrypted|plain] [--by <admin> <password> <code>]` (no argument prints the mode)
  - `rec export <name> --by <user> <password> <code>`, `rec unexport <name> --by …`, `rec exported`
  - Output lines:
    - `usb: share started for <user> (encrypted)` then `usb: share passphrase (secret, shown once): <p>`; or `usb: share started for <user> (plain)`
    - `usb: share stopped`
    - `usb: no session (last ended: <label>)`
    - `usb: session <user> <mode> files=<n> bytes=<b>`
    - `rec: exported <name> sha256 <hex>`
    - `rec: unexported <name>`
  - A failed `verify_credentials` on `share start` calls `note_denied(user, "credentials")`; a role refusal calls it with `"role"`.

- [ ] **Step 1: Move the TOTP helpers.** Move `_totp`, `Codes`, `_secret` and `_log_tail` from `user_admin.py` into `tools/qemu_harness/user_helpers.py` (renamed `totp`, `Codes`, `secret_from`, `log_tail`), and import them in `user_admin.py`.
Run: `make test-user-admin`
Expected: passes, unchanged.

- [ ] **Step 2: Write the failing scenario `usb_mtp.py`, part A** (single boot, provisioned FS key, `-device virtio-gpu-pci` plus a fresh virtio disk as in `user_admin.py`). Every command goes through a `_run` that checks the console-log tail for the passwords, the TOTP secrets and the passphrase.
  1. Bootstrap and confirm `admin1`; add and confirm `nurse1` (clinician) and `pat1` (patient).
  2. `rec create scan1`, then `rec append scan1 NexusAI MTP scenario recording 0123456789`.
  3. `usb share start --by nurse1 …` → `usb: sharing is disabled`.
  4. `usb share enable --by nurse1 …` → `user: needs an admin`; the same with `--by admin1 …` → `usb: sharing enabled`.
  5. `rec export scan1 --by pat1 …` → `usb: role not allowed to export`.
  6. `rec export scan1 --by nurse1 …` → `rec: exported scan1 sha256 <hex>`, where the hex equals the host sha256 of the appended bytes as stored by `rec append` (read back by `rec cat scan1` into the transcript).
  7. `usb share start --by pat1 …` → role refused; `--by nurse1 wrongpassword …` → `user: bad credentials`.
  8. `usb share start --by nurse1 …` → `usb: share started for nurse1 (encrypted)` plus a passphrase matching `^[0-9a-hjkmnp-tv-z]{5}(-[0-9a-hjkmnp-tv-z]{5}){5}$`; the passphrase is not in the console-log tail.
  9. `usb share status` → `usb: session nurse1 encrypted files=0 bytes=0`.
  10. `user remove nurse1 --by admin1 …` → `usb share status` → `usb: no session (last ended: user_removed)`.
  11. `usb export mode plain --by admin1 …` → `usb: export mode plain (attested: site workstations are full-disk encrypted)`.
  12. `usb share start --by admin1 …` → `(plain)`, with no passphrase line; `usb share stop` → `usb: no session (last ended: stopped)` on `usb share status`.
  13. `rec unexport scan1 --by admin1 …` → `rec: unexported scan1`; `rec exported` → `rec: no exports`.
  14. `audit verify` gives both chain OK lines; `log show audit` contains `action=export`, `action=session_start`, `action=session_denied`, `action=session_end`, `action=settings`.

  Makefile `test-usb-mtp` is a copy of `test-user-admin`'s recipe with `$(MAKE) build DEV_FEATURE=usb-mtp DISPLAY_FEATURES=display-virtio-gpu` and the scenario `usb_mtp`.
Run: `make test-usb-mtp`
Expected: FAIL at step 3 (`usb: unknown subcommand 'share'`).

- [ ] **Step 3: Implement** the feature flag, audit action, session binding constant, KERNEL_ONLY paths, `usb_export.rs`, `usb_export_cli.rs`, the `cli.rs` / `main.rs` hooks and the `user_store` revocation calls, to the interfaces above. Extend `user_store_is_kernel_only_even_with_rw_override` in `tests/kernel_unit_tests.rs` to cover both new paths.

- [ ] **Step 4: Run the scenario, the host tests and the feature checks**
Run: `make test-usb-mtp && make test-user-admin && cargo test --locked --target <host> --tests > .superpowers/host.log 2>&1; tail -5 .superpowers/host.log && cargo check --target aarch64-unknown-none --no-default-features && cargo check --target aarch64-unknown-none --features usb-mtp`
Expected:
- both scenarios PASS;
- the host suite is green except the known pre-existing `handbook_tests::corpus_fits_index_with_headroom` (report it by name);
- both checks are clean.

- [ ] **Step 5: Commit** `usb_export: export folder, sign-in-gated session, per-file audit, plain mode, revocation (QEMU)`.

### Task 5: Loopback transport `usb share selftest`

**Files:**
- Modify: `src/kernel/usb_export.rs` (`pub fn loopback(uart: &mut Uart)`), `src/kernel/usb_export_cli.rs` (`usb share selftest`), `tools/qemu_harness/scenarios/usb_mtp.py` (part B)

**Interfaces:**
- Consumes: `mtp_proto::{Responder, parse, DataPhase, WRITE_OPS, …}`, `usb_export::{View, read_object}`
- Produces: `usb share selftest`, which plays the PC side with a fresh `Responder`:
  - `OpenSession(1)`, then `GetDeviceInfo`, then `GetStorageIDs`;
  - per handle: `GetObjectInfo`, `GetObject` (streamed through `read_object` in 4096-byte chunks), and `GetPartialObject` in 97-byte steps, reassembled and compared;
  - every `WRITE_OPS` code;
  - `CloseSession`.
  It prints:
  - `mtp-selftest: device-info ok`
  - `mtp-selftest: storages=<n>`
  - per object, `mtp-selftest: object h=<h> name=<name> size=<size> sha256=<hex>`
  - in encrypted mode only, for objects of at most 4096 bytes, `mtp-selftest: hex h=<h> <hex>` (ciphertext only; plain-mode bytes never reach the console log)
  - `mtp-selftest: partial ok|MISMATCH`
  - `mtp-selftest: write-refused <n>/<n>`
  - `mtp-selftest: done`
  It does not end the export session. It does count as activity, and its reads write `object_read` rows like a PC's would.

- [ ] **Step 1: Extend the scenario (part B)**, failing first:
  - After part A step 6 (exported, no session): `usb share selftest` → `storages=0`, and no `object` line.
  - After step 8:
    - `usb share selftest` → `storages=1`, an object `scan1.zip` with `size` = 148 + 2·5 + plain length (the entry inside is named `scan1`), `partial ok`, `write-refused 9/9`;
    - write the hex to the scratch directory;
    - `tools/zip_aes_check.py <file> <passphrase> --expect-file <plain>` exits 0;
    - `log show audit` contains `action=object_read`.
  - After step 12's start: `usb share selftest` → `name=scan1`, with `sha256` equal to the host sha256 of the plain bytes, and no `hex` line.
  - Insert before step 10: `rec unexport scan1 --by admin1 …` then `usb share selftest` → `storages=1` with no object lines (Review Focus 2); then `rec export scan1 --by admin1 …` again.
Run: `make test-usb-mtp`
Expected: FAIL (`usb: unknown share verb 'selftest'`).

- [ ] **Step 2: Implement `loopback`.** The `DataPhase::Object` handling (chunked `read_object` into a buffer) is the same loop plan 3's gadget uses: write it as `pub fn stream_object(handle, offset, len, sink: &mut dyn FnMut(&[u8]) -> bool) -> Result<u64, ExportError>`, and have the loopback call it.

- [ ] **Step 3: Run**: `make test-usb-mtp && make test-user-admin`. Expected: both PASS.

- [ ] **Step 4: Commit** `usb_export: in-kernel MTP loopback selftest; scenario decrypts the package with pyzipper`.

### Task 6: Handbook and compliance

**Files:**
- Modify: `HANDBOOK.md`, `docs/compliance/UCF_CONTROLS.yaml` (new `USB-001`), `docs/compliance/risks.yaml` (next two ids: VBUS back-drive into a PC, owned by plan 3; PHI exfiltration over USB export), `docs/compliance/THREAT_MODEL.md` (USB device attack surface), `AGENTS.md` (one bullet under Security or the Medical group), generated `COMPLIANCE_*_CONTROLS.md` via `python3 tools/compliance/ucf_export.py --emit`

- [ ] **Step 1: Write the HANDBOOK section "Copying recordings to a PC"** (≤ 30 lines; HANDBOOK is at its RAG budget):
  - the verbs;
  - encrypted by default, with the passphrase shown once;
  - plain mode and its attestation;
  - who may export;
  - the customer's obligations (BAA, workstation encryption in plain mode, where files may be stored);
  - the macOS OpenMTP note;
  - that the USB transport itself is board-pending (plan 3).
- [ ] **Step 2: Write `USB-001`** in the shape of `HWB-001`:
  - frameworks: HIPAA `164.312(a)(1)`, `(a)(2)(iii)`, `(a)(2)(iv)`, `(b)`, `(c)(1)`, `(d)`, `(e)(1)`; SOC 2 CC6.1, CC6.7, CC7.2; ISO 27001 A.8.12, A.8.24;
  - `current_state.status: partial`; notes: QEMU-verified loopback, no device-mode transport yet, open compliance items copied from the spec.
  Then add the two risks and the threat-model paragraph.
- [ ] **Step 3: Regenerate and check**
Run: `python3 tools/compliance/ucf_export.py --emit && python3 tools/compliance/ucf_export.py --check && cargo test --locked --target <host> --test handbook_tests`
Expected: `--check` clean; handbook tests unchanged from base (only the known `corpus_fits_index_with_headroom` fails).
- [ ] **Step 4: Commit** `docs: USB recording export handbook, UCF USB-001, risks, threat model`.

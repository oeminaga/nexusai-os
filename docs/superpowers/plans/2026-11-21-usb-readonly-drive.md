# USB Read-Only Drive (Emulated exFAT) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The Orange Pi 5B appears to a PC or Mac as a write-protected USB stick whose exFAT volume is generated on the fly from EFS2 files, as a second front end to the existing `usb_export` service.

**Architecture:** Two pure, host-tested leaves do the work: `exfat_view` turns a file list into an exFAT volume description (metadata sectors on demand, data sectors mapped to files) and `msc_scsi` is the Bulk-Only Transport + SCSI target. `usb_export` gains a scope setting, an MSC session path (prepare tags, then serve sectors, audit first touch per file) and `usb_msc_transport` glues bulk endpoints to both. The DWC3 gadget presents mass storage by default; MTP stays selectable.

**Tech Stack:** Rust `no_std` kernel (`alloc`), feature `usb-mtp`, host tests on `--target host-tuple`, QEMU harness (`tools/qemu_harness`), macOS `fsck_exfat` / `hdiutil`, Linux `fsck.exfat`.

**Spec:** `docs/superpowers/specs/2026-11-21-usb-readonly-drive-design.md` (approved 2026-11-21). Read it first; this plan argues from it.

## Global Constraints

- Nothing is allocated on the card: no exFAT partition, image file or reserved region. The volume exists only as generated sectors.
- Read-only end to end: MODE SENSE WP bit set; every write-class SCSI command → DATA PROTECT (sense 07/27/00); no code path from the MSC transport reaches an EFS2 mutation.
- `home` scope = constant allowlist `/rec`, `/export`, `/videos`, `/var/medical`, `/sandbox` (each also `fs_acl::read_allowed`). Never `/etc`, keys or `/var/log`.
- `home` gate: Admin + step-up (the `--by <admin> <pw> <code>` form), refused unless mode is `plain`; only an Admin session gets `home`, a Clinician always gets `released`.
- Scope change during a live session → `ExportError::Busy`.
- `rec export` in plain mode accepts files over 4 GiB; in encrypted mode the AE-2 layout check still refuses them, and encrypted-mode views hide released files the layout cannot hold.
- Audit before first byte, once per file per session. `released` rows cite the manifest sha256; `home` rows cite path (≤ 64-byte field; longer → `p:` + first 16 hex of the path's sha256) and size, no content hash.
- Idle (600 s) and total (3600 s) timers start when the medium becomes ready; preparation capped at 1800 s → `EndReason::PrepareTimeout`.
- Mid-session `rec export` / `rec unexport` / `usb share refresh` → medium absent, rebuild, re-present with a new volume serial. Never change metadata under a mounted medium.
- One free cluster between consecutive files; only a READ touching a file's own clusters counts as reading it.
- Free space shown = `fs::capacity_summary` free bytes (rounded down to clusters).
- Dates: `released` = manifest `exported_unix`; `home` = `wall_now - (fs_now - mtime_secs)` when the wall clock is set; otherwise the session start time; if no wall clock at all, the exFAT epoch (1980-01-01 00:00).
- Kernel conventions: pure logic in leaf modules mounted by host test crates via `#[path]`; dense dated comments; feature `usb-mtp` gates everything new.

## Review Focus

1. Zero-length file and a file whose size is not a cluster multiple → valid entries (zero-length: FirstCluster 0, DataLength 0); the volume passes `fsck_exfat`. Tests in Task 1 and Task 2.
2. A `home` file name with characters exFAT forbids (`"*/:<>?\|`, control) or two names that collide case-insensitively → shown with `_` substitution and a ` (2)` suffix, never a corrupt directory. Test in Task 1.
3. A READ past the last LBA, a zero-length READ, or a CBW whose data length disagrees with the command → correct sense, residue and stall, never a hang. Tests in Task 3.
4. Session ends in the middle of a multi-sector READ (unplug, idle, `usb share stop`) → the rest is not served, CSW status failed, medium absent, keys dropped. Test in Task 7 (loopback).
5. Empty scope (no released files, or empty `home` folders) → a valid empty volume, not "no medium". Tests in Task 1 and Task 7.

---

### Task 1: `exfat_view` — volume description

**Files:**
- Create: `src/kernel/exfat_view.rs`
- Modify: `src/kernel/mod.rs` (add `#[cfg(feature = "usb-mtp")] pub mod exfat_view;` beside `zip_aes`)
- Create: `tests/exfat_view_tests.rs`; add a `[[test]]` block in `Cargo.toml` next to `zip_aes_tests` (`required-features = ["host-unit-tests"]`)

**Interfaces:**
- Produces:
  - `pub const SECTOR: usize = 512;`
  - `pub struct Entry { pub path: String, pub size: u64, pub mtime_unix: u64, pub id: u32 }` — `path` is `/`-separated relative to the volume root (`"a.zip"`, `"rec/x.wav"`); `id` is the caller's key.
  - `pub struct Params { pub volume_bytes: u64, pub free_bytes: u64, pub serial: u32 }`
  - `pub enum ViewError { VolumeTooSmall, TooManyEntries }`
  - `pub struct Volume` with `pub fn build(entries: &[Entry], p: &Params) -> Result<Volume, ViewError>`, `pub fn sectors(&self) -> u64`, `pub fn cluster_bytes(&self) -> u32`, `pub fn files_in(&self, lba: u64, count: u32) -> Vec<u32>` (ids whose own clusters intersect the range), `pub fn read(&self, lba: u64, out: &mut [u8], fill: &mut dyn FnMut(u32, u64, &mut [u8]) -> bool) -> bool` (`out.len()` a multiple of `SECTOR`; generated sectors written directly, file sectors via `fill(id, byte_offset, buf)`, unmapped sectors zero; false if any `fill` failed), `pub fn shown_name(&self, id: u32) -> Option<&str>`.
  - `pub fn cluster_bytes_for(volume_bytes: u64) -> u32`

- [ ] **Step 1: Write the failing tests** in `tests/exfat_view_tests.rs`:

```rust
#[test] fn cluster_size_follows_windows_table() {
    assert_eq!(cluster_bytes_for(200 << 20), 4096);
    assert_eq!(cluster_bytes_for(16u64 << 30), 32 * 1024);
    assert_eq!(cluster_bytes_for(128u64 << 30), 128 * 1024);
}
#[test] fn boot_sector_and_checksum() // sector 0: jump EB 76 90, "EXFAT   " at 3, 0x55AA at 510,
    // VolumeLength == sectors(), BytesPerSectorShift 9; sector 11 = repeated boot checksum
    // (exFAT spec §3.4) of sectors 0..=10; backup region sectors 12..=23 identical.
#[test] fn files_are_contiguous_nofatchain_with_a_gap() // two files: each stream extension
    // GeneralSecondaryFlags has NoFatChain (bit 1) set; second file's FirstCluster ==
    // first's + ceil(size/cluster) + 1.
#[test] fn readahead_gap_belongs_to_no_file() // files_in(lba of the gap cluster, n) is empty;
    // files_in spanning the end of A into the gap returns only A.
#[test] fn free_space_matches_params() // count of zero bits in the allocation bitmap * cluster
    // == free_bytes rounded down to a cluster.
#[test] fn zero_length_and_odd_size_files() // size 0 → FirstCluster 0, DataLength 0;
    // size 1000 → ValidDataLength 1000, read() of its second sector calls fill with offset 512.
#[test] fn forbidden_chars_and_case_collisions_are_renamed() // "a:b" → shown "a_b";
    // "Rec.wav" and "rec.wav" → "Rec.wav" and "rec (2).wav"; name hash and set checksum valid.
#[test] fn empty_volume_is_valid() // build(&[], ..) Ok; root directory holds the bitmap,
    // up-case and volume-label entries only; label "NEXUSAI".
#[test] fn too_small_volume_is_refused() // files larger than volume_bytes → VolumeTooSmall.
```

- [ ] **Step 2: Run** `cargo test --locked --target $(rustc -vV | awk '/host/{print $2}') --test exfat_view_tests` — Expected: compile FAIL (`exfat_view` not found).

- [ ] **Step 3: Implement `src/kernel/exfat_view.rs`** to the exFAT specification (Microsoft, 2019): main + backup boot regions, FAT region all zeros (every file and directory is a contiguous `NoFatChain` run), allocation bitmap (cluster 2), up-case table (the spec's compressed default table, cluster after the bitmap), root directory, sub-directories for nested `home` paths. Directories and file data are laid out in path order; one free cluster after each file. Unowned clusters at the end of the volume are marked allocated until the zero-bit count equals `free_bytes`. Generated sectors are computed per `read` call from the description (no full image in RAM). Volume label `NEXUSAI`, serial from `Params`. Dated header comment citing the spec.

- [ ] **Step 4: Run** the Step 2 command — Expected: all PASS.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/exfat_view.rs src/kernel/mod.rs tests/exfat_view_tests.rs Cargo.toml
git commit -m "exfat_view: emulated read-only exFAT volume description (pure leaf)"
```

### Task 2: OS round trip for the generated volume

**Files:**
- Modify: `tests/exfat_view_tests.rs` (one `#[ignore]` test)
- Modify: `Makefile` (target `test-exfat-view`)

**Interfaces:**
- Consumes: Task 1 `Volume::build`, `Volume::read`.

- [ ] **Step 1: Write the test** `#[test] #[ignore] fn os_tools_accept_the_volume()`: build a 64 MiB volume from fixed entries (`a.txt` 1000 B, `empty.bin` 0 B, `big.bin` 3 MiB of a byte pattern, `rec/x:y.wav` 70 KiB, `Rec.wav` + `rec.wav`), write every sector to `$CARGO_TARGET_TMPDIR/exfat_view.img` with `fill` copying the pattern, then: on macOS run `fsck_exfat -n` (exit 0) and `hdiutil attach -readonly -nobrowse -mountpoint <tmp> <img>`, compare every file's bytes and names with the entries, `hdiutil detach`; on Linux run `fsck.exfat -n` when present; skip with a printed reason when neither tool exists.

- [ ] **Step 2: Run** `cargo test --locked --target $(rustc -vV | awk '/host/{print $2}') --test exfat_view_tests -- --ignored os_tools_accept_the_volume` — Expected: PASS on this Mac (a failure here is a Task 1 bug: fix it in `exfat_view.rs`).

- [ ] **Step 3: Add** `test-exfat-view: ## host: generated exFAT volume checked by the OS's own tools (fsck_exfat/hdiutil, fsck.exfat)` running that command.

- [ ] **Step 4: Commit**

```bash
git add tests/exfat_view_tests.rs Makefile
git commit -m "exfat_view: OS round trip (fsck_exfat + hdiutil read-only mount)"
```

### Task 3: `msc_scsi` — Bulk-Only Transport + SCSI target

**Files:**
- Create: `src/kernel/msc_scsi.rs`; `mod.rs` entry as in Task 1
- Create: `tests/msc_scsi_tests.rs`; `[[test]]` block in `Cargo.toml`

**Interfaces:**
- Produces:
  - `pub struct Cbw { pub tag: u32, pub data_len: u32, pub dir_in: bool, pub lun: u8, pub cb: [u8; 16], pub cb_len: u8 }`
  - `pub fn parse_cbw(pkt: &[u8]) -> Option<Cbw>` — exactly 31 bytes, signature `0x4342_5355`, `cb_len` 1..=16, `lun` 0.
  - `pub fn csw(tag: u32, residue: u32, status: u8) -> [u8; 13]` — signature `0x5342_5355`; status 0 pass, 1 fail, 2 phase error.
  - `#[derive(Clone, Copy)] pub struct Sense { pub key: u8, pub asc: u8, pub ascq: u8 }` with consts `MEDIUM_ABSENT` (02/3A/00), `BECOMING_READY` (02/04/01), `MEDIUM_CHANGED` (06/28/00), `WRITE_PROTECTED` (07/27/00), `INVALID_OPCODE` (05/20/00), `LBA_OUT_OF_RANGE` (05/21/00), `INVALID_FIELD` (05/24/00).
  - `#[derive(Clone, Copy, PartialEq)] pub enum Medium { Absent, Preparing, Ready { sectors: u64, serial: u32 } }`
  - `pub enum Action { DataIn(Vec<u8>), Read { lba: u64, count: u32 }, NoData, Fail(Sense), Eject }`
  - `pub struct Target` with `pub fn new() -> Self`, `pub fn set_medium(&mut self, m: Medium)` (a change into `Ready` with a different serial arms MEDIUM_CHANGED for the next command), `pub fn command(&mut self, c: &Cbw) -> Action`, `pub fn last_sense(&self) -> Sense`.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test] fn cbw_parse_rejects_bad_signature_length_and_lun()
#[test] fn inquiry_reports_removable_nexusai_recordings() // byte1 0x80, vendor "NexusAI ",
    // product "Recordings      ", rev "0001", 36 bytes, cut to data_len.
#[test] fn absent_and_preparing_report_not_ready() // TEST UNIT READY → Fail(MEDIUM_ABSENT) /
    // Fail(BECOMING_READY); REQUEST SENSE returns that sense in fixed format (0x70).
#[test] fn ready_after_change_reports_medium_changed_once() // first TUR → MEDIUM_CHANGED,
    // second → NoData.
#[test] fn read_capacity_10_and_16() // last LBA = sectors-1, 512; >0xFFFF_FFFF sectors →
    // RC10 reports 0xFFFF_FFFF and RC16 (0x9E/0x10) the real value.
#[test] fn mode_sense_sets_write_protect() // MODE SENSE(6) byte 2 & 0x80; MODE SENSE(10) byte 3.
#[test] fn every_write_class_opcode_is_refused() // 0x0A 0x2A 0xAA 0x8A 0x2E 0x8E 0x04 0x3B
    // 0x41 0x93 → Fail(WRITE_PROTECTED).
#[test] fn read_10_and_16_map_to_read_action() // Read{lba,count}; lba+count > sectors →
    // Fail(LBA_OUT_OF_RANGE); count 0 → NoData.
#[test] fn sync_cache_prevent_allow_and_eject() // 0x35 → NoData; 0x1E → NoData;
    // START STOP UNIT LoEj=1 Start=0 → Eject.
#[test] fn unknown_opcode_is_invalid() // 0xC5 → Fail(INVALID_OPCODE).
```

- [ ] **Step 2: Run** `cargo test ... --test msc_scsi_tests` — Expected: compile FAIL.
- [ ] **Step 3: Implement** `msc_scsi.rs` per USB MSC BOT 1.0 and SPC-4/SBC-3 for the listed commands; READ FORMAT CAPACITIES (0x23) answers one formatted descriptor. No I/O; the residue/stall rules (BOT §6.7 cases) live in Task 6, not here.
- [ ] **Step 4: Run** — Expected: PASS.
- [ ] **Step 5: Commit** `git commit -m "msc_scsi: Bulk-Only Transport + read-only SCSI target (pure leaf)"`

### Task 4: Descriptors and EP0 for mass storage

**Files:**
- Modify: `src/drivers/usb_gadget_desc.rs`
- Modify: `tests/usb_gadget_desc_tests.rs`
- Modify: `src/drivers/usb_dwc3_gadget.rs` (call sites only)

**Interfaces:**
- Produces: `#[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum Function { Msc, Mtp }`; `config(speed, other, f: Function)`; `decide(s, speed, id, configured, f: Function)`; new `Ep0::MscReset`. Existing MTP behaviour unchanged under `Function::Mtp`.

- [ ] **Step 1: Write the failing tests:** `msc_config_is_one_interface_two_bulk_endpoints` (32 bytes total; interface class 0x08, subclass 0x06, protocol 0x50, 2 endpoints `EP_OUT`/`EP_IN`, bulk 512 at high speed, 64 in the other-speed config); `msc_class_requests` (`(0x21,0xFF)` → `Ep0::MscReset`, `(0xA1,0xFE)` → `Ep0::In(vec![0])`, MTP class requests STALL under `Msc`); `ms_os_descriptors_only_for_mtp` (string 0xEE and `(0xC0,1)` STALL under `Msc`). Update existing tests to pass `Function::Mtp`.
- [ ] **Step 2: Run** `cargo test ... --test usb_gadget_desc_tests` — Expected: compile FAIL.
- [ ] **Step 3: Implement**; the gadget passes the function it was started with (Task 6 chooses it) and handles `Ep0::MscReset` by calling `usb_msc_transport::reset()` (Task 6).
- [ ] **Step 4: Run** the test, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b,usb-mtp` — Expected: PASS / no errors.
- [ ] **Step 5: Commit** `git commit -m "usb gadget: mass-storage function (class 08/06/50) beside MTP"`

### Task 5: Rules — scope, transport, plain >4 GiB, audit path

**Files:**
- Modify: `src/kernel/usb_export_rules.rs`
- Modify: `tests/usb_export_rules_tests.rs`

**Interfaces:**
- Produces:
  - `pub enum Scope { Released, Home }`, `pub enum Transport { Msc, Mtp }`; `Settings` gains `pub scope: Scope, pub transport: Transport` (defaults `Released`, `Msc`).
  - Settings record v2: `SETTINGS_MAGIC_V2: &[u8; 8] = b"NXUSBX02"`; `encode_settings` writes v2; `decode_settings` accepts v1 (→ `Released`, `Msc`) and v2.
  - `pub const HOME_ROOTS: [&str; 5] = ["/rec", "/export", "/videos", "/var/medical", "/sandbox"];`
  - `pub fn home_path_allowed(path: &str) -> bool` (equal to a root or under it at a `/` boundary).
  - `pub fn scope_allowed(scope: Scope, mode: ExportMode) -> bool` (Home needs Plain).
  - `pub fn session_scope(configured: Scope, is_admin: bool) -> Scope`.
  - `pub fn export_allowed(mode: ExportMode, name: &str, size: u64) -> bool` (Plain: `valid_export_name`; Encrypted: also `zip_aes::layout(name, size).is_some()`).
  - `pub fn audit_path_field(path: &str) -> String` (≤ 64 bytes as is; longer → `"p:"` + 16 hex of sha256(path)).

- [ ] **Step 1: Write the failing tests:** `v1_settings_decode_as_released_msc`, `v2_settings_round_trip`, `home_roots_are_boundary_checked` (`/recx` false, `/rec/a` true, `/etc/shadow` false, `/var/log/x` false), `home_scope_needs_plain_mode`, `clinician_session_is_always_released`, `plain_export_allows_over_4gib` (`export_allowed(Plain,"a.wav",5<<30)` true, `Encrypted` false), `long_audit_paths_are_hashed`.
- [ ] **Step 2: Run** `cargo test ... --test usb_export_rules_tests` — Expected: compile FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run** — Expected: PASS.
- [ ] **Step 5: Commit** `git commit -m "usb_export rules: scope/transport settings v2, home allowlist, plain >4 GiB"`

### Task 6: Service + transport — MSC sessions

**Files:**
- Modify: `src/kernel/usb_export.rs`
- Modify: `src/kernel/fs.rs` (add `pub fn clock_now() -> u32` returning `fs_clock + now_secs()` without advancing it)
- Create: `src/kernel/usb_msc_transport.rs`; `mod.rs` entry
- Modify: `src/drivers/usb_dwc3_gadget.rs` (start with `settings.transport`; dispatch bulk OUT/IN to `usb_msc_transport` or `usb_mtp_transport`)

**Interfaces:**
- Consumes: Tasks 1, 3, 4, 5.
- Produces (in `usb_export`):
  - `pub fn set_scope(scope: Scope, by: &VerifiedUser) -> Result<(), ExportError>` — admin; `Busy` in a session; new `ExportError::NeedsPlain` (`"usb: home scope needs plain mode"`) unless `scope_allowed`; audited `settings` row `scope:<label>`. `set_mode(Encrypted)` also resets the scope to `Released` (same row, detail `mode:encrypted/scope:released`).
  - `pub fn set_transport(t: Transport, by: &VerifiedUser) -> Result<(), ExportError>` — admin, `Busy` in a session, audited.
  - `export()` uses `rules::export_allowed(settings.mode, ..)`; encrypted-mode views (MTP and MSC) skip entries `zip_aes::layout` rejects.
  - `pub fn msc_medium() -> msc_scsi::Medium`; `pub fn msc_read(lba: u64, count: u32, out: &mut [u8]) -> Result<(), ExportError>` (for each id in `files_in` not yet read this session: `object_read` row first; then `Volume::read`; `NoSession` if the session or its generation ended mid-call); `pub fn msc_eject()`; `pub fn refresh() -> Result<(), ExportError>`.
  - `EndReason::PrepareTimeout`; session `Live` gains `scope`, `phase: Preparing { next: usize, started_s } | Ready`, `volume: Option<Volume>`.
- Produces (in `usb_msc_transport`): `pub fn on_bulk_out(pkt: &[u8], mps: usize)`, `pub fn next_in(buf: &mut [u8]) -> Option<(usize, bool)>`, `pub fn stall_requested() -> bool`, `pub fn request_stall()`, `pub fn clear_stall()`, `pub fn reset()` — the same shape the gadget already calls on `usb_mtp_transport`.

Behaviour (spec "What appears", "Encryption", "Audit and session"):
- `start_session`: scope = `rules::session_scope(settings.scope, by.role == Admin)`; entries from the manifest (`released`) or a recursive `fs::list_dir` walk of `HOME_ROOTS` filtered by `home_path_allowed` and `fs_acl::read_allowed` (`home`, plain only); dates per Global Constraints; encrypted → `Preparing` (medium `Preparing`), plain → build the volume at once (`Ready`).
- `tick()`: in `Preparing`, compute AE-2 tags in slices of ≤ 4 MiB per tick (cooperative, like `stream_object` chunks); when done, build the `Volume` (serial = random u32), set `Ready`, start the idle/total timers; past 1800 s → end `PrepareTimeout`.
- `rec export` / `rec unexport` / `refresh` during a session: medium `Absent` for at least one TEST UNIT READY, then `Preparing` (for any new encrypted file) or a rebuilt `Ready` with a new serial.
- MSC activity for the idle timer = a READ; TEST UNIT READY does not count.
- Transport: one CBW per command; `Action::Read` streams `count * 512` bytes in chunks through `msc_read` per `next_in` call (never the whole transfer at once); residue = `data_len` − bytes sent; host/device direction or length mismatch → stall the relevant endpoint and CSW status 2 (BOT §6.7); a `msc_read` error after data started → stall IN, CSW status 1, sense `MEDIUM_ABSENT`.

- [ ] **Step 1: Write the failing test** — create `tools/qemu_harness/scenarios/usb_msc.py` and the `test-usb-msc` target now with only Task 7's first three assertion groups (medium absent before sign-in; becoming-ready → ready with INQUIRY / READ CAPACITY / MODE SENSE; WRITE refused). Run `make test-usb-msc` — Expected: FAIL. Task 7 adds the rest and the loopback verb grows with it.
- [ ] **Step 2: Implement** the service changes, `fs::clock_now`, the transport and the gadget dispatch.
- [ ] **Step 3: Run** `cargo check --target aarch64-unknown-none --features board-orangepi-5b,usb-mtp`, `cargo check --target aarch64-unknown-none --no-default-features`, then `make test-usb-msc` (with a minimal `usb share selftest msc` covering the Step 1 groups) — Expected: no errors, PASS.
- [ ] **Step 4: Commit** `git commit -m "usb_export: MSC sessions (prepare, emulated volume, per-file audit) + bulk transport"`

### Task 7: QEMU loopback — `usb share selftest msc`

**Files:**
- Modify: `src/kernel/usb_export.rs` (`pub fn loopback_msc(uart: &mut Uart)` beside `loopback`)
- Modify: `src/kernel/usb_export_cli.rs` (`usb share selftest msc`; usage line)
- Create: `tools/qemu_harness/scenarios/usb_msc.py`; Makefile target `test-usb-msc` (same build line as `test-usb-mtp`)

**Interfaces:**
- Consumes: Task 6 transport (`usb_msc_transport::on_bulk_out` / `next_in`) — the loopback drives the PC side through exactly these calls, as the MTP loopback does.

- [ ] **Step 1: Extend the scenario** (`usb_msc.py` from Task 6, modelled on the `test-usb-mtp` scenario: admin bootstrap, TOTP, `usb share enable`, `rec create` + `rec export`). Assertions on the console lines the loopback prints (`msc-selftest: <check> ok|FAIL ...`):
  - before sign-in: TEST UNIT READY → `medium-absent`;
  - after sign-in (encrypted): `becoming-ready` then `medium-changed` then ready; INQUIRY vendor `NexusAI`; READ CAPACITY sectors > 0; MODE SENSE WP set;
  - WRITE(10) → `write-protected`, and the released file's sha256 (`rec exported`) is unchanged;
  - boot sector `EXFAT` + valid checksum; the root directory lists `<name>.zip`; the loopback reads the zip's clusters and prints them hex-encoded like the MTP loopback, and the harness decrypts it with pyzipper and compares with the original bytes;
  - exactly one `object_read` audit row for the file after two full reads;
  - `rec export` of a second file during the session → `medium-absent` then a new serial, and the new file appears;
  - empty scope: after `rec unexport` of both → a valid volume with no files (Review Focus 5);
  - `usb share stop` during a multi-sector READ → CSW status 1 and `medium-absent` (Review Focus 4);
  - plain mode + `usb export scope home --by admin …` + admin sign-in → `/rec` file visible plain; `etc` and `var/log` absent; a Clinician sign-in under `home` sees only released files;
  - `usb export scope home` while encrypted → `usb: home scope needs plain mode`; during a session → `Busy`.
- [ ] **Step 2: Run** `make test-usb-msc` — Expected: FAIL on the first new group.
- [ ] **Step 3: Implement** the rest of `loopback_msc`.
- [ ] **Step 4: Run** `make test-usb-msc` and `make test-usb-mtp` — Expected: both PASS (MTP unchanged under `transport mtp`).
- [ ] **Step 5: Commit** `git commit -m "usb share selftest msc: QEMU loopback for the emulated drive"`

### Task 8: Console, sign-in window, docs, board gate G4

**Files:**
- Modify: `src/kernel/usb_export_cli.rs` (`usb export scope released|home --by <admin> <pw> <code>`, `usb share transport msc|mtp --by …`, `usb share refresh`; `usb share status` shows scope, transport and `preparing NN%`)
- Modify: `assets/usb/usb_share.nxui` and `src/kernel/usb_share_ui.rs` (a "Preparing files NN%" state)
- Modify: `HANDBOOK.md` (Copying recordings section: the drive, scope, transport), `docs/ondevice_handbook` if it mentions MTP, `AGENTS.md` (USB recording export bullet: `exfat_view`, `msc_scsi`, `usb_msc_transport`, `make test-usb-msc`, `make test-exfat-view`), `desktop/macos-recordings/README.md` (no longer needed for copying once G4 passes)
- Create: `docs/evidence/board/2026-11-xx-usb-msc-g4.md` (the G4 steps from the spec's Testing section)
- Modify: `tests/` handbook budget test only if it fails (`corpus_fits_index_with_headroom`; the store holds 1536 chunks)

- [ ] **Step 1: Extend** `tools/qemu_harness/scenarios/usb_msc.py` with `usb share status` assertions for scope/transport and the new usage lines — Expected FAIL first.
- [ ] **Step 2: Implement** the verbs, the UI state, the docs and the G4 file.
- [ ] **Step 3: Run** `make test-usb-msc`, `make test-usb-signin`, `cargo test --locked --target $(rustc -vV | awk '/host/{print $2}') --tests --no-fail-fast`, `cargo fmt --check` — Expected: all PASS.
- [ ] **Step 4: Commit** `git commit -m "usb drive: console verbs, preparing state, handbook, board gate G4"`

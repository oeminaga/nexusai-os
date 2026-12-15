# Device User Management Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Persisted device users (username, role, password, TOTP) with Admin-only audited `user` console verbs and a `user_store::verify_credentials` sign-in check that the USB export (plan 2) and privileged console verbs reuse.

**Architecture:** A pure codec leaf (`user_store_codec.rs`: record format, username/role rules, base32, otpauth URI) is host-tested. A thin service (`user_store.rs`) persists the records to `/etc/agentic/users.db`, loads them into the existing `rbac::USER_REGISTRY` and `auth::step_up` enrolment table at boot, and audits every change. The console handler lives in a new `user_cli.rs` with three small hooks in `cli.rs`.

**Tech Stack:** `no_std` Rust (kernel), `sha2` (already a dependency), existing `rbac`, `auth::{step_up, mfa, session}`, `keystore::wrap/unwrap`, `fs::upsert_file_path/read_file_path`, `barcode_draw`; QEMU scenario harness (`tools/qemu_harness`).

**Spec:** `docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md` §0 (Device user management), plus §5 "Trusted time" and "Privileged console verbs". This is plan 1 of 3: plan 2 = MTP protocol + encrypted ZIP + export service (QEMU loopback); plan 3 = Type-C role switch + DWC3 device mode (board).

## Global Constraints

- Store path `/etc/agentic/users.db`, kernel-written only (same discipline as `fs_acl.conf`).
- Usernames: ASCII `[a-z0-9._-]`, 1..=32 bytes, first byte a letter, unique.
- Max users = `auth::step_up::MAX_ENROLMENTS` (32): every user has a TOTP enrolment.
- Passwords: `rbac` rules unchanged (8..=1024 bytes, PBKDF2-HMAC-SHA256, `PBKDF2_ITERATIONS` = 600 000, 16-byte random salt).
- TOTP secrets are stored only as `keystore::wrap(USER_TOTP_PURPOSE, secret)` blobs, `USER_TOTP_PURPOSE = crc32(b"user-totp-secret")`. Never in plaintext on disk.
- otpauth URI: `otpauth://totp/NexusAI:<name>?secret=<BASE32>&issuer=NexusAI&algorithm=SHA256&digits=6&period=30` (HMAC-SHA256 TOTP, see `auth/mfa.rs` header).
- A user is usable for sign-in only after `user confirm` with one valid code (`active = true`).
- Provisioned FS key required: when `branding::FS_KEY_PERSISTENCE_STRATEGY != "provisioned-hmac"`, `user add` refuses with `user: needs a provisioned FS key (users would not survive reboot)`.
- Wall clock required for every TOTP check; unset clock → `user: set the clock first` (maps `StepUpError::ClockUnset`).
- Every mutation writes an `AuditAction::ConfigChange` row, `resource: "user_store"`, `data_hash = crc32("<verb> <name>")` — never a password, code or secret.
- Every `user ...` line is excluded from CLI history and its command audit row hashes as 0 (`should_store_history` returns false).
- Secrets/URIs printed on the console must contain the word `secret` so `console_line::contains_sensitive` redacts them from `/var/log/console.log`; the QR code is drawn on the framebuffer only, never as console preview lines.
- Privileged verbs authenticate per invocation with a trailing `--by <admin> <password> <code>`; the bootstrap exception applies only when the store is empty, only from the local console (`CliState.local_console`), only for role `admin`.
- `cli.rs` and other files may carry uncommitted edits from other sessions: stage only your own hunks (`git add -p`), never `git add -A`.

## Review Focus

1. A bootstrap attempt over SSH (`local_console == false`) on an empty store → refused, not silently allowed. Test in Task 4 scenario is local-only, so Task 3 adds a pure rule test `bootstrap_allowed(empty, local, role)`.
2. A corrupted or truncated `users.db` at boot → load fails closed (no users, clear console line `user store: corrupt, 0 users loaded`), never a partial table. Task 1 codec tests cover truncation and digest mismatch; Task 3 prints the line.
3. Removing the last active Admin → refused (`user: cannot remove the last admin`), otherwise the device is locked out of user management forever. Pure rule test in Task 3.
4. A replayed TOTP code (same code twice inside the drift window) for `--by` → second use refused. Covered by existing `step_up` replay counter; Task 4 scenario asserts the second `--by` with the same code fails.
5. A username that collides case-insensitively (`Alice` vs `alice`) → rejected because only lowercase is valid; Task 1 test `uppercase_name_rejected`.

---

### Task 1: Pure codec leaf `user_store_codec.rs`

**Files:**
- Create: `src/kernel/user_store_codec.rs`
- Create: `tests/user_store_tests.rs`
- Modify: `Cargo.toml` (new `[[test]]` `user_store_tests`, `required-features = ["host-unit-tests"]`, same shape as `barcode_tests`)
- Modify: `src/kernel/mod.rs` (`pub mod user_store_codec;`)

**Interfaces:**
- Produces:
  - `pub struct UserRecord { pub name: String, pub id: u32, pub role: u8, pub salt: [u8; 16], pub hash: [u8; 32], pub totp_wrapped: Vec<u8>, pub active: bool }`
  - `pub enum NameError { Empty, TooLong, BadChar, BadFirst }`
  - `pub fn validate_username(name: &str) -> Result<(), NameError>`
  - `pub fn role_code(label: &str) -> Option<u8>` — `admin`=0, `clinician`=1, `patient`=2, `auditor`=3, `researcher`=4 (the `rbac::Role` discriminants); `pub fn role_label(code: u8) -> Option<&'static str>`
  - `pub enum CodecError { BadMagic, Truncated, Digest, TooMany, BadName, BadRole, Duplicate }`
  - `pub const MAGIC: &[u8; 8] = b"NXUSR001";` `pub const MAX_USERS: usize = 32;`
  - `pub fn encode(records: &[UserRecord]) -> Vec<u8>` — `MAGIC`, `u16` LE count, then per record: `u8` name len, name, `u32` LE id, `u8` role, salt, hash, `u16` LE wrapped len, wrapped, `u8` active; trailer = SHA-256 of everything before it.
  - `pub fn decode(bytes: &[u8]) -> Result<Vec<UserRecord>, CodecError>` — checks digest first, then every field; duplicate names or ids → `Duplicate`.
  - `pub fn base32_encode(bytes: &[u8]) -> String` — RFC 4648 alphabet, no padding.
  - `pub fn otpauth_uri(name: &str, secret: &[u8]) -> String` — exact format in Global Constraints.
  - `pub fn next_free_id(records: &[UserRecord]) -> Option<u32>` — lowest id in `1..=127` not in use.

- [ ] **Step 1: Write the failing tests** in `tests/user_store_tests.rs` (mount with `#[path = "../src/kernel/user_store_codec.rs"] mod user_store_codec;`):

```rust
#[test] fn roundtrip_two_records() { /* encode→decode equals input, incl. active=false and 48-byte wrapped blob */ }
#[test] fn digest_mismatch_rejected() { /* flip one byte mid-record → Err(CodecError::Digest) */ }
#[test] fn truncated_rejected() { /* every prefix shorter than full len → Err (Truncated or Digest), never Ok */ }
#[test] fn bad_magic_rejected() { /* b"NXUSR002".. → Err(CodecError::BadMagic) */ }
#[test] fn duplicate_name_rejected() { /* two records name "nurse1" → Err(CodecError::Duplicate) */ }
#[test] fn too_many_rejected() { /* 33 records → Err(CodecError::TooMany) */ }
#[test] fn username_rules() {
    assert!(validate_username("nurse.1").is_ok());
    assert_eq!(validate_username(""), Err(NameError::Empty));
    assert_eq!(validate_username(&"a".repeat(33)), Err(NameError::TooLong));
    assert_eq!(validate_username("1nurse"), Err(NameError::BadFirst));
    assert_eq!(validate_username("nurse 1"), Err(NameError::BadChar));
}
#[test] fn uppercase_name_rejected() { assert_eq!(validate_username("Alice"), Err(NameError::BadChar)); }
#[test] fn roles_map_to_rbac_discriminants() {
    assert_eq!(role_code("admin"), Some(0)); assert_eq!(role_code("clinician"), Some(1));
    assert_eq!(role_code("patient"), Some(2)); assert_eq!(role_code("auditor"), Some(3));
    assert_eq!(role_code("researcher"), Some(4)); assert_eq!(role_code("root"), None);
}
#[test] fn base32_rfc4648_vectors() {
    assert_eq!(base32_encode(b"f"), "MY"); assert_eq!(base32_encode(b"fo"), "MZXQ");
    assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
}
#[test] fn otpauth_uri_exact() {
    assert_eq!(otpauth_uri("nurse1", b"foobar"),
      "otpauth://totp/NexusAI:nurse1?secret=MZXW6YTBOI&issuer=NexusAI&algorithm=SHA256&digits=6&period=30");
}
#[test] fn next_free_id_fills_gap() { /* ids {1,2,4} → Some(3); 1..=127 full → None */ }
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test user_store_tests`
Expected: compile error (module/functions missing).

- [ ] **Step 3: Implement the codec** in `src/kernel/user_store_codec.rs` with the Interfaces signatures. `#![no_std]`-compatible: `alloc::{string::String, vec::Vec}`, `sha2::{Digest, Sha256}`. Header comment: dated 2026-11-15, cites HIPAA §164.312(a)(2)(i) unique user identification, SOC 2 CC6.1.

- [ ] **Step 4: Run to verify they pass** — same command. Expected: all 12 tests PASS.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/user_store_codec.rs tests/user_store_tests.rs Cargo.toml
git add -p src/kernel/mod.rs
git commit -m "users: pure user-store codec (format, names, roles, base32, otpauth)"
```

### Task 2: Restore hooks in `rbac` and `step_up`

**Files:**
- Modify: `src/kernel/rbac.rs` (`impl UserRegistry`, near `register` at ~line 397)
- Modify: `src/kernel/auth/step_up.rs` (next to `enroll` at ~line 384; test in its `mod tests` at ~line 676)

**Interfaces:**
- Produces:
  - `UserRegistry::restore(&mut self, user_id: u32, role: Role, salt: [u8; 16], password_hash: [u8; 32]) -> bool` — inserts without re-deriving; false on duplicate id or full.
  - `UserRegistry::remove(&mut self, user_id: u32) -> bool` — zeroizes the credential (existing `Drop`) and compacts.
  - `UserRegistry::credential(&self, user_id: u32) -> Option<(Role, [u8; 16], [u8; 32])>`
  - `UserRegistry::set_password(&mut self, user_id: u32, password: &[u8]) -> AuthResult` — same length rules + fresh salt as `register`.
  - `step_up::restore(user_id: u32, secret: &[u8; 32]) -> Result<(), EnrolError>` — fills a slot like `enroll` but with the given secret.
  - `step_up::is_enrolled(user_id: u32) -> bool`

- [ ] **Step 1: Write the failing test** in `step_up.rs` `mod tests`:

```rust
#[test]
fn restore_then_verify_accepts_code_for_restored_secret() {
    let _g = test_serial(); reset_for_tests();
    let secret = [7u8; 32];
    restore(42, &secret).unwrap();
    assert!(is_enrolled(42));
    let t = 1_700_000_000u64;
    let code = super::super::mfa::generate_code(&secret, t, 30, 6);
    assert!(verify_step_up_at([9u8; 16], 42, code, t, 100).is_ok());
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test real_modules restore_then_verify`
Expected: FAIL (`restore` not found).

- [ ] **Step 3: Implement** the six functions. `rbac` additions have no host test crate (rbac is a stand-in in `real_modules.rs`); they are exercised by the Task 4 QEMU scenario across a reboot.

- [ ] **Step 4: Run to verify it passes** — same command, PASS. Then `cargo check --target aarch64-unknown-none --no-default-features` — clean.

- [ ] **Step 5: Commit**

```bash
git add -p src/kernel/rbac.rs src/kernel/auth/step_up.rs
git commit -m "auth: restore/remove hooks so persisted users reload into rbac + step_up"
```

### Task 3: `user_store` service (persist, load, rules, sign-in check)

**Files:**
- Create: `src/kernel/user_store.rs`
- Modify: `src/kernel/user_store_codec.rs` (add the pure rule functions below)
- Modify: `tests/user_store_tests.rs` (rule tests)
- Modify: `src/kernel/mod.rs` (`pub mod user_store;`)
- Modify: `src/main.rs` (boot load right after the agentic seed step, ~line 3480)

**Interfaces:**
- Consumes: Task 1 codec, Task 2 hooks, `keystore::wrap/unwrap`, `fs::{read_file_path, upsert_file_path}`, `auth::session::Session::new`, `step_up::verify_step_up`, `wallclock::now_unix_secs`.
- Produces (pure, in the codec leaf):
  - `pub fn bootstrap_allowed(store_empty: bool, local_console: bool, role: u8) -> bool` — true only for `(true, true, 0)`.
  - `pub fn removal_allowed(records: &[UserRecord], name: &str) -> bool` — false when `name` is the last `active` record with role 0.
- Produces (service):
  - `pub const USERS_PATH: &str = "/etc/agentic/users.db";`
  - `pub enum UserError { NeedsProvisionedKey, ClockUnset, BadName, BadRole, Exists, NotFound, Full, WeakPassword, BadCredentials, Locked, NotAdmin, NotAllowed, LastAdmin, Storage, Corrupt }` with `pub fn message(&self) -> &'static str` (console text, prefixed `user: `; `NeedsProvisionedKey` and `ClockUnset` use the exact Global Constraints wording).
  - `pub struct VerifiedUser { pub id: u32, pub name: String, pub role: Role }`
  - `pub fn load() -> Result<usize, UserError>` — boot: decode file, `restore` into registry + step_up; on any error loads nothing and returns `Corrupt`/`Storage`.
  - `pub fn verify_credentials(name: &str, password: &[u8], code: u32) -> Result<VerifiedUser, UserError>` — active user, `UserRegistry::authenticate`, then a fresh `Session` + `verify_step_up`. Plan 2 calls this.
  - `pub fn add(name: &str, role_label: &str, password: &[u8], by: Option<&VerifiedUser>, local_console: bool) -> Result<String, UserError>` — returns the otpauth URI for the new (inactive) user; `by` must be Admin unless `bootstrap_allowed`.
  - `pub fn confirm(name: &str, code: u32) -> Result<(), UserError>` — sets `active`.
  - `pub fn remove(name: &str, by: &VerifiedUser) -> Result<(), UserError>`
  - `pub fn reset_password(name: &str, new_password: &[u8], by: &VerifiedUser) -> Result<(), UserError>`
  - `pub fn reset_mfa(name: &str, by: &VerifiedUser) -> Result<String, UserError>` — new secret, user inactive until `confirm`, clears lockout.
  - `pub fn list() -> Vec<(String, &'static str, bool)>` — (name, role label, active).

- [ ] **Step 1: Write the failing rule tests** in `tests/user_store_tests.rs`:

```rust
#[test] fn bootstrap_only_empty_local_admin() {
    assert!(bootstrap_allowed(true, true, 0));
    assert!(!bootstrap_allowed(true, false, 0));   // SSH
    assert!(!bootstrap_allowed(true, true, 1));    // not admin
    assert!(!bootstrap_allowed(false, true, 0));   // store not empty
}
#[test] fn last_active_admin_cannot_be_removed() { /* [admin1 active admin, nurse1 active clinician]: removal_allowed("admin1")==false, ("nurse1")==true; add admin2 active → ("admin1")==true */ }
```

- [ ] **Step 2: Run** `... --test user_store_tests` → FAIL (functions missing).

- [ ] **Step 3: Implement** the two rule functions, then `user_store.rs`. Order inside every privileged verb: `--by` credentials are verified first (consuming the code), then role/rule checks (`NotAdmin`, `LastAdmin`, ...). Every mutation: mutate in-memory copy → `encode` → `upsert_file_path(USERS_PATH)` → on success apply to registry/step_up and audit Success; on failure audit Failure and leave live state unchanged (fs_acl `persist` pattern). Audit helper mirrors `fs_acl::log_audit` with `resource: "user_store"` and `user_id` = `by.id` (0 for bootstrap). Boot hook in `main.rs` prints exactly `user store: N users loaded` or `user store: corrupt, 0 users loaded` / `user store: none` (file absent).

- [ ] **Step 4: Run** host tests PASS; `cargo check --target aarch64-unknown-none --no-default-features` and `cargo build --target aarch64-unknown-none` clean.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/user_store.rs src/kernel/user_store_codec.rs tests/user_store_tests.rs
git add -p src/kernel/mod.rs src/main.rs
git commit -m "users: persisted user store, boot load, audited mutations, verify_credentials"
```

### Task 4: `user` console verbs + QEMU scenario

**Files:**
- Create: `src/kernel/user_cli.rs`
- Modify: `src/kernel/cli.rs` — three hunks only: `b"user"` in `CLI_COMMAND_NAMES` (~line 2499), `name == b"user"` → `kernel::user_cli::handle(args, uart, state.local_console)` in the dispatch chain (next to `b"barcode"`, ~line 58828), and `if name == b"user" { return false; }` in `should_store_history` (~line 5588).
- Modify: `src/kernel/mod.rs` (`pub mod user_cli;`)
- Create: `tools/qemu_harness/scenarios/user_admin.py`
- Modify: `Makefile` (`test-user-admin` target, same shape as `test-hw-bus` incl. `NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`; add to `test-qemu-ci`)
- Modify: `HANDBOOK.md` (new "Device users" subsection under "Authentication", ~line 1040)

**Interfaces:**
- Consumes: Task 3 service.
- Produces: `pub fn handle(args: &[u8], uart: &mut Uart, local_console: bool)`. Verb grammar (exact):
  - `user list`
  - `user add <name> <role> <password> [--by <admin> <password> <code>]`
  - `user confirm <name> <code>`
  - `user remove <name> --by <admin> <password> <code>`
  - `user reset-password <name> <new-password> --by <admin> <password> <code>`
  - `user reset-mfa <name> --by <admin> <password> <code>`
- Output lines (exact, the scenario greps them): `user: added <name> (<role>), confirm with: user confirm <name> <code>`; `user: totp secret <BASE32>`; `user: totp uri <otpauth URI>` (both contain "secret" → redacted from console.log); `user: <name> active`; `user: removed <name>`; list rows `<name>  <role>  active|pending`, or `user: no users`; errors = `UserError::message()`.
- On a display build, `add`/`reset-mfa` also draw the otpauth QR via `barcode_draw::encode_named("qr", uri)` + `draw_symbol` (never `preview_lines`).

- [ ] **Step 1: Write the failing scenario** `user_admin.py` (computes TOTP on the host: HMAC-SHA256, 30 s, 6 digits, from the printed base32 secret; boots twice on one disk image like `wasm_app.py`):

```python
# boot 1
assert "user: no users" in con.run("user list")
out = con.run("user add admin1 admin Adm1nPassw0rd!")        # bootstrap
sec = re.search(r"user: totp secret ([A-Z2-7]+)", out).group(1)
assert "user: admin1 active" in con.run(f"user confirm admin1 {totp(sec)}")
assert "user: added nurse1 (clinician)" in con.run(f"user add nurse1 clinician Nurs3Passw0rd! --by admin1 Adm1nPassw0rd! {totp_next(sec)}")
assert "user: bad credentials" in con.run("user add x clinician Passw0rd123 --by admin1 wrong 000000")
assert "user: cannot remove the last admin" in con.run(f"user remove admin1 --by admin1 Adm1nPassw0rd! {totp_next(sec)}")
# replay: reuse the code just accepted → refused
assert "user: bad credentials" in con.run(f"user remove nurse1 --by admin1 Adm1nPassw0rd! {last_code}")
# console log never holds the secret
assert sec not in con.run("cat /var/log/console.log")
# boot 2 (same disk): users survived
assert re.search(r"user store: 2 users loaded", boot2_log)
assert re.search(r"admin1\s+admin\s+active", con.run("user list"))
assert re.search(r"nurse1\s+clinician\s+pending", con.run("user list"))
```

(`totp_next` waits for the next 30 s step so every accepted code is fresh — the step-up replay counter refuses a code whose step was already used; `last_code` is the code from the previous `--by`, which was consumed even though the removal was then refused.)

- [ ] **Step 2: Run to verify it fails**

Run: `make test-user-admin`
Expected: FAIL at the first assert (`unknown command`).

- [ ] **Step 3: Implement** `user_cli.rs` with the grammar above (parse `--by` as the last four tokens; the code is 6 ASCII digits, else `user: bad credentials`), and the three `cli.rs` hunks. Write the HANDBOOK subsection: bootstrap, add/confirm, `--by`, provisioned-key and clock prerequisites, lockout reset via `reset-mfa`.

- [ ] **Step 4: Run to verify it passes**

Run: `make test-user-admin` → PASS. Then `cargo test --locked --target $(rustc -vV | sed -n 's/host: //p') --features host-unit-tests --test user_store_tests --test real_modules` → PASS, `cargo fmt --check` clean, `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness` clean.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/user_cli.rs tools/qemu_harness/scenarios/user_admin.py
git add -p src/kernel/cli.rs src/kernel/mod.rs Makefile HANDBOOK.md
git commit -m "users: user console verbs (add/confirm/remove/reset), QEMU two-boot test"
```

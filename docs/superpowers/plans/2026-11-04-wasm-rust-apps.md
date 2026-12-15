# Wasm Rust Apps Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Run host-compiled `wasm32-wasip1` Rust programs on the device in a fuel-, time- and memory-limited wasmi sandbox, with capabilities granted only by signed NSMF manifests.

**Architecture:** A pure, host-testable leaf (`wasi_shim.rs`) owns every WASI data-layout / path / errno rule. A feature-gated glue module (`wasm_app.rs`) owns wasmi: module load, linker of WASI preview-1 imports, resumable fuel slices, resource limits. `cli.rs` gets an `app` verb family; the sandbox manifest path supplies capabilities; audit + structured log record each run.

**Tech Stack:** Rust 1.95.0 `no_std`+`alloc`, `wasmi 2.0.0` (`default-features = false`), Python 3 host tooling, `tools/qemu_harness`.

**Spec:** `docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md` (approved; read it alongside this plan).

## Global Constraints

- Cargo feature `wasm-apps` gates all device code; default-off; added to `tools/ci/feature_matrix.json`.
- `wasmi = { version = "2.0.0", default-features = false, features = ["libm", "validate", "prefer-btree-collections"], optional = true }`.
- Must pass: `cargo fmt --check`, `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`, the same with `--features wasm-apps`, `cargo deny check`.
- Limits (defaults): linear memory 64 MiB, module file 16 MiB, fuel slice 10_000_000, wall-clock 60 s (`--time <s>` override, 1..=3600).
- App names: 1..=24 chars, `[a-z0-9_-]`. App files: `/opt/nxapps/<name>.wasm` + optional `/opt/nxapps/<name>.nsmf`. Preopen: `/sandbox/<name>/` exposed to the guest as `/` on fd 3.
- App `script_id` range `32..=63`.
- Manifest present but invalid → refuse to run. No manifest → empty `CapabilitySet`.
- `AuditAction::AppRun = 33`; hash-chain `AuditEntry` format unchanged.
- No key material committed. Every new comment carries the "why" and cites SBX-001 / SOC 2 CC8.1 / IEC 81001-5-1 §5.4.4 where security-relevant.
- Commit only your own hunks — the checkout is shared (`git add <paths>`, never `-A`).

## Review Focus

1. Guest passes iovec / buffer pointers or lengths outside linear memory (or overflowing `ptr+len`) → that call returns `EFAULT`, the kernel never panics. Test: Task 1 `iovec_out_of_bounds_is_efault`, `iovec_overflow_is_efault`.
2. App name with `/`, `..`, uppercase, empty or 25+ chars → refused before any FS access. Test: Task 1 `app_name_rules`.
3. A file that is not a Wasm module (zero bytes, text) or a module importing something unlinkable (`env.foo`) → clear `app: <name> load failed: …` line, console stays live. Test: Task 2 scenario `bad_module` / `foreign_import` steps.
4. Ctrl-C while the guest blocks in `fd_read` on stdin → app ends `interrupted`. Test: Task 2 scenario `stdin_ctrl_c` step.
5. App rebuilt but manifest not re-signed (hash mismatch) → refused with a message naming the hash mismatch and `make app-sign`. Test: Task 3 scenario `tampered` step asserts the message text.

---

### Task 1: `wasi_shim` pure leaf

**Files:**
- Create: `src/kernel/wasi_shim.rs` (alloc-only, no kernel imports; `#![allow(dead_code)]` until Task 2 wires it)
- Create: `tests/wasi_shim_tests.rs`
- Modify: `Cargo.toml` (new `[[test]] name = "wasi_shim_tests"`, `required-features = ["host-unit-tests"]`, pattern of `nxui_tests`)
- Modify: `src/kernel/mod.rs` (`#[cfg(feature = "wasm-apps")] pub mod wasi_shim;`) and `Cargo.toml` `[features] wasm-apps = ["dep:wasmi"]` (dependency line added here too so the feature exists)

**Interfaces — Produces:**
- `pub const ERRNO_SUCCESS: u16 = 0; ERRNO_BADF = 8; ERRNO_FAULT = 21; ERRNO_INVAL = 28; ERRNO_IO = 29; ERRNO_NOENT = 44; ERRNO_NOSYS = 52; ERRNO_NOTCAPABLE = 76; ERRNO_ACCES = 2; ERRNO_EXIST = 20; ERRNO_NOTDIR = 54; ERRNO_ISDIR = 31` (WASI preview-1 values).
- `pub const APP_NAME_MAX: usize = 24; APP_ID_MIN: u32 = 32; APP_ID_MAX: u32 = 63; DEFAULT_MEM_LIMIT: usize = 64 << 20; MODULE_SIZE_MAX: usize = 16 << 20; FUEL_SLICE: u64 = 10_000_000; DEFAULT_TIME_LIMIT_S: u32 = 60; PREOPEN_FD: u32 = 3;`
- `pub fn valid_app_name(name: &str) -> bool`
- `pub fn app_id_in_range(id: u32) -> bool`
- `pub fn checked_range(mem_len: usize, ptr: u32, len: u32) -> Result<core::ops::Range<usize>, u16>` → `Err(ERRNO_FAULT)` on overflow / OOB.
- `pub struct IoVec { pub ptr: u32, pub len: u32 }`; `pub fn parse_iovecs(mem: &[u8], iovs_ptr: u32, iovs_len: u32) -> Result<alloc::vec::Vec<IoVec>, u16>` (8 bytes each, LE; every entry range-checked; at most 1024 entries else `ERRNO_INVAL`).
- `pub fn gather(mem: &[u8], iovs: &[IoVec]) -> Result<alloc::vec::Vec<u8>, u16>`; `pub fn scatter(mem: &mut [u8], iovs: &[IoVec], data: &[u8]) -> Result<usize, u16>` (returns bytes written).
- `pub fn strings_sizes(items: &[&str]) -> (u32, u32)` (count, total bytes incl. NUL); `pub fn write_strings(mem: &mut [u8], ptrs_ptr: u32, buf_ptr: u32, items: &[&str]) -> Result<(), u16>` (args_get/environ_get layout: u32 LE pointer table + NUL-terminated strings).
- `pub fn resolve_guest_path(app: &str, dirfd: u32, guest: &str) -> Result<alloc::string::String, u16>` → kernel path `/sandbox/<app>/<normalised>`; `dirfd != PREOPEN_FD` → `ERRNO_BADF`; any `..` that would leave the root, NUL byte, or empty → `ERRNO_NOTCAPABLE`/`ERRNO_INVAL`; leading `/` and `.` segments normalised.
- `pub fn clock_ns(clock_id: u32, monotonic_ms: u64, unix_ms: Option<u64>) -> Result<u64, u16>` (0 = realtime, 1 = monotonic, 2/3 process/thread cputime = monotonic; realtime without a wallclock anchor → `ERRNO_INVAL`; other ids → `ERRNO_INVAL`).

- [ ] **Step 1: Write failing tests** in `tests/wasi_shim_tests.rs`, mounting `#[path = "../src/kernel/wasi_shim.rs"] mod wasi_shim;`:
  - `app_name_rules`: `"hello"`, `"a-b_9"`, 24×`'a'` ok; `""`, 25×`'a'`, `"Hello"`, `"a/b"`, `".."`, `"a.b"`, `"é"` rejected.
  - `app_id_range`: 31 false, 32 true, 63 true, 64 false, 0 false.
  - `iovec_out_of_bounds_is_efault`: mem len 64, iovec `{ptr: 60, len: 8}` → `gather` `Err(21)`.
  - `iovec_overflow_is_efault`: `checked_range(64, u32::MAX, 2)` → `Err(21)`.
  - `iovec_gather_scatter_roundtrip`: two iovecs over `"hel"`/`"lo"` gather to `b"hello"`; scatter `b"abcdef"` into 3+2 bytes returns `Ok(5)`.
  - `parse_iovecs_cap`: `iovs_len = 1025` → `Err(28)`.
  - `strings_layout`: `["hello","--x"]` sizes `(2, 10)`; `write_strings` places pointers `[buf, buf+6]` and bytes `b"hello\0--x\0"`.
  - `path_resolution`: `("hello",3,"out.txt")` and `("hello",3,"/out.txt")` and `("hello",3,"./a/../out.txt")` → `"/sandbox/hello/out.txt"`; `("hello",3,"../x")` → `Err(76)`; `("hello",4,"x")` → `Err(8)`; `("hello",3,"a\0b")` → `Err(28)`.
  - `clock_ids`: `clock_ns(1, 1500, None)` → `Ok(1_500_000_000)`; `clock_ns(0, 0, None)` → `Err(28)`; `clock_ns(0, 0, Some(2))` → `Ok(2_000_000)`; `clock_ns(9, 0, None)` → `Err(28)`.
- [ ] **Step 2: Run** `cargo test --locked --target host-tuple --test wasi_shim_tests` → FAIL (module missing).
- [ ] **Step 3: Implement** `src/kernel/wasi_shim.rs` with the signatures above; header doc cites the spec and SBX-001.
- [ ] **Step 4: Run** the same command → all PASS; `cargo build --target aarch64-unknown-none --no-default-features --features wasm-apps` builds (wasmi compiles `no_std`).
- [ ] **Step 5: Run** `cargo deny check` → PASS (wasmi, wasmparser licences/advisories); add `wasm-apps` to `tools/ci/feature_matrix.json`.
- [ ] **Step 6: Commit** `feat(wasm): wasi_shim pure leaf + wasmi feature gate`.

### Task 2: Runtime, `app` console verbs, example app (unsigned path)

**Files:**
- Create: `src/kernel/wasm_app.rs` (`#[cfg(feature = "wasm-apps")]`)
- Modify: `src/kernel/cli.rs` — `app` verb dispatch + help family; make `cooperative_busy_check_cancel` `pub(crate)`; delegation tier `app run` → `Full`, `app list|info` → read-only tier; `app` excluded from nothing (no secrets)
- Create: `examples/nxapps/hello/{Cargo.toml,src/main.rs}` (standalone crate; add to root `[workspace] exclude`; `[profile.release] opt-level = "z", lto = true, panic = "abort", strip = true, codegen-units = 1`)
- Modify: `rust-toolchain.toml` targets += `"wasm32-wasip1"` (keep the existing comment style: say why)
- Modify: `Makefile` — `app-build` (`APP=examples/nxapps/hello` → `target/nxapps/<name>.wasm`), `test-wasm-app`
- Create: `tools/qemu_harness/scenarios/wasm_app.py`, helper `tools/qemu_harness/stage_file.py` (`stage(con, path: str, data: bytes)` = `writehex` first chunk then `appendhex`, ≤ 240 data bytes per line so lines stay under `CLI_MAX_LINE = 512`)

**Interfaces:**
- Consumes: Task 1 `wasi_shim::*`; `crate::kernel::rng::getrandom(&mut [u8])`; `crate::kernel::wallclock::{monotonic_ms, now_unix_ms}`; `crate::drivers::wdt::pet()`; `crate::kernel::fs` read/write/stat API (same calls `cat`/`write` use); `crate::kernel::fs_acl::{read_allowed, write_allowed}`.
- Produces:
  - `pub struct RunOptions { pub time_limit_s: u32, pub mem_limit: usize }` with `Default` from Task 1 constants.
  - `pub enum Outcome { Exited(u32), Trapped(&'static str), Interrupted, TimedOut, LoadFailed(&'static str) }`
  - `pub struct RunReport { pub outcome: Outcome, pub fuel_used: u64, pub peak_mem: usize, pub module_sha256: [u8; 32] }`
  - `pub trait Console { fn write(&mut self, fd: u32, bytes: &[u8]); fn read_line(&mut self, buf: &mut [u8]) -> Result<usize, ()>; fn cancel_requested(&mut self) -> bool; }` (`Err(())` from `read_line` = cancelled). cli.rs implements it over `Uart` + `cooperative_busy_check_cancel`.
  - `pub fn run(name: &str, module: &[u8], args: &[&str], caps: CapabilitySet, opts: &RunOptions, console: &mut dyn Console) -> RunReport`
  - `pub fn declared_imports(module: &[u8]) -> Result<alloc::vec::Vec<(alloc::string::String, alloc::string::String, bool)>, &'static str>` (module, name, implemented?) for `app info`.

Runtime rules (beyond the spec's table):
- `Config::consume_fuel(true)`; loop `call_resumable` → on `OutOfFuel` re-fill `FUEL_SLICE`, `wdt::pet()`, check `console.cancel_requested()` → `Interrupted`, wall clock → `TimedOut`, then resume.
- `proc_exit` is a host trap carrying the code → `Exited(code)`; `_start` returning normally → `Exited(0)`.
- Every `wasi_snapshot_preview1` import named in the spec table is defined; the linker additionally defines every *other* import the module declares from `wasi_snapshot_preview1` as an `ERRNO_NOSYS` stub of the declared signature. Imports from any other module → `LoadFailed("unlinked import")`.
- Module bytes > `MODULE_SIZE_MAX`, or failing `Module::new` → `LoadFailed`.
- Memory/table limits through wasmi's `ResourceLimiter`; record peak memory.
- In this task, file imports (`path_open` …) return `ERRNO_NOTCAPABLE` unconditionally — Task 3 wires caps.

Console lines (exact copy):
- `app: <name> exited <code>` · `app: <name> trapped: <kind>` · `app: <name> interrupted` · `app: <name> timed out after <s> s` · `app: <name> load failed: <reason>` · `app: unknown app <name>` · `app: invalid name` · usage `app: usage app run [--time <s>] <name> [args...] | app list | app info <name>`.
- `app list` row: `<name>  <bytes> B  sha256:<first 8 hex>  unsigned|signed caps=<0x..>`.

Example `hello` behaviour: prints `hello from wasm args=<args after argv0 joined by ' '>`, `rand=<u32>`, `t=<monotonic secs>`; flags `--trap` (OOB index panic), `--loop` (infinite busy loop with `black_box`), `--oom` (push 1 MiB `Vec`s forever), `--write` (`std::fs::write("/out.txt", "ok")` then print `write ok` or `write err: <e>`), `--echo` (read one stdin line, print `echo: <line>`), `--exit N` (`std::process::exit(N)`).

- [ ] **Step 1: Write the failing scenario** `wasm_app.py` (boot with `mem="2048M"`, persistent 128 MiB virtio disk at `.state/wasm-app-test.img` as in `ota_delivery.py`; build: the Makefile target runs `make app-build` first and passes the `.wasm` path via env `NEXUSAI_TEST_WASM`). Stage `/opt/nxapps/hello.wasm`. Steps and assertions:
  - `app run hello a b` → `hello from wasm args=a b` and `app: hello exited 0`.
  - `app run hello --exit 7` → `exited 7`.
  - `app run hello --trap` → `trapped:`; then `help` still answers (console live).
  - `app run --time 3 hello --loop` → `timed out after 3 s`; no `watchdog` reset in transcript.
  - `app run hello --loop` then send `\x03` after 2 s → `interrupted`.
  - `stdin_ctrl_c`: `app run hello --echo`, send `\x03` → `interrupted`; then `app run hello --echo` + line `hi` → `echo: hi`.
  - `app run hello --oom` → `trapped:` and console live.
  - `app run hello --write` → `write err:` (unsigned = no caps).
  - `bad_module`: stage `/opt/nxapps/bad.wasm` = `b"not wasm"` → `app: bad load failed:`. `foreign_import`: stage a minimal hand-assembled module (magic+version, one type `()->()`, import `env.foo` func, nothing else — hex literal built in the scenario) as `/opt/nxapps/foreign.wasm` → `load failed: unlinked import`.
  - `app run Bad/Name` → `app: invalid name`; `app run nope` → `app: unknown app nope`.
  - `app list` shows `hello` `unsigned`; `app info hello` lists `fd_write` implemented.
- [ ] **Step 2: Run** `make test-wasm-app` → FAIL (`app` verb unknown).
- [ ] **Step 3: Implement** `wasm_app.rs` (signatures above), the example crate, `app-build`, cli `app` verbs, toolchain target.
- [ ] **Step 4: Run** `make test-wasm-app` → PASS; `cargo test --locked --target host-tuple --test wasi_shim_tests` still PASS; clippy correctness with and without `wasm-apps` clean.
- [ ] **Step 5: Commit** `feat(wasm): wasmi runtime + app run/list/info (unsigned, no caps)`.

### Task 3: Signed manifests, capabilities, file access

**Files:**
- Create: `tools/sign_sandbox_manifest.py` (modelled on `tools/compliance/sign_net_policy_manifest.py`): `sign --key <ed25519 raw/PEM> --script-id N --version N --caps fs-read,fs-write,... --module <file.wasm> --out <file.nsmf>`; `verify --pub <raw32> --manifest <nsmf> --module <wasm>`; `keygen --out-priv --out-pub` (for tests only; prints a warning never to use for production). Layout exactly as `sandbox/manifest.rs` doc (magic `NSMF`, v1, 52-byte header, Ed25519 over SHA-256 of bytes 0..52).
- Create: `tests/python/test_sign_sandbox_manifest.py` (keygen → sign → verify OK; flip one module byte → verify fails; caps name→bit mapping matches `Capability` repr order `NetworkOut=0 … RbacChange=8`).
- Modify: `src/kernel/sandbox/manifest.rs` — doc comment: `source_hash` = SHA-256 of script source **or Wasm module** bytes; add `pub fn install_app(bytes: &[u8]) -> Result<(ScriptId, CapabilitySet), ManifestError>` = parse, reject `script_id` outside `APP_ID_MIN..=APP_ID_MAX` with new `ManifestError::AppIdOutOfRange`, reject a collision with a registered non-app script, then the existing `install` path. Unit tests in the module's existing `#[cfg(test)]` block (compiled by `real_modules` / the crate that already mounts it): `install_app_rejects_id_31`, `install_app_rejects_id_64`, `install_app_accepts_id_32`.
- Modify: `src/kernel/wasm_app.rs` — `pub fn boot_install_manifests()` (iterate `/opt/nxapps/*.nsmf`, `install_app` each once, audit result per file); per-app record of the installed script id in a small `spin::Mutex` table keyed by name; `pub fn resolve_caps(name: &str, module: &[u8]) -> Result<(ScriptId, CapabilitySet), &'static str>`: no `.nsmf` → `(NO_SCRIPT, empty)`; `.nsmf` not yet installed → `install_app` (lazy, once); then `verify_source_hash(id, module)`; any failure → `Err` (fail closed). File imports: preopen fd 3 always reported by `fd_prestat_get` (name `/`); `path_open`/reads require `FsRead`, mutating ops require `FsWrite` (checked via `check_for_script`), then `fs_acl::read_allowed`/`write_allowed` on the resolved path; denial → `ERRNO_NOTCAPABLE` (caps) / `ERRNO_ACCES` (ACL). Create `/sandbox/<name>/` on first write. `set_current_script(id)` for the run, `clear_current_script()` on every exit path.
- Modify: `src/main.rs` — call `wasm_app::boot_install_manifests()` right after `ops_bundle::load_from_fat()` (line ~3078), `#[cfg(feature = "wasm-apps")]`.
- Modify: `src/kernel/fs_write_policy.rs` defaults: add `("rw", "/opt/nxapps/")` next to `/opt/nxskills/`, and update the AGENTS.md ACL defaults sentence.
- Modify: `src/kernel/cli.rs` — refusal line (exact): `app: <name> refused: <reason>` where a hash mismatch reads `refused: module hash does not match its manifest (re-sign with make app-sign)`; `app list` shows `signed caps=0x..` from the table.
- Modify: `Makefile` `app-sign` target wrapping the tool.
- Modify: `tools/qemu_harness/scenarios/wasm_app.py` — second phase.

- [ ] **Step 1: Write failing tests**: the Python signer test; the three `install_app_*` unit tests; scenario phase 2:
  - Boot 1 (same disk): `fs acl set rw /nexusai-ops/`, stage `/nexusai-ops/keys/sandbox.pub.raw` (throwaway key from `keygen` in a temp dir), stage `/opt/nxapps/hello.nsmf` (id 40, caps `fs-read,fs-write`), quit.
  - Boot 2: `app run hello --write` → `write ok`; `cat /sandbox/hello/out.txt` → `ok`; run `--write` again → `write ok` (second-run regression); `app list` → `signed caps=0xc`.
  - `tampered`: stage `/opt/nxapps/hello.wasm` with one byte flipped in a custom section appended by the scenario → `refused: module hash does not match its manifest (re-sign with make app-sign)`.
  - `bad_sig`: stage `/opt/nxapps/hello2.wasm` (original bytes) + `hello2.nsmf` signed by a *different* key → `refused:` (fail closed, does not run).
- [ ] **Step 2: Run** `python3 -m pytest tests/python/test_sign_sandbox_manifest.py`, the unit tests (`cargo test --locked --target host-tuple --test real_modules install_app`), `make test-wasm-app` → FAIL.
- [ ] **Step 3: Implement** the changes listed above.
- [ ] **Step 4: Run** the same three commands → PASS; `make test-cli` still PASS (ACL default change).
- [ ] **Step 5: Commit** `feat(wasm): signed NSMF capabilities, app id range, preopen file access`.

### Task 4: Audit, logging, compliance, docs, CI wiring

**Files:**
- Modify: `src/kernel/audit.rs` — `AuditAction::AppRun = 33` plus every match arm / name table where `IommuFault` appears (grep `IommuFault` across `src/` and `tools/` — the off-device audit decoder must learn 33).
- Modify: `src/kernel/wasm_app.rs` — start row: `audit_log(tick, AuditAction::AppRun, "app_run_start", Success|Denied, u32::from_le_bytes(sha[0..4]))`; end row `"app_run_end"`, `data_hash` = `(kind << 24) | (exit_code & 0x00FF_FFFF)` with kind 0 exited, 1 trapped, 2 interrupted, 3 timed out, 4 load failed, 5 refused. One `logging::log_event(LogEvent { category: LogCategory::Security, actor: "app", action: "run", target: <name>, outcome, reason: <"sha256=<64 hex> id=<n> caps=0x.. outcome=<..> fuel=<n> peak=<bytes>"> })` per run. Capability denials: one `LogEvent` per (run, import name).
- Modify: `docs/compliance/` UCF source — extend SBX-001 to cover Wasm apps; add a risk-register entry (guest code execution; mitigations per spec); regenerate with `python3 tools/compliance/ucf_export.py --emit` and confirm `--check` passes.
- Create: `docs/development/rust-apps.md` (write → `make app-build` → copy to `/opt/nxapps` → optional `make app-sign` → `app run`; WASI subset table; limits; error lines).
- Modify: `HANDBOOK.md` console section (one short `app` entry — HANDBOOK is at its RAG budget, keep it to the verb list and a pointer), `README.md` CLI reference, `AGENTS.md` (module list: `wasi_shim.rs`, `wasm_app.rs`; testing list: `make test-wasm-app`), `Makefile` `test-qemu-ci` += `test-wasm-app`, CI workflow if it installs targets explicitly.
- Modify: `tools/qemu_harness/scenarios/wasm_app.py` — assert after phase 2: `audit verify` passes and transcript `log show` contains `app_run_end` / `sha256=` for hello.

- [ ] **Step 1: Write failing scenario assertions** (above) and a unit test `app_run_action_code_is_33` next to the existing `AuditAction` code tests.
- [ ] **Step 2: Run** `make test-wasm-app` and the unit test → FAIL.
- [ ] **Step 3: Implement** audit/log rows, docs, UCF, CI wiring.
- [ ] **Step 4: Run** `make test-wasm-app`, `cargo test --locked --target host-tuple --tests`, `python3 tools/compliance/ucf_export.py --check`, `cargo fmt --check`, both clippy commands → PASS. Note: main has 6 known pre-existing failing tests (4 planner-prompt, 2 rknpu) — confirm the failure set is unchanged, not zero.
- [ ] **Step 5: Commit** `feat(wasm): AppRun audit + structured log, docs, UCF SBX-001, CI wiring`.

---

## Left to the implementer

- wasmi 2.0 exact API names for resumable calls / limiter (check docs.rs for 2.0.0).
- How `HostState` reaches `&mut dyn Console` inside wasmi host functions (store data holding a raw pointer scoped to `run` is acceptable with a `// SAFETY:` note; prefer a safe design if wasmi allows).
- Errno choices for partially supported calls beyond those fixed above.

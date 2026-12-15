# Rust apps on NexusAI OS via a sandboxed WebAssembly runtime — design

Status: approved 2026-11-04 (builder check folded in). Owner: operator. Size: project (spec → plan → build).

## Intent

Operators and developers should be able to write applications for the device
**in ordinary Rust**, compiled on the host with the real, pinned `rustc`, and
run them on the device without granting them native code execution.

The device does **not** compile Rust. A from-scratch Rust compiler in the
kernel was considered and rejected (multi-year effort, cannot match the
language, and a weaker compliance story than reusing upstream `rustc`).
Porting upstream `rustc` + LLVM to the bare-metal kernel was also rejected
(it needs a full POSIX userland first). Native AArch64 ELF apps
(`src/kernel/elf.rs`) were rejected for this track because every app would
get native execution rights inside a HIPAA-posture threat model.

The chosen shape is the established pattern for untrusted user code on
embedded/medical devices: **host compiles to WebAssembly, device interprets
it in a memory-safe sandbox, every host capability is an explicit,
signed grant.**

## Goals

1. `cargo build --release --target wasm32-wasip1` of an ordinary `std` Rust
   program (one using `println!`, `std::env::args`, `std::time`, `rand` via
   `getrandom`) produces a `.wasm` that runs unmodified on the device.
2. A console verb family `app` runs, lists and inspects installed apps.
3. Apps are confined: a guest bug (OOB, panic, infinite loop, runaway memory)
   ends the app with a reported error. It never corrupts, hangs or resets
   the kernel.
4. Capabilities beyond pure compute + console output are granted only by the
   existing Ed25519-signed sandbox manifest (`NSMF`, UCF SBX-001), bound to
   the SHA-256 of the exact `.wasm` bytes.
5. Every run is audited (who, which module hash, which caps, outcome).
6. Evidence: host unit tests for the pure shim logic, plus one QEMU scenario.

## Non-goals (this design)

- Compiling Rust (or anything) on the device.
- Native EL0 ELF processes (`elf.rs` stays as-is).
- GUI/NXUI, networking, camera, LLM, NPU host imports — future phases,
  each its own design, each gated by a capability.
- WASI preview 2 / component model, threads, SIMD, memory64.
- A JIT. Interpretation is the deliberate choice (W^X stays intact, simpler
  validation story).
- Package manager / app store / OTA delivery of apps (apps are copied onto
  EFS2 like any other file for now).

## Anti-goals (failure even if it "works")

- Any path where an unsigned module obtains FsWrite, PHI, network, key or
  audit capabilities.
- A guest that can stall the cooperative scheduler long enough to trip the
  hardware watchdog or freeze the console without Ctrl-C working.
- A second filesystem permission model. Wasm file access must go through the
  same `fs_acl::read_allowed` / `write_allowed` gate as every other operator
  path.
- Hand-rolled Wasm interpretation or validation when a maintained `no_std`
  interpreter exists.
- A bespoke host ABI where WASI already defines the call.

## Constraints

- `no_std` + `alloc` kernel; `panic = "abort"` on device.
- Dependency must pass `cargo deny` (license allowlist, advisories) and the
  pinned toolchain 1.95.0. `wasmi 2.0.0` (MIT OR Apache-2.0, MSRV 1.86,
  `default-features = false`) satisfies this.
- Cooperative scheduler, single-core interactive console; secondaries are
  restricted by `smp-secondary-tasks` rules (SP1) — the runtime runs on the
  console core only.
- Feature-gated: new Cargo feature `wasm-apps`; must be added to
  `tools/ci/feature_matrix.json`. Default-off in the first landing.
- `clippy::correctness` blocking; dense "why" comments with compliance cites
  (SBX-001, SOC 2 CC8.1, IEC 81001-5-1 §5.4.4).

## Decided design

### Runtime

- Crate: **wasmi 2.0** with `default-features = false`, features
  `libm` (float math without std) and `validate`. No `wat`, no `simd`,
  no `memory64`. Builder may add `deterministic` if float NaN determinism
  matters for tests.
- New module `src/kernel/wasm_app.rs` (runtime glue, feature-gated) and a
  **pure leaf** `src/kernel/wasi_shim.rs` holding everything that does not
  touch wasmi or hardware (argv/environ buffer layout, iovec gathering,
  errno mapping, clock conversion, path normalisation) so it is
  host-testable.
- **Fuel metering with resumable calls**: the guest runs in fuel slices
  (`ResumableCallOutOfFuel`). Between slices the runtime kicks the
  watchdog, polls Ctrl-C on the UART, and checks a wall-clock limit. Ctrl-C
  or limit → the call is dropped and the app ends with `interrupted`.
- **Memory limit** via wasmi's resource limiter: default linear-memory cap
  64 MiB, tables capped; growth beyond the cap fails the guest's
  `memory.grow` (guest sees OOM, kernel unaffected). The app's whole
  `Store` is freed on exit.
- Module size cap (default 16 MiB) checked before parsing.

### Host ABI: WASI preview 1 subset (module `wasi_snapshot_preview1`)

Phase 1 implements exactly what `std` Rust needs for a console program:

| Import | Behaviour | Capability |
|---|---|---|
| `fd_write` fd 1/2 | to the console (UART + `console_log` tee) | none |
| `fd_read` fd 0 | reads a line from the console | none |
| `args_sizes_get` / `args_get` | argv = `[name, args…]` | none |
| `environ_sizes_get` / `environ_get` | empty environment | none |
| `clock_time_get` / `clock_res_get` | realtime + monotonic | none |
| `random_get` | kernel CSPRNG | none |
| `proc_exit` | ends the app with that code | none |
| `sched_yield` | cooperative yield | none |
| `fd_fdstat_get`, `fd_prestat_get`, `fd_close`, `fd_seek` | minimal, correct errno | none |
| `path_open`, `fd_read`/`fd_write` on files, `fd_readdir`, `path_filestat_get`, `path_create_directory`, `path_unlink_file`, `path_rename` | file access under a single preopen | FsRead / FsWrite **and** `fs_acl` |
| anything else | returns `ENOSYS` (never traps the kernel) | — |

- **File access**: one preopened directory, `/sandbox/<app-name>/` (mapped
  as `/` for the guest, the standard WASI preopen pattern). Paths are
  normalised in `wasi_shim` and must not escape the preopen (`..`,
  absolute paths, symlink-free since EFS2 has none). Each resolved path is
  then checked against `fs_acl::read_allowed`/`write_allowed`. Read ops
  require `Capability::FsRead`, mutating ops `Capability::FsWrite`.
- Missing imports are linked as `ENOSYS` stubs so a module that merely
  *references* an unimplemented WASI call still instantiates.

### Trust and capabilities

- An app is `/opt/nxapps/<name>.wasm`, optionally with
  `/opt/nxapps/<name>.nsmf` — an unmodified `NSMF` v1 sandbox manifest
  whose `source_hash` is the SHA-256 of the `.wasm` bytes and whose
  `script_id` identifies the app.
- **Manifest lifecycle** (builder-check correction: `install` is not a
  lookup — its strict `manifest_version` monotonicity rejects a second
  install of the same manifest with `ReplayedVersion`, and the registry is
  RAM-only):
  - At boot (after the ops bundle sets the trust anchor), the kernel scans
    `/opt/nxapps/*.nsmf` and calls `sandbox::manifest::install` once per
    file. `app run` lazily installs a manifest that appeared after boot
    (copied on via SFTP) the same way, once.
  - Every `app run` then only hashes the module and calls
    `verify_source_hash` + `set_current_script` for the duration of the
    run. This is the first production caller of `verify_source_hash` (the
    Python loader never binds a hash) — it gets its own tests.
  - *My call:* app `script_id`s live in a **reserved range 32..=63**; an
    app manifest outside it, or one colliding with an already-registered
    non-app script, is rejected (never `revoke_script` on a Python script).
- **No manifest → the app runs with the empty capability set**: pure
  compute, console I/O, clock, random. All file imports return
  `ENOTCAPABLE`. This keeps "hello world" frictionless without opening any
  data path.
- *My call:* **a manifest that exists but fails** (bad signature, hash
  mismatch, no trust anchor, replay, id out of range) → **`app run`
  refuses to run** and prints the `ManifestError`. Fail closed so a
  misconfiguration is never silently downgraded.
- Update the NSMF layout comment and the SBX-001 UCF text: `source_hash`
  is "SHA-256 of the script source **or Wasm module** bytes".
- Names follow the agentic-data rule: ≤ 24 chars, `[a-z0-9_-]`.
- `/opt/nxapps/` is added to the FS ACL defaults as `rw` (like
  `/opt/nxskills`) so operators can copy apps on via SFTP / console;
  `/sandbox/` is already `rw`.

### Console surface

- `app run <name> [args…]` — runs in the foreground; prints
  `app: <name> exited <code>` / `trapped: <reason>` / `interrupted`.
- `app list` — installed apps with size, hash prefix, signed/unsigned, caps.
- `app info <name>` — full hash, manifest version, caps, imports the module
  declares (and which are unimplemented).
- Delegation tier for the agent console: `app run` is `Full` (it executes
  operator-supplied code), `app list|info` read-only.
- Trap/exit messages are fixed strings plus the wasmi trap kind — never
  guest-controlled formatting into audit fields.

### Audit

- *My call:* the hash-chain `AuditEntry` format is **not** changed
  (`audit_log` takes a `&'static str` resource + one `u32`). Each run
  writes **two** `AuditAction::AppRun` rows (new, discriminant 33 — verified
  free): start (`data_hash` = first 4 bytes of the module SHA-256, result
  Success/Denied) and end (`data_hash` packs exit code / outcome kind).
  The full detail — name, full SHA-256, script id, caps bits, exit/trap,
  fuel consumed, peak memory — goes in one `logging.rs` structured event
  per run, cross-referenced by the hash prefix.
- Capability denials inside a run are logged once per (run, import) to
  avoid flooding.

### Host-side developer workflow

- Add `wasm32-wasip1` to `rust-toolchain.toml` `targets` (needed by CI to
  build the example; increases toolchain download slightly).
- `examples/nxapps/hello/` — a separate cargo crate (excluded from the
  workspace like `boot/rk3588-skeleton`) printing args, time and a random
  number, and exercising the error paths behind flags (`--trap`, `--loop`,
  `--oom`, `--write`).
- `make app-build APP=<dir>` → `target/nxapps/<name>.wasm`;
  `make app-sign APP=<name> SCRIPT_ID=<n> CAPS=<list> KEY=<path>
  VERSION=<n>` → `.nsmf`. Builder-check correction: **no NSMF signer exists**
  (`build_ops_bundle.sh` only copies a pre-signed manifest). Write
  `tools/sign_sandbox_manifest.py`, modelled on the existing
  `sign_net_policy_manifest.py`, with a `--verify` mode.
- *My call — keys:* no key is ever committed (gitleaks). The QEMU test
  generates a throwaway Ed25519 keypair per run, signs the test manifest,
  and stages `nexusai-ops/keys/sandbox.pub.raw` into the test disk image
  so the boot-time trust anchor is set. The production sandbox key is the
  operator's, exactly as for existing SBX-001 manifests.
- `docs/development/rust-apps.md` — how to write, build, sign and run an app.

### Tests (evidence)

- Host: `wasi_shim` pure logic in `tests/kernel_unit_tests.rs` (argv/env
  layout, iovec gather bounds, path escape rejection, errno table).
- Host: a `tests/` crate that runs the real `wasm_app` glue against the
  example `.wasm` under std is **optional** — builder decides if the wasmi
  glue can be mounted host-side without a replica.
- QEMU: `make test-wasm-app` (tools/qemu_harness scenario), added to
  `test-qemu-ci`: hello prints args; exit code reported; `--trap` reports a
  trap and the console stays live; `--loop` ends by the time limit (and by
  Ctrl-C injection) without a watchdog reset; `--oom` fails cleanly;
  `--write` unsigned → `ENOTCAPABLE`, signed with FsWrite → file appears
  under `/sandbox/hello/`, and still works on a second run; a tampered
  `.wasm` next to a valid manifest is refused; two `AppRun` audit rows per
  run, `audit verify` passes.

### Compliance

- New UCF control rows or an extension of SBX-001 covering the Wasm
  sandbox; regenerate the cross-walks with `ucf_export.py --emit`.
- Risk register entry: guest code execution (mitigations: interpreter
  memory safety, fuel/time/memory limits, signed capability grants).
- SBOM picks up `wasmi` + `wasmparser` automatically.

## Left to the builder

- Fuel slice size and the default wall-clock limit (tune so the console
  stays responsive under TCG and on the board; start ~10 M fuel / slice,
  60 s limit, overridable via `app run --time <s>`).
- Exact errno choices for partially supported WASI calls.
- Whether `fd_read` on stdin is line- or byte-buffered (must not block
  Ctrl-C).
- Module caching across runs (fine to re-parse every run in phase 1).
- Whether to enable `wasm-apps` in the default feature set once the QEMU
  scenario and a board smoke pass — a follow-up decision, not this landing.

## Later phases (separate designs)

1. GUI: a `nexus_ui` import module over the NXUI engine.
2. Networking via a capability-gated socket subset.
3. Signed app delivery through OTA (`NXOTAMF2`).
4. LLM / NPU inference imports.

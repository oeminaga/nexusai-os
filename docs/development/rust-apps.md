# Rust apps (sandboxed WebAssembly)

You can write NexusAI OS apps in ordinary Rust (`std`, `println!`,
`std::env::args`, `std::fs`), build them on your workstation with the pinned
toolchain, and run them on the device with `app run`. The device does not
compile Rust. It runs the WebAssembly module in the
[wasmi](https://github.com/wasmi-labs/wasmi) interpreter, inside a sandbox
whose permissions come only from a signed manifest (UCF SBX-001).

Status: feature `wasm-apps`, default-off in Cargo; the Orange Pi 5B LLM
images (`make flash`) include it since 2026-12-12. Verified under QEMU
(`make test-wasm-app`); not yet verified on a board.
Design: `docs/superpowers/specs/2026-11-04-wasm-rust-apps-design.md`.

## 1. Write and build

The example in `examples/nxapps/hello/` is a normal cargo crate. A new app
needs the same release profile, which keeps the module small:

```toml
[profile.release]
opt-level = "z"
lto = true
panic = "abort"
strip = true
codegen-units = 1
```

```bash
make app-build APP=examples/nxapps/hello     # -> target/nxapps/hello.wasm
```

`rust-toolchain.toml` lists `wasm32-wasip1`, so rustup installs the target
automatically. The app's name is its crate directory name: 1 to 24 characters
from `[a-z0-9_-]`.

The kernel image must include the feature, for example
`make build DEV_FEATURE=wasm-apps`.

## 2. Copy it to the device

Apps live in `/opt/nxapps/<name>.wasm`, which the FS ACL makes writable.
Copy the file with SFTP, or with `writehex`/`appendhex` over the console (64
bytes per command; `tools/qemu_harness/stage_file.py` automates this).

## 3. Run it

```text
app run [--time <s>] <name> [args...]
app list
app info <name>
```

| Console line | Meaning |
|---|---|
| `app: <name> exited <code>` | `main` returned (0) or called `std::process::exit` |
| `app: <name> trapped: <kind>` | guest fault, e.g. a panic (`panic = "abort"` traps) or out-of-bounds access |
| `app: <name> interrupted` | Ctrl-C (or Ctrl-X), including while the app waits for input |
| `app: <name> timed out after <s> s` | wall-clock limit (default 60 s, `--time 1..3600`) |
| `app: <name> load failed: <reason>` | not a Wasm module, too large, or it imports something the sandbox does not provide |
| `app: <name> refused: <reason>` | the app has a manifest and it failed: see section 4 |

`app info` lists every import the module declares, marked `implemented`,
`stub (ENOSYS)` or `unlinked (load will fail)`.

### Limits

| Limit | Value |
|---|---|
| Module file | 16 MiB |
| Linear memory | 64 MiB (growth past it fails inside the guest) |
| Wall clock | 60 s default, `--time` up to 3600 s |
| Open files | 32 at once, 16 MiB each, 32 MiB of file buffers per run in total (`ENOSPC` past it) |
| One `fd_write` / `fd_read` | 16 KiB (a short write; `write_all` loops) |
| Environment | empty |

The interpreter runs in fuel slices. Between slices it pets the watchdog and
polls Ctrl-C, so a guest `loop {}` can't freeze the console.

## 4. Grant permissions (optional)

An app without a manifest runs with **no capabilities**. It gets console I/O,
arguments, clocks and random numbers, and any file access returns
`Capabilities insufficient (os error 76)`.

To grant capabilities, sign a manifest bound to the exact module bytes:

```bash
make app-sign APP=hello KEY=<operator-ed25519.pem> PQ_KEY=<operator-mldsa65.pem> \
  SCRIPT_ID=40 VERSION=1 CAPS=fs-read,fs-write
# -> target/nxapps/hello.nsmf ; copy it to /opt/nxapps/hello.nsmf
```

- `SCRIPT_ID`: 32 to 63, unique per app.
- `VERSION`: must increase every time you re-sign the same app.
- `CAPS`: `network-out`, `network-in`, `fs-read`, `fs-write`, `phi-read`,
  `phi-write`, `key-export`, `audit-write`, `rbac-change`. This phase only
  uses `fs-read`/`fs-write`.
- The manifest is signed hybrid (Ed25519 + ML-DSA-65); `make app-sign`
  refuses to run without `PQ_KEY`.
- The device must trust the signing key: its 32-byte raw Ed25519 public key
  is provisioned as `nexusai-ops/keys/sandbox.pub.raw` and the ML-DSA-65
  public key as `nexusai-ops/keys/sandbox_mldsa65.pub` (the ops bundle,
  `src/kernel/ops_bundle.rs`). `tools/sign_sandbox_manifest.py keygen` exists
  for labs and tests. Production keys follow the operator's key-custody
  process.

Manifests install at boot, or on first `app run` if copied in later.
**Rebuilding the app changes its hash, so re-sign it.** Until you do,
`app run` reports `refused: module hash does not match its manifest (re-sign
with make app-sign)`. Any failing manifest (bad signature, missing trust
anchor, replayed version, ID out of range) refuses the run. The app never
falls back to running without capabilities.

### Files

The app sees one directory, `/`, which is `/sandbox/<name>/` on the device.
Paths can't leave it. Every access needs the matching capability (`fs-read`
or `fs-write`) and must also be allowed by the operator FS ACL
(`fs acl list`). Creating a file creates it on disk right away, so a missing
directory or a full volume fails at open. Writes reach the file system when the
file is closed, or when the app exits. Handles to the same file share one
buffer. If a write-back still fails, the end line says so:
`app: <name> exited 0 (1 file write-back(s) FAILED - data not saved)`. The
preopen root can't be renamed, and a directory can't be moved into itself.

## WASI support

Module `wasi_snapshot_preview1` only. Implemented: `fd_write`, `fd_read`,
`fd_seek`, `fd_tell`, `fd_close`, `fd_fdstat_get`, `fd_filestat_get`,
`fd_prestat_get`, `fd_prestat_dir_name`, `fd_readdir`, `path_open`,
`path_filestat_get`, `path_create_directory`, `path_unlink_file`,
`path_remove_directory`, `path_rename`, `args_*`, `environ_*`,
`clock_time_get`, `clock_res_get`, `random_get`, `proc_exit`, `sched_yield`.
Any other WASI import loads as a stub returning `ENOSYS`. Networking, GUI
and LLM imports are planned as later, separately designed phases.

**Wall clock.** While the device clock is unset (no RTC time, no NTP yet) the
realtime clock answers `EINVAL`; the kernel does not invent 1970. Rust's
`SystemTime::now()` panics on that error and the app ends as `trapped: wasm
unreachable`. Use `Instant` for durations, and read the wall clock through the
`clock_time_get` import as `examples/nxapps/hello` does (`unix_secs`).

## Audit

Each `app run` writes two `APP_RUN` rows to the audit chain (`app_run_start`,
`app_run_end`) and one structured event:

```text
actor=app:<name> action=run target=<module sha256> outcome=<success|failure|denied>
  reason=<outcome>:<code>/id:<script id>/caps:<hex>/peak:<bytes>/fuel:<n>
```

A capability denial adds one `action=capability-deny` event per run and
import (`log show event`).

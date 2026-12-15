# CI Truth: Build and Test What Ships Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make CI build the configurations that ship (default features incl. MicroPython, every `board-*` bundle, `medical-device`, `agentic-os`) with the pinned 1.95.0 toolchain from a clean clone, and make it execute real security/kernel modules (not replicas), QEMU integration tests and the Python/tooling suites, with honest coverage and a readiness gate that consumes executed evidence.

**Architecture:** Two composite actions (`rust-pinned`, `setup-micropython`) give every job the exact toolchain and a pinned+patched MicroPython tree; Rust jobs run on `ubuntu-24.04-arm` because the kernel bin is compiled for the host whenever an integration test builds and `src/arch/aarch64.rs` carries unconditional aarch64 `asm!`. A new host crate `tests/real_modules.rs` mounts the REAL `crypto.rs`/`audit.rs`/`keystore.rs`/`auth/*`/`tls.rs`/`allocator.rs` behind the recording audit shim (C-AUDITSHIM), and a prompt-driven Python QEMU harness replaces sleep/fifo Makefile recipes; every job writes a machine-readable evidence part that the production-readiness gate consumes instead of source-string markers.

**Tech Stack:** GitHub Actions (ubuntu-24.04 / ubuntu-24.04-arm), rustup + `rust-toolchain.toml` (1.95.0), cargo (`--target host-tuple`, stable since 1.91), cargo-llvm-cov, Python 3.12 stdlib + PyYAML, QEMU `virt` (TCG), OpenSSH client, bash.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md` — testing-ci-release-01, -02, -03, -04, -06, -07, -12, -14, -15, -16, -18, -20, -v01, -v04, -v06; board-support-v02, board-support-12; documentation-dx-17, -19, -v04; core-kernel-13; networking-23; security-crypto-trust-13; audit-logging-observability-11; agent-control-plane-18; python-runtime-gui-11; storage-fs-ota-17; platform-boot-time-power-20; drivers-hardware-22; medical-protocols-compliance-08; appendix APPX:board-support-v03 (line 4887), APPX:platform-boot-time-power-v05 (line 5042), APPX:testing-ci-release-v01 (line 5142), APPX:testing-ci-release-v04 (line 5313), APPX:testing-ci-release-v06 (line 5331). Program roadmap: `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

---

## Global Constraints

- **CI has not executed a single job since June 2026.** `gh run view 35021772627` (2026-09-15): every job "was not started because recent account payments have failed"; the last runs that executed (e.g. 31730423392, 2026-08-13) failed in every Rust job. Nothing in this plan can be verified on GitHub until Owner Decision 1 is resolved; every task therefore also has a local verification path (macOS host + `tools/ci/linux_local.sh` in an arm64 Ubuntu container).
- The working tree carries many other people's uncommitted/staged changes (`git status` shows `M`/`A` on Makefile, Cargo.toml, AGENTS.md, HANDBOOK.md, README.md, src/…). Commit ONLY your own hunks: `git add -p <file>` for any file that already shows `M`/`MM` in `git status`, explicit paths otherwise. Never `git add -A`, `git stash`, `git checkout -- <file>` or `git reset`.
- Kernel code stays `no_std` (`core`/`alloc`). Anything `std` in a `src/` file must be under `#[cfg(test)]` (only compiled by host test crates; `[[bin]] test = false` means the kernel image never sees it).
- Never enable danger flags in any matrix entry, test or script: `npu-high-dram-model-heap`, `smp-secondary-tasks`, `rknpu-stub-blobs`, `mali-stub-blobs` (a policy test in Task 6 enforces this).
- Host tests run with `cargo test --locked --target host-tuple …` (macOS: aarch64-apple-darwin; CI/containers: aarch64-unknown-linux-gnu). Never `--target x86_64-unknown-linux-gnu` for anything that builds an integration test (the kernel bin cannot compile on x86_64).
- `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/IEC62304_TRACEABILITY.csv`, `docs/compliance/RISK_TREATMENT_PLAN.md` are GENERATED: edit only `docs/compliance/UCF_CONTROLS.yaml`, then `python3 tools/compliance/ucf_export.py --emit` and `--check` (C-UCFCHECK, owned by TRUTH).
- Every new security-relevant config/workflow file carries a header comment citing its controls (SOC2 CC7.1/CC8.1, IEC 62304 §5.1.10/§5.5.5/§5.6/§5.7/§8.1.2, IEC 81001-5-1 §5.5.4, ISO 27001 A.8.25/A.8.29) in the style of `clippy.toml`/`deny.toml`.
- Comments explain WHY with a date (`2026-09-29`, finding id). Keep existing dated memory-note comments intact.
- Do not run `cargo` concurrently with other agents in the same checkout while `target/` is locked; the disk is ~96 % full — use `tools/ci/linux_local.sh` (named volumes) rather than a second host `target/`.
- Board time is scarce: this workstream needs exactly ONE Orange Pi 5B flash (see Board verification batch); everything else is host/QEMU.
- Commit messages: conventional commits, each ending with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Host-architecture build of the kernel bin.** Cargo builds a package's bins for every integration test, so `cargo test --tests` compiles `src/main.rs` for the host; `src/arch/aarch64.rs` has unconditional `asm!("mrs {0}, daif")` (lines 96-138) and `extern "C"` linker symbols (`__bss_start`, `__heap_start`). This works on aarch64-apple-darwin and must also link on aarch64-unknown-linux-gnu. Test: Task 5 runs `tools/ci/linux_local.sh host-tests` (arm64 Ubuntu container) before relying on CI, and the policy check in Task 5 fails any workflow that runs `cargo test`/`cargo llvm-cov` on an x86_64 runner.
2. **Revived inline tests racing on global state.** The 127 dead tests were never run; several mutate process-global statics (`keystore::BACKEND`, `step_up::TABLE`, `security::TRUSTED_KEYS`, `tls::PINNED_CLIENT_CERT_*`, the global `AUDIT_LOG` ring, the in-memory FS). Under libtest's parallel threads they can flake. Test: Task 9 step "run `real_modules` 20× with `--test-threads=8`" and the `test_serial()` guards added there.
3. **GNU vs BSD tooling and orphaned QEMU processes.** Current recipes use `dd bs=1m` (rejected by GNU dd, Makefile `test-ota-delivery`), `xxd` (not installed on Ubuntu runners), `/tmp` fifos with fixed names, and `( … &) ; qpid=$$!` which captures the subshell PID so `kill $$qpid` misses QEMU (`test-fw`, `test-cloud`; the 2026-08-16 note in `test-cli` documents the same bug). Test: Task 15 `test_close_reaps_child` asserts the harness leaves no child process, and scenarios use Python for disk images/hex.
4. **Clean-clone divergence.** Files present on the developer Mac but not in git make local builds pass and CI fail: `assets/video_raw.bin` (gitignored `*.bin`, `include_bytes!`'d at `src/main.rs:161` and `src/kernel/video.rs:81`), `third_party/micropython` (a LOCAL commit `5a737a0` on top of upstream v1.22.2 that exists on no remote), `.venv`, `boot/rk3588-skeleton/bl31.elf`. Test: Task 2 `check_include_targets.py` (fails on any `include_bytes!/include_str!` of an untracked path) and `tools/ci/linux_local.sh` building from `git clone` of HEAD.
5. **Coverage denominator games.** llvm-cov totals include `tests/*.rs` (test code is ~100 % covered) and absolute paths from a different checkout root (`/home/runner/work/OS/OS/src/...`). Test: Task 13 `test_excludes_non_src_files_and_normalises_absolute_paths` and `test_reachable_ratio_uses_all_src_files`.

---

## Findings covered

| Finding | Sev | Status in current tree (verified 2026-09-29) | Task(s) |
|---|---|---|---|
| testing-ci-release-01 | blocker | confirmed — `tests/kernel_unit_tests.rs` (106 distinct `#[path]` targets) mounts none of tls/crypto/keystore/ota/sshd/net/allocator/audit; `Cargo.toml:312-315` `[[bin]] test = false` | 8, 9, 10, 11, 12, 15, 16 (rest reassigned, see Handoffs) |
| testing-ci-release-02 | high | confirmed — recomputed: exactly 20 unmounted files / 127 `#[test]` (crypto 16, auth/session 15, uaccess 11, …) | 8, 9, 14 |
| testing-ci-release-03 | high | confirmed + worse — `build.rs:1404/1413`, `micropython_port/Makefile:33-34` (`CC = aarch64-elf-gcc`); `third_party/micropython` HEAD `5a737a08` is a local commit (not on any remote); ALSO `assets/video_raw.bin` is untracked but `include_bytes!`'d (`src/main.rs:161`, `src/kernel/video.rs:81`), so even `--no-default-features` fails on a clean runner (CI run 31730423392 log: "couldn't read src/kernel/../../assets/video_raw.bin") | 2, 3, 5 |
| testing-ci-release-04 | high | confirmed — `.github/workflows/ci.yml:88-100` single 70 % over `--test kernel_unit_tests`; `UCF_CONTROLS.yaml` SDLC-006 `status: implemented` | 13 |
| testing-ci-release-06 | high | confirmed — stub `kernel::audit` at `tests/kernel_unit_tests.rs:1960` declares `audit_log(_tick: u64, …)` while `src/kernel/audit.rs:457` takes `user_id: u32`; replica `kernel::crypto` at :2169; replicas at :6570, :6693, :6822, :7379; `keystore.rs:54,294,315`, `rng/health.rs:34,222`, `tls.rs:281-308` compile audit OUT under `cfg(test)` | 8, 9, 10 (firewall/RBAC/uaccess replicas reassigned) |
| testing-ci-release-07 | high | confirmed — no `qemu`/`make test` in `.github/workflows/*`; `Makefile:3713` test-cli `sleep 2`/`sleep 10`; `test-fw` (`Makefile:3907`) uses the `( … &)` PID bug | 15, 16 |
| testing-ci-release-12 | medium | confirmed + worse — `ci.yml:75,90-91` only `kernel_unit_tests` and on x86_64, where the kernel bin cannot compile at all | 5, 13 |
| testing-ci-release-14 | medium | confirmed — `scripts/production-readiness-checks.sh:294-306` greps target names; no workflow runs it | 18 |
| testing-ci-release-15 | medium | confirmed — `src/main.rs:1,8` crate-wide allows; `ci.yml:52-55`; `clippy.toml:6` msrv 1.78 vs `rust-toolchain.toml:2` 1.95.0 | 1 (msrv), 20 (ratchet); allow removal → KERNEL |
| testing-ci-release-16 | medium | confirmed — 45 tracked one-offs (12 root dot files, `fix*.py`×7, `fix.patch`, `fix.sed`, `patch_*.py`×18, 4 root `*.rs` scratch files, 2 screenshots incl. `src/Screenshot…PM.png`), `src/kernel/{medimg,webhook}.py`, 45 root `*.expect`/`test_*.sh` harnesses | 19 |
| testing-ci-release-18 | medium | confirmed — no workflow builds `boot/rk3588-skeleton` or `tools/miot-provision`; `tests/gui_python/run_gui_ci_tests.sh` unused | 7, 17 |
| testing-ci-release-20 | low | confirmed + more — `security-nightly.yml:52` unreachable, `log-retention-check.yml:22` `if: false`, mutable tags; ALSO `ci.yml:79-80` job permissions drop `contents: read` (checkout of the private repo fails: "repository not found" in run 31730423392) and `ci.yml:158` `semgrep ci` rejects `--error --strict` | 5 (staleness-as-failure → COMPLY) |
| testing-ci-release-v01 | medium | confirmed — `dtolnay/rust-toolchain@stable` at `ci.yml:16,26,34,63,72,83,110,119,140`, `release.yml:26`, `security-nightly.yml:13`; `@nightly` at `fuzz-nightly.yml:17` | 1 |
| testing-ci-release-v04 | medium | confirmed — `tests/python/test_sshd_hardening_cli.py:40-48` substring checks; `Makefile:3952-3988` greps status banners only | 12, 15 |
| testing-ci-release-v06 | low | confirmed — `.cargo/config.toml:29`, `Makefile:4403,4405,4425,4429,4435`, `rust-toolchain.toml:4` | 1 |
| board-support-v02 | medium | confirmed — `grep -rn 'board-\|soc-rk3588' .github/workflows` → nothing | 6 |
| board-support-12 | medium | confirmed — `test-flash-tools`, `test-provision`, skeleton crate in no workflow | 7, 17 |
| documentation-dx-17 | low | confirmed — no `help`, implicit default goal `build:` at `Makefile:395`; AGENTS.md "~4800 lines"/"~150 kernel modules" | 21 |
| documentation-dx-19 | high | confirmed — no `.gitmodules`; `.gitignore` `third_party/*`; `ci.yml:15` `submodules: false`; Makefile `build-micropython` clones upstream HEAD unpinned and WITHOUT the local patch | 3, 5 |
| documentation-dx-v04 | high | confirmed — `release.yml:31` default-feature build on a checkout without MicroPython | 3, 5 (signing/board images → SUPPLY) |
| core-kernel-13 | high | confirmed — allocator/frame_allocator/scheduler/vm/ipc/syscall/interrupts/supervisor unmounted; `tests/kernel_unit_tests.rs:8747` uaccess mirror | 11 (allocator, frame_allocator); rest → KERNEL / FAULT |
| networking-23 | medium | reassign → NET (net.rs routing/ARP pure part, C-NET) and NETSTK (dhcp/dns/http2/firewall enforcement); this plan supplies the harness (Task 8) and QEMU job (Task 16) | 8, 16 (enablers) |
| security-crypto-trust-13 | high | confirmed — crypto/keystore/tls/auth/rng-health unmounted; replicas at `tests/kernel_unit_tests.rs:6570,6693` | 8, 9, 10 (sshd/rbac/attestation/monotonic → CONSOLE/ROT/KEYS) |
| audit-logging-observability-11 | high | confirmed — replica chain at `tests/kernel_unit_tests.rs:6822`; `audit.rs` unmounted | 8, 9 (logging/metrics/mgmt_api/supervisor → AUDIT/FAULT) |
| agent-control-plane-18 | medium | reassign → AGENT (pure policy split of agent_control, porting `test-agent-*` expect suites onto the Task 15 harness) | 15 (harness enabler) |
| python-runtime-gui-11 | high | confirmed — suites absent from CI; device-profile fidelity → PYGUI | 17 |
| storage-fs-ota-17 | high | confirmed — no QEMU storage/OTA job; ota.rs unmounted | 16 (CI job); two-boot OTA + ota.rs mount → OTA |
| platform-boot-time-power-20 | medium | reassign → FAULT (supervisor/power/psci mounts, QEMU reboot/watchdog scenario on the Task 15 harness `wait_exit`) and TIME (ntp/bootinfo) | 15, 18 (enablers) |
| drivers-hardware-22 | medium | reassign → BOARD (pure register-math splits) and SOAK (board-in-the-loop); Task 13's reachable-src ratchet makes progress visible | 13 (enabler) |
| medical-protocols-compliance-08 | high | confirmed — no `medical` in any workflow; `make test-medical-e2e` (`Makefile:3752`) local-only; listener mounts + C-STORE client → MED | 6, 16 |
| APPX:board-support-v03 (line 4887) | medium | confirmed (duplicate of board-support-v02) | 6 |
| APPX:platform-boot-time-power-v05 (line 5042) | medium | confirmed — `scripts/production-readiness-checks.sh:388-395` has no watchdog/time/thermal/reboot check; `docs/PRODUCTION_READINESS.md` blockers 1-6 omit platform safety | 18 |
| APPX:testing-ci-release-v01 (line 5142) | medium | confirmed — `production-readiness-checks.sh:281` `find -iname '*sbom*'` matches `tools/compliance/generate_sbom.sh`; marker greps :223-259 | 18 |
| APPX:testing-ci-release-v04 (line 5313) | low | confirmed (duplicate of testing-ci-release-v06) | 1 |
| APPX:testing-ci-release-v06 (line 5331) | low | confirmed — `build.rs` 1,483 lines, 0 tests; OTA pubkey validation `build.rs:1312-1322`, LBA parsing `:1270-1302`, git identity `:121-146` and duplicated inline at `:1241-1262` | 2 (branding emission tests → SUPPLY) |

---

## Contracts

### Produced

**C-AUDITSHIM** (named in the program; owner: this plan). Files: `tests/support/audit_shim.rs`, `tests/support/fs_mem.rs`, host crate `tests/real_modules.rs` (`[[test]] name = "real_modules"`, `required-features = ["host-unit-tests"]`).
Adaptation vs the sketch: the shim is not a hand-written stub; it `#[path]`-mounts the REAL `src/kernel/audit.rs` and re-exports it, so it can never drift again. Mount it as `crate::kernel::audit`. Requires the crate to provide `crate::kernel::crypto::sha256` (mount real `crypto.rs`) and `crate::kernel::fs` (mount `tests/support/fs_mem.rs`).

```rust
// tests/support/audit_shim.rs  (mounted as crate::kernel::audit)
pub use real::*;                       // AuditAction, AuditResult, AuditEntry, AUDIT_LOG, audit_log, …
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded { pub user_id: u32, pub action: &'static str, pub resource: &'static str,
                      pub result: &'static str, pub data_hash: u32 }
pub fn serial() -> std::sync::MutexGuard<'static, ()>;
pub fn mark() -> usize;                                   // position in the global ring
pub fn records_since(mark: usize) -> Vec<Recorded>;       // oldest first, race-tolerant
pub fn assert_logged(since: usize, action: &str, resource: &str, result: &str) -> Recorded;
pub fn assert_not_logged(since: usize, resource: &str);
// action/result strings are AuditAction::as_str()/AuditResult::as_str() ("CONFIG_CHANGE", "DENIED", …)

// tests/support/fs_mem.rs  (mounted as crate::kernel::fs) — same signatures as src/kernel/fs.rs:3001-3269
pub enum FsError { NotInitialized, AlreadyExists, NotFound, BufferTooSmall, Corrupted, NoBlockSpace }
pub enum NodeType { File, Directory }
pub fn resolve_path(&str) -> Result<Option<u16>, FsError>;   pub fn stat_path(&str) -> Result<(NodeType, u64), FsError>;
pub fn create_dir_path(&str) -> Result<u16, FsError>;       pub fn create_file_path(&str, &[u8]) -> Result<u16, FsError>;
pub fn append_file_path(&str, &[u8]) -> Result<(), FsError>; pub fn read_file_path(&str, &mut [u8]) -> Result<usize, FsError>;
pub fn rename_path(&str, &str) -> Result<(), FsError>;       pub fn delete_path(&str) -> Result<(), FsError>;
// test controls
pub fn serial() -> std::sync::MutexGuard<'static, ()>; pub fn reset(); pub fn put(&str, &[u8]);
pub fn get(&str) -> Option<Vec<u8>>; pub fn set_read_error(Option<FsError>); pub fn set_append_failure(bool);
```

Consumers: AUDIT (audit.rs durability tests), KEYS (key roles, signed_conf), ENT (rng health wiring), EGRESS (server_pin/webhook), MED (listener state machines), EFS2 (disk_crypto), ROT (attestation), CONSOLE (rbac), KERNEL (uaccess, vm), NET (net.rs pure part). Each adds its module to `tests/real_modules.rs` (or a sibling crate following the same pattern) and removes its entry from `tools/ci/dead_inline_tests_allowlist.txt`.

**C-QEMUHARNESS** (new, owner: this plan). `tools/qemu_harness/harness.py`:

```python
def qemu_virt_argv(kernel: str, *, cpu_args: Sequence[str] = ("-cpu", "cortex-a72"), smp: int = 4,
                   mem: str = "512M", extra: Sequence[str] = ()) -> list[str]
class HarnessTimeout(AssertionError)
class QemuConsole:
    def __init__(self, argv: Sequence[str], log_path: str) -> None
    def start(self) -> "QemuConsole"                 # also a context manager (__enter__/__exit__)
    pid: int                                          # property
    def boot(self, timeout: float) -> None            # banner, then the first prompt
    def expect(self, pattern: str, timeout: float) -> re.Match   # ANSI-stripped, advances cursor
    def wait_transcript(self, pattern: str, timeout: float) -> None  # whole transcript, cursor unchanged
    def send_line(self, line: str) -> None
    def run(self, line: str, timeout: float = 60.0, expect: str | None = None) -> str  # waits for prompt " % "
    def transcript(self) -> str                       # ANSI-stripped full text
    def assert_transcript(self, pattern: str, message: str) -> None
    def assert_not_transcript(self, pattern: str, message: str) -> None
    def wait_exit(self, timeout: float) -> int        # for reboot/shutdown scenarios (FAULT)
    def close(self) -> None                           # terminate + reap, never leaves a child
BANNER = r"NexusAI OS: uart cli ready"
def free_tcp_port() -> int
```
Scenarios live in `tools/qemu_harness/scenarios/<name>.py` exposing `def run(kernel: str, log: str, cpu_args: list[str]) -> None`; `tools/qemu_harness/run_scenario.py <name> --kernel ELF --log PATH --qemu-cpu "-cpu cortex-a72"`. Consumers: FAULT (reboot/watchdog), SVC (listener liveness during `python`), OTA (two-boot confirm/rollback), AGENT (port `test-agent-*`), MED (C-STORE), TIME (NTP).

**C-EVIDENCE** (new, owner: this plan). `tools/ci/record_results.py` writes parts and merges them into `dist/evidence/ci-results.json`:

```json
{"schema": "nexusai-ci-evidence/1", "commit": "<sha>", "generated_utc": "2026-10-01T12:00:00Z",
 "suites": [{"name": "host:cargo-test", "status": "pass|fail", "counts": {"passed": 0, "failed": 0, "ignored": 0}, "log": "host-tests.log"}],
 "tests":  [{"name": "real_modules::tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited", "status": "ok|failed|ignored"}]}
```
CLI: `record_results.py libtest --suite NAME --log FILE --exit-code N --out PART`; `record_results.py make --suite NAME --exit-code N --log FILE --out PART`; `record_results.py merge PART... --commit SHA --out FILE`; `record_results.py query --evidence FILE (--suite NAME | --test SUBSTR)` → exit 0 pass / 1 not passed / 2 file missing.
Board evidence (consumed by the readiness gate, populated by SOAK/FAULT/TIME): `docs/evidence/board/manifest.json` = `{"schema": "nexusai-board-evidence/1", "entries": [{"check": "watchdog_reset_recovers", "result": "pass", "commit": "<sha>", "image": "make image-orangepi-5b-llm", "log": "docs/evidence/board/<date>/<file>.log"}]}`.

**C-FEATUREMATRIX** (new): `tools/ci/feature_matrix.json` — the single list of cargo feature configurations CI compiles; any workstream adding a bundle/profile feature adds an entry (policy test enforces coverage of every `board-*`, `medical-device`, `agentic-os`, `qemu-hvf*`).

### Consumed

- **C-UCFCHECK** (TRUTH): this plan edits SDLC-005 (note) and SDLC-006 (status/notes/references) in `docs/compliance/UCF_CONTROLS.yaml` and regenerates with `--emit`; it does not change the checker.
- **C-KEYROLES** (KEYS): Task 10's TLS pin test provisions the key via `crate::kernel::tls_pinfile::PIN_VERIFY_KEY_ID` (today `0xD604`), never a literal, so KEYS' `KeyRole::PinManifestVerify` change only needs that constant/ call site updated.
- **C-ENTROPY** (ENT): `tests/real_modules.rs` stands in a deterministic `kernel::rng::getrandom`; when ENT adds `rng::require_healthy()`/`health_ok()`, ENT extends that shim module (and mounts `rng/mod.rs`'s pure parts if split).
- **C-FAULT / C-TIME**: the readiness gate's platform-safety blockers (Task 18) key on board-evidence check names (`watchdog_reset_recovers`, `panic_persists_reason_and_resets`, `reboot_command_resets`, `wallclock_set_from_ntp`, `thermal_trip_throttles`), not on their code; FAULT/TIME/SOAK record those entries.

---

## File Structure

Created:
- `.github/actions/rust-pinned/action.yml` — installs exactly the `rust-toolchain.toml` toolchain, exports `HOST_TARGET`, fails on mismatch.
- `.github/actions/setup-micropython/action.yml` — cross GCC + pinned/patched MicroPython tree (cached).
- `tools/ci/check_workflow_policy.py` — workflow lint: no floating toolchains, SHA-pinned actions, arm runners for host tests, checkout permissions.
- `tools/ci/check_include_targets.py` — fails on `include_bytes!/include_str!` of untracked files.
- `tools/ci/linux_local.sh` — runs the arm64 Linux CI Rust steps locally in a container from a clean `git clone`.
- `tools/ci/record_results.py` — C-EVIDENCE recorder/merger/query.
- `tools/ci/feature_matrix.json`, `tools/ci/run_feature_matrix.py` — C-FEATUREMATRIX.
- `tools/ci/coverage_gate.py`, `tools/ci/coverage_thresholds.json`, `tools/ci/coverage_baseline.json` — honest coverage gate.
- `tools/ci/check_dead_inline_tests.py`, `tools/ci/dead_inline_tests_allowlist.txt` — no new dead inline tests.
- `tools/ci/check_tree_hygiene.py`, `tools/ci/hygiene_allowlist.txt` — no new stray artefacts.
- `tools/ci/lint_ratchet.py`, `tools/ci/lint_baseline.json` — clippy warning ratchet.
- `tools/ci/requirements-ci.txt` — pinned Python deps for CI and `.venv`.
- `tools/ci/tests/test_*.py` — unit tests for every script above.
- `tools/third_party/micropython.pin`, `tools/third_party/patches/micropython/0001-nexusai-port-nlr-vm-pystack-hardening.patch` — MicroPython pin + the local port patch.
- `scripts/fetch_micropython.sh` — reproducible fetch + patch + tree-hash verification (+ optional unix port).
- `build_support/pure.rs` — pure build-script logic (raw demo video, LBA/env parsing, OTA pubkey validation) shared by `build.rs` and host tests.
- `tests/real_modules.rs`, `tests/support/audit_shim.rs`, `tests/support/fs_mem.rs` — C-AUDITSHIM + real-module host crate.
- `src/kernel/sshd_throttle.rs` — pure SSH brute-force throttle split out of `sshd.rs`.
- `tools/qemu_harness/harness.py`, `run_scenario.py`, `scenarios/{__init__,cli,fw,sshd,ota_delivery}.py`, `tests/{fake_console,test_harness}.py` — C-QEMUHARNESS.
- `docs/evidence/board/manifest.json` — board evidence manifest (empty entries).

Modified:
- `.github/workflows/{ci,release,security-nightly,fuzz-nightly,log-retention-check}.yml` — pinned toolchain, SHA pins, jobs.
- `rust-toolchain.toml` (drop `aarch64-apple-darwin` target), `.cargo/config.toml` (`test-host` alias), `clippy.toml` (msrv), `Cargo.toml` (`rust-version`, `[[test]] real_modules`), `tools/miot-provision/.cargo/config.toml` (`host-tuple`).
- `Makefile` — `HOST_TARGET`, harness-based `test-cli/test-fw/test-sshd/test-ota-delivery`, `test-qemu-ci`, `fetch-micropython`, `ci-*` targets, `help`, `.DEFAULT_GOAL`.
- `build.rs` — uses `build_support/pure.rs`, generates `$OUT_DIR/video_raw.bin`, points at `scripts/fetch_micropython.sh`.
- `src/main.rs:161`, `src/kernel/video.rs:81` — include the generated video from `OUT_DIR`.
- `micropython_port/Makefile:33-34` — `CROSS_COMPILE ?= aarch64-elf-`.
- `src/kernel/keystore.rs`, `src/kernel/rng/health.rs`, `src/kernel/tls.rs`, `src/kernel/auth/step_up.rs`, `src/kernel/auth/session.rs` (comment), `src/kernel/audit.rs` (comment) — stop compiling audit out under `cfg(test)`; test serialisation guards.
- `src/kernel/allocator.rs` — `global_allocator` only on `target_os = "none"`; fix `bytes_freed` over-count on successor merge.
- `src/kernel/sshd.rs`, `src/kernel/mod.rs` — use `sshd_throttle`.
- `tests/kernel_unit_tests.rs` — delete 4 replica modules; mount `build_support/pure.rs` and `sshd_throttle.rs`.
- `tests/python/test_sshd_hardening_cli.py` — follow the throttle split.
- `scripts/production-readiness-checks.sh`, `docs/PRODUCTION_READINESS.md` — evidence-driven gate, Blocker 7.
- `docs/compliance/UCF_CONTROLS.yaml` (+ generated views) — SDLC-005 note, SDLC-006.
- `.pre-commit-config.yaml` — hygiene hook.
- `AGENTS.md`, `HANDBOOK.md`, `docs/development/submodule-migration.md` — commands/facts this plan changes.
- Deleted (Task 19): 45 tracked one-off files listed in that task.

---
### Task 1: Pin the toolchain everywhere and make host-test commands host-agnostic

Closes testing-ci-release-v01, testing-ci-release-v06, APPX:testing-ci-release-v04, the msrv half of testing-ci-release-15.

**Files:**
- Create: `.github/actions/rust-pinned/action.yml`
- Create: `tools/ci/check_workflow_policy.py`
- Create: `tools/ci/tests/test_workflow_policy.py`
- Modify: `.github/workflows/ci.yml:16-17,26-27,34-37,63-64,72,83-84,110,119,140` (every `dtolnay/rust-toolchain@stable` step)
- Modify: `.github/workflows/release.yml:26-27`, `.github/workflows/security-nightly.yml:13`, `.github/workflows/fuzz-nightly.yml:17,24`
- Modify: `rust-toolchain.toml:4`, `.cargo/config.toml:26-29`, `clippy.toml:6`, `Cargo.toml:5` (add `rust-version`)
- Modify: `Makefile` (new `HOST_TARGET` after line 13; lines 4403, 4405, 4425, 4429, 4435)
- Modify: `AGENTS.md:131,231-232,282`, `HANDBOOK.md:173,177,1346`
- Modify: `docs/compliance/UCF_CONTROLS.yaml` (SDLC-005 `notes`/`references`) + generated views

**Interfaces:**
- Produces: composite action `./.github/actions/rust-pinned` (input `toolchain-override: str`, output `host-target`, exports env `HOST_TARGET`); `tools/ci/check_workflow_policy.py` with `check_no_floating_toolchain(doc: dict, name: str) -> list[str]`, `check_cargo_jobs_use_pinned(doc, name) -> list[str]`, `main(argv: list[str]) -> int`.
- Consumes: C-UCFCHECK (`tools/compliance/ucf_export.py --emit/--check`).

- [ ] **Step 1: Write the failing policy test**

Create `tools/ci/tests/test_workflow_policy.py`:

```python
"""Unit tests for tools/ci/check_workflow_policy.py (CI gap plan Task 1)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import yaml  # noqa: E402

import check_workflow_policy as policy  # noqa: E402


def _doc(text: str) -> dict:
    return yaml.safe_load(text)


class FloatingToolchainTests(unittest.TestCase):
    def test_flags_dtolnay_stable(self):
        doc = _doc(
            "jobs:\n  b:\n    runs-on: ubuntu-24.04\n    steps:\n"
            "      - uses: dtolnay/rust-toolchain@stable\n      - run: cargo build\n"
        )
        errs = policy.check_no_floating_toolchain(doc, "w.yml")
        self.assertEqual(len(errs), 1)
        self.assertIn("dtolnay/rust-toolchain@stable", errs[0])

    def test_pinned_action_passes(self):
        doc = _doc(
            "jobs:\n  b:\n    runs-on: ubuntu-24.04\n    steps:\n"
            "      - uses: ./.github/actions/rust-pinned\n      - run: cargo build\n"
        )
        self.assertEqual(policy.check_no_floating_toolchain(doc, "w.yml"), [])
        self.assertEqual(policy.check_cargo_jobs_use_pinned(doc, "w.yml"), [])

    def test_cargo_before_pinned_is_flagged(self):
        doc = _doc(
            "jobs:\n  b:\n    runs-on: ubuntu-24.04\n    steps:\n"
            "      - run: cargo fmt --check\n      - uses: ./.github/actions/rust-pinned\n"
        )
        errs = policy.check_cargo_jobs_use_pinned(doc, "w.yml")
        self.assertEqual(len(errs), 1)
        self.assertIn("runs cargo before", errs[0])

    def test_reusable_workflow_job_without_steps_is_ignored(self):
        doc = _doc("jobs:\n  p:\n    uses: org/repo/.github/workflows/x.yml@v1\n")
        self.assertEqual(policy.check_cargo_jobs_use_pinned(doc, "w.yml"), [])


class RepositoryTests(unittest.TestCase):
    def test_repository_workflows_pass(self):
        self.assertEqual(policy.main([]), 0)


if __name__ == "__main__":
    unittest.main()
```

- [ ] **Step 2: Run it and watch it fail**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v`
Expected: `ModuleNotFoundError: No module named 'check_workflow_policy'` (ERROR in every test).

- [ ] **Step 3: Implement the policy checker**

Create `tools/ci/check_workflow_policy.py`:

```python
#!/usr/bin/env python3
"""Workflow policy lint for .github/workflows/*.yml and .github/actions/*/action.yml.

CI gap plan Task 1 (docs/superpowers/plans/2026-09-29-gap-ci-truth.md).
Controls: SOC2 CC8.1 (controlled build toolchain), IEC 62304 §5.1.10 / §8.1.2
(tools used to build the software are identified and under configuration
control), ISO 27001 A.8.25.
Finding testing-ci-release-v01 (2026-09-29): every workflow installed
`dtolnay/rust-toolchain@stable`/`@nightly`, so CI verdicts, coverage and the
signed release binary came from whatever compiler was current that day while
developers used rust-toolchain.toml's 1.95.0.
"""
from __future__ import annotations

import glob
import os
import sys

import yaml

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
FLOATING = "dtolnay/rust-toolchain"
PINNED_ACTION = "./.github/actions/rust-pinned"


def _jobs(doc: dict) -> dict:
    return (doc or {}).get("jobs") or {}


def _steps(job: dict) -> list:
    return (job or {}).get("steps") or []


def check_no_floating_toolchain(doc: dict, name: str) -> list[str]:
    errs = []
    steps_by_owner = [(job_id, _steps(job)) for job_id, job in _jobs(doc).items()]
    runs = (doc or {}).get("runs") or {}
    steps_by_owner.append(("<composite>", runs.get("steps") or []))
    for owner, steps in steps_by_owner:
        for step in steps:
            uses = step.get("uses", "") or ""
            if uses.startswith(FLOATING):
                errs.append(f"{name}:{owner}: floating toolchain action {uses!r}; use {PINNED_ACTION}")
    return errs


def check_cargo_jobs_use_pinned(doc: dict, name: str) -> list[str]:
    errs = []
    for job_id, job in _jobs(doc).items():
        pinned_seen = False
        for step in _steps(job):
            if (step.get("uses", "") or "") == PINNED_ACTION:
                pinned_seen = True
            run = step.get("run", "") or ""
            if ("cargo " in run or "rustup " in run) and not pinned_seen:
                errs.append(f"{name}:{job_id}: step runs cargo before {PINNED_ACTION}")
                break
    return errs


CHECKS = [check_no_floating_toolchain, check_cargo_jobs_use_pinned]


def policy_files(root: str = REPO_ROOT) -> list[str]:
    files = sorted(glob.glob(os.path.join(root, ".github", "workflows", "*.yml")))
    files += sorted(glob.glob(os.path.join(root, ".github", "actions", "*", "action.yml")))
    return files


def check_file(path: str, root: str = REPO_ROOT) -> list[str]:
    with open(path, encoding="utf-8") as fh:
        doc = yaml.safe_load(fh)
    name = os.path.relpath(path, root)
    errs: list[str] = []
    for check in CHECKS:
        errs.extend(check(doc, name))
    return errs


def main(argv: list[str]) -> int:
    files = policy_files()
    errs: list[str] = []
    for path in files:
        errs.extend(check_file(path))
    for err in errs:
        print(f"::error::{err}")
    if not errs:
        print(f"workflow policy: OK ({len(files)} files)")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```

- [ ] **Step 4: Create the pinned-toolchain composite action**

Create `.github/actions/rust-pinned/action.yml`:

```yaml
# Install EXACTLY the toolchain pinned by rust-toolchain.toml (channel,
# components, targets) and fail if rustc disagrees.  Replaces
# dtolnay/rust-toolchain@stable/@nightly (testing-ci-release-v01,
# 2026-09-29, CI gap plan Task 1).
# Controls: SOC2 CC8.1; IEC 62304 §5.1.10, §8.1.2; ISO 27001 A.8.25.
name: rust-pinned
description: Install the rust-toolchain.toml toolchain and export HOST_TARGET.
inputs:
  toolchain-override:
    description: >
      Additional dated toolchain for the cargo-fuzz jobs only (e.g.
      nightly-2026-09-15), used as `cargo +<toolchain>`.  Empty = none.
    required: false
    default: ""
outputs:
  host-target:
    description: rustc host tuple (e.g. aarch64-unknown-linux-gnu)
    value: ${{ steps.pin.outputs.host }}
runs:
  using: composite
  steps:
    - id: pin
      shell: bash
      env:
        OVERRIDE: ${{ inputs.toolchain-override }}
      run: |
        set -euo pipefail
        if ! command -v rustup >/dev/null 2>&1; then
          curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
            | sh -s -- -y --profile minimal --default-toolchain none
          echo "$HOME/.cargo/bin" >> "$GITHUB_PATH"
          export PATH="$HOME/.cargo/bin:$PATH"
        fi
        read -r channel comps targets < <(python3 - <<'PY'
        import tomllib
        t = tomllib.load(open("rust-toolchain.toml", "rb"))["toolchain"]
        print(t["channel"], ",".join(t.get("components", [])), ",".join(t.get("targets", [])))
        PY
        )
        rustup toolchain install "$channel" --profile minimal --component "$comps" --target "$targets"
        if [ -n "$OVERRIDE" ]; then
          rustup toolchain install "$OVERRIDE" --profile minimal
        fi
        got="$(rustc --version | awk '{print $2}')"
        if [ "$got" != "$channel" ]; then
          echo "::error::rustc reports $got but rust-toolchain.toml pins $channel"
          exit 1
        fi
        host="$(rustc -vV | sed -n 's/^host: //p')"
        echo "host=$host" >> "$GITHUB_OUTPUT"
        echo "HOST_TARGET=$host" >> "$GITHUB_ENV"
        echo "rust-pinned: rustc $got host=$host ${OVERRIDE:+extra=$OVERRIDE}"
```

- [ ] **Step 5: Replace every floating toolchain step**

In `.github/workflows/ci.yml` replace each of the nine blocks
```yaml
      - uses: dtolnay/rust-toolchain@stable
        with: { targets: aarch64-unknown-none }
```
(and the variants with `with: { components: rustfmt }`, `with: { components: llvm-tools-preview }`, the multi-line `with:` at lines 35-37, and the bare `- uses: dtolnay/rust-toolchain@stable` at lines 72, 110, 119, 140) by exactly
```yaml
      - uses: ./.github/actions/rust-pinned
```
Components and targets now come from `rust-toolchain.toml`. Do the same in `.github/workflows/release.yml:26-27` and `.github/workflows/security-nightly.yml:13`. In `.github/workflows/fuzz-nightly.yml` replace line 17 by
```yaml
      - uses: ./.github/actions/rust-pinned
        with:
          # Dated nightly (cargo-fuzz needs -Zsanitizer); bump deliberately.
          toolchain-override: nightly-2026-09-15
```
and line 24 by `          cargo +nightly-2026-09-15 fuzz run ${{ matrix.target }} -- -max_total_time=1800 -timeout=10`.

- [ ] **Step 6: Host-agnostic host-test commands**

`rust-toolchain.toml` line 4 →
```toml
# aarch64-apple-darwin dropped 2026-09-29 (CI gap plan Task 1): a toolchain
# always ships its host std, and listing a macOS std made Linux CI and the
# arm64 container download it for nothing.  Host tests use --target host-tuple.
targets = ["aarch64-unknown-none"]
```
`.cargo/config.toml` lines 26-29 (`[alias]` block) →
```toml
[alias]
# Host-target tests on whatever machine runs them (2026-09-29, CI gap plan
# Task 1, testing-ci-release-v06): `host-tuple` (stable since Rust 1.91; the
# toolchain is pinned to 1.95.0) resolves to rustc's host triple, so the same
# command works on macOS and on the arm64 Linux CI runners.
#   cargo test-host
test-host = "test --target host-tuple"
```
`clippy.toml` line 6 → `msrv = "1.95"  # = rust-toolchain.toml channel (host-tuple needs >= 1.91); keep in sync with Cargo.toml rust-version`.
`Cargo.toml` after `edition = "2021"` add `rust-version = "1.95"` (use `git add -p Cargo.toml` — the file has other people's staged changes).
In `Makefile`, after the line `TARGET := aarch64-unknown-none` (line 11) add:
```make
# Host tuple for host-native test runs (2026-09-29, CI gap plan Task 1,
# testing-ci-release-v06): the audit/fuzz recipes hard-coded
# aarch64-apple-darwin and could not run on Linux CI or a Linux reviewer's
# machine.  Resolved from the pinned toolchain.
HOST_TARGET ?= $(shell rustc -vV 2>/dev/null | sed -n 's/^host: //p')
```
Then replace the five recipe occurrences:
```bash
python3 - <<'PY'
from pathlib import Path
p = Path("Makefile"); s = p.read_text()
n = s.count("--target aarch64-apple-darwin")
assert n == 5, n
p.write_text(s.replace("--target aarch64-apple-darwin", "--target $(HOST_TARGET)"))
PY
```
Update docs: `AGENTS.md:131` "targets `aarch64-unknown-none` (kernel) and `aarch64-apple-darwin` (host tests)" → "target `aarch64-unknown-none` (kernel); host tests use `--target host-tuple`"; `AGENTS.md:231-232` → `cargo test-host   # alias: test --target host-tuple` and `cargo test --test kernel_unit_tests --target host-tuple`; `AGENTS.md:282` `--target aarch64-apple-darwin` → `--target host-tuple`; `HANDBOOK.md:173,177` `rustup target add aarch64-unknown-none aarch64-apple-darwin` → `rustup target add aarch64-unknown-none`; `HANDBOOK.md:1346` comment → `# host-target tests (--target host-tuple)`.

- [ ] **Step 7: Correct UCF SDLC-005**

In `docs/compliance/UCF_CONTROLS.yaml` SDLC-005 `current_state` replace `notes:` and `references:` with:
```yaml
    notes: "release.yml cosign-signs and SLSA-attests ONE artifact: the QEMU default-feature ELF (board images are unsigned; testing-ci-release-10, SUPPLY). Toolchain: every workflow installs exactly the rust-toolchain.toml channel via .github/actions/rust-pinned and fails on mismatch (2026-09-29). NOT reproducible: .cargo/config.toml has no determinism flags and there is no --locked/SOURCE_DATE_EPOCH/remap-path-prefix/rebuild-and-compare (testing-ci-release-09, SUPPLY)."
    references: [".github/workflows/release.yml", ".github/actions/rust-pinned/action.yml", "rust-toolchain.toml"]
```
Run: `.venv/bin/python3 tools/compliance/ucf_export.py --emit && .venv/bin/python3 tools/compliance/ucf_export.py --check`
Expected: `--check` exits 0.

- [ ] **Step 8: Run the tests and host commands**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v`
Expected: `Ran 5 tests … OK`.
Run: `.venv/bin/python3 tools/ci/check_workflow_policy.py`
Expected: `workflow policy: OK (7 files)`.
Run: `grep -rn 'dtolnay/rust-toolchain\|aarch64-apple-darwin' .github Makefile .cargo rust-toolchain.toml`
Expected: no output.
Run: `cargo test-host --locked --test tls_client_certverify`
Expected: `test result: ok. 5 passed; 0 failed`.
Run: `make -n audit | grep -c -- '--target aarch64-apple-darwin'`
Expected: `0`.

- [ ] **Step 9: Commit**

```bash
git add .github/actions/rust-pinned/action.yml tools/ci/check_workflow_policy.py tools/ci/tests/test_workflow_policy.py \
  .github/workflows/ci.yml .github/workflows/release.yml .github/workflows/security-nightly.yml .github/workflows/fuzz-nightly.yml \
  rust-toolchain.toml .cargo/config.toml clippy.toml docs/compliance/UCF_CONTROLS.yaml COMPLIANCE_*_CONTROLS.md \
  docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md
git add -p Cargo.toml Makefile AGENTS.md HANDBOOK.md
git commit -m "ci: install the pinned 1.95.0 toolchain everywhere; host tests use host-tuple

Every workflow used dtolnay/rust-toolchain@stable (fuzz: @nightly), so CI
verdicts and the release ELF came from a floating compiler. The new
rust-pinned composite action installs exactly rust-toolchain.toml and fails
on mismatch; a policy lint keeps it that way. cargo test-host and the
audit/fuzz make targets now use host-tuple instead of aarch64-apple-darwin.
UCF SDLC-005 no longer claims determinism flags that do not exist.

Refs: testing-ci-release-v01, testing-ci-release-v06, testing-ci-release-15

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 2: Clean-clone buildability of every feature set; test the build script's security-relevant logic

Closes the `video_raw.bin` half of testing-ci-release-03 and APPX:testing-ci-release-v06 (LBA / OTA-key / build-id / demo-asset logic).

**Files:**
- Create: `build_support/pure.rs`
- Create: `tools/ci/check_include_targets.py`, `tools/ci/tests/test_include_targets.py`
- Modify: `build.rs:1-20` (mount), `:121-146` (`build_commit_string`), `:1241-1262` (inline git identity), `:1270-1302` (LBAs), `:1312-1322` (OTA key), after `generate_branding(&out_dir);` (video)
- Modify: `src/main.rs:161`, `src/kernel/video.rs:80-81`
- Modify: `tests/kernel_unit_tests.rs` (append mount + tests at end of file)

**Interfaces:**
- Produces (`build_support/pure.rs`): `pub const RAW_VIDEO_WIDTH/RAW_VIDEO_HEIGHT/RAW_VIDEO_FRAMES: usize`; `pub fn raw_demo_video() -> Vec<u8>`; `pub fn lba_trimmed_u64_or(raw: Option<&str>, default: &str) -> String`; `pub fn lba_digits_or(raw: Option<&str>, default: &str) -> String`; `pub enum PubkeyHex<'a> { Accepted(&'a str), Rejected { trimmed_len: usize } }`; `pub fn validate_ota_pubkey_hex(raw: &str) -> PubkeyHex<'_>`; `pub fn build_id(short_hash: Option<&str>, dirty: bool) -> String`. `tools/ci/check_include_targets.py`: `find_untracked_includes(root: str, tracked: set[str]) -> list[tuple[str, str]]`, `main(argv) -> int`.

- [ ] **Step 1: Write the failing host tests for the build-script logic**

Append to the end of `tests/kernel_unit_tests.rs`:

```rust
// ── build.rs pure logic (CI gap plan Task 2, APPX:testing-ci-release-v06) ──
// build.rs bakes the OTA trusted-key pass-through, blob LBAs and the build id
// into every image and had no tests; the demo video it now generates replaced
// a gitignored asset that made clean clones unbuildable (2026-09-29).
#[allow(dead_code)]
#[path = "../build_support/pure.rs"]
mod build_support_pure;

mod build_support_tests {
    use super::build_support_pure::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn raw_demo_video_matches_historical_asset() {
        let v = raw_demo_video();
        assert_eq!(v.len(), RAW_VIDEO_WIDTH * RAW_VIDEO_HEIGHT * 3 * RAW_VIDEO_FRAMES);
        assert_eq!(v.len(), 2_304_000);
        let hex: String = Sha256::digest(&v).iter().map(|b| format!("{b:02x}")).collect();
        // sha256 of the assets/video_raw.bin every image shipped until 2026-09-29.
        assert_eq!(hex, "b151a7f0c9cc9c10a108c76c6a4e54016bd2030f632f83c51b448db03d329783");
    }

    #[test]
    fn lba_trimmed_accepts_padded_digits_and_rejects_garbage() {
        assert_eq!(lba_trimmed_u64_or(Some(" 4096 "), "262144"), "4096");
        assert_eq!(lba_trimmed_u64_or(Some("0x10"), "262144"), "262144");
        assert_eq!(lba_trimmed_u64_or(Some(""), "262144"), "262144");
        assert_eq!(lba_trimmed_u64_or(None, "2097152"), "2097152");
        assert_eq!(lba_trimmed_u64_or(Some("18446744073709551616"), "1"), "1"); // u64 overflow
    }

    #[test]
    fn lba_digits_rejects_whitespace_but_accepts_leading_zero() {
        assert_eq!(lba_digits_or(Some("007"), "6291456"), "007");
        assert_eq!(lba_digits_or(Some(" 7"), "6291456"), "6291456");
        assert_eq!(lba_digits_or(Some(""), "6291456"), "6291456");
        assert_eq!(lba_digits_or(None, "6291456"), "6291456");
    }

    #[test]
    fn ota_pubkey_requires_exactly_64_hex() {
        let good = "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";
        assert_eq!(validate_ota_pubkey_hex(good), PubkeyHex::Accepted(good));
        assert_eq!(validate_ota_pubkey_hex(&format!("  {good}\n")), PubkeyHex::Accepted(good));
        assert_eq!(validate_ota_pubkey_hex(&good[..63]), PubkeyHex::Rejected { trimmed_len: 63 });
        let non_hex = format!("{}g", &good[..63]);
        assert_eq!(validate_ota_pubkey_hex(&non_hex), PubkeyHex::Rejected { trimmed_len: 64 });
        assert_eq!(validate_ota_pubkey_hex(""), PubkeyHex::Rejected { trimmed_len: 0 });
    }

    #[test]
    fn build_id_marks_dirty_and_unknown() {
        assert_eq!(build_id(Some("6b12a4f"), false), "6b12a4f");
        assert_eq!(build_id(Some("6b12a4f\n"), true), "6b12a4f-dirty");
        assert_eq!(build_id(None, true), "unknown");
        assert_eq!(build_id(Some("  "), false), "unknown");
    }
}
```

- [ ] **Step 2: Run and watch it fail**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests build_support`
Expected: compile error `couldn't read .../build_support/pure.rs: No such file or directory`.

- [ ] **Step 3: Implement `build_support/pure.rs`**

```rust
//! Pure build-script logic shared by build.rs and tests/kernel_unit_tests.rs.
//!
//! 2026-09-29 (CI gap plan Task 2; APPX:testing-ci-release-v06,
//! testing-ci-release-03): build.rs bakes security/layout-relevant constants
//! into every image (OTA trusted-key pass-through, disk-blob LBAs, build id)
//! and had zero tests; and the raw demo clip the kernel include_bytes!-es
//! (assets/video_raw.bin, gitignored by `*.bin`) existed only on developer
//! machines, so no clean clone could compile ANY feature set (CI run
//! 31730423392).  std-only, side-effect free, #[path]-mounted by the tests.

/// Geometry of the embedded raw demo clip; must match src/kernel/video.rs
/// FRAME_WIDTH / FRAME_HEIGHT / FRAME_COUNT.
pub const RAW_VIDEO_WIDTH: usize = 320;
pub const RAW_VIDEO_HEIGHT: usize = 240;
pub const RAW_VIDEO_FRAMES: usize = 10;

/// Byte-exact port of the historical generate_raw_video.py: red = x
/// gradient, green = y gradient, blue = 100, and a 40-px yellow square that
/// moves 30 px per frame.  `raw_demo_video_matches_historical_asset` pins the
/// sha256 of the asset the shipped images embedded.
pub fn raw_demo_video() -> Vec<u8> {
    let (w, h, sq) = (RAW_VIDEO_WIDTH, RAW_VIDEO_HEIGHT, 40usize);
    let mut out = Vec::with_capacity(w * h * 3 * RAW_VIDEO_FRAMES);
    for i in 0..RAW_VIDEO_FRAMES {
        let sq_x = (i * 30) % (w - sq);
        let sq_y = (h - sq) / 2;
        for y in 0..h {
            for x in 0..w {
                // Python int() truncation == Rust `as u8` for these ranges.
                let mut px = [
                    ((x as f64 / w as f64) * 255.0) as u8,
                    ((y as f64 / h as f64) * 255.0) as u8,
                    100u8,
                ];
                if x >= sq_x && x < sq_x + sq && y >= sq_y && y < sq_y + sq {
                    px = [255, 255, 0];
                }
                out.extend_from_slice(&px);
            }
        }
    }
    out
}

/// NEXUSAI_LLM_DISK_BLOB_LBA / NEXUSAI_TTS_DISK_BLOB_LBA rule: trim, accept
/// iff it parses as u64, otherwise the default (unchanged semantics).
pub fn lba_trimmed_u64_or(raw: Option<&str>, default: &str) -> String {
    raw.map(|s| s.trim().to_string())
        .filter(|s| s.parse::<u64>().is_ok())
        .unwrap_or_else(|| default.to_string())
}

/// NEXUSAI_LLM_PLANNER_BLOB_LBA rule: no trim; accept iff non-empty and all
/// ASCII digits (unchanged semantics — "007" passes, " 7" does not).
pub fn lba_digits_or(raw: Option<&str>, default: &str) -> String {
    raw.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
        .map(|v| v.to_string())
        .unwrap_or_else(|| default.to_string())
}

/// Outcome of the NEXUSAI_OTA_TRUSTED_PUBKEY pass-through check.
#[derive(Debug, PartialEq, Eq)]
pub enum PubkeyHex<'a> {
    Accepted(&'a str),
    Rejected { trimmed_len: usize },
}

/// Trim; exactly 64 ASCII hex digits is emitted as rustc-env, anything else
/// is dropped with a cargo warning so `option_env!` stays None and the
/// fail-closed all-zero key holds (dev/test key path only — production keys
/// come from the eFuse/OTP ceremony, ROT workstream).
pub fn validate_ota_pubkey_hex(raw: &str) -> PubkeyHex<'_> {
    let t = raw.trim();
    if t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit()) {
        PubkeyHex::Accepted(t)
    } else {
        PubkeyHex::Rejected { trimmed_len: t.len() }
    }
}

/// Image build id: `<short>` / `<short>-dirty`; "unknown" outside a checkout.
pub fn build_id(short_hash: Option<&str>, dirty: bool) -> String {
    match short_hash.map(str::trim).filter(|s| !s.is_empty()) {
        None => "unknown".to_string(),
        Some(h) if dirty => format!("{h}-dirty"),
        Some(h) => h.to_string(),
    }
}
```

- [ ] **Step 4: Use it from build.rs and include the generated clip**

At the top of `build.rs` (after the existing `use` lines) add:
```rust
// Pure, host-tested build logic (CI gap plan Task 2, 2026-09-29).
#[path = "build_support/pure.rs"]
mod build_support;
```
Replace the body of `fn build_commit_string()` (build.rs:121-146) with:
```rust
fn build_commit_string() -> String {
    use std::process::Command;
    let short = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string());
    let dirty = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| !o.stdout.is_empty())
        .unwrap_or(false);
    build_support::build_id(short.as_deref(), dirty)
}
```
In `fn main()` replace the inline `let git_out = …` … `let build_id = if dirty { … };` block (build.rs:1241-1262) with `let build_id = build_commit_string();` (keep the two `rerun-if-changed=.git/…` lines and the `cargo:rustc-env=NEXUSAI_BUILD_GIT={build_id}` line). Replace the three LBA computations with:
```rust
    let llm_disk_blob_lba = build_support::lba_trimmed_u64_or(
        std::env::var("NEXUSAI_LLM_DISK_BLOB_LBA").ok().as_deref(),
        "262144",
    );
```
```rust
    let llm_planner_blob_lba = build_support::lba_digits_or(
        std::env::var("NEXUSAI_LLM_PLANNER_BLOB_LBA").ok().as_deref(),
        "6291456",
    );
```
```rust
    let tts_disk_blob_lba = build_support::lba_trimmed_u64_or(
        std::env::var("NEXUSAI_TTS_DISK_BLOB_LBA").ok().as_deref(),
        "2097152",
    );
```
(keep each block's comment, `rerun-if-env-changed` and `rustc-env` lines). Replace the OTA key `if let Ok(key) = …` block body with:
```rust
    if let Ok(key) = std::env::var("NEXUSAI_OTA_TRUSTED_PUBKEY") {
        match build_support::validate_ota_pubkey_hex(&key) {
            build_support::PubkeyHex::Accepted(hex) => {
                println!("cargo:rustc-env=NEXUSAI_OTA_TRUSTED_PUBKEY={hex}");
            }
            build_support::PubkeyHex::Rejected { trimmed_len } => {
                println!(
                    "cargo:warning=NEXUSAI_OTA_TRUSTED_PUBKEY ignored: expected 64 hex chars, got {trimmed_len}"
                );
            }
        }
    }
```
Directly after `generate_branding(&out_dir);` add:
```rust
    // ── Embedded raw demo clip (2026-09-29, CI gap plan Task 2) ──────────────
    // Generated instead of read from assets/: assets/video_raw.bin was
    // gitignored (`*.bin`), so src/main.rs and src/kernel/video.rs could not
    // compile on any clean clone.  Bytes are identical (sha256 pinned by
    // kernel_unit_tests::build_support_tests).
    println!("cargo:rerun-if-changed=build_support/pure.rs");
    std::fs::write(out_dir.join("video_raw.bin"), build_support::raw_demo_video())
        .unwrap_or_else(|e| panic!("cannot write $OUT_DIR/video_raw.bin: {e}"));
```
`src/main.rs:161` →
```rust
// Generated by build.rs (build_support::raw_demo_video) — see build.rs note 2026-09-29.
const RAW_VIDEO_DEMO_BYTES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/video_raw.bin"));
```
`src/kernel/video.rs:80-81` →
```rust
// 320×240 RGB888, 10 frames ≈ 2.3 MB — generated by build.rs
// (build_support::raw_demo_video; byte-identical to the old generate_raw_video.py asset).
static VIDEO_DATA: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/video_raw.bin"));
```

- [ ] **Step 5: Write the failing include-target check test**

Create `tools/ci/tests/test_include_targets.py`:

```python
"""Tests for tools/ci/check_include_targets.py (CI gap plan Task 2)."""
import os
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import check_include_targets as cit  # noqa: E402


def _write(root, rel, text):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(text)


class IncludeTargetTests(unittest.TestCase):
    def test_flags_untracked_include(self):
        with tempfile.TemporaryDirectory() as root:
            _write(root, "src/kernel/v.rs", 'static D: &[u8] = include_bytes!("../../assets/x.bin");\n')
            found = cit.find_untracked_includes(root, {"src/kernel/v.rs"})
            self.assertEqual(found, [("src/kernel/v.rs", "assets/x.bin")])

    def test_tracked_include_and_comment_lines_pass(self):
        with tempfile.TemporaryDirectory() as root:
            _write(
                root,
                "src/a.rs",
                '// include_bytes!("../gone.bin") in a comment\nconst X: &str = include_str!("b.txt");\n',
            )
            self.assertEqual(cit.find_untracked_includes(root, {"src/a.rs", "src/b.txt"}), [])

    def test_out_dir_concat_is_not_a_literal_path(self):
        with tempfile.TemporaryDirectory() as root:
            _write(root, "src/m.rs", 'const V: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/v.bin"));\n')
            self.assertEqual(cit.find_untracked_includes(root, {"src/m.rs"}), [])

    def test_repository_has_no_untracked_includes(self):
        self.assertEqual(cit.main([]), 0)


if __name__ == "__main__":
    unittest.main()
```

Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_include_targets.py -v` → Expected: `ModuleNotFoundError: No module named 'check_include_targets'`.

- [ ] **Step 6: Implement `tools/ci/check_include_targets.py`**

```python
#!/usr/bin/env python3
"""Fail when kernel source include_bytes!/include_str!s a file git does not track.

CI gap plan Task 2 (2026-09-29).  assets/video_raw.bin was gitignored but
embedded by src/main.rs and src/kernel/video.rs, so the kernel built on the
developer Mac and nowhere else (testing-ci-release-03).  IEC 62304 §8.1.2:
every build input must be under configuration control.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
LITERAL = re.compile(r'include_(?:bytes|str)!\(\s*"([^"]+)"\s*\)')


def tracked_files(root: str) -> set[str]:
    out = subprocess.run(["git", "-C", root, "ls-files", "-z"], check=True, capture_output=True).stdout
    return {p for p in out.decode("utf-8", "replace").split("\0") if p}


def find_untracked_includes(root: str, tracked: set[str]) -> list[tuple[str, str]]:
    bad = []
    src_root = os.path.join(root, "src")
    for dirpath, _dirs, files in os.walk(src_root):
        for name in sorted(files):
            if not name.endswith(".rs"):
                continue
            path = os.path.join(dirpath, name)
            rel = os.path.relpath(path, root)
            with open(path, encoding="utf-8", errors="replace") as fh:
                for line in fh:
                    if line.lstrip().startswith("//"):
                        continue
                    for m in LITERAL.finditer(line):
                        target = os.path.normpath(os.path.join(os.path.dirname(rel), m.group(1)))
                        if target not in tracked:
                            bad.append((rel, target))
    return bad


def main(argv: list[str]) -> int:
    bad = find_untracked_includes(REPO_ROOT, tracked_files(REPO_ROOT))
    for src, target in bad:
        print(f"::error file={src}::embeds untracked file {target} (clean clones cannot build)")
    if not bad:
        print("include targets: OK (every include_bytes!/include_str! literal is tracked)")
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```

- [ ] **Step 7: Run everything**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests build_support`
Expected: `test result: ok. 5 passed; 0 failed`.
Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v`
Expected: all OK (9 tests).
Run: `cargo check --locked --target aarch64-unknown-none --no-default-features`
Expected: `Finished` with no error (and no reference to `assets/video_raw.bin`).
Run (proves the OUT_DIR clip is used, not the local file): `mv assets/video_raw.bin /tmp/video_raw.bin.bak && cargo check --locked --target aarch64-unknown-none --no-default-features; mv /tmp/video_raw.bin.bak assets/video_raw.bin`
Expected: `Finished`.

- [ ] **Step 8: QEMU smoke (unchanged boot)**

Run: `make test-cli`
Expected: `test-cli: PASS` (the kernel still writes `/assets/video_raw.bin` at boot from the generated bytes).

- [ ] **Step 9: Commit**

```bash
git add build_support/pure.rs tools/ci/check_include_targets.py tools/ci/tests/test_include_targets.py src/kernel/video.rs
git add -p build.rs src/main.rs tests/kernel_unit_tests.rs
git commit -m "build: generate the demo clip in build.rs; test build-script logic

assets/video_raw.bin was gitignored yet include_bytes!-ed, so no clean clone
could compile any feature set. build.rs now emits the byte-identical clip
into OUT_DIR (sha256 pinned by a host test). LBA parsing, the OTA trusted-key
pass-through check and the build id move into build_support/pure.rs with host
tests, and check_include_targets.py rejects untracked embedded files.

Refs: testing-ci-release-03, APPX:testing-ci-release-v06

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 3: Pin MicroPython (upstream v1.22.2 + versioned port patch) and make the port cross-compiler overridable

Closes testing-ci-release-03 (MicroPython half), documentation-dx-19, and the source half of documentation-dx-v04.

**Files:**
- Create: `tools/third_party/micropython.pin`
- Create: `tools/third_party/patches/micropython/0001-nexusai-port-nlr-vm-pystack-hardening.patch`
- Create: `scripts/fetch_micropython.sh`
- Create: `.github/actions/setup-micropython/action.yml`
- Create: `tools/ci/tests/test_micropython_pin.py`
- Modify: `micropython_port/Makefile:29-35,69`
- Modify: `build.rs:1403-1414` (missing-source message)
- Modify: `Makefile:409-428` (`build-micropython`), add `fetch-micropython`
- Modify: `docs/development/submodule-migration.md:3`, `AGENTS.md:82,141`

**Interfaces:**
- Produces: `scripts/fetch_micropython.sh [--dest DIR] [--with-unix]` (exit 0 only if `HEAD^{tree} == MP_EXPECTED_TREE`); composite action `./.github/actions/setup-micropython` (input `with-unix: "true"|"false"`, exports `CROSS_COMPILE=aarch64-linux-gnu-`); Make variable `CROSS_COMPILE ?= aarch64-elf-` in `micropython_port/Makefile`.

- [ ] **Step 1: Write the failing pin test**

Create `tools/ci/tests/test_micropython_pin.py`:

```python
"""Tests for the MicroPython source pin (CI gap plan Task 3)."""
import hashlib
import os
import re
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
PIN = os.path.join(ROOT, "tools", "third_party", "micropython.pin")


def load_pin():
    values = {}
    with open(PIN, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line and not line.startswith("#"):
                key, _, value = line.partition("=")
                values[key] = value
    return values


class MicroPythonPinTests(unittest.TestCase):
    def test_pin_fields_are_well_formed(self):
        pin = load_pin()
        for key in ("MP_BASE_COMMIT", "MP_EXPECTED_TREE"):
            self.assertRegex(pin[key], r"^[0-9a-f]{40}$", key)
        self.assertRegex(pin["MP_PATCH_SHA256"], r"^[0-9a-f]{64}$")
        self.assertEqual(pin["MP_URL"], "https://github.com/micropython/micropython.git")

    def test_patch_matches_pinned_digest(self):
        pin = load_pin()
        with open(os.path.join(ROOT, pin["MP_PATCH"]), "rb") as fh:
            self.assertEqual(hashlib.sha256(fh.read()).hexdigest(), pin["MP_PATCH_SHA256"])

    def test_port_makefile_cross_compiler_is_overridable(self):
        with open(os.path.join(ROOT, "micropython_port", "Makefile"), encoding="utf-8") as fh:
            text = fh.read()
        self.assertIn("CROSS_COMPILE ?= aarch64-elf-", text)
        self.assertRegex(text, r"(?m)^CC = \$\(CROSS_COMPILE\)gcc$")
        self.assertNotRegex(text, r"(?m)^CC = aarch64-elf-gcc$")

    def test_no_unpinned_clone_or_submodule_advice_remains(self):
        with open(os.path.join(ROOT, "Makefile"), encoding="utf-8") as fh:
            make = fh.read()
        self.assertNotIn("git clone --depth 1 https://github.com/micropython/micropython.git", make)
        with open(os.path.join(ROOT, "build.rs"), encoding="utf-8") as fh:
            build = fh.read()
        self.assertIn("scripts/fetch_micropython.sh", build)
        self.assertNotIn("git submodule update --init third_party/micropython", build)


if __name__ == "__main__":
    unittest.main()
```

Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_micropython_pin.py -v`
Expected: `FileNotFoundError` for `tools/third_party/micropython.pin` (ERROR ×4 or FAIL).

- [ ] **Step 2: Version the local port patch**

```bash
mkdir -p tools/third_party/patches/micropython
git -C third_party/micropython format-patch -1 5a737a08454f0eb46970742d7bf9edaacf8c0034 --stdout --no-signature \
  > tools/third_party/patches/micropython/0001-nexusai-port-nlr-vm-pystack-hardening.patch
shasum -a 256 tools/third_party/patches/micropython/0001-nexusai-port-nlr-vm-pystack-hardening.patch
git -C third_party/micropython rev-parse 'HEAD^{tree}' 'HEAD^'
```
Expected: sha256 `4442d57d83f14bd01c817af7a1c2ef88bbd386a8ff4538cd2f880e38f0bc78f0`; tree `bb3577ea079e0f2770364922bdafd4ec82c42fd2`; parent `8cd15829e293f01dae91b6a2d4a995bfaeca887b` (upstream "all: Bump version to 1.22.2"). If any value differs, stop: the on-disk tree is not the one analysed on 2026-09-29 — ask the owner which tree the shipped images use before continuing.

- [ ] **Step 3: Write the pin file**

Create `tools/third_party/micropython.pin`:
```bash
# MicroPython source pin for the kernel's `micropython` feature.
# Sourced by scripts/fetch_micropython.sh; parsed by tools/ci/tests.
# 2026-09-29, CI gap plan Task 3 (testing-ci-release-03, documentation-dx-19):
# third_party/micropython was an untracked local clone whose HEAD (5a737a08,
# "nexusai port: nlr/vm/pystack hardening + fix nlr_jump chain-pop
# elimination") exists on no remote, so no clean clone or CI runner could
# build the default image.  The port patch is versioned in-repo and applied
# onto the exact upstream commit; the resulting git TREE hash must equal the
# tree the shipped images were built from.  IEC 62304 §8.1.2 / SOUP §7.1.2.
MP_URL=https://github.com/micropython/micropython.git
MP_BASE_TAG=v1.22.2
MP_BASE_COMMIT=8cd15829e293f01dae91b6a2d4a995bfaeca887b
MP_PATCH=tools/third_party/patches/micropython/0001-nexusai-port-nlr-vm-pystack-hardening.patch
MP_PATCH_SHA256=4442d57d83f14bd01c817af7a1c2ef88bbd386a8ff4538cd2f880e38f0bc78f0
MP_EXPECTED_TREE=bb3577ea079e0f2770364922bdafd4ec82c42fd2
```

- [ ] **Step 4: Write the fetch script**

Create `scripts/fetch_micropython.sh` (then `chmod +x`):
```bash
#!/usr/bin/env bash
# Fetch the pinned MicroPython tree (upstream v1.22.2 + the NexusAI port
# patch) and prove it is the exact tree the shipped images were built from
# (git tree hash).  CI gap plan Task 3, 2026-09-29.
# Usage: scripts/fetch_micropython.sh [--dest DIR] [--with-unix]
#   --with-unix  also build ports/unix (tests/python/run_python_tests.sh)
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../tools/third_party/micropython.pin
source "$REPO_ROOT/tools/third_party/micropython.pin"
DEST="$REPO_ROOT/third_party/micropython"
WITH_UNIX=0
while [ $# -gt 0 ]; do
    case "$1" in
        --dest) DEST="$2"; shift 2 ;;
        --with-unix) WITH_UNIX=1; shift ;;
        *) echo "fetch_micropython: unknown argument: $1" >&2; exit 2 ;;
    esac
done

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'
    else shasum -a 256 "$1" | awk '{print $1}'; fi
}

patch_path="$REPO_ROOT/$MP_PATCH"
got_sha="$(sha256_of "$patch_path")"
if [ "$got_sha" != "$MP_PATCH_SHA256" ]; then
    echo "fetch_micropython: patch sha256 $got_sha != pinned $MP_PATCH_SHA256" >&2
    exit 1
fi

if [ -d "$DEST/.git" ]; then
    have="$(git -C "$DEST" rev-parse 'HEAD^{tree}')"
    if [ "$have" != "$MP_EXPECTED_TREE" ]; then
        echo "fetch_micropython: $DEST is at tree $have; the pin is $MP_EXPECTED_TREE." >&2
        echo "  It may hold local work: move it aside and re-run to fetch the pin." >&2
        exit 1
    fi
    echo "fetch_micropython: $DEST already at pinned tree $MP_EXPECTED_TREE"
else
    mkdir -p "$DEST"
    git -C "$DEST" init -q
    git -C "$DEST" remote add origin "$MP_URL"
    git -C "$DEST" fetch -q --depth 1 origin "$MP_BASE_COMMIT"
    git -C "$DEST" checkout -q --detach FETCH_HEAD
    if [ "$(git -C "$DEST" rev-parse HEAD)" != "$MP_BASE_COMMIT" ]; then
        echo "fetch_micropython: fetched HEAD is not $MP_BASE_COMMIT" >&2
        exit 1
    fi
    git -C "$DEST" -c user.name="nexusai-fetch" -c user.email="fetch@invalid" am -q "$patch_path"
    have="$(git -C "$DEST" rev-parse 'HEAD^{tree}')"
    if [ "$have" != "$MP_EXPECTED_TREE" ]; then
        echo "fetch_micropython: patched tree $have != pinned $MP_EXPECTED_TREE" >&2
        exit 1
    fi
    echo "fetch_micropython: $MP_BASE_TAG + port patch -> tree $have"
fi

if [ "$WITH_UNIX" = 1 ]; then
    jobs="$(getconf _NPROCESSORS_ONLN)"
    make -C "$DEST/mpy-cross" -j"$jobs"
    make -C "$DEST/ports/unix" submodules
    make -C "$DEST/ports/unix" -j"$jobs" MICROPY_PY_FFI=0 MICROPY_PY_BTREE=0
    echo "fetch_micropython: unix port at $DEST/ports/unix/build-standard/micropython"
fi
```

- [ ] **Step 5: Overridable cross prefix in the port Makefile**

Replace `micropython_port/Makefile` lines 29-34 (the "Step 4" comment block through `AR = aarch64-elf-ar`) with:
```make
# Step 4: Cross-compiler for AArch64 bare-metal
# aarch64-elf-gcc (Homebrew) is a bare-metal GCC that targets AArch64 natively.
# It does NOT ship libc headers, so we supply libc_include/ stubs.
# 2026-09-29 (CI gap plan Task 3): prefix is overridable so Linux CI can use
# the distro's aarch64-linux-gnu- GCC (set by .github/actions/setup-micropython).
# The default is unchanged, so the Mac build of the shipped images is identical.
CROSS_COMPILE ?= aarch64-elf-
CC = $(CROSS_COMPILE)gcc
AR = $(CROSS_COMPILE)ar
# A *-linux-gnu GCC defaults to PIE and to out-of-line LSE atomics
# (__aarch64_ldadd4_acq_rel … from libgcc, which the kernel never links);
# force the bare-metal defaults.  Empty (no-op) for aarch64-elf-gcc.
ifneq ($(findstring linux,$(CROSS_COMPILE)),)
CFLAGS_LINUX_GCC_BAREMETAL = -fno-pie -mno-outline-atomics
endif
```
After the line `CFLAGS += -Wno-builtin-declaration-mismatch` (line 69) add `CFLAGS += $(CFLAGS_LINUX_GCC_BAREMETAL)`.

- [ ] **Step 6: Point build.rs and the Makefile at the fetch script**

In `build.rs` replace the `eprintln!` text inside `if !mp_root.join("py/obj.h").exists()` with:
```rust
        eprintln!(
            "\n\nMicroPython source not found at third_party/micropython.\n\
             Fetch the pinned tree (upstream v1.22.2 + NexusAI port patch):\n\n\
             \tbash scripts/fetch_micropython.sh\n\n\
             The pin lives in tools/third_party/micropython.pin.\n\n"
        );
```
In `Makefile`, replace the `@if [ ! -f "$(MP_SUBMODULE)/py/obj.h" ]; then … fi` block of `build-micropython` (the `git submodule update`/`git clone --depth 1` lines) with `@bash scripts/fetch_micropython.sh`, and add after `build-with-micropython`:
```make
.PHONY: fetch-micropython
fetch-micropython: ## Fetch the pinned MicroPython tree (v1.22.2 + port patch) into third_party/micropython
	@bash scripts/fetch_micropython.sh
```

- [ ] **Step 7: Composite action**

Create `.github/actions/setup-micropython/action.yml`:
```yaml
# Pinned + patched MicroPython tree and a GNU AArch64 cross compiler so the
# default (`micropython`) feature set builds from a clean clone
# (testing-ci-release-03, documentation-dx-19; CI gap plan Task 3).
# Controls: IEC 62304 §8.1.2, SOUP §7.1.2; SOC2 CC8.1.
name: setup-micropython
description: Fetch the pinned MicroPython tree and a cross GCC; export CROSS_COMPILE.
inputs:
  with-unix:
    description: Also build ports/unix (for tests/python)
    required: false
    default: "false"
runs:
  using: composite
  steps:
    - uses: actions/cache@0057852bfaa89a56745cba8c7296529d2fc39830 # v4
      with:
        path: third_party/micropython
        key: micropython-${{ runner.arch }}-unix-${{ inputs.with-unix }}-${{ hashFiles('tools/third_party/micropython.pin', 'tools/third_party/patches/micropython/*.patch') }}
    - shell: bash
      env:
        WITH_UNIX: ${{ inputs.with-unix }}
      run: |
        set -euo pipefail
        if ! command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
          sudo apt-get update -q
          sudo apt-get install -y -q gcc-aarch64-linux-gnu binutils-aarch64-linux-gnu
        fi
        echo "CROSS_COMPILE=aarch64-linux-gnu-" >> "$GITHUB_ENV"
        args=()
        if [ "$WITH_UNIX" = "true" ]; then args+=(--with-unix); fi
        bash scripts/fetch_micropython.sh "${args[@]}"
```

- [ ] **Step 8: Documentation truth**

`docs/development/submodule-migration.md:3` → `**Status:** MicroPython done 2026-09-29 as a pinned upstream commit + versioned patch (tools/third_party/micropython.pin, scripts/fetch_micropython.sh) instead of a fork submodule; qemu/ remains a local tool checkout (the system qemu-system-aarch64 is used).` `AGENTS.md:82` "builds `libmicropython.a` from the `third_party/micropython` submodule" → "builds `libmicropython.a` from the pinned `third_party/micropython` tree (`make fetch-micropython`: upstream v1.22.2 + `tools/third_party/patches/micropython/`)"; `AGENTS.md:141` → "The MicroPython build requires the pinned tree (`bash scripts/fetch_micropython.sh`)."

- [ ] **Step 9: Verify**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `bash scripts/fetch_micropython.sh` → Expected: `fetch_micropython: …/third_party/micropython already at pinned tree bb3577ea079e0f2770364922bdafd4ec82c42fd2`.
Run: `rm -rf /tmp/mp-pin-verify && bash scripts/fetch_micropython.sh --dest /tmp/mp-pin-verify && rm -rf /tmp/mp-pin-verify` → Expected: `fetch_micropython: v1.22.2 + port patch -> tree bb3577ea079e0f2770364922bdafd4ec82c42fd2`.
Run: `make -C micropython_port -n MP_ROOT=$PWD/third_party/micropython BUILD=/tmp/mp-n lib 2>/dev/null | grep -m1 -o 'aarch64-elf-gcc'` → Expected: `aarch64-elf-gcc`.
Run: `make -C micropython_port -n CROSS_COMPILE=aarch64-linux-gnu- MP_ROOT=$PWD/third_party/micropython BUILD=/tmp/mp-n lib 2>/dev/null | grep -m1 -o 'mno-outline-atomics'` → Expected: `mno-outline-atomics`.
Run: `cargo build --locked --target aarch64-unknown-none` → Expected: `Finished` (unchanged Mac path).

- [ ] **Step 10: Commit**

```bash
git add tools/third_party scripts/fetch_micropython.sh .github/actions/setup-micropython/action.yml tools/ci/tests/test_micropython_pin.py docs/development/submodule-migration.md
git add -p micropython_port/Makefile build.rs Makefile AGENTS.md
git commit -m "build(micropython): pin upstream v1.22.2 + versioned port patch

third_party/micropython was an untracked clone whose HEAD exists on no
remote, so neither CI nor a clean clone could build the default image and
make build-micropython fetched an unpinned upstream HEAD without the port
patch. fetch_micropython.sh now applies the in-repo patch to the pinned
commit and verifies the tree hash the images were built from; the port
Makefile takes CROSS_COMPILE so Linux CI can use aarch64-linux-gnu-gcc.

Refs: testing-ci-release-03, documentation-dx-19, documentation-dx-v04

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 4: CI evidence recorder (C-EVIDENCE)

Enabler for testing-ci-release-14 and APPX:testing-ci-release-v01: jobs must emit machine-readable results the readiness gate can consume.

**Files:**
- Create: `tools/ci/record_results.py`, `tools/ci/tests/test_record_results.py`, `docs/evidence/board/manifest.json`

**Interfaces:**
- Produces: C-EVIDENCE (schema in Contracts). Functions: `parse_libtest(text: str) -> list[dict]`, `make_part(suite: str, status: str, tests: list[dict], log: str) -> dict`, `merge(parts: list[dict], commit: str) -> dict`, `query_suite(evidence: dict, name: str) -> bool`, `query_test(evidence: dict, substr: str) -> bool`, `main(argv) -> int`.

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_record_results.py`:

```python
"""Tests for tools/ci/record_results.py (C-EVIDENCE, CI gap plan Task 4)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import record_results as rr  # noqa: E402

LOG = """\
     Running tests/real_modules.rs (target/aarch64-unknown-linux-gnu/debug/deps/real_modules-1a2b3c4d5e6f7a8b)
running 3 tests
test crypto_real_tests::sha256_abc_known_answer ... ok
test tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited ... FAILED
test slow::thing ... ignored
     Running tests/kernel_unit_tests.rs (target/aarch64-unknown-linux-gnu/debug/deps/kernel_unit_tests-0f0f0f0f0f0f0f0f)
test build_support_tests::build_id_marks_dirty_and_unknown ... ok
"""


class RecordResultsTests(unittest.TestCase):
    def test_parse_libtest_prefixes_crate(self):
        tests = rr.parse_libtest(LOG)
        self.assertEqual(
            [(t["name"], t["status"]) for t in tests],
            [
                ("real_modules::crypto_real_tests::sha256_abc_known_answer", "ok"),
                ("real_modules::tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited", "failed"),
                ("real_modules::slow::thing", "ignored"),
                ("kernel_unit_tests::build_support_tests::build_id_marks_dirty_and_unknown", "ok"),
            ],
        )

    def test_libtest_part_fails_on_any_failed_test_even_with_exit_zero(self):
        part = rr.libtest_part("host:cargo-test", LOG, 0, "host-tests.log")
        self.assertEqual(part["suites"][0]["status"], "fail")
        self.assertEqual(part["suites"][0]["counts"], {"passed": 2, "failed": 1, "ignored": 1})

    def test_libtest_part_with_no_tests_is_a_failure(self):
        part = rr.libtest_part("host:cargo-test", "no output\n", 0, "x.log")
        self.assertEqual(part["suites"][0]["status"], "fail")

    def test_merge_rejects_duplicate_suites_and_queries(self):
        a = rr.make_part("qemu:test-cli", "pass", [], "serial.log")
        b = rr.libtest_part("host:cargo-test", LOG.replace("FAILED", "ok"), 0, "h.log")
        ev = rr.merge([a, b], "abc123")
        self.assertEqual(ev["schema"], rr.SCHEMA)
        self.assertEqual(ev["commit"], "abc123")
        self.assertTrue(rr.query_suite(ev, "qemu:test-cli"))
        self.assertTrue(rr.query_suite(ev, "host:cargo-test"))
        self.assertFalse(rr.query_suite(ev, "qemu:test-sshd"))
        self.assertTrue(rr.query_test(ev, "tls_pin_real_tests::client_pin_manifest"))
        with self.assertRaises(ValueError):
            rr.merge([a, a], "abc123")

    def test_query_test_is_false_if_any_same_named_test_failed(self):
        ev = rr.merge([rr.libtest_part("host:cargo-test", LOG, 1, "h.log")], "c")
        self.assertFalse(rr.query_test(ev, "client_pin_manifest_paths_are_fail_closed_and_audited"))

    def test_cli_round_trip(self):
        with tempfile.TemporaryDirectory() as d:
            log = os.path.join(d, "h.log")
            with open(log, "w") as fh:
                fh.write(LOG.replace("FAILED", "ok"))
            part = os.path.join(d, "p.json")
            self.assertEqual(rr.main(["libtest", "--suite", "host:cargo-test", "--log", log, "--exit-code", "0", "--out", part]), 0)
            out = os.path.join(d, "ci-results.json")
            self.assertEqual(rr.main(["merge", part, "--commit", "deadbeef", "--out", out]), 0)
            self.assertEqual(rr.main(["query", "--evidence", out, "--suite", "host:cargo-test"]), 0)
            self.assertEqual(rr.main(["query", "--evidence", out, "--suite", "qemu:test-cli"]), 1)
            self.assertEqual(rr.main(["query", "--evidence", os.path.join(d, "missing.json"), "--suite", "x"]), 2)
            with open(out) as fh:
                self.assertEqual(json.load(fh)["commit"], "deadbeef")


if __name__ == "__main__":
    unittest.main()
```

Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_record_results.py -v` → Expected: `ModuleNotFoundError: No module named 'record_results'`.

- [ ] **Step 2: Implement `tools/ci/record_results.py`**

```python
#!/usr/bin/env python3
"""CI evidence recorder / merger / query (C-EVIDENCE).

CI gap plan Task 4 (2026-09-29).  The production-readiness gate passed on
string markers and on the SBOM generator's own filename (testing-ci-release-14,
APPX:testing-ci-release-v01).  Every CI job now writes a part describing what
it EXECUTED; parts merge into dist/evidence/ci-results.json, which the gate
queries.  Controls: IEC 62304 §5.6.7/§5.7.5 (test records), SOC2 CC7.1.
"""
from __future__ import annotations

import argparse
import datetime
import json
import os
import re
import sys

SCHEMA = "nexusai-ci-evidence/1"
TEST_LINE = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)\b")
RUNNING = re.compile(r"^\s*Running .*?\(.*?([A-Za-z0-9_]+)-[0-9a-f]{8,}\)\s*$")


def parse_libtest(text: str) -> list[dict]:
    crate = "unknown"
    tests = []
    for line in text.splitlines():
        m = RUNNING.match(line)
        if m:
            crate = m.group(1)
            continue
        m = TEST_LINE.match(line)
        if m:
            tests.append({"name": f"{crate}::{m.group(1)}", "status": m.group(2).lower()})
    return tests


def _counts(tests: list[dict]) -> dict:
    return {
        "passed": sum(t["status"] == "ok" for t in tests),
        "failed": sum(t["status"] == "failed" for t in tests),
        "ignored": sum(t["status"] == "ignored" for t in tests),
    }


def make_part(suite: str, status: str, tests: list[dict], log: str) -> dict:
    if status not in ("pass", "fail"):
        raise ValueError(f"bad status {status!r}")
    return {
        "schema": SCHEMA,
        "suites": [{"name": suite, "status": status, "counts": _counts(tests), "log": log}],
        "tests": tests,
    }


def libtest_part(suite: str, text: str, exit_code: int, log: str) -> dict:
    tests = parse_libtest(text)
    counts = _counts(tests)
    ok = exit_code == 0 and counts["failed"] == 0 and counts["passed"] > 0
    return make_part(suite, "pass" if ok else "fail", tests, log)


def merge(parts: list[dict], commit: str) -> dict:
    suites, tests, seen = [], [], set()
    for part in parts:
        if part.get("schema") != SCHEMA:
            raise ValueError(f"unexpected schema {part.get('schema')!r}")
        for suite in part["suites"]:
            if suite["name"] in seen:
                raise ValueError(f"duplicate suite {suite['name']}")
            seen.add(suite["name"])
            suites.append(suite)
        tests.extend(part["tests"])
    return {
        "schema": SCHEMA,
        "commit": commit,
        "generated_utc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "suites": suites,
        "tests": tests,
    }


def query_suite(evidence: dict, name: str) -> bool:
    return any(s["name"] == name and s["status"] == "pass" for s in evidence.get("suites", []))


def query_test(evidence: dict, substr: str) -> bool:
    matches = [t for t in evidence.get("tests", []) if substr in t["name"]]
    return bool(matches) and any(t["status"] == "ok" for t in matches) and not any(
        t["status"] == "failed" for t in matches
    )


def _write(path: str, doc: dict) -> None:
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        json.dump(doc, fh, indent=2, sort_keys=True)
        fh.write("\n")


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    sub = ap.add_subparsers(dest="cmd", required=True)
    lt = sub.add_parser("libtest")
    mk = sub.add_parser("make")
    for p in (lt, mk):
        p.add_argument("--suite", required=True)
        p.add_argument("--log", required=True)
        p.add_argument("--exit-code", type=int, required=True)
        p.add_argument("--out", required=True)
    mg = sub.add_parser("merge")
    mg.add_argument("parts", nargs="+")
    mg.add_argument("--commit", required=True)
    mg.add_argument("--out", required=True)
    q = sub.add_parser("query")
    q.add_argument("--evidence", required=True)
    group = q.add_mutually_exclusive_group(required=True)
    group.add_argument("--suite")
    group.add_argument("--test")
    args = ap.parse_args(argv)

    if args.cmd == "libtest":
        with open(args.log, encoding="utf-8", errors="replace") as fh:
            text = fh.read()
        _write(args.out, libtest_part(args.suite, text, args.exit_code, os.path.basename(args.log)))
        return 0
    if args.cmd == "make":
        status = "pass" if args.exit_code == 0 else "fail"
        _write(args.out, make_part(args.suite, status, [], os.path.basename(args.log)))
        return 0
    if args.cmd == "merge":
        parts = []
        for path in args.parts:
            with open(path, encoding="utf-8") as fh:
                parts.append(json.load(fh))
        _write(args.out, merge(parts, args.commit))
        return 0
    if not os.path.exists(args.evidence):
        return 2
    with open(args.evidence, encoding="utf-8") as fh:
        evidence = json.load(fh)
    ok = query_suite(evidence, args.suite) if args.suite else query_test(evidence, args.test)
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```

Create `docs/evidence/board/manifest.json`:
```json
{
  "schema": "nexusai-board-evidence/1",
  "_comment": "Board-in-the-loop evidence consumed by scripts/production-readiness-checks.sh (CI gap plan Task 18). One entry per executed check: {check, result: pass|fail, commit, image, log}. Populated by SOAK/FAULT/TIME; never hand-mark a check pass without its log file.",
  "entries": []
}
```

- [ ] **Step 3: Run**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK (6 new tests).

- [ ] **Step 4: Commit**

```bash
git add tools/ci/record_results.py tools/ci/tests/test_record_results.py docs/evidence/board/manifest.json
git commit -m "ci: add machine-readable test evidence recorder

record_results.py turns libtest output and make-target exit codes into
evidence parts, merges them into dist/evidence/ci-results.json and answers
suite/test queries, so the readiness gate can consume executed results
instead of source-string markers. Adds the empty board-evidence manifest.

Refs: testing-ci-release-14, APPX:testing-ci-release-v01

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 5: Repair and restructure the workflows (arm runners, default build, all host crates, SHA pins, broken jobs)

Closes testing-ci-release-12, testing-ci-release-20 (except staleness-as-failure), the CI half of testing-ci-release-03/documentation-dx-19/-v04, and part of testing-ci-release-07's "nothing runs" (with Tasks 15-16).

**Files:**
- Modify: `.github/workflows/ci.yml` (full rewrite below), `.github/workflows/release.yml`, `.github/workflows/security-nightly.yml:51-59` (delete job), `.github/workflows/fuzz-nightly.yml`, `.github/workflows/log-retention-check.yml:21-25` (delete job)
- Modify: `tools/ci/check_workflow_policy.py`, `tools/ci/tests/test_workflow_policy.py`
- Modify: `build.rs` (host-bin link arg, after the linker-script block ~line 1375)
- Create: `tools/ci/linux_local.sh`, `tools/ci/requirements-ci.txt`
- Modify: `Makefile` (add `ci-linux-local`)

**Interfaces:**
- Produces: policy checks `check_actions_sha_pinned`, `check_host_tests_on_arm`, `check_checkout_permissions`, `check_no_disabled_jobs`, `check_event_guards_reachable` (all `(doc: dict, name: str) -> list[str]`); `tools/ci/linux_local.sh {host-tests|build|all}`; Make target `ci-linux-local`.
- Consumes: `./.github/actions/rust-pinned` (Task 1), `./.github/actions/setup-micropython` (Task 3), `tools/ci/record_results.py` (Task 4).

- [ ] **Step 1: Write failing policy tests for the five new rules**

Append to `tools/ci/tests/test_workflow_policy.py` (before the `RepositoryTests` class):

```python
SHA = "11d5960a326750d5838078e36cf38b85af677262"


class ExtendedPolicyTests(unittest.TestCase):
    def test_mutable_tag_is_flagged_and_sha_passes(self):
        bad = _doc("jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n")
        good = _doc(f"jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@{SHA} # v4\n")
        self.assertEqual(len(policy.check_actions_sha_pinned(bad, "w.yml")), 1)
        self.assertEqual(policy.check_actions_sha_pinned(good, "w.yml"), [])

    def test_slsa_generator_may_use_a_tag(self):
        doc = _doc(
            "jobs:\n  p:\n    uses: slsa-framework/slsa-github-generator/.github/workflows/"
            "generator_generic_slsa3.yml@v2.0.0\n"
        )
        self.assertEqual(policy.check_actions_sha_pinned(doc, "w.yml"), [])

    def test_host_tests_on_x86_are_flagged(self):
        doc = _doc(
            "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n"
            "      - uses: ./.github/actions/rust-pinned\n"
            "      - run: cargo test --target x86_64-unknown-linux-gnu --tests\n"
        )
        self.assertEqual(len(policy.check_host_tests_on_arm(doc, "w.yml")), 1)

    def test_job_permissions_without_contents_are_flagged(self):
        doc = _doc(
            f"jobs:\n  c:\n    runs-on: x\n    permissions:\n      pull-requests: write\n"
            f"    steps:\n      - uses: actions/checkout@{SHA}\n"
        )
        self.assertEqual(len(policy.check_checkout_permissions(doc, "w.yml")), 1)

    def test_disabled_placeholder_job_is_flagged(self):
        doc = _doc("jobs:\n  z:\n    if: false\n    runs-on: x\n    steps:\n      - run: echo hi\n")
        self.assertEqual(len(policy.check_no_disabled_jobs(doc, "w.yml")), 1)

    def test_unreachable_event_guard_is_flagged(self):
        doc = _doc(
            "on:\n  schedule:\n    - cron: '0 6 * * *'\njobs:\n  d:\n"
            "    if: github.event_name == 'pull_request'\n    runs-on: x\n    steps:\n      - run: echo\n"
        )
        self.assertEqual(len(policy.check_event_guards_reachable(doc, "w.yml")), 1)
```

Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_workflow_policy.py -v`
Expected: 6 ERRORs `AttributeError: module 'check_workflow_policy' has no attribute 'check_actions_sha_pinned'` (and friends).

- [ ] **Step 2: Implement the rules**

Add to `tools/ci/check_workflow_policy.py` (above `CHECKS`) and extend `CHECKS`:

```python
import re

SHA_REF = re.compile(r"^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$")
# Reusable workflows that MUST be referenced by tag: the SLSA generator
# verifies its own ref is a release tag (slsa-github-generator README,
# "Referencing SLSA builders and generators"); osv-scanner publishes its
# reusable workflow by tag.  Everything else is SHA-pinned (2026-09-29,
# testing-ci-release-20).
TAG_ALLOWED = (
    "slsa-framework/slsa-github-generator/.github/workflows/generator_generic_slsa3.yml@",
    "google/osv-scanner-action/.github/workflows/osv-scanner-reusable.yml@",
)
ARM_RUNNER = "ubuntu-24.04-arm"


def _all_uses(doc: dict):
    for job_id, job in _jobs(doc).items():
        if job.get("uses"):
            yield job_id, job["uses"]
        for step in _steps(job):
            if step.get("uses"):
                yield job_id, step["uses"]
    for step in ((doc or {}).get("runs") or {}).get("steps") or []:
        if step.get("uses"):
            yield "<composite>", step["uses"]


def check_actions_sha_pinned(doc: dict, name: str) -> list[str]:
    errs = []
    for owner, uses in _all_uses(doc):
        uses = uses.split("#")[0].strip()
        if uses.startswith("./") or uses.startswith(TAG_ALLOWED) or SHA_REF.match(uses):
            continue
        errs.append(f"{name}:{owner}: action not pinned to a commit SHA: {uses!r}")
    return errs


def check_host_tests_on_arm(doc: dict, name: str) -> list[str]:
    # The kernel bin is compiled for the host by every integration test and
    # src/arch/aarch64.rs has unconditional aarch64 asm! (2026-09-29).
    errs = []
    for job_id, job in _jobs(doc).items():
        runs = " ".join((s.get("run") or "") for s in _steps(job))
        if "cargo test" in runs or "cargo llvm-cov" in runs:
            runner = job.get("runs-on")
            runners = runner if isinstance(runner, list) else [runner]
            if ARM_RUNNER not in runners:
                errs.append(f"{name}:{job_id}: host tests must run on {ARM_RUNNER}, not {runner!r}")
    return errs


def check_checkout_permissions(doc: dict, name: str) -> list[str]:
    errs = []
    for job_id, job in _jobs(doc).items():
        perms = job.get("permissions")
        uses_checkout = any((s.get("uses") or "").startswith("actions/checkout@") for s in _steps(job))
        if isinstance(perms, dict) and uses_checkout and "contents" not in perms:
            errs.append(f"{name}:{job_id}: job permissions omit contents: read; checkout of a private repo fails")
    return errs


def check_no_disabled_jobs(doc: dict, name: str) -> list[str]:
    return [
        f"{name}:{job_id}: job disabled with `if: false` (placeholder); delete it or implement it"
        for job_id, job in _jobs(doc).items()
        if job.get("if") is False or str(job.get("if")).strip() == "false"
    ]


def check_event_guards_reachable(doc: dict, name: str) -> list[str]:
    on = (doc or {}).get("on", (doc or {}).get(True)) or {}
    events = set(on) if isinstance(on, (dict, list)) else {on}
    errs = []
    for job_id, job in _jobs(doc).items():
        for event in re.findall(r"github\.event_name\s*==\s*'([a-z_]+)'", str(job.get("if") or "")):
            if event not in events:
                errs.append(f"{name}:{job_id}: guarded on {event!r} but the workflow never triggers on it")
    return errs
```
and set `CHECKS = [check_no_floating_toolchain, check_cargo_jobs_use_pinned, check_actions_sha_pinned, check_host_tests_on_arm, check_checkout_permissions, check_no_disabled_jobs, check_event_guards_reachable]`.

- [ ] **Step 3: Host bin must link on Linux**

In `build.rs`, directly after the `if target_os == "none" { … linker script … }` block add:
```rust
    // Host builds of the kernel bin exist only because cargo builds a
    // package's bins for every integration test (tests/*.rs); that binary is
    // a `fn main() {}` stub that is never executed.  GNU ld on the arm64
    // Linux CI runners would reject its unresolved bare-metal symbols
    // (__bss_start, __heap_start, nexusai_micropython_*), which ld64 on macOS
    // dead-strips.  Scope: bin targets only — test binaries still fail on
    // any unresolved symbol (2026-09-29, CI gap plan Task 5).
    if target_os == "linux" {
        println!("cargo:rustc-link-arg-bins=-Wl,--unresolved-symbols=ignore-all");
    }
```

- [ ] **Step 4: Local arm64 Linux reproduction script**

Create `tools/ci/linux_local.sh` (`chmod +x`):
```bash
#!/usr/bin/env bash
# Reproduce the ubuntu-24.04-arm CI Rust jobs locally (CI gap plan Task 5).
# Why (2026-09-29): GitHub Actions has not run a job since June (billing,
# Owner Decision 1), and Linux-only failures (GNU ld, glibc headers under
# the MicroPython cross build) never show on the Mac.  Builds from a clean
# `git clone` of the committed HEAD — so it also proves clean-clone
# buildability — in an arm64 Ubuntu 24.04 container; rustup, the cargo
# registry and the target dir live in named volumes (host disk is ~96 %
# full; the host target/ is never touched).
# Usage: tools/ci/linux_local.sh {host-tests|build|all}
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ENGINE="${CONTAINER_ENGINE:-docker}"
MODE="${1:-all}"
"$ENGINE" run --rm --platform linux/arm64 \
    -v "$REPO_ROOT/.git:/src.git:ro" \
    -v nexusai-ci-cargo:/root/.cargo \
    -v nexusai-ci-rustup:/root/.rustup \
    -v nexusai-ci-target:/target \
    -e CARGO_TARGET_DIR=/target -e MODE="$MODE" \
    ubuntu:24.04 bash -euo pipefail -c '
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -q >/dev/null
        apt-get install -y -q --no-install-recommends ca-certificates curl git gcc libc6-dev make python3 >/dev/null
        git config --global --add safe.directory "*"
        git clone -q /src.git /work && cd /work
        if [ ! -x "$HOME/.cargo/bin/rustup" ]; then
            curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
        fi
        export PATH="$HOME/.cargo/bin:$PATH"
        channel=$(python3 -c "import tomllib;print(tomllib.load(open(\"rust-toolchain.toml\",\"rb\"))[\"toolchain\"][\"channel\"])")
        rustup toolchain install "$channel" --profile minimal --component rustfmt,clippy,rust-src,llvm-tools-preview --target aarch64-unknown-none
        host=$(rustc -vV | sed -n "s/^host: //p")
        export CROSS_COMPILE=aarch64-linux-gnu-
        case "$MODE" in
            host-tests) cargo test --locked --target "$host" --tests ;;
            build) bash scripts/fetch_micropython.sh
                   cargo build --locked --target aarch64-unknown-none
                   cargo build --locked --target aarch64-unknown-none --no-default-features ;;
            all) bash scripts/fetch_micropython.sh
                 cargo build --locked --target aarch64-unknown-none
                 cargo test --locked --target "$host" --tests ;;
            *) echo "linux_local: unknown mode $MODE" >&2; exit 2 ;;
        esac'
```
Add to `Makefile` (next to `verify-production-readiness`):
```make
.PHONY: ci-linux-local
ci-linux-local: ## Run the arm64-Linux CI Rust steps (default build + all host test crates) in a container from a clean clone of HEAD
	@bash tools/ci/linux_local.sh all
```
Create `tools/ci/requirements-ci.txt`:
```text
# Pinned Python deps for CI jobs and the local .venv (CI gap plan Tasks 5/16/17).
# Versions = the owner's working .venv on 2026-09-29.
PyYAML==6.0.3
```

- [ ] **Step 5: Rewrite `.github/workflows/ci.yml`**

Replace the whole file with:
```yaml
name: ci

# CI gap plan (docs/superpowers/plans/2026-09-29-gap-ci-truth.md), Task 5.
# Controls: SOC2 CC7.1/CC8.1; IEC 62304 §5.5.5, §5.6.2, §5.7.4, §8.1.2;
# IEC 81001-5-1 §5.5.4; ISO 27001 A.8.25, A.8.29.
#
# Runner choice (2026-09-29): every job that builds an integration test runs
# on ubuntu-24.04-arm.  Cargo builds the package's bins for integration tests,
# so src/main.rs is compiled for the HOST, and src/arch/aarch64.rs carries
# unconditional aarch64 asm! — the old x86_64 test job could never pass.
# aarch64 Linux also executes the cfg(target_arch = "aarch64") host tests.
# All `uses:` are SHA-pinned (tools/ci/check_workflow_policy.py); refresh a pin
# with `gh api repos/<owner>/<repo>/commits/<tag> --jq .sha`.

on:
  push:
  pull_request:

permissions:
  contents: read

concurrency:
  group: ci-${{ github.workflow }}-${{ github.ref }}
  cancel-in-progress: true

env:
  CARGO_TERM_COLOR: always

jobs:
  ci-tools:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: actions/setup-python@a26af69be951a213d495a4c3e4e4022e16d87065 # v5
        with: { python-version: "3.12" }
      - run: pip install -r tools/ci/requirements-ci.txt
      - run: python3 -m unittest discover -s tools/ci/tests -v
      - run: python3 tools/ci/check_workflow_policy.py
      - run: python3 tools/ci/check_include_targets.py

  build:
    runs-on: ubuntu-24.04-arm
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: ./.github/actions/setup-micropython
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
      - run: cargo build --locked --target aarch64-unknown-none
      - run: cargo build --locked --target aarch64-unknown-none --no-default-features

  format:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - run: cargo fmt --check

  clippy-strict:
    runs-on: ubuntu-24.04-arm
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
      - name: Clippy (phased — correctness blocks; see Task 20 ratchet)
        run: |
          # Target selection: --bins, not --all-targets (the std-only host test
          # crates cannot link for aarch64-unknown-none); the test crates are
          # linted on the host target in the second command.
          cargo clippy --locked --target aarch64-unknown-none --no-default-features --bins -- \
            -D clippy::correctness \
            -W clippy::suspicious -W clippy::perf -W clippy::pedantic \
            -A clippy::module_name_repetitions
          cargo clippy --locked --target "$HOST_TARGET" --tests -- -D clippy::correctness

  check:
    runs-on: ubuntu-24.04-arm
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
      - run: cargo check --locked --target aarch64-unknown-none --no-default-features

  test:
    runs-on: ubuntu-24.04-arm
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
      - name: Host test crates (every [[test]] target)
        shell: bash
        run: |
          mkdir -p dist/evidence/parts
          set +e
          cargo test --locked --target "$HOST_TARGET" --tests 2>&1 | tee host-tests.log
          rc=${PIPESTATUS[0]}
          set -e
          python3 tools/ci/record_results.py libtest --suite host:cargo-test \
            --log host-tests.log --exit-code "$rc" --out dist/evidence/parts/host-tests.json
          exit "$rc"
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: evidence-host-tests, path: dist/evidence/parts/ }

  coverage:
    runs-on: ubuntu-24.04-arm
    permissions:
      # A job-level block REPLACES the workflow defaults: without contents:
      # read the private-repo checkout fails ("repository not found",
      # run 31730423392, 2026-08-13).
      contents: read
      pull-requests: write
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
      - run: cargo install --locked cargo-llvm-cov
      - name: Run coverage (all host test crates)
        run: |
          cargo llvm-cov --locked --target "$HOST_TARGET" --tests --json --summary-only --output-path coverage.json
          cargo llvm-cov report --target "$HOST_TARGET" --html --output-dir coverage-html
      - name: Threshold check (replaced by tools/ci/coverage_gate.py in Task 13)
        run: |
          PCT=$(jq '.data[0].totals.lines.percent' coverage.json)
          echo "Line coverage: ${PCT}%"
          awk -v p="${PCT}" -v m=70 'BEGIN{exit !(p>=m)}'
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        with: { name: coverage-html, path: coverage-html/ }

  cargo-deny:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - run: cargo install --locked cargo-deny
      - run: cargo deny check

  cargo-audit:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - run: cargo install --locked cargo-audit
      - run: cargo audit --json > audit.json
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: cargo-audit, path: audit.json }

  gitleaks:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
        with: { fetch-depth: 0 }
      - uses: gitleaks/gitleaks-action@ff98106e4c7b2bc287b24eaf42907196329070c7 # v2
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          GITLEAKS_CONFIG: .gitleaks.toml

  sbom:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - name: Install SBOM tools
        run: |
          cargo install --locked cargo-cyclonedx
          cargo install --locked cargo-sbom
      - name: Generate SBOM
        run: bash tools/compliance/generate_sbom.sh "${GITHUB_SHA::8}"
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        with: { name: "sbom-${{ github.sha }}", path: dist/sbom/ }

  semgrep:
    runs-on: ubuntu-24.04
    container: returntocorp/semgrep
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      # `semgrep ci` rejects --error/--strict (run 31730423392); `scan --error`
      # exits non-zero on findings.
      - run: semgrep scan --error --config auto --config p/rust --config p/security-audit

  ucf-drift:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: actions/setup-python@a26af69be951a213d495a4c3e4e4022e16d87065 # v5
        with: { python-version: "3.12" }
      - run: pip install -r tools/ci/requirements-ci.txt
      - run: python3 tools/compliance/ucf_export.py --check

  # Moved from security-nightly.yml, where `if: pull_request` inside a
  # schedule-only workflow meant it never ran (testing-ci-release-20).
  dependency-review:
    if: github.event_name == 'pull_request'
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: actions/dependency-review-action@2031cfc080254a8a887f58cffee85186f0e49e48 # v4
        with:
          fail-on-severity: moderate
          deny-licenses: GPL-2.0, GPL-3.0, AGPL-1.0, AGPL-3.0
```

- [ ] **Step 6: The other workflows**

`security-nightly.yml`: delete the `dependency-review:` job (lines 51-59); pin `actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4` and `actions/github-script@f28e40c7f34bde8b3046d885e986cb6290c5673b # v7`. `log-retention-check.yml`: delete the `storage-tier-presence:` job (lines 21-25; COMPLY owns retention storage) and pin checkout. `fuzz-nightly.yml`: pin checkout and `actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4`. `release.yml`: in `build` add `- uses: ./.github/actions/setup-micropython` after `rust-pinned`, change the build command to `cargo build --locked --target aarch64-unknown-none --release`, and pin `actions/checkout@11d5960a326750d5838078e36cf38b85af677262`, `Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6`, `actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02`, `actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093`, `sigstore/cosign-installer@398d4b0eeef1380460a10c8013a76f728fb906ac`, `softprops/action-gh-release@3bb12739c298aeb8a4eeaf626c5b8d85266b0e65` (each with its `# vN` comment). Leave the SLSA reusable workflow on `@v2.0.0` (allow-listed). Before committing, re-resolve every SHA: `for r in actions/checkout:v4 Swatinem/rust-cache:v2 actions/upload-artifact:v4 actions/download-artifact:v4 actions/setup-python:v5 gitleaks/gitleaks-action:v2 actions/dependency-review-action:v4 actions/github-script:v7 sigstore/cosign-installer:v3 softprops/action-gh-release:v2 actions/cache:v4; do gh api repos/${r%:*}/commits/${r#*:} --jq .sha; done` — each must equal the value above (the tags are mutable; if one moved, use the new SHA everywhere).

- [ ] **Step 7: Verify locally**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `.venv/bin/python3 tools/ci/check_workflow_policy.py` → Expected: `workflow policy: OK (8 files)`.
Run: `cargo test --locked --target host-tuple --tests` (macOS) → Expected: three `test result: ok.` lines (kernel_unit_tests, tls_client_certverify, hid_digitizer_tests; the bin has `test = false`).
Run: `bash tools/ci/linux_local.sh host-tests` → Expected: the same `test result: ok.` lines inside the arm64 container. This is Review Focus 1; if the link still fails, capture the first `undefined reference` and stop — the fallback (moving the `[[test]]` targets into a workspace member crate that has no kernel bin) needs an owner decision because `CARGO_MANIFEST_DIR`-relative fixture paths in `tests/kernel_unit_tests.rs` (e.g. line 13902) move with it.
Run: `bash tools/ci/linux_local.sh build` → Expected: both `cargo build` invocations end with `Finished`, i.e. the default image (MicroPython via `aarch64-linux-gnu-gcc`) builds from a clean clone on Linux.

- [ ] **Step 8: Commit, then observe CI once billing is restored**

```bash
git add .github/workflows/ci.yml .github/workflows/release.yml .github/workflows/security-nightly.yml \
  .github/workflows/fuzz-nightly.yml .github/workflows/log-retention-check.yml \
  tools/ci/check_workflow_policy.py tools/ci/tests/test_workflow_policy.py tools/ci/linux_local.sh tools/ci/requirements-ci.txt
git add -p build.rs Makefile
git commit -m "ci: run what ships on arm64 runners; fix the jobs that never passed

CI built only QEMU configs without MicroPython, ran one of three host test
crates on x86_64 (where the kernel bin cannot compile), dropped contents:read
from the coverage job, passed flags semgrep ci rejects and kept an
unreachable dependency-review and an if:false placeholder. Rust jobs now run
on ubuntu-24.04-arm with the pinned toolchain and MicroPython, every
[[test]] target runs and records evidence, all actions are SHA-pinned and a
policy lint enforces it. linux_local.sh reproduces the arm64 jobs locally.

Refs: testing-ci-release-12, testing-ci-release-20, testing-ci-release-03, documentation-dx-19, documentation-dx-v04

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```
After Owner Decision 1 is resolved: `git push` the branch, then `gh run watch` → Expected: `ci-tools`, `build`, `format`, `check`, `test`, `coverage`, `gitleaks`, `ucf-drift` green. `cargo-deny` stays red until SUPPLY resolves RUSTSEC-2023-0071 (rsa, Owner Decision 4) and the yanked `spin 0.9.8`; `sbom` stays red until SUPPLY fixes `generate_sbom.sh` (`--output-pattern` no longer exists in cargo-cyclonedx); `semgrep` may report findings (triage → owning workstream). Record the run URL in the PR description.

### Task 6: Feature matrix — compile every shipped configuration (C-FEATUREMATRIX)

Closes board-support-v02, APPX:board-support-v03, the "medical-device never compiled" part of medical-protocols-compliance-08.

**Files:**
- Create: `tools/ci/feature_matrix.json`, `tools/ci/run_feature_matrix.py`, `tools/ci/tests/test_feature_matrix.py`
- Modify: `.github/workflows/ci.yml` (append two jobs), `tools/ci/linux_local.sh` (add `matrix` mode)

**Interfaces:**
- Produces: C-FEATUREMATRIX; `run_feature_matrix.py --list | --id ID | --all` (exit non-zero on the first failing entry); functions `load_entries(path) -> list[dict]`, `entry_features(entry) -> set[str]`, `cargo_argv(entry) -> list[str]`.

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_feature_matrix.py`:
```python
"""Tests for the CI feature matrix (C-FEATUREMATRIX, CI gap plan Task 6)."""
import os
import sys
import tomllib
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import run_feature_matrix as rfm  # noqa: E402

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class FeatureMatrixTests(unittest.TestCase):
    def setUp(self):
        self.entries = rfm.load_entries(rfm.MATRIX_PATH)
        with open(os.path.join(ROOT, "Cargo.toml"), "rb") as fh:
            self.features = tomllib.load(fh)["features"]

    def test_every_board_bundle_and_product_bundle_is_compiled(self):
        covered = set().union(*(rfm.entry_features(e) for e in self.entries))
        required = {f for f in self.features if f.startswith("board-")}
        required |= {"medical-device", "agentic-os", "qemu-hvf", "qemu-hvf-smp"}
        self.assertEqual(sorted(required - covered), [])

    def test_no_danger_flags(self):
        for e in self.entries:
            self.assertEqual(rfm.entry_features(e) & rfm.DANGER, set(), e["id"])

    def test_ids_unique_and_modes_valid(self):
        ids = [e["id"] for e in self.entries]
        self.assertEqual(len(ids), len(set(ids)))
        for e in self.entries:
            self.assertIn(e["mode"], ("check", "build"))

    def test_shipped_5b_llm_image_is_a_release_build(self):
        e = next(e for e in self.entries if e["id"] == "orangepi-5b-llm-image")
        self.assertEqual(
            rfm.cargo_argv(e),
            ["cargo", "build", "--locked", "--target", "aarch64-unknown-none", "--release", "--features",
             "board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace"],
        )


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_feature_matrix.py -v` → Expected: `ModuleNotFoundError: No module named 'run_feature_matrix'`.

- [ ] **Step 2: Implement**

Create `tools/ci/feature_matrix.json`:
```json
{
  "_comment": "C-FEATUREMATRIX (CI gap plan Task 6, 2026-09-29): every cargo feature configuration that ships or is a documented profile. The default and --no-default-features builds live in ci.yml's build job. Danger flags (npu-high-dram-model-heap, smp-secondary-tasks, *-stub-blobs) are forbidden. Add an entry when you add a board/bundle/profile feature.",
  "entries": [
    {"id": "agentic-os", "mode": "check", "args": ["--features", "agentic-os"]},
    {"id": "medical-device", "mode": "check", "args": ["--features", "medical-device"]},
    {"id": "qemu-hvf", "mode": "check", "args": ["--features", "qemu-hvf"]},
    {"id": "qemu-hvf-smp", "mode": "check", "args": ["--features", "qemu-hvf-smp"]},
    {"id": "board-orangepi-5b", "mode": "check", "args": ["--features", "board-orangepi-5b"]},
    {"id": "orangepi-5b-llm-image", "mode": "build", "source": "Makefile LLM_BOARD_FEATURE default (image-orangepi-5b-llm)",
     "args": ["--release", "--features", "board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace"]},
    {"id": "orangepi-5b-medical-agentic", "mode": "check", "args": ["--features", "board-orangepi-5b,medical-device,agentic-os"]},
    {"id": "board-orangepi-5-plus", "mode": "check", "args": ["--features", "board-orangepi-5-plus"]},
    {"id": "board-orangepi-5-ultra", "mode": "check", "args": ["--features", "board-orangepi-5-ultra"]},
    {"id": "board-orangepi-ai-station", "mode": "check", "args": ["--features", "board-orangepi-ai-station"]},
    {"id": "board-raspberry-pi", "mode": "check", "args": ["--features", "board-raspberry-pi"]},
    {"id": "board-arduino-ventuno-q", "mode": "check", "args": ["--features", "board-arduino-ventuno-q"]},
    {"id": "board-ti-am62x", "mode": "check", "args": ["--features", "board-ti-am62x"]}
  ]
}
```
Create `tools/ci/run_feature_matrix.py`:
```python
#!/usr/bin/env python3
"""Compile the cargo feature configurations that ship (C-FEATUREMATRIX).

CI gap plan Task 6 (2026-09-29): no board-*, medical-device or agentic-os
configuration had ever been compiled by CI (board-support-v02,
medical-protocols-compliance-08), so a cfg break in the one board that ships
surfaced only at `make image-*` on the developer Mac.  SOC2 CC8.1,
IEC 62304 §5.8.2 (build of each released configuration).
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
MATRIX_PATH = os.path.join(REPO_ROOT, "tools", "ci", "feature_matrix.json")
DANGER = {"npu-high-dram-model-heap", "smp-secondary-tasks", "rknpu-stub-blobs", "mali-stub-blobs"}


def load_entries(path: str = MATRIX_PATH) -> list[dict]:
    with open(path, encoding="utf-8") as fh:
        return json.load(fh)["entries"]


def entry_features(entry: dict) -> set[str]:
    args = entry["args"]
    feats: set[str] = set()
    for i, arg in enumerate(args):
        if arg == "--features" and i + 1 < len(args):
            feats |= {f for f in args[i + 1].split(",") if f}
    return feats


def cargo_argv(entry: dict) -> list[str]:
    return ["cargo", entry["mode"], "--locked", "--target", "aarch64-unknown-none", *entry["args"]]


def run(entry: dict) -> int:
    if entry_features(entry) & DANGER:
        print(f"feature-matrix: {entry['id']} enables a danger flag; refusing", file=sys.stderr)
        return 2
    argv = cargo_argv(entry)
    print(f"feature-matrix: [{entry['id']}] {' '.join(argv)}", flush=True)
    return subprocess.run(argv, cwd=REPO_ROOT).returncode


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    group = ap.add_mutually_exclusive_group(required=True)
    group.add_argument("--list", action="store_true")
    group.add_argument("--id")
    group.add_argument("--all", action="store_true")
    args = ap.parse_args(argv)
    entries = load_entries()
    if args.list:
        print(json.dumps([e["id"] for e in entries]))
        return 0
    if args.id:
        match = [e for e in entries if e["id"] == args.id]
        if not match:
            print(f"feature-matrix: unknown id {args.id}", file=sys.stderr)
            return 2
        return run(match[0])
    for entry in entries:
        rc = run(entry)
        if rc != 0:
            return rc
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```
Append to `.github/workflows/ci.yml`:
```yaml
  feature-matrix-ids:
    runs-on: ubuntu-24.04
    outputs:
      ids: ${{ steps.ids.outputs.ids }}
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - id: ids
        run: echo "ids=$(python3 tools/ci/run_feature_matrix.py --list)" >> "$GITHUB_OUTPUT"

  feature-matrix:
    needs: feature-matrix-ids
    runs-on: ubuntu-24.04-arm
    strategy:
      fail-fast: false
      matrix:
        id: ${{ fromJSON(needs.feature-matrix-ids.outputs.ids) }}
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: ./.github/actions/setup-micropython
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
        with: { key: "${{ matrix.id }}" }
      - name: cargo (${{ matrix.id }})
        shell: bash
        run: |
          mkdir -p dist/evidence/parts
          set +e
          python3 tools/ci/run_feature_matrix.py --id "${{ matrix.id }}" 2>&1 | tee matrix.log
          rc=${PIPESTATUS[0]}
          set -e
          python3 tools/ci/record_results.py make --suite "build:${{ matrix.id }}" \
            --exit-code "$rc" --log matrix.log --out "dist/evidence/parts/build-${{ matrix.id }}.json"
          exit "$rc"
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: "evidence-build-${{ matrix.id }}", path: dist/evidence/parts/ }
```
In `tools/ci/linux_local.sh` add a case before `*)`:
```bash
            matrix) bash scripts/fetch_micropython.sh
                    python3 tools/ci/run_feature_matrix.py --all ;;
```
and change the usage comment to `{host-tests|build|matrix|all}`.

- [ ] **Step 3: Run**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `python3 tools/ci/run_feature_matrix.py --id board-orangepi-5b` → Expected: `Finished` (macOS, aarch64-elf-gcc MicroPython).
Run: `python3 tools/ci/run_feature_matrix.py --all` → Expected: exit 0. Every failing entry is a real compile break: fix it in this task only if the fix is a cfg/import typo; otherwise record the exact error and hand it to BOARD (board profiles) or MED/AGENT (bundles) and remove nothing from the matrix.
Run: `bash tools/ci/linux_local.sh matrix` → Expected: exit 0.

- [ ] **Step 4: Commit**

```bash
git add tools/ci/feature_matrix.json tools/ci/run_feature_matrix.py tools/ci/tests/test_feature_matrix.py .github/workflows/ci.yml tools/ci/linux_local.sh
git commit -m "ci: compile every board bundle, medical-device and agentic-os

No shipped configuration had ever been compiled by CI. feature_matrix.json
lists them (including the image-orangepi-5b-llm feature set as a release
build); a unit test fails if a board-* feature or product bundle is missing
or a danger flag appears, and ci.yml fans the list out as a matrix.

Refs: board-support-v02, APPX:board-support-v03, medical-protocols-compliance-08

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 7: Build and lint the sub-crates (RK3588 EL3 skeleton, miot-provision, fuzz targets)

Closes testing-ci-release-18 (sub-crate half) and the skeleton part of board-support-12.

**Files:**
- Modify: `tools/miot-provision/.cargo/config.toml:4`
- Modify: `.github/workflows/ci.yml` (append job `subcrates`)

**Interfaces:**
- Consumes: `./.github/actions/rust-pinned` with `toolchain-override: nightly-2026-09-15`.

- [ ] **Step 1: Reproduce the Linux breakage**

Run: `grep -n 'target =' tools/miot-provision/.cargo/config.toml`
Expected: `4:target = "aarch64-apple-darwin"` — this host CLI cannot build on any Linux machine.

- [ ] **Step 2: Fix the host target and add the job**

`tools/miot-provision/.cargo/config.toml` line 4 → `target = "host-tuple"  # 2026-09-29: was aarch64-apple-darwin, unbuildable on Linux (CI gap plan Task 7)`.
Append to `.github/workflows/ci.yml`:
```yaml
  subcrates:
    runs-on: ubuntu-24.04-arm
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
        with: { toolchain-override: nightly-2026-09-15 }
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
        with:
          workspaces: |
            boot/rk3588-skeleton -> target
            tools/miot-provision -> target
            fuzz -> target
      - name: RK3588 EL3 skeleton (strict-align, its own .cargo/config.toml)
        working-directory: boot/rk3588-skeleton
        env:
          # Public half of the COMMITTED OTA test fixture key
          # (tests/fixtures/ota/fixture_ed.pub) — CI compile input only,
          # never a production root of trust.
          NEXUSAI_BOOT_PUBKEY: 8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c
        run: |
          cargo build --locked --release
          cargo build --locked --release --features bl31-boot,verified-boot
          cargo clippy --locked --release --features bl31-boot,verified-boot -- -D clippy::correctness
      - name: miot-provision (host CLI)
        working-directory: tools/miot-provision
        run: |
          cargo build --locked
          cargo test --locked
      - name: cargo-fuzz targets compile
        working-directory: fuzz
        run: |
          cargo install --locked cargo-fuzz
          cargo +nightly-2026-09-15 fuzz build
```

- [ ] **Step 3: Verify locally**

Run: `(cd boot/rk3588-skeleton && NEXUSAI_BOOT_PUBKEY=$(xxd -p -c 64 ../../tests/fixtures/ota/fixture_ed.pub) cargo build --locked --release --features bl31-boot,verified-boot)` → Expected: `Finished`.
Run: `(cd tools/miot-provision && cargo test --locked)` → Expected: `test result: ok. 2 passed`.
Run: `rustup toolchain install nightly-2026-09-15 --profile minimal && (cd fuzz && cargo +nightly-2026-09-15 fuzz build)` → Expected: `Finished`. If `nightly-2026-09-15` is not installable, use the most recent earlier date that installs and change the same string in `fuzz-nightly.yml`, this job, and Task 1's step note in the same commit.
Run: `.venv/bin/python3 tools/ci/check_workflow_policy.py` → Expected: OK.

- [ ] **Step 4: Commit**

```bash
git add tools/miot-provision/.cargo/config.toml .github/workflows/ci.yml
git commit -m "ci: build and lint the RK3588 skeleton, miot-provision and fuzz targets

The EL3 verified-boot stage, the provisioning CLI and the cargo-fuzz crate
were never compiled by CI; miot-provision was pinned to aarch64-apple-darwin
and could not build on Linux at all.

Refs: testing-ci-release-18, board-support-12

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 8: Real-module host crate + recording audit shim (C-AUDITSHIM); mount the real crypto.rs, audit.rs, security.rs

Closes the crypto/audit part of testing-ci-release-01/-02/-06, security-crypto-trust-13, audit-logging-observability-11.

**Files:**
- Create: `tests/support/audit_shim.rs`, `tests/support/fs_mem.rs`, `tests/real_modules.rs`
- Modify: `Cargo.toml` (new `[[test]]` after line 310)

**Interfaces:**
- Produces: C-AUDITSHIM (see Contracts) and crate conventions: `crate::kernel::{audit, crypto, security, fs, rng}`, `crate::drivers::uart::Uart`, `crate::uart_capture::{push, contains}`.
- Consumes: real `src/kernel/{audit,crypto,security}.rs` unchanged.

- [ ] **Step 1: Register the crate and write the failing tests**

`Cargo.toml`, after the `hid_digitizer_tests` `[[test]]` block:
```toml
# Host tests that mount REAL security/kernel modules behind the recording
# audit shim (CI gap plan Task 8, 2026-09-29; testing-ci-release-01/-06).
[[test]]
name = "real_modules"
path = "tests/real_modules.rs"
harness = true
required-features = ["host-unit-tests"]
```
Create `tests/real_modules.rs`:
```rust
//! Host tests that mount the REAL kernel security modules — no replicas.
//!
//! CI gap plan Task 8 (docs/superpowers/plans/2026-09-29-gap-ci-truth.md),
//! 2026-09-29.  Why a crate separate from tests/kernel_unit_tests.rs: that
//! crate's hand-written `mod kernel` shim tree (a stub `kernel::audit` whose
//! `audit_log` takes `_tick: u64` where the kernel takes `user_id: u32`, a
//! replica `kernel::crypto`) is depended on by ~100 mounted modules, so the
//! real crypto.rs/audit.rs cannot be mounted beside it.  Here the shims are
//! the minimum the real files import, audit is the REAL audit.rs behind the
//! C-AUDITSHIM recorder, and a security path that stops emitting its audit
//! row fails a test (testing-ci-release-01/-02/-06, security-crypto-trust-13,
//! audit-logging-observability-11; UCF LOG-001, HIPAA §164.312(b),
//! IEC 62304 §5.5.5).
//!
//! Adding a module: mount the real file at top level with #[path], re-export
//! it under `mod kernel` at its production path, add only the shims its
//! `crate::…` imports need, and delete its line from
//! tools/ci/dead_inline_tests_allowlist.txt.
#![cfg(not(target_os = "none"))]
// Mirrors src/main.rs:1 — the mounted kernel files take references to `static mut`s.
#![allow(static_mut_refs)]
#![allow(dead_code)]

extern crate alloc;

// ── Real kernel sources (and the two C-AUDITSHIM support files) ────────────
#[path = "support/audit_shim.rs"]
mod kernel_audit;
#[path = "support/fs_mem.rs"]
mod support_fs_mem;
#[path = "../src/kernel/crypto.rs"]
mod kernel_crypto;
#[path = "../src/kernel/security.rs"]
mod kernel_security;

// ── Production import paths (`crate::kernel::…`) ────────────────────────────
mod kernel {
    pub mod audit {
        pub use super::super::kernel_audit::*;
    }
    pub mod crypto {
        pub use super::super::kernel_crypto::*;
    }
    pub mod security {
        pub use super::super::kernel_security::*;
    }
    pub mod fs {
        pub use super::super::support_fs_mem::*;
    }
    /// Deterministic stand-in for `kernel::rng::getrandom` (FEAT_RNG and the
    /// ChaCha20 DRBG live in rng/mod.rs, which has inline asm; ENT owns it).
    /// Tests need a stable non-zero stream, not entropy.
    pub mod rng {
        use std::sync::atomic::{AtomicU64, Ordering};
        pub fn getrandom(buf: &mut [u8]) {
            static STATE: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
            for chunk in buf.chunks_mut(8) {
                let mut x = STATE.fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed);
                x ^= x >> 12;
                x ^= x << 25;
                x ^= x >> 27;
                let v = x.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes();
                chunk.copy_from_slice(&v[..chunk.len()]);
            }
        }
    }
}

mod drivers {
    /// Host UART: records text instead of touching MMIO.
    pub mod uart {
        pub struct Uart;
        impl Uart {
            pub fn new() -> Self {
                Uart
            }
            pub fn write_line(&mut self, msg: &str) {
                super::super::uart_capture::push(msg);
                super::super::uart_capture::push("\n");
            }
        }
        impl core::fmt::Write for Uart {
            fn write_str(&mut self, s: &str) -> core::fmt::Result {
                super::super::uart_capture::push(s);
                Ok(())
            }
        }
    }
}

/// Everything the mounted modules printed to the host UART.
mod uart_capture {
    use std::sync::Mutex;
    static TEXT: Mutex<String> = Mutex::new(String::new());
    pub fn push(s: &str) {
        TEXT.lock().unwrap_or_else(|e| e.into_inner()).push_str(s);
    }
    pub fn contains(needle: &str) -> bool {
        TEXT.lock().unwrap_or_else(|e| e.into_inner()).contains(needle)
    }
}

// ── Tests ───────────────────────────────────────────────────────────────────

mod audit_shim_contract_tests {
    use crate::kernel::audit::{self, AuditAction, AuditResult};

    #[test]
    fn audit_log_signature_matches_kernel() {
        // The kernel_unit_tests.rs stub took `_tick: u64` first; the kernel
        // takes `user_id: u32`.  This line stops compiling if they diverge.
        let _f: fn(u32, AuditAction, &'static str, AuditResult, u32) = audit::audit_log;
    }

    #[test]
    fn recorder_sees_rows_in_order() {
        let since = audit::mark();
        audit::audit_log(42, AuditAction::DataRead, "ci_shim_probe_a", AuditResult::Success, 7);
        audit::audit_log(42, AuditAction::ConfigChange, "ci_shim_probe_b", AuditResult::Denied, 8);
        let a = audit::assert_logged(since, "DATA_READ", "ci_shim_probe_a", "SUCCESS");
        assert_eq!((a.user_id, a.data_hash), (42, 7));
        audit::assert_logged(since, "CONFIG_CHANGE", "ci_shim_probe_b", "DENIED");
        audit::assert_not_logged(since, "ci_shim_probe_never");
        let ours: Vec<_> = audit::records_since(since)
            .into_iter()
            .filter(|r| r.resource.starts_with("ci_shim_probe_"))
            .collect();
        assert_eq!(ours[0].resource, "ci_shim_probe_a");
        assert_eq!(ours[1].resource, "ci_shim_probe_b");
    }

    #[test]
    fn global_chain_verifies() {
        audit::audit_log(0, AuditAction::DataRead, "ci_chain_probe", AuditResult::Success, 0);
        assert!(audit::AUDIT_LOG.verify_chain().is_ok());
    }
}

mod crypto_real_tests {
    use crate::kernel::crypto::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha256_abc_known_answer() {
        // FIPS 180-4 Appendix B.1.
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn hmac_sha256_rfc4231_case2() {
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn crc32_check_value() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn aes256_gcm_round_trip_rejects_tamper_and_wrong_aad() {
        let key = AesKey::new(&[0x11; AES_KEY_SIZE]).unwrap();
        let blob = encrypt_aes256_gcm(&key, b"MRN-0042 glucose 5.4", b"hdr").unwrap();
        assert_eq!(blob.len(), GCM_IV_SIZE + 20 + GCM_TAG_SIZE);
        assert_eq!(decrypt_aes256_gcm(&key, &blob, b"hdr").unwrap(), b"MRN-0042 glucose 5.4");
        let mut bad = blob.clone();
        bad[GCM_IV_SIZE] ^= 1;
        assert_eq!(decrypt_aes256_gcm(&key, &bad, b"hdr"), Err(CryptoError::AuthenticationTagMismatch));
        assert_eq!(decrypt_aes256_gcm(&key, &blob, b"other"), Err(CryptoError::AuthenticationTagMismatch));
        let again = encrypt_aes256_gcm(&key, b"MRN-0042 glucose 5.4", b"hdr").unwrap();
        assert_ne!(&blob[..GCM_IV_SIZE], &again[..GCM_IV_SIZE], "GCM nonce reused");
    }
}

mod audit_persist_real_tests {
    use crate::kernel::audit::{self, AuditAction, AuditResult};
    use crate::kernel::fs;

    fn records(chain: &[u8]) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut off = 0;
        while off + 2 <= chain.len() {
            let len = u16::from_le_bytes([chain[off], chain[off + 1]]) as usize;
            out.push(chain[off + 2..off + 2 + len].to_vec());
            off += 2 + len;
        }
        out
    }

    #[test]
    fn flush_pending_appends_the_serialised_entry() {
        let _fs = fs::serial();
        fs::reset();
        audit::init_persist();
        // Other tests log concurrently into the 32-slot pending queue; retry
        // so a transient overflow cannot fake a failure.
        for _attempt in 0..5 {
            audit::flush_pending(64);
            audit::audit_log(9, AuditAction::DataWrite, "ci_persist_probe", AuditResult::Success, 0xABCD);
            let entry = (0..64)
                .filter_map(|i| audit::AUDIT_LOG.get(i))
                .find(|e| e.resource == "ci_persist_probe")
                .expect("probe entry in the in-memory ring");
            let mut expect = [0u8; audit::MAX_AUDIT_ENTRY_BYTES];
            let n = entry.serialize_for_chain(&mut expect);
            audit::flush_pending(64);
            let chain = fs::get("/var/log/audit.chain").expect("chain file written");
            if records(&chain).iter().any(|r| r[..] == expect[..n]) {
                return;
            }
        }
        panic!("ci_persist_probe never reached /var/log/audit.chain");
    }

    #[test]
    fn failed_append_is_counted_as_a_visible_gap() {
        let _fs = fs::serial();
        fs::reset();
        audit::init_persist();
        audit::flush_pending(64);
        let before = audit::persist_dropped_count();
        fs::set_append_failure(true);
        audit::audit_log(9, AuditAction::DataWrite, "ci_persist_gap_probe", AuditResult::Success, 1);
        audit::flush_pending(64);
        fs::set_append_failure(false);
        assert!(audit::persist_dropped_count() > before, "a failed append must be counted, not hidden");
    }
}
```

- [ ] **Step 2: Run and watch it fail**

Run: `cargo test --locked --target host-tuple --test real_modules`
Expected: compile error `couldn't read tests/support/audit_shim.rs`.

- [ ] **Step 3: Implement the in-memory FS shim**

Create `tests/support/fs_mem.rs`:
```rust
//! In-memory stand-in for `crate::kernel::fs` (C-AUDITSHIM support file).
//!
//! CI gap plan Task 8, 2026-09-29.  Implements exactly the path-level subset
//! the mounted REAL modules call — audit.rs persistence (create_dir_path,
//! read_file_path, stat_path, resolve_path, delete_path, create_file_path,
//! rename_path, append_file_path) and tls.rs pin manifests (read_file_path,
//! FsError::NotFound) — with the signatures of src/kernel/fs.rs:3001-3269,
//! plus fault injection.  EFS2 itself is tested against the real fs.rs in
//! tests/kernel_unit_tests.rs.
use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum FsError {
    NotInitialized,
    AlreadyExists,
    NotFound,
    BufferTooSmall,
    Corrupted,
    NoBlockSpace,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum NodeType {
    File,
    Directory,
}

struct State {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeMap<String, ()>,
    read_error: Option<FsError>,
    append_fails: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    files: BTreeMap::new(),
    dirs: BTreeMap::new(),
    read_error: None,
    append_fails: false,
});
static SERIAL: Mutex<()> = Mutex::new(());

fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Hold for the whole test when it depends on FS contents.
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}
pub fn reset() {
    let mut s = state();
    s.files.clear();
    s.dirs.clear();
    s.read_error = None;
    s.append_fails = false;
}
pub fn put(path: &str, data: &[u8]) {
    state().files.insert(path.to_string(), data.to_vec());
}
pub fn get(path: &str) -> Option<Vec<u8>> {
    state().files.get(path).cloned()
}
pub fn set_read_error(err: Option<FsError>) {
    state().read_error = err;
}
pub fn set_append_failure(fail: bool) {
    state().append_fails = fail;
}

pub fn resolve_path(path: &str) -> Result<Option<u16>, FsError> {
    let s = state();
    Ok(if s.files.contains_key(path) {
        Some(1)
    } else if s.dirs.contains_key(path) {
        Some(2)
    } else {
        None
    })
}
pub fn stat_path(path: &str) -> Result<(NodeType, u64), FsError> {
    let s = state();
    if let Some(d) = s.files.get(path) {
        return Ok((NodeType::File, d.len() as u64));
    }
    if s.dirs.contains_key(path) {
        return Ok((NodeType::Directory, 0));
    }
    Err(FsError::NotFound)
}
pub fn create_dir_path(path: &str) -> Result<u16, FsError> {
    let mut s = state();
    if s.dirs.insert(path.to_string(), ()).is_some() {
        return Err(FsError::AlreadyExists);
    }
    Ok(2)
}
pub fn create_file_path(path: &str, data: &[u8]) -> Result<u16, FsError> {
    let mut s = state();
    if s.files.contains_key(path) {
        return Err(FsError::AlreadyExists);
    }
    s.files.insert(path.to_string(), data.to_vec());
    Ok(1)
}
pub fn append_file_path(path: &str, data: &[u8]) -> Result<(), FsError> {
    let mut s = state();
    if s.append_fails {
        return Err(FsError::NoBlockSpace);
    }
    match s.files.get_mut(path) {
        Some(f) => {
            f.extend_from_slice(data);
            Ok(())
        }
        None => Err(FsError::NotFound),
    }
}
pub fn read_file_path(path: &str, out: &mut [u8]) -> Result<usize, FsError> {
    let s = state();
    if let Some(e) = s.read_error {
        return Err(e);
    }
    let d = s.files.get(path).ok_or(FsError::NotFound)?;
    if d.len() > out.len() {
        return Err(FsError::BufferTooSmall);
    }
    out[..d.len()].copy_from_slice(d);
    Ok(d.len())
}
pub fn rename_path(old: &str, new: &str) -> Result<(), FsError> {
    let mut s = state();
    let d = s.files.remove(old).ok_or(FsError::NotFound)?;
    s.files.insert(new.to_string(), d);
    Ok(())
}
pub fn delete_path(path: &str) -> Result<(), FsError> {
    state().files.remove(path).map(|_| ()).ok_or(FsError::NotFound)
}
```

- [ ] **Step 4: Implement the recording audit shim**

Create `tests/support/audit_shim.rs`:
```rust
//! C-AUDITSHIM — recording audit shim for host test crates.
//! Owner: CI workstream (docs/superpowers/plans/2026-09-29-gap-ci-truth.md, Task 8).
//!
//! Mount as `crate::kernel::audit`.  It re-exports the REAL
//! src/kernel/audit.rs (hash chain, AuditAction/AuditResult, `audit_log`
//! signature) so it can never drift from the kernel the way the stub in
//! tests/kernel_unit_tests.rs did (`audit_log(_tick: u64, …)` vs the
//! kernel's `user_id: u32`; testing-ci-release-06).  The helpers read the
//! global AUDIT_LOG ring so a test asserts that a security path emitted (or
//! did not emit) its row — UCF LOG-001, HIPAA §164.312(b).
//!
//! The mounting crate must provide `crate::kernel::crypto::sha256` (mount the
//! real crypto.rs) and `crate::kernel::fs` (tests/support/fs_mem.rs).
#[allow(dead_code)]
#[path = "../../src/kernel/audit.rs"]
mod real;
pub use real::*;

use std::sync::{Mutex, MutexGuard};

static SERIAL: Mutex<()> = Mutex::new(());

/// One audit row reduced to comparable values (`action`/`result` are the
/// kernel's `as_str()` spellings, e.g. "CONFIG_CHANGE", "DENIED").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub user_id: u32,
    pub action: &'static str,
    pub resource: &'static str,
    pub result: &'static str,
    pub data_hash: u32,
}

/// For tests that assert the ABSENCE of rows and must exclude concurrent writers.
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Current write position of the global ring.
pub fn mark() -> usize {
    let n = AUDIT_LOG.count();
    assert!(
        n + 256 < MAX_AUDIT_ENTRIES,
        "audit shim: global ring nearly saturated ({n} of {MAX_AUDIT_ENTRIES}); split the test binary"
    );
    n
}

/// Rows appended since `mark`, oldest first.  Re-reads until no writer raced
/// the snapshot, so concurrent tests cannot shift indices under us.
pub fn records_since(mark: usize) -> Vec<Recorded> {
    loop {
        let before = AUDIT_LOG.count();
        let n = before.saturating_sub(mark);
        let mut rows = Vec::with_capacity(n);
        for i in (0..n).rev() {
            if let Some(e) = AUDIT_LOG.get(i) {
                rows.push(Recorded {
                    user_id: e.user_id,
                    action: e.action.as_str(),
                    resource: e.resource,
                    result: e.result.as_str(),
                    data_hash: e.data_hash,
                });
            }
        }
        if AUDIT_LOG.count() == before {
            return rows;
        }
    }
}

/// Most recent row matching (action, resource, result) since `since`; panics
/// with the full row list otherwise.
pub fn assert_logged(since: usize, action: &str, resource: &str, result: &str) -> Recorded {
    let rows = records_since(since);
    rows.iter()
        .rev()
        .find(|r| r.action == action && r.resource == resource && r.result == result)
        .cloned()
        .unwrap_or_else(|| panic!("no audit row {action}/{resource}/{result} since {since}; rows: {rows:#?}"))
}

pub fn assert_not_logged(since: usize, resource: &str) {
    let rows = records_since(since);
    assert!(
        rows.iter().all(|r| r.resource != resource),
        "unexpected audit row for {resource}: {rows:#?}"
    );
}
```

- [ ] **Step 5: Run the crate — 16 crypto + 4 audit inline tests revive**

Run: `cargo test --locked --target host-tuple --test real_modules`
Expected: `test result: ok. 29 passed; 0 failed` (3 shim + 4 crypto KAT + 2 persist + 16 revived `kernel_crypto::tests::*` + 4 revived `kernel_audit::real::tests::*`). A revived inline test that fails is a real finding: fix the test only if it contradicts the documented behaviour; if the kernel code is wrong and the fix is ≤ 20 lines, fix it here with a dated comment; otherwise mark it `#[ignore = "<finding>, owner <WORKSTREAM>"]` and list it in Handoffs.
Run: `cargo test --locked --target host-tuple --test real_modules -- --list | grep -c 'kernel_crypto::tests::'` → Expected: `16`.

- [ ] **Step 6: Commit**

```bash
git add tests/real_modules.rs tests/support/audit_shim.rs tests/support/fs_mem.rs
git add -p Cargo.toml
git commit -m "test: mount the real crypto.rs/audit.rs behind a recording audit shim

New host crate tests/real_modules.rs mounts the REAL crypto.rs, audit.rs and
security.rs (no replicas). C-AUDITSHIM re-exports the real audit.rs and adds
mark/records_since/assert_logged so tests prove security paths emit their
audit rows; fs_mem provides the fs path API with fault injection. Revives the
16 crypto and 4 audit inline tests that had never compiled and adds FIPS 180-4,
RFC 4231, CRC-32 and AES-GCM tamper checks plus audit persistence tests.

Refs: testing-ci-release-01, testing-ci-release-02, testing-ci-release-06, security-crypto-trust-13, audit-logging-observability-11

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 9: Mount keystore, key_hierarchy, auth/*, rng/health (+ zero-dependency modules); stop compiling audit out under test; delete four replicas

Closes the remaining keystore/auth/rng-health/vision/compliance part of testing-ci-release-02 and the replica part of testing-ci-release-06.

**Files:**
- Modify: `tests/real_modules.rs` (mounts + shims + tests)
- Modify: `src/kernel/keystore.rs:54-55,294,315,326-333` and its `mod tests`
- Modify: `src/kernel/rng/health.rs:34-35,222,248-251`
- Modify: `src/kernel/auth/step_up.rs:605-618` and its `mod tests`
- Modify: `src/kernel/auth/session.rs:975`, `src/kernel/audit.rs:677-681` (comments only)
- Modify: `tests/kernel_unit_tests.rs:6560-7593` (delete `session_timeout_tests`, `rng_health_monitor_tests`, `audit_hash_chain_tests`, `mfa_totp_tests`)

**Interfaces:**
- Produces: `#[cfg(test)] pub fn keystore::test_serial() -> std::sync::MutexGuard<'static, ()>` and `#[cfg(test)] pub fn step_up::test_serial() -> …` (test-only serialisation of module globals).
- Consumes: C-AUDITSHIM (Task 8).

- [ ] **Step 1: Write the failing audit-emission tests**

Append to `tests/real_modules.rs`:
```rust
mod keystore_audit_tests {
    use crate::kernel::{audit, keystore};

    #[test]
    fn keystore_wrap_unwrap_emit_audit_rows() {
        let _s = keystore::test_serial();
        keystore::reset_for_tests();
        keystore::register_default_software_backend();
        let since = audit::mark();
        let blob = keystore::wrap(0x00C1_0001, &[0x42u8; 32]).expect("wrap");
        let plain = keystore::unwrap(0x00C1_0001, &blob).expect("unwrap");
        assert_eq!(plain.as_slice(), &[0x42u8; 32][..]);
        let w = audit::assert_logged(since, "CONFIG_CHANGE", "keystore_wrap", "SUCCESS");
        assert_eq!(w.data_hash, 0x00C1_0001);
        let u = audit::assert_logged(since, "DATA_READ", "keystore_unwrap", "SUCCESS");
        assert_eq!(u.data_hash, 0x00C1_0001);
    }
}

mod rng_health_audit_tests {
    use crate::kernel::audit;
    use crate::kernel::rng::health::{HealthMonitor, HealthState};

    #[test]
    fn rct_trip_emits_failure_row_with_tripped_code() {
        let m = HealthMonitor::new();
        let since = audit::mark();
        for _ in 0..50 {
            m.feed(0xEE);
        }
        assert_eq!(m.state(), HealthState::Tripped);
        let row = audit::assert_logged(since, "CONFIG_CHANGE", "rng_health", "FAILURE");
        assert_eq!(row.data_hash, 2, "data_hash carries HealthState::Tripped (2)");
    }
}
```
Add mounts after `mod kernel_security;`:
```rust
#[path = "../src/kernel/keystore.rs"]
mod kernel_keystore;
#[path = "../src/kernel/key_hierarchy.rs"]
mod kernel_key_hierarchy;
#[path = "../src/kernel/auth/mod.rs"]
mod kernel_auth;
#[path = "../src/kernel/rng/health.rs"]
mod kernel_rng_health;
#[path = "../src/kernel/vision_preprocess.rs"]
mod kernel_vision_preprocess;
#[path = "../src/kernel/compliance/mod.rs"]
mod kernel_compliance;
```
Inside `mod kernel { … }` add:
```rust
    pub mod keystore {
        pub use super::super::kernel_keystore::*;
    }
    pub mod key_hierarchy {
        pub use super::super::kernel_key_hierarchy::*;
    }
    pub mod auth {
        pub use super::super::kernel_auth::*;
    }
    /// Provisioned-seed branding (the production `provisioned-hmac` posture):
    /// key_hierarchy then derives a stable root key exactly as a provisioned
    /// image does.  Values are CI-only.
    pub mod branding {
        pub const FS_KEY_PROVISIONING_SEED: Option<&[u8]> = Some(&[0x5A; 32]);
        pub const DEVICE_ID: &str = "ci-host-device";
        pub const SERIAL_NUMBER: &str = "CI-0001";
        pub const MANUFACTURER: &str = "NexusAI CI";
        pub const MODEL: &str = "host-test";
    }
```
and inside the existing `pub mod rng { … }` add:
```rust
        pub mod health {
            pub use super::super::super::kernel_rng_health::*;
        }
```
Run: `cargo test --locked --target host-tuple --test real_modules keystore_audit rng_health_audit`
Expected: compile error `cannot find function test_serial in module keystore`.

- [ ] **Step 2: Make audit live under test and serialise module globals**

`src/kernel/keystore.rs`: delete the `#[cfg(not(test))]` line above `use crate::kernel::audit::{audit_log, AuditAction, AuditResult};` and the two `#[cfg(not(test))]` lines above the `audit_log(` calls in `wrap` and `unwrap`; above the `use` add `// Audit is live under cfg(test) too (2026-09-29, CI gap plan Task 9): tests/real_modules.rs asserts the wrap/unwrap rows (UCF LOG-001).` After `pub fn reset_for_tests()` add:
```rust
/// Serialises host tests that touch the global backend registration
/// (BACKEND / BACKEND_REGISTERED / KEYSTORE_LOCKED).  cfg(test) only — never
/// in the kernel image.  2026-09-29 (CI gap plan Task 9): these inline tests
/// had never run and race under libtest's parallel threads.
#[cfg(test)]
pub fn test_serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}
```
`src/kernel/auth/step_up.rs`: after `pub fn reset_for_tests()` add the same `test_serial` function with the comment naming `TABLE`/`GRANTS`.
Insert the guard as the first statement of every inline test in both files:
```bash
python3 - <<'PY'
import re
from pathlib import Path
for path in ("src/kernel/keystore.rs", "src/kernel/auth/step_up.rs"):
    p = Path(path)
    lines = p.read_text().split("\n")
    start = next(i for i, l in enumerate(lines) if l.startswith("mod tests {"))
    out, n = lines[: start + 1], 0
    for i in range(start + 1, len(lines)):
        out.append(lines[i])
        if re.match(r"^    fn [a-z0-9_]+\(\) \{$", lines[i]) and lines[i - 1].strip() == "#[test]":
            out.append("        let _s = test_serial();")
            n += 1
    p.write_text("\n".join(out))
    print(path, n)
PY
```
Expected output: `src/kernel/keystore.rs 6` and `src/kernel/auth/step_up.rs 10`. (If `mod tests {` is preceded by `#[cfg(test)]` the match still holds; if a count differs, open the file and add the guard to the missed `#[test]` fns by hand.)
`src/kernel/rng/health.rs`: delete the `#[cfg(not(test))]` above `use crate::kernel::audit::{AuditAction, AuditResult, AUDIT_LOG};` and the `#[cfg(not(test))]` above the `{ let resource … AUDIT_LOG.log(…) }` block in `transition_to`; replace the test-section banner comment ("Tests (documentation-only on bare-metal — the host-runnable equivalents in tests/kernel_unit_tests.rs …)") with `// Tests — executed on the host by tests/real_modules.rs (CI gap plan Task 9, 2026-09-29).`
`src/kernel/auth/session.rs:975` and `src/kernel/audit.rs:677-681`: replace the "host-runnable counterparts live in tests/kernel_unit_tests.rs::…" comments with `// Executed on the host by tests/real_modules.rs (CI gap plan Tasks 8-9, 2026-09-29).`

- [ ] **Step 3: Delete the four replica suites**

Their assertions are covered by the revived real tests: session (`session_valid_until_idle_expiry`, `touch_refreshes_idle_window`, `absolute_timeout_caps_touches`), rng health (`rct_trips_on_long_repeat`, `apt_trips_on_heavy_bias`, `reset_clears_state`), mfa (identical five names), audit chain (`empty_log_chain_ok`, `single_entry_chain_ok`, `hundred_entry_chain_ok`, `tamper_breaks_chain`, plus Task 8's persistence tests). The replica's `cross_boot_seed_links_chain` has no real counterpart yet — it needs a test-only SEED reset in audit.rs and is handed to AUDIT (Handoffs).
```bash
python3 - <<'PY'
from pathlib import Path
p = Path("tests/kernel_unit_tests.rs")
lines = p.read_text().split("\n")
def drop(lines, name):
    start = lines.index(f"mod {name} {{")
    end = next(i for i in range(start + 1, len(lines)) if lines[i] == "}")
    while end + 1 < len(lines) and lines[end + 1] == "":
        end += 1
    return lines[:start] + lines[end + 1:]
for name in ("session_timeout_tests", "rng_health_monitor_tests", "audit_hash_chain_tests", "mfa_totp_tests"):
    lines = drop(lines, name)
text = "\n".join(lines)
old = ("// carry their own `#[cfg(test)]` blocks for documentation, but those cannot\n"
       "// run because the binary uses `[[bin]]`-only structure (per MEMORY.md).  The\n"
       "// tests below re-implement the relevant pure logic locally so they execute on\n"
       "// `cargo test --target aarch64-apple-darwin`.\n")
new = ("// carry their own `#[cfg(test)]` blocks; since 2026-09-29 those execute against\n"
       "// the REAL sources in tests/real_modules.rs (CI gap plan Tasks 8-9), and the\n"
       "// local re-implementations that used to live here were deleted.\n")
assert text.count(old) == 1
p.write_text(text.replace(old, new))
PY
grep -n 'mod session_timeout_tests\|mod rng_health_monitor_tests\|mod audit_hash_chain_tests\|mod mfa_totp_tests' tests/kernel_unit_tests.rs
```
Expected: the `grep` prints nothing.

- [ ] **Step 4: Run, then stress the revived tests for races (Review Focus 2)**

Run: `cargo test --locked --target host-tuple --test real_modules`
Expected: `test result: ok. 78 passed; 0 failed` (29 from Task 8 + keystore 6 + auth/session 15 + auth/step_up 10 + auth/mfa 5 + rng/health 5 + vision_preprocess 4 + compliance 2 + 2 new). Apply Task 8 Step 5's rule to any revived test that fails.
Run: `for i in $(seq 20); do cargo test --locked --target host-tuple --test real_modules -q -- --test-threads=8 || { echo "FLAKE on run $i"; break; }; done`
Expected: no `FLAKE` line.
Run: `cargo test --locked --target host-tuple --test kernel_unit_tests` → Expected: `test result: ok.` (the replica removal breaks nothing).

- [ ] **Step 5: Commit**

```bash
git add tests/real_modules.rs src/kernel/keystore.rs src/kernel/rng/health.rs src/kernel/auth/step_up.rs src/kernel/auth/session.rs src/kernel/audit.rs
git add -p tests/kernel_unit_tests.rs
git commit -m "test: run keystore, auth, rng-health tests against the real modules

Mounts the real keystore.rs, key_hierarchy.rs, auth/*, rng/health.rs,
vision_preprocess.rs and compliance/ in tests/real_modules.rs, reviving 47
inline tests that had never run. keystore and rng/health no longer compile
their audit rows out under cfg(test); new tests assert those rows. Test-only
serial guards stop the revived tests racing on module globals. Deletes the
four local re-implementations in kernel_unit_tests.rs.

Refs: testing-ci-release-02, testing-ci-release-06, security-crypto-trust-13

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 10: Mount the real TLS server module (tls.rs) and assert its fail-closed, audited pin-manifest paths

Closes the tls.rs part of testing-ci-release-01 / security-crypto-trust-13 and the `tls.rs:281-308` audit stubs of testing-ci-release-06.

**Files:**
- Modify: `tests/real_modules.rs`
- Modify: `src/kernel/tls.rs:281-308` (delete the `#[cfg(test)]` no-op audit twins)

**Interfaces:**
- Consumes: C-AUDITSHIM, `fs_mem` fault injection, `crate::kernel::tls_pinfile::PIN_VERIFY_KEY_ID` (C-KEYROLES touch-point), `tls::{load_client_cert_pins_from_fs, client_cert_pinning_status, CLIENT_CERT_PIN_PATH}`.

- [ ] **Step 1: Write the failing test**

Append to `tests/real_modules.rs`:
```rust
mod tls_pin_real_tests {
    use crate::kernel::{audit, fs, security, tls, tls_pinfile};
    use ed25519_dalek::{Signer, SigningKey};
    use std::sync::atomic::Ordering;

    const SEED: [u8; 32] = [0x37; 32];

    /// Signed ZTPN/ZTRV envelope per src/kernel/tls_pinfile.rs wire format.
    fn signed_pin_file(magic: &[u8; 4], counter: u64, entries: &[[u8; 32]]) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(magic);
        body.push(1); // format_version
        body.extend_from_slice(&[0, 0, 0]);
        body.extend_from_slice(&counter.to_le_bytes());
        body.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        for e in entries {
            body.extend_from_slice(e);
        }
        let sig = SigningKey::from_bytes(&SEED).sign(&body);
        body.extend_from_slice(&sig.to_bytes());
        body
    }

    #[test]
    fn client_pin_manifest_paths_are_fail_closed_and_audited() {
        let _fs = fs::serial();
        fs::reset();
        assert!(security::provision_trusted_key(
            tls_pinfile::PIN_VERIFY_KEY_ID,
            security::KeyAlgorithm::Ed25519,
            &SEED
        ));

        // 1. Missing manifest: fail closed (strict, empty) + DENIED row, code 1.
        let since = audit::mark();
        assert_eq!(tls::load_client_cert_pins_from_fs(), Err("pin manifest missing"));
        assert_eq!(tls::client_cert_pinning_status(), (true, 0));
        let row = audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "DENIED");
        assert_eq!(row.data_hash, 1);

        // 2. FS I/O error: fail closed + DENIED, code 2.
        fs::set_read_error(Some(fs::FsError::Corrupted));
        let since = audit::mark();
        assert_eq!(tls::load_client_cert_pins_from_fs(), Err("pin manifest io error"));
        assert_eq!(audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "DENIED").data_hash, 2);
        fs::set_read_error(None);

        // 3. Valid signed manifest: loaded, strict, SUCCESS row encodes counter|count<<16.
        let counter = tls_pinfile::LAST_PIN_COUNTER.load(Ordering::Acquire) + 1;
        fs::put(tls::CLIENT_CERT_PIN_PATH, &signed_pin_file(b"ZTPN", counter, &[[0xAB; 32]]));
        let since = audit::mark();
        assert_eq!(tls::load_client_cert_pins_from_fs(), Ok(1));
        assert_eq!(tls::client_cert_pinning_status(), (true, 1));
        let row = audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "SUCCESS");
        assert_eq!(row.data_hash, ((counter as u32) & 0xFFFF) | (1 << 16));

        // 4. Replaying the same manifest is a rollback: fail closed + DENIED.
        let since = audit::mark();
        assert_eq!(tls::load_client_cert_pins_from_fs(), Err("pin manifest rollback"));
        assert_eq!(tls::client_cert_pinning_status(), (true, 0));
        audit::assert_logged(since, "CONFIG_CHANGE", "client_pin_manifest", "DENIED");
    }
}
```
Add mounts after `mod kernel_compliance;`:
```rust
#[path = "../src/kernel/tls.rs"]
mod kernel_tls;
#[path = "../src/kernel/ssh_crypto.rs"]
mod kernel_ssh_crypto;
#[path = "../src/kernel/tls_pinfile.rs"]
mod kernel_tls_pinfile;
#[path = "../src/kernel/tls_cv_verify.rs"]
mod kernel_tls_cv_verify;
#[path = "../src/kernel/x509_spki.rs"]
mod kernel_x509_spki;
```
and inside `mod kernel { … }`:
```rust
    pub mod tls {
        pub use super::super::kernel_tls::*;
    }
    pub mod ssh_crypto {
        pub use super::super::kernel_ssh_crypto::*;
    }
    pub mod tls_pinfile {
        pub use super::super::kernel_tls_pinfile::*;
    }
    pub mod tls_cv_verify {
        pub use super::super::kernel_tls_cv_verify::*;
    }
    pub mod x509_spki {
        pub use super::super::kernel_x509_spki::*;
    }
    /// miot device-certificate channel stand-in: no rotated certificate, so
    /// tls.rs uses its fallback path (signatures from src/kernel/miot.rs:618-682).
    pub mod miot {
        pub fn get_active_cert_pem() -> Option<&'static [u8]> {
            None
        }
        pub fn pem_to_der(_pem: &[u8]) -> Option<alloc::vec::Vec<u8>> {
            None
        }
        pub fn clear_cert_reload_flag() {}
    }
```
Run: `cargo test --locked --target host-tuple --test real_modules tls_pin_real`
Expected: FAIL — `no audit row CONFIG_CHANGE/client_pin_manifest/DENIED` (tls.rs compiles its audit helpers to no-ops under `cfg(test)`).

- [ ] **Step 2: Remove the test-only no-op audit twins in tls.rs**

In `src/kernel/tls.rs` delete the two `#[cfg(not(test))]` attributes on `fn audit_pin_failure` / `fn audit_pin_success` and delete the two `#[cfg(test)] fn audit_pin_…(…) {}` no-op functions; above `fn audit_pin_failure` add `// Audit is live under cfg(test) too (2026-09-29, CI gap plan Task 10): tests/real_modules.rs asserts these rows; the previous cfg(test) no-ops hid every pin-manifest audit regression (testing-ci-release-06).`

- [ ] **Step 3: Run**

Run: `cargo test --locked --target host-tuple --test real_modules`
Expected: `test result: ok. 79 passed; 0 failed`.
Run: `cargo build --locked --target aarch64-unknown-none` → Expected: `Finished` (kernel unchanged except removed test-only code).

- [ ] **Step 4: Commit**

```bash
git add tests/real_modules.rs src/kernel/tls.rs
git commit -m "test: mount the real TLS server module; assert fail-closed pin audits

tls.rs compiled its pin-manifest audit helpers to no-ops under cfg(test), so
no test could notice a dropped HIPAA audit row. The real tls.rs (with the
real ssh_crypto, tls_pinfile, tls_cv_verify and x509_spki) now runs in
tests/real_modules.rs; one test walks missing, I/O-error, valid-signed and
replayed manifests and asserts strict mode, counts and each audit row.

Refs: testing-ci-release-01, testing-ci-release-06, security-crypto-trust-13

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 11: Mount the real heap and frame allocators; fix the freed-bytes over-count they expose

Closes the allocator/frame_allocator part of core-kernel-13 and testing-ci-release-01.

**Files:**
- Modify: `tests/real_modules.rs`
- Modify: `src/kernel/allocator.rs:492-555` (`dealloc` accounting), `:631` (`#[global_allocator]`)

**Interfaces:**
- Consumes: `LinkedListAllocator::{new, init_with_range, set_quiet_oom, stats, bytes_in_use}`, `<LinkedListAllocator as GlobalAlloc>::{alloc, dealloc}`, `FrameAllocator::{new, init, alloc_frame, free_frame, stats}`.
- Produces (shims in `tests/real_modules.rs`): `crate::arch::aarch64::{save_and_disable_interrupts() -> u64, restore_daif(u64)}`; `crate::kernel::memory::{PAGE_SIZE_4K, MemoryRange, heap_range(), frame_allocator_range(), set_frame_range(usize, usize), serial()}`.

- [ ] **Step 1: Write the failing tests**

Add mounts after `mod kernel_x509_spki;`:
```rust
#[path = "../src/kernel/allocator.rs"]
mod kernel_allocator;
#[path = "../src/kernel/frame_allocator.rs"]
mod kernel_frame_allocator;

/// Host stand-ins for the two DAIF helpers the allocators call around their
/// spin-locks (src/arch/aarch64.rs:96-138 is EL1 asm).
mod arch {
    pub mod aarch64 {
        pub fn save_and_disable_interrupts() -> u64 {
            0
        }
        pub fn restore_daif(_prior: u64) {}
    }
}
```
Inside `mod kernel { … }` add:
```rust
    pub mod allocator {
        pub use super::super::kernel_allocator::*;
    }
    pub mod frame_allocator {
        pub use super::super::kernel_frame_allocator::*;
    }
    /// Memory-map stand-in: only the items allocator.rs / frame_allocator.rs import.
    pub mod memory {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Mutex, MutexGuard};
        pub const PAGE_SIZE_4K: usize = 4096;
        #[derive(Copy, Clone, Debug)]
        pub struct MemoryRange {
            pub start: usize,
            pub end: usize,
        }
        static FRAME_START: AtomicUsize = AtomicUsize::new(0);
        static FRAME_END: AtomicUsize = AtomicUsize::new(0);
        static SERIAL: Mutex<()> = Mutex::new(());
        /// Only `LinkedListAllocator::init()` reads this; tests use init_with_range.
        pub fn heap_range() -> MemoryRange {
            MemoryRange { start: 0, end: 0 }
        }
        pub fn frame_allocator_range() -> MemoryRange {
            MemoryRange {
                start: FRAME_START.load(Ordering::Acquire),
                end: FRAME_END.load(Ordering::Acquire),
            }
        }
        pub fn set_frame_range(start: usize, end: usize) {
            FRAME_START.store(start, Ordering::Release);
            FRAME_END.store(end, Ordering::Release);
        }
        pub fn serial() -> MutexGuard<'static, ()> {
            SERIAL.lock().unwrap_or_else(|e| e.into_inner())
        }
    }
```
Append tests:
```rust
mod allocator_real_tests {
    use crate::kernel::allocator::LinkedListAllocator;
    use crate::kernel::audit;
    use core::alloc::{GlobalAlloc, Layout};

    fn heap(bytes: usize) -> LinkedListAllocator {
        let arena: &'static mut [u8] = Box::leak(vec![0u8; bytes + 64].into_boxed_slice());
        let start = (arena.as_ptr() as usize + 63) & !63;
        let a = LinkedListAllocator::new();
        a.init_with_range(start, start + bytes);
        a
    }
    unsafe fn ga_alloc(a: &LinkedListAllocator, size: usize) -> *mut u8 {
        unsafe { <LinkedListAllocator as GlobalAlloc>::alloc(a, Layout::from_size_align(size, 16).unwrap()) }
    }
    unsafe fn ga_free(a: &LinkedListAllocator, p: *mut u8, size: usize) {
        unsafe { <LinkedListAllocator as GlobalAlloc>::dealloc(a, p, Layout::from_size_align(size, 16).unwrap()) }
    }

    #[test]
    fn freeing_everything_returns_bytes_in_use_to_zero() {
        // p1 is freed AFTER its physical successor p2 → successor-merge path.
        let a = heap(64 * 1024);
        unsafe {
            let p1 = ga_alloc(&a, 64);
            let p2 = ga_alloc(&a, 64);
            assert_eq!(p2 as usize, p1 as usize + 64 + 16, "bump blocks are adjacent");
            ga_free(&a, p2, 64);
            ga_free(&a, p1, 64);
        }
        let st = a.stats();
        assert_eq!(st.bytes_freed, st.bytes_allocated, "successor merge must not double-count freed bytes");
        assert_eq!(a.bytes_in_use(), 0);
    }

    #[test]
    fn exact_fit_reuses_the_freed_block() {
        let a = heap(64 * 1024);
        unsafe {
            let x = ga_alloc(&a, 128);
            ga_free(&a, x, 128);
            assert_eq!(ga_alloc(&a, 128), x);
        }
    }

    #[test]
    fn large_free_block_is_split_and_its_tail_reused() {
        let a = heap(64 * 1024);
        unsafe {
            let big = ga_alloc(&a, 1024);
            let _pin = ga_alloc(&a, 16);
            ga_free(&a, big, 1024);
            let s1 = ga_alloc(&a, 64);
            assert_eq!(s1, big, "best fit takes the freed block");
            let s2 = ga_alloc(&a, 64);
            assert_eq!(s2 as usize, big as usize + 64 + 16, "remainder became a free block after its header");
        }
    }

    #[test]
    fn oom_returns_null_and_is_audited_once_per_allocator() {
        let a = heap(4096);
        let since = audit::mark();
        let size = 0x0013_3370usize; // unique → unique audit data_hash
        unsafe {
            assert!(ga_alloc(&a, size).is_null());
            assert!(ga_alloc(&a, size).is_null());
        }
        assert_eq!(a.stats().oom_count, 2);
        let rows: Vec<_> = audit::records_since(since)
            .into_iter()
            .filter(|r| r.resource == "memory_oom" && r.data_hash == size as u32)
            .collect();
        assert_eq!(rows.len(), 1, "OOM is audited exactly once: {rows:?}");
        assert_eq!(rows[0].result, "FAILURE");
        assert!(crate::uart_capture::contains("nexusai-allocator: OOM! size=1258352"));
    }

    #[test]
    fn quiet_model_heap_oom_is_counted_but_not_audited() {
        let a = heap(4096);
        a.set_quiet_oom(true);
        let since = audit::mark();
        unsafe {
            assert!(ga_alloc(&a, 0x0013_3378).is_null());
        }
        assert_eq!(a.stats().oom_count, 1);
        assert!(audit::records_since(since)
            .iter()
            .all(|r| !(r.resource == "memory_oom" && r.data_hash == 0x0013_3378)));
    }
}

mod frame_allocator_real_tests {
    use crate::kernel::audit;
    use crate::kernel::frame_allocator::FrameAllocator;
    use crate::kernel::memory;

    fn frames(n: usize) -> FrameAllocator {
        let _g = memory::serial();
        let arena: &'static mut [u8] = Box::leak(vec![0xEEu8; (n + 1) * 4096].into_boxed_slice());
        let start = (arena.as_ptr() as usize + 4095) & !4095;
        memory::set_frame_range(start, start + n * 4096);
        let fa = FrameAllocator::new();
        fa.init();
        fa
    }

    #[test]
    fn recycled_frame_is_first_out_aligned_and_zeroed() {
        let fa = frames(8);
        let f = fa.alloc_frame().expect("frame");
        assert_eq!(f % 4096, 0);
        unsafe {
            core::ptr::write_bytes(f as *mut u8, 0xAB, 4096);
            fa.free_frame(f);
        }
        let g = fa.alloc_frame().expect("recycled frame");
        assert_eq!(g, f, "free list hands the freed frame back first");
        let bytes = unsafe { core::slice::from_raw_parts(g as *const u8, 4096) };
        assert!(bytes.iter().all(|&b| b == 0), "recycled frame must be zeroed (cross-process leak)");
    }

    #[test]
    fn exhaustion_returns_none_and_audits_once() {
        let fa = frames(2);
        let since = audit::mark();
        assert!(fa.alloc_frame().is_some());
        assert!(fa.alloc_frame().is_some());
        assert!(fa.alloc_frame().is_none());
        assert!(fa.alloc_frame().is_none());
        let n = audit::records_since(since)
            .iter()
            .filter(|r| r.resource == "frame_oom" && r.data_hash == 1)
            .count();
        assert_eq!(n, 1, "frame OOM is audited once per allocator");
    }
}
```
Run: `cargo test --locked --target host-tuple --test real_modules allocator`
Expected: the test binary aborts at start-up with `memory allocation of … bytes failed`: the mounted allocator.rs declares `#[global_allocator] pub static GLOBAL_HEAP: DualHeap`, which replaces the test binary's allocator with an uninitialised heap. That is the first failure to fix.

- [ ] **Step 2: Scope the global allocator to the kernel image**

`src/kernel/allocator.rs:631` `#[global_allocator]` →
```rust
// Only the bare-metal image installs DualHeap as the global allocator
// (2026-09-29, CI gap plan Task 11): host builds — the never-executed host
// stub of the kernel bin and tests/real_modules.rs, which mounts this file —
// keep the system allocator so the real LinkedListAllocator can be tested.
#[cfg_attr(target_os = "none", global_allocator)]
```
Run: `cargo test --locked --target host-tuple --test real_modules allocator`
Expected: FAIL only in `freeing_everything_returns_bytes_in_use_to_zero`: `assertion left == right failed: successor merge must not double-count freed bytes  left: 208 right: 128`.

- [ ] **Step 3: Fix the accounting**

In `unsafe fn dealloc` of `impl GlobalAlloc for LinkedListAllocator`, directly after `let mut size = unsafe { *((addr - HDR) as *const usize) };` add
```rust
        // Bytes this call actually returns, captured BEFORE the successor
        // merge folds an already-free neighbour (and its header) into `size`.
        // Adding the merged size double-counted the neighbour — freeing two
        // adjacent 64-B blocks in reverse order recorded 208 B freed vs 128 B
        // allocated — so bytes_in_use / heap_pressure_percent under-reported
        // heap use and resource::admit_inputs over-estimated free heap
        // (2026-09-29, found by the first real-module test, CI gap plan Task 11).
        let freed_payload = size;
```
and change `self.bytes_freed.fetch_add(size as u64, Ordering::Relaxed);` to `self.bytes_freed.fetch_add(freed_payload as u64, Ordering::Relaxed);`.

- [ ] **Step 4: Run**

Run: `cargo test --locked --target host-tuple --test real_modules` → Expected: `test result: ok. 86 passed; 0 failed`.
Run: `cargo build --locked --target aarch64-unknown-none` → Expected: `Finished`.
Run: `make test-cli` → Expected: `test-cli: PASS` (kernel heap still the global allocator on target).

- [ ] **Step 5: Commit**

```bash
git add tests/real_modules.rs src/kernel/allocator.rs
git commit -m "fix(allocator): count freed bytes before the successor merge

Mounting the real LinkedListAllocator on the host (global_allocator is now
installed only on target_os = none) showed that dealloc added the merged
block size, double-counting an already-free neighbour: bytes_in_use and heap
pressure were under-reported and admission control over-estimated free heap.
Adds split/reuse/OOM-audit tests for the heap and frame allocators.

Refs: core-kernel-13, testing-ci-release-01

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 12: Split the SSH brute-force throttle into a pure, host-tested module

Closes the unit half of testing-ci-release-v04 (the QEMU half is Task 15).

**Files:**
- Create: `src/kernel/sshd_throttle.rs`
- Modify: `src/kernel/mod.rs:196` (register), `src/kernel/sshd.rs:16-19,74-81,123,127-148,220-306,532-533,674-713`
- Modify: `tests/kernel_unit_tests.rs` (append mount + tests), `tests/python/test_sshd_hardening_cli.py:11-12,44`
- Modify: `scripts/production-readiness-checks.sh:233-239` (marker path)

**Interfaces:**
- Produces (`crate::kernel::sshd_throttle`): `pub const AUTH_THROTTLE_SLOTS: usize = 16; AUTH_FAIL_WINDOW_SECS: u64 = 300; AUTH_LOCKOUT_SECS: u64 = 300; AUTH_MAX_FAILURES: u8 = 3`; `pub struct AuthThrottleEntry { pub used, pub ip, pub fail_count, pub window_start_sec, pub blocked_until_sec }`; `pub struct AuthThrottleSnapshot { pub ip: [u8;4], pub fail_count: u8, pub blocked_remaining_secs: u64 }`; `pub struct AuthThrottle` with `const fn new()`, `is_blocked(&mut self, [u8;4], u64) -> bool`, `record_success(&mut self, [u8;4], u64)`, `record_failure(&mut self, [u8;4], u64)`, `blocked_count(&self, u64) -> usize`, `clear(&mut self)`, `entries(&self) -> &[AuthThrottleEntry; AUTH_THROTTLE_SLOTS]`, `snapshot(&self, u64, &mut [AuthThrottleSnapshot]) -> usize`; `pub fn password_auth_enabled(password_len: usize, require_key: bool) -> bool`.

- [ ] **Step 1: Write the failing tests**

Append to `tests/kernel_unit_tests.rs`:
```rust
// ── SSH brute-force throttle (CI gap plan Task 12, testing-ci-release-v04) ──
// Previously "verified" only by grepping sshd.rs for `AUTH_MAX_FAILURES`.
#[allow(dead_code)]
#[path = "../src/kernel/sshd_throttle.rs"]
mod kernel_sshd_throttle;

mod sshd_throttle_tests {
    use super::kernel_sshd_throttle::*;

    const IP: [u8; 4] = [10, 0, 2, 2];

    #[test]
    fn third_failure_blocks_for_lockout_secs() {
        assert_eq!((AUTH_MAX_FAILURES, AUTH_LOCKOUT_SECS, AUTH_FAIL_WINDOW_SECS), (3, 300, 300));
        let mut t = AuthThrottle::new();
        assert!(!t.is_blocked(IP, 100));
        t.record_failure(IP, 100);
        t.record_failure(IP, 101);
        assert!(!t.is_blocked(IP, 102), "two failures must not block");
        t.record_failure(IP, 102);
        assert!(t.is_blocked(IP, 103));
        assert!(t.is_blocked(IP, 102 + AUTH_LOCKOUT_SECS - 1));
        assert!(!t.is_blocked(IP, 102 + AUTH_LOCKOUT_SECS), "lockout expires");
    }

    #[test]
    fn failures_outside_the_window_do_not_accumulate() {
        let mut t = AuthThrottle::new();
        t.record_failure(IP, 0);
        t.record_failure(IP, 1);
        t.record_failure(IP, 1 + AUTH_FAIL_WINDOW_SECS + 1);
        assert!(!t.is_blocked(IP, 1 + AUTH_FAIL_WINDOW_SECS + 2));
    }

    #[test]
    fn success_resets_the_failure_count() {
        let mut t = AuthThrottle::new();
        t.record_failure(IP, 10);
        t.record_failure(IP, 11);
        t.record_success(IP, 12);
        t.record_failure(IP, 13);
        assert!(!t.is_blocked(IP, 14));
    }

    #[test]
    fn blocked_count_only_counts_active_lockouts() {
        let mut t = AuthThrottle::new();
        for ip in [[10, 0, 0, 1], [10, 0, 0, 2]] {
            for s in 0..3 {
                t.record_failure(ip, 50 + s);
            }
        }
        assert_eq!(t.blocked_count(60), 2);
        assert_eq!(t.blocked_count(52 + AUTH_LOCKOUT_SECS), 0);
    }

    #[test]
    fn full_table_evicts_the_stalest_window() {
        let mut t = AuthThrottle::new();
        for i in 0..AUTH_THROTTLE_SLOTS as u8 {
            t.record_failure([192, 168, 1, i], 1 + u64::from(i));
        }
        t.record_failure([192, 168, 2, 1], 100);
        assert!(!t.entries().iter().any(|e| e.used && e.ip == [192, 168, 1, 0]));
        assert!(t.entries().iter().any(|e| e.used && e.ip == [192, 168, 2, 1]));
    }

    #[test]
    fn snapshot_lists_blocked_and_failing_entries_only() {
        let mut t = AuthThrottle::new();
        for s in 0..3 {
            t.record_failure(IP, 10 + s);
        }
        t.record_failure([10, 0, 0, 9], 10);
        t.record_success([10, 0, 0, 8], 10);
        let mut out = [AuthThrottleSnapshot { ip: [0; 4], fail_count: 0, blocked_remaining_secs: 0 }; AUTH_THROTTLE_SLOTS];
        let n = t.snapshot(20, &mut out);
        assert_eq!(n, 2);
        let blocked = out[..n].iter().find(|r| r.ip == IP).unwrap();
        assert_eq!(blocked.blocked_remaining_secs, 12 + AUTH_LOCKOUT_SECS - 20);
        assert!(out[..n].iter().any(|r| r.ip == [10, 0, 0, 9] && r.fail_count == 1));
    }

    #[test]
    fn password_auth_needs_a_password_and_no_key_policy() {
        assert!(!password_auth_enabled(0, false));
        assert!(!password_auth_enabled(6, true));
        assert!(password_auth_enabled(6, false));
    }
}
```
Run: `cargo test --locked --target host-tuple --test kernel_unit_tests sshd_throttle`
Expected: compile error `couldn't read …/src/kernel/sshd_throttle.rs`.

- [ ] **Step 2: Implement the pure module**

Create `src/kernel/sshd_throttle.rs`:
```rust
//! SSH authentication throttle — pure per-IP failure accounting.
//!
//! Split out of sshd.rs on 2026-09-29 (CI gap plan Task 12,
//! testing-ci-release-v04): SECURITY.md puts SSH brute force in scope, yet
//! the policy was "verified" only by grepping sshd.rs for its constants.  No
//! kernel dependencies — the caller passes `now_sec` — so
//! tests/kernel_unit_tests.rs mounts it directly.  Semantics are unchanged:
//! AUTH_MAX_FAILURES failures inside AUTH_FAIL_WINDOW_SECS block the source
//! IP for AUTH_LOCKOUT_SECS; a full table evicts the stalest window.
//! Controls: HIPAA §164.308(a)(5)(ii)(C), IEC 81001-5-1 §5.4.2, UCF AC-007.

pub const AUTH_THROTTLE_SLOTS: usize = 16;
pub const AUTH_FAIL_WINDOW_SECS: u64 = 300;
pub const AUTH_LOCKOUT_SECS: u64 = 300;
pub const AUTH_MAX_FAILURES: u8 = 3;

#[derive(Copy, Clone)]
pub struct AuthThrottleEntry {
    pub used: bool,
    pub ip: [u8; 4],
    pub fail_count: u8,
    pub window_start_sec: u64,
    pub blocked_until_sec: u64,
}

impl AuthThrottleEntry {
    pub const fn empty() -> Self {
        Self { used: false, ip: [0; 4], fail_count: 0, window_start_sec: 0, blocked_until_sec: 0 }
    }
}

/// Operator-visible row (`sshd throttle list`).
#[derive(Copy, Clone)]
pub struct AuthThrottleSnapshot {
    pub ip: [u8; 4],
    pub fail_count: u8,
    pub blocked_remaining_secs: u64,
}

#[derive(Copy, Clone)]
pub struct AuthThrottle {
    entries: [AuthThrottleEntry; AUTH_THROTTLE_SLOTS],
}

impl AuthThrottle {
    pub const fn new() -> Self {
        Self { entries: [AuthThrottleEntry::empty(); AUTH_THROTTLE_SLOTS] }
    }

    fn find_or_allocate(&mut self, ip: [u8; 4], now_sec: u64) -> &mut AuthThrottleEntry {
        if let Some(existing) = self.entries.iter().position(|e| e.used && e.ip == ip) {
            return &mut self.entries[existing];
        }
        let target = if let Some(free) = self.entries.iter().position(|e| !e.used) {
            free
        } else {
            // Evict the stalest entry by smallest window_start_sec.
            let mut oldest = 0usize;
            for i in 1..AUTH_THROTTLE_SLOTS {
                if self.entries[i].window_start_sec < self.entries[oldest].window_start_sec {
                    oldest = i;
                }
            }
            oldest
        };
        self.entries[target] = AuthThrottleEntry {
            used: true,
            ip,
            fail_count: 0,
            window_start_sec: now_sec,
            blocked_until_sec: 0,
        };
        &mut self.entries[target]
    }

    pub fn is_blocked(&mut self, ip: [u8; 4], now_sec: u64) -> bool {
        let entry = self.find_or_allocate(ip, now_sec);
        if entry.blocked_until_sec <= now_sec {
            entry.blocked_until_sec = 0;
        }
        entry.blocked_until_sec > now_sec
    }

    pub fn record_success(&mut self, ip: [u8; 4], now_sec: u64) {
        let entry = self.find_or_allocate(ip, now_sec);
        entry.fail_count = 0;
        entry.window_start_sec = now_sec;
        entry.blocked_until_sec = 0;
    }

    pub fn record_failure(&mut self, ip: [u8; 4], now_sec: u64) {
        let entry = self.find_or_allocate(ip, now_sec);
        if now_sec.saturating_sub(entry.window_start_sec) > AUTH_FAIL_WINDOW_SECS {
            entry.fail_count = 0;
            entry.window_start_sec = now_sec;
        }
        entry.fail_count = entry.fail_count.saturating_add(1);
        if entry.fail_count >= AUTH_MAX_FAILURES {
            entry.blocked_until_sec = now_sec.saturating_add(AUTH_LOCKOUT_SECS);
            entry.fail_count = 0;
            entry.window_start_sec = now_sec;
        }
    }

    pub fn blocked_count(&self, now_sec: u64) -> usize {
        self.entries.iter().filter(|e| e.used && e.blocked_until_sec > now_sec).count()
    }

    pub fn clear(&mut self) {
        self.entries = [AuthThrottleEntry::empty(); AUTH_THROTTLE_SLOTS];
    }

    pub fn entries(&self) -> &[AuthThrottleEntry; AUTH_THROTTLE_SLOTS] {
        &self.entries
    }

    /// Rows with failures or an active lockout, as `sshd throttle list` shows them.
    pub fn snapshot(&self, now_sec: u64, out: &mut [AuthThrottleSnapshot]) -> usize {
        let mut count = 0usize;
        for entry in self.entries.iter() {
            if !entry.used {
                continue;
            }
            let blocked_remaining_secs = entry.blocked_until_sec.saturating_sub(now_sec);
            if entry.fail_count == 0 && blocked_remaining_secs == 0 {
                continue;
            }
            if count >= out.len() {
                break;
            }
            out[count] = AuthThrottleSnapshot { ip: entry.ip, fail_count: entry.fail_count, blocked_remaining_secs };
            count += 1;
        }
        count
    }
}

/// Password auth is offered only with a configured password AND without the
/// key-required policy (SSH boots key-required; AGENTS.md).
pub fn password_auth_enabled(password_len: usize, require_key: bool) -> bool {
    password_len > 0 && !require_key
}
```
`src/kernel/mod.rs`: after `pub mod sshd;` add `pub mod sshd_throttle;`.

- [ ] **Step 3: Make sshd.rs use it**

In `src/kernel/sshd.rs`:
1. Replace the four constants `AUTH_THROTTLE_SLOTS`, `AUTH_FAIL_WINDOW_SECS`, `AUTH_LOCKOUT_SECS`, `AUTH_MAX_FAILURES` (lines 16-19) with `use crate::kernel::sshd_throttle::{AuthThrottle, AUTH_THROTTLE_SLOTS};`.
2. Replace the `pub struct AuthThrottleSnapshot { … }` definition (with its `#[derive]`) by `pub use crate::kernel::sshd_throttle::AuthThrottleSnapshot;` (cli.rs keeps using `kernel::sshd::AuthThrottleSnapshot`).
3. In `struct SshdState` change `auth_throttle: [AuthThrottleEntry; AUTH_THROTTLE_SLOTS],` to `auth_throttle: AuthThrottle,`; delete `struct AuthThrottleEntry` and its `impl`.
4. Replace `find_or_allocate_throttle_entry`, `is_ip_auth_blocked`, `record_auth_success`, `record_auth_failure`, `throttle_blocked_count` and `password_auth_enabled` (lines ~228-306) with:
```rust
// Throttle policy lives in sshd_throttle.rs (pure, host-tested; CI gap plan
// Task 12, 2026-09-29); these wrappers keep the call sites unchanged.
fn is_ip_auth_blocked(state: &mut SshdState, ip: [u8; 4], now_sec: u64) -> bool {
    state.auth_throttle.is_blocked(ip, now_sec)
}

fn record_auth_success(state: &mut SshdState, ip: [u8; 4], now_sec: u64) {
    state.auth_throttle.record_success(ip, now_sec);
}

fn record_auth_failure(state: &mut SshdState, ip: [u8; 4], now_sec: u64) {
    state.auth_throttle.record_failure(ip, now_sec);
}

fn throttle_blocked_count(state: &SshdState, now_sec: u64) -> usize {
    state.auth_throttle.blocked_count(now_sec)
}

fn password_auth_enabled(state: &SshdState) -> bool {
    crate::kernel::sshd_throttle::password_auth_enabled(
        state.password_len,
        ssh::policy_snapshot().require_key,
    )
}
```
5. In `init()` change `.write([AuthThrottleEntry::empty(); AUTH_THROTTLE_SLOTS]);` to `.write(AuthThrottle::new());`.
6. `clear_auth_throttle()` body line → `s.auth_throttle.clear();`.
7. `list_auth_throttle()` body after the `let Some(s) = sshd_opt() else { return 0; };` → `s.auth_throttle.snapshot(monotonic_seconds(), out)` (delete the old loop).

`tests/python/test_sshd_hardening_cli.py`: add `SSHD_THROTTLE_RS = ROOT / "src" / "kernel" / "sshd_throttle.rs"` below `CLI_RS`, read it in `main()` as `throttle_src = _read(SSHD_THROTTLE_RS)`, and replace the `"pub struct AuthThrottleSnapshot"` assertion with:
```python
    assert_contains(throttle_src, "pub struct AuthThrottleSnapshot", "throttle snapshot struct")
    assert_contains(sshd_src, "pub use crate::kernel::sshd_throttle::AuthThrottleSnapshot", "sshd re-exports snapshot")
```
`scripts/production-readiness-checks.sh`: in the two `has_literal "const AUTH_MAX_FAILURES: u8 = 3"` / `"const AUTH_LOCKOUT_SECS: u64 = 300"` checks change the file argument from `src/kernel/sshd.rs` to `src/kernel/sshd_throttle.rs` and the literals to `pub const AUTH_MAX_FAILURES: u8 = 3` / `pub const AUTH_LOCKOUT_SECS: u64 = 300` (Task 18 replaces them with executed evidence).

- [ ] **Step 4: Run**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests sshd_throttle` → Expected: `test result: ok. 7 passed`.
Run: `python3 tests/python/test_sshd_hardening_cli.py` → Expected: `PASS: test_sshd_hardening_cli`.
Run: `cargo build --locked --target aarch64-unknown-none && cargo build --locked --target aarch64-unknown-none --no-default-features` → Expected: both `Finished`.
Run: `make test-sshd` → Expected: `test-sshd: PASS`.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/sshd_throttle.rs src/kernel/sshd.rs src/kernel/mod.rs tests/python/test_sshd_hardening_cli.py
git add -p tests/kernel_unit_tests.rs scripts/production-readiness-checks.sh
git commit -m "refactor(sshd): move the brute-force throttle into a pure tested module

The per-IP lockout policy was only checked by grepping sshd.rs for its
constants. sshd_throttle.rs holds the unchanged logic without kernel
dependencies; seven host tests cover the 3-strikes lockout, window reset,
success reset, expiry, eviction, snapshot and the password/key policy.

Refs: testing-ci-release-v04

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 13: Honest coverage gate (src-only, reachable-src ratchet, per-file floors) and truthful UCF SDLC-006

Closes testing-ci-release-04 and the coverage half of testing-ci-release-12.

**Files:**
- Create: `tools/ci/coverage_gate.py`, `tools/ci/coverage_thresholds.json`, `tools/ci/coverage_baseline.json`, `tools/ci/tests/test_coverage_gate.py`
- Modify: `.github/workflows/ci.yml` (coverage job threshold step), `docs/compliance/UCF_CONTROLS.yaml` (SDLC-006) + generated views

**Interfaces:**
- Produces: `code_lines(path) -> int`, `src_rs_files(root) -> list[str]`, `normalise(filename, root, known: set[str]) -> str | None`, `load_cov(path, root, known) -> dict[str, tuple[int, int]]`, `evaluate(cov, all_src, root, thresholds, baseline) -> tuple[bool, list[str]]`, `main(argv) -> int`.

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_coverage_gate.py`:
```python
"""Tests for tools/ci/coverage_gate.py (CI gap plan Task 13)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import coverage_gate as cg  # noqa: E402

THRESH = {
    "min_instrumented_src_line_pct": 70,
    "per_file": {
        "src/kernel/crypto.rs": {"min_line_pct": 80, "enforce": True, "owner": "CI"},
        "src/kernel/audit.rs": {"min_line_pct": 80, "enforce": False, "owner": "AUDIT"},
    },
}


def _tree(root):
    files = {"src/a.rs": 10, "src/b.rs": 30, "src/kernel/crypto.rs": 10, "src/kernel/audit.rs": 10}
    for rel, n in files.items():
        path = os.path.join(root, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as fh:
            fh.write("// header comment\n\n" + "".join(f"let x{i} = {i};\n" for i in range(n)))


def _cov(root, entries):
    path = os.path.join(root, "coverage.json")
    files = [{"filename": f, "summary": {"lines": {"count": c, "covered": v}}} for f, c, v in entries]
    with open(path, "w") as fh:
        json.dump({"data": [{"files": files, "totals": {"lines": {"percent": 99.0}}}]}, fh)
    return path


class CoverageGateTests(unittest.TestCase):
    def test_excludes_non_src_files_and_normalises_absolute_paths(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            path = _cov(root, [
                (os.path.join(root, "src/a.rs"), 10, 8),
                ("/home/runner/work/OS/OS/src/kernel/crypto.rs", 10, 9),
                (os.path.join(root, "tests/real_modules.rs"), 100, 100),
                ("/home/runner/.cargo/registry/src/idx/sha2-0.10.8/src/lib.rs", 50, 50),
            ])
            known = set(cg.src_rs_files(root))
            cov = cg.load_cov(path, root, known)
            self.assertEqual(cov, {"src/a.rs": (10, 8), "src/kernel/crypto.rs": (10, 9)})

    def test_reachable_ratio_uses_all_src_files(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 8), "src/kernel/crypto.rs": (10, 9)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertTrue(ok, lines)
            text = "\n".join(lines)
            self.assertIn("2/4 src files instrumented = 33.3% of src code lines", text)
            self.assertIn("line coverage over instrumented src = 85.0%", text)
            self.assertIn("WARN: src/kernel/audit.rs 0.0% < 80%", text)

    def test_enforced_per_file_floor_fails(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 10), "src/kernel/crypto.rs": (10, 7)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertFalse(ok)
            self.assertIn("FAIL: src/kernel/crypto.rs 70.0% < 80%", "\n".join(lines))

    def test_reachable_ratchet_fails_when_a_mount_disappears(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 10), "src/kernel/crypto.rs": (10, 10)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {"reachable_src_code_line_pct": 50.0})
            self.assertFalse(ok)
            self.assertIn("FAIL: reachable src", "\n".join(lines))

    def test_instrumented_floor(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            cov = {"src/a.rs": (10, 4), "src/kernel/crypto.rs": (10, 9)}
            ok, lines = cg.evaluate(cov, cg.src_rs_files(root), root, THRESH, {})
            self.assertFalse(ok)
            self.assertIn("FAIL: instrumented src line coverage 65.0% < 70%", "\n".join(lines))


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_coverage_gate.py -v` → Expected: `ModuleNotFoundError: No module named 'coverage_gate'`.

- [ ] **Step 2: Implement**

Create `tools/ci/coverage_gate.py`:
```python
#!/usr/bin/env python3
"""Honest coverage gate (CI gap plan Task 13, 2026-09-29).

testing-ci-release-04: the old gate applied one `totals.lines.percent >= 70`
to the kernel_unit_tests binary.  llvm-cov totals include the test crates
themselves (tests/*.rs is ~100 % covered by construction) and only the part
of src/ that some test #[path]-mounts is instrumented at all (22.7 % of src
lines on 2026-09-29), so "70 %" meant roughly 16 % of the kernel.  This gate
(1) computes line coverage over src/ files only, (2) reports and ratchets the
fraction of src/ code lines that any test instruments ("reachable"), and
(3) enforces per-file floors — UCF SDLC-006's >= 80 % on crypto.rs.
Controls: IEC 62304 §5.5.5 / §5.6.2, SOC2 CC7.1, UCF SDLC-006.
"""
from __future__ import annotations

import argparse
import json
import os
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))


def code_lines(path: str) -> int:
    n = 0
    with open(path, encoding="utf-8", errors="replace") as fh:
        for line in fh:
            s = line.strip()
            if s and not s.startswith("//"):
                n += 1
    return n


def src_rs_files(root: str) -> list[str]:
    out = []
    for dirpath, _dirs, files in os.walk(os.path.join(root, "src")):
        for name in files:
            if name.endswith(".rs"):
                out.append(os.path.relpath(os.path.join(dirpath, name), root).replace(os.sep, "/"))
    return sorted(out)


def normalise(filename: str, root: str, known: set[str]) -> str | None:
    f = filename.replace("\\", "/")
    root_n = os.path.abspath(root).replace("\\", "/").rstrip("/") + "/"
    if f.startswith(root_n):
        rel = f[len(root_n):]
    elif not f.startswith("/"):
        rel = f
    else:
        idx = f.rfind("/src/")
        rel = f[idx + 1:] if idx >= 0 else ""
    return rel if rel in known else None


def load_cov(path: str, root: str, known: set[str]) -> dict[str, tuple[int, int]]:
    with open(path, encoding="utf-8") as fh:
        data = json.load(fh)
    out: dict[str, tuple[int, int]] = {}
    for f in data["data"][0]["files"]:
        rel = normalise(f["filename"], root, known)
        if rel is None:
            continue
        lines = f["summary"]["lines"]
        cur = (int(lines["count"]), int(lines["covered"]))
        if rel not in out or cur[0] > out[rel][0]:
            out[rel] = cur
    return out


def evaluate(cov, all_src, root, thresholds, baseline) -> tuple[bool, list[str]]:
    lines: list[str] = []
    ok = True
    count = sum(c for c, _ in cov.values())
    covered = sum(v for _, v in cov.values())
    instrumented = 100.0 * covered / count if count else 0.0
    total_code = sum(code_lines(os.path.join(root, f)) for f in all_src)
    reach_code = sum(code_lines(os.path.join(root, f)) for f in cov)
    reachable = 100.0 * reach_code / total_code if total_code else 0.0
    lines.append(f"coverage: {len(cov)}/{len(all_src)} src files instrumented = {reachable:.1f}% of src code lines")
    lines.append(f"coverage: line coverage over instrumented src = {instrumented:.1f}% ({covered}/{count})")
    lines.append(f"coverage: effective whole-src line coverage ~ {instrumented * reachable / 100.0:.1f}%")
    floor = thresholds["min_instrumented_src_line_pct"]
    if instrumented + 1e-9 < floor:
        ok = False
        lines.append(f"FAIL: instrumented src line coverage {instrumented:.1f}% < {floor}%")
    base = baseline.get("reachable_src_code_line_pct")
    if base is not None and reachable + 0.05 < base:
        ok = False
        lines.append(f"FAIL: reachable src {reachable:.2f}% < baseline {base:.2f}% (a test crate or mount was dropped)")
    for rel, rule in sorted(thresholds.get("per_file", {}).items()):
        c = cov.get(rel)
        pct = 100.0 * c[1] / c[0] if c and c[0] else 0.0
        tag = "enforced" if rule["enforce"] else f"tracked, owner {rule['owner']}"
        if pct + 1e-9 >= rule["min_line_pct"]:
            lines.append(f"ok: {rel} {pct:.1f}% >= {rule['min_line_pct']}% [{tag}]")
        elif rule["enforce"]:
            ok = False
            lines.append(f"FAIL: {rel} {pct:.1f}% < {rule['min_line_pct']}% [{tag}]")
        else:
            lines.append(f"WARN: {rel} {pct:.1f}% < {rule['min_line_pct']}% [{tag}]")
    return ok, lines


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--json", required=True)
    ap.add_argument("--root", default=REPO_ROOT)
    ap.add_argument("--thresholds", default=os.path.join(REPO_ROOT, "tools/ci/coverage_thresholds.json"))
    ap.add_argument("--baseline", default=os.path.join(REPO_ROOT, "tools/ci/coverage_baseline.json"))
    ap.add_argument("--write-baseline", action="store_true")
    ap.add_argument("--allow-decrease", action="store_true")
    args = ap.parse_args(argv)
    with open(args.thresholds, encoding="utf-8") as fh:
        thresholds = json.load(fh)
    with open(args.baseline, encoding="utf-8") as fh:
        baseline = json.load(fh)
    all_src = src_rs_files(args.root)
    cov = load_cov(args.json, args.root, set(all_src))
    ok, lines = evaluate(cov, all_src, args.root, thresholds, baseline)
    print("\n".join(lines))
    if args.write_baseline:
        total = sum(code_lines(os.path.join(args.root, f)) for f in all_src)
        reach = 100.0 * sum(code_lines(os.path.join(args.root, f)) for f in cov) / total
        old = baseline.get("reachable_src_code_line_pct")
        if old is not None and reach < old and not args.allow_decrease:
            print(f"refusing to lower the baseline {old:.2f}% -> {reach:.2f}% without --allow-decrease")
            return 1
        baseline["reachable_src_code_line_pct"] = round(reach, 2)
        with open(args.baseline, "w", encoding="utf-8") as fh:
            json.dump(baseline, fh, indent=2, sort_keys=True)
            fh.write("\n")
        print(f"baseline written: reachable_src_code_line_pct = {reach:.2f}")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```
Create `tools/ci/coverage_thresholds.json`:
```json
{
  "_comment": "CI gap plan Task 13 (UCF SDLC-006). min_instrumented_src_line_pct applies to src/ files only (test crates excluded). per_file enforce=false entries are printed as WARN until their owner workstream lands tests.",
  "min_instrumented_src_line_pct": 70,
  "per_file": {
    "src/kernel/crypto.rs": {"min_line_pct": 80, "enforce": true, "owner": "CI"},
    "src/kernel/audit.rs": {"min_line_pct": 80, "enforce": false, "owner": "AUDIT"}
  }
}
```
Create `tools/ci/coverage_baseline.json`: `{"reachable_src_code_line_pct": null}`.

- [ ] **Step 3: Unit tests, then the real measurement**

Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_coverage_gate.py -v` → Expected: 5 OK.
Run: `cargo install --locked cargo-llvm-cov && cargo llvm-cov --locked --target "$(rustc -vV | sed -n 's/^host: //p')" --tests --json --summary-only --output-path /tmp/coverage.json`
Run: `python3 tools/ci/coverage_gate.py --json /tmp/coverage.json --write-baseline`
Expected: three `coverage:` lines, `ok: src/kernel/crypto.rs …% >= 80% [enforced]`, a `WARN`/`ok` line for audit.rs, and `baseline written: reachable_src_code_line_pct = …` (expected ≈ 24-26 after Tasks 8-12; 22.7 % before). If the `instrumented src` line is below 70 %, set `min_instrumented_src_line_pct` in `coverage_thresholds.json` to that value rounded down to an integer (the honest current floor; it only ratchets up) — Owner Decision 6. If crypto.rs is below 80 %, add host tests for `derive_key`'s error arms and `random_bytes` in `tests/real_modules.rs::crypto_real_tests` until it passes — do not lower the 80.

- [ ] **Step 4: Wire into CI and correct the UCF claim**

In `.github/workflows/ci.yml` replace the coverage job's `Threshold check (replaced by …)` step with:
```yaml
      - name: Coverage gate (src-only, reachable-src ratchet, per-file floors)
        shell: bash
        run: |
          python3 tools/ci/coverage_gate.py --json coverage.json | tee coverage-gate.txt
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: coverage-gate, path: coverage-gate.txt }
```
In `docs/compliance/UCF_CONTROLS.yaml` SDLC-006 `current_state` set:
```yaml
    status: partial
    notes: "Since 2026-09-29 (CI gap plan Task 13) tools/ci/coverage_gate.py measures cargo-llvm-cov over ALL host test crates, counts src/ files only, enforces >= 80 % on src/kernel/crypto.rs, prints audit.rs (80 % target, not yet enforced — AUDIT) and ratchets the share of src/ code lines instrumented at all (current value: tools/ci/coverage_baseline.json; 22.7 % before this change). The src-only instrumented line floor is min_instrumented_src_line_pct in tools/ci/coverage_thresholds.json. Most kernel modules are still not instrumented, so the >= 70 % src/kernel claim in the description is NOT met."
    references: [".github/workflows/ci.yml", "tools/ci/coverage_gate.py", "tools/ci/coverage_thresholds.json", "tools/ci/coverage_baseline.json"]
```
Run: `.venv/bin/python3 tools/compliance/ucf_export.py --emit && .venv/bin/python3 tools/compliance/ucf_export.py --check` → Expected: exit 0.

- [ ] **Step 5: Commit**

```bash
git add tools/ci/coverage_gate.py tools/ci/coverage_thresholds.json tools/ci/coverage_baseline.json tools/ci/tests/test_coverage_gate.py \
  .github/workflows/ci.yml docs/compliance/UCF_CONTROLS.yaml COMPLIANCE_*_CONTROLS.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md
git commit -m "ci: honest coverage gate; SDLC-006 downgraded to partial

The 70% gate covered one test binary, counted the test code itself and saw
under a quarter of src/. coverage_gate.py measures every host test crate
over src/ files only, enforces 80% on crypto.rs, reports audit.rs, and
ratchets the instrumented share of src/ so dropping a mount fails CI. UCF
SDLC-006 now states the measured numbers instead of 'implemented'.

Refs: testing-ci-release-04, testing-ci-release-12

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 14: Fail CI on new dead inline tests

Closes the guard half of testing-ci-release-02.

**Files:**
- Create: `tools/ci/check_dead_inline_tests.py`, `tools/ci/dead_inline_tests_allowlist.txt`, `tools/ci/tests/test_dead_inline_tests.py`
- Modify: `.github/workflows/ci.yml` (ci-tools job)

**Interfaces:**
- Produces: `reachable(root) -> set[str]`, `test_bearing(root) -> set[str]`, `load_allowlist(path) -> dict[str, str]`, `check(root, allowlist) -> list[str]`, `main(argv) -> int`.

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_dead_inline_tests.py`:
```python
"""Tests for tools/ci/check_dead_inline_tests.py (CI gap plan Task 14)."""
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import check_dead_inline_tests as dead  # noqa: E402


def _w(root, rel, text):
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as fh:
        fh.write(text)


def _tree(root):
    _w(root, "tests/t.rs", '#[path = "../src/k/mod.rs"]\nmod k;\n#[path = "support/s.rs"]\nmod s;\n')
    _w(root, "tests/support/s.rs", '#[path = "../../src/leaf.rs"]\nmod real;\n')
    _w(root, "src/k/mod.rs", "pub mod child;\nmod tests_inline { }\n")
    _w(root, "src/k/child.rs", "#[test]\nfn a() {}\n")
    _w(root, "src/leaf.rs", "#[test]\nfn b() {}\n")
    _w(root, "src/dead.rs", "#[cfg(test)]\nmod tests {\n    #[test]\n    fn c() {}\n}\n")


class DeadInlineTests(unittest.TestCase):
    def test_reachability_follows_path_and_mod_children(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            r = dead.reachable(root)
            self.assertIn("src/k/child.rs", r)
            self.assertIn("src/leaf.rs", r)
            self.assertNotIn("src/dead.rs", r)

    def test_unlisted_dead_file_fails_and_allowlisted_passes(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            errs = dead.check(root, {})
            self.assertEqual(len(errs), 1)
            self.assertIn("src/dead.rs", errs[0])
            self.assertEqual(dead.check(root, {"src/dead.rs": "OWNER reason"}), [])

    def test_stale_allowlist_entry_fails(self):
        with tempfile.TemporaryDirectory() as root:
            _tree(root)
            errs = dead.check(root, {"src/dead.rs": "X y", "src/leaf.rs": "X now mounted"})
            self.assertEqual(len(errs), 1)
            self.assertIn("stale", errs[0])

    def test_repository_passes(self):
        self.assertEqual(dead.main([]), 0)


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_dead_inline_tests.py -v` → Expected: `ModuleNotFoundError`.

- [ ] **Step 2: Implement**

Create `tools/ci/check_dead_inline_tests.py`:
```python
#!/usr/bin/env python3
"""No new dead inline tests (CI gap plan Task 14, 2026-09-29).

The kernel bin has `test = false`, so a `#[test]` in src/ runs only if some
host test crate (tests/*.rs, fuzz/fuzz_targets/*.rs) #[path]-mounts its file
(directly or as a `mod x;` child of a mounted file).  127 such tests in 20
files never compiled (testing-ci-release-02) while looking like coverage.
This check fails on any NEW unmounted test-bearing file and on stale entries
in tools/ci/dead_inline_tests_allowlist.txt.  IEC 62304 §5.5.5.
"""
from __future__ import annotations

import os
import re
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ALLOWLIST = os.path.join(REPO_ROOT, "tools", "ci", "dead_inline_tests_allowlist.txt")
PATH_ATTR = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
MOD_DECL = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;", re.M)
CRATE_DIRS = ("tests", "fuzz/fuzz_targets")


def _norm(path: str) -> str:
    return os.path.normpath(path).replace(os.sep, "/")


def reachable(root: str) -> set[str]:
    seen: set[str] = set()

    def visit(rel: str) -> None:
        full = os.path.join(root, rel)
        if rel in seen or not os.path.isfile(full):
            return
        seen.add(rel)
        with open(full, encoding="utf-8", errors="replace") as fh:
            text = fh.read()
        here = os.path.dirname(rel)
        for m in PATH_ATTR.finditer(text):
            visit(_norm(os.path.join(here, m.group(1))))
        if rel.startswith("src/"):
            for m in MOD_DECL.finditer(text):
                visit(_norm(os.path.join(here, m.group(1) + ".rs")))
                visit(_norm(os.path.join(here, m.group(1), "mod.rs")))

    for crate_dir in CRATE_DIRS:
        full = os.path.join(root, crate_dir)
        if os.path.isdir(full):
            for name in sorted(os.listdir(full)):
                if name.endswith(".rs"):
                    visit(f"{crate_dir}/{name}")
    return seen


def test_bearing(root: str) -> set[str]:
    out = set()
    for dirpath, _dirs, files in os.walk(os.path.join(root, "src")):
        for name in files:
            if name.endswith(".rs"):
                full = os.path.join(dirpath, name)
                with open(full, encoding="utf-8", errors="replace") as fh:
                    if "#[test]" in fh.read():
                        out.add(_norm(os.path.relpath(full, root)))
    return out


def load_allowlist(path: str) -> dict[str, str]:
    entries: dict[str, str] = {}
    if not os.path.exists(path):
        return entries
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            line = line.strip()
            if line and not line.startswith("#"):
                rel, _, rest = line.partition(" ")
                entries[rel] = rest.strip()
    return entries


def check(root: str, allowlist: dict[str, str]) -> list[str]:
    dead = test_bearing(root) - reachable(root)
    errs = [
        f"{rel}: #[test]s that no host test crate compiles — mount it (tests/real_modules.rs pattern) "
        f"or add '<path> <OWNER> <reason>' to tools/ci/dead_inline_tests_allowlist.txt"
        for rel in sorted(dead - set(allowlist))
    ]
    errs += [
        f"{rel}: stale allowlist entry (now mounted or no longer has tests) — delete the line"
        for rel in sorted(set(allowlist) - dead)
    ]
    return errs


def main(argv: list[str]) -> int:
    errs = check(REPO_ROOT, load_allowlist(ALLOWLIST))
    for err in errs:
        print(f"::error::{err}")
    if not errs:
        print("dead inline tests: OK (no new unmounted test-bearing files)")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```
Create `tools/ci/dead_inline_tests_allowlist.txt` (the 10 files still unmounted after Tasks 8-11; every other line added later needs an owner):
```text
# Files whose inline #[test]s NO host test crate compiles (CI gap plan Task 14).
# Format: <path> <OWNER-WORKSTREAM> <why it is not mounted yet>
# Delete the line in the commit that mounts the file (tests/real_modules.rs pattern).
src/kernel/uaccess.rs KERNEL needs vm::ProcessPageTable + arch shims; tests/kernel_unit_tests.rs:8747 is a hand mirror
src/kernel/sandbox/manifest.rs AGENT depends on sandbox/mod.rs + crypto_backend
src/kernel/ai_memory.rs AI depends on python.rs + security_config
src/kernel/weather.rs NETSTK depends on cli.rs + virtio_input + metrics
src/kernel/disk_crypto.rs EFS2 keystore is mountable since Task 9; mount with the EFS2 at-rest work
src/kernel/attestation.rs ROT depends on crypto_backend (-> ota.rs)
src/kernel/webhook.rs EGRESS depends on https_client + dns
src/kernel/medimg.rs MED depends on dicom_geom + security_config
src/kernel/server_pin.rs EGRESS depends on security_config; fs_mem shim available
src/kernel/ntp.rs TIME superseded by C-TIME wallclock.rs
```
Add to the `ci-tools` job in `.github/workflows/ci.yml`: `      - run: python3 tools/ci/check_dead_inline_tests.py`.

- [ ] **Step 3: Run**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `python3 tools/ci/check_dead_inline_tests.py` → Expected: `dead inline tests: OK (no new unmounted test-bearing files)`.

- [ ] **Step 4: Commit**

```bash
git add tools/ci/check_dead_inline_tests.py tools/ci/dead_inline_tests_allowlist.txt tools/ci/tests/test_dead_inline_tests.py .github/workflows/ci.yml
git commit -m "ci: fail on new inline tests that no host crate compiles

check_dead_inline_tests.py follows #[path] mounts and mod children from every
host test crate and fails when a src file carries #[test]s nobody compiles.
The ten still-unmounted files are allow-listed with their owner workstream.

Refs: testing-ci-release-02

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 15: Prompt-driven QEMU harness (C-QEMUHARNESS); port test-cli, test-fw, test-sshd; SSH brute-force end-to-end

Closes the harness half of testing-ci-release-07 and the end-to-end half of testing-ci-release-v04; enabler for agent-control-plane-18 and platform-boot-time-power-20.

**Files:**
- Create: `tools/qemu_harness/harness.py`, `tools/qemu_harness/run_scenario.py`, `tools/qemu_harness/scenarios/__init__.py`, `tools/qemu_harness/scenarios/cli.py`, `tools/qemu_harness/scenarios/fw.py`, `tools/qemu_harness/scenarios/sshd.py`, `tools/qemu_harness/tests/fake_console.py`, `tools/qemu_harness/tests/test_harness.py`
- Modify: `Makefile:3713-3750` (`test-cli`), `:3907-3950` (`test-fw`), `:3952-3988` (`test-sshd`); add `test-qemu-ci`

**Interfaces:**
- Produces: C-QEMUHARNESS (Contracts) plus `QemuConsole.boot(timeout: float) -> None`, `QemuConsole.wait_transcript(pattern: str, timeout: float) -> None` (searches the whole transcript without moving the cursor), `QemuConsole.assert_not_transcript(pattern: str, message: str) -> None`; `run_scenario.py NAME --kernel ELF --log PATH [--qemu-cpu ARGS]` printing `test-<name>: PASS`.

- [ ] **Step 1: Write the fake console and the failing harness tests**

Create `tools/qemu_harness/tests/fake_console.py`:
```python
#!/usr/bin/env python3
"""Fake NexusAI serial console for harness unit tests (no QEMU needed)."""
import sys
import time

PROMPT = b"nexusai:/ \x1b[2m % \x1b[0m"


def main() -> int:
    mode = sys.argv[1] if len(sys.argv) > 1 else "normal"
    out = sys.stdout.buffer
    out.write(b"booting...\r\n\x1b[36mNexusAI OS: uart cli ready\x1b[0m\r\n" + PROMPT)
    out.flush()
    if mode == "exit-early":
        return 3
    for raw in sys.stdin.buffer:
        cmd = raw.strip().decode()
        out.write(cmd.encode() + b"\r\n")  # the kernel CLI echoes typed input
        out.flush()
        if cmd == "poweroff":
            out.write(b"bye\r\n")
            out.flush()
            return 0
        if cmd == "hang":
            time.sleep(3600)
        out.write(f"ok: {cmd}\r\n".encode() + PROMPT)
        out.flush()
    return 0


if __name__ == "__main__":
    sys.exit(main())
```
Create `tools/qemu_harness/tests/test_harness.py`:
```python
"""Unit tests for tools/qemu_harness/harness.py (CI gap plan Task 15)."""
import os
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import harness  # noqa: E402

FAKE = os.path.join(HERE, "fake_console.py")


class HarnessTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.log = os.path.join(self.tmp.name, "serial.log")

    def tearDown(self):
        self.tmp.cleanup()

    def test_boot_run_and_ansi_stripped_transcript(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            out = con.run("storage list", timeout=10, expect=r"ok: storage list")
            self.assertIn("ok: storage list", out)
            con.assert_transcript(r"NexusAI OS: uart cli ready", "banner")
            con.assert_not_transcript(r"\x1b\[", "ANSI must be stripped")
        with open(self.log, "rb") as fh:
            self.assertIn(b"\x1b[36m", fh.read(), "raw log keeps the bytes exactly")

    def test_timeout_names_the_pattern_and_shows_the_tail(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            with self.assertRaises(harness.HarnessTimeout) as ctx:
                con.run("hang", timeout=1, expect=r"never-printed")
            self.assertIn("never-printed", str(ctx.exception))
            self.assertIn("hang", str(ctx.exception))

    def test_process_exit_is_reported_not_waited_out(self):
        with harness.QemuConsole([sys.executable, FAKE, "exit-early"], self.log) as con:
            con.boot(timeout=10)
            with self.assertRaises(harness.HarnessTimeout) as ctx:
                con.expect(r"never", timeout=30)
            self.assertIn("exited", str(ctx.exception))

    def test_close_reaps_child(self):
        con = harness.QemuConsole([sys.executable, FAKE], self.log).start()
        con.boot(timeout=10)
        pid = con.pid
        con.close()
        with self.assertRaises(ProcessLookupError):
            os.kill(pid, 0)

    def test_wait_exit(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            con.send_line("poweroff")
            self.assertEqual(con.wait_exit(timeout=10), 0)

    def test_wait_transcript_sees_output_before_the_cursor(self):
        with harness.QemuConsole([sys.executable, FAKE], self.log) as con:
            con.boot(timeout=10)
            con.wait_transcript(r"booting\.\.\.", timeout=1)

    def test_qemu_virt_argv_shape(self):
        argv = harness.qemu_virt_argv("k.elf", extra=["-device", "virtio-gpu-pci"])
        self.assertEqual(argv[:3], ["qemu-system-aarch64", "-M", "virt"])
        self.assertIn("stdio", argv)
        self.assertEqual(argv[-2:], ["-kernel", "k.elf"])


if __name__ == "__main__":
    unittest.main()
```
Run: `python3 -m unittest discover -s tools/qemu_harness/tests -v` → Expected: `ModuleNotFoundError: No module named 'harness'`.

- [ ] **Step 2: Implement the harness**

Create `tools/qemu_harness/harness.py`:
```python
"""Prompt-driven QEMU serial-console harness (C-QEMUHARNESS).

CI gap plan Task 15 (2026-09-29).  Replaces the Makefile's `sleep N` + fixed
/tmp fifo + `( … &) ; qpid=$$!` recipes (testing-ci-release-07): commands are
sent only after the CLI prompt returns, every wait has a timeout that fails
with the transcript tail, QEMU is always reaped, and nothing is
macOS-specific (no BSD `dd bs=1m`, no xxd).  IEC 62304 §5.6.3/§5.7.2.
"""
from __future__ import annotations

import os
import re
import socket
import subprocess
import threading
import time
from typing import Sequence

BANNER = r"NexusAI OS: uart cli ready"
PROMPT = r" % "
ANSI = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")


class HarnessTimeout(AssertionError):
    pass


def qemu_virt_argv(kernel: str, *, cpu_args: Sequence[str] = ("-cpu", "cortex-a72"), smp: int = 4,
                   mem: str = "512M", extra: Sequence[str] = ()) -> list[str]:
    return ["qemu-system-aarch64", "-M", "virt", *cpu_args, "-smp", str(smp), "-m", mem,
            "-display", "none", "-monitor", "none", "-serial", "stdio", *extra, "-kernel", kernel]


def free_tcp_port() -> int:
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class QemuConsole:
    def __init__(self, argv: Sequence[str], log_path: str) -> None:
        self.argv = list(argv)
        self.log_path = log_path
        self._proc: subprocess.Popen | None = None
        self._reader: threading.Thread | None = None
        self._buf = bytearray()
        self._lock = threading.Lock()
        self._cursor = 0
        self._log = None

    @property
    def pid(self) -> int:
        assert self._proc is not None
        return self._proc.pid

    def start(self) -> "QemuConsole":
        os.makedirs(os.path.dirname(os.path.abspath(self.log_path)), exist_ok=True)
        self._log = open(self.log_path, "wb")
        self._proc = subprocess.Popen(self.argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                      stderr=subprocess.STDOUT, bufsize=0)
        self._reader = threading.Thread(target=self._pump, daemon=True)
        self._reader.start()
        return self

    def __enter__(self) -> "QemuConsole":
        return self.start()

    def __exit__(self, *exc) -> bool:
        self.close()
        return False

    def _pump(self) -> None:
        stream = self._proc.stdout
        while True:
            chunk = stream.read1(4096) if hasattr(stream, "read1") else stream.read(4096)
            if not chunk:
                break
            with self._lock:
                self._buf.extend(chunk)
            self._log.write(chunk)
            self._log.flush()

    def transcript(self) -> str:
        with self._lock:
            raw = bytes(self._buf)
        return ANSI.sub("", raw.decode("utf-8", "replace")).replace("\r", "")

    def _tail(self) -> str:
        return self.transcript()[-3000:]

    def expect(self, pattern: str, timeout: float) -> re.Match:
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        while True:
            m = rx.search(self.transcript(), self._cursor)
            if m:
                self._cursor = m.end()
                return m
            if self._proc.poll() is not None and not self._reader.is_alive():
                raise HarnessTimeout(
                    f"QEMU exited (rc={self._proc.returncode}) before /{pattern}/\n--- tail ---\n{self._tail()}")
            if time.monotonic() > deadline:
                raise HarnessTimeout(f"timed out after {timeout}s waiting for /{pattern}/\n--- tail ---\n{self._tail()}")
            time.sleep(0.05)

    def wait_transcript(self, pattern: str, timeout: float) -> None:
        rx = re.compile(pattern)
        deadline = time.monotonic() + timeout
        while not rx.search(self.transcript()):
            if time.monotonic() > deadline:
                raise HarnessTimeout(f"timed out after {timeout}s: /{pattern}/ never appeared\n--- tail ---\n{self._tail()}")
            time.sleep(0.1)

    def boot(self, timeout: float) -> None:
        self.expect(BANNER, timeout)
        self.expect(PROMPT, 60)

    def send_line(self, line: str) -> None:
        self._proc.stdin.write(line.encode() + b"\n")
        self._proc.stdin.flush()

    def run(self, line: str, timeout: float = 60.0, expect: str | None = None) -> str:
        start = self._cursor
        self.send_line(line)
        if expect is not None:
            self.expect(expect, timeout)
        self.expect(PROMPT, timeout)
        return self.transcript()[start:self._cursor]

    def assert_transcript(self, pattern: str, message: str) -> None:
        if not re.search(pattern, self.transcript()):
            raise AssertionError(f"{message}: /{pattern}/ not found (log: {self.log_path})")

    def assert_not_transcript(self, pattern: str, message: str) -> None:
        if re.search(pattern, self.transcript()):
            raise AssertionError(f"{message}: /{pattern}/ present (log: {self.log_path})")

    def wait_exit(self, timeout: float) -> int:
        try:
            return self._proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired as e:
            raise HarnessTimeout(f"QEMU still running after {timeout}s") from e

    def close(self) -> None:
        if self._proc is None:
            return
        if self._proc.poll() is None:
            self._proc.terminate()
            try:
                self._proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self._proc.kill()
                self._proc.wait(timeout=10)
        if self._reader is not None:
            self._reader.join(timeout=5)
        if self._log is not None and not self._log.closed:
            self._log.close()
```
Create `tools/qemu_harness/run_scenario.py`:
```python
#!/usr/bin/env python3
"""Run one QEMU scenario (C-QEMUHARNESS, CI gap plan Task 15).

Usage: run_scenario.py NAME --kernel ELF --log PATH [--qemu-cpu "-cpu cortex-a72"]
Prints `test-<name>: PASS` (underscores become dashes) or exits 1 with the reason.
"""
import argparse
import importlib
import os
import shlex
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("name")
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--log", required=True)
    ap.add_argument("--qemu-cpu", default="-cpu cortex-a72")
    args = ap.parse_args(argv)
    label = "test-" + args.name.replace("_", "-")
    scenario = importlib.import_module(f"scenarios.{args.name}")
    try:
        scenario.run(args.kernel, args.log, shlex.split(args.qemu_cpu))
    except AssertionError as err:
        print(f"{label}: FAIL: {err}", file=sys.stderr)
        return 1
    print(f"{label}: PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```
Create `tools/qemu_harness/scenarios/__init__.py` containing `"""QEMU scenarios; each module exposes run(kernel, log, cpu_args)."""`.

- [ ] **Step 3: Scenarios**

Create `tools/qemu_harness/scenarios/cli.py`:
```python
"""test-cli: CLI + storage lifecycle (was a sleep-driven Makefile recipe), plus
the CI gap plan additions: generated demo clip in /assets (Task 2), the
pinned MicroPython evaluating code (Task 3) and the RAM report (Task 11)."""
from harness import BANNER, QemuConsole, qemu_virt_argv

COMMANDS = [
    "help", "status", "ls /",
    "storage attach usb0 2048", "storage mount usb0", "storage list",
    "storage events", "storage events clear", "storage events",
    "storage unmount usb0", "storage detach usb0", "storage list",
    "ls /assets", "python -c print(6*7)", "free",
]
ASSERTIONS = [
    (BANNER, "missing CLI banner"),
    (r"storage name=usb0 attached=1 mounted=1 removable=1 kind=simulated transport=virtual capacity_kb=2048",
     "storage mount state missing"),
    (r"seq=.* attached usb0", "missing attached event"),
    (r"seq=.* mounted usb0", "missing mounted event"),
    (r"storage events: none", "missing no-events state"),
    (r"storage: no devices", "storage detach state missing"),
    (r"video_raw\.bin", "generated demo clip not seeded into /assets"),
    (r"(?m)^42\s*$", "MicroPython did not evaluate 6*7"),
    (r"RAM \(MiB\)  total=\d+ used=\d+ free=\d+", "free/meminfo report missing"),
]
FORBIDDEN = [(r"storage (attach|mount|unmount|detach): failed", "storage operation failed")]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=120)
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
    for pattern, message in FORBIDDEN:
        con.assert_not_transcript(pattern, message)
```
Create `tools/qemu_harness/scenarios/fw.py`:
```python
"""test-fw: firewall CLI surface (was a sleep-driven Makefile recipe whose
`( … &) ; qpid=$$!` left QEMU running)."""
from harness import QemuConsole, qemu_virt_argv

COMMANDS = [
    "fw status", "fw list", "fw on", "fw off", "fw on",
    "fw add tcp * * dport 22 drop comment ssh-block",
    "fw add tcp * * dport 80 allow comment http",
    "fw add udp * * dport 53 allow comment dns",
    "fw list", "fw stats", "fw disable 1", "fw list", "fw enable 1", "fw del 2", "fw list",
    "fw flush", "fw list", "fw policy drop", "fw status", "fw policy allow", "fw status",
    "fw add tcp * 10.0.0.0/8 dport 443 allow", "fw list", "fw stats reset", "fw stats",
    "fw save", "fw load", "fw list",
]
ASSERTIONS = [
    (r"fw enabled: (yes|no)", "fw status not printed"),
    (r"fw list: no rules", "initial rule list not empty"),
    (r"fw: enabled", "fw on command"),
    (r"fw: disabled", "fw off command"),
    (r"fw add: rule id=[0-9]+", "rule add"),
    (r"action=drop", "drop rule not in list"),
    (r"action=allow", "allow rule not in list"),
    (r"fw packets", "stats not printed"),
    (r"\[disabled\]", "disable rule"),
    (r"fw del: ok", "rule delete"),
    (r"fw flush: ok", "flush"),
    (r"fw default-policy: drop", "policy drop"),
    (r"fw default-policy: allow", "policy allow"),
    (r"fw stats: reset", "stats reset"),
    (r"fw save: ok", "save"),
    (r"fw load: ok", "load"),
]


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=60)
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
```
Create `tools/qemu_harness/scenarios/sshd.py`:
```python
"""test-sshd: sshd lifecycle AND the brute-force lockout end-to-end.

testing-ci-release-v04 (2026-09-29): the old recipe only grepped status
banners.  Here a real OpenSSH client presents an unauthorised key 4 times
over slirp (guest sees 10.0.2.2); every attempt must fail, the third
failure must lock the IP out (`sshd status` throttled-ips=1) and the
key-required default must keep password auth disabled even after
`sshd password` sets one.
"""
import os
import subprocess
import tempfile

from harness import QemuConsole, free_tcp_port, qemu_virt_argv


def ssh_attempt(port: int, key: str) -> int:
    argv = ["ssh", "-p", str(port), "-i", key,
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "PreferredAuthentications=publickey",
            "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR",
            "root@127.0.0.1", "true"]
    try:
        return subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=180).returncode
    except subprocess.TimeoutExpired:
        return 255


def run(kernel, log, cpu_args):
    port = free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
    ])
    with tempfile.TemporaryDirectory() as tmp:
        key = os.path.join(tmp, "throwaway_ed25519")
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True)
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.run("sshd status", expect=r"sshd: (running|stopped)", timeout=60)
            con.run("sshd start", expect=r"sshd: started", timeout=120)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.run("sshd status", expect=r"key-required=yes", timeout=60)
            rcs = [ssh_attempt(port, key) for _ in range(4)]
            con.run("sshd status", expect=r"throttled-ips=1", timeout=60)
            con.run("sshd throttle list",
                    expect=r"sshd throttle ip=10\.0\.2\.2 fail_count=\d+ blocked_remaining=\d+s", timeout=60)
            con.run("sshd password secret", expect=r"sshd: password updated", timeout=60)
            con.run("sshd status", expect=r"password=disabled", timeout=60)
            con.run("sshd throttle clear", expect=r"sshd throttle: cleared", timeout=60)
            con.run("sshd stop", expect=r"sshd: stopped", timeout=60)
    assert all(rc != 0 for rc in rcs), f"an unauthorised key authenticated: exit codes {rcs}"
    con.assert_transcript(r"sshd: (started|already running)", "sshd start")
    con.assert_transcript(r"port=22", "sshd port in status")
```

- [ ] **Step 4: Point the Make targets at the harness**

Replace the QEMU-launch part of each recipe (everything after the `$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null` line, i.e. the `rm -f /tmp/…`, `mkfifo`, `qemu-system-aarch64 …`, `sleep`, `printf`, `kill`, `grep` lines) with, respectively:
```make
	@mkdir -p $(STATE_DIR)
	@# 2026-09-29 (CI gap plan Task 15): prompt-driven harness replaces the
	@# sleep/fifo recipe (testing-ci-release-07); same assertions, plus the
	@# checks listed in tools/qemu_harness/scenarios/cli.py.
	@$(PYTHON) tools/qemu_harness/run_scenario.py cli --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial.log
```
```make
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py fw --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/fw-serial.log
```
```make
	@mkdir -p $(STATE_DIR)
	@$(PYTHON) tools/qemu_harness/run_scenario.py sshd --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/sshd-serial.log
```
and annotate the rule lines: `test-cli: ## QEMU: CLI + storage lifecycle, demo clip, MicroPython, RAM report (prompt-driven)`, `test-fw: ## QEMU: firewall CLI surface`, `test-sshd: ## QEMU: sshd lifecycle + SSH brute-force lockout with a real OpenSSH client`. Add after `test-sshd`:
```make
.PHONY: test-qemu-ci
test-qemu-ci: ## QEMU scenarios CI runs: test-cli test-fw test-sshd test-ota-delivery
	@$(MAKE) --no-print-directory test-cli
	@$(MAKE) --no-print-directory test-fw
	@$(MAKE) --no-print-directory test-sshd
	@$(MAKE) --no-print-directory test-ota-delivery
```

- [ ] **Step 5: Run**

Run: `python3 -m unittest discover -s tools/qemu_harness/tests -v` → Expected: 7 OK.
Run: `make test-cli` → Expected: last line `test-cli: PASS`; `.state/serial.log` contains `42`.
Run: `make test-fw` → Expected: `test-fw: PASS`; `pgrep -f 'qemu-system-aarch64.*fw-serial' ; echo $?` → `1` (nothing left running).
Run: `make test-sshd` → Expected: `test-sshd: PASS`. If `throttled-ips=1` is not reached, read `.state/sshd-serial.log` for the `ssh-auth` log lines: each OpenSSH attempt must produce one `pubkey-query-rejected` denial (sshd.rs `PubkeyPolicyDecision::RefuseEvaluation` → `auth_update = -1`); a different count is a real sshd finding for CONSOLE.
Run: `bash tools/ci/linux_local.sh build` is not needed here; the Linux run happens in Task 16's CI job.

- [ ] **Step 6: Commit**

```bash
git add tools/qemu_harness
git add -p Makefile
git commit -m "test(qemu): prompt-driven serial harness; SSH lockout tested end to end

Makefile QEMU tests slept fixed times, used fixed /tmp fifos and (test-fw)
lost QEMU's PID so it kept running. tools/qemu_harness sends each command
after the prompt returns, fails with the transcript tail on timeout and
always reaps QEMU. test-cli/test-fw/test-sshd keep their assertions; test-cli
also checks the demo clip, MicroPython and the RAM report, and test-sshd now
drives a real OpenSSH client into the 3-strikes lockout.

Refs: testing-ci-release-07, testing-ci-release-v04

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 16: OTA-delivery scenario on the harness; QEMU CI job (test-cli/fw/sshd/ota-delivery + medical mTLS e2e)

Closes the CI half of testing-ci-release-07, storage-fs-ota-17 (CI part) and medical-protocols-compliance-08 (e2e-in-CI part).

**Files:**
- Create: `tools/qemu_harness/scenarios/ota_delivery.py`
- Modify: `Makefile:3803-3856` (`test-ota-delivery`), `tools/ci/requirements-ci.txt`, `.github/workflows/ci.yml` (append job `qemu`)

**Interfaces:**
- Consumes: C-QEMUHARNESS (Task 15), `tools/check_ota_bcb.py`, `tools/medical_test_env/run_e2e.sh` (already banner/DHCP-driven), `tools/ci/record_results.py` (Task 4).

- [ ] **Step 1: Reproduce the Linux breakage**

Run: `docker run --rm ubuntu:24.04 bash -c 'dd if=/dev/zero of=/tmp/x.img bs=1m count=1'`
Expected: `dd: invalid number: '1m'` — the current `test-ota-delivery` recipe cannot run on GNU coreutils; it also needs `xxd`, which Ubuntu runners do not install.

- [ ] **Step 2: Write the scenario**

Create `tools/qemu_harness/scenarios/ota_delivery.py`:
```python
"""test-ota-delivery: RFC 0002 Phase 3 doorbell end-to-end.

Same contract as the old Makefile recipe (serial lines + BCB sector at LBA
16383 via tools/check_ota_bcb.py), without BSD-only `dd bs=1m`, without
xxd, with an in-process HTTP server on a free port, and prompt-driven.
Single boot by design: the kernel FS is RAM-backed in QEMU, so boot-confirm
and rollback legs are OTA's two-boot scenario (Handoffs).
"""
import functools
import http.server
import os
import subprocess
import sys
import threading

from harness import QemuConsole, qemu_virt_argv

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class _QuietHandler(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass


def run(kernel, log, cpu_args):
    state = os.path.join(REPO, ".state")
    os.makedirs(state, exist_ok=True)
    disk = os.path.join(state, "ota-delivery-test.img")
    with open(disk, "wb") as fh:
        fh.truncate(64 * 1024 * 1024)
    handler = functools.partial(_QuietHandler, directory=os.path.join(REPO, "tests", "fixtures", "ota"))
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    port = httpd.server_address[1]
    threading.Thread(target=httpd.serve_forever, daemon=True).start()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-drive", f"if=none,file={disk},format=raw,id=vdisk0",
        "-device", "virtio-blk-pci,drive=vdisk0",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", "user,id=net0",
    ])
    try:
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            con.run(f"ota fetch 10.0.2.2 {port} /artifact_ed25519.nxota /fixture_image.bin",
                    expect=r"ota: candidate staged slot=B version=7", timeout=300)
            con.run("ota status", expect=r"OTA stage=pending-boot", timeout=60)
    finally:
        httpd.shutdown()
    con.assert_transcript(r"ota doorbell: manifest v7 ", "manifest line missing")
    con.assert_not_transcript(r"ota fetch: failed", "fetch failed")
    rc = subprocess.run([sys.executable, os.path.join(REPO, "tools", "check_ota_bcb.py"), disk,
                         "--expect-pending", "1", "--expect-tries", "3", "--expect-version-b", "7"]).returncode
    assert rc == 0, "BCB at LBA 16383 does not show slot B pending with 3 tries at version 7"
```

- [ ] **Step 3: Rewrite the Make target**

In `Makefile` `test-ota-delivery`: change the build-line key argument to
`NEXUSAI_OTA_TRUSTED_PUBKEY=$(shell $(PYTHON) -c "print(open('tests/fixtures/ota/fixture_ed.pub','rb').read().hex())") \`
and replace everything after the `$(MAKE) build … >/dev/null` line (the `dd`, fifo, `http.server`, `qemu-system-aarch64`, `sleep`, `printf`, `kill`, `grep` and `check_ota_bcb.py` lines) with:
```make
	@mkdir -p $(STATE_DIR)
	@# 2026-09-29 (CI gap plan Task 16): harness scenario — GNU/BSD portable
	@# (no `dd bs=1m`, no xxd), free HTTP port, prompt-driven.
	@$(PYTHON) tools/qemu_harness/run_scenario.py ota_delivery --kernel $(KERNEL_ELF) --qemu-cpu "$(QEMU_CPU)" --log $(STATE_DIR)/serial.log
```
Keep the recipe's existing comment block (it documents the single-boot limitation) and annotate the rule line `test-ota-delivery: ## QEMU: OTA doorbell fetch/stage + BCB check (single boot)`.
Append to `tools/ci/requirements-ci.txt`: `cryptography==46.0.5` (needed by `tools/medical_test_env/provision.py` in `.venv`).

- [ ] **Step 4: Run locally**

Run: `make test-ota-delivery` → Expected: `test-ota-delivery: PASS`.
Run: `make test-qemu-ci` → Expected: four `…: PASS` lines.
Run: `make test-medical-e2e` → Expected: `run_e2e: PASS` (unchanged harness, re-verified).

- [ ] **Step 5: CI job**

Append to `.github/workflows/ci.yml`:
```yaml
  qemu:
    runs-on: ubuntu-24.04-arm
    timeout-minutes: 150
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: ./.github/actions/setup-micropython
      - uses: Swatinem/rust-cache@6323deb102c322ba6fcbdcafc7e3dddab59af2b6 # v2
      - name: Install QEMU, OpenSSH client and the project venv
        run: |
          sudo apt-get update -q
          sudo apt-get install -y -q qemu-system-arm openssh-client python3-venv
          python3 -m venv .venv
          .venv/bin/pip install -q -r tools/ci/requirements-ci.txt
      - name: QEMU scenarios and medical mTLS e2e
        shell: bash
        run: |
          mkdir -p dist/evidence/parts
          status=0
          for t in test-cli test-fw test-sshd test-ota-delivery test-medical-e2e; do
            set +e
            make "$t" 2>&1 | tee "$t.log"
            rc=${PIPESTATUS[0]}
            set -e
            python3 tools/ci/record_results.py make --suite "qemu:$t" --exit-code "$rc" \
              --log "$t.log" --out "dist/evidence/parts/qemu-$t.json"
            [ "$rc" -eq 0 ] || status=1
          done
          exit "$status"
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: evidence-qemu, path: dist/evidence/parts/ }
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with:
          name: qemu-serial-logs
          path: |
            test-*.log
            .state/*serial*.log
            .state/medical_test_env/logs/
```
Run: `.venv/bin/python3 tools/ci/check_workflow_policy.py` → Expected: OK.

- [ ] **Step 6: Commit**

```bash
git add tools/qemu_harness/scenarios/ota_delivery.py tools/ci/requirements-ci.txt .github/workflows/ci.yml
git add -p Makefile
git commit -m "ci: run the QEMU scenarios and medical mTLS e2e on every push

test-ota-delivery used BSD-only dd and xxd; it is now a harness scenario
with an in-process HTTP server. A new arm64 CI job runs test-cli, test-fw,
test-sshd, test-ota-delivery and test-medical-e2e, records per-target
evidence and uploads the serial logs.

Refs: testing-ci-release-07, storage-fs-ota-17, medical-protocols-compliance-08

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 17: Python, GUI and tooling suites in CI

Closes python-runtime-gui-11 (CI part), testing-ci-release-18 (suites part), board-support-12 (flash/provision part).

**Files:**
- Modify: `tools/ci/requirements-ci.txt`, `.github/workflows/ci.yml` (append job `python-suites`)

**Interfaces:**
- Consumes: `./.github/actions/setup-micropython` with `with-unix: "true"`, `tools/ci/record_results.py`.

- [ ] **Step 1: Pin the suite dependencies**

Append to `tools/ci/requirements-ci.txt`:
```text
numpy==2.4.4
onnx==1.22.0
pytest==9.0.3
gguf==0.19.0
safetensors==0.7.0
sentencepiece==0.2.1
```

- [ ] **Step 2: Run every suite locally first**

Run: `bash scripts/fetch_micropython.sh --with-unix` → Expected: last line `fetch_micropython: unix port at …/ports/unix/build-standard/micropython`.
Run: `bash tests/python/run_python_tests.sh` → Expected: `Results: N passed, 0 failed`.
Run: `bash tests/gui_python/run_gui_ci_tests.sh` → Expected: exit 0 (each "✓ … test passed").
Run: `make test-flash-tools test-provision test-sshd-hardening-cli test-nxgraph-fidelity` → Expected: each exits 0 (`test-flash-tools` prints `FAT image generation skipped` on Linux — expected, the staging/archive assertions still run).
Run: `python3 tests/python/test_flash_device.py` → Expected: `OK`.
Run: `.venv/bin/python3 -m pytest -q tests/python/test_gguf_to_nxllm.py tests/python/test_append_pack_to_image.py tests/python/test_family_fixtures.py tests/python/test_pack_llm_v2.py tests/python/test_pip_support.py` → Expected: `passed` with `0 failed`.
Run: `python3 -m unittest discover -s tools/qemu_harness/tests -v` → Expected: OK.
Any suite that fails here fails in CI too: fix it in this task if the failure is the suite's own environment assumption (paths, macOS-only tools); if it is a product defect, hand it to PYGUI (Python/GUI) or BOARD (flash tooling) with the failing output and keep the suite in the job.

- [ ] **Step 3: CI job**

Append to `.github/workflows/ci.yml`:
```yaml
  python-suites:
    runs-on: ubuntu-24.04-arm
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: actions/setup-python@a26af69be951a213d495a4c3e4e4022e16d87065 # v5
        with: { python-version: "3.12" }
      - run: pip install -r tools/ci/requirements-ci.txt
      - uses: ./.github/actions/setup-micropython
        with: { with-unix: "true" }
      - name: Python / GUI / tooling suites
        shell: bash
        run: |
          mkdir -p dist/evidence/parts
          status=0
          suite() {
            local name="$1"; shift
            set +e
            "$@" 2>&1 | tee "python-$name.log"
            local rc=${PIPESTATUS[0]}
            set -e
            python3 tools/ci/record_results.py make --suite "python:$name" --exit-code "$rc" \
              --log "python-$name.log" --out "dist/evidence/parts/python-$name.json"
            [ "$rc" -eq 0 ] || status=1
          }
          suite micropython-shims bash tests/python/run_python_tests.sh
          suite gui-ci bash tests/gui_python/run_gui_ci_tests.sh
          suite flash-tools make test-flash-tools PYTHON=python3
          suite flash-device python3 tests/python/test_flash_device.py
          suite provision make test-provision PYTHON=python3
          suite sshd-hardening make test-sshd-hardening-cli PYTHON=python3
          suite nxgraph-fidelity make test-nxgraph-fidelity PYTHON=python3
          suite host-tooling python3 -m pytest -q tests/python/test_gguf_to_nxllm.py \
            tests/python/test_append_pack_to_image.py tests/python/test_family_fixtures.py \
            tests/python/test_pack_llm_v2.py tests/python/test_pip_support.py
          suite qemu-harness-unit python3 -m unittest discover -s tools/qemu_harness/tests -v
          exit "$status"
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: evidence-python, path: dist/evidence/parts/ }
```

- [ ] **Step 4: Commit**

```bash
git add tools/ci/requirements-ci.txt .github/workflows/ci.yml
git commit -m "ci: run the MicroPython, GUI, flash, provisioning and NXGraph suites

None of the Python suites ran in CI and the MicroPython suite needed an
untracked unix build. The unix port now comes from the pinned tree and one
job runs every suite with pinned dependencies, recording evidence per suite.

Refs: python-runtime-gui-11, testing-ci-release-18, board-support-12

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 18: Production-readiness gate consumes executed evidence; Blocker 7 (platform safety)

Closes testing-ci-release-14, APPX:testing-ci-release-v01, APPX:platform-boot-time-power-v05.

**Files:**
- Modify: `scripts/production-readiness-checks.sh:13-21` (options), `:207-274` (`check_security_sources`), `:276-292` (`check_release_artifacts`), `:294-306` (`check_make_targets` → `check_executed_ci`), `:352-395` (arg parsing + check list)
- Modify: `docs/PRODUCTION_READINESS.md:65-97`
- Create: `tools/ci/tests/test_readiness_gate.py`
- Modify: `.github/workflows/ci.yml` (append job `readiness`)

**Interfaces:**
- Produces: script options `--evidence=PATH` (default `dist/evidence/ci-results.json`), `--board-evidence=PATH` (default `docs/evidence/board/manifest.json`), `--sbom-dir=PATH` (default `dist/sbom`); functions `executed_or_marker DESC TEST_SUBSTR LITERAL FILE`, `marker_only DESC LITERAL FILE OWNER`, `check_executed_ci`, `check_platform_safety`.
- Consumes: C-EVIDENCE (Task 4); board-evidence check names owned by FAULT/TIME/SOAK.

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_readiness_gate.py`:
```python
"""Tests for scripts/production-readiness-checks.sh evidence handling (CI gap plan Task 18)."""
import json
import os
import subprocess
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))
SCRIPT = os.path.join(ROOT, "scripts", "production-readiness-checks.sh")


def run_gate(evidence, board, sbom_dir):
    out = subprocess.run(
        ["bash", SCRIPT, "--allow-blockers", f"--evidence={evidence}", f"--board-evidence={board}",
         f"--sbom-dir={sbom_dir}"],
        cwd=ROOT, capture_output=True, text=True, timeout=300,
    )
    return out.stdout


def write(path, doc):
    with open(path, "w") as fh:
        json.dump(doc, fh)


class ReadinessGateTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        d = self.tmp.name
        self.board = os.path.join(d, "board.json")
        write(self.board, {"schema": "nexusai-board-evidence/1", "entries": []})
        self.sbom = os.path.join(d, "sbom")
        os.makedirs(self.sbom)
        self.evidence = os.path.join(d, "ci-results.json")

    def tearDown(self):
        self.tmp.cleanup()

    def test_marker_alone_is_only_a_warning(self):
        out = run_gate(os.path.join(self.tmp.name, "missing.json"), self.board, self.sbom)
        self.assertIn("WARN: SSH brute-force lockout (3 failures / 300 s): source marker only", out)
        self.assertNotIn("PASS: SSH brute-force lockout", out)

    def test_executed_evidence_passes_and_suites_are_required(self):
        write(self.evidence, {
            "schema": "nexusai-ci-evidence/1", "commit": "c", "generated_utc": "t",
            "suites": [{"name": "qemu:test-cli", "status": "pass", "counts": {}, "log": "x"}],
            "tests": [{"name": "kernel_unit_tests::sshd_throttle_tests::third_failure_blocks_for_lockout_secs",
                       "status": "ok"}],
        })
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("PASS: SSH brute-force lockout (3 failures / 300 s) (executed:", out)
        self.assertIn("PASS: executed: qemu:test-cli", out)
        self.assertIn("BLOCKER: no passing CI evidence for qemu:test-sshd", out)

    def test_sbom_generator_script_is_not_evidence(self):
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("BLOCKER: no generated SBOM under", out)
        os.makedirs(os.path.join(self.sbom, "v0.7.0"))
        write(os.path.join(self.sbom, "v0.7.0", "sbom.spdx.json"), {"spdxVersion": "SPDX-2.3"})
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("PASS: generated SPDX SBOM present", out)

    def test_platform_safety_needs_board_evidence(self):
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("BLOCKER: platform safety: no passing board evidence for watchdog_reset_recovers (owner FAULT)", out)
        write(self.board, {"schema": "nexusai-board-evidence/1", "entries": [
            {"check": "watchdog_reset_recovers", "result": "pass", "commit": "abc",
             "image": "make image-orangepi-5b-llm", "log": "docs/evidence/board/x.log"}]})
        out = run_gate(self.evidence, self.board, self.sbom)
        self.assertIn("PASS: board evidence: watchdog_reset_recovers", out)


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_readiness_gate.py -v` → Expected: 4 FAIL (`Unknown option: --evidence=…`).

- [ ] **Step 2: Implement**

In `scripts/production-readiness-checks.sh`:
1. After `VERBOSE=0` add:
```bash
# Executed-evidence inputs (CI gap plan Task 18, 2026-09-29): the gate used to
# pass on source-string markers and on the SBOM generator's own filename
# (testing-ci-release-14, APPX:testing-ci-release-v01).
EVIDENCE_FILE="$REPO_ROOT/dist/evidence/ci-results.json"
BOARD_EVIDENCE_FILE="$REPO_ROOT/docs/evidence/board/manifest.json"
SBOM_DIR="$REPO_ROOT/dist/sbom"
RECORD="$REPO_ROOT/tools/ci/record_results.py"
```
and document the three options in `usage()`:
```
  --evidence=PATH      CI evidence (default dist/evidence/ci-results.json).
  --board-evidence=PATH Board evidence manifest (default docs/evidence/board/manifest.json).
  --sbom-dir=PATH      Generated SBOM root (default dist/sbom).
```
2. After `require_file()` add:
```bash
evidence_test() {
    python3 "$RECORD" query --evidence "$EVIDENCE_FILE" --test "$1" >/dev/null 2>&1
}

evidence_suite() {
    python3 "$RECORD" query --evidence "$EVIDENCE_FILE" --suite "$1" >/dev/null 2>&1
}

# PASS only on an executed test; a source marker alone is a WARN, never a PASS.
executed_or_marker() {
    local desc="$1" test="$2" literal="$3" file="$4"
    if evidence_test "$test"; then
        pass "$desc (executed: $test)"
    elif has_literal "$literal" "$REPO_ROOT/$file"; then
        warn "$desc: source marker only in $file; no executed evidence for $test"
    else
        fail "$desc: neither executed evidence ($test) nor the source marker in $file"
    fi
}

# No executed test exists yet: say so, name the owner, never PASS.
marker_only() {
    local desc="$1" literal="$2" file="$3" owner="$4"
    if has_literal "$literal" "$REPO_ROOT/$file"; then
        warn "$desc: source marker only in $file (no executed test yet; owner $owner)"
    else
        fail "$desc: source marker missing from $file"
    fi
}
```
3. In `check_security_sources` keep the `require_file` lines, the rng-module check and the `tls_client.rs` blocker check; replace the other `has_literal … && pass || fail/blocker` blocks with:
```bash
    marker_only "server TLS advertises TLS_CHACHA20_POLY1305_SHA256" \
        "const CIPHER_SUITE: [u8; 2] = [0x13, 0x03]" "src/kernel/tls.rs" "KEYS"
    executed_or_marker "server TLS pin manifest fails closed and is audited" \
        "tls_pin_real_tests::client_pin_manifest_paths_are_fail_closed_and_audited" \
        "client_cert_verified" "src/kernel/tls.rs"
    executed_or_marker "SSH brute-force lockout (3 failures / 300 s)" \
        "sshd_throttle_tests::third_failure_blocks_for_lockout_secs" \
        "pub const AUTH_MAX_FAILURES: u8 = 3" "src/kernel/sshd_throttle.rs"
    if evidence_suite "qemu:test-sshd"; then
        pass "SSH lockout exercised end-to-end with an OpenSSH client (qemu:test-sshd)"
    else
        warn "SSH lockout not exercised end-to-end (no passing qemu:test-sshd evidence)"
    fi
    marker_only "SSH constant-time credential comparison" "constant_time_eq" "src/kernel/sshd.rs" "CONSOLE"
    executed_or_marker "keystore wrap/unwrap are audited" \
        "keystore_audit_tests::keystore_wrap_unwrap_emit_audit_rows" "keystore_wrap" "src/kernel/keystore.rs"
    executed_or_marker "crypto primitives match FIPS 180-4 / RFC 4231 known answers" \
        "crypto_real_tests::hmac_sha256_rfc4231_case2" "pub fn hmac_sha256" "src/kernel/crypto.rs"
    marker_only "OTA persistence sequence counter" "PERSISTENCE_SEQUENCE_COUNTER" "src/kernel/ota.rs" "OTA"
    marker_only "OTA rollback guard" "ROLLBACK_PENDING" "src/kernel/ota.rs" "OTA"
    marker_only "filesystem encryption cipher" "ChaCha20" "src/kernel/fs.rs" "EFS2"
```
and turn the final CSPRNG `pass "kernel CSPRNG path is present"` into `warn "kernel CSPRNG path present in source only (no executed test yet; owner ENT)"`.
4. In `check_release_artifacts` replace the `find … -iname '*sbom*'` block with:
```bash
    local sbom
    sbom="$(ls "$SBOM_DIR"/*/sbom.spdx.json 2>/dev/null | head -n 1)"
    if [ -n "$sbom" ] && python3 -c 'import json, sys; json.load(open(sys.argv[1]))' "$sbom" 2>/dev/null; then
        pass "generated SPDX SBOM present: $sbom"
    else
        blocker "no generated SBOM under $SBOM_DIR/<version>/ (run tools/compliance/generate_sbom.sh; the generator script itself is not evidence)"
    fi
```
5. Replace `check_make_targets()` with:
```bash
check_executed_ci() {
    say "== Executed CI Evidence =="

    if [ ! -f "$EVIDENCE_FILE" ]; then
        blocker "no CI evidence at $EVIDENCE_FILE (merge the evidence-* CI artifacts with tools/ci/record_results.py merge)"
    fi
    local suite
    for suite in host:cargo-test build:board-orangepi-5b build:orangepi-5b-llm-image build:medical-device \
                 build:agentic-os qemu:test-cli qemu:test-fw qemu:test-sshd qemu:test-ota-delivery \
                 qemu:test-medical-e2e; do
        if evidence_suite "$suite"; then
            pass "executed: $suite"
        else
            blocker "no passing CI evidence for $suite"
        fi
    done
}

check_platform_safety() {
    say "== Platform Safety (Blocker 7) =="

    local entry check owner
    for entry in watchdog_reset_recovers:FAULT panic_persists_reason_and_resets:FAULT \
                 reboot_command_resets:FAULT wallclock_set_from_ntp:TIME thermal_trip_throttles:SOAK; do
        check="${entry%%:*}"
        owner="${entry##*:}"
        if python3 - "$BOARD_EVIDENCE_FILE" "$check" <<'PY'
import json
import sys

try:
    doc = json.load(open(sys.argv[1]))
except (OSError, ValueError):
    sys.exit(1)
ok = any(
    e.get("check") == sys.argv[2] and e.get("result") == "pass" and e.get("log")
    for e in doc.get("entries", [])
)
sys.exit(0 if ok else 1)
PY
        then
            pass "board evidence: $check"
        else
            blocker "platform safety: no passing board evidence for $check (owner $owner)"
        fi
    done
}
```
(the `PY` terminator must start at column 0).
6. In the option `case` add:
```bash
        --evidence=*)
            EVIDENCE_FILE="${1#*=}"
            shift
            ;;
        --board-evidence=*)
            BOARD_EVIDENCE_FILE="${1#*=}"
            shift
            ;;
        --sbom-dir=*)
            SBOM_DIR="${1#*=}"
            shift
            ;;
```
and change the final call list from `check_make_targets` to `check_executed_ci` followed by `check_platform_safety`.
`docs/PRODUCTION_READINESS.md`: after Blocker 6 add
```markdown
7. Platform safety evidence

Release needs board evidence in `docs/evidence/board/manifest.json` (schema `nexusai-board-evidence/1`, each entry with its serial log) that a hung kernel is reset by the hardware watchdog (`watchdog_reset_recovers`), a panic persists its reason and resets (`panic_persists_reason_and_resets`), `reboot` resets the RK3588 (`reboot_command_resets`), wall-clock time is set from NTP/RTC (`wallclock_set_from_ntp`) and a thermal trip throttles (`thermal_trip_throttles`). `make verify-production-readiness` reports each missing check as a BLOCKER (added 2026-09-29, CI gap plan Task 18; owners FAULT, TIME, SOAK).
```
and add to "Minimum Exit Criteria": `- CI evidence (dist/evidence/ci-results.json) for the release commit shows passing host tests, feature-matrix builds and QEMU suites; a source-string marker is never counted as a pass.`

- [ ] **Step 3: Readiness CI job**

Append to `.github/workflows/ci.yml`:
```yaml
  readiness:
    if: always() && github.event_name == 'push'
    needs: [test, feature-matrix, qemu, python-suites]
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@11d5960a326750d5838078e36cf38b85af677262 # v4
      - uses: ./.github/actions/rust-pinned
      - uses: actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093 # v4
        with: { pattern: "evidence-*", path: dist/evidence/parts, merge-multiple: true }
      - name: Merge evidence and run the readiness gate (visibility mode)
        shell: bash
        run: |
          python3 tools/ci/record_results.py merge dist/evidence/parts/*.json \
            --commit "$GITHUB_SHA" --out dist/evidence/ci-results.json
          bash scripts/production-readiness-checks.sh --allow-blockers \
            --evidence=dist/evidence/ci-results.json \
            --output=dist/evidence/production-readiness.json
      - uses: actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02 # v4
        if: always()
        with: { name: production-readiness, path: dist/evidence/ }
```

- [ ] **Step 4: Run**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `bash scripts/production-readiness-checks.sh --allow-blockers | grep -E '^(BLOCKER|WARN): (platform safety|SSH brute-force|no generated SBOM|no passing CI evidence)'` → Expected: the SBOM blocker, ten `no passing CI evidence` blockers, five platform-safety blockers and the SSH marker-only warning (there is no local evidence file yet).
Run: `.venv/bin/python3 tools/ci/check_workflow_policy.py` → Expected: OK.

- [ ] **Step 5: Commit**

```bash
git add tools/ci/tests/test_readiness_gate.py .github/workflows/ci.yml docs/PRODUCTION_READINESS.md
git add -p scripts/production-readiness-checks.sh
git commit -m "fix(readiness): gate on executed evidence; add platform-safety blocker

The readiness gate passed on source-string markers, counted the SBOM
generator's filename as an SBOM and only checked that make targets exist.
It now reads CI evidence, board evidence and the generated SBOM: markers
alone are warnings, missing suites and missing watchdog/reboot/time/thermal
board evidence are blockers. CI runs it on every push and archives the JSON.

Refs: testing-ci-release-14, APPX:testing-ci-release-v01, APPX:platform-boot-time-power-v05

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 19: Tree hygiene — delete tracked one-off artefacts and keep them out

Closes testing-ci-release-16.

**Files:**
- Create: `tools/ci/check_tree_hygiene.py`, `tools/ci/hygiene_allowlist.txt`, `tools/ci/tests/test_tree_hygiene.py`
- Modify: `.pre-commit-config.yaml` (local hooks), `.github/workflows/ci.yml` (ci-tools job), `AGENTS.md:176-177`
- Delete: 45 tracked files (Step 3)

**Interfaces:**
- Produces: `violations(paths: list[str]) -> list[tuple[str, str]]`, `check(paths, allowlist: set[str]) -> list[str]`, `main(argv) -> int` (`--write-allowlist` rewrites the allowlist from current violations).

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_tree_hygiene.py`:
```python
"""Tests for tools/ci/check_tree_hygiene.py (CI gap plan Task 19)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import check_tree_hygiene as hy  # noqa: E402


class HygieneTests(unittest.TestCase):
    def test_flags_each_stray_class(self):
        paths = [
            "patch_buttons.py", "fix2.py", "fix.patch", "fix.sed", "pad_check.rs", ".csb.txt",
            "src/Screenshot 2026-03-21 at 3.51.52 PM.png", "src/kernel/medimg.py",
            "docs/x.md.orig", "a/.DS_Store", "test_simple.expect",
            "build.rs", "src/boot.S", "src/main.rs", "tools/fix_helper_docs.md", "docs/fixtures.md",
        ]
        flagged = {p for p, _ in hy.violations(paths)}
        self.assertEqual(flagged, set(paths[:11]))

    def test_allowlist_and_stale_entries(self):
        paths = ["build.rs", "test_simple.expect"]
        self.assertEqual(hy.check(paths, {"test_simple.expect"}), [])
        errs = hy.check(paths, {"test_simple.expect", "gone.py"})
        self.assertEqual(len(errs), 1)
        self.assertIn("stale", errs[0])

    def test_repository_is_clean(self):
        self.assertEqual(hy.main([]), 0)


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_tree_hygiene.py -v` → Expected: `ModuleNotFoundError`.

- [ ] **Step 2: Implement**

Create `tools/ci/check_tree_hygiene.py`:
```python
#!/usr/bin/env python3
"""Tracked-file hygiene (CI gap plan Task 19, 2026-09-29; testing-ci-release-16).

~120 one-off artefacts were tracked (patch_*/fix* scripts, a screenshot with
a U+202F filename inside src/, Python inside src/kernel, scratch dot files,
root test harnesses) and semgrep/SBOM/auditors scanned them as product.
This check fails on any tracked path in a stray class unless it is listed
in tools/ci/hygiene_allowlist.txt (grandfathered), and on stale allowlist
entries.  ISO 27001 A.8.32 / IEC 62304 §8.1.2 configuration items.
"""
from __future__ import annotations

import os
import re
import subprocess
import sys

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
ALLOWLIST = os.path.join(REPO_ROOT, "tools", "ci", "hygiene_allowlist.txt")
SRC_ALLOWED_NON_RS = {"src/boot.S"}
RULES = [
    (re.compile(r"^patch_[^/]*\.py$"), "one-off patch script at repo root"),
    (re.compile(r"^fix[^/]*\.(py|patch|sed)$"), "one-off fix script at repo root"),
    (re.compile(r"^\.[^/]+\.(txt|c|h)$"), "scratch dot file at repo root"),
    (re.compile(r"(^|/)\.DS_Store$"), "macOS metadata"),
    (re.compile(r"\.(orig|rej|bak|swp)$"), "editor/patch backup"),
    (re.compile(r"^[^/]+\.(png|jpe?g|gif)$"), "image at repo root"),
    (re.compile(r"^[^/]+\.expect$|^test_[^/]*\.sh$"), "test harness at repo root (belongs under tests/)"),
]


def violations(paths: list[str]) -> list[tuple[str, str]]:
    out = []
    for p in paths:
        reason = None
        for rx, why in RULES:
            if rx.search(p):
                reason = why
                break
        if reason is None and re.match(r"^[^/]+\.rs$", p) and p != "build.rs":
            reason = "scratch Rust file at repo root"
        if reason is None and p.startswith("src/") and not p.endswith(".rs") and p not in SRC_ALLOWED_NON_RS:
            reason = "non-Rust artefact under src/"
        if reason is None and (re.search(r"\s", p) or not p.isascii()):
            reason = "whitespace or non-ASCII in path"
        if reason:
            out.append((p, reason))
    return out


def tracked(root: str) -> list[str]:
    out = subprocess.run(["git", "-C", root, "ls-files", "-z"], check=True, capture_output=True).stdout
    return [p for p in out.decode("utf-8", "replace").split("\0") if p]


def load_allowlist(path: str) -> set[str]:
    if not os.path.exists(path):
        return set()
    with open(path, encoding="utf-8") as fh:
        return {l.rstrip("\n") for l in fh if l.strip() and not l.startswith("#")}


def check(paths: list[str], allowlist: set[str]) -> list[str]:
    bad = violations(paths)
    errs = [f"{p}: {why}" for p, why in bad if p not in allowlist]
    flagged = {p for p, _ in bad}
    errs += [f"{p}: stale allowlist entry (no longer tracked or no longer a violation)" for p in sorted(allowlist - flagged)]
    return errs


def main(argv: list[str]) -> int:
    paths = tracked(REPO_ROOT)
    if "--write-allowlist" in argv:
        with open(ALLOWLIST, "w", encoding="utf-8") as fh:
            fh.write("# Grandfathered stray paths (CI gap plan Task 19). Do not add lines; move or delete files instead.\n")
            for p, _ in sorted(violations(paths)):
                fh.write(p + "\n")
        print(f"hygiene allowlist written ({ALLOWLIST})")
        return 0
    errs = check(paths, load_allowlist(ALLOWLIST))
    for err in errs:
        print(f"::error::{err}")
    if not errs:
        print("tree hygiene: OK")
    return 1 if errs else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```

- [ ] **Step 3: Delete the unreferenced one-offs, grandfather the rest**

Every file below has zero references outside itself, `.gitignore` and the gap review (verified 2026-09-29 with `git grep`):
```bash
git rm -q .csb.txt .csb2.txt .csbuilder.h .draw.c .gx.txt .lib.txt .lp.txt .pf.txt .proj.txt .tree.txt .verify_out.txt .vk.txt \
  fix.patch fix.sed fix2.py fix_arp.py fix_file.py fix_make.py fix_wm.py fix_wm2.py fix_wm_revert.py \
  pad_check.rs test_bilinear.rs test_static_runner.rs test_subset.rs
git ls-files -z 'patch_*.py' | xargs -0 git rm -q
git ls-files -z 'Screenshot*' 'src/Screenshot*' | xargs -0 git rm -q
git ls-files | grep -cE '^(\.csb|fix|patch_|pad_check|test_bilinear|test_static_runner|test_subset)|Screenshot'
```
Expected final count: `0` (45 files removed).
Run: `python3 tools/ci/check_tree_hygiene.py --write-allowlist && cat tools/ci/hygiene_allowlist.txt`
Expected: the header plus exactly `src/kernel/medimg.py`, `src/kernel/webhook.py` (CODEOWNERS-owned; Owner Decision 5) and the root harnesses — `git ls-files | grep -cE '^[^/]+\.expect$|^test_[^/]*\.sh$'` lines of them (45 on 2026-09-29). Any other path in the file is a stray this step missed: delete it with `git rm` if unreferenced, else leave it listed and name it in the commit message.
Add to `.pre-commit-config.yaml` under the `repo: local` hooks:
```yaml
      # Tracked-file hygiene (CI gap plan Task 19; testing-ci-release-16):
      # no one-off patch/fix scripts, backups, screenshots or non-Rust files
      # in src/. ISO 27001 A.8.32.
      - id: tree-hygiene
        name: tracked-file hygiene
        entry: python3 tools/ci/check_tree_hygiene.py
        language: system
        pass_filenames: false
        always_run: true
```
Add `      - run: python3 tools/ci/check_tree_hygiene.py` to the `ci-tools` job. In `AGENTS.md` replace the bullet "Root-level `build.log`, `exp_out.txt`, `*.img.xz`, `fix*.py`, `fix.patch` — stray historical outputs/one-off patches, not part of the build." with "Root-level `build.log`, `exp_out.txt`, `*.img.xz` — untracked build outputs. Tracked one-off scripts were deleted 2026-09-29; `tools/ci/check_tree_hygiene.py` (pre-commit + CI) rejects new ones."

- [ ] **Step 4: Run**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `cargo check --locked --target aarch64-unknown-none --no-default-features` → Expected: `Finished` (nothing deleted was a build input).

- [ ] **Step 5: Commit**

```bash
git add tools/ci/check_tree_hygiene.py tools/ci/hygiene_allowlist.txt tools/ci/tests/test_tree_hygiene.py .pre-commit-config.yaml .github/workflows/ci.yml
git add -p AGENTS.md
git commit -m "chore: delete 45 tracked one-off artefacts; reject new ones

Removes the root patch_*/fix* scripts, fix.patch/fix.sed, scratch dot files
and Rust files, and two screenshots (one inside src/). check_tree_hygiene.py
runs in pre-commit and CI; src/kernel/*.py and the root expect harnesses are
grandfathered until moved.

Refs: testing-ci-release-16

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 20: Clippy warning ratchet (phase 2 of the lint gate) incl. unsafe-documentation lints

Closes the ratchet half of testing-ci-release-15 (crate-wide `allow` removal is KERNEL's).

**Files:**
- Create: `tools/ci/lint_ratchet.py`, `tools/ci/lint_baseline.json`, `tools/ci/tests/test_lint_ratchet.py`
- Modify: `.github/workflows/ci.yml` (clippy-strict job)

**Interfaces:**
- Produces: `count_lints(lines: Iterable[str]) -> dict[str, int]`, `increases(current: dict, baseline: dict) -> list[str]`, `main(argv) -> int` (`--update`, `--allow-increase`).

- [ ] **Step 1: Write the failing tests**

Create `tools/ci/tests/test_lint_ratchet.py`:
```python
"""Tests for tools/ci/lint_ratchet.py (CI gap plan Task 20)."""
import json
import os
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import lint_ratchet as lr  # noqa: E402


def msg(level, code):
    return json.dumps({"reason": "compiler-message",
                       "message": {"level": level, "code": {"code": code} if code else None}})


LINES = [
    msg("warning", "clippy::needless_return"), msg("warning", "clippy::needless_return"),
    msg("warning", "unsafe_op_in_unsafe_fn"), msg("error", "clippy::correctness_thing"),
    msg("warning", None), json.dumps({"reason": "compiler-artifact"}), "not json",
]


class LintRatchetTests(unittest.TestCase):
    def test_counts_warnings_by_code(self):
        self.assertEqual(lr.count_lints(LINES), {"clippy::needless_return": 2, "unsafe_op_in_unsafe_fn": 1, "<uncoded>": 1})

    def test_increase_and_new_lint_are_reported(self):
        cur = {"a": 3, "b": 1, "c": 1}
        self.assertEqual(sorted(lr.increases(cur, {"a": 2, "b": 1})), ["a: 2 -> 3", "c: 0 -> 1"])
        self.assertEqual(lr.increases({"a": 1}, {"a": 2}), [])

    def test_update_refuses_to_raise_without_flag(self):
        with tempfile.TemporaryDirectory() as d:
            clippy = os.path.join(d, "c.json")
            with open(clippy, "w") as fh:
                fh.write("\n".join(LINES))
            base = os.path.join(d, "b.json")
            with open(base, "w") as fh:
                json.dump({"counts": {"clippy::needless_return": 1}}, fh)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base]), 1)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base, "--update"]), 1)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base, "--update", "--allow-increase"]), 0)
            self.assertEqual(lr.main(["--clippy-json", clippy, "--baseline", base]), 0)


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_lint_ratchet.py -v` → Expected: `ModuleNotFoundError`.

- [ ] **Step 2: Implement**

Create `tools/ci/lint_ratchet.py`:
```python
#!/usr/bin/env python3
"""Clippy warning ratchet (CI gap plan Task 20, 2026-09-29; testing-ci-release-15).

Phase 1 blocks only clippy::correctness; suspicious/perf/pedantic plus
unsafe_op_in_unsafe_fn and clippy::undocumented_unsafe_blocks (2,529
`unsafe` tokens, 316 `static mut` on 2026-09-29) are warnings.  This ratchet
fails when any lint's warning count rises above tools/ci/lint_baseline.json,
so the debt can only shrink.  Lower the baseline with --update after fixing.
Controls: SOC2 CC8.1, IEC 62304 §5.5.3 (coding standard), IEC 81001-5-1 §5.5.4.
"""
from __future__ import annotations

import argparse
import json
import sys
from typing import Iterable


def count_lints(lines: Iterable[str]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for line in lines:
        try:
            doc = json.loads(line)
        except ValueError:
            continue
        if doc.get("reason") != "compiler-message":
            continue
        message = doc.get("message") or {}
        if message.get("level") != "warning":
            continue
        code = (message.get("code") or {}).get("code") or "<uncoded>"
        counts[code] = counts.get(code, 0) + 1
    return counts


def increases(current: dict[str, int], baseline: dict[str, int]) -> list[str]:
    return [f"{k}: {baseline.get(k, 0)} -> {v}" for k, v in sorted(current.items()) if v > baseline.get(k, 0)]


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--clippy-json", required=True)
    ap.add_argument("--baseline", required=True)
    ap.add_argument("--update", action="store_true")
    ap.add_argument("--allow-increase", action="store_true")
    args = ap.parse_args(argv)
    with open(args.clippy_json, encoding="utf-8", errors="replace") as fh:
        current = count_lints(fh)
    with open(args.baseline, encoding="utf-8") as fh:
        baseline = json.load(fh).get("counts", {})
    up = increases(current, baseline)
    total = sum(current.values())
    print(f"lint ratchet: {total} warnings across {len(current)} lints (baseline {sum(baseline.values())})")
    if args.update:
        if up and not args.allow_increase:
            print("refusing to raise the baseline without --allow-increase:\n  " + "\n  ".join(up))
            return 1
        with open(args.baseline, "w", encoding="utf-8") as fh:
            json.dump({"counts": dict(sorted(current.items()))}, fh, indent=2)
            fh.write("\n")
        print("lint baseline updated")
        return 0
    for line in up:
        print(f"::error::new clippy warnings — {line}")
    return 1 if up else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
```
Create `tools/ci/lint_baseline.json` with `{"counts": {}}`.

- [ ] **Step 3: Measure the baseline and wire CI**

Run:
```bash
cargo clippy --locked --target aarch64-unknown-none --no-default-features --bins --message-format=json -- \
  -D clippy::correctness -W clippy::suspicious -W clippy::perf -W clippy::pedantic \
  -W unsafe_op_in_unsafe_fn -W clippy::undocumented_unsafe_blocks -A clippy::module_name_repetitions > /tmp/clippy.json
python3 tools/ci/lint_ratchet.py --clippy-json /tmp/clippy.json --baseline tools/ci/lint_baseline.json --update --allow-increase
python3 tools/ci/lint_ratchet.py --clippy-json /tmp/clippy.json --baseline tools/ci/lint_baseline.json
```
Expected: cargo exits 0 (no correctness errors); `lint baseline updated`; then `lint ratchet: N warnings …` and exit 0.
In `.github/workflows/ci.yml` `clippy-strict` replace the first `cargo clippy …` command with the same invocation redirected to `clippy.json`, followed by `python3 tools/ci/lint_ratchet.py --clippy-json clippy.json --baseline tools/ci/lint_baseline.json`, and change the step name to `Clippy (correctness blocks; everything else ratcheted by tools/ci/lint_ratchet.py)`.

- [ ] **Step 4: Run and commit**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
```bash
git add tools/ci/lint_ratchet.py tools/ci/lint_baseline.json tools/ci/tests/test_lint_ratchet.py .github/workflows/ci.yml
git commit -m "ci: ratchet clippy warnings, including undocumented unsafe blocks

Only clippy::correctness blocked; everything else could grow silently.
lint_ratchet.py counts warnings per lint (now including
unsafe_op_in_unsafe_fn and undocumented_unsafe_blocks) and fails CI when any
count rises above the committed baseline.

Refs: testing-ci-release-15

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

### Task 21: `make help`, explicit default goal, and developer documentation of the CI

Closes documentation-dx-17 and the CI/test-command parts of the docs this plan changed.

**Files:**
- Modify: `Makefile:393-395` (`.DEFAULT_GOAL`, `help`) and target annotations
- Create: `tools/ci/tests/test_make_help.py`
- Modify: `AGENTS.md:47,110,215-262` (counts, Testing, Lint/CI sections), `HANDBOOK.md:1483` (§14.2)

**Interfaces:**
- Produces: `make help` listing every rule annotated with a trailing `## text`.

- [ ] **Step 1: Write the failing test**

Create `tools/ci/tests/test_make_help.py`:
```python
"""`make help` lists the documented targets (CI gap plan Task 21)."""
import os
import subprocess
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__)))))


class MakeHelpTests(unittest.TestCase):
    def test_help_lists_core_targets(self):
        out = subprocess.run(["make", "-s", "help"], cwd=ROOT, capture_output=True, text=True, timeout=120).stdout
        for target in ("build", "run", "test-cli", "test-sshd", "test-qemu-ci", "test-medical-e2e",
                       "fetch-micropython", "ci-linux-local", "verify-production-readiness"):
            self.assertRegex(out, rf"(?m)^  {target}\s+\S", target)

    def test_default_goal_is_explicit(self):
        with open(os.path.join(ROOT, "Makefile"), encoding="utf-8") as fh:
            self.assertIn(".DEFAULT_GOAL := build", fh.read())


if __name__ == "__main__":
    unittest.main()
```
Run: `.venv/bin/python3 -m unittest tools/ci/tests/test_make_help.py -v` → Expected: FAIL (`make: *** No rule to make target 'help'`).

- [ ] **Step 2: Implement**

Directly above the long `.PHONY: build run …` line (Makefile:393) add:
```make
# Explicit default goal (2026-09-29, CI gap plan Task 21; documentation-dx-17):
# bare `make` has always built the kernel because `build:` happened to be the
# first rule — now stated, so reordering the file cannot change it.
.DEFAULT_GOAL := build

.PHONY: help
help: ## List the documented make targets (annotate a rule with a trailing `## text` to list it)
	@awk 'BEGIN {FS = ":[^#]*## "} /^[a-zA-Z0-9_.-]+:[^=]*## / {printf "  %-30s %s\n", $$1, $$2}' $(MAKEFILE_LIST) | sort
```
Annotate the remaining core rules (Tasks 3, 5, 15, 16 annotated theirs):
```bash
python3 - <<'PY'
import re
from pathlib import Path
ANN = {
    "build": "Build the kernel ELF (KERNEL_PROFILE=debug|release|fast; NPU_FEATURE/DISPLAY_FEATURES/BOARD_FEATURE select features)",
    "run": "Boot in QEMU virt with the UART CLI in this terminal",
    "run-8s": "Bounded 8-second QEMU boot (macOS-safe smoke)",
    "smoke": "Boot and print the first serial lines",
    "run-hvf": "Boot under Apple HVF (falls back to TCG)",
    "run-llm": "Boot with the local LLM image",
    "test-medical-e2e": "QEMU: mTLS e2e for FHIR/MLLP/DICOM/IEEE-11073 listeners from host clients",
    "test-llm-selftest": "QEMU: NPU stub offload self-test",
    "test-nxgraph": "QEMU: NXGraph NPU-backend selftest",
    "test-nxgraph-fidelity": "Host: NXGraph compiler fidelity gate",
    "test-python": "MicroPython shim suite + GUI expect tests",
    "test-gui-python-ci": "Headless GUI Python suite",
    "test-flash-tools": "CI-safe flash tooling smoke test",
    "test-provision": "Provisioning tool unit tests",
    "audit": "All security-verification gates (host tests on the host tuple + bare-metal compiles)",
    "fuzz": "Deep deterministic parser fuzz sweep (FUZZ_ITERS=)",
    "verify-production-readiness": "Release gate (evidence-driven; see docs/PRODUCTION_READINESS.md)",
    "image-orangepi-5b-uboot": "Orange Pi 5B SD image (U-Boot boot path)",
    "image-orangepi-5b-llm": "Orange Pi 5B SD image with the local LLM (LLM_BOARD_FEATURE)",
}
p = Path("Makefile")
lines = p.read_text().split("\n")
found = set()
for i, line in enumerate(lines):
    m = re.match(r"^([a-zA-Z0-9_.-]+):(?!=)", line)
    if m and m.group(1) in ANN and "##" not in line:
        lines[i] = f"{line} ## {ANN[m.group(1)]}"
        found.add(m.group(1))
missing = set(ANN) - found
assert not missing, missing
p.write_text("\n".join(lines))
PY
```
(If the assertion names a target, that target already carries `##` or does not exist — check with `grep -n '^<target>:' Makefile` and drop it from `ANN`.)
`AGENTS.md`: line 47 `~150 kernel modules` → `~170 kernel modules`; line 110 `Makefile (~4800 lines, the primary task runner)` → `Makefile (~5,200 lines, the primary task runner; `make help` lists the documented targets)`. In **Testing**, item 1: replace the two commands with `cargo test --locked --target host-tuple --tests` and add: "`tests/real_modules.rs` mounts REAL security/kernel modules (crypto, audit via the recording shim `tests/support/audit_shim.rs`, keystore, auth, rng health, tls, allocators) — add new pure logic there or in kernel_unit_tests.rs, and never write a replica; `tools/ci/check_dead_inline_tests.py` fails on inline `#[test]`s no crate compiles." Replace "CI runs the same suite on `x86_64-unknown-linux-gnu` and enforces ≥ 70 % line coverage" with "CI runs every `[[test]]` crate on `ubuntu-24.04-arm` (the kernel bin is compiled for the host and needs aarch64); `tools/ci/coverage_gate.py` gates src-only coverage, ratchets the instrumented share of src/ and enforces ≥ 80 % on crypto.rs." Item 2: add "QEMU scenarios are prompt-driven via `tools/qemu_harness` (`make test-qemu-ci`); CI runs them plus `test-medical-e2e`. Reproduce the arm64 Linux CI locally with `make ci-linux-local`." In **Lint, format, and CI gates** add bullets: "pinned toolchain via `.github/actions/rust-pinned` (never `dtolnay/rust-toolchain@stable`); SHA-pinned actions (`tools/ci/check_workflow_policy.py`); feature matrix `tools/ci/feature_matrix.json` (every board bundle, medical-device, agentic-os); clippy warning ratchet `tools/ci/lint_ratchet.py`; tree hygiene `tools/ci/check_tree_hygiene.py`." `HANDBOOK.md` §14.2 table: add the row `| make help | List every documented make target |` and replace the `make test-host (alias)` row text with `cargo test-host` (`--target host-tuple`).

- [ ] **Step 3: Run and commit**

Run: `.venv/bin/python3 -m unittest discover -s tools/ci/tests -v` → Expected: all OK.
Run: `make` with no target on a clean tree prints the cargo build (default goal unchanged): `make -n | head -1` → Expected: `cargo build --profile dev --target aarch64-unknown-none` (plus feature args if set).
```bash
git add tools/ci/tests/test_make_help.py
git add -p Makefile AGENTS.md HANDBOOK.md
git commit -m "docs(make): add make help and an explicit default goal; document the CI

The 5,200-line Makefile had no help target and an implicit default goal.
make help lists annotated targets; AGENTS.md and HANDBOOK now describe the
pinned toolchain, host-tuple tests, real-module crate, QEMU harness, feature
matrix, coverage gate and lint ratchet, with current counts.

Refs: documentation-dx-17

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Board verification batch

One flash covers every on-silicon check this workstream needs. Build it only after Tasks 2, 3, 11 and 12 are merged (they are the only tasks that change kernel runtime code: generated demo clip, MicroPython source provenance, allocator accounting, SSH throttle refactor).

**Image recipe (host):**
```bash
git log --oneline -1                      # note the commit; the banner must show it without "-dirty"
make image-orangepi-5b-llm KERNEL_PROFILE=release
```
(the owner's standard LLM image recipe: `LLM_BOARD_FEATURE` default `board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace`, which Task 6 also compiles in CI). Flash with the owner's usual `make flash-*`/imager flow. Serial console per the owner's picocom setup. Prepare on a LAN host: `ssh-keygen -q -t ed25519 -N '' -f /tmp/ci_throwaway_ed25519`.

| # | Console / host command | Expected | Failure means |
|---|---|---|---|
| B1 | (boot) | banner `NexusAI OS: uart cli ready`; build id = the noted commit, no `-dirty` | Task 2 build-id refactor wrong (`build_support::build_id`) |
| B2 | `ls /assets` | `video_raw.bin` listed | Task 2 OUT_DIR clip not embedded/seeded |
| B3 | `python -c print(6*7)` | `42` | MicroPython from the pinned tree broken on silicon (Task 3) — compare `third_party/micropython` tree hash with the pin |
| B4 | `free` (right after boot) then again after one `llm infer hello` | `RAM (MiB)  total=… used=… pressure=N%` both times; `used` does not drop to 0 while the model is resident; pressure is not lower than on the previous image for the same state | allocator accounting fix (Task 11) mis-counts on target — capture both outputs |
| B5 | `sshd status` | `password=disabled  key-required=yes  throttled-ips=0` | SSH default policy regressed (Task 12) |
| B6 | host: `for i in 1 2 3 4; do ssh -i /tmp/ci_throwaway_ed25519 -o BatchMode=yes -o IdentitiesOnly=yes -o PreferredAuthentications=publickey -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null "root@$BOARD_IP" true; echo rc=$?; done` (`BOARD_IP` = the address `net status` prints on the board console) | four non-zero `rc=` lines | an unauthorised key authenticated — stop and escalate (CONSOLE/KEYS) |
| B7 | `sshd status` then `sshd throttle list` | `throttled-ips=1`; `sshd throttle ip=` followed by the B6 host's IPv4 address, `blocked_remaining=` between 200 and 300 s | throttle refactor (Task 12) lost the lockout on real TCP |
| B8 | `sshd throttle clear`, then log in with the provisioned operator key | `sshd throttle: cleared`; interactive prompt over SSH | clear path or normal key auth broken |

Record the serial log and host transcript under `docs/evidence/board/ci-truth-flash/` and add one entry per row to `docs/evidence/board/manifest.json` (`check`: `ci_truth_B1` … `ci_truth_B8`, `result`, `commit`, `image`, `log`). These entries are not among the Blocker-7 checks; FAULT/TIME/SOAK add theirs from their own flashes.

---

## Handoffs and out of scope

- **SUPPLY:** `cargo-deny` stays red until RUSTSEC-2023-0071 (rsa, Owner Decision 4) is resolved in `deny.toml` and the yanked `spin 0.9.8` is updated (`cargo update -p spin`); `tools/compliance/generate_sbom.sh` uses `cargo cyclonedx --output-pattern`, which current cargo-cyclonedx rejects (CI run 31730423392) — pin tool versions; pin the semgrep container by digest; board-image/OTA signing in `release.yml` (testing-ci-release-10), reproducible builds (-09), non-cargo SBOM components (-13), release gating on CI status (appendix testing-ci-release-v02), tests for build.rs branding emission (remainder of APPX:testing-ci-release-v06); choose the compiler for released images (Owner Decision 3).
- **TRUTH:** fictional `docs/compliance/COMPLIANCE_TEST_PLAN.md` results (testing-ci-release-05), UCF evidence-path checking (-11), LOG-001 automation status (-v05), remaining doc contradictions (-21). This plan edited only SDLC-005's note and SDLC-006.
- **AUDIT:** port the deleted replica test `cross_boot_seed_links_chain` (needs a `#[cfg(test)]` SEED reset in `audit.rs`, because `SEED_SET` is process-global and would break concurrent chain tests); flip `src/kernel/audit.rs` to `"enforce": true` in `tools/ci/coverage_thresholds.json` when ≥ 80 %; mount logging/metrics/mgmt_api.
- **KEYS:** Task 10's test provisions `tls_pinfile::PIN_VERIFY_KEY_ID`; when `KeyRole::PinManifestVerify` lands, update that constant and keep the test green; mount `signed_conf` in `tests/real_modules.rs`.
- **ENT:** extend the `kernel::rng` shim in `tests/real_modules.rs` when `rng::require_healthy/health_ok` exist; `rng/health.rs` now audits under test.
- **OTA:** mount `ota.rs` in `tests/real_modules.rs` (its imports — `arch::monotonic`, `security`, `cpufeatures::{sha256, hmac_sha256}` — are shimmable) with downgrade/replay/tries-exhausted tests (testing-ci-release-v03); add a two-boot scenario on the harness with a persistent disk.
- **NET / NETSTK:** mount the C-NET pure routing/ARP part; replace the replicas at `tests/kernel_unit_tests.rs:4637` (`apply_firewall`) and `:11511` (HPACK mirror) with real mounts; `weather.rs` dead tests.
- **KERNEL:** mount `uaccess.rs` (replace the mirror at `tests/kernel_unit_tests.rs:8747`), scheduler/vm/ipc/syscall/interrupts; remove `src/main.rs:1,8` crate-wide allows module by module and lower `tools/ci/lint_baseline.json` as warnings disappear.
- **FAULT:** mount supervisor/power/psci pure parts; QEMU reboot/shutdown/watchdog scenario with `QemuConsole.wait_exit`; record `watchdog_reset_recovers`, `panic_persists_reason_and_resets`, `reboot_command_resets` board evidence.
- **TIME:** replace `ntp.rs` (allow-listed dead tests) with C-TIME `wallclock.rs` host tests; record `wallclock_set_from_ntp`.
- **SOAK:** board-in-the-loop runner, archived logs in `docs/evidence/board/`, `thermal_trip_throttles`.
- **MED:** mount mllpd/dicom_scp/ieee11073d state machines; add C-STORE and malformed-PDU cases to `tools/medical_test_env/clients.py` (now run in CI by Task 16); `medimg.rs` dead tests.
- **AGENT:** split agent_control's pure policy and mount it; port `test-agent-workflows`/`-command-surface`/`-llm-remediation` expect scripts to `tools/qemu_harness/scenarios/` and add them to the Task 16 job loop; `sandbox/manifest.rs` dead tests.
- **EGRESS / CONSOLE / ROT / EFS2 / AI:** `server_pin.rs`+`webhook.rs`; RBAC replica (`tests/kernel_unit_tests.rs:7886`) → mount `rbac.rs`; `attestation.rs`; `disk_crypto.rs` (keystore now mountable); `ai_memory.rs` — each deletes its allowlist line.
- **PYGUI:** run the MicroPython suite against the device `mpconfigport` profile instead of the unix `standard` variant, and add a real `gui.py` smoke (python-runtime-gui-11 remainder).
- **BOARD:** fix any board-profile compile break the feature matrix exposes; pure register-math splits for MMIO drivers (drivers-hardware-22).
- **COMPLY:** turn the threat-model/retention staleness warnings into failures with a waiver file (testing-ci-release-20 remainder); retention storage-tier check (placeholder job deleted in Task 5).
- **Deferred here:** fuzz corpus persistence and new fuzz targets (testing-ci-release-08 — not assigned to this workstream); Dependabot/Renovate (appendix testing-ci-release-v05); moving the 45 root expect/sh harnesses under `tests/qemu/` (grandfathered; each move is a Makefile edit best done by the owning workstream when it ports the script to the harness).

## Open decisions for the owner

1. **Restore GitHub Actions.** No job has run since June 2026 ("recent account payments have failed"); before that every Rust job failed. Recommendation: restore billing. arm64 standard runners are free-tier-eligible in private repos since 2026-01-29 (2 vCPU) ([GitHub changelog](https://github.blog/changelog/2026-01-29-arm64-standard-runners-are-now-available-in-private-repositories/)); budget roughly 60-90 runner-minutes per push with the feature matrix, or restrict `feature-matrix`/`qemu` to `pull_request` and `main`. Until then, `make ci-linux-local` is the verification of record.
2. **MicroPython vendoring model.** Implemented as pinned upstream v1.22.2 + in-repo patch with a tree-hash check. Alternative: a fork on GitHub as a submodule. Recommendation: keep the patch model (reviewable diff, no external fork to maintain, no `.gitmodules`/submodule churn).
3. **Compiler for released images.** CI builds MicroPython with Ubuntu's aarch64-linux-gnu-gcc 13; shipped images use Homebrew aarch64-elf-gcc 15.2 on the Mac. CI therefore proves compilability, not binary identity. Recommendation: SUPPLY adopts one pinned bare-metal toolchain (Arm GNU Toolchain `aarch64-none-elf`, version + sha256) for both release builds and the Mac.
4. **RUSTSEC-2023-0071 (rsa "Marvin").** `cargo-deny` fails on it. `rsa` is used only to verify server signatures in `src/kernel/tls_client.rs:1534-1590` (public-key operations; Marvin targets private-key decryption timing). Recommendation: a `deny.toml` ignore entry citing that analysis and SOC2 CC7.1, re-reviewed each release (SUPPLY implements).
5. **Stray files.** Task 19 deletes 45 unreferenced one-offs. `src/kernel/medimg.py` and `src/kernel/webhook.py` are CODEOWNERS-listed, so they stay grandfathered. Recommendation: move them to `micropython_port/examples/` in a follow-up.
6. **Coverage floor if the honest number is below 70 %.** Recommendation: commit the measured floor (Task 13 Step 3) and let it ratchet upward. Keeping 70 % would block every merge until KERNEL/NET/OTA land their mounts.

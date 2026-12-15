# Hardware Entropy on RK3588 and Fail-Closed RNG Health Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every long-term key on the Orange Pi 5B is generated from a healthy hardware entropy source, after a passing crypto power-on self-test, or the device refuses. HIPAA builds halt. Nothing silently degrades to a timer seed.

**Architecture:** `kernel::rng` becomes a thin kernel shell over four pure, host-mountable modules:
- `rng/health.rs`: SP 800-90B RCT/APT, now spec-conformant.
- `rng/drbg.rs`: ChaCha20 DRBG with a SHA-256 reseed extractor and fast key erasure.
- `rng/policy.rs`: source classification, the fail-closed key policy and the boot gate.
- `rng/jitter.rs`: a CPU-jitter collector. It is secondary and never credited.

Hardware entropy comes from two sources. The first is the RK3588 `TRNG_NS` block at `0xFE378000`, driven by the new `drivers/trng_rk3588.rs`, which is register-compatible with mainline Linux `rockchip-rng.c`. The second is ARM FEAT_RNG where the CPU has it. `src/main.rs` explicitly runs a KAT pass (`kernel/crypto_kat.rs`) and then `rng::init_entropy()`, before any key consumer. The boot gate then halts HIPAA builds that lack a healthy hardware source. Long-term key call sites go through `rng::try_getrandom()` / `rng::require_healthy()`.

**Tech Stack:** Rust `no_std` (core/alloc), `sha2`/`hmac`/`aes-gcm`/`chacha20poly1305`/`ed25519-dalek`/`x25519-dalek` (already in `Cargo.toml`), `spin::Mutex`, volatile MMIO, QEMU `virt` (`-cpu max` exposes FEAT_RNG under TCG), Python 3 for evidence tooling.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md`: findings `security-crypto-trust-05`, `-06`, `-07` and `-v05`; top-15 gap #6 (review lines 76 and 124); Tier-1 sequencing item 6 (line 170). Also `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

## Global Constraints

- **Work in a dedicated git worktree.** Use superpowers:using-git-worktrees with branch `gap/ent-entropy` from `main` HEAD. The main tree carries other people's staged changes in `Makefile`, `src/main.rs`, `src/kernel/cli.rs`, `src/drivers/mod.rs`, `tests/kernel_unit_tests.rs`, `HANDBOOK.md` and `README.md`, so `git add <file>` there would commit their work.
- **Line numbers are from the main working tree on 2026-09-29.** Always locate an edit by the quoted anchor text.
- **The kernel is `no_std`.** New kernel code uses `core`/`alloc` only. The files `rng/health.rs`, `rng/drbg.rs`, `rng/policy.rs`, `rng/jitter.rs`, `drivers/trng_rk3588.rs` (pure half) and `kernel/crypto_kat.rs` must contain no `crate::` paths outside `#[cfg(not(test))]` / `#[cfg(target_os = "none")]` blocks, so that `tests/kernel_unit_tests.rs` can `#[path]`-mount them.
- **RK3588 hardware access** is compiled only under `#[cfg(feature = "soc-rk3588")]` (module gate) plus `#[cfg(target_os = "none")]` (MMIO half). QEMU and HVF builds never touch `0xFE378000`.
- **Every RK3588 register value in this plan comes from mainline Linux** (`drivers/char/hw_random/rockchip-rng.c` and `arch/arm64/boot/dts/rockchip/rk3588-base.dtsi`, cited in Task 6) and is marked **board-verify** until the Board verification batch passes.
- **HVF builds default to `gate=warn`** (`cfg!(feature = "hvf-runtime")`). Apple hosts do not advertise FEAT_RNG (`sysctl hw.optional.arm.FEAT_RNG` is an unknown OID on the M4 Pro dev host), and HVF images are never shipped.
- **`COMPLIANCE_*_CONTROLS.md`, `docs/compliance/SOUP_REGISTER.md` and the other `ucf_export.py` outputs are generated.** Edit `docs/compliance/UCF_CONTROLS.yaml`, `risks.yaml` or `SOUP_ANNOTATIONS.yaml`, then run `python3 tools/compliance/ucf_export.py --emit` (and `python3 tools/compliance/generate_soup.py` for SOUP). Never hand-edit the outputs.
- **Never enable danger flags.** That means `npu-high-dram-model-heap`, `smp-secondary-tasks` and `*-stub-blobs`.
- **Security-relevant new config** (the two build knobs) carries a comment that cites SOC2 CC7.1, ISO 27001 A.8.24 and IEC 81001-5-1 §5.4.5.
- **Comments are dense and dated** ("2026-09-29, gap review security-crypto-trust-0x"). Keep existing incident notes intact.
- **Host tests** run with `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`.
- **Kernel compile gates** after each kernel-touching task:
  - `cargo check --target aarch64-unknown-none --no-default-features`
  - `cargo check --target aarch64-unknown-none --features board-orangepi-5b`
  - `cargo check --target aarch64-unknown-none --no-default-features --features qemu-hvf`
- **Disk usage.** The disk is at 94 %. Build in the worktree's own `target/` and run `cargo clean -p nexusai` (not a full clean) if space runs out.
- **Commits** are small, use conventional-commit messages, and end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- **Board steps** are collected in the Board verification batch. No task may require a board flash to be accepted except Task 13's final status flip.

## Review Focus

1. **RK3588 TRNG misbehaviour.** Wrong version, a clock or reset that is held, a seed that never completes, or a ready bit that never sets must return an error within a bounded poll and always write `CTRL=NOP`. It must never hang the boot. Tests: Task 6 `init_rejects_wrong_version_without_writing`, `init_times_out_while_reseeding`, `read_256_times_out_but_still_closes`. The board breadcrumb `rng: probing rk3588 trng @0xfe378000` makes a bus hang attributable.
2. **Boot-order regression.** Nothing may draw randomness before the explicit `init_entropy()`. Tests:
   - Task 9 `rng_init_precedes_every_key_consumer` checks the static order in `src/main.rs`.
   - `make test-rng` asserts `pre-init-draws=0` at runtime.
   - The lazy path prints the caller's `file:line`.
3. **Health-test calibration and false trips.**
   - The cutoffs must equal the SP 800-90B formulas (Task 2 `cutoffs_match_sp800_90b`).
   - APT windows must not overlap (Task 2 `apt_windows_do_not_overlap`).
   - A 1 MiB full-entropy stream must not trip (Task 3 `one_mib_of_drbg_output_passes_health_tests`). This matters because `rng raw 1048576` runs on the board.
4. **Policy leaks.** A jitter-only source, a failed or not-run POST, or a `warn` build must never count as HIPAA-grade. Tests: Task 4 `policy_matrix_is_fail_closed` covers every combination. The `make test-rng` negative boot on `-cpu cortex-a72` must print the FATAL line and never reach the CLI.
5. **DRBG state reuse or backtracking.** Tests (Task 3):
   - `fill_rotates_key_fast_key_erasure`
   - `consecutive_fills_differ_and_reseed_diverges`
   - `drbg_regression_vector`, which pins the exact stream against a Python reference.

## Findings covered

| Finding | Sev | Status in current tree (verified 2026-09-29) | Task(s) |
|---|---|---|---|
| security-crypto-trust-05 | blocker | **confirmed.**<br>• `src/kernel/rng/mod.rs:327-365`: `init_entropy` mixes `read_arm_trng().unwrap_or(0)` ×4 with CNTVCT and a stack address.<br>• `:111-120`: `read_arm_trng` returns `None` without FEAT_RNG. Cortex-A76/A55 are Armv8.2 and lack it.<br>• `:372-376`: the only caller is the lazy call inside `getrandom`. The `src/kernel/fs.rs:166` hit is a doc comment.<br>• `src/kernel/cpufeatures.rs:190`: `has_rng()` has zero callers.<br>• `Makefile:109`: `QEMU_CPU ?= -cpu cortex-a72`.<br>• `grep -rn '0xfe37\|trng' src/` finds no RK3588 TRNG driver.<br>• `docs/compliance/CRYPTO_MODULE_STATEMENT.md:46,165` claim FEAT_RNG is the key entropy source.<br>• Additional false claim: `docs/compliance/SOUP_ANNOTATIONS.yaml:65-69` says the getrandom crate has "no backend registered". In fact `src/main.rs:31-45` registers `__getrandom_custom`. | 1, 3, 5, 6, 8, 9, 10, 12, 13 |
| security-crypto-trust-06 | medium | **confirmed, and worse than reported.**<br>• `rng/mod.rs:14-23`: the header claims `getrandom` output feeds the monitor. It does not (`:372-404`).<br>• `:171-181`: `feed_health_monitor` is called only from `read_arm_trng`, so it is never called on RK3588.<br>• No caller outside `rng/` reads `HEALTH_MONITOR`.<br>• `health.rs:244-246` still says "Currently not wired".<br>• `docs/compliance/THREAT_MODEL.md:47` claims "fails closed".<br>• New: `health.rs:40-46` uses a **sliding** 1024-sample APT with C=53. SP 800-90B §4.4.2 specifies non-overlapping W=512 for byte sources, where C=16 at H=8 and α=2⁻³⁰. Exact CRITBINOM gives 22 even for W=1024.<br>• New: `health.rs:160` trips the RCT at `run > C`, but §4.4.1 trips at B ≥ C. Both errors make the monitor more lenient than documented. | 1, 2, 8, 9, 13 |
| security-crypto-trust-07 | medium | **confirmed** (exposure bounded by the review's downgrade). `src/drivers/wifi_rk3588.rs:1713-1728` seeds a Galois LFSR with the constant `0xDEAD_BEEF_CAFE_1234` for `session.snonce`. There is no CSPRNG call in the file. The path is still a scaffold, because the header at `:1-20` states the AP6275P has no data path. | 11 |
| security-crypto-trust-v05 | low | **confirmed.** No selftest/KAT exists in `src/kernel/crypto.rs`, `tls.rs` or `rng/`. `CRYPTO_MODULE_STATEMENT.md:214-219` delegates KATs to upstream crate CI and defers POST. `:95` (§3.2 item 5) lists POST as FIPS-track work. | 7, 9, 13 |

No appendix findings were triaged to ENT.

## Contracts

### Produced: C-ENTROPY (owner ENT)

The contract signatures below are adapted from the sketch, for three reasons:
- `init_entropy` returns `EntropySource` as sketched.
- `RngError` gains `SelfTestFailed` and `HardwareReadFailed`.
- A fallible `try_getrandom` is added, because the existing infallible `getrandom` stays for session and nonce callers (TLS ephemerals, ISNs, DNS ids). A DRBG seeded from a source that later trips remains as strong as its last good seed (SP 800-90A). Only *new credit* and *long-term keys* are refused.

```rust
// src/kernel/rng/mod.rs  (kernel-only: asm + MMIO + globals)
pub fn init_entropy() -> EntropySource;                 // explicit call in kmain; safe to repeat (reseeds)
pub fn entropy_ready() -> bool;                          // init ran AND source != None
pub fn health_ok() -> bool;                              // SP 800-90B monitor for hardware bytes is Ok
pub fn require_healthy() -> Result<(), RngError>;        // POST pass + health ok + seeded + (HIPAA && gate=halt ⇒ hardware source)
pub fn try_getrandom(buf: &mut [u8]) -> Result<(), RngError>; // require_healthy()? then getrandom; never lazily inits
pub fn getrandom(buf: &mut [u8]);                        // unchanged, infallible (session/nonce material)
pub fn source() -> EntropySource;
pub fn status_line() -> alloc::string::String;           // "rng: source=… health=… post=… …"
pub fn run_post() -> Result<u8, &'static str>;           // crypto_kat::run_all with kernel hooks; sticky on failure
pub fn boot_gate_decision(hipaa_mode: bool) -> BootGateDecision;
pub fn hipaa_entropy_failure() -> Option<&'static str>;
pub use drbg::chacha20_block;                            // path `rng::chacha20_block` kept (fs.rs:289)

// src/kernel/rng/policy.rs  (pure, host-mountable)
#[repr(u8)] pub enum EntropySource { None = 0, JitterOnly = 1, ArmRndr = 2, Rk3588Trng = 3, ArmRndrAndRk3588Trng = 4 }
pub enum RngError { NotSeeded, HealthTripped, NoHardwareSource, SelfTestFailed, HardwareReadFailed }
pub enum GateMode { Halt, Warn }
pub enum PostState { NotRun, Pass, Fail(&'static str) }
pub enum BootGateDecision { Continue, ContinueDegraded(RngError), Halt(RngError) }
pub fn long_term_key_policy(source: EntropySource, health_ok: bool, post: PostState, hipaa_mode: bool, gate: GateMode) -> Result<(), RngError>;
pub fn getrandom_error_code(e: RngError) -> u32;         // getrandom-0.2 custom range (1<<31)+(1<<30)+code
```

Consumer rule for KEYS, ROT, CONSOLE, NETSTK and anyone who generates a key that outlives a session: call `crate::kernel::rng::try_getrandom(&mut key)` and map `RngError` into your own error type. The `?` form works for functions that return `Result<_, RngError>`. Do not call `getrandom` for long-term keys. The RustCrypto and sunset paths that use the `getrandom` crate are already gated through `__getrandom_custom` (Task 8).

### Consumed

- **C-UCFCHECK (owner TRUTH):** Tasks 1 and 13 edit `UCF_CONTROLS.yaml` and must pass `python3 tools/compliance/ucf_export.py --check`. This is a soft dependency: the plan works with today's `--check`, and TRUTH's stricter check only validates it harder.
- **C-FAULT is deliberately not consumed.** The entropy gate halts with `wfe` exactly like the provisioned-seed gate (`src/main.rs:2453-2480`). A reset would only boot-loop, because the entropy source does not change across resets. See Handoffs.

## File Structure

| File | Action | Single responsibility |
|---|---|---|
| `src/kernel/rng/health.rs` | rewrite | SP 800-90B §4.4 RCT + non-overlapping APT, parameterised cutoffs, two static monitors (hardware H=8, jitter H=1). |
| `src/kernel/rng/drbg.rs` | create | ChaCha20 block function (moved from `mod.rs`) and the `ChaChaDrbg` state machine: SHA-256 reseed extractor, fast key erasure, reseed interval. |
| `src/kernel/rng/policy.rs` | create | `EntropySource`/`RngError`/`GateMode`/`PostState`, classification, the fail-closed key policy, the boot-gate decision, the status line and getrandom error codes. |
| `src/kernel/rng/jitter.rs` | create | CPU-timing-jitter sampler over an injected clock. It is health-tested, hashed into 32 bytes and never credited. |
| `src/kernel/rng/mod.rs` | rewrite | Kernel shell: global DRBG, source gathering (FEAT_RNG, RK3588 TRNG, jitter), explicit init, periodic hardware reseed, C-ENTROPY API, raw hardware reads, POST bookkeeping. |
| `src/drivers/trng_rk3588.rs` | create | RK3588 `TRNG_NS` register map. Pure init/read sequence over a `TrngRegs` trait, stuck-block test, and the `target_os = "none"` MMIO binding. |
| `src/drivers/mod.rs` | modify | `#[cfg(feature = "soc-rk3588")] pub mod trng_rk3588;` |
| `src/kernel/crypto_kat.rs` | create | Known-answer tests for SHA-256 (crate and accelerated), HMAC (crate and accelerated), AES-256-GCM, ChaCha20-Poly1305, Ed25519, X25519 and the ChaCha20 block. |
| `src/kernel/mod.rs` | modify | `pub mod crypto_kat;` |
| `src/main.rs` | modify | Fail-closed `__getrandom_custom`; the POST + `init_entropy` + boot-gate block after the RK3588 CRU clock bring-up. |
| `src/kernel/cli.rs` | modify | `rng status|selftest|raw <n>` command, the command table and the Advisory delegation tier. |
| `src/kernel/security_config.rs` | modify | `hipaa_failure_reason()` also reports entropy/POST failure. |
| `src/kernel/fs.rs`, `src/kernel/auth/mfa.rs`, `src/kernel/auth/step_up.rs`, `src/kernel/disk_crypto.rs` | modify | Long-term key draws go through `try_getrandom`. |
| `src/drivers/wifi_rk3588.rs` | modify | SNonce comes from `try_getrandom` instead of the constant LFSR. |
| `build.rs` | modify | `rerun-if-env-changed` + validated passthrough for `NEXUSAI_ENTROPY_GATE` and `NEXUSAI_RK3588_TRNG`. |
| `Makefile` | modify | `QEMU_CPU ?= -cpu max`; new `test-rng` target. |
| `tools/medical_test_env/run_e2e.sh` | modify | Default `QEMU_CPU` becomes `-cpu max`. |
| `tests/kernel_unit_tests.rs` | modify | Mount the real pure modules and delete the `rng_health_monitor_tests` replica. New test modules cover the DRBG, policy, jitter, TRNG and KAT, plus the call-site lint. |
| `tools/rng_capture.py`, `tests/python/test_rng_capture.py`, `tests/python/run_python_tests.sh` | create/modify | Board evidence: extract `rng raw` output and compute the SP 800-90B §6.3.1 MCV min-entropy estimate. |
| `docs/compliance/UCF_CONTROLS.yaml`, `risks.yaml`, `SOUP_ANNOTATIONS.yaml`, `THREAT_MODEL.md`, `CRYPTO_MODULE_STATEMENT.md`, `READINESS_ASSESSMENT.md`, `HANDBOOK.md` | modify | Truthful current state (Task 1), the design as built (Task 13), and the board-evidence flip. |

---

### Task 1: Stop the false entropy claims now (docs truth)

**Files:**
- Modify: `docs/compliance/UCF_CONTROLS.yaml` (RNG-001 at lines 693-721, RNG-002 at 723-760)
- Modify: `docs/compliance/THREAT_MODEL.md:47`
- Modify: `docs/compliance/CRYPTO_MODULE_STATEMENT.md:46,165,218,219`
- Modify: `docs/compliance/READINESS_ASSESSMENT.md:82`
- Modify: `docs/compliance/risks.yaml` (R-009 around lines 230-250)
- Modify: `docs/compliance/SOUP_ANNOTATIONS.yaml:65-69`
- Regenerate: `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/ISO27001_SOA.md`, `IEC62304_TRACEABILITY.csv`, `RISK_TREATMENT_PLAN.md`, `docs/compliance/SOUP_REGISTER.md`

**Interfaces:** Consumes C-UCFCHECK. Produces none.

- [ ] **Step 1: Write the failing check.** Run:
  ```bash
  grep -n 'status: implemented' docs/compliance/UCF_CONTROLS.yaml | awk -F: '$1>=693 && $1<=760'
  grep -n 'fails closed' docs/compliance/THREAT_MODEL.md
  ```
  Expected today: two `status: implemented` lines (RNG-001 and RNG-002) and the `fails closed` line 47. Each of these is a claim the code does not support.

- [ ] **Step 2: Edit RNG-001 `implementation`, `evidence_artifact` and `current_state`.** Replace the RNG-001 `implementation:` block text with:
  ```yaml
  implementation: |
    `src/kernel/rng/mod.rs`: ChaCha20 DRBG seeded from ARM FEAT_RNG (RNDRRS/RNDR)
    when the CPU implements it; the getrandom crate is routed to it through the
    `__getrandom_custom` hook in `src/main.rs`.
  ```
  Replace `evidence_artifact:` with `["src/kernel/rng/mod.rs", "src/main.rs"]`. Replace `current_state:` with:
  ```yaml
  current_state:
    status: partial
    notes: "Gap review 2026-09-29 security-crypto-trust-05: the shipping RK3588 (Cortex-A76/A55, Armv8.2) and the default QEMU cortex-a72 do NOT implement FEAT_RNG, so the DRBG seed there is CNTVCT + a stack address only; there is no RK3588 TRNG driver, init_entropy() has no explicit caller and cpufeatures::has_rng() is never consulted. Remediation: docs/superpowers/plans/2026-09-29-gap-entropy.md."
    references: ["src/kernel/rng/mod.rs", "docs/superpowers/plans/2026-09-29-gap-entropy.md"]
  ```

- [ ] **Step 3: Edit RNG-002.** Replace `implementation:` with:
  ```yaml
  implementation: |
    `src/kernel/rng/health.rs` RCT + APT (observation-only today — see current_state).
  ```
  Replace `evidence_artifact:` with `["src/kernel/rng/health.rs"]`. Replace `current_state:` with:
  ```yaml
  current_state:
    status: partial
    notes: "Gap review 2026-09-29 security-crypto-trust-06: (a) observation-only — no caller reads HEALTH_MONITOR.state(), getrandom keeps emitting after a trip; (b) fed only by FEAT_RNG reads, i.e. never on RK3588; (c) more lenient than SP 800-90B §4.4 — sliding 1024-sample APT with C=53 and RCT tripping at B>C (spec for H=8, alpha=2^-30: non-overlapping W=512, APT C=16, RCT C=5 at B>=C). Remediation: docs/superpowers/plans/2026-09-29-gap-entropy.md."
    references: ["src/kernel/rng/health.rs", "docs/superpowers/plans/2026-09-29-gap-entropy.md"]
  ```

- [ ] **Step 4: Edit THREAT_MODEL.md line 47.** Replace the whole bullet `- The hardware RNG (ARM FEAT_RNG) is functional unless RNG-002's SP 800-90B health monitor trips, in which case the device fails closed.` with:
  ```markdown
  - The hardware entropy source is functional. **Current state (2026-09-29, gap review security-crypto-trust-05/06):** on the RK3588 the kernel has no hardware entropy source yet (Cortex-A76/A55 lack FEAT_RNG; the RK3588 TRNG is not driven) and the RNG-002 health monitor is observation-only, so the device does **not** fail closed on an entropy fault. UCF RNG-001/RNG-002 are `partial`; remediation in `docs/superpowers/plans/2026-09-29-gap-entropy.md`.
  ```

- [ ] **Step 5: Edit CRYPTO_MODULE_STATEMENT.md.**
  - In row 8 at line 46, replace the "Rationale" cell with: `Primary entropy source for nonces, salts and keys **only on CPUs that implement FEAT_RNG** (QEMU -cpu max, Armv8.5+). The RK3588's Cortex-A76/A55 do not: there the seed is currently timer + stack only (gap review 2026-09-29 security-crypto-trust-05, remediation plan docs/superpowers/plans/2026-09-29-gap-entropy.md).` Change the reference cell to `src/kernel/rng/mod.rs`.
  - At line 165, replace "which reads ARMv8.5 FEAT_RNG." with "which is a ChaCha20 DRBG seeded from FEAT_RNG where present (not on RK3588 — see §2.1 row 8).".
  - At line 218, replace the status cell `Planned.` with `Implemented but observation-only and fed only by FEAT_RNG (UCF RNG-002 partial).`
  - At line 219, append ` No on-device KATs exist today (gap review security-crypto-trust-v05).` to the status cell.

- [ ] **Step 6: Edit READINESS_ASSESSMENT.md:82.** Append this sentence to the bullet: ` **Correction 2026-09-29:** the APT/RCT cutoffs are more lenient than SP 800-90B §4.4 (see UCF RNG-002 notes) and nothing gates on the monitor; RNG-002 is partial.`

- [ ] **Step 7: Edit risks.yaml R-009.**
  - `vulnerability:` becomes `"no hardware entropy source on RK3588 (no FEAT_RNG, TRNG not driven); SP 800-90B monitor observation-only and miscalibrated; single timer-derived seed on the flagship board"`.
  - `notes:` becomes `"Gap review 2026-09-29 security-crypto-trust-05/06: residual is NOT reduced until docs/superpowers/plans/2026-09-29-gap-entropy.md lands and the 5B board batch passes."`.
  - Leave the numeric fields untouched.

- [ ] **Step 8: Edit SOUP_ANNOTATIONS.yaml `getrandom`.**
  - `intended_use:` becomes `"getrandom-crate entropy for RustCrypto/sunset (x25519/ed25519 keygen, SSH kex); routed to kernel::rng via the custom backend __getrandom_custom in src/main.rs"`.
  - `anomalies:` becomes `"custom backend registered (src/main.rs __getrandom_custom); until the ENT plan lands it returns DRBG output even when no hardware entropy was ever gathered (gap review 2026-09-29 security-crypto-trust-05)"`.
  - `evaluation:` becomes `"Direct dependency with features=['custom']; all draws go through kernel::rng"`.

- [ ] **Step 9: Regenerate and check.**
  ```bash
  python3 tools/compliance/ucf_export.py --emit
  python3 tools/compliance/ucf_export.py --check
  python3 tools/compliance/generate_soup.py
  git diff --stat
  ```
  Expected: `--check` exits 0. The diff touches the edited sources and their generated outputs. If `SOUP_REGISTER.md` shows unrelated rows changing (Cargo.lock drift from other work), revert `SOUP_REGISTER.md` with `git checkout -- docs/compliance/SOUP_REGISTER.md`, commit only the annotation, and note the pending regeneration in the commit body.

- [ ] **Step 10: Commit.**
  ```bash
  git add docs/compliance/UCF_CONTROLS.yaml docs/compliance/THREAT_MODEL.md docs/compliance/CRYPTO_MODULE_STATEMENT.md docs/compliance/READINESS_ASSESSMENT.md docs/compliance/risks.yaml docs/compliance/SOUP_ANNOTATIONS.yaml docs/compliance/SOUP_REGISTER.md COMPLIANCE_*_CONTROLS.md docs/compliance/ISO27001_SOA.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md
  git commit -m "docs(compliance): mark RNG-001/RNG-002 partial and retract fail-closed entropy claims

  Gap review 2026-09-29 security-crypto-trust-05/06: RK3588 has no hardware
  entropy source in the kernel and the SP 800-90B monitor is observation-only
  and more lenient than the spec. Plan: docs/superpowers/plans/2026-09-29-gap-entropy.md

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 2: Spec-conformant SP 800-90B health monitor, mounted for real

**Files:**
- Rewrite: `src/kernel/rng/health.rs` (all 317 lines)
- Modify: `tests/kernel_unit_tests.rs`. Delete `mod rng_health_monitor_tests { … }` (lines 6693-6820, the local replica). Add the `rng_pure` mount after `use rkvdec::vdpu381 as rkvdec_vdpu381;` (line 123).
- Test: the in-module `#[cfg(test)] mod tests` of `health.rs`, which now runs because the file is mounted.

**Interfaces:** Produces `HealthMonitor::{new, with_params, state, is_ok, total_samples, feed, force_trip, reset}`, the constants `APT_WINDOW: u32 = 512`, `RCT_CUTOFF = 5`, `APT_CUTOFF = 16`, `JITTER_RCT_CUTOFF = 31`, `JITTER_APT_CUTOFF = 325`, and the statics `HEALTH_MONITOR` and `JITTER_HEALTH_MONITOR`. `rng/mod.rs:171-181` (`feed_health_monitor`) keeps compiling unchanged.

- [ ] **Step 1: Mount the real module and delete the replica.** In `tests/kernel_unit_tests.rs`, delete the entire block from `mod rng_health_monitor_tests {` through its closing `}` (currently 6693-6820). Leave the SP-2 banner comment above `mod session_timeout_tests` alone. After the line `use rkvdec::vdpu381 as rkvdec_vdpu381;`, insert:
  ```rust
  // Real rng pure modules (ENT, gap review 2026-09-29 security-crypto-trust-06):
  // mounted under a `rng_pure` parent so `super::health` inside jitter.rs
  // resolves exactly as in the kernel (`crate::kernel::rng::*`).  Replaces the
  // local re-implementation that used to live in `rng_health_monitor_tests`,
  // which tested a copy rather than the shipped code.
  #[allow(dead_code)]
  #[path = "."]
  mod rng_pure {
      #[path = "../src/kernel/rng/health.rs"]
      pub mod health;
  }
  ```

- [ ] **Step 2: Write the failing tests.** Replace the `#[cfg(test)] mod tests { … }` block at the end of `src/kernel/rng/health.rs` (lines 253-317) with:
  ```rust
  #[cfg(test)]
  mod tests {
      use super::*;

      /// 2⁻³⁰ — the false-positive rate every cutoff in this file targets.
      const ALPHA: f64 = 1.0 / 1_073_741_824.0;

      /// P(X ≥ c) for X ~ Binomial(n, p), accumulated in f64 from an
      /// iteratively updated pmf (exact enough near 1e-9; see plan Task 2).
      fn binom_upper_tail(n: u32, p: f64, c: u32) -> f64 {
          let mut pmf = (1.0 - p).powi(n as i32);
          let mut tail = 0.0;
          for k in 0..=n {
              if k > 0 {
                  pmf = pmf * f64::from(n - k + 1) / f64::from(k) * p / (1.0 - p);
              }
              if k >= c {
                  tail += pmf;
              }
          }
          tail
      }

      #[test]
      fn cutoffs_match_sp800_90b() {
          // APT: C = 1 + CRITBINOM(W, 2^-H, 1-α)  ⇔  tail(C) ≤ α < tail(C-1).
          assert!(binom_upper_tail(APT_WINDOW, 1.0 / 256.0, APT_CUTOFF) <= ALPHA);
          assert!(binom_upper_tail(APT_WINDOW, 1.0 / 256.0, APT_CUTOFF - 1) > ALPHA);
          assert!(binom_upper_tail(APT_WINDOW, 0.5, JITTER_APT_CUTOFF) <= ALPHA);
          assert!(binom_upper_tail(APT_WINDOW, 0.5, JITTER_APT_CUTOFF - 1) > ALPHA);
          // RCT: C = 1 + ceil(30 / H).
          assert_eq!(RCT_CUTOFF, 1 + (30 + 8 - 1) / 8);
          assert_eq!(JITTER_RCT_CUTOFF, 1 + 30);
          assert_eq!(APT_WINDOW, 512);
      }

      #[test]
      fn uniform_cycle_stays_ok() {
          let m = HealthMonitor::new();
          for i in 0..100_000u32 {
              m.feed((i & 0xFF) as u8);
          }
          assert_eq!(m.state(), HealthState::Ok);
          assert_eq!(m.total_samples(), 100_000);
      }

      #[test]
      fn rct_trips_exactly_at_cutoff() {
          let m = HealthMonitor::new();
          for _ in 0..(RCT_CUTOFF - 1) {
              m.feed(0x42);
          }
          assert_eq!(m.state(), HealthState::Ok);
          m.feed(0x42); // B == C
          assert_eq!(m.state(), HealthState::Tripped);
      }

      /// Next filler byte: never 0xAA, never equal to the previous filler.
      fn filler(state: &mut u8) -> u8 {
          loop {
              *state = state.wrapping_add(1);
              if *state != 0xAA {
                  return *state;
              }
          }
      }

      #[test]
      fn apt_trips_exactly_at_cutoff() {
          let m = HealthMonitor::new();
          let mut f = 0u8;
          m.feed(0xAA); // A, B = 1
          for _ in 0..(APT_CUTOFF - 2) {
              m.feed(filler(&mut f));
              m.feed(0xAA);
          }
          assert_eq!(m.state(), HealthState::Ok); // B = C - 1
          m.feed(filler(&mut f));
          m.feed(0xAA); // B = C
          assert_eq!(m.state(), HealthState::Tripped);
      }

      #[test]
      fn apt_windows_do_not_overlap() {
          // 2 × (C-1) occurrences of A spread over two windows must NOT trip:
          // a sliding or cumulative counter (the pre-2026-09-29 bug) would.
          let m = HealthMonitor::new();
          let mut f = 0u8;
          for _window in 0..2 {
              let mut fed = 0u32;
              m.feed(0xAA);
              fed += 1;
              for _ in 0..(APT_CUTOFF - 2) {
                  m.feed(filler(&mut f));
                  m.feed(0xAA);
                  fed += 2;
              }
              while fed < APT_WINDOW {
                  m.feed(filler(&mut f));
                  fed += 1;
              }
          }
          assert_eq!(m.state(), HealthState::Ok);
      }

      #[test]
      fn jitter_params_tolerate_bias_but_not_stuck() {
          let m = HealthMonitor::with_params(
              "test_jitter",
              JITTER_RCT_CUTOFF,
              APT_WINDOW,
              JITTER_APT_CUTOFF,
          );
          for i in 0..4096u32 {
              m.feed(0x10 + (i & 1) as u8); // 50 % one value — fine at H = 1
          }
          assert_eq!(m.state(), HealthState::Ok);
          for _ in 0..JITTER_RCT_CUTOFF {
              m.feed(0x77);
          }
          assert_eq!(m.state(), HealthState::Tripped);
      }

      #[test]
      fn force_trip_and_reset() {
          let m = HealthMonitor::new();
          m.force_trip();
          assert!(!m.is_ok());
          m.feed(0x01); // counted, not evaluated
          assert_eq!(m.total_samples(), 1);
          m.reset();
          assert!(m.is_ok());
          assert_eq!(m.total_samples(), 0);
      }

      #[test]
      fn monitors_are_independent() {
          let a = HealthMonitor::new();
          let b = HealthMonitor::new();
          a.force_trip();
          assert!(b.is_ok());
      }
  }
  ```

- [ ] **Step 3: Run and watch it fail.**
  ```bash
  cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_pure
  ```
  Expected: compile errors `no function or associated item named 'with_params'`, `cannot find value 'JITTER_APT_CUTOFF'`, `no method named 'force_trip'` and mismatched `APT_WINDOW` type.

- [ ] **Step 4: Implement.** Replace everything above the `#[cfg(test)]` line of `src/kernel/rng/health.rs` with:
  ```rust
  //! NIST SP 800-90B online entropy-source health tests (UCF: RNG-002).
  //!
  //! Implements the two continuous tests of SP 800-90B §4.4 exactly as the
  //! standard specifies them (rewritten 2026-09-29, gap review
  //! security-crypto-trust-06):
  //!
  //! - **Repetition Count Test (§4.4.1)** — B is the length of the current run
  //!   of identical samples (first sample included); FAIL when B ≥ C,
  //!   C = 1 + ceil(-log2(α) / H).
  //! - **Adaptive Proportion Test (§4.4.2)** — NON-overlapping windows of W
  //!   samples (W = 512 for non-binary sources).  A = first sample of the
  //!   window, B = occurrences of A in the window (A included); FAIL when
  //!   B ≥ C, C = 1 + CRITBINOM(W, 2^-H, 1 - α).
  //!
  //! α = 2⁻³⁰.  Cutoffs were computed with exact rational CRITBINOM (python
  //! `math.comb` + `fractions.Fraction`) and are re-derived in f64 by the
  //! host test `cutoffs_match_sp800_90b`:
  //!
  //! | Monitor                          | H / sample | RCT C | APT W | APT C |
  //! |----------------------------------|------------|-------|-------|-------|
  //! | HEALTH_MONITOR (FEAT_RNG, TRNG)  | 8          | 5     | 512   | 16    |
  //! | JITTER_HEALTH_MONITOR (Δt byte)  | 1          | 31    | 512   | 325   |
  //!
  //! History: until 2026-09-29 the APT used a SLIDING 1024-sample window with
  //! C = 53 (labelled "Table 1" but not derivable from the formula — even
  //! W = 1024 gives C = 22) and the RCT tripped only at B > C.  Both made the
  //! monitor far more lenient than documented, and the sliding window
  //! multiplied the false-positive rate on long raw captures.
  //!
  //! State is sticky: once tripped it stays tripped until `reset()` (§4.4 —
  //! silent recovery would mask a persistent fault).  Consumers gate through
  //! `rng::health_ok()` / `rng::require_healthy()` (rng/mod.rs).
  //!
  //! Frameworks: NIST SP 800-90B §4.4, FIPS 140-3 IG 10.3.A, SOC2 CC7.2,
  //!             ISO 27001 A.8.24, IEC 81001-5-1 §5.4.5.
  //!
  //! Audit integration: transitions emit a `ConfigChange` audit event against
  //! the monitor's resource name.  When this file is `#[path]`-mounted by
  //! tests/kernel_unit_tests.rs (`cfg(test)`) the audit hook is compiled out.

  use core::cell::UnsafeCell;
  use core::sync::atomic::{AtomicU8, Ordering};

  #[cfg(not(test))]
  use crate::kernel::audit::{AuditAction, AuditResult, AUDIT_LOG};

  /// APT window for non-binary (byte) samples — SP 800-90B §4.4.2.
  pub const APT_WINDOW: u32 = 512;
  /// RCT cutoff, full-entropy byte source: C = 1 + ceil(30 / 8) = 5.
  pub const RCT_CUTOFF: u32 = 5;
  /// APT cutoff, H = 8, W = 512, α = 2⁻³⁰: C = 16.
  pub const APT_CUTOFF: u32 = 16;
  /// RCT cutoff for the jitter collector (H = 1 bit per delta byte): C = 31.
  pub const JITTER_RCT_CUTOFF: u32 = 31;
  /// APT cutoff, H = 1, W = 512, α = 2⁻³⁰: C = 325.
  pub const JITTER_APT_CUTOFF: u32 = 325;

  /// Health monitor state.
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum HealthState {
      /// All tests within thresholds.
      Ok,
      /// Reserved for future heuristics — not currently emitted.
      Warn,
      /// An SP 800-90B test (or a source-specific continuous test via
      /// `force_trip`) fired.  Sticky until `reset()`.
      Tripped,
  }

  impl HealthState {
      fn as_u8(self) -> u8 {
          match self {
              HealthState::Ok => 0,
              HealthState::Warn => 1,
              HealthState::Tripped => 2,
          }
      }
      fn from_u8(v: u8) -> Self {
          match v {
              1 => HealthState::Warn,
              2 => HealthState::Tripped,
              _ => HealthState::Ok,
          }
      }
  }

  struct Inner {
      rct_last: u8,
      rct_run: u32,
      rct_have_first: bool,
      apt_first: u8,
      apt_count: u32,
      apt_seen: u32,
      total_samples: u64,
  }

  impl Inner {
      const fn new() -> Self {
          Self {
              rct_last: 0,
              rct_run: 0,
              rct_have_first: false,
              apt_first: 0,
              apt_count: 0,
              apt_seen: 0,
              total_samples: 0,
          }
      }
  }

  /// Online SP 800-90B health monitor (RCT + non-overlapping APT).
  pub struct HealthMonitor {
      resource: &'static str,
      rct_cutoff: u32,
      apt_window: u32,
      apt_cutoff: u32,
      inner: UnsafeCell<Inner>,
      state: AtomicU8,
  }

  // SAFETY: samples are fed from one context at a time — the boot core during
  // `rng::init_entropy`, periodic reseeds and `rng raw` (secondaries run only
  // the llm_workers mailbox; AGENTS.md `smp-secondary-tasks`).  `state` is
  // atomic so any core may read it.
  unsafe impl Sync for HealthMonitor {}

  impl HealthMonitor {
      /// Monitor for full-entropy hardware bytes (FEAT_RNG, RK3588 TRNG).
      pub const fn new() -> Self {
          Self::with_params("rng_health", RCT_CUTOFF, APT_WINDOW, APT_CUTOFF)
      }

      /// Monitor with explicit cutoffs (see the table in the module docs).
      pub const fn with_params(
          resource: &'static str,
          rct_cutoff: u32,
          apt_window: u32,
          apt_cutoff: u32,
      ) -> Self {
          Self {
              resource,
              rct_cutoff,
              apt_window,
              apt_cutoff,
              inner: UnsafeCell::new(Inner::new()),
              state: AtomicU8::new(0),
          }
      }

      /// Current state.  A single atomic load.
      pub fn state(&self) -> HealthState {
          HealthState::from_u8(self.state.load(Ordering::Acquire))
      }

      /// `true` while no test has fired.
      pub fn is_ok(&self) -> bool {
          self.state() == HealthState::Ok
      }

      /// Samples observed since the last `reset()` (informational).
      pub fn total_samples(&self) -> u64 {
          // SAFETY: single feeding context (see `unsafe impl Sync`); a torn
          // read would only mis-report an informational counter.
          unsafe { (*self.inner.get()).total_samples }
      }

      /// Feed one sample.  Once tripped, samples are counted but not
      /// evaluated (sticky state per §4.4).
      pub fn feed(&self, byte: u8) {
          // SAFETY: single feeding context (see `unsafe impl Sync`).
          let inner = unsafe { &mut *self.inner.get() };
          inner.total_samples = inner.total_samples.saturating_add(1);
          if self.state() == HealthState::Tripped {
              return;
          }

          // §4.4.1 Repetition Count Test.
          let rct_fail = if !inner.rct_have_first {
              inner.rct_last = byte;
              inner.rct_run = 1;
              inner.rct_have_first = true;
              false
          } else if byte == inner.rct_last {
              inner.rct_run = inner.rct_run.saturating_add(1);
              inner.rct_run >= self.rct_cutoff
          } else {
              inner.rct_last = byte;
              inner.rct_run = 1;
              false
          };

          // §4.4.2 Adaptive Proportion Test, non-overlapping windows.
          let apt_fail = if inner.apt_seen == 0 {
              inner.apt_first = byte;
              inner.apt_count = 1;
              inner.apt_seen = 1;
              false
          } else {
              inner.apt_seen += 1;
              if byte == inner.apt_first {
                  inner.apt_count += 1;
              }
              let fail = inner.apt_count >= self.apt_cutoff;
              if inner.apt_seen >= self.apt_window {
                  inner.apt_seen = 0;
              }
              fail
          };

          if rct_fail || apt_fail {
              self.transition_to(HealthState::Tripped);
          }
      }

      /// A source-specific continuous test (e.g. the RK3588 TRNG stuck-block
      /// check in drivers::trng_rk3588) failed: trip without a sample.
      pub fn force_trip(&self) {
          self.transition_to(HealthState::Tripped);
      }

      /// Reset to `Ok` and clear all test state.
      pub fn reset(&self) {
          // SAFETY: single feeding context (see `unsafe impl Sync`).
          unsafe {
              *self.inner.get() = Inner::new();
          }
          self.transition_to(HealthState::Ok);
      }

      fn transition_to(&self, new_state: HealthState) {
          let prev = self.state.swap(new_state.as_u8(), Ordering::AcqRel);
          if prev != new_state.as_u8() {
              #[cfg(not(test))]
              {
                  let result = match new_state {
                      HealthState::Ok => AuditResult::Success,
                      HealthState::Warn | HealthState::Tripped => AuditResult::Failure,
                  };
                  AUDIT_LOG.log(crate::kernel::audit::AuditEntry {
                      timestamp: 0,
                      user_id: 0,
                      action: AuditAction::ConfigChange,
                      resource: self.resource,
                      result,
                      data_hash: u32::from(new_state.as_u8()),
                      prev_entry_hash: [0u8; 32],
                  });
              }
          }
      }
  }

  /// Monitor for every hardware entropy byte (FEAT_RNG + RK3588 TRNG).
  /// Wired in rng/mod.rs (`read_arm_trng`, `gather_rk3588_trng`).
  pub static HEALTH_MONITOR: HealthMonitor = HealthMonitor::new();

  /// Monitor for the CPU-jitter collector (rng/jitter.rs), H = 1 calibration.
  pub static JITTER_HEALTH_MONITOR: HealthMonitor = HealthMonitor::with_params(
      "rng_jitter_health",
      JITTER_RCT_CUTOFF,
      APT_WINDOW,
      JITTER_APT_CUTOFF,
  );
  ```

- [ ] **Step 5: Run the tests.**
  ```bash
  cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_pure
  ```
  Expected: `test result: ok.` with 8 tests under `rng_pure::health::tests` passing and 0 failed.

- [ ] **Step 6: Kernel compile gates.** Run the three `cargo check` commands from Global Constraints. Expected: all finish without errors (warnings allowed).

- [ ] **Step 7: Commit.**
  ```bash
  git add src/kernel/rng/health.rs tests/kernel_unit_tests.rs
  git commit -m "fix(rng): make SP 800-90B health tests spec-conformant and test the real module

  RCT now trips at B>=C and the APT uses non-overlapping W=512 windows with
  C=16 (H=8) - the old sliding 1024 window with C=53 was far more lenient
  than documented. Adds a jitter-calibrated monitor (H=1) and force_trip().
  The host suite mounts src/kernel/rng/health.rs instead of a replica.
  Gap review 2026-09-29 security-crypto-trust-06.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 3: Pure ChaCha20 DRBG core with SHA-256 reseed and fast key erasure

**Files:**
- Create: `src/kernel/rng/drbg.rs`
- Modify: `tests/kernel_unit_tests.rs` (add `drbg` to `mod rng_pure`; append `mod rng_drbg_tests` at the end of the file)
- Do not modify `src/kernel/rng/mod.rs` yet. Task 8 moves `chacha20_block` there to a re-export. Until then the kernel does not declare `pub mod drbg;`, so `drbg.rs` is host-only for one task.

**Interfaces:** Produces `drbg::chacha20_block(&[u32; 8], u64, u64, &mut [u32; 16])` (identical semantics to `rng/mod.rs:210`), `drbg::ChaChaDrbg::{new, reseed, fill, needs_reseed, reseeds, bytes_since_reseed}`, `drbg::RESEED_INTERVAL_BYTES: u64 = 1 << 20`, and `#[cfg(test)] key_words()`.

- [ ] **Step 1: Write the failing tests.** Add to `mod rng_pure` (after `pub mod health;`):
  ```rust
      #[path = "../src/kernel/rng/drbg.rs"]
      pub mod drbg;
  ```
  Append to the end of `tests/kernel_unit_tests.rs`:
  ```rust
  mod rng_drbg_tests {
      //! ENT Task 3 — src/kernel/rng/drbg.rs (UCF RNG-001).
      use super::rng_pure::drbg::{chacha20_block, ChaChaDrbg, RESEED_INTERVAL_BYTES};
      use super::rng_pure::health::{HealthMonitor, HealthState};

      fn hex(s: &str) -> Vec<u8> {
          (0..s.len())
              .step_by(2)
              .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
              .collect()
      }

      #[test]
      fn chacha20_block_matches_rfc7539_2_3_2() {
          // RFC 7539 §2.3.2 mapped onto the kernel's 64-bit counter/nonce
          // layout: state[12..16] = 1, 0x09000000, 0x4a000000, 0.
          let mut key = [0u32; 8];
          for (i, w) in key.iter_mut().enumerate() {
              let b = (4 * i) as u32;
              *w = b | ((b + 1) << 8) | ((b + 2) << 16) | ((b + 3) << 24);
          }
          let mut out = [0u32; 16];
          chacha20_block(&key, 0x0900_0000_0000_0001, 0x0000_0000_4a00_0000, &mut out);
          assert_eq!(
              out,
              [
                  0xe4e7f110, 0x15593bd1, 0x1fdd0f50, 0xc47120a3, 0xc7f4d1c7, 0x0368c033,
                  0x9aaa2204, 0x4e6cd4c3, 0x466482d2, 0x09aa9f07, 0x05d7c214, 0xa2028bd9,
                  0xd19c12b5, 0xb94e16de, 0xe883d0cb, 0x4e3c50a2,
              ]
          );
      }

      #[test]
      fn drbg_regression_vector() {
          // Pinned against the Python reference in the ENT plan (Task 3).
          let mut d = ChaChaDrbg::new();
          d.reseed(b"nexusai-kat");
          let mut a = [0u8; 64];
          d.fill(&mut a);
          assert_eq!(
              a.to_vec(),
              hex("a963a7b04f2e98a58db5f29aa36bb20c95249776c966a0240136540608d83d3ef2d2c84a8fba6395caed6ebff51f8513014983d4e83db880f64c1c11cea89ff4")
          );
          let mut b = [0u8; 32];
          d.fill(&mut b);
          assert_eq!(
              b.to_vec(),
              hex("9467e308963c4e73bc733aa73add379ee1b1e4ffd2221c4ca36bf0e910ebb7c3")
          );
      }

      #[test]
      fn fill_rotates_key_fast_key_erasure() {
          let mut d = ChaChaDrbg::new();
          d.reseed(b"fke");
          let k0 = d.key_words();
          d.fill(&mut [0u8; 16]);
          assert_ne!(d.key_words(), k0);
      }

      #[test]
      fn consecutive_fills_differ_and_reseed_diverges() {
          let mut a = ChaChaDrbg::new();
          let mut b = ChaChaDrbg::new();
          a.reseed(b"same");
          b.reseed(b"same");
          let (mut x1, mut x2, mut y1) = ([0u8; 48], [0u8; 48], [0u8; 48]);
          a.fill(&mut x1);
          a.fill(&mut x2);
          b.fill(&mut y1);
          assert_ne!(x1, x2);
          assert_eq!(x1, y1);
          b.reseed(b"extra");
          let (mut x3, mut y2) = ([0u8; 48], [0u8; 48]);
          a.fill(&mut x3);
          b.fill(&mut y2);
          assert_ne!(x3, y2);
      }

      #[test]
      fn needs_reseed_after_interval() {
          let mut d = ChaChaDrbg::new();
          d.reseed(b"s");
          assert!(!d.needs_reseed());
          let mut buf = vec![0u8; RESEED_INTERVAL_BYTES as usize];
          d.fill(&mut buf);
          assert!(d.needs_reseed());
          d.reseed(b"t");
          assert!(!d.needs_reseed());
          assert_eq!(d.reseeds(), 2);
          assert_eq!(d.bytes_since_reseed(), 0);
      }

      #[test]
      fn one_mib_of_drbg_output_passes_health_tests() {
          // Guards the board `rng raw 1048576` capture against false trips.
          let mut d = ChaChaDrbg::new();
          d.reseed(b"health-soak");
          let mut buf = vec![0u8; 1 << 20];
          d.fill(&mut buf);
          let m = HealthMonitor::new();
          for b in buf {
              m.feed(b);
          }
          assert_eq!(m.state(), HealthState::Ok);
      }
  }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_drbg_tests`. Expected: `error: couldn't read .../src/kernel/rng/drbg.rs` (file not found).

- [ ] **Step 3: Implement `src/kernel/rng/drbg.rs`.**
  ```rust
  //! ChaCha20 DRBG core for `kernel::rng` — pure, host-mountable (no `crate::`).
  //!
  //! Replaces the pre-2026-09-29 design (gap review security-crypto-trust-05)
  //! in which `mix_entropy` XOR-ed LCG-spread 64-bit seeds into a key that
  //! started from compile-time constants and was never rotated after output:
  //!
  //! * **Reseed** = SHA-256 extractor over (domain ‖ old key ‖ nonce ‖ counter
  //!   ‖ len ‖ material); the nonce is a second SHA-256 of the new key.  Mixing
  //!   can never lower the entropy already in the state.
  //! * **Output** = ChaCha20 (RFC 7539 block function, original 64-bit
  //!   counter / 64-bit nonce layout — the same one fs.rs:289 uses).
  //! * **Fast key erasure** (Bernstein, "Fast-key-erasure random-number
  //!   generators", 2017): after every `fill` one extra block replaces the key,
  //!   so a later state compromise cannot reconstruct earlier output.
  //! * **Reseed interval** `RESEED_INTERVAL_BYTES` — rng/mod.rs re-reads the
  //!   hardware source when `needs_reseed()`.
  //!
  //! Frameworks: NIST SP 800-90A §8.6 (reseed), SOC2 CC6.1, ISO 27001 A.8.24.

  use sha2::{Digest, Sha256};
  use zeroize::Zeroize;

  /// Hardware reseed interval (bytes of output).
  pub const RESEED_INTERVAL_BYTES: u64 = 1 << 20;

  /// ChaCha20 "expand 32-byte k" constant words.
  const CHACHA20_CONST: [u32; 4] = [0x6170_7865, 0x3320_646e, 0x7962_2d32, 0x6b20_6574];

  #[inline(always)]
  fn quarter_round(w: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
      w[a] = w[a].wrapping_add(w[b]);
      w[d] ^= w[a];
      w[d] = w[d].rotate_left(16);
      w[c] = w[c].wrapping_add(w[d]);
      w[b] ^= w[c];
      w[b] = w[b].rotate_left(12);
      w[a] = w[a].wrapping_add(w[b]);
      w[d] ^= w[a];
      w[d] = w[d].rotate_left(8);
      w[c] = w[c].wrapping_add(w[d]);
      w[b] ^= w[c];
      w[b] = w[b].rotate_left(7);
  }

  /// One 512-bit ChaCha20 block.  `key` = 8 LE words, `counter` → words
  /// 12..13, `nonce` → words 14..15.  Semantics identical to the function
  /// previously at rng/mod.rs:210 (moved here 2026-09-29).
  pub fn chacha20_block(key: &[u32; 8], counter: u64, nonce: u64, out: &mut [u32; 16]) {
      let state = [
          CHACHA20_CONST[0],
          CHACHA20_CONST[1],
          CHACHA20_CONST[2],
          CHACHA20_CONST[3],
          key[0],
          key[1],
          key[2],
          key[3],
          key[4],
          key[5],
          key[6],
          key[7],
          (counter & 0xFFFF_FFFF) as u32,
          (counter >> 32) as u32,
          (nonce & 0xFFFF_FFFF) as u32,
          (nonce >> 32) as u32,
      ];
      let mut w = state;
      for _ in 0..10 {
          quarter_round(&mut w, 0, 4, 8, 12);
          quarter_round(&mut w, 1, 5, 9, 13);
          quarter_round(&mut w, 2, 6, 10, 14);
          quarter_round(&mut w, 3, 7, 11, 15);
          quarter_round(&mut w, 0, 5, 10, 15);
          quarter_round(&mut w, 1, 6, 11, 12);
          quarter_round(&mut w, 2, 7, 8, 13);
          quarter_round(&mut w, 3, 4, 9, 14);
      }
      for i in 0..16 {
          out[i] = w[i].wrapping_add(state[i]);
      }
  }

  /// DRBG state.  The kernel holds exactly one behind a `spin::Mutex`.
  pub struct ChaChaDrbg {
      key: [u32; 8],
      nonce: u64,
      counter: u64,
      bytes_since_reseed: u64,
      reseeds: u64,
  }

  impl ChaChaDrbg {
      /// Unseeded state (all-zero key).  Callers must `reseed` before use;
      /// rng/mod.rs guarantees this via `init_entropy`.
      pub const fn new() -> Self {
          Self {
              key: [0; 8],
              nonce: 0,
              counter: 0,
              bytes_since_reseed: 0,
              reseeds: 0,
          }
      }

      /// Fold `material` into the state through SHA-256.
      pub fn reseed(&mut self, material: &[u8]) {
          let mut h = Sha256::new();
          h.update(b"nexusai-rng-reseed-v1");
          for w in self.key.iter() {
              h.update(w.to_le_bytes());
          }
          h.update(self.nonce.to_le_bytes());
          h.update(self.counter.to_le_bytes());
          h.update((material.len() as u64).to_le_bytes());
          h.update(material);
          let mut digest = h.finalize();
          let mut k = [0u8; 32];
          k.copy_from_slice(&digest);
          digest.as_mut_slice().zeroize();
          for (i, w) in self.key.iter_mut().enumerate() {
              *w = u32::from_le_bytes([k[4 * i], k[4 * i + 1], k[4 * i + 2], k[4 * i + 3]]);
          }
          let mut hn = Sha256::new();
          hn.update(b"nexusai-rng-nonce-v1");
          hn.update(k);
          let n = hn.finalize();
          let mut nb = [0u8; 8];
          nb.copy_from_slice(&n[..8]);
          self.nonce = u64::from_le_bytes(nb);
          k.zeroize();
          self.counter = 0;
          self.bytes_since_reseed = 0;
          self.reseeds = self.reseeds.saturating_add(1);
      }

      /// Fill `out`, then rotate the key (fast key erasure).
      pub fn fill(&mut self, out: &mut [u8]) {
          let mut block = [0u32; 16];
          let mut bytes = [0u8; 64];
          for chunk in out.chunks_mut(64) {
              chacha20_block(&self.key, self.counter, self.nonce, &mut block);
              self.counter = self.counter.wrapping_add(1);
              for (i, w) in block.iter().enumerate() {
                  bytes[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
              }
              chunk.copy_from_slice(&bytes[..chunk.len()]);
          }
          chacha20_block(&self.key, self.counter, self.nonce, &mut block);
          self.counter = self.counter.wrapping_add(1);
          self.key.copy_from_slice(&block[..8]);
          block.zeroize();
          bytes.zeroize();
          self.bytes_since_reseed = self.bytes_since_reseed.saturating_add(out.len() as u64);
      }

      /// `true` once `RESEED_INTERVAL_BYTES` have been emitted since the last reseed.
      pub fn needs_reseed(&self) -> bool {
          self.bytes_since_reseed >= RESEED_INTERVAL_BYTES
      }

      /// Number of `reseed` calls so far (the initial seeding included).
      pub fn reseeds(&self) -> u64 {
          self.reseeds
      }

      /// Bytes emitted since the last reseed.
      pub fn bytes_since_reseed(&self) -> u64 {
          self.bytes_since_reseed
      }

      /// Test-only view of the key (fast-key-erasure test).
      #[cfg(test)]
      pub fn key_words(&self) -> [u32; 8] {
          self.key
      }
  }
  ```

- [ ] **Step 4: Run the tests.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_drbg_tests`. Expected: 6 passed, 0 failed.

- [ ] **Step 5: Commit.**
  ```bash
  git add src/kernel/rng/drbg.rs tests/kernel_unit_tests.rs
  git commit -m "feat(rng): add pure ChaCha20 DRBG with SHA-256 reseed and fast key erasure

  Host-mounted and pinned by RFC 7539 section 2.3.2 plus a Python-reference
  regression vector. Not yet wired into kernel::rng (ENT Task 8).
  Gap review 2026-09-29 security-crypto-trust-05.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 4: Pure entropy policy (classification, fail-closed key policy, boot gate, status line)

**Files:**
- Create: `src/kernel/rng/policy.rs`
- Modify: `tests/kernel_unit_tests.rs` (add `policy` to `mod rng_pure`; append `mod rng_policy_tests`)

**Interfaces:** Produces the `policy.rs` half of C-ENTROPY (see the Contracts section) and the `RngStatus` struct.

- [ ] **Step 1: Write the failing tests.** Add to `mod rng_pure`:
  ```rust
      #[path = "../src/kernel/rng/policy.rs"]
      pub mod policy;
  ```
  Append:
  ```rust
  mod rng_policy_tests {
      //! ENT Task 4 — src/kernel/rng/policy.rs (UCF RNG-001/RNG-002).
      use super::rng_pure::policy::*;

      const SOURCES: [EntropySource; 5] = [
          EntropySource::None,
          EntropySource::JitterOnly,
          EntropySource::ArmRndr,
          EntropySource::Rk3588Trng,
          EntropySource::ArmRndrAndRk3588Trng,
      ];
      const POSTS: [PostState; 3] = [PostState::NotRun, PostState::Pass, PostState::Fail("x25519")];

      #[test]
      fn classify_prefers_hardware_and_never_credits_jitter_as_hardware() {
          assert_eq!(classify(true, true, true), EntropySource::ArmRndrAndRk3588Trng);
          assert_eq!(classify(true, false, false), EntropySource::ArmRndr);
          assert_eq!(classify(false, true, false), EntropySource::Rk3588Trng);
          assert_eq!(classify(false, false, true), EntropySource::JitterOnly);
          assert_eq!(classify(false, false, false), EntropySource::None);
          assert!(!EntropySource::JitterOnly.is_hardware());
          for s in SOURCES {
              assert_eq!(EntropySource::from_u8(s as u8), s);
          }
      }

      #[test]
      fn policy_matrix_is_fail_closed() {
          for s in SOURCES {
              for health in [false, true] {
                  for post in POSTS {
                      for hipaa in [false, true] {
                          for gate in [GateMode::Halt, GateMode::Warn] {
                              let r = long_term_key_policy(s, health, post, hipaa, gate);
                              let ok_expected = post == PostState::Pass
                                  && health
                                  && s != EntropySource::None
                                  && (!hipaa || gate == GateMode::Warn || s.is_hardware());
                              assert_eq!(r.is_ok(), ok_expected, "{s:?} {health} {post:?} {hipaa} {gate:?}");
                              let g = boot_gate(s, health, post, hipaa, gate);
                              let strict = long_term_key_policy(s, health, post, hipaa, GateMode::Halt);
                              match g {
                                  BootGateDecision::Continue => assert!(strict.is_ok()),
                                  BootGateDecision::Halt(_) => {
                                      assert!(strict.is_err() && hipaa && gate == GateMode::Halt)
                                  }
                                  BootGateDecision::ContinueDegraded(_) => {
                                      assert!(strict.is_err() && !(hipaa && gate == GateMode::Halt))
                                  }
                              }
                          }
                      }
                  }
              }
          }
      }

      #[test]
      fn policy_error_precedence() {
          assert_eq!(
              long_term_key_policy(EntropySource::None, false, PostState::Fail("sha256"), true, GateMode::Halt),
              Err(RngError::SelfTestFailed)
          );
          assert_eq!(
              long_term_key_policy(EntropySource::ArmRndr, false, PostState::Pass, true, GateMode::Halt),
              Err(RngError::HealthTripped)
          );
          assert_eq!(
              long_term_key_policy(EntropySource::JitterOnly, true, PostState::Pass, true, GateMode::Halt),
              Err(RngError::NoHardwareSource)
          );
          assert_eq!(
              long_term_key_policy(EntropySource::ArmRndr, true, PostState::NotRun, true, GateMode::Halt),
              Err(RngError::NotSeeded)
          );
          assert_eq!(
              hipaa_entropy_failure(EntropySource::JitterOnly, true, PostState::Pass),
              Some(RngError::NoHardwareSource.as_str())
          );
          assert_eq!(hipaa_entropy_failure(EntropySource::Rk3588Trng, true, PostState::Pass), None);
      }

      #[test]
      fn gate_mode_defaults_to_halt() {
          assert_eq!(gate_mode(None, false), GateMode::Halt);
          assert_eq!(gate_mode(Some("halt"), false), GateMode::Halt);
          assert_eq!(gate_mode(Some("WARN"), false), GateMode::Halt); // exact value only
          assert_eq!(gate_mode(Some("warn"), false), GateMode::Warn);
          assert_eq!(gate_mode(None, true), GateMode::Warn); // hvf-runtime dev builds
      }

      #[test]
      fn getrandom_error_codes_are_in_custom_range() {
          for e in [
              RngError::NotSeeded,
              RngError::HealthTripped,
              RngError::NoHardwareSource,
              RngError::SelfTestFailed,
              RngError::HardwareReadFailed,
          ] {
              let c = getrandom_error_code(e);
              assert!(c > GETRANDOM_CUSTOM_START && c < GETRANDOM_CUSTOM_START + 16);
          }
          assert_eq!(GETRANDOM_CUSTOM_START, 0xC000_0000);
      }

      #[test]
      fn status_line_format_is_stable() {
          let s = RngStatus {
              source: EntropySource::Rk3588Trng,
              health_ok: true,
              jitter_ok: false,
              post: PostState::Pass,
              gate: GateMode::Halt,
              pre_init_draws: 0,
              reseeds: 1,
              hw_reseeds: 0,
              health_samples: 64,
              trng_version: Some(0x46bc),
          };
          assert_eq!(
              status_line(&s),
              "rng: source=rk3588-trng health=ok post=pass jitter=fail gate=halt pre-init-draws=0 reseeds=1 hw-reseeds=0 health-samples=64 trng=0x46bc"
          );
          let t = RngStatus { post: PostState::Fail("ed25519"), health_ok: false, trng_version: None, ..s };
          assert!(status_line(&t).contains("health=TRIPPED post=FAIL:ed25519"));
          assert!(status_line(&t).ends_with("trng=absent"));
      }
  }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_policy_tests`. Expected: `couldn't read .../src/kernel/rng/policy.rs`.

- [ ] **Step 3: Implement `src/kernel/rng/policy.rs`.**
  ```rust
  //! Entropy-source classification and the fail-closed key-generation policy
  //! for `kernel::rng` — pure, host-mountable (no `crate::` paths).
  //!
  //! Gap review 2026-09-29 security-crypto-trust-05/06: the kernel used to
  //! seed every key from CNTVCT + a stack address on the RK3588 and never
  //! consulted its health monitor.  The rules here decide, from facts gathered
  //! by rng/mod.rs, whether a long-term key may be generated and whether a
  //! HIPAA boot may continue.  Controls: UCF RNG-001, RNG-002, RNG-003;
  //! SOC2 CC6.1/CC7.1, ISO 27001 A.8.24, IEC 81001-5-1 §5.4.5.

  use alloc::format;
  use alloc::string::String;

  /// Which entropy sources seeded the DRBG at the last `init_entropy`.
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  #[repr(u8)]
  pub enum EntropySource {
      /// Nothing usable: no hardware source and the jitter collector failed.
      None = 0,
      /// Only CPU timing jitter — mixed, never credited as hardware.
      JitterOnly = 1,
      /// ARM FEAT_RNG (RNDRRS/RNDR).
      ArmRndr = 2,
      /// RK3588 TRNG_NS (drivers::trng_rk3588).
      Rk3588Trng = 3,
      /// Both hardware sources.
      ArmRndrAndRk3588Trng = 4,
  }

  impl EntropySource {
      pub fn from_u8(v: u8) -> Self {
          match v {
              1 => EntropySource::JitterOnly,
              2 => EntropySource::ArmRndr,
              3 => EntropySource::Rk3588Trng,
              4 => EntropySource::ArmRndrAndRk3588Trng,
              _ => EntropySource::None,
          }
      }

      pub fn is_hardware(self) -> bool {
          matches!(
              self,
              EntropySource::ArmRndr | EntropySource::Rk3588Trng | EntropySource::ArmRndrAndRk3588Trng
          )
      }

      pub fn label(self) -> &'static str {
          match self {
              EntropySource::None => "none",
              EntropySource::JitterOnly => "jitter-only",
              EntropySource::ArmRndr => "arm-rndr",
              EntropySource::Rk3588Trng => "rk3588-trng",
              EntropySource::ArmRndrAndRk3588Trng => "arm-rndr+rk3588-trng",
          }
      }
  }

  /// Classify from per-source success flags (hardware flags already include
  /// the health verdict).
  pub fn classify(rndr_ok: bool, trng_ok: bool, jitter_ok: bool) -> EntropySource {
      match (rndr_ok, trng_ok) {
          (true, true) => EntropySource::ArmRndrAndRk3588Trng,
          (true, false) => EntropySource::ArmRndr,
          (false, true) => EntropySource::Rk3588Trng,
          (false, false) => {
              if jitter_ok {
                  EntropySource::JitterOnly
              } else {
                  EntropySource::None
              }
          }
      }
  }

  /// Why long-term key material was refused.
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum RngError {
      NotSeeded,
      HealthTripped,
      NoHardwareSource,
      SelfTestFailed,
      HardwareReadFailed,
  }

  impl RngError {
      pub fn as_str(self) -> &'static str {
          match self {
              RngError::NotSeeded => "rng: not seeded (init_entropy/POST have not run)",
              RngError::HealthTripped => "rng: SP 800-90B health test tripped",
              RngError::NoHardwareSource => "rng: no hardware entropy source (required in HIPAA mode)",
              RngError::SelfTestFailed => "rng: crypto power-on self-test failed",
              RngError::HardwareReadFailed => "rng: hardware entropy read failed",
          }
      }

      pub fn code(self) -> u32 {
          match self {
              RngError::NotSeeded => 1,
              RngError::HealthTripped => 2,
              RngError::NoHardwareSource => 3,
              RngError::SelfTestFailed => 4,
              RngError::HardwareReadFailed => 5,
          }
      }
  }

  /// getrandom 0.2 `Error::CUSTOM_START` — custom backends report codes above it.
  pub const GETRANDOM_CUSTOM_START: u32 = (1 << 31) + (1 << 30);

  /// Error code returned from `__getrandom_custom` (src/main.rs).
  pub fn getrandom_error_code(e: RngError) -> u32 {
      GETRANDOM_CUSTOM_START + e.code()
  }

  /// Boot-gate strictness.  `Warn` exists only for dev images (HVF, or an
  /// explicit `NEXUSAI_ENTROPY_GATE=warn` build) and makes
  /// `security_config::hipaa_failure_reason()` report non-compliance.
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum GateMode {
      Halt,
      Warn,
  }

  impl GateMode {
      pub fn label(self) -> &'static str {
          match self {
              GateMode::Halt => "halt",
              GateMode::Warn => "warn",
          }
      }
  }

  /// `build_env` = `option_env!("NEXUSAI_ENTROPY_GATE")`; only the exact
  /// value "warn" relaxes the gate (fail-closed on typos).
  pub fn gate_mode(build_env: Option<&str>, hvf_runtime: bool) -> GateMode {
      if hvf_runtime || build_env == Some("warn") {
          GateMode::Warn
      } else {
          GateMode::Halt
      }
  }

  /// Result of the crypto power-on self-test (kernel::crypto_kat).
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum PostState {
      NotRun,
      Pass,
      Fail(&'static str),
  }

  /// May a key that outlives a session be generated now?
  pub fn long_term_key_policy(
      source: EntropySource,
      health_ok: bool,
      post: PostState,
      hipaa_mode: bool,
      gate: GateMode,
  ) -> Result<(), RngError> {
      match post {
          PostState::Fail(_) => return Err(RngError::SelfTestFailed),
          PostState::NotRun => return Err(RngError::NotSeeded),
          PostState::Pass => {}
      }
      if !health_ok {
          return Err(RngError::HealthTripped);
      }
      if source == EntropySource::None {
          return Err(RngError::NotSeeded);
      }
      if hipaa_mode && gate == GateMode::Halt && !source.is_hardware() {
          return Err(RngError::NoHardwareSource);
      }
      Ok(())
  }

  /// What kmain does right after `init_entropy`.
  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum BootGateDecision {
      Continue,
      ContinueDegraded(RngError),
      Halt(RngError),
  }

  pub fn boot_gate(
      source: EntropySource,
      health_ok: bool,
      post: PostState,
      hipaa_mode: bool,
      gate: GateMode,
  ) -> BootGateDecision {
      match long_term_key_policy(source, health_ok, post, hipaa_mode, GateMode::Halt) {
          Ok(()) => BootGateDecision::Continue,
          Err(e) if hipaa_mode && gate == GateMode::Halt => BootGateDecision::Halt(e),
          Err(e) => BootGateDecision::ContinueDegraded(e),
      }
  }

  /// HIPAA verdict independent of the gate mode (a `warn` build is never
  /// HIPAA-compliant without hardware entropy).
  pub fn hipaa_entropy_failure(
      source: EntropySource,
      health_ok: bool,
      post: PostState,
  ) -> Option<&'static str> {
      long_term_key_policy(source, health_ok, post, true, GateMode::Halt)
          .err()
          .map(RngError::as_str)
  }

  /// Snapshot rendered by `rng status` and at boot.
  #[derive(Clone, Copy, Debug)]
  pub struct RngStatus {
      pub source: EntropySource,
      pub health_ok: bool,
      pub jitter_ok: bool,
      pub post: PostState,
      pub gate: GateMode,
      pub pre_init_draws: u32,
      pub reseeds: u64,
      pub hw_reseeds: u64,
      pub health_samples: u64,
      pub trng_version: Option<u32>,
  }

  /// One line; `make test-rng` and the board batch grep its prefix.
  pub fn status_line(s: &RngStatus) -> String {
      let post = match s.post {
          PostState::NotRun => String::from("not-run"),
          PostState::Pass => String::from("pass"),
          PostState::Fail(id) => format!("FAIL:{id}"),
      };
      let trng = match s.trng_version {
          Some(v) => format!("0x{v:x}"),
          None => String::from("absent"),
      };
      format!(
          "rng: source={} health={} post={} jitter={} gate={} pre-init-draws={} reseeds={} hw-reseeds={} health-samples={} trng={}",
          s.source.label(),
          if s.health_ok { "ok" } else { "TRIPPED" },
          post,
          if s.jitter_ok { "ok" } else { "fail" },
          s.gate.label(),
          s.pre_init_draws,
          s.reseeds,
          s.hw_reseeds,
          s.health_samples,
          trng
      )
  }
  ```

- [ ] **Step 4: Run the tests.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_policy_tests`. Expected: 6 passed.

- [ ] **Step 5: Commit.**
  ```bash
  git add src/kernel/rng/policy.rs tests/kernel_unit_tests.rs
  git commit -m "feat(rng): add pure fail-closed entropy policy and boot-gate decision

  Classifies sources (jitter is never hardware), refuses long-term keys
  without a passing POST, healthy source and - in HIPAA halt mode - a
  hardware source. Exhaustive policy matrix test.
  Gap review 2026-09-29 security-crypto-trust-05/06 (contract C-ENTROPY).

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 5: Pure CPU-jitter collector (secondary, never credited)

**Files:**
- Create: `src/kernel/rng/jitter.rs`
- Modify: `tests/kernel_unit_tests.rs` (add `jitter` to `mod rng_pure`; append `mod rng_jitter_tests`)

**Interfaces:** Consumes `health::HealthMonitor`. Produces `jitter::{collect, JitterOutcome, JITTER_SAMPLES = 1024, JITTER_TOUCHES_PER_SAMPLE = 4096, JITTER_MIN_DISTINCT = 8}`.

- [ ] **Step 1: Write the failing tests.** Add to `mod rng_pure` after `health`:
  ```rust
      #[path = "../src/kernel/rng/jitter.rs"]
      pub mod jitter;
  ```
  Append:
  ```rust
  mod rng_jitter_tests {
      //! ENT Task 5 — src/kernel/rng/jitter.rs.
      use super::rng_pure::health::{HealthMonitor, APT_WINDOW, JITTER_APT_CUTOFF, JITTER_RCT_CUTOFF};
      use super::rng_pure::jitter::{collect, JITTER_MIN_DISTINCT};

      fn monitor() -> HealthMonitor {
          HealthMonitor::with_params("test_jitter", JITTER_RCT_CUTOFF, APT_WINDOW, JITTER_APT_CUTOFF)
      }

      fn xorshift_clock(seed: u64) -> impl FnMut() -> u64 {
          let mut x = seed;
          let mut t = 0u64;
          move || {
              x ^= x << 13;
              x ^= x >> 7;
              x ^= x << 17;
              t = t.wrapping_add(x % 200 + 1);
              t
          }
      }

      #[test]
      fn constant_clock_is_unhealthy() {
          let m = monitor();
          let mut work = vec![0u8; 4096];
          let out = collect(|| 42, &mut work, 16, 1024, &m);
          assert!(!out.healthy);
          assert_eq!(out.max_delta, 0);
      }

      #[test]
      fn fixed_step_clock_is_unhealthy() {
          let m = monitor();
          let mut work = vec![0u8; 4096];
          let mut t = 0u64;
          let out = collect(
              move || {
                  t += 5;
                  t
              },
              &mut work,
              16,
              1024,
              &m,
          );
          assert!(!out.healthy);
          assert_eq!((out.min_delta, out.max_delta), (5, 5));
      }

      #[test]
      fn varied_clock_is_healthy_and_deterministic() {
          let m = monitor();
          let mut w1 = vec![0u8; 4096];
          let mut w2 = vec![0u8; 4096];
          let mut w3 = vec![0u8; 4096];
          let a = collect(xorshift_clock(0x1234_5678_9abc_def1), &mut w1, 16, 1024, &m);
          let b = collect(xorshift_clock(0x1234_5678_9abc_def1), &mut w2, 16, 1024, &m);
          let c = collect(xorshift_clock(0x0fed_cba9_8765_4321), &mut w3, 16, 1024, &m);
          assert!(a.healthy);
          assert!(a.distinct_low_bytes >= JITTER_MIN_DISTINCT);
          assert_eq!(a.seed, b.seed);
          assert_ne!(a.seed, c.seed);
      }

      #[test]
      fn empty_work_buffer_is_tolerated() {
          let m = monitor();
          let out = collect(xorshift_clock(7), &mut [], 16, 64, &m);
          assert_eq!(out.seed.len(), 32);
      }
  }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_jitter_tests`. Expected: `couldn't read .../src/kernel/rng/jitter.rs`.

- [ ] **Step 3: Implement `src/kernel/rng/jitter.rs`.**
  ```rust
  //! CPU-timing-jitter entropy collector — pure, host-mountable.
  //!
  //! SECONDARY source (gap review 2026-09-29 security-crypto-trust-05): its
  //! output is hashed into the DRBG reseed but NEVER credited as hardware
  //! entropy, so it can never satisfy the HIPAA gate on its own.  It exists so
  //! (a) non-HIPAA / dev boots without a hardware source are not seeded from a
  //! bare timer, and (b) hardware output is diversified with an independent
  //! physical effect.  The clock is injected: the kernel passes
  //! `arch::aarch64::counter_value` (CNTVCT — HVF-safe, 24 MHz on RK3588),
  //! tests pass fakes.
  //!
  //! Each sample times `touches_per_sample` dependent read-modify-writes over
  //! `work`; the low byte of every delta feeds an H = 1 SP 800-90B monitor
  //! (`health::JITTER_HEALTH_MONITOR`), and all deltas are hashed with
  //! SHA-256.  With the RK3588's 41.7 ns counter tick the default 4096
  //! touches keep each delta in the tens-of-ticks range; if the board still
  //! shows `jitter=fail` the collector simply contributes nothing creditable
  //! (recorded in the board batch, not a boot failure).

  use super::health::HealthMonitor;
  use sha2::{Digest, Sha256};

  /// Samples per collection (two full APT windows at W = 512).
  pub const JITTER_SAMPLES: usize = 1024;
  /// Dependent memory touches timed per sample.
  pub const JITTER_TOUCHES_PER_SAMPLE: usize = 4096;
  /// Minimum distinct delta low-bytes for a healthy verdict.
  pub const JITTER_MIN_DISTINCT: u32 = 8;

  /// Result of one collection.
  pub struct JitterOutcome {
      /// SHA-256 over every delta (domain-separated).
      pub seed: [u8; 32],
      /// Monitor still Ok, samples > 0 and enough distinct deltas.
      pub healthy: bool,
      pub distinct_low_bytes: u32,
      pub min_delta: u64,
      pub max_delta: u64,
  }

  /// Collect `samples` timing deltas.  Resets `monitor` first: each
  /// collection is an independent assessment.
  pub fn collect(
      mut now: impl FnMut() -> u64,
      work: &mut [u8],
      touches_per_sample: usize,
      samples: usize,
      monitor: &HealthMonitor,
  ) -> JitterOutcome {
      monitor.reset();
      let mut h = Sha256::new();
      h.update(b"nexusai-rng-jitter-v1");
      let mut seen = [false; 256];
      let mut distinct = 0u32;
      let mut min_d = u64::MAX;
      let mut max_d = 0u64;
      let mut prev = 0u64;
      let len = work.len();
      for _ in 0..samples {
          let t0 = now();
          if len != 0 {
              let mut idx = (prev as usize).wrapping_mul(0x9E37) % len;
              for j in 0..touches_per_sample {
                  let v = work[idx];
                  work[idx] = v.wrapping_add(j as u8) ^ (prev as u8);
                  idx = (idx + 64 + v as usize) % len;
              }
          }
          let t1 = now();
          let delta = t1.wrapping_sub(t0);
          let low = delta as u8;
          monitor.feed(low);
          if !seen[low as usize] {
              seen[low as usize] = true;
              distinct += 1;
          }
          min_d = min_d.min(delta);
          max_d = max_d.max(delta);
          h.update(delta.to_le_bytes());
          prev = delta;
      }
      core::hint::black_box(&*work);
      let d = h.finalize();
      let mut seed = [0u8; 32];
      seed.copy_from_slice(&d);
      JitterOutcome {
          seed,
          healthy: samples > 0 && monitor.is_ok() && distinct >= JITTER_MIN_DISTINCT,
          distinct_low_bytes: distinct,
          min_delta: if samples == 0 { 0 } else { min_d },
          max_delta: max_d,
      }
  }
  ```

- [ ] **Step 4: Run the tests.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_jitter_tests`. Expected: 4 passed.

- [ ] **Step 5: Commit.**
  ```bash
  git add src/kernel/rng/jitter.rs tests/kernel_unit_tests.rs
  git commit -m "feat(rng): add health-tested CPU-jitter collector (mixed, never credited)

  Gap review 2026-09-29 security-crypto-trust-05 (secondary source).

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 6: RK3588 TRNG_NS driver (pure sequence + MMIO binding)

**Hardware sources (board-verify everything):**
- Linux mainline `drivers/char/hw_random/rockchip-rng.c` (TRNG_V1 section, `rk3588_rng_init` / `rk3588_rng_read`, `rk3588_soc_data.quality = 999`), fetched 2026-09-29 from https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/plain/drivers/char/hw_random/rockchip-rng.c:
  - `TRNG_V1_CTRL 0x0000` (`NOP 0x00`, `RAND 0x01`)
  - `TRNG_V1_STAT 0x0004` (`SEEDED BIT(9)`, `GENERATING BIT(30)`, `RESEEDING BIT(31)`)
  - `TRNG_V1_MODE 0x0008` (`256_BIT = 0x01 << 3`)
  - `TRNG_V1_ISTAT 0x0014` (`RAND_RDY BIT(0)`)
  - `TRNG_V1_RAND0 0x0020`..`RAND7 0x003C`
  - `TRNG_V1_AUTO_RQSTS 0x0060`
  - `TRNG_V1_VERSION 0x00F0` = `0x46bc`
  - `RK_TRNG_V1_AUTO_RESEED_CNT 16000` (written as `/16`)
  - `RK_RNG_POLL_TIMEOUT_US 10000`
- Linux `arch/arm64/boot/dts/rockchip/rk3588-base.dtsi`: `rng@fe378000 { compatible = "rockchip,rk3588-rng"; reg = <0x0 0xfe378000 0x0 0x200>; clocks = <&scmi_clk SCMI_HCLK_SECURE_NS>; resets = <&scmi_reset SCMI_SRST_H_TRNG_NS>; }`.
- Clock ownership: TF-A `plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c` `clk_scmi_hclk_secure_ns_set_status()` is a no-op that returns 0. TF-A therefore never gates `HCLK_SECURE_NS`, and the kernel must not touch the SCRU. This matters because `src/drivers/blk_dwmmc.rs:2276-2281` records that any NS access to the secure CRU aborts on the 5B. Source: https://raw.githubusercontent.com/ARM-software/arm-trusted-firmware/master/plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c.

**Files:**
- Create: `src/drivers/trng_rk3588.rs`
- Modify: `src/drivers/mod.rs`. Add, directly above `pub mod uart;` (currently line 114):
  ```rust
  #[cfg(feature = "soc-rk3588")]
  pub mod trng_rk3588;
  ```
- Modify: `tests/kernel_unit_tests.rs`. Add the mount after the `spi_rk3588_under_test` mount (line 41-42) and append `mod trng_rk3588_tests`.

**Interfaces:** Produces:
- Pure: `TRNG_NS_BASE`, the register constants, `trait TrngRegs { fn read32(&self, off: usize) -> u32; fn write32(&self, off: usize, v: u32); }`, `init<R: TrngRegs>(&R, u32) -> Result<u32, TrngError>`, `read_256<R: TrngRegs>(&R, u32, &mut [u8; 32]) -> Result<(), TrngError>`, `fingerprint(&[u8; 32]) -> [u8; 16]`, `block_is_stuck(Option<&[u8; 16]>, &[u8; 32]) -> bool`, `TrngError::{BadVersion(u32), SeedTimeout(u32), ReadyTimeout(u32), StuckOutput, NotProbed}` with `label()`/`value()`.
- Kernel (`target_os = "none"`): `enabled_by_build() -> bool`, `probe() -> Result<u32, TrngError>`, `is_ready() -> bool`, `version() -> Option<u32>`, `read_block(&mut [u8; 32]) -> Result<(), TrngError>`.

- [ ] **Step 1: Write the failing tests.** Add after `mod spi_rk3588_under_test;`:
  ```rust
  #[allow(dead_code)]
  #[path = "../src/drivers/trng_rk3588.rs"]
  mod trng_rk3588_under_test;
  ```
  Append:
  ```rust
  mod trng_rk3588_tests {
      //! ENT Task 6 — src/drivers/trng_rk3588.rs pure sequence over a fake
      //! register file (mainline rockchip-rng.c TRNG_V1 semantics).
      use super::trng_rk3588_under_test as trng;
      use std::cell::{Cell, RefCell};

      struct FakeTrng {
          regs: RefCell<[u32; 0x40]>,
          writes: RefCell<Vec<(usize, u32)>>,
          polls_until_ready: Cell<u32>,
          rand: [u32; 8],
      }

      impl FakeTrng {
          fn new(version: u32, stat: u32) -> Self {
              let mut regs = [0u32; 0x40];
              regs[trng::TRNG_V1_VERSION / 4] = version;
              regs[trng::TRNG_V1_STAT / 4] = stat;
              regs[trng::TRNG_V1_ISTAT / 4] = 0x5; // stale flags the driver must clear
              Self {
                  regs: RefCell::new(regs),
                  writes: RefCell::new(Vec::new()),
                  polls_until_ready: Cell::new(3),
                  rand: [
                      0x0302_0100, 0x0706_0504, 0x0b0a_0908, 0x0f0e_0d0c,
                      0x1312_1110, 0x1716_1514, 0x1b1a_1918, 0x1f1e_1d1c,
                  ],
              }
          }
      }

      impl trng::TrngRegs for FakeTrng {
          fn read32(&self, off: usize) -> u32 {
              if (trng::TRNG_V1_RAND0..trng::TRNG_V1_RAND0 + 32).contains(&off) {
                  return self.rand[(off - trng::TRNG_V1_RAND0) / 4];
              }
              if off == trng::TRNG_V1_ISTAT
                  && self.regs.borrow()[trng::TRNG_V1_CTRL / 4] == trng::TRNG_V1_CTRL_RAND
              {
                  let left = self.polls_until_ready.get();
                  if left == 0 {
                      return trng::TRNG_V1_ISTAT_RAND_RDY;
                  }
                  self.polls_until_ready.set(left - 1);
                  return 0;
              }
              self.regs.borrow()[off / 4]
          }
          fn write32(&self, off: usize, v: u32) {
              self.writes.borrow_mut().push((off, v));
              self.regs.borrow_mut()[off / 4] = v;
          }
      }

      #[test]
      fn register_map_matches_mainline_rockchip_rng() {
          assert_eq!(trng::TRNG_NS_BASE, 0xFE37_8000);
          assert_eq!(trng::TRNG_V1_CTRL, 0x00);
          assert_eq!(trng::TRNG_V1_STAT, 0x04);
          assert_eq!(trng::TRNG_V1_MODE, 0x08);
          assert_eq!(trng::TRNG_V1_ISTAT, 0x14);
          assert_eq!(trng::TRNG_V1_RAND0, 0x20);
          assert_eq!(trng::TRNG_V1_AUTO_RQSTS, 0x60);
          assert_eq!(trng::TRNG_V1_VERSION, 0xF0);
          assert_eq!(trng::TRNG_V1_VERSION_CODE, 0x46bc);
          assert_eq!(trng::TRNG_V1_MODE_256_BIT, 0x8);
          assert_eq!(trng::TRNG_V1_STAT_SEEDED, 1 << 9);
      }

      #[test]
      fn init_accepts_seeded_idle_trng() {
          let f = FakeTrng::new(trng::TRNG_V1_VERSION_CODE, trng::TRNG_V1_STAT_SEEDED);
          assert_eq!(trng::init(&f, 10), Ok(0x46bc));
          let w = f.writes.borrow();
          assert_eq!(w[0], (trng::TRNG_V1_ISTAT, 0x5));
          assert_eq!(w[1], (trng::TRNG_V1_AUTO_RQSTS, 1000));
      }

      #[test]
      fn init_rejects_wrong_version_without_writing() {
          let f = FakeTrng::new(0xdead, trng::TRNG_V1_STAT_SEEDED);
          assert_eq!(trng::init(&f, 10), Err(trng::TrngError::BadVersion(0xdead)));
          assert!(f.writes.borrow().is_empty());
      }

      #[test]
      fn init_times_out_while_reseeding() {
          let stat = trng::TRNG_V1_STAT_SEEDED | trng::TRNG_V1_STAT_RESEEDING;
          let f = FakeTrng::new(trng::TRNG_V1_VERSION_CODE, stat);
          assert_eq!(trng::init(&f, 10), Err(trng::TrngError::SeedTimeout(stat)));
      }

      #[test]
      fn read_256_returns_little_endian_rand_words_and_closes_trng() {
          let f = FakeTrng::new(trng::TRNG_V1_VERSION_CODE, trng::TRNG_V1_STAT_SEEDED);
          let mut out = [0u8; 32];
          assert_eq!(trng::read_256(&f, 100, &mut out), Ok(()));
          let expect: Vec<u8> = (0u8..32).collect();
          assert_eq!(&out[..], &expect[..]);
          let w = f.writes.borrow();
          assert_eq!(
              &w[..3],
              &[
                  (trng::TRNG_V1_ISTAT, 0x5),
                  (trng::TRNG_V1_MODE, trng::TRNG_V1_MODE_256_BIT),
                  (trng::TRNG_V1_CTRL, trng::TRNG_V1_CTRL_RAND),
              ]
          );
          assert_eq!(
              &w[w.len() - 2..],
              &[
                  (trng::TRNG_V1_ISTAT, trng::TRNG_V1_ISTAT_RAND_RDY),
                  (trng::TRNG_V1_CTRL, trng::TRNG_V1_CTRL_NOP),
              ]
          );
      }

      #[test]
      fn read_256_times_out_but_still_closes() {
          let f = FakeTrng::new(trng::TRNG_V1_VERSION_CODE, trng::TRNG_V1_STAT_SEEDED);
          f.polls_until_ready.set(u32::MAX);
          let mut out = [0u8; 32];
          assert_eq!(trng::read_256(&f, 5, &mut out), Err(trng::TrngError::ReadyTimeout(0)));
          assert_eq!(out, [0u8; 32]);
          assert_eq!(
              *f.writes.borrow().last().unwrap(),
              (trng::TRNG_V1_CTRL, trng::TRNG_V1_CTRL_NOP)
          );
      }

      #[test]
      fn stuck_block_detection() {
          let constant = [0x55u8; 32];
          assert!(trng::block_is_stuck(None, &constant));
          let mut good = [0u8; 32];
          for (i, b) in good.iter_mut().enumerate() {
              *b = (i as u8).wrapping_mul(37).wrapping_add(11);
          }
          assert!(!trng::block_is_stuck(None, &good));
          let fp = trng::fingerprint(&good);
          assert!(trng::block_is_stuck(Some(&fp), &good));
          let mut other = good;
          other[0] ^= 1;
          assert!(!trng::block_is_stuck(Some(&fp), &other));
      }
  }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin trng_rk3588_tests`. Expected: `couldn't read .../src/drivers/trng_rk3588.rs`.

- [ ] **Step 3: Implement `src/drivers/trng_rk3588.rs`.**
  ```rust
  //! RK3588 TRNG_NS driver — `rockchip,rk3588-rng` @ 0xFE37_8000 (ENT,
  //! gap review 2026-09-29 security-crypto-trust-05).
  //!
  //! Register map and sequence are taken verbatim from mainline Linux
  //! `drivers/char/hw_random/rockchip-rng.c` (TRNG_V1: `rk3588_rng_init`,
  //! `rk3588_rng_read`; quality 999/1024 "as determined by actual testing")
  //! and the node `rng@fe378000` in `arch/arm64/boot/dts/rockchip/
  //! rk3588-base.dtsi` (reg size 0x200, clock SCMI_HCLK_SECURE_NS, reset
  //! SCMI_SRST_H_TRNG_NS).  BOARD-VERIFY: base, VERSION code, SEEDED/ready
  //! behaviour — see docs/superpowers/plans/2026-09-29-gap-entropy.md.
  //!
  //! Clock/reset: TF-A's `clk_scmi_hclk_secure_ns_set_status()` is a no-op
  //! (the NS TRNG bus clock is never gated by the secure world) and the reset
  //! is optional in Linux (`reset_optional = true`).  The kernel therefore
  //! does NOT touch the secure CRU — any NS access to it takes an external
  //! abort on the 5B (blk_dwmmc.rs, board 2026-07-02).
  //!
  //! Host-mountable: everything except the `hw` module is crate-free; the
  //! sequence runs over the `TrngRegs` trait so tests drive a fake register
  //! file.  Every path writes CTRL = NOP before returning, so a timeout can
  //! never leave the generator running.

  use sha2::{Digest, Sha256};

  /// TRNG_NS base (rk3588-base.dtsi `rng@fe378000`).  BOARD-VERIFY.
  pub const TRNG_NS_BASE: usize = 0xFE37_8000;

  pub const TRNG_V1_CTRL: usize = 0x0000;
  pub const TRNG_V1_CTRL_NOP: u32 = 0x00;
  pub const TRNG_V1_CTRL_RAND: u32 = 0x01;
  pub const TRNG_V1_STAT: usize = 0x0004;
  pub const TRNG_V1_STAT_SEEDED: u32 = 1 << 9;
  pub const TRNG_V1_STAT_GENERATING: u32 = 1 << 30;
  pub const TRNG_V1_STAT_RESEEDING: u32 = 1 << 31;
  pub const TRNG_V1_MODE: usize = 0x0008;
  pub const TRNG_V1_MODE_256_BIT: u32 = 0x01 << 3;
  pub const TRNG_V1_ISTAT: usize = 0x0014;
  pub const TRNG_V1_ISTAT_RAND_RDY: u32 = 1 << 0;
  pub const TRNG_V1_RAND0: usize = 0x0020;
  pub const TRNG_V1_AUTO_RQSTS: usize = 0x0060;
  pub const TRNG_V1_VERSION: usize = 0x00F0;
  pub const TRNG_V1_VERSION_CODE: u32 = 0x46bc;
  /// Linux `RK_TRNG_V1_AUTO_RESEED_CNT` (bytes); the register takes /16.
  pub const TRNG_V1_AUTO_RESEED_BYTES: u32 = 16000;
  /// Poll iterations.  One MMIO read is ≥ 100 ns on the RK3588 peripheral
  /// bus, so 200 000 polls ≥ 20 ms — double Linux's 10 ms
  /// RK_RNG_POLL_TIMEOUT_US without depending on a timer.
  pub const POLL_BUDGET: u32 = 200_000;

  /// Register access abstraction (MMIO on the device, a fake in tests).
  pub trait TrngRegs {
      fn read32(&self, off: usize) -> u32;
      fn write32(&self, off: usize, v: u32);
  }

  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum TrngError {
      BadVersion(u32),
      SeedTimeout(u32),
      ReadyTimeout(u32),
      StuckOutput,
      NotProbed,
  }

  impl TrngError {
      pub fn label(&self) -> &'static str {
          match self {
              TrngError::BadVersion(_) => "bad-version",
              TrngError::SeedTimeout(_) => "seed-timeout",
              TrngError::ReadyTimeout(_) => "ready-timeout",
              TrngError::StuckOutput => "stuck-output",
              TrngError::NotProbed => "not-probed",
          }
      }
      pub fn value(&self) -> u32 {
          match *self {
              TrngError::BadVersion(v) | TrngError::SeedTimeout(v) | TrngError::ReadyTimeout(v) => v,
              TrngError::StuckOutput | TrngError::NotProbed => 0,
          }
      }
  }

  /// `(STAT & (SEEDED|GENERATING|RESEEDING)) == SEEDED` — Linux's init poll.
  pub fn seeded_idle(stat: u32) -> bool {
      stat & (TRNG_V1_STAT_SEEDED | TRNG_V1_STAT_GENERATING | TRNG_V1_STAT_RESEEDING)
          == TRNG_V1_STAT_SEEDED
  }

  /// `rk3588_rng_init` minus clock enable (never gated; see module docs).
  pub fn init<R: TrngRegs>(r: &R, budget: u32) -> Result<u32, TrngError> {
      let version = r.read32(TRNG_V1_VERSION);
      if version != TRNG_V1_VERSION_CODE {
          return Err(TrngError::BadVersion(version));
      }
      let mut stat = 0;
      let mut ready = false;
      for _ in 0..budget {
          stat = r.read32(TRNG_V1_STAT);
          if seeded_idle(stat) {
              ready = true;
              break;
          }
          core::hint::spin_loop();
      }
      if !ready {
          return Err(TrngError::SeedTimeout(stat));
      }
      // Linux: clear ISTAT ("downstream advises … to avoid auto-reseeding on
      // power on"), then auto-reseed every 16000 bytes.
      let istat = r.read32(TRNG_V1_ISTAT);
      r.write32(TRNG_V1_ISTAT, istat);
      r.write32(TRNG_V1_AUTO_RQSTS, TRNG_V1_AUTO_RESEED_BYTES / 16);
      Ok(version)
  }

  /// `rk3588_rng_read` for one 256-bit block.  RAND0..7 are read as LE words,
  /// byte-identical to Linux's `memcpy_fromio` on this little-endian SoC.
  pub fn read_256<R: TrngRegs>(r: &R, budget: u32, out: &mut [u8; 32]) -> Result<(), TrngError> {
      let istat = r.read32(TRNG_V1_ISTAT);
      r.write32(TRNG_V1_ISTAT, istat);
      r.write32(TRNG_V1_MODE, TRNG_V1_MODE_256_BIT);
      r.write32(TRNG_V1_CTRL, TRNG_V1_CTRL_RAND);
      let mut reg = 0;
      let mut ready = false;
      for _ in 0..budget {
          reg = r.read32(TRNG_V1_ISTAT);
          if reg & TRNG_V1_ISTAT_RAND_RDY != 0 {
              ready = true;
              break;
          }
          core::hint::spin_loop();
      }
      if ready {
          for i in 0..8 {
              let w = r.read32(TRNG_V1_RAND0 + 4 * i);
              out[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
          }
      }
      r.write32(TRNG_V1_ISTAT, reg);
      r.write32(TRNG_V1_CTRL, TRNG_V1_CTRL_NOP);
      if ready {
          Ok(())
      } else {
          Err(TrngError::ReadyTimeout(reg))
      }
  }

  /// 128-bit SHA-256 fingerprint of a block — the continuous test keeps this,
  /// not the raw (seed-material) block.
  pub fn fingerprint(block: &[u8; 32]) -> [u8; 16] {
      let d = Sha256::digest(block);
      let mut fp = [0u8; 16];
      fp.copy_from_slice(&d[..16]);
      fp
  }

  /// FIPS 140-2 §4.9.2-style continuous test: a constant block, or a block
  /// identical to the previous one, is a stuck generator.
  pub fn block_is_stuck(prev_fp: Option<&[u8; 16]>, cur: &[u8; 32]) -> bool {
      cur.iter().all(|&b| b == cur[0]) || prev_fp == Some(&fingerprint(cur))
  }

  #[cfg(target_os = "none")]
  mod hw {
      use super::{
          block_is_stuck, fingerprint, init, read_256, TrngError, TrngRegs, POLL_BUDGET, TRNG_NS_BASE,
      };
      use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

      struct Mmio {
          base: usize,
      }

      impl TrngRegs for Mmio {
          fn read32(&self, off: usize) -> u32 {
              // SAFETY: TRNG_NS_BASE + off (< 0x200) lies in the RK3588 device
              // window mapped Device-nGnRnE by vm::bootstrap_identity_map.
              unsafe { ((self.base + off) as *const u32).read_volatile() }
          }
          fn write32(&self, off: usize, v: u32) {
              // SAFETY: as above.
              unsafe { ((self.base + off) as *mut u32).write_volatile(v) }
          }
      }

      static READY: AtomicBool = AtomicBool::new(false);
      static VERSION: AtomicU32 = AtomicU32::new(0);
      static LAST_FP: spin::Mutex<Option<[u8; 16]>> = spin::Mutex::new(None);

      /// `NEXUSAI_RK3588_TRNG=off` (build env) skips the probe — board
      /// bring-up bisect only (SOC2 CC7.1, ISO 27001 A.8.24,
      /// IEC 81001-5-1 §5.4.5: a skipped probe leaves no hardware source,
      /// which the HIPAA gate then refuses).
      pub fn enabled_by_build() -> bool {
          option_env!("NEXUSAI_RK3588_TRNG") != Some("off")
      }

      pub fn probe() -> Result<u32, TrngError> {
          let v = init(&Mmio { base: TRNG_NS_BASE }, POLL_BUDGET)?;
          VERSION.store(v, Ordering::Release);
          READY.store(true, Ordering::Release);
          Ok(v)
      }

      pub fn is_ready() -> bool {
          READY.load(Ordering::Acquire)
      }

      pub fn version() -> Option<u32> {
          if is_ready() {
              Some(VERSION.load(Ordering::Acquire))
          } else {
              None
          }
      }

      pub fn read_block(out: &mut [u8; 32]) -> Result<(), TrngError> {
          if !is_ready() {
              return Err(TrngError::NotProbed);
          }
          read_256(&Mmio { base: TRNG_NS_BASE }, POLL_BUDGET, out)?;
          let mut last = LAST_FP.lock();
          if block_is_stuck(last.as_ref(), out) {
              out.fill(0);
              return Err(TrngError::StuckOutput);
          }
          *last = Some(fingerprint(out));
          Ok(())
      }
  }

  #[cfg(target_os = "none")]
  pub use hw::{enabled_by_build, is_ready, probe, read_block, version};
  ```

- [ ] **Step 4: Run the tests.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin trng_rk3588_tests`. Expected: 7 passed.

- [ ] **Step 5: Kernel compile gates.** Run the three `cargo check` commands. The `board-orangepi-5b` one compiles the MMIO half. Expected: no errors.

- [ ] **Step 6: Commit.**
  ```bash
  git add src/drivers/trng_rk3588.rs src/drivers/mod.rs tests/kernel_unit_tests.rs
  git commit -m "feat(drivers): add RK3588 TRNG_NS driver (rockchip,rk3588-rng @0xfe378000)

  Register map and sequence from mainline rockchip-rng.c (TRNG_V1) and
  rk3588-base.dtsi; bounded polls, CTRL=NOP on every exit, stuck-block
  continuous test on a hashed fingerprint. soc-rk3588 only; board-verify.
  Gap review 2026-09-29 security-crypto-trust-05.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 7: Crypto power-on known-answer tests

**Files:**
- Create: `src/kernel/crypto_kat.rs`
- Modify: `src/kernel/mod.rs`. After `pub mod crypto_backend;` (line 37), add `pub mod crypto_kat;`.
- Modify: `tests/kernel_unit_tests.rs` (mount + `mod crypto_kat_tests`)

**Interfaces:** Produces `crypto_kat::{KatId, KatId::name, KatHooks { chacha20_block, sha256_accel, hmac_sha256_accel }, KAT_COUNT: u8 = 9, run_all(&KatHooks) -> Result<u8, KatId>}`. On the device the hooks bind to `rng::chacha20_block`, `cpufeatures::sha256` (`cpufeatures.rs:602`) and `cpufeatures::hmac_sha256` (`cpufeatures.rs:945`), which are the SHA2-instruction accelerated paths.

- [ ] **Step 1: Write the failing tests.** Add near the other kernel mounts (after the `editor.rs` mount, line 169-170):
  ```rust
  #[allow(dead_code)]
  #[path = "../src/kernel/crypto_kat.rs"]
  mod crypto_kat_under_test;
  ```
  Append:
  ```rust
  mod crypto_kat_tests {
      //! ENT Task 7 — src/kernel/crypto_kat.rs (UCF RNG-003).
      use super::crypto_kat_under_test::{run_all, KatHooks, KatId, KAT_COUNT};
      use super::rng_pure::drbg::chacha20_block;
      use hmac::{Hmac, Mac};
      use sha2::{Digest, Sha256};

      fn ref_sha256(d: &[u8]) -> [u8; 32] {
          let mut o = [0u8; 32];
          o.copy_from_slice(&Sha256::digest(d));
          o
      }
      fn ref_hmac(key: &[u8; 32], msg: &[u8]) -> [u8; 32] {
          let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).unwrap();
          m.update(msg);
          let mut o = [0u8; 32];
          o.copy_from_slice(&m.finalize().into_bytes());
          o
      }
      fn broken_chacha(_k: &[u32; 8], _c: u64, _n: u64, out: &mut [u32; 16]) {
          *out = [0u32; 16];
      }
      fn broken_sha(_d: &[u8]) -> [u8; 32] {
          [0u8; 32]
      }

      fn good() -> KatHooks {
          KatHooks { chacha20_block, sha256_accel: ref_sha256, hmac_sha256_accel: ref_hmac }
      }

      #[test]
      fn all_kats_pass_with_reference_hooks() {
          assert_eq!(KAT_COUNT, 9);
          assert_eq!(run_all(&good()), Ok(KAT_COUNT));
      }

      #[test]
      fn broken_chacha_block_is_detected() {
          let h = KatHooks { chacha20_block: broken_chacha, ..good() };
          assert_eq!(run_all(&h), Err(KatId::ChaCha20Drbg));
      }

      #[test]
      fn broken_accelerated_sha_is_detected() {
          let h = KatHooks { sha256_accel: broken_sha, ..good() };
          assert_eq!(run_all(&h), Err(KatId::Sha256Accel));
          assert_eq!(KatId::Sha256Accel.name(), "sha256-accel");
      }
  }
  ```
  `KatHooks` must be `Clone + Copy` for `..good()` to work. It is `#[derive(Clone, Copy)]` in Step 3.

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin crypto_kat_tests`. Expected: `couldn't read .../src/kernel/crypto_kat.rs`.

- [ ] **Step 3: Implement `src/kernel/crypto_kat.rs`.**
  ```rust
  //! Cryptographic power-on self-tests (known-answer tests) — pure,
  //! host-mountable; kernel-specific primitives arrive through `KatHooks`.
  //!
  //! Gap review 2026-09-29 security-crypto-trust-v05: KATs for the crates we
  //! link ran only in the upstream crates' CI, so nothing on the device
  //! detected a mis-built or mis-linked primitive (e.g. a NEON/alignment
  //! codegen regression — cf. the `-strict-align` rustflag history in
  //! .cargo/config.toml) before keys were generated.  `run_all` runs at boot
  //! BEFORE `rng::init_entropy()` (src/main.rs) and on `rng selftest`; a
  //! failure is sticky, makes `rng::require_healthy()` refuse long-term keys,
  //! and halts HIPAA boots.  UCF RNG-003; FIPS 140-3 IG 10.3.A (CAST
  //! coverage, informative), IEC 62304 §5.5, IEC 81001-5-1 §5.4.5.
  //!
  //! Vectors (re-verified 2026-09-29 with Python `cryptography` 46.0.5 and
  //! hashlib): FIPS 180-2 SHA-256 "abc" and the 448-bit two-block message;
  //! RFC 4231 §4.3 HMAC-SHA-256 test case 2 (a 4-byte key zero-padded to 32
  //! bytes gives the identical MAC — HMAC pads keys to the 64-byte block);
  //! McGrew–Viega GCM test case 14; RFC 8439 §2.8.2 AEAD; RFC 8032 §7.1
  //! TEST 1; RFC 7748 §6.1; RFC 7539 §2.3.2 mapped onto the kernel's 64-bit
  //! counter/nonce layout (counter 0x0900_0000_0000_0001, nonce 0x4a00_0000).

  use sha2::{Digest, Sha256};

  #[derive(Clone, Copy, Debug, PartialEq, Eq)]
  pub enum KatId {
      Sha256,
      Sha256Accel,
      HmacSha256,
      HmacSha256Accel,
      Aes256Gcm,
      ChaCha20Poly1305,
      Ed25519,
      X25519,
      ChaCha20Drbg,
  }

  impl KatId {
      pub fn name(self) -> &'static str {
          match self {
              KatId::Sha256 => "sha256",
              KatId::Sha256Accel => "sha256-accel",
              KatId::HmacSha256 => "hmac-sha256",
              KatId::HmacSha256Accel => "hmac-sha256-accel",
              KatId::Aes256Gcm => "aes256-gcm",
              KatId::ChaCha20Poly1305 => "chacha20-poly1305",
              KatId::Ed25519 => "ed25519",
              KatId::X25519 => "x25519",
              KatId::ChaCha20Drbg => "chacha20-drbg",
          }
      }
  }

  pub const KAT_COUNT: u8 = 9;

  /// Kernel-specific primitives under test.
  #[derive(Clone, Copy)]
  pub struct KatHooks {
      pub chacha20_block: fn(&[u32; 8], u64, u64, &mut [u32; 16]),
      pub sha256_accel: fn(&[u8]) -> [u8; 32],
      pub hmac_sha256_accel: fn(&[u8; 32], &[u8]) -> [u8; 32],
  }

  const fn nibble(c: u8) -> u8 {
      match c {
          b'0'..=b'9' => c - b'0',
          b'a'..=b'f' => c - b'a' + 10,
          _ => panic!("crypto_kat: bad hex digit"),
      }
  }

  /// Compile-time hex decoding (a malformed vector is a build error).
  const fn hex<const N: usize>(s: &str) -> [u8; N] {
      let b = s.as_bytes();
      assert!(b.len() == 2 * N, "crypto_kat: hex length mismatch");
      let mut out = [0u8; N];
      let mut i = 0;
      while i < N {
          out[i] = (nibble(b[2 * i]) << 4) | nibble(b[2 * i + 1]);
          i += 1;
      }
      out
  }

  const SHA256_ABC: [u8; 32] =
      hex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
  const SHA256_TWO_BLOCK_MSG: &[u8] = b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq";
  const SHA256_TWO_BLOCK: [u8; 32] =
      hex("248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1");
  const HMAC_TC2_KEY: &[u8] = b"Jefe";
  const HMAC_TC2_MSG: &[u8] = b"what do ya want for nothing?";
  const HMAC_TC2_MAC: [u8; 32] =
      hex("5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
  const GCM_TC14_CT_TAG: [u8; 32] =
      hex("cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919");
  const CP_KEY: [u8; 32] =
      hex("808182838485868788898a8b8c8d8e8f909192939495969798999a9b9c9d9e9f");
  const CP_NONCE: [u8; 12] = hex("070000004041424344454647");
  const CP_AAD: [u8; 12] = hex("50515253c0c1c2c3c4c5c6c7");
  const CP_PT: &[u8] = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
  const CP_CT_TAG: [u8; 130] = hex(concat!(
      "d31a8d34648e60db7b86afbc53ef7ec2a4aded51296e08fea9e2b5a736ee62d6",
      "3dbea45e8ca9671282fafb69da92728b1a71de0a9e060b2905d6a5b67ecd3b36",
      "92ddbd7f2d778b8c9803aee328091b58fab324e4fad675945585808b4831d7bc",
      "3ff4def08e4b7a9de576d26586cec64b61161ae10b594f09e26a7e902ecbd060",
      "0691"
  ));
  const ED25519_SK: [u8; 32] =
      hex("9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60");
  const ED25519_PK: [u8; 32] =
      hex("d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a");
  const ED25519_SIG: [u8; 64] = hex(concat!(
      "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155",
      "5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b"
  ));
  const X25519_ALICE_SK: [u8; 32] =
      hex("77076d0a7318a57d3c16c17251b26645df4c2f87ebc0992ab177fba51db92c2a");
  const X25519_BOB_PK: [u8; 32] =
      hex("de9edb7d7b7dc1b4d35b61c2ece435373f8343c85b78674dadfc7e146f882b4f");
  const X25519_SHARED: [u8; 32] =
      hex("4a5d9d5ba4ce2de1728e3bf480350f25e07e21c947d19e3376f09b3c1e161742");
  const CHACHA20_RFC7539_2_3_2: [u32; 16] = [
      0xe4e7f110, 0x15593bd1, 0x1fdd0f50, 0xc47120a3, 0xc7f4d1c7, 0x0368c033, 0x9aaa2204,
      0x4e6cd4c3, 0x466482d2, 0x09aa9f07, 0x05d7c214, 0xa2028bd9, 0xd19c12b5, 0xb94e16de,
      0xe883d0cb, 0x4e3c50a2,
  ];

  fn kat_sha256() -> bool {
      Sha256::digest(b"abc").as_slice() == &SHA256_ABC[..]
          && Sha256::digest(SHA256_TWO_BLOCK_MSG).as_slice() == &SHA256_TWO_BLOCK[..]
  }

  fn kat_sha256_accel(h: &KatHooks) -> bool {
      (h.sha256_accel)(b"abc") == SHA256_ABC
          && (h.sha256_accel)(SHA256_TWO_BLOCK_MSG) == SHA256_TWO_BLOCK
  }

  fn kat_hmac_sha256() -> bool {
      use hmac::{Hmac, Mac};
      let mut mac = match <Hmac<Sha256> as Mac>::new_from_slice(HMAC_TC2_KEY) {
          Ok(m) => m,
          Err(_) => return false,
      };
      mac.update(HMAC_TC2_MSG);
      mac.finalize().into_bytes().as_slice() == &HMAC_TC2_MAC[..]
  }

  fn kat_hmac_sha256_accel(h: &KatHooks) -> bool {
      let mut key = [0u8; 32];
      key[..HMAC_TC2_KEY.len()].copy_from_slice(HMAC_TC2_KEY);
      (h.hmac_sha256_accel)(&key, HMAC_TC2_MSG) == HMAC_TC2_MAC
  }

  fn kat_aes256_gcm() -> bool {
      use aes_gcm::aead::{Aead, KeyInit};
      use aes_gcm::{Aes256Gcm, Key, Nonce};
      let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&[0u8; 32]));
      let nonce = Nonce::from_slice(&[0u8; 12]);
      let ct = match cipher.encrypt(nonce, &[0u8; 16][..]) {
          Ok(c) => c,
          Err(_) => return false,
      };
      if ct.as_slice() != &GCM_TC14_CT_TAG[..] {
          return false;
      }
      let mut tampered = ct.clone();
      tampered[0] ^= 1;
      let round_trip_ok = matches!(cipher.decrypt(nonce, ct.as_slice()), Ok(ref pt) if pt.as_slice() == &[0u8; 16][..]);
      round_trip_ok && cipher.decrypt(nonce, tampered.as_slice()).is_err()
  }

  fn kat_chacha20_poly1305() -> bool {
      use chacha20poly1305::aead::{Aead, KeyInit, Payload};
      use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
      let cipher = ChaCha20Poly1305::new(Key::from_slice(&CP_KEY));
      let nonce = Nonce::from_slice(&CP_NONCE);
      let ct = match cipher.encrypt(nonce, Payload { msg: CP_PT, aad: &CP_AAD }) {
          Ok(c) => c,
          Err(_) => return false,
      };
      if ct.as_slice() != &CP_CT_TAG[..] {
          return false;
      }
      matches!(cipher.decrypt(nonce, Payload { msg: ct.as_slice(), aad: &CP_AAD }), Ok(ref pt) if pt.as_slice() == CP_PT)
  }

  fn kat_ed25519() -> bool {
      use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
      let sk = SigningKey::from_bytes(&ED25519_SK);
      if sk.verifying_key().to_bytes() != ED25519_PK {
          return false;
      }
      let sig = sk.sign(b"");
      if sig.to_bytes() != ED25519_SIG {
          return false;
      }
      let vk = match VerifyingKey::from_bytes(&ED25519_PK) {
          Ok(v) => v,
          Err(_) => return false,
      };
      if vk.verify_strict(b"", &sig).is_err() {
          return false;
      }
      let mut bad = ED25519_SIG;
      bad[0] ^= 1;
      vk.verify_strict(b"", &Signature::from_bytes(&bad)).is_err()
  }

  fn kat_x25519() -> bool {
      use x25519_dalek::{PublicKey, StaticSecret};
      let a = StaticSecret::from(X25519_ALICE_SK);
      let b = PublicKey::from(X25519_BOB_PK);
      a.diffie_hellman(&b).to_bytes() == X25519_SHARED
  }

  fn kat_chacha20_block(h: &KatHooks) -> bool {
      let mut key = [0u32; 8];
      for (i, w) in key.iter_mut().enumerate() {
          let b = (4 * i) as u32;
          *w = b | ((b + 1) << 8) | ((b + 2) << 16) | ((b + 3) << 24);
      }
      let mut out = [0u32; 16];
      (h.chacha20_block)(&key, 0x0900_0000_0000_0001, 0x0000_0000_4a00_0000, &mut out);
      out == CHACHA20_RFC7539_2_3_2
  }

  /// Run every KAT in a fixed order; `Ok(n)` = all `n` passed, `Err(id)` =
  /// the first failure.
  pub fn run_all(h: &KatHooks) -> Result<u8, KatId> {
      let checks: [(KatId, fn(&KatHooks) -> bool); KAT_COUNT as usize] = [
          (KatId::Sha256, |_| kat_sha256()),
          (KatId::Sha256Accel, kat_sha256_accel),
          (KatId::HmacSha256, |_| kat_hmac_sha256()),
          (KatId::HmacSha256Accel, kat_hmac_sha256_accel),
          (KatId::Aes256Gcm, |_| kat_aes256_gcm()),
          (KatId::ChaCha20Poly1305, |_| kat_chacha20_poly1305()),
          (KatId::Ed25519, |_| kat_ed25519()),
          (KatId::X25519, |_| kat_x25519()),
          (KatId::ChaCha20Drbg, kat_chacha20_block),
      ];
      let mut passed = 0u8;
      for (id, check) in checks.iter() {
          if !check(h) {
              return Err(*id);
          }
          passed += 1;
      }
      Ok(passed)
  }
  ```

- [ ] **Step 4: Run the tests.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin crypto_kat_tests`. Expected: 3 passed. If the trait imports in `kat_aes256_gcm` or `kat_chacha20_poly1305` fail to resolve (different `aead` versions), keep the per-function `use` lines and change the method calls to fully qualified form, e.g. `aes_gcm::aead::Aead::encrypt(&cipher, nonce, &[0u8; 16][..])`. Do not merge the imports at module level.

- [ ] **Step 5: Kernel compile gates.** Run the three `cargo check` commands. Expected: no errors. The module is compiled but not yet called.

- [ ] **Step 6: Commit.**
  ```bash
  git add src/kernel/crypto_kat.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
  git commit -m "feat(crypto): add power-on known-answer tests for every primitive we key with

  SHA-256 (crate + SHA2-instruction path), HMAC (both), AES-256-GCM,
  ChaCha20-Poly1305, Ed25519, X25519 and the DRBG ChaCha20 block; vectors
  are compile-time decoded. Gap review 2026-09-29 security-crypto-trust-v05.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 8: Rewire `kernel::rng` onto the new modules and fail-close the getrandom-crate hook

**Files:**
- Rewrite: `src/kernel/rng/mod.rs` (all 404 lines)
- Modify: `src/main.rs:31-45` (`__getrandom_custom`)
- Modify: `tests/kernel_unit_tests.rs`. Append `mod entropy_callsite_lint_tests`; Tasks 9-11 extend it.

**Interfaces:** Consumes `drbg`, `health`, `jitter`, `policy`, `drivers::trng_rk3588` (soc-rk3588) and `crypto_kat`. Produces the kernel half of C-ENTROPY (see Contracts), plus `run_selftest() -> Result<(u8, EntropySource), &'static str>`, `read_raw_hardware(&mut [u8]) -> Result<EntropySource, RngError>`, `RAW_MAX_BYTES = 1 << 20`, `record_post_result(PostState)` and `post_state()`. The public paths `rng::getrandom`, `rng::chacha20_block`, `rng::mix_entropy`, `rng::init_rng_seed`, `rng::simple_prng` and `rng::read_arm_trng` keep working.

- [ ] **Step 1: Write the failing lint test.** Append:
  ```rust
  mod entropy_callsite_lint_tests {
      //! ENT (gap review 2026-09-29 security-crypto-trust-05/06/07): static
      //! guards on call sites that cannot be host-executed (asm/MMIO modules).
      const MAIN_RS: &str = include_str!("../src/main.rs");
      const RNG_MOD_RS: &str = include_str!("../src/kernel/rng/mod.rs");

      #[test]
      fn getrandom_crate_hook_is_fail_closed() {
          let start = MAIN_RS.find("fn __getrandom_custom").expect("hook present");
          // Cut at the fn's closing brace (ASCII), never at a fixed byte
          // offset — the hook's comments contain multi-byte em dashes.
          let rest = &MAIN_RS[start..];
          let body = &rest[..rest.find("\n}\n").expect("hook end")];
          assert!(body.contains("kernel::rng::try_getrandom(buf)"));
          assert!(body.contains("getrandom_error_code"));
      }

      #[test]
      fn rng_consults_cpufeatures_and_all_sources() {
          assert!(RNG_MOD_RS.contains("cpufeatures::has_rng()"));
          assert!(RNG_MOD_RS.contains("trng_rk3588"));
          assert!(RNG_MOD_RS.contains("jitter::collect("));
          assert!(RNG_MOD_RS.contains("pub fn require_healthy()"));
          assert!(!RNG_MOD_RS.contains("static KEY_W01"));
      }
  }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin entropy_callsite_lint_tests`. Expected: both tests FAIL on their first assertion.

- [ ] **Step 3: Rewrite `src/kernel/rng/mod.rs`.**
  ```rust
  // Cryptographically strong random number generation for the bare-metal kernel.
  //
  // Rewritten 2026-09-29 (gap review security-crypto-trust-05/06; plan
  // docs/superpowers/plans/2026-09-29-gap-entropy.md).  Before this, the only
  // entropy was FEAT_RNG — absent on the RK3588's Cortex-A76/A55 and on QEMU
  // cortex-a72 — so every key on the flagship board came from CNTVCT + a stack
  // address, and the SP 800-90B monitor was observation-only.
  //
  // Sources, gathered by `init_entropy()` and re-read on periodic reseeds:
  //   * ARM FEAT_RNG (RNDRRS/RNDR) — only when cpufeatures::has_rng().
  //   * RK3588 TRNG_NS @0xFE378000 (drivers::trng_rk3588, soc-rk3588 only).
  //   * CPU timing jitter (jitter.rs) — mixed, NEVER credited.
  //   * CNTVCT + a stack address — diversification only, never credited.
  // Health: every hardware byte feeds health::HEALTH_MONITOR (H = 8); jitter
  //   deltas feed health::JITTER_HEALTH_MONITOR (H = 1).
  // DRBG: drbg::ChaChaDrbg (SHA-256 reseed extractor, ChaCha20, fast key
  //   erasure), hardware reseed every drbg::RESEED_INTERVAL_BYTES.
  // Policy: policy.rs.  Long-term keys go through `try_getrandom()` /
  //   `require_healthy()`; `getrandom()` stays infallible for session and
  //   nonce material — a DRBG seeded from a source that later trips keeps
  //   producing output as strong as its last good seed (SP 800-90A), but no
  //   new credit is taken and long-term keys are refused.
  // Boot ordering: src/main.rs runs `run_post()` then `init_entropy()`
  //   explicitly after the RK3588 CRU clock bring-up and before
  //   crypto_backend, keystore, fs, net and sshd.  PRE_INIT_DRAWS counts any
  //   earlier draw (and the lazy path prints its caller); `make test-rng`
  //   asserts it is 0.
  //
  // Frameworks: NIST SP 800-90A/B, SOC2 CC6.1/CC7.1, ISO 27001 A.8.24,
  // IEC 81001-5-1 §5.4.5.  UCF RNG-001/RNG-002/RNG-003.

  pub mod drbg;
  pub mod health;
  pub mod jitter;
  pub mod policy;

  pub use drbg::chacha20_block;
  pub use policy::{BootGateDecision, EntropySource, GateMode, PostState, RngError, RngStatus};

  use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
  use spin::Mutex;
  use zeroize::Zeroize;

  // ---------------------------------------------------------------------------
  // Legacy LCG (kept for backward compatibility; not used for security).
  // ---------------------------------------------------------------------------

  static RNG_SEED: AtomicU64 = AtomicU64::new(0x9e3779b97f4a7c15);

  /// Simple LCG-based PRNG.  NOT cryptographically secure — use `getrandom`.
  pub fn simple_prng(buf: &mut [u8]) {
      let mut seed = RNG_SEED.load(Ordering::Relaxed);
      for chunk in buf.chunks_mut(8) {
          seed = seed
              .wrapping_mul(6364136223846793005)
              .wrapping_add(1442695040888963407);
          let bytes = seed.to_le_bytes();
          let len = chunk.len().min(8);
          chunk[..len].copy_from_slice(&bytes[..len]);
      }
      RNG_SEED.store(seed, Ordering::Relaxed);
  }

  /// Seed the legacy LCG and fold the value (uncredited) into the DRBG.
  pub fn init_rng_seed(initial_value: u64) {
      let mixed = initial_value ^ 0xdeadbeef_cafebabe;
      RNG_SEED.store(mixed, Ordering::Release);
      mix_entropy(mixed);
  }

  // ---------------------------------------------------------------------------
  // State
  // ---------------------------------------------------------------------------

  // Lock order: DRBG is never held while gathering hardware bytes.  No IRQ
  // handler draws randomness (the kernel is cooperative; TCP ISNs and DNS ids
  // are drawn from the poll loop), so a plain spin::Mutex cannot self-deadlock.
  static DRBG: Mutex<drbg::ChaChaDrbg> = Mutex::new(drbg::ChaChaDrbg::new());
  static INIT_DONE: AtomicBool = AtomicBool::new(false);
  static SOURCE: AtomicU8 = AtomicU8::new(0);
  static JITTER_OK: AtomicBool = AtomicBool::new(false);
  static PRE_INIT_DRAWS: AtomicU32 = AtomicU32::new(0);
  static HW_RESEEDS: AtomicU64 = AtomicU64::new(0);
  static POST_STATE: AtomicU8 = AtomicU8::new(0); // 0 NotRun, 1 Pass, 2 Fail
  static POST_FAIL_ID: Mutex<&'static str> = Mutex::new("");
  static JITTER_WORK: Mutex<[u8; 16384]> = Mutex::new([0u8; 16384]);

  /// Upper bound for one `rng raw` capture (board evidence, Task 12).
  pub const RAW_MAX_BYTES: usize = 1 << 20;

  // ---------------------------------------------------------------------------
  // ARM FEAT_RNG
  // ---------------------------------------------------------------------------

  /// Read one 64-bit value from FEAT_RNG (RNDRRS, falling back to RNDR).
  /// `None` when the CPU lacks FEAT_RNG (cpufeatures::has_rng — probed once
  /// in kmain) or both reads report failure (PSTATE.C set / value 0).
  pub fn read_arm_trng() -> Option<u64> {
      if !crate::kernel::cpufeatures::has_rng() {
          return None;
      }
      let mut val: u64;
      let mut ok: u64;
      // SAFETY: RNDRRS/RNDR are readable at EL1 when FEAT_RNG is implemented
      // (checked above); only the named output registers are written.
      unsafe {
          core::arch::asm!(
              "mrs  {val}, s3_3_c2_c4_0",   // RNDRRS
              "cset {ok},  cc",
              val = out(reg) val,
              ok  = out(reg) ok,
              options(nomem, nostack),
          );
      }
      if ok != 0 && val != 0 {
          feed_health_monitor(val);
          return Some(val);
      }
      // SAFETY: as above.
      unsafe {
          core::arch::asm!(
              "mrs  {val}, s3_3_c2_c4_1",   // RNDR
              "cset {ok},  cc",
              val = out(reg) val,
              ok  = out(reg) ok,
              options(nomem, nostack),
          );
      }
      if ok != 0 && val != 0 {
          feed_health_monitor(val);
          return Some(val);
      }
      None
  }

  #[inline]
  fn feed_health_monitor(val: u64) {
      for &byte in val.to_le_bytes().iter() {
          health::HEALTH_MONITOR.feed(byte);
      }
  }

  // ---------------------------------------------------------------------------
  // Source gathering
  // ---------------------------------------------------------------------------

  fn gather_rndr(material: &mut [u8], len: &mut usize, words: usize) -> bool {
      let mut got = 0;
      for _ in 0..words {
          if *len + 8 > material.len() {
              break;
          }
          if let Some(v) = read_arm_trng() {
              material[*len..*len + 8].copy_from_slice(&v.to_le_bytes());
              *len += 8;
              got += 1;
          }
      }
      got == words
  }

  #[cfg(feature = "soc-rk3588")]
  fn gather_rk3588_trng(material: &mut [u8], len: &mut usize, blocks: usize) -> bool {
      use crate::drivers::trng_rk3588 as trng;
      if !trng::enabled_by_build() {
          return false;
      }
      if !trng::is_ready() {
          let mut uart = crate::drivers::uart::Uart::new();
          // Breadcrumb BEFORE the first MMIO access: a bus hang right after
          // this line means the TRNG clock/firewall is not NS-accessible.
          uart.write_line("rng: probing rk3588 trng @0xfe378000");
          if let Err(e) = trng::probe() {
              uart.write(b"rng: rk3588 trng probe failed: ");
              uart.write(e.label().as_bytes());
              uart.write(b" 0x");
              uart.write_hex_u64(u64::from(e.value()));
              uart.write_line("");
              return false;
          }
      }
      let mut ok = true;
      for _ in 0..blocks {
          if *len + 32 > material.len() {
              ok = false;
              break;
          }
          let mut blk = [0u8; 32];
          match trng::read_block(&mut blk) {
              Ok(()) => {
                  for &b in blk.iter() {
                      health::HEALTH_MONITOR.feed(b);
                  }
                  material[*len..*len + 32].copy_from_slice(&blk);
                  *len += 32;
              }
              Err(trng::TrngError::StuckOutput) => {
                  health::HEALTH_MONITOR.force_trip();
                  ok = false;
              }
              Err(_) => ok = false,
          }
          blk.zeroize();
      }
      ok
  }

  #[cfg(not(feature = "soc-rk3588"))]
  fn gather_rk3588_trng(_material: &mut [u8], _len: &mut usize, _blocks: usize) -> bool {
      false
  }

  fn gather_jitter() -> jitter::JitterOutcome {
      let mut work = JITTER_WORK.lock();
      jitter::collect(
          crate::arch::aarch64::counter_value,
          &mut work[..],
          jitter::JITTER_TOUCHES_PER_SAMPLE,
          jitter::JITTER_SAMPLES,
          &health::JITTER_HEALTH_MONITOR,
      )
  }

  // ---------------------------------------------------------------------------
  // Seeding
  // ---------------------------------------------------------------------------

  /// XOR-free, uncredited top-up (legacy API): folds `seed` into the DRBG.
  pub fn mix_entropy(seed: u64) {
      DRBG.lock().reseed(&seed.to_le_bytes());
  }

  /// Gather every available source, reseed the DRBG, classify.  Called
  /// explicitly from kmain; safe to call again (reseeds).
  pub fn init_entropy() -> EntropySource {
      let mut material = [0u8; 192];
      let mut len = 0usize;
      let rndr_ok = gather_rndr(&mut material, &mut len, 8);
      let trng_ok = gather_rk3588_trng(&mut material, &mut len, 2);
      let j = gather_jitter();
      material[len..len + 32].copy_from_slice(&j.seed);
      len += 32;
      let timer = crate::arch::aarch64::counter_value();
      material[len..len + 8].copy_from_slice(&timer.to_le_bytes());
      len += 8;
      let local: u64 = 0;
      let stack = core::ptr::addr_of!(local) as u64;
      material[len..len + 8].copy_from_slice(&stack.to_le_bytes());
      len += 8;

      let hw_healthy = health::HEALTH_MONITOR.is_ok();
      let source = policy::classify(rndr_ok && hw_healthy, trng_ok && hw_healthy, j.healthy);
      DRBG.lock().reseed(&material[..len]);
      material.zeroize();
      JITTER_OK.store(j.healthy, Ordering::Release);
      SOURCE.store(source as u8, Ordering::Release);
      INIT_DONE.store(true, Ordering::Release);
      source
  }

  fn reseed_from_hardware() {
      let mut material = [0u8; 64];
      let mut len = 0usize;
      let src = source();
      let mut gathered = false;
      if src.is_hardware() && health::HEALTH_MONITOR.is_ok() {
          if matches!(src, EntropySource::ArmRndr | EntropySource::ArmRndrAndRk3588Trng) {
              gathered |= gather_rndr(&mut material, &mut len, 4);
          }
          if matches!(src, EntropySource::Rk3588Trng | EntropySource::ArmRndrAndRk3588Trng) {
              gathered |= gather_rk3588_trng(&mut material, &mut len, 1);
          }
      }
      if gathered && health::HEALTH_MONITOR.is_ok() {
          DRBG.lock().reseed(&material[..len]);
          HW_RESEEDS.fetch_add(1, Ordering::Relaxed);
      } else {
          // Nothing creditable: fold the counter so the interval restarts
          // (keeps getrandom from re-trying every call).
          let t = crate::arch::aarch64::counter_value();
          DRBG.lock().reseed(&t.to_le_bytes());
      }
      material.zeroize();
  }

  #[track_caller]
  fn note_pre_init_draw() {
      PRE_INIT_DRAWS.fetch_add(1, Ordering::Relaxed);
      // Allocation-free: may run before the heap exists.
      let loc = core::panic::Location::caller();
      let mut uart = crate::drivers::uart::Uart::new();
      uart.write(b"rng: WARNING pre-init draw from ");
      uart.write(loc.file().as_bytes());
      uart.write(b":");
      uart.write_dec(loc.line());
      uart.write_line("");
  }

  // ---------------------------------------------------------------------------
  // Output
  // ---------------------------------------------------------------------------

  /// Fill `buf` from the DRBG.  Infallible — for session/nonce material only;
  /// long-term keys use `try_getrandom`.
  #[track_caller]
  pub fn getrandom(buf: &mut [u8]) {
      if !INIT_DONE.load(Ordering::Acquire) {
          note_pre_init_draw();
          let _ = init_entropy();
      }
      let reseed_due = DRBG.lock().needs_reseed();
      if reseed_due {
          reseed_from_hardware();
      }
      crate::kernel::cpufeatures::enable_dit();
      DRBG.lock().fill(buf);
      crate::kernel::cpufeatures::disable_dit();
  }

  /// Fill `buf` only if `require_healthy()` passes.  Never lazily initialises.
  #[track_caller]
  pub fn try_getrandom(buf: &mut [u8]) -> Result<(), RngError> {
      if !INIT_DONE.load(Ordering::Acquire) {
          note_pre_init_draw();
          return Err(RngError::NotSeeded);
      }
      require_healthy()?;
      getrandom(buf);
      Ok(())
  }

  // ---------------------------------------------------------------------------
  // C-ENTROPY queries
  // ---------------------------------------------------------------------------

  pub fn source() -> EntropySource {
      EntropySource::from_u8(SOURCE.load(Ordering::Acquire))
  }

  pub fn entropy_ready() -> bool {
      INIT_DONE.load(Ordering::Acquire) && source() != EntropySource::None
  }

  pub fn health_ok() -> bool {
      health::HEALTH_MONITOR.is_ok()
  }

  /// `NEXUSAI_ENTROPY_GATE=warn` (build env) or an HVF build ⇒ `Warn`.
  pub fn gate_mode() -> GateMode {
      policy::gate_mode(option_env!("NEXUSAI_ENTROPY_GATE"), cfg!(feature = "hvf-runtime"))
  }

  /// Record the POST verdict; a failure is sticky (a later pass never clears it).
  pub fn record_post_result(post: PostState) {
      if POST_STATE.load(Ordering::Acquire) == 2 {
          return;
      }
      match post {
          PostState::NotRun => POST_STATE.store(0, Ordering::Release),
          PostState::Pass => POST_STATE.store(1, Ordering::Release),
          PostState::Fail(id) => {
              *POST_FAIL_ID.lock() = id;
              POST_STATE.store(2, Ordering::Release);
          }
      }
  }

  pub fn post_state() -> PostState {
      match POST_STATE.load(Ordering::Acquire) {
          1 => PostState::Pass,
          2 => PostState::Fail(*POST_FAIL_ID.lock()),
          _ => PostState::NotRun,
      }
  }

  /// Run the crypto KATs with the kernel's own primitives and record the result.
  pub fn run_post() -> Result<u8, &'static str> {
      let hooks = crate::kernel::crypto_kat::KatHooks {
          chacha20_block,
          sha256_accel: crate::kernel::cpufeatures::sha256,
          hmac_sha256_accel: crate::kernel::cpufeatures::hmac_sha256,
      };
      let r = crate::kernel::crypto_kat::run_all(&hooks).map_err(|id| id.name());
      record_post_result(match r {
          Ok(_) => PostState::Pass,
          Err(name) => PostState::Fail(name),
      });
      r
  }

  /// Gate for any key that outlives a session (C-ENTROPY).
  pub fn require_healthy() -> Result<(), RngError> {
      if !INIT_DONE.load(Ordering::Acquire) {
          return Err(RngError::NotSeeded);
      }
      let hipaa = crate::kernel::security_config::CONFIG_MANAGER.config().hipaa_mode;
      policy::long_term_key_policy(source(), health_ok(), post_state(), hipaa, gate_mode())
  }

  pub fn boot_gate_decision(hipaa_mode: bool) -> BootGateDecision {
      policy::boot_gate(source(), health_ok(), post_state(), hipaa_mode, gate_mode())
  }

  pub fn hipaa_entropy_failure() -> Option<&'static str> {
      policy::hipaa_entropy_failure(source(), health_ok(), post_state())
  }

  fn trng_version() -> Option<u32> {
      #[cfg(feature = "soc-rk3588")]
      {
          crate::drivers::trng_rk3588::version()
      }
      #[cfg(not(feature = "soc-rk3588"))]
      {
          None
      }
  }

  pub fn status() -> RngStatus {
      RngStatus {
          source: source(),
          health_ok: health_ok(),
          jitter_ok: JITTER_OK.load(Ordering::Acquire),
          post: post_state(),
          gate: gate_mode(),
          pre_init_draws: PRE_INIT_DRAWS.load(Ordering::Relaxed),
          reseeds: DRBG.lock().reseeds(),
          hw_reseeds: HW_RESEEDS.load(Ordering::Relaxed),
          health_samples: health::HEALTH_MONITOR.total_samples(),
          trng_version: trng_version(),
      }
  }

  pub fn status_line() -> alloc::string::String {
      policy::status_line(&status())
  }

  /// Raw hardware bytes (≤ 32 per call recommended), bypassing the DRBG, for
  /// the `rng raw` evidence capture.  Every byte also feeds the health monitor.
  pub fn read_raw_hardware(out: &mut [u8]) -> Result<EntropySource, RngError> {
      let src = source();
      if !src.is_hardware() {
          return Err(RngError::NoHardwareSource);
      }
      let use_trng = matches!(src, EntropySource::Rk3588Trng | EntropySource::ArmRndrAndRk3588Trng);
      for chunk in out.chunks_mut(32) {
          let mut m = [0u8; 32];
          let mut len = 0usize;
          let ok = if use_trng {
              gather_rk3588_trng(&mut m, &mut len, 1)
          } else {
              gather_rndr(&mut m, &mut len, 4)
          };
          if !ok {
              m.zeroize();
              return Err(RngError::HardwareReadFailed);
          }
          chunk.copy_from_slice(&m[..chunk.len()]);
          m.zeroize();
      }
      if !health_ok() {
          return Err(RngError::HealthTripped);
      }
      Ok(if use_trng { EntropySource::Rk3588Trng } else { EntropySource::ArmRndr })
  }

  /// `rng selftest`: re-run the KATs, draw one hardware block, check health.
  pub fn run_selftest() -> Result<(u8, EntropySource), &'static str> {
      let n = run_post()?;
      let src = source();
      if src.is_hardware() {
          let mut probe = [0u8; 32];
          let r = read_raw_hardware(&mut probe);
          probe.zeroize();
          r.map_err(RngError::as_str)?;
      }
      if !health_ok() {
          return Err(RngError::HealthTripped.as_str());
      }
      Ok((n, src))
  }
  ```

- [ ] **Step 4: Make the getrandom-crate hook fail closed.** In `src/main.rs`, replace the tail of `__getrandom_custom`:
  ```rust
      let buf = core::slice::from_raw_parts_mut(dest, len);
      kernel::rng::getrandom(buf);
      0 // Success
  }
  ```
  with:
  ```rust
      let buf = core::slice::from_raw_parts_mut(dest, len);
      // ENT (gap review 2026-09-29 security-crypto-trust-05/06): the getrandom
      // crate feeds RustCrypto/sunset key generation (SSH host key, x25519
      // kex), so it takes the fail-closed path — POST pass, healthy source,
      // hardware source in HIPAA halt mode — and reports a getrandom-0.2
      // custom error code otherwise.
      match kernel::rng::try_getrandom(buf) {
          Ok(()) => 0,
          Err(e) => kernel::rng::policy::getrandom_error_code(e),
      }
  }
  ```

- [ ] **Step 5: Run the tests.**
  ```bash
  cargo test --test kernel_unit_tests --target aarch64-apple-darwin entropy_callsite_lint_tests
  cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_
  ```
  Expected: all pass.

- [ ] **Step 6: Kernel compile gates.** Run the three `cargo check` commands. Expected: no errors. The code at `src/kernel/fs.rs:289` must still resolve `crate::kernel::rng::chacha20_block` through the re-export.

- [ ] **Step 7: Commit.**
  ```bash
  git add src/kernel/rng/mod.rs src/main.rs tests/kernel_unit_tests.rs
  git commit -m "feat(rng): seed from FEAT_RNG, RK3588 TRNG and jitter; gate keys on health

  kernel::rng now uses the ChaCha20 DRBG with SHA-256 reseeds, feeds every
  hardware byte to the SP 800-90B monitor, reseeds from hardware every MiB,
  counts pre-init draws and exposes C-ENTROPY (init_entropy -> EntropySource,
  entropy_ready, health_ok, require_healthy, try_getrandom). The getrandom
  crate hook fails closed. Gap review 2026-09-29 security-crypto-trust-05/06.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 9: Boot wiring, the `rng` CLI, build knobs, HIPAA status, QEMU default CPU and `make test-rng`

**Files:**
- Modify: `src/main.rs`. Insert a block after the `enable_all_peripherals` cfg block (anchor: `boot_info(&mut uart, "nexusai: rk3588 cru peripheral clocks enabled");\n    }`, currently line 1920-1921) and before `// USB host bring-up: PHYs,`.
- Modify: `src/kernel/cli.rs`:
  - `CLI_COMMAND_NAMES` (line 2183): add `b"rng",` after `b"security",`.
  - `console_delegation_required_tier` (line 16245): add `|| name == b"rng"` after `|| name == b"meminfo"`.
  - Dispatch (line 44804): add an `rng` arm before `} else if name == b"hipaa" {`.
  - New fn `handle_rng_command` directly above `fn write_security_status` (line 44032).
- Modify: `src/kernel/security_config.rs:373-375` (`hipaa_failure_reason`)
- Modify: `build.rs`. Insert before `// ── Branding generation (always runs)` (line 1323).
- Modify: `Makefile:109` and add the `test-rng` target after `test-sshd` (ends at line 3989).
- Modify: `tools/medical_test_env/run_e2e.sh:23`
- Modify: `HANDBOOK.md` (CLI table near line 312)
- Test: `tests/kernel_unit_tests.rs` `entropy_callsite_lint_tests` (new test), `make test-rng`

**Interfaces:** Consumes `rng::{run_post, init_entropy, status_line, boot_gate_decision, BootGateDecision, source, hipaa_entropy_failure, run_selftest, read_raw_hardware, RAW_MAX_BYTES, health_ok, EntropySource}` and `crypto_kat::KAT_COUNT`. Produces the serial lines `crypto-post: pass (9/9)`, `rng: source=…` and `nexusai: FATAL — HIPAA mode requires a healthy hardware entropy source …`, the CLI `rng status|selftest|raw <n>`, and the make target `test-rng`.

- [ ] **Step 1: Write the failing boot-order lint test.** Add to `mod entropy_callsite_lint_tests`:
  ```rust
      #[test]
      fn rng_init_precedes_every_key_consumer() {
          let pos = |needle: &str| MAIN_RS.find(needle).unwrap_or_else(|| panic!("missing {needle}"));
          let post = pos("kernel::rng::run_post()");
          let init = pos("kernel::rng::init_entropy()");
          assert!(post < init, "POST must run before seeding");
          for consumer in [
              "kernel::crypto_backend::init_crypto_backends()",
              "kernel::keystore::register_default_software_backend()",
              "kernel::fs::init();",
              "kernel::sshd::init()",
          ] {
              assert!(init < pos(consumer), "init_entropy must precede {consumer}");
          }
          assert!(MAIN_RS.contains("kernel::rng::boot_gate_decision("));
      }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_init_precedes_every_key_consumer`. Expected: panic `missing kernel::rng::run_post()`.

- [ ] **Step 3: Insert the boot block in `src/main.rs`** right after the anchor:
  ```rust
      // ── Crypto POST + explicit entropy bring-up (ENT, gap review 2026-09-29
      // security-crypto-trust-05/06/v05) ───────────────────────────────────
      // Placement: after the final MMU policy (the RK3588 TRNG at 0xFE378000
      // lives in the device window) and heap init (the AEAD KATs allocate);
      // BEFORE crypto_backend, keystore, fs, net and sshd — i.e. before
      // anything that generates or wraps a key.  `pre-init-draws=0` in the
      // status line proves nothing drew randomness earlier (make test-rng;
      // host lint rng_init_precedes_every_key_consumer).  HIPAA mode here is
      // the compile-time default (the fs override is read much later), so a
      // HIPAA image without a healthy hardware source or with a failed POST
      // halts exactly like the provisioned-seed gate below; dev images opt
      // out only via NEXUSAI_ENTROPY_GATE=warn or hvf-runtime, and then
      // `security` reports hipaa=no.  UCF RNG-001/002/003.
      {
          match kernel::rng::run_post() {
              Ok(n) => {
                  uart.write("crypto-post: pass (".as_bytes());
                  uart.write_dec(u32::from(n));
                  uart.write("/".as_bytes());
                  uart.write_dec(u32::from(kernel::crypto_kat::KAT_COUNT));
                  uart.write_line(")");
              }
              Err(id) => {
                  uart.write("crypto-post: FAIL ".as_bytes());
                  uart.write_line(id);
              }
          }
          let _source = kernel::rng::init_entropy();
          uart.write_line(&kernel::rng::status_line());
          let hipaa = kernel::security_config::CONFIG_MANAGER.config().hipaa_mode;
          match kernel::rng::boot_gate_decision(hipaa) {
              kernel::rng::BootGateDecision::Continue => {}
              kernel::rng::BootGateDecision::ContinueDegraded(e) => {
                  uart.write("nexusai: WARNING — entropy gate degraded (".as_bytes());
                  uart.write(e.as_str().as_bytes());
                  uart.write_line("); long-term keys follow rng::require_healthy — not for PHI");
                  kernel::logging::log_security(
                      0,
                      "rng",
                      "entropy-gate",
                      kernel::rng::source().label(),
                      kernel::logging::LogOutcome::Failure,
                      e.as_str(),
                  );
              }
              kernel::rng::BootGateDecision::Halt(e) => {
                  uart.write(
                      "nexusai: FATAL — HIPAA mode requires a healthy hardware entropy source and a passing crypto self-test ("
                          .as_bytes(),
                  );
                  uart.write(e.as_str().as_bytes());
                  uart.write_line("); halting");
                  loop {
                      unsafe {
                          core::arch::asm!("wfe", options(nomem, nostack, preserves_flags));
                      }
                  }
              }
          }
      }
  ```

- [ ] **Step 4: Report entropy in the HIPAA verdict.** In `src/kernel/security_config.rs`, replace:
  ```rust
  pub fn hipaa_failure_reason() -> Option<&'static str> {
      CONFIG_MANAGER.config().validate_hipaa().err()
  }
  ```
  with:
  ```rust
  pub fn hipaa_failure_reason() -> Option<&'static str> {
      // ENT (2026-09-29): a device without a healthy hardware entropy source
      // or with a failed crypto POST is not HIPAA-compliant even when a dev
      // gate (`NEXUSAI_ENTROPY_GATE=warn`, hvf-runtime) let it boot.
      CONFIG_MANAGER
          .config()
          .validate_hipaa()
          .err()
          .or_else(crate::kernel::rng::hipaa_entropy_failure)
  }
  ```

- [ ] **Step 5: Add the CLI.** In `src/kernel/cli.rs`, place this fn directly above `fn write_security_status(`:
  ```rust
  /// `rng status|selftest|raw <n>` — entropy status, on-demand POST + hardware
  /// draw, and raw hardware bytes for offline SP 800-90B assessment
  /// (tools/rng_capture.py).  Raw bytes bypass the DRBG and are never used
  /// as key material.  ENT, gap review 2026-09-29 security-crypto-trust-05.
  fn handle_rng_command(args: &[u8], uart: &mut drivers::uart::Uart) {
      let (sub, rest) = split_once_space(trim_spaces(args));
      match sub {
          b"" | b"status" => uart.write_line(&kernel::rng::status_line()),
          b"selftest" => match kernel::rng::run_selftest() {
              Ok((n, src)) => {
                  write_bytes(uart, b"rng selftest: pass kat=");
                  write_u64(uart, u64::from(n));
                  write_bytes(uart, b"/");
                  write_u64(uart, u64::from(kernel::crypto_kat::KAT_COUNT));
                  write_bytes(uart, b" hw=");
                  write_bytes(
                      uart,
                      if src.is_hardware() { src.label().as_bytes() } else { b"none" },
                  );
                  if kernel::rng::health_ok() {
                      write_bytes(uart, b" health=ok\r\n");
                  } else {
                      write_bytes(uart, b" health=TRIPPED\r\n");
                  }
              }
              Err(reason) => {
                  write_bytes(uart, b"rng selftest: FAIL ");
                  write_bytes(uart, reason.as_bytes());
                  write_bytes(uart, b"\r\n");
              }
          },
          b"raw" => {
              let n = parse_u64_ascii(trim_spaces(rest)).unwrap_or(0) as usize;
              if n == 0 || n > kernel::rng::RAW_MAX_BYTES {
                  write_bytes(uart, b"rng: usage rng raw <1..1048576>\r\n");
                  return;
              }
              const HEX: &[u8; 16] = b"0123456789abcdef";
              let mut remaining = n;
              let mut src = kernel::rng::EntropySource::None;
              while remaining > 0 {
                  let take = remaining.min(32);
                  let mut chunk = [0u8; 32];
                  match kernel::rng::read_raw_hardware(&mut chunk[..take]) {
                      Ok(s) => src = s,
                      Err(e) => {
                          write_bytes(uart, b"rng raw: FAIL ");
                          write_bytes(uart, e.as_str().as_bytes());
                          write_bytes(uart, b"\r\n");
                          return;
                      }
                  }
                  let mut line = [0u8; 64];
                  for (i, b) in chunk[..take].iter().enumerate() {
                      line[2 * i] = HEX[(b >> 4) as usize];
                      line[2 * i + 1] = HEX[(b & 0xF) as usize];
                  }
                  write_bytes(uart, b"rng raw: ");
                  write_bytes(uart, &line[..take * 2]);
                  write_bytes(uart, b"\r\n");
                  remaining -= take;
              }
              write_bytes(uart, b"rng raw: done bytes=");
              write_u64(uart, n as u64);
              write_bytes(uart, b" source=");
              write_bytes(uart, src.label().as_bytes());
              write_bytes(uart, b"\r\n");
          }
          _ => write_bytes(uart, b"rng: usage rng [status|selftest|raw <bytes>]\r\n"),
      }
  }
  ```
  In the dispatch chain, change:
  ```rust
      } else if name == b"security" {
          write_security_status(uart);
      } else if name == b"hipaa" {
  ```
  to:
  ```rust
      } else if name == b"security" {
          write_security_status(uart);
      } else if name == b"rng" {
          handle_rng_command(args, uart);
      } else if name == b"hipaa" {
  ```
  Also add `b"rng",` after `b"security",` in `CLI_COMMAND_NAMES`, and `|| name == b"rng"` after `|| name == b"meminfo"` in `console_delegation_required_tier`. Every `rng` subcommand is read-only inspection, so it belongs in the Advisory tier. `write_u64` (`cli.rs:3970`) and `parse_u64_ascii` (`cli.rs:22852`) already exist.

- [ ] **Step 6: Add the build knobs to `build.rs`.** Insert before `    // ── Branding generation (always runs)`:
  ```rust
      // ── ENT (gap review 2026-09-29): entropy gate + RK3588 TRNG build knobs ──
      // NEXUSAI_ENTROPY_GATE=warn lets a DEV image boot without a healthy
      // hardware entropy source (the kernel then reports `SEC hipaa=no`);
      // unset or "halt" keeps the fail-closed default.  NEXUSAI_RK3588_TRNG=off
      // skips the TRNG probe (board bring-up bisect only).  Release images must
      // leave both unset (see plan handoff to CI/SUPPLY).  Only exact values
      // pass through.  Controls: SOC2 CC7.1, ISO 27001 A.8.24,
      // IEC 81001-5-1 §5.4.5.
      for (name, allowed) in [
          ("NEXUSAI_ENTROPY_GATE", ["warn", "halt"]),
          ("NEXUSAI_RK3588_TRNG", ["off", "on"]),
      ] {
          println!("cargo:rerun-if-env-changed={name}");
          if let Ok(v) = std::env::var(name) {
              let v = v.trim().to_ascii_lowercase();
              if allowed.contains(&v.as_str()) {
                  println!("cargo:rustc-env={name}={v}");
              } else {
                  println!("cargo:warning={name} ignored: expected one of {allowed:?}, got {v:?}");
              }
          }
      }
  ```

- [ ] **Step 7: Switch the QEMU default CPU to one with FEAT_RNG.** Replace `Makefile:109` `QEMU_CPU   ?= -cpu cortex-a72` with:
  ```make
  # -cpu max (2026-09-29, ENT / gap review security-crypto-trust-05): exposes
  # FEAT_RNG (RNDR, backed by the host RNG) under TCG.  HIPAA kernels now halt
  # at boot without a healthy hardware entropy source, and cortex-a72 has none.
  # `make run-llm` has used -cpu max for months.  `make test-rng` still boots
  # cortex-a72 once to prove the halt path.
  QEMU_CPU   ?= -cpu max
  ```
  Leave the two HVF→TCG fallbacks at `Makefile:1281` and `:1430` on cortex-a72. They boot `hvf-runtime` kernels, whose gate is `warn`. In `tools/medical_test_env/run_e2e.sh:23`, change `QEMU_CPU="${QEMU_CPU:--cpu cortex-a72}"` to `QEMU_CPU="${QEMU_CPU:--cpu max}"`.

- [ ] **Step 8: Add `make test-rng`** after the `test-sshd` recipe (after its `echo "test-sshd: PASS"` line):
  ```make
  test-rng:
  	# ENT (gap review 2026-09-29 security-crypto-trust-05/06/v05): crypto POST,
  	# explicit entropy init (pre-init-draws=0), rng CLI, and the HIPAA halt on
  	# a CPU without FEAT_RNG.  Same boot prerequisites as test-cli.
  	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
  	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
  	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
  	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
  	@rm -f /tmp/edgerng.in /tmp/edgerng.out $(STATE_DIR)/rng-serial.log $(STATE_DIR)/rng-nohw-serial.log
  	@mkdir -p $(STATE_DIR)
  	@mkfifo /tmp/edgerng.in /tmp/edgerng.out
  	@cat /tmp/edgerng.out > $(STATE_DIR)/rng-serial.log & outpid=$$!; \
  	qemu-system-aarch64 \
  		-M virt \
  		-cpu max \
  		-smp 4 \
  		-m 512M \
  		-display none \
  		-monitor none \
  		-device virtio-gpu-pci \
  		-serial pipe:/tmp/edgerng \
  		-kernel $(KERNEL_ELF) & qpid=$$!; \
  	sleep 4; \
  	printf 'rng status\nrng selftest\nrng raw 64\nsecurity\n' > /tmp/edgerng.in; \
  	sleep 8; \
  	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
  	rm -f /tmp/edgerng.in /tmp/edgerng.out; \
  	grep -Eq "crypto-post: pass \(9/9\)" $(STATE_DIR)/rng-serial.log || { echo "test-rng: POST did not pass"; exit 1; }; \
  	grep -Eq "rng: source=arm-rndr health=ok post=pass" $(STATE_DIR)/rng-serial.log || { echo "test-rng: FEAT_RNG source not healthy"; exit 1; }; \
  	grep -Eq "pre-init-draws=0 " $(STATE_DIR)/rng-serial.log || { echo "test-rng: randomness drawn before init_entropy"; exit 1; }; \
  	grep -Eq "rng: WARNING pre-init draw" $(STATE_DIR)/rng-serial.log && { echo "test-rng: pre-init draw reported"; exit 1; } || true; \
  	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/rng-serial.log || { echo "test-rng: missing CLI banner"; exit 1; }; \
  	grep -Eq "rng selftest: pass kat=9/9 hw=arm-rndr health=ok" $(STATE_DIR)/rng-serial.log || { echo "test-rng: selftest failed"; exit 1; }; \
  	grep -Eq "rng raw: done bytes=64 source=arm-rndr" $(STATE_DIR)/rng-serial.log || { echo "test-rng: raw capture failed"; exit 1; }; \
  	grep -Eq "SEC reason=rng:" $(STATE_DIR)/rng-serial.log && { echo "test-rng: HIPAA verdict blames entropy"; exit 1; } || true
  	@perl -e 'alarm shift; exec @ARGV' 25 qemu-system-aarch64 -M virt -cpu cortex-a72 -smp 4 -m 512M -display none -monitor none -device virtio-gpu-pci -serial stdio -kernel $(KERNEL_ELF) > $(STATE_DIR)/rng-nohw-serial.log 2>&1 || true
  	@grep -Eq "rng: source=(jitter-only|none) " $(STATE_DIR)/rng-nohw-serial.log || { echo "test-rng: cortex-a72 misclassified"; exit 1; }
  	@grep -Eq "HIPAA mode requires a healthy hardware entropy source" $(STATE_DIR)/rng-nohw-serial.log || { echo "test-rng: no HIPAA halt without hardware entropy"; exit 1; }
  	@grep -Eq "uart cli ready" $(STATE_DIR)/rng-nohw-serial.log && { echo "test-rng: booted past the entropy gate"; exit 1; } || true
  	@echo "test-rng: PASS"
  ```
  Recipe lines must start with a TAB. Also, in the big `.PHONY:` line at `Makefile:393`, change ` test-sshd test-cloud` to ` test-sshd test-rng test-cloud`.

- [ ] **Step 9: Update HANDBOOK.md.** After the row `| \`security\` | HIPAA gate status + reason (if blocked) |` (line 312), add:
  ```markdown
  | `rng status` | Entropy source (`arm-rndr` / `rk3588-trng` / `jitter-only` / `none`), SP 800-90B health, crypto POST, gate mode, `pre-init-draws` |
  | `rng selftest` | Re-run the 9 crypto KATs + one hardware entropy draw |
  | `rng raw <n>` | Dump `n` raw hardware entropy bytes (≤ 1 MiB) as hex for `tools/rng_capture.py`; never key material |
  ```

- [ ] **Step 10: Host tests and compile gates.**
  ```bash
  cargo test --test kernel_unit_tests --target aarch64-apple-darwin entropy_callsite_lint_tests
  ```
  Expected: 3 passed. Then run the three `cargo check` commands. Expected: no errors.

- [ ] **Step 11: QEMU check.**
  ```bash
  make test-rng
  make test-cli
  make test-sshd
  ```
  Expected:
  - `test-rng: PASS`, `test-cli: PASS`, `test-sshd: PASS`.
  - `.state/rng-serial.log` contains `crypto-post: pass (9/9)` and `rng: source=arm-rndr health=ok post=pass jitter=ok gate=halt pre-init-draws=0 reseeds=1 hw-reseeds=0 health-samples=64 trng=absent`. If jitter fails under TCG, `jitter=fail` is acceptable.
  - `.state/rng-nohw-serial.log` ends with the FATAL line.

  If `pre-init-draws` is non-zero, the preceding `rng: WARNING pre-init draw from <file>:<line>` names the caller. Move that caller after the entropy block, or move the block earlier (never before `vm::bootstrap_identity_map`). Do not relax the assertion.

- [ ] **Step 12: Commit.**
  ```bash
  git add src/main.rs src/kernel/cli.rs src/kernel/security_config.rs build.rs Makefile tools/medical_test_env/run_e2e.sh HANDBOOK.md tests/kernel_unit_tests.rs
  git commit -m "feat(boot): run crypto POST and explicit entropy init before any key consumer

  HIPAA images halt without a healthy hardware entropy source or a passing
  POST; dev escape via NEXUSAI_ENTROPY_GATE=warn / hvf-runtime (reported as
  hipaa=no). Adds rng status|selftest|raw, QEMU default -cpu max (FEAT_RNG)
  and make test-rng (positive boot + cortex-a72 halt).
  Gap review 2026-09-29 security-crypto-trust-05/06/v05.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 10: Route long-term key draws through `try_getrandom`

**Files:**
- Modify: `src/kernel/fs.rs:193-205`. This is the `_ =>` (ephemeral) arm of `init_encryption`.
- Modify: `src/kernel/auth/mfa.rs:71-89` (`generate_secret`)
- Modify: `src/kernel/auth/step_up.rs:76-81` (`EnrolError`) and `:375` (`enroll`)
- Modify: `src/kernel/disk_crypto.rs:91-102` (`DiskCryptoError`) and `:177-179` (`provision_master_key`)
- Test: `tests/kernel_unit_tests.rs` `entropy_callsite_lint_tests`

**Interfaces:** Consumes `rng::try_getrandom` and `RngError::as_str`. Produces `mfa::generate_secret(u32) -> Result<TotpSecret, crate::kernel::rng::RngError>`, `EnrolError::EntropyUnavailable` and `DiskCryptoError::EntropyUnavailable`.

- [ ] **Step 1: Write the failing lint test.** Add to `mod entropy_callsite_lint_tests`:
  ```rust
      const FS_RS: &str = include_str!("../src/kernel/fs.rs");
      const MFA_RS: &str = include_str!("../src/kernel/auth/mfa.rs");
      const STEP_UP_RS: &str = include_str!("../src/kernel/auth/step_up.rs");
      const DISK_CRYPTO_RS: &str = include_str!("../src/kernel/disk_crypto.rs");

      #[test]
      fn long_term_keys_use_the_fail_closed_path() {
          assert!(FS_RS.contains("crate::kernel::rng::try_getrandom(key_bytes)"));
          assert!(MFA_RS.contains("crate::kernel::rng::try_getrandom(&mut secret)"));
          assert!(STEP_UP_RS.contains("EnrolError::EntropyUnavailable"));
          assert!(DISK_CRYPTO_RS.contains("crate::kernel::rng::try_getrandom(&mut key)"));
      }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin long_term_keys_use_the_fail_closed_path`. Expected: FAIL at the first assertion.

- [ ] **Step 3: Change `fs.rs`.** In `init_encryption`, replace:
  ```rust
          _ => {
              crate::kernel::rng::getrandom(key_bytes);
  ```
  with:
  ```rust
          _ => {
              // ENT (2026-09-29, security-crypto-trust-05): a per-boot volume
              // key is long-term material — refuse it unless the entropy
              // policy passes (POST, health, hardware source in HIPAA halt mode).
              if let Err(e) = crate::kernel::rng::try_getrandom(key_bytes) {
                  for b in key_bytes.iter_mut() {
                      *b = 0;
                  }
                  return Err(e.as_str());
              }
  ```
  The existing all-zero check below stays.

- [ ] **Step 4: Change `mfa.rs`.** Replace the body and signature of `generate_secret`:
  ```rust
  /// Generate a fresh 32-byte TOTP secret through the fail-closed entropy
  /// path (ENT, 2026-09-29): a TOTP secret lives for the whole enrolment, so
  /// it is refused — and the refusal audited — unless `rng::require_healthy()`
  /// passes.  The returned `TotpSecret` zeroes itself on drop.
  pub fn generate_secret(user_id: u32) -> Result<TotpSecret, crate::kernel::rng::RngError> {
      let mut secret = [0u8; 32];
      if let Err(e) = crate::kernel::rng::try_getrandom(&mut secret) {
          audit_log(
              user_id,
              AuditAction::MfaEnroll,
              "mfa_secret",
              AuditResult::Failure,
              crypto::crc32(&user_id.to_le_bytes()),
          );
          return Err(e);
      }
      audit_log(
          user_id,
          AuditAction::MfaEnroll,
          "mfa_secret",
          AuditResult::Success,
          // Hash the secret-derivation salt (user_id), never the secret itself.
          crypto::crc32(&user_id.to_le_bytes()),
      );
      Ok(TotpSecret(secret))
  }
  ```

- [ ] **Step 5: Change `step_up.rs`.** Add a variant to `EnrolError`:
  ```rust
      /// The entropy policy refused a long-term secret (rng::require_healthy).
      EntropyUnavailable,
  ```
  In `enroll`, replace `let secret = super::mfa::generate_secret(user_id);` with:
  ```rust
      let secret = super::mfa::generate_secret(user_id).map_err(|_| EnrolError::EntropyUnavailable)?;
  ```

- [ ] **Step 6: Change `disk_crypto.rs`.** Add to `DiskCryptoError`:
  ```rust
      /// The entropy policy refused a new master key (rng::require_healthy).
      EntropyUnavailable,
  ```
  In `provision_master_key`, replace `crate::kernel::rng::getrandom(&mut key);` with:
  ```rust
      if crate::kernel::rng::try_getrandom(&mut key).is_err() {
          return Err(DiskCryptoError::EntropyUnavailable);
      }
  ```

- [ ] **Step 7: Run the tests and gates.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin entropy_callsite_lint_tests` (expected: 4 passed), the three `cargo check` commands (expected: no errors; `grep -rn "EnrolError::\|DiskCryptoError::" src/` shows no non-exhaustive match breaks), and then `make test-rng && make test-cli`. Expected: both PASS.

- [ ] **Step 8: Commit.**
  ```bash
  git add src/kernel/fs.rs src/kernel/auth/mfa.rs src/kernel/auth/step_up.rs src/kernel/disk_crypto.rs tests/kernel_unit_tests.rs
  git commit -m "fix(security): refuse long-term keys unless the entropy policy passes

  Ephemeral FS volume key, TOTP secrets and the FDE master key now use
  rng::try_getrandom (C-ENTROPY). Gap review 2026-09-29 security-crypto-trust-05.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 11: WPA2 SNonce from the CSPRNG

**Files:**
- Modify: `src/drivers/wifi_rk3588.rs:1713-1728`
- Test: `tests/kernel_unit_tests.rs` `entropy_callsite_lint_tests`

**Interfaces:** Consumes `rng::try_getrandom`.

- [ ] **Step 1: Write the failing lint test.** Add:
  ```rust
      const WIFI_RS: &str = include_str!("../src/drivers/wifi_rk3588.rs");

      #[test]
      fn wifi_snonce_comes_from_the_csprng() {
          assert!(!WIFI_RS.contains("0xDEAD_BEEF_CAFE_1234"));
          assert!(!WIFI_RS.contains("Galois LFSR"));
          assert!(WIFI_RS.contains("crate::kernel::rng::try_getrandom(&mut session.snonce)"));
      }
  ```

- [ ] **Step 2: Run and watch it fail.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin wifi_snonce_comes_from_the_csprng`. Expected: FAIL at the first assertion.

- [ ] **Step 3: Implement.** Replace the block from `// Generate a random STA nonce (SNonce).` through the closing `}` of the LFSR scope (the `*byte = (lfsr & 0xFF) as u8;` loop) with:
  ```rust
              // STA nonce (SNonce) from the kernel CSPRNG through the
              // fail-closed path.  Until 2026-09-29 this was a Galois LFSR
              // seeded with a CONSTANT, so every association reused the same
              // SNonce (gap review security-crypto-trust-07).  RSNA nonces must
              // be fresh and unpredictable per handshake; abort the
              // association rather than proceed without one.
              if crate::kernel::rng::try_getrandom(&mut session.snonce).is_err() {
                  WIFI_STATUS = WifiStatus::AuthFailed;
                  return false;
              }
  ```

- [ ] **Step 4: Run the tests and gates.** Run `cargo test --test kernel_unit_tests --target aarch64-apple-darwin entropy_callsite_lint_tests` (expected: 5 passed) and then `cargo check --target aarch64-unknown-none --features board-orangepi-5b` (expected: no errors).

- [ ] **Step 5: Commit.**
  ```bash
  git add src/drivers/wifi_rk3588.rs tests/kernel_unit_tests.rs
  git commit -m "fix(wifi): draw the WPA2 SNonce from the CSPRNG instead of a constant LFSR

  Gap review 2026-09-29 security-crypto-trust-07 (scaffold path; fixed before
  the SDIO supplicant becomes real).

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 12: Raw-capture evidence tool

**Files:**
- Create: `tools/rng_capture.py`
- Create: `tests/python/test_rng_capture.py`
- Modify: `tests/python/run_python_tests.sh`. Add `"test_rng_capture.py"` to `HOST_ONLY_TESTS`.

**Interfaces:** Consumes the `rng raw:` serial format from Task 9. Produces `python3 tools/rng_capture.py <serial.log> --out <bin> --json <json>` (exit 0 only on a complete capture) and the functions `extract`, `mcv_min_entropy`, `chi_square_uniform`, `shannon_bits_per_byte` and `summarize`.

- [ ] **Step 1: Write the failing test** `tests/python/test_rng_capture.py`:
  ```python
  #!/usr/bin/env python3
  """Host tests for tools/rng_capture.py (ENT, gap review 2026-09-29
  security-crypto-trust-05 board evidence)."""
  from __future__ import annotations

  import json
  import os
  import pathlib
  import subprocess
  import sys
  import tempfile
  import unittest

  REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
  sys.path.insert(0, str(REPO_ROOT / "tools"))
  import rng_capture  # type: ignore  # noqa: E402


  def _log(data: bytes, declared: int | None = None, source: str = "rk3588-trng") -> str:
      lines = ["boot noise", "rng: source=rk3588-trng health=ok"]
      for i in range(0, len(data), 32):
          lines.append("rng raw: " + data[i:i + 32].hex() + "\r")
      if declared is not None:
          lines.append(f"rng raw: done bytes={declared} source={source}")
      return "\n".join(lines) + "\n"


  class ExtractTests(unittest.TestCase):
      def test_extracts_bytes_and_metadata(self):
          data = bytes(range(64))
          got, meta = rng_capture.extract(_log(data, 64))
          self.assertEqual(got, data)
          self.assertEqual(meta, {"declared_bytes": 64, "source": "rk3588-trng"})

      def test_done_line_is_not_parsed_as_hex(self):
          got, _ = rng_capture.extract("rng raw: done bytes=0 source=arm-rndr\n")
          self.assertEqual(got, b"")


  class EstimatorTests(unittest.TestCase):
      def test_constant_data_has_zero_min_entropy(self):
          self.assertAlmostEqual(rng_capture.mcv_min_entropy(b"\x00" * 4096), 0.0)

      def test_random_data_is_near_eight_bits(self):
          h = rng_capture.mcv_min_entropy(os.urandom(1 << 16))
          self.assertGreater(h, 7.0)
          self.assertLessEqual(h, 8.0)


  class CliTests(unittest.TestCase):
      def test_incomplete_capture_exits_nonzero(self):
          with tempfile.TemporaryDirectory() as d:
              log = pathlib.Path(d) / "s.log"
              log.write_text(_log(os.urandom(64), declared=128))
              res = subprocess.run(
                  [sys.executable, str(REPO_ROOT / "tools/rng_capture.py"), str(log)],
                  capture_output=True, text=True,
              )
              self.assertEqual(res.returncode, 1)

      def test_complete_capture_writes_bin_and_json(self):
          with tempfile.TemporaryDirectory() as d:
              data = os.urandom(4096)
              log = pathlib.Path(d) / "s.log"
              log.write_text(_log(data, declared=4096))
              out_bin = pathlib.Path(d) / "r.bin"
              out_json = pathlib.Path(d) / "r.json"
              res = subprocess.run(
                  [sys.executable, str(REPO_ROOT / "tools/rng_capture.py"), str(log),
                   "--out", str(out_bin), "--json", str(out_json)],
                  capture_output=True, text=True,
              )
              self.assertEqual(res.returncode, 0, res.stderr)
              self.assertEqual(out_bin.read_bytes(), data)
              summary = json.loads(out_json.read_text())
              self.assertTrue(summary["complete"])
              self.assertEqual(summary["bytes"], 4096)
              self.assertEqual(summary["source"], "rk3588-trng")


  if __name__ == "__main__":
      unittest.main(verbosity=2)
  ```

- [ ] **Step 2: Run and watch it fail.** Run `python3 tests/python/test_rng_capture.py`. Expected: `ModuleNotFoundError: No module named 'rng_capture'`.

- [ ] **Step 3: Implement `tools/rng_capture.py`.**
  ```python
  #!/usr/bin/env python3
  """Extract `rng raw:` hex lines from a NexusAI serial log and estimate min-entropy.

  Board evidence for UCF RNG-001/RNG-002 (gap review 2026-09-29,
  security-crypto-trust-05; plan docs/superpowers/plans/2026-09-29-gap-entropy.md).
  Implements the SP 800-90B §6.3.1 Most Common Value estimate plus a chi-square
  and Shannon summary.  It is NOT a substitute for the full NIST SP 800-90B
  `ea_non_iid` suite; the JSON is the archived evidence and the .bin is the
  input for ea_non_iid.
  """
  from __future__ import annotations

  import argparse
  import json
  import math
  import re
  import sys
  from pathlib import Path

  RAW_RE = re.compile(r"rng raw: ([0-9a-f]{2,64})\s*$")
  DONE_RE = re.compile(r"rng raw: done bytes=(\d+) source=(\S+)")


  def extract(text: str) -> tuple[bytes, dict]:
      data = bytearray()
      meta: dict = {}
      for line in text.splitlines():
          line = line.strip("\r")
          m = DONE_RE.search(line)
          if m:
              meta = {"declared_bytes": int(m.group(1)), "source": m.group(2)}
              continue
          m = RAW_RE.search(line)
          if m and len(m.group(1)) % 2 == 0:
              data.extend(bytes.fromhex(m.group(1)))
      return bytes(data), meta


  def mcv_min_entropy(data: bytes) -> float:
      """SP 800-90B §6.3.1: H = -log2(p_u), p_u = min(1, p̂ + 2.576·sqrt(p̂(1-p̂)/(n-1)))."""
      n = len(data)
      if n < 2:
          return 0.0
      counts = [0] * 256
      for b in data:
          counts[b] += 1
      p_hat = max(counts) / n
      p_u = min(1.0, p_hat + 2.576 * math.sqrt(p_hat * (1.0 - p_hat) / (n - 1)))
      return -math.log2(p_u)


  def chi_square_uniform(data: bytes) -> float:
      n = len(data)
      if n == 0:
          return 0.0
      counts = [0] * 256
      for b in data:
          counts[b] += 1
      e = n / 256.0
      return sum((c - e) ** 2 / e for c in counts)


  def shannon_bits_per_byte(data: bytes) -> float:
      n = len(data)
      if n == 0:
          return 0.0
      counts = [0] * 256
      for b in data:
          counts[b] += 1
      return -sum((c / n) * math.log2(c / n) for c in counts if c)


  def summarize(data: bytes, meta: dict) -> dict:
      declared = meta.get("declared_bytes")
      return {
          "bytes": len(data),
          "declared_bytes": declared,
          "source": meta.get("source"),
          "complete": declared is not None and declared == len(data) and len(data) > 0,
          "mcv_min_entropy_bits_per_byte": round(mcv_min_entropy(data), 4),
          "chi_square_255df": round(chi_square_uniform(data), 2),
          "shannon_bits_per_byte": round(shannon_bits_per_byte(data), 4),
      }


  def main(argv: list[str] | None = None) -> int:
      ap = argparse.ArgumentParser(description=__doc__)
      ap.add_argument("log", type=Path)
      ap.add_argument("--out", type=Path, help="write the raw bytes here")
      ap.add_argument("--json", type=Path, help="write the summary JSON here")
      args = ap.parse_args(argv)
      data, meta = extract(args.log.read_text(errors="replace"))
      summary = summarize(data, meta)
      if args.out:
          args.out.parent.mkdir(parents=True, exist_ok=True)
          args.out.write_bytes(data)
      text = json.dumps(summary, indent=2, sort_keys=True)
      if args.json:
          args.json.parent.mkdir(parents=True, exist_ok=True)
          args.json.write_text(text + "\n")
      print(text)
      return 0 if summary["complete"] else 1


  if __name__ == "__main__":
      sys.exit(main())
  ```
  Then add `"test_rng_capture.py"` as a new line inside the `HOST_ONLY_TESTS=(` array in `tests/python/run_python_tests.sh`.

- [ ] **Step 4: Run the tests.** Run `python3 tests/python/test_rng_capture.py`. Expected: `OK` (6 tests).

- [ ] **Step 5: Commit.**
  ```bash
  git add tools/rng_capture.py tests/python/test_rng_capture.py tests/python/run_python_tests.sh
  git commit -m "feat(tools): add rng_capture.py for SP 800-90B MCV evidence from rng raw

  Gap review 2026-09-29 security-crypto-trust-05 (board evidence).

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

### Task 13: Document the design as built (UCF RNG-003, crypto statement, threat model)

**Files:**
- Modify: `docs/compliance/UCF_CONTROLS.yaml`. Rewrite the RNG-001 and RNG-002 descriptions and implementations; add RNG-003 after RNG-002.
- Modify: `docs/compliance/THREAT_MODEL.md:47`, `CRYPTO_MODULE_STATEMENT.md` (§2.1 row 8, line 165, §10), `READINESS_ASSESSMENT.md:82,271`, `risks.yaml` R-009, `SOUP_ANNOTATIONS.yaml` `getrandom`
- Regenerate: the `ucf_export.py --emit` outputs and `SOUP_REGISTER.md`

**Interfaces:** Consumes C-UCFCHECK. Statuses stay `partial` until the Board verification batch passes, which flips them.

- [ ] **Step 1: Write the failing check.** Run `grep -n 'id: RNG-003' docs/compliance/UCF_CONTROLS.yaml`. Expected: no output.

- [ ] **Step 2: Edit RNG-001.**
  - `title:` becomes `Cryptographically secure RNG seeded from hardware entropy`.
  - `description:` becomes: `Long-term key material comes only from rng::try_getrandom / require_healthy: a ChaCha20 DRBG (SHA-256 reseed extractor, fast key erasure, hardware reseed every MiB) seeded from the RK3588 TRNG_NS and/or ARM FEAT_RNG; CPU jitter is mixed but never credited.`
  - `implementation:` lists `src/kernel/rng/{mod,drbg,policy,jitter}.rs`, `src/drivers/trng_rk3588.rs` and the fail-closed `__getrandom_custom` in `src/main.rs`.
  - `test_procedure:` becomes: `1. cargo test --test kernel_unit_tests --target aarch64-apple-darwin rng_ trng_rk3588_tests entropy_callsite_lint_tests. 2. make test-rng. 3. Board: rng status/selftest + rng raw 1048576 → tools/rng_capture.py (MCV ≥ 7.0 bits/byte) and NIST ea_non_iid on the .bin.`
  - `evidence_artifact:` becomes `["src/kernel/rng/mod.rs", "src/drivers/trng_rk3588.rs", "tests/kernel_unit_tests.rs", "Makefile test-rng"]`.
  - `current_state.status` stays `partial`, with notes `"Code-complete (ENT plan 2026-09-29); QEMU evidence: make test-rng. Pending: Orange Pi 5B board batch (TRNG probe, raw capture) — docs/superpowers/plans/2026-09-29-gap-entropy.md."` and `references: ["src/kernel/rng/mod.rs", "src/drivers/trng_rk3588.rs", "docs/superpowers/plans/2026-09-29-gap-entropy.md"]`.

- [ ] **Step 3: Edit RNG-002.**
  - `title:` becomes `NIST SP 800-90B continuous health tests, fail-closed for long-term keys`.
  - `description:` becomes: `RCT + non-overlapping APT (SP 800-90B §4.4) on every hardware entropy byte (H=8: RCT C=5, APT W=512 C=16) and on jitter deltas (H=1: C=31 / 325). A trip is sticky, audited, stops new entropy credit, makes rng::require_healthy refuse long-term keys and the getrandom-crate hook return an error; HIPAA boots halt when no healthy hardware source exists. Session material continues from the already-seeded DRBG (SP 800-90A).`
  - `implementation:` lists `src/kernel/rng/health.rs` and `policy.rs`.
  - `test_procedure:` becomes `cargo test ... rng_pure (cutoffs_match_sp800_90b, apt_windows_do_not_overlap), rng_policy_tests, make test-rng`.
  - `automation_status:` becomes `automated`.
  - `current_state` stays `partial`, with notes `"Code-complete and host/QEMU-verified; RK3588 TRNG feeding pending board batch."` and matching references.

- [ ] **Step 4: Add RNG-003** directly after RNG-002's `remediation` block:
  ```yaml
  - id: RNG-003
    title: Cryptographic power-on known-answer self-tests
    family: Random Number Generation
    type: detective
    owner: security-engineering
    description: |
      Before entropy is gathered, the kernel runs known-answer tests for every primitive
      used to generate or protect keys (SHA-256 crate + SHA2-instruction path, HMAC-SHA-256
      both paths, AES-256-GCM, ChaCha20-Poly1305, Ed25519, X25519, the DRBG ChaCha20 block).
      A failure is sticky, refuses long-term keys and halts HIPAA boots.
    frameworks:
      soc2: [CC7.1]
      iso_27001: [A.8.24]
      iec_81001_5_1: ["5.4.5"]
      fda_premarket: ["VI.E"]
    implementation: |
      `src/kernel/crypto_kat.rs` (vectors: FIPS 180-2, RFC 4231, GCM TC14, RFC 8439,
      RFC 8032, RFC 7748, RFC 7539); invoked by `rng::run_post()` from `src/main.rs`
      and by the `rng selftest` console command.
    test_procedure: |
      1. cargo test --test kernel_unit_tests --target aarch64-apple-darwin crypto_kat_tests
         (includes broken-hook negative tests).
      2. make test-rng asserts `crypto-post: pass (9/9)`.
      3. Board: boot log shows `crypto-post: pass (9/9)`.
    evidence_artifact:
      - "src/kernel/crypto_kat.rs"
      - "tests/kernel_unit_tests.rs crypto_kat_tests"
    frequency: continuous
    automation_status: automated
    customer_inheritable: true
    current_state:
      status: partial
      notes: "Code-complete and QEMU-verified (make test-rng); Orange Pi 5B boot evidence pending (gap review 2026-09-29 security-crypto-trust-v05)."
      references: ["src/kernel/crypto_kat.rs", "docs/superpowers/plans/2026-09-29-gap-entropy.md"]
    remediation:
      sub_project: SP-2
      target_quarter: 2026-Q4
      effort_pd: 2
  ```

- [ ] **Step 5: Rewrite the prose docs.**
  - **THREAT_MODEL.md:47** becomes: `- Hardware entropy (RK3588 TRNG_NS or ARM FEAT_RNG) is functional. If the SP 800-90B monitor (RNG-002) trips, the crypto POST (RNG-003) fails, or no hardware source is present, the device refuses long-term key generation and HIPAA images halt at boot; session material continues from the already-seeded DRBG. (Board evidence status: see UCF RNG-001.)`
  - **CRYPTO_MODULE_STATEMENT.md §2.1 row 8:**
    - Algorithm cell: `RNG: ChaCha20 DRBG seeded from RK3588 TRNG_NS / ARM FEAT_RNG`.
    - Implementation cell: `src/kernel/rng/ (drbg.rs, health.rs, policy.rs, jitter.rs) + src/drivers/trng_rk3588.rs`.
    - Rationale cell: `SHA-256 reseed extractor, fast key erasure; SP 800-90B RCT/APT on every hardware byte; long-term keys fail closed (RNG-001/002/003).`
  - **CRYPTO_MODULE_STATEMENT.md line 165:** `generated from crate::kernel::rng::getrandom (ChaCha20 DRBG seeded from hardware entropy; see §2.1 row 8)`.
  - **CRYPTO_MODULE_STATEMENT.md §10:**
    - The first two KAT rows get the status `On-device POST (src/kernel/crypto_kat.rs) + upstream suites.`
    - The RNG-health row gets `Implemented, fail-closed for long-term keys (RNG-002).`
    - The POST row gets `Implemented for the non-FIPS RustCrypto backend (RNG-003); FIPS-provider POST remains §3.2 item 5.`
  - **READINESS_ASSESSMENT.md:82** gets the sentence `Superseded 2026-09-29 by the spec-conformant monitor (RNG-002 notes).` **Line 271**'s "Current" column becomes `SP 800-90B RCT/APT (spec-conformant), fail-closed key policy, RK3588 TRNG`.
  - **risks.yaml R-009:**
    - `current_controls` becomes `["RK3588 TRNG_NS", "ARM FEAT_RNG", "SP 800-90B health tests", "crypto POST"]`.
    - `controls_planned` becomes `[RNG-001, RNG-002, RNG-003]`.
    - `notes` becomes `"ENT plan code-complete; residual re-scored after the 5B board batch."`
  - **SOUP_ANNOTATIONS.yaml `getrandom.anomalies`** becomes `"custom backend registered (src/main.rs __getrandom_custom) and fail-closed via rng::try_getrandom since 2026-09-29"`.

- [ ] **Step 6: Regenerate and check.**
  ```bash
  python3 tools/compliance/ucf_export.py --emit
  python3 tools/compliance/ucf_export.py --check
  python3 tools/compliance/generate_soup.py
  ```
  Expected: `--check` exits 0. For unrelated SOUP drift, follow the Task 1 Step 9 rule.

- [ ] **Step 7: Commit.**
  ```bash
  git add docs/compliance/ COMPLIANCE_*_CONTROLS.md
  git commit -m "docs(compliance): describe hardware-entropy design, add RNG-003 crypto POST control

  Statuses stay partial until the Orange Pi 5B board batch archives evidence.
  Gap review 2026-09-29 security-crypto-trust-05/06/v05.

  Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
  ```

---

## Board verification batch

Everything below needs one Orange Pi 5B session, planned as one or two **kernel-only** flashes. Nothing else in this plan waits on the board except the final status flip.

**Image recipe (flash 1, observation build).** Flash the chain already on the card:
```bash
NEXUSAI_ENTROPY_GATE=warn make flash-orangepi-5b-llm-kernel-smp   # BL31/SMP card
# or, for the single-core skeleton card:
NEXUSAI_ENTROPY_GATE=warn make flash-orangepi-5b-llm-kernel
```
The `warn` gate is used so that a TRNG failure still boots, and the same flash can serve other workstreams' checks. The boot log shows `gate=warn`, and `security` reports `hipaa=no` only if entropy failed. Open the UART at 1 500 000 baud with picocom logging to `.state/evidence/rng/5b-session.log`, as in the owner's usual serial setup.

| # | Console action | Expected output | Failure means |
|---|---|---|---|
| B1 | Watch the boot log. | The `nexusai: build <hash>` line matches the worktree HEAD. Then `crypto-post: pass (9/9)`, then `rng: probing rk3588 trng @0xfe378000`, then `rng: source=rk3588-trng health=ok post=pass jitter=<ok\|fail> gate=warn pre-init-draws=0 reseeds=1 hw-reseeds=0 health-samples=64 trng=0x46bc`. | • The log stops right after the probing line: a bus hang, i.e. the NS TRNG clock is gated or firewalled. Reflash with `NEXUSAI_RK3588_TRNG=off NEXUSAI_ENTROPY_GATE=warn` to recover the board, and record it.<br>• `probe failed: bad-version 0x…`: wrong base/IP or the clock is off.<br>• `seed-timeout`: reset held or TRNG still seeding. Linux polls 10 ms; ours ≥ 20 ms.<br>• `crypto-post: FAIL <id>`: a real mis-build on silicon, e.g. `sha256-accel`. |
| B2 | `rng status` | The same line as B1. | — |
| B3 | `rng selftest` | `rng selftest: pass kat=9/9 hw=rk3588-trng health=ok` | `FAIL rng: hardware entropy read failed`: ready-timeout at runtime. |
| B4 | `rng raw 1048576` (about 15 s of output) | The last line is `rng raw: done bytes=1048576 source=rk3588-trng`. | A `FAIL` partway through: a stuck block or a health trip. Keep the log. |
| B5 | `rng status` | Still `health=ok`, with `health-samples` ≥ 1048640. | `health=TRIPPED`: the TRNG output is not full entropy at H=8. This goes to Open decision 4. |
| B6 | `security` | No `SEC reason=rng:` line. | Entropy or POST state is wrong. |
| B7 | `sshd status` | `listening port=22`. The host key was generated through the gated getrandom-crate hook. | Host key refused: check `rng status`. |
| B8 | On the host: `python3 tools/rng_capture.py .state/evidence/rng/5b-session.log --out .state/evidence/rng/5b-trng-1MiB.bin --json docs/compliance/evidence/rng/2026-10-5b-trng.json` | Exit 0, `"complete": true`, `mcv_min_entropy_bits_per_byte` ≥ 7.0, `chi_square_255df` roughly in 200-320. | MCV < 7.0 means the H=8 claim is unjustified. See Open decision 4. |
| B9 | Record the boot-time delta. Compare the timestamps of `rk3588 cru peripheral clocks enabled` and the `rng:` line. | Under 100 ms (KATs plus about 4M jitter touches). | More than 500 ms: reduce `JITTER_TOUCHES_PER_SAMPLE`. |

**Flash 2 (production-default gate).** Only after B1-B8 pass, run `make flash-orangepi-5b-llm-kernel-smp` (or the non-SMP variant) without any env knob. Expected: identical boot with `gate=halt`, the board reaches `NexusAI OS: uart cli ready`, and `rng status` shows `pre-init-draws=0`.

**Optional negative check (same session, only if board time allows):** `NEXUSAI_RK3588_TRNG=off make flash-orangepi-5b-llm-kernel-smp`. Expected: `rng: source=jitter-only` (or `none`) followed by `nexusai: FATAL — HIPAA mode requires a healthy hardware entropy source … halting`. Reflash flash 2 afterwards. QEMU `make test-rng` already proves this path, so skip it when time is short.

**After the batch passes (commit in the worktree):**
1. Add `docs/compliance/evidence/rng/2026-10-5b-trng.json`, plus a trimmed boot/`rng status`/`rng selftest` excerpt as `docs/compliance/evidence/rng/2026-10-5b-boot.log` without the 1 MiB of hex.
2. In `UCF_CONTROLS.yaml`, set RNG-001, RNG-002 and RNG-003 `current_state.status: implemented`. Append to each note `Board evidence: docs/compliance/evidence/rng/2026-10-5b-*.` and add that path to `references`.
3. Run `python3 tools/compliance/ucf_export.py --emit && python3 tools/compliance/ucf_export.py --check`.
4. Commit with `docs(compliance): record Orange Pi 5B entropy evidence and mark RNG-001..003 implemented`, including the Co-Authored-By trailer.
5. Change every "board-verify" marker in `src/drivers/trng_rk3588.rs` to `board-verified 2026-10-xx (Orange Pi 5B, trng=0x46bc)`.

## Handoffs and out of scope

- **KEYS:** Every new long-term key (a TLS server identity if it is ever generated on-device, and SSH host-key persistence) must use `rng::try_getrandom` / `require_healthy` (C-ENTROPY). Keys loaded from `SSH_HOST_KEY` / `TLS_CERT_PEM` need no RNG. `sunset`'s `SignKey::generate` is already gated through `__getrandom_custom`.
- **ROT:** `src/kernel/key_hierarchy.rs:67` still draws the *ephemeral* root key with `getrandom`. HIPAA images never reach that branch, because the provisioned-seed gate halts first. The per-SoC root-key work should switch it to `try_getrandom` and decide the refusal semantics.
- **FAULT:** The entropy gate halts with `wfe`, like the seed gate. When FAULT arms the RK3588 watchdog in `kmain`, it must either arm it *after* the entropy gate or treat both HIPAA gates as deliberate halts. Otherwise the device boot-loops on a missing TRNG. The entropy gate does not use `safe_reset`.
- **CI:**
  - Run `make test-rng` in the Linux QEMU job.
  - The QEMU default is now `-cpu max`. Jobs that pin `-cpu cortex-a72` for a HIPAA kernel will halt by design.
  - Mount checks now include the real `rng/health.rs`, `drbg.rs`, `policy.rs`, `jitter.rs`, `crypto_kat.rs` and `trng_rk3588.rs`.
  - `release.yml` (with **SUPPLY**) must fail the build when `NEXUSAI_ENTROPY_GATE` or `NEXUSAI_RK3588_TRNG` is set for a release image.
- **TRUTH:**
  - The review's completeness critic (line 230) also flags `README.md`'s DIT claim. FEAT_DIT is absent on A76/A55, so `cpufeatures::enable_dit()`, which `getrandom` calls, is a no-op on the board. Correct the README sentence.
  - Add an entropy line to `docs/PRODUCTION_READINESS.md`.
  - `ucf_export.py --check` should flag `status: implemented` with no evidence path, which is the C-UCFCHECK extension.
- **EFS2:** Task 10 touches `fs.rs:193-205` (`init_encryption`). The EFS2 per-write-IV/AEAD rework must keep the `try_getrandom` call for any per-boot or per-volume key it introduces.
- **NETSTK:** Any future Wi-Fi supplicant randomness must use `try_getrandom`, as Task 11 does. This covers GTK rekey nonces and SAE commit scalars.
- **CONSOLE:** `rng raw` and `rng selftest` are Advisory tier. Once console authentication lands, decide whether `rng raw` should require an operator role; it outputs fresh entropy, never key material.
- **COMPLY:** R-009 must be re-scored after the board batch. The SOUP register must record that `getrandom` has a registered custom backend.
- **Out of scope, deferred:**
  - A full NIST SP 800-90B `ea_non_iid` assessment (the tool is external; B8 produces its input).
  - PMCCNTR-based jitter (it has HVF trap risk).
  - A virtio-rng driver (unnecessary once QEMU uses `-cpu max`).
  - FIPS-provider POST (CRYPTO_MODULE_STATEMENT §3.2 item 5).
  - Gating session material (TLS ephemerals, ISNs, DNS ids) on health. This is deliberate, per SP 800-90A.

## Open decisions for the owner

1. **HIPAA entropy gate: halt or degrade?** *Recommendation: halt.* It mirrors the provisioned-seed gate, and a device that cannot generate keys safely cannot serve PHI. The alternative is to boot without TLS/SSH key generation. That leaves a half-working clinical device whose failure is less visible.
2. **Keep the `NEXUSAI_ENTROPY_GATE=warn` build knob?** *Recommendation: keep it for bring-up only.* The kernel reports `hipaa=no` when the knob is in effect. CI/SUPPLY must reject release builds that set it. Without the knob, one failed TRNG probe costs a whole board session.
3. **Default QEMU CPU → `-cpu max`?** *Recommendation: yes.* It is the only zero-driver way for QEMU HIPAA kernels to have hardware-class entropy, and `make run-llm` already relies on it. The cost is that default runs stop exercising the no-DotProd/no-FEAT_RNG fallbacks. `make test-rng` keeps one cortex-a72 boot, and CI can add a cortex-a72 matrix leg.
4. **Min-entropy claim for the RK3588 TRNG (H = 8 per byte, full entropy).** Today this rests on Linux's `quality = 999` ("as determined by actual testing"), not on an SP 800-90B assessment. *Recommendation:* keep H=8 only if B8's MCV estimate is ≥ 7.0 and an offline `ea_non_iid` run on the 1 MiB capture agrees. Otherwise recalibrate `health.rs` (new table row) and gather more TRNG bytes per reseed before marking RNG-001 implemented.
5. **HVF builds auto-`warn`.** *Recommendation: yes.* Apple hosts do not advertise FEAT_RNG to the kernel, HVF images are dev-only, and `security` reports `hipaa=no` for them.

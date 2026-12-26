# nxmdm 2: profile, results and restart

**Goal:** a device applies a version 2 profile with its own signing key, reports
what became of every command, and restarts by itself only when clearly idle.

**Spec:** `docs/superpowers/specs/2026-12-25-nxmdm-2-design.md`, sections 4 to 6
(step 2 of 12). Delivery stays by SSH. `lock` stays an unknown line until step 3.

**Architecture:** `crates/nxmdm` holds every format and decision (no I/O, no
clock). `mdm_svc.rs` reads files and device facts, `cli.rs` runs commands.

## Global constraints

- `crates/nxmdm`: `no_std` + `alloc`, no dependencies, `#![forbid(unsafe_code)]`.
- A command's `started` state is on disk before the command runs.
- Whatever about "clearly idle" cannot be read counts as in use.
- No text may say that the idle rule proves no patient depends on the device.
- Agent origin: `mdm status` only.

## Review focus

1. Power cut between "started" saved and the command: `unknown`, never repeated;
   a restart found started at boot is `done` (task 1).
2. Clock not set after a restart: nothing starts, and nothing is called expired
   (task 1).
3. A key pressed in the 10-second notice (task 3).
4. State file of version 1 on disk: `seq` and last command id kept (task 1).
5. A profile signed with the general config key: refused (task 2).

## Tasks

- [x] **1. Crate.** `profile.rs` (`parse`, `Refusal` MD01 to MD13), `time.rs`,
  `state.rs` (`State::parse`, `serialize`, `apply`, `after_boot`, `expire`,
  `next`, `mark`), `idle.rs` (`InUse`, `clearly_idle`), `report.rs`. Shared
  fixtures `tests/fixtures/mdm/` moved to version 2, read by the crate and by
  `tools/nxmdm.py`. Fuzz target `mdm_profile` (profile and state).
  Check: `cargo test -p nxmdm --target host-tuple`, `pytest test_nxmdm.py`.
- [x] **2. Key.** `KeyRole::ManagementVerify` (tag 11) with a current and a next
  key pair; `NEXUSAI_MGMT_{VERIFY,NEXT}_PUBKEY` and their `_MLDSA65_..._PATH`;
  `signed_conf` tries the pairs, never a mix of two; `sign_config.py` role.
  Check: host test in `tests/real_modules.rs`.
- [x] **3. Device.** `mdm_svc.rs` and `cli.rs` on the crate, idle facts,
  `mdm reboot`, cancel by key, results. Check: `make test-mdm`.
- [x] **4. Documents.** `docs/development/mdm.md`, AGENTS.md, UCF, HANDBOOK if it
  names version 1. Then one review of the whole step.

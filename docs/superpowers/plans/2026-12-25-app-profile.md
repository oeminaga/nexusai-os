# App profile: plan

Spec: `docs/superpowers/specs/2026-12-25-app-profile-design.md`. One focused test per
task, the full suites and one review at the end. Python apps only; Wasm later.

1. **Format.** Pure leaf `src/kernel/app_profile.rs`, host mirror `tools/app_profile.py`,
   shared cases `tests/fixtures/app_profile/`. `app_code.rs` and `tools/py_app.py` list
   `app.profile` in the signed text when it exists, never as importable code.
2. **Image.** `build.rs` embeds `app.profile` and refuses a bad one. `vendor.yaml`:
   the profile is checked and copied, new key `startup_keep`. `make flash VENDOR_APPS=
   STARTUP_APP= STARTUP_KEEP=`.
3. **Restart.** `startup_conf::Restart`; hospital or Admin `keep` first, then the
   profile. The launch refuses code other than the management profile names.
4. **State and hang.** Pure leaf `app_state_policy.rs`, glue `app_state.rs`, native
   `_app`, module `app.py`; `StopReason::Hang` in `svc_policy.rs`.
5. **Storage.** `/etc/agentic/appstate/` closed to everybody but the kernel; Admin
   verb `app state allow|deny|clear <app> --by`, bound to the code digest.
6. **Screensaver, guide, handbook, UCF, `make test-app-profile`** (QEMU, two boots).

Decisions taken while planning:

- `app.restore()` returns an object with `.state` and the time, not the bare state, so
  that nobody can use the values without having the time in hand.
- A crash or a hang counts towards "three quick ends", a close by a person does not.
- Changed code starts with no saved state: its form may have changed.
- Disk writes at most every 5 s; the newest state is always in memory.
- `on-hang` counts only for the run the device itself started (`startup`).

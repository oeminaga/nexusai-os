# Copilot Instructions for NexusAI OS

## Project Shape
- This repository is a Rust `no_std`/`no_main` operating-system kernel for AArch64 targets, with QEMU `virt` as the primary development baseline.
- Core code lives under `src/kernel`, architecture support under `src/arch`, hardware drivers under `src/drivers`, host-side helpers under `tools` and `scripts`, and host-native regression tests under `tests`.
- The default Cargo target is `aarch64-unknown-none` via `.cargo/config.toml`; host tests must override the target explicitly.

## Build And Test
- Bare-metal no-default check: `cargo check --target aarch64-unknown-none --no-default-features`
- Host unit tests: `cargo test --test kernel_unit_tests --target host-tuple` (any host)
- Host unit tests in CI/Linux: `cargo test --test kernel_unit_tests --target x86_64-unknown-linux-gnu`
- QEMU smoke paths are exposed through the `Makefile`; prefer existing `make test-*` targets over ad hoc QEMU commands.

## Code Guidelines
- Keep kernel changes narrowly scoped and preserve `no_std` compatibility unless code is explicitly host-only.
- Do not let references to `static mut` kernel tables escape after releasing their lock; prefer scoped closure APIs or owned snapshots.
- Treat raw pointers, MMIO, trap frames, and process address-space transitions as safety-sensitive. Add or preserve concise `Safety:` comments around unsafe blocks.
- Avoid large formatting-only churn. This tree has historical formatting drift, so combine formatter cleanup with functional work only when the scope is intentionally broad.

## Apps, Workflows And Drivers
- To create, change or deploy an app (`examples/nxtools/`, `examples/nxapps/`), read and follow `.agents/skills/nexusai-app/SKILL.md`.
- To create, build or deploy a loadable driver (`examples/nxdrivers/`), read and follow `.agents/skills/nexusai-driver/SKILL.md`.
- For models: `.agents/skills/nexusai-models/SKILL.md` (load, switch, stage), `.agents/skills/nexusai-model-dev/SKILL.md` (convert, quantize, train), `.agents/skills/nexusai-ai/SKILL.md` (AI functions in apps).
- For apps with patient data: `.agents/skills/nexusai-medical/SKILL.md`. For startup apps, `app.profile`, vendor images and management profiles: `.agents/skills/nexusai-fleet/SKILL.md`.
- Other guided tasks: `.agents/skills/nexusai-workflow/SKILL.md` (workflows, packages), `.agents/skills/nexusai-rattle/SKILL.md` (Rattle apps), `.agents/skills/nexusai-os-dev/SKILL.md` (kernel).

## Review Notes
- `docs/CODE_REVIEW_REPORT.md` is a historical deep review. Verify each finding against current code before acting because several high-priority items have already been fixed.
- Current CI Clippy with `-D warnings` still reports repository-wide pre-existing lints; do not assume a new patch introduced all Clippy failures without checking the touched paths.

# Contributing to NexusAI OS

NexusAI OS is stewarded by **AI VOBIS LLC** and **Okyaz Eminaga** and licensed `GPL-2.0-only`.
Contributions from the medical-device and edge/embedded-AI communities are
welcome. Read `AGENTS.md` for the full engineering conventions; this page is
the short version. The project is **pre-production** — please do not describe
it as production-ready, certified or clinically validated in code, docs or issues.

## Quick start

```bash
make build        # kernel ELF for aarch64-unknown-none
make run-8s       # bounded 8-second QEMU boot
cargo test --locked --target host-tuple --tests   # host unit tests
```

Toolchain is pinned by `rust-toolchain.toml`. QEMU (`qemu-system-aarch64`) must be on PATH.

## Before you open a pull request

Run what CI runs: `cargo fmt --check`, the clippy command in `AGENTS.md`,
`cargo deny check`, the host tests, and the QEMU scenario(s) relevant to your
change (`make test-cli`, `make test-qemu-ci`, …). Add tests for new pure logic
in `tests/kernel_unit_tests.rs` or `tests/real_modules.rs` — never a replica.

## Sign your commits (DCO)

Every commit needs a `Signed-off-by:` line certifying the
[Developer Certificate of Origin](https://developercertificate.org/):

```bash
git commit -s -m "fix(net): ..."
```

Your contribution is licensed under `GPL-2.0-only`.

## Feature requests and pull requests

- **Small fixes, docs, tests:** open a pull request directly.
- **New features or anything that touches security, crypto, the medical
  listeners, or the agent control plane:** first open a *Feature request* issue
  or a Discussions "Ideas" thread so a maintainer can agree on scope. Pull
  requests for unagreed large features may be closed.
- Say whether your change was verified **on a board** or only **under QEMU**.
- Keep pull requests focused; one concern per PR.

## Submit an image

You can publish a customized NexusAI OS image on the Images page. See
[images/README.md](images/README.md): add a manifest in a pull request, with your
source and build recipe.

## Conventions that matter

- `no_std` kernel: `core`/`alloc` only. Feature-gate platform code.
- Comments explain *why* (hardware, compliance, incident), in the existing dense style.
- New files carry `// SPDX-License-Identifier: GPL-2.0-only`.
- Never commit secrets, keys or PHI. Prompts, tools and skills are data under `.agents/nexusai/`, not Rust literals.
- Security-relevant config cites its control (see `docs/compliance/UCF.md`).
- Do not hand-edit `COMPLIANCE_*_CONTROLS.md` (generated).

## Reporting bugs, hardware results, vulnerabilities

Use the issue templates (bug, hardware bring-up report, feature request).
**Security problems go to a private advisory** — see `SECURITY.md`; never a public issue.

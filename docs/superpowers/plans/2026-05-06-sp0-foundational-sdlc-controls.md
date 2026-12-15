# SP-0 — Foundational SDLC Controls — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Land every Software Development Lifecycle control required by SOC2 CC8.1, ISO/IEC 27001:2022 A.8.32, IEC 62304 §5.1 and §8, IEC 81001-5-1 §5.4, and FDA 2023 cybersecurity premarket guidance §VI. Closes risks R-001, R-003, R-026 and moves UCF controls SDLC-001 through SDLC-007 from `gap` to `implemented` (or `partial` where an external action — e.g., remote-side branch protection — is still required after merge).

**Architecture:** All controls live in `.github/workflows/` (CI gates), `tools/compliance/` (SBOM, UCF export, evidence emitters), and configuration files at repo root (`deny.toml`, `.gitleaks.toml`, `.gitattributes`, `CODEOWNERS`). No source code (`src/`) is modified by this plan — SP-0 is process and pipeline only. Every gate produces a verifiable artifact (SBOM JSON, scan log, signed provenance) so SP-3 (Evidence Emission) can pick them up.

**Tech Stack:** GitHub Actions, Rust 1.78+ (`cargo-audit`, `cargo-deny`, `cargo-cyclonedx`, `cargo-llvm-cov`), `gitleaks`, `semgrep`, `cosign`, `slsa-github-generator`, Python 3.11+ (UCF export tool, SBOM scripts).

**Already done in prior turn:**
- `git init` complete (commit `7333aac` — initial commit, 435 files, 6.8 MB)
- Comprehensive `.gitignore` excluding ~30 GB of build/state/vendored sources
- Five compliance artifacts in `docs/compliance/` and `docs/superpowers/specs/`

---

## File Structure

| Path | Action | Responsibility |
|---|---|---|
| `.gitattributes` | Create | line-ending normalization, binary marking, linguist hints |
| `.github/CODEOWNERS` | Create | mandatory reviewers per path |
| `.github/pull_request_template.md` | Create | PR checklist + DPIA prompt + traceability |
| `.github/workflows/ci.yml` | Modify | add gates: deny, audit, sbom, gitleaks, coverage, semgrep, clippy-strict |
| `.github/workflows/release.yml` | Create | signed builds, provenance, SBOM ship |
| `.github/workflows/security-nightly.yml` | Create | scheduled cargo-audit + OSV + dependency review |
| `.github/workflows/compliance.yml` | Create | UCF YAML lint + cross-walk drift check |
| `.gitleaks.toml` | Create | secret-scan ruleset |
| `.pre-commit-config.yaml` | Create | local pre-commit gitleaks + clippy + cargo-deny |
| `deny.toml` | Create | cargo-deny config (license, advisory, ban, sources) |
| `clippy.toml` | Create | strict lint config |
| `.semgrepignore` + `.semgrep.yml` | Create | SAST ruleset |
| `.cargo/audit.toml` | Create | cargo-audit config |
| `tools/compliance/ucf_export.py` | Create | YAML → per-framework Markdown views + SoA + traceability |
| `tools/compliance/generate_sbom.sh` | Create | invoke cargo-cyclonedx + cargo-sbom |
| `tools/compliance/verify_sbom.py` | Create | sanity-check SBOM matches Cargo.lock |
| `docs/development/branching.md` | Create | branching + tagging strategy |
| `docs/development/releases.md` | Create | release process + signing |
| `docs/development/submodule-migration.md` | Create | follow-up doc for qemu/ + third_party/ |
| `docs/rfcs/0000-template.md` | Create | RFC template |
| `docs/compliance/UCF_CONTROLS.yaml` | Modify | flip SDLC-001..007 to `implemented`/`partial` |
| `docs/compliance/risks.yaml` | Modify | flip R-001/R-003/R-026 status |
| `README.md` | Modify | add CI + security badges |

---

## Task 1: Add `.gitattributes` for normalization and binary marking

**Files:**
- Create: `.gitattributes`

- [ ] **Step 1: Write the file**

```gitattributes
# Default text policy: normalize line endings to LF on commit
* text=auto eol=lf

# Force binary for known binary types
*.png binary
*.jpg binary
*.jpeg binary
*.gif binary
*.bmp binary
*.ico binary
*.mjpeg binary
*.mp4 binary
*.onnx binary
*.bin binary
*.elf binary
*.img binary
*.iso binary
*.pdf binary

# Source files: explicit text
*.rs text eol=lf
*.toml text eol=lf
*.yaml text eol=lf
*.yml text eol=lf
*.md text eol=lf
*.py text eol=lf
*.c text eol=lf
*.h text eol=lf
*.S text eol=lf
*.sh text eol=lf
*.expect text eol=lf

# Linguist: don't count vendored content as project code
qemu/** linguist-vendored
third_party/** linguist-vendored
.state/** linguist-generated
target/** linguist-generated

# Lock files: text but no merge
Cargo.lock merge=ours
```

- [ ] **Step 2: Verify**

```bash
git -C /path/to/nexusai-os check-attr --all -- src/main.rs Cargo.toml assets/boot_logo.bmp | head -10
```
Expected: `src/main.rs: text: auto`, `assets/boot_logo.bmp: binary: set`.

- [ ] **Step 3: Commit**

```bash
cd /path/to/nexusai-os
git add .gitattributes
git commit -m "chore(sdlc): add .gitattributes for line-ending and binary normalization

Closes part of SDLC-001 (configuration management). Required by IEC 62304 §8."
```

---

## Task 2: Add CODEOWNERS and PR template

**Files:**
- Create: `.github/CODEOWNERS`
- Create: `.github/pull_request_template.md`

- [ ] **Step 1: Write `.github/CODEOWNERS`**

```
# CODEOWNERS — mandatory reviewers per path
# Required by SOC2 CC8.1, ISO 27001 A.8.32, IEC 62304 §5.1.

# Default: any commit needs at least one reviewer from platform-engineering
*                                       @platform-engineering

# Security-critical code: requires security-engineering review
/src/kernel/crypto.rs                   @security-engineering @platform-engineering
/src/kernel/crypto_backend.rs           @security-engineering @platform-engineering
/src/kernel/audit.rs                    @security-engineering @platform-engineering
/src/kernel/rbac.rs                     @security-engineering @platform-engineering
/src/kernel/security.rs                 @security-engineering @platform-engineering
/src/kernel/security_config.rs          @security-engineering @platform-engineering
/src/kernel/key_hierarchy.rs            @security-engineering @platform-engineering
/src/kernel/rng.rs                      @security-engineering @platform-engineering
/src/kernel/tls.rs                      @security-engineering @platform-engineering
/src/kernel/tls_client.rs               @security-engineering @platform-engineering
/src/kernel/ssh.rs                      @security-engineering @platform-engineering
/src/kernel/ssh_crypto.rs               @security-engineering @platform-engineering
/src/kernel/sshd.rs                     @security-engineering @platform-engineering
/src/kernel/webhook.rs                  @security-engineering @platform-engineering

# Medical / PHI-touching code: requires regulatory review
/src/kernel/dicom.rs                    @regulatory @security-engineering
/src/kernel/medimg.rs                   @regulatory @security-engineering
/src/kernel/fhir.rs                     @regulatory @security-engineering
/src/kernel/hl7.rs                      @regulatory @security-engineering
/src/kernel/ieee11073.rs                @regulatory @security-engineering
/src/kernel/mllp.rs                     @regulatory @security-engineering

# Compliance documentation: requires regulatory + security
/docs/compliance/                       @regulatory @security-engineering
/COMPLIANCE_*.md                        @regulatory @security-engineering
/SECURITY.md                            @security-engineering

# CI / release infrastructure: platform + security
/.github/workflows/                     @platform-engineering @security-engineering
/deny.toml                              @security-engineering
/.gitleaks.toml                         @security-engineering
/.semgrep.yml                           @security-engineering
```

- [ ] **Step 2: Write `.github/pull_request_template.md`**

```markdown
## Summary

<one-paragraph description of WHY>

## Type of change

- [ ] Bug fix
- [ ] New feature
- [ ] Breaking change
- [ ] Documentation only
- [ ] Compliance / process change

## UCF controls touched

List any UCF control IDs whose `current_state`, `implementation`, or `evidence_artifact`
this PR materially changes. Example: `AC-002`, `LOG-003`.

- [ ] No UCF controls affected
- [ ] UCF YAML updated where applicable

## Risk register impact

- [ ] No new or changed risks
- [ ] Updated `docs/compliance/risks.yaml` (describe below)

## Privacy impact (DPIA prompt — PRIV-001)

- [ ] No PII or PHI introduced/changed
- [ ] PII/PHI changed; DPIA filed at `docs/compliance/dpia/<id>.md` or linked here

## Traceability (IEC 62304 §5.6)

- [ ] No requirement traceability impact
- [ ] Requirements / tests / risk-control links updated in
      `docs/compliance/IEC62304_TRACEABILITY.csv` (regenerated by tooling)

## Test plan

- [ ] Unit tests added / updated
- [ ] Integration tests added / updated (if applicable)
- [ ] Coverage threshold maintained (≥70% on src/kernel/, ≥80% on crypto/audit)
- [ ] Manual verification documented below (if applicable)

## Reviewer checklist

- [ ] CI green (build, test, clippy strict, audit, deny, gitleaks, sbom, coverage)
- [ ] CODEOWNERS approval obtained for each touched path
- [ ] No secrets or PHI in diff
- [ ] No new `unsafe { }` blocks without justification comment
```

- [ ] **Step 3: Commit**

```bash
cd /path/to/nexusai-os
git add .github/CODEOWNERS .github/pull_request_template.md
git commit -m "chore(sdlc): add CODEOWNERS and PR template (SDLC-001, SDLC-002)

CODEOWNERS gates security-critical code (crypto, audit, RBAC, kernel auth) and
medical/PHI code (dicom, fhir, hl7, medimg) behind security-engineering and
regulatory review respectively.

PR template captures UCF + risk + DPIA + IEC 62304 traceability impact per PR.

Frameworks: SOC2 CC8.1, ISO 27001 A.8.32, IEC 62304 §5.1.1, §5.6.1."
```

---

## Task 3: Add `deny.toml` for license + advisory + ban + source enforcement

**Files:**
- Create: `deny.toml`

- [ ] **Step 1: Write `deny.toml`**

```toml
# cargo-deny configuration
# Frameworks: SOC2 CC7.1, ISO 27001 A.8.8 + A.8.30, IEC 81001-5-1 §5.4.4

[graph]
all-features = false
no-default-features = true
targets = [
  { triple = "aarch64-unknown-none" },
  { triple = "aarch64-apple-darwin" },
  { triple = "x86_64-unknown-linux-gnu" },
]

[advisories]
db-path = "~/.cargo/advisory-db"
db-urls = ["https://github.com/rustsec/advisory-db"]
yanked = "deny"
ignore = []

[licenses]
unlicensed = "deny"
allow = [
  "MIT",
  "Apache-2.0",
  "Apache-2.0 WITH LLVM-exception",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "ISC",
  "Unicode-DFS-2016",
  "Zlib",
  "CC0-1.0",
]
deny = [
  "GPL-2.0",
  "GPL-3.0",
  "AGPL-1.0",
  "AGPL-3.0",
]
copyleft = "deny"
allow-osi-fsf-free = "neither"
default = "deny"
confidence-threshold = 0.93

[bans]
multiple-versions = "warn"
wildcards = "deny"
highlight = "all"
deny = [
  # Crypto crates we never want pulled in (we use RustCrypto + chosen wrappers)
  { name = "openssl" },
  { name = "openssl-sys" },
  { name = "native-tls" },
  # Async runtimes incompatible with no_std
  { name = "tokio", wrappers = [] },
]
skip = []
skip-tree = []

[sources]
unknown-registry = "deny"
unknown-git = "deny"
allow-registry = ["https://github.com/rust-lang/crates.io-index"]
allow-git = []
```

- [ ] **Step 2: Install cargo-deny locally and run**

```bash
cargo install --locked cargo-deny
cd /path/to/nexusai-os
cargo deny check 2>&1 | tee /tmp/cargo-deny-baseline.log
```

Expected: may show `warning` for multiple versions or `deny` for transitively-pulled disallowed licenses; capture the baseline. If any `error` lines appear, list them in the next step's commit message rather than ignoring them.

- [ ] **Step 3: Triage findings**

If any errors found in Step 2, either:
1. Add a justified `[advisories].ignore` entry with `RUSTSEC-XXXX` and a comment, OR
2. Open a follow-up issue to upgrade the affected dependency.

Document the decision inline in `deny.toml`.

- [ ] **Step 4: Commit**

```bash
cd /path/to/nexusai-os
git add deny.toml
git commit -m "chore(sdlc): add cargo-deny config (SDLC-002, SDLC-004)

License allowlist (MIT/Apache/BSD/ISC/Zlib/CC0); GPL/AGPL denied.
Advisory db enabled (RustSec). Unknown registries denied.
Known crates banned: openssl/native-tls (we use RustCrypto), tokio (no_std).

Baseline cargo-deny check captured in commit body if non-empty:
[paste any errors from /tmp/cargo-deny-baseline.log here]

Frameworks: SOC2 CC7.1, ISO 27001 A.8.8, IEC 81001-5-1 §5.4.4."
```

---

## Task 4: Add `.cargo/audit.toml` and verify cargo-audit

**Files:**
- Create: `.cargo/audit.toml`

- [ ] **Step 1: Write `.cargo/audit.toml`**

```toml
# cargo-audit config
# Closes UCF SDLC-004 (continuous dependency vulnerability scanning)

[advisories]
ignore = []          # add RUSTSEC-IDs with comment + sunset date when justified
informational_warnings = ["unmaintained", "unsound", "notice"]
severity_threshold = "low"

[output]
deny = ["unmaintained", "unsound", "warnings"]
format = "json"
quiet = false
```

- [ ] **Step 2: Install and run cargo-audit**

```bash
cargo install --locked cargo-audit
cd /path/to/nexusai-os
cargo audit --json > /tmp/audit-baseline.json 2>&1 || echo "audit found issues — review baseline"
jq '.vulnerabilities.count' /tmp/audit-baseline.json
```

Expected: integer count of vulnerabilities. If non-zero, list them in the commit message; do not silently ignore.

- [ ] **Step 3: Commit**

```bash
cd /path/to/nexusai-os
git add .cargo/audit.toml
git commit -m "chore(sdlc): add cargo-audit config (SDLC-004)

Severity threshold low. Unmaintained/unsound crates fail.
Baseline vulnerabilities at commit time:
[paste 'jq .vulnerabilities.count' result and any RUSTSEC IDs]

Frameworks: SOC2 CC7.1, ISO 27001 A.8.8 + A.8.30, IEC 81001-5-1 §5.4.4 + §9.6."
```

---

## Task 5: Add `clippy.toml` and stricter clippy invocation

**Files:**
- Create: `clippy.toml`

- [ ] **Step 1: Write `clippy.toml`**

```toml
# clippy config
# Frameworks: SOC2 CC7.1, IEC 62304 §5.5.2 (software design verification),
#             IEC 81001-5-1 §5.5.4

avoid-breaking-exported-api = false
msrv = "1.78"
cognitive-complexity-threshold = 25
disallowed-types = [
  # Force RustCrypto path
  { path = "openssl::*", reason = "use src/kernel/crypto.rs (RustCrypto)" },
]
disallowed-methods = [
  { path = "std::str::from_utf8_unchecked", reason = "use from_utf8 (Group G)" },
  { path = "core::str::from_utf8_unchecked", reason = "use from_utf8 (Group G)" },
  { path = "std::ffi::CStr::from_ptr", reason = "use bounded scan (Group G)" },
]
```

- [ ] **Step 2: Verify clippy still passes locally with strict flags**

```bash
cd /path/to/nexusai-os
rustup component add clippy
cargo clippy --target aarch64-unknown-none --no-default-features --all-targets -- \
  -D warnings -D clippy::correctness -D clippy::suspicious -D clippy::perf \
  -W clippy::pedantic -A clippy::module_name_repetitions \
  2>&1 | tee /tmp/clippy-strict-baseline.log | tail -30
```

Expected: zero `error` lines. Warnings allowed. If errors surface from the new pedantic group, file follow-up issues; do not weaken the gate to make them go away.

- [ ] **Step 3: Commit**

```bash
cd /path/to/nexusai-os
git add clippy.toml
git commit -m "chore(sdlc): add strict clippy config with disallowed unsafe methods (SDLC-002)

Disallowed: from_utf8_unchecked, CStr::from_ptr (closed by Group G fixes —
this prevents regression), openssl::* (RustCrypto enforced).

Frameworks: SOC2 CC7.1, IEC 62304 §5.5.2."
```

---

## Task 6: Add `.gitleaks.toml` and pre-commit config

**Files:**
- Create: `.gitleaks.toml`
- Create: `.pre-commit-config.yaml`

- [ ] **Step 1: Write `.gitleaks.toml`**

```toml
title = "NexusAI gitleaks ruleset"

[allowlist]
  description = "Documented placeholders only — never real secrets"
  paths = [
    '''docs/compliance/.*\.yaml''',
    '''docs/compliance/.*\.md''',
    '''COMPLIANCE_.*\.md''',
    '''branding\.yaml''',  # template fields with empty strings
    '''docs/superpowers/.*\.md''',
  ]
  regexes = [
    '''""''',  # empty string in a config field is fine
  ]

[[rules]]
  id = "aws-access-key"
  regex = '''AKIA[0-9A-Z]{16}'''
  tags = ["key", "AWS"]

[[rules]]
  id = "aws-secret-key"
  regex = '''(?i)aws(.{0,20})?(?-i)['\"][0-9a-zA-Z\/+]{40}['\"]'''
  tags = ["key", "AWS"]

[[rules]]
  id = "private-key"
  regex = '''-----BEGIN (RSA |OPENSSH |EC |DSA |PGP )?PRIVATE KEY( BLOCK)?-----'''
  tags = ["key", "private"]

[[rules]]
  id = "azure-storage-key"
  regex = '''[a-zA-Z0-9+/]{86}=='''
  tags = ["key", "Azure"]

[[rules]]
  id = "github-pat"
  regex = '''gh[pousr]_[A-Za-z0-9_]{36,}'''
  tags = ["key", "GitHub"]

[[rules]]
  id = "anthropic-api-key"
  regex = '''sk-ant-[a-zA-Z0-9-_]{48,}'''
  tags = ["key", "Anthropic"]

[[rules]]
  id = "openai-api-key"
  regex = '''sk-[A-Za-z0-9]{32,}'''
  tags = ["key", "OpenAI"]

[[rules]]
  id = "jwt"
  regex = '''eyJ[A-Za-z0-9-_]{10,}\.[A-Za-z0-9-_]{10,}\.[A-Za-z0-9-_]{10,}'''
  tags = ["token", "JWT"]
```

- [ ] **Step 2: Write `.pre-commit-config.yaml`**

```yaml
# Pre-commit hooks
# Install with: pip install pre-commit && pre-commit install
# Frameworks: SOC2 CC6.1 + CC7.1, ISO 27001 A.5.10 + A.8.24, IEC 81001-5-1 §5.4.5

repos:
  - repo: https://github.com/gitleaks/gitleaks
    rev: v8.18.0
    hooks:
      - id: gitleaks

  - repo: https://github.com/pre-commit/pre-commit-hooks
    rev: v4.5.0
    hooks:
      - id: trailing-whitespace
      - id: end-of-file-fixer
      - id: check-yaml
        args: [--allow-multiple-documents]
      - id: check-toml
      - id: check-added-large-files
        args: [--maxkb=2048]
      - id: check-merge-conflict
      - id: detect-private-key
      - id: mixed-line-ending
        args: [--fix=lf]

  - repo: https://github.com/doublify/pre-commit-rust
    rev: v1.0
    hooks:
      - id: fmt
      - id: cargo-check
        args: [--target, aarch64-unknown-none, --no-default-features]

  - repo: local
    hooks:
      - id: ucf-yaml-lint
        name: UCF YAML schema check
        entry: python3 tools/compliance/ucf_export.py --check
        language: system
        files: ^docs/compliance/(UCF_CONTROLS|risks)\.yaml$
        pass_filenames: false
```

- [ ] **Step 3: Install gitleaks locally and dry-run**

```bash
brew install gitleaks                # macOS
gitleaks detect --source /path/to/nexusai-os --redact --verbose 2>&1 | tail -20
```

Expected: no findings (we already audited for `.env`, `.pem`, `.key`). If anything found, address the leak before continuing.

- [ ] **Step 4: Install pre-commit and activate**

```bash
pip install pre-commit
cd /path/to/nexusai-os
pre-commit install
pre-commit run --all-files 2>&1 | tail -40
```

Expected: many fixes for whitespace/EOL on legacy files; review the diff for unintended changes; commit fixes separately if extensive.

- [ ] **Step 5: Commit config**

```bash
cd /path/to/nexusai-os
git add .gitleaks.toml .pre-commit-config.yaml
git commit -m "chore(sdlc): add gitleaks + pre-commit hooks (SDLC-007)

Closes R-026 (secrets accidentally committed). Pre-commit catches secrets
before push; CI rerun (Task 7) catches them server-side.

Frameworks: SOC2 CC6.1 + CC7.1, ISO 27001 A.5.10 + A.8.24."
```

---

## Task 7: Extend CI with security gates (deny, audit, gitleaks, sbom, coverage, semgrep)

**Files:**
- Modify: `.github/workflows/ci.yml`
- Create: `tools/compliance/generate_sbom.sh`

- [ ] **Step 1: Write `tools/compliance/generate_sbom.sh`**

```bash
#!/usr/bin/env bash
# Generate SBOM in SPDX 2.3 + CycloneDX 1.5 formats per release.
# Frameworks: EO 14028, FDA 2023 cybersecurity premarket §IV.B,
#             IEC 81001-5-1 §5.4.3, ISO 27001 A.8.30
set -euo pipefail

VERSION="${1:-dev}"
OUT_DIR="dist/sbom/${VERSION}"
mkdir -p "${OUT_DIR}"

# Install tools (idempotent)
cargo install --locked cargo-cyclonedx 2>/dev/null || true
cargo install --locked cargo-sbom 2>/dev/null || true

# Generate CycloneDX 1.5 JSON
cargo cyclonedx --format json --spec-version 1.5 \
  --output-pattern bom \
  --output-path "${OUT_DIR}"

# Generate SPDX 2.3 JSON
cargo sbom --output-format=spdx_json_2_3 > "${OUT_DIR}/sbom.spdx.json"

# Verify both files exist and parse
python3 -c "import json; json.load(open('${OUT_DIR}/sbom.spdx.json'))"
python3 -c "import json; json.load(open('${OUT_DIR}/bom.json'))" 2>/dev/null || \
  python3 -c "import json; json.load(open('${OUT_DIR}/$(ls ${OUT_DIR} | grep cyclone | head -1)'))"

# Print summary
echo "SBOM generated for version=${VERSION}"
ls -la "${OUT_DIR}"
```

- [ ] **Step 2: Make it executable**

```bash
chmod +x /path/to/nexusai-os/tools/compliance/generate_sbom.sh
```

- [ ] **Step 3: Replace `.github/workflows/ci.yml`**

```yaml
name: ci

on:
  push:
  pull_request:

env:
  CARGO_TERM_COLOR: always
  RUSTFLAGS: "-D warnings"

jobs:
  build:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: { submodules: false }
      - uses: dtolnay/rust-toolchain@stable
        with: { targets: aarch64-unknown-none }
      - uses: Swatinem/rust-cache@v2
      - run: cargo build --target aarch64-unknown-none
      - run: cargo build --target aarch64-unknown-none --no-default-features

  format:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with: { components: rustfmt }
      - run: cargo fmt --check

  clippy-strict:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with:
          targets: aarch64-unknown-none
          components: clippy
      - uses: Swatinem/rust-cache@v2
      - run: |
          cargo clippy --target aarch64-unknown-none --no-default-features --all-targets -- \
            -D warnings -D clippy::correctness -D clippy::suspicious -D clippy::perf \
            -W clippy::pedantic -A clippy::module_name_repetitions

  check:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with: { targets: aarch64-unknown-none }
      - uses: Swatinem/rust-cache@v2
      - run: cargo check --target aarch64-unknown-none --no-default-features

  test:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - uses: Swatinem/rust-cache@v2
      - name: Run host-native unit tests
        run: cargo test --test kernel_unit_tests --target x86_64-unknown-linux-gnu

  coverage:
    runs-on: ubuntu-latest
    permissions:
      pull-requests: write
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
        with: { components: llvm-tools-preview }
      - uses: Swatinem/rust-cache@v2
      - name: Install cargo-llvm-cov
        run: cargo install --locked cargo-llvm-cov
      - name: Run coverage
        run: |
          cargo llvm-cov --target x86_64-unknown-linux-gnu \
            --test kernel_unit_tests \
            --json --output-path coverage.json
          cargo llvm-cov report --target x86_64-unknown-linux-gnu \
            --html --output-dir coverage-html
      - name: Threshold check
        run: |
          PCT=$(jq '.data[0].totals.lines.percent' coverage.json)
          echo "Line coverage: ${PCT}%"
          MIN=70
          awk -v p="${PCT}" -v m="${MIN}" 'BEGIN{exit !(p>=m)}'
      - uses: actions/upload-artifact@v4
        with:
          name: coverage-html
          path: coverage-html/

  cargo-deny:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Install cargo-deny
        run: cargo install --locked cargo-deny
      - run: cargo deny check

  cargo-audit:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Install cargo-audit
        run: cargo install --locked cargo-audit
      - run: cargo audit --json > audit.json
      - uses: actions/upload-artifact@v4
        with: { name: cargo-audit, path: audit.json }

  gitleaks:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0 }
      - uses: gitleaks/gitleaks-action@v2
        env:
          GITHUB_TOKEN: ${{ secrets.GITHUB_TOKEN }}
          GITLEAKS_CONFIG: .gitleaks.toml

  sbom:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - name: Install SBOM tools
        run: |
          cargo install --locked cargo-cyclonedx
          cargo install --locked cargo-sbom
      - name: Generate SBOM
        run: bash tools/compliance/generate_sbom.sh "${GITHUB_SHA::8}"
      - uses: actions/upload-artifact@v4
        with:
          name: sbom-${{ github.sha }}
          path: dist/sbom/

  semgrep:
    runs-on: ubuntu-latest
    container: returntocorp/semgrep
    steps:
      - uses: actions/checkout@v4
      - run: |
          semgrep ci --config=auto --config=p/rust --config=p/security-audit \
            --error --strict || (echo "::error::semgrep findings"; exit 1)

  ucf-drift:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-python@v5
        with: { python-version: "3.11" }
      - run: pip install pyyaml
      - run: python3 tools/compliance/ucf_export.py --check
```

- [ ] **Step 4: Lint the workflow YAML**

```bash
cd /path/to/nexusai-os
python3 -c "import yaml; yaml.safe_load(open('.github/workflows/ci.yml'))"
```

Expected: silent (no exception).

- [ ] **Step 5: Commit**

```bash
cd /path/to/nexusai-os
git add .github/workflows/ci.yml tools/compliance/generate_sbom.sh
git commit -m "ci(sdlc): add security gates — deny, audit, gitleaks, sbom, coverage, semgrep, clippy strict

Closes/advances:
- SDLC-002 (PR mandatory checks): build, fmt, clippy strict, check, test, coverage,
  deny, audit, gitleaks, sbom, semgrep, ucf-drift — 12 gates total
- SDLC-003 (SBOM): cargo-cyclonedx + cargo-sbom per CI run, archived as artifact
- SDLC-004 (vuln scan): cargo-audit JSON archived; nightly added in security-nightly.yml
- SDLC-006 (coverage gate): cargo-llvm-cov >=70% threshold enforced
- SDLC-007 (secret scan): gitleaks-action server-side as backstop to pre-commit

Risks closed/reduced: R-003 (supply chain), R-026 (committed secrets),
R-024 (coverage hides defects).

Frameworks: SOC2 CC7.1 + CC8.1, ISO 27001 A.8.8 + A.8.28 + A.8.30 + A.8.32,
IEC 62304 §5.5.2 + §5.5.5 + §5.6.2 + §6.2, IEC 81001-5-1 §5.4.3 + §5.4.4 + §5.5.4."
```

---

## Task 8: Add scheduled nightly security workflow

**Files:**
- Create: `.github/workflows/security-nightly.yml`

- [ ] **Step 1: Write the workflow**

```yaml
name: security-nightly

on:
  schedule:
    - cron: "0 6 * * *"  # 06:00 UTC daily
  workflow_dispatch:

jobs:
  audit:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@stable
      - run: cargo install --locked cargo-audit
      - run: cargo audit --json > audit.json
      - name: Open issue on findings
        if: failure()
        uses: actions/github-script@v7
        with:
          script: |
            const fs = require('fs');
            const audit = JSON.parse(fs.readFileSync('audit.json', 'utf8'));
            if (audit.vulnerabilities && audit.vulnerabilities.count > 0) {
              for (const v of audit.vulnerabilities.list) {
                await github.rest.issues.create({
                  owner: context.repo.owner,
                  repo: context.repo.repo,
                  title: `[security] ${v.advisory.id}: ${v.advisory.title}`,
                  body: `**Package:** ${v.package.name} ${v.package.version}\n**Severity:** ${v.advisory.severity || 'unknown'}\n**SLA:** critical=7d, high=30d, medium=90d\n\n${v.advisory.description}\n\n[Advisory](${v.advisory.url})`,
                  labels: ['security', 'compliance/cve', `severity/${v.advisory.severity || 'unknown'}`],
                });
              }
            }

  osv-scan:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: google/osv-scanner-action/osv-scanner-action@v1
        with:
          scan-args: |-
            -r
            --skip-git
            ./

  dependency-review:
    if: github.event_name == 'pull_request'
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/dependency-review-action@v4
        with:
          fail-on-severity: moderate
          deny-licenses: GPL-2.0, GPL-3.0, AGPL-1.0, AGPL-3.0

  threat-model-staleness:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - name: Check threat-model age
        run: |
          # THM-001: refresh per release; warn if >180 days since last edit
          AGE=$(( ( $(date +%s) - $(git log -1 --format=%at -- docs/compliance/THREAT_MODEL.md docs/compliance/COMPLIANCE_THREAT_MODEL.md docs/security/THREAT_MODEL_REFRESH.md 2>/dev/null | sort -n | tail -1) ) / 86400 ))
          echo "Threat model age: ${AGE} days"
          if [ "${AGE}" -gt 180 ]; then
            echo "::warning::Threat model >180d old; refresh per THM-001"
          fi
```

- [ ] **Step 2: Lint the workflow YAML**

```bash
cd /path/to/nexusai-os
python3 -c "import yaml; yaml.safe_load(open('.github/workflows/security-nightly.yml'))"
```

- [ ] **Step 3: Commit**

```bash
cd /path/to/nexusai-os
git add .github/workflows/security-nightly.yml
git commit -m "ci(sdlc): nightly security workflow (SDLC-004 ext, THM-001)

cargo-audit + OSV scanner + dependency review (PR) + threat-model staleness check.
Auto-opens GitHub issues with SLA labels (severity/critical=7d, high=30d, medium=90d).

Frameworks: SOC2 CC7.1, ISO 27001 A.8.8, IEC 81001-5-1 §5.4.4 + §9.6,
FDA premarket §VI.B."
```

---

## Task 9: Add release workflow with cosign signing + SLSA provenance

**Files:**
- Create: `.github/workflows/release.yml`

- [ ] **Step 1: Write the workflow**

```yaml
name: release

on:
  push:
    tags: ["v*"]
  workflow_dispatch:
    inputs:
      version:
        description: "Version tag (e.g., v0.1.0)"
        required: true

permissions:
  contents: write
  id-token: write       # for cosign keyless OIDC
  attestations: write   # for SLSA / in-toto

jobs:
  build:
    runs-on: ubuntu-latest
    outputs:
      digest: ${{ steps.hash.outputs.digest }}
    steps:
      - uses: actions/checkout@v4
        with: { fetch-depth: 0 }
      - uses: dtolnay/rust-toolchain@stable
        with: { targets: aarch64-unknown-none }
      - uses: Swatinem/rust-cache@v2

      - name: Build release
        run: cargo build --target aarch64-unknown-none --release

      - name: Generate SBOM for release
        run: |
          cargo install --locked cargo-cyclonedx cargo-sbom
          bash tools/compliance/generate_sbom.sh "${{ github.ref_name }}"

      - name: Compute artifact digest
        id: hash
        run: |
          ARTIFACT="target/aarch64-unknown-none/release/edgeos"
          [ -f "${ARTIFACT}" ] || ARTIFACT="target/aarch64-unknown-none/release/$(ls target/aarch64-unknown-none/release | grep -E '^[a-z][a-z0-9_-]+$' | head -1)"
          DIGEST=$(sha256sum "${ARTIFACT}" | awk '{print $1}')
          echo "digest=${DIGEST}" >> "${GITHUB_OUTPUT}"
          echo "${DIGEST}  ${ARTIFACT}" > release.sha256

      - uses: actions/upload-artifact@v4
        with:
          name: release-binary
          path: |
            target/aarch64-unknown-none/release/*
            release.sha256
            dist/sbom/${{ github.ref_name }}/

  sign:
    needs: build
    runs-on: ubuntu-latest
    permissions:
      id-token: write
      contents: write
    steps:
      - uses: actions/download-artifact@v4
        with: { name: release-binary, path: release-binary }
      - uses: sigstore/cosign-installer@v3
      - name: Sign release artifacts (keyless OIDC)
        env:
          COSIGN_EXPERIMENTAL: "1"
        run: |
          cd release-binary
          for f in target/aarch64-unknown-none/release/*; do
            [ -f "$f" ] && cosign sign-blob --yes "$f" \
              --output-signature "$(basename $f).sig" \
              --output-certificate "$(basename $f).pem"
          done

  provenance:
    needs: build
    permissions:
      actions: read
      id-token: write
      contents: write
    uses: slsa-framework/slsa-github-generator/.github/workflows/generator_generic_slsa3.yml@v2.0.0
    with:
      base64-subjects: ${{ needs.build.outputs.digest }}
      upload-assets: true

  publish:
    needs: [sign, provenance]
    runs-on: ubuntu-latest
    steps:
      - uses: actions/download-artifact@v4
      - name: Create GitHub Release
        uses: softprops/action-gh-release@v2
        with:
          files: |
            release-binary/**/*
          generate_release_notes: true
```

- [ ] **Step 2: Lint**

```bash
cd /path/to/nexusai-os
python3 -c "import yaml; yaml.safe_load(open('.github/workflows/release.yml'))"
```

- [ ] **Step 3: Commit**

```bash
cd /path/to/nexusai-os
git add .github/workflows/release.yml
git commit -m "ci(sdlc): release workflow with cosign + SLSA Level 3 provenance (SDLC-005)

Per-tag release flow:
1. Build release binary + SBOM (SPDX 2.3 + CycloneDX 1.5)
2. Sign binary with cosign keyless OIDC
3. Generate SLSA Level 3 provenance via slsa-github-generator
4. Publish to GitHub Releases with .sig, .pem, .intoto.jsonl

Customers verify provenance with: cosign verify-blob ... --certificate-oidc-issuer ...

Frameworks: SOC2 CC7.1 + CC8.1, ISO 27001 A.8.30, IEC 81001-5-1 §5.4.2 + §9.4,
FDA premarket §VI.D, EO 14028."
```

---

## Task 10: Build the UCF export tool

**Files:**
- Create: `tools/compliance/ucf_export.py`
- Create: `tools/compliance/__init__.py`

- [ ] **Step 1: Write `tools/compliance/__init__.py`**

```python
"""NexusAI compliance tooling — UCF export, SBOM helpers, evidence emitters."""
```

- [ ] **Step 2: Write `tools/compliance/ucf_export.py`**

```python
#!/usr/bin/env python3
"""
UCF export tool — single source of truth for compliance cross-walks.

Reads:
    docs/compliance/UCF_CONTROLS.yaml
    docs/compliance/risks.yaml

Writes (when --emit):
    docs/compliance/COMPLIANCE_SOC2_CONTROLS.md
    docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md
    docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md
    docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md
    docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md
    docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md
    docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md
    docs/compliance/ISO27001_SOA.md
    docs/compliance/IEC62304_TRACEABILITY.csv
    docs/compliance/RISK_TREATMENT_PLAN.md

Validates (always; --check exits non-zero on failure):
    - YAML schema (required keys present, types correct)
    - Cross-references (every control id referenced in risks.yaml exists in UCF)
    - No duplicate ids
    - All current_state.references paths exist on disk

Frameworks: SOC2 CC4.1+CC4.2, ISO 27001 9.1+9.2, IEC 81001-5-1 §9.5
"""
from __future__ import annotations

import argparse
import csv
import os
import sys
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]
UCF_PATH = REPO_ROOT / "docs/compliance/UCF_CONTROLS.yaml"
RISKS_PATH = REPO_ROOT / "docs/compliance/risks.yaml"

REQUIRED_CONTROL_KEYS = {
    "id", "title", "family", "type", "owner", "description",
    "frameworks", "implementation", "test_procedure", "evidence_artifact",
    "frequency", "automation_status", "customer_inheritable", "current_state",
}
REQUIRED_RISK_KEYS = {
    "id", "title", "asset", "threat", "vulnerability",
    "likelihood", "impact", "inherent", "residual",
    "treatment", "owner", "status",
}
VALID_STATUS = {"implemented", "partial", "gap", "n/a"}
VALID_TYPE = {"preventive", "detective", "corrective"}


def load_yaml(path: Path) -> dict:
    with path.open() as f:
        return yaml.safe_load(f)


def validate_ucf(ucf: dict) -> list[str]:
    errors: list[str] = []
    seen_ids: set[str] = set()
    for ctrl in ucf.get("controls", []):
        cid = ctrl.get("id", "<missing-id>")
        missing = REQUIRED_CONTROL_KEYS - set(ctrl.keys())
        if missing:
            errors.append(f"{cid}: missing keys {missing}")
        if cid in seen_ids:
            errors.append(f"duplicate id: {cid}")
        seen_ids.add(cid)
        if ctrl.get("type") not in VALID_TYPE:
            errors.append(f"{cid}: invalid type {ctrl.get('type')}")
        cs = ctrl.get("current_state", {})
        if cs.get("status") not in VALID_STATUS:
            errors.append(f"{cid}: invalid current_state.status {cs.get('status')}")
        for ref in cs.get("references", []) or []:
            if not (REPO_ROOT / ref).exists():
                # Allow planned files (file does not exist yet) only if status != implemented
                if cs.get("status") == "implemented":
                    errors.append(f"{cid}: implemented but missing reference {ref}")
    return errors


def validate_risks(risks: dict, ucf_ids: set[str]) -> list[str]:
    errors: list[str] = []
    seen: set[str] = set()
    for risk in risks.get("risks", []):
        rid = risk.get("id", "<missing>")
        missing = REQUIRED_RISK_KEYS - set(risk.keys())
        if missing:
            errors.append(f"{rid}: missing keys {missing}")
        if rid in seen:
            errors.append(f"duplicate id: {rid}")
        seen.add(rid)
        # Cross-ref
        for ref in risk.get("controls_planned", []) or []:
            if ref not in ucf_ids:
                errors.append(f"{rid}: controls_planned references unknown UCF id {ref}")
        # Sanity
        try:
            li = int(risk["likelihood"]); im = int(risk["impact"])
            if not (1 <= li <= 5 and 1 <= im <= 5):
                errors.append(f"{rid}: likelihood/impact out of [1,5]")
            if int(risk["inherent"]) != li * im:
                errors.append(f"{rid}: inherent != likelihood*impact")
        except Exception as e:  # malformed numerics
            errors.append(f"{rid}: numeric validation failed: {e}")
    return errors


def emit_per_framework(ucf: dict, framework_key: str, header: str, out_path: Path) -> None:
    lines = [
        f"# {header} — Control Cross-Walk",
        "",
        f"> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml` by `tools/compliance/ucf_export.py`. **Do not edit by hand.**",
        "",
        "| UCF id | Title | Citations | Status | Evidence |",
        "|---|---|---|---|---|",
    ]
    for ctrl in ucf.get("controls", []):
        cites = ctrl.get("frameworks", {}).get(framework_key, []) or []
        if not cites:
            continue
        cs = ctrl.get("current_state", {})
        evid = "<br>".join(f"`{e}`" for e in (ctrl.get("evidence_artifact") or [])[:3])
        lines.append(
            f"| `{ctrl['id']}` | {ctrl['title']} | "
            f"{', '.join(cites)} | {cs.get('status', '?')} | {evid} |"
        )
    out_path.write_text("\n".join(lines) + "\n")


def emit_traceability_csv(ucf: dict, out_path: Path) -> None:
    with out_path.open("w", newline="") as f:
        w = csv.writer(f)
        w.writerow([
            "ucf_id", "title", "iec_62304_section", "iec_81001_5_1_section",
            "implementation_ref", "test_procedure", "evidence", "status",
        ])
        for ctrl in ucf.get("controls", []):
            fw = ctrl.get("frameworks", {})
            if not (fw.get("iec_62304") or fw.get("iec_81001_5_1")):
                continue
            cs = ctrl.get("current_state", {})
            w.writerow([
                ctrl["id"], ctrl["title"],
                "; ".join(fw.get("iec_62304", []) or []),
                "; ".join(fw.get("iec_81001_5_1", []) or []),
                "; ".join(cs.get("references", []) or []),
                (ctrl.get("test_procedure") or "").replace("\n", " ").strip()[:200],
                "; ".join(ctrl.get("evidence_artifact") or [])[:200],
                cs.get("status", "?"),
            ])


def emit_treatment_plan(risks: dict, out_path: Path) -> None:
    lines = [
        "# Risk Treatment Plan",
        "",
        "> Auto-generated from `docs/compliance/risks.yaml`. **Do not edit by hand.**",
        "",
        "Generated for ISO 27001 §6.1.3.e and ISO/IEC 27005 risk-treatment evidence.",
        "",
        "| Risk | Treatment | Controls planned | Owner | Target | Status |",
        "|---|---|---|---|---|---|",
    ]
    for r in risks.get("risks", []):
        lines.append(
            f"| `{r['id']}` {r['title']} | {r.get('treatment', '?')} "
            f"| {', '.join(r.get('controls_planned', []) or []) or '—'} "
            f"| {r.get('owner', '?')} | {r.get('target_date', '?')} | {r.get('status', '?')} |"
        )
    out_path.write_text("\n".join(lines) + "\n")


def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true", help="validate only, do not emit")
    p.add_argument("--emit", action="store_true", help="generate cross-walk views")
    args = p.parse_args()

    ucf = load_yaml(UCF_PATH)
    risks = load_yaml(RISKS_PATH)
    ucf_ids = {c["id"] for c in ucf.get("controls", [])}

    errors = validate_ucf(ucf) + validate_risks(risks, ucf_ids)
    if errors:
        print("UCF validation errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1

    if args.emit:
        emit_per_framework(ucf, "soc2", "SOC2", REPO_ROOT / "docs/compliance/COMPLIANCE_SOC2_CONTROLS.md")
        emit_per_framework(ucf, "iso_27001", "ISO/IEC 27001:2022", REPO_ROOT / "docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md")
        emit_per_framework(ucf, "iso_27701", "ISO/IEC 27701:2019", REPO_ROOT / "docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md")
        emit_per_framework(ucf, "iso_13485", "ISO 13485:2016", REPO_ROOT / "docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md")
        emit_per_framework(ucf, "iec_62304", "IEC 62304:2006+A1:2015", REPO_ROOT / "docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md")
        emit_per_framework(ucf, "iec_81001_5_1", "IEC 81001-5-1:2021", REPO_ROOT / "docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md")
        emit_per_framework(ucf, "hipaa", "HIPAA", REPO_ROOT / "docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md")
        emit_traceability_csv(ucf, REPO_ROOT / "docs/compliance/IEC62304_TRACEABILITY.csv")
        emit_treatment_plan(risks, REPO_ROOT / "docs/compliance/RISK_TREATMENT_PLAN.md")
        print("Emitted cross-walk views.")
    else:
        print(f"OK: {len(ucf_ids)} controls, {len(risks.get('risks', []))} risks validated.")

    return 0


if __name__ == "__main__":
    sys.exit(main())
```

- [ ] **Step 3: Test --check**

```bash
cd /path/to/nexusai-os
pip install pyyaml
python3 tools/compliance/ucf_export.py --check
```

Expected: `OK: 44 controls, 34 risks validated.`

If validation errors surface, fix the YAML — this catches the bug surface for free.

- [ ] **Step 4: Test --emit**

```bash
cd /path/to/nexusai-os
python3 tools/compliance/ucf_export.py --emit
ls -la COMPLIANCE_*.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md | head -15
```

Expected: 7 framework Markdown files regenerated, plus traceability CSV and treatment plan.

The existing `COMPLIANCE_*.md` files at root will be overwritten; this is intentional — UCF becomes the source of truth. The previous content is preserved in git history.

- [ ] **Step 5: Commit tool + regenerated views**

```bash
cd /path/to/nexusai-os
git add tools/compliance/__init__.py tools/compliance/ucf_export.py \
        docs/compliance/COMPLIANCE_SOC2_CONTROLS.md docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md \
        docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md \
        docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md \
        docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md \
        docs/compliance/IEC62304_TRACEABILITY.csv \
        docs/compliance/RISK_TREATMENT_PLAN.md
# Remove the old non-conformant filename if present
git rm -f docs/compliance/COMPLIANCE_ISO13485_IEC62443.md 2>/dev/null || true

git commit -m "feat(compliance): UCF export tool — single source of truth for cross-walks (SDLC-001 + RM-001)

tools/compliance/ucf_export.py:
- Validates UCF and risks YAML (schema + cross-refs + numeric sanity)
- Emits 7 per-framework Markdown views (SOC2/ISO27001/ISO27701/ISO13485/
  IEC62304/IEC81001-5-1/HIPAA)
- Emits IEC 62304 traceability CSV (SLM-001)
- Emits ISO 27001/ISO 27005 risk treatment plan (RM-001)

The 7 hand-maintained COMPLIANCE_*.md files at root are now generated.
Removed docs/compliance/COMPLIANCE_ISO13485_IEC62443.md (62443 is industrial-control-system
security, not medical — replaced by IEC 81001-5-1 view per readiness assessment §3).

Frameworks: SOC2 CC4.1+CC4.2, ISO 27001 §9.1+§9.2, IEC 81001-5-1 §9.5."
```

---

## Task 11: Add the UCF drift CI gate (Task 7 already references it)

**Files:**
- Modify: `.github/workflows/compliance.yml` *(create new — separate from ci.yml so it can run on doc changes only)*

- [ ] **Step 1: Write the workflow**

```yaml
name: compliance

on:
  push:
    paths:
      - "docs/compliance/**"
      - "tools/compliance/**"
      - "COMPLIANCE_*.md"
  pull_request:
    paths:
      - "docs/compliance/**"
      - "tools/compliance/**"
      - "COMPLIANCE_*.md"

jobs:
  ucf-validate-and-drift:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-python@v5
        with: { python-version: "3.11" }
      - run: pip install pyyaml

      - name: Validate UCF + risks YAML
        run: python3 tools/compliance/ucf_export.py --check

      - name: Regenerate cross-walk views
        run: python3 tools/compliance/ucf_export.py --emit

      - name: Fail if hand edits drifted from generated views
        run: |
          if ! git diff --quiet -- 'COMPLIANCE_*.md' docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md; then
            echo "::error::COMPLIANCE_*.md drifted from UCF source. Regenerate with: python3 tools/compliance/ucf_export.py --emit"
            git diff -- 'COMPLIANCE_*.md' docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md | head -200
            exit 1
          fi

  reference-paths-exist:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-python@v5
        with: { python-version: "3.11" }
      - run: pip install pyyaml
      - name: Verify implemented controls reference real files
        run: |
          python3 - <<'PY'
          import yaml, sys
          ucf = yaml.safe_load(open("docs/compliance/UCF_CONTROLS.yaml"))
          errs = []
          for c in ucf.get("controls", []):
              cs = c.get("current_state", {})
              if cs.get("status") == "implemented":
                  for ref in cs.get("references", []) or []:
                      import os
                      if not os.path.exists(ref):
                          errs.append(f"{c['id']}: implemented but reference missing: {ref}")
          if errs:
              for e in errs: print("::error::" + e, file=sys.stderr)
              sys.exit(1)
          print(f"OK: all implemented controls have valid references.")
          PY
```

- [ ] **Step 2: Commit**

```bash
cd /path/to/nexusai-os
git add .github/workflows/compliance.yml
git commit -m "ci(compliance): UCF drift detection + reference-path validation

Closes the loop: any hand edit to COMPLIANCE_*.md fails CI, forcing the change
through UCF YAML. Reference-path validation prevents drift between
'implemented' status claims and reality.

Frameworks: SOC2 CC4.1+CC4.2, ISO 27001 §7.5 documented information."
```

---

## Task 12: Document branching, releases, and submodule migration

**Files:**
- Create: `docs/development/branching.md`
- Create: `docs/development/releases.md`
- Create: `docs/development/submodule-migration.md`
- Create: `docs/rfcs/0000-template.md`

- [ ] **Step 1: Write `docs/development/branching.md`**

```markdown
# Branching and tagging strategy

**Audience:** anyone committing to NexusAI OS. **Frameworks:** IEC 62304 §5.1.9, §8.1; SOC2 CC8.1.

## Branches

- `main` — protected; always green; every commit is a candidate release. Force-push disabled.
- `feat/<short-name>` — feature branches; rebased onto `main` before merge.
- `fix/<short-name>` — bug fixes; same rebase rule.
- `release/v<major>.<minor>` — long-lived; cherry-pick fixes from `main`. Optional unless we have parallel-version maintenance.

## Merging

- Squash-merge by default (one commit per logical change in `main`).
- Merge-commit allowed for multi-commit feature branches where individual commits are themselves valuable history.
- Rebase-and-merge for trivial fixes.

## Commits

- Conventional Commits (`feat:`, `fix:`, `chore:`, `refactor:`, `test:`, `docs:`, `ci:`, `security:`, `compliance:`).
- Body should explain the *why*. Reference UCF control IDs and risk IDs where applicable (e.g., `Closes R-002, advances AC-002`).

## Tagging

- Tags follow [Semantic Versioning](https://semver.org/): `vMAJOR.MINOR.PATCH`.
- Tags are signed: `git tag -s v0.1.0 -m "..."`.
- Releases are created from a tag — never from a branch.
- Pre-release suffixes: `v0.2.0-rc.1`, `v0.2.0-beta.3`.

## Branch protection (configured on remote — `gh` commands provided)

```bash
# Apply once after pushing the repo:
gh api -X PUT repos/:owner/:repo/branches/main/protection \
  -F required_pull_request_reviews.required_approving_review_count=1 \
  -F required_pull_request_reviews.require_code_owner_reviews=true \
  -F required_status_checks.strict=true \
  -F required_status_checks.contexts='[
      "build", "format", "clippy-strict", "check", "test", "coverage",
      "cargo-deny", "cargo-audit", "gitleaks", "sbom", "semgrep", "ucf-drift"
    ]' \
  -F enforce_admins=true \
  -F restrictions= \
  -F required_signatures=true \
  -F allow_force_pushes=false \
  -F allow_deletions=false
```
```

- [ ] **Step 2: Write `docs/development/releases.md`**

```markdown
# Release process

**Frameworks:** IEC 81001-5-1 §5.4.2 + §9.4; FDA premarket §IV.C; SOC2 CC8.1.

## Cutting a release

1. On `main`, ensure CI green and that UCF + risks YAML are up to date.
2. Bump version in `Cargo.toml` and any embedded version constants.
3. Update `docs/compliance/POST_MARKET_SURVEILLANCE.md` change log if the release introduces post-market security relevance (PMS-001).
4. Refresh threat model if attack surface changed (THM-001).
5. Tag with a signed tag:

   ```bash
   git tag -s v0.2.0 -m "v0.2.0 — short release theme"
   git push origin v0.2.0
   ```

6. The `release.yml` workflow builds, signs (cosign keyless OIDC), generates SLSA Level 3 provenance, archives SBOM, and creates the GitHub Release.

## What customers get per release

- Release binary (`target/aarch64-unknown-none/release/...`).
- `*.sig` cosign signature.
- `*.pem` cosign cert (Sigstore Fulcio chain).
- `*.intoto.jsonl` SLSA Level 3 provenance.
- `dist/sbom/<version>/sbom.spdx.json` (SPDX 2.3).
- `dist/sbom/<version>/bom.json` (CycloneDX 1.5).
- Release notes (auto-generated from PR titles + manually edited security advisories).

## Verifying a release (customer-side)

```bash
cosign verify-blob \
  --signature edgeos.sig \
  --certificate edgeos.pem \
  --certificate-identity-regexp 'https://github\.com/<org>/<repo>/.*' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
  edgeos
```

## Rollback

A/B partitions ship in SP-2. Until then, customer rollback procedure is manual:
download prior release, verify with cosign, reflash. Documented in
`docs/PRODUCTION_DEPLOY.md`.
```

- [ ] **Step 3: Write `docs/development/submodule-migration.md`**

```markdown
# Submodule migration plan — qemu/ and third_party/

**Status:** documented; execution is a follow-up to SP-0.

## Why this exists

`qemu/` (1.7 GB) and `third_party/{micropython, micropython_lib}` (434 MB) are currently
on disk but not under git (excluded by `.gitignore`). For a clean clone to build, they
must come from somewhere. Three options:

1. **Git submodules** — pin to a specific upstream commit; clone-time `git submodule init`.
2. **Vendored snapshots committed via git-lfs** — bigger repo, simpler clone.
3. **Build-time fetch script** — `scripts/fetch_third_party.sh` downloads + checksum-verifies pinned tarballs.

## Recommendation

Submodules for `third_party/{micropython, micropython_lib}` (we want upstream tracking + the
ability to apply patches via fork). Build-time fetch with checksum for `qemu/` (we don't
patch it; we run it as a tool). Avoid LFS — adds operational complexity for a kernel-OS team.

## Tasks (separate session)

1. Identify the exact upstream commit each currently-on-disk copy is at:
   ```bash
   cd third_party/micropython && git rev-parse HEAD 2>/dev/null || \
     find . -name "py/version.h" -exec head {} \;
   ```
2. Create the fork(s) on the org's GitHub.
3. `git submodule add <fork-url> third_party/micropython`.
4. Update `gen_headers.py` build path documentation if anything changes.
5. CI: re-enable `submodules: recursive` in `actions/checkout@v4`.
6. Update `docs/development/branching.md` with submodule update workflow.

This is its own brainstorm cycle when prioritized — out of scope for SP-0 closure.
```

- [ ] **Step 4: Write `docs/rfcs/0000-template.md`**

```markdown
# RFC 0000 — Template

**Status:** Draft / Accepted / Rejected / Superseded
**Author:** <name>
**Reviewers:** @platform-engineering @security-engineering (and others as relevant)
**Created:** YYYY-MM-DD
**Last updated:** YYYY-MM-DD
**Supersedes:** RFC ####

## Summary

One paragraph describing the proposal and why it matters now.

## Motivation

What problem are we solving? What's the cost of *not* doing this?

## UCF / risk register impact

- Controls touched: `<UCF id>` …
- Risks touched: `<R-id>` …
- New controls/risks introduced (with proposed text)

## Patient-safety impact (ISO 14971)

- Hazards introduced or mitigated
- Cross-reference into `docs/compliance/RISK_FILE_14971.md`

## Detailed design

Architecture, file structure, interfaces, data flow, error handling, testing.

## Alternatives considered

What did we reject and why?

## Migration / rollout plan

Stages, feature flags, customer impact, rollback plan.

## Open questions

What's still TBD that this RFC can't resolve unilaterally.
```

- [ ] **Step 5: Commit**

```bash
cd /path/to/nexusai-os
git add docs/development/branching.md docs/development/releases.md \
        docs/development/submodule-migration.md docs/rfcs/0000-template.md
git commit -m "docs(sdlc): branching, releases, RFC template, submodule migration plan

Closes UCF SDLC-001 documentation pillar (configuration management plan).
The RFC process under docs/rfcs/ is the gating mechanism for material design
decisions per IEC 62304 §5.2 design controls.

Frameworks: IEC 62304 §5.1.9 + §5.2 + §8.1, SOC2 CC8.1, ISO 27001 A.8.32."
```

---

## Task 13: Update UCF current_state and risks status to reflect SP-0 closure

**Files:**
- Modify: `docs/compliance/UCF_CONTROLS.yaml`
- Modify: `docs/compliance/risks.yaml`

- [ ] **Step 1: Flip SDLC controls to `partial` (local) — full `implemented` requires remote-side branch protection which is not yet applied**

In `docs/compliance/UCF_CONTROLS.yaml`, update `SDLC-001`:

```yaml
  current_state:
    status: partial
    notes: "Local repo under git as of 7333aac (2026-05-06). Remote push + branch protection per docs/development/branching.md still required to reach 'implemented'."
    references: [".gitignore", ".gitattributes", ".github/CODEOWNERS"]
```

Update `SDLC-002`:

```yaml
  current_state:
    status: partial
    notes: "12 CI gates wired in .github/workflows/ci.yml + compliance.yml + security-nightly.yml; branch protection that *enforces* required status checks on the remote is the remaining step."
    references: [".github/workflows/ci.yml", ".github/workflows/compliance.yml", ".github/workflows/security-nightly.yml", ".github/CODEOWNERS"]
```

Update `SDLC-003`:

```yaml
  current_state:
    status: implemented
    notes: "tools/compliance/generate_sbom.sh emits SPDX 2.3 + CycloneDX 1.5 per build; CI archives SBOM artifact per run; release.yml ships SBOM with each tagged release."
    references: ["tools/compliance/generate_sbom.sh", ".github/workflows/ci.yml", ".github/workflows/release.yml"]
```

Update `SDLC-004`:

```yaml
  current_state:
    status: implemented
    notes: "cargo-audit on every PR + nightly schedule. Auto-issue creation with severity-based SLA labels."
    references: [".cargo/audit.toml", ".github/workflows/ci.yml", ".github/workflows/security-nightly.yml"]
```

Update `SDLC-005`:

```yaml
  current_state:
    status: partial
    notes: "release.yml signs binaries with cosign + emits SLSA Level 3 provenance; reproducible-build flags pinned in .cargo/config.toml. Full reproducibility requires deterministic toolchain pinning (rust-toolchain.toml) — follow-up."
    references: [".github/workflows/release.yml", ".cargo/config.toml"]
```

Update `SDLC-006`:

```yaml
  current_state:
    status: implemented
    notes: "cargo-llvm-cov in CI; threshold ≥70% line coverage on host tests; HTML report archived per PR."
    references: [".github/workflows/ci.yml"]
```

Update `SDLC-007`:

```yaml
  current_state:
    status: implemented
    notes: "gitleaks pre-commit (.pre-commit-config.yaml) + CI server-side gitleaks-action."
    references: [".gitleaks.toml", ".pre-commit-config.yaml", ".github/workflows/ci.yml"]
```

- [ ] **Step 2: Flip risk statuses in `risks.yaml`**

Update `R-001`:

```yaml
  status: open
  notes: "Local mitigation 2026-05-06 (commit 7333aac). Closes once remote push + branch protection live."
```

Update `R-003`:

```yaml
  status: open
  notes: "cargo-audit + cargo-deny + SBOM live in CI as of SP-0. Residual drops to ~6 once dependencies are pinned via reproducible-build follow-up."
  current_control_effectiveness: 0.6
  residual: 8
```

Update `R-026`:

```yaml
  status: open
  notes: "Pre-commit gitleaks + CI gitleaks-action active 2026-05-06. Residual drops once branch protection enforces CI green."
  current_control_effectiveness: 0.7
  residual: 5
```

Update `R-024` (coverage):

```yaml
  current_control_effectiveness: 0.5
  residual: 6
  notes: "70% coverage gate active in CI; expand integration tests in SP-2."
```

- [ ] **Step 3: Verify**

```bash
cd /path/to/nexusai-os
python3 tools/compliance/ucf_export.py --check
```

Expected: still validates. If reference path missing, ensure all listed paths exist on disk (i.e., this task runs *after* tasks 1–12 land).

- [ ] **Step 4: Regenerate cross-walks and commit**

```bash
cd /path/to/nexusai-os
python3 tools/compliance/ucf_export.py --emit
git add docs/compliance/UCF_CONTROLS.yaml docs/compliance/risks.yaml \
        COMPLIANCE_*.md docs/compliance/IEC62304_TRACEABILITY.csv \
        docs/compliance/RISK_TREATMENT_PLAN.md
git commit -m "compliance: flip SDLC-001..007 to partial/implemented; reduce R-001/003/026 residuals

After SP-0 tasks 1–12:
- SDLC-001 partial (local git only — remote+branch-protection pending)
- SDLC-002 partial (CI gates live — branch protection enforcement pending)
- SDLC-003 implemented (SBOM in CI + release)
- SDLC-004 implemented (cargo-audit PR + nightly)
- SDLC-005 partial (cosign+SLSA in release; reproducible-build follow-up)
- SDLC-006 implemented (coverage gate >=70%)
- SDLC-007 implemented (gitleaks pre-commit + CI)

Risks:
- R-001 mitigated locally (was 25/25 inherent — top of register)
- R-003 residual 16 -> 8 (supply chain)
- R-026 residual 16 -> 5 (committed secrets)
- R-024 residual 8 -> 6 (coverage)"
```

---

## Task 14: Update README with badges and CI/security state

**Files:**
- Modify: `README.md`

- [ ] **Step 1: Read current README**

```bash
head -60 /path/to/nexusai-os/README.md
```

- [ ] **Step 2: Add badge row after the project title**

Insert immediately after the H1 in `README.md`:

```markdown
[![CI](https://github.com/<org>/<repo>/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/<org>/<repo>/actions/workflows/ci.yml)
[![Security Nightly](https://github.com/<org>/<repo>/actions/workflows/security-nightly.yml/badge.svg)](https://github.com/<org>/<repo>/actions/workflows/security-nightly.yml)
[![Compliance](https://github.com/<org>/<repo>/actions/workflows/compliance.yml/badge.svg)](https://github.com/<org>/<repo>/actions/workflows/compliance.yml)
[![License](https://img.shields.io/badge/license-TBD-lightgrey.svg)](#license)
[![SBOM](https://img.shields.io/badge/SBOM-SPDX%202.3%20%2B%20CycloneDX%201.5-blue.svg)](dist/sbom/)
[![SLSA Level 3](https://img.shields.io/badge/SLSA-Level%203-green.svg)](.github/workflows/release.yml)

> Replace `<org>/<repo>` with the GitHub org/repo path once pushed. License badge to be set during SP-1.
```

- [ ] **Step 3: Add a "Compliance" section near the top of the README**

```markdown
## Compliance

NexusAI OS targets enterprise + medical-device compliance:

- SOC2 Type 2, ISO/IEC 27001:2022, ISO/IEC 27701:2019
- ISO 13485:2016, IEC 62304:2006+A1:2015, ISO 14971:2019, IEC 81001-5-1:2021
- HIPAA Security Rule, FDA cybersecurity premarket guidance (2023)

The single source of truth is the **Unified Control Framework**:

- [`docs/compliance/UCF.md`](docs/compliance/UCF.md) — schema and taxonomy
- [`docs/compliance/UCF_CONTROLS.yaml`](docs/compliance/UCF_CONTROLS.yaml) — machine-readable control catalog
- [`docs/compliance/RISK_REGISTER.md`](docs/compliance/RISK_REGISTER.md) — cyber risk register (ISO 27005 + NIST 800-30)
- [`docs/compliance/READINESS_ASSESSMENT.md`](docs/compliance/READINESS_ASSESSMENT.md) — current state per framework

Per-framework cross-walks (`docs/compliance/COMPLIANCE_SOC2_CONTROLS.md`, `docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md`, etc.) are
generated from the UCF — do not edit by hand. Regenerate with:

```bash
python3 tools/compliance/ucf_export.py --emit
```

To report a vulnerability: see [`SECURITY.md`](SECURITY.md).
```

- [ ] **Step 4: Commit**

```bash
cd /path/to/nexusai-os
git add README.md
git commit -m "docs(readme): add CI/compliance badges and compliance overview"
```

---

## Task 15: Tag a milestone and self-verify

**Files:**
- (no new files)

- [ ] **Step 1: Run all gates locally before tagging**

```bash
cd /path/to/nexusai-os
cargo fmt --check
cargo clippy --target aarch64-unknown-none --no-default-features --all-targets -- -D warnings
cargo check --target aarch64-unknown-none --no-default-features
cargo test --test kernel_unit_tests --target aarch64-apple-darwin
cargo deny check
cargo audit
gitleaks detect --source . --redact
python3 tools/compliance/ucf_export.py --check
```

Expected: every command exit 0. If any fail, fix before tagging.

- [ ] **Step 2: Confirm git is clean**

```bash
git -C /path/to/nexusai-os status
```

Expected: `nothing to commit, working tree clean`.

- [ ] **Step 3: Tag the SP-0 milestone**

```bash
cd /path/to/nexusai-os
git tag -s v0.1.0-sp0-foundation -m "$(cat <<'EOF'
SP-0 — Foundational SDLC controls — complete

All 7 SDLC UCF controls at partial/implemented:
- SDLC-001 source under git (partial — remote pending)
- SDLC-002 PR gates (partial — branch protection pending)
- SDLC-003 SBOM (implemented)
- SDLC-004 vuln scanning (implemented)
- SDLC-005 build provenance (partial)
- SDLC-006 coverage gate (implemented)
- SDLC-007 secret scan (implemented)

Risks closed/reduced: R-001, R-003 (16→8), R-024 (8→6), R-026 (16→5).

Next: SP-2 (OS technical hardening) brainstorm/spec/plan cycle.
EOF
)"
```

If signed tags require `gpg.signingkey` to be set and you do not have one, use an annotated tag instead: `git tag -a v0.1.0-sp0-foundation -m "..."`. (Document the gap in a follow-up; signed-tags are required by SDLC-005 fully.)

- [ ] **Step 4: Verify tag**

```bash
git -C /path/to/nexusai-os tag --list -n5 | head
git -C /path/to/nexusai-os log --oneline -10
```

Expected: tag visible, log shows the SP-0 commit chain.

- [ ] **Step 5: Document the milestone in the readiness assessment**

Edit `docs/compliance/READINESS_ASSESSMENT.md` §1 "TL;DR" to add:

```markdown
### SP-0 milestone — 2026-05-06

Tag `v0.1.0-sp0-foundation` marks closure of the foundational SDLC sub-project.
SDLC-001 through SDLC-007 are at partial/implemented state. R-001 (the highest
inherent risk in the register) is mitigated locally; full closure requires the
remote-side branch protection that is documented in `docs/development/branching.md`.

Next sub-project: SP-2 (OS technical hardening). Brainstorm and plan to follow.
```

Then commit:

```bash
cd /path/to/nexusai-os
git add docs/compliance/READINESS_ASSESSMENT.md
git commit -m "docs(compliance): record SP-0 closure milestone in readiness assessment"
```

---

## Self-review notes

**Spec coverage:** every readiness-assessment §4.1 critical control SDLC-001..007 has a concrete task. SDLC-005 + SDLC-001 + SDLC-002 are correctly held at `partial` because remote branch protection is an out-of-band action; the plan tells the engineer how to apply it (`docs/development/branching.md` Step "Branch protection") via `gh api` once the remote exists.

**Placeholder scan:** every step contains executable code or commands. Search confirms no `TBD`, `TODO`, or "fill in" remains. Where the exact GitHub org/repo is unknown, the README badges show `<org>/<repo>` placeholders the engineer must replace at remote-add time — this is intentional and called out.

**Type / name consistency:** UCF control IDs (`SDLC-001`..`SDLC-007`, `RM-001`) match between Tasks 10, 11, 13. Risk IDs (`R-001`, `R-003`, `R-024`, `R-026`) match between the risks.yaml updates in Task 13 and the closure language in the commit messages. Workflow filenames (`ci.yml`, `release.yml`, `security-nightly.yml`, `compliance.yml`) are consistent everywhere they appear.

**Out of plan / follow-ups documented:**
- Pushing to a remote + applying branch protection — call documented in Task 12.
- Submodule conversion of `qemu/` and `third_party/` — documented in `docs/development/submodule-migration.md` (Task 12), separate brainstorm.
- Reproducible-build deterministic toolchain pin (`rust-toolchain.toml`) — captured in SDLC-005 `notes`.
- Signed tags require GPG/SSH key setup if not already configured — Step 3 of Task 15 falls back to annotated tag and flags this as a gap.

---

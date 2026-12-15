# NexusAI Internal Audit Toolkit

This is the in-house tooling that makes an **external** TLS / security
audit faster, cheaper, and more useful.  It is **not** a substitute for
the external audit — see [PRODUCTION_GATE_CHECKLIST.md](PRODUCTION_GATE_CHECKLIST.md)
for the production-readiness gate that requires third-party signoff.

What internal tooling buys you:

- **Continuous regression coverage** between external audits.  Most
  external audits happen once or twice a year; bugs introduced after
  the audit live in production until the next one unless something
  catches them.
- **Cheaper external audits.**  Auditors charge by the hour.  When
  they sit down and the random-input fuzz suite is already passing,
  the differential X.509 tests already agree with their reference
  implementation, and the production-readiness gate is already at zero
  mechanical FAILs, the engagement skips straight to the targeted
  review work.  In practice this saves 30–50% of the audit cost.
- **Concrete artefacts the auditor can reuse.**  Our property tests
  become their starting baseline; our fuzz harnesses become their
  regression bed; our differential fixture becomes their interop
  reference.

## The four layers

```
                         ┌─────────────────────────────────────┐
                         │  external TLS audit (third-party)   │  ← required for the
                         │      Trail of Bits / Cure53 / NCC   │     production gate
                         └─────────────┬───────────────────────┘
                                       │ uses
                                       ▼
       ┌───────────────────────────────────────────────────────────────┐
       │  internal audit-readiness aggregator (this toolkit)           │
       │     `make audit-ready` → .state/audit/audit-report.{json,md}  │
       └─┬─────────────────────────────────────────────────────────────┘
         │ runs
         ├──→ Layer 1: Rust audit-property tests (xorshift fuzz)
         ├──→ Layer 2: Differential X.509 vs python-cryptography
         ├──→ Layer 3: Full host-side cargo test suite
         ├──→ Layer 4: Production-readiness gate
         ├──→ Layer 5: GPT-5 request-shape regression
         ├──→ Layer 6: Per-device provisioning smoke
         └──→ Layer 7: `--no-default-features` build (built-in interpreter)
```

## Layer 1: Rust audit-property tests

**Module:** `audit_tooling_tests` in [tests/kernel_unit_tests.rs](../../tests/kernel_unit_tests.rs)
**Run:** `make audit-property`

Random-input fuzz + invariant checks for the surfaces an external
auditor probes first:

| Test | Coverage |
|------|----------|
| `audit_x509_random_bytes_never_panics_ed25519` | 4096 random byte buffers (0..1024 bytes) through `parse_ed25519_spki` |
| `audit_x509_random_bytes_never_panics_p256` | Same for `parse_p256_spki` |
| `audit_x509_truncation_of_random_buffers_never_panics` | 256 random length-prefixed pseudo-DER bodies × every prefix length — catches length-decoder off-by-ones |
| `audit_x509_high_tag_bytes_never_panics` | Every ASN.1 tag byte 0..0xFF × 16 random payloads |
| `audit_pin_registry_random_install_lookup_revoke_sequences` | 5000-op stateful fuzz against the `peer_pin`/`server_pin` invariant model |
| `audit_pin_registry_kind_separation_holds_under_collision` | 1024 hash-collision rounds: `(TLS, h, 11)` and `(SSH, h, 99)` must never cross-look-up |
| `audit_constant_time_eq_difference_at_every_position` | Verifies `ct_eq` returns false for every single-byte difference position |
| `audit_constant_time_eq_difference_count_independent_of_position` | Result invariant across all 32 difference positions |
| `audit_hostname_rejects_injection_bytes` | CR / LF / NUL / non-ASCII rejected (server-pin entry path) |
| `audit_hostname_accepts_typical_fqdns` | RFC 1035 happy path + 253-char boundary |
| `audit_hostname_rejects_oversize` | 254-char hostname rejected |
| `audit_hostname_random_ascii_round_trip` | 1024 random ASCII strings agree with the validator's accept/reject classification |

All randomness uses a deterministic xorshift seeded from each test's
label — failures replay byte-for-byte across machines.  No external
proptest / quickcheck dependency.

## Layer 2: Differential X.509 vs python-cryptography

**Tool:** [tools/audit_differential.py](../../tools/audit_differential.py)
**Fixture:** `tests/audit/x509_fixtures.json`
**Tests:** `audit_differential_tests` in `kernel_unit_tests.rs`
**Run:** `make audit-differential` (regenerates fixture if missing)

The most CVE-prone class of TLS bug is *parser disagreement* — your
parser accepts something a reference parser rejects (or vice versa).
This layer closes that:

1. `tools/audit_differential.py generate` uses Python `cryptography`
   (which wraps OpenSSL) to mint fresh Ed25519 + P-256 self-signed
   certs and writes them to `tests/audit/x509_fixtures.json` along
   with the canonical SPKI bytes the reference extracts.
2. `cargo test-host audit_differential_tests` loads the fixture and
   asserts our `parse_ed25519_spki` / `parse_p256_spki` produce
   byte-identical output for every accept entry, and reject every
   malformed entry the reference also rejects.

Disagreements are exactly what auditors look for — finding them in CI
ahead of the audit avoids the engagement surfacing a real CVE.

To regenerate fixtures (e.g. after upgrading `cryptography` or
modifying the parsers):

```sh
make audit-fixtures
make audit-differential
```

## Layer 3: Audit-ready `run-llm-azure`

**Wrapper:** [tools/audit_run_llm_azure.py](../../tools/audit_run_llm_azure.py)
**Run:** `make audit-run-llm-azure ACCOUNT=... RESOURCE_GROUP=...`

The bare `make run-llm-azure` is a developer convenience: fetch the
Azure key, stage `etc/agentic/llm-remote.conf`, boot QEMU.  An external
auditor would file findings against it for:

- No verification that the Azure endpoint's leaf cert matches anything
  the kernel will pin against (so strict-mode handshakes fail
  randomly at boot).
- No HIPAA-posture verification — `validate_hipaa()` fails
  silently at runtime with `hipaa-not-configured`.
- No per-device cert/key/host-key/seed enforcement — production
  images can ship with empty `branding.yaml` slots.

The audit wrapper closes all three.  It runs **before** the QEMU
launch; if any gate fails, QEMU is not started.

### Pre-flight gates

| Gate | Production mode | Dev mode |
|------|-----------------|----------|
| `az-cli-present` | required | required |
| `az-logged-in` | required | required |
| `azure-account-reachable` | required | optional (use `--host` to skip) |
| `hipaa-posture` | requires `--baa-signed` (or `AUDIT_LLM_BAA_SIGNED=1`) | warning only; stages `hipaa-mode-override` |
| `branding-identity` | requires non-empty `tls_cert_pem` / `tls_key_pem` / `ssh_host_key` / `fs_key_seed_path` | warning only |
| `azure-cert-pin-resolve` | live TLS to Azure → SHA-256 of leaf cert → staged into `etc/agentic/server-pins.conf` | same |

### Default posture: HIPAA on

The wrapper's default `--mode production` enforces HIPAA:

```sh
# This refuses to launch — production mode + no BAA attestation:
make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg
# → FAIL hipaa-posture: production mode requires BAA attestation.

# Two ways to make it pass:
#   1. The right way (operator has a paper BAA in place):
make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg AUDIT_BAA_SIGNED=1

#   2. Dev mode (non-clinical / bench / CI; HIPAA gate gets staged off):
make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg AUDIT_MODE=dev
```

Dev mode stages `etc/agentic/hipaa-mode-override` and builds with `DEV_FEATURE=dev-config-overrides`; only such builds apply the override (and audit it). Production mode requires `--pin-signing-key`, signs `server-pins.conf`, and bakes the matching public key in via `NEXUSAI_PIN_VERIFY_PUBKEY` (KEYS-10).

### Pin staging

For every successful pre-flight, the wrapper:

1. Opens a real TLS connection to the Azure endpoint.
2. Captures the leaf cert in DER form.
3. Computes its SHA-256.
4. Writes:
   ```
   # Auto-generated by tools/audit_run_llm_azure.py
   strict on        # production posture; off for dev mode
   <azure-host> 1 <hex-sha256>
   ```
   to `.state/run-llm-boot-root/etc/agentic/server-pins.conf`.
5. The kernel reads this file at boot via `server_pin::load_pin_file_from_fs`,
   pre-populating `SERVER_PIN_REGISTRY`.  The first outbound TLS
   handshake to Azure uses the registered pin — no race, no fallback,
   no permissive log entries.

### `pin-only` flow

For CI provisioning that drives the launch elsewhere:

```sh
make verify-llm-azure-pin ACCOUNT=my-acct RESOURCE_GROUP=my-rg
```

Resolves + stages the pin only.  No HIPAA / branding gates.  Useful
for "regenerate the pin file after Azure rotates the cert" runs in
unattended pipelines.

### Output

- **Pre-flight report**: `state/audit/llm-azure-prelaunch.{json,md}`
- **Pin file**: `.state/run-llm-boot-root/etc/agentic/server-pins.conf`
- **Override file** (dev only): `.state/run-llm-boot-root/etc/agentic/hipaa-mode-override`

The Markdown pre-flight report is what the auditor reads to confirm
every outbound LLM call is gated end-to-end.

### Re-running on cert rotation

Azure rotates leaf certs without warning — typically every 60–90 days
on managed services.  When the rotation happens, the kernel will
fail closed with `bad_certificate` until the pin is refreshed.

Two options:

```sh
# Option A: refresh the pin without rebuilding (fast):
make verify-llm-azure-pin ACCOUNT=my-acct RESOURCE_GROUP=my-rg
# → re-stages server-pins.conf with the new hash; next boot picks it up.

# Option B: full audit-ready run:
make audit-run-llm-azure ACCOUNT=my-acct RESOURCE_GROUP=my-rg AUDIT_BAA_SIGNED=1
```

Both paths emit a ConfigChange audit-log entry with the new pin's
SHA-256, so the rotation is forensically traceable.

## Layers 4–8: aggregator-only stages

The `audit-ready` aggregator also runs:

- **`full-tests`** — every `cargo test-host` test in the repo (338 tests
  when this was written; the number has grown since).  Catches regressions in things outside the focused
  audit-property layer (HKDF, peer-pin domain separation, MRO,
  generators, etc).
- **`production-readiness`** — the project's own gate, run with
  `--allow-blockers` so operator-action items don't masquerade as
  audit failures.  Mechanical FAILs (`Failures > 0`) DO fail the
  audit.
- **`gpt5-regression`** — `scripts/check-azure-gpt5-request.sh`.
  Catches drift between the kernel's Azure GPT-5 request shape and the
  expected pattern — same hazard pattern as the staging-tool KDF
  drift in `staging_kdf_drift_2026_05.md`.
- **`provisioning`** — full smoke of `tools/provision_device.py`
  (13 cases including chain validation).
- **`audit-llm`** — offline smoke of the `audit_run_llm_azure.py`
  wrapper (10 cases): arg validation, pin-file parity with the kernel
  parser, HIPAA-posture gate, branding-identity gate, override staging
  shape.  Live-Azure paths run separately via `make audit-run-llm-azure-dry`.
- **`no-default-build`** — `cargo check --no-default-features`.
  Defends against the `#[cfg(not(feature = "micropython"))]` interpreter
  path bitrotting silently.  Default-feature CI doesn't compile that
  code at all.

## The aggregator

**Tool:** [tools/audit_runner.py](../../tools/audit_runner.py)
**Run:** `make audit-ready`
**Output:** `.state/audit/audit-report.{json,md}` (`make audit-ready` writes under `STATE_DIR`, which is `.state`)

The transcript below is a sample from 2026-05; test counts, pass counts and
the number of blockers differ today, and the `audit-llm` stage is not shown.

```sh
$ make audit-ready
[audit] running stage: property — Rust audit-property tests
[audit] PASS property (0.2s) — test result: ok. 12 passed; ...
[audit] running stage: differential — Differential X.509 vs python-cryptography
[audit] PASS differential (0.1s) — test result: ok. 3 passed; ...
[audit] running stage: full-tests — Full cargo test-host suite
[audit] PASS full-tests (0.1s) — test result: ok. 338 passed; ...
[audit] running stage: production-readiness — Production-readiness gate
[audit] PASS production-readiness (0.3s) — audit-clean (passed=46, failed=0); 5 operator-action blocker(s) pending — see docs/security/PRODUCTION_GATE_CHECKLIST.md
[audit] running stage: gpt5-regression — Azure GPT-5 request shape
[audit] PASS gpt5-regression (0.0s) — check-azure-gpt5-request: PASS
[audit] running stage: provisioning — Per-device provisioning smoke
[audit] PASS provisioning (1.6s) — OK
[audit] running stage: no-default-build — Built-in interpreter feature config
[audit] PASS no-default-build (0.1s) — clean

audit-runner: report written to .state/audit/audit-report.md
              json:           .state/audit/audit-report.json
              overall result: PASS
```

The Markdown report goes in front of the auditor on day 1; the JSON
goes into your CI dashboard.

### Other invocations

```sh
# Run a subset:
python3 tools/audit_runner.py --only property,differential

# Skip a slow stage:
python3 tools/audit_runner.py --skip full-tests

# Regenerate fixtures + run audit in one shot:
python3 tools/audit_runner.py --regenerate-fixtures
```

### Exit codes

- `0` — every stage passed.  Codebase is internally audit-ready.
  Operator-action blockers (if any) are reported as warnings and do
  not affect the exit code.
- `1` — at least one stage failed.  Read the Markdown report; fix.
- `2` — bad CLI invocation (mutually-exclusive flags etc).

## CI integration

Recommended GitHub Actions / GitLab CI step (separate from the regular
test job because audit-ready takes longer):

```yaml
- name: audit-ready
  run: make audit-ready
- name: upload audit report
  uses: actions/upload-artifact@v4
  with:
    name: audit-report
    path: .state/audit/
```

Run on every PR to main + a daily scheduled run.  Flag the workflow
as required for merging — that's how you keep the audit-readiness bar
from drifting.

## When to extend the toolkit

Add a new stage when:
1. An external auditor finds a class of bug we missed.  Codify the
   detection in `audit_tooling_tests` so it doesn't recur.
2. A new attacker-controlled parser surface is added (e.g. a new
   protocol implementation).  Mirror the X.509 differential pattern.
3. A new security-critical invariant is introduced (e.g. a new
   constant-time helper).  Add a position-test mirroring
   `audit_constant_time_eq_difference_at_every_position`.

Don't add stages for:
- Functional unit tests — those go in their existing module.  The audit
  toolkit is specifically for security-critical surfaces.
- One-off bug regressions that have a unit test elsewhere.  The audit
  layer is a defence in depth, not a duplicate of CI.

## What's NOT covered (and why)

- **Side-channel timing analysis.**  Real timing-side-channel testing
  needs cycle-level instrumentation (e.g. dudect, ctgrind).  The
  position-test layer detects branchless behaviour heuristically but
  does not measure leakage.  External audit will run side-channel
  tools.
- **Protocol-level model checking** (Tamarin, ProVerif).  These need
  formal models hand-written by cryptographers.  Out of scope for an
  internal tooling layer; the external audit is the right venue.
- **Differential fuzzing** at the TLS-record layer.  Possible but
  requires a Rust binary that drives our parser from raw bytes
  (currently the parser is a kernel-only path).  Future work; the
  X.509 differential layer covers the most-CVE-prone corner today.
  (Plain, non-differential fuzz targets for the ClientHello extension
  parser and the recipient X.509 metadata parser exist in `fuzz/`:
  `tls_hello_ext`, `x509_cert_info`.)
- **ML-DSA-65 keys.**  Layers 1 and 2 exercise the Ed25519 and P-256 SPKI
  parsers only.  Default builds authenticate with ML-DSA-65 (classical
  algorithms only with `NEXUSAI_ALLOW_CLASSICAL=1`); the ML-DSA-65 SPKI
  parser (`parse_mldsa65_spki`) has no property or differential test in
  these layers.
- **Chain validation in the differential layers.**  Since 2026-12-06 the
  outbound client validates a chain up to a per-host operator trust
  anchor (`x509_chain.rs`, host tests `tests/x509_chain_tests.rs` against
  OpenSSL-minted certificates).  The layers above still exercise the
  leaf-pin posture only; a differential run of the chain validator
  against another implementation, and a fuzz target, are not built.

## Summary

| Layer | What | Run | Frequency |
|-------|------|-----|-----------|
| 1     | Rust property tests | `make audit-property` | Every PR |
| 2     | X.509 differential  | `make audit-differential` | Every PR + after `cryptography` upgrade |
| 3     | LLM-Azure pre-flight | `make audit-run-llm-azure ACCOUNT=...` | Every launch + after Azure cert rotation |
| 4–8   | Full aggregator     | `make audit-ready` | Every PR + nightly |
| ext   | External TLS audit  | (third party) | Annually + after major TLS changes |

The internal toolkit is a force multiplier on the external audit.  Run
both.

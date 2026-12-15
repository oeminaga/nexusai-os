# Compliance and Documentation Truth Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every compliance and operator-facing document say only what the tree actually does, and make CI fail whenever a control claim, evidence path, generated cross-walk, cited control ID, API path or corrected sentence drifts away from the code again.

**Architecture:** Two host-only Python gates do the policing: `tools/compliance/ucf_export.py` gains six strict rules (status/prose consistency, evidence-path existence, duplicate YAML keys, generated-view drift, cited-control-ID existence, risk-file cross-reference), and a new `tools/docs/doc_truth.py` checks operator docs (stale-claim regressions, `make` targets, private paths, links, gRPC paths, FFI names, SIEM schema, OpenAPI served-vs-spec, version identity, and generated FFI / `llm` verb tables). A third tool, `tools/compliance/test_inventory.py`, regenerates the IEC 62304 test plan's execution status from the real test inventory. The data fixes (UCF YAML, risk file, threat model, SECURITY/README/HANDBOOK, API/agent/python docs, a handful of comment and string edits in Rust/Python) land task by task, and each task first adds the gate entry that fails on the current text.

**Tech Stack:** Python 3.11 + PyYAML (host tools and `unittest` tests under `tests/python/`), Markdown/YAML docs, GitHub Actions (`.github/workflows/ci.yml`, `compliance.yml`), GNU Make, one `build.rs` change, string-only edits in `src/kernel/cli.rs`, comment-only edits in `src/drivers/*.rs` and `src/kernel/ota.rs`, two MicroPython shims.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md` — findings platform-boot-time-power-v01, storage-fs-ota-20, storage-fs-ota-v03, audit-logging-observability-12/14/15, ai-runtime-12/21, agent-control-plane-10/17, python-runtime-gui-08/22/v01/v03, drivers-hardware-04/11, board-support-19, medical-protocols-compliance-15/17/v01/v05, testing-ci-release-05/11/19/21/v05, documentation-dx-01/03/04/06/13/14/15/16/20/v01/v02/v03, and appendix entries APPX:documentation-dx-v04 (line 4952), APPX:networking-v05 (5015), APPX:python-runtime-gui-v02 (5063), APPX:documentation-dx-v05 (5220), APPX:medical-protocols-compliance-v05 (5238), APPX:testing-ci-release-v03 (5305); synthesis §6 Tier 1 item 7, top-15 gap #15, theme T8, and the completeness-critic "README / HANDBOOK capability claims" table (review lines 232-247). Program roadmap: `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

## Global Constraints

- The kernel is `no_std`; this plan touches Rust only for string literals (`src/kernel/cli.rs`), doc comments (`src/drivers/{hdptx_rk3588,vop2_rk3588,usb_uvc,hdmi_rx_rk3588,video_source}.rs`, `src/kernel/ota.rs`) and `build.rs` (host std). No new kernel logic, no new feature flags, no danger flags (`npu-high-dram-model-heap`, `smp-secondary-tasks`, `*-stub-blobs`) anywhere.
- `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/ISO27001_SOA.md`, `docs/compliance/IEC62304_TRACEABILITY.csv`, `docs/compliance/RISK_TREATMENT_PLAN.md` and every `<!-- BEGIN GENERATED: … -->` block are generated. Never hand-edit them; edit `docs/compliance/UCF_CONTROLS.yaml` / `risks.yaml` and run `python3 tools/compliance/ucf_export.py --emit` (or `tools/compliance/test_inventory.py --emit`, `tools/docs/doc_truth.py --emit` for their blocks).
- Keep the literal strings the production-readiness script greps: `docs/PRODUCTION_READINESS.md` must keep `Status:** Blocked`; `README.md` must keep a link to `docs/PRODUCTION_READINESS.md` (`scripts/production-readiness-checks.sh:127-133`).
- Preserve compliance-traceability headers (framework citations at the top of `SECURITY.md`, `clippy.toml`, `deny.toml`, workflow files, `docs/deployment/*.md`); new gate code cites SOC2 CC2.2/CC4.1, ISO 27001 A.5.37, IEC 62304 §5.8.8/§8.1.2, ISO 13485 §4.2.4, IEC 81001-5-1 §7.2.
- Comments are dense, dated (2026-09-29) and say why. Keep existing dated incident notes intact when editing near them.
- Host tests are `unittest` scripts run as `python3 tests/python/<file>.py` (pattern of `tests/python/test_flash_device.py`); they need only Python 3.11 + PyYAML. No `cargo`/`make` target is needed to run them.
- QEMU checks follow the `test-pip-cli` pattern (Makefile:3858-3900): provisioned-hmac seed, `build-with-micropython`, serial FIFOs, grep the transcript.
- The working tree carries other people's staged changes in `HANDBOOK.md`, `README.md`, `AGENTS.md`, `Cargo.toml`, `Makefile`, `src/kernel/cli.rs`, `micropython_port/nexusai_mp.c`, `micropython_port/gen_headers.py`, `src/drivers/{hdmi_rx_rk3588,usb_uvc,vop2_rk3588}.rs`. Task 0 is a hard gate: never commit a file whose staged diff is not yours; always commit with explicit paths.
- No task claims board evidence it did not collect. Board-only facts are written as "board-verify" and collected in the batch at the end.
- Commit messages: conventional commits, each ending with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Hand-edited generated views.** A `COMPLIANCE_*_CONTROLS.md` or `ISO27001_SOA.md` edited to read better than the YAML (this is the state of the tree today: seven of ten generated files differ from a fresh render of `UCF_CONTROLS.yaml`, verified 2026-09-29 by rendering into a scratch directory) must fail `ucf_export.py --check` on every push, not only on compliance-path pushes → Task 1 test `test_hand_edited_view_fails` and `test_generated_block_markers_missing_fails`.
2. **Upgrade without cleanup.** A control flipped to `implemented` while its `automation_status`, implementation prose or evidence still says planned → Task 1 tests `test_implemented_with_planned_automation_fails`, `test_implemented_with_planned_prose_fails`, `test_planned_evidence_tag_on_implemented_fails`, `test_planned_tag_on_existing_path_fails`.
3. **Code-only rename breaks evidence.** A PR that renames or deletes a cited source file without touching `docs/compliance/**` (brace-expanded and glob citations included) → Task 1 tests `test_missing_evidence_path_fails`, `test_brace_expansion_checks_every_alternative`, `test_glob_citation_needs_a_match`, `test_build_outputs_are_not_checked`; Task 6 moves the gate into the unfiltered `ci.yml` job.
4. **Corrected claim re-introduced.** Someone restores "No DNS support", "page-table-per-process", `/root.device.v1`, "125/125" or "C-FIND supported" in a later edit → Task 7 `test_stale_claim_regression_fails`, Task 13 `test_medical_cli_truth.py`, Task 18 `test_pass_claims_forbidden`.
5. **Names that do not exist.** Control IDs (`TEST-001`, multi-segment `ACCESS-REVIEW-001`) while crypto names like `HMAC-SHA-256` or risk IDs `R-007` must not be flagged; FFI attributes (`_agent.record_action`), FFI modules (`_cellular`), gRPC paths, `make` targets, SIEM action names → Task 1 `test_unknown_control_id_fails` / `test_non_control_tokens_ignored` / `test_multisegment_id_is_one_token`; Task 7 `test_grpc_path_not_served_fails`, `test_ffi_attr_missing_fails`, `test_ffi_module_missing_fails`, `test_make_target_missing_fails`, `test_siem_unknown_action_fails`.

## Findings covered

| Finding | Sev | Status in current tree (verified 2026-09-29) | Task(s) |
|---|---|---|---|
| platform-boot-time-power-v01 | high | confirmed — `docs/compliance/RISK_FILE_14971.md:176-179` credits watchdog + safe-mode reboot; `src/kernel/power.rs:95` `watchdog_init` has no caller in `src/` or `boot/` | 3 |
| storage-fs-ota-20 | medium | confirmed — `docs/deployment/AB_PARTITION_LAYOUT.md:40-44` slot directories; `src/kernel/ota.rs:23-27` TODO(bootloader); `docs/deployment/VERIFIED_BOOT_PER_BOARD.md:93-95` TF-A+U-Boot | 15 |
| storage-fs-ota-v03 | medium | confirmed — UCF DP-001 notes describe `disk_crypto.rs` deterministic nonce; `grep disk_crypto:: src` = 0 callers; `disk_crypto.rs:17-24` says that design was abandoned | 2, 4 |
| audit-logging-observability-12 | medium | confirmed (doc half) — `HANDBOOK.md:363` `audit tail` / `audit_log_export()`; real export is `_audit.export()` (`nexusai_mp.c:4643`); no `audit` CLI. CLI/host verifier → AUDIT | 8 (+ handoff AUDIT) |
| audit-logging-observability-14 | medium | confirmed — `docs/api/openapi.yaml:294-416` six unregistered routes; `mgmt_api::init()` has zero callers so no route is served at all; hard-coded status fields `mgmt_api.rs:220-243` → AUDIT | 11 (+ handoff AUDIT) |
| audit-logging-observability-15 | medium | confirmed — `SIEM_ALERT_RULES.md:42-54` `klog_*!` JSON schema; `:278-290` `Login Failure`, `KeyExport`, `level=fatal`; `logging.rs:26-40,381-384` | 17 |
| ai-runtime-12 | low | confirmed — `docs/architecture/llm-runtime.md:129-135` | 14 |
| ai-runtime-21 | low | confirmed — `cli.rs` help table (`llm paging/resident/quant/planner/priority/sampling`, around `cli.rs:3812-3848`) absent from HANDBOOK/README/llm-runtime.md | 14 |
| agent-control-plane-10 | high | confirmed — `SECURITY.md:92` and `:103` "no untrusted code execution"; `micropython_port/agent_os.py:836` `exec(source, ns)` | 4, 9 |
| agent-control-plane-17 | medium | confirmed and wider — `docs/agent-resources/{recipes,policy,planning,instructions,kernel-api}.md` cite `_agent.record_action`, `queue_background_*`, `_smart_auth.step_up`, `_net.is_up`, `_memory.put`, `_fhir.observation`, `_webhook.deliver`, `_dicom.read`, `_time.now_secs`, … none registered in `nexusai_mp.c` | 12 |
| python-runtime-gui-08 | medium | confirmed (doc half) — `docs/python_api/README.md:164-166`, `docs/development/APP_DEVELOPMENT.md:92-93`; `mpconfigport.h:74-78` disables MATH/IO/STRUCT/COLLECTIONS; ROM level CORE (`third_party/micropython/py/mpconfig.h:96`) keeps json/re/hashlib/binascii/random off. Enabling them → PYGUI | 12 |
| python-runtime-gui-22 | medium | confirmed — `HANDBOOK.md:49-50` and `:72` | 8 |
| python-runtime-gui-v01 | medium | confirmed — `os_module_globals_table` has no `shell`; `pip.py:130`, `cloud.py:29,109,130` call `_os.shell`/`read_file`/`write_file`; `docs/python_api/{pip,cloud,grpc}.md` document them | 12 |
| python-runtime-gui-v03 | medium | confirmed — UCF SBX-001 `implemented` with `automation_status: planned`, "Planned:" prose, `src/kernel/sandbox.rs (planned)` | 1, 2 |
| drivers-hardware-04 | medium | confirmed — `README.md:116` presents HDMI-RX capture as working; `hdmi_rx_rk3588.rs:7-8,16-25` BOOT-UNVERIFIED | 10, 16 |
| drivers-hardware-11 | low | confirmed — `hdptx_rk3588.rs:13-22` TODO banner while `:315-321` calls `cru_rk3588::enable_hdptx0()`; `vop2_rk3588.rs:11-16`; `usb_uvc.rs:22` vs `set_mode` at `:2287` | 16 |
| board-support-19 | low | confirmed — `VERIFIED_BOOT_PER_BOARD.md:81-82` `rp1_attest`; `:130` Ventuno Q "Renesas R-Car"; no 5B section at all | 15 |
| medical-protocols-compliance-15 | high | confirmed — risk file cites TEST-001/002, AUTH-001, APP-001, CHG-001, SUP-001/002, LOG-002, VULN-001 (RISK_FILE lines 120-372); hazards H-01..H-08 only; hazard evaluation of new hazards → COMPLY | 1, 3 (+ handoff COMPLY) |
| medical-protocols-compliance-17 | medium | confirmed — `READINESS_ASSESSMENT.md:15,22` git/CI/"27/44"; §4.3 `LOG-004`, `NET-002`, `BACKUP-001`, `THREAT-002`, `ACCESS-REVIEW-001`, `CR-009`, `DLP-001`; THREAT_MODEL AS-2 omits 8443/11112/11073; CONFIG_MGMT_PLAN missing → COMPLY | 4, 5 |
| medical-protocols-compliance-v01 | medium | confirmed — `THREAT_MODEL.md:207-208` AEAD tag; `fs.rs:85-95` unauthenticated XOR; also `RISK_FILE_14971.md` H-02 measure 1 | 3, 4, 9 |
| medical-protocols-compliance-v05 | low | confirmed — `HANDBOOK.md:461` "11112 (IANA dicom-tls)" | 13 |
| testing-ci-release-05 | high | confirmed — `docs/compliance/COMPLIANCE_TEST_PLAN.md:760-797` 125/125, `cargo test --lib`, tarpaulin; 42 named tests, 3 exist (`test_crc32_consistency` in unmounted `crypto.rs`; `test_image_creation`, `test_pixel_access` in unmounted `medimg.rs`) | 18 |
| testing-ci-release-11 | medium | confirmed — UCF AC-002 evidence `tests/integration/mfa_required.rs` (no such dir); checker validates only `current_state.references` (`ucf_export.py:78-79`) | 1, 2, 6 |
| testing-ci-release-19 | medium | confirmed — `Cargo.toml:3` 0.1.0; tags to `v0.6.1-api-docs`; `branding.yaml:16,101`; no CHANGELOG | 19 |
| testing-ci-release-21 | low | confirmed — `SECURITY.md:88` mTLS tests row; `AGENTS.md:82,141` submodule (no `.gitmodules`, 0 tracked files); UCF FUZZ-001 note; `docs/CODE_REVIEW_REPORT.md:34` "110 tests" | 2, 9, 18 |
| testing-ci-release-v05 | medium | confirmed — UCF LOG-001 implemented/automated; `tests/kernel_unit_tests.rs:1954` stubs `kernel::audit` | 2 (+ handoff CI) |
| documentation-dx-06 | high | confirmed — duplicate of testing-ci-release-19; plus `mgmt_api.rs:227` CARGO_PKG_VERSION, `openapi.yaml:4` 1.0.0, `PRODUCTION_DEPLOY.md:3` "Version: 1.1" | 19 |
| documentation-dx-01 | medium | confirmed — `README.md:1` "(MVP Bootstrap)", `:68-69`, `:1138`; `docs/architecture/system-overview.md:1,18` | 10 |
| documentation-dx-03 | medium | confirmed — `openapi.yaml:12,36`, `docs/api/README.md:26,42`, `QUICKSTART.md:51-184` use 443; `https.rs:44` 8443; `QUICKSTART.md:51` gRPC health over HTTPS | 11 |
| documentation-dx-04 | medium | confirmed — `SECURITY.md:90` "No DNS support"; `SECURITY.md:87` OTA-state row stale | 4, 9 |
| documentation-dx-13 | medium | confirmed — `HANDBOOK.md:160,1184,1342,1350,1390,1498,1020` | 8, 12 |
| documentation-dx-14 | medium | confirmed — `docs/ondevice_handbook/medical.md:22-27`; `cli.rs` `medical` strings | 13 |
| documentation-dx-15 | medium | confirmed — `README.md:93-97,108,90`; `docs/wifi-implementation.md:4` | 10 |
| documentation-dx-v01 | medium | confirmed — 11/44 controls `implemented` + `automation_status: planned`; 4 more (AC-003, CR-007, PRIV-001, PRIV-002) carry "planned" prose; `SDLC-004` cites `.github/workflows/security.yml`; generated views drifted from YAML | 1, 2, 6 |
| documentation-dx-v02 | medium | confirmed — `THREAT_MODEL.md:180,357`; `webhook.rs:190,234` only | 4, 8 |
| documentation-dx-16 | low | confirmed — `READINESS_ASSESSMENT.md:15-17,154-155`; `README.md:34` "current state per framework" | 5, 10 |
| documentation-dx-20 | low | confirmed in part — `src/*.bak/.orig` are untracked (verifier correction); 65 tracked root stray files; `docs/aarch64-kvm.md:22` `/memories/`; 11 broken relative links outside `docs/superpowers`; no docs index, no link gate | 8, 20 |
| documentation-dx-v03 | low | partially-fixed — `openapi.json` now equals `openapi.yaml` (verified by loading both); still no generator and `docs/api/README.md:347` claims generation | 11 |
| APPX:documentation-dx-v04 | medium | confirmed — `docs/PRODUCTION_DEPLOY.md:283,288,290` (`audit log`, `OTA_ROLLBACK`, `ota show-error`) and `:156,161,170` (`ota verify`, `ota show-log`, `audit log ssh-recent`); `cli.rs` `ota` accepts `status` / `fetch` only | 9 |
| APPX:networking-v05 | medium | confirmed — `docs/PRODUCTION_READINESS.md` has no networking blocker; `SECURITY.md:81-93` only "No DNS support" | 9 |
| APPX:python-runtime-gui-v02 | medium | confirmed — `gen_headers.py` MODULES omits sklearn/skimage/cellular/audio/medimage; `docs/python_api/README.md:90,109,124-125,143`; `docs/ondevice_handbook/python.md:25-26` | 12 |
| APPX:documentation-dx-v05 | low | confirmed — `README.md:917-918,943` `/root.device.v1…`, `/root.audit.v1…`; `grpc.rs:556-602` serves `/nexusai.…` | 10 |
| APPX:medical-protocols-compliance-v05 | low | confirmed — `cli.rs` strings "POST Observations", "Sends ORU^R01", "C-FIND supported", "GraphQL mutations", "sample Observation -> POST" | 13 |
| APPX:testing-ci-release-v03 | low | partially-fixed — `ucf_export.py --check` already validates `current_state.references` on every push via `ci.yml` job `ucf-drift`; the generated-view drift check lives only in path-filtered `compliance.yml`, and the views have in fact drifted | 1, 6 |

## Contracts

**Produces — C-UCFCHECK (owner TRUTH).** After Task 6, in `tools/compliance/ucf_export.py`:

```python
RULES: tuple[str, ...] = ("status", "evidence", "dupkeys", "views", "ids", "riskxref")
def validate_ucf(ucf: dict, root: Path = REPO_ROOT) -> list[str]            # baseline schema/id/reference checks
def check_status_consistency(ucf: dict) -> list[str]                       # rule "status"
def check_evidence_paths(ucf: dict, root: Path) -> list[str]               # rule "evidence"
def check_duplicate_keys(root: Path) -> list[str]                          # rule "dupkeys"
def check_generated_views(ucf: dict, risks: dict, root: Path) -> list[str] # rule "views"
def check_control_id_citations(ucf_ids: set[str], root: Path) -> list[str]# rule "ids"
def check_risk_xref(risks: dict, root: Path) -> list[str]                  # rule "riskxref"
def render_views(ucf: dict, risks: dict) -> dict[str, str]                 # relpath -> text
def emit_views(ucf: dict, risks: dict, root: Path) -> list[str]            # writes views + GENERATED_BLOCKS
def splice_block(text: str, name: str, body: str) -> str | None
GENERATED_BLOCKS: tuple[tuple[str, str, Callable[[dict], str]], ...]       # (relpath, block name, renderer)
def main(argv: list[str] | None = None) -> int
```

CLI: `python3 tools/compliance/ucf_export.py --check` runs baseline + all six rules and exits 1 on any error; `--rule NAME` (repeatable) narrows to named rules; `--emit` validates (all rules except `views`) then writes. The contract as sketched in the program ("fails on control status/text disagreement and on evidence paths that do not exist") is kept; it is widened with `dupkeys`, `views`, `ids`, `riskxref` because the current tree violates each of them. Every workstream that changes what a control can truthfully claim edits `docs/compliance/UCF_CONTROLS.yaml`, runs `--emit`, and commits the regenerated views in the same commit; `--check` is the CI gate.

**Produces — doc_truth gate (owner TRUTH, used by every doc-touching workstream).** `tools/docs/doc_truth.py`:

```python
CHECKS: tuple[str, ...] = ("stale-claims", "make-targets", "private-paths", "links",
                           "grpc-paths", "openapi", "ffi-attrs", "siem-schema", "version",
                           "llm-verbs")                     # "llm-verbs" added by Task 14
DEFAULT_CHECKS: tuple[str, ...]              # grows task by task; all ten after Task 19
STALE_CLAIMS: list[tuple[str, str, str]]     # (relpath, regex, finding id) — must NOT match
REQUIRED_CLAIMS: list[tuple[str, str, str]]  # (relpath, regex, finding id) — must match
def run_checks(root: Path, only: set[str] | None = None) -> list[str]
def emit(root: Path) -> None                 # openapi.json + ffi-surface block + llm-verbs block
def splice(text: str, name: str, body: str) -> str | None
def render_ffi_block(root: Path) -> str      # Task 12
def render_llm_verbs(root: Path) -> str      # Task 14
def main(argv: list[str] | None = None) -> int   # --check [--only NAME]... [--all] | --emit
```

A workstream that fixes a capability updates the matching `STALE_CLAIMS`/`REQUIRED_CLAIMS` rows in the same commit (for example NET removes the "ping cannot reach off-link hosts" required claim when routing lands).

**Produces — test inventory (owner TRUTH).** `tools/compliance/test_inventory.py` with `render_status_block(root: Path, plan_text: str) -> str`, `--check` / `--emit`; COMPLY's SRS/traceability work consumes its inventory.

**Consumes — C-AUDITSHIM (owner CI)** by reference only: UCF LOG-001 is set to `semi-automated` here and returns to `automated` when CI lands the recording audit shim and a test that asserts emitted entries (handoff below). No code dependency.

## File Structure

| File | Action | Responsibility |
|---|---|---|
| `tools/compliance/ucf_export.py` | Modify (whole file, currently 280 lines) | UCF validation (baseline + six strict rules), view rendering/emission, generated-block splicing |
| `tests/python/test_ucf_export.py` | Create | Host tests for every ucf_export rule |
| `docs/compliance/UCF_CONTROLS.yaml` | Modify | Truthful status/automation/implementation/evidence/notes for 25 controls; `meta.reviewed` |
| `COMPLIANCE_{SOC2,ISO27001,ISO27701,ISO13485,IEC62304,IEC81001-5-1,HIPAA}_CONTROLS.md`, `docs/compliance/{ISO27001_SOA.md,IEC62304_TRACEABILITY.csv,RISK_TREATMENT_PLAN.md}` | Regenerate only | Generated cross-walks |
| `docs/compliance/RISK_FILE_14971.md` | Modify | H-02/H-03/H-05/H-06 measures, real UCF IDs, §10 titles, identified hazards H-09..H-15 |
| `docs/compliance/THREAT_MODEL.md` | Modify | v2.1: listener surface, DNS, agent code execution, at-rest cipher, server-pin control, real IDs |
| `docs/compliance/{READINESS_ASSESSMENT,CRYPTO_MODULE_STATEMENT,KEY_CEREMONY,DPIA_TEMPLATE,INHERITANCE_API_SPEC}.md`, `docs/compliance/specs/SP2-CR006-key-wrap.md` | Modify | Real control IDs; READINESS snapshot banner + generated status block |
| `.github/workflows/ci.yml`, `.github/workflows/compliance.yml`, `.pre-commit-config.yaml` | Modify | Run the gates on every push |
| `tools/docs/doc_truth.py` | Create | Documentation drift gate |
| `tests/python/test_doc_truth.py` | Create | Host tests for doc_truth checks |
| `HANDBOOK.md` | Modify | Remove private paths and false claims |
| `SECURITY.md`, `docs/PRODUCTION_READINESS.md`, `docs/PRODUCTION_DEPLOY.md` | Modify | Known limitations, blockers 7-12, real recovery commands |
| `README.md`, `AGENTS.md`, `docs/architecture/system-overview.md`, `docs/wifi-implementation.md` | Modify | Maturity labels, real gRPC paths, current FS, 5B networking truth |
| `docs/api/{README.md,QUICKSTART.md,openapi.yaml,openapi.json,schema.graphql}`, `docs/MGMT_CHANNELS.md` | Modify | Served-vs-specified truth, port 8443, generated JSON |
| `docs/agent-resources/{kernel-api,recipes,policy,planning,instructions}.md`, `docs/python_api/{README,pip,cloud,grpc,wlan,cellular}.md`, `docs/development/APP_DEVELOPMENT.md`, `docs/ondevice_handbook/python.md` | Modify | Only real FFI names; stdlib truth; shims not in image |
| `micropython_port/pip.py`, `micropython_port/cloud.py` | Modify | Fail loudly (`NotImplementedError`) instead of `AttributeError` on the missing `_os.shell` |
| `tests/python/test_python_shim_truth.py` | Create | CPython test for the two shims |
| `docs/ondevice_handbook/medical.md`, `src/kernel/cli.rs` (7 string literals) | Modify | Codec vs listener capability wording |
| `tests/python/test_medical_cli_truth.py` | Create | Regression grep for the medical strings |
| `docs/architecture/llm-runtime.md` | Modify | Current limits + full `llm` verb reference |
| `docs/deployment/AB_PARTITION_LAYOUT.md`, `docs/deployment/VERIFIED_BOOT_PER_BOARD.md`, `src/kernel/ota.rs` (header comment) | Modify | Describe the BCB/skeleton mechanism that exists |
| `src/drivers/{hdptx_rk3588,vop2_rk3588,usb_uvc,hdmi_rx_rk3588}.rs` | Modify (comments only) | Dated verification status banners |
| `docs/compliance/SIEM_ALERT_RULES.md` | Modify | Rules against the real AuditAction / logging schema |
| `tools/compliance/test_inventory.py`, `tests/python/test_test_inventory.py` | Create | Test-plan execution status from the real inventory |
| `docs/compliance/COMPLIANCE_TEST_PLAN.md`, `docs/CODE_REVIEW_REPORT.md` | Modify | Unexecuted status, real commands |
| `Cargo.toml`, `branding.yaml`, `build.rs`, `CHANGELOG.md` (create), `docs/development/releases.md` | Modify/Create | One firmware version identity |
| `docs/README.md` (create), `docs/aarch64-kvm.md`, `docs/GUI_PYTHON_TESTING.md`, `docs/gui_widget_screenshot_comparison.md`, tracked root stray files | Modify/Create/Delete | Docs index, broken links, hygiene |
| `Makefile` | Modify | `test-doc-truth`, `test-python-shim-truth` targets |

---

### Task 0: Preflight — isolate this work from in-flight staged changes

**Files:** none modified. **Interfaces:** none.

- [ ] **Step 1: List staged paths that this plan also edits**

```bash
cd /path/to/nexusai-os
git diff --cached --name-only | grep -xF -f <(printf '%s\n' HANDBOOK.md README.md AGENTS.md Cargo.toml Makefile build.rs branding.yaml SECURITY.md src/kernel/cli.rs src/kernel/ota.rs src/drivers/hdptx_rk3588.rs src/drivers/vop2_rk3588.rs src/drivers/usb_uvc.rs src/drivers/hdmi_rx_rk3588.rs micropython_port/pip.py micropython_port/cloud.py micropython_port/nexusai_mp.c micropython_port/gen_headers.py .github/workflows/ci.yml .github/workflows/compliance.yml .pre-commit-config.yaml docs/compliance/UCF_CONTROLS.yaml)
```

Expected on 2026-09-29: `AGENTS.md Cargo.toml HANDBOOK.md Makefile README.md src/drivers/hdmi_rx_rk3588.rs src/drivers/usb_uvc.rs src/drivers/vop2_rk3588.rs src/kernel/cli.rs` (others may have landed since).

- [ ] **Step 2: Stop if any listed path is non-empty and ask the owner** to commit or shelve that work first (Open decision 1). Do not `git stash`, `reset` or `checkout` anything. When the list is empty, continue.

- [ ] **Step 3: Create the working branch**

```bash
git switch -c truth/2026-09-29-compliance-doc-truth
```

Expected: `Switched to a new branch 'truth/2026-09-29-compliance-doc-truth'`. From here on every commit names its paths explicitly (`git commit -m … -- <paths>` is not used; stage with `git add <paths>` and verify with `git diff --cached --name-only` before each commit).

---

### Task 1: Strict UCF checker rules (behind `--strict` / `--rule`)

**Files:**
- Modify: `tools/compliance/ucf_export.py` (replace whole file; current 280 lines)
- Create: `tests/python/test_ucf_export.py`

**Interfaces:** Produces the C-UCFCHECK functions listed in Contracts. In this task the new rules run only with `--strict` or `--rule NAME`; plain `--check`/`--emit` behave as today (baseline only), so CI stays green until Task 6.

- [ ] **Step 1: Write the failing tests** — create `tests/python/test_ucf_export.py`:

```python
#!/usr/bin/env python3
"""Host tests for tools/compliance/ucf_export.py strict rules (TRUTH, 2026-09-29).

Each test builds a throw-away repo root with a minimal UCF + risks YAML and
the files the fixture controls cite, then calls the rule functions with that
root. Frameworks: SOC2 CC4.1, ISO 27001 9.1, IEC 81001-5-1 §9.5.
"""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "compliance"))
import ucf_export  # noqa: E402


def control(cid="SDLC-900", status="implemented", automation="automated",
            implementation="As built: tools/x.py runs in CI.",
            evidence=("tools/x.py",), test_procedure="Run tools/x.py.",
            notes="", references=("tools/x.py",)):
    return {
        "id": cid, "title": "t", "family": "f", "type": "preventive",
        "owner": "o", "description": "d", "frameworks": {"soc2": ["CC1.1"]},
        "implementation": implementation, "test_procedure": test_procedure,
        "evidence_artifact": list(evidence), "frequency": "continuous",
        "automation_status": automation, "customer_inheritable": False,
        "current_state": {"status": status, "notes": notes,
                          "references": list(references)},
    }


class Repo:
    def __init__(self, controls, risks=None, files=("tools/x.py",)):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        for rel in files:
            p = self.root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("x\n")
        (self.root / "docs/compliance").mkdir(parents=True, exist_ok=True)
        # Task 5 registers a generated block in READINESS_ASSESSMENT.md;
        # fixture repos carry its markers so emit/check work before and after.
        (self.root / "docs/compliance/READINESS_ASSESSMENT.md").write_text(
            "<!-- BEGIN GENERATED: ucf-status-summary -->\n"
            "<!-- END GENERATED: ucf-status-summary -->\n")
        self.ucf = {"meta": {"version": "t", "reviewed": "2026-09-29"},
                    "controls": controls}
        self.risks = {"risks": risks or []}
        (self.root / ucf_export.UCF_REL).write_text(
            yaml.safe_dump(self.ucf, sort_keys=False))
        (self.root / ucf_export.RISKS_REL).write_text(
            yaml.safe_dump(self.risks, sort_keys=False))

    def write(self, rel, text):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def close(self):
        self._tmp.cleanup()


class StatusRule(unittest.TestCase):
    def test_implemented_with_planned_automation_fails(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(automation="planned")]})
        self.assertTrue(any("automation_status is 'planned'" in e for e in errs), errs)

    def test_implemented_with_planned_prose_fails(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(implementation="Planned: src/kernel/x.rs.")]})
        self.assertTrue(any("implementation text still says 'planned'" in e for e in errs), errs)

    def test_planned_evidence_tag_on_implemented_fails(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(evidence=("src/kernel/x.rs (planned)",))]})
        self.assertTrue(any("tagged (planned)" in e for e in errs), errs)

    def test_partial_control_may_say_planned(self):
        errs = ucf_export.check_status_consistency(
            {"controls": [control(status="partial", automation="planned",
                                  implementation="Planned: more work.")]})
        self.assertEqual(errs, [])


class EvidenceRule(unittest.TestCase):
    def test_missing_evidence_path_fails(self):
        repo = Repo([control(evidence=("tests/integration/mfa_required.rs",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertIn("SDLC-900: evidence_artifact cites missing path tests/integration/mfa_required.rs", errs)
        finally:
            repo.close()

    def test_planned_missing_path_allowed_on_partial(self):
        repo = Repo([control(status="partial", automation="planned",
                             evidence=("tools/traceability.py (planned)",))])
        try:
            self.assertEqual(ucf_export.check_evidence_paths(repo.ucf, repo.root), [])
        finally:
            repo.close()

    def test_planned_missing_path_rejected_on_implemented(self):
        repo = Repo([control(evidence=("tools/traceability.py (planned)",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertTrue(any("missing path tools/traceability.py" in e for e in errs), errs)
        finally:
            repo.close()

    def test_planned_tag_on_existing_path_fails(self):
        repo = Repo([control(status="partial", automation="planned",
                             evidence=("tools/x.py (planned)",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertTrue(any("tags existing path tools/x.py as (planned)" in e for e in errs), errs)
        finally:
            repo.close()

    def test_brace_expansion_checks_every_alternative(self):
        repo = Repo([control(notes="src/kernel/sandbox/{capability,manifest}.rs")],
                    files=("tools/x.py", "src/kernel/sandbox/capability.rs"))
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertEqual(errs, ["SDLC-900: current_state.notes cites missing path src/kernel/sandbox/manifest.rs"])
        finally:
            repo.close()

    def test_glob_citation_needs_a_match(self):
        repo = Repo([control(evidence=("fuzz/fuzz_targets/*.rs",))])
        try:
            errs = ucf_export.check_evidence_paths(repo.ucf, repo.root)
            self.assertTrue(any("fuzz/fuzz_targets/*.rs" in e for e in errs), errs)
            repo.write("fuzz/fuzz_targets/a.rs", "x")
            self.assertEqual(ucf_export.check_evidence_paths(repo.ucf, repo.root), [])
        finally:
            repo.close()

    def test_build_outputs_are_not_checked(self):
        repo = Repo([control(evidence=("dist/sbom/*/spdx.json",))])
        try:
            self.assertEqual(ucf_export.check_evidence_paths(repo.ucf, repo.root), [])
        finally:
            repo.close()


class DupKeyRule(unittest.TestCase):
    def test_duplicate_key_detected(self):
        repo = Repo([control()])
        try:
            text = (repo.root / ucf_export.UCF_REL).read_text()
            text = text.replace("  frequency: continuous\n",
                                "  frequency: continuous\n  frequency: quarterly\n", 1)
            repo.write(ucf_export.UCF_REL, text)
            errs = ucf_export.check_duplicate_keys(repo.root)
            self.assertTrue(any("duplicate key 'frequency'" in e for e in errs), errs)
        finally:
            repo.close()


class ViewsRule(unittest.TestCase):
    def test_emit_then_check_is_clean(self):
        repo = Repo([control()])
        try:
            self.assertEqual(ucf_export.emit_views(repo.ucf, repo.risks, repo.root), [])
            self.assertEqual(ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root), [])
        finally:
            repo.close()

    def test_hand_edited_view_fails(self):
        repo = Repo([control(status="partial", automation="planned")])
        try:
            ucf_export.emit_views(repo.ucf, repo.risks, repo.root)
            view = repo.root / "docs/compliance/COMPLIANCE_SOC2_CONTROLS.md"
            view.write_text(view.read_text().replace("| partial |", "| implemented |"))
            errs = ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root)
            self.assertTrue(any(e.startswith("docs/compliance/COMPLIANCE_SOC2_CONTROLS.md: differs") for e in errs), errs)
        finally:
            repo.close()

    def test_generated_block_markers_missing_fails(self):
        repo = Repo([control()])
        saved = ucf_export.GENERATED_BLOCKS
        try:
            ucf_export.GENERATED_BLOCKS = (("docs/x.md", "demo", lambda u: "body"),)
            repo.write("docs/x.md", "no markers here\n")
            errs = ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root)
            self.assertTrue(any("missing '<!-- BEGIN GENERATED: demo -->'" in e for e in errs), errs)
            repo.write("docs/x.md", "a\n<!-- BEGIN GENERATED: demo -->\nold\n<!-- END GENERATED: demo -->\nb\n")
            ucf_export.emit_views(repo.ucf, repo.risks, repo.root)
            self.assertIn("\nbody\n", (repo.root / "docs/x.md").read_text())
            self.assertEqual(ucf_export.check_generated_views(repo.ucf, repo.risks, repo.root), [])
        finally:
            ucf_export.GENERATED_BLOCKS = saved
            repo.close()

    def test_splice_block(self):
        text = "x\n<!-- BEGIN GENERATED: n -->\nold\n<!-- END GENERATED: n -->\ny\n"
        self.assertEqual(ucf_export.splice_block(text, "n", "new"),
                         "x\n<!-- BEGIN GENERATED: n -->\nnew\n<!-- END GENERATED: n -->\ny\n")
        self.assertIsNone(ucf_export.splice_block("x\n", "n", "new"))


class IdsRule(unittest.TestCase):
    def _run(self, text):
        repo = Repo([control(cid="SDLC-006"), control(cid="LOG-003")])
        try:
            repo.write("docs/compliance/RISK_FILE_14971.md", text)
            return ucf_export.check_control_id_citations({"SDLC-006", "LOG-003"}, repo.root)
        finally:
            repo.close()

    def test_unknown_control_id_fails(self):
        errs = self._run("| H-03 | TEST-001, LOG-003 |\n")
        self.assertEqual(errs, ["docs/compliance/RISK_FILE_14971.md:1: cites 'TEST-001', which is not a control in UCF_CONTROLS.yaml"])

    def test_non_control_tokens_ignored(self):
        self.assertEqual(self._run("HMAC-SHA-256, AES-256, R-007, H-03, R-KEY-001, REQ-CRYPTO-001, IEC62304-CLASS-001, SDLC-006\n"), [])

    def test_multisegment_id_is_one_token(self):
        errs = self._run("ACCESS-REVIEW-001\n")
        self.assertEqual(len(errs), 1)
        self.assertIn("'ACCESS-REVIEW-001'", errs[0])


class RiskXrefRule(unittest.TestCase):
    def test_title_and_flag_must_match_risks_yaml(self):
        risks = [{"id": "R-007", "title": "AES key compromise via memory dump (no HSM, no FDE)",
                  "asset": "a", "threat": "t", "vulnerability": "v", "likelihood": 2,
                  "impact": 3, "inherent": 6, "residual": 4, "treatment": "mitigate",
                  "owner": "o", "status": "open", "patient_safety": False}]
        repo = Repo([control()], risks=risks)
        try:
            repo.write("docs/compliance/RISK_FILE_14971.md",
                       "| R-007 — RBAC weakness | false | H-02 |\n")
            errs = ucf_export.check_risk_xref(repo.risks, repo.root)
            self.assertTrue(any("title 'RBAC weakness'" in e for e in errs), errs)
            repo.write("docs/compliance/RISK_FILE_14971.md",
                       "| R-007 — AES key compromise via memory dump (no HSM, no FDE) | **true** | H-02 |\n")
            errs = ucf_export.check_risk_xref(repo.risks, repo.root)
            self.assertTrue(any("patient_safety column" in e for e in errs), errs)
            repo.write("docs/compliance/RISK_FILE_14971.md",
                       "| R-007 — AES key compromise via memory dump (no HSM, no FDE) | false | H-02 |\n")
            self.assertEqual(ucf_export.check_risk_xref(repo.risks, repo.root), [])
        finally:
            repo.close()


class MainEntry(unittest.TestCase):
    def test_strict_check_exit_codes(self):
        repo = Repo([control(automation="planned")])
        try:
            ucf_export.emit_views(repo.ucf, repo.risks, repo.root)
            self.assertEqual(ucf_export.main(["--check", "--root", str(repo.root)]), 0)
            self.assertEqual(ucf_export.main(["--check", "--strict", "--root", str(repo.root)]), 1)
            self.assertEqual(ucf_export.main(["--check", "--rule", "evidence", "--root", str(repo.root)]), 0)
        finally:
            repo.close()


if __name__ == "__main__":
    unittest.main()
```

- [ ] **Step 2: Run it and watch it fail**

Run: `python3 tests/python/test_ucf_export.py`
Expected: `AttributeError: module 'ucf_export' has no attribute 'check_status_consistency'` (errors in every class), final line `FAILED (errors=…)`.

- [ ] **Step 3: Replace `tools/compliance/ucf_export.py` with the following**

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
    every block in GENERATED_BLOCKS, spliced between
    `<!-- BEGIN GENERATED: <name> -->` / `<!-- END GENERATED: <name> -->`

Validates (--check exits non-zero on failure):
    baseline (always):
    - YAML schema (required keys present, types correct)
    - Cross-references (every control id referenced in risks.yaml exists in UCF)
    - No duplicate ids
    - current_state.references of implemented controls exist on disk
    strict rules (2026-09-29 truth pass, docs/OS_GAP_REVIEW_2026-09-29.md
    documentation-dx-v01, python-runtime-gui-v03, testing-ci-release-11,
    medical-protocols-compliance-15/17; selected with --strict or --rule):
    - status   : an `implemented` control may not keep automation_status
                 `planned`, 'planned' implementation prose or '(planned)'
                 evidence tags — the UCF had 11/44 controls contradicting
                 themselves and the old check passed all of them.
    - evidence : every repo path cited in evidence_artifact, test_procedure,
                 implementation, current_state.notes/references exists
                 (brace alternatives and globs included). A missing path is
                 tolerated only when tagged '(planned)' on a non-implemented
                 control; '(planned)' on an existing path is stale.
                 `tests/integration/mfa_required.rs` sat in AC-002 as
                 evidence for months because only `references` was checked.
    - dupkeys  : no duplicate mapping keys (PyYAML silently keeps the last).
    - views    : every generated file/block equals a fresh render. On
                 2026-09-29 seven of ten generated files had been hand
                 edited away from the YAML; the only drift gate lived in the
                 path-filtered compliance.yml.
    - ids      : control-shaped ids cited by compliance documents exist in
                 the UCF (the risk file cited nine ids that never existed).
    - riskxref : RISK_FILE_14971.md §10 cyber-risk titles and patient_safety
                 flags match risks.yaml.

Frameworks: SOC2 CC4.1+CC4.2, ISO 27001 9.1+9.2 + A.5.37, IEC 81001-5-1 §9.5,
IEC 62304 §8.1.2 (configuration identification of the evidence set).
"""
from __future__ import annotations

import argparse
import csv
import io
import re
import sys
from pathlib import Path
from typing import Callable

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]
UCF_REL = "docs/compliance/UCF_CONTROLS.yaml"
RISKS_REL = "docs/compliance/risks.yaml"
RISK_FILE_REL = "docs/compliance/RISK_FILE_14971.md"
UCF_PATH = REPO_ROOT / UCF_REL
RISKS_PATH = REPO_ROOT / RISKS_REL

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

RULES = ("status", "evidence", "dupkeys", "views", "ids", "riskxref")

# Repo-relative path tokens as they appear in UCF prose. Directory-prefixed
# tokens plus the root-level files the UCF cites by bare name.
PATH_TOKEN_RE = re.compile(
    r"(?<![\w./-])("
    r"(?:\.github|\.cargo|src|docs|tests|tools|scripts|micropython_port|fuzz|boot|"
    r"assets|third_party|dist|target)/[A-Za-z0-9_./*{},-]*[A-Za-z0-9_/*}]"
    r"|(?:Cargo\.toml|Cargo\.lock|Makefile|build\.rs|branding\.yaml|deny\.toml|"
    r"clippy\.toml|\.gitleaks\.toml|\.pre-commit-config\.yaml|rust-toolchain\.toml|"
    r"SECURITY\.md|HANDBOOK\.md|README\.md|CHANGELOG\.md|COMPLIANCE_[A-Z0-9_-]+\.md)"
    r")"
)
# Build outputs are produced per CI run and never tracked.
BUILD_OUTPUT_PREFIXES = ("dist/", "target/")
PLANNED_TAG = "(planned)"
PLANNED_WORD_RE = re.compile(r"\bplanned\b", re.IGNORECASE)
EVIDENCE_FIELDS = ("evidence_artifact", "test_procedure", "implementation")

# Control-shaped ids: one or more upper-case segments then a 3-digit number,
# taken as ONE token so ACCESS-REVIEW-001 / REQ-CRYPTO-001 are not split.
CONTROL_ID_RE = re.compile(
    r"(?<![A-Za-z0-9_-])([A-Z][A-Z0-9]*(?:-[A-Z][A-Z0-9]*)*-\d{3})(?![\w-])")
# First segments that name algorithms, key sizes, hazards (H-), risks (R-),
# groups (G-), threats (T-), test cases (UT-/ST-), requirements (REQ-),
# advisories or document ids — never UCF controls.
NON_CONTROL_ID_PREFIXES = frozenset({
    "AES", "SHA", "HMAC", "PBKDF2", "ECDSA", "KEM", "ML", "REQ", "UCF", "R",
    "H", "G", "T", "UT", "ST", "CVE", "RUSTSEC", "DPIA", "SP", "SP2", "RFC",
    "ISO", "IEC", "IEC62304", "NIST", "CWE", "SIEM", "X",
})
# Documents that cite UCF controls by id. SIEM_ALERT_RULES.md (own rule-id
# namespace AUTH-001…), SOUP_REGISTER.md (REQ- namespace) and the test plan
# (UT-/ST- namespace) are deliberately excluded.
CONTROL_CITING_DOCS = (
    "docs/compliance/RISK_FILE_14971.md",
    "docs/compliance/THREAT_MODEL.md",
    "docs/compliance/READINESS_ASSESSMENT.md",
    "docs/compliance/CRYPTO_MODULE_STATEMENT.md",
    "docs/compliance/KEY_CEREMONY.md",
    "docs/compliance/DPIA_TEMPLATE.md",
    "docs/compliance/INHERITANCE_API_SPEC.md",
    "docs/compliance/ANOMALY_LOG.md",
    "docs/compliance/UCF.md",
    "docs/compliance/IEC62304_SOFTWARE_CLASSIFICATION.md",
    "docs/compliance/POST_MARKET_SURVEILLANCE.md",
    "docs/compliance/LOG_RETENTION_POLICY.md",
    "docs/compliance/VULN_DISCLOSURE.md",
    "docs/compliance/EVIDENCE_FORMAT.md",
    "docs/compliance/DSR_HANDLING.md",
    "docs/compliance/PRIVACY_NOTICE.md",
    "docs/compliance/RISK_REGISTER.md",
    "SECURITY.md",
    "docs/PRODUCTION_READINESS.md",
)
CONTROL_CITING_GLOBS = ("docs/compliance/specs/*.md",)
RISK_XREF_ROW_RE = re.compile(
    r"^\|\s*(R-\d{3})\s+—\s+(.+?)\s*\|\s*(\*\*true\*\*|true|false)\s*\|", re.M)

FRAMEWORK_VIEWS = (
    ("soc2", "SOC2", "docs/compliance/COMPLIANCE_SOC2_CONTROLS.md"),
    ("iso_27001", "ISO/IEC 27001:2022", "docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md"),
    ("iso_27701", "ISO/IEC 27701:2019", "docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md"),
    ("iso_13485", "ISO 13485:2016", "docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md"),
    ("iec_62304", "IEC 62304:2006+A1:2015", "docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md"),
    ("iec_81001_5_1", "IEC 81001-5-1:2021", "docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md"),
    ("hipaa", "HIPAA", "docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md"),
)
# (relpath, block name, renderer(ucf) -> body). Registered by later tasks.
GENERATED_BLOCKS: tuple[tuple[str, str, Callable[[dict], str]], ...] = ()


def load_yaml(path: Path) -> dict:
    with path.open() as f:
        return yaml.safe_load(f)


# ── baseline ────────────────────────────────────────────────────────────────

def validate_ucf(ucf: dict, root: Path = REPO_ROOT) -> list[str]:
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
            if not (root / ref).exists():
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
        for ref in risk.get("controls_planned", []) or []:
            if ref not in ucf_ids:
                errors.append(f"{rid}: controls_planned references unknown UCF id {ref}")
        try:
            li = int(risk["likelihood"]); im = int(risk["impact"])
            if not (1 <= li <= 5 and 1 <= im <= 5):
                errors.append(f"{rid}: likelihood/impact out of [1,5]")
            if int(risk["inherent"]) != li * im:
                errors.append(f"{rid}: inherent != likelihood*impact")
        except Exception as e:  # malformed numerics
            errors.append(f"{rid}: numeric validation failed: {e}")
    return errors


# ── rule: status ────────────────────────────────────────────────────────────

def check_status_consistency(ucf: dict) -> list[str]:
    errors: list[str] = []
    for ctrl in ucf.get("controls", []):
        cid = ctrl.get("id", "<missing-id>")
        if ctrl.get("current_state", {}).get("status") != "implemented":
            continue
        if ctrl.get("automation_status") == "planned":
            errors.append(f"{cid}: status implemented but automation_status is 'planned'")
        if PLANNED_WORD_RE.search(ctrl.get("implementation") or ""):
            errors.append(
                f"{cid}: status implemented but implementation text still says 'planned' "
                "— describe the as-built control; remaining work goes to remediation/notes")
        for ev in ctrl.get("evidence_artifact") or []:
            if PLANNED_TAG in str(ev).lower():
                errors.append(f"{cid}: status implemented but evidence item is tagged (planned): {ev}")
    return errors


# ── rule: evidence ──────────────────────────────────────────────────────────

def _expand_braces(token: str) -> list[str]:
    m = re.search(r"\{([^{}]*)\}", token)
    if not m:
        return [token]
    out: list[str] = []
    for alt in m.group(1).split(","):
        out.extend(_expand_braces(token[: m.start()] + alt + token[m.end():]))
    return out


def _path_exists(root: Path, rel: str) -> bool:
    if any(ch in rel for ch in "*?["):
        return any(root.glob(rel))
    return (root / rel).exists()


def _cited_strings(ctrl: dict):
    for field in EVIDENCE_FIELDS:
        value = ctrl.get(field)
        for item in (value if isinstance(value, list) else [value]):
            if item:
                yield field, str(item)
    cs = ctrl.get("current_state", {}) or {}
    if cs.get("notes"):
        yield "current_state.notes", str(cs["notes"])
    for ref in cs.get("references") or []:
        yield "current_state.references", str(ref)


def check_evidence_paths(ucf: dict, root: Path) -> list[str]:
    errors: list[str] = []
    for ctrl in ucf.get("controls", []):
        cid = ctrl.get("id", "<missing-id>")
        status = ctrl.get("current_state", {}).get("status")
        for field, text in _cited_strings(ctrl):
            for m in PATH_TOKEN_RE.finditer(text):
                token = m.group(1).rstrip(".,;:)")
                planned = text[m.end():].lstrip().lower().startswith(PLANNED_TAG)
                for rel in _expand_braces(token):
                    if rel.startswith(BUILD_OUTPUT_PREFIXES):
                        continue
                    exists = _path_exists(root, rel)
                    if exists and planned:
                        errors.append(f"{cid}: {field} tags existing path {rel} as (planned) — drop the tag")
                    elif not exists and not (planned and status != "implemented"):
                        errors.append(f"{cid}: {field} cites missing path {rel}")
    return errors


# ── rule: dupkeys ───────────────────────────────────────────────────────────

class _DupKeyLoader(yaml.SafeLoader):
    """SafeLoader that records duplicate mapping keys (PyYAML keeps the last)."""

    def __init__(self, stream):
        super().__init__(stream)
        self.duplicates: list[tuple[str, int]] = []


def _construct_mapping_recording_dups(loader: _DupKeyLoader, node, deep=False):
    seen: set = set()
    for key_node, _ in node.value:
        key = loader.construct_object(key_node, deep=True)
        if key in seen:
            loader.duplicates.append((str(key), key_node.start_mark.line + 1))
        seen.add(key)
    return loader.construct_mapping(node, deep=True)


_DupKeyLoader.add_constructor(
    yaml.resolver.BaseResolver.DEFAULT_MAPPING_TAG, _construct_mapping_recording_dups)


def check_duplicate_keys(root: Path) -> list[str]:
    errors: list[str] = []
    for rel in (UCF_REL, RISKS_REL):
        with (root / rel).open() as f:
            loader = _DupKeyLoader(f)
            try:
                loader.get_single_data()
            finally:
                loader.dispose()
        for key, line in loader.duplicates:
            errors.append(f"{rel}:{line}: duplicate key {key!r} (PyYAML keeps only the last value)")
    return errors


# ── rendering ───────────────────────────────────────────────────────────────

def render_per_framework(ucf: dict, framework_key: str, header: str) -> str:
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
    return "\n".join(lines) + "\n"


def render_traceability_csv(ucf: dict) -> str:
    buf = io.StringIO()
    # LF terminator matches the repo line-ending policy (mixed-line-ending hook).
    w = csv.writer(buf, lineterminator="\n")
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
    return buf.getvalue()


def render_iso27001_soa(ucf: dict) -> str:
    a_to_ucf: dict[str, list[dict]] = {}
    for ctrl in ucf.get("controls", []):
        for a_id in ctrl.get("frameworks", {}).get("iso_27001", []) or []:
            a_to_ucf.setdefault(a_id, []).append(ctrl)
    lines = [
        "# ISO/IEC 27001:2022 — Statement of Applicability",
        "",
        "> Auto-generated from `docs/compliance/UCF_CONTROLS.yaml`. **Do not edit by hand.**",
        "",
        "Per ISO/IEC 27001:2022 §6.1.3.d. For each Annex A control (5/6/7/8 themes, 93 controls), the applicability decision is recorded with the implementing UCF control(s) and current status.",
        "",
        "Applicability legend: **Y** applicable | **N** not applicable (with rationale) | **(planned)** applicable but not yet implemented",
        "",
        "## Annex A coverage",
        "",
        "| A id | Title | UCF impl | Status | Applicability |",
        "|---|---|---|---|---|",
    ]

    def sort_key(s: str):
        try:
            return tuple(int(p) for p in s.replace("A.", "").split("."))
        except Exception:
            return (999,)

    for a_id in sorted(a_to_ucf.keys(), key=sort_key):
        ucf_ids = ", ".join(sorted({c["id"] for c in a_to_ucf[a_id]}))
        statuses = [c.get("current_state", {}).get("status", "?") for c in a_to_ucf[a_id]]
        if "implemented" in statuses and all(s == "implemented" for s in statuses):
            status = "implemented"
        elif "implemented" in statuses or "partial" in statuses:
            status = "partial"
        elif statuses and all(s == "n/a" for s in statuses):
            status = "n/a"
        else:
            status = "gap"
        lines.append(f"| {a_id} | (see UCF) | {ucf_ids} | {status} | Y |")
    lines += [
        "",
        "## Annex A controls not addressed by UCF (as of this generation)",
        "",
        "These ISO 27001:2022 Annex A controls have no UCF citation. Either the control is not applicable to NexusAI OS scope (justify below) or the UCF needs an entry. Items below should be reviewed at the next quarterly UCF revision and either added to UCF (with implementation plan) or formally documented as not-applicable in this section with rationale.",
        "",
        "(Auditors: see ISO 27001:2022 §6.1.3.d — every Annex A control must have an explicit applicability decision. The UCF-driven approach above covers the controls explicitly cited; controls not cited fall into one of two states above.)",
        "",
    ]
    return "\n".join(lines) + "\n"


def render_treatment_plan(risks: dict) -> str:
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
    return "\n".join(lines) + "\n"


def render_views(ucf: dict, risks: dict) -> dict[str, str]:
    views = {rel: render_per_framework(ucf, key, header) for key, header, rel in FRAMEWORK_VIEWS}
    views["docs/compliance/IEC62304_TRACEABILITY.csv"] = render_traceability_csv(ucf)
    views["docs/compliance/RISK_TREATMENT_PLAN.md"] = render_treatment_plan(risks)
    views["docs/compliance/ISO27001_SOA.md"] = render_iso27001_soa(ucf)
    return views


def splice_block(text: str, name: str, body: str) -> str | None:
    begin = f"<!-- BEGIN GENERATED: {name} -->"
    end = f"<!-- END GENERATED: {name} -->"
    i = text.find(begin)
    j = text.find(end)
    if i < 0 or j < i:
        return None
    return text[: i + len(begin)] + "\n" + body.rstrip("\n") + "\n" + text[j:]


def render_generated_blocks(ucf: dict, root: Path) -> tuple[dict[str, str], list[str]]:
    rendered: dict[str, str] = {}
    errors: list[str] = []
    for rel, name, renderer in GENERATED_BLOCKS:
        current = rendered.get(rel)
        if current is None:
            path = root / rel
            current = path.read_text() if path.exists() else ""
        spliced = splice_block(current, name, renderer(ucf))
        if spliced is None:
            errors.append(f"{rel}: missing '<!-- BEGIN GENERATED: {name} -->' / "
                          f"'<!-- END GENERATED: {name} -->' markers")
            continue
        rendered[rel] = spliced
    return rendered, errors


def emit_views(ucf: dict, risks: dict, root: Path) -> list[str]:
    views = render_views(ucf, risks)
    blocks, errors = render_generated_blocks(ucf, root)
    if errors:
        return errors
    views.update(blocks)
    for rel, text in views.items():
        (root / rel).write_text(text)
    return []


# ── rule: views ─────────────────────────────────────────────────────────────

def check_generated_views(ucf: dict, risks: dict, root: Path) -> list[str]:
    errors: list[str] = []
    expected = render_views(ucf, risks)
    blocks, block_errors = render_generated_blocks(ucf, root)
    errors.extend(block_errors)
    expected.update(blocks)
    for rel, text in sorted(expected.items()):
        path = root / rel
        if not path.exists():
            errors.append(f"{rel}: generated view missing — run: python3 tools/compliance/ucf_export.py --emit")
        elif path.read_text() != text:
            errors.append(f"{rel}: differs from a fresh render of UCF_CONTROLS.yaml/risks.yaml "
                          "(hand edit or stale emit) — run: python3 tools/compliance/ucf_export.py --emit")
    return errors


# ── rule: ids ───────────────────────────────────────────────────────────────

def check_control_id_citations(ucf_ids: set[str], root: Path) -> list[str]:
    errors: list[str] = []
    rels = list(CONTROL_CITING_DOCS)
    for pattern in CONTROL_CITING_GLOBS:
        rels.extend(sorted(str(p.relative_to(root)) for p in root.glob(pattern)))
    for rel in rels:
        path = root / rel
        if not path.exists():
            continue
        for lineno, line in enumerate(path.read_text().splitlines(), 1):
            for m in CONTROL_ID_RE.finditer(line):
                token = m.group(1)
                if token in ucf_ids or token.split("-")[0] in NON_CONTROL_ID_PREFIXES:
                    continue
                errors.append(f"{rel}:{lineno}: cites '{token}', which is not a control in UCF_CONTROLS.yaml")
    return errors


# ── rule: riskxref ──────────────────────────────────────────────────────────

def check_risk_xref(risks: dict, root: Path) -> list[str]:
    path = root / RISK_FILE_REL
    if not path.exists():
        return []
    by_id = {r.get("id"): r for r in risks.get("risks", [])}
    errors: list[str] = []
    for m in RISK_XREF_ROW_RE.finditer(path.read_text()):
        rid, title, flag = m.group(1), m.group(2).strip(), m.group(3)
        risk = by_id.get(rid)
        if risk is None:
            errors.append(f"{RISK_FILE_REL}: §10 cites {rid}, which is not in risks.yaml")
            continue
        if title != str(risk.get("title", "")).strip():
            errors.append(f"{RISK_FILE_REL}: §10 {rid} title '{title}' != risks.yaml '{risk.get('title')}'")
        want = bool(risk.get("patient_safety", False))
        if (flag.strip("*") == "true") != want:
            errors.append(f"{RISK_FILE_REL}: §10 {rid} patient_safety column '{flag}' != risks.yaml {want}")
    return errors


def run_rules(selected: set[str], ucf: dict, risks: dict, root: Path) -> list[str]:
    ucf_ids = {c["id"] for c in ucf.get("controls", [])}
    errors: list[str] = []
    if "status" in selected:
        errors += check_status_consistency(ucf)
    if "evidence" in selected:
        errors += check_evidence_paths(ucf, root)
    if "dupkeys" in selected:
        errors += check_duplicate_keys(root)
    if "views" in selected:
        errors += check_generated_views(ucf, risks, root)
    if "ids" in selected:
        errors += check_control_id_citations(ucf_ids, root)
    if "riskxref" in selected:
        errors += check_risk_xref(risks, root)
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true", help="validate only, do not emit")
    p.add_argument("--emit", action="store_true", help="generate cross-walk views")
    p.add_argument("--strict", action="store_true", help="run every strict rule")
    p.add_argument("--rule", action="append", choices=RULES, default=[],
                   help="run only the named strict rule (repeatable)")
    p.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = p.parse_args(argv)
    root = args.root

    ucf = load_yaml(root / UCF_REL)
    risks = load_yaml(root / RISKS_REL)
    ucf_ids = {c["id"] for c in ucf.get("controls", [])}

    selected = set(RULES) if args.strict else set(args.rule)
    if args.emit:
        selected.discard("views")  # about to regenerate them
    errors = validate_ucf(ucf, root) + validate_risks(risks, ucf_ids)
    errors += run_rules(selected, ucf, risks, root)
    if errors:
        print("UCF validation errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1

    if args.emit:
        emit_errors = emit_views(ucf, risks, root)
        if emit_errors:
            print("UCF emit errors:", file=sys.stderr)
            for e in emit_errors:
                print(f"  {e}", file=sys.stderr)
            return 1
        print("Emitted cross-walk views.")
    else:
        rules = ", ".join(sorted(selected)) or "baseline"
        print(f"OK: {len(ucf_ids)} controls, {len(risks.get('risks', []))} risks validated ({rules}).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
```

- [ ] **Step 4: Run the host tests**

Run: `python3 tests/python/test_ucf_export.py`
Expected: `Ran 21 tests` … `OK`.

- [ ] **Step 5: Confirm the baseline behaviour is unchanged and the strict rules see today's defects**

Run: `python3 tools/compliance/ucf_export.py --check`
Expected: `OK: 44 controls, 34 risks validated (baseline).`

Run: `python3 tools/compliance/ucf_export.py --check --strict 2>&1 | head -40`
Expected: exit 1; lines including `SDLC-003: status implemented but automation_status is 'planned'`, `AC-002: evidence_artifact cites missing path tests/integration/mfa_required.rs`, `SDLC-004: implementation cites missing path .github/workflows/security.yml`, `docs/compliance/COMPLIANCE_SOC2_CONTROLS.md: differs from a fresh render`, `docs/compliance/RISK_FILE_14971.md:120: cites 'TEST-001'`, `docs/compliance/RISK_FILE_14971.md: §10 R-007 title 'RBAC weakness' != risks.yaml …`.

- [ ] **Step 6: Commit**

```bash
git add tools/compliance/ucf_export.py tests/python/test_ucf_export.py
git commit -m "feat(compliance): strict UCF rules for status, evidence, views, ids and risk xref

ucf_export.py --check passed a UCF where 11/44 controls contradicted
themselves, cited tests/integration/mfa_required.rs, and whose generated
cross-walks had been hand edited. Add six strict rules behind --strict /
--rule (default stays baseline until the data fixes land) plus host tests.

Refs: docs/OS_GAP_REVIEW_2026-09-29.md documentation-dx-v01,
python-runtime-gui-v03, testing-ci-release-11, medical-protocols-compliance-15

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: UCF_CONTROLS.yaml truth pass and regenerated cross-walks

**Files:**
- Modify: `docs/compliance/UCF_CONTROLS.yaml` (header lines 1-8; controls at lines SDLC-003 109, SDLC-004 146, SDLC-006 221, SDLC-007 254, AC-001 290, AC-002 328, AC-003 367, AC-005 403, CR-001 440, CR-006 575, KEY-002 612, CR-007 653, RNG-001 693, RNG-002 723, LOG-001 840, LOG-003 876, SBX-001 989, FUZZ-001 1027, DP-001 1067, DP-002 1101, NET-001 1138, PRIV-001 1175, PRIV-002 1207, SOUP-001 1276, SLM-001 1341, SLM-002 1374, THM-001 1476, EVD-001 1556)
- Regenerate: the ten generated views.

**Interfaces:** Consumes Task 1 rules `status`, `evidence`, `dupkeys`, `views`.

- [ ] **Step 1: Record the failing state**

Run: `python3 tools/compliance/ucf_export.py --check --rule status --rule evidence --rule dupkeys --rule views`
Expected: exit 1 with 11 `automation_status is 'planned'` errors (SDLC-003, SDLC-004, SDLC-006, SDLC-007, AC-002, AC-005, RNG-002, LOG-003, SBX-001, DP-002, NET-001), prose errors for AC-003, CR-007, PRIV-001, PRIV-002 and the eleven above that have prose, missing-path errors for `.github/workflows/security.yml`, `tests/integration/mfa_required.rs`, `src/kernel/crypto/keystore.rs`, `src/kernel/rng.rs`, `src/kernel/sandbox.rs`, `src/kernel/net/policy.rs`, `docs/compliance/dpia/`, `tools/compliance/traceability.py`, the stale tag `EVD-001: evidence_artifact tags existing path src/kernel/compliance/* as (planned)`, and seven `differs from a fresh render` errors plus `docs/compliance/IEC62304_TRACEABILITY.csv` and `docs/compliance/ISO27001_SOA.md`.

- [ ] **Step 2: Update the header** — replace lines 3-8:

```yaml
# Version: 0.2.0 (2026-09-29 truth pass — see docs/superpowers/plans/2026-09-29-gap-compliance-doc-truth.md)
# Last reviewed: 2026-09-29

meta:
  version: "0.2.0"
  reviewed: "2026-09-29"
```

- [ ] **Step 3: Apply the per-control edits.** For each control below, set exactly these fields (fields not listed stay as they are). `implementation` values are YAML block scalars (`|`), `notes` are double-quoted strings, `evidence_artifact` are lists.

| Control | `current_state.status` | `automation_status` | New `implementation` | New `evidence_artifact` | New `current_state.notes` |
|---|---|---|---|---|---|
| SDLC-003 | partial | automated | `tools/compliance/generate_sbom.sh` runs `cargo cyclonedx` + `cargo sbom` over Cargo.lock in `.github/workflows/ci.yml` (job `sbom`) and `.github/workflows/release.yml`; output under `dist/sbom/<version>/`. | unchanged | "SPDX 2.3 + CycloneDX 1.5 generated per CI run and attached to releases. Partial: the SBOM is Cargo-only — it omits the MicroPython C tree, TF-A BL31 / DDR init blobs, Mali CSF firmware, RKNPU regcmd blobs and the tracked third_party/ trees (testing-ci-release-13, medical-protocols-compliance-14; SUPPLY workstream), and release.yml attaches it to the QEMU ELF rather than a board image (testing-ci-release-10)." |
| SDLC-004 | implemented | automated | `cargo audit` runs on every push/PR (`.github/workflows/ci.yml` job `cargo-audit`) and nightly in `.github/workflows/security-nightly.yml`, which opens one GitHub issue per advisory; `cargo deny check` (`deny.toml`: advisories, yanked = deny, banned openssl/native-tls) runs on every push. | unchanged | "cargo-audit on every push/PR + nightly with auto-issue creation; cargo-deny advisories gate on every push. deny.toml ignore = [] (no accepted advisories)." |
| SDLC-006 | implemented | automated | `cargo llvm-cov` over `tests/kernel_unit_tests.rs` in `.github/workflows/ci.yml` job `coverage`; the job fails below 70 % line coverage and uploads the HTML report. | unchanged | "Gate enforced at 70 % line coverage. The denominator is only the kernel sources #[path]-mounted by the host suite (about 22.7 % of src/ — testing-ci-release-04); tls.rs, crypto.rs, keystore.rs, ota.rs, sshd.rs, net.rs and audit.rs are outside it (CI workstream)." |
| SDLC-007 | implemented | automated | `.gitleaks.toml` ruleset enforced by the gitleaks pre-commit hook (`.pre-commit-config.yaml`) and by `gitleaks/gitleaks-action` in `.github/workflows/ci.yml`. GitHub push protection is an organisation setting outside the repository and is evidenced by a settings export. | unchanged | "gitleaks pre-commit + CI server-side gitleaks-action; detect-private-key hook as defence in depth." |
| AC-001 | partial | automated | `src/kernel/rbac.rs` roles (Admin, Clinician, Auditor, Patient, Service) and permission checks at the HTTPS/gRPC/SSH/Python dispatch sites; ManageWebhooks removed from Clinician (Group F). | unchanged | "Partial: the local UART console grants every privileged verb without a login or RBAC check and most console verbs are unaudited (completeness critic, review line 219; CONSOLE workstream). MFA/step-up is AC-002." |
| AC-002 | partial | planned | TOTP (RFC 6238) in `src/kernel/auth/mfa.rs`; step-up grants in `src/kernel/auth/step_up.rs` gate the `requires_mfa` RBAC actions (ManageRbac, ExportKey, AuditPurge, OtaInstall, DeviceShutdown, ManageWebhooks). WebAuthn is not implemented. | `["src/kernel/auth/mfa.rs", "src/kernel/auth/step_up.rs", "AUDIT_LOG filter action=MfaEnroll, MfaVerify, StepUpGranted, MfaLockout", "(planned) host test that #[path]-mounts the real mfa.rs"]` | "TOTP with constant-time verify, per-user replay counter, Zeroize+Drop secrets, audit on enroll/verify/fail. Partial: (1) step-up TTL, lockout window and session timeouts are compared against audit::current_tick(), an event counter, not seconds (security-crypto-trust-v03; TIME workstream); (2) enrolments and the replay counter are RAM-only (security-crypto-trust-14); (3) the only host test re-implements TOTP instead of mounting src/kernel/auth/mfa.rs (testing-ci-release-06); (4) WebAuthn deferred." |
| AC-003 | implemented | semi-automated | User registry in `src/kernel/security_config.rs` (add/remove/list). Quarterly review attestations are generated by `tools/compliance/access_review.py` into `docs/compliance/access_reviews/<quarter>.md`. | unchanged | unchanged |
| AC-005 | partial | planned | `src/kernel/auth/session.rs` SessionTable: 32 slots, 16-byte tokens from the kernel CSPRNG, idle 15 min / absolute 12 h policy, constant-time compare, audit on register/refresh/revoke/expire/rotate. | `["src/kernel/auth/session.rs", "(planned) session-expiry host test that mounts the real session.rs"]` | "Partial: idle and absolute expiry are compared against audit::current_tick(), an event counter, so they never fire on an idle device (security-crypto-trust-v03; TIME workstream supplies C-TIME monotonic_ms())." |
| CR-001 | partial | planned | `src/kernel/crypto.rs` — AES-256-GCM via RustCrypto `aes-gcm` 0.10 with random 96-bit nonces from the kernel CSPRNG (`src/kernel/rng/mod.rs`), used for application-layer payload encryption (medimg, webhook payloads, cloud-storage objects). | `["src/kernel/crypto.rs", "Cargo.toml aes-gcm version", "(planned) host test that mounts the real crypto.rs"]` | "Partial: the EFS2 volume that holds PHI, the audit chain and OTA state is not AES-GCM — data extents are a length-preserving ChaCha20 XOR keystream with no per-sector tag, re-encrypted in place with the same keystream (src/kernel/fs.rs:85-95; storage-fs-ota-v02/07; EFS2 workstream). crypto.rs inline tests never compile (module not mounted by tests/kernel_unit_tests.rs; testing-ci-release-02)." |
| CR-006 | partial | planned | Planned: a hardware-rooted backend (TF-M crypto service, secure element or TPM 2.0) registered for `src/kernel/keystore.rs`, sealing kernel-resident keys to boot measurements. | `["src/kernel/keystore.rs", "Key ceremony record (KEY-002)"]` | unchanged |
| KEY-002 | partial | manual | unchanged | unchanged | "Procedure documented at docs/compliance/KEY_CEREMONY.md (roles, 8-step ceremony, annual rehearsal, rotation cadence, revocation). Partial: no ceremony or recovery rehearsal has been performed; the production root is still the compile-time provisioning seed (storage-fs-ota-08; ROT workstream)." |
| CR-007 | partial | manual | `docs/compliance/CRYPTO_MODULE_STATEMENT.md` — algorithm inventory, FIPS 140-3 status (RustCrypto crates are not FIPS-validated) with rationale, key sizes, side-channel posture and migration path. | unchanged | "Statement published. Partial: its RNG section names FEAT_RNG as the primary entropy source, which the RK3588 Cortex-A76/A55 cores do not implement (security-crypto-trust-05; ENT workstream corrects the statement)." |
| RNG-001 | partial | automated | `src/kernel/rng/mod.rs` reads FEAT_RNG (RNDR) when the CPU implements it; `init_entropy()` otherwise seeds from the CNTVCT counter plus a stack address. | `["src/kernel/rng/mod.rs", "tests/kernel_unit_tests.rs RNG tests"]` | "Partial: Cortex-A76/A55 (RK3588) and QEMU -cpu cortex-a72 lack FEAT_RNG, so the production board's CSPRNG has no hardware entropy source (security-crypto-trust-05; ENT workstream, contract C-ENTROPY)." |
| RNG-002 | partial | planned | `src/kernel/rng/health.rs` — SP 800-90B repetition-count and adaptive-proportion tests fed from the FEAT_RNG read path. No DRBG fallback. | `["src/kernel/rng/health.rs", "Health monitor test suite"]` | "Partial: observation-only — nothing reads HEALTH_MONITOR.state() to fail closed (security-crypto-trust-06), and on RK3588 the monitor never sees a byte because FEAT_RNG is absent (security-crypto-trust-05). ENT workstream." |
| LOG-001 | partial | semi-automated | `src/kernel/audit.rs` AUDIT_LOG ring of AuditEntry { timestamp, user_id, action, resource, result, data_hash, prev_entry_hash }, persisted to /var/log/audit.chain; resource names come from a static string set. | unchanged | "Partial: (1) AuditEntry.timestamp is audit::current_tick(), a per-boot event counter (audit-logging-observability-02; TIME); (2) console-originated privileged verbs are largely unaudited (CONSOLE); (3) no executed test asserts that a security path emits an entry — tests/kernel_unit_tests.rs stubs kernel::audit::audit_log to a no-op (testing-ci-release-v05; CI workstream provides C-AUDITSHIM, after which automation_status returns to automated)." |
| LOG-003 | partial | planned | `src/kernel/audit.rs` — each AuditEntry carries the full SHA-256 of its predecessor, appends are serialised, `verify_chain()` walks the retained RAM chain, and entries are appended to /var/log/audit.chain. | unchanged | "Partial: verify_chain() has no caller and nothing reads the persisted chain back (audit-logging-observability-12/v05); the first entries of each boot link to a zero seed on the RK3588 boot order (audit-logging-observability-v01); offsite shipping is not implemented (audit-logging-observability-06). AUDIT workstream." |
| SBX-001 | partial | planned | `src/kernel/sandbox/{capability,manifest}.rs` capability bitset and Ed25519-signed, replay-protected manifest installer; FFI thunks in `src/kernel/python.rs` call check_or_audit() before privileged operations. | `["src/kernel/sandbox/capability.rs", "src/kernel/sandbox/manifest.rs", "Sandbox escape test suite"]` | "Partial: every script runs as the single DEFAULT_SCRIPT_ID identity, the manifest installer has no caller, path scoping is off by default and the default identity lacks FsWrite (python-runtime-gui-01/05/v02; AGENT and PYGUI workstreams)." |
| FUZZ-001 | partial | planned | Planned: nightly cargo-fuzz for every network/file parser including MLLP framing, 11073 and the listener PDUs, with retained corpora. | unchanged | "fuzz/ has 4 cargo-fuzz harnesses run 30 min/night by .github/workflows/fuzz-nightly.yml. fuzz/fuzz_targets/{dicom,fhir,hl7}_parser.rs #[path]-mount the real src/kernel/{dicom,fhir,hl7}.rs; webhook_url fuzzes a local copy of the URL validator (medical-protocols-compliance-10); MLLP framing, 11073 and the listener PDUs are not fuzzed and corpora are discarded between runs (testing-ci-release-08)." |
| DP-001 | partial | planned | Planned: authenticated per-extent encryption for EFS2 (fresh nonce per write, per-extent tag) with the master key sealed to a hardware root (CR-006). | unchanged | "Not implemented as specified. The live at-rest control is EFS2 (src/kernel/fs.rs:85-95): data extents are a length-preserving ChaCha20 XOR keystream with no per-sector tag, re-encrypted in place with the same keystream (two-time pad on rewrite — storage-fs-ota-v02); only the metadata log and superblock are HMAC-SHA256 tagged. src/kernel/disk_crypto.rs (AES-256-GCM sector layer) is declared in src/kernel/mod.rs but has no caller; its header records that the deterministic (volume_id, lba) nonce design was abandoned. EFS2 workstream." — and add `src/kernel/fs.rs` to `current_state.references` |
| DP-002 | partial | planned | `src/kernel/data_class.rs` classification lattice (Public<Internal<Phi<Restricted) and content scanner; egress_check wired into nexusai_uart_write_bytes and nexusai_webhook_send. | unchanged | "Partial: prompts sent through _llm.chat / llm_remote and filesystem writes are not scanned (python-runtime-gui-18, ai-runtime-17; EGRESS workstream)." |
| EVD-001 | partial | planned | unchanged | `["src/kernel/compliance/collector.rs", "src/kernel/compliance/runtime.rs", "Sample evidence packs"]` | unchanged — and append to the existing notes: " compliance::runtime is declared but has no caller (review theme T8; AUDIT workstream)." |
| NET-001 | partial | planned | `src/kernel/net_policy/{mod,manifest}.rs` — hostname allow-list, CIDR allow-list and a post-DNS is_ip_allowed re-check, enforced in webhook.rs, https_client.rs, net.rs::tcp_connect_blocking and dns::resolve; Ed25519-signed version-monotonic manifests. | unchanged | "Partial: is_ip_allowed() admits every public IPv4 address that is not private/special-purpose (src/kernel/net_policy/mod.rs:270-282) and boot pre-allows the OpenAI/Anthropic/Azure/NTP hosts (networking-10; EGRESS workstream)." |
| PRIV-001 | implemented | manual | DPIA template `docs/compliance/DPIA_TEMPLATE.md` with worked example DPIA-2026-001; `.github/pull_request_template.md` prompts for a DPIA on PHI-touching changes. | `["docs/compliance/DPIA_TEMPLATE.md", "Worked example DPIA-2026-001 inside docs/compliance/DPIA_TEMPLATE.md"]` | unchanged |
| PRIV-002 | implemented | manual | Customer-facing privacy notice `docs/compliance/PRIVACY_NOTICE.md`; data-subject-request procedure `docs/compliance/DSR_HANDLING.md`. | unchanged | unchanged |
| SOUP-001 | partial | semi-automated | unchanged | unchanged | "Generated from both Cargo.lock files by tools/compliance/generate_soup.py with annotations in docs/compliance/SOUP_ANNOTATIONS.yaml. Partial: non-Rust SOUP (MicroPython, TF-A/DDR blobs, Mali CSF firmware, RKNPU blobs, TTS models) is absent (medical-protocols-compliance-14; SUPPLY workstream)." |
| SLM-001 | gap | semi-automated | Planned tool: tools/compliance/traceability.py (planned) reads the UCF, docs/compliance/COMPLIANCE_SDS.md and test labels to emit requirement → design → code → test CSV. | unchanged | "No requirement → test traceability. docs/compliance/COMPLIANCE_TEST_PLAN.md is a specification, not an execution record; most of its named tests do not exist (testing-ci-release-05; COMPLY workstream owns SRS + traceability)." |
| SLM-002 | partial | manual | unchanged | unchanged | "Risk file at docs/compliance/RISK_FILE_14971.md: hazards H-01..H-08 evaluated; H-09..H-15 identified 2026-09-29 and not yet risk-evaluated; residual-risk acceptance (§7) unsigned. COMPLY workstream re-runs hazard analysis for the listener/agent release." |
| THM-001 | partial | manual | unchanged | unchanged | "docs/compliance/THREAT_MODEL.md v2.1 refreshed 2026-09-29 for the medical listeners, DNS, agent-generated code and the EFS2 at-rest cipher. Partial: no refresh accompanied tags v0.2.0 … v0.6.1, so the per-release cadence is not yet evidenced." |

- [ ] **Step 4: Run the four rules** — `python3 tools/compliance/ucf_export.py --check --rule status --rule evidence --rule dupkeys`
Expected: `OK: 44 controls, 34 risks validated (dupkeys, evidence, status).`

- [ ] **Step 5: Regenerate the views** — `python3 tools/compliance/ucf_export.py --emit --rule status --rule evidence --rule dupkeys`
Expected: `Emitted cross-walk views.`; `git diff --stat` shows the seven `COMPLIANCE_*_CONTROLS.md`, `docs/compliance/ISO27001_SOA.md`, `docs/compliance/IEC62304_TRACEABILITY.csv` changed (RISK_TREATMENT_PLAN.md may be unchanged).

- [ ] **Step 6: Confirm views are clean** — `python3 tools/compliance/ucf_export.py --check --rule views`
Expected: `OK: … (views).` Status counts: `python3 -c "import yaml,collections;print(collections.Counter(c['current_state']['status'] for c in yaml.safe_load(open('docs/compliance/UCF_CONTROLS.yaml'))['controls']))"` → `Counter({'partial': 28, 'implemented': 14, 'gap': 2})`.

- [ ] **Step 7: Commit**

```bash
git add docs/compliance/UCF_CONTROLS.yaml docs/compliance/COMPLIANCE_SOC2_CONTROLS.md docs/compliance/COMPLIANCE_ISO27001_CONTROLS.md docs/compliance/COMPLIANCE_ISO27701_CONTROLS.md docs/compliance/COMPLIANCE_ISO13485_CONTROLS.md docs/compliance/COMPLIANCE_IEC62304_CONTROLS.md docs/compliance/COMPLIANCE_IEC81001-5-1_CONTROLS.md docs/compliance/COMPLIANCE_HIPAA_CONTROLS.md docs/compliance/ISO27001_SOA.md docs/compliance/IEC62304_TRACEABILITY.csv docs/compliance/RISK_TREATMENT_PLAN.md
git commit -m "docs(compliance): UCF truth pass — 17 controls to partial, evidence paths real

Implemented controls no longer carry planned automation, planned prose or
(planned) evidence; nonexistent evidence paths replaced; DP-001 describes
the EFS2 cipher that actually runs instead of the uncalled disk_crypto.rs;
generated cross-walks regenerated (seven had been hand edited).

Refs: documentation-dx-v01, python-runtime-gui-v03, storage-fs-ota-v03,
testing-ci-release-11, testing-ci-release-v05, testing-ci-release-21

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---
### Task 3: ISO 14971 risk file — honest H-03/H-02, real control IDs, identified hazards

**Files:**
- Modify: `docs/compliance/RISK_FILE_14971.md` (header 3-9; §4 table 89-98; H-01 measure line 120; H-02 measures 146-152; H-03 measures and residual 174-183; H-04 201-202; H-05 230; H-06 256; H-08 305-307; §6 matrix 321-332; §7 line 349; §9 line 372; §10 table 382-393; append §5.9 after line 316 and §12 at end of file)

**Interfaces:** Consumes Task 1 rules `ids` and `riskxref`.

- [ ] **Step 1: Record the failing state**

Run: `python3 tools/compliance/ucf_export.py --check --rule ids --rule riskxref 2>&1 | grep -c RISK_FILE_14971`
Expected: `40` (30 unknown-ID citations on 22 lines + 10 §10 title mismatches; recount if the file changed since 2026-09-29).

- [ ] **Step 2: Header** — replace lines 5-6 (`**Version:** 1.0`, `**Date:** 2026-05-06`) with:

```text
**Version:** 1.1
**Date:** 2026-09-29
```

- [ ] **Step 3: §4 hazard table** — change the linked-risk cells: H-01 `R-004` → `R-004, R-024`; H-03 `R-005, R-022` → `R-005`; H-04 `R-010` → `R-010, R-024`; H-06 `R-008` → `R-008, R-022`; H-08 `R-010, R-024` → `R-010, R-023` (risks.yaml titles: R-022 is "Audit log buffer overflow under burst load", R-024 is "Inadequate code coverage hides defects", R-023 is "Stale SOUP / outdated dependencies introduce known CVEs"). Then append these rows directly after the H-08 row:

```text
| H-09 | Clinical message acknowledged but not processed | The MLLP listener returns `MSA|AA` and drops the message body (`src/kernel/mllpd.rs`), so the sending system never retries | Lost result or order → delayed or missed treatment | — |
| H-10 | Clinical and audit records carry wrong time | HL7 MSH-7/OBR-7/ACK and audit timestamps are derived from `audit::current_tick()`, an event counter, not wall-clock time | Results sequenced wrongly; audit evidence unusable | — |
| H-11 | Stored clinical data or audit trail lost | EFS2 reformats the whole volume on any mount error, and under the default key mode the volume key changes every boot | Loss of received studies/results and of the audit trail | R-008 |
| H-12 | Clinical services unavailable during normal UI use | SSH and all four medical listeners are not serviced while a GUI window is focused, Python runs or the LLM decodes | Sender time-outs; delayed receipt of results | — |
| H-13 | Device measurement values received but not recorded | The IEEE 11073 manager acknowledges event reports but decodes and persists no measurement values | Missed vital-sign data | — |
| H-14 | Undetected modification of stored images or data | EFS2 data extents carry no integrity tag, so bit flips or tampering are not detected on read | Diagnosis from an altered image | R-007 |
| H-15 | Agent-generated actions change device state without human confirmation | Staged autonomy executes LLM-authored plans and generated Python runs without approval, CPU bound or sandbox by default | Cascade into H-01..H-06 | R-005, R-011 |
```

- [ ] **Step 4: Per-hazard control IDs** — make these exact replacements:

| Line | Old text | New text |
|---|---|---|
| 120 | `Maps to UCF **TEST-001**.` | `Maps to UCF **SDLC-006** (coverage gate) and **FUZZ-001**.` |
| 146 | `  1. AES-256-GCM encryption at rest (\`src/kernel/crypto.rs\`) — UCF **CR-001**, **CR-007**.` | `  1. Encryption at rest — EFS2 encrypts data extents with a length-preserving ChaCha20 XOR keystream (\`src/kernel/fs.rs:85-95\`): confidentiality only, no per-sector integrity tag, keystream reused on in-place rewrite (UCF **DP-001** partial). AES-256-GCM (\`src/kernel/crypto.rs\`, UCF **CR-001** partial) protects application payloads (medimg, webhook, cloud objects) only. *(2026-09-29: weaker than originally credited; residual below pending COMPLY re-evaluation.)*` |
| 147 | `— UCF **NET-001**.` (end of measure 2) | `— UCF **CR-002**.` |
| 149 | `— UCF **AUTH-001**.` | `— UCF **CR-004**.` |
| 151 | `— UCF **APP-001**.` | `— UCF **SBX-001**.` |
| 152 | `— UCF **APP-001**.` | `— UCF **NET-001**.` |
| 201 | `— UCF **CHG-001**.` | `— UCF **SDLC-002**.` |
| 202 | `— UCF **TEST-002**.` | `— no UCF control yet (COMPLY workstream).` |
| 230 | `Plugin signing (planned, SP-3) — UCF **SUP-002**.` | `Plugin signing via the signed sandbox manifest (installer exists, no caller yet) — UCF **SBX-001**.` |
| 256 | `— UCF **LOG-002**.` | `— UCF **LOG-003** (offsite shipping not implemented).` |
| 305 | `— UCF **VULN-001**.` | `— UCF **VDP-001**.` |
| 306 | `  2. Continuous SCA / dependency scanning on every CI run (planned, SP-3) — UCF **SUP-001**.` | `  2. Continuous SCA / dependency scanning on every CI run (cargo-audit + cargo-deny, implemented) — UCF **SDLC-004**.` |
| 307 | `  3. SBOM published with each release (planned, SP-3) — UCF **SUP-001**.` | `  3. SBOM published with each release (Cargo-only; non-Rust SOUP missing) — UCF **SDLC-003**, **SOUP-001**.` |

- [ ] **Step 5: H-03 measures and residual** — replace lines 175-183 (from `  1. Class C process rigor` through the `- **Verification:**` line of §5.3) with:

```text
  1. Class C process rigor (IEC 62304 §5.5/§5.6) — UCF **SDLC-006**, **SLM-001**, **CLASS-001**. *Partial: the coverage gate sees only host-mounted modules and SLM-001 is a gap.*
  2. **Planned — not implemented (2026-09-29):** a hardware watchdog armed at boot and a panic / fatal-trap path that records a reset reason and resets into a known state. Today no watchdog is ever armed (`src/kernel/power.rs:95` `watchdog_init` has no caller and targets the QEMU SP805 at 0x0901_0000), the panic handler and fatal traps spin forever, and `reboot` faults at the PSCI SMC on the RK3588 board. FAULT workstream: `docs/superpowers/plans/2026-09-29-gap-fault-response.md`.
  3. **Planned — not implemented (2026-09-29):** a durable, timestamped record of crashes and panics. The panic path writes one log line with no persistence guarantee (UCF **LOG-001** partial).
  4. Memory-safety properties of Rust eliminate whole classes of OS-crash root causes (use-after-free, buffer overflows).
  5. DoS-resistance: bounded resource allocation; rate-limited inputs on network paths. *Partial: half-open TCP slots never expire and the listeners are not serviced while a GUI window is focused or Python runs (networking-02, reliability-resilience-05; SVC workstream).*
  6. Information for safety: labeling specifies that NexusAI OS is one of multiple workflow tools and the customer must maintain a documented fallback (paper or secondary workstation).
- **Residual risk (re-evaluated 2026-09-29):** measures 2 and 3 do not exist, so probability is **not** reduced: S=3, P (post-control) = **2 Remote** — a hang is Occasional (P1 = 3) with no watchdog, and P2 is Remote only because of the customer fallback in measure 6. Cell **A** under §3.3, but acceptability now rests on information for safety instead of a protective measure, contrary to the priority order of ISO 14971:2019 §7.1. **H-03 stays open** until the FAULT watchdog and reset-reason controls exist and are verified on the Orange Pi 5B.
- **Benefit-risk analysis:** Not required while the cell is A; revisit with the re-evaluation.
- **Verification:** Stress / fuzz tests (planned); release-gate soak on the target board (planned, SOAK workstream). No executed evidence exists.
```

- [ ] **Step 6: Identified hazards** — insert after the last line of §5.8 (the `- **Verification:**` line of H-08, before the `---` preceding `## 6.`):

```text

---

### 5.9 H-09 … H-15 — Identified 2026-09-29, risk evaluation pending

These hazards were identified from `docs/OS_GAP_REVIEW_2026-09-29.md`. Probability, risk-control measures and residual risk are **not yet evaluated**; the COMPLY workstream re-runs hazard analysis for the listener and agent release. Residual-risk acceptance (§7) cannot be granted while any of them is open.

| Hazard | Source findings | Provisional severity (worst credible) | Evaluation owner |
|---|---|---|---|
| H-09 Clinical message acknowledged but not processed | medical-protocols-compliance-03 | 3 Serious | COMPLY + MED |
| H-10 Clinical and audit records carry wrong time | platform-boot-time-power-01/03, medical-protocols-compliance-01/02 | 3 Serious | COMPLY + TIME |
| H-11 Stored clinical data or audit trail lost | storage-fs-ota-09, reliability-resilience-v01 | 3 Serious | COMPLY + EFS2 |
| H-12 Clinical services unavailable during normal UI use | reliability-resilience-05, core-kernel-02 | 3 Serious | COMPLY + SVC |
| H-13 Device measurement values received but not recorded | medical-protocols-compliance-07 | 3 Serious | COMPLY + MED |
| H-14 Undetected modification of stored images or data | medical-protocols-compliance-v01, storage-fs-ota-v02 | 3 Serious | COMPLY + EFS2 |
| H-15 Agent-generated actions change device state without human confirmation | agent-control-plane-01/05/10/20, python-runtime-gui-03 | 4 Critical (cascade) | COMPLY + AGENT |
```

- [ ] **Step 7: §6 matrix** — replace the eight data rows (lines 323-330) with:

```text
| H-01 Corrupted imaging | SDLC-006, FUZZ-001, LOG-001, CLASS-001 (Class C process) | Pre-release clinical-workflow validation SOP; labeling |
| H-02 Unauthorized PHI access | CR-001, CR-002, CR-004, CR-007, DP-001, NET-001, AC-001, AC-002, LOG-001, SBX-001 | BAA; physical-access SOP; least-privilege provisioning SOP |
| H-03 Availability loss | SDLC-006, SLM-001, CLASS-001, LOG-001 — the watchdog / fault-response control is not yet in the UCF (FAULT workstream adds it) | Customer fallback workflow SOP |
| H-04 Update regression | SDLC-002, SDLC-005, SDLC-006, PMS-001, UPD-001 | Change-control SOP; rollout playbook |
| H-05 Sandbox escape | SBX-001, LOG-001, FUZZ-001, CLASS-001 | Plugin signing policy; allow-list SOP |
| H-06 Audit-log tampering | LOG-001, LOG-003, LOG-005, AC-001 | Audit-role provisioning SOP |
| H-07 Adversarial ML | CLASS-001 (Class B process), SLM-001 | Model-card review SOP; clinician-training labeling |
| H-08 Unpatched CVE | VDP-001, SDLC-004, SDLC-003, SOUP-001, PMS-001, UPD-001 | Hot-fix SOP; customer patch-application SOP |
| H-09 … H-15 | not yet evaluated (§5.9) | — |
```

- [ ] **Step 8: §7 and §9** — line 349: replace `(SBX-001, LOG-002, SUP-001, CHG-001, hot-fix SOP)` with `(SBX-001, LOG-003, SDLC-003, SDLC-002, the FAULT watchdog control, hot-fix SOP) and on the evaluation of H-09 … H-15`. Line 372: replace `LOG-002 (external audit shipping)` with `LOG-003 (external audit shipping)`.

- [ ] **Step 9: §10 table** — replace the ten data rows (lines 384-393) with (titles copied verbatim from `docs/compliance/risks.yaml`):

```text
| R-002 — Unauthorized kernel-admin access via stolen credential | false | H-02 |
| R-004 — DICOM parser memory corruption → arbitrary code execution | **true** | H-01 |
| R-005 — MicroPython sandbox escape → kernel compromise | **true** | H-05, H-03, H-15 |
| R-007 — AES key compromise via memory dump (no HSM, no FDE) | false | H-02, H-14 |
| R-008 — Audit log tampering by privileged insider | false | H-06, H-11 |
| R-010 — Patient-safety harm from unpatched CVE in deployed fleet | **true** | H-04, H-08 |
| R-011 — Insider exfiltrates PHI via unaudited Python script | false | H-02, H-15 |
| R-016 — Adversarial ML attack on medical imaging pipeline | **true** | H-07 |
| R-022 — Audit log buffer overflow under burst load | false | H-06 |
| R-023 — Stale SOUP / outdated dependencies introduce known CVEs | false | H-08 |
| R-024 — Inadequate code coverage hides defects | **true** | H-01, H-04 |
```

- [ ] **Step 10: Change log** — append at end of file:

```text

---

## 12. Change log

| Date | Version | Change |
|------|---------|--------|
| 2026-05-06 | 1.0 | Initial risk file, hazards H-01 … H-08. |
| 2026-09-29 | 1.1 | Truth pass (docs/OS_GAP_REVIEW_2026-09-29.md platform-boot-time-power-v01, medical-protocols-compliance-15/v01): H-03 watchdog and crash-logging measures marked planned and residual re-evaluated; H-02 at-rest measure corrected to the EFS2 cipher; nine nonexistent UCF ids replaced by real controls; §10 titles aligned with risks.yaml; H-09 … H-15 identified, evaluation pending. |
```

- [ ] **Step 11: Verify** — `python3 tools/compliance/ucf_export.py --check --rule riskxref` → `OK: … (riskxref).`; `python3 tools/compliance/ucf_export.py --check --rule ids 2>&1 | grep -c RISK_FILE_14971` → `0`.

- [ ] **Step 12: Commit**

```bash
git add docs/compliance/RISK_FILE_14971.md
git commit -m "docs(risk): stop crediting the missing watchdog; real UCF ids; H-09..H-15

H-03 credited an armed watchdog and crash audit logging that do not exist;
H-02 credited AES-GCM at rest while EFS2 is an unauthenticated XOR; nine
cited control ids never existed; §10 titles disagreed with risks.yaml.

Refs: platform-boot-time-power-v01, medical-protocols-compliance-15,
medical-protocols-compliance-v01

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: Threat model v2.1 — listener surface, DNS, generated code, at-rest cipher

**Files:**
- Modify: `docs/compliance/THREAT_MODEL.md` (header 4-5; §2 AS-2/AS-3/AS-4 rows 72-74; §4.2 heading 161 and table; §4.3 row 180 and new DNS rows; §4.4 new row; §4.5 rows 207-208; §7 row I9 357; §8 rows 368-370; §9 rows 397-400; §10 line 419; §12 change log)

**Interfaces:** Consumes Task 1 rule `ids`.

- [ ] **Step 1: Failing state** — `python3 tools/compliance/ucf_export.py --check --rule ids 2>&1 | grep THREAT_MODEL`
Expected: 10 lines (`TEST-001` ×3, `TEST-002`, `AUTH-001` ×2, `CHG-001` ×2, lines 368, 370, 397-400, 419).

- [ ] **Step 2: Header** — line 4 → `**Version:** 2.1 (2.0 consolidated \`docs/compliance/COMPLIANCE_THREAT_MODEL.md\` v1.0 + \`docs/security/THREAT_MODEL_REFRESH.md\` v2.0; 2.1 = 2026-09-29 truth pass)`; line 5 → `**Date:** 2026-09-29`.

- [ ] **Step 3: §2 inventory rows** — replace the AS-2, AS-3 and AS-4 rows (lines 72-74) with:

```text
| AS-2 | **Network ingress** — SSH (22), gRPC over TLS (50051), HTTPS/FHIR R4 read-only routes (8443), HL7 MLLP over TLS (2575), DICOM TLS SCP (11112), ISO/IEEE 11073-20601 manager over TLS (11073), DHCP client replies, DNS responses, optional inbound webhook callbacks | network attacker (LAN), MITM | clinical data (DICOM, HL7, FHIR, 11073), credentials, control commands |
| AS-3 | **Network egress** — DNS queries (UDP/53), SNTP, webhook calls, cloud storage, remote LLM endpoints, pip HTTPS installs, OTA HTTP fetch | network MITM, DNS spoofer, malicious / impersonated endpoint | PHI in webhook payloads and LLM prompts, diagnostic/heartbeat traffic |
| AS-4 | **MicroPython VM** — operator scripts, third-party plugins, and Python synthesised by the on-device agent from LLM output and executed with `exec` | malicious plugin author, supply-chain on Python deps, prompt-injection author | plugin / generated source, FFI arguments |
```

- [ ] **Step 4: §4.2** — heading (line 161) → `### 4.2 AS-2 — Network ingress (SSH, gRPC, HTTPS/FHIR, MLLP, DICOM, 11073, DHCP/DNS responses)`; append these rows after the `E | Exploit public-facing DICOM service` row:

```text
| S | Unauthenticated peer drives the FHIR (8443), MLLP (2575), DICOM (11112) or 11073 (11073) listener | clinical data ingestion path | network attacker | mandatory mTLS on all four listeners; `make test-medical-e2e` exercises the handshake from host OpenSSL clients | R-002 |
| T | MLLP sender receives `AA` for a message the device discarded (no application consumer behind the ACK) | clinical data integrity | none required (design defect) | none today — ISO 14971 H-09 identified, MED workstream | H-09 |
| D | Listeners not serviced while a GUI window is focused, Python runs or the LLM decodes; four spoofed SYNs occupy every half-open slot permanently | availability | local workload / network attacker | none today — SVC workstream (reliability-resilience-05, networking-02) | R-022, H-12 |
```

- [ ] **Step 5: §4.3** — replace row 180 (the `S | Webhook receiver impersonates legitimate endpoint via DNS poisoning` row) with the first row below and append the other three after the `E | Webhook config modified` row:

```text
| S | Webhook receiver impersonates legitimate endpoint via DNS poisoning | PHI in webhook payload | network attacker | outbound TLS 1.3 with leaf-certificate pinning enforced in `src/kernel/tls_client.rs` via `server_pin::verify_handshake_pin` — effective only for hosts whose pin is provisioned in `/etc/agentic/server-pins.conf`; no CA-chain, name or validity checks. HMAC-SHA256 payload signing; webhook URL CR/LF/NUL injection rejected (Group I, closed). The `webhook.rs` field `tls_verify_cert` is declared and defaulted but read nowhere and is not a control. | R-006 |
| S | Spoofed DNS answer redirects any hostname-based egress (remote LLM, pip, FHIR client, NTP) | endpoint authenticity | on-path or LAN attacker | `src/kernel/dns.rs` rebinding defence + NET-001 post-resolve `is_ip_allowed` re-check; server-pin strict mode for pinned hosts. Residual: plain UDP/53 with no DNSSEC/DoT, fallback resolvers are public (networking-14) | R-006 |
| T | Unauthenticated SNTP reply steps the clock | time integrity | on-path attacker | none — SNTP is unauthenticated (platform-boot-time-power-v03); TIME workstream | H-10 |
| I | Raw prompts, RAG chunks and PHI-flagged memories sent to a remote LLM endpoint | PHI | remote processor, MITM | leaf pinning only; `baa_signed` defaults to true; no DLP scan on the LLM path (ai-runtime-17/v01; EGRESS workstream) | R-011, R-030 |
```

- [ ] **Step 6: §4.4** — append after the last AS-4 row (the `E | Sandbox escape via FFI defect` row):

```text
| E | LLM-synthesised Python (console chat, agent GUI sessions, `agent_os.request()`) runs via `exec` with the default script identity, no CPU bound and no human approval; prompt injection can steer it | full kernel data plane | prompt-injection author, compromised remote LLM | code scanner and tier gate in `agent_os.py`; no sandbox by default (python-runtime-gui-05), no VM step budget (python-runtime-gui-03), no HITL (agent-control-plane-01); AGENT workstream | **R-005**, H-15 |
```

- [ ] **Step 7: §4.5** — replace rows 207-208 with:

```text
| S | Forge encrypted block to look authentic | data integrity | physical attacker / lost-device / software reading raw blocks | **none for data extents** — EFS2 encrypts data sectors with a length-preserving ChaCha20 XOR keystream and no per-sector tag (`src/kernel/fs.rs:85-95`); only the metadata log and superblock are HMAC-SHA256 tagged. `src/kernel/disk_crypto.rs` (AES-256-GCM) has no caller. DP-001 partial; EFS2 workstream | R-007, H-14 |
| T | Flip bits in an encrypted data block (predictable plaintext change; keystream reuse on in-place rewrite exposes P1 XOR P2) | data integrity / confidentiality | physical attacker, anyone holding an old image of the card | **none today** — see row above (storage-fs-ota-v02) | R-007, H-14 |
```

- [ ] **Step 8: §7 row I9** (line 357) → `| I9 | Insecure Default Settings | HIPAA mode default | HIPAA-mode default-on; EncryptionMode::None blocked in HIPAA mode (closed). \`baa_signed\` defaults to **true** (security_config.rs:60), so remote-LLM egress is permitted out of the box (EGRESS workstream) | partial |`

- [ ] **Step 9: Control IDs** — line 368: `AUTH-001` → `AC-002`; line 370: `TEST-001` → `SDLC-006`; line 397: `TEST-001` → `SDLC-006`; line 398: `AUTH-001` → `AC-002`; line 399: `with TEST-001 + watchdog + bounded buffers → P=1 **A** acceptable` → `with SDLC-006 + bounded buffers → P=2 **A**; the watchdog is not implemented (see RISK_FILE_14971.md §5.3)`; line 400: `CHG-001 + TEST-002` → `SDLC-002 + SDLC-005`; line 419: `(UCF CHG-001)` → `(UCF SDLC-002)`.

- [ ] **Step 10: §12 change log** — append a row:

```text
| 2026-09-29 | 2.1 | (security-eng) | Truth pass (docs/OS_GAP_REVIEW_2026-09-29.md medical-protocols-compliance-17/v01, documentation-dx-04/v02, agent-control-plane-10): AS-2 lists every live listener and port; DNS, SNTP and remote-LLM egress added to AS-3; LLM-generated Python added to AS-4; AS-5 states the unauthenticated EFS2 data plane; R-006 names server-pin enforcement instead of the unread `tls_verify_cert` flag; nonexistent control ids replaced. |
```

- [ ] **Step 11: Verify** — `python3 tools/compliance/ucf_export.py --check --rule ids 2>&1 | grep -c THREAT_MODEL` → `0`; `grep -n "tls_verify_cert: true" docs/compliance/THREAT_MODEL.md` → no output; `grep -c "AEAD tag rejects" docs/compliance/THREAT_MODEL.md` → `0`.

- [ ] **Step 12: Commit**

```bash
git add docs/compliance/THREAT_MODEL.md
git commit -m "docs(threat-model): v2.1 — real listener surface, DNS, generated code, EFS2 cipher

The threat model credited an AEAD tag on stored blocks (dead code) and a
tls_verify_cert flag nothing reads, omitted 8443/11112/11073 and DNS, and
denied that LLM-generated code runs on the device.

Refs: medical-protocols-compliance-17, medical-protocols-compliance-v01,
documentation-dx-v02, documentation-dx-04, agent-control-plane-10

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 5: Remaining compliance documents — real IDs, READINESS snapshot banner and generated status block

**Files:**
- Modify: `docs/compliance/READINESS_ASSESSMENT.md` (lines 1-25, 260, 275, 286-292)
- Modify: `docs/compliance/CRYPTO_MODULE_STATEMENT.md` (133, 256), `docs/compliance/KEY_CEREMONY.md` (110, 268), `docs/compliance/DPIA_TEMPLATE.md` (254), `docs/compliance/INHERITANCE_API_SPEC.md` (41, 143), `docs/compliance/specs/SP2-CR006-key-wrap.md` (246)
- Modify: `tools/compliance/ucf_export.py` (register the READINESS block)
- Test: `tests/python/test_ucf_export.py` (add one test)

**Interfaces:** Produces `render_status_summary(ucf: dict) -> str` and the `GENERATED_BLOCKS` entry `("docs/compliance/READINESS_ASSESSMENT.md", "ucf-status-summary", render_status_summary)`.

- [ ] **Step 1: Add the failing test** — append to class `ViewsRule` in `tests/python/test_ucf_export.py`:

```python
    def test_status_summary_counts(self):
        ucf = {"meta": {"reviewed": "2026-09-29"},
               "controls": [control(cid="A-001"), control(cid="A-002", status="partial"),
                            control(cid="A-003", status="partial"), control(cid="A-004", status="gap")]}
        body = ucf_export.render_status_summary(ucf)
        self.assertIn("| implemented | 1 | 25% |", body)
        self.assertIn("| partial | 2 | 50% |", body)
        self.assertIn("| gap | 1 | 25% |", body)
        self.assertIn("| **total** | **4** | |", body)
        self.assertIn(("docs/compliance/READINESS_ASSESSMENT.md", "ucf-status-summary",
                       ucf_export.render_status_summary), ucf_export.GENERATED_BLOCKS)
```

Run: `python3 tests/python/test_ucf_export.py ViewsRule.test_status_summary_counts`
Expected: `AttributeError: module 'ucf_export' has no attribute 'render_status_summary'`.

- [ ] **Step 2: Implement** — in `tools/compliance/ucf_export.py`, add after `render_treatment_plan` and replace the `GENERATED_BLOCKS` definition (move it below this function):

```python
def render_status_summary(ucf: dict) -> str:
    """Control-status table spliced into READINESS_ASSESSMENT.md so its
    counts can never again drift from the YAML (it said 27/44 implemented
    while the YAML said 31/44 — medical-protocols-compliance-17)."""
    controls = ucf.get("controls", [])
    total = len(controls)
    counts: dict[str, int] = {}
    for c in controls:
        s = c.get("current_state", {}).get("status", "gap")
        counts[s] = counts.get(s, 0) + 1
    reviewed = ucf.get("meta", {}).get("reviewed", "?")
    lines = [
        f"Control status generated from `docs/compliance/UCF_CONTROLS.yaml` (reviewed {reviewed}) by `tools/compliance/ucf_export.py --emit`.",
        "",
        "| Status | Controls | Share |",
        "|---|---:|---:|",
    ]
    for s in ("implemented", "partial", "gap", "n/a"):
        n = counts.get(s, 0)
        share = round(100 * n / total) if total else 0
        lines.append(f"| {s} | {n} | {share}% |")
    lines.append(f"| **total** | **{total}** | |")
    return "\n".join(lines)


GENERATED_BLOCKS: tuple[tuple[str, str, Callable[[dict], str]], ...] = (
    ("docs/compliance/READINESS_ASSESSMENT.md", "ucf-status-summary", render_status_summary),
)
```

and delete the earlier `GENERATED_BLOCKS: ... = ()` line near the top. (Python resolves the name at call time, so defining it after the renderers is correct.)

- [ ] **Step 3: READINESS banner and block** — insert after line 7 (`**Source documents:** …`) of `docs/compliance/READINESS_ASSESSMENT.md`:

```text

> **Historical snapshot (2026-05-06).** The narrative below describes the repository as it was on 2026-05-06 and is kept for audit history. Several statements are no longer true (the repository has been under git with six CI workflows, cargo-audit/cargo-deny and SBOM generation since May 2026). The current control status is the generated table below; the release gate is `docs/PRODUCTION_READINESS.md`; the current gap inventory is `docs/OS_GAP_REVIEW_2026-09-29.md`. A full re-baseline is owned by the COMPLY workstream.

### Current control status (generated)

<!-- BEGIN GENERATED: ucf-status-summary -->
<!-- END GENERATED: ucf-status-summary -->
```

- [ ] **Step 4: READINESS IDs** — line 260 `` `CR-009` `` → `` `DP-001` ``; line 275 `DLP-001` → `DP-002`; line 286 `` `LOG-004` `` → `` `LOG-001` ``; line 289 `` `NET-002` `` → `` `CR-002` `` (mTLS for inter-service comms is part of TLS 1.3 in transit); line 290 row → `| (no UCF control yet) | Encrypted backups with tested recovery | SP-3 |`; line 291 `` `THREAT-002` `` → `` `THM-001` ``; line 292 `` `ACCESS-REVIEW-001` `` → `` `AC-003` ``.

- [ ] **Step 5: Other documents** — make these replacements:

| File:line | Old | New |
|---|---|---|
| `docs/compliance/CRYPTO_MODULE_STATEMENT.md:133` | `**KEY-001 / KEY-002**` | `**KEY-002** (with CR-006 for the hardware key wrap)` |
| `docs/compliance/CRYPTO_MODULE_STATEMENT.md:256` | `(CR-001 .. CR-009, KEY-001, KEY-002, LOG-001)` | `(CR-001 … CR-007, KEY-002, LOG-001)` |
| `docs/compliance/KEY_CEREMONY.md:110` | `(consult IR-001)` | `(consult the incident-response procedure — no UCF control yet; tracked as cyber risk R-012)` |
| `docs/compliance/KEY_CEREMONY.md:268` | `assess per IR-001.` | `assess per the incident-response procedure (cyber risk R-012; no UCF control yet).` |
| `docs/compliance/DPIA_TEMPLATE.md:254` | `see DSR-001` | `see PRIV-002 and docs/compliance/DSR_HANDLING.md` |
| `docs/compliance/INHERITANCE_API_SPEC.md:41` | `CRY-001 (AES-256-GCM correctness)` | `CR-001 (AES-256-GCM correctness)` |
| `docs/compliance/INHERITANCE_API_SPEC.md:143` | `"CRY-001"` | `"CR-001"` |
| `docs/compliance/specs/SP2-CR006-key-wrap.md:246` | `IR-001` | `the incident-response procedure (cyber risk R-012)` |

- [ ] **Step 6: Emit and verify all rules except views-on-docs from later tasks**

Run: `python3 tools/compliance/ucf_export.py --emit --rule status --rule evidence --rule dupkeys` → `Emitted cross-walk views.`; then `sed -n '/BEGIN GENERATED: ucf-status-summary/,/END GENERATED/p' docs/compliance/READINESS_ASSESSMENT.md` shows `| implemented | 14 | 32% |`, `| partial | 28 | 64% |`, `| gap | 2 | 5% |`, `| **total** | **44** | |`.
Run: `python3 tools/compliance/ucf_export.py --check --strict` → `OK: 44 controls, 34 risks validated (dupkeys, evidence, ids, riskxref, status, views).`
Run: `python3 tests/python/test_ucf_export.py` → `Ran 22 tests` … `OK`.

- [ ] **Step 7: Commit**

```bash
git add tools/compliance/ucf_export.py tests/python/test_ucf_export.py docs/compliance/READINESS_ASSESSMENT.md docs/compliance/CRYPTO_MODULE_STATEMENT.md docs/compliance/KEY_CEREMONY.md docs/compliance/DPIA_TEMPLATE.md docs/compliance/INHERITANCE_API_SPEC.md docs/compliance/specs/SP2-CR006-key-wrap.md
git commit -m "docs(compliance): real control ids everywhere; READINESS status generated

READINESS_ASSESSMENT reported 27/44 implemented and cited seven ids absent
from the UCF; other compliance docs cited KEY-001, CR-009, CRY-001, IR-001,
DSR-001. The status table is now spliced from the YAML on every --emit.

Refs: medical-protocols-compliance-17, documentation-dx-16

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 6: Make the strict rules the default and run them on every push (delivers C-UCFCHECK)

**Files:**
- Modify: `tools/compliance/ucf_export.py` (`main()`, one line)
- Modify: `tests/python/test_ucf_export.py` (`MainEntry`)
- Modify: `.github/workflows/ci.yml` (job `ucf-drift`, lines 161-168)
- Modify: `.github/workflows/compliance.yml` (job `reference-paths-exist`, lines 38-60)
- Modify: `.pre-commit-config.yaml` (hook `ucf-yaml-lint`)

**Interfaces:** Produces the final C-UCFCHECK CLI semantics (Contracts section).

- [ ] **Step 1: Change the test to the new default** — in `MainEntry.test_strict_check_exit_codes` replace the first assertion line with

```python
            self.assertEqual(ucf_export.main(["--check", "--root", str(repo.root)]), 1)
```

Run: `python3 tests/python/test_ucf_export.py MainEntry` → `AssertionError: 0 != 1`.

- [ ] **Step 2: Flip the default** — in `main()` replace

```python
    selected = set(RULES) if args.strict else set(args.rule)
```

with

```python
    # 2026-09-29: every strict rule is on by default; --rule narrows the set
    # for debugging, --strict is kept as an accepted no-op for old callers.
    selected = set(args.rule) if args.rule else set(RULES)
```

Run: `python3 tests/python/test_ucf_export.py` → `OK`. Run: `python3 tools/compliance/ucf_export.py --check` → `OK: 44 controls, 34 risks validated (dupkeys, evidence, ids, riskxref, status, views).`

- [ ] **Step 3: ci.yml** — replace the `ucf-drift` job body steps (after `- run: pip install pyyaml`) with:

```yaml
      # UCF truth gate (TRUTH workstream, 2026-09-29; SOC2 CC4.1, ISO 27001
      # A.5.37, IEC 62304 §8.1.2). Unfiltered on purpose: a code-only PR that
      # renames a cited source file must fail here, and hand-edited
      # cross-walks must fail even when no compliance path changed.
      - run: python3 tests/python/test_ucf_export.py
      - run: python3 tools/compliance/ucf_export.py --check
```

- [ ] **Step 4: compliance.yml** — replace the inline-Python step `Verify implemented controls reference real files` (lines 45-60) with:

```yaml
      - name: Verify UCF evidence, ids and generated views
        run: python3 tools/compliance/ucf_export.py --check
```

(the SBOM steps that follow stay unchanged).

- [ ] **Step 5: pre-commit** — in `.pre-commit-config.yaml` hook `ucf-yaml-lint`, replace `entry:` and `files:` with:

```yaml
        entry: python3 tools/compliance/ucf_export.py --check
        files: ^(docs/compliance/.*|COMPLIANCE_.*\.md|SECURITY\.md|docs/PRODUCTION_READINESS\.md|tools/compliance/ucf_export\.py)$
```

- [ ] **Step 6: Verify the YAML is well-formed** — `python3 -c "import yaml;[yaml.safe_load(open(f)) for f in ('.github/workflows/ci.yml','.github/workflows/compliance.yml','.pre-commit-config.yaml')];print('ok')"` → `ok`.

- [ ] **Step 7: Commit**

```bash
git add tools/compliance/ucf_export.py tests/python/test_ucf_export.py .github/workflows/ci.yml .github/workflows/compliance.yml .pre-commit-config.yaml
git commit -m "ci(compliance): strict UCF truth gate on every push

--check now runs status, evidence, dupkeys, views, ids and riskxref by
default; ci.yml's unfiltered ucf-drift job runs it plus the host tests, so
reference rot and hand-edited cross-walks fail even on code-only PRs.

Refs: testing-ci-release-11, APPX testing-ci-release-v03 (pass 1),
documentation-dx-v01

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---
### Task 7: `doc_truth.py` gate (all checks, none enabled yet) wired into CI and Make

**Files:**
- Create: `tools/docs/doc_truth.py`
- Create: `tests/python/test_doc_truth.py`
- Modify: `.github/workflows/ci.yml` (add job `doc-truth` after `ucf-drift`)
- Modify: `Makefile` (add target `test-doc-truth` after `test-flash`, around line 4640)

**Interfaces:** Produces the doc_truth contract (Contracts section). `DEFAULT_CHECKS` starts empty; Tasks 8-19 each append the check(s) they make pass, so CI coverage grows with every fix without a big-bang switch.

- [ ] **Step 1: Write the failing tests** — create `tests/python/test_doc_truth.py`:

```python
#!/usr/bin/env python3
"""Host tests for tools/docs/doc_truth.py (TRUTH, 2026-09-29).

Every check runs against a throw-away repo root so the tests do not depend
on the state of the real docs. Frameworks: IEC 62304 §5.8.8, ISO 13485 §4.2.4.
"""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "docs"))
import doc_truth  # noqa: E402


class Root:
    def __init__(self, files: dict[str, str]):
        self._tmp = tempfile.TemporaryDirectory()
        self.path = Path(self._tmp.name)
        for rel, text in files.items():
            self.write(rel, text)

    def write(self, rel, text):
        p = self.path / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self._tmp.cleanup()


class StaleClaims(unittest.TestCase):
    def setUp(self):
        self._stale, self._req = doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS

    def tearDown(self):
        doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS = self._stale, self._req

    def test_stale_claim_regression_fails(self):
        doc_truth.STALE_CLAIMS = [("SECURITY.md", r"No DNS support", "documentation-dx-04")]
        doc_truth.REQUIRED_CLAIMS = []
        with Root({"SECURITY.md": "ok\n| No DNS support | x |\n"}) as r:
            errs = doc_truth.check_stale_claims(r.path)
        self.assertEqual(len(errs), 1)
        self.assertTrue(errs[0].startswith("SECURITY.md:2: corrected claim re-introduced (documentation-dx-04)"), errs)

    def test_required_claim_missing_fails(self):
        doc_truth.STALE_CLAIMS = []
        doc_truth.REQUIRED_CLAIMS = [("HANDBOOK.md", r"_audit\.export\(", "audit-logging-observability-12")]
        with Root({"HANDBOOK.md": "Use `audit tail`.\n"}) as r:
            errs = doc_truth.check_stale_claims(r.path)
            self.assertEqual(len(errs), 1)
            r.write("HANDBOOK.md", "Use `_audit.export(n)`.\n")
            self.assertEqual(doc_truth.check_stale_claims(r.path), [])


class MakeTargets(unittest.TestCase):
    def test_make_target_missing_fails(self):
        files = {
            "Makefile": "KERNEL_PROFILE ?= debug\nbuild:\n\t@echo b\nimage-%: build\n\t@echo i\n",
            "HANDBOOK.md": "Run `make build` then `make test-host`.\n"
                           "To make the image run `make image-orangepi-5b` or `make flash-<board>`.\n"
                           "```sh\nmake -C micropython_port all\n# make it pass\ncd openssl && sudo make install\n```\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_make_targets(r.path)
        self.assertEqual(errs, ["HANDBOOK.md:1: `make test-host` — no such Makefile target"])


class PrivatePaths(unittest.TestCase):
    def test_private_path_fails(self):
        files = {
            "HANDBOOK.md": "Memory files in `~/.claude/projects/-Users-x-OS/memory/`\n",
            "docs/ondevice_handbook/a.md": "see [/memories/p.md](/memories/p.md)\n",
            "docs/agent-resources/b.md": "clean\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_private_paths(r.path)
        self.assertEqual(len(errs), 2, errs)
        self.assertTrue(errs[0].startswith("HANDBOOK.md:1:"), errs)


class Links(unittest.TestCase):
    def test_broken_link_fails(self):
        files = {
            "README.md": "[ok](docs/a.md) [web](https://x.org) [anchor](#top) [bad](docs/missing.md)\n"
                         "```\n[fenced](nope.md)\n```\n",
            "docs/a.md": "[up](../README.md#x) [abs](/memories/p.md)\n",
            "docs/superpowers/plans/p.md": "[ignored](../../nothing.md)\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_links(r.path)
        self.assertEqual(sorted(errs), [
            "README.md:1: broken link docs/missing.md",
            "docs/a.md:1: broken link /memories/p.md",
        ])


class GrpcPaths(unittest.TestCase):
    def test_grpc_path_not_served_fails(self):
        files = {
            "src/kernel/grpc.rs": 'const A: &[u8] = b"/nexusai.device.v1.DeviceInfo/GetStatus";\n',
            "README.md": "- `/nexusai.device.v1.DeviceInfo/GetStatus`\n- `/root.device.v1.DeviceInfo/GetStatus`\n",
            "docs/MGMT_CHANNELS.md": "### Planned RPCs\n| `/nexusai.ota.v1/Stage` | x |\n",
        }
        with Root(files) as r:
            errs = doc_truth.check_grpc_paths(r.path)
        self.assertEqual(errs, ["README.md:2: gRPC path /root.device.v1.DeviceInfo/GetStatus is not served by src/kernel/grpc.rs"])


class OpenApi(unittest.TestCase):
    YAML = ("openapi: 3.1.0\ninfo:\n  title: t\n  version: 1.0.0\n  x-nexusai-served: false\n"
            "paths:\n  /a:\n    get: {}\n  /b:\n    x-status: planned\n    post: {}\n  /c:\n    post: {}\n")

    def _files(self, json_text):
        return {
            "docs/api/openapi.yaml": self.YAML,
            "docs/api/openapi.json": json_text,
            "src/kernel/mgmt_api.rs": 'let r = &[(b"GET", b"/a")];\npub fn init() {}\n',
            "src/main.rs": "fn kmain() {}\n",
        }

    def test_openapi_drift_and_planned_paths(self):
        import yaml
        good = json.dumps(yaml.safe_load(self.YAML), indent=2) + "\n"
        with Root(self._files(good)) as r:
            errs = doc_truth.check_openapi(r.path)
            self.assertEqual(errs, ["docs/api/openapi.yaml: path /c is not in the mgmt_api.rs route table and lacks `x-status: planned`"])
            r.write("docs/api/openapi.json", "{}\n")
            self.assertIn("docs/api/openapi.json differs from docs/api/openapi.yaml — run: python3 tools/docs/doc_truth.py --emit",
                          doc_truth.check_openapi(r.path))
            r.write("src/main.rs", "fn kmain() { kernel::mgmt_api::init(); }\n")
            errs = doc_truth.check_openapi(r.path)
            self.assertTrue(any("x-nexusai-served" in e for e in errs), errs)

    def test_emit_writes_openapi_json(self):
        with Root(self._files("{}\n")) as r:
            doc_truth.emit(r.path)
            import yaml
            self.assertEqual(json.loads((r.path / "docs/api/openapi.json").read_text()), yaml.safe_load(self.YAML))


class FfiAttrs(unittest.TestCase):
    C = ("static const mp_rom_map_elem_t agent_module_globals_table[] = {\n"
         "    { MP_ROM_QSTR(MP_QSTR___name__), MP_ROM_QSTR(MP_QSTR__agent) },\n"
         "    { MP_ROM_QSTR(MP_QSTR_run), MP_ROM_PTR(&agent_run_obj) },\n};\n"
         "MP_REGISTER_MODULE(MP_QSTR__agent, mp_module_agent);\n")

    def test_ffi_attr_missing_fails(self):
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "docs/agent-resources/recipes.md": "_agent.run('x')\n_agent.record_action(1)\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
        self.assertEqual(errs, ["docs/agent-resources/recipes.md:2: _agent.record_action is not registered in micropython_port/nexusai_mp.c"])

    def test_ffi_module_missing_fails(self):
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "docs/python_api/cellular.md": "- **Native FFI:** `_cellular` (modem)\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
        self.assertEqual(errs, ["docs/python_api/cellular.md:1: FFI module _cellular is not registered in micropython_port/nexusai_mp.c"])


class SiemSchema(unittest.TestCase):
    def test_siem_unknown_action_fails(self):
        files = {
            "src/kernel/audit.rs": "pub enum AuditAction {\n    AuthAttempt = 0,\n    AuthFailure = 2,\n}\n",
            "src/kernel/logging.rs": "macro_rules! klog_real { () => {} }\n",
            "docs/compliance/SIEM_ALERT_RULES.md": 'action=AuthFailure\n"action": "KeyExport"\nuse `klog_info!` and `format!`\n',
        }
        with Root(files) as r:
            errs = doc_truth.check_siem_schema(r.path)
        self.assertEqual(errs, [
            "docs/compliance/SIEM_ALERT_RULES.md:2: action 'KeyExport' is not an AuditAction variant",
            "docs/compliance/SIEM_ALERT_RULES.md:3: macro 'klog_info!' does not exist in src/",
        ])


class Version(unittest.TestCase):
    def test_version_identity(self):
        files = {
            "Cargo.toml": '[package]\nname = "nexusai"\nversion = "0.7.0"\n\n[dependencies]\nx = { version = "1" }\n',
            "CHANGELOG.md": "# Changelog\n\n## [0.6.1] — 2026-06-01\n",
            "branding.yaml": 'version: "1.0"\nfirmware_version: "DigiCyst-1.0.0-medical"\n',
        }
        with Root(files) as r:
            errs = doc_truth.check_version(r.path)
            self.assertEqual(len(errs), 3, errs)
            r.write("CHANGELOG.md", "# Changelog\n\n## [0.7.0] — Unreleased\n\n## [0.6.1] — 2026-06-01\n")
            r.write("branding.yaml", 'version: "{cargo_version}"\nfirmware_version: "DigiCyst-{cargo_version}-medical"\n')
            self.assertEqual(doc_truth.check_version(r.path), [])


class Main(unittest.TestCase):
    def test_main_exit_codes(self):
        with Root({"SECURITY.md": "No DNS support\n"}) as r:
            saved = doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS
            try:
                doc_truth.STALE_CLAIMS = [("SECURITY.md", r"No DNS support", "documentation-dx-04")]
                doc_truth.REQUIRED_CLAIMS = []
                self.assertEqual(doc_truth.main(["--check", "--only", "stale-claims", "--root", str(r.path)]), 1)
                r.write("SECURITY.md", "DNS resolver present\n")
                self.assertEqual(doc_truth.main(["--check", "--only", "stale-claims", "--root", str(r.path)]), 0)
            finally:
                doc_truth.STALE_CLAIMS, doc_truth.REQUIRED_CLAIMS = saved


if __name__ == "__main__":
    unittest.main()
```

- [ ] **Step 2: Run and watch it fail** — `python3 tests/python/test_doc_truth.py`
Expected: `ModuleNotFoundError: No module named 'doc_truth'`.

- [ ] **Step 3: Create `tools/docs/doc_truth.py`**

```python
#!/usr/bin/env python3
"""doc_truth.py — documentation-vs-code drift gate (TRUTH workstream, 2026-09-29).

docs/OS_GAP_REVIEW_2026-09-29.md found the operator and compliance docs
describing a device that does not exist ("No DNS support", "ping works on
the 5B", `audit tail`, `_agent.record_action`, `/root.device.v1`, HTTPS on
443, "125/125 tests") and nothing failed. Each check turns one class of
those defects into a CI failure.

Checks (python3 tools/docs/doc_truth.py --check [--only NAME ...] [--all]):
  stale-claims  STALE_CLAIMS regexes must not match; REQUIRED_CLAIMS must match
  make-targets  every `make <target>` in inline code or fenced blocks of the
                operator docs is a target of the top-level Makefile
  private-paths docs compiled into the image (HANDBOOK.md via handbook.rs,
                docs/ondevice_handbook, docs/agent-resources) carry no
                developer-private paths
  links         relative Markdown links in the operator docs resolve
  grpc-paths    gRPC method paths in operator docs are served by
                src/kernel/grpc.rs unless the line or its heading says planned
  openapi       docs/api/openapi.json equals openapi.yaml; yaml paths absent
                from the mgmt_api.rs route table carry `x-status: planned`;
                info.x-nexusai-served tracks whether mgmt_api::init() is called
  ffi-attrs     `_module.attr` references and FFI module names in agent,
                python and on-device docs exist in micropython_port/nexusai_mp.c
  siem-schema   AuditAction names and macros cited by SIEM_ALERT_RULES.md exist
  version       Cargo.toml version == newest CHANGELOG.md heading; branding.yaml
                derives firmware_version/version from it via {cargo_version}

--emit regenerates docs/api/openapi.json from docs/api/openapi.yaml.

Frameworks: IEC 62304 §5.8.8 (release documentation) + §8.1.2 (configuration
identification), ISO 13485 §4.2.4 (control of documents), SOC2 CC2.2,
IEC 81001-5-1 §7.2 (accuracy of security documentation).
"""
from __future__ import annotations

import argparse
import fnmatch
import json
import os
import re
import sys
from pathlib import Path

import yaml

REPO_ROOT = Path(__file__).resolve().parents[2]

CHECKS = ("stale-claims", "make-targets", "private-paths", "links", "grpc-paths",
          "openapi", "ffi-attrs", "siem-schema", "version")
# Checks run by a bare --check. Each doc-fix task appends the check it makes
# pass, so CI coverage grows with the fixes (Tasks 8-19 of the TRUTH plan).
DEFAULT_CHECKS: tuple[str, ...] = ()

# (relpath, regex, finding id). A match means a corrected claim came back.
STALE_CLAIMS: list[tuple[str, str, str]] = []
# (relpath, regex, finding id). The corrected wording must stay present.
REQUIRED_CLAIMS: list[tuple[str, str, str]] = []

ROOT_OPERATOR_DOCS = ("README.md", "HANDBOOK.md", "AGENTS.md", "SECURITY.md", "CHANGELOG.md")
# Internal planning notes and the frozen gap review are not operator docs.
EXCLUDED_DOC_PREFIXES = ("docs/superpowers/",)
EXCLUDED_DOC_GLOBS = ("docs/OS_GAP_REVIEW_*.md",)

FENCE_RE = re.compile(r"^(```|~~~)")
INLINE_CODE_RE = re.compile(r"`([^`\n]+)`")
MAKE_TARGET_LINE_RE = re.compile(r"^([A-Za-z0-9_.%/$(){}-][^:=#\t]*?)\s*::?(?!=)", re.M)
MAKE_CMD_RE = re.compile(
    r"(?<![\w-])make\s+((?:-\S+\s+|[A-Z_][A-Z0-9_]*=\S*\s+)*)([a-z][a-z0-9_.-]*)(?=[\s`'\";|)&]|$)")
PRIVATE_PATH_RE = re.compile(r"~/\.claude|\.claude/projects|/Users/[A-Za-z0-9_.-]+/|(?<![\w.])/memories/")
LINK_RE = re.compile(r"\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")
GRPC_SERVED_RE = re.compile(r'b"(/[A-Za-z0-9_.]+/[A-Za-z0-9_]+)"')
GRPC_DOC_RE = re.compile(r"(?<![\w/.])(/(?:grpc|nexusai|root)\.[A-Za-z0-9_.]*/[A-Za-z0-9_]+)")
ROUTE_RE = re.compile(r'b"(/[A-Za-z0-9_./$-]+)"')
MP_TABLE_RE = re.compile(r"static const mp_rom_map_elem_t (\w+)_globals_table\[\]\s*=\s*\{(.*?)\};", re.S)
MP_NAME_RE = re.compile(r"MP_QSTR___name__\)\s*,\s*MP_ROM_QSTR\(MP_QSTR_(\w+)\)")
MP_KEY_RE = re.compile(r"\{\s*MP_ROM_QSTR\(MP_QSTR_(\w+)\)\s*,")
MP_REGISTER_RE = re.compile(r"MP_REGISTER_MODULE\(MP_QSTR_(\w+)")
FFI_ATTR_RE = re.compile(r"(?<![\w.])(_[a-z][a-z0-9_]*)\.([A-Za-z_]\w*)")
FFI_MODULE_RE = re.compile(r"`(_[a-z][a-z0-9_]*)`\s*(?:FFI|module)|Native FFI:\*\*\s*`(_[a-z][a-z0-9_]*)`")
AUDIT_ENUM_RE = re.compile(r"pub enum AuditAction\s*\{(.*?)\n\}", re.S)
VARIANT_RE = re.compile(r"^\s*([A-Z][A-Za-z0-9]*)\s*=\s*\d+\s*,", re.M)
SIEM_ACTION_RE = re.compile(r"""action"?\s*[=:]\s*["'`]?([A-Z][A-Za-z]+)""")
SIEM_MACRO_RE = re.compile(r"`([a-z_][a-z0-9_]*)!`")
RUST_STD_MACROS = frozenset({"format", "println", "write", "writeln", "vec", "assert", "assert_eq",
                             "panic", "include_str", "env", "matches", "concat", "cfg", "debug_assert"})
SIEM_REL = "docs/compliance/SIEM_ALERT_RULES.md"


def _read(path: Path) -> str:
    return path.read_text(errors="replace")


def operator_docs(root: Path) -> list[str]:
    rels = [r for r in ROOT_OPERATOR_DOCS if (root / r).exists()]
    docs = root / "docs"
    if docs.exists():
        for p in sorted(docs.rglob("*.md")):
            rel = p.relative_to(root).as_posix()
            if rel.startswith(EXCLUDED_DOC_PREFIXES) or any(fnmatch.fnmatch(rel, g) for g in EXCLUDED_DOC_GLOBS):
                continue
            rels.append(rel)
    return rels


def on_device_docs(root: Path) -> list[str]:
    rels = ["HANDBOOK.md"] if (root / "HANDBOOK.md").exists() else []
    for d in ("docs/ondevice_handbook", "docs/agent-resources"):
        if (root / d).exists():
            rels += sorted(p.relative_to(root).as_posix() for p in (root / d).glob("*.md"))
    return rels


def code_fragments(text: str):
    """Yield (lineno, code) for fenced-block lines and inline code spans."""
    in_fence = False
    for lineno, line in enumerate(text.splitlines(), 1):
        if FENCE_RE.match(line.lstrip()):
            in_fence = not in_fence
            continue
        if in_fence:
            yield lineno, line
        else:
            for m in INLINE_CODE_RE.finditer(line):
                yield lineno, m.group(1)


def prose_lines(text: str):
    """Yield (lineno, line) outside fenced blocks, inline code removed."""
    in_fence = False
    for lineno, line in enumerate(text.splitlines(), 1):
        if FENCE_RE.match(line.lstrip()):
            in_fence = not in_fence
            continue
        if not in_fence:
            yield lineno, INLINE_CODE_RE.sub("", line)


# ── stale-claims ────────────────────────────────────────────────────────────

def check_stale_claims(root: Path) -> list[str]:
    errors: list[str] = []
    for rel, pattern, fid in STALE_CLAIMS:
        path = root / rel
        if not path.exists():
            errors.append(f"{rel}: missing (stale-claim rule {fid})")
            continue
        text = _read(path)
        for m in re.finditer(pattern, text, re.M):
            line = text.count("\n", 0, m.start()) + 1
            errors.append(f"{rel}:{line}: corrected claim re-introduced ({fid}): {m.group(0)[:80]!r}")
    for rel, pattern, fid in REQUIRED_CLAIMS:
        path = root / rel
        if not path.exists() or not re.search(pattern, _read(path), re.M):
            errors.append(f"{rel}: required corrected wording missing ({fid}): /{pattern}/")
    return errors


# ── make-targets ────────────────────────────────────────────────────────────

def makefile_targets(root: Path) -> tuple[set[str], list[re.Pattern]]:
    names: set[str] = set()
    patterns: list[re.Pattern] = []
    for m in MAKE_TARGET_LINE_RE.finditer(_read(root / "Makefile")):
        for tok in m.group(1).split():
            if tok.startswith(".") or "$" in tok:
                continue
            if "%" in tok:
                patterns.append(re.compile(re.escape(tok).replace("%", ".+") + "$"))
            else:
                names.add(tok)
    return names, patterns


def check_make_targets(root: Path) -> list[str]:
    names, patterns = makefile_targets(root)
    errors: list[str] = []
    for rel in operator_docs(root):
        for lineno, code in code_fragments(_read(root / rel)):
            if code.lstrip().startswith("#"):
                continue  # shell comment
            for m in MAKE_CMD_RE.finditer(code):
                before = code[: m.start()]
                if re.search(r"(^|\s)-[Cf]\s", m.group(1)) or re.search(r"\bcd\s", before) \
                        or before.rstrip().endswith("sudo"):
                    continue  # another project's Makefile
                target = m.group(2)
                if target in names or any(p.match(target) for p in patterns):
                    continue
                errors.append(f"{rel}:{lineno}: `make {target}` — no such Makefile target")
    return errors


# ── private-paths ───────────────────────────────────────────────────────────

def check_private_paths(root: Path) -> list[str]:
    errors: list[str] = []
    for rel in on_device_docs(root):
        for lineno, line in enumerate(_read(root / rel).splitlines(), 1):
            m = PRIVATE_PATH_RE.search(line)
            if m:
                errors.append(f"{rel}:{lineno}: developer-private path {m.group(0)!r} in a document compiled into the image")
    return errors


# ── links ───────────────────────────────────────────────────────────────────

def check_links(root: Path) -> list[str]:
    errors: list[str] = []
    for rel in operator_docs(root):
        base = (root / rel).parent
        for lineno, line in prose_lines(_read(root / rel)):
            for m in LINK_RE.finditer(line):
                url = m.group(1)
                if re.match(r"^[a-z][a-z0-9+.-]*:", url) or url.startswith(("#", "<")):
                    continue
                target = url.split("#")[0]
                if not target:
                    continue
                if target.startswith("/"):
                    resolved = root / target.lstrip("/")
                else:
                    resolved = Path(os.path.normpath(base / target))
                if not resolved.exists():
                    errors.append(f"{rel}:{lineno}: broken link {url.split('#')[0]}")
    return errors


# ── grpc-paths ──────────────────────────────────────────────────────────────

def check_grpc_paths(root: Path) -> list[str]:
    served = set(GRPC_SERVED_RE.findall(_read(root / "src/kernel/grpc.rs")))
    rels = [r for r in ("README.md", "HANDBOOK.md", "docs/MGMT_CHANNELS.md") if (root / r).exists()]
    for d in ("docs/api", "docs/ondevice_handbook"):
        if (root / d).exists():
            rels += sorted(p.relative_to(root).as_posix() for p in (root / d).glob("*.md"))
    errors: list[str] = []
    for rel in rels:
        heading = ""
        for lineno, line in enumerate(_read(root / rel).splitlines(), 1):
            if line.startswith("#"):
                heading = line
            for m in GRPC_DOC_RE.finditer(line):
                path = m.group(1)
                if path in served or "planned" in heading.lower() or "planned" in line.lower():
                    continue
                errors.append(f"{rel}:{lineno}: gRPC path {path} is not served by src/kernel/grpc.rs")
    return errors


# ── openapi ─────────────────────────────────────────────────────────────────

def _mgmt_init_called(root: Path) -> bool:
    for p in (root / "src").rglob("*.rs"):
        if p.name == "mgmt_api.rs":
            continue
        if "mgmt_api::init(" in _read(p):
            return True
    return False


def check_openapi(root: Path) -> list[str]:
    spec = yaml.safe_load(_read(root / "docs/api/openapi.yaml"))
    errors: list[str] = []
    try:
        as_json = json.loads(_read(root / "docs/api/openapi.json"))
    except json.JSONDecodeError:
        as_json = None
    if as_json != spec:
        errors.append("docs/api/openapi.json differs from docs/api/openapi.yaml — run: python3 tools/docs/doc_truth.py --emit")
    routes = set(ROUTE_RE.findall(_read(root / "src/kernel/mgmt_api.rs")))
    for path, item in (spec.get("paths") or {}).items():
        if path in routes or (isinstance(item, dict) and item.get("x-status") == "planned"):
            continue
        errors.append(f"docs/api/openapi.yaml: path {path} is not in the mgmt_api.rs route table and lacks `x-status: planned`")
    served_flag = (spec.get("info") or {}).get("x-nexusai-served")
    called = _mgmt_init_called(root)
    if not called and served_flag is not False:
        errors.append("docs/api/openapi.yaml: mgmt_api::init() has no caller, so info.x-nexusai-served must be false")
    if called and served_flag is not True:
        errors.append("docs/api/openapi.yaml: mgmt_api::init() is now called — set info.x-nexusai-served: true and drop the not-served banners")
    return errors


def emit(root: Path) -> None:
    spec = yaml.safe_load(_read(root / "docs/api/openapi.yaml"))
    (root / "docs/api/openapi.json").write_text(json.dumps(spec, indent=2, ensure_ascii=False) + "\n")


# ── ffi-attrs ───────────────────────────────────────────────────────────────

def ffi_surface(root: Path) -> dict[str, set[str]]:
    c = _read(root / "micropython_port/nexusai_mp.c")
    mods: dict[str, set[str]] = {m: set() for m in MP_REGISTER_RE.findall(c)}
    for m in MP_TABLE_RE.finditer(c):
        name = MP_NAME_RE.search(m.group(2))
        if not name:
            continue
        mods.setdefault(name.group(1), set()).update(
            k for k in MP_KEY_RE.findall(m.group(2)) if k != "__name__")
    return mods


def check_ffi_attrs(root: Path) -> list[str]:
    mods = ffi_surface(root)
    rels: list[str] = []
    for d in ("docs/agent-resources", "docs/python_api", "docs/ondevice_handbook"):
        if (root / d).exists():
            rels += sorted(p.relative_to(root).as_posix() for p in (root / d).glob("*.md"))
    errors: list[str] = []
    for rel in rels:
        for lineno, line in enumerate(_read(root / rel).splitlines(), 1):
            for m in FFI_ATTR_RE.finditer(line):
                mod, attr = m.groups()
                if mod in mods and attr not in mods[mod]:
                    errors.append(f"{rel}:{lineno}: {mod}.{attr} is not registered in micropython_port/nexusai_mp.c")
            for m in FFI_MODULE_RE.finditer(line):
                name = m.group(1) or m.group(2)
                if name not in mods:
                    errors.append(f"{rel}:{lineno}: FFI module {name} is not registered in micropython_port/nexusai_mp.c")
    return errors


# ── siem-schema ─────────────────────────────────────────────────────────────

def check_siem_schema(root: Path) -> list[str]:
    m = AUDIT_ENUM_RE.search(_read(root / "src/kernel/audit.rs"))
    variants = set(VARIANT_RE.findall(m.group(1))) if m else set()
    macros: set[str] = set()
    for p in (root / "src").rglob("*.rs"):
        macros.update(re.findall(r"macro_rules!\s*([a-z_][a-z0-9_]*)", _read(p)))
    errors: list[str] = []
    for lineno, line in enumerate(_read(root / SIEM_REL).splitlines(), 1):
        for a in SIEM_ACTION_RE.finditer(line):
            if a.group(1) not in variants:
                errors.append(f"{SIEM_REL}:{lineno}: action '{a.group(1)}' is not an AuditAction variant")
        for mac in SIEM_MACRO_RE.finditer(line):
            if mac.group(1) not in macros and mac.group(1) not in RUST_STD_MACROS:
                errors.append(f"{SIEM_REL}:{lineno}: macro '{mac.group(1)}!' does not exist in src/")
    return errors


# ── version ─────────────────────────────────────────────────────────────────

def cargo_version(root: Path) -> str | None:
    text = _read(root / "Cargo.toml")
    start = text.find("[package]")
    if start < 0:
        return None
    section = text[start:]
    nxt = re.search(r"^\[", section[1:], re.M)
    if nxt:
        section = section[: nxt.start() + 1]
    m = re.search(r'^version\s*=\s*"([^"]+)"', section, re.M)
    return m.group(1) if m else None


def check_version(root: Path) -> list[str]:
    errors: list[str] = []
    ver = cargo_version(root)
    changelog = root / "CHANGELOG.md"
    if not changelog.exists():
        errors.append("CHANGELOG.md missing (IEC 62304 §8.3 configuration status accounting)")
    else:
        h = re.search(r"^## \[([^\]]+)\]", _read(changelog), re.M)
        if not h or h.group(1) != ver:
            errors.append(f"CHANGELOG.md newest heading {h.group(1) if h else None!r} != Cargo.toml version {ver!r}")
    branding = yaml.safe_load(_read(root / "branding.yaml")) or {}
    for key in ("firmware_version", "version"):
        if "{cargo_version}" not in str(branding.get(key, "")):
            errors.append(f"branding.yaml {key} must contain the {{cargo_version}} placeholder (single version identity)")
    return errors


CHECK_FUNCS = {
    "stale-claims": check_stale_claims,
    "make-targets": check_make_targets,
    "private-paths": check_private_paths,
    "links": check_links,
    "grpc-paths": check_grpc_paths,
    "openapi": check_openapi,
    "ffi-attrs": check_ffi_attrs,
    "siem-schema": check_siem_schema,
    "version": check_version,
}


def run_checks(root: Path, only: set[str] | None = None) -> list[str]:
    names = only if only else set(DEFAULT_CHECKS)
    errors: list[str] = []
    for name in CHECKS:
        if name in names:
            errors += CHECK_FUNCS[name](root)
    return errors


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true", help="run the checks (default when --emit absent)")
    p.add_argument("--emit", action="store_true", help="regenerate docs/api/openapi.json")
    p.add_argument("--only", action="append", choices=CHECKS, default=[])
    p.add_argument("--all", action="store_true", help="run every check, enabled or not")
    p.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = p.parse_args(argv)
    if args.emit:
        emit(args.root)
        print("Emitted docs/api/openapi.json.")
    only = set(CHECKS) if args.all else (set(args.only) or None)
    errors = run_checks(args.root, only)
    if errors:
        print("Documentation truth errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1
    ran = sorted(only) if only else sorted(DEFAULT_CHECKS)
    print(f"OK: doc truth ({', '.join(ran) or 'no checks enabled'}).")
    return 0


if __name__ == "__main__":
    sys.exit(main())
```

- [ ] **Step 4: Run the host tests** — `python3 tests/python/test_doc_truth.py`
Expected: `Ran 13 tests` … `OK`.

- [ ] **Step 5: See today's defects** — `python3 tools/docs/doc_truth.py --check --only make-targets --only private-paths --only links --only grpc-paths --only ffi-attrs 2>&1 | tail -60`
Expected: exit 1 with `HANDBOOK.md:1498: \`make test-host\``, `HANDBOOK.md:160: developer-private path '~/.claude'`, `docs/ondevice_handbook`/`agent-resources` clean, 11 `broken link` lines (README `dist/sbom/`, `docs/GUI_PYTHON_TESTING.md` `../../Makefile`, 8 × `docs/gui_widget_screenshot_comparison.md` `.state/…`, `docs/aarch64-kvm.md` `/memories/preferences.md`), `README.md:917/918/943` gRPC `/root.…` paths, and 40 FFI errors (38 unregistered `_module.attr` references, 2 unregistered `_cellular` module references) that Task 12 fixes.

- [ ] **Step 6: Wire into CI** — add to `.github/workflows/ci.yml` after the `ucf-drift` job:

```yaml
  # Documentation truth gate (TRUTH workstream, 2026-09-29; IEC 62304 §5.8.8,
  # ISO 13485 §4.2.4, SOC2 CC2.2). Runs the checks enabled in
  # tools/docs/doc_truth.py DEFAULT_CHECKS plus the host tests of the gate
  # tools; unfiltered so a code change that orphans a doc claim fails.
  doc-truth:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
      - uses: actions/setup-python@v5
        with: { python-version: "3.11" }
      - run: pip install pyyaml
      - run: python3 tests/python/test_doc_truth.py
      - run: python3 tools/docs/doc_truth.py --check
```

- [ ] **Step 7: Make target** — add after the `test-flash` recipe in `Makefile`:

```make
## Documentation / compliance truth gates (TRUTH workstream, 2026-09-29).
## Host-only, no QEMU and no cargo; ci.yml jobs ucf-drift + doc-truth run
## the same commands. Needs PyYAML in $(PYTHON).
.PHONY: test-doc-truth
test-doc-truth:
	@$(PYTHON) tests/python/test_ucf_export.py
	@$(PYTHON) tests/python/test_doc_truth.py
	@$(PYTHON) tools/compliance/ucf_export.py --check
	@$(PYTHON) tools/docs/doc_truth.py --check
```

Run: `make test-doc-truth` → both test files `OK`, `OK: 44 controls … (dupkeys, evidence, ids, riskxref, status, views).`, `OK: doc truth (no checks enabled).`

- [ ] **Step 8: Commit**

```bash
git add tools/docs/doc_truth.py tests/python/test_doc_truth.py .github/workflows/ci.yml Makefile
git commit -m "feat(docs): doc_truth gate for claims, make targets, links, API and FFI names

Nine host-only checks turn the documentation defects found by the
2026-09-29 gap review into CI failures; each later doc fix enables the
check it satisfies via DEFAULT_CHECKS.

Refs: documentation-dx-13, documentation-dx-20, documentation-dx-v03,
agent-control-plane-17, APPX documentation-dx-v05

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---
### Task 8: HANDBOOK truth (the on-device handbook) + broken links; enable four doc checks

**Files:**
- Modify: `HANDBOOK.md` (lines 49-50, 58-60, 72, 75, 112, 160-162, 360-364, 854-857, 887, 915-916, 940, 1012-1014, 1020-1030, 1139-1147, 1184-1199, 1342, 1350, 1390-1391, 1480, 1498)
- Modify: `README.md` line 7 (badge link), `docs/GUI_PYTHON_TESTING.md:287`, `docs/aarch64-kvm.md:22-23`, `docs/gui_widget_screenshot_comparison.md` (8 image links)
- Modify: `tools/docs/doc_truth.py` (`STALE_CLAIMS`, `REQUIRED_CLAIMS`, `DEFAULT_CHECKS`)

**Interfaces:** Consumes Task 7 checks. `HANDBOOK.md` is `include_str!`'d into the image (`src/kernel/handbook.rs:115`) and RAG-indexed, so every sentence here is also answered back to operators by the on-device assistant.

- [ ] **Step 1: Add the regression rows (failing)** — in `tools/docs/doc_truth.py` replace the empty lists:

```python
STALE_CLAIMS: list[tuple[str, str, str]] = [
    # compliance corpus (Tasks 3-4)
    ("docs/compliance/RISK_FILE_14971.md", r"^  2\. Watchdog and panic-handler that captures", "platform-boot-time-power-v01"),
    ("docs/compliance/THREAT_MODEL.md", r"tls_verify_cert: true", "documentation-dx-v02"),
    ("docs/compliance/THREAT_MODEL.md", r"AEAD tag rejects modified ciphertext", "medical-protocols-compliance-v01"),
    # HANDBOOK.md (compiled into the image)
    ("HANDBOOK.md", r"page-table-per-process design", "python-runtime-gui-22"),
    ("HANDBOOK.md", r"TTBR0 = per-process page table", "python-runtime-gui-22"),
    ("HANDBOOK.md", r"Every privileged operation lands a hash-chained", "critic table: audit chain"),
    ("HANDBOOK.md", r"ChaCha20 \+ per-block keys", "critic table: per-block keys"),
    ("HANDBOOK.md", r"`audit tail`|audit_log_export\(\)", "audit-logging-observability-12"),
    ("HANDBOOK.md", r"/var/log/audit\.log", "audit-logging-observability-12"),
    ("HANDBOOK.md", r"default release build", "documentation-dx-13"),
    ("HANDBOOK.md", r"7700\+ lines", "documentation-dx-13"),
    ("HANDBOOK.md", r"live under\s+`docs/compliance/`", "documentation-dx-13"),
    ("HANDBOOK.md", r"The five blockers", "documentation-dx-13"),
    ("HANDBOOK.md", r"Local LLM \(TinyLlama", "documentation-dx-13"),
    ("HANDBOOK.md", r"`ping <ip>` works as on QEMU", "networking-01 / critic table"),
    ("HANDBOOK.md", r"Out of the box, `validate_hipaa\(\)` requires", "ai-runtime-v01 / critic table"),
    ("HANDBOOK.md", r"hostname allow-list AND a resolved", "networking-10 / critic table"),
]
REQUIRED_CLAIMS: list[tuple[str, str, str]] = [
    ("HANDBOOK.md", r"_audit\.export\(", "audit-logging-observability-12"),
    ("HANDBOOK.md", r"The authoritative, numbered list is \[docs/PRODUCTION_READINESS\.md\]", "documentation-dx-13"),
    ("HANDBOOK.md", r"The local UART console is the exception", "critic table: every privileged action"),
]
```

Run: `python3 tools/docs/doc_truth.py --check --only stale-claims --only make-targets --only private-paths --only links 2>&1 | grep -c ':'`
Expected: exit 1 and about 32 error lines (14 HANDBOOK stale matches, 3 required-missing, `make test-host`, the private path, 11 broken links).

- [ ] **Step 2: HANDBOOK edits.** Apply each replacement (old text is exact; line numbers are from 2026-09-29):

| Lines | Old | New |
|---|---|---|
| 49-50 | `userspace separation in the conventional sense; isolation comes from` / `the sandbox capability layer + RBAC + page-table-per-process design.` | `userspace separation: MicroPython and agent-generated code run at EL1 in` / `the kernel address space through direct FFI (RFC 0001 — the EL0 /` / `per-process page-table scaffolding has no callers). What limits a script` / `is the capability sandbox — which today runs every script as one default` / `identity with path scoping off — plus RBAC at the network dispatch sites.` |
| 58-60 | `identity is unique, and every privileged operation is audit-logged` / `to a tamper-evident chain.` | `identity is unique, and privileged operations are audit-logged to a` / `hash chain. These are release targets, not current facts: see` / `docs/PRODUCTION_READINESS.md for what is still open (console verbs are` / `largely unaudited and audit timestamps are an event counter today).` |
| 72 | the `Single linear address space (kernel) + per-process VA (user)` table row | see block D below |
| 75 | the `End-to-end audit chain` table row | see block D below |
| 112 | `   │   * fs (encrypted; ChaCha20 + per-block keys)                │` | `   │   * fs (ChaCha20 XOR data, HMAC metadata, no data tag)       │` — pad with spaces so the right `│` lines up with lines 111 and 113 |
| 160-162 | `Memory files in \`~/.claude/projects/-Users-oeminaga-OS/memory/\` archive` / `the design rationales for major hardening waves (peer-pin, SHM PA→VA,` / `TLS, sandbox, parsers).` | `Design rationales for the major hardening waves (peer-pin, SHM PA→VA,` / `TLS, sandbox, parsers) are recorded in the dated comments of the modules` / `themselves and in docs/rfcs/.` |
| 360-364 | the paragraph from `The audit log is a hash-chained file at \`/var/log/audit.log\`.` to `Python to retrieve recent entries.` | `The audit log is a hash-chained file at \`/var/log/audit.chain\` (rotated` / `to \`audit.chain.prev\`, seed in \`/var/log/audit.seed\`). Each entry is` / `\`(timestamp, user_id, action, resource, result, data_hash,` / `prev_entry_hash)\`; \`timestamp\` is a per-boot event counter, not wall-clock` / `time. From Python, \`_audit.count()\` and \`_audit.export(n)\` return the` / `in-RAM ring (16-byte records without the resource string or hash; needs` / `the RbacChange capability). There is no console \`audit\` command and no` / `on-device verifier of the persisted chain yet (AUDIT workstream).` |
| 854-857 | the `> **Every privileged action requires (a) …` quote (4 lines) | `> **Every privileged action arriving over HTTPS, gRPC, SSH or the Python` / `> syscall bridge requires (a) an authenticated session, (b) a verified` / `> peer-binding still matching the session, and (c) RBAC permission for` / `> the requested action — checked on every call.**` / `> The local UART console is the exception: it grants every verb without a` / `> login (SECURITY.md › Known Limitations; CONSOLE workstream).` |
| 887 | `must hold a fresh step-up grant within \`STEP_UP_TTL_S\` seconds.` | `must hold a fresh step-up grant within \`STEP_UP_TTL_S\` — measured today in` / `audit event ticks, not seconds, because the kernel has no wall clock` / `(security-crypto-trust-v03; TIME workstream).` |
| 915-916 | `- **Backend:** \`kernel::audit::AUDIT_LOG\`, hash-chained, persisted to` / `  \`/var/log/audit.log\` in the encrypted FS.` | `- **Backend:** \`kernel::audit::AUDIT_LOG\`, hash-chained, persisted to` / `  \`/var/log/audit.chain\` in the EFS2 volume.` |
| 940 | `  prints ring/PHY diagnostics; \`ping <ip>\` works as on QEMU. The DWMAC core` | `  prints ring/PHY diagnostics. Inbound traffic works (replies go to the` / `  sender's MAC), but every outbound path — \`ping\`, DNS, \`time sync\`, OTA` / `  fetch, remote LLM — still needs the QEMU gateway 10.0.2.2's MAC, so none` / `  of them reaches a real LAN host yet (networking-01; NET workstream). The DWMAC core` |
| 1012-1014 | `\`net_policy::NET_POLICY\` enforces a hostname allow-list AND a resolved` / `IPv4 allow-list (anti-rebinding) on every outbound connect.  Configure` / `via the persistent policy file in the encrypted FS.` | `\`net_policy::NET_POLICY\` enforces a hostname allow-list and re-checks the` / `resolved IPv4 address (anti-rebinding) on outbound connects. The IPv4` / `check admits every public address unless explicit CIDRs are configured,` / `and boot pre-allows the OpenAI / Anthropic / Azure / NTP hosts` / `(networking-10; EGRESS workstream). Configure via the persistent policy` / `file in the EFS2 volume.` |
| 1020-1030 | heading `### 8.1 Local LLM (TinyLlama / TinyStories)` through `keys persist via the FDE seed.` | see block A below |
| 1139-1147 | `Out of the box, \`validate_hipaa()\` requires \`baa_signed=true\`.  An` / `operator who hasn't run \`hipaa baa-sign\` will see:` … `without explicit attestation.  Two paths to unblock:` | see block B below |
| 1184-1199 | `### 9.2 The five blockers` through `explains why internal audit alone doesn't satisfy this gate).` | see block C below |
| 1342 | `make build                              # default release build` | `make build                              # KERNEL_PROFILE=debug by default; board images use release` |
| 1350 | `— 7700+ lines of pure-logic mirrors that compile on the host.` | `— the host suite; it #[path]-mounts pure kernel/driver modules and also` / `carries hand-written mirrors of modules that cannot be mounted.` |
| 1390-1391 | `Generated cross-walks (\`docs/compliance/COMPLIANCE_SOC2_CONTROLS.md\`, etc.) live under` / `\`docs/compliance/\` — never edit them by hand.` | `Generated cross-walks (\`COMPLIANCE_*_CONTROLS.md\` at the repo root, plus` / `\`docs/compliance/ISO27001_SOA.md\`, \`IEC62304_TRACEABILITY.csv\`,` / `\`RISK_TREATMENT_PLAN.md\`) are never edited by hand; \`ucf_export.py --check\`` / `fails in CI when they drift.` |
| 1480 | the `/var/log/audit.log` row of the paths table | see block D below |
| 1498 | the `make test-host` row of the make-target table | see block D below |

Block D (table rows; each replaces the whole original row):

~~~text
line 72:
| **Single kernel address space** | Everything, including MicroPython and agent-generated code, runs at EL1. The EL0 / per-process TTBR0 scaffolding in vm.rs / process.rs has no callers (RFC 0001). |

line 75:
| **Hash-chained audit log** | Security events land a hash-chained AuditEntry persisted to /var/log/audit.chain. Limits today: timestamps are an event counter, most console verbs are unaudited, and the first entry of each RK3588 boot links to a zero seed (AUDIT / TIME workstreams). |

line 1480:
| `/var/log/audit.chain` | Hash-chained audit trail (`audit.chain.prev` after rotation; seed in `audit.seed`) |

line 1498 (one row becomes two):
| `cargo test-host` (cargo alias; no make target) | Host-target tests |
| `make test-doc-truth` | Compliance and documentation truth gates |
~~~

Block A (replaces lines 1020-1030):

~~~text
### 8.1 Local LLM (Qwen2.5 packs by default)

The kernel can run a small LLM locally for offline inference.

```sh
make stage-qwen25           # primary model: Qwen2.5 Q4_0 GGUF -> .state/qwen25.nxllm
make stage-qwen25-05b       # planner-slot model (Qwen2.5-0.5B)
make run-llm                # boot with the local model
```

Board images take the packs named by `LLM_REAL_FLAT_PACK` and
`LLM_PLANNER_FLAT_PACK` (Makefile). `make pack-tinyllama` still stages the
small TinyLlama pack for quick QEMU demos. At the prompt, type a question —
the kernel routes through `llm_engine::infer_local`. The model is loaded
from the EFS2 volume or a raw disk-blob LBA.
~~~

Block B (replaces lines 1139-1147):

~~~text
`validate_hipaa()` requires `baa_signed=true`, but the shipped default of
`baa_signed` is **true** (`src/kernel/security_config.rs:60`), so out of the
box remote inference is permitted without any attestation (ai-runtime-v01;
the EGRESS workstream flips the default). After `hipaa baa-revoke` an
operator sees:

```
console: remote unavailable (hipaa-not-configured); trying local
```

With the BAA bit cleared the kernel refuses to ship prompts off-device.
Two paths to unblock:
~~~

Block C (replaces lines 1184-1199):

~~~text
### 9.2 Release blockers

The authoritative, numbered list is [docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md);
most of its blockers are code-side. The provisioning tool
([§10](#10-per-device-provisioning)) covers only the operator-supplied
inputs — FDE seed strategy, device TLS certificate/key and a persistent SSH
host key. The external TLS audit is a third-party engagement
([docs/security/AUDIT_TOOLING.md](docs/security/AUDIT_TOOLING.md) explains
why internal audit alone does not satisfy that gate).
~~~

- [ ] **Step 3: Link fixes**
  - `README.md:7`: `](dist/sbom/)` → `](tools/compliance/generate_sbom.sh)`.
  - `docs/GUI_PYTHON_TESTING.md:287`: `(../../Makefile#L803)` → `(../Makefile)`.
  - `docs/aarch64-kvm.md:22-23`: `ISV-assertion bug — see [/memories/preferences.md](/memories/preferences.md)` / `or the comment block above` → `ISV-assertion bug — see the comment block above`.
  - `docs/gui_widget_screenshot_comparison.md`: run

```bash
python3 - <<'PY'
import pathlib, re
p = pathlib.Path("docs/gui_widget_screenshot_comparison.md")
t = p.read_text()
t = re.sub(r"!\[([^\]]*)\]\(\.\./(\.state/[^)]+)\)", r"`\1: \2` (untracked local capture)", t)
p.write_text(t)
PY
```

- [ ] **Step 4: Enable the checks** — in `tools/docs/doc_truth.py` set

```python
DEFAULT_CHECKS: tuple[str, ...] = ("stale-claims", "make-targets", "private-paths", "links")
```

- [ ] **Step 5: Verify** — `python3 tools/docs/doc_truth.py --check` → `OK: doc truth (links, make-targets, private-paths, stale-claims).`; `python3 tests/python/test_doc_truth.py` → `OK`; `grep -n "claude\|/Users/" HANDBOOK.md` → no output.

- [ ] **Step 6: QEMU spot check of the embedded copy** — `make run-8s` is interactive-only; instead confirm the embedded source: `grep -c "include_str!(\"../../HANDBOOK.md\")" src/kernel/handbook.rs` → `1` (the next image build embeds the corrected text; the board batch checks it on silicon).

- [ ] **Step 7: Commit**

```bash
git add HANDBOOK.md README.md docs/GUI_PYTHON_TESTING.md docs/aarch64-kvm.md docs/gui_widget_screenshot_comparison.md tools/docs/doc_truth.py
git commit -m "docs(handbook): remove private paths and false claims from the on-device handbook

HANDBOOK.md is compiled into the image and RAG-indexed, yet shipped a
developer-private path, a nonexistent make target, audit commands that do
not exist, page-table isolation that is inert, 'ping works on the 5B' and an
out-of-box BAA gate that is the opposite of the default. Enable the
stale-claims, make-targets, private-paths and links checks.

Refs: documentation-dx-13, documentation-dx-20, python-runtime-gui-22,
audit-logging-observability-12, completeness-critic claim table

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 9: SECURITY.md, release gate and deployment runbook truth

**Files:**
- Modify: `SECURITY.md` (lines 9-14, 27, 34, 39-42, 72-77, 81-93, 103)
- Modify: `docs/PRODUCTION_READINESS.md` (insert after Blocker 6, before `## Minimum Exit Criteria` at line 91)
- Modify: `docs/PRODUCTION_DEPLOY.md` (line 3; Step 4 block lines 150-163; Step 5 block lines 168-181; §6 lines 262-265; §7 lines 283-295)
- Modify: `tools/docs/doc_truth.py` (rows)

**Interfaces:** Consumes the `stale-claims` check. Keeps the literals `Status:** Blocked` and the README link that `scripts/production-readiness-checks.sh` greps.

- [ ] **Step 1: Add rows (failing)** — append to `STALE_CLAIMS`:

```python
    ("SECURITY.md", r"No DNS support", "documentation-dx-04"),
    ("SECURITY.md", r"(?i)no untrusted code execution", "agent-control-plane-10"),
    ("SECURITY.md", r"OTA state not encrypted at rest", "documentation-dx-04 (verifier)"),
    ("SECURITY.md", r"add mTLS integration tests", "testing-ci-release-21"),
    ("SECURITY.md", r"HIPAA §164\.312\(a\)\(2\)\(iv\) compliant", "medical-protocols-compliance-v01"),
    ("docs/PRODUCTION_DEPLOY.md", r"ota show-error|ota show-log|ota verify --dry-run|OTA_ROLLBACK|audit log ", "APPX documentation-dx-v04"),
    ("docs/PRODUCTION_DEPLOY.md", r"^\*\*Version:\*\*", "documentation-dx-06"),
```

and to `REQUIRED_CLAIMS`:

```python
    ("SECURITY.md", r"Outbound networking is QEMU-gateway only", "APPX networking-v05"),
    ("SECURITY.md", r"Code execution is in scope", "agent-control-plane-10"),
    ("docs/PRODUCTION_READINESS.md", r"Status:\*\* Blocked", "scripts/production-readiness-checks.sh"),
    ("docs/PRODUCTION_READINESS.md", r"^12\. Real-boot-medium OTA", "APPX networking-v05 / top-15 gaps"),
```

Run: `python3 tools/docs/doc_truth.py --check` → exit 1 listing the SECURITY.md and PRODUCTION_DEPLOY.md matches and three missing required claims.

- [ ] **Step 2: SECURITY.md**
  - In `### In Scope` (lines 9-14) append two bullets: `- DNS responses and SNTP replies (spoofing, rebinding, clock steps)` and `- Python executed on the device, including code the agent synthesises from LLM output (prompt injection)`.
  - Trust-boundary row line 27 (`| Boot firmware (PSCI / EL3) | Trusted | Executes before NexusAI OS; hardware root of trust |`) → `| Boot firmware (PSCI / EL3) | Trusted | Executes before NexusAI OS. No shipped image verifies the kernel before it runs (the RK3588 skeleton's \`verified-boot\` feature is not enabled by any image target) |`.
  - Trust-boundary row line 34 (`| Filesystem contents | Encrypted at rest | ChaCha20 block-level encryption per \`branding.yaml\` |`) → `| Filesystem contents | Confidential, not integrity-protected | ChaCha20 XOR keystream per data sector; metadata HMAC-tagged; data extents carry no tag (Known Limitations) |`.
  - `### Secure Boot` (lines 39-42): append bullet `- This is a policy flag inside the kernel; it does not verify the kernel image. See the Boot firmware row above.`
  - `### Filesystem Encryption at Rest` (lines 72-77) → replace the five bullets with:

```text
- Length-preserving ChaCha20 XOR keystream on every 512-byte data sector (confidentiality only).
- The metadata log and superblock are HMAC-SHA256 tagged; data extents carry no per-sector tag, and rewriting a sector in place reuses its keystream (storage-fs-ota-v02; EFS2 workstream). `src/kernel/disk_crypto.rs` (AES-256-GCM) exists but has no caller.
- 256-bit key from the kernel CSPRNG for ephemeral mode, or derived from a provisioned root secret when `fs_key_persistence_strategy: "provisioned-hmac"` is configured.
- Configurable via `fs_encryption: true` in `branding.yaml`.
- Addresses the confidentiality half of HIPAA §164.312(a)(2)(iv); integrity of ePHI at rest (§164.312(c)(1)) is not met yet.
```

  - Known Limitations (lines 85-93): replace the `OTA state not encrypted at rest` row with `| OTA is virtio-only | \`ota fetch\` and boot-control (BCB) I/O cannot reach the SD boot medium on the RK3588 board, and the kernel never reads the BCB | OTA workstream |`; replace the mTLS row's mitigation with `Complete the external TLS audit; host-driven mTLS e2e tests exist (\`make test-medical-e2e\`) but do not run in CI`; delete the `No DNS support` row and insert:

```text
| DNS and SNTP unauthenticated | The kernel resolver (`src/kernel/dns.rs`) queries DHCP-provided and public fallback resolvers over plain UDP/53; SNTP replies are unauthenticated | Pin remote endpoints (server-pin strict mode); NET / TIME workstreams |
| Outbound networking is QEMU-gateway only | The gateway MAC is learned only from 10.0.2.2, so `ping`, DNS, NTP, OTA fetch and remote LLM cannot reach a real LAN; inbound SSH, DHCP and the listeners work | NET workstream |
| IPv4 only | No IPv6 stack; AAAA answers are refused | — |
| Half-open TCP slots never expire | Four spoofed SYNs can occupy a listener permanently | SVC workstream |
| Listeners paused during GUI / Python / LLM work | SSH and the medical listeners are not serviced while a GUI window is focused, Python runs or the LLM decodes | SVC workstream |
| Radios have no data path | Wi-Fi (the 5B's AP6275P is PCIe with no FullMAC path), cellular and Bluetooth drivers are scaffolds | NETSTK workstream |
| No hardware entropy on RK3588 | Cortex-A76/A55 lack FEAT_RNG; the CSPRNG seeds from the counter and a stack address | ENT workstream |
```

  - Monolithic-kernel row mitigation (line 92) `Strict code review; no untrusted code execution` → `Strict code review. Operator scripts and LLM-generated Python do execute at EL1 (Assumption 5); the capability sandbox is off by default`.
  - Assumption 5 (line 103) → `5. **Code execution is in scope** — NexusAI OS executes MicroPython scripts, \`pip\`-installed modules and Python that the on-device agent synthesises from LLM output (\`micropython_port/agent_os.py\` \`exec\`, \`src/kernel/cli.rs\` \`run_generated_python_inline\`). They run at EL1 through FFI. Controls today: the agent's source scanner and autonomy tier gate; the capability sandbox exists but is off by default and every script shares one identity; there is no CPU budget or human approval yet (AGENT / PYGUI workstreams). OTA updates replace the whole kernel image.`

- [ ] **Step 3: PRODUCTION_READINESS.md** — insert before `## Minimum Exit Criteria`:

```text
## Blockers surfaced by the 2026-09-29 gap review

Source: `docs/OS_GAP_REVIEW_2026-09-29.md` (top-15 gaps; written as inline code, not a link, until the review itself is committed — Open decision 9). Each blocker has a workstream plan under `docs/superpowers/plans/2026-09-29-gap-*.md`.

7. Trusted wall-clock time

No RTC driver; NTP is manual and unauthenticated; audit, HL7 and session/MFA timing use an event counter (TIME).

8. Defined fault response

No watchdog is armed, panics and fatal traps spin forever, and `reboot` faults on the RK3588 board (FAULT).

9. Service availability during normal use

SSH and the four medical listeners stop being serviced while a GUI window is focused, Python runs or the LLM decodes; half-open TCP slots never expire (SVC).

10. Real-LAN networking

Outbound traffic resolves only the QEMU gateway 10.0.2.2, so DNS, NTP, OTA fetch, remote LLM and `ping` do not work on a real network; IPv4 only; Wi-Fi, cellular and Bluetooth have no data path (NET, NETSTK).

11. Key roles and entropy

One trusted-key slot serves as OTA public key, TLS signing seed and SSH policy key, and the fallback certificate transmits it; the CSPRNG has no hardware entropy on RK3588 (KEYS, ENT).

12. Real-boot-medium OTA

OTA delivery and boot-control I/O are virtio-only, the kernel never reads the BCB, and boot confirmation has no health gate (OTA).
```

- [ ] **Step 4: PRODUCTION_DEPLOY.md**
  - Line 3 `**Version:** 1.1` → `**Document revision:** 1.1 (not a firmware version — see CHANGELOG.md)`.
  - Step 4 block (lines 150-163): replace the heredoc body with

```text
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 << 'EOF'
# OTA state. The console OTA verbs are `ota`, `ota status` and
# `ota fetch <ipv4> <port> <artifact-path> <image-path>`; there is no
# dry-run verify or rollback-log command yet (OTA workstream).
ota status
EOF
```

  - Step 5 block (lines 168-181, from ```` ```bash ```` to the closing fence) → replace the body with

```text
# SSH daemon state, including auth-throttled IPs
ssh -i ~/.ssh/id_ed25519 -p 2222 root@127.0.0.1 "sshd"
# There is no console `audit` command. Audit entries are read from Python
# with `_audit.count()` / `_audit.export(n)` (16-byte records, RbacChange
# capability required); an on-device verify/export command is AUDIT work.
```

  - §6 daily checks (lines 262-265): `audit log ssh-recent        # Verify no unauthorized access` → `sshd                        # auth-throttled IPs, active sessions`; delete the `audit log ota-recent` line; `fs check                     # Verify filesystem integrity` → `fs                          # filesystem status (no fsck exists yet — EFS2 workstream)`.
  - §7 line 283: `` `audit log ssh-throttle` `` → `` `sshd` (lists auth-throttled IPs) ``.
  - §7 lines 287-290 → `   - Automatic rollback is performed by the RK3588 first-stage skeleton only when it boots a slot on probation with no tries left; the kernel's own BCB I/O is virtio-only (OTA workstream)` / `   - Check the serial log for \`ota:\` lines (for example \`ota: pending-boot armed\`) and run \`ota status\`` / `   - Verify the active slot and manifest version in \`ota status\`` / `   - Verification failures are printed by \`ota fetch\` itself (for example \`manifest version below anti-rollback floor\`); nothing is stored for later retrieval`.
  - §7 lines 293-295 → `   - No backup/restore tooling exists yet (COMPLY runbooks). EFS2 reformats the volume on mount errors (EFS2 workstream); \`format fs CONFIRM\` wipes it deliberately` / `   - Verify encryption key derivation succeeded post-boot (serial log \`fs\` lines)`.

- [ ] **Step 5: Verify** — `python3 tools/docs/doc_truth.py --check` → `OK: doc truth (…)`; `python3 tools/compliance/ucf_export.py --check` → `OK …` (SECURITY.md and PRODUCTION_READINESS.md are in the `ids` scan); `bash scripts/production-readiness-checks.sh --allow-blockers 2>&1 | grep -E "README links|explicitly blocked"` → both `pass` lines.

- [ ] **Step 6: Commit**

```bash
git add SECURITY.md docs/PRODUCTION_READINESS.md docs/PRODUCTION_DEPLOY.md tools/docs/doc_truth.py
git commit -m "docs(security): truthful limitations, six new release blockers, real runbook verbs

SECURITY.md denied DNS and code execution that exist and listed no
networking limits; the release gate missed time, fault response, service
starvation, LAN networking, key roles/entropy and real-medium OTA; the
deployment runbook told operators to run commands that do not exist.

Refs: documentation-dx-04, agent-control-plane-10, testing-ci-release-21,
APPX networking-v05, APPX documentation-dx-v04

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 10: README, AGENTS and architecture overview — maturity tags, real gRPC paths; enable `grpc-paths`

**Files:**
- Modify: `README.md` (lines 1, 14, 34, scope 44-132, gRPC 911-918, 943, layout 1129, 1138, 1153)
- Modify: `AGENTS.md` (5B bullet in "Feature flags", the "wired Ethernet works end-to-end … `ping`" sentence; lines 82 and 141 are Task 18)
- Modify: `docs/architecture/system-overview.md` (lines 1, 18), `docs/wifi-implementation.md` (lines 1-4)
- Modify: `tools/docs/doc_truth.py`

**Interfaces:** Enables `grpc-paths`.

- [ ] **Step 1: Rows (failing)** — append to `STALE_CLAIMS`:

```python
    ("README.md", r"MVP Bootstrap", "documentation-dx-01"),
    ("README.md", r"fixed inode/dir-entry tables|fixed-capacity kernel filesystem", "documentation-dx-01"),
    ("README.md", r"current state per framework", "documentation-dx-16"),
    ("README.md", r"Multi-target NPU backends", "documentation-dx-15"),
    ("README.md", r"^- SMS send/receive support", "documentation-dx-15"),
    ("README.md", r"DNS resolution is not implemented yet", "documentation-dx-04"),
    ("README.md", r"\bthe RK3588 Synopsys DW-HDMI-RX is brought up with", "drivers-hardware-04"),
    ("README.md", r"`gmac` diagnostics, `ping`, SSH", "networking-01"),
    ("AGENTS.md", r"`net status`, `ping`, SSH", "networking-01"),
    ("docs/architecture/system-overview.md", r"System Overview \(MVP\)|Allocation-free kernel filesystem", "documentation-dx-01"),
    ("docs/wifi-implementation.md", r"comprehensive WiFi support", "documentation-dx-15"),
```

Run: `python3 tools/docs/doc_truth.py --check --only stale-claims --only grpc-paths` → exit 1 (11 stale matches, 3 gRPC path errors at README 917, 918, 943).

- [ ] **Step 2: README header and compliance link** — line 1 → `# NexusAI OS`; line 14 → `From-scratch \`no_std\` Rust kernel for AArch64 edge devices. One board (Orange Pi 5B) boots on silicon; everything else runs under QEMU \`virt\` or is scaffolding — see the maturity tags below.`; line 34 `— current state per framework` → `— historical (2026-05-06) readiness snapshot with a generated current control-status table`.

- [ ] **Step 3: README scope** — insert directly under `## Current Scope`:

```text
Maturity tags: **[5B]** exercised on Orange Pi 5B silicon · **[QEMU]** exercised only under QEMU `virt` · **[unverified]** code exists but never ran on the named hardware · **[scaffold]** register map or stub without a working data path. Untagged items are kernel features exercised in QEMU and, where the hardware applies, on the 5B.
```

Then replace these bullets exactly:

| Line | New bullet |
|---|---|
| 50 | `- Cooperative single-core scheduler on the generic timer (listeners are not serviced while Python, a focused GUI window or LLM decode holds the loop — SVC workstream)` |
| 51 | `- Memory map, boot bump allocator and free-list kernel heap` |
| 56 | `- Supervisor service table with restart-backoff bookkeeping (a "restart" resets a state flag; no watchdog is armed — FAULT workstream)` |
| 62 | `- NPU backend auto-selection (RKNPU2 on RK3588 **[5B]**; stub fallback in QEMU)` |
| 68 | `- EFS2 filesystem (\`src/kernel/fs.rs\`, superblock v5): one whole-device volume, log-structured HMAC-tagged metadata, 64 KiB extents, inline small files` |
| 69 | `- Block backends: virtio-blk (QEMU) and the RK3588 microSD via DWMMC **[5B]**; in-RAM stub when neither is present` |
| 90 | existing text + ` — **[scaffold]**: the RK3588 Wi-Fi driver fabricates scan results and connection state; the 5B's AP6275P is PCIe-attached and has no data path` |
| 91 | `- Wired Ethernet on Orange Pi 5B (DWMAC GMAC1 + RTL8211F, feature \`net-gmac-rk3588\` in the board bundle) **[5B]**: DHCP at boot, \`net status\`, \`gmac\` diagnostics and inbound SSH/gRPC over the onboard RJ45. Outbound traffic (\`ping\`, DNS, \`time sync\`, OTA fetch, remote LLM) cannot reach a real LAN yet — the gateway MAC is only learned from QEMU's 10.0.2.2 (NET workstream). The 5B's OEM AP6275P WiFi (PCIe) is detected but has no data path` |
| 93 | `- **[scaffold]** Cellular modem driver (SIM / eSIM) with AT-command engine for Quectel EC200U, SIMCom SIM7600 and generic 3GPP AT — its UART path programs PL011 registers at RK3588 UART4, which is a DesignWare 16550, so it cannot work on that SoC` |
| 94 | `- **[scaffold]** eSIM (eUICC) profile-management command set (GSMA SGP.22 list/activate/download/delete)` |
| 95 | `- **[scaffold]** Cellular registration / PDP-context AT sequences (no IP data path)` |
| 96 | `- **[scaffold]** SMS AT sequences (AT+CMGF text mode)` |
| 97 | `- **[scaffold]** MicroPython \`cellular.CellularModem\` class (not embedded in the device image)` |
| 108 | `- NPU backends: RKNPU2 on RK3588 **[5B]**; Hailo, Ethos-U, NVIDIA and TI TIDL are **[scaffold]** MMIO maps whose LLM matvec returns \`Err\` (\`src/drivers/npu.rs\`), plus the vendor-firmware path` |
| 115 | `- Display backend auto-detection: native RK3588 VOP2 / HDMI-TX **[5B]**; Raspberry Pi and TI AM62x native paths are **[scaffold]**` |
| 116 | prefix `- **[unverified]** ` and replace `the RK3588 Synopsys DW-HDMI-RX is brought up with` by `the driver brings up the RK3588 Synopsys DW-HDMI-RX with`; append ` The 2026-09 rewrite has never run on silicon (\`src/drivers/hdmi_rx_rk3588.rs\` header lists the open first-bring-up items).` |
| 132 | `- Data Independent Timing (DIT) enabled around filesystem and RNG crypto where the CPU implements FEAT_DIT (QEMU \`max\`); the RK3588's Cortex-A76/A55 do not, so it is a no-op on every shipped board` |

- [ ] **Step 4: README gRPC section** — line 912 `The current client requires numeric IP targets because DNS resolution is not implemented yet.` → `Targets may be a numeric IPv4 address or a hostname resolved by the kernel DNS resolver (off-link resolution does not work on the 5B yet — see the Ethernet bullet).`; lines 917-918 → `- \`/nexusai.device.v1.DeviceInfo/GetStatus\`` / `- \`/nexusai.audit.v1.AuditLog/GetEntries\`` / `- \`/nexusai.Metrics/StreamUtilization\`, \`/nexusai.Logs/StreamEntries\`, \`/nexusai.NPU/StreamResults\` (streaming; see docs/MGMT_CHANNELS.md)`; line 943 `/root.device.v1.DeviceInfo/GetStatus` → `/nexusai.device.v1.DeviceInfo/GetStatus`.

- [ ] **Step 5: README repository layout** — line 1129 → `- \`src/drivers/npu.rs\` — NPU device contract, RKNPU2 backend selection and scaffold backends`; line 1138 → `- \`src/kernel/fs.rs\` — EFS2 log-structured filesystem (virtio-blk / DWMMC / RAM backends)`; line 1153 (the `~~Populate per-target NPU register maps~~ Done — …` item) → `- Hailo / Ethos-U / NVIDIA / TI TIDL NPU backends: register maps only, no execution path (scaffold)`.

- [ ] **Step 6: AGENTS.md** — in the Feature-flags paragraph replace `(wired Ethernet works end-to-end: DHCP at boot, \`net status\`, \`ping\`, SSH)` with `(wired Ethernet: DHCP at boot, \`net status\` and inbound SSH work; outbound traffic including \`ping\` still depends on the QEMU gateway 10.0.2.2 until the NET workstream lands routing)`.

- [ ] **Step 7: system-overview.md and wifi-implementation.md** — `docs/architecture/system-overview.md` line 1 → `# NexusAI OS System Overview (2026-05 design targets; current state: README.md and docs/PRODUCTION_READINESS.md)`; line 18 → `  - EFS2 log-structured kernel filesystem over virtio-blk, DWMMC microSD or an in-RAM stub`. `docs/wifi-implementation.md`: line 1 → `# WiFi driver design note for Orange Pi 5 (RK3588) — scaffold`; line 4 → `Design note for the RK3588 WiFi scaffold (\`src/drivers/wifi_rk3588.rs\`: "WPA2-PSK 4-way handshake scaffold"). It has no working data path, is not integrated with the IP stack, and the Orange Pi 5B's AP6275P is PCIe-attached, which this SDIO scaffold does not drive.`

- [ ] **Step 8: Enable and verify** — `DEFAULT_CHECKS` becomes `("stale-claims", "make-targets", "private-paths", "links", "grpc-paths")`; `python3 tools/docs/doc_truth.py --check` → `OK`; `python3 tests/python/test_doc_truth.py` → `OK`; `bash scripts/production-readiness-checks.sh --allow-blockers 2>&1 | grep "README links"` → pass.

- [ ] **Step 9: Commit**

```bash
git add README.md AGENTS.md docs/architecture/system-overview.md docs/wifi-implementation.md tools/docs/doc_truth.py
git commit -m "docs(readme): maturity tags, current FS, real gRPC paths, 5B networking truth

README presented scaffold NPU/cellular/Wi-Fi backends and the unverified
HDMI-RX driver as delivered, described the pre-EFS2 filesystem, and taught
/root.device.v1 paths the kernel never served. Enable grpc-paths.

Refs: documentation-dx-01, documentation-dx-15, documentation-dx-16,
drivers-hardware-04, APPX documentation-dx-v05

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---
### Task 11: Management API docs — "specified, not served", port 8443, generated JSON; enable `openapi`

**Files:**
- Modify: `docs/api/openapi.yaml` (info lines 6-16, server port line 36, six path items at 294, 319, 350, 371, 397, 406)
- Regenerate: `docs/api/openapi.json` (via `doc_truth.py --emit`)
- Modify: `docs/api/schema.graphql` (`type Mutation`, line 122), `docs/api/README.md` (lines 23-33, 42, 345-347), `docs/api/QUICKSTART.md` (top; line 51; every `:443`), `docs/api/postman_collection.json`, `docs/api/index.html:63`, `docs/MGMT_CHANNELS.md` (table row 25)
- Modify: `tools/docs/doc_truth.py` (rows, DEFAULT_CHECKS)

**Interfaces:** Enables `openapi`. Hand-off: when AUDIT wires `mgmt_api::init()`, the `openapi` check fails until `info.x-nexusai-served` is flipped to `true` and the banners below are removed — that is the intended coupling.

- [ ] **Step 1: Rows (failing)** — append to `STALE_CLAIMS`:

```python
    ("docs/api/README.md", r"primary integration path\*\* because", "documentation-dx-03"),
    ("docs/api/README.md", r"default 443", "documentation-dx-03"),
    ("docs/api/README.md", r"all generated from / aligned with", "documentation-dx-v03"),
    ("docs/api/QUICKSTART.md", r":443\b", "documentation-dx-03"),
    ("docs/api/openapi.yaml", r'default: "443"|\(default 443\)', "documentation-dx-03"),
    ("docs/api/postman_collection.json", r'"value": "443"', "documentation-dx-03"),
    ("docs/api/index.html", r":443/", "documentation-dx-03"),
```

and to `REQUIRED_CLAIMS`:

```python
    ("docs/api/README.md", r"specified but not yet served", "audit-logging-observability-03/14"),
    ("docs/api/QUICKSTART.md", r"specified but not yet served", "audit-logging-observability-03/14"),
    ("docs/MGMT_CHANNELS.md", r"specified, not served", "audit-logging-observability-03/14"),
```

Run: `python3 tools/docs/doc_truth.py --check --only stale-claims --only openapi` → exit 1 (seven stale rows match, three required missing, and `openapi` reports six paths lacking `x-status: planned` plus `info.x-nexusai-served must be false`).

- [ ] **Step 2: openapi.yaml** — in `info.description` replace `(default 443)` with `(8443, \`https::HTTPS_DEFAULT_PORT\`)` and append this paragraph at the end of the description block (same indentation):

```yaml
    **Status (2026-09-29): specified but not yet served.** `mgmt_api::init()`
    has no caller in the kernel, so none of these routes is registered on any
    image (audit-logging-observability-03; AUDIT workstream). Paths marked
    `x-status: planned` are not in the `mgmt_api.rs` route table even once
    init is wired; the GraphQL mutations return NOT_IMPLEMENTED.
```

Add `  x-nexusai-served: false` as the last key of `info:`; change the server variable `default: "443"` to `default: "8443"`; and add `    x-status: planned` as the first key under each of the six path items `/api/v1/attest/quote`, `/api/v1/manifests/net-policy`, `/api/v1/manifests/sandbox`, `/api/v1/ota/stage`, `/api/v1/ota/mark-pending`, `/api/v1/ota/confirm` (for example `  /api/v1/attest/quote:` / `    x-status: planned` / `    post:`).

- [ ] **Step 3: Regenerate JSON** — `python3 tools/docs/doc_truth.py --emit --only openapi` → `Emitted docs/api/openapi.json.` followed by `OK: doc truth (openapi).` (the six planned paths are now tagged, `x-nexusai-served` is false, and the JSON equals the YAML).

- [ ] **Step 4: Other API docs**
  - `docs/api/schema.graphql`: insert above `type Mutation {` the line `# NOT IMPLEMENTED (2026-09-29): every mutation returns NOT_IMPLEMENTED (src/kernel/mgmt_api.rs), and the /graphql route itself is not served until mgmt_api::init() gets a caller.`
  - `docs/api/README.md` lines 23-26 (from `It exists alongside three other channels` through `the **primary integration path** because:`) → `It is **specified but not yet served**: \`mgmt_api::init()\` has no caller (AUDIT workstream), so today gRPC on port 50051 is the only live management channel ([\`../MGMT_CHANNELS.md\`](../MGMT_CHANNELS.md)). Once served it is intended as the typed-API integration path because:`; line 42 `(default 443)` → `(8443)`; lines 345-347 (`Pick the artifact … dispatch table.`) → `Pick the artifact your platform's pipeline already speaks. \`openapi.json\` is generated from \`openapi.yaml\` by \`python3 tools/docs/doc_truth.py --emit\` and CI fails when they differ; \`schema.graphql\`, the Postman collection and \`proto/\` are hand-maintained, and \`doc_truth.py --check\` (checks \`openapi\` and \`grpc-paths\`) compares the spec and the gRPC docs with the kernel route tables.`
  - `docs/api/QUICKSTART.md`: insert after the first paragraph (line 4) `> **Status (2026-09-29): specified but not yet served.** \`mgmt_api::init()\` has no caller, so the REST and GraphQL calls below fail on every current image; use gRPC (port 50051) until the AUDIT workstream wires the routes.`; replace the Step 2 block body (line 51) with `# Liveness is served by gRPC on port 50051, not by the HTTPS port.` / `# From the device console (see README › gRPC Client Example):` / `grpc call <device-ip>:50051 /grpc.health.v1.Health/Check - /tmp/health.resp`; then run `python3 - <<'PY'` / `import pathlib; p = pathlib.Path("docs/api/QUICKSTART.md"); p.write_text(p.read_text().replace(":443", ":8443"))` / `PY`.
  - `docs/api/index.html:63`: `sensor-01.local:443` → `sensor-01.local:8443`.
  - `docs/api/postman_collection.json`: run

```bash
python3 - <<'PY'
import json, pathlib
p = pathlib.Path("docs/api/postman_collection.json")
d = json.loads(p.read_text())
def prune(items):
    out = []
    for it in items:
        if "item" in it:
            it["item"] = prune(it["item"])
            out.append(it)
            continue
        url = it.get("request", {}).get("url", {})
        path = "/" + "/".join(url.get("path", [])) if isinstance(url, dict) else str(url)
        if "/grpc." in path:
            continue  # gRPC health is not an HTTPS route
        out.append(it)
    return out
d["item"] = prune(d["item"])
for v in d.get("variable", []):
    if v.get("key") == "port":
        v["value"] = "8443"
d["info"]["description"] = (d["info"]["description"].replace("(default: `443`)", "(default: `8443`)")
    + "\n\n**Status (2026-09-29): specified but not yet served** — mgmt_api::init() has no caller.")
p.write_text(json.dumps(d, indent=2, ensure_ascii=False) + "\n")
PY
```

  - `docs/MGMT_CHANNELS.md` table row 25 (`| **REST + GraphQL** | …`) → append to its "When to use" cell ` — **specified, not served**: \`mgmt_api::init()\` has no caller yet (AUDIT workstream)`.

- [ ] **Step 5: Enable and verify** — `DEFAULT_CHECKS` gains `"openapi"`; `python3 tools/docs/doc_truth.py --check` → `OK …`; `python3 -c "import json;json.load(open('docs/api/postman_collection.json'));print('ok')"` → `ok`; `grep -c ':443' docs/api/*` → all `0`.

- [ ] **Step 6: Commit**

```bash
git add docs/api/openapi.yaml docs/api/openapi.json docs/api/schema.graphql docs/api/README.md docs/api/QUICKSTART.md docs/api/postman_collection.json docs/api/index.html docs/MGMT_CHANNELS.md tools/docs/doc_truth.py
git commit -m "docs(api): mark REST/GraphQL as specified-not-served, port 8443, generated JSON

mgmt_api::init() has no caller, yet the API docs called REST/GraphQL the
primary path on port 443 and served a spec with six unregistered routes.
openapi.json is now generated from openapi.yaml and the openapi check
ties x-nexusai-served to whether init() is called.

Refs: documentation-dx-03, documentation-dx-v03, audit-logging-observability-14

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 12: Agent and Python docs name only real APIs; cloud/pip fail loudly; enable `ffi-attrs`

**Files:**
- Modify: `docs/agent-resources/{kernel-api,recipes,policy,planning,instructions}.md`
- Modify: `docs/python_api/{README,pip,cloud,grpc,wlan,cellular}.md`, `docs/development/APP_DEVELOPMENT.md:92-93`, `docs/ondevice_handbook/python.md:25-26`
- Modify: `micropython_port/cloud.py` (lines 27-29, 93-110, 114-131), `micropython_port/pip.py` (lines 128-137)
- Create: `tests/python/test_python_shim_truth.py`
- Modify: `tools/docs/doc_truth.py` (generated FFI block, rows, DEFAULT_CHECKS), `tests/python/test_doc_truth.py`
- Modify: `Makefile` (target `test-python-shim-truth` after `test-pip-cli`), `.github/workflows/ci.yml` (`doc-truth` job)

**Interfaces:** Produces `render_ffi_block(root: Path) -> str` and `splice(text: str, name: str, body: str) -> str | None` in `doc_truth.py`; `emit()` also splices the block into `docs/agent-resources/kernel-api.md`; `check_ffi_attrs` also fails when that block is stale. These documents are staged onto the device (`Makefile:1908-1913`) and ingested as the agent's system prompt (`agent_os.py:126-127`), so a fictional API here is a fictional API the model will call.

- [ ] **Step 1: Failing shim test** — create `tests/python/test_python_shim_truth.py`:

```python
#!/usr/bin/env python3
"""CPython checks that the cloud / pip shims fail loudly instead of calling
the nonexistent `_os.shell` (python-runtime-gui-v01, TRUTH 2026-09-29).

The fake `_os` mirrors os_module_globals_table in micropython_port/nexusai_mp.c:
listdir, read_text, write_text, rename, copy, stat, mkdir, remove, rmdir, run.
"""
import importlib.util
import sys
import types
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MP = ROOT / "micropython_port"
OS_EXPORTS = ("listdir", "read_text", "write_text", "rename", "copy",
              "stat", "mkdir", "remove", "rmdir", "run")


def load(name):
    fake_os = types.ModuleType("_os")
    for attr in OS_EXPORTS:
        setattr(fake_os, attr, lambda *a, **k: None)
    sys.modules["_os"] = fake_os
    spec = importlib.util.spec_from_file_location(f"shim_{name}", MP / f"{name}.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


class CloudShim(unittest.TestCase):
    def test_mount_raises_not_implemented(self):
        cloud = load("cloud")
        with self.assertRaises(NotImplementedError):
            cloud.mount_s3("b", "bucket", "us-east-1", "AKID", "SECRET")

    def test_get_put_raise_not_implemented(self):
        cloud = load("cloud")
        with self.assertRaises(NotImplementedError):
            cloud.get("b", "k")
        with self.assertRaises(NotImplementedError):
            cloud.put("b", "k", b"x")


class PipShim(unittest.TestCase):
    def test_https_install_raises_not_implemented(self):
        pip = load("pip")
        with self.assertRaises(NotImplementedError):
            pip.install("https://example.org/mod.py")


if __name__ == "__main__":
    unittest.main()
```

Run: `python3 tests/python/test_python_shim_truth.py` → 3 failures/errors (`AttributeError: module '_os' has no attribute 'shell'`, and `RuntimeError: cloud.get: …` instead of `NotImplementedError`).

- [ ] **Step 2: Fix the shims**
  - `micropython_port/cloud.py`: replace `_run` (lines 27-29) with

```python
def _run(cmd):
    """No generic shell bridge exists for Python on this image.

    `_os` registers listdir/read_text/write_text/rename/copy/stat/mkdir/
    remove/rmdir/run only (micropython_port/nexusai_mp.c
    os_module_globals_table) — there is no `_os.shell`, so every cloud call
    used to die with AttributeError. `_os.run` exists but bypasses the
    capability sandbox (python-runtime-gui-07) and is being gated by the
    AGENT workstream, so cloud credentials are not routed through it.
    Fail loudly instead (2026-09-29, python-runtime-gui-v01).
    """
    raise NotImplementedError(
        "cloud: not available from Python on this image; use the console "
        "'cloud' command")
```

    and in `get()` / `put()` insert, as the first statement after the docstring, `raise NotImplementedError("cloud.get: no binary-read FFI for /cloud/ paths on this image")` and `raise NotImplementedError("cloud.put: no binary-write FFI for /cloud/ paths on this image")` respectively (the old `_os.read_file` / `_os.write_file` lines below become unreachable — delete them together with their `try/except`).
  - `micropython_port/pip.py`: replace the body of `if source.startswith("https://"):` (lines 128-137) with

```python
    if source.startswith("https://"):
        # 2026-09-29 (python-runtime-gui-v01): `_os` registers no `shell`
        # (nexusai_mp.c os_module_globals_table), so this branch used to die
        # with AttributeError. The console `pip install https://…` command
        # fetches over TLS inside the kernel; routing it through `_os.run`
        # would inherit that bridge's capability bypass
        # (python-runtime-gui-07), so fail loudly instead.
        raise NotImplementedError(
            "pip.install: HTTPS installs are console-only on this image; run "
            "'pip install {}' at the NexusAI console".format(source))
```

  Run: `python3 tests/python/test_python_shim_truth.py` → `Ran 3 tests` … `OK`; `python3 tests/python/test_pip_support.py` → no assertion error (it checks the CLI/pip wiring strings, not `_os.shell`).

- [ ] **Step 3: Failing doc_truth test for the generated FFI block** — append to class `FfiAttrs` in `tests/python/test_doc_truth.py`:

```python
    def test_ffi_block_emit_and_drift(self):
        files = {"micropython_port/nexusai_mp.c": self.C,
                 "docs/agent-resources/kernel-api.md": "intro\n<!-- BEGIN GENERATED: ffi-surface -->\nold\n<!-- END GENERATED: ffi-surface -->\n",
                 "docs/api/openapi.yaml": "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths: {}\n",
                 "docs/api/openapi.json": "{}\n"}
        with Root(files) as r:
            errs = doc_truth.check_ffi_attrs(r.path)
            self.assertIn("docs/agent-resources/kernel-api.md: generated ffi-surface block is stale — run: python3 tools/docs/doc_truth.py --emit", errs)
            doc_truth.emit(r.path)
            self.assertIn("| `_agent` | `run` |", (r.path / "docs/agent-resources/kernel-api.md").read_text())
            self.assertEqual(doc_truth.check_ffi_attrs(r.path), [])
```

Run: `python3 tests/python/test_doc_truth.py FfiAttrs` → `AssertionError` (no such error emitted yet).

- [ ] **Step 4: Implement the block** — in `tools/docs/doc_truth.py` add after `ffi_surface`:

```python
FFI_BLOCK_REL = "docs/agent-resources/kernel-api.md"
FFI_BLOCK_NAME = "ffi-surface"


def splice(text: str, name: str, body: str) -> str | None:
    begin = f"<!-- BEGIN GENERATED: {name} -->"
    end = f"<!-- END GENERATED: {name} -->"
    i, j = text.find(begin), text.find(end)
    if i < 0 or j < i:
        return None
    return text[: i + len(begin)] + "\n" + body.rstrip("\n") + "\n" + text[j:]


def render_ffi_block(root: Path) -> str:
    mods = ffi_surface(root)
    lines = [
        "Generated from `micropython_port/nexusai_mp.c` by `python3 tools/docs/doc_truth.py --emit`.",
        "These are the only names the `_`-prefixed FFI modules export; any other attribute raises AttributeError.",
        "",
        "| Module | Exported names |",
        "|---|---|",
    ]
    for name in sorted(m for m in mods if m.startswith("_")):
        names = ", ".join(f"`{a}`" for a in sorted(mods[name])) or "—"
        lines.append(f"| `{name}` | {names} |")
    return "\n".join(lines)
```

  In `check_ffi_attrs`, before `return errors`, add:

```python
    block_path = root / FFI_BLOCK_REL
    if block_path.exists():
        text = _read(block_path)
        spliced = splice(text, FFI_BLOCK_NAME, render_ffi_block(root))
        if spliced is None:
            errors.append(f"{FFI_BLOCK_REL}: missing ffi-surface generated-block markers")
        elif spliced != text:
            errors.append(f"{FFI_BLOCK_REL}: generated ffi-surface block is stale — run: python3 tools/docs/doc_truth.py --emit")
```

  and make `emit()` also write the block:

```python
def emit(root: Path) -> None:
    spec = yaml.safe_load(_read(root / "docs/api/openapi.yaml"))
    (root / "docs/api/openapi.json").write_text(json.dumps(spec, indent=2, ensure_ascii=False) + "\n")
    block_path = root / FFI_BLOCK_REL
    if block_path.exists():
        spliced = splice(_read(block_path), FFI_BLOCK_NAME, render_ffi_block(root))
        if spliced is not None:
            block_path.write_text(spliced)
```

  Run: `python3 tests/python/test_doc_truth.py` → `Ran 14 tests` … `OK`.

- [ ] **Step 5: Rows (failing)** — append to `STALE_CLAIMS`:

```python
    ("docs/python_api/README.md", r"builtins \(`json`, `struct`", "python-runtime-gui-08"),
    ("docs/development/APP_DEVELOPMENT.md", r"Plus standard MicroPython: `json`", "python-runtime-gui-08"),
    ("docs/ondevice_handbook/python.md", r"`camera`, `audio`, `cellular`", "APPX python-runtime-gui-v02"),
    ("docs/agent-resources/policy.md", r"See memory:", "documentation-dx-13 (private note reference)"),
    ("docs/agent-resources/policy.md", r"All outbound traffic is denied unless", "networking-10"),
    ("docs/agent-resources/recipes.md", r"_openvino", "ai-runtime-03 (fake results)"),
```

  and to `REQUIRED_CLAIMS`:

```python
    ("docs/python_api/README.md", r"are \*\*not\*\* compiled in", "python-runtime-gui-08"),
    ("docs/python_api/README.md", r"not in the device image", "APPX python-runtime-gui-v02"),
    ("docs/agent-resources/policy.md", r"There is no Python-reachable consent or step-up primitive", "agent-control-plane-17"),
```

  Run: `python3 tools/docs/doc_truth.py --check --only stale-claims --only ffi-attrs 2>&1 | grep -c ':'` → `50` (6 stale matches, 3 missing required claims, 38 unregistered attributes, 2 unregistered modules, 1 missing ffi-surface block).

- [ ] **Step 6: Rewrite the agent resources** (every FFI name below is in `nexusai_mp.c` as of 2026-09-29)
  - `kernel-api.md`: replace the `_net` row with `| \`_net\` | \`_net.ip_address()\` — current IPv4 address or None. No socket API. |`; the `_crypto` row with `| \`_crypto\` | \`_crypto.sha256(data)\` only. |`; the `_smart_auth` row with `| \`_smart_auth\` | SMART-on-FHIR backend-services helpers (JWT client assertion, token-response parsing). No step-up. |`; the `_audit` row with `| \`_audit\` | \`_audit.count()\`, \`_audit.log(action, resource, ok)\` (agent action names only), \`_audit.export(n)\`. Never put PHI in \`resource\`. |`; the `_time` row with `| \`_time\` | \`_time.time()\` (Unix seconds, 0 until \`time sync\` succeeds), \`_time.localtime()\`. |`; the `_medimg` row with `| \`_medimg\` | create / grayscale / blur / sobel_edges, encrypt / decrypt / hash, dims, dicom_parse. No DICOM write. |`; replace the paragraph under `## Agent control` (lines 69-72) with `The \`_agent\` module exports exactly \`run\`, \`ask\` and \`can_manage\`. \`_agent.run(cmd)\` accepts a seven-command allow-list and requires the RbacChange capability, which the default script identity does not hold, so it is refused today (python.rs \`nexusai_agent_run_command\`). There is no background-job queue, autonomy-mode or action-recording API in Python.`; then append at the end of the file:

```text
## Complete FFI surface

<!-- BEGIN GENERATED: ffi-surface -->
<!-- END GENERATED: ffi-surface -->
```

  - `recipes.md`: replace R1 with

```python
import _memory

note = "Patient reports intermittent chest pain. Vitals stable."
# _memory.set(user_id, key, value_bytes, phi=False)
_memory.set(current_user_id, "encounter_2026_05_28", note.encode("utf-8"), True)
```

    in R2 replace `answer = _llm.chat(prompt, max_new_tokens=160)` with `answer = _llm.chat("Answer concisely using the context.", prompt, 160)`; replace R3's code with

```python
import _fhir, _webhook

# build_observation(id, patient_ref, code, code_system, display, value, unit, unit_code, status) -> bytes
obs = _fhir.build_observation("obs-1", "Patient/123", "8867-4", "http://loinc.org",
                              "Heart rate", "78", "beats/minute", "/min", "final")
# send(endpoint_id, event_type, payload, user_id); endpoint ids come from _webhook.register(...)
result = _webhook.send(ehr_endpoint_id, "observation", obs, current_user_id)
```

    delete R4 (no DICOM read/write or denoise FFI exists), R5 (no background queue) and R7 (`_openvino` returns placeholder results — ai-runtime-03); replace R6's code with

```python
import _audit

# Only agent action names are accepted: agent_request, agent_tool_created,
# agent_tool_reused, agent_tool_rejected..., agent_tool_run, agent_tool_removed.
_audit.log("agent_tool_run", "deliver_webhook:ehr_obs_sink", 1)
```

    and renumber the remaining recipes R1-R4.
  - `policy.md`: line 9 `or \`_llm_remote\` (TLS + signed` / `manifest)` → `or the remote-LLM path (\`_llm.chat\` with a remote endpoint; TLS 1.3 with leaf-certificate pinning)`; line 11 sentence `(See memory: \`feedback_local_llm_hipaa.md\`.)` → delete; bullet 4 sentence `Vault-derived AES-256-GCM at rest is` / `automatic but the PHI flag controls export and retention policy.` → `At rest, memories live in the EFS2 volume (ChaCha20 confidentiality, no data-integrity tag); the PHI flag controls export and retention policy.`; the first NET-001 bullet → `- Hostname-based egress is denied unless the hostname is in the active allow-list. Raw public IPv4 destinations are currently allowed unless explicit CIDRs are configured (networking-10; EGRESS workstream) — never rely on IP literals being blocked.`; replace the whole `## Consent and step-up` section (lines 33-46) with

```text
## Consent and step-up

There is no Python-reachable consent or step-up primitive in this build
(`_smart_auth` only builds SMART-on-FHIR token requests). Any action that
affects another user, patient, device or remote system — the first webhook
push to a new endpoint, writing a PHI `_memory` key under a different
user_id, issuing an OTA update, provisioning a device key — must be
**refused** and handed to the operator at the console. Human-approval
primitives are AGENT workstream work.

Agent tool runs are audited by the kernel. A script may add an entry with
`_audit.log(action, resource, ok)`, where `action` is one of `agent_request`,
`agent_tool_created`, `agent_tool_reused`, `agent_tool_rejected…`,
`agent_tool_run`, `agent_tool_removed`; other names are ignored.
```

  - `planning.md`: lines 39-42 → `   - \`_net.ip_address()\` (None when the link is down)` / `   - \`_time.time()\` (Unix seconds; 0 until \`time sync\` succeeds)` / `   - \`_llm.is_remote_active()\` (there is no Python call that names the loaded local model)` / `   - \`_memory.count()\` for the number of stored memories`; line 57 `1. call _net.is_up()                       -> bool` → `1. call _net.ip_address()                  -> str | None`; line 60 `4. write audit entry "agent_ingest"        -> via _agent.record_action` → `4. call _audit.log("agent_tool_run", "agent_ingest", 1) -> None`; line 111 `  - _llm.status() -> model=TinyLlama-Q4 loaded` → `  - _llm.is_remote_active() -> False (local model in use)`; lines 117-118 → `  4. call _memory.set(X, "huddle_brief:2026-05-28", summary, True)`; line 119 → `  5. call _audit.log("agent_tool_run", "huddle_brief_stored", 1)`.
  - `instructions.md`: line 35 `` `_crypto.crc32` `` → `` `_crypto.sha256` ``; line 71 `` `_net.is_up()` `` → `` `_net.ip_address()` ``.

- [ ] **Step 7: Rewrite the Python API docs**
  - `docs/python_api/README.md` lines 164-166 → `1. **Import only documented modules.** The shims above plus the MicroPython core modules compiled into this port (\`gc\`, \`sys\`) are the full surface. \`json\`, \`struct\`, \`re\`, \`math\`, \`random\`, \`hashlib\`, \`base64\`/\`binascii\`, \`io\` and \`collections\` are **not** compiled in (\`micropython_port/mpconfigport.h\` disables MATH/IO/STRUCT/COLLECTIONS and the ROM level stays CORE); importing them raises ImportError. Anything else is not on the image.`; rows 90 (cellular), 109 (medimage), 124 (sklearn), 125 (skimage), 143 (audio): append ` — **not in the device image** (host-side shim; push the file and \`pip install /path/<name>.py\`)` to the Purpose cell, and in row 90 replace `(\`_cellular\` FFI)` with `(its \`_cellular\` import is not registered in this image)`.
  - `docs/development/APP_DEVELOPMENT.md` lines 92-93 → `Standard MicroPython modules compiled into this port: \`gc\` and \`sys\` only. \`json\`, \`struct\`, \`re\`, \`math\`, \`random\`, \`hashlib\`, \`base64\` and \`io\` are not available (see docs/python_api/README.md).`
  - `docs/ondevice_handbook/python.md` lines 25-26: `\`agent_os\` (OS control plane), \`gui\`, \`camera\`, \`audio\`, \`cellular\`,` → `\`agent_os\` (OS control plane), \`gui\`, \`camera\`,` and append after that sentence ` The \`audio\`, \`cellular\`, \`sklearn\`, \`skimage\` and \`medimage\` shims exist in the repository but are not embedded in the image. Standard modules: only \`gc\` and \`sys\`; \`json\`, \`math\`, \`struct\`, \`re\` are not compiled in.`
  - `docs/python_api/cellular.md` line 5 → `- **Native FFI:** none — the \`_cellular\` module this shim imports is not registered in \`micropython_port/nexusai_mp.c\`, and the shim is not embedded in the image (scaffold).`
  - `docs/python_api/wlan.md` line 87: `(\`_wlan.mode() != 0\`, since native mode \`0\` = Off)` → `(the shim calls a \`mode\` function that the \`_wlan\` FFI module does not export, so on device this raises AttributeError — PYGUI workstream)`.
  - `docs/python_api/pip.md`: line 5 → `- **Native FFI:** \`_os\` (used for \`os.copy\` fallback detection). HTTPS installs are console-only (\`pip install https://…\`); from Python they raise \`NotImplementedError\`.`; line 13 `installs delegated to the kernel shell (\`_os.shell("pip install <url>")\`).` → `installs, which are available only from the console \`pip install https://…\` command.`; line 52 → `- On device: HTTPS installs raise \`NotImplementedError\` (no Python-to-console bridge).`
  - `docs/python_api/cloud.md`: line 5 → `- **Native FFI:** none usable — every function raises \`NotImplementedError\` on this image (no Python-to-console bridge and no binary FFI for \`/cloud/\` paths); the console \`cloud\` command is the working path.`; lines 98 and 113 → `- On device: raises \`NotImplementedError\`.`
  - `docs/python_api/grpc.md`: run `python3 - <<'PY'` / `import pathlib; p = pathlib.Path("docs/python_api/grpc.md"); t = p.read_text()` / `t = t.replace("\`_os\`/\`_os.shell\` is unavailable", "no Python-to-console bridge exists (always, on this image)").replace("\`_os.shell\`", "a Python-to-console bridge that does not exist on this image")` / `p.write_text(t)` / `PY`, then insert after the title line `> **Status (2026-09-29):** every unary call raises \`RpcError\` (network unavailable) because Python has no bridge to the console \`grpc call\` command. Use \`grpc call\` at the console.`

- [ ] **Step 8: Emit and enable** — `python3 tools/docs/doc_truth.py --emit` (writes openapi.json and the ffi-surface block); `DEFAULT_CHECKS` gains `"ffi-attrs"`; `python3 tools/docs/doc_truth.py --check` → `OK …`.

- [ ] **Step 9: QEMU check** — add to `Makefile` after the `test-pip-cli` recipe:

```make
## Device-side truth for the Python surface (TRUTH, 2026-09-29): stdlib
## modules the docs used to promise are absent, shims that are not embedded
## fail to import, and cloud raises NotImplementedError instead of
## AttributeError (python-runtime-gui-08/v01, APPX python-runtime-gui-v02).
.PHONY: test-python-shim-truth
test-python-shim-truth:
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	$(MAKE) build-with-micropython DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@rm -f /tmp/edgeshim.in /tmp/edgeshim.out $(STATE_DIR)/shim-truth-serial.log
	@mkdir -p $(STATE_DIR)
	@mkfifo /tmp/edgeshim.in /tmp/edgeshim.out
	@cat /tmp/edgeshim.out > $(STATE_DIR)/shim-truth-serial.log & outpid=$$!; \
	qemu-system-aarch64 -M virt $(QEMU_CPU) -smp 4 -m 2048 -display none -monitor none \
		-device virtio-gpu-pci -serial pipe:/tmp/edgeshim -kernel $(KERNEL_ELF) & qpid=$$!; \
	sleep 3; \
	printf 'python -c import json\n' > /tmp/edgeshim.in; sleep 3; \
	printf 'python -c import sklearn\n' > /tmp/edgeshim.in; sleep 3; \
	printf 'python -c import cloud; cloud.mount_s3("b", "b", "r", "k", "s")\n' > /tmp/edgeshim.in; sleep 4; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; \
	rm -f /tmp/edgeshim.in /tmp/edgeshim.out; \
	grep -Eq "NexusAI OS: uart cli ready" $(STATE_DIR)/shim-truth-serial.log || { echo "test-python-shim-truth: missing CLI banner"; exit 1; }; \
	test "$$(grep -c ImportError $(STATE_DIR)/shim-truth-serial.log)" -ge 2 || { echo "test-python-shim-truth: json/sklearn did not raise ImportError"; exit 1; }; \
	grep -q NotImplementedError $(STATE_DIR)/shim-truth-serial.log || { echo "test-python-shim-truth: cloud did not raise NotImplementedError"; exit 1; }; \
	echo "test-python-shim-truth: ok"
```

  Run: `make test-python-shim-truth` → last line `test-python-shim-truth: ok`; `.state/shim-truth-serial.log` contains two `ImportError: no module named` lines and one `NotImplementedError: cloud: not available from Python on this image`. (Before Step 2 the third command printed `AttributeError`.)

- [ ] **Step 10: CI** — in the `doc-truth` job of `.github/workflows/ci.yml` add `      - run: python3 tests/python/test_python_shim_truth.py` after the `test_doc_truth.py` step.

- [ ] **Step 11: Commit**

```bash
git add docs/agent-resources docs/python_api/README.md docs/python_api/pip.md docs/python_api/cloud.md docs/python_api/grpc.md docs/python_api/wlan.md docs/python_api/cellular.md docs/development/APP_DEVELOPMENT.md docs/ondevice_handbook/python.md micropython_port/cloud.py micropython_port/pip.py tests/python/test_python_shim_truth.py tools/docs/doc_truth.py tests/python/test_doc_truth.py Makefile .github/workflows/ci.yml
git commit -m "docs(agent,python): only real FFI names; cloud/pip fail loudly; stdlib truth

The agent's system-prompt documents taught 20+ FFI calls that do not exist
(record_action, step_up, queue_background_*, _memory.put, …), the Python
docs promised json/math/struct and five shims that are not in the image,
and cloud/pip called a nonexistent _os.shell. The FFI surface table is now
generated from nexusai_mp.c and ffi-attrs is enabled.

Refs: agent-control-plane-17, python-runtime-gui-08, python-runtime-gui-v01,
APPX python-runtime-gui-v02

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 13: Medical capability wording — on-device topic, console strings, IANA port label

**Files:**
- Modify: `docs/ondevice_handbook/medical.md` (lines 22-27), `HANDBOOK.md:461`, `docs/medical-protocols.md:723`
- Modify: `src/kernel/cli.rs` (7 string literals; line numbers of 2026-09-29: 11831, 11832, 11833, 28404, 33370, 33616, 33705)
- Create: `tests/python/test_medical_cli_truth.py`
- Modify: `.github/workflows/ci.yml` (`doc-truth` job), `tools/docs/doc_truth.py` (rows)

**Interfaces:** none new. Wording mirrors `docs/PRODUCTION_READINESS.md:40-58`, the release gate's own description of the listener scope.

- [ ] **Step 1: Failing test** — create `tests/python/test_medical_cli_truth.py`:

```python
#!/usr/bin/env python3
"""Console strings must not overclaim the medical listener surface
(documentation-dx-14, APPX medical-protocols-compliance-v05; TRUTH 2026-09-29).

Grep-style regression in the pattern of tests/python/test_pip_support.py:
cli.rs is not host-mountable, so the literals are checked as text.
"""
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CLI = (ROOT / "src/kernel/cli.rs").read_text(errors="replace")
TOPIC = (ROOT / "docs/ondevice_handbook/medical.md").read_text()

OVERCLAIMS = (
    "POST Observations to /fhir/Observation",
    "Sends ORU^R01 messages over TCP MLLP framing",
    "C-ECHO, C-STORE, C-FIND supported",
    "— GraphQL mutations\"",
    "DICOM DIMSE PDU (C-ECHO, C-STORE, C-FIND)",
    "sample Observation -> POST",
    "\"  DIMSE: C-ECHO, C-STORE, C-FIND\"",
)
REQUIRED = (
    "SCP listener: C-ECHO + Secondary Capture C-STORE only",
    "mutations not implemented",
    "not sent: no FHIR upload path",
    "no outbound MLLP sender",
)


class MedicalCliTruth(unittest.TestCase):
    def test_overclaims_absent(self):
        for s in OVERCLAIMS:
            self.assertNotIn(s, CLI, s)

    def test_truthful_wording_present(self):
        for s in REQUIRED:
            self.assertIn(s, CLI, s)

    def test_topic_splits_codec_from_listener(self):
        self.assertNotIn("DIMSE PDU support: C-ECHO (verification), C-STORE, C-FIND.", TOPIC)
        self.assertIn("no C-FIND/C-MOVE SCP", TOPIC)
        self.assertIn("receives and ACKs only", TOPIC)


if __name__ == "__main__":
    unittest.main()
```

Run: `python3 tests/python/test_medical_cli_truth.py` → 3 failures.

- [ ] **Step 2: cli.rs literals** (string contents only; surrounding code unchanged)

| Line | New literal |
|---|---|
| 11831 | `"FHIR R4 endpoint configured. Use 'medical fhir status' to inspect and 'medical fhir ping' to test reachability. Observation upload is not implemented; 'medical fhir observe' prints a sample (not sent: no FHIR upload path)."` |
| 11832 | `"HL7 v2/MLLP endpoint configured. Use 'medical hl7 status' to inspect. The MLLP listener (2575) receives and ACKs only; 'medical hl7 sample' prints an ORU^R01 frame (no outbound MLLP sender)."` |
| 11833 | `"DICOM endpoint configured. Use 'medical dicom ping <host>' to verify reachability. Codec: C-ECHO/C-STORE/C-FIND request builders (SCU); SCP listener: C-ECHO + Secondary Capture C-STORE only."` |
| 28404 | `"  POST   /fhir/$graphql           — GraphQL (mutations not implemented)"` |
| 33370 | `"  dicom       DICOM codec: C-ECHO/C-STORE/C-FIND builders (SCU); SCP listener: C-ECHO + Secondary Capture C-STORE only"` |
| 33616 | format string `"medical fhir: sample Observation for {}/fhir/Observation (not sent: no FHIR upload path)"` |
| 33705 | `"  DIMSE codec: C-ECHO, C-STORE, C-FIND request builders (SCU only)"` |

- [ ] **Step 3: Topic and port label** — `docs/ondevice_handbook/medical.md` line 22 → `- HL7 v2.5.1 codec: builds and parses ORU^R01 and ADT^A01/A03. The MLLP listener (2575, TLS) receives and ACKs only — nothing is routed to an application consumer, and there is no outbound MLLP sender.`; line 23 → `- MLLP framing (SB/EB/CR); the listener answers AA/AE ACKs.`; line 27 → `- DICOM codec: C-ECHO, C-STORE and C-FIND request builders (SCU). The DICOM SCP listener (11112, TLS) serves C-ECHO and Secondary Capture C-STORE only; datasets are stored raw (no Part 10 header), and there is no C-FIND/C-MOVE SCP or worklist.` `HANDBOOK.md:461` cell `11112 (IANA dicom-tls)` → `11112 (IANA-registered as \`dicom\`; TLS-only here — IANA \`dicom-tls\` is 2762)`. `docs/medical-protocols.md:723` `the IANA dicom-tls port 11112` → `port 11112 (IANA \`dicom\`; this listener is TLS-only — IANA's \`dicom-tls\` port is 2762)`. Source for the registry: https://www.iana.org/assignments/service-names-port-numbers (11112/tcp `dicom`, 2762/tcp `dicom-tls`) — re-check the registry entry when executing.

- [ ] **Step 4: Rows** — append to `STALE_CLAIMS`: `("HANDBOOK.md", r"IANA dicom-tls\)", "medical-protocols-compliance-v05")`, `("docs/medical-protocols.md", r"IANA dicom-tls port", "medical-protocols-compliance-v05")`, `("docs/ondevice_handbook/medical.md", r"DIMSE PDU support: C-ECHO \(verification\), C-STORE, C-FIND", "documentation-dx-14")`.

- [ ] **Step 5: Verify** — `python3 tests/python/test_medical_cli_truth.py` → `OK`; `python3 tools/docs/doc_truth.py --check` → `OK`; compile the strings: `cargo check --target aarch64-unknown-none --no-default-features --features medical-device` → `Finished` (string-only change; run once, it is the only cargo step in this task).

- [ ] **Step 6: CI** — add `      - run: python3 tests/python/test_medical_cli_truth.py` to the `doc-truth` job.

- [ ] **Step 7: Commit**

```bash
git add src/kernel/cli.rs docs/ondevice_handbook/medical.md HANDBOOK.md docs/medical-protocols.md tests/python/test_medical_cli_truth.py tools/docs/doc_truth.py .github/workflows/ci.yml
git commit -m "fix(medical): console and on-device topic stop overclaiming listener scope

Console setup/status text promised FHIR POST, outbound HL7 sending,
C-FIND support and GraphQL mutations; the SCP serves C-ECHO + SC C-STORE
and the MLLP listener only ACKs. Port 11112 was labelled IANA dicom-tls.

Refs: documentation-dx-14, APPX medical-protocols-compliance-v05,
medical-protocols-compliance-v05

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---
### Task 14: LLM runtime docs — current limits and a generated `llm` verb reference

**Files:**
- Modify: `docs/architecture/llm-runtime.md` (lines 129-135; add a generated block after "Kernel CLI Flow")
- Modify: `HANDBOOK.md` (new §8.1c after §8.1b)
- Modify: `tools/docs/doc_truth.py` (new check `llm-verbs`), `tests/python/test_doc_truth.py`

**Interfaces:** Adds `"llm-verbs"` to `CHECKS` and `CHECK_FUNCS`; `render_llm_verbs(root: Path) -> str`; `emit()` splices block `llm-verbs` into `docs/architecture/llm-runtime.md`. Source of truth is the console help table in `src/kernel/cli.rs` (24 `("llm …", "…")` tuples, around lines 3790-3850).

- [ ] **Step 1: Failing test** — append to `tests/python/test_doc_truth.py`:

```python
class LlmVerbs(unittest.TestCase):
    CLI = ('const LLM_HELP: &[(&str, &str)] = &[\n    ("llm status", "runtime state"),\n'
           '    (\n        "llm quant [int8|smooth [on|off]|status]",\n        "quantization paths",\n    ),\n];\n')

    def test_llm_verb_block(self):
        files = {"src/kernel/cli.rs": self.CLI,
                 "docs/architecture/llm-runtime.md": "x\n<!-- BEGIN GENERATED: llm-verbs -->\n<!-- END GENERATED: llm-verbs -->\n",
                 "docs/api/openapi.yaml": "openapi: 3.1.0\ninfo: {title: t, version: '1'}\npaths: {}\n",
                 "docs/api/openapi.json": "{}\n"}
        with Root(files) as r:
            self.assertEqual(doc_truth.check_llm_verbs(r.path),
                             ["docs/architecture/llm-runtime.md: generated llm-verbs block is stale — run: python3 tools/docs/doc_truth.py --emit"])
            doc_truth.emit(r.path)
            text = (r.path / "docs/architecture/llm-runtime.md").read_text()
            self.assertIn("| `llm quant [int8|smooth [on|off]|status]` | quantization paths |", text.replace("\\|", "|"))
            self.assertEqual(doc_truth.check_llm_verbs(r.path), [])
```

Run: `python3 tests/python/test_doc_truth.py LlmVerbs` → `AttributeError: module 'doc_truth' has no attribute 'check_llm_verbs'`.

- [ ] **Step 2: Implement** — in `tools/docs/doc_truth.py`: add `"llm-verbs"` to the end of `CHECKS`; add

```python
LLM_HELP_RE = re.compile(r'\(\s*"(llm [^"]*)"\s*,\s*"([^"]*)"\s*,?\s*\)')
LLM_BLOCK_REL = "docs/architecture/llm-runtime.md"


def render_llm_verbs(root: Path) -> str:
    rows: list[tuple[str, str]] = []
    for verb, desc in LLM_HELP_RE.findall(_read(root / "src/kernel/cli.rs")):
        if verb not in [v for v, _ in rows]:
            rows.append((verb, desc))
    lines = ["Generated from the console help table in `src/kernel/cli.rs` by `python3 tools/docs/doc_truth.py --emit`.",
             "", "| Verb | Help text |", "|---|---|"]
    for verb, desc in rows:
        # string concatenation, not an f-string: a backslash inside f-string
        # braces is a syntax error before Python 3.12 (CI uses 3.11)
        lines.append("| `" + verb.replace("|", "\\|") + "` | " + desc.replace("|", "\\|") + " |")
    return "\n".join(lines)


def check_llm_verbs(root: Path) -> list[str]:
    path = root / LLM_BLOCK_REL
    if not path.exists():
        return [f"{LLM_BLOCK_REL}: missing"]
    text = _read(path)
    spliced = splice(text, "llm-verbs", render_llm_verbs(root))
    if spliced is None:
        return [f"{LLM_BLOCK_REL}: missing llm-verbs generated-block markers"]
    if spliced != text:
        return [f"{LLM_BLOCK_REL}: generated llm-verbs block is stale — run: python3 tools/docs/doc_truth.py --emit"]
    return []
```

  register `"llm-verbs": check_llm_verbs` in `CHECK_FUNCS`, and append to `emit()`:

```python
    llm_path = root / LLM_BLOCK_REL
    if llm_path.exists() and (root / "src/kernel/cli.rs").exists():
        spliced = splice(_read(llm_path), "llm-verbs", render_llm_verbs(root))
        if spliced is not None:
            llm_path.write_text(spliced)
```

  Run: `python3 tests/python/test_doc_truth.py` → `Ran 15 tests` … `OK`.

- [ ] **Step 3: llm-runtime.md** — replace lines 129-135 (`## Current Limits` block) with:

```text
## Current Limits (2026-09-29)

- Model size is bounded by RAM and the model heap, not by the filesystem: EFS2 has no file-size limit and board images stream Qwen2.5 0.5B–1.5B packs from a raw disk-blob LBA. One primary model plus one parked planner model can be resident; run `llm unload` before switching models.
- On RK3588 the production path is the raw-MMIO RKNPU2 regcmd path (`src/drivers/npu.rs`, `src/drivers/rknpu/`): INT8 matvec by default; INT4 W4A4 modes are refused while `LLM_SAFE_MODE` is true in `src/kernel/cli.rs`. Attention, RoPE, RMSNorm, softmax and tokenization run on the CPU.
- The vendor-firmware mailbox backend and the stub backend remain for bring-up and QEMU; `llm selftest` exercises the offload path on either.
- Sampling supports temperature, top-k, top-p and repetition penalty (`src/kernel/llm_sample.rs`), set with `llm sampling`.
```

  and insert after the `## Kernel CLI Flow` section (before `## Numerical Conventions`):

```text
## Operator verbs

<!-- BEGIN GENERATED: llm-verbs -->
<!-- END GENERATED: llm-verbs -->
```

- [ ] **Step 4: HANDBOOK §8.1c** — insert before `### 8.2` (after §8.1b):

```text
### 8.1c Verbs that change numerics, memory policy or where prompts go

These persist with `llm save`. Full list: docs/architecture/llm-runtime.md › Operator verbs (generated from the console help table).

- `llm quant [int8|smooth [on|off]|status]` — INT8 is the supported path; SmoothQuant changes activation scaling, so re-run `llm selftest` after toggling. INT4 modes are refused while `LLM_SAFE_MODE` is set.
- `llm resident [require|allow|status]` and `llm paging [on|off|status]` — resident-model policy and weight paging from the disk blob.
- `llm priority <remote-first|local-first|remote-only|local-only>` — decides whether prompts leave the device; the `remote-*` settings send prompts and RAG context to the configured endpoint (see §8.4 on `baa_signed`).
- `llm planner [status|select <n>|none|open|unload|verify]` — the second (planner) model slot.
- `llm sampling [<temp_milli> <top_k> <top_p_milli> [rep_milli]|status]` — sampler parameters.
```

- [ ] **Step 5: Emit, enable, verify** — `python3 tools/docs/doc_truth.py --emit`; add `"llm-verbs"` to `DEFAULT_CHECKS`; append `("docs/architecture/llm-runtime.md", r"Sampling is greedy only|vendor-firmware mailbox backend, which can expose", "ai-runtime-12")` to `STALE_CLAIMS`; `python3 tools/docs/doc_truth.py --check` → `OK`; `grep -c "llm sampling" docs/architecture/llm-runtime.md` → `≥ 2`.

- [ ] **Step 6: Commit**

```bash
git add docs/architecture/llm-runtime.md HANDBOOK.md tools/docs/doc_truth.py tests/python/test_doc_truth.py
git commit -m "docs(llm): current limits and a generated llm verb reference

llm-runtime.md still claimed greedy-only sampling, a firmware-mailbox-only
hardware path and FS limits that preclude 1B models; quant/resident/
paging/planner/priority/sampling were undocumented. The verb table is now
generated from the console help table.

Refs: ai-runtime-12, ai-runtime-21

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 15: A/B layout and verified-boot docs describe the mechanism that exists

**Files:**
- Modify (rewrite): `docs/deployment/AB_PARTITION_LAYOUT.md` (107 lines → new content below)
- Modify: `docs/deployment/VERIFIED_BOOT_PER_BOARD.md` (lines 9-18, 45-92, 93-128, 130-150, 152-174, 176-193)
- Modify: `src/kernel/ota.rs` (header comment lines 23-27 only)
- Modify: `tools/docs/doc_truth.py` (rows)

**Interfaces:** none. Facts come from `boot/rk3588-skeleton/src/bootctl.rs:16-53` (BCB format, LBAs), `tools/rk3588_make_sdimage.py:25,56-63` (`--ab`), `tools/sign_boot_image.py:4-30`, `boot/rk3588-skeleton/Cargo.toml:20` (`verified-boot = ["boot-kernel"]`), and `Makefile:4798,4856,4936,5057` (skeleton built with `boot-kernel` / `boot-kernel,bl31-boot`, never `verified-boot`).

- [ ] **Step 1: Rows (failing)** — append to `STALE_CLAIMS`:

```python
    ("docs/deployment/AB_PARTITION_LAYOUT.md", r"boot-active\.txt|writes the new slot's kernel", "storage-fs-ota-20"),
    ("src/kernel/ota.rs", r"TODO\(bootloader\)", "storage-fs-ota-20"),
    ("docs/deployment/VERIFIED_BOOT_PER_BOARD.md", r"TPM-2\.0-equivalent interface via the|\(Renesas R-Car\)|1 day of work|~1 day", "board-support-19"),
```

  and to `REQUIRED_CLAIMS`: `("docs/deployment/VERIFIED_BOOT_PER_BOARD.md", r"^## Orange Pi 5B", "storage-fs-ota-20 / board-support-19")`.
  Run `python3 tools/docs/doc_truth.py --check` → exit 1 with those matches.

- [ ] **Step 2: Rewrite `docs/deployment/AB_PARTITION_LAYOUT.md`** with exactly:

```text
# A/B boot layout (UPD-001) — as implemented

**UCF control:** UPD-001 (partial). **Status date:** 2026-09-29.

This describes the A/B mechanism that exists in the tree. It replaces the
v0.5 design (FAT slot directories with an active-slot text file), which was
never implemented.

## Orange Pi 5B / RK3588 SD image (`tools/rk3588_make_sdimage.py --ab`)

| LBA | Size | Content |
|---|---|---|
| 16383 | 1 sector | Boot-control block (BCB): magic `NXBC`, format 1, active slot, pending slot, tries remaining, per-slot manifest version, boot counter, CRC-32 — `boot/rk3588-skeleton/src/bootctl.rs` (shared with the kernel as `boot_control`) |
| 16384 | 32 MiB | Slot A: signed kernel header + image (`tools/sign_boot_image.py`) |
| 81920 | 32 MiB | Slot B |
| 8388608 → card end − 4 MiB | rest | EFS2 volume (`blk_dwmmc`, feature `blk-tf-sdmmc`) |

Per boot the first-stage skeleton (`bootctl.rs` `choose`): pending slot with
tries > 0 → boot it and write back tries − 1; pending slot with tries = 0 →
roll back to the other slot; no pending slot → boot the active slot.
Signature verification of the slot happens only when the skeleton is built
with `--features verified-boot`, which no image target does today
(VERIFIED_BOOT_PER_BOARD.md).

Kernel side: `ota fetch` verifies an `NXOTAMF1` artifact, writes the
candidate slot and stages the BCB (`src/kernel/ota_doorbell.rs`) — over
virtio-blk only. On the RK3588 board the kernel cannot write the SD slots or
the BCB, never reads the BCB at boot, and confirms a boot without health
criteria (storage-fs-ota-01/02/03; OTA workstream,
docs/superpowers/plans/2026-09-29-gap-ota-real-media.md). `make
test-ota-delivery` covers the virtio path under QEMU.

## Other boards

No A/B layout is implemented for Raspberry Pi, Orange Pi AI Station /
5 Ultra / 5 Plus, Arduino Ventuno Q or TI AM62x; none of them boots on
silicon yet (board-support-01). Layouts will be specified when a board is in
the lab (BOARD workstream).
```

- [ ] **Step 3: VERIFIED_BOOT_PER_BOARD.md**
  - Lines 9-11 (`The kernel-side measurement + attestation pipeline … is complete and ships with each release.`) → `The kernel-side measurement + attestation pipeline ([\`src/kernel/attestation.rs\`](../../src/kernel/attestation.rs)) ships with each release but signs quotes with a software key (\`SoftwareBackend\`); no hardware-rooted backend exists (security-crypto-trust-09).`
  - Insert before `## Raspberry Pi (RPi 4 / RPi 5)` (line 45):

```text
## Orange Pi 5B (RK3588S) — the only board in the lab

**Chain:** RK3588 mask ROM → DDR-init blob (rkbin) → NexusAI EL3 skeleton
(`boot/rk3588-skeleton`) → optional TF-A BL31 → kernel at `0x00480000`.
There is no U-Boot and no FIT image on this path.

**Verification:** the skeleton checks a 512-byte v2 header and an Ed25519
signature (`tools/sign_boot_image.py` → `boot/rk3588-skeleton/src/verify.rs`)
only when built with `--features verified-boot`. No `image-orangepi-5b*`
target enables it (the Makefile builds the skeleton with `boot-kernel` or
`boot-kernel,bl31-boot`), so shipped 5B images boot unverified
(board-support-05; SUPPLY workstream). The mask ROM does not verify the
skeleton — no OTP key hash is programmed (ROT workstream).

**Status:** mechanism implemented and covered by host tests; not enabled in
any image; never exercised on silicon.

---

> The sections below describe boards that are **not in the lab** and have
> never booted this OS. They are unverified vendor-generic notes, kept only
> as a starting point.
```

  - Line 81-82 sentence `RPi 5's RP1 chip exposes a TPM-2.0-equivalent interface via the \`rp1_attest\` driver.` → `No attestation backend is identified for the Raspberry Pi 5; there is no \`rp1_attest\` driver in this repository or in mainline Linux.`
  - Line 93 heading → `## Orange Pi AI Station / 5 Ultra / 5 Plus (full RK3588) — not in the lab`; line 95 → `**Bootloader (design note, never built):** TF-A + U-Boot FIT is one option; the in-tree RK3588 path is the skeleton in the Orange Pi 5B section, which these boards cannot reach yet (board-support-01).`
  - Line 130 heading `## Arduino Ventuno Q (Renesas R-Car)` → `## Arduino Ventuno Q — not in the lab (SoC unconfirmed)` and insert below it `The in-tree profile reuses the Raspberry Pi BCM2711 display and camera paths (\`src/drivers/display_rpi.rs\`, \`src/drivers/camera.rs\`), while this section previously assumed a Renesas R-Car boot chain; neither assumption has been checked against hardware.`
  - Every `1 day of work` / `~1 day` estimate (lines 88, 125, 148, 172, 191) → `effort not estimated — board not in the lab`.
  - Cross-board table (176-185): insert as the first data row `| Orange Pi 5B | none (no OTP key hash — RFC 0002 Phase 5) | NexusAI skeleton (+ TF-A BL31) | implemented, **not enabled in any image** | host-tested only |`.

- [ ] **Step 4: ota.rs header** — replace lines 23-27 (`//! TODO(bootloader): …` through `…requires the bootloader complement.`) with:

```rust
//! Boot-time complement (2026-09-29): the RK3588 first-stage skeleton reads
//! the boot-control block (boot/rk3588-skeleton/src/bootctl.rs, shared with
//! the kernel as `boot_control`), decrements tries for a slot on probation
//! and rolls back when they run out. Still missing on the kernel side: BCB
//! writes go over virtio-blk only (ota_doorbell.rs), the BCB is never read
//! at boot, and confirmation has no health criteria — see
//! docs/superpowers/plans/2026-09-29-gap-ota-real-media.md.
```

- [ ] **Step 5: Verify** — `python3 tools/docs/doc_truth.py --check` → `OK`; `cargo check --target aarch64-unknown-none --no-default-features` → `Finished` (comment-only change in ota.rs).

- [ ] **Step 6: Commit**

```bash
git add docs/deployment/AB_PARTITION_LAYOUT.md docs/deployment/VERIFIED_BOOT_PER_BOARD.md src/kernel/ota.rs tools/docs/doc_truth.py
git commit -m "docs(deploy): A/B and verified-boot docs describe the BCB/skeleton that exists

AB_PARTITION_LAYOUT described FAT slot directories that were never built,
VERIFIED_BOOT_PER_BOARD had no 5B section while describing TF-A/U-Boot, an
rp1_attest driver that does not exist and a Renesas Ventuno Q, and ota.rs
still said the bootloader complement was unimplemented.

Refs: storage-fs-ota-20, board-support-19

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 16: Driver status banners — dated, per-path verification tags

**Files:** Modify (comments only): `src/drivers/hdptx_rk3588.rs` (lines 13-22), `src/drivers/vop2_rk3588.rs` (lines 11-16), `src/drivers/usb_uvc.rs` (line 22 sentence), `src/drivers/hdmi_rx_rk3588.rs` (after line 8), `src/drivers/video_source.rs` (lines 1-4); `tools/docs/doc_truth.py` (rows).

**Interfaces:** none. Tag vocabulary (from `AGENTS.md` conventions): `BOARD-VERIFIED <board> <date>`, `UNVERIFIED`, `BOOT-UNVERIFIED`.

- [ ] **Step 1: Rows (failing)** — append to `STALE_CLAIMS`:

```python
    ("src/drivers/hdptx_rk3588.rs", r"STATUS — M1, work in progress", "drivers-hardware-11"),
    ("src/drivers/vop2_rk3588.rs", r"STATUS — M1 WIP", "drivers-hardware-11"),
    ("src/drivers/usb_uvc.rs", r"no resolution switching after claim", "drivers-hardware-11"),
```

  Run `python3 tools/docs/doc_truth.py --check` → three matches.

- [ ] **Step 2: hdptx_rk3588.rs** — replace lines 13-22 (from `//! ## STATUS — M1, work in progress` through `… dw-hdmi-qp (\`0xFDE8_0000\`) and VOP2 (\`0xFDD9_0000\`).`) with:

```rust
//! ## STATUS (2026-09-29)
//! In use on the Orange Pi 5B native HDMI-TX console path (the gap review
//! of 2026-09-29 lists HDMI-TX among the board-proven drivers; re-confirm in
//! the TRUTH board batch — this banner is not itself evidence). The CRU
//! clock/reset hooks are wired: `phy_clk_enable` → `cru_rk3588::enable_hdptx0`,
//! resets → `cru_rk3588::Hdptx0Reset` (below). UNVERIFIED: every mode other
//! than the fixed 1080p60 ROPLL table entry.
```

- [ ] **Step 3: vop2_rk3588.rs** — replace lines 11-16 (from `//! ## STATUS — M1 WIP` through `…sourced from the hdptx PHY pixel clock via CRU).`) with:

```rust
//! ## STATUS (2026-09-29)
//! The primary-plane mode-set drives the Orange Pi 5B native HDMI console
//! (re-confirm in the TRUTH board batch). UNVERIFIED sub-paths: the
//! Cluster0 video plane (`enable_cluster0_video`, marked UART-unverified
//! below), AFBC, and every timing other than 1080p60.
```

- [ ] **Step 4: usb_uvc.rs** — in the "Limitations" doc paragraph replace `no audio; no resolution switching after claim (the claim-time` / `//! negotiation picks` with `no audio; the claim-time` / `//! negotiation picks` and append after `NV12 > YUY2 > MJPEG).` the sentence ` \`set_mode\` re-negotiates the mode in place afterwards (\`camera usb <WxH>\`).` (Keep the rest of the paragraph and every dated note intact.)

- [ ] **Step 5: HDMI-RX** — `src/drivers/hdmi_rx_rk3588.rs`: insert after line 14 (`/// polls, so IRQs are simply never enabled).`) the lines `///` / `/// STATUS (2026-09-29): BOOT-UNVERIFIED — the rewrite has never run on a` / `/// 5 Plus / 5 Ultra; README tags the feature [unverified].`. `src/drivers/video_source.rs` line 2-3: `Full-RK3588 only (HDMI input). BOOT-UNVERIFIED on RK3588S/5B (no` / `//! HDMI-in).` → `Full-RK3588 only (HDMI input). BOOT-UNVERIFIED everywhere: the 5B` / `//! (RK3588S) has no HDMI-in, and no full-RK3588 board has run it.`

- [ ] **Step 6: Verify** — `python3 tools/docs/doc_truth.py --check` → `OK`; `cargo check --target aarch64-unknown-none --features board-orangepi-5b` → `Finished` (these files are compiled only with RK3588 features; comment-only change).

- [ ] **Step 7: Commit**

```bash
git add src/drivers/hdptx_rk3588.rs src/drivers/vop2_rk3588.rs src/drivers/usb_uvc.rs src/drivers/hdmi_rx_rk3588.rs src/drivers/video_source.rs tools/docs/doc_truth.py
git commit -m "docs(drivers): replace stale M1/WIP banners with dated verification status

hdptx said its CRU hooks were TODO although it calls cru_rk3588; vop2 said
'logic to finish'; usb_uvc denied the set_mode it implements. Reviewers
could not tell verified code from scaffold.

Refs: drivers-hardware-11, drivers-hardware-04

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 17: SIEM rules against the real audit/log schema; enable `siem-schema`

**Files:** Modify: `docs/compliance/SIEM_ALERT_RULES.md` (lines 26-34, 42-54, 91-92, 99-100, 154, 181, 207, 217, 227, 270-290, 310-316); `tools/docs/doc_truth.py`.

**Interfaces:** Enables `siem-schema`. Real schema: `AuditAction` variants in `src/kernel/audit.rs:48-105` (29 variants); system/audit log line `audit tick=<n> seq=<n> cat=<system|auth|network|security|audit> actor=… action=… target=… outcome=<info|success|failure|denied> reason=… prev=<16 hex> mac=<16 hex>` (`src/kernel/logging.rs:381-384, 628-655`).

- [ ] **Step 1: Failing state** — `python3 tools/docs/doc_truth.py --check --only siem-schema` → 12 errors (macros `klog_info!`, `klog_warn!`, `klog_error!`; actions `RoleAssign`, `PrivilegeEscalate`, `KeyExport`, `KeyRotate`, `Login` ×4, `SuppressionApplied`). Append to `STALE_CLAIMS`: `("docs/compliance/SIEM_ALERT_RULES.md", r"Login Failure|level=fatal|13-name whitelist|CRY-001|DLP-001|AUD-001", "audit-logging-observability-15")`.

- [ ] **Step 2: Rewrite**
  - Line 32 comment `// 13-name whitelist` → `// static resource-name set (see audit.rs callers)`; add after the JSON block: `\`timestamp\` is \`audit::current_tick()\` — a per-boot event counter, not wall-clock time (audit-logging-observability-02; TIME workstream). SIEM correlation must use the shipper's receive time until C-TIME lands.`
  - §2.2 (lines 42-54) → heading kept; body:

```text
Emitted by `kernel::logging` (`src/kernel/logging.rs`) as one text line per
event — there are no severity levels, no JSON and no thread/correlation ids
(audit-logging-observability-21):

    audit tick=<n> seq=<n> cat=<system|auth|network|security|audit> actor=<a> action=<x> target=<t> outcome=<info|success|failure|denied> reason=<r> prev=<16 hex> mac=<16 hex>

`mac` is FNV-1a over a compile-time key, not a cryptographic MAC
(audit-logging-observability-07). Lines are queued and flushed to
`/var/logging.log` from the main loop; a panic line is not guaranteed to
reach storage (audit-logging-observability-v06).
```

  - Line 91 `action=RoleAssign` → `action=RoleChange`; line 92 → `| AUTHZ-003 | P1 | Privilege escalation attempt: \`action=RoleChange\` or \`action=CapabilityDeny\` with result \`Denied\` |`; line 99 → `| CRYPTO-001 | P1 | Key export — **inactive (pending schema)**: no AuditAction exists for key export yet (KEYS / AUDIT workstreams) |`; line 100 → `| CRYPTO-002 | P3 | Key rotation — **inactive (pending schema)**: no dedicated AuditAction exists |`; line 154 → `| AVAIL-001 | P1 | Kernel panic — **inactive (pending schema)**: no severity levels exist and the panic line is not flushed (FAULT / AUDIT workstreams) |`.
  - Query examples (lines 181, 207, 217, 227): replace `Login` with `AuthFailure` and drop the separate `result=Failure` / `outcome="failure"` predicates where the action already encodes failure (for example line 207 → `index=audit action=AuthFailure earliest=-5m`).
  - Lines 270-273 (emergency suppression): `This is logged as` / `` `action=SuppressionApplied` in the audit log.`` → `Suppressions are recorded in the SIEM's own audit trail; the device emits no suppression event.`
  - §8 (lines 280-290): AUTH-001 → `replay 5 dummy \`action=AuthFailure\` audit lines with \`user_id=99999\` (test user) into the SIEM ingest; verify the alert fires; clean up`; CRYPTO-001 → `inactive until a key-export AuditAction exists (no test)`; AVAIL-001 → `inactive until severity levels and a flushed panic record exist (no test)`; SAFE-001 unchanged.
  - §10 mapping (lines 310-316): `CRY-001` → `CR-001`; `DLP-001` → `DP-002`; `AUD-001` → `LOG-001`; `NET-002` → `CR-002`.

- [ ] **Step 3: Enable and verify** — `DEFAULT_CHECKS` gains `"siem-schema"`; `python3 tools/docs/doc_truth.py --check` → `OK`.

- [ ] **Step 4: Commit**

```bash
git add docs/compliance/SIEM_ALERT_RULES.md tools/docs/doc_truth.py
git commit -m "docs(siem): rules and tests against the real AuditAction and log schema

The rule library described klog_* JSON with levels and tids that do not
exist and fired on Login/KeyExport/level=fatal events no code emits. Rules
that cannot fire are marked inactive (pending schema).

Refs: audit-logging-observability-15

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---
### Task 18: Test plan execution status from the real inventory; testing-doc truth

**Files:**
- Create: `tools/compliance/test_inventory.py`, `tests/python/test_test_inventory.py`
- Modify: `docs/compliance/COMPLIANCE_TEST_PLAN.md` (header lines 3-7; §3.1 lines 758-772; §3.2 lines 774-791; §3.3 lines 793-812)
- Modify: `AGENTS.md` (lines 82, 141), `docs/CODE_REVIEW_REPORT.md:34-35`
- Modify: `.github/workflows/ci.yml` (`doc-truth` job), `Makefile` (`test-doc-truth` target), `tools/docs/doc_truth.py` (row)

**Interfaces:** Produces `tools/compliance/test_inventory.py` with `plan_cases(plan_text: str) -> list[tuple[str, str, list[str]]]`, `render_status_block(root: Path, plan_text: str) -> str`, `check(root: Path) -> list[str]`, `emit(root: Path) -> None`, `main(argv: list[str] | None = None) -> int` (`--check`, `--emit`, `--inventory`). The generated block holds only per-case status (it changes when a named test is created or mounted), not crate-wide counts, so ordinary test additions do not churn it; `--inventory` prints the counts on demand.

- [ ] **Step 1: Failing tests** — create `tests/python/test_test_inventory.py`:

```python
#!/usr/bin/env python3
"""Host tests for tools/compliance/test_inventory.py (TRUTH, 2026-09-29;
testing-ci-release-05). IEC 62304 §5.6.7 / §5.7.5 test records."""
from __future__ import annotations

import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "tools" / "compliance"))
import test_inventory  # noqa: E402

PLAN = """# Plan
#### UT-001: Alpha
**Evidence:** `cargo test x::tests::test_alpha`
#### UT-002: Pixel
**Evidence:** `cargo test medimg::tests::test_pixel_access`
#### UT-003: Crc
**Evidence:** `cargo test crypto::tests::test_crc32_consistency`
#### UT-004: Missing
**Evidence:** `cargo test x::tests::test_missing`
#### ST-001: Manual
**Evidence:** MicroPython REPL validation
## 3.1
<!-- BEGIN GENERATED: test-status -->
<!-- END GENERATED: test-status -->
"""
FILES = {
    "tests/kernel_unit_tests.rs": '#[path = "../src/kernel/medimg.rs"]\nmod medimg;\n#[test]\nfn test_alpha() {}\n',
    "src/kernel/medimg.rs": "#[cfg(test)] mod tests { #[test] fn test_pixel_access() {} }\n",
    "src/kernel/crypto.rs": "#[test]\nfn test_crc32_consistency() {}\n",
    ".github/workflows/ci.yml": "run: cargo test --test kernel_unit_tests\n",
    "docs/compliance/COMPLIANCE_TEST_PLAN.md": PLAN,
}


class Repo:
    def __init__(self, files):
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name)
        for rel, text in files.items():
            self.write(rel, text)

    def write(self, rel, text):
        p = self.root / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(text)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self._tmp.cleanup()


class Inventory(unittest.TestCase):
    def test_case_statuses(self):
        with Repo(FILES) as r:
            test_inventory.emit(r.root)
            text = (r.root / "docs/compliance/COMPLIANCE_TEST_PLAN.md").read_text()
            self.assertIn("| UT-001 | Alpha | `test_alpha` | `tests/kernel_unit_tests.rs::test_alpha` | EXISTS, RUN IN CI — not yet linked as evidence |", text)
            self.assertIn("| UT-002 | Pixel | `test_pixel_access` | `src/kernel/medimg.rs::test_pixel_access` | EXISTS, COMPILED BY A HOST TEST CRATE — not yet linked as evidence |", text)
            self.assertIn("| UT-003 | Crc | `test_crc32_consistency` | `src/kernel/crypto.rs::test_crc32_consistency` | EXISTS, NEVER COMPILED (module not mounted by any host test crate) |", text)
            self.assertIn("| UT-004 | Missing | `test_missing` | — | NOT IMPLEMENTED — named test does not exist |", text)
            self.assertIn("| ST-001 | Manual | — | — | MANUAL — no automated test named |", text)
            self.assertIn("**Execution status: NOT EXECUTED.**", text)
            self.assertEqual(test_inventory.check(r.root), [])

    def test_pass_claims_forbidden(self):
        with Repo(FILES) as r:
            r.write("docs/compliance/COMPLIANCE_TEST_PLAN.md", PLAN + "| **TOTAL** | | **125** | **125/125 ✅** |\ncargo test --lib\n")
            test_inventory.emit(r.root)
            errs = test_inventory.check(r.root)
            self.assertEqual(len([e for e in errs if "claims an execution" in e]), 2, errs)

    def test_stale_block_detected(self):
        with Repo(FILES) as r:
            test_inventory.emit(r.root)
            r.write("tests/extra.rs", "#[test]\nfn test_missing() {}\n")
            self.assertIn("docs/compliance/COMPLIANCE_TEST_PLAN.md: generated test-status block is stale — run: python3 tools/compliance/test_inventory.py --emit",
                          test_inventory.check(r.root))

    def test_markers_missing(self):
        with Repo(dict(FILES, **{"docs/compliance/COMPLIANCE_TEST_PLAN.md": "#### UT-001: A\n"})) as r:
            self.assertEqual(test_inventory.check(r.root),
                             ["docs/compliance/COMPLIANCE_TEST_PLAN.md: missing '<!-- BEGIN GENERATED: test-status -->' markers"])


if __name__ == "__main__":
    unittest.main()
```

Run: `python3 tests/python/test_test_inventory.py` → `ModuleNotFoundError: No module named 'test_inventory'`.

- [ ] **Step 2: Create `tools/compliance/test_inventory.py`**

```python
#!/usr/bin/env python3
"""test_inventory.py — execution status of docs/compliance/COMPLIANCE_TEST_PLAN.md derived
from the real test inventory (TRUTH workstream, 2026-09-29).

The plan reported "125/125 PASS" for tests run with `cargo test --lib`
(there is no lib target) and 39 of its 42 named tests did not exist
(testing-ci-release-05). For every UT-/ST- case this tool reports whether
the named test exists, whether its module is compiled by a host test crate,
and whether CI runs that crate, and splices the table between
`<!-- BEGIN GENERATED: test-status -->` / `<!-- END GENERATED: test-status -->`.

--check fails when the block is stale or the plan claims executions
("N/N ✅", `cargo test --lib`, tarpaulin); --emit rewrites the block;
--inventory prints crate / make-target / python-test counts.

Frameworks: IEC 62304 §5.6.7 + §5.7.5 (test records) + §8.1.2,
ISO 13485 §7.3.6.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
PLAN_REL = "docs/compliance/COMPLIANCE_TEST_PLAN.md"
BLOCK = "test-status"
CASE_RE = re.compile(r"^#### ((?:UT|ST)-\d{3}): (.+)$", re.M)
EVIDENCE_RE = re.compile(r"^\*\*Evidence:\*\*\s*(.+)$", re.M)
TEST_NAME_RE = re.compile(r"\b(test_[a-z0-9_]+)")
FN_RE = re.compile(r"\bfn\s+(test_[a-z0-9_]+)\s*\(")
TEST_ATTR_RE = re.compile(r"#\[test\]")
PATH_ATTR_RE = re.compile(r'#\[path\s*=\s*"([^"]+)"\]')
CI_TEST_RE = re.compile(r"--test\s+([A-Za-z0-9_]+)")
MAKE_TEST_TARGET_RE = re.compile(r"^(test-[A-Za-z0-9_.-]+)\s*:(?!=)", re.M)
FORBIDDEN_RE = re.compile(r"\d+/\d+\s*✅|✅\s*\d+/\d+|cargo test --lib|tarpaulin")
# #[path] values are relative to the including file (and, inside inline
# modules, to the module directory); the repo-relative tail is what matters.
ANCHORS = ("src/", "boot/", "tools/", "micropython_port/")


def _read(p: Path) -> str:
    return p.read_text(errors="replace")


def splice(text: str, name: str, body: str) -> str | None:
    begin = f"<!-- BEGIN GENERATED: {name} -->"
    end = f"<!-- END GENERATED: {name} -->"
    i, j = text.find(begin), text.find(end)
    if i < 0 or j < i:
        return None
    return text[: i + len(begin)] + "\n" + body.rstrip("\n") + "\n" + text[j:]


def _repo_rel(path_attr: str) -> str | None:
    for anchor in ANCHORS:
        i = path_attr.find(anchor)
        if i >= 0:
            return path_attr[i:]
    return None


def mounted_sources(root: Path) -> set[str]:
    out: set[str] = set()
    for crate in sorted((root / "tests").glob("*.rs")):
        for p in PATH_ATTR_RE.findall(_read(crate)):
            rel = _repo_rel(p)
            if rel:
                out.add(rel)
    return out


def ci_test_crates(root: Path) -> set[str]:
    out: set[str] = set()
    wf = root / ".github" / "workflows"
    if wf.exists():
        for y in sorted(wf.glob("*.yml")):
            out.update(CI_TEST_RE.findall(_read(y)))
    return out


def test_index(root: Path) -> dict[str, list[str]]:
    index: dict[str, list[str]] = {}
    files = sorted((root / "tests").glob("*.rs"))
    if (root / "src").exists():
        files += sorted((root / "src").rglob("*.rs"))
    for f in files:
        rel = f.relative_to(root).as_posix()
        for name in FN_RE.findall(_read(f)):
            index.setdefault(name, []).append(rel)
    return index


def plan_cases(plan_text: str) -> list[tuple[str, str, list[str]]]:
    cases: list[tuple[str, str, list[str]]] = []
    matches = list(CASE_RE.finditer(plan_text))
    for i, m in enumerate(matches):
        end = matches[i + 1].start() if i + 1 < len(matches) else len(plan_text)
        ev = EVIDENCE_RE.search(plan_text[m.end():end])
        names = sorted(set(TEST_NAME_RE.findall(ev.group(1)))) if ev else []
        cases.append((m.group(1), m.group(2).strip(), names))
    return cases


def case_status(names: list[str], index: dict[str, list[str]], mounted: set[str], ci: set[str]) -> tuple[str, str]:
    if not names:
        return "—", "MANUAL — no automated test named"
    for n in names:
        for f in index.get(n, []):
            where = f"`{f}::{n}`"
            if f.startswith("tests/"):
                if Path(f).stem in ci:
                    return where, "EXISTS, RUN IN CI — not yet linked as evidence"
                return where, "EXISTS, NOT RUN IN CI"
            if f in mounted:
                return where, "EXISTS, COMPILED BY A HOST TEST CRATE — not yet linked as evidence"
            return where, "EXISTS, NEVER COMPILED (module not mounted by any host test crate)"
    return "—", "NOT IMPLEMENTED — named test does not exist"


def render_status_block(root: Path, plan_text: str) -> str:
    index, mounted, ci = test_index(root), mounted_sources(root), ci_test_crates(root)
    rows: list[str] = []
    counts: dict[str, int] = {}
    for cid, title, names in plan_cases(plan_text):
        where, status = case_status(names, index, mounted, ci)
        counts[status] = counts.get(status, 0) + 1
        named = ", ".join(f"`{n}`" for n in names) or "—"
        rows.append(f"| {cid} | {title} | {named} | {where} | {status} |")
    lines = [
        "Generated by `python3 tools/compliance/test_inventory.py --emit`; do not edit by hand.",
        "",
        "**Execution status: NOT EXECUTED.** No UT/ST case below has an execution record. "
        "A case counts as executed only when a named, existing test runs in CI and its "
        "result is archived as release evidence.",
        "",
        "| Status | Cases |",
        "|---|---:|",
    ]
    lines += [f"| {s} | {counts[s]} |" for s in sorted(counts)]
    lines += ["", "| Case | Title | Named test(s) | Found at | Status |", "|---|---|---|---|---|"]
    lines += rows
    return "\n".join(lines)


def check(root: Path) -> list[str]:
    text = _read(root / PLAN_REL)
    errors: list[str] = []
    spliced = splice(text, BLOCK, render_status_block(root, text))
    if spliced is None:
        errors.append(f"{PLAN_REL}: missing '<!-- BEGIN GENERATED: {BLOCK} -->' markers")
    elif spliced != text:
        errors.append(f"{PLAN_REL}: generated test-status block is stale — run: python3 tools/compliance/test_inventory.py --emit")
    for lineno, line in enumerate(text.splitlines(), 1):
        m = FORBIDDEN_RE.search(line)
        if m:
            errors.append(f"{PLAN_REL}:{lineno}: claims an execution that has no record ({m.group(0)!r})")
    return errors


def emit(root: Path) -> None:
    path = root / PLAN_REL
    text = _read(path)
    spliced = splice(text, BLOCK, render_status_block(root, text))
    if spliced is not None:
        path.write_text(spliced)


def inventory(root: Path) -> str:
    ci = ci_test_crates(root)
    out = ["Host test crates:"]
    for crate in sorted((root / "tests").glob("*.rs")):
        n = len(TEST_ATTR_RE.findall(_read(crate)))
        out.append(f"  {crate.relative_to(root).as_posix()}: {n} #[test] fns in the crate file; CI: {'yes' if crate.stem in ci else 'no'}")
    make = root / "Makefile"
    targets = sorted(set(MAKE_TEST_TARGET_RE.findall(_read(make)))) if make.exists() else []
    out.append(f"Make test targets ({len(targets)}): " + " ".join(targets))
    py = root / "tests" / "python"
    out.append(f"Python test scripts: {len(list(py.glob('test_*.py'))) if py.exists() else 0}")
    return "\n".join(out)


def main(argv: list[str] | None = None) -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--check", action="store_true")
    p.add_argument("--emit", action="store_true")
    p.add_argument("--inventory", action="store_true")
    p.add_argument("--root", type=Path, default=REPO_ROOT, help=argparse.SUPPRESS)
    args = p.parse_args(argv)
    if args.inventory:
        print(inventory(args.root))
        return 0
    if args.emit:
        emit(args.root)
    errors = check(args.root)
    if errors:
        print("Test-plan truth errors:", file=sys.stderr)
        for e in errors:
            print(f"  {e}", file=sys.stderr)
        return 1
    print("OK: docs/compliance/COMPLIANCE_TEST_PLAN.md execution status matches the test inventory.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
```

Run: `python3 tests/python/test_test_inventory.py` → `Ran 4 tests` … `OK`.

- [ ] **Step 3: Rewrite the plan's status sections**
  - Header: after `**Scope:** …` (line 7) add `**Revised:** 2026-09-29 — **Execution status: NOT EXECUTED (specification only).** See §3.1; results previously reported here were never produced by any runnable command (testing-ci-release-05).`
  - §3.1 (lines 758-772: heading `### 3.1 Test Execution Matrix` through the `TOTAL … 125/125 ✅` row) → `### 3.1 Execution status (generated)` / blank / `<!-- BEGIN GENERATED: test-status -->` / `<!-- END GENERATED: test-status -->`.
  - §3.2 code block (lines 776-791) → replace its body with

```text
# Host unit tests — the only Rust suite CI runs (x86_64-unknown-linux-gnu in CI)
cargo test --test kernel_unit_tests --target aarch64-apple-darwin
# Other host test crates — not run in CI yet (CI workstream)
cargo test --test tls_client_certverify --target aarch64-apple-darwin
cargo test --test hid_digitizer_tests --target aarch64-apple-darwin
# QEMU integration (serial-transcript greps) — not run in CI yet
make test-cli
make test-medical-e2e
# Coverage — CI job `coverage`, 70 % gate over host-mounted modules only
cargo llvm-cov --target x86_64-unknown-linux-gnu --test kernel_unit_tests
# Compliance / documentation truth gates
make test-doc-truth
```

  - §3.3 (lines 795-812) `PASS Criteria:` block: replace the line `✅ 125/125 tests passed (100%)` with `☐ Every UT/ST case linked to an existing test that runs in CI, with archived results`, and change the other `✅` bullets of the PASS block to `☐` (they are criteria, not results).
  - `python3 tools/compliance/test_inventory.py --emit` → `OK: …`. Expect the generated summary to show 3 `EXISTS, NEVER COMPILED` cases (`test_crc32_consistency`, `test_image_creation`, `test_pixel_access`), 2 `MANUAL`, and the rest `NOT IMPLEMENTED`.

- [ ] **Step 4: Testing-doc truth** — `AGENTS.md:82` `\`libmicropython.a\` from the \`third_party/micropython\` submodule; the` → `\`libmicropython.a\` from a local MicroPython checkout at \`third_party/micropython\` (untracked and not a git submodule — there is no \`.gitmodules\`; the CI workstream pins it); the`; `AGENTS.md:141` → `- The MicroPython build requires a MicroPython checkout at \`third_party/micropython\` (untracked, not a submodule).`; `docs/CODE_REVIEW_REPORT.md:34-35` `— passed` / `  (110 tests)` → `— passed` / `  (110 tests at the time of this report; the suite has grown since — rerun for the current count)`. Append to `STALE_CLAIMS` in `tools/docs/doc_truth.py`: `("AGENTS.md", r"`third_party/micropython` submodule", "testing-ci-release-21")`.

- [ ] **Step 4b: Point SLM-001 at the generator** — in `docs/compliance/UCF_CONTROLS.yaml` SLM-001 `current_state.notes`, append ` Execution status per case is generated by tools/compliance/test_inventory.py into docs/compliance/COMPLIANCE_TEST_PLAN.md §3.1.`; run `python3 tools/compliance/ucf_export.py --check` → `OK …` (notes are not rendered into views, so no re-emit is needed) and add `docs/compliance/UCF_CONTROLS.yaml` to this task's commit.

- [ ] **Step 5: Wire** — `.github/workflows/ci.yml` `doc-truth` job: add `      - run: python3 tests/python/test_test_inventory.py` and `      - run: python3 tools/compliance/test_inventory.py --check`. `Makefile` `test-doc-truth` recipe: append

```make
	@$(PYTHON) tests/python/test_python_shim_truth.py
	@$(PYTHON) tests/python/test_medical_cli_truth.py
	@$(PYTHON) tests/python/test_test_inventory.py
	@$(PYTHON) tools/compliance/test_inventory.py --check
```

- [ ] **Step 6: Verify** — `make test-doc-truth` → every test file `OK`, `OK: 44 controls …`, `OK: doc truth (…)`, `OK: docs/compliance/COMPLIANCE_TEST_PLAN.md execution status matches the test inventory.`

- [ ] **Step 7: Commit**

```bash
git add tools/compliance/test_inventory.py tests/python/test_test_inventory.py docs/compliance/COMPLIANCE_TEST_PLAN.md docs/compliance/UCF_CONTROLS.yaml AGENTS.md docs/CODE_REVIEW_REPORT.md tools/docs/doc_truth.py .github/workflows/ci.yml Makefile
git commit -m "docs(test-plan): execution status generated from the real inventory

docs/compliance/COMPLIANCE_TEST_PLAN.md reported 125/125 passes via cargo test --lib (no
lib target) for tests that mostly do not exist. The plan is now marked
NOT EXECUTED and a generated table states, per case, whether the named
test exists, is compiled and runs in CI; pass claims fail the gate.

Refs: testing-ci-release-05, testing-ci-release-21

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 19: One firmware version identity and a CHANGELOG; enable `version`

**Files:**
- Modify: `Cargo.toml:3` (and the `nexusai` entry of `Cargo.lock`, lines 440-441, updated by cargo)
- Modify: `branding.yaml` (lines 15-16, 100-101)
- Modify: `build.rs` (after line 170; format! arguments at lines 258 and 270)
- Create: `CHANGELOG.md`
- Modify: `docs/development/releases.md` (lines 7-8; new section), `tools/docs/doc_truth.py`

**Interfaces:** Produces the `{cargo_version}` placeholder contract for `branding.yaml` (`version`, `firmware_version`). `kernel::branding::VERSION` and `FIRMWARE_VERSION` keep their names and types (`&str`); `mgmt_api.rs:227` keeps `env!("CARGO_PKG_VERSION")`. The OpenAPI `info.version` stays the API-contract version (documented as a separate identity).

- [ ] **Step 1: Failing check** — `python3 tools/docs/doc_truth.py --check --only version` → three errors (`CHANGELOG.md missing`, two `{cargo_version}` placeholder errors).

- [ ] **Step 2: Version source** — `Cargo.toml:3` `version = "0.1.0"` → `version = "0.7.0"` (Open decision 2). `branding.yaml`: replace line 15-16 (`# Version string appended to server headers and about screens.` / `version: "1.0"`) with

```yaml
# Version string appended to server headers and about screens.
# `{cargo_version}` is replaced by build.rs with Cargo.toml's package version,
# the single firmware version identity (2026-09-29, testing-ci-release-19 /
# documentation-dx-06; IEC 62304 §8.1.2 configuration identification).
version: "{cargo_version}"
```

and line 101 `firmware_version: "DigiCyst-1.0.0-medical"` → `firmware_version: "DigiCyst-{cargo_version}-medical"`.

- [ ] **Step 3: build.rs** — insert after the `let fs_key_seed_path = …;` statement (line 170):

```rust
    // Single version identity (2026-09-29, TRUTH workstream; IEC 62304
    // §8.1.2). branding.yaml carries `{cargo_version}` placeholders so the
    // firmware version printed at boot and served over gRPC/OTA cannot drift
    // from Cargo.toml, which mgmt_api reports via CARGO_PKG_VERSION. Before
    // this one artefact carried 0.1.0, v0.6.1, "1.0" and
    // "DigiCyst-1.0.0-medical" at the same time.
    let cargo_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let version = b.version.replace("{cargo_version}", &cargo_version);
    let firmware_version = b.firmware_version.replace("{cargo_version}", &cargo_version);
```

and in the `format!` argument list change `version = b.version,` → `version = version,` and `firmware_version = b.firmware_version,` → `firmware_version = firmware_version,`.

- [ ] **Step 4: CHANGELOG.md** — create:

```text
# Changelog

All notable changes to NexusAI OS. The version is `Cargo.toml`'s `version`;
build.rs stamps it into the firmware version printed at boot, served over
gRPC and used in OTA metadata. Format: Keep a Changelog 1.1.0
(https://keepachangelog.com/en/1.1.0/). IEC 62304 §8.3 configuration-status
accounting: every release tag has a section here.

## [0.7.0] — Unreleased

Everything after `v0.6.1-api-docs` (1,286 commits as of 2026-09-29; see
`git log v0.6.1-api-docs..HEAD`). Highlights: Orange Pi 5B bring-up (EL3
skeleton → TF-A BL31 → kernel, DWMMC microSD at SDR104, GMAC Ethernet,
HDMI-TX via VOP2, UVC capture, RKNPU INT8 LLM decode); EFS2 filesystem;
medical listeners (FHIR / MLLP / DICOM / 11073 over mTLS); OTA doorbell
(virtio); the 2026-09-29 compliance and documentation truth pass.
Not production-ready — see docs/PRODUCTION_READINESS.md.

## [0.6.1] — 2026-05-07
- Human-readable and machine-readable management API docs (tag `v0.6.1-api-docs`).

## [0.6.0] — 2026-05-07
- REST + GraphQL management surface (tag `v0.6.0-mgmt-api`).

## [0.5.0] — 2026-05-07
- Board deployment (tag `v0.5.0-board-deployment`).

## [0.4.0] — 2026-05-07
- Hardware-target scaffolding (tag `v0.4.0-hardware-targets`).

## [0.3.0] — 2026-05-07
- Integration and hardening (tag `v0.3.0-integration-hardening`).

## [0.2.0] — 2026-05-07
- SP-2/3/4 readiness milestone (tag `v0.2.0-sp234-readiness`).

## [0.1.0] — 2026-05-06
- SP-0 foundational SDLC controls (tag `v0.1.0-sp0-foundation`).
```

- [ ] **Step 5: releases.md** — step 2 (lines 7-8) → `2. Bump \`version\` in \`Cargo.toml\` — the single firmware version source; build.rs substitutes it into branding \`VERSION\` / \`FIRMWARE_VERSION\` and mgmt_api reports it — and add a \`## [x.y.z] — YYYY-MM-DD\` section to \`CHANGELOG.md\`. \`python3 tools/docs/doc_truth.py --check\` (check \`version\`) fails when they disagree.` Append a section:

```text
## Version identities

| Identity | Source | Meaning |
|---|---|---|
| Firmware version | `Cargo.toml` `version` → build.rs → `branding::VERSION` / `FIRMWARE_VERSION` | The software release; printed at boot, served over gRPC, reported by `/api/v1/status` |
| API contract version | `docs/api/openapi.yaml` `info.version` | Version of the management-API contract, independent of firmware releases |
| Document revisions | each document's own header (for example `PRODUCTION_DEPLOY.md` "Document revision") | Editorial revision of that document only |
```

- [ ] **Step 6: Enable and verify** — `DEFAULT_CHECKS` gains `"version"`; `python3 tools/docs/doc_truth.py --check` → `OK`. Build: `cargo build --target aarch64-unknown-none --no-default-features` → `Finished`; then `grep -h 'pub const VERSION\|pub const FIRMWARE_VERSION' $(ls -td target/aarch64-unknown-none/debug/build/nexusai-*/out | head -1)/branding_generated.rs` →

```text
pub const VERSION: &str = "0.7.0";
pub const FIRMWARE_VERSION: &str = "DigiCyst-0.7.0-medical";
```

  QEMU: `make run-8s 2>&1 | grep -a -m1 "DigiCyst-0.7.0-medical"` → one line (the boot identity block prints `FIRMWARE_VERSION`, `src/main.rs:1863`).

- [ ] **Step 7: Commit**

```bash
git add Cargo.toml Cargo.lock branding.yaml build.rs CHANGELOG.md docs/development/releases.md tools/docs/doc_truth.py
git commit -m "build(version): one firmware version from Cargo.toml; add CHANGELOG

Cargo said 0.1.0, tags v0.6.1, branding 1.0 and DigiCyst-1.0.0-medical.
build.rs now substitutes Cargo's version into branding.yaml placeholders,
CHANGELOG.md back-fills the seven tags, and doc_truth's version check keeps
Cargo.toml and the newest changelog heading in step.

Refs: testing-ci-release-19, documentation-dx-06

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 20: Docs index and tracked stray files (owner-gated deletion)

**Files:**
- Create: `docs/README.md`
- Delete (after owner approval): unreferenced tracked root-level stray files (52 of the 66 matches on 2026-09-29; the 14 referenced by `Makefile`/`scripts`/`tools`/`.github`, including every `test_*.expect` that a Make target drives, stay)

**Interfaces:** none. `docs/superpowers/` stays in the tree as internal planning material, excluded from the doc gates (`EXCLUDED_DOC_PREFIXES`) — Open decision 5.

- [ ] **Step 1: Create `docs/README.md`**

```text
# NexusAI OS documentation index

Start with the operator handbook ([../HANDBOOK.md](../HANDBOOK.md)) and the
release gate ([PRODUCTION_READINESS.md](PRODUCTION_READINESS.md)). Security
posture and known limitations: [../SECURITY.md](../SECURITY.md).

| Area | Where |
|---|---|
| Architecture (LLM runtime, PCI, CPU features, display, flashing) | [architecture/](architecture/) |
| Deployment (A/B layout, verified boot, flashing) | [deployment/](deployment/) |
| Development (app development, branching, releases) | [development/](development/) |
| Management API (OpenAPI, GraphQL, gRPC protos) | [api/](api/) and [MGMT_CHANNELS.md](MGMT_CHANNELS.md) |
| Device-side Python API | [python_api/README.md](python_api/README.md) |
| On-device handbook topics (compiled into the image) | [ondevice_handbook/](ondevice_handbook/) |
| Agent system-prompt resources (staged onto the device) | [agent-resources/](agent-resources/) |
| Compliance program (UCF is the source of truth) | [compliance/UCF.md](compliance/UCF.md) |
| Security tooling and gates | [security/](security/) |
| Design RFCs | [rfcs/](rfcs/) |
| NPU notes | [npu/](npu/) |

Internal material that is not operator documentation and is excluded from
the documentation gates: `superpowers/` (implementation plans and specs)
and `OS_GAP_REVIEW_2026-09-29.md` (the gap review these plans remediate).

Documentation is checked in CI by `tools/docs/doc_truth.py` (claims, make
targets, links, API paths, FFI names, SIEM schema, version) and
`tools/compliance/ucf_export.py --check` (compliance corpus).
```

  Run: `python3 tools/docs/doc_truth.py --check --only links` → `OK` (every link above resolves; verify `ls docs/npu docs/security docs/rfcs` first — drop a row whose directory is absent).

- [ ] **Step 2: List deletion candidates (no deletion yet)**

```bash
git ls-files | grep -E '^(fix[^/]*\.py|fix\.patch|patch_[^/]*\.py|test_[^/]*\.expect|next-steps\.md|azure\.yaml|agent-chat\.py|analyze_crash\.py|Screenshot[^/]*)$' \
  | while read -r f; do b=$(basename "$f"); grep -rqF "$b" Makefile scripts tools .github || echo "$f"; done > "${TMPDIR:-/tmp}/truth-stray-files.txt"
wc -l < "${TMPDIR:-/tmp}/truth-stray-files.txt"
```

Expected: `52`. Show the list to the owner (Open decision 6).

- [ ] **Step 3: After explicit owner approval only** — `xargs git rm -- < "${TMPDIR:-/tmp}/truth-stray-files.txt"`; then `make test-doc-truth` → all `OK` (no gate references these files).

- [ ] **Step 4: Commit**

```bash
git add docs/README.md
git commit -m "docs: add a documentation index; remove unreferenced root stray scripts

Adds docs/README.md (no index existed) and, with owner approval, removes
tracked one-off fix/patch scripts and boilerplate that no Makefile target,
script, tool or workflow references.

Refs: documentation-dx-20

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

(If the owner declines Step 3, commit only `docs/README.md` with the first paragraph of the message.)

---

## Board verification batch

This plan needs **no dedicated flash**. Piggy-back on the next Orange Pi 5B image the owner flashes, built from a tree that contains Tasks 8, 10, 12, 16 and 19 (for example `make image-orangepi-5b-llm` then `make flash-orangepi-5b-llm DEVICE=/dev/diskN`, the existing 5B recipe). Serial console per the owner's usual picocom setup. Each check confirms that a sentence this plan wrote is true on silicon; a failing check means a doc sentence must change, not the code.

| # | Console command / observation | Expected | If it fails |
|---|---|---|---|
| B1 | Boot banner identity block | a line `DigiCyst-0.7.0-medical` followed by `build <commit>` | Stale build or build.rs substitution missing — rebuild; Task 19 not in the image |
| B2 | `handbook search claude` | no result line contains `.claude` or `/Users/` | Image predates Task 8 — rebuild |
| B3 | `python -c import json` | `ImportError: no module named 'json'` | json is compiled in after all → revert the Task 12 stdlib sentence and tell PYGUI |
| B4 | `python -c import cloud; cloud.mount_s3("b", "b", "r", "k", "s")` | `NotImplementedError: cloud: not available from Python on this image; …` | Image predates Task 12 |
| B5 | `net status`, then `ping <gateway IP printed by net status>` | DHCP lease shown; `ping` gets **no** reply (outbound needs the 10.0.2.2 MAC) | A reply means outbound works on this LAN → correct the SECURITY.md, README, AGENTS and HANDBOOK sentences from Tasks 8-10 and tell NET |
| B6 | Look at the HDMI monitor during boot | native HDMI console at 1080p60 | Revert the "in use on the 5B" wording in the hdptx / vop2 banners (Task 16) to UNVERIFIED |
| B7 | `llm quant int4` | `experimental command hidden in safe mode; INT8 is the supported standard` (or equivalent refusal) | INT4 selectable → correct llm-runtime.md and HANDBOOK §8.1c |

B3, B4 and B1 are also covered in QEMU (`make test-python-shim-truth`, `make run-8s`); the board run only confirms the shipped image. The medical strings (Task 13) are not in any 5B image today (`medical-device` is in no board bundle) and are verified by `tests/python/test_medical_cli_truth.py` and `cargo check --features medical-device` instead.

## Handoffs and out of scope

- **FAULT** — when the watchdog, persisted reset reason and working `reboot` land: add a UCF control for fault response (id chosen by FAULT), flip RISK_FILE_14971 H-03 measures 2 and 3 to implemented with evidence, re-evaluate H-03 residual, update SECURITY.md/PRODUCTION_READINESS blocker 8, and run `ucf_export.py --emit`.
- **TIME** — owns a TIME control in the UCF; update AC-002/AC-005/LOG-001 notes when C-TIME is consumed; remove the "event counter" sentences from HANDBOOK §6/audit sections and SIEM §2.1 (and their `STALE_CLAIMS`/`REQUIRED_CLAIMS` rows) in the same commit.
- **NET / NETSTK** — when routing lands, rewrite the outbound-networking sentences in SECURITY.md, README, AGENTS.md and HANDBOOK (B5 will then pass with a reply) and close PRODUCTION_READINESS blocker 10.
- **SVC** — closes blocker 9; update SECURITY.md Known Limitations rows "Half-open TCP slots" and "Listeners paused".
- **KEYS / ENT** — correct `docs/compliance/CRYPTO_MODULE_STATEMENT.md` (FEAT_RNG as primary source), restore RNG-001/RNG-002/CR-007 to implemented when true; add key-export / key-rotation AuditActions so SIEM CRYPTO-001/002 can be re-activated.
- **EFS2** — after per-extent authenticated encryption: update DP-001, CR-001, SECURITY.md FS section, THREAT_MODEL AS-5 rows, RISK_FILE H-02/H-14, and drop the corresponding `REQUIRED`/`STALE` rows.
- **AUDIT** — wire `mgmt_api::init()` (the `openapi` check then forces `x-nexusai-served: true` and banner removal), back the status fields with real state (audit-logging-observability-14 code half), add `audit verify|export` and a host verifier (audit-logging-observability-12 code half), move LOG-003 back to implemented, and revisit SIEM §2.2 if structured logging is built.
- **CI** — deliver C-AUDITSHIM and a test asserting emitted audit entries, then set LOG-001 `automation_status: automated`; pin the toolchain in the `ucf-drift` / `doc-truth` jobs this plan added; run `make test-python-shim-truth` and `make test-medical-e2e` in the Linux QEMU job; SDLC-006 note update once more modules are mounted.
- **OTA** — update `docs/deployment/AB_PARTITION_LAYOUT.md` "Kernel side" paragraph, the ota.rs header, SECURITY.md "OTA is virtio-only" row and blocker 12 when BCB I/O reaches the SD card.
- **SUPPLY** — SOUP-001 and SDLC-003 back to implemented once non-Rust SOUP and board-image SBOMs exist; update VERIFIED_BOOT_PER_BOARD 5B section when an image enables `verified-boot`.
- **AGENT / PYGUI** — when HITL / step-up primitives exist, extend `docs/agent-resources/policy.md` (and its `REQUIRED_CLAIMS` row); when json/math/struct are compiled in or the five shims are embedded, update the python docs and the `STALE_CLAIMS` rows; fix `wlan.py`'s call to the nonexistent `_wlan.mode`; decide the gated bridge for pip/cloud.
- **MED** — the CapabilityStatement, AA-then-drop and port choice (11112 vs 2762); keep `test_medical_cli_truth.py` in step with new capability.
- **COMPLY** — evaluate hazards H-09 … H-15, full READINESS_ASSESSMENT re-baseline, CONFIG_MGMT_PLAN.md, an incident-response UCF control (replacing the "no UCF control yet" wording for R-012), SRS/traceability (consumes `test_inventory.py`), anomaly-log back-fill, and the fuller hazard analysis for the agent control plane.
- **BOARD** — per-board support matrix replacing the README maturity tags for non-5B boards; demote or delete the non-5B VERIFIED_BOOT sections.
- **CONSOLE** — the HANDBOOK mental-model exception sentence and SECURITY.md UART row once console authentication exists; AC-001 back to implemented.
- Deferred here: a general "every backticked console verb resolves to a dispatched command" gate (APPX documentation-dx-v04 next step). The top-level command set can be extracted from `cli.rs` (`name == b"…"`, 114 names), but prose docs mix host-shell and console commands too freely for a low-false-positive gate; revisit once CONSOLE restructures the CLI help tables.

## Open decisions for the owner

1. **In-flight staged work.** Ten files this plan edits carry someone else's staged changes (Task 0). Recommendation: commit or land that work first, then run this plan on branch `truth/2026-09-29-compliance-doc-truth`; do not execute in a stale worktree.
2. **Firmware version number.** Recommendation: `0.7.0` (next after the last tag `v0.6.1-api-docs`, honest about pre-1.0 maturity); `1.0.0` would contradict "not production-ready".
3. **Borderline control statuses.** The truth pass moves SDLC-003, AC-001, KEY-002, CR-007, SOUP-001, SLM-002 and THM-001 to `partial` in addition to the 11 self-contradictory controls. Recommendation: accept all (each has a concrete, cited gap); SDLC-006 and SDLC-007 stay `implemented` with notes because the gate/tooling itself exists.
4. **cloud / pip from Python.** Recommendation: `NotImplementedError` now (Task 12); do not wire them through `_os.run` until AGENT gates that bridge (python-runtime-gui-07).
5. **`docs/superpowers/` placement.** Recommendation: keep it in the tree, labelled internal in `docs/README.md` and excluded from the doc gates; moving it would break every workstream plan link.
6. **Stray root files.** Recommendation: delete the 52 unreferenced files listed by Task 20 Step 2; keep the 14 referenced ones (the `test_*.expect` files are driven by Make targets despite the gap review calling them stray).
7. **DICOM port.** Recommendation: correct the label (Task 13) and leave 11112; whether to move to IANA `dicom-tls` 2762 is MED's interoperability call.
8. **Non-5B verified-boot sections.** Recommendation: keep them, clearly marked "not in the lab", until BOARD demotes those bundles; then delete.
9. **Commit the gap review.** Recommendation: commit `docs/OS_GAP_REVIEW_2026-09-29.md` (it is the spec for all 24 plans); PRODUCTION_READINESS can then link it instead of quoting the path.

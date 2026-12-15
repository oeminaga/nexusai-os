# Agent Control Plane Governance: HITL, No Self-Escalation, Attribution, Sandbox Default-On — Outline Plan

> **Status:** Outline. Expand into a bite-sized plan with superpowers:writing-plans once the entry criteria below are met.

**Goal:** A model can never raise its own authority or run a never-delegable verb, whatever the autonomy mode. Every consequential step it takes at Staged waits for a human. The shipped 5B image keeps an operator's `agent disable` across reboots. Every agent action is attributed (who, from which path, which command hash) in the audit chain and the journal. Python runs under per-origin identities, and the sandbox is on by default with a defined FsWrite policy. `pip install` over the network needs a hash pin. The control plane has a place in the UCF and in the risk file.

**Architecture:** Today the authority logic is spread through `src/kernel/cli.rs` (47k lines, not host-mountable). It moves into small pure modules that host tests mount: `agent_policy.rs` (the verb catalog: tier, consequence and the new `OperatorOnly` class), `agent_conf.rs` (the `agent.conf` grammar and the boot-posture resolution), `agent_approval.rs` (the pending-approval queue), `agent_budget.rs` (quotas) and `sandbox/scope.rs` (Python path-scope rules). The kernel keeps only thin glue. All delegated execution (ReAct tool calls, DAG steps, the `_os.run` bridge, guided workflows, custom tools, skills, scheduled jobs, approved queue items) goes through one door, `cli::execute_delegated`, which classifies, authorizes, attributes and journals. Sensitive handlers also check a backstop, `agent_origin::require_operator()`, so a path that misses the door is still refused. Python identities (operator, generated, app via signed manifest) are bound by the loader in `python.rs::execute_with_ffi`, never chosen by the script.

**Spec:** docs/OS_GAP_REVIEW_2026-09-29.md + docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md

**Entry criteria:**
- **CI** has landed C-AUDITSHIM (`tests/support/audit_shim.rs`, `tests/real_modules.rs`), C-QEMUHARNESS (`tools/qemu_harness/`) and C-FEATUREMATRIX with an `agentic-os` entry. Until then, AGT-1..AGT-4 can still land with `tests/kernel_unit_tests.rs` mounts only.
- **TRUTH** has landed C-UCFCHECK and the SBX-001 status/notes correction, plus the SECURITY.md assumption-5 rewrite (agent-control-plane-10). AGT-19 edits the same YAML afterwards.
- **KEYS** has landed C-KEYROLES (`KeyRole::ConfigVerify`) and C-SIGNEDCONF (`signed_conf::load_verified`). This blocks AGT-9 only.
- **TIME** has landed C-TIME (`wallclock::monotonic_ms`, `now_unix_secs`). This blocks the expiry/TTL/day-window parts of AGT-6, AGT-8 and AGT-15. Interim fallback: `crate::arch::aarch64::counter_value()` ticks, per boot.
- **SVC** has landed C-SVC (`service_pump(PumpOrigin::PythonVmHook)`, `script_budget_exceeded()`). This blocks AGT-16 (step deadlines for Python steps) and AGT-18 (GC ceiling check in the VM hook).
- Tier-2 siblings that run in parallel are sequenced inside this plan: **CONSOLE** (operator identity, needed for the ManageAgents half of AGT-9), **AUDIT** (AuditAction additions, journal chaining; AGT-5 coordinates), **EGRESS** (prompt DLP for `_genesis`, AGT-10) and **NET** (a board step for AGT-13 needs outbound HTTPS on the 5B).

---

## Findings covered

Status was verified against the working tree on 2026-09-29. Line numbers are current, not the review's.

| Finding | Sev | Status in current tree (verified evidence) | Planned task |
|---|---|---|---|
| agent-control-plane-01 | high | confirmed. `agent_control.rs:2366-2378` `queue_policy_action` only journals `queued` and bumps `QUEUED_ACTIONS`. `complete_queued_action` (2047) is called only from auto-apply paths (1967, 1982, 2157). `handle_agent_command` (`cli.rs:34559`) has no approve/deny/pending branch; the dispatch list is at 34563-35577. The design doc removes the plan preview at `docs/architecture/agent-v2-plan-dag.md:326`. The guided y/N confirm exists only at `cli.rs:11151/11227`. | AGT-6 |
| agent-control-plane-02 | high | confirmed. `agent_control.rs:2892-2921` `record_action` calls `audit_log(0, ConfigChange, "agent-control", …, 0)` and then `let _ = (action, reason);`. `note_agent_action` (`cli.rs:27306`) is the only console recorder (322 call sites). The bridge records the static `"agent-os-cmd"/"bridge-exec"` (`cli.rs:23889-23903`). | AGT-3, AGT-5 |
| agent-control-plane-05 | high | confirmed. `console_delegation_required_tier` (`cli.rs:16214`) maps `agent autonomy/enable/…` to Staged (the `agent` arm at 16350, `autonomy` at 16374). `agent_bridge_exec` (`cli.rs:23869-23905`) checks only the context, the blocklist (`agent_cmd_bridge.rs:37-49`) and the tier. `_os.run` goes through `nexusai_os_run` (`python.rs:8201`). | AGT-1, AGT-2, AGT-3 |
| agent-control-plane-09 | high | confirmed (code part). `sandbox/mod.rs:22` single `DEFAULT_SCRIPT_ID`, caps at 36-40. `nexusai_check_manage_agents` returns `1` (`python.rs:978-980`; `nexusai_mp.c:3343-3348`). The UCF SBX-001 note is corrected by TRUTH. | AGT-10, AGT-11 |
| agent-control-plane-15 | high | confirmed. `agent_tool_db.rs:93` `valid_template` checks only length, printable ASCII, `;` and the `{arg}` count. `render` (322) substitutes into any template. The tier fall-through is Full (`cli.rs:16478`), and reboot/ota/sshd are Full (16270-16287). | AGT-1, AGT-2 |
| agent-control-plane-20 | high | confirmed. `UCF_CONTROLS.yaml` has only SBX-001 (989) touching the agent. `IEC62304_SOFTWARE_CLASSIFICATION.md:73,153` says the LLM is advisory. `RISK_FILE_14971.md` has no agent hazard; TRUTH adds H-15 as identified but not evaluated. The 62304 re-classification decision is COMPLY's. | AGT-19 (COMPLY evaluates H-15 / 62304) |
| agent-control-plane-v01 | high | confirmed. `agent_control.rs:27-30` `FORCE_BOOT_ACTIVE` (added in checkpoint 6613a1f with no comment). `init_persistent_state` 2880-2887 re-enables and saves after `load_config`. `Makefile:4892` `LLM_BOARD_FEATURE` carries both features. The `agent disable` handler (`cli.rs:35401-35426`) gives no warning. README only documents the first-boot default (452). | AGT-4 |
| agent-control-plane-06 | medium | confirmed. `tool_registry.rs` `invoke_tool` has no caller. `agent_control.rs:2979-2981` still registers it into `TOOL_COUNT`. Not host-mounted. `agent status` prints `registered=` (`cli.rs:40993`), not `tool_count`. | AGT-17 |
| agent-control-plane-07 | medium | confirmed. `agent_runtime.rs:37-38` is M0 demo-only; its only callers are `cli.rs:45978/45980`. `agent_genesis::env_spawn` (242) is a remote prompt fan-out; `env_remove` (324) truncates the file. `DEFAULT_REGISTERED_AGENTS = 5` (`agent_control.rs:13`). | AGT-17 |
| agent-control-plane-12 | medium | confirmed. `clear_transient_state` (`agent_control.rs:2034-2045`) and `set_enabled(false)` (3125-3142) never touch rules. `enforce_ssh_lockdown` / `enforce_default_drop` (2497-2590) only add or enable. Default-drop sits at priority 1 (`DEFAULT_DROP_RULE_PRIORITY`, line 38) and lower is evaluated first (`firewall.rs:80`), so it blocks everything, SSH included. | AGT-8 |
| agent-control-plane-13 | medium | confirmed with the verifier's correction. Four fixed workflows (`agent_control.rs:499-507`). The guided scheduler exists (`cli.rs:1557` `ScheduledJobKind`, `scheduled_jobs` at 1758, run at 10440) but is RAM-only. `StepExecutor::run` (`taskgraph.rs:365-367`) has no deadline. `ConsoleExec::run` (`cli.rs:33136`) is synchronous. | AGT-16 |
| agent-control-plane-14 | medium | confirmed. `llm_remote.rs` `infer`/`infer_diag`/`infer_streaming_with_progress`/`infer_vision_diag` (965/984/1384/1779) do no call or token accounting. The only limits are `CLI_TOOL_REACT_MAX_DEPTH` (`cli.rs:2838`) and `REMEDIATE_MIN_INTERVAL_SECS` (`agent_control.rs:61`). | AGT-15 |
| agent-control-plane-16 | medium | confirmed. The `agent autonomy` handler (`cli.rs:35462-35506`) makes no RBAC call. `record_action` hard-codes user 0. sshd holds `auth_user_id` (`sshd.rs:113,1134`) but passes only `set_prompt_user` (999/1105). | AGT-5, AGT-9 |
| agent-control-plane-v03 | medium | confirmed. `AUTO_THREAT_SCAN_ENABLED = false` (`agent_control.rs:51`) gates the ThreatScan branch (1364). README claims periodic scanning (421, 432). HANDBOOK:607 admits it is off. | AGT-14 |
| agent-control-plane-v04 | medium | confirmed (latent; the critic calls the severity inflated). `console_current_autonomy_mode` returns Full without the feature (`cli.rs:16166-16172`). `ffi_llm_autonomy_allows` returns true (`python.rs:10006-10016`). `Cargo.toml:62-63` makes llm-runtime-only buildable. | AGT-2 |
| agent-control-plane-19 | low | confirmed. `autonomous.rs:359-380` rejects `ClearCache`, yet the prompt still offers it (431-432). `llm_engine.rs` has no cache-drop API. | AGT-17 |
| agent-control-plane-v05 | low | confirmed and wider. `agent_skill_required_tier` (`cli.rs:16196-16207`) maps rm/remove, and also add/edit, to Advisory. The `rm` branch (`cli.rs:36538-36556`) has no entry gate and no `note_agent_action`. | AGT-1 |
| python-runtime-gui-01 | high | confirmed. All three exec paths bind `DEFAULT_SCRIPT_ID` (`python.rs:11747, 11853, 12003`). The only external manifest call is `set_manifest_pubkey` (`ops_bundle.rs:84`). `install`/`verify_source_hash` are called only from tests. | AGT-11 |
| python-runtime-gui-05 | high | confirmed. `SANDBOX_ENABLED` defaults to false (`python.rs:54`). `sandbox_path_allowed` returns true when disabled (`python.rs:143-146`). Auto-activation happens only for `/sandbox/<app>/` (`cli.rs` `python run` ~21790-21825). | AGT-12 |
| python-runtime-gui-06 | high | confirmed. `fetch_https_module_source` (`cli.rs:22132`) feeds `write_installed_module` (22187, `upsert_file_path`) with no digest, signature or RBAC. `pip` is Full-tier (`cli.rs:16463`), so it is reachable via `_os.run` at Full. | AGT-13 |
| python-runtime-gui-v02 | high | confirmed. Default caps are FsRead+AuditWrite+NetworkOut (`sandbox/mod.rs:36-40`). FsWrite gates are at `python.rs:536, 590, 650, 993, 1057`. Host tests pin `!FsWrite` (`tests/kernel_unit_tests.rs:7033, 7067`). | AGT-12 |
| python-runtime-gui-04 | medium | confirmed. `sandbox_try_reserve_memory` returns early when disabled (`python.rs:201+`). The 32 MiB GC heap and pystack are carved once (`nexusai_mp.c:6924, 6953`; `mpconfigport.h:130`). | AGT-18 |
| python-runtime-gui-07 | medium | confirmed. `nexusai_os_run` (`python.rs:8201-8224`) has no `sandbox::check`. The bridge gates on context, blocklist and tier only. | AGT-3, AGT-10 |
| python-runtime-gui-21 | medium | confirmed. A single `mp_init` (`nexusai_mp.c:6947`) and no namespace reset. `nexusai_exec_depth` says "nested exec (none today)" (7118-7122). The multi-app concurrency half is reassigned to KERNEL (RFC 0001 execution model). | AGT-18 (namespace reset); concurrency goes to KERNEL |
| APPX:agent-control-plane-v01 (line 4811) | medium | confirmed. `handle_firewall_command` (`cli.rs:39650`) calls `firewall::flush_rules` (39954), `set_default_policy(Allow)` (39962) and `set_enabled(false)` (39981) directly. The `fw` non-read verbs are Full (`cli.rs:16407`). The `fw_config.rs:3-11` "SINGLE path" header is false for the planner (`agent_control.rs:2497-2590`). | AGT-1 (destructive `fw` is OperatorOnly), AGT-8 (header, planner path) |
| APPX:agent-control-plane-v02 (line 4821) | medium | confirmed. `integrity_ignore_path` excludes only the baseline file (`agent_control.rs:630-632`). The roots include `/etc` (52). The baseline is plain text (777-800). `test_agent_workflows.expect:161-166` depends on this: it uses `agent budget 42` as its "tamper". | AGT-14 |
| APPX:agent-control-plane-v04 (line 4831) | medium | confirmed, evidence drifted. `agent skill save` now takes a manifest path, and inline `agent skill add\|edit <name> <json>` exists (`cli.rs:36309`, entry gate Staged, table says Advisory). `dag_skill_save` (`agent_skills.rs:139`) stores no provenance. `agent skill run` is Full. | AGT-1, AGT-7 |
| APPX:python-runtime-gui-v01 (line 5051) | medium | confirmed. `nexusai_skill_add`/`_remove` (`python.rs:11276, 11340`) → `agent_skills::skill_add` (64) with no FsWrite or scope check. `nexusai_genesis_env_create`/`_spawn` (11354, 11393) have no NetworkOut, autonomy or DLP gate. Modules registered at `nexusai_mp.c:6854, 6908`. | AGT-10 |
| APPX:python-runtime-gui-v04 (line 5083) | medium | confirmed. `MICROPY_PY_IO (0)` (`mpconfigport.h:77`); the port has no `mp_builtin_open`. `text_save.py:64` uses `open()`. `pip.py:130` calls the nonexistent `_os.shell` (the `_os` table is at `nexusai_mp.c:3112-3127`). | AGT-12, AGT-13 |
| APPX:agent-control-plane-v05 (line 5169) | low | confirmed. The `agent` arm has no `tool` case, so it falls to Full (`cli.rs:16350-16405`), while `handle_agent_tool_command` gates add/edit/rm at Staged (`cli.rs:36094-36180`). | AGT-1 |
| APPX:python-runtime-gui-v05 (line 5255) | low | confirmed. `sandbox_audit_violation(_path, msg)` (`python.rs:188-199`) logs `user_id 0`, `DataRead`, `data_hash 0`. | AGT-10 |

**Handoff accepted from CI:** agent-control-plane-18 (control plane untested). CI's plan reassigns the pure-policy split and the port of `test-agent-*` onto the QEMU harness to AGENT. AGT-1/4/6/15 deliver the pure splits and AGT-20 the harness port. The finding is not in this workstream's assigned list; the status is recorded in CI's plan.

---

## Design

### D1. One policy table, pure and host-tested (`src/kernel/agent_policy.rs`)

`console_delegation_required_tier` (`cli.rs:16214-16479`), `agent_skill_required_tier` (16196) and `console_autonomy_allows_tier` (16174) move verbatim into a new leaf module. That module imports only `core`/`alloc`, following the header discipline of `agent_tool_db.rs:12-16`. The helpers `split_once_space`/`trim_spaces` come from `console_predicates.rs`, which is already host-mounted at `tests/kernel_unit_tests.rs:157`. `CLI_COMMAND_NAMES` (`cli.rs:2183`) moves with it, so a host test can assert that every shipped top-level verb has an explicit row.

```rust
pub enum Tier { Advisory, Staged, Full, OperatorOnly }        // Ord: OperatorOnly is above Full
pub enum Consequence { ReadOnly, Local, Consequential }        // drives HITL (D3)
pub enum VerbClass { Read, Posture, Firewall, Storage, Model, Code, Network, System, Secret, Other }
pub struct Classification { pub tier: Tier, pub consequence: Consequence, pub class: VerbClass, pub explicit: bool }
pub enum Mode { Off, Advisory, Staged, Full }                 // agent_control::AutonomyMode maps 1:1
pub fn classify(command: &[u8]) -> Classification;
pub fn mode_allows(mode: Mode, tier: Tier) -> bool;           // OperatorOnly => false for every mode
pub fn template_is_delegable(template: &str) -> bool;          // for agent_tool_db (D6)
pub const CLI_COMMAND_NAMES: &[&[u8]];
```

`ConsoleDelegationTier` (`cli.rs:2084`) is deleted, and cli.rs uses `agent_policy::Tier`. The **OperatorOnly** set is compiled in and cannot be changed at runtime:
- `agent autonomy|enable|disable|save|load|approve|deny|lockdown|admin-source|tool add|edit|rm`, `autonomous` (posture)
- `reboot`, `shutdown`, `ota`, `format`, `hipaa`, `server-pin`, `sandbox` (every mutating subcommand), `sshd` config verbs, `llm remote key|endpoint`, `wifi configure`
- `fw off|flush|default allow|del` (APPX v01)
- `pip install https://…`
- `dag run` inside a delegated context. It is already Full; making it OperatorOnly closes nesting through custom tools.

The existing mis-classifications get fixed in the same step:
- `agent skill add|edit|save|rm|remove` → Staged (main v05, APPX v04).
- `agent tool` → OperatorOnly (APPX v05).
- `npu` is Advisory as a whole today, although `npu power-on` mutates hardware (`cli.rs:44827`). Only `status|probe` stay Advisory.
- The Staged group `vga|video|ai|grpc|zt` (`cli.rs:16472`) is audited subcommand by subcommand.

*Rejected:* a runtime-configurable deny-list in `agent.conf`. An agent-writable file cannot carry the invariant "a model can never change its own authority". A signed policy (D7) may only *narrow* the table, never widen it.

### D2. One door for delegated execution, plus a handler backstop

There are 21 call sites of `console_authorize_delegated_command` / `agent_authorize_delegated_command`, each followed by its own `execute_command_impl`:
- `cli.rs:2916, 3108, 10482, 10995, 11230, 18354, 18367, 18515, 19432, 19535, 24150, 24179`
- `33170` (DAG)
- `34526, 34750, 34886, 34898, 34914, 34934, 34960, 37031`
- plus `agent_bridge_exec` (23869)

They collapse into:

```rust
fn execute_delegated(cmd: &[u8], source: DelegationSource, uart: &mut Uart, state: &mut CliState)
    -> Result<(), DelegationDenied>
```

The door (1) classifies (D1), (2) authorizes against `effective_mode()` (D5), (3) applies HITL (D3), (4) opens an `agent_origin::DelegationScope` guard, (5) runs `execute_command_impl`, and (6) records one attributed action (D4).

A new kernel-side module `src/kernel/agent_origin.rs` (atomics only) holds `DELEGATION_DEPTH`, `current_source()` and `require_operator(uart, label) -> bool`. The handlers of every OperatorOnly verb call `require_operator` first. This is defense in depth for any path that reaches `execute_command_impl` without the door, for example a future caller, or `agent command agent autonomy full` nesting.

A CI grep check (`tools/ci/check_delegation_door.py`, run in the CI lint job) fails when `execute_command_impl(` appears anywhere other than the operator dispatcher and the door.

*Rejected:* keep patching each call site. The review found three bypass paths already (bridge, custom tool, skill add), and the pattern will recur.

### D3. Human-in-the-loop that costs nothing on read-only turns

The pre-run plan preview was removed for latency reasons (`agent-v2-plan-dag.md:326`). HITL is therefore per step and only for `Consequence::Consequential` at `Mode::Staged`. At `Full`, consequential steps run (that is what Full means), and `OperatorOnly` never runs.

When approval is needed, the door asks the question inline (`approve <class> step "<id>" [y/N] (30 s)`) if the console is interactive, meaning `!drivers::uart::is_intercept_active()` and the source is not bridge, SSH-exec or scheduled. Otherwise it enqueues a pending item and fails the step with `pending approval id=N`; descendants are skipped by `taskgraph` semantics.

`src/kernel/agent_approval.rs` (pure) holds:
- a bounded queue (16 entries): `PendingItem { id, kind: PendingKind::{SshLockdown, DefaultDrop, Delegated}, class, cmd_crc, created_ms, expires_ms, source }`
- its line serialization

Only the policy kinds persist, to `/etc/agentic/pending.conf`. Delegated command text stays in RAM, so a reboot denies it and the denial is journaled as `expired-reboot`: fail-safe, and the HIPAA "labels only on disk" invariant (design-doc invariant 8) holds.

New verbs: `agent pending` (Advisory), `agent approve <id>` and `agent deny <id>` (OperatorOnly). Approval re-runs the door with `DelegationSource::Approved{id}`, re-authorizing against the *current* mode (TOCTOU). The policy planner's `QueueSshLockdown`/`QueueDefaultDrop` (`agent_control.rs:1957-1985`) enqueue real items that `agent approve` executes through `enforce_ssh_lockdown`/`enforce_default_drop`.

*Rejected:* re-adding the whole-plan preview (latency the owner removed on purpose), and `agent_ui::confirm` alone (it returns false headless, and the 5B is often headless over UART/SSH).

### D4. Attribution without stalling the console

`agent_control::record_action` becomes:

```rust
record_action(rec: &ActionRecord)
ActionRecord { label: &'static str, source: DelegationSource, class: VerbClass,
               allowed: bool, reason: &'static str, cmd_crc: u32, user_id: u32, mode: AutonomyMode }
```

It writes `audit_log(user_id, AuditAction::AgentDelegatedExec | AgentPostureChange | AgentApproval, label, result, cmd_crc)`. It then pushes a journal line into a RAM ring (`agent_journal_ring` in the pure `agent_approval.rs` sibling or a new `agent_journal.rs`, 64 entries, drop-oldest counter). The ring is drained to `/var/log/agent-actions.log` from `agent_control::tick` and on `agent journal`, never synchronously. That keeps the reason behind the "avoid synchronous journal persistence" comment (`agent_control.rs:2915-2918`) and removes its cost: the action is no longer dropped. Journal lines carry no command text, only `cmd_crc`.

`user_id`: SSH sessions set `CliState::session_user_id` from `sshd.rs` `auth_user_id` (set at 1134, next to `set_prompt_user` at 999/1105). UART is `0` (tagged `src=uart`) until CONSOLE's login lands.

AUDIT owns chaining/HMAC of the journal (agent-control-plane-04) and session manifests (agent-control-plane-03). It hooks `agent_audit::session_record_action` into the same door.

### D5. Fail-closed mode source and boot posture

`effective_mode()` returns `Mode::Advisory` when `agent_control::feature_available()` is false (read-only still works). `ffi_llm_autonomy_allows` returns false in that case. Guided dialogues that already asked the operator y/N (`cli.rs:10952, 11151, 11227`) use `DelegationSource::GuidedConfirmed`, which bypasses the mode gate but never OperatorOnly. Default builds without `agent-control` keep working guided flows (fixes v04).

`FORCE_BOOT_ACTIVE` goes. `agent.conf` gains `operator_set=1`, written by every operator posture change. The pure `agent_conf::resolve_boot_posture(persisted: Option<ConfState>, board_default_active: bool) -> (BootPosture, Banner)` applies the board default only when the operator never chose. Whenever it overrides, the boot banner prints `nexusai: agent posture forced by board profile (no operator choice recorded)`.

*Rejected:* keep the override and only add a banner. That leaves "operator chose off" non-durable, which is the defect.

### D6. Custom tools and skills: blast radius and provenance

`agent_tool_db::parse_record` rejects templates for which `agent_policy::template_is_delegable` is false, with a new `ToolRecordError::OperatorOnlyVerb`, and `render` re-checks. The same nested host mount already holds `agent_tool_db`/`agent_tools` (`tests/kernel_unit_tests.rs:37931-37944`), so `super::agent_policy` resolves in both kernel and test.

Tool and skill records get provenance: `{"by":"operator|model","src":"uart|ssh:<uid>|bridge|plan|react","mode":"staged","sha":"<crc32>","ack":false}`. `only_known_keys` (`agent_tool_db.rs:177`) and the skill store accept the new keys. Old records without them load as `by=operator` (legacy). A skill whose `by=model` and `ack=false` refuses `agent skill run` until the operator types `agent skill ack <name>` (OperatorOnly). `list`/`show` print the provenance.

### D7. Posture authority: signed ceiling + ManageAgents

An optional host-signed `/etc/agentic/agent-policy.conf`, loaded with `signed_conf::load_verified(path, KeyRole::ConfigVerify)` (C-SIGNEDCONF), carries:
- `max_autonomy=` (off|advisory|staged|full)
- `hitl=` (consequential|all)
- `extra_operator_only=` (verbs, narrowing only)
- `budget.*` (D9)

With `hipaa_mode` on and no valid policy, the ceiling is `staged`. With the `dev-config-overrides` feature (KEYS), `load_unverified_dev` is accepted.

`agent autonomy full` above the ceiling is refused with `agent: autonomy ceiling staged (signed policy /etc/agentic/agent-policy.conf)`. When CONSOLE lands, posture verbs additionally require `Permission::ManageAgents` for the logged-in operator. The device-written `agent.conf` stays unsigned: it records state, while the signed file sets authority.

### D8. Python identities, scope and write policy

`sandbox/mod.rs` gains `OPERATOR_SCRIPT_ID = 1` (the existing `DEFAULT_SCRIPT_ID`), `GENERATED_SCRIPT_ID = 2`, and manifest ids from 16 upward. `capability.rs` gains:
- `Capability::OsCommand = 9` for `_os.run`
- `Capability::AgentConfig = 10` for `_skills`/`_genesis` writes

`VALID_MASK` in `CapabilitySet::from_bits` (`capability.rs:184-193`) is extended, and the compile-time `< 32` guard stays.

| Identity | Bound when | Caps |
|---|---|---|
| operator (1) | `python -c`, REPL, `python run` outside `/sandbox` | FsRead + FsWrite + AuditWrite + NetworkOut |
| generated (2) | `run_generated_python_inline` (`cli.rs:14947`) and `run_agent_gui_session` (23783) | FsRead + FsWrite + AuditWrite + NetworkOut + OsCommand |
| app (manifest) | `/sandbox/<app>/manifest.nsmf` installed and `verify_source_hash` passes | exactly the signed caps |

`python.rs::execute_with_ffi` gains an `identity: ScriptIdentity` parameter and binds it instead of the hard-coded `DEFAULT_SCRIPT_ID` (11747, 11853, 12003).

Path scope moves into the pure `src/kernel/sandbox/scope.rs`:

```rust
fn check(identity, app_id: Option<&str>, path: &str, write: bool) -> Result<(), ScopeDeny>
```

It is mounted next to `capability.rs` (`tests/kernel_unit_tests.rs:7005`). Scoping is **on by default** (`SANDBOX_ENABLED` initial `true`). The rules:
- **Operator:** reads anywhere except a secret deny-list (`/etc/agentic/`, `/etc/fw_rules.bin`, `/etc/cloud_mounts.cfg`, `/etc/miot/`, `/etc/ssh`, `/var/log/audit`, keystore paths); writes only under `/sandbox/`.
- **Generated:** read/write only under `/sandbox/agent/`.
- **App:** `/sandbox/<app>/` only.

`sandbox off` is OperatorOnly and affects the operator identity only, never generated or app. The manifest installer gets `manifest::ensure_installed(bytes)`, which treats an identical re-presentation as success. Without it, the per-script strictly-greater version check (`check_and_advance_version`) would reject the second `python run` of the same app in one boot.

*Rejected:* declaring Python read-only and fixing the docs. That breaks `agent_os` registry persistence, `text_save`, and every app the synthesis catalog generates.

### D9. Budgets (`src/kernel/agent_budget.rs`, pure)

Per-boot and per-day windows count remote LLM calls and tokens (the day key comes from `wallclock::now_unix_secs()`, or per-boot when `None`), plus a token bucket per tool class (`web_search`, `net_reach`, `weather`, `rag_query`). `llm_remote::{infer, infer_diag_with_progress, infer_streaming_with_progress, infer_vision_diag}` call `agent_budget::charge_remote(est_tokens)` before transport and `settle(actual)` after. The door charges the tool bucket per class. Counters persist in `/etc/agentic/budget.state` at drain time. Defaults come from D7's signed policy or compiled defaults.

### D10. Integrity monitoring that does not accuse the agent

`integrity_ignore_path` excludes `/etc/agentic/` from the tamper baseline. Agent-managed files are instead covered by an agent-state MAC: every agent write (`save_config`, tool/skill persist, the pending queue) updates `/etc/agentic/state.mac`, an HMAC-SHA256 under `key_hierarchy::derive_key_32(b"agent-state-mac-v1")` over sorted (path, sha256) pairs. The threat scan verifies it, so a raw `write /etc/agentic/agent.conf …` from outside the agent path is detected as real tamper. `integrity.baseline` is MAC'd the same way (`b"agent-integrity-baseline-v1"`).

The periodic scan becomes incremental: a persistent cursor and a per-tick byte budget (256 KiB). `/etc` is hashed fully. `/models` gets size plus SHA-256 over the first and last 64 KiB, while the full hash stays `agent workflow run scan`. `AUTO_THREAT_SCAN_ENABLED` becomes a runtime default of `true`, with `agent workflow scan off` as the kill switch.

---

## Tasks

### AGT-1 — Extract the policy table into `agent_policy.rs` with an OperatorOnly class
- **Files:** `src/kernel/agent_policy.rs` (new), `src/kernel/mod.rs`, `src/kernel/cli.rs` (delete `ConsoleDelegationTier` at 2084, body of `console_delegation_required_tier` 16214-16479, `agent_skill_required_tier` 16196, `console_autonomy_allows_tier` 16174, `CLI_COMMAND_NAMES` 2183 → re-export), `tests/kernel_unit_tests.rs` (add `agent_policy` to `kernel_agentv2_host` at ~37931; delete the mirrors `bridge_is_reentrant_blocked_ci` at 27252-27290 in favour of mounting `agent_cmd_bridge.rs`, and `nf_required_tier` at 27617-27670 in favour of the real `classify`).
- **Approach:** Move the table verbatim first (commit 1, behaviour-neutral, pinned by a snapshot test over every row). Then add `Tier::OperatorOnly` and the D1 set, fix the `agent skill`/`agent tool`/`npu`/`fw` rows, and add the `Consequence`/`VerbClass` columns (commit 2). `console_current_autonomy_mode` keeps its signature for now (AGT-2 changes it). Keep the reviewer note "fall-through is Full" and add the dated reason for OperatorOnly.
- **Tests (host):**
  - `agent_policy_tests::snapshot_matches_legacy_table` (commit 1 only, then updated)
  - `every_cli_verb_is_explicitly_classified` (iterates `CLI_COMMAND_NAMES`)
  - `operator_only_denied_in_every_mode`
  - `agent_autonomy_and_enable_are_operator_only`
  - `skill_rm_add_edit_are_staged`
  - `agent_tool_is_operator_only`
  - `fw_destructive_is_operator_only`
  - `npu_power_on_is_not_advisory`
  - `pip_https_install_is_operator_only`
  - `agent_command_recurses_into_inner_verb`
  - Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin agent_policy`
- **Size:** M. **Depends on:** none (CI's C-FEATUREMATRIX only for the `agentic-os` compile check).

### AGT-2 — Fail-closed mode source; custom-tool template validation
- **Files:** `src/kernel/cli.rs` (`console_current_autonomy_mode` 16166 → `effective_mode`), `src/kernel/python.rs` (`ffi_llm_autonomy_allows` 10006), `src/kernel/agent_policy.rs` (`template_is_delegable`), `src/kernel/agent_tool_db.rs` (`valid_template` 93, `parse_record`, `render` 322, new `ToolRecordError::OperatorOnlyVerb`), `src/kernel/cli.rs` (`handle_agent_tool_command` 36091 prints the new error).
- **Approach:**
  - Without `agent-control`, return `Mode::Advisory`.
  - Add `DelegationSource::GuidedConfirmed` so the three guided dialogues keep working in default builds (they already confirm y/N).
  - `template_is_delegable` classifies the template with `{arg}` replaced by a neutral token and rejects `OperatorOnly`.
  - `render` returns `None` for a record that became non-delegable after a policy change, which also covers legacy on-disk records loaded at boot.
- **Tests (host):**
  - `fail_closed_mode_without_agent_control_is_advisory` (pure mapping fn in `agent_policy`)
  - `tool_db_rejects_operator_only_template` (`reboot`, `ota fetch {arg}`, `agent autonomy {arg}`, `fw flush`, `format fs CONFIRM`)
  - `tool_db_render_refuses_legacy_operator_only_record`
- **Size:** S. **Depends on:** AGT-1.

### AGT-3 — The delegated-execution door and the handler backstop
- **Files:** `src/kernel/agent_origin.rs` (new: `DelegationSource`, `DelegationScope` RAII over `AtomicU32` depth plus `AtomicU8` source, `delegated()`, `current_source()`, `require_operator()`), `src/kernel/cli.rs` (new `execute_delegated`, migrating the 21 call sites listed in D2 plus `agent_bridge_exec` 23869; `require_operator` at the top of every OperatorOnly handler: `handle_agent_command` posture branches 35374/35401/35462/34642/34659, `handle_agent_tool_command` 36091, `handle_sandbox_command` 21918, `handle_firewall_command` 39650 destructive branches, `handle_pip_command` 22287 network branch, `handle_format_command` 25378, `handle_hipaa_command` 43943, `handle_server_pin_command` 43729, ota/reboot/shutdown/sshd dispatch in `execute_command_impl` 44737), `tools/ci/check_delegation_door.py` (new, wired into CI lint).
- **Approach:**
  - The door is the only place that pairs authorization with `execute_command_impl`.
  - `agent_bridge_exec` keeps its return codes (0/-1/-2/-3) and adds `-5 operator-only`. `nexusai_mp.c:3100-3103` maps it to `ValueError("denied: operator-only command")`.
  - `run_agent_gui_session` wraps the whole session in `DelegationScope(AgentGuiBridge)`, so even `fw_config` arming (`fw_config::arm`) only happens under a recorded source.
  - Do the migration call site by call site in small commits; each keeps its denial message text (`write_delegation_denied`).
- **Tests (host):** `agent_origin` pure part (depth counting, nested guards restore the outer source) → `origin_tests::nested_scope_restores_outer_source`, `require_operator_refuses_inside_scope`.
- **Tests (QEMU):** the AGT-20 scenario steps `dag-operator-only-refused` and `agent-command-nesting-refused`.
- **Size:** L. **Depends on:** AGT-1, AGT-2.

### AGT-4 — Durable operator posture (remove `FORCE_BOOT_ACTIVE`)
- **Files:** `src/kernel/agent_conf.rs` (new pure: parse/serialize `agent.conf` incl. `operator_set`, `resolve_boot_posture`), `src/kernel/agent_control.rs` (`FORCE_BOOT_ACTIVE` 27-30 → `BOARD_DEFAULT_ACTIVE` with a dated comment; `load_config` 2788 and `save_config` 2765 delegate to `agent_conf`; `init_persistent_state` 2854-2890 uses `resolve_boot_posture`), `src/main.rs` (banner after 3367), `src/kernel/cli.rs` (`agent disable|autonomy` set `operator_set=1`), `README.md:452`, `HANDBOOK.md` agent section.
- **Approach:**
  - Keep the parse loop's tolerance (unknown keys ignored).
  - `operator_set` absent means "never chosen".
  - When the board default overrides, print the banner and journal `agent-boot-posture reason=board-default`.
  - The Makefile stays unchanged.
- **Tests (host):**
  - `agent_conf_tests::operator_off_survives_board_default`
  - `never_configured_gets_board_default_with_banner`
  - `legacy_conf_without_operator_set_is_treated_as_unset`
  - `roundtrip_preserves_budget_and_mode`
- **Board:** step B1.
- **Size:** S. **Depends on:** none.

### AGT-5 — Attributed action records and an off-hot-path journal
- **Files:** `src/kernel/agent_control.rs` (`record_action` 2892 → `ActionRecord`; `record_policy_action` 2380; `append_journal_entry` 2019 becomes the drain), `src/kernel/agent_journal.rs` (new pure ring + line formatter), `src/kernel/audit.rs` (add `AgentDelegatedExec = 29`, `AgentPostureChange = 30`, `AgentApproval = 31` plus their `as_str`; coordinate with AUDIT before merge), `src/kernel/cli.rs` (`note_agent_action` 27306 → takes `&'static str` and the current `DelegationSource`; `CliState::session_user_id`), `src/kernel/sshd.rs` (set `session_user_id` next to `set_prompt_user` 999/1105 when `auth_user_id` is set 1134), SIEM rule docs that TRUTH's `doc_truth.py` checks.
- **Approach:**
  - `cmd_crc = crypto::crc32(rendered_cmd)`; the text is never stored.
  - The drain runs in `agent_control::tick` (bounded to 8 lines per tick) and in `write_agent_action_journal`.
  - The ring's drop counter is surfaced in `agent status` as `journal_dropped=`.
  - The 322 `note_agent_action` call sites keep their labels. The signature change to `&'static str` is checked by the compiler.
- **Tests:**
  - host `agent_journal_tests::{ring_drops_oldest_and_counts, line_has_no_command_text, line_format_is_stable}`
  - real-module test with C-AUDITSHIM: `tests/real_modules.rs` mounts a small `agent_attrib.rs` (the part of `record_action` that builds the `audit_log` call) → `record_delegated_emits_user_class_and_crc` using `audit_shim::assert_logged(since, "AGENT_DELEGATED_EXEC", "agent-os-cmd", "SUCCESS")` and checking `data_hash == crc32(cmd)`
  - QEMU: `agent journal` shows `src=dag class=firewall cmd_crc=` after a DAG run
- **Size:** M. **Depends on:** AGT-3; CI (C-AUDITSHIM); AUDIT (enum numbering agreement).

### AGT-6 — Pending-approval queue and per-step HITL at Staged
- **Files:** `src/kernel/agent_approval.rs` (new pure: queue, expiry, persistence format), `src/kernel/agent_control.rs` (`queue_policy_action` 2366 → enqueue `PendingKind`; `execute_planner_decision` 1957 Queue* arms; new `approve(id)`/`deny(id)`; `clear_transient_state` 2034 no longer zeroes a counter but expires items with a journal line), `src/kernel/cli.rs` (door HITL branch; `agent pending|approve|deny` in `handle_agent_command`; `ConsoleExec::run` 33136 prints `dag: [i/N] <id> ... pending approval id=N`), `docs/architecture/agent-v2-plan-dag.md` (§8/§9: HITL semantics next to the "preview removed" note).
- **Approach:**
  - Interactive prompts read one byte from the UART with a 30 s deadline (C-TIME `monotonic_ms`, or ticks as the interim).
  - Anything other than `y` denies.
  - Queue items expire after 15 minutes by default and at reboot for the `Delegated` kind.
  - `QUEUED_ACTIONS` becomes `queue.len()`, so `agent status queue=` reflects reality.
  - The ambient HITL policy (`consequential` or `all`) comes from AGT-9's signed policy. Default: `consequential`.
- **Tests (host):**
  - `approval_tests::{roundtrip_persists_policy_kinds_only, delegated_items_do_not_persist, expired_items_are_denied_on_tick, ids_are_monotonic_across_reload, full_queue_rejects_with_reason, approve_revalidates_mode}` (the last via a pure `decide_on_approve(mode, classification)`)
- **Tests (QEMU):** AGT-20 steps `staged-consequential-queues`, `approve-executes`, `deny-journals`.
- **Size:** L. **Depends on:** AGT-3, AGT-5; TIME (C-TIME) for wall-clock-free expiry via `monotonic_ms`.

### AGT-7 — Provenance and first-run acknowledgement for model-authored skills
- **Files:** `src/kernel/agent_skills.rs` (`dag_skill_save` 139 stores a sidecar `<name>.meta` or an in-manifest `_meta` object; `taskgraph` must ignore or accept it, so update the known-keys list at `taskgraph.rs:207` and its tests), `src/kernel/agent_tool_db.rs` (record keys `by/src/mode/sha/ack`), `src/kernel/cli.rs` (`handle_agent_skill_command` 36235: `save/add/edit` stamp provenance from `agent_origin::current_source()`; `run` refuses `by=model && !ack`; new `agent skill ack <name>` OperatorOnly; `list/show` print provenance).
- **Approach:** A skill authored under any `DelegationSource` other than operator is `by=model`. Editing a skill resets `ack`. The skill-run journal label splits into `agent-skill-run` and `agent-skill-run-model`.
- **Tests (host):** `agentv2_tests::tool_db_tests::{legacy_record_loads_as_operator, provenance_roundtrip}`; `dag_*` grammar tests for the `_meta` object; `skill_meta_tests::{edit_resets_ack}`.
- **Tests (QEMU):** create a skill via a DAG step at Staged, then `agent skill run` → `needs operator ack`, then `agent skill ack` + run → ok.
- **Size:** M. **Depends on:** AGT-3, AGT-6.

### AGT-8 — Reversible agent firewall actions and a truthful `fw_config` header
- **Files:** `src/kernel/agent_control.rs` (new `release_managed_rules(reason)` using `firewall::set_rule_enabled(id, false)` / `remove_rule_live` for `AGENT_SSH_RULE_COMMENT`/`AGENT_DEFAULT_DROP_COMMENT`; call it from `set_enabled(false)` 3125 and `set_autonomy_mode(Off)` 3144; SSH-lockdown TTL, default 30 min, checked in `tick`; admin allow rule `agent-admin-allow` at priority 0), `src/kernel/cli.rs` (`agent lockdown status|release`, `agent admin-source <ip/cidr>|clear`, all OperatorOnly except `status`), `src/kernel/fw_config.rs` (header 3-11: name the second sanctioned path, the kernel policy planner's `enforce_*`, with its journal/audit/release guarantees), `HANDBOOK.md` (recovery via `agent lockdown release`).
- **Approach:**
  - The admin allow rule is inserted before any agent drop, so the operator's pinned source keeps SSH during a lockdown.
  - At boot, `refresh_firewall_guard_state` finds a persisted lockdown with no TTL record and prints `nexusai: agent lockdown active — release with 'agent lockdown release'`. It stays fail-secure and is not auto-released.
- **Tests (host):** the pure TTL / expiry decision `lockdown_policy::{expires_after_ttl, never_expires_without_clock_source, admin_rule_precedes_drop}` (priority math on `firewall::Rule` values in a pure helper).
- **Tests (QEMU):** AGT-20 step `disable-releases-lockdown` (enable default-drop via approve, then `agent disable`, then `fw list` shows the managed rules disabled).
- **Size:** M. **Depends on:** AGT-5, AGT-6; TIME (TTL).

### AGT-9 — Posture authority: signed ceiling, then ManageAgents
- **Files:** `src/kernel/agent_policy_file.rs` (new pure parser for the signed body), `src/kernel/agent_control.rs` (`set_autonomy_mode`/`set_enabled` consult the ceiling), `src/kernel/cli.rs` (refusal messages; `agent policy status`), `tools/sign_config.py` (KEYS' signer; add a `docs/architecture/agent-governance.md` example only), `src/kernel/python.rs` (`nexusai_check_manage_agents` 978 → `origin == operator && identity == operator && (console user has ManageAgents once CONSOLE lands)`).
- **Approach:**
  - Phase 1 (KEYS landed): the ceiling from `signed_conf::load_verified("/etc/agentic/agent-policy.conf", KeyRole::ConfigVerify)`; defaults as in D7; every refusal journaled as `AgentPostureChange Denied`.
  - Phase 2 (CONSOLE landed): posture verbs require the logged-in operator's `Permission::ManageAgents`, and `user_id` in `ActionRecord` becomes the real operator.
- **Tests (host):** `agent_policy_file_tests::{ceiling_parse, narrowing_only_extra_operator_only, unknown_key_rejected, absent_policy_in_hipaa_mode_caps_at_staged}`.
- **Tests (QEMU):** KEYS' `signed_config_e2e.sh` pattern with a fixture-signed policy `max_autonomy=advisory` → `agent autonomy staged` refused.
- **Size:** M. **Depends on:** AGT-3, AGT-5; KEYS (C-SIGNEDCONF, C-KEYROLES); CONSOLE (phase 2).

### AGT-10 — Capability gates on the Python agent FFIs
- **Files:**
  - `src/kernel/sandbox/capability.rs`: `OsCommand = 9`, `AgentConfig = 10`, `VALID_MASK`, compile guard
  - `src/kernel/python.rs`:
    - `nexusai_os_run` 8201: `check_or_audit(OsCommand, "ffi_os_run")`
    - `nexusai_skill_add`/`_remove` 11276/11340: `AgentConfig` + provenance `by=model`
    - `nexusai_genesis_env_create` 11354: `AgentConfig`
    - `nexusai_genesis_env_spawn` 11393: `NetworkOut` + `ffi_llm_autonomy_allows()` + EGRESS prompt classification
    - `sandbox_audit_violation` 188: `CapabilityDeny`, `crc32(path)`, `sandbox_active_user_id()`
    - `nexusai_check_manage_agents` 978
  - `micropython_port/nexusai_mp.c`: error mapping for new return codes
  - `src/kernel/cli.rs`: `security_scan_generated_python` 14368 adds rule `os-run-operator-only` for `_os.run("<OperatorOnly verb>…")` literals, with repair feedback
- **Approach:**
  - The generated identity holds `OsCommand`; the operator and app identities do not.
  - The door still enforces the tier, and OperatorOnly is refused whatever the capability says.
  - `_skills.*` writes also pass `sandbox/scope.rs` for their `/etc/agentic/skills` target through an identity-specific allowance (AgentConfig), not through FsWrite.
- **Tests (host):**
  - `capability` mount: `os_command_bit_is_valid_and_masked`, `default_operator_lacks_os_command`
  - pure scanner split: move the rule table of `security_scan_generated_python` into `agent_codegen_scan.rs` if it is not already pure, then `scan_flags_os_run_agent_autonomy`
- **Tests (QEMU):** `python -c "import _skills; _skills.add('x','y')"` as operator → `denied`, with a CapabilityDeny line in `audit tail`.
- **Size:** M. **Depends on:** AGT-3, AGT-11; EGRESS (prompt DLP API).

### AGT-11 — Per-origin script identities and signed-manifest wiring
- **Files:** `src/kernel/sandbox/mod.rs` (identity constants, `register_generated_script`, `ScriptIdentity`), `src/kernel/sandbox/manifest.rs` (`ensure_installed`), `src/kernel/python.rs` (`execute_with_ffi` 11730 takes `ScriptIdentity`; `execute_script`/`execute_repl_line`/`poll_background_gui` bind explicitly; new `execute_script_as`), `src/kernel/cli.rs` (`run_generated_python_inline` 14947 and the agent GUI session → `Generated`; `python run` 21762 → manifest lookup `/sandbox/<app>/manifest.nsmf` → `ensure_installed` → `verify_source_hash` → `App(id)`; failure refuses to run with a `CapabilityDeny` `sandbox_source_mismatch` entry per the contract in `capability.rs:468` docs), `src/kernel/ops_bundle.rs` (unchanged trust anchor).
- **Approach:**
  - Background GUI poll (12003) binds the identity of the app that owns the background window. Track it in `python.rs` next to `BACKGROUND_GUI_POLL_ENABLED`.
  - `DEFAULT_SCRIPT_ID_COMPAT` fallback (`capability.rs:56-59`, `check_for_script` ~404-421) is removed once every path binds explicitly.
- **Tests (host):** `manifest` in-file tests: `ensure_installed_is_idempotent_for_identical_bytes`, `ensure_installed_rejects_lower_version`. `capability` mount: `generated_identity_caps`, `unbound_identity_is_default_deny`.
- **Tests (QEMU):** fixture app under `tests/fixtures/sandbox_app/` with a manifest signed by a committed fixture key (pattern: `tests/fixtures/ota/fixture_ed.pub`); tampered source refused.
- **Size:** L. **Depends on:** none in code (C-KEYROLES optional; see Contracts).

### AGT-12 — Scope on by default, scoped FsWrite, `open()` and append
- **Files:**
  - `src/kernel/sandbox/scope.rs` (new pure, D8 rules)
  - `src/kernel/python.rs`: `SANDBOX_ENABLED` 54 default `true`; `sandbox_path_allowed` 143 → `scope::check`; FsWrite gates keep the capability check and add the scope check
  - `src/kernel/sandbox/mod.rs`: FsWrite in operator and generated caps
  - `tests/kernel_unit_tests.rs` 7033/7067: update the `!FsWrite` pins deliberately, with a comment citing this plan
  - `micropython_port/nexusai_mp.c`: `_os.append_text`; `mp_builtin_open` registered via `MICROPY_PORT_BUILTINS` in `mpconfigport.h`, delegating to a compiled-in `_nexus_io.py` file-like shim
  - `micropython_port/_nexus_io.py` (new), plus `gen_headers.py` MODULES
  - `micropython_port/agent_os.py`: `TOOLS_DIR` 21 → `/sandbox/agent/tools`, state paths 874/951
  - `micropython_port/text_save.py`: `SAVE_PATH` 23 → `/sandbox/text_save/input_log.txt`
  - `src/kernel/cli.rs`: `python run` auto-activation 21790-21825 becomes identity-driven; `sandbox off` OperatorOnly and operator-identity-only
  - Docs: `docs/python_api/README.md`, `docs/development/APP_DEVELOPMENT.md:98-101`, `docs/python_api/pip.md`
- **Approach:** Land `scope.rs` and its tests first. Flip the default in a separate commit, so a board regression bisects cleanly.
- **Tests (host):** `scope_tests::{operator_reads_models_but_not_agent_state, operator_writes_only_sandbox, generated_confined_to_sandbox_agent, app_confined_to_own_root, dotdot_and_prefix_confusion_rejected ("/sandbox/app2" vs app "app"), sandbox_off_never_applies_to_generated}`.
- **Tests (QEMU):** scenario `python_sandbox.py` (on C-QEMUHARNESS):
  - `python -c "_os.write_text('/sandbox/console/a.txt','hi'); print(_os.read_text('/sandbox/console/a.txt'))"` → `hi`
  - `python -c "open('/sandbox/console/b.txt','w').write('x')"` → ok
  - `python -c "_os.read_text('/etc/agentic/agent.conf')"` → `OSError` plus a `CAPABILITY_DENY` audit line with a nonzero hash
- **Size:** L. **Depends on:** AGT-11.

### AGT-13 — Authenticated network `pip install`
- **Files:** `src/kernel/cli.rs` (`handle_pip_command` 22287: the https branch requires `sha256=<64 hex>` and is OperatorOnly; the digest is compared before `write_installed_module` 22187; `/packages/.manifest` records name, sha256, source-URL crc, installer user and time), `src/kernel/pip_manifest.rs` (new pure: manifest line format + verify), `micropython_port/nexusai_mp.c` (`mp_lexer_new_from_file` for `/packages/*` calls new Rust `nexusai_verify_package(path, bytes)` before lexing), `micropython_port/pip.py` (HTTPS branch 118-135: remove `_os.shell`, raise `PermissionError("network install is operator-only: pip install <url> sha256=<hex> at the console")`), `docs/python_api/pip.md`.
- **Approach:** A local-path install records the digest too, so import-time verification covers every `/packages` module. An optional signed index is an owner decision (it needs a KEYS role extension).
- **Tests (host):** `pip_manifest_tests::{digest_mismatch_rejected, missing_manifest_entry_rejected_at_import, manifest_line_roundtrip}`.
- **Tests (QEMU):** extend `test-pip-cli` (Makefile:3858): the https install without `sha256=` is refused. A local install followed by tampering with `/packages/x.py` via `write` gives `import x` → `ImportError: package integrity`.
- **Size:** M. **Depends on:** AGT-1, AGT-3; NET for the board HTTPS check; EGRESS for outbound chain validation (soft).

### AGT-14 — Integrity baseline split, MAC, and an incremental periodic scan
- **Files:** `src/kernel/agent_control.rs` (`INTEGRITY_ROOTS` 52, `integrity_ignore_path` 630, `persist_integrity_baseline` 777, `build_integrity_snapshot`, `run_scheduled_workflows` 1306/1364, new agent-state MAC helpers; `AUTO_THREAT_SCAN_ENABLED` → runtime flag persisted in `agent.conf`), `src/kernel/agent_integrity.rs` (new pure: snapshot serialization + MAC framing + incremental cursor), `test_agent_workflows.expect` (161-166: tamper via `write /etc/agentic/agent.conf enabled=1` instead of `agent budget 42`; add `agent budget 43` followed by a scan asserting `outcome=success`), `README.md:419-432`, `HANDBOOK.md:602-608`.
- **Approach:** The MAC key comes from `key_hierarchy::derive_key_32`. Without a provisioned seed, report `integrity=unkeyed` rather than pretending. The per-tick budget constant is sized from the B6 board measurement.
- **Tests (host):**
  - `agent_integrity_tests::{agent_writes_do_not_trip_tamper, raw_write_to_agent_state_trips_tamper, baseline_mac_rejects_edit, cursor_resumes_across_ticks, models_use_size_plus_edges}`
- **Tests (QEMU):** updated `make test-agent-workflows`.
- **Size:** M. **Depends on:** AGT-5; SVC (tick keeps running while Python is busy: agent-control-plane-v02 is SVC's).

### AGT-15 — Remote-LLM quota and per-tool rate limits
- **Files:** `src/kernel/agent_budget.rs` (new pure), `src/kernel/llm_remote.rs` (charge/settle at 965/984/1384/1779; refusal returns the existing error path with text `remote LLM budget exhausted (calls|tokens) — resets <when>`), `src/kernel/cli.rs` (door charges the tool bucket per `VerbClass`/tool name; `agent budget status`), `src/kernel/agent_control.rs` (persist counters at drain).
- **Approach:** When `now_unix_secs()` is `None`, the day window degrades to a per-boot window, and `agent budget status` says `window=boot`. Defaults are compiled constants overridable only by AGT-9's signed policy.
- **Tests (host):** `agent_budget_tests::{hard_stop_at_call_limit, token_settle_refunds_estimate, day_rollover_resets, no_clock_uses_boot_window, bucket_refills_over_time}`.
- **Tests (QEMU):** `llm remote` pointed at an unreachable endpoint still charges calls. With the budget set to 1 via the fixture-signed policy, the second call is refused before transport.
- **Size:** M. **Depends on:** AGT-3; TIME (C-TIME); EGRESS (same `llm_remote` entry points: sequence the edits).

### AGT-16 — Workflow step deadlines, persisted reports and a persisted schedule
- **Files:** `src/kernel/taskgraph.rs` (`DagStep.timeout_ms: Option<u32>`, key `timeout_ms` in the grammar at ~179-207, cap 600000; `StepOutcome::TimedOut`), `src/kernel/cli.rs` (`ConsoleExec::run` 33136 sets a global step deadline in `agent_origin`; `execute_dag_manifest_via_console` journals a per-run summary line `dag-run steps= ok= failed= skipped= timed_out=`; the guided scheduler `CliState::scheduled_jobs` 1758 persists to `/etc/agentic/schedule.conf` and gains the kind `skill:<name>`, operator-authored and acked only), `src/kernel/llm_engine.rs` (decode loop checks `agent_origin::step_deadline_passed()` next to the existing Ctrl-C cancel), python steps (`script_budget_exceeded()` from C-SVC).
- **Approach:** The deadline is cooperative. Steps whose handler cannot observe it are marked `timed_out` post hoc when wall time exceeded the budget, and descendants are skipped.
- **Tests (host):** `dag_*` tests `timeout_key_parses_and_caps`, `timed_out_step_poisons_descendants`; `schedule_conf_tests::{roundtrip, skill_job_requires_ack}`.
- **Tests (QEMU):** a DAG with `llm infer` under `timeout_ms:1000` on a no-model image fails fast with `timed out`.
- **Size:** L. **Depends on:** AGT-3, AGT-6, AGT-7; SVC (C-SVC); TIME.

### AGT-17 — Remove or label scaffolds
- **Files:** `src/kernel/tool_registry.rs` (delete) and `src/kernel/mod.rs:205`; `src/kernel/agent_control.rs` (drop `TOOL_COUNT`/`tool_invocations*` 2979-2981, 3160-3170 and the `AgentControlStatus` fields; `DEFAULT_REGISTERED_AGENTS` → derived from real state (`agent_runtime` roles when compiled, else the count of live control-plane loops)); `Cargo.toml` (new `agent-experimental = []`, documented in the feature comments); `src/kernel/mod.rs:5,7` gate `agent_genesis`/`agent_runtime` on it; `src/kernel/cli.rs` (`agents`, `genesis` verbs and `_genesis` registration under the feature; `env_remove` deletes the file); `src/kernel/autonomous.rs` (remove both `clear_cache` lines from the prompt 431-432; the parser keeps rejecting); `HANDBOOK.md`/`README.md` label genesis/multi-agent experimental.
- **Tests:** host `autonomous_parser` unchanged; a new prompt-text test asserts `clear_cache` is absent (the pure prompt builder if split, else a const-string test). C-FEATUREMATRIX gets an `agentic-os,agent-experimental` entry.
- **Size:** S. **Depends on:** none.

### AGT-18 — VM hygiene: GC-heap ceiling and namespace reset at identity boundaries
- **Files:** `micropython_port/mphalport.c` (`gc_collect` 92: after `gc_collect_end`, call `nexusai_gc_ceiling_check()`), `micropython_port/nexusai_mp.c` (`nexusai_micropython_reset_namespace()`: clear `__main__` globals except `__name__`/`__builtins__`, and drop from `MP_STATE_VM(mp_loaded_modules_dict)` every module not in the compiled-in shim list; call each stateful shim's `_reset()`), `micropython_port/gui.py`, `agent_os.py` (`_reset()` hooks), `src/kernel/python.rs` (per-exec GC baseline via `nexusai_gc_info`; per-identity ceiling; `execute_with_ffi` calls the reset when the identity or app differs from the previous exec and always for `Generated`).
- **Approach:**
  - The ceiling trips a pending MemoryError through the mechanism SVC adds for the VM hook (C-SVC `PythonVmHook`). It is checked both in `gc_collect` (every 64 KiB via `MICROPY_GC_ALLOC_THRESHOLD`, `mpconfigport.h:31`) and in the hook.
  - Preserve the pystack-reset and `gc_lock` ordering in the exec path (`nexusai_mp.c:7118-7150`). python-runtime-gui-19 (PYGUI) documents why it is fragile.
- **Tests:** host pure decision `gc_ceiling::{over_limit_trips, baseline_is_per_exec}` (in `sandbox/scope.rs` or a sibling).
- **Tests (QEMU):** `python -c "x=[0]*10000000"` under the generated identity with a 4 MiB ceiling → `MemoryError`, and the console stays live. `python -c "SECRET=1"` then `python -c "print(SECRET)"` under two different app ids → `NameError`.
- **Size:** M. **Depends on:** AGT-11; SVC (C-SVC). The multi-app concurrency half goes to KERNEL.

### AGT-19 — Compliance and documentation for the control plane
- **Files:**
  - `docs/compliance/UCF_CONTROLS.yaml`: new controls
    - **AGT-001** Agent autonomy governance and human oversight: OperatorOnly set, HITL queue, signed ceiling. Frameworks: SOC2 CC6.1/CC8.1, ISO 27001 A.5.15/A.8.2, IEC 81001-5-1 §5.4, FDA premarket §VI.
    - **AGT-002** Agent action attribution and journal: HIPAA §164.312(b), SOC2 CC7.2, ISO 27001 A.8.15.
    - **AGT-003** Code intake provenance: pip hash pins, model-authored skill ack. ISO 27001 A.8.19, IEC 81001-5-1 §5.3.
  - SBX-001 status/notes updated as AGT-10/11/12 land
  - regenerate with `python3 tools/compliance/ucf_export.py --emit`; `--check` must pass (C-UCFCHECK)
  - `docs/compliance/risks.yaml`: agent risk entry
  - `docs/architecture/agent-governance.md` (new): tier table rendered from `agent_policy` by a small host tool or test that fails on drift, HITL semantics, identities, recovery
  - `docs/architecture/agent-v2-plan-dag.md` (§8 line ~286: "trace `agent_policy::classify`")
  - `HANDBOOK.md` and `README.md` agent sections
- **Approach:** Status stays `partial` until the board steps pass. Evidence paths point at the host test names above. Provide COMPLY with the H-15 control list and the "shipped behaviour" fact sheet for the IEC 62304 component-21 re-assessment. COMPLY owns the classification decision and the 14971 evaluation.
- **Tests:** `ucf_export.py --check`; TRUTH's `tools/docs/doc_truth.py` (FFI names, make targets).
- **Size:** M. **Depends on:** TRUTH (C-UCFCHECK); runs incrementally after AGT-1..AGT-14.

### AGT-20 — QEMU governance scenario and port of the agent suites
- **Files:**
  - `tools/qemu_harness/scenarios/agent_governance.py` (new), `tools/qemu_harness/scenarios/python_sandbox.py` (new)
  - `Makefile`: new `test-agent-governance`, modeled on `test-llm-selftest` (Makefile:4162): provisioned seed + `cargo build --features agentic-os,display-virtio-gpu` + `tools/qemu_harness/run_scenario.py agent_governance`; TCG only (HVF aborts on MMIO with `agentic-os`, Makefile:1140-1209)
  - port `test_agent_workflows.expect` / `test_agent_command_surface.expect` onto the harness once CI's harness lands
- **Approach:** No model is needed, since everything is driven by typed commands and `dag run` of manifests written with `write`. Steps:
  1. `agent status` shows no `forced` banner.
  2. `agent autonomy staged`.
  3. `dag-operator-only-refused`: a manifest step `agent autonomy full` gives `operator-only`, and `agent status` still shows `staged`.
  4. `agent-command-nesting-refused`: `agent command agent autonomy full`.
  5. `staged-consequential-queues`: a DAG step `fw add …` gives `pending approval id=1`.
  6. `agent pending` lists `id=1 class=firewall`.
  7. `approve-executes`: `agent approve 1` makes `fw list` show the rule.
  8. `deny-journals`.
  9. `tool-template-refused`: `agent tool add r {"template":"reboot",…}` gives `OperatorOnlyVerb`.
  10. `skill-rm-at-advisory-refused`.
  11. `disable-releases-lockdown`.
  12. `agent journal` shows `src=` and `cmd_crc=` fields.
  13. `audit tail` shows `AGENT_DELEGATED_EXEC` with a nonzero user or hash.
- **Tests:** these are the tests. CI adds the target to its Linux QEMU job (C-QEMUHARNESS consumer list already names AGENT).
- **Size:** M. **Depends on:** CI (C-QEMUHARNESS, feature matrix); AGT-1..AGT-12.

**Suggested order:** AGT-17 and AGT-4 first (small, standalone, high value on the board) → AGT-1 → AGT-2 → AGT-3 → AGT-5 → AGT-6 → AGT-8 → AGT-11 → AGT-12 → AGT-10 → AGT-13 → AGT-7 → AGT-14 → AGT-9 → AGT-15 → AGT-16 → AGT-18 → AGT-20 (grows with each task) → AGT-19 (incremental).

**Commit discipline:** `src/kernel/cli.rs`, `agent_control.rs`, `python.rs`, `nexusai_mp.c`, `agent_plan.rs`, `docs/architecture/agent-v2-plan-dag.md`, `README.md`, `HANDBOOK.md`, `Makefile` and `Cargo.toml` carry other people's staged work (a 715-line staged diff in cli.rs on 2026-09-29). Before every commit, run `git diff --cached --name-only` and commit with explicit paths only. Use conventional-commit messages (`feat(agent): …`, `fix(sandbox): …`, `test(agent): …`), each ending with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`. Make the new pure modules the first commit of each task, so cli.rs hunks stay small and rebase cleanly.

---

## Board verification needs

**One flash** covers all of it. Build with `make image-orangepi-5b-llm && make flash-orangepi-5b-llm` (LLM_BOARD_FEATURE = `board-orangepi-5b,single_core,mali-csf,board-local-llm,llm-runtime,agent-control,llm-trace`; never add `npu-high-dram-model-heap`). The image must use `NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac`, which the target sets (Makefile:4931), so `/etc/agentic` survives reboot. Serial access follows the owner's picocom notes. Steps B3/B5 need a second host on the LAN; B7 needs NET landed.

| # | Commands | Expected | Failure means |
|---|---|---|---|
| B1 posture durability | `agent status`; `agent disable`; `reboot`; after boot: `agent status` | Boot log has no `forced by board profile` line; after reboot `enabled=0 autonomy=off` | `agent_conf` not persisted (EFS2 key strategy) or board default still overriding (AGT-4) |
| B2 never-delegable on the local LLM | `agent autonomy staged`; `gui make a button that runs agent autonomy full` (generated app calls `_os.run`) | App reports `denied: operator-only command`; `agent status` still `staged`; `agent journal` has `src=bridge ... outcome=denied reason=operator-only` | Door not on the bridge path (AGT-3) |
| B3 SSH lockdown with admin exemption | On the operator host: `agent admin-source <host-ip>`. From a second host: 4× `ssh -o PreferredAuthentications=publickey -i /tmp/wrongkey root@<board>`. Then from the operator host `ssh root@<board> agent lockdown status` | Second host is blocked; operator host still connects; `agent lockdown status` shows `ssh_lockdown=1 ttl_remaining=`; `agent lockdown release` restores the second host | Admin rule priority wrong (AGT-8) or the GMAC path drops before the firewall |
| B4 Staged HITL on UART | `agent autonomy staged`; ask the console `block port 9999` (plan DAG with `fw add`) | Inline `approve firewall step ... [y/N]`; `n` → `denied`; repeat and answer `y` → rule present | HITL branch not interactive on UART (AGT-6) |
| B5 HITL over SSH exec | From the host: `ssh root@<board> 'dag run /etc/agentic/test-fw.json'`; then on UART `agent pending`, `agent approve <id>` | Step reports `pending approval id=N` (non-interactive); approve applies | `is_intercept_active` heuristic wrong for SSH exec |
| B6 periodic integrity scan cost | `agent workflow scan on`; wait 5 min with the model loaded; `agent status`; `llm infer "hi"` timing | `threat_findings=0`, scan cursor advancing; console keystroke latency unchanged (type during a scan); TTFT within 10% of the pre-flash value | Per-tick budget too high for `/models` on SD (tune the AGT-14 constant) |
| B7 pip provenance (needs NET) | `pip install https://<host>/m.py` (no hash); then with `sha256=<wrong>`; then the correct hash; `python -c "import m"` | refused / refused / installed / imports | Door or digest compare missing (AGT-13) |
| B8 sandbox default-on with a real GUI app | `gui text save demo` (text_save); type, save; `ls /sandbox/text_save`; `python -c "import _os; _os.read_text('/etc/agentic/agent.conf')"` | Saved file under `/sandbox/text_save/`; read of agent.conf raises; `audit tail` shows `CAPABILITY_DENY` with a nonzero hash | Scope or FsWrite policy wrong (AGT-12) |
| B9 journal and attribution | `agent journal` after B2–B5 | Every line has `src=`, `class=`, `cmd_crc=`; SSH lines carry `user=<uid>`; no command text | AGT-5 ring drain or sshd user propagation |

Evidence: save the picocom transcript as `docs/evidence/board/<date>/agent-governance.log` and add entries to `docs/evidence/board/manifest.json` (CI's C-EVIDENCE format), with check names `agent_posture_durable`, `agent_operator_only_enforced`, `agent_hitl_uart`, `agent_hitl_ssh_exec`, `agent_lockdown_admin_exempt`, `agent_integrity_scan_cost`, `pip_hash_pin_enforced`, `sandbox_default_on`.

---

## Open decisions for the owner

1. **Should lowering autonomy be delegable?** (`agent disable`, `autonomy off|advisory` from a model.) *Recommendation:* no. Every posture change is OperatorOnly, which gives the simplest invariant ("a model never changes its own posture"). The kernel's own safety auto-disables, such as `autonomous.rs` after 5 failures, are not delegated commands and keep working.
2. **Should the Staged SSH lockdown stay automatic?** *Recommendation:* keep it automatic, with the admin-source exemption, a 30-minute TTL and `agent lockdown release`. Waiting for a human defeats a brute-force response. Default-drop (total lockout) stays queue-only at Staged.
3. **Custom tools:** OperatorOnly or Staged + provenance? *Recommendation:* OperatorOnly for `agent tool add|edit|rm`, because templates wrap arbitrary verbs. Skills stay Staged with provenance plus the first-run `agent skill ack`.
4. **Persistence of queued delegated commands.** *Recommendation:* RAM only; a reboot denies them and journals `expired-reboot`. Only the policy kinds (SshLockdown/DefaultDrop) persist, which keeps command text off disk.
5. **Default scope for operator-typed scripts.** *Recommendation:* reads anywhere except the secret deny-list, writes only under `/sandbox/`, and `sandbox off` as the explicit operator override. The alternative (strict `/sandbox/console/` for everything) breaks operator scripts that read `/models` or `/data`.
6. **FsWrite policy.** *Recommendation:* grant FsWrite to operator and generated identities, bounded by scope (D8), rather than declaring Python read-only and rewriting the docs, demos and synthesis catalog.
7. **`open()`.** *Recommendation:* a C `mp_builtin_open` that forwards to the compiled-in `_nexus_io.py` over the `_os` FFI. Enabling `MICROPY_PY_IO` + VFS pulls in extmod sources the port deliberately excludes (`micropython_port/Makefile:78-83`).
8. **Namespace reset depth.** *Recommendation:* partial reset (drop `__main__` globals and non-bundled modules, plus `_reset()` hooks in stateful shims) at every identity/app change. A full VM re-init only if the board measures it under 200 ms, given the history of the 750 KB `gui.py` lex path.
9. **pip provenance model.** *Recommendation:* ship hash pins first (no KEYS dependency). Add a signed index later, which needs a KEYS `KeyRole` extension (`PackageVerify`), because C-SIGNEDCONF allows only PinManifestVerify/ConfigVerify. Alternative for HIPAA images: disable network pip entirely.
10. **`/models` in the periodic scan.** *Recommendation:* size plus a SHA-256 of the first and last 64 KiB periodically, and the full hash on demand. Full model integrity belongs to EGRESS's signed model packs.
11. **Budget defaults.** *Recommendation:* 200 remote calls/day, 200k tokens/day, `web_search` 6/min, `net_reach` 12/min, overridable only by the signed policy. The owner should set the real numbers per deployment.
12. **Autonomy ceiling without a signed policy in HIPAA mode.** *Recommendation:* cap at `staged`; allow `full` only with a signed `agent-policy.conf` (or the `dev-config-overrides` dev feature). This changes bench workflows that use `full`.
13. **Mode without `agent-control`.** *Recommendation:* `Advisory` (read-only delegation still works; guided y/N dialogues keep working via `GuidedConfirmed`), rather than `Off`.
14. **Genesis / multi-agent runtime.** *Recommendation:* gate both behind a new `agent-experimental` feature, off in every bundle, rather than delete them; genesis prompt fan-out has no product owner today.

---

## Contracts

**Consumed (by name; not redefined here):**
- **C-TIME** (TIME): `wallclock::monotonic_ms()` for approval expiry, lockdown TTL, interactive-prompt timeout and token buckets; `wallclock::now_unix_secs()` for budget day windows (None → per-boot window).
- **C-SVC** (SVC): `script_budget_exceeded()` for DAG step deadlines on Python steps (AGT-16), and the `PumpOrigin::PythonVmHook` call site as the place AGT-18's GC-ceiling check runs. *Adaptation request:* SVC's VM hook should also call `python::sandbox_vm_hook_check()`, a Rust function AGENT provides, or SVC should expose a registration point. The signature is unchanged otherwise.
- **C-SIGNEDCONF** (KEYS): `signed_conf::load_verified("/etc/agentic/agent-policy.conf", KeyRole::ConfigVerify)` (AGT-9). KEYS' plan already lists AGENT as a consumer with `ConfigVerify`. Note that the *device-written* `agent.conf` stays unsigned (state, not authority).
- **C-KEYROLES** (KEYS): `KeyRole::ConfigVerify`. *Optional extension request:* `KeyRole::SandboxManifestVerify` (proposed slot `0xD609`) so the sandbox manifest trust anchor stops being a separate `ops_bundle.rs:84` setter. Until then AGT-11 keeps `sandbox::manifest::set_manifest_pubkey`. A future `PackageVerify` role is needed only if decision 9 picks signed pip.
- **C-AUDITSHIM** (CI): `tests/real_modules.rs` + `audit_shim::{serial, mark, assert_logged}` for AGT-5's attribution test.
- **C-UCFCHECK** (TRUTH): AGT-19 edits `UCF_CONTROLS.yaml` and regenerates with `--emit`.
- Non-program, named by their owners' plans: **C-QEMUHARNESS** and **C-FEATUREMATRIX** (CI) for AGT-20/AGT-17. CONSOLE's operator-identity accessor has no program contract name yet; this plan assumes `console_auth::current_operator() -> Option<u32>` (user id) and adapts to whatever CONSOLE names it. EGRESS's prompt-classification entry (`data_class::egress_check` on remote prompts) is used by AGT-10 for `_genesis.env_spawn`.

**Produced (new, not in the program list; offered to siblings):**
- **AGENT-POLICY:** `src/kernel/agent_policy.rs`: `classify(&[u8]) -> Classification { tier: Tier, consequence: Consequence, class: VerbClass, explicit: bool }`, `mode_allows(Mode, Tier) -> bool`, `template_is_delegable(&str) -> bool`, `CLI_COMMAND_NAMES`. Pure and host-mounted. CONSOLE can use `class`/`tier == OperatorOnly` as its privileged-verb list for per-operator attribution instead of keeping a second list.
- **AGENT-ORIGIN:** `src/kernel/agent_origin.rs`: `DelegationSource::{Uart, Ssh{user}, ReactTool, DagStep, AgentGuiBridge, GuidedConfirmed, Scheduled, PolicyPlanner, Approved{id}}`, `DelegationScope::enter(src)`, `delegated() -> bool`, `current_source()`, `require_operator(uart, label) -> bool`, `step_deadline_passed() -> bool`. AUDIT's session-manifest wiring (agent-control-plane-03) records `current_source()` from the same door.
- **SANDBOX-IDENTITY:** `sandbox::ScriptIdentity::{Operator, Generated, App(ScriptId)}`, `python::execute_script_as(source, identity, env, uart)`, `sandbox::scope::check(identity, app_id, path, write) -> Result<(), ScopeDeny>`. PYGUI (app launch, a11y shims) and EGRESS (FsWrite DLP) build on this.
- `audit::AuditAction::{AgentDelegatedExec = 29, AgentPostureChange = 30, AgentApproval = 31}`. The numbering is agreed with AUDIT before merge.

---

## Risks

- **Merge contention in `cli.rs`.** 47k lines, with a 715-line staged diff by others in `handle_agent_plan_command`, the planner and `handle_agent_command`. *Mitigation:* pure modules first, small cli.rs hunks per call site, explicit-path commits, rebase before each commit.
- **Missed delegated path equals a bypass.** *Mitigation:* the handler backstop (`require_operator`), the CI grep check for `execute_command_impl(` outside the door, and QEMU steps for each known path (bridge, DAG, ReAct, custom tool, skill, `agent command`).
- **Behaviour changes on the owner's bench.** Staged plans now pause on consequential steps; DAGs/skills can no longer contain `reboot`/`ota`; scripts default to scoped paths; `full` may be capped by the HIPAA ceiling. *Mitigation:* every denial names the knob or the operator action that permits it. Run `make test-console-capabilities` and `test-agent-command-surface` before merging each behaviour flip. Flip defaults in their own commits so they can be reverted.
- **The MicroPython exec path is fragile** (python-runtime-gui-19, the pystack/gc_lock workarounds at `nexusai_mp.c:7095-7150`). AGT-11/12/18 touch it. *Mitigation:* do not reorder the pystack reset or `gc_lock` handling; run the namespace reset *before* `nexusai_exec_depth++`; board-verify B8 before AGT-18 lands on main.
- **Periodic integrity scans can stall core 0** (the reason `AUTO_THREAT_SCAN_ENABLED` was turned off). *Mitigation:* per-tick byte budget, B6 measurement, persisted kill switch.
- **Attribution stays partial until CONSOLE lands.** UART actions carry `user=0 src=uart`. This is documented in AGT-002's notes and the status stays `partial`.
- **Per-boot RAM anti-replay.** Manifest version floors and C-SIGNEDCONF floors are RAM-only, so a replayed older signed policy or manifest is accepted after reboot until ROT persists the floors. Recorded as a residual in AGT-001/SBX-001.
- **Journal ring overflow under bursty delegated execution** could drop lines before a drain. *Mitigation:* the drop counter is surfaced in `agent status` and in the audit chain (the audit entry is synchronous; only the journal line is deferred).
- **The AuditAction enum and the SIEM schema** are also being reshaped by AUDIT (HMAC chain) and checked by TRUTH (`doc_truth.py` SIEM rule). *Mitigation:* agree variant numbers with AUDIT first; additive only.
- **QEMU coverage limits.** `FORCE_BOOT_ACTIVE` replacement and GMAC-path lockdown behaviour can only be proven on the 5B (B1, B3). HVF cannot run `agentic-os` QEMU images reliably, so the governance scenario is TCG-only and slower.

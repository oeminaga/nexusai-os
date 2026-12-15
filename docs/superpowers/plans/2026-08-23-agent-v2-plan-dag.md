# Agent v2 (P1+P2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** LLM-authored DAG plans executed through the existing `taskgraph` machinery, a declarative tool registry replacing the 16-verb whitelist, and executable skills (saved parameterized manifests) — per the spec.

**Architecture:** Two new pure modules (`agent_tools.rs` registry, `agent_plan.rs` planning core) host-tested via the nested `#[path]` mount; skills substitution pure in `agent_plan.rs`; `cli.rs` glue reuses the dag-run `ConsoleExec` (factored shareable), existing tier gates, and existing remote/local infer helpers.

**Tech Stack:** Rust no_std + alloc; `kernel::taskgraph` (parse/plan/execute + expect); existing console chat + delegation machinery.

**Spec:** `docs/superpowers/specs/2026-08-23-agent-v2-plan-dag-design.md`

## Global Constraints

- `agent_tools.rs` and `agent_plan.rs` import only `alloc::*`/`core::*` (agent_plan may additionally `use super::taskgraph` for types). No statics, no unsafe, no recursion, no panics on any public-API input.
- Tool arg sanitization: printable ASCII only, no `;`, no `\n`/`\r`, ≤128 bytes — violation returns None/error, never a truncated command.
- Plan prompt hard-caps steps at 6; `extract_plan` never parses JSON (that is `taskgraph::parse_manifest`'s job alone).
- Skill params: name `[A-Za-z0-9_-]{1,32}`, value ≤128 printable-ASCII bytes; unresolved `${...}` after substitution is an error naming the placeholder; `$${` escapes a literal `${`.
- Skills dir `/etc/agentic/skills/`, executable suffix `.dag.json`; text skills (`.txt`) untouched. One level of skill expansion, never nested.
- Journaling: counts + static labels only.
- Enforcement source of truth for tiers remains `console_delegation_required_tier` + `console_authorize_delegated_command`; `ToolSpec::tier` is prompt metadata only.
- Host tests: filter `cargo test-host --quiet agentv2_`. Kernel gate `cargo check --target aarch64-unknown-none` clean after every task; full suite green before merge.
- Commits end with `Co-Authored-By: Claude Fable 5 <noreply@anthropic.com>`.

---

### Task 1: Tool registry (`agent_tools.rs`) + whitelist rewire

**Files:**
- Create: `src/kernel/agent_tools.rs`
- Modify: `src/kernel/mod.rs` (register alphabetically), `src/kernel/cli.rs` (`map_tool_name_to_command` at :2071 rewritten over the registry; deny messages near :2297/:2514 rendered from it)
- Test: `tests/kernel_unit_tests.rs` (nested mount `kernel_agentv2_host` — agent_tools.rs alone this task; `mod agentv2_tests`)

**Interfaces:**
- Produces: `ToolTier{Advisory,Staged,Full}` (Copy+PartialEq+Eq+Debug), `ToolSpec{name,cli_template,tier,expect_hint,desc,takes_arg}` (all `&'static str` + bool + tier), `pub const TOOLS: &[ToolSpec]`, `pub fn find(name:&str)->Option<&'static ToolSpec>`, `pub fn render_command(spec:&ToolSpec, arg:Option<&str>)->Option<String>` (template `{arg}` substitution + sanitization), `pub fn render_catalog(out:&mut String, max_bytes:usize)`, `pub fn render_deny_list(out:&mut String)`.

- [ ] **Step 1: failing tests** — append at END of `tests/kernel_unit_tests.rs`:

```rust
// ── agent v2 host tests (real sources, nested mount) ────────────────────────
#[allow(dead_code)]
#[path = "."]
mod kernel_agentv2_host {
    #[path = "../src/kernel/agent_tools.rs"]
    pub mod agent_tools;
}

mod agentv2_tests {
    use super::kernel_agentv2_host::agent_tools::*;

    #[test]
    fn agentv2_registry_lookup_and_render() {
        let fw = find("fw_status").expect("fw_status registered");
        assert_eq!(fw.tier, ToolTier::Advisory);
        assert!(!fw.takes_arg);
        assert_eq!(render_command(fw, None).as_deref(), Some("fw status"));
        // A tool with an arg substitutes {arg}.
        let rq = find("rag_query").expect("rag_query registered");
        assert!(rq.takes_arg);
        assert_eq!(
            render_command(rq, Some("psa levels")).as_deref(),
            Some("rag query psa levels")
        );
        // Unknown tool.
        assert!(find("frobnicate").is_none());
    }

    #[test]
    fn agentv2_arg_sanitization_rejects_injection() {
        let rq = find("rag_query").unwrap();
        for bad in ["a; reboot", "x\nreboot", "x\rreboot", "\u{7f}", ""] {
            assert!(render_command(rq, Some(bad)).is_none(), "{:?}", bad);
        }
        let long = "a".repeat(129);
        assert!(render_command(rq, Some(&long)).is_none());
        // Arg on a no-arg tool and missing arg on an arg tool both fail.
        let fw = find("fw_status").unwrap();
        assert!(render_command(fw, Some("x")).is_none());
        assert!(render_command(rq, None).is_none());
    }

    #[test]
    fn agentv2_catalog_bounded_and_complete() {
        let mut cat = alloc::string::String::new();
        render_catalog(&mut cat, 4096);
        assert!(cat.len() <= 4096);
        assert!(cat.contains("fw_status"));
        assert!(TOOLS.len() >= 24, "registry too small: {}", TOOLS.len());
        // Names unique + snake_case.
        for (i, t) in TOOLS.iter().enumerate() {
            assert!(t.name.bytes().all(|b| b.is_ascii_lowercase()
                || b.is_ascii_digit() || b == b'_'));
            assert!(!TOOLS[..i].iter().any(|p| p.name == t.name));
        }
        let mut deny = alloc::string::String::new();
        render_deny_list(&mut deny);
        assert!(deny.contains("fw_status") && deny.len() < 2048);
    }

    #[test]
    fn agentv2_registry_no_panic_sweep() {
        for t in TOOLS {
            let _ = render_command(t, None);
            let _ = render_command(t, Some("x"));
        }
        let mut s = alloc::string::String::new();
        render_catalog(&mut s, 0);
        render_catalog(&mut s, 10);
    }
}
```

- [ ] **Step 2:** run `cargo test-host --quiet agentv2_` → FAIL.
- [ ] **Step 3: implement** `agent_tools.rs`: the structs/fns per Interfaces. Registry contents: transcribe every verb currently in `map_tool_name_to_command` (cli.rs:2071-2210 — keep their exact command strings and tool names where they exist, e.g. `weather`, `time`, `date`, `net_status`, `fw_status`, `llm_status`, `wifi_status`, `status`, `servers`, `servers_diagnose`, `fhir_endpoints`, `omop_status`, `omop_ddl`, `net_reach`, `rag_query`, `vision`), PLUS read-only additions: `storage_status`, `sshd_status`, `npu_status`, `dag_status`, `agent_journal`, `llm_verify`, `rag_graph_status`, `dwmmc_info`→(`dwmmc info`), `htop_snapshot`→(`htop`), `uname`, `history`, and Staged additions `rag_build{arg=path}`, `llm_open`→(`llm open selected`), `dag_check{arg=path}`. Tier values mirror what `console_delegation_required_tier` actually returns for each rendered command (verify per command, don't guess). `render_command`: `{arg}` appears at most once; sanitize per Global Constraints. Catalog line format: `name — desc\n` truncated to whole lines under max_bytes.
- [ ] **Step 4: rewire cli.rs**: `map_tool_name_to_command` becomes a thin adapter: utf8-decode name (dashes→underscores for back-compat with model output like `net-reach`), `find` → `render_command(spec, arg)` → bytes; the two deny-message sites call `render_deny_list`. KEEP the legacy special-cases that don't fit the template model (e.g. `vision` path+prompt two-arg form — inspect and preserve behavior; if a legacy verb can't express in the registry, keep its branch and add a registry entry with `takes_arg=true` documenting it).
- [ ] **Step 5: verify** — agentv2 tests pass (4), full `cargo test-host --quiet` green, kernel gate clean.
- [ ] **Step 6: commit** — `feat(agent): declarative tool registry replaces the ReAct whitelist`

---

### Task 2: Planning core (`agent_plan.rs`)

**Files:**
- Create: `src/kernel/agent_plan.rs`
- Modify: `src/kernel/mod.rs`; `tests/kernel_unit_tests.rs` (mount agent_plan + taskgraph + graph as siblings in `kernel_agentv2_host` — taskgraph needs graph, same nested-sibling trick as `kernel_dag_host`)

**Interfaces:**
- Produces: `PlanDecision<'a>{Answer(&'a str), Plan(&'a str), Malformed}`; `pub fn build_plan_prompt(request:&str, tools_catalog:&str, skills_catalog:&str, out:&mut String)`; `pub fn extract_plan(reply:&str)->PlanDecision`; `pub fn manifest_tools_allowed(m:&super::taskgraph::DagManifest, allowed:&dyn Fn(&str)->bool)->Result<(),u32>`; `pub fn build_report_prompt(request:&str, outcomes:&[(String, super::taskgraph::StepOutcome, u8)], out:&mut String)`; `SkillError{BadParamName,BadParamValue,Unresolved(String),TooLarge}`; `pub fn substitute_params(manifest:&str, params:&[(&str,&str)])->Result<String,SkillError>`.

- [ ] **Step 1: failing tests** (inside `mod agentv2_tests`; add the taskgraph+graph mounts to `kernel_agentv2_host` first):

```rust
use super::kernel_agentv2_host::agent_plan::*;
use super::kernel_agentv2_host::taskgraph;

#[test]
fn agentv2_extract_plan_variants() {
    assert!(matches!(extract_plan("ANSWER\nThe fw is active."), PlanDecision::Answer(a) if a.contains("fw is active")));
    let with_fence = "Here you go\nPLAN\n```json\n{\"name\":\"x\",\"steps\":[]}\n```\ntrailing";
    match extract_plan(with_fence) {
        PlanDecision::Plan(j) => assert!(j.starts_with('{') && j.ends_with('}')),
        other => panic!("{:?}", other),
    }
    let bare = "PLAN\n{\"name\":\"x\",\"steps\":[{\"id\":\"a\",\"cmd\":\"fw status\"}]}";
    assert!(matches!(extract_plan(bare), PlanDecision::Plan(j) if j.contains("fw status")));
    assert!(matches!(extract_plan("no marker at all"), PlanDecision::Malformed));
    assert!(matches!(extract_plan("PLAN\nnot json here"), PlanDecision::Malformed));
    assert!(matches!(extract_plan(""), PlanDecision::Malformed));
}

#[test]
fn agentv2_tools_allowed_names_offender() {
    let m = taskgraph::parse_manifest(
        br#"{"name":"n","steps":[
            {"id":"a","cmd":"fw status"},
            {"id":"b","cmd":"reboot now","needs":["a"]}]}"#,
    )
    .unwrap();
    let allowed = |cmd: &str| cmd.starts_with("fw ");
    assert_eq!(manifest_tools_allowed(&m, &allowed), Err(1));
    let all = |_: &str| true;
    assert_eq!(manifest_tools_allowed(&m, &all), Ok(()));
}

#[test]
fn agentv2_substitute_params() {
    let m = r#"{"name":"s","steps":[{"id":"q","cmd":"rag query ${topic}","expect":"rag:"}]}"#;
    let out = substitute_params(m, &[("topic", "psa velocity")]).unwrap();
    assert!(out.contains("rag query psa velocity"));
    // Unresolved placeholder names itself.
    match substitute_params(m, &[]) {
        Err(SkillError::Unresolved(p)) => assert_eq!(p, "topic"),
        other => panic!("{:?}", other),
    }
    // Literal escape and validation failures.
    assert!(substitute_params("a $${x} b", &[]).unwrap().contains("${x}"));
    assert!(matches!(substitute_params(m, &[("bad name", "v")]), Err(SkillError::BadParamName)));
    assert!(matches!(substitute_params(m, &[("topic", "a\nb")]), Err(SkillError::BadParamValue)));
}

#[test]
fn agentv2_prompts_render() {
    let mut p = alloc::string::String::new();
    build_plan_prompt("check the firewall then summarize", "fw_status — firewall state", "(none)", &mut p);
    assert!(p.contains("PLAN") && p.contains("ANSWER") && p.contains("fw_status") && p.contains("6"));
    let mut r = alloc::string::String::new();
    build_report_prompt(
        "check fw",
        &[("a".into(), taskgraph::StepOutcome::Ok, 1), ("b".into(), taskgraph::StepOutcome::Failed, 2)],
        &mut r,
    );
    assert!(r.contains("a") && r.contains("failed") && r.len() < 2048);
}

#[test]
fn agentv2_plan_no_panic_sweep() {
    for junk in ["PLAN", "PLAN\n{", "ANSWER", "PLAN\n``", "\u{0}\u{1}PLAN\n{}"] {
        let _ = extract_plan(junk);
    }
    let _ = substitute_params("${", &[]);
    let _ = substitute_params("${}", &[]);
    let _ = substitute_params("${aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa}", &[]);
}
```

- [ ] **Step 2:** FAIL run. **Step 3: implement** per Interfaces (extract_plan: scan for line equal to `ANSWER`/`PLAN` (first occurrence, case-sensitive, allow leading whitespace); Answer = rest trimmed (Malformed if empty); Plan = first `{`..matching-brace-balanced `}` span after the marker, stripping ``` fences; brace matching counts nesting inside strings naively is fine ONLY if string-aware — implement a small string-aware brace scanner (taskgraph strings are printable-ASCII with limited escapes). build_plan_prompt: fixed instruction block: role, the two output forms with one worked PLAN example using real registry names (`fw_status`, `rag_query`), rules (≤6 steps, ids snake_case, only listed tools/skills, expect encouraged, no `dag`), then the catalogs, then `Request:\n<request>`. build_report_prompt: bounded, lists `id -> ok|failed (attempts N)|skipped`. substitute_params: single pass, `$${`→literal `${`; `${name}` lookup; caps per Global Constraints; output ≤ `taskgraph::MAX_MANIFEST_BYTES`.)
- [ ] **Step 4: verify** — 9 agentv2 tests green; full suite; kernel gate.
- [ ] **Step 5: commit** — `feat(agent): plan-prompt builder, plan extraction, skill param substitution`

---

### Task 3: Executable skills CLI

**Files:**
- Modify: `src/kernel/cli.rs` (extend `agent skill` handling near the existing skill branches at ~cli.rs:6221-6290), `src/kernel/agent_skills.rs` (add `.dag.json` variants: `dag_skill_save/get/list/remove` mirroring the `.txt` fns with the other suffix)

**Interfaces:**
- Produces: CLI `agent skill save <name> <manifest-path>` (Staged), `agent skill run <name> [k=v ...]` (Full), `agent skill list|show <name>|rm <name>` (Advisory; `list` shows both `.txt` and `.dag.json` entries tagged `[text]`/`[dag]`).
- Consumes: `agent_plan::substitute_params`, `taskgraph::{parse_manifest, plan}`, the shared DAG executor (Task 4 factors it; for THIS task call `execute_dag_manifest_via_console` — a thin wrapper you add around the existing dag-run execution body so both `dag run` and skills share it; if Task 4 hasn't landed the factor yet, do the minimal extraction here and Task 4 reuses it).

- [ ] Steps: implement save (read file ≤ MAX_MANIFEST_BYTES → parse → plan → tools/`dag`-guard checks → copy to skills dir), run (load → parse k=v params (≤8) → substitute → parse → plan → execute via shared executor → print report per dag-run format + journal "agent-skill-run" counts), list/show/rm; register `skill` subcommand keywords + tiers (save=Staged, run=Full, rest=Advisory) in the agent command tier arm; usage/help lines. Verify kernel gate + full suite (no new host tests — pure parts covered in Task 2). Commit `feat(agent): executable skills — saved parameterized DAG manifests`.

---

### Task 4: Console plan-DAG glue

**Files:**
- Modify: `src/kernel/cli.rs`

**Interfaces:**
- Consumes: Tasks 1–3; `ConsoleExec` at cli.rs:27743 (factor into a callable used by `execute_dag_command`, `agent skill run`, and this path); remote/local infer helpers used by the chat path; `chat_will_route_remote`/`console_remote_chat_enabled` for routing.

- [ ] **Step 1: routing gate** in `handle_console_chat`: before the legacy keyword planner commits (locate `build_console_chat_plan` call site ~cli.rs:15295's consumer), compute `plan_dag_candidate`: (≥2 distinct `wants_*` true) OR request contains `" then "`/`" and then "` OR (no `wants_*` matched AND first token is an imperative from a small const list: check/run/audit/scan/build/verify/fix/collect/export/summarize). If candidate AND (remote enabled OR local model loaded): attempt plan-DAG; on ANY failure fall through to the legacy path (single `journal note`, no user-visible error beyond `console: plan fallback (heuristic)`).
- [ ] **Step 2: plan attempt**: render tool catalog (≤2048 B) + dag-skill catalog (≤512 B); `agent_plan::build_plan_prompt`; infer via the same remote-first/local machinery the chat answer path uses (local budget 192 tokens; reuse the existing streaming/timeout idioms — mirror `infer_streaming_notice` usage but non-streamed is fine); `extract_plan`.
- [ ] **Step 3: execute**: `Answer` → print via the normal chat-answer styling. `Plan` → `parse_manifest` → 6-step cap check → `plan()` → `manifest_tools_allowed` (allowed = registry-rendered commands + `skill ` prefix + the legacy whitelist adapter) → print `console: plan i/N -> id: cmd` lines → execute through the SHARED executor (skill steps expand one level via Task 3's loader) → `build_report_prompt` → second short infer (96 tokens) → print synthesis → `note_agent_action("agent-plan", failed==0, "ok"|"failed")`.
- [ ] **Step 4: verify** — kernel gate clean; full host suite green; grep that no legacy branch was orphaned (the keyword planner still reachable when the gate says no).
- [ ] **Step 5: commit** — `feat(agent): console plan-as-DAG — LLM plans, verified execution, synthesized report`

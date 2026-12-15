# Agent Planner Router and Data-Driven Skills/Tools — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the hard-coded tool catalog, starter skills and planner prompt literals with a data tree (`.agents/nexusai/`) compiled into a seed bundle, and add a BM25 router that picks the tools/skills the local planner sees and the grammar mask admits.

**Architecture:** Three new leaf modules (`json_lite`, `frontmatter`, `agent_manifest`) parse and validate tool manifests, `SKILL.md` packages, planner templates and `router.json`. `agent_registry` holds the loaded candidates at runtime and is populated at boot by `agentic_seed` (compiled bundle + filesystem overlay with per-file seed markers). `agent_router` ranks candidates with Okapi BM25 into a `RouteSet` that both prompt assembly (`plan_template`) and the grammar mask consume. The live plan turn gets a `need_tool` sentinel, one widened retry, and a `NoRoute` outcome; the bench gets a `routed-out` verdict.

**Tech Stack:** `no_std` Rust 1.95 (`alloc`, `libm`), existing `kernel::fs` (EFS2), `kernel::crypto::sha256`, `kernel::prompts` store, `plan_grammar::PlanCursor`, host tests via `tests/kernel_unit_tests.rs` `#[path]` mounts, Python 3 host tooling, `tools/qemu_harness` scenarios.

**Spec:** `docs/superpowers/specs/2026-10-11-agent-router-skills-design.md`

## Global Constraints

- No prompt text, tool definition, skill definition or stopword list as a Rust literal in `src/` once this plan lands. Data lives under `.agents/nexusai/` and is embedded as bytes by `build.rs`.
- Follow named conventions: Okapi BM25 (`k1=1.2`, `b=0.75` from `router.json`), MCP/OpenAI-function-style tool manifests, `SKILL.md` + YAML frontmatter, mustache-subset `{{name}}` templates, compiled defaults + filesystem overlay.
- `no_std` kernel: `core`/`alloc` only, no `serde_json`; float math via `libm`.
- Tool manifest ≤ 2 KiB, ≤ 128 manifests; `router.json` `k` in `1..=32`, `widen` in `1..=4`; `cost_tokens` required in every `SKILL.md`; template keys `planner.system|schema|rules|example|layout`; placeholders only `{{identifier}}`.
- Token estimate = `bytes / 4` (the estimate the bench header already prints).
- Device paths: `/etc/agentic/tools/<name>.tool.json`, `/etc/agentic/skills/<name>/SKILL.md`, `/etc/agentic/prompts/<key>.bin` (existing `prompts.rs` store), `/etc/agentic/router.json`; seed marker sidecar `<file>.seed-sha` (lower-hex SHA-256 of the seed copy).
  > Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component); seed markers are lines in ONE file `/etc/agentic/.seed-shas` (`<sha256-hex> <relative path>`), not per-file `<file>.seed-sha` sidecars.
- Audit: every write path emits `kernel::audit::audit_log(0, AuditAction::ConfigChange, <static resource>, AuditResult::Success, <u32 from first 4 bytes of SHA-256 of the new content>)`. (`AuditEntry.resource` is `&'static str` and `data_hash` is `u32`, so the spec's "path + SHA-256" is carried as a static resource class plus a SHA-256-derived u32.)
- Pre-commit runs `cargo fmt --check`, `cargo check --target aarch64-unknown-none --no-default-features`, tree hygiene (no new root-level one-off scripts). Host tests: `cargo test --locked --target host-tuple --tests`.
- Commit after every task with the attribution line `Co-Authored-By: Claude Fable 5.1 <noreply@anthropic.com>`.

## Review Focus

1. A request whose only matching tool shares no token with any manifest (e.g. "is the box online?") must fall back to the full catalog, not an empty one → Task 5 test `route_below_min_hits_falls_back_to_full_catalog`.
2. A `SKILL.md` whose body is larger than its declared `cost_tokens` must be rejected at load, never silently truncated → Task 4 test `skill_body_over_declared_cost_rejected`.
3. A `.tool.json` with a `cli_template` containing `{arg}` but `parameters: {}` (or the reverse) must be rejected → Task 4 test `tool_template_arg_mismatch_rejected`.
4. An operator-edited `/etc/agentic/tools/x.tool.json` must survive a reboot that ships a newer seed copy of the same file → Task 7 test `seed_install_keeps_operator_edit`.
   > Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component).
5. A planner reply containing a `need_tool` step **after** a retry must produce `NoRoute`, never a third inference → Task 12 test `need_tool_twice_yields_noroute`.

---

## File structure

Create
- `src/kernel/json_lite.rs` — strict recursive-descent JSON (RFC 8259, f32 numbers), `Value` tree. Leaf.
- `src/kernel/frontmatter.rs` — YAML subset for `SKILL.md` frontmatter (scalars, flow/block sequences, one-level flow map). Leaf.
- `src/kernel/agent_manifest.rs` — `ToolManifest`, `SkillPackage`, `RouterConfig` parse + validate. Depends on the two above and `taskgraph::parse_manifest`.
- `src/kernel/agent_router.rs` — tokenizer, BM25 index, `RouteSet`, global current route. Leaf over `agent_manifest` types.
- `src/kernel/plan_template.rs` — `{{name}}` renderer and template validator. Leaf.
- `src/kernel/agentic_seed.rs` — seed archive reader + boot installer with marker rule.
- `src/kernel/agent_registry.rs` — runtime store of tools/skills/router config, generation counter, FS load/save.
- `tools/build_agentic_bundle.py`, `tools/agentic_schema.json` — validator + packer.
- `.agents/nexusai/{tools,skills,prompts/planner,router.json}` — the data.
- `tools/qemu_harness/scenarios/agent_route.py`, Makefile `test-agent-route`.
- `docs/architecture/agent-skills-and-routing.md`.
- `tests/fixtures/agentic/` — small fixture tree + packed `.bin`.

Modify
- `src/kernel/mod.rs` — register modules.
- `src/kernel/agent_tools.rs` — becomes a thin façade over `agent_registry` (`find`, `render_command`, `sanitize_arg` stay; tables and catalog renderers deleted).
- `src/kernel/agent_tool_db.rs` — deleted (replaced by `agent_registry`).
- `src/kernel/agent_plan.rs` — remove prompt literals, `STARTER_SKILLS`, add `PlanDecision::NoRoute`, bench `routed-out`.
- `src/kernel/prompts.rs` — planner keys with seed fallback, validate on `set`.
- `src/kernel/llm_engine.rs` — mask from `RouteSet`.
- `src/kernel/cli.rs` — `build_current_plan_prompt`, retry loop, `agent route`, bench verdicts, audit on writes.
- `src/main.rs` — boot: seed install, registry load; remove inline tool-DB loader and starter-skill seeding.
- `build.rs`, `Makefile`, `Cargo.toml` (`[[test]]` unchanged), `tests/kernel_unit_tests.rs`, `tests/real_modules.rs`, `AGENTS.md`, `HANDBOOK.md`.

---

### Task 1: `json_lite` — strict JSON parser

**Files:**
- Create: `src/kernel/json_lite.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod json_lite;` in alphabetical position)
- Test: `tests/kernel_unit_tests.rs` (leaf mount)

**Interfaces:**
- Produces:
  ```rust
  pub enum Value { Null, Bool(bool), Num(f32), Str(String), Arr(Vec<Value>), Obj(Vec<(String, Value)>) }
  pub enum JsonError { UnexpectedEof, UnexpectedChar(usize), BadNumber(usize), BadEscape(usize), DepthExceeded, TrailingData(usize) }
  pub fn parse(input: &str) -> Result<Value, JsonError>;
  impl Value {
      pub fn get(&self, key: &str) -> Option<&Value>;        // Obj lookup, first match
      pub fn as_str(&self) -> Option<&str>;
      pub fn as_bool(&self) -> Option<bool>;
      pub fn as_f32(&self) -> Option<f32>;
      pub fn as_arr(&self) -> Option<&[Value]>;
      pub fn as_obj(&self) -> Option<&[(String, Value)]>;
      pub fn str_array(&self) -> Option<Vec<String>>;         // Arr of Str only
  }
  pub const MAX_DEPTH: usize = 16;
  ```

- [ ] **Step 1: Mount the module in the host test crate and write failing tests**

Add after the `plan_grammar` mount (`tests/kernel_unit_tests.rs:186-188`):

```rust
#[allow(dead_code)]
#[path = "../src/kernel/json_lite.rs"]
mod kernel_json_lite;

mod json_lite_tests {
    use super::kernel_json_lite::{parse, JsonError, Value};

    #[test]
    fn json_lite_parses_tool_manifest_shape() {
        let v = parse(r#"{"name":"fw_status","plan_step":true,"examples":["a","b"],
                          "parameters":{"host":{"type":"string","required":false}},"k":1.2}"#).unwrap();
        assert_eq!(v.get("name").unwrap().as_str(), Some("fw_status"));
        assert_eq!(v.get("plan_step").unwrap().as_bool(), Some(true));
        assert_eq!(v.get("examples").unwrap().str_array().unwrap(), vec!["a".to_string(), "b".to_string()]);
        let host = v.get("parameters").unwrap().get("host").unwrap();
        assert_eq!(host.get("required").unwrap().as_bool(), Some(false));
        assert!((v.get("k").unwrap().as_f32().unwrap() - 1.2).abs() < 1e-6);
    }

    #[test]
    fn json_lite_handles_escapes_and_unicode() {
        let v = parse(r#"{"s":"a\"b\\c\n\u00e9"}"#).unwrap();
        assert_eq!(v.get("s").unwrap().as_str(), Some("a\"b\\c\né"));
    }

    #[test]
    fn json_lite_rejects_trailing_data_and_depth() {
        assert!(matches!(parse(r#"{"a":1} x"#), Err(JsonError::TrailingData(_))));
        let deep = "[".repeat(17) + &"]".repeat(17);
        assert!(matches!(parse(&deep), Err(JsonError::DepthExceeded)));
        assert!(matches!(parse(r#"{"a":}"#), Err(JsonError::UnexpectedChar(_))));
        assert!(matches!(parse(r#"{"a":01}"#), Err(JsonError::BadNumber(_)) | Err(JsonError::TrailingData(_)) | Err(JsonError::UnexpectedChar(_))));
    }

    #[test]
    fn json_lite_str_array_rejects_mixed() {
        let v = parse(r#"["a",1]"#).unwrap();
        assert!(v.str_array().is_none());
        assert!(matches!(v, Value::Arr(_)));
    }
}
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests json_lite -- --nocapture`
Expected: compile error "file not found for module `kernel_json_lite`".

- [ ] **Step 3: Implement**

`src/kernel/json_lite.rs`:

```rust
//! Strict, allocation-light JSON parser (RFC 8259) for agent manifests.
//! Numbers are f32: manifests carry only small integers and BM25 constants.
//! Kept as a leaf module so the host test crate can mount it directly.
use alloc::string::String;
use alloc::vec::Vec;

pub const MAX_DEPTH: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub enum Value { Null, Bool(bool), Num(f32), Str(String), Arr(Vec<Value>), Obj(Vec<(String, Value)>) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonError { UnexpectedEof, UnexpectedChar(usize), BadNumber(usize), BadEscape(usize), DepthExceeded, TrailingData(usize) }

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self { Value::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v), _ => None }
    }
    pub fn as_str(&self) -> Option<&str> { if let Value::Str(s) = self { Some(s) } else { None } }
    pub fn as_bool(&self) -> Option<bool> { if let Value::Bool(b) = self { Some(*b) } else { None } }
    pub fn as_f32(&self) -> Option<f32> { if let Value::Num(n) = self { Some(*n) } else { None } }
    pub fn as_arr(&self) -> Option<&[Value]> { if let Value::Arr(a) = self { Some(a) } else { None } }
    pub fn as_obj(&self) -> Option<&[(String, Value)]> { if let Value::Obj(o) = self { Some(o) } else { None } }
    pub fn str_array(&self) -> Option<Vec<String>> {
        let arr = self.as_arr()?;
        let mut out = Vec::with_capacity(arr.len());
        for v in arr { out.push(String::from(v.as_str()?)); }
        Some(out)
    }
}

struct P<'a> { b: &'a [u8], i: usize }

pub fn parse(input: &str) -> Result<Value, JsonError> {
    let mut p = P { b: input.as_bytes(), i: 0 };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() { return Err(JsonError::TrailingData(p.i)); }
    Ok(v)
}

impl<'a> P<'a> {
    fn ws(&mut self) { while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') { self.i += 1; } }
    fn peek(&self) -> Option<u8> { self.b.get(self.i).copied() }
    fn expect(&mut self, c: u8) -> Result<(), JsonError> {
        match self.peek() { Some(x) if x == c => { self.i += 1; Ok(()) } Some(_) => Err(JsonError::UnexpectedChar(self.i)), None => Err(JsonError::UnexpectedEof) }
    }
    fn lit(&mut self, s: &[u8], v: Value) -> Result<Value, JsonError> {
        if self.b[self.i..].starts_with(s) { self.i += s.len(); Ok(v) } else { Err(JsonError::UnexpectedChar(self.i)) }
    }
    fn value(&mut self, depth: usize) -> Result<Value, JsonError> {
        if depth > MAX_DEPTH { return Err(JsonError::DepthExceeded); }
        match self.peek().ok_or(JsonError::UnexpectedEof)? {
            b'{' => self.obj(depth), b'[' => self.arr(depth), b'"' => Ok(Value::Str(self.string()?)),
            b't' => self.lit(b"true", Value::Bool(true)), b'f' => self.lit(b"false", Value::Bool(false)),
            b'n' => self.lit(b"null", Value::Null),
            b'-' | b'0'..=b'9' => self.num(),
            _ => Err(JsonError::UnexpectedChar(self.i)),
        }
    }
    fn obj(&mut self, depth: usize) -> Result<Value, JsonError> {
        self.expect(b'{')?; self.ws();
        let mut kv = Vec::new();
        if self.peek() == Some(b'}') { self.i += 1; return Ok(Value::Obj(kv)); }
        loop {
            self.ws(); let k = self.string()?; self.ws(); self.expect(b':')?; self.ws();
            let v = self.value(depth + 1)?; kv.push((k, v)); self.ws();
            match self.peek() { Some(b',') => { self.i += 1; } Some(b'}') => { self.i += 1; return Ok(Value::Obj(kv)); }
                Some(_) => return Err(JsonError::UnexpectedChar(self.i)), None => return Err(JsonError::UnexpectedEof) }
        }
    }
    fn arr(&mut self, depth: usize) -> Result<Value, JsonError> {
        self.expect(b'[')?; self.ws();
        let mut a = Vec::new();
        if self.peek() == Some(b']') { self.i += 1; return Ok(Value::Arr(a)); }
        loop {
            self.ws(); a.push(self.value(depth + 1)?); self.ws();
            match self.peek() { Some(b',') => { self.i += 1; } Some(b']') => { self.i += 1; return Ok(Value::Arr(a)); }
                Some(_) => return Err(JsonError::UnexpectedChar(self.i)), None => return Err(JsonError::UnexpectedEof) }
        }
    }
    fn string(&mut self) -> Result<String, JsonError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let c = self.peek().ok_or(JsonError::UnexpectedEof)?; self.i += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = self.peek().ok_or(JsonError::UnexpectedEof)?; self.i += 1;
                    match e {
                        b'"' => out.push('"'), b'\\' => out.push('\\'), b'/' => out.push('/'),
                        b'n' => out.push('\n'), b't' => out.push('\t'), b'r' => out.push('\r'),
                        b'b' => out.push('\u{8}'), b'f' => out.push('\u{c}'),
                        b'u' => {
                            let hex = self.b.get(self.i..self.i + 4).ok_or(JsonError::UnexpectedEof)?;
                            let s = core::str::from_utf8(hex).map_err(|_| JsonError::BadEscape(self.i))?;
                            let cp = u32::from_str_radix(s, 16).map_err(|_| JsonError::BadEscape(self.i))?;
                            self.i += 4;
                            out.push(char::from_u32(cp).ok_or(JsonError::BadEscape(self.i))?);
                        }
                        _ => return Err(JsonError::BadEscape(self.i)),
                    }
                }
                0x00..=0x1f => return Err(JsonError::UnexpectedChar(self.i - 1)),
                _ => {
                    // copy one UTF-8 scalar
                    let start = self.i - 1;
                    let len = utf8_len(c).ok_or(JsonError::UnexpectedChar(start))?;
                    let end = start + len;
                    let s = core::str::from_utf8(self.b.get(start..end).ok_or(JsonError::UnexpectedEof)?)
                        .map_err(|_| JsonError::UnexpectedChar(start))?;
                    out.push_str(s); self.i = end;
                }
            }
        }
    }
    fn num(&mut self) -> Result<Value, JsonError> {
        let start = self.i;
        if self.peek() == Some(b'-') { self.i += 1; }
        match self.peek() { Some(b'0') => { self.i += 1; if matches!(self.peek(), Some(b'0'..=b'9')) { return Err(JsonError::BadNumber(start)); } }
            Some(b'1'..=b'9') => { while matches!(self.peek(), Some(b'0'..=b'9')) { self.i += 1; } }
            _ => return Err(JsonError::BadNumber(start)) }
        if self.peek() == Some(b'.') { self.i += 1; if !matches!(self.peek(), Some(b'0'..=b'9')) { return Err(JsonError::BadNumber(start)); } while matches!(self.peek(), Some(b'0'..=b'9')) { self.i += 1; } }
        if matches!(self.peek(), Some(b'e' | b'E')) { self.i += 1; if matches!(self.peek(), Some(b'+' | b'-')) { self.i += 1; } if !matches!(self.peek(), Some(b'0'..=b'9')) { return Err(JsonError::BadNumber(start)); } while matches!(self.peek(), Some(b'0'..=b'9')) { self.i += 1; } }
        let s = core::str::from_utf8(&self.b[start..self.i]).map_err(|_| JsonError::BadNumber(start))?;
        s.parse::<f32>().map(Value::Num).map_err(|_| JsonError::BadNumber(start))
    }
}

fn utf8_len(first: u8) -> Option<usize> {
    match first { 0x00..=0x7f => Some(1), 0xc0..=0xdf => Some(2), 0xe0..=0xef => Some(3), 0xf0..=0xf7 => Some(4), _ => None }
}
```

Add `pub mod json_lite;` to `src/kernel/mod.rs`.

- [ ] **Step 4: Run tests and the bare-metal check**

Run: `cargo test --locked --target host-tuple --test kernel_unit_tests json_lite` → all 4 PASS.
Run: `cargo check --target aarch64-unknown-none --no-default-features` → OK.

- [ ] **Step 5: Commit**

```bash
git add src/kernel/json_lite.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(agent): json_lite strict JSON parser for data-driven manifests" -m "Co-Authored-By: Claude Fable 5.1 <noreply@anthropic.com>"
```

---

### Task 2: `frontmatter` — YAML subset for `SKILL.md`

**Files:**
- Create: `src/kernel/frontmatter.rs`
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  ```rust
  pub enum Yaml { Scalar(String), Seq(Vec<String>), Map(Vec<(String, Yaml)>) }
  pub struct Document<'a> { pub front: Vec<(String, Yaml)>, pub body: &'a str }
  pub enum FmError { NoOpeningFence, NoClosingFence, BadLine(usize), DuplicateKey(usize), UnsupportedSyntax(usize) }
  pub fn split(doc: &str) -> Result<Document<'_>, FmError>;
  impl Yaml { pub fn scalar(&self) -> Option<&str>; pub fn seq(&self) -> Option<&[String]>; pub fn map(&self) -> Option<&[(String, Yaml)]>; }
  pub fn get<'a>(front: &'a [(String, Yaml)], key: &str) -> Option<&'a Yaml>;
  ```
  Supported syntax (anything else → `UnsupportedSyntax`): `key: scalar`, `key: [a, b]`, `key:` followed by `  - item` lines, `key:` followed by `  sub: {k: v, k2: v2}` lines (one nesting level, flow-map value). Quotes `"…"`/`'…'` stripped from scalars. `#` comments only on their own line.

- [ ] **Step 1: Write failing tests**

```rust
#[allow(dead_code)]
#[path = "../src/kernel/frontmatter.rs"]
mod kernel_frontmatter;

mod frontmatter_tests {
    use super::kernel_frontmatter::{get, split, FmError, Yaml};
    const DOC: &str = "---\nname: error-triage\ndescription: \"Collect logs, scan\"\nexamples:\n  - run the error triage workflow\n  - triage recent errors\ntags: [logs, security]\ninject: on-match\nparams:\n  host: {type: string, required: false}\ncost_tokens: 180\n---\nBody text\n\n```json\n{\"steps\":[]}\n```\n";

    #[test]
    fn frontmatter_parses_supported_subset() {
        let d = split(DOC).unwrap();
        assert_eq!(get(&d.front, "name").unwrap().scalar(), Some("error-triage"));
        assert_eq!(get(&d.front, "description").unwrap().scalar(), Some("Collect logs, scan"));
        assert_eq!(get(&d.front, "examples").unwrap().seq().unwrap().len(), 2);
        assert_eq!(get(&d.front, "tags").unwrap().seq().unwrap(), &["logs".to_string(), "security".to_string()]);
        let params = get(&d.front, "params").unwrap().map().unwrap();
        let host = params[0].1.map().unwrap();
        assert_eq!(params[0].0, "host");
        assert_eq!(host.iter().find(|(k, _)| k == "required").unwrap().1.scalar(), Some("false"));
        assert_eq!(get(&d.front, "cost_tokens").unwrap().scalar(), Some("180"));
        assert!(d.body.starts_with("Body text"));
    }

    #[test]
    fn frontmatter_rejects_missing_fences_and_duplicates() {
        assert!(matches!(split("name: x\n"), Err(FmError::NoOpeningFence)));
        assert!(matches!(split("---\nname: x\n"), Err(FmError::NoClosingFence)));
        assert!(matches!(split("---\nname: x\nname: y\n---\n"), Err(FmError::DuplicateKey(_))));
    }

    #[test]
    fn frontmatter_rejects_deeper_nesting() {
        assert!(matches!(split("---\na:\n  b:\n    c: 1\n---\n"), Err(FmError::UnsupportedSyntax(_))));
    }
}
```

- [ ] **Step 2: Run to verify failure** — `cargo test --locked --target host-tuple --test kernel_unit_tests frontmatter` → module not found.

- [ ] **Step 3: Implement**

```rust
//! YAML subset for SKILL.md frontmatter: scalars, flow/block sequences, one
//! nesting level with flow-map values. Anything else is rejected so authors
//! get an error instead of silently losing fields.
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Yaml { Scalar(String), Seq(Vec<String>), Map(Vec<(String, Yaml)>) }

#[derive(Debug)]
pub struct Document<'a> { pub front: Vec<(String, Yaml)>, pub body: &'a str }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FmError { NoOpeningFence, NoClosingFence, BadLine(usize), DuplicateKey(usize), UnsupportedSyntax(usize) }

impl Yaml {
    pub fn scalar(&self) -> Option<&str> { if let Yaml::Scalar(s) = self { Some(s) } else { None } }
    pub fn seq(&self) -> Option<&[String]> { if let Yaml::Seq(s) = self { Some(s) } else { None } }
    pub fn map(&self) -> Option<&[(String, Yaml)]> { if let Yaml::Map(m) = self { Some(m) } else { None } }
}

pub fn get<'a>(front: &'a [(String, Yaml)], key: &str) -> Option<&'a Yaml> {
    front.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) { &s[1..s.len() - 1] } else { s }
}

fn flow_seq(s: &str) -> Option<Vec<String>> {
    let inner = s.trim().strip_prefix('[')?.strip_suffix(']')?;
    if inner.trim().is_empty() { return Some(Vec::new()); }
    Some(inner.split(',').map(|x| String::from(unquote(x))).collect())
}

fn flow_map(s: &str, line: usize) -> Result<Yaml, FmError> {
    let inner = s.trim().strip_prefix('{').and_then(|x| x.strip_suffix('}')).ok_or(FmError::UnsupportedSyntax(line))?;
    let mut out = Vec::new();
    for part in inner.split(',') {
        let (k, v) = part.split_once(':').ok_or(FmError::BadLine(line))?;
        out.push((String::from(unquote(k)), Yaml::Scalar(String::from(unquote(v)))));
    }
    Ok(Yaml::Map(out))
}

fn indent(l: &str) -> usize { l.len() - l.trim_start_matches(' ').len() }

pub fn split(doc: &str) -> Result<Document<'_>, FmError> {
    let rest = doc.strip_prefix("---\n").or_else(|| doc.strip_prefix("---\r\n")).ok_or(FmError::NoOpeningFence)?;
    let close = rest.find("\n---\n").or_else(|| rest.find("\n---\r\n")).ok_or(FmError::NoClosingFence)?;
    let (front_text, after) = rest.split_at(close);
    let body = after.trim_start_matches('\n').strip_prefix("---").map(|b| b.trim_start_matches(['\r', '\n'])).unwrap_or("");
    let lines: Vec<&str> = front_text.lines().collect();
    let mut front: Vec<(String, Yaml)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i]; let ln = i + 1;
        if l.trim().is_empty() || l.trim_start().starts_with('#') { i += 1; continue; }
        if indent(l) != 0 { return Err(FmError::BadLine(ln)); }
        let (k, v) = l.split_once(':').ok_or(FmError::BadLine(ln))?;
        let key = String::from(k.trim());
        if front.iter().any(|(e, _)| *e == key) { return Err(FmError::DuplicateKey(ln)); }
        let v = v.trim();
        let value = if !v.is_empty() {
            if v.starts_with('[') { Yaml::Seq(flow_seq(v).ok_or(FmError::BadLine(ln))?) }
            else if v.starts_with('{') { flow_map(v, ln)? }
            else { Yaml::Scalar(String::from(unquote(v))) }
        } else {
            // block: either "- item" lines or "sub: {flow}" lines, all at indent 2
            let mut seq = Vec::new(); let mut map = Vec::new();
            while i + 1 < lines.len() && indent(lines[i + 1]) >= 2 {
                i += 1; let sl = lines[i]; let sln = i + 1;
                if indent(sl) != 2 { return Err(FmError::UnsupportedSyntax(sln)); }
                let t = sl.trim();
                if let Some(item) = t.strip_prefix("- ") { seq.push(String::from(unquote(item))); }
                else {
                    let (sk, sv) = t.split_once(':').ok_or(FmError::BadLine(sln))?;
                    let sv = sv.trim();
                    if sv.is_empty() { return Err(FmError::UnsupportedSyntax(sln)); }
                    let val = if sv.starts_with('{') { flow_map(sv, sln)? } else if sv.starts_with('[') { Yaml::Seq(flow_seq(sv).ok_or(FmError::BadLine(sln))?) } else { Yaml::Scalar(String::from(unquote(sv))) };
                    map.push((String::from(sk.trim()), val));
                }
            }
            match (seq.is_empty(), map.is_empty()) { (false, true) => Yaml::Seq(seq), (true, false) => Yaml::Map(map), (true, true) => Yaml::Seq(seq), (false, false) => return Err(FmError::UnsupportedSyntax(ln)) }
        };
        front.push((key, value));
        i += 1;
    }
    Ok(Document { front, body })
}
```

Register `pub mod frontmatter;` in `src/kernel/mod.rs`.

- [ ] **Step 4: Run** — frontmatter tests PASS; `cargo check --target aarch64-unknown-none --no-default-features` OK.

- [ ] **Step 5: Commit** — `git commit -m "feat(agent): frontmatter YAML-subset parser for SKILL.md"`.

---

### Task 3: `plan_template` — `{{name}}` renderer and validator

**Files:**
- Create: `src/kernel/plan_template.rs`
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces:
  ```rust
  pub const KEYS: &[&str] = &["planner.system", "planner.schema", "planner.rules", "planner.example", "planner.layout"];
  pub const LAYOUT_PLACEHOLDERS: &[&str] = &["system", "schema", "rules", "example", "tools", "skills", "request"];
  pub const EXAMPLE_PLACEHOLDERS: &[&str] = &["tool_1", "tool_2", "request_words"];
  pub enum TemplateError { UnknownPlaceholder(String), MissingRequired(&'static str), OverBudget { bytes: usize, max: usize }, BadKey }
  pub fn validate(key: &str, text: &str, max_bytes: usize) -> Result<(), TemplateError>;
  pub fn render(template: &str, vars: &[(&str, &str)], out: &mut String) -> Result<(), TemplateError>;
  pub fn placeholders(template: &str) -> Vec<String>;
  pub fn est_tokens(bytes: usize) -> usize; // bytes / 4
  ```
  Rules: `planner.layout` must contain `{{request}}` and may only use `LAYOUT_PLACEHOLDERS`; `planner.example` may only use `EXAMPLE_PLACEHOLDERS`; the other three allow no placeholders. `render` fails on a placeholder absent from `vars`.

- [ ] **Step 1: Failing tests**

```rust
#[allow(dead_code)]
#[path = "../src/kernel/plan_template.rs"]
mod kernel_plan_template;

mod plan_template_tests {
    use super::kernel_plan_template::{placeholders, render, validate, TemplateError};

    #[test]
    fn template_render_substitutes_and_rejects_unknown() {
        let mut out = String::new();
        render("A {{x}} B {{y}}", &[("x", "1"), ("y", "2")], &mut out).unwrap();
        assert_eq!(out, "A 1 B 2");
        let mut out = String::new();
        assert!(matches!(render("{{nope}}", &[], &mut out), Err(TemplateError::UnknownPlaceholder(_))));
        assert_eq!(placeholders("{{a}} and {{b_c}}"), vec!["a".to_string(), "b_c".to_string()]);
    }

    #[test]
    fn template_validate_enforces_key_rules() {
        assert!(validate("planner.layout", "{{system}}\n{{tools}}\n{{request}}", 4096).is_ok());
        assert!(matches!(validate("planner.layout", "{{system}}", 4096), Err(TemplateError::MissingRequired("request"))));
        assert!(matches!(validate("planner.layout", "{{request}} {{bogus}}", 4096), Err(TemplateError::UnknownPlaceholder(_))));
        assert!(matches!(validate("planner.rules", "no {{tools}} here", 4096), Err(TemplateError::UnknownPlaceholder(_))));
        assert!(matches!(validate("planner.rules", "x".repeat(10).as_str(), 4), Err(TemplateError::OverBudget { .. })));
        assert!(matches!(validate("chat.persona", "x", 4096), Err(TemplateError::BadKey)));
    }
}
```

- [ ] **Step 2: Run to verify failure** (module not found).

- [ ] **Step 3: Implement**

```rust
//! Mustache-subset renderer for planner prompt templates: `{{identifier}}`
//! only — no sections or logic, so templates stay data and the kernel owns
//! all control flow. Validation happens at `llm prompt set` time (never at
//! plan time) so a typo cannot break planning on a live board.
use alloc::string::String;
use alloc::vec::Vec;

pub const KEYS: &[&str] = &["planner.system", "planner.schema", "planner.rules", "planner.example", "planner.layout"];
pub const LAYOUT_PLACEHOLDERS: &[&str] = &["system", "schema", "rules", "example", "tools", "skills", "request"];
pub const EXAMPLE_PLACEHOLDERS: &[&str] = &["tool_1", "tool_2", "request_words"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TemplateError { UnknownPlaceholder(String), MissingRequired(&'static str), OverBudget { bytes: usize, max: usize }, BadKey }

pub fn est_tokens(bytes: usize) -> usize { bytes / 4 }

pub fn placeholders(template: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        match after.find("}}") {
            Some(end) => {
                let name = after[..end].trim();
                if !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                    out.push(String::from(name));
                }
                rest = &after[end + 2..];
            }
            None => break,
        }
    }
    out
}

pub fn render(template: &str, vars: &[(&str, &str)], out: &mut String) -> Result<(), TemplateError> {
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let end = after.find("}}").ok_or_else(|| TemplateError::UnknownPlaceholder(String::from("{{")))?;
        let name = after[..end].trim();
        let (_, v) = vars.iter().find(|(k, _)| *k == name).ok_or_else(|| TemplateError::UnknownPlaceholder(String::from(name)))?;
        out.push_str(v);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(())
}

pub fn validate(key: &str, text: &str, max_bytes: usize) -> Result<(), TemplateError> {
    if !KEYS.contains(&key) { return Err(TemplateError::BadKey); }
    if text.len() > max_bytes { return Err(TemplateError::OverBudget { bytes: text.len(), max: max_bytes }); }
    let allowed: &[&str] = match key { "planner.layout" => LAYOUT_PLACEHOLDERS, "planner.example" => EXAMPLE_PLACEHOLDERS, _ => &[] };
    let found = placeholders(text);
    for p in &found { if !allowed.contains(&p.as_str()) { return Err(TemplateError::UnknownPlaceholder(p.clone())); } }
    if key == "planner.layout" && !found.iter().any(|p| p == "request") { return Err(TemplateError::MissingRequired("request")); }
    Ok(())
}
```

- [ ] **Step 4: Run** tests PASS + bare-metal check OK.
- [ ] **Step 5: Commit** — `feat(agent): plan_template mustache-subset renderer + validator`.

---

### Task 4: `agent_manifest` — tool manifests, skill packages, router config

**Files:**
- Create: `src/kernel/agent_manifest.rs`
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs` (inside the `kernel_agentv2_host` shim at :40984 so `super::taskgraph` resolves)

**Interfaces:**
- Consumes: `json_lite::{parse, Value}`, `frontmatter::{split, get, Yaml}`, `taskgraph::parse_manifest(&[u8]) -> Result<DagManifest, DagError>`, `agent_tools::ToolTier` (moved here, see below).
- Produces:
  ```rust
  pub use ToolTier;  // moved from agent_tools.rs: pub enum ToolTier { Advisory, Staged, Full } + pub fn parse(s:&str)->Option<Self> + pub fn label(self)->&'static str
  pub struct ParamSpec { pub name: String, pub ty: String, pub required: bool }
  pub struct ToolManifest { pub name: String, pub description: String, pub parameters: Vec<ParamSpec>, pub cli_template: String, pub tier: ToolTier, pub plan_step: bool, pub examples: Vec<String>, pub tags: Vec<String>, pub aliases: Vec<String> }
  impl ToolManifest { pub fn takes_arg(&self) -> bool { self.cli_template.contains("{arg}") } pub fn expect_hint(&self) -> String /* "<name>" of first param or "" */ }
  pub enum Inject { Always, OnMatch, Never }
  pub struct SkillPackage { pub name: String, pub description: String, pub examples: Vec<String>, pub tags: Vec<String>, pub inject: Inject, pub tier: ToolTier, pub params: Vec<ParamSpec>, pub cost_tokens: usize, pub guidance: String, pub dag_json: String }
  pub struct RouterConfig { pub k: usize, pub widen: usize, pub min_hits: usize, pub score_floor: f32, pub bm25_k1: f32, pub bm25_b: f32, pub max_always_skills: usize, pub prompt_budget_tokens: usize, pub skill_body_budget_tokens: usize, pub stopwords: Vec<String> }
  pub enum ManifestError { Json(json_lite::JsonError), Frontmatter(frontmatter::FmError), Missing(&'static str), BadType(&'static str), UnknownKey(String), BadName, BadTier, BadInject, TooLarge, TemplateArgMismatch, BodyOverCost { est: usize, declared: usize }, NoDagBlock, Dag(&'static str), OutOfRange(&'static str), NameMismatch }
  pub const TOOL_MANIFEST_MAX_BYTES: usize = 2048;
  pub const TOOL_MANIFEST_MAX_COUNT: usize = 128;
  pub const SKILL_PACKAGE_MAX_BYTES: usize = 65536;
  pub fn parse_tool(json: &str) -> Result<ToolManifest, ManifestError>;
  pub fn parse_skill(dir_name: &str, markdown: &str) -> Result<SkillPackage, ManifestError>;
  pub fn parse_router_config(json: &str) -> Result<RouterConfig, ManifestError>;
  pub fn valid_name(s: &str) -> bool; // [a-z0-9_-]{1,32}, starts alnum
  pub fn tool_to_json(t: &ToolManifest, out: &mut String); // canonical serializer for `agent tool add` writes
  ```
  Tool required keys: `name, description, cli_template, tier`. Optional: `parameters, plan_step (default true), examples, tags, aliases`. Unknown keys → `UnknownKey`. `TemplateArgMismatch` when `cli_template` has `{arg}` xor `parameters` non-empty.
  Skill: `name` (== dir_name else `NameMismatch`), `description`, `cost_tokens` required; `inject` default `on-match`; `tier` default `staged`. Body: optional guidance text, then exactly one ```` ```json ```` fenced block whose content passes `taskgraph::parse_manifest`. `BodyOverCost` when `est_tokens(body.len()) > cost_tokens`.
  Router: all 10 keys required; `k` 1..=32, `widen` 1..=4, `min_hits` 1..=k, `score_floor` 0.0..=100.0, `bm25_k1` 0.0..=3.0, `bm25_b` 0.0..=1.0, `max_always_skills` 0..=8, budgets 64..=8192.

- [ ] **Step 1: Failing tests** (inside `kernel_agentv2_host`, add `#[path = "../src/kernel/agent_manifest.rs"] pub mod agent_manifest;`, `#[path = "../src/kernel/json_lite.rs"] pub mod json_lite;`, `#[path = "../src/kernel/frontmatter.rs"] pub mod frontmatter;`, `#[path = "../src/kernel/plan_template.rs"] pub mod plan_template;` — the module uses `super::json_lite`, `super::frontmatter`, `super::taskgraph`, `super::plan_template`)

```rust
mod agent_manifest_tests {
    use super::kernel_agentv2_host::agent_manifest::*;
    const FW: &str = r#"{"name":"fw_status","description":"Show firewall policy and rules","parameters":{},"cli_template":"fw status","tier":"advisory","plan_step":true,"examples":["check the firewall"],"tags":["firewall"],"aliases":["firewall_status"]}"#;
    const SKILL: &str = "---\nname: net-check\ndescription: Check wifi then net\nexamples:\n  - check connectivity\ninject: on-match\ntier: staged\ncost_tokens: 60\n---\nUse when the user asks about connectivity.\n\n```json\n{\"name\":\"net-check\",\"steps\":[{\"id\":\"wifi\",\"cmd\":\"wifi_status\"},{\"id\":\"net\",\"cmd\":\"net_status\",\"needs\":[\"wifi\"]}]}\n```\n";
    const ROUTER: &str = r#"{"k":8,"widen":2,"min_hits":2,"score_floor":0.5,"bm25_k1":1.2,"bm25_b":0.75,"max_always_skills":2,"prompt_budget_tokens":1400,"skill_body_budget_tokens":400,"stopwords":["the","a"]}"#;

    #[test]
    fn tool_manifest_roundtrip() {
        let t = parse_tool(FW).unwrap();
        assert_eq!(t.name, "fw_status"); assert!(!t.takes_arg()); assert_eq!(t.aliases, vec!["firewall_status".to_string()]);
        let mut s = String::new(); tool_to_json(&t, &mut s);
        assert_eq!(parse_tool(&s).unwrap().name, "fw_status");
    }
    #[test]
    fn tool_template_arg_mismatch_rejected() {
        let j = FW.replace("\"fw status\"", "\"fw status {arg}\"");
        assert!(matches!(parse_tool(&j), Err(ManifestError::TemplateArgMismatch)));
        let j = FW.replace("\"parameters\":{}", "\"parameters\":{\"host\":{\"type\":\"string\",\"required\":false}}");
        assert!(matches!(parse_tool(&j), Err(ManifestError::TemplateArgMismatch)));
    }
    #[test]
    fn tool_unknown_key_and_bad_name_rejected() {
        assert!(matches!(parse_tool(&FW.replace("\"tags\"", "\"tagz\"")), Err(ManifestError::UnknownKey(_))));
        assert!(matches!(parse_tool(&FW.replace("fw_status", "Fw Status")), Err(ManifestError::BadName)));
        assert!(matches!(parse_tool(&format!("{{\"pad\":\"{}\"}}", "x".repeat(2100))), Err(ManifestError::TooLarge)));
    }
    #[test]
    fn skill_package_parses() {
        let s = parse_skill("net-check", SKILL).unwrap();
        assert_eq!(s.cost_tokens, 60); assert!(matches!(s.inject, Inject::OnMatch));
        assert!(s.guidance.starts_with("Use when")); assert!(s.dag_json.contains("wifi_status"));
    }
    #[test]
    fn skill_body_over_declared_cost_rejected() {
        let s = SKILL.replace("cost_tokens: 60", "cost_tokens: 5");
        assert!(matches!(parse_skill("net-check", &s), Err(ManifestError::BodyOverCost { .. })));
    }
    #[test]
    fn skill_name_dir_mismatch_and_missing_dag_rejected() {
        assert!(matches!(parse_skill("other", SKILL), Err(ManifestError::NameMismatch)));
        let no_dag = &SKILL[..SKILL.find("```json").unwrap()];
        assert!(matches!(parse_skill("net-check", no_dag), Err(ManifestError::NoDagBlock)));
    }
    #[test]
    fn router_config_ranges() {
        let r = parse_router_config(ROUTER).unwrap(); assert_eq!(r.k, 8); assert_eq!(r.stopwords.len(), 2);
        assert!(matches!(parse_router_config(&ROUTER.replace("\"k\":8", "\"k\":40")), Err(ManifestError::OutOfRange("k"))));
        assert!(matches!(parse_router_config(&ROUTER.replace("\"widen\":2,", "")), Err(ManifestError::Missing("widen"))));
    }
}
```

- [ ] **Step 2: Run to verify failure.**

- [ ] **Step 3: Implement**

Move `ToolTier` out of `agent_tools.rs:40-45` into `agent_manifest.rs` and add `pub use crate::kernel::agent_manifest::ToolTier;` in `agent_tools.rs` so existing callers compile:

```rust
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ToolTier { Advisory, Staged, Full }
impl ToolTier {
    pub fn parse(s: &str) -> Option<Self> { match s { "advisory" => Some(Self::Advisory), "staged" => Some(Self::Staged), "full" => Some(Self::Full), _ => None } }
    pub fn label(self) -> &'static str { match self { Self::Advisory => "advisory", Self::Staged => "staged", Self::Full => "full" } }
}
```

Core of `agent_manifest.rs` (module header must cite the spec and the no-hardcode rule):

```rust
use super::frontmatter::{self, Yaml};
use super::json_lite::{self, Value};
use super::plan_template::est_tokens;
use super::taskgraph;

pub fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

const TOOL_KEYS: &[&str] = &["name", "description", "parameters", "cli_template", "tier", "plan_step", "examples", "tags", "aliases"];

fn req_str<'a>(v: &'a Value, key: &'static str) -> Result<&'a str, ManifestError> {
    v.get(key).ok_or(ManifestError::Missing(key))?.as_str().ok_or(ManifestError::BadType(key))
}
fn opt_strs(v: &Value, key: &'static str) -> Result<Vec<String>, ManifestError> {
    match v.get(key) { None => Ok(Vec::new()), Some(x) => x.str_array().ok_or(ManifestError::BadType(key)) }
}
fn params_from(v: Option<&Value>) -> Result<Vec<ParamSpec>, ManifestError> {
    let Some(obj) = v else { return Ok(Vec::new()); };
    let mut out = Vec::new();
    for (name, spec) in obj.as_obj().ok_or(ManifestError::BadType("parameters"))? {
        if !valid_name(name) { return Err(ManifestError::BadName); }
        let ty = spec.get("type").and_then(Value::as_str).ok_or(ManifestError::BadType("parameters.type"))?;
        let required = spec.get("required").map(|r| r.as_bool().ok_or(ManifestError::BadType("parameters.required"))).transpose()?.unwrap_or(false);
        out.push(ParamSpec { name: name.clone(), ty: String::from(ty), required });
    }
    Ok(out)
}

pub fn parse_tool(json: &str) -> Result<ToolManifest, ManifestError> {
    if json.len() > TOOL_MANIFEST_MAX_BYTES { return Err(ManifestError::TooLarge); }
    let v = json_lite::parse(json).map_err(ManifestError::Json)?;
    for (k, _) in v.as_obj().ok_or(ManifestError::BadType("root"))? {
        if !TOOL_KEYS.contains(&k.as_str()) { return Err(ManifestError::UnknownKey(k.clone())); }
    }
    let name = String::from(req_str(&v, "name")?);
    if !valid_name(&name) { return Err(ManifestError::BadName); }
    let tier = ToolTier::parse(req_str(&v, "tier")?).ok_or(ManifestError::BadTier)?;
    let cli_template = String::from(req_str(&v, "cli_template")?);
    let parameters = params_from(v.get("parameters"))?;
    if cli_template.contains("{arg}") != !parameters.is_empty() { return Err(ManifestError::TemplateArgMismatch); }
    let plan_step = match v.get("plan_step") { None => true, Some(b) => b.as_bool().ok_or(ManifestError::BadType("plan_step"))? };
    let aliases = opt_strs(&v, "aliases")?;
    if !aliases.iter().all(|a| valid_name(a)) { return Err(ManifestError::BadName); }
    Ok(ToolManifest { name, description: String::from(req_str(&v, "description")?), parameters, cli_template, tier, plan_step,
        examples: opt_strs(&v, "examples")?, tags: opt_strs(&v, "tags")?, aliases })
}

pub fn parse_skill(dir_name: &str, markdown: &str) -> Result<SkillPackage, ManifestError> {
    if markdown.len() > SKILL_PACKAGE_MAX_BYTES { return Err(ManifestError::TooLarge); }
    let doc = frontmatter::split(markdown).map_err(ManifestError::Frontmatter)?;
    let f = &doc.front;
    let sc = |k: &'static str| frontmatter::get(f, k).and_then(Yaml::scalar);
    let name = String::from(sc("name").ok_or(ManifestError::Missing("name"))?);
    if !valid_name(&name) { return Err(ManifestError::BadName); }
    if name != dir_name { return Err(ManifestError::NameMismatch); }
    let description = String::from(sc("description").ok_or(ManifestError::Missing("description"))?);
    let cost_tokens: usize = sc("cost_tokens").ok_or(ManifestError::Missing("cost_tokens"))?.parse().map_err(|_| ManifestError::BadType("cost_tokens"))?;
    let inject = match sc("inject").unwrap_or("on-match") { "always" => Inject::Always, "on-match" => Inject::OnMatch, "never" => Inject::Never, _ => return Err(ManifestError::BadInject) };
    let tier = ToolTier::parse(sc("tier").unwrap_or("staged")).ok_or(ManifestError::BadTier)?;
    let seq = |k: &'static str| -> Vec<String> { frontmatter::get(f, k).and_then(Yaml::seq).map(|s| s.to_vec()).unwrap_or_default() };
    let mut params = Vec::new();
    if let Some(Yaml::Map(m)) = frontmatter::get(f, "params") {
        for (pname, spec) in m {
            let spec = spec.map().ok_or(ManifestError::BadType("params"))?;
            let ty = spec.iter().find(|(k, _)| k == "type").and_then(|(_, v)| v.scalar()).ok_or(ManifestError::BadType("params.type"))?;
            let required = spec.iter().find(|(k, _)| k == "required").and_then(|(_, v)| v.scalar()).map(|s| s == "true").unwrap_or(false);
            params.push(ParamSpec { name: pname.clone(), ty: String::from(ty), required });
        }
    }
    let body = doc.body;
    if est_tokens(body.len()) > cost_tokens { return Err(ManifestError::BodyOverCost { est: est_tokens(body.len()), declared: cost_tokens }); }
    let open = body.find("```json").ok_or(ManifestError::NoDagBlock)?;
    let after = &body[open + 7..];
    let close = after.find("```").ok_or(ManifestError::NoDagBlock)?;
    let dag_json = after[..close].trim();
    if after[close + 3..].contains("```json") { return Err(ManifestError::NoDagBlock); }
    taskgraph::parse_manifest(dag_json.as_bytes()).map_err(|_| ManifestError::Dag("invalid taskgraph manifest"))?;
    Ok(SkillPackage { name, description, examples: seq("examples"), tags: seq("tags"), inject, tier, params, cost_tokens,
        guidance: String::from(body[..open].trim()), dag_json: String::from(dag_json) })
}

pub fn parse_router_config(json: &str) -> Result<RouterConfig, ManifestError> {
    let v = json_lite::parse(json).map_err(ManifestError::Json)?;
    const KEYS: &[&str] = &["k","widen","min_hits","score_floor","bm25_k1","bm25_b","max_always_skills","prompt_budget_tokens","skill_body_budget_tokens","stopwords"];
    for (k, _) in v.as_obj().ok_or(ManifestError::BadType("root"))? { if !KEYS.contains(&k.as_str()) { return Err(ManifestError::UnknownKey(k.clone())); } }
    let num = |k: &'static str| -> Result<f32, ManifestError> { v.get(k).ok_or(ManifestError::Missing(k))?.as_f32().ok_or(ManifestError::BadType(k)) };
    let uint = |k: &'static str, lo: usize, hi: usize| -> Result<usize, ManifestError> {
        let f = num(k)?; if f < 0.0 || f != libm::floorf(f) { return Err(ManifestError::BadType(k)); }
        let u = f as usize; if u < lo || u > hi { return Err(ManifestError::OutOfRange(k)); } Ok(u)
    };
    let fl = |k: &'static str, lo: f32, hi: f32| -> Result<f32, ManifestError> { let f = num(k)?; if f < lo || f > hi { return Err(ManifestError::OutOfRange(k)); } Ok(f) };
    let k = uint("k", 1, 32)?;
    Ok(RouterConfig { k, widen: uint("widen", 1, 4)?, min_hits: uint("min_hits", 1, k)?, score_floor: fl("score_floor", 0.0, 100.0)?,
        bm25_k1: fl("bm25_k1", 0.0, 3.0)?, bm25_b: fl("bm25_b", 0.0, 1.0)?, max_always_skills: uint("max_always_skills", 0, 8)?,
        prompt_budget_tokens: uint("prompt_budget_tokens", 64, 8192)?, skill_body_budget_tokens: uint("skill_body_budget_tokens", 64, 8192)?,
        stopwords: v.get("stopwords").ok_or(ManifestError::Missing("stopwords"))?.str_array().ok_or(ManifestError::BadType("stopwords"))? })
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() { match c { '"' => out.push_str("\\\""), '\\' => out.push_str("\\\\"), '\n' => out.push_str("\\n"), '\t' => out.push_str("\\t"), c if (c as u32) < 0x20 => { let _ = core::fmt::write(out, format_args!("\\u{:04x}", c as u32)); } c => out.push(c) } }
    out.push('"');
}
fn json_strs(out: &mut String, v: &[String]) { out.push('['); for (i, s) in v.iter().enumerate() { if i > 0 { out.push(','); } json_str(out, s); } out.push(']'); }

pub fn tool_to_json(t: &ToolManifest, out: &mut String) {
    out.push_str("{\"name\":"); json_str(out, &t.name);
    out.push_str(",\"description\":"); json_str(out, &t.description);
    out.push_str(",\"parameters\":{");
    for (i, p) in t.parameters.iter().enumerate() { if i > 0 { out.push(','); } json_str(out, &p.name); out.push_str(":{\"type\":"); json_str(out, &p.ty); out.push_str(if p.required { ",\"required\":true}" } else { ",\"required\":false}" }); }
    out.push_str("},\"cli_template\":"); json_str(out, &t.cli_template);
    out.push_str(",\"tier\":\""); out.push_str(t.tier.label()); out.push('"');
    out.push_str(if t.plan_step { ",\"plan_step\":true" } else { ",\"plan_step\":false" });
    out.push_str(",\"examples\":"); json_strs(out, &t.examples);
    out.push_str(",\"tags\":"); json_strs(out, &t.tags);
    out.push_str(",\"aliases\":"); json_strs(out, &t.aliases);
    out.push('}');
}
```

`ToolManifest::expect_hint` returns `format!("<{}>", parameters[0].name)` or `String::new()`.

- [ ] **Step 4: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests agent_manifest` → 8 PASS; bare-metal check OK (`libm` is already a dependency).
- [ ] **Step 5: Commit** — `feat(agent): agent_manifest — tool/skill/router manifest parsing + validation`.

---

### Task 5: `agent_router` — BM25 ranking and `RouteSet`

**Files:**
- Create: `src/kernel/agent_router.rs`
- Modify: `src/kernel/mod.rs`
- Test: `tests/kernel_unit_tests.rs` (in `kernel_agentv2_host`)

**Interfaces:**
- Consumes: `agent_manifest::{ToolManifest, SkillPackage, Inject, RouterConfig}`.
- Produces:
  ```rust
  #[derive(Clone, Copy, PartialEq, Eq, Debug)] pub enum CandidateId { Tool(u16), Skill(u16) }   // index into the registry's tool/skill vectors
  #[derive(Clone, Debug, Default)] pub struct RouteSet { pub tools: Vec<u16>, pub skills: Vec<u16>, pub widened: bool, pub scores: Vec<(CandidateId, u16)> /* score*100, desc */ }
  pub struct Index { docs: Vec<Doc>, avg_len: f32, n: usize, cfg: RouterConfig }    // Doc { id: CandidateId, terms: Vec<(String,u16)>, len: u16 }
  pub fn tokenize(text: &str, stopwords: &[String], out: &mut Vec<String>);
  pub fn build_index(tools: &[ToolManifest], skills: &[SkillPackage], cfg: &RouterConfig) -> Index;
  impl Index {
      pub fn route(&self, request: &str, k: usize) -> RouteSet;          // top-k ≥ floor; min_hits fallback → all candidates, widened=true; always-skills appended
      pub fn score(&self, request: &str) -> Vec<(CandidateId, f32)>;     // all candidates, desc
  }
  pub const SENTINEL: &str = "need_tool";
  ```
  Tokenizer: lowercase ASCII; split on non-alphanumeric; drop tokens < 2 chars; drop stopwords; strip trailing `ing` (if len > 5) else trailing `s` (if len > 3). Document text = name + description + examples + tags + aliases (name with `_`/`-` split into tokens too). Only tools with `plan_step` and skills with `inject == OnMatch` are indexed; `Always` skills are appended to every `RouteSet` (up to `cfg.max_always_skills`), never indexed; `Never` skills are ignored.

- [ ] **Step 1: Failing tests** (mount `#[path = "../src/kernel/agent_router.rs"] pub mod agent_router;` in the shim)

```rust
mod agent_router_tests {
    use super::kernel_agentv2_host::agent_manifest::*;
    use super::kernel_agentv2_host::agent_router::*;
    fn tool(name: &str, desc: &str, ex: &[&str]) -> ToolManifest {
        ToolManifest { name: name.into(), description: desc.into(), parameters: vec![], cli_template: name.replace('_', " "), tier: ToolTier::Advisory, plan_step: true,
            examples: ex.iter().map(|s| s.to_string()).collect(), tags: vec![], aliases: vec![] }
    }
    fn cfg() -> RouterConfig { RouterConfig { k: 3, widen: 2, min_hits: 2, score_floor: 0.1, bm25_k1: 1.2, bm25_b: 0.75, max_always_skills: 1, prompt_budget_tokens: 1400, skill_body_budget_tokens: 400,
        stopwords: ["the","a","and","then","check","show","status"].iter().map(|s| s.to_string()).collect() } }
    fn skill(name: &str, inject: Inject) -> SkillPackage { SkillPackage { name: name.into(), description: "triage recent error logs".into(), examples: vec!["run the error triage workflow".into()], tags: vec![], inject, tier: ToolTier::Staged, params: vec![], cost_tokens: 50, guidance: String::new(), dag_json: "{\"steps\":[]}".into() } }
    fn tools() -> Vec<ToolManifest> { vec![
        tool("fw_status", "firewall default policy and rules", &["check the firewall", "audit firewall rules"]),
        tool("net_status", "network interfaces and routes", &["net status", "is the network up"]),
        tool("rag_query", "query the local RAG knowledge index", &["query the rag for guidelines", "search the handbook"]),
        tool("npu_status", "NPU core power and offload state", &["npu status"]),
        tool("weather", "current weather for a location", &["what is the weather"]) ] }

    #[test]
    fn tokenize_lowercases_stems_and_drops_stopwords() {
        let mut out = Vec::new();
        tokenize("Checking the Firewalls and NET_status", &cfg().stopwords, &mut out);
        assert_eq!(out, vec!["firewall".to_string(), "net".to_string()]);
    }
    #[test]
    fn route_ranks_expected_tools_first() {
        let idx = build_index(&tools(), &[], &cfg());
        let r = idx.route("check the firewall and net status, then query the rag for prostate cancer guidelines", 3);
        assert!(!r.widened);
        let names: Vec<&str> = r.tools.iter().map(|&i| tools()[i as usize].name.clone()).map(|s| Box::leak(s.into_boxed_str()) as &str).collect();
        for want in ["fw_status", "net_status", "rag_query"] { assert!(names.contains(&want), "{want} missing from {names:?}"); }
        assert!(!names.contains(&"weather"));
    }
    #[test]
    fn route_below_min_hits_falls_back_to_full_catalog() {
        let idx = build_index(&tools(), &[], &cfg());
        let r = idx.route("is the box online?", 3);
        assert!(r.widened); assert_eq!(r.tools.len(), 5);
    }
    #[test]
    fn route_appends_always_skills_and_indexes_on_match_only() {
        let skills = vec![skill("error-triage", Inject::OnMatch), skill("pinned", Inject::Always), skill("hidden", Inject::Never)];
        let idx = build_index(&tools(), &skills, &cfg());
        let r = idx.route("run the error triage workflow", 3);
        assert!(r.skills.contains(&0), "on-match skill routed"); assert!(r.skills.contains(&1), "always skill pinned"); assert!(!r.skills.contains(&2));
    }
}
```

- [ ] **Step 2: Run to verify failure.**

- [ ] **Step 3: Implement**

```rust
//! Okapi BM25 router over tool manifests and skill packages. Standard
//! retrieval-augmented tool selection: the planner sees only the top-k
//! candidates and the grammar mask is derived from the same RouteSet
//! (spec docs/superpowers/specs/2026-10-11-agent-router-skills-design.md §5).
use alloc::string::String;
use alloc::vec::Vec;
use super::agent_manifest::{Inject, RouterConfig, SkillPackage, ToolManifest};

pub const SENTINEL: &str = "need_tool";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CandidateId { Tool(u16), Skill(u16) }

#[derive(Clone, Debug, Default)]
pub struct RouteSet { pub tools: Vec<u16>, pub skills: Vec<u16>, pub widened: bool, pub scores: Vec<(CandidateId, u16)> }

struct Doc { id: CandidateId, terms: Vec<(String, u16)>, len: u16 }

pub struct Index { docs: Vec<Doc>, avg_len: f32, cfg: RouterConfig, always: Vec<u16> }

fn stem(t: &str) -> &str {
    if t.len() > 5 && t.ends_with("ing") { &t[..t.len() - 3] } else if t.len() > 3 && t.ends_with('s') && !t.ends_with("ss") { &t[..t.len() - 1] } else { t }
}

pub fn tokenize(text: &str, stopwords: &[String], out: &mut Vec<String>) {
    let mut cur = String::new();
    let flush = |cur: &mut String, out: &mut Vec<String>| {
        if cur.len() >= 2 && !stopwords.iter().any(|s| s == cur) { out.push(String::from(stem(cur))); }
        cur.clear();
    };
    for c in text.chars() {
        if c.is_ascii_alphanumeric() { cur.push(c.to_ascii_lowercase()); } else { flush(&mut cur, out); }
    }
    flush(&mut cur, out);
}

fn doc_terms(parts: &[&str], stop: &[String]) -> (Vec<(String, u16)>, u16) {
    let mut toks = Vec::new();
    for p in parts { tokenize(p, stop, &mut toks); }
    let len = toks.len() as u16;
    let mut terms: Vec<(String, u16)> = Vec::new();
    for t in toks { match terms.iter_mut().find(|(k, _)| *k == t) { Some((_, c)) => *c += 1, None => terms.push((t, 1)) } }
    (terms, len)
}

pub fn build_index(tools: &[ToolManifest], skills: &[SkillPackage], cfg: &RouterConfig) -> Index {
    let mut docs = Vec::new();
    let mut always = Vec::new();
    for (i, t) in tools.iter().enumerate() {
        if !t.plan_step { continue; }
        let mut parts: Vec<&str> = alloc::vec![t.name.as_str(), t.description.as_str()];
        parts.extend(t.examples.iter().map(String::as_str)); parts.extend(t.tags.iter().map(String::as_str)); parts.extend(t.aliases.iter().map(String::as_str));
        let (terms, len) = doc_terms(&parts, &cfg.stopwords);
        docs.push(Doc { id: CandidateId::Tool(i as u16), terms, len });
    }
    for (i, s) in skills.iter().enumerate() {
        match s.inject {
            Inject::Never => {}
            Inject::Always => { if always.len() < cfg.max_always_skills { always.push(i as u16); } }
            Inject::OnMatch => {
                let mut parts: Vec<&str> = alloc::vec![s.name.as_str(), s.description.as_str()];
                parts.extend(s.examples.iter().map(String::as_str)); parts.extend(s.tags.iter().map(String::as_str));
                let (terms, len) = doc_terms(&parts, &cfg.stopwords);
                docs.push(Doc { id: CandidateId::Skill(i as u16), terms, len });
            }
        }
    }
    let total: u32 = docs.iter().map(|d| d.len as u32).sum();
    let avg_len = if docs.is_empty() { 1.0 } else { total as f32 / docs.len() as f32 };
    Index { docs, avg_len, cfg: cfg.clone(), always }
}

impl Index {
    fn df(&self, term: &str) -> usize { self.docs.iter().filter(|d| d.terms.iter().any(|(t, _)| t == term)).count() }

    pub fn score(&self, request: &str) -> Vec<(CandidateId, f32)> {
        let mut q = Vec::new();
        tokenize(request, &self.cfg.stopwords, &mut q);
        q.dedup();
        let n = self.docs.len() as f32;
        let mut out: Vec<(CandidateId, f32)> = Vec::with_capacity(self.docs.len());
        for d in &self.docs {
            let mut s = 0.0f32;
            for term in &q {
                let Some((_, tf)) = d.terms.iter().find(|(t, _)| t == term) else { continue; };
                let df = self.df(term) as f32;
                let idf = libm::logf((n - df + 0.5) / (df + 0.5) + 1.0);
                let tf = *tf as f32;
                let norm = self.cfg.bm25_k1 * (1.0 - self.cfg.bm25_b + self.cfg.bm25_b * d.len as f32 / self.avg_len);
                s += idf * (tf * (self.cfg.bm25_k1 + 1.0)) / (tf + norm);
            }
            out.push((d.id, s));
        }
        out.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(core::cmp::Ordering::Equal));
        out
    }

    pub fn route(&self, request: &str, k: usize) -> RouteSet {
        let scored = self.score(request);
        let hits: Vec<&(CandidateId, f32)> = scored.iter().filter(|(_, s)| *s >= self.cfg.score_floor).take(k).collect();
        let mut rs = RouteSet::default();
        rs.scores = scored.iter().map(|(id, s)| (*id, (s * 100.0) as u16)).collect();
        let chosen: Vec<CandidateId> = if hits.len() < self.cfg.min_hits { rs.widened = true; self.docs.iter().map(|d| d.id).collect() } else { hits.iter().map(|(id, _)| *id).collect() };
        for id in chosen { match id { CandidateId::Tool(i) => rs.tools.push(i), CandidateId::Skill(i) => rs.skills.push(i) } }
        for &a in &self.always { if !rs.skills.contains(&a) { rs.skills.push(a); } }
        rs
    }
}
```

Register `pub mod agent_router;`.

- [ ] **Step 4: Run** → 4 PASS; bare-metal check OK.
- [ ] **Step 5: Commit** — `feat(agent): agent_router BM25 index and RouteSet`.

---

### Task 6: Author the `.agents/nexusai/` data tree

**Files:**
- Create: `.agents/nexusai/tools/*.tool.json` (42), `.agents/nexusai/skills/{net-check,error-triage,fw-audit,log-review}/SKILL.md` (names from `STARTER_SKILLS` at `agent_plan.rs:929`), `.agents/nexusai/prompts/planner/{system,schema,rules,example,layout}.md`, `.agents/nexusai/router.json`
> Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component).
- Test: `tests/kernel_unit_tests.rs` golden test (reads the tree with `std::fs` — host tests have std)

**Interfaces:**
- Consumes: Task 4 parsers, Task 5 router, `agent_plan::{PLAN_BENCH_CORPUS, PLAN_BENCH_EXPECT}`.
- Produces: the data every later task embeds.

- [ ] **Step 1: Generate the 42 tool manifests from the current table (throwaway script in the scratchpad, not committed)**

Write `$SCRATCH/gen_tools.py` that regex-reads each `ToolSpec { name: "...", cli_template: "...", tier: ToolTier::X, expect_hint: "...", desc: "...", takes_arg: b }` from `src/kernel/agent_tools.rs:70-430` and each `("alias","name")` pair from `:437-487`, and writes `.agents/nexusai/tools/<name>.tool.json` with: `description` = desc; `cli_template` = template; `tier` lowercased; `plan_step` = `not name.startswith("dag_")`; `parameters` = `{"arg": {"type": "string", "required": true}}` when `takes_arg` else `{}`; `aliases` = the pairs targeting this name; `examples` = `[]`; `tags` = `[]`. Run it once, then delete it.
> Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component).

- [ ] **Step 2: Hand-author `examples` and `tags` for every manifest**

For each manifest add 2–4 `examples` phrased the way an operator speaks (the retrieval signal) and 1–3 `tags`. The ten bench requests must be covered: e.g. `fw_status` examples `["check the firewall", "audit the firewall rules", "what is the default firewall policy"]`, `rag_query` `["query the rag for guidelines", "search the knowledge base", "summarize what the handbook says"]`, `agent_workflow_log` `["review the recent logs", "show recent log entries"]`, `agent_journal` `["journal anything suspicious", "write a journal note"]`, `agent_workflow_scan` `["run a threat scan", "scan for threats"]`, `agent_status` `["show agent status"]`, `llm_status` `["check llm status", "report decode speed"]`, `npu_status` `["check npu status"]`, `storage_status` `["show storage status", "disk usage"]`, `sshd_status` `["check sshd status", "is ssh running"]`, `rag_graph_show` `["search the knowledge graph for psa screening", "show related terms"]`, `wifi_status` `["check wifi status", "wifi connectivity"]`, `net_status` `["check net status", "report connectivity"]`, `agent_workflow_triage` `["run the error triage workflow", "triage errors and summarize"]`.

- [ ] **Step 3: Write the four skill packages**

`.agents/nexusai/skills/net-check/SKILL.md`:

```markdown
---
name: net-check
description: Check Wi-Fi then wired network status and report connectivity
examples:
  - check connectivity
  - is the network up
tags: [network, wifi]
inject: on-match
tier: staged
cost_tokens: 80
---
Run both checks; report link state before routes.

```json
{"name":"net-check","steps":[{"id":"wifi","cmd":"wifi_status"},{"id":"net","cmd":"net_status","needs":["wifi"]}]}
```
```

Do the same for the other three, copying each JSON manifest verbatim from `STARTER_SKILLS` and writing a one-line `description`, 2 `examples`, `cost_tokens` ≥ `len(body)/4`.

- [ ] **Step 4: Write the templates and `router.json`**

Move the text of `build_plan_prompt_static_prefix` (`agent_plan.rs:1138-1229`) into `system.md` (identity + protocol paragraph), `schema.md` (the "Schema (exact):" block and step rules), `rules.md` (the current rules list plus the skill-invocation rule from `agent_plan.rs:1250`). `example.md` = the fenced EXAMPLE from `agent_plan.rs:996` with the two catalog lines replaced by `{{tool_1}}` / `{{tool_2}}` and the request words by `{{request_words}}`. `layout.md`:

```
{{system}}

{{schema}}

{{rules}}

{{example}}

Tools:
{{tools}}

Skills:
{{skills}}

Request:
{{request}}
```

(`Request:\n` must stay literal — `PLAN_PROMPT_REQUEST_MARKER` at `agent_plan.rs:1371` and `plan_prompt_stable_prefix_bytes` depend on `"\n\nRequest:\n"`.)

`router.json`:

```json
{"k":8,"widen":2,"min_hits":2,"score_floor":0.5,"bm25_k1":1.2,"bm25_b":0.75,"max_always_skills":2,"prompt_budget_tokens":1400,"skill_body_budget_tokens":400,
 "stopwords":["the","a","an","and","or","then","please","show","me","check","status","report","run","what","is","for","of","to","it","my","find","you"]}
```

(`status` and `check` are stopwords on purpose: they appear in most tool names and would flatten BM25; the bench still routes because every expected tool has distinctive terms in `examples`.)

- [ ] **Step 5: Golden routing test**

```rust
mod agent_router_golden {
    use super::kernel_agentv2_host::{agent_manifest::*, agent_plan, agent_router::*};
    fn load_tree() -> (Vec<ToolManifest>, Vec<SkillPackage>, RouterConfig) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".agents/nexusai");
        let mut tools = Vec::new();
        for e in std::fs::read_dir(root.join("tools")).unwrap() {
            let p = e.unwrap().path();
            tools.push(parse_tool(&std::fs::read_to_string(&p).unwrap()).unwrap_or_else(|err| panic!("{}: {:?}", p.display(), err)));
        }
        tools.sort_by(|a, b| a.name.cmp(&b.name));
        let mut skills = Vec::new();
        for e in std::fs::read_dir(root.join("skills")).unwrap() {
            let dir = e.unwrap().path(); let name = dir.file_name().unwrap().to_str().unwrap().to_string();
            skills.push(parse_skill(&name, &std::fs::read_to_string(dir.join("SKILL.md")).unwrap()).unwrap_or_else(|err| panic!("{}: {:?}", name, err)));
        }
        let cfg = parse_router_config(&std::fs::read_to_string(root.join("router.json")).unwrap()).unwrap();
        (tools, skills, cfg)
    }
    #[test]
    fn nexusai_tree_validates_and_has_42_tools() { let (t, s, _) = load_tree(); assert_eq!(t.len(), 42); assert_eq!(s.len(), 4); }
    #[test]
    fn bench_expectations_are_all_routed_in_top_k() {
        let (tools, skills, cfg) = load_tree();
        let idx = build_index(&tools, &skills, &cfg);
        for (i, req) in agent_plan::PLAN_BENCH_CORPUS.iter().enumerate() {
            let rs = idx.route(req, cfg.k);
            let names: Vec<&str> = rs.tools.iter().map(|&t| tools[t as usize].name.as_str()).collect();
            for clause in agent_plan::PLAN_BENCH_EXPECT[i] {
                assert!(clause.iter().any(|want| names.contains(want)), "bench {} {:?}: none of {:?} in {:?} (widened={})", i + 1, req, clause, names, rs.widened);
            }
            assert!(!rs.widened, "bench {} fell back to full catalog", i + 1);
        }
    }
    #[test]
    fn planner_templates_validate() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(".agents/nexusai/prompts/planner");
        for (file, key) in [("system.md","planner.system"),("schema.md","planner.schema"),("rules.md","planner.rules"),("example.md","planner.example"),("layout.md","planner.layout")] {
            let text = std::fs::read_to_string(root.join(file)).unwrap();
            super::kernel_agentv2_host::plan_template::validate(key, &text, 16 * 1024).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        }
    }
}
```

- [ ] **Step 6: Run** `cargo test --locked --target host-tuple --test kernel_unit_tests agent_router_golden`. Iterate on `examples`/`stopwords` until all 3 PASS — this is the step that makes `routed-out = 0` true by construction.
- [ ] **Step 7: Commit** — `feat(agent): .agents/nexusai data tree — 42 tool manifests, 4 skills, planner templates, router.json`.

---

### Task 7: Seed bundle — packer, schema, `build.rs` embedding, `agentic_seed` reader/installer

**Files:**
- Create: `tools/build_agentic_bundle.py`, `tools/agentic_schema.json`, `src/kernel/agentic_seed.rs`, `tests/fixtures/agentic/{tree/..., seed.bin}`
- Modify: `build.rs`, `Makefile` (`build:` recipe and a `lint-agentic` target), `src/kernel/mod.rs`, `tests/real_modules.rs` (FS-backed installer test using `support_fs_mem`)

**Interfaces:**
- Produces:
  ```rust
  pub const SEED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agentic_seed.bin"));
  pub struct Entry<'a> { pub path: &'a str, pub bytes: &'a [u8] }
  pub enum SeedError { BadMagic, Truncated, BadHash, BadUtf8 }
  pub fn entries(seed: &[u8]) -> Result<Vec<Entry<'_>>, SeedError>;
  pub fn lookup<'a>(seed: &'a [u8], path: &str) -> Option<&'a [u8]>;
  pub enum InstallOutcome { Written, Refreshed, KeptOperatorEdit, Unchanged }
  pub fn install_entry(root: &str, e: &Entry<'_>, write: &dyn Fn(&str, &[u8]) -> bool, read: &dyn Fn(&str, &mut [u8]) -> Option<usize>) -> InstallOutcome;
  pub fn install_all(root: &str) -> (usize, usize, usize);   // (written, refreshed, kept) using kernel::fs
  pub fn sha_hex(bytes: &[u8]) -> String;                     // lower-hex SHA-256 via kernel::crypto::sha256
  ```
  Archive format `NXAS1`: magic `b"NXAS1\0"`, `u32le count`, entries `[u16le path_len, path, u32le len, bytes]`, trailer 32-byte SHA-256 over everything before it. Paths are relative (`tools/fw_status.tool.json`, `skills/net-check/SKILL.md`, `prompts/planner/system.md`, `router.json`).
  Installer rule per entry at `<root>/<path>` with sidecar `<root>/<path>.seed-sha`: file absent → write both (`Written`); sidecar present and equals `sha_hex(seed bytes)` and file bytes equal → `Unchanged`; sidecar present and equals sha of **the on-disk file** (i.e. an older unmodified seed copy) → overwrite both (`Refreshed`); otherwise → `KeptOperatorEdit`.
  > Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component); seed markers are lines in ONE file `/etc/agentic/.seed-shas` (`<sha256-hex> <relative path>`), not per-file `<file>.seed-sha` sidecars.

- [ ] **Step 1: Write the Python packer + schema and a fixture**

`tools/agentic_schema.json` (JSON-Schema-lite the Rust validator mirrors):

```json
{"tool": {"required": ["name","description","cli_template","tier"], "optional": ["parameters","plan_step","examples","tags","aliases"], "tier": ["advisory","staged","full"], "max_bytes": 2048, "max_count": 128},
 "skill": {"required": ["name","description","cost_tokens"], "optional": ["examples","tags","inject","tier","params"], "inject": ["always","on-match","never"], "max_bytes": 65536},
 "router": {"required": ["k","widen","min_hits","score_floor","bm25_k1","bm25_b","max_always_skills","prompt_budget_tokens","skill_body_budget_tokens","stopwords"],
            "ranges": {"k":[1,32],"widen":[1,4],"max_always_skills":[0,8],"score_floor":[0,100],"bm25_k1":[0,3],"bm25_b":[0,1],"prompt_budget_tokens":[64,8192],"skill_body_budget_tokens":[64,8192]}},
 "templates": {"planner.layout": {"allowed": ["system","schema","rules","example","tools","skills","request"], "required": ["request"]}, "planner.example": {"allowed": ["tool_1","tool_2","request_words"]}, "planner.system": {"allowed": []}, "planner.schema": {"allowed": []}, "planner.rules": {"allowed": []}}}
```

`tools/build_agentic_bundle.py` (argparse: `--source .agents/nexusai --output <file> [--check]`): walk `tools/*.tool.json` (validate against schema: keys, tier, size, `{arg}`↔`parameters` rule, name regex `^[a-z0-9][a-z0-9_-]{0,31}$`, alias collisions, count ≤128), `skills/*/SKILL.md` (frontmatter via a tiny parser mirroring Task 2's subset — use `yaml` only if present, else the built-in subset; dir name == `name`; `cost_tokens >= len(body)//4`; exactly one ```` ```json ```` block; `json.loads` it and require `steps` list), `prompts/planner/*.md` (placeholder rules from schema), `router.json` (ranges). On any error print `path: message` and exit 2. Otherwise write the `NXAS1` archive (sorted paths, `hashlib.sha256` trailer) and print `agentic bundle: N entries, M bytes, sha256=…`. `--check` validates without writing.
> Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component); the name regex is `^[a-z0-9][a-z0-9_-]{0,23}$` (aliases keep `{0,31}`).

Fixture: `tests/fixtures/agentic/tree/` with 2 tools, 1 skill, the 5 templates, `router.json`; run the packer once to produce `tests/fixtures/agentic/seed.bin` and commit both. Add `tests/python/test_build_agentic_bundle.py` (unittest): packs the fixture tree to a temp file and asserts byte-equality with `seed.bin`; a tree with `cost_tokens: 1` exits 2.

- [ ] **Step 2: Failing Rust tests** (mount `#[path = "../src/kernel/agentic_seed.rs"] mod kernel_agentic_seed;` in kernel_unit_tests — the reader is pure; `install_entry` takes closures so it is testable without FS)

```rust
mod agentic_seed_tests {
    use super::kernel_agentic_seed::*;
    const SEED: &[u8] = include_bytes!("fixtures/agentic/seed.bin");
    #[test]
    fn seed_lists_entries_and_verifies_hash() {
        let es = entries(SEED).unwrap();
        assert!(es.iter().any(|e| e.path == "router.json"));
        assert!(lookup(SEED, "prompts/planner/layout.md").unwrap().windows(11).any(|w| w == b"{{request}}"));
        let mut bad = SEED.to_vec(); let n = bad.len(); bad[n - 1] ^= 1;
        assert!(matches!(entries(&bad), Err(SeedError::BadHash)));
        assert!(matches!(entries(b"NOPE"), Err(SeedError::BadMagic)));
    }
    #[test]
    fn seed_install_keeps_operator_edit() {
        use std::cell::RefCell; use std::collections::HashMap;
        let disk: RefCell<HashMap<String, Vec<u8>>> = RefCell::new(HashMap::new());
        let write = |p: &str, b: &[u8]| { disk.borrow_mut().insert(p.to_string(), b.to_vec()); true };
        let read = |p: &str, out: &mut [u8]| disk.borrow().get(p).map(|v| { let n = v.len().min(out.len()); out[..n].copy_from_slice(&v[..n]); n });
        let e = Entry { path: "router.json", bytes: b"{\"k\":8}" };
        assert!(matches!(install_entry("/etc/agentic", &e, &write, &read), InstallOutcome::Written));
        assert!(matches!(install_entry("/etc/agentic", &e, &write, &read), InstallOutcome::Unchanged));
        // operator edits the file; sidecar still names the old seed hash
        disk.borrow_mut().insert("/etc/agentic/router.json".into(), b"{\"k\":4}".to_vec());
        let newer = Entry { path: "router.json", bytes: b"{\"k\":9}" };
        assert!(matches!(install_entry("/etc/agentic", &newer, &write, &read), InstallOutcome::KeptOperatorEdit));
        assert_eq!(disk.borrow()["/etc/agentic/router.json"], b"{\"k\":4}");
        // unmodified old seed copy gets refreshed
        disk.borrow_mut().insert("/etc/agentic/router.json".into(), b"{\"k\":8}".to_vec());
        assert!(matches!(install_entry("/etc/agentic", &newer, &write, &read), InstallOutcome::Refreshed));
        assert_eq!(disk.borrow()["/etc/agentic/router.json"], b"{\"k\":9}");
    }
}
```

- [ ] **Step 3: Implement `agentic_seed.rs`**

```rust
//! Compiled-in agent data (tools, skills, planner templates, router.json)
//! packed by tools/build_agentic_bundle.py and overlaid onto /etc/agentic at
//! boot. Boards wipe the filesystem every boot (see handbook.rs), so defaults
//! must travel in the image; operator edits are detected by the per-file
//! `.seed-sha` marker and are never clobbered.
use alloc::string::String;
use alloc::vec::Vec;

pub const SEED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/agentic_seed.bin"));
const MAGIC: &[u8] = b"NXAS1\0";

pub struct Entry<'a> { pub path: &'a str, pub bytes: &'a [u8] }
#[derive(Debug, PartialEq, Eq)] pub enum SeedError { BadMagic, Truncated, BadHash, BadUtf8 }
#[derive(Debug, PartialEq, Eq)] pub enum InstallOutcome { Written, Refreshed, KeptOperatorEdit, Unchanged }

fn u16le(b: &[u8]) -> Option<u16> { Some(u16::from_le_bytes([*b.first()?, *b.get(1)?])) }
fn u32le(b: &[u8]) -> Option<u32> { Some(u32::from_le_bytes([*b.first()?, *b.get(1)?, *b.get(2)?, *b.get(3)?])) }

pub fn sha_hex(bytes: &[u8]) -> String {
    let d = crate::kernel::crypto::sha256(bytes);
    let mut s = String::with_capacity(64);
    for b in d { let _ = core::fmt::write(&mut s, format_args!("{:02x}", b)); }
    s
}

pub fn entries(seed: &[u8]) -> Result<Vec<Entry<'_>>, SeedError> {
    if !seed.starts_with(MAGIC) { return Err(SeedError::BadMagic); }
    if seed.len() < MAGIC.len() + 4 + 32 { return Err(SeedError::Truncated); }
    let (body, trailer) = seed.split_at(seed.len() - 32);
    if crate::kernel::crypto::sha256(body) != trailer { return Err(SeedError::BadHash); }
    let mut i = MAGIC.len();
    let count = u32le(&body[i..]).ok_or(SeedError::Truncated)? as usize; i += 4;
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        let pl = u16le(&body[i..]).ok_or(SeedError::Truncated)? as usize; i += 2;
        let path = core::str::from_utf8(body.get(i..i + pl).ok_or(SeedError::Truncated)?).map_err(|_| SeedError::BadUtf8)?; i += pl;
        let len = u32le(&body[i..]).ok_or(SeedError::Truncated)? as usize; i += 4;
        let bytes = body.get(i..i + len).ok_or(SeedError::Truncated)?; i += len;
        out.push(Entry { path, bytes });
    }
    Ok(out)
}

pub fn lookup<'a>(seed: &'a [u8], path: &str) -> Option<&'a [u8]> {
    entries(seed).ok()?.into_iter().find(|e| e.path == path).map(|e| e.bytes)
}

pub fn install_entry(root: &str, e: &Entry<'_>, write: &dyn Fn(&str, &[u8]) -> bool, read: &dyn Fn(&str, &mut [u8]) -> Option<usize>) -> InstallOutcome {
    let file = alloc::format!("{}/{}", root, e.path);
    let marker = alloc::format!("{}.seed-sha", file);
    let seed_sha = sha_hex(e.bytes);
    let mut cur = alloc::vec![0u8; e.bytes.len().max(65536)];
    let Some(n) = read(&file, &mut cur) else {
        write(&file, e.bytes); write(&marker, seed_sha.as_bytes()); return InstallOutcome::Written;
    };
    let on_disk = &cur[..n];
    let mut mk = [0u8; 64];
    let marker_val = read(&marker, &mut mk).and_then(|m| core::str::from_utf8(&mk[..m]).ok()).map(String::from);
    match marker_val {
        Some(m) if m == seed_sha && on_disk == e.bytes => InstallOutcome::Unchanged,
        Some(m) if m == sha_hex(on_disk) => { write(&file, e.bytes); write(&marker, seed_sha.as_bytes()); InstallOutcome::Refreshed }
        _ => InstallOutcome::KeptOperatorEdit,
    }
}

pub fn install_all(root: &str) -> (usize, usize, usize) {
    let (mut w, mut r, mut k) = (0, 0, 0);
    let Ok(es) = entries(SEED) else { return (0, 0, 0); };
    let write = |p: &str, b: &[u8]| -> bool {
        if let Some(dir) = p.rfind('/') { let _ = crate::kernel::fs::create_dir_path(&p[..dir]); }
        crate::kernel::fs::upsert_file_path(p, b).is_ok()
    };
    let read = |p: &str, out: &mut [u8]| -> Option<usize> { crate::kernel::fs::read_file_path(p, out).ok() };
    for e in &es {
        match install_entry(root, e, &write, &read) { InstallOutcome::Written => w += 1, InstallOutcome::Refreshed => r += 1, InstallOutcome::KeptOperatorEdit => k += 1, InstallOutcome::Unchanged => {} }
    }
    (w, r, k)
}
```
> Superseded by ruling (2026-10-11, Task 8 fix round): seed markers are lines in ONE file `/etc/agentic/.seed-shas` (`<sha256-hex> <relative path>`), not per-file `<file>.seed-sha` sidecars (see `agentic_seed::MARKER_FILE`).

For the host test crate, `crate::kernel::crypto::sha256` must resolve: mount via the `real_modules.rs` style re-export, or in kernel_unit_tests add `mod kernel { pub mod crypto { pub fn sha256(d: &[u8]) -> [u8; 32] { use sha2::Digest; sha2::Sha256::digest(d).into() } } pub mod fs { /* unused in pure tests */ } }` only if no `mod kernel` shim already exists in that crate — check first with `grep -n "^mod kernel" tests/kernel_unit_tests.rs`; if one exists, add `crypto` inside it. (`sha2` is already a dev/host dependency because `build.rs` uses it; if it is not in `[dev-dependencies]`, add `sha2 = "0.10"` there.)

- [ ] **Step 4: `build.rs` and Makefile**

In `build.rs` add, next to `generate_mali_blobs`:

```rust
fn generate_agentic_seed(out_dir: &Path) {
    println!("cargo:rerun-if-changed=.agents/nexusai");
    println!("cargo:rerun-if-changed=tools/build_agentic_bundle.py");
    println!("cargo:rerun-if-env-changed=AGENTIC_SEED_SHA256");
    let out = out_dir.join("agentic_seed.bin");
    let py = std::env::var("PYTHON").unwrap_or_else(|_| "python3".into());
    let status = std::process::Command::new(py).args(["tools/build_agentic_bundle.py", "--source", ".agents/nexusai", "--output"]).arg(&out).status()
        .expect("python3 is required to pack .agents/nexusai (tools/build_agentic_bundle.py)");
    assert!(status.success(), "agentic bundle validation failed — see errors above");
    let bytes = std::fs::read(&out).unwrap();
    let got = hex_lower(&sha2::Sha256::digest(&bytes));
    match std::env::var("AGENTIC_SEED_SHA256") {
        Ok(want) if !want.trim().is_empty() => assert!(got == want.trim(), "agentic seed hash {got} != pinned {want}"),
        _ => println!("cargo:warning=agentic seed UNPINNED (sha256={got}); set AGENTIC_SEED_SHA256 to pin"),
    }
}
```

Call it from `main()` where `generate_mali_blobs` is called. The pin is deliberately optional (the tree changes often during development); release images pin it in the Makefile the way `MALI_CSFFW_SHA256` is (`AGENTIC_SEED_SHA256 ?=` + `export`), updated by the release checklist.

Makefile: add `lint-agentic: ## validate .agents/nexusai without building` → `@$(PYTHON) tools/build_agentic_bundle.py --source .agents/nexusai --check`; add it to the existing lint aggregate target; add `tests/python/test_build_agentic_bundle.py` to `test-python`.

Register `pub mod agentic_seed;` in `mod.rs`.

- [ ] **Step 5: Run** — `python3 tools/build_agentic_bundle.py --source .agents/nexusai --check`; `python3 -m unittest tests/python/test_build_agentic_bundle.py`; `cargo test --locked --target host-tuple --test kernel_unit_tests agentic_seed`; `cargo check --target aarch64-unknown-none --no-default-features`. All green.
- [ ] **Step 6: Commit** — `feat(agent): agentic seed bundle — packer, schema, build.rs embed, boot installer`.

---

### Task 8: `agent_registry` — runtime store replacing `TOOLS`/`ALIASES`/`agent_tool_db`

**Files:**
- Create: `src/kernel/agent_registry.rs`
- Modify: `src/kernel/agent_tools.rs` (keep `find`, `render_command`, `sanitize_arg`, `render_deny_list` as façades; delete `TOOLS`, `ALIASES`, `CATALOG_BUDGET_BYTES`, `plan_step_forbidden`, `render_catalog`, `render_catalog_filtered`, `is_stopword`), `src/kernel/agent_plan.rs:958` (uses `is_stopword` — switch to `agent_registry::config().stopwords`), delete `src/kernel/agent_tool_db.rs`, `src/kernel/mod.rs`, `src/main.rs:3287-3350`, `src/kernel/cli.rs` callers listed in the investigation (2965, 2968, 3053, 3274, 21198-21212, 22077-22085, 27981, 37027, 37206-37300 `handle_agent_tool_command`, 37261)
- Test: `tests/kernel_unit_tests.rs` (`kernel_agentv2_host` shim: replace `agent_tool_db` mount with `agent_registry`; existing tests at :41000, :41999, :42027, :42364, :42488, :42810 that reference `TOOLS`/`agent_tool_db` are rewritten against the registry)

**Interfaces:**
- Produces:
  ```rust
  pub struct Registry { pub tools: Vec<ToolManifest>, pub skills: Vec<SkillPackage>, pub config: RouterConfig, pub index: Option<agent_router::Index>, pub generation: u64 }
  static REGISTRY: Mutex<Option<Registry>>;
  pub fn load_from_fs(root: &str) -> Result<(usize, usize), &'static str>;   // reads /etc/agentic/{tools,skills,router.json}; builds index; bumps generation
  pub fn with<R>(f: impl FnOnce(&Registry) -> R) -> Option<R>;
  pub fn generation() -> u64;
  pub fn find_tool(name: &str) -> Option<ToolManifest>;                      // exact name, then aliases (replaces agent_tools::find)
  pub fn tool_names(plan_step_only: bool) -> Vec<String>;
  pub fn skill_names() -> Vec<String>;
  pub fn skill_dag(name: &str) -> Option<String>;                             // replaces agent_skills::dag_skill_get for planner expansion
  pub fn route(request: &str, k_override: Option<usize>) -> Option<RouteSet>;
  pub fn upsert_tool(t: ToolManifest) -> Result<(), &'static str>;            // writes /etc/agentic/tools/<name>.tool.json, clears sidecar, rebuilds
  pub fn remove_tool(name: &str) -> Result<(), &'static str>;
  pub fn upsert_skill(name: &str, markdown: &str) -> Result<(), &'static str>;// validates with parse_skill, writes SKILL.md
  pub fn remove_skill(name: &str) -> Result<(), &'static str>;
  pub fn set_config(json: &str) -> Result<(), &'static str>;
  pub const ROOT: &str = "/etc/agentic";
  ```
  > Superseded by ruling (2026-10-11, Task 8 fix round): tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component); `upsert_tool` drops the file's `.seed-shas` line.
  Name collision rule: a tool name or alias may not equal another tool's name/alias or a skill name (`"name collision"`).

- [ ] **Step 1: Failing tests** (pure parts: collision rule, `find_tool` alias resolution, `tool_names`; mount with the fixture tree loaded via a `load_from_entries(&[Entry])` helper so no FS is needed)

```rust
mod agent_registry_tests {
    use super::kernel_agentv2_host::{agent_manifest::*, agent_registry::*};
    fn t(name: &str, aliases: &[&str]) -> ToolManifest { ToolManifest { name: name.into(), description: "d".into(), parameters: vec![], cli_template: "x".into(), tier: ToolTier::Full, plan_step: true, examples: vec![], tags: vec![], aliases: aliases.iter().map(|s| s.to_string()).collect() } }
    #[test]
    fn registry_resolves_aliases_and_rejects_collisions() {
        let cfg = parse_router_config(r#"{"k":8,"widen":2,"min_hits":2,"score_floor":0.5,"bm25_k1":1.2,"bm25_b":0.75,"max_always_skills":2,"prompt_budget_tokens":1400,"skill_body_budget_tokens":400,"stopwords":["the"]}"#).unwrap();
        let mut r = Registry::new(cfg);
        r.insert_tool(t("fw_status", &["firewall_status"])).unwrap();
        assert_eq!(r.find("firewall_status").unwrap().name, "fw_status");
        assert_eq!(r.insert_tool(t("other", &["fw_status"])), Err("name collision"));
        assert_eq!(r.insert_tool(t("firewall_status", &[])), Err("name collision"));
    }
}
```

(`Registry::new`, `insert_tool`, `find` are the pure inner methods the global functions wrap.)

- [ ] **Step 2: Run to verify failure.**
- [ ] **Step 3: Implement** `agent_registry.rs` with `Registry::{new, insert_tool, insert_skill, find, rebuild_index}` as pure methods, FS I/O only in the `load_from_fs` / `upsert_*` / `remove_*` wrappers (use `kernel::fs::{list_dir, resolve_path, read_file_path, upsert_file_path, delete_path, create_dir_path, DirListEntry}` exactly as `main.rs:3305-3350` does today; skills are directories — list `ROOT/skills`, then read `<dir>/SKILL.md`). `generation` increments on every mutation; `index = Some(build_index(&tools, &skills, &config))` after each.
- [ ] **Step 4: Rewire callers**
  - `agent_tools.rs`: `pub fn find(name) -> Option<ToolManifest>` → `agent_registry::find_tool`; `render_command(spec: &ToolManifest, arg)` keeps the `{arg}` substitution + `sanitize_arg`; `render_deny_list` iterates `agent_registry::with(|r| r.tools.iter().filter(|t| !t.plan_step))`.
  - `main.rs`: replace the inline tool-DB loader and `STARTER_SKILLS` seeding with
    ```rust
    boot_module_step(&mut uart, "nexusai: installing agentic seed", 74);
    let (w, r, k) = kernel::agentic_seed::install_all(kernel::agent_registry::ROOT);
    // print "nexusai: agentic seed written=W refreshed=R kept=K"
    match kernel::agent_registry::load_from_fs(kernel::agent_registry::ROOT) { Ok((t, s)) => /* "nexusai: agent registry T tools S skills" */, Err(e) => /* "nexusai: agent registry FAILED: e" */ }
    ```
  - `cli.rs` `handle_agent_tool_command`: `add|edit <name> <json>` → `agent_manifest::parse_tool` then `agent_registry::upsert_tool`; `rm` → `remove_tool`; `list|show` from the registry (`tool_to_json` for `show`). `agent skill add|edit <name>` now takes `SKILL.md` text (the console's existing multi-line `save` capture) → `upsert_skill`; `agent skill run` reads `skill_dag`.
  - `expand_skill_steps` call sites pass `&|name| agent_registry::skill_dag(name)`.
  - Delete `agent_tool_db.rs`, remove `pub mod agent_tool_db;`, delete `STARTER_SKILLS` and `agent_plan.rs:958`'s `is_stopword` use.
- [ ] **Step 5: Run** full host tests + `cargo check` for `aarch64-unknown-none --no-default-features` **and** `--features agentic-os` (the registry is used under both). Fix the rewritten legacy tests until green.
- [ ] **Step 6: Commit** — `refactor(agent): agent_registry replaces TOOLS/ALIASES/agent_tool_db/STARTER_SKILLS`.

---

### Task 9: Planner prompt from templates (`prompts.rs` keys + `build_current_plan_prompt`)

**Files:**
- Modify: `src/kernel/prompts.rs` (`PROMPT_CATALOG` + `get` fallback + `set` validation), `src/kernel/cli.rs:21195-21260` (`build_current_plan_prompt`), `:21270-21283` (`prewarm_plan_kv_inner`), `:22077-22088`, `:21062` (`PLAN_EXTRA_RULES_PATH` removed), `:21077` (`CONSOLE_PLAN_LOCAL_MAX_TOOLS` removed), `:21079` (`CONSOLE_PLAN_SYSTEM_INSTR` removed; remote path uses `prompts::get("planner.system") + get("planner.schema")`), `:523` + `:35755` (`AGENT_PLAN_CATALOG_FULL` / `agent plan-catalog` removed), `src/kernel/agent_plan.rs:996,1087-1264` (prompt builders deleted; keep `PLAN_PROMPT_REQUEST_MARKER` and `plan_prompt_stable_prefix_bytes`)
- Test: `tests/real_modules.rs` (prompts store is already mounted there — check `grep -n prompts tests/real_modules.rs`; add if missing), `tests/kernel_unit_tests.rs` (pure assembly function)

**Interfaces:**
- Produces (in a new pure fn in `plan_template.rs` so it is host-testable):
  ```rust
  pub struct PromptParts<'a> { pub system: &'a str, pub schema: &'a str, pub rules: &'a str, pub example: &'a str, pub layout: &'a str }
  pub struct Candidate<'a> { pub name: &'a str, pub line: String /* "name (+arg) — desc" or "skill name — desc" */, pub body: &'a str /* skill guidance or "" */ }
  pub fn assemble(parts: &PromptParts, tools: &[Candidate], skills: &[Candidate], request: &str, prompt_budget_tokens: usize, skill_body_budget_tokens: usize, out: &mut String) -> Result<(), TemplateError>;
  ```
  Budget algorithm: render fixed sections first; add tool lines in rank order while `est_tokens(out.len())` ≤ budget; then skill lines; then skill bodies while within `skill_body_budget_tokens`; lowest-ranked dropped first; `{{tool_1}}`/`{{tool_2}}` = first two tool names (or `""`); `{{request_words}}` = first four request tokens joined by space.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn assemble_respects_budget_and_keeps_request_marker() {
    use super::kernel_plan_template::*;
    let parts = PromptParts { system: "SYS", schema: "SCHEMA", rules: "RULES", example: "EX {{tool_1}} {{tool_2}} {{request_words}}", layout: "{{system}}\n{{schema}}\n{{rules}}\n{{example}}\nTools:\n{{tools}}\nSkills:\n{{skills}}\n\nRequest:\n{{request}}" };
    let tools: Vec<Candidate> = (0..20).map(|i| Candidate { name: Box::leak(format!("t{i}").into_boxed_str()), line: format!("t{i} — tool number {i} with a long description"), body: "" }).collect();
    let skills = vec![Candidate { name: "s1", line: "skill s1 — desc".into(), body: "GUIDANCE" }];
    let mut out = String::new();
    assemble(&parts, &tools, &skills, "check the firewall please", 80, 10, &mut out).unwrap();
    assert!(out.contains("\n\nRequest:\ncheck the firewall please"));
    assert!(out.contains("EX t0 t1 check the firewall please"));
    assert!(out.contains("t0 —") && !out.contains("t19 —"), "lowest-ranked tools dropped first");
    assert!(!out.contains("GUIDANCE"), "skill body over its budget is omitted");
}
```

- [ ] **Step 2: Run to verify failure.**
- [ ] **Step 3: Implement** `assemble` in `plan_template.rs`; in `prompts.rs` add five `PromptDef { name: "planner.system", default: "", description: "Planner identity and ANSWER/PLAN protocol (seeded from .agents/nexusai/prompts/planner/system.md)" }` etc., and change `get()` so that when there is no override and `default` is empty it returns `core::str::from_utf8(agentic_seed::lookup(agentic_seed::SEED, "prompts/planner/<suffix>.md")).unwrap_or("")`; in `set()` call `plan_template::validate(name, text, PROMPT_MAX_BYTES)` when `name.starts_with("planner.")` and map the error to a static str (`"unknown placeholder"`, `"layout must contain {{request}}"`, `"over budget"`). Rewrite `build_current_plan_prompt(request, out)`:

```rust
fn build_current_plan_prompt(request: &str, out: &mut alloc::string::String) -> Option<kernel::agent_router::RouteSet> {
    let rs = kernel::agent_registry::route(request, None)?;
    let (system, schema, rules, example, layout) = (kernel::prompts::get("planner.system"), kernel::prompts::get("planner.schema"), kernel::prompts::get("planner.rules"), kernel::prompts::get("planner.example"), kernel::prompts::get("planner.layout"));
    kernel::agent_registry::with(|r| {
        let tools: alloc::vec::Vec<_> = rs.tools.iter().map(|&i| { let t = &r.tools[i as usize]; kernel::plan_template::Candidate { name: &t.name, line: alloc::format!("{}{} — {}", t.name, if t.takes_arg() { " (+arg)" } else { "" }, t.description), body: "" } }).collect();
        let skills: alloc::vec::Vec<_> = rs.skills.iter().map(|&i| { let s = &r.skills[i as usize]; kernel::plan_template::Candidate { name: &s.name, line: alloc::format!("skill {} — {}", s.name, s.description), body: &s.guidance } }).collect();
        kernel::plan_template::assemble(&kernel::plan_template::PromptParts { system: &system, schema: &schema, rules: &rules, example: &example, layout: &layout }, &tools, &skills, request, r.config.prompt_budget_tokens, r.config.skill_body_budget_tokens, out).ok()
    })??;
    Some(rs)
}
```

Callers that only need the prompt ignore the returned `RouteSet`; Task 11 uses it. `prewarm_plan_kv_inner` and the `:22077` site call the same function.

- [ ] **Step 4: Run** host tests; `cargo check` both feature sets; `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`.
- [ ] **Step 5: Commit** — `feat(agent): planner prompt assembled from seeded templates; remove prompt literals and catalog toggle`.

---

### Task 10: Grammar mask from the `RouteSet`

**Files:**
- Modify: `src/kernel/llm_engine.rs:547-561` (`plan_catalog_tool_names`), `:10181` (`ensure_plan_classifier_mask`), `:1262` (`PlanClassifierMask.tool_db_generation` → `route_generation`), `:11464-11474` (`plan_tool_names` for `PlanCursor`), `src/kernel/agent_router.rs` (global current route)
- Test: `tests/kernel_unit_tests.rs` (pure: name-set derivation), existing `plan_grammar` tests still pass

**Interfaces:**
- Produces in `agent_router.rs`:
  ```rust
  static CURRENT: Mutex<Option<(RouteSet, u64)>>;             // (route, generation)
  pub fn set_current(rs: RouteSet) -> u64;                   // bumps and returns generation
  pub fn clear_current();
  pub fn current_generation() -> u64;
  pub fn mask_names(rs: &RouteSet, tools: &[ToolManifest], skills: &[SkillPackage]) -> Vec<String>;   // routed tool names + "skill" + routed skill names + SENTINEL
  pub fn current_mask_names() -> Vec<String>;                // via agent_registry::with; empty if no route set
  ```

- [ ] **Step 1: Failing test**

```rust
#[test]
fn mask_names_are_exactly_routeset_plus_skill_and_sentinel() {
    use super::kernel_agentv2_host::{agent_manifest::*, agent_router::*};
    let mk = |name: &str| ToolManifest { name: name.into(), description: "d".into(), parameters: vec![], cli_template: "x".into(), tier: ToolTier::Advisory, plan_step: true, examples: vec![], tags: vec![], aliases: vec![] };
    let tools = vec![mk("fw_status"), mk("net_status"), mk("weather")];
    let skills = vec![SkillPackage { name: "error-triage".into(), description: "d".into(), examples: vec![], tags: vec![], inject: Inject::OnMatch, tier: ToolTier::Staged, params: vec![], cost_tokens: 50, guidance: String::new(), dag_json: "{\"steps\":[]}".into() }];
    let rs = RouteSet { tools: vec![0, 1], skills: vec![0], widened: false, scores: vec![] };
    let mut names = mask_names(&rs, &tools, &skills); names.sort();
    assert_eq!(names, vec!["error-triage".to_string(), "fw_status".into(), "need_tool".into(), "net_status".into(), "skill".into()]);
}
```

- [ ] **Step 2: Run to verify failure.**
- [ ] **Step 3: Implement.** `plan_catalog_tool_names()` becomes `fn plan_catalog_tool_names() -> Vec<String> { let v = agent_router::current_mask_names(); if v.is_empty() { agent_registry::tool_names(true) } else { v } }` (empty route = no console route set, e.g. remote/other callers → full plan-step set; the sentinel and `skill` are appended in both branches). `ensure_plan_classifier_mask` compares `self.plan_mask.route_generation != agent_router::current_generation() ^ agent_registry::generation()` and rebuilds. The `PlanCursor` names at `:11464` use the same vector (`Vec<&str>` borrowed from it). `console_plan_infer_local` callers (Task 11) call `agent_router::set_current(rs.clone())` before inference and `clear_current()` after.
- [ ] **Step 4: Run** host tests (`plan_grammar`, `llm_engine`-adjacent), `cargo check --features agentic-os`.
- [ ] **Step 5: Commit** — `feat(llm): plan grammar mask derived from the current RouteSet (+ skill, need_tool)`.

---

### Task 11: Live turn — `need_tool` sentinel, one widened retry, `NoRoute`, `agent route` CLI

**Files:**
- Modify: `src/kernel/agent_plan.rs:21` (`PlanDecision`), new fn `coverage`, `src/kernel/cli.rs` (`console_plan_decision` path; the `agent` dispatch at `:35464` for `b"route"`; the help/name lists at `:16869-16874`)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces in `agent_plan.rs`:
  ```rust
  pub enum PlanDecision<'a> { Answer(&'a str), Plan(&'a str), Malformed, NoRoute }
  pub enum Coverage { Ok, NeedTool(String /* words after "need_tool:" */), Unresolved(String /* cmd */) }
  pub fn coverage(manifest: &taskgraph::DagManifest, routed: &dyn Fn(&str) -> bool) -> Coverage;   // first word of each step cmd must satisfy `routed`, or be "skill <routed skill>"; a "need_tool:" cmd → NeedTool
  pub enum RetryOutcome { Ok { attempts: usize }, NoRoute }
  pub fn retry_policy(max_attempts: usize, run: impl FnMut(usize) -> Coverage) -> RetryOutcome;
  // pure loop: attempt = 1..=max_attempts; Coverage::Ok → Ok{attempts}; NeedTool/Unresolved → next attempt; exhausted → NoRoute
  ```
  In `cli.rs` a new fn wraps the local path:
  ```rust
  fn console_plan_turn_local(request: &str, now: u64, out: &mut [u8], uart, state) -> PlanTurn
  enum PlanTurn { Plan { manifest: DagManifest, route: RouteSet, retried: bool }, Answer(String), Malformed(String), NoRoute { considered: Vec<(String, u16)> }, InferError(EngineErrorCode) }
  ```
  Algorithm: `rs = registry::route(req, None)`; prompt; `set_current(rs)`; infer; parse; expand; `coverage`. On `NeedTool(words)` or `Unresolved` and `!retried`: `rs2 = registry::route(&format!("{req} {words}"), Some(cfg.k * cfg.widen))`, repeat once with `retried = true`. On a second failure → `NoRoute { considered: names+scores from rs2 }`. Always `clear_current()` on exit.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn coverage_detects_need_tool_and_unrouted_cmd() {
    use super::kernel_agentv2_host::{agent_plan::*, taskgraph};
    let ok = taskgraph::parse_manifest(br#"{"name":"x","steps":[{"id":"a","cmd":"fw_status"},{"id":"b","cmd":"skill net-check","needs":["a"]}]}"#).unwrap();
    let routed = |n: &str| matches!(n, "fw_status" | "net-check");
    assert!(matches!(coverage(&ok, &routed), Coverage::Ok));
    let need = taskgraph::parse_manifest(br#"{"name":"x","steps":[{"id":"a","cmd":"need_tool: storage disk usage"}]}"#).unwrap();
    assert!(matches!(coverage(&need, &routed), Coverage::NeedTool(w) if w == "storage disk usage"));
    let bad = taskgraph::parse_manifest(br#"{"name":"x","steps":[{"id":"a","cmd":"weather paris"}]}"#).unwrap();
    assert!(matches!(coverage(&bad, &routed), Coverage::Unresolved(c) if c == "weather"));
}
```

- [ ] **Step 2: Run to verify failure.**
- [ ] **Step 3: Implement** `coverage`, `retry_policy`, `PlanDecision::NoRoute`, `console_plan_turn_local` (drives `retry_policy(2, …)`), and switch the interactive `agent plan <request>` / console plan path to it. Console output on `NoRoute`:
  `agent: no suitable tool among N considered: fw_status(312) net_status(201) … — try: agent route "<request>" | agent tool add <name> <json>`.
  `agent route "<request>"`: calls `agent_registry::route`, prints one line per scored candidate `  312  fw_status   (tool)` in rank order, then `route: k=8 tools=[…] skills=[…] widened=false`. Add `route` to the `agent` help text and the completion name list.
- [ ] **Step 4: Run** host tests; `cargo check --features agentic-os`.
- [ ] **Step 5: Commit** — `feat(agent): need_tool sentinel, one widened retry, NoRoute outcome, agent route CLI`.

---

### Task 12: Bench — `routed-out` verdict, per-verdict counters, retry parity

**Files:**
- Modify: `src/kernel/cli.rs:36779-37124` (bench arm), `src/kernel/agent_plan.rs` (bench helpers)
- Test: `tests/kernel_unit_tests.rs`

**Interfaces:**
- Produces in `agent_plan.rs`:
  ```rust
  pub fn bench_routed_out(expect: &[&[&str]], routed: &dyn Fn(&str) -> bool) -> Option<usize>;  // Some(clause idx) when no tool of a clause is routed
  pub struct BenchTally { pub pass: u32, pub routed_out: u32, pub missing_tools: u32, pub tools_denied: u32, pub malformed: u32, pub no_route: u32, pub other: u32, pub ran: u32 }
  impl BenchTally { pub fn record(&mut self, verdict: &str); pub fn summary(&self, out: &mut String); }
  ```
  Bench flow per task: `rs = route(req)`; if `bench_routed_out(PLAN_BENCH_EXPECT[i], |n| routed(rs))` is `Some` → verdict `routed-out` **and still run the turn** (so planner quality is still measured); then `console_plan_turn_local` (same retry semantics as live); map `PlanTurn::NoRoute` → `no-route`; keep the existing verdict strings. Summary line becomes `agent: plan bench pass P/R routed-out X missing-tools Y tools-denied Z malformed M no-route Q`.

- [ ] **Step 1: Failing tests**

```rust
#[test]
fn bench_routed_out_and_tally() {
    use super::kernel_agentv2_host::agent_plan::*;
    let expect: &[&[&str]] = &[&["fw_status"], &["net_status", "net_reach"], &["rag_query"]];
    assert_eq!(bench_routed_out(expect, &|n| n == "fw_status" || n == "net_reach"), Some(2));
    assert_eq!(bench_routed_out(expect, &|n| matches!(n, "fw_status" | "net_status" | "rag_query")), None);
    let mut t = BenchTally::default();
    for v in ["pass", "routed-out", "missing-tools", "pass-repaired", "no-route"] { t.record(v); }
    assert_eq!((t.pass, t.routed_out, t.missing_tools, t.no_route, t.ran), (1, 1, 1, 1, 5));
    let mut s = String::new(); t.summary(&mut s);
    assert!(s.contains("pass 1/5") && s.contains("routed-out 1"));
}

#[test]
fn need_tool_twice_yields_noroute() {
    // Pure driver of the retry policy: a closure standing in for inference returns a need_tool plan both times.
    use super::kernel_agentv2_host::agent_plan::*;
    let mut calls = 0;
    let outcome = retry_policy(2, |attempt| { calls += 1; Coverage::NeedTool(format!("attempt{attempt}")) });
    assert_eq!(calls, 2);
    assert!(matches!(outcome, RetryOutcome::NoRoute));
}
```

(`retry_policy` is the Task 11 pure loop that `console_plan_turn_local` drives with `max_attempts = 2`.)

- [ ] **Step 2: Run to verify failure.**
- [ ] **Step 3: Implement** and rewire the bench arm to `console_plan_turn_local` + `BenchTally`.
- [ ] **Step 4: Run** host tests; `make test-cli` still passes (bench summary format is only asserted by the new scenario in Task 14).
- [ ] **Step 5: Commit** — `feat(agent-bench): routed-out verdict and per-verdict tally; bench uses the live retry path`.

---

### Task 13: Audit events on every write path

**Files:**
- Modify: `src/kernel/agent_registry.rs` (`upsert_tool`, `remove_tool`, `upsert_skill`, `remove_skill`, `set_config`), `src/kernel/prompts.rs:260` (`set`) and `:319` (`reset`) for `planner.*` keys
- Test: `tests/real_modules.rs` (audit shim: `mark()`, `assert_logged(since, "CONFIG_CHANGE", resource, "SUCCESS")`)

**Interfaces:**
- Consumes: `kernel::audit::audit_log(user_id: u32, action: AuditAction, resource: &'static str, result: AuditResult, data_hash: u32)`.
- Produces: resources `"agentic/tools"`, `"agentic/skills"`, `"agentic/router"`, `"agentic/prompts"`; `data_hash = u32::from_be_bytes(sha256(content)[0..4])` (removal: hash of the name).

- [ ] **Step 1: Failing test** in `real_modules.rs` (mount `agent_registry` through the `mod kernel` re-export shim with `support_fs_mem` as `kernel::fs`):

```rust
#[test]
fn agent_registry_writes_are_audited() {
    let since = kernel_audit::mark();
    let t = kernel::agent_manifest::parse_tool(r#"{"name":"t1","description":"d","cli_template":"echo","tier":"full"}"#).unwrap();
    kernel::agent_registry::upsert_tool(t).unwrap();
    kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/tools", "SUCCESS");
    let since = kernel_audit::mark();
    kernel::agent_registry::remove_tool("t1").unwrap();
    kernel_audit::assert_logged(since, "CONFIG_CHANGE", "agentic/tools", "SUCCESS");
}
```

- [ ] **Step 2: Run to verify failure.**
- [ ] **Step 3: Implement** a private helper in `agent_registry.rs`:
  ```rust
  fn audit(resource: &'static str, content: &[u8]) {
      let d = crate::kernel::crypto::sha256(content);
      crate::kernel::audit::audit_log(0, crate::kernel::audit::AuditAction::ConfigChange, resource, crate::kernel::audit::AuditResult::Success, u32::from_be_bytes([d[0], d[1], d[2], d[3]]));
  }
  ```
  Call it after each successful write/delete; in `prompts.rs` call the same for `planner.*` with resource `"agentic/prompts"`. Module header comment: `// UCF change-management: what the planner may call is configuration (SOC 2 CC8.1, ISO 27001 A.8.32).`
- [ ] **Step 4: Run** `cargo test --locked --target host-tuple --test real_modules agent_registry`.
- [ ] **Step 5: Commit** — `feat(agent): audit CONFIG_CHANGE for tool/skill/router/prompt writes`.

---

### Task 14: QEMU scenario, Makefile target, docs

**Files:**
- Create: `tools/qemu_harness/scenarios/agent_route.py`, `docs/architecture/agent-skills-and-routing.md`
- Modify: `Makefile` (`test-agent-route`, add to `test-qemu-ci`), `HANDBOOK.md` (agent section), `AGENTS.md` (layout entry for `.agents/nexusai/` and the no-hardcode rule), `README.md` CLI reference (`agent route`, `agent skill`, `llm prompt planner.*`)

- [ ] **Step 1: Scenario** (same shape as `scenarios/fw.py`):

```python
COMMANDS = [
    'agent route "check the firewall and query the rag for guidelines"',
    'agent tool add disk_usage {"name":"disk_usage","description":"Show filesystem disk usage","cli_template":"storage status","tier":"advisory","examples":["how full is the disk","disk usage"]}',
    'agent route "how full is the disk"',
    'llm prompt set planner.rules "never {{tools}} here"',
    'agent plan bench 5',
    'agent plan bench',
]
ASSERTIONS = [
    (r"nexusai: agentic seed written=\d+", "seed installed at boot"),
    (r"nexusai: agent registry 42 tools 4 skills", "registry loaded from seed"),
    (r"route: k=8 tools=\[[^\]]*fw_status[^\]]*\]", "fw_status routed"),
    (r"route: k=8 tools=\[[^\]]*rag_query[^\]]*\]", "rag_query routed"),
    (r"agent: tool disk_usage saved", "custom tool added"),
    (r"route: k=8 tools=\[[^\]]*disk_usage", "custom tool routable immediately"),
    (r"llm prompt: rejected .*unknown placeholder", "bad template rejected at set"),
    (r"agent: plan bench pass \d+/10 routed-out 0 ", "router never excludes an expected bench tool"),
]

def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        for cmd in COMMANDS:
            con.run(cmd, timeout=600 if cmd.startswith("agent plan bench") else 60)
    for pattern, message in ASSERTIONS:
        con.assert_transcript(pattern, message)
```

(`agent plan bench` runs the real local model; on the QEMU CI image the planner is the stub/selftest model, so only the `routed-out 0` field is asserted — never `pass`.)

- [ ] **Step 2: Makefile** target modeled on `test-fw` (`:4044-4050`) with `--features agentic-os,display-virtio-gpu` (as `test-planner-autoselect` does) and `run_scenario.py agent_route`; add to the `test-qemu-ci` list.
- [ ] **Step 3: Docs.** `docs/architecture/agent-skills-and-routing.md`: file formats (copy the Task 4 field tables), `router.json` fields, seed/overlay rule with the `.seed-sha` marker, the retry/sentinel flow diagram from spec §7, and "how to add a tool/skill without recompiling" + "how to pin `AGENTIC_SEED_SHA256` for release". HANDBOOK: operator recipes for `agent route`, `agent tool add`, `agent skill add`, `llm prompt set planner.rules`, reading the bench summary. AGENTS.md: add `.agents/nexusai/` to the layout list, note that `agent_tools.rs` is a façade over `agent_registry`, and add the rule "prompts, tools, skills and knowledge are data under `.agents/nexusai/`, never Rust literals" to *Code style and conventions*.
> Superseded by ruling (2026-10-11, Task 8 fix round): seed markers are lines in ONE file `/etc/agentic/.seed-shas` (`<sha256-hex> <relative path>`), not per-file `<file>.seed-sha` sidecars; tool manifests are `tools/<name>.json` (not `.tool.json`; names ≤ 24 chars so the file name fits EFS2's 32-byte path component).
- [ ] **Step 4: Run** `make test-agent-route` locally (macOS: HVF path as the other targets do); `make lint-agentic`; `pre-commit run --all-files`.
- [ ] **Step 5: Commit** — `test(agent): QEMU agent_route scenario; docs for data-driven skills/tools and routing`.

---

### Task 15: Whole-branch verification

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness -W clippy::suspicious -W clippy::perf -W clippy::pedantic -A clippy::module_name_repetitions` — no new warnings vs `tools/ci/lint_ratchet.py`
- [ ] `cargo clippy --target host-tuple --tests -- -D clippy::correctness`
- [ ] `cargo test --locked --target host-tuple --tests`
- [ ] `cargo build --target aarch64-unknown-none --features board-orangepi-5b` and `--features medical-device` and `--features agentic-os` (feature matrix in `tools/ci/feature_matrix.json`)
- [ ] `python3 tools/ci/check_dead_inline_tests.py`, `python3 tools/ci/check_tree_hygiene.py`
- [ ] `grep -rn "ToolSpec {\|STARTER_SKILLS\|plan-prompt-extra\|CONSOLE_PLAN_SYSTEM_INSTR\|render_catalog_filtered" src/` → no hits (hard-coded data gone)
- [ ] `make test-cli`, `make test-agent-route`, `make test-agent-workflows`
- [ ] Board (manual, Orange Pi 5B, LLM image): `agent plan bench` → record the summary line in `docs/evidence/board/`; acceptance `routed-out 0` and `missing-tools` < 4.

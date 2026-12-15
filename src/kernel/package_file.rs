//! Agent package manifest, `nxpackage/1` (2026-12-06).
//!
//! Spec: docs/superpowers/specs/2026-12-06-agent-package-design.md.
//!
//! One JSON file (YAML is a host-side convenience; there is no YAML parser
//! in the kernel) that carries everything an agentic solution needs: tools,
//! skills, workflows, prompts, policies and configured agents.  [`parse`]
//! validates the whole file and every reference INSIDE it; whether a name it
//! leaves open exists on the device is `agent_registry`'s question
//! (`package_install_check`).
//!
//! Reuse, not a second grammar: a tool entry is a tool manifest
//! (`agent_manifest::parse_tool`), a skill or workflow entry is a workflow
//! file minus `format` / `version` / `publisher` (`workflow_file::parse`),
//! a policy is `agent_policy::Policy`.
//!
//! Pure leaf: no I/O.  Host tests `package_file_tests` in
//! tests/kernel_unit_tests.rs over tests/fixtures/package/, the fixtures
//! tools/nxpackage.py is held to — change a rule here and there together.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::agent_manifest::{
    ident_eq_loose as loose, parse_tool, valid_name, ToolManifest, ToolTier,
};
use super::agent_policy::Policy;
use super::json_lite::{self, Value};
use super::workflow_file::{self, WorkflowFile};

pub const FORMAT: &str = "nxpackage/1";
/// The signed-file reader (`signed_conf`) carries at most 64 KiB, so that
/// is the cap for every package, signed or not.
pub const MAX_BYTES: usize = 65536;
pub const MAX_ITEMS: usize = 16;
pub const MAX_PROMPT: usize = 1024;
pub const MAX_DESCRIPTION: usize = 256;
pub const MAX_LIST: usize = 64;
/// Model roles an agent may name.  Owner decision 2026-12-06: supported
/// models only — a package selects a role the image carries, it never
/// ships, loads or downloads weights.
pub const MODEL_ROLES: &[&str] = &["primary", "planner", "coder"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentSpec {
    pub name: String,
    pub description: String,
    pub prompt: Option<String>,
    pub policy: Option<String>,
    pub tools: Vec<String>,
    /// `skills` then `workflows` of the manifest entry: one namespace.
    pub skills: Vec<String>,
    pub model: String,
    pub max_steps: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Package {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub description: String,
    /// The policy applied to this package's own skills and workflows when
    /// they run with no agent selected.
    pub policy: Option<String>,
    pub tools: Vec<ToolManifest>,
    /// `skills` then `workflows`.  Both are executable skills; a workflow
    /// defaults to `inject: never` (run by name).
    pub skills: Vec<WorkflowFile>,
    pub prompts: Vec<Prompt>,
    pub policies: Vec<Policy>,
    pub agents: Vec<AgentSpec>,
}

/// A refusal: a stable code (`PK01`..`PK15`) the console prints and the
/// host tool mirrors, plus a short detail built only from validated names
/// and fixed words — never raw file text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageError {
    pub code: &'static str,
    pub detail: String,
}

fn err<T>(code: &'static str, detail: &str) -> Result<T, PackageError> {
    Err(PackageError {
        code,
        detail: String::from(detail),
    })
}

impl PackageError {
    pub fn reason(&self) -> String {
        let what = match self.code {
            "PK01" => "not valid JSON",
            "PK02" => "file larger than 64 KiB",
            "PK03" => "format must be \"nxpackage/1\"",
            "PK04" => "missing or wrong type",
            "PK05" => "unknown or repeated key",
            "PK06" => "bad name (a-z 0-9 _ -, at most 24 characters)",
            "PK07" => "version must be MAJOR.MINOR.PATCH in digits",
            "PK08" => "bad publisher (a-z 0-9 _ -, at most 24 characters)",
            "PK09" => "tool",
            "PK10" => "skill or workflow",
            "PK11" => "prompt",
            "PK12" => "policy",
            "PK13" => "agent",
            "PK14" => "name used twice or not found",
            _ => "text cannot be stored unchanged",
        };
        if self.detail.is_empty() {
            String::from(what)
        } else {
            format!("{what}: {}", self.detail)
        }
    }
}

const ROOT_KEYS: &[&str] = &[
    "format",
    "name",
    "version",
    "publisher",
    "description",
    "policy",
    "tools",
    "skills",
    "workflows",
    "prompts",
    "policies",
    "agents",
];
const TOOL_KEYS: &[&str] = &[
    "name",
    "description",
    "parameters",
    "cli_template",
    "tier",
    "plan_step",
    "examples",
    "tags",
    "aliases",
    "egress",
];
const PROMPT_KEYS: &[&str] = &["name", "text"];
const POLICY_KEYS: &[&str] = &[
    "name",
    "allow_tools",
    "max_tier",
    "egress",
    "require_approval",
];
const AGENT_KEYS: &[&str] = &[
    "name",
    "description",
    "prompt",
    "policy",
    "tools",
    "skills",
    "workflows",
    "model",
    "max_steps",
    "temperature",
];

/// A key as it may be printed (see `workflow_file::shown_key`).
fn shown(key: &str) -> String {
    let mut out: String = key
        .bytes()
        .take(32)
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                b as char
            } else {
                '?'
            }
        })
        .collect();
    if key.len() > 32 {
        out.push_str("...");
    }
    out
}

fn check_keys(obj: &[(String, Value)], allowed: &[&str]) -> Result<(), PackageError> {
    for (i, (k, _)) in obj.iter().enumerate() {
        if !allowed.contains(&k.as_str()) || obj[..i].iter().any(|(p, _)| p == k) {
            return err("PK05", &shown(k));
        }
    }
    Ok(())
}

fn req_str<'a>(v: &'a Value, key: &'static str) -> Result<&'a str, PackageError> {
    match v.get(key).and_then(Value::as_str) {
        Some(s) => Ok(s),
        None => err("PK04", key),
    }
}

fn opt_str<'a>(v: &'a Value, key: &'static str) -> Result<Option<&'a str>, PackageError> {
    match v.get(key) {
        None => Ok(None),
        Some(x) => match x.as_str() {
            Some(s) => Ok(Some(s)),
            None => err("PK04", key),
        },
    }
}

fn section<'a>(v: &'a Value, key: &'static str) -> Result<&'a [Value], PackageError> {
    match v.get(key) {
        None => Ok(&[]),
        Some(x) => match x.as_arr() {
            Some(a) if a.len() <= MAX_ITEMS => Ok(a),
            Some(_) => err("PK04", "more than 16 entries in a section"),
            None => err("PK04", key),
        },
    }
}

/// A list of valid names, at most [`MAX_LIST`], none repeated.
fn name_list(
    v: &Value,
    key: &'static str,
    code: &'static str,
) -> Result<Vec<String>, PackageError> {
    let Some(x) = v.get(key) else {
        return Ok(Vec::new());
    };
    let Some(list) = x.str_array() else {
        return err("PK04", key);
    };
    if list.len() > MAX_LIST {
        return err(code, "list longer than 64");
    }
    for (i, n) in list.iter().enumerate() {
        if !valid_name(n) || list[..i].contains(n) {
            return err(code, key);
        }
    }
    Ok(list)
}

fn valid_version(s: &str) -> bool {
    let mut parts = 0usize;
    for part in s.split('.') {
        parts += 1;
        if part.is_empty() || part.len() > 5 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
    }
    parts == 3
}

/// One trimmed line without control characters.
fn line_ok(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.trim() == s
        && !s.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

/// Canonical JSON text of a parsed value: what `parse_tool` and
/// `workflow_file::parse` are handed for one entry of the manifest.
pub fn value_to_json(v: &Value, out: &mut String) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Num(n) => {
            // Manifests carry small whole numbers only.
            if *n == (*n as i64) as f32 {
                out.push_str(&format!("{}", *n as i64));
            } else {
                out.push_str(&format!("{n}"));
            }
        }
        Value::Str(s) => {
            out.push('"');
            for c in s.chars() {
                match c {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                    c => out.push(c),
                }
            }
            out.push('"');
        }
        Value::Arr(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                value_to_json(x, out);
            }
            out.push(']');
        }
        Value::Obj(o) => {
            out.push('{');
            for (i, (k, x)) in o.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                value_to_json(&Value::Str(k.clone()), out);
                out.push(':');
                value_to_json(x, out);
            }
            out.push('}');
        }
    }
}

/// The name of an entry, for a refusal's detail: printed only when it is a
/// valid name, so no file text reaches the console.
fn entry_name(v: &Value) -> &str {
    v.get("name")
        .and_then(Value::as_str)
        .filter(|n| valid_name(n))
        .unwrap_or("?")
}

fn parse_skill_entry(
    sv: &Value,
    version: &str,
    publisher: &str,
    workflow: bool,
) -> Result<WorkflowFile, PackageError> {
    let Some(obj) = sv.as_obj() else {
        return err("PK04", "skill");
    };
    // The entry is completed into a workflow file.  An entry that carries
    // its own `format` / `version` / `publisher` repeats a key and is
    // refused by the workflow parser (WF05).
    let mut full: Vec<(String, Value)> = alloc::vec![
        (
            String::from("format"),
            Value::Str(String::from(workflow_file::FORMAT))
        ),
        (String::from("version"), Value::Str(String::from(version))),
        (
            String::from("publisher"),
            Value::Str(String::from(publisher))
        ),
    ];
    full.extend(obj.iter().cloned());
    if workflow && !obj.iter().any(|(k, _)| k == "inject") {
        full.push((String::from("inject"), Value::Str(String::from("never"))));
    }
    let mut json = String::new();
    value_to_json(&Value::Obj(full), &mut json);
    workflow_file::parse(&json).map_err(|e| PackageError {
        code: "PK10",
        detail: format!("{} {} {}", entry_name(sv), e.code(), e.reason()),
    })
}

fn parse_policy(pv: &Value) -> Result<Policy, PackageError> {
    let Some(obj) = pv.as_obj() else {
        return err("PK04", "policy");
    };
    check_keys(obj, POLICY_KEYS)?;
    let name = req_str(pv, "name")?;
    if !valid_name(name) {
        return err("PK12", "name");
    }
    if pv.get("allow_tools").is_none() {
        return err("PK12", "allow_tools is required");
    }
    let max_tier = match opt_str(pv, "max_tier")? {
        None => ToolTier::Full,
        Some(t) => match ToolTier::parse(t) {
            Some(t) => t,
            None => return err("PK12", "max_tier"),
        },
    };
    // Sending data off the device is refused unless the policy says
    // `egress: allow` — and then the device's own network policy still
    // decides.
    let egress_deny = match opt_str(pv, "egress")? {
        None | Some("deny") => true,
        Some("allow") => false,
        Some(_) => return err("PK12", "egress"),
    };
    let allow_tools = name_list(pv, "allow_tools", "PK12")?;
    let require_approval = name_list(pv, "require_approval", "PK12")?;
    if require_approval.iter().any(|t| !allow_tools.contains(t)) {
        return err(
            "PK12",
            "require_approval names a tool that is not in allow_tools",
        );
    }
    Ok(Policy {
        name: String::from(name),
        allow_tools,
        max_tier,
        egress_deny,
        require_approval,
    })
}

fn parse_agent(av: &Value) -> Result<AgentSpec, PackageError> {
    let Some(obj) = av.as_obj() else {
        return err("PK04", "agent");
    };
    check_keys(obj, AGENT_KEYS)?;
    let name = req_str(av, "name")?;
    // `default` is the word that returns to the built-in agent.
    if !valid_name(name) || name == "default" {
        return err("PK13", "name");
    }
    let description = req_str(av, "description")?;
    if !line_ok(description, MAX_DESCRIPTION) {
        return err("PK15", "agent description");
    }
    let model = opt_str(av, "model")?.unwrap_or("primary");
    if !MODEL_ROLES.contains(&model) {
        return err("PK13", "model must be primary, planner or coder");
    }
    let max_steps = match av.get("max_steps") {
        None => workflow_file::MAX_STEPS,
        Some(Value::Num(n)) if *n >= 1.0 && *n <= 64.0 && *n == (*n as u8) as f32 => *n as usize,
        Some(_) => return err("PK13", "max_steps must be 1 to 64"),
    };
    // Plans are decoded greedily on this device; a package cannot ask for
    // sampling, and the key exists so that is said out loud.
    match av.get("temperature") {
        None => {}
        Some(Value::Num(n)) if *n == 0.0 => {}
        Some(_) => return err("PK13", "temperature must be 0"),
    }
    let mut skills = name_list(av, "skills", "PK13")?;
    for w in name_list(av, "workflows", "PK13")? {
        if skills.contains(&w) {
            return err("PK13", "workflows");
        }
        skills.push(w);
    }
    let opt_name = |key: &'static str| -> Result<Option<String>, PackageError> {
        match opt_str(av, key)? {
            None => Ok(None),
            Some(n) if valid_name(n) => Ok(Some(String::from(n))),
            Some(_) => err("PK13", key),
        }
    };
    Ok(AgentSpec {
        name: String::from(name),
        description: String::from(description),
        prompt: opt_name("prompt")?,
        policy: opt_name("policy")?,
        tools: name_list(av, "tools", "PK13")?,
        skills,
        model: String::from(model),
        max_steps,
    })
}

/// Parse and fully validate one `nxpackage/1` document.
pub fn parse(json: &str) -> Result<Package, PackageError> {
    if json.len() > MAX_BYTES {
        return err("PK02", "");
    }
    let Ok(v) = json_lite::parse(json) else {
        return err("PK01", "");
    };
    let Some(root) = v.as_obj() else {
        return err("PK04", "object");
    };
    if v.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return err("PK03", "");
    }
    check_keys(root, ROOT_KEYS)?;
    let name = req_str(&v, "name")?;
    if !valid_name(name) {
        return err("PK06", "");
    }
    let version = req_str(&v, "version")?;
    if !valid_version(version) {
        return err("PK07", "");
    }
    let publisher = req_str(&v, "publisher")?;
    if !valid_name(publisher) {
        return err("PK08", "");
    }
    let description = req_str(&v, "description")?;
    if !line_ok(description, MAX_DESCRIPTION) {
        return err("PK15", "description");
    }

    let mut tools: Vec<ToolManifest> = Vec::new();
    for tv in section(&v, "tools")? {
        // The subset of tool-manifest keys a package may use (no planner
        // world model: that vocabulary is the seed's).
        let Some(tobj) = tv.as_obj() else {
            return err("PK04", "tool");
        };
        check_keys(tobj, TOOL_KEYS)?;
        let text_ok = tv
            .get("description")
            .and_then(Value::as_str)
            .is_some_and(|d| line_ok(d, MAX_DESCRIPTION))
            && tv.get("examples").map_or(true, |e| {
                e.str_array()
                    .is_some_and(|l| l.len() <= MAX_ITEMS && l.iter().all(|x| line_ok(x, 160)))
            })
            && tv.get("tags").map_or(true, |e| {
                e.str_array()
                    .is_some_and(|l| l.len() <= MAX_ITEMS && l.iter().all(|x| valid_name(x)))
            });
        if !text_ok {
            return err("PK15", entry_name(tv));
        }
        let mut tj = String::new();
        value_to_json(tv, &mut tj);
        let t = parse_tool(&tj).map_err(|_| PackageError {
            code: "PK09",
            detail: String::from(entry_name(tv)),
        })?;
        tools.push(t);
    }
    let mut skills: Vec<WorkflowFile> = Vec::new();
    for sv in section(&v, "skills")? {
        skills.push(parse_skill_entry(sv, version, publisher, false)?);
    }
    for sv in section(&v, "workflows")? {
        skills.push(parse_skill_entry(sv, version, publisher, true)?);
    }
    let mut prompts: Vec<Prompt> = Vec::new();
    for pv in section(&v, "prompts")? {
        let Some(obj) = pv.as_obj() else {
            return err("PK04", "prompt");
        };
        check_keys(obj, PROMPT_KEYS)?;
        let pname = req_str(pv, "name")?;
        let text = req_str(pv, "text")?;
        if !valid_name(pname) {
            return err("PK11", "name");
        }
        // Newlines are text; any other control character is not.
        let clean = !text
            .chars()
            .any(|c| c != '\n' && ((c as u32) < 0x20 || c as u32 == 0x7f));
        if text.is_empty() || text.len() > MAX_PROMPT || text.trim() != text || !clean {
            return err("PK11", "text (1 to 1024 bytes, no control characters)");
        }
        prompts.push(Prompt {
            name: String::from(pname),
            text: String::from(text),
        });
    }
    let mut policies: Vec<Policy> = Vec::new();
    for pv in section(&v, "policies")? {
        policies.push(parse_policy(pv)?);
    }
    let mut agents: Vec<AgentSpec> = Vec::new();
    for av in section(&v, "agents")? {
        agents.push(parse_agent(av)?);
    }
    let policy = match opt_str(&v, "policy")? {
        None => None,
        Some(p) if valid_name(p) => Some(String::from(p)),
        Some(_) => return err("PK12", "policy"),
    };

    // ── names inside the package ────────────────────────────────────────
    // Tools, their aliases, skills and workflows share the registry's one
    // namespace (`_`/`-` folded, as there).
    let mut idents: Vec<&str> = Vec::new();
    for t in &tools {
        idents.push(&t.name);
        idents.extend(t.aliases.iter().map(String::as_str));
    }
    idents.extend(skills.iter().map(|s| s.name.as_str()));
    for (i, id) in idents.iter().enumerate() {
        if idents[..i].iter().any(|p| loose(p, id)) {
            return err("PK14", id);
        }
    }
    let twice = |names: &[&str]| -> Option<String> {
        names
            .iter()
            .enumerate()
            .find(|(i, n)| names[..*i].contains(n))
            .map(|(_, n)| String::from(*n))
    };
    let pn: Vec<&str> = prompts.iter().map(|p| p.name.as_str()).collect();
    let ln: Vec<&str> = policies.iter().map(|p| p.name.as_str()).collect();
    let an: Vec<&str> = agents.iter().map(|a| a.name.as_str()).collect();
    if let Some(n) = twice(&pn).or_else(|| twice(&ln)).or_else(|| twice(&an)) {
        return err("PK14", &n);
    }
    // Prompts and policies are the package's own: a reference to one must
    // resolve here.  Tool and skill names may also be the device's
    // (checked at install).
    if let Some(p) = &policy {
        if !ln.contains(&p.as_str()) {
            return err("PK14", p);
        }
    }
    for a in &agents {
        if let Some(p) = a.policy.as_ref().filter(|p| !ln.contains(&p.as_str())) {
            return err("PK14", p);
        }
        if let Some(p) = a.prompt.as_ref().filter(|p| !pn.contains(&p.as_str())) {
            return err("PK14", p);
        }
    }

    Ok(Package {
        name: String::from(name),
        version: String::from(version),
        publisher: String::from(publisher),
        description: String::from(description),
        policy,
        tools,
        skills,
        prompts,
        policies,
        agents,
    })
}

impl Package {
    /// Owner rule (spec §8): skills and workflows alone may be unsigned —
    /// they can only call tools the device already has.  Anything that adds
    /// a command, instruction text, a policy or an agent must be signed.
    pub fn needs_signature(&self) -> bool {
        !self.tools.is_empty()
            || !self.prompts.is_empty()
            || !self.policies.is_empty()
            || !self.agents.is_empty()
    }

    /// Every tool or skill name the package refers to but does not define:
    /// the device must already have each (`agent_registry`).  Returned as
    /// `(name, is_skill)`.
    pub fn external_refs(&self) -> Vec<(&str, bool)> {
        let own_tool = |n: &str| self.tools.iter().any(|t| t.name == n);
        let own_skill = |n: &str| self.skills.iter().any(|s| s.name == n);
        let mut out: Vec<(&str, bool)> = Vec::new();
        for s in &self.skills {
            for tool in s.step_tools() {
                if !own_tool(tool) && !out.contains(&(tool, false)) {
                    out.push((tool, false));
                }
            }
        }
        for p in &self.policies {
            for t in &p.allow_tools {
                if !own_tool(t) && !out.contains(&(t.as_str(), false)) {
                    out.push((t.as_str(), false));
                }
            }
        }
        for a in &self.agents {
            for t in &a.tools {
                if !own_tool(t) && !out.contains(&(t.as_str(), false)) {
                    out.push((t.as_str(), false));
                }
            }
            for s in &a.skills {
                if !own_skill(s) && !out.contains(&(s.as_str(), true)) {
                    out.push((s.as_str(), true));
                }
            }
        }
        out
    }

    pub fn policy_named(&self, name: &str) -> Option<&Policy> {
        self.policies.iter().find(|p| p.name == name)
    }

    pub fn prompt_named(&self, name: &str) -> Option<&str> {
        self.prompts
            .iter()
            .find(|p| p.name == name)
            .map(|p| p.text.as_str())
    }
}

//! Deployable workflow file, `nxworkflow/1` (2026-12-06).
//!
//! Spec: docs/superpowers/specs/2026-12-06-workflow-file-design.md.
//!
//! A developer outside the kernel team writes ONE JSON file (YAML is a
//! host-side convenience that `tools/nxdev.py` converts; there is no YAML
//! parser in the kernel), pushes it to the device, and
//! `agent workflow install` hands the text to [`parse`].  The result is
//! rendered to the existing `SKILL.md` form ([`WorkflowFile::
//! to_skill_markdown`]) and stored through `agent_registry`, so an installed
//! workflow is stored, audited, boot-restored, routed and executed by the
//! one skill path — there is no second registry.
//!
//! Pure leaf: no I/O, no registry access.  Whether a step's tool exists is
//! `agent_registry`'s question, not this module's.  Host tests:
//! `workflow_file_tests` in `tests/kernel_unit_tests.rs` over
//! tests/fixtures/workflow/, the same fixtures tools/nxworkflow.py is held
//! to (`tests/python/test_nxworkflow.py`) — change a rule here and there
//! together.
//!
//! Why the text rules (`WF11`) exist: the `frontmatter` subset splits inline
//! lists on `,` and strips one pair of outer quotes, so a description or
//! example that would not survive render → `parse_skill` unchanged is
//! refused at install time instead of being silently altered in the store.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::agent_manifest::{valid_name, Inject, ToolTier, SKILL_PACKAGE_MAX_BYTES};
use super::json_lite::{self, Value};

/// The only accepted `format` value.  A future incompatible revision gets a
/// new string; this kernel refuses it (`WF03`) rather than guessing.
pub const FORMAT: &str = "nxworkflow/1";

/// Caps.  `MAX_STEPS` / `MAX_NEEDS` / `MAX_ID` / `MAX_CMD` mirror the
/// private limits of `taskgraph::parse_manifest`, which re-checks them when
/// the rendered skill is parsed; `MAX_INPUTS` is the skill-invocation cap
/// (`agent_plan::parse_skill_invocation`, at most 8 params).
pub const MAX_STEPS: usize = 64;
pub const MAX_NEEDS: usize = 16;
pub const MAX_ID: usize = 32;
pub const MAX_CMD: usize = 256;
pub const MAX_INPUTS: usize = 8;
pub const MAX_INPUT_NAME: usize = 32;
pub const MAX_DESCRIPTION: usize = 256;
pub const MAX_LIST_ITEMS: usize = 16;
pub const MAX_EXAMPLE: usize = 160;
pub const MAX_GUIDANCE: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    pub id: String,
    pub cmd: String,
    pub needs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowFile {
    pub name: String,
    pub version: String,
    pub publisher: String,
    pub description: String,
    pub guidance: String,
    pub examples: Vec<String>,
    pub tags: Vec<String>,
    pub tier: ToolTier,
    pub inject: Inject,
    /// Input names, in file order.  Every input is a required string.
    pub inputs: Vec<String>,
    pub steps: Vec<Step>,
}

/// Refusal reasons.  [`WorkflowError::code`] is the stable identifier the
/// console prints and the host tool mirrors; the payload is a short
/// diagnostic for the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowError {
    Json(json_lite::JsonError),
    TooLarge,
    Format,
    Shape(&'static str),
    UnknownKey(String),
    Name,
    Version,
    Publisher,
    Steps(&'static str),
    Inputs(&'static str),
    Text(&'static str),
    Policy(&'static str),
}

impl WorkflowError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Json(_) => "WF01",
            Self::TooLarge => "WF02",
            Self::Format => "WF03",
            Self::Shape(_) => "WF04",
            Self::UnknownKey(_) => "WF05",
            Self::Name => "WF06",
            Self::Version => "WF07",
            Self::Publisher => "WF08",
            Self::Steps(_) => "WF09",
            Self::Inputs(_) => "WF10",
            Self::Text(_) => "WF11",
            Self::Policy(_) => "WF12",
        }
    }

    /// One short operator-facing sentence fragment (no trailing period).
    pub fn reason(&self) -> String {
        match self {
            Self::Json(_) => String::from("not valid JSON"),
            Self::TooLarge => String::from("file larger than 64 KiB"),
            Self::Format => format!("format must be \"{FORMAT}\""),
            Self::Shape(what) => format!("missing or wrong type: {what}"),
            Self::UnknownKey(k) => format!("unknown or repeated key: {}", shown_key(k)),
            Self::Name => String::from("bad name (a-z 0-9 _ -, at most 24 characters)"),
            Self::Version => String::from("version must be MAJOR.MINOR.PATCH in digits"),
            Self::Publisher => String::from("bad publisher (a-z 0-9 _ -, at most 24 characters)"),
            Self::Steps(what) => format!("steps: {what}"),
            Self::Inputs(what) => format!("inputs: {what}"),
            Self::Text(what) => format!("text cannot be stored unchanged: {what}"),
            Self::Policy(what) => format!("not allowed: {what}"),
        }
    }
}

/// A key of the file as it may be printed.  The file is a third party's:
/// a raw key could carry a newline (a forged second console line, final
/// review 2026-12-06), terminal escapes, or 64 KiB of text.  At most 32
/// bytes, anything outside `[A-Za-z0-9_-]` shown as `?`.
fn shown_key(key: &str) -> String {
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

const ROOT_KEYS: &[&str] = &[
    "format",
    "name",
    "version",
    "publisher",
    "description",
    "examples",
    "tags",
    "tier",
    "inject",
    "inputs",
    "guidance",
    "steps",
];
const STEP_KEYS: &[&str] = &["id", "cmd", "needs"];

/// Every key appears once and is in `allowed`.
fn check_keys(obj: &[(String, Value)], allowed: &[&str]) -> Result<(), WorkflowError> {
    for (i, (k, _)) in obj.iter().enumerate() {
        if !allowed.contains(&k.as_str()) || obj[..i].iter().any(|(p, _)| p == k) {
            return Err(WorkflowError::UnknownKey(k.clone()));
        }
    }
    Ok(())
}

fn req_str<'a>(v: &'a Value, key: &'static str) -> Result<&'a str, WorkflowError> {
    v.get(key)
        .and_then(Value::as_str)
        .ok_or(WorkflowError::Shape(key))
}

fn opt_str<'a>(v: &'a Value, key: &'static str) -> Result<Option<&'a str>, WorkflowError> {
    match v.get(key) {
        None => Ok(None),
        Some(x) => x.as_str().map(Some).ok_or(WorkflowError::Shape(key)),
    }
}

fn opt_str_list(v: &Value, key: &'static str) -> Result<Vec<String>, WorkflowError> {
    match v.get(key) {
        None => Ok(Vec::new()),
        Some(x) => x.str_array().ok_or(WorkflowError::Shape(key)),
    }
}

/// `MAJOR.MINOR.PATCH`, each part 1..=5 ASCII digits.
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

/// A character no stored, printed text may hold: C0 and C1 controls
/// (U+009B is a one-byte CSI on terminals that honour C1) and the Unicode
/// bidi/format controls that reorder or hide what follows them on screen.
/// Shared by workflow files, agent packages, playbooks and agent channel
/// messages (security review 2026-12-17: before, only C0 and DEL were
/// refused, so a model-drafted playbook or a message could rewrite the line
/// it is printed in).  Mirrored by `tools/nxworkflow.py` `_has_control`.
pub fn display_unsafe(c: char) -> bool {
    matches!(
        c as u32,
        0x00..=0x1f
            | 0x7f..=0x9f
            | 0x061c
            | 0x200b..=0x200f
            | 0x2028..=0x202e
            | 0x2060..=0x2069
            | 0xfeff
    )
}

fn has_control(s: &str) -> bool {
    s.chars().any(display_unsafe)
}

/// A value that `frontmatter` reads back exactly as written: one trimmed
/// non-empty line, not wrapped in a quote pair (which `unquote` would
/// strip) and not opening a flow list or map.
fn single_line_ok(s: &str, max: usize) -> bool {
    let quoted = s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')));
    !s.is_empty()
        && s.len() <= max
        && s.trim() == s
        && !has_control(s)
        && !quoted
        && !s.starts_with('[')
        && !s.starts_with('{')
}

fn valid_tag(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_ident(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// A step command: trimmed printable ASCII with no `"` or `\` (so the
/// taskgraph string needs no escapes), not itself a `skill` or `dag` call
/// (expansion stays one level deep, as for seed skills).
fn valid_cmd(cmd: &str) -> bool {
    let first = cmd.split_ascii_whitespace().next().unwrap_or("");
    !cmd.is_empty()
        && cmd.len() <= MAX_CMD
        && cmd.trim() == cmd
        && cmd
            .bytes()
            .all(|b| (0x20..=0x7e).contains(&b) && b != b'"' && b != b'\\')
        && first != "skill"
        && first != "dag"
        // A code fence inside a cmd would end the SKILL.md's json block
        // early when the rendered skill is read back.
        && !cmd.contains("```")
}

/// Collect the `${name}` placeholders of one command.  `$${` (the skill
/// executor's literal escape) is refused: a workflow has no use for it and
/// it would make "every placeholder is a declared input" unprovable here.
fn placeholders<'a>(cmd: &'a str, out: &mut Vec<&'a str>) -> Result<(), WorkflowError> {
    let mut rest = cmd;
    let mut offset = 0usize;
    while let Some(pos) = rest.find("${") {
        let abs = offset + pos;
        if abs > 0 && cmd.as_bytes()[abs - 1] == b'$' {
            return Err(WorkflowError::Inputs("\"$${\" is not supported"));
        }
        let after = &rest[pos + 2..];
        let Some(end) = after.find('}') else {
            return Err(WorkflowError::Inputs("unterminated ${"));
        };
        out.push(&after[..end]);
        offset = abs + 2 + end + 1;
        rest = &cmd[offset..];
    }
    Ok(())
}

fn parse_steps(v: &Value) -> Result<Vec<Step>, WorkflowError> {
    let arr = v
        .get("steps")
        .and_then(Value::as_arr)
        .ok_or(WorkflowError::Shape("steps"))?;
    if arr.is_empty() {
        return Err(WorkflowError::Steps("at least one step is required"));
    }
    if arr.len() > MAX_STEPS {
        return Err(WorkflowError::Steps("more than 64 steps"));
    }
    let mut steps: Vec<Step> = Vec::new();
    for sv in arr {
        let obj = sv.as_obj().ok_or(WorkflowError::Shape("step"))?;
        check_keys(obj, STEP_KEYS)?;
        let id = req_str(sv, "id")?;
        let cmd = req_str(sv, "cmd")?;
        let needs = opt_str_list(sv, "needs")?;
        if !valid_ident(id, MAX_ID) {
            return Err(WorkflowError::Steps("bad step id"));
        }
        if steps.iter().any(|p| p.id == id) {
            return Err(WorkflowError::Steps("duplicate step id"));
        }
        if !valid_cmd(cmd) {
            return Err(WorkflowError::Steps("bad cmd"));
        }
        if needs.len() > MAX_NEEDS {
            return Err(WorkflowError::Steps("more than 16 needs"));
        }
        // `needs` may only name an EARLIER step: no forward references, so
        // no cycles and the file reads top to bottom in run order.
        for (i, n) in needs.iter().enumerate() {
            if !steps.iter().any(|p| &p.id == n) {
                return Err(WorkflowError::Steps("needs must name an earlier step"));
            }
            if needs[..i].contains(n) {
                return Err(WorkflowError::Steps("repeated needs entry"));
            }
        }
        steps.push(Step {
            id: String::from(id),
            cmd: String::from(cmd),
            needs,
        });
    }
    Ok(steps)
}

fn parse_inputs(v: &Value) -> Result<Vec<String>, WorkflowError> {
    let Some(iv) = v.get("inputs") else {
        return Ok(Vec::new());
    };
    let obj = iv.as_obj().ok_or(WorkflowError::Shape("inputs"))?;
    if obj.len() > MAX_INPUTS {
        return Err(WorkflowError::Inputs("more than 8 inputs"));
    }
    let mut names: Vec<String> = Vec::new();
    for (name, spec) in obj {
        if !valid_ident(name, MAX_INPUT_NAME) {
            return Err(WorkflowError::Inputs("bad input name"));
        }
        if names.contains(name) {
            return Err(WorkflowError::Inputs("repeated input"));
        }
        let fields = spec
            .as_obj()
            .ok_or(WorkflowError::Inputs("input must be {\"type\":\"string\"}"))?;
        let only_type = fields.len() == 1 && fields[0].0 == "type";
        if !only_type || fields[0].1.as_str() != Some("string") {
            return Err(WorkflowError::Inputs("input must be {\"type\":\"string\"}"));
        }
        names.push(name.clone());
    }
    Ok(names)
}

/// Parse and fully validate one `nxworkflow/1` document.
pub fn parse(json: &str) -> Result<WorkflowFile, WorkflowError> {
    if json.len() > SKILL_PACKAGE_MAX_BYTES {
        return Err(WorkflowError::TooLarge);
    }
    let v = json_lite::parse(json).map_err(WorkflowError::Json)?;
    let root = v.as_obj().ok_or(WorkflowError::Shape("object"))?;
    // `format` first: a newer revision must be refused as "wrong format",
    // not as "unknown key" for whatever it added.
    if v.get("format").and_then(Value::as_str) != Some(FORMAT) {
        return Err(WorkflowError::Format);
    }
    check_keys(root, ROOT_KEYS)?;

    let name = req_str(&v, "name")?;
    if !valid_name(name) {
        return Err(WorkflowError::Name);
    }
    let version = req_str(&v, "version")?;
    if !valid_version(version) {
        return Err(WorkflowError::Version);
    }
    let publisher = req_str(&v, "publisher")?;
    if !valid_name(publisher) {
        return Err(WorkflowError::Publisher);
    }
    let description = req_str(&v, "description")?;
    if !single_line_ok(description, MAX_DESCRIPTION) {
        return Err(WorkflowError::Text("description"));
    }
    let examples = opt_str_list(&v, "examples")?;
    if examples.len() > MAX_LIST_ITEMS || !examples.iter().all(|e| single_line_ok(e, MAX_EXAMPLE)) {
        return Err(WorkflowError::Text("examples"));
    }
    let tags = opt_str_list(&v, "tags")?;
    if tags.len() > MAX_LIST_ITEMS || !tags.iter().all(|t| valid_tag(t)) {
        return Err(WorkflowError::Text("tags"));
    }
    let tier = match opt_str(&v, "tier")? {
        None => ToolTier::Staged,
        Some(t) => ToolTier::parse(t).ok_or(WorkflowError::Policy("tier"))?,
    };
    // `always` would pin a third-party skill into every planner prompt.
    let inject = match opt_str(&v, "inject")? {
        None | Some("on-match") => Inject::OnMatch,
        Some("never") => Inject::Never,
        Some(_) => return Err(WorkflowError::Policy("inject")),
    };
    let guidance = opt_str(&v, "guidance")?.unwrap_or("");
    let guidance_ok = guidance.len() <= MAX_GUIDANCE
        && guidance.trim() == guidance
        && !guidance.contains("```")
        && !guidance.chars().any(|c| c != '\n' && display_unsafe(c));
    if !guidance_ok {
        return Err(WorkflowError::Text("guidance"));
    }

    let inputs = parse_inputs(&v)?;
    let steps = parse_steps(&v)?;

    let mut used: Vec<&str> = Vec::new();
    for s in &steps {
        placeholders(&s.cmd, &mut used)?;
    }
    if used.iter().any(|u| !inputs.iter().any(|i| i == u)) {
        return Err(WorkflowError::Inputs("${...} names an undeclared input"));
    }
    if inputs.iter().any(|i| !used.contains(&i.as_str())) {
        return Err(WorkflowError::Inputs("input is not used by any step"));
    }

    let w = WorkflowFile {
        name: String::from(name),
        version: String::from(version),
        publisher: String::from(publisher),
        description: String::from(description),
        guidance: String::from(guidance),
        examples,
        tags,
        tier,
        inject,
        inputs,
        steps,
    };
    if w.to_skill_markdown().len() > SKILL_PACKAGE_MAX_BYTES {
        return Err(WorkflowError::TooLarge);
    }
    Ok(w)
}

impl WorkflowFile {
    /// The tool each step calls (first word of its `cmd`), in step order.
    pub fn step_tools(&self) -> impl Iterator<Item = &str> {
        self.steps
            .iter()
            .map(|s| s.cmd.split_ascii_whitespace().next().unwrap_or(""))
    }

    /// The taskgraph manifest (`{"name":…,"steps":[…]}`) the skill executor
    /// runs.  No escapes are needed: ids and cmds were validated free of
    /// `"` and `\`.
    fn dag_json(&self) -> String {
        let mut out = format!("{{\"name\":\"{}\",\"steps\":[", self.name);
        for (i, s) in self.steps.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!("{{\"id\":\"{}\",\"cmd\":\"{}\"", s.id, s.cmd));
            if !s.needs.is_empty() {
                out.push_str(",\"needs\":[");
                for (j, n) in s.needs.iter().enumerate() {
                    if j > 0 {
                        out.push(',');
                    }
                    out.push_str(&format!("\"{n}\""));
                }
                out.push(']');
            }
            out.push('}');
        }
        out.push_str("]}");
        out
    }

    /// Render the equivalent `SKILL.md`.  `agent_manifest::parse_skill`
    /// must accept the result and read back the same values (host test
    /// `workflow_fixtures_accept`); `cost_tokens` is computed, never an
    /// author field.
    pub fn to_skill_markdown(&self) -> String {
        let mut body = String::new();
        if !self.guidance.is_empty() {
            body.push_str(&self.guidance);
            body.push_str("\n\n");
        }
        body.push_str("```json\n");
        body.push_str(&self.dag_json());
        body.push_str("\n```\n");

        let mut out = String::from("---\n");
        out.push_str(&format!("name: {}\n", self.name));
        out.push_str(&format!("description: {}\n", self.description));
        out.push_str(&format!("version: {}\n", self.version));
        out.push_str(&format!("publisher: {}\n", self.publisher));
        out.push_str("origin: workflow\n");
        if !self.examples.is_empty() {
            out.push_str("examples:\n");
            for e in &self.examples {
                out.push_str(&format!("  - {e}\n"));
            }
        }
        if !self.tags.is_empty() {
            out.push_str(&format!("tags: [{}]\n", self.tags.join(", ")));
        }
        out.push_str(match self.inject {
            Inject::Never => "inject: never\n",
            _ => "inject: on-match\n",
        });
        out.push_str(&format!("tier: {}\n", self.tier.label()));
        if !self.inputs.is_empty() {
            out.push_str("params:\n");
            for i in &self.inputs {
                out.push_str(&format!("  {i}: {{ type: string, required: true }}\n"));
            }
        }
        out.push_str(&format!("cost_tokens: {}\n", body.len() / 4));
        out.push_str("---\n");
        out.push_str(&body);
        out
    }
}

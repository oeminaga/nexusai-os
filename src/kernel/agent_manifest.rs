//! Tool manifests, skill packages, and router config — the data files that
//! replace the hard-coded tool/skill/prompt tables the agent control plane
//! used to carry in Rust source. Spec:
//! docs/superpowers/specs/2026-10-11-agent-router-skills-design.md
//!
//! No-hardcoding rule: every tool a model can call, every skill DAG the
//! planner can inject, and every router tuning constant must come from a
//! parsed `tools/<name>.json` / `SKILL.md` / `router.json` file — never a literal
//! table compiled into the kernel. This module is the single parser +
//! validator for all three formats, built on the leaf parsers
//! `json_lite` (strict JSON), `frontmatter` (SKILL.md YAML subset), and
//! `taskgraph` (the DAG manifest grammar already used by the task runner).
//!
//! Every parse function fails loudly: malformed input, unknown keys, and
//! out-of-range values are rejected with a specific `ManifestError` variant
//! rather than silently defaulted, so a typo in an on-device manifest can
//! never silently downgrade a tool's tier or widen the router's blast
//! radius.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::frontmatter::{self, Yaml};
use super::json_lite::{self, Value};
use super::plan_template::est_tokens;
use super::taskgraph;

/// Delegation tier a rendered command requires. Moved here from
/// `agent_tools.rs` (2026-10-11, Task 4) so the tool catalog's tier comes
/// from the same manifest-driven type the router and skill packages use;
/// `agent_tools` re-exports it so existing callers keep compiling.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ToolTier {
    Advisory,
    Staged,
    Full,
}

impl ToolTier {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "advisory" => Some(Self::Advisory),
            "staged" => Some(Self::Staged),
            "full" => Some(Self::Full),
            _ => None,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Advisory => "advisory",
            Self::Staged => "staged",
            Self::Full => "full",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParamSpec {
    pub name: String,
    pub ty: String,
    pub required: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolManifest {
    pub name: String,
    pub description: String,
    pub parameters: Vec<ParamSpec>,
    pub cli_template: String,
    pub tier: ToolTier,
    pub plan_step: bool,
    pub examples: Vec<String>,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    /// The tool sends data off the device (web search, weather, outbound
    /// probes, remote vision). Default `false`. Data, not a Rust deny list:
    /// the planner's worked example never shows request words as an egress
    /// tool's argument (`plan_template`, final review 2026-10-11), so the
    /// prompt cannot demonstrate the PHI egress `planner.rules` forbids.
    pub egress: bool,
    /// Clause completion may supply this tool's one argument from the
    /// operator's own request clause (2026-11-19). Default `false`: the
    /// kernel never authors an argument unless the tool's manifest says
    /// the clause text is a valid one, which holds for search-style tools
    /// ("query the rag for X" is itself a usable query). Board 2026-11-19:
    /// a planner that omitted the RAG step of a three-part request could
    /// not be rescued, because completion only knew argument-free tools.
    /// Requires exactly one required parameter, `plan_step`, not `egress`.
    pub clause_arg: bool,
    /// Agent world model (2026-12-02): declared preconditions and effects,
    /// syntax-checked here; `world_sim::tool_model` checks them against the
    /// fact vocabulary (`.agents/nexusai/world/facts.json`).  Neither key
    /// in the manifest = the tool declares nothing (`NoModel`).
    pub world: WorldSpec,
    /// The tool's effect cannot be undone by the agent (2026-12-02, world
    /// model Task 9): a plan containing it waits for the operator's typed
    /// `yes` before any step runs.  Default `false`.
    pub irreversible: bool,
}

/// Raw `preconditions` / `effects` text from a tool manifest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WorldSpec {
    pub preconditions: Vec<String>,
    /// (effect text, `when` = eventually)
    pub effects: Vec<(String, bool)>,
    /// `effects` is present, even as `[]` (2026-12-24): an empty list is a
    /// statement, "changes no tracked fact", and is checked like any other.
    pub declared: bool,
}

/// At most this many preconditions and this many effects per tool; each
/// entry at most `WORLD_ENTRY_MAX_BYTES` printable ASCII.  Mirrored by
/// `tools/agentic_schema.json` `tool.world`.
pub const WORLD_MAX_ENTRIES: usize = 8;
pub const WORLD_ENTRY_MAX_BYTES: usize = 96;

fn world_entry_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= WORLD_ENTRY_MAX_BYTES
        && s.bytes()
            .all(|c| (0x20..0x7f).contains(&c) && c != b'{' && c != b'}')
}

fn world_from(v: &Value) -> Result<WorldSpec, ManifestError> {
    let preconditions = opt_strs(v, "preconditions")?;
    if preconditions.len() > WORLD_MAX_ENTRIES || !preconditions.iter().all(|p| world_entry_ok(p)) {
        return Err(ManifestError::BadType("preconditions"));
    }
    let mut effects = Vec::new();
    if let Some(arr) = v.get("effects") {
        let arr = arr.as_arr().ok_or(ManifestError::BadType("effects"))?;
        if arr.len() > WORLD_MAX_ENTRIES {
            return Err(ManifestError::BadType("effects"));
        }
        for e in arr {
            let obj = e.as_obj().ok_or(ManifestError::BadType("effects"))?;
            if obj.iter().any(|(k, _)| k != "do" && k != "when") {
                return Err(ManifestError::BadType("effects"));
            }
            let text = e
                .get("do")
                .and_then(Value::as_str)
                .filter(|t| world_entry_ok(t))
                .ok_or(ManifestError::BadType("effects"))?;
            let eventually = match e.get("when").map(Value::as_str) {
                None | Some(Some("now")) => false,
                Some(Some("eventually")) => true,
                _ => return Err(ManifestError::BadType("effects")),
            };
            effects.push((String::from(text), eventually));
        }
    }
    Ok(WorldSpec {
        preconditions,
        effects,
        declared: v.get("effects").is_some(),
    })
}

impl ToolManifest {
    pub fn takes_arg(&self) -> bool {
        self.cli_template.contains("{arg}")
    }
    /// `"<name>"` of the first declared parameter, or an empty string when
    /// the tool takes no arguments.
    pub fn expect_hint(&self) -> String {
        match self.parameters.first() {
            Some(p) => format!("<{}>", p.name),
            None => String::new(),
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Inject {
    Always,
    OnMatch,
    Never,
}

/// Where a stored skill came from.  2026-12-06 (workflow file, spec
/// docs/superpowers/specs/2026-12-06-workflow-file-design.md §8): a
/// deployed `nxworkflow/1` file is stored as a skill tagged `Workflow`, so
/// `agent workflow remove` only ever touches what `agent workflow install`
/// wrote and the `agent skill` verbs can refuse to overwrite it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum SkillOrigin {
    /// Seed or console-authored skill (no `origin` key).
    #[default]
    Local,
    /// Installed from a workflow file (`origin: workflow`).
    Workflow,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillPackage {
    pub name: String,
    pub description: String,
    pub examples: Vec<String>,
    pub tags: Vec<String>,
    pub inject: Inject,
    pub tier: ToolTier,
    pub params: Vec<ParamSpec>,
    pub cost_tokens: usize,
    pub guidance: String,
    pub dag_json: String,
    /// Informational `MAJOR.MINOR.PATCH`; empty when absent.
    pub version: String,
    /// Publisher LABEL (unverified until package signing lands); empty
    /// when absent.
    pub publisher: String,
    pub origin: SkillOrigin,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RouterConfig {
    pub k: usize,
    pub widen: usize,
    pub min_hits: usize,
    pub score_floor: f32,
    pub bm25_k1: f32,
    pub bm25_b: f32,
    pub max_always_skills: usize,
    pub prompt_budget_tokens: usize,
    pub skill_body_budget_tokens: usize,
    pub stopwords: Vec<String>,
    /// First words that mark a request clause as a report of what earlier
    /// steps found, not an action of its own ("summarize what you find",
    /// "report connectivity").  Optional, default empty.  The planner rules
    /// already say a summary is generated after the plan runs and must not
    /// be a step; the router-first plan (`Index::direct_plan`) needs the
    /// same knowledge as data (2026-11-19).  Lower-case words.
    pub report_terms: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestError {
    Json(json_lite::JsonError),
    Frontmatter(frontmatter::FmError),
    Missing(&'static str),
    BadType(&'static str),
    UnknownKey(String),
    BadName,
    BadTier,
    BadInject,
    TooLarge,
    TemplateArgMismatch,
    BodyOverCost {
        est: usize,
        declared: usize,
    },
    NoDagBlock,
    Dag(&'static str),
    OutOfRange(&'static str),
    NameMismatch,
    /// `cli_template` carries a shell/console metacharacter (see
    /// `TEMPLATE_FORBIDDEN`) or a byte outside printable ASCII.
    BadTemplate,
}

pub const TOOL_MANIFEST_MAX_BYTES: usize = 2048;
pub const TOOL_MANIFEST_MAX_COUNT: usize = 128;
pub const SKILL_PACKAGE_MAX_BYTES: usize = 65536;
/// `router.json` cap (the shipped file is ~600 bytes). Enforced HERE, in
/// the parser both the device and the build packer mirror, so an oversized
/// file fails the build — never the boot read (`agent_registry` reads it
/// into a buffer of exactly this size).
pub const ROUTER_CONFIG_MAX_BYTES: usize = 4096;

/// Longest tool / skill / parameter name. File-backed: a tool lives at
/// `/etc/agentic/tools/<name>.json` and a skill at
/// `/etc/agentic/skills/<name>/`, and EFS2 caps every path COMPONENT at
/// 32 bytes (`fs.rs MAX_NAME_LEN`) — 24 + ".json" = 29 keeps the longest
/// manifest file name inside that cap with headroom (2026-10-11: the
/// original 32-char limit produced 33-byte `*.tool.json` names the device
/// FS refused). Mirrored by `tools/agentic_schema.json` `name.max_len`.
pub const NAME_MAX_LEN: usize = 24;

/// Longest alias. Aliases never become file names, so they keep the
/// pre-registry identifier limit — board-observed model spellings such as
/// `agent_workflow_threat_scan` (26) must stay resolvable. Mirrored by
/// `tools/agentic_schema.json` `alias.max_len`.
pub const ALIAS_MAX_LEN: usize = 32;

fn valid_ident(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// `^[a-z0-9][a-z0-9_-]{0,23}$`. Used for tool names, skill
/// directory/name matching, and parameter names.
pub fn valid_name(s: &str) -> bool {
    valid_ident(s, NAME_MAX_LEN)
}

/// `_`/`-`-insensitive identifier equality: the registry namespace rule
/// (`agent_registry` refuses a tool/alias/skill that clashes with another
/// identifier under it, as does `tools/build_agentic_bundle.py`), which is
/// what makes the planner's lenient head resolution
/// (`agent_plan::canonical_step_cmd`) unambiguous — a loosely
/// spelled head can match at most one registered identifier.
pub fn ident_eq_loose(a: &str, b: &str) -> bool {
    let fold = |c: u8| if c == b'-' { b'_' } else { c };
    a.len() == b.len() && a.bytes().zip(b.bytes()).all(|(x, y)| fold(x) == fold(y))
}

/// `^[a-z0-9][a-z0-9_-]{0,31}$` — same alphabet as [`valid_name`], longer
/// limit (see [`ALIAS_MAX_LEN`]).
pub fn valid_alias(s: &str) -> bool {
    valid_ident(s, ALIAS_MAX_LEN)
}

/// Bytes a `cli_template` may not contain. The rendered template becomes a
/// console command line executed on the operator's behalf, so it must stay
/// ONE command: no separators/pipes/background (`;` `|` `&`), no expansion
/// syntax (`$`, backtick), no line breaks. The pre-registry custom-tool
/// parser enforced this (`;` and control bytes); the per-argument
/// sanitizer only covers the `{arg}` substitution, never the template.
pub const TEMPLATE_FORBIDDEN: &[u8] = b";|&$`\n\r";

/// `{arg}` occurrences a `cli_template` may carry. The step renderer
/// substitutes ONE sanitized argument; a second slot would either repeat
/// the model's text into another position of the command line or be left
/// as a literal `{arg}` the console then executes. Mirrored by
/// `tools/agentic_schema.json` `tool.template_max_args`.
pub const TEMPLATE_MAX_ARGS: usize = 1;

/// The `cli_template` byte rule: printable ASCII (0x20..=0x7E) only, and
/// none of [`TEMPLATE_FORBIDDEN`]. Why printable-only (final review
/// 2026-10-11): an ESC (0x1B) or other control byte in a template reaches
/// the operator's terminal verbatim via `agent tool show` and the plan
/// render — a terminal-escape injection vector the metacharacter list
/// never covered — and no console verb needs a non-ASCII byte.
pub fn template_bytes_ok(template: &str) -> bool {
    template
        .bytes()
        .all(|b| (0x20..=0x7e).contains(&b) && !TEMPLATE_FORBIDDEN.contains(&b))
}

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
    "clause_arg",
    "preconditions",
    "effects",
    "irreversible",
];

fn req_str<'a>(v: &'a Value, key: &'static str) -> Result<&'a str, ManifestError> {
    v.get(key)
        .ok_or(ManifestError::Missing(key))?
        .as_str()
        .ok_or(ManifestError::BadType(key))
}

fn opt_strs(v: &Value, key: &'static str) -> Result<Vec<String>, ManifestError> {
    match v.get(key) {
        None => Ok(Vec::new()),
        Some(x) => x.str_array().ok_or(ManifestError::BadType(key)),
    }
}

fn params_from(v: Option<&Value>) -> Result<Vec<ParamSpec>, ManifestError> {
    let Some(obj) = v else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for (name, spec) in obj.as_obj().ok_or(ManifestError::BadType("parameters"))? {
        if !valid_name(name) {
            return Err(ManifestError::BadName);
        }
        let ty = spec
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ManifestError::BadType("parameters.type"))?;
        let required = spec
            .get("required")
            .map(|r| {
                r.as_bool()
                    .ok_or(ManifestError::BadType("parameters.required"))
            })
            .transpose()?
            .unwrap_or(false);
        out.push(ParamSpec {
            name: name.clone(),
            ty: String::from(ty),
            required,
        });
    }
    Ok(out)
}

pub fn parse_tool(json: &str) -> Result<ToolManifest, ManifestError> {
    if json.len() > TOOL_MANIFEST_MAX_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let v = json_lite::parse(json).map_err(ManifestError::Json)?;
    for (k, _) in v.as_obj().ok_or(ManifestError::BadType("root"))? {
        if !TOOL_KEYS.contains(&k.as_str()) {
            return Err(ManifestError::UnknownKey(k.clone()));
        }
    }
    let name = String::from(req_str(&v, "name")?);
    if !valid_name(&name) {
        return Err(ManifestError::BadName);
    }
    let tier = ToolTier::parse(req_str(&v, "tier")?).ok_or(ManifestError::BadTier)?;
    let cli_template = String::from(req_str(&v, "cli_template")?);
    if !template_bytes_ok(&cli_template) {
        return Err(ManifestError::BadTemplate);
    }
    let parameters = params_from(v.get("parameters"))?;
    if cli_template.contains("{arg}") == parameters.is_empty()
        || cli_template.matches("{arg}").count() > TEMPLATE_MAX_ARGS
    {
        return Err(ManifestError::TemplateArgMismatch);
    }
    let plan_step = match v.get("plan_step") {
        None => true,
        Some(b) => b.as_bool().ok_or(ManifestError::BadType("plan_step"))?,
    };
    let aliases = opt_strs(&v, "aliases")?;
    if !aliases.iter().all(|a| valid_alias(a)) {
        return Err(ManifestError::BadName);
    }
    let egress = match v.get("egress") {
        None => false,
        Some(b) => b.as_bool().ok_or(ManifestError::BadType("egress"))?,
    };
    let clause_arg = match v.get("clause_arg") {
        None => false,
        Some(b) => b.as_bool().ok_or(ManifestError::BadType("clause_arg"))?,
    };
    // The clause text may fill one required argument of an on-device plan
    // step, and nothing else: no second parameter to guess, no off-device
    // tool (request words must not leave the device unasked).
    if clause_arg && (!plan_step || egress || parameters.len() != 1 || !parameters[0].required) {
        return Err(ManifestError::BadType("clause_arg"));
    }
    Ok(ToolManifest {
        name,
        description: String::from(req_str(&v, "description")?),
        parameters,
        cli_template,
        tier,
        plan_step,
        examples: opt_strs(&v, "examples")?,
        tags: opt_strs(&v, "tags")?,
        aliases,
        egress,
        clause_arg,
        world: world_from(&v)?,
        irreversible: match v.get("irreversible") {
            None => false,
            Some(b) => b.as_bool().ok_or(ManifestError::BadType("irreversible"))?,
        },
    })
}

pub fn parse_skill(dir_name: &str, markdown: &str) -> Result<SkillPackage, ManifestError> {
    if markdown.len() > SKILL_PACKAGE_MAX_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let doc = frontmatter::split(markdown).map_err(ManifestError::Frontmatter)?;
    let f = &doc.front;
    let sc = |k: &'static str| frontmatter::get(f, k).and_then(Yaml::scalar);
    let name = String::from(sc("name").ok_or(ManifestError::Missing("name"))?);
    if !valid_name(&name) {
        return Err(ManifestError::BadName);
    }
    if name != dir_name {
        return Err(ManifestError::NameMismatch);
    }
    let description = String::from(sc("description").ok_or(ManifestError::Missing("description"))?);
    let cost_tokens: usize = sc("cost_tokens")
        .ok_or(ManifestError::Missing("cost_tokens"))?
        .parse()
        .map_err(|_| ManifestError::BadType("cost_tokens"))?;
    let inject = match sc("inject").unwrap_or("on-match") {
        "always" => Inject::Always,
        "on-match" => Inject::OnMatch,
        "never" => Inject::Never,
        _ => return Err(ManifestError::BadInject),
    };
    let tier = ToolTier::parse(sc("tier").unwrap_or("staged")).ok_or(ManifestError::BadTier)?;
    // Controller ruling (Task 7 review, fix 5): a present-but-wrong-shaped
    // `examples`/`tags` (e.g. a bare scalar) used to silently become an
    // empty Vec, like a typo'd field had simply vanished — matches the
    // `params` key's own `BadType` rejection just below instead.
    let seq = |k: &'static str| -> Result<Vec<String>, ManifestError> {
        match frontmatter::get(f, k) {
            None => Ok(Vec::new()),
            Some(y) => y
                .seq()
                .map(<[String]>::to_vec)
                .ok_or(ManifestError::BadType(k)),
        }
    };
    let mut params = Vec::new();
    if let Some(y) = frontmatter::get(f, "params") {
        let m = y.map().ok_or(ManifestError::BadType("params"))?;
        for (pname, spec) in m {
            let spec = spec.map().ok_or(ManifestError::BadType("params"))?;
            let ty = spec
                .iter()
                .find(|(k, _)| k == "type")
                .and_then(|(_, v)| v.scalar())
                .ok_or(ManifestError::BadType("params.type"))?;
            let required = spec
                .iter()
                .find(|(k, _)| k == "required")
                .and_then(|(_, v)| v.scalar())
                .is_some_and(|s| s == "true");
            params.push(ParamSpec {
                name: pname.clone(),
                ty: String::from(ty),
                required,
            });
        }
    }
    let origin = match sc("origin") {
        None => SkillOrigin::Local,
        Some("workflow") => SkillOrigin::Workflow,
        Some(_) => return Err(ManifestError::BadType("origin")),
    };
    let body = doc.body;
    if est_tokens(body.len()) > cost_tokens {
        return Err(ManifestError::BodyOverCost {
            est: est_tokens(body.len()),
            declared: cost_tokens,
        });
    }
    let open = body.find("```json").ok_or(ManifestError::NoDagBlock)?;
    let after = &body[open + 7..];
    let close = after.find("```").ok_or(ManifestError::NoDagBlock)?;
    let dag_json = after[..close].trim();
    if after[close + 3..].contains("```json") {
        return Err(ManifestError::NoDagBlock);
    }
    taskgraph::parse_manifest(dag_json.as_bytes())
        .map_err(|_| ManifestError::Dag("invalid taskgraph manifest"))?;
    Ok(SkillPackage {
        name,
        description,
        examples: seq("examples")?,
        tags: seq("tags")?,
        inject,
        tier,
        params,
        cost_tokens,
        guidance: String::from(body[..open].trim()),
        dag_json: String::from(dag_json),
        version: String::from(sc("version").unwrap_or("")),
        publisher: String::from(sc("publisher").unwrap_or("")),
        origin,
    })
}

// 2026-10-29 (IEC 62304 §5.5.2): exact float comparison retained
// deliberately: `f != floorf(f)` is an integer-valuedness test on manifest
// numbers — an epsilon comparison would silently accept near-integer
// non-integers at the manifest validation boundary.
#[allow(clippy::float_cmp)]
pub fn parse_router_config(json: &str) -> Result<RouterConfig, ManifestError> {
    const KEYS: &[&str] = &[
        "k",
        "widen",
        "min_hits",
        "score_floor",
        "bm25_k1",
        "bm25_b",
        "max_always_skills",
        "prompt_budget_tokens",
        "skill_body_budget_tokens",
        "stopwords",
        "report_terms",
    ];

    if json.len() > ROUTER_CONFIG_MAX_BYTES {
        return Err(ManifestError::TooLarge);
    }
    let v = json_lite::parse(json).map_err(ManifestError::Json)?;
    for (k, _) in v.as_obj().ok_or(ManifestError::BadType("root"))? {
        if !KEYS.contains(&k.as_str()) {
            return Err(ManifestError::UnknownKey(k.clone()));
        }
    }
    let num = |k: &'static str| -> Result<f32, ManifestError> {
        v.get(k)
            .ok_or(ManifestError::Missing(k))?
            .as_f32()
            .ok_or(ManifestError::BadType(k))
    };
    let uint = |k: &'static str, lo: usize, hi: usize| -> Result<usize, ManifestError> {
        let f = num(k)?;
        if f < 0.0 || f != libm::floorf(f) {
            return Err(ManifestError::BadType(k));
        }
        let u = f as usize;
        if u < lo || u > hi {
            return Err(ManifestError::OutOfRange(k));
        }
        Ok(u)
    };
    let fl = |k: &'static str, lo: f32, hi: f32| -> Result<f32, ManifestError> {
        let f = num(k)?;
        if f < lo || f > hi {
            return Err(ManifestError::OutOfRange(k));
        }
        Ok(f)
    };
    let k = uint("k", 1, 32)?;
    Ok(RouterConfig {
        k,
        widen: uint("widen", 1, 4)?,
        min_hits: uint("min_hits", 1, k)?,
        score_floor: fl("score_floor", 0.0, 100.0)?,
        bm25_k1: fl("bm25_k1", 0.0, 3.0)?,
        bm25_b: fl("bm25_b", 0.0, 1.0)?,
        max_always_skills: uint("max_always_skills", 0, 8)?,
        prompt_budget_tokens: uint("prompt_budget_tokens", 64, 8192)?,
        skill_body_budget_tokens: uint("skill_body_budget_tokens", 64, 8192)?,
        stopwords: v
            .get("stopwords")
            .ok_or(ManifestError::Missing("stopwords"))?
            .str_array()
            .ok_or(ManifestError::BadType("stopwords"))?,
        report_terms: match v.get("report_terms") {
            None => Vec::new(),
            Some(a) => a
                .str_array()
                .ok_or(ManifestError::BadType("report_terms"))?,
        },
    })
}

fn json_str(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = core::fmt::write(out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_strs(out: &mut String, v: &[String]) {
    out.push('[');
    for (i, s) in v.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_str(out, s);
    }
    out.push(']');
}

/// Canonical serializer used by `agent tool add` to persist a `ToolManifest`
/// back to its `tools/<name>.json` file — the exact inverse of `parse_tool` for any
/// value that parser can produce.
pub fn tool_to_json(t: &ToolManifest, out: &mut String) {
    out.push_str("{\"name\":");
    json_str(out, &t.name);
    out.push_str(",\"description\":");
    json_str(out, &t.description);
    out.push_str(",\"parameters\":{");
    for (i, p) in t.parameters.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        json_str(out, &p.name);
        out.push_str(":{\"type\":");
        json_str(out, &p.ty);
        out.push_str(if p.required {
            ",\"required\":true}"
        } else {
            ",\"required\":false}"
        });
    }
    out.push_str("},\"cli_template\":");
    json_str(out, &t.cli_template);
    out.push_str(",\"tier\":\"");
    out.push_str(t.tier.label());
    out.push('"');
    out.push_str(if t.plan_step {
        ",\"plan_step\":true"
    } else {
        ",\"plan_step\":false"
    });
    out.push_str(",\"examples\":");
    json_strs(out, &t.examples);
    out.push_str(",\"tags\":");
    json_strs(out, &t.tags);
    out.push_str(",\"aliases\":");
    json_strs(out, &t.aliases);
    // Only when set: `false` is the parse default, so omitting it keeps
    // every pre-existing manifest's canonical bytes (and audit hash) stable.
    if t.egress {
        out.push_str(",\"egress\":true");
    }
    if t.clause_arg {
        out.push_str(",\"clause_arg\":true");
    }
    if t.irreversible {
        out.push_str(",\"irreversible\":true");
    }
    // World model (2026-12-02): only when declared, for the same
    // canonical-bytes reason as `egress` above.
    if !t.world.preconditions.is_empty() {
        out.push_str(",\"preconditions\":");
        json_strs(out, &t.world.preconditions);
    }
    if t.world.declared {
        out.push_str(",\"effects\":[");
        for (i, (text, eventually)) in t.world.effects.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"do\":");
            json_str(out, text);
            out.push_str(if *eventually {
                ",\"when\":\"eventually\"}"
            } else {
                "}"
            });
        }
        out.push(']');
    }
    out.push('}');
}

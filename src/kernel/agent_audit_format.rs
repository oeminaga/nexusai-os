//! Pure-data types + JSON serializer for `kernel::agent_audit`.
//!
//! Kept as a **leaf module** (no kernel imports, no driver imports) so
//! host tests can `#[path]`-mount it and exercise the serializer on
//! synthetic manifests.  Mirrors the design of
//! `kernel::agent_tag_scanner`, `kernel::llm_codec`, and
//! `kernel::ai_memory_format`.
//!
//! Contents:
//!
//! * Type catalog (`AutonomyMode`, `SynthesisSource`, `ActionKind`,
//!   `ActionResult`, `StderrClass`, `SessionOutcome`, `RecoveryTier`,
//!   plus the record structs and `SessionManifest`).
//! * Schema version + size constants.
//! * `serialize_manifest_json` — hand-rolled canonical JSON serializer
//!   matching the design spec's field order.
//! * `parse_manifest_json` — strict cursor parser for the canonical form
//!   (Phase A.3, landed 2026-08-05).
//!
//! Everything that needs `kernel::crypto`, `kernel::fs`,
//! `kernel::security_config`, or `kernel::ssh_crypto` lives in the
//! sibling `agent_audit.rs` module, which re-exports the types here
//! so external callers still import from `kernel::agent_audit`.

#![allow(dead_code)]

use alloc::string::String;
use alloc::vec::Vec;

/// Tier-2 audit chain anchor width (matches `kernel::audit::CHAIN_HASH_BYTES`).
/// Duplicated here rather than imported so this module stays a leaf.
pub const CHAIN_HASH_BYTES: usize = 32;

/// Hard cap on a single manifest's encrypted bytes.
pub const MANIFEST_MAX_BYTES: usize = 16 * 1024;

/// Schema version embedded in every manifest.
pub const MANIFEST_SCHEMA_VERSION: u32 = 1;

// ── Type catalog ────────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AutonomyMode {
    Off,
    Advisory,
    Staged,
    Full,
}

impl AutonomyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            AutonomyMode::Off => "off",
            AutonomyMode::Advisory => "advisory",
            AutonomyMode::Staged => "staged",
            AutonomyMode::Full => "full",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SynthesisSource {
    Deterministic,
    LlmRemote,
    LlmLocal,
}

impl SynthesisSource {
    pub fn as_str(self) -> &'static str {
        match self {
            SynthesisSource::Deterministic => "deterministic",
            SynthesisSource::LlmRemote => "llm-remote",
            SynthesisSource::LlmLocal => "llm-local",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ActionKind {
    WriteFile,
    ExecCommand,
    ToolCall,
    RagQuery,
    Other,
}

impl ActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionKind::WriteFile => "write_file",
            ActionKind::ExecCommand => "exec_command",
            ActionKind::ToolCall => "tool_call",
            ActionKind::RagQuery => "rag_query",
            ActionKind::Other => "other",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ActionResult {
    Ok,
    Failed,
    Denied,
}

impl ActionResult {
    pub fn as_str(self) -> &'static str {
        match self {
            ActionResult::Ok => "ok",
            ActionResult::Failed => "failed",
            ActionResult::Denied => "denied",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum StderrClass {
    None,
    Syntax,
    Import,
    Runtime,
    Policy,
    PhiRedacted,
}

impl StderrClass {
    pub fn as_str(self) -> &'static str {
        match self {
            StderrClass::None => "none",
            StderrClass::Syntax => "syntax",
            StderrClass::Import => "import",
            StderrClass::Runtime => "runtime",
            StderrClass::Policy => "policy",
            StderrClass::PhiRedacted => "phi-redacted",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SessionOutcome {
    Success,
    Failure,
    Cancelled,
    DeniedByAutonomy,
}

impl SessionOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            SessionOutcome::Success => "success",
            SessionOutcome::Failure => "failure",
            SessionOutcome::Cancelled => "cancelled",
            SessionOutcome::DeniedByAutonomy => "denied-by-autonomy",
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RecoveryTier {
    G1,
    G2,
    G3,
    G4,
    G5,
}

impl RecoveryTier {
    pub fn as_str(self) -> &'static str {
        match self {
            RecoveryTier::G1 => "G1",
            RecoveryTier::G2 => "G2",
            RecoveryTier::G3 => "G3",
            RecoveryTier::G4 => "G4",
            RecoveryTier::G5 => "G5",
        }
    }
}

// ── Manifest substructures ─────────────────────────────────────────────────

#[derive(Clone, Debug)]
pub struct PromptRecord {
    pub hash: u32,
    pub len: usize,
    pub phi_flag: bool,
}

#[derive(Clone, Debug)]
pub struct EvaluationRecord {
    pub conduct: &'static str,
    pub reason: &'static str,
    pub complexity: u32,
    pub topics: u32,
    pub workflow_score: u32,
    pub script_score: u32,
}

#[derive(Clone, Debug)]
pub struct SynthesisRecord {
    pub source: SynthesisSource,
    pub template_id: Option<&'static str>,
    pub llm_prompt_hash: Option<u32>,
    pub llm_response_hash: Option<u32>,
    pub attempts: u32,
    pub retry_feedback_hashes: Vec<u32>,
}

#[derive(Clone, Debug)]
pub struct ReviewCheck {
    pub name: &'static str,
    pub passed: bool,
}

#[derive(Clone, Debug)]
pub struct ReviewRecord {
    pub checks: Vec<ReviewCheck>,
    pub passed: bool,
    pub fail_reason: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub struct ActionRecord {
    pub kind: ActionKind,
    pub target_hash: u32,
    pub target_kind: &'static str,
    pub result: ActionResult,
    pub started_ns: u64,
    pub duration_ns: u64,
    pub rc: Option<i32>,
    pub stderr_class: StderrClass,
    pub output_hash: u32,
    pub output_len: usize,
}

#[derive(Clone, Debug)]
pub struct RecoveryRecord {
    pub entered: bool,
    pub tier: Option<RecoveryTier>,
    pub attempts: u32,
    pub resolved: bool,
}

#[derive(Clone, Debug)]
pub struct SessionManifest {
    pub schema_version: u32,
    pub session_id: String,
    pub started_ns: u64,
    pub completed_ns: u64,
    pub user_id: u32,
    pub role_hash: u32,
    pub autonomy_mode: AutonomyMode,
    pub prompt: PromptRecord,
    pub evaluation: Option<EvaluationRecord>,
    pub synthesis: Option<SynthesisRecord>,
    pub review: Option<ReviewRecord>,
    pub actions: Vec<ActionRecord>,
    pub recovery: RecoveryRecord,
    pub outcome: SessionOutcome,
    pub audit_chain_anchor: [u8; CHAIN_HASH_BYTES],
}

// ── JSON serializer (hand-rolled, no_std-friendly) ────────────────────────

fn write_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = core::fmt::Write::write_fmt(out, format_args!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_u32(out: &mut String, n: u32) {
    let _ = core::fmt::Write::write_fmt(out, format_args!("{n}"));
}

fn write_u64(out: &mut String, n: u64) {
    let _ = core::fmt::Write::write_fmt(out, format_args!("{n}"));
}

fn write_usize(out: &mut String, n: usize) {
    let _ = core::fmt::Write::write_fmt(out, format_args!("{n}"));
}

fn write_i32(out: &mut String, n: i32) {
    let _ = core::fmt::Write::write_fmt(out, format_args!("{n}"));
}

fn write_bool(out: &mut String, b: bool) {
    out.push_str(if b { "true" } else { "false" });
}

fn write_hex_chain(out: &mut String, bytes: &[u8; CHAIN_HASH_BYTES]) {
    out.push('"');
    for b in bytes {
        let _ = core::fmt::Write::write_fmt(out, format_args!("{b:02x}"));
    }
    out.push('"');
}

/// Serialize `manifest` to its canonical JSON form.
pub fn serialize_manifest_json(m: &SessionManifest) -> String {
    let mut out = String::with_capacity(1024);
    out.push('{');

    out.push_str("\"schema_version\":");
    write_u32(&mut out, m.schema_version);
    out.push(',');

    out.push_str("\"session_id\":");
    write_str(&mut out, &m.session_id);
    out.push(',');

    out.push_str("\"started_ns\":");
    write_u64(&mut out, m.started_ns);
    out.push(',');

    out.push_str("\"completed_ns\":");
    write_u64(&mut out, m.completed_ns);
    out.push(',');

    out.push_str("\"user_id\":");
    write_u32(&mut out, m.user_id);
    out.push(',');

    out.push_str("\"role_hash\":");
    write_u32(&mut out, m.role_hash);
    out.push(',');

    out.push_str("\"autonomy_mode\":");
    write_str(&mut out, m.autonomy_mode.as_str());
    out.push(',');

    out.push_str("\"prompt\":{");
    out.push_str("\"hash\":");
    write_u32(&mut out, m.prompt.hash);
    out.push_str(",\"len\":");
    write_usize(&mut out, m.prompt.len);
    out.push_str(",\"phi_flag\":");
    write_bool(&mut out, m.prompt.phi_flag);
    out.push('}');
    out.push(',');

    out.push_str("\"evaluation\":");
    match &m.evaluation {
        Some(e) => {
            out.push('{');
            out.push_str("\"conduct\":");
            write_str(&mut out, e.conduct);
            out.push_str(",\"reason\":");
            write_str(&mut out, e.reason);
            out.push_str(",\"complexity\":");
            write_u32(&mut out, e.complexity);
            out.push_str(",\"topics\":");
            write_u32(&mut out, e.topics);
            out.push_str(",\"workflow_score\":");
            write_u32(&mut out, e.workflow_score);
            out.push_str(",\"script_score\":");
            write_u32(&mut out, e.script_score);
            out.push('}');
        }
        None => out.push_str("null"),
    }
    out.push(',');

    out.push_str("\"synthesis\":");
    match &m.synthesis {
        Some(s) => {
            out.push('{');
            out.push_str("\"source\":");
            write_str(&mut out, s.source.as_str());
            out.push_str(",\"template_id\":");
            match s.template_id {
                Some(t) => write_str(&mut out, t),
                None => out.push_str("null"),
            }
            out.push_str(",\"llm_prompt_hash\":");
            match s.llm_prompt_hash {
                Some(h) => write_u32(&mut out, h),
                None => out.push_str("null"),
            }
            out.push_str(",\"llm_response_hash\":");
            match s.llm_response_hash {
                Some(h) => write_u32(&mut out, h),
                None => out.push_str("null"),
            }
            out.push_str(",\"attempts\":");
            write_u32(&mut out, s.attempts);
            out.push_str(",\"retry_feedback_hashes\":[");
            for (i, h) in s.retry_feedback_hashes.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_u32(&mut out, *h);
            }
            out.push(']');
            out.push('}');
        }
        None => out.push_str("null"),
    }
    out.push(',');

    out.push_str("\"review\":");
    match &m.review {
        Some(r) => {
            out.push('{');
            out.push_str("\"checks\":[");
            for (i, c) in r.checks.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push('{');
                out.push_str("\"name\":");
                write_str(&mut out, c.name);
                out.push_str(",\"passed\":");
                write_bool(&mut out, c.passed);
                out.push('}');
            }
            out.push_str("],\"passed\":");
            write_bool(&mut out, r.passed);
            out.push_str(",\"fail_reason\":");
            match r.fail_reason {
                Some(rsn) => write_str(&mut out, rsn),
                None => out.push_str("null"),
            }
            out.push('}');
        }
        None => out.push_str("null"),
    }
    out.push(',');

    out.push_str("\"actions\":[");
    for (i, a) in m.actions.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('{');
        out.push_str("\"kind\":");
        write_str(&mut out, a.kind.as_str());
        out.push_str(",\"target_hash\":");
        write_u32(&mut out, a.target_hash);
        out.push_str(",\"target_kind\":");
        write_str(&mut out, a.target_kind);
        out.push_str(",\"result\":");
        write_str(&mut out, a.result.as_str());
        out.push_str(",\"started_ns\":");
        write_u64(&mut out, a.started_ns);
        out.push_str(",\"duration_ns\":");
        write_u64(&mut out, a.duration_ns);
        out.push_str(",\"rc\":");
        match a.rc {
            Some(rc) => write_i32(&mut out, rc),
            None => out.push_str("null"),
        }
        out.push_str(",\"stderr_class\":");
        write_str(&mut out, a.stderr_class.as_str());
        out.push_str(",\"output_hash\":");
        write_u32(&mut out, a.output_hash);
        out.push_str(",\"output_len\":");
        write_usize(&mut out, a.output_len);
        out.push('}');
    }
    out.push(']');
    out.push(',');

    out.push_str("\"recovery\":{");
    out.push_str("\"entered\":");
    write_bool(&mut out, m.recovery.entered);
    out.push_str(",\"tier\":");
    match m.recovery.tier {
        Some(t) => write_str(&mut out, t.as_str()),
        None => out.push_str("null"),
    }
    out.push_str(",\"attempts\":");
    write_u32(&mut out, m.recovery.attempts);
    out.push_str(",\"resolved\":");
    write_bool(&mut out, m.recovery.resolved);
    out.push('}');
    out.push(',');

    out.push_str("\"outcome\":");
    write_str(&mut out, m.outcome.as_str());
    out.push(',');

    out.push_str("\"audit_chain_anchor\":");
    write_hex_chain(&mut out, &m.audit_chain_anchor);

    out.push('}');
    out
}

// ── JSON parser (Phase A.3, landed 2026-08-05) ─────────────────────────────
//
// Strict cursor parser for the canonical form emitted by
// `serialize_manifest_json`: fields in serializer order, ASCII-whitespace
// tolerant.  Any deviation returns None (fail-closed): on-disk manifests
// are AEAD-protected, so a parse failure means corruption or schema skew,
// never something to guess around.
//
// The `&'static str` payload fields (conduct/reason/target_kind/check
// names/template_id/fail_reason) are interned with `Box::leak`: manifest
// reads are operator-rare (`agent audit show`) and bounded by
// MANIFEST_MAX_BYTES, so the one-way intern costs a few hundred bytes per
// view.  That trade-off keeps the long-standing struct contract
// (`&'static str` fields) unchanged for every producer.

struct Cursor<'a> {
    s: &'a [u8],
    i: usize,
}

impl<'a> Cursor<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            s: src.as_bytes(),
            i: 0,
        }
    }

    fn ws(&mut self) {
        while self.i < self.s.len() && matches!(self.s[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }

    /// Match a literal exactly; consumes nothing on failure.
    fn lit(&mut self, lit: &str) -> Option<()> {
        self.ws();
        let b = lit.as_bytes();
        if self.s.len() - self.i < b.len() || &self.s[self.i..self.i + b.len()] != b {
            return None;
        }
        self.i += b.len();
        Some(())
    }

    /// Match `"name":` (the serializer emits keys in a fixed order, so an
    /// unexpected key is a hard error).
    fn key(&mut self, name: &str) -> Option<()> {
        let k = self.string()?;
        if k != name {
            return None;
        }
        self.lit(":")
    }

    fn string(&mut self) -> Option<String> {
        self.ws();
        if self.i >= self.s.len() || self.s[self.i] != b'"' {
            return None;
        }
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            if self.i >= self.s.len() {
                return None;
            }
            let b = self.s[self.i];
            self.i += 1;
            match b {
                b'"' => return String::from_utf8(out).ok(),
                b'\\' => {
                    if self.i >= self.s.len() {
                        return None;
                    }
                    let e = self.s[self.i];
                    self.i += 1;
                    match e {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            if self.i + 4 > self.s.len() {
                                return None;
                            }
                            let hex = core::str::from_utf8(&self.s[self.i..self.i + 4]).ok()?;
                            let cp = u32::from_str_radix(hex, 16).ok()?;
                            self.i += 4;
                            let ch = char::from_u32(cp)?;
                            let mut buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                        }
                        _ => return None,
                    }
                }
                _ => out.push(b),
            }
        }
    }

    /// Intern a parsed string as `&'static str` (see module note above).
    fn static_str(&mut self) -> Option<&'static str> {
        let s = self.string()?;
        Some(alloc::boxed::Box::leak(s.into_boxed_str()))
    }

    fn u64v(&mut self) -> Option<u64> {
        self.ws();
        let start = self.i;
        while self.i < self.s.len() && self.s[self.i].is_ascii_digit() {
            self.i += 1;
        }
        if self.i == start {
            return None;
        }
        core::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    fn u32v(&mut self) -> Option<u32> {
        u32::try_from(self.u64v()?).ok()
    }

    fn usizev(&mut self) -> Option<usize> {
        usize::try_from(self.u64v()?).ok()
    }

    fn i32v(&mut self) -> Option<i32> {
        self.ws();
        let neg = self.lit("-").is_some();
        let v = self.u64v()?;
        let v = i64::try_from(v).ok()?;
        i32::try_from(if neg { -v } else { v }).ok()
    }

    fn boolv(&mut self) -> Option<bool> {
        self.ws();
        if self.lit("true").is_some() {
            Some(true)
        } else if self.lit("false").is_some() {
            Some(false)
        } else {
            None
        }
    }

    /// `null` → Some(None); otherwise parse a value.
    fn opt_u32(&mut self) -> Option<Option<u32>> {
        self.ws();
        if self.lit("null").is_some() {
            return Some(None);
        }
        self.u32v().map(Some)
    }

    fn opt_i32(&mut self) -> Option<Option<i32>> {
        self.ws();
        if self.lit("null").is_some() {
            return Some(None);
        }
        self.i32v().map(Some)
    }

    fn opt_static_str(&mut self) -> Option<Option<&'static str>> {
        self.ws();
        if self.lit("null").is_some() {
            return Some(None);
        }
        self.static_str().map(Some)
    }

    fn hex_chain(&mut self) -> Option<[u8; CHAIN_HASH_BYTES]> {
        let s = self.string()?;
        if s.len() != CHAIN_HASH_BYTES * 2 {
            return None;
        }
        let mut out = [0u8; CHAIN_HASH_BYTES];
        for (i, b) in out.iter_mut().enumerate() {
            *b = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(out)
    }
}

fn parse_autonomy(s: &str) -> Option<AutonomyMode> {
    match s {
        "off" => Some(AutonomyMode::Off),
        "advisory" => Some(AutonomyMode::Advisory),
        "staged" => Some(AutonomyMode::Staged),
        "full" => Some(AutonomyMode::Full),
        _ => None,
    }
}

fn parse_synthesis_source(s: &str) -> Option<SynthesisSource> {
    match s {
        "deterministic" => Some(SynthesisSource::Deterministic),
        "llm-remote" => Some(SynthesisSource::LlmRemote),
        "llm-local" => Some(SynthesisSource::LlmLocal),
        _ => None,
    }
}

fn parse_action_kind(s: &str) -> Option<ActionKind> {
    match s {
        "write_file" => Some(ActionKind::WriteFile),
        "exec_command" => Some(ActionKind::ExecCommand),
        "tool_call" => Some(ActionKind::ToolCall),
        "rag_query" => Some(ActionKind::RagQuery),
        "other" => Some(ActionKind::Other),
        _ => None,
    }
}

fn parse_action_result(s: &str) -> Option<ActionResult> {
    match s {
        "ok" => Some(ActionResult::Ok),
        "failed" => Some(ActionResult::Failed),
        "denied" => Some(ActionResult::Denied),
        _ => None,
    }
}

fn parse_stderr_class(s: &str) -> Option<StderrClass> {
    match s {
        "none" => Some(StderrClass::None),
        "syntax" => Some(StderrClass::Syntax),
        "import" => Some(StderrClass::Import),
        "runtime" => Some(StderrClass::Runtime),
        "policy" => Some(StderrClass::Policy),
        "phi-redacted" => Some(StderrClass::PhiRedacted),
        _ => None,
    }
}

fn parse_recovery_tier(s: &str) -> Option<RecoveryTier> {
    match s {
        "G1" => Some(RecoveryTier::G1),
        "G2" => Some(RecoveryTier::G2),
        "G3" => Some(RecoveryTier::G3),
        "G4" => Some(RecoveryTier::G4),
        "G5" => Some(RecoveryTier::G5),
        _ => None,
    }
}

fn parse_outcome(s: &str) -> Option<SessionOutcome> {
    match s {
        "success" => Some(SessionOutcome::Success),
        "failure" => Some(SessionOutcome::Failure),
        "cancelled" => Some(SessionOutcome::Cancelled),
        "denied-by-autonomy" => Some(SessionOutcome::DeniedByAutonomy),
        _ => None,
    }
}

fn parse_evaluation(c: &mut Cursor) -> Option<EvaluationRecord> {
    c.key("conduct")?;
    let conduct = c.static_str()?;
    c.lit(",")?;
    c.key("reason")?;
    let reason = c.static_str()?;
    c.lit(",")?;
    c.key("complexity")?;
    let complexity = c.u32v()?;
    c.lit(",")?;
    c.key("topics")?;
    let topics = c.u32v()?;
    c.lit(",")?;
    c.key("workflow_score")?;
    let workflow_score = c.u32v()?;
    c.lit(",")?;
    c.key("script_score")?;
    let script_score = c.u32v()?;
    Some(EvaluationRecord {
        conduct,
        reason,
        complexity,
        topics,
        workflow_score,
        script_score,
    })
}

fn parse_synthesis(c: &mut Cursor) -> Option<SynthesisRecord> {
    c.key("source")?;
    let source = parse_synthesis_source(&c.string()?)?;
    c.lit(",")?;
    c.key("template_id")?;
    let template_id = c.opt_static_str()?;
    c.lit(",")?;
    c.key("llm_prompt_hash")?;
    let llm_prompt_hash = c.opt_u32()?;
    c.lit(",")?;
    c.key("llm_response_hash")?;
    let llm_response_hash = c.opt_u32()?;
    c.lit(",")?;
    c.key("attempts")?;
    let attempts = c.u32v()?;
    c.lit(",")?;
    c.key("retry_feedback_hashes")?;
    c.lit("[")?;
    let mut hashes = Vec::new();
    c.ws();
    if c.lit("]").is_none() {
        loop {
            hashes.push(c.u32v()?);
            c.ws();
            if c.lit("]").is_some() {
                break;
            }
            c.lit(",")?;
        }
    }
    Some(SynthesisRecord {
        source,
        template_id,
        llm_prompt_hash,
        llm_response_hash,
        attempts,
        retry_feedback_hashes: hashes,
    })
}

fn parse_review(c: &mut Cursor) -> Option<ReviewRecord> {
    c.key("checks")?;
    c.lit("[")?;
    let mut checks = Vec::new();
    c.ws();
    if c.lit("]").is_none() {
        loop {
            c.lit("{")?;
            c.key("name")?;
            let name = c.static_str()?;
            c.lit(",")?;
            c.key("passed")?;
            let passed = c.boolv()?;
            c.lit("}")?;
            checks.push(ReviewCheck { name, passed });
            c.ws();
            if c.lit("]").is_some() {
                break;
            }
            c.lit(",")?;
        }
    }
    c.lit(",")?;
    c.key("passed")?;
    let passed = c.boolv()?;
    c.lit(",")?;
    c.key("fail_reason")?;
    let fail_reason = c.opt_static_str()?;
    Some(ReviewRecord {
        checks,
        passed,
        fail_reason,
    })
}

fn parse_action(c: &mut Cursor) -> Option<ActionRecord> {
    c.key("kind")?;
    let kind = parse_action_kind(&c.string()?)?;
    c.lit(",")?;
    c.key("target_hash")?;
    let target_hash = c.u32v()?;
    c.lit(",")?;
    c.key("target_kind")?;
    let target_kind = c.static_str()?;
    c.lit(",")?;
    c.key("result")?;
    let result = parse_action_result(&c.string()?)?;
    c.lit(",")?;
    c.key("started_ns")?;
    let started_ns = c.u64v()?;
    c.lit(",")?;
    c.key("duration_ns")?;
    let duration_ns = c.u64v()?;
    c.lit(",")?;
    c.key("rc")?;
    let rc = c.opt_i32()?;
    c.lit(",")?;
    c.key("stderr_class")?;
    let stderr_class = parse_stderr_class(&c.string()?)?;
    c.lit(",")?;
    c.key("output_hash")?;
    let output_hash = c.u32v()?;
    c.lit(",")?;
    c.key("output_len")?;
    let output_len = c.usizev()?;
    Some(ActionRecord {
        kind,
        target_hash,
        target_kind,
        result,
        started_ns,
        duration_ns,
        rc,
        stderr_class,
        output_hash,
        output_len,
    })
}

/// Parse the canonical JSON emitted by `serialize_manifest_json` back into
/// a `SessionManifest`.  Strict: any deviation (field order, type, or enum
/// spelling) returns None.
pub fn parse_manifest_json(src: &str) -> Option<SessionManifest> {
    let c = &mut Cursor::new(src);
    c.lit("{")?;

    c.key("schema_version")?;
    let schema_version = c.u32v()?;
    c.lit(",")?;
    c.key("session_id")?;
    let session_id = c.string()?;
    c.lit(",")?;
    c.key("started_ns")?;
    let started_ns = c.u64v()?;
    c.lit(",")?;
    c.key("completed_ns")?;
    let completed_ns = c.u64v()?;
    c.lit(",")?;
    c.key("user_id")?;
    let user_id = c.u32v()?;
    c.lit(",")?;
    c.key("role_hash")?;
    let role_hash = c.u32v()?;
    c.lit(",")?;
    c.key("autonomy_mode")?;
    let autonomy_mode = parse_autonomy(&c.string()?)?;
    c.lit(",")?;

    c.key("prompt")?;
    c.lit("{")?;
    c.key("hash")?;
    let prompt_hash = c.u32v()?;
    c.lit(",")?;
    c.key("len")?;
    let prompt_len = c.usizev()?;
    c.lit(",")?;
    c.key("phi_flag")?;
    let prompt_phi = c.boolv()?;
    c.lit("}")?;
    c.lit(",")?;

    c.key("evaluation")?;
    c.ws();
    let evaluation = if c.lit("null").is_some() {
        None
    } else {
        c.lit("{")?;
        let e = parse_evaluation(c)?;
        c.lit("}")?;
        Some(e)
    };
    c.lit(",")?;

    c.key("synthesis")?;
    c.ws();
    let synthesis = if c.lit("null").is_some() {
        None
    } else {
        c.lit("{")?;
        let s = parse_synthesis(c)?;
        c.lit("}")?;
        Some(s)
    };
    c.lit(",")?;

    c.key("review")?;
    c.ws();
    let review = if c.lit("null").is_some() {
        None
    } else {
        c.lit("{")?;
        let r = parse_review(c)?;
        c.lit("}")?;
        Some(r)
    };
    c.lit(",")?;

    c.key("actions")?;
    c.lit("[")?;
    let mut actions = Vec::new();
    c.ws();
    if c.lit("]").is_none() {
        loop {
            c.lit("{")?;
            actions.push(parse_action(c)?);
            c.lit("}")?;
            c.ws();
            if c.lit("]").is_some() {
                break;
            }
            c.lit(",")?;
        }
    }
    c.lit(",")?;

    c.key("recovery")?;
    c.lit("{")?;
    c.key("entered")?;
    let rec_entered = c.boolv()?;
    c.lit(",")?;
    c.key("tier")?;
    c.ws();
    let rec_tier = if c.lit("null").is_some() {
        None
    } else {
        Some(parse_recovery_tier(&c.string()?)?)
    };
    c.lit(",")?;
    c.key("attempts")?;
    let rec_attempts = c.u32v()?;
    c.lit(",")?;
    c.key("resolved")?;
    let rec_resolved = c.boolv()?;
    c.lit("}")?;
    c.lit(",")?;

    c.key("outcome")?;
    let outcome = parse_outcome(&c.string()?)?;
    c.lit(",")?;

    c.key("audit_chain_anchor")?;
    let audit_chain_anchor = c.hex_chain()?;

    c.lit("}")?;
    c.ws();
    if c.i != c.s.len() {
        return None; // trailing garbage
    }

    Some(SessionManifest {
        schema_version,
        session_id,
        started_ns,
        completed_ns,
        user_id,
        role_hash,
        autonomy_mode,
        prompt: PromptRecord {
            hash: prompt_hash,
            len: prompt_len,
            phi_flag: prompt_phi,
        },
        evaluation,
        synthesis,
        review,
        actions,
        recovery: RecoveryRecord {
            entered: rec_entered,
            tier: rec_tier,
            attempts: rec_attempts,
            resolved: rec_resolved,
        },
        outcome,
        audit_chain_anchor,
    })
}

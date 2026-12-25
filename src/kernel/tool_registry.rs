/// Tool registry for agentic OS kernel.
///
/// This module provides an extensible framework for registering and invoking tools
/// that the LLM planner can call to execute actions on the system. Tools are identified
/// by name and support structured inputs/outputs.
///
/// Supported tool categories:
/// - `FileOps`: read, write, list, delete filesystem operations
/// - `SystemCmd`: execute shell commands (subject to firewall policy)
/// - Query: inspect system state (metrics, logs, configs)
/// - Control: manage services, workflows, agent modes
///
/// Tool execution is gated on the agent autonomy mode in `invoke_tool`
/// (see `autonomy_allows`): Query from Advisory, `FileOps` from Staged,
/// Control only at Full; disabled/uninitialized agent control denies all.
/// No `SystemCmd` tools are registered yet; adding one also requires
/// consulting the firewall policy in the gate.
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;
use core::fmt::Write as _;

/// Maximum number of registered tools.
pub const MAX_REGISTERED_TOOLS: usize = 32;

/// Maximum length of tool name.
pub const MAX_TOOL_NAME_LEN: usize = 32;

/// Maximum length of tool parameter JSON.
pub const MAX_TOOL_PARAMS_LEN: usize = 256;

/// Maximum length of tool result/output.
pub const MAX_TOOL_RESULT_LEN: usize = 512;

/// Tool execution result.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ToolExecutionStatus {
    Success = 0,
    InvalidParams = 1,
    Denied = 2,
    NotFound = 3,
    Failed = 4,
    Timeout = 5,
}

impl ToolExecutionStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::InvalidParams => "invalid_params",
            Self::Denied => "denied",
            Self::NotFound => "not_found",
            Self::Failed => "failed",
            Self::Timeout => "timeout",
        }
    }
}

/// Tool result wrapper.
#[derive(Clone)]
pub struct ToolResult {
    pub status: ToolExecutionStatus,
    pub output: String,
}

impl ToolResult {
    pub fn success(output: &str) -> Self {
        Self {
            status: ToolExecutionStatus::Success,
            output: String::from(output),
        }
    }

    pub fn denied(reason: &str) -> Self {
        Self {
            status: ToolExecutionStatus::Denied,
            output: String::from(reason),
        }
    }

    pub fn error(status: ToolExecutionStatus, msg: &str) -> Self {
        Self {
            status,
            output: String::from(msg),
        }
    }
}

impl fmt::Display for ToolResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.status.label(), self.output)
    }
}

/// Tool definition: metadata and execution handler.
pub struct ToolDefinition {
    pub name: &'static str,
    pub category: ToolCategory,
    pub description: &'static str,
    pub params_schema: &'static str, // JSON schema
    /// (`params_json`, `now_ticks`) -> result.  `now_ticks` is the caller's
    /// uptime tick, forwarded to agent-control APIs that stamp state.
    pub handler: fn(&str, u64) -> ToolResult,
}

/// Tool category for classification and policy enforcement.
#[repr(u8)]
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ToolCategory {
    FileOps = 1,
    SystemCmd = 2,
    Query = 3,
    Control = 4,
}

impl ToolCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::FileOps => "file_ops",
            Self::SystemCmd => "system_cmd",
            Self::Query => "query",
            Self::Control => "control",
        }
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Minimal JSON field extraction
// ─────────────────────────────────────────────────────────────────────────────
//
// Tool params are small flat objects (<= MAX_TOOL_PARAMS_LEN) produced by the
// on-device planner, so pulling in a full JSON parser for a handful of keys
// is unwarranted.  Values containing backslash escapes are rejected outright:
// silently unescaping agent-supplied paths/content would open a
// canonicalization gap between the policy decision and the fs layer.

/// Slice of `json` just past `"key":`, with surrounding whitespace removed.
/// Zero-alloc (2026-08-27): the old form `alloc::format!("\"{}\"", key)`
/// heap-allocated once per key lookup on every tool invocation.  Scanning
/// for the key bytes bracketed by literal quotes is safe here because
/// values containing escapes are rejected outright below, so a quoted key
/// can never hide inside a value string.
fn json_field_span<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let bytes = json.as_bytes();
    let mut from = 0usize;
    loop {
        let rel = json.get(from..)?.find(key)?;
        let pos = from + rel;
        if pos >= 1 && bytes[pos - 1] == b'"' && bytes.get(pos + key.len()) == Some(&b'"') {
            let start = pos + key.len() + 1;
            return json[start..]
                .trim_start()
                .strip_prefix(':')
                .map(str::trim_start);
        }
        from = pos + 1;
    }
}

fn json_get_str<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let rest = json_field_span(json, key)?.strip_prefix('"')?;
    let end = rest.find('"')?;
    let value = &rest[..end];
    if value.contains('\\') {
        return None;
    }
    Some(value)
}

fn json_get_bool(json: &str, key: &str) -> Option<bool> {
    let rest = json_field_span(json, key)?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn json_get_u64(json: &str, key: &str) -> Option<u64> {
    let rest = json_field_span(json, key)?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    rest[..digits].parse().ok()
}

/// Upper bound on tool payload text, leaving headroom under
/// `MAX_TOOL_RESULT_LEN` for truncation markers.
const MAX_TOOL_PAYLOAD: usize = 384;

fn fs_err(tool: &str, e: crate::kernel::fs::FsError) -> ToolResult {
    ToolResult::error(
        ToolExecutionStatus::Failed,
        &alloc::format!("{}: fs_err={}", tool, e as u8),
    )
}

// ─────────────────────────────────────────────────────────────────────────────
// Built-in tool implementations
// ─────────────────────────────────────────────────────────────────────────────

/// Built-in tool: read file contents (bounded; binary-safe marker).
fn tool_file_read(params_json: &str, _now_ticks: u64) -> ToolResult {
    use crate::kernel::fs;

    let Some(path) = json_get_str(params_json, "path") else {
        return ToolResult::error(
            ToolExecutionStatus::InvalidParams,
            "file_read: missing \"path\"",
        );
    };
    if !crate::kernel::fs_acl::read_allowed(path) {
        return ToolResult::denied("file_read: denied by ACL");
    }
    let max = json_get_u64(params_json, "max_bytes")
        .unwrap_or(MAX_TOOL_PAYLOAD as u64)
        .min(MAX_TOOL_PAYLOAD as u64) as usize;
    let mut buf = [0u8; MAX_TOOL_PAYLOAD];
    match fs::read_file_path(path, &mut buf[..max]) {
        Ok(n) => {
            let total = fs::stat_path(path).map_or(n, |(_, size)| size as usize);
            let mut out = String::from(core::str::from_utf8(&buf[..n]).unwrap_or("<binary>"));
            if n < total {
                let _ = write!(out, "...[{n}B of {total}B]");
            }
            ToolResult::success(&out)
        }
        Err(e) => fs_err("file_read", e),
    }
}

/// Built-in tool: write to file.  `append:false` overwrites.
fn tool_file_write(params_json: &str, _now_ticks: u64) -> ToolResult {
    use crate::kernel::fs;

    let (Some(path), Some(content)) = (
        json_get_str(params_json, "path"),
        json_get_str(params_json, "content"),
    ) else {
        return ToolResult::error(
            ToolExecutionStatus::InvalidParams,
            "file_write: missing \"path\" or \"content\"",
        );
    };
    if !crate::kernel::fs_acl::write_allowed(path) {
        return ToolResult::denied("file_write: denied by ACL");
    }
    let data = content.as_bytes();
    let result = if json_get_bool(params_json, "append").unwrap_or(false) {
        match fs::append_file_path(path, data) {
            Ok(()) => Ok(data.len()),
            Err(fs::FsError::NotFound) => fs::create_file_path(path, data).map(|_| data.len()),
            Err(e) => Err(e),
        }
    } else {
        // The fs has no truncate API, so overwrite = delete + recreate.  The
        // window between the two is power-cut unsafe — the same exposure
        // class as the fs metadata persist path until a journal lands.
        if matches!(fs::resolve_path(path), Ok(Some(_))) {
            if let Err(e) = fs::delete_path(path) {
                return fs_err("file_write", e);
            }
        }
        fs::create_file_path(path, data).map(|_| data.len())
    };
    match result {
        Ok(n) => ToolResult::success(&alloc::format!("wrote {n}B to {path}")),
        Err(e) => fs_err("file_write", e),
    }
}

/// Built-in tool: list directory (first 24 entries, space-separated).
fn tool_file_list(params_json: &str, _now_ticks: u64) -> ToolResult {
    use crate::kernel::fs;

    let path = json_get_str(params_json, "path").unwrap_or("/");
    if !crate::kernel::fs_acl::read_allowed(path) {
        return ToolResult::denied("file_list: denied by ACL");
    }
    let inode = match fs::resolve_path(path) {
        Ok(Some(id)) => id,
        Ok(None) => {
            return ToolResult::error(
                ToolExecutionStatus::NotFound,
                &alloc::format!("file_list: not found: {path}"),
            )
        }
        Err(e) => return fs_err("file_list", e),
    };
    let mut entries = [fs::DirListEntry::empty(); 24];
    match fs::list_dir(inode, &mut entries) {
        Ok(count) => {
            let mut out = String::new();
            for entry in entries.iter().take(count) {
                if out.len() > MAX_TOOL_PAYLOAD {
                    out.push_str("...[+more]");
                    break;
                }
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(
                    core::str::from_utf8(&entry.name[..entry.name_len as usize]).unwrap_or("?"),
                );
                if entry.node_type == fs::NodeType::Directory {
                    out.push('/');
                }
            }
            ToolResult::success(&out)
        }
        Err(e) => fs_err("file_list", e),
    }
}

/// Built-in tool: query system metrics (live snapshot, not canned).
fn tool_query_metrics(params_json: &str, _now_ticks: u64) -> ToolResult {
    use crate::kernel::{allocator, fs, metrics};

    match json_get_str(params_json, "metric") {
        Some("cpu") => {
            let snap = metrics::snapshot();
            ToolResult::success(&alloc::format!(
                "cpu_busy={}% npu_busy={}%",
                snap.cpu_busy_percent,
                snap.npu_busy_percent,
            ))
        }
        Some("memory") => {
            let heap = allocator::heap_stats();
            ToolResult::success(&alloc::format!(
                "heap_used={}B allocs={} frees={} oom={}",
                heap.bytes_allocated.saturating_sub(heap.bytes_freed),
                heap.alloc_count,
                heap.free_count,
                heap.oom_count,
            ))
        }
        Some("network") => {
            let snap = metrics::latest_snapshot();
            ToolResult::success(&alloc::format!(
                "net_rx={}B net_tx={}B",
                snap.net_rx_bytes,
                snap.net_tx_bytes,
            ))
        }
        Some("disk") => {
            let (inode_used, inode_cap, block_used, block_cap) = fs::capacity_summary();
            ToolResult::success(&alloc::format!(
                "inodes={inode_used}/{inode_cap} blocks={block_used}/{block_cap}",
            ))
        }
        _ => {
            let snap = metrics::latest_snapshot();
            let mut buf = [0u8; 256];
            let n = metrics::snapshot_to_str(&snap, &mut buf);
            ToolResult::success(core::str::from_utf8(&buf[..n]).unwrap_or("metrics unavailable"))
        }
    }
}

/// Built-in tool: query agent status.
fn tool_query_agent_status(_params_json: &str, _now_ticks: u64) -> ToolResult {
    let status = crate::kernel::agent_control::status();
    ToolResult::success(&alloc::format!(
        "enabled={},autonomy={:?},background_job={:?}",
        status.enabled,
        status.autonomy_mode,
        status.background_job_kind
    ))
}

/// Built-in tool: set agent autonomy mode.
///
/// Note the interaction with the invoke gate: Control tools require Full
/// autonomy, so this can de-escalate (Full -> anything) but the agent can
/// never escalate itself out of Off/Advisory — that stays an operator
/// action via the console CLI, by design.
fn tool_control_set_autonomy(params_json: &str, now_ticks: u64) -> ToolResult {
    use crate::kernel::agent_control::{self, AutonomyMode};

    let mode = match json_get_str(params_json, "mode") {
        Some("off") => AutonomyMode::Off,
        Some("advisory") => AutonomyMode::Advisory,
        Some("staged") => AutonomyMode::Staged,
        Some("full") => AutonomyMode::Full,
        _ => {
            return ToolResult::error(
                ToolExecutionStatus::InvalidParams,
                "control_set_autonomy: mode must be off|advisory|staged|full",
            )
        }
    };
    if agent_control::set_autonomy_mode(mode, now_ticks) {
        ToolResult::success(&alloc::format!("autonomy={mode:?}"))
    } else {
        ToolResult::error(
            ToolExecutionStatus::Failed,
            "control_set_autonomy: agent control unavailable",
        )
    }
}

/// Built-in tool: list workflows.
fn tool_query_workflows(_params_json: &str, _now_ticks: u64) -> ToolResult {
    ToolResult::success(
        "available_workflows: log_review, firewall_audit, threat_scan, error_triage",
    )
}

/// Built-in tool: queue workflow.
fn tool_control_queue_workflow(params_json: &str, now_ticks: u64) -> ToolResult {
    use crate::kernel::agent_control::{self, BackgroundJobQueueResult};

    let Some(name) = json_get_str(params_json, "workflow") else {
        return ToolResult::error(
            ToolExecutionStatus::InvalidParams,
            "control_queue_workflow: missing \"workflow\"",
        );
    };
    // The tool schema spells names with underscores; the queue API takes
    // hyphens ("log-review").  Accept both.
    let normalized = name.replace('_', "-");
    match agent_control::queue_background_workflow(&normalized, now_ticks) {
        BackgroundJobQueueResult::Queued => {
            ToolResult::success(&alloc::format!("workflow queued: {normalized}"))
        }
        BackgroundJobQueueResult::Busy => ToolResult::error(
            ToolExecutionStatus::Failed,
            "control_queue_workflow: background job busy",
        ),
        BackgroundJobQueueResult::Rejected => ToolResult::error(
            ToolExecutionStatus::InvalidParams,
            "control_queue_workflow: unknown workflow or agent disabled",
        ),
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Global tool registry
// ─────────────────────────────────────────────────────────────────────────────

static mut TOOL_REGISTRY: [Option<&'static ToolDefinition>; MAX_REGISTERED_TOOLS] =
    [None; MAX_REGISTERED_TOOLS];
static mut TOOL_COUNT: usize = 0;

/// Initialize the tool registry with built-in tools.
pub fn init_builtin_tools() {
    // Safety: single-threaded cooperative kernel — the tool registry is only mutated from the agent/CLI control path.
    unsafe {
        TOOL_COUNT = 0;

        // FileOps tools
        let _ = register_tool(&ToolDefinition {
            name: "file_read",
            category: ToolCategory::FileOps,
            description: "Read file contents",
            params_schema: r#"{"path":"string","max_bytes":"u32"}"#,
            handler: tool_file_read,
        });

        let _ = register_tool(&ToolDefinition {
            name: "file_write",
            category: ToolCategory::FileOps,
            description: "Write to file",
            params_schema: r#"{"path":"string","content":"string","append":false}"#,
            handler: tool_file_write,
        });

        let _ = register_tool(&ToolDefinition {
            name: "file_list",
            category: ToolCategory::FileOps,
            description: "List directory contents",
            params_schema: r#"{"path":"string"}"#,
            handler: tool_file_list,
        });

        // Query tools
        let _ = register_tool(&ToolDefinition {
            name: "query_metrics",
            category: ToolCategory::Query,
            description: "Query system metrics",
            params_schema: r#"{"metric":"cpu|memory|network|disk"}"#,
            handler: tool_query_metrics,
        });

        let _ = register_tool(&ToolDefinition {
            name: "query_agent_status",
            category: ToolCategory::Query,
            description: "Get agent control status",
            params_schema: r"{}",
            handler: tool_query_agent_status,
        });

        let _ = register_tool(&ToolDefinition {
            name: "query_workflows",
            category: ToolCategory::Query,
            description: "List available workflows",
            params_schema: r"{}",
            handler: tool_query_workflows,
        });

        // Control tools
        let _ = register_tool(&ToolDefinition {
            name: "control_set_autonomy",
            category: ToolCategory::Control,
            description: "Set agent autonomy mode",
            params_schema: r#"{"mode":"advisory|staged|full"}"#,
            handler: tool_control_set_autonomy,
        });

        let _ = register_tool(&ToolDefinition {
            name: "control_queue_workflow",
            category: ToolCategory::Control,
            description: "Queue a workflow for execution",
            params_schema: r#"{"workflow":"log_review|firewall_audit|threat_scan|error_triage"}"#,
            handler: tool_control_queue_workflow,
        });
    }
}

/// Register a tool in the global registry.
/// Returns the tool index on success, or None if registry is full.
pub fn register_tool(tool: &'static ToolDefinition) -> Option<usize> {
    // Safety: single-threaded cooperative kernel — tool registry (see init_builtin_tools).
    unsafe {
        if TOOL_COUNT >= MAX_REGISTERED_TOOLS {
            return None;
        }
        TOOL_REGISTRY[TOOL_COUNT] = Some(tool);
        let idx = TOOL_COUNT;
        TOOL_COUNT += 1;
        Some(idx)
    }
}

/// Lookup a tool by name.
pub fn lookup_tool(name: &str) -> Option<&'static ToolDefinition> {
    // Safety: single-threaded cooperative kernel — tool registry (see init_builtin_tools).
    unsafe {
        for item in TOOL_REGISTRY.iter().take(TOOL_COUNT) {
            if let Some(tool) = *item {
                if tool.name == name {
                    return Some(tool);
                }
            }
        }
        None
    }
}

/// Autonomy gate for tool execution (SOC2 CC6.1 / IEC 62304 §5.1: agent
/// actions must be mediated by the declared autonomy mode).
///
/// Fail-closed: if agent control is uninitialized or disabled, every
/// category is denied.  Query tools are read-only observation and are
/// allowed from Advisory up; `FileOps` mutate on-device state and require
/// Staged; Control tools change agent/system posture and require Full.
/// No `SystemCmd` tools are registered today; when one is added it must
/// additionally consult the firewall policy before execution.
fn autonomy_allows(category: ToolCategory) -> bool {
    use crate::kernel::agent_control::AutonomyMode;

    let status = crate::kernel::agent_control::status();
    if !status.enabled {
        return false;
    }
    match status.autonomy_mode {
        AutonomyMode::Off => false,
        AutonomyMode::Advisory => category == ToolCategory::Query,
        AutonomyMode::Staged => {
            matches!(category, ToolCategory::Query | ToolCategory::FileOps)
        }
        AutonomyMode::Full => true,
    }
}

/// Execute a tool by name with given parameters.
/// Returns result or `NotFound` if tool doesn't exist.
pub fn invoke_tool(name: &str, params_json: &str, now_ticks: u64) -> ToolResult {
    let Some(tool) = lookup_tool(name) else {
        return ToolResult::error(
            ToolExecutionStatus::NotFound,
            &alloc::format!("Tool not found: {name}"),
        );
    };
    if !autonomy_allows(tool.category) {
        crate::kernel::agent_control::record_tool_invocation(false, true);
        return ToolResult::denied(&alloc::format!(
            "Tool {} ({}) denied by autonomy policy",
            name,
            tool.category.label(),
        ));
    }
    let result = (tool.handler)(params_json, now_ticks);
    crate::kernel::agent_control::record_tool_invocation(
        result.status == ToolExecutionStatus::Success,
        result.status == ToolExecutionStatus::Denied,
    );
    result
}

/// List all registered tools.
pub fn list_tools() -> Vec<&'static ToolDefinition> {
    // Safety: single-threaded cooperative kernel — tool registry (see init_builtin_tools).
    unsafe {
        let mut result = Vec::with_capacity(TOOL_COUNT);
        for item in TOOL_REGISTRY.iter().take(TOOL_COUNT) {
            if let Some(tool) = *item {
                result.push(tool);
            }
        }
        result
    }
}

/// Get tool count.
pub fn tool_count() -> usize {
    unsafe { TOOL_COUNT }
}

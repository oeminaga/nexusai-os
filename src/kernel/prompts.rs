//! System-prompt store with encryption at rest.
//!
//! Every system-prompt string the CLI assembles for the remote chat
//! path used to be a compiled-in `&'static str` constant in
//! `kernel::cli` — editing the prompt meant rebuilding the kernel.
//! This module turns those constants into operator-editable text
//! backed by AES-256-GCM-encrypted files in the kernel FS:
//!
//!     /etc/agentic/prompts/<name>.bin   ← AES-256-GCM ciphertext
//!
//! Encryption details:
//!   * Key: HKDF-Expand(SHA-256, `vault.master_key`, "nexusai-prompts-store-v1", 32)
//!     — a per-store subkey derived from the global vault master key so
//!     rotating the master key invalidates every prompt override at once.
//!   * Wire format: `[nonce:12 random] || [ciphertext:N] || [tag:16]`
//!     (matches `crypto::encrypt_aes256_gcm` exactly).
//!   * AAD: the catalog name as ASCII bytes — binds each ciphertext to
//!     the slot it was written into, so an attacker can't shuffle a
//!     prompt override from `safety` into `persona`.
//!
//! Read flow:
//!   1. Check in-memory cache; return cached String if present.
//!   2. Read ciphertext from FS; if absent / empty / decrypt fails,
//!      fall back to the compiled-in default from `PROMPT_CATALOG`.
//!   3. Cache the resolved value.
//!
//! Write flow:
//!   1. Require `vault_initialized()`.  Return `vault-uninit` otherwise.
//!   2. Derive subkey, encrypt with AAD = name.
//!   3. Upsert the ciphertext file.
//!   4. Log to the audit chain (resource = `system_prompt`; `agentic/prompts`
//!      for the `planner.*` / `synthesis.*` templates — see [`log_audit`]).
//!   5. Bump cache.
//!
//! Defense in depth: the kernel FS layer encrypts every block at rest
//! when `fs::init_encryption()` has run, so prompt files are already
//! ciphertext on the disk image.  The extra AES-256-GCM layer here
//! gives us per-record authenticity (AAD = name binds the slot),
//! invalidation on master-key rotation, and a clear cryptographic
//! boundary independent of the FS implementation.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use spin::Mutex;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::crypto::{self, AesKey};
use crate::kernel::fs;
use crate::kernel::security_config;
use crate::kernel::ssh_crypto;
use crate::kernel::{agent_registry, agentic_seed, plan_template};

/// Filesystem directory where encrypted prompt overrides live.
const PROMPT_DIR: &str = "/etc/agentic/prompts";

/// Hard cap on a single prompt's plaintext bytes — bounded so a runaway
/// `set` can't fill the FS and so the per-call read buffer stays on
/// the stack.  16 KiB is comfortably larger than the longest
/// compiled-in default plus any plausible operator extension.
pub const PROMPT_MAX_BYTES: usize = 16 * 1024;

/// HKDF info string — versioned so a future schema change (e.g. moving
/// to a different AEAD) can be introduced without misreading legacy
/// records.  Bump the suffix on any incompatible change.
const SUBKEY_INFO: &[u8] = b"nexusai-prompts-store-v1";

/// Audit-log resource label for every chat-prompt operation.
const AUDIT_RESOURCE: &str = "system_prompt";

// UCF change-management: what the planner may call is configuration (SOC 2 CC8.1, ISO 27001 A.8.32).
/// Audit-log resource label for every `planner.*` template operation: the
/// templates decide what the planner is told it may call, so their rows
/// join the `agentic/{tools,skills,router}` classes `agent_registry` logs
/// (spec 2026-10-11 §8) instead of the chat-prompt class.
const PLANNER_AUDIT_RESOURCE: &str = "agentic/prompts";

/// One entry per editable prompt.  `name` is the catalog key (also the
/// filename stem under `PROMPT_DIR`); `default` is the fallback string
/// when no override exists; `description` is the one-liner
/// `llm prompt list` prints.
pub struct PromptDef {
    pub name: &'static str,
    pub default: &'static str,
    pub description: &'static str,
}

/// Editable prompts.  Order is the order `list_known()` reports.
/// Chat defaults are interior references — the actual default strings live
/// next to the CLI code that consumes them so they're easy to read
/// alongside the assembly logic in `build_console_system_instruction`.
/// The `planner.*` templates and `synthesis.*` instructions have NO Rust
/// default (`default: ""`): their compiled-in fallback is the agentic
/// seed's `prompts/<group>/<suffix>.md`, authored as data under
/// `.agents/nexusai/prompts/` (spec 2026-10-11 §4.4, no-hardcoding
/// rule) — see [`default_text`].
pub const PROMPT_CATALOG: &[PromptDef] = &[
    PromptDef {
        name: "system_prompt",
        // Empty default = not set: the local chat path keeps its built-in
        // lean per-branch instruction.  When the operator sets this
        // (`llm prompt set system_prompt ...`), the LOCAL on-device chat
        // uses it verbatim — before 2026-11-12 prompt overrides only
        // reached the remote route, and board chat ignored them (the lean
        // instruction was hardcoded Rust).
        default: "",
        description: "Whole-instruction override for LOCAL chat (verbatim; empty = built-in lean instruction). Remote chat composes the named fragments instead.",
    },
    PromptDef {
        name: "persona",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_PERSONA,
        description: "Shared persona — NexusAI OS identity + operator audience.",
    },
    PromptDef {
        name: "tone",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_TONE,
        description: "Voice + formatting rules (plain ASCII, no markdown).",
    },
    PromptDef {
        name: "tone_markdown",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_TONE_MARKDOWN,
        description: "Voice + formatting rules used while console markdown rendering is on (`md on`).",
    },
    PromptDef {
        name: "length",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_LENGTH,
        description: "Soft length policy — size answer to the question.",
    },
    PromptDef {
        name: "safety",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_SAFETY,
        description: "Medical-context safety guardrail.",
    },
    PromptDef {
        name: "answer_notice",
        default: crate::kernel::cli::CONSOLE_ANSWER_NOTICE,
        description: "Optional line after every on-device chat answer (default: none).",
    },
    PromptDef {
        name: "identity",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_IDENTITY,
        description: "Branch lead-in for identity / self-description queries.",
    },
    PromptDef {
        name: "wellbeing",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_WELLBEING,
        description: "Branch lead-in for `how are you?` queries.",
    },
    PromptDef {
        name: "question",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_QUESTION,
        description: "Branch lead-in for the generic question / request path.",
    },
    PromptDef {
        name: "default",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_DEFAULT,
        description: "Branch lead-in fall-through (no recognised question shape).",
    },
    PromptDef {
        name: "tag_protocol",
        default: crate::kernel::cli::CONSOLE_REMOTE_TAG_PROTOCOL,
        description: "Reasoning-trace tag vocabulary + rules.",
    },
    PromptDef {
        name: "tool_catalog",
        default: crate::kernel::cli::CONSOLE_REMOTE_TOOL_CATALOG,
        description: "JSON tool-call shapes for inline tool invocation.",
    },
    PromptDef {
        name: "capabilities",
        default: crate::kernel::cli::CONSOLE_AGENT_CAPABILITIES,
        description: "OS capability blob enumerated in the system prompt.",
    },
    PromptDef {
        name: "response_guidance",
        default: crate::kernel::cli::CONSOLE_AGENT_RESPONSE_GUIDANCE,
        description: "Response-shape guidance (direct answer, no labels by default).",
    },
    PromptDef {
        name: "label_guidance",
        default: crate::kernel::cli::CONSOLE_AGENT_LABEL_RESPONSE_GUIDANCE,
        description: "Summary: / Next: labeled-response opt-in.",
    },
    PromptDef {
        name: "execution_guidance",
        default: crate::kernel::cli::CONSOLE_AGENT_EXECUTION_GUIDANCE,
        description: "Execution-request hints (prefer built-in commands).",
    },
    PromptDef {
        name: "rag_answer",
        default: crate::kernel::cli::CONSOLE_SYS_INSTR_RAG_ANSWER,
        description: "Local RAG answer system instruction (handbook ask / rag answer).",
    },
    PromptDef {
        name: "planner.system",
        default: "",
        description: "Planner identity + ANSWER/PLAN protocol (seeded from .agents/nexusai/prompts/planner/system.md).",
    },
    PromptDef {
        name: "planner.schema",
        default: "",
        description: "Planner PLAN JSON schema + step rules (seeded from .agents/nexusai/prompts/planner/schema.md).",
    },
    PromptDef {
        name: "planner.rules",
        default: "",
        description: "Planner rules (seeded from .agents/nexusai/prompts/planner/rules.md).",
    },
    PromptDef {
        name: "planner.example",
        default: "",
        description: "Planner worked-example template (seeded from .agents/nexusai/prompts/planner/example.md).",
    },
    PromptDef {
        name: "planner.layout",
        default: "",
        description: "Planner section order; needs Tools:/Request: lines (seeded from .agents/nexusai/prompts/planner/layout.md).",
    },
    PromptDef {
        name: "synthesis.system_plain",
        default: "",
        description: "Local script-synthesis system instruction, non-GUI arm (seeded from .agents/nexusai/prompts/synthesis/system_plain.md).",
    },
    PromptDef {
        name: "synthesis.system_gui",
        default: "",
        description: "Local script-synthesis system instruction, GUI arm with the `_gui` contract + exemplar (seeded from .agents/nexusai/prompts/synthesis/system_gui.md).",
    },
    PromptDef {
        name: "synthesis.gui_api",
        default: "",
        description: "GUI synthesis fragment `{{gui_api}}`: required parts + `_gui` function reference (seeded from .agents/nexusai/prompts/synthesis/gui_api.md).",
    },
    PromptDef {
        name: "synthesis.gui_templates",
        default: "",
        description: "GUI synthesis fragment `{{gui_templates}}`: template catalog, pinned to gui_templates::TEMPLATES by a host test (seeded from .../synthesis/gui_templates.md).",
    },
    PromptDef {
        name: "synthesis.gui_example",
        default: "",
        description: "GUI synthesis fragment `{{gui_example}}`: the few-shot working example (seeded from .../synthesis/gui_example.md).",
    },
    PromptDef {
        name: "synthesis.customize",
        default: "",
        description: "Local GUI synthesis request frame for changing an existing script (a builtin template or the last build); slots {{task}} {{script}} (seeded from .../synthesis/customize.md).",
    },
    PromptDef {
        name: "synthesis.clarify",
        default: "",
        description: "System instruction for the question the assistant writes when a script request names no task (seeded from .agents/nexusai/prompts/synthesis/clarify.md).",
    },
    PromptDef {
        name: "synthesis.gate",
        default: "",
        description: "First-gate requirement extractor for local synthesis (seeded from .agents/nexusai/prompts/synthesis/gate.md).",
    },
    PromptDef {
        name: "synthesis.gate_gui",
        default: "",
        description: "GUI gate: chooses the builtin template and fills its slots (seeded from .agents/nexusai/prompts/synthesis/gate_gui.md).",
    },
    PromptDef {
        name: "editor.system",
        default: "",
        description: "Editor Ask-AI (^T in edit/nano) system instruction for writing code (seeded from .agents/nexusai/prompts/editor/system.md).",
    },
    PromptDef {
        name: "editor.insert",
        default: "",
        description: "Editor Ask-AI request frame for new code at the cursor; slots {{path}} {{before}} {{after}} {{request}} (seeded from .../editor/insert.md).",
    },
    PromptDef {
        name: "editor.rewrite",
        default: "",
        description: "Editor Ask-AI request frame for rewriting marked lines; slots {{path}} {{before}} {{selection}} {{after}} {{request}} (seeded from .../editor/rewrite.md).",
    },
    PromptDef {
        name: "editor.explain_system",
        default: "",
        description: "Editor Ask-AI system instruction for /explain (seeded from .agents/nexusai/prompts/editor/explain_system.md).",
    },
    PromptDef {
        name: "editor.explain",
        default: "",
        description: "Editor Ask-AI request frame for /explain; slots {{path}} {{selection}} {{request}} (seeded from .../editor/explain.md).",
    },
    PromptDef {
        name: "editor.fix_request",
        default: "",
        description: "Editor Ask-AI request used when /fix is given no text (seeded from .../editor/fix_request.md).",
    },
    PromptDef {
        name: "editor.explain_request",
        default: "",
        description: "Editor Ask-AI question used when /explain is given no text (seeded from .../editor/explain_request.md).",
    },
];

/// In-memory cache: one slot per `PROMPT_CATALOG` entry.  `None`
/// means "not loaded yet"; the next `get` will populate it.
static CACHE: Mutex<Vec<Option<String>>> = Mutex::new(Vec::new());

fn catalog_index(name: &str) -> Option<usize> {
    PROMPT_CATALOG.iter().position(|p| p.name == name)
}

fn ensure_cache_sized(cache: &mut Vec<Option<String>>) {
    if cache.len() != PROMPT_CATALOG.len() {
        cache.clear();
        cache.resize(PROMPT_CATALOG.len(), None);
    }
}

fn prompt_path(name: &str) -> String {
    format!("{PROMPT_DIR}/{name}.bin")
}

/// Derive the per-store subkey from the vault master key.  Returns
/// `None` when the vault hasn't been initialised — callers fall
/// back to the compiled-in default (read path) or refuse the
/// operation (write path).
fn derive_subkey() -> Option<AesKey> {
    if !security_config::vault_initialized() {
        return None;
    }
    let master = security_config::CONFIG_MANAGER.vault().get_master_key()?;
    // HKDF-Extract (with an empty salt) collapses the master key into
    // a 32-byte PRK; HKDF-Expand then stretches it to the AES-256 key
    // bound to the SUBKEY_INFO label.  Both helpers are constant-time
    // HMAC-SHA256 underneath.
    let prk = ssh_crypto::hkdf_extract(&[], master);
    let okm = ssh_crypto::hkdf_expand(&prk, SUBKEY_INFO, 32).ok()?;
    AesKey::new(&okm).ok()
}

/// One audit row for an operation on prompt `name`.  `bytes` is what the
/// row identifies (the new text on a successful set, otherwise the name).
/// Chat prompts keep their historical `system_prompt` class and CRC-32;
/// `planner.*`/`synthesis.*` rows use the agentic convention shared with
/// `agent_registry` — `agentic/prompts`, first four bytes (big-endian) of
/// SHA-256 — so one query over `agentic/*` covers every change to what the
/// planner may call and what the synthesizer is told to emit.
fn log_audit(name: &str, action: AuditAction, result: AuditResult, bytes: &[u8]) {
    let (resource, data_hash) = if name.starts_with("planner.")
        || name.starts_with("synthesis.")
        || name.starts_with("editor.")
    {
        let d = crypto::sha256(bytes);
        (
            PLANNER_AUDIT_RESOURCE,
            u32::from_be_bytes([d[0], d[1], d[2], d[3]]),
        )
    } else {
        (AUDIT_RESOURCE, crypto::crc32(bytes))
    };
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action,
        resource,
        result,
        data_hash,
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

/// Load the override blob for `name` from the FS and decrypt it.
/// Returns `Some(plaintext)` on success, `None` when the file is
/// absent / empty / undecryptable (caller falls back to default).
fn load_from_fs(name: &str) -> Option<String> {
    // The on-disk format is nonce(12) + ciphertext + tag(16) — cap the
    // read buffer at PROMPT_MAX_BYTES + 28 to fit the largest
    // permitted plaintext after AEAD framing.
    const READ_CAP: usize = PROMPT_MAX_BYTES + 12 + 16;

    let key = derive_subkey()?;
    let path = prompt_path(name);
    let mut buf = [0u8; READ_CAP];
    let n = fs::read_file_path(&path, &mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let plaintext = crypto::decrypt_aes256_gcm(&key, &buf[..n], name.as_bytes()).ok()?;
    let s = String::from_utf8(plaintext).ok()?;
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Compiled-in fallback for `def`: its Rust default, or — for a seed-backed
/// template (`default: ""`) — the agentic seed's
/// `prompts/<group>/<suffix>.md` (`planner.*` → `prompts/planner/`,
/// `synthesis.*` → `prompts/synthesis/`, `editor.*` → `prompts/editor/`),
/// the bytes
/// `tools/build_agentic_bundle.py` validated at build time.  `""` only if
/// the seed lacks the file (the packer refuses such a tree).
/// Reads the compiled-in seed, never the seed installer's on-disk copies:
/// those are not this store's override path — overrides go through `set`
/// (validated, encrypted, audited).
fn default_text(def: &PromptDef) -> String {
    if !def.default.is_empty() {
        return def.default.to_string();
    }
    let seed_path = def
        .name
        .strip_prefix("planner.")
        .map(|suffix| format!("prompts/planner/{suffix}.md"))
        .or_else(|| {
            def.name
                .strip_prefix("synthesis.")
                .map(|suffix| format!("prompts/synthesis/{suffix}.md"))
        })
        .or_else(|| {
            def.name
                .strip_prefix("editor.")
                .map(|suffix| format!("prompts/editor/{suffix}.md"))
        });
    seed_path
        .and_then(|path| agentic_seed::lookup(agentic_seed::SEED, &path))
        .and_then(|bytes| core::str::from_utf8(bytes).ok())
        .map(String::from)
        .unwrap_or_default()
}

/// Return the current text for `name`.  Resolution order:
///   1. In-memory cache (populated on first access).
///   2. `/etc/agentic/prompts/<name>.bin` decrypted with the
///      vault-derived subkey, if present and intact (and, for `planner.*`,
///      still valid — [`override_usable`]).
///   3. Compiled-in default ([`default_text`]: the `PROMPT_CATALOG` string,
///      or the agentic seed's template for `planner.*`).
///
/// Returns an empty string if `name` is not in the catalog — the
/// caller can treat that as "unknown prompt, use nothing".
pub fn get(name: &str) -> String {
    let Some(idx) = catalog_index(name) else {
        return String::new();
    };
    let mut cache = CACHE.lock();
    ensure_cache_sized(&mut cache);
    if let Some(cached) = &cache[idx] {
        return cached.clone();
    }
    let resolved = load_from_fs(name)
        .filter(|text| override_usable(name, text))
        .unwrap_or_else(|| default_text(&PROMPT_CATALOG[idx]));
    cache[idx] = Some(resolved.clone());
    resolved
}

/// A stored `planner.*` override must still pass `plan_template::validate`
/// when it is READ, not only when it was set: an override written under an
/// older validator (or a rule tightened since) would otherwise disable
/// planning until someone found it.  A failing override is ignored in
/// favour of the seed text (`llm prompt list` still marks it `*`; `llm
/// prompt reset <name>` clears it).  Chat prompts are always usable.
fn override_usable(name: &str, text: &str) -> bool {
    !name.starts_with("planner.") || plan_template::validate(name, text, PROMPT_MAX_BYTES).is_ok()
}

/// Set-time gate for `text` as the new value of `name` (spec 2026-10-11
/// §6: a bad planner template fails loudly at `llm prompt set`, never at
/// plan time).  Chat prompts carry no structure and always pass (their
/// only limit is `set`'s size cap).  A `planner.*` template must pass
/// `plan_template::validate`, and the template set it yields — this text
/// plus the other four current templates — must pass
/// `plan_template::probe_fits` against `router.json` (`prompt_budget_tokens`,
/// `min_hits`) with a full console line (`cli::CLI_MAX_LINE`) as the
/// request: a frame that crowds out the router's minimum tool count would
/// otherwise starve every plan turn.  The probe is skipped while the
/// registry is not loaded (no budget is known; planning is unavailable
/// then anyway).
///
/// Returns the operator-facing reason (`TemplateError::reason`), which the
/// CLI prints as `llm prompt: rejected <name>: <reason>`.
pub fn validate(name: &str, text: &str) -> Result<(), &'static str> {
    if !name.starts_with("planner.") {
        return Ok(());
    }
    plan_template::validate(name, text, PROMPT_MAX_BYTES).map_err(|e| e.reason())?;
    let Some(cfg) = agent_registry::with(|r| plan_template::ProbeConfig {
        budget: plan_template::Budget {
            prompt_tokens: r.config.prompt_budget_tokens,
            skill_body_tokens: r.config.skill_body_budget_tokens,
        },
        min_hits: r.config.min_hits,
        max_request_bytes: crate::kernel::cli::CLI_MAX_LINE,
    }) else {
        return Ok(());
    };
    let current = |key: &str| {
        if key == name {
            String::from(text)
        } else {
            get(key)
        }
    };
    let (system, schema, rules, example, layout) = (
        current("planner.system"),
        current("planner.schema"),
        current("planner.rules"),
        current("planner.example"),
        current("planner.layout"),
    );
    let parts = plan_template::PromptParts {
        system: &system,
        schema: &schema,
        rules: &rules,
        example: &example,
        layout: &layout,
    };
    plan_template::probe_fits(&parts, &cfg).map_err(|e| e.reason())
}

/// Encrypt + write `text` as the override for `name`.  Cache and
/// audit chain are updated; the next `get` returns the new value.
///
/// Errors:
///   * `"unknown-prompt"` — name not in catalog
///   * `"too-large"` — text exceeds `PROMPT_MAX_BYTES`
///   * a [`validate`] reason — a `planner.*` template that would break the
///     planner prompt (unknown placeholder, missing `Tools:` line, …)
///   * `"vault-uninit"` — encryption key unavailable (`security_config::vault_initialized()` false)
///   * `"encrypt-failed"` — AES-GCM rejected the plaintext (should be unreachable for valid input)
///   * `"fs-write-failed"` — filesystem refused the write
pub fn set(name: &str, text: &str) -> Result<(), &'static str> {
    let idx = catalog_index(name).ok_or_else(|| {
        log_audit(
            name,
            AuditAction::ConfigChange,
            AuditResult::Failure,
            name.as_bytes(),
        );
        "unknown-prompt"
    })?;
    if text.len() > PROMPT_MAX_BYTES {
        log_audit(
            name,
            AuditAction::ConfigChange,
            AuditResult::Failure,
            name.as_bytes(),
        );
        return Err("too-large");
    }
    if let Err(reason) = validate(name, text) {
        log_audit(
            name,
            AuditAction::ConfigChange,
            AuditResult::Failure,
            name.as_bytes(),
        );
        return Err(reason);
    }
    let key = derive_subkey().ok_or_else(|| {
        log_audit(
            name,
            AuditAction::ConfigChange,
            AuditResult::Denied,
            name.as_bytes(),
        );
        "vault-uninit"
    })?;
    let blob =
        crypto::encrypt_aes256_gcm(&key, text.as_bytes(), name.as_bytes()).map_err(|_| {
            log_audit(
                name,
                AuditAction::ConfigChange,
                AuditResult::Failure,
                name.as_bytes(),
            );
            "encrypt-failed"
        })?;
    let _ = fs::create_dir_path(PROMPT_DIR);
    let path = prompt_path(name);
    fs::upsert_file_path(&path, &blob).map_err(|_| {
        log_audit(
            name,
            AuditAction::ConfigChange,
            AuditResult::Failure,
            name.as_bytes(),
        );
        "fs-write-failed"
    })?;
    let mut cache = CACHE.lock();
    ensure_cache_sized(&mut cache);
    cache[idx] = Some(text.to_string());
    log_audit(
        name,
        AuditAction::ConfigChange,
        AuditResult::Success,
        text.as_bytes(),
    );
    Ok(())
}

/// Drop any operator override for `name` — the next `get` re-reads
/// from the catalog default.  Implementation writes an empty
/// (ciphertext-less) file because the FS layer doesn't expose
/// `unlink`; `load_from_fs` treats a zero-byte file as absent.
pub fn reset(name: &str) -> Result<(), &'static str> {
    let idx = catalog_index(name).ok_or("unknown-prompt")?;
    let _ = fs::create_dir_path(PROMPT_DIR);
    let path = prompt_path(name);
    fs::upsert_file_path(&path, b"").map_err(|_| "fs-write-failed")?;
    let mut cache = CACHE.lock();
    ensure_cache_sized(&mut cache);
    cache[idx] = None;
    log_audit(
        name,
        AuditAction::ConfigChange,
        AuditResult::Success,
        name.as_bytes(),
    );
    Ok(())
}

/// Drop every cache entry — forces the next `get` for each prompt
/// to re-read from the FS.  Use after an out-of-band edit or a
/// vault master-key rotation (every override needs to be re-loaded
/// under the new subkey).
pub fn invalidate_cache() {
    let mut cache = CACHE.lock();
    cache.clear();
}

/// Catalog enumeration — used by `llm prompt list` to print the
/// known prompt names and whether each is using the default or an
/// operator override.
pub fn list_known() -> &'static [PromptDef] {
    PROMPT_CATALOG
}

/// True when an override blob exists on disk for `name` (regardless
/// of cache state or decryption success).  Used by `llm prompt list`
/// to show the override/default state without forcing a decrypt.
pub fn has_override(name: &str) -> bool {
    let path = prompt_path(name);
    match fs::stat_path(&path) {
        Ok((_, size)) => size > 0,
        Err(_) => false,
    }
}

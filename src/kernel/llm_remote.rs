//! Remote LLM inference client for `NexusAI` OS.
//!
//! Reads `/etc/agentic/llm-remote.conf` (key=value) at call time to allow
//! runtime reconfiguration without a reboot.  Falls back silently when the
//! config is absent, the network is down, or the API key is not set.
//!
//! Config keys:
//!   enabled=1
//!   provider=azure-openai
//!   host=myresource.openai.azure.com
//!   deployment=gpt-4o-mini
//!   api_version=2024-08-01-preview
//!   `api_key`=<azure openai api key>
//!
//! OpenAI-compatible key-only config is also supported:
//!   enabled=1
//!   provider=openai
//!   model=gpt-4o-mini
//!   `api_key`=<openai api key>
//!
//! The config lives in the encrypted guest filesystem.  The API key is
//! never written to the audit log (the `https_client` suppresses auth header
//! values per its HIPAA/SOC2 policy).

use alloc::{format, string::String, vec::Vec};
use core::str;
use core::sync::atomic::{AtomicU8, Ordering};

use spin::Mutex;
use zeroize::{Zeroize, Zeroizing};

use crate::kernel::llm_codec::{
    base64_encode_std, extract_delta_content, find_bytes, find_sse_event_boundary, json_unescape,
    process_anthropic_sse_event, process_gemini_sse_event, process_sse_event,
};
use crate::kernel::{audit, crypto, dns, fs, https_client, logging, net, security_config};

// ── constants ────────────────────────────────────────────────────────────────

pub const CONFIG_PATH: &str = "/etc/agentic/llm-remote.conf";
pub const DEFAULT_OPENAI_HOST: &str = "api.openai.com";
pub const DEFAULT_OPENAI_MODEL: &str = "gpt-4o-mini";
pub const DEFAULT_ANTHROPIC_HOST: &str = "api.anthropic.com";
pub const DEFAULT_ANTHROPIC_MODEL: &str = "claude-opus-4-8";
pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
pub const DEFAULT_GEMINI_HOST: &str = "generativelanguage.googleapis.com";
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-2.0-flash";

/// Maximum bytes we accept from the remote LLM response body.
const RESPONSE_BUF_MAX: usize = 8192;

/// Wall-clock deadline (milliseconds) for the TLS handshake.  Belt-and-suspenders
/// outer poll cap retained below so a stuck monotonic counter cannot wedge us.
const HANDSHAKE_TIMEOUT_MS: u64 = 10_000;

/// Wall-clock deadline (milliseconds) for the HTTP response (inference can take
/// several seconds on the server side).
const RESPONSE_TIMEOUT_MS: u64 = 30_000;

/// Belt-and-suspenders outer iteration cap for the TLS handshake — keeps the
/// inner poll loop bounded even if the wall-clock counter never advances.
const HANDSHAKE_MAX_POLLS: usize = 30_000_000;

/// Belt-and-suspenders outer iteration cap for the HTTP response loop.
const RESPONSE_MAX_POLLS: usize = 60_000_000;

/// Maximum config bytes we read from `/etc/agentic/llm-remote.conf`.
const CONFIG_BUF_MAX: usize = 4096;

/// Static resource strings for the audit log.  `AuditEntry::resource` is
/// `&'static str`, so we pre-name the two providers we support.
const RESOURCE_AZURE: &str = "llm_remote/azure-openai";
const RESOURCE_OPENAI: &str = "llm_remote/openai";
const RESOURCE_ANTHROPIC: &str = "llm_remote/anthropic";
const RESOURCE_GEMINI: &str = "llm_remote/gemini";
const RESOURCE_OPENAI_COMPAT: &str = "llm_remote/openai-compatible";

/// Convert `crate::arch::aarch64` monotonic counter ticks to milliseconds.
/// Returns `None` if the timer frequency is reported as zero (very early boot
/// or unusual hardware) — callers must then rely on the outer poll cap alone.
fn monotonic_now_ms() -> Option<u64> {
    let freq = crate::arch::aarch64::counter_frequency_hz();
    if freq == 0 {
        return None;
    }
    let ticks = crate::arch::aarch64::counter_value();
    // ticks / freq gives seconds; multiply by 1000 for ms with 128-bit math
    // to avoid overflow on long-running systems.
    let ms = u128::from(ticks).saturating_mul(1000) / u128::from(freq);
    Some(ms as u64)
}

fn audit_resource(provider: RemoteProvider) -> &'static str {
    match provider {
        RemoteProvider::AzureOpenAi => RESOURCE_AZURE,
        RemoteProvider::OpenAi => RESOURCE_OPENAI,
        RemoteProvider::Anthropic => RESOURCE_ANTHROPIC,
        RemoteProvider::Gemini => RESOURCE_GEMINI,
        RemoteProvider::OpenAiCompatible => RESOURCE_OPENAI_COMPAT,
    }
}

// ── config ───────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoteProvider {
    AzureOpenAi,
    OpenAi,
    Anthropic,
    Gemini,
    OpenAiCompatible,
}

impl RemoteProvider {
    fn config_value(self) -> &'static str {
        match self {
            RemoteProvider::AzureOpenAi => "azure-openai",
            RemoteProvider::OpenAi => "openai",
            RemoteProvider::Anthropic => "anthropic",
            RemoteProvider::Gemini => "gemini",
            RemoteProvider::OpenAiCompatible => "openai-compatible",
        }
    }
}

struct RemoteConfig {
    provider: RemoteProvider,
    host: String,
    host_ip: Option<[u8; 4]>,
    deployment: String,
    api_version: String,
    /// Wrapped in `Zeroizing<String>` so the secret bytes are scrubbed when
    /// the cache slot is overwritten or this struct is dropped.
    api_key: Zeroizing<String>,
}

// Manual `Clone` so each cloned copy gets its own `Zeroizing` wrapper.
impl Clone for RemoteConfig {
    fn clone(&self) -> Self {
        Self {
            provider: self.provider,
            host: self.host.clone(),
            host_ip: self.host_ip,
            deployment: self.deployment.clone(),
            api_version: self.api_version.clone(),
            api_key: Zeroizing::new(self.api_key.as_str().into()),
        }
    }
}

impl Drop for RemoteConfig {
    fn drop(&mut self) {
        // `Zeroizing<String>` already scrubs `api_key` on drop; explicitly
        // zeroise the other (non-secret but operator-visible) fields too so
        // freed heap pages do not retain identifiable hostnames.
        self.host.zeroize();
        self.deployment.zeroize();
        self.api_version.zeroize();
    }
}

fn parse_provider(value: &str, host: &str, model: &str) -> Option<RemoteProvider> {
    let value = value.trim();
    if value.is_empty() {
        if host.trim().is_empty() || !model.trim().is_empty() {
            return Some(RemoteProvider::OpenAi);
        }
        return Some(RemoteProvider::AzureOpenAi);
    }

    if value.eq_ignore_ascii_case("openai-compatible") {
        Some(RemoteProvider::OpenAiCompatible)
    } else if value.eq_ignore_ascii_case("openai") {
        Some(RemoteProvider::OpenAi)
    } else if value.eq_ignore_ascii_case("azure")
        || value.eq_ignore_ascii_case("azure-openai")
        || value.eq_ignore_ascii_case("azure_oai")
    {
        Some(RemoteProvider::AzureOpenAi)
    } else if value.eq_ignore_ascii_case("anthropic") || value.eq_ignore_ascii_case("claude") {
        Some(RemoteProvider::Anthropic)
    } else if value.eq_ignore_ascii_case("gemini")
        || value.eq_ignore_ascii_case("google")
        || value.eq_ignore_ascii_case("google-gemini")
    {
        Some(RemoteProvider::Gemini)
    } else {
        None
    }
}

fn parse_ipv4_literal(value: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut idx = 0usize;
    for part in value.split('.') {
        if idx >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        let mut n: u16 = 0;
        for b in part.bytes() {
            if !b.is_ascii_digit() {
                return None;
            }
            n = n.saturating_mul(10).saturating_add(u16::from(b - b'0'));
            if n > 255 {
                return None;
            }
        }
        out[idx] = n as u8;
        idx += 1;
    }
    if idx == 4 {
        Some(out)
    } else {
        None
    }
}

fn parse_config(raw: &str) -> Option<RemoteConfig> {
    let mut enabled = false;
    let mut provider_raw = String::new();
    let mut host = String::new();
    let mut host_ip: Option<[u8; 4]> = None;
    let mut deployment = String::new();
    let mut model = String::new();
    let mut api_version = String::from("2024-08-01-preview");
    let mut api_key = String::new();

    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        match k.trim() {
            "enabled" => enabled = v.trim() == "1",
            "provider" => provider_raw = String::from(v.trim()),
            "host" => host = String::from(v.trim()),
            "host_ip" => host_ip = parse_ipv4_literal(v.trim()),
            "deployment" => deployment = String::from(v.trim()),
            "model" => model = String::from(v.trim()),
            "api_version" => api_version = String::from(v.trim()),
            "api_key" => api_key = String::from(v.trim()),
            _ => {}
        }
    }

    if !enabled || api_key.is_empty() {
        return None;
    }

    let provider = parse_provider(&provider_raw, &host, &model)?;
    match provider {
        RemoteProvider::AzureOpenAi => {
            if host.is_empty() || deployment.is_empty() {
                return None;
            }
        }
        RemoteProvider::OpenAi => {
            if host.is_empty() {
                host = String::from(DEFAULT_OPENAI_HOST);
            }
            if !model.is_empty() {
                deployment = model;
            }
            if deployment.is_empty() {
                deployment = String::from(DEFAULT_OPENAI_MODEL);
            }
            api_version.clear();
        }
        RemoteProvider::OpenAiCompatible => {
            if host.is_empty() {
                return None;
            }
            if !model.is_empty() {
                deployment = model;
            }
            if deployment.is_empty() {
                deployment = String::from(DEFAULT_OPENAI_MODEL);
            }
            api_version.clear();
        }
        RemoteProvider::Anthropic => {
            if host.is_empty() {
                host = String::from(DEFAULT_ANTHROPIC_HOST);
            }
            if !model.is_empty() {
                deployment = model;
            }
            if deployment.is_empty() {
                deployment = String::from(DEFAULT_ANTHROPIC_MODEL);
            }
            api_version.clear();
        }
        RemoteProvider::Gemini => {
            if host.is_empty() {
                host = String::from(DEFAULT_GEMINI_HOST);
            }
            if !model.is_empty() {
                deployment = model;
            }
            if deployment.is_empty() {
                deployment = String::from(DEFAULT_GEMINI_MODEL);
            }
            api_version.clear();
        }
    }

    // Reject malformed hostnames at parse time so they never reach DNS or TLS.
    if !validate_hostname(&host) {
        return None;
    }

    Some(RemoteConfig {
        provider,
        host,
        host_ip,
        deployment,
        api_version,
        api_key: Zeroizing::new(api_key),
    })
}

fn cache_config(config: Option<RemoteConfig>) {
    // Replacing the `Option` drops the previous `RemoteConfig` (and its
    // `Zeroizing<String>` api_key) inside the critical section, so the secret
    // is scrubbed before another thread can read the slot.
    let mut slot = LAST_GOOD_CONFIG.lock();
    *slot = config;
}

fn cached_config() -> Option<RemoteConfig> {
    LAST_GOOD_CONFIG.lock().clone()
}

fn load_config() -> Result<RemoteConfig, &'static str> {
    let mut buf = [0u8; CONFIG_BUF_MAX];
    match fs::read_file_path(CONFIG_PATH, &mut buf) {
        Ok(len) => {
            let raw = str::from_utf8(&buf[..len]).map_err(|_| "config-missing-or-disabled")?;
            parse_config(raw).ok_or("config-missing-or-disabled")
        }
        Err(fs::FsError::NotFound) => Err("config-missing-or-disabled"),
        Err(_) => Err("config-read-failed"),
    }
}

fn load_config_or_cached() -> Result<RemoteConfig, &'static str> {
    match load_config() {
        Ok(cfg) => {
            // Auto-register the configured LLM host with the network policy
            // allow-list. Without this, a fresh deployment with a valid
            // `/etc/agentic/llm-config` still gets `dns-resolve-failed`
            // because NET_POLICY is default-deny and the operator hasn't
            // installed a signed allow-list manifest yet.
            //
            // Security note: this delegates allow-list authority to whoever
            // can write `/etc/agentic/llm-config`. Production deployments
            // that need stronger isolation should still install a signed
            // NetPolicy manifest and remove write access to the config file
            // — the signed manifest is the trust anchor; this auto-register
            // is a usability bootstrap. The host string is already validated
            // by `validate_hostname` during `parse_config`, so no untrusted
            // bytes reach `add_allow_host`.
            let _ = crate::kernel::net_policy::NET_POLICY.add_allow_host(&cfg.host);
            cache_config(Some(cfg.clone()));
            CONFIG_PRESENT_CACHE.store(1, Ordering::Release);
            Ok(cfg)
        }
        Err(stage) => {
            // CLI flows often validate remote availability up front with
            // `is_configured()` and then call into inference immediately after.
            // If the follow-up file read momentarily fails, prefer the last
            // known-good config over aborting the same command with a misleading
            // "config-missing-or-disabled" result.
            if let Some(cfg) = cached_config() {
                CONFIG_PRESENT_CACHE.store(1, Ordering::Release);
                return Ok(cfg);
            }
            cache_config(None);
            CONFIG_PRESENT_CACHE.store(0, Ordering::Release);
            Err(stage)
        }
    }
}

fn validate_config_field(value: &str, allow_spaces: bool) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.bytes().all(|byte| {
        byte != b'\n' && byte != b'\r' && byte != 0 && (allow_spaces || !byte.is_ascii_whitespace())
    })
}

/// Validate an RFC-1035-style DNS hostname.
///
/// Rules enforced:
/// * total length ≤ 253 bytes,
/// * each label is 1..=63 bytes,
/// * labels contain only ASCII letters, digits, or `-`,
/// * labels must not start or end with `-`,
/// * the hostname must not start or end with `.` (no leading/trailing dot),
/// * empty labels (`..`) are rejected.
fn validate_hostname(s: &str) -> bool {
    if s.is_empty() || s.len() > 253 {
        return false;
    }
    let bytes = s.as_bytes();
    if bytes[0] == b'.' || bytes[bytes.len() - 1] == b'.' {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    for label in s.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let lb = label.as_bytes();
        if lb[0] == b'-' || lb[lb.len() - 1] == b'-' {
            return false;
        }
        if !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

fn persist_config(cfg: &RemoteConfig) -> Result<(), &'static str> {
    fs::create_dir_path("/etc/agentic").map_err(|_| "config-dir-failed")?;
    let body = match cfg.provider {
        RemoteProvider::AzureOpenAi => format!(
            "enabled=1\nprovider={}\nhost={}\n{}deployment={}\napi_version={}\napi_key={}\n",
            cfg.provider.config_value(),
            cfg.host,
            cfg.host_ip
                .map(|ip| alloc::format!("host_ip={}.{}.{}.{}\n", ip[0], ip[1], ip[2], ip[3]))
                .unwrap_or_default(),
            cfg.deployment,
            cfg.api_version,
            cfg.api_key.as_str(),
        ),
        RemoteProvider::OpenAi
        | RemoteProvider::OpenAiCompatible
        | RemoteProvider::Anthropic
        | RemoteProvider::Gemini => format!(
            "enabled=1\nprovider={}\nhost={}\n{}model={}\napi_key={}\n",
            cfg.provider.config_value(),
            cfg.host,
            cfg.host_ip
                .map(|ip| alloc::format!("host_ip={}.{}.{}.{}\n", ip[0], ip[1], ip[2], ip[3]))
                .unwrap_or_default(),
            cfg.deployment,
            cfg.api_key.as_str(),
        ),
    };
    fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).map_err(|_| "config-write-failed")?;
    cache_config(Some(cfg.clone()));
    CONFIG_PRESENT_CACHE.store(1, Ordering::Release);
    invalidate_dns_ip_cache();
    Ok(())
}

fn format_config_summary(cfg: &RemoteConfig) -> String {
    match cfg.provider {
        RemoteProvider::AzureOpenAi => format!(
            "configured [provider={} deployment={} host={} api_version={}]",
            cfg.provider.config_value(),
            cfg.deployment,
            cfg.host,
            cfg.api_version,
        ),
        RemoteProvider::OpenAi
        | RemoteProvider::OpenAiCompatible
        | RemoteProvider::Anthropic
        | RemoteProvider::Gemini => format!(
            "configured [provider={} model={} host={}]",
            cfg.provider.config_value(),
            cfg.deployment,
            cfg.host,
        ),
    }
}

/// Create or replace the remote Azure `OpenAI` config in the encrypted guest FS.
/// The API key is persisted but never returned in status output.
pub fn configure(
    host: &str,
    deployment: &str,
    api_version: &str,
    api_key: &str,
) -> Result<String, &'static str> {
    let host = host.trim();
    let deployment = deployment.trim();
    let api_version = api_version.trim();
    let api_key = api_key.trim();

    if !validate_config_field(host, false) || !validate_hostname(host) {
        return Err("invalid-host");
    }
    if !validate_config_field(deployment, false) {
        return Err("invalid-deployment");
    }
    if !validate_config_field(api_version, false) {
        return Err("invalid-api-version");
    }
    if !validate_config_field(api_key, false) {
        return Err("invalid-api-key");
    }

    let cfg = RemoteConfig {
        provider: RemoteProvider::AzureOpenAi,
        host: String::from(host),
        host_ip: None,
        deployment: String::from(deployment),
        api_version: String::from(api_version),
        api_key: Zeroizing::new(String::from(api_key)),
    };
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

/// Create or replace an OpenAI-compatible config from only an API key.
/// The API key is persisted but never returned in status output.
pub fn configure_openai(api_key: &str, model: Option<&str>) -> Result<String, &'static str> {
    let api_key = api_key.trim();
    let model = model.unwrap_or(DEFAULT_OPENAI_MODEL).trim();

    if !validate_config_field(api_key, false) {
        return Err("invalid-api-key");
    }
    if !validate_config_field(model, false) {
        return Err("invalid-model");
    }

    let cfg = RemoteConfig {
        provider: RemoteProvider::OpenAi,
        host: String::from(DEFAULT_OPENAI_HOST),
        host_ip: None,
        deployment: String::from(model),
        api_version: String::new(),
        api_key: Zeroizing::new(String::from(api_key)),
    };
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

/// Create or replace an Anthropic (Claude) config from an API key and optional model.
pub fn configure_anthropic(api_key: &str, model: Option<&str>) -> Result<String, &'static str> {
    let api_key = api_key.trim();
    let model = model.unwrap_or(DEFAULT_ANTHROPIC_MODEL).trim();
    if !validate_config_field(api_key, false) {
        return Err("invalid-api-key");
    }
    if !validate_config_field(model, false) {
        return Err("invalid-model");
    }
    let cfg = RemoteConfig {
        provider: RemoteProvider::Anthropic,
        host: String::from(DEFAULT_ANTHROPIC_HOST),
        host_ip: None,
        deployment: String::from(model),
        api_version: String::new(),
        api_key: Zeroizing::new(String::from(api_key)),
    };
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

/// Create or replace a Google Gemini config from an API key and optional model.
pub fn configure_gemini(api_key: &str, model: Option<&str>) -> Result<String, &'static str> {
    let api_key = api_key.trim();
    let model = model.unwrap_or(DEFAULT_GEMINI_MODEL).trim();
    if !validate_config_field(api_key, false) {
        return Err("invalid-api-key");
    }
    if !validate_config_field(model, false) {
        return Err("invalid-model");
    }
    let cfg = RemoteConfig {
        provider: RemoteProvider::Gemini,
        host: String::from(DEFAULT_GEMINI_HOST),
        host_ip: None,
        deployment: String::from(model),
        api_version: String::new(),
        api_key: Zeroizing::new(String::from(api_key)),
    };
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

/// Create or replace an OpenAI-compatible config.
///
/// Covers any server that speaks the `/v1/chat/completions` API:
/// Ollama, vLLM, Groq, Together AI, Mistral AI, `DeepSeek`, Kimi (Moonshot),
/// LM Studio, and other institutional or vendor deployments.
///
/// `host` — hostname (e.g. `localhost:11434` for Ollama, `api.groq.com` for Groq,
///          `api.deepseek.com` for `DeepSeek`, `api.moonshot.cn` for Kimi).
/// `api_key` — bearer token; pass `"none"` or `"ollama"` for unauthenticated local servers.
/// `model`   — model name (e.g. `llama3.2`, `llama-3.1-70b-versatile`,
///             `deepseek-chat`, `moonshot-v1-8k`).
pub fn configure_openai_compatible(
    host: &str,
    api_key: &str,
    model: Option<&str>,
) -> Result<String, &'static str> {
    let host = host.trim();
    let api_key = api_key.trim();
    let model = model.unwrap_or(DEFAULT_OPENAI_MODEL).trim();
    if !validate_config_field(host, false) || !validate_hostname(host) {
        return Err("invalid-host");
    }
    if !validate_config_field(api_key, false) {
        return Err("invalid-api-key");
    }
    if !validate_config_field(model, false) {
        return Err("invalid-model");
    }
    let cfg = RemoteConfig {
        provider: RemoteProvider::OpenAiCompatible,
        host: String::from(host),
        host_ip: None,
        deployment: String::from(model),
        api_version: String::new(),
        api_key: Zeroizing::new(String::from(api_key)),
    };
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

/// Switch the configured Azure `OpenAI` deployment/model while preserving host
/// and API key.  `api_version` is optional so operators can quickly switch
/// between deployments that share the same API version.
pub fn select_deployment(
    deployment: &str,
    api_version: Option<&str>,
) -> Result<String, &'static str> {
    let mut cfg = load_config().map_err(|_| "config-missing-or-disabled")?;
    let deployment = deployment.trim();
    if !validate_config_field(deployment, false) {
        return Err("invalid-deployment");
    }
    cfg.deployment = String::from(deployment);
    if let Some(api_version) = api_version {
        let api_version = api_version.trim();
        if !api_version.is_empty() && cfg.provider == RemoteProvider::AzureOpenAi {
            if !validate_config_field(api_version, false) {
                return Err("invalid-api-version");
            }
            cfg.api_version = String::from(api_version);
        }
    }
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

/// Switch the remote endpoint hostname (and optionally pin a fresh
/// resolved IP) while preserving deployment, `api_version`, `api_key`, and
/// provider.  Lets operators repoint at a different Azure region, a
/// staging endpoint, or a private VNET-resolved IP without re-entering
/// the API key.
///
/// `host_ip_str` is an optional `"a.b.c.d"` literal — when supplied,
/// stored in `cfg.host_ip` as the pinned post-resolution IP (skips
/// DNS for this endpoint).  When omitted, DNS resolution kicks in on
/// the next call.
///
/// Always invalidates the cached DNS IP so a host change cannot
/// accidentally re-use the prior endpoint's address.
pub fn set_host(host: &str, host_ip_str: Option<&str>) -> Result<String, &'static str> {
    let host = host.trim();
    if !validate_config_field(host, false) || !validate_hostname(host) {
        return Err("invalid-host");
    }
    let parsed_ip = match host_ip_str {
        None => None,
        Some(raw) => {
            let raw = raw.trim();
            if raw.is_empty() {
                None
            } else {
                Some(parse_ipv4_literal(raw).ok_or("invalid-host-ip")?)
            }
        }
    };
    let mut cfg = load_config().map_err(|_| "config-missing-or-disabled")?;
    cfg.host = String::from(host);
    cfg.host_ip = parsed_ip;
    invalidate_dns_ip_cache();
    persist_config(&cfg)?;
    Ok(format_config_summary(&cfg))
}

// ── JSON helpers ─────────────────────────────────────────────────────────────

/// Minimal JSON string escaping (backslash, quote, control characters).
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                // Other control characters: skip silently.
            }
            c => out.push(c),
        }
    }
    out
}

fn starts_with_ignore_ascii_case(value: &str, prefix: &[u8]) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < prefix.len() {
        return false;
    }
    for i in 0..prefix.len() {
        let mut b = bytes[i];
        if b.is_ascii_uppercase() {
            b += b'a' - b'A';
        }
        if b != prefix[i] {
            return false;
        }
    }
    true
}

fn deployment_needs_reasoning_controls(deployment: &str) -> bool {
    starts_with_ignore_ascii_case(deployment, b"gpt-5")
}

fn completion_token_field(cfg: &RemoteConfig) -> &'static str {
    match cfg.provider {
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            if deployment_needs_reasoning_controls(&cfg.deployment) {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }
        }
        _ => "max_completion_tokens",
    }
}

fn model_json_prefix(cfg: &RemoteConfig) -> String {
    match cfg.provider {
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            format!("\"model\":\"{}\",", json_escape(&cfg.deployment))
        }
        _ => String::new(),
    }
}

fn response_empty_due_reasoning_budget(body: &[u8]) -> bool {
    find_bytes(body, b"\"finish_reason\":\"length\"").is_some()
        && find_bytes(body, b"\"reasoning_tokens\":").is_some()
}

// find_bytes, hex_nibble, json_unescape moved to crate::kernel::llm_codec
// for host-test mountability.

/// Extract the assistant's content value from an Azure `OpenAI` JSON response.
///
/// Searches for the last `"content":"` occurrence (the first appears in the
/// system message echo, the last is the assistant reply).
fn extract_content(body: &[u8]) -> Option<&[u8]> {
    // Match `"content":` with optional whitespace then the opening `"`
    const NEEDLE: &[u8] = b"\"content\":";

    let mut last_start: Option<usize> = None;
    let mut search_from = 0usize;

    while search_from < body.len() {
        match find_bytes(&body[search_from..], NEEDLE) {
            None => break,
            Some(rel) => {
                // Skip past the needle, then skip any ASCII whitespace before the opening quote.
                let mut abs = search_from + rel + NEEDLE.len();
                while abs < body.len()
                    && (body[abs] == b' '
                        || body[abs] == b'\t'
                        || body[abs] == b'\r'
                        || body[abs] == b'\n')
                {
                    abs += 1;
                }
                // Expect the opening double-quote.
                if abs < body.len() && body[abs] == b'"' {
                    abs += 1; // skip the opening quote
                    last_start = Some(abs);
                }
                search_from = search_from + rel + 1;
            }
        }
    }

    let start = last_start?;

    // Walk forward to find the unescaped closing `"`.
    let mut end = start;
    let mut closing_quote: Option<usize> = None;
    while end < body.len() {
        if body[end] == b'"' {
            // Check that it is not escaped by an odd run of backslashes.
            let mut bs_count = 0usize;
            let mut scan = end;
            while scan > start && body[scan - 1] == b'\\' {
                bs_count += 1;
                scan -= 1;
            }
            if bs_count.is_multiple_of(2) {
                closing_quote = Some(end);
                break;
            }
        }
        end += 1;
    }

    let end = closing_quote?;
    Some(&body[start..end])
}

fn decode_response_content(body: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    let content = extract_content(body).ok_or_else(|| {
        // PHI-safe: log only the response length, never any portion of the
        // body bytes — the response may echo the system/user prompt or
        // contain provider error text that includes excerpted PHI.
        logging::log_system(
            0,
            "llm-remote",
            logging::LogOutcome::Failure,
            alloc::format!("response-parse-fail len={}", body.len()).as_str(),
        );
        "response-parse-failed"
    })?;

    let written = json_unescape(content, out);
    if written > 0 {
        logging::log_system(
            0,
            "llm-remote",
            logging::LogOutcome::Success,
            "remote-llm-ok",
        );
        Ok(written)
    } else if response_empty_due_reasoning_budget(body) {
        Err("response-empty-reasoning-budget")
    } else {
        Err("response-empty")
    }
}

/// Extract text from an Anthropic `/v1/messages` response.
/// Shape: `{"content":[{"type":"text","text":"<response>"}],...}`
fn extract_anthropic_content(body: &[u8]) -> Option<&[u8]> {
    let td_pos = find_bytes(body, b"\"type\":\"text\"")?;
    let after = &body[td_pos..];
    let text_rel = find_bytes(after, b"\"text\":")?;
    let mut abs = text_rel + b"\"text\":".len();
    while abs < after.len() && (after[abs] == b' ' || after[abs] == b'\t') {
        abs += 1;
    }
    if abs >= after.len() || after[abs] != b'"' {
        return None;
    }
    let start = abs + 1;
    let mut end = start;
    while end < after.len() {
        if after[end] == b'"' {
            let mut bs = 0usize;
            let mut scan = end;
            while scan > start && after[scan - 1] == b'\\' {
                bs += 1;
                scan -= 1;
            }
            if bs.is_multiple_of(2) {
                return Some(&after[start..end]);
            }
        }
        end += 1;
    }
    None
}

/// Extract text from a Gemini `generateContent` response.
/// Shape: `{"candidates":[{"content":{"parts":[{"text":"<response>"}]}}]}`
fn extract_gemini_content(body: &[u8]) -> Option<&[u8]> {
    let parts_pos = find_bytes(body, b"\"parts\":")?;
    let after = &body[parts_pos..];
    let text_rel = find_bytes(after, b"\"text\":")?;
    let mut abs = text_rel + b"\"text\":".len();
    while abs < after.len() && (after[abs] == b' ' || after[abs] == b'\t') {
        abs += 1;
    }
    if abs >= after.len() || after[abs] != b'"' {
        return None;
    }
    let start = abs + 1;
    let mut end = start;
    while end < after.len() {
        if after[end] == b'"' {
            let mut bs = 0usize;
            let mut scan = end;
            while scan > start && after[scan - 1] == b'\\' {
                bs += 1;
                scan -= 1;
            }
            if bs.is_multiple_of(2) {
                return Some(&after[start..end]);
            }
        }
        end += 1;
    }
    None
}

fn decode_anthropic_response(body: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    let content = extract_anthropic_content(body).ok_or("response-parse-failed")?;
    let written = json_unescape(content, out);
    if written > 0 {
        Ok(written)
    } else {
        Err("response-empty")
    }
}

fn decode_gemini_response(body: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    let content = extract_gemini_content(body).ok_or("response-parse-failed")?;
    let written = json_unescape(content, out);
    if written > 0 {
        Ok(written)
    } else {
        Err("response-empty")
    }
}

// ── public API ───────────────────────────────────────────────────────────────

/// Attempt remote inference via Azure/OpenAI-compatible Chat Completions.
///
/// * `system` — system instruction (plain text, not JSON-escaped yet)
/// * `user`   — user message (plain text)
/// * `max_tokens` — upper bound on tokens the API should generate
/// * `out`    — output buffer that receives the UTF-8 response text
///
/// Returns the number of bytes written to `out`, or `None` when:
/// - the remote config is absent or `enabled=0`
/// - the network stack is not up
/// - DNS resolution fails
/// - the HTTPS request fails (timeout, TLS error, non-2xx response)
/// - the JSON response cannot be parsed
pub fn infer(system: &str, user: &str, max_tokens: usize, out: &mut [u8]) -> Option<usize> {
    infer_diag(system, user, max_tokens, out).ok()
}

/// Diagnostic variant of [`infer`] that returns the precise failure stage so
/// the caller can print a useful one-liner to the operator console.  All
/// returned `&'static str` values are short, lowercase, and safe to log.
pub fn infer_diag(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
) -> Result<usize, &'static str> {
    infer_diag_with_progress(system, user, max_tokens, out, || {})
}

pub fn infer_diag_with_progress<F>(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
    progress: F,
) -> Result<usize, &'static str>
where
    F: FnMut(),
{
    may_leave(&[system.as_bytes(), user.as_bytes()])?;
    let call = InteractionCall::begin("chat", &[system.as_bytes(), user.as_bytes()]);
    let result = infer_diag_with_progress_impl(system, user, max_tokens, out, progress);
    if let Ok(n) = result {
        if call.outermost {
            crate::kernel::interaction_svc::text(
                crate::kernel::interaction_text::TextChan::Model,
                "answer",
                &[&out[..n.min(out.len())]],
            );
        }
    }
    call.end(result);
    result
}

/// While an app holds patient records, or the operator's line names a
/// patient, no prompt goes to a remote model (2026-12-24).  First in all three entry points, so it covers every caller,
/// and before the interaction log takes a digest or the text.
fn may_leave(parts: &[&[u8]]) -> Result<(), &'static str> {
    if crate::kernel::llm_engine::records_held() {
        return Err("patient-records-stay-on-the-device");
    }
    if crate::kernel::private_line::refuse() {
        return Err("names-a-patient");
    }
    // A Wi-Fi password this device used never goes to a remote model
    // (owner, 2026-12-30), whatever carries it: chat history, a plan
    // step, a script.  Exact bytes; an encoded form is not found.
    if crate::kernel::wifi_svc::password_in(parts) {
        return Err("holds-a-wifi-password");
    }
    Ok(())
}

/// Interaction-log bracket around one remote model call (2026-12-09, UCF
/// LOG-007): one row with endpoint host, deployment, prompt and answer byte
/// counts, duration and outcome — never the text.  The streaming entry
/// point can fall back to the buffered one; only the OUTERMOST bracket
/// writes the row, so a call is one row whatever path it took.
struct InteractionCall {
    outermost: bool,
    kind: &'static str,
    start_ms: u64,
    prompt_bytes: usize,
    sum: u32,
}

static INTERACTION_CALL_OPEN: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

impl InteractionCall {
    fn begin(kind: &'static str, parts: &[&[u8]]) -> Self {
        let outermost = !INTERACTION_CALL_OPEN.swap(true, core::sync::atomic::Ordering::AcqRel);
        // Same digest the DataExport audit rows carry (CRC32 over the
        // concatenated parts), so the two can be matched — computed without
        // copying the parts.
        let (prompt_bytes, sum) = if outermost {
            (
                parts.iter().map(|p| p.len()).sum(),
                crate::kernel::interaction_log::crc32_parts(parts),
            )
        } else {
            (0, 0)
        };
        if outermost {
            crate::kernel::interaction_svc::text(
                crate::kernel::interaction_text::TextChan::Model,
                "prompt",
                parts,
            );
        }
        Self {
            outermost,
            kind,
            start_ms: crate::kernel::wallclock::monotonic_ms(),
            prompt_bytes,
            sum,
        }
    }

    fn end(self, result: Result<usize, &'static str>) {
        if !self.outermost {
            return;
        }
        INTERACTION_CALL_OPEN.store(false, core::sync::atomic::Ordering::Release);
        let cfg = load_config_or_cached().ok();
        let (host, model) = cfg
            .as_ref()
            .map_or(("-", "-"), |c| (c.host.as_str(), c.deployment.as_str()));
        // Refused before anything left the device = the HIPAA gate.
        let denied = result.is_err() && security_config::config().validate_hipaa().is_err();
        crate::kernel::interaction_svc::llm_remote(
            host,
            model,
            self.kind,
            self.prompt_bytes,
            result.unwrap_or(0),
            crate::kernel::wallclock::monotonic_ms().saturating_sub(self.start_ms),
            self.sum,
            result.err(),
            denied,
        );
    }
}

fn infer_diag_with_progress_impl<F>(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
    mut progress: F,
) -> Result<usize, &'static str>
where
    F: FnMut(),
{
    // Pre-compute the audit-log payload digest from the combined system+user
    // prompt bytes.  CRC32 is non-cryptographic but matches the `data_hash`
    // semantics of every other AUDIT_LOG entry (LOG-002 "hash, never data").
    let mut prompt_digest_buf: Vec<u8> = Vec::with_capacity(system.len() + user.len());
    prompt_digest_buf.extend_from_slice(system.as_bytes());
    prompt_digest_buf.extend_from_slice(user.as_bytes());
    let prompt_hash = crypto::crc32(&prompt_digest_buf);
    if !net::is_up() {
        return Err("net-down");
    }

    let cfg = load_config_or_cached()?;
    let audit_resource_str: &'static str = audit_resource(cfg.provider);

    // ── HIPAA gate ───────────────────────────────────────────────────────
    // Remote LLM calls always enforce HIPAA validation, regardless of the
    // global `hipaa_mode` flag. Prompts can carry PHI off-device, so the
    // BAA + TLS 1.2+ + audit + encryption-at-rest controls are required
    // before any prompt leaves the kernel. An operator who turns off
    // `hipaa_mode` system-wide does NOT bypass this gate — the LLM remote
    // path is unconditionally HIPAA-gated. Audit-log the deny so the
    // operator can see why an inference attempt never hit the network.
    let sec_cfg = security_config::config();
    if let Err(reason) = sec_cfg.validate_hipaa() {
        audit::AUDIT_LOG.log(audit::AuditEntry {
            timestamp: 0,
            user_id: u32::MAX,
            action: audit::AuditAction::DataExport,
            resource: audit_resource_str,
            result: audit::AuditResult::Denied,
            data_hash: prompt_hash,
            prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
        });
        // Propagate the specific reason ("Business Associate Agreement
        // not signed", "TLS must be enabled", etc.) so the operator can
        // diagnose without grepping the audit log.
        return Err(reason);
    }

    // ── inference start audit entry ─────────────────────────────────────
    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource: audit_resource_str,
        result: audit::AuditResult::Success,
        data_hash: prompt_hash,
        prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
    });

    // Use cached IP when available to avoid a DNS round-trip on every call.
    let ip = if let Some(cached) = cached_dns_ip() {
        logging::log_network(
            0,
            "llm-remote",
            "dns-resolve",
            &cfg.host,
            logging::LogOutcome::Info,
            "cached",
        );
        cached
    } else if let Some(configured_ip) = cfg.host_ip {
        logging::log_network(
            0,
            "llm-remote",
            "dns-resolve",
            &cfg.host,
            logging::LogOutcome::Info,
            alloc::format!(
                "configured-host-ip {}.{}.{}.{}",
                configured_ip[0],
                configured_ip[1],
                configured_ip[2],
                configured_ip[3]
            )
            .as_str(),
        );
        cache_dns_ip(configured_ip);
        configured_ip
    } else if let Some(resolved) = dns::resolve(&cfg.host) {
        logging::log_network(
            0,
            "llm-remote",
            "dns-resolve",
            &cfg.host,
            logging::LogOutcome::Success,
            alloc::format!(
                "{}.{}.{}.{}",
                resolved[0],
                resolved[1],
                resolved[2],
                resolved[3]
            )
            .as_str(),
        );
        cache_dns_ip(resolved);
        resolved
    } else {
        let fallback = cfg.host_ip.ok_or("dns-resolve-failed")?;
        logging::log_network(
            0,
            "llm-remote",
            "dns-resolve",
            &cfg.host,
            logging::LogOutcome::Info,
            alloc::format!(
                "fallback-host-ip {}.{}.{}.{}",
                fallback[0],
                fallback[1],
                fallback[2],
                fallback[3]
            )
            .as_str(),
        );
        cache_dns_ip(fallback);
        fallback
    };

    let path = match cfg.provider {
        RemoteProvider::AzureOpenAi => format!(
            "/openai/deployments/{}/chat/completions?api-version={}",
            cfg.deployment, cfg.api_version,
        ),
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            String::from("/v1/chat/completions")
        }
        RemoteProvider::Anthropic => String::from("/v1/messages"),
        RemoteProvider::Gemini => format!("/v1beta/models/{}:generateContent", cfg.deployment),
    };

    let body = match cfg.provider {
        RemoteProvider::AzureOpenAi | RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            let model_prefix = model_json_prefix(&cfg);
            if deployment_needs_reasoning_controls(&cfg.deployment) {
                // ANY change to the literal here must be paired with a matching
                // update in `scripts/check-azure-gpt5-request.sh`.
                let completion_budget = max_tokens.max(1536);
                format!(
                    "{{{}\"messages\":[{{\"role\":\"system\",\"content\":\"{}\"}},{{\"role\":\"user\",\"content\":\"{}\"}}],\"max_completion_tokens\":{},\"reasoning_effort\":\"minimal\"}}",
                    model_prefix, json_escape(system), json_escape(user), completion_budget,
                )
            } else {
                format!(
                    "{{{}\"messages\":[{{\"role\":\"system\",\"content\":\"{}\"}},{{\"role\":\"user\",\"content\":\"{}\"}}],\"{}\":{},\"temperature\":0}}",
                    model_prefix, json_escape(system), json_escape(user),
                    completion_token_field(&cfg), max_tokens,
                )
            }
        }
        RemoteProvider::Anthropic => format!(
            "{{\"model\":\"{}\",\"max_tokens\":{},\"system\":\"{}\",\"messages\":[{{\"role\":\"user\",\"content\":\"{}\"}}]}}",
            json_escape(&cfg.deployment), max_tokens, json_escape(system), json_escape(user),
        ),
        RemoteProvider::Gemini => format!(
            "{{\"system_instruction\":{{\"parts\":[{{\"text\":\"{}\"}}]}},\"contents\":[{{\"role\":\"user\",\"parts\":[{{\"text\":\"{}\"}}]}}],\"generationConfig\":{{\"maxOutputTokens\":{}}}}}",
            json_escape(system), json_escape(user), max_tokens,
        ),
    };

    let auth_value: Zeroizing<String> = match cfg.provider {
        RemoteProvider::AzureOpenAi => Zeroizing::new(cfg.api_key.as_str().into()),
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            Zeroizing::new(format!("Bearer {}", cfg.api_key.as_str()))
        }
        RemoteProvider::Anthropic | RemoteProvider::Gemini => {
            Zeroizing::new(cfg.api_key.as_str().into())
        }
    };
    let auth_header = match cfg.provider {
        RemoteProvider::AzureOpenAi => "api-key",
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => "Authorization",
        RemoteProvider::Anthropic => "x-api-key",
        RemoteProvider::Gemini => "x-goog-api-key",
    };

    let mut headers_vec: Vec<(&str, &str)> = alloc::vec![
        ("Content-Type", "application/json"),
        (auth_header, auth_value.as_str()),
    ];
    if cfg.provider == RemoteProvider::Anthropic {
        headers_vec.push(("anthropic-version", ANTHROPIC_API_VERSION));
    }

    let req = https_client::CloudRequest {
        method: b"POST",
        host: &cfg.host,
        path: &path,
        headers: &headers_vec,
        body: body.as_bytes(),
    };

    // Diagnostic: send request metadata to internal logging (not UART).
    logging::log_network(
        0,
        "llm-remote",
        "post-path",
        &cfg.host,
        logging::LogOutcome::Info,
        &path,
    );
    // PHI-safe: log only the request body length, never the bytes — the
    // serialised JSON contains the full system+user prompt, which may itself
    // be PHI under HIPAA §164.514.
    logging::log_system(
        0,
        "llm-remote",
        logging::LogOutcome::Info,
        alloc::format!("body-len={}", body.len()).as_str(),
    );

    // ── wall-clock deadline harness ──────────────────────────────────────
    // The inner client polls; we install a progress closure that signals
    // `request_abort()` as soon as the wall-clock budget is exceeded.  The
    // outer `*_MAX_POLLS` cap stays as belt-and-suspenders if the monotonic
    // counter is unavailable or stuck.
    let deadline_total_ms = HANDSHAKE_TIMEOUT_MS.saturating_add(RESPONSE_TIMEOUT_MS);
    let deadline_at = monotonic_now_ms().map(|now| now.saturating_add(deadline_total_ms));
    https_client::clear_abort_request();

    let primary_result = https_client::https_request_with_limits_and_progress(
        ip,
        &req,
        HANDSHAKE_MAX_POLLS,
        RESPONSE_MAX_POLLS,
        || {
            progress();
            if let Some(d) = deadline_at {
                if let Some(now) = monotonic_now_ms() {
                    if now >= d {
                        https_client::request_abort();
                    }
                }
            }
        },
    );

    let outcome: Result<usize, &'static str> = match primary_result {
        Ok(resp) if resp.status >= 200 && resp.status < 300 => match cfg.provider {
            RemoteProvider::Anthropic => decode_anthropic_response(&resp.body, out),
            RemoteProvider::Gemini => decode_gemini_response(&resp.body, out),
            _ => decode_response_content(&resp.body, out),
        },
        Ok(resp) => {
            logging::log_system(
                0,
                "llm-remote",
                logging::LogOutcome::Failure,
                "remote-llm-non-2xx",
            );
            // Map common HTTP statuses to short diagnostic strings.
            let stage = match resp.status {
                401 | 403 => "http-401/403-auth",
                404 => "http-404-deployment",
                429 => "http-429-rate-limited",
                s if s >= 500 => "http-5xx-server",
                _ => "http-non-2xx",
            };
            Err(stage)
        }
        Err(e) => {
            // If the TCP connect failed, the cached IP may be stale (DNS TTL
            // expired or Azure endpoint IP rotated).  Invalidate the cache so
            // the next call re-resolves.  We do not retry here because the
            // connection itself timed out and a retry on the same call would
            // add latency rather than remove it.
            if let https_client::CloudClientError::TcpConnect = e {
                invalidate_dns_ip_cache();
            }

            // Compatibility retry: some deployments reject the richer body
            // shape even with valid credentials/api-version. Retry with a
            // minimal user-only payload before surfacing failure.
            let mut retry_outcome: Option<Result<usize, &'static str>> = None;
            if let https_client::CloudClientError::HttpError(400) = e {
                let retry_token_field = completion_token_field(&cfg);
                let retry_model_prefix = model_json_prefix(&cfg);
                let retry_body = format!(
                    "{{{}\"messages\":[{{\"role\":\"user\",\"content\":\"{}\\n\\n{}\"}}],\"{}\":{}}}",
                    retry_model_prefix,
                    json_escape(system),
                    json_escape(user),
                    retry_token_field,
                    max_tokens.max(256),
                );
                let retry_req = https_client::CloudRequest {
                    method: b"POST",
                    host: &cfg.host,
                    path: &path,
                    headers: &headers_vec,
                    body: retry_body.as_bytes(),
                };
                // Reset abort flag for the retry; carry the same wall-clock
                // deadline budget forward — total bound is unchanged.
                https_client::clear_abort_request();
                match https_client::https_request_with_limits_and_progress(
                    ip,
                    &retry_req,
                    HANDSHAKE_MAX_POLLS,
                    RESPONSE_MAX_POLLS,
                    || {
                        progress();
                        if let Some(d) = deadline_at {
                            if let Some(now) = monotonic_now_ms() {
                                if now >= d {
                                    https_client::request_abort();
                                }
                            }
                        }
                    },
                ) {
                    Ok(resp_retry) if resp_retry.status >= 200 && resp_retry.status < 300 => {
                        logging::log_system(
                            0,
                            "llm-remote",
                            logging::LogOutcome::Info,
                            "remote-llm-compat-retry-ok",
                        );
                        retry_outcome = Some(decode_response_content(&resp_retry.body, out));
                    }
                    _ => {}
                }
            }

            if let Some(r) = retry_outcome {
                r
            } else {
                logging::log_system(
                    0,
                    "llm-remote",
                    logging::LogOutcome::Failure,
                    "remote-llm-request-failed",
                );
                let alert_code = https_client::get_and_clear_last_tls_alert();
                Err(map_cloud_error(e, alert_code))
            }
        }
    };

    // ── inference outcome audit entry ───────────────────────────────────
    let audit_result = if outcome.is_ok() {
        audit::AuditResult::Success
    } else {
        audit::AuditResult::Failure
    };
    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource: audit_resource_str,
        result: audit_result,
        data_hash: prompt_hash,
        prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
    });
    outcome
}

/// Streaming variant of [`infer_diag_with_progress`].  Issues the same
/// chat-completion request but with `"stream": true`, parses the
/// `text/event-stream` response, and invokes `on_token(delta_bytes)`
/// once per content delta as it arrives over the wire.  The full
/// concatenated response is also written into `out` so callers that
/// want the whole answer at the end (chat history, audit) still get
/// it via the returned byte count — same contract as the buffered
/// variant.
///
/// SSE framing handled:
///   * Chunks split arbitrarily by HTTP chunked-encoding boundaries
///     (the SSE parser accumulates until `\n\n` event terminators).
///   * Multiple `data:` lines per event (concatenated per SSE spec).
///   * `data: [DONE]` terminal sentinel (Azure / `OpenAI` both emit it).
///   * SSE comment lines (`: keep-alive`) ignored.
///   * `delta.content` field extracted via the same naive-but-robust
///     scan as the buffered path's `extract_content`, scoped to the
///     `delta` object so the `role`/`tool_calls` siblings don't fool
///     it.  JSON escape sequences decoded via `json_unescape`.
///
/// Skipped paths vs `infer_diag_with_progress`:
///   * No compatibility-retry on HTTP 400.  Operators using the
///     streaming variant get cleaner error semantics; the retry path
///     is only useful for proven-broken deployments and the caller
///     can fall back to the buffered variant if needed.
///   * No reasoning-effort body shape — GPT-5-class deployments that
///     need `reasoning_effort:minimal` should keep using the
///     buffered variant until their streaming output format is
///     proven stable here.
pub fn infer_streaming_with_progress<F, G>(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
    progress: F,
    on_token: G,
) -> Result<usize, &'static str>
where
    F: FnMut(),
    G: FnMut(&[u8]),
{
    may_leave(&[system.as_bytes(), user.as_bytes()])?;
    let call = InteractionCall::begin("stream", &[system.as_bytes(), user.as_bytes()]);
    let result =
        infer_streaming_with_progress_impl(system, user, max_tokens, out, progress, on_token);
    if let Ok(n) = result {
        if call.outermost {
            crate::kernel::interaction_svc::text(
                crate::kernel::interaction_text::TextChan::Model,
                "answer",
                &[&out[..n.min(out.len())]],
            );
        }
    }
    call.end(result);
    result
}

fn infer_streaming_with_progress_impl<F, G>(
    system: &str,
    user: &str,
    max_tokens: usize,
    out: &mut [u8],
    mut progress: F,
    mut on_token: G,
) -> Result<usize, &'static str>
where
    F: FnMut(),
    G: FnMut(&[u8]),
{
    // ── Operator kill-switch ─────────────────────────────────────────
    // Some deployments (or proxies in front of Azure) don't deliver the
    // SSE response format the streaming path expects, surfacing as
    // "https-parse-error" before any token reaches the operator.  When
    // the operator has explicitly disabled streaming via `llm streaming
    // off`, bypass the SSE path entirely and use the buffered variant.
    if !streaming_enabled() {
        return infer_diag_with_progress(system, user, max_tokens, out, progress);
    }

    // ── GPT-5-class fallback ─────────────────────────────────────────
    // Deployments that require reasoning_effort:minimal use a different
    // request body shape (max_completion_tokens, no temperature, no
    // stream — the streaming format under reasoning controls is not
    // proven stable here).  Route those through the buffered variant
    // so chat against a GPT-5 deployment still works; the caller sees
    // `Ok(rlen)` with the full response in `out` and on_token NEVER
    // fires (the caller branch that handles "no streamed tokens but
    // rlen > 0" renders the full response from `out`).
    if let Ok(cfg_peek) = load_config_or_cached() {
        if deployment_needs_reasoning_controls(&cfg_peek.deployment) {
            return infer_diag_with_progress(system, user, max_tokens, out, progress);
        }
    }

    // ── Shared prep: digest, HIPAA gate, audit, DNS ──────────────────
    let mut prompt_digest_buf: Vec<u8> = Vec::with_capacity(system.len() + user.len());
    prompt_digest_buf.extend_from_slice(system.as_bytes());
    prompt_digest_buf.extend_from_slice(user.as_bytes());
    let prompt_hash = crypto::crc32(&prompt_digest_buf);
    if !net::is_up() {
        return Err("net-down");
    }
    let cfg = load_config_or_cached()?;
    let audit_resource_str: &'static str = audit_resource(cfg.provider);

    let sec_cfg = security_config::config();
    if let Err(reason) = sec_cfg.validate_hipaa() {
        audit::AUDIT_LOG.log(audit::AuditEntry {
            timestamp: 0,
            user_id: u32::MAX,
            action: audit::AuditAction::DataExport,
            resource: audit_resource_str,
            result: audit::AuditResult::Denied,
            data_hash: prompt_hash,
            prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
        });
        return Err(reason);
    }
    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource: audit_resource_str,
        result: audit::AuditResult::Success,
        data_hash: prompt_hash,
        prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
    });

    // Use cached DNS to avoid round-trip per call; fall back to resolve.
    let ip = if let Some(cached) = cached_dns_ip() {
        cached
    } else if let Some(configured_ip) = cfg.host_ip {
        cache_dns_ip(configured_ip);
        configured_ip
    } else {
        match dns::resolve(&cfg.host) {
            Some(resolved) => {
                cache_dns_ip(resolved);
                resolved
            }
            None => cfg.host_ip.ok_or("dns-resolve-failed")?,
        }
    };

    let path = match cfg.provider {
        RemoteProvider::AzureOpenAi => format!(
            "/openai/deployments/{}/chat/completions?api-version={}",
            cfg.deployment, cfg.api_version,
        ),
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            String::from("/v1/chat/completions")
        }
        RemoteProvider::Anthropic => String::from("/v1/messages"),
        RemoteProvider::Gemini => {
            format!("/v1beta/models/{}:streamGenerateContent", cfg.deployment)
        }
    };

    let body = match cfg.provider {
        RemoteProvider::AzureOpenAi | RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            let model_prefix = model_json_prefix(&cfg);
            format!(
                "{{{}\"messages\":[{{\"role\":\"system\",\"content\":\"{}\"}},{{\"role\":\"user\",\"content\":\"{}\"}}],\"{}\":{},\"temperature\":0,\"stream\":true}}",
                model_prefix, json_escape(system), json_escape(user),
                completion_token_field(&cfg), max_tokens,
            )
        }
        RemoteProvider::Anthropic => format!(
            "{{\"model\":\"{}\",\"max_tokens\":{},\"system\":\"{}\",\"messages\":[{{\"role\":\"user\",\"content\":\"{}\"}}],\"stream\":true}}",
            json_escape(&cfg.deployment), max_tokens, json_escape(system), json_escape(user),
        ),
        RemoteProvider::Gemini => format!(
            "{{\"system_instruction\":{{\"parts\":[{{\"text\":\"{}\"}}]}},\"contents\":[{{\"role\":\"user\",\"parts\":[{{\"text\":\"{}\"}}]}}],\"generationConfig\":{{\"maxOutputTokens\":{}}}}}",
            json_escape(system), json_escape(user), max_tokens,
        ),
    };

    let auth_value: Zeroizing<String> = match cfg.provider {
        RemoteProvider::AzureOpenAi => Zeroizing::new(cfg.api_key.as_str().into()),
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            Zeroizing::new(format!("Bearer {}", cfg.api_key.as_str()))
        }
        RemoteProvider::Anthropic | RemoteProvider::Gemini => {
            Zeroizing::new(cfg.api_key.as_str().into())
        }
    };
    let auth_header = match cfg.provider {
        RemoteProvider::AzureOpenAi => "api-key",
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => "Authorization",
        RemoteProvider::Anthropic => "x-api-key",
        RemoteProvider::Gemini => "x-goog-api-key",
    };
    let mut headers_vec: Vec<(&str, &str)> = alloc::vec![
        ("Content-Type", "application/json"),
        ("Accept", "text/event-stream"),
        (auth_header, auth_value.as_str()),
    ];
    if cfg.provider == RemoteProvider::Anthropic {
        headers_vec.push(("anthropic-version", ANTHROPIC_API_VERSION));
    }
    let req = https_client::CloudRequest {
        method: b"POST",
        host: &cfg.host,
        path: &path,
        headers: &headers_vec,
        body: body.as_bytes(),
    };

    // ── SSE state machine ───────────────────────────────────────────
    // Accumulator that survives across chunk boundaries.  Each chunk
    // may end mid-event; we buffer until we see `\n\n` (the SSE event
    // terminator) and parse the complete event then.
    let mut sse_buf: Vec<u8> = Vec::with_capacity(4096);
    let mut bytes_written: usize = 0;
    let mut hit_done = false;

    // Wall-clock deadline + abort plumbing — same shape as the
    // buffered variant.
    let deadline_total_ms = HANDSHAKE_TIMEOUT_MS.saturating_add(RESPONSE_TIMEOUT_MS);
    let deadline_at = monotonic_now_ms().map(|now| now.saturating_add(deadline_total_ms));
    https_client::clear_abort_request();

    let result = https_client::https_request_streaming_with_progress(
        ip,
        &req,
        HANDSHAKE_MAX_POLLS,
        RESPONSE_MAX_POLLS,
        || {
            progress();
            if let Some(d) = deadline_at {
                if let Some(now) = monotonic_now_ms() {
                    if now >= d {
                        https_client::request_abort();
                    }
                }
            }
        },
        |chunk_payload| {
            if hit_done {
                return;
            }
            sse_buf.extend_from_slice(chunk_payload);
            // Drain complete events.  Per RFC 8895 §9, the event
            // terminator is either `\r\n\r\n` (the spec-canonical form
            // Azure / OpenAI emit) or bare `\n\n` (LF-only servers,
            // proxies that normalise line endings).  Earlier code only
            // looked for `\n\n` and missed every Azure response — the
            // buffer filled with un-parsed CRLF-delimited events,
            // streaming returned 0 bytes, and the operator saw
            // "remote unavailable" before any token landed.
            loop {
                let Some((end, sep_len)) = find_sse_event_boundary(&sse_buf) else {
                    return;
                };
                let event_bytes: Vec<u8> = sse_buf.drain(..end + sep_len).take(end).collect();
                match cfg.provider {
                    RemoteProvider::Anthropic => process_anthropic_sse_event(
                        &event_bytes,
                        out,
                        &mut bytes_written,
                        &mut hit_done,
                        &mut on_token,
                    ),
                    RemoteProvider::Gemini => process_gemini_sse_event(
                        &event_bytes,
                        out,
                        &mut bytes_written,
                        &mut hit_done,
                        &mut on_token,
                    ),
                    _ => process_sse_event(
                        &event_bytes,
                        out,
                        &mut bytes_written,
                        &mut hit_done,
                        &mut on_token,
                    ),
                }
                if hit_done {
                    // Politely close the stream — abort so the HTTPS loop
                    // exits cleanly rather than waiting for the server to
                    // hang up after the done signal.
                    https_client::request_abort();
                    return;
                }
            }
        },
    );

    let final_outcome: Result<usize, &'static str> = match result {
        Ok(resp) if resp.status >= 200 && resp.status < 300 => {
            // Drain any tail event the body might still hold without a
            // trailing `\n\n` (some servers omit it on the final frame).
            if !sse_buf.is_empty() && !hit_done {
                let tail = core::mem::take(&mut sse_buf);
                process_sse_event(&tail, out, &mut bytes_written, &mut hit_done, &mut on_token);
            }
            Ok(bytes_written)
        }
        Ok(resp) => {
            let stage = match resp.status {
                401 | 403 => "http-401/403-auth",
                404 => "http-404-deployment",
                429 => "http-429-rate-limited",
                s if s >= 500 => "http-5xx-server",
                _ => "http-non-2xx",
            };
            Err(stage)
        }
        Err(e) => {
            // [DONE] handling: when the SSE [DONE] sentinel arrives we
            // call `request_abort()` from inside the chunk callback so
            // the HTTPS receive loop exits cleanly rather than waiting
            // for the server to hang up after `data: [DONE]`.  The
            // next iteration of the receive loop sees the abort flag
            // and returns `Err(Aborted)` — that's the *only* terminal
            // state that's actually a successful stream completion.
            //
            // Other error variants (`ParseError`, `BufferOverflow`,
            // TLS alerts, etc.) are real failures: the streaming
            // body re-parse is bypassed via `parse_http_status_only`,
            // so a `ParseError` here means the HTTP status line itself
            // was malformed — not a chunked-tail glitch.  Surface the
            // diagnostic stage verbatim so operators see the actual
            // failure rather than a workaround-masked one.
            if hit_done && matches!(e, https_client::CloudClientError::Aborted) {
                Ok(bytes_written)
            } else {
                let alert = https_client::get_and_clear_last_tls_alert();
                Err(map_cloud_error(e, alert))
            }
        }
    };

    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource: audit_resource_str,
        result: if final_outcome.is_ok() {
            audit::AuditResult::Success
        } else {
            audit::AuditResult::Failure
        },
        data_hash: prompt_hash,
        prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
    });

    final_outcome
}

// process_sse_event + extract_delta_content moved to
// crate::kernel::llm_codec for host-test mountability.

/// Translate a [`https_client::CloudClientError`] into the short diagnostic
/// stage string surfaced to operators.  Extracted from `infer_diag_with_progress`
/// so the audit-log restructuring keeps the per-error mapping in one place.
fn map_cloud_error(e: https_client::CloudClientError, alert_code: u8) -> &'static str {
    match e {
        https_client::CloudClientError::NoNetwork => "https-no-network",
        https_client::CloudClientError::TcpConnect => "https-tcp-connect",
        https_client::CloudClientError::ProxyConnect => "https-proxy-connect",
        https_client::CloudClientError::EchRejected => "https-ech-rejected",
        https_client::CloudClientError::TlsRequired => {
            // If we have an alert code, return a more specific stage string
            if alert_code != 0 {
                match alert_code {
                    42 => "https-tls-bad-certificate",
                    43 => "https-tls-unsupported-certificate",
                    47 => "https-tls-illegal-parameter",
                    70 => "https-tls-protocol-version",
                    71 => "https-tls-insufficient-security",
                    80 => "https-tls-internal-error",
                    _ => "https-tls-alert",
                }
            } else {
                "https-tls-handshake"
            }
        }
        https_client::CloudClientError::HttpError(status) => {
            if status == 400 {
                "http-400-bad-request"
            } else if status == 401 || status == 403 {
                "http-401/403-auth"
            } else if status == 404 {
                "http-404-deployment"
            } else if status == 429 {
                "http-429-rate-limited"
            } else if status >= 500 {
                "http-5xx-server"
            } else {
                "http-non-2xx"
            }
        }
        https_client::CloudClientError::BufferOverflow => "https-buffer-overflow",
        https_client::CloudClientError::ParseError => "https-parse-error",
        https_client::CloudClientError::Truncated => "https-body-truncated",
        https_client::CloudClientError::Internal => "https-internal",
        https_client::CloudClientError::Aborted => "synthesis-timed-out",
        https_client::CloudClientError::PolicyDenied => "synthesis-policy-denied",
        https_client::CloudClientError::Oom => "https-out-of-memory",
    }
}

/// Return `true` if a valid remote config exists in the encrypted FS.
/// Does not perform DNS resolution or network I/O.
///
pub fn is_configured() -> bool {
    // Status lines must reflect the current guest file, not a cached fallback,
    // otherwise `remote=yes` can be printed immediately before a create step
    // fails with `config-missing-or-disabled`.
    match load_config() {
        Ok(cfg) => {
            cache_config(Some(cfg));
            CONFIG_PRESENT_CACHE.store(1, Ordering::Release);
            true
        }
        Err("config-missing-or-disabled") => {
            cache_config(None);
            CONFIG_PRESENT_CACHE.store(0, Ordering::Release);
            false
        }
        Err(_) => false,
    }
}

/// What the last read of the remote config found, without reading it again;
/// `None` = not read yet (world model fact `llm.remote.active`).
pub fn configured_if_known() -> Option<bool> {
    match CONFIG_PRESENT_CACHE.load(Ordering::Acquire) {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

pub fn is_configured_cached() -> bool {
    CONFIG_PRESENT_CACHE.load(Ordering::Acquire) == 1
}

/// Maximum raw-image size (before base64 inflation) we accept for a
/// single vision request.  5 MiB pre-base64 = ~6.7 MiB encoded; with
/// the JSON overhead, the request body stays under 7 MiB, well within
/// the `HTTPS_RESPONSE_MAX` 16 MiB cap and a realistic ceiling for the
/// kernel heap + TLS write path.  Operators sending larger images
/// should down-sample via `_medimg` before calling `vision_chat`.
pub const VISION_IMAGE_MAX_BYTES: usize = 5 * 1024 * 1024;

/// Multimodal chat completion.  Sends the standard system/user messages
/// PLUS an inline base64-encoded image to the configured remote
/// deployment.  Requires a vision-capable model (GPT-4o, GPT-4 Turbo
/// with Vision, GPT-5).  Same HIPAA gate, audit chain, and HTTPS
/// pipeline as [`infer_diag`] — vision input is treated as
/// potentially-PHI like text input, so BAA + TLS + audit are
/// mandatory.
///
/// `mime` should be one of `image/jpeg`, `image/png`, `image/gif`,
/// `image/webp` (the four formats `OpenAI`'s vision API accepts).
/// Larger pre-base64 payloads than `VISION_IMAGE_MAX_BYTES` are
/// rejected with `image-too-large`; callers should down-sample first.
///
/// Returns the byte length written into `out` on success, or a stable
/// stage string on failure (same vocabulary as `infer_diag`).
pub fn infer_vision_diag(
    system: &str,
    user: &str,
    image: &[u8],
    mime: &str,
    max_tokens: usize,
    out: &mut [u8],
) -> Result<usize, &'static str> {
    may_leave(&[system.as_bytes(), user.as_bytes(), image])?;
    let call = InteractionCall::begin("vision", &[system.as_bytes(), user.as_bytes(), image]);
    let result = infer_vision_diag_impl(system, user, image, mime, max_tokens, out);
    if let Ok(n) = result {
        if call.outermost {
            crate::kernel::interaction_svc::text(
                crate::kernel::interaction_text::TextChan::Model,
                "answer",
                &[&out[..n.min(out.len())]],
            );
        }
    }
    call.end(result);
    result
}

fn infer_vision_diag_impl(
    system: &str,
    user: &str,
    image: &[u8],
    mime: &str,
    max_tokens: usize,
    out: &mut [u8],
) -> Result<usize, &'static str> {
    if image.is_empty() {
        return Err("image-empty");
    }
    if image.len() > VISION_IMAGE_MAX_BYTES {
        return Err("image-too-large");
    }
    // Whitelist MIME — the OpenAI / Azure vision endpoints accept
    // only these four; sending a made-up type produces an opaque
    // 400 from the upstream.
    let mime_ok = matches!(
        mime,
        "image/jpeg" | "image/png" | "image/gif" | "image/webp"
    );
    if !mime_ok {
        return Err("image-mime-unsupported");
    }

    // ── Shared prep: digest, HIPAA gate, audit, DNS ──────────────────
    // Image bytes contribute to the prompt hash so the audit chain
    // can link a request to a specific (system, user, image) tuple
    // without storing any of them.
    let mut prompt_digest_buf: Vec<u8> =
        Vec::with_capacity(system.len() + user.len() + image.len());
    prompt_digest_buf.extend_from_slice(system.as_bytes());
    prompt_digest_buf.extend_from_slice(user.as_bytes());
    prompt_digest_buf.extend_from_slice(image);
    let prompt_hash = crypto::crc32(&prompt_digest_buf);
    if !net::is_up() {
        return Err("net-down");
    }
    let cfg = load_config_or_cached()?;
    let audit_resource_str: &'static str = audit_resource(cfg.provider);

    let sec_cfg = security_config::config();
    if let Err(reason) = sec_cfg.validate_hipaa() {
        audit::AUDIT_LOG.log(audit::AuditEntry {
            timestamp: 0,
            user_id: u32::MAX,
            action: audit::AuditAction::DataExport,
            resource: audit_resource_str,
            result: audit::AuditResult::Denied,
            data_hash: prompt_hash,
            prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
        });
        return Err(reason);
    }
    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource: audit_resource_str,
        result: audit::AuditResult::Success,
        data_hash: prompt_hash,
        prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
    });

    let ip = if let Some(cached) = cached_dns_ip() {
        cached
    } else if let Some(configured_ip) = cfg.host_ip {
        cache_dns_ip(configured_ip);
        configured_ip
    } else {
        match dns::resolve(&cfg.host) {
            Some(resolved) => {
                cache_dns_ip(resolved);
                resolved
            }
            None => cfg.host_ip.ok_or("dns-resolve-failed")?,
        }
    };

    let path = match cfg.provider {
        RemoteProvider::AzureOpenAi => format!(
            "/openai/deployments/{}/chat/completions?api-version={}",
            cfg.deployment, cfg.api_version,
        ),
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            String::from("/v1/chat/completions")
        }
        RemoteProvider::Anthropic => String::from("/v1/messages"),
        RemoteProvider::Gemini => format!("/v1beta/models/{}:generateContent", cfg.deployment),
    };

    let b64 = base64_encode_std(image);
    let body = match cfg.provider {
        RemoteProvider::AzureOpenAi | RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            let model_prefix = model_json_prefix(&cfg);
            let token_field = if deployment_needs_reasoning_controls(&cfg.deployment) {
                "max_completion_tokens"
            } else {
                completion_token_field(&cfg)
            };
            format!(
                "{{{}\"messages\":[{{\"role\":\"system\",\"content\":\"{}\"}},{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{}\"}},{{\"type\":\"image_url\",\"image_url\":{{\"url\":\"data:{};base64,{}\"}}}}]}}],\"{}\":{}}}",
                model_prefix, json_escape(system), json_escape(user), mime, b64, token_field, max_tokens,
            )
        }
        RemoteProvider::Anthropic => format!(
            "{{\"model\":\"{}\",\"max_tokens\":{},\"system\":\"{}\",\"messages\":[{{\"role\":\"user\",\"content\":[{{\"type\":\"image\",\"source\":{{\"type\":\"base64\",\"media_type\":\"{}\",\"data\":\"{}\"}}}},{{\"type\":\"text\",\"text\":\"{}\"}}]}}]}}",
            json_escape(&cfg.deployment), max_tokens, json_escape(system), mime, b64, json_escape(user),
        ),
        RemoteProvider::Gemini => format!(
            "{{\"system_instruction\":{{\"parts\":[{{\"text\":\"{}\"}}]}},\"contents\":[{{\"role\":\"user\",\"parts\":[{{\"inlineData\":{{\"mimeType\":\"{}\",\"data\":\"{}\"}}}},{{\"text\":\"{}\"}}]}}],\"generationConfig\":{{\"maxOutputTokens\":{}}}}}",
            json_escape(system), mime, b64, json_escape(user), max_tokens,
        ),
    };

    let auth_value: Zeroizing<String> = match cfg.provider {
        RemoteProvider::AzureOpenAi => Zeroizing::new(cfg.api_key.as_str().into()),
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => {
            Zeroizing::new(format!("Bearer {}", cfg.api_key.as_str()))
        }
        RemoteProvider::Anthropic | RemoteProvider::Gemini => {
            Zeroizing::new(cfg.api_key.as_str().into())
        }
    };
    let auth_header = match cfg.provider {
        RemoteProvider::AzureOpenAi => "api-key",
        RemoteProvider::OpenAi | RemoteProvider::OpenAiCompatible => "Authorization",
        RemoteProvider::Anthropic => "x-api-key",
        RemoteProvider::Gemini => "x-goog-api-key",
    };
    let mut headers_vec: Vec<(&str, &str)> = alloc::vec![
        ("Content-Type", "application/json"),
        (auth_header, auth_value.as_str()),
    ];
    if cfg.provider == RemoteProvider::Anthropic {
        headers_vec.push(("anthropic-version", ANTHROPIC_API_VERSION));
    }
    let req = https_client::CloudRequest {
        method: b"POST",
        host: &cfg.host,
        path: &path,
        headers: &headers_vec,
        body: body.as_bytes(),
    };

    logging::log_network(
        0,
        "llm-remote",
        "vision-post",
        &cfg.host,
        logging::LogOutcome::Info,
        &path,
    );

    // Same wall-clock abort plumbing as the text path.
    let deadline_total_ms = HANDSHAKE_TIMEOUT_MS.saturating_add(RESPONSE_TIMEOUT_MS);
    let deadline_at = monotonic_now_ms().map(|now| now.saturating_add(deadline_total_ms));
    https_client::clear_abort_request();

    let result = https_client::https_request_with_limits_and_progress(
        ip,
        &req,
        HANDSHAKE_MAX_POLLS,
        RESPONSE_MAX_POLLS,
        || {
            if let Some(d) = deadline_at {
                if let Some(now) = monotonic_now_ms() {
                    if now >= d {
                        https_client::request_abort();
                    }
                }
            }
        },
    );

    let outcome: Result<usize, &'static str> = match result {
        Ok(resp) if resp.status >= 200 && resp.status < 300 => match cfg.provider {
            RemoteProvider::Anthropic => decode_anthropic_response(&resp.body, out),
            RemoteProvider::Gemini => decode_gemini_response(&resp.body, out),
            _ => decode_response_content(&resp.body, out),
        },
        Ok(resp) => {
            let stage = match resp.status {
                401 | 403 => "http-401/403-auth",
                404 => "http-404-deployment-or-no-vision",
                413 => "http-413-image-too-large",
                429 => "http-429-rate-limited",
                s if s >= 500 => "http-5xx-server",
                _ => "http-non-2xx",
            };
            Err(stage)
        }
        Err(e) => {
            if let https_client::CloudClientError::TcpConnect = e {
                invalidate_dns_ip_cache();
            }
            let alert = https_client::get_and_clear_last_tls_alert();
            Err(map_cloud_error(e, alert))
        }
    };

    audit::AUDIT_LOG.log(audit::AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: audit::AuditAction::DataExport,
        resource: audit_resource_str,
        result: if outcome.is_ok() {
            audit::AuditResult::Success
        } else {
            audit::AuditResult::Failure
        },
        data_hash: prompt_hash,
        prev_entry_hash: [0u8; audit::CHAIN_HASH_BYTES],
    });
    outcome
}

/// Return a safe human-readable summary of the active remote configuration
/// without exposing the API key.
pub fn config_summary() -> Option<String> {
    let cfg = load_config().ok()?;
    Some(format_config_summary(&cfg))
}

/// Invalidate the `is_configured()` cache.  Call after editing the config
/// file at runtime so the next call re-reads from disk.
pub fn refresh_cache() {
    CONFIG_PRESENT_CACHE.store(CONFIG_NOT_READ, Ordering::Release);
    cache_config(None);
    invalidate_dns_ip_cache();
}

/// The config file has not been read since boot or since `refresh_cache`.
const CONFIG_NOT_READ: u8 = 2;
// 0 = absent at the last read, 1 = present
static CONFIG_PRESENT_CACHE: AtomicU8 = AtomicU8::new(CONFIG_NOT_READ);

/// Streaming kill-switch.  Default ON (matches the post-SSE behaviour
/// of every prior commit).  Operator can disable via `llm streaming
/// off` when their Azure deployment / proxy doesn't deliver SSE
/// cleanly — the chat path then routes everything through the
/// buffered variant, same as GPT-5 deployments.
///   0 — disabled (force buffered)
///   1 — enabled  (try SSE first; default)
static STREAMING_ENABLED: AtomicU8 = AtomicU8::new(1);

/// Returns true if streaming is currently allowed.  The streaming
/// entry point checks this before doing any SSE work.
pub fn streaming_enabled() -> bool {
    STREAMING_ENABLED.load(Ordering::Acquire) != 0
}

/// Force streaming on or off.  Used by `llm streaming on|off` CLI.
/// In-memory only; not persisted (the typical use case is short-term
/// triage while diagnosing an Azure / proxy SSE problem).
pub fn set_streaming_enabled(enabled: bool) {
    STREAMING_ENABLED.store(u8::from(enabled), Ordering::Release);
}

// `spin::Mutex` replaces the prior `static mut` + ad-hoc `AtomicBool` spin so
// concurrent readers/writers cannot tear the optional `RemoteConfig` (and its
// `Zeroizing<String>` api_key) — removes UB.  The `Mutex` allocates nothing.
static LAST_GOOD_CONFIG: Mutex<Option<RemoteConfig>> = Mutex::new(None);

// ── DNS IP cache ─────────────────────────────────────────────────────────────
// Caches the last successfully resolved IP for the configured host so
// subsequent infer() calls skip the DNS round-trip.
static DNS_IP_CACHED: Mutex<Option<[u8; 4]>> = Mutex::new(None);

fn cache_dns_ip(ip: [u8; 4]) {
    *DNS_IP_CACHED.lock() = Some(ip);
}

fn cached_dns_ip() -> Option<[u8; 4]> {
    *DNS_IP_CACHED.lock()
}

fn invalidate_dns_ip_cache() {
    *DNS_IP_CACHED.lock() = None;
}

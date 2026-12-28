//! Web search tool — operator-configured, SearXNG-compatible JSON endpoint.
//!
//! No provider or key is baked into the image (2026-09-11): the operator
//! points the tool at a search endpoint at runtime —
//! `web-search configure <https-url> [api-key]` — persisted at
//! [`CONFIG_PATH`] in the same shape as `/etc/agentic/llm-remote.conf`.
//! The endpoint must speak the `SearXNG` JSON API
//! (`GET <base>?q=<terms>&format=json` → `{"results":[{title,url,content}]}`);
//! self-hosted `SearXNG` needs no key, hosted instances take it as a
//! `Authorization: Bearer` header.
//!
//! Security posture:
//! - HTTPS only (TLS 1.3) — deliberately NO plaintext HTTP fallback like
//!   weather's: search queries are operator-typed and can carry sensitive
//!   clinical context, so they never leave the device unencrypted.
//! - `NetPolicy` is default-deny; `configure`/config-load auto-registers the
//!   endpoint host with the allow-list (same usability bootstrap as
//!   `llm_remote::load_config_or_cached` — the signed `NetPolicy` manifest
//!   remains the trust anchor for hardened deployments).
//! - The configured host is validated (`validate_host`) before DNS and the
//!   resolved IP is allow-checked post-DNS by the `https_client/net` layers
//!   (DNS-rebinding defence); the API key is never printed by `status`.
//!
//! Note: on default images the FS key is random per boot, so the config
//! evaporates at reboot (same caveat as the remote-LLM config) — re-run
//! `web-search configure` after boot, or use provisioned-hmac persistence.

use crate::kernel::{dns, fs, https_client, logging, net, net_policy};
use alloc::{format, string::String, vec::Vec};
use core::fmt::Write as _;
use spin::Mutex;

/// On-device config path (`<url>\n<optional api-key>`).
pub const CONFIG_PATH: &str = "/etc/agentic/web-search.conf";

const MAX_URL_LEN: usize = 253;
const MAX_KEY_LEN: usize = 128;
const MAX_QUERY_LEN: usize = 256;
/// Results returned per query (`SearXNG` default page is ~10; the console
/// and the agent context window want the top few, terse).
const MAX_RESULTS: usize = 3;
const MAX_TITLE_LEN: usize = 120;
const MAX_URL_OUT_LEN: usize = 200;
const MAX_SNIPPET_LEN: usize = 280;
/// Cap on the rendered answer text handed back to the console/agent.
const MAX_RENDER_LEN: usize = 1400;
/// Largest answer a search accepts (2026-12-28).  A page of results is about
/// 25 KiB; the client's general cap is 16 MiB.  It also sets how much free
/// memory a search needs on a full heap (`allocator::https_room`).
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

// Poll budgets mirror weather.rs: each idle poll is a cheap net::poll(),
// so a large count bounds total wall time while leaving genuine network
// round-trips plenty of iterations even at QEMU TCG speeds.
const HANDSHAKE_MAX_POLLS: usize = 2_000_000;
const RESPONSE_IDLE_MAX_POLLS: usize = 2_000_000;

struct WebSearchConfig {
    /// Full configured endpoint URL (`https://host[/base-path]`).
    url: String,
    /// Validated hostname, extracted from `url`.
    host: String,
    /// Base path for the search call (`/search` when the URL has none).
    base_path: String,
    api_key: Option<String>,
    /// Optional CONNECT proxy (`host`, `port`) — hides the device IP from
    /// the endpoint; see `https_client`'s proxy notes for the limits.
    proxy: Option<(String, u16)>,
    /// Optional RFC 9849 `ECHConfig` — encrypts the `ClientHello` (real SNI)
    /// for this endpoint; see `kernel::ech`.
    ech: Option<crate::kernel::ech::EchConfig>,
}

static CONFIG_CACHE: Mutex<Option<Option<WebSearchConfig>>> = Mutex::new(None);

// ── Pure helpers (host-test mounted) ─────────────────────────────────────────

/// Conservative hostname validation matching `weather::validate_host` /
/// `https_client::validate_host`: rejects empty, oversize, leading/trailing
/// dot or hyphen, double-dots, and any byte outside `[A-Za-z0-9._-]`.
/// Stops CR/LF/NUL injection into log lines and HTTP request bytes.
pub fn validate_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    for &b in host.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' => {}
            _ => return false,
        }
    }
    if host.starts_with('.') || host.ends_with('.') {
        return false;
    }
    if host.starts_with('-') || host.ends_with('-') {
        return false;
    }
    if host.contains("..") {
        return false;
    }
    true
}

/// Split an endpoint URL into (host, `base_path`).  HTTPS only — plaintext
/// endpoints are rejected outright (see module docs).  The base path
/// defaults to `/search` (the `SearXNG` convention).
pub fn parse_endpoint(url: &str) -> Option<(String, String)> {
    let rest = url.strip_prefix("https://")?;
    if rest.is_empty() {
        return None;
    }
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/search"),
    };
    if !validate_host(host) {
        return None;
    }
    // Base path charset: no whitespace / quotes / CR-LF — it lands raw in
    // the HTTP request line.
    if !path
        .bytes()
        .all(|b| (0x21..=0x7E).contains(&b) && b != b'"' && b != b'\'')
    {
        return None;
    }
    Some((String::from(host), String::from(path)))
}

/// Percent-encode a query for the `q=` parameter: unreserved bytes pass
/// through, everything else becomes %XX (UTF-8 bytes included).
pub fn url_encode(query: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    let mut out = String::with_capacity(query.len() * 2);
    for &b in query.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0xF) as usize] as char);
            }
        }
    }
    out
}

/// Serialise the config file body (`url` + optional `key` line + optional
/// `proxy=host:port` line + optional `ech=<base64>` line).
pub fn render_config(
    url: &str,
    api_key: Option<&str>,
    proxy: Option<(&str, u16)>,
    ech_b64: Option<&str>,
) -> String {
    let mut out = match api_key {
        Some(k) if !k.is_empty() => format!("{url}\n{k}\n"),
        _ => format!("{url}\n"),
    };
    if let Some((phost, pport)) = proxy {
        let _ = writeln!(out, "proxy={phost}:{pport}");
    }
    if let Some(b64) = ech_b64 {
        let _ = writeln!(out, "ech={b64}");
    }
    out
}

/// Parse a `host:port` proxy spec.  IPv4 literals and hostnames only —
/// `validate_host` rejects `:`, so IPv6 is unsupported by construction.
pub fn parse_proxy_spec(spec: &str) -> Option<(String, u16)> {
    let (host, port_str) = spec.rsplit_once(':')?;
    if !validate_host(host) {
        return None;
    }
    if port_str.is_empty() || port_str.len() > 5 {
        return None;
    }
    let mut port: u32 = 0;
    for &b in port_str.as_bytes() {
        if !b.is_ascii_digit() {
            return None;
        }
        port = port * 10 + u32::from(b - b'0');
    }
    if port == 0 || port > 65535 {
        return None;
    }
    Some((String::from(host), port as u16))
}

/// Parse the config file body.  Line 1 is the endpoint URL; subsequent
/// non-empty lines are the API key (first non-`proxy=` line) and optional
/// `proxy=host:port` / `ech=<base64>` lines — prefix-detected so a missing
/// key line cannot swallow them (host test 2026-09-11).  Returns
/// (url, key, proxy, ech).
#[allow(clippy::type_complexity)]
pub fn parse_config(
    body: &str,
) -> Option<(
    String,
    Option<String>,
    Option<(String, u16)>,
    Option<crate::kernel::ech::EchConfig>,
)> {
    let mut lines = body.lines();
    let url = lines.next()?.trim();
    if url.is_empty() || url.len() > MAX_URL_LEN {
        return None;
    }
    let mut key = None;
    let mut proxy = None;
    let mut ech_cfg = None;
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(spec) = line.strip_prefix("proxy=") {
            proxy = parse_proxy_spec(spec);
        } else if let Some(b64) = line.strip_prefix("ech=") {
            ech_cfg = crate::kernel::ech::parse_ech_config_list(b64);
        } else if key.is_none() && line.len() <= MAX_KEY_LEN {
            key = Some(String::from(line));
        }
    }
    Some((String::from(url), key, proxy, ech_cfg))
}

/// The character of the `\uXXXX` escape at `bytes[i]` (a surrogate pair
/// counts as one) and the index after it.  `None` = not a valid escape.
fn unicode_escape(bytes: &[u8], i: usize) -> Option<(char, usize)> {
    let unit = |at: usize| -> Option<u32> {
        let e = bytes.get(at..at + 6)?;
        if !e.starts_with(b"\\u") {
            return None;
        }
        e[2..]
            .iter()
            .try_fold(0u32, |v, &b| Some(v * 16 + char::from(b).to_digit(16)?))
    };
    let hi = unit(i)?;
    if !(0xD800..0xDC00).contains(&hi) {
        return Some((char::from_u32(hi)?, i + 6));
    }
    let lo = unit(i + 6).filter(|lo| (0xDC00..0xE000).contains(lo))?;
    let ch = char::from_u32(0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00))?;
    Some((ch, i + 12))
}

/// Text from the web as ONE safe console line: control characters (an
/// escape sequence could drive the terminal) and no-break spaces become a
/// space, marks that reorder or hide text are dropped.
fn one_line(s: &str) -> String {
    s.chars()
        .filter(|c| {
            !matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2069}' | '\u{FEFF}')
        })
        .map(|c| {
            if c.is_control() || matches!(c, '\u{A0}' | '\u{202F}' | '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// Read a JSON string value starting at the opening quote (`json[i] == '"'`),
/// handling the common escapes.  Returns (value, index past closing quote).
fn read_json_string(json: &str, i: usize) -> Option<(String, usize)> {
    let bytes = json.as_bytes();
    if bytes.get(i) != Some(&b'"') {
        return None;
    }
    let mut out = String::new();
    let mut j = i + 1;
    while j < bytes.len() {
        match bytes[j] {
            b'"' => return Some((out, j + 1)),
            b'\\' if j + 1 < bytes.len() => {
                let esc = bytes[j + 1];
                if esc == b'u' {
                    if let Some((ch, next)) = unicode_escape(bytes, j) {
                        out.push(ch);
                        j = next;
                        continue;
                    }
                }
                let ch = match esc {
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    b'"' => '"',
                    b'\\' => '\\',
                    b'/' => '/',
                    // Anything else (a broken \u included) stays literal.
                    _ => {
                        out.push('\\');
                        esc as char
                    }
                };
                out.push(ch);
                j += 2;
            }
            // Raw control bytes have no place in a snippet; drop them.
            0x00..=0x1F => j += 1,
            b => {
                // Preserve multi-byte UTF-8 by slicing on char boundaries.
                let start = j;
                j += 1;
                while j < bytes.len() && (bytes[j] & 0xC0) == 0x80 {
                    j += 1;
                }
                out.push_str(&json[start..j]);
                let _ = b;
            }
        }
    }
    None
}

/// Extract string field `key` from a flat JSON object slice.  Only string
/// values are supported (every field we read is one).
fn json_string_field(obj: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let mut from = 0usize;
    loop {
        let pos = obj[from..].find(&needle)? + from;
        let after = pos + needle.len();
        let colon = obj[after..].find(':')? + after + 1;
        let rest = obj[colon..].trim_start();
        if !rest.starts_with('"') {
            // "key": null / number — not a string field; keep scanning in
            // case the key repeats (unlikely but cheap).
            from = after;
            continue;
        }
        let start = obj.len() - rest.len();
        return Some(read_json_string(obj, start)?.0);
    }
}

/// Find the `"results"` array region of a `SearXNG` response (string-aware
/// bracket matching).
fn find_results_array(json: &str) -> Option<&str> {
    let key_pos = json.find("\"results\"")?;
    let open = json[key_pos..].find('[')? + key_pos;
    let bytes = json.as_bytes();
    let mut depth = 0i32;
    let mut i = open;
    let mut in_string = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            match b {
                b'\\' => i += 1,
                b'"' => in_string = false,
                _ => {}
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&json[open + 1..i]);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

/// Extract up to `max` (title, url, content) triples from a `SearXNG` JSON
/// response body.  Robust to missing fields (defaults to empty strings) and
/// to non-object array entries (skipped).
pub fn extract_results(json: &str, max: usize) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let Some(array) = find_results_array(json) else {
        return out;
    };
    let bytes = array.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && out.len() < max {
        // Advance to the next top-level '{' outside strings.
        match bytes[i] {
            b'"' => {
                if let Some((_, next)) = read_json_string(array, i) {
                    i = next;
                    continue;
                }
            }
            b'{' => {
                // Brace-match the object (string-aware).
                let mut depth = 0i32;
                let mut j = i;
                let mut in_string = false;
                while j < bytes.len() {
                    let b = bytes[j];
                    if in_string {
                        match b {
                            b'\\' => j += 1,
                            b'"' => in_string = false,
                            _ => {}
                        }
                    } else {
                        match b {
                            b'"' => in_string = true,
                            b'{' => depth += 1,
                            b'}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    j += 1;
                }
                if j >= bytes.len() {
                    break;
                }
                let obj = &array[i..=j];
                let title = json_string_field(obj, "title").unwrap_or_default();
                let url = json_string_field(obj, "url").unwrap_or_default();
                let content = json_string_field(obj, "content").unwrap_or_default();
                if !title.is_empty() || !url.is_empty() {
                    out.push((title, url, content));
                }
                i = j + 1;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

fn truncate_chars(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Render the results as compact numbered text for the console / agent
/// context.  Returns None when there is nothing worth showing.
pub fn render_results(results: &[(String, String, String)]) -> Option<String> {
    if results.is_empty() {
        return None;
    }
    let mut out = String::new();
    for (i, (title, url, content)) in results.iter().enumerate() {
        let _ = write!(
            out,
            "{}. {}\n{}\n",
            i + 1,
            truncate_chars(&one_line(title), MAX_TITLE_LEN),
            truncate_chars(&one_line(url), MAX_URL_OUT_LEN)
        );
        if !content.is_empty() {
            out.push_str(truncate_chars(&one_line(content), MAX_SNIPPET_LEN));
            out.push('\n');
        }
        if i + 1 < results.len() {
            out.push('\n');
        }
        if out.len() >= MAX_RENDER_LEN {
            break;
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

// ── Config load / save ────────────────────────────────────────────────────────

fn cache_config(cfg: Option<WebSearchConfig>) {
    *CONFIG_CACHE.lock() = Some(cfg);
}

/// Test-only reset (host test crate): drop the cached config so a test that
/// configured an endpoint leaves the module unconfigured for the next one.
/// 2026-10-29: fixes the configure_persists/hipaa_mode test-ordering race
/// (both hold PROCESS_TEST_LOCK but the winner order is nondeterministic).
#[cfg(test)]
pub fn test_unconfigure() {
    *CONFIG_CACHE.lock() = None;
}

fn load_config() -> Option<WebSearchConfig> {
    let mut buf = [0u8; 512];
    let n = match fs::read_file_path(CONFIG_PATH, &mut buf) {
        Ok(n) if n > 0 => n,
        _ => return None,
    };
    let body = core::str::from_utf8(&buf[..n]).ok()?;
    let (url, api_key, proxy, ech) = parse_config(body)?;
    let (host, base_path) = parse_endpoint(&url)?;
    Some(WebSearchConfig {
        url,
        host,
        base_path,
        api_key,
        proxy,
        ech,
    })
}

/// Push the ECH half of a config into the shared HTTPS client (set or
/// clear).  Same centralisation rationale as `apply_proxy`.
fn apply_ech(cfg: Option<&crate::kernel::ech::EchConfig>) {
    match cfg {
        Some(c) => https_client::set_ech_config(c.clone()),
        None => https_client::clear_ech_config(),
    }
}

/// Push the proxy half of a config into the shared HTTPS client (set or
/// clear).  Centralised so every config load/configure path applies it
/// identically.
fn apply_proxy(proxy: Option<&(String, u16)>) {
    match proxy {
        Some((h, p)) => {
            let _ = https_client::set_proxy(h, *p);
        }
        None => https_client::clear_proxy(),
    }
}

/// Load the config (file first, cache fallback), auto-registering the host
/// with the `NetPolicy` allow-list — without this a fresh deployment gets
/// `dns-resolve-failed` because `NET_POLICY` is default-deny.  Same bootstrap
/// trade-off as `llm_remote::load_config_or_cached`: allow-list authority is
/// delegated to whoever can write the config file; hardened deployments
/// should install a signed `NetPolicy` manifest instead.  The host is already
/// validated by `parse_endpoint`, so no untrusted bytes reach
/// `add_allow_host`.
fn load_config_or_cached() -> Option<WebSearchConfig> {
    if let Some(cfg) = load_config() {
        let _ = net_policy::NET_POLICY.add_allow_host(&cfg.host);
        apply_proxy(cfg.proxy.as_ref());
        apply_ech(cfg.ech.as_ref());
        cache_config(Some(WebSearchConfig {
            url: cfg.url.clone(),
            host: cfg.host.clone(),
            base_path: cfg.base_path.clone(),
            api_key: cfg.api_key.clone(),
            proxy: cfg.proxy.clone(),
            ech: cfg.ech.clone(),
        }));
        return Some(cfg);
    }
    // Cache read (NOT take): the cache must survive repeated queries when
    // the FS read momentarily fails, mirroring llm_remote's
    // last-known-good preference.
    let guard = CONFIG_CACHE.lock();
    match guard.as_ref() {
        Some(Some(cfg)) => Some(WebSearchConfig {
            url: cfg.url.clone(),
            host: cfg.host.clone(),
            base_path: cfg.base_path.clone(),
            api_key: cfg.api_key.clone(),
            proxy: cfg.proxy.clone(),
            ech: cfg.ech.clone(),
        }),
        _ => None,
    }
}

/// Whether a usable endpoint is configured (cheap, cache-first).
pub fn is_configured() -> bool {
    {
        let guard = CONFIG_CACHE.lock();
        if let Some(c) = guard.as_ref() {
            return c.is_some();
        }
    }
    load_config().is_some()
}

/// Configure (or replace) the search endpoint.  `url` must be
/// `https://host[/base-path]`; `api_key` is optional.  Persists to
/// [`CONFIG_PATH`].
pub fn configure(url: &str, api_key: Option<&str>) -> Result<&'static str, &'static str> {
    if url.len() > MAX_URL_LEN {
        return Err("url-too-long");
    }
    if let Some(k) = api_key {
        if k.len() > MAX_KEY_LEN || k.bytes().any(|b| !(0x21..=0x7E).contains(&b)) {
            return Err("invalid-api-key");
        }
    }
    let (host, base_path) =
        parse_endpoint(url).ok_or("invalid-endpoint (need https://host[/path])")?;
    // Preserve a previously configured proxy/ECH across `configure` rewrites.
    let prev = load_config();
    let proxy = prev.as_ref().and_then(|c| c.proxy.clone());
    let ech = prev.and_then(|c| c.ech);
    let body = render_config(
        url,
        api_key,
        proxy.as_ref().map(|(h, p)| (h.as_str(), *p)),
        ech.as_ref().map(|c| c.source_b64.as_str()),
    );
    if fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_err() {
        return Err("config-write-failed");
    }
    let cfg = WebSearchConfig {
        url: String::from(url),
        host,
        base_path,
        api_key: api_key.filter(|k| !k.is_empty()).map(String::from),
        proxy,
        ech,
    };
    let _ = net_policy::NET_POLICY.add_allow_host(&cfg.host);
    apply_proxy(cfg.proxy.as_ref());
    apply_ech(cfg.ech.as_ref());
    cache_config(Some(cfg));
    logging::log_system(
        0,
        "web-search-configure",
        logging::LogOutcome::Success,
        "endpoint set",
    );
    Ok("configured")
}

/// Set/replace the CONNECT proxy (`host:port`), persisted as config line 3.
/// Requires a configured endpoint first (the proxy rides the same file).
pub fn set_proxy(spec: &str) -> Result<&'static str, &'static str> {
    let proxy = parse_proxy_spec(spec).ok_or("invalid-proxy (need host:port)")?;
    let mut cfg = load_config().ok_or("not-configured")?;
    cfg.proxy = Some(proxy);
    let body = render_config(
        &cfg.url,
        cfg.api_key.as_deref(),
        cfg.proxy.as_ref().map(|(h, p)| (h.as_str(), *p)),
        cfg.ech.as_ref().map(|c| c.source_b64.as_str()),
    );
    if fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_err() {
        return Err("config-write-failed");
    }
    apply_proxy(cfg.proxy.as_ref());
    cache_config(Some(cfg));
    logging::log_system(
        0,
        "web-search-proxy",
        logging::LogOutcome::Success,
        "proxy set",
    );
    Ok("proxy-set")
}

/// Set/replace the RFC 9849 ECH config (base64 `ECHConfigList`, e.g. from
/// `openssl ech`), persisted as config line 4.  Requires a configured
/// endpoint first.
pub fn set_ech_config(b64: &str) -> Result<&'static str, &'static str> {
    let ech = crate::kernel::ech::parse_ech_config_list(b64)
        .ok_or("invalid-ech-config (need RFC 9849 ECHConfigList, X25519/AES-128-GCM)")?;
    let mut cfg = load_config().ok_or("not-configured")?;
    cfg.ech = Some(ech);
    let body = render_config(
        &cfg.url,
        cfg.api_key.as_deref(),
        cfg.proxy.as_ref().map(|(h, p)| (h.as_str(), *p)),
        cfg.ech.as_ref().map(|c| c.source_b64.as_str()),
    );
    if fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_err() {
        return Err("config-write-failed");
    }
    apply_ech(cfg.ech.as_ref());
    cache_config(Some(cfg));
    logging::log_system(
        0,
        "web-search-ech",
        logging::LogOutcome::Success,
        "ech config set",
    );
    Ok("ech-config-set")
}

/// Disable ECH (plaintext SNI again, GREASE-ECH fingerprint only), persisted.
pub fn clear_ech_config() -> Result<&'static str, &'static str> {
    let mut cfg = load_config().ok_or("not-configured")?;
    cfg.ech = None;
    let body = render_config(
        &cfg.url,
        cfg.api_key.as_deref(),
        cfg.proxy.as_ref().map(|(h, p)| (h.as_str(), *p)),
        None,
    );
    if fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_err() {
        return Err("config-write-failed");
    }
    apply_ech(None);
    cache_config(Some(cfg));
    logging::log_system(
        0,
        "web-search-ech",
        logging::LogOutcome::Success,
        "ech config cleared",
    );
    Ok("ech-config-cleared")
}

/// Disable the CONNECT proxy (direct connections again), persisted.
pub fn clear_proxy() -> Result<&'static str, &'static str> {
    let mut cfg = load_config().ok_or("not-configured")?;
    cfg.proxy = None;
    let body = render_config(
        &cfg.url,
        cfg.api_key.as_deref(),
        None,
        cfg.ech.as_ref().map(|c| c.source_b64.as_str()),
    );
    if fs::upsert_file_path(CONFIG_PATH, body.as_bytes()).is_err() {
        return Err("config-write-failed");
    }
    apply_proxy(None);
    cache_config(Some(cfg));
    logging::log_system(
        0,
        "web-search-proxy",
        logging::LogOutcome::Success,
        "proxy cleared",
    );
    Ok("proxy-cleared")
}

/// One-line status for the console.  NEVER prints the API key.
pub fn status_line() -> String {
    match load_config_or_cached() {
        Some(cfg) => format!(
            "web-search: configured endpoint={} key={} proxy={} ech={}",
            cfg.url,
            if cfg.api_key.is_some() {
                "set"
            } else {
                "unset"
            },
            match cfg.proxy.as_ref() {
                Some((h, p)) => format!("{h}:{p}"),
                None => String::from("off"),
            },
            match cfg.ech.as_ref() {
                Some(c) => format!("on(public_name={},id={})", c.public_name, c.config_id),
                None => String::from("off"),
            }
        ),
        None => String::from(
            "web-search: not configured — use: web-search configure <https-url> [api-key]",
        ),
    }
}

// ── Query path ────────────────────────────────────────────────────────────────

/// RFC 0003 D1 (medical-device posture): in HIPAA mode the search
/// endpoint MUST carry a leaf-cert pin.  Without a CA bundle the pin IS
/// server identity; an unpinned endpoint is an unauthenticated
/// PHI-adjacent channel.  Checked before any network activity so the
/// denial is early, explicit, and audited (`DlpBlock` — mirrors the
/// weather HIPAA gate, which is the precedent for blocking
/// re-identification-vector features outright).
fn hipaa_strict_blocks_web_search(host: &str) -> bool {
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if !cfg.hipaa_mode {
        return false;
    }
    if crate::kernel::server_pin::SERVER_PIN_REGISTRY.has_pin_for_host(host) {
        return false;
    }
    crate::kernel::audit::audit_log(
        0,
        crate::kernel::audit::AuditAction::DlpBlock,
        "web_search_blocked_hipaa_unpinned",
        crate::kernel::audit::AuditResult::Denied,
        0,
    );
    true
}

/// Blend-in headers (hide agent behavior, 2026-09-11): a bare `Host`-only
/// request with no User-Agent is a screaming bot fingerprint at the HTTP
/// layer — and public `SearXNG` instances often 403 UA-less clients outright.
/// Send an ordinary desktop-browser UA + Accept headers so a search is
/// indistinguishable from a human browser request to the endpoint.
const BLEND_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

/// Timing jitter (hide agent behavior): automated queries fired at
/// machine-instant, machine-regular timing are a behavioral fingerprint
/// even when content (TLS) and IP (proxy) are hidden.  Delay every search
/// by a random 250–1500 ms; the spin is cooperative (console + network stay
/// responsive).  Honest limit: this decorrelates single requests — it does
/// not make scheduled workflow traffic invisible to a determined observer,
/// and the kernel's TLS `ClientHello` remains fingerprintable (JA3-class).
fn behavior_jitter() {
    let mut b = [0u8; 2];
    crate::kernel::rng::getrandom(&mut b);
    let ms = 250 + u64::from(u16::from_be_bytes(b) % 1250);
    let freq = crate::arch::aarch64::counter_frequency_hz();
    let deadline =
        crate::arch::aarch64::counter_value().saturating_add(ms.saturating_mul(freq) / 1_000);
    while crate::arch::aarch64::counter_value() < deadline {
        crate::kernel::cli::poll();
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        core::hint::spin_loop();
    }
}

/// What the console prints for a failed request.  No catch-all arm: until
/// 2026-12-28 one called every other error `connect-failed`, which on the
/// board hid a refusal for memory behind a network fault.
pub fn error_label(e: https_client::CloudClientError) -> &'static str {
    use https_client::CloudClientError as E;
    match e {
        E::TcpConnect => "tcp-connect-failed",
        E::ProxyConnect => "proxy-connect-failed",
        E::EchRejected => "ech-rejected",
        E::TlsRequired => "tls-handshake-failed",
        E::PolicyDenied => "policy-denied",
        E::NoNetwork => "network-down",
        E::HttpError(_) => "http-error",
        E::Aborted => "aborted",
        E::Oom => "out-of-memory",
        E::BufferOverflow => "response-too-large",
        E::ParseError => "response-malformed",
        E::Truncated => "response-cut-short",
        E::Internal => "internal-error",
    }
}

/// Run a web search and return the rendered top results.  On failure the
/// `Err` is a static reason tag the console can print verbatim (2026-09-11:
/// the original `Option` API collapsed DNS, policy, TLS, HTTP, and parse
/// failures into one "no results" line, which made field diagnosis
/// impossible — keep the stages distinct).
pub fn search(query: &str) -> Result<String, &'static str> {
    let query = query.trim();
    if query.is_empty() || query.len() > MAX_QUERY_LEN {
        return Err("bad-query");
    }
    let cfg = load_config_or_cached().ok_or("not-configured")?;
    // RFC 0003 D1: HIPAA mode requires a pinned endpoint — checked before
    // the network/policy environment checks so the denial is never masked
    // by a down link (and always audited).
    if hipaa_strict_blocks_web_search(&cfg.host) {
        return Err("hipaa-pin-required");
    }
    if !net::is_up() {
        logging::log_system(
            0,
            "web-search",
            logging::LogOutcome::Failure,
            "network not ready",
        );
        return Err("network-down");
    }
    if !net_policy::NET_POLICY.is_allowed(&cfg.host) {
        logging::log_system(
            0,
            "web-search",
            logging::LogOutcome::Failure,
            "net-policy deny",
        );
        return Err("policy-deny");
    }

    let sep = if cfg.base_path.contains('?') {
        '&'
    } else {
        '?'
    };
    let path = format!(
        "{}{}q={}&format=json",
        cfg.base_path,
        sep,
        url_encode(query)
    );

    // Decorrelate request timing before anything leaves the device (DNS
    // included) — see behavior_jitter docs.
    behavior_jitter();

    // With a CONNECT proxy active, the DEVICE never connects to the
    // endpoint — the proxy resolves and dials it.  Skip the local DNS
    // lookup (slirp DNS flakiness then can't break proxied searches) and
    // pass a placeholder dst_ip; https_client skips the IP backstop when
    // proxied (see there).
    let ip = if https_client::proxy_status().is_some() {
        [0, 0, 0, 0]
    } else {
        let ip = dns::resolve(&cfg.host).ok_or("dns-failed")?;
        // Operator-configured endpoint: allow its resolved IP as a /32 CIDR
        // entry so LAN/self-hosted endpoints pass the anti-rebinding guard
        // (2026-09-11: without this, a self-hosted SearXNG on RFC1918
        // space — the deployment we RECOMMEND — was unreachable).
        // Rebinding safety is preserved by the TLS leaf pin: a rebound IP
        // must still present the pinned certificate or fail closed.
        let cidr = format!("{}.{}.{}.{}/32", ip[0], ip[1], ip[2], ip[3]);
        let _ = net_policy::NET_POLICY.add_allow_cidr(&cidr);
        ip
    };
    let auth;
    let mut hdrs: Vec<(&str, &str)> = alloc::vec![
        ("User-Agent", BLEND_USER_AGENT),
        ("Accept", "application/json, text/html;q=0.9"),
        ("Accept-Language", "en-US,en;q=0.9"),
    ];
    if let Some(key) = cfg.api_key.as_deref() {
        auth = format!("Bearer {key}");
        hdrs.push(("Authorization", auth.as_str()));
    }
    let headers: &[(&str, &str)] = &hdrs;
    let req = https_client::CloudRequest {
        method: b"GET",
        host: &cfg.host,
        path: &path,
        headers,
        body: &[],
    };
    // A cap of its own means TCP only: the HTTP/3 path does not honour it.
    let resp = https_client::https_request_with_options(
        ip,
        &req,
        https_client::ConnectOptions::DEFAULT.with_max_response(MAX_RESPONSE_BYTES),
        HANDSHAKE_MAX_POLLS,
        RESPONSE_IDLE_MAX_POLLS,
    )
    .map_err(error_label)?;
    if resp.status != 200 {
        logging::log_system(0, "web-search", logging::LogOutcome::Failure, "http status");
        return Err("http-status-not-200");
    }
    let body = core::str::from_utf8(&resp.body).map_err(|_| "response-not-utf8")?;
    let rendered = render_results(&extract_results(body, MAX_RESULTS));
    logging::log_system(
        0,
        "web-search",
        if rendered.is_some() {
            logging::LogOutcome::Success
        } else {
            logging::LogOutcome::Failure
        },
        "query complete",
    );
    rendered.ok_or("no-results-in-response")
}

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::{dns, https_client, logging, net};
use alloc::{format, string::String, vec::Vec};
/// Weather service module - Open-Meteo integration
///
/// Open-source weather API that:
/// - Requires NO API key (free for personal/research use)
/// - Provides world-wide weather data via HTTP
/// - Is maintained by ACRIS (Swiss non-profit)
/// - Uses NOAA, DWD, and other public weather models
/// - Licensed under Creative Commons (attribution required)
///
/// Reference: `https://open-meteo.com`
///
/// Supported features:
/// - Current weather conditions (temp, humidity, precipitation)
/// - Location lookup (geocoding)
/// - Automatic timezone detection
/// - No rate limiting for reasonable use
use core::fmt::Write as _;
use spin::Mutex;

/// Open-Meteo API endpoint (no TLS required, HTTP only)
const WEATHER_HOST: &str = "api.open-meteo.com";
const WEATHER_GEOCODE_HOST: &str = "geocoding-api.open-meteo.com";
const WEATHER_HTTP_PORT: u16 = 80;
// Each poll iteration in https_request_with_limits calls net::poll() which
// is very cheap when no packet is pending. At QEMU TCG speeds, 1 million
// idle polls is still only ~100-500 ms of wall time, but gives genuine
// network round-trips (50-300 ms each) plenty of iterations to complete.
const WEATHER_HANDSHAKE_MAX_POLLS: usize = 2_000_000;
const WEATHER_RESPONSE_IDLE_MAX_POLLS: usize = 2_000_000;
const WEATHER_COOP_INPUT_POLL_INTERVAL: usize = 32;
const GEOCODE_CACHE_MAX_QUERY_LEN: usize = 96;

/// Wall-clock cap on the HTTP fallback response phase.  The poll-count gate
/// can stretch arbitrarily under TCG load, so we double-gate with the
/// architectural counter.  Kept short — Open-Meteo replies in <1 s on a
/// real link.
const WEATHER_RESPONSE_TIMEOUT_MS: u64 = 15_000;

/// Hard cap on accumulated HTTP response bytes (32 KiB is plenty for a
/// JSON forecast/geocode payload).  Prevents a hostile / runaway server
/// from streaming gigabytes into the kernel heap.
const MAX_WEATHER_RESPONSE: usize = 32 * 1024;

#[derive(Copy, Clone)]
struct GeocodeCacheEntry {
    valid: bool,
    len: usize,
    query: [u8; GEOCODE_CACHE_MAX_QUERY_LEN],
    lat: f32,
    lon: f32,
}

impl GeocodeCacheEntry {
    const fn empty() -> Self {
        Self {
            valid: false,
            len: 0,
            query: [0; GEOCODE_CACHE_MAX_QUERY_LEN],
            lat: 0.0,
            lon: 0.0,
        }
    }
}

/// `Mutex`-guarded geocode cache.  Multi-core / re-entrant access via the
/// previous `static mut` was UB; the spinlock serialises every reader and
/// writer.  Contention is negligible — the critical section is a 96-byte
/// memcmp and a 96-byte memcpy.
static GEOCODE_CACHE: Mutex<GeocodeCacheEntry> = Mutex::new(GeocodeCacheEntry::empty());

/// Conservative hostname validation matching `https_client::validate_host`.
/// Rejects empty, oversize, leading/trailing dot or hyphen, double-dots,
/// and any byte outside `[A-Za-z0-9._-]`.  Stops CR/LF/NUL injection into
/// log lines and HTTP request bytes.
fn validate_host(host: &str) -> bool {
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

/// Refuse plaintext geolocation lookups in HIPAA strict mode and emit an
/// `AccessDenied` audit row.  Weather data is not direct PHI but reveals
/// device location, which is a re-identification vector under §164.514(b).
fn hipaa_strict_blocks_weather() -> bool {
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if cfg.hipaa_mode {
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id: u32::MAX,
            action: AuditAction::DlpBlock,
            resource: "weather_blocked_hipaa",
            result: AuditResult::Denied,
            data_hash: 0,
            prev_entry_hash: [0u8; 32],
        });
        return true;
    }
    false
}

/// Run host + `net_policy` gating before any DNS / TCP activity.  Returns
/// `false` if the destination is not allowed (caller must bail).
fn host_allowed(host: &str) -> bool {
    if !validate_host(host) {
        return false;
    }
    if !crate::kernel::net_policy::NET_POLICY.is_allowed(host) {
        return false;
    }
    true
}

/// Append a `weather_fetch` row to the audit log.  Success or failure is
/// recorded so an external HIPAA reviewer can correlate weather lookups
/// with reachable IPs without ever capturing PHI.
fn audit_weather_fetch(success: bool) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id: u32::MAX,
        action: AuditAction::DataExport,
        resource: "weather_fetch",
        result: if success {
            AuditResult::Success
        } else {
            AuditResult::Failure
        },
        data_hash: 0,
        prev_entry_hash: [0u8; 32],
    });
}

/// Minimal weather data structure
#[derive(Clone)]
pub struct WeatherData {
    pub location: String,
    pub temp_c: f32,
    pub humidity: u32,
    pub weather_code: u16,
    pub wind_speed: f32,
    pub timezone: String,
}

impl WeatherData {
    fn weather_description(code: u16) -> &'static str {
        match code {
            0 => "Clear sky",
            1 | 2 => "Mostly clear",
            3 => "Partly cloudy",
            45 | 48 => "Foggy",
            51 | 53 | 55 => "Light drizzle",
            61 | 63 | 65 => "Rain",
            71 | 73 | 75 => "Snow",
            77 => "Snow grains",
            80..=82 => "Rain showers",
            85 | 86 => "Snow showers",
            95 | 96 | 99 => "Thunderstorm",
            _ => "Unknown",
        }
    }

    pub fn description(&self) -> &'static str {
        Self::weather_description(self.weather_code)
    }
}

impl core::fmt::Display for WeatherData {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{}: {}°C, Humidity: {}%, Wind: {} m/s, {}",
            self.location,
            self.temp_c as i32,
            self.humidity,
            self.wind_speed as i32,
            self.description()
        )
    }
}

/// Query weather for a location by name
/// Format: "latitude,longitude" or "City Name" (uses geocoding)
pub fn get_weather(location: &str) -> Option<WeatherData> {
    if !net::is_up() {
        logging::log_system(
            0,
            "weather-api",
            logging::LogOutcome::Failure,
            "network not ready",
        );
        return None;
    }

    // HIPAA strict refuses plaintext geolocation calls — weather isn't
    // direct PHI but reveals device location → re-identification vector.
    if hipaa_strict_blocks_weather() {
        return None;
    }

    // Validate host + net_policy before any DNS lookup.  `is_ip_allowed`
    // is enforced post-DNS by the https_client and net layers.
    if !host_allowed(WEATHER_HOST) {
        audit_weather_fetch(false);
        return None;
    }

    // Parse location: either "lat,lon" or geocode from name
    let (lat, lon) = if let Some(comma_pos) = location.find(',') {
        // Direct coordinates
        let lat_str = &location[..comma_pos];
        let lon_str = &location[comma_pos + 1..];

        let Some(lat) = parse_float(lat_str) else {
            audit_weather_fetch(false);
            return None;
        };
        let Some(lon) = parse_float(lon_str) else {
            audit_weather_fetch(false);
            return None;
        };
        (lat, lon)
    } else {
        // For background jobs, skip geocoding (too slow) and use a default
        if location == "default" {
            (40.7128, -74.0060) // NYC as default
        } else if let Some(v) = geocode(location) {
            v
        } else {
            audit_weather_fetch(false);
            return None;
        }
    };

    // Build Open-Meteo API request
    let path = format!(
        "/v1/forecast?latitude={lat:.4}&longitude={lon:.4}&current=temperature_2m,relative_humidity_2m,weather_code,wind_speed_10m&timezone=auto"
    );

    // Resolve hostname
    let Some(ip_bytes) = dns::resolve(WEATHER_HOST) else {
        audit_weather_fetch(false);
        return None;
    };

    // Make HTTPS request
    let req = https_client::CloudRequest {
        method: b"GET",
        host: WEATHER_HOST,
        path: &path,
        headers: &[],
        body: &[],
    };

    if let Ok(resp) = https_client::https_request_with_limits(
        ip_bytes,
        &req,
        WEATHER_HANDSHAKE_MAX_POLLS,
        WEATHER_RESPONSE_IDLE_MAX_POLLS,
    ) {
        let parsed = parse_weather_response(&resp.body, location);
        audit_weather_fetch(parsed.is_some());
        return parsed;
    }

    // Open-Meteo supports plain HTTP. In constrained QEMU environments where
    // TLS 1.3 handshakes are flaky/slow, fall back to HTTP so weather remains
    // functional instead of timing out.  HIPAA mode already rejected this
    // call above; we double-check defensively in case configuration flipped.
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if !cfg.hipaa_mode {
        if let Some(body) = http_get_with_limits(
            ip_bytes,
            WEATHER_HOST,
            &path,
            WEATHER_RESPONSE_IDLE_MAX_POLLS,
        ) {
            let parsed = parse_weather_response(&body, location);
            audit_weather_fetch(parsed.is_some());
            return parsed;
        }
    }

    logging::log_system(
        0,
        "weather-api",
        logging::LogOutcome::Failure,
        "failed to fetch weather data",
    );
    audit_weather_fetch(false);
    None
}

/// Simple JSON parser for Open-Meteo response
fn parse_weather_response(body: &[u8], location: &str) -> Option<WeatherData> {
    let body_str = core::str::from_utf8(body).ok()?;

    // Parse current weather section
    let current_section = extract_json_object(body_str, "current")?;

    let temp = extract_json_number(current_section, "temperature_2m")?;
    let humidity = extract_json_number(current_section, "relative_humidity_2m")? as u32;
    let weather_code = extract_json_number(current_section, "weather_code")? as u16;
    let wind_speed = extract_json_number(current_section, "wind_speed_10m")?;

    // Parse timezone from root
    let timezone = extract_json_string(body_str, "timezone")
        .unwrap_or_else(|| alloc::string::String::from("UTC"));

    Some(WeatherData {
        location: alloc::string::String::from(location),
        temp_c: temp,
        humidity,
        weather_code,
        wind_speed,
        timezone,
    })
}

/// Geocode a location name to coordinates
fn geocode(location: &str) -> Option<(f32, f32)> {
    let queries = geocode_query_candidates(location);

    for query in queries {
        if let Some(coords) = geocode_cache_lookup(&query) {
            return Some(coords);
        }
        if let Some(coords) = geocode_single_query(&query) {
            geocode_cache_store(&query, coords.0, coords.1);
            return Some(coords);
        }
    }

    None
}

fn geocode_single_query(location: &str) -> Option<(f32, f32)> {
    // HIPAA strict already blocked the caller, but `geocode()` is reachable
    // from internal paths so re-check here to be defence-in-depth.
    if hipaa_strict_blocks_weather() {
        return None;
    }
    if !host_allowed(WEATHER_GEOCODE_HOST) {
        return None;
    }

    // Build geocoding request. Ask for a few candidates to improve matching
    // for broader phrases like "city state".
    let path = format!(
        "/v1/search?name={}&count=3&language=en&format=json",
        url_encode(location)
    );

    let ip_bytes = dns::resolve(WEATHER_GEOCODE_HOST)?;

    let req = https_client::CloudRequest {
        method: b"GET",
        host: WEATHER_GEOCODE_HOST,
        path: &path,
        headers: &[],
        body: &[],
    };

    if let Ok(resp) = https_client::https_request_with_limits(
        ip_bytes,
        &req,
        WEATHER_HANDSHAKE_MAX_POLLS,
        WEATHER_RESPONSE_IDLE_MAX_POLLS,
    ) {
        let body_str = core::str::from_utf8(&resp.body).ok()?;
        if let Some(results) = extract_json_array(body_str, "results") {
            let first_result = extract_json_object(results, "")?;
            let lat = extract_json_number(first_result, "latitude")?;
            let lon = extract_json_number(first_result, "longitude")?;
            return Some((lat, lon));
        }
    }

    // Plaintext fallback only allowed outside HIPAA strict mode.
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if cfg.hipaa_mode {
        return None;
    }
    let body = http_get_with_limits(
        ip_bytes,
        WEATHER_GEOCODE_HOST,
        &path,
        WEATHER_RESPONSE_IDLE_MAX_POLLS,
    )?;
    let body_str = core::str::from_utf8(&body).ok()?;
    if let Some(results) = extract_json_array(body_str, "results") {
        let first_result = extract_json_object(results, "")?;
        let lat = extract_json_number(first_result, "latitude")?;
        let lon = extract_json_number(first_result, "longitude")?;
        return Some((lat, lon));
    }
    None
}

fn geocode_query_candidates(location: &str) -> Vec<String> {
    let mut candidates = Vec::new();
    let normalized = normalize_location_query(location);
    if normalized.is_empty() {
        return candidates;
    }

    push_unique_candidate(&mut candidates, &normalized);

    // Try replacing commas with spaces for user-entered variants like
    // "Palo Alto, California".
    if normalized.as_bytes().contains(&b',') {
        let comma_as_space = normalize_location_query(&normalized.replace(',', " "));
        push_unique_candidate(&mut candidates, &comma_as_space);
    }

    let parts: Vec<&str> = normalized.split(' ').filter(|p| !p.is_empty()).collect();
    if parts.len() >= 2 {
        // Common successful fallback for broad requests: city + first qualifier.
        push_unique_candidate(&mut candidates, &format!("{} {}", parts[0], parts[1]));
    }
    if parts.len() >= 3 {
        push_unique_candidate(
            &mut candidates,
            &format!("{} {} {}", parts[0], parts[1], parts[2]),
        );
    }

    candidates
}

fn normalize_location_query(location: &str) -> String {
    location.split_whitespace().collect::<Vec<&str>>().join(" ")
}

fn push_unique_candidate(candidates: &mut Vec<String>, candidate: &str) {
    if candidate.is_empty() {
        return;
    }
    if candidates.iter().any(|existing| existing == candidate) {
        return;
    }
    candidates.push(String::from(candidate));
}

fn geocode_cache_lookup(query: &str) -> Option<(f32, f32)> {
    let bytes = query.as_bytes();
    if bytes.is_empty() || bytes.len() > GEOCODE_CACHE_MAX_QUERY_LEN {
        return None;
    }
    let cache = GEOCODE_CACHE.lock();
    if !cache.valid || cache.len != bytes.len() {
        return None;
    }
    if cache.query[..cache.len] == bytes[..] {
        Some((cache.lat, cache.lon))
    } else {
        None
    }
}

fn geocode_cache_store(query: &str, lat: f32, lon: f32) {
    let bytes = query.as_bytes();
    if bytes.is_empty() || bytes.len() > GEOCODE_CACHE_MAX_QUERY_LEN {
        return;
    }

    let mut cache = GEOCODE_CACHE.lock();
    // Reset the buffer so a shorter follow-up query can't read trailing
    // bytes from a previous longer entry.
    cache.query = [0; GEOCODE_CACHE_MAX_QUERY_LEN];
    cache.query[..bytes.len()].copy_from_slice(bytes);
    cache.len = bytes.len();
    cache.lat = lat;
    cache.lon = lon;
    cache.valid = true;
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn parse_http_status(raw: &[u8]) -> Option<u16> {
    if raw.len() < 12 || !raw.starts_with(b"HTTP/1.1 ") {
        return None;
    }
    let code = &raw[9..12];
    if !(code[0].is_ascii_digit() && code[1].is_ascii_digit() && code[2].is_ascii_digit()) {
        return None;
    }
    Some(
        u16::from(code[0] - b'0') * 100
            + u16::from(code[1] - b'0') * 10
            + u16::from(code[2] - b'0'),
    )
}

fn http_get_with_limits(
    dst_ip: [u8; 4],
    host: &str,
    path: &str,
    response_idle_max_polls: usize,
) -> Option<Vec<u8>> {
    if !net::is_up() {
        return None;
    }

    // Defence-in-depth: validate `host` again — caller may pass a literal,
    // but CR/LF/NUL injection into the request line MUST be impossible.
    if !validate_host(host) {
        return None;
    }

    let slot = net::tcp_connect_blocking(dst_ip, WEATHER_HTTP_PORT)?;
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\nUser-Agent: nexusai-weather/1.0\r\nAccept: application/json\r\nConnection: close\r\n\r\n",
    );
    if net::client_send_all(slot, req.as_bytes(), net::CLIENT_SEND_TIMEOUT_MS).is_err() {
        net::client_close(slot);
        return None;
    }

    // Wall-clock deadline (independent of poll counts).  Counter frequency
    // of 0 → fall back to idle-poll cap exclusively.
    let counter_freq = crate::arch::aarch64::counter_frequency_hz();
    let now_ticks = crate::kernel::metrics::uptime_ticks();
    let deadline = if counter_freq == 0 {
        0
    } else {
        let extra = WEATHER_RESPONSE_TIMEOUT_MS.saturating_mul(counter_freq) / 1_000;
        now_ticks.saturating_add(extra)
    };
    let deadline_expired = |d: u64| -> bool {
        if d == 0 {
            false
        } else {
            crate::kernel::metrics::uptime_ticks() >= d
        }
    };

    let mut raw: Vec<u8> = Vec::new();
    let mut idle = 0usize;
    loop {
        if idle.is_multiple_of(WEATHER_COOP_INPUT_POLL_INTERVAL) {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
            crate::kernel::cli::poll();
        }
        // Pump, don't drain (2026-09-29, SVC / core-kernel-v02): net::poll is the single RX owner; the pump also services the listeners (rate-limited) and is a no-op off core 0.
        crate::kernel::svc::service_pump(crate::kernel::svc::PumpOrigin::ClientWait);
        let incoming = net::client_drain(slot);
        if incoming.is_empty() {
            idle += 1;
        } else {
            idle = 0;
            // Hard cap on accumulated bytes — a runaway server otherwise
            // streams gigabytes into the heap before the deadline fires.
            if raw.len().saturating_add(incoming.len()) > MAX_WEATHER_RESPONSE {
                net::client_close(slot);
                return None;
            }
            // Surface allocator failure as `None` rather than panicking
            // inside `extend_from_slice` on an OOM kernel.
            if raw.try_reserve_exact(incoming.len()).is_err() {
                net::client_close(slot);
                return None;
            }
            raw.extend_from_slice(&incoming);
        }

        if idle > response_idle_max_polls || deadline_expired(deadline) {
            break;
        }
    }
    net::client_close(slot);

    let header_end = find_subsequence(&raw, b"\r\n\r\n")?;
    let status = parse_http_status(&raw)?;
    if status / 100 != 2 {
        return None;
    }
    let body = &raw[header_end + 4..];
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(body.len()).ok()?;
    out.extend_from_slice(body);
    Some(out)
}

// ── JSON parsing helpers (minimal, no external dependency) ──────────────

/// Locate the byte index of `"<key>":` in `json` such that the match is the
/// start of an object key — i.e. preceded by `{`, `,`, or whitespace, never
/// embedded inside another string value.  Returns the byte index of the
/// quote that begins the key.  Sliding-window search; matches the boundary
/// guard added to `fhir.rs` for the same reason.
fn find_json_key(json: &str, search: &str) -> Option<usize> {
    let bytes = json.as_bytes();
    let needle = search.as_bytes();
    if needle.is_empty() || bytes.len() < needle.len() {
        return None;
    }
    let mut start = 0usize;
    while start + needle.len() <= bytes.len() {
        match bytes[start..]
            .windows(needle.len())
            .position(|w| w == needle)
        {
            None => return None,
            Some(rel) => {
                let pos = start + rel;
                if pos == 0 {
                    return Some(pos);
                }
                let prev = bytes[pos - 1];
                if prev == b'{' || prev == b',' || prev.is_ascii_whitespace() {
                    return Some(pos);
                }
                start = pos + 1;
            }
        }
    }
    None
}

fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let search = format!("\"{key}\":");
    let pos = find_json_key(json, &search)?;
    let after = &json[pos + search.len()..];

    // Skip whitespace
    let after = after.trim_start();

    if !after.starts_with('"') {
        return None;
    }

    // Find closing quote (simple, no escape handling)
    let start = 1;
    let end = after[1..].find('"')?;
    Some(after[start..start + end].into())
}

fn extract_json_number(json: &str, key: &str) -> Option<f32> {
    let search = format!("\"{key}\":");
    let pos = find_json_key(json, &search)?;
    let after = &json[pos + search.len()..];

    // Skip whitespace
    let after = after.trim_start();

    // Parse number — only honor a leading sign at position 0.
    let mut num_str = String::new();
    for (i, c) in after.chars().enumerate() {
        if c.is_ascii_digit() || c == '.' || (i == 0 && (c == '-' || c == '+')) {
            num_str.push(c);
        } else {
            break;
        }
    }

    parse_float(&num_str)
}

// 2026-10-29 (IEC 62304 §5.5.2): keep the `start..i + 1` slice form —
// the inclusive-range rewrite re-exposes the pre-existing char-index use
// to -D clippy::correctness (char_indices_as_byte_indices).
#[allow(clippy::range_plus_one)]
fn extract_json_object<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    if key.is_empty() {
        // Return entire object starting from first {
        let start = json.find('{')?;
        let mut depth = 0;
        for (i, c) in json[start..].chars().enumerate() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(&json[start..=start + i]);
                    }
                }
                _ => {}
            }
        }
        return None;
    }

    let search = format!("\"{key}\":");
    let pos = find_json_key(json, &search)?;
    let after = &json[pos + search.len()..];

    let after = after.trim_start();

    if !after.starts_with('{') {
        return None;
    }

    let mut depth = 0;
    let start = 0;
    for (i, c) in after.chars().enumerate() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&after[start..i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

// 2026-10-29 (IEC 62304 §5.5.2): same char-index constraint as
// extract_json_object above.
#[allow(clippy::range_plus_one)]
fn extract_json_array<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let search = format!("\"{key}\":");
    let pos = find_json_key(json, &search)?;
    let after = &json[pos + search.len()..];

    let after = after.trim_start();

    if !after.starts_with('[') {
        return None;
    }

    let mut depth = 0;
    let start = 0;
    for (i, c) in after.chars().enumerate() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&after[start..i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_float(s: &str) -> Option<f32> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return None;
    }

    // Only honor an optional sign at position 0.  Without this, inputs like
    // "5-3" parsed as -3 because the previous loop flipped `negative` on
    // every `-` it saw.
    let mut chars = trimmed.chars().peekable();
    let negative = match chars.peek() {
        Some(&'-') => {
            chars.next();
            true
        }
        Some(&'+') => {
            chars.next();
            false
        }
        _ => false,
    };

    let mut result = 0.0f32;
    let mut seen_dot = false;
    let mut decimal_places = 0.0f32;
    let mut any_digit = false;

    for c in chars {
        match c {
            '.' => {
                if seen_dot {
                    return None;
                }
                seen_dot = true;
                decimal_places = 1.0;
            }
            '0'..='9' => {
                any_digit = true;
                if seen_dot {
                    decimal_places *= 0.1;
                    result += (c as u32 - '0' as u32) as f32 * decimal_places;
                } else {
                    result = result * 10.0 + (c as u32 - '0' as u32) as f32;
                }
            }
            _ => return None,
        }
    }

    if !any_digit {
        return None;
    }

    if negative {
        result = -result;
    }

    Some(result)
}

fn url_encode(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' | '~' => {
                result.push(c);
            }
            ' ' => {
                result.push_str("%20");
            }
            _ => {
                // Format multi-byte characters as URL-encoded bytes
                let mut utf8_buf = [0u8; 4];
                let utf8_str = c.encode_utf8(&mut utf8_buf);
                for byte in utf8_str.as_bytes() {
                    let _ = write!(result, "%{byte:02X}");
                }
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_float() {
        assert_eq!(parse_float("23.5"), Some(23.5));
        assert_eq!(parse_float("-10.2"), Some(-10.2));
        assert_eq!(parse_float("0"), Some(0.0));
    }

    #[test]
    fn test_parse_float_rejects_embedded_sign() {
        // "5-3" must not parse as -3; the sign is only valid at index 0.
        assert_eq!(parse_float("5-3"), None);
        assert_eq!(parse_float("1+2"), None);
        assert_eq!(parse_float("--3"), None);
        assert_eq!(parse_float(""), None);
        assert_eq!(parse_float("-"), None);
    }

    #[test]
    fn test_validate_host() {
        assert!(validate_host("api.open-meteo.com"));
        assert!(!validate_host(""));
        assert!(!validate_host("api.open-meteo.com\r\nX-Inject: 1"));
        assert!(!validate_host(".leading"));
        assert!(!validate_host("trailing."));
        assert!(!validate_host("double..dot"));
    }

    #[test]
    fn test_find_json_key_boundary() {
        // The key `temp` must not match inside the string value of `note`.
        let body = r#"{"note":"the temperature was \"temp\":99 yesterday","temp":42}"#;
        let n = extract_json_number(body, "temp");
        assert_eq!(n, Some(42.0));
    }

    #[test]
    fn test_url_encode() {
        assert_eq!(url_encode("New York"), "New%20York");
        assert_eq!(url_encode("San Francisco"), "San%20Francisco");
    }

    #[test]
    fn test_weather_description() {
        assert_eq!(WeatherData::weather_description(0), "Clear sky");
        assert_eq!(WeatherData::weather_description(61), "Rain");
        assert_eq!(WeatherData::weather_description(95), "Thunderstorm");
    }

    #[test]
    fn test_geocode_query_candidates_multiword() {
        let candidates = geocode_query_candidates("  palo   alto california  ");
        assert_eq!(candidates[0], "palo alto california");
        assert!(candidates.iter().any(|c| c == "palo alto"));
    }
}

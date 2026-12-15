//! Secure Webhooks — HTTP delivery with TLS 1.3, payload encryption, HMAC signing,
//! supporting the HIPAA transmission-security safeguard (§164.312(e)(1)); not a
//! compliance claim.
//!
//! Supports webhook endpoints with:
//! - HTTPS/TLS 1.3 mandatory for all connections
//! - Payload encryption (AES-256-GCM) optional per webhook
//! - HMAC-SHA256 request signing
//! - Automatic retry with exponential backoff
//! - Comprehensive audit logging for all transmissions

use alloc::vec::Vec;
use core::fmt;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto;
use zeroize::Zeroize;

// ─── Content format ────────────────────────────────────────────────────────────

/// MIME type / wire format for `NexusAI` OS webhook payloads.
///
/// Defined here (not in `kernel::fhir`) since 2026-09: `webhook` is compiled
/// unconditionally while `fhir` is gated behind `fhir-r4`, and this taxonomy
/// is webhook's only external dependency on the FHIR module.  `fhir.rs`
/// carries a pointer comment at its former location.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ContentFormat {
    /// `application/json` — legacy default.
    Json = 0,
    /// `application/fhir+json` — FHIR R4 JSON (HL7 FHIR R4 §2.1.0.7).
    FhirR4Json = 1,
    /// `application/hl7-v2` — HL7 v2 pipe-delimited message.
    Hl7v2 = 2,
}

impl ContentFormat {
    /// Return the HTTP `Content-Type` value for this format.
    pub fn content_type(self) -> &'static str {
        match self {
            ContentFormat::Json => "application/json",
            ContentFormat::FhirR4Json => "application/fhir+json",
            ContentFormat::Hl7v2 => "application/hl7-v2",
        }
    }
}

const WEBHOOK_SIGNING_KEY_LABEL: &[u8] = b"nexusai-webhook-signing-v1";
const WEBHOOK_PAYLOAD_KEY_LABEL: &[u8] = b"nexusai-webhook-payload-v1";

/// Maximum number of registered webhook endpoints.
pub const MAX_WEBHOOKS: usize = 16;

/// Maximum webhook URL length.
pub const MAX_URL_LEN: usize = 512;

/// Maximum webhook payload size (10 MB).
pub const MAX_PAYLOAD_SIZE: usize = 10 * 1024 * 1024;

/// Maximum retry attempts before permanent failure.
pub const MAX_RETRIES: usize = 5;

/// Initial retry delay (milliseconds).
pub const INITIAL_RETRY_DELAY_MS: u32 = 1000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WebhookError {
    InvalidUrl,
    InvalidPayload,
    TlsNotSupported,
    TlsVersionMismatch,
    EncryptionFailed,
    SigningFailed,
    HttpError,
    Timeout,
    RetryExhausted,
    InvalidHostname,
    CertificateInvalid,
    ConnectionFailed,
    /// Outbound destination blocked by `net_policy::NET_POLICY` (UCF NET-001).
    PolicyDenied,
}

impl fmt::Display for WebhookError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::InvalidUrl => write!(f, "Invalid webhook URL"),
            Self::InvalidPayload => write!(f, "Invalid payload"),
            Self::TlsNotSupported => write!(f, "TLS required but not available"),
            Self::TlsVersionMismatch => write!(f, "TLS version mismatch (require 1.3)"),
            Self::EncryptionFailed => write!(f, "Payload encryption failed"),
            Self::SigningFailed => write!(f, "HMAC signing failed"),
            Self::HttpError => write!(f, "HTTP request failed"),
            Self::Timeout => write!(f, "Connection timeout"),
            Self::RetryExhausted => write!(f, "Max retries exceeded"),
            Self::InvalidHostname => write!(f, "Invalid hostname"),
            Self::CertificateInvalid => write!(f, "TLS certificate invalid"),
            Self::ConnectionFailed => write!(f, "Connection failed"),
            Self::PolicyDenied => write!(f, "Outbound denied by net policy"),
        }
    }
}

/// Webhook encryption mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum EncryptionMode {
    None = 0,      // No encryption (HIPAA: only for development)
    AesGcm256 = 1, // AES-256-GCM encryption
}

impl EncryptionMode {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::AesGcm256,
            _ => Self::None,
        }
    }
}

/// HTTP method for webhook delivery.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HttpMethod {
    Post = 0,
    Put = 1,
    Patch = 2,
}

impl HttpMethod {
    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Put,
            2 => Self::Patch,
            _ => Self::Post,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
        }
    }
}

/// HTTP status code for webhook delivery result.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HttpStatus {
    Ok = 200,
    Created = 201,
    Accepted = 202,
    BadRequest = 400,
    Unauthorized = 401,
    Forbidden = 403,
    NotFound = 404,
    ServerError = 500,
    ServiceUnavailable = 503,
}

impl HttpStatus {
    pub fn from_u32(v: u32) -> Option<Self> {
        match v {
            200 => Some(Self::Ok),
            201 => Some(Self::Created),
            202 => Some(Self::Accepted),
            400 => Some(Self::BadRequest),
            401 => Some(Self::Unauthorized),
            403 => Some(Self::Forbidden),
            404 => Some(Self::NotFound),
            500 => Some(Self::ServerError),
            503 => Some(Self::ServiceUnavailable),
            _ => None,
        }
    }

    pub fn is_success(self) -> bool {
        matches!(self, Self::Ok | Self::Created | Self::Accepted)
    }
}

/// Webhook endpoint configuration.
#[derive(Clone)]
pub struct WebhookEndpoint {
    pub id: u32,                    // Unique endpoint ID
    pub url: [u8; MAX_URL_LEN],     // HTTPS URL
    pub url_len: usize,             // Actual URL length
    pub encryption: EncryptionMode, // Payload encryption: None or AES-GCM
    pub method: HttpMethod,         // HTTP method: POST/PUT/PATCH
    pub active: bool,               // Enable/disable delivery
    pub tls_verify_cert: bool,      // Verify TLS certificate
    pub max_retries: u32,           // Max retry attempts (default: 5)
    pub timeout_secs: u32,          // Connection timeout (default: 30s)
    pub created_at: u32,            // Creation timestamp
}

impl WebhookEndpoint {
    /// Create new webhook endpoint.
    pub fn new(id: u32, url: &[u8]) -> Result<Self, WebhookError> {
        if url.is_empty() || url.len() > MAX_URL_LEN {
            return Err(WebhookError::InvalidUrl);
        }

        // Require HTTPS scheme.
        if !url.starts_with(b"https://") {
            return Err(WebhookError::TlsNotSupported);
        }

        // Reject CR, LF, and NUL bytes — they enable HTTP header injection attacks.
        if url.iter().any(|&b| b == b'\r' || b == b'\n' || b == 0) {
            return Err(WebhookError::InvalidHostname);
        }

        // Require a non-empty hostname after the scheme.
        let host_start = b"https://".len();
        let host_end = url[host_start..]
            .iter()
            .position(|&b| b == b'/' || b == b':' || b == b'?')
            .map_or(url.len(), |p| host_start + p);
        if host_end <= host_start {
            return Err(WebhookError::InvalidHostname);
        }

        let mut url_arr = [0u8; MAX_URL_LEN];
        url_arr[..url.len()].copy_from_slice(url);

        Ok(Self {
            id,
            url: url_arr,
            url_len: url.len(),
            encryption: EncryptionMode::AesGcm256, // Default: encrypt payloads
            method: HttpMethod::Post,
            active: true,
            tls_verify_cert: true,
            max_retries: MAX_RETRIES as u32,
            timeout_secs: 30,
            created_at: 0, // Kernel sets this
        })
    }

    /// Get URL as string slice.
    pub fn url_str(&self) -> &str {
        core::str::from_utf8(&self.url[..self.url_len]).unwrap_or("")
    }
}

/// Webhook delivery event.
#[derive(Clone)]
pub struct WebhookEvent {
    pub endpoint_id: u32,     // Target webhook endpoint
    pub event_type: [u8; 64], // Event type (e.g., "image_processed")
    pub event_type_len: usize,
    pub payload: Vec<u8>,              // Event payload (JSON, binary, etc.)
    pub user_id: u32,                  // User triggering event
    pub timestamp: u32,                // Event creation time
    pub content_format: ContentFormat, // Payload content type (JSON / FHIR / HL7)
}

impl WebhookEvent {
    /// Create new webhook event.
    pub fn new(
        endpoint_id: u32,
        event_type: &[u8],
        payload: &[u8],
        user_id: u32,
    ) -> Result<Self, WebhookError> {
        if event_type.is_empty() || event_type.len() > 64 {
            return Err(WebhookError::InvalidPayload);
        }

        if payload.len() > MAX_PAYLOAD_SIZE {
            return Err(WebhookError::InvalidPayload);
        }

        let mut event_type_arr = [0u8; 64];
        event_type_arr[..event_type.len()].copy_from_slice(event_type);

        Ok(Self {
            endpoint_id,
            event_type: event_type_arr,
            event_type_len: event_type.len(),
            payload: payload.to_vec(),
            user_id,
            timestamp: 0,
            content_format: ContentFormat::Json,
        })
    }

    /// Get event type as string slice.
    pub fn event_type_str(&self) -> &str {
        core::str::from_utf8(&self.event_type[..self.event_type_len]).unwrap_or("")
    }
}

/// Webhook delivery result.
#[derive(Clone, Copy, Debug)]
pub struct WebhookResult {
    pub event_id: u32,    // Original event ID
    pub endpoint_id: u32, // Webhook endpoint ID
    pub http_status: u32, // HTTP status code (0 if failed)
    pub success: bool,    // Delivery success
    pub retry_count: u32, // Retries before success
    pub latency_ms: u32,  // Delivery time (ms)
    pub timestamp: u32,   // Delivery attempt time
}

/// Webhook delivery manager (registry and delivery logic).
pub struct WebhookManager {
    pub endpoints: [Option<WebhookEndpoint>; MAX_WEBHOOKS],
    pub endpoint_count: usize,
}

impl WebhookManager {
    /// Create new webhook manager.
    pub const fn new() -> Self {
        Self {
            endpoints: [
                None, None, None, None, None, None, None, None, None, None, None, None, None, None,
                None, None,
            ],
            endpoint_count: 0,
        }
    }

    /// Register webhook endpoint.
    pub fn register(&mut self, id: u32, url: &[u8]) -> Result<u32, WebhookError> {
        if self.endpoint_count >= MAX_WEBHOOKS {
            return Err(WebhookError::InvalidUrl); // No space
        }

        let endpoint = WebhookEndpoint::new(id, url)?;

        // Find first empty slot
        for slot in &mut self.endpoints[..] {
            if slot.is_none() {
                *slot = Some(endpoint);
                self.endpoint_count += 1;
                return Ok(id);
            }
        }

        Err(WebhookError::InvalidUrl)
    }

    /// Unregister webhook endpoint.
    pub fn unregister(&mut self, id: u32) -> Result<(), WebhookError> {
        for slot in &mut self.endpoints[..] {
            if let Some(ep) = slot {
                if ep.id == id {
                    *slot = None;
                    self.endpoint_count = self.endpoint_count.saturating_sub(1);
                    return Ok(());
                }
            }
        }

        Err(WebhookError::InvalidUrl)
    }

    /// Get endpoint by ID.
    pub fn get_endpoint(&self, id: u32) -> Option<&WebhookEndpoint> {
        self.endpoints.iter().find_map(|slot| {
            if let Some(ep) = slot {
                if ep.id == id {
                    return Some(ep);
                }
            }
            None
        })
    }

    /// List all active endpoints.
    pub fn list_endpoints(&self) -> [Option<u32>; MAX_WEBHOOKS] {
        let mut result = [None; MAX_WEBHOOKS];
        for (i, slot) in self.endpoints.iter().enumerate() {
            if let Some(ep) = slot {
                if ep.active {
                    result[i] = Some(ep.id);
                }
            }
        }
        result
    }
}

/// Global webhook manager (statically allocated).
pub static mut WEBHOOK_MANAGER: WebhookManager = WebhookManager::new();

/// Get webhook manager (safe).
pub fn webhook_manager() -> &'static WebhookManager {
    unsafe { &WEBHOOK_MANAGER }
}

/// Get mutable webhook manager (unsafe; kernel-only).
pub unsafe fn webhook_manager_mut() -> &'static mut WebhookManager {
    // Safety: kernel-only accessor; the webhook manager is driven from the
    // single-threaded agent/HTTP paths (cooperative scheduler).
    unsafe { &mut WEBHOOK_MANAGER }
}

/// Sign webhook request with HMAC-SHA256.
/// Returns HMAC signature (32 bytes) and request ID.
pub fn sign_webhook_request(
    payload: &[u8],
    user_id: u32,
) -> Result<([u8; crypto::HMAC_SIZE], u32), WebhookError> {
    let mut signing_key =
        crate::kernel::security_config::derive_vault_key_32(WEBHOOK_SIGNING_KEY_LABEL)
            .map_err(|_| WebhookError::SigningFailed)?;

    let signature = crypto::hmac_sha256(&signing_key, payload);
    signing_key.zeroize();

    // Audit log
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::WebhookSend,
        resource: "webhook_request",
        result: AuditResult::Success,
        data_hash: crypto::crc32(payload),
        prev_entry_hash: [0u8; 32],
    });

    Ok((signature, user_id))
}

/// Encrypt webhook payload (optional).
pub fn encrypt_webhook_payload(payload: &[u8], user_id: u32) -> Result<Vec<u8>, WebhookError> {
    let mut payload_key =
        crate::kernel::security_config::derive_vault_key_32(WEBHOOK_PAYLOAD_KEY_LABEL)
            .map_err(|_| WebhookError::EncryptionFailed)?;

    let key = crypto::AesKey::new(&payload_key).map_err(|_| WebhookError::EncryptionFailed)?;
    payload_key.zeroize();

    let encrypted = crypto::encrypt_aes256_gcm(&key, payload, &[])
        .map_err(|_| WebhookError::EncryptionFailed)?;

    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::WebhookSend,
        resource: "webhook_payload",
        result: AuditResult::Success,
        data_hash: crypto::crc32(&encrypted),
        prev_entry_hash: [0u8; 32],
    });

    Ok(encrypted)
}

/// Decrypt webhook payload (recipient side).
pub fn decrypt_webhook_payload(encrypted: &[u8], user_id: u32) -> Result<Vec<u8>, WebhookError> {
    let mut payload_key =
        crate::kernel::security_config::derive_vault_key_32(WEBHOOK_PAYLOAD_KEY_LABEL)
            .map_err(|_| WebhookError::EncryptionFailed)?;

    let key = crypto::AesKey::new(&payload_key).map_err(|_| WebhookError::EncryptionFailed)?;
    payload_key.zeroize();

    let payload = crypto::decrypt_aes256_gcm(&key, encrypted, &[])
        .map_err(|_| WebhookError::EncryptionFailed)?;

    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::DataRead, // decryption is a READ operation
        resource: "webhook_decrypted",
        result: AuditResult::Success,
        data_hash: crypto::crc32(&payload),
        prev_entry_hash: [0u8; 32],
    });

    Ok(payload)
}

/// Encode 32 raw bytes as a 64-character lowercase hex string in a fixed array.
/// Used to build the `X-Hub-Signature-256` header value without heap allocation.
fn hmac_to_hex(bytes: &[u8; crypto::HMAC_SIZE]) -> [u8; 64] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; 64];
    for (i, &b) in bytes.iter().enumerate() {
        out[i * 2] = HEX[(b >> 4) as usize];
        out[i * 2 + 1] = HEX[(b & 0x0f) as usize];
    }
    out
}

/// Deliver webhook event.
///
/// Signs (and optionally encrypts) the payload, resolves the hostname via
/// DNS, then makes a blocking TLS 1.3 HTTP POST through `https_client`.
pub fn deliver_webhook(event: &WebhookEvent, user_id: u32) -> Result<WebhookResult, WebhookError> {
    let manager = webhook_manager();

    let endpoint = manager
        .get_endpoint(event.endpoint_id)
        .ok_or(WebhookError::InvalidUrl)?;

    if !endpoint.active {
        return Err(WebhookError::InvalidUrl);
    }

    // Reject cleartext delivery when HIPAA mode is active.
    if endpoint.encryption == EncryptionMode::None
        && crate::kernel::security_config::CONFIG_MANAGER
            .config()
            .hipaa_mode
    {
        return Err(WebhookError::EncryptionFailed);
    }

    // ── Step 1: Parse host and path from the stored URL ──────────────────────
    // URL format validated at registration time: "https://<host>[:<port>][/path]"
    let url_bytes = &endpoint.url[..endpoint.url_len];
    let url_str = core::str::from_utf8(url_bytes).map_err(|_| WebhookError::InvalidHostname)?;
    let after_scheme = url_str.get(8..).ok_or(WebhookError::InvalidHostname)?; // skip "https://"

    // Host ends at the first '/' (path delimiter) or ':' (port separator).
    let host_end = after_scheme.find(['/', ':']).unwrap_or(after_scheme.len());
    let host = &after_scheme[..host_end];

    // Path is everything from the first '/'; default to "/" when absent.
    let path_start = after_scheme.find('/').unwrap_or(after_scheme.len());
    let path = if path_start < after_scheme.len() {
        &after_scheme[path_start..]
    } else {
        "/"
    };

    // ── Step 2: Sign the payload ──────────────────────────────────────────────
    let (signature, _) = sign_webhook_request(&event.payload, user_id)?;
    let sig_hex = hmac_to_hex(&signature);

    // Build "sha256=<64 hex chars>" for the X-Hub-Signature-256 header.
    let mut sig_header_buf = [0u8; 71]; // 7 ("sha256=") + 64 hex chars
    sig_header_buf[..7].copy_from_slice(b"sha256=");
    sig_header_buf[7..].copy_from_slice(&sig_hex);
    let sig_header_str = core::str::from_utf8(&sig_header_buf).unwrap_or("");

    // ── Step 3: Optionally encrypt the payload ────────────────────────────────
    let body: Vec<u8> = if endpoint.encryption == EncryptionMode::AesGcm256 {
        encrypt_webhook_payload(&event.payload, user_id)?
    } else {
        event.payload.clone()
    };

    // ── Step 4: NET-001 hostname allow-list check (pre-DNS) ──────────────────
    if !crate::kernel::net_policy::NET_POLICY.is_allowed(host) {
        return Err(WebhookError::PolicyDenied);
    }

    // ── Step 5: Resolve hostname via DNS ──────────────────────────────────────
    let dst_ip = crate::kernel::dns::resolve(host).ok_or(WebhookError::ConnectionFailed)?;

    // ── Step 6: NET-001 IP allow-list check (post-DNS, anti-rebinding) ───────
    // Defeats SSRF / DNS rebinding: an allow-listed hostname that resolves to
    // an internal RFC1918 / loopback / link-local address is still rejected
    // unless the operator explicitly added a CIDR covering that range.
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip) {
        return Err(WebhookError::PolicyDenied);
    }

    // ── Step 7: HTTPS POST ────────────────────────────────────────────────────
    let headers: [(&str, &str); 2] = [
        ("Content-Type", event.content_format.content_type()),
        ("X-Hub-Signature-256", sig_header_str),
    ];
    let req = crate::kernel::https_client::CloudRequest {
        method: b"POST",
        host,
        path,
        headers: &headers,
        body: &body,
    };

    match crate::kernel::https_client::https_request(dst_ip, &req) {
        Ok(resp) if resp.status >= 200 && resp.status < 300 => {
            AUDIT_LOG.log(AuditEntry {
                timestamp: 0,
                user_id,
                action: AuditAction::WebhookSend,
                resource: "webhook_delivery",
                result: AuditResult::Success,
                data_hash: crypto::crc32(&signature),
                prev_entry_hash: [0u8; 32],
            });
            Ok(WebhookResult {
                event_id: 0,
                endpoint_id: event.endpoint_id,
                http_status: u32::from(resp.status),
                success: true,
                retry_count: 0,
                latency_ms: 0,
                // Unix seconds from the wall clock; 0 = clock unset (UCF TIME-001).
                timestamp: crate::kernel::wallclock::now_unix_secs()
                    .map_or(0, |s| s.min(u64::from(u32::MAX)) as u32),
            })
        }
        Ok(resp) => {
            AUDIT_LOG.log(AuditEntry {
                timestamp: 0,
                user_id,
                action: AuditAction::WebhookSend,
                resource: "webhook_delivery",
                result: AuditResult::Failure,
                data_hash: crypto::crc32(&signature),
                prev_entry_hash: [0u8; 32],
            });
            let _ = resp;
            Err(WebhookError::HttpError)
        }
        Err(_) => {
            AUDIT_LOG.log(AuditEntry {
                timestamp: 0,
                user_id,
                action: AuditAction::WebhookSend,
                resource: "webhook_delivery",
                result: AuditResult::Failure,
                data_hash: crypto::crc32(&signature),
                prev_entry_hash: [0u8; 32],
            });
            Err(WebhookError::ConnectionFailed)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_webhook_endpoint_creation() {
        let url = b"https://example.com/webhook";
        let endpoint = WebhookEndpoint::new(1, url).unwrap();
        assert_eq!(endpoint.id, 1);
        assert_eq!(endpoint.active, true);
        assert_eq!(endpoint.encryption, EncryptionMode::AesGcm256);
    }

    #[test]
    fn test_webhook_endpoint_non_https() {
        let url = b"http://example.com/webhook"; // HTTP not allowed
        let result = WebhookEndpoint::new(1, url);
        assert!(result.is_err());
    }

    #[test]
    fn test_webhook_event_creation() {
        let payload = b"test event data";
        let event = WebhookEvent::new(1, b"image_processed", payload, 1).unwrap();
        assert_eq!(event.endpoint_id, 1);
        assert_eq!(event.event_type_str(), "image_processed");
    }

    #[test]
    fn test_webhook_manager() {
        unsafe {
            let manager = webhook_manager_mut();
            let url = b"https://example.com/webhook";
            let result = manager.register(1, url);
            assert!(result.is_ok());
            assert!(manager.get_endpoint(1).is_some());
        }
    }
}

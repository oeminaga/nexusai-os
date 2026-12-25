//! The webhook registry: endpoints, their checks and the table scripts fill.
//!
//! A pure leaf since 2026-12-24 (app medical access): the interpreter reset
//! empties this table, because the endpoint of an earlier script must never
//! receive what a later one sends, and that rule is host-tested
//! (`tests/real_modules.rs`).  Delivery, signing and encryption stay in
//! `webhook.rs`, which re-exports everything here.

use core::fmt;

use zeroize::Zeroize;

/// Maximum number of registered webhook endpoints.
pub const MAX_WEBHOOKS: usize = 16;

/// Maximum webhook URL length.
pub const MAX_URL_LEN: usize = 512;

/// Maximum retry attempts before permanent failure.
pub const MAX_RETRIES: u32 = 5;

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
    /// `register` with an id that is taken (2026-12-24).
    DuplicateId,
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
            Self::DuplicateId => write!(f, "Webhook id already registered"),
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
            max_retries: MAX_RETRIES,
            timeout_secs: 30,
            created_at: 0, // Kernel sets this
        })
    }

    /// Get URL as string slice.
    pub fn url_str(&self) -> &str {
        core::str::from_utf8(&self.url[..self.url_len]).unwrap_or("")
    }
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

    /// Register webhook endpoint.  A taken id is refused (2026-12-24):
    /// `get_endpoint` answers with the first match, so the second entry was
    /// never used and its owner's events went to the first one's URL.
    pub fn register(&mut self, id: u32, url: &[u8]) -> Result<u32, WebhookError> {
        if self.endpoint_count >= MAX_WEBHOOKS {
            return Err(WebhookError::InvalidUrl); // No space
        }

        let endpoint = WebhookEndpoint::new(id, url)?;
        if self.get_endpoint(id).is_some() {
            return Err(WebhookError::DuplicateId);
        }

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

    /// Remove every endpoint.
    pub fn clear(&mut self) {
        for slot in &mut self.endpoints {
            if let Some(ep) = slot {
                // A URL can carry a key.
                ep.url.zeroize();
            }
            *slot = None;
        }
        self.endpoint_count = 0;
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

#[cfg(test)]
mod tests {
    use super::*;

    const MINE: &[u8] = b"https://mine.example/hook";
    const OTHER: &[u8] = b"https://other.example/hook";

    /// `get_endpoint` answers with the first match, so a second entry with a
    /// taken id would leave the first one receiving the events.
    #[test]
    fn a_taken_id_is_refused_and_the_first_url_stays() {
        let mut m = WebhookManager::new();
        assert_eq!(m.register(1, OTHER), Ok(1));
        assert_eq!(m.register(1, MINE), Err(WebhookError::DuplicateId));
        assert_eq!(m.endpoint_count, 1);
        assert_eq!(m.get_endpoint(1).unwrap().url_str().as_bytes(), OTHER);
        // Changing it is unregister, then register.
        m.unregister(1).unwrap();
        assert_eq!(m.register(1, MINE), Ok(1));
        assert_eq!(m.get_endpoint(1).unwrap().url_str().as_bytes(), MINE);
    }

    #[test]
    fn clear_leaves_no_endpoint_and_every_slot_free() {
        let mut m = WebhookManager::new();
        for id in 0..16 {
            m.register(id, OTHER).unwrap();
        }
        m.clear();
        assert_eq!(m.endpoint_count, 0);
        assert!((0..16).all(|id| m.get_endpoint(id).is_none()));
        for id in 0..16 {
            assert_eq!(m.register(id, MINE), Ok(id));
        }
    }
}

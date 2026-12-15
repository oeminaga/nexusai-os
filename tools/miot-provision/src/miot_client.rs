//! Optional miot platform registration client.
//!
//! Enabled by the `register` cargo feature (adds `reqwest` dependency).
//! The registration API is a simple HTTPS POST call that tells the miot server
//! about a new device — device ID, certificate, and X25519 public key.
//!
//! The server stores the X25519 public key so it can later derive ephemeral
//! session keys when sending onion-encrypted certificate updates.

#[cfg(feature = "register")]
mod inner {
    use anyhow::{Context, Result};
    use serde::{Deserialize, Serialize};

    // ── Request / Response types ──────────────────────────────────────────────

    #[derive(Debug, Serialize)]
    pub struct RegisterRequest {
        pub device_id: String,
        pub device_name: String,
        /// PEM-encoded device certificate (public).
        pub certificate_pem: String,
        /// Hex-encoded X25519 public key (64 chars).
        pub x25519_public_key_hex: String,
        /// Hex-encoded device_id SHA-256 hash (64 chars).
        pub device_id_hash_hex: String,
        /// API version string.
        pub api_version: String,
    }

    #[derive(Debug, Deserialize)]
    pub struct RegisterResponse {
        pub success: bool,
        pub device_id: String,
        #[serde(default)]
        pub message: String,
        /// The miot CA Ed25519 verifying key returned by the server (hex, 64 chars).
        /// Store this in the identity blob so the device can verify update signatures.
        #[serde(default)]
        pub ca_ed25519_pub_hex: String,
    }

    // ── Client ────────────────────────────────────────────────────────────────

    /// Register a device with the miot platform.
    ///
    /// # Arguments
    /// * `endpoint` – Base URL of the miot server, e.g. `https://api.miot.example.com`
    /// * `api_key`  – API key from the miot account (passed as `Authorization: Bearer`)
    /// * `req`      – Registration payload
    pub fn register_device(
        endpoint: &str,
        api_key: &str,
        req: &RegisterRequest,
    ) -> Result<RegisterResponse> {
        let url = format!("{endpoint}/v1/devices/register");
        let client = reqwest::blocking::Client::builder()
            // Only allow TLS 1.3
            .min_tls_version(reqwest::tls::Version::TLS_1_3)
            .build()
            .context("HTTP client build failed")?;

        let resp = client
            .post(&url)
            .bearer_auth(api_key)
            .json(req)
            .send()
            .context("miot registration request failed")?;

        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().unwrap_or_default();
            anyhow::bail!("miot server returned HTTP {status}: {body}");
        }

        let parsed: RegisterResponse = resp
            .json()
            .context("Failed to parse miot registration response")?;

        if !parsed.success {
            anyhow::bail!("miot registration refused: {}", parsed.message);
        }
        Ok(parsed)
    }

    /// Revoke a device certificate on the miot platform.
    pub fn revoke_device(endpoint: &str, api_key: &str, device_id: &str) -> Result<()> {
        let url = format!("{endpoint}/v1/devices/{device_id}/revoke");
        let client = reqwest::blocking::Client::builder()
            .min_tls_version(reqwest::tls::Version::TLS_1_3)
            .build()?;
        let resp = client
            .post(&url)
            .bearer_auth(api_key)
            .send()
            .context("miot revoke request failed")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().unwrap_or_default();
            anyhow::bail!("Revocation failed HTTP {status}: {body}");
        }
        Ok(())
    }
}

#[cfg(feature = "register")]
pub use inner::*;

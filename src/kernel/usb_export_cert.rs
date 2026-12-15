//! Certificate-recipient policy for USB export.
//!
//! Trust comes from `cert_bundle_svc`; this leaf only applies certificate
//! validity, revocation and key-usage rules. It performs no I/O and never sees
//! a private key. The production module is gated on `usb-mtp` + `cert-bundle`;
//! host tests mount it directly with the real X.509 parser and bundle types.

#![forbid(unsafe_code)]

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use nxcert_bundle::Kind;
use zeroize::{Zeroize, Zeroizing};

use super::usb_export_rules::{ExportMode, Transport};
use super::x509_cert_info::{key_usage_allows, parse, CertInfo};
use crate::kernel::cert_bundle_svc::Recipient;

pub const CERT_AUTO_STATUS: &str = "Sharing encrypted files (certificate mode)";

/// Only the read-only mass-storage drive starts without device-user
/// authentication. Certificate-mode MTP keeps the normal sign-in flow.
pub fn automatic_cert_session(mode: ExportMode, transport: Transport) -> bool {
    mode == ExportMode::Cert && transport == Transport::Msc
}

/// Neutral drive name for a zero-based position in the visible manifest.
pub fn neutral_name(index: usize) -> String {
    format!("NX-{:04}.p7m", index.saturating_add(1))
}

/// A certificate volume is all-or-nothing: one failed recording or a missing
/// INDEX makes the whole presentation invalid.
pub fn cert_volume_complete(recordings_ready: &[bool], index_ready: bool) -> bool {
    index_ready && recordings_ready.iter().all(|ready| *ready)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub file: String,
    pub recording: String,
    pub size: u64,
    pub sha256: String,
    pub released_by: String,
    pub released_at: u64,
}

impl Zeroize for IndexEntry {
    fn zeroize(&mut self) {
        self.file.zeroize();
        self.recording.zeroize();
        self.size.zeroize();
        self.sha256.zeroize();
        self.released_by.zeroize();
        self.released_at.zeroize();
    }
}

impl Drop for IndexEntry {
    fn drop(&mut self) {
        self.zeroize();
    }
}

fn csv_field(out: &mut String, value: &str) {
    if value
        .bytes()
        .any(|byte| matches!(byte, b',' | b'"' | b'\r' | b'\n'))
    {
        out.push('"');
        for ch in value.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
    } else {
        out.push_str(value);
    }
}

/// RFC-4180 CSV with CRLF record endings. The entire returned document is
/// plaintext only transiently; the service encrypts it as INDEX.p7m.
pub fn index_csv(entries: &[IndexEntry]) -> String {
    let mut out = String::from("file,recording,size,sha256,released_by,released_at\r\n");
    for entry in entries {
        let size = Zeroizing::new(format!("{}", entry.size));
        let released_at = Zeroizing::new(format!("{}", entry.released_at));
        for (position, value) in [
            entry.file.as_str(),
            entry.recording.as_str(),
            size.as_str(),
            entry.sha256.as_str(),
            entry.released_by.as_str(),
            released_at.as_str(),
        ]
        .into_iter()
        .enumerate()
        {
            if position != 0 {
                out.push(',');
            }
            csv_field(&mut out, value);
        }
        out.push_str("\r\n");
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsableRecipient {
    pub name: String,
    pub kind: Kind,
    pub info: CertInfo,
    pub fingerprint: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    Expired,
    NotYetValid,
    Revoked,
    KeyUsage,
    Unsupported,
}

impl SkipReason {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::NotYetValid => "not yet valid",
            Self::Revoked => "revoked",
            Self::KeyUsage => "key usage does not allow key wrapping",
            Self::Unsupported => "unsupported certificate or public key",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkipNote {
    pub name: String,
    pub reason: SkipReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CertModeError {
    NeedsClock,
    NoBundle,
    BundleExpired,
    NoWorkstation,
    NoRecovery,
}

impl CertModeError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::NeedsClock => "cert mode needs the clock set",
            Self::NoBundle => "no trust bundle — cert load first",
            Self::BundleExpired => "trust bundle expired — run `cert sync` at the console, or `cert load` a new bundle offline",
            Self::NoWorkstation => "no usable workstation certificate",
            Self::NoRecovery => "no usable recovery certificate",
        }
    }
}

/// Clock, presence and bundle lifetime precede recipient parsing. In
/// particular, an expired bundle must not be mistaken for an absent bundle or
/// for a recipient-set failure.
pub fn state_refusal(
    now: Option<u64>,
    bundle_present: bool,
    bundle_valid: bool,
) -> Option<CertModeError> {
    if now.is_none() {
        Some(CertModeError::NeedsClock)
    } else if !bundle_present {
        Some(CertModeError::NoBundle)
    } else if !bundle_valid {
        Some(CertModeError::BundleExpired)
    } else {
        None
    }
}

/// A certificate set may encrypt only when at least one workstation and
/// exactly one recovery certificate survived filtering. Workstation failure is
/// reported first when both are absent, matching the console refusal order.
pub fn recipient_refusal(usable: &[UsableRecipient]) -> Option<CertModeError> {
    if !usable.iter().any(|r| r.kind == Kind::Workstation) {
        return Some(CertModeError::NoWorkstation);
    }
    if usable.iter().filter(|r| r.kind == Kind::Recovery).count() != 1 {
        return Some(CertModeError::NoRecovery);
    }
    None
}

/// Filter the verified bundle's recipients at one wall-clock instant. Serial
/// revocation compares INTEGER content octets, exactly as `nxcert-bundle`
/// stores them. Malformed DER and unsupported SPKIs are skipped, never trusted.
pub fn usable_recipients(
    all: &[Recipient],
    revoked: &[Vec<u8>],
    now: u64,
) -> (Vec<UsableRecipient>, Vec<SkipNote>) {
    let mut usable = Vec::new();
    let mut skipped = Vec::new();
    for recipient in all {
        let reason = match parse(&recipient.cert_der) {
            None => Some(SkipReason::Unsupported),
            Some(info) if now < info.not_before => Some(SkipReason::NotYetValid),
            Some(info) if now >= info.not_after => Some(SkipReason::Expired),
            Some(info) if revoked.iter().any(|serial| *serial == info.serial) => {
                Some(SkipReason::Revoked)
            }
            Some(info) if !key_usage_allows(&info) => Some(SkipReason::KeyUsage),
            Some(info) => {
                usable.push(UsableRecipient {
                    name: recipient.name.clone(),
                    kind: recipient.kind,
                    fingerprint: info.fingerprint,
                    info,
                });
                None
            }
        };
        if let Some(reason) = reason {
            skipped.push(SkipNote {
                name: recipient.name.clone(),
                reason,
            });
        }
    }
    (usable, skipped)
}

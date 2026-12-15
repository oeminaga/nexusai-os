//! TLS 1.3 `ClientHello` extension parsing and key-schedule helpers for the
//! in-kernel TLS server (src/kernel/tls.rs).
//!
//! KEYS-3 (2026-09-29 gap review [security-crypto-trust-12]): the server never
//! read `signature_algorithms`, ALPN or `server_name`, and it could not re-key
//! (it failed the session closed at 2^24 records).  The parsing lives here
//! as a pure leaf so it is host-tested (`tests/kernel_unit_tests.rs`) and
//! fuzzed (`fuzz/fuzz_targets/tls_hello_ext.rs)`: the `ClientHello` is the first
//! attacker-controlled input every TLS listener (https, grpc, FHIR, MLLP,
//! DICOM, IEEE 11073) sees.  Controls: IEC 62443-4-2 CR 3.1, SOC 2 CC6.7.

#![allow(dead_code)]

use alloc::vec::Vec;
use hkdf::Hkdf;
use sha2::Sha256;

pub const EXT_SERVER_NAME: u16 = 0x0000;
pub const EXT_SIGNATURE_ALGORITHMS: u16 = 0x000D;
pub const EXT_ALPN: u16 = 0x0010;
/// RFC 8446 §4.2.8 `key_share`.
pub const EXT_KEY_SHARE: u16 = 0x0033;
pub const GROUP_X25519: u16 = 0x001D;
/// RFC 10024 X25519MLKEM768 (PQC-3, 2026-10-10).
pub const GROUP_X25519MLKEM768: u16 = 0x11EC;
pub const X25519_SHARE_LEN: usize = 32;
pub const X25519MLKEM768_SHARE_LEN: usize = 1216;
pub const HS_ENCRYPTED_EXTENSIONS: u8 = 0x08;
/// RFC 8446 §4.6.3 `KeyUpdate` handshake type.
pub const HS_KEY_UPDATE: u8 = 0x18;
/// RFC 6066 §3: `HostName` is at most 255 bytes.
pub const MAX_SNI_LEN: usize = 255;

pub const ALPN_H2: &[u8] = b"h2";
pub const ALPN_HTTP11: &[u8] = b"http/1.1";
/// https.rs speaks HTTP/1.1 only.
pub const ALPN_HTTPS_LISTENER: &[&[u8]] = &[ALPN_HTTP11];
/// grpc.rs speaks HTTP/2 only.
pub const ALPN_GRPC_LISTENER: &[&[u8]] = &[ALPN_H2];
/// Medical listeners (MLLP/DICOM/11073) do not negotiate ALPN.
pub const ALPN_NONE: &[&[u8]] = &[];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelloExtError {
    Truncated,
    Duplicate,
    Malformed,
    /// RFC 7301 §3.2: ALPN configured but no overlap → alert 120.
    NoApplicationProtocol,
    /// RFC 8446 §4.2.8: a share for a known group has the wrong length → alert 47.
    BadShareLength,
    /// RFC 8446 §4.2.8: "Clients MUST NOT offer multiple `KeyShareEntry` values
    /// for the same group" → alert 47.
    DuplicateGroup,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct HelloExtensions<'a> {
    /// `SignatureScheme` list body (2-byte entries, length prefix stripped).
    pub sig_algs: Option<&'a [u8]>,
    /// `ProtocolNameList` body (1-byte-length names, length prefix stripped).
    pub alpn: Option<&'a [u8]>,
    /// First `host_name` entry of `server_name`.
    pub server_name: Option<&'a [u8]>,
}

fn be16(b: &[u8], at: usize) -> Option<usize> {
    if at + 2 > b.len() {
        return None;
    }
    Some(((b[at] as usize) << 8) | b[at + 1] as usize)
}

/// Parse the `ClientHello` `extensions` block (after its 2-byte length).
/// RFC 8446 §4.2: duplicate extension types are an error.
pub fn parse_extensions(block: &[u8]) -> Result<HelloExtensions<'_>, HelloExtError> {
    let mut out = HelloExtensions::default();
    let mut seen: Vec<u16> = Vec::new();
    let mut pos = 0usize;
    while pos < block.len() {
        let ext_type = be16(block, pos).ok_or(HelloExtError::Truncated)? as u16;
        let ext_len = be16(block, pos + 2).ok_or(HelloExtError::Truncated)?;
        let start = pos + 4;
        let end = start.checked_add(ext_len).ok_or(HelloExtError::Truncated)?;
        if end > block.len() {
            return Err(HelloExtError::Truncated);
        }
        if seen.contains(&ext_type) {
            return Err(HelloExtError::Duplicate);
        }
        seen.push(ext_type);
        let data = &block[start..end];
        match ext_type {
            EXT_SIGNATURE_ALGORITHMS => out.sig_algs = Some(parse_len16_list(data, 2)?),
            EXT_ALPN => {
                let list = parse_len16_list(data, 1)?;
                validate_alpn_list(list)?;
                out.alpn = Some(list);
            }
            EXT_SERVER_NAME => out.server_name = parse_sni(data)?,
            _ => {}
        }
        pos = end;
    }
    Ok(out)
}

/// `data` = u16 length || list; the list must be non-empty, a multiple of
/// `unit` bytes, and tile `data` exactly.
fn parse_len16_list(data: &[u8], unit: usize) -> Result<&[u8], HelloExtError> {
    let len = be16(data, 0).ok_or(HelloExtError::Malformed)?;
    if len == 0 || len + 2 != data.len() || len % unit != 0 {
        return Err(HelloExtError::Malformed);
    }
    Ok(&data[2..])
}

fn validate_alpn_list(list: &[u8]) -> Result<(), HelloExtError> {
    let mut p = 0usize;
    while p < list.len() {
        let n = list[p] as usize;
        if n == 0 || p + 1 + n > list.len() {
            return Err(HelloExtError::Malformed);
        }
        p += 1 + n;
    }
    Ok(())
}

fn parse_sni(data: &[u8]) -> Result<Option<&[u8]>, HelloExtError> {
    let list = parse_len16_list(data, 1)?;
    let mut p = 0usize;
    let mut host = None;
    while p < list.len() {
        if p + 3 > list.len() {
            return Err(HelloExtError::Malformed);
        }
        let name_type = list[p];
        let n = be16(list, p + 1).ok_or(HelloExtError::Malformed)?;
        let start = p + 3;
        let end = start + n;
        if n == 0 || end > list.len() {
            return Err(HelloExtError::Malformed);
        }
        if name_type == 0 {
            if host.is_some() {
                return Err(HelloExtError::Duplicate);
            }
            if n > MAX_SNI_LEN {
                return Err(HelloExtError::Malformed);
            }
            host = Some(&list[start..end]);
        }
        p = end;
    }
    Ok(host)
}

/// True when the client's `signature_algorithms` list contains `scheme`
/// (whole 2-byte entries only).
pub fn offers_sig_scheme(sig_algs: &[u8], scheme: [u8; 2]) -> bool {
    sig_algs
        .chunks_exact(2)
        .any(|c| c[0] == scheme[0] && c[1] == scheme[1])
}

/// One usable `KeyShareEntry` of the `ClientHello` `key_share` extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyShareSel<'a> {
    pub group: u16,
    pub key: &'a [u8],
}

/// Select the server's key-exchange group from the client's `key_share`
/// extension body (`client_shares<0..2^16-1>`).  PQC-3 (2026-10-10):
/// prefers X25519MLKEM768 (RFC 10024) whenever the client sent a share for
/// it and `prefer_hybrid` is set (the `tls-pqc` build), else X25519; order
/// in the client list does not matter.  Unknown groups (GREASE, P-256,
/// future) are skipped.  Structure is checked strictly: the vector must
/// tile the body exactly (`Truncated` / `Malformed` → `decode_error`), a known
/// group with the wrong key length is `BadShareLength` and a repeated known
/// group is `DuplicateGroup` (both → `illegal_parameter`).  `Ok(None)` =
/// well-formed but nothing we can use (→ `handshake_failure`, unchanged).
pub fn select_key_share(
    body: &[u8],
    prefer_hybrid: bool,
) -> Result<Option<KeyShareSel<'_>>, HelloExtError> {
    select_key_share_with_policy(
        body,
        prefer_hybrid,
        crate::kernel::crypto_policy::ALLOW_CLASSICAL,
    )
}

pub fn select_key_share_with_policy(
    body: &[u8],
    prefer_hybrid: bool,
    allow_classical: bool,
) -> Result<Option<KeyShareSel<'_>>, HelloExtError> {
    let list_len = be16(body, 0).ok_or(HelloExtError::Truncated)?;
    let list_end = 2usize
        .checked_add(list_len)
        .ok_or(HelloExtError::Truncated)?;
    if list_end > body.len() {
        return Err(HelloExtError::Truncated);
    }
    if list_end != body.len() {
        return Err(HelloExtError::Malformed);
    }
    let mut p = 2usize;
    let mut hybrid: Option<&[u8]> = None;
    let mut x25519: Option<&[u8]> = None;
    while p < list_end {
        let group = be16(body, p).ok_or(HelloExtError::Truncated)? as u16;
        let key_len = be16(body, p + 2).ok_or(HelloExtError::Truncated)?;
        let start = p + 4;
        let end = start.checked_add(key_len).ok_or(HelloExtError::Truncated)?;
        if end > list_end {
            return Err(HelloExtError::Truncated);
        }
        let key = &body[start..end];
        match group {
            GROUP_X25519MLKEM768 => {
                if key.len() != X25519MLKEM768_SHARE_LEN {
                    return Err(HelloExtError::BadShareLength);
                }
                if hybrid.is_some() {
                    return Err(HelloExtError::DuplicateGroup);
                }
                hybrid = Some(key);
            }
            GROUP_X25519 => {
                if key.len() != X25519_SHARE_LEN {
                    return Err(HelloExtError::BadShareLength);
                }
                if x25519.is_some() {
                    return Err(HelloExtError::DuplicateGroup);
                }
                x25519 = Some(key);
            }
            _ => {}
        }
        p = end;
    }
    let hybrid = if prefer_hybrid { hybrid } else { None };
    let classical = if allow_classical { x25519 } else { None };
    Ok(hybrid
        .map(|key| KeyShareSel {
            group: GROUP_X25519MLKEM768,
            key,
        })
        .or_else(|| {
            classical.map(|key| KeyShareSel {
                group: GROUP_X25519,
                key,
            })
        }))
}

/// RFC 7301 §3.2 selection in SERVER preference order.  `Ok(None)` when
/// the listener has no ALPN configuration (client offer ignored).
pub fn select_alpn(
    client_list: &[u8],
    server_prefs: &[&'static [u8]],
) -> Result<Option<&'static [u8]>, HelloExtError> {
    if server_prefs.is_empty() {
        return Ok(None);
    }
    for pref in server_prefs {
        let mut p = 0usize;
        while p < client_list.len() {
            let n = client_list[p] as usize;
            if p + 1 + n > client_list.len() {
                return Err(HelloExtError::Malformed);
            }
            if &client_list[p + 1..p + 1 + n] == *pref {
                return Ok(Some(*pref));
            }
            p += 1 + n;
        }
    }
    Err(HelloExtError::NoApplicationProtocol)
}

/// `EncryptedExtensions` handshake message, optionally carrying the selected
/// ALPN protocol (RFC 8446 §4.3.1, RFC 7301 §3.1).
pub fn encrypted_extensions(alpn: Option<&[u8]>) -> Vec<u8> {
    let mut exts = Vec::new();
    if let Some(p) = alpn {
        let list_len = 1 + p.len();
        exts.extend_from_slice(&EXT_ALPN.to_be_bytes());
        exts.extend_from_slice(&((list_len + 2) as u16).to_be_bytes());
        exts.extend_from_slice(&(list_len as u16).to_be_bytes());
        exts.push(p.len() as u8);
        exts.extend_from_slice(p);
    }
    let body_len = 2 + exts.len();
    let mut msg = Vec::with_capacity(4 + body_len);
    msg.push(HS_ENCRYPTED_EXTENSIONS);
    msg.push((body_len >> 16) as u8);
    msg.push((body_len >> 8) as u8);
    msg.push(body_len as u8);
    msg.extend_from_slice(&(exts.len() as u16).to_be_bytes());
    msg.extend_from_slice(&exts);
    msg
}

/// HKDF-Expand-Label (RFC 8446 §7.1) with SHA-256; `out.len()` is the
/// requested length.  Returns false only if HKDF rejects the length.
pub fn hkdf_expand_label(secret: &[u8; 32], label: &[u8], context: &[u8], out: &mut [u8]) -> bool {
    let mut info = Vec::with_capacity(2 + 1 + 6 + label.len() + 1 + context.len());
    info.extend_from_slice(&(out.len() as u16).to_be_bytes());
    info.push((6 + label.len()) as u8);
    info.extend_from_slice(b"tls13 ");
    info.extend_from_slice(label);
    info.push(context.len() as u8);
    info.extend_from_slice(context);
    match Hkdf::<Sha256>::from_prk(secret) {
        Ok(hk) => hk.expand(&info, out).is_ok(),
        Err(_) => false,
    }
}

/// RFC 8446 §7.2: `application_traffic_secret_N+1`.
pub fn next_traffic_secret(secret: &[u8; 32]) -> [u8; 32] {
    let mut out = [0u8; 32];
    let _ = hkdf_expand_label(secret, b"traffic upd", &[], &mut out);
    out
}

/// `KeyUpdate` handshake message (RFC 8446 §4.6.3).
pub fn key_update_msg(update_requested: bool) -> [u8; 5] {
    [HS_KEY_UPDATE, 0, 0, 1, u8::from(update_requested)]
}

/// Parse a `KeyUpdate` body; any value other than 0/1 is `illegal_parameter`.
pub fn parse_key_update(body: &[u8]) -> Option<bool> {
    match body {
        [0] => Some(false),
        [1] => Some(true),
        _ => None,
    }
}

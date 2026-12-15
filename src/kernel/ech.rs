//! ECH (RFC 9849) client-side core: `ECHConfigList` parsing and the
//! `EncodedClientHelloInner` / HPKE payload construction.  The handshake
//! integration (transcript substitution, acceptance confirmation) lives in
//! `tls_client.rs`; this module is the pure, host-testable core.
//!
//! v1 scope (documented honestly in the network handbook topic):
//! out-of-band `ECHConfig` only (operator pastes it; no DNS SVCB/HTTPS yet),
//! ML-KEM-768 / HKDF-SHA256 / AES-128-GCM, no HRR-with-ECH, no
//! `retry_configs` — an ECH rejection fails the handshake closed.

use alloc::string::String;
use alloc::vec::Vec;

use crate::kernel::hpke;

/// ECH extension type (RFC 9849 §11.1).
pub const ECH_EXT_TYPE: u16 = 0xFE0D;
/// `ECHConfig` version for RFC 9849.
pub const ECH_VERSION_RFC9849: u16 = 0xFE0D;

/// One parsed, compatible `ECHConfig`.
#[derive(Clone)]
pub struct EchConfig {
    pub config_id: u8,
    /// ML-KEM-768 public key of the client-facing server.
    pub public_key: [u8; 1184],
    /// SNI to place in the `ClientHelloOuter`.
    pub public_name: String,
    pub maximum_name_length: u8,
    /// The full `ECHConfig` bytes (version || length || contents) exactly as
    /// received — fed verbatim into the HPKE info string
    /// ("tls ech" || 0x00 || `ECHConfig`, RFC 9849 §6.1).
    pub raw: Vec<u8>,
    /// The exact base64 the operator pasted (whitespace-trimmed) — kept so
    /// config files can be re-rendered byte-identically without a
    /// list-level re-encode step.
    pub source_b64: String,
}

/// Minimal base64 decoder (standard alphabet, `=` padding, whitespace
/// tolerant — the `openssl ech` PEM body pastes cleanly).
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some(u32::from(b - b'A')),
            b'a'..=b'z' => Some(u32::from(b - b'a' + 26)),
            b'0'..=b'9' => Some(u32::from(b - b'0' + 52)),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut out = Vec::new();
    let mut acc: u32 = 0;
    let mut nbits = 0u32;
    let mut data_chars = 0usize;
    for &b in input.as_bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            break;
        }
        let v = val(b)?;
        acc = (acc << 6) | v;
        nbits += 6;
        data_chars += 1;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
            acc &= (1u32 << nbits) - 1;
        }
    }
    if data_chars < 4 {
        return None;
    }
    Some(out)
}

fn read_u16(b: &[u8], pos: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(pos)?, *b.get(pos + 1)?]))
}

/// Parse an `ECHConfigList` (base64, as carried by DNS HTTPS/SVCB `ech=` or
/// produced by `openssl ech -ech_version 0xfe0d`).  Returns the FIRST
/// config that is fully compatible with our implementation: version
/// 0xfe0d, KEM = ML-KEM-768, and the HKDF-SHA256 / AES-128-GCM cipher suite
/// present.  Incompatible entries
/// are skipped per RFC 9849 §4 ("MUST ignore ... version they do not
/// support"); returns None when nothing usable remains.
pub fn parse_ech_config_list(b64: &str) -> Option<EchConfig> {
    let source_b64 = String::from(b64.trim());
    let bytes = base64_decode(b64)?;
    let total = read_u16(&bytes, 0)? as usize;
    if total + 2 > bytes.len() {
        return None;
    }
    let list = &bytes[2..2 + total];
    let mut pos = 0usize;
    while pos + 4 <= list.len() {
        let version = read_u16(list, pos)?;
        let clen = read_u16(list, pos + 2)? as usize;
        if pos + 4 + clen > list.len() {
            return None;
        }
        let contents = &list[pos + 4..pos + 4 + clen];
        let raw = list[pos..pos + 4 + clen].to_vec();
        pos += 4 + clen;
        if version != ECH_VERSION_RFC9849 {
            continue;
        }
        if let Some(mut cfg) = parse_ech_config_contents(contents, raw) {
            cfg.source_b64 = source_b64;
            return Some(cfg);
        }
    }
    None
}

/// Parse `ECHConfigContents`; Some only when fully compatible.
fn parse_ech_config_contents(c: &[u8], raw: Vec<u8>) -> Option<EchConfig> {
    let config_id = *c.first()?;
    let kem_id = read_u16(c, 1)?;
    if kem_id != hpke::KEM_MLKEM768 {
        return None;
    }
    let pk_len = read_u16(c, 3)? as usize;
    if pk_len != 1184 || 5 + pk_len + 2 > c.len() {
        return None;
    }
    let mut public_key = [0u8; 1184];
    public_key.copy_from_slice(&c[5..5 + 1184]);
    // FIPS 203 7.2 encapsulation-key check at parse time (internal
    // pre-audit 2026-12-12, finding 6): `hpke::dhkem_encap_with` expects a
    // checked key and panics otherwise, and this config is persisted, so a
    // bad key used to reset the board on every ECH connection.
    if crate::kernel::tls_pqc::encapsulate_mlkem768(&public_key, &[0u8; 32]).is_none() {
        return None;
    }
    let mut pos = 5 + pk_len;
    let suites_len = read_u16(c, pos)? as usize;
    pos += 2;
    if pos + suites_len > c.len() || !suites_len.is_multiple_of(4) {
        return None;
    }
    let suites = &c[pos..pos + suites_len];
    let mut compatible = false;
    for s in suites.chunks(4) {
        let kdf = u16::from_be_bytes([s[0], s[1]]);
        let aead = u16::from_be_bytes([s[2], s[3]]);
        if kdf == hpke::KDF_HKDF_SHA256 && aead == hpke::AEAD_AES_128_GCM {
            compatible = true;
        }
    }
    if !compatible {
        return None;
    }
    pos += suites_len;
    let maximum_name_length = *c.get(pos)?;
    pos += 1;
    let name_len = *c.get(pos)? as usize;
    pos += 1;
    if pos + name_len + 2 > c.len() {
        return None;
    }
    let public_name = String::from_utf8(c[pos..pos + name_len].to_vec()).ok()?;
    // extensions<0..2^16-1> follow; none are defined that we must honor.
    Some(EchConfig {
        config_id,
        public_key,
        public_name,
        maximum_name_length,
        raw,
        source_b64: String::new(),
    })
}

/// RFC 9849 §5.1 + §6.1.3: encode a `ClientHello` BODY (no 4-byte handshake
/// header) as `EncodedClientHelloInner`:
///   1. `legacy_session_id` is emptied (the server restores it from the
///      outer hello after decryption);
///   2. SNI padding: max(0, `maximum_name_length` - `sni_len`) zeros;
///   3. whole-message padding: N = 31 - ((L-1) % 32) zeros, rounding the
///      encoded length up to a multiple of 32.
///
/// `sni_len` is the byte length of the REAL server name (D in §6.1.3);
/// callers without an inner SNI pass 0 and get the M-byte case per rule 2
/// (M + 9 handled by passing `sni_len = 0` and `max_name_length` = M + 9?  —
/// no: rule 2 is M+9 directly; this helper implements rule 1 only since
/// this client always sends SNI).
pub fn encode_inner_hello(body: &[u8], maximum_name_length: u8, sni_len: usize) -> Option<Vec<u8>> {
    // Body layout: legacy_version(2) random(32) session_id_len(1) sid(...)
    if body.len() < 35 {
        return None;
    }
    let sid_len = body[34] as usize;
    if body.len() < 35 + sid_len {
        return None;
    }
    let mut out = Vec::with_capacity(body.len() + 64);
    out.extend_from_slice(&body[..34]);
    out.push(0x00); // empty legacy_session_id
    out.extend_from_slice(&body[35 + sid_len..]);

    let sni_pad = (maximum_name_length as usize).saturating_sub(sni_len);
    let base_len = out.len() + sni_pad;
    let round_pad = 31 - ((base_len - 1) % 32);
    out.resize(out.len() + sni_pad + round_pad, 0u8);
    Some(out)
}

/// The HPKE info string (RFC 9849 §6.1): "tls ech" || 0x00 || `ECHConfig`.
pub fn hpke_info(cfg: &EchConfig) -> Vec<u8> {
    let mut info = Vec::with_capacity(8 + cfg.raw.len());
    info.extend_from_slice(b"tls ech");
    info.push(0x00);
    info.extend_from_slice(&cfg.raw);
    info
}

/// Encrypt `EncodedClientHelloInner` for the outer ECH extension
/// (RFC 9849 §6.1.1).  `outer_aad` is the serialized `ClientHelloOuterAAD`
/// (outer hello body with the ECH payload zeroed).  Returns
/// (enc, payload); `payload.len()` == `inner_encoded.len()` + 16 (GCM tag).
pub fn seal_client_hello(
    cfg: &EchConfig,
    inner_encoded: &[u8],
    outer_aad: &[u8],
) -> ([u8; 1088], Vec<u8>) {
    let ctx = hpke::setup_base_s(&cfg.public_key, &hpke_info(cfg));
    let payload = ctx.seal(outer_aad, inner_encoded);
    (ctx.enc, payload)
}

//! SMART on FHIR — Backend Services profile (RFC 7523 + HL7 SMART v2).
//!
//! Implements the **SMART Backend Services** authorization flow for NexusAI OS:
//! a medical device OS that acts as an autonomous FHIR client (no browser, no
//! user interaction).  The flow:
//!
//! ```text
//! 1.  Register the device's P-256 public key with the FHIR server out-of-band.
//! 2.  Call `build_jwt_assertion()` to create a signed JWT client assertion.
//! 3.  POST the body returned by `build_token_request_body()` to the token
//!     endpoint (application/x-www-form-urlencoded, over HTTPS/TLS 1.3).
//! 4.  Parse the Bearer token with `parse_access_token()`.
//! 5.  Attach `Authorization: Bearer <token>` to all FHIR requests.
//! ```
//!
//! Remote FHIR servers get **ES384** with a `kid` (`build_jwt_es384`).  The
//! older builder signs **ES256** (P-256 ECDSA + SHA-256) or ML-DSA-65.
//! Both P-256 (`p256` crate) and SHA-256 (`sha2` crate) are already present in
//! the NexusAI OS dependency tree.  No new Cargo dependencies are required.
//!
//! EHR Launch / authorization-code flows are intentionally NOT implemented —
//! they require a browser redirect URI which bare-metal cannot provide.

#![allow(dead_code)]

extern crate alloc;
use alloc::vec::Vec;

// ─── Errors ────────────────────────────────────────────────────────────────────

/// Errors that can occur while building a SMART JWT assertion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SmartError {
    /// The supplied private key bytes are not a valid P-256 scalar.
    InvalidPrivateKey,
    /// The P-256 signing operation failed internally.
    SigningFailed,
    /// Claims struct contains a field value that is too long.
    ClaimsTooLong,
}

// ─── Base64url (no_std, no external dep) ──────────────────────────────────────

const BASE64URL_CHARS: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encode `bytes` as base64url **without padding** (RFC 4648 §5).
pub fn base64url_encode(bytes: &[u8]) -> Vec<u8> {
    let out_len = (bytes.len() * 4 + 2) / 3; // ceil(n * 4/3), no padding
    let mut out = Vec::with_capacity(out_len);

    let mut i = 0usize;
    while i + 3 <= bytes.len() {
        let b0 = bytes[i] as usize;
        let b1 = bytes[i + 1] as usize;
        let b2 = bytes[i + 2] as usize;
        out.push(BASE64URL_CHARS[(b0 >> 2) & 0x3F]);
        out.push(BASE64URL_CHARS[((b0 << 4) | (b1 >> 4)) & 0x3F]);
        out.push(BASE64URL_CHARS[((b1 << 2) | (b2 >> 6)) & 0x3F]);
        out.push(BASE64URL_CHARS[b2 & 0x3F]);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let b0 = bytes[i] as usize;
        out.push(BASE64URL_CHARS[(b0 >> 2) & 0x3F]);
        out.push(BASE64URL_CHARS[(b0 << 4) & 0x3F]);
    } else if rem == 2 {
        let b0 = bytes[i] as usize;
        let b1 = bytes[i + 1] as usize;
        out.push(BASE64URL_CHARS[(b0 >> 2) & 0x3F]);
        out.push(BASE64URL_CHARS[((b0 << 4) | (b1 >> 4)) & 0x3F]);
        out.push(BASE64URL_CHARS[(b1 << 2) & 0x3F]);
    }
    out
}

// ─── JWT claims ────────────────────────────────────────────────────────────────

/// Claims for a SMART Backend Services JWT client assertion (RFC 7523 §3).
///
/// Field semantics follow [HL7 SMART Backend Services §3.1]:
/// * `iss`  — client_id registered with the FHIR server.
/// * `sub`  — same as `iss` for client-credentials flow.
/// * `aud`  — token endpoint URL.
/// * `jti`  — unique nonce (UUID or random hex); must not repeat within 5 min.
/// * `exp`  — Unix timestamp (seconds) when this assertion expires; typically
///            `now + 300` (5 minutes) as recommended by the spec.
#[derive(Clone, Copy, Debug)]
pub struct SmartJwtClaims<'a> {
    /// Issuer — must equal the client_id registered at the FHIR server.
    pub iss: &'a str,
    /// Subject — must equal `iss` for Backend Services.
    pub sub: &'a str,
    /// Audience — the token endpoint URL of the FHIR authorisation server.
    pub aud: &'a str,
    /// JWT ID — unique nonce for replay prevention.
    pub jti: &'a str,
    /// Expiration time (Unix epoch, seconds).  Recommended: `now + 300`.
    pub exp: u64,
}

// ─── JWT builder ──────────────────────────────────────────────────────────────

/// Build a signed ES256 JWT client assertion for SMART Backend Services.
///
/// # Parameters
/// * `claims`           – JWT claims (see [`SmartJwtClaims`]).
/// * `private_key_bytes`– 32-byte P-256 private key scalar (big-endian).
///
/// # Returns
/// A `Vec<u8>` containing the ASCII JWT (`header.claims.signature`), or a
/// [`SmartError`] if the key is invalid.
///
/// # Wire example
/// ```text
/// POST /token HTTP/1.1
/// Content-Type: application/x-www-form-urlencoded
///
/// grant_type=client_credentials
/// &client_assertion_type=urn%3Aietf%3Aparams%3Aoauth%3Aclient-assertion-type%3Ajwt-bearer
/// &client_assertion=<JWT>
/// &scope=system%2FObservation.write
/// ```
pub fn build_jwt_assertion(
    claims: &SmartJwtClaims<'_>,
    private_key_bytes: &[u8; 32],
) -> Result<Vec<u8>, SmartError> {
    build_jwt_assertion_with_policy(
        claims,
        private_key_bytes,
        crate::kernel::crypto_policy::ALLOW_CLASSICAL,
    )
}

pub(crate) fn build_jwt_assertion_with_policy(
    claims: &SmartJwtClaims<'_>,
    private_key_bytes: &[u8; 32],
    allow_classical: bool,
) -> Result<Vec<u8>, SmartError> {
    // RFC 9964 registers ML-DSA-65 for JOSE. ES256 remains only for an
    // explicit legacy-migration build.
    let header_json: &[u8] = if allow_classical {
        b"{\"alg\":\"ES256\",\"typ\":\"JWT\"}"
    } else {
        b"{\"alg\":\"ML-DSA-65\",\"typ\":\"JWT\"}"
    };
    let header_b64 = base64url_encode(header_json);
    let claims_json = build_claims_json(claims);
    let claims_b64 = base64url_encode(&claims_json);
    let mut signing_input: Vec<u8> = Vec::with_capacity(header_b64.len() + 1 + claims_b64.len());
    signing_input.extend_from_slice(&header_b64);
    signing_input.push(b'.');
    signing_input.extend_from_slice(&claims_b64);

    let sig_b64 = if allow_classical {
        use p256::ecdsa::signature::hazmat::PrehashSigner as _;
        use p256::ecdsa::SigningKey;
        let digest: [u8; 32] = crate::kernel::crypto::sha256(&signing_input);
        let sk = SigningKey::from_bytes(private_key_bytes.into())
            .map_err(|_| SmartError::InvalidPrivateKey)?;
        let sig: p256::ecdsa::Signature = sk
            .sign_prehash(&digest)
            .map_err(|_| SmartError::SigningFailed)?;
        let sig_bytes: [u8; 64] = sig.to_bytes().into();
        base64url_encode(&sig_bytes)
    } else {
        let signature = crate::kernel::pqc_sig::sign_mldsa65(private_key_bytes, &signing_input);
        base64url_encode(&signature)
    };

    let mut jwt: Vec<u8> = Vec::with_capacity(signing_input.len() + 1 + sig_b64.len());
    jwt.extend_from_slice(&signing_input);
    jwt.push(b'.');
    jwt.extend_from_slice(&sig_b64);
    Ok(jwt)
}

// ── ES384 with a key id (2026-12-23) ────────────────────────────────────────
//
// SMART App Launch 2.x: a server must accept RS384 or ES384 and finds the
// registered key by the header's `kid`.  The two builders above send neither,
// so they reach no SMART server; the remote FHIR client (`med_remote_svc`)
// uses these.  Classical by the owner's decision of 2026-12-23, for servers
// an Admin entered only.

/// The registered half of an ES384 key.
pub struct Es384Public {
    x: Vec<u8>,
    y: Vec<u8>,
    /// RFC 7638 thumbprint, base64url: the `kid`.
    pub kid: alloc::string::String,
}

impl Es384Public {
    pub fn of(private: &[u8; 48]) -> Result<Self, SmartError> {
        let sk = p384::ecdsa::SigningKey::from_slice(private)
            .map_err(|_| SmartError::InvalidPrivateKey)?;
        let point = sk.verifying_key().to_sec1_point(false);
        let sec1 = point.as_bytes();
        let (Some(x), Some(y)) = (sec1.get(1..49), sec1.get(49..97)) else {
            return Err(SmartError::InvalidPrivateKey);
        };
        let (x, y) = (base64url_encode(x), base64url_encode(y));
        let mut canonical = b"{\"crv\":\"P-384\",\"kty\":\"EC\",\"x\":\"".to_vec();
        canonical.extend_from_slice(&x);
        canonical.extend_from_slice(b"\",\"y\":\"");
        canonical.extend_from_slice(&y);
        canonical.extend_from_slice(b"\"}");
        let kid = base64url_encode(&crate::kernel::crypto::sha256(&canonical));
        Ok(Self {
            x,
            y,
            kid: alloc::string::String::from_utf8(kid).unwrap_or_default(),
        })
    }

    /// The JWK Set a hospital registers.
    pub fn jwks(&self) -> alloc::string::String {
        let t = |v: &[u8]| alloc::string::String::from_utf8(v.to_vec()).unwrap_or_default();
        alloc::format!(
            "{{\"keys\":[{{\"kty\":\"EC\",\"crv\":\"P-384\",\"alg\":\"ES384\",\"use\":\"sig\",\"kid\":\"{}\",\"x\":\"{}\",\"y\":\"{}\"}}]}}",
            self.kid,
            t(&self.x),
            t(&self.y)
        )
    }
}

/// A SMART Backend Services client assertion signed with ES384.
pub fn build_jwt_es384(
    claims: &SmartJwtClaims<'_>,
    private: &[u8; 48],
) -> Result<Vec<u8>, SmartError> {
    use p384::ecdsa::signature::hazmat::PrehashSigner as _;
    use sha2::Digest as _;
    let public = Es384Public::of(private)?;
    let header = alloc::format!(
        "{{\"alg\":\"ES384\",\"typ\":\"JWT\",\"kid\":\"{}\"}}",
        public.kid
    );
    let mut jwt = base64url_encode(header.as_bytes());
    jwt.push(b'.');
    jwt.extend_from_slice(&base64url_encode(&build_claims_json(claims)));
    let digest: [u8; 48] = sha2::Sha384::digest(&jwt).into();
    let sk =
        p384::ecdsa::SigningKey::from_slice(private).map_err(|_| SmartError::InvalidPrivateKey)?;
    let sig: p384::ecdsa::Signature = sk
        .sign_prehash(&digest)
        .map_err(|_| SmartError::SigningFailed)?;
    jwt.push(b'.');
    jwt.extend_from_slice(&base64url_encode(&sig.to_bytes()));
    Ok(jwt)
}

/// Serialise [`SmartJwtClaims`] to a compact JSON byte vector.
fn build_claims_json(c: &SmartJwtClaims<'_>) -> Vec<u8> {
    let mut v: Vec<u8> = Vec::new();
    v.extend_from_slice(b"{\"iss\":\"");
    json_escape_into(&mut v, c.iss.as_bytes());
    v.extend_from_slice(b"\",\"sub\":\"");
    json_escape_into(&mut v, c.sub.as_bytes());
    v.extend_from_slice(b"\",\"aud\":\"");
    json_escape_into(&mut v, c.aud.as_bytes());
    v.extend_from_slice(b"\",\"jti\":\"");
    json_escape_into(&mut v, c.jti.as_bytes());
    v.extend_from_slice(b"\",\"exp\":");
    write_u64_into(&mut v, c.exp);
    v.push(b'}');
    v
}

// ─── Token request ────────────────────────────────────────────────────────────

/// Parameters for building a SMART token-endpoint POST body.
#[derive(Clone, Copy, Debug)]
pub struct SmartTokenRequest<'a> {
    /// FHIR `scope` string, e.g. `"system/Observation.write"`.
    pub scope: &'a str,
}

/// Build an `application/x-www-form-urlencoded` body for the SMART Backend
/// Services token endpoint (RFC 7523 §2.2).
///
/// POST this to the FHIR server's token endpoint over HTTPS.
///
/// # Parameters
/// * `assertion` – the JWT returned by [`build_jwt_assertion`].
/// * `req`       – token request parameters.
///
/// # Returns
/// A URL-encoded POST body ready to send.  Concatenate an HTTP request like:
/// ```text
/// POST <token_endpoint> HTTP/1.1\r\n
/// Content-Type: application/x-www-form-urlencoded\r\n
/// Content-Length: <len>\r\n
/// \r\n
/// <body>
/// ```
pub fn build_token_request_body(assertion: &[u8], req: &SmartTokenRequest<'_>) -> Vec<u8> {
    let mut body: Vec<u8> = Vec::new();

    // grant_type: SMART Backend Services fixes `client_credentials`; the JWT
    // is the CLIENT's proof, not the grant.  Until 2026-12-23 this sent
    // RFC 7523's jwt-bearer grant, which a SMART server refuses.
    body.extend_from_slice(b"grant_type=client_credentials");

    // client_assertion_type (fixed)
    body.extend_from_slice(
        b"&client_assertion_type=urn%3Aietf%3Aparams%3Aoauth%3Aclient-assertion-type%3Ajwt-bearer",
    );

    // client_assertion — the JWT (only base64url chars + '.', all URL-safe)
    body.extend_from_slice(b"&client_assertion=");
    body.extend_from_slice(assertion);

    // scope — percent-encode forward slashes and dots for safety
    body.extend_from_slice(b"&scope=");
    percent_encode_into(&mut body, req.scope.as_bytes());

    body
}

// ─── Token response parser ────────────────────────────────────────────────────

/// Extract the `access_token` string from a SMART token-endpoint JSON response.
///
/// Returns a reference into `json` pointing at the raw token value (no alloc).
/// Returns `None` if the field is absent or the response is not valid JSON.
///
/// # Example JSON
/// ```json
/// {"access_token":"eyJ...","token_type":"Bearer","expires_in":300}
/// ```
pub fn parse_access_token<'a>(json: &'a [u8]) -> Option<&'a str> {
    crate::kernel::fhir::find_str_field(json, "access_token")
}

/// Extract the `token_type` field (should equal `"Bearer"`).
pub fn parse_token_type<'a>(json: &'a [u8]) -> Option<&'a str> {
    crate::kernel::fhir::find_str_field(json, "token_type")
}

/// Extract `expires_in` as a raw string (ASCII decimal seconds).
pub fn parse_expires_in<'a>(json: &'a [u8]) -> Option<u32> {
    // `expires_in` is a number, not a quoted string — find the raw value.
    let key = b"\"expires_in\":";
    let pos = json.windows(key.len()).position(|w| w == key)?;
    let rest = &json[pos + key.len()..];
    // Skip whitespace
    let rest = rest
        .iter()
        .position(|&b| b != b' ' && b != b'\t')
        .map(|i| &rest[i..])?;
    // Read digits
    let end = rest
        .iter()
        .position(|&b| !b.is_ascii_digit())
        .unwrap_or(rest.len());
    let digits = &rest[..end];
    if digits.is_empty() {
        return None;
    }
    let mut n: u32 = 0;
    for &d in digits {
        n = n.saturating_mul(10).saturating_add((d - b'0') as u32);
    }
    Some(n)
}

// ─── Authorization header builder ────────────────────────────────────────────

/// Build the `Authorization` HTTP header value for a Bearer token.
///
/// The returned `Vec<u8>` is the header value only (not the header name).
/// Append it to your HTTP request as:
/// ```text
/// Authorization: <returned value>\r\n
/// ```
pub fn bearer_header(access_token: &[u8]) -> Vec<u8> {
    let mut h: Vec<u8> = Vec::with_capacity(7 + access_token.len());
    h.extend_from_slice(b"Bearer ");
    h.extend_from_slice(access_token);
    h
}

// ─── Helpers ──────────────────────────────────────────────────────────────────

/// Write a `u64` as ASCII decimal digits into `buf`.
fn write_u64_into(buf: &mut Vec<u8>, mut n: u64) {
    if n == 0 {
        buf.push(b'0');
        return;
    }
    let start = buf.len();
    while n > 0 {
        buf.push(b'0' + (n % 10) as u8);
        n /= 10;
    }
    buf[start..].reverse();
}

/// JSON-escape `src` and append to `dst` (only escapes `"` and `\`).
fn json_escape_into(dst: &mut Vec<u8>, src: &[u8]) {
    for &b in src {
        if b == b'"' || b == b'\\' {
            dst.push(b'\\');
        }
        dst.push(b);
    }
}

/// Percent-encode `src` into `dst`.  Characters in the unreserved set
/// (RFC 3986 §2.3: `A-Z a-z 0-9 - _ . ~`) are left as-is; everything else
/// is encoded as `%XX`.
fn percent_encode_into(dst: &mut Vec<u8>, src: &[u8]) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in src {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            dst.push(b);
        } else {
            dst.push(b'%');
            dst.push(HEX[(b >> 4) as usize]);
            dst.push(HEX[(b & 0x0F) as usize]);
        }
    }
}

// ─── Tests ────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_rfc_vectors() {
        // RFC 4648 §10 test vectors adapted for base64url without padding.
        assert_eq!(base64url_encode(b""), b"");
        assert_eq!(base64url_encode(b"f"), b"Zg");
        assert_eq!(base64url_encode(b"fo"), b"Zm8");
        assert_eq!(base64url_encode(b"foo"), b"Zm9v");
        assert_eq!(base64url_encode(b"foob"), b"Zm9vYg");
        assert_eq!(base64url_encode(b"fooba"), b"Zm9vYmE");
        assert_eq!(base64url_encode(b"foobar"), b"Zm9vYmFy");
    }

    #[test]
    fn base64url_no_plus_slash_padding() {
        // Ensure standard base64 chars '+' '/' '=' never appear.
        let out = base64url_encode(b"\xfb\xff\xfe");
        assert!(!out.contains(&b'+'));
        assert!(!out.contains(&b'/'));
        assert!(!out.contains(&b'='));
    }

    #[test]
    fn write_u64_zero() {
        let mut v = Vec::new();
        write_u64_into(&mut v, 0);
        assert_eq!(&v, b"0");
    }

    #[test]
    fn write_u64_large() {
        let mut v = Vec::new();
        write_u64_into(&mut v, 1_746_316_800u64);
        assert_eq!(&v, b"1746316800");
    }

    #[test]
    fn claims_json_roundtrip() {
        let c = SmartJwtClaims {
            iss: "client-abc",
            sub: "client-abc",
            aud: "https://fhir.example.com/token",
            jti: "nonce-0001",
            exp: 1_746_316_800,
        };
        let json = build_claims_json(&c);
        let s = core::str::from_utf8(&json).unwrap();
        assert!(s.contains("\"iss\":\"client-abc\""));
        assert!(s.contains("\"aud\":\"https://fhir.example.com/token\""));
        assert!(s.contains("\"exp\":1746316800"));
    }

    #[test]
    fn token_request_body_contains_fields() {
        let assertion = b"hdr.clm.sig";
        let req = SmartTokenRequest {
            scope: "system/Observation.write",
        };
        let body = build_token_request_body(assertion, &req);
        let s = core::str::from_utf8(&body).unwrap();
        // SMART Backend Services; `jwt-bearer` is the assertion's type, not
        // the grant (corrected 2026-12-23).
        assert!(s.starts_with("grant_type=client_credentials&"));
        assert!(s.contains("client_assertion=hdr.clm.sig"));
        assert!(s.contains("scope=system"));
    }

    #[test]
    fn parse_access_token_happy_path() {
        let resp = br#"{"access_token":"eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9","token_type":"Bearer","expires_in":300}"#;
        let tok = parse_access_token(resp).unwrap();
        assert_eq!(tok, "eyJ0eXAiOiJKV1QiLCJhbGciOiJFUzI1NiJ9");
    }

    #[test]
    fn parse_expires_in_happy_path() {
        let resp = br#"{"access_token":"tok","expires_in":300}"#;
        assert_eq!(parse_expires_in(resp), Some(300));
    }

    #[test]
    fn bearer_header_format() {
        let h = bearer_header(b"mytoken");
        assert_eq!(&h, b"Bearer mytoken");
    }

    #[test]
    fn build_jwt_assertion_produces_three_parts() {
        // Use a known all-zero key (invalid for real use, valid for structure test).
        let key = [0u8; 32];
        let claims = SmartJwtClaims {
            iss: "device-001",
            sub: "device-001",
            aud: "https://fhir.example.com/token",
            jti: "jti-test",
            exp: 1_746_316_800,
        };
        // A zero key IS a valid non-zero scalar in p256 only if it maps to a valid point.
        // Use a deterministic non-zero key instead.
        let mut key2 = [0u8; 32];
        key2[31] = 1;
        let result = build_jwt_assertion(&claims, &key2);
        match result {
            Ok(jwt) => {
                let parts: Vec<_> = jwt.split(|&b| b == b'.').collect();
                assert_eq!(parts.len(), 3, "JWT must have exactly 3 parts");
                // All parts must be non-empty base64url
                for part in &parts {
                    assert!(!part.is_empty());
                    assert!(part
                        .iter()
                        .all(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
                }
            }
            Err(SmartError::InvalidPrivateKey) => {
                // Scalar value 1 should be valid; fail the test if not.
                panic!("key2=[..1] should be a valid P-256 scalar");
            }
            Err(e) => panic!("unexpected error: {:?}", e),
        }
    }

    #[test]
    fn jwt_uses_mldsa65_by_default_and_es256_only_for_migration() {
        let key = [7u8; 32];
        let claims = SmartJwtClaims {
            iss: "device-001",
            sub: "device-001",
            aud: "https://fhir.example.com/token",
            jti: "jti-test",
            exp: 1_746_316_800,
        };
        let jwt = build_jwt_assertion(&claims, &key).unwrap();
        let mldsa_header = base64url_encode(b"{\"alg\":\"ML-DSA-65\",\"typ\":\"JWT\"}");
        assert!(jwt.starts_with(&mldsa_header));
        let legacy = build_jwt_assertion_with_policy(&claims, &key, true).unwrap();
        let es256_header = base64url_encode(b"{\"alg\":\"ES256\",\"typ\":\"JWT\"}");
        assert!(legacy.starts_with(&es256_header));
    }
}

#[cfg(test)]
mod es384_tests {
    use super::*;

    #[test]
    fn es384_assertion_verifies_and_names_the_registered_key() {
        use p384::ecdsa::signature::hazmat::PrehashVerifier as _;
        use sha2::Digest as _;
        let key = [7u8; 48];
        let claims = SmartJwtClaims {
            iss: "nexus-1",
            sub: "nexus-1",
            aud: "https://fhir.example/token",
            jti: "00ff",
            exp: 1_800_000_000,
        };
        let jwt = build_jwt_es384(&claims, &key).unwrap();
        let parts: Vec<&[u8]> = jwt.split(|b| *b == b'.').collect();
        assert_eq!(parts.len(), 3);
        let signed = jwt.len() - parts[2].len() - 1;
        let digest: [u8; 48] = sha2::Sha384::digest(&jwt[..signed]).into();
        // base64url back to bytes, by search over the public alphabet.
        let mut sig = Vec::new();
        for q in parts[2].chunks(4) {
            let mut v = 0u32;
            for c in q {
                v = (v << 6) | BASE64URL_CHARS.iter().position(|x| x == c).unwrap() as u32;
            }
            assert_eq!(q.len(), 4);
            sig.extend_from_slice(&v.to_be_bytes()[1..]);
        }
        assert_eq!(sig.len(), 96);
        let vk = *p384::ecdsa::SigningKey::from_slice(&key)
            .unwrap()
            .verifying_key();
        let sig = p384::ecdsa::Signature::from_slice(&sig).unwrap();
        assert!(vk.verify_prehash(&digest, &sig).is_ok());

        let public = Es384Public::of(&key).unwrap();
        assert_eq!(public.kid.len(), 43);
        assert!(public.jwks().contains(&public.kid));
        assert_eq!(
            parts[0],
            base64url_encode(
                alloc::format!(
                    "{{\"alg\":\"ES384\",\"typ\":\"JWT\",\"kid\":\"{}\"}}",
                    public.kid
                )
                .as_bytes()
            )
        );
        assert!(matches!(
            build_jwt_es384(&claims, &[0u8; 48]),
            Err(SmartError::InvalidPrivateKey)
        ));
    }

    #[test]
    fn the_token_request_uses_the_client_credentials_grant() {
        let body = build_token_request_body(
            b"a.b.c",
            &SmartTokenRequest {
                scope: "system/Patient.read",
            },
        );
        assert!(body.starts_with(b"grant_type=client_credentials&client_assertion_type="));
    }
}

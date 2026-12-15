# `smart_auth` — SMART on FHIR Backend Services authorization (JWT client assertions)

- **Source:** `micropython_port/smart_auth.py`
- **Import:** `import smart_auth`
- **Native FFI:** `_smart_auth` (bridges the `nexusai_smart_*` kernel externs in `src/kernel/python.rs`)
- **Category:** Medical protocols

## Overview

`smart_auth` implements the client side of the **SMART on FHIR Backend Services**
authorization profile (RFC 7523 + HL7 SMART v2) for a NexusAI OS device acting as
an autonomous FHIR client — no browser, no user interaction. It wraps the kernel's
`smart_auth` module (`src/kernel/smart_auth.rs`): builds an ES256-signed JWT client
assertion, serializes the OAuth2 token-request body, and parses the token-endpoint
JSON response. Only the Backend Services flow is supported; EHR Launch /
authorization-code flows are intentionally not implemented (they require a browser
redirect URI). All crypto runs in-kernel (`p256` + `sha2`, no external dependency).
The FFI entry points are gated behind the `smart-on-fhir` Cargo feature (part of
the `medical-device` bundle); on images built without it the FFI stubs return
failure and the parse helpers return `None`. Sign algorithm is fixed to **ES256**
(P-256 ECDSA + SHA-256, low-S normalized, raw r‖s signature).

## Constants and module variables

None.

## Functions

### `build_jwt_assertion(iss, sub, aud, jti, exp, private_key_bytes)`

- **Signature:** `build_jwt_assertion(iss, sub, aud, jti, exp, private_key_bytes)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `iss` | str / bytes / bytearray | — | `iss` claim: client ID of the registered device (e.g. `"device-myapp"`). Coerced to UTF-8 bytes. |
  | `sub` | str / bytes / bytearray | — | `sub` claim: must equal `iss` for SMART Backend Services. Coerced to UTF-8 bytes. |
  | `aud` | str / bytes / bytearray | — | `aud` claim: the FHIR server's token endpoint URL. Coerced to UTF-8 bytes. |
  | `jti` | str / bytes / bytearray | — | `jti` claim: unique JWT ID (nonce) for replay protection. Coerced to UTF-8 bytes. |
  | `exp` | int | — | `exp` claim: expiration time as a Unix epoch **seconds** integer; `int(exp)` is applied, so floats/strings coercible to int are accepted. |
  | `private_key_bytes` | bytes (or buffer coercible via `bytes()`) | — | P-256 private key scalar, exactly **32 bytes**, big-endian. |

- **Returns:** `bytes` — the ASCII JWT, `base64url(header) + "." + base64url(claims) + "." + base64url(signature)`, header fixed to `{"alg":"ES256","typ":"JWT"}`.
- **Errors:** raises `ValueError` if `private_key_bytes` is not exactly 32 bytes. If the FFI call fails (invalid key scalar, non-UTF-8 claims, or a non-`smart-on-fhir` image), the underlying `_smart_auth` call returns `None` — i.e. the return value is `None` rather than an exception.
- Note: FFI bridge; the private-key length check happens in Python before the native call, but scalar validity is only checked in-kernel.

### `build_token_request_body(assertion, scope)`

- **Signature:** `build_token_request_body(assertion, scope)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `assertion` | str / bytes / bytearray | — | The JWT from `build_jwt_assertion`. Coerced to UTF-8 bytes. |
  | `scope` | str / bytes / bytearray | — | SMART scope string, e.g. `"system/Observation.read"`; percent-encoded (slashes, dots escaped) into the body. Coerced to UTF-8 bytes. |

- **Returns:** `bytes` — an `application/x-www-form-urlencoded` body with fixed `grant_type=urn:ietf:params:oauth:grant-type:jwt-bearer`, `client_assertion_type=urn:ietf:params:oauth:client-assertion-type:jwt-bearer`, `client_assertion=<assertion>`, and `scope=<scope>`.
- **Errors:** no exception on FFI failure; returns `None` if the kernel call fails (e.g. non-UTF-8 input or a non-`smart-on-fhir` image).
- Note: FFI bridge; body construction is pure kernel-side string assembly.

### `parse_access_token(json_body)`

- **Signature:** `parse_access_token(json_body)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `json_body` | str / bytes / bytearray | — | JSON token-endpoint response, e.g. `{"access_token":"eyJ...","token_type":"Bearer","expires_in":300}`. Coerced to bytes. |

- **Returns:** `str` — the `access_token` field value, or `None` if the field is absent or the response is not valid JSON.
- **Errors:** none raised; `None` is the not-found sentinel (the FFI returns `None` on any parse failure).
- Note: FFI bridge; converts the kernel-returned bytes to text via the shim's `_to_text` (byte-by-byte `chr()` mapping, not strict UTF-8 decoding).

### `parse_token_type(json_body)`

- **Signature:** `parse_token_type(json_body)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `json_body` | str / bytes / bytearray | — | JSON token-endpoint response. Coerced to bytes. |

- **Returns:** `str` — the `token_type` field value (expected `"Bearer"`), or `None` if absent/invalid JSON.
- **Errors:** none raised; `None` is the not-found sentinel.
- Note: FFI bridge; same `_to_text` conversion as `parse_access_token`.

### `parse_expires_in(json_body)`

- **Signature:** `parse_expires_in(json_body)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `json_body` | str / bytes / bytearray | — | JSON token-endpoint response. Coerced to bytes. |

- **Returns:** `int` — the `expires_in` value in **seconds** (kernel `u32`), or `None` if the field is absent, is not a decimal number, or the JSON is invalid. Note the shim returns the FFI result unwrapped — `None` here, not `-1` (the native `_smart_auth` binding already maps the kernel's `-1` to `None`).
- **Errors:** none raised.
- Note: FFI bridge; `expires_in` is parsed as a raw (unquoted) JSON number.

## Classes

None.

## Example

Backend Services token acquisition (device registers its P-256 public key with the
FHIR server out-of-band beforehand):

```python
import smart_auth

assertion = smart_auth.build_jwt_assertion(
    iss="device-myapp",
    sub="device-myapp",
    aud="https://ehr.example.com/oauth/token",
    jti="nonce-0001",
    exp=1893456000,          # Unix epoch seconds
    private_key_bytes=key32,  # exactly 32 bytes, P-256 scalar
)
if assertion is None:
    raise RuntimeError("JWT build failed")

body = smart_auth.build_token_request_body(
    assertion, "system/Patient.read")
# POST body to the token endpoint over HTTPS (Content-Type:
# application/x-www-form-urlencoded), then parse the response:

token = smart_auth.parse_access_token(resp_json)
if token is not None:
    header = "Authorization: Bearer " + token
```

MicroPython-vs-CPython notes: input coercion is lenient (any buffer/string is
accepted and converted to bytes), the builders return `bytes` (not `str`), and the
parse helpers return `None` on any failure rather than raising `json.JSONDecodeError`
or `KeyError` as a CPython `json`-based equivalent would.

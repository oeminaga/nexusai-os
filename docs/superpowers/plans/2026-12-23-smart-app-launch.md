# SMART App Launch (paths 1 to 3) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The FHIR listener publishes SMART settings and checks access tokens from the hospital's authorization server, together with the client certificate, on every patient-data request.

**Architecture:** Three pure leaf files hold all decisions: a strict JSON reader, the SMART rules, and the signature check. One glue file owns the installed settings file, the clock and the audit rows. `fhir_uscore_svc::answer` calls the glue once, before any store is read.

**Tech Stack:** Rust `no_std` + `alloc`; existing crates `p384`, `rsa`, `ml-dsa`, `sha2`; Python 3 for fixtures and the QEMU scenario. No new dependency.

**Spec:** `docs/superpowers/specs/2026-12-23-smart-app-launch-design.md` (approved 2026-12-23 with all four proposals). Read it first; its tables are the requirement.

## Global Constraints

- SMART is off by default. With SMART off and no installed file, existing listener tests pass unchanged.
- New code is behind the feature `smart-on-fhir`. A build with `fhir-r4` alone must still compile.
- Do not edit `smart_auth.rs`, `med_remote*.rs`, `tls_client.rs`, `https_client.rs` or `server_pin.rs`: other work is in progress there.
- Limits: file 32 KiB; token 8 KiB; 1 to 4 keys; 1 to 16 clients; 1 to 4 certificates each; `max_token_seconds` 60 to 3600; clock tolerance 60 s; `seq` up to 2^53; RSA 2048 to 4096 bits.
- Accepted `alg`: `RS256`, `RS384`, `ES384`, `ML-DSA-65`. Nothing else.
- Never log, print or audit a token, any part of one, `sub`, a name or a search value.
- Reply bodies are an `OperationOutcome` with fixed text and never say which check failed.
- Pure files: no `unsafe`, no indexing that can panic, no clock, no file access.
- Comments explain why, and carry the date.
- Never write "certified", "conformant" or that the device provides SMART App Launch by itself.
- Stage files by name; `state/flash/flash-manifest.json` is not ours. Commit messages end with `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`.

## Review Focus

1. **Lower-case scheme** (`authorization: bearer ...`): accepted, as HTTP schemes ignore case. (Task 3)
2. **A token claim this design does not use holds a fraction or a nested object**, as real servers send: the token is still accepted. (Tasks 1 and 3)
3. **One connection stays open past the token's expiry:** the next request gets 401, not the earlier answer. (Task 7)
4. **The hospital changes its key:** old and new tokens both work while both keys are in the file, and only the new one after the next load. (Tasks 3 and 7)
5. **A listed client uses `POST <Type>/_search` or an encoded query to avoid the token:** same rule as GET. (Tasks 5 and 7)

## Files

| File | Responsibility |
|---|---|
| `src/kernel/smart_json.rs` (new) | Strict JSON reader with exact integers |
| `src/kernel/smart_rs.rs` (new) | Settings file, discovery document, decision table, token claims, scopes |
| `src/kernel/smart_sig.rs` (new) | One signature check over a pinned key |
| `src/kernel/smart_rs_svc.rs` (new) | Installed file, switches' effect, clock, audit and log rows |
| `src/kernel/https.rs` | Certificate fingerprint on `HttpRequest`; wiping used request bytes |
| `src/kernel/fhir_uscore.rs` | `needs`: types and rights a request asks for |
| `src/kernel/fhir_uscore_svc.rs`, `fhir.rs` | The gate; discovery route; capability text |
| `src/kernel/med_chan.rs`, `med_chan_svc.rs`, `cli.rs`, `fs_write_policy.rs` | Switches, verbs, write protection |
| `tests/fixtures/smart/` (new) | Keys, tokens and files from a script |
| `tools/medical_test_env/smart_e2e.py` (new) | QEMU scenario |

## Before Task 1

- [ ] Run `git status --short src tests`. If `src/kernel/fhir_uscore.rs` or `tests/kernel_unit_tests.rs` still has another session's edits, stop and ask the owner. Do not commit or stash them.
- [ ] Work in a separate worktree from the commit that contains those edits.
- [ ] Baseline: `cargo test --locked --target host-tuple --test kernel_unit_tests` and `--test medical_gui_tests`. Write down any failure that exists already.

Host test command below, called **HT**: `cargo test --locked --target host-tuple --test kernel_unit_tests smart_`

Kernel check, called **KC**: `cargo check --target aarch64-unknown-none --no-default-features --features medical-device`, then the same with `--features fhir-r4`.

---

### Task 1: Strict JSON reader

**Files:** Create `src/kernel/smart_json.rs`. Modify `src/kernel/mod.rs`, `tests/kernel_unit_tests.rs` (mount with `#[path]`). Tests inline.

**Interfaces, produces:**

```rust
pub enum Value { Null, Bool(bool), Int(i64), Other, Str(String), Arr(Vec<Value>), Obj(Vec<(String, Value)>) }
pub struct Bad;
pub fn parse(input: &[u8]) -> Result<Value, Bad>;
impl Value {
    pub fn get(&self, key: &str) -> Option<&Value>;
    pub fn as_str(&self) -> Option<&str>;
    pub fn as_int(&self) -> Option<i64>;
    pub fn as_arr(&self) -> Option<&[Value]>;
    pub fn as_obj(&self) -> Option<&[(String, Value)]>;
}
```

`Other` is a valid number that is not a whole `i64` (a fraction, an exponent, too large). It lets an unused claim hold one while `as_int` returns `None` for it.

- [ ] **Step 1: Write failing tests**
  - `smart_json_keeps_unix_seconds_exact`: `{"exp":1798041601}` gives `Int(1798041601)`; `9007199254740993` is exact.
  - `smart_json_fraction_is_other`: `1.5`, `1e3` and `99999999999999999999` give `Other`.
  - `smart_json_refuses_repeated_key`: `{"a":1,"a":2}`, also nested, and `{"a":1,"\u0061":2}`.
  - `smart_json_refuses`: trailing data, `01`, a raw control character in a string, a lone surrogate, invalid UTF-8, depth 9. Depth 8 is accepted.
- [ ] **Step 2:** Run HT. Expected: compile failure, `parse` not found.
- [ ] **Step 3:** Implement. Compare keys after decoding escapes.
- [ ] **Step 4:** Run HT. Expected: all pass. Run KC. Expected: no errors.
- [ ] **Step 5:** Commit `smart: strict JSON reader with exact integers`.

### Task 2: Settings file, discovery document and decision table

**Files:** Create `src/kernel/smart_rs.rs`. Modify `mod.rs`, `tests/kernel_unit_tests.rs`. Tests inline.

**Interfaces, consumes:** `smart_json::{parse, Value}`. **Produces:**

```rust
pub const CONF_MAX: usize = 32 * 1024;
pub enum Alg { Rs256, Rs384, Es384, MlDsa65 }
pub enum PubKey { Rsa { n: Vec<u8>, e: Vec<u8> }, P384 { x: [u8; 48], y: [u8; 48] }, MlDsa65(Vec<u8>) }
pub struct Key { pub kid: String, pub alg: Alg, pub key: PubKey }
pub struct Client { pub id: String, pub certs: Vec<[u8; 32]> }
pub struct Conf { pub seq: u64, pub base_url: String, pub issuer: String,
    pub authorization_endpoint: Option<String>, pub token_endpoint: String,
    pub capabilities: Vec<String>, pub grants: Vec<String>,
    pub max_token_seconds: u32, pub keys: Vec<Key>, pub clients: Vec<Client> }
pub enum ConfError { /* SM01..SM10 */ }
impl ConfError { pub fn code(&self) -> &'static str; pub fn message(&self) -> &'static str; }
pub fn parse_conf(body: &[u8]) -> Result<Conf, ConfError>;
impl Conf { pub fn client_of(&self, cert: &[u8; 32]) -> Option<usize>; }
pub fn discovery(c: &Conf) -> Vec<u8>;
pub fn base64url_decode(s: &[u8]) -> Option<Vec<u8>>;   // strict: no padding, no spare bits

pub enum FileState<'a> { None, Valid(&'a Conf), Damaged }
pub enum Gate { CertOnly, Token(usize), Refuse(Reason) }   // usize = client index
pub fn gate(on: bool, only: bool, file: &FileState<'_>, cert: &[u8; 32]) -> Gate;

pub enum Reason { Off, NotListed, NoFile, Damaged, NoClock, NoToken, Malformed, Alg, Key,
    Signature, Issuer, Audience, Time, Client, Binding, Scope }
impl Reason {
    pub fn resource(self) -> &'static str;          // "fhir/smart/<kebab-case name>"
    pub fn status(self) -> u16;                     // 401 | 403 | 503
    pub fn challenge(self) -> Option<&'static str>; // WWW-Authenticate
}
```

Key fields in the file: RSA `n`, `e`; ES384 `x`, `y`; ML-DSA-65 `pub` (1952 bytes). All base64url. Refusal codes: `SM01` size or JSON, `SM02` format, `SM03` unknown or missing key, `SM04` address, `SM05` capability or grant, `SM06` number out of range, `SM07` signing key, `SM08` client, `SM09` certificate, `SM10` `seq`.

Addresses must start with `https://`, hold printable ASCII without `"`, `\`, space, `?` or `#`, be at most 256 bytes and not end with `/`. A client `id` is 1 to 64 characters of `[A-Za-z0-9._-]`.

- [ ] **Step 1: Write failing tests**
  - `smart_conf_accepts_the_design_example`: the spec's JSON with real key bytes.
  - `smart_conf_refuses`: a table of one-field changes with the expected code. Cover every limit on both sides, each excluded capability (`permission-patient`, `context-ehr-patient`, `sso-openid-connect`, `client-public`), the same certificate under two clients, a repeated `kid`, an RSA key of 2047 bits, `authorization_code` without its endpoint, and `launch-ehr` or `launch-standalone` without `authorization_code`.
  - `smart_discovery_document`: valid JSON; `code_challenge_methods_supported` is `["S256"]`; `authorization_endpoint` is absent for a file with only `client_credentials`; no client id, fingerprint or key in the bytes.
  - `smart_gate_table`: all rows of "Who needs a token", for a listed and an unlisted certificate, with `only` on and off. With SMART off, `only` changes nothing.
  - `smart_reason_replies`: `NoToken` is 401 `Bearer`; `Scope` is 403 `Bearer error="insufficient_scope"`; `Off` and `NotListed` are 403 with none; `NoFile`, `Damaged`, `NoClock` are 503 with none; all others are 401 `Bearer error="invalid_token"`.
- [ ] **Step 2:** Run HT. Expected: compile failure.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run HT and KC. Expected: pass.
- [ ] **Step 5:** Commit `smart: settings file, discovery document and who needs a token`.

### Task 3: Token claims and scopes

**Files:** Modify `src/kernel/smart_rs.rs`. Create `fuzz/fuzz_targets/smart_token.rs`; modify `fuzz/Cargo.toml` and the target list in `.github/workflows/fuzz-nightly.yml`.

**Interfaces, produces:**

```rust
pub const TOKEN_MAX: usize = 8 * 1024;
pub fn bearer<'a>(headers: &[(&'a [u8], &'a [u8])]) -> Result<&'a [u8], Reason>;
pub struct Scopes { /* private */ }
impl Scopes {
    pub fn parse(s: &str) -> Scopes;
    pub fn allows(&self, rtype: &str, search: bool) -> bool;
}
pub struct Grant { pub scopes: Scopes, pub sub: Option<String> }  // sub only when a user/ scope is present
pub fn check_token(conf: &Conf, client: usize, cert: &[u8; 32], token: &[u8], now: Option<u64>,
    verify: &dyn Fn(&Key, &[u8], &[u8]) -> bool) -> Result<Grant, Reason>;
```

Order inside `check_token`: clock, shape, header, key, signature, then claims in the order of the spec's table. No claim is read before `verify` returns true. The tests use a stub `verify` that returns a chosen result and counts calls.

- [ ] **Step 1: Write failing tests**
  - `smart_bearer_header`: `Bearer x`, `bearer x` accepted; none or another scheme gives `NoToken`; two headers, an empty value or over `TOKEN_MAX` gives `Malformed`.
  - `smart_token_accepts`: `aud` as string and as list; `client_id` only; `azp` only; `typ` absent, `at+jwt`, `application/at+jwt`, `JWT`; matching `cnf`; unused claims holding `1.5` and a nested object.
  - `smart_token_refuses`: one change each with its `Reason`. Rows: `alg` `none`, `HS256`, `ES256`; `alg` other than the key's; unknown or missing `kid`; `typ` `id+jwt`; each of `crit`, `jku`, `jwk`, `x5u`; two or four dots; padding; stub returns false; wrong `iss`; wrong `aud`; `aud` with an added `/`; missing `exp` or `iat`; fractional `exp`; client mismatch; `client_id` and `azp` that differ; wrong `cnf`; missing `scope`.
  - `smart_token_time_limits`: with tolerance 60, at `exp+59` accepted and `exp+60` refused; `iat` at now+60 accepted and now+61 refused; the same for `nbf`; lifetime of exactly `max_token_seconds` accepted and one more refused; `exp` below `iat` refused; `now = None` gives `NoClock`.
  - `smart_token_signature_first`: with a failing stub and a wrong issuer the result is `Signature`.
  - `smart_token_two_keys`: tokens under each of two `kid`s accepted; after removing the first key its token gives `Key`.
  - `smart_scopes`: `user/Patient.r` allows read, not search; `.s` the reverse; `.rs`, `.cruds`, `.read` and `.*` allow both; `system/*.rs` covers every type; `.sr`, `.c`, `patient/Patient.rs`, `user/Observation.rs?category=x`, `openid`, `user/patient.rs` allow nothing; two spaces between scopes are harmless.
- [ ] **Step 2:** Run HT. Expected: compile failure.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run HT and KC. Expected: pass.
- [ ] **Step 5:** Add the fuzz target: the first byte picks `parse_conf` or `check_token` with a stub that returns true. Run `cd fuzz && cargo fuzz run smart_token -- -max_total_time=60`. Expected: no crash. If `cargo fuzz` is not installed, run `cargo check --target host-tuple` and say so in the commit.
- [ ] **Step 6:** Commit `smart: token claims and scopes`.

### Task 4: Signature check and fixtures

**Files:** Create `src/kernel/smart_sig.rs`, `tests/fixtures/smart/make_fixtures.py` and its output. Modify `mod.rs`, `tests/kernel_unit_tests.rs`.

**Interfaces, consumes:** `smart_rs::{Key, PubKey, Alg}`, `pqc_sig::verify_mldsa65`. **Produces:** `pub fn verify(key: &Key, signed: &[u8], sig: &[u8]) -> bool;`

ES384 signatures are the raw 96 bytes `r || s`, not DER. RSA is PKCS#1 v1.5. Do not route through `verify_tls12_signature`: it takes DER signatures and a certificate.

- [ ] **Step 1:** Write `make_fixtures.py` with the `cryptography` package and `tools/` ML-DSA helpers as `tools/sign_config.py` uses them. It writes one valid token per algorithm, the matching `smart.conf`, and public keys. It never writes a private key. Fixed `iat` 1798041600, `exp` 1798041900. Commit only its output and the script.
- [ ] **Step 2: Write failing tests**
  - `smart_sig_accepts_each_algorithm`: the four fixture tokens pass `check_token` with the real `verify` at `now` 1798041700.
  - `smart_sig_refuses`: one flipped bit in header, payload and signature; a DER ES384 signature; an RS256 token under a key marked `RS384`; a signature one byte short; a P-384 point not on the curve.
- [ ] **Step 3:** Run HT. Expected: compile failure.
- [ ] **Step 4:** Implement.
- [ ] **Step 5:** Run HT and KC. Expected: pass.
- [ ] **Step 6:** Commit `smart: token signature check`.

### Task 5: Request fingerprint, wiping, and what a request needs

**Files:** Modify `src/kernel/https.rs` (`HttpRequest`, its constructor in `parse_http_request`, the dispatcher, `consume_request`), `src/kernel/fhir_uscore.rs`, and the eight `HttpRequest { .. }` literals in `tests/kernel_unit_tests.rs`.

**Interfaces, produces:**

```rust
// https.rs: Some only when the certificate is verified and the session is bound to it.
pub struct HttpRequest<'a> { /* existing fields */ pub client_fp: Option<[u8; 32]> }
// fhir_uscore.rs: (type, is_search). None when the target does not parse.
pub fn needs(target: &[u8]) -> Option<Vec<(Rt, bool)>>;
```

The TLS layer already keeps the certificate's SHA-256 in `client_identity[..32]`. That is the value `x5t#S256` uses. Set `client_fp` in the dispatcher after the existing identity checks, never in the parser.

- [ ] **Step 1: Write failing tests**
  - `smart_needs`: `/fhir/Patient/x` is `[(Patient, false)]`; `/fhir/Patient?name=a` is `[(Patient, true)]`; `Observation?_include=Observation:patient` adds `(Patient, false)`; the same with `_include` percent-encoded; `_revinclude=Provenance:target` adds `(Provenance, false)`; a `posted_search` target gives the same as its GET; an unknown parameter gives `None`.
  - `smart_request_bytes_are_wiped`: after `consume_request` with 10 of 30 bytes, bytes 20..30 of the buffer are zero and the first 20 are the kept ones. Extract the move into a small pure function if `HttpsConn` cannot be built in the test.
- [ ] **Step 2:** Run HT. Expected: compile failure.
- [ ] **Step 3:** Implement. `needs` uses `parse_target`, so it cannot disagree with `answer`.
- [ ] **Step 4:** Run the whole `kernel_unit_tests` crate and KC. Expected: no new failure.
- [ ] **Step 5:** Commit `fhir: request fingerprint, wiped request bytes, rights a request needs`.

### Task 6: Installed file, switches and console

**Files:** Create `src/kernel/smart_rs_svc.rs`. Modify `mod.rs`, `med_chan.rs`, `med_chan_svc.rs`, `cli.rs` (`handle_medstream_command`), `fs_write_policy.rs`, `fault.rs`, `tests/medical_gui_tests.rs`.

**Interfaces, consumes:** Tasks 2 to 5; `signed_conf::load_verified_with_cap`, `wallclock::now_unix_secs`. **Produces:**

```rust
// med_chan.rs: replaces the five-bool tuple and argument list
#[derive(Default)] pub struct Switches { pub mllp: bool, pub ieee11073: bool, pub dicom: bool,
    pub fhir: bool, pub agent: bool, pub smart: bool, pub smart_only: bool }
pub fn conf_render(s: &Switches) -> String;
pub fn conf_parse(text: &str) -> Option<Switches>;
// smart_rs_svc.rs
pub fn boot_restore();                                  // called from med_chan_svc::boot_restore
pub fn set_switch(only: bool, on: bool) -> Result<(), &'static str>;
pub fn load() -> Result<u64, String>;                   // new seq, or "SMxx: message"
pub fn remove() -> Result<(), &'static str>;
pub fn status_lines() -> Vec<String>;
pub fn discovery() -> Option<Vec<u8>>;                  // Some only when on and valid
pub fn oauth_addresses() -> Option<(Option<String>, String)>;   // authorize, token
pub enum Access { CertOnly, Granted { scopes: Scopes, client: usize } }
pub fn admit(req: &https::HttpRequest) -> Result<Access, Reason>;
pub fn refused(reason: Reason, client: Option<usize>);  // audit row, log line, last reason
```

Paths: upload `/var/nxsmart/incoming/smart.conf` and `.sig`; installed `/etc/agentic/medical/smart/smart.conf`; highest number `/etc/agentic/medical/smart/seq`.

- [ ] **Step 1: Write failing host tests** in `medical_gui_tests.rs`
  - Extend `medstream_conf_round_trip` to seven switches. A file with only the first three lines, and one with five, load with the rest off. A cut-short file gives `None`.
  - `smart_paths_are_protected`: the folder `/etc/agentic/medical/smart` is in the kernel-only write rule; agent writes to `/var/nxsmart` and below are refused; an operator may write there.
- [ ] **Step 2:** Run `cargo test --locked --target host-tuple --test medical_gui_tests medstream` and `... smart_`. Expected: compile failure.
- [ ] **Step 3:** Implement switches and write protection. Raise the 96-byte read buffer in `boot_restore` to 160.
- [ ] **Step 4:** Implement the glue.
  - `load`: verify the pair, parse, refuse a `seq` below the stored one with `SM10`, write `seq`, then the file. A power cut between the two leaves the old file in use and allows the same load again. Equal `seq` is allowed.
  - Any failure in `load` leaves the running state untouched. A `seq` file that exists but cannot be read refuses the load.
  - Boot: file not found is `None`; any other read or parse error is `Damaged`.
  - `admit`: no `client_fp` is `Reason::NotListed`. The rest is `gate`, `bearer`, `check_token` with `smart_sig::verify`.
  - `refused`: one `MED_STREAM` row, `Denied`, resource from `Reason::resource`, data = client index + 1, or 0.
  - Granted `user/` reads log the client `id` and the first 8 bytes in hex of SHA-256 over issuer, a newline and `sub`.
- [ ] **Step 5:** Console verbs, all with an Admin `--by` sign-in at the local console:
  `medstream enable|disable smart`, `medstream enable|disable smart-only`, `medstream smart load`, `medstream smart remove`.
  - Use `switch_origin(.., false, false)`, as `medstream agent` does, so agent origin is always refused, before the sign-in is read. The agent branch must not hold a sign-in question for these names.
  - Each change writes one `medstream` `ConfigChange` row with the same label form as today.
  - `remove` prints `medstream smart remove: ok - the listed clients can read with only their certificate again`.
  - `disable smart` with a file installed prints that listed clients stay refused, and that `smart-only` has no effect while SMART is off.
  - `medstream status` adds the lines from `status_lines()`: on or off, file `none|valid|damaged`, `seq`, issuer, key and client counts, last refusal.
- [ ] **Step 6:** Add `fault inject smart-no-clock|smart-clock-ok` (feature `fault-injection` only), which makes `admit` see no clock.
- [ ] **Step 7:** Run both host crates and KC. Expected: no new failure.
- [ ] **Step 8:** Commit `medstream: SMART settings file, switches and console verbs`.

### Task 7: Wire the gate, prove it in QEMU

**Files:** Modify `fhir_uscore_svc.rs` (`answer`, `respond`), `fhir.rs` (route, capability text). Create `tools/medical_test_env/smart_e2e.py`. Modify `provision.py`, `run_e2e.sh`, `Makefile`.

**Interfaces, consumes:** `smart_rs_svc::{admit, refused, discovery, oauth_addresses}`, `fhir_uscore::needs`. **Produces:** `fhir::set_smart_source(f: fn() -> Option<(Option<String>, String)>)`, so `fhir.rs` stays mountable in host tests.

- [ ] **Step 1: Write failing host tests**: `smart_capability_text`. Without a source the statement is byte for byte today's. With one, `rest.security` holds the service code `SMART-on-FHIR`, the `oauth-uris` extension with `token` and, if present, `authorize`, and no "SMART App Launch is not offered".
- [ ] **Step 2:** Run HT. Expected: compile failure.
- [ ] **Step 3:** Implement `answer` in this order: operator switch (unchanged), `admit`, `needs` against the scopes (any uncovered pair is `Reason::Scope`), then the stores. `needs` returning `None` goes on to the existing 400 or 404, which reads no store. `CertOnly` skips the scope check. `$validate` is not touched.
- [ ] **Step 4:** Register `GET /fhir/.well-known/smart-configuration` with `require_mtls: false` and scope 0. Content type `application/json`. 404 when `discovery()` is `None`.
- [ ] **Step 5:** Run HT and KC. Expected: pass. Build without `smart-on-fhir`: `answer` behaves as before.
- [ ] **Step 6: Write the scenario** `smart_e2e.py`, run by `E2E_SMART=1` with features `medical-device,lab-no-mfa,fault-injection,agentic-os`, and `make test-smart`. Reuse `Guest` and the sign-in from `medstream_e2e.py`. `provision.py` makes the hospital keys, a second client certificate that is not listed, and signs files with `tools/sign_config.py` in the `config` role for the upload path. Upload over SFTP. Checks:
  1. No file, SMART off: a certificate-only read is 200 and discovery is 404.
  2. A load with a bad signature is refused. A load without a sign-in is refused.
  3. Load, enable: discovery is 200 without a client certificate and holds the file's addresses.
  4. Listed client: no token 401; `user/` token 200; `system/` token 200; both over ES384, then RS256.
  5. Token of client A over client B's certificate: 401.
  6. `user/Observation.rs` on `Patient/<known id>` and `Patient/<unknown id>`: both 403 with equal bodies. The same with `_include=Observation:patient`: 403. The same search by `POST _search` without a token: 401.
  7. One open connection: 200, then 401 after the token has expired (lifetime 60 s, wait 125 s).
  8. Unlisted client: 200 with only its certificate; after `enable smart-only`: 403.
  9. `disable smart`: the listed client gets 403, the unlisted one 200.
  10. Upload a damaged file and load it: refused, and the old file still answers. A lower `seq`: refused `SM10`. Delete the upload folder: reads still work.
  11. Key change: load a file with both keys, both tokens 200; load one with the new key only, the old token gets 401.
  12. `fault inject smart-no-clock`: 503. Then `smart-clock-ok`: 200.
  13. `fault as-agent medstream disable smart-only`, `... smart load`, `... smart remove`: all refused.
  14. `medstream smart remove`: SMART on and no file gives 503; after `disable smart`, a certificate-only read is 200.
  15. No token, no 20-byte piece of one and no `sub` value appears in the serial log, `/var/log/audit.log`, `/var/log/console.log` or `/var/log/interaction.log`.
- [ ] **Step 7:** Run `make test-smart`. Expected: every check passes, exit 0.
- [ ] **Step 8:** Run `make test-medical-e2e` and `make test-medstream`. Expected: same result as the baseline.
- [ ] **Step 9:** Commit `fhir: tokens from the hospital's SMART server, checked with the certificate`.

### Task 8: Tokens from a real server

**Files:** Create `tools/fhir_check/keycloak.py`. Modify `Makefile` (`test-smart-keycloak`), `tests/kernel_unit_tests.rs`.

- [ ] **Step 1:** Add the environment-gated test `smart_external_token`: reads a `smart.conf` and a token from paths in `SMART_CONF` and `SMART_TOKEN` and a fingerprint from `SMART_CERT`, and runs `parse_conf` and `check_token` with the real `verify` at the host's current time. Without the variables it returns at once and prints that it was skipped.
- [ ] **Step 2:** `keycloak.py` starts a Keycloak image pinned by digest, creates a realm with an audience mapper for `base_url` and scopes `system/Patient.rs` and `user/Patient.rs`, gets one token by client credentials and one by authorization code with PKCE, writes the file from the realm's keys, and runs the test for both. It always removes the container. RS256 first, then ES384.
- [ ] **Step 3:** Run `make test-smart-keycloak`. Expected: both tokens accepted, and a token with one changed character refused. If a real token is refused, record the claim that differs and ask the owner before loosening a check.
- [ ] **Step 4:** Run `make test-fhir-validator` and `make test-fhir-inferno`. Expected: same result as before this branch.
- [ ] **Step 5:** Commit `smart: checked against tokens from Keycloak`.

### Task 9: Compliance and guides

**Files:** Modify `docs/compliance/UCF_CONTROLS.yaml`, `risks.yaml`, `RISK_TREATMENT_PLAN.md`, `CRYPTO_MODULE_STATEMENT.md`; `docs/development/medical-listeners.md`; `docs/ondevice_handbook/medical.md`; `AGENTS.md`; `tools/site/site_content.py`.

- [ ] **Step 1:** UCF: a new control in the `AC-` series, using the next free number, with `make test-smart` as evidence and status `partial` (no board run, no real hospital server). Update `AC-015`, which says SMART is not built.
- [ ] **Step 2:** Risks: add the token as a control to `R-041` and keep it open. Add the risk of a stolen hospital signing key or wrongly issued tokens, with the next free number.
- [ ] **Step 3:** Crypto statement: a scoped exception for RS256, RS384 and ES384 in `smart_sig.rs`, token verification only, owner decision 2026-12-23.
- [ ] **Step 4:** Guide: write, sign, load and remove the file; change a hospital key; the replies table; path 2's hospital-number lookup; what is not supported. Release note: an older OS turns all `medstream` switches off when it meets the new lines.
- [ ] **Step 5:** Replace the statements that there is no SMART support with "accepts access tokens from the hospital's SMART authorization server, QEMU-tested". Run `git grep -niE "smart app launch"` and check each hit.
- [ ] **Step 6:** Run `python3 tools/compliance/ucf_export.py --emit`, then `--check`. Rebuild the site with `tools/site/gen_site.py`. Run the handbook tests in `kernel_unit_tests`: the on-device handbook has almost no spare room.
- [ ] **Step 7:** Full pass: `cargo fmt --check`; `cargo clippy --target host-tuple --tests -- -D clippy::correctness`; `cargo test --locked --target host-tuple --tests`; `python3 tools/ci/check_dead_inline_tests.py`; `python3 tools/ci/lint_ratchet.py`. Expected: no failure that was not in the baseline.
- [ ] **Step 8:** Commit `docs: SMART tokens in the guide, controls and risk register`.

## Not proven by this plan

A real record system launch, a real hospital server, and any run on a board.

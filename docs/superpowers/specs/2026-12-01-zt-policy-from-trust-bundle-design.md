# Zero-trust client policy from the trust bundle — design

Date: 2026-12-01. Status: draft for owner approval.

## Intent

Today the board's zero-trust client policy (pinned client certificate
fingerprints, per-fingerprint scope masks, revoked fingerprints; `zt` verbs,
`src/kernel/tls.rs` + `src/kernel/session.rs`) comes from three SIGNED
manifest files in `/etc` (`zt_client_pins.bin`, `zt_client_revoked.bin`,
`zt_cert_scopes.bin`, `b"ZTRV"`-style envelopes) produced by a separate
offline provisioning toolchain. Meanwhile certsvc already issues a signed,
rollback-protected NXCB trust bundle per tenant/group that boards sync over
mTLS (`crates/nxcert-bundle`, `src/kernel/cert_bundle_svc.rs`).

Two consequences:

1. A client certificate revoked in certsvc is still accepted by the board's
   HTTPS / gRPC / FHIR / MLLP / DICOM / 11073 listeners: the bundle revokes by
   **serial**, `tls::client_identity_is_revoked` checks only the local
   **fingerprint** list.
2. Granting or revoking a client means a second signing key and a manual
   per-board install.

Goal: certsvc becomes the single authority for which clients may connect,
with what scopes, and which are revoked; boards apply it from the bundle they
already sync. (NIST SP 800-207 policy decision point = certsvc, policy
enforcement point = the board listeners.)

## Goals

- Bundle carries client policy: fingerprint → scope mask, and revoked
  fingerprints. The board enforces it on every protected listener.
- Bundle serial revocations also apply to client certificates (match the
  presented leaf's serial + issuer CA in the bundle).
- Revocation in certsvc reaches the board on the next sync and terminates live
  sessions of that identity (existing drift/revoke termination path).
- Local operator may only **tighten**: local revoke and local scope removal
  still work offline; nothing local can grant.
- Every policy change on the board is audited (bundle accept already audited;
  add per-apply counts and each local tighten row).

## Non-goals

- SSH key scopes (separate spec; follow-up #1 of the zero-trust review).
- Agent-as-principal policy, egress allowlist, attestation-gated issuance.
- Reworking scope bit assignments (existing `session::SCOPE_*` and
  `fhir::SCOPE_FHIR_*` bits are the vocabulary, carried as a u64).

## Anti-goals (failure even if it "works")

- Any path by which board-local state grants access certsvc did not sign.
- A bundle rollback (older seq) restoring a revoked client.
- A missing/expired bundle silently opening listeners (must fail closed for
  bundle-managed identities).
- Clinical listeners going dark because certsvc is unreachable while a valid,
  unexpired bundle is held.

## Decisions

### Precedence (owner delegated, decided: tighten-only)

Effective policy on the board:

```
allowed(fp)  = bundle_grants(fp) && !bundle_revoked(fp|serial)
                                 && !local_revoked(fp)
scope(fp)    = bundle_scope(fp) & !local_scope_removed(fp)
```

Rationale: emergency revocation must work during a certsvc outage; every grant
must trace to certsvc's two-person approval + audit chain (HIPAA/SOC 2);
effective policy can never exceed what certsvc signed.

When a verified bundle with a client-policy section is active, `zt add`,
`zt scope-set` (widening), `zt strict off`, `zt clear`, `zt rev-del`,
`zt rev-clear` are refused with a stable message naming the bundle. `zt
rev-add`, `zt scope-set` that only removes bits, and a new `zt scope-drop
<fp> <mask>` are accepted and persisted as a local **restriction** store.
Restrictions are kernel-written (no offline signing needed, because they can
only reduce trust) and audited.

Strict mode is implied on while bundle client policy is active.

### Approach (chosen: new bundle sections)

Considered:

1. **New NXCB body sections** (chosen): one signature, one rollback counter,
   one sync path, one fuzzed bounded parser.
2. Scopes as an X.509 extension in client certs: rights change = reissue,
   and revocation still needs the bundle — policy split in two.
3. certsvc signs the existing `zt` manifests and serves them separately:
   two formats, two refusal vocabularies, second sync path.

### Wire format

Bump magic to `NXCB0002` (v1 bodies stay parseable; a v1 bundle simply has
no client policy). Append to the body after `identities`:

```
clients: u16 n, n x (fp[32] sha256(cert DER), u64 scope_mask, u8 name_len, name)
revoked_fp: u16 n, n x fp[32]
```

Bounds (format.rs constants): `MAX_CLIENTS = 1024`, `MAX_REVOKED_FP = 4096`;
fingerprints unique within `clients` (duplicate → refusal); a fingerprint in
both lists → refusal. `MAX_FILE` re-checked (1024 × 73 B + 4096 × 32 B ≈
205 KiB plus existing content may exceed 256 KiB — builder to raise
`MAX_FILE` to 512 KiB if needed and update the fuzz target). New refusal
codes appended (never renumbered).

The signer signs the whole body, so the new sections need no new signature.

### Board apply

- `cert_bundle_svc` on accept (load or sync) publishes the client policy into
  the `tls`/`session` stores as a separate **bundle layer**; the legacy
  signed `/etc/zt_*.bin` manifests remain a fallback layer used only when no
  active bundle carries client policy (migration; removal is a later change).
- Revocation is checked at handshake against: bundle `revoked_fp`, bundle
  serial `revoked` (serial of the presented leaf, issued by a CA in the
  bundle's `ca` list), and local restrictions. On every accept, the existing
  live-session termination runs for newly revoked identities.
- Bundle expiry (`not_after`) or no valid bundle: bundle-managed client
  identities are denied (fail closed); `zt status` says why.
- Persistence: nothing new — the bundle is already persisted and restored at
  boot; the restriction store is `/etc/agentic/zt_restrict.conf`
  (kernel-written, `end`-terminated like `sources.conf`).

### certsvc

- Portal + API: register a client certificate fingerprint (or derive it from
  an issued cert) with a scope mask; changing scopes or revoking is a
  two-person approval, recorded on the tenant audit chain.
- Bundle encoder emits the new sections; re-verify with the real
  `nxcert-bundle` before storing (existing rule).
- Scope bit names shared through one table so portal labels match the kernel
  constants (builder decides where; a generated table with a drift check, like
  `gen_safety_signal_table.py`, is the house pattern).

## Constraints

- `nxcert-bundle` stays `no_std`, dependency-free, `forbid(unsafe_code)`.
- No secret leaves certsvc; fingerprints and scope masks are not secret but
  names may be PHI-adjacent — keep names short labels, never patient data.
- UCF: add/extend controls (AC zero-trust client authorization, CR revocation
  propagation) and regenerate the cross-walks with `ucf_export.py --emit`.
- Docs: rewrite `docs/security/ZERO_TRUST_USAGE.md` (already stale: it
  describes hand edits the kernel no longer allows).

## Testing

- Host: parser/encoder round trip, every new refusal, bounds, v1 still
  parses; precedence function as a pure leaf with an exhaustive truth table;
  fuzz target `cert_bundle` extended.
- QEMU: extend `make test-cert-bundle` — seq 1 grants a client (mTLS FHIR
  request succeeds), seq 2 revokes it by fingerprint (live session
  terminated, new handshake refused), seq 3 revokes by serial, local `zt
  rev-add` while offline, refused widening verbs, reboot restore.
- certsvc: integration matrix gains scope change + revoke approvals and
  bundle contents check.
- Board: none required beyond existing cert-sync gates; add a step to the
  pending G-gate list.

## Resolved after builder review (owner delegated these calls)

Supersedes anything above that conflicts.

1. **Expiry vs availability.** After `not_after`, the board keeps enforcing
   the last valid bundle's grants for a 7-day grace (build constant), with a
   console warning each hour and a `zt status` line; revocations always keep
   applying. After the grace, bundle-managed clients are denied. Why: a
   certsvc outage must not take clinical listeners down at once, but stale
   grants must not live forever.
2. **Client = fingerprint on the board; renewal handled in certsvc.** The
   board stays fingerprint-only (it already is). certsvc tracks a client
   record across renewals; a renewal with unchanged scopes moves the grant
   to the new fingerprint without a new approval (audited); any scope
   change or new client needs two-person approval.
3. **Bundle-managed = everything.** When the active bundle carries a client
   section, only its `clients` are allowed; legacy `/etc/zt_*.bin` pins and
   scopes are ignored (legacy revocations still apply — they can only
   tighten). Cutover is the moment certsvc first emits a client section; no
   board-side switch.
4. **Lifting a local restriction.** Only `zt unrestrict <fp>` at the local
   console, by a signed-in device user (password + TOTP via `user_store`),
   audited. A bundle never lifts it.
5. **Grants are two-person** in certsvc, like scope changes and revocations.
6. **No names on the board.** The wire carries a `u32 client_id` (certsvc
   record id) instead of a name; `zt status` and audit rows show the id.
   Wire entry becomes `fp[32], u64 scope_mask, u32 client_id` (44 B).
7. **One u64 scope namespace** (session bits 0-8, FHIR bits 16+) is the
   contract, emitted from one generated table with a drift check.

Factual corrections:

- **Board stores.** `session::MAX_CERT_SCOPE_POLICIES = 16` and
  `tls_pinfile::MAX_ENTRIES = 128` cannot hold a bundle. The bundle layer is
  a separate heap store (sorted by fingerprint, binary search), built on
  accept and swapped in atomically; the fixed legacy arrays stay as they are.
  Bounds: `MAX_CLIENTS = 1024`, `MAX_REVOKED_FP = 4096`; `MAX_FILE` → 512 KiB.
- **Domains.** `NXCB0002` also bumps `BUNDLE_DOMAIN` to `NXCB-BUNDLE-v2`
  (signer domain unchanged). Downgrade rule: once a v2 bundle is accepted,
  a v1 bundle is refused (`version-downgrade`), persisted with the state.
- **Serial revocation needs new handshake state.** The TLS session must keep
  the leaf's serial and issuer (hash of issuer DN) alongside
  `client_identity`; the revocation check matches serial only when that
  issuer is a CA in the bundle.
- **Verbs.** With bundle client policy active, every verb that edits the
  pin/scope/revoke stores (`add`, `del`, `clear`, `strict`, `scope-set`,
  `scope-del`, `scope-clear`, `rev-del`, `rev-clear`, `reload` of legacy
  grants) is refused. Allowed: `zt rev-add` and new `zt scope-drop <fp>
  <mask>` (write the restriction store), `zt unrestrict` (rule 4), and the
  read-only verbs. With no client policy, `zt` behaves as today.

## Left to the builder

- Exact refusal names/numbers, the restriction store layout, `MAX_FILE`
  value, where the shared scope table lives, migration ordering between the
  legacy manifests and the bundle layer.

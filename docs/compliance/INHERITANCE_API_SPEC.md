# Compliance Inheritance API — Specification

**UCF Control:** EVD-002.

**Frameworks:** SOC2 CC4.1 + CC4.2 + CC9.2 (vendor management),
ISO 27001 §9.1 + §9.2 + A.5.19–A.5.23 (supplier relationships),
HIPAA §164.308(b) (BAA), IEC 81001-5-1 §9.5.

**Status:** SPECIFICATION ONLY. SP-7 is the implementation workstream. This
document is the contract between the SP-3 evidence-emission API skeleton
(`src/kernel/compliance/`) and the future inheritance product.

---

## 1. Purpose

NexusAI OS customers — primarily hospital IT + security teams running
NexusAI as a deployed medical-device platform — must demonstrate to their
own auditors (SOC2, HITRUST, ISO 27001, internal security) that the
controls they "inherit" from NexusAI are in fact running. Without an
inheritance API, customers fall back to:

1. Asking for NexusAI's own SOC2 report (annual snapshot, not continuous).
2. Pen-testing NexusAI as if it were opaque (expensive, not gap-aware).
3. Re-implementing controls themselves (duplicates effort, drifts).

The inheritance API closes this gap by exposing **machine-readable,
signed evidence** for each customer-inheritable control on a
per-deployment basis. An auditor can pull the evidence pack at engagement
start, verify the cosign signature, and replay the inclusion proof
against a published Merkle root — all without contacting NexusAI.

## 2. Trust model

### 2.1 Inheritable vs. shared vs. customer-only

Every UCF control has an `inheritance` flag:

| Flag | Meaning | Examples |
|---|---|---|
| `inheritable` | Customer can rely 100% on NexusAI evidence | CR-001 (AES-256-GCM correctness), SDLC-005 (signed builds) |
| `shared` | Customer + NexusAI both run the control; customer's controls augment NexusAI's | LOG-001 (logs ship to NexusAI SIEM AND customer SIEM), AC-001 (auth) |
| `customer-only` | Customer owns the control end-to-end; NexusAI provides the substrate | Customer's IR plan, customer's data classifications, customer's BAA scope |

The full table is maintained in `docs/compliance/UCF.md` and kept in sync
with the SOC2/ISO trust-services criteria at every quarterly review.

### 2.2 Per-control caveats

Inheritability is per-control + per-deployment. A NexusAI device deployed
in HIPAA mode inherits the HIPAA-specific evidence; a non-HIPAA deployment
inherits a different (smaller) set. The API surfaces this via the
`/controls` endpoint by tagging each control with the deployment's
applicable framework set.

## 3. API surface

Five endpoints, all under `/compliance/v1/`. All endpoints require
authentication; see §4.

### 3.1 `GET /compliance/v1/controls`

Lists every control applicable to this deployment.

```jsonc
{
  "device_id": "mri-room-3",
  "deployment_mode": "hipaa-strict",
  "as_of_s": 1715000000,
  "controls": [
    {
      "id": "AC-001",
      "title": "Multi-factor authentication for admin role",
      "inheritance": "shared",
      "frameworks": ["SOC2:CC6.1", "ISO27001:A.5.17", "HIPAA:164.312(d)"],
      "last_ran_s": 1714999940,
      "last_result": "pass"
    },
    ...
  ]
}
```

### 3.2 `GET /compliance/v1/controls/{id}/evidence`

Returns the evidence pack (v2 shape) for one control:

```jsonc
{
  "pack": {
    "control_id": "AC-001",
    "last_ran_s": 1714999940,
    "result": "pass",
    "samples": [
      {"ts": 1714999940, "outcome": "pass", "metric": 0.997}
    ]
  },
  "signature": "<base64 cosign signature>",
  "cert": "<PEM>",
  "merkle_proof": "<hex>",
  "merkle_root": "<hex>",
  "merkle_root_url": "https://transparency.nexusai/log/123/root"
}
```

### 3.3 `GET /compliance/v1/attestations/{framework}`

Per-framework "attestation view" — a precomputed mapping of
NexusAI-side controls to that framework's clause numbers.

Supported `framework` values: `soc2`, `iso27001`, `hipaa`, `iec62304`,
`iso13485`, `iec81001-5-1`, `gdpr-art32`. Response:

```jsonc
{
  "framework": "soc2",
  "as_of_s": 1715000000,
  "criteria": [
    {
      "tsc_id": "CC6.1",
      "title": "Logical access controls",
      "satisfied_by": ["AC-001", "AC-002", "AC-003"],
      "rollup_result": "pass"
    },
    ...
  ]
}
```

### 3.4 `GET /compliance/v1/sbom`

Returns the SPDX or CycloneDX SBOM for the running build. Used by
customer security teams to feed their own vuln scanners. Format
negotiated via `Accept: application/spdx+json` or
`application/vnd.cyclonedx+json`.

### 3.5 `POST /compliance/v1/evidence/collect`

Triggers an on-demand evidence pack assembly across all listed
control ids. Useful for auditor "snapshot" requests. Body:

```json
{ "controls": ["AC-001", "CR-001", "LOG-003"] }
```

Response is a v2 envelope identical to §3.2 but with multiple controls.

Rate-limited to 1 call per minute per Auditor session (this is not a
real-time monitoring stream; that is SP-3 SIEM ship — see §10).

## 4. Authentication

The API is RBAC-gated. Two relevant roles:

- **Auditor** (read-only). Can call all five endpoints. Issued by the
  customer's NexusAI admin via the standard user-registry flow. Binds
  to a customer-org claim so cross-tenant pulls are impossible.
- **Customer-admin**. Can manage Auditor accounts and may also pull
  evidence. Binds to the device's Admin role per
  `src/kernel/security_config.rs`.

Auditors authenticate via mTLS client cert or short-lived OIDC bearer
token (configurable). The credential MUST be scoped to the audit window
— max issuance lifetime 90 days, with 24-hour refresh.

## 5. Attestation pack format (v2)

The v2 envelope (per `docs/compliance/EVIDENCE_FORMAT.md` §"Signing
roadmap"):

```jsonc
{
  "pack": <pack JSON; v1 shape>,
  "signature": "<base64>",
  "cert": "<PEM>",
  "merkle_proof": "<hex>",
  "merkle_root": "<hex>",
  "merkle_root_url": "https://transparency.nexusai/log/123/root"
}
```

- `signature` — cosign signature over the JCS-canonicalised `pack`.
- `cert` — short-lived Sigstore-issued certificate (Fulcio).
- `merkle_proof` — inclusion proof showing the pack hash is part of the
  published transparency log.
- `merkle_root` + `merkle_root_url` — the customer-fetchable root.

## 6. Merkle inclusion proof — verification

The transparency log is append-only and publishes a new root every
hour. A customer auditor verifies:

1. Compute `H = SHA256(JCS(pack))`.
2. Walk the proof path: for each `(sibling, position)` pair, hash with
   `SHA256(left || right)`.
3. Compare result to `merkle_root`.
4. Independently fetch `merkle_root_url` and compare.

Step 4 is the trust anchor — if the customer doesn't trust the root URL,
they pin the public key out of band. The same trust mechanism Sigstore
already uses.

## 7. Customer obligations

The inheritance API delivers **NexusAI-side** controls. Customers still
own:

- **Their users** — adding/removing humans + service accounts.
- **Their data classifications** — what counts as PHI in their org.
- **Their incident-response plan** — escalation contacts, breach
  notification windows beyond the HIPAA defaults.
- **Their physical security** — server rooms, device disposal.
- **Their BAA scope** — which downstream BAs are in scope and the
  contracts that bind them.
- **Their own SIEM retention** — beyond what NexusAI emits.

The API explicitly tags `customer-only` controls so customer auditors
know what they MUST attest themselves.

## 8. Per-framework attestation views

Each `attestations/{framework}` view is computed offline at NexusAI
release time from a single source-of-truth mapping at
`docs/compliance/UCF.md`. The mapping is reviewed at every quarterly
ISMS management review and published with the release notes.

Customer auditors comparing the attestation view to their own work
papers will see the framework-clause alignment plus the rollup result
(pass / partial-pass / fail) for each clause.

## 9. Performance + retention

- **Latency**: `/controls` < 100 ms; `/controls/{id}/evidence` < 200 ms;
  `/attestations/{framework}` < 500 ms (precomputed).
- **Throughput**: per-deployment 5 req/s sustained, 50 req/s burst.
- **Retention on the device**: most-recent result only (per
  `src/kernel/compliance/runtime.rs`); historical results live in the
  customer SIEM per `LOG_RETENTION_POLICY.md`.
- **Retention in NexusAI cloud (planned)**: 13 months of evidence packs
  per device, indexed by `device_id` + `control_id`. After 13 months,
  evidence rolls into the next year's SOC2 report and the per-pack
  copy is purged.

## 10. Non-goals

The inheritance API is **not**:

- A real-time monitoring stream — that is `tools/compliance/log_shipper.py`
  (UCF MON-001). Customers wanting live alerts use the SIEM ingest, not
  this API.
- A replacement for the customer's own SOC2 / ISO audit — the customer
  still issues their own report; this API supplies the inherited-control
  evidence section.
- A substitute for the BAA. The BAA is the contractual instrument; this
  API is the technical-implementation evidence the BAA references.
- A breach-disclosure channel. Breach notice still flows through the
  contractual + privacy-officer channel per HIPAA §164.404 + §164.410.

## 11. Cross-references

- `docs/compliance/UCF.md` — single source of truth for control IDs +
  inheritability flags + framework mappings.
- `docs/compliance/EVIDENCE_FORMAT.md` — v1 pack shape + v2 signing
  roadmap.
- `docs/compliance/SIEM_ALERT_RULES.md` — the live-monitoring complement
  to this API.
- `docs/compliance/LOG_RETENTION_POLICY.md` — how long the underlying
  log evidence is kept.
- `docs/compliance/RISK_REGISTER.md` — R-* identifiers referenced by
  per-control notes.
- `docs/compliance/READINESS_ASSESSMENT.md` — gap status per control,
  including which ones are not yet inheritable.
- `src/kernel/compliance/` — Rust skeleton that the SP-7 product builds
  on top of.

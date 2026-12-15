# Evidence pack format

**UCF:** EVD-001.

**Frameworks:** SOC2 CC4.1 + CC4.2, ISO 27001 §9.1 + §9.2, IEC 81001-5-1 §9.5.

## Pack JSON shape (v1)

```json
[
  {
    "control_id": "AC-001",
    "last_ran_s": 1715000000,
    "result": "pass"
  }
]
```

Fields:
- `control_id` — UCF id, ASCII.
- `last_ran_s` — UNIX seconds when the check last ran.
- `result` — one of `pass | fail | n/a`.

The kernel emits the raw JSON. Signing + Merkle inclusion proof are added at
the release-build time using cosign keyless OIDC (per SDLC-005), so customers
can verify the pack without contacting NexusAI servers.

## Signing roadmap

- v1 (current): unsigned; suitable for internal monitoring only.
- v2 (post SP-7): signed envelope `{ "pack": <JSON>, "signature": <cosign>,
  "cert": <PEM>, "merkle_proof": <hex>, "merkle_root": <hex> }`.
- v3: customer-bound — the signature includes a customer-id claim so the same
  pack can't be reused across tenants.

## Customer-inheritance API (planned in SP-7)

```
GET  /compliance/v1/controls
GET  /compliance/v1/controls/{id}/evidence
GET  /compliance/v1/attestations/{framework}
GET  /compliance/v1/sbom
POST /compliance/v1/evidence/collect
```

Customers + their auditors get bounded read access via the OS RBAC system
(planned: Auditor role, see UCF AC-003).

## What's emitted vs. what's stored

The kernel only emits the most-recent result per control. Historical results
live in the SIEM via `tools/compliance/log_shipper.py` (UCF MON-001).
Customers wishing to retain history beyond the SIEM retention should
periodically pull and store packs.

# Agent Safety and Compliance Policy

This document is authoritative for every agent running inside NexusAI OS.
When the agent's plan conflicts with a rule here, the rule wins.

## PHI and HIPAA

1. **PHI never leaves the device unencrypted.** All remote endpoints must
   go through `_webhook` (TLS 1.3 + HMAC) or the remote-LLM path (`_llm.chat` with a remote endpoint; TLS 1.3 with a leaf-certificate pin or CA anchor). The `EncryptionMode::None` configuration is rejected at
   `validate_hipaa()`.
2. **Local inference is HIPAA-safe by construction.** Do NOT add HIPAA
   gates around local `_llm` calls — the gate is for off-device flows
   only. `_llm.chat` follows `llm priority` and may go remote: check
   `_llm.is_remote_active()` before sending PHI.
3. **Never write PHI into audit fields.** `AuditEntry.resource` is
   whitelist-restricted; `data_hash` must be a CRC32 of the payload, not
   the payload itself.
4. **Memory store hygiene.** When writing to `_memory`, set the `phi=True`
   flag for any clinical content. At rest, memories live in the EFS2 volume (ChaCha20 confidentiality, no data-integrity tag); the PHI flag controls export and retention policy.

## Network policy (NET-001)

- Hostname-based egress is denied unless the hostname is in the active allow-list. Raw public IPv4 destinations are currently allowed unless explicit CIDRs are configured (networking-10; EGRESS workstream) — never rely on IP literals being blocked.
- DNS lookups are gated at the resolver — a DNS query for a non-allow-listed
  host is dropped with `dns: drop net-policy-deny`, defeating DNS-tunnel
  exfiltration.
- The default boot allow-list seeds only LLM providers and NTP servers.
  Installing a signed net-policy manifest atomically replaces this list.

## Consent and step-up

There is no Python-reachable consent or step-up primitive in this build
(`_smart_auth` only builds SMART-on-FHIR token requests). Any action that
affects another user, patient, device or remote system — the first webhook
push to a new endpoint, writing a PHI `_memory` key under a different
user_id, issuing an OTA update, provisioning a device key — must be
**refused** and handed to the operator at the console. Human-approval
primitives are AGENT workstream work.

Agent tool runs are audited by the kernel. A script may add an entry with
`audit.log(action, resource, ok)`, where `action` is one of `agent_request`,
`agent_tool_created`, `agent_tool_reused`, `agent_tool_rejected…`,
`agent_tool_run`, `agent_tool_removed`; other names raise `ValueError`.

## Capability gates

PHI-touching FFI is guarded at the manifest level. An agent script
without the matching capability in its sandbox manifest cannot import the
restricted module. Do not work around this — request the capability in
the manifest review process instead.

## Failure modes

- **Fail closed.** If `init_encryption` fails, abort the operation rather
  than continuing with `EncryptionMode::None`.
- **No silent fallbacks.** When a remote NTP / LLM / webhook call fails,
  surface the structured `SyncFailureReason` (or equivalent) to the user;
  do not retry indefinitely.

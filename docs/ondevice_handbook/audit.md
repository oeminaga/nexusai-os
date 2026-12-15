# Audit and accountability

## Two tiers

- **Tier 1 — kernel audit chain** (`kernel::audit`): tamper-evident,
  hash-chained log of security-relevant events.
- **Tier 2 — agent session manifests** (`kernel::agent_audit`): every
  console-chat turn that enters the agent decision/execute path records one
  manifest: operator prompt (hash + length, never content), evaluation
  scores, synthesis source (deterministic / remote LLM / local LLM), review
  verdict, every executed action (kind, target-hash, rc, output-hash), and
  the recovery outcome. Each manifest anchors into the tier-1 chain via
  `prev_audit_entry_hash`.

## Console commands

- `agent audit list` — list recorded session manifests.
- `agent audit show <session-id>` — decoded manifest.
- `agent audit raw <session-id>` — raw stored form.
- `agent journal` / `agent dashboard` — operational views over the same
  trail. The journal view collapses routine workflow heartbeat ticks and
  renders relative ages; `agent journal all` shows the raw tail and
  `agent journal <word>` filters entries by substring. The on-disk format
  is unchanged.

## Storage and crypto

Manifests live at `/var/log/agent-sessions/<session-id>.manifest`,
AES-256-GCM encrypted with a vault-derived subkey (HKDF info
"agent-session-manifest-v1"). Rotating the vault master key invalidates
every manifest atomically — export before rotating.

## PHI boundary

Manifests NEVER store raw operator text, LLM prompts, command output, file
contents, or PHI — all content fields are CRC32 hashes. Full-text capture
is a separate transcript path, not part of the default posture.

## Host-side tooling

`make audit-property`, `make audit-differential`, `make audit-run-llm-azure`
exercise the audit pipeline from the host; `tools/compliance/` exports the
Unified Control Framework for SOC 2 / ISO / HIPAA cross-walks.

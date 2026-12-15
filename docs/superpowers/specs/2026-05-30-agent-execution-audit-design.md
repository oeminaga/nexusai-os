# Agent Execution Audit — Design Spec

**Status**: Draft
**Authors**: Operator + Claude
**Date**: 2026-05-30
**Compliance anchor**: FDA 21 CFR Part 11 §11.10(e); HIPAA §164.312(b); §164.308(a)(1)(ii)(D)

## Goal

Make the agent's autonomous execution **fully reconstructible** from the audit
record, without leaking PHI. An operator (or auditor, or post-incident
forensic reviewer) must be able to answer:

1. **What** did the agent do? (commands run, scripts written, files touched,
   network calls made)
2. **Why** did it do that? (operator prompt → model decision → tool/template
   chosen → review verdict)
3. **Who/which-policy** authorised it? (autonomy mode, RBAC user, capability
   gate)
4. **What was the outcome?** (success/failure, rc, stderr-class, time-to-finish)

without recording any of:

* Patient identifiers in command output
* Free-text clinical notes / FHIR resource bodies
* LLM prompts that may contain PHI (system+user messages of a clinical chat)
* Secrets (API keys, tokens, vault material)

## Non-goals

* Replay-execute the session (out of scope; transcripts are read-only).
* Cross-device aggregation (single device; export is operator-initiated).
* Tamper-proof off-device storage (the existing hash-chain audit log already
  provides on-device integrity; off-device WORM is a separate spec).

## What's already there

| Component | Captures |
|---|---|
| `audit::AUDIT_LOG` (hash-chained) | `AuditEntry { timestamp, user_id, action, resource, result, data_hash, prev_entry_hash }` per security operation. **Hash only — never content.** |
| `logging::log_system / log_network / log_security` | Structured event lines per subsystem. |
| `note_agent_action(now, source, success, reason)` | Per-agent-action result + reason string. |
| Memory Agent `.noinit` ring | Kernel-fault diagnostic records survive warm reboot. |
| Recovery engine session log | Tiered recovery attempt outcomes. |

**Gap**: actual command bodies, script bodies, output text, and decision
rationale aren't in any of these — only hashes / outcome flags. For
script-synthesis and tool-call execution we currently can't reconstruct
"what the agent decided and what it produced."

## Proposed layered model

Three tiers, each with a different durability / detail trade-off.

### Tier 1 — Event log (existing, unchanged)

`audit::AUDIT_LOG` continues to record `AuditEntry` for every authz / config /
PHI-touching operation. Hash-chained, persistent across reboot. Per-entry
size ~64 B. **No change.**

### Tier 2 — Agent session manifest (new)

One **manifest** per agent session (a session = one operator prompt that
crossed into the agent's decision/execute path).

Stored at `/var/log/agent-sessions/<session-id>.manifest` — AES-256-GCM
encrypted via a vault-derived subkey (HKDF `info = "agent-session-manifest-v1"`)
— matches the `kernel::prompts` storage shape exactly.

Manifest schema (CBOR or compact JSON, TBD; prefer CBOR for size):

```
{
  "session_id":      "<crc32(timestamp+core_id)>-<seq>",
  "started_ns":      <uptime_ticks>,
  "completed_ns":    <uptime_ticks>,
  "operator":        { "user_id": <u32>, "role_hash": <crc32(role)> },
  "autonomy_mode":   "off" | "advisory" | "staged" | "full",
  "prompt": {
      "hash":        <crc32 of original prompt bytes>,
      "len":         <bytes>,
      "phi_flag":    <bool — did the PHI sanitiser flag the prompt?>
  },
  "evaluation": {
      "conduct":     "script" | "shell" | "workflow" | "chat",
      "reason":      "<short label, no operator text>",
      "complexity":  <int>,
      "topics":      <int>,
      "scores":      { "workflow": <int>, "script": <int> }
  },
  "synthesis": {
      "source":      "deterministic" | "llm-remote" | "llm-local",
      "template_id": "<catalog-key | none>",
      "llm_prompt_hash":   <crc32 of full system+user prompt — never the body>,
      "llm_response_hash": <crc32 of model output>,
      "attempts":    <int>,
      "retry_feedback_hashes": [ <crc32>, ... ]
  },
  "review": {
      "checks": [
          { "name": "utf8",      "passed": true },
          { "name": "imports",   "passed": true },
          { "name": "security",  "passed": true, "matched_patterns": [] },
          ...
      ],
      "verdict": "passed" | "failed",
      "fail_reason": "<short label>"
  },
  "actions": [
      {
          "kind":        "write_file" | "exec_command" | "tool_call" | "rag_query" | ...,
          "target_hash": <crc32 of path / command / tool-args>,
          "target_kind": "script" | "shell-verb" | "tool-name",
          "result":      "ok" | "failed" | "denied",
          "started_ns":  <uptime_ticks>,
          "duration_ns": <delta>,
          "rc":          <i32 | null>,
          "stderr_class":"none" | "syntax" | "import" | "runtime" | "policy" | "phi-redacted",
          "output_hash": <crc32 of stdout — for integrity, not content>,
          "output_len":  <bytes>
      },
      ...
  ],
  "recovery": {
      "entered":     <bool>,
      "tier":        "G1" | "G2" | "G3" | "G4" | "G5" | null,
      "attempts":    <int>,
      "resolved":    <bool>
  },
  "outcome":         "success" | "failure" | "cancelled" | "denied-by-autonomy",
  "audit_chain_anchor": <hash of the last AUDIT_LOG entry produced by this session>
}
```

**Critical constraints**:

* No PHI fields. Every `*_hash` is `crypto::crc32` (non-cryptographic but
  deterministic for integrity; matches existing audit-log convention).
* `output_hash` covers stdout content but the content itself never enters
  the manifest. The hash + length is enough to detect tampering with the
  separately-retained Tier-3 artifact (if Tier 3 was enabled for that
  session).
* `audit_chain_anchor` ties the manifest into the Tier-1 hash chain — an
  auditor verifies the manifest by walking back through AUDIT_LOG.

### Tier 3 — Full session transcript (opt-in, retention-bound)

When operator explicitly enables transcript capture for a session
(`agent transcript on [--retain-days N]`), record additionally:

* `/var/log/agent-sessions/<session-id>.prompt.bin` — encrypted operator
  prompt verbatim
* `/var/log/agent-sessions/<session-id>.llm-io.bin` — encrypted LLM
  request + response bodies
* `/var/log/agent-sessions/<session-id>.script.bin` — encrypted generated
  script body
* `/var/log/agent-sessions/<session-id>.stdout.bin` — encrypted stdout
  capture (with the PHI redactor applied)
* `/var/log/agent-sessions/<session-id>.stderr.bin` — encrypted stderr
  capture

**PHI redaction pipeline** (runs before every Tier-3 write):

1. Pattern-based: SSN, MRN-like digit sequences, dates-of-birth, ICD/CPT
   codes adjacent to other PHI markers, names from the bundled NER lexicon.
2. Structural: FHIR resource bodies → keep only `resourceType` + structural
   counts; HL7 messages → keep only segment names; DICOM → metadata-only.
3. Free-text: any matched span replaced with `[PHI-REDACTED:<class>:<len>]`.

**Retention**: default 90 days, configurable per-session. Background job
deletes expired transcripts and emits an `AuditAction::ConfigChange` entry
to AUDIT_LOG so deletion itself is auditable.

**Default**: Tier 3 is **off** for routine operation. An operator who needs
forensic detail (incident response, validation runs, training-set capture)
enables it explicitly per session or globally via
`agent transcript default on`.

## Module + file layout

```
src/kernel/agent_audit.rs           ← new module
    pub struct SessionManifest { ... }      // builder
    pub fn session_begin(...)   -> SessionId
    pub fn session_record_evaluation(SessionId, ...)
    pub fn session_record_synthesis(SessionId, ...)
    pub fn session_record_review(SessionId, ...)
    pub fn session_record_action(SessionId, ...)
    pub fn session_end(SessionId, outcome)
    pub fn session_attach_transcript(SessionId, kind, bytes)

src/kernel/agent_audit_redact.rs    ← PHI redactor (no_std, pure-Rust)
    pub fn redact_output(input: &[u8], class: RedactClass) -> Vec<u8>

src/kernel/cli.rs                   ← call sites
    handle_console_chat: session_begin / session_record_* / session_end

src/kernel/prompts.rs               ← shares vault-subkey derivation pattern

CLI surface (new in handle_agent_command):
    agent audit list [--since <iso>|--last <N>]
    agent audit show <session-id>             ← prints decrypted manifest
    agent audit verify <session-id>           ← walks audit_chain_anchor
    agent audit export <session-id> <path>    ← encrypted bundle for off-device
    agent transcript on [--retain-days N]
    agent transcript off
    agent transcript status
```

## Integration points (where to hook in)

| Existing call site | New audit hook |
|---|---|
| `handle_console_chat` entry | `session_begin(prompt, operator)` |
| `console_write_script_evaluation_decision` | `session_record_evaluation(...)` |
| `infer_diag_with_progress` / `infer_streaming_with_progress` exit | `session_record_synthesis(source="llm-remote", ...)` |
| deterministic-template return | `session_record_synthesis(source="deterministic", template_id=...)` |
| `review_generated_python_body` exit | `session_record_review(verdict, fail_reason)` |
| `execute_generated_python_actions_with_retry` exit | `session_record_action(kind="exec_command", rc, output_hash)` |
| `console_try_handle_tool_call_react` exit | `session_record_action(kind="tool_call", target_kind=name)` |
| Recovery engine exit | `session_end(outcome, recovery_tier)` |
| `handle_console_chat` exit | `session_end(outcome)` |

## Storage cost (back-of-envelope)

| Tier | Per session | 1000 sessions |
|---|---|---|
| 1 (events) | ~5-20 entries × 64 B = ~1 KB | ~1 MB |
| 2 (manifest) | ~1-4 KB encrypted | ~4 MB |
| 3 (transcript, opt-in, default redacted) | ~50-200 KB | ~200 MB (when enabled) |

128 MiB GC heap on the device handles this comfortably. The encrypted FS
backing store determines persistence limits; 200 MB for 1000 fully-detailed
forensic sessions is well within typical eMMC partitions.

## Open questions

1. **Manifest format**: CBOR (compact, schema-flexible) vs. JSON (human-readable,
   debuggable). Lean CBOR for production, but consider a `--json` flag on
   `agent audit show` that re-renders to JSON on demand.
2. **Per-operator key separation**: should each user_id get its own subkey
   (so a compromised operator's transcripts don't decrypt for another),
   or one global subkey? Per-operator is cleaner but adds key-rotation
   complexity.
3. **NER lexicon shipping**: the PHI redactor needs a name/lexicon source.
   Options: (a) bundle a minimal lexicon; (b) hash-only redaction with no
   NER (faster, less accurate); (c) defer to an external service (rejected
   — would need to send PHI off-device to detect PHI, contradiction).
   Recommend (a) with (b) as fallback when lexicon unavailable.
4. **Anchor-to-chain frequency**: anchor every session-end vs every
   action. Per-action anchoring is more granular for forensics but
   triples AUDIT_LOG volume. Default to per-session-end; per-action is
   an operator-enabled `agent audit verbose-chain on`.
5. **Should Tier 2 manifests be queryable by an operator-issued search
   (`agent audit grep <crc32>`)** or is "list + show" enough?

## Test plan (high-level)

* Host unit tests for `agent_audit_redact` covering SSN / MRN / FHIR /
  HL7 / DICOM / free-text patterns. Property: redacted output contains
  no substring from a curated PHI-fixture corpus.
* Host unit tests for `agent_audit` session lifecycle: begin/record/end
  round-trip, manifest encrypt/decrypt with vault key, audit-chain
  anchor verification, retention-policy enforcement.
* Integration test on the chat path: simulated session → all manifest
  fields populated → `agent audit verify` returns OK.
* Negative test: tamper with a manifest byte → `agent audit verify`
  reports chain mismatch.

## Acceptance criteria

* Every `handle_console_chat` invocation that crosses into the agent
  decision/execute path produces exactly one Tier-2 manifest.
* `agent audit show <id>` prints a structured human-readable view with
  no PHI present (validated against a PHI-fixture regression test).
* Tier-1 event chain is unbroken (every manifest's `audit_chain_anchor`
  exists in AUDIT_LOG).
* Operator can disable / enable transcript capture without restart.
* Default retention enforced by a background job that emits its own
  audit entry on every deletion.
* 0 added warnings, 0 regressions to existing 727 host tests.

---

## Phased delivery

| Phase | Scope | Estimated commits |
|---|---|---|
| **A** | `agent_audit` module skeleton + Tier-2 manifest schema + vault-subkey + CLI `list` / `show` | 5-7 |
| **B** | Call-site integration in `handle_console_chat` + chain anchoring | 4-6 |
| **C** | PHI redactor (`agent_audit_redact`) + host test corpus | 6-8 |
| **D** | Tier-3 transcript capture + retention job + CLI `transcript [on/off]` | 4-6 |
| **E** | Export bundle (`agent audit export`) + verify-chain CLI | 3-4 |

Phase A is the minimum viable forensic improvement — Tier 2 alone, with
no transcripts, is a substantial Part-11 compliance upgrade.

## Risk register

| Risk | Mitigation |
|---|---|
| PHI leaks into a manifest field that wasn't supposed to carry text | Schema enforces hash-only for content fields; CI test asserts no `String` field exists in `SessionManifest` apart from enums |
| Vault key rotation orphans historical manifests | Same as `kernel::prompts` — old manifests become unreadable (intended). Operator must `agent audit export` before rotating. |
| Storage fill from runaway transcript capture | Retention job + per-session size cap (`PROMPT_MAX_BYTES`-style); writes that would exceed quota are rejected with audit entry |
| Performance hit on hot chat path | Manifest fields collected in-memory during the session; single encrypted FS write at `session_end`. ~1 ms overhead expected. |
| Operator disables transcripts to hide actions | Tier-1 audit entries for `agent transcript off` itself; manifest still records all action hashes regardless |

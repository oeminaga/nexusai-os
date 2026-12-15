# RFC 0003 — Web search, ECH, and proxy use in medical-device (HIPAA) posture

**Status:** Decided 2026-09-12; D1 enforced in code (`web_search::search`).

## Context

The outbound web-search feature (`web-search` / agent `web_search` tool),
its CONNECT-proxy option, and its ECH (RFC 9849) option were built for
privacy.  The default deployment posture of NexusAI OS is HIPAA-bound
medical/clinical-adjacent workloads, so the feature needs an explicit
decision on what is permitted, required, and prohibited when `hipaa_mode`
is on.  Guiding precedent: `weather` is **blocked outright** in HIPAA
strict mode because device location is a re-identification vector.

## Decision

**D1 — Pinning is mandatory (enforced).**  In HIPAA mode a search is
refused unless the configured endpoint host has a leaf-cert pin installed
(`server-pin add`).  Without a CA bundle, pinning IS server identity; an
unpinned endpoint is an unauthenticated PHI-adjacent channel.  Enforced
in `web_search::search` with a `DlpBlock` audit row (mirroring the
weather gate) and the `hipaa-pin-required` console reason.  (Strict
pinning already fails the TLS handshake closed; D1 surfaces it early,
loudly, and audited.)

**D2 — Self-hosted endpoints only.**  Production deployments MUST NOT
point web search at public or third-party search endpoints (public
SearXNG instances, commercial search APIs).  Query text is operator-typed
and may be PHI-adjacent; sending it to a third party without a BAA is a
HIPAA violation no transport encryption can fix.  The enforcement
mechanism is the **signed NetPolicy manifest** (the trust anchor named in
the auto-allow bootstrap comments): production images must install the
signed allow-list manifest and revoke console write access to
`/etc/agentic/web-search.conf`, replacing the usability auto-allow.
This is a deployment rule — software cannot distinguish "self-hosted"
from "public" and must not pretend to.

**D3 — ECH and CONNECT proxy are metadata-privacy layers, recommended
but not required.**  TLS 1.3 already protects query content in transit;
ECH (destination name) and the proxy (device IP) hide metadata.  Neither
is a HIPAA control.  Recommended for internet-visible deployments; when a
proxy is used, it MUST be operator-controlled infrastructure — a
third-party proxy is itself a new metadata trust point and is a worse
posture than a direct connection.

**D4 — No query content in logs, ever.**  `web_search` logs actions and
outcomes only (`web-search`, `web-search-configure`, `web-search-proxy`,
`web-search-ech`) — never query text, endpoint credentials, or ECH key
material.  This is a hard invariant for any future change to the module.
Operator note: typed queries DO persist in the console command history
(`/var/log/console-command-history.log`) on provisioned-persistence
images — treat that file as PHI-adjacent in retention policy.

**D5 — PHI in queries is policy, not code.**  No reliable technical
control detects PHI in free text.  Rule: queries must not contain PHI or
patient identifiers; this belongs in operator policy and UCF training
controls, alongside the existing agent-plane PHI-handling rules.

**D6 — Agent access stays tier-gated.**  The `web_search` agent tool
remains tier Full (`agent autonomy full` required).  No change.

## Consequences

- Default (non-HIPAA) images are unaffected: the D1 gate only fires in
  `hipaa_mode`.
- Development/demo flows (public SearXNG instances, as used during
  feature bring-up) remain possible on non-HIPAA builds; they are
  prohibited from production medical images by D2, not by the binary.
- D1 + D2 together mean: production medical deployments run web search
  only against their own pinned, allow-listed endpoint — typically the
  self-hosted SearXNG from `docs/deployment/ech-server-setup.md`.

## References

- `src/kernel/web_search.rs` (D1 gate), `src/kernel/server_pin.rs`
  (`has_pin_for_host`), `src/kernel/weather.rs` (HIPAA gate precedent),
  `docs/deployment/ech-server-setup.md`, `docs/compliance/UCF.md`.

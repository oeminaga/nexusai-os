#!/usr/bin/env python3
"""
Quarterly access review generator.

Creates docs/compliance/access_reviews/<YYYY-Qn>.md from the current user
registry data. Reviewers fill in attestations and commit. The PR triggers
CODEOWNERS approval (regulatory + security-engineering).

Usage:
    python3 tools/compliance/access_review.py            # current quarter
    python3 tools/compliance/access_review.py 2026-Q4    # specific quarter

Frameworks: SOC2 CC6.2 + CC6.3, ISO 27001 A.5.16 + A.5.18, HIPAA §164.308(a)(4)(ii)(B-C).
"""
from __future__ import annotations
import argparse, datetime, sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
OUT_DIR = REPO_ROOT / "docs/compliance/access_reviews"

def quarter_id(today: datetime.date | None = None) -> str:
    today = today or datetime.date.today()
    q = (today.month - 1) // 3 + 1
    return f"{today.year}-Q{q}"

def render(qid: str) -> str:
    return f"""# Access Review — {qid}

**Standard:** SOC2 CC6.2 + CC6.3, ISO 27001 A.5.16 + A.5.18, HIPAA §164.308(a)(4)(ii)(B-C).

**Reviewer(s):** _(fill in: security-engineering on-call + regulatory)_
**Reviewed on:** _(fill in date)_

## Scope

This review covers all privileged accounts on NexusAI OS as of {qid}. Privileged
account categories:
- **Kernel admin** (root-equivalent) — `Admin` role per `src/kernel/security_config.rs`
- **Auditor** (read-only including audit log) — `Auditor` role
- **Service account** (machine-to-machine via mTLS) — service identities

## Source of truth

Account inventory is generated from the running OS via the planned compliance
API (UCF EVD-001). Until that lands, the source is the user registry described
in `src/kernel/security_config.rs` and the deployment-side identity provider.

## Per-account attestation

For each privileged account, the reviewer attests:

| account | role | last_login | created | justification | decision |
|---|---|---|---|---|:-:|

(Decision: **keep** | **revoke** | **downgrade**.)

_(Fill in one row per account. Empty rows mean the inventory is empty for the
review window — reviewer should document why.)_

## Orphaned-account check

Cross-reference the account inventory against the HR-provided active employee
list (when SP-1 lands). Any account whose owner is no longer active must be
disabled within 24 hours of identification.

| account | owner | hr_status | action_taken |
|---|---|---|---|

## Service account review

Per service account: rotation status of the credentials (mTLS cert expiry,
HMAC key age), and confirmation that the account is still in use. Unused
service accounts are disabled.

## Privilege creep check

Compare current role assignments against the role-definitions in
`src/kernel/security_config.rs`. Any account assigned permissions outside
the role's documented scope is flagged.

## Findings

_(List any anomalies surfaced during the review.)_

## Remediation actions

_(For each finding, the action taken and owner.)_

## Sign-off

- [ ] Reviewer (security-engineering): _(name + date)_
- [ ] Reviewer (regulatory): _(name + date)_
- [ ] Approver (CISO equivalent): _(name + date)_

## Audit trail

This attestation is committed to the repo. The PR is the audit evidence;
CODEOWNERS approval enforces the dual-reviewer rule.

Next review due: _(end of next quarter)_
"""

def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("quarter", nargs="?", default=None, help="quarter id, e.g., 2026-Q4")
    args = p.parse_args()
    qid = args.quarter or quarter_id()
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    out = OUT_DIR / f"{qid}.md"
    if out.exists():
        print(f"already exists: {out}", file=sys.stderr)
        return 1
    out.write_text(render(qid))
    print(f"wrote: {out}")
    return 0

if __name__ == "__main__":
    sys.exit(main())

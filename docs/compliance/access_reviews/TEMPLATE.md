# Access Review — TEMPLATE

**Standard:** SOC2 CC6.2 + CC6.3, ISO 27001 A.5.16 + A.5.18, HIPAA §164.308(a)(4)(ii)(B-C).

**Reviewer(s):** _(fill in: security-engineering on-call + regulatory)_
**Reviewed on:** _(fill in date)_

## Scope

This review covers all privileged accounts on NexusAI OS as of `<quarter id>`. Privileged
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

---

## How to use this template

This file is the human-readable example of what a quarterly access-review
attestation looks like. To create the next quarter's review, run:

```bash
python3 tools/compliance/access_review.py            # current quarter
python3 tools/compliance/access_review.py 2026-Q4    # explicit quarter
```

The script writes a fresh skeleton to `docs/compliance/access_reviews/<qid>.md`
that reviewers then fill in and commit.

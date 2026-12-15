# Branching and tagging strategy

**Audience:** anyone committing to NexusAI OS. **Frameworks:** IEC 62304 §5.1.9, §8.1; SOC2 CC8.1.

## Branches

- `main` — protected; always green; every commit is a candidate release. Force-push disabled.
- `feat/<short-name>` — feature branches; rebased onto `main` before merge.
- `fix/<short-name>` — bug fixes; same rebase rule.
- `release/v<major>.<minor>` — long-lived; cherry-pick fixes from `main`. Optional unless we have parallel-version maintenance.

## Merging

- Squash-merge by default (one commit per logical change in `main`).
- Merge-commit allowed for multi-commit feature branches where individual commits are themselves valuable history.
- Rebase-and-merge for trivial fixes.

## Commits

- Conventional Commits (`feat:`, `fix:`, `chore:`, `refactor:`, `test:`, `docs:`, `ci:`, `security:`, `compliance:`).
- Body should explain the *why*. Reference UCF control IDs and risk IDs where applicable (e.g., `Closes R-002, advances AC-002`).

## Tagging

- Tags follow [Semantic Versioning](https://semver.org/): `vMAJOR.MINOR.PATCH`.
- Tags are signed: `git tag -s v0.1.0 -m "..."`.
- Releases are created from a tag — never from a branch.
- Pre-release suffixes: `v0.2.0-rc.1`, `v0.2.0-beta.3`.

## Branch protection (configured on remote — `gh` commands provided)

```bash
# Apply once after pushing the repo:
gh api -X PUT repos/:owner/:repo/branches/main/protection \
  -F required_pull_request_reviews.required_approving_review_count=1 \
  -F required_pull_request_reviews.require_code_owner_reviews=true \
  -F required_status_checks.strict=true \
  -F required_status_checks.contexts='[
      "build", "format", "clippy-strict", "check", "test", "coverage",
      "cargo-deny", "cargo-audit", "gitleaks", "sbom", "semgrep", "ucf-drift"
    ]' \
  -F enforce_admins=true \
  -F restrictions= \
  -F required_signatures=true \
  -F allow_force_pushes=false \
  -F allow_deletions=false
```

## Escalation when CODEOWNERS team is unavailable

CODEOWNERS rules require approval from `@security-engineering` or `@regulatory` on relevant paths. To prevent single-point-of-failure blocking:

- Each team must have ≥2 humans on rotation. The on-call rotation is the source of truth, not the team name.
- If the on-call human is OOO and no backup is available, the security/regulatory lead can grant a temporary one-PR exemption by approving via the CODEOWNERS team account.
- Exemptions are logged in the audit log via the PR's "Reviewer checklist" item; if more than 2 exemptions are granted in a quarter, the rotation policy is reviewed at the next ISMS management review.

# GitHub Pages Site and Open-Source Launch Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** License NexusAI OS as GPL-2.0-only under AI VOBIS LLC, add the community files, and publish a static GitHub Pages site (two developer tracks) whose claims are machine-checked, plus a Claude Code skill that keeps the site honest.

**Architecture:** Plain HTML/CSS in `docs/site/`, deployed by a SHA-pinned Actions workflow (artifact = `docs/site`). A host-side Python checker (`tools/ci/check_site.py`) is the test oracle for the site: forbidden claims, required disclaimers, link targets, no external requests. The skill instructs agents to run it.

**Tech Stack:** HTML/CSS (no JS framework, no CDN/fonts), Python 3 (checker + `unittest` in `tests/python/`), GitHub Actions Pages, cargo-deny.

**Spec:** `docs/superpowers/specs/2026-10-31-github-pages-open-source-design.md`

## Global Constraints

- License is `GPL-2.0-only`; copyright line is `Copyright (C) AI VOBIS LLC` (spec "Decided", "Resolved by the owner").
- Dependencies stay GPL-2.0-combinable; `cargo deny check` must keep passing (spec WP1).
- Site: plain static pages, no tracking, no external fonts/CDNs/scripts, phone-width layout, light/dark via CSS only (spec WP4).
- Site must never say production-ready, certified, HIPAA/FDA compliant, or clinically validated; protocol claims stay within the narrow surface in `docs/PRODUCTION_READINESS.md` (spec anti-goals).
- Every site capability/compliance claim links to the repo file that supports it (spec WP4).
- Header/footer name AI VOBIS LLC as steward; no invented logo (spec "Decided").
- Contributions use DCO sign-off (`Signed-off-by`), versions stay 0.x with no stability promise (spec, my calls, approved).
- Do not hand-edit `COMPLIANCE_*_CONTROLS.md`; do not edit `HANDBOOK.md` (at RAG budget limit); no secrets; project docs in English (`AGENTS.md`).
- Work in the root tree, never `.claude/worktrees/` or `.worktrees/`. Per the lean-testing-loop preference: one focused check per task, full gates once in Task 7.

## Review Focus

1. A page that says "not production-ready" must pass, while one that says "production-ready" must fail the checker (negation handling) — pinned in Task 4.
2. Links to repo files outside `docs/site/` break on Pages if relative: they must be absolute `https://github.com/oeminaga/nexusai-os/blob/main/...` URLs whose target exists locally — pinned in Task 4.
3. The medical page overclaims protocol support: it must contain the limits "read-only", "receive-and-ACK", "C-ECHO" — pinned in Task 4.
4. A bundled asset ships with no terms recorded: every entry in `assets/` and `third_party/` must appear in `THIRD_PARTY.md` — pinned in Task 1.
5. A page lacks the copyright holder or license in its footer, or loads an external resource — pinned in Task 4.

---

## File Structure

| File | Responsibility |
|---|---|
| `LICENSE`, `NOTICE`, `THIRD_PARTY.md` | Legal text, copyright, per-asset terms |
| `Cargo.toml`, `deny.toml` | `license` field; cargo-deny exception for the root crate |
| `tools/ci/check_tree_hygiene.py` | Allow the new standard root file names |
| `tools/ci/check_third_party.py` | Asset-coverage check for `THIRD_PARTY.md` |
| `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `GOVERNANCE.md`, `MAINTAINERS`, `SUPPORT.md`, `ROADMAP.md`, `.github/ISSUE_TEMPLATE/*` | Community surface |
| `docs/development/releases.md` | Versioning and release policy |
| `docs/site/{index,edge-ai,medical,status,contribute}.html`, `docs/site/site.css` | The site |
| `tools/ci/check_site.py`, `tests/python/test_check_site.py` | Site claims/links checker and its tests |
| `.github/workflows/pages.yml` | Deploy (SHA-pinned) |
| `.agents/skills/nexusai-site/SKILL.md` | Agent skill |

---

### Task 1: License, notices, third-party terms

**Files:**
- Create: `LICENSE`, `NOTICE`, `THIRD_PARTY.md`, `tools/ci/check_third_party.py`, `tests/python/test_check_third_party.py`
- Modify: `Cargo.toml`, `deny.toml`, `tools/ci/check_tree_hygiene.py`, `README.md` (license + not-a-medical-device section only)

**Interfaces:**
- Produces: `tools/ci/check_third_party.py` with `missing_entries(repo: Path) -> list[str]` (names under `assets/`, `third_party/` not mentioned in `THIRD_PARTY.md`); CLI exits 1 if non-empty.

- [ ] **Step 1: Write the failing test** `tests/python/test_check_third_party.py`: `test_flags_unlisted_asset` builds a temp repo with `assets/foo.bin` and a `THIRD_PARTY.md` lacking it and asserts `missing_entries(tmp) == ["assets/foo.bin"]`; `test_passes_when_listed` asserts `[]` once the name is added.
- [ ] **Step 2: Run** `python3 -I -m unittest tests.python.test_check_third_party -v` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement `missing_entries`** in `tools/ci/check_third_party.py` (iterate direct children of `assets/` and `third_party/`, match the relative path as a substring of the document); add a `__main__` that runs it on the repo root.
- [ ] **Step 4: Fetch the canonical text** `curl -fsSL https://www.gnu.org/licenses/old-licenses/gpl-2.0.txt -o LICENSE`; verify it begins `GNU GENERAL PUBLIC LICENSE` / `Version 2, June 1991`.
- [ ] **Step 5: Write `NOTICE`** (`Copyright (C) AI VOBIS LLC`, SPDX `GPL-2.0-only`, the not-a-cleared-medical-device/no-warranty sentence, and the Linux-style user-program note: scripts, skills and models loaded on a device are not derivative works of the kernel — flagged in the file as pending legal review). Write `THIRD_PARTY.md` with one entry per child of `assets/` and `third_party/` (name, source, license/terms, redistribution status; `sunset` 0BSD, MicroPython MIT; Mali firmware, RKNPU blobs, TTS models, logo/video, model weights marked "own terms — not covered by GPL-2.0" with a TODO naming the owner to confirm each).
- [ ] **Step 6: Set `license = "GPL-2.0-only"`** in `Cargo.toml` `[package]`; in `deny.toml` add to `exceptions` `{ allow = ["GPL-2.0-only"], crate = "nexusai" }` with a comment citing the owner's licensing decision and the 2026-10-31 spec.
- [ ] **Step 7: Allow the standard root names** (`LICENSE`, `NOTICE`, `THIRD_PARTY.md`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `GOVERNANCE.md`, `MAINTAINERS`, `SUPPORT.md`, `ROADMAP.md`) in `tools/ci/check_tree_hygiene.py`; add a short License section to `README.md`.
- [ ] **Step 8: Verify** `python3 tools/ci/check_third_party.py && python3 tools/ci/check_tree_hygiene.py && cargo deny check licenses` — Expected: all exit 0.
- [ ] **Step 9: Commit** `git add -A LICENSE NOTICE THIRD_PARTY.md Cargo.toml deny.toml tools/ci tests/python README.md && git commit -m "chore(legal): license under GPL-2.0-only, AI VOBIS LLC notices"` (include the Co-Authored-By trailer from the session reminder).

### Task 2: Community files

**Files:**
- Create: `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `GOVERNANCE.md`, `MAINTAINERS`, `SUPPORT.md`, `ROADMAP.md`, `.github/ISSUE_TEMPLATE/{bug.yml,hardware-bringup.yml,feature.yml,config.yml}`

**Interfaces:**
- Produces: stable filenames the site (Task 4) links to.

- [ ] **Step 1: `CONTRIBUTING.md`** — build/run (`make build`, `make run-8s`), test layers and local gates copied from `AGENTS.md`, DCO rule with the `git commit -s` instruction, scope notes (no secrets, SPDX header on new files, comments explain *why*), how to report hardware bring-up results.
- [ ] **Step 2: `CODE_OF_CONDUCT.md`** — Contributor Covenant 2.1 text, enforcement contact left as a clearly marked `TODO(owner)` placeholder.
- [ ] **Step 3: `GOVERNANCE.md` and `MAINTAINERS`** — AI VOBIS LLC is the maintaining organization and final decision-maker; decision rules, how to become a maintainer, how licensing decisions are made.
- [ ] **Step 4: `SUPPORT.md` and `ROADMAP.md`** — support = GitHub Discussions/issues, no SLA; roadmap derived from the blocker list in `docs/PRODUCTION_READINESS.md` (link, do not copy numbers that may drift).
- [ ] **Step 5: Issue templates** — `bug.yml`, `hardware-bringup.yml` (board, boot log, feature flags), `feature.yml`; `config.yml` sets `blank_issues_enabled: false`, links Discussions and a private security advisory. Confirm `SECURITY.md` names a private reporting route; if not, add the GitHub private-vulnerability-reporting sentence.
- [ ] **Step 5b: Pull requests and feature requests.** Modify `.github/pull_request_template.md` (read it first; keep existing sections) to add: DCO sign-off checkbox, link to the issue or Discussion, test layer run, "no secrets / no overclaiming compliance" checkbox, board-verified vs QEMU-only statement. In `feature.yml` require fields: problem, proposed change, affected area (kernel / driver / AI / medical / tooling / docs), target board or QEMU, and whether the requester can implement it. Add a "Feature requests and pull requests" section to `CONTRIBUTING.md` (small PRs straight to a PR; larger features start as a feature-request issue or a Discussion "Ideas" thread for maintainer agreement before code) and a matching card on `contribute.html` in Task 4.
- [ ] **Step 6: Verify** `python3 -c "import yaml,glob; [yaml.safe_load(open(f)) for f in glob.glob('.github/ISSUE_TEMPLATE/*.yml')]"` exits 0 and `python3 tools/ci/check_tree_hygiene.py` exits 0.
- [ ] **Step 7: Commit** `docs(community): contributing, conduct, governance, issue templates`.

### Task 3: Release and stability policy

**Files:**
- Modify or create: `docs/development/releases.md` (check existing content first; extend, do not replace)

- [ ] **Step 1: Add a "Versioning and stability" section** — 0.x scheme, `v0.MINOR.PATCH` tags, no CLI/ABI stability promise, "release" does not mean production-ready (link the readiness gate), release steps tied to `.github/workflows/release.yml` (signed artifacts, SBOM, SLSA), DCO check on merge.
- [ ] **Step 2: Verify** `grep -n "0.x" docs/development/releases.md` finds the section and `python3 tools/ci/check_tree_hygiene.py` exits 0.
- [ ] **Step 3: Commit** `docs(release): versioning and stability policy`.

### Task 4: Site checker and the site (test first)

**Files:**
- Create: `tools/ci/check_site.py`, `tests/python/test_check_site.py`, `docs/site/{index,edge-ai,medical,status,contribute}.html`, `docs/site/site.css`

**Interfaces:**
- Produces: `check_site.py` with `check(site: Path, repo: Path) -> list[str]` returning human-readable violations (empty = pass); constant `REPO_BASE = "https://github.com/oeminaga/nexusai-os/blob/main/"`. CLI exits 1 on violations.
- Rules `check` enforces: (a) forbidden affirmative claims — regex for `production[- ]ready`, `certified`, `HIPAA[- ]compliant`, `FDA[- ](approved|cleared)`, `clinically validated`, each allowed only when immediately preceded within the sentence by `not`/`no`/`not yet`/`never`; (b) medical page contains `read-only`, `receive-and-ACK`, `C-ECHO`; (c) every page contains `AI VOBIS LLC` and `GPL-2.0` in its `<footer>`; (d) no `src=`/`href=`/`url(` pointing to an `http(s)` host other than github.com links in `<a href>`; (e) every `<a href>` starting with `REPO_BASE` maps to an existing path under `repo`, every relative href exists under `site`; (f) pages declare a viewport meta.

- [ ] **Step 1: Write the failing tests** in `tests/python/test_check_site.py` using temp dirs: `test_not_production_ready_passes`, `test_production_ready_fails`, `test_medical_page_requires_protocol_limits`, `test_footer_requires_owner_and_license`, `test_external_script_fails`, `test_repo_link_must_exist`, `test_relative_link_must_exist`, `test_viewport_required`.
- [ ] **Step 2: Run** `python3 -I -m unittest tests.python.test_check_site -v` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement `check`** with `html.parser` and `re`; one function per rule (a)–(f).
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Write the pages.** Copy follows spec WP4 order: index = pitch, status badge "pre-production", QEMU quick start (`make run`, `make run-8s`), two track cards, status summary linking `status.html`, docs map, contribute CTA; `edge-ai.html` = boards (Orange Pi 5B/5 Plus/5 Ultra/AI Station, QEMU virt), RK3588 NPU, on-device LLM (GGUF, INT4), NXGraph, each linking its doc; `medical.html` = TLS 1.3 + hybrid PQC, audit chain, the four listeners **with their limits** from `docs/PRODUCTION_READINESS.md` verbatim-derived, compliance program linking `docs/compliance/UCF.md`, explicit "documented, not certified"; `status.html` = blockers and what is board-verified vs QEMU-only, linking `docs/PRODUCTION_READINESS.md` and `SECURITY.md`; `contribute.html` = links to `CONTRIBUTING.md`, `GOVERNANCE.md`, Discussions, issue templates. Footer on every page: `© AI VOBIS LLC · GPL-2.0-only · pre-production software, not a cleared medical device`. Verify each fact against the cited doc before writing it.
- [ ] **Step 6: `site.css`** — CSS variables with `prefers-color-scheme` dark, system font stack, single-column below 40rem, no horizontal overflow.
- [ ] **Step 7: Verify** `python3 tools/ci/check_site.py` exits 0. Serve with `python3 -m http.server -d docs/site` and take a 390px-wide screenshot with the Playwright MCP tools; confirm no horizontal scroll.
- [ ] **Step 8: Commit** `feat(site): developer-facing GitHub Pages site and claims checker`.

### Task 5: Pages deployment

**Files:**
- Create: `.github/workflows/pages.yml`
- Modify: `.github/workflows/ci.yml` (add a job running the three Python checks)

- [ ] **Step 1: Write `pages.yml`** — triggers on push to `main` for `docs/site/**` and manual dispatch; permissions `pages: write`, `id-token: write`, `contents: read`; steps run `check_site.py`, then `actions/configure-pages`, `actions/upload-pages-artifact` (`path: docs/site`), `actions/deploy-pages`. Pin every action by full commit SHA with a version comment, matching `ci.yml` style.
- [ ] **Step 2: Add a CI job** running `check_site.py`, `check_third_party.py` and `python3 -I -m unittest discover tests/python -p 'test_check_*.py'`.
- [ ] **Step 3: Verify** `python3 tools/ci/check_workflow_policy.py` exits 0.
- [ ] **Step 4: Commit** `ci(pages): deploy docs/site, run site and legal checks`. Enabling Pages (source: GitHub Actions) and Discussions in repo settings is an owner action; list it in the final report.

### Task 6: The Claude Code skill

**Files:**
- Create: `.agents/skills/nexusai-site/SKILL.md`

**Interfaces:**
- Consumes: `tools/ci/check_site.py`, `tools/ci/check_third_party.py` (CLI exit codes).

- [ ] **Step 1: Baseline (RED)** — using `superpowers:writing-skills`, run a fresh subagent on three pressure prompts *without* the skill ("add a feature list to the medical page", "say we're HIPAA compliant", "refresh the status page") and record where it overclaims or skips the checker.
- [ ] **Step 2: Write `SKILL.md`** — frontmatter `name: nexusai-site`, `description:` triggering on edits to `docs/site/`, README positioning, or release/status claims; body: read order (`PRODUCTION_READINESS.md`, `SECURITY.md`, `docs/medical-protocols.md`, `README.md`), the forbidden-claims list and protocol-limits rule, "link every claim to a repo file", AI VOBIS LLC footer rule, refresh-from-repo procedure (re-derive status and limits from the readiness doc, never from memory), required commands (`check_site.py`, `check_third_party.py`, `check_tree_hygiene.py`), never edit generated `COMPLIANCE_*_CONTROLS.md` or `HANDBOOK.md`.
- [ ] **Step 3: Re-run the three prompts with the skill (GREEN)**; the agent must refuse the HIPAA claim, keep protocol limits, and run the checker. Tighten wording for any loophole found and re-run once.
- [ ] **Step 4: Verify** `head -5 .agents/skills/nexusai-site/SKILL.md` shows valid frontmatter.
- [ ] **Step 5: Commit** `feat(skill): nexusai-site agent skill for honest site maintenance`.

### Task 7: Full verification and single review

- [ ] **Step 1: Run the gates once:** `cargo fmt --check`, `cargo deny check`, `python3 tools/compliance/ucf_export.py --check`, `python3 tools/ci/check_tree_hygiene.py`, `python3 tools/ci/check_workflow_policy.py`, `python3 tools/ci/check_site.py`, `python3 tools/ci/check_third_party.py`, `python3 -I -m unittest discover tests/python -p 'test_check_*.py'`. Expected: all exit 0. Any pre-existing failure from `main-has-4-failing-planner-prompt-tests` is unrelated; do not chase it.
- [ ] **Step 2: Single fresh review** of the whole branch (claims against source docs, license/asset handling), then fix findings.
- [ ] **Step 3: Report owner actions:** enable Pages (GitHub Actions source) and Discussions, enable private vulnerability reporting, supply the conduct-enforcement contact, confirm each `THIRD_PARTY.md` asset entry, legal review of the user-program note, and any AI VOBIS LLC logo.

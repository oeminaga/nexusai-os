# NexusAI OS — GitHub Pages site and open-source launch (design)

**Date:** 2026-10-31
**Status:** Draft for approval. Nothing is built until this is approved.
**Marking:** items tagged *(owner)* were stated by the project owner; items tagged
*(my call)* are defaults chosen by the author of this document and are open to change.

## Intent

Make NexusAI OS an open-source project with a community, and give it a GitHub
Pages site whose job is to **introduce the operating system** to developers.
The owner wants the project to be credible to two groups *(owner)*:

1. **Medical-device developers** — look for evidence: compliance program,
   security model, protocol surface, and an honest status statement.
2. **Edge-AI / embedded-AI developers** — look for what runs, on which boards,
   how to try it, and what the NPU / on-device LLM path does.

Primary visitor: a developer *(owner)*. Desired first action: try it in QEMU,
then read the relevant track and join Discussions *(my call; owner has not confirmed)*.

## Goals

- A static site at `https://oeminaga.github.io/nexusai-os/` introducing the OS in under a
  minute of reading, with two clear entry tracks (edge/embedded AI, medical device).
- A copy-paste "try it in QEMU" path (`make run`, `make run-8s`).
- An honest **Status and limitations** section derived from
  `docs/PRODUCTION_READINESS.md` and `SECURITY.md`.
- The repository carries the standard open-source community files Linux and similar
  projects have, so a stranger can contribute without asking anyone.
- A repo-local Claude Code skill so the site stays accurate as the repo changes.

## Non-goals

- No marketing claims of production readiness, clinical validity, certification,
  or HIPAA/FDA compliance. The compliance program is *documented*, not *certified*.
- No JS framework or build pipeline for the site (plain HTML/CSS, or Markdown via
  GitHub Pages' built-in Jekyll). *(my call)*
- No separate docs rewrite: the site links into existing `docs/`, `HANDBOOK.md`
  and `README.md` rather than duplicating them.

## Anti-goals (failure even if it renders)

- A page that implies the OS is safe to use on patients or is production-ready.
- Claims about medical protocol support beyond the narrow surface in
  `PRODUCTION_READINESS.md` (FHIR read-only, MLLP receive-and-ACK, DICOM C-ECHO and
  C-STORE only, 11073 association/event-report only).
- Redistributing proprietary blobs or model weights under the project license.
- Any secret, key or board-specific credential in the site or repo.

## Decided

- **License: GPL-2.0-only, like Linux** *(owner)*. Verified 2026-10-31: every
  Cargo dependency offers an MIT/BSD/0BSD or dual option (no Apache-2.0-only
  crate), so GPL-2.0-only is combinable; `ryu` is `Apache-2.0 OR BSL-1.0` (Boost is
  GPL-compatible). The root crate `nexusai` currently has **no** license field.
- Audience is developers in the two groups above *(owner)*.

## Constraints and facts from the repo

- Repo is `github.com/oeminaga/nexusai-os`; has `CHANGELOG.md`, `SECURITY.md`,
  `.github/CODEOWNERS`, `pull_request_template.md`, CI, fuzzing, SBOM, SLSA.
- **Missing today:** `LICENSE`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`,
  `GOVERNANCE.md`, `MAINTAINERS`, `SUPPORT.md`, `ROADMAP.md`, issue templates,
  a release/versioning policy, a contributor sign-off rule.
- `tools/ci/check_tree_hygiene.py` rejects stray root-level one-off files; new
  root files must be the standard names above. Site sources go under `docs/site/`.
- `AGENTS.md` is the agent contract; it states project docs are English and that
  compliance cross-walk files are generated (do not hand-edit).
- Compliance claims must trace to `docs/compliance/UCF.md`.
- `docs/PRODUCTION_READINESS.md` was originally dated 2026-04-24 and last edited
  2026-10-11; the site must be checked against the code, not copied blindly.

## Work packages

### WP1 — Legal and licensing (blocks everything else)

- Add `LICENSE` (GPL-2.0 text) and set `license = "GPL-2.0-only"` in `Cargo.toml`;
  confirm `cargo deny check` still passes (the workspace crate may need to be
  accepted in `deny.toml` with a UCF-traceable comment).
- Add per-file `SPDX-License-Identifier` policy: new files carry it; existing
  files get it in a separate mechanical commit. *(my call)*
- `THIRD_PARTY.md` / `NOTICE`: vendored `third_party/sunset` (0BSD) and
  MicroPython (MIT), plus **a decision on bundled assets**: Mali firmware, RKNPU
  blobs, TTS models, boot logo and video clips, model weights (Llama/Qwen have
  their own licenses). Those cannot be relicensed GPL; either document their terms
  or fetch them at build time. **Needs owner/legal review.**
- Add a Linux-style *syscall / user-program note* clarifying that Python scripts,
  skills and models loaded on a device are not derivative works of the kernel
  *(my call; the OS is a single binary with an embedded MicroPython VM, which makes
  this ambiguous without a note — recommend legal review)*.
- Medical notice: "not a cleared medical device; no warranty" in `README.md`
  and the site.

### WP2 — Community files

`CONTRIBUTING.md` (build, `make` gates, test layers from `AGENTS.md`),
`CODE_OF_CONDUCT.md` (Contributor Covenant), `GOVERNANCE.md` (maintainers,
decision rules, how to become one), `MAINTAINERS`, `SUPPORT.md`, `ROADMAP.md`
(derived from the blockers list), `.github/ISSUE_TEMPLATE/` (bug, hardware
bring-up report, feature, security→private advisory), enable GitHub Discussions.
Contributor sign-off: **DCO (`Signed-off-by`)**, matching Linux *(my call)*.
Verify `SECURITY.md` names a private reporting channel and add GitHub private
vulnerability reporting.

### WP3 — Release and stability policy

Versioning scheme, what "release" means given the not-production-ready gate,
tag/release flow tied to `release.yml` (signed artifacts, SBOM), a stated
stability promise (none yet for CLI/ABI) *(my call: 0.x, no stability promise)*.

### WP4 — The site (`docs/site/`, Pages from `/docs` or Actions)

Page order *(my call)*:

1. Hero: one-line pitch, status badge "pre-production", links.
2. Try it: QEMU quick start.
3. Two tracks: **Edge & embedded AI** (boards, RK3588 NPU, on-device LLM, GGUF/INT4,
   NXGraph) and **Medical device** (security model, TLS 1.3 + PQC hybrids, audit
   chain, protocol surface and its limits, compliance program overview).
4. Status and limitations (verbatim-derived from the readiness gate).
5. Architecture overview and docs map.
6. Contribute and community (Discussions, issues, governance).

Constraints: works on a phone, no tracking scripts, no external fonts/CDNs
(consistent with the project's security posture), dark/light via CSS only,
every compliance or capability statement links to the repo doc that supports it.

### WP5 — The Claude Code skill

`.agents/skills/nexusai-site/SKILL.md` (host-side developer skill; not device
data). It instructs the agent to: read `docs/PRODUCTION_READINESS.md`,
`SECURITY.md`, `README.md` and `docs/medical-protocols.md` before editing;
never state production-ready, certified or compliant; keep medical protocol
claims within the documented narrow surface; keep each claim linked to a source
file; run the link checker and the tree-hygiene check; never touch generated
`COMPLIANCE_*_CONTROLS.md`. Includes a claims checklist and a "refresh site from
repo" procedure. Built and pressure-tested with `superpowers:writing-skills`.

### WP6 — Verification

Link check over the built site, tree-hygiene check, `cargo fmt --check`,
`cargo deny check`, `ucf_export.py --check`, a manual claims review against the
source docs, and a mobile-width visual check.

## Left to the builder

Visual design, exact copy, Jekyll vs hand-written HTML, which diagrams to include,
file layout under `docs/site/`.

## Resolved by the owner (2026-10-31)

- **AI VOBIS LLC** is the owner (copyright holder) and the maintainer of the
  project. Licensing, bundled-asset handling and the syscall note are its
  decisions, made through its representative (GitHub `oeminaga`). `MAINTAINERS`
  and `GOVERNANCE.md` list AI VOBIS LLC as the maintaining organization.
  A lawyer's review of the bundled-asset terms remains recommended.
- **AI VOBIS LLC is the public-facing publisher of the site** *(owner)*: the
  site header/footer, "About" and contact point identify AI VOBIS LLC as the
  steward of NexusAI OS. Any logo or wordmark for AI VOBIS LLC must be supplied
  by the owner; the site does not invent branding.
- Consequences to carry into the plan *(my call, to confirm)*:
  - Copyright line: `Copyright (C) AI VOBIS LLC` in `LICENSE`/`NOTICE`, README
    and the site footer; SPDX headers carry the license only.
  - The repo is currently `github.com/oeminaga/nexusai-os` (personal account). Consider
    moving it to a GitHub organization for AI VOBIS LLC before launch; a transfer
    changes the Pages URL and keeps redirects for the repo only, so decide this
    first. WP4 uses relative links so either URL works.
  - Contributor terms (DCO vs CLA) matter more with a company owner: DCO keeps
    contributors as copyright holders under GPL-2.0, so the company cannot later
    relicense their code; a CLA would allow dual-licensing. This is the
    deciding question for open question 2 below.

## Open questions for the owner

1. Is "try it in QEMU, then read your track, then join Discussions" the right
   first action? (my call otherwise)
2. DCO (my default) vs CLA.
3. For bundled assets with their own terms (Mali firmware, RKNPU blobs, TTS
   models, model weights): document their terms in `THIRD_PARTY.md`, or stop
   committing them and fetch at build time?

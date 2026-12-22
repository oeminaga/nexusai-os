# Memo for Kimi Coder: keeping the public site accurate while IOMMU lands

**Date:** 2026-11-01
**From:** the project owner's Claude session (site work, Oct 31 to Nov 1)
**Read first:** `AGENTS.md`, then this memo. The owner asked for this memo so the
site stays truthful while you implement
`docs/superpowers/specs/2026-11-01-iommu-isolation-design.md`.

## 1. State of the site

- The public portal is `docs/site/` (static HTML, no framework, no external loads).
  The pages are **generated**: edit `tools/site/gen_site.py` and
  `tools/site/site_content.py`, then regenerate. Never hand-edit the `.html`.
- The home page (`docs/site/index.html`) is ready and passes every gate: claims
  checker, link checker, generator reproduction test, and a phone-width check (390 px,
  no horizontal scroll). It carries four videos recorded under QEMU
  (`docs/site/media/`).
- Pages: Overview, Features, Kernel, Get started, Images, Medical protocols,
  Roadmap, Release status, Community.

## 2. Why this matters to you

The site currently says IOMMU isolation is **being implemented, starting with the
NPU**. It says that in three places:

| File | Where it shows |
|---|---|
| `tools/site/gen_site.py` | Release status page, "hardware trust story" bullet |
| `tools/site/site_content.py` | Kernel page, "Still to come" list |
| `tools/site/site_content.py` | Roadmap page, "Now" list (IOMMU isolation, in progress, NPU first) |

Change those lines **only when a milestone is actually reached**, using the wording
below. Do not get ahead of the code.

| Milestone (evidence required) | What the site may say | Features label |
|---|---|---|
| Code merged; host tests pass; QEMU no-op verified (`make test-cli` still passes) | "IOMMU isolation for the NPU is implemented; board verification is pending." | Implemented |
| Board verified on the Orange Pi 5B: `npu int8-selftest` passes with isolation on, and a deliberate out-of-domain access faults and is audited; entry added to `docs/evidence/board/manifest.json` | "IOMMU isolation for the NPU is verified on the Orange Pi 5B." Keep the other DMA masters (display, video decoder, USB, Ethernet) listed as still to come | Verified on Orange Pi 5B |

Never write that all DMA masters are isolated, that it defends against physical
access (out of scope in `SECURITY.md`), or that it makes the OS secure or compliant.
Do not claim the high-memory NPU benefit unless it is verified. Add the IOMMU item to
the Features page (Security section) only once it has a label you can back.

## 3. Other places that must change with the code

These are not site files but they currently say "no IOMMU":

- `SECURITY.md` known-limitations row "No IOMMU".
- `docs/PRODUCTION_DEPLOY.md` lines about "No IOMMU" and a "compensating control":
  "VirtIO IOMMU emulation on QEMU + DMA boundary checks in drivers". I found no VirtIO
  IOMMU code in `src/`, so verify that claim or remove it.
- `docs/PRODUCTION_READINESS.md` Blocker 4 (hardware-rooted trust story).
- `README.md` maturity tags, and the UCF controls (the design says to document the
  new audit action there, then run `python3 tools/compliance/ucf_export.py --emit`).

## 4. How to regenerate and check

```bash
python3 tools/site/gen_site.py          # rewrites docs/site/*.html
python3 tools/ci/check_site.py          # claims, footer, links, no external loads
python3 -I tests/python/test_gen_site.py      # committed pages must equal generator output
python3 -I tests/python/test_check_site.py
python3 tools/ci/check_tree_hygiene.py
cargo fmt --check
```

Commit the regenerated HTML together with the generator change, or
`test_gen_site` fails in CI. The source line counts are the exception: the pages
workflow regenerates the site at deploy, so nobody has to refresh them. Pre-commit hooks: if "trim trailing whitespace" fails,
re-stage and commit again; `detect-private-key` flags literal key headers in text;
`check-added-large-files` caps files at 2 MB.

## 5. The owner's writing rules for the site

These came from repeated corrections. Follow them.

- **Invite developers.** The portal exists to get people to join. No defensive or
  self-referential text ("honest", "what has actually run", "how we word things").
- **Add only what the owner gave you.** No new policies, promises, legal statements,
  FAQs or use cases. GPL-2.0-only is the only licensing statement.
- **Never write** production-ready, certified, HIPAA or FDA compliant, or clinically
  validated. The checker rejects them. Say "documented" and use the maturity labels.
- **Labels mean:** Verified on Orange Pi 5B (ran on the board), QEMU-verified,
  Implemented (code exists), Unverified, Scaffold. Do not upgrade a label without evidence.
- **No "pre-production" wording.** Status is stated neutrally on the Release status page.
- The home headline is the owner's: "AI Operating System for Medical Devices and
  Edge AI". The tokens-per-second (12 to 13 on the Orange Pi 5B) and "up to 60 Hz"
  figures are the owner's statements; they are not yet in the evidence manifest.
- Keep Rust off the home page; it belongs on the Kernel page.

## 6. Shared working tree: be careful

- The owner and other sessions commit to `main` directly. `git pull`/inspect before
  you commit; never force-push; push only when the owner says so.
- Do not touch the owner's uncommitted files, currently `state/flash/flash-manifest.json`.
  The IOMMU design file `docs/superpowers/specs/2026-11-01-iommu-isolation-design.md`
  was untracked when this memo was written; it is not part of the site commit.
  Stage files by name, not `git add -A`.
- `qemu/` is a vendored checkout and `.claude/worktrees/` is stale; ignore both.

## 7. Open items the home page depends on (owner actions)

- The repository is private, so every GitHub link on the site (Discussions, issue
  templates, Sponsors, blob links) returns 404 to outsiders until it is public.
- Discussions, GitHub Sponsors, Pages, private vulnerability reporting and branch
  protection are not enabled yet. A Buy Me a Coffee page name is still needed.
- Public image policy: the official image build bakes a random filesystem seed into
  the kernel, so `images.yml` is manual-only until the owner decides.
- The Commercial page needs the owner's content (what it includes, contact, pricing).
- `THIRD_PARTY.md` records a pending written reply from the mtx512 author about
  `src/drivers/rknpu/int4_gen.rs`. Do not change that entry without the owner.

## 8. Key paths

| Path | What |
|---|---|
| `tools/site/gen_site.py`, `tools/site/site_content.py` | Site generator and page content |
| `tools/ci/check_site.py` | Claims and link gate for `docs/site/` |
| `docs/PRODUCTION_READINESS.md` | The release gate; wins over the site |
| `docs/evidence/board/manifest.json` | The only source for "verified on the board" |
| `images/README.md`, `tools/ci/check_images.py` | Image library and its validator |
| `docs/superpowers/specs/2026-11-01-iommu-isolation-design.md` | The design you are implementing |

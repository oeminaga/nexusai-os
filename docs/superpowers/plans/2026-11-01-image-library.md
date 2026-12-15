# Image Library Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Publish official NexusAI OS board images and a community image library (manifests reviewed by pull request, hosted by AI VOBIS LLC on GitHub Releases), with an Images page on the site.

**Architecture:** One JSON manifest per image under `images/<board>/`. A stdlib-only validator (`tools/ci/check_images.py`) checks manifests offline and, in `--verify` mode, downloads the file and checks it. Workflows build official images from tags and mirror approved community images. The Images page is generated from the manifests by a site generator committed to the repo (`tools/site/`).

**Tech Stack:** Python 3 (stdlib, `unittest`), GitHub Actions (SHA-pinned), cosign keyless signing, static HTML/CSS.

**Spec:** `docs/superpowers/specs/2026-11-01-image-library-design.md`

## Global Constraints

- Add only what the spec says. No new policies, promises or legal statements beyond it; the owner removed unrequested content before (`GPL-2.0-only` is the only licensing statement).
- No binaries in the repo (pre-commit `check-added-large-files` limit is 2048 KB). Images live on GitHub Releases.
- No secrets, keys or provisioning material in any manifest or image.
- All workflow `uses:` are pinned by full commit SHA; reuse the pins in `.github/workflows/release.yml` (`actions/checkout@11d5960a326750d5838078e36cf38b85af677262`, `actions/upload-artifact@ea165f8d65b6e75b540449e92b4886f43607fa02`, `actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093`, `sigstore/cosign-installer@398d4b0eeef1380460a10c8013a76f728fb906ac`, `softprops/action-gh-release@3bb12739c298aeb8a4eeaf626c5b8d85266b0e65`). `tools/ci/check_workflow_policy.py` must pass.
- Site pages pass `tools/ci/check_site.py` (footer, no external loads, links exist, no claim words).
- Valid boards: `orangepi-5b`, `orangepi-5-plus`, `orangepi-ai-station`, `orangepi-5-ultra`, `raspberry-pi`, `arduino-ventuno-q`, `ti-am62x`. Valid tiers: `official`, `verified`, `unverified`.
- First official release builds `orangepi-5b` only; signing is keyless in CI (spec defaults, owner may change).
- Per the lean-testing preference: one focused test file per task, full gates once in Task 7.

## Review Focus

1. A manifest with an `http://` URL, a missing `source_url`, or a missing `license` is accepted. Pinned in Task 1.
2. A download whose checksum or size differs, or that is not a disk image, passes verification. Pinned in Task 2.
3. A private-key marker inside an image passes verification. Pinned in Task 2.
4. The Images page shows a community image without its tier or the author-responsibility notice. Pinned in Task 4.
5. The committed site HTML drifts from what the generator produces. Pinned in Task 3.

---

## File Structure

| File | Responsibility |
|---|---|
| `tools/ci/check_images.py`, `tests/python/test_check_images.py` | Manifest validator and download verifier |
| `tools/images/make_manifest.py`, `tools/images/rewrite_manifest.py`, `tests/python/test_images_tools.py` | Build an official manifest; rewrite hosted URLs after mirroring |
| `tools/site/gen_site.py`, `tools/site/site_content.py`, `tests/python/test_gen_site.py` | The site generator, moved into the repo |
| `images/README.md`, `images/<board>/*.json` | How to submit; manifests |
| `.github/workflows/images.yml`, `check-images.yml`, `mirror-image.yml` | Official build, PR verification, mirroring |
| `docs/site/images.html` (generated) | The Images page |

---

### Task 1: Manifest schema and offline validator

**Files:**
- Create: `tools/ci/check_images.py`, `tests/python/test_check_images.py`

**Interfaces:**
- Produces: `BOARDS: tuple[str, ...]`, `TIERS: tuple[str, ...]`, `validate_manifest(data: dict, path: str) -> list[str]` (empty list = valid), `check(repo: Path) -> list[str]` over `images/*/*.json`. Required fields: `name`, `board`, `base_version`, `tier`, `author` (object with `name`, `github`), `description`, `changes`, `source_url`, `build_recipe_url`, `download_url`, `size` (int > 0), `sha256` (64 lowercase hex), `signature_url`, `license`, `created` (`YYYY-MM-DD`); optional `featured` (boolean, default false). Rules: `featured: true` is allowed only when `tier` is `official` or `verified` (the "gate at the top" in the spec); every `*_url` starts with `https://`; `board` in `BOARDS`; `tier` in `TIERS`; `name` matches `^[a-z0-9][a-z0-9-]{1,48}$`; the file path is `images/<board>/<name>.json`.

- [ ] **Step 1: Write the failing tests** in `tests/python/test_check_images.py`: `test_valid_manifest_passes`; one subtest per required field removed → error mentions the field; `test_http_url_rejected`; `test_missing_source_url_rejected`; `test_missing_license_rejected`; `test_bad_sha256_rejected`; `test_unknown_board_and_tier_rejected`; `test_featured_requires_verified_or_official`; `test_path_must_match_board_and_name`; `test_empty_images_dir_passes`.
- [ ] **Step 2: Run** `python3 -I tests/python/test_check_images.py` — Expected: FAIL (module missing).
- [ ] **Step 3: Implement** `validate_manifest` and `check` in `tools/ci/check_images.py` (stdlib `json`, `re`, `pathlib`); add a `__main__` that runs `check` on the repo and exits 1 on errors.
- [ ] **Step 4: Run tests** — Expected: PASS. Register the test file in `HOST_ONLY_TESTS` in `tests/python/run_python_tests.sh`.
- [ ] **Step 5: Commit** `feat(images): manifest schema and validator`.

### Task 2: Download verification

**Files:**
- Modify: `tools/ci/check_images.py`, `tests/python/test_check_images.py`

**Interfaces:**
- Consumes: `validate_manifest` from Task 1.
- Produces: `verify_download(manifest: dict, open_stream: Callable[[str], BinaryIO] = _urlopen) -> list[str]`. It streams `download_url` once and returns errors if: byte count != `size`; SHA-256 != `sha256`; bytes 510–511 are not `55 AA` (disk image boot signature, also present in a GPT protective MBR); or any PEM private-key header (the `PRIVATE KEY`, `EC PRIVATE KEY`, `RSA PRIVATE KEY` and `OPENSSH PRIVATE KEY` forms) or the text `fs_key_seed` appears anywhere (handle markers split across read chunks with an overlap). Build the marker byte strings by concatenation (for example `b"-----BEGIN " + b"PRIVATE KEY-----"`) so the repo's `detect-private-key` pre-commit hook does not flag the source or the tests. CLI: `check_images.py --verify <manifest.json>...`.

- [ ] **Step 1: Write the failing tests** with an injected in-memory `open_stream`: `test_good_image_passes`; `test_wrong_checksum_fails`; `test_wrong_size_fails`; `test_missing_boot_signature_fails`; `test_private_key_marker_fails`; `test_marker_split_across_chunks_fails` (use a tiny chunk size parameter).
- [ ] **Step 2: Run** the test file — Expected: FAIL.
- [ ] **Step 3: Implement `verify_download`** streaming in 1 MiB chunks (a `chunk` keyword for tests) with a marker-length overlap, and the `--verify` CLI path.
- [ ] **Step 4: Run tests** — Expected: PASS.
- [ ] **Step 5: Commit** `feat(images): verify downloaded images (checksum, size, boot signature, secrets)`.

### Task 3: Move the site generator into the repo

**Files:**
- Create: `tools/site/gen_site.py`, `tools/site/site_content.py`, `tests/python/test_gen_site.py`
- Source: the current generator (`gen_site.py` and `extra.py` in the session scratchpad: `/private/tmp/claude-501/-Users-oeminaga-OS/722b01e1-bebe-4858-839e-df6e8d719a9b/scratchpad/`)

**Interfaces:**
- Produces: `python3 tools/site/gen_site.py [--out DIR]` (default `docs/site`) that writes every page; `tools/site/site_content.py` holds the page bodies. No absolute paths; imports use the script's own directory.

- [ ] **Step 1: Write the failing test** `test_generator_reproduces_committed_site`: run the generator with `--out <tmpdir>` and assert every `*.html` equals the committed file in `docs/site/` byte for byte, and that no extra pages are produced.
- [ ] **Step 2: Run** — Expected: FAIL (generator missing).
- [ ] **Step 3: Copy and adapt** the two scratchpad files into `tools/site/`: replace the `exec(open('<scratchpad>/extra.py'))` with an import of `site_content`, replace the hard-coded output directory with the `--out` argument (default `docs/site`), keep all page text identical.
- [ ] **Step 4: Run** the test — Expected: PASS. Also `python3 tools/ci/check_site.py` exits 0.
- [ ] **Step 5: Commit** `chore(site): commit the site generator (tools/site) so pages regenerate from the repo`.

### Task 4: Images page from manifests

**Files:**
- Modify: `tools/site/gen_site.py`, `tools/site/site_content.py`, `docs/site/*.html` (regenerated), `docs/site/site.css`
- Test: `tests/python/test_gen_site.py`

**Interfaces:**
- Consumes: `images/<board>/*.json` manifests (Task 1 schema).
- Produces: `docs/site/images.html`; a nav item "Images"; the Get started board table's "Coming soon" cells link to `images.html` for boards that have at least one manifest.

- [ ] **Step 1: Write the failing tests**: `test_images_page_lists_each_manifest` (fixture manifests in a temp repo: shows name, board, tier text, author handle, base version, sha256, download link); `test_every_community_entry_shows_tier_and_notice` (page contains the tier label for every entry and the sentence "Community images are the responsibility of their authors."); `test_empty_library_page_explains_how_to_submit` (links to `images/README.md`); `test_featured_entries_are_marked_and_listed_first`; `test_nav_has_images_on_every_page`.
- [ ] **Step 2: Run** — Expected: FAIL.
- [ ] **Step 3: Implement** the generator's `images.html` body: a table per board (columns: Image, Tier, Version, Author, SHA-256, Download), `shasum -a 256 <file>` verification line, and the tier meanings from the spec table; add the nav entry; add minimal CSS for tier badges (reuse the `.tag` classes).
- [ ] **Step 4: Regenerate** `docs/site` with the generator; run `python3 tools/ci/check_site.py` — Expected: exit 0; run the tests — Expected: PASS.
- [ ] **Step 5: Commit** `feat(site): Images page generated from manifests`.

### Task 5: Official images workflow and manifest builder

**Files:**
- Create: `tools/images/make_manifest.py`, `.github/workflows/images.yml`, `tests/python/test_images_tools.py`

**Interfaces:**
- Produces: `make_manifest(board: str, version: str, image_path: Path, repo_url: str, tag: str) -> dict` returning a valid official manifest (tier `official`, sha256 and size computed from the file, URLs built from `repo_url` and `tag`); CLI writes it to a path. `images.yml` runs on `v*` tags and `workflow_dispatch`: build `orangepi-5b` (`make image-orangepi-5b-uboot`), compute `SHA256SUMS`, `cosign sign-blob --yes` (keyless, as in `release.yml`), generate the manifest, attach image, `SHA256SUMS`, signature and manifest to the GitHub Release.

- [ ] **Step 1: Write the failing test**: `make_manifest` output passes `validate_manifest` for a small temp file, has `tier == "official"`, correct size and sha256, and URLs under `https://github.com/oeminaga/nexusai-os/releases/download/<tag>/`.
- [ ] **Step 2: Run** — Expected: FAIL.
- [ ] **Step 3: Implement** `tools/images/make_manifest.py`; write `images.yml` with the pinned actions listed in Global Constraints and `permissions: contents: write, id-token: write`.
- [ ] **Step 4: Verify** `python3 tests/python/test_images_tools.py` passes and `python3 tools/ci/check_workflow_policy.py` exits 0. The workflow's real build is a dry run the owner triggers with `workflow_dispatch`; say so in the final report.
- [ ] **Step 5: Commit** `feat(images): official image workflow and manifest builder`.

### Task 6: Community pipeline and submission docs

**Files:**
- Create: `tools/images/rewrite_manifest.py`, `.github/workflows/check-images.yml`, `.github/workflows/mirror-image.yml`, `images/README.md`
- Modify: `CONTRIBUTING.md` (one short "Submit an image" section), `.github/CODEOWNERS` (`/images/` and `/tools/images/` owned like other release paths), `tests/python/test_images_tools.py`

**Interfaces:**
- Produces: `rewrite_manifest(path: Path, image_url: str, source_url: str) -> None` rewriting `download_url` and `source_url` in place (keeps all other fields, output still valid). `check-images.yml` (on pull requests touching `images/**`) runs `check_images.py` and `check_images.py --verify` on the changed manifests. `mirror-image.yml` (`workflow_dispatch`, input `manifest`, run by a maintainer): download and verify the image, download the `source_url` archive, attach both to the `community-images` Release, run `rewrite_manifest`, and open a pull request with the rewritten manifest using `gh`.

- [ ] **Step 1: Write the failing test**: `rewrite_manifest` changes only the two URLs and the result passes `validate_manifest`.
- [ ] **Step 2: Run** — Expected: FAIL.
- [ ] **Step 3: Implement** `rewrite_manifest.py` and the two workflows (pinned actions only; `check-images.yml` needs `contents: read`; `mirror-image.yml` needs `contents: write, pull-requests: write`). Write `images/README.md`: the manifest fields, the submission steps (open a PR with the manifest, CI verifies, a maintainer approves and mirrors), the tier meanings, and that every image must come with its source and build recipe. Add the short CONTRIBUTING section pointing to it.
- [ ] **Step 4: Verify** the test passes, `python3 tools/ci/check_workflow_policy.py` and `python3 tools/ci/check_tree_hygiene.py` exit 0.
- [ ] **Step 5: Commit** `feat(images): community submission pipeline and docs`.

### Task 7: Full verification and single review

- [ ] **Step 1: Run the gates once:** the three new unit-test files, `python3 tools/ci/check_images.py`, `python3 tools/ci/check_site.py`, `python3 -I tests/python/test_check_site.py`, `python3 tools/ci/check_workflow_policy.py`, `python3 tools/ci/check_tree_hygiene.py`, `python3 tools/ci/check_third_party.py`, `cargo fmt --check`. Expected: all exit 0.
- [ ] **Step 2: Add the image tests to CI:** a step in the `ci-tools` job of `.github/workflows/ci.yml` running the new checks and tests.
- [ ] **Step 3: View the Images page** in a browser at 1200 px and 390 px width: no horizontal scroll, tier and notice visible.
- [ ] **Step 4: Single fresh review** of the branch (Review Focus section verbatim), fix findings.
- [ ] **Step 5: Report owner actions:** confirm the signing approach, run `images.yml` by `workflow_dispatch` once as a dry run, create the `community-images` Release and the `image-mirror` approval environment, and decide when to make the repository public (community submissions need it).

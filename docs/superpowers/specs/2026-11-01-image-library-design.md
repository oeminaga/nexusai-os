# NexusAI OS image library (design)

**Date:** 2026-11-01
**Status:** Draft for approval. Nothing is built until this is approved.
**Marking:** *(owner)* = stated by the project owner; *(my call)* = a default chosen
by the author of this document, open to change.

## Intent

Give people ready-to-write images for each supported board, and let users and
developers publish their own customized images, with the library reflecting how
much they have contributed *(owner)*. Today the Get started page lists
"Coming soon" for every board and the build is `make image-<board>` from source.

The library is inspired by Armbian's: a board list, official and community images,
and a way to rebuild an image yourself *(owner)*. NexusAI OS redistributes its own
images; it does not host or mirror Armbian *(owner: "inspired from Armbian we create
redistribution")*.

## Goals

- An **official library**: one image per supported board, built by CI from a tagged
  commit, published with a SHA-256 checksum and a signature.
- A **community library**: customized images submitted by users and developers,
  each with a manifest that says what it is, who made it, what changed, and where
  its source is.
- The site shows both libraries, filterable by board and tier, with the
  `shasum -a 256` verification step on every entry.
- A submission path that uses what the project already has (GitHub pull requests,
  CI, `CONTRIBUTING.md`), with no new servers to run.

## Non-goals

- No claim that a community image is safe, certified or fit for any clinical use.
- No new license terms for images; GPL-2.0-only applies, and bundled assets keep
  their own terms (`THIRD_PARTY.md`).

## Anti-goals (failures even if it works)

- A medical-device team flashes an unvetted image believing it is official.
- A published image that cannot be rebuilt or that omits its source.
- A signing key, certificate, filesystem seed or secret inside any image.

## Parts

### 1. Official library

- CI workflow `images.yml` builds each board image from a release tag
  (`make image-<board>`; Orange Pi 5B first, other boards as they become buildable),
  writes `SHA256SUMS`, signs it, and attaches everything to a GitHub Release.
- Needs, from the owner: the release signing approach (a project key or
  keyless signing in CI), and which boards are built first.

### 2. Image manifest (`images/<board>/<name>.json`)

One JSON file per image, validated in CI. Fields: `name`, `board`, `base_version`
(release or commit it is built from), `tier`, `author` (name and GitHub handle),
`description`, `changes` (what differs from the official image), `source_url`,
`build_recipe_url` (or `make` command and variables), `download_url`, `size`,
`sha256`, `signature_url`, `license`, `created`.

### 3. Submission flow *(my call)*

A contributor opens a pull request that adds a manifest. CI (`check_images.py`)
rejects the PR unless: the manifest validates; `sha256` matches the downloaded
file; the file has a disk-image boot signature and a partition table; the
`source_url` and build recipe resolve; no private key or seed material is found;
`license` and `source_url` are present (GPL source offer). A maintainer reviews
and merges.

### 4. Tiers *(my call; the owner's "conditioned on their contribution" is open, see below)*

| Tier | Meaning |
|---|---|
| Official | Built by project CI from a release tag |
| Verified community | A maintainer rebuilt it from the author's recipe and the checksum matched, or the author has merged contributions to the project |
| Unverified community | Passes the CI checks only; clearly labelled |

### 5. Site

A "Images" page generated from the manifests: a table by board with tier badge,
version, author, checksum and download link, plus the verify instructions and a
standing notice that community images are the author's responsibility.

### 6. Contribution condition *(owner: "a mix"; the exact scheme below is my call)*

The owner chose a mix of: a gate, tiers, and give-back. One scheme that uses all three:

- **Give-back applies to every image.** A submission must include its source and
  build recipe, and any changes that belong in the project should be sent as pull
  requests. Without that, the manifest is rejected.
- **Anyone may submit** an image, and it is listed as **Unverified community** once it
  passes the CI checks.
- **Tiers reflect contribution.** **Verified community** requires either merged
  contributions to NexusAI OS or a maintainer rebuild that reproduces the checksum.
- **A gate applies at the top.** Only Verified authors (or maintainers) can have an
  image featured on the library's front page or recommended for a board.

Confirm or adjust before building.

### 7. Hosting *(owner: "we host other images")*

AI VOBIS LLC hosts community images as well as official ones, on GitHub Releases.
A pull request carries only the manifest; its `download_url` first points at the
author's temporary file so CI can verify it. After a maintainer approves, a
maintainer-run workflow mirrors the image and its **source archive** onto a
`community-images` Release and rewrites the manifest's `download_url` and
`source_url` to the hosted copies *(my call)*. Because the project is then the
distributor, every hosted image ships with its matching source (GPL-2.0).

## Constraints

- The kernel is GPL-2.0-only; anyone distributing an image must offer the
  corresponding source. Manifests therefore require `source_url`.
- Boards: only the Orange Pi 5B is verified on silicon; the other boards' images
  are labelled with their board maturity from the README.
- The repository is private today; community submissions need it public.
- No secret or provisioning material may appear in an image (`SECURITY.md`,
  filesystem key policy).

## Later (not in the first version) *(my call)*

NexusAI Imager (`tools/nexusai_imager.py`) could read the library index to list,
download, verify and write images, as Armbian Imager does with Armbian's.

## Left to the builder

Manifest schema details, the exact CI checks, the Images page layout, the
`images.yml` workflow structure.

## Questions for the owner

1. Confirm the scheme in section 6 (the "mix").
2. Release signing: keyless signing in CI (default *(my call)*, matching the existing release workflow); say if you prefer a project key.
3. Boards for the first official release: Orange Pi 5B only (default *(my call)*).
4. ~~Community images: hosted by the author?~~ Answered: the project hosts them (section 7).

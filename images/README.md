# NexusAI OS image library

Images for supported boards, shown on the site's Images page. Design:
`docs/superpowers/specs/2026-11-01-image-library-design.md`.

## Official images

Built by CI (`.github/workflows/images.yml`) from a release tag, then published on
GitHub Releases with a SHA-256 checksum, a signature and a manifest.

## Submit a community image

1. Build your image from the project source. `make image-<board>` is the build
   recipe; see `docs/deployment/FLASHING.md`. List what you changed.
2. Publish your image, a `.tar.gz` archive of your source, and your build recipe
   where they can be fetched over HTTPS.
3. Add `images/<board>/<name>.json` in a pull request. CI validates the manifest,
   checks that the source and recipe links resolve, and downloads your image to
   check its size, SHA-256, boot signature and partition table, and that it
   contains no plaintext private-key headers.
4. A maintainer reviews it. After approval, a maintainer-run workflow downloads the
   image and the source archive, verifies the image again, hosts both on the
   project's `community-images` release, and opens a pull request that updates the
   manifest and the site.

The image appears on the Images page once it is hosted by the project. Every image
must come with its source and build recipe. Send changes that belong in the project
back as pull requests.

## Manifest fields

`name`, `board`, `base_version`, `tier`, `author` (`name`, `github`), `description`,
`changes`, `source_url` (a `.tar.gz`), `build_recipe_url`, `download_url`, `size`,
`sha256`, `signature_url`, `license`, `created` (`YYYY-MM-DD`), and optional
`featured` and `parts` (the URLs of a file split at GitHub's 2 GiB limit, in order;
`size` and `sha256` are those of the joined file). All URLs are `https://`. Boards: `orangepi-5b`, `orangepi-5-plus`,
`orangepi-ai-station`, `orangepi-5-ultra`, `raspberry-pi`, `arduino-ventuno-q`,
`ti-am62x`. Check manifests with `python3 tools/ci/check_images.py`.

## Tiers

| Tier | Meaning |
|---|---|
| `official` | Built by the project from a release tag, by CI or by a maintainer; hosted on the project's releases |
| `verified` | A maintainer rebuilt it from the author's recipe and the checksum matched, or the author has merged contributions to the project; hosted on the `community-images` release |
| `unverified` | Passes the automated checks only |

`official` and `verified` are accepted only for images the project hosts, and
`featured: true` is allowed only for those two tiers.

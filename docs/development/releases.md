# Release process

**Frameworks:** IEC 81001-5-1 §5.4.2 + §9.4; FDA premarket §IV.C; SOC2 CC8.1.

## Cutting a release

1. On `main`, ensure CI green and that UCF + risks YAML are up to date.
2. Bump `version` in `Cargo.toml` — the single firmware version source; build.rs substitutes it into branding `VERSION` / `FIRMWARE_VERSION` and mgmt_api reports it — and add a `## [x.y.z] — YYYY-MM-DD` section to `CHANGELOG.md`. `python3 tools/docs/doc_truth.py --check` (check `version`) fails when they disagree.
3. Update `docs/compliance/POST_MARKET_SURVEILLANCE.md` change log if the release introduces post-market security relevance (PMS-001).
4. Refresh threat model if attack surface changed (THM-001).
5. Tag with a signed tag:

   ```bash
   git tag -s v0.2.0 -m "v0.2.0 — short release theme"
   git push origin v0.2.0
   ```

6. The `release.yml` workflow builds, signs (cosign keyless OIDC), generates SLSA Level 3 provenance, archives SBOM, and creates the GitHub Release.

### Gating item: EFS2 on-disk format v6 rollout rule (2026-11-27)

Nothing in `release.yml` checks this; the release engineer signs it off.
A kernel older than c5acdf3f formats an EFS2 volume it cannot read, and a v6
kernel migrates the volume both slots share once its slot is confirmed.  **The
first release that writes format v6 must be preceded by a never-format
release (at or after c5acdf3f) in BOTH A/B slots, or be confirmed in both
slots, on every device that receives it.**

- Why the rule, not the code: the boot-control block stores only manifest
  versions, so the kernel cannot tell which build the other slot holds.  No
  failed OTA is needed to boot that slot: the first-stage skeleton boots
  slot A on ANY failure to read the boot-control block, so on a device whose
  active slot is B a single storage glitch can run slot A's kernel.  After
  the migration, that kernel (if older than c5acdf3f) formats the volume.
- What the kernel does narrow (`ota_boot_reconcile::fs_migration_gate`,
  `docs/architecture/efs2-format-v6.md`): no migration on a trial boot, on a
  boot whose running slot is not the BCB's active slot, or on a boot the
  kernel learns after the mount to be a trial; an unknown boot state defers
  at most 3 consecutive boots.  Host- and QEMU-tested, not board-verified.
- How to satisfy it for a device fleet: ship the never-format release, let it
  confirm, ship it again (or the next never-format release) so the other
  slot holds it too, then ship the v6 release.  Record the manifest versions
  of both slots per device in the release record.

## What customers get per release

- Release binary (`target/aarch64-unknown-none/release/...`).
- `*.sig` cosign signature.
- `*.pem` cosign cert (Sigstore Fulcio chain).
- `*.intoto.jsonl` SLSA Level 3 provenance.
- `dist/sbom/<version>/sbom.spdx.json` (SPDX 2.3).
- `dist/sbom/<version>/bom.json` (CycloneDX 1.5).
- Release notes (auto-generated from PR titles + manually edited security advisories).

## Verifying a release (customer-side)

```bash
cosign verify-blob \
  --signature nexusai.sig \
  --certificate nexusai.pem \
  --certificate-identity-regexp 'https://github\.com/<org>/<repo>/.*' \
  --certificate-oidc-issuer 'https://token.actions.githubusercontent.com' \
  nexusai
```

## Rollback

The tree has A/B slots with a boot-control block and automatic rollback of a
slot on probation (`docs/deployment/AB_PARTITION_LAYOUT.md`). That path is
QEMU-verified only, with no board rehearsal yet. The manual procedure remains
the fallback: download the prior release, verify it with cosign, reflash.
Documented in `docs/PRODUCTION_DEPLOY.md`.

## Version identities

| Identity | Source | Meaning |
|---|---|---|
| Firmware version | `Cargo.toml` `version` → build.rs → `branding::VERSION` / `FIRMWARE_VERSION` | The software release; printed at boot, served over gRPC, reported by `/api/v1/status` |
| API contract version | `docs/api/openapi.yaml` `info.version` | Version of the management-API contract, independent of firmware releases |
| Document revisions | each document's own header (for example `PRODUCTION_DEPLOY.md` "Document revision") | Editorial revision of that document only |

## Versioning and stability (open-source policy, 2026-10-31)

- **Scheme:** `v0.MINOR.PATCH` while the project is pre-production. `Cargo.toml`
  `version` stays the single source; tags are signed (`git tag -s`).
- **No stability promise (0.x):** the console CLI, Python shim APIs, on-disk
  formats and network behavior may change between minor releases. Breaking
  changes are called out in `CHANGELOG.md`.
- **A release is not production sign-off.** Tagging a release does not clear
  any blocker in [PRODUCTION_READINESS.md](../PRODUCTION_READINESS.md); release
  notes and the site must keep saying so until that gate passes.
- **Contribution gate:** outside contributions carry a DCO `Signed-off-by`
  line (see `CONTRIBUTING.md`) from the first public release; automated DCO
  enforcement is an owner action and not yet configured. CODEOWNERS approval
  applies as before.
- **Legal artifacts per release:** `LICENSE`, `NOTICE` and `THIRD_PARTY.md` ship
  in the source archive; `check_third_party.py` must pass for the tagged commit.
- **A `1.0` tag** requires `make verify-production-readiness` to pass without
  `--allow-blockers` and an explicit decision by AI VOBIS LLC.

#!/usr/bin/env bash
# Generate SBOM in SPDX 2.3 + CycloneDX 1.5 formats per release.
# Frameworks: EO 14028, FDA 2023 cybersecurity premarket §IV.B,
#             IEC 81001-5-1 §5.4.3, ISO 27001 A.8.30
set -euo pipefail

VERSION="${1:-dev}"
OUT_DIR="dist/sbom/${VERSION}"
mkdir -p "${OUT_DIR}"

# Install tools (idempotent)
cargo install --locked cargo-cyclonedx 2>/dev/null || true
cargo install --locked cargo-sbom 2>/dev/null || true

# CycloneDX 1.5 JSON into $2 from the crate in the current directory.
# cargo-cyclonedx 0.5.x writes next to Cargo.toml (no --output-path; that
# flag is newer), so write a fixed name there and move it (2026-12-12).
cyclonedx_into() {
  cargo cyclonedx --format json --spec-version 1.5 --override-filename bom
  mv bom.json "$1/bom.json"
  # Workspace members get their own bom.json too; the root one covers them.
  find . -path ./target -prune -o -name bom.json -newer "$1/bom.json" -print -o \
    -path './crates/*/bom.json' -print | xargs rm -f
}

cyclonedx_into "${OUT_DIR}"

# Generate SPDX 2.3 JSON
cargo sbom --output-format=spdx_json_2_3 > "${OUT_DIR}/sbom.spdx.json"

# certsvc (separate host crate, own lockfile): second SBOM output, same tools
# and formats, under ${OUT_DIR}/certsvc/.
CERTSVC_OUT="$(pwd)/${OUT_DIR}/certsvc"
mkdir -p "${CERTSVC_OUT}"
(
  cd server/certsvc
  cyclonedx_into "${CERTSVC_OUT}"
  cargo sbom --output-format=spdx_json_2_3 > "${CERTSVC_OUT}/sbom.spdx.json"
)
python3 -c "import json; json.load(open('${CERTSVC_OUT}/sbom.spdx.json'))"

# Verify both files exist and parse
python3 -c "import json; json.load(open('${OUT_DIR}/sbom.spdx.json'))"
python3 -c "import json; json.load(open('${OUT_DIR}/bom.json'))" 2>/dev/null || \
  python3 -c "import json; json.load(open('${OUT_DIR}/$(ls ${OUT_DIR} | grep cyclone | head -1)'))"

# Print summary
echo "SBOM generated for version=${VERSION}"
ls -la "${OUT_DIR}"

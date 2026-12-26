#!/usr/bin/env bash
# TLS provider gate for server/certsvc (review I2/M2 of the 2026-11-28
# licence removal).  Frameworks: SOC 2 CC8.1, ISO 27001 A.8.30.
#
# certsvc compiles exactly one rustls provider (src/tls.rs):
#   - default:        aws-lc-rs (`tls-aws-lc`), hosted-only under the owner's
#                     decision of 2026-11-28 (deny.toml);
#   - ring-free:      `--no-default-features --features tls-rustcrypto`, the
#                     build for when certsvc must be shipped.
# deny.toml runs with all-features = true, so its `aws-lc-sys` exception cannot tell
# the two apart.  This script is the check that can: it builds and compiles
# the tests of BOTH variants and fails if ring or aws-lc appears anywhere in the
# ring-free variant's normal (non-dev, non-build) dependency graph, for any
# target.  CI (job `certsvc`), scripts/ci-local.sh and humans run this same
# file.
#
# Usage: server/certsvc/scripts/ring-free-check.sh   (from anywhere)
set -euo pipefail
cd "$(dirname "$0")/.."

ring_free=(--no-default-features --features tls-rustcrypto)

echo "ring-free-check: default (aws-lc-rs) build + tests compile"
cargo build --locked
cargo test --locked --no-run

echo "ring-free-check: ring-free (${ring_free[*]}) build + clippy + tests compile"
cargo build --locked "${ring_free[@]}"
cargo clippy --locked "${ring_free[@]}" -- -D clippy::correctness
cargo test --locked "${ring_free[@]}" --no-run

err=$(mktemp "${TMPDIR:-/tmp}/ring-free-check.XXXXXX")
trap 'rm -f "$err"' EXIT
for crate in ring aws-lc-rs aws-lc-sys; do
  echo "ring-free-check: cargo tree -i $crate -e normal --target all ${ring_free[*]}"
  status=0
  out=$(cargo tree --locked -i "$crate" -e normal --target all "${ring_free[@]}" 2>"$err") || status=$?
  if [ "$status" -ne 0 ] && ! grep -q 'did not match any packages' "$err"; then
    echo "ring-free-check: FAIL cargo tree exited $status" >&2
    cat "$err" >&2
    exit 1
  fi
  if [ -n "$out" ]; then
    echo "ring-free-check: FAIL $crate is in the ring-free build's normal graph:" >&2
    echo "$out" >&2
    exit 1
  fi
done

echo "ring-free-check: OK default=aws-lc-rs ring-free=tls-rustcrypto (build + test --no-run both; ring and aws-lc absent from the ring-free normal graph)"

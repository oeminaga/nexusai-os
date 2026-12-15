#!/usr/bin/env bash
# Supply-chain gate for server/certsvc (gate I7).
# Frameworks: SOC2 CC7.1, ISO 27001 A.8.8 + A.8.30, IEC 81001-5-1 §5.4.4
# Runs cargo-deny (licences, bans, sources, advisories) and cargo-audit
# against server/certsvc/Cargo.lock.  Advisory ignores live in ONE list here
# and must mirror [advisories].ignore in deny.toml.
set -euo pipefail
cd "$(dirname "$0")/.."

IGNORES=(
  RUSTSEC-2026-0374  # basic-toml unmaintained (askama derive, build-time)
  RUSTSEC-2026-0387  # crypto-bigint 0.5.5 pinned by p256 0.13
  RUSTSEC-2023-0071  # rsa 0.9 Marvin; fix needs rsa 0.10 migration
  RUSTSEC-2025-0134  # rustls-pemfile unmaintained, no safe upgrade
  RUSTSEC-2026-0459  # libsqlite3-sys: lockfile-only (sqlx macros), never built
  RUSTSEC-2026-0620  # curve25519-dalek 4.1.3 AVX-512 backend: nightly-only, never built on stable
  RUSTSEC-2024-0436  # paste unmaintained: proc-macro of rustls-rustcrypto, optional tls-rustcrypto only
)

ignore_args=()
for id in "${IGNORES[@]}"; do ignore_args+=(--ignore "$id"); done

# Drift check: the ids in deny.toml [advisories].ignore must equal IGNORES.
want=$(printf '%s\n' "${IGNORES[@]}" | sort)
have=$(sed -n '/^ignore = \[/,/^\]/p' deny.toml | grep -v '^[[:space:]]*#' | grep -o 'RUSTSEC-[0-9]*-[0-9]*' | sort)
if [ "$want" != "$have" ]; then
  echo "supply-chain: FAIL ignore list drift between scripts/supply-chain.sh IGNORES and deny.toml [advisories].ignore" >&2
  diff <(echo "$want") <(echo "$have") >&2 || true
  exit 1
fi

# CARGO_AUDIT_DB lets a host whose ~/.cargo/advisory-db is cargo-deny's
# layout point cargo-audit at its own clone.
audit_db=()
if [ -n "${CARGO_AUDIT_DB:-}" ]; then audit_db=(--db "$CARGO_AUDIT_DB"); fi

# `supply-chain.sh audit-json <abs-out>`: CI/nightly artifact mode (same ignores,
# JSON report, deny-check skipped because the cargo-deny job runs it).
if [ "${1:-}" = "audit-json" ]; then
  cargo audit --file Cargo.lock --json "${audit_db[@]+"${audit_db[@]}"}" ${ignore_args[@]+"${ignore_args[@]}"} > "${2:?output path}"
  exit 0
fi

cargo deny --manifest-path Cargo.toml check --config deny.toml
cargo audit --file Cargo.lock --deny warnings "${audit_db[@]+"${audit_db[@]}"}" ${ignore_args[@]+"${ignore_args[@]}"}

crates=$(grep -c '^\[\[package\]\]' Cargo.lock)
echo "supply-chain: OK deny=${crates} crates audit=${#IGNORES[@]} advisories ignored"

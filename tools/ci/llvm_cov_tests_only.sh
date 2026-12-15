#!/usr/bin/env bash
# Coverage JSON from the host TEST binaries only (CI gap plan Task 13,
# 2026-09-30).  `cargo llvm-cov --tests` also hands llvm-cov the host stub of
# the kernel bin (built because cargo builds a package's bins for every
# integration test, never executed): adding that object zeroed EVERY counter
# in the merged export (0/140k lines, while the per-binary export showed 81 %).
# Usage: tools/ci/llvm_cov_tests_only.sh <host-target> <out.json>
set -euo pipefail
TARGET="$1"; OUT="$2"
cargo llvm-cov clean --workspace >/dev/null 2>&1 || true
cargo llvm-cov --locked --target "$TARGET" --tests --no-report
DIR="target/llvm-cov-target"
BIN="$(rustc --print sysroot)/lib/rustlib/$(rustc -vV | sed -n 's/^host: //p')/bin"
"$BIN/llvm-profdata" merge -sparse "$DIR"/*.profraw -o "$DIR/tests-only.profdata"
objs=()
for t in kernel_unit_tests real_modules tls_client_certverify; do
    f="$(ls -t "$DIR/$TARGET/debug/deps/$t"-* 2>/dev/null | grep -v '\.d$' | head -1 || true)"
    [ -n "$f" ] && objs+=(-object "$f")
done
[ ${#objs[@]} -gt 0 ] || { echo "llvm_cov_tests_only: no test binaries found" >&2; exit 1; }
"$BIN/llvm-cov" export -format=text -summary-only -instr-profile="$DIR/tests-only.profdata" "${objs[@]}" > "$OUT"
# Per-line LCOV beside it (2026-10-01, CI final review I3): coverage_gate.py
# --lcov excludes #[cfg(test)] items inside src/ from the floors.
"$BIN/llvm-cov" export -format=lcov -instr-profile="$DIR/tests-only.profdata" "${objs[@]}" > "${OUT%.json}.lcov"
echo "llvm_cov_tests_only: $(( ${#objs[@]} / 2 )) test objects -> $OUT"

#!/usr/bin/env bash
# Reproduce the ubuntu-24.04-arm CI Rust jobs locally (CI gap plan Task 5).
# Why (2026-09-29): GitHub Actions has not run a job since June (billing,
# Owner Decision 1), and Linux-only failures (GNU ld, glibc headers under
# the MicroPython cross build) never show on the Mac.  Builds from a clean
# `git clone` of the committed HEAD — so it also proves clean-clone
# buildability — in an arm64 Ubuntu 24.04 container; rustup, the cargo
# registry and the target dir live in named volumes (host disk is ~96 %
# full; the host target/ is never touched).
# Usage: tools/ci/linux_local.sh {host-tests|build|matrix|all}
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
# Works from a git worktree too (where .git is a FILE): mount the common git
# dir read-only and check out exactly the committed HEAD (2026-09-30).
GIT_COMMON="$(cd "$REPO_ROOT" && cd "$(git rev-parse --git-common-dir)" && pwd)"
HEAD_SHA="$(git -C "$REPO_ROOT" rev-parse HEAD)"
ENGINE="${CONTAINER_ENGINE:-docker}"
MODE="${1:-all}"
"$ENGINE" run --rm --platform linux/arm64 \
    -v "$GIT_COMMON:/src.git:ro" \
    -v nexusai-ci-cargo:/root/.cargo \
    -v nexusai-ci-rustup:/root/.rustup \
    -v nexusai-ci-target:/target \
    -e CARGO_TARGET_DIR=/target -e MODE="$MODE" -e HEAD_SHA="$HEAD_SHA" \
    ubuntu:24.04 bash -euo pipefail -c '
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -q >/dev/null
        apt-get install -y -q --no-install-recommends ca-certificates curl git gcc libc6-dev make python3 >/dev/null
        git config --global --add safe.directory "*"
        git clone -q /src.git /work && cd /work && git checkout -q "$HEAD_SHA"
        if [ ! -x "$HOME/.cargo/bin/rustup" ]; then
            curl --proto "=https" --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal --default-toolchain none
        fi
        export PATH="$HOME/.cargo/bin:$PATH"
        channel=$(python3 -c "import tomllib;print(tomllib.load(open(\"rust-toolchain.toml\",\"rb\"))[\"toolchain\"][\"channel\"])")
        rustup toolchain install "$channel" --profile minimal --component rustfmt,clippy,rust-src,llvm-tools-preview --target aarch64-unknown-none
        host=$(rustc -vV | sed -n "s/^host: //p")
        export CROSS_COMPILE=aarch64-linux-gnu-
        case "$MODE" in
            host-tests) cargo test --locked --target "$host" --tests ;;
            build) bash scripts/fetch_micropython.sh
                   cargo build --locked --target aarch64-unknown-none
                   cargo build --locked --target aarch64-unknown-none --no-default-features ;;
            all) bash scripts/fetch_micropython.sh
                 cargo build --locked --target aarch64-unknown-none
                 cargo test --locked --target "$host" --tests ;;
            matrix) bash scripts/fetch_micropython.sh
                    python3 tools/ci/run_feature_matrix.py --all ;;
            *) echo "linux_local: unknown mode $MODE" >&2; exit 2 ;;
        esac'

#!/usr/bin/env bash
# Fetch the pinned MicroPython tree (upstream v1.22.2 + the NexusAI port
# patch) and prove it is the exact tree the shipped images were built from
# (git tree hash).  CI gap plan Task 3, 2026-09-29.
# Usage: scripts/fetch_micropython.sh [--dest DIR] [--with-unix]
#   --with-unix  also build ports/unix (tests/python/run_python_tests.sh)
set -euo pipefail
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# shellcheck source=../tools/third_party/micropython.pin
source "$REPO_ROOT/tools/third_party/micropython.pin"
DEST="$REPO_ROOT/third_party/micropython"
WITH_UNIX=0
while [ $# -gt 0 ]; do
    case "$1" in
        --dest) DEST="$2"; shift 2 ;;
        --with-unix) WITH_UNIX=1; shift ;;
        *) echo "fetch_micropython: unknown argument: $1" >&2; exit 2 ;;
    esac
done

sha256_of() {
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | awk '{print $1}'
    else shasum -a 256 "$1" | awk '{print $1}'; fi
}

patch_path="$REPO_ROOT/$MP_PATCH"
got_sha="$(sha256_of "$patch_path")"
if [ "$got_sha" != "$MP_PATCH_SHA256" ]; then
    echo "fetch_micropython: patch sha256 $got_sha != pinned $MP_PATCH_SHA256" >&2
    exit 1
fi

# `-e`, not `-d`: in a git submodule checkout `.git` is a FILE (gitdir:
# pointer).  `-d` sent submodules down the fetch branch, which would have
# re-initialised and re-checked-out the developer's submodule in place.
if [ -e "$DEST/.git" ]; then
    have="$(git -C "$DEST" rev-parse 'HEAD^{tree}')"
    if [ "$have" != "$MP_EXPECTED_TREE" ]; then
        echo "fetch_micropython: $DEST is at tree $have; the pin is $MP_EXPECTED_TREE." >&2
        echo "  It may hold local work: move it aside and re-run to fetch the pin." >&2
        exit 1
    fi
    echo "fetch_micropython: $DEST already at pinned tree $MP_EXPECTED_TREE"
else
    if [ -d "$DEST" ] && [ -n "$(ls -A "$DEST" 2>/dev/null)" ]; then
        echo "fetch_micropython: $DEST exists, is not a git checkout and is not empty; refusing to fetch into it" >&2
        exit 1
    fi
    mkdir -p "$DEST"
    git -C "$DEST" init -q
    git -C "$DEST" remote add origin "$MP_URL"
    git -C "$DEST" fetch -q --depth 1 origin "$MP_BASE_COMMIT"
    git -C "$DEST" checkout -q --detach FETCH_HEAD
    if [ "$(git -C "$DEST" rev-parse HEAD)" != "$MP_BASE_COMMIT" ]; then
        echo "fetch_micropython: fetched HEAD is not $MP_BASE_COMMIT" >&2
        exit 1
    fi
    git -C "$DEST" -c user.name="nexusai-fetch" -c user.email="fetch@invalid" am -q "$patch_path"
    have="$(git -C "$DEST" rev-parse 'HEAD^{tree}')"
    if [ "$have" != "$MP_EXPECTED_TREE" ]; then
        echo "fetch_micropython: patched tree $have != pinned $MP_EXPECTED_TREE" >&2
        exit 1
    fi
    echo "fetch_micropython: $MP_BASE_TAG + port patch -> tree $have"
fi

if [ "$WITH_UNIX" = 1 ]; then
    jobs="$(getconf _NPROCESSORS_ONLN)"
    make -C "$DEST/mpy-cross" -j"$jobs"
    make -C "$DEST/ports/unix" submodules
    # The port patch's VM hooks have no definition outside the kernel build:
    # link host defaults (tools/third_party/micropython_host_stubs.c).
    stubs_o="$DEST/ports/unix/nexusai_host_stubs.o"
    "${CC:-cc}" -c -O2 -o "$stubs_o" "$REPO_ROOT/tools/third_party/micropython_host_stubs.c"
    make -C "$DEST/ports/unix" -j"$jobs" MICROPY_PY_FFI=0 MICROPY_PY_BTREE=0 LDFLAGS_EXTRA="$stubs_o"
    echo "fetch_micropython: unix port at $DEST/ports/unix/build-standard/micropython"
fi

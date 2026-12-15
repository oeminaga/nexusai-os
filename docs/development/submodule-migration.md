# Submodule migration plan — qemu/ and third_party/

**Status:** MicroPython done 2026-09-29 as a pinned upstream commit + versioned patch (tools/third_party/micropython.pin, scripts/fetch_micropython.sh) instead of a fork submodule; qemu/ remains a local tool checkout (the system qemu-system-aarch64 is used).

## Why this exists

`qemu/` (1.7 GB) and `third_party/{micropython, micropython_lib}` (434 MB) are currently
on disk but not under git (excluded by `.gitignore`). For a clean clone to build, they
must come from somewhere. Three options:

1. **Git submodules** — pin to a specific upstream commit; clone-time `git submodule init`.
2. **Vendored snapshots committed via git-lfs** — bigger repo, simpler clone.
3. **Build-time fetch script** — `scripts/fetch_third_party.sh` downloads + checksum-verifies pinned tarballs.

## Recommendation

Submodules for `third_party/{micropython, micropython_lib}` (we want upstream tracking + the
ability to apply patches via fork). Build-time fetch with checksum for `qemu/` (we don't
patch it; we run it as a tool). Avoid LFS — adds operational complexity for a kernel-OS team.

## Tasks (separate session)

1. Identify the exact upstream commit each currently-on-disk copy is at:
   ```bash
   cd third_party/micropython && git rev-parse HEAD 2>/dev/null || \
     find . -name "py/version.h" -exec head {} \;
   ```
2. Create the fork(s) on the org's GitHub.
3. `git submodule add <fork-url> third_party/micropython`.
4. Update `gen_headers.py` build path documentation if anything changes.
5. CI: re-enable `submodules: recursive` in `actions/checkout@v4`.
6. Update `docs/development/branching.md` with submodule update workflow.

This is its own brainstorm cycle when prioritized — out of scope for SP-0 closure.

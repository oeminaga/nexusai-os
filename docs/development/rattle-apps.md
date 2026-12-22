# Rattle apps (experimental)

[Rattle](https://github.com/anthropics/rattle) is Anthropic's Rust-like,
dependently typed language, released as a research preview on 2026-12-17. You
can write a NexusAI OS app in it, compile it on your workstation, and run it
with `app run` in the same sandbox as [Rust apps](rust-apps.md).

**Read this first**

- Upstream says Rattle is not security audited, not maintained, has known
  holes, and should not be used in production. Use this to try the language.
- **An app built this way is not verified.** The build checks no proofs, and
  upstream's end-to-end theorem covers only its own x86-64 Linux backend, not
  the WebAssembly that runs here. What confines the app is the sandbox.
- The compiler build and the WebAssembly backend
  ([rattle-wasm](https://github.com/mikamika06/rattle-wasm)) are unofficial
  binaries. They are pinned by sha256 and run only in a container without
  network access.

Status: tested under QEMU (`make test-rattle-app`), not on a board.

## Build and run

You need Docker, `zstd` and about 1.5 GB of disk. On an Apple Silicon Mac,
Docker must emulate x86-64 with AVX2 (Rosetta does). The first build downloads
about 1.1 GB into `.cache/rattle/`; later ones take seconds.

```bash
make rattle-build APP=examples/rattleapps/tally   # -> target/nxapps/tally.wasm
```

An app is a folder with `src/main.rt`. The folder's name is the app's name: 1
to 24 characters from `[a-z0-9_-]`. Start the file with `#![dialect(Rust)]` to
write ordinary Rust-style code without contracts.

Copy the module to `/opt/nxapps/` on a device whose image has `wasm-apps`, then:

```text
app run tally 3 4 5
rattle on NexusAI: 3 numbers, sum of squares 50
app: tally exited 0
```

`make app-sign APP=tally ...` works as for Rust apps. A signature binds a
manifest to the module's bytes, so sign again after each build.

| Exit status | Meaning |
|---|---|
| what `main` returns | normal end |
| 132 | panic (message printed first), or `rattle: stack`, `rattle: heap`, `rattle: limit` |
| 133 | reached a construct the backend cannot compile; the build warned about it |

## Limits

Available: console input and output, arguments, clocks, sleeping, random
bytes, exit status. The environment is empty. Sandbox limits (64 MiB of
memory, 60 s by default) are those of [Rust apps](rust-apps.md#limits); the
program's own stack takes 8 MiB of the memory.

Not available: files, threads, sockets, C functions and fused multiply-add.
A program that needs one fails to build, with the missing call named:

```text
rattle: the program needs what the sandbox adapter does not provide: sys.openat
```

Several source files work through `mod`; several crates do not.

## How it works

`tools/rattle_app.py` compiles the source to Rattle's MIR, `rattle-wasm` turns
that into WebAssembly, and Binaryen merges in the adapter from `tools/rattle/`,
which translates the backend's system calls into the WASI calls the kernel
implements. The kernel itself knows nothing about Rattle. Design:
`docs/superpowers/specs/2026-12-21-rattle-apps-design.md`.

The module contains parts of Rattle's library (Apache-2.0, Copyright 2026
Anthropic PBC). If you distribute an app, include the license and notice files
from `.cache/rattle/tools/rattle-x86_64-linux/`.

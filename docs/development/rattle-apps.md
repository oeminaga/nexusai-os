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

## Files

`std::fs` works on the app's own folder, `/sandbox/<name>/` on the device. The
program sees it as both `/` and the current directory, and nothing outside it.
The app needs a [signed manifest](rust-apps.md) that grants `fs-read`,
`fs-write` or both; without one, every file call fails with "Operation not
permitted". `examples/rattleapps/notes` is a small app that keeps a file:

```text
app run notes add buy milk
app run notes list
1: buy milk
1 notes
```

Reading, writing, appending, seeking, metadata, renaming, listing, and
creating and removing files and folders are supported. Differences from Linux:

- **Call `file.close()?` after writing.** The device stores a file when it is
  closed, and Rattle, like Rust, ignores errors when a file is merely dropped.
  `fs::write` drops its file too. Whatever fails to be stored is still counted
  in the line `app run` prints at the end.
- `fs::rename` onto an existing name fails with "File exists" instead of
  replacing it.
- A folder with 128 entries or more cannot be listed: the kernel returns at
  most 128, so the call fails rather than leave some out.
- At most 10 folders can be read at the same time, which also bounds how deep
  `fs::remove_dir_all` goes.
- File times read as 1970; permissions and inode numbers mean nothing.
- `sync_all`, `sync_data`, `set_len`, `read_at`, `write_at`, links and changing
  the current directory are missing: a program that uses them does not build.
  So is `fs::copy`; use `fs::write(to, fs::read(from)?)`.

Size and name limits are those of [Rust apps](rust-apps.md#limits).

## Limits

Available: console input and output, arguments, clocks, sleeping, random
bytes, exit status, and [files](#files). The environment is empty. Sandbox limits (64 MiB of
memory, 60 s by default) are those of [Rust apps](rust-apps.md#limits); the
program's own stack takes 8 MiB of the memory.

Not available: threads, sockets, C functions and fused multiply-add.
A program that needs one fails to build, with the missing call named:

```text
rattle: the program needs what the sandbox adapter does not provide: sys.fsync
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

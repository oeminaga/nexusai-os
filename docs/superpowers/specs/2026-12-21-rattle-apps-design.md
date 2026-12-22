# Rattle apps in the Wasm sandbox - design

Status: approved 2026-12-21. Size: small project. EXPERIMENTAL.

## Intent

Let a developer write a NexusAI OS app in Rattle, Anthropic's Rust-like,
dependently typed language (research preview, released 2026-12-17,
<https://github.com/anthropics/rattle>), and run it with the existing
`app run` sandbox.

## Constraints found

- Upstream compiles only to x86-64 Linux. This OS is AArch64 without Linux.
- Upstream states Rattle is not security audited, is not maintained and has
  known holes. It must not be used for deployment.
- Upstream's end-to-end theorem covers its x86-64 backend only. A Wasm module
  made by another backend is not covered by it, whether or not the source's
  proofs were checked.

## Approaches

1. **Wasm app (chosen).** Community backend `rattle-wasm` compiles Rattle MIR
   to WebAssembly; a small adapter turns its imports into WASI. Keeps the
   sandbox, signing and audit unchanged. Depends on an unofficial tool.
2. Native AArch64. The community port targets Linux and covers a small subset;
   every app would also get native execution. Rejected.
3. Kernel code in Rattle. Needs a freestanding target that does not exist.
   Rejected.

For route 1 the adapter could have lived in the kernel (link `sys.*` and
`rattle.*` in `wasm_app.rs`). It lives on the HOST instead: the kernel gains no
attack surface and no dependency on an ABI that is days old.

## Design

- `tools/rattle/*.wat`: the adapter, merged into the app with Binaryen.
  `sys.wat` = Linux-shaped system calls over WASI, `rattle.wat` = abort, trap
  and float remainder, `start*.wat` = entry point, exit status and arguments.
  Scratch memory is the first 64 KiB page, which the backend leaves unused.
- `tools/rattle_app.py`: `fetch` (three pinned, sha256-checked downloads into
  `.cache/rattle/`) and `build <app dir>`. The third-party programs run only
  in a container: image pinned by digest, no network, no capabilities,
  read-only root and inputs, one writable output folder.
- An import that the adapter does not provide fails the build and is named.
  The finished module may import only calls the kernel implements.
- `make rattle-build APP=<dir>` writes `target/nxapps/<name>.wasm`; signing is
  the existing `make app-sign`.
- `examples/rattleapps/tally/`, `make test-rattle-app` (QEMU, two boots, the
  second signed), `tests/python/test_rattle_app.py`,
  `docs/development/rattle-apps.md`.

## Non-goals

Files (added the same day, see the addendum), threads, networking, C calls, fused multiply-add, proof checking,
running the compiler on the device, any kernel or board image change.

## Anti-goal

Nothing may say or imply that a Rattle app on this device is verified.

## Addendum, same day: files

The owner asked for file support. Still no kernel change: `tools/rattle/sys.wat`
now translates the 12 file calls `std::fs` makes (open, close, seek, stat in
four forms, list, make, remove, rename) to the WASI calls the kernel already
had, so the manifest grants, the operator FS ACL and the folder limit apply
unchanged.

- The kernel opens paths relative to the app's folder only. The adapter
  remembers each descriptor's path and joins it, which `remove_dir_all` needs.
- The kernel's position in a listing is an index, so entries removed during a
  listing would hide others. The adapter reads the folder whole and serves the
  program from that copy: 10 listings at once, in the first memory page, which
  `rattle-wasm` leaves unused.
- What the kernel cannot do is refused, not imitated: replacing a file by
  rename, listing 128 entries or more, `fsync`, `ftruncate`.

`examples/rattleapps/notes` covers this in `make test-rattle-app`.

## Addendum, 2026-12-22: checking proofs

The owner asked for proofs. `tools/rattle_app.py prove` runs the pinned
compiler's own steps (bodies, theorem, verdict) on a copy of the source, in the
same container; `new` writes an app with one proved contract. No kernel change.

- The anti-goal stands. The verdict is about the source as compiled for x86-64
  Linux. `rattle-wasm` does not accept the output of the proving run, so nothing
  ties the module to the proof except the same source and compiler, and the
  backend is unproved. The tool prints this with every pass.
- `build` does not run `prove`: it needs 3 GB more disk and as much memory, and
  a build that says nothing about proofs is easier to describe correctly.
- Library proofs are taken as recorded in the compiler's archive.
- `make test-rattle-prove` includes a wrong body, a false lemma and a hole, all
  of which must be refused.
- The VS Code extension, its CLI and the skill `nexusai-rattle` (Claude Code,
  Codex, Kimi Code) call the same tool. The skill forbids weakening a contract
  to make a proof pass.

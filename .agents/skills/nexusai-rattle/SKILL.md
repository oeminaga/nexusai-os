---
name: nexusai-rattle
description: Write, prove, build and deploy a Rattle app for NexusAI OS. Rattle is Anthropic's Rust-like language with contracts and machine-checked proofs (.rt sources, .antt proofs). Use for requests to create or change an app in examples/rattleapps, write or repair its contracts and proofs, or run it on a NexusAI device.
---

# Rattle apps on NexusAI OS

A Rattle app is a folder `examples/rattleapps/<name>/`:

- `src/main.rt`: the program, with contracts (`requires`, `ensures`) on its
  functions;
- `specs/*.antt`: definitions the contracts use (optional);
- `proofs/*.antt`: loop invariants and proofs (optional).

It is compiled on the PC to a WebAssembly module and runs with `app run` in the
device's sandbox. Read `docs/development/rattle-apps.md` before starting: it
lists what the sandbox offers and what the proof check covers. This is
experimental.

## Learn the language from its own documentation

Rattle is new. Do not write it from memory or guess that Rust or Lean syntax
works. Upstream publishes skills for coding agents, `skills/rattle` and
`skills/antt`, in https://github.com/anthropics/rattle; read them at commit
`3237c1496`, the version this repository pins. In this repository,
`examples/rattleapps/peak` is a small complete example with a loop invariant
and a proof by induction.

## Commands

```bash
node tools/vscode-nexusai/src/cli.js new-rattle-app --name my-app
node tools/vscode-nexusai/src/cli.js prove-rattle-app --name my-app
node tools/vscode-nexusai/src/cli.js build-rattle-app --name my-app
```

They need Docker and touch no device. The first proof check unpacks about 3 GB
and needs about 3 GB of memory in Docker; later ones take around half a minute.
Run one at a time.

## Write contracts and prove them

1. State what each function must do as an `ensures` before writing its body.
   Show the contracts to the user in plain words: a proof is only as good as
   the statement it proves, and only a person can say it is the right one.
2. Keep `main` thin. `println!` needs `#[unconfined]` on `main`, which then
   promises nothing, so put contracts on the functions it calls.
3. Run `prove-rattle-app` after every change. On `NOT PROVED`, read the open
   goal in the output and look it up in upstream's `references/errors.md`. A
   loop usually needs an invariant that says what holds after each step.
4. If a goal looks false, the code may be wrong. Try a small case by hand.

Rules:

- Never weaken or remove a contract, add a `requires`, or mark a function
  `#[partial]` or `#[unconfined]` just to make the check pass. If one of these
  is right, say so and let the user decide.
- An impossible `requires` proves anything. Break the body on purpose once and
  check that the proof is refused.
- Quote the tool's result as it is, including what is not covered.
- Say "source proofs checked". Never call the app, the module or the device
  "verified": the check covers the source as compiled for x86-64 Linux, not the
  WebAssembly module that runs on the device.
- A program without contracts can pass too. That shows only that it has no
  undefined behaviour, not that its answers are right.

## Build, deploy and run

`build-rattle-app` writes `target/nxapps/<name>.wasm`. It does not run the proof
check, so run both on the same source.

Pushing an app changes a device. Before it, confirm the target host and the app
with the user; an explicit deployment command from the user is that
confirmation. Never add `--insecure` except for an explicit isolated-lab
request, and never read or print private-key contents.

```bash
python3 tools/nxdev.py --host 192.168.1.50 --port 22 --user admin \
  --identity /path/to/admin_key --known-hosts /path/to/known_hosts \
  app push my-app target/nxapps/my-app.wasm --run
```

An app that uses files needs a manifest signed with a key the device trusts;
the guide shows the steps. The user makes and holds that key.

## Report

Say which commands ran and their results, which functions have contracts and
what those promise, and whether the app ran in QEMU, on a board, or not at all.

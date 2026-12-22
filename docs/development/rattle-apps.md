# Rattle apps (experimental)

[Rattle](https://github.com/anthropics/rattle) is Anthropic's Rust-like,
dependently typed language, released as a research preview on 2026-12-17. You
can write a NexusAI OS app in it, compile it on your workstation, and run it
with `app run` in the same sandbox as [Rust apps](rust-apps.md).

**Read this first**

- Upstream says Rattle is not security audited, not maintained, has known
  holes, and should not be used in production. Use this to try the language.
- **An app built this way is not verified.** You can
  [check the proofs of its source](#check-proofs), but that says nothing about
  the WebAssembly module that runs here. What confines the app is the sandbox.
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

## Check proofs

In Rattle you can state what a function must do, and the compiler checks a proof
of it. Start an app that has such a contract, and check it:

```bash
make rattle-new APP=examples/rattleapps/myapp
make rattle-prove APP=examples/rattleapps/myapp
```

```text
rattle-prove: myapp: source proofs checked (source sha256 ...)
  shown: no undefined behaviour, and the contracts of percent
  not covered: the WebAssembly module that runs on the device
```

The first check unpacks about 3 GB more and needs about 3 GB of memory in
Docker. Later ones take around half a minute. If something does not hold, you
get `NOT PROVED` and the goals that stayed open.

The contract stands in the source, between a function's head and its body:

```rust
fn peak(items: &[u32]) -> u32
    ensures same { result ≡ specs.largest items.now }
```

`specs/` holds definitions that contracts use, `proofs/` the loop invariants and
proofs. [`peak`](../../examples/rattleapps/peak/) has all three, including a
proof by induction. Rattle's own
[skill files](https://github.com/anthropics/rattle/tree/main/skills) are the
best introduction to writing them.

**What a passing check tells you**

- The source has no undefined behaviour, and every contract in it holds, for
  the program as compiled for x86-64 Linux.
- A program without contracts can pass too, as `tally` does. That is only the
  first half: it may still panic, never end, or print a wrong answer.
- `main` promises nothing here: `println!` needs `#[unconfined]`. Put the
  contracts on the functions it calls.

**What it does not tell you**

- Anything about the module on the device. `rattle-build` compiles the same
  source with the same compiler, but in a separate run and through an unproved
  backend, and it does not run the check. The printed sha256 names the source
  that was checked.
- That the contract says what you meant. Read it, or have someone else do so.
- That the checker is right. Upstream lists what it trusts, and the proofs of
  Rattle's own library are taken as recorded, not checked again here.

A program that uses parts of the library that have no proofs is refused.

### In VS Code and with a coding assistant

The [extension](../../tools/vscode-nexusai/README.md) has **New Rattle App**,
**Check Rattle Proofs**, **Build Rattle App** and **Build, Deploy and Run Rattle
App**. For Claude Code, Codex and Kimi Code, the skill `nexusai-rattle` covers
the same steps; see [AI coding assistants](ai-coding-assistants.md).

## Run the examples on a board

The Orange Pi 5B and 5 Plus images already contain the sandbox, so you do not
build or flash anything for this. You need the board on your network, SSH set
up as in [Remote development with `nxdev`](remote-developer-tool.md), and the
board's own console for `guess` and for the signing keys. The
[examples](../../examples/rattleapps/README.md) have run in QEMU, not on a board
yet: reports are welcome.

**Already in your image?** `make flash` puts the examples you have built into
the image, so after `make rattle-examples` and a flash they are there with
nothing to push: type `app list` at the board's console, then
`app run tally 3 4 5`. They are unsigned, so `notes` and `readings` still need
steps 3 and 4. To add an app to a board without flashing it, start here:

**1. Build them all on your PC.**

```bash
make rattle-examples
```

**2. Push and run the ones that need no permission.** Use your board's address:

```bash
NXDEV=(python3 tools/nxdev.py --host 192.168.1.50 --port 22 --user admin
  --identity ~/.ssh/nexusai_admin --known-hosts ~/.ssh/nexusai_known_hosts)

"${NXDEV[@]}" app push tally target/nxapps/tally.wasm --run -- 3 4 5
"${NXDEV[@]}" app push speed target/nxapps/speed.wasm --run
"${NXDEV[@]}" app push peak target/nxapps/peak.wasm --run -- 3 41 7
"${NXDEV[@]}" app push guess target/nxapps/guess.wasm
```

`speed` prints a time for each job and checks the answers:

```text
primes: <time> ms, answer 17984 correct
sort: <time> ms, answer 20000 correct
pi: <time> ms, answer 3141593 correct
app: speed exited 0
```

`guess` reads the keyboard, so start it at the board's console:
`app run --time 600 guess`.

**3. Let `readings` and `notes` use files.** They need a manifest signed with a
key the board trusts. If your board already has sandbox keys, sign with those
and go to step 4. Otherwise make a pair for your lab, once:

```bash
mkdir -p .state/lab-keys
python3 tools/sign_sandbox_manifest.py keygen \
  --priv-out .state/lab-keys/sandbox.pem --pub-out .state/lab-keys/sandbox.pub.raw
python3 tools/sign_ota_manifest.py keygen --algorithm ml-dsa-65 \
  --out .state/lab-keys/sandbox_mldsa65.pem

"${NXDEV[@]}" push .state/lab-keys/sandbox.pub.raw /var/sandbox.pub.raw
"${NXDEV[@]}" push .state/lab-keys/sandbox_mldsa65.pub /var/sandbox_mldsa65.pub
```

Then at the board's console. **This decides whose apps get permissions on the
board**, so look first: if `ls /nexusai-ops/keys` lists `sandbox.pub.raw`, stop
and use the key that belongs to it.

```text
ls /nexusai-ops/keys
fs acl set rw /nexusai-ops
mkdir /nexusai-ops
mkdir /nexusai-ops/keys
cp /var/sandbox.pub.raw /nexusai-ops/keys/sandbox.pub.raw
cp /var/sandbox_mldsa65.pub /nexusai-ops/keys/sandbox_mldsa65.pub
fs acl remove /nexusai-ops
```

Restart the board: it reads the keys at boot.

**4. Sign, push and run them.**

```bash
KEYS=(KEY=.state/lab-keys/sandbox.pem PQ_KEY=.state/lab-keys/sandbox_mldsa65.pem)
make app-sign APP=notes "${KEYS[@]}" SCRIPT_ID=42 VERSION=1 CAPS=fs-read,fs-write
make app-sign APP=readings "${KEYS[@]}" SCRIPT_ID=43 VERSION=1 CAPS=fs-read

"${NXDEV[@]}" app push notes target/nxapps/notes.wasm \
  --manifest target/nxapps/notes.nsmf --run -- add buy milk
"${NXDEV[@]}" push examples/rattleapps/readings/readings.csv /sandbox/readings/readings.csv
"${NXDEV[@]}" app push readings target/nxapps/readings.wasm \
  --manifest target/nxapps/readings.nsmf --run
```

```text
08:00        20.5 #
09:00        21.0 #####
...
7 readings: lowest 20.5, highest 24.0, mean 22.40
1 lines skipped
app: readings exited 0
```

`app run notes check` tries every file call on the board's own storage and
cleans up after itself.

| You see | Do this |
|---|---|
| `app: not in this image` | the image lacks the sandbox; flash a current 5B or 5 Plus image |
| `Operation not permitted` | the app has no manifest: step 3 |
| `refused: module hash does not match its manifest` | you rebuilt the app: sign it again with a higher `VERSION` |
| `refused:` with another reason | the board does not trust the key, or was not restarted after step 3 |
| `timed out after 60 s` | give it longer: `app run --time 600 <name>` |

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
implements. `prove` runs the compiler's own three steps instead (bodies, theorem,
verdict) on a copy of the source. The kernel itself knows nothing about Rattle. Design:
`docs/superpowers/specs/2026-12-21-rattle-apps-design.md`.

The module contains parts of Rattle's library (Apache-2.0, Copyright 2026
Anthropic PBC). If you distribute an app, include the license and notice files
from `.cache/rattle/tools/rattle-x86_64-linux/`.

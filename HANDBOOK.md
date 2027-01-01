# NexusAI OS — Operator Handbook

> A bare-metal AArch64 operating system designed for HIPAA-bound medical-device
> deployments.  Rust kernel, MicroPython sandbox, integrated mTLS / SSH /
> gRPC stacks, end-to-end audit logging, and a complete provisioning +
> internal-audit toolchain.

This handbook is the single document an operator, developer, or auditor
should read first.  Every section links out to the focused reference
docs that go deeper on individual topics.

| Audience | Start at |
|----------|----------|
| **Operator** booting + running a device for the first time | [§3 Quick start](#3-quick-start) |
| **Operator** taking a device to production | [§9 Production deployment](#9-production-deployment) |
| **Developer** building from source / extending the kernel | [§12 Development](#12-development) |
| **App developer** writing Python / Rust apps for the OS | [docs/development/APP_DEVELOPMENT.md](docs/development/APP_DEVELOPMENT.md) |
| **Auditor** assessing the codebase | [§11 Internal audit toolkit](#11-internal-audit-toolkit) |
| **Anyone** lost mid-boot or mid-handshake | [§13 Troubleshooting](#13-troubleshooting) |

## Table of contents

1. [Introduction](#1-introduction)
2. [Architecture overview](#2-architecture-overview)
3. [Quick start](#3-quick-start)
4. [Console operations](#4-console-operations)
5. [Configuration](#5-configuration)
6. [Security model](#6-security-model)
7. [Networking](#7-networking)
8. [LLM integration](#8-llm-integration)
9. [Production deployment](#9-production-deployment)
10. [Per-device provisioning](#10-per-device-provisioning)
11. [Internal audit toolkit](#11-internal-audit-toolkit)
12. [Development](#12-development)
13. [Troubleshooting](#13-troubleshooting)
14. [Reference](#14-reference)

---

## 1. Introduction

### What NexusAI OS is

NexusAI OS is a **single-binary bare-metal OS** that boots from a flat
image on AArch64 hardware (or in QEMU).  It runs a Rust kernel hosting
its own scheduler, page-table layer, network stack, TLS implementation,
and a sandboxed Python VM (MicroPython by default, with a hand-rolled
fallback interpreter).  Everything ships in one ELF. MicroPython and
agent-generated code run at EL1 in the kernel address space via direct
FFI (RFC 0001); EL0 runs only signed driver packages and `rtos exec`
static ELFs. Scripts are limited by the capability
sandbox (today one default identity, path scoping off) plus RBAC.

### Who it's for

The default deployment posture is **HIPAA-bound clinical-or-adjacent
workloads**: edge inference appliances, hospital-internal data
pipelines, devices that touch PHI in motion or at rest.  The
defaults assume that posture — "production" means HIPAA mode is on, the
BAA is signed, every remote endpoint is pinned, every per-device
identity is unique, and privileged operations are audit-logged to a
hash chain. These are release targets — see docs/PRODUCTION_READINESS.md.

For non-clinical bench / CI / dev work, every gate has a documented
escape hatch (`hipaa mode-off`, `--mode dev`, etc.) — but the escape
hatches are explicit and auditable, not silent.

### Key properties

| Property | What it means here |
|---|---|
| **No std on the device** | Kernel runs `no_std` against `aarch64-unknown-none`; standard library functions go through `kernel::*` modules. |
| **Kernel address space** | MicroPython and agent-generated code run at EL1 (RFC 0001); EL0 runs only signed driver packages and `rtos exec` static ELFs. |
| **Cooperative + IRQ-disabled critical sections** | Spinlocks acquire IRQ-safely via DAIF mask; no preemption holes inside lock regions. |
| **TLS 1.3 only** | No SSL / TLS ≤ 1.2.  X25519MLKEM768 key agreement, ML-DSA-65 identities; classical only with `NEXUSAI_ALLOW_CLASSICAL=1`. |
| **mTLS by default for HTTPS / gRPC** | Server cert pinning outbound, client cert pinning + scope policy inbound. |
| **Hash-chained audit log** | Security events land a hash-chained `AuditEntry` in /var/log/audit.chain with wall-clock stamps (TIME-001). Every CLI verb (console + SSH) is audited at dispatch (CONSOLE_COMMAND, 2026-10-23); `audit verify` re-verifies the chain on demand and each boot verifies the persisted segment. Limit: each RK3588 boot's first entry links to a zero seed (AUDIT). |
| **Tamper-evident auth-session binding** | Every network session is bound to its peer cert / pubkey at handshake; replay from a different identity is rejected at every privileged dispatch site. |

### What it isn't

- Not a general-purpose desktop / server OS.  No fork/exec model, no POSIX, no general shell.
- Not multi-tenant in the cloud sense.  Single-fleet, single-operator-org.
- Not Linux-binary-compatible.  ELF format, but no ABI surface for stock binaries.
- Not Common Criteria or FIPS-validated as shipped — the cryptography is RustCrypto upstream, not a FIPS-validated module, and the system as a whole is not certified.  See [§9 Production deployment](#9-production-deployment) for the external-audit requirement.

---

## 2. Architecture overview

### Boot flow

```
   reset → bootloader
          ↓
   src/boot.S            ← assembly: stack + page tables + jump to Rust
          ↓
   src/main.rs           ← kmain
          ↓
   ┌────────────────────────────────────────────────────────────┐
   │ Phase 1 — Hardware bring-up                                 │
   │   * UART early                                              │
   │   * heap + frame allocator                                  │
   │   * MMU + TTBR0/TTBR1                                       │
   │   * GIC + per-CPU timer                                     │
   ├────────────────────────────────────────────────────────────┤
   │ Phase 2 — Trust + identity                                  │
   │   * branding (DEVICE_ID, SERIAL_NUMBER, MANUFACTURER)        │
   │   * security_config + HIPAA-mode-override file (dev)         │
   │   * key_hierarchy (HKDF-SHA256 from provisioned seed)        │
   │   * audit log root + tamper-chain anchor                     │
   ├────────────────────────────────────────────────────────────┤
   │ Phase 3 — Persistent state                                   │
   │   * fs (ChaCha20 XOR data, HMAC metadata, no data tag)       │
   │   * SSH host key: provisioned > seed-derived > ephemeral     │
   │   * tls pinfile + revoke file load                           │
   │   * server-pin file load                                     │
   │   * cert scope policy load                                   │
   ├────────────────────────────────────────────────────────────┤
   │ Phase 4 — Services                                           │
   │   * sshd                                                     │
   │   * https + gRPC                                             │
   │   * supervisor / scheduler                                   │
   │   * LLM runtime (local) + llm_remote (cloud)                 │
   │   * sandbox / Python VM                                      │
   │   * GUI (if VGA + display configured)                        │
   ├────────────────────────────────────────────────────────────┤
   │ Phase 5 — Console                                            │
   │   * UART REPL ready                                          │
   │   * SSH listener up (key policy met)                         │
   │   * "DigiCyst ready" banner                                  │
   └────────────────────────────────────────────────────────────┘
```

### Module map

| Path | Role |
|------|------|
| [src/main.rs](src/main.rs) | kmain — boot orchestration |
| [src/boot.S](src/boot.S) | Pre-MMU AArch64 bring-up |
| src/kernel/audit.rs | Tamper-evident audit log |
| src/kernel/auth/ | Sessions, MFA, peer-pin registry, step-up |
| src/kernel/cli.rs | UART/SSH REPL with built-in Python interpreter |
| src/kernel/crypto.rs | RustCrypto wrappers (HMAC, AES-GCM, PBKDF2) |
| src/kernel/fs.rs | Encrypted filesystem |
| src/kernel/grpc.rs / src/kernel/http2.rs / src/kernel/https.rs | Inbound network |
| src/kernel/https_client.rs / src/kernel/tls_client.rs | Outbound HTTPS / TLS |
| src/kernel/ipc.rs | Pipes, signals, shared memory (capability-gated) |
| src/kernel/key_hierarchy.rs | HKDF-SHA256 key tree from provisioned seed |
| src/kernel/llm_*.rs | Local + remote LLM runtime |
| src/kernel/python.rs | MicroPython FFI + fallback Python VM |
| src/kernel/rbac.rs | Role-based access control |
| src/kernel/security_config.rs | HIPAA toggles + secure vault |
| src/kernel/server_pin.rs | Outbound TLS server-cert pinning |
| src/kernel/session.rs | Zero-trust scope policy + cert binding |
| src/kernel/sshd.rs | SSH server (`sunset` based) |
| src/kernel/syscall.rs | Syscall ABI |
| src/kernel/tls.rs | TLS 1.3 server |
| src/kernel/vm.rs | ProcessPageTable + VA management |
| src/kernel/wm.rs | Window manager (GUI mode) |

Design rationales for the hardening waves (peer-pin, SHM PA→VA, TLS,
sandbox, parsers) live in the modules' dated comments and docs/rfcs/.

---

## 3. Quick start

### Prerequisites

```sh
# macOS (the supported dev host)
brew install rustup qemu expect az openssl
rustup target add aarch64-unknown-none

# Linux (Debian/Ubuntu)
sudo apt install rustup qemu-system-arm expect openssl ssh azure-cli
rustup target add aarch64-unknown-none
```

### Build and boot in QEMU

```sh
git clone <repo> nexusai
cd nexusai
make build                  # produces target/aarch64-unknown-none/debug/nexusai
make run                    # boots in QEMU virt
```

Within ~10 seconds you'll see the boot logo, a stream of `nexusai: …`
status lines, and finally:

```
DigiCyst Medical Device Platform 1.0
root@DigiCyst ~ %
```

That's the UART console.  Try:

```
root@DigiCyst ~ % help
root@DigiCyst ~ % security
root@DigiCyst ~ % hipaa status
```

### First SSH login

The SSH daemon starts at boot; port 22 opens only when the admin key the
key policy requires is usable (else gated; `sshd status`). No password by default:

```sh
ssh root@localhost -p <forwarded-port>
```

See [docs/aarch64-kvm.md](docs/aarch64-kvm.md) for native-speed
(KVM-accelerated) bring-up on aarch64 Linux hosts.

### First LLM chat

The fastest path is **dev mode** (no HIPAA, no production cert):

```sh
make audit-run-llm-azure \
    ACCOUNT=my-azure-openai-account \
    RESOURCE_GROUP=my-rg \
    AUDIT_MODE=dev
```

This wrapper:
- Verifies your `az login`,
- Resolves the Azure leaf-cert SHA-256,
- Stages it into the boot image's pin file,
- Stages a HIPAA-off override (because `AUDIT_MODE=dev`),
- Hands off to `make run-llm-azure`.

At the prompt:

```
root@DigiCyst ~ % what is the capital of Iceland?
console: contacting Azure OpenAI…
```

For production-mode LLM, see [§8 LLM integration](#8-llm-integration).

---

## 4. Console operations

The UART/SSH REPL is the day-to-day operator interface.  Commands are
single-word or `<cmd> <subcmd>`; tab-completes, `help` lists.

### Multilingual (UTF-8) input

The console accepts UTF-8 directly — type or paste BMP scripts (CJK,
Cyrillic, Greek, Arabic, Hindi, …) over the serial console or SSH and the
line editor handles them correctly: cursor movement and delete step by
codepoint, wide glyphs (CJK) count as two columns on redraw, and the
persisted logs (`/var/log/console.log`, audit fields) store the text
unmangled.  The same applies to chat: non-ASCII input routes to the model,
never to "unknown command", and the local tokenizer + remote LLM path are
Unicode-correct end to end.

| Command | Effect |
|---|---|
| `language` | Show the agent reply language and the supported list |
| `language <name>` | Agent replies in that language (spanish, french, german, italian, portuguese, russian, greek, chinese, japanese, korean, arabic, hindi) |
| `language english` | Reset to the default (English) |

The GUI renders the chosen script via the bundled Unifont pipeline (wide
glyphs, Arabic shaping + RTL).  Limitations: physical USB keyboards stay
US QWERTY (no layouts/AltGr/dead keys) — script input comes over
serial/SSH; emoji and other astral-plane glyphs are out of scope (BMP
only, non-BMP renders as the fallback box on the GUI); bidi is the simple
Arabic RTL path, not full UAX#9.

### On-device handbook

A curated usage guide is compiled into the kernel image
(`docs/ondevice_handbook/*.md`) and auto-indexed into the RAG store at
boot when the index is empty — so it works on first boot, on boards with
ephemeral (per-boot-key) filesystems, and after `rag clear`, with no
image-staging step and no model required for search.

| Command | Effect |
|---|---|
| `handbook` / `handbook list` | List built-in topics |
| `handbook show <topic>` | Print a topic in the pager |
| `handbook search <terms>` | Keyword search over handbook passages (no LLM) |
| `handbook ask <question>` | Answer grounded in handbook chunks (same pipeline as `rag answer`). On the local route the matching passages are printed verbatim (grounded synthesis is a remote-model capability); a remote route generates from them. Low-confidence retrieval prints the closest passages instead of generating |

Console chat uses the handbook on both routes: on remote routes the top
chunks are prepended to the prompt (auto-RAG) for the remote model to
synthesize.  On local routes, usage questions (top retrieval hit is a
handbook passage) are answered by printing the matching passages directly
— no inference.  Board evidence 2026-09-06: the local 1.5B Q4 ignored or
degenerated on injected context in every prompt shape tried, so grounded
synthesis is a remote-model capability; direct passages are instant and
accurate by construction.  LLM-authored plans can consult the handbook
through the built-in `handbook_search` tool.

To edit the content: edit the Markdown files, rebuild, reflash — the
host tests pin per-topic size (≤ 8 KiB) and total index headroom.

When no model can serve a chat turn (feature off, nothing loaded, remote
unreachable), the console answers usage questions from the handbook
instead of the old dead-end "no AI model available" — the RAG engine is
pure lexical hashing, so this works with zero LLM capacity.

### Markdown rendering

Model answers and markdown files print rendered — headings, bold,
italic, inline code, bullet lists, links and fenced code blocks come out
styled (ANSI) instead of as raw `**`/`#` litter.  The renderer is
streaming-safe (emphasis split across token boundaries still renders)
and conservative: `2*3*4`, `snake_case` and unmatched delimiters stay
literal.  It is on by default and costs plain-text answers nothing.

| Command | Effect |
|---|---|
| `md` / `md status` | Show whether rendering is on |
| `md off` / `md on` | Disable/enable rendering of model output (session-scoped) |
| `md <path>` | Render a markdown file through the pager (e.g. `md /etc/agentic/skills/<name>/SKILL.md`) |

While rendering is on, the chat system instruction swaps its "plain
ASCII, no markdown" tone rule for the markdown-allowing variant
(`tone_markdown`, overridable like every prompt fragment via
`llm prompt set`), so models may actually use the markup the console
renders.  `md off` restores both the raw passthrough and the
plain-ASCII instruction.

### HDMI input

Two ways to capture an external HDMI source, depending on the board:

On-chip port (Orange Pi 5 Plus / 5 Ultra only — the 5B has no HDMI input
jack, and the 5/5B RK3588S can't help that; works on the 5 Plus, up to
4K60): the kernel serves EDID + HPD itself; boot blits one frame to the
panel (`video: HDMI-RX frame shown via RGA`), then `camera hdmi [<WxH>] [fps]`, `camera capture <path>`
work as with any camera. Plugging a source in *after* boot is handled by
the input hotplug poller (`src/drivers/hdmi_rx_hotplug_rk3588.rs`, on by
default): it watches the receiver's TMDS lock at 5 Hz, and on an attach
re-initialises the receiver and presents one frame — watch for
`nexusai: hdmirx hotplug: frame presented`. Control it with
`camera hdmi hotplug [on|off|status|show]` (`show` presents one frame on
demand). For continuous video rather than the single auto-presented
frame, open the camera pipeline (`camera hdmi`, `camera stream`).

USB capture dongles (any board with USB host, feature `usb-uvc`, e.g.
MacroSilicon MS2109 — the only option on the 5B): plug in anywhere — each
xHCI controller hosts up to two devices (dongle + keyboard coexist), and
front-port USB2 input uses the independent OHCI path. Watch for
`uvc: streaming <fmt> <WxH>`, then use `camera usb [<WxH>] [fps]` (with
`WxH` the dongle is re-probed to that exact mode — see `camera modes` for
the parsed formats with per-mode bandwidth verdicts; `camera diag` dumps
the streaming counters; `camera xdump <addr> <count>` reads MS2109 XDATA
bytes via its HID feature-report mailbox). MJPEG
dongles decode in software. Two USB cameras: `camera list|use|both`
(board-unverified); bring-up status:
see `src/drivers/hdmi_rx_rk3588.rs` (on-chip) and `src/drivers/usb_uvc.rs`
(USB) headers.

### Demos

Run these to see the device working (synthetic data, ESC closes). Full list
with what each shows: [docs/demos.md](docs/demos.md).

- Medical screens: `monitor <name> demo` for `anesthesia_or`, `induction`,
  `or_controller`, `gastroscopy`, `colonoscopy`, `urethrocystoscopy`, `turbt`, `turp`, `endoscopy_gi`, `uro_endoscopy`, `central_station`,
  `icu_bedside`, `us_live`, `vent_monitor`, `neuro_monitor`, `nicu_monitor`,
  `ctg_monitor`, `sleep_monitor`, `ecmo_monitor`, `crrt_monitor`,
  `home_monitor`; `monitor list` shows all.
- Graphics: `gui demo`, `gui widgets`, `video demo`, `vga 3d-demo`,
  `vga gl-demo`, `barcode qr hello`.
- Fonts: `font list`, `font sample inter`, `font default inter|builtin`,
  `font install <path.nxf>` (guide `docs/gui/fonts.md`).
- AI: `ai nxgraph selftest`, `agents demo`. Apps: `app run hello`.
- GUI templates: ask in words, e.g. `write a gui stopwatch`.

### Status commands

| Command | What it shows |
|---|---|
| `help` | List of available top-level commands |
| `security` | HIPAA gate + reason, encryption at rest |
| `hipaa status` | HIPAA bits + `validate_hipaa()` verdict |
| `npu` | NPU subsystem status (if applicable) |
| `iommu [status\|off\|on]` | NPU DMA isolation (RK3588 IOMMU): `mode=isolated` or `mode=bypass reason=<why>` (QEMU: `NoHardware`), quarantine, faults.  `off`/`on` = audited kill switch, applied at the next NPU job; a fault quarantine lasts until reboot.  Board verification pending |
| `ota` | Over-the-air-update state (current slot, last-checked, rollback armed) |
| `fs` | Filesystem status (encryption, mount points, used / free) |
| `htop` / `htop watch` / `htop gui` | Unix-style CPU/Mem meter bars + task table (services, EL0 processes), followed by the greppable `htop key=value` snapshot lines |
| `mem` | RAM occupation (totals, heap split, pressure) + processes, services, LLM workers and sandbox memory resident in RAM (`free`/`meminfo` print RAM totals only) |
| `server-pin status` | Server-pin registry summary (strict mode + entry count) |

### Mutating commands

All mutators emit audit rows: `ConfigChange` for configuration, and —
since 2026-10-20 — `DataWrite`/`DataDelete` (`fs_write`/`fs_delete`/
`sftp_write`/`sftp_delete` resources) for every successful console or SFTP
file mutation; ACL denials log `CapabilityDeny`. Read operations are not
logged (too noisy to be useful); denied reads are.

**File/folder permissions (2026-10-20):** file-mutating console commands
(`write`, `append`, `writehex`, `appendhex`, `touch`, `cp`, `mkdir`, `rm`,
`rmdir`, `mv`, the `edit`/`nano` save, vga/camera capture saves) and the
SFTP server's write operations are governed by the operator FS ACL. Manage
it with `fs acl list` / `fs acl check <path>` / `fs acl set <ro|rw|deny>
<prefix>` / `fs acl remove <prefix>` — longest matching prefix wins;
`deny` blocks reads as well as writes. Defaults: `/var`, `/rec`,
`/sandbox`, `/opt/nxskills`, `/opt/nxapps`, `/opt/nxmodels`, `/videos` and `/agent-chat.py` are `rw`,
everything else `ro`. The table persists in `/etc/agentic/fs_acl.conf`
(writable only by the kernel — the ACL cannot be edited around the audited
verb). OTA and the audited config stores write through their own channels.
System files stay closed whatever the table says: the audit files
`audit.chain`, `audit.chain.prev`, `audit.seed` and `audit.format` in
`/var/log` can be read but not written, renamed or removed, and neither can
the folder `/var/log` itself. `fs acl check` shows it.
A `deny` or `ro` rule on a folder also covers the folder's own name, and a
folder with a rule inside it cannot be renamed or moved: remove the rule first.
`deny` hides the names in a folder as well: `ls`, `stat`, Tab completion, the
file search, `rec`, SFTP and Python show nothing from it, and no command opens a
file there (models, videos, scripts, `rag`). A closed recording is not exported,
and a copy made before is no longer read or served. Its name stays visible in
`ls /export`, and on a USB drive already connected until `usb share refresh`.
With certificates one closed recording blocks new USB sessions until you
`rec unexport` it; a running one ends when that recording or the index is read.
A file you open inside a closed folder can be read by its path but is not listed.

| Command | Effect |
|---|---|
| `app run [--time <s>] <name> [args]` | Run a sandboxed Rust/Wasm app from `/opt/nxapps` (feature `wasm-apps`); `app list`, `app info <name>`; signed manifests grant capabilities — `docs/development/rust-apps.md` |
| `hipaa baa-sign` / `hipaa baa-revoke` | Flip the BAA-signed bit |
| `hipaa mode-on` / `hipaa mode-off` | Flip HIPAA mode |
| `server-pin add\|add-ca <host> <hex>` | Pin a leaf cert, or trust its CA cert |
| `server-pin remove\|remove-ca <host>` | Revoke pins / CA anchors |
| `server-pin strict on` / `off` | Toggle strict mode (refuse unpinned hosts) |
| `reboot [delay-secs]` | Schedule a safe reboot |
| `shutdown [delay-secs]` | Schedule power-off |

### Python REPL

Type `python` to enter the embedded Python REPL, or
`python <expr>` to evaluate a one-liner.  In the REPL, block openers
(`def`, `if`, `for`, …) continue onto the next line under the ` py... `
continuation prompt and a blank line terminates and executes the block;
Ctrl-C discards a pending block.  History is per-mode (shell and Python
recall stay separate) and persisted to
`/var/log/console-command-history.log`.  See
[docs/ondevice_handbook/python.md](docs/ondevice_handbook/python.md) for
the full REPL reference.  The MicroPython feature
provides standard CPython semantics for the supported subset; the
fallback interpreter (built when `--no-default-features`) supports
~70 builtins, classes with C3 MRO, decorators (including
`@classmethod`, `@staticmethod`, `@property`), generators (eager),
the dunder protocol (`__call__`, `__len__`, `__getattr__`,
`__setattr__`, `__str__`, `__repr__`, `__init__`), and `super()`
through the MRO.

```python
>>> class Animal:
...     def __init__(self, name): self.name = name
...     def __repr__(self): return f"Animal({self.name})"
>>> class Dog(Animal):
...     def bark(self): return f"{self.name}: woof"
>>> Dog("Rex").bark()
'Rex: woof'
```

See [docs/AUDIT_TOOLING.md §Python interpreter limits](docs/security/AUDIT_TOOLING.md)
for the gaps.

### Header I2C/SPI buses

Header buses (5B only) are off until enabled: `bus list`, `bus enable <bus>
[freq=<hz>]`, `bus disable <bus>`; then `i2c scan|read|write` and `spi xfer`,
or `machine.I2C` / `machine.SPI` from Python. Kernel buses (PMIC, NPU rail,
codec/RTC) are always refused. Agents need Staged to read, Full to write or
enable. Pin mapping to the physical header is unconfirmed (board-verify). See
[docs/python_api/machine.md](docs/python_api/machine.md).

### File system check and repair

| Command | Effect |
|---|---|
| `fs check` | Read the metadata back, authenticate it and compare the live tables with each other. Reads only; prints counts and inode ids, never a name |
| `fs check data` | Also read every extent of every file once (minutes). Finds sectors that cannot be read; file data carries no integrity tag, so wrong bytes that read without an error are not found |
| `fs repair CONFIRM` | Correct what `fs check` calls correctable and rewrite the metadata log from the live state. Local console only, audited. A nameless file goes to `/lost+found/inode.<id>`; no file is deleted |

`fs repair` never writes to a volume that did not mount; there, use `fs
salvage`. If `fs check` on a storage-off boot says the superblock reads now,
restart the device and do not format it. Do not cut the power during a
repair. Tested in QEMU, not on a board. Details:
`docs/architecture/efs2-format-v6.md`.

### Screen and console capture

| Command | Effect |
|---|---|
| `shot screen [path]` | Save the screen as a PNG file |
| `shot console [lines] [png] [path]` | Save the last console lines as text or as a picture |
| `rec screen start [auto\|1-10] [<n>s\|<n>m\|<n>h]` | Record the screen in the background. `auto`, the default, stores only frames that changed; a time ends the recording by itself |
| `rec screen stop` / `rec screen status` | End the recording, or show its state |
| `rec console start` / `rec console stop` | Record console lines, after secrets are removed |

Files are written to `/rec`. On a PC, `tools/nxsr_to_mp4.py` turns a screen
recording into a video. A screen that shows patient data makes a recording
that holds patient data.

`screensaver status|timeout <secs>|style <name>|reset` sets the screensaver
of the idle start screen until the next restart. It never covers an open app
or a patient monitor.

### Speech

| Command | Effect |
|---|---|
| `say <text>` | Speak a text |
| `listen <file.wav>` | Print what is said in a recording (English, first 30 seconds) |
| `speech ambient on` / `off` | Microphone switch, off by default. Off means nobody can record |
| `listen mic [secs]` | Record from the microphone into RAM and print the text; nothing is saved |
| `listen talk [chat] [turns]` | Spoken conversation with the local model. A request to do something is read back and runs only after a spoken yes; `chat` gives answers only |

Spoken words are not written to the audit log or the console log. The
microphone path has no working board test yet. Python: `docs/python_api/voice.md`.

### Real-time detection

`detect on model=<path>` runs a detection model on camera frames; `source=`
takes `camera`, `hdmi` or `view` (the picture another app already shows), and
`run=core` moves the model to a worker core. `detect status` shows rates,
`detect off` ends it, `detect app <name>` starts an app together with the
detection it needs. Local console only. A result older than 500 ms is taken
off the screen (`AI PAUSED`). This is a detection aid, never a diagnosis.
Tested in QEMU, not on a board.

### Audit-log inspection

The audit log is a hash-chained file at `/var/log/audit.chain` (rotated
to `audit.chain.prev`, seed in `audit.seed`), stamped with wall-clock time
(TIME-001). Only the system writes these files. `format fs CONFIRM` still
erases them with the volume, and a signed native (EL1) driver has the rights
of the system. From Python, `_audit.count()` and `_audit.export(n)` return the
in-RAM ring (RbacChange capability).

Console verbs (2026-10-23, LOG-001/LOG-003):

| Command | Effect |
|---|---|
| `audit verify` | Re-verify the in-RAM hash chain (`verify_chain`) AND the persisted `/var/log/audit.chain` segment against its seed sidecar; prints `audit: persisted chain OK`, a MISMATCH warning (`start=BROKEN`: rows are missing at the start of the file, seen while `audit.chain.prev` is there; after an update also when the earlier release had lost rows at a change of files, until the file has changed once more), or NOT ANCHORED: the links hold, but `audit.seed` is missing or unreadable, so changed or missing last rows would not show |
| `log stats` | Queue depths, drop counters and file sizes for the three logging tiers (event log, console tee, audit chain) |
| `log show console [n]` | Tail the persisted console transcript `/var/log/console.log` (force-flushes pending lines first) |
| `log show event [n]` | Tail the structured event log (`audit.log` in `/var/log`); of a command typed over SSH it holds the command word only |
| `console notices [on|off]` | Gate boot/background status notes (`nexusai:`/`console:`/`sshd:` init, DHCP/ARP progress, SMP online, USB HID probes, LLM warm): off (default) = log-only to `/var/log/console.log`, on = also printed on the console. In-memory only; test images that grep the serial transcript build with `NEXUSAI_CONSOLE_NOTICES=1` (2026-10-27) |

Every CLI verb — UART console and SSH exec sessions alike — is recorded in
the hash chain as a `CONSOLE_COMMAND` entry at dispatch (CRC32 of the
command line only; lines with a secret hash as zero and never reach
history or chat; `vitals export` lines hash as zero and stay out of history). Everything the local console prints is additionally
teed into `/var/log/console.log` (64 KiB rotation to `console.log.1`);
keystroke echo is never teed, and lines bearing credential tokens are
persisted only as a redaction marker. Each boot also verifies the persisted
chain segment and logs a `persisted-chain-verify` security event with the
verdict. Evidence: `make test-log-storage`.

**Commands typed over SSH.** The event log keeps the command word only: no
argument, file name or sign-in (`make test-sshd`); a line that is no command
is `chat`. Rows of a changed setting still name the app, package or workflow. Before 2026-12-24 it kept
up to 64 characters of the line. An update leaves the event log (`audit.log` in
`/var/log`) and its rotated copy as they are, so after updating change any password that was typed
over SSH, and handle those two files as patient data if a patient's name was
typed. The command history (`/var/log/console-command-history.log`) still keeps
ordinary lines as typed, without sign-ins.

### Networking commands

| Command | Effect |
|---|---|
| `wifi scan` / `wifi connect <ssid> <password>` | Wi-Fi management; on the 5 Plus the joined network is saved and joined again at every boot (`wifi forget` removes it) |
| `modem on\|connect\|status` (alias `cellular`) | Modem control (if equipped) |
| `esim list` / `esim activate <index>` | eSIM operations |

### On-device server protocols

NexusAI OS runs four protocol servers natively on its own net stack
([`src/kernel/net.rs`](src/kernel/net.rs)).  HTTPS, gRPC and WebSocket
run over the in-kernel TLS 1.3 server
([`src/kernel/tls.rs`](src/kernel/tls.rs), no plaintext fallback); SSH
has its own transport.

| Protocol | Module | Default port | Boot state | Control verb |
|---|---|---|---|---|
| **SSH / SFTP** | [src/kernel/sshd.rs](src/kernel/sshd.rs) + [src/kernel/sftp.rs](src/kernel/sftp.rs) | 22 | At boot; port gated by the SSH key policy | `sshd start / stop / status / port <n> / password <pw\|off>` |
| **HTTPS** | [src/kernel/https.rs](src/kernel/https.rs) | 8443 | Auto-started at boot | Routes registered programmatically; no CLI start verb |
| **gRPC over TLS** | [src/kernel/grpc.rs](src/kernel/grpc.rs) | 50051 | Auto-started at boot | `grpc status / call <target> <method> <req> <resp>` |
| **WebSocket** | [src/kernel/ws.rs](src/kernel/ws.rs) | Piggybacks on HTTPS (8443) | Available where the HTTPS upgrade path routes WS handlers | RFC 6455 frame codec + handshake helpers |

**SSH/SFTP** runs the OpenSSH-compatible handshake (`ssh-mldsa-65`
host key, `mlkem768x25519-sha256` hybrid KEX; Ed25519 and curve25519
only in `NEXUSAI_ALLOW_CLASSICAL=1` builds).  SFTP exposes the encrypted
FS as an RFC 4254 subsystem on that auth path.

**HTTPS** boots at startup via `https::init()`.  Routes registered
programmatically via `https::register_route(path, handler)` or the
scoped variant.  Under the `fhir-r4` feature, the FHIR R4 endpoints
register themselves automatically (`fhir::register_https_routes()`):

```
GET    /fhir/metadata            (capability statement)
GET    /fhir/DeviceDefinition
POST   /fhir/DeviceDefinition/$validate   (stores nothing)
GET    /fhir/$graphql            (FHIR R4 GraphQL subset)
POST   /fhir/$graphql
```

The FHIR surface is read-only — there are no resource write/update
routes.  Patient-data reads (Patient, Encounter, Observation,
ServiceRequest) are off until an Admin runs `medstream enable fhir`.

**gRPC** boots via `grpc::init()`.  Full HTTP/2 + gRPC: unary,
server-streaming, client-streaming, and bidirectional streaming all
implemented.  Services registered via `grpc::register_service(path,
handler, require_mtls)` — the `require_mtls` flag enforces client-
cert auth per service.  Pre-registered services at boot cover the
management surface (the `register_service_scoped` calls in
[src/kernel/grpc.rs](src/kernel/grpc.rs)).

**WebSocket** is implemented as a frame codec + RFC 6455 upgrade
handshake helpers ([`compute_accept_key`](src/kernel/ws.rs#L111),
[`build_upgrade_response`](src/kernel/ws.rs#L157),
[`parse_frame`](src/kernel/ws.rs#L197)).  It piggybacks on the HTTPS
server: an operator-registered HTTP handler can detect the upgrade,
compute the accept key, return the 101 response, then drive frames
through the existing TCP connection.  Frame payload cap is 1 MiB
(`WS_MAX_FRAME_PAYLOAD`).

The four server protocols above are the inbound surface.  LLM client
paths use only outbound TLS to remote endpoints (Azure/OpenAI).

#### Medical device protocol listeners

Beyond the four general-purpose servers, the kernel runs three
dedicated medical-protocol listeners plus the FHIR R4 routes on the
HTTPS server.  Each is Cargo-feature-gated (`mllp`, `dicom`,
`ieee-11073`, `fhir-r4`); the `medical-device` bundle enables all of
them.  All four are **TLS 1.3 only with mandatory mTLS** — the client
must present a certificate and prove possession of its private key via
CertificateVerify; an established session without a verified client
certificate is denied and closed before any application data is
touched.  Fingerprint policy comes from the signed client-cert pin
manifest `/etc/zt_client_pins.bin` (revocations in
`/etc/zt_client_revoked.bin`, both on the encrypted FS and loaded at
boot): once a manifest is loaded, strict pinning is forced and only
pinned leaf-cert SHA-256 hashes pass.  There is no plaintext fallback
on any of these ports. Bundle-managed client policy: `docs/security/ZERO_TRUST_USAGE.md`.

| Endpoint | Module | Port | Accepted workload |
|---|---|---|---|
| **FHIR R4 over HTTPS** | [src/kernel/fhir.rs](src/kernel/fhir.rs) | 8443 | `/fhir/metadata`, `/fhir/DeviceDefinition` (+ `$validate`), `/fhir/$graphql`; read-only |
| **HL7 v2 over MLLP/TLS** | [src/kernel/mllpd.rs](src/kernel/mllpd.rs) | 2575 | MLLP-framed HL7 v2 messages; ACK `AA`/`AE`/`AR` returned (texts are fixed strings, never parser detail). Typed rows stay in RAM. Per-IP connection cap. |
| **DICOM SCP over TLS** | [src/kernel/dicom_scp.rs](src/kernel/dicom_scp.rs) | 11112 (IANA `dicom`; TLS-only here — IANA `dicom-tls` is 2762) | C-ECHO, C-STORE (images, reports, waveforms, radiotherapy) and Study Root C-FIND (needs the DICOM query scope); C-GET also `medstream enable dicom-get`. Part 10 files in `/rec/dicom/`; a cut or damaged compressed picture is kept but does not open. Takes exam reports (MPPS). No C-MOVE. |
| **ISO/IEEE 11073-20601 manager** | [src/kernel/ieee11073d.rs](src/kernel/ieee11073d.rs) | 11073 (NexusAI binding — no IANA port; no Bluetooth HDP / USB PHDC transport in-repo) | 20601 AARQ→AARE association (data-proto 0x5079 required), PRST event reports (confirmed reports get RORS), RLRQ→RLRE release. |

Audit is PHI-safe on all four: metadata only (peer, message type,
SOP class, association state) — message payloads and measurement
values are never written to the audit chain.

**Firewall:** inbound SYN filtering is automatic while no operator
policy exists.  Once any firewall policy is installed the default
policy is Drop, so each medical port needs an explicit allow rule,
e.g. `fw add tcp * * dport 2575 allow` (repeat for 8443, 11112,
11073).  The agent's own SSH block (the port SSH uses, after repeated
wrong logins) does not count as a policy: it leaves the medical ports open
and lifts by itself after 15 minutes.  It closes SSH for the address that
guesses, for everyone only when many addresses do; `fw ssh-allow add <ip>`
keeps your own computer out of that.
See `fw status / list / add` in the CLI reference.

**Status:** `medical status` shows live rows for each listener
(`running`, bound port, active connections, association counts)
alongside the compiled-in protocol list.

#### Switches for received patient data

Handing received patient data on is off by default. An Admin turns each path
on at the local console; the saved choice needs a file system that survives a
restart.

| Command | What it allows |
|---|---|
| `medstream status` | Show every switch; changes nothing |
| `medstream enable mllp --by <admin> <password> <code>` | Python apps receive HL7 messages and read the kept lists (likewise `ieee11073`, `dicom`) |
| `medstream enable fhir --by ...` | Remote FHIR clients read kept patients, stays, orders and results; DICOM clients get the worklist |
| `medstream enable dicom-get --by ...` | DICOM clients fetch stored objects with C-GET |
| `medstream enable hide-done-exams --by ...` | The DICOM worklist leaves out orders whose exam was reported completed; a wrong report can then hide an open order |
| `medstream enable smart --by ...` | Nothing more: apps named in the settings file must also bring a sign-in token (see the SMART section below) |
| `medstream disable <name> --by ...` | Turn one path off again |

For a remote client the switch alone is not enough: its certificate must also
carry the matching scopes ([docs/security/ZERO_TRUST_USAGE.md](docs/security/ZERO_TRUST_USAGE.md)).
Each read is audited with a count, never with a name or a value.

To read what the device received, sign in as Admin or Clinician at the local
console: `medical hl7 census|orders|results --by ...` and `medical ieee11073
measurements --by ...`. These lists live in RAM and are gone after a restart.
Guide: [docs/development/medical-listeners.md](docs/development/medical-listeners.md).

#### Exam reports from an imaging device (DICOM MPPS)

An imaging device can report that an exam has started, was completed or was
discontinued. `medical hl7 orders --by <user> <password> <code>` shows this
at the end of the order:

| At the end of the line | Meaning |
|---|---|
| `exam=-` | No report for this order |
| `exam=in-progress`, `completed` or `discontinued` | What the imaging device said last; `exam_age=` is the time since then |
| `exams=2` | More than one exam for the order; the state is that of the one started last |
| `exam=conflicting` | Two clients report different states for the order: ask the department |
| `order=none` (listed after the orders) | An exam that fits no order, or more than one |

The report is only shown. It does not change the order or the worklist, and
nothing is passed on. No switch and no scope is needed to send one; only the
client certificate that started an exam can update it. The device keeps 256
exams in RAM for all clients together. When the list is full, the client with
the most exams loses one, an ended exam first. An order that showed
`conflicting` may then show only the report that is left. `exams_dropped=` in
`medical status` counts the dropped exams, and `medical hl7 clear` forgets
them all. Tested in QEMU with the pynetdicom toolkit, not with a real imaging device or on a
board. Details:
[docs/development/medical-listeners.md](docs/development/medical-listeners.md).

#### SMART App Launch: apps that sign in at the hospital's server

With SMART App Launch, a person signs in at the hospital's own SMART server
and the app gets a token that says what it may read. The device does not
provide the launch itself: it has no login page and issues no tokens. It
checks the token on every FHIR patient read, in addition to the app's client
certificate. This works for an app a person opens, for an app a record system
opens, and for a program without a person (SMART Backend Services).

To set it up:

1. Write the settings file `smart.conf`: this device's FHIR address, the
   hospital's server and its public keys, and each app with the fingerprint
   of its certificate. The guide below has an example.
2. Sign it on a PC with the device's config key: `python3
   tools/sign_config.py sign --key KEY.pem --mldsa-key PQ.pem --file
   smart.conf --device-path /var/nxsmart/incoming/smart.conf --role config`.
3. Upload `smart.conf` and `smart.conf.sig` to `/var/nxsmart/incoming/`.
4. At the local console, as an Admin:

```
medstream smart load --by <admin> <password> <code>
medstream enable smart --by <admin> <password> <code>
medstream enable fhir --by <admin> <password> <code>
medstream status
```

| Command | Effect |
|---|---|
| `medstream smart load --by ...` | Check the uploaded file and keep a copy. A refused file changes nothing; the console names the rule (`SM01` to `SM10`) |
| `medstream enable smart --by ...` | Apps named in the file need a token. Other clients still read with their certificate alone |
| `medstream enable smart-only --by ...` | Also refuse the clients the file does not name |
| `medstream smart remove --by ...` | Take the settings away. With SMART off, the apps it named can then read with their certificate alone |

What to know:

- **While SMART is off**, the apps named in a loaded file are refused.
- **DICOM takes no token.** The worklist and C-GET need only the certificate
  and their switches, also under `smart-only`. Grant `DICOM_QUERY` only where
  it is needed.
- **A token is not limited to one patient.** It covers every patient the
  device holds, for the record types it names; `patient/` scopes grant
  nothing. The app looks its patient up by hospital number and must check
  that exactly one came back.
- **A withdrawn token works until it expires.** To stop an app at once,
  revoke its certificate.
- **Restarts.** On images with a per-boot file key the settings and switches
  are gone after a restart, and remote reads are off with them.
- The agent can never change these settings.

| Reply to the app | What to do |
|---|---|
| 401 | Get a new token. If it repeats, `medstream status` shows the reason as `last-refusal=` |
| 403 | The token does not cover this record type (`insufficient_scope`), or this client may not read here |
| 503 | Set the clock (`time status`), or load the settings again: they are missing, damaged or cannot be read. If the volume did not mount, run `fs check` |

Tested in QEMU, and with tokens from a Keycloak server on a development
computer. Not tested with a record system, a hospital's own server or on a
board. Guide:
[docs/development/medical-listeners.md](docs/development/medical-listeners.md),
section "Access tokens from the hospital's SMART server".

#### FHIR change notices for an app on the device

A Python app can be told which records changed instead of reading them all
again. A notice names the event (`created`, `updated`, `removed`), the
resource type and the id, never a value. The app then reads the record:

```python
import fhir
with fhir.open() as ch:
    while True:
        for c in ch.recv():
            if c['event'] != 'removed':
                record = fhir.kept(c['resourceType'], c['id'])
```

- `medstream enable mllp` gives an app the HL7 records, `medstream enable
  ieee11073` the device measurements. The `fhir` switch is for remote clients
  and is not needed here.
- One app at a time, and never one the agent started.
- Up to 16 notices wait. When `ch.status()['dropped']` is above 0, some were
  lost: read the records again.
- `fhir.kept()` returns `None` when the record is no longer kept.
- There is no notice for rows that leave a full list, for measurements that
  expire, or for `medical hl7 clear`, and none about HL7 while another app
  holds `mllp.open()`.

Remote FHIR clients get no notices; they have to ask again. Tested in QEMU,
not on a board. Python reference:
[docs/python_api/fhir.md](docs/python_api/fhir.md).

#### Reading from a hospital's own servers

`medical remote` looks records up on a hospital's FHIR server (SMART Backend
Services sign-in) or HL7 v2 patient-query server. It only reads, it is off
until an Admin sets it up, and answers are not stored on the device. The agent
looks records up in a session a Clinician opens, or with an approval.

1. `medical remote key --by <admin> <password> <code>` makes the device's
   keys. Give the public halves to the hospital.
2. `medical remote add fhir ehr https://ehr.example/fhir client=<id>
   ca=<sha256> --by ...` enters a FHIR server; `medical remote add hl7 mpi
   mpi.example:2576 leaf=<sha256> --by ...` enters an HL7 server.
3. `medical remote on --by ...`, then `medical remote test ehr --by ...`.

An Admin or a Clinician then reads:

```
medical remote read ehr Patient family=SMITH birthdate=1980-01-01 --by ...
medical remote read ehr Observation patient=<id> code=8867-4 --by ...
medical remote next ehr --by ...
medical remote patient mpi family=SMITH birth=19800101 --by ...
```

To ask the agent instead, an Admin allows it once with `medical remote agent on
--by ...`. A Clinician then types `medical remote session start 15 --by ...`.
Until `end`, every line is a question to the agent, for example `last potassium
of the patient Smith`. It uses the on-device model only and looks up only
people you name. Check its sentence against the records shown above it.

Laboratory values show the laboratory's own reference range, or a general adult
range with its source when the hospital sent none.

If the device says the saved settings could not be read, restart it; `medical
remote reset --by <admin> ...` starts over without them. For unreadable keys,
`medical remote key renew --by ...` makes new ones for the hospital to register.

Check who was found: servers match names in their own way. An answer that
holds another patient's record is refused whole. The clock must be set, and
the server must speak TLS 1.3. Tested in QEMU against our own test servers,
not against a hospital's system. A board image has it only when built with `make
flash MEDICAL_REMOTE=1`. Guide:
[docs/development/medical-remote.md](docs/development/medical-remote.md).

#### Sending results to a hospital's EHR

Experimental: tested on the host and in QEMU against test servers from this
repository, with made-up data and in test mode only; production mode not tested
end to end; no real EHR, 11073 device or board. In no ready-made image (feature
`medical-send`). `medical send` sends recent 11073
measurements over HL7 v2 or FHIR R4. It is off until an Admin sets it up.

1. An Admin makes the device's keys (`medical send key --by ...`) and has the
   hospital register them, enters the servers
   (`medical send add pdq|hl7|fhir`), labels each
   measuring device (`medical send device <id> <label>`), sets
   `medical send utc-offset <+hh:mm>`, then `medical send on`.
2. A Clinician releases:
   `medical send results <name> patient=<id> --by ...`, chooses the device and
   readings, checks the patient and types `yes`. Check that each reading is
   current: `received` may be an old stored value uploaded just now. Such a
   reading, uploaded again, is offered again even after it was accepted or
   discarded, and can be filed twice: look in the EHR first.
3. `NOT CONFIRMED` means it may have arrived. First check the EHR. Then
   `medical send discard <n> --by ...` or `medical send retry <n> --by ...`.
   Over HL7 a retry files the results twice if the receiver does not drop a
   repeated message ID. The console repeats the count every hour. **After a
   restart the device no longer knows these sends: check the EHR by hand.**
4. Names must be UTF-8, or Latin-1 declared in the message (MSH-18 `8859/1`):
   a patient whose name comes in any other form, or as UTF-8 labelled Latin-1,
   can not be sent to.
5. A deceased patient on the admission list with more than 4 ID numbers and no
   birth date or sex stops every release until the record leaves the list; the
   guide says what to do.

New entries are in test mode. Production mode needs a reviewed code table,
which does not exist yet. Guide:
[docs/development/medical-send.md](docs/development/medical-send.md).

#### Medical access for apps and the agent

An Admin can let a signed app, or the agent, ask a hospital's records or send
readings, per server:

```
medical app allow <app|agent> ask|send|send-unattended server=<name> --by ...
medical app allow <app> search server=<name> [patients=<n>] --by ...
medical app list
medical app remove <app|agent> --by ...
```

With `send`, the panel "Release results" opens on the display and the local
console, and a Clinician checks patient and values and types `yes`. With
`send-unattended` nobody checks; the message says so. **`ask` needs no sign-in:**
anyone who can use the app, or for the agent anyone at the local console, can
read patient records. `search` gives an app raw records (`fhir.remote_*`,
`hl7.remote_patients`), not checked answers, of one identified patient
at a time and at most `patients=<n>` different ones per hour (20 when left out); no other script gets them, nor does
the agent. The agent's answers appear on the serial console. A changed app or server
entry needs a new approval. Without the agent's approval nothing changes in
chat. With it, name the patient by id or with the birth date: a line with only
a surname goes to the normal chat. Guide:
[docs/development/app-medical-access.md](docs/development/app-medical-access.md).

#### Connecting a sensor to a monitor screen

`vitals source wizard` asks for the port and the product and connects the
sensor only after a typed yes. By hand: `vitals source add [port]`, then
`vitals source confirm`; `vitals source list` shows the state, `vitals source
remove` forgets it. `monitor <template> sources` lists what a screen needs
and what feeds each input. Sensor readings are shown as `UNVERIFIED SOURCE`
and never raise an alarm. The header UART of the Orange Pi 5B is not yet
verified on a board. For sensor makers:
[docs/development/sensor-developer-framework.md](docs/development/sensor-developer-framework.md).

#### Medical monitoring screens (simulated data)

Display-only patient-monitoring, ultrasound/video and clinical-form screens
built from NXUI components. Data comes from the built-in simulator only: the
screens are a secondary, non-alarming display (footer "NOT FOR PRIMARY
MONITORING"), alarm limits were signed off by the operator as clinical reviewer
(2026-11-06; not regulatory clearance; later screens are outside it), nothing is board-verified. Guide: [docs/medical-gui.md](docs/medical-gui.md).

```
monitor anesthesia_or demo         # open a template with simulated data; ESC closes
monitor central_station demo    # 4 beds; each template names its own demo
monitor or_controller demo      # OR: blood loss, equipment, timers, events (forms: monitor or_checklist)
monitor endoscopy_gi demo       # also gastroscopy colonoscopy urethrocystoscopy turbt turp uro_endoscopy: scripted scope video + AI overlay
vitals sim start <scenario> [bed=N]   # also: sim stop, status, show <id>, event <label>
monitor anesthesia_or add cvp, drop bis, bigger spo2   # change a template
monitor recovery room              # choose a template from words
monitor last | monitor save <name> # reopen / keep under /var/medical/presets
monitor video 4k 60 | status | off  # demo video stream: 1080p|2k|4k at 30|60
vitals export [bed=N] <case>       # /var/medical/records/<case>.txt, audited
medical config show|set|reset      # per-device units, display options, tighter alarm limits
```

48 monitoring, 22 ultrasound/video and 30 form templates; forms open by name.
Every screen is checked when opened: unknown signals, widened alarm limits,
a missing alarm bar and screens that do not fit are refused. Case names must
not identify the patient. After changing `.agents/nexusai/medical/`, re-bake
the KV seed (`make gen-kv-seed-mac`; what it is: `docs/architecture/kv-seed.md`).

#### Agent-callable troubleshooting tools

The chat agent has six model-callable tools for server-state and
outbound-reachability queries.  All compose with the multi-turn
ReAct loop (up to 3 chained calls per chat turn) so the agent can
handle "is the OS reachable and how do I send patient data?" in one
back-and-forth:

| Tool name | Maps to | What the agent uses it for |
|---|---|---|
| `servers_status` | `servers` | "Is SFTP listening?  Which port?" |
| `servers_diagnose` | `servers diagnose` | "I can't connect — what's wrong?" |
| `fhir_endpoints` | `fhir-endpoints` | "Where do I POST patient data?" |
| `omop_info` | `omop status` | "What OMOP tables / vocab / mappers are supported?" |
| `omop_ddl` | `omop ddl` | "Give me the SQL to create the OMOP tables" |
| `net_reach` | `net-reach <host> [port]` | "Can the device reach my OMOP loader?" |

Each tool is also a CLI verb operators can run directly.

`net-reach` is a TCP SYN-and-RST reachability test — no payload, no
PHI risk.  Runs the device's full network-policy gate (hostname
allow-list pre-DNS, IP allow-list post-DNS to defeat DNS rebinding)
before attempting the connect.  Output explicitly tells the agent
what to do next: on REACHABLE → which application-layer client to
use (HTTPS/gRPC/SSH); on UNREACHABLE → diagnose the local side via
`servers diagnose`.

### AI agent commands

The chat path streams remote-LLM responses live, runs whitelisted
tools the model emits as JSON, and chains up to three tool calls per
user turn via a multi-turn ReAct loop.  HIPAA gate
(`validate_hipaa()`) runs on every remote call; audit chain captures
each step.

| Command | Effect |
|---|---|
| `<sentence>` (no verb) | Chat: routes through `llm_runtime::priority()` (default RemoteFirst); streams tokens live; honors Ctrl-C / Ctrl-X to cancel |
| `vision <image-path> [prompt]` | Reads image from FS (cap 5 MiB, MIME-sniffed JPEG/PNG/GIF/WebP); routes to remote vision LLM; prompt defaults to "Describe this image." |
| `pdf info\|text\|tables\|figures\|save\|index <file.pdf>` | Text, tables and figures of a PDF: `[page\|a-b] [layout]`; `tables … to <out.csv>`, `figures … to <folder>`; `save` takes an output file, `index` feeds `rag`. `<file>` may be an `https://` address of a trusted server; `pdf fetch <https://..> <out.pdf>` keeps the file. No OCR: words in pictures are not read. Python: `import pdf` |
| `doc info\|text\|tables\|pictures\|save\|index <file.html\|.docx\|.pptx>` | The same for HTML, Word and PowerPoint files: `[slide\|a-b]` for a presentation. `doc find <file> <words>` searches one file, also a PDF. Or ask: `what does <file> say about <words>`. Python: `import doc` |
| `rag build <path>` / `rag query <terms>` / `rag answer <question>` | RAG index lifecycle.  `rag answer` streams response and persists to `/var/log/rag-last-answer.txt`; requires the question to share a content word with the top chunk (otherwise prints the closest passages), and on the local route prints handbook passages verbatim instead of generating |
| `llm priority status` | Show current routing priority (RemoteFirst / LocalFirst / RemoteOnly / LocalOnly) |
| `llm priority remote-first` / `local-first` / `remote-only` / `local-only` | Set chat-routing priority; persists to `nexusai.conf` |
| `llm route` | **Which model serves what, right now**: chat routing (remote/local + fallback order), plan author (planner slot vs primary), bench author, identity of primary/planner/remote, priority, and sampling params. Re-evaluates the live dispatch gates rather than restating config — start here when output quality changes unexpectedly (e.g. the remote config evaporates with a per-boot FS key and chat silently falls back to the local author) |
| `llm sampling [<temp_milli> <top_k> <top_p_milli> [rep_penalty_milli]\|status]` | Local-engine sampling controls (milli-units; default `0 0 1000 1100` = greedy with 1.1 repetition penalty over generated tokens only — the loop-breaker for small Q4 authors, no randomness).  `llm sampling 0 0 1000 1000` restores penalty-free historic greedy.  Runtime-only state, resets at reboot |
| `llm cache [status\|on\|off\|clear\|entries <n>]` | Exact-match prompt→response cache (greedy-only; bypassed when temperature > 0).  RAM-only, PHI-class: `clear` zeroes the buffers, and the store drops on model unload and on `llm sampling` changes — nothing is persisted.  A hit prints `prompt cache: hit reused=<n> tokens` |
| `llm kvmemo [status\|on\|off\|clear\|budget <mb>]` | KV prefix memoization (RAM-only, PHI-class; details in section 8.1c).  Status lines start `kvmemo:` |
| `llm remote status` | Show current remote config (host, deployment, provider — never api_key) |
| `llm remote configure <host> <deployment> <api_version> <api_key>` | Full Azure OpenAI config (writes `/etc/agentic/llm-remote.conf`) |
| `llm remote key\|claude\|gemini <api_key> [model]` | OpenAI, Claude or Gemini |
| `llm remote select <deployment> [api_version]` | Switch deployment while preserving host + key |
| `llm remote host <hostname> [a.b.c.d]` | Switch endpoint (optional pinned IP for private VNET); preserves deployment + key; invalidates DNS cache |
| `autonomous status` / `autonomous enable` / `autonomous disable` | Background OS-health agent (off by default).  When enabled, runs one cycle every `interval_secs` (default 60), honors priority routing |
| `agent script-source [auto\|llm\|deterministic]` | Script-synthesis source for console "write a script …" requests: `auto` (default) = remote LLM when configured, else the loaded local model when the priority allows local, else deterministic templates; `llm` = LLM only, never falls back; `deterministic` = built-in templates only.  A successful LLM-synthesized script is stored under `/var/log/script-recall/` keyed by the normalized task text; an identical later request (whitespace/case-insensitive) replays the stored script (`console: recall -> exact task match`) instead of re-synthesizing, and a replayed script that now fails is deleted and regenerated fresh |

#### Deterministic GUI template gallery

GUI requests ("create a gui app …") route to a built-in template when the
request matches one cleanly, when `agent script-source deterministic` is
selected, or when LLM synthesis is unavailable.  A template is a reviewed
NXUI script (`assets/gui_templates/`; 13 shown below) with a few slots; the
review trusts it by recomputation (`console: review -> builtin gui template
<id>: ok`) instead of running the full generated-code checks.  Slot values
come from the request text heuristically (quoted title, `/var/…​.txt` path,
digit runs) or from a model's structured answer (`template=<id>` on the
first line, one flat JSON object of slot overrides on the second — the
contract is in the local GUI synthesis prompt
(`synthesis.system_gui`, "TEMPLATE PARAMS")).  Invalid values fall back to
the slot default; paths are restricted to `/var/`, `/rec/`, `/sandbox/`
and must end in `.txt`.

| Template id | Purpose |
|---|---|
| `text_logger` | Type a line, ENTER appends it to a file, ESC quits (default GUI fallback) |
| `menu_dashboard` | Up to 4 buttons selected by number key or click |
| `confirm_dialog` | Message with OK/Cancel via y/n keys or buttons |
| `list_viewer` | Shows the lines of a text file, UP/DOWN scrolls |
| `form` | Three named fields, TAB/ENTER advances, last ENTER saves |
| `counter` | Labelled count with +/- keys or buttons, S saves |
| `clock_panel` | Uptime clock refreshed every interval ms |
| `status_board` | Up to 4 static label:value rows, refreshed every interval ms |
| `alert_box` | Modal message box, ESC or interval ms closes it |
| `progress_demo` | Progress bar filling over duration ms |
| `text_editor` | Multi-line text, ENTER new line, ESC saves and quits |
| `settings_toggles` | Up to 4 on/off toggles persisted to a file |
| `stopwatch` | S start/stop, R reset |
| `sysinfo_panel` | Screen size, output count, uptime, refreshed every interval ms |

The chat path injects up to 3 RAG chunks from the local index as
`Context (use if relevant, otherwise ignore):` when:
  * Remote is configured AND priority routes remote
  * Prompt is at least 20 bytes
  * `rag::chunk_count() > 0`
Audit log records `rag-augmented` (success), `rag-no-match` (index
miss), or `rag-non-utf8-chunks` (index corruption).

Tool catalog the remote model can call from chat:
`weather`, `time`, `date`, `net_status`, `llm_status`, `wifi_status`,
`agent_status`, `rag_query`, `vision`.  The OS dispatches the call
under UART intercept, echoes the result, then re-prompts the model
with an `<observation>` block for interpretation.

### Planner tools, skills and prompt (admin/developer)

Tools, skills, planner templates and `router.json` are data seeded into
`/etc/agentic` at boot (`nexusai: agentic seed ...`, `nexusai: agent
registry 101 tools 60 skills`); a BM25 router picks the `k` (8) the local
planner sees per request.  Formats, overlay and release pinning:
`docs/architecture/agent-skills-and-routing.md`.  No rebuild needed:

- `agent route "<request>"` prints ranked candidates and the set a plan
  turn would use (`route: k=8 tools=[...] skills=[...] widened=...`).  Run
  it after `agent: no suitable tool among N considered`: a tool that does
  not score needs better `examples`/`tags`; a missing one, `agent tool add`.
- `agent tool add <name> <json>` / `edit` / `rm` / `list` / `show`
  (staged): `{"name":"disk_usage","description":"Show filesystem disk
  usage","cli_template":"storage status","tier":"advisory","examples":
  ["how full is the disk"]}`; optional `parameters` (required iff the
  template has `{arg}`), `plan_step`, `tags`, `aliases`.  Names: 24 chars
  max, `[a-z0-9_-]`.  Routable at once; the tier gate applies to the
  RENDERED command at run time.
- `agent skill add|edit|save <name> <path-to-SKILL.md>` (staged), `run`,
  `list`, `show`, `rm`.  A skill is YAML frontmatter (`name`,
  `description`, `cost_tokens`, `examples`, `inject`) plus one fenced
  `json` taskgraph; plans call it as `"cmd":"skill NAME"`, adding
  `k=v` (multi-word v OK) for `${param}` ones.  Seeded: 53.
- Edited seeded files become operator-owned (dropped from
  `/etc/agentic/.seed-shas`) and are never overwritten; a REMOVED seeded
  tool or skill returns at the next boot.  Writes failing with `seed marker
  file unreadable`: `rm /etc/agentic/.seed-shas`.  Console edits persist
  only on a persistent FS (QEMU virtio-blk; RK3588 `blk-tf-sdmmc` +
  provisioned-hmac), else until reboot.
- `llm prompt show|set|reset planner.<system|schema|rules|example|layout>`
  (`set <key> --from-file <path>` for multi-line).  Operator rules belong
  in `planner.rules`.  A bad template is refused at set time (`llm prompt:
  rejected <key>: <reason>`); a turn failing `planner template invalid`
  names the `llm prompt reset` to run.  `agent plan prompt [request]`
  prints the prompt exactly as sent.
- `agent plan bench [n] [verbose] [run]` ends `pass P/R routed-out X
  missing-tools Y tools-denied Z malformed M no-route Q clause-assisted C`:
  `routed-out` is a router miss (fix the manifest; target 0), the rest are
  planner misses, and `clause-assisted` passes rescued by the clause router
  are excluded from the >=8/10 gate.  With a model loaded, the bench
  suspends the router-first `plan-direct` shortcut for the run so the gate
  scores the author; with no model it runs only the router-planned
  requests.  `run` also executes each passing plan and scores steps and
  summary.
- `agent chat reset` clears console conversation memory.  Every tool,
  skill and template change is audited (`CONFIG_CHANGE`, `agentic/*`).

### The agent loop: what happens after a failed step

The agent works through a request one step per model call, and after a failure
it looks for another way instead of stopping. Before each step it prints why
the step runs (`console: why: ...`). It stops after 3 rounds (plan mode), 8
steps or 180 seconds, and names the reason.

| Command | Effect |
|---|---|
| `agent loop status` | Mode and limits |
| `agent loop mode step\|plan\|auto\|off` | `step` (default) asks for one step at a time, `plan` plans the whole request and re-plans the rest after a failure, `off` is a single plan turn |
| `agent loop budget rounds\|steps\|seconds <n>` | Change a limit |
| `agent loop trace [n]` | What the last requests did, step by step |
| `agent loop bench` | Score the agent on test requests. Not read-only: at autonomy `full` steps that change the device run |

Unless autonomy is `full`, a new step that changes the device waits for a
typed `yes`. Only the operator can change the mode or the limits. Guide:
[docs/development/agent-harness.md](docs/development/agent-harness.md).

### The plan check: what a step needs before it runs

Before a plan runs, the device compares what each step needs with its own
state and prints the steps that cannot work, for example `step 1 llm_open:
FAIL needs llm.selected = true (now false)` or `FAIL needs autonomy staged
(now off)`. A step that usually fails waits for a typed `yes`. After the run
it reports an effect that did not happen as `drift`. A plan with nothing to
report prints nothing.

| Command | Effect |
|---|---|
| `agent world show` / `facts` | The state now / what is tracked |
| `agent world check <tool> [<tool> ...]` | Check tools without running them |
| `agent world enforce on\|off` | Refuse a plan with a `FAIL` step (off at boot) |
| `agent world devices on\|off\|export` | Record how the OS behaves with medical devices: states and counts only (off at boot) |

It judges the agent's steps, never patients. Guide:
[docs/architecture/agent-world-model.md](docs/architecture/agent-world-model.md).

### Workflows, packages, playbooks and channels

These add agent items from a file, without a new OS image. None of them gives
the agent more rights: autonomy, tool tiers and policies still apply. All
changes are the operator's and are audited.

| Item | What it is | Commands |
|---|---|---|
| Workflow | One JSON file with a list of steps | `agent workflow install <file>`, `list`, `show`, `run <name> [k=v]`, `remove` |
| Package | Tools, skills, workflows, prompts, policies and agents in one file, installed and removed whole | `agent package install <file> [yes --by <admin> <password> <code>]`, `list`, `show`, `remove`, `models` |
| Agent | A configuration from a package, with its own tools and policy | `agent use <name>`, `agent use default` (not saved over a restart) |
| Playbook | Which item to use first in which situation | `agent playbook create <instruction>`, `save <name> <fingerprint>`, `discard`, `list`, `show`, `remove` |
| Channel | Messages between agents, in RAM | `agent channel list`, `send <channel> <text>`, `read`, `show` |

A package with more than skills and workflows needs a signature by the
device's config key and an Admin sign-in. A policy can only add limits; when
it asks for approval, the console asks you, or you type `agent approve
<tool>` for one call. A workflow's publisher name is not verified. Guides:
[docs/development/workflows.md](docs/development/workflows.md),
[docs/development/packages.md](docs/development/packages.md).

### Autonomous operation (board)

A flashed Orange Pi 5B image comes up with no operator steps:

1. **Console-ready autoload** — at the UART banner the board loads the
   seeded model (`disk-blob:262144`) with a progress line; the console
   appears with the model ready.  (`main.rs` defers the eager load to
   this point; the agent/CLI never has to issue `llm open`.)
2. **Agent tick** — runs inline on the console core every tick
   (background jobs execute on core 0 in all builds).  Scheduled workflows: log
   review (15 s), firewall audit (30 s), error triage (20 s, only under
   elevated pressure).  Periodic threat scan stays off
   (`AUTO_THREAT_SCAN_ENABLED`) — run it manually with
   `agent workflow run scan`.
3. **Coordination** — every CLI-queued background job emits a
   `<task-notification>` block (task id, journal correlation tick, output
   file, status, summary).  Scheduled workflows emit the same block only
   when noteworthy (findings or elevated pressure) — quiet successes stay
   silent by design.
4. **Remediation caveat** — autonomous LLM remediation needs the
   dedicated agent worker core, which only the `smp-secondary-tasks`
   danger feature starts; no shipped image enables it, so a queued
   remediation is skipped (logged once per boot).  Board FS persistence: with the default build the board FS
   is ephemeral — `agent.conf` and journals do not survive reboot and boot
   state is re-established from the compile-time seeded defaults.  Images
   built with `blk-tf-sdmmc` (all RK3588 board bundles) plus
   `fs_key_persistence_strategy: provisioned-hmac` mount the persistent
   encrypted EFS2 volume on the boot microSD: LBA 8388608 (4 GiB) to
   end-of-card minus a 4 MiB tail guard, unlimited file size; the UART boot
   log then shows `nexusai: fs backend dwmmc-sd`.  Video-scale recordings
   use the `rec` CLI family (`rec create/append/sync/finalize/cat/list/rm/df`,
   files under `/rec/`); see README.md "Persistent filesystem (EFS2)".
   The volume can be wiped on-device with `format fs CONFIRM` (LOCAL
   console only, never over SSH or from an agent; wipes superblock and the
   whole metadata log, NOT the data extents; boot/kernel/model LBA regions
   are untouched).
   A volume that exists but fails to mount (or an unreadable card) is NOT
   formatted (2026-11-26): the boot runs on the in-RAM store with
   persistence OFF — UART `nexusai: fs: MOUNT FAILED (<stage>: <err>) -
   existing volume NOT formatted; PERSISTENCE OFF ...`, a reminder before
   every prompt, `svc status` and bare `fs` (`FS mount=DEGRADED ...`); OTA
   delivery is refused.  The DISPLAY shows it too (2026-11-27): a red
   `STORAGE OFF - NOT SAVED` chip in the taskbar, window title bars and the
   monitor footer, one toast per GUI session.  Refused while OFF:
   recordings (`rec`), `rec export` / USB sharing, saves under `/rec/`,
   `/var/`, `/videos/` (console, SFTP, Python, NXUI, captures), DICOM
   C-STORE (status 0xA700, the sender keeps its copy); other paths are
   written to RAM (warned; `zt add` says NOT SAVED).  Medical settings
   apply for the session only ("NOT SAVED - in effect until power-off");
   the monitor footer says `ALARM LIMITS: DEFAULTS`.  Fail closed: no first-user
   bootstrap, autonomy at most Advisory, only Advisory-tier agent tools.
   The local console keeps status/read verbs, `format fs CONFIRM`, `fs
   migrate CONFIRM`, `reboot`.  After `log-replay` / `migration`, `fs
   salvage status`, then `fs salvage mount CONFIRM` and `fs salvage ls|cat|
   copy` read the intact part READ-ONLY at that console only (files over
   3993 bytes read as errors, nothing written to the card); `fs salvage off`.  Resolve at the LOCAL
   console with `format fs CONFIRM` (destroys the volume; the new audit chain's first rows
   record it; then **reboot REQUIRED**, the chip says so), or power off and
   remove the card: image the whole card first (`dd` of the device), the
   device writes nothing to the region while degraded.  A blank card (all
   zero / 0xFF) or, on per-boot-key builds, a volume under the old key is
   formatted; on provisioned builds data under ANOTHER key (another build
   host's seed) degrades as `foreign-or-rekeyed` (a reflash KEEPS the
   volume; `flash_device.py --wipe-fs-volume`, `make flash
   WIPE_FS_VOLUME=1`, destroys it after a typed WIPE).  A
   failed SD medium reads `medium-unavailable` (OTA refused).
   `/lost+found/` is `deny` by default, its listing too (`fs acl set ro
   /lost+found/` to look, `rw` to clean up).  `fs migrate CONFIRM` is refused while an OTA candidate is
   armed or on probation, not only when the BCB shows the trial; the boot
   suggests it only after the OTA reconcile found no trial.  A skeleton
   board whose BCB the kernel cannot read defers the v6 migration for 3
   boots in a row, then migrates.
   Other `FS mount=` values: `mounted`, `formatted-blank`,
   `formatted-by-operator`, `mounted-incomplete-checkpoint`,
   `recovered-previous-generation`; audit rows
   `fs/persistence_off:...`, `fs/mount_after_incomplete_checkpoint:...`,
   `fs/recovered_previous_generation_after_cut_checkpoint`.
   Such a report repeats every boot until its audit row is flushed.  A
   card written before 2026-11-26 (format v5) is migrated in place to v6 on
   its first boot (`volume migrated in place from on-disk format 5 to 6`),
   except on an OTA probation boot: it stays v5 (`v6 migration deferred
   (probation)`, `fs`/`svc status`: `format v5 (migration deferred:
   probation, n/3)`) and migrates on the first boot after the slot confirms.
   An unknown boot-control state defers at most 3 boots; `fs migrate
   CONFIRM` (local console) migrates at the next boot.  A
   directory an older kernel let `mv` move into its own subtree is moved to
   `/lost+found/<name>.<id>` at mount (UART line, `FS detached`, audit row).

### OMOP CDM v5.4 — clinical analytics export

The `_omop` Python module turns the on-device FHIR ingestion into
OHDSI-compatible OMOP CDM v5.4 rows.  Eight base tables + two
derived eras supported as of HEAD:

| Domain         | Type                                                   |
|----------------|--------------------------------------------------------|
| Demographics   | `Person`                                               |
| Encounters     | `VisitOccurrence`                                      |
| Diagnoses      | `ConditionOccurrence`, `ConditionEra` (derived)        |
| Medications    | `DrugExposure`, `DrugEra` (derived)                    |
| Vitals/Labs    | `Measurement`                                          |
| Procedures     | `ProcedureOccurrence`                                  |
| Qualitative    | `Observation` (string-valued observations)             |
| Notes          | `Note` (free-text clinical narrative)                  |

Bundled standardized-vocabulary subsets (no Athena lookup needed
for the bundled codes):

- **Gender / race / ethnicity / visit type / drug type / condition type
  / observation type / note type / language** — OMB- and OMOP-aligned
- **LOINC** (22 codes) — vitals (BP, HR, temperature, SpO2, BMI,
  weight, height), labs (glucose, HbA1c, cholesterol panel,
  creatinine, eGFR), hematology (hemoglobin, WBC, platelets)
- **Units** (25 strings) — UCUM + operator-typed variants
  (`mmHg`/`mm[Hg]`, `Cel`/`°C`/`degC`, `kg/m2`/`kg/m^2`/`kg/m**2`,
  `mg/dL`/`mg/dl`/`mmol/L`, `/min`/`bpm`, etc.)
- **ICD-10-CM** (25 codes) — chronic-disease conditions (T2DM, HTN,
  CAD, AF, asthma, COPD, depression, CKD), acute infections (UTI,
  pneumonia, sepsis), common symptomatic presentations
- **SNOMED-CT conditions** (17 codes) — parallel chronic + acute
  coverage for FHIR Conditions using SNOMED instead of ICD-10
- **RxNorm ingredients** (21 codes) — most-prescribed US medications
  across cardiovascular, endocrine, lipid-lowering, GI, mental
  health, analgesia, and respiratory categories
- **CPT-4 procedures** (11 codes) — vaccinations, ECG, echo,
  ophthalmology screening, X-ray, phlebotomy

Cross-vocabulary correctness: ICD-10 `E11.9` and SNOMED `44054006`
both resolve to OMOP concept_id `201826` (T2DM) since the OMOP
vocabulary unifies clinical concepts across source terminologies.

Codes outside the bundled subsets still serialize via the `*_source_*`
columns so a downstream OHDSI loader can resolve via Athena.

Python API on `_omop` (12 functions):

| Function | What |
|---|---|
| `gender_concept_id(code)` | FHIR gender code → OMOP concept |
| `loinc_concept_id(code)` | LOINC → measurement concept |
| `unit_concept_id(unit)` | Unit string → unit concept |
| `icd10cm_concept_id(code)` | ICD-10-CM → condition concept |
| `snomed_condition_concept_id(code)` | SNOMED → condition concept |
| `rxnorm_concept_id(rxcui)` | RxNorm ingredient → drug concept |
| `fhir_patient_to_person_json(...)` | FHIR Patient → Person JSON row |
| `fhir_observation_to_measurement_json(...)` | FHIR Observation (numeric) → Measurement |
| `fhir_condition_to_condition_occurrence_json(...)` | FHIR Condition → ConditionOccurrence |
| `fhir_medication_to_drug_exposure_json(...)` | FHIR Medication → DrugExposure |
| `ddl_all_postgres()` | PostgreSQL DDL for all 10 supported tables |
| `ddl_foreign_keys_postgres()` | ALTER TABLE statements for FKs |

End-to-end operator workflow:

```python
import _omop

# 1. Stand up the warehouse on-device or remote
with open("/tmp/cdm.sql", "w") as f:
    f.write(_omop.ddl_all_postgres())
# Then: psql nexusai_omop -f /tmp/cdm.sql

# 2. Emit rows from FHIR ingestion
person_json = _omop.fhir_patient_to_person_json(
    42, "Patient/abc-123", "female", 1985,
)
m_json = _omop.fhir_observation_to_measurement_json(
    400, 42,                          # measurement_id, person_id
    "8480-6", "http://loinc.org",     # code + system (resolved to BP concept)
    120.5, "mmHg",                    # value, unit (both resolved)
    "2025-01-15",                     # measurement_date
)
c_json = _omop.fhir_condition_to_condition_occurrence_json(
    900, 42, "E11.9", "ICD10CM", "2025-01-15", None,
)
d_json = _omop.fhir_medication_to_drug_exposure_json(
    1000, 42, "6809", "RxNorm",
    "2025-01-15", "2025-04-15", 90,
)

# 3. Append to JSONL files ready for OHDSI tooling
with open("/var/omop/person.jsonl",  "a") as f: f.write(person_json + "\n")
with open("/var/omop/measurement.jsonl", "a") as f: f.write(m_json + "\n")
with open("/var/omop/condition_occurrence.jsonl", "a") as f: f.write(c_json + "\n")
with open("/var/omop/drug_exposure.jsonl", "a") as f: f.write(d_json + "\n")

# 4. (Optional) Apply foreign keys after bulk load
with open("/tmp/cdm_fks.sql", "w") as f:
    f.write(_omop.ddl_foreign_keys_postgres())
```

Era derivation (Rust-side, available via OMOP CLI export workflow):

```rust
use crate::kernel::omop::{
    derive_condition_eras, derive_drug_eras,
    DEFAULT_CONDITION_ERA_GAP_DAYS,    // 30
    DEFAULT_DRUG_ERA_GAP_DAYS,          // 30
};

let eras = derive_condition_eras(
    condition_occurrences,         // Vec<ConditionOccurrence>
    DEFAULT_CONDITION_ERA_GAP_DAYS,
    starting_era_id,
);
// -> Vec<ConditionEra> with occurrences merged within 30-day windows
//    per (person, condition_concept_id), sorted + assigned monotonic ids
```

Date arithmetic via `iso_date_to_jdn` / `iso_date_diff_days` —
proleptic-Gregorian Julian Day Number formula, leap-year correct,
matches the Meeus astronomical-algorithms reference.  Tolerates
trailing time-portion in ISO 8601 inputs (`"2025-01-15T08:30:00Z"`
parses to the same JDN as `"2025-01-15"`).

Deliberate scope-out (v1):
- **Full standardized vocabulary** (Concept, Concept_Relationship,
  Concept_Ancestor tables — ~5 GiB compressed). Codes outside the
  bundled subset are preserved verbatim in source_value for
  downstream Athena resolution.
- **Cost / Care_site / Provider / Location** tables.  Same pattern,
  implementable on demand.

### Python AI APIs

The `_llm` module exposes the remote chat + vision surface to
MicroPython scripts:

```python
import _llm, _camera

# Text chat — same routing as the CLI `chat` verb
reply = _llm.chat("You are NexusAI OS.", "Describe yourself.", 256)

# Vision (multimodal) — composes with camera, fs, _medimg pipelines
frame = _camera.capture()  # JPEG bytes
finding = _llm.vision_chat(
    "You are a clinical-grade assistant.",
    "Triage this image.",
    frame,
    "image/jpeg",   # one of jpeg / png / gif / webp
    512,            # max_tokens (default 1024)
)

# Runtime status
on_remote = _llm.is_remote_active()    # bool

# Admin reconfig (requires sandbox::RbacChange capability)
_llm.set_host("eastus.api.openai.azure.com")
_llm.set_host("private.openai.azure.com", "10.42.7.13")
_llm.set_priority("remote-first")
_llm.set_priority(3)                   # 3 == LocalOnly
```

Failures raise `RuntimeError` with a stable stage string so callers
can branch precisely (e.g. `"_llm.vision_chat: invalid image"`,
`"_llm.set_host: permission denied"`).  Image bytes are sniffed for
the four OpenAI-Vision MIME types; rejection is fast and clear.

---

## 5. Configuration

### `branding.yaml`

Source-controlled, build-time config.  See [`branding.yaml`](branding.yaml)
for the full template.  Fields production cares about:

| Field | Production requirement |
|---|---|
| `device_name`, `display_name` | Set to the product name |
| `tls_cert_pem` | Per-device CA-signed cert path (no fallback) |
| `tls_key_pem` | Path to the matching private key (per-device) |
| `ca_cert_pem` | Reserved, not read (docs/security/KEY_ROLES.md) |
| `ssh_host_key` | Persistent host key: ML-DSA-65 (Ed25519 only with `NEXUSAI_ALLOW_CLASSICAL=1`) |
| `fs_key_persistence_strategy` | `provisioned-hmac` (NOT `ephemeral-random`) |
| `fs_key_seed_path` | Path to the per-device 32-byte seed |
| `fs_encryption` | `true` |
| `enable_audit_logging` | `true` |
| `enable_tls_hardening` | `true` |

The provisioning tool ([§10](#10-per-device-provisioning)) populates
all of these for you.

### Runtime configuration

Persists in the encrypted filesystem; survives reboots.  Modified via
console commands or admin-gated FFI.

| Path | Format | Example |
|---|---|---|
| `/etc/agentic/llm.conf` | `key=value` | `mode=interactive`, `memory_budget_mb=2048` |
| `/etc/agentic/llm-remote.conf` | `key=value` | `provider=azure-openai`, `host=...`, `api_key=...` |
| `/etc/agentic/server-pins.conf` | `<host> <kind> <hex-sha256>` | Needs `.sig`; [§7.4](#74-server-cert-pinning-outbound-tls) |
| `/etc/agentic/hipaa-mode-override` | `hipaa_mode=off` | dev-config-overrides builds only |
| `/etc/agentic/agent.conf` | `key=value` | Agent autonomy + planning budget |

### Startup app

`startup set <app> --by <admin> <password> <code>` starts an installed app at
every boot; `startup off`, `startup clear` and `startup status` go with it.
The console waits 5 seconds first: press any key to cancel, which is the way
back in when an app misbehaves. `startup run` starts it again after somebody
closed it, also on a locked device. `startup keep <app> --by ...` starts it
again by itself whenever it ends; Ctrl-C between two runs holds it until nobody
has touched a key for 2 minutes. `make flash STARTUP_APP=<name>` (with
`STARTUP_KEEP=1` to keep it running) builds the choice into the image, for devices whose files do not survive a restart.

An app can bring its own rules in `app.profile`: start again after a close, a
crash or a hang, and how much state is kept. `app profile <app>` shows them.
State goes to storage only after `app state allow <app> --by <admin> ...`; the
contents are never shown (docs/development/app-profile.md).

### Management profiles

A management profile is one signed text file that sets the startup app, lists
the apps that must be installed, can lock the console and carries one-time
commands (`reboot`, `run-app <name>`). It names an end date. Put `profile.conf` and `profile.conf.sig` into
`/var/nxmdm/incoming/`; an idle device looks every 5 seconds and at boot.

| Command | Effect |
|---|---|
| `mdm status` | Device id, applied sequence number, what became of each command, compliance |
| `mdm report` | The report, also written to `/var/nxmdm/report.txt` |
| `mdm apply` | Look at the delivered profile now |
| `mdm sync` | Fetch the profile from the certificate service and leave the report now (device console only); about every 15 minutes by itself |
| `mdm reboot` | Agree to a restart that waits for a person (device console only) |
| `mdm unlock --by <user> <password> <code>` | Lift the lock (Admin, device console only; needs a set clock) |
| `mdm reset <seq> <last-command> --by ...` | New state when neither state file can be read (Admin, device console only) |

A locked console takes only `mdm status`, `mdm reboot`, `mdm unlock`,
`startup run` and `help`.
Running apps, the startup app, alarms, listeners and SSH go on. The lock does
not protect the data on a stolen device.

A profile is applied on its signature alone, without a sign-in on the device,
so whoever holds the site's management key can restart or lock it: keep that key
offline. The device restarts by itself only when it is clearly idle, which is
not proof that no patient depends on it; any key stops the restart during the
10-second notice. There is no wipe. In the certificate service's portal, **Devices** shows what each
device last reported; an admin uploads a profile there and a second person
approves it. `make flash DEVICE_ID=<id>`
gives a device its name. Tested in QEMU, not on a board. Guide:
[docs/development/mdm.md](docs/development/mdm.md).

### Build-time toggles (Cargo features)

| Feature | Default | Effect |
|---|---|---|
| `micropython` | on | Use MicroPython VM; turn off → fallback interpreter |
| `video-vpu` | on | Enable hardware video acceleration |
| `npu-rk3588` / `npu-rk3588s` | on | RK3588-family NPU support |
| `display-native-rk3588` etc. | off | Native display backends per board |
| `debug_tls_trace` | off | Verbose TLS handshake logging — NOT for production |

---

## 6. Security model

### Mental model

> **Every privileged action arriving over HTTPS, gRPC, SSH or the Python
> syscall bridge requires (a) an authenticated session, (b) a verified
> peer-binding still matching it, and (c) RBAC permission — checked on
> every call.** The local UART console is the exception: it grants every
> verb without a login (SECURITY.md; CONSOLE workstream).

### Authentication

Four transports mint sessions:

| Transport | Auth | Mints `SessionToken`? |
|---|---|---|
| Local syscall (Python sandbox) | password (PBKDF2) → `nexusai_authenticate` | yes — peer-bound to `PEER_BINDING_LOCAL_SYSCALL` |
| HTTPS mTLS | client cert in `peer_pin::PEER_PIN_REGISTRY` | yes — peer-bound to leaf-cert SHA-256 |
| gRPC mTLS | same as HTTPS | yes |
| SSH | ML-DSA-65 admin key anchor (legacy `SshEd25519` pin: classical builds) | yes — peer-bound to label-domain-separated pubkey hash |

The `peer_pin::PEER_PIN_REGISTRY` is populated by admin FFI (no boot
file).  Without a registered pin, the connection is anonymous: it may
complete but cannot pass RBAC-gated operations.

### Device users

Named sign-in on the device (USB export, privileged verbs): username, role,
password, TOTP app. Needs a provisioned FS key and a set clock.
`user add <name> <role> <pw> [--by <admin> <pw> <code>]` (first admin:
local console, no `--by`, only while no admin is active),
`user confirm <name> <pw> <code>` (pending users), `user list|remove|
reset-password|reset-mfa ... --by <admin> <pw> <code>`. Each code works
once; agents cannot run `user`. A corrupt store loads no users and refuses
changes (recover: `format fs CONFIRM`).

### Certificate bundle

`cert status` shows the active trust bundle's sequence, validity, recipient names, kinds and certificate fingerprints, issuing-CA fingerprints and revoked serials (count, first 8). `cert load <path>` (local console only) verifies the hybrid Ed25519 + ML-DSA-65 signer and bundle signatures, provisioned tenant/group and monotonically increasing sequence before storing it for reboot; invalid updates print `cert: refused (<reason>)`, including `rollback`, `wrong-group` and `bundle-sig`, and every accept or refusal is audited. The root public keys and tenant/group IDs are provisioned at build time; private root keys never belong on the board. An image built without them prints `cert: not provisioned`. For a lab bench, `make cert-example` makes an example root, signer, recipient certificates and a signed bundle in `.state/cert-example`; `make flash` builds that root in by default (`CERT_EXAMPLE=0` leaves it out; other builds need `CERT_EXAMPLE=1`), then copy `example.nxcb` to the device and `cert load` it. Lab only: the example root's private key lies on the build machine; such a device prints `cert: WARNING lab example trust-bundle root built in` at boot and in `cert status`, and the flash tool gives such an image no device identity.

### Online check-in (`cert sync`)

Build settings: `NEXUSAI_CERT_SYNC_HOST` + `NEXUSAI_CERT_SYNC_PIN_SHA256`
(SHA-256 of the service leaf certificate; both or neither), optional
`NEXUSAI_CERT_SYNC_PORT` (443). Without a host: `cert: sync not configured`,
and `cert load` still works. Boot prints `cert: sync host <host>:<port>
(pinned)`. Give a LAN service as an IPv4 literal: a DNS name that resolves to
a private address is refused (`policy-denied`) unless the net policy
allows its range. `NEXUSAI_CERT_BOARD_SERIAL`
(the serial certsvc enrolled) enables adopting a renewed identity
certificate; without it `cert status` says `identity renewal off` and a
stored renewal is not served either. The check-in host's pin changes only at
the local console (`server-pin add|remove` refused elsewhere, audited).

The board fetches its bundle over mTLS from the pinned host. The bytes pass
the same checks as `cert load`. Schedule: once the network has an address,
then every 6 h; after a failure it retries after 1 min, doubling up to 6 h.
`cert sync` (local console only) runs it now, for up to 45 s:
`installed bundle seq N`, `up to date`, `no bundle on the service yet`,
`refused (<reason>)` (the service said 403/400, or the bundle failed a check,
e.g. `rollback`), or `failed (<reason>)` (`tcp-connect`, `tls-handshake`,
`timeout`, `cancelled`, ...). After a refusal or failure the stored bundle is
kept. A revoked board fails as `tls-handshake`, not as a refusal. If the
bundle file cannot be written (full volume), the verified bundle is still
enforced from RAM and `cert status` says `active bundle seq N is NOT
persisted`; each check-in retries the write. A reboot before it lands, or a
power cut between the two writes, leaves no active bundle (`cert: stored
state seq N has no matching active bundle`); the next check-in or `cert
load` of seq N makes it active again, but only free space makes it survive
a reboot.

A scheduled run holds the console and the screen for up to 15 s. Ctrl-C
cancels it. Typed input is kept and replayed, and the first key prints
`cert: background check-in running; typed input is kept (Ctrl-C cancels)`
once. It waits while something is in the way: `cert status` shows `sync
deferred since <n>s ago (<reason>; ...)`. Reasons: `command`, `typing`,
`input-pending`, `window-active` (a window or app had input in the last
60 s), `foreground-app` (a script, inference or modal loop without an idle
point), `stack-headroom` / `stack-latched` (too little stack at the app's
idle point), `safety-display`. A `safety-link` build without the QEMU bench
transport never runs scheduled check-ins (`cert sync` still works). Live content is never interrupted:
`live-medical`, `live-video`, `recording`, `usb-share-window`,
`app-do-not-interrupt` (`_gui.do_not_interrupt(True)`). After 1 h of
deferral, the reason is audited once (`sync-deferred-past-cap:<reason>`).
A screen that always shows live content therefore never checks in: its
bundle expires and USB certificate mode stops. Fix: `cert load` the
portal's `.nxcb` download. It is announced ahead (2026-11-27 rule): inside the last
min(7 days, threshold) always, and from the threshold min(max(7 days, 25 % of
its lifetime), half its lifetime) on only when a check-in cannot happen (held,
failing, offline, no server, 24 h without success), `cert status`
prints `cert: WARNING trust bundle expires in N days ...` with the reason,
a daily status note, one audit row per bundle and level
(`bundle-expiry-warning|urgent`, `bundle-expired`), one unconditional UART
line at URGENT and at EXPIRED (at a clean prompt), and a line in the USB
share window.

`cert status` also shows `cert: identity renewal waiting for the clock
(...)` when the bundle holds a newer certificate but the clock is unset.
Audit rows (`cert_bundle`): `sync-installed:<seq>`, `sync-refused:<reason>`,
`sync-failed:<reason>`, `sync-up-to-date`, `sync-no-bundle-yet`. A `cert
sync` writes one every time, scheduled runs only on change. Identity rows
(`tls_identity`): `identity-renewed`, `identity-renewal-refused:<reason>`.
QEMU-verified (`make test-cert-sync`, needs Docker); board-pending (G6 in
`docs/evidence/board/`).

### Copying recordings to a PC

Build feature `usb-mtp` (in the 5B LLM images). An Admin allows it: `usb share enable --by <admin> <pw>
<code>`. Release a file: `rec export <name> --by <user> <pw> <code>` copies
`/rec/<name>` to `/export` once and records its sha256; `rec unexport`,
`rec exported`. Only Admin and Clinician may export or share (not Patient).
`usb share start --by <user> <pw> <code>` signs in; until then the PC sees
no storage. Default mode is encrypted: each file arrives as `<name>.zip`
(AES-256) and the passphrase is shown once on the device, never logged —
open it with 7-Zip or Keka (Mac: `make mac-recordings-app`). `usb export mode plain
--by <admin> ...` serves files as-is and records the attestation "site
workstations are full-disk encrypted"; the site must make that true. The
PC can only read. Sessions end on `usb share stop`, 10 min idle, 60 min
total, or when the user is removed. Every file sent is in the audit chain
(`USB_EXPORT`). The customer keeps the BAA, decides where copies may be
stored, and encrypts workstations in plain mode. `usb share status`,
`usb share selftest`.
Everything but status/stop works only at the local console, not over SSH.
A corrupt export manifest disables exports; `usb export reset --by <admin>
...` clears `/export` without touching recordings.

Plug-in (`NEXUSAI_USB_GADGET=1`, the default): a PC on the USB-C port opens the
sign-in window; closing it ends the session. `usb role` prints the role.
Board-unverified until gates G1-G3 (`docs/evidence/board/`).

The USB drive (default, transport `msc`): the PC sees a write-protected
USB stick (exFAT, generated on the fly, nothing is stored on the card), so
no MTP tool or Mac app is needed; "Preparing files NN%" shows while
encrypted tags are computed. Scope `released` (default) shows the exported
files; `usb export scope home --by <admin> <pw> <code>` shows `/rec`,
`/export`, `/videos`, `/var/medical`, `/sandbox` (Admin, plain mode only;
a Clinician always gets `released`). `usb share transport msc|mtp --by
<admin> ...` picks the USB function (MTP stays as the fallback until gate
G4); scope and transport changes are refused during a session, transport
also while a PC is attached. `usb share refresh` re-presents the drive.
`usb share status` shows scope, transport (the running one) and progress.
Board-unverified until G4.

Certificate mode (`usb export mode cert --by <admin> <pw> <code>`) encrypts
each released recording as CMS AuthEnvelopedData with AES-256-GCM to every
usable workstation certificate and the recovery certificate in the verified
bundle. Needs a `NEXUSAI_ALLOW_CLASSICAL=1` build (RSA/P-256 recipients),
a set clock and `cert load`; expired bundles, no usable
workstation, or no usable recovery certificate are refused. Private recipient
keys never belong on the board. With transport `msc`, plugging in a PC starts
without device-user sign-in and displays `Sharing encrypted files
(certificate mode)`; certificate-mode MTP still requires `usb share start`.
The PC sees only `NX-0001.p7m`, `NX-0002.p7m`, … and an encrypted `INDEX.p7m`
whose CSV identifies the recordings, sizes, hashes, releasing user and time.
Decrypt with OpenSSL 3 (not macOS LibreSSL), for example:

```sh
openssl cms -decrypt -binary -inform DER -in NX-0001.p7m \
  -recip workstation.pem -inkey workstation-key.pem -out recording.bin
openssl cms -decrypt -binary -inform DER -in INDEX.p7m \
  -recip recovery.pem -inkey recovery-key.pem -out INDEX.csv
```

Lost-certificate recovery: keep the recovery private key offline, and retain
retired recovery keys because loading a new bundle does not re-encrypt old
exports. Use the matching recovery certificate and key to decrypt the old
`.p7m` files and `INDEX.p7m`; verify the plaintext hashes against INDEX.
Enroll a replacement workstation certificate and a current recovery
certificate in a newly verified bundle, then re-copy/re-encrypt the recovered
originals to that newly enrolled certificate set. Keep the original encrypted
files until every new copy decrypts successfully; only then retire the old
workstation copies, not the offline recovery keys needed for historical
backups. Board verification of certificate-mode drives, host decryption and
this drill is pending G5 (`docs/evidence/board/2026-11-25-usb-cert-g5.md`);
`make test-usb-cert` is the QEMU/OpenSSL 3 gate, not board evidence.

### Authorization (RBAC)

| Role | Default permissions |
|---|---|
| `Admin` | Everything (incl. `ManageUsers`, `ManageEncryption`, `RebootSystem`) |
| `Clinician` | `ReadPatientData`, `WritePatientData`, `ExportPatientData` |
| `Patient` | `ReadPatientData`, `ExportPatientData` (own data) |
| `Auditor` | `ViewAuditLog`, `ViewComplianceReports` |
| `None` | nothing |

Step-up MFA is required for high-impact permissions
(`DeletePatientData`, `ManageUsers`, `ManageEncryption`, etc.) — caller
must hold a fresh step-up grant within `STEP_UP_TTL_S` seconds.

### Session integrity

Every privileged dispatch site (HTTPS / gRPC / SSH / Python sandbox)
re-verifies the peer binding before invoking the handler:

```rust
if let (Some(token), Some(binding)) = (&conn.session_token, &conn.peer_binding) {
    if !auth::session::verify_peer(token, binding) {
        // audit-log + deny
    }
}
```

Mismatch is a terminal denial (the handshake-time binding doesn't
match what the dispatcher sees now → cross-origin replay attempt).

### HIPAA mode

`security_config.hipaa_mode` (default `true`) gates the LLM-remote
path, encryption-at-rest enforcement, audit-log mandatory-on, and the
session-timeout maximums.  See [§9.2](#92-release-blockers) for what
satisfying HIPAA mode requires (BAA signed + min TLS 1.2 + audit on +
encryption at rest + login-attempt cap).

### Audit log

- **Backend:** `kernel::audit::AUDIT_LOG`, hash-chained, persisted to
  `/var/log/audit.chain` in the EFS2 volume.
- **Tamper detection:** each entry's `prev_entry_hash` references the
  prior entry; corrupting any byte breaks the chain.
- **PHI safety:** entries store `data_hash: u32` (CRC32), never the
  actual data.  Resource strings are from a finite static-string
  whitelist (no operator-controlled bytes).
- **Step-up audit:** every step-up MFA denial emits a
  `CapabilityDeny` entry tagged `rbac_step_up_required` for SOC review.

See [docs/security/AUDIT_TOOLING.md](docs/security/AUDIT_TOOLING.md)
for the complete audit-resource taxonomy.

### Interaction log

`/var/log/interaction.log` answers one question: what did this device
exchange, with whom, when, how much, and how did it end? One row is written
for each model call, network connection, USB device, console command and agent
step. Rows hold no prompt, answer, payload or file name.

| Command | Effect |
|---|---|
| `log io [n]` | The last rows (20 by default) |
| `log io dir=out outcome=fail` | Filter; also `chan=`, `actor=`, `peer=`, `what=`, `note=`, `boot=`, `org=` |
| `log io req=<n>` | Everything one typed line caused |
| `log io stats` | Rows written, waiting and lost, and the state of the stores |
| `log io verify` | Check that no row was changed or removed |
| `log io config` | Level, channels and how long rows are kept |

A device maker can also have the text of exchanges kept (level 3), sealed to
the maker's key. It is off unless the image carries that key and the level is
set. Such text may hold patient data; settle the agreements first. Not yet
run on a board. Guide:
[docs/security/INTERACTION_LOG.md](docs/security/INTERACTION_LOG.md).

---

## 7. Networking

### 7.0 Physical interfaces

- **Wired Ethernet (Orange Pi 5B):** the onboard RJ45 is driven by the new
  `net_gmac_rk3588` driver (DWMAC EQoS GMAC1 @ `0xFE1C0000` + RTL8211F or
  YT8531 PHY), enabled by the `net-gmac-rk3588` feature in the `board-orangepi-5b`
  bundle. Boot brings up clocks/pinmux/GRF delaylines/PHY reset
  (`cru_rk3588::enable_gmac1`), probes the MAC+PHY, runs DHCP automatically,
  and starts gRPC/HTTPS (SSH: §7.3) on the lease. `net status` shows link/MAC/IP; `gmac`
  prints ring/PHY diagnostics; `ping <ip>` routes per §7.6. The DWMAC core
  has no fused MAC: the driver uses `NEXUSAI_GMAC_MAC`, else the core's
  address, else a seed-derived per-device LAA (seedless dev:
  shared `02:4E:58:41:49:01`); `gmac` prints `mac_source=`.
- **WiFi (Orange Pi 5B):** the OEM AP6275P (BCM43752, WiFi 6) is
  PCIe-attached (`pcie@fe190000`) and is **detected** at `wifi on`
  (PCIe link-up check), but its FullMAC data path is not implemented yet —
  `wifi scan`/`wifi connect` report this explicitly. Use wired Ethernet for
  connectivity on the 5B. M.2/SDIO modules (RTL8852BS/AP6256/AIC8800) keep
  the existing SDIO scaffold path.

### 7.1 TLS posture

- **Versions:** TLS 1.3 only.  No TLS 1.2 fallback, no SSL.
- **Cipher suites:** server `TLS_CHACHA20_POLY1305_SHA256`; the
  client also offers `TLS_AES_128_GCM_SHA256`.
- **Key agreement:** X25519MLKEM768 hybrid.
- **Signatures (server / mTLS client):** ML-DSA-65. X25519, Ed25519,
  ECDSA-P-256 only with `NEXUSAI_ALLOW_CLASSICAL=1`.
- **Replay protection:** 0-RTT disabled.
- **HKDF-SHA256 key schedule** with length-prefixed `info` parameter
  (closes length-extension hazards).

### 7.2 Inbound HTTPS / gRPC (mTLS)

`https.rs` + `grpc.rs` track:

- TLS handshake state + verified-cert digest
- Auth-level peer binding (`HttpsConn::peer_binding`)
- Auth-level session token (`HttpsConn::session_token`) — minted via
  `peer_pin::mint_session_for_peer` when the cert is registered.
- Auth-level user_id (`HttpsConn::auth_user_id`)

Every privileged route handler verifies the peer binding before
running.  Anonymous mTLS peers (no pin entry) reach the connection
layer but cannot pass RBAC-gated operations.

### 7.3 Inbound SSH

`sshd.rs` accepts `ssh-mldsa-65` pubkey auth (Ed25519: classical builds);
password auth needs a set password and the key policy off.  Each
authenticated session gets:

- `Session::peer_binding` — domain-separated SHA-256 of the verified pubkey
- `Session::session_token` — minted via `peer_pin::mint_session_for_peer`

The `SessionShell`, `SessionExec`, and `SessionSubsystem` events all
re-verify before dispatch.

### 7.4 Server-cert pinning (outbound TLS)

For outbound HTTPS calls (notably `llm_remote`), the kernel does not
carry a CA bundle.  Instead each remote endpoint must be **pinned** by
its leaf-cert SHA-256 or a CA anchor (`add-ca`).  See [docs/security/AUDIT_TOOLING.md §Layer 3](docs/security/AUDIT_TOOLING.md#layer-3-audit-ready-run-llm-azure)
for the full design.

Operator workflow:

```
# Add a pin (CLI):
server-pin add api.openai.com <64-hex-chars>

# Or via signed boot file (server-pins.conf+.sig):
strict on
api.openai.com           1 a1b2c3...
my-account.openai.azure.com 1 deadbeef...
```

In strict mode (the default), an unpinned host fails closed.

| Choice | Command | When the server renews its certificate |
|---|---|---|
| Pin the server's own certificate | `server-pin add <host> <sha256>` | Needs a new pin |
| Trust the CA that issued it | `server-pin add-ca <host> <sha256>` | Nothing to do while the CA stays |

With a CA the device checks the whole chain: signatures, host name, validity
and usage. The clock must be set. Get a fingerprint with `openssl x509 -in
cert.pem -outform DER | openssl dgst -sha256`. `server-pin remove` and
`server-pin remove-ca` undo an entry, `server-pin status` counts them, and
`server-pin revoke-cert <sha256>` refuses a certificate even where it is
pinned or its chain is valid. There is no CRL or OCSP check. Entries typed at
the local console are saved and in force after a restart; the reply says so,
or why not (typed over SSH, or a per-boot file key). `make flash
SERVER_ANCHORS="<host>" SERVER_PINS="<host>=<sha256>"` builds them in.
Guide: [docs/security/OUTBOUND_TLS_SERVER_AUTH.md](docs/security/OUTBOUND_TLS_SERVER_AUTH.md).

Run `make audit-run-llm-azure` ([§8](#8-llm-integration)) to populate
pins automatically.

### 7.5 Network policy

`net_policy::NET_POLICY` enforces a hostname allow-list and re-checks the
resolved IPv4 (anti-rebinding) on outbound connects. The IPv4 check admits
every public address unless CIDRs are configured, and boot pre-allows the
OpenAI/Anthropic/Azure/NTP hosts (networking-10; EGRESS workstream).

---

### 7.6 IPv4 addressing, routing and ARP

DHCP or `net config static|dhcp` (persisted); past lease expiry with no
server the device will relinquish the address. See
`docs/architecture/ipv4-networking.md`.

### 7.7 Time and clock

`time status|sync|set`; an unset clock blocks HL7, cloud, MFA. See
`docs/architecture/time-service.md`.

### 7.8 Wi-Fi with a company login (802.1X)

On the Orange Pi 5 Plus: `wifi enterprise [--wpa3] <ssid> peap
identity=<user> ca=</path/ca.pem> server=<radius name> password=<password>`,
or `... tls identity=<id> cert=<path> key=<path> ca=<path> server=<name>`.
`ca=` and `server=` are required, the clock must be set, and `password=`
comes last. Sign-in data stays in RAM and out of the history. After three
refused passwords the device stops trying. Tested on a development computer
only; it has not joined a real network of this kind. Guide:
[docs/development/wifi-enterprise.md](docs/development/wifi-enterprise.md).

### 7.9 Bluetooth Low Energy

The device can scan, connect to peripherals and read or write their values.
It is off until the site's signed management profile switches it on, which needs
no sign-in at the device ([docs/development/mdm.md](docs/development/mdm.md#bluetooth)),
or an Admin types `bt on --by <admin> <password> <code>`.

| Command | Effect |
|---|---|
| `bt status`, `bt devices`, `bt bonds` | State, found devices, saved pairings |
| `bt scan 5`, `bt connect #1` | Look for 5 seconds, connect to the first result |
| `bt services 0`, `bt chars 0`, `bt read 0 3` | List and read values on connection 0 |
| `bt pair 0 --by ...`, `bt confirm 0 yes` | Pair, then confirm that both devices show the same digits |
| `bt forget <address> --by ...` | Delete a pairing; a saved pairing is never replaced by itself |

A pairing without a code encrypts the link but does not prove which device is
at the other end. Bluetooth values never reach the monitor screens or an
alarm. Of the board images only the Orange Pi 5 Plus has Bluetooth; pairing is
tested with a simulated radio only. An app can also switch the radio on, pair
and delete a pairing (`bluetooth.on()`, `dev.pair()`, `bluetooth.forget()`); an
app that pairs must show the six digits to a person. Under a signed profile it
pairs only sensors the profile lets staff pair. `app run bt-scan` and `app run heart-rate`
are example apps. Guides: [docs/development/bluetooth.md](docs/development/bluetooth.md),
[docs/development/bluetooth-python.md](docs/development/bluetooth-python.md).

### 7.10 Redundancy group

Two to seven devices on one Ethernet can agree on one leader, which alone
answers on the service address and the medical listener ports. If it stops,
another member takes over and starts the work again; files and sessions are
not copied. The group is described in a file at build time (`make flash
REDUNDANCY=<file.json>`) and is in no standard image.

| Command | Effect |
|---|---|
| `group status` | Role, leader, members, and who owns the outputs |
| `group log` | Changes of leader |
| `group key <64 hex digits> --by ...` | Set the shared key, the same on every member |
| `group step-down --by ...` | The leader lets go now |
| `group takeover --by ...` | Take over here. First make sure the old leader is really off, or two devices may own the outputs |

With two members and no witness, takeover is by hand only. A group tolerates
one fault of the kinds `tools/nxgroup.py report` lists for its layout; the
same software fault can stop all members. Tested in QEMU, not on boards.
Guide: [docs/development/redundancy-group.md](docs/development/redundancy-group.md).

## 8. LLM integration

### 8.1 Local LLM (Qwen2.5 packs by default)

```sh
make stage-qwen25           # Qwen2.5 Q4_0 GGUF -> .state/qwen25.nxllm
make run-llm                # boot with the local model
```

Board images take the pack named by `LLM_REAL_FLAT_PACK`; `make
pack-tinyllama` stages a small demo pack. Prompts route through
`llm_engine::infer_local`; the model loads from EFS2 or a raw disk LBA.

Images for the Orange Pi 5B can hold a second model that only writes scripts
and screens, while chat stays on the main one. `llm coder status` shows it,
`llm coder open` loads it, `llm coder unload` frees its memory, and `llm
route` shows which model writes what.

### 8.1a Loading raw GGUF files directly

As an alternative to pre-packed `.nxllm` images, the kernel can ingest a
raw GGUF file: it synthesises an equivalent pack in memory at load time
(same loader, same semantics — conversion preserves values exactly).

```sh
# Host: append a GGUF blob to a disk image at a chosen LBA
python3 tools/append_pack_to_image.py --image .state/gguf-test.img \
    --blob /path/to/model.gguf --gguf --start-lba 1500000

# Guest console
llm open gguf-blob:1500000
llm status                  # family=gguf:<arch> manifest=gguf-direct
llm infer 20 hello
```

Supported today: Llama-family architectures with F32 / Q4_0 / Q4_1 /
Q6_K tensors.  Known limits: qwen2 / gemma2 / phi3 are still rejected
by the converter, and Q6_K embeddings are re-quantised to Q4 (the host
packer avoids this via `--embed-precision=f16`).  Large GGUF loads are
CPU- and RAM-admitted like pack loads — under heavy load the CPU
admission gate may defer the open (retry when the console is idle).

### 8.1b NXGraph — MLP / ViT / CNN on the NPU

NXGraph (spec `docs/npu/nxgraph.md`) runs standard feed-forward models —
MLPs, Vision Transformers, CNNs — compiled on the host from ONNX with
`tools/onnx_to_nxgraph.py`.  Execution is a W8A8 hybrid: every
matmul-class op (MatMul/Gemm, Conv2D via im2col) is quantized to int8 and
dispatched to the RKNPU2 mode-2 matvec primitive; everything else
(LayerNorm, Softmax, GELU, pools, reshapes) stays f32 on CPU.

```sh
ai nxgraph selftest          # dispatch a known matvec, verify the result
ai nxgraph run <path>        # run a .nxgraph model from the filesystem
```

NPU dispatch blobs are baked into the kernel image at build time
(`assets/rknpu_matvec/` → `build.rs`), so staging a new model means:
re-emit geometries → `make gen-nxgraph-blobs MODEL=<model>.nxgraph` (or
`make gen-vision-blobs` for the committed SigLIP-So400m / ResNet-18 /
MLP-Mixer-S/16 shape manifest) → rebuild.  v1 limits: M = 1
(single-sample) only, and `rows <= 8192` per dispatch — taller matmuls
silently fall back to the CPU SDOT path.
Full `llm` verb list: docs/architecture/llm-runtime.md › Operator verbs.

### 8.1c Inference caches — `llm cache` and `llm kvmemo` (2026-10-20)

Two avoid-recompute caches sit in front of the local engine's
prefill/generation path; both are **RAM-only and PHI-class** — nothing is
persisted, `clear` zeroes the buffers, and both stores drop on model unload
(the persisted `/etc/agentic/kv-snapshot*.bin` declared-prefix snapshots
remain the only KV that survives a reboot):

- `llm cache [status|on|off|clear|entries <n>]` — exact-match
  prompt→response cache. Greedy-only: with temperature > 0 the cache is
  bypassed, so sampling is never defeated by a replayed answer. A hit
  prints `prompt cache: hit reused=<n> tokens`.
- `llm kvmemo [status|on|off|clear|budget <mb>]` — KV prefix memoization.
  Prompts sharing a prefix with anything already computed restore that
  prefix's KV from RAM instead of re-prefilling. Prefix-only by
  construction (chain-hashed 64-token blocks; KV depends on full context +
  absolute RoPE); also cleared on `llm context` and backend-mode changes.

Hits show in the status lines (`prompt cache:` / `kvmemo:`, `llm status`
trailers). Mutations emit ConfigChange audit rows; a prompt-cache hit emits a
DataRead row with a CRC32 key fingerprint, never content (SOC 2 CC8.1). Design detail:
docs/architecture/llm-runtime.md › Avoid-recompute caches.

### 8.1d MoE models (OLMoE) — streaming and the high/low RAM split (2026-11-07)

The full Orange Pi 5B image (`image-orangepi-5b-full`) carries OLMoE-1B-7B (64 experts,
top-8 routing) as model slot 2 alongside the dense primary, planner and coder.
The pack is 4.03 GiB — **larger than the entire high-RAM window of an
8 GB board**, so it can never be fully resident there and always streams
weights from the SD card. This is by design; the dense residency refusal
does not apply to MoE packs.

Memory-split policy — which RAM does what:

- **High RAM** (the `[4 GiB, NEXUSAI_RAM_GB)` model-heap window; 4.0 GiB on
  an 8 GB 5B) holds the **resident models and the Q4 expert working set**.
  This heap genuinely frees memory, so caches can evict and reuse it.
  It is already shared: dense primary (~1.1 GiB) + planner (380 MiB) +
  KV caches/snapshots (~300 MiB) leave ~2.1 GiB free.
- **Low RAM** (< 4 GiB; bump allocator — **never frees until reboot**)
  holds the kernel and the **small DMA bounce/staging buffers only**,
  because NPU DMA requires physical addresses below 4 GiB. Never point a
  GiB-scale budget at it: `npu moe-experts budget 2048` exhausts it, trips
  the weight-staging OOM latch, and forces every NPU matvec onto the CPU
  until the next model unload (board-observed 2026-11-07). Keep
  `npu moe-experts` off or at its 256 MiB default.

The streamed-MoE speed lever is the **raw-Q4 expert-slice cache**: hot
expert slices (~1 MiB each) are cached in high RAM and served by the fast
parallel SDOT kernels; repeats cost zero SD reads. Cold tokens still page
from SD (expect seconds for the first tokens of a new topic).

```sh
llm model select 2 && llm open selected   # streamed open, seconds
llm moe-cache                             # budget/used/slices/hits/misses
llm moe-cache 2816                        # raise the budget (see below)
llm status                                # LLM moeq4cache ... trailer
```

The 5B full image bakes a 1792 MiB default (`MOE_Q4_CACHE_MB` at image build).
If you unload the dense primary (`llm unload`), the freed ~1.1 GiB lets you
raise the cache to ~2816 MiB. Watch `hits` across a conversation — rising
hits mean the working set fits; persistent misses on repeated topics mean
the budget is below the working set (LRU thrash) and more RAM would help.
Full residency needs a 16 GB board: rebuild with `NEXUSAI_RAM_GB=16` (12 GiB
window — the whole pack fits).

Two operational rules for streamed MoE:

1. **Avoid re-opening the model** (`llm open selected` twice in one boot):
   low-heap staging buffers from the first open are never reclaimed, and the
   second open can starve the 12 MiB attention staging into the OOM latch.
   Reboot to fully reclaim.
2. **The first open right after boot can fail with `manifest-read-failed`**
   (transient first-big-SD-read class) — just retry once.

### 8.2 Remote LLM (Azure OpenAI / OpenAI)

The recommended production path for any model larger than what fits
on the device.

**Audit-ready launch:**

```sh
make audit-run-llm-azure \
    ACCOUNT=my-azure-openai-account \
    RESOURCE_GROUP=my-rg \
    DEPLOYMENT=gpt-4o-mini \
    AUDIT_BAA_SIGNED=1
```

What this does (in order):

1. `gate az-cli-present` — `az` is on PATH.
2. `gate az-logged-in` — `az account show` succeeds.
3. `gate azure-account-reachable` — `az cognitiveservices account show`
   resolves the endpoint URL.
4. `gate hipaa-posture` — refuses unless `AUDIT_BAA_SIGNED=1` (or `AUDIT_MODE=dev`).
5. `gate branding-identity` — refuses unless the four per-device
   branding fields are populated (or `AUDIT_MODE=dev`).
6. `gate azure-cert-pin-resolve` — opens a real TLS connection to
   the Azure endpoint, captures the leaf cert, computes SHA-256.
7. **Stages**: writes `etc/agentic/server-pins.conf` with `strict on`
   + `<azure-host> 1 <hex-sha256>`.  In dev mode, also writes
   `etc/agentic/hipaa-mode-override` with `hipaa_mode=off`.
8. Hands off to `make run-llm-azure` — boots QEMU.

The Markdown pre-flight report is written to
`state/audit/llm-azure-prelaunch.md`.  Auditors read that first.

**Cert rotation:**

Azure leaf certs rotate every 60–90 days.  When the rotation happens,
re-stage the pin without rebuilding:

```sh
make verify-llm-azure-pin ACCOUNT=my-acct RESOURCE_GROUP=my-rg
```

### 8.3 LLM remote configuration on disk

`/etc/agentic/llm-remote.conf`:

```
enabled=1
provider=azure-openai
host=my-account.openai.azure.com
deployment=gpt-4o-mini
api_version=2024-12-01-preview
api_key=<staged at boot, never on the wire>
```

The `api_key` is only present after the audit wrapper runs; the kernel
never logs auth-header values.

### 8.4 Default HIPAA-on posture

`validate_hipaa()` requires `baa_signed=true`, but the shipped default is
**true** (`security_config.rs`), so remote inference is permitted out of
the box (ai-runtime-v01; EGRESS flips it). After `hipaa baa-revoke`:

```
console: remote unavailable (hipaa-not-configured); trying local
```

Two paths to unblock:

```
# With a BAA in place:
hipaa baa-sign

# Or for non-clinical / dev / bench:
hipaa mode-off
```

---

## 9. Production deployment

### 9.1 The gate

Run the project's own production-readiness gate:

```sh
make verify-production-readiness
```

The expected pass-state output is:

```
== Production Readiness Summary ==
Passed: 51
Warnings: 0
Failures: 0
Release blockers: 0
STATUS: READY for production release.
```

Anything below `STATUS: READY` is documented in
[docs/security/PRODUCTION_GATE_CHECKLIST.md](docs/security/PRODUCTION_GATE_CHECKLIST.md).

### 9.2 Release blockers

The authoritative, numbered list is [docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md);
most blockers are code-side. Provisioning ([§10](#10-per-device-provisioning))
covers the operator inputs (FDE seed strategy, device TLS cert/key, SSH
host key); the external TLS audit is a third-party engagement
([docs/security/AUDIT_TOOLING.md](docs/security/AUDIT_TOOLING.md)).

### 9.3 Recommended fleet workflow

```sh
# 1. Get an external TLS audit + commit the report
git add docs/security/TLS_EXTERNAL_AUDIT.md && git commit ...

# 2. For each device:
make provision \
    SERIAL=DEV-0001 HOSTNAME=dev0001.example.com \
    CA_CERT=manufacturing/ca.crt CA_KEY=manufacturing/ca.key

# 3. Build the per-device image
make build

# 4. Sanity-check
make verify-production-readiness

# 5. Run the internal audit one last time
make audit-ready

# 6. Image to flash media
make image-orangepi-ai-station    # (or your target board)

# 7. Flash to the SD card / eMMC (per device, with identity injection):
make flash-list
make flash-image \
    IMAGE=.state/board-images/orangepi-ai-station/disk.img \
    DEVICE=/dev/disk4 \
    SERIAL=DEV-0001 \
    FLASH_CONFIRM=1
```

For the full flashing runbook (safety gates, fleet flashing, recovery
when the post-flash automount fails, audit-log format) see
[**docs/deployment/FLASHING.md**](docs/deployment/FLASHING.md).

---

## 10. Per-device provisioning

The provisioning tool emits all four per-device blockers in one
invocation.

### 10.1 Recommended flow (in-house CA)

```sh
make provision \
    SERIAL=DEV-0001 \
    HOSTNAME=device.example.com \
    CA_CERT=manufacturing/ca.crt \
    CA_KEY=manufacturing/ca.key
```

This produces `provisioning/DEV-0001/`:

| File | Purpose |
|---|---|
| `tls_cert.pem` | P-256 leaf cert signed by your CA |
| `tls_key.pem` | Matching private key (chmod 600) |
| `ca_cert.pem` | Copy of your CA cert (for `ca_cert_pem`) |
| `ssh_host_ed25519` | Ed25519 SSH host key (classical builds only) |
| `ssh_host_ed25519.pub` | Public side (distribute to admins) |
| `fs_key_seed.bin` | 32-byte CSPRNG FDE seed (chmod 600) |
| `manifest.json` | SHA-256 fingerprints + provisioning metadata |

`branding.yaml` is rewritten in place to point at the new files.

### 10.2 External-CA flow (two-step)

For commercial CAs that must sign each cert:

```sh
make provision-csr SERIAL=DEV-0001 HOSTNAME=device.example.com
# → submit provisioning/DEV-0001/tls.csr to your CA
make provision-merge SERIAL=DEV-0001 SIGNED_CERT=path/to/signed.pem
```

### 10.3 Other operations

```sh
make provision-inspect SERIAL=DEV-0001    # print manifest
make provision-revoke  SERIAL=DEV-0001    # delete bundle (irreversible)
make test-provision                       # run the smoke-test suite (13 cases)
```

See [docs/security/PRODUCTION_GATE_CHECKLIST.md §Recommended](docs/security/PRODUCTION_GATE_CHECKLIST.md#recommended-use-toolsprovision_devicepy)
for the full reference.

---

## 11. Internal audit toolkit

The internal audit toolkit is what an external auditor runs first.
Pass = auditor skips re-finding internal regressions and goes straight
to the high-value review.

### 11.1 Run the full audit

```sh
make audit-ready
# → state/audit/audit-report.{json,md}
```

Eight stages:

| Stage | Coverage |
|---|---|
| `property` | Random-input fuzz of X.509 + pin registries (5000-op stateful) |
| `differential` | Our X.509 parser vs python-cryptography reference (byte-equal SPKI) |
| `full-tests` | Every host-runnable test (338+) |
| `production-readiness` | Project's own gate (mechanical FAILs only — operator-action blockers reported separately) |
| `gpt5-regression` | Azure GPT-5 request shape stable |
| `provisioning` | Per-device tool smoke (cert chain validates) |
| `audit-llm` | `audit-run-llm-azure` wrapper smoke |
| `no-default-build` | `--no-default-features` build keeps compiling |

### 11.2 Subsets

```sh
make audit-property         # Just the random-input fuzz
make audit-differential     # Just the X.509 cross-check
make audit-fixtures         # Regenerate the differential fixture
```

### 11.3 What the toolkit doesn't cover

- Side-channel timing analysis (needs `dudect`, `ctgrind`)
- Protocol-level model checking (Tamarin, ProVerif)
- Differential fuzzing at TLS-record layer

These are external-audit territory.  See
[docs/security/AUDIT_TOOLING.md](docs/security/AUDIT_TOOLING.md) for
the rationale.

---

## 12. Development

### 12.1 Build targets

```sh
make build                              # debug by default; images use release
cargo check                             # default-features check
cargo check --no-default-features \     # built-in interpreter path
    --features="video-vpu,npu-rk3588,npu-rk3588s"
cargo test-host                         # host-target tests (--target host-tuple)
```

Tests are in [tests/kernel_unit_tests.rs](tests/kernel_unit_tests.rs)
and [tests/real_modules.rs](tests/real_modules.rs), which #[path]-mount
pure kernel/driver modules on the host.

### 12.2 Adding a kernel module

1. `src/kernel/<name>.rs` with `#![allow(dead_code)]` + `#[cfg(not(feature = "micropython"))]` gates as needed.
2. Add `pub mod <name>;` to [src/kernel/mod.rs](src/kernel/mod.rs).
3. If the module needs FFI exposure to Python, add wrappers in [src/kernel/python.rs](src/kernel/python.rs) `mod mp_ffi`.
4. If admin-only, gate via `require_manage_users()`.
5. Add tests in `tests/kernel_unit_tests.rs` (mirror the existing `#[path = "../src/kernel/..."]` include pattern).

### 12.3 Adding a CLI command

1. Find the dispatch in [src/kernel/cli.rs](src/kernel/cli.rs) (search for `name == b"reboot"` for the existing pattern).
2. Add `} else if name == b"<cmd>" { handle_<cmd>_command(args, uart); }`.
3. Implement `handle_<cmd>_command`, audit-log via `kernel::audit::audit_log` for any state mutation.

### 12.4 Adding a Python builtin

The fallback interpreter (in [src/kernel/python.rs](src/kernel/python.rs)
under `#[cfg(not(feature = "micropython"))]`) has a centralised
`call_builtin` dispatcher.  Add a new arm there.

### 12.5 Building apps

Two paths: **Python sandbox apps** (most common — drop a `main.py`
into `/sandbox/<app-id>/` or freeze it into the image; capability-
gated; no kernel rebuild) and **Rust kernel modules** (full kernel
privilege; compile-time; expose to Python via FFI).

The full guide with runnable examples (clinical-note summariser,
TMP102 driver), the FFI reference, host-side test patterns, and
distribution options is in
[**docs/development/APP_DEVELOPMENT.md**](docs/development/APP_DEVELOPMENT.md).

### 12.6 Regenerating compliance docs

```sh
python3 tools/compliance/ucf_export.py --emit
```

Generated cross-walks (`COMPLIANCE_*_CONTROLS.md` at the repo root, plus
ISO27001_SOA, the 62304 CSV and the treatment plan) are never edited by
hand; `ucf_export.py --check` fails in CI when they drift.

---

## 13. Troubleshooting

### Symptom: `hipaa-not-configured` from the LLM

`baa_signed = false` (after `hipaa baa-revoke`; the default is true)
blocks the LLM remote path.  Two fixes:

```
# With a BAA in place:
hipaa baa-sign

# Or, dev/bench:
hipaa mode-off
```

### Symptom: TLS handshake fails with `bad_certificate`

The remote cert isn't pinned.  Two scenarios:

1. **Strict mode + host with no pin or CA anchor** → fail closed.  Add one: `server-pin add|add-ca <host> <hex>`.
2. **Pinned but mismatched** → cert rotated.  Refresh: `make verify-llm-azure-pin ACCOUNT=… RESOURCE_GROUP=…`.

### Symptom: Boot fails with `nexusai: FATAL — HIPAA mode requires a provisioned root seed; halting`

`fs_key_persistence_strategy=ephemeral-random` in HIPAA mode is a
fail-closed condition.  Either:
- Set `fs_key_persistence_strategy: provisioned-hmac` + run `make provision`,
- Or build a dev image with `hipaa-mode-override` staged.

### Symptom: Console says "remote agent inference unavailable or low-confidence"

After the HIPAA gate or network gate refuses, the OS falls back to
the local model and may not have one available.  Run
`make pack-tinyllama` or fix the remote-LLM gate.

### Symptom: `cargo check --no-default-features` fails

The fallback Python interpreter is gated under `not(feature = "micropython")`.
Make sure your code doesn't break under that config — the
`audit-ready` aggregator includes this build as a stage.

### Symptom: QEMU tests fail with `model load deferred — CPU exhaustion predicted` / `remediation journal timeout`

The predictive CPU admission gate (`src/kernel/resource.rs`) reads the
guest's own busy metric, and under HVF/TCG host preemption of the vCPU
inflates that metric — a busy host (other VMs, IDE renderers, parallel
builds) makes the guest look saturated, so automated model loads are
refused and load-sensitive tests time out.  This is environmental, not a
kernel regression: rerun on a quieter host.  Check for leaked QEMU
processes from interrupted runs (`ps aux | grep qemu-system`) — stale
TCG instances spin at 100%+ per vCPU and are the most common cause.

Note the error code is overloaded: the admission deferral surfaces to
CLI callers as `memory-budget-exceeded` even though memory is fine.

### Symptom: GUI mouse works but cursor appears stuck in the corner

On macOS/Cocoa QEMU runs, this is commonly a host-cursor overlay issue rather than a guest-input failure.

- If QEMU uses `show-cursor=on`, macOS can draw the host pointer over the guest display and make the in-guest cursor look frozen.
- Keep interactive GUI launch paths on `show-cursor=off` so only the guest cursor is visible.
- If needed, verify guest input separately with `input status`; moving counters/coords with a visually "stuck" cursor points to display overlay, not virtio-input.

### Symptom: RK3588 board shows a black screen when the monitor is plugged in after boot

The native HDMI bring-up reads EDID and locks the PHY once at boot; a
monitor attached later needs the link re-run. The HPD hotplug poller
(`src/drivers/hdmi_hotplug_rk3588.rs`) handles this automatically on the
native display images: it watches the HPD level at 5 Hz and re-runs the
EDID-driven modeset on attach (watch for `hdmi hotplug: monitor attached,
re-probing` on serial). Notes:

- Poller is ON by default except on the `board-local-llm` appliance image,
  where the full modeset is crash-gated — opt in with `vga hotplug on`.
- `vga reprobe` forces the same re-probe manually; `vga hotplug status`
  shows the HPD level and the committed mode.
- If the plugged monitor's native mode differs from the committed one and
  the live VOP2 re-modeset doesn't latch (known RK3588 two-pass limitation),
  the link is restored to the previous mode and the panel scales — the
  console log says "did NOT latch ... restoring previous link". A reboot
  with the monitor attached brings up the native mode.
- Flap protection (2026-10-28): detach needs ~2 s of stable-low HPD (a
  reprobe's own PHY reset blacks out TMDS and many sinks drop HPD while the
  clock is gone — short debounce made the poller chase its own tail, showing
  up as periodic console/GUI stutters), and attach-driven reprobes are
  rate-limited to one per 10 s. `vga reprobe` is always immediate.

### Symptom: Audit-ready says one stage failed

Read `state/audit/audit-report.md` — the failure section lists the
exact stage and stderr/stdout for triage.  Fix → rerun `make audit-ready`.

---

## 14. Reference

### 14.1 Common file paths (in the encrypted FS)

| Path | Contents |
|---|---|
| `/etc/agentic/llm.conf` | Local LLM config |
| `/etc/agentic/llm-remote.conf` | Remote LLM credentials + endpoint |
| `/etc/agentic/llm-models.conf` | Model registry |
| `/etc/agentic/agent.conf` | Agent autonomy/budget |
| `/etc/agentic/server-pins.conf` | Outbound TLS pin file |
| `/etc/agentic/hipaa-mode-override` | Dev-only HIPAA bypass |
| `/etc/agentic/llm-autoboot` | Retired 2026-09-21: model blob at board LBA autoboots |
| `/etc/zt_cert_scopes.bin` | Zero-trust scope rules |
| `/var/log/audit.chain` | Hash-chained audit trail (`.prev` after rotation) |
| `/var/log/agent-actions.log` | Per-agent action log |
| `/var/log/interaction.log` | Interaction log (`log io`) |
| `/etc/agentic/loop.conf` | Agent loop mode and limits |
| `/etc/agentic/startup.conf` | Startup app |
| `/etc/agentic/medical/medstream.conf` | Switches for received patient data |
| `/var/nxsmart/incoming/` | Where the SMART settings file is uploaded |
| `/var/nxmdm/incoming/` | Where a management profile is delivered |
| `/rec/`, `/rec/dicom/` | Recordings and captures; received DICOM images |

### 14.2 Make targets quick reference

| Target | Purpose |
|---|---|
| `make build` | Build the kernel ELF |
| `make run` | Boot in QEMU |
| `make run-llm` | Boot with local LLM |
| `make run-llm-azure` | Boot with Azure OpenAI (raw) |
| `make audit-run-llm-azure ACCOUNT=…` | **Audit-ready** Azure boot |
| `make verify-llm-azure-pin ACCOUNT=…` | Refresh Azure cert pin only |
| `make provision SERIAL=… HOSTNAME=… CA_CERT=… CA_KEY=…` | Per-device identity |
| `make verify-production-readiness` | Project gate |
| `make audit-ready` | Internal audit toolkit |
| `make audit-property` | Just the property fuzz tests |
| `make audit-differential` | Just the X.509 cross-check |
| `cargo test-host` (`--target host-tuple`) | Host-target tests |
| `make help` | List documented targets |
| `make test-production-readiness` | Production gate w/ allow-blockers |

### 14.3 Make variables for `audit-run-llm-azure`

| Variable | Default | Effect |
|---|---|---|
| `ACCOUNT` | (required) | Azure OpenAI account name |
| `RESOURCE_GROUP` | (required for production mode) | Azure RG |
| `DEPLOYMENT` | `gpt-4o-mini` | Model deployment |
| `AUDIT_API_VERSION` | `2024-12-01-preview` | API version |
| `AUDIT_MODE` | `production` | `production` (strict gates) or `dev` (relaxed) |
| `AUDIT_BAA_SIGNED` | `0` | Set to `1` to attest BAA in production mode |

### 14.4 Audit-resource taxonomy (selected)

| Resource | Action | Emitted by |
|---|---|---|
| `https_peer_binding_mismatch` | CapabilityDeny | `https.rs` route dispatch |
| `grpc_peer_binding_mismatch` | CapabilityDeny | `grpc.rs` RPC dispatch |
| `ssh_peer_binding_mismatch_*` | CapabilityDeny | `sshd.rs` shell/exec/sftp |
| `rbac_step_up_required` | CapabilityDeny | RBAC step-up gate |
| `peer_pin_install` / `peer_pin_revoke` | ConfigChange | Admin FFI |
| `server_pin_install` / `server_pin_revoke` | ConfigChange | CLI / Admin FFI |
| `server_pin_strict_mode` | ConfigChange | Strict-mode toggle |
| `hipaa_baa_signed` | ConfigChange | `hipaa baa-sign` |
| `hipaa_mode` | ConfigChange | `hipaa mode-on` / `mode-off` |
| `shm_map_no_acl` / `shm_map_stale` / `shm_map_invalid` | CapabilityDeny | SHM capability gate |
| `tls13-outbound-attempt` | (logged, not audit) | `tls_client.rs` |
| `server-pin-match` / `server-pin-mismatch` / `server-pin-strict-unpinned` | (logged) | `tls_client.rs::process_server_certificate` |

### 14.5 Where to read more

- [docs/PRODUCTION_READINESS.md](docs/PRODUCTION_READINESS.md) — release-gate source of truth
- [docs/PRODUCTION_DEPLOY.md](docs/PRODUCTION_DEPLOY.md) — deployment runbook
- [docs/security/PRODUCTION_GATE_CHECKLIST.md](docs/security/PRODUCTION_GATE_CHECKLIST.md) — operator-action gate items
- [docs/security/AUDIT_TOOLING.md](docs/security/AUDIT_TOOLING.md) — internal audit detail
- [docs/security/THREAT_MODEL_REFRESH.md](docs/security/THREAT_MODEL_REFRESH.md) — threat model
- [docs/security/ZERO_TRUST_USAGE.md](docs/security/ZERO_TRUST_USAGE.md) — zero-trust scope policy
- [docs/aarch64-kvm.md](docs/aarch64-kvm.md) — KVM-accelerated dev host
- [docs/medical-protocols.md](docs/medical-protocols.md) — FHIR / HL7 / DICOM / IEEE 11073 codecs + listeners
- [docs/development/medical-listeners.md](docs/development/medical-listeners.md) — trying the medical listeners, and who may do what
- [docs/development/feature-usage.md](docs/development/feature-usage.md) — drivers, real-time tasks, speech, 3D views and scikit-learn, command by command
- [docs/medical-gui.md](docs/medical-gui.md) — monitoring / ultrasound / form screens: commands, simulator, safety checks, record export
- [docs/MGMT_CHANNELS.md](docs/MGMT_CHANNELS.md) — management channels overview
- [SECURITY.md](SECURITY.md) — vulnerability disclosure
- [README.md](README.md) — project status badge + scope

### 14.6 Getting help

- `help` at the console
- File issues at the project's GitHub
- For security-sensitive reports, follow [SECURITY.md](SECURITY.md)
- Audit reports → `state/audit/`; production-readiness reports → `state/reports/`

---

*This handbook is a living document; revise it as the kernel evolves.
The single source of truth for any specific subsystem is the code +
the focused doc it links to here.*

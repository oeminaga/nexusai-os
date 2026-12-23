# Interaction log

UCF control `LOG-007`. Added 2026-12-09. QEMU and host tested; not yet run on a board.

The interaction log answers one question in one place: **what did this device
exchange, with whom, when, how much, and how did it end?** It covers every
call to a language model and every exchange with the world outside the device.

It records **metadata only**. A row never holds a prompt, an answer, a
network payload or a file name, because any of those may carry patient
information. This is the same rule the audit chain follows ("hash, never
data").

`HANDBOOK.md` does not describe this log: its on-device index has no spare
room. This file is the operator reference.

## What gets a row

| Channel (`chan=`) | One row per | Direction |
|---|---|---|
| `llm-local` | local inference: console chat, plan, script synthesis, gate probe, Python `_llm.chat` | `local` |
| `llm-remote` | call to a remote model endpoint (`chat`, `stream`, `vision`) | `out` |
| `ssh`, `https`, `fhir`, `mllp`, `dicom`, `ieee11073`, `grpc`, `http`, `tcp` | TCP connection: an `open` row, then a `close` row with byte totals and duration | `in` or `out` |
| `dns`, `dhcp`, `ntp`, `quic`, `mdns`, `udp` | UDP exchange: `open` on the first datagram, `close` after 30 s of silence | `in` or `out` |
| `usb` | USB device that answered on a host port (`peer=vid:pid`) | `in` |
| `llm-step` | how a successful local call was produced: prompt tokens reused from a cached prefix (`tin`) against computed (`tout`), time spent generating (`ms`), accelerator state (`note`) | `local` |
| `llm-model` | a pack became the live model (`note=load`) or stopped being it (`note=unload`) | `local` |
| `console` | command accepted at the console or over SSH; `what` is the command word, or `chat` for a line that is not a command | `in` |
| `auth` | sign-in attempt, session and MFA events | `in` |
| `agent` | see "Agent rows" below | `local` |
| `agent-config`, `trust`, `clinical`, `driver`, `config` | a setting changed; `what` is the class of setting (`agentic/skills`, `zt_bundle`, `medical/settings`, `hipaa_mode`), never the value | `local` |
| `system` | wall clock set or refused; the previous boot ended in a reset | `local` |
| `hardware` | NPU memory-isolation fault | `local` |
| `app` | sandboxed app run started or ended | `local` |
| `log` | the log's own events: `boot`, `rows-lost` (`rx` = how many) | `local` |
| `webhook`, `export`, `fetch`, `usb-export`, `hw-bus` | outbound delivery, data export, fetch, USB export event, header-bus open | `out` |
| `safety-link`, `medstream` | safety MCU link events, medical stream channel events | `in` |
| `sftp` | SFTP data read, write or delete (the audit row's resource class, never a file name) | `in` |
| `fhir-read`, `dicom-worklist`, `dicom-retrieve` | kept patient data read by a remote FHIR client; a Modality Worklist query answered; stored images sent by C-GET (`what` = the resource class, with a count) | `out` |
| `redundancy` | redundancy group events: leader change, fence, a peer lost or back (feature `redundancy-group`) | `local` |
| `detect` | real-time detection switched on or off, and one session row with its counts | `local` |
| `net-deny`, `dlp` | exchange refused by network policy or data-class policy | `out` |

A TCP or UDP channel is named from the service port (the device's port for an
inbound flow, the peer's port for an outbound one). An unknown port is `tcp`
or `udp`; the port is in the row either way.

### Agent rows

| `what` | `note` | Meaning |
|---|---|---|
| `agent-plan`, `agent-skill-run`, `dag-run` | `start` | a run of steps began; `tin` = number of steps |
| `<run>:<command word>` | `step` | one attempt at one step; `ms` = how long; `outcome` = `ok` or `fail` |
| `agent-plan`, `agent-skill-run`, `dag-run` | `ok<N>/fail<N>/skip<N>` | the run ended with these counts |
| `skill:<name>` | `run` | the skill or workflow being run, by its registry name |
| a tool name | `tool-not-allowed`, `tier-above-policy`, `egress-denied`, `needs-approval` | a policy refused the tool |
| an action label (`console-chat`, `agent-skill-run`, ...) | `journal` | the agent journal recorded this action; `outcome=fail` = it failed or was refused. The reason is in `agent journal`, not here |
| an action kind | `audit` | an action of the background agent cycle |

A step row names the first word of the command that ran. Arguments are never
written.

## Reading a row

```
io seq=6 utc=2026-12-09T17:45:18Z tq=rtc up=2227 dir=local chan=llm-local peer=- actor=operator what=primary:qwen2.5-1.5b.nxllm note=done rx=96 tx=812 tin=211 tout=24 ms=1840 outcome=ok sum=9bf0af58 v=2 boot=4 req=17 org=operator prev=b5f3b3ca58a3ec9c h=e9ab9f907226a46b
```

| Field | Meaning |
|---|---|
| `seq` | row number; keeps counting across reboots |
| `utc`, `tq` | calendar time and where it came from (`ntp`, `rtc`, `manual`, `unset`) |
| `up` | milliseconds since boot |
| `dir` | `in` = the world reached the device, `out` = the device reached out, `local` = stayed on the device |
| `peer` | the other side: `ip:port`, host name, USB `vid:pid`, or `-` |
| `actor` | `operator`, `agent` (a model-authored script or plan step), `kernel`, `system`, `user<N>` |
| `what` | model as `<slot>:<pack file>` or `<call kind>:<deployment>`; `tcp/<port>`; event or audit resource name |
| `note` | `open`, `close`, `no-connect`, `evicted`, `done`, `audit`, or an error label |
| `rx`, `tx` | bytes the device received and sent (for a model: answer and prompt size) |
| `tin`, `tout` | prompt tokens and generated tokens (local model) |
| `ms` | duration |
| `outcome` | `ok`, `fail`, `denied`, or `info` (an `open` row) |
| `sum` | CRC32 of the payload or event detail. For a model row it equals the `data_hash` of the matching `llm_inference` / `DATA_EXPORT` audit row |
| `v` | row format. 2 added `v`, `boot`, `req`, `org`; rows without `v` are format 1 and still verify |
| `boot` | boot number: counts the boots this file has seen. With `seq` and `up` it orders rows written before the clock was set |
| `req` | request number. Every row that one typed line caused carries the same number: the console row, the model call, each plan step. 0 = no request (network flows, background work) |
| `org` | on whose behalf: `operator` (a typed line), `agent` (model-authored work), `kernel` |
| `prev`, `h` | line chain: `h` covers this line, `prev` is the `h` of the line before |

## Commands

| Command | Does |
|---|---|
| `log io` | last 20 rows |
| `log io 100 chan=llm-local` | last 100 rows of one channel |
| `log io dir=out outcome=fail` | filters combine; `chan`, `dir`, `outcome`, `actor` match exactly, `peer`, `what`, `note` match as a substring |
| `log io req=17` | one whole turn: every row with that request number. `boot=` and `org=` filter the same way |
| `log io stats` | rows recorded, written, waiting, lost (`dropped`, `contended`), failed writes, live flows, file size, boot and last request number; a second line shows the stores |
| `log io verify` | checks the line chain of the current and the rotated file |

`log io` looks at the last 128 KiB of the current file. Older rows are in
`/var/log/interaction.log.1`.

## Integrity

- Each line carries the hash of the line before it. `log io verify` reports
  the first line that was changed, removed, inserted or reordered.
- The line hash of every model row, and of the last row of a file when it
  rotates, is also written to the audit chain (`INTERACTION` rows,
  `io/llm-local`, `io/llm-remote`, `io/rotate`). A cut-off tail is therefore
  detectable for model rows; for other rows it is not.

## Limits

- **Detection, not prevention.** `/var/log` is writable under the default
  file access rules, like the other logs. An edit is found by `log io verify`.
- **Reboot.** Images built with the default per-boot filesystem key lose the
  file at every reboot, like the other files on the volume. Images with a
  provisioned key keep it and continue the chain.
- **Retention.** About 512 KiB in two files (roughly 2 500 rows). Nothing is
  shipped off the device.
- **Not counted:** ICMP ping, the replies of the boot-time DHCP exchange,
  Wi-Fi and cellular modem control traffic.
- **USB:** host-port enumeration only. Device-mode sharing appears as
  `usb-export` rows.
- **Console rows** carry the command word and a checksum of the line, not
  the line. Console and SSH are not told apart.
- **Loss under load.** The queue holds 128 rows. If it overflows before the
  main loop drains it, the oldest rows are lost, counted in `dropped`, and
  the next write adds a `rows-lost` row saying how many.
- **Planner and coder slot loads** have no `llm-model` row; only the live
  model's load and unload do.

## When the file cannot be written

The second line of `log io stats` names the stores:
`file=ok|FAILING outages=N held-bytes=N backup=<state> collector=<state>`.
The backup region and the collector are described below.

When a write fails:

1. One line on the console: `interaction log: cannot write the log file`.
2. Rows stay in memory in chain order (up to 64 KiB) and are written first
   when the file works again. Nothing is lost in a short outage.
3. While the outage lasts, each new row is also printed on the console.
4. Past 64 KiB the queue is no longer drained. It overflows, and the
   overflow is reported by a `rows-lost` row once the file is back.
5. One line on the console when writing works again.

The device keeps running throughout; no request is refused because of the
log. `make test-interaction-backup` drives this path in QEMU with a
test-only fault (`fault inject io-log-file-fail`, never in a shipped image).

## Backup region

A second copy of every row in a raw 8 MiB ring on the boot medium, outside
the filesystem. It survives what the file does not: a failed file write, a
filesystem re-keyed at boot (the default per-boot key), a format.

| `backup=` | Meaning |
|---|---|
| `not-built` | this image was built without the feature `io-log-backup` (the default) |
| `not-reserved` | the feature is built, but the medium has no region the kernel may write |
| `ok` | rows are being copied |
| `FAILING` | the last write to the region failed (one console line per outage) |

- **Where.** On the Orange Pi 5B: the last 8 MiB of the KV raw region, just
  below the filesystem. The kernel uses it only when the image build
  reserved that region, which is what proves no model pack lies there. The
  last KV slot was shortened from 68 to 60 MiB to make room.
- **At boot.** Rows the region holds and the file does not are written back
  to the file, in order, before the boot adds its own
  (`interaction log: N row(s) restored from the backup region`). At most the
  newest 192 KiB are restored.
- **Checking.** `log io verify` prints a third line, `backup region
  lines=N chain OK`. A ring that has wrapped starts mid-chain. A sector torn
  by a power cut shows as one missing-row fault.
- **Not encrypted, not authenticated.** Like the KV region. Rows are
  metadata only; the line chain finds an edit. Anyone who can read the card
  can read the rows.
- **A reflash clears it.** The image build writes the KV seed over the whole
  region. `make export-kv-region` zeroes the ring in the seed it writes, so
  one board's rows never travel into another image.
- **Not refilled.** If the region itself failed for a while, the rows it
  missed are not copied into it later.

**Board status:** default-off and in no board image. No board has run it.
Gate: `docs/evidence/board/2026-12-09-io-log-backup-g1.md`.

## Text capture, collector, retention (level 3)

Owner decisions of 2026-12-09: text capture is allowed on every channel, the
vendor sets the retention, the text goes to a collector on vendor-designated
storage, and a device with no working store keeps serving requests.

**Settings.** `log io config` shows them; `log io config level 1|3`,
`channels all|model,console,agent`, `retention <days>` (0 = no age limit,
at most 3650), each followed by `--by <admin> <password> <code>`, change
them. A change needs an Admin sign-in and is refused for an agent-origin
line; every change is an audited `io-log/config` row under the Admin and is saved in `/etc/agentic/iolog.conf`. The vendor's
defaults are baked with `NEXUSAI_IO_LOG_LEVEL`, `NEXUSAI_IO_LOG_CHANNELS` and
`NEXUSAI_IO_LOG_RETENTION_DAYS`. Level 1 (metadata only) is the default.

**What level 3 captures.** Model prompts and answers (local and remote), the
console or SSH line (never a secret-bearing one such as `wifi configure`, a
`--by` sign-in or an `llm remote` key),
the command of each agent plan step and the agent journal's reason text.

**Sealed on the device.** Each text record is encrypted before it is queued,
with HPKE (RFC 9180 base mode: ML-KEM-768, HKDF-SHA256, AES-128-GCM) to the
vendor's public key, baked with `NEXUSAI_IO_LOG_SEAL_PUBKEY` (the build
prints its sha256). The device holds no key that opens it; without a baked
key level 3 captures nothing (`text=off(no-sealing-key-in-this-build)`).
Text records go only to a raw region (the collector, else the backup ring);
they never reach `/var/log/interaction.log` or `log io`. Each text part's
header is its associated data, so a part cannot be moved to another record.

**The collector.** A second ring of the backup-region layout on storage the
vendor designates: the boot medium, an eMMC or an NVMe SSD. The kernel
probes every device it has a driver for and looks for a collector marker:

- on an eMMC or SSD at LBA 2048 (`NEXUSAI_IO_COLLECTOR_DEV_LBA` changes it),
- on the boot medium only where the build names an LBA
  (`NEXUSAI_IO_COLLECTOR_LBA`).

The vendor writes the marker with
`tools/iolog_tool.py mark <image-or-device> <lba> <sectors> --pub <key.pub>`
(or `--no-key` for a build without a sealing key). The marker carries a key
id (first 16 bytes of sha256 of the sealing public key); a device marked for
another key is refused as `foreign-key`. The id stops an accidental foreign
disk, not a deliberate one (planting a marker needs physical access). An
unmarked device is never written, and nothing is written past the region the
marker names or past the end of the device.

When several devices are marked, the first in `NEXUSAI_IO_COLLECTOR_ORDER`
(default `nvme,emmc,boot`) is active and the others stand by. When the
active one refuses three batches in a row it is given up for the boot: the
next marked device takes over, what the failed one still owed is written
there first, the console says `collector on nvme gave up; now on emmc`, and
a `collector-switch` row (`what=nvme-to-emmc`) records it. With no marked
device left, the flag and temporary log below take over.

`log io collector` lists every device with its verdict (`absent`,
`unreadable`, `unmarked`, `foreign-key`, `region-past-end`, `marked`),
`ACTIVE` / `GIVEN-UP`, and the number of switches.

Hardware state (2026-12-09): eMMC and NVMe are QEMU-tested
(`make test-interaction-collector`: an emulated NVMe and an eMMC on PCI
SDHCI). On the boards: the RK3588 eMMC path is the driver's PIO path at
identification clock, board-unverified; NVMe needs the RK3588 PCIe host
driver, which does not exist yet, so on the 5 Plus / Ultra / AI Station an
SSD reads as `absent` until it does. The 5B has no M.2 M-key slot: its eMMC
is its second device. USB disks plugged into the board are not supported (no
USB mass-storage host driver).

**Retention.** Once a minute the oldest raw-region sectors written longer ago
than the limit are erased (bounded work per pass). A sector written before
the clock was set is only lost to the ring wrapping. The log file keeps its
own 512 KiB rotation.

**No store works.** When the file and every raw region refuse a batch, the
console prints `interaction log: FLAGGED`, `log io stats` shows
`flag=RAISED`, requests are still served, and the rows wait in memory
(64 KiB) and on the console. A raw region that refuses writes keeps up to
128 KiB of backlog and writes it again when it recovers. When a store takes
rows again the flag clears and a `store-flag-cleared` row records how long.

**Reading it (vendor side).** `tools/iolog_tool.py keygen <dir>` makes the
key pair (keep `iolog-seal.pem` off the device); `rows <image> <lba>` prints
the rows; `read <image> <lba> --key <pem>` also opens the text records.

Level 3 puts content, possibly PHI, in the key holder's hands: settle the
business-associate question before switching it on in a deployment.

## Adding a new external surface

Call `interaction_svc::event` (or `emit` with a full record) and pass
identifiers and counts only. A new `AuditAction` must be classified in
`interaction_log::audit_mirror`.

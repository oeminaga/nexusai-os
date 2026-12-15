# Redundancy group: several devices, one owner of the outputs

> **Status (2026-12-09): QEMU-tested only. No board has run a group.**
> Feature `redundancy-group`, default-off, in no board bundle. The GPIO
> backend for vendor lines compiles for the RK3588 but has never driven a
> wire. Do not ship a product on it before the board gate (two boards, a
> cross cable, the vendor's lines) has been run and archived.

A redundancy group is two or more NexusAI devices on one Ethernet that agree
on ONE leader. Only the leader owns the group's **outputs**: a service IPv4
address, the medical listeners, and the display state. If the leader hangs,
crashes or loses its network, another member takes the outputs over.

What it is not: no lockstep, no memory mirroring, no replicated files or
model state, no voting on model output. Members keep their own disks,
sessions and models. A takeover restarts the work on the new leader; it does
not continue it.

## What you can claim

Say **"tolerates one fault of the classes listed for this layout"**, and
list them from the report below. Never write "fault-free" or "fail-safe".
Identical software on every member fails together on a repeatable bug, for
any number of members; no layout changes that.

## The declaration

The group is described in one JSON file, checked and packed by
`tools/nxgroup.py`, and baked into the image at build time:

```bash
python3 tools/nxgroup.py check  redundancy.json    # exit 1 with a GRnn code
python3 tools/nxgroup.py report redundancy.json    # what this layout tolerates
make flash REDUNDANCY=redundancy.json              # any image target takes it
```

The image signature covers the declaration (verified boot), so the kernel
looks for no second signature. Every member runs the SAME image; a device
finds its own entry by its IPv4 address. A device whose address is not in
the list runs alone and owns no group output.

```json
{
  "format": "nxgroup/1",
  "group": "ward-3",
  "members": [
    {"id": 1, "kind": "board", "domain": "board-a", "address": "10.0.0.11",
     "cert_sha256": "<64 hex>"},
    {"id": 2, "kind": "board", "domain": "board-b", "address": "10.0.0.12",
     "cert_sha256": "<64 hex>"},
    {"id": 3, "kind": "board", "domain": "board-c", "address": "10.0.0.13",
     "cert_sha256": "<64 hex>"}
  ],
  "witness": "none",
  "outputs": {"service_address": "10.0.0.10",
              "listeners": ["fhir", "dicom"], "display": true},
  "peer_hw": {"storage": "separate"},
  "timing": {"heartbeat_ms": 100, "lease_ms": 1000,
             "elect_min_ms": 1500, "elect_max_ms": 3000},
  "required_tolerance": ["member-crash", "board-fault"]
}
```

| Field | Meaning |
|---|---|
| `members` | 2 to 7 entries. `id` 1..255, unique. `domain` names what fails together: members with the same `domain` share board, card or supply. `address` is the member's own IPv4 address. `address2` is accepted and packed but **not used yet** (no second heartbeat path in this release). `cert_sha256` is recorded for the planned TLS identity check; this release authenticates members by the group key (below), not by certificate. |
| `witness` | `none`, `vendor-arbiter` or `member:<id>`. `safety-mcu` is reserved and refused (GR07). |
| `outputs.service_address` | The address clients use. Only the leader answers on it. |
| `outputs.listeners` | Any of `fhir` (8443), `mllp` (2575), `dicom` (11112), `11073` (11073). A member that is not the leader accepts no new connection on these ports. |
| `outputs.display` | The display belongs to the leader (see "Screen"). |
| `peer_hw` | Vendor lines between two boards (next section) and `storage`: `separate`, or `shared` (refused without a fence line, GR08). |
| `timing` | Heartbeat period, leader lease, election timeout range. 3 x heartbeat <= lease < elect_min <= elect_max (GR09). |
| `required_tolerance` | Host tool only: the build is refused (GR11) when the layout's report does not give what you list here: `member-crash`, `board-fault`. |

Refusal codes: GR01 magic, GR02 version, GR03 truncated, GR04 member count,
GR05 duplicate id, GR06 this device is not a member, GR07 witness not
supported, GR08 shared storage without fence, GR09 timing, GR10 same-board
slices (not in this release), GR11 required tolerance not met, GR12 a
malformed field (unknown tolerance class, group name over 16 characters,
`cert_sha256` not 64 hex digits, a line outside bank 0..4 / pin 0..31).

## What each layout tolerates

`nxgroup.py report` prints it; these are the common cases.

| Layout | Member hang or crash | Board, card or power fault | Repeatable software bug |
|---|---|---|---|
| 3 boards, 3 domains, no witness | survived, automatic | survived | NOT survived |
| 2 boards + vendor arbiter | survived, automatic | survived (if the arbiter shares no board or supply with either) | NOT survived |
| 2 boards + `member:<id>` witness on a third device | survived, automatic | survived | NOT survived |
| 2 boards, no witness | **operator takeover only** | operator takeover only | NOT survived |
| Several members in one domain | survived, automatic | NOT survived (they fail together) | NOT survived |

With two members and no witness the group never takes over by itself; that
rule is not configurable. The standby says `manual takeover only` and the
operator runs `group takeover` at its local console.

## Dual hardware: the vendor's lines

A vendor that builds two boards into one product can wire lines between
them and name them in `peer_hw`. Every line is optional.

```json
"peer_hw": {
  "fence":    {"bus": 3, "pin": 12, "active": "low"},
  "alive":    {"bus": 3, "pin": 13, "active": "high"},
  "select":   {"bus": 3, "pin": 14, "active": "high"},
  "power_ok": {"bus": 3, "pin": 15, "active": "high"},
  "storage": "separate"
}
```

`bus` is the RK3588 GPIO bank (0..4), `pin` the line in the bank (0..31).

| Line | Direction on each board | What the kernel does |
|---|---|---|
| `fence` | output, to the OTHER board's reset | A new leader pulses it (50 ms) before it takes the outputs from a silent peer. The pulse counts only when the `alive` line went quiet meanwhile; without an `alive` line a fence is never confirmed and the new leader waits out the old lease instead. |
| `alive` | input, from the other board's heartbeat pin | A second sign of life that does not use Ethernet. Ethernet silent with `alive` up is shown as `link lost, peer alive` and starts no election by itself. |
| `select` | output, to the display or relay switch | The leader asserts it and reads the pad back; a claim whose pad does not follow fails and the member steps down. Released when the leader lets go. |
| `power_ok` | input | Reported in `group status`. |

The lines act only in a two-member group (they are wired to one other
board). The pins come from the declaration only, never from an operator,
so the header-bus policy (`bus enable`) does not govern them: do not
declare a pin an operator also enables as a header bus.

A **vendor arbiter** (`"witness": "vendor-arbiter"`) is the vendor's own
switch-over hardware. It names the board it wants as leader and counts as
one extra vote, so two boards can still form a majority. On the RK3588 GPIO
backend no first-release board exposes a separate verdict line, so the
arbiter vote is not counted there yet: automatic takeover stays suspended
(the safe side) until a verdict line is defined.

## Setting a group up

On every member, at the local console, signed in as an Admin:

```text
group key <64 hex digits> --by <admin> <password> <code>
net config static 10.0.0.11/24
group status
```

The group key is the same on every member. It authenticates every frame
(HMAC per member pair, replay window per sender) on UDP port 7411. It is
stored kernel-only (`/etc/agentic/group/key.bin`): no console, SFTP or
Python read reaches it, and the console history never keeps a `group`
line that carries it. Frames are authenticated, not encrypted: the group
log carries roles and terms only, never patient data.

Each member draws a random session number every time it starts, and every
frame names both the sender's and the receiver's session. A frame recorded
before a member restarted is refused after it (`stale` in the `group
status` frame counters), so an old heartbeat or vote cannot be replayed
into a new session. The first frame each way after a restart is refused
once while the members learn each other's new session number.

## Console

| Verb | What it does |
|---|---|
| `group status` | Role, term, leader, each member (heard / LOST / link lost, peer alive), peer hardware, log, whether this member owns the outputs, the screen notice, refused connections, recent events. |
| `group log` | The group's agreed log (role changes). |
| `group step-down --by <admin> ...` | The leader lets go now; another member takes over. |
| `group takeover --by <admin> ...` | Take the outputs on this member. Refused while a leader is still heard. The only path with two members and no witness. **The operator vouches that the old leader is really down**: a leader that was only stalled (not crashed) and resumes, or one cut off by the network, can still hold its outputs, and then two devices own them. Power the old leader off or confirm it is dead before taking over. |
| `group key <hex> --by <admin> ...` | Set the group key; the member rejoins with it. |

Every mutating verb needs an Admin sign-in on the local console and is
refused for agent origin. Every change of owner, fence, refusal and key
change is an audit row (`REDUNDANCY` = 39, resource `group/<event>`).

## Screen

The taskbar shows a chip while the group is not healthy:

- `STANDBY - ANOTHER MEMBER HAS THE OUTPUTS` on a member that is not the leader;
- `REDUNDANCY DEGRADED - A MEMBER IS DOWN` on the leader while a member is lost;
- `NOT IN THE GROUP - OUTPUTS OFF` on a device that could not join.

Full-screen windows (monitor screens) do not show the chip in this release;
`group status` always does.

## How it behaves

- Raft-style terms with pre-vote. A leader holds a lease counted from when
  it SENT the heartbeat a majority answered; it lets go by itself when the
  lease runs out, before any other member may claim. A new leader claims
  only after the old lease plus 25 % (or at once after a confirmed fence).
- A member that cannot store its vote or read its stored state does not
  vote (and says so) rather than risk two leaders in one term.
- The service address moves by a gratuitous ARP from the new owner. Clients
  reconnect; open connections are not carried over. A member that lets
  the outputs go resets (RST) every session on a group listener port or
  the service address that it opened while owning, so it never keeps
  serving clients next to the new owner; any segment that still reaches
  such a session is answered with a RST. `group status` counts them
  (`connections reset on release`). A client cut off from the old owner
  never sees that RST and finds out when its own timeout fires.

QEMU measurements (TCG, three instances on one Mac; not board figures):
first leader 1-4 s after the key; a hung leader replaced in 5.6-16 s
without fence lines (it waits out the lease; split votes under load add
election rounds), 2.8-3.4 s with a confirmed fence; an isolated leader
lets go in 1.2 s.  The design target of 5 s is met in QEMU only with a
fence line.

## Tests

```bash
cargo test -p nxgroup                          # election, log, wire, declaration
cargo test --test group_store_tests            # stored state, member by address, emulator lines
make test-group-single                         # one device: no key, refusals
make test-group                                # three members on a hub: hang, partition, service address, listeners
make test-group-dual                           # two boards + vendor arbiter emulator; then no witness
```

`make test-group-dual` uses the QEMU bench feature `group-peer-qemu`: the
lines run as ASCII messages on the second UART to
`tools/group_witness_emu.py`. It is refused with `soc-rk3588`.

## Not in this release

- Same-board slices (two instances on one board): GR10, separate design.
- The safety MCU as witness: separate design.
- A second heartbeat path (`address2`).
- Certificate identity of members (`cert_sha256`).
- Vendor `PeerHw` backends as signed loadable drivers.
- Board verification.

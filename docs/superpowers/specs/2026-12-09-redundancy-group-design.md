# Redundancy group: N parallel OS instances, with a dual-hardware profile

Date: 2026-12-09. Status: APPROVED by the owner 2026-12-09, who delegated
the open decisions (section "Decisions made on the owner's behalf").
Nothing here is built.
Research behind it: `reports/Dual OS fault tolerance design.md`.

## Intent

A device in a critical environment keeps its declared functions running when
one OS instance fails. The developer declares a group of N instances
("members"). A member is either a separate board or a slice of one board
(cores plus a RAM range). Members talk over Ethernet. A vendor who ships a
dual-hardware product (two boards in one enclosure, with or without its own
switch-over hardware) gets a ready profile for it and writes no kernel code.

## Goals

- One declaration file describes the group; the image build bakes it.
- A host tool prints what the declared layout tolerates, per fault class.
- Members agree on one leader. Only the leader owns the outputs.
- A member that loses the group stops owning outputs by itself.
- Group-level records (role changes, configuration) are replicated and agreed.
- N = 2 works as a first-class profile, with a tie-breaker.
- Vendor switch-over hardware is described as data and driven by the kernel.
- Everything is testable in QEMU with several instances before any board.

## Non-goals

- No lockstep, no memory mirroring, no whole-machine checkpointing.
- No voting on model output (CPU and NPU paths already differ numerically).
- No replication of files, sessions, KV caches or model state.
- No dynamic membership: the member list is fixed in the signed declaration.
- No change to software safety classes. The safety MCU stays the alarm
  authority. Redundancy here is an availability feature.

## Anti-goals

- Two members owning the outputs at once (split brain), or two audit chains
  both claiming to be the group's record.
- A degraded group that looks healthy on the console or screen.
- The words "fault-free" or "fail-safe" in any document or UI. The claim is
  "tolerates one fault of the classes listed for this layout".
- A layout whose tolerance the developer cannot see before flashing.

## Constraints

- Identical software fails together on a repeatable bug, for any N.
- Members on one board share power, clock, RAM chips, boot card and SoC.
  They are ONE failure domain for hardware faults.
- The 5B (RK3588S) has one Ethernet port and one HDMI output.
- EFS2 and the audit chain assume one writer per volume.
- An 8 GB board cannot hold two full model sets.
- `nxsafe-link` tables are append-only wire protocol.

## Approaches considered

| | Approach | Trade-off |
|---|---|---|
| A | Fast supervised restart of one instance | Smallest. No hardware, card or power tolerance. Gap = boot + model load. |
| B | All members do the same work and vote on results | Needs bit-identical results. Not possible for inference; heavy for everything else. |
| C | **Leader plus standbys, replicated group log, majority decides (chosen)** | Standard pattern. Takeover drops sessions. Needs a third vote when N = 2. |
| D | Slices on one board only | Good separation by criticality, almost no redundancy value. Kept as a later member kind inside C. |

C is chosen (delegated decision). A remains the recovery path inside each
member.

## Decisions made on the owner's behalf (2026-12-09)

- Leader plus standbys; no voting on results.
- The safety MCU is NOT a witness in the first release. `nxsafe-link` is
  Class C wire protocol and its table is append-only; changing it for an
  availability feature is not worth the re-verification. First-release
  witnesses: `vendor-arbiter` (lines), `member:<id>` (a third instance),
  or `none`. `safety-mcu` stays reserved in the file format and is refused
  by the checker until a later design adds it.
- Functions the leader keeps alive: display, medical listeners, console and
  SSH, group log. Local model answers are best effort after a takeover.
- Design target for the takeover gap: 5 s from fault to outputs owned by
  the new leader. This is a target to measure against in QEMU and on
  boards, not a measured or promised figure.

## Design

### Terms

- **Member**: one running OS instance with its own volume and audit chain.
- **Failure domain**: a label. Members with the same label share hardware.
- **Leader**: the one member that owns the outputs.
- **Witness**: a third vote that owns no outputs (used when N = 2).

### Declaration

One file, `redundancy.json` (`nxgroup/1`), signed with the device's
ConfigVerify key (NXSC, same as other signed configuration) and baked at
image build. It holds:

- group id and the fixed member list: id, kind (`board` | `slice`), failure
  domain, address, certificate fingerprint from the trust bundle;
- links: one or two Ethernet paths per member pair;
- witness: `none` | `safety-mcu` | `vendor-arbiter` | `member:<id>`;
- outputs the leader owns: service address, listeners, display;
- peer hardware (next section);
- timings: heartbeat period, lease length, takeover delay.

Host tool `tools/nxgroup.py check` validates it and prints a tolerance
report, for example: "survives: one member hang or crash. Does NOT survive:
board power loss (all members share domain `board-a`)". The build refuses a
layout whose report contradicts its declared `required_tolerance`.

### Dual-hardware profile (N = 2)

Two members cannot form a majority alone. The profile therefore names a
witness, in this order of preference:

1. `vendor-arbiter`: the vendor's own switch-over hardware decides.
2. `safety-mcu`: the existing safety MCU casts the third vote.
3. `none`: no automatic takeover. The standby takes over only on an
   operator command at the local console, and says so on screen.

Vendor hardware is declared as data, each item optional:

| Item | What the kernel does with it |
|---|---|
| Peer reset or power line | Fences the old leader before a takeover completes |
| Peer-alive line | A second heartbeat path that does not depend on Ethernet |
| Second Ethernet path or cross cable | Heartbeat and log on both; one loss is a warning, not a takeover |
| Output select line (display or relay switch) | Leader asserts it; released on step-down |
| Power-good inputs | Reported in status; a member on failing power steps down early |
| Storage layout (`separate` or `shared`) | `shared` is refused unless a fence line is declared |

Inside the kernel this is one small interface (`PeerHw`: `fence_peer`,
`peer_alive`, `claim_outputs`, `release_outputs`, `power_ok`) with two
backends at first: GPIO lines named in the declaration (through the
`hw_bus` policy), and the safety MCU. A vendor backend delivered as a signed
loadable driver is a later step.

With no fence line and no witness, automatic takeover stays off. That rule
is not configurable.

### Protocol

A new pure crate `crates/nxgroup` (`no_std`, no alloc, no unsafe, sans-IO,
clock passed in; same style as `nxsafe-link`) holds the state machine:
terms, votes, leader lease, log index, member health. Kernel glue is a
pump-driven service.

- Heartbeat: small authenticated datagrams on every declared path.
- Log replication and votes: TLS 1.3 with mutual authentication; member
  identity comes from the trust bundle. An unknown certificate is ignored.
- Election: Raft-style terms; a leader needs a majority (witness included).
- Lease: a leader that cannot reach a majority within the lease releases
  the outputs by itself, before any other member may claim them.

### What is replicated

Only the group log: role changes, fencing actions, configuration changes
marked group-wide, and the head hash of each member's audit chain at each
term change (so a fork is detectable later). Each member keeps its own EFS2
volume and its own audit chain. New audit action `REDUNDANCY` = 39; it must
be classified in `interaction_log::audit_mirror`.

### What the leader owns

Service address (announced on takeover), the medical listeners, the display
(through the output select line when declared), and operator-facing state
"this member is active". Standbys keep their models loaded when RAM allows;
otherwise the first request after takeover pays the load.

Takeover drops open network sessions. Clients reconnect.

### Slices on one board

A later member kind. It needs a monitor at EL2 (free today: the kernel
drops from EL2 to EL1 in `boot.S`) and a virtual Ethernet link carrying the
same protocol. It gets its own design document. Its members always share a
failure domain, and Ethernet, SD and USB have no IOMMU on this chip, so a
faulty driver can still cross the boundary.

### Console and screen

`group status|members|log`, `group step-down`, `group takeover --by ...`
(Admin sign-in, local console; the only manual path). Agent origin is
refused for every mutating verb. A degraded group shows a persistent
notice.

### Failure handling

| Event | Result |
|---|---|
| Standby lost | Leader continues; notice; audit row |
| Leader hangs or crashes | Lease expires; majority elects; old leader fenced if a line exists; takeover |
| Link lost, both alive (N = 2) | Witness decides; the member without the witness releases outputs |
| Witness lost | No change of leader; automatic takeover suspended; notice |
| Declaration signature bad or member list mismatch | Member starts alone, owns no group outputs, says why |

### Tests

- Host tests on `crates/nxgroup`: elections, lease expiry, partitions,
  stale terms, N = 2 with and without witness, never two leaders.
- `make test-group`: three QEMU instances on a socket network; kill, hang
  and partition each role; check one leader, takeover time, log agreement.
- `make test-group-dual`: two instances plus a witness emulator and emulated
  fence and select lines.
- Reported numbers: detection time, takeover time, records lost.

## Left to the builder

File format details, datagram layout, default timings (to be measured, not
guessed), the exact audit row fields, UCF control text.

## Open questions

- Hardware: can a hung RK3588 core or board be reset from outside without
  the vendor line; watchdog reset scope; DRAM ECC.
- Measured boot and model-load time on the 5B (sets the value of a standby).
- Whether the 5 s target is reachable; unknown until step 3 measures it.

## Build order (for the plan)

1. `crates/nxgroup` state machine and host tests.
2. Declaration file, `nxgroup.py check`, tolerance report, image bake.
3. Kernel service over Ethernet, three-instance QEMU gate.
4. Dual-hardware profile: `PeerHw`, GPIO backend, witness emulator gate.
5. Leader-owned outputs and takeover.
6. Slices on one board (separate design).
7. Safety MCU witness (separate design, not in the first release).

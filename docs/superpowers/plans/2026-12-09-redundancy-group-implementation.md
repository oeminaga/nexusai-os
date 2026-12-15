# Redundancy Group Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** N OS instances on Ethernet agree on one leader that owns the device's outputs, with a first-class two-board profile driven by vendor switch-over lines.

**Architecture:** A pure sans-IO crate `crates/nxgroup` holds the election, lease and group-log state machine and the wire codec. A host tool compiles the developer's `redundancy.json` into a signed binary declaration and prints what the layout tolerates. Kernel glue (`group_svc.rs`) pumps the state machine over the network stack and drives outputs and peer lines through a small `PeerHw` interface.

**Tech Stack:** Rust 1.95 `no_std` (crate: no alloc, no unsafe, no dependencies), Python 3 host tool, existing `signed_conf` (NXSC), `tls.rs`, `net.rs`, `tools/qemu_harness`.

**Spec:** `docs/superpowers/specs/2026-12-09-redundancy-group-design.md`

## Global Constraints

- First release covers spec build-order steps 1-5. Same-board slices and the safety-MCU witness are out; `nxsafe-link` is not touched.
- `crates/nxgroup`: `#![no_std]`, `#![forbid(unsafe_code)]`, no alloc, no dependencies, clock-free (every call takes `now_ms: u64`).
- Member list is fixed by the signed declaration. `MAX_MEMBERS = 7`.
- No automatic takeover when N = 2 with witness `none`, or when witness is `none` and no fence line is declared. Not configurable.
- Witness `safety-mcu` parses but is refused by the checker and the kernel (`GR07`).
- A leader that has not heard a majority within the lease releases outputs before any other member may claim them.
- Starting timings (to be measured, not promises): heartbeat 100 ms, lease 1000 ms, election timeout random in 1500..3000 ms, claim delay after winning = lease + 25 % unless the old leader is confirmed fenced. Takeover target 5 s.
- Ports (my call): heartbeat UDP 7411, group log TCP 7412 (TLS 1.3, mutual authentication, identities from the trust bundle).
- Audit action `Redundancy = 39`, name `REDUNDANCY`; classified in `interaction_log::audit_mirror`.
- Mutating `group` verbs: local console, Admin sign-in, agent origin refused. Every new verb goes in the console's known-command list.
- Never the words "fault-free" or "fail-safe" in output or docs.
- Cargo feature `redundancy-group`, default-off. Board-untested until a two-board bench exists; say so in docs.
- Lean loop (owner preference): one focused test per task, full suite and one review at the end.

## Review Focus

1. A leader that stalls and resumes (hang, long IRQ-off section): the first `Tick` after a gap longer than the lease must emit `ReleaseOutputs` before any other output. Test in Task 1.
2. One-way link (A hears B, B never hears A): must not produce two members owning outputs; A's lease expires because votes/acks do not return. Test in Task 1.
3. Two boards flashed with the same member id: a member that receives a heartbeat carrying its own id goes `Alone`, releases outputs and reports it. Test in Task 1.
4. Members carrying different declarations: frames with another declaration hash are dropped and counted, never voted on. Test in Task 3.
5. A flapping link: leadership changes are bounded (no more than one per election timeout); the sim asserts a ceiling over 60 simulated seconds. Test in Task 1.

---

## File Structure

| File | Responsibility |
|---|---|
| `crates/nxgroup/src/lib.rs` | exports, constants |
| `crates/nxgroup/src/core.rs` | `Group` state machine: election, lease, claim/release |
| `crates/nxgroup/src/log.rs` | fixed-capacity group log, commit by majority |
| `crates/nxgroup/src/wire.rs` | frame encode/decode, authentication tag via `Platform` |
| `crates/nxgroup/src/decl.rs` | `NXGR0001` binary declaration parser, refusal codes |
| `crates/nxgroup/tests/sim.rs` | N-member simulator with virtual clock and link matrix |
| `tools/nxgroup.py` | `check`, `pack`, tolerance report |
| `tests/fixtures/nxgroup/` | declarations shared by Rust and Python tests |
| `src/kernel/group_svc.rs` | glue: load, pump, sockets, audit, status |
| `src/kernel/group_peer_hw.rs` | `PeerHw` trait, GPIO backend, QEMU emulated backend |
| `src/kernel/group_cli.rs` | `group` console verbs |
| `tools/qemu_harness/scenarios/group.py`, `group_dual.py` | multi-instance gates |
| `tools/group_witness_emu.py` | host witness + emulated fence/select lines |
| `docs/development/redundancy-group.md` | developer and vendor guide |

---

### Task 1: Election and lease state machine

**Files:**
- Create: `crates/nxgroup/Cargo.toml`, `src/lib.rs`, `src/core.rs`, `tests/sim.rs`
- Modify: `Cargo.toml` (add the crate the same way `nxsafe-link` is added: optional dependency, dev-dependency, feature `redundancy-group = ["dep:nxgroup"]`)

**Interfaces — Produces:**

```rust
pub const MAX_MEMBERS: usize = 7;
#[derive(Clone, Copy, PartialEq, Eq)] pub struct MemberId(pub u8);
pub enum Role { Follower, Candidate, Leader, Witness, Alone }
pub enum WitnessKind { None, VendorArbiter, Member(MemberId) }
pub struct Timing { pub heartbeat_ms: u32, pub lease_ms: u32, pub elect_min_ms: u32, pub elect_max_ms: u32 }
pub struct Config { pub me: MemberId, pub members: [Option<MemberId>; MAX_MEMBERS],
                    pub witness: WitnessKind, pub has_fence: bool, pub timing: Timing,
                    pub decl_hash: [u8; 32] }
pub struct Persisted { pub term: u64, pub voted_for: Option<MemberId> }
pub enum Msg { Heartbeat { term: u64, commit: u64 }, VoteReq { term: u64, last_index: u64, last_term: u64 },
               VoteAck { term: u64, granted: bool }, Append { .. }, AppendAck { .. } } // Append* filled in Task 2
pub enum Input { Tick, Recv { from: MemberId, msg: Msg }, ArbiterSays { leader: MemberId },
                 FenceDone { member: MemberId, ok: bool }, StepDown, ManualTakeover }
pub enum Output { Send { to: MemberId, msg: Msg }, ClaimOutputs, ReleaseOutputs,
                  Fence { member: MemberId }, Persist(Persisted), Event(Event) }
pub enum Event { BecameLeader, LostLeadership, PeerLost(MemberId), PeerBack(MemberId),
                 DuplicateId, AutoTakeoverOff, WitnessLost }
pub struct OutBuf { /* fixed array of 32 Output */ }
impl Group {
    pub fn new(cfg: Config, persisted: Persisted, seed: u64, now_ms: u64) -> Self;
    pub fn step(&mut self, now_ms: u64, input: Input, out: &mut OutBuf);
    pub fn role(&self) -> Role;  pub fn term(&self) -> u64;
    pub fn leader(&self) -> Option<MemberId>;  pub fn owns_outputs(&self) -> bool;
    pub fn auto_takeover(&self) -> bool;
}
```

Rules the tests do not fully determine: `Persist` is emitted before any `VoteAck { granted: true }` or term change takes effect; `ManualTakeover` is the only way to lead when `auto_takeover()` is false and it still requires the old leader's lease to have expired by this member's clock or `FenceDone { ok: true }`.

- [ ] **Step 1: Write `tests/sim.rs`** — a `Sim { groups, now, link: [[bool; 7]; 7], queue }` that delivers `Output::Send` as `Input::Recv` when `link[from][to]`, and records `owns_outputs()` per member after every step. Tests:
  - `three_members_elect_one_leader`: within 5000 ms exactly one `Leader`, all agree on `leader()`.
  - `never_two_owners`: for seeds 0..200, random kills, partitions and heals over 60 s; assert at no instant two members have `owns_outputs()`.
  - `leader_crash_takeover_under_5s`: stop ticking the leader; another member owns outputs within 5000 ms.
  - `stalled_leader_releases_first` (Review Focus 1): skip the leader's ticks for 3000 ms, then one `Tick`; first output is `ReleaseOutputs`.
  - `one_way_link_single_owner` (Review Focus 2).
  - `duplicate_id_goes_alone` (Review Focus 3): expect `Event::DuplicateId`, role `Alone`.
  - `flapping_link_bounded_changes` (Review Focus 5): toggle one link every 300 ms for 60 s; `BecameLeader` events <= 40.
  - `two_members_no_witness_no_auto`: leader dies; survivor never owns outputs; `auto_takeover()` false; `ManualTakeover` after lease expiry makes it own them.
  - `two_members_arbiter_decides`: partition both; `ArbiterSays` picks one; the other releases.
- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxgroup` — expect compile failure.
- [ ] **Step 3: Implement `core.rs`** to the signatures above (Raft-style terms and votes; the lease is the leader's own "majority heard within `lease_ms`" check).
- [ ] **Step 4: Run** the same command — expect all pass. Then `cargo build -p nxgroup --target aarch64-unknown-none`.
- [ ] **Step 5: Commit** `nxgroup: election and lease state machine with simulator tests`.

### Task 2: Group log

**Files:** Create `crates/nxgroup/src/log.rs`; modify `core.rs`, `tests/sim.rs`.

**Interfaces — Produces:**

```rust
pub const LOG_CAP: usize = 64;          // ring of recent entries; older ones live in the kernel's file
pub const ENTRY_MAX: usize = 96;
pub enum EntryKind { RoleChange = 1, Fence = 2, Config = 3, AuditHead = 4 }
pub struct Entry { pub term: u64, pub index: u64, pub kind: EntryKind, pub len: u8, pub body: [u8; ENTRY_MAX] }
impl Group {
    pub fn propose(&mut self, now_ms: u64, kind: EntryKind, body: &[u8], out: &mut OutBuf) -> Result<u64, ProposeError>; // leader only
    pub fn commit_index(&self) -> u64;
    pub fn entry(&self, index: u64) -> Option<&Entry>;
}
pub enum ProposeError { NotLeader, TooLong, Full }
// new Output::Committed(u64) and Output::StoreEntry(Entry)
```

`Msg::Append { term, prev_index, prev_term, commit, entry: Option<Entry> }` and `Msg::AppendAck { term, index, ok }`; one entry per message.

- [ ] **Step 1: Tests** in `sim.rs`: `committed_entries_agree` (all members hold identical entries up to the minimum commit index, seeds 0..100 with partitions); `minority_leader_cannot_commit`; `new_leader_writes_role_change_with_audit_heads` (after any election the first committed entry is `RoleChange`).
- [ ] **Step 2: Run, expect fail.** **Step 3: Implement.** **Step 4: Run, expect pass.**
- [ ] **Step 5: Commit** `nxgroup: replicated group log`.

### Task 3: Wire codec

**Files:** Create `crates/nxgroup/src/wire.rs`, `fuzz/fuzz_targets/nxgroup_frame.rs`; modify `fuzz/Cargo.toml`.

**Interfaces — Produces:**

```rust
pub trait Platform { fn hmac_sha256(&self, key: &[u8; 32], data: &[u8], out: &mut [u8; 32]); }
pub const FRAME_MAX: usize = 192;
pub fn encode(p: &dyn Platform, key: &[u8; 32], decl_hash: &[u8; 32], from: MemberId, seq: u64, msg: &Msg, out: &mut [u8; FRAME_MAX]) -> usize;
pub fn decode(p: &dyn Platform, key: &[u8; 32], decl_hash: &[u8; 32], frame: &[u8]) -> Result<(MemberId, u64, Msg), WireError>;
pub enum WireError { Short, Magic, Version, DeclMismatch, Tag, BadMsg }
```

Frame: magic `NXG1`, version 1, first 8 bytes of `decl_hash`, `from`, `seq`, message, 16-byte truncated tag. The receiver (Task 6) rejects `seq` not greater than the last one seen from that member.

- [ ] **Step 1: Tests** (`crates/nxgroup/tests/wire.rs`): round-trip every `Msg` variant; flipped byte -> `Tag`; other declaration hash -> `DeclMismatch` (Review Focus 4); truncated at every length -> `Short` or `BadMsg`, never a panic.
- [ ] **Step 2-4:** fail, implement, pass. Run `cargo fuzz run nxgroup_frame -- -runs=100000`, expect no crash.
- [ ] **Step 5: Commit** `nxgroup: authenticated wire frames + fuzz target`.

### Task 4: Declaration, checker and tolerance report

**Files:** Create `crates/nxgroup/src/decl.rs`, `tools/nxgroup.py`, `tests/fixtures/nxgroup/{three_boards,dual_arbiter,dual_none,same_domain,bad_*}.json` + `.nxgr`, `tests/python/test_nxgroup.py`, `examples/nxgroup/dual-hardware.json`.

**Interfaces — Produces:**

```rust
pub struct Decl<'a> { /* zero-copy view */ }
impl<'a> Decl<'a> {
    pub fn parse(bytes: &'a [u8]) -> Result<Self, DeclError>;
    pub fn config_for(&self, me: MemberId) -> Result<Config, DeclError>;
    pub fn member(&self, i: usize) -> Option<MemberDecl<'a>>; // id, kind, domain, ipv4, cert_fp[32]
    pub fn peer_hw(&self) -> PeerHwDecl;   // fence, alive, select, power_ok lines (bus, pin, active level), storage
    pub fn outputs(&self) -> OutputsDecl;  // service ipv4, listeners bitmask, display bool
    pub fn hash(&self) -> [u8; 32];        // caller supplies SHA-256 via Platform-style fn
}
pub enum DeclError { GR01Magic, GR02Version, GR03Truncated, GR04MemberCount, GR05DuplicateId,
                     GR06UnknownMe, GR07WitnessUnsupported, GR08SharedStorageNoFence,
                     GR09Timing, GR10SliceUnsupported }
```

`nxgroup.py`: `check <file.json>` (same refusal codes, exit 1), `pack <file.json> -o <file.nxgr>`, `report <file.json>`. JSON keys: `format: "nxgroup/1"`, `group`, `members[] {id, kind, domain, address, cert_sha256}`, `links`, `witness`, `outputs`, `peer_hw`, `timing`, `required_tolerance[]`.

Report rules (exact text is fixed by the fixtures):
- member hang or crash: survived when automatic takeover is on;
- board, card or power fault: survived only when a majority remains after removing any one failure domain;
- repeatable software bug: always "NOT survived (identical software)";
- N = 2, witness `none`: "manual takeover only";
- `check` fails with `GR11` (tool only) when `required_tolerance` names a class the report says is not survived.

- [ ] **Step 1: Tests** — Rust `crates/nxgroup/tests/decl.rs` parses every fixture `.nxgr` and expects the code in the fixture name; Python test runs `check`/`report` on the same fixtures and compares to `expected_report.txt`; `same_domain` (three members, one domain) reports board fault NOT survived.
- [ ] **Step 2-4:** fail, implement both sides, pass (`cargo test -p nxgroup`, `pytest tests/python/test_nxgroup.py`).
- [ ] **Step 5: Commit** `nxgroup: signed declaration format, host checker and tolerance report`.

### Task 5: Kernel load, status and audit

**Files:** Create `src/kernel/group_svc.rs`, `src/kernel/group_cli.rs`; modify `src/kernel/mod.rs`, `src/kernel/audit.rs` (`Redundancy = 39`), `src/kernel/interaction_log.rs` (`audit_mirror` arm), `src/kernel/cli.rs` (dispatch + known-command list), `src/kernel/fs_write_policy.rs` (`/etc/agentic/group` kernel-write-only), `build.rs` + `Makefile` (`REDUNDANCY=<file.json> GROUP_MEMBER=<id>` -> `nxgroup.py pack` -> `NEXUSAI_GROUP_DECL_FILE`, `NEXUSAI_GROUP_MEMBER`, mirroring the `NEXUSAI_SERVER_PINS_FILE` path), `tests/real_modules.rs`.

**Interfaces — Consumes:** `Decl`, `Config`, `Group`, `Persisted`. **Produces:**

```rust
pub fn boot_init();                    // parse baked decl (signature via signed_conf, role ConfigVerify), load Persisted
pub fn pump(now_ms: u64);              // from the main-loop service task; try_lock only
pub fn status() -> GroupStatus;        // role, term, leader, per-member health, auto_takeover, reason when Alone
pub fn owns_outputs() -> bool;
```

Persisted term/vote: `/etc/agentic/group/state.bin`, written before the vote leaves. A failed write means the member does not vote.

- [ ] **Step 1: Test** — host test in `tests/real_modules.rs`: `audit_mirror(39, "group")` is `Some`; QEMU scenario step (in Task 6's scenario file, written now as `group_single`): boot with a three-member declaration and no peers -> `group status` shows `follower`, `leader: none`, no outputs owned; boot with a corrupted declaration -> `alone (GR.. )`.
- [ ] **Step 2-4:** fail, implement, pass.
- [ ] **Step 5: Commit** `group: kernel load, status verbs, REDUNDANCY audit rows`.

### Task 6: Network transport and the three-instance gate

**Files:** Modify `src/kernel/group_svc.rs`, `src/kernel/net.rs` (UDP 7411 receive hook, interaction-log rows as flows not packets); create `tools/qemu_harness/scenarios/group.py`; modify `tools/qemu_harness/harness.py` (several instances on one `-netdev socket,mcast=` segment), `Makefile` (`test-group`).

**Interfaces — Consumes:** `wire::encode/decode`, `Group::step`. **Produces:** `fault group drop <member>` and `fault group stall <ms>` test verbs under `fault-injection`.

Heartbeats and votes go as UDP frames; `Append`/`AppendAck` go over the TLS connection to each peer, reconnecting with backoff. The frame key is derived per pair from the TLS exporter of that connection; until a connection exists a member neither votes for nor follows that peer.

- [ ] **Step 1: Write `scenarios/group.py`:** three instances; expect one `leader` and two `follower` within 10 s; `fault group stall 5000` on the leader -> a new leader, old one shows `released outputs`; partition one follower -> leader stays; `group log` identical on all three; record detection and takeover times in the transcript.
- [ ] **Step 2: Run `make test-group`**, expect fail. **Step 3: Implement.** **Step 4: Run, expect pass**; note the measured times against the 5 s target in the commit message.
- [ ] **Step 5: Commit** `group: Ethernet transport + three-instance QEMU gate`.

### Task 7: Dual-hardware profile

**Files:** Create `src/kernel/group_peer_hw.rs`, `tools/group_witness_emu.py`, `tools/qemu_harness/scenarios/group_dual.py`; modify `group_svc.rs`, `Makefile` (`test-group-dual`).

**Interfaces — Produces:**

```rust
pub trait PeerHw {
    fn fence_peer(&mut self, member: MemberId) -> Result<(), PeerHwError>;
    fn peer_alive(&mut self, member: MemberId) -> Option<bool>;   // None = no line declared
    fn claim_outputs(&mut self) -> Result<(), PeerHwError>;
    fn release_outputs(&mut self);
    fn power_ok(&mut self) -> Option<bool>;
    fn arbiter(&mut self) -> Option<MemberId>;                    // vendor arbiter's verdict
}
pub struct GpioPeerHw { .. }   // lines from PeerHwDecl, through hw_bus policy; soc-rk3588 only
pub struct EmuPeerHw { .. }    // not(soc-rk3588): lines mirrored on virt's second UART for the emulator
```

`Output::Fence` -> `fence_peer`, result fed back as `Input::FenceDone`. `claim_outputs` failing means the member steps down. `peer_alive == Some(true)` with Ethernet silent is reported as "link lost, peer alive" and never starts an election by itself.

- [ ] **Step 1: Write `scenarios/group_dual.py`:** two instances + emulator as arbiter: kill leader -> standby fences, claims, select line moves; cut Ethernet with both alive -> arbiter's choice keeps outputs, the other releases; rerun with witness `none` -> no takeover, `group status` says `manual takeover only`, `group takeover --by ...` works and writes an audit row; agent origin (`fault as-agent group takeover`) refused.
- [ ] **Step 2-4:** fail, implement, pass (`make test-group-dual`).
- [ ] **Step 5: Commit** `group: dual-hardware profile (PeerHw, vendor lines, manual takeover)`.

### Task 8: Leader-owned outputs

**Files:** Modify `group_svc.rs`, `net.rs` (service address add/remove + gratuitous ARP), the four medical listener modules (`mllpd.rs`, `dicom_scp.rs`, `ieee11073d.rs`, `fhir.rs`: accept only when `group_svc::owns_outputs()` or no group is configured), `ui_engine.rs`/`wm.rs` (persistent degraded notice, "STANDBY" banner), `group_cli.rs` (`group step-down`).

- [ ] **Step 1: Extend `scenarios/group.py`:** a host client connected to the service address reconnects to the new leader after a takeover; a standby refuses a listener connection; degraded notice text present while a member is down and gone after it returns.
- [ ] **Step 2-4:** fail, implement, pass.
- [ ] **Step 5: Commit** `group: leader owns service address, listeners and display state`.

### Task 9: Documents and gates

**Files:** Create `docs/development/redundancy-group.md` (declaration reference, dual-hardware wiring table, what each layout tolerates, the claim wording, board-untested notice); modify `AGENTS.md`, `README.md`, `docs/compliance/UCF_CONTROLS.yaml` (new availability control; regenerate with `tools/compliance/ucf_export.py --emit`), `tools/ci/feature_matrix.json` (`redundancy-group`), `Makefile` help lines.

- [ ] **Step 1:** Write the guide and control text. **Step 2:** `python3 tools/compliance/ucf_export.py --check`, `cargo fmt --check`, the CI clippy line from `AGENTS.md` with `--features redundancy-group`.
- [ ] **Step 3: Full run:** `cargo test --locked --target host-tuple --tests`, `make test-group test-group-dual test-cli`.
- [ ] **Step 4: Commit** `group: guide, UCF control, feature matrix`.

---

## Not in this plan

- Same-board slices (EL2 monitor, virtual Ethernet): separate design.
- Safety MCU as witness: separate design.
- Vendor `PeerHw` backends as signed loadable drivers.
- Board verification: needs two boards and a cross cable; gate document to be written when hardware exists.

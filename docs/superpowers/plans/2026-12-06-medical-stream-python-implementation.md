# Medical Listener Message Channels for Python — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A device Python script can read whole messages from the MLLP, IEEE 11073 and DICOM listeners and send whole messages on MLLP and 11073, while the kernel keeps the listener, mutual TLS, framing and protocol replies.

**Architecture:** A pure, host-tested leaf `med_chan.rs` holds all the decision logic (connection ids, the MLLP held-ACK slot, the inbound ring, the outbound chunk cursor, the send gate). A glue module `med_chan_svc.rs` holds the operator switch, attach state, audit rows and FFI. Each listener gets a few hook lines and keeps its own per-connection state.

**Tech Stack:** `no_std` Rust kernel, MicroPython C thunks (`micropython_port/nexusai_mp.c`), `tools/qemu_harness`, host OpenSSL clients from `tools/medical_test_env/`.

**Spec:** `docs/superpowers/specs/2026-12-06-medical-stream-python-design.md` — read it first; this plan does not repeat its reasoning.

## Global Constraints

- Work in a fresh git worktree (the root checkout is shared with other sessions and has unrelated uncommitted changes). Commit only files this plan names.
- With the switch off or no reader attached, every listener's wire behaviour is byte-for-byte unchanged.
- Payload never reaches audit rows, `logging::*`, the console tee or disk. Message buffers are zeroed on pop, drop and clear.
- New code does no file I/O in the pump path and takes locks with `try_lock` only.
- MSA-3 texts are fixed literals: existing `"Message accepted"`, `"Message parse error"`; new `"Receiver busy"`, `"Message too large"`.
- Limits: MLLP inbound per-message cap 1 MiB; `ACK_HOLD_MS = 5000`; 11073/DICOM inbound ring 16 messages / 1 MiB; outbound cap 64 KiB (MLLP), one APDU (11073).
- `Capability::MedStream = 12`; `AuditAction::MedStream = 37`.
- Feature gates: MLLP parts under `mllp`, 11073 under `ieee-11073`, DICOM under `dicom`; FFI symbols need a stub for images without the feature (see the LINK-STABILITY note at `python.rs` near `nexusai_mllp_wrap`).
- Agent-origin scripts (`python::script_origin_is_agent()`) are refused at every FFI entry.
- Lean loop (owner preference): one focused test per task; full suites once, in the last task.
- Describe the feature as QEMU-only / board-unverified wherever it is documented.

## Review Focus

1. Script stops (exception, Ctrl-C, exit) while an MLLP ACK is held → sender must get `AE "Receiver busy"`, never silence, never `AA`. (Task 3 host test, Task 7 QEMU case.)
2. Connection slot reused after a peer disconnects → a stale `ConnId` must not address the new peer. (Task 1 test.)
3. A 64 KiB send against a 16 KiB TLS `tx_buf` → split across polls, session must not fail closed. (Task 2 test, Task 7 QEMU case.)
4. Peer sends a second MLLP frame while the first is held → not delivered early, not lost; handled after the hold resolves. (Task 3 test.)
5. Wall clock unset while a hold resolves → existing "close without ACK" branch (`mllpd.rs` `ack-clock-unset`) still applies. (Task 3 step note; covered by building both ACKs at arrival.)

---

### Task 1: Pure leaf `med_chan.rs` — ids, ring, hold slot

**Files:**
- Create: `src/kernel/med_chan.rs`
- Modify: `src/kernel/mod.rs` (declare `pub mod med_chan;` ungated — pure leaf)
- Test: `tests/medical_gui_tests.rs` (mount with `#[path = "../src/kernel/med_chan.rs"] mod med_chan;`, new `mod med_chan_tests`)

**Interfaces — Produces:**

```rust
pub const PEER_LEN: usize = 32;                 // client cert SHA-256
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnId { pub slot: u8, pub gen: u32 }
impl ConnId { pub fn to_u64(self) -> u64; pub fn from_u64(v: u64) -> Option<Self>; }

pub struct Msg { pub conn: ConnId, pub peer: [u8; PEER_LEN], pub data: Vec<u8> }

#[derive(PartialEq, Eq, Debug)]
pub enum Offer { Taken, Full, TooLarge }

pub struct Ring { /* VecDeque<Msg>, counters */ }
impl Ring {
    pub const fn new(max_msgs: usize, max_bytes: usize) -> Self;
    pub fn offer(&mut self, m: Msg) -> Offer;   // Full zeroes and counts a drop
    pub fn pop(&mut self) -> Option<Msg>;
    pub fn clear(&mut self);                    // zeroes every buffer
    pub fn dropped(&self) -> u32;
    pub fn take_drop_burst(&mut self) -> u32;   // drops since last call
}

pub struct Hold { pub msg: Msg, pub ack_ok: Vec<u8>, pub ack_busy: Vec<u8>, pub deadline_ms: u64 }
pub enum HoldEvent { None, SendAck(Vec<u8>) }
pub struct HoldSlot(Option<Hold>);
impl HoldSlot {
    pub const fn new() -> Self;
    pub fn is_pending(&self) -> bool;
    pub fn arm(&mut self, h: Hold);                      // caller checked !is_pending
    pub fn take(&mut self) -> Option<(Msg, Vec<u8>)>;    // reader took it: (msg, ack_ok)
    pub fn expire(&mut self, now_ms: u64) -> HoldEvent;  // past deadline: SendAck(ack_busy), msg zeroed
    pub fn abandon(&mut self) -> HoldEvent;              // reader closed: SendAck(ack_busy)
    pub fn reset(&mut self);                             // connection gone: zero, no ACK
}
pub fn zeroize(v: &mut Vec<u8>);
```

- [ ] **Step 1: Write failing tests** `ring_bounds_and_drop_count`, `conn_id_round_trip_and_stale_gen`, `hold_take_gives_ok_ack`, `hold_expire_gives_busy_ack_and_zeroes`, `hold_abandon_gives_busy_ack`, `hold_reset_gives_nothing`:

```rust
let mut r = Ring::new(2, 10);
assert_eq!(r.offer(msg(0, 1, b"aaaa")), Offer::Taken);
assert_eq!(r.offer(msg(0, 1, b"bbbbbbb")), Offer::Full);      // 4+7 > 10
assert_eq!(r.offer(msg(0, 1, &[0u8; 11])), Offer::TooLarge);  // > max_bytes
assert_eq!(r.dropped(), 1);                                   // TooLarge is not a drop
let a = ConnId { slot: 2, gen: 7 };
assert_eq!(ConnId::from_u64(a.to_u64()), Some(a));
assert_ne!(a, ConnId { slot: 2, gen: 8 });
let mut h = HoldSlot::new(); h.arm(hold(b"MSH", b"OK", b"BUSY", 5000));
assert!(matches!(h.expire(4999), HoldEvent::None));
assert!(matches!(h.expire(5000), HoldEvent::SendAck(a) if a == b"BUSY"));
assert!(!h.is_pending());
```

- [ ] **Step 2:** Run `cargo test --locked --target host-tuple --test medical_gui_tests med_chan` — expect compile failure (module missing).
- [ ] **Step 3:** Implement `med_chan.rs` (`alloc` only, no kernel imports, `#![forbid(unsafe_code)]`-clean).
- [ ] **Step 4:** Re-run the command — expect PASS.
- [ ] **Step 5:** Commit `med_chan: pure channel leaf (ids, ring, held-ACK slot)`.

### Task 2: `med_chan.rs` — outbound cursor and send gate; `tls::tx_space`

**Files:**
- Modify: `src/kernel/med_chan.rs`, `src/kernel/tls.rs` (near `send_app_data`, ~line 2164)
- Test: `tests/medical_gui_tests.rs`

**Interfaces — Produces:**

```rust
pub const TLS_RECORD_OVERHEAD: usize = 32;   // builder: verify against encrypt_record, keep a margin
pub struct OutBuf { /* Vec<u8>, offset */ }
impl OutBuf {
    pub const fn new() -> Self;
    pub fn is_idle(&self) -> bool;
    pub fn load(&mut self, data: Vec<u8>) -> bool;           // false when busy
    pub fn next_chunk(&self, tx_space: usize) -> Option<&[u8]>; // None when space <= overhead
    pub fn advance(&mut self, n: usize);                     // zeroes and idles when done
    pub fn reset(&mut self);
}
pub struct SendGate { awaiting_ack: bool }                   // MLLP lock-step
impl SendGate { pub const fn new() -> Self; pub fn may_send(&self) -> bool;
                pub fn sent(&mut self); pub fn ack_seen(&mut self); pub fn reset(&mut self); }
// tls.rs
impl TlsSession { pub fn tx_space(&self) -> usize }          // tx_buf.len() - tx_len
```

- [ ] **Step 1: Failing tests** `outbuf_splits_64k_across_small_spaces` (load 65536 bytes; loop `next_chunk(4096)`/`advance`; reassembled bytes equal the input; every chunk ≤ 4096 − `TLS_RECORD_OVERHEAD`; `next_chunk(TLS_RECORD_OVERHEAD)` is `None`), `outbuf_refuses_second_load`, `send_gate_lock_step` (`sent()` → `!may_send()` → `ack_seen()` → `may_send()`).
- [ ] **Step 2:** Run the Task 1 command — expect FAIL.
- [ ] **Step 3:** Implement; add `tx_space` to `tls.rs`.
- [ ] **Step 4:** Run — PASS. Also `cargo check --target aarch64-unknown-none --features medical-device`.
- [ ] **Step 5:** Commit.

### Task 3: MLLP listener hooks (held ACK, oversize, send, ACK-of-ACK)

**Files:**
- Modify: `src/kernel/mllpd.rs` (`MllpConn`, `service_conn`, `handle_mllp_frame` ~535-683, header ACK-policy comment)
- Test: `tests/medical_gui_tests.rs` (decision helper only; wire behaviour is Task 7)

**Interfaces:**
- Consumes: Task 1/2 types; `med_chan_svc::reader_attached(Kind::Mllp) -> bool` (Task 4 — until then use a `static AtomicBool` in `mllpd.rs` that Task 4 takes over).
- Produces (called by Task 4, all `pub(crate)`, same-thread as the pump):

```rust
pub fn chan_recv() -> Option<med_chan::Msg>;      // oldest pending hold: queue its ack_ok, return msg
pub fn chan_send(conn: med_chan::ConnId, data: &[u8]) -> Result<(), ChanErr>;
pub fn chan_peers(out: &mut Vec<(med_chan::ConnId, [u8; 32])>);
pub fn chan_abandon_all();                        // reader closed: every hold -> ack_busy
// in med_chan.rs, pure:
pub enum ChanErr { NoConn, NotReady, Again, TooLarge }
pub enum MllpPlan { AckNow, Hold, RefuseTooLarge, DeliverNoAck }
pub fn mllp_plan(parse_ok: bool, reader: bool, len: usize, is_ack: bool, cap: usize) -> MllpPlan;
```

Decisions the code must follow:
- `MllpConn` gains `gen: u32` (bumped in `reset`), `hold: HoldSlot`, `out: OutBuf`, `gate: SendGate`.
- `mllp_plan`: `!parse_ok` → `AckNow` (AE, today). `!reader` → `AckNow` (today). `is_ack` (MSH-9 message type is `ACK`, from `hl7::ParsedMsh.message_type`) → `DeliverNoAck` and `gate.ack_seen()`; delivered through the hold slot with empty ACK vectors that are not sent. `len > cap` → `RefuseTooLarge` (`AR`, `"Message too large"`). Otherwise `Hold`.
- On `Hold`, build BOTH framed ACKs now (`AA`/"Message accepted" and `AE`/"Receiver busy") through the existing `mllp::build_ack` + `mllp_wrap` code, so the existing `ack-clock-unset` and `ack-frame-oom` close-without-ACK branches still run at arrival. Factor the existing build+wrap into a local helper rather than copying it.
- While `hold.is_pending()`, do not take further frames from the decoder for that connection (leave the bytes buffered; the decoder's 4 MiB cap still bounds memory).
- Each `service_conn`: `hold.expire(now_ms)` → send the busy ACK; then drain `out` using `tls.tx_space()`.
- `chan_send`: refuse unless the slot's `gen` matches and TLS is `Established`, `client_cert_verified`, session bound; `> 64 KiB` → `TooLarge`; `!gate.may_send()` or `!out.is_idle()` → `Again`; else `mllp_wrap`, `out.load`, `gate.sent()`.
- Deadline uses `metrics::uptime_ticks()`; find the existing tick→ms conversion (the listener comment says ~50 Hz poll; do not assume it — use the kernel's helper).
- Update the ACK POLICY block at the top of `mllpd.rs`, keeping every existing dated note.

- [ ] **Step 1: Failing test** `mllp_plan_table`: `(false,true,10,false)→AckNow`, `(true,false,10,false)→AckNow`, `(true,true,10,true)→DeliverNoAck`, `(true,true,1_048_577,false)→RefuseTooLarge` with cap `1 << 20`, `(true,true,10,false)→Hold`.
- [ ] **Step 2:** Run — FAIL.
- [ ] **Step 3:** Implement `mllp_plan` and the `mllpd.rs` hooks.
- [ ] **Step 4:** Run — PASS; `cargo check --target aarch64-unknown-none --features medical-device` and `--no-default-features`.
- [ ] **Step 5:** Commit.

### Task 4: `med_chan_svc.rs` — switch, attach, audit, capability, console verb

**Files:**
- Create: `src/kernel/med_chan_svc.rs`
- Modify: `src/kernel/mod.rs`, `src/kernel/sandbox/capability.rs` (`MedStream = 12`, move the compile-time guard, name/parse tables), `src/kernel/sandbox/mod.rs` (add to the console set with a dated comment in the style of `HwBus`), `src/kernel/audit.rs` (`MedStream = 37` and every match that lists actions), `src/kernel/cli.rs` (verb `medstream`, boot restore call next to the other `/etc/agentic/medical/*` restores, help text)
- Test: `tests/medical_gui_tests.rs` (config text round trip)

**Interfaces — Produces:**

```rust
#[derive(Clone, Copy, PartialEq, Eq)] pub enum Kind { Mllp, Ieee11073, Dicom }
pub fn enabled(k: Kind) -> bool;
pub fn reader_attached(k: Kind) -> bool;
pub fn open(k: Kind) -> Result<(), i32>;      // errno: EPERM not enabled/agent/no capability, EBUSY second reader, ENODEV listener not running
pub fn close(k: Kind);                        // idempotent; abandons holds, clears ring, summary audit row
pub fn recv(k: Kind) -> Option<med_chan::Msg>;
pub fn send(k: Kind, conn: med_chan::ConnId, data: &[u8]) -> Result<(), i32>; // EAGAIN, EMSGSIZE, ENOTCONN, EPERM
pub fn offer(k: Kind, m: med_chan::Msg) -> med_chan::Offer;  // 11073 / DICOM hooks. No reader attached: returns Full WITHOUT counting a drop and without keeping the data
pub fn close_all_for_script_exit();           // called where the Python run scope ends
// pure, in med_chan.rs:
pub fn conf_render(mllp: bool, phd: bool, dicom: bool) -> String;   // "mllp=on\nieee11073=off\ndicom=off\nend\n"
pub fn conf_parse(text: &str) -> Option<(bool, bool, bool)>;        // None unless terminated by "end"
```

Decisions:
- File `/etc/agentic/medical/medstream.conf`, written only by the CLI verb, `end`-terminated like `sources.conf`; unreadable or cut short = all off.
- `medstream status` is free. `medstream enable|disable <mllp|ieee11073|dicom>` uses the same gate as `zt unrestrict` (see `cli.rs` ~53294-53330 and its sign-in helper): Admin sign-in, local console only, refused for agent origin; one `ConfigChange` audit row `medstream`.
- `open` checks, in order: agent origin → `sandbox` capability `MedStream` → `enabled(k)` → listener `is_running()` → not already attached. Each refusal writes one `MedStream` row with a static reason.
- Audit rows (action 37, static resource strings, no payload): `open`, `close` (with counts), `refused`, first delivery per connection, first send per connection, drop burst (from `Ring::take_drop_burst`, written on the next FFI call or on close).
- Call `close_all_for_script_exit()` wherever a Python run ends, including the error and Ctrl-C paths (find the scope guard that already resets per-run state in `python.rs`; add it there once).

- [ ] **Step 1: Failing test** `medstream_conf_round_trip`: `conf_parse(&conf_render(true,false,true)) == Some((true,false,true))`; `conf_parse("mllp=on\n") == None`; `conf_parse("mllp=maybe\nend\n") == None`.
- [ ] **Step 2:** Run — FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run — PASS; both `cargo check` commands from Task 3; `cargo test --locked --target host-tuple --test real_modules` (capability and audit tables are mounted there).
- [ ] **Step 5:** Commit.

### Task 5: IEEE 11073 and DICOM hooks

**Files:**
- Modify: `src/kernel/ieee11073d.rs` (`handle_apdu` ~627-700, conn struct, `service_conn`), `src/kernel/dicom_scp.rs` (after a successful `store_dataset`, ~1318)
- Test: `tests/medical_gui_tests.rs`

**Interfaces — Produces:**

```rust
// ieee11073d.rs
pub fn chan_send(conn: med_chan::ConnId, apdu: &[u8]) -> Result<(), med_chan::ChanErr>;
pub fn chan_peers(out: &mut Vec<(med_chan::ConnId, [u8; 32])>);
// med_chan.rs, pure
pub fn phd_script_may_send(choice_tag: u16) -> bool;   // true only for the PRST choice
pub fn dicom_notice(path: &str, sop_class: &str, sop_instance: &str, size: u64) -> Vec<u8>;
```

Decisions:
- 11073 inbound: after the kernel's own handling of a `Prst` APDU (including the RORS reply, unchanged), `med_chan_svc::offer(Kind::Ieee11073, …)` with the whole APDU. A `Prst` the kernel's `parse_prst_event_report` rejects is still offered when the connection is associated (it may be a reply to a script-originated invoke) — keep the kernel's existing reaction to it unchanged.
- 11073 outbound: same session checks as MLLP; `phd_script_may_send` refuses AARQ/AARE/RLRQ/RLRE/ABRT; needs `associated`; uses `OutBuf` + `tx_space`; no send gate.
- DICOM: after `store_dataset` returns `Ok`, offer a notice. `dicom_notice` is one line of JSON with keys `path`, `sop_class`, `sop_instance`, `size`; UIDs are already `[0-9.]`-validated. No send path.
- Both conn structs gain `gen: u32` bumped on reset.

- [ ] **Step 1: Failing test** `phd_send_rules_and_dicom_notice`: PRST tag allowed, AARQ and RLRQ tags refused (take the tag values from `ieee11073::ApduChoice`); `dicom_notice("/rec/dicom/1.2.3.dcm","1.2.840","1.2.3",42)` equals `{"path":"/rec/dicom/1.2.3.dcm","sop_class":"1.2.840","sop_instance":"1.2.3","size":42}`.
- [ ] **Step 2:** Run — FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run — PASS; `cargo check --target aarch64-unknown-none --features medical-device`.
- [ ] **Step 5:** Commit.

### Task 6: FFI and Python surface

**Files:**
- Modify: `src/kernel/python.rs` (next to `nexusai_mllp_wrap` ~10657; real + stub pair per feature), `micropython_port/nexusai_mp.c` (`_mllp` ~7351, `_ieee11073` ~7422, `_dicom` ~7520), `micropython_port/qstrdefsport.h`, `micropython_port/mllp.py`, `ieee11073.py`, `dicom.py`, `src/kernel/py_signature.rs` / `py_names.rs` if they enumerate module members (they do for `_mllp`)
- Test: covered by Task 7

**Interfaces — Produces (C ABI, one generic set; `kind`: 0 MLLP, 1 11073, 2 DICOM):**

```rust
pub unsafe extern "C" fn nexusai_medchan_open(kind: u32) -> i32;      // 0 or -errno
pub unsafe extern "C" fn nexusai_medchan_close(kind: u32);
pub unsafe extern "C" fn nexusai_medchan_recv(kind: u32, out_ptr: *mut *mut u8, out_len: *mut u32,
        conn: *mut u64, peer: *mut u8 /* 32 bytes */) -> i32;         // 1 message, 0 none, -errno
pub unsafe extern "C" fn nexusai_medchan_send(kind: u32, conn: u64, ptr: *const u8, len: u32) -> i32;
pub unsafe extern "C" fn nexusai_medchan_peers(kind: u32, out: *mut u64, peers: *mut u8, max: u32) -> i32;
pub unsafe extern "C" fn nexusai_medchan_status(kind: u32, dropped: *mut u32, pending: *mut u32) -> i32;
```

Python (`mllp.py`; `ieee11073.py` identical with its kind; `dicom.py` without `send`/`peers`):

```python
def open(): ...            # -> Channel; raises PermissionError / OSError(errno)
class Message:  data: bytes; peer: str (64 hex chars); conn: int
class Channel:
    def recv(self, timeout=None): ...   # Message or None; polls _mllp.chan_recv, sleeping 10 ms via time.sleep between polls
    def send(self, conn, data): ...     # raises OSError(EAGAIN/EMSGSIZE/ENOTCONN)
    def peers(self): ...                # [(conn, peer_hex)]
    def status(self): ...               # {"dropped": n, "pending": n}
    def close(self): ...
    __enter__/__exit__
```

Decisions:
- `recv` buffers follow the existing out-pointer convention (boxed slice, freed by the C thunk with `nexusai_free` after copying into a `bytes` object); the C thunk zeroes the kernel buffer before freeing.
- The wait loop lives in Python (`time.sleep` already pumps services and honours Ctrl-C); the FFI never blocks.
- `timeout=None` waits until a message or Ctrl-C; `timeout=0` polls once.

- [ ] **Step 1:** Implement the FFI pair and thunks.
- [ ] **Step 2:** `make build-with-micropython` (default features) and with `--features medical-device`; `make test-python` shim-truth check if it enumerates module members.
- [ ] **Step 3:** Commit.

### Task 7: QEMU gate `make test-medstream`

**Files:**
- Create: `tools/qemu_harness/scenarios/medstream.py`, guest scripts written by the scenario into `/var/` (`ms_echo.py`, `ms_hold.py`)
- Modify: `Makefile` (target modelled on `test-sensor-agent` at ~5035: `medical-device` features + `FAULT_FEATURE=fault-injection`, provisioned FS key, `## QEMU:` help comment; not added to `test-qemu-ci`)
- Reuse: certificates and the OpenSSL client invocations from `tools/medical_test_env/` (read its README and `run_e2e.sh` for port forwarding and cert provisioning; do not duplicate the cert generation)

Cases, each asserting on the host client's bytes and the serial log:
1. Switch off: `mllp.open()` → `PermissionError`; host sends HL7 → `AA` with MSA-3 `Message accepted` (unchanged behaviour).
2. `medstream enable mllp` without sign-in → refused; with Admin sign-in → ok; `medstream status` shows `mllp on`; survives a reboot (second boot).
3. Echo script attached: host sends HL7 → script prints `len=<n> peer=<64 hex>`; host gets `AA`; script sends a reply, host receives it MLLP-framed; second `send` before the host ACKs → `EAGAIN` printed.
4. Hold script attached but never calls `recv` → host gets `AE` / `Receiver busy` after ~5 s; script killed with Ctrl-C mid-hold → same.
5. 64 KiB reply reaches the host intact (compare sha256).
6. Client without a certificate: handshake/app data refused, script sees nothing.
7. 11073: one PRST APDU delivered to the script (reuse the env's 11073 client); DICOM: C-STORE delivers a notice whose `path` exists.
8. `fault as-agent python run /var/ms_echo.py` → open refused.
9. `audit` rows for action MedStream present; grep the serial log and `/var/log/audit.log` for a marker string placed in the HL7 payload → absent.

- [ ] **Step 1:** Write the scenario and target.
- [ ] **Step 2:** `make test-medstream` — expect PASS; fix kernel defects it finds in the owning task's files.
- [ ] **Step 3:** Commit.

### Task 8: Documentation, compliance row, full verification

**Files:**
- Modify: `docs/python_api/mllp.md`, `ieee11073.md`, `dicom.md`; `HANDBOOK.md` (medical section — it is at its RAG size budget, keep the addition short); `AGENTS.md` (Medical protocols entry + `make test-medstream` line); `docs/security/` capability list if one enumerates capabilities; the UCF source under `docs/compliance/` — add the access-control row `AC-014` that `mllpd.rs:38` already cites (ACK policy + script channel access), then `python3 tools/compliance/ucf_export.py --emit`
- Do not hand-edit generated `COMPLIANCE_*_CONTROLS.md`.

- [ ] **Step 1:** Write the docs; state "QEMU-verified, board-unverified".
- [ ] **Step 2:** Full verification, once:
  - `cargo fmt --check`
  - `cargo test --locked --target host-tuple --tests` (main has known pre-existing failures; compare against a baseline run on the branch point and report only new ones)
  - `cargo clippy --target aarch64-unknown-none --no-default-features --bins -- -D clippy::correctness`
  - `cargo check --target aarch64-unknown-none --no-default-features`
  - `python3 tools/compliance/ucf_export.py --check`
  - `make test-medical-e2e` (existing listeners unchanged) and `make test-medstream`
- [ ] **Step 3:** Commit.

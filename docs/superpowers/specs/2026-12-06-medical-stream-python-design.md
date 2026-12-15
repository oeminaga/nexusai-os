# Python access to the medical listeners (message channels) — design

Date: 2026-12-06. Status: reviewed draft for owner approval. Nothing is built.

## Intent

A device-side Python script should be able to read the messages that arrive
on the kernel's medical listeners and hand a message back for sending, while
the kernel keeps everything that makes the connection trustworthy: the TCP
listener, TLS 1.3, the mandatory client certificate, the zero-trust client
policy, revocation, framing and the protocol replies.

Owner's words: "the connection is done by kernel. the script only send data
or get data."

Today the listeners terminate every session themselves (`mllpd.rs` parses
MSH and ACKs, `ieee11073d.rs` counts observations, `dicom_scp.rs` writes the
C-STORE data set to a file) and the Python modules `mllp`, `ieee11073`,
`dicom` only build bytes in memory. A script can neither see what arrived
nor send on a listener connection.

## Goals

- A script reads whole protocol messages from MLLP (2575) and IEEE 11073
  (11073), and a stored-object notice from DICOM (11112).
- A script sends a whole message to a peer that is connected and
  authenticated on MLLP or 11073. The kernel frames, encrypts and queues it.
- Off by default. An operator turns it on per listener; the change is audited
  and survives reboot.
- With the feature off, or with no script attached, every listener behaves
  byte-for-byte as it does today.

## Non-goals

- Outbound connections (the device dialing a hospital system).
- FHIR (8443): request/response over HTTPS, a separate follow-up.
- Sending on DICOM. An SCP has nothing of its own to send on an inbound
  association in this slice; `dicom` is receive-only.
- Raw byte access to a TLS session, or any Python access to keys,
  certificates or the handshake.
- Per-script signed grants. Python scripts all run as
  `sandbox::DEFAULT_SCRIPT_ID`; signed NSMF grants exist only for Wasm apps.

## Anti-goals

- A peer is told "accepted" (MLLP `AA`) for a message that was dropped.
- Payload (PHI) reaches the audit log, the console tee, or disk through this
  path.
- A script reaches a peer the zero-trust policy would refuse, or keeps a
  session alive after revocation.
- An agent-origin script reads or sends clinical messages.
- A slow or dead script stalls a listener or grows memory without bound.

## Constraints (from the code as it is)

- Listeners are polled from `svc::service_pump` (`svc.rs:235-239`),
  including from the Python VM hook, so they keep running while a script
  runs. Listener state is `static mut`, touched only from the pump; the FFI
  runs on the same cooperative thread, never inside a pump call.
- Each connection has one `tls::TlsSession` with a 16 KiB `tx_buf`;
  `send_app_data` encrypts into it and the listener flushes it to TCP.
- MLLP is lock-step: one outstanding message per connection.
- `mllpd.rs` documents its ACK policy as a compliance item: MSA-3 texts are
  fixed and never derived from the payload. It cites "UCF AC-014", but no
  such row exists under `docs/compliance` (AC-001..003, 005..007 only). This
  work creates the row in the UCF source and regenerates the cross-walks.
- The console script capability set has no `PhiRead` / `PhiWrite`.
- EFS2 has no lock. `dicom_scp` already writes its files from the
  origin-gated pump (`svc.rs:129-136`); the NEW code adds no file I/O in the
  pump path.
- `tls::send_app_data` emits one record per call with no space check, and an
  overflow fails the session closed (`tls.rs:2080`, `2164`). The outbound
  drain must check `tx_len` headroom and split the message itself; add a
  small `tx_space()` accessor to `tls.rs` (the only `tls.rs` change).
- The session's identity is the 32-byte client certificate hash.

## Approaches

**A. A message queue per listener — chosen by the owner.** Listeners keep
their protocol duties and enqueue each complete message; scripts read whole
messages and send whole messages. Cost: a small glue change per listener.

**B. Raw byte pipe.** One generic API, but framing caps and the ACK policy
would move into scripts, which the compliance notes in `mllpd.rs` forbid.
Rejected.

**C. Publish onto existing surfaces only** (vitals bus, files). No new API,
but receive-only, so it does not meet "send data". Rejected as the whole
answer.

## Design

### Pieces

1. `kernel/med_chan.rs` — pure leaf, host-tested. A fixed-capacity channel:
   an inbound ring of `Msg { conn: ConnId, peer: [u8; N] + len, data }` and an
   outbound ring of `(ConnId, data)`. Bounded by message count and total
   bytes. `ConnId` = slot index + a generation counter bumped on every slot
   reset, so a stale handle can never address a new peer in a reused slot.
   Buffers are zeroed when popped, dropped or cleared.
2. `kernel/med_chan_svc.rs` — glue. One channel per listener (`Mllp`,
   `Ieee11073`, `Dicom`), the operator switch, the attach state, the audit
   rows and the FFI entry points. `try_lock` only; a contended lock means
   "nothing this tick", the same rule as `sensor_svc`.
3. Listener hooks (a few lines each, behind the existing feature gates):
   - on a complete message: `med_chan_svc::offer(kind, conn, peer, bytes)`
     returning `Taken | Full | NoReader`;
   - once per `service_conn` on an established, verified, bound session:
     drain that connection's outbound entries into `tls.send_app_data`;
   - on slot reset: `med_chan_svc::conn_closed(kind, conn)` drops queued
     outbound data for it.
4. C thunks in `micropython_port/nexusai_mp.c` (`_mllp`, `_ieee11073`,
   `_dicom` gain `chan_open/recv/send/close/status`) and the Python wrappers.
5. Console verb `medstream status|enable <listener>|disable <listener>`.

### Python surface

```python
import mllp
ch = mllp.open()                  # PermissionError when not enabled
m = ch.recv(timeout=1.0)          # None on timeout
m.data      # bytes: the HL7 message without MLLP framing
m.peer      # str: hex SHA-256 fingerprint of the client certificate (64 chars)
m.conn      # opaque handle
ch.send(m.conn, hl7_bytes)        # kernel adds SB/EB/CR, encrypts, queues
ch.peers()                        # [(conn, peer)] currently connected
ch.close()                        # also on script exit
```

`ieee11073.open()` has the same shape; `data` is one APDU. `dicom.open()` has
`recv` only; `data` is a small record (path of the stored file, SOP class and
instance UID, size), never the data set itself — the script reads the file
through the normal file API and the FS ACL.

`recv` waits by running the service pump (as `time.sleep` does), so
listeners progress and Ctrl-C works. One reader per listener at a time; a
second `open()` raises `OSError(EBUSY)`.

### Behaviour that matters

- **MLLP ACK (owner delegated the choice, 2026-12-06: ACK when the script
  takes it).** Parse failure -> `AE` as today. Parse ok and `NoReader`
  (feature off or no script attached) -> `AA` at once, exactly as today.
  Parse ok with a reader attached -> the kernel HOLDS the ACK; the message
  waits in that connection's single pending slot (lock-step means there is
  never a second one). `AA` is sent when `recv()` hands the message to the
  script. If no `recv()` takes it within `ACK_HOLD_MS` (5 s, builder may
  tune), or the reader closes or the script exits first, the kernel sends
  `AE` with the new fixed MSA-3 text `"Receiver busy"` and discards and
  zeroes the message. The ACK is built at arrival from the parsed MSH and
  kept with the slot, so no payload is re-parsed later. So `AA` means "a
  script has it"; what the script then does is the script's business
  (script-chosen ACK/NACK is a possible follow-up, not this slice). The MLLP
  inbound queue is therefore one slot per connection, not a shared ring; the
  shared ring in `med_chan.rs` serves 11073 and DICOM. The ACK policy block
  in `mllpd.rs` and the UCF row are updated together.
- **11073 / DICOM when full.** The protocol reply is unchanged (the kernel has
  already processed the message; DICOM has already stored the file). The
  script's copy is dropped and counted (`dropped` in `medstream status` and in
  `ch.status()`); one audit row per burst, not per message.
- **Send.** Refused unless the `ConnId` is live and the session is
  established, client-cert verified and identity-bound. Size cap: 64 KiB for
  MLLP (split into TLS records by the drain, see Constraints), one APDU
  for 11073. A send that cannot be queued raises `OSError(EAGAIN)`; nothing is
  silently dropped. Revocation and idle timeout stay with the listener, which
  closes the session and thereby invalidates the `ConnId`.
- **Oversize inbound.** A message larger than the channel's per-message cap
  (1 MiB; the decoder itself accepts 4 MiB) can never be delivered. With a
  reader attached it is answered `AR` with the fixed text
  `"Message too large"` — a permanent refusal, so the sender does not retry
  forever. With no reader, today's behaviour.
- **One outstanding send.** The kernel enforces lock-step per MLLP connection:
  a second `send` before the peer's ACK for the first arrives raises
  `OSError(EAGAIN)`; the wait is cleared by the ACK frame or by connection
  close. On 11073 a script sends a whole APDU and owns its invoke-ids;
  replies the kernel's own RORS path does not recognise are delivered to the
  script. Association and release APDUs from a script are refused.
- **MLLP lock-step.** A script's send is a new message from the device side on
  the peer's connection; the peer's ACK for it arrives as an ordinary inbound
  frame and is delivered to the script like any other message. The kernel does
  not auto-ACK a frame whose MSH-9 is `ACK` (today it would `AA` it; that
  would loop between two such endpoints). Builder: confirm against `hl7.rs`
  what MSH-9 exposure exists and keep the check content-free.

### Access control

- New capability `Capability::MedStream = 12`, added to the console script set.
  The capability says "may use a channel at all"; the operator switch says
  which listener. This is the `HwBus` pattern. Reusing `PhiRead`/`PhiWrite`
  was considered and dropped: adding those to the console set would also
  open every other PHI-gated FFI call.
- `medstream enable|disable` follows `zt unrestrict`: Admin sign-in on the
  local console only (not SSH), refused for agent origin, written to
  `/etc/agentic/medical/medstream.conf` by the CLI (not the pump), audited as
  a `ConfigChange` row `medstream`, restored at boot. Default: all off.
- `open()`, `recv()`, `send()` are refused for agent-origin scripts
  (`python::script_origin_is_agent()`), regardless of autonomy tier.
- The zero-trust client policy is untouched: a script only ever sees peers
  the listener already accepted.

### Audit

New action `AuditAction::MedStream = 37`. Rows: open, close, refused (with
reason), first delivery and first send per connection, drop burst, and a
count summary on close (messages in/out, bytes in/out, drops). Never payload,
never MSH fields beyond what the listener already audits. New rows are written
from the FFI call path (a preference, to keep the pump step short): a drop
burst is recorded on the next FFI call or on close.

### Limits (builder may tune, state the final values in the doc comment)

Inbound per listener: 16 messages / 1 MiB total; a single message larger than
the remaining space counts as `Full`. Outbound per listener: 8 messages /
256 KiB. Peer identity copy: `session::MAX_IDENTITY_BYTES`. All memory from
the low heap is avoided — plain kernel heap, freed on `close`.

## Testing

- Host tests for `med_chan.rs` in `tests/medical_gui_tests.rs` or
  `tests/real_modules.rs`: bounds, `Full`, generation-tagged `ConnId`, zeroing.
- One new QEMU target `make test-medstream`, reusing the certificates and
  clients of `tools/medical_test_env/` but driven by `tools/qemu_harness`
  (prompt-driven, not fixed sleeps); built with `fault-injection`, not in
  `test-qemu-ci`: with the switch off, `open()` is refused and
  the MLLP ACK is unchanged; with it on, a host OpenSSL client sends HL7, the
  script prints length + peer and sends a reply the client receives; a message
  no script takes within the hold time yields `AE`/"Receiver busy", and a
  script stopped mid-hold does too; a client without a certificate never
  reaches the script; the 11073 path delivers one APDU; DICOM delivers a
  stored-object notice; audit rows present and payload-free.
- An agent-origin case through `fault as-agent` (feature `fault-injection`).

## Documentation and compliance

`docs/python_api/{mllp,ieee11073,dicom}.md`, HANDBOOK medical section,
`AGENTS.md` layout entry, the ACK policy comment in `mllpd.rs`, and the UCF
rows for the ACK policy and the new access control (regenerate cross-walks
with `ucf_export.py --emit`; never edit them by hand). QEMU-only until a board
run; say so wherever the feature is described.

## Left to the builder

- Exact FFI signatures and how `recv` hands bytes to MicroPython (follow the
  existing `_mllp.wrap` out-pointer convention).
- Whether the three listeners share one hook helper or call the service
  directly.
- Queue sizes within the stated order of magnitude.
- How the 11073 hook identifies "one APDU for the script" among association
  traffic (proposal: data APDUs only — `PrstApdu`; association and release
  stay kernel-only).

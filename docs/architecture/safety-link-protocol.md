# Safety link protocol (`nxsafe-link`)

**Status:** protocol crate implemented and host-tested (2026-11-17); no kernel or MCU code uses it yet.
**Design:** `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md`.
**Code:** `crates/nxsafe-link/` (shared by the safety MCU firmware and the NexusAI kernel).

On the ICU monitor a separate safety microcontroller (MCU) reads the sensors, decides the
standard alarms and drives its own speaker and lights. The RK3588 running NexusAI OS is the
display, AI and network host. The two processors meet only on this link. It is the segregation
boundary IEC 62304 §5.3.5 asks to be identified, so the link code is one crate, developed under
the Class C process and compiled into both ends.

The crate is `no_std`, has no dependencies, no `alloc` and no `unsafe`. It does no I/O: callers
pass bytes, the time, and a `Platform` that supplies HMAC-SHA-256 and random nonces.

## What the link guarantees, and what it does not

The link is treated as a black channel (IEC 61784-3 practice). Each end detects:

| Fault | Detected by |
|---|---|
| Corruption | CRC-32C over the whole frame |
| Insertion, masquerade | 16-byte HMAC tag under the session key |
| Repetition, wrong order | Sequence number must be newer than the last accepted one |
| Loss | A gap in sequence numbers is accepted and reported (`lost_before`, `LinkStats::lost_frames`) |
| Unacceptable delay | `Endpoint::silent_for_ms`, compared with `PEER_SILENT_MS` / `DISPLAY_FAIL_MS` by the caller |
| Mis-addressing | Source and destination addresses must fit the receiver's role |
| Frames from before a reboot | Both session ids in every frame must match the current session |

**The tag does not stop a compromised host.** The host holds the host-side key and can produce
valid frames. That case is handled by the message table: it contains no message that pauses
audio, acknowledges an alarm or applies a setting. A host can only *propose* a settings change.
The MCU shows the proposal on its own display and applies it when the operator presses the
hardware CONFIRM key. `tests/msg_tests.rs` pins the table.

A `Nak` is untagged, because an MCU without that session has no key for it. The host honours a
`Nak(NoSession)` only when it names the host's current session id. Anything on the bus that can
read that id can still force the host into a new handshake. That costs display time, never
alarms: the MCU keeps alarming on its own, and nothing untagged makes the MCU drop a session.
A `Nak(BadVersion)` only ends a handshake in progress; with a session up it changes nothing.

## Frame

All multi-byte fields are little-endian. The largest frame is 648 bytes, which keeps CRC-32C at
Hamming distance 6 (holds to 5243 bits per Koopman's tables; to be cited and re-verified in the
risk file).

| Offset | Size | Field |
|---|---|---|
| 0 | 2 | magic `4E 58` |
| 2 | 1 | protocol version (1) |
| 3 | 1 | message type |
| 4 | 1 | source address (1 MCU, 2 host) |
| 5 | 1 | destination address |
| 6 | 2 | payload length N (0..=600) |
| 8 | 4 | sender's session id |
| 12 | 4 | receiver's session id as the sender knows it (0 in `Hello`) |
| 16 | 4 | sequence number (0 in handshake frames, data starts at 1) |
| 20 | 8 | MCU time in ms (host frames echo the last MCU time seen) |
| 28 | N | payload |
| 28+N | 16 | tag: HMAC-SHA-256 over bytes `0..28+N`, truncated (zero in untagged frames) |
| 44+N | 4 | CRC-32C over bytes `0..44+N` |

## Handshake

The host is the bus master and always starts.

1. host → MCU `Hello` (untagged): protocol version, host nonce, host build version, the host's
   catalog digest.
2. MCU → host `HelloAck` (tagged): MCU nonce, firmware version and hash, catalog digest.
3. host → MCU `HelloFin` (tagged): the host's catalog digest again.

Session key = HKDF-SHA-256(salt = MCU nonce ‖ host nonce, ikm = device key,
info = `"nxsafe-link v1 session"` ‖ the `Hello` payload), 32 bytes. A session id is the first
four bytes of a nonce. The tag on step 2 proves the MCU holds the device key; the tag on step 3
proves the host does.

`Hello` cannot be tagged, since no key exists yet. Binding its payload into the key is what
authenticates it: if any field was altered in flight, the two ends derive different keys and
step 2 fails.

The MCU keeps its current session until the host has proved it holds the new key. A stray or
forged `Hello` therefore cannot make the MCU drop a working session. The proof is step 3. If
that one frame is lost, the host's first data frame on the new session is the same proof (it is
tagged under the new key), and the MCU switches on it.

If the two ends still disagree (the MCU's pending handshake expired first), the MCU answers the
host's next data frame with `Nak(NoSession)` and the host starts again. No path leaves the link
stuck on mismatched sessions.

If the two catalog digests differ, the link still comes up and `PeerInfo::catalog_match` is
false. The caller raises the technical alarm; the MCU keeps alarming from its own table.

## Receive checks, in order

1. Frame: length, magic, version, CRC, length field.
2. Addresses fit the role.
3. Known message type.
4. Direction: types `0x1x` come from the MCU only, `0x2x` from the host only.
5. On the MCU: a frame that names the pending session and verifies under its key promotes that
   session (see Handshake).
6. A session exists and both session ids match. Otherwise an MCU answers `Nak(NoSession)`.
7. Tag verifies (constant-time compare).
8. Sequence number is newer than the last accepted one.
9. Payload decodes and is valid in full.

Every rejected frame increments exactly one `LinkStats` counter: `crc_fail`, `tag_fail`,
`replay`, `wrong_session` or `malformed`.

## Messages

| Type | Name | Direction | Payload |
|---|---|---|---|
| `0x01` | `Hello` | host → MCU | `proto u8`, `nonce[16]`, `fw_version u32`, `catalog_digest[32]` |
| `0x02` | `HelloAck` | MCU → host | `proto u8`, `nonce[16]`, `fw_version u32`, `fw_hash[32]`, `catalog_digest[32]` |
| `0x03` | `HelloFin` | host → MCU | `catalog_digest[32]` |
| `0x04` | `Nak` | MCU → host | `reason u8` (1 no session, 2 bad version) |
| `0x10` | `AlarmState` | MCU → host | `alarm_seq u32`, `audio_pause_remaining_s u16`, `total_active u8`, `count u8` (≤ 10), entries |
| `0x11` | `Numerics` | MCU → host | `block_seq u32`, `count u8` (≤ 16), entries |
| `0x12` | `Wave` | MCU → host | `first_sample_no u32`, `lsb_nv u32`, `fmt u8` (1 i16, 2 i24), `channels u8` (1..=8), `n u8`, `signal_idx u16` × channels, interleaved samples |
| `0x13` | `TechStatus` | MCU → host | `count u8` (≤ 32), entries: `code u16`, `signal_idx u16`, `active u8` |
| `0x14` | `SettingsEcho` | MCU → host | `settings_rev u32`, `staged u8`, `proposal_id u32`, `reject_reason u8`, `page u8`, `pages u8`, `count u8` (≤ 64), setting entries |
| `0x20` | `Heartbeat` | host → MCU | `rendered_alarm_seq u32`, `alarms_shown u8`, `rendered_block_seq u32`, `shown_mask u16`, `token u32`, `frame_counter u32` |
| `0x21` | `SettingsPropose` | host → MCU | `proposal_id u32`, `count u8` (≤ 32), setting entries |
| `0x22` | `AiAdvisory` | host → MCU | `advisory_id u32`, `model_id u16`, `model_ver u32`, `score_x1000 u16`, `inputs_hash[32]` |
| `0x23` | `TimeSync` | host → MCU | `unix_ms u64` |

Entries:

- **Alarm:** `alarm_id u16`, `signal_idx u16` (`0xFFFF` none), `priority u8` (1 low, 2 medium,
  3 high), `flags u8` (bit 0 latched, bit 1 acknowledged, bit 2 technical), `onset_ms u64`,
  `text_len u8` (≤ 32), `text`.
- **Numeric:** `signal_idx u16`, `part u8` (`0xFF` none), `quality u8` (0 ok, 1 stale,
  2 disconnected, 3 lead-off, 4 invalid), `value_x10 i32`, `text_len u8` (≤ 12), `text`,
  `unit_len u8` (≤ 8), `unit`.
- **Setting:** `signal_idx u16`, `part u8`, `field u8`, `value i32`. For a signal, `field` is
  1 lo-medium, 2 hi-medium, 3 lo-high, 4 hi-high, 5 delay in seconds, 6 enabled.
  `signal_idx 0xFFFF` is global (1 pause duration in seconds, 2 minimum volume).
  `signal_idx 0xFFFE` is a unit choice (`part` = quantity index, `value` = alternative index,
  0 = base unit).
- **Technical status codes:** 1 lead-off, 2 sensor-off, 3 low perfusion, 4 module fault,
  5 battery low, 6 on battery, 7 self-test fail, 8 speaker fail, 9 catalog mismatch,
  10 link errors, 11 display fail, 12 stale signal, 13 settings storage failure.
- **Settings reject reasons** (`reject_reason` when `staged` is 3): 1 out of hard bounds,
  2 not adjustable, 3 unknown signal or field, 4 another proposal is pending, 5 malformed.
- **Alarm ids** are derived, never assigned by hand (`alarm_id.rs`): 1 asystole, 2 apnea,
  `0x0100 + signal_idx * 16 + limit index` for a limit alarm,
  `0x8000 + code * 256 + signal_idx + 1` for a technical alarm on a signal, and
  `0x8000 + code * 256` for one without a signal.

Strings are UTF-8 without control characters and are already display-ready: the host draws them
verbatim. `AiAdvisory` is logged by the MCU and never enters its alarm engine.

## Display token

The MCU sends numbers and alarm text as ready-to-draw strings (`text::fmt_x10`,
`text::convert`, `text::display_safe` are ports of the kernel's own formatting, held equal by
`safety_link_parity` in `tests/medical_gui_tests.rs`). The host reports what it drew in every
`Heartbeat`: how many alarm entries fitted, which numerics the screen shows (`shown_mask`), and
`token::display_token` over the exact strings handed to the renderer, with each alarm's
priority and each numeric's quality (the host picks colours from those). The MCU computes the
same token over what it sent.

The token alone is not the check: it matches trivially when the host reports that it showed
nothing. On every heartbeat the MCU must require all of the following (sub-project 2), and
treat any failure as the "display failure" or "wrong numbers on screen" technical alarm:

1. `rendered_alarm_seq` and `rendered_block_seq` are the latest it sent, within the allowed lag.
2. `alarms_shown` is at least the smaller of the alarms sent and the screen's alarm slots, and
   at least 1 whenever an alarm is active.
3. `shown_mask` contains every numeric the active screen must show.
4. `frame_counter` keeps advancing; a frozen GUI still sends heartbeats.
5. Only then: the token equals the MCU's own.

The token proves the render path was given the right strings. It does not prove the right
pixels reached the panel; the MCU's own small display bounds that risk for HR, SpO2 and the
highest alarm category.

## Timing constants

Design values, to be justified in the risk file and verified under maximum host load.

| Constant | Value | Meaning |
|---|---|---|
| `HEARTBEAT_PERIOD_MS` | 100 | host heartbeat period |
| `ALARM_STATE_PERIOD_MS` | 250 | MCU repeats `AlarmState` at least this often |
| `PEER_SILENT_MS` | 500 | past this the MCU stops trusting the display |
| `DISPLAY_FAIL_MS` | 2000 | past this the MCU raises "display failure" |
| `HANDSHAKE_TIMEOUT_MS` | 1000 | an unanswered handshake is dropped |

## Signal table

`crates/nxsafe-link/src/generated.rs` is compiled from the medical catalog
(`.agents/nexusai/medical/signals.json` and `units.json`), which stays the single source of
truth. `crates/nxsafe-link/safety_signals.json` lists which signals cross the link; a signal's
position there is its `signal_idx` on the wire.

```bash
make gen-safety-table     # regenerate after a catalog or list change
make lint-safety-table    # fail if the table is stale, or renumbered since HEAD
```

`CATALOG_DIGEST` in the generated file is what the handshake compares. It is a SHA-256 over
the generated table itself plus the generator version, so two builds that agree on it agree on
every value and index that crosses the link, including the order of unit alternatives.

**The table is append-only.** Four kinds of index travel on the wire and sit in the MCU's
stored settings: a signal's position in the list, a group's part index (NIBP `sys`/`dia`/`map`),
a unit quantity's index, and a unit alternative's index. Reordering or removing any of them is
refused. The generated file records them in a `// wire:` line, and the rule is checked three
times:

| When | Compared with |
|---|---|
| Regenerating | the file on disk |
| Commit (pre-commit hook `safety-signal-table`) | the table at `HEAD` |
| CI | the table at the pull-request base, or at the commit before the push |

The second and third checks catch what the first cannot: a hand edit, or an output file deleted
before regenerating.

To renumber on purpose, raise `table_version` in `safety_signals.json`. That is wire-visible:
`TABLE_VERSION` and the catalog digest both change, so a host and an MCU built on either side
of the change raise the catalog-mismatch alarm instead of silently disagreeing.

**Clinical block.** The alarm core needs values the medical catalog does not carry: the
asystole and apnea times, the pause and confirm durations, host-watch times, and the priority
and text of every technical alarm. They live in the `clinical` block of
`safety_signals.json`, are compiled into `generated::TABLE`, and are covered by the catalog
digest. They are design values, not clinical decisions, until the block's `signoff` is filled
in by the catalog's signer; `CLINICAL_SIGNOFF` is false until then.

Alarm limits may carry hard bounds in the catalog
(`"hard": {"lo_min", "lo_max", "hi_min", "hi_max", "can_disable"}`). The catalog has none yet,
so every limit is currently fixed at its default. The generator never invents a clinical value.

## Tests

```bash
make test-safety-link                               # host tests, bare-metal build, no-panic clippy gate
cargo test --target host-tuple --test medical_gui_tests safety_link_parity
cd fuzz && cargo fuzz run safety_link_frame         # nightly in CI
```

# Safety Link Protocol (`nxsafe-link`) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the shared `no_std` crate that both the safety MCU and the NexusAI kernel will use to talk over the safety link: frame codec, CRC, authenticated handshake, message payloads, link state machine, generated signal table, display text and display token.

**Architecture:** One sans-IO library crate, `crates/nxsafe-link/`. It never touches hardware, a clock or an RNG: callers pass bytes, `now_ms` and a `Platform` (HMAC + nonce). Both ends run the same `Endpoint` type with a different `Role`. The signal table is generated from the existing medical catalog by a Python tool and committed, with a CI drift check.

**Tech Stack:** Rust 2021, `#![no_std]`, no `alloc`, no dependencies in the library; `hmac`/`sha2`/`hkdf` as dev-dependencies only; Python 3 for the generator; `cargo-fuzz` for the fuzz target.

**Spec:** `docs/superpowers/specs/2026-11-17-icu-monitor-safety-architecture-design.md` (§5.3 protocol, §5.4 failures, §5.7 catalog as single source, §7 shared-crate rules, §8 item 1). Evidence: `docs/research/icu-monitor-real-time-architecture/report.md`.

## Global Constraints

- Work in a git worktree (`git worktree add ~/OS-safety-link -b feat/safety-link`). The main checkout is shared with another session that has uncommitted edits; never commit from it.
- The library is `#![no_std]`, `#![forbid(unsafe_code)]`, uses `core` only, no `alloc`, no dependencies. It is Class C code: `#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::panic)]` on the library (tests exempt). No input may panic.
- `rust-version = "1.82"` in the crate manifest: a conservative floor so a Ferrocene release can build it. It must also build on the pinned 1.95. The exact Ferrocene release is recorded when the toolchain is installed in sub-project 2; adjust the floor then.
- All multi-byte wire fields are little-endian.
- No message type exists for pause, acknowledge or settings confirm. The host can only *propose* settings (spec §5.3 "no authority").
- Message types `0x1x` travel MCU→host only; `0x2x` host→MCU only. The endpoint rejects the wrong direction.
- Maximum frame is 648 bytes (5184 bits), so CRC-32C keeps Hamming distance 6 (holds to 5243 bits per Koopman's tables; cite and re-verify in the risk file).
- Strings on the wire are UTF-8, already display-ready, drawn verbatim by the host.
- Host tests run with `--target host-tuple` (the repo default target is `aarch64-unknown-none`).
- The signal list lives in `crates/nxsafe-link/safety_signals.json`, **not** under `.agents/nexusai/`: adding a file there changes the agentic seed and stales the KV seed.
- Do not edit `.agents/nexusai/medical/signals.json` or any `src/kernel/*.rs` file in this plan. Kernel integration is sub-project 3.
- License header/manifest: `GPL-2.0-only`, `publish = false`.

## Review Focus

1. **Time going backwards or jumping:** `now_ms` smaller than the last receive time must give `silent_for_ms == 0`, never underflow or a false "peer silent". (Task 4)
2. **Untagged `HELLO` while a session is up:** a forged or stray `HELLO` must not drop the established session; data frames keep flowing until a valid tagged `HELLO_FIN` completes the new handshake. (Task 4)
3. **Truncated, oversized and lying frames:** every prefix of a valid frame, a frame one byte too long, and a `payload_len` that disagrees with the real length return an error and never panic. (Tasks 1, 7)
4. **Bad text in payloads:** non-UTF-8 bytes, a text length running past the payload, or text over the cap is `BadPayload`; the host draws these strings verbatim. (Task 3)
5. **One side reboots mid-session:** frames recorded from the old session are rejected after the re-handshake, in both directions. (Task 4)

---

### Task 1: Crate scaffold, CRC-32C, frame codec

**Files:**
- Create: `crates/nxsafe-link/Cargo.toml`, `crates/nxsafe-link/src/lib.rs`, `crates/nxsafe-link/src/crc.rs`, `crates/nxsafe-link/src/frame.rs`
- Create: `crates/nxsafe-link/tests/frame_tests.rs`
- Modify: `Cargo.toml` (root `[dev-dependencies]`: add `nxsafe-link = { path = "crates/nxsafe-link" }`, which also makes it a workspace member), `Cargo.lock`
- Modify: `Makefile` (new target `test-safety-link`), `.github/workflows/ci.yml` (host-tests step, after line 114)

**Interfaces:**
- Produces:
  ```rust
  // crc.rs
  pub fn crc32c(parts: &[&[u8]]) -> u32;   // reflected, init 0xFFFF_FFFF, xorout 0xFFFF_FFFF
  // frame.rs
  pub const MAGIC: [u8; 2] = [0x4E, 0x58];
  pub const VERSION: u8 = 1;
  pub const HEADER_LEN: usize = 28;
  pub const TAG_LEN: usize = 16;
  pub const CRC_LEN: usize = 4;
  pub const MAX_PAYLOAD: usize = 600;
  pub const MAX_FRAME: usize = 648;
  pub const ADDR_MCU: u8 = 1;
  pub const ADDR_HOST: u8 = 2;
  pub struct Header { pub msg_type: u8, pub src: u8, pub dst: u8, pub tx_session: u32,
                      pub rx_session: u32, pub seq: u32, pub mcu_time_ms: u64 }
  pub struct RawFrame<'a> { pub header: Header, pub payload: &'a [u8], pub tag: [u8; TAG_LEN],
                            pub signed: &'a [u8] /* bytes 0..28+N, what the tag covers */ }
  pub fn encode(h: &Header, payload: &[u8], tag: &[u8; TAG_LEN], out: &mut [u8]) -> Result<usize, LinkError>;
  pub fn encode_unsigned(h: &Header, payload: &[u8], out: &mut [u8]) -> Result<usize, LinkError>; // header+payload only, returns 28+N
  pub fn decode(bytes: &[u8]) -> Result<RawFrame<'_>, LinkError>;
  // lib.rs
  pub enum LinkError { TooShort, TooLong, BadMagic, BadVersion, BadLength, BadCrc, WrongAddress,
      WrongDirection, UnknownType, NoSession, WrongSession, BadTag, Replay, BadPayload,
      BufferTooSmall, PayloadTooLarge, SeqExhausted, NotEstablished, WrongRole }
  ```
- Wire layout: `0 magic[2]` · `2 version` · `3 msg_type` · `4 src` · `5 dst` · `6 payload_len u16` · `8 tx_session u32` · `12 rx_session u32` · `16 seq u32` · `20 mcu_time_ms u64` · `28 payload[N]` · `tag[16]` · `crc32c u32` over everything before it.
- `decode` checks in this order: length ≥ 48 (`TooShort`), length ≤ 648 (`TooLong`), magic, version, CRC, then `payload_len + 48 == len` (`BadLength`).

- [ ] **Step 1: Write the failing tests** in `tests/frame_tests.rs`

```rust
use nxsafe_link::{crc::crc32c, frame::*, LinkError};

fn hdr() -> Header { Header { msg_type: 0x11, src: ADDR_MCU, dst: ADDR_HOST,
    tx_session: 0x1122_3344, rx_session: 0x5566_7788, seq: 7, mcu_time_ms: 0x0102_0304_0506_0708 } }

#[test] fn crc32c_check_value() { assert_eq!(crc32c(&[b"123456789"]), 0xE306_9283); }
#[test] fn crc32c_parts_equal_whole() { assert_eq!(crc32c(&[b"1234", b"56789"]), 0xE306_9283); }

#[test] fn round_trip() {
    let mut buf = [0u8; MAX_FRAME];
    let n = encode(&hdr(), b"abc", &[0xAA; TAG_LEN], &mut buf).unwrap();
    assert_eq!(n, 28 + 3 + 16 + 4);
    assert_eq!(&buf[..8], &[0x4E, 0x58, 1, 0x11, 1, 2, 3, 0]);
    let f = decode(&buf[..n]).unwrap();
    assert_eq!(f.header.seq, 7);
    assert_eq!(f.header.mcu_time_ms, 0x0102_0304_0506_0708);
    assert_eq!(f.payload, b"abc");
    assert_eq!(f.tag, [0xAA; TAG_LEN]);
    assert_eq!(f.signed, &buf[..31]);
}

#[test] fn every_prefix_and_bit_flip_is_rejected() {          // Review Focus 3
    let mut buf = [0u8; MAX_FRAME];
    let n = encode(&hdr(), &[0x5A; 40], &[0; TAG_LEN], &mut buf).unwrap();
    for len in 0..n { assert!(decode(&buf[..len]).is_err()); }
    for bit in 0..n * 8 {
        let mut b = buf; b[bit / 8] ^= 1 << (bit % 8);
        assert!(decode(&b[..n]).is_err(), "bit {bit}");
    }
}

#[test] fn limits() {
    let mut buf = [0u8; MAX_FRAME + 1];
    assert_eq!(encode(&hdr(), &[0; MAX_PAYLOAD + 1], &[0; TAG_LEN], &mut buf), Err(LinkError::PayloadTooLarge));
    assert_eq!(encode(&hdr(), b"abc", &[0; TAG_LEN], &mut buf[..10]), Err(LinkError::BufferTooSmall));
    assert_eq!(encode(&hdr(), &[0; MAX_PAYLOAD], &[0; TAG_LEN], &mut buf).unwrap(), MAX_FRAME);
    assert_eq!(decode(&[0u8; MAX_FRAME + 1]).unwrap_err(), LinkError::TooLong);
    assert_eq!(decode(&[0u8; 47]).unwrap_err(), LinkError::TooShort);
}
```

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link --test frame_tests` — expected: fails to compile (crate missing).
- [ ] **Step 3: Implement.** Manifest: `name = "nxsafe-link"`, `edition = "2021"`, `rust-version = "1.82"`, `license = "GPL-2.0-only"`, `publish = false`, no `[dependencies]`; `[dev-dependencies]` `hmac`, `sha2`, `hkdf` at the root's versions with `default-features = false`. `lib.rs` carries the crate attributes from Global Constraints and a header comment citing IEC 62304 §5.3.5 and the spec. CRC-32C is a bitwise or 256-entry `const` table implementation (reflected polynomial `0x82F6_3B78`).
- [ ] **Step 4: Run** the same command — expected: 5 passed. Then `cargo build -p nxsafe-link --target aarch64-unknown-none` — expected: builds.
- [ ] **Step 5: Wire the runners.** Makefile: `test-safety-link: ## host tests + bare-metal build of the safety-link crate` running `cargo test --locked --target $(HOST_TARGET_TRIPLE) -p nxsafe-link` and the aarch64 build (reuse the Makefile's existing host-triple variable; find it with `grep -n host-tuple Makefile`). CI: add `cargo test --locked --target "$HOST_TARGET" -p nxsafe-link` to the host-tests step.
- [ ] **Step 6: Commit** `safety link: nxsafe-link crate, CRC-32C, frame codec`.

---

### Task 2: Session key and frame tag

**Files:**
- Create: `crates/nxsafe-link/src/auth.rs`, `crates/nxsafe-link/tests/auth_tests.rs`, `crates/nxsafe-link/tests/common/mod.rs`

**Interfaces:**
- Produces:
  ```rust
  pub trait Platform {
      fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32];
      fn nonce(&mut self) -> [u8; 16];
  }
  pub const KDF_INFO: &[u8] = b"nxsafe-link v1 session";
  pub fn session_key<P: Platform>(p: &P, device_key: &[u8; 32], mcu_nonce: &[u8; 16], host_nonce: &[u8; 16]) -> [u8; 32];
  pub fn tag<P: Platform>(p: &P, key: &[u8; 32], signed: &[u8]) -> [u8; 16];   // first 16 bytes of HMAC
  pub fn ct_eq(a: &[u8], b: &[u8]) -> bool;                                   // constant time for equal lengths
  pub fn session_id(nonce: &[u8; 16]) -> u32;                                 // LE of nonce[0..4]
  ```
- `session_key` is HKDF-SHA-256 (RFC 5869) built on `Platform::hmac_sha256`: `salt = mcu_nonce || host_nonce`, `ikm = device_key`, `info = KDF_INFO`, 32 bytes out (one expand block).
- `tests/common/mod.rs` provides `pub struct TestPlatform { pub next_nonce: [u8; 16] }` implementing `Platform` with the `hmac`+`sha2` crates; `nonce()` returns `next_nonce` then increments its first byte. Later test files reuse it.

- [ ] **Step 1: Write the failing tests**

```rust
mod common; use common::TestPlatform;
use nxsafe_link::auth::*;

#[test] fn session_key_matches_hkdf_crate() {
    let p = TestPlatform { next_nonce: [0; 16] };
    let (dk, m, h) = ([0x0b; 32], [1u8; 16], [2u8; 16]);
    let mut salt = [0u8; 32]; salt[..16].copy_from_slice(&m); salt[16..].copy_from_slice(&h);
    let mut want = [0u8; 32];
    hkdf::Hkdf::<sha2::Sha256>::new(Some(&salt), &dk).expand(KDF_INFO, &mut want).unwrap();
    assert_eq!(session_key(&p, &dk, &m, &h), want);
}
#[test] fn key_depends_on_both_nonces_and_their_order() {
    let p = TestPlatform { next_nonce: [0; 16] };
    let k = session_key(&p, &[9; 32], &[1; 16], &[2; 16]);
    assert_ne!(k, session_key(&p, &[9; 32], &[2; 16], &[1; 16]));
    assert_ne!(k, session_key(&p, &[9; 32], &[1; 16], &[3; 16]));
    assert_ne!(k, session_key(&p, &[8; 32], &[1; 16], &[2; 16]));
}
#[test] fn tag_is_truncated_hmac() {
    let p = TestPlatform { next_nonce: [0; 16] };
    let full = p.hmac_sha256(&[7; 32], &[b"hello"]);
    assert_eq!(tag(&p, &[7; 32], b"hello"), full[..16]);
}
#[test] fn ct_eq_cases() {
    assert!(ct_eq(b"abcd", b"abcd")); assert!(!ct_eq(b"abcd", b"abce")); assert!(!ct_eq(b"abc", b"abcd"));
}
#[test] fn session_id_is_le_prefix() { assert_eq!(session_id(&[0x44, 0x33, 0x22, 0x11, 0,0,0,0,0,0,0,0,0,0,0,0]), 0x1122_3344); }
```

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link --test auth_tests` — expected: compile failure.
- [ ] **Step 3: Implement `auth.rs`.**
- [ ] **Step 4: Run** — expected: 5 passed.
- [ ] **Step 5: Commit** `safety link: HKDF session key and frame tag`.

---

### Task 3: Message payloads

**Files:**
- Create: `crates/nxsafe-link/src/msg.rs`, `crates/nxsafe-link/tests/msg_tests.rs`

**Interfaces:**
- Produces `MsgType` (`#[repr(u8)]`) with exactly these values, and `MsgType::from_u8(u8) -> Option<MsgType>`, `MsgType::from_mcu(self) -> bool`:

  | Value | Name | Direction |
  |---|---|---|
  | `0x01` `Hello` · `0x03` `HelloFin` | handshake | host→MCU |
  | `0x02` `HelloAck` · `0x04` `Nak` | handshake | MCU→host |
  | `0x10` `AlarmState` · `0x11` `Numerics` · `0x12` `Wave` · `0x13` `TechStatus` · `0x14` `SettingsEcho` | data | MCU→host |
  | `0x20` `Heartbeat` · `0x21` `SettingsPropose` · `0x22` `AiAdvisory` · `0x23` `TimeSync` | data | host→MCU |

- Payload layouts (caps in brackets). Each has `encode_*(…, out: &mut [u8]) -> Result<usize, LinkError>` and decodes through `pub fn decode(t: MsgType, payload: &[u8]) -> Result<Message<'_>, LinkError>`. Variable-length payloads decode to a borrowed view validated up front, with an `entries()` iterator that cannot fail.

  | Message | Layout |
  |---|---|
  | `Hello` | `proto u8`, `nonce[16]`, `fw_version u32` |
  | `HelloAck` | `proto u8`, `nonce[16]`, `fw_version u32`, `fw_hash[32]`, `catalog_digest[32]` |
  | `HelloFin` | `catalog_digest[32]` |
  | `Nak` | `reason u8` (1 `NoSession`, 2 `BadVersion`) |
  | `AlarmState` | `alarm_seq u32`, `audio_pause_remaining_s u16`, `total_active u8`, `count u8` [≤10], entries: `alarm_id u16`, `signal_idx u16` (`0xFFFF` none), `priority u8` (1 low, 2 medium, 3 high), `flags u8` (bit0 latched, bit1 acknowledged, bit2 technical), `onset_ms u64`, `text_len u8` [≤32], `text` |
  | `Numerics` | `block_seq u32`, `count u8` [≤16], entries: `signal_idx u16`, `part u8` (`0xFF` none), `quality u8` (0 ok, 1 stale, 2 disconnected, 3 lead-off, 4 invalid), `value_x10 i32`, `text_len u8` [≤12], `text`, `unit_len u8` [≤8], `unit` |
  | `Wave` | `first_sample_no u32`, `lsb_nv u32` (0 = arbitrary units), `fmt u8` (1 = i16, 2 = i24), `channels u8` [≤8], `n u8`, `signal_idx u16 × channels`, then `n × channels` interleaved samples. View has `sample(ch: u8, i: u8) -> Option<i32>` (sign-extended) |
  | `TechStatus` | `count u8` [≤32], entries: `code u16`, `signal_idx u16`, `active u8`. Codes: 1 lead-off, 2 sensor-off, 3 low-perfusion, 4 module-fault, 5 battery-low, 6 on-battery, 7 self-test-fail, 8 speaker-fail, 9 catalog-mismatch, 10 link-errors, 11 display-fail |
  | `SettingsEcho` | `settings_rev u32`, `staged u8` (0 none, 1 staged, 2 applied, 3 rejected, 4 timed-out), `proposal_id u32`, `reject_reason u8`, `page u8`, `pages u8`, `count u8` [≤64], entries: `SettingEntry` |
  | `SettingsPropose` | `proposal_id u32`, `count u8` [≤32], entries: `SettingEntry` |
  | `Heartbeat` | `rendered_alarm_seq u32`, `alarms_shown u8`, `rendered_block_seq u32`, `shown_mask u16`, `token u32`, `frame_counter u32` |
  | `AiAdvisory` | `advisory_id u32`, `model_id u16`, `model_ver u32`, `score_x1000 u16`, `inputs_hash[32]` |
  | `TimeSync` | `unix_ms u64` |

  `SettingEntry` = `signal_idx u16`, `part u8`, `field u8`, `value i32` (8 bytes). Fields for a signal: 1 lo-medium, 2 hi-medium, 3 lo-high, 4 hi-high, 5 delay-s, 6 enabled. `signal_idx 0xFFFF` = global: field 1 pause-duration-s, 2 min-volume. `signal_idx 0xFFFE` = unit choice: `part` is the quantity index, `value` the alt index (0 = base).
- Fixed-size payloads must match their length exactly; trailing bytes after the last entry of a variable payload are `BadPayload`.

- [ ] **Step 1: Write the failing tests** (one round-trip per message, plus these)

```rust
#[test] fn type_table_is_exactly_the_spec() {               // no pause / ack / confirm type exists
    let known: Vec<u8> = (0u8..=255).filter(|b| MsgType::from_u8(*b).is_some()).collect();
    assert_eq!(known, [0x01,0x02,0x03,0x04,0x10,0x11,0x12,0x13,0x14,0x20,0x21,0x22,0x23]);
}
#[test] fn direction_split() {
    for b in [0x02,0x04,0x10,0x11,0x12,0x13,0x14] { assert!(MsgType::from_u8(b).unwrap().from_mcu()); }
    for b in [0x01,0x03,0x20,0x21,0x22,0x23] { assert!(!MsgType::from_u8(b).unwrap().from_mcu()); }
}
#[test] fn alarm_state_round_trip() {
    let e = [AlarmEntry { alarm_id: 3, signal_idx: 7, priority: 3, flags: 0b001, onset_ms: 123_456, text: "ASYSTOLE" },
             AlarmEntry { alarm_id: 9, signal_idx: 0xFFFF, priority: 1, flags: 0b100, onset_ms: 5, text: "ECG LEADS OFF" }];
    let mut buf = [0u8; 600];
    let n = encode_alarm_state(42, 0, 2, &e, &mut buf).unwrap();
    let Message::AlarmState(a) = decode(MsgType::AlarmState, &buf[..n]).unwrap() else { panic!() };
    assert_eq!((a.alarm_seq, a.total_active), (42, 2));
    assert!(a.entries().eq(e.iter().copied()));
}
#[test] fn bad_text_is_rejected() {                         // Review Focus 4
    let mut buf = [0u8; 600];
    let e = [NumericEntry { signal_idx: 1, part: 0xFF, quality: 0, value_x10: 720, text: "72", unit: "bpm" }];
    let n = encode_numerics(1, &e, &mut buf).unwrap();
    let text_at = 4 + 1 + 2 + 1 + 1 + 4 + 1;                 // first text byte
    let mut bad = buf; bad[text_at] = 0xFF;                  // invalid UTF-8
    assert_eq!(decode(MsgType::Numerics, &bad[..n]).unwrap_err(), LinkError::BadPayload);
    let mut long = buf; long[text_at - 1] = 200;             // text_len past the payload
    assert_eq!(decode(MsgType::Numerics, &long[..n]).unwrap_err(), LinkError::BadPayload);
    assert_eq!(decode(MsgType::Numerics, &buf[..n + 1]).unwrap_err(), LinkError::BadPayload); // trailing byte
    let too_long = [NumericEntry { text: "1234567890123", ..e[0] }];
    assert_eq!(encode_numerics(1, &too_long, &mut buf), Err(LinkError::PayloadTooLarge));
}
#[test] fn caps_enforced() {
    let mut buf = [0u8; 600];
    let e = AlarmEntry { alarm_id: 1, signal_idx: 0, priority: 2, flags: 0, onset_ms: 0, text: "X" };
    assert_eq!(encode_alarm_state(1, 0, 11, &[e; 11], &mut buf), Err(LinkError::PayloadTooLarge));
    assert!(encode_alarm_state(1, 0, 11, &[e; 10], &mut buf).is_ok());   // total_active may exceed count
}
#[test] fn wave_samples_sign_extend() {
    let mut buf = [0u8; 600];
    let n = encode_wave(100, 286, 2, &[5, 6], &[-1, 2, 0x7F_FFFF, -0x80_0000], &mut buf).unwrap(); // 2 ch, 2 samples
    let Message::Wave(w) = decode(MsgType::Wave, &buf[..n]).unwrap() else { panic!() };
    assert_eq!((w.sample(0, 0), w.sample(1, 0), w.sample(0, 1), w.sample(1, 1)), (Some(-1), Some(2), Some(0x7F_FFFF), Some(-0x80_0000)));
    assert_eq!(w.sample(2, 0), None);
}
#[test] fn max_alarm_state_fits_a_frame() {
    let e = AlarmEntry { alarm_id: 1, signal_idx: 0, priority: 2, flags: 0, onset_ms: 0, text: "12345678901234567890123456789012" };
    assert!(encode_alarm_state(1, 0, 10, &[e; 10], &mut [0u8; 600]).unwrap() <= 600);
}
```

Signatures used above: `encode_alarm_state(alarm_seq: u32, audio_pause_remaining_s: u16, total_active: u8, entries: &[AlarmEntry<'_>], out)`, `encode_numerics(block_seq: u32, entries: &[NumericEntry<'_>], out)`, `encode_wave(first_sample_no: u32, lsb_nv: u32, fmt: u8, signals: &[u16], samples: &[i32], out)`. `AlarmEntry`, `NumericEntry`, `SettingEntry`, `TechEntry` are `Copy + PartialEq + Debug` structs with the fields in the layout table, text fields as `&'a str`.

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link --test msg_tests` — expected: compile failure.
- [ ] **Step 3: Implement `msg.rs`.** Use a small private cursor (`Reader`/`Writer` over a slice with checked `take`/`put`) so no indexing can panic.
- [ ] **Step 4: Run** — expected: all pass.
- [ ] **Step 5: Commit** `safety link: message payload codecs`.

---

### Task 4: Endpoint state machine

**Files:**
- Create: `crates/nxsafe-link/src/endpoint.rs`, `crates/nxsafe-link/tests/endpoint_tests.rs`

**Interfaces:**
- Consumes: `frame::{encode, encode_unsigned, decode, Header, …}`, `auth::{Platform, session_key, tag, ct_eq, session_id}`, `msg::{MsgType, Message, decode, encode_*}`, `generated::CATALOG_DIGEST` (Task 5; until then pass the digest in `Identity`).
- Produces:
  ```rust
  pub const HEARTBEAT_PERIOD_MS: u64 = 100;
  pub const ALARM_STATE_PERIOD_MS: u64 = 250;
  pub const PEER_SILENT_MS: u64 = 500;
  pub const DISPLAY_FAIL_MS: u64 = 2000;
  pub const HANDSHAKE_TIMEOUT_MS: u64 = 1000;
  pub enum Role { Mcu, Host }
  pub enum LinkState { Idle, Handshaking, Established }
  pub struct Identity { pub fw_version: u32, pub fw_hash: [u8; 32], pub catalog_digest: [u8; 32] }
  pub struct PeerInfo { pub fw_version: u32, pub fw_hash: [u8; 32], pub catalog_match: bool }
  pub struct LinkStats { pub crc_fail: u32, pub tag_fail: u32, pub replay: u32, pub wrong_session: u32,
                         pub malformed: u32, pub lost_frames: u32, pub handshakes: u32 }   // saturating
  pub enum Event<'a> {
      Reply { len: usize },                                  // send reply[..len]
      Established { peer: PeerInfo, reply_len: usize },
      Message { msg: Message<'a>, mcu_time_ms: u64, lost_before: u32 },
      PeerReset,                                             // host only: got Nak(NoSession); call start_handshake
  }
  impl<P: Platform> Endpoint<P> {
      pub fn new(role: Role, platform: P, device_key: [u8; 32], identity: Identity) -> Self;
      pub fn start_handshake(&mut self, now_ms: u64, out: &mut [u8]) -> Result<usize, LinkError>; // Host only, else WrongRole
      pub fn receive<'a>(&mut self, frame: &'a [u8], now_ms: u64, reply: &mut [u8]) -> Result<Event<'a>, LinkError>;
      pub fn send(&mut self, t: MsgType, payload: &[u8], now_ms: u64, out: &mut [u8]) -> Result<usize, LinkError>;
      pub fn poll(&mut self, now_ms: u64) -> LinkState;       // Host: Handshaking older than HANDSHAKE_TIMEOUT_MS -> Idle
      pub fn state(&self) -> LinkState;
      pub fn peer(&self) -> Option<PeerInfo>;
      pub fn silent_for_ms(&self, now_ms: u64) -> u64;        // since last valid tagged frame; saturating
      pub fn stats(&self) -> LinkStats;
  }
  ```
- Rules the tests pin:
  - **Handshake.** Host `Hello` (untagged: tag bytes zero, `rx_session` 0, `seq` 0). MCU answers `HelloAck` tagged under the new session key and stays on its *old* session, if any. Host verifies the tag, becomes `Established`, replies `HelloFin` tagged. MCU verifies `HelloFin`, then switches to the new session and becomes `Established`. Handshake frames use `seq` 0; data frames start at `seq` 1 in each direction.
  - **Receive checks, in order,** after `frame::decode`: `dst`/`src` match the role (`WrongAddress`); known type (`UnknownType`); direction (`WrongDirection`); for data frames: state `Established` (MCU replies untagged `Nak(NoSession)` and returns `Err(NoSession)` after writing the reply — expose the reply length through a `pub fn take_reply_len(&mut self) -> usize`), sessions match (`WrongSession`), tag (`BadTag`), `seq > last_rx_seq` (`Replay` otherwise; a gap is accepted and reported as `lost_before`), payload decode (`BadPayload`).
  - `mcu_time_ms` in host-sent frames echoes the last MCU time received.
  - `send` refuses a type the role may not send (`WrongDirection`), handshake types (`WrongDirection`), any type when not `Established` (`NotEstablished`), and `seq == u32::MAX` (`SeqExhausted`).
  - Every rejected frame increments exactly one `LinkStats` counter (`BadCrc` → `crc_fail`; `BadTag` → `tag_fail`; `Replay` → `replay`; `WrongSession`/`NoSession` → `wrong_session`; everything else → `malformed`).
  - A `Hello` with `proto != 1` gets `Nak(BadVersion)`.

- [ ] **Step 1: Write the failing tests.** Helper `pair()` builds a host and an MCU `Endpoint<TestPlatform>` with the same `device_key` and distinct nonces; helper `establish(&mut host, &mut mcu)` runs the three handshake frames at `now = 1000`.

```rust
#[test] fn handshake_establishes_both_ends() {
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    assert!(matches!(h.state(), LinkState::Established) && matches!(m.state(), LinkState::Established));
    assert!(h.peer().unwrap().catalog_match && m.peer().unwrap().catalog_match);
    assert_eq!(h.stats().handshakes, 1);
}
#[test] fn data_round_trip_and_direction() {
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    let (mut f, mut r, mut p) = ([0u8; 648], [0u8; 648], [0u8; 600]);
    let n = msg::encode_numerics(1, &[], &mut p).unwrap();
    let len = m.send(MsgType::Numerics, &p[..n], 1100, &mut f).unwrap();
    assert!(matches!(h.receive(&f[..len], 1101, &mut r), Ok(Event::Message { lost_before: 0, mcu_time_ms: 1100, .. })));
    assert_eq!(h.send(MsgType::Numerics, &p[..n], 1101, &mut f), Err(LinkError::WrongDirection));
    assert_eq!(m.send(MsgType::Hello, &[], 1101, &mut f), Err(LinkError::WrongDirection));
}
#[test] fn replay_and_gap() {
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    let frames = send_n_alarm_states(&mut m, 3);                       // seq 1, 2, 3
    let mut r = [0u8; 648];
    assert!(h.receive(&frames[0], 1200, &mut r).is_ok());
    assert!(matches!(h.receive(&frames[2], 1201, &mut r), Ok(Event::Message { lost_before: 1, .. })));
    assert_eq!(h.receive(&frames[1], 1202, &mut r).unwrap_err(), LinkError::Replay);
    assert_eq!(h.receive(&frames[2], 1203, &mut r).unwrap_err(), LinkError::Replay);
    assert_eq!((h.stats().replay, h.stats().lost_frames), (2, 1));
}
#[test] fn wrong_key_fails_handshake() {
    let (mut h, mut m) = pair_with_keys([1; 32], [2; 32]);
    let (mut a, mut b) = ([0u8; 648], [0u8; 648]);
    let n = h.start_handshake(1000, &mut a).unwrap();
    let Ok(Event::Reply { len }) = m.receive(&a[..n], 1000, &mut b) else { panic!() };
    assert_eq!(h.receive(&b[..len], 1001, &mut a).unwrap_err(), LinkError::BadTag);
    assert!(!matches!(h.state(), LinkState::Established));
}
#[test] fn forged_hello_does_not_drop_session() {                      // Review Focus 2
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    let (mut rogue, _) = pair_with_keys([0xEE; 32], [0xEE; 32]);
    let (mut a, mut r, mut f) = ([0u8; 648], [0u8; 648], [0u8; 648]);
    let n = rogue.start_handshake(2000, &mut a).unwrap();
    let _ = m.receive(&a[..n], 2000, &mut r);                          // MCU answers, keeps old session
    let len = h.send(MsgType::TimeSync, &8u64.to_le_bytes(), 2001, &mut f).unwrap();
    assert!(matches!(m.receive(&f[..len], 2002, &mut r), Ok(Event::Message { .. })));
    assert!(matches!(m.state(), LinkState::Established));
}
#[test] fn mcu_reboot_forces_rehandshake_and_old_frames_die() {        // Review Focus 5
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    let old_from_mcu = send_n_alarm_states(&mut m, 1).remove(0);
    let old_from_host = host_heartbeat(&mut h, 1300);
    let mut m2 = fresh_mcu();                                          // reboot: new nonce, no session
    let (mut r, mut a) = ([0u8; 648], [0u8; 648]);
    assert_eq!(m2.receive(&old_from_host, 1400, &mut r).unwrap_err(), LinkError::NoSession);
    let nak_len = m2.take_reply_len(); assert!(nak_len > 0);
    assert!(matches!(h.receive(&r[..nak_len], 1401, &mut a), Ok(Event::PeerReset)));
    establish(&mut h, &mut m2);
    assert_eq!(h.receive(&old_from_mcu, 1500, &mut a).unwrap_err(), LinkError::WrongSession);
    assert_eq!(m2.receive(&old_from_host, 1500, &mut r).unwrap_err(), LinkError::WrongSession);
}
#[test] fn silence_is_saturating() {                                   // Review Focus 1
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);            // last valid rx at 1000
    assert_eq!(m.silent_for_ms(1600), 600);
    assert!(m.silent_for_ms(1600) > PEER_SILENT_MS);
    assert_eq!(m.silent_for_ms(10), 0);                                // clock went backwards
    assert_eq!(m.silent_for_ms(u64::MAX), u64::MAX - 1000);
}
#[test] fn handshake_times_out_on_host() {
    let (mut h, _m) = pair(); let mut a = [0u8; 648];
    h.start_handshake(1000, &mut a).unwrap();
    assert!(matches!(h.poll(1999), LinkState::Handshaking));
    assert!(matches!(h.poll(2001), LinkState::Idle));
}
#[test] fn catalog_mismatch_still_establishes() {
    let (mut h, mut m) = pair_with_digests([1; 32], [2; 32]); establish(&mut h, &mut m);
    assert!(!h.peer().unwrap().catalog_match && !m.peer().unwrap().catalog_match);
}
#[test] fn counters_classify_rejections() {
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    let mut f = send_n_alarm_states(&mut m, 1).remove(0); let mut r = [0u8; 648];
    let last = f.len() - 1; f[last] ^= 1;                              // CRC byte
    assert_eq!(h.receive(&f, 1200, &mut r).unwrap_err(), LinkError::BadCrc);
    let g = retag_with_wrong_key(send_n_alarm_states(&mut m, 1).remove(0));   // valid CRC, bad tag
    assert_eq!(h.receive(&g, 1201, &mut r).unwrap_err(), LinkError::BadTag);
    assert_eq!((h.stats().crc_fail, h.stats().tag_fail), (1, 1));
}
#[test] fn seq_exhaustion_is_an_error() {
    let (mut h, mut m) = pair(); establish(&mut h, &mut m);
    m.force_tx_seq_for_test(u32::MAX - 1);                             // #[doc(hidden)] pub fn
    let mut f = [0u8; 648];
    assert!(m.send(MsgType::TechStatus, &[0], 1100, &mut f).is_ok());
    assert_eq!(m.send(MsgType::TechStatus, &[0], 1101, &mut f), Err(LinkError::SeqExhausted));
}
```

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link --test endpoint_tests` — expected: compile failure.
- [ ] **Step 3: Implement `endpoint.rs`.** Keep the pending session (key, both nonces) separate from the active one so the MCU can hold both during a handshake.
- [ ] **Step 4: Run** — expected: all pass.
- [ ] **Step 5: Commit** `safety link: endpoint handshake, sequence and session state machine`.

---

### Task 5: Signal table generated from the medical catalog

**Files:**
- Create: `crates/nxsafe-link/safety_signals.json`, `tools/gen_safety_signal_table.py`, `crates/nxsafe-link/src/table.rs`, `crates/nxsafe-link/src/generated.rs` (tool output, committed), `crates/nxsafe-link/tests/table_tests.rs`, `tests/python/test_gen_safety_signal_table.py`
- Modify: `Makefile` (`gen-safety-table`, `lint-safety-table`), `.github/workflows/ci.yml` (run the `--check`), `crates/nxsafe-link/src/endpoint.rs` tests' default digest → `generated::CATALOG_DIGEST`

**Interfaces:**
- `safety_signals.json`: `{"table_version": 1, "signals": ["ecg_i","ecg_ii","ecg_iii","ecg_avr","ecg_avl","ecg_avf","ecg_v1","hr","pleth","spo2","pr","pi","resp_wave","rr","nibp","temp_core"]}`. A signal's index on the wire is its position here. The list is **append-only**; the tool refuses a reorder or removal against the committed `generated.rs` unless `--allow-renumber` is passed.
- Tool: `tools/gen_safety_signal_table.py [--check] [--allow-renumber]` reads `.agents/nexusai/medical/signals.json`, `.agents/nexusai/medical/units.json` and the list, writes `generated.rs`. `--check` exits 1 with a diff summary when the committed file is stale. Unknown signal id, a `placeholder: true` signal, or more than 16 numeric values (numerics + group parts) is an error.
- Values are stored ×10 as integers, rounded half away from zero (the rule `medical_catalog` uses). `stale_ms` defaults to 3000 (`medical_catalog::DEFAULT_STALE_MS`).
- `CATALOG_DIGEST` = SHA-256 of `json.dumps({"table_version": 1, "signals": [<selected catalog entries, list order>], "quantities": {<only quantities those signals use>}}, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")`.
- **Hard bounds:** the tool reads an optional per-limit object `"hard": {"lo_min", "lo_max", "hi_min", "hi_max", "can_disable"}`. The catalog has none today. When absent, the limit is **not adjustable**: bounds equal the default limit and `can_disable` is false. No clinical value is invented here; the catalog's signer adds them later.
- Produces:
  ```rust
  // table.rs
  pub enum Kind { Numeric, Wave, Group }
  pub enum Priority { Low = 1, Medium = 2, High = 3 }
  pub struct HardBounds { pub lo_min_x10: i32, pub lo_max_x10: i32, pub hi_min_x10: i32, pub hi_max_x10: i32, pub can_disable: bool }
  pub struct LimitDef { pub part: u8 /* 0xFF none */, pub prio: Priority, pub lo_x10: Option<i32>, pub hi_x10: Option<i32>, pub hard: HardBounds }
  pub struct AltDef { pub label: &'static str, pub num: i64, pub den: i64, pub add_x10: i32, pub digits: u8 }
  pub struct QuantityDef { pub name: &'static str, pub base: &'static str, pub alts: &'static [AltDef] }
  pub struct SignalDef { pub id: &'static str, pub kind: Kind, pub label: &'static str, pub unit: &'static str,
      pub digits: u8, pub rate_hz: u16, pub quantity: u8 /* 0xFF none */, pub parts: &'static [&'static str],
      pub limits: &'static [LimitDef], pub stale_ms: u32 }
  pub fn signal(idx: u16) -> Option<&'static SignalDef>;
  pub fn index_of(id: &str) -> Option<u16>;
  // generated.rs
  pub const TABLE_VERSION: u32 = 1;
  pub const CATALOG_DIGEST: [u8; 32];
  pub static SIGNALS: [SignalDef; 16];
  pub static QUANTITIES: [QuantityDef; 2];   // pressure, temperature
  ```
  `generated.rs` starts with `// @generated by tools/gen_safety_signal_table.py — do not edit.`

- [ ] **Step 1: Write the failing tests**

```rust
// crates/nxsafe-link/tests/table_tests.rs
use nxsafe_link::{generated::*, table::*};
#[test] fn indices_are_the_list_order() {
    assert_eq!(index_of("ecg_i"), Some(0)); assert_eq!(index_of("hr"), Some(7));
    assert_eq!(index_of("temp_core"), Some(15)); assert_eq!(index_of("pip"), None);
    assert!(signal(16).is_none());
}
#[test] fn catalog_values_carried_over() {
    let hr = signal(7).unwrap();
    assert_eq!((hr.unit, hr.digits, hr.stale_ms), ("bpm", 0, 3000));
    assert_eq!((hr.limits[0].lo_x10, hr.limits[0].hi_x10), (Some(500), Some(1200)));
    let spo2 = signal(index_of("spo2").unwrap()).unwrap();
    assert_eq!(spo2.limits.len(), 2);
    assert_eq!((spo2.limits[1].lo_x10, spo2.limits[1].hi_x10), (Some(850), None));
    let nibp = signal(index_of("nibp").unwrap()).unwrap();
    assert_eq!((nibp.parts, nibp.stale_ms), (&["sys", "dia", "map"][..], 600_000));
    assert_eq!(nibp.limits[1].part, 2);                                   // "map"
    assert_eq!(signal(1).unwrap().rate_hz, 250);
    let t = signal(15).unwrap();
    assert_eq!(QUANTITIES[t.quantity as usize].name, "temperature");
    assert_eq!((t.limits[0].lo_x10, t.limits[0].hi_x10), (Some(360), Some(380)));
}
#[test] fn limits_without_hard_bounds_are_fixed() {
    let l = &signal(7).unwrap().limits[0];
    assert_eq!((l.hard.lo_min_x10, l.hard.lo_max_x10, l.hard.hi_min_x10, l.hard.hi_max_x10, l.hard.can_disable),
               (500, 500, 1200, 1200, false));
}
```
```python
# tests/python/test_gen_safety_signal_table.py — runs the tool on temp copies
def test_check_passes_on_committed_tree(): ...          # `--check` exits 0
def test_check_fails_when_catalog_limit_changes(): ...  # hr hi 120 -> 130 in a temp catalog: exit 1, digest differs
def test_reorder_refused_without_flag(): ...            # swap two ids in the list: exit != 0, message names --allow-renumber
def test_append_allowed(): ...                          # append "temp_skin": succeeds, indices 0..15 unchanged
def test_unknown_and_placeholder_ids_rejected(): ...
def test_hard_bounds_read_when_present(): ...           # temp catalog with "hard" on hr: values appear x10
```
The tool takes `--catalog`, `--units`, `--list`, `--out` path options (defaulting to the repo paths) so the Python tests can point it at temp files.

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link --test table_tests` and `.venv/bin/python3 -m pytest tests/python/test_gen_safety_signal_table.py -q` (fall back to `python3`) — expected: both fail.
- [ ] **Step 3: Implement** the tool, run it to produce `generated.rs`, write `table.rs`.
- [ ] **Step 4: Run** both commands again — expected: pass. Run `python3 tools/gen_safety_signal_table.py --check` — expected: exit 0.
- [ ] **Step 5: Wire** `make gen-safety-table` (runs the tool) and `make lint-safety-table` (`--check`), and add the check to CI next to the UCF drift check.
- [ ] **Step 6: Commit** `safety link: signal table generated from the medical catalog, drift check`.

---

### Task 6: Display text and display token

**Files:**
- Create: `crates/nxsafe-link/src/text.rs`, `crates/nxsafe-link/src/token.rs`, `crates/nxsafe-link/tests/text_token_tests.rs`
- Modify: `tests/medical_gui_tests.rs` (append one parity module at the end of the file; it already mounts the real `vitals_bus` and `medical_units`)

**Interfaces:**
- Consumes: `table::AltDef`, `msg::{AlarmEntry, NumericEntry}`, `crc::crc32c`.
- Produces:
  ```rust
  // text.rs — no-alloc ports; behaviour must equal the kernel leaves bit for bit
  pub fn fmt_x10<'a>(v_x10: i32, digits: u8, out: &'a mut [u8; 16]) -> &'a str;   // = vitals_bus::fmt_x10 (src/kernel/vitals_bus.rs:427)
  pub fn convert(v_x10: i32, alt: &AltDef) -> i32;                                // = medical_units::UnitView::convert (src/kernel/medical_units.rs:320)
  pub fn display_safe<'a>(s: &str, out: &'a mut [u8; 16]) -> &'a str;             // = vitals_bus::display_safe (src/kernel/vitals_bus.rs:810); truncates at a char boundary
  // token.rs
  pub fn display_token(alarms: &[AlarmEntry<'_>], alarms_shown: u8, numerics: &[NumericEntry<'_>], shown_mask: u16) -> u32;
  ```
- Token definition: CRC-32C over, for each of the first `alarms_shown` alarms in order, `0xA1, alarm_id LE, text bytes, 0x00`; then for each numeric entry `i` with bit `i` set in `shown_mask`, in entry order, `0xB1, signal_idx LE, part, text bytes, 0x00, unit bytes, 0x00`. `alarms_shown` larger than the slice is clamped. The MCU computes it over what it sent; the host over the strings it handed to the renderer.

- [ ] **Step 1: Write the failing tests**

```rust
// crates/nxsafe-link/tests/text_token_tests.rs
#[test] fn fmt_cases() {
    let mut b = [0u8; 16];
    for (v, d, want) in [(725, 0, "73"), (-725, 0, "-73"), (-4, 0, "0"), (368, 1, "36.8"), (-5, 1, "-0.5"),
                         (368, 2, "36.80"), (i32::MIN, 1, "-214748364.8"), (i32::MAX, 0, "214748365")] {
        assert_eq!(fmt_x10(v, d, &mut b), want);
    }
}
#[test] fn token_depends_on_what_was_shown() {
    let a = [AlarmEntry { alarm_id: 3, signal_idx: 7, priority: 3, flags: 0, onset_ms: 0, text: "ASYSTOLE" },
             AlarmEntry { alarm_id: 4, signal_idx: 9, priority: 2, flags: 0, onset_ms: 0, text: "SpO2 LOW 86 < 90" }];
    let n = [NumericEntry { signal_idx: 7, part: 0xFF, quality: 0, value_x10: 720, text: "72", unit: "bpm" },
             NumericEntry { signal_idx: 9, part: 0xFF, quality: 0, value_x10: 970, text: "97", unit: "%" }];
    let t = display_token(&a, 2, &n, 0b11);
    assert_ne!(t, display_token(&a, 1, &n, 0b11));           // one alarm did not fit
    assert_ne!(t, display_token(&a, 2, &n, 0b01));           // one numeric not drawn
    let mut n2 = n; n2[0].text = "73";
    assert_ne!(t, display_token(&a, 2, &n2, 0b11));          // a different string was drawn
    let mut n3 = n; n3[0].value_x10 = 999;                   // value_x10 is not part of the token
    assert_eq!(t, display_token(&a, 2, &n3, 0b11));
    assert_eq!(display_token(&a, 9, &n, 0b11), t);           // clamped
    // field boundaries are unambiguous
    let x = [NumericEntry { text: "7", unit: "2bpm", ..n[0] }];
    assert_ne!(display_token(&[], 0, &n[..1], 1), display_token(&[], 0, &x, 1));
}
```
```rust
// appended to tests/medical_gui_tests.rs
mod safety_link_parity {
    use super::{medical_units, vitals_bus};
    use nxsafe_link::{generated::QUANTITIES, text};
    #[test] fn fmt_x10_matches_kernel() {
        let mut b = [0u8; 16];
        for d in 0..=3u8 { for v in (-30_000..=30_000).chain([i32::MIN, i32::MAX, i32::MIN + 1]) {
            assert_eq!(text::fmt_x10(v, d, &mut b), vitals_bus::fmt_x10(v, d), "v={v} d={d}");
        } }
    }
    #[test] fn convert_matches_kernel() {
        // load the real units.json + signals.json as the other tests in this file do, build the
        // kPa and °F `UnitView`s, and compare `view.convert(v)` with
        // `text::convert(v, &QUANTITIES[q].alts[0])` for v in -30_000..=30_000 and both quantities.
    }
    #[test] fn display_safe_matches_kernel() {
        let mut b = [0u8; 16];
        for s in ["°C", "°F", "µV", "μmol/L", "mL·min", "mmHg", "bpm", "%"] {
            assert_eq!(text::display_safe(s, &mut b), vitals_bus::display_safe(s));
        }
    }
}
```
For `convert_matches_kernel`, follow the catalog/units loading the existing tests in the file use (search it for `units.json`).

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link --test text_token_tests` and `cargo test --target host-tuple --test medical_gui_tests safety_link_parity` — expected: compile failures.
- [ ] **Step 3: Implement `text.rs` and `token.rs`.** Read the three kernel functions first and port their arithmetic exactly, including rounding and widening. `fmt_x10` supports `digits` 0..=3 (the catalog uses 0 and 1); a larger value is treated as 3 so the 16-byte buffer can never overflow.
- [ ] **Step 4: Run** both commands — expected: pass.
- [ ] **Step 5: Commit** `safety link: MCU-side display text and display token, parity with the kernel leaves`.

---

### Task 7: Fuzz target, lint gates, documentation

**Files:**
- Create: `fuzz/fuzz_targets/safety_link_frame.rs`, `docs/architecture/safety-link-protocol.md`
- Modify: `fuzz/Cargo.toml` (dependency `nxsafe-link = { path = "../crates/nxsafe-link" }`, `hmac`, a `[[bin]]` entry like the others), `.github/workflows/fuzz-nightly.yml` (add the target to the list), `AGENTS.md` (repository layout: one entry for `crates/nxsafe-link/` and the tool; testing list: `make test-safety-link`), `Makefile` (`test-safety-link` also runs clippy)

**Interfaces:**
- Consumes: everything above.
- Fuzz target: split the input at each little-endian `u16` length prefix into frames. Feed each to an established host endpoint and an established MCU endpoint (fixed key, fixed nonces, real HMAC), and feed each chunk to `msg::decode` under every `MsgType`. Feed every reply the endpoints produce back to the other side. Nothing may panic; on `Event::Message`, iterate every entry and call `Wave::sample` over its full range.

- [ ] **Step 1: Add the truncation sweep** to `crates/nxsafe-link/tests/endpoint_tests.rs` (Review Focus 3, at the endpoint level)

```rust
#[test] fn garbage_never_panics_or_establishes() {
    let (mut h, mut m) = pair(); let mut r = [0u8; 648];
    let mut x: u32 = 0x1234_5678;
    for _ in 0..20_000 {
        let mut f = [0u8; 700];
        for b in f.iter_mut() { x ^= x << 13; x ^= x >> 17; x ^= x << 5; *b = x as u8; }
        let len = (x as usize) % 700;
        let _ = h.receive(&f[..len], 1, &mut r);
        let _ = m.receive(&f[..len], 1, &mut r);
    }
    assert!(matches!(h.state(), LinkState::Idle) && matches!(m.state(), LinkState::Idle));
}
```

- [ ] **Step 2: Run** `cargo test --target host-tuple -p nxsafe-link` — expected: all pass (fix any panic the sweep finds).
- [ ] **Step 3: Write the fuzz target** and run `cd fuzz && cargo +nightly fuzz run safety_link_frame -- -max_total_time=120` — expected: no crash. If `cargo-fuzz` is not installed, run `cargo check --manifest-path fuzz/Cargo.toml --bin safety_link_frame` and say in the commit message that the fuzz run was not executed.
- [ ] **Step 4: Lint gates.** `cargo clippy -p nxsafe-link --target aarch64-unknown-none -- -D warnings` and `cargo clippy -p nxsafe-link --target host-tuple --tests -- -D clippy::correctness` — expected: clean. `cargo fmt --check`. `python3 tools/ci/check_tree_hygiene.py` — expected: pass. `cargo deny check` if installed.
- [ ] **Step 5: Write `docs/architecture/safety-link-protocol.md`:** the frame layout table, the message table with layouts, the handshake sequence, the receive check order, the constants, what the tag does and does not protect against (it does not stop a compromised host; authority rules do), and how to regenerate the signal table. Add the AGENTS.md entries.
- [ ] **Step 6: Final run** `make test-safety-link lint-safety-table` and `cargo test --target host-tuple --test medical_gui_tests` — expected: pass.
- [ ] **Step 7: Commit** `safety link: fuzz target, lint gates, protocol reference`.

---

## Not in this plan

- The MCU firmware and its alarm engine (sub-project 2), including enforcement of the hard bounds the table carries and the policy for which numerics must be shown.
- Kernel integration: link service, `Origin::Device` producer, kernel `Platform` over `cpufeatures::hmac_sha256`, audit action 36 (sub-project 3).
- SPI framing and the DRDY line (transport, sub-projects 2 and 3).
- Clinical hard-bound values in `signals.json` (needs the catalog signer).
- Choosing and recording the Ferrocene release (sub-project 2).

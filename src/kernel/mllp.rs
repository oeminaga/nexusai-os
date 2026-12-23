//! MLLP — Minimal Lower Layer Protocol framing for HL7 v2 over TCP.
//!
//! MLLP is the standard TCP transport for HL7 v2 messages in hospital
//! information systems (HIS/LIS/RIS).  It wraps each HL7 message in a
//! 3-byte envelope:
//!
//! ```text
//!   SB  <HL7 data bytes>  EB  CR
//!   0x0B  …               0x1C  0x0D
//! ```
//!
//! where:
//! - **SB** (Start Block)  = 0x0B  (ASCII Vertical Tab)
//! - **EB** (End Block)    = 0x1C  (ASCII File Separator)
//! - **CR** (Carriage Ret) = 0x0D
//!
//! References: HL7 MLLP v2 specification; IHE ITI TF-2 §C.2.
//!
//! This module is `no_std + alloc` and provides:
//! - `mllp_wrap`     — frame an HL7 payload for TCP send
//! - `mllp_unwrap`   — extract an HL7 payload from a receive buffer
//! - `mllp_ack`      — generate an MSA-level Application Acknowledgement
//! - `mllp_nack`     — generate an Application Error acknowledgement
//! - `MllpDecoder`   — stateful streaming decoder for incremental TCP reads
//!
//! # HIPAA / PHI WARNING
//!
//! MLLP framing exposes PHI on the wire. HL7 v2 messages transported over
//! MLLP routinely carry patient identifiers, demographics, observations and
//! other PHI in the clear. **Callers MUST wrap MLLP in TLS in HIPAA mode.**
//!
//! Use [`require_tls_in_hipaa()`] to assert this gate at the listener
//! entry point (and at any code path that opens an outbound MLLP socket).
//! The framing primitives in this module deliberately do NOT enforce the
//! gate themselves — that would break legitimate loopback / test usage —
//! so the listener layer is the responsible enforcement point.  That
//! layer exists: `mllpd.rs` (feature `mllp`) is a TLS-1.3-only, mTLS-
//! mandatory MLLP listener on port 2575 with no plaintext code path, and
//! it consumes this gate in `mllpd::init()`.

extern crate alloc;
use alloc::vec::Vec;

// ─── Wire constants ─────────────────────────────────────────────────────────

/// MLLP Start Block byte.
pub const MLLP_SB: u8 = 0x0B;
/// MLLP End Block byte.
pub const MLLP_EB: u8 = 0x1C;
/// MLLP trailing Carriage Return.
pub const MLLP_CR: u8 = 0x0D;

/// Maximum HL7 message size accepted by the decoder (4 MiB).
/// Oversized frames are rejected to prevent memory exhaustion.
pub const MLLP_MAX_MESSAGE_BYTES: usize = 4 * 1024 * 1024;

/// What is kept of a message over that size: enough for its MSH segment, so
/// that the refusal can name the message.
const MLLP_HEAD_BYTES: usize = 1024;

// ─── Errors ──────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MllpError {
    /// Kernel wall clock unset (UCF TIME-001): an ACK's MSH-7 must be real
    /// time, so no ACK is built (medical-protocols-compliance-01).
    ClockUnset,
    /// Received buffer does not begin with SB (0x0B).
    MissingSB,
    /// EB+CR terminator not found in buffer — need more data.
    Incomplete,
    /// Message exceeds `MLLP_MAX_MESSAGE_BYTES`.
    MessageTooLarge,
    /// EB was not followed immediately by CR.
    MalformedTerminator,
    /// Input length exceeds the MLLP size budget at framing time.
    Oversize,
    /// Allocator could not satisfy the request (heap pressure / fragmentation).
    /// Callers SHOULD close the offending TCP connection.
    Oom,
    /// HIPAA strict mode is on but the listener / sender is plaintext MLLP.
    /// MLLP carries PHI, so it MUST be wrapped in TLS when HIPAA mode is on.
    HipaaPlaintextBlocked,
}

// ─── Framing helpers ─────────────────────────────────────────────────────────

/// Wrap a raw HL7 message in an MLLP envelope.
///
/// The returned bytes are ready to send over a TCP socket.
///
/// ```text
/// output = [SB] + hl7_bytes + [EB, CR]
/// ```
///
/// Returns:
/// - `Err(MllpError::Oversize)` if `hl7_bytes.len() > MLLP_MAX_MESSAGE_BYTES`
///   (also guards against the `len + 3` overflow on `usize::MAX`-near input).
/// - `Err(MllpError::Oom)` if the allocator cannot reserve the required bytes.
/// - `Ok(Vec<u8>)` otherwise.
///
/// This function never panics. The previous `Vec::with_capacity(len + 3)` form
/// could overflow and could panic on allocation failure; the new form uses
/// `try_reserve_exact` and a bounded length pre-check.
pub fn mllp_wrap(hl7_bytes: &[u8]) -> Result<Vec<u8>, MllpError> {
    if hl7_bytes.len() > MLLP_MAX_MESSAGE_BYTES {
        return Err(MllpError::Oversize);
    }
    // hl7_bytes.len() <= MLLP_MAX_MESSAGE_BYTES (4 MiB) — the +3 cannot overflow.
    let needed = hl7_bytes.len() + 3;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(needed).map_err(|_| MllpError::Oom)?;
    out.push(MLLP_SB);
    out.extend_from_slice(hl7_bytes);
    out.push(MLLP_EB);
    out.push(MLLP_CR);
    Ok(out)
}

/// Extract one HL7 message from a raw TCP receive buffer.
///
/// Returns `Ok((payload_slice, consumed))` where `consumed` is the number of
/// bytes from `buf` that belong to this message (including SB, EB, CR).
/// The caller must advance its receive buffer by `consumed`.
///
/// Returns `Err(MllpError::Incomplete)` when more data is needed.
pub fn mllp_unwrap(buf: &[u8]) -> Result<(&[u8], usize), MllpError> {
    if buf.is_empty() || buf[0] != MLLP_SB {
        return Err(MllpError::MissingSB);
    }
    // Scan for EB (skip position 0 which is SB)
    let payload_start = 1;
    let mut eb_pos = None;
    for i in payload_start..buf.len() {
        if buf[i] == MLLP_EB {
            eb_pos = Some(i);
            break;
        }
    }
    let eb = match eb_pos {
        Some(p) => p,
        None => {
            if buf.len() > MLLP_MAX_MESSAGE_BYTES + 3 {
                return Err(MllpError::MessageTooLarge);
            }
            return Err(MllpError::Incomplete);
        }
    };
    // EB must be followed by CR
    if eb + 1 >= buf.len() {
        return Err(MllpError::Incomplete);
    }
    if buf[eb + 1] != MLLP_CR {
        return Err(MllpError::MalformedTerminator);
    }
    let payload = &buf[payload_start..eb];
    if payload.len() > MLLP_MAX_MESSAGE_BYTES {
        return Err(MllpError::MessageTooLarge);
    }
    let consumed = eb + 2; // SB + payload + EB + CR
    Ok((payload, consumed))
}

// ─── Application Acknowledgements ────────────────────────────────────────────

/// ACK code (MSA-1) for HL7 Application Acknowledgements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckCode {
    /// AA — Application Accept.
    ApplicationAccept,
    /// AE — Application Error.
    ApplicationError,
    /// AR — Application Reject.
    ApplicationReject,
}

impl AckCode {
    fn as_str(self) -> &'static str {
        match self {
            AckCode::ApplicationAccept => "AA",
            AckCode::ApplicationError => "AE",
            AckCode::ApplicationReject => "AR",
        }
    }
}

/// Parameters for building an HL7 v2 ACK message.
pub struct AckParams<'a> {
    /// MSH-3 of the ACK (this application's name).
    pub sending_app: &'a str,
    /// MSH-4 of the ACK (this facility).
    pub sending_facility: &'a str,
    /// MSH-5 — receiving app (= MSH-3 of original message).
    pub receiving_app: &'a str,
    /// MSH-6 — receiving facility (= MSH-4 of original message).
    pub recv_facility: &'a str,
    /// Unique ID for this ACK message (MSH-10).
    pub msg_control_id: &'a str,
    /// MSA-2: control ID copied from the original message's MSH-10.
    pub orig_control_id: &'a str,
    /// MSA-1 acknowledge code.
    pub ack_code: AckCode,
    /// Optional MSA-3 text description (max 80 chars; silently truncated).
    ///
    /// **PHI WARNING**: this field is echoed verbatim (after HL7 escaping)
    /// into the ACK message. Callers MUST NOT forward parser exception text
    /// or any byte derived from the inbound payload here — doing so would
    /// leak PHI fragments such as patient identifiers, MRNs or names into
    /// the ACK channel. Use a fixed, audit-approved string only.
    pub text: Option<&'a str>,
}

/// Build an HL7 v2.5.1 `ACK` message (without MLLP framing).
///
/// Use `mllp_wrap(build_ack(...))` for TCP delivery.
///
/// **PHI WARNING**: `AckParams::text` is echoed (after HL7 escaping) into
/// MSA-3. Callers MUST NOT pass parser exception text, payload-derived
/// strings, or any byte that originated from the inbound message — that
/// leaks PHI into the ACK channel. Use a fixed audit-approved string only.
/// The implementation defensively truncates to 80 bytes on a UTF-8
/// character boundary, but cannot detect PHI in already-derived strings.
pub fn build_ack_at(p: &AckParams<'_>, now_unix: u64) -> Vec<u8> {
    let mut out = Vec::new();

    // ── MSH ──────────────────────────────────────────────────────────────────
    out.extend_from_slice(b"MSH|^~\\&|");
    write_hl7_escaped(&mut out, p.sending_app);
    out.push(b'|');
    write_hl7_escaped(&mut out, p.sending_facility);
    out.push(b'|');
    write_hl7_escaped(&mut out, p.receiving_app);
    out.push(b'|');
    write_hl7_escaped(&mut out, p.recv_facility);
    out.push(b'|');
    write_ack_timestamp(&mut out, now_unix);
    out.extend_from_slice(b"||ACK||");
    write_hl7_escaped(&mut out, p.msg_control_id);
    out.extend_from_slice(b"|P|2.5.1\r");

    // ── MSA ──────────────────────────────────────────────────────────────────
    out.extend_from_slice(b"MSA|");
    out.extend_from_slice(p.ack_code.as_str().as_bytes());
    out.push(b'|');
    write_hl7_escaped(&mut out, p.orig_control_id);
    if let Some(txt) = p.text {
        out.push(b'|');
        // Defensive truncation to 80 bytes, on a UTF-8 character boundary.
        // The caller is contractually required not to put PHI in this field;
        // the truncation is purely a wire-format safety net.
        let max = 80usize.min(txt.len());
        let mut cut = max;
        while cut > 0 && !txt.is_char_boundary(cut) {
            cut -= 1;
        }
        write_hl7_escaped(&mut out, &txt[..cut]);
    }
    out.push(b'\r');

    out
}

/// Build an ACK stamped with the kernel wall clock; refuses while unset.
pub fn build_ack(p: &AckParams<'_>) -> Result<Vec<u8>, MllpError> {
    let now = crate::kernel::wallclock::now_unix_secs().ok_or(MllpError::ClockUnset)?;
    Ok(build_ack_at(p, now))
}

// ─── Stateful streaming decoder ───────────────────────────────────────────────

/// Stateful MLLP decoder for incremental TCP reads.
///
/// Feed chunks from a TCP socket with `feed()`; call `take_message()` to
/// drain any complete message that was assembled.
pub struct MllpDecoder {
    buf: Vec<u8>,
    in_msg: bool, // true after SB seen, before EB+CR
    /// Length of the complete message at the start of `buf`, found while its
    /// bytes arrive.  What follows its EB+CR belongs to later messages.
    ready: Option<usize>,
    /// The message is over `MLLP_MAX_MESSAGE_BYTES`: `buf` keeps its first
    /// `MLLP_HEAD_BYTES`, the rest is dropped as it arrives.
    too_large: bool,
    /// The byte before, in the message being received.
    prev: u8,
}

impl MllpDecoder {
    /// `const` so per-connection decoder state can live in a `static` server
    /// table (see `mllpd::MllpConn::new`); `Vec::new()` is const since
    /// Rust 1.87, so no runtime init pass is needed.
    pub const fn new() -> Self {
        MllpDecoder {
            buf: Vec::new(),
            in_msg: false,
            ready: None,
            too_large: false,
            prev: 0,
        }
    }

    /// Feed raw bytes from the TCP receive buffer into the decoder.
    ///
    /// Call `take_message()` after each `feed()` to collect any complete
    /// message.
    ///
    /// Returns:
    /// - `Err(MllpError::Oom)` when the global allocator refuses growth.
    ///   The decoder is reset before returning so the caller can safely
    ///   close the offending TCP connection without leaking state.
    /// - `Ok(())` otherwise (including when bytes are dropped because they
    ///   precede the next SB or because the in-progress frame exceeds
    ///   `MLLP_MAX_MESSAGE_BYTES`; see `take_too_large`).
    ///
    /// The 4 MiB hard limit is enforced *separately* from allocator
    /// pressure: even if the allocator has plenty of room, an oversized
    /// MLLP frame is dropped to bound per-connection memory in slow-loris
    /// scenarios.  Bytes behind a complete message do not count towards it:
    /// they are kept, so a caller must not feed while `has_message()`.
    pub fn feed(&mut self, data: &[u8]) -> Result<(), MllpError> {
        for &b in data {
            if !self.in_msg {
                if b == MLLP_SB {
                    self.in_msg = true;
                    self.clear_buf();
                }
                // discard bytes before SB
            } else if self.too_large && self.ready.is_none() {
                if b == MLLP_CR && self.prev == MLLP_EB {
                    self.ready = Some(self.buf.len());
                }
                self.prev = b;
            } else {
                // Reserve BEFORE push so we never panic on OOM. The 4 MiB cap
                // below is a separate hard limit independent of allocator
                // pressure; both must be checked.
                if let Err(_) = self.buf.try_reserve(1) {
                    // Allocator pressure — drop the in-progress frame and
                    // surface to the caller so it can close the socket.
                    self.in_msg = false;
                    self.clear_buf();
                    return Err(MllpError::Oom);
                }
                self.buf.push(b);
                if self.ready.is_some() {
                    continue; // sorted out when the message is taken
                }
                if b == MLLP_CR && self.prev == MLLP_EB {
                    self.ready = Some(self.buf.len() - 2);
                }
                self.prev = b;
                // Safety valve — bound per-connection memory regardless of
                // heap headroom. A slow-loris peer could otherwise grow
                // `buf` to 4 MiB per connection.
                if self.buf.len() > MLLP_MAX_MESSAGE_BYTES + 2 {
                    self.too_large = true;
                    self.buf.truncate(MLLP_HEAD_BYTES);
                    self.buf.shrink_to_fit();
                    self.ready = self.ready.map(|_| MLLP_HEAD_BYTES);
                }
            }
        }
        Ok(())
    }

    /// Try to extract one complete HL7 message from the internal buffer.
    ///
    /// Returns `Some(payload)` if a complete message has been assembled,
    /// `None` if still waiting for more data.
    pub fn take_message(&mut self) -> Option<Vec<u8>> {
        if self.too_large {
            return None;
        }
        self.take_ready(2)
    }

    /// The first bytes of a message over `MLLP_MAX_MESSAGE_BYTES`, once all
    /// of it has arrived.  The caller refuses it (2026-12-22: it used to
    /// disappear, and the sender waited for an answer that never came).
    pub fn take_too_large(&mut self) -> Option<Vec<u8>> {
        if !self.too_large {
            return None;
        }
        self.take_ready(0)
    }

    /// `terminator` = EB+CR bytes held in `buf` behind the message.
    fn take_ready(&mut self, terminator: usize) -> Option<Vec<u8>> {
        let end = self.ready?;
        // Bytes behind the message: the next one, or the start of it
        // (2026-12-22: they were thrown away with the message).
        let rest = self.buf.split_off(end + terminator);
        let mut msg = core::mem::take(&mut self.buf);
        msg.truncate(end);
        self.reset();
        // `rest` is at most what one read of the caller brought.  Out of
        // memory resets the decoder; the sender then gets no answer for the
        // next message and repeats it.
        let _ = self.feed(&rest);
        Some(msg)
    }

    /// A complete message waits for `take_message` or `take_too_large`.
    pub fn has_message(&self) -> bool {
        self.ready.is_some()
    }

    fn clear_buf(&mut self) {
        self.buf.clear();
        self.ready = None;
        self.too_large = false;
        self.prev = 0;
    }

    /// Reset decoder state (e.g., after connection close).
    pub fn reset(&mut self) {
        self.clear_buf();
        self.in_msg = false;
    }
}

// ─── Private helpers ─────────────────────────────────────────────────────────

fn write_hl7_escaped(out: &mut Vec<u8>, v: &str) {
    for &b in v.as_bytes() {
        match b {
            b'|' => out.extend_from_slice(b"\\F\\"),
            b'^' => out.extend_from_slice(b"\\S\\"),
            b'~' => out.extend_from_slice(b"\\R\\"),
            b'\\' => out.extend_from_slice(b"\\E\\"),
            b'&' => out.extend_from_slice(b"\\T\\"),
            _ => out.push(b),
        }
    }
}

fn write_ack_timestamp(out: &mut Vec<u8>, now_unix: u64) {
    out.extend_from_slice(&crate::kernel::time_civil::hl7_dtm_utc(now_unix));
}

// ─── HIPAA gate ──────────────────────────────────────────────────────────────

/// Assert that an MLLP listener / sender is allowed to operate in plaintext.
///
/// MLLP frames carry HL7 v2 messages, which are PHI by definition. When the
/// global security configuration has HIPAA mode active, plaintext MLLP is
/// forbidden — the listener / outbound socket MUST be wrapped in TLS first.
///
/// Returns:
/// - `Ok(())` when HIPAA mode is off (development / non-PHI deployments).
/// - `Err(MllpError::HipaaPlaintextBlocked)` when HIPAA mode is on. The
///   caller MUST refuse to bind / connect a plaintext socket.
///
/// This function is the analogue of the webhook-layer
/// `EncryptionMode::None` HIPAA block. It is deliberately NOT called from
/// inside `mllp_wrap` / `mllp_unwrap` / `MllpDecoder` — those primitives
/// remain usable for unit tests, loopback fixtures and TLS-wrapped paths
/// where the guarantee is provided one layer up. Call this at the listener
/// / connector entry point instead.
pub fn require_tls_in_hipaa() -> Result<(), MllpError> {
    // The shared security config currently exposes `hipaa_mode` (bool) on
    // `SecurityConfig`. There is no separate `is_hipaa_strict()` accessor
    // today, but the semantic in this codebase is: `hipaa_mode == true`
    // means strict PHI handling is required. See
    // `src/kernel/webhook.rs` for the same gate applied to webhooks.
    let cfg = crate::kernel::security_config::CONFIG_MANAGER.config();
    if cfg.hipaa_mode {
        Err(MllpError::HipaaPlaintextBlocked)
    } else {
        Ok(())
    }
}

// ─── Tests (host-target only) ─────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_wrap_unwrap() {
        let hl7 = b"MSH|^~\\&|APP|FAC|EHR|HOSP|20260101000000||ORU^R01|001|P|2.5.1\r";
        let framed = mllp_wrap(hl7).expect("wrap");
        assert_eq!(framed[0], MLLP_SB);
        assert_eq!(framed[framed.len() - 2], MLLP_EB);
        assert_eq!(framed[framed.len() - 1], MLLP_CR);
        let (payload, consumed) = mllp_unwrap(&framed).unwrap();
        assert_eq!(payload, &hl7[..]);
        assert_eq!(consumed, framed.len());
    }

    #[test]
    fn decoder_restarts_the_search_with_every_message() {
        let long = [b'L'; 300];
        let mut dec = MllpDecoder::new();
        // Long, short, long: a position kept from the message before would
        // miss the end of the short one.
        for body in [&long[..], &b"S"[..], &long[..]] {
            for b in mllp_wrap(body).expect("wrap") {
                assert!(dec.take_message().is_none());
                dec.feed(&[b]).expect("feed");
            }
            assert_eq!(dec.take_message().as_deref(), Some(body));
        }
        // The same after a reset in the middle of a message.
        dec.feed(&[MLLP_SB]).expect("feed SB");
        dec.feed(&long).expect("feed");
        assert!(dec.take_message().is_none());
        dec.reset();
        dec.feed(&mllp_wrap(b"S").expect("wrap")).expect("feed");
        assert_eq!(dec.take_message().as_deref(), Some(&b"S"[..]));
        // And after a reset in the middle of an oversized message.
        dec.feed(&[MLLP_SB]).expect("feed SB");
        let chunk = [b'X'; 65_536];
        for _ in 0..=(MLLP_MAX_MESSAGE_BYTES / chunk.len()) {
            dec.feed(&chunk).expect("feed");
            assert!(dec.take_message().is_none());
        }
        assert!(dec.take_too_large().is_none()); // its end has not arrived
        dec.reset();
        dec.feed(&mllp_wrap(b"S").expect("wrap")).expect("feed");
        assert_eq!(dec.take_message().as_deref(), Some(&b"S"[..]));
    }

    // 2026-12-22: `take_message` cleared the buffer, and with it whatever had
    // arrived behind the message: the next one was lost without an answer.
    #[test]
    fn messages_in_one_read_are_all_delivered() {
        let bodies = [&b"ONE"[..], b"", b"THREE", b"FOUR"];
        let mut wire = Vec::new();
        for body in bodies {
            wire.extend(mllp_wrap(body).expect("wrap"));
            wire.extend_from_slice(b"\r\n"); // between frames: dropped
        }
        // Every way to cut the stream into two reads, and byte by byte.
        for cut in 0..=wire.len() {
            for step in [wire.len(), 1] {
                let mut dec = MllpDecoder::new();
                let mut got = Vec::new();
                for part in [&wire[..cut], &wire[cut..]] {
                    for piece in part.chunks(step) {
                        dec.feed(piece).expect("feed");
                        while let Some(m) = dec.take_message() {
                            got.push(m);
                        }
                    }
                }
                assert_eq!(got, bodies, "cut {cut} step {step}");
            }
        }
    }

    // 2026-12-22: a message over the limit was dropped without a word.
    #[test]
    fn a_message_over_the_limit_is_reported_and_the_next_one_kept() {
        // One byte over, two over (the end falls on the limit check), many.
        for over in [1, 2, 3, 100_000] {
            let mut wire = alloc::vec![MLLP_SB];
            wire.extend_from_slice(b"MSH|big|");
            wire.resize(1 + MLLP_MAX_MESSAGE_BYTES + over, b'A');
            // An EB or a CR alone does not end it.
            wire[MLLP_MAX_MESSAGE_BYTES - 5] = MLLP_EB;
            wire[MLLP_MAX_MESSAGE_BYTES - 3] = MLLP_CR;
            wire.extend_from_slice(&[MLLP_EB, MLLP_CR]);
            wire.extend(mllp_wrap(b"NEXT").expect("wrap"));
            for step in [wire.len(), 65_536, 1] {
                let mut dec = MllpDecoder::new();
                let mut heads = 0;
                let mut got = Vec::new();
                for piece in wire.chunks(step) {
                    dec.feed(piece).expect("feed");
                    if let Some(head) = dec.take_too_large() {
                        assert!(head.starts_with(b"MSH|big|"));
                        assert_eq!(head.len(), MLLP_HEAD_BYTES);
                        heads += 1;
                    }
                    got.extend(dec.take_message());
                    assert!(dec.too_large || dec.buf.len() <= MLLP_MAX_MESSAGE_BYTES + 2);
                }
                assert_eq!(heads, 1, "over {over} step {step}");
                assert_eq!(got, [b"NEXT"], "over {over} step {step}");
            }
        }
    }

    #[test]
    fn a_message_of_the_largest_size_keeps_the_one_behind_it() {
        let mut wire = mllp_wrap(&alloc::vec![b'A'; MLLP_MAX_MESSAGE_BYTES]).expect("wrap");
        wire.extend(mllp_wrap(b"NEXT").expect("wrap"));
        let mut dec = MllpDecoder::new();
        dec.feed(&wire).expect("feed");
        assert_eq!(
            dec.take_message().map(|m| m.len()),
            Some(MLLP_MAX_MESSAGE_BYTES)
        );
        assert_eq!(dec.take_message().as_deref(), Some(&b"NEXT"[..]));
        assert!(dec.take_message().is_none());
    }

    #[test]
    fn decoder_incremental() {
        let hl7 = b"MSH|^~\\&|X|Y|Z|W|20260101||ORU^R01|002|P|2.5.1\r";
        let framed = mllp_wrap(hl7).expect("wrap");
        let mut dec = MllpDecoder::new();
        // Feed in two halves
        let mid = framed.len() / 2;
        dec.feed(&framed[..mid]).expect("feed first half");
        assert!(dec.take_message().is_none());
        dec.feed(&framed[mid..]).expect("feed second half");
        let msg = dec.take_message().unwrap();
        assert_eq!(msg.as_slice(), &hl7[..]);
    }

    #[test]
    fn missing_sb_error() {
        let bad = b"\x1c\x0d";
        assert_eq!(mllp_unwrap(bad), Err(MllpError::MissingSB));
    }

    #[test]
    fn wrap_rejects_oversize() {
        // Construct a slice header whose length claims > 4 MiB without
        // actually allocating that much: use a real 4 MiB+1 buffer.
        let big = alloc::vec![0u8; MLLP_MAX_MESSAGE_BYTES + 1];
        assert_eq!(mllp_wrap(&big), Err(MllpError::Oversize));
    }

    #[test]
    fn wrap_accepts_max_size() {
        // Boundary: exactly MLLP_MAX_MESSAGE_BYTES is allowed; +3 cannot
        // overflow because the input was bounded.
        let at_limit = alloc::vec![0u8; MLLP_MAX_MESSAGE_BYTES];
        let framed = mllp_wrap(&at_limit).expect("at-limit wrap");
        assert_eq!(framed.len(), MLLP_MAX_MESSAGE_BYTES + 3);
    }

    #[test]
    fn take_message_on_empty_buf_no_underflow() {
        // Regression: previously `0..(buf.len() - 1)` would underflow when
        // buf was empty. The early-return guards `len < 2` but the
        // `checked_sub` form is now self-documenting.
        let mut dec = MllpDecoder::new();
        assert!(dec.take_message().is_none());
        // Feed only SB — buf is empty, in_msg true. Still must not panic.
        dec.feed(&[MLLP_SB]).expect("feed SB");
        assert!(dec.take_message().is_none());
    }
}

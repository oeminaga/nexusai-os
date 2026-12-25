// MED_CHAN — pure leaf behind the Python message channels on the medical
// listeners (2026-12-06; `mllp.open()`, `ieee11073.open()`, `dicom.open()`).
//
// The kernel owns the listener, TLS 1.3, the mandatory client certificate,
// framing and the protocol replies; a script only reads whole messages and
// hands whole messages back.  Every DECISION of that path lives here so it
// is host-tested (`med_chan_tests` in tests/medical_gui_tests.rs): the
// connection handle, the bounded inbound ring (11073 / DICOM), the MLLP
// held-ACK slot, the outbound chunk cursor and the lock-step send gate.
// The glue (`med_chan_svc.rs`) and the listener hooks hold no policy.
//
// COMPLIANCE
//   HIPAA §164.312(e)(1) / (a)(1) — nothing here touches the transport; a
//     message only enters after the listener's mTLS gate accepted the peer.
//   HIPAA §164.312(b) — payload bytes never leave these buffers for a log;
//     every buffer is zeroed when popped, dropped, expired or cleared.
//   IEC 62443-4-2 CR 7.1 — every queue is bounded by count AND bytes, so a
//     slow or dead script cannot grow memory or stall a listener.
//
// No kernel imports, `alloc` only, no unsafe: mounted directly by the host
// test crate.  Spec: docs/superpowers/specs/2026-12-06-medical-stream-python-design.md.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

/// Length of the peer identity: SHA-256 of the client certificate (the only
/// identity a `tls::TlsSession` holds; revocation keys on the same 32 bytes).
pub const PEER_LEN: usize = 32;

/// Handle of one listener connection as a script sees it.  `gen` is bumped
/// every time the listener resets the slot, so a handle a script kept from
/// a peer that left can never address the NEXT peer in the reused slot.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ConnId {
    pub slot: u8,
    pub gen: u32,
}

impl ConnId {
    /// Wire form for the FFI: `slot` in bits 32..40, `gen` in bits 0..32.
    #[must_use]
    pub fn to_u64(self) -> u64 {
        (u64::from(self.slot) << 32) | u64::from(self.gen)
    }

    /// `None` for any value with bits above the slot byte set — a script
    /// cannot forge a handle out of an arbitrary integer and have the high
    /// bits silently ignored.
    #[must_use]
    pub fn from_u64(v: u64) -> Option<Self> {
        if v >> 40 != 0 {
            return None;
        }
        Some(Self {
            slot: (v >> 32) as u8,
            gen: v as u32,
        })
    }
}

/// One whole protocol message on its way to a script.
pub struct Msg {
    pub conn: ConnId,
    pub peer: [u8; PEER_LEN],
    pub data: Vec<u8>,
}

/// Overwrite and empty a payload buffer.  Not a defence against a
/// compromised kernel — it keeps PHI from lingering in freed heap that a
/// later allocation hands to unrelated code.  `black_box` keeps the stores
/// from being elided as dead before the free, without unsafe.
pub fn zeroize(v: &mut Vec<u8>) {
    for b in v.iter_mut() {
        *b = core::hint::black_box(0);
    }
    v.clear();
}

#[derive(PartialEq, Eq, Debug)]
pub enum Offer {
    /// Queued for the script.
    Taken,
    /// No room (count or bytes) right now; the copy was zeroed and dropped.
    Full,
    /// Larger than the ring could ever hold; never deliverable.
    TooLarge,
}

/// Bounded inbound queue (11073 APDUs, DICOM stored-object notices).
pub struct Ring {
    q: VecDeque<Msg>,
    bytes: usize,
    max_msgs: usize,
    max_bytes: usize,
    dropped: u32,
    burst: u32,
}

impl Ring {
    #[must_use]
    pub const fn new(max_msgs: usize, max_bytes: usize) -> Self {
        Self {
            q: VecDeque::new(),
            bytes: 0,
            max_msgs,
            max_bytes,
            dropped: 0,
            burst: 0,
        }
    }

    pub fn offer(&mut self, mut m: Msg) -> Offer {
        let n = m.data.len();
        if n > self.max_bytes {
            zeroize(&mut m.data);
            return Offer::TooLarge;
        }
        if self.q.len() >= self.max_msgs || self.bytes + n > self.max_bytes {
            zeroize(&mut m.data);
            self.dropped = self.dropped.saturating_add(1);
            self.burst = self.burst.saturating_add(1);
            return Offer::Full;
        }
        self.bytes += n;
        self.q.push_back(m);
        Offer::Taken
    }

    pub fn pop(&mut self) -> Option<Msg> {
        let m = self.q.pop_front()?;
        self.bytes -= m.data.len();
        Some(m)
    }

    /// Drop everything queued, zeroing each payload.
    pub fn clear(&mut self) {
        while let Some(mut m) = self.q.pop_front() {
            zeroize(&mut m.data);
        }
        self.bytes = 0;
    }

    /// `clear` that counts what it dropped, for a reader that stays.
    pub fn discard(&mut self) {
        let n = u32::try_from(self.q.len()).unwrap_or(u32::MAX);
        self.dropped = self.dropped.saturating_add(n);
        self.burst = self.burst.saturating_add(n);
        self.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.q.len()
    }

    /// Payload length of the message `pop` would return (the FFI allocates
    /// the script's buffer BEFORE taking the message).
    #[must_use]
    pub fn front_len(&self) -> Option<usize> {
        self.q.front().map(|m| m.data.len())
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    /// Drops since the reader attached (shown by `medstream status`).
    #[must_use]
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// Drops since the last call — one audit row per burst, not per message.
    pub fn take_drop_burst(&mut self) -> u32 {
        core::mem::take(&mut self.burst)
    }

    /// New reader: counters start from zero.
    pub fn reset_counters(&mut self) {
        self.dropped = 0;
        self.burst = 0;
    }
}

/// One MLLP message whose ACK the kernel is holding until a script takes it
/// (owner decision 2026-12-06: `AA` means "a script has it").  BOTH framed
/// ACKs are built when the message arrives, from the parsed MSH, so nothing
/// is re-parsed later and the listener's existing close-without-ACK branches
/// (clock unset, heap pressure) run at arrival exactly as before.
pub struct Hold {
    pub msg: Msg,
    /// MLLP-framed `AA` / "Message accepted".  Empty for a delivered ACK
    /// frame (`MllpPlan::DeliverNoAck`): nothing is sent for those.
    pub ack_ok: Vec<u8>,
    /// MLLP-framed `AE` / "Receiver busy".  Empty likewise.
    pub ack_busy: Vec<u8>,
    pub deadline_ms: u64,
}

pub enum HoldEvent {
    None,
    /// Queue these framed bytes on the connection's TLS session.  May be
    /// empty (see `Hold::ack_ok`): the caller sends nothing then.
    SendAck(Vec<u8>),
}

/// Per-connection pending slot.  MLLP is lock-step (one outstanding message
/// per connection), so one slot per connection is the whole inbound queue.
pub struct HoldSlot(Option<Hold>);

impl HoldSlot {
    #[must_use]
    pub const fn new() -> Self {
        Self(None)
    }

    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.0.is_some()
    }

    /// Deadline of the pending message (oldest-first selection across
    /// connections in the listener).
    #[must_use]
    pub fn deadline_ms(&self) -> Option<u64> {
        self.0.as_ref().map(|h| h.deadline_ms)
    }

    /// Payload length of the pending message.
    #[must_use]
    pub fn data_len(&self) -> Option<usize> {
        self.0.as_ref().map(|h| h.msg.data.len())
    }

    /// The caller checked `!is_pending()`.  Arming over a pending hold would
    /// lose a message without an ACK, so the older one is zeroed defensively
    /// rather than leaked — the listener never does this (it stops taking
    /// frames from the decoder while a hold is pending).
    pub fn arm(&mut self, h: Hold) {
        self.reset();
        self.0 = Some(h);
    }

    /// A reader took the message: hand it over with the `AA` to send.
    pub fn take(&mut self) -> Option<(Msg, Vec<u8>)> {
        let h = self.0.take()?;
        Some((h.msg, h.ack_ok))
    }

    /// Past the deadline with no reader: the sender gets "Receiver busy" and
    /// retries; the message is zeroed.
    pub fn expire(&mut self, now_ms: u64) -> HoldEvent {
        match &self.0 {
            Some(h) if now_ms >= h.deadline_ms => self.abandon(),
            _ => HoldEvent::None,
        }
    }

    /// The reader closed (or the script ended) before taking the message.
    pub fn abandon(&mut self) -> HoldEvent {
        match self.0.take() {
            Some(mut h) => {
                zeroize(&mut h.msg.data);
                HoldEvent::SendAck(h.ack_busy)
            }
            None => HoldEvent::None,
        }
    }

    /// The connection is gone: nothing can be acknowledged.
    pub fn reset(&mut self) {
        if let Some(mut h) = self.0.take() {
            zeroize(&mut h.msg.data);
        }
    }
}

// ── Outbound ────────────────────────────────────────────────────────────────

/// Bytes one TLS application-data record costs beyond its plaintext, with
/// margin: 5 (header) + 1 (inner content type) + 16 (AEAD tag) = 22, and
/// `tls::send_app_data` may queue a `KeyUpdate` record (27 bytes) first.
/// `tls::queue_record_bytes` FAILS THE SESSION CLOSED when a record does not
/// fit `tx_buf`, so the drain must never offer a chunk larger than
/// `tx_space() - TLS_RECORD_OVERHEAD`.
pub const TLS_RECORD_OVERHEAD: usize = 64;

/// Largest message a script may hand to `send` on MLLP (before framing).
pub const MLLP_SEND_MAX: usize = 64 * 1024;
/// Largest APDU a script may send on 11073 (the length field is 16 bit).
pub const PHD_SEND_MAX: usize = 64 * 1024;
/// Largest MLLP message deliverable to a script: all the decoder accepts
/// (`mllp::MLLP_MAX_MESSAGE_BYTES`, held equal by an assertion in `mllpd`).
/// 1 MiB until 2026-12-25, which refused results with an embedded PDF that the
/// listener itself takes.
pub const MLLP_RECV_MAX: usize = 4 * 1024 * 1024;
/// How long the kernel holds an MLLP ACK for a reader before "Receiver busy".
pub const ACK_HOLD_MS: u64 = 5000;
/// Inbound ring bounds for 11073 and DICOM.
pub const RING_MAX_MSGS: usize = 16;
pub const RING_MAX_BYTES: usize = 1 << 20;

/// One outbound message being fed to a 16 KiB TLS `tx_buf` across polls.
pub struct OutBuf {
    data: Vec<u8>,
    off: usize,
}

impl OutBuf {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            data: Vec::new(),
            off: 0,
        }
    }

    #[must_use]
    pub fn is_idle(&self) -> bool {
        self.off >= self.data.len()
    }

    /// `false` while an earlier message is still draining (the caller
    /// reports EAGAIN — nothing is silently dropped or interleaved).
    pub fn load(&mut self, data: Vec<u8>) -> bool {
        if !self.is_idle() {
            return false;
        }
        zeroize(&mut self.data);
        self.data = data;
        self.off = 0;
        true
    }

    /// The next plaintext chunk that fits `tx_space` bytes of TLS transmit
    /// buffer, or `None` when idle or when no payload byte would fit.
    #[must_use]
    pub fn next_chunk(&self, tx_space: usize) -> Option<&[u8]> {
        if self.is_idle() || tx_space <= TLS_RECORD_OVERHEAD {
            return None;
        }
        let room = tx_space - TLS_RECORD_OVERHEAD;
        let end = core::cmp::min(self.data.len(), self.off + room);
        Some(&self.data[self.off..end])
    }

    pub fn advance(&mut self, n: usize) {
        self.off = core::cmp::min(self.data.len(), self.off + n);
        if self.is_idle() {
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        zeroize(&mut self.data);
        self.off = 0;
    }
}

/// MLLP lock-step for script-originated messages: one outstanding message
/// per connection until the peer's ACK frame arrives (or the connection
/// closes, which resets the gate).
pub struct SendGate {
    awaiting_ack: bool,
}

impl SendGate {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            awaiting_ack: false,
        }
    }
    #[must_use]
    pub fn may_send(&self) -> bool {
        !self.awaiting_ack
    }
    pub fn sent(&mut self) {
        self.awaiting_ack = true;
    }
    pub fn ack_seen(&mut self) {
        self.awaiting_ack = false;
    }
    pub fn reset(&mut self) {
        self.awaiting_ack = false;
    }
}

/// Why a listener refused a script's send (mapped to errno by the glue).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChanErr {
    /// No such connection (never existed, or the slot was reset since).
    NoConn,
    /// Session not established / client certificate not verified / identity
    /// not bound / (11073) not associated.
    NotReady,
    /// Lock-step or an earlier send still draining — retry.
    Again,
    TooLarge,
    /// 11073: an APDU kind only the kernel may send (association, release,
    /// abort).
    Refused,
    /// Not one well-formed protocol message.
    Invalid,
}

// ── MLLP frame decision ─────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MllpPlan {
    /// Answer at once, exactly as the listener did before channels existed
    /// (parse failure → AE, otherwise AA).
    AckNow,
    /// Reader attached: hold the ACK until the script takes the message.
    Hold,
    /// Reader attached, message can never be delivered: permanent `AR`.
    RefuseTooLarge,
    /// Reader attached and the frame is itself an ACK (the peer answering a
    /// script-originated message): deliver it, send nothing back — an ACK
    /// for an ACK would loop between two such endpoints.
    DeliverNoAck,
    /// NO reader, but a script sent on this connection earlier and the peer's
    /// ACK for it arrives now (send-and-quit script; final review I-1,
    /// 2026-12-06): clear the lock-step gate, send nothing.  Without this the
    /// kernel answered an ACK with `AA` and the gate stayed shut for every
    /// later script until the peer reconnected.
    DropAck,
}

/// `cap` is `MLLP_RECV_MAX` in the kernel; a parameter so the table is
/// testable without megabyte fixtures.
#[must_use]
pub fn mllp_plan(
    parse_ok: bool,
    reader: bool,
    len: usize,
    is_ack: bool,
    awaiting_ack: bool,
    cap: usize,
) -> MllpPlan {
    if parse_ok && !reader && is_ack && awaiting_ack {
        return MllpPlan::DropAck;
    }
    if !parse_ok || !reader {
        return MllpPlan::AckNow;
    }
    if len > cap {
        return MllpPlan::RefuseTooLarge;
    }
    if is_ack {
        return MllpPlan::DeliverNoAck;
    }
    MllpPlan::Hold
}

/// MSH-9 names an acknowledgment: message code `ACK`, alone or followed by
/// `^` components.  Content-free: only the message TYPE is looked at.
#[must_use]
pub fn msh9_is_ack(msh9: &str) -> bool {
    msh9 == "ACK" || msh9.starts_with("ACK^")
}

// ── Saved operator switch (/etc/agentic/medical/medstream.conf) ─────────────

fn on_off(v: bool) -> &'static str {
    if v {
        "on"
    } else {
        "off"
    }
}

/// The saved switches of `medstream.conf`; all off by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // nine independent on/off lines
pub struct Switches {
    pub mllp: bool,
    pub ieee11073: bool,
    pub dicom: bool,
    pub fhir: bool,
    pub dicom_get: bool,
    pub agent: bool,
    pub smart: bool,
    pub smart_only: bool,
    pub hide_done_exams: bool,
}

/// `end`-terminated like `sources.conf`, so a file cut short by power loss
/// is rejected (= everything off) instead of half-applied.
///
/// `fhir` (2026-12-12) is the fourth saved switch: remote reads of kept
/// patient data over the FHIR routes (`fhir_uscore_svc`).  It is not a
/// script channel, but it is the same operator decision - "may the records
/// this device received leave it by this door" - so it lives in the same
/// file and is changed by the same signed-in verb.
/// `dicom-get` (2026-12-23) is the sixth: DICOM C-GET, stored images sent to
/// a remote client.  Its own switch, so a site that allowed FHIR reads does
/// not start to release images with an update.
/// `agent` (2026-12-13) is the fifth: the SITE's half of letting the agent
/// ask for a switch change (`medstream agent allow|deny`, a person's Admin
/// sign-in at the local console).  The vendor's signed permission alone is
/// not enough, so the holder of the config-signing key cannot turn the
/// agent path on for a device without someone who can sign in on it.
/// `smart` and `smart_only` (2026-12-23): access tokens from the hospital's
/// SMART server (`smart_rs_svc`).  An OS from before that day refuses a file
/// with these lines, which turns every switch off - safe, but a release
/// note.
/// `hide-done-exams` (2026-12-23): the DICOM worklist leaves out an order whose
/// exam a modality reported completed.
#[must_use]
pub fn conf_render(s: Switches) -> String {
    alloc::format!(
        "mllp={}\nieee11073={}\ndicom={}\nfhir={}\ndicom-get={}\nagent={}\nsmart={}\nsmart_only={}\nhide-done-exams={}\nend\n",
        on_off(s.mllp),
        on_off(s.ieee11073),
        on_off(s.dicom),
        on_off(s.fhir),
        on_off(s.dicom_get),
        on_off(s.agent),
        on_off(s.smart),
        on_off(s.smart_only),
        on_off(s.hide_done_exams)
    )
}

/// `None` (= all off) unless every line is `<switch>=on|off` and the file
/// ends with `end`.  A switch the file does not name stays off - so a file
/// written before 2026-12-12 (three lines, no `fhir`) keeps its listeners
/// and leaves remote FHIR reads off, and one written before 2026-12-13
/// leaves the agent refused; before 2026-12-23, C-GET.
#[must_use]
pub fn conf_parse(text: &str) -> Option<Switches> {
    let mut out = Switches::default();
    let mut ended = false;
    for line in text.lines() {
        if ended {
            return None;
        }
        if line == "end" {
            ended = true;
            continue;
        }
        let (k, v) = line.split_once('=')?;
        let v = match v {
            "on" => true,
            "off" => false,
            _ => return None,
        };
        match k {
            "mllp" => out.mllp = v,
            "ieee11073" => out.ieee11073 = v,
            "dicom" => out.dicom = v,
            "fhir" => out.fhir = v,
            "dicom-get" => out.dicom_get = v,
            "agent" => out.agent = v,
            "smart" => out.smart = v,
            "smart_only" => out.smart_only = v,
            "hide-done-exams" => out.hide_done_exams = v,
            _ => return None,
        }
    }
    if ended {
        Some(out)
    } else {
        None
    }
}

/// Who may change a saved switch (`medstream enable|disable`).
///
/// A person: the local console, not a captured line.  The agent: NEVER,
/// unless BOTH hold - the device carries the vendor's SIGNED permission
/// (`medstream_agent.conf` + `.sig`, `ConfigVerify` key, read at boot) and an
/// Admin of the site allowed it on this device (`medstream agent allow`).
/// Two parties, so neither the key holder nor a local Admin alone opens
/// the path.  Since 2026-12-13 `Agent` does not mean "the agent signs in":
/// the agent's line may carry NO sign-in ([`agent_line_ok`]); the console
/// asks the operator for it ([`signin_command`]), so a password and a
/// one-time code never pass through a model, a plan, the history or a
/// log.  An agent step runs with its output captured, so `captured` does
/// not refuse it; a session that is not the local console (SSH) is
/// refused for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchOrigin {
    Person,
    Agent,
}

/// `Err` is the fixed refusal text.
pub fn switch_origin(
    local_console: bool,
    agent: bool,
    captured: bool,
    vendor_signed: bool,
    site_allows: bool,
) -> Result<SwitchOrigin, &'static str> {
    if !local_console {
        return Err("refused - local console only");
    }
    if agent {
        return if !vendor_signed {
            Err("refused - local console only (no vendor-signed permission for the agent)")
        } else if !site_allows {
            Err("refused - local console only (no Admin has allowed the agent on this device)")
        } else {
            Ok(SwitchOrigin::Agent)
        };
    }
    if captured {
        return Err("refused - local console only");
    }
    Ok(SwitchOrigin::Person)
}

/// An agent's `medstream enable|disable` line may name the switch and
/// nothing else.  `--by` anywhere in it is refused: a sign-in the agent
/// carries has been through a model and a plan.  Substring, like the
/// console's history filter.
#[must_use]
pub fn agent_line_ok(args: &str) -> bool {
    !args.contains("--by")
}

/// The operator's answer to the console's sign-in question: exactly three
/// words, `<user> <password> <code>`.  Returns the command to run, or
/// `None` (= leave everything as it is; the line is still consumed and
/// still treated as secret - a mistyped password must not fall through to
/// chat).
#[must_use]
pub fn signin_command(command: &str, reply: &str) -> Option<String> {
    let mut words = reply.split_whitespace();
    let (u, p, c) = (words.next()?, words.next()?, words.next()?);
    if words.next().is_some() || u == "--by" || p == "--by" || c == "--by" {
        return None;
    }
    Some(alloc::format!("{command} --by {u} {p} {c}"))
}

/// Body of the vendor's signed permission file.  Exactly
/// `agent-switch=on|off` then `end`; anything else - an unknown key, a
/// missing `end`, trailing lines - is "no permission".  The signature is
/// checked by the caller before this text is looked at.
#[must_use]
pub fn agent_conf_parse(text: &str) -> bool {
    matches!(text, "agent-switch=on\nend\n")
}

// ── 11073 / DICOM ───────────────────────────────────────────────────────────

/// A script may send presentation data (PRST, 0xE700) only.  Association
/// (AARQ/AARE), release (RLRQ/RLRE) and abort stay with the kernel: they
/// change the state the listener's own sequencing gate depends on.
#[must_use]
pub fn phd_script_may_send(choice_tag: u16) -> bool {
    choice_tag == 0xE700
}

/// How many inbound 11073 plaintext bytes to take from the TLS layer now
/// (final review I-2, 2026-12-06).  While a script APDU is draining the
/// listener dispatches nothing, but it must keep emptying the TLS receive
/// buffer: that buffer is 4 KiB and drops overflow silently, which would
/// shift the APDU framing.  Draining: never past the reassembly cap (the
/// rest back-pressures for at most the drain).  Idle: a full chunk, so the
/// caller's over-cap abort (slow-loris guard) still fires.
#[must_use]
pub fn phd_rx_take(buffered: usize, cap: usize, chunk: usize, draining: bool) -> usize {
    if draining {
        chunk.min(cap.saturating_sub(buffered))
    } else {
        chunk
    }
}

/// What a script receives for a stored DICOM object: where it is, never the
/// data set.  The caller passes UIDs that `dicom::parse_uid` already limited
/// to `[0-9.]` and a kernel-built path, so no JSON escaping is needed; any
/// byte that would need it is replaced defensively.
#[must_use]
/// Where the DICOM listener keeps what it received (C-STORE).
pub const DICOM_STORE_DIR: &str = "/rec/dicom";

/// Is `path` the DICOM store or something inside it?  Decided on path
/// COMPONENTS, so `/rec//dicom/x`, `/rec/./dicom` and a trailing slash are
/// the store too and `/rec/dicomX` is not.  A relative path is never the
/// store (the script file calls refuse those before this).  Security review
/// 2026-12-12: a script's file calls must not be a way around the gate the
/// kept HL7 and 11073 records have.
#[must_use]
pub fn is_dicom_store_path(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let mut parts = path.split('/').filter(|p| !p.is_empty() && *p != ".");
    parts.next() == Some("rec") && parts.next() == Some("dicom")
}

/// Is `path` the DICOM store directory itself or a directory above it
/// (`/`, `/rec`, `/rec/dicom`)?  Renaming one of those would carry the
/// stored objects to a path `is_dicom_store_path` no longer matches, so a
/// script may never do it, whatever its permissions.  Security review
/// 2026-12-12.
#[must_use]
pub fn is_dicom_store_root_or_above(path: &str) -> bool {
    if !path.starts_with('/') {
        return false;
    }
    let mut parts = path.split('/').filter(|p| !p.is_empty() && *p != ".");
    match (parts.next(), parts.next(), parts.next()) {
        (None, _, _) | (Some("rec"), None, _) | (Some("rec"), Some("dicom"), None) => true,
        _ => false,
    }
}

pub fn dicom_notice(path: &str, sop_class: &str, sop_instance: &str, size: u64) -> Vec<u8> {
    fn clean(s: &str) -> String {
        s.chars()
            .map(|c| {
                if c == '"' || c == '\\' || c.is_control() {
                    '_'
                } else {
                    c
                }
            })
            .collect()
    }
    alloc::format!(
        "{{\"path\":\"{}\",\"sop_class\":\"{}\",\"sop_instance\":\"{}\",\"size\":{}}}",
        clean(path),
        clean(sop_class),
        clean(sop_instance),
        size
    )
    .into_bytes()
}

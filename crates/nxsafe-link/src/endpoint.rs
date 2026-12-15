//! The link state machine.  Both processors run this type; only the `Role`
//! differs.  Sans-IO: the caller moves bytes and supplies the time.
//!
//! Handshake (the host is the bus master, so it always starts):
//!
//! 1. host -> MCU `Hello`: untagged (no key exists yet), carries the host
//!    nonce.
//! 2. MCU -> host `HelloAck`: MCU nonce, firmware identity, catalog digest;
//!    tagged under the new session key, which proves the MCU holds the
//!    device key.
//! 3. host -> MCU `HelloFin`: tagged, which proves the host holds it too.
//!
//! The MCU keeps its current session until the host has proved it holds the
//! key.  `Hello` is untagged, so if it replaced the session at once, any
//! stray or forged `Hello` would make the MCU drop a working session (plan
//! Review Focus 2).  The proof is step 3, or, if that one frame is lost, the
//! host's first data frame on the new session (it carries a tag under the
//! new key, which is the same proof).  Without that second path a single
//! corrupted `HelloFin` left the two ends on different sessions for good
//! (final review I-1).
//!
//! `Hello` is untagged but not unauthenticated: its payload is bound into
//! the session key, so a `Hello` altered in flight fails at step 2.
//!
//! Recovery when the ends disagree: an MCU that receives a data frame for a
//! session it does not have answers `Nak(NoSession)`; the host then starts a
//! new handshake.  A `Nak` is untagged (see `on_nak`).
//!
//! A data frame is accepted only if, in this order: addresses fit the role,
//! the type is known and travels in the right direction, a session exists,
//! both session ids match, the tag verifies, the sequence number is newer
//! than the last accepted one, and the payload decodes.  A gap in sequence
//! numbers is accepted and reported (`lost_before`): loss must be visible to
//! the layer above, which raises a technical alarm past an error-rate
//! threshold (spec section 5.4), but one lost frame must not stall the link.
//!
//! What this cannot do: stop a compromised host, which holds the host-side
//! key and can produce valid frames.  That is handled one level up, by the
//! message table having nothing a host could use to pause, acknowledge or
//! apply a setting.

use crate::auth::{self, Platform};
use crate::frame::{self, Header, RawFrame, ADDR_HOST, ADDR_MCU, TAG_LEN};
use crate::msg::{self, Hello, HelloAck, HelloFin, Message, MsgType};
use crate::LinkError;

/// Design values (spec section 5.3; to be justified in the risk file and
/// verified under maximum host load).
pub const HEARTBEAT_PERIOD_MS: u64 = 100;
pub const ALARM_STATE_PERIOD_MS: u64 = 250;
/// The peer is "silent" past this; the MCU then stops trusting the display.
pub const PEER_SILENT_MS: u64 = 500;
/// The MCU raises the "display failure" technical alarm past this.
pub const DISPLAY_FAIL_MS: u64 = 2000;
pub const HANDSHAKE_TIMEOUT_MS: u64 = 1000;

const PROTO: u8 = frame::VERSION;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Mcu,
    Host,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkState {
    Idle,
    Handshaking,
    Established,
}

/// What this side tells its peer about itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub fw_version: u32,
    pub fw_hash: [u8; 32],
    /// Digest of the signal catalog this build was generated from
    /// (`generated::CATALOG_DIGEST`).
    pub catalog_digest: [u8; 32],
}

/// What the peer said about itself.  `fw_hash` is all zero for a host peer
/// (`Hello` does not carry one).  `catalog_match == false` still gives a
/// working link; the layer above raises the technical alarm.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerInfo {
    pub fw_version: u32,
    pub fw_hash: [u8; 32],
    pub catalog_match: bool,
}

/// Saturating counters.  Every rejected frame increments exactly one of the
/// first five.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LinkStats {
    pub crc_fail: u32,
    pub tag_fail: u32,
    pub replay: u32,
    pub wrong_session: u32,
    pub malformed: u32,
    pub lost_frames: u32,
    pub handshakes: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// Send `reply[..len]`.
    Reply { len: usize },
    /// The session is up; if `reply_len > 0`, send `reply[..reply_len]`.
    Established { peer: PeerInfo, reply_len: usize },
    /// An authenticated message.  `lost_before` frames were lost before it.
    Message {
        msg: Message<'a>,
        mcu_time_ms: u64,
        lost_before: u32,
    },
    /// Host only: the MCU has no session (it rebooted).  The host is now
    /// `Idle`; call `start_handshake`.
    PeerReset,
}

#[derive(Clone, Copy)]
struct Session {
    key: [u8; 32],
    own_id: u32,
    peer_id: u32,
    /// Next sequence number to send (data frames start at 1).
    next_tx: u32,
    /// Last sequence number accepted.
    last_rx: u32,
    peer: PeerInfo,
}

#[derive(Clone, Copy)]
enum Pending {
    /// Host: `Hello` sent, waiting for `HelloAck`.  `hello` is the payload as
    /// sent, needed again to derive the key.
    Host {
        nonce: [u8; 16],
        hello: [u8; msg::HELLO_LEN],
        started_ms: u64,
    },
    /// MCU: `HelloAck` sent, waiting for `HelloFin`.
    Mcu { session: Session, started_ms: u64 },
}

pub struct Endpoint<P: Platform> {
    role: Role,
    platform: P,
    device_key: [u8; 32],
    identity: Identity,
    active: Option<Session>,
    pending: Option<Pending>,
    last_rx_ms: Option<u64>,
    last_mcu_time_ms: u64,
    reply_len: usize,
    stats: LinkStats,
}

impl<P: Platform> Endpoint<P> {
    pub fn new(role: Role, platform: P, device_key: [u8; 32], identity: Identity) -> Self {
        Endpoint {
            role,
            platform,
            device_key,
            identity,
            active: None,
            pending: None,
            last_rx_ms: None,
            last_mcu_time_ms: 0,
            reply_len: 0,
            stats: LinkStats::default(),
        }
    }

    pub fn state(&self) -> LinkState {
        if self.active.is_some() {
            LinkState::Established
        } else if self.pending.is_some() {
            LinkState::Handshaking
        } else {
            LinkState::Idle
        }
    }

    pub fn peer(&self) -> Option<PeerInfo> {
        self.active.map(|s| s.peer)
    }

    pub fn stats(&self) -> LinkStats {
        self.stats
    }

    /// Milliseconds since the last frame that passed every check.  Before
    /// any such frame this is `now_ms` (silent since the clock started).  A
    /// clock that went backwards reads as 0, never as a huge silence.
    pub fn silent_for_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.last_rx_ms.unwrap_or(0))
    }

    /// Length of a reply written by a `receive` that returned an error (the
    /// MCU's `Nak`); reading it clears it.
    pub fn take_reply_len(&mut self) -> usize {
        core::mem::take(&mut self.reply_len)
    }

    /// Drops a handshake that has waited longer than `HANDSHAKE_TIMEOUT_MS`.
    pub fn poll(&mut self, now_ms: u64) -> LinkState {
        let started = match self.pending {
            Some(Pending::Host { started_ms, .. }) | Some(Pending::Mcu { started_ms, .. }) => {
                Some(started_ms)
            }
            None => None,
        };
        if let Some(started_ms) = started {
            if now_ms.saturating_sub(started_ms) > HANDSHAKE_TIMEOUT_MS {
                self.pending = None;
            }
        }
        self.state()
    }

    /// Host only: writes a `Hello` and forgets any current session.
    pub fn start_handshake(&mut self, now_ms: u64, out: &mut [u8]) -> Result<usize, LinkError> {
        if self.role != Role::Host {
            return Err(LinkError::WrongRole);
        }
        let nonce = self.platform.nonce();
        let hello = Hello {
            proto: PROTO,
            nonce,
            fw_version: self.identity.fw_version,
            catalog_digest: self.identity.catalog_digest,
        };
        let mut payload = [0u8; msg::HELLO_LEN];
        msg::encode_hello(&hello, &mut payload)?;
        let len = self.build(
            MsgType::Hello,
            auth::session_id(&nonce),
            0,
            0,
            None,
            &payload,
            out,
        )?;
        self.active = None;
        self.pending = Some(Pending::Host {
            nonce,
            hello: payload,
            started_ms: now_ms,
        });
        Ok(len)
    }

    /// Sends one data message on the established session.
    pub fn send(
        &mut self,
        t: MsgType,
        payload: &[u8],
        now_ms: u64,
        out: &mut [u8],
    ) -> Result<usize, LinkError> {
        if t.is_handshake() || t.sent_by_mcu() != (self.role == Role::Mcu) {
            return Err(LinkError::WrongDirection);
        }
        let session = self.active.ok_or(LinkError::NotEstablished)?;
        if session.next_tx == u32::MAX {
            return Err(LinkError::SeqExhausted);
        }
        if self.role == Role::Mcu {
            self.last_mcu_time_ms = now_ms;
        }
        let len = self.build(
            t,
            session.own_id,
            session.peer_id,
            session.next_tx,
            Some(&session.key),
            payload,
            out,
        )?;
        if let Some(s) = self.active.as_mut() {
            s.next_tx = session.next_tx.saturating_add(1);
        }
        Ok(len)
    }

    /// Judges one received frame.  `reply` receives handshake replies.
    pub fn receive<'a>(
        &mut self,
        bytes: &'a [u8],
        now_ms: u64,
        reply: &mut [u8],
    ) -> Result<Event<'a>, LinkError> {
        self.reply_len = 0;
        let result = self.receive_inner(bytes, now_ms, reply);
        match &result {
            Ok(Event::Message { lost_before, .. }) => {
                self.stats.lost_frames = self.stats.lost_frames.saturating_add(*lost_before);
            }
            Ok(Event::Established { .. }) => {
                self.stats.handshakes = self.stats.handshakes.saturating_add(1);
            }
            Ok(_) => {}
            Err(e) => {
                let counter = match e {
                    LinkError::BadCrc => &mut self.stats.crc_fail,
                    LinkError::BadTag => &mut self.stats.tag_fail,
                    LinkError::Replay => &mut self.stats.replay,
                    LinkError::NoSession | LinkError::WrongSession => &mut self.stats.wrong_session,
                    _ => &mut self.stats.malformed,
                };
                *counter = counter.saturating_add(1);
            }
        }
        result
    }

    fn receive_inner<'a>(
        &mut self,
        bytes: &'a [u8],
        now_ms: u64,
        reply: &mut [u8],
    ) -> Result<Event<'a>, LinkError> {
        let raw = frame::decode(bytes)?;
        let (own, peer) = self.addresses();
        if raw.header.src != peer || raw.header.dst != own {
            return Err(LinkError::WrongAddress);
        }
        let t = MsgType::from_u8(raw.header.msg_type).ok_or(LinkError::UnknownType)?;
        if t.sent_by_mcu() == (self.role == Role::Mcu) {
            return Err(LinkError::WrongDirection);
        }
        match t {
            MsgType::Hello => self.on_hello(&raw, now_ms, reply),
            MsgType::HelloAck => self.on_hello_ack(&raw, now_ms, reply),
            MsgType::HelloFin => self.on_hello_fin(&raw, now_ms),
            MsgType::Nak => self.on_nak(&raw),
            _ => self.on_data(t, &raw, now_ms, reply),
        }
    }

    /// MCU: answer with `HelloAck` under a new key; keep the current session.
    fn on_hello<'a>(
        &mut self,
        raw: &RawFrame<'a>,
        now_ms: u64,
        reply: &mut [u8],
    ) -> Result<Event<'a>, LinkError> {
        let Message::Hello(hello) = msg::decode(MsgType::Hello, raw.payload)? else {
            return Err(LinkError::BadPayload);
        };
        let host_id = auth::session_id(&hello.nonce);
        if raw.header.tx_session != host_id {
            return Err(LinkError::WrongSession);
        }
        if hello.proto != PROTO {
            // Tell a host that is trying to connect, but say nothing while a
            // session is live: `Hello` is untagged, and a Nak provoked by a
            // forged one would be a genuine MCU frame the real host might
            // act on (final review I-2).
            if self.active.is_none() {
                self.reply_len = self
                    .nak(msg::NAK_BAD_VERSION, raw.header.tx_session, reply)
                    .unwrap_or(0);
            }
            return Err(LinkError::BadVersion);
        }
        self.last_mcu_time_ms = now_ms;
        let nonce = self.platform.nonce();
        let session = Session {
            key: auth::session_key(
                &self.platform,
                &self.device_key,
                &nonce,
                &hello.nonce,
                raw.payload,
            ),
            own_id: auth::session_id(&nonce),
            peer_id: host_id,
            next_tx: 1,
            last_rx: 0,
            peer: PeerInfo {
                fw_version: hello.fw_version,
                fw_hash: [0; 32],
                catalog_match: auth::ct_eq(&hello.catalog_digest, &self.identity.catalog_digest),
            },
        };
        let ack = HelloAck {
            proto: PROTO,
            nonce,
            fw_version: self.identity.fw_version,
            fw_hash: self.identity.fw_hash,
            catalog_digest: self.identity.catalog_digest,
        };
        let mut payload = [0u8; 85];
        let n = msg::encode_hello_ack(&ack, &mut payload)?;
        let len = self.build(
            MsgType::HelloAck,
            session.own_id,
            session.peer_id,
            0,
            Some(&session.key),
            payload.get(..n).ok_or(LinkError::BufferTooSmall)?,
            reply,
        )?;
        self.pending = Some(Pending::Mcu {
            session,
            started_ms: now_ms,
        });
        Ok(Event::Reply { len })
    }

    /// Host: verify the MCU holds the key, adopt the session, send `HelloFin`.
    fn on_hello_ack<'a>(
        &mut self,
        raw: &RawFrame<'a>,
        now_ms: u64,
        reply: &mut [u8],
    ) -> Result<Event<'a>, LinkError> {
        let Some(Pending::Host { nonce, hello, .. }) = self.pending else {
            return Err(LinkError::NoSession);
        };
        let Message::HelloAck(ack) = msg::decode(MsgType::HelloAck, raw.payload)? else {
            return Err(LinkError::BadPayload);
        };
        if ack.proto != PROTO {
            return Err(LinkError::BadVersion);
        }
        let own_id = auth::session_id(&nonce);
        let peer_id = auth::session_id(&ack.nonce);
        if raw.header.rx_session != own_id || raw.header.tx_session != peer_id {
            return Err(LinkError::WrongSession);
        }
        let key = auth::session_key(&self.platform, &self.device_key, &ack.nonce, &nonce, &hello);
        self.verify_tag(&key, raw)?;
        let peer = PeerInfo {
            fw_version: ack.fw_version,
            fw_hash: ack.fw_hash,
            catalog_match: auth::ct_eq(&ack.catalog_digest, &self.identity.catalog_digest),
        };
        let fin = HelloFin {
            catalog_digest: self.identity.catalog_digest,
        };
        let mut payload = [0u8; 32];
        let n = msg::encode_hello_fin(&fin, &mut payload)?;
        let reply_len = self.build(
            MsgType::HelloFin,
            own_id,
            peer_id,
            0,
            Some(&key),
            payload.get(..n).ok_or(LinkError::BufferTooSmall)?,
            reply,
        )?;
        self.active = Some(Session {
            key,
            own_id,
            peer_id,
            next_tx: 1,
            last_rx: 0,
            peer,
        });
        self.pending = None;
        self.last_rx_ms = Some(now_ms);
        self.last_mcu_time_ms = raw.header.mcu_time_ms;
        Ok(Event::Established { peer, reply_len })
    }

    /// MCU: the host proved it holds the key; switch to the new session.
    fn on_hello_fin<'a>(
        &mut self,
        raw: &RawFrame<'a>,
        now_ms: u64,
    ) -> Result<Event<'a>, LinkError> {
        let Some(Pending::Mcu { session, .. }) = self.pending else {
            return Err(LinkError::NoSession);
        };
        if raw.header.tx_session != session.peer_id || raw.header.rx_session != session.own_id {
            return Err(LinkError::WrongSession);
        }
        self.verify_tag(&session.key, raw)?;
        let Message::HelloFin(fin) = msg::decode(MsgType::HelloFin, raw.payload)? else {
            return Err(LinkError::BadPayload);
        };
        // The digest already arrived, authenticated, in `Hello`; a `HelloFin`
        // that says otherwise is malformed.
        if auth::ct_eq(&fin.catalog_digest, &self.identity.catalog_digest)
            != session.peer.catalog_match
        {
            return Err(LinkError::BadPayload);
        }
        self.active = Some(session);
        self.pending = None;
        self.last_rx_ms = Some(now_ms);
        Ok(Event::Established {
            peer: session.peer,
            reply_len: 0,
        })
    }

    /// Host: the MCU says it has no session.  A `Nak` is untagged (the MCU
    /// has no key to tag it with), so it is honoured only if it names the
    /// host's current session id; a blind forgery cannot guess that.
    fn on_nak<'a>(&mut self, raw: &RawFrame<'a>) -> Result<Event<'a>, LinkError> {
        let own_id = match (self.active, self.pending) {
            (Some(s), _) => s.own_id,
            (None, Some(Pending::Host { nonce, .. })) => auth::session_id(&nonce),
            _ => return Err(LinkError::NoSession),
        };
        if raw.header.rx_session != own_id {
            return Err(LinkError::WrongSession);
        }
        let Message::Nak(nak) = msg::decode(MsgType::Nak, raw.payload)? else {
            return Err(LinkError::BadPayload);
        };
        if nak.reason == msg::NAK_BAD_VERSION {
            // Only an answer to a handshake in progress.  With a session up
            // the MCU has already accepted this protocol version, so the
            // frame is stale or forged and changes nothing.
            if self.active.is_none() {
                self.pending = None;
            }
            return Err(LinkError::BadVersion);
        }
        self.active = None;
        self.pending = None;
        Ok(Event::PeerReset)
    }

    fn on_data<'a>(
        &mut self,
        t: MsgType,
        raw: &RawFrame<'a>,
        now_ms: u64,
        reply: &mut [u8],
    ) -> Result<Event<'a>, LinkError> {
        self.promote_pending(raw, now_ms);
        let Some(session) = self.active else {
            self.nak_unknown_session(raw, reply);
            return Err(LinkError::NoSession);
        };
        if raw.header.tx_session != session.peer_id || raw.header.rx_session != session.own_id {
            self.nak_unknown_session(raw, reply);
            return Err(LinkError::WrongSession);
        }
        self.verify_tag(&session.key, raw)?;
        if raw.header.seq <= session.last_rx {
            return Err(LinkError::Replay);
        }
        let msg = msg::decode(t, raw.payload)?;
        let lost_before = raw.header.seq - session.last_rx - 1;
        if let Some(s) = self.active.as_mut() {
            s.last_rx = raw.header.seq;
        }
        self.last_rx_ms = Some(now_ms);
        if self.role == Role::Host {
            self.last_mcu_time_ms = raw.header.mcu_time_ms;
        }
        Ok(Event::Message {
            msg,
            mcu_time_ms: raw.header.mcu_time_ms,
            lost_before,
        })
    }

    /// MCU: a data frame that names the pending session and verifies under
    /// its key is the host proving it holds that key, exactly as `HelloFin`
    /// would have.  Switch to it, so one lost `HelloFin` cannot leave the two
    /// ends on different sessions.
    fn promote_pending(&mut self, raw: &RawFrame<'_>, now_ms: u64) {
        let Some(Pending::Mcu { session, .. }) = self.pending else {
            return;
        };
        if raw.header.tx_session != session.peer_id || raw.header.rx_session != session.own_id {
            return;
        }
        if self.verify_tag(&session.key, raw).is_err() {
            return;
        }
        self.active = Some(session);
        self.pending = None;
        self.last_rx_ms = Some(now_ms);
        self.stats.handshakes = self.stats.handshakes.saturating_add(1);
    }

    /// MCU: answer a data frame for a session it does not have, so the host
    /// re-handshakes instead of talking into the void.  The verdict on the
    /// frame does not depend on the reply fitting the buffer.
    fn nak_unknown_session(&mut self, raw: &RawFrame<'_>, reply: &mut [u8]) {
        if self.role == Role::Mcu {
            self.reply_len = self
                .nak(msg::NAK_NO_SESSION, raw.header.tx_session, reply)
                .unwrap_or(0);
        }
    }

    fn addresses(&self) -> (u8, u8) {
        match self.role {
            Role::Mcu => (ADDR_MCU, ADDR_HOST),
            Role::Host => (ADDR_HOST, ADDR_MCU),
        }
    }

    fn verify_tag(&self, key: &[u8; 32], raw: &RawFrame<'_>) -> Result<(), LinkError> {
        if auth::ct_eq(&auth::tag(&self.platform, key, raw.signed), &raw.tag) {
            Ok(())
        } else {
            Err(LinkError::BadTag)
        }
    }

    /// An untagged `Nak` that echoes the sender's session id.
    fn nak(&self, reason: u8, peer_session: u32, out: &mut [u8]) -> Result<usize, LinkError> {
        let mut payload = [0u8; 1];
        let n = msg::encode_nak(reason, &mut payload)?;
        self.build(
            MsgType::Nak,
            0,
            peer_session,
            0,
            None,
            payload.get(..n).ok_or(LinkError::BufferTooSmall)?,
            out,
        )
    }

    /// One complete frame; `key == None` leaves the tag zero (handshake
    /// frames sent before a key exists).
    #[allow(clippy::too_many_arguments)]
    fn build(
        &self,
        t: MsgType,
        tx_session: u32,
        rx_session: u32,
        seq: u32,
        key: Option<&[u8; 32]>,
        payload: &[u8],
        out: &mut [u8],
    ) -> Result<usize, LinkError> {
        let (src, dst) = self.addresses();
        let header = Header {
            msg_type: t as u8,
            src,
            dst,
            tx_session,
            rx_session,
            seq,
            mcu_time_ms: self.last_mcu_time_ms,
        };
        let tag = match key {
            Some(key) => {
                let signed_len = frame::encode_unsigned(&header, payload, out)?;
                let signed = out.get(..signed_len).ok_or(LinkError::BufferTooSmall)?;
                auth::tag(&self.platform, key, signed)
            }
            None => [0u8; TAG_LEN],
        };
        frame::encode(&header, payload, &tag, out)
    }

    /// Test hook: jump the transmit sequence number.
    #[doc(hidden)]
    pub fn force_tx_seq_for_test(&mut self, next: u32) {
        if let Some(s) = self.active.as_mut() {
            s.next_tx = next;
        }
    }
}

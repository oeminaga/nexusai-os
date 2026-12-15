//! Link state machine tests (safety-link plan Task 4).

mod common;
use common::TestPlatform;
use nxsafe_link::auth::{self, Platform};
use nxsafe_link::endpoint::*;
use nxsafe_link::frame::{self, Header, ADDR_HOST, ADDR_MCU, MAX_FRAME, TAG_LEN};
use nxsafe_link::msg::{self, Heartbeat, MsgType};
use nxsafe_link::LinkError;

type Ep = Endpoint<TestPlatform>;

const KEY: [u8; 32] = [0x42; 32];
const DIGEST: [u8; 32] = nxsafe_link::generated::CATALOG_DIGEST;

fn ep(role: Role, seed: u8, key: [u8; 32], digest: [u8; 32]) -> Ep {
    let platform = TestPlatform {
        next_nonce: [seed; 16],
    };
    let identity = Identity {
        fw_version: u32::from(seed),
        fw_hash: [seed; 32],
        catalog_digest: digest,
    };
    Endpoint::new(role, platform, key, identity)
}

fn pair_with(hk: [u8; 32], mk: [u8; 32], hd: [u8; 32], md: [u8; 32]) -> (Ep, Ep) {
    (ep(Role::Host, 0x10, hk, hd), ep(Role::Mcu, 0x20, mk, md))
}
fn pair() -> (Ep, Ep) {
    pair_with(KEY, KEY, DIGEST, DIGEST)
}
fn pair_with_keys(hk: [u8; 32], mk: [u8; 32]) -> (Ep, Ep) {
    pair_with(hk, mk, DIGEST, DIGEST)
}
fn pair_with_digests(hd: [u8; 32], md: [u8; 32]) -> (Ep, Ep) {
    pair_with(KEY, KEY, hd, md)
}
/// A rebooted MCU: no session, a nonce stream the old one never used.
fn fresh_mcu() -> Ep {
    ep(Role::Mcu, 0x30, KEY, DIGEST)
}

/// The three handshake frames, all at `now = 1000`.
fn establish(h: &mut Ep, m: &mut Ep) {
    let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let n = h.start_handshake(1000, &mut a).unwrap();
    let Ok(Event::Reply { len }) = m.receive(&a[..n], 1000, &mut b) else {
        panic!("mcu did not answer hello")
    };
    let Ok(Event::Established { reply_len, .. }) = h.receive(&b[..len], 1000, &mut a) else {
        panic!("host did not accept hello-ack")
    };
    assert!(matches!(
        m.receive(&a[..reply_len], 1000, &mut b),
        Ok(Event::Established { reply_len: 0, .. })
    ));
}

fn send_n_alarm_states(m: &mut Ep, n: u32) -> Vec<Vec<u8>> {
    (0..n)
        .map(|i| {
            let (mut p, mut f) = ([0u8; 600], [0u8; MAX_FRAME]);
            let pl = msg::encode_alarm_state(i, 0, 0, &[], &mut p).unwrap();
            let len = m
                .send(MsgType::AlarmState, &p[..pl], 1100 + u64::from(i), &mut f)
                .unwrap();
            f[..len].to_vec()
        })
        .collect()
}

fn host_heartbeat(h: &mut Ep, now: u64) -> Vec<u8> {
    let hb = Heartbeat {
        rendered_alarm_seq: 0,
        alarms_shown: 0,
        rendered_block_seq: 0,
        shown_mask: 0,
        token: 0,
        frame_counter: 1,
    };
    let (mut p, mut f) = ([0u8; 32], [0u8; MAX_FRAME]);
    let pl = msg::encode_heartbeat(&hb, &mut p).unwrap();
    let len = h.send(MsgType::Heartbeat, &p[..pl], now, &mut f).unwrap();
    f[..len].to_vec()
}

/// Same frame, valid CRC, tag computed under a key the peer does not hold.
fn retag_with_wrong_key(f: Vec<u8>) -> Vec<u8> {
    let raw = frame::decode(&f).unwrap();
    let p = TestPlatform {
        next_nonce: [0; 16],
    };
    let tag = auth::tag(&p, &[0x99; 32], raw.signed);
    let mut out = [0u8; MAX_FRAME];
    let n = frame::encode(&raw.header, raw.payload, &tag, &mut out).unwrap();
    out[..n].to_vec()
}

/// A hand-built untagged frame.
fn raw_frame(msg_type: u8, src: u8, dst: u8, payload: &[u8]) -> Vec<u8> {
    raw_frame_with(msg_type, src, dst, 1, 2, payload)
}

fn raw_frame_with(msg_type: u8, src: u8, dst: u8, tx: u32, rx: u32, payload: &[u8]) -> Vec<u8> {
    let h = Header {
        msg_type,
        src,
        dst,
        tx_session: tx,
        rx_session: rx,
        seq: 1,
        mcu_time_ms: 0,
    };
    let mut out = [0u8; MAX_FRAME];
    let n = frame::encode(&h, payload, &[0; TAG_LEN], &mut out).unwrap();
    out[..n].to_vec()
}

#[test]
fn handshake_establishes_both_ends() {
    let (mut h, mut m) = pair();
    assert_eq!((h.state(), m.state()), (LinkState::Idle, LinkState::Idle));
    assert!(h.peer().is_none());
    establish(&mut h, &mut m);
    assert_eq!(
        (h.state(), m.state()),
        (LinkState::Established, LinkState::Established)
    );
    let (hp, mp) = (h.peer().unwrap(), m.peer().unwrap());
    assert!(hp.catalog_match && mp.catalog_match);
    assert_eq!((hp.fw_version, hp.fw_hash), (0x20, [0x20; 32]));
    assert_eq!(mp.fw_version, 0x10);
    assert_eq!((h.stats().handshakes, m.stats().handshakes), (1, 1));
}

#[test]
fn data_round_trip_and_direction() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let (mut f, mut r, mut p) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME], [0u8; 600]);
    let n = msg::encode_numerics(1, &[], &mut p).unwrap();
    let len = m.send(MsgType::Numerics, &p[..n], 1100, &mut f).unwrap();
    assert!(matches!(
        h.receive(&f[..len], 1101, &mut r),
        Ok(Event::Message {
            msg: msg::Message::Numerics(_),
            lost_before: 0,
            mcu_time_ms: 1100,
        })
    ));
    // The host echoes the last MCU time it saw.
    let hb = host_heartbeat(&mut h, 1105);
    assert_eq!(frame::decode(&hb).unwrap().header.mcu_time_ms, 1100);
    assert!(matches!(
        m.receive(&hb, 1106, &mut r),
        Ok(Event::Message {
            msg: msg::Message::Heartbeat(_),
            ..
        })
    ));
    assert_eq!(
        h.send(MsgType::Numerics, &p[..n], 1101, &mut f),
        Err(LinkError::WrongDirection)
    );
    assert_eq!(
        m.send(MsgType::Heartbeat, &p[..n], 1101, &mut f),
        Err(LinkError::WrongDirection)
    );
    assert_eq!(
        m.send(MsgType::Hello, &[], 1101, &mut f),
        Err(LinkError::WrongDirection)
    );
}

#[test]
fn send_needs_a_session_and_start_needs_the_host() {
    let (mut h, mut m) = pair();
    let mut f = [0u8; MAX_FRAME];
    assert_eq!(
        m.send(MsgType::TechStatus, &[0], 1, &mut f),
        Err(LinkError::NotEstablished)
    );
    assert_eq!(
        h.send(MsgType::TimeSync, &[0; 8], 1, &mut f),
        Err(LinkError::NotEstablished)
    );
    assert_eq!(m.start_handshake(1, &mut f), Err(LinkError::WrongRole));
}

#[test]
fn replay_and_gap() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let frames = send_n_alarm_states(&mut m, 3); // seq 1, 2, 3
    let mut r = [0u8; MAX_FRAME];
    assert!(h.receive(&frames[0], 1200, &mut r).is_ok());
    assert!(matches!(
        h.receive(&frames[2], 1201, &mut r),
        Ok(Event::Message { lost_before: 1, .. })
    ));
    assert_eq!(
        h.receive(&frames[1], 1202, &mut r).unwrap_err(),
        LinkError::Replay
    );
    assert_eq!(
        h.receive(&frames[2], 1203, &mut r).unwrap_err(),
        LinkError::Replay
    );
    assert_eq!((h.stats().replay, h.stats().lost_frames), (2, 1));
}

#[test]
fn wrong_key_fails_handshake() {
    let (mut h, mut m) = pair_with_keys([1; 32], [2; 32]);
    let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let n = h.start_handshake(1000, &mut a).unwrap();
    let Ok(Event::Reply { len }) = m.receive(&a[..n], 1000, &mut b) else {
        panic!()
    };
    assert_eq!(
        h.receive(&b[..len], 1001, &mut a).unwrap_err(),
        LinkError::BadTag
    );
    assert_ne!(h.state(), LinkState::Established);
    assert_eq!(h.stats().tag_fail, 1);
}

// Review Focus 2: an untagged HELLO must not cost the MCU its session.
#[test]
fn forged_hello_does_not_drop_session() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let mut rogue = ep(Role::Host, 0x70, [0xEE; 32], DIGEST);
    let (mut a, mut r, mut f) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let n = rogue.start_handshake(2000, &mut a).unwrap();
    let Ok(Event::Reply { len }) = m.receive(&a[..n], 2000, &mut r) else {
        panic!("mcu must answer any hello")
    };
    assert_eq!(m.state(), LinkState::Established);
    // The rogue cannot finish: it derives a different key.
    assert_eq!(
        rogue.receive(&r[..len], 2000, &mut a).unwrap_err(),
        LinkError::BadTag
    );
    // The real host's traffic still flows on the old session.
    let len = h
        .send(MsgType::TimeSync, &8u64.to_le_bytes(), 2001, &mut f)
        .unwrap();
    assert!(matches!(
        m.receive(&f[..len], 2002, &mut r),
        Ok(Event::Message { .. })
    ));
    let from_mcu = send_n_alarm_states(&mut m, 1).remove(0);
    assert!(h.receive(&from_mcu, 2003, &mut r).is_ok());
    assert_eq!(m.state(), LinkState::Established);
}

// Review Focus 5: one side reboots mid-session.
#[test]
fn mcu_reboot_forces_rehandshake_and_old_frames_die() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let old_from_mcu = send_n_alarm_states(&mut m, 1).remove(0);
    let old_from_host = host_heartbeat(&mut h, 1300);
    let mut m2 = fresh_mcu();
    let (mut r, mut a) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    assert_eq!(
        m2.receive(&old_from_host, 1400, &mut r).unwrap_err(),
        LinkError::NoSession
    );
    let nak_len = m2.take_reply_len();
    assert!(nak_len > 0);
    assert_eq!(m2.take_reply_len(), 0);
    assert!(matches!(
        h.receive(&r[..nak_len], 1401, &mut a),
        Ok(Event::PeerReset)
    ));
    assert_eq!(h.state(), LinkState::Idle);
    establish(&mut h, &mut m2);
    assert_eq!(
        h.receive(&old_from_mcu, 1500, &mut a).unwrap_err(),
        LinkError::WrongSession
    );
    assert_eq!(
        m2.receive(&old_from_host, 1500, &mut r).unwrap_err(),
        LinkError::WrongSession
    );
    assert_eq!(h.stats().handshakes, 2);
}

#[test]
fn host_reboot_rehandshakes_and_old_frames_die() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let old_from_host = host_heartbeat(&mut h, 1300);
    let mut h2 = ep(Role::Host, 0x50, KEY, DIGEST);
    establish(&mut h2, &mut m);
    let mut r = [0u8; MAX_FRAME];
    assert_eq!(
        m.receive(&old_from_host, 1500, &mut r).unwrap_err(),
        LinkError::WrongSession
    );
    let new = host_heartbeat(&mut h2, 1501);
    assert!(m.receive(&new, 1502, &mut r).is_ok());
}

// A NAK is untagged, so it must at least name the host's current session.
#[test]
fn nak_for_another_session_is_ignored() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let mut p = [0u8; 4];
    let n = msg::encode_nak(msg::NAK_NO_SESSION, &mut p).unwrap();
    let forged = raw_frame(MsgType::Nak as u8, ADDR_MCU, ADDR_HOST, &p[..n]); // rx_session 2
    let mut r = [0u8; MAX_FRAME];
    assert_eq!(
        h.receive(&forged, 1200, &mut r).unwrap_err(),
        LinkError::WrongSession
    );
    assert_eq!(h.state(), LinkState::Established);
}

// Review Focus 1: the clock may go backwards or jump.
#[test]
fn silence_is_saturating() {
    let (mut h, mut m) = pair();
    assert_eq!(m.silent_for_ms(700), 700); // never heard from the host
    establish(&mut h, &mut m); // last valid frame at 1000
    assert_eq!(m.silent_for_ms(1600), 600);
    assert!(m.silent_for_ms(1600) > PEER_SILENT_MS);
    assert_eq!(m.silent_for_ms(10), 0);
    assert_eq!(m.silent_for_ms(u64::MAX), u64::MAX - 1000);
    let hb = host_heartbeat(&mut h, 1700);
    let mut r = [0u8; MAX_FRAME];
    m.receive(&hb, 1700, &mut r).unwrap();
    assert_eq!(m.silent_for_ms(1750), 50);
    // A rejected frame does not count as hearing from the peer.
    let _ = m.receive(&hb, 1900, &mut r).unwrap_err();
    assert_eq!(m.silent_for_ms(1950), 250);
}

#[test]
fn handshake_times_out_on_host() {
    let (mut h, _m) = pair();
    let mut a = [0u8; MAX_FRAME];
    h.start_handshake(1000, &mut a).unwrap();
    assert_eq!(h.poll(1999), LinkState::Handshaking);
    assert_eq!(h.poll(500), LinkState::Handshaking); // clock went backwards
    assert_eq!(h.poll(2001), LinkState::Idle);
}

#[test]
fn catalog_mismatch_still_establishes() {
    let (mut h, mut m) = pair_with_digests([1; 32], [2; 32]);
    establish(&mut h, &mut m);
    assert!(!h.peer().unwrap().catalog_match && !m.peer().unwrap().catalog_match);
}

#[test]
fn counters_classify_rejections() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let mut f = send_n_alarm_states(&mut m, 1).remove(0);
    let mut r = [0u8; MAX_FRAME];
    let last = f.len() - 1;
    f[last] ^= 1; // CRC byte
    assert_eq!(h.receive(&f, 1200, &mut r).unwrap_err(), LinkError::BadCrc);
    let g = retag_with_wrong_key(send_n_alarm_states(&mut m, 1).remove(0));
    assert_eq!(h.receive(&g, 1201, &mut r).unwrap_err(), LinkError::BadTag);
    assert_eq!((h.stats().crc_fail, h.stats().tag_fail), (1, 1));
    assert_eq!(
        h.receive(&[0u8; 10], 1202, &mut r).unwrap_err(),
        LinkError::TooShort
    );
    assert_eq!(h.stats().malformed, 1);
}

#[test]
fn address_type_and_direction_checks() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let mut r = [0u8; MAX_FRAME];
    let from_mcu = send_n_alarm_states(&mut m, 1).remove(0);
    assert_eq!(
        m.receive(&from_mcu, 1200, &mut r).unwrap_err(), // its own frame, reflected
        LinkError::WrongAddress
    );
    let unknown = raw_frame(0x7F, ADDR_MCU, ADDR_HOST, &[]);
    assert_eq!(
        h.receive(&unknown, 1200, &mut r).unwrap_err(),
        LinkError::UnknownType
    );
    let wrong_way = raw_frame(MsgType::Heartbeat as u8, ADDR_MCU, ADDR_HOST, &[0; 19]);
    assert_eq!(
        h.receive(&wrong_way, 1200, &mut r).unwrap_err(),
        LinkError::WrongDirection
    );
    assert_eq!(h.stats().malformed, 2);
    assert_eq!(m.stats().malformed, 1);
}

#[test]
fn data_before_a_session() {
    let (mut h, mut m) = pair();
    let mut r = [0u8; MAX_FRAME];
    let data = raw_frame(MsgType::Numerics as u8, ADDR_MCU, ADDR_HOST, &[0; 5]);
    assert_eq!(
        h.receive(&data, 1, &mut r).unwrap_err(),
        LinkError::NoSession
    );
    assert_eq!(h.take_reply_len(), 0); // the host never NAKs
    let hb = raw_frame(MsgType::Heartbeat as u8, ADDR_HOST, ADDR_MCU, &[0; 19]);
    assert_eq!(m.receive(&hb, 1, &mut r).unwrap_err(), LinkError::NoSession);
    let n = m.take_reply_len();
    let nak = frame::decode(&r[..n]).unwrap();
    assert_eq!(nak.header.msg_type, MsgType::Nak as u8);
    assert_eq!(nak.header.rx_session, 1); // echoes the sender's session id
    assert_eq!((h.stats().wrong_session, m.stats().wrong_session), (1, 1));
}

#[test]
fn bad_protocol_version_in_hello_is_nakked() {
    let (_h, mut m) = pair();
    let mut p = [0u8; 64];
    let hello = msg::Hello {
        proto: 2,
        nonce: [5; 16],
        fw_version: 0,
        catalog_digest: DIGEST,
    };
    let n = msg::encode_hello(&hello, &mut p).unwrap();
    let id = auth::session_id(&hello.nonce);
    let f = raw_frame_with(MsgType::Hello as u8, ADDR_HOST, ADDR_MCU, id, 0, &p[..n]);
    let mut r = [0u8; MAX_FRAME];
    assert_eq!(m.receive(&f, 1, &mut r).unwrap_err(), LinkError::BadVersion);
    let n = m.take_reply_len();
    let nak = frame::decode(&r[..n]).unwrap();
    assert_eq!(nak.payload, &[msg::NAK_BAD_VERSION]);
    assert_eq!(m.state(), LinkState::Idle);
}

#[test]
fn seq_exhaustion_is_an_error() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    m.force_tx_seq_for_test(u32::MAX - 1);
    let mut f = [0u8; MAX_FRAME];
    assert!(m.send(MsgType::TechStatus, &[0], 1100, &mut f).is_ok());
    assert_eq!(
        m.send(MsgType::TechStatus, &[0], 1101, &mut f),
        Err(LinkError::SeqExhausted)
    );
}

#[test]
fn nonces_are_fresh_per_handshake() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let first = frame::decode(&host_heartbeat(&mut h, 1100)).unwrap().header;
    establish(&mut h, &mut m);
    let second = frame::decode(&host_heartbeat(&mut h, 1200)).unwrap().header;
    assert_ne!(first.tx_session, second.tx_session);
    assert_ne!(first.rx_session, second.rx_session);
    assert_eq!(second.seq, 1); // sequence restarts with the session
    let _ = TestPlatform {
        next_nonce: [0; 16],
    }
    .nonce();
}

// Review Focus 3 at the endpoint level: nothing a wire can carry may panic,
// establish a session, or be accepted as a message.

fn xorshift(x: &mut u32) -> u32 {
    *x ^= *x << 13;
    *x ^= *x >> 17;
    *x ^= *x << 5;
    *x
}

#[test]
fn garbage_never_panics_or_establishes() {
    let (mut h, mut m) = pair();
    let mut r = [0u8; MAX_FRAME];
    let mut x: u32 = 0x1234_5678;
    for _ in 0..20_000 {
        let mut f = [0u8; 700];
        for b in f.iter_mut() {
            *b = xorshift(&mut x) as u8;
        }
        let len = (xorshift(&mut x) as usize) % 700;
        let _ = h.receive(&f[..len], 1, &mut r);
        let _ = m.receive(&f[..len], 1, &mut r);
    }
    assert_eq!((h.state(), m.state()), (LinkState::Idle, LinkState::Idle));
}

#[test]
fn damaged_valid_frames_are_never_accepted() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let mut r = [0u8; MAX_FRAME];
    let mut x: u32 = 0x9E37_79B9;
    let mut p = [0u8; 600];
    let numerics = [msg::NumericEntry {
        signal_idx: 7,
        part: 0xFF,
        quality: 0,
        value_x10: 720,
        text: "72",
        unit: "bpm",
    }];
    let n = msg::encode_numerics(1, &numerics, &mut p).unwrap();
    for round in 0..2_000u64 {
        let mut f = [0u8; MAX_FRAME];
        let len = m
            .send(MsgType::Numerics, &p[..n], 2000 + round, &mut f)
            .unwrap();
        // One damaged copy: a bit flip, a truncation, or an extension.
        let mut bad = f[..len].to_vec();
        match xorshift(&mut x) % 3 {
            0 => {
                let bit = (xorshift(&mut x) as usize) % (len * 8);
                bad[bit / 8] ^= 1 << (bit % 8);
            }
            1 => bad.truncate((xorshift(&mut x) as usize) % len),
            _ => bad.push(xorshift(&mut x) as u8),
        }
        assert!(h.receive(&bad, 3000, &mut r).is_err(), "round {round}");
        // The intact frame is still accepted afterwards.
        assert!(matches!(
            h.receive(&f[..len], 3000, &mut r),
            Ok(Event::Message { lost_before: 0, .. })
        ));
    }
    assert_eq!(h.state(), LinkState::Established);
    assert_eq!(h.stats().lost_frames, 0);
}

// Final review I-1: the single HelloFin frame is lost during a re-handshake.
// The host is already on the new session, the MCU still on the old one.

/// Runs a handshake up to the point where the host is established, and drops
/// the HelloFin instead of delivering it.
fn handshake_losing_fin(h: &mut Ep, m: &mut Ep, now: u64) {
    let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let n = h.start_handshake(now, &mut a).unwrap();
    let Ok(Event::Reply { len }) = m.receive(&a[..n], now, &mut b) else {
        panic!()
    };
    assert!(matches!(
        h.receive(&b[..len], now, &mut a),
        Ok(Event::Established { .. })
    ));
}

#[test]
fn lost_hello_fin_is_healed_by_the_first_data_frame() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    handshake_losing_fin(&mut h, &mut m, 5000);
    let mut r = [0u8; MAX_FRAME];
    // The host's first frame on the new session proves it holds the key.
    let hb = host_heartbeat(&mut h, 5100);
    assert!(matches!(
        m.receive(&hb, 5100, &mut r),
        Ok(Event::Message {
            msg: msg::Message::Heartbeat(_),
            ..
        })
    ));
    assert!(m.peer().unwrap().catalog_match);
    assert_eq!(m.stats().handshakes, 2);
    // And the MCU now talks on the new session too.
    let from_mcu = send_n_alarm_states(&mut m, 1).remove(0);
    assert!(h.receive(&from_mcu, 5101, &mut r).is_ok());
}

#[test]
fn lost_hello_fin_after_the_pending_handshake_expired_recovers_by_nak() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    handshake_losing_fin(&mut h, &mut m, 5000);
    assert_eq!(
        m.poll(5000 + HANDSHAKE_TIMEOUT_MS + 1),
        LinkState::Established
    ); // old session
    let (mut r, mut a) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let hb = host_heartbeat(&mut h, 6100);
    assert_eq!(
        m.receive(&hb, 6100, &mut r).unwrap_err(),
        LinkError::WrongSession
    );
    let nak_len = m.take_reply_len();
    assert!(
        nak_len > 0,
        "the MCU must tell the host its session is unknown"
    );
    assert!(matches!(
        h.receive(&r[..nak_len], 6101, &mut a),
        Ok(Event::PeerReset)
    ));
    establish(&mut h, &mut m);
    let hb = host_heartbeat(&mut h, 6200);
    assert!(m.receive(&hb, 6200, &mut r).is_ok());
}

// The same on first boot: no old session on the MCU at all.
#[test]
fn lost_hello_fin_on_first_boot_is_healed_too() {
    let (mut h, mut m) = pair();
    handshake_losing_fin(&mut h, &mut m, 1000);
    let mut r = [0u8; MAX_FRAME];
    let hb = host_heartbeat(&mut h, 1100);
    assert!(m.receive(&hb, 1100, &mut r).is_ok());
    assert_eq!(m.state(), LinkState::Established);
}

// A frame tagged under some other key must not promote a pending session.
#[test]
fn pending_session_is_not_promoted_by_a_bad_tag() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let old_peer = m.peer().unwrap();
    handshake_losing_fin(&mut h, &mut m, 5000);
    let mut r = [0u8; MAX_FRAME];
    let forged = retag_with_wrong_key(host_heartbeat(&mut h, 5100));
    assert!(m.receive(&forged, 5100, &mut r).is_err());
    assert_eq!(m.stats().handshakes, 1);
    assert_eq!(m.peer().unwrap(), old_peer);
}

// Final review I-2: a bad-version Hello or Nak must not disturb a live session.
#[test]
fn bad_version_hello_or_nak_does_not_disturb_a_live_session() {
    let (mut h, mut m) = pair();
    establish(&mut h, &mut m);
    let host_id = frame::decode(&host_heartbeat(&mut h, 1100))
        .unwrap()
        .header
        .tx_session;
    let (mut p, mut r) = ([0u8; 64], [0u8; MAX_FRAME]);
    // A Hello that claims the host's session id but an unknown protocol.
    let mut nonce = [9u8; 16];
    nonce[..4].copy_from_slice(&host_id.to_le_bytes());
    let hello = msg::Hello {
        proto: 9,
        nonce,
        fw_version: 0,
        catalog_digest: DIGEST,
    };
    let n = msg::encode_hello(&hello, &mut p).unwrap();
    let f = raw_frame_with(
        MsgType::Hello as u8,
        ADDR_HOST,
        ADDR_MCU,
        host_id,
        0,
        &p[..n],
    );
    assert_eq!(
        m.receive(&f, 1200, &mut r).unwrap_err(),
        LinkError::BadVersion
    );
    assert_eq!(m.take_reply_len(), 0, "no Nak while a session is live");
    assert_eq!(m.state(), LinkState::Established);
    // A forged Nak(BadVersion) naming the host's session id.
    let n = msg::encode_nak(msg::NAK_BAD_VERSION, &mut p).unwrap();
    let nak = raw_frame_with(MsgType::Nak as u8, ADDR_MCU, ADDR_HOST, 0, host_id, &p[..n]);
    assert_eq!(
        h.receive(&nak, 1201, &mut r).unwrap_err(),
        LinkError::BadVersion
    );
    assert_eq!(h.state(), LinkState::Established);
    // Both directions still work.
    let hb = host_heartbeat(&mut h, 1300);
    assert!(m.receive(&hb, 1300, &mut r).is_ok());
}

// A Hello whose header and nonce disagree is refused before anything else.
#[test]
fn hello_with_inconsistent_session_id_is_refused() {
    let (_h, mut m) = pair();
    let mut p = [0u8; 64];
    let hello = msg::Hello {
        proto: 1,
        nonce: [5; 16],
        fw_version: 0,
        catalog_digest: DIGEST,
    };
    let n = msg::encode_hello(&hello, &mut p).unwrap();
    let f = raw_frame(MsgType::Hello as u8, ADDR_HOST, ADDR_MCU, &p[..n]); // tx_session 1
    let mut r = [0u8; MAX_FRAME];
    assert_eq!(
        m.receive(&f, 1, &mut r).unwrap_err(),
        LinkError::WrongSession
    );
    assert_eq!(m.state(), LinkState::Idle);
}

// The Hello is untagged, so its fields are bound into the session key: a
// Hello altered in flight makes the handshake fail instead of being believed.
#[test]
fn hello_altered_in_flight_fails_the_handshake() {
    let (mut h, mut m) = pair();
    let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);
    let n = h.start_handshake(1000, &mut a).unwrap();
    let raw = frame::decode(&a[..n]).unwrap();
    let mut payload = raw.payload.to_vec();
    payload[17] ^= 1; // fw_version
    let altered = raw_frame_with(
        MsgType::Hello as u8,
        ADDR_HOST,
        ADDR_MCU,
        raw.header.tx_session,
        0,
        &payload,
    );
    let Ok(Event::Reply { len }) = m.receive(&altered, 1000, &mut b) else {
        panic!()
    };
    assert_eq!(
        h.receive(&b[..len], 1001, &mut a).unwrap_err(),
        LinkError::BadTag
    );
}

// A reply buffer that cannot hold the Nak must not change the verdict.
#[test]
fn nak_that_does_not_fit_keeps_the_real_error() {
    let (_h, mut m) = pair();
    let hb = raw_frame(MsgType::Heartbeat as u8, ADDR_HOST, ADDR_MCU, &[0; 19]);
    let mut tiny = [0u8; 8];
    assert_eq!(
        m.receive(&hb, 1, &mut tiny).unwrap_err(),
        LinkError::NoSession
    );
    assert_eq!(m.take_reply_len(), 0);
}

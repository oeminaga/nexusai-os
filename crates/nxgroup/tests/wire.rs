//! Wire frames: every message survives the trip, nothing damaged is accepted.

use hmac::{Hmac, Mac};
use nxgroup::wire::{decode, encode, peek_from, Platform, Replay, WireError, FRAME_MAX, TAG_LEN};
use nxgroup::*;
use sha2::Sha256;

struct Real;
impl Platform for Real {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        for p in parts {
            mac.update(p);
        }
        mac.finalize().into_bytes().into()
    }
}

const KEY: [u8; 32] = [9; 32];
const DECL: [u8; 32] = [3; 32];
const ME: MemberId = MemberId(1);
const HEADER: usize = 39;

/// Decode with a fresh replay window.
fn dec(key: &[u8; 32], decl: &[u8; 32], f: &[u8]) -> Result<(MemberId, u64, Msg), WireError> {
    decode(&Real, key, decl, ME, &mut Replay::new(), f)
}

fn entry(len: usize) -> Entry {
    let mut body = [0u8; ENTRY_MAX];
    for (i, b) in body.iter_mut().enumerate().take(len) {
        *b = i as u8 ^ 0x5a;
    }
    Entry {
        term: 7,
        index: 1234567,
        kind: EntryKind::AuditHead,
        len: len as u8,
        body,
    }
}

fn all() -> Vec<Msg> {
    vec![
        Msg::Heartbeat {
            term: 1,
            commit: 2,
            stamp: u64::MAX,
        },
        Msg::HeartbeatAck { term: 3, stamp: 4 },
        Msg::VoteReq {
            term: 5,
            last_index: 6,
            last_term: 7,
            pre: true,
        },
        Msg::VoteReq {
            term: 5,
            last_index: 6,
            last_term: 7,
            pre: false,
        },
        Msg::VoteAck {
            term: 8,
            granted: true,
            pre: false,
        },
        Msg::VoteAck {
            term: 8,
            granted: false,
            pre: true,
        },
        Msg::Append {
            term: 9,
            prev_index: 10,
            prev_term: 11,
            commit: 12,
            entry: None,
        },
        Msg::Append {
            term: 9,
            prev_index: 10,
            prev_term: 11,
            commit: 12,
            entry: Some(entry(0)),
        },
        Msg::Append {
            term: 9,
            prev_index: 10,
            prev_term: 11,
            commit: 12,
            entry: Some(entry(ENTRY_MAX)),
        },
        Msg::AppendAck {
            term: 13,
            index: 14,
            ok: true,
        },
        Msg::AppendAck {
            term: 13,
            index: 14,
            ok: false,
        },
    ]
}

fn frame(msg: &Msg) -> Vec<u8> {
    let mut buf = [0u8; FRAME_MAX];
    let n = encode(
        &Real,
        &KEY,
        &DECL,
        MemberId(2),
        ME,
        77,
        [0, 0],
        msg,
        &mut buf,
    );
    buf[..n].to_vec()
}

#[test]
fn every_message_round_trips() {
    for msg in all() {
        let f = frame(&msg);
        assert!(f.len() <= FRAME_MAX);
        assert_eq!(dec(&KEY, &DECL, &f), Ok((MemberId(2), 77, msg)));
    }
}

#[test]
fn any_flipped_bit_is_refused() {
    for msg in all() {
        let f = frame(&msg);
        for i in 0..f.len() {
            let mut g = f.clone();
            g[i] ^= 0x01;
            let r = dec(&KEY, &DECL, &g);
            assert!(r.is_err(), "byte {i} of {msg:?}");
            if i >= 15 {
                assert_eq!(r, Err(WireError::Tag));
            }
        }
    }
}

#[test]
fn another_declaration_is_refused_before_anything_else() {
    let f = frame(&all()[0]);
    assert_eq!(dec(&KEY, &[4; 32], &f), Err(WireError::DeclMismatch));
}

#[test]
fn another_key_is_refused() {
    let f = frame(&all()[0]);
    assert_eq!(dec(&[8; 32], &DECL, &f), Err(WireError::Tag));
}

#[test]
fn every_truncation_is_refused_without_a_panic() {
    for msg in all() {
        let f = frame(&msg);
        for n in 0..f.len() {
            assert!(dec(&KEY, &DECL, &f[..n]).is_err());
        }
    }
    assert_eq!(dec(&KEY, &DECL, &[]), Err(WireError::Short));
}

/// A frame whose tag is right but whose message is not one we know.
#[test]
fn authentic_garbage_is_bad_msg() {
    for (kind, body_len) in [(0u8, 0usize), (99, 8), (1, 3), (5, 200)] {
        let mut f = frame(&all()[0]);
        f.truncate(HEADER);
        f.push(kind);
        f.extend(std::iter::repeat_n(0xee, body_len.min(FRAME_MAX)));
        let tag = Real.hmac_sha256(&KEY, &[&f]);
        f.extend_from_slice(&tag[..TAG_LEN]);
        let r = dec(&KEY, &DECL, &f);
        assert!(
            matches!(r, Err(WireError::BadMsg | WireError::Short)),
            "{kind}: {r:?}"
        );
    }
    // An entry kind nobody defined, and an entry longer than it says.
    let mut f = frame(&all()[7]);
    let n = f.len() - TAG_LEN;
    f.truncate(n);
    f[HEADER + 1 + 33 + 16] = 200; // entry kind
    let tag = Real.hmac_sha256(&KEY, &[&f]);
    f.extend_from_slice(&tag[..TAG_LEN]);
    assert_eq!(dec(&KEY, &DECL, &f), Err(WireError::BadMsg));
}

/// Security review 2026-12-09: a frame bounced back at its sender must not
/// be accepted, let alone read as "another board has my number".
#[test]
fn a_reflected_frame_is_refused() {
    let mut buf = [0u8; FRAME_MAX];
    let n = encode(
        &Real,
        &KEY,
        &DECL,
        ME,
        MemberId(2),
        1,
        [0, 0],
        &all()[0],
        &mut buf,
    );
    assert_eq!(peek_from(&buf[..n]), Some(ME));
    assert_eq!(dec(&KEY, &DECL, &buf[..n]), Err(WireError::NotForMe));
    // Even one addressed to us that claims to be from us.
    let n = encode(&Real, &KEY, &DECL, ME, ME, 1, [0, 0], &all()[0], &mut buf);
    assert_eq!(dec(&KEY, &DECL, &buf[..n]), Err(WireError::FromSelf));
}

#[test]
fn a_replayed_or_older_frame_is_refused() {
    let mut win = Replay::new();
    let mut frames = Vec::new();
    for seq in [5u64, 6, 9] {
        let mut buf = [0u8; FRAME_MAX];
        let n = encode(
            &Real,
            &KEY,
            &DECL,
            MemberId(2),
            ME,
            seq,
            [0, 0],
            &all()[0],
            &mut buf,
        );
        frames.push(buf[..n].to_vec());
    }
    let mut go = |i: usize| decode(&Real, &KEY, &DECL, ME, &mut win, &frames[i]).map(|r| r.1);
    assert_eq!(go(0), Ok(5));
    assert_eq!(go(0), Err(WireError::Replay));
    assert_eq!(go(2), Ok(9));
    assert_eq!(go(1), Err(WireError::Replay));
    // Another sender has its own window.
    let mut buf = [0u8; FRAME_MAX];
    let n = encode(
        &Real,
        &KEY,
        &DECL,
        MemberId(3),
        ME,
        1,
        [0, 0],
        &all()[0],
        &mut buf,
    );
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut win, &buf[..n]).map(|r| r.1),
        Ok(1)
    );
    // A damaged frame does not move the window.
    let mut bad = frames[2].clone();
    bad[30] ^= 1;
    let mut w2 = Replay::new();
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut w2, &bad),
        Err(WireError::Tag)
    );
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut w2, &frames[0]).map(|r| r.1),
        Ok(5)
    );
}

/// Security review 2026-12-09: the pair key is fixed and a restarted
/// receiver's window is empty, so a frame recorded before the restart must
/// fail on the session nonce, not on the window.
#[test]
fn a_frame_from_an_earlier_session_is_refused() {
    let peer = MemberId(2);
    let mk = |seq: u64, to_nonce: u64| {
        let mut buf = [0u8; FRAME_MAX];
        let n = encode(
            &Real,
            &KEY,
            &DECL,
            peer,
            ME,
            seq,
            [0xAAAA, to_nonce],
            &all()[0],
            &mut buf,
        );
        buf[..n].to_vec()
    };
    // Session 1 of the receiver (nonce 111): a frame made for it is accepted.
    let old = mk(5, 111);
    let mut s1 = Replay::with_nonce(111);
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut s1, &old).map(|r| r.1),
        Ok(5)
    );
    assert_eq!(s1.peer_nonce(peer), 0xAAAA);
    // The receiver restarts (nonce 222, empty window): the recorded frame
    // is refused although its tag and sequence would pass.
    let mut s2 = Replay::with_nonce(222);
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut s2, &old),
        Err(WireError::Stale)
    );
    // The sender's nonce was learned, so the answer reaches the peer; the
    // peer's next frame, made for 222, is accepted.
    assert_eq!(s2.peer_nonce(peer), 0xAAAA);
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut s2, &mk(6, 222)).map(|r| r.1),
        Ok(6)
    );
    // A sender that has not learned the nonce yet (0) is refused too.
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut s2, &mk(7, 0)),
        Err(WireError::Stale)
    );
    // A stale frame does not move the window.
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut s2, &mk(7, 222)).map(|r| r.1),
        Ok(7)
    );
    // The nonces are under the tag.
    let mut forged = mk(8, 111);
    forged[31..39].copy_from_slice(&222u64.to_le_bytes());
    assert_eq!(
        decode(&Real, &KEY, &DECL, ME, &mut s2, &forged),
        Err(WireError::Tag)
    );
}

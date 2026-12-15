#![no_main]

//! Fuzz the redundancy group wire (2026-12-09): whatever arrives on the
//! group's UDP port.  The input is split at little-endian u16 length
//! prefixes; each chunk is decoded as a frame with a fixed key.  A frame
//! that decodes must encode back to the same bytes, and its message is
//! fed to a follower, a leader-to-be and a witness.  A second pass skips
//! the tag check by re-signing the chunk, so the message parser and the
//! state machine see hostile content and not only hostile tags.  Nothing
//! may panic and no member may overflow its output buffer.

use hmac::{Hmac, Mac};
use libfuzzer_sys::fuzz_target;
use nxgroup::wire::{decode, encode, Platform, Replay, FRAME_MAX, TAG_LEN};
use nxgroup::{
    Config, Group, Input, MemberId, OutBuf, Persisted, Timing, WitnessKind, MAX_MEMBERS,
};
use sha2::Sha256;

struct Real;

impl Platform for Real {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
}

const KEY: [u8; 32] = [0x42; 32];
const DECL: [u8; 32] = [0x17; 32];

fn member(me: u8) -> Group {
    let mut members = [None; MAX_MEMBERS];
    for (i, m) in members.iter_mut().enumerate().take(3) {
        *m = Some(MemberId(i as u8 + 1));
    }
    let cfg = Config {
        me: MemberId(me),
        members,
        witness: WitnessKind::Member(MemberId(3)),
        has_fence: true,
        timing: Timing {
            heartbeat_ms: 100,
            lease_ms: 1000,
            elect_min_ms: 1500,
            elect_max_ms: 3000,
        },
        decl_hash: DECL,
    };
    Group::new(cfg, Persisted::default(), 1, 0)
}

fuzz_target!(|data: &[u8]| {
    let mut groups = [member(1), member(2), member(3)];
    let mut now = 0u64;
    let mut rest = data;
    while rest.len() >= 2 {
        let len = (u16::from_le_bytes([rest[0], rest[1]]) as usize).min(rest.len() - 2);
        let (chunk, tail) = rest[2..].split_at(len);
        rest = tail;
        now += 37;

        let mut signed = [0u8; FRAME_MAX];
        let mut frames: [&[u8]; 2] = [chunk, &[]];
        if chunk.len() > TAG_LEN && chunk.len() <= FRAME_MAX {
            let n = chunk.len() - TAG_LEN;
            signed[..n].copy_from_slice(&chunk[..n]);
            let tag = Real.hmac_sha256(&KEY, &[&chunk[..n]]);
            signed[n..chunk.len()].copy_from_slice(&tag[..TAG_LEN]);
            frames[1] = &signed[..chunk.len()];
        }
        for frame in frames {
            let me = MemberId(frame.get(14).copied().unwrap_or(1));
            let Ok((from, seq, msg)) = decode(&Real, &KEY, &DECL, me, &mut Replay::new(), frame)
            else {
                continue;
            };
            let mut back = [0u8; FRAME_MAX];
            // The two session nonces are header fields (bytes 23..39) that
            // `decode` checks but does not return: take them from the frame.
            let nonce = |at: usize| {
                let mut b = [0u8; 8];
                b.copy_from_slice(&frame[at..at + 8]);
                u64::from_le_bytes(b)
            };
            let nonces = [nonce(23), nonce(31)];
            let n = encode(&Real, &KEY, &DECL, from, me, seq, nonces, &msg, &mut back);
            assert_eq!(&back[..n], frame);
            for g in groups.iter_mut() {
                let mut out = OutBuf::new();
                g.step(now, Input::Tick, &mut out);
                g.step(now, Input::Recv { from, msg }, &mut out);
                assert_eq!(out.dropped(), 0);
            }
        }
    }
});

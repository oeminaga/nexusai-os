#![no_main]

//! Fuzz the safety link (2026-11-17, safety-link plan Task 7): everything the
//! wire between the host and the safety MCU can carry.  The input is split
//! into chunks at each little-endian u16 length prefix.  Every chunk is fed,
//! as a frame, to an established host endpoint and an established MCU
//! endpoint (real HMAC, fixed key and nonces), then to the payload decoder
//! under every message type.  Replies the endpoints produce are fed back to
//! the other side.  Nothing may panic, and every decoded view is walked in
//! full so a view that validated badly cannot hide.

use hmac::{Hmac, Mac};
use libfuzzer_sys::fuzz_target;
use nxsafe_link::auth::Platform;
use nxsafe_link::endpoint::{Endpoint, Event, Identity, Role};
use nxsafe_link::frame::MAX_FRAME;
use nxsafe_link::generated::CATALOG_DIGEST;
use nxsafe_link::msg::{self, Message, MsgType};
use sha2::Sha256;

struct Fixed(u8);

impl Platform for Fixed {
    fn hmac_sha256(&self, key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
        for part in parts {
            mac.update(part);
        }
        mac.finalize().into_bytes().into()
    }
    fn nonce(&mut self) -> [u8; 16] {
        self.0 = self.0.wrapping_add(1);
        [self.0; 16]
    }
}

fn endpoint(role: Role, seed: u8) -> Endpoint<Fixed> {
    let identity = Identity {
        fw_version: 1,
        fw_hash: [seed; 32],
        catalog_digest: CATALOG_DIGEST,
    };
    Endpoint::new(role, Fixed(seed), [0x42; 32], identity)
}

fn walk(m: &Message<'_>) {
    match m {
        Message::AlarmState(a) => assert_eq!(a.entries().count(), usize::from(a.count)),
        Message::Numerics(n) => assert_eq!(n.entries().count(), usize::from(n.count)),
        Message::TechStatus(t) => assert_eq!(t.entries().count(), usize::from(t.count)),
        Message::SettingsEcho(s) => assert_eq!(s.entries().count(), usize::from(s.count)),
        Message::SettingsPropose(s) => assert_eq!(s.entries().count(), usize::from(s.count)),
        Message::Wave(w) => {
            for ch in 0..w.channels {
                assert!(w.signal(ch).is_some());
                for i in 0..w.n {
                    assert!(w.sample(ch, i).is_some());
                }
            }
        }
        _ => {}
    }
}

const TYPES: [u8; 13] = [
    0x01, 0x02, 0x03, 0x04, 0x10, 0x11, 0x12, 0x13, 0x14, 0x20, 0x21, 0x22, 0x23,
];

fuzz_target!(|data: &[u8]| {
    let mut host = endpoint(Role::Host, 0x10);
    let mut mcu = endpoint(Role::Mcu, 0x20);
    let (mut a, mut b) = ([0u8; MAX_FRAME], [0u8; MAX_FRAME]);

    // Bring the session up so data frames reach the deep checks.
    let n = host.start_handshake(0, &mut a).unwrap();
    let Ok(Event::Reply { len }) = mcu.receive(&a[..n], 0, &mut b) else {
        panic!("handshake step 2")
    };
    let Ok(Event::Established { reply_len, .. }) = host.receive(&b[..len], 0, &mut a) else {
        panic!("handshake step 3")
    };
    assert!(matches!(
        mcu.receive(&a[..reply_len], 0, &mut b),
        Ok(Event::Established { .. })
    ));

    let mut rest = data;
    let mut now = 1u64;
    while rest.len() >= 2 {
        let want = usize::from(u16::from_le_bytes([rest[0], rest[1]])) % 700;
        rest = &rest[2..];
        let take = want.min(rest.len());
        let (chunk, tail) = rest.split_at(take);
        rest = tail;
        now += 7;

        // As a frame, to both ends; a reply goes to the other end.
        let mut reply = [0u8; MAX_FRAME];
        let mut scratch = [0u8; MAX_FRAME];
        match host.receive(chunk, now, &mut reply) {
            Ok(Event::Message { msg, .. }) => walk(&msg),
            Ok(Event::Reply { len }) | Ok(Event::Established { reply_len: len, .. }) => {
                let _ = mcu.receive(&reply[..len], now, &mut scratch);
            }
            _ => {}
        }
        match mcu.receive(chunk, now, &mut reply) {
            Ok(Event::Message { msg, .. }) => walk(&msg),
            Ok(Event::Reply { len }) => {
                let _ = host.receive(&reply[..len], now, &mut scratch);
            }
            Ok(_) => {}
            Err(_) => {
                let len = mcu.take_reply_len();
                let _ = host.receive(&reply[..len], now, &mut scratch);
            }
        }
        let _ = host.poll(now);
        let _ = mcu.poll(now);

        // As a bare payload, under every message type.
        for t in TYPES {
            if let Ok(m) = msg::decode(MsgType::from_u8(t).unwrap(), chunk) {
                walk(&m);
            }
        }
    }
});

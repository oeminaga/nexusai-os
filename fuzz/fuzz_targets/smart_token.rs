#![no_main]

//! Fuzz the real SMART settings-file and access-token parsers (2026-12-23).
//! The first byte picks one.  The signature check always says yes, so the
//! claim code is reached too.  No input may panic.

extern crate alloc;

use libfuzzer_sys::fuzz_target;

#[allow(dead_code)]
#[path = "../../src/kernel/smart_json.rs"]
mod smart_json;
#[allow(dead_code)]
#[path = "../../src/kernel/smart_rs.rs"]
mod smart_rs;

use smart_rs::{Alg, Client, Conf, Key, PubKey};

fn conf() -> Conf {
    Conf {
        seq: 1,
        base_url: "https://d/fhir".into(),
        issuer: "https://i".into(),
        authorization_endpoint: None,
        token_endpoint: "https://i/t".into(),
        capabilities: Vec::new(),
        grants: Vec::new(),
        max_token_seconds: 300,
        keys: vec![Key {
            kid: "k".into(),
            alg: Alg::Es384,
            key: PubKey::P384 {
                x: [0; 48],
                y: [0; 48],
            },
        }],
        clients: vec![Client {
            id: "c".into(),
            certs: vec![[0; 32]],
        }],
    }
}

/// base64url of raw bytes, so the fuzzer need not learn the alphabet.
fn b64(data: &[u8]) -> Vec<u8> {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = Vec::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i)) as usize & 63]);
        }
    }
    out
}

fuzz_target!(|data: &[u8]| {
    let Some((&pick, rest)) = data.split_first() else {
        return;
    };
    let check = |token: &[u8]| {
        let _ = smart_rs::check_token(&conf(), 0, &[0; 32], token, Some(1000), &|_, _, _| true);
    };
    match pick % 4 {
        0 => {
            if let Ok(c) = smart_rs::parse_conf(rest) {
                assert!(smart_json::parse(&smart_rs::discovery(&c)).is_ok());
            }
        }
        1 => check(rest),
        2 => {
            let mut t = b64(br#"{"alg":"ES384","kid":"k"}"#);
            t.push(b'.');
            t.extend(b64(rest));
            t.extend_from_slice(b".AA");
            check(&t);
        }
        _ => {
            let _ = smart_rs::bearer(&[(b"authorization", rest)]);
        }
    }
});

//! Host tests for the KV-snapshot file's prefix-text hash (2026-11-03): the
//! `KVS2` format, which lets a booting kernel adopt the stored token ids of
//! a system prompt instead of BPE-tokenizing it again (operator: "no need to
//! tokenize during the process, just add them to the prompts as vectors").
//! Mounts the real `kv_snapshot_persist.rs` with a sha256 shim over the same
//! `sha2` crate the kernel's `crypto::sha256` uses.

extern crate alloc;

mod kernel {
    pub mod crypto {
        pub fn sha256(data: &[u8]) -> [u8; 32] {
            use sha2::{Digest, Sha256};
            Sha256::digest(data).into()
        }
    }
}

#[allow(dead_code)]
#[path = "../src/kernel/kv_snapshot_persist.rs"]
mod kv_snapshot_persist;

use kv_snapshot_persist::*;

fn crc(data: &[u8]) -> u32 {
    data.iter()
        .fold(0x1234_5678u32, |a, &b| a.rotate_left(5) ^ u32::from(b))
}

fn key(tokens: &[u32]) -> SnapshotKey {
    SnapshotKey {
        model_card_hash: 0xC0FF_EE00,
        manifest_path: String::from("disk-blob:7602176"),
        backend_tag: 0x80,
        token_sha256: token_sha256(tokens),
    }
}

#[test]
fn kvs2_roundtrips_text_hash() {
    let tokens: Vec<u32> = (100..140).collect();
    let kv: Vec<f32> = (0..64).map(|i| i as f32 * 0.25).collect();
    let text_sha = prefix_binding_sha256(b"qwen2-fp", b"<|im_start|>system\nGUI prompt");
    let mut out = Vec::new();
    serialize_with_text(&key(&tokens), &text_sha, &tokens, &kv, &crc, &mut out);
    assert_eq!(&out[..4], b"KVS2");
    assert_eq!(out.len(), serialized_len(17, tokens.len(), kv.len(), true));
    let parsed = parse(&out, &crc).expect("parses");
    assert_eq!(parsed.text_sha256, Some(text_sha));
    assert_eq!(parsed.key, key(&tokens));
    assert_eq!(parsed.tokens, tokens);
    assert_eq!(parsed.kv, kv);
}

#[test]
fn kvs1_has_no_text_hash() {
    let tokens: Vec<u32> = (1..10).collect();
    let mut out = Vec::new();
    serialize(&key(&tokens), &tokens, &[1.0, 2.0], &crc, &mut out);
    assert_eq!(&out[..4], b"KVS1");
    assert_eq!(out.len(), serialized_len(17, tokens.len(), 2, false));
    let parsed = parse(&out, &crc).expect("parses");
    assert_eq!(parsed.text_sha256, None);
    assert_eq!(parsed.tokens, tokens);
}

#[test]
fn adopt_requires_matching_text_hash() {
    let text = b"<|im_start|>system\nA";
    let stored = prefix_binding_sha256(b"fp", text);
    assert!(adoptable(Some(&stored), b"fp", text));
    assert!(!adoptable(Some(&stored), b"fp", b"<|im_start|>system\nB"));
}

/// 2026-11-03 review: the ids must also be bound to the TOKENIZER that
/// produced them -- a kernel whose tokenizer encodes differently (or a seed
/// baked by an older kernel) must re-tokenize, not adopt stale ids.
#[test]
fn adopt_rejects_a_different_tokenizer_fingerprint() {
    let text = b"<|im_start|>system\nA";
    let stored = prefix_binding_sha256(b"epoch1-qwen2", text);
    assert!(!adoptable(Some(&stored), b"epoch2-qwen2", text));
}

#[test]
fn adopt_rejects_kvs1() {
    assert!(!adoptable(None, b"fp", b"anything"));
}

#[test]
fn kvs2_truncation_and_bad_magic_fail_cleanly() {
    let tokens: Vec<u32> = (1..5).collect();
    let mut out = Vec::new();
    serialize_with_text(&key(&tokens), &[7; 32], &tokens, &[0.5], &crc, &mut out);
    for end in 0..out.len() {
        assert!(
            parse(&out[..end], &crc).is_err(),
            "truncated at {end} parsed"
        );
    }
    out[3] = b'9';
    assert_eq!(parse(&out, &crc).unwrap_err(), PersistError::BadMagic);
}

/// Board-sized config (2026-11-03 bake panic): the engine stores
/// `vocab_size` as `usize`, whose `to_le_bytes()` is 8 bytes — copying that
/// into the 4-byte field panicked `llm planner open` on the 0.5B.  The
/// fingerprint packs it as a little-endian u32.
#[test]
fn tokenizer_fingerprint_packs_usize_vocab_as_u32() {
    let fp = tokenizer_fingerprint(1, 3, 151_936usize, 151_643);
    let mut want = [0u8; 13];
    want[..4].copy_from_slice(&1u32.to_le_bytes());
    want[4] = 3;
    want[5..9].copy_from_slice(&151_936u32.to_le_bytes());
    want[9..13].copy_from_slice(&151_643u32.to_le_bytes());
    assert_eq!(fp, want);
}

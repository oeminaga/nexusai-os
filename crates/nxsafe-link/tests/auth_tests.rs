//! Session key + frame tag tests (safety-link plan Task 2).

mod common;
use common::TestPlatform;
use nxsafe_link::auth::*;

fn platform() -> TestPlatform {
    TestPlatform {
        next_nonce: [0; 16],
    }
}

#[test]
fn session_key_matches_hkdf_crate() {
    let (dk, m, h) = ([0x0b; 32], [1u8; 16], [2u8; 16]);
    let mut salt = [0u8; 32];
    salt[..16].copy_from_slice(&m);
    salt[16..].copy_from_slice(&h);
    let mut want = [0u8; 32];
    let hello = b"the hello payload";
    let info = [KDF_INFO, hello].concat();
    hkdf::Hkdf::<sha2::Sha256>::new(Some(&salt), &dk)
        .expand(&info, &mut want)
        .unwrap();
    assert_eq!(session_key(&platform(), &dk, &m, &h, hello), want);
}

#[test]
fn key_depends_on_both_nonces_and_their_order() {
    let p = platform();
    let k = session_key(&p, &[9; 32], &[1; 16], &[2; 16], b"hello");
    assert_ne!(k, session_key(&p, &[9; 32], &[2; 16], &[1; 16], b"hello"));
    assert_ne!(k, session_key(&p, &[9; 32], &[1; 16], &[3; 16], b"hello"));
    assert_ne!(k, session_key(&p, &[8; 32], &[1; 16], &[2; 16], b"hello"));
    // The Hello payload is bound into the key.
    assert_ne!(k, session_key(&p, &[9; 32], &[1; 16], &[2; 16], b"hellp"));
}

#[test]
fn tag_is_truncated_hmac() {
    let p = platform();
    let full = p.hmac_sha256(&[7; 32], &[b"hello"]);
    assert_eq!(tag(&p, &[7; 32], b"hello"), full[..16]);
}

#[test]
fn ct_eq_cases() {
    assert!(ct_eq(b"abcd", b"abcd"));
    assert!(!ct_eq(b"abcd", b"abce"));
    assert!(!ct_eq(b"abc", b"abcd"));
    assert!(ct_eq(b"", b""));
}

#[test]
fn session_id_is_le_prefix() {
    let nonce = [0x44, 0x33, 0x22, 0x11, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    assert_eq!(session_id(&nonce), 0x1122_3344);
}

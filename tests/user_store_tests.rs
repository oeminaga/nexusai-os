//! Host tests for `src/kernel/user_store_codec.rs` (2026-11-15, device user
//! management — plan 1 of the USB MTP recording-export work).  The codec is
//! the on-disk format of `/etc/agentic/users.db` plus the pure rules the
//! store enforces (username shape, role labels, bootstrap, last-admin), so a
//! wrong answer here is a lockout or an unauthorised account on the device.

extern crate alloc;

#[allow(dead_code)]
#[path = "../src/kernel/user_store_codec.rs"]
mod user_store_codec;

use user_store_codec::*;

fn rec(name: &str, id: u32, role: u8, active: bool) -> UserRecord {
    UserRecord {
        name: name.into(),
        id,
        role,
        salt: [id as u8; 16],
        hash: [0xA0 ^ id as u8; 32],
        totp_wrapped: vec![0x5A; 48],
        active,
    }
}

const KEY: [u8; 32] = [0x11; 32];

fn file(records: Vec<UserRecord>) -> UserFile {
    let next_id = records.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    UserFile { next_id, records }
}

#[test]
fn roundtrip_two_records() {
    let input = file(vec![rec("admin1", 1, 0, true), rec("nurse1", 2, 1, false)]);
    let bytes = encode(&input, &KEY);
    assert_eq!(decode(&bytes, &KEY).expect("decode"), input);
}

#[test]
fn empty_store_roundtrips() {
    let empty = UserFile {
        next_id: 1,
        records: Vec::new(),
    };
    assert_eq!(decode(&encode(&empty, &KEY), &KEY).expect("decode"), empty);
}

#[test]
fn digest_mismatch_rejected() {
    let mut bytes = encode(
        &file(vec![rec("admin1", 1, 0, true), rec("nurse1", 2, 1, false)]),
        &KEY,
    );
    let mid = bytes.len() / 2;
    bytes[mid] ^= 0x01;
    assert_eq!(decode(&bytes, &KEY), Err(CodecError::Digest));
}

#[test]
fn truncated_rejected() {
    let bytes = encode(&file(vec![rec("admin1", 1, 0, true)]), &KEY);
    for n in 0..bytes.len() {
        assert!(
            decode(&bytes[..n], &KEY).is_err(),
            "prefix of {n} bytes decoded"
        );
    }
}

#[test]
fn bad_magic_rejected() {
    let mut bytes = encode(&file(vec![rec("admin1", 1, 0, true)]), &KEY);
    bytes[7] = b'2';
    assert_eq!(decode(&bytes, &KEY), Err(CodecError::BadMagic));
}

/// A digest-valid file whose body breaks a rule must still be refused: the
/// digest proves integrity, not validity.
fn reseal(mut body: Vec<u8>) -> Vec<u8> {
    use hmac::{Hmac, Mac};
    let mut m = <Hmac<sha2::Sha256> as Mac>::new_from_slice(&KEY).unwrap();
    m.update(&body);
    body.extend_from_slice(&m.finalize().into_bytes());
    body
}

fn body_of(records: &[UserRecord]) -> Vec<u8> {
    let b = encode(&file(records.to_vec()), &KEY);
    b[..b.len() - 32].to_vec()
}

#[test]
fn duplicate_name_rejected() {
    let body = body_of(&[rec("nurse1", 1, 1, true), rec("nurse1", 2, 1, true)]);
    assert_eq!(decode(&reseal(body), &KEY), Err(CodecError::Duplicate));
}

#[test]
fn duplicate_id_rejected() {
    let body = body_of(&[rec("nurse1", 3, 1, true), rec("nurse2", 3, 1, true)]);
    assert_eq!(decode(&reseal(body), &KEY), Err(CodecError::Duplicate));
}

#[test]
fn bad_role_rejected() {
    let body = body_of(&[rec("nurse1", 1, 9, true)]);
    assert_eq!(decode(&reseal(body), &KEY), Err(CodecError::BadRole));
}

#[test]
fn bad_name_in_file_rejected() {
    let body = body_of(&[rec("Nurse1", 1, 1, true)]);
    assert_eq!(decode(&reseal(body), &KEY), Err(CodecError::BadName));
}

#[test]
fn too_many_rejected() {
    let many: Vec<UserRecord> = (1..=33)
        .map(|i| rec(&format!("u{i}"), i, 1, true))
        .collect();
    assert_eq!(
        decode(&reseal(body_of(&many)), &KEY),
        Err(CodecError::TooMany)
    );
}

#[test]
fn username_rules() {
    assert!(validate_username("nurse.1").is_ok());
    assert!(validate_username("a_b-c").is_ok());
    assert_eq!(validate_username(""), Err(NameError::Empty));
    assert_eq!(validate_username(&"a".repeat(33)), Err(NameError::TooLong));
    assert!(validate_username(&"a".repeat(32)).is_ok());
    assert_eq!(validate_username("1nurse"), Err(NameError::BadFirst));
    assert_eq!(validate_username("nurse 1"), Err(NameError::BadChar));
}

#[test]
fn uppercase_name_rejected() {
    assert_eq!(validate_username("Alice"), Err(NameError::BadChar));
}

#[test]
fn roles_map_to_rbac_discriminants() {
    assert_eq!(role_code("admin"), Some(0));
    assert_eq!(role_code("clinician"), Some(1));
    assert_eq!(role_code("patient"), Some(2));
    assert_eq!(role_code("auditor"), Some(3));
    assert_eq!(role_code("researcher"), Some(4));
    assert_eq!(role_code("root"), None);
    for c in 0..=4u8 {
        assert_eq!(role_code(role_label(c).unwrap()), Some(c));
    }
    assert_eq!(role_label(5), None);
}

#[test]
fn base32_rfc4648_vectors() {
    assert_eq!(base32_encode(b""), "");
    assert_eq!(base32_encode(b"f"), "MY");
    assert_eq!(base32_encode(b"fo"), "MZXQ");
    assert_eq!(base32_encode(b"foo"), "MZXW6");
    assert_eq!(base32_encode(b"foob"), "MZXW6YQ");
    assert_eq!(base32_encode(b"fooba"), "MZXW6YTB");
    assert_eq!(base32_encode(b"foobar"), "MZXW6YTBOI");
}

#[test]
fn otpauth_uri_exact() {
    assert_eq!(
        otpauth_uri("nurse1", b"foobar"),
        "otpauth://totp/NexusAI:nurse1?secret=MZXW6YTBOI&issuer=NexusAI&algorithm=SHA256&digits=6&period=30"
    );
}

/// Review 2026-11-16 (#7): the trailer is an HMAC under a device key, so a
/// file rewritten through the FS API with a recomputed plain digest — role
/// flipped to admin, say — is refused.
#[test]
fn tampered_file_with_plain_sha256_rejected() {
    use sha2::{Digest, Sha256};
    let mut body = body_of(&[rec("nurse1", 1, 1, true)]);
    let role_at = 8 + 2 + 4 + 1 + "nurse1".len() + 4;
    body[role_at] = 0; // clinician -> admin
    let d = Sha256::digest(&body);
    body.extend_from_slice(&d);
    assert_eq!(decode(&body, &KEY), Err(CodecError::Digest));
}

#[test]
fn wrong_key_rejected() {
    let bytes = encode(&file(vec![rec("admin1", 1, 0, true)]), &KEY);
    assert_eq!(decode(&bytes, &[0x22; 32]), Err(CodecError::Digest));
}

/// Review 2026-11-16 (#6): ids are never reused, so an old audit row for an
/// id can never be read as a later user's.
#[test]
fn ids_are_never_reused() {
    let mut f = UserFile {
        next_id: 1,
        records: Vec::new(),
    };
    assert_eq!(f.allocate_id(), Some(1));
    assert_eq!(f.allocate_id(), Some(2));
    assert_eq!(f.allocate_id(), Some(3));
    // id 2 removed: the next user still gets 4, and that survives a save.
    let f2 = decode(&encode(&f, &KEY), &KEY).unwrap();
    let mut f2 = f2;
    assert_eq!(f2.allocate_id(), Some(4));
    let mut full = UserFile {
        next_id: MAX_USER_ID,
        records: Vec::new(),
    };
    assert_eq!(full.allocate_id(), Some(MAX_USER_ID));
    assert_eq!(full.allocate_id(), None);
}

#[test]
fn record_id_at_or_above_next_id_rejected() {
    let mut f = file(vec![rec("admin1", 5, 0, true)]);
    f.next_id = 5;
    let mut body = encode(&f, &KEY);
    body.truncate(body.len() - 32);
    assert_eq!(decode(&reseal(body), &KEY), Err(CodecError::BadName));
}

#[test]
fn bootstrap_only_local_admin_when_no_active_admin() {
    let none: Vec<UserRecord> = Vec::new();
    assert!(bootstrap_allowed(
        StoreState::Absent,
        &none,
        Caller::LocalConsole,
        0
    ));
    assert!(!bootstrap_allowed(
        StoreState::Absent,
        &none,
        Caller::Remote,
        0
    )); // SSH
        // Review 2026-11-16 (#2): an agent script runs on the console's CliState
        // but must never count as the local console.
    assert!(!bootstrap_allowed(
        StoreState::Absent,
        &none,
        Caller::Agent,
        0
    ));
    assert!(!bootstrap_allowed(
        StoreState::Absent,
        &none,
        Caller::LocalConsole,
        1
    )); // not admin
    let has_admin = vec![rec("admin1", 1, 0, true)];
    assert!(!bootstrap_allowed(
        StoreState::Loaded(1),
        &has_admin,
        Caller::LocalConsole,
        0
    ));
    // Review (#5): only PENDING admins (bootstrap never confirmed, or a
    // reset-mfa never finished) = no working admin → local bootstrap may
    // recover instead of a full `format fs`.
    let pending = vec![rec("admin1", 1, 0, false), rec("nurse1", 2, 1, true)];
    assert!(bootstrap_allowed(
        StoreState::Loaded(2),
        &pending,
        Caller::LocalConsole,
        0
    ));
    // Security review 2026-11-16: a corrupt/unreadable store reads as empty,
    // but must NEVER be claimable — that would mint an admin and overwrite
    // the evidence.
    assert!(!bootstrap_allowed(
        StoreState::Failed,
        &none,
        Caller::LocalConsole,
        0
    ));
    assert!(!bootstrap_allowed(
        StoreState::NotLoaded,
        &none,
        Caller::LocalConsole,
        0
    ));
}

#[test]
fn agents_never_drive_user_verbs() {
    assert!(verbs_allowed(Caller::LocalConsole));
    assert!(verbs_allowed(Caller::Remote));
    assert!(!verbs_allowed(Caller::Agent));
}

#[test]
fn confirm_only_for_pending_users() {
    assert!(confirm_allowed(&rec("nurse1", 2, 1, false)));
    // Review (#3): confirming an ACTIVE user only feeds codes to its lockout.
    assert!(!confirm_allowed(&rec("admin1", 1, 0, true)));
}

#[test]
fn no_mutation_while_store_failed_or_unloaded() {
    assert!(mutation_allowed(StoreState::Absent));
    assert!(mutation_allowed(StoreState::Loaded(3)));
    assert!(!mutation_allowed(StoreState::Failed));
    assert!(!mutation_allowed(StoreState::NotLoaded));
}

#[test]
fn last_active_admin_cannot_be_removed() {
    let mut r = vec![rec("admin1", 1, 0, true), rec("nurse1", 2, 1, true)];
    assert!(!removal_allowed(&r, "admin1"));
    assert!(removal_allowed(&r, "nurse1"));
    // A pending (unconfirmed) admin does not count as a working admin.
    r.push(rec("admin2", 3, 0, false));
    assert!(!removal_allowed(&r, "admin1"));
    r[2].active = true;
    assert!(removal_allowed(&r, "admin1"));
}

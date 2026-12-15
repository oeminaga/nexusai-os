//! Round-trip and refusal tests for the NXCB0001 trust bundle codec.
//!
//! Plan: `docs/superpowers/plans/2026-11-24-cert-bundle-board.md` Task 1.
//! These tests pin the wire format (byte layouts, domain-separation strings,
//! limits) that Task 2's verifier, Task 3's `mkbundle` CLI and the board's
//! `cert load` all depend on.

use nxcert_bundle::{
    assemble, bundle_message, encode_body, encode_signer, parse, signer_message, BodyFields,
    ClientIn, Kind, RecipientIn, Refusal, SignerFields, Version, MAX_CERT, MAX_CLIENTS, MAX_FILE,
    MAX_RECIPIENTS, MAX_REVOKED_FP, SIGNER_LEN,
};

fn test_signer_fields() -> SignerFields {
    let mut ed25519_pk = [0u8; 32];
    let mut mldsa65_pk = [0u8; 1952];
    for (i, b) in ed25519_pk.iter_mut().enumerate() {
        *b = i as u8;
    }
    for (i, b) in mldsa65_pk.iter_mut().enumerate() {
        *b = (i % 251) as u8;
    }
    SignerFields {
        key_id: 7,
        not_before: 1_700_000_000,
        not_after: 1_800_000_000,
        revokes_below: 3,
        ed25519_pk,
        mldsa65_pk,
    }
}

/// A full, valid NXCB0001 file with deterministic dummy signatures, plus the
/// encoded body it carries (two CA certs, one workstation + one recovery
/// recipient, two revoked serials, one board identity).
fn full_bundle() -> (Vec<u8>, Vec<u8>) {
    let root_ed = [0xEEu8; 64];
    let root_ml = [0xDDu8; 3309];
    let signer = encode_signer(&test_signer_fields(), &root_ed, &root_ml);
    assert_eq!(signer.len(), SIGNER_LEN);

    let ca1: &[u8] = &[0x30, 0x82, 0x01, 0x00, 0xAA];
    let ca2: &[u8] = &[0x30, 0x82, 0x02, 0x00, 0xBB, 0xCC];
    let ws_der: &[u8] = &[0x30, 0x82, 0x03, 0x00, 1, 2, 3];
    let rec_der: &[u8] = &[0x30, 0x82, 0x04, 0x00, 9, 9];
    let id_der: &[u8] = &[0x30, 0x82, 0x05, 0x00, 7];
    let ser1: &[u8] = &[0x01, 0x02, 0x03, 0x04];
    let ser2: &[u8] = &[0xDE, 0xAD];
    let ca: [&[u8]; 2] = [ca1, ca2];
    let recipients = [
        RecipientIn {
            kind: Kind::Workstation,
            name: "icu-ws-01",
            der: ws_der,
        },
        RecipientIn {
            kind: Kind::Recovery,
            name: "hospital recovery",
            der: rec_der,
        },
    ];
    let revoked: [&[u8]; 2] = [ser1, ser2];
    let identities: [(&str, &[u8]); 1] = [("OPi5B-0001", id_der)];
    let fields = BodyFields {
        version: Version::V1,
        tenant: [0x11; 16],
        group: [0x22; 16],
        seq: 42,
        issued_at: 1_760_000_000,
        not_after: 1_800_000_000,
        ca: &ca,
        recipients: &recipients,
        revoked: &revoked,
        identities: &identities,
        clients: &[],
        revoked_fp: &[],
    };
    let body = encode_body(&fields).unwrap();

    let ed_sig = [0x5Au8; 64];
    let ml_sig = [0xA5u8; 3309];
    let file = assemble(Version::V1, &signer, &body, &ed_sig, &ml_sig);
    (file, body)
}

#[test]
fn encode_then_parse_returns_every_field() {
    let (file, body) = full_bundle();
    assert!(file.starts_with(b"NXCB0001"));

    // signer_message / bundle_message are the domain-separated messages the
    // root and the signer sign; pin their exact shape.
    let sm = signer_message(&test_signer_fields());
    assert!(sm.starts_with(b"NXCB-SIGNER-v1"));
    assert_eq!(
        sm.len(),
        b"NXCB-SIGNER-v1".len() + 4 + 8 + 8 + 4 + 32 + 1952
    );
    let bm = bundle_message(Version::V1, 7, &body);
    assert!(bm.starts_with(b"NXCB-BUNDLE-v1"));
    assert_eq!(&bm[b"NXCB-BUNDLE-v1".len()..][..4], &7u32.to_le_bytes());
    assert_eq!(&bm[b"NXCB-BUNDLE-v1".len() + 4..], body.as_slice());

    let parsed = parse(&file).unwrap();

    // Signer fields and the root's signatures over the signer.
    let sf = test_signer_fields();
    assert_eq!(parsed.signer.key_id, sf.key_id);
    assert_eq!(parsed.signer.not_before, sf.not_before);
    assert_eq!(parsed.signer.not_after, sf.not_after);
    assert_eq!(parsed.signer.revokes_below, sf.revokes_below);
    assert_eq!(parsed.signer.ed25519_pk, &sf.ed25519_pk);
    assert_eq!(parsed.signer.mldsa65_pk, &sf.mldsa65_pk);
    assert_eq!(parsed.signer.root_ed25519_sig, &[0xEEu8; 64]);
    assert_eq!(parsed.signer.root_mldsa65_sig, &[0xDDu8; 3309]);
    assert_eq!(parsed.signer.fields(), sf);

    // Body scalars.
    assert_eq!(parsed.body.tenant, &[0x11u8; 16]);
    assert_eq!(parsed.body.group, &[0x22u8; 16]);
    assert_eq!(parsed.body.seq, 42);
    assert_eq!(parsed.body.issued_at, 1_760_000_000);
    assert_eq!(parsed.body.not_after, 1_800_000_000);
    assert_eq!(parsed.body_bytes, body.as_slice());

    // CA certificates, in order.
    let cas: Vec<&[u8]> = parsed.body.ca().collect();
    assert_eq!(cas.len(), 2);
    assert_eq!(cas[0], [0x30, 0x82, 0x01, 0x00, 0xAA]);
    assert_eq!(cas[1], [0x30, 0x82, 0x02, 0x00, 0xBB, 0xCC]);

    // Recipients, in order: one workstation, one recovery.
    let recs: Vec<_> = parsed.body.recipients().collect();
    assert_eq!(recs.len(), 2);
    assert_eq!(recs[0].kind, Kind::Workstation);
    assert_eq!(recs[0].name, "icu-ws-01");
    assert_eq!(recs[0].der, [0x30, 0x82, 0x03, 0x00, 1, 2, 3]);
    assert_eq!(recs[1].kind, Kind::Recovery);
    assert_eq!(recs[1].name, "hospital recovery");
    assert_eq!(recs[1].der, [0x30, 0x82, 0x04, 0x00, 9, 9]);

    // Revoked serials, in order.
    let revs: Vec<&[u8]> = parsed.body.revoked().collect();
    assert_eq!(revs.len(), 2);
    assert_eq!(revs[0], [0x01, 0x02, 0x03, 0x04]);
    assert_eq!(revs[1], [0xDE, 0xAD]);

    // Board identities, in order.
    let ids: Vec<(&str, &[u8])> = parsed.body.identities().collect();
    assert_eq!(ids.len(), 1);
    assert_eq!(ids[0].0, "OPi5B-0001");
    assert_eq!(ids[0].1, [0x30, 0x82, 0x05, 0x00, 7]);

    // Bundle signatures.
    assert_eq!(parsed.ed_sig, &[0x5Au8; 64]);
    assert_eq!(parsed.ml_sig, &[0xA5u8; 3309]);
}

#[test]
fn trailing_byte_is_malformed() {
    let (file, _) = full_bundle();
    let mut longer = file.clone();
    longer.push(0x00);
    assert_eq!(parse(&longer), Err(Refusal::Malformed));
}

#[test]
fn every_truncation_is_truncated() {
    let (file, _) = full_bundle();
    for cut in 0..file.len() {
        match parse(&file[..cut]) {
            Err(Refusal::Truncated) | Err(Refusal::Malformed) => {}
            other => panic!("prefix of {cut} bytes: expected Truncated/Malformed, got {other:?}"),
        }
    }
}

#[test]
fn file_over_max_is_too_large() {
    let file = vec![0u8; MAX_FILE + 1];
    assert_eq!(parse(&file), Err(Refusal::TooLarge));
}

/// Build a body holding `recipients` plus the given CA slice list and run the
/// encoder, returning its refusal.
fn refuse(recipients: &[RecipientIn<'_>], ca: &[&[u8]]) -> Refusal {
    let revoked: [&[u8]; 0] = [];
    let identities: [(&str, &[u8]); 0] = [];
    let body = BodyFields {
        version: Version::V1,
        tenant: [0x11; 16],
        group: [0x22; 16],
        seq: 1,
        issued_at: 1_760_000_000,
        not_after: 1_800_000_000,
        ca,
        recipients,
        revoked: &revoked,
        identities: &identities,
        clients: &[],
        revoked_fp: &[],
    };
    match encode_body(&body) {
        Ok(_) => panic!("encoder accepted a body it must refuse"),
        Err(e) => e,
    }
}

#[test]
fn encoder_refuses() {
    let ok_der: &[u8] = &[0x30, 0x01];

    // 17 recipients (cap is MAX_RECIPIENTS = 16).
    let names: Vec<String> = (0..=MAX_RECIPIENTS).map(|i| format!("ws{i:02}")).collect();
    let many: Vec<RecipientIn<'_>> = names
        .iter()
        .map(|n| RecipientIn {
            kind: Kind::Workstation,
            name: n,
            der: ok_der,
        })
        .collect();
    assert_eq!(refuse(&many, &[]), Refusal::TooManyRecipients);

    // Name of 33 bytes (cap is MAX_NAME = 32).
    let long_name = "a".repeat(33);
    let one = [RecipientIn {
        kind: Kind::Workstation,
        name: &long_name,
        der: ok_der,
    }];
    assert_eq!(refuse(&one, &[]), Refusal::BadName);

    // Name with a control character.
    let one = [RecipientIn {
        kind: Kind::Workstation,
        name: "bad\nname",
        der: ok_der,
    }];
    assert_eq!(refuse(&one, &[]), Refusal::BadName);

    // Duplicate names within one bundle.
    let dup = [
        RecipientIn {
            kind: Kind::Workstation,
            name: "dup",
            der: ok_der,
        },
        RecipientIn {
            kind: Kind::Recovery,
            name: "dup",
            der: ok_der,
        },
    ];
    assert_eq!(refuse(&dup, &[]), Refusal::DuplicateName);

    // Recipient certificate of 8193 bytes (cap is MAX_CERT = 8192).
    let big = vec![0u8; MAX_CERT + 1];
    let one = [RecipientIn {
        kind: Kind::Workstation,
        name: "ws",
        der: &big,
    }];
    assert_eq!(refuse(&one, &[]), Refusal::CertTooLarge);

    // Same cap on a CA certificate.
    assert_eq!(refuse(&[], &[&big]), Refusal::CertTooLarge);
}

#[test]
fn refusal_labels_are_kebab_case() {
    // The QEMU scenario and `cert load` refusal lines grep these strings.
    assert_eq!(Refusal::TooLarge.label(), "too-large");
    assert_eq!(Refusal::BadMagic.label(), "bad-magic");
    assert_eq!(Refusal::Truncated.label(), "truncated");
    assert_eq!(Refusal::Malformed.label(), "malformed");
    assert_eq!(Refusal::SignerSig.label(), "signer-sig");
    assert_eq!(Refusal::SignerExpired.label(), "signer-expired");
    assert_eq!(Refusal::SignerRevoked.label(), "signer-revoked");
    assert_eq!(Refusal::BundleSig.label(), "bundle-sig");
    assert_eq!(Refusal::WrongTenant.label(), "wrong-tenant");
    assert_eq!(Refusal::WrongGroup.label(), "wrong-group");
    assert_eq!(Refusal::Rollback.label(), "rollback");
    assert_eq!(Refusal::Expired.label(), "expired");
    assert_eq!(Refusal::IssuedInFuture.label(), "issued-in-future");
    assert_eq!(Refusal::RecoveryCount.label(), "recovery-count");
    assert_eq!(Refusal::TooManyRecipients.label(), "too-many-recipients");
    assert_eq!(Refusal::DuplicateName.label(), "duplicate-name");
    assert_eq!(Refusal::BadName.label(), "bad-name");
    assert_eq!(Refusal::CertTooLarge.label(), "cert-too-large");
}

// ---- NXCB0002 (2026-12-01): client policy sections ----------------------

fn client(b: u8, scope: u64, id: u32) -> ClientIn {
    ClientIn {
        fp: [b; 32],
        scope_mask: scope,
        client_id: id,
    }
}

/// Encode a body of the given version with only the policy sections set.
fn policy_body(
    version: Version,
    clients: &[ClientIn],
    revoked_fp: &[[u8; 32]],
) -> Result<Vec<u8>, Refusal> {
    encode_body(&BodyFields {
        version,
        tenant: [0x11; 16],
        group: [0x22; 16],
        seq: 1,
        issued_at: 1_760_000_000,
        not_after: 1_800_000_000,
        ca: &[],
        recipients: &[],
        revoked: &[],
        identities: &[],
        clients,
        revoked_fp,
    })
}

fn policy_file(version: Version, body: &[u8]) -> Vec<u8> {
    let signer = encode_signer(&test_signer_fields(), &[0xEE; 64], &[0xDD; 3309]);
    assemble(version, &signer, body, &[0x5A; 64], &[0xA5; 3309])
}

#[test]
fn v2_roundtrip_clients_and_revoked_fp() {
    let clients = [client(1, 0x6, 7), client(2, 0x10000, 9)];
    let revoked = [[3u8; 32]];
    let body = policy_body(Version::V2, &clients, &revoked).unwrap();
    let file = policy_file(Version::V2, &body);
    assert_eq!(&file[..8], b"NXCB0002");
    let parsed = parse(&file).unwrap();
    assert_eq!(parsed.version, Version::V2);
    assert_eq!(parsed.body.version, Version::V2);
    assert_eq!(parsed.body.clients().collect::<Vec<_>>(), clients.to_vec());
    let got: Vec<[u8; 32]> = parsed.body.revoked_fp().copied().collect();
    assert_eq!(got, revoked.to_vec());
    // v1 sections are untouched by the appended ones.
    assert_eq!(parsed.body.seq, 1);
    assert_eq!(parsed.body.identities().count(), 0);
}

#[test]
fn v1_still_parses_and_has_no_clients() {
    let (file, _) = full_bundle();
    let parsed = parse(&file).unwrap();
    assert_eq!(parsed.version, Version::V1);
    assert_eq!(parsed.body.clients().count(), 0);
    assert_eq!(parsed.body.revoked_fp().count(), 0);
}

#[test]
fn v1_with_clients_is_malformed() {
    assert_eq!(
        policy_body(Version::V1, &[client(1, 1, 1)], &[]),
        Err(Refusal::Malformed)
    );
    assert_eq!(
        policy_body(Version::V1, &[], &[[1; 32]]),
        Err(Refusal::Malformed)
    );
    // Parser side: a V2 body relabelled as a V1 file has trailing bytes.
    let body = policy_body(Version::V2, &[client(1, 1, 1)], &[]).unwrap();
    assert_eq!(
        parse(&policy_file(Version::V1, &body)).map(|_| ()),
        Err(Refusal::Malformed)
    );
}

#[test]
fn v2_body_without_policy_sections_is_truncated() {
    // A v1 body labelled v2 lacks the two counts.
    let (_, v1_body) = full_bundle();
    assert_eq!(
        parse(&policy_file(Version::V2, &v1_body)).map(|_| ()),
        Err(Refusal::Truncated)
    );
}

#[test]
fn duplicate_client_refused() {
    let dup = [client(1, 1, 1), client(1, 2, 2)];
    assert_eq!(
        policy_body(Version::V2, &dup, &[]),
        Err(Refusal::DuplicateClient)
    );
}

#[test]
fn client_also_revoked_refused() {
    assert_eq!(
        policy_body(Version::V2, &[client(4, 1, 1)], &[[4; 32]]),
        Err(Refusal::ClientRevokedConflict)
    );
}

/// The parser must enforce what the encoder does: hand-build the wire bytes
/// the encoder refuses to produce.
fn raw_v2_body(clients: &[ClientIn], revoked: &[[u8; 32]]) -> Vec<u8> {
    let mut b = policy_body(Version::V2, &[], &[]).unwrap();
    b.truncate(b.len() - 4);
    b.extend_from_slice(&(clients.len() as u16).to_le_bytes());
    for c in clients {
        b.extend_from_slice(&c.fp);
        b.extend_from_slice(&c.scope_mask.to_le_bytes());
        b.extend_from_slice(&c.client_id.to_le_bytes());
    }
    b.extend_from_slice(&(revoked.len() as u16).to_le_bytes());
    for r in revoked {
        b.extend_from_slice(r);
    }
    b
}

#[test]
fn parser_refuses_duplicate_conflict_and_oversize_lists() {
    let dup = raw_v2_body(&[client(1, 1, 1), client(1, 2, 2)], &[]);
    assert_eq!(
        parse(&policy_file(Version::V2, &dup)).map(|_| ()),
        Err(Refusal::DuplicateClient)
    );
    let conflict = raw_v2_body(&[client(4, 1, 1)], &[[4; 32]]);
    assert_eq!(
        parse(&policy_file(Version::V2, &conflict)).map(|_| ()),
        Err(Refusal::ClientRevokedConflict)
    );
    let many: Vec<ClientIn> = (0..=MAX_CLIENTS as u32)
        .map(|i| {
            let mut fp = [0u8; 32];
            fp[..4].copy_from_slice(&i.to_le_bytes());
            ClientIn {
                fp,
                scope_mask: 1,
                client_id: i,
            }
        })
        .collect();
    assert_eq!(
        parse(&policy_file(Version::V2, &raw_v2_body(&many, &[]))).map(|_| ()),
        Err(Refusal::TooManyClients)
    );
}

#[test]
fn too_many_clients_refused() {
    let many: Vec<ClientIn> = (0..=MAX_CLIENTS as u32)
        .map(|i| {
            let mut fp = [0u8; 32];
            fp[..4].copy_from_slice(&i.to_le_bytes());
            ClientIn {
                fp,
                scope_mask: 1,
                client_id: i,
            }
        })
        .collect();
    assert_eq!(many.len(), 1025);
    assert_eq!(
        policy_body(Version::V2, &many, &[]),
        Err(Refusal::TooManyClients)
    );
    // Exactly the cap is accepted.
    assert!(policy_body(Version::V2, &many[..MAX_CLIENTS], &[]).is_ok());
}

#[test]
fn max_size_v2_file_fits_the_cap() {
    let clients: Vec<ClientIn> = (0..MAX_CLIENTS as u32)
        .map(|i| {
            let mut fp = [0u8; 32];
            fp[..4].copy_from_slice(&i.to_le_bytes());
            ClientIn {
                fp,
                scope_mask: u64::MAX,
                client_id: i,
            }
        })
        .collect();
    let revoked: Vec<[u8; 32]> = (0..MAX_REVOKED_FP as u32)
        .map(|i| {
            let mut fp = [0xFFu8; 32];
            fp[..4].copy_from_slice(&i.to_le_bytes());
            fp
        })
        .collect();
    let body = policy_body(Version::V2, &clients, &revoked).unwrap();
    let file = policy_file(Version::V2, &body);
    assert!(file.len() <= MAX_FILE);
    let parsed = parse(&file).unwrap();
    assert_eq!(parsed.body.clients().count(), MAX_CLIENTS);
    assert_eq!(parsed.body.revoked_fp().count(), MAX_REVOKED_FP);
}

#[test]
fn new_refusal_labels_are_pinned() {
    assert_eq!(Refusal::TooManyClients.label(), "too-many-clients");
    assert_eq!(Refusal::DuplicateClient.label(), "duplicate-client");
    assert_eq!(
        Refusal::ClientRevokedConflict.label(),
        "client-revoked-conflict"
    );
    assert_eq!(Refusal::VersionDowngrade.label(), "version-downgrade");
}

#[test]
fn v2_bundle_message_uses_v2_domain() {
    let m = bundle_message(Version::V2, 1, b"x");
    assert!(m.starts_with(b"NXCB-BUNDLE-v2"));
    assert_eq!(&m[14..18], &1u32.to_le_bytes());
    assert!(bundle_message(Version::V1, 1, b"x").starts_with(b"NXCB-BUNDLE-v1"));
}

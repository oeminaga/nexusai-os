//! Root -> signer -> bundle verification tests for NXCB0001.
//!
//! Every fixture generates a fresh hybrid root and signer key pair.  The
//! `Dalek` verifier deliberately uses the same ML-DSA-65 pure-mode, empty-
//! context API as the kernel's `pqc_sig::verify_mldsa65`.

use ed25519_dalek::{SigningKey as EdSigningKey, VerifyingKey as EdVerifyingKey};
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, Keypair as _, MlDsa65, Signature as MlSignature,
    SigningKey as MlSigningKey, VerifyingKey as MlVerifyingKey, B32,
};
use nxcert_bundle::{
    assemble, bundle_message, encode_body, encode_signer, signer_message, verify, BodyFields, Kind,
    Pinned, RecipientIn, Refusal, RootKey, SigVerify, SignerFields, State, Verified, Version,
    FUTURE_SLACK_S,
};
use rand::{rngs::StdRng, Rng, SeedableRng};

const NOW: u64 = 1_800_000_000;
const TENANT: [u8; 16] = [0x11; 16];
const GROUP: [u8; 16] = [0x22; 16];
const CERT: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x01];

struct Dalek;

impl SigVerify for Dalek {
    fn ed25519(&self, pk: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
        let Ok(pk) = EdVerifyingKey::from_bytes(pk) else {
            return false;
        };
        pk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(sig))
            .is_ok()
    }

    fn mldsa65(&self, pk: &[u8; 1952], msg: &[u8], sig: &[u8; 3309]) -> bool {
        let Ok(enc_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else {
            return false;
        };
        let Ok(enc_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else {
            return false;
        };
        let vk = MlVerifyingKey::<MlDsa65>::decode(enc_pk);
        let Some(signature) = MlSignature::<MlDsa65>::decode(enc_sig) else {
            return false;
        };
        vk.verify_with_context(msg, &[], &signature)
    }
}

struct KeyPair {
    ed: EdSigningKey,
    ml: MlSigningKey<MlDsa65>,
    ed_pk: [u8; 32],
    ml_pk: [u8; 1952],
}

impl KeyPair {
    fn generate(rng: &mut StdRng) -> Self {
        let ed = EdSigningKey::generate(rng);
        let mut seed = [0u8; 32];
        rng.fill_bytes(&mut seed);
        let ml = MlSigningKey::<MlDsa65>::from_seed(&B32::from(seed));

        let ed_pk = ed.verifying_key().to_bytes();
        let encoded_ml_pk = ml.verifying_key().encode();
        let mut ml_pk = [0u8; 1952];
        ml_pk.copy_from_slice(encoded_ml_pk.as_slice());

        Self {
            ed,
            ml,
            ed_pk,
            ml_pk,
        }
    }

    fn sign(&self, msg: &[u8]) -> ([u8; 64], [u8; 3309]) {
        let ed = ed25519_dalek::Signer::sign(&self.ed, msg).to_bytes();
        let encoded_ml = self
            .ml
            .expanded_key()
            .sign_deterministic(msg, &[])
            .unwrap()
            .encode();
        let mut ml = [0u8; 3309];
        ml.copy_from_slice(encoded_ml.as_slice());
        (ed, ml)
    }
}

fn workstation(name: &'static str) -> RecipientIn<'static> {
    RecipientIn {
        kind: Kind::Workstation,
        name,
        der: CERT,
    }
}

fn recovery(name: &'static str) -> RecipientIn<'static> {
    RecipientIn {
        kind: Kind::Recovery,
        name,
        der: CERT,
    }
}

#[derive(Clone)]
struct Spec {
    key_id: u32,
    signer_not_before: u64,
    signer_not_after: u64,
    revokes_below: u32,
    tenant: [u8; 16],
    group: [u8; 16],
    seq: u64,
    issued_at: u64,
    not_after: u64,
    recipients: Vec<RecipientIn<'static>>,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            key_id: 7,
            signer_not_before: NOW - 1_000,
            signer_not_after: NOW + 100_000,
            revokes_below: 3,
            tenant: TENANT,
            group: GROUP,
            seq: 7,
            issued_at: NOW,
            not_after: NOW + 10_000,
            recipients: vec![workstation("icu-ws-01"), recovery("hospital recovery")],
        }
    }
}

struct Fixture {
    root: KeyPair,
    signer: KeyPair,
    spec: Spec,
    pin: Pinned,
    file: Vec<u8>,
}

impl Fixture {
    fn new() -> Self {
        let mut rng = StdRng::from_seed([0x42; 32]);
        let root = KeyPair::generate(&mut rng);
        let signer = KeyPair::generate(&mut rng);
        let spec = Spec::default();
        let pin = Pinned {
            tenant: spec.tenant,
            group: spec.group,
        };
        let mut fixture = Self {
            root,
            signer,
            spec,
            pin,
            file: Vec::new(),
        };
        fixture.file = fixture.rebuild(&fixture.spec.clone());
        fixture
    }

    fn signer_fields(&self, spec: &Spec) -> SignerFields {
        SignerFields {
            key_id: spec.key_id,
            not_before: spec.signer_not_before,
            not_after: spec.signer_not_after,
            revokes_below: spec.revokes_below,
            ed25519_pk: self.signer.ed_pk,
            mldsa65_pk: self.signer.ml_pk,
        }
    }

    fn rebuild(&self, spec: &Spec) -> Vec<u8> {
        self.rebuild_with_root(spec, &self.root)
    }

    fn rebuild_with_root(&self, spec: &Spec, root: &KeyPair) -> Vec<u8> {
        let fields = self.signer_fields(spec);
        let message = signer_message(&fields);
        let (ed, ml) = root.sign(&message);
        self.rebuild_with_root_signatures(spec, &fields, &ed, &ml)
    }

    fn rebuild_with_root_halves(
        &self,
        spec: &Spec,
        ed_root: &KeyPair,
        ml_root: &KeyPair,
    ) -> Vec<u8> {
        let fields = self.signer_fields(spec);
        let message = signer_message(&fields);
        let (ed, _) = ed_root.sign(&message);
        let (_, ml) = ml_root.sign(&message);
        self.rebuild_with_root_signatures(spec, &fields, &ed, &ml)
    }

    fn rebuild_with_root_signatures(
        &self,
        spec: &Spec,
        fields: &SignerFields,
        root_ed: &[u8; 64],
        root_ml: &[u8; 3309],
    ) -> Vec<u8> {
        let signer = encode_signer(fields, root_ed, root_ml);
        let body = encode_body(&BodyFields {
            version: Version::V1,
            tenant: spec.tenant,
            group: spec.group,
            seq: spec.seq,
            issued_at: spec.issued_at,
            not_after: spec.not_after,
            ca: &[],
            recipients: &spec.recipients,
            revoked: &[],
            identities: &[],
            clients: &[],
            revoked_fp: &[],
        })
        .unwrap();
        let message = bundle_message(Version::V1, fields.key_id, &body);
        let (ed, ml) = self.signer.sign(&message);
        assemble(Version::V1, &signer, &body, &ed, &ml)
    }

    fn check<'a>(
        &self,
        file: &'a [u8],
        state: &State,
        now: Option<u64>,
    ) -> Result<Verified<'a>, Refusal> {
        verify(
            &Dalek,
            file,
            &RootKey {
                ed25519: &self.root.ed_pk,
                mldsa65: &self.root.ml_pk,
            },
            &self.pin,
            state,
            now,
        )
    }
}

#[test]
fn valid_bundle_verifies_and_raises_revokes_below() {
    let fixture = Fixture::new();
    let verified = fixture
        .check(
            &fixture.file,
            &State {
                seq: 6,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        )
        .unwrap();
    assert_eq!(verified.parsed.body.seq, 7);
    assert_eq!(verified.parsed.body.recipients().count(), 2);
    assert_eq!(
        verified.next_state,
        State {
            seq: 7,
            revokes_below: 3,
            min_version: nxcert_bundle::Version::V1,
        }
    );

    let verified = fixture
        .check(
            &fixture.file,
            &State {
                seq: 6,
                revokes_below: 5,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        )
        .unwrap();
    assert_eq!(verified.next_state.revokes_below, 5);
}

#[test]
fn ed25519_half_tampered_is_bundle_sig() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.group = [0x99; 16];
    spec.seq = 0;
    spec.recipients.clear();
    let mut file = fixture.rebuild(&spec);
    let ed_offset = file.len() - 64 - 3309;
    file[ed_offset] ^= 1;

    // The ML-DSA half is still valid; one valid half must never suffice.
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            None
        ),
        Err(Refusal::BundleSig)
    );
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::BundleSig)
    );
}

#[test]
fn mldsa_half_tampered_is_bundle_sig() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.tenant = [0x99; 16];
    spec.seq = 0;
    spec.recipients.clear();
    let mut file = fixture.rebuild(&spec);
    let last = file.len() - 1;
    file[last] ^= 1;

    // The Ed25519 half is still valid, and later-stage faults cannot mask the
    // bad post-quantum signature.
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::BundleSig)
    );
}

#[test]
fn signer_signed_by_other_root_is_signer_sig() {
    let fixture = Fixture::new();
    let mut other_rng = StdRng::from_seed([0x99; 32]);
    let other_root = KeyPair::generate(&mut other_rng);
    let state = State {
        seq: u64::MAX,
        revokes_below: 8,
        min_version: nxcert_bundle::Version::V1,
    };

    let both_wrong = fixture.rebuild_with_root(&fixture.spec, &other_root);
    assert_eq!(
        fixture.check(&both_wrong, &state, Some(NOW)),
        Err(Refusal::SignerSig)
    );

    let ed_wrong = fixture.rebuild_with_root_halves(&fixture.spec, &other_root, &fixture.root);
    assert_eq!(
        fixture.check(&ed_wrong, &state, Some(NOW)),
        Err(Refusal::SignerSig)
    );

    let ml_wrong = fixture.rebuild_with_root_halves(&fixture.spec, &fixture.root, &other_root);
    assert_eq!(
        fixture.check(&ml_wrong, &state, Some(NOW)),
        Err(Refusal::SignerSig)
    );
}

#[test]
fn signer_key_below_revokes_below_is_signer_revoked() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.signer_not_after = NOW;
    let file = fixture.rebuild(&spec);

    // Revocation precedes signer expiry; the boundary is strict `<`, not `<=`.
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 8,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::SignerRevoked)
    );
    let verified = fixture
        .check(
            &fixture.file,
            &State {
                seq: 0,
                revokes_below: 7,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        )
        .unwrap();
    assert_eq!(verified.next_state.revokes_below, 7);
}

#[test]
fn expired_signer_refused_only_when_clock_set() {
    let fixture = Fixture::new();
    let mut expired_spec = fixture.spec.clone();
    expired_spec.signer_not_after = NOW;
    let expired = fixture.rebuild(&expired_spec);

    assert!(fixture
        .check(
            &expired,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            None,
        )
        .is_ok());
    assert_eq!(
        fixture.check(
            &expired,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::SignerExpired)
    );
    assert!(fixture
        .check(
            &expired,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW - 1),
        )
        .is_ok());

    let mut early_spec = fixture.spec.clone();
    early_spec.signer_not_before = NOW + 1;
    let early = fixture.rebuild(&early_spec);
    assert_eq!(
        fixture.check(
            &early,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::SignerExpired)
    );
    assert!(fixture
        .check(
            &early,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            None,
        )
        .is_ok());

    // Validity is not_before <= now < not_after: the lower bound is inclusive.
    assert!(fixture
        .check(
            &fixture.file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(fixture.spec.signer_not_before),
        )
        .is_ok());
}

#[test]
fn other_tenant_is_wrong_tenant() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.tenant = [0x99; 16];
    spec.group = [0x98; 16];
    spec.seq = 0;
    spec.recipients.clear();
    spec.not_after = NOW;
    let file = fixture.rebuild(&spec);

    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::WrongTenant)
    );
}

#[test]
fn other_group_is_wrong_group() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.group = [0x99; 16];
    spec.seq = 0;
    spec.recipients.clear();
    spec.not_after = NOW;
    let file = fixture.rebuild(&spec);

    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::WrongGroup)
    );
}

#[test]
fn equal_and_lower_seq_are_rollback() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.recipients.clear();
    let file = fixture.rebuild(&spec);

    for seq in [7, 8] {
        assert_eq!(
            fixture.check(
                &file,
                &State {
                    seq,
                    revokes_below: 0,
                    min_version: nxcert_bundle::Version::V1,
                },
                Some(NOW),
            ),
            Err(Refusal::Rollback)
        );
    }
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 6,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::RecoveryCount)
    );
}

#[test]
fn zero_and_two_recovery_are_recovery_count() {
    let fixture = Fixture::new();
    let mut zero_spec = fixture.spec.clone();
    zero_spec.recipients.clear();
    zero_spec.issued_at = NOW + FUTURE_SLACK_S + 1;
    let zero = fixture.rebuild(&zero_spec);
    assert_eq!(
        fixture.check(
            &zero,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::RecoveryCount)
    );

    let mut two_spec = fixture.spec.clone();
    two_spec.recipients = vec![recovery("recovery one"), recovery("recovery two")];
    let two = fixture.rebuild(&two_spec);
    assert_eq!(
        fixture.check(
            &two,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::RecoveryCount)
    );
}

#[test]
fn issued_more_than_a_day_ahead_is_issued_in_future() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.issued_at = NOW + FUTURE_SLACK_S + 1;
    spec.not_after = NOW;
    let file = fixture.rebuild(&spec);
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::IssuedInFuture)
    );

    let mut boundary_spec = fixture.spec.clone();
    boundary_spec.issued_at = NOW + FUTURE_SLACK_S;
    boundary_spec.not_after = NOW + FUTURE_SLACK_S + 1;
    let boundary = fixture.rebuild(&boundary_spec);
    assert!(fixture
        .check(
            &boundary,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        )
        .is_ok());
}

#[test]
fn expired_bundle_refused_only_when_clock_set() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.not_after = NOW;
    let file = fixture.rebuild(&spec);

    assert!(fixture
        .check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            None,
        )
        .is_ok());
    assert_eq!(
        fixture.check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        ),
        Err(Refusal::Expired)
    );
    assert!(fixture
        .check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW - 1),
        )
        .is_ok());
}

#[test]
fn bundle_with_only_recovery_recipient_is_valid() {
    let fixture = Fixture::new();
    let mut spec = fixture.spec.clone();
    spec.recipients = vec![recovery("hospital recovery")];
    let file = fixture.rebuild(&spec);
    let verified = fixture
        .check(
            &file,
            &State {
                seq: 0,
                revokes_below: 0,
                min_version: nxcert_bundle::Version::V1,
            },
            Some(NOW),
        )
        .unwrap();
    let recipients: Vec<_> = verified.parsed.body.recipients().collect();
    assert_eq!(recipients.len(), 1);
    assert_eq!(recipients[0].kind, Kind::Recovery);
}

#[test]
fn signer_validity_cap_is_enforced_with_and_without_clock() {
    const SIGNER_CAP_S: u64 = 366 * 86_400;

    let fixture = Fixture::new();
    let mut at_cap_spec = fixture.spec.clone();
    at_cap_spec.signer_not_after = at_cap_spec.signer_not_before + SIGNER_CAP_S;
    let at_cap = fixture.rebuild(&at_cap_spec);
    for now in [None, Some(NOW)] {
        assert!(fixture
            .check(
                &at_cap,
                &State {
                    seq: 0,
                    revokes_below: 0,
                    min_version: nxcert_bundle::Version::V1,
                },
                now,
            )
            .is_ok());
    }

    let mut over_cap_spec = fixture.spec.clone();
    over_cap_spec.signer_not_after = over_cap_spec.signer_not_before + SIGNER_CAP_S + 1;
    let over_cap = fixture.rebuild(&over_cap_spec);
    for now in [None, Some(NOW)] {
        assert_eq!(
            fixture.check(
                &over_cap,
                &State {
                    seq: 0,
                    revokes_below: 0,
                    min_version: nxcert_bundle::Version::V1,
                },
                now,
            ),
            Err(Refusal::SignerExpired)
        );

        // Revocation stays in its earlier slot even though the certificate
        // fields also violate the clock-independent validity cap.
        assert_eq!(
            fixture.check(
                &over_cap,
                &State {
                    seq: 0,
                    revokes_below: 8,
                    min_version: nxcert_bundle::Version::V1,
                },
                now,
            ),
            Err(Refusal::SignerRevoked)
        );
    }
}

/// v2 files are signed under `NXCB-BUNDLE-v2`; the domain, not the magic
/// alone, binds the version (2026-12-01).
#[test]
fn v2_bundle_verifies_under_v2_domain_only() {
    let fixture = Fixture::new();
    let spec = &fixture.spec;
    let signer = &fixture.file[12..12 + nxcert_bundle::SIGNER_LEN];
    let clients = [nxcert_bundle::ClientIn {
        fp: [9; 32],
        scope_mask: 3,
        client_id: 5,
    }];
    let body = encode_body(&BodyFields {
        version: Version::V2,
        tenant: spec.tenant,
        group: spec.group,
        seq: spec.seq,
        issued_at: spec.issued_at,
        not_after: spec.not_after,
        ca: &[],
        recipients: &spec.recipients,
        revoked: &[],
        identities: &[],
        clients: &clients,
        revoked_fp: &[],
    })
    .unwrap();
    let state = State {
        seq: 0,
        revokes_below: 0,
        min_version: nxcert_bundle::Version::V1,
    };
    let (ed, ml) = fixture
        .signer
        .sign(&bundle_message(Version::V2, spec.key_id, &body));
    let file = assemble(Version::V2, signer, &body, &ed, &ml);
    let v = fixture.check(&file, &state, Some(NOW)).unwrap();
    assert_eq!(v.parsed.version, Version::V2);
    assert_eq!(v.parsed.body.clients().count(), 1);

    // Signed as v1 but labelled v2 (or the reverse) must not verify.
    let (ed, ml) = fixture
        .signer
        .sign(&bundle_message(Version::V1, spec.key_id, &body));
    let file = assemble(Version::V2, signer, &body, &ed, &ml);
    assert_eq!(
        fixture.check(&file, &state, Some(NOW)).map(|_| ()),
        Err(Refusal::BundleSig)
    );
}

/// Build a validly signed v2 file with the fixture's own seq.
fn v2_file(fixture: &Fixture) -> Vec<u8> {
    let spec = &fixture.spec;
    let signer = &fixture.file[12..12 + nxcert_bundle::SIGNER_LEN];
    let body = encode_body(&BodyFields {
        version: Version::V2,
        tenant: spec.tenant,
        group: spec.group,
        seq: spec.seq,
        issued_at: spec.issued_at,
        not_after: spec.not_after,
        ca: &[],
        recipients: &spec.recipients,
        revoked: &[],
        identities: &[],
        clients: &[],
        revoked_fp: &[],
    })
    .unwrap();
    let (ed, ml) = fixture
        .signer
        .sign(&bundle_message(Version::V2, spec.key_id, &body));
    assemble(Version::V2, signer, &body, &ed, &ml)
}

/// 2026-12-01 downgrade guard: once a v2 bundle was accepted, a v1 bundle
/// with a higher seq must not silently drop the client policy.
#[test]
fn v1_after_v2_refused() {
    let fixture = Fixture::new(); // v1 file, seq 7
    let state = State {
        seq: 6,
        revokes_below: 0,
        min_version: Version::V2,
    };
    assert_eq!(
        fixture.check(&fixture.file, &state, Some(NOW)).map(|_| ()),
        Err(Refusal::VersionDowngrade)
    );
}

#[test]
fn v2_raises_min_version() {
    let fixture = Fixture::new();
    let file = v2_file(&fixture);
    let state = State {
        seq: 6,
        revokes_below: 0,
        min_version: Version::V1,
    };
    let v = fixture.check(&file, &state, Some(NOW)).unwrap();
    assert_eq!(v.next_state.min_version, Version::V2);
    // A v1 acceptance never lowers an already-raised minimum.
    let state = State {
        min_version: Version::V2,
        ..state
    };
    let v = fixture.check(&file, &state, Some(NOW)).unwrap();
    assert_eq!(v.next_state.min_version, Version::V2);
}

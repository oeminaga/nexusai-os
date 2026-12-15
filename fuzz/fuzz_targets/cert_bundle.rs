#![no_main]

//! Structural parser and policy-verification fuzzing for NXCB0001 and
//! NXCB0002 (v2: zero-trust `clients` + `revoked_fp`). Accepting signatures
//! deliberately reaches every post-signature check; cryptographic
//! verification itself is covered by the crate's real-signature host tests.
//!
//! Seeds (committed; `corpus/` is gitignored): `fuzz/seeds/cert_bundle/`
//! holds a v1 and a v2 bundle (two clients, one revoked fp) with zero
//! tenant/group so they pass `Pinned` here.  Regenerate with `mkbundle`
//! (`--client <fp>:<mask>:<id>`, `--revoke-fp <fp>`, `--v1`).  Run:
//! `cargo fuzz run cert_bundle corpus/cert_bundle seeds/cert_bundle`.

use libfuzzer_sys::fuzz_target;
use nxcert_bundle::{parse, verify, Pinned, RootKey, SigVerify, State};

struct Accept;

impl SigVerify for Accept {
    fn ed25519(&self, _pk: &[u8; 32], _msg: &[u8], _sig: &[u8; 64]) -> bool {
        true
    }

    fn mldsa65(&self, _pk: &[u8; 1952], _msg: &[u8], _sig: &[u8; 3309]) -> bool {
        true
    }
}

const ROOT_ED25519: [u8; 32] = [0; 32];
const ROOT_MLDSA65: [u8; 1952] = [0; 1952];

fuzz_target!(|data: &[u8]| {
    if parse(data).is_err() {
        return;
    }
    let root = RootKey {
        ed25519: &ROOT_ED25519,
        mldsa65: &ROOT_MLDSA65,
    };
    let pinned = Pinned {
        tenant: [0; 16],
        group: [0; 16],
    };
    // The last byte picks the downgrade floor so the `version-downgrade`
    // refusal (v2 accepted earlier -> v1 refused) is reached too.
    let min_version = if data.last().is_some_and(|b| b & 1 == 1) {
        nxcert_bundle::Version::V2
    } else {
        nxcert_bundle::Version::V1
    };
    let state = State {
        seq: 0,
        revokes_below: 0,
        min_version,
    };
    let _ = verify(&Accept, data, &root, &pinned, &state, None);
});

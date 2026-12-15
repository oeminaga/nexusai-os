//! End-to-end coverage for the `mkbundle` development CLI (plan Task 3).
//! The child cargo is explicitly pinned to the host triple: the workspace's
//! default target is bare-metal and cannot link this std-only example.

use ed25519_dalek::VerifyingKey as EdVerifyingKey;
use ml_dsa::{
    EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature as MlSignature,
    VerifyingKey as MlVerifyingKey,
};
use nxcert_bundle::{
    verify, Kind, Pinned, RootKey, SigVerify, State, ED25519_PK_LEN, MLDSA65_PK_LEN,
};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{env, process};

const NOW: u64 = 1_800_000_000;
const CA_CERT: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x01];
const WORKSTATION_CERT: &[u8] = &[0x30, 0x04, 0x02, 0x02, 0x12, 0x34];
const RECOVERY_CERT: &[u8] = &[0x30, 0x04, 0x02, 0x02, 0x56, 0x78];
const IDENTITY_CERT: &[u8] = &[0x30, 0x03, 0x02, 0x01, 0x09];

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

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("nxcert-mkbundle-{}-{sequence}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn join(&self, path: &str) -> PathBuf {
        self.0.join(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key_path(prefix: &Path, suffix: &str) -> PathBuf {
    let mut path = prefix.as_os_str().to_os_string();
    path.push(suffix);
    PathBuf::from(path)
}

fn host_triple() -> String {
    let rustc = env::var_os("RUSTC").unwrap_or_else(|| OsString::from("rustc"));
    let output = Command::new(rustc)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg("-vV")
        .output()
        .unwrap();
    assert!(output.status.success(), "rustc -vV failed: {output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .unwrap()
        .to_owned()
}

fn run_mkbundle(host: &str, args: &[String]) {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        // Both the explicit option and the environment override are intentional:
        // neither the repo's .cargo/config.toml nor a caller's environment may
        // redirect this std-only child build to aarch64-unknown-none.
        .env("CARGO_BUILD_TARGET", host)
        .args([
            "run",
            "--locked",
            "--quiet",
            "--target",
            host,
            "-p",
            "nxcert-bundle",
            "--features",
            "alloc",
            "--example",
            "mkbundle",
            "--",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "mkbundle {args:?} failed on {host} (status {})\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn cli_keygen_signer_bundle_verifies() {
    let temp = TempDir::new();
    let host = host_triple();
    let root = temp.join("root");
    let signer = temp.join("signer");
    let signer_cert = temp.join("signer.bin");
    let spec_path = temp.join("bundle.json");
    let bundle_path = temp.join("out.nxcb");

    run_mkbundle(
        &host,
        &["keygen".into(), root.to_string_lossy().into_owned()],
    );
    run_mkbundle(
        &host,
        &["keygen".into(), signer.to_string_lossy().into_owned()],
    );

    for prefix in [&root, &signer] {
        for (suffix, expected_len) in [
            (".ed25519", 32),
            (".ed25519.pub", ED25519_PK_LEN),
            (".mldsa65", 32),
            (".mldsa65.pub", MLDSA65_PK_LEN),
        ] {
            assert_eq!(
                fs::metadata(key_path(prefix, suffix)).unwrap().len(),
                expected_len as u64,
                "{}{suffix}",
                prefix.display()
            );
        }
    }

    fs::write(temp.join("ca.der"), CA_CERT).unwrap();
    fs::write(temp.join("workstation.der"), WORKSTATION_CERT).unwrap();
    fs::write(temp.join("recovery.der"), RECOVERY_CERT).unwrap();
    fs::write(temp.join("identity.der"), IDENTITY_CERT).unwrap();
    let tenant = "11".repeat(16);
    let group = "22".repeat(16);
    let spec = format!(
        r#"{{
  "tenant": "{tenant}",
  "group": "{group}",
  "seq": 1,
  "issued_at": {NOW},
  "not_after": {},
  "ca": ["ca.der"],
  "recipients": [
    {{ "kind": "workstation", "name": "icu-ws-01", "cert": "workstation.der" }},
    {{ "kind": "recovery", "name": "hospital recovery", "cert": "recovery.der" }}
  ],
  "revoked": ["0102aabb"],
  "identities": [{{ "serial": "board-01", "cert": "identity.der" }}]
}}
"#,
        NOW + 10_000
    );
    fs::write(&spec_path, spec).unwrap();

    run_mkbundle(
        &host,
        &[
            "signer".into(),
            "--root".into(),
            root.to_string_lossy().into_owned(),
            "--key".into(),
            signer.to_string_lossy().into_owned(),
            "--key-id".into(),
            "7".into(),
            "--not-before".into(),
            (NOW - 1_000).to_string(),
            "--not-after".into(),
            (NOW + 100_000).to_string(),
            "--revokes-below".into(),
            "2".into(),
            "-o".into(),
            signer_cert.to_string_lossy().into_owned(),
        ],
    );
    run_mkbundle(
        &host,
        &[
            "bundle".into(),
            "--signer".into(),
            signer_cert.to_string_lossy().into_owned(),
            "--key".into(),
            signer.to_string_lossy().into_owned(),
            "--spec".into(),
            spec_path.to_string_lossy().into_owned(),
            "-o".into(),
            bundle_path.to_string_lossy().into_owned(),
        ],
    );

    let root_ed_bytes = fs::read(key_path(&root, ".ed25519.pub")).unwrap();
    let root_ml_bytes = fs::read(key_path(&root, ".mldsa65.pub")).unwrap();
    let root_ed: &[u8; 32] = root_ed_bytes.as_slice().try_into().unwrap();
    let root_ml: &[u8; 1952] = root_ml_bytes.as_slice().try_into().unwrap();
    let bundle = fs::read(bundle_path).unwrap();
    let verified = verify(
        &Dalek,
        &bundle,
        &RootKey {
            ed25519: root_ed,
            mldsa65: root_ml,
        },
        &Pinned {
            tenant: [0x11; 16],
            group: [0x22; 16],
        },
        &State {
            seq: 0,
            revokes_below: 0,
            min_version: nxcert_bundle::Version::V1,
        },
        Some(NOW),
    )
    .unwrap();

    assert_eq!(verified.parsed.signer.key_id, 7);
    assert_eq!(
        verified.next_state,
        State {
            seq: 1,
            revokes_below: 2,
            // mkbundle writes v2 bodies by default since the client-policy
            // sections (2026-12-01); accepting one raises the floor to V2.
            min_version: nxcert_bundle::Version::V2,
        }
    );
    assert_eq!(verified.parsed.body.ca().collect::<Vec<_>>(), [CA_CERT]);
    let recipients: Vec<_> = verified.parsed.body.recipients().collect();
    assert_eq!(recipients.len(), 2);
    assert_eq!(recipients[0].kind, Kind::Workstation);
    assert_eq!(recipients[0].name, "icu-ws-01");
    assert_eq!(recipients[0].der, WORKSTATION_CERT);
    assert_eq!(recipients[1].kind, Kind::Recovery);
    assert_eq!(recipients[1].name, "hospital recovery");
    assert_eq!(recipients[1].der, RECOVERY_CERT);
    assert_eq!(
        verified.parsed.body.revoked().collect::<Vec<_>>(),
        [&[0x01, 0x02, 0xaa, 0xbb][..]]
    );
    assert_eq!(
        verified.parsed.body.identities().collect::<Vec<_>>(),
        [("board-01", IDENTITY_CERT)]
    );
}

// boot/rk3588-skeleton/build.rs — PQC-4b (2026-10-11): embed the optional
// ML-DSA-65 boot anchor.
//
// `include_bytes!` cannot be conditional on an env var, so this script
// materialises `NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH` (raw 1952-byte FIPS 204
// public key) into OUT_DIR/boot_mldsa65.pub — an EMPTY file when the env var
// is unset.  `verified-boot` builds then refuse v3 headers at runtime
// (`PqKeyNotPinned`, fail closed) and `verified-boot-pq` const-asserts the
// length so a PQ-required skeleton can never ship without its anchor.
use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH");
    let out = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("boot_mldsa65.pub");
    let bytes = match env::var("NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH") {
        Ok(p) if !p.is_empty() => {
            println!("cargo:rerun-if-changed={p}");
            let b = fs::read(&p)
                .unwrap_or_else(|e| panic!("NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH={p}: {e}"));
            assert!(
                b.len() == 1952,
                "NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH must be a raw 1952-byte ML-DSA-65 public key, got {} bytes",
                b.len()
            );
            b
        }
        _ => Vec::new(),
    };
    fs::write(&out, bytes).expect("write boot_mldsa65.pub");
}

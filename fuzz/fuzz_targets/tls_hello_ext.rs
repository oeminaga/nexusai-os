#![no_main]
//! Fuzz the TLS server's ClientHello extension parser (KEYS-3, 2026-09-29
//! [security-crypto-trust-12]).  Mounts the REAL kernel module — unlike the
//! older replica targets in this directory.
extern crate alloc;
use libfuzzer_sys::fuzz_target;

// tls_hello_ext reads `crate::kernel::crypto_policy::ALLOW_CLASSICAL`: mount
// the real policy module and re-export it at the path it expects.
#[path = "../../src/kernel/crypto_policy.rs"]
mod crypto_policy_real;
mod kernel {
    pub(crate) use super::crypto_policy_real as crypto_policy;
}

#[path = "../../src/kernel/tls_hello_ext.rs"]
mod tls_hello_ext;

fuzz_target!(|data: &[u8]| {
    if let Ok(exts) = tls_hello_ext::parse_extensions(data) {
        if let Some(list) = exts.sig_algs {
            let _ = tls_hello_ext::offers_sig_scheme(list, [0x08, 0x07]);
        }
        if let Some(alpn) = exts.alpn {
            let _ = tls_hello_ext::select_alpn(alpn, tls_hello_ext::ALPN_HTTPS_LISTENER);
            let _ = tls_hello_ext::select_alpn(alpn, tls_hello_ext::ALPN_GRPC_LISTENER);
        }
    }
    let _ = tls_hello_ext::parse_key_update(data);
    // PQC-3 (2026-10-10): the key_share selector is attacker-controlled input too.
    let _ = tls_hello_ext::select_key_share(data, true);
    let _ = tls_hello_ext::select_key_share(data, false);
});

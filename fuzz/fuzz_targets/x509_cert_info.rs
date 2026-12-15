#![no_main]

//! Fuzz the real bounded X.509 recipient parser. Any byte string may be
//! accepted or rejected, but no input may panic or overrun the 8 KiB cap.

extern crate alloc;

use libfuzzer_sys::fuzz_target;

#[path = "../../src/kernel/x509_cert_info.rs"]
mod x509_cert_info;
#[allow(dead_code)]
#[path = "../../src/kernel/x509_spki.rs"]
mod x509_spki;

fuzz_target!(|data: &[u8]| {
    if let Some(info) = x509_cert_info::parse(data) {
        let _ = x509_cert_info::key_usage_allows(&info);
    }
});

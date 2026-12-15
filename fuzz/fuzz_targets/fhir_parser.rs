#![no_main]

extern crate alloc;

use libfuzzer_sys::fuzz_target;

// Real kernel leaves the FHIR module consumes through `crate::kernel::...`.
#[allow(dead_code)]
#[path = "../../src/kernel/json_lite.rs"]
mod kernel_json_lite;
#[allow(dead_code)]
#[path = "../../src/kernel/fhir_profile.rs"]
mod kernel_fhir_profile;

// Shims for the kernel-internal modules fhir.rs imports
// (`crate::kernel::{audit, crypto, https, logging, metrics}`).  Only the
// pure parser surface is fuzzed; the server-route plumbing is stubbed to
// no-ops, mirroring the shim pattern in tests/kernel_unit_tests.rs.
#[allow(dead_code)]
mod kernel {
    pub mod audit {
        #[derive(Copy, Clone)]
        pub enum AuditAction {
            DataExport,
        }
        #[derive(Copy, Clone)]
        pub enum AuditResult {
            Success,
        }
        #[derive(Copy, Clone)]
        pub struct AuditEntry {
            pub timestamp: u32,
            pub user_id: u32,
            pub action: AuditAction,
            pub resource: &'static str,
            pub result: AuditResult,
            pub data_hash: u32,
            pub prev_entry_hash: [u8; 32],
        }
        pub struct AuditLog;
        impl AuditLog {
            pub fn log(&self, _entry: AuditEntry) {}
        }
        pub static AUDIT_LOG: AuditLog = AuditLog;
    }

    pub mod crypto {
        /// IEEE 802.3 CRC32 — mirrors kernel::crypto::crc32 exactly.
        pub fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xFFFF_FFFFu32;
            for &byte in data {
                crc ^= byte as u32;
                for _ in 0..8 {
                    crc = if crc & 1 == 1 {
                        (crc >> 1) ^ 0xEDB8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
    }

    pub mod https {
        #[derive(Copy, Clone)]
        pub enum HttpStatus {
            Ok,
            BadRequest,
        }
        pub struct HttpRequest<'a> {
            pub method: &'a [u8],
            pub path: &'a [u8],
            pub headers: Vec<(&'a [u8], &'a [u8])>,
            pub body: &'a [u8],
        }
        pub struct HttpResponse {
            pub status: HttpStatus,
            pub headers: Vec<(&'static str, String)>,
            pub body: Vec<u8>,
        }
        impl HttpResponse {
            pub fn new(status: HttpStatus) -> Self {
                Self {
                    status,
                    headers: Vec::new(),
                    body: Vec::new(),
                }
            }
            pub fn with_body(mut self, body: Vec<u8>) -> Self {
                self.body = body;
                self
            }
            pub fn with_header(mut self, name: &'static str, value: String) -> Self {
                self.headers.push((name, value));
                self
            }
        }
        pub fn register_route_scoped(
            _method: &'static [u8],
            _path: &'static [u8],
            _handler: fn(&HttpRequest<'_>) -> HttpResponse,
            _require_mtls: bool,
            _required_scope: u64,
        ) -> Result<(), &'static str> {
            Ok(())
        }
    }

    pub mod logging {
        #[derive(Copy, Clone)]
        pub enum LogOutcome {
            Success,
            Failure,
        }
        pub fn log_auth(
            _tick: u64,
            _actor: &str,
            _action: &str,
            _target: &str,
            _outcome: LogOutcome,
            _reason: &str,
        ) {
        }
    }

    pub mod metrics {
        pub fn uptime_ticks() -> u64 {
            0
        }
    }

    pub mod json_lite {
        pub use super::super::kernel_json_lite::*;
    }
    pub mod fhir_profile {
        pub use super::super::kernel_fhir_profile::*;
    }
}

#[allow(dead_code)]
#[path = "../../src/kernel/fhir.rs"]
mod fhir;

fuzz_target!(|data: &[u8]| {
    // The real kernel FHIR byte-search parser — must never panic on
    // arbitrary input (sliding-window search with escape-aware scanning).
    let p = fhir::FhirParser::new(data);
    let _ = p.resource_type();
    let _ = p.find_str("id");
    // Also probe the keys the SMART token parser and GraphQL extractor use.
    let _ = fhir::find_str_field(data, "access_token");
    let _ = fhir::find_str_field(data, "query");
    // `$validate` takes a body from any mTLS client with the read scope:
    // the profile checker must never panic, and its answer must stay bounded.
    match kernel::fhir_profile::validate(data) {
        kernel::fhir_profile::Outcome::Checked(issues) => {
            assert!(issues.len() <= kernel::fhir_profile::MAX_ISSUES);
            let _ = fhir::build_validation_outcome(&issues);
        }
        kernel::fhir_profile::Outcome::Rejected(issue) => {
            let _ = fhir::build_validation_outcome(&[issue]);
        }
    }
});

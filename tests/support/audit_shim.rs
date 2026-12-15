//! C-AUDITSHIM — recording audit shim for host test crates.
//! Owner: CI workstream (docs/superpowers/plans/2026-09-29-gap-ci-truth.md, Task 8).
//!
//! Mount as `crate::kernel::audit`.  It re-exports the REAL
//! src/kernel/audit.rs (hash chain, AuditAction/AuditResult, `audit_log`
//! signature) so it can never drift from the kernel the way the stub in
//! tests/kernel_unit_tests.rs did (`audit_log(_tick: u64, …)` vs the
//! kernel's `user_id: u32`; testing-ci-release-06).  The helpers read the
//! global AUDIT_LOG ring so a test asserts that a security path emitted (or
//! did not emit) its row — UCF LOG-001, HIPAA §164.312(b).
//!
//! The mounting crate must provide `crate::kernel::crypto::sha256` (mount the
//! real crypto.rs) and `crate::kernel::fs` (tests/support/fs_mem.rs).
#[allow(dead_code)]
#[path = "../../src/kernel/audit.rs"]
mod real;
pub use real::*;

use std::sync::{Mutex, MutexGuard};

static SERIAL: Mutex<()> = Mutex::new(());

/// One audit row reduced to comparable values (`action`/`result` are the
/// kernel's `as_str()` spellings, e.g. "CONFIG_CHANGE", "DENIED").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recorded {
    pub user_id: u32,
    pub action: &'static str,
    pub resource: &'static str,
    pub result: &'static str,
    pub data_hash: u32,
}

/// For tests that assert the ABSENCE of rows and must exclude concurrent writers.
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Current write position of the global ring.
pub fn mark() -> usize {
    let n = AUDIT_LOG.count();
    assert!(
        n + 256 < MAX_AUDIT_ENTRIES,
        "audit shim: global ring nearly saturated ({n} of {MAX_AUDIT_ENTRIES}); split the test binary"
    );
    n
}

/// Rows appended since `mark`, oldest first.  Re-reads until no writer raced
/// the snapshot, so concurrent tests cannot shift indices under us.
pub fn records_since(mark: usize) -> Vec<Recorded> {
    loop {
        let before = AUDIT_LOG.count();
        let n = before.saturating_sub(mark);
        let mut rows = Vec::with_capacity(n);
        for i in (0..n).rev() {
            if let Some(e) = AUDIT_LOG.get(i) {
                rows.push(Recorded {
                    user_id: e.user_id,
                    action: e.action.as_str(),
                    resource: e.resource,
                    result: e.result.as_str(),
                    data_hash: e.data_hash,
                });
            }
        }
        if AUDIT_LOG.count() == before {
            return rows;
        }
    }
}

/// Most recent row matching (action, resource, result) since `since`; panics
/// with the full row list otherwise.
pub fn assert_logged(since: usize, action: &str, resource: &str, result: &str) -> Recorded {
    let rows = records_since(since);
    rows.iter()
        .rev()
        .find(|r| r.action == action && r.resource == resource && r.result == result)
        .cloned()
        .unwrap_or_else(|| {
            panic!("no audit row {action}/{resource}/{result} since {since}; rows: {rows:#?}")
        })
}

pub fn assert_not_logged(since: usize, resource: &str) {
    let rows = records_since(since);
    assert!(
        rows.iter().all(|r| r.resource != resource),
        "unexpected audit row for {resource}: {rows:#?}"
    );
}

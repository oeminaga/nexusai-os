//! Evidence-pack collector.
//!
//! Walks the control registry and emits a JSON evidence pack containing:
//!   { `control_id`, `last_ran_s`, result }*
//!
//! The pack is intentionally trivial; the SP-7 customer-inheritance product
//! will augment with: signature, Merkle inclusion proof, attestation chain.

use core::fmt::Write;

use super::runtime::{last_result, ControlResult};

/// Maximum evidence-pack JSON size in bytes.
pub const PACK_MAX: usize = 8 * 1024;

/// Output buffer for an evidence pack.
pub struct EvidencePack {
    pub buf: [u8; PACK_MAX],
    pub len: usize,
}

impl EvidencePack {
    pub const fn new() -> Self {
        Self {
            buf: [0u8; PACK_MAX],
            len: 0,
        }
    }
}

/// Tiny `no_std` writer over a slice.
struct SliceWriter<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl Write for SliceWriter<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        if self.pos + bytes.len() > self.buf.len() {
            return Err(core::fmt::Error);
        }
        self.buf[self.pos..self.pos + bytes.len()].copy_from_slice(bytes);
        self.pos += bytes.len();
        Ok(())
    }
}

/// Collect evidence for the listed control ids into `pack`.
/// Returns the number of controls written; controls with no result are skipped.
pub fn collect_recent(pack: &mut EvidencePack, ids: &[&[u8]]) -> usize {
    let mut w = SliceWriter {
        buf: &mut pack.buf,
        pos: 0,
    };
    let _ = w.write_str("[");
    let mut written = 0usize;
    for id in ids {
        if let Some((ts, r)) = last_result(id) {
            if written > 0 {
                let _ = w.write_str(",");
            }
            let result = match r {
                ControlResult::Pass => "pass",
                ControlResult::Fail => "fail",
                ControlResult::NotApplicable => "n/a",
            };
            // Embed the id as text. Caller is responsible for ASCII-only ids.
            let id_str = core::str::from_utf8(id).unwrap_or("");
            let _ = write!(
                &mut w,
                "{{\"control_id\":\"{id_str}\",\"last_ran_s\":{ts},\"result\":\"{result}\"}}"
            );
            written += 1;
        }
    }
    let _ = w.write_str("]");
    pack.len = w.pos;
    written
}

#[cfg(test)]
mod tests {
    use super::super::runtime::{register_control, run_due_checks, ControlCheck, ControlResult};
    use super::*;

    fn always_pass() -> ControlResult {
        ControlResult::Pass
    }
    static C1: ControlCheck = ControlCheck {
        id: b"AC-001",
        period_s: 1,
        check: always_pass,
    };

    #[test]
    fn evidence_pack_round_trip() {
        unsafe {
            let _ = register_control(&C1);
        }
        run_due_checks(10);
        let mut pack = EvidencePack::new();
        let n = collect_recent(&mut pack, &[b"AC-001"]);
        assert!(n >= 1);
        let s = core::str::from_utf8(&pack.buf[..pack.len]).unwrap();
        assert!(s.contains("AC-001"), "pack: {}", s);
        assert!(s.contains("\"result\":\"pass\""), "pack: {}", s);
    }
}

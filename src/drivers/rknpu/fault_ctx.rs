//! NPU IOMMU fault triage (2026-12-17).  Pure leaf, host-tested
//! (`tests/kernel_unit_tests.rs`, `rknpu_fault_ctx_tests`).
//!
//! The Orange Pi 5 Plus quarantined its NPU at boot on two read page faults
//! (core0 IOVA 0x0812f000, core2 0x08112000) and every matvec fell to the CPU
//! (12.9 tok/s instead of ~19).  The fault line named only the address, it
//! was log-only, and by the time anyone asked the console log had rotated it
//! away: nothing said WHICH job or WHICH buffer.  The fault report now also
//! decodes the faulting core's last program (the regcmd the job layer handed
//! it, `job::last_program`) and names what pointed at the faulting page:
//! the program itself (the PC fetching regcmds) or the register whose
//! address value is nearest below the fault.
//!
//! regcmd entry encoding (`int4_gen::npuop`, `int8_ork::write_bytes`): bits
//! 0..16 register offset, bits 16..48 value, bits 48..64 target/op.  The
//! decode does not know which registers hold addresses (only some offsets
//! are traceable to the TRM), so it reports the nearest candidates with
//! their offsets and leaves the reading to the operator; a dimension word
//! that happens to look like an address shows up as a candidate too.

/// One program word's register offset.
#[must_use]
pub const fn entry_reg(entry: u64) -> u16 {
    (entry & 0xFFFF) as u16
}

/// One program word's 32-bit value.
#[must_use]
pub const fn entry_value(entry: u64) -> u32 {
    ((entry >> 16) & 0xFFFF_FFFF) as u32
}

/// A register candidate: `value` is at or below the fault, `offset` = fault
/// minus value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegRef {
    pub reg: u16,
    pub value: u32,
    pub offset: u32,
}

/// What the last program of the faulting core says about the fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct FaultContext {
    /// `Some(offset)` when the fault lies inside the program's own pages
    /// (plus one page of PC prefetch past its end).
    pub in_program: Option<u32>,
    /// Up to two register values nearest below the fault, nearest first.
    pub nearest: [Option<RegRef>; 2],
}

/// Largest distance below the fault a register value may sit and still be
/// reported.  The classifier's int8 staging is ~217 MiB, so a fault deep
/// in a weight buffer needs a wide span; dimension words that land inside
/// it are why two candidates are kept, not one.
pub const NEAR_SPAN: u32 = 256 << 20;

/// Smallest value treated as an address (page 0 is never mapped: the
/// identity window starts at 0x1000).
pub const MIN_ADDR: u32 = 0x1000;

const PAGE: u32 = 0x1000;

/// Decode `entries` (the program, in order) against `fault_iova`.
/// `program_iova`/`program_len` describe the program buffer as the job layer
/// programmed it (`PC_DATA_ADDR`, byte length); `program_len == 0` = unknown.
#[must_use]
pub fn classify(
    program_iova: u32,
    program_len: u32,
    entries: &[u64],
    fault_iova: u32,
) -> FaultContext {
    let mut ctx = FaultContext::default();
    if program_len != 0 && program_iova != 0 {
        let start = program_iova & !(PAGE - 1);
        // One page past the rounded-up end: the PC fetches ahead.
        let end = u64::from(program_iova)
            .saturating_add(u64::from(program_len))
            .saturating_add(u64::from(PAGE) - 1)
            & !u64::from(PAGE - 1);
        let end = end.saturating_add(u64::from(PAGE));
        if fault_iova >= start && u64::from(fault_iova) < end {
            ctx.in_program = Some(fault_iova.wrapping_sub(program_iova));
        }
    }
    for &e in entries {
        let value = entry_value(e);
        if value < MIN_ADDR || value > fault_iova {
            continue;
        }
        let offset = fault_iova - value;
        if offset >= NEAR_SPAN {
            continue;
        }
        let cand = RegRef {
            reg: entry_reg(e),
            value,
            offset,
        };
        // Same value twice (a program sets one address in several
        // registers) keeps the first register only.
        if ctx.nearest.iter().flatten().any(|r| r.value == value) {
            continue;
        }
        match ctx.nearest {
            [None, _] => ctx.nearest[0] = Some(cand),
            [Some(a), _] if cand.offset < a.offset => {
                ctx.nearest[1] = ctx.nearest[0];
                ctx.nearest[0] = Some(cand);
            }
            [Some(_), None] => ctx.nearest[1] = Some(cand),
            [Some(_), Some(b)] if cand.offset < b.offset => ctx.nearest[1] = Some(cand),
            _ => {}
        }
    }
    ctx
}

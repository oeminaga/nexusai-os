//! Per-SoC IOMMU capability table and activation policy (pure, no MMIO).
//!
//! Isolation must switch on by itself wherever the silicon has an IOMMU in
//! front of a DMA master: an operator who has to remember to enable it will,
//! sooner or later, run PHI-bearing inference with the NPU able to reach all
//! of DRAM (SOC 2 CC6.1, HIPAA 164.312(a)(1)).  Keeping the decision a pure
//! function of four booleans makes the precedence host-testable and keeps the
//! driver layer (which owns registers and the boot probe) free of policy.
//! Bank addresses are passed in rather than imported so this file has no
//! kernel-internal dependencies and compiles in the host test crate unchanged.

use super::iommu::Format;

/// IOMMU view of one DMA master (one NPU core).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MasterCaps {
    /// MMIO bases of the master's IOMMU banks.  A 0 entry means "no bank":
    /// RK3588 NPU core0 has two MMU banks, cores 1/2 have one.  Preserved
    /// verbatim so the driver never programs a bogus address 0.
    pub banks: [usize; 2],
    /// GIC SPI number of the IOMMU fault interrupt.
    pub irq: u32,
    pub format: Format,
}

/// RK3588 NPU MMU fault SPIs for cores 0/1/2 (TRM interrupt table).
const RK3588_NPU_MMU_IRQS: [u32; 3] = [110, 111, 112];

/// Capability table for the NPU cores, or `None` where no IOMMU exists.
/// RK3588 NPU MMU nodes are `rockchip,rk3588-iommu` with fallback
/// `rockchip,rk3568-iommu`, i.e. the V2 (40-bit) entry format.
#[must_use]
pub fn npu_caps(soc_rk3588: bool, banks: [[usize; 2]; 3]) -> Option<[MasterCaps; 3]> {
    if !soc_rk3588 {
        return None;
    }
    let mk = |i: usize| MasterCaps {
        banks: banks[i],
        irq: RK3588_NPU_MMU_IRQS[i],
        format: Format::V2,
    };
    Some([mk(0), mk(1), mk(2)])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BypassReason {
    NoHardware,
    DisabledByBuild,
    DisabledByOperator,
    ProbeFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Isolated,
    Bypass(BypassReason),
}

/// Activation decision.  Precedence (highest first): no hardware, build kill
/// switch, operator opt-out, failed boot probe, otherwise isolated.  The
/// ordering reports the most fundamental reason, so an audit row for a bypass
/// never blames the operator for something the build or silicon decided.
#[must_use]
pub fn decide(has_hw: bool, build_enabled: bool, operator_off: bool, probe_ok: bool) -> Mode {
    if !has_hw {
        Mode::Bypass(BypassReason::NoHardware)
    } else if !build_enabled {
        Mode::Bypass(BypassReason::DisabledByBuild)
    } else if operator_off {
        Mode::Bypass(BypassReason::DisabledByOperator)
    } else if !probe_ok {
        Mode::Bypass(BypassReason::ProbeFailed)
    } else {
        Mode::Isolated
    }
}

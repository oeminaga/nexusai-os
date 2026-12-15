//! RKVDEC2 (VDPU381) register bases/offsets — RK3588 vdec0. Phase 0 subset.
#![allow(dead_code)]

/// Link/node block base (RCB / link-mode regs).
pub const LINK_BASE: usize = 0xFDC3_8000;
/// Function block base — the readable IP registers live HERE.
pub const FUNCTION_BASE: usize = 0xFDC3_8100;
/// Cache block base.
pub const CACHE_BASE: usize = 0xFDC3_8600;
/// vdec0 IOMMU (two 0x40 windows) — only used once the engine DMAs (Phase 1+).
pub const MMU_BASE: usize = 0xFDC3_8700;

/// HW-ID / product register (function block + 0x0). product = bits[31:16].
pub const REG_HW_ID: usize = 0x000;
/// Status/INT register (function block + 0x380) — reset value 0, abort-safe.
pub const REG_STA_INT: usize = 0x380;

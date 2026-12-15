// boot/rk3588-skeleton/src/measurement.rs — measured-boot handoff (RFC 0002 Phase 4)
//
// A 128-byte block at a fixed DRAM address through which the first stage
// tells the kernel WHAT actually booted: hashes of the BL31 and kernel
// images it loaded, which slot they came from, and whether their
// signatures verified.  The kernel extends these into the attestation
// PCRs early in boot, so a remote verifier's quote reflects the real
// boot chain instead of the all-zero PCRs we shipped before.
//
// Single source of truth, included by the skeleton (`mod measurement`),
// the kernel (#[path] from src/kernel/mod.rs as `boot_measurement`), and
// the host tests.  Pure `core` only; CRC32 matches bootctl.rs.
//
// Security semantics: the CRC guards against corruption, not malice — a
// replaced kernel can report anything, which is why this block only has
// value together with Phase-2 signature verification (a genuine,
// verified kernel reports the hashes of what a genuine, verifying
// skeleton loaded).  PCR0 is reserved for a future BootROM/skeleton
// self-measurement; this version fills PCR1 (BL31), PCR2 (kernel),
// PCR3 (slot/flags/counter digest).
//
// Layout (128 bytes at MEASUREMENT_HANDOFF_ADDR, little-endian):
//
//   offset  size  field
//   0       4     magic "NXMH"
//   4       1     format_version = 2 (writers); readers accept 1 and 2
//   5       1     flags: bit0 = signatures verified (Phase 2),
//                        bit1 = BL31 present,
//                        bit2 = PROBATIONARY   (v2; unset/unavailable on v1),
//                        bit3 = ROLLED_BACK    (v2; unset/unavailable on v1),
//                        bit4 = FALLBACK       (v2; unset/unavailable on v1),
//                        bit5 = BCB_INVALID    (v2; unset/unavailable on v1)
//   6       1     booted_slot: 0 = A, 1 = B
//   7       1     reserved (0)
//   8       32    bl31_sha256   (zeros when no BL31)
//   40      32    kernel_sha256
//   72      4     boot_counter  (from the BCB; 0 when no BCB present)
//   76      4     crc32 (IEEE) over bytes 0..76
//   80      48    zero padding

pub const HANDOFF_MAGIC: u32 = 0x484D_584E; // "NXMH" little-endian
/// Written by `encode()`.  `decode()` accepts both this and
/// `HANDOFF_VERSION_V1` so a new kernel still boots behind an old skeleton
/// (OTA-4, D2) — v1 bytes are a strict subset of v2's layout, since v1
/// never set the new flag bits, so no field ever needs to move.
pub const HANDOFF_VERSION: u8 = 2;
pub const HANDOFF_VERSION_V1: u8 = 1;
pub const FLAG_SIGNATURES_VERIFIED: u8 = 1 << 0;
pub const FLAG_BL31_PRESENT: u8 = 1 << 1;
/// v2: the skeleton's first-stage `choose()` picked the pending slot this
/// boot (BCB `tries_remaining` was > 0 going in) — a health gate should run.
///
/// Format definition only: the skeleton (`boot/rk3588-skeleton/src/main.rs`)
/// currently writes all four v2 flags as false, and the kernel's
/// `ota_boot_reconcile` derives probation from the BCB plus `booted_slot`
/// instead (final whole-branch review, 2026-10-10, I1 — see the comment at
/// the skeleton's handoff construction).
pub const FLAG_PROBATIONARY: u8 = 1 << 2;
/// v2: the skeleton rolled back to `active_slot` this boot (BCB pending
/// was cleared, or tries were exhausted before `choose()` ran).
pub const FLAG_ROLLED_BACK: u8 = 1 << 3;
/// v2: the skeleton fell back from a failed boot attempt (distinct cause
/// from a plain tries-exhausted rollback — see `bootctl::fallback_decision`).
pub const FLAG_FALLBACK: u8 = 1 << 4;
/// v2: the skeleton could not read a valid BCB from either mirror copy.
pub const FLAG_BCB_INVALID: u8 = 1 << 5;

/// 4 KiB below the kernel load address `0x0048_0000` — dead skeleton memory
/// by handoff time, below the kernel image, clear of `bl_params` (<0x8000).
pub const MEASUREMENT_HANDOFF_ADDR: usize = 0x0047_F000;

pub const HANDOFF_BYTES: usize = 128;
const CRC_OFFSET: usize = 76;
const CRC_COVERED: usize = 76;

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub struct MeasurementHandoff {
    pub signatures_verified: bool,
    pub bl31_present: bool,
    pub booted_slot: u8,
    pub bl31_sha256: [u8; 32],
    pub kernel_sha256: [u8; 32],
    pub boot_counter: u32,
    pub probationary: bool,
    pub rolled_back: bool,
    pub fallback: bool,
    pub bcb_invalid: bool,
}

// 2026-10-29 (IEC 62304 §5.5.2): the Bad* prefix mirrors the boot-handoff
// failure catalog in the deployment docs — keep the names stable.
#[allow(clippy::enum_variant_names)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum HandoffError {
    BadMagic,
    BadVersion,
    BadCrc,
}

// Same const-table IEEE CRC32 as bootctl.rs; duplicated deliberately so each
// shared module stays independently includable by the three consumers.
const fn crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

static CRC32_TABLE: [u32; 256] = crc32_table();

fn crc32(bytes: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in bytes {
        c = CRC32_TABLE[((c ^ u32::from(b)) & 0xFF) as usize] ^ (c >> 8);
    }
    c ^ 0xFFFF_FFFF
}

impl MeasurementHandoff {
    pub fn encode(&self) -> [u8; HANDOFF_BYTES] {
        let mut out = [0u8; HANDOFF_BYTES];
        out[0..4].copy_from_slice(&HANDOFF_MAGIC.to_le_bytes());
        out[4] = HANDOFF_VERSION;
        out[5] = (if self.signatures_verified {
            FLAG_SIGNATURES_VERIFIED
        } else {
            0
        }) | (if self.bl31_present {
            FLAG_BL31_PRESENT
        } else {
            0
        }) | (if self.probationary {
            FLAG_PROBATIONARY
        } else {
            0
        }) | (if self.rolled_back {
            FLAG_ROLLED_BACK
        } else {
            0
        }) | (if self.fallback { FLAG_FALLBACK } else { 0 })
            | (if self.bcb_invalid {
                FLAG_BCB_INVALID
            } else {
                0
            });
        out[6] = self.booted_slot;
        out[8..40].copy_from_slice(&self.bl31_sha256);
        out[40..72].copy_from_slice(&self.kernel_sha256);
        out[72..76].copy_from_slice(&self.boot_counter.to_le_bytes());
        let crc = crc32(&out[..CRC_COVERED]);
        out[CRC_OFFSET..CRC_OFFSET + 4].copy_from_slice(&crc.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8; HANDOFF_BYTES]) -> Result<Self, HandoffError> {
        let read_u32 = |at: usize| {
            u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
        };
        if read_u32(0) != HANDOFF_MAGIC {
            return Err(HandoffError::BadMagic);
        }
        if bytes[4] != HANDOFF_VERSION && bytes[4] != HANDOFF_VERSION_V1 {
            return Err(HandoffError::BadVersion);
        }
        if crc32(&bytes[..CRC_COVERED]) != read_u32(CRC_OFFSET) {
            return Err(HandoffError::BadCrc);
        }
        let flags = bytes[5];
        let mut bl31_sha256 = [0u8; 32];
        bl31_sha256.copy_from_slice(&bytes[8..40]);
        let mut kernel_sha256 = [0u8; 32];
        kernel_sha256.copy_from_slice(&bytes[40..72]);
        Ok(MeasurementHandoff {
            signatures_verified: flags & FLAG_SIGNATURES_VERIFIED != 0,
            bl31_present: flags & FLAG_BL31_PRESENT != 0,
            booted_slot: bytes[6],
            bl31_sha256,
            kernel_sha256,
            boot_counter: read_u32(72),
            probationary: flags & FLAG_PROBATIONARY != 0,
            rolled_back: flags & FLAG_ROLLED_BACK != 0,
            fallback: flags & FLAG_FALLBACK != 0,
            bcb_invalid: flags & FLAG_BCB_INVALID != 0,
        })
    }
}

// CPU feature detection and hardware-accelerated primitives for AArch64.
//
// Probes ARM64 ID registers at boot and exposes feature flags plus
// accelerated implementations of common operations (CRC32, SHA-256,
// memory zeroing) that use hardware instructions when available.

use core::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------------------
// Feature flags — packed into a single AtomicU32 for fast query.
// ---------------------------------------------------------------------------

const F_CRC32: u32 = 1 << 0;
const F_SHA1: u32 = 1 << 1;
const F_SHA2: u32 = 1 << 2;
const F_AES: u32 = 1 << 3;
const F_PMULL: u32 = 1 << 4;
const F_ATOMICS: u32 = 1 << 5; // FEAT_LSE
const F_RNG: u32 = 1 << 6; // FEAT_RNG (RNDR/RNDRRS)
const F_DIT: u32 = 1 << 7; // FEAT_DIT (Data Independent Timing)
const F_SHA3: u32 = 1 << 8; // FEAT_SHA3
const F_SHA512: u32 = 1 << 9; // FEAT_SHA512
const F_FP16: u32 = 1 << 10; // FEAT_FP16 (half-precision)
const F_DOTPROD: u32 = 1 << 11; // FEAT_DotProd
const F_FLAGM: u32 = 1 << 12; // FEAT_FlagM
const F_SB: u32 = 1 << 13; // FEAT_SB (Speculation Barrier)
const F_SSBS: u32 = 1 << 14; // FEAT_SSBS
const F_BTI: u32 = 1 << 15; // FEAT_BTI
const F_SVE: u32 = 1 << 16; // FEAT_SVE
const F_I8MM: u32 = 1 << 17; // FEAT_I8MM (Int8 matrix multiply)

static FEATURES: AtomicU32 = AtomicU32::new(0);

/// DC ZVA block size in bytes (0 if unavailable or prohibited).
static ZVA_BLOCK_SIZE: AtomicU32 = AtomicU32::new(0);

// ---------------------------------------------------------------------------
// Probe — call once during early boot, before any accelerated path is used.
// ---------------------------------------------------------------------------

/// Probe CPU ID registers and populate the feature flags.
///
/// Must be called once on the primary core during early boot.
pub fn init() {
    let isar0: u64;
    let isar1: u64;
    let pfr0: u64;
    let pfr1: u64;
    let mmfr2: u64;
    // Safety: ID register reads are defined at all exception levels and
    // never trap at EL1.
    unsafe {
        core::arch::asm!("mrs {}, id_aa64isar0_el1", out(reg) isar0, options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64isar1_el1", out(reg) isar1, options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64pfr0_el1",  out(reg) pfr0,  options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64pfr1_el1",  out(reg) pfr1,  options(nomem, nostack));
        core::arch::asm!("mrs {}, id_aa64mmfr2_el1", out(reg) mmfr2, options(nomem, nostack));
    }

    let mut flags: u32 = 0;

    // ID_AA64ISAR0_EL1 fields
    let aes_field = (isar0 >> 4) & 0xF;
    let sha1_field = (isar0 >> 8) & 0xF;
    let sha2_field = (isar0 >> 12) & 0xF;
    let crc32_field = (isar0 >> 16) & 0xF;
    let atomic_field = (isar0 >> 20) & 0xF;
    let _ = (isar0 >> 28) & 0xF;
    let sha3_field = (isar0 >> 32) & 0xF;
    let dp_field = (isar0 >> 44) & 0xF; // DotProd
    let _ = (isar0 >> 48) & 0xF;
    let flagm_field = (isar0 >> 52) & 0xF;
    let rng_field = (isar0 >> 60) & 0xF;

    if aes_field >= 1 {
        flags |= F_AES;
    }
    if aes_field >= 2 {
        flags |= F_PMULL;
    }
    if sha1_field >= 1 {
        flags |= F_SHA1;
    }
    if sha2_field >= 1 {
        flags |= F_SHA2;
    }
    if sha2_field >= 2 {
        flags |= F_SHA512;
    }
    if crc32_field >= 1 {
        flags |= F_CRC32;
    }
    if atomic_field >= 2 {
        flags |= F_ATOMICS;
    }
    if sha3_field >= 1 {
        flags |= F_SHA3;
    }
    if dp_field >= 1 {
        flags |= F_DOTPROD;
    }
    if flagm_field >= 1 {
        flags |= F_FLAGM;
    }
    if rng_field >= 1 {
        flags |= F_RNG;
    }

    // ID_AA64ISAR1_EL1 fields
    let sb_field = (isar1 >> 36) & 0xF;
    if sb_field >= 1 {
        flags |= F_SB;
    }

    // ID_AA64PFR0_EL1 fields
    let fp_field = (pfr0 >> 16) & 0xF;
    let sve_field = (pfr0 >> 32) & 0xF;
    let dit_field = (pfr0 >> 48) & 0xF;
    if fp_field == 1 {
        flags |= F_FP16;
    } // FP16 support
    if sve_field >= 1 {
        flags |= F_SVE;
    }
    if dit_field >= 1 {
        flags |= F_DIT;
    }

    // ID_AA64PFR1_EL1 fields
    let ssbs_field = (pfr1 >> 4) & 0xF;
    // ID_AA64PFR1_EL1: BT (BTI) is bits [3:0], MTE is bits [11:8].  BTI is
    // probed and reported only — SCTLR_EL1.BT0/BT1 are never set and the
    // kernel is not built with branch-protection (gap reviews 2026-09-29
    // core-kernel-14, 2026-10-10 N9).
    let bti_field = pfr1 & 0xF;
    let _ = (pfr1 >> 8) & 0xF;
    if ssbs_field >= 1 {
        flags |= F_SSBS;
    }
    if bti_field >= 1 {
        flags |= F_BTI;
    }

    // ID_AA64MMFR2_EL1 — check for I8MM (bits [55:52])
    let i8mm_field = (mmfr2 >> 52) & 0xF;
    if i8mm_field >= 1 {
        flags |= F_I8MM;
    }

    // DC ZVA block size — DCZID_EL0
    let dczid: u64;
    // Safety: DCZID_EL0 system-register read; nomem + nostack.
    unsafe {
        core::arch::asm!("mrs {}, dczid_el0", out(reg) dczid, options(nomem, nostack));
    }
    let dzp = (dczid >> 4) & 1; // 1 = DC ZVA prohibited
    if dzp == 0 {
        let bs = dczid & 0xF; // log2(block size in words) → bytes = 4 << bs
        let block_bytes = 4u32 << bs;
        ZVA_BLOCK_SIZE.store(block_bytes, Ordering::Release);
    }

    FEATURES.store(flags, Ordering::Release);
}

// ---------------------------------------------------------------------------
// Query API
// ---------------------------------------------------------------------------

#[inline]
fn has(flag: u32) -> bool {
    FEATURES.load(Ordering::Relaxed) & flag != 0
}

pub fn has_crc32() -> bool {
    has(F_CRC32)
}
pub fn has_sha1() -> bool {
    has(F_SHA1)
}
pub fn has_sha2() -> bool {
    has(F_SHA2)
}
pub fn has_aes() -> bool {
    has(F_AES)
}
pub fn has_pmull() -> bool {
    has(F_PMULL)
}
pub fn has_atomics() -> bool {
    has(F_ATOMICS)
}
pub fn has_rng() -> bool {
    has(F_RNG)
}
pub fn has_dit() -> bool {
    has(F_DIT)
}
pub fn has_sha3() -> bool {
    has(F_SHA3)
}
pub fn has_sha512() -> bool {
    has(F_SHA512)
}
pub fn has_fp16() -> bool {
    has(F_FP16)
}
pub fn has_dotprod() -> bool {
    has(F_DOTPROD)
}
pub fn has_sb() -> bool {
    has(F_SB)
}
pub fn has_ssbs() -> bool {
    has(F_SSBS)
}
pub fn has_bti() -> bool {
    has(F_BTI)
}
pub fn has_sve() -> bool {
    has(F_SVE)
}
pub fn has_i8mm() -> bool {
    has(F_I8MM)
}

/// Returns the DC ZVA block size in bytes, or 0 if DC ZVA is not available.
pub fn zva_block_size() -> u32 {
    ZVA_BLOCK_SIZE.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Boot-time feature summary (call after init() to print to UART)
// ---------------------------------------------------------------------------

/// Under qemu-hvf, skip the summary to avoid SIMD-triggered exception storms.
#[cfg(feature = "hvf-runtime")]
pub fn print_summary(_write_fn: impl FnMut(&str)) {}

/// Write a human-readable feature summary to the given writer function.
/// `write_fn` is called once per summary line.
#[cfg(not(feature = "hvf-runtime"))]
pub fn print_summary(mut write_fn: impl FnMut(&str)) {
    let flags = FEATURES.load(Ordering::Relaxed);
    let zva = ZVA_BLOCK_SIZE.load(Ordering::Relaxed);

    // Build compact summary: "cpu: CRC32 SHA1 SHA2 AES PMULL LSE DIT ..."
    let mut buf = [0u8; 160];
    let prefix = b"nexusai: cpu features:";
    buf[..prefix.len()].copy_from_slice(prefix);
    let mut pos = prefix.len();

    macro_rules! append_if {
        ($flag:expr, $name:expr) => {
            if flags & $flag != 0 {
                buf[pos] = b' ';
                pos += 1;
                let name = $name.as_bytes();
                buf[pos..pos + name.len()].copy_from_slice(name);
                pos += name.len();
            }
        };
    }

    append_if!(F_CRC32, "CRC32");
    append_if!(F_SHA1, "SHA1");
    append_if!(F_SHA2, "SHA256");
    append_if!(F_SHA3, "SHA3");
    append_if!(F_SHA512, "SHA512");
    append_if!(F_AES, "AES");
    append_if!(F_PMULL, "PMULL");
    append_if!(F_ATOMICS, "LSE");
    append_if!(F_RNG, "RNG");
    append_if!(F_DIT, "DIT");
    append_if!(F_FP16, "FP16");
    append_if!(F_DOTPROD, "DotProd");
    append_if!(F_SVE, "SVE");
    append_if!(F_I8MM, "I8MM");
    append_if!(F_SB, "SB");
    append_if!(F_SSBS, "SSBS");
    append_if!(F_BTI, "BTI");

    if flags == 0 {
        let none = b" (none detected)";
        buf[pos..pos + none.len()].copy_from_slice(none);
        pos += none.len();
    }

    if let Ok(s) = core::str::from_utf8(&buf[..pos]) {
        write_fn(s);
    }

    if zva > 0 {
        let mut zbuf = [0u8; 48];
        let zprefix = b"nexusai: dc zva block size: ";
        zbuf[..zprefix.len()].copy_from_slice(zprefix);
        let mut zpos = zprefix.len();
        zpos += fmt_dec_u32(zva, &mut zbuf[zpos..]);
        let suffix = b" bytes";
        zbuf[zpos..zpos + suffix.len()].copy_from_slice(suffix);
        zpos += suffix.len();
        if let Ok(s) = core::str::from_utf8(&zbuf[..zpos]) {
            write_fn(s);
        }
    }
}

fn fmt_dec_u32(mut value: u32, buf: &mut [u8]) -> usize {
    if value == 0 {
        if !buf.is_empty() {
            buf[0] = b'0';
        }
        return 1;
    }
    let mut tmp = [0u8; 10];
    let mut i = 0;
    while value > 0 {
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
        i += 1;
    }
    let len = core::cmp::min(i, buf.len());
    for j in 0..len {
        buf[j] = tmp[i - 1 - j];
    }
    len
}

// ---------------------------------------------------------------------------
// DIT — Data Independent Timing
// ---------------------------------------------------------------------------

/// Enable Data Independent Timing mode (PSTATE.DIT = 1).
///
/// When DIT is set, the CPU guarantees that the timing of certain data-
/// processing instructions is independent of the values of the data being
/// processed.  This hardens crypto operations against timing side-channels.
///
/// No-op if the CPU does not support `FEAT_DIT`.
#[inline]
pub fn enable_dit() {
    if !has(F_DIT) {
        return;
    }
    // Safety: MSR to PSTATE.DIT on a CPU that advertises FEAT_DIT is safe.
    // We use the raw system register encoding S3_3_C4_C2_5 because the
    // assembler only recognizes the "dit" mnemonic at -march=armv8.4-a+.
    unsafe {
        core::arch::asm!(
            "msr S3_3_C4_C2_5, {v}",
            v = in(reg) 1u64,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Disable Data Independent Timing mode (PSTATE.DIT = 0).
#[inline]
pub fn disable_dit() {
    if !has(F_DIT) {
        return;
    }
    // Safety: PSTATE.DIT sysreg write; FEAT_DIT gated by has() above; nomem + nostack.
    unsafe {
        core::arch::asm!(
            "msr S3_3_C4_C2_5, {v}",
            v = in(reg) 0u64,
            options(nomem, nostack, preserves_flags),
        );
    }
}

// ---------------------------------------------------------------------------
// Speculation Barrier
// ---------------------------------------------------------------------------

/// Issue a speculation barrier (SB instruction if available, ISB fallback).
#[inline]
pub fn speculation_barrier() {
    // Safety: SB/ISB speculation barriers; nomem + nostack (SB encoding gated by has(F_SB)).
    unsafe {
        if has(F_SB) {
            // SB encoding: 0xD50330FF
            core::arch::asm!(".inst 0xD50330FF", options(nomem, nostack));
        } else {
            core::arch::asm!("isb", options(nomem, nostack, preserves_flags));
        }
    }
}

// ---------------------------------------------------------------------------
// Fast memory zeroing (DC ZVA accelerated)
// ---------------------------------------------------------------------------

/// Zero a naturally-aligned memory region using the fastest available method.
///
/// Falls back to 128-byte `stp`-based zeroing if DC ZVA is unavailable.
/// `start` and `len` should be 16-byte aligned for best performance.
///
/// # Safety
/// The caller must ensure `start..start+len` is a valid, writable region.
pub unsafe fn fast_zero(start: usize, len: usize) {
    let zva_bs = ZVA_BLOCK_SIZE.load(Ordering::Relaxed) as usize;
    // Safety: both back-ends share this fn's contract — start..start+len is
    // a valid writable region (caller's guarantee).
    unsafe {
        if zva_bs >= 16 && len >= zva_bs * 2 {
            fast_zero_zva(start, len, zva_bs);
        } else {
            fast_zero_stp(start, len);
        }
    }
}

/// Zero memory using DC ZVA (Data Cache Zero by VA).
///
/// DC ZVA writes a full cache-line-sized block of zeros to memory without
/// a read-allocate, making it significantly faster than store-based zeroing
/// for large regions.
#[inline(never)]
unsafe fn fast_zero_zva(start: usize, len: usize, zva_bs: usize) {
    let end = start + len;
    let mut addr = start;

    // Handle leading bytes that aren't aligned to ZVA block size.
    let aligned_start = (start + zva_bs - 1) & !(zva_bs - 1);
    // Safety: caller guarantees start..start+len is valid and writable;
    // this loop covers the sub-alignment head of that region.
    unsafe {
        while addr < aligned_start && addr < end {
            *(addr as *mut u8) = 0;
            addr += 1;
        }
    }

    // Main loop: DC ZVA one block at a time.
    let aligned_end = end & !(zva_bs - 1);
    // Safety: addr..addr+zva_bs stays inside the caller's writable region;
    // DC ZVA requires FEAT_ZVA, which the dispatcher checked (zva_bs != 0
    // implies the feature probe succeeded).
    unsafe {
        while addr < aligned_end {
            core::arch::asm!("dc zva, {addr}", addr = in(reg) addr, options(nostack));
            addr += zva_bs;
        }
    }

    // Trailing bytes.
    // Safety: same writable-region contract as the head loop.
    unsafe {
        while addr < end {
            *(addr as *mut u8) = 0;
            addr += 1;
        }
    }
}

/// Zero memory using paired 128-bit stores (16 bytes per STP).
///
/// Processes 128 bytes per iteration (8 × STP xzr,xzr), which is ~16×
/// faster than byte-by-byte zeroing.
#[inline(never)]
unsafe fn fast_zero_stp(start: usize, len: usize) {
    let end = start + len;
    let mut addr = start;

    // Align to 16 bytes.
    // Safety: caller guarantees start..start+len is valid and writable;
    // this loop covers the sub-alignment head of that region.
    unsafe {
        while addr < end && (addr & 0xF) != 0 {
            *(addr as *mut u8) = 0;
            addr += 1;
        }
    }

    // 128-byte main loop.
    // Safety: addr..addr+128 stays inside the caller's writable region
    // (loop bound addr + 128 <= end).
    unsafe {
        while addr + 128 <= end {
            core::arch::asm!(
                "stp xzr, xzr, [{a}]",
                "stp xzr, xzr, [{a}, #16]",
                "stp xzr, xzr, [{a}, #32]",
                "stp xzr, xzr, [{a}, #48]",
                "stp xzr, xzr, [{a}, #64]",
                "stp xzr, xzr, [{a}, #80]",
                "stp xzr, xzr, [{a}, #96]",
                "stp xzr, xzr, [{a}, #112]",
                a = in(reg) addr,
                options(nostack),
            );
            addr += 128;
        }
    }

    // Remaining 16-byte chunks.
    // Safety: addr..addr+16 stays inside the caller's writable region.
    unsafe {
        while addr + 16 <= end {
            core::arch::asm!(
                "stp xzr, xzr, [{a}]",
                a = in(reg) addr,
                options(nostack),
            );
            addr += 16;
        }
    }

    // Trailing bytes.
    // Safety: same writable-region contract as the head loop.
    unsafe {
        while addr < end {
            *(addr as *mut u8) = 0;
            addr += 1;
        }
    }
}

/// Public entry point for STP-based fast zeroing, callable before `init()`.
///
/// # Safety
/// The caller must ensure `start..start+len` is a valid, writable region.
pub unsafe fn fast_zero_stp_pub(start: usize, len: usize) {
    // Safety: forwards this fn's documented contract (valid writable region)
    // to fast_zero_stp.
    unsafe { fast_zero_stp(start, len) };
}

// ---------------------------------------------------------------------------
// Hardware CRC32
// ---------------------------------------------------------------------------

/// Compute CRC32C (Castagnoli) over a byte slice using hardware CRC32
/// instructions when available, falling back to a lookup-table
/// implementation otherwise.
pub fn crc32c(initial: u32, data: &[u8]) -> u32 {
    if has(F_CRC32) {
        // Safety: crc32c_hw's contract — FEAT_CRC32 gated by has(F_CRC32) here.
        unsafe { crc32c_hw(initial, data) }
    } else {
        crc32c_sw(initial, data)
    }
}

/// Hardware CRC32C using the ARM CRC32 extension.
unsafe fn crc32c_hw(mut crc: u32, data: &[u8]) -> u32 {
    let mut i = 0usize;
    let len = data.len();
    let ptr = data.as_ptr();

    // Process 8 bytes at a time.
    // Safety: i + 8 <= len keeps the unaligned u64 read inside `data`;
    // CRC32C insns require FEAT_CRC32, gated by the caller (crc32()
    // dispatches on has(F_CRC32)); the asm is register-only.
    unsafe {
        while i + 8 <= len {
            let val = ptr.add(i).cast::<u64>().read_unaligned();
            core::arch::asm!(
                "crc32cx {w_crc:w}, {w_crc:w}, {val}",
                w_crc = inout(reg) crc,
                val = in(reg) val,
                options(nomem, nostack, preserves_flags),
            );
            i += 8;
        }
    }

    // Process 4 bytes.
    // Safety: i + 4 <= len keeps the read inside `data`; same FEAT_CRC32
    // gate as above.
    unsafe {
        if i + 4 <= len {
            let val = ptr.add(i).cast::<u32>().read_unaligned();
            core::arch::asm!(
                "crc32cw {w_crc:w}, {w_crc:w}, {w_val:w}",
                w_crc = inout(reg) crc,
                w_val = in(reg) val,
                options(nomem, nostack, preserves_flags),
            );
            i += 4;
        }
    }

    // Process 2 bytes.
    // Safety: i + 2 <= len keeps the read inside `data`; same FEAT_CRC32
    // gate as above.
    unsafe {
        if i + 2 <= len {
            let val = ptr.add(i).cast::<u16>().read_unaligned();
            core::arch::asm!(
                "crc32ch {w_crc:w}, {w_crc:w}, {w_val:w}",
                w_crc = inout(reg) crc,
                w_val = in(reg) u32::from(val),
                options(nomem, nostack, preserves_flags),
            );
            i += 2;
        }
    }

    // Process remaining byte.
    // Safety: i < len keeps the read inside `data`; same FEAT_CRC32 gate.
    unsafe {
        if i < len {
            let val = *ptr.add(i);
            core::arch::asm!(
                "crc32cb {w_crc:w}, {w_crc:w}, {w_val:w}",
                w_crc = inout(reg) crc,
                w_val = in(reg) u32::from(val),
                options(nomem, nostack, preserves_flags),
            );
        }
    }

    crc
}

/// Software CRC32C fallback (slice-by-1 with precomputed table).
fn crc32c_sw(mut crc: u32, data: &[u8]) -> u32 {
    crc = !crc;
    for &byte in data {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = CRC32C_TABLE[idx] ^ (crc >> 8);
    }
    !crc
}

#[rustfmt::skip]
static CRC32C_TABLE: [u32; 256] = {
    let poly: u32 = 0x82F6_3B78;
    let mut table = [0u32; 256];
    let mut i = 0u32;
    while i < 256 {
        let mut crc = i;
        let mut j = 0;
        while j < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ poly;
            } else {
                crc >>= 1;
            }
            j += 1;
        }
        table[i as usize] = crc;
        i += 1;
    }
    table
};

// ---------------------------------------------------------------------------
// Hardware SHA-256
// ---------------------------------------------------------------------------

/// Compute SHA-256 of `input`, using ARM SHA2 NEON extension when available.
pub fn sha256(input: &[u8]) -> [u8; 32] {
    if !input.is_empty() {
        let ptr = input.as_ptr() as usize;
        if ptr == 0 || ptr < 0x1000 {
            let mut uart = crate::drivers::uart::Uart::new();
            uart.write_line("nexusai: cpufeatures::sha256 rejected invalid non-empty slice");
            return [0u8; 32];
        }
    }
    if has(F_SHA2) {
        // Safety: sha256_hw's contract — FEAT_SHA2 gated by has(F_SHA2) here; input is a live slice.
        unsafe { sha256_hw(input) }
    } else {
        sha256_sw(input)
    }
}

/// SHA-256 round constants.
#[rustfmt::skip]
static K256: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5, 0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
    0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3, 0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
    0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc, 0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7, 0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
    0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13, 0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
    0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3, 0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5, 0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208, 0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];

/// Compress exactly one 64-byte block into `(h0123, h4567)` using the ARM
/// SHA2 NEON instructions.
///
/// Factored out of the former `sha256_hw` (2026-10-11, cpufeatures truncation
/// fix) so the caller can stream full blocks straight out of `input` without
/// ever copying the whole message into a fixed-size buffer first — that
/// fixed buffer (2048 B, with the message itself capped at 1900 B) was the
/// root cause of OTA-8's silent-digest-corruption finding: any input over
/// 1900 B was truncated before a single round ran, with no error, no panic,
/// just a wrong hash. Streaming removes the cap entirely; only the final
/// partial block + padding needs a small bounded buffer now (see
/// `sha256_hw` below).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn sha256_hw_compress_block(h0123: &mut [u32; 4], h4567: &mut [u32; 4], block: &[u8; 64]) {
    // Load 16 message words (big-endian) into four 128-bit chunks.
    let mut w0 = load_be_u32x4(block, 0);
    let mut w1 = load_be_u32x4(block, 16);
    let mut w2 = load_be_u32x4(block, 32);
    let mut w3 = load_be_u32x4(block, 48);

    // Save current hash state.
    let saved_h0123 = *h0123;
    let saved_h4567 = *h4567;

    // 64 rounds, 4 at a time via SHA256H/SHA256H2/SHA256SU0/SHA256SU1.
    macro_rules! sha256_round4 {
        ($w:expr, $ki:expr) => {{
            let k = load_u32x4_from_slice(&K256, $ki);
            let wk = vadd_u32x4($w, k);
            sha256_hash_pair(h0123, h4567, wk);
        }};
    }

    macro_rules! sha256_schedule_and_round {
        ($w0:expr, $w1:expr, $w2:expr, $w3:expr, $ki:expr) => {{
            sha256_round4!($w0, $ki);
            sha256_schedule(&mut $w0, $w1, $w2, $w3);
        }};
    }

    // Rounds 0-15: just rounds, w0-w3 already loaded.
    // Safety: the macro-expanded sha256_hash_pair/sha256_schedule bodies are
    // register-only SHA2 NEON ops (SHA256H/H2/SU0/SU1 via asm ld1/st1 on the
    // 16-byte stack state and message-schedule words, all in-bounds by
    // construction). FEAT_SHA2 availability is the caller's gate (sha256()
    // dispatches on has(F_SHA2)).
    unsafe {
        sha256_schedule_and_round!(w0, w1, w2, w3, 0);
        sha256_schedule_and_round!(w1, w2, w3, w0, 4);
        sha256_schedule_and_round!(w2, w3, w0, w1, 8);
        sha256_schedule_and_round!(w3, w0, w1, w2, 12);
    }

    // Rounds 16-63.
    // Safety: same contract as the rounds 0-15 block above.
    unsafe {
        sha256_schedule_and_round!(w0, w1, w2, w3, 16);
        sha256_schedule_and_round!(w1, w2, w3, w0, 20);
        sha256_schedule_and_round!(w2, w3, w0, w1, 24);
        sha256_schedule_and_round!(w3, w0, w1, w2, 28);

        sha256_schedule_and_round!(w0, w1, w2, w3, 32);
        sha256_schedule_and_round!(w1, w2, w3, w0, 36);
        sha256_schedule_and_round!(w2, w3, w0, w1, 40);
        sha256_schedule_and_round!(w3, w0, w1, w2, 44);
    }

    // Last 16 rounds: no more scheduling needed.
    // Safety: same contract as the rounds 0-15 block above.
    unsafe {
        sha256_round4!(w0, 48);
        sha256_round4!(w1, 52);
        sha256_round4!(w2, 56);
        sha256_round4!(w3, 60);
    }

    // Add saved state back (feed-forward).
    *h0123 = vadd_u32x4(*h0123, saved_h0123);
    *h4567 = vadd_u32x4(*h4567, saved_h4567);
}

/// SHA-256 using ARM SHA2 NEON instructions (SHA256H, SHA256H2, SHA256SU0, SHA256SU1).
///
/// Processes 64-byte blocks using 128-bit NEON registers, roughly 3-5× faster
/// than software on Cortex-A72 class cores. Streams full blocks directly from
/// `input` (no length limit); only the final partial block plus the
/// `0x80`-pad-length trailer is ever copied into a small, fixed (128-byte,
/// i.e. two blocks) local buffer. See `sha256_hw_compress_block` for the
/// 2026-10-11 fix history — this replaces the old single-fixed-buffer design
/// that silently truncated any input over 1900 bytes.
unsafe fn sha256_hw(input: &[u8]) -> [u8; 32] {
    // Initial hash values (SHA-256 IV).
    let mut h0123: [u32; 4] = [0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a];
    let mut h4567: [u32; 4] = [0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19];

    let bit_len = (input.len() as u64) * 8;
    let mut chunks = input.chunks_exact(64);
    for block in &mut chunks {
        // `chunks_exact` guarantees exactly 64 bytes; the conversion cannot fail.
        let block: &[u8; 64] = block.try_into().unwrap();
        // Safety: block is a 64-byte chunk of the live input slice; the
        // SHA2 gate ran in the caller (sha256()).
        unsafe { sha256_hw_compress_block(&mut h0123, &mut h4567, block) };
    }
    let remainder = chunks.remainder();

    // Final block(s): remainder (<64 B) + 0x80 + zero pad + 8-byte bit length.
    // remainder.len() <= 63, so this is at most 63 + 1 + 63 + 8 = 135 bytes,
    // always within two 64-byte blocks -- 128 B is enough, with room to spare.
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    let mut total_len = remainder.len();
    tail[total_len] = 0x80;
    total_len += 1;
    while total_len % 64 != 56 {
        total_len += 1;
    }
    tail[total_len..total_len + 8].copy_from_slice(&bit_len.to_be_bytes());
    total_len += 8;

    let mut offset = 0;
    while offset < total_len {
        let block: &[u8; 64] = tail[offset..offset + 64].try_into().unwrap();
        // Safety: block is a 64-byte window of the stack tail buffer;
        // SHA2 gate as above.
        unsafe { sha256_hw_compress_block(&mut h0123, &mut h4567, block) };
        offset += 64;
    }

    // Convert hash to big-endian bytes.
    let mut out = [0u8; 32];
    for i in 0..4 {
        out[i * 4..(i + 1) * 4].copy_from_slice(&h0123[i].to_be_bytes());
        out[16 + i * 4..16 + (i + 1) * 4].copy_from_slice(&h4567[i].to_be_bytes());
    }
    out
}

// --- SHA-256 NEON helper functions ---

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn sha256_hash_pair(state0: &mut [u32; 4], state1: &mut [u32; 4], wk: [u32; 4]) {
    // SHA256H processes 4 rounds of SHA-256, updating state0 using state1
    // and the combined message+round-constant (wk).
    // SHA256H2 does the complementary update for state1.
    //
    // The ARM SHA2 instructions encode:
    //   SHA256H  Qd, Qn, Vm.4S
    //   SHA256H2 Qd, Qn, Vm.4S
    let _ = *state0;
    // Safety: ld1/st1 touch the 16-byte state/wk arrays whose pointers are
    // derived from live stack references (state0/state1 are &mut, wk is a
    // by-value stack copy); SHA256H/H2 require FEAT_SHA2, gated by the
    // dispatch in sha256().
    unsafe {
        core::arch::asm!(
            ".arch_extension crypto",
            "ld1 {{v0.4s}}, [{s0_ptr}]",
            "ld1 {{v1.4s}}, [{s1_ptr}]",
            "ld1 {{v2.4s}}, [{wk_ptr}]",
            "mov v3.16b, v0.16b",       // save state0
            "sha256h q0, q1, v2.4s",    // update state0
            "sha256h2 q1, q3, v2.4s",   // update state1
            "st1 {{v0.4s}}, [{s0_ptr}]",
            "st1 {{v1.4s}}, [{s1_ptr}]",
            s0_ptr = in(reg) state0.as_mut_ptr(),
            s1_ptr = in(reg) state1.as_mut_ptr(),
            wk_ptr = in(reg) wk.as_ptr(),
            out("v0") _,
            out("v1") _,
            out("v2") _,
            out("v3") _,
            options(nostack),
        );
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
unsafe fn sha256_schedule(w0: &mut [u32; 4], w1: [u32; 4], w2: [u32; 4], w3: [u32; 4]) {
    // SHA256SU0 Vd.4S, Vn.4S — partial schedule update
    // SHA256SU1 Vd.4S, Vn.4S, Vm.4S — complete schedule update
    // Safety: ld1/st1 touch the 16-byte schedule words derived from live
    // stack references; FEAT_SHA2 gated by the sha256() dispatch.
    unsafe {
        core::arch::asm!(
            ".arch_extension crypto",
            "ld1 {{v0.4s}}, [{w0_ptr}]",
            "ld1 {{v1.4s}}, [{w1_ptr}]",
            "ld1 {{v2.4s}}, [{w2_ptr}]",
            "ld1 {{v3.4s}}, [{w3_ptr}]",
            "sha256su0 v0.4s, v1.4s",
            "sha256su1 v0.4s, v2.4s, v3.4s",
            "st1 {{v0.4s}}, [{w0_ptr}]",
            w0_ptr = in(reg) w0.as_mut_ptr(),
            w1_ptr = in(reg) w1.as_ptr(),
            w2_ptr = in(reg) w2.as_ptr(),
            w3_ptr = in(reg) w3.as_ptr(),
            out("v0") _,
            out("v1") _,
            out("v2") _,
            out("v3") _,
            options(nostack),
        );
    }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
fn load_be_u32x4(data: &[u8], offset: usize) -> [u32; 4] {
    [
        u32::from_be_bytes([
            data[offset],
            data[offset + 1],
            data[offset + 2],
            data[offset + 3],
        ]),
        u32::from_be_bytes([
            data[offset + 4],
            data[offset + 5],
            data[offset + 6],
            data[offset + 7],
        ]),
        u32::from_be_bytes([
            data[offset + 8],
            data[offset + 9],
            data[offset + 10],
            data[offset + 11],
        ]),
        u32::from_be_bytes([
            data[offset + 12],
            data[offset + 13],
            data[offset + 14],
            data[offset + 15],
        ]),
    ]
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
fn load_u32x4_from_slice(data: &[u32], offset: usize) -> [u32; 4] {
    [
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
fn vadd_u32x4(a: [u32; 4], b: [u32; 4]) -> [u32; 4] {
    [
        a[0].wrapping_add(b[0]),
        a[1].wrapping_add(b[1]),
        a[2].wrapping_add(b[2]),
        a[3].wrapping_add(b[3]),
    ]
}

/// Software SHA-256 fallback (identical to the existing ota.rs implementation).
fn rotr(v: u32, b: u32) -> u32 {
    v.rotate_right(b)
}

#[rustfmt::skip]
const SHA256_SW_K: [u32; 64] = [
    0x428a_2f98, 0x7137_4491, 0xb5c0_fbcf, 0xe9b5_dba5,
    0x3956_c25b, 0x59f1_11f1, 0x923f_82a4, 0xab1c_5ed5,
    0xd807_aa98, 0x1283_5b01, 0x2431_85be, 0x550c_7dc3,
    0x72be_5d74, 0x80de_b1fe, 0x9bdc_06a7, 0xc19b_f174,
    0xe49b_69c1, 0xefbe_4786, 0x0fc1_9dc6, 0x240c_a1cc,
    0x2de9_2c6f, 0x4a74_84aa, 0x5cb0_a9dc, 0x76f9_88da,
    0x983e_5152, 0xa831_c66d, 0xb003_27c8, 0xbf59_7fc7,
    0xc6e0_0bf3, 0xd5a7_9147, 0x06ca_6351, 0x1429_2967,
    0x27b7_0a85, 0x2e1b_2138, 0x4d2c_6dfc, 0x5338_0d13,
    0x650a_7354, 0x766a_0abb, 0x81c2_c92e, 0x9272_2c85,
    0xa2bf_e8a1, 0xa81a_664b, 0xc24b_8b70, 0xc76c_51a3,
    0xd192_e819, 0xd699_0624, 0xf40e_3585, 0x106a_a070,
    0x19a4_c116, 0x1e37_6c08, 0x2748_774c, 0x34b0_bcb5,
    0x391c_0cb3, 0x4ed8_aa4a, 0x5b9c_ca4f, 0x682e_6ff3,
    0x748f_82ee, 0x78a5_636f, 0x84c8_7814, 0x8cc7_0208,
    0x90be_fffa, 0xa450_6ceb, 0xbef9_a3f7, 0xc671_78f2,
];

/// Compress exactly one 64-byte block into `h` in plain Rust. Factored out
/// of the former `sha256_sw` (2026-10-11 truncation fix) for the same reason
/// as `sha256_hw_compress_block` above — streaming full blocks directly out
/// of the input removes the old fixed-buffer input-size cap entirely.
fn sha256_sw_compress_block(h: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, item) in w.iter_mut().enumerate().take(16) {
        let b = i * 4;
        (*item) = u32::from_be_bytes([block[b], block[b + 1], block[b + 2], block[b + 3]]);
    }
    for i in 16..64 {
        let s0 = rotr(w[i - 15], 7) ^ rotr(w[i - 15], 18) ^ (w[i - 15] >> 3);
        let s1 = rotr(w[i - 2], 17) ^ rotr(w[i - 2], 19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let (mut a, mut b, mut c, mut d) = (h[0], h[1], h[2], h[3]);
    let (mut e, mut f, mut g, mut hh) = (h[4], h[5], h[6], h[7]);

    for i in 0..64 {
        let s1 = rotr(e, 6) ^ rotr(e, 11) ^ rotr(e, 25);
        let ch = (e & f) ^ ((!e) & g);
        let t1 = hh
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_SW_K[i])
            .wrapping_add(w[i]);
        let s0 = rotr(a, 2) ^ rotr(a, 13) ^ rotr(a, 22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }

    h[0] = h[0].wrapping_add(a);
    h[1] = h[1].wrapping_add(b);
    h[2] = h[2].wrapping_add(c);
    h[3] = h[3].wrapping_add(d);
    h[4] = h[4].wrapping_add(e);
    h[5] = h[5].wrapping_add(f);
    h[6] = h[6].wrapping_add(g);
    h[7] = h[7].wrapping_add(hh);
}

/// Pure-software SHA-256 fallback (no `FEAT_SHA2`). Streams full 64-byte
/// blocks directly from `input` (no length limit); only the final partial
/// block plus the `0x80`-pad-length trailer uses a small, fixed (128-byte)
/// local buffer. See `sha256_sw_compress_block` for the 2026-10-11 fix
/// history — this replaces the old single-fixed-buffer design that silently
/// truncated any input over 1900 bytes to a wrong digest.
fn sha256_sw(input: &[u8]) -> [u8; 32] {
    #[rustfmt::skip]
    let mut h: [u32; 8] = [
        0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (input.len() as u64) * 8;
    let mut chunks = input.chunks_exact(64);
    for block in &mut chunks {
        let block: &[u8; 64] = block.try_into().unwrap();
        sha256_sw_compress_block(&mut h, block);
    }
    let remainder = chunks.remainder();

    // Final block(s): remainder (<64 B) + 0x80 + zero pad + 8-byte bit
    // length; always fits in two 64-byte blocks (<=135 B), see sha256_hw.
    let mut tail = [0u8; 128];
    tail[..remainder.len()].copy_from_slice(remainder);
    let mut total_len = remainder.len();
    tail[total_len] = 0x80;
    total_len += 1;
    while total_len % 64 != 56 {
        total_len += 1;
    }
    tail[total_len..total_len + 8].copy_from_slice(&bit_len.to_be_bytes());
    total_len += 8;

    let mut offset = 0;
    while offset < total_len {
        let block: &[u8; 64] = tail[offset..offset + 64].try_into().unwrap();
        sha256_sw_compress_block(&mut h, block);
        offset += 64;
    }

    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// HMAC-SHA-256 using the accelerated SHA-256 implementation.
/// `SHA256(prefix || payload)`, where `prefix` is exactly one 64-byte block
/// (the HMAC ipad/opad use case), without ever concatenating `prefix` and
/// `payload` into a single buffer. `prefix` is block-aligned by
/// construction, so it is compressed as the first full block, then
/// `payload` streams through exactly like `sha256_hw`/`sha256_sw` above —
/// no length limit on `payload` either. Fixes the second half of the
/// 2026-10-11 cpufeatures truncation bug: the old `hmac_sha256` built
/// `ipad || payload` into the same 2048-byte buffer `sha256_hw`/`sha256_sw`
/// used to cap at 1900 bytes, so any HMAC payload over ~1984 bytes was
/// silently hashed wrong.
fn sha256_prefixed(prefix: &[u8; 64], payload: &[u8]) -> [u8; 32] {
    let bit_len = ((64 + payload.len()) as u64) * 8;
    if has(F_SHA2) {
        let mut h0123: [u32; 4] = [0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a];
        let mut h4567: [u32; 4] = [0x510e_527f, 0x9b05_688c, 0x1f83_d9ab, 0x5be0_cd19];
        // Safety: sha256_hw_compress_block's contract — FEAT_SHA2 gated by has() above; prefix/payload are live slices.
        unsafe {
            sha256_hw_compress_block(&mut h0123, &mut h4567, prefix);
            let mut chunks = payload.chunks_exact(64);
            for block in &mut chunks {
                let block: &[u8; 64] = block.try_into().unwrap();
                sha256_hw_compress_block(&mut h0123, &mut h4567, block);
            }
            let remainder = chunks.remainder();
            let mut tail = [0u8; 128];
            tail[..remainder.len()].copy_from_slice(remainder);
            let mut total_len = remainder.len();
            tail[total_len] = 0x80;
            total_len += 1;
            while total_len % 64 != 56 {
                total_len += 1;
            }
            tail[total_len..total_len + 8].copy_from_slice(&bit_len.to_be_bytes());
            total_len += 8;
            let mut offset = 0;
            while offset < total_len {
                let block: &[u8; 64] = tail[offset..offset + 64].try_into().unwrap();
                sha256_hw_compress_block(&mut h0123, &mut h4567, block);
                offset += 64;
            }
        }
        let mut out = [0u8; 32];
        for i in 0..4 {
            out[i * 4..(i + 1) * 4].copy_from_slice(&h0123[i].to_be_bytes());
            out[16 + i * 4..16 + (i + 1) * 4].copy_from_slice(&h4567[i].to_be_bytes());
        }
        out
    } else {
        #[rustfmt::skip]
        let mut h: [u32; 8] = [
            0x6a09_e667, 0xbb67_ae85, 0x3c6e_f372, 0xa54f_f53a, 0x510e_527f, 0x9b05_688c, 0x1f83_d9ab,
            0x5be0_cd19,
        ];
        sha256_sw_compress_block(&mut h, prefix);
        let mut chunks = payload.chunks_exact(64);
        for block in &mut chunks {
            let block: &[u8; 64] = block.try_into().unwrap();
            sha256_sw_compress_block(&mut h, block);
        }
        let remainder = chunks.remainder();
        let mut tail = [0u8; 128];
        tail[..remainder.len()].copy_from_slice(remainder);
        let mut total_len = remainder.len();
        tail[total_len] = 0x80;
        total_len += 1;
        while total_len % 64 != 56 {
            total_len += 1;
        }
        tail[total_len..total_len + 8].copy_from_slice(&bit_len.to_be_bytes());
        total_len += 8;
        let mut offset = 0;
        while offset < total_len {
            let block: &[u8; 64] = tail[offset..offset + 64].try_into().unwrap();
            sha256_sw_compress_block(&mut h, block);
            offset += 64;
        }
        let mut out = [0u8; 32];
        for (i, v) in h.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&v.to_be_bytes());
        }
        out
    }
}

/// HMAC-SHA-256 using the accelerated SHA-256 implementation. No length
/// limit on `payload` (see `sha256_prefixed`).
pub fn hmac_sha256(key: &[u8; 32], payload: &[u8]) -> [u8; 32] {
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..32 {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }

    let inner = sha256_prefixed(&ipad, payload);

    let mut outer_buf = [0u8; 96];
    outer_buf[..64].copy_from_slice(&opad);
    outer_buf[64..96].copy_from_slice(&inner);
    sha256(&outer_buf)
}

// ---------------------------------------------------------------------------
// Prefetch hints
// ---------------------------------------------------------------------------

/// Issue a data prefetch for load (PRFM PLDL1KEEP).
///
/// Hints the CPU to bring the cache line containing `addr` into the L1
/// data cache.  This is a performance hint only; the CPU may ignore it.
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn prefetch_read(addr: usize) {
    // Safety: PRFM is a non-faulting cache hint — no architectural dereference of addr.
    unsafe {
        core::arch::asm!(
            "prfm pldl1keep, [{addr}]",
            addr = in(reg) addr,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Issue a data prefetch for store (PRFM PSTL1KEEP).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn prefetch_write(addr: usize) {
    // Safety: PRFM is a non-faulting cache hint — no architectural dereference of addr.
    unsafe {
        core::arch::asm!(
            "prfm pstl1keep, [{addr}]",
            addr = in(reg) addr,
            options(nomem, nostack, preserves_flags),
        );
    }
}

/// Prefetch for streaming load (L2 cache, PRFM PLDL2STRM).
// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: SHA-256/NEON kernel inner helper.
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn prefetch_read_stream(addr: usize) {
    // Safety: PRFM is a non-faulting cache hint — no architectural dereference of addr.
    unsafe {
        core::arch::asm!(
            "prfm pldl2strm, [{addr}]",
            addr = in(reg) addr,
            options(nomem, nostack, preserves_flags),
        );
    }
}

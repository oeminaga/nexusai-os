#![no_std]
#![no_main]

use core::panic::PanicInfo;

mod bl31_params;
mod elf;

#[cfg(feature = "boot-kernel")]
mod sdmmc;

// PQC-4b: every boot-kernel build needs `verify::header_len_for_version`
// to find the image behind a 1- or 8-sector header; only verified-boot
// builds use the signature paths.
#[cfg(feature = "boot-kernel")]
#[allow(dead_code)]
mod verify;
mod wdt_regs;

#[cfg(feature = "boot-kernel")]
mod bootctl;

#[cfg(feature = "boot-kernel")]
mod measurement;

// RFC 0002 Phase 2: the verified-boot build pins the release signing public
// key at compile time.  `NEXUSAI_BOOT_PUBKEY` is 64 hex chars (raw 32-byte
// Ed25519 key, e.g. the .pub emitted by tools/sign_ota_manifest.py keygen).
// The const assert fails the BUILD when the feature is on without a key, so
// a verified image can never ship with a placeholder trust anchor.
#[cfg(feature = "verified-boot")]
const BOOT_PUBKEY_HEX: &str = match option_env!("NEXUSAI_BOOT_PUBKEY") {
    Some(s) => s,
    None => "",
};
#[cfg(feature = "verified-boot")]
const _: () = assert!(
    BOOT_PUBKEY_HEX.len() == 64,
    "verified-boot requires NEXUSAI_BOOT_PUBKEY=<64 hex chars> at build time"
);

#[cfg(feature = "verified-boot")]
fn boot_pubkey() -> [u8; 32] {
    fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            b'A'..=b'F' => c - b'A' + 10,
            _ => 0,
        }
    }
    let hex = BOOT_PUBKEY_HEX.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = (nibble(hex[2 * i]) << 4) | nibble(hex[2 * i + 1]);
        i += 1;
    }
    out
}

#[cfg(feature = "verified-boot")]
fn ed25519_verify_impl(pubkey: &[u8; 32], digest: &[u8; 32], signature: &[u8; 64]) -> bool {
    let pk = match ed25519_compact::PublicKey::from_slice(pubkey) {
        Ok(p) => p,
        Err(_) => return false,
    };
    let sig = match ed25519_compact::Signature::from_slice(signature) {
        Ok(s) => s,
        Err(_) => return false,
    };
    pk.verify(digest, &sig).is_ok()
}

// PQC-4b (2026-10-11): the optional ML-DSA-65 boot anchor, materialised by
// build.rs from NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH (empty when unset).  A v3
// hybrid header is verified against BOTH anchors or refused — never on its
// Ed25519 half alone.  `verified-boot-pq` makes the anchor mandatory.
#[cfg(feature = "verified-boot")]
const BOOT_MLDSA65_PUBKEY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/boot_mldsa65.pub"));
#[cfg(feature = "verified-boot-pq")]
const _: () = assert!(
    BOOT_MLDSA65_PUBKEY.len() == verify::MLDSA65_PUBKEY_BYTES,
    "verified-boot-pq requires NEXUSAI_BOOT_MLDSA65_PUBKEY_PATH=<raw 1952-byte ML-DSA-65 key> at build time"
);

#[cfg(feature = "verified-boot")]
fn boot_mldsa65_pubkey() -> Option<&'static [u8; verify::MLDSA65_PUBKEY_BYTES]> {
    BOOT_MLDSA65_PUBKEY.try_into().ok()
}

/// FIPS 204 ML-DSA-65 verify, pure mode, empty context — byte-identical to
/// the kernel's `pqc_sig::verify_mldsa65` and to `openssl pkeyutl -rawin`.
#[cfg(feature = "verified-boot")]
fn mldsa65_verify_impl(
    pk: &[u8; verify::MLDSA65_PUBKEY_BYTES],
    msg: &[u8],
    sig: &[u8; verify::MLDSA65_SIG_BYTES],
) -> bool {
    use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, VerifyingKey};
    let Ok(enc_pk) = <&EncodedVerifyingKey<MlDsa65>>::try_from(&pk[..]) else {
        return false;
    };
    let Ok(enc_sig) = <&EncodedSignature<MlDsa65>>::try_from(&sig[..]) else {
        return false;
    };
    let Some(signature) = Signature::<MlDsa65>::decode(enc_sig) else {
        return false;
    };
    VerifyingKey::<MlDsa65>::decode(enc_pk).verify_with_context(msg, &[], &signature)
}

#[cfg(feature = "verified-boot")]
fn boot_policy() -> verify::Policy {
    verify::Policy {
        require_signed: true,
        require_pq: cfg!(feature = "verified-boot-pq"),
    }
}

#[cfg(feature = "verified-boot")]
fn boot_anchors() -> verify::TrustAnchors<'static> {
    // The Ed25519 key is decoded from hex into a static so the anchors
    // struct can borrow it for the whole verification.
    static mut ED: [u8; 32] = [0u8; 32];
    // SAFETY: single core, called before any concurrency exists; the
    // write happens once per call and the borrow is only read afterwards.
    unsafe {
        ED = boot_pubkey();
        verify::TrustAnchors {
            ed25519: &*core::ptr::addr_of!(ED),
            mldsa65: boot_mldsa65_pubkey(),
        }
    }
}

#[cfg(feature = "verified-boot")]
fn boot_verify_error_str(e: verify::BootImageError) -> &'static str {
    match e {
        verify::BootImageError::BadHeader => "bad header",
        verify::BootImageError::UnsupportedHeader => "unsupported header version",
        verify::BootImageError::UnsignedNotAllowed => "unsigned image (verified-boot build)",
        verify::BootImageError::HashMismatch => "image hash mismatch",
        verify::BootImageError::SignatureMismatch => "signature mismatch",
        verify::BootImageError::ClassicalHeaderRefused => {
            "classical v2 header refused (verified-boot-pq build)"
        }
        verify::BootImageError::PqKeyNotPinned => {
            "v3 hybrid header but no ML-DSA-65 key pinned in this build"
        }
    }
}

#[cfg(feature = "verified-boot")]
fn boot_verify_ok_str(h: &verify::BootImageHeader) -> &'static str {
    if h.header_version == verify::HDR_VERSION_HYBRID {
        "OK (hybrid ed25519+ml-dsa-65)\n"
    } else {
        "OK (ed25519)\n"
    }
}

mod uart {
    const UART2: usize = 0xFEB5_0000;
    const THR: usize = 0x00; // == DLL when LCR.DLAB=1
    const LCR: usize = 0x0C;
    const LSR: usize = 0x14; // bit5 = THRE (TX FIFO not full)
    const MCR: usize = 0x10;
    const FCR: usize = 0x08;
    const IER: usize = 0x04;
    const SRR: usize = 0x88; // software reset

    // DLL divisor for the 24 MHz UART reference clock: 1 -> 1_500_000 baud,
    // matching the rkbin DDR blob's console + the host monitor (IOSSIOSPEED 1.5M),
    // so our banner is readable right after the DDR blob's "out". (13 -> 115200.)
    const BAUD_DIVISOR: u32 = 1;

    #[inline]
    unsafe fn wr(off: usize, v: u32) {
        ((UART2 + off) as *mut u32).write_volatile(v);
    }
    #[inline]
    unsafe fn rd(off: usize) -> u32 {
        ((UART2 + off) as *const u32).read_volatile()
    }

    /// Configure UART2 for 8N1 @ 115200 baud (24 MHz clock, divisor = 13).
    pub fn init() {
        unsafe {
            wr(SRR, 0b111); // reset UART + RX/TX FIFO
            wr(IER, 1);
            wr(MCR, 3); // DTR | RTS
            wr(FCR, 7); // FIFO enable + clear RX/TX
            wr(LCR, 0x83); // 8N1 + DLAB=1
            wr(THR, BAUD_DIVISOR); // DLL low byte; 13 -> 24e6/(16*13) ~= 115200 baud
            wr(IER, 0); // DLH high byte (offset 0x04 with DLAB=1) = 0
            wr(LCR, 0x03); // 8N1, DLAB=0
        }
    }

    pub fn putc(c: u8) {
        unsafe {
            while rd(LSR) & (1 << 5) == 0 {} // wait for THRE
            wr(THR, c as u32);
        }
    }

    pub fn puts(s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                putc(b'\r');
            }
            putc(b);
        }
    }

    /// Print a u32 in decimal (no leading zeros; "0" for zero).
    pub fn put_dec(mut v: u32) {
        if v == 0 {
            putc(b'0');
            return;
        }
        let mut buf = [0u8; 10]; // u32 max = 4294967295 (10 digits)
        let mut i = 0;
        while v > 0 {
            buf[i] = b'0' + (v % 10) as u8;
            v /= 10;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            putc(buf[i]);
        }
    }

    /// Print a u32 as `0x########` (8 hex digits, MSB first).
    pub fn put_hex(v: u32) {
        puts("0x");
        for i in (0..8).rev() {
            let nib = ((v >> (i * 4)) & 0xF) as u8;
            putc(if nib < 10 {
                b'0' + nib
            } else {
                b'a' + nib - 10
            });
        }
    }

    /// Two hex digits, no prefix (digest dumps).
    #[allow(dead_code)]
    pub fn put_hex8(b: u8) {
        for nib in [b >> 4, b & 0xF] {
            putc(if nib < 10 {
                b'0' + nib
            } else {
                b'a' + nib - 10
            });
        }
    }
}

/// Fail-closed stop for the first stage (FAULT 2026-09-29, review
/// platform-boot-time-power-06 / APPX storage-fs-ota-v01).  With
/// `hw-watchdog` the armed DW-WDT turns every HALT into a reset within
/// ~89 s, so the BCB tries counter advances and the other slot gets its
/// turn; without it the board parks as before.
fn halt() -> ! {
    uart::puts("\nHALT");
    #[cfg(feature = "hw-watchdog")]
    uart::puts(" (hardware watchdog armed: the board resets within ~90 s)");
    uart::puts("\n");
    loop {
        unsafe { core::arch::asm!("wfe") }
    }
}

/// PQC-4b (2026-10-11): read an image header whose length depends on its
/// version byte — sector 0 first, then (v3 only) the remaining 7 sectors.
/// Returns `(header_bytes, header_sectors)`.  Unknown versions halt here,
/// before any further read: the image offset would be a guess.
#[cfg(feature = "boot-kernel")]
unsafe fn read_image_header(
    sd: &mut sdmmc::Sdmmc,
    hdr_lba: u64,
    hdr: &mut [u8; verify::HDR_BYTES_V3],
    what: &str,
) -> (usize, u64) {
    let mut sector = [0u8; 512];
    if let Err(e) = sd.read_block(hdr_lba, &mut sector) {
        uart::puts("sdmmc: ");
        uart::puts(what);
        uart::puts(" header read ERR: ");
        uart::puts(e);
        halt();
    }
    hdr[..512].copy_from_slice(&sector);
    let hdr_len = match verify::header_len_for_version(sector[8]) {
        Some(n) => n,
        None => {
            uart::puts("sdmmc: unsupported ");
            uart::puts(what);
            uart::puts(" header version ");
            uart::put_hex(sector[8] as u32);
            halt();
        }
    };
    let hdr_sectors = (hdr_len / 512) as u64;
    let mut s = 1u64;
    while s < hdr_sectors {
        if let Err(e) = sd.read_block(hdr_lba + s, &mut sector) {
            uart::puts("sdmmc: ");
            uart::puts(what);
            uart::puts(" header sector read ERR: ");
            uart::puts(e);
            halt();
        }
        let at = (s as usize) * 512;
        hdr[at..at + 512].copy_from_slice(&sector);
        s += 1;
    }
    (hdr_len, hdr_sectors)
}

/// Volatile 32-bit MMIO read. Caller ensures `addr` is a readable register
/// (an always-on PMU/CRU register here — reading an unpowered domain hangs).
#[inline]
unsafe fn rd32(addr: usize) -> u32 {
    (addr as *const u32).read_volatile()
}

/// Volatile 32-bit MMIO write.
#[inline]
unsafe fn wr32(addr: usize, val: u32) {
    (addr as *mut u32).write_volatile(val);
}

/// Grant the NON-SECURE world (the kernel) full access to the DDR/SRAM firewall,
/// at secure EL3, BEFORE we ERET with SCR_EL3.NS=1.
///
/// With no ATF, the RK3588 firewall sits at its POR default and NOTHING runs
/// TF-A's `secure_region_init`; this grant is the defensive equivalent so
/// non-secure bus masters (NPU DMA included) are never blocked by secure
/// defaults. The firewall control registers ARE secure-only (proven on-board
/// 2026-07-03: an NS access to `0xFE0300F0` faults `sync_external`), so this
/// MUST happen here at EL3 — the kernel physically cannot do it.
///
/// CORRECTION (2026-07-04): an earlier session claimed the NPU VERSION register
/// reading `0x46495245` ("FIRE") was a firewall poison proving the NPU was
/// gated. That value is in fact the GENUINE rk3588 NPU version ID — independent
/// bring-ups read the same on working hardware (starry-mix-rk3588/rknpu-driver
/// `RK3588_NPU_VERSION`, drivercraft/rk3588-clk on-board log). The int8-selftest
/// zero-output failure was a kernel-driver completion-semantics bug
/// (src/drivers/rknpu), not this firewall. The grant stays because it is
/// correct hygiene for a no-ATF (or ATF-less-region) boot, not as an NPU fix.
///
/// Mirrors TF-A rk3588 `secure_region_init` but PERMISSIVE: every region → NS,
/// every master granted. Safe on this single-owner bare-metal appliance (no
/// secure payload to protect). Regs: FIREWALL_DDR@0xFE030000 / SYSMEM@0xFE038000,
/// CON=0xF0 (region-secure bits), MST(i)=0x40+i*4 (0 = master may reach all
/// regions) — from TF-A rk3588_def.h + drivers/secure/secure.{c,h}.
unsafe fn open_firewall_for_ns() {
    const FW_DDR: usize = 0xFE03_0000;
    const FW_SYS: usize = 0xFE03_8000;
    const CON: usize = 0xF0;
    const MST: usize = 0x40;
    let ddr_con = rd32(FW_DDR + CON);
    wr32(FW_DDR + CON, ddr_con & !0xfffe); // all DDR regions → non-secure
    for i in 0..42 {
        wr32(FW_DDR + MST + i * 4, 0); // every DDR master granted
    }
    let sys_con = rd32(FW_SYS + CON);
    wr32(FW_SYS + CON, sys_con & !0xfe); // all SRAM regions → non-secure
    for i in 0..43 {
        wr32(FW_SYS + MST + i * 4, 0); // every SRAM master granted
    }
    uart::puts("first-stage: firewall opened for NS (ddr_con=0x");
    uart::put_hex(ddr_con);
    uart::puts(" sys_con=0x");
    uart::put_hex(sys_con);
    uart::puts(")\n");
}

/// Decode the LIVE GPLL rate.  Without BL31 the BootROM/DDR-blob value
/// rules (measured 297 MHz on the Orange Pi 5B, not TF-A's 1188 MHz).
/// Registers per Linux clk-rk3588.c (`RK3588_PLL_CON(112)` = CRU+0x1C0,
/// MODE_CON0 = 0x280, GPLL mode field bits [3:2]); formula per clk-pll.c
/// `rockchip_rk3588_pll_get_params`/`_recalc_rate`:
///   m = CON0[9:0]; p = CON1[5:0]; s = CON1[8:6]; k = CON2[15:0]
///   rate = 24 MHz * (m + k/65535) / p >> s
/// CON1 bit 13 = PWRDOWN; mode 0 = slow (24 MHz), 1 = normal.
unsafe fn gpll_rate_hz() -> u64 {
    const CRU_BASE: usize = 0xFD7C_0000;
    let mode = (rd32(CRU_BASE + 0x280) >> 2) & 0x3;
    let con0 = rd32(CRU_BASE + 112 * 4);
    let con1 = rd32(CRU_BASE + 113 * 4);
    let con2 = rd32(CRU_BASE + 114 * 4);
    if mode != 1 || con1 & (1 << 13) != 0 {
        return 24_000_000;
    }
    let m = (con0 & 0x3ff) as u64;
    let p = (con1 & 0x3f) as u64;
    let s = (con1 >> 6) & 0x7;
    let k = (con2 & 0xffff) as u64;
    if p == 0 {
        return 0;
    }
    let mut rate = 24_000_000 * m / p;
    if k != 0 {
        rate += 24_000_000 * k / (p * 65_535);
    }
    // Fixed /2 on the GPLL output that `m/p/s` does not capture.  Measured on
    // the Orange Pi 5B (2026-08-23) with PLL_CON(112/113/114) = 0xC6/0x82/0,
    // i.e. m=198, p=2, s=2, k=0 (integer mode): `24 MHz * 198 / 2 = 2376`,
    // `>> 2 = 594` — yet the bus measured 297 MHz.  Confirmed by acting on it:
    // the correction takes cclk_sd from 74.25 to 148.5 MHz, microSD reads from
    // 35.6 to 69.7 MB/s, and — the tell that cannot be faked by a software
    // divider — collapses the CMD19 tuning window from 360 deg (eye never
    // closes, i.e. clock far below the rate needing tuning) to 320 deg with a
    // real tuned phase of 150 deg.
    //
    // Uncorrected, `program_cclk_sd` picks div 4 where it should pick 2 and the
    // card runs at half its rated clock.  NOTE: this assumes silicon where the
    // decode over-reports; on a part whose GPLL truly is `24*m/p >> s`, this
    // under-reports 2x and `program_cclk_sd` would OVER-clock cclk_sd by 2x.
    // The SD stack's CMD19 tuning + clock-downshift ladder is the runtime net
    // for that; `dwmmc info` prints gpll_con so it is one command to check.
    rate >> (s + 1)
}

/// Program cclk_sd = GPLL / ceil(gpll / max_hz) in the secure CRU
/// (CLKSEL_CON3 @ 0xFD7D030C: mux [13:12] 0 = GPLL, 6-bit divider [11:6],
/// HIWORD-masked — TF-A rk3588_clk.c `clk_scmi_cclk_sdmmc_set_rate`).
/// Legal here because the first-stage runs at secure EL3; the kernel
/// (NS-EL2) takes a sync external abort on ANY SCRU access, so it mirrors
/// this policy from the NS-readable GPLL instead (blk_dwmmc
/// `cclk_policy_hz` — keep the two in lockstep).  Returns the rate.
unsafe fn program_cclk_sd(max_hz: u64) -> u64 {
    const SCRU_CLKSEL_CON3: usize = 0xFD7D_0000 + 0x300 + 3 * 4;
    const DIV_SHIFT: u32 = 6;
    const DIV_MASK: u32 = 0x3F;
    let mask: u32 = (0x3 << 12) | (DIV_MASK << DIV_SHIFT);

    // Write, then VERIFY against the register readback and a FRESH GPLL read,
    // and correct.  The divider field is absolute (rate = GPLL / (field+1)),
    // so a GPLL that differs between the rate computation and the moment the
    // clock is used lands at the wrong rate with nothing to catch it — the
    // old fire-and-forget write did exactly that for months.  Board-measured
    // 2026-08-23: cclk_sd sat at 74.25 MHz, half the intended 148.5, capping
    // microSD reads at 35.7 MB/s while every software mirror reported 148.5
    // (`cclk_policy_hz` computes GPLL/ceil(GPLL/150MHz), which returns 148.5
    // for GPLL = 297, 594, 1188 AND 2376 — it cannot detect a 2x-off GPLL).
    let mut gpll = 0u64;
    let mut div = 1u64;
    let mut actual = 0u64;
    let mut settled = false;
    for _ in 0..3 {
        gpll = gpll_rate_hz();
        div = if gpll == 0 || gpll > 2_000_000_000 {
            24
        } else {
            (gpll + max_hz - 1) / max_hz
        }
        .clamp(1, 64);
        wr32(
            SCRU_CLKSEL_CON3,
            (mask << 16) | (((div - 1) as u32) << DIV_SHIFT), // mux 0 = GPLL
        );

        // Re-derive the rate the hardware will actually produce: the field it
        // now holds, against GPLL as it reads NOW.
        let field = ((rd32(SCRU_CLKSEL_CON3) >> DIV_SHIFT) & DIV_MASK) as u64;
        gpll = gpll_rate_hz();
        div = field + 1;
        actual = gpll / div;
        // Converged when we are at or just under the ceiling.  `div == 1`
        // means GPLL itself is already below `max_hz` (PLL in slow mode, 24
        // MHz) — correct, not an undershoot.
        if actual <= max_hz && (actual * 2 > max_hz || div == 1) {
            settled = true;
            break;
        }
    }

    uart::puts("cclk_sd: gpll=");
    uart::put_dec((gpll / 1_000_000) as u32);
    uart::puts(" MHz div=");
    uart::put_dec(div as u32);
    uart::puts(" -> ");
    uart::put_dec((actual / 1000) as u32);
    uart::puts(" kHz (SCRU CLKSEL_CON3=");
    uart::put_hex(rd32(SCRU_CLKSEL_CON3));
    uart::puts(")");
    if !settled {
        // Unstable GPLL across three write/verify rounds: whatever moves it
        // does so after this runs, so the rate below is what the card gets.
        uart::puts(" *** MISMATCH: target <=");
        uart::put_dec((max_hz / 1_000_000) as u32);
        uart::puts(" MHz, GPLL unstable ***");
    }
    uart::puts("\n");
    actual
}

/// Read the architectural virtual counter. `_start` programs CNTFRQ_EL0 = 24 MHz
/// (the RK3588 system-counter rate), so `cntvct() / 24_000` is elapsed ms. Used
/// to measure SD load throughput.
#[inline]
fn cntvct() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) v, options(nomem, nostack));
    }
    v
}

/// Drive the Orange Pi 5B board HDMI0 enable GPIO (GPIO4_B6, active high).
///
/// ROOT CAUSE of all-zeros EDID + HPD-low: the **vendor BSP** device tree declares
/// `&hdmi0 { enable-gpios = <&gpio4 RK_PB6 GPIO_ACTIVE_HIGH> }`, and the vendor
/// dw-hdmi-qp driver drives it HIGH for TMDS mode. **Mainline omits it entirely**
/// (it treats the HDMI connector +5V as always-on), so a mainline-derived bring-up
/// never asserts it. With this gate deasserted the connector's +5V / level-shifter
/// is off, which means simultaneously:
///   * the sink's EDID EEPROM is unpowered  -> DDC reads all 0x00 (op "completes"),
///   * the HPD pull-up is dead              -> GRF HPD level (bit16) reads 0.
/// Driving it high powers the connector so HPD asserts and DDC/EDID works. This one
/// missing write explains BOTH observed symptoms.
///
/// GPIO4 base 0xFEC50000; B6 = bank bit 14 (group B=1 *8 + 6), in the low 16-bit
/// half. RK3588 GPIO v2 registers are hiword-masked (mask in [31:16], data [15:0]).
///
/// We force the pin's function MUX to GPIO (func0) first. The mux-select register
/// is computed from the mainline pinctrl-rockchip `rk3588_set_mux` formula
/// (BUS_IOC 0xFD5F8000 + bank*0x20 + (pin/4)*4 => 0xFD5F808C, field bits[11:8]),
/// and the write is hiword-masked to B6's nibble ONLY, so neighbouring pins — and
/// the UART console, which is GPIO0-based and lives in a different IOC — are never
/// touched. (Unclaimed RK3588 pins already default to GPIO func0, so this is
/// belt-and-suspenders, but it removes the "is the pad even muxed to GPIO?" doubt.)
unsafe fn board_hdmi0_enable() {
    const GPIO4_BASE: usize = 0xFEC5_0000;
    const SWPORT_DR_L: usize = 0x0000; // data,      pins 0..15
    const SWPORT_DDR_L: usize = 0x0008; // direction, pins 0..15
    const EXT_PORT: usize = 0x0070; // actual pad level
    const BIT14: u32 = 1 << 14; // GPIO4_B6
    const BUS_IOC_GPIO4B_H: usize = 0xFD5F_808C; // GPIO4B func-mux sel (B4..B7)
    const MUX_B6: u32 = 0xF << 8; // GPIO4_B6 mux field = bits[11:8]

    uart::puts("board: HDMI0 enable GPIO4_B6 (vendor enable-gpios) ...\n");
    uart::puts("  BUS_IOC GPIO4B mux @FD5F808C (before) = ");
    uart::put_hex(rd32(BUS_IOC_GPIO4B_H));
    uart::putc(b'\n');
    // 1. Force GPIO4_B6 mux -> GPIO func0 (clear bits[11:8], hiword write-mask).
    wr32(BUS_IOC_GPIO4B_H, MUX_B6 << 16);
    // 2. Direction = output, then 3. data = high (both hiword-masked).
    wr32(GPIO4_BASE + SWPORT_DDR_L, (BIT14 << 16) | BIT14);
    wr32(GPIO4_BASE + SWPORT_DR_L, (BIT14 << 16) | BIT14);
    uart::puts("  BUS_IOC GPIO4B mux @FD5F808C (after)  = ");
    uart::put_hex(rd32(BUS_IOC_GPIO4B_H));
    uart::puts("  (bits[11:8] now 0 = GPIO)\n");
    uart::puts("  GPIO4 EXT_PORT @FEC50070 = ");
    uart::put_hex(rd32(GPIO4_BASE + EXT_PORT));
    uart::puts("  (bit14 should now read 1 = pad driven high)\n");
}

// ============================================================================
// PART A: SGRF (Secure General Register Files) initialisation
//
// Ported verbatim from petabyt_sgrf.c (ATF-derived magic values).
// Transcription order and all hex literals preserved exactly.
// Leading-zero 9-digit C hex literals normalised to clean Rust u32:
//   0x0efbe6020 -> 0xEFBE_6020
//   0x0ffffffff -> 0xFFFF_FFFF
//   0x0f00020   -> 0x00F0_0020
//   0x0ffdf     -> 0x0000_FFDF
//   0x0c000c00  -> 0x0C00_0C00
//   0x0ffffffff -> 0xFFFF_FFFF  (fd58a004)
//   0x0f00020   -> 0x00F0_0020  (fd5f0000)
// ============================================================================
mod sgrf {
    use super::rd32;

    #[inline]
    unsafe fn w(addr: usize, v: u32) {
        (addr as *mut u32).write_volatile(v);
    }

    /// `unknown_setup()` — setup done by bootrom for emmc boot (from petabyt_sgrf.c).
    unsafe fn unknown_setup() {
        w(0xfd5f_8040, 0xffff_0000);
        w(0xfd5f_8058, 0xffff_0000);
        w(0xfd5f_805c, 0xffff_0000);
        w(0xfe03_80a8, rd32(0xfe03_80a8) | 0xffff_0000);
        w(0xfe03_00a8, rd32(0xfe03_00a8) | 0xffff_0000);
    }

    /// `rk3588_sgrf_init()` — ATF-derived SGRF initialisation (from petabyt_sgrf.c).
    /// Every write32/read32 transcribed in the exact same order as the C source.
    pub unsafe fn init() {
        w(0xfe03_00f0, rd32(0xfe03_00f0) & 0xffff_0001);
        w(0xfe01_00f0, rd32(0xfe01_00f0) & 0xffff_0001);
        w(0xfe01_00f4, rd32(0xfe01_00f4) & 0xffff_0001);
        w(0xfe01_00f8, rd32(0xfe01_00f8) & 0xffff_0001);
        w(0xfe01_00fc, rd32(0xfe01_00fc) & 0xffff_0001);
        w(0xfe03_80f0, rd32(0xfe03_80f0) & 0xffff_0001);

        w(0xfe03_0044, 0x0000_ffff);
        w(0xfe03_0078, 0x0000_0000);
        w(0xfe03_00d0, 0xffff_0000);

        w(0xfe03_0040 + (0x1 * 4), 0xffff_ffff);
        w(0xfe03_0040 + (0xe * 4), 0xffff_ffff);
        w(0xfe03_0040 + (0x24 * 4), 0xffff_ffff);

        w(0xfe03_808c, 0x0000_00ff);
        w(0xfe03_80d8, 0x0000_00ff);
        w(0xfe03_80e4, 0x0000_0000);

        w(0xfe03_8040 + (0x1 * 4), 0x00ff_00ff);
        w(0xfe03_8040 + (0x26 * 4), 0x00ff_00ff);
        w(0xfe03_8040 + (0x29 * 4), 0x00ff_00ff);

        w(0xfe01_0040, 0xffff_ffff);
        w(0xfe01_0044, 0x0000_0000);

        // dsb sy; isb — ensure all prior SGRF writes are visible before we continue
        core::arch::asm!("dsb sy", "isb", options(nostack, nomem, preserves_flags));

        w(0xfe01_0000, 0x0000_0000);

        // DSU secure region
        w(0xfe01_00f0, rd32(0xfe01_00f0) | 1);
        w(0xfe01_00f4, rd32(0xfe01_00f4) | 1);
        w(0xfe01_00f8, rd32(0xfe01_00f8) | 1);
        w(0xfe01_00fc, rd32(0xfe01_00fc) | 1);
        // DDR secure region
        w(0xfe03_0000, 0x0000_0000);
        w(0xfe03_00f0, rd32(0xfe03_00f0) | 1);
        w(0xfe03_8000, 0x0000_0000);
        w(0xfe03_801c, 0x00ff_00f0);
        w(0xfe03_80f0, rd32(0xfe03_80f0) | 0x81);
        // Mark SRAM secure
        w(0xfd58_6038, 0x001f_0011);
        w(0xfd58_603c, 0xffff_ffff);
        // Mark MMIO as secure
        w(0xfd58_6040, 0x03ff_03ff);
        w(0xfd58_6250, 0xffff_2000);
        w(0xfd58_6254, 0xffff_0060);
        w(0xfd58_62a0, 0xffff_0fbf);
        w(0xfd58_62a4, 0xffff_03ff);

        // Loop: i = 0..43, skip i == 4 || i == 5 || i == 24 || i == 25
        let mut i: usize = 0;
        while i < 43 {
            if i != 4 && i != 5 && i != 24 && i != 25 {
                w(0xfd58_6240 + 4 * i, 0xffff_0000);
            }
            i += 1;
        }

        // C source literals with leading zero (cosmetic), normalised:
        //   0x180010   -> 0x0018_0010
        //   0x0efbe6020-> 0xEFBE_6020  (was 9 hex digits: u32 value)
        //   0x1f900c0  -> 0x01F9_00C0
        //   0x180018   -> 0x0018_0018
        //   0x11111111 -> 0x1111_1111
        //   0x110011   -> 0x0011_0011
        w(0xfd58_2000, 0x0018_0010);
        w(0xfd58_2004, 0xEFBE_6020); // C: 0x0efbe6020 (leading 0, u32 = 0xEFBE6020)
        w(0xfd58_2008, 0x01F9_00C0);
        w(0xfd58_6034, 0x0018_0018);
        w(0xfd58_6044, 0x1111_1111);
        w(0xfd58_6048, 0x1111_1111);
        w(0xfd58_604c, 0x0011_0011);

        // Configs copied from ATF
        //   0x0ffdf     -> 0x0000_FFDF
        //   0x0c000c00  -> 0x0C00_0C00
        //   0x0ffffffff -> 0xFFFF_FFFF
        //   0x30003000  -> 0x3000_3000
        //   0x200020    -> 0x0020_0020
        //   0x0f00020   -> 0x00F0_0020
        w(0xfd7c_0c10, 0x0000_FFDF);
        w(0xfd58_6008, 0x0C00_0C00);
        w(0xfd58_a004, 0xFFFF_FFFF);
        w(0xfd58_2000, 0x0007_0007);
        w(0xfd58_a01c, 0x3000_3000);
        w(0xfd58_2038, 0x0020_0020);
        w(0xfd5f_0000, 0x00F0_0020);

        unknown_setup();
    }
}

// ============================================================================
// PART B: PMU power-domain bring-up
//
// Ported from petabyt_pmu.c.  Only the four domains needed for VOP/HDMI
// are powered up: PD_PHP, PD_SECURE, PD_VOP, PD_VO1.
// Register addresses are base + fixed offsets; written as absolute literals
// to make the mapping trivial to audit.
//
// HIWORD-write semantics (Rockchip convention):
//   clear bit n : write (1 << (n + 16))
//   set   bit n : write (1 << (n + 16)) | (1 << n)
// ============================================================================
mod pmu {
    use super::rd32;

    // PMU base (PMU2 on RK3588)
    const BASE: usize = 0xFD8D_8000;

    // Absolute register addresses (base + offset from TRM / petabyt_pmu.c offsets)
    const PWR_GATE_CON1: usize = BASE + 0x144; // pwr_gate_con[1]
    const PWR_GATE_SFTCON1: usize = BASE + 0x150; // pwr_gate_sftcon[1]
    const PWR_GATE_STS0: usize = BASE + 0x180; // pwr_gate_sts[0]
    const MEM_PWR_GATE_SFTCON1: usize = BASE + 0x1a4; // mem_pwr_gate_sftcon[1]
    const PWR_MEM_STS0: usize = BASE + 0x1f8; // pwr_mem_sts[0]
    const BISR_CON1: usize = BASE + 0x204; // bisr_con[1]
    const BISR_CON2: usize = BASE + 0x208; // bisr_con[2]
    const BISR_CON3: usize = BASE + 0x20c; // bisr_con[3]
    const BIU_AUTO_CON0: usize = BASE + 0x128; // biu_auto_con[0]
    const BIU_AUTO_CON1: usize = BASE + 0x12c; // biu_auto_con[1]

    #[inline]
    unsafe fn w(addr: usize, v: u32) {
        (addr as *mut u32).write_volatile(v);
    }

    /// HIWORD-write: clear bit `n` in register at `addr`.
    #[inline]
    unsafe fn hw_clr(addr: usize, n: u32) {
        w(addr, 1u32 << (n + 16));
    }

    /// HIWORD-write: set bit `n` in register at `addr`.
    #[inline]
    unsafe fn hw_set(addr: usize, n: u32) {
        w(addr, (1u32 << (n + 16)) | (1u32 << n));
    }

    // Per-domain configuration.
    struct PdCfg {
        gate_bit: u32,            // used in pwr_gate_con[1] and pwr_gate_sftcon[1]
        sts_bit: u32,             // bit in pwr_gate_sts[0]
        mem_bit: Option<u32>,     // bit in mem_pwr_gate_sftcon[1], if present
        mem_sts_bit: Option<u32>, // bit in pwr_mem_sts[0], if present
    }

    const PD_PHP: PdCfg = PdCfg {
        gate_bit: 5,
        sts_bit: 21,
        mem_bit: Some(5),
        mem_sts_bit: Some(29),
    };
    const PD_SECURE: PdCfg = PdCfg {
        gate_bit: 12,
        sts_bit: 28,
        mem_bit: None,
        mem_sts_bit: None,
    };
    const PD_VOP: PdCfg = PdCfg {
        gate_bit: 1,
        sts_bit: 17,
        mem_bit: Some(1),
        mem_sts_bit: Some(25),
    };
    const PD_VO1: PdCfg = PdCfg {
        gate_bit: 3,
        sts_bit: 19,
        mem_bit: Some(3),
        mem_sts_bit: Some(27),
    };

    /// Power up SRAM for `pd` after the power domain gate has opened.
    /// Returns `false` on timeout.
    unsafe fn power_up_memory(mem_bit: u32, mem_sts_bit: u32) -> bool {
        // Set mem gate bit (enable power to SRAM)
        hw_set(MEM_PWR_GATE_SFTCON1, mem_bit);
        // ~1 ms busy-wait (bare-metal; no timer yet, so count iterations)
        let mut delay: u32 = 500_000;
        while delay > 0 {
            core::hint::spin_loop();
            delay -= 1;
        }
        // Clear mem gate bit (let SRAM latch on)
        hw_clr(MEM_PWR_GATE_SFTCON1, mem_bit);
        // Wait until pwr_mem_sts[0] bit clears (mem is up)
        let mut timeout: u32 = 1_000_000;
        while timeout > 0 {
            if rd32(PWR_MEM_STS0) & (1 << mem_sts_bit) == 0 {
                return true;
            }
            core::hint::spin_loop();
            timeout -= 1;
        }
        false // timed out
    }

    /// Power up a single power domain.  Returns `false` on timeout.
    unsafe fn power_up(pd: &PdCfg) -> bool {
        // Step 1: already on?
        if rd32(PWR_GATE_STS0) & (1 << pd.sts_bit) == 0 {
            return true; // already powered
        }

        // Step 2: clear gate bit in pwr_gate_con[1] (disable hardware power-down)
        hw_clr(PWR_GATE_CON1, pd.gate_bit);

        // Step 3: clear gate bit in pwr_gate_sftcon[1] (disable software power-down)
        hw_clr(PWR_GATE_SFTCON1, pd.gate_bit);

        // Step 4: spin until power gate status clears
        let mut timeout: u32 = 1_000_000;
        while timeout > 0 {
            if rd32(PWR_GATE_STS0) & (1 << pd.sts_bit) == 0 {
                break;
            }
            core::hint::spin_loop();
            timeout -= 1;
        }
        if timeout == 0 {
            return false; // gate-up timed out
        }

        // Step 5: power up SRAM if this domain has memory
        if let (Some(mb), Some(msb)) = (pd.mem_bit, pd.mem_sts_bit) {
            if !power_up_memory(mb, msb) {
                return false;
            }
        }

        true
    }

    /// Power up all VOP-related domains: PD_PHP, PD_SECURE, PD_VOP, PD_VO1.
    /// Returns a bitmask of domains that timed out (0 = all good).
    /// Bit 0 = PD_PHP, 1 = PD_SECURE, 2 = PD_VOP, 3 = PD_VO1.
    pub unsafe fn power_up_vop_domains() -> u8 {
        // Global init: enable memory repair by hardware and automatic clock gating.
        // These are FULL (non-HIWORD) writes — petabyt_pmu.c uses direct struct assignments.
        w(BISR_CON1, 0xFFFF_FFFF);
        w(BISR_CON2, 0xFFFF_FFFF);
        w(BISR_CON3, 0xFFFF_FFFF);
        w(BIU_AUTO_CON0, 0xFFFF_FFFF);
        w(BIU_AUTO_CON1, 0xFFFF_FFFF);

        let mut failed: u8 = 0;

        if !power_up(&PD_PHP) {
            failed |= 1 << 0;
        }
        if !power_up(&PD_SECURE) {
            failed |= 1 << 1;
        }
        if !power_up(&PD_VOP) {
            failed |= 1 << 2;
        }
        if !power_up(&PD_VO1) {
            failed |= 1 << 3;
        }

        failed
    }
}

// ============================================================================
// BL31 ELF loader — bl31-boot feature only (hardware-gated, Task 4 rework).
//
// BL31 is NOT embedded in the skeleton (embedding a 308 KB blob would overlap
// BL31's own 0x40000 load region, since the skeleton links @0x0).  Instead the
// SD packer (tools/rk3588_make_sdimage.py) writes bl31.elf at 4 MiB (LBA 8192)
// and the skeleton DWMMC-loads it into a high scratch at 0x0400_0000 (64 MiB),
// well clear of all segments:
//   skeleton:  0x0000_0000 .. 0x0000_8000   (~31 KB)
//   BL31 load: 0x0004_0000 .. 0x0011_0000   (main TF-A segment + pmusram)
//   scratch:   0x0400_0000                   (BL31 ELF read here first)
//   kernel:    0x0048_0000 ..               (~32 MB)
//
// After the scratch load, parse_bl31 copies each PT_LOAD to its paddr, zeros
// BSS, and returns the ELF entry (0x40000 for TF-A BL31).
// ============================================================================

/// Load all BL31 PT_LOAD segments from `elf_image` to their physical addresses,
/// zero BSS, return the entry PA. MMU/caches are OFF so writes go to DRAM/SRAM.
#[cfg(feature = "bl31-boot")]
fn load_bl31(elf_image: &[u8]) -> u64 {
    let img = crate::elf::parse(elf_image).expect("bl31 elf parse");
    for s in img.segments(elf_image) {
        unsafe {
            let end = s
                .file_off
                .checked_add(s.filesz)
                .expect("bl31: segment file range overflow");
            assert!(
                end <= elf_image.len(),
                "bl31: segment out of bounds of SD-loaded image"
            );
            let src = elf_image.as_ptr().add(s.file_off);
            let dst = s.paddr as *mut u8;
            core::ptr::copy_nonoverlapping(src, dst, s.filesz);
            // zero BSS (memsz > filesz)
            if s.memsz > s.filesz {
                core::ptr::write_bytes(dst.add(s.filesz), 0, s.memsz - s.filesz);
            }
        }
    }
    uart::puts("bl31: segments loaded, entry=");
    uart::put_hex((img.entry >> 32) as u32);
    uart::put_hex(img.entry as u32);
    uart::puts("\n");
    img.entry
}

#[no_mangle]
pub extern "C" fn rust_main() -> ! {
    uart::init();
    uart::puts("\nNexusAI bare-metal stub — CurrentEL=");

    let el: u64;
    unsafe { core::arch::asm!("mrs {}, CurrentEL", out(reg) el) }
    let el = ((el >> 2) & 0b11) as u8;
    uart::putc(b'0' + el);

    uart::puts("\nBootROM -> rkbin DDR -> our code. Serial console is alive.\n");

    // Sub-project 2 diagnostic: dump the post-DDR power/clock state BEFORE we change
    // anything. All reads target always-on PMU/CRU registers (we do NOT touch the VOP
    // domain yet), so this cannot hang. It tells us exactly what the DDR blob left set
    // up, so the SGRF/PMU/CRU bring-up can be precise rather than a blind replay.
    uart::puts("\n-- post-DDR power/clock state --\n");
    unsafe {
        uart::puts("PMU pwr_gate_sts0 @FD8D8180 = ");
        uart::put_hex(rd32(0xFD8D_8180));
        uart::puts("  (PD_VOP=bit17, 0=on)\n");
        uart::puts("PMU pwr_mem_sts0  @FD8D81F8 = ");
        uart::put_hex(rd32(0xFD8D_81F8));
        uart::puts("  (VOP mem=bit25, 0=on)\n");
        uart::puts("CRU CLKGATE_CON52 @FD7C08D0 = ");
        uart::put_hex(rd32(0xFD7C_08D0));
        uart::puts("  (VOP aclk/hclk/dclk gates, 1=gated)\n");
        uart::puts("CRU CLKGATE_CON53 @FD7C08D4 = ");
        uart::put_hex(rd32(0xFD7C_08D4));
        uart::puts("  (dclk_vop2 etc., 1=gated)\n");
        uart::puts("CRU SOFTRST_CON52 @FD7C0AD0 = ");
        uart::put_hex(rd32(0xFD7C_0AD0));
        uart::puts("  (VOP resets, 1=asserted)\n");
    }
    uart::puts("-- end state --\n");

    // =========================================================================
    // Sub-project 2: SGRF secure setup + PMU power-up of VOP domains
    // =========================================================================
    uart::puts("\n-- Sub-project 2: SGRF + PMU --\n");

    uart::puts("SGRF init ...");
    unsafe {
        sgrf::init();
    }
    uart::puts(" done\n");

    uart::puts("PMU power VOP/VO1 ...\n");
    let pmu_failed: u8 = unsafe { pmu::power_up_vop_domains() };
    if pmu_failed & (1 << 0) != 0 {
        uart::puts("  WARNING: PD_PHP gate-up timed out\n");
    }
    if pmu_failed & (1 << 1) != 0 {
        uart::puts("  WARNING: PD_SECURE gate-up timed out\n");
    }
    if pmu_failed & (1 << 2) != 0 {
        uart::puts("  WARNING: PD_VOP gate-up timed out\n");
    }
    if pmu_failed & (1 << 3) != 0 {
        uart::puts("  WARNING: PD_VO1 gate-up timed out\n");
    }
    if pmu_failed == 0 {
        uart::puts("  all domains powered\n");
    }

    // Re-dump to confirm
    uart::puts("PMU pwr_gate_sts0 now = ");
    uart::put_hex(unsafe { rd32(0xFD8D_8180) });
    uart::puts("  (PD_VOP bit17 should be 0)\n");
    uart::puts("PMU pwr_mem_sts0  now = ");
    uart::put_hex(unsafe { rd32(0xFD8D_81F8) });
    uart::puts("  (VOP mem bit25 should be 0)\n");

    // EDID-derived display mode — single source of truth for geometry/stride/timing
    // and the PHY/TX pixel clock. Defaults to 1080p60 until the EDID read below
    // succeeds; visible to both the VOP2 section and the later hdptx/TX section.
    let mut mode = edid::DisplayMode {
        pixclk_khz: 148_500,
        hact: 1920,
        htotal: 2200,
        hs_start: 2008,
        hs_end: 2052,
        vact: 1080,
        vtotal: 1125,
        vs_start: 1084,
        vs_end: 1089,
        hsync_pos: true,
        vsync_pos: true,
    };
    let mut caps: Option<edid::HdmiCaps> = None;

    // GUARD: only read VOP block if PD_VOP is confirmed ON; reading a powered-off
    // domain hangs the CPU (AXI timeout with no abort path at EL3).
    let sts = unsafe { rd32(0xFD8D_8180) };
    if sts & (1 << 17) == 0 {
        uart::puts("VOP2 VERSION @FDD90004 = ");
        uart::put_hex(unsafe { rd32(0xFDD9_0004) });
        uart::puts("\n");

        // =================================================================
        // EDID read FIRST — before ANY VOP2/PHY/TX resolution config, in the
        // pristine HDMI state. Configuring the display (overriding the mode) puts
        // the path into a state where DDC returns zeros, so read it up front.
        // Only the minimal DDC bring-up (GRF routing + controller reset) is needed;
        // the I2CM + ref-clock init is inside edid::dump.
        // =================================================================
        uart::puts("\n-- EDID read (FIRST, before any display config) --\n");
        unsafe {
            // Power the HDMI connector BEFORE routing DDC: the sink EEPROM + HPD
            // pull-up are fed from the connector +5V this GPIO gates.
            board_hdmi0_enable();
            hdmi_tx::ddc_setup();
            // Wait for the +5V rail to rise and the sink to assert HPD. Monitors can
            // take 100s of ms after power before HPD goes high; poll up to ~500ms so
            // the log shows whether powering the connector flipped HPD (the proof the
            // root cause was the unpowered connector).
            uart::puts("HPD wait (up to ~500ms) ...\n");
            let mut hpd_high = false;
            let mut tries = 0u32;
            while tries < 500 {
                if rd32(0xFD58_C384) & (1 << 16) != 0 {
                    hpd_high = true;
                    break;
                }
                for _ in 0..300_000 {
                    core::hint::spin_loop();
                } // ~1ms
                tries += 1;
            }
            uart::puts("HPD GRF_SOC_STATUS1 @FD58C384 = ");
            uart::put_hex(rd32(0xFD58_C384));
            uart::puts(if hpd_high {
                " -> HPD HIGH (connector powered, sink present)\n"
            } else {
                " -> HPD still LOW after wait (check GPIO mux / cable / monitor)\n"
            });
            if let Some(m) = edid::dump() {
                mode = m;
            }
            edid::log_mode(&mode);
            caps = edid::hdmi_caps();
            match caps {
                Some(c) => {
                    edid::log_caps(&c);
                    if mode.pixclk_khz > 340_000 && !c.scdc_present {
                        uart::puts(
                            "WARN: mode needs SCDC (>340MHz) but sink reports no SCDC_Present\n",
                        );
                    }
                }
                None => uart::puts("HdmiCaps: block1 NACK (assuming HDMI 1.4)\n"),
            }
            // Diagnostic: raw block-1 head. If this shows the EDID magic (00 ff ff ..)
            // the EEPROM wrapped at 128; if 02 .. it's a valid CEA ext; else garbage.
            edid::dump_block_head(1);

            // ---- Enumerate the sink's resolutions (EDID) + pick one ----------------
            // modes[0] = preferred DTD (native). Append every CEA-861 VIC the sink lists
            // that we have a built-in timing for (4K60/4K30/1080p60/1080p30/720p60). The
            // CEA Video Data Block is parsed despite the stale byte0 (see cea_vics).
            let mut modes = [mode; 8];
            let mut nmodes = 1usize;
            let mut blk1 = [0u8; 128];
            if edid::read_block(1, &mut blk1) {
                let mut vics = [0u8; 32];
                let nv = edid::cea_vics(&blk1, &mut vics);
                let mut vi = 0usize;
                while vi < nv {
                    if let Some(vm) = edid::mode_for_vic(vics[vi]) {
                        let mut dup = false;
                        let mut j = 0usize;
                        while j < nmodes {
                            if modes[j].hact == vm.hact
                                && modes[j].vact == vm.vact
                                && modes[j].pixclk_khz == vm.pixclk_khz
                            {
                                dup = true;
                            }
                            j += 1;
                        }
                        if !dup && nmodes < modes.len() {
                            modes[nmodes] = vm;
                            nmodes += 1;
                        }
                    }
                    vi += 1;
                }
            }
            uart::puts("Supported modes (MODE_SEL picks one):\n");
            let mut mi = 0usize;
            while mi < nmodes {
                let div = (modes[mi].htotal as u64) * (modes[mi].vtotal as u64);
                let hz = if div != 0 {
                    (((modes[mi].pixclk_khz as u64) * 1000 + div / 2) / div) as u32
                } else {
                    0
                };
                uart::puts("  [");
                edid::put_dec(mi as u32);
                uart::puts("] ");
                edid::put_dec(modes[mi].hact);
                uart::putc(b'x');
                edid::put_dec(modes[mi].vact);
                uart::putc(b'@');
                edid::put_dec(hz);
                uart::puts("Hz\n");
                mi += 1;
            }
            // Output resolution selector. (0,0) = EDID-preferred native (default, the
            // unchanged hardware-verified 4K60 path). To drive another listed resolution,
            // set SEL_W/SEL_H to its width/height (see the log above) + reflash —
            // e.g. (1920, 1080) for 1080p60, (1280, 720) for 720p60.
            const SEL_W: u32 = 0; // 0 = EDID-preferred native (4K60). Set to a listed W/H
            const SEL_H: u32 = 0; // (e.g. 1920/1080) + reflash to drive that resolution.
            let mut sel = 0usize;
            if SEL_W != 0 {
                let mut j = 0usize;
                while j < nmodes {
                    if modes[j].hact == SEL_W && modes[j].vact == SEL_H {
                        sel = j;
                    }
                    j += 1;
                }
            }
            mode = modes[sel];
            uart::puts("=> driving mode index ");
            edid::put_dec(sel as u32);
            uart::putc(b'\n');
        }

        // =================================================================
        // Sub-project 3a: VOP2 compositor + Esmart2 window + framebuffer
        // NO HDMI PHY/signal yet — register read-back only to verify config.
        // =================================================================
        uart::puts("\n-- Sub-project 3a: VOP2 + window --\n");

        const FB: usize = 0x2000_0000;
        paint_bars(FB, mode.hact, mode.vact);

        // Diagnostic: CPU read-back of the framebuffer. If these are the bar colors
        // (FB[0]=0xFFFFFFFF white) but the screen is black, the FB is painted and the
        // VOP DMA can't read it (SGRF firewall / AXI-id). If these are 0, paint failed.
        unsafe {
            let mid = FB + ((mode.vact / 2 * mode.hact + mode.hact / 2) * 4) as usize;
            uart::puts("FB readback: [0]=");
            uart::put_hex(rd32(FB));
            uart::puts(" [1]=");
            uart::put_hex(rd32(FB + 4));
            uart::puts(" [mid]=");
            uart::put_hex(rd32(mid));
            uart::puts("  (expect bar colors, e.g. 0xFFFFFFFF; 0 => paint failed)\n");
        }

        // Raise the VOP AXI read clock BEFORE scanout — guards against a 4K window-FIFO
        // underrun (the static-diagonal-slant suspect). Safe: nothing is scanning yet.
        unsafe { vop2::set_aclk_vop_high() };

        unsafe { vop2::setup_hdmi_window(FB, &mode) };

        // Read-back to verify the config stuck.
        // Esmart2 base = VOP + 0x1800 + 2*0x200 = 0xFDD91C00
        uart::puts("Esmart2 region0_mst_ctl  = ");
        uart::put_hex(unsafe { rd32(0xFDD9_1C10) }); // +0x10
        uart::puts("  (expect 0x00000001)\n");

        uart::puts("Esmart2 region0_mst_yrgb = ");
        uart::put_hex(unsafe { rd32(0xFDD9_1C14) }); // +0x14
        uart::puts("  (expect 0x20000000)\n");

        uart::puts("Esmart2 region0_act_info = ");
        uart::put_hex(unsafe { rd32(0xFDD9_1C20) }); // +0x20
        uart::puts("  (expect ((vact-1)<<16)|(hact-1); native 4K = 0x086F0EFF)\n");

        // Post(VP2) base = VOP + 0xC00 + 2*0x100 = 0xFDD90E00
        uart::puts("Post(VP2) dsp_ctrl       = ");
        uart::put_hex(unsafe { rd32(0xFDD9_0E00) }); // +0x00
        uart::puts("  (expect 0x1000000f = RGB101010 | CORE_DCLK_DIV, standby cleared)\n");

        // Overlay base = VOP + 0x600 = 0xFDD90600
        uart::puts("Overlay layer_sel        = ");
        uart::put_hex(unsafe { rd32(0xFDD9_0604) }); // +0x04
        uart::puts("  (expect 0x76543210)\n");

        uart::puts("Overlay port_sel         = ");
        uart::put_hex(unsafe { rd32(0xFDD9_0608) }); // +0x08
        uart::puts("  (expect 0xa5a47738)\n");

        uart::puts("VOP2 version_info        = ");
        uart::put_hex(unsafe { rd32(0xFDD9_0004) }); // sanity
        uart::puts("  (expect 0x40176786)\n");
    } else {
        uart::puts("PD_VOP still OFF -> NOT reading VOP regs (would hang)\n");
    }

    // Drive the sink's NATIVE / EDID-preferred mode. The ROPLL is now table-driven
    // (ropll_lookup covers every standard rate 25.175..594 MHz), so whatever pixel
    // clock the DTD reports is locked directly — no per-rate override. For this panel
    // that is 3840x2160@60 (594 MHz). To force a different supported resolution for
    // testing, set `mode.pixclk_khz` (and hact/vact/timing) here.
    uart::puts("** driving EDID-preferred native mode (pixclk from DTD) **\n");

    // =========================================================================
    // Sub-project 3b: hdptx Samsung HDMI PHY — ROPLL lock (rate from DisplayMode)
    // =========================================================================
    uart::puts("\n-- Sub-project 3b: hdptx HDMI PHY --\n");
    let locked = unsafe { hdptx::init(mode.pixclk_khz) };
    uart::puts("GRF_HDPTX_STATUS = ");
    uart::put_hex(unsafe { rd32(0xFD5E_0080) });
    uart::puts("\n");
    if locked {
        uart::puts("ROPLL LOCKED (PLL_LOCK_DONE=1)\n");
        unsafe {
            hdptx::set_dclk_from_phy();
            // dclk_vp2 is now live (sourced from the locked PHY). Take the VP out of
            // standby NOW (cfg_done + standby release) — the VOP was fully configured
            // earlier with standby held, deliberately deferred to here so the active
            // scan-out engine starts with a valid pixel clock.
            uart::puts("vop2_start_video (dclk live) ...\n");
            vop2::vop2_start_video();
        }

        // =====================================================================
        // Sub-project 3b-TX: dw-hdmi-qp HDMI TX controller — enable TMDS path
        // =====================================================================
        uart::puts("\n-- Sub-project 3b-TX: dw-hdmi-qp --\n");
        unsafe {
            // VIC + scrambling are both derived from the actual mode, so any supported
            // resolution is advertised correctly (VIC) and links correctly (>340 MHz =
            // HDMI 2.0 scrambling + 1/40 TMDS bit-clock ratio via SCDC).
            let vic = edid::vic_for(&mode);
            hdmi_tx::enable(mode.pixclk_khz > 340_000, vic);
        }
        uart::puts("HDMI TX enabled -- monitor should show native color bars\n");

        // Read back a couple of TX status/config registers for confirmation.
        uart::puts("LINK_CONFIG0    @FDE80968 = ");
        uart::put_hex(unsafe { rd32(0xFDE8_0968) });
        uart::puts("  (bit4=OPMODE_DVI should be 0 for HDMI, bit0=OPMODE_FRL=0)\n");
        uart::puts("PKTSCHED_PKT_EN @FDE80AA8 = ");
        uart::put_hex(unsafe { rd32(0xFDE8_0AA8) });
        uart::puts("  (bit13=AVI_TX_EN and bit3=GCP_TX_EN should both be 1)\n");
        // (EDID is now read inside hdmi_tx::enable, right after reset / before output mode.)
    } else {
        uart::puts("PHY PLL did NOT lock (timeout)\n");
    }

    // Standalone display-bring-up build: idle forever (original behaviour).
    #[cfg(not(feature = "boot-kernel"))]
    loop {
        unsafe { core::arch::asm!("wfe") }
    }

    // First-stage build: load the NexusAI kernel from SD (DWMMC) and hand off.
    // Read the size header at LBA 16384, stream the kernel from LBA 16385 into DRAM
    // at 0x480000 (its link address), verify, then ERET EL3->EL2 (x0=0) into it.
    // Layout written by tools/rk3588_make_sdimage.py.
    #[cfg(feature = "boot-kernel")]
    unsafe {
        const MAGIC: u32 = 0x4C4B_584E; // 'NXKL' (matches rk3588_make_sdimage.py)
        const KERNEL_DST: usize = 0x0048_0000;
        // OTA-7 (2026-10-10): tied to the A/B slot capacity instead of an
        // independently-chosen 64 MiB cap — the kernel body itself must fit
        // in one OTA slot (`bootctl::SLOT_CAPACITY_BYTES`, 32 MiB) minus the
        // 512-byte size header that occupies the slot's first sector.
        // `SLOT_CAPACITY_BYTES` is `u64` (33_554_432) and comfortably fits
        // `u32`; the `as u32` is exact, not a truncating cast.
        // PQC-4b (2026-10-11): the header is 1 sector (v0/v2) or 8 sectors
        // (v3 hybrid), so the cap is computed once the version is known.
        const SLOT_BYTES: u32 = bootctl::SLOT_CAPACITY_BYTES as u32;

        uart::puts("\nfirst-stage: loading NexusAI kernel from SD (DWMMC) ...\n");
        #[cfg(feature = "hw-watchdog")]
        {
            // Reset evidence as the BootROM/DDR blob left it (the kernel
            // reads the same registers; comparing the two localises who
            // clears them — Board batch A1).
            uart::puts("first-stage: GLB_RST_ST=");
            uart::put_hex(rd32(wdt_regs::CRU_BASE + wdt_regs::CRU_GLB_RST_ST));
            uart::puts(" PMU1GRF_OS_REG7=");
            uart::put_hex(rd32(wdt_regs::PMU1GRF_BASE + wdt_regs::PMU1GRF_OS_REG7));
            uart::puts("\n");
            // TF-A system_reset_init() routing, at EL3, on BOTH chains (the
            // image-orangepi-5b-llm chain never runs BL31).
            for &(addr, val) in wdt_regs::RESET_ROUTING.iter() {
                wr32(addr, val);
            }
            wr32(
                wdt_regs::CRU_BASE + wdt_regs::CRU_CLKGATE_CON15,
                wdt_regs::WDT0_CLK_UNGATE,
            );
            wr32(
                wdt_regs::WDT_NS_BASE + wdt_regs::WDT_TORR,
                wdt_regs::torr_value(wdt_regs::SKELETON_TOP),
            );
            wr32(
                wdt_regs::WDT_NS_BASE + wdt_regs::WDT_CRR,
                wdt_regs::DW_WDT_KICK,
            );
            wr32(
                wdt_regs::WDT_NS_BASE + wdt_regs::WDT_CR,
                wdt_regs::WDT_CR_EN,
            );
            uart::puts("first-stage: hardware watchdog armed (TOP=15, ~89 s)\n");
        }

        // Pin the SD controller's CIU source clock (cclk_sd) to GPLL/24 =
        // 49.5 MHz before (re-)initialising the controller.  The BootROM
        // leaves cclk_sd at a low/unknown boot value (commonly 24 MHz), which
        // is where the measured 2.85 MB/s came from: our fixed CLKDIV then
        // divides an already-slow source.
        //
        // Register: secure CRU (SCRU_BASE 0xFD7D0000) CLKSEL_CON(3) at
        // +0x30C — mux bits [13:12] (0=GPLL 1188 MHz, 1=SPLL 702 MHz,
        // 2=xin24m), 6-bit divider bits [11:6], rate = parent/(div+1),
        // HIWORD-masked.  Faithful port of TF-A
        // plat/rockchip/rk3588/drivers/scmi/rk3588_clk.c
        // `clk_scmi_cclk_sdmmc_set_rate(50 MHz)` → GPLL div 24 (field 23)
        // = 49.5 MHz.  Linux normally requests this via SCMI into TF-A
        // (rk3588s.dtsi: `clocks = <&scmi_clk SCMI_CCLK_SD>`); with no BL31
        // resident we program it directly — legal here because the
        // first-stage runs at secure EL3.
        //
        // The card clock stays Default-Speed-safe: the data-phase divider
        // below is CLKDIV_DATA=1 → 49.5/2 = 24.75 MHz ≤ 25 MHz, no CMD6
        // High-Speed switch needed in the first stage.  The kernel driver
        // does the CMD6 + bypass-divider jump to the full 49.5 MHz.
        // Skeleton-load clock: <= 50 MHz source so the fixed CLKDIV_DATA=1
        // divider yields a Default-Speed-safe card clock (<= 25 MHz) for
        // our own PIO load.  The handoff below raises it to the UHS rung.
        let _ = program_cclk_sd(50_000_000);

        let mut sd = sdmmc::Sdmmc::new(sdmmc::RK3588S_SDMMC0_BASE);
        if let Err(e) = sd.init() {
            uart::puts("sdmmc: init ERR: ");
            uart::puts(e);
            halt();
        }

        // RFC 0002 Phase 3 / OTA-3 (2026-10-10, mirrored v2 BCB): A/B slot
        // selection via the boot-control block, now two copies (BCB_LBA and
        // BCB_MIRROR_LBA). Legacy single-slot images have no valid BCB at
        // either LBA — both decodes fail and we fall through to slot A at
        // the historical LBA, byte for byte the old behaviour. A legacy
        // card from BEFORE OTA-3 has exactly one valid (v1) copy at
        // BCB_LBA and nothing at BCB_MIRROR_LBA (zero padding, BadMagic) —
        // `read_pair` picks the v1 copy (decoded as seq=0) and names the
        // mirror sector as the write target, so migration to v2 happens on
        // the very first OTA-3 boot without disturbing the v1 original.
        // A valid pair picks the slot (booting a probationary pending
        // slot, or rolling back an exhausted one) and is written back,
        // seq-incremented, ONLY to the stale copy (the one `read_pair` did
        // NOT choose) — a torn write to the stale copy can never corrupt
        // the copy that was just read as current.
        let mut hdr_lba: u64 = bootctl::SLOT_A_HDR_LBA;
        let mut booted_slot: u8 = 0; // slot A
        let mut boot_counter: u32 = 0;
        {
            let mut copy0_sector = [0u8; 512];
            let mut copy1_sector = [0u8; 512];
            let copy0 = if sd.read_block(bootctl::BCB_LBA, &mut copy0_sector).is_ok() {
                bootctl::BootControlBlock::decode(&copy0_sector)
            } else {
                Err(bootctl::BcbError::BadMagic)
            };
            let copy1 = if sd
                .read_block(bootctl::BCB_MIRROR_LBA, &mut copy1_sector)
                .is_ok()
            {
                bootctl::BootControlBlock::decode(&copy1_sector)
            } else {
                Err(bootctl::BcbError::BadMagic)
            };
            if let Ok((bcb, stale)) = bootctl::read_pair(copy0, copy1) {
                let decision = bcb.choose();
                hdr_lba = decision.header_lba;
                booted_slot = decision.slot;
                boot_counter = decision.writeback.boot_counter;
                uart::puts("bootctl: slot=");
                uart::putc(if decision.slot == bootctl::SLOT_B {
                    b'B'
                } else {
                    b'A'
                });
                if decision.probationary {
                    uart::puts(" (probation, tries left=");
                    uart::put_dec(decision.writeback.tries_remaining as u32);
                    uart::puts(")");
                }
                if decision.rolled_back {
                    uart::puts(" (ROLLBACK: pending slot exhausted)");
                }
                uart::puts("\n");
                let (wb, target_lba) = bootctl::write_target(decision.writeback, stale);
                if let Err(e) = sd.write_block(target_lba, &wb) {
                    // Non-fatal: worst case the tries accounting lags a
                    // boot.  Log and continue — refusing to boot a good
                    // image because a bookkeeping write failed would be a
                    // worse failure mode.
                    uart::puts("bootctl: writeback ERR: ");
                    uart::puts(e);
                    uart::puts("\n");
                }
            }
        }

        // PQC-4b: sector 0 says how long the header is (v0/v2 = 1 sector,
        // v3 hybrid = 8).  Unknown versions halt here, before any further
        // read — in every boot-kernel build, verified or not.
        let mut hdr = [0u8; verify::HDR_BYTES_V3];
        let (hdr_len, hdr_sectors) = read_image_header(&mut sd, hdr_lba, &mut hdr, "kernel");
        let max_kernel: u32 = SLOT_BYTES - hdr_len as u32;
        let magic = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let ksize = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        uart::puts("kernel header: magic=");
        uart::put_hex(magic);
        uart::puts(" size=");
        uart::put_hex(ksize);
        uart::puts(" v");
        uart::put_dec(hdr[8] as u32);
        uart::puts("\n");
        if magic != MAGIC || ksize == 0 || ksize > max_kernel {
            uart::puts("sdmmc: bad kernel header");
            halt();
        }

        let nblocks = ksize.div_ceil(512);
        const CHUNK: u32 = 8192; // 4 MiB per chunk (progress dot each)
        uart::puts("loading ");
        uart::put_hex(nblocks);
        uart::puts(" blocks: ");
        let t0 = cntvct();
        let mut done = 0u32;
        while done < nblocks {
            let n = if nblocks - done > CHUNK {
                CHUNK
            } else {
                nblocks - done
            };
            let dst = (KERNEL_DST + (done as usize) * 512) as *mut u8;
            if let Err(e) = sd.read_blocks_to(hdr_lba + hdr_sectors + done as u64, n, dst) {
                uart::puts("\nsdmmc: kernel read ERR: ");
                uart::puts(e);
                halt();
            }
            done += n;
            uart::putc(b'.');
        }
        let t1 = cntvct();
        uart::puts(" done\n");

        // Read-back check (board 2026-12-04, first PQ boot): the verify
        // reported "image hash mismatch" while the card's image was correct,
        // i.e. the PIO load put a few wrong bytes in DRAM - a kernel that
        // still boots hides that, a hash does not.  Verified-boot builds read
        // the image a second time into scratch DRAM and compare chunk by
        // chunk; a differing chunk is re-read until two consecutive reads
        // agree (up to 4 tries) and then replaces the loaded bytes.  The
        // signature check below still decides: this only gives a correct
        // image a fair chance, it never makes a wrong one pass.
        #[cfg(feature = "verified-boot")]
        {
            const SCRATCH: usize = 0x1000_0000; // free DRAM, below the FB at 0x2000_0000
            uart::puts("read-back: ");
            let mut off = 0u32;
            let mut repaired = 0u32;
            while off < nblocks {
                let n = if nblocks - off > CHUNK {
                    CHUNK
                } else {
                    nblocks - off
                };
                let bytes = (n as usize) * 512;
                let lba = hdr_lba + hdr_sectors + off as u64;
                let dst = KERNEL_DST + (off as usize) * 512;
                if let Err(e) = sd.read_blocks_to(lba, n, SCRATCH as *mut u8) {
                    uart::puts("\nsdmmc: kernel re-read ERR: ");
                    uart::puts(e);
                    halt();
                }
                let same =
                    |a: usize, b: usize| (0..bytes).step_by(4).all(|i| rd32(a + i) == rd32(b + i));
                if !same(dst, SCRATCH) {
                    // Disagreement: re-read until two consecutive reads match.
                    let mut agreed = false;
                    for _ in 0..4 {
                        if sd.read_blocks_to(lba, n, dst as *mut u8).is_err() {
                            continue;
                        }
                        if same(dst, SCRATCH) {
                            agreed = true;
                            break;
                        }
                        if sd.read_blocks_to(lba, n, SCRATCH as *mut u8).is_err() {
                            continue;
                        }
                        if same(dst, SCRATCH) {
                            agreed = true;
                            break;
                        }
                    }
                    if !agreed {
                        uart::puts("\nread-back: chunk at block ");
                        uart::put_hex(off);
                        uart::puts(" never read the same twice");
                        halt();
                    }
                    repaired += 1;
                    uart::putc(b'!');
                } else {
                    uart::putc(b'.');
                }
                off += n;
            }
            uart::puts(" ");
            uart::put_dec(repaired);
            uart::puts(" chunk(s) repaired\n");
        }

        // Throughput report (CNTFRQ_EL0 = 24 MHz, set in _start).
        let ticks = t1.wrapping_sub(t0);
        let ms = (ticks / 24_000) as u32;
        let bytes = (nblocks as u64) * 512;
        let kbps = if ms > 0 {
            (bytes * 1000 / 1024 / ms as u64) as u32
        } else {
            0
        };
        uart::puts("sd load: ");
        uart::put_dec(ms);
        uart::puts(" ms, ");
        uart::put_dec(kbps);
        uart::puts(" KB/s\n");

        uart::puts("kernel@0x00480000 = ");
        uart::put_hex(rd32(KERNEL_DST));
        uart::puts(" (expect 0x14000010)\n");

        // RFC 0002 Phase 2: verified-boot builds authenticate the loaded
        // kernel image in DRAM before any handoff — Ed25519 signature in the
        // v2 header against the compile-time pinned release public key.
        // Fail-closed: any defect halts into the wfe loop.
        #[allow(unused_mut)]
        let mut signatures_verified = false;
        // The verify itself runs INSIDE the MMU+D-cache window below (board
        // 2026-12-04): the uncached SHA-256 it used to run here returned
        // "image hash mismatch" on the first PQ boot although the card's
        // image hash was correct (checked offline against the flashed image).
        // RFC 0002 Phase 4: measured-boot handoff.  Hash the loaded kernel
        // image (it sits in DRAM verbatim) and stage the handoff; the
        // bl31-boot branch below fills the BL31 halves before publishing.
        //
        // Board-diagnosed 2026-08-19: this hash looked exactly like a
        // post-load hang — the console went silent for minutes right after
        // "kernel@0x00480000 = ...".  First cause: the skeleton runs with
        // I/D-cache OFF (SCTLR_EL3 = 0x30C50838) and sha2 falls back to its
        // pure software backend here (cpufeatures runtime detection always
        // reports "no sha2" on aarch64-unknown-none; now bypassed via the
        // `asm` feature + compile-time +sha2 in .cargo/config.toml).
        //
        // Second cause: even with hardware vsha256*, the 32 MiB of source
        // reads went straight to DRAM (Device-type without translation), so
        // the hash still took ~15.3 s.  Fix: open a tight identity-mapped
        // MMU window for just the hash — one L1 table (4 KB granule,
        // T0SZ=32 so the walk starts at L1), 1 GiB blocks:
        //   [0,1 GiB)  normal WB cacheable   — skeleton image + kernel image
        //   [1,3 GiB)  normal non-cacheable  — incl. the 0xC0000000 stack
        //   [3,4 GiB)  device-nGnRnE         — MMIO (UART dots keep working)
        // The only writable cacheable bytes touched inside the window are
        // the skeleton's own statics, so teardown cleans+invalidates just
        // [0, _end] by VA before dropping MMU+D-cache — restoring the exact
        // pre-window machine state for the BL31/kernel handoff.  The I-cache
        // bit stays set from here on regardless: harmless for the remaining
        // prints, and the EL2 kernel/BL31 program their own SCTLRs.
        uart::puts("measurement: hashing kernel image (MMU+D-cache window) ...\n");
        #[repr(align(4096))]
        struct L1Table([u64; 512]);
        static mut L1: L1Table = L1Table([0; 512]);
        {
            let t = &mut (*core::ptr::addr_of_mut!(L1)).0;
            // block desc: valid(01) | AF(1<<10) | SH[9:8] | AttrIndx[4:2]
            // PXN(1<<53) on everything but the code/image block.
            t[0] = 0x701; // normal WB, SH=inner, AttrIndx=0 (MAIR 0xFF)
            t[1] = (1 << 53) | 0x4000_0000 | 0x709; // normal NC (AttrIndx=2, MAIR 0x44)
            t[2] = (1 << 53) | 0x8000_0000 | 0x709;
            t[3] = (1 << 53) | 0xC000_0000 | 0x405; // device (AttrIndx=1, MAIR 0x00)
        }
        core::arch::asm!(
            "ic iallu",                // I-cache on (works MMU-off, and the
            "dsb sy",                  // window below makes fetch cacheable)
            "isb",
            "mrs {tmp}, SCTLR_EL3",
            "orr {tmp}, {tmp}, #(1 << 12)", // SCTLR_EL3.I = 1
            "msr SCTLR_EL3, {tmp}",
            "isb",
            "msr MAIR_EL3, {mair}",    // attr0=0xFF WB, attr1=0x00 dev, attr2=0x44 NC
            "msr TCR_EL3, {tcr}",      // T0SZ=32|IRGN0/ORGN0=WB|SH0=inner|TG0=4K|PS=40b
            "msr TTBR0_EL3, {ttbr}",
            "tlbi alle3",
            "dsb sy",
            "isb",
            "mrs {tmp}, SCTLR_EL3",
            "orr {tmp}, {tmp}, #(1 << 0)",  // M = 1
            "orr {tmp}, {tmp}, #(1 << 2)",  // C = 1
            "msr SCTLR_EL3, {tmp}",
            "isb",
            mair = in(reg) 0x4400FFu64,
            tcr = in(reg) 0x23520u64,
            ttbr = in(reg) core::ptr::addr_of!(L1) as u64,
            tmp = out(reg) _,
        );
        uart::puts("mmu+d$: on\n");
        // Invalidate the kernel range by VA before the first cached read
        // (security review 2026-12-04): the verify now runs on THIS cached
        // view, so no line left over from an earlier cache-on stage may stand
        // in for the DRAM bytes the kernel will execute.  Nothing in the
        // window has written the range, so invalidate (not clean) is exact.
        core::arch::asm!(
            "1: dc ivac, {addr}",
            "add {addr}, {addr}, #64",
            "cmp {addr}, {stop}",
            "b.lo 1b",
            "dsb sy",
            "isb",
            addr = inout(reg) KERNEL_DST => _,
            stop = in(reg) KERNEL_DST + ksize as usize,
        );
        let t_hash0 = cntvct();
        let kernel_sha256: [u8; 32] = {
            use sha2::Digest;
            let image = core::slice::from_raw_parts(KERNEL_DST as *const u8, ksize as usize);
            let mut h = sha2::Sha256::new();
            // Heartbeat: hash in 2 MiB chunks with a dot per chunk.  The
            // 2026-08-19 board reports ("stops at the hashing line", "not
            // moving forward") were indistinguishable — slow hash vs hang vs
            // mid-hash reset all looked the same.  Dots streaming = just
            // slow; dots frozen at a fixed count = genuine hang (count tells
            // us where); DDR banner mid-dots = board reset under load.
            const HASH_CHUNK: usize = 2 * 1024 * 1024;
            let mut off = 0usize;
            while off < image.len() {
                let end = (off + HASH_CHUNK).min(image.len());
                h.update(&image[off..end]);
                uart::putc(b'.');
                off = end;
            }
            let d = h.finalize();
            let mut out = [0u8; 32];
            out.copy_from_slice(&d);
            out
        };
        uart::puts("\nmeasurement: kernel hash done in ");
        uart::put_dec((cntvct().wrapping_sub(t_hash0) / 24_000) as u32);
        uart::puts(" ms\n");
        #[cfg(feature = "verified-boot")]
        {
            let parsed = match verify::parse_header(&hdr[..hdr_len], MAGIC, max_kernel) {
                Ok(h) => h,
                Err(e) => {
                    uart::puts("verified-boot: kernel header ERR: ");
                    uart::puts(boot_verify_error_str(e));
                    halt();
                }
            };
            let image = core::slice::from_raw_parts(KERNEL_DST as *const u8, ksize as usize);
            // Runs inside the MMU+D-cache window, right after the
            // measurement hash (board 2026-12-04: the uncached verify before
            // the window failed "image hash mismatch" on a correct image).
            // On a mismatch, print the header's and the measured digests so
            // the next board run says which side is wrong.
            if parsed.image_sha256 != kernel_sha256 {
                uart::puts("verified-boot: header sha256 ");
                for b in &parsed.image_sha256[..8] {
                    uart::put_hex8(*b);
                }
                uart::puts(".. measured ");
                for b in &kernel_sha256[..8] {
                    uart::put_hex8(*b);
                }
                uart::puts("..\n");
            }
            let t_verify0 = cntvct();
            match verify::verify_digest_hybrid(
                &parsed,
                image.len(),
                &kernel_sha256,
                boot_policy(),
                boot_anchors(),
                ed25519_verify_impl,
                Some(mldsa65_verify_impl),
            ) {
                Ok(()) => {
                    signatures_verified = true;
                    uart::puts("verified-boot: kernel signature ");
                    uart::puts(boot_verify_ok_str(&parsed));
                    uart::puts("verified-boot: kernel verify took ");
                    uart::put_dec((cntvct().wrapping_sub(t_verify0) / 24_000) as u32);
                    uart::puts(" ms (cached)\n");
                }
                Err(e) => {
                    uart::puts("verified-boot: kernel verify ERR: ");
                    uart::puts(boot_verify_error_str(e));
                    halt();
                }
            }
        }

        // Close the MMU+D-cache window.  Only the skeleton's own statics are
        // writable AND cacheable inside the window (the stack block and MMIO
        // are non-cacheable/device, the hashed kernel image is read-only
        // here), so a clean+invalidate of [0, _end] by VA leaves DRAM
        // coherent for the cacheless stages that follow (BL31 load, ERET).
        extern "C" {
            static _end: u8; // link.ld: end of the skeleton image
        }
        core::arch::asm!(
            "mov {addr}, #0",
            "1: dc civac, {addr}",
            "add {addr}, {addr}, #64", // Cortex-A55/A76 cache line = 64 B
            "cmp {addr}, {stop}",
            "b.lo 1b",
            "dsb sy",
            "mrs {tmp}, SCTLR_EL3",
            "bic {tmp}, {tmp}, #(1 << 0)",  // M = 0
            "bic {tmp}, {tmp}, #(1 << 2)",  // C = 0
            "msr SCTLR_EL3, {tmp}",
            "tlbi alle3",
            "dsb sy",
            "isb",
            addr = out(reg) _,
            stop = in(reg) core::ptr::addr_of!(_end) as usize,
            tmp = out(reg) _,
        );
        uart::puts("mmu+d$: off\n");
        let mut handoff = measurement::MeasurementHandoff {
            signatures_verified,
            bl31_present: false,
            booted_slot,
            bl31_sha256: [0u8; 32],
            kernel_sha256,
            boot_counter,
            // v2 probation/rollback/fallback/BCB-invalid flags: deliberately
            // left false (final whole-branch review, I1, 2026-10-10). The
            // kernel's `ota_boot_reconcile::reconcile()` does not need them.
            // It derives probation from the BCB's tries counter plus
            // `booted_slot` above (`BootDecision::slot`). `booted_slot ==
            // pending_slot` with tries == 0 is the candidate's last
            // probationary boot, not a rollback. A rollback by `choose()`
            // shows up to the kernel as BCB pending == SLOT_NONE while it
            // still holds a `PendingBoot` it staged. Setting ROLLED_BACK
            // here would route those boots through reconcile()'s
            // handoff-anomaly branch instead, which has never run against
            // a real board, and PROBATIONARY has no reader at all. FALLBACK
            // and BCB_INVALID belong to OTA-11's other-slot fallback work
            // (not built) and are set only once that exists.
            probationary: false,
            rolled_back: false,
            fallback: false,
            bcb_invalid: false,
        };

        #[cfg(feature = "bl31-boot")]
        {
            // ----------------------------------------------------------------
            // SD-load BL31 from the SD card (LBA 8192/8193, packed by
            // tools/rk3588_make_sdimage.py) into a high scratch at 0x0400_0000.
            // This avoids embedding the 308 KB ELF in the skeleton (which would
            // overlap BL31's own 0x40000 load region).
            // ----------------------------------------------------------------
            const BL31_HDR_LBA: u64 = 8192;
            // PQC-4b: data follows a 1-sector (v0/v2) or 8-sector (v3) header.
            const BL31_SCRATCH: usize = 0x0400_0000; // 64 MiB — clear of all segments
            const BL31_MAGIC: u32 = 0x3133_4C42; // 'BL31' LE — matches rk3588_make_sdimage.py
            const MAX_BL31: u32 = 0x0040_0000; // 4 MiB sanity cap

            uart::puts("\nbl31-boot: loading BL31 from SD (LBA 8192) ...\n");

            // Read the BL31 header (1 or 8 sectors by version byte).
            let mut bl31_hdr = [0u8; verify::HDR_BYTES_V3];
            let (bl31_hdr_len, bl31_hdr_sectors) =
                read_image_header(&mut sd, BL31_HDR_LBA, &mut bl31_hdr, "BL31");
            let bl31_data_lba: u64 = BL31_HDR_LBA + bl31_hdr_sectors;
            // Only verified-boot builds parse the full header.
            #[cfg(not(feature = "verified-boot"))]
            let _ = bl31_hdr_len;
            let bl31_magic =
                u32::from_le_bytes([bl31_hdr[0], bl31_hdr[1], bl31_hdr[2], bl31_hdr[3]]);
            let bl31_size =
                u32::from_le_bytes([bl31_hdr[4], bl31_hdr[5], bl31_hdr[6], bl31_hdr[7]]);
            uart::puts("BL31 header: magic=");
            uart::put_hex(bl31_magic);
            uart::puts(" size=");
            uart::put_hex(bl31_size);
            uart::puts("\n");
            if bl31_magic != BL31_MAGIC || bl31_size == 0 || bl31_size > MAX_BL31 {
                uart::puts("sdmmc: bad BL31 header (SD image missing BL31? Use 4-arg packer)");
                halt();
            }

            // Stream BL31 ELF into scratch at 0x0400_0000.
            let bl31_nblocks = bl31_size.div_ceil(512);
            const BL31_CHUNK: u32 = 512; // 256 KiB per chunk
            uart::puts("loading BL31 ");
            uart::put_hex(bl31_nblocks);
            uart::puts(" blocks: ");
            let mut done31 = 0u32;
            while done31 < bl31_nblocks {
                let n = if bl31_nblocks - done31 > BL31_CHUNK {
                    BL31_CHUNK
                } else {
                    bl31_nblocks - done31
                };
                let dst = (BL31_SCRATCH + (done31 as usize) * 512) as *mut u8;
                if let Err(e) = sd.read_blocks_to(bl31_data_lba + done31 as u64, n, dst) {
                    uart::puts("\nsdmmc: BL31 read ERR: ");
                    uart::puts(e);
                    halt();
                }
                done31 += n;
                uart::putc(b'.');
            }
            uart::puts(" done\n");

            // Parse + copy PT_LOAD segments from scratch to their paddrs.
            let img = core::slice::from_raw_parts(BL31_SCRATCH as *const u8, bl31_size as usize);

            // RFC 0002 Phase 2: verified-boot builds authenticate BL31 before
            // it runs at EL3 — same v2 signed-header scheme as the kernel.
            #[cfg(feature = "verified-boot")]
            {
                let parsed31 =
                    match verify::parse_header(&bl31_hdr[..bl31_hdr_len], BL31_MAGIC, MAX_BL31) {
                        Ok(h) => h,
                        Err(e) => {
                            uart::puts("verified-boot: BL31 header ERR: ");
                            uart::puts(boot_verify_error_str(e));
                            halt();
                        }
                    };
                let t_verify31 = cntvct();
                match verify::verify_image_hybrid(
                    &parsed31,
                    img,
                    boot_policy(),
                    boot_anchors(),
                    ed25519_verify_impl,
                    Some(mldsa65_verify_impl),
                ) {
                    Ok(()) => {
                        uart::puts("verified-boot: BL31 signature ");
                        uart::puts(boot_verify_ok_str(&parsed31));
                        uart::puts("verified-boot: BL31 verify took ");
                        uart::put_dec((cntvct().wrapping_sub(t_verify31) / 24_000) as u32);
                        uart::puts(" ms (uncached)\n");
                    }
                    Err(e) => {
                        uart::puts("verified-boot: BL31 verify ERR: ");
                        uart::puts(boot_verify_error_str(e));
                        halt();
                    }
                }
            }

            let entry = load_bl31(img);

            // Phase 4: complete + publish the measurement handoff (BL31
            // hashes the scratch ELF bytes, before load_bl31's copies).
            {
                use sha2::Digest;
                let mut h = sha2::Sha256::new();
                h.update(img);
                let d = h.finalize();
                handoff.bl31_sha256.copy_from_slice(&d);
                handoff.bl31_present = true;
                core::ptr::write_volatile(
                    measurement::MEASUREMENT_HANDOFF_ADDR as *mut [u8; 128],
                    handoff.encode(),
                );
                core::arch::asm!("dsb sy");
            }

            // ----------------------------------------------------------------
            // Place the bl_params in a fixed scratch area BL31 can read
            // (identity-mapped, MMU off). Static in the skeleton's .bss (<0x8000),
            // well below BL31's 0x40000 load region.
            //
            // Board-diagnosed 2026-08-19 (reset loop right after "jumping to
            // BL31"): TF-A dereferences bl_params (u64 fields at offsets
            // 8/16/24) in bl31_early_platform_setup2 BEFORE it enables its
            // own MMU — against Device-type memory, where a non-naturally-
            // aligned LDR takes an Alignment fault at EL3 -> panic ->
            // plat_panic_handler -> rockchip_soc_soft_reset -> DDR banner.
            // A [u8; N] static has alignment 1, and .bss drift (measured-boot
            // growth) had placed it at ...4 (mod 8); the 2026-06-19 on-silicon
            // validation only passed because the layout was 8-aligned then.
            // Pin align(8) so linker layout drift can never re-break it.
            // ----------------------------------------------------------------
            #[repr(align(8))]
            struct BlParamsBuf([u8; crate::bl31_params::TOTAL_SIZE]);
            static mut BL_PARAMS: BlParamsBuf = BlParamsBuf([0u8; crate::bl31_params::TOTAL_SIZE]);
            let mpidr: u64;
            core::arch::asm!("mrs {0}, mpidr_el1", out(reg) mpidr);
            let params_ptr = {
                let buf = &mut (*core::ptr::addr_of_mut!(BL_PARAMS)).0;
                let _ = crate::bl31_params::build(buf, 0x0048_0000, mpidr);
                buf.as_ptr() as u64
            };
            // Match the direct handoff path: open DDR/SYSMEM firewall at EL3
            // before transferring control to BL31/BL33 so the non-secure
            // kernel NPU path is not blocked by secure defaults.
            open_firewall_for_ns();
            // All skeleton SD reads are done — raise cclk_sd to the UHS
            // rung (<= 150 MHz: 148.5 for GPLL 297 or 1188) for the kernel,
            // which re-initialises the card and mirrors this policy from
            // the GPLL (it cannot touch the secure CRU itself).
            let _ = program_cclk_sd(150_000_000);

            uart::puts("bl31: params@");
            uart::put_hex((params_ptr >> 32) as u32);
            uart::put_hex(params_ptr as u32);
            uart::puts(" BL33=kernel@0x480000 -> jumping to BL31\n");
            // Pre-jump sanity: entry must hold BL31 code, params must be
            // 8-aligned (see the reset-loop note above).
            uart::puts("bl31: [entry]=");
            uart::put_hex(rd32(entry as usize));
            uart::puts(" params_align8=");
            uart::puts(if params_ptr & 7 == 0 { "yes" } else { "NO" });
            uart::puts("\n");
            core::arch::asm!(
                "msr DAIFset, #0xf",   // mask D/A/I/F
                "mov x0, {params}",    // x0 = &bl_params
                "mov x1, #0",          // x1 = 0 (no FDT/aux-params)
                "dsb sy",
                "isb",
                "br  {entry}",         // jump to BL31 entry at EL3 (resident)
                params = in(reg) params_ptr,
                entry = in(reg) entry,
                options(noreturn),
            );
        }

        #[cfg(not(feature = "bl31-boot"))]
        {
            // Phase 4: publish the measurement handoff (kernel-only chain).
            core::ptr::write_volatile(
                measurement::MEASUREMENT_HANDOFF_ADDR as *mut [u8; 128],
                handoff.encode(),
            );
            core::arch::asm!("dsb sy");

            // All skeleton SD reads are done — raise cclk_sd to the UHS
            // rung for the kernel (see the bl31-boot twin above).
            let _ = program_cclk_sd(150_000_000);

            // Grant the NPU (and every other master) non-secure access at EL3
            // BEFORE we set SCR_EL3.NS=1 — the kernel is non-secure and cannot
            // configure the secure firewall itself (proven: NS access to
            // 0xFE0300F0 faults). Without this the NPU reads FIRE / can't DMA.
            open_firewall_for_ns();

            uart::puts("first-stage: handing off to NexusAI kernel @ 0x00480000 (EL3->EL2)\n");
            core::arch::asm!(
                "msr SCR_EL3, {scr}",   // re-assert NS|RW|HCE for the EL2 target
                "msr SPSR_EL3, {spsr}", // 0x3C9 = EL2h, DAIF masked
                "msr ELR_EL3, {entry}", // kernel entry = 0x00480000
                "mov x0, #0",           // no FDT (RK3588 path)
                "dsb sy",
                "isb",
                "eret",
                scr = in(reg) 0x0D01u64,
                spsr = in(reg) 0x3C9u64,
                entry = in(reg) 0x0048_0000u64,
                options(noreturn),
            );
        }
    }
}

// ============================================================================
// PART C: Paint 8 vertical colour bars into a ARGB8888 framebuffer in DRAM.
// MMU + caches are OFF (SCTLR_EL3 = 0x30C50838), so writes go straight to DRAM.
// ============================================================================
fn paint_bars(fb: usize, w: u32, h: u32) {
    // 8 solid colours: white, yellow, cyan, green, magenta, red, blue, black
    const COLORS: [u32; 8] = [
        0xFFFF_FFFF, // white
        0xFFFF_FF00, // yellow
        0xFF00_FFFF, // cyan
        0xFF00_FF00, // green
        0xFFFF_00FF, // magenta
        0xFFFF_0000, // red
        0xFF00_00FF, // blue
        0xFF00_0000, // black
    ];
    let bar_w = w / 8;
    let mut y: u32 = 0;
    while y < h {
        let mut x: u32 = 0;
        while x < w {
            let bar = (x / bar_w) as usize;
            let bar = if bar > 7 { 7 } else { bar };
            let pixel_addr = fb + ((y * w + x) * 4) as usize;
            unsafe {
                (pixel_addr as *mut u32).write_volatile(COLORS[bar]);
            }
            x += 1;
        }
        y += 1;
    }
    uart::puts("paint_bars: 1920x2160 ARGB8888 written to 0x20000000\n");
}

// ============================================================================
// PART D: VOP2 compositor configuration — Sub-project 3a.
//
// Faithfully ported from petabyt_vop2.c + petabyt_video.c.
// Plain (non-hiword) writes for all VOP2 registers, matching petabyt exactly.
// GRF routing uses hiword writes (Rockchip convention).
//
// Struct field offsets (all u32, packed, verified against petabyt_vop2.c):
//
//   Vop2SysCtrl (base = VOP = 0xFDD90000):
//     +0x00 reg_cfg_done   +0x04 version_info   +0x08 auto_gating_ctrl_imd
//     +0x0C win_reg_cfg_done  +0x10 axi_ctrl0_imd  +0x14 axi_hurry_ctrl0_imd
//     +0x18 axi_hurry_ctrl1_imd  +0x1C axi_outstanding_ctrl0_imd
//     +0x20 pad[4]          +0x24 axi_lut_ctrl_imd
//     +0x28 dsp_inface_en   +0x2C dsp_inface_ctrl  +0x30 dsp_inface_pol
//     +0x34 power_ctrl      +0x78 line_flag2
//
//   Vop2Overlay (base = VOP + 0x600 = 0xFDD90600):
//     +0x00 ctrl   +0x04 layer_sel   +0x08 port_sel
//     +0xE8 dp2_bg_mix_ctrl
//
//   Vop2Post index 2 (base = VOP + 0xC00 + 2*0x100 = 0xFDD90E00):
//     +0x00 dsp_ctrl   +0x04 dual_display_ctrl   +0x0C clk_ctrl
//     +0x2C dsp_bg     +0x30 pre_scan_htiming0   +0x34 pre_scan_timing1
//     +0x38 pre_scan_timing2  +0x3C pre_scan_timing3
//     +0x40 scl_ctrl   +0x48 dsp_htotal_hs_end   +0x4C dsp_hact_st_end
//     +0x50 dsp_vtotal_vs_end +0x54 dsp_vact_st_end
//
//   Vop2ESmart index 2 (base = VOP + 0x1800 + 2*0x200 = 0xFDD91C00):
//     +0x00 ctrl0   +0x04 ctrl1   +0x10 region0_mst_ctl
//     +0x14 region0_mst_yrgb   +0x1C region0_vir
//     +0x20 region0_act_info   +0x24 region0_dsp_info
//     +0x28 region0_dsp_offset +0x30 region0_scl_ctrl
//     +0x34 region0_scl_factor_yrgb
//
//   GRF (hiword write — Rockchip: upper 16 bits = write-enable mask):
//     VO1_GRF = 0xFD5A8000: +0x0 bits[6:5]=3 (hdmitx0 polarity)
//     VOP_GRF = 0xFD5A4000: +0x8 bit[1:1]=1  (enable hdmi0 path)
// ============================================================================
mod vop2 {
    use super::{rd32, uart};

    const VOP: usize = 0xFDD9_0000;

    // Block base addresses
    const SYS: usize = VOP; // Vop2SysCtrl
    const OVERLAY: usize = VOP + 0x600; // Vop2Overlay
    const POST2: usize = VOP + 0x0C00 + 2 * 0x100; // Vop2Post  index 2 = 0xFDD90E00
    const ESMART2: usize = VOP + 0x1800 + 2 * 0x200; // Vop2ESmart index 2 = 0xFDD91C00

    // GRF bases (from rk3588-base.dtsi / TRM)
    const VO1_GRF: usize = 0xFD5A_8000;
    const VOP_GRF: usize = 0xFD5A_4000;

    #[inline]
    unsafe fn w(addr: usize, v: u32) {
        (addr as *mut u32).write_volatile(v);
    }

    /// Plain OR-assign into a register (petabyt uses plain C |=).
    #[inline]
    unsafe fn w_or(addr: usize, bits: u32) {
        let v = rd32(addr);
        w(addr, v | bits);
    }

    /// AND-NOT-assign (plain C &= ~mask).
    #[inline]
    unsafe fn w_andn(addr: usize, mask: u32) {
        let v = rd32(addr);
        w(addr, v & !mask);
    }

    /// Hiword write (Rockchip convention):
    ///   upper 16 bits = write-enable mask, lower 16 bits = data.
    ///   write_enable_mask bits indicate which lower bits to update.
    #[inline]
    unsafe fn hiword_w(addr: usize, mask: u32, val: u32) {
        // mask and val are already positioned (val already shifted to correct bit position)
        w(addr, (mask << 16) | val);
    }

    /// ~1 ms spin (bare-metal; no timer — count iterations as in pmu module).
    #[inline]
    fn spin_1ms() {
        let mut delay: u32 = 500_000;
        while delay > 0 {
            core::hint::spin_loop();
            delay -= 1;
        }
    }

    /// Raise aclk_vop (the VOP2 AXI read clock) high enough for 4K bandwidth.
    /// 4K30 = 297 Mpix/s × 4 B = 1.19 GB/s; if aclk_vop is at a low boot default the
    /// window FIFO underruns each active line → the read pointer falls behind → every
    /// scan line starts a fixed amount late → a STATIC DIAGONAL SLANT of otherwise
    /// correct pixels. Mainline sets this via the clock framework (DT assigned-clocks);
    /// the bare-metal boot never did, so we set it explicitly here BEFORE scanout.
    ///
    /// aclk_vop chain (clk-rk3588.c):
    ///   ACLK_VOP_ROOT  = CLKSEL_CON(110) bits[7:5]=mux (0=gpll,1=cpll), bits[4:0]=div-1
    ///   ACLK_VOP_SUB_SRC = CLKSEL_CON(115) bit9 (0=root, 1=div2)
    /// Target = cpll(1500 MHz)/3 = 500 MHz — the mainline DT `assigned-clock-rate`
    /// for ACLK_VOP. (gpll/3 = 396 MHz was enough for 4K30's 1.19 GB/s but underran
    /// at 4K60's ~2.38 GB/s → the slant came back. 500 MHz matches what Linux uses.)
    pub unsafe fn set_aclk_vop_high() {
        const CLKSEL_CON110: usize = 0xFD7C_04B8; // CRU + 0x300 + 110*4
        const CLKSEL_CON115: usize = 0xFD7C_04CC; // CRU + 0x300 + 115*4
        super::uart::puts("aclk_vop: CLKSEL_CON110 (before) = ");
        super::uart::put_hex(super::rd32(CLKSEL_CON110));
        super::uart::puts(" CON115 (before) = ");
        super::uart::put_hex(super::rd32(CLKSEL_CON115));
        super::uart::puts("\n");
        // ACLK_VOP_ROOT = gpll(mux 0) / 2 (div field = 1) = 594 MHz — the max from the
        // confirmed-live gpll(1188). cpll/3=500 left 4K60 just under the FIFO fill demand
        // (first rows OK, then shear); +19% fill should tip it over. Slightly above the
        // 500 MHz DT default; revert to cpll/3 (mux 1, div 2) if it destabilises.
        hiword_w(CLKSEL_CON110, 0x00FF, (0u32 << 5) | 1u32);
        // ACLK_VOP_SUB_SRC = aclk_vop_root (bit9 = 0). Hiword: mask bit9.
        hiword_w(CLKSEL_CON115, 1u32 << 9, 0u32 << 9);
        super::uart::puts("aclk_vop: CLKSEL_CON110 (after)  = ");
        super::uart::put_hex(super::rd32(CLKSEL_CON110));
        super::uart::puts(" CON115 (after)  = ");
        super::uart::put_hex(super::rd32(CLKSEL_CON115));
        super::uart::puts("  (root=gpll/2=594MHz, sub_src=root)\n");
    }

    /// `vop2_init(base)` — ported verbatim from petabyt_vop2.c.
    unsafe fn vop2_init() {
        // power_ctrl = 0 (power on)
        w(SYS + 0x34, 0x0);
        spin_1ms();
        // Disable VOP2 clock auto-gating (SYS_AUTO_GATING_CTRL @ +0x08, bit31). Mainline
        // does this as an explicit workaround "to avoid display image shift when a window
        // is enabled" (rockchip_drm_vop2.c vop2_enable). With auto-gating on, the VOP
        // clocks stall mid-frame and the window scan-out shifts/shears — most visible at
        // 4K60's tight timing (first rows OK, then progressive shear). We never cleared it.
        {
            let v = super::rd32(SYS + 0x08);
            w(SYS + 0x08, v & !(1u32 << 31));
        }
        // overlay.ctrl |= (1 << 0x1c)
        w_or(OVERLAY + 0x00, 1 << 0x1c);
        // sys.dsp_inface_pol |= (1 << 0x1c)
        w_or(SYS + 0x30, 1 << 0x1c);
        // OVL_LAYER_SEL (0x604): slot0 = Esmart2 layer_sel_id (6). petabyt's 0x76543210
        // assumes a fully-populated 8-layer topology; for our single Esmart2-on-VP2
        // window (VP0/1/3 empty) Esmart2 must sit in layer SLOT 0 -> low nibble = 6.
        w(OVERLAY + 0x04, 0x7654_3216);
        // OVL_PORT_SEL (0x608): keep bits[31:16] (Esmart2->VP2 = bits[29:28]=2) but fix
        // the low-16 port-mux so VP2 owns exactly slot 0: VP0=8,VP1=8,VP2=0,VP3=7 -> 0x7088.
        // (Was 0x7738, which described VP2 owning slots 4..7 in a full topology -> our
        // single window in slot 0 was never pulled into VP2's mixer => invisible.)
        w(OVERLAY + 0x08, 0xa5a4_7088);
        // SMART_DLY_NUM (0x6F8): Esmart2 win_dly = 0x17 in bits[23:16] (BSP default).
        // Correctness/alignment; not required for visibility.
        w(OVERLAY + 0xF8, 0x0017_0000);
        // overlay.dp2_bg_mix_ctrl = 0x34000000  (at overlay offset 0xE8)
        w(OVERLAY + 0xE8, 0x3400_0000);

        // COMMIT the overlay layer/port mux for VP2. OVL_LAYER_SEL/PORT_SEL are NOT
        // latched by the VP cfg_done (0x000); they commit via OVL_CTRL[31:30] =
        // ovl_cfg_done_port = vp_id, which the BSP writes whenever layer_sel changes.
        // We had bit28 (imd) set but never this — so the mux never latched and the
        // window's pixels never reached VP2's mixer (valid sync, blank window).
        // bits[31:30]=2 (VP2): 2<<30 (bit30 default 0, so w_or sets the field to 2).
        w_or(OVERLAY + 0x00, 2u32 << 30);
        super::uart::puts("OVL_CTRL @FDD90600 = ");
        super::uart::put_hex(super::rd32(OVERLAY + 0x00));
        super::uart::puts("  (expect bit28=imd + bits[31:30]=2 = 0x9000_0000-ish)\n");

        // Disable BOTH VOP2 internal IOMMU banks (iommu@fdd97e00 + @fdd97f00) so the
        // window master reads physical DRAM. Vendor vop2_iommu_disable sequence:
        // STATUS(+0x04) bit0=PAGING_ENABLED, bit1=PAGE_FAULT_ACTIVE; CMD(+0x08): 1=
        // DISABLE_PAGING, 6=FORCE_RESET (needed if a page-fault is stuck — a plain
        // DISABLE won't clear it). Log STATUS before/after: if bit0 was 1, the IOMMU
        // was translating and was the black-window cause.
        for (label, base) in [("iommu0", VOP + 0x7E00), ("iommu1", VOP + 0x7F00)] {
            let st = super::rd32(base + 0x04);
            super::uart::puts(label);
            super::uart::puts(" STATUS before=");
            super::uart::put_hex(st);
            w(base + 0x08, 1); // DISABLE_PAGING
            if st & (1 << 1) != 0 {
                w(base + 0x08, 6); // FORCE_RESET (page-fault active)
                w(base + 0x08, 1); // then DISABLE_PAGING again
            }
            super::uart::puts(" after=");
            super::uart::put_hex(super::rd32(base + 0x04));
            super::uart::puts("  (bit0=paging ON => was the blocker)\n");
        }
    }

    /// GRF routing for HDMI0 — from `rk3588_setup_video_hdmi0` in petabyt_video.c.
    /// Uses hiword writes (Rockchip GRF protocol).
    unsafe fn grf_route_hdmi0(m: &super::edid::DisplayMode) {
        // VO1_GRF+0x0 bit5=hdmitx0_hsync_pol, bit6=hdmitx0_vsync_pol (1=positive),
        // driven from the EDID DTD sync polarities.
        let pol = ((m.hsync_pos as u32) << 5) | ((m.vsync_pos as u32) << 6);
        hiword_w(VO1_GRF + 0x0, 0x0060, pol);

        // VOP_GRF+0x8 bit[1:1]=1: enable hdmi0 VOP path
        // mask = bit 1 = 0x2; val = 1 << 1 = 0x2
        hiword_w(VOP_GRF + 0x8, 0x0002, 0x0002);
    }

    /// `vop2_config_hdmi(base)` — ported from petabyt_vop2.c.
    unsafe fn vop2_config_hdmi() {
        // dsp_inface_en |= (2 << 2)  => hdmiedp0_mode = Enable & HDMI mode
        w_or(SYS + 0x28, 2 << 2);
        // dsp_inface_en |= (2 << 0x10) => hdmiedp0_port_sel = Video output 2
        w_or(SYS + 0x28, 2 << 0x10);
        // dsp_inface_ctrl |= (2 << 0x10) => hdmiedp0_dclk_sel = dclk N / 4
        w_or(SYS + 0x2C, 2 << 0x10);
        // dsp_inface_ctrl |= (1 << 0x12) => hdmiedp0_pix_clk_sel = dclk N / 2
        w_or(SYS + 0x2C, 1 << 0x12);
    }

    /// `config_post(m)` — VP2 (Post index 2). Timing driven by the EDID DisplayMode.
    unsafe fn config_post(m: &super::edid::DisplayMode) {
        const RGB101010: u32 = 0xf;
        const CORE_DCLK_DIV: u32 = 1 << 28;

        // clk_ctrl: VP core clock divider (Dclk_core = dclk/4), feeds the window pixel
        // fetch. Use petabyt's proven 0x2 — the prior 0x0E was an unverified tweak for
        // the (wrong) 277 MHz mode and likely under-fed the core, starving the window
        // FIFO -> valid sync but blank active area ("signal, no bands").
        w(POST2 + 0x0C, 0x02);
        // dsp_ctrl: OUT_MODE=RGB101010, hold STANDBY(bit31) through config. The VP is
        // taken out of standby LAST (in vop2_start_video, after cfg_done) per the BSP
        // vop2_crtc_atomic_enable order. NOTE bit28 is DSP_LUT_EN on RK3588 (NOT a core
        // divider) — removed; the core div lives only in clk_ctrl (=0x2).
        w(POST2 + 0x00, RGB101010 | (1u32 << 0x1f));

        // Timing from the DisplayMode. Encodings preserved from the prior hardcoded
        // block (verified to reproduce the old 1920x2160 values):
        //   0x48 dsp_htotal_hs_end = (htotal<<16) | hsync_len
        //   0x4C dsp_hact_st_end   = (hact_st<<16) | hact_end   (hact_st = htotal-hs_start)
        //   0x54 dsp_vact_st_end   = (vact_st<<16) | vact_end
        //   0x50 dsp_vtotal_vs_end = (vtotal<<16) | vsync_len
        //   0x34/0x38 POST_DSP_HACT/VACT_INFO mirror 0x4C/0x54 (must match the raster).
        let hsync_len = m.hs_end - m.hs_start;
        let hact_st = m.htotal - m.hs_start;
        let hact_end = hact_st + m.hact;
        let vsync_len = m.vs_end - m.vs_start;
        let vact_st = m.vtotal - m.vs_start;
        let vact_end = vact_st + m.vact;
        w(POST2 + 0x48, (m.htotal << 16) | hsync_len);
        w(POST2 + 0x4C, (hact_st << 16) | hact_end);
        w(POST2 + 0x54, (vact_st << 16) | vact_end);
        w(POST2 + 0x50, (m.vtotal << 16) | vsync_len);
        w(POST2 + 0x04, 0x0); // dual_display_ctrl
        w(POST2 + 0x2C, 0x0000_03FF); // dsp_bg = blue probe (valid 10:10:10, B=0x3FF). If
                                      // the active region renders, it shows blue where no
                                      // opaque window covers it. (0x3FFFFFFF was invalid.)
        w(POST2 + 0x40, 0x0); // scl_ctrl
                              // VP_PRE_SCAN_HTIMING — THE 4K active-render fix. BSP vop2_post_config:
                              //   pre_scan_dly = bg_dly + (hdisplay>>1) - 1   (VP2 bg_dly=pre_scan_max_dly=52)
                              // The old hardcoded 0x3f3=1011 is the 1920-wide value (52+960-1); for 3840 it must
                              // be 52+1920-1=1971=0x7B3. With the pre-scan set for half the width, the post engine
                              // never opens the active window at 4K -> black active region (sync still valid).
        let pre_scan_dly = 52 + (m.hact >> 1) - 1;
        w(POST2 + 0x30, (pre_scan_dly << 16) | hsync_len);
        super::uart::puts("VP2 pre_scan_dly=");
        super::edid::put_dec(pre_scan_dly);
        super::uart::puts(" (4K expect 1971)\n");
        w(POST2 + 0x34, (hact_st << 16) | hact_end); // POST_DSP_HACT_INFO
        w(POST2 + 0x38, (vact_st << 16) | vact_end); // POST_DSP_VACT_INFO
        w(POST2 + 0x3C, 0x1000_1000); // POST_SCL_FACTOR: identity (no post-scaling)

        uart::puts("VOP2 post timing: htotal=");
        super::edid::put_dec(m.htotal);
        uart::puts(" hact_st=");
        super::edid::put_dec(hact_st);
        uart::puts(" hact_end=");
        super::edid::put_dec(hact_end);
        uart::puts(" vtotal=");
        super::edid::put_dec(m.vtotal);
        uart::puts(" vact_st=");
        super::edid::put_dec(vact_st);
        uart::puts(" vact_end=");
        super::edid::put_dec(vact_end);
        uart::putc(b'\n');
    }

    /// `vop2_setup_display` — calls config_post then sets line_flag2.
    unsafe fn vop2_setup_display(m: &super::edid::DisplayMode) {
        config_post(m);
        // sys.line_flag2 = 0x462  (line flag mode of video output 2)
        w(SYS + 0x78, 0x462);
    }

    /// `config_smart_layer(fb, m)` — Esmart2. Stride (vir) + active size from the mode.
    unsafe fn config_smart_layer(fb: usize, m: &super::edid::DisplayMode) {
        let width = m.hact;
        let height = m.vact;
        // region0_mst_ctl = 0 (disable while configuring)
        w(ESMART2 + 0x10, 0);
        // region0_scl_factor_yrgb = 0. For a 1:1 window (act==dsp) the BSP computes
        // SCALE_NONE -> scl mode bits 0 and factor 0; the factor is ignored by HW in
        // SCALE_NONE. (Not the invisibility cause — that was the OVL layer/port mux.)
        w(ESMART2 + 0x34, 0);
        // region0_scl_ctrl = 0x44: yrgb_h/v scl_mode = 0 (SCALE_NONE), only filter bits
        // set (ignored when mode=NONE). BSP-equivalent to 0x0 here.
        w(ESMART2 + 0x30, 0x44);
        // ctrl1 = 0xd0c0 (esmart_yrgb_rid=0xc, esmart_cbcr_rid=0xd)
        w(ESMART2 + 0x04, 0xd0c0);
        // region0_vir = width  (THE STRIDE: line pitch in pixels = framebuffer width)
        w(ESMART2 + 0x1C, width);
        // region0_act_info = ((height-1)<<16)|(width-1)
        w(ESMART2 + 0x20, ((height - 1) << 16) | (width - 1));
        // region0_dsp_info = same as act_info
        w(ESMART2 + 0x24, ((height - 1) << 16) | (width - 1));
        // region0_dsp_offset = 0
        w(ESMART2 + 0x28, 0);
        // region0_mst_yrgb = framebuffer address
        w(ESMART2 + 0x14, fb as u32);
        // ctrl0 = 4 (esmart_csc_mode=BT709_L, esmart_frm_resetn_en=Disable)
        w(ESMART2 + 0x00, 4);
        // region0_ctrl = 1 (window ENABLE; ARGB8888 format=0). Re-enabled after the
        // isolation test that proved the active-render bug was the pre_scan timing.
        w(ESMART2 + 0x10, 1);
    }

    /// `vop2_start_video` — U-Boot rockchip_vop2_enable order: write dsp_ctrl with STANDBY
    /// CLEARED into the shadow, THEN cfg_done so the SINGLE cfg_done atomically latches the
    /// standby-release together with ALL the post/window config. (dsp_ctrl is double-
    /// buffered — a standby-clear written AFTER cfg_done would never commit → no signal.)
    pub unsafe fn vop2_start_video() {
        // dsp_ctrl = OUT_MODE RGB101010 (0xf), STANDBY(bit31)=0 — into shadow.
        w(POST2 + 0x00, 0xf);
        // sys.reg_cfg_done = 0x48004 — latch VP2 config + the standby release together.
        w(SYS + 0x00, 0x4_8004);
    }

    /// Public entry point — mirrors petabyt's `rk3588_setup_video_hdmi0` sequence
    /// (minus CRU clock/PLL setup, which is Sub-project 3b).
    pub unsafe fn setup_hdmi_window(fb: usize, m: &super::edid::DisplayMode) {
        uart::puts("vop2_init ...\n");
        vop2_init();

        uart::puts("grf_route_hdmi0 ...\n");
        grf_route_hdmi0(m);

        uart::puts("vop2_config_hdmi ...\n");
        vop2_config_hdmi();

        uart::puts("vop2_setup_display (config_post + line_flag2) ...\n");
        vop2_setup_display(m);

        uart::puts("config_smart_layer ...\n");
        config_smart_layer(fb, m);

        // NOTE: vop2_start_video() (cfg_done + standby release) is deliberately NOT called
        // here. The VP must be taken out of standby only AFTER dclk_vp2 is live (set from
        // the locked PHY). Starting it clockless leaves the active datapath stuck (black
        // active, sync ok). Caller invokes vop2::vop2_start_video() after set_dclk_from_phy.
        uart::puts("VOP2 configured (standby held; start after dclk live)\n");
    }
}

// ============================================================================
// PART E: Samsung hdptx HDMI PHY — Sub-project 3b
//
// Sources: drivers/phy/rockchip/phy-rockchip-samsung-hdptx.c (mainline Linux)
//
// Register addressing rule (from HDPTX_REG macro in the driver):
//   CMN_REG(n)   = n * 4  (byte offset from PHY base 0xFED60000)
//   LNTOP_REG(n) = n * 4
//   LANE_REG(n)  = n * 4
// All PHY CMN/LANE/LNTOP writes are plain 32-bit (no hiword mask).
//
// GRF_HDPTX_CON0 @ 0xFD5E0000+0x00 — HIWORD-masked:
//   bit 7 = HDPTX_I_PLL_EN
//   bit 6 = HDPTX_I_BIAS_EN
//   bit 5 = HDPTX_I_BGR_EN
//   bit 0 = HDPTX_MODE_SEL  (0 = HDMI/TMDS, 1 = DP)
//
// GRF_HDPTX_STATUS @ 0xFD5E0000+0x80 (read-only):
//   bit 3 = HDPTX_O_PLL_LOCK_DONE
//   bit 2 = HDPTX_O_PHY_CLK_RDY
//   bit 1 = HDPTX_O_PHY_RDY
//   bit 0 = HDPTX_O_SB_RDY
//
// Reset registers (HIWORD-masked):
//   Main CRU SOFTRST_CON72 @ 0xFD7C0B20:
//     bit 5  = SRST_P_HDPTX0   (APB)
//     bit 12 = SRST_HDPTX0_ROPLL (CMN — driver calls this RST_CMN)
//     bit 14 = SRST_HDPTX0       (INIT)
//   PMU1CRU SOFTRST_CON3 @ 0xFD7F0A0C:
//     bit 11 = SRST_HDPTX0_INIT  (maps to driver RST_INIT)
//     bit 12 = SRST_HDPTX0_CMN   (maps to driver RST_CMN from PMU1CRU side)
//     bit 13 = SRST_HDPTX0_LANE
//
// NOTE: The driver uses a reset-controller framework.  In bare-metal we map
// the logical reset names to the actual CRU/PMU1CRU bits using the rk3588
// dtsi / TRM cross-reference.  The sequence is faithful to the driver order.
//
// 148.5 MHz ROPLL entry (from rk_hdptx_tmds_ropll_cfg[]):
//   { 148500000, mdiv=123, mdafc=123, pdiv=1, rdiv=1, sdiv=3,
//     sdm_en=1, sdm_deno=4, sdm_num_sign=0, sdm_num=3,
//     sdc_n=5, sdc_num=5, sdc_deno=16 }
//
// Resolved offsets for ROPLL config writes:
//   CMN_REG(0051) = 0x144  <- pms_mdiv (full byte)
//   CMN_REG(0055) = 0x154  <- pms_mdiv_afc (full byte)
//   CMN_REG(0059) = 0x164  <- (pms_pdiv<<4)|pms_refdiv
//   CMN_REG(005a) = 0x168  <- pms_sdiv<<4
//   CMN_REG(005e) = 0x178  <- sdm_en at bit6 (RMW; mask=0x40)
//   CMN_REG(0060) = 0x180  <- sdm_deno (full byte)
//   CMN_REG(0064) = 0x190  <- sdm_num_sign at bit3 (RMW; mask=0x08)
//   CMN_REG(0065) = 0x194  <- sdm_num (full byte)
//   CMN_REG(0069) = 0x1a4  <- sdc_n at bits[2:0] (RMW; mask=0x07)
//   CMN_REG(006c) = 0x1b0  <- sdc_num (full byte, bits[5:0])
//   CMN_REG(0070) = 0x1c0  <- sdc_deno (full byte, bits[5:0])
//   CMN_REG(0086) = 0x218  <- PLL_PCG_POSTDIV_SEL[7:4]=sdiv, CLK_SEL[3:1]=0 (8bpc), CLK_EN[0]=1
// ============================================================================
mod hdptx {
    use super::rd32;

    // ---- Base addresses ----
    const PHY_BASE: usize = 0xFED6_0000; // Samsung hdptx PHY MMIO
    const PHY_GRF: usize = 0xFD5E_0000; // GRF_HDPTX0 base

    // GRF offsets (from driver #defines)
    const GRF_CON0: usize = PHY_GRF + 0x00; // GRF_HDPTX_CON0
    const GRF_STATUS: usize = PHY_GRF + 0x80; // GRF_HDPTX_STATUS

    // GRF_HDPTX_CON0 bit positions (HDPTX_I_* macros from driver)
    const PLL_EN_BIT: u32 = 7;
    const BIAS_EN_BIT: u32 = 6;
    const BGR_EN_BIT: u32 = 5;
    const MODE_SEL_BIT: u32 = 0; // 0=HDMI/TMDS, 1=DP

    // GRF_HDPTX_STATUS bit positions (HDPTX_O_* macros from driver)
    const PLL_LOCK_DONE_BIT: u32 = 3;
    const PHY_CLK_RDY_BIT: u32 = 2;
    const PHY_RDY_BIT: u32 = 1;

    // CRU/PMU1CRU reset registers
    const CRU_SOFTRST72: usize = 0xFD7C_0B20; // Main CRU SOFTRST_CON72
    const PMU1CRU_SOFTRST3: usize = 0xFD7F_0A0C; // PMU1CRU SOFTRST_CON3

    // CRU SOFTRST_CON72 bit positions (HIWORD-masked)
    const SRST_P_HDPTX0_BIT: u32 = 5; // APB reset
    const SRST_HDPTX0_ROPLL_BIT: u32 = 12; // CMN/ROPLL reset (RST_CMN in driver)
    const SRST_HDPTX0_BIT: u32 = 14; // Full reset (maps to RST_INIT in CRU)

    // PMU1CRU SOFTRST_CON3 bit positions (HIWORD-masked)
    const PMU_SRST_HDPTX0_INIT_BIT: u32 = 11; // RST_INIT
    const PMU_SRST_HDPTX0_CMN_BIT: u32 = 12; // RST_CMN (secondary)
    const PMU_SRST_HDPTX0_LANE_BIT: u32 = 13; // RST_LANE

    // dclk_vp2 mux
    const CLKSEL_CON112: usize = 0xFD7C_04C0;

    // ---- Register helpers ----

    /// Plain 32-bit write to PHY CMN/LANE/LNTOP register (no hiword masking).
    #[inline]
    unsafe fn phy_w(offset: usize, v: u32) {
        ((PHY_BASE + offset) as *mut u32).write_volatile(v);
    }

    /// Plain 32-bit read from PHY register.
    #[inline]
    unsafe fn phy_r(offset: usize) -> u32 {
        ((PHY_BASE + offset) as *const u32).read_volatile()
    }

    /// Read-modify-write a PHY register: clear bits in `mask`, set bits in `val`.
    /// Used where the driver calls regmap_update_bits().
    #[inline]
    unsafe fn phy_rmw(offset: usize, mask: u32, val: u32) {
        let old = phy_r(offset);
        phy_w(offset, (old & !mask) | (val & mask));
    }

    /// HIWORD-masked write (Rockchip CRU/GRF convention):
    ///   assert bit n   = (1<<(n+16)) | (1<<n)
    ///   deassert bit n = (1<<(n+16))
    #[inline]
    unsafe fn hw_w(addr: usize, v: u32) {
        (addr as *mut u32).write_volatile(v);
    }

    /// Assert (drive high / set = 1) a single bit in a HIWORD register.
    #[inline]
    unsafe fn hw_set(addr: usize, bit: u32) {
        hw_w(addr, (1u32 << (bit + 16)) | (1u32 << bit));
    }

    /// Deassert (drive low / clear = 0) a single bit in a HIWORD register.
    #[inline]
    unsafe fn hw_clr(addr: usize, bit: u32) {
        hw_w(addr, 1u32 << (bit + 16));
    }

    // ---- Delay helper ----

    /// Busy-wait approximately `us` microseconds.
    /// No hardware timer available; spin ~300 iterations per µs (conservative).
    pub fn udelay(us: u32) {
        let iters = us as usize * 300;
        for _ in 0..iters {
            core::hint::spin_loop();
        }
    }

    // ============================================================
    // Init tables — transcribed verbatim from the driver source.
    // CMN_REG(n) = n*4, LNTOP_REG(n) = n*4, LANE_REG(n) = n*4.
    // Each entry: (byte_offset, value).
    // ============================================================

    // rk_hdptx_common_cmn_init_seq[] — 67 entries
    #[rustfmt::skip]
    const COMMON_CMN_INIT: &[(usize, u8)] = &[
        (0x0009*4, 0x0c), (0x000a*4, 0x83), (0x000b*4, 0x06), (0x000c*4, 0x20),
        (0x000d*4, 0xb8), (0x000e*4, 0x0f), (0x000f*4, 0x0f), (0x0010*4, 0x04),
        (0x0012*4, 0x26), (0x0013*4, 0x22), (0x0014*4, 0x24), (0x0015*4, 0x77),
        (0x0016*4, 0x08), (0x0018*4, 0x04), (0x0019*4, 0x48), (0x001a*4, 0x01),
        (0x001b*4, 0x00), (0x001c*4, 0x01), (0x001d*4, 0x64), (0x001f*4, 0x00),
        (0x0029*4, 0x01), (0x0035*4, 0x00), (0x0038*4, 0x00), (0x0039*4, 0x00),
        (0x003a*4, 0x00), (0x003b*4, 0x00), (0x003c*4, 0x80), (0x003e*4, 0x0c),
        (0x003f*4, 0x83), (0x0040*4, 0x06), (0x0041*4, 0x20), (0x0043*4, 0x00),
        (0x0044*4, 0x46), (0x0045*4, 0x24), (0x0047*4, 0x00), (0x0049*4, 0xfa),
        (0x004a*4, 0x08), (0x004b*4, 0x00), (0x004c*4, 0x01), (0x004d*4, 0x64),
        (0x004f*4, 0x00), (0x0050*4, 0x00), (0x005f*4, 0x01), (0x0075*4, 0x20),
        (0x0076*4, 0x30), (0x0077*4, 0x08), (0x0078*4, 0x0c), (0x0079*4, 0x00),
        (0x007b*4, 0x00), (0x007c*4, 0x00), (0x007d*4, 0x00), (0x007e*4, 0x00),
        (0x007f*4, 0x00), (0x0080*4, 0x00), (0x0082*4, 0x04), (0x0083*4, 0x24),
        (0x0084*4, 0x20), (0x0085*4, 0x03), (0x008a*4, 0x55), (0x008b*4, 0x25),
        (0x008c*4, 0x2c), (0x008d*4, 0x22), (0x008e*4, 0x14), (0x008f*4, 0x20),
        (0x0090*4, 0x00), (0x0091*4, 0x00), (0x0092*4, 0x00), (0x0093*4, 0x00),
        (0x009a*4, 0x11),
    ]; // 67 entries

    // rk_hdptx_tmds_cmn_init_seq[] — 43 entries
    #[rustfmt::skip]
    const TMDS_CMN_INIT: &[(usize, u8)] = &[
        (0x0008*4, 0x00), (0x0011*4, 0x01), (0x0017*4, 0x20), (0x001e*4, 0x14),
        (0x0020*4, 0x00), (0x0021*4, 0x00), (0x0022*4, 0x11), (0x0023*4, 0x00),
        (0x0024*4, 0x00), (0x0025*4, 0x53), (0x0026*4, 0x00), (0x0027*4, 0x00),
        (0x0028*4, 0x01), (0x002a*4, 0x00), (0x002b*4, 0x00), (0x002c*4, 0x00),
        (0x002d*4, 0x00), (0x002e*4, 0x04), (0x002f*4, 0x00), (0x0030*4, 0x20),
        (0x0031*4, 0x30), (0x0032*4, 0x0b), (0x0033*4, 0x23), (0x0034*4, 0x00),
        (0x003d*4, 0x40), (0x0042*4, 0x78), (0x0046*4, 0xdd), (0x0048*4, 0x11),
        (0x004e*4, 0x34), (0x005c*4, 0x25), (0x005d*4, 0x0c), (0x005e*4, 0x4f),
        (0x006b*4, 0x04), (0x0073*4, 0x30), (0x0074*4, 0x04), (0x0081*4, 0x01),
        (0x0086*4, 0x01), (0x0087*4, 0x04), (0x0089*4, 0x00), (0x0095*4, 0x00),
        (0x0097*4, 0x02), (0x0099*4, 0x04), (0x009b*4, 0x00),
    ]; // 43 entries

    // rk_hdptx_common_sb_init_seq[] — 4 entries (SB_REG(n) = n*4)
    // Called at the start of rk_hdptx_tmds_ropll_mode_config()
    #[rustfmt::skip]
    const COMMON_SB_INIT: &[(usize, u8)] = &[
        (0x0114*4, 0x00), (0x0115*4, 0x00), (0x0116*4, 0x00), (0x0117*4, 0x00),
    ]; // 4 entries

    // rk_hdptx_common_lane_init_seq[] — 52 entries (LANE_REG(n) = n*4)
    #[rustfmt::skip]
    const COMMON_LANE_INIT: &[(usize, u8)] = &[
        (0x0303*4, 0x0c), (0x0307*4, 0x20), (0x030a*4, 0x17), (0x030b*4, 0x77),
        (0x030c*4, 0x77), (0x030d*4, 0x77), (0x030e*4, 0x38), (0x0310*4, 0x03),
        (0x0311*4, 0x0f), (0x0316*4, 0x02), (0x031b*4, 0x01), (0x031f*4, 0x15),
        (0x0320*4, 0xa0),
        (0x0403*4, 0x0c), (0x0407*4, 0x20), (0x040a*4, 0x17), (0x040b*4, 0x77),
        (0x040c*4, 0x77), (0x040d*4, 0x77), (0x040e*4, 0x38), (0x0410*4, 0x03),
        (0x0411*4, 0x0f), (0x0416*4, 0x02), (0x041b*4, 0x01), (0x041f*4, 0x15),
        (0x0420*4, 0xa0),
        (0x0503*4, 0x0c), (0x0507*4, 0x20), (0x050a*4, 0x17), (0x050b*4, 0x77),
        (0x050c*4, 0x77), (0x050d*4, 0x77), (0x050e*4, 0x38), (0x0510*4, 0x03),
        (0x0511*4, 0x0f), (0x0516*4, 0x02), (0x051b*4, 0x01), (0x051f*4, 0x15),
        (0x0520*4, 0xa0),
        (0x0603*4, 0x0c), (0x0607*4, 0x20), (0x060a*4, 0x17), (0x060b*4, 0x77),
        (0x060c*4, 0x77), (0x060d*4, 0x77), (0x060e*4, 0x38), (0x0610*4, 0x03),
        (0x0611*4, 0x0f), (0x0616*4, 0x02), (0x061b*4, 0x01), (0x061f*4, 0x15),
        (0x0620*4, 0xa0),
    ]; // 52 entries

    // rk_hdptx_tmds_lane_init_seq[] — 20 entries
    #[rustfmt::skip]
    const TMDS_LANE_INIT: &[(usize, u8)] = &[
        (0x0312*4, 0x00), (0x0412*4, 0x00), (0x0512*4, 0x00), (0x0612*4, 0x00),
        (0x0303*4, 0x2f), (0x0403*4, 0x2f), (0x0503*4, 0x2f), (0x0603*4, 0x2f),
        (0x0305*4, 0x03), (0x0405*4, 0x03), (0x0505*4, 0x03), (0x0605*4, 0x03),
        (0x0306*4, 0x1c), (0x0406*4, 0x1c), (0x0506*4, 0x1c), (0x0606*4, 0x1c),
        (0x031e*4, 0x02), (0x041e*4, 0x02), (0x051e*4, 0x02), (0x061e*4, 0x0a),
    ]; // 20 entries

    // rk_hdptx_tmds_lntop_lowbr_seq[] — 5 entries (LNTOP_REG(n) = n*4)
    // Used when rate <= HDMI14_MAX_RATE (340 MHz); 148.5 MHz qualifies.
    #[rustfmt::skip]
    const TMDS_LNTOP_LOWBR: &[(usize, u8)] = &[
        (0x0201*4, 0x07),
        (0x0202*4, 0xc1),
        (0x0203*4, 0xf0),
        (0x0204*4, 0x7c),
        (0x0205*4, 0x1f),
    ]; // 5 entries

    // rk_hdptx_tmds_lntop_highbr_seq[] — used when rate > HDMI14_MAX_RATE (340 MHz),
    // e.g. 594 MHz 4K60 (linux-hdptx.c:701).
    #[rustfmt::skip]
    const TMDS_LNTOP_HIGHBR: &[(usize, u8)] = &[
        (0x0201*4, 0x00),
        (0x0202*4, 0x00),
        (0x0203*4, 0x0f),
        (0x0204*4, 0xff),
        (0x0205*4, 0xff),
    ]; // 5 entries

    /// Write a table of (byte_offset_from_PHY_base, u8_value) pairs.
    unsafe fn write_table(table: &[(usize, u8)]) {
        for &(off, val) in table {
            phy_w(off, val as u32);
        }
    }

    // ============================================================
    // Generic ROPLL configuration — supports ALL standard resolutions.
    //
    // Ported from linux-hdptx.c `rk_hdptx_tmds_ropll_cfg[]` + the apply sequence
    // `rk_hdptx_tmds_ropll_cmn_config()`. Each entry is the Samsung hdptx ROPLL
    // divider set for one TMDS character rate (= pixel clock for 8bpc RGB).
    // `init()` picks the nearest entry to the requested pixel clock, so any mode
    // the sink advertises (640x480 .. 4K60) locks with no per-rate code.
    //
    // Field -> CMN_REG byte (byte offset = reg * 4):
    //   mdiv 0x51, mdiv_afc 0x55, (pdiv<<4|refdiv) 0x59, sdiv<<4 0x5a,
    //   sdm_en bit6 0x5e (+clear low nibble 0x5e when disabled), num_sign bit3 0x64,
    //   sdm_deno 0x60, sdm_num 0x65, sdc_n[2:0] 0x69, sdc_num 0x6c, sdc_deno 0x70,
    //   0x86 = (sdiv<<4) | CLK_EN  (CLK_SEL[3:1]=0 for 8bpc).
    // ============================================================
    struct RopllCfg {
        rate_khz: u32,
        mdiv: u8,
        mdiv_afc: u8,
        pdiv: u8,
        refdiv: u8,
        sdiv: u8,
        sdm_en: u8,
        sdm_deno: u8,
        sdm_num_sign: u8,
        sdm_num: u8,
        sdc_n: u8,
        sdc_num: u8,
        sdc_deno: u8,
    }

    #[rustfmt::skip]
    const ROPLL_TABLE: &[RopllCfg] = &[
        // rate, mdiv, mdafc, pdiv, rdiv, sdiv, en, deno, nsig, num, sdc_n, sdc_num, sdc_deno
        RopllCfg{rate_khz:594000, mdiv:124, mdiv_afc:124, pdiv:1, refdiv:1, sdiv:0,  sdm_en:1, sdm_deno:62,  sdm_num_sign:1, sdm_num:16, sdc_n:5, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:461101, mdiv:97,  mdiv_afc:97,  pdiv:1, refdiv:1, sdiv:0,  sdm_en:1, sdm_deno:71,  sdm_num_sign:1, sdm_num:53, sdc_n:2, sdc_num:6,  sdc_deno:35},
        RopllCfg{rate_khz:371250, mdiv:155, mdiv_afc:155, pdiv:1, refdiv:1, sdiv:1,  sdm_en:1, sdm_deno:62,  sdm_num_sign:1, sdm_num:16, sdc_n:5, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:297000, mdiv:124, mdiv_afc:124, pdiv:1, refdiv:1, sdiv:1,  sdm_en:1, sdm_deno:62,  sdm_num_sign:1, sdm_num:16, sdc_n:5, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:277250, mdiv:116, mdiv_afc:116, pdiv:1, refdiv:1, sdiv:1,  sdm_en:1, sdm_deno:45,  sdm_num_sign:1, sdm_num:23, sdc_n:5, sdc_num:4,  sdc_deno:15}, // custom (1920x2160 panel)
        RopllCfg{rate_khz:185625, mdiv:155, mdiv_afc:155, pdiv:1, refdiv:1, sdiv:3,  sdm_en:1, sdm_deno:62,  sdm_num_sign:1, sdm_num:16, sdc_n:5, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:162000, mdiv:135, mdiv_afc:135, pdiv:1, refdiv:1, sdiv:3,  sdm_en:0, sdm_deno:4,   sdm_num_sign:0, sdm_num:3,  sdc_n:5, sdc_num:5,  sdc_deno:16},
        RopllCfg{rate_khz:154000, mdiv:193, mdiv_afc:193, pdiv:1, refdiv:1, sdiv:5,  sdm_en:1, sdm_deno:193, sdm_num_sign:1, sdm_num:32, sdc_n:2, sdc_num:1,  sdc_deno:1},
        RopllCfg{rate_khz:148500, mdiv:123, mdiv_afc:123, pdiv:1, refdiv:1, sdiv:3,  sdm_en:1, sdm_deno:4,   sdm_num_sign:0, sdm_num:3,  sdc_n:5, sdc_num:5,  sdc_deno:16},
        RopllCfg{rate_khz:146250, mdiv:122, mdiv_afc:122, pdiv:1, refdiv:1, sdiv:3,  sdm_en:1, sdm_deno:244, sdm_num_sign:1, sdm_num:16, sdc_n:2, sdc_num:1,  sdc_deno:1},
        RopllCfg{rate_khz:119000, mdiv:149, mdiv_afc:149, pdiv:1, refdiv:1, sdiv:5,  sdm_en:1, sdm_deno:149, sdm_num_sign:1, sdm_num:16, sdc_n:2, sdc_num:1,  sdc_deno:1},
        RopllCfg{rate_khz:108000, mdiv:135, mdiv_afc:135, pdiv:1, refdiv:1, sdiv:5,  sdm_en:0, sdm_deno:9,   sdm_num_sign:0, sdm_num:5,  sdc_n:0, sdc_num:20, sdc_deno:24},
        RopllCfg{rate_khz:106500, mdiv:89,  mdiv_afc:89,  pdiv:1, refdiv:1, sdiv:3,  sdm_en:1, sdm_deno:89,  sdm_num_sign:1, sdm_num:16, sdc_n:1, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:92812,  mdiv:155, mdiv_afc:155, pdiv:1, refdiv:1, sdiv:7,  sdm_en:1, sdm_deno:62,  sdm_num_sign:1, sdm_num:16, sdc_n:5, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:85500,  mdiv:214, mdiv_afc:214, pdiv:1, refdiv:1, sdiv:11, sdm_en:1, sdm_deno:214, sdm_num_sign:1, sdm_num:16, sdc_n:2, sdc_num:1,  sdc_deno:1},
        RopllCfg{rate_khz:83500,  mdiv:105, mdiv_afc:105, pdiv:1, refdiv:1, sdiv:5,  sdm_en:1, sdm_deno:42,  sdm_num_sign:1, sdm_num:16, sdc_n:1, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:74250,  mdiv:124, mdiv_afc:124, pdiv:1, refdiv:1, sdiv:7,  sdm_en:1, sdm_deno:62,  sdm_num_sign:1, sdm_num:16, sdc_n:5, sdc_num:0,  sdc_deno:1},
        RopllCfg{rate_khz:65000,  mdiv:162, mdiv_afc:162, pdiv:1, refdiv:1, sdiv:11, sdm_en:1, sdm_deno:54,  sdm_num_sign:0, sdm_num:16, sdc_n:4, sdc_num:1,  sdc_deno:1},
        RopllCfg{rate_khz:50250,  mdiv:84,  mdiv_afc:84,  pdiv:1, refdiv:1, sdiv:7,  sdm_en:1, sdm_deno:11,  sdm_num_sign:1, sdm_num:4,  sdc_n:5, sdc_num:4,  sdc_deno:11},
        RopllCfg{rate_khz:40000,  mdiv:100, mdiv_afc:100, pdiv:1, refdiv:1, sdiv:11, sdm_en:0, sdm_deno:9,   sdm_num_sign:0, sdm_num:5,  sdc_n:0, sdc_num:20, sdc_deno:24},
        RopllCfg{rate_khz:33750,  mdiv:112, mdiv_afc:112, pdiv:1, refdiv:1, sdiv:15, sdm_en:1, sdm_deno:2,   sdm_num_sign:0, sdm_num:1,  sdc_n:5, sdc_num:1,  sdc_deno:1},
        RopllCfg{rate_khz:27000,  mdiv:90,  mdiv_afc:90,  pdiv:1, refdiv:1, sdiv:15, sdm_en:0, sdm_deno:9,   sdm_num_sign:0, sdm_num:5,  sdc_n:0, sdc_num:20, sdc_deno:24},
        RopllCfg{rate_khz:25175,  mdiv:84,  mdiv_afc:84,  pdiv:1, refdiv:1, sdiv:15, sdm_en:1, sdm_deno:168, sdm_num_sign:1, sdm_num:16, sdc_n:4, sdc_num:1,  sdc_deno:1},
    ];

    /// Pick the table entry whose rate is nearest the requested pixel clock (kHz).
    /// EDID stores pixel clocks in 10 kHz units, so an exact match is normal for
    /// the common modes; nearest covers the few fractional-rate entries.
    fn ropll_lookup(rate_khz: u32) -> &'static RopllCfg {
        let mut best = &ROPLL_TABLE[0];
        let mut best_d = u32::MAX;
        for c in ROPLL_TABLE {
            let d = if c.rate_khz > rate_khz {
                c.rate_khz - rate_khz
            } else {
                rate_khz - c.rate_khz
            };
            if d < best_d {
                best_d = d;
                best = c;
            }
        }
        best
    }

    /// Apply a ROPLL divider set — the rate-specific half of
    /// `rk_hdptx_tmds_ropll_cmn_config()`. The CMN init sequences run before this
    /// (in `init()`); this writes only the per-rate PMS/SDM/SDC dividers.
    unsafe fn write_ropll(c: &RopllCfg) {
        phy_w(0x0051 * 4, c.mdiv as u32);
        phy_w(0x0055 * 4, c.mdiv_afc as u32);
        phy_w(0x0059 * 4, ((c.pdiv as u32) << 4) | c.refdiv as u32);
        phy_w(0x005a * 4, (c.sdiv as u32) << 4);
        phy_rmw(0x005e * 4, 0x40, (c.sdm_en as u32) << 6); // ROPLL_SDM_EN
        if c.sdm_en == 0 {
            // mainline: when SDM is disabled, also clear CMN_REG(005e) low nibble.
            phy_rmw(0x005e * 4, 0x0f, 0);
        }
        phy_rmw(0x0064 * 4, 0x08, (c.sdm_num_sign as u32) << 3); // SDM_NUM_SIGN
        phy_w(0x0060 * 4, c.sdm_deno as u32);
        phy_w(0x0065 * 4, c.sdm_num as u32);
        phy_rmw(0x0069 * 4, 0x07, c.sdc_n as u32); // SDC_N[2:0]
        phy_w(0x006c * 4, c.sdc_num as u32);
        phy_w(0x0070 * 4, c.sdc_deno as u32);
        // CMN_REG(0086): POSTDIV_SEL[7:4]=sdiv, CLK_SEL[3:1]=0 (8bpc), CLK_EN[0]=1.
        phy_rmw(0x0086 * 4, 0xFF, ((c.sdiv as u32) << 4) | 1u32);
    }

    // ============================================================
    // Public API
    // ============================================================

    /// Full hdptx HDMI PHY bring-up at the given pixel clock (kHz). Selects the ROPLL
    /// config + lane sequence by rate: 594 MHz (4K60, HIGHBR lanes) vs <=340 MHz.
    ///
    /// Mirrors the driver sequence:
    ///   rk_hdptx_pre_power_up()        → reset + GRF clear
    ///   rk_hdptx_tmds_ropll_cmn_config() → CMN init + ROPLL rate
    ///   rk_hdptx_post_enable_pll()      → BIAS/BGR/PLL enable, deassert INIT/CMN, poll CLK_RDY
    ///   rk_hdptx_tmds_ropll_mode_config() → SB + LNTOP + LANE init
    ///   rk_hdptx_post_enable_lane()     → deassert LANE, poll PHY_RDY+PLL_LOCK_DONE
    ///
    /// Returns true if PLL_LOCK_DONE=1 and PHY_RDY=1.
    pub unsafe fn init(rate_khz: u32) -> bool {
        // ----------------------------------------------------------------
        // Step 1: rk_hdptx_pre_power_up()
        // Assert all resets, then immediately deassert APB (RST_APB).
        // ----------------------------------------------------------------

        // Assert APB reset (CRU SOFTRST_CON72 bit5)
        hw_set(CRU_SOFTRST72, SRST_P_HDPTX0_BIT);
        udelay(20);
        // Deassert APB reset
        hw_clr(CRU_SOFTRST72, SRST_P_HDPTX0_BIT);

        // Assert INIT, CMN, LANE resets
        // PMU1CRU handles INIT/CMN/LANE
        hw_set(PMU1CRU_SOFTRST3, PMU_SRST_HDPTX0_INIT_BIT);
        hw_set(PMU1CRU_SOFTRST3, PMU_SRST_HDPTX0_CMN_BIT);
        hw_set(PMU1CRU_SOFTRST3, PMU_SRST_HDPTX0_LANE_BIT);

        // Clear PLL_EN, BIAS_EN, BGR_EN in GRF_HDPTX_CON0 (HIWORD: write enable-bits high, data-bits 0)
        // Also clear MODE_SEL (bit0) = 0 (HDMI/TMDS mode)
        hw_w(
            GRF_CON0,
            ((1u32 << PLL_EN_BIT)
                | (1u32 << BIAS_EN_BIT)
                | (1u32 << BGR_EN_BIT)
                | (1u32 << MODE_SEL_BIT))
                << 16,
        );

        udelay(5);

        // ----------------------------------------------------------------
        // Step 2: LC_REF_CLK_SEL clear (driver: regmap_write grf, GRF_HDPTX_CON0, LC_REF_CLK_SEL<<16)
        // LC_REF_CLK_SEL = BIT(11); clear it (HIWORD: enable=1<<(11+16), data=0)
        hw_w(GRF_CON0, 1u32 << (11 + 16));

        // ----------------------------------------------------------------
        // Step 3: Write common CMN init table (rk_hdptx_common_cmn_init_seq)
        // ----------------------------------------------------------------
        write_table(COMMON_CMN_INIT);

        // ----------------------------------------------------------------
        // Step 4: Write TMDS CMN init table (rk_hdptx_tmds_cmn_init_seq)
        // ----------------------------------------------------------------
        write_table(TMDS_CMN_INIT);

        // ----------------------------------------------------------------
        // Step 5: Write ROPLL rate configuration — table-driven (all resolutions).
        // ----------------------------------------------------------------
        let cfg = ropll_lookup(rate_khz);
        write_ropll(cfg);
        super::uart::puts("hdptx: ROPLL table rate=");
        super::edid::put_dec(cfg.rate_khz);
        super::uart::puts(" kHz (pixclk=");
        super::edid::put_dec(rate_khz);
        super::uart::puts(" kHz)\n");

        // ----------------------------------------------------------------
        // Step 6: rk_hdptx_post_enable_pll()
        // Enable BIAS + BGR, deassert INIT, enable PLL, deassert CMN,
        // then poll for PHY_CLK_RDY.
        // ----------------------------------------------------------------

        // Enable BIAS_EN and BGR_EN in GRF_HDPTX_CON0
        hw_set(GRF_CON0, BIAS_EN_BIT);
        hw_set(GRF_CON0, BGR_EN_BIT);
        udelay(10);

        // Deassert RST_INIT (PMU1CRU bit11)
        hw_clr(PMU1CRU_SOFTRST3, PMU_SRST_HDPTX0_INIT_BIT);
        udelay(10);

        // Enable PLL_EN in GRF_HDPTX_CON0
        hw_set(GRF_CON0, PLL_EN_BIT);
        udelay(10);

        // Deassert RST_CMN (PMU1CRU bit12)
        hw_clr(PMU1CRU_SOFTRST3, PMU_SRST_HDPTX0_CMN_BIT);

        // Poll for PHY_CLK_RDY (GRF_HDPTX_STATUS bit2), timeout ~400 µs
        let mut clk_rdy = false;
        for _ in 0..20u32 {
            udelay(20);
            if rd32(GRF_STATUS) & (1 << PHY_CLK_RDY_BIT) != 0 {
                clk_rdy = true;
                break;
            }
        }
        if !clk_rdy {
            super::uart::puts("hdptx: PHY_CLK_RDY timeout\n");
            return false;
        }
        super::uart::puts("hdptx: PHY_CLK_RDY\n");

        // ----------------------------------------------------------------
        // Step 7: rk_hdptx_tmds_ropll_mode_config()
        // Write SB init, LNTOP_REG(0200)=0x06, lowbr LNTOP seq,
        // LNTOP_REG(0206)=0x07, common lane init, TMDS lane init.
        // ----------------------------------------------------------------

        // SB init (rk_hdptx_common_sb_init_seq)
        write_table(COMMON_SB_INIT);

        // LNTOP_REG(0200) = 0x06
        phy_w(0x0200 * 4, 0x06);

        // LNTOP sequence: HIGHBR for >340 MHz (4K60), else low bit-rate (<=340 MHz).
        if rate_khz > 340_000 {
            write_table(TMDS_LNTOP_HIGHBR);
        } else {
            write_table(TMDS_LNTOP_LOWBR);
        }

        // LNTOP_REG(0206) = 0x07
        phy_w(0x0206 * 4, 0x07);

        // Common lane init
        write_table(COMMON_LANE_INIT);

        // TMDS lane init
        write_table(TMDS_LANE_INIT);

        // ----------------------------------------------------------------
        // Step 8: rk_hdptx_post_enable_lane()
        // Deassert RST_LANE, write LNTOP_REG(0207)=0x0f (TMDS, not FRL),
        // poll for PHY_RDY AND PLL_LOCK_DONE.
        // ----------------------------------------------------------------

        // Deassert RST_LANE (PMU1CRU bit13)
        hw_clr(PMU1CRU_SOFTRST3, PMU_SRST_HDPTX0_LANE_BIT);

        // Re-assert BIAS_EN + BGR_EN (driver does this again in post_enable_lane)
        hw_set(GRF_CON0, BIAS_EN_BIT);
        hw_set(GRF_CON0, BGR_EN_BIT);

        // LNTOP_REG(0207) = 0x0f (TMDS 4-lane mode)
        phy_w(0x0207 * 4, 0x0f);

        // Poll for PHY_RDY (bit1) AND PLL_LOCK_DONE (bit3), timeout ~500 ms
        // Driver uses: poll_timeout(100 µs interval, 5000 µs total)
        let mut locked = false;
        for _ in 0..5000u32 {
            udelay(100);
            let status = rd32(GRF_STATUS);
            if (status & (1 << PHY_RDY_BIT)) != 0 && (status & (1 << PLL_LOCK_DONE_BIT)) != 0 {
                locked = true;
                break;
            }
        }

        locked
    }

    /// Switch dclk_vp2 source to clk_hdmiphy_pixel0 (from the now-locked PHY).
    /// CLKSEL_CON112 @ 0xFD7C04C0, bits[12:11] = 01b selects clk_hdmiphy_pixel0.
    /// Written as HIWORD: mask bits[12:11] in upper half, data bits[12:11]=01 in lower half.
    pub unsafe fn set_dclk_from_phy() {
        // bits[12:11]: write-enable = 0x3<<(11+16), data = 0x1<<11
        hw_w(CLKSEL_CON112, (0x3u32 << (11 + 16)) | (0x1u32 << 11));
    }
}

// ============================================================================
// PART F: dw-hdmi-qp HDMI TX controller — Sub-project 3b-TX
//
// Sources:
//   drivers/gpu/drm/bridge/synopsys/dw-hdmi-qp.c  (atomic_enable + infoframe)
//   drivers/gpu/drm/bridge/synopsys/dw-hdmi-qp.h  (register offsets + bit masks)
//   drivers/gpu/drm/rockchip/dw_hdmi_qp-rockchip.c (GRF writes + FRL GPIO)
//
// Controller base: 0xFDE80000 (from rk3588-base.dtsi reg = <0x0 0xfde80000 ...>)
// Register map: byte-addressed 32-bit (plain MMIO reads/writes, no stride).
//
// GRF bases (from DTS):
//   sys_grf   @ 0xFD58C000  →  SOC_CON7  at +0x031C = 0xFD58C31C
//   vo1_grf   @ 0xFD5A8000  →  CON3      at +0x000C = 0xFD5A800C
//                            →  CON9      at +0x0024 = 0xFD5A8024
// All GRF writes use the Rockchip HIWORD-mask convention:
//   upper 16 bits = write-enable mask, lower 16 bits = data value.
//
// CRU reset (HIWORD-masked):
//   SOFTRST_CON7 @ 0xFD7C0A1C
//     bit 2 = SRST_HDMITX0_REF  ("ref" reset)
//     bit 3 = SRST_HDMIHDP0     ("hdp" reset)
//   assert:   write (mask<<16)|bits  e.g. 0x000C000C
//   deassert: write (mask<<16)       e.g. 0x000C0000
//
// Sequence (mirrors dw_hdmi_qp_rockchip_encoder_enable +
//           dw_hdmi_qp_bridge_atomic_enable):
//   1. GRF: io_init (VO1_GRF_CON3, SYS_GRF_SOC_CON7, VO1_GRF_CON9)
//   2. CRU: assert ref+hdp resets, short delay, deassert
//   3. Controller: mask interrupts, set timer ref-clock, bypass HDCP2,
//      clear OPMODE_DVI + OPMODE_FRL → HDMI TMDS mode, disable audio datapath
//   4. AVI infoframe: write PKT_AVI_CONTENTS0..7, enable AVI+GCP TX
//
// AVI Infoframe derivation (CEA-861-F Table 10, VIC=16, RGB, 16:9, no overscan):
//   Buffer layout (17 bytes):
//     [0] type    = 0x82  (AVI infoframe)
//     [1] version = 0x02
//     [2] length  = 0x0D  (13 data bytes)
//     [3] checksum (computed below)
//     [4] DB1     = 0x00  (RGB, no scan info, no active aspect, no bar info)
//     [5] DB2     = 0x28  (colorimetry=00, picture_aspect=10b→16:9, active_aspect=0000)
//                         picture_aspect 16:9 = 0b10 at bits[5:4] → (0b10 << 4) = 0x20
//                         Wait — bits[6:5] in CEA-861: 0b10<<5 = 0x40? Let me be exact:
//                         CEA-861-F DB2: bits[7:6]=colorimetry=00, bits[5:4]=picture_aspect,
//                         bits[3:0]=active_aspect
//                         16:9 picture_aspect = 0b10 → (0b10 << 4) = 0x20
//     [6] DB3     = 0x00  (no ITC, no extended colorimetry, quant=default, nups=0)
//     [7] DB4     = 0x10  (VIC = 16 for 1080p60)
//     [8..16]     = 0x00  (DB5..DB13: no pixel repeat, no bar data)
//
//   Checksum: -(0x82+0x02+0x0D + 0x00+0x20+0x00+0x10 + 0x00*9) & 0xFF
//           = -(0x91 + 0x30) & 0xFF = -(0xC1) & 0xFF = 0x3F
//
//   NOTE ON DB2 / PICTURE_ASPECT:
//     CEA-861-F Table 10 DB2 bit layout:
//       [7:6] = colorimetry (00=no data)
//       [5:4] = picture aspect ratio  (00=no data, 01=4:3, 10=16:9)
//       [3:0] = active format aspect ratio (0000=same as picture)
//     16:9 → 0b10 in bits[5:4] → value = 0b00_10_0000 = 0x20
//
//   Checksum recomputed with DB2=0x20:
//     Sum = 0x82+0x02+0x0D + 0x00+0x20+0x00+0x10 = 0x91+0x30 = 0xC1
//     Checksum = (0x100 - 0xC1) & 0xFF = 0x3F
//
//   dw_hdmi_qp_write_infoframe maps to PKT_AVI_CONTENTS registers as follows
//   (from write_pkt: packs bytes using i%4 shift, header at CONTENTS0,
//    body at CONTENTS1..CONTENTS4):
//
//   CONTENTS0 @ 0x0BE0: header bytes [1] and [2] → (version<<8)|(length<<16)
//     = (0x02<<8)|(0x0D<<16) = 0x000D0200
//
//   CONTENTS1 @ 0x0BE4: body bytes [0..3] = [checksum, DB1, DB2, DB3]
//     = [0x3F, 0x00, 0x20, 0x00]  → LE word = 0x0020003F
//
//   CONTENTS2 @ 0x0BE8: body bytes [4..7] = [DB4, DB5, DB6, DB7]
//     = [0x10, 0x00, 0x00, 0x00]  → LE word = 0x00000010
//
//   CONTENTS3..7 @ 0x0BEC..0x0BFC: body bytes [8..13] = all 0x00
//     → 0x00000000 each
//
// VIDEO_INTERFACE_CONFIG0 (@ 0x0800): NOT written by dw_hdmi_qp_bridge_atomic_enable.
//   The mainline driver does not configure this register in the atomic_enable path.
//   Not required for basic TMDS operation; omitted.
//
// FRL enable GPIO:
//   The Rockchip driver calls gpiod_set_value_cansleep(hdmi->frl_enable_gpio, 0)
//   to pull the GPIO LOW to force TMDS mode.  The GPIO is declared as
//   "frl-enable-gpios" in the board DTS and obtained with devm_gpiod_get_optional().
//   On Orange Pi 5 / 5b (rk3588-orangepi-5-plus.dts + rk3588-orangepi-5.dtsi):
//   NO frl-enable-gpios property exists in the hdmi0 node → GPIO is absent on
//   this board.  No GPIO write is needed.  Flagged for awareness; confirmed absent.
// ============================================================================
mod hdmi_tx {
    use super::uart;

    // ---- Base addresses ----
    const HDMI_BASE: usize = 0xFDE8_0000; // dw-hdmi-qp controller

    // ---- GRF bases ----
    const SYS_GRF: usize = 0xFD58_C000; // sys_grf (from rk3588-base.dtsi)
    const VO1_GRF: usize = 0xFD5A_8000; // vo1_grf

    // ---- GRF absolute addresses (base + offset) ----
    // VO1_GRF_CON3 @ 0xFD5A8000 + 0x000C = 0xFD5A800C
    const VO1_GRF_CON3: usize = VO1_GRF + 0x000C;
    // SYS_GRF SOC_CON7 @ 0xFD58C000 + 0x031C = 0xFD58C31C
    const SYS_GRF_SOC_CON7: usize = SYS_GRF + 0x031C;
    // VO1_GRF_CON9 @ 0xFD5A8000 + 0x0024 = 0xFD5A8024
    const VO1_GRF_CON9: usize = VO1_GRF + 0x0024;

    // ---- CRU reset register ----
    // SOFTRST_CON7 @ CRU_BASE(0xFD7C0000) + 0x0A1C = 0xFD7C0A1C
    const CRU_SOFTRST_CON7: usize = 0xFD7C_0A1C;
    // bit 2 = SRST_HDMITX0_REF, bit 3 = SRST_HDMIHDP0
    const REF_BIT: u32 = 2;
    const HDP_BIT: u32 = 3;

    // ---- Controller register offsets (from dw-hdmi-qp.h) ----
    // All byte-addressed; read/write as 32-bit words at HDMI_BASE + offset.
    const GLOBAL_SWDISABLE: usize = 0x0044;
    const TIMER_BASE_CONFIG0: usize = 0x0080;
    const HDCP2LOGIC_CONFIG0: usize = 0x08E0;
    const SCRAMB_CONFIG0: usize = 0x0960; // 1 = TMDS scrambling on (>340 MHz)
    const LINK_CONFIG0: usize = 0x0968;
    const MAINUNIT_0_INT_MASK_N: usize = 0x3014;
    const MAINUNIT_1_INT_MASK_N: usize = 0x3024;
    const PKTSCHED_PKT_EN: usize = 0x0AA8;
    const PKT_AVI_CONTENTS0: usize = 0x0BE0; // ..0x0BFC (8 x u32)

    // ---- Bit masks (from dw-hdmi-qp.h) ----
    // HDCP2LOGIC_CONFIG0
    const HDCP2_BYPASS: u32 = 1 << 0; // BIT(0)
                                      // LINK_CONFIG0
    const OPMODE_DVI: u32 = 1 << 4; // BIT(4)
    const OPMODE_FRL: u32 = 1 << 0; // BIT(0)
                                    // GLOBAL_SWDISABLE: audio datapath disable = BIT(10)
    const AVP_AUDIO_SWDISABLE: u32 = 1 << 10; // BIT(10)
                                              // PKTSCHED_PKT_EN
    const PKTSCHED_GCP_TX_EN: u32 = 1 << 3; // BIT(3)
    const PKTSCHED_AVI_TX_EN: u32 = 1 << 13; // BIT(13)

    // ---- Register access helpers ----

    /// Plain 32-bit write to a controller register.
    #[inline]
    unsafe fn w(off: usize, v: u32) {
        ((HDMI_BASE + off) as *mut u32).write_volatile(v);
    }

    /// Plain 32-bit read from a controller register.
    #[inline]
    unsafe fn r(off: usize) -> u32 {
        ((HDMI_BASE + off) as *const u32).read_volatile()
    }

    /// Read-modify-write a controller register: clear `mask` bits, set `val` bits.
    #[inline]
    unsafe fn rmw(off: usize, mask: u32, val: u32) {
        let old = r(off);
        w(off, (old & !mask) | (val & mask));
    }

    /// HIWORD-masked write (Rockchip GRF/CRU convention):
    ///   upper 16 = write-enable mask, lower 16 = data.
    #[inline]
    unsafe fn hiword_w(addr: usize, mask: u16, data: u16) {
        let v = ((mask as u32) << 16) | (data as u32);
        (addr as *mut u32).write_volatile(v);
    }

    /// HIWORD: assert (set=1) a single bit.
    #[inline]
    unsafe fn hiword_set(addr: usize, bit: u32) {
        let mask = 1u32 << bit;
        (addr as *mut u32).write_volatile((mask << 16) | mask);
    }

    /// HIWORD: deassert (clear=0) a single bit.
    #[inline]
    unsafe fn hiword_clr(addr: usize, bit: u32) {
        let mask = 1u32 << bit;
        (addr as *mut u32).write_volatile(mask << 16);
    }

    /// Busy-wait approximately `us` microseconds (~300 spin iterations per µs).
    #[inline]
    fn udelay(us: u32) {
        let n = us as usize * 300;
        for _ in 0..n {
            core::hint::spin_loop();
        }
    }

    /// Minimal DDC bring-up: route SCL/SDA pads to the HDMI0 controller (GRF) and pulse
    /// the controller resets. Enough to read EDID, standalone — no VOP2/PHY needed.
    /// Called early (before any video config) and again at the top of enable().
    pub unsafe fn ddc_setup() {
        // Physical pad IOMUX -> HDMI0 TX0 function (func5, hdmim0_tx0_* group).
        // The GRF io_init below only wires these signals INSIDE the controller; the
        // pads themselves default to GPIO, so the I2C master sees SDA low -> EDID
        // all-zeros with NO NACK + HPD never senses. Linux/U-Boot get this for free
        // from DT pinctrl-0; bare-metal must do it by hand. OPi5B uses the m0 group
        // for all four (rk3588s.dtsi hdmi0 pinctrl-0); pins from rk3588s-pinctrl.dtsi,
        // mux register per mainline pinctrl-rockchip rk3588_set_mux. Each write is
        // hiword-masked to ONE 4-bit nibble (mask in upper 16), so adjacent pins —
        // incl. the GPIO4_B6 enable and the GPIO0-based UART console — are untouched.
        uart::puts("hdmi_tx: pinmux DDC/HPD/CEC -> func5 ...\n");
        hiword_w(0xFD5F_8024, 0x00F0, 0x0050); // HPD GPIO1_A5 -> [7:4]=5  (GPIO1A_SEL_H)
        hiword_w(0xFD5F_808C, 0xF000, 0x5000); // SCL GPIO4_B7 -> [15:12]=5 (GPIO4B_SEL_H)
        hiword_w(0xFD5F_8090, 0x000F, 0x0005); // SDA GPIO4_C0 -> [3:0]=5  (GPIO4C_SEL_L)
        hiword_w(0xFD5F_8090, 0x00F0, 0x0050); // CEC GPIO4_C1 -> [7:4]=5  (GPIO4C_SEL_L)
        uart::puts("  GPIO4C mux @FD5F8090 = ");
        uart::put_hex(super::rd32(0xFD5F_8090));
        uart::puts("  ([7:4]=CEC, [3:0]=SDA -> expect both = 5)\n");

        uart::puts("hdmi_tx: GRF io_init ...\n");
        hiword_w(VO1_GRF_CON3, 0x2E00, 0x2E00); // SCLIN|SDAIN|MODE|I2S_SEL
        hiword_w(SYS_GRF_SOC_CON7, 0x3000, 0x3000); // HPD_HDMI0/1_IO_EN
        hiword_w(VO1_GRF_CON9, 0x0400, 0x0400); // HDMI0_GRANT_SEL
        uart::puts("hdmi_tx: reset assert ...\n");
        (CRU_SOFTRST_CON7 as *mut u32).write_volatile(
            ((1u32 << (REF_BIT + 16)) | (1u32 << (HDP_BIT + 16)))
                | ((1u32 << REF_BIT) | (1u32 << HDP_BIT)),
        );
        udelay(10);
        (CRU_SOFTRST_CON7 as *mut u32)
            .write_volatile((1u32 << (REF_BIT + 16)) | (1u32 << (HDP_BIT + 16)));
        udelay(10);
        uart::puts("hdmi_tx: reset deasserted\n");
    }

    /// Enable the dw-hdmi-qp TX controller for 1080p60 RGB TMDS (no HDCP, no audio,
    /// no FRL, no DDC/EDID).  Must be called after the hdptx PHY has locked.
    ///
    /// Sequence mirrors dw_hdmi_qp_rk3588_io_init() + reset + dw_hdmi_qp_bridge_atomic_enable().
    pub unsafe fn enable(scramble: bool, vic: u8) {
        // ------------------------------------------------------------------
        // Step 1: GRF io_init (rk3588_io_init for HDMI0, port_id = 0)
        //
        // VO1_GRF_CON3 @ 0xFD5A800C — SCLIN|SDAIN|MODE|I2S_SEL (bits 9,10,11,13)
        //   HIWORD mask: (BIT9|BIT10|BIT11|BIT13) = 0x2E00
        //   data: same bits set = 0x2E00
        //   → write 0x2E002E00
        // ------------------------------------------------------------------
        uart::puts("hdmi_tx: GRF io_init ...\n");

        // VO1_GRF_CON3: set SCLIN(9)|SDAIN(10)|MODE(11)|I2S_SEL(13)
        // mask = bits 9,10,11,13 = 0x2E00; data = same = 0x2E00
        hiword_w(VO1_GRF_CON3, 0x2E00, 0x2E00);

        // SYS_GRF_SOC_CON7: HPD_HDMI0_IO_EN(12) | HPD_HDMI1_IO_EN(13)
        // mask = bits 12,13 = 0x3000; data = same = 0x3000
        // (We enable both to match driver behaviour; only HDMI0 is used)
        hiword_w(SYS_GRF_SOC_CON7, 0x3000, 0x3000);

        // VO1_GRF_CON9: HDMI0_GRANT_SEL(10)
        // mask = bit 10 = 0x0400; data = same = 0x0400
        hiword_w(VO1_GRF_CON9, 0x0400, 0x0400);

        // ------------------------------------------------------------------
        // Step 2: Assert ref + hdp resets, then deassert
        //
        // SOFTRST_CON7 @ 0xFD7C0A1C (HIWORD-masked):
        //   bit2 = SRST_HDMITX0_REF, bit3 = SRST_HDMIHDP0
        //   assert both:   mask = 0x000C, data = 0x000C → write 0x000C000C
        //   deassert both: mask = 0x000C, data = 0x0000 → write 0x000C0000
        // ------------------------------------------------------------------
        uart::puts("hdmi_tx: reset assert ...\n");
        // Assert both resets simultaneously
        (CRU_SOFTRST_CON7 as *mut u32).write_volatile(
            ((1u32 << (REF_BIT + 16)) | (1u32 << (HDP_BIT + 16)))
                | ((1u32 << REF_BIT) | (1u32 << HDP_BIT)),
        );
        udelay(10);
        // Deassert both resets simultaneously
        (CRU_SOFTRST_CON7 as *mut u32)
            .write_volatile((1u32 << (REF_BIT + 16)) | (1u32 << (HDP_BIT + 16)));
        udelay(10);
        uart::puts("hdmi_tx: reset deasserted\n");

        // ------------------------------------------------------------------
        // Step 3: Controller init
        // ------------------------------------------------------------------

        // 3a. Mask all Main Unit interrupts (driver sets INT_MASK_N = 0 = all masked)
        w(MAINUNIT_0_INT_MASK_N, 0);
        w(MAINUNIT_1_INT_MASK_N, 0);

        // 3b. Timer base = CLK_HDMITX0_REF rate (vendor hardcodes 428571429 = 428.57 MHz).
        //     The I2CM/CEC timers derive their bit period from this; 24 MHz is wrong.
        w(TIMER_BASE_CONFIG0, 428_571_429);

        // 3c. HDCP2 bypass: set HDCP2_BYPASS bit (BIT0) in HDCP2LOGIC_CONFIG0
        //     RMW: mask=BIT0, val=BIT0
        rmw(HDCP2LOGIC_CONFIG0, HDCP2_BYPASS, HDCP2_BYPASS);

        // 3d. LINK_CONFIG0: clear OPMODE_DVI(BIT4) and OPMODE_FRL(BIT0)
        //     → selects HDMI TMDS mode (op_mode = 0 for HDMI connector)
        rmw(LINK_CONFIG0, OPMODE_DVI | OPMODE_FRL, 0);

        // 3e. GLOBAL_SWDISABLE: disable audio datapath (BIT10)
        //     RMW: mask=BIT10, val=BIT10
        rmw(GLOBAL_SWDISABLE, AVP_AUDIO_SWDISABLE, AVP_AUDIO_SWDISABLE);

        // 3f. HDMI 2.0 scrambling for >340 MHz (4K60): enable the controller scrambler
        //     and negotiate the sink SCDC (TMDS_Bit_Clock_Ratio=1/40 + Scrambling_Enable).
        //     Both ends MUST agree or the link is invalid → black screen. The pads were
        //     muxed to func5 by the earlier ddc_setup, so the I2C master reaches SCDC@0x54.
        w(SCRAMB_CONFIG0, if scramble { 1 } else { 0 });
        if scramble {
            super::edid::i2cm_setup(); // init the I2C master ONCE for the SCDC burst
            let sink_ver = super::edid::scdc_read(0x01); // SCDC Sink Version (HDMI2.0=1)
            let before = super::edid::scdc_read(0x20);
            let _ = super::edid::scdc_write(0x02, 1); // SCDC_SOURCE_VERSION = 1
            let ok = super::edid::scdc_write(0x20, 0x03); // TMDS_CONFIG: scramble + 1/40
            let after = super::edid::scdc_read(0x20);
            let scr_st = super::edid::scdc_read(0x21); // Scrambler_Status (bit0=enabled)
            uart::puts("hdmi_tx: SCDC sink_ver=");
            uart::put_hex(sink_ver.map(|v| v as u32).unwrap_or(0xFFFF_FFFF));
            uart::puts(" cfg_before=");
            uart::put_hex(before.map(|v| v as u32).unwrap_or(0xFFFF_FFFF));
            uart::puts(" wr_ok=");
            uart::putc(if ok { b'1' } else { b'0' });
            uart::puts(" cfg_after=");
            uart::put_hex(after.map(|v| v as u32).unwrap_or(0xFFFF_FFFF));
            uart::puts(" scrambler_status=");
            uart::put_hex(scr_st.map(|v| v as u32).unwrap_or(0xFFFF_FFFF));
            uart::puts("  (want cfg_after=0x3, sink_ver=0x1)\n");
        }

        // ------------------------------------------------------------------
        // Step 4: AVI infoframe
        //
        // AVI infoframe for 1080p60, RGB, 16:9, no overscan, VIC=16.
        //
        // 17-byte buffer [type, version, length, checksum, DB1..DB13]:
        //   [0]=0x82  [1]=0x02  [2]=0x0D
        //   [3]=checksum  [4]=DB1=0x00  [5]=DB2=0x20  [6]=DB3=0x00
        //   [7]=DB4=0x10 (VIC=16)  [8..16]=0x00
        //
        //   DB2 = 0x20: colorimetry=00 (no data), picture_aspect=10b (16:9)
        //     at bits[5:4], active_aspect=0000 at bits[3:0]
        //     → (0b10 << 4) | 0x00 = 0x20
        //
        //   Checksum = (0x100 - (0x82+0x02+0x0D + 0x00+0x20+0x00+0x10)) & 0xFF
        //            = (0x100 - 0xC1) & 0xFF = 0x3F
        //
        // dw_hdmi_qp_write_infoframe register mapping:
        //   write_pkt(buf, start=1, len=2, reg=CONTENTS0):
        //     i=1 → val |= buf[1]<<(1%4*8) = 0x02<<8
        //     i=2 → val |= buf[2]<<(2%4*8) = 0x0D<<16
        //     → CONTENTS0 = 0x000D_0200
        //
        //   body loop (buf+3), i=0 step 4, len-3=14 body bytes:
        //   i=0: write_pkt(buf+3, 0, 4, CONTENTS1):
        //     j=0..3: val|=(buf+3)[j]<<(j%4*8)
        //     [0]=0x3F  [1]=0x00  [2]=0x20  [3]=0x00
        //     → CONTENTS1 = 0x0020_003F
        //
        //   i=4: write_pkt(buf+3, 4, 4, CONTENTS2):
        //     j=4..7: j%4=0,1,2,3
        //     [4]=0x10  [5]=0x00  [6]=0x00  [7]=0x00
        //     → CONTENTS2 = 0x0000_0010
        //
        //   i=8:  all zeros → CONTENTS3 = 0x0000_0000
        //   i=12: 2 bytes zeros → CONTENTS4 = 0x0000_0000
        //   CONTENTS5..7: never written by driver; write 0 for cleanliness.
        // ------------------------------------------------------------------
        uart::puts("hdmi_tx: writing AVI infoframe ...\n");

        // CONTENTS0: header version + length
        w(PKT_AVI_CONTENTS0, 0x000D_0200);
        // CONTENTS1: [checksum, DB1=0x00, DB2=0x20 (16:9), DB3=0x00]; checksum derived
        // from the VIC (97=4K60, 95=4K30, 16=1080p).
        let sum = 0x82u8
            .wrapping_add(0x02)
            .wrapping_add(0x0D)
            .wrapping_add(0x20)
            .wrapping_add(vic);
        let cksum = 0u8.wrapping_sub(sum);
        w(PKT_AVI_CONTENTS0 + 4, 0x0020_0000 | (cksum as u32));
        // CONTENTS2: [DB4=VIC, DB5..DB7=0x00]
        w(PKT_AVI_CONTENTS0 + 8, vic as u32);
        // CONTENTS3..7: zeros
        w(PKT_AVI_CONTENTS0 + 12, 0x0000_0000);
        w(PKT_AVI_CONTENTS0 + 16, 0x0000_0000);
        w(PKT_AVI_CONTENTS0 + 20, 0x0000_0000);
        w(PKT_AVI_CONTENTS0 + 24, 0x0000_0000);
        w(PKT_AVI_CONTENTS0 + 28, 0x0000_0000);

        // ------------------------------------------------------------------
        // Step 5: Enable AVI and GCP packet transmission
        //   PKTSCHED_PKT_EN @ 0x0AA8: set BIT13 (AVI_TX_EN) | BIT3 (GCP_TX_EN)
        // ------------------------------------------------------------------
        rmw(
            PKTSCHED_PKT_EN,
            PKTSCHED_AVI_TX_EN | PKTSCHED_GCP_TX_EN,
            PKTSCHED_AVI_TX_EN | PKTSCHED_GCP_TX_EN,
        );

        uart::puts("hdmi_tx: AVI+GCP TX enabled\n");

        // Print key register read-backs for debug
        uart::puts("  HDCP2LOGIC_CONFIG0 @FDE808E0 = ");
        uart::put_hex(r(HDCP2LOGIC_CONFIG0));
        uart::puts("  (bit0=HDCP2_BYPASS should be 1)\n");
        uart::puts("  GLOBAL_SWDISABLE   @FDE80044 = ");
        uart::put_hex(r(GLOBAL_SWDISABLE));
        uart::puts("  (bit10=audio_dis should be 1)\n");
        uart::puts("  TIMER_BASE_CONFIG0 @FDE80080 = ");
        uart::put_hex(r(TIMER_BASE_CONFIG0));
        uart::puts("  (expect 0x016E3600 = 24 MHz)\n");
    }
}

// EDID read over the dw-hdmi-qp built-in I2C master (DDC). Polled (no IRQs).
// Protocol + offsets transcribed from mainline dw-hdmi-qp.c/.h. The DDC SCL/SDA
// pins were already routed to the controller by hdmi_tx's GRF init.
mod edid {
    const HDMI0: usize = 0xFDE8_0000;
    const TIMER_BASE_CONFIG0: usize = 0x0080;
    const I2CM_FM_SCL_CONFIG0: usize = 0x00E4;
    const I2CM_CONTROL0: usize = 0x00EC; // write 1 = soft reset
    const I2CM_IF_CTRL0: usize = 0x00F4; // I2CM_INTERFACE_CONTROL0
    const I2CM_RDDATA_0_3: usize = 0x010C; // read byte in bits[7:0]
    const MAINUNIT_0_INT_MASK_N: usize = 0x3014;
    const MAINUNIT_1_INT_STATUS: usize = 0x3020;
    const MAINUNIT_1_INT_MASK_N: usize = 0x3024;
    const MAINUNIT_1_INT_CLEAR: usize = 0x3028;

    const I2CM_FM_READ: u32 = 0x04; // bit2 (trigger)
    const I2CM_WR_MASK: u32 = 0x1E; // bits[4:1] (all triggers)
    const I2CM_SLVADDR_MASK: u32 = 0x0000_0FE0; // bits[11:5]
    const I2CM_ADDR_MASK: u32 = 0x000F_F000; // bits[19:12]
    const INT_DONE: u32 = 0x1;
    const INT_NACK: u32 = 0x4;
    const DDC_ADDR: u32 = 0x50; // EDID slave

    /// Parsed preferred detailed-timing descriptor — the single source of truth for
    /// the framebuffer geometry/stride, VOP2 timing, and the PHY/TX pixel clock.
    #[derive(Clone, Copy)]
    pub struct DisplayMode {
        pub pixclk_khz: u32,
        pub hact: u32,
        pub htotal: u32,
        pub hs_start: u32, // hact + hfp
        pub hs_end: u32,   // hs_start + hsw
        pub vact: u32,
        pub vtotal: u32,
        pub vs_start: u32, // vact + vfp
        pub vs_end: u32,   // vs_start + vsw
        pub hsync_pos: bool,
        pub vsync_pos: bool,
    }

    /// CEA-861 VIC for the AVI infoframe, derived from the actual mode (resolution +
    /// computed refresh) so every supported resolution advertises the correct format
    /// code. 0 = "no VIC / unspecified" — valid; the sink infers from the timing. Used
    /// for VESA / non-CEA modes (e.g. 2560x1440), which is the safe default.
    pub fn vic_for(m: &DisplayMode) -> u8 {
        let div = (m.htotal as u64) * (m.vtotal as u64);
        if div == 0 {
            return 0;
        }
        let hz = ((m.pixclk_khz as u64) * 1000 + div / 2) / div; // rounded vrefresh
        match (m.hact, m.vact, hz) {
            (3840, 2160, 24) => 93,
            (3840, 2160, 25) => 94,
            (3840, 2160, 30) => 95,
            (3840, 2160, 50) => 96,
            (3840, 2160, 60) => 97,
            (1920, 1080, 24) => 32,
            (1920, 1080, 25) => 33,
            (1920, 1080, 30) => 34,
            (1920, 1080, 50) => 31,
            (1920, 1080, 60) => 16,
            (1280, 720, 50) => 19,
            (1280, 720, 60) => 4,
            (720, 576, 50) => 18,
            (720, 480, 60) => 3,
            _ => 0, // VESA / unknown: let the sink infer from timing
        }
    }

    /// Parse the preferred DTD (EDID byte 54) from a block-0 buffer into a DisplayMode.
    /// Returns None on a bad header or a non-DTD (pclk==0) first descriptor.
    pub fn preferred_mode(e: &[u8; 128]) -> Option<DisplayMode> {
        const MAGIC: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
        let mut i = 0;
        while i < 8 {
            if e[i] != MAGIC[i] {
                return None;
            }
            i += 1;
        }
        let b = 54usize;
        let pclk10 = (e[b] as u32) | ((e[b + 1] as u32) << 8);
        if pclk10 == 0 {
            return None;
        }
        let hact = (e[b + 2] as u32) | (((e[b + 4] as u32) >> 4) << 8);
        let hblank = (e[b + 3] as u32) | (((e[b + 4] as u32) & 0xf) << 8);
        let vact = (e[b + 5] as u32) | (((e[b + 7] as u32) >> 4) << 8);
        let vblank = (e[b + 6] as u32) | (((e[b + 7] as u32) & 0xf) << 8);
        let hfp = (e[b + 8] as u32) | (((e[b + 11] as u32) >> 6) << 8);
        let hsw = (e[b + 9] as u32) | ((((e[b + 11] as u32) >> 4) & 0x3) << 8);
        let vfp = ((e[b + 10] as u32) >> 4) | ((((e[b + 11] as u32) >> 2) & 0x3) << 4);
        let vsw = ((e[b + 10] as u32) & 0xf) | (((e[b + 11] as u32) & 0x3) << 4);
        // Features byte (DTD offset 17): digital separate sync (bits[4:3]==0b11) carries
        // the real H/V sync polarities (bit2=vsync, bit1=hsync; 1=positive).
        let flags = e[b + 17] as u32;
        let digital_separate = (flags >> 3) & 0x3 == 0x3;
        let (hsync_pos, vsync_pos) = if digital_separate {
            ((flags >> 1) & 1 == 1, (flags >> 2) & 1 == 1)
        } else {
            (true, false)
        };
        Some(DisplayMode {
            pixclk_khz: pclk10 * 10,
            hact,
            htotal: hact + hblank,
            hs_start: hact + hfp,
            hs_end: hact + hfp + hsw,
            vact,
            vtotal: vact + vblank,
            vs_start: vact + vfp,
            vs_end: vact + vfp + vsw,
            hsync_pos,
            vsync_pos,
        })
    }

    /// Full CEA-861 timing for the common HDMI VICs we can drive. None = the sink lists
    /// this VIC but we have no built-in timing (still logged, just not selectable). All
    /// listed modes are +/+ sync. Mode index 0 is always the EDID-preferred DTD, so the
    /// native path is unaffected by this table.
    pub fn mode_for_vic(vic: u8) -> Option<DisplayMode> {
        //                 pixclk  hact  htot  hss   hse   vact  vtot  vss   vse
        let (p, ha, ht, hss, hse, va, vt, vss, vse) = match vic {
            97 => (594000u32, 3840, 4400, 4016, 4104, 2160, 2250, 2168, 2178), // 4K60
            95 => (297000, 3840, 4400, 4016, 4104, 2160, 2250, 2168, 2178),    // 4K30
            16 => (148500, 1920, 2200, 2008, 2052, 1080, 1125, 1084, 1089),    // 1080p60
            34 => (74250, 1920, 2200, 2008, 2052, 1080, 1125, 1084, 1089),     // 1080p30
            4 => (74250, 1280, 1650, 1390, 1430, 720, 750, 725, 730),          // 720p60
            _ => return None,
        };
        Some(DisplayMode {
            pixclk_khz: p,
            hact: ha,
            htotal: ht,
            hs_start: hss,
            hs_end: hse,
            vact: va,
            vtotal: vt,
            vs_start: vss,
            vs_end: vse,
            hsync_pos: true,
            vsync_pos: true,
        })
    }

    /// Parse the CEA-861 extension block's Video Data Block(s) into a VIC list. Robust to
    /// the known stale first byte (we do NOT require byte0==0x02): byte2 is the DTD offset
    /// = end of the data-block collection (which starts at byte 4). Each data block:
    /// [7:5]=tag, [4:0]=len; tag 2 = Video Data Block whose `len` payload bytes are Short
    /// Video Descriptors (value = raw byte for VIC 65..127, else byte&0x7f; bit7=native).
    /// Returns the count of VICs written to `out`.
    pub fn cea_vics(blk: &[u8; 128], out: &mut [u8; 32]) -> usize {
        let dtd_off = blk[2] as usize; // data blocks live in [4, dtd_off)
        let end = if (4..=127).contains(&dtd_off) {
            dtd_off
        } else {
            127
        };
        let mut n = 0usize;
        let mut i = 4usize;
        while i < end {
            let hdr = blk[i];
            let tag = hdr >> 5;
            let len = (hdr & 0x1f) as usize;
            if tag == 0 && len == 0 {
                break; // padding / end of collection
            }
            if tag == 2 {
                let mut k = 1usize;
                while k <= len && i + k < end {
                    let b = blk[i + k];
                    let vic = if (65..=127).contains(&b) { b } else { b & 0x7f };
                    if vic != 0 && n < out.len() {
                        out[n] = vic;
                        n += 1;
                    }
                    k += 1;
                }
            }
            i += len + 1;
        }
        n
    }

    /// Log a DisplayMode over UART (for milestone verification against the DTD).
    pub unsafe fn log_mode(m: &DisplayMode) {
        super::uart::puts("DisplayMode: ");
        put_dec(m.hact);
        super::uart::putc(b'x');
        put_dec(m.vact);
        super::uart::puts(" @ ");
        put_dec(m.pixclk_khz);
        super::uart::puts(" kHz\n  htotal=");
        put_dec(m.htotal);
        super::uart::puts(" hs=");
        put_dec(m.hs_start);
        super::uart::putc(b'.');
        put_dec(m.hs_end);
        super::uart::puts(" vtotal=");
        put_dec(m.vtotal);
        super::uart::puts(" vs=");
        put_dec(m.vs_start);
        super::uart::putc(b'.');
        put_dec(m.vs_end);
        super::uart::puts(" pol h=");
        super::uart::putc(if m.hsync_pos { b'+' } else { b'-' });
        super::uart::puts(" v=");
        super::uart::putc(if m.vsync_pos { b'+' } else { b'-' });
        super::uart::putc(b'\n');
    }

    #[inline]
    unsafe fn w(off: usize, v: u32) {
        ((HDMI0 + off) as *mut u32).write_volatile(v);
    }
    #[inline]
    unsafe fn r(off: usize) -> u32 {
        ((HDMI0 + off) as *const u32).read_volatile()
    }

    unsafe fn i2c_init() {
        w(MAINUNIT_0_INT_MASK_N, 0);
        w(MAINUNIT_1_INT_MASK_N, 0);
        // TIMER_BASE = CLK_HDMITX0_REF rate. The vendor kernel hardcodes 428571429
        // (428.57 MHz); the I2CM derives its SCL bit period from this, so 24 MHz makes
        // SCL ~17.9x too fast (~1.7 MHz) and the EDID EEPROM never ACKs.
        w(TIMER_BASE_CONFIG0, 428_571_429);
        w(I2CM_CONTROL0, 1); // soft reset
        w(I2CM_FM_SCL_CONFIG0, 0x085C_085C); // hardcoded in the driver
        let v = r(I2CM_IF_CTRL0) & !1; // clear FM_EN
        w(I2CM_IF_CTRL0, v);
        w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
    }

    /// Read one 128-byte EDID block from DDC slave 0x50. Blocks 0 and 1 share slave
    /// 0x50 at byte offset 128*block (no E-DDC segment needed for the first 256 bytes).
    /// false on nack/timeout.
    pub unsafe fn read_block(block: u8, out: &mut [u8; 128]) -> bool {
        i2c_init();
        // HARDWARE-CRITICAL (matches the kernel driver dw_hdmi_qp_rk3588.rs
        // i2cm_begin): the QP MAINUNIT_1 status (0x3020) only latches OP_DONE/NACK
        // while MAINUNIT_1_INT_MASK_N (0x3024) is UNMASKED. i2c_init() leaves it
        // masked (=0); without this unmask the poll can read stale/never-latching
        // status and "complete" every byte as 0x00 -> the all-zeros EDID symptom.
        w(MAINUNIT_1_INT_MASK_N, INT_DONE | INT_NACK);
        // slave address 0x50 → bits[11:5]
        let v = (r(I2CM_IF_CTRL0) & !I2CM_SLVADDR_MASK) | (DDC_ADDR << 5);
        w(I2CM_IF_CTRL0, v);
        let base = (block as u32 & 1) * 128; // byte offset within the 256B segment
        let mut word: u32 = 0;
        while word < 128 {
            w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
            // byte address (base + word) → bits[19:12]
            let c = (r(I2CM_IF_CTRL0) & !I2CM_ADDR_MASK) | ((base + word) << 12);
            w(I2CM_IF_CTRL0, c);
            // trigger: set FM_READ (bit2), clearing other trigger bits — this starts it
            w(I2CM_IF_CTRL0, (c & !I2CM_WR_MASK) | I2CM_FM_READ);
            let mut to: u32 = 2_000_000;
            loop {
                let s = r(MAINUNIT_1_INT_STATUS);
                if s & INT_NACK != 0 {
                    w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
                    w(I2CM_CONTROL0, 1);
                    return false;
                }
                if s & INT_DONE != 0 {
                    w(MAINUNIT_1_INT_CLEAR, INT_DONE);
                    break;
                }
                to -= 1;
                if to == 0 {
                    w(I2CM_CONTROL0, 1);
                    return false;
                }
                core::hint::spin_loop();
            }
            out[word as usize] = (r(I2CM_RDDATA_0_3) & 0xFF) as u8;
            w(I2CM_IF_CTRL0, r(I2CM_IF_CTRL0) & !I2CM_WR_MASK); // clear trigger
            word += 1;
        }
        true
    }

    /// Convenience: read EDID block 0.
    pub unsafe fn read_block0(out: &mut [u8; 128]) -> bool {
        read_block(0, out)
    }

    /// Sink HDMI capabilities parsed from the EDID CEA-861 extension (block 1).
    #[derive(Clone, Copy)]
    pub struct HdmiCaps {
        pub max_tmds_khz: u32,
        pub scdc_present: bool,
        pub is_hdmi20: bool,
        pub has_cea_ext: bool,
    }

    /// Walk the CEA-861 Data-Block Collection for the HDMI-LLC VSDB (OUI 00-0C-03 →
    /// HDMI 1.4, byte7 = Max_TMDS/5MHz) and HDMI-Forum HF-VSDB (OUI C4-5D-D8 → HDMI
    /// 2.0+, byte5 = Max_TMDS_Char/5MHz, byte6 bit7 = SCDC_Present). OUIs are stored
    /// little-endian in the VSDB body.
    pub fn parse_hdmi_caps(ext: &[u8; 128]) -> HdmiCaps {
        let mut c = HdmiCaps {
            max_tmds_khz: 165_000,
            scdc_present: false,
            is_hdmi20: false,
            has_cea_ext: false,
        };
        if ext[0] != 0x02 {
            return c;
        }
        c.has_cea_ext = true;
        let dtd_off = ext[2] as usize;
        if !(4..=127).contains(&dtd_off) {
            return c;
        }
        let mut i = 4usize;
        while i < dtd_off {
            let tag = (ext[i] >> 5) & 0x7;
            let len = (ext[i] & 0x1f) as usize;
            if len == 0 || i + 1 + len > 128 {
                break;
            }
            let body = &ext[i + 1..i + 1 + len];
            if tag == 3 && len >= 3 {
                let oui = (body[0] as u32) | ((body[1] as u32) << 8) | ((body[2] as u32) << 16);
                if oui == 0x00_0C_03 {
                    if c.max_tmds_khz < 340_000 {
                        c.max_tmds_khz = 340_000;
                    }
                    if len >= 7 && body[6] != 0 {
                        c.max_tmds_khz = (body[6] as u32) * 5_000;
                    }
                } else if oui == 0xC4_5D_D8 {
                    c.is_hdmi20 = true;
                    if len >= 5 && body[4] != 0 {
                        c.max_tmds_khz = (body[4] as u32) * 5_000;
                    }
                    if len >= 6 {
                        c.scdc_present = (body[5] & 0x80) != 0;
                    }
                }
            }
            i += 1 + len;
        }
        c
    }

    /// Read EDID block 1 (the CEA extension) and parse it. None if block 1 NACKs.
    pub unsafe fn hdmi_caps() -> Option<HdmiCaps> {
        let mut b1 = [0u8; 128];
        if !read_block(1, &mut b1) {
            return None;
        }
        Some(parse_hdmi_caps(&b1))
    }

    /// Log sink HdmiCaps over UART.
    pub unsafe fn log_caps(c: &HdmiCaps) {
        super::uart::puts("HdmiCaps: max_tmds=");
        put_dec(c.max_tmds_khz);
        super::uart::puts(" kHz scdc_present=");
        super::uart::putc(if c.scdc_present { b'1' } else { b'0' });
        super::uart::puts(" hdmi20=");
        super::uart::putc(if c.is_hdmi20 { b'1' } else { b'0' });
        super::uart::puts(" cea_ext=");
        super::uart::putc(if c.has_cea_ext { b'1' } else { b'0' });
        super::uart::putc(b'\n');
    }

    // ── SCDC (HDMI 2.0 Status & Control Data Channel) — sink I2C slave 0x54 ──────
    const SCDC_SLAVE: u32 = 0x54;
    const I2CM_WRDATA_0_3: usize = 0x00FC;
    const I2CM_FM_WRITE: u32 = 0x02; // BIT(1) in WR_MASK

    /// Read one SCDC register from the sink (slave 0x54). None on NACK/timeout
    /// (None ⇒ sink has no SCDC = HDMI 1.4, ratio fixed at 1/10).
    pub unsafe fn scdc_read(reg: u8) -> Option<u8> {
        // I2C master already init'd once by i2cm_setup(); do NOT soft-reset per op
        // (a per-op soft-reset corrupts the SCDC transaction). Unmask + transact only.
        w(MAINUNIT_1_INT_MASK_N, INT_DONE | INT_NACK);
        let s = (r(I2CM_IF_CTRL0) & !I2CM_SLVADDR_MASK) | (SCDC_SLAVE << 5);
        w(I2CM_IF_CTRL0, s);
        w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
        let c = (r(I2CM_IF_CTRL0) & !I2CM_ADDR_MASK) | ((reg as u32) << 12);
        w(I2CM_IF_CTRL0, c);
        w(I2CM_IF_CTRL0, (c & !I2CM_WR_MASK) | I2CM_FM_READ);
        let mut to = 2_000_000u32;
        loop {
            let st = r(MAINUNIT_1_INT_STATUS);
            if st & INT_NACK != 0 {
                w(I2CM_CONTROL0, 1);
                return None;
            }
            if st & INT_DONE != 0 {
                w(MAINUNIT_1_INT_CLEAR, INT_DONE);
                break;
            }
            to -= 1;
            if to == 0 {
                w(I2CM_CONTROL0, 1);
                return None;
            }
            core::hint::spin_loop();
        }
        let v = (r(I2CM_RDDATA_0_3) & 0xFF) as u8;
        w(I2CM_IF_CTRL0, r(I2CM_IF_CTRL0) & !I2CM_WR_MASK);
        Some(v)
    }

    /// Write one SCDC register to the sink (slave 0x54). false on NACK/timeout.
    pub unsafe fn scdc_write(reg: u8, val: u8) -> bool {
        // I2C master already init'd by i2cm_setup(); no per-op soft-reset.
        w(MAINUNIT_1_INT_MASK_N, INT_DONE | INT_NACK);
        let s = (r(I2CM_IF_CTRL0) & !I2CM_SLVADDR_MASK) | (SCDC_SLAVE << 5);
        w(I2CM_IF_CTRL0, s);
        w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
        w(I2CM_WRDATA_0_3, val as u32);
        let c = (r(I2CM_IF_CTRL0) & !I2CM_ADDR_MASK) | ((reg as u32) << 12);
        w(I2CM_IF_CTRL0, c);
        w(I2CM_IF_CTRL0, (c & !I2CM_WR_MASK) | I2CM_FM_WRITE);
        let mut to = 2_000_000u32;
        loop {
            let st = r(MAINUNIT_1_INT_STATUS);
            if st & INT_NACK != 0 {
                w(I2CM_CONTROL0, 1);
                return false;
            }
            if st & INT_DONE != 0 {
                w(MAINUNIT_1_INT_CLEAR, INT_DONE);
                break;
            }
            to -= 1;
            if to == 0 {
                w(I2CM_CONTROL0, 1);
                return false;
            }
            core::hint::spin_loop();
        }
        w(I2CM_IF_CTRL0, r(I2CM_IF_CTRL0) & !I2CM_WR_MASK);
        true
    }

    /// Initialise the dw-hdmi-qp I2C master ONCE (soft reset + SCL/timebase) before a
    /// burst of SCDC ops. Mirrors the kernel i2cm_init_hw (called once, not per xfer).
    pub unsafe fn i2cm_setup() {
        i2c_init();
    }

    /// Diagnostic: read a block and hex-dump its first 16 bytes (block-1 read debug).
    pub unsafe fn dump_block_head(block: u8) {
        let mut b = [0u8; 128];
        let ok = read_block(block, &mut b);
        super::uart::puts("block");
        put_dec(block as u32);
        super::uart::puts(if ok { " head:" } else { " READ FAILED:" });
        let mut j = 0;
        while j < 16 {
            super::uart::putc(b' ');
            put_hex8(b[j]);
            j += 1;
        }
        super::uart::putc(b'\n');
    }

    unsafe fn show(label: &str, off: usize) {
        super::uart::puts(label);
        super::uart::put_hex(r(off));
        super::uart::putc(b'\n');
    }

    /// Diagnostic: trigger a single byte-0 read, wait a generous fixed time (regardless
    /// of the DONE bit), then dump I2C status + every candidate data register, with
    /// FM_EN both cleared and set. Localizes the all-zeros read (real transaction? which
    /// register holds the data?).
    pub unsafe fn diag() {
        i2c_init();
        w(MAINUNIT_1_INT_MASK_N, INT_DONE | INT_NACK); // unmask so 0x3020 latches
        let v = (r(I2CM_IF_CTRL0) & !I2CM_SLVADDR_MASK) | (DDC_ADDR << 5);
        w(I2CM_IF_CTRL0, v);
        let variants: [(bool, &str); 2] = [(false, "[FM_EN=0]"), (true, "[FM_EN=1]")];
        let mut vi = 0;
        while vi < 2 {
            let (fm_en, lbl) = variants[vi];
            super::uart::putc(b'\n');
            super::uart::puts(lbl);
            super::uart::puts(" byte0 read:\n");
            w(MAINUNIT_1_INT_CLEAR, INT_DONE | INT_NACK);
            let mut c = r(I2CM_IF_CTRL0) & !I2CM_ADDR_MASK; // word addr 0
            if fm_en {
                c |= 1;
            } else {
                c &= !1;
            }
            w(I2CM_IF_CTRL0, c);
            w(I2CM_IF_CTRL0, (c & !I2CM_WR_MASK) | I2CM_FM_READ); // trigger
            let mut d = 5_000_000u32;
            while d > 0 {
                d -= 1;
                core::hint::spin_loop();
            }
            show("  IF_CTRL0  @0xF4   = ", I2CM_IF_CTRL0);
            show("  I2CM_STAT @0xF0   = ", 0x00F0);
            show("  INT_STAT  @0x3020 = ", MAINUNIT_1_INT_STATUS);
            show("  RD 0x0100         = ", 0x0100);
            show("  RD 0x0104         = ", 0x0104);
            show("  RD 0x0108         = ", 0x0108);
            show("  RD 0x010C         = ", 0x010C);
            show("  RD 0x0110         = ", 0x0110);
            w(I2CM_IF_CTRL0, r(I2CM_IF_CTRL0) & !I2CM_WR_MASK);
            vi += 1;
        }
    }

    fn nib(n: u8) -> u8 {
        if n < 10 {
            b'0' + n
        } else {
            b'a' + n - 10
        }
    }
    fn put_hex8(b: u8) {
        super::uart::putc(nib(b >> 4));
        super::uart::putc(nib(b & 0xF));
    }
    pub fn put_dec(mut n: u32) {
        if n == 0 {
            super::uart::putc(b'0');
            return;
        }
        let mut buf = [0u8; 10];
        let mut i = 0;
        while n > 0 {
            buf[i] = b'0' + (n % 10) as u8;
            n /= 10;
            i += 1;
        }
        while i > 0 {
            i -= 1;
            super::uart::putc(buf[i]);
        }
    }

    pub unsafe fn dump() -> Option<DisplayMode> {
        // The DDC/I2C SCL is generated from CLK_HDMITX0_REF; on a cold boot it is gated,
        // so the I2C op completes with no bus activity (OP_DONE, no NACK, no data). Ungate
        // it AND its parent aclk_hdcp1_root: CRU CLKGATE_CON59/61 bit0, hiword-masked
        // (ungate = write (1<<16) to clear the gate bit). CRU base 0xFD7C0000.
        const CON59: usize = 0xFD7C_08EC;
        const CON61: usize = 0xFD7C_08F4;
        super::uart::puts("CLKGATE_CON59 @FD7C08EC (before) = ");
        super::uart::put_hex((CON59 as *const u32).read_volatile());
        super::uart::puts("\nCLKGATE_CON61 @FD7C08F4 (before) = ");
        super::uart::put_hex((CON61 as *const u32).read_volatile());
        (CON59 as *mut u32).write_volatile(0x0001_0000); // ungate aclk_hdcp1_root
        (CON61 as *mut u32).write_volatile(0x0001_0000); // ungate CLK_HDMITX0_REF
        super::uart::puts("\nCLKGATE_CON61 @FD7C08F4 (after)  = ");
        super::uart::put_hex((CON61 as *const u32).read_volatile());
        super::uart::putc(b'\n');

        let mut e = [0u8; 128];
        if !read_block0(&mut e) {
            super::uart::puts("EDID read FAILED (nack/timeout) - check cable/monitor\n");
            return None;
        }
        const MAGIC: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
        let mut ok = true;
        let mut i = 0;
        while i < 8 {
            if e[i] != MAGIC[i] {
                ok = false;
            }
            i += 1;
        }
        super::uart::puts(if ok {
            "EDID header magic OK\n"
        } else {
            "EDID header magic BAD (read may be garbage)\n"
        });
        let mut off = 0usize;
        while off < 128 {
            put_hex8(off as u8);
            super::uart::puts(": ");
            let mut j = 0;
            while j < 16 {
                put_hex8(e[off + j]);
                super::uart::putc(b' ');
                j += 1;
            }
            super::uart::putc(b'\n');
            off += 16;
        }
        // Preferred Detailed Timing Descriptor at byte 0x36.
        let px = (e[0x36] as u32) | ((e[0x37] as u32) << 8); // 10 kHz units
        let hact = (e[0x38] as u32) | (((e[0x3A] as u32) >> 4) << 8);
        let vact = (e[0x3B] as u32) | (((e[0x3D] as u32) >> 4) << 8);
        super::uart::puts("preferred (DTD0): ");
        put_dec(hact);
        super::uart::putc(b'x');
        put_dec(vact);
        super::uart::puts(" @ ");
        put_dec(px * 10);
        super::uart::puts(" kHz pixel clock\n");
        if e[0x7E] > 0 {
            super::uart::puts("(has ");
            put_dec(e[0x7E] as u32);
            super::uart::puts(" CEA extension block(s), not read)\n");
        }
        preferred_mode(&e)
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    halt()
}

core::arch::global_asm!(
    ".section .text._start, \"ax\"",
    ".globl _start",
    "_start:",
    "    msr   CPTR_EL3, xzr", // allow FP/SIMD (Rust formatting may use it)
    "    ldr   x0, =0x30C50838", // SCTLR_EL3: MMU off, caches off, sane defaults
    "    msr   SCTLR_EL3, x0",
    "    isb",
    "    mov   x0, #0x0D01", // SCR_EL3 = ST|RW|HCE|NS = (1<<11)|(1<<10)|(1<<8)|(1<<0) = 0xD01
    "    msr   SCR_EL3, x0",
    // CNTFRQ_EL0 = 24_000_000 (0x016E3600) — the RK3588 generic-timer frequency.
    // Only the highest EL (EL3) may write it; ATF normally does, but we replaced
    // ATF, so the kernel (EL1) would read a garbage CNTFRQ and its delay_ms cycle
    // math would over-wait ~forever (the boot-logo animation hung here). CNTVCT
    // itself runs (the rkbin DDR stage enabled the system counter; kernel logging
    // timestamps worked), so only the frequency register needed setting.
    "    movz  x0, #0x3600",
    "    movk  x0, #0x016E, lsl #16",
    "    msr   CNTFRQ_EL0, x0",
    "    isb",
    "    movz  x0, #0xC000, lsl #16", // SP = 0xC000_0000 (DRAM; stack grows down)
    "    mov   sp, x0",
    "    bl    rust_main",
    "1:  wfe", // rust_main never returns; belt-and-suspenders
    "    b     1b",
);

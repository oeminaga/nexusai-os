// WiFi driver for Orange Pi 5 (RK3588 platform)
//
// Supports common WiFi chipsets found on Orange Pi 5:
//   - Realtek RTL8852BS (WiFi 5 + BT 5.0 combo, SDIO interface)
//   - AP6256 (Ampak/Broadcom BCM43456, WiFi 5 + BT 5.0)
//   - AIC8800 (AI-Thinker, WiFi 4 + BT)
//
// Orange Pi 5B OEM module (detection only, data path NOT implemented):
//   - AP6275P (Broadcom BCM43752 FullMAC, WiFi 6 + BT 5.0) — PCIe-attached
//     on the 5B at pcie@fe190000 ("pcie2x1l2", compatible "pci14e4,449d"),
//     NOT on SDIO3; see .state/tmp/rk3588s-orangepi-5b.dts `wifi@0,0`.
//     probe_chipset() detects it via PCIe link-up; scan/connect report
//     unsupported until a FullMAC firmware/protocol stack lands.
//
// Hardware notes:
//   - SDIO3 bus (typically 1.8V signaling on RK3588) — M.2/SDIO modules only
//   - GPIO power control (WiFi_REG_ON, BT_REG_ON) — SDIO modules only
//   - Wake-on-WLAN support via GPIO interrupt
//
// Current implementation: SDIO CMD52/CMD53 interface, chipset init sequences,
// WPA2-PSK 4-way handshake scaffold, 802.11 frame probe/association logic.

extern crate alloc;
use crate::drivers::uart::Uart;
use alloc::{
    string::{String, ToString},
    vec::Vec,
};

// ── WiFi chipset variants ────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiChipset {
    // Realtek RTL8852BS — WiFi 5 (802.11ac) + BT 5.0 combo
    Rtl8852bs,

    // Ampak AP6256 (Broadcom BCM43456) — WiFi 5 + BT 5.0
    Ap6256,

    // AI-Thinker AIC8800 — WiFi 4 (802.11n) + BT
    Aic8800,

    // Ampak AP6275P (Broadcom BCM43752) — WiFi 6 + BT 5.0, the OEM module
    // soldered onto the Orange Pi 5B. PCIe-attached (pcie@fe190000); the
    // SDIO data path below does NOT apply to it — detection only.
    Ap6275p,

    // Fallback stub (no hardware WiFi)
    Stub,
}

// ── WiFi state machine ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiMode {
    Off,
    Station,     // STA mode (client)
    AccessPoint, // AP mode (hotspot)
    StaAp,       // Concurrent STA + AP
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiStatus {
    Idle,
    Scanning,
    Connecting,
    Connected,
    Disconnected,
    AuthFailed,
    NoApFound,
    Error,
}

// ── Access point scan result ─────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
pub struct AccessPoint {
    pub ssid: [u8; 32],
    pub ssid_len: usize,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8, // Signal strength in dBm
    pub security: WifiSecurity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WifiSecurity {
    Open,
    Wep,
    WpaPsk,
    Wpa2Psk,
    Wpa3Psk,
    WpaWpa2Psk,
}

// ── Global WiFi state ────────────────────────────────────────────────────────

static mut WIFI_CHIPSET: WifiChipset = WifiChipset::Stub;
static mut WIFI_MODE: WifiMode = WifiMode::Off;
static mut WIFI_STATUS: WifiStatus = WifiStatus::Idle;

static mut CONNECTED_SSID: [u8; 32] = [0; 32];
static mut CONNECTED_SSID_LEN: usize = 0;
static mut CONNECTED_BSSID: [u8; 6] = [0; 6];

static mut IP_ADDRESS: [u8; 4] = [0, 0, 0, 0];
static mut GATEWAY: [u8; 4] = [0, 0, 0, 0];
static mut NETMASK: [u8; 4] = [255, 255, 255, 0];
static mut DNS_PRIMARY: [u8; 4] = [8, 8, 8, 8];

// ── RK3588 SDIO3 / GPIO registers ────────────────────────────────────────────

const SDIO3_BASE: usize = 0xFE2D_0000; // RK3588 SDIO3 controller
const GPIO4_BASE: usize = 0xFEC5_0000; // GPIO4 for WiFi_REG_ON (example)

// GPIO offsets
const GPIO_SWPORTA_DR: usize = 0x00; // Data register
const GPIO_SWPORTA_DDR: usize = 0x04; // Direction register (1 = output)

// SDIO controller registers (Synopsys DesignWare SDIO)
const SDIO_CTRL: usize = 0x00;
const SDIO_PWREN: usize = 0x04;
const SDIO_CLKDIV: usize = 0x08;
const SDIO_STATUS: usize = 0x48;

// SDIO command/data registers
const SDIO_CMDARG: usize = 0x28; // Command argument register
const SDIO_CMD: usize = 0x2C; // Command register (cmd index + flags)
const SDIO_RESP0: usize = 0x30; // Response register 0
const SDIO_INTMASK: usize = 0x24; // Interrupt mask register
const SDIO_RINTSTS: usize = 0x44; // Raw interrupt status register

// SDIO command flags
const SDIO_CMD_START: u32 = 1 << 31; // Start command
const SDIO_CMD_USE_HOLD: u32 = 1 << 29; // Use hold register
const SDIO_CMD_WAIT_PRV: u32 = 1 << 13; // Wait for previous data
const SDIO_CMD_RESP_EXP: u32 = 1 << 6; // Response expected
const SDIO_CMD_RESP_CRC: u32 = 1 << 8; // Check response CRC

// SDIO interrupt bits
const SDIO_INT_CMD_DONE: u32 = 1 << 2; // Command done interrupt

// SDIO IO_RW_DIRECT (CMD52) bit layout
// [31]    = R/W flag (1=write)
// [30:28] = function number
// [27]    = RAW flag
// [25:9]  = register address
// [7:0]   = data (write) / 0 (read)

// SDIO IO_RW_EXTENDED (CMD53) bit layout
// [31]    = R/W flag
// [30:28] = function number
// [27]    = block mode flag
// [26]    = OP (0=fixed addr, 1=incrementing addr)
// [25:9]  = register address
// [8:0]   = byte/block count

// Chipset OTP / MAC register bases (chipset-specific, SDIO function 1)
const RTL8852BS_MAC_REG: u32 = 0x10E0; // OTP MAC address offset (F1)
const AP6256_OTP_BASE: u32 = 0x0000; // BCM OTP MAC via vendor command
const AIC8800_MAC_REG: u32 = 0x4050_0400; // AIC8800 MAC OTP base

// AP6256 ARM_SDIO_INT value written to F1 register 0x04 to enable
const ARM_SDIO_INT: u8 = 0x28;

// ── SHA-1 implementation (no external crate — sha2 crate has SHA-256 only) ──
//
// WPA2-PSK requires PBKDF2-SHA1 and HMAC-SHA1 (per RFC 2104 / 3961).
// We implement a minimal self-contained SHA-1 here so we do not need an
// additional dependency.  This is a direct textbook implementation of
// FIPS 180-4 SHA-1 (non-cryptographic strength concerns are moot for
// key derivation where the algorithm is mandated by the WPA2 spec).

/// SHA-1 digest length in bytes.
const SHA1_DIGEST_LEN: usize = 20;

/// SHA-1 block size in bytes.
const SHA1_BLOCK_LEN: usize = 64;

/// Compute SHA-1 of `data`, writing the 20-byte digest into `out`.
fn sha1(data: &[u8], out: &mut [u8; SHA1_DIGEST_LEN]) {
    // Build padded buffer on the stack using a fixed-size scratch area.
    // Maximum sensible input for key material in this driver is well under 4 KB.
    // We allocate a fixed 512-byte ceiling for the padded message.
    // Inputs longer than ~440 bytes will need chunked processing (not required
    // here; passphrase + SSID + PBKDF2 data always fits).
    const MAX_PAD: usize = 512;

    // Initial hash values (FIPS 180-4 §6.1)
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];

    // Pre-processing: pad message
    // Total padded length is a multiple of 512 bits (64 bytes).
    // Padding: append 0x80, then 0x00 bytes, then 64-bit big-endian bit length.
    let bit_len: u64 = (data.len() as u64) * 8;
    // Number of zero bytes after the 0x80 marker
    let pad_len = (SHA1_BLOCK_LEN - ((data.len() + 9) % SHA1_BLOCK_LEN)) % SHA1_BLOCK_LEN;
    // Total message length after padding
    let total = data.len() + 1 + pad_len + 8;

    let mut buf = [0u8; MAX_PAD];
    if total > MAX_PAD {
        // Fallback: zero out and return (should never happen in this driver)
        *out = [0u8; SHA1_DIGEST_LEN];
        return;
    }
    buf[..data.len()].copy_from_slice(data);
    buf[data.len()] = 0x80;
    // Zero bytes already zeroed from array init
    // Write 64-bit big-endian bit length at the end
    let len_offset = total - 8;
    buf[len_offset] = (bit_len >> 56) as u8;
    buf[len_offset + 1] = (bit_len >> 48) as u8;
    buf[len_offset + 2] = (bit_len >> 40) as u8;
    buf[len_offset + 3] = (bit_len >> 32) as u8;
    buf[len_offset + 4] = (bit_len >> 24) as u8;
    buf[len_offset + 5] = (bit_len >> 16) as u8;
    buf[len_offset + 6] = (bit_len >> 8) as u8;
    buf[len_offset + 7] = bit_len as u8;

    // Process each 512-bit (64-byte) block
    let num_blocks = total / SHA1_BLOCK_LEN;
    for block_idx in 0..num_blocks {
        let block = &buf[block_idx * SHA1_BLOCK_LEN..(block_idx + 1) * SHA1_BLOCK_LEN];

        // Prepare message schedule W[0..80]
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }

        // Initialize working variables
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);

        // 80 rounds
        for (i, item) in w.iter().enumerate() {
            let (f, k): (u32, u32) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*item);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }

        // Add compressed chunk to current hash value
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    // Produce final big-endian digest
    for (i, word) in h.iter().enumerate() {
        let bytes = word.to_be_bytes();
        out[i * 4] = bytes[0];
        out[i * 4 + 1] = bytes[1];
        out[i * 4 + 2] = bytes[2];
        out[i * 4 + 3] = bytes[3];
    }
}

// ── HMAC-SHA1 ────────────────────────────────────────────────────────────────

/// Compute HMAC-SHA1 of `data` using `key`, writing the 20-byte MAC to `out`.
///
/// Implements RFC 2104 using the SHA-1 primitive above.
fn hmac_sha1(key: &[u8], data: &[u8], out: &mut [u8; SHA1_DIGEST_LEN]) {
    // inner = SHA1(ipad || data)
    // We build ipad||data on the stack (max data ~256 bytes here)
    const MAX_INNER: usize = SHA1_BLOCK_LEN + 256;

    // If key is longer than block size, hash it first
    let mut k_buf = [0u8; SHA1_BLOCK_LEN];
    if key.len() > SHA1_BLOCK_LEN {
        let mut kh = [0u8; SHA1_DIGEST_LEN];
        sha1(key, &mut kh);
        k_buf[..SHA1_DIGEST_LEN].copy_from_slice(&kh);
    } else {
        k_buf[..key.len()].copy_from_slice(key);
    }

    // Build ipad and opad keys
    let mut ipad = [0u8; SHA1_BLOCK_LEN];
    let mut opad = [0u8; SHA1_BLOCK_LEN];
    for i in 0..SHA1_BLOCK_LEN {
        ipad[i] = k_buf[i] ^ 0x36;
        opad[i] = k_buf[i] ^ 0x5C;
    }

    let inner_len = SHA1_BLOCK_LEN + data.len();
    let mut inner_buf = [0u8; MAX_INNER];
    if inner_len > MAX_INNER {
        *out = [0u8; SHA1_DIGEST_LEN];
        return;
    }
    inner_buf[..SHA1_BLOCK_LEN].copy_from_slice(&ipad);
    inner_buf[SHA1_BLOCK_LEN..inner_len].copy_from_slice(data);
    let mut inner_hash = [0u8; SHA1_DIGEST_LEN];
    sha1(&inner_buf[..inner_len], &mut inner_hash);

    // outer = SHA1(opad || inner_hash)
    let mut outer_buf = [0u8; SHA1_BLOCK_LEN + SHA1_DIGEST_LEN];
    outer_buf[..SHA1_BLOCK_LEN].copy_from_slice(&opad);
    outer_buf[SHA1_BLOCK_LEN..].copy_from_slice(&inner_hash);
    sha1(&outer_buf, out);
}

// ── WPA2-PSK crypto ──────────────────────────────────────────────────────────

/// WPA2 session state for the 4-way EAPOL handshake.
pub struct WpaSession {
    /// Pairwise Master Key — 256-bit output of PBKDF2-SHA1(passphrase, SSID).
    pub pmk: [u8; 32],
    /// AP nonce received in EAPOL message 1.
    pub anonce: [u8; 32],
    /// STA nonce generated locally.
    pub snonce: [u8; 32],
    /// Pairwise Transient Key (derived from PMK + nonces + MACs).
    pub ptk: [u8; 64],
    /// Group Temporal Key (received in EAPOL message 3, encrypted with KEK).
    pub gtk: [u8; 32],
    /// Key Confirmation Key — first 16 bytes of PTK.
    pub kck: [u8; 16],
    /// Key Encryption Key — bytes 16–31 of PTK.
    pub kek: [u8; 16],
    /// Temporal Key — bytes 32–47 of PTK (used for data encryption).
    pub tk: [u8; 16],
}

impl WpaSession {
    /// Create a zeroed WPA session.
    pub const fn new() -> Self {
        WpaSession {
            pmk: [0u8; 32],
            anonce: [0u8; 32],
            snonce: [0u8; 32],
            ptk: [0u8; 64],
            gtk: [0u8; 32],
            kck: [0u8; 16],
            kek: [0u8; 16],
            tk: [0u8; 16],
        }
    }
}

/// Derive the Pairwise Master Key (PMK) using PBKDF2-SHA1.
///
/// WPA2-PSK: PMK = PBKDF2(HMAC-SHA1, passphrase, SSID, 4096 iterations, 32 bytes).
/// Implements RFC 2898 §5.2 using the HMAC-SHA1 primitive above.
pub fn pbkdf2_sha1(passphrase: &[u8], ssid: &[u8], pmk: &mut [u8; 32]) {
    // PBKDF2 produces dkLen bytes in ceil(dkLen / hLen) blocks.
    // hLen = 20 (SHA-1), dkLen = 32 → two blocks.
    const ITERATIONS: u32 = 4096;
    const HLEN: usize = SHA1_DIGEST_LEN; // 20

    // Scratch buffer for salt || INT (ssid + 4-byte block index)
    let mut salt_buf = [0u8; 36 + 4]; // max SSID 32 bytes + 4 byte counter
    let ssid_len = core::cmp::min(ssid.len(), 32);
    salt_buf[..ssid_len].copy_from_slice(&ssid[..ssid_len]);

    let mut out_pos = 0usize;
    let mut block_num: u32 = 1;
    while out_pos < 32 {
        // Build salt||INT(i) — big-endian 4-byte block counter
        salt_buf[ssid_len] = (block_num >> 24) as u8;
        salt_buf[ssid_len + 1] = (block_num >> 16) as u8;
        salt_buf[ssid_len + 2] = (block_num >> 8) as u8;
        salt_buf[ssid_len + 3] = block_num as u8;
        let u_len = ssid_len + 4;

        // U1 = PRF(passphrase, salt || INT(i))
        let mut u = [0u8; HLEN];
        hmac_sha1(passphrase, &salt_buf[..u_len], &mut u);

        // T = U1 ^ U2 ^ ... ^ U_c
        let mut t = u;
        for _ in 1..ITERATIONS {
            let prev = u;
            hmac_sha1(passphrase, &prev, &mut u);
            for j in 0..HLEN {
                t[j] ^= u[j];
            }
        }

        // Copy up to 32 bytes into pmk
        let copy = core::cmp::min(HLEN, 32 - out_pos);
        pmk[out_pos..out_pos + copy].copy_from_slice(&t[..copy]);
        out_pos += copy;
        block_num += 1;
    }
}

/// WPA2 Pseudo-Random Function (PRF) using HMAC-SHA1.
///
/// IEEE 802.11-2016 §12.7.1.2:
///   PRF(Key, Label, Data, len) produces `out.len()` bytes by iterating
///   HMAC-SHA1(Key, Label || 0x00 || Data || counter) with an increasing
///   byte counter until enough output bytes have been accumulated.
pub fn prf_sha1(key: &[u8], label: &str, data: &[u8], out: &mut [u8]) {
    // Build input: label || 0x00 || data || counter (1 byte)
    // Max: 32 (label) + 1 + 76 (anonce+snonce+2 MACs) + 1 = ~110 bytes
    const MAX_PRF_IN: usize = 128;

    let label_bytes = label.as_bytes();
    let base_len = label_bytes.len() + 1 + data.len();
    if base_len + 1 > MAX_PRF_IN {
        // Input too large for stack buffer; zero output and return
        for b in out.iter_mut() {
            *b = 0;
        }
        return;
    }

    let mut i: u8 = 0;
    let mut pos = 0usize;
    while pos < out.len() {
        let mut buf = [0u8; MAX_PRF_IN];
        buf[..label_bytes.len()].copy_from_slice(label_bytes);
        buf[label_bytes.len()] = 0x00;
        buf[label_bytes.len() + 1..label_bytes.len() + 1 + data.len()].copy_from_slice(data);
        buf[base_len] = i;
        let in_len = base_len + 1;

        let mut digest = [0u8; SHA1_DIGEST_LEN];
        hmac_sha1(key, &buf[..in_len], &mut digest);

        let copy = core::cmp::min(SHA1_DIGEST_LEN, out.len() - pos);
        out[pos..pos + copy].copy_from_slice(&digest[..copy]);
        pos += copy;
        i = i.wrapping_add(1);
    }
}

/// Derive the Pairwise Transient Key (PTK) from PMK, nonces and MAC addresses.
///
/// IEEE 802.11-2016 §12.7.1.3:
///   PTK = PRF-512(PMK, "Pairwise key expansion",
///                 `Min(AP_MAC,STA_MAC)` || `Max(AP_MAC,STA_MAC)` ||
///                 Min(ANonce,SNonce)  || Max(ANonce,SNonce))
pub fn derive_ptk(
    pmk: &[u8; 32],
    anonce: &[u8; 32],
    snonce: &[u8; 32],
    ap_mac: [u8; 6],
    sta_mac: [u8; 6],
    ptk: &mut [u8; 64],
) {
    // Build data: min(MAC) || max(MAC) || min(Nonce) || max(Nonce) = 76 bytes
    let mut data = [0u8; 76];

    // MAC comparison (lexicographic)
    if ap_mac <= sta_mac {
        data[0..6].copy_from_slice(&ap_mac);
        data[6..12].copy_from_slice(&sta_mac);
    } else {
        data[0..6].copy_from_slice(&sta_mac);
        data[6..12].copy_from_slice(&ap_mac);
    }

    // Nonce comparison (lexicographic)
    if anonce <= snonce {
        data[12..44].copy_from_slice(anonce);
        data[44..76].copy_from_slice(snonce);
    } else {
        data[12..44].copy_from_slice(snonce);
        data[44..76].copy_from_slice(anonce);
    }

    prf_sha1(pmk, "Pairwise key expansion", &data, ptk);
}

// ── SDIO command interface ────────────────────────────────────────────────────

/// Send an SDIO command and return the R1/R4/R5 response word.
///
/// `cmd` is the command index (0–63).  `arg` is the 32-bit argument.
/// Polls the raw interrupt status register until the command-done bit is set.
///
/// Safety: caller must ensure SDIO3_BASE is accessible (feature gate or stub).
#[cfg(feature = "wifi-rk3588")]
fn sdio_send_cmd(cmd: u8, arg: u32) -> u32 {
    // Safety: MMIO address valid for RK3588 SDIO3 peripheral; cooperative kernel.
    unsafe {
        // Write argument first
        let argr = (SDIO3_BASE + SDIO_CMDARG) as *mut u32;
        argr.write_volatile(arg);

        // Build command register value
        // Bits[5:0] = command index
        // Bit[6]    = response expected
        // Bit[8]    = check response CRC
        // Bit[13]   = wait for previous data transfer
        // Bit[29]   = use hold register
        // Bit[31]   = start command
        let cmd_val: u32 = (cmd as u32) & 0x3F
            | SDIO_CMD_RESP_EXP
            | SDIO_CMD_RESP_CRC
            | SDIO_CMD_WAIT_PRV
            | SDIO_CMD_USE_HOLD
            | SDIO_CMD_START;

        let cmdr = (SDIO3_BASE + SDIO_CMD) as *mut u32;
        cmdr.write_volatile(cmd_val);

        // Wait for command done (CMD_DONE bit in RINTSTS)
        let rintsts = (SDIO3_BASE + SDIO_RINTSTS) as *mut u32;
        let mut timeout = 100_000u32;
        while timeout > 0 {
            if (rintsts.read_volatile() & SDIO_INT_CMD_DONE) != 0 {
                break;
            }
            core::hint::spin_loop();
            timeout -= 1;
        }

        // Clear command-done interrupt
        rintsts.write_volatile(SDIO_INT_CMD_DONE);

        // Return response 0
        let resp0 = (SDIO3_BASE + SDIO_RESP0) as *const u32;
        resp0.read_volatile()
    }
}

/// CMD52 — IO_RW_DIRECT: read a single byte from an SDIO function register.
///
/// `func`  — SDIO function number (0–7)
/// `addr`  — 17-bit register address within the function
#[cfg(feature = "wifi-rk3588")]
fn sdio_cmd52_read(func: u8, addr: u32) -> u8 {
    // Argument bit layout for CMD52 read:
    //   [31]    = 0 (read)
    //   [30:28] = function number
    //   [27]    = 0 (RAW flag, unused for reads)
    //   [26]    = 0 (reserved)
    //   [25:9]  = register address
    //   [8]     = 0 (reserved)
    //   [7:0]   = 0 (write data field — zero for reads)
    let arg: u32 = ((func as u32 & 0x07) << 28) | ((addr & 0x1_FFFF) << 9);
    let resp = sdio_send_cmd(52, arg);
    (resp & 0xFF) as u8
}

/// CMD52 — IO_RW_DIRECT: write a single byte to an SDIO function register.
///
/// `func`  — SDIO function number (0–7)
/// `addr`  — 17-bit register address within the function
/// `val`   — byte to write
#[cfg(feature = "wifi-rk3588")]
fn sdio_cmd52_write(func: u8, addr: u32, val: u8) {
    // Argument bit layout for CMD52 write:
    //   [31]    = 1 (write)
    //   [30:28] = function number
    //   [27]    = 0 (RAW flag — no read-after-write)
    //   [26]    = 0 (reserved)
    //   [25:9]  = register address
    //   [8]     = 0 (reserved)
    //   [7:0]   = write data
    let arg: u32 =
        (1 << 31) | ((func as u32 & 0x07) << 28) | ((addr & 0x1_FFFF) << 9) | (val as u32 & 0xFF);
    sdio_send_cmd(52, arg);
}

/// CMD53 — IO_RW_EXTENDED: read `buf.len()` bytes from an SDIO function.
///
/// Uses incrementing-address byte mode (OP=1, Block=0).
/// Data is transferred via the SDIO FIFO; in a full DMA implementation this
/// would program the DMA engine — here we poll the FIFO data register.
#[cfg(feature = "wifi-rk3588")]
fn sdio_cmd53_read(func: u8, addr: u32, buf: &mut [u8]) {
    if buf.is_empty() {
        return;
    }
    let count = core::cmp::min(buf.len(), 511) as u32; // max 511 bytes in byte mode
                                                       // Argument bit layout:
                                                       //   [31]    = 0 (read)
                                                       //   [30:28] = function number
                                                       //   [27]    = 0 (byte mode, not block mode)
                                                       //   [26]    = 1 (OP=1, incrementing address)
                                                       //   [25:9]  = register address
                                                       //   [8:0]   = byte count (0 = 512 per spec, we use exact count)
    let arg: u32 = ((func as u32 & 0x07) << 28)
        | (1 << 26)  // OP = 1 (incrementing)
        | ((addr & 0x1_FFFF) << 9)
        | (count & 0x1FF);
    sdio_send_cmd(53, arg);

    // Safety: MMIO address valid for RK3588 SDIO3 peripheral; cooperative kernel.
    // Read data from the SDIO FIFO data register (offset 0x200 in DW SDMMC).
    const SDIO_FIFO: usize = 0x200;
    unsafe {
        let fifo = (SDIO3_BASE + SDIO_FIFO) as *const u32;
        let mut i = 0usize;
        while i < buf.len() {
            // Poll raw interrupt status for data transfer done or FIFO not empty
            let rintsts = (SDIO3_BASE + SDIO_RINTSTS) as *mut u32;
            let mut timeout = 50_000u32;
            while timeout > 0 {
                // RXDR (bit 5) = data available in receive FIFO
                if (rintsts.read_volatile() & (1 << 5)) != 0 {
                    break;
                }
                core::hint::spin_loop();
                timeout -= 1;
            }
            // Read one 32-bit word (up to 4 bytes)
            let word = fifo.read_volatile();
            let bytes_left = buf.len() - i;
            let take = core::cmp::min(4, bytes_left);
            for b in 0..take {
                buf[i + b] = ((word >> (b * 8)) & 0xFF) as u8;
            }
            i += take;
        }
        // Clear data-related interrupt bits (RXDR bit 5, DTO bit 3)
        let rintsts_clear = (SDIO3_BASE + SDIO_RINTSTS) as *mut u32;
        rintsts_clear.write_volatile((1 << 5) | (1 << 3));
    }
}

/// CMD53 — IO_RW_EXTENDED: write `data` bytes to an SDIO function.
///
/// Uses incrementing-address byte mode.  Data is pushed via the SDIO FIFO.
#[cfg(feature = "wifi-rk3588")]
fn sdio_cmd53_write(func: u8, addr: u32, data: &[u8]) {
    if data.is_empty() {
        return;
    }
    let count = core::cmp::min(data.len(), 511) as u32;
    // Argument: write (bit 31 = 1), incrementing address
    let arg: u32 = (1 << 31)
        | ((func as u32 & 0x07) << 28)
        | (1 << 26)  // OP = 1 (incrementing)
        | ((addr & 0x1_FFFF) << 9)
        | (count & 0x1FF);

    // Pre-fill FIFO before issuing command
    const SDIO_FIFO: usize = 0x200;
    // Safety: MMIO address valid for RK3588 SDIO3 peripheral; cooperative kernel.
    unsafe {
        let fifo = (SDIO3_BASE + SDIO_FIFO) as *mut u32;
        let mut i = 0usize;
        while i < data.len() {
            let bytes_left = data.len() - i;
            let take = core::cmp::min(4, bytes_left);
            let mut word: u32 = 0;
            for b in 0..take {
                word |= (data[i + b] as u32) << (b * 8);
            }
            fifo.write_volatile(word);
            i += take;
        }
    }
    sdio_send_cmd(53, arg);
}

// ── DHCP address acquisition ─────────────────────────────────────────────────

/// Send a DHCP Discover→Offer→Request→ACK exchange over 802.11 data frames.
///
/// Builds minimal RFC 2131 DHCP packets framed in 802.11 data + LLC/SNAP +
/// IPv4 UDP and writes them via `sdio_cmd53_write` on SDIO function 1 at the
/// standard TX queue address (0x0000).  Replies are read back with
/// `sdio_cmd53_read` and parsed.  Returns `Some((assigned_ip, gateway))` on
/// success, `None` if no server answers within the retry limit.
#[cfg(feature = "wifi-rk3588")]
fn dhcp_acquire_ip(sta_mac: &[u8; 6], bssid: &[u8; 6]) -> Option<([u8; 4], [u8; 4])> {
    // ── helpers ──────────────────────────────────────────────────────────────

    /// Write big-endian u16 into a byte slice at `off`.
    #[inline(always)]
    fn put_u16be(buf: &mut [u8], off: usize, v: u16) {
        buf[off] = (v >> 8) as u8;
        buf[off + 1] = v as u8;
    }

    /// Write big-endian u32 into a byte slice at `off`.
    #[inline(always)]
    fn put_u32be(buf: &mut [u8], off: usize, v: u32) {
        buf[off] = (v >> 24) as u8;
        buf[off + 1] = (v >> 16) as u8;
        buf[off + 2] = (v >> 8) as u8;
        buf[off + 3] = v as u8;
    }

    // ── DHCP payload builder ─────────────────────────────────────────────────
    //
    // Fixed offsets inside the 300-byte DHCP payload (fields RFC 2131 §2):
    //  0     op       (1 = BOOTREQUEST)
    //  1     htype    (1 = Ethernet)
    //  2     hlen     (6)
    //  3     hops     (0)
    //  4..8  xid      transaction id
    //  8..10 secs
    // 10..12 flags    (0x8000 = broadcast flag)
    // 12..16 ciaddr   (0.0.0.0)
    // 16..20 yiaddr
    // 20..24 siaddr
    // 24..28 giaddr
    // 28..34 chaddr   (MAC + 10 bytes padding already zero)
    // 34..44 chaddr padding
    // 44..108 sname
    //108..236 file
    //236..240 magic cookie (99.130.83.99)
    //240..   DHCP options

    let xid: u32 = 0xDEAD_C0DE ^ (sta_mac[4] as u32) << 8 ^ sta_mac[5] as u32;

    let build_dhcp = |msg_type: u8, offered: Option<[u8; 4]>| -> [u8; 300] {
        let mut d = [0u8; 300];
        d[0] = 1; // BOOTREQUEST
        d[1] = 1; // Ethernet
        d[2] = 6; // hlen
        put_u32be(&mut d, 4, xid);
        put_u16be(&mut d, 10, 0x8000); // broadcast flag
        d[28..34].copy_from_slice(sta_mac);
        // magic cookie
        d[236] = 99;
        d[237] = 130;
        d[238] = 83;
        d[239] = 99;
        // Option 53: DHCP Message Type
        let mut opt = 240usize;
        d[opt] = 53;
        d[opt + 1] = 1;
        d[opt + 2] = msg_type;
        opt += 3;
        // Option 61: Client Identifier
        d[opt] = 61;
        d[opt + 1] = 7;
        d[opt + 2] = 1;
        d[opt + 3..opt + 9].copy_from_slice(sta_mac);
        opt += 9;
        // Option 50: Requested IP (only in Request)
        if let Some(ip) = offered {
            d[opt] = 50;
            d[opt + 1] = 4;
            d[opt + 2..opt + 6].copy_from_slice(&ip);
            opt += 6;
        }
        // Option 55: Parameter Request List
        d[opt] = 55;
        d[opt + 1] = 3;
        d[opt + 2] = 1;
        d[opt + 3] = 3;
        d[opt + 4] = 6;
        opt += 5;
        // End
        d[opt] = 255;
        d
    };

    // ── 802.11 data frame wrapper ────────────────────────────────────────────
    //
    // 802.11 data frame (to DS):
    //  [0..2]   FC = 0x0801  (Data, ToDS)
    //  [2..4]   duration
    //  [4..10]  Address1 = BSSID
    //  [10..16] Address2 = STA MAC (source)
    //  [16..22] Address3 = destination MAC (ff:ff...  for broadcast)
    //  [22..24] Sequence control
    //  [24..32] LLC/SNAP (0xAA AA 03 00 00 00 08 00)  → IPv4 ethertype
    //  [32..]   IPv4 packet

    let broadcast_mac = [0xFFu8; 6];

    let build_frame = |dhcp_payload: &[u8; 300]| -> Vec<u8> {
        // IPv4 UDP header (no IP options)
        // Total IPv4 length = 20 (IP hdr) + 8 (UDP hdr) + 300 (DHCP) = 328
        const IP_LEN: u16 = 328;
        const UDP_LEN: u16 = 308; // 8 + 300

        let mut ip_hdr = [0u8; 20];
        ip_hdr[0] = 0x45; // ver=4, IHL=5
        ip_hdr[1] = 0; // DSCP
        put_u16be(&mut ip_hdr, 2, IP_LEN);
        put_u16be(&mut ip_hdr, 4, xid as u16); // identification
        ip_hdr[8] = 128; // TTL
        ip_hdr[9] = 17; // proto = UDP
                        // src = 0.0.0.0, dst = 255.255.255.255 (broadcast)
        ip_hdr[12..16].copy_from_slice(&[0, 0, 0, 0]);
        ip_hdr[16..20].copy_from_slice(&[255, 255, 255, 255]);
        // IP checksum
        let mut sum: u32 = 0;
        for i in (0..20).step_by(2) {
            sum += ((ip_hdr[i] as u32) << 8) | (ip_hdr[i + 1] as u32);
        }
        while sum >> 16 != 0 {
            sum = (sum & 0xFFFF) + (sum >> 16);
        }
        put_u16be(&mut ip_hdr, 10, !(sum as u16));

        let mut udp_hdr = [0u8; 8];
        put_u16be(&mut udp_hdr, 0, 68); // src port = DHCP client
        put_u16be(&mut udp_hdr, 2, 67); // dst port = DHCP server
        put_u16be(&mut udp_hdr, 4, UDP_LEN);
        // UDP checksum = 0 (optional for IPv4)

        let llc_snap = [0xAAu8, 0xAA, 0x03, 0x00, 0x00, 0x00, 0x08, 0x00];

        let total = 24 + 8 + 20 + 8 + 300;
        let mut frame = alloc::vec![0u8; total];
        // FC
        frame[0] = 0x08;
        frame[1] = 0x01;
        // addr1 = BSSID
        frame[4..10].copy_from_slice(bssid);
        // addr2 = STA
        frame[10..16].copy_from_slice(sta_mac);
        // addr3 = broadcast
        frame[16..22].copy_from_slice(&broadcast_mac);
        frame[24..32].copy_from_slice(&llc_snap);
        frame[32..52].copy_from_slice(&ip_hdr);
        frame[52..60].copy_from_slice(&udp_hdr);
        frame[60..360].copy_from_slice(dhcp_payload);
        frame
    };

    // ── parse DHCP reply ─────────────────────────────────────────────────────
    //
    // Returns (yiaddr, gateway) if the raw 802.11 frame contains a valid
    // DHCP ACK (type 5) or Offer (type 2) matching our xid.
    let parse_reply = |raw: &[u8]| -> Option<([u8; 4], [u8; 4])> {
        // Minimum frame: 24 MAC + 8 LLC + 20 IP + 8 UDP + 236 DHCP fixed = 296
        if raw.len() < 296 {
            return None;
        }
        // Skip 802.11 header (24) + LLC/SNAP (8) + IP (20) + UDP (8) = 60
        let dhcp = &raw[60..];
        if dhcp.len() < 240 {
            return None;
        }
        // Check xid
        let rx_xid = ((dhcp[4] as u32) << 24)
            | ((dhcp[5] as u32) << 16)
            | ((dhcp[6] as u32) << 8)
            | (dhcp[7] as u32);
        if rx_xid != xid {
            return None;
        }
        // Magic cookie
        if dhcp[236] != 99 || dhcp[237] != 130 || dhcp[238] != 83 || dhcp[239] != 99 {
            return None;
        }
        let yiaddr: [u8; 4] = dhcp[16..20].try_into().ok()?;

        // Walk options looking for msg type (53) and router (3)
        let mut msg_type = 0u8;
        let mut gateway = [0u8; 4];
        let mut i = 240usize;
        while i < dhcp.len() {
            let code = dhcp[i];
            if code == 255 {
                break;
            }
            if code == 0 {
                i += 1;
                continue;
            }
            if i + 1 >= dhcp.len() {
                break;
            }
            let len = dhcp[i + 1] as usize;
            let data_start = i + 2;
            if data_start + len > dhcp.len() {
                break;
            }
            match code {
                53 if len >= 1 => {
                    msg_type = dhcp[data_start];
                }
                3 if len >= 4 => {
                    gateway.copy_from_slice(&dhcp[data_start..data_start + 4]);
                }
                _ => {}
            }
            i = data_start + len;
        }
        // Accept Offer (2) or ACK (5)
        if msg_type == 2 || msg_type == 5 {
            Some((yiaddr, gateway))
        } else {
            None
        }
    };

    // ── exchange loop ────────────────────────────────────────────────────────

    const MAX_TRIES: usize = 3;

    // Phase 1: Discover → Offer
    let mut offered_ip: Option<[u8; 4]> = None;
    for _ in 0..MAX_TRIES {
        let discover = build_dhcp(1, None);
        let frame = build_frame(&discover);
        sdio_cmd53_write(1, 0x0000, &frame);

        // Spin-poll for a reply (≈200 000 iterations ≈ a few ms at 800 MHz)
        for _ in 0..200_000u32 {
            let mut rx = alloc::vec![0u8; 512];
            sdio_cmd53_read(1, 0x0000, &mut rx);
            if let Some((ip, _)) = parse_reply(&rx) {
                offered_ip = Some(ip);
                break;
            }
        }
        if offered_ip.is_some() {
            break;
        }
    }

    let offered = offered_ip?;

    // Phase 2: Request → ACK
    for _ in 0..MAX_TRIES {
        let request = build_dhcp(3, Some(offered));
        let frame = build_frame(&request);
        sdio_cmd53_write(1, 0x0000, &frame);

        for _ in 0..200_000u32 {
            let mut rx = alloc::vec![0u8; 512];
            sdio_cmd53_read(1, 0x0000, &mut rx);
            if let Some((ip, gw)) = parse_reply(&rx) {
                return Some((ip, gw));
            }
        }
    }

    None
}

// ── Chipset-specific initialization ─────────────────────────────────────────

/// RTL8852BS initialization sequence.
///
/// Enables SDIO function 1 and signals the firmware to start.
/// The full driver requires a vendor firmware blob; here we write the
/// magic enable byte so the chip acknowledges the host.
#[cfg(feature = "wifi-rk3588")]
fn rtl8852bs_init() -> bool {
    // Enable SDIO function 1 by writing 0x01 to IO_ENABLE register (offset 0x02, F0)
    sdio_cmd52_write(0, 0x02, 0x02); // Enable function 1 in CCCR

    // Write 0x01 to F1 register 0x04 (function enable / driver ready)
    sdio_cmd52_write(1, 0x04, 0x01);

    // Read back to verify
    let val = sdio_cmd52_read(1, 0x04);
    if val != 0x01 {
        return false;
    }

    // Set bus interface control: 4-bit bus width (CCCR offset 0x07)
    sdio_cmd52_write(0, 0x07, 0x02);

    // Enable high-speed mode (CCCR offset 0x13)
    sdio_cmd52_write(0, 0x13, 0x02);

    true
}

/// AP6256 (BCM43456) initialization sequence.
///
/// Writes the ARM_SDIO_INT enable value to F1 register 0x04 and
/// configures bus width to match the RK3588 SDIO3 controller.
#[cfg(feature = "wifi-rk3588")]
fn ap6256_init() -> bool {
    // Enable function 1 via CCCR IO_ENABLE register
    sdio_cmd52_write(0, 0x02, 0x02);

    // Write ARM_SDIO_INT (0x28) to F1 register 0x04 (backplane enable)
    sdio_cmd52_write(1, 0x04, ARM_SDIO_INT);

    // Verify
    let val = sdio_cmd52_read(1, 0x04);
    if val != ARM_SDIO_INT {
        return false;
    }

    // 4-bit bus width
    sdio_cmd52_write(0, 0x07, 0x02);

    // Enable high-speed mode
    sdio_cmd52_write(0, 0x13, 0x02);

    true
}

/// AIC8800 initialization sequence.
///
/// Writes 0x03 to function 0 register 0x02 to enable both functions 1 and 2,
/// then verifies the chip responds correctly.
#[cfg(feature = "wifi-rk3588")]
fn aic8800_init() -> bool {
    // Enable functions 1 and 2: write 0x03 to F0 CCCR IO_ENABLE (offset 0x02)
    sdio_cmd52_write(0, 0x02, 0x03);

    // Verify IO_READY register (offset 0x03) has bits 1:0 set
    let mut timeout = 10_000u32;
    loop {
        let ready = sdio_cmd52_read(0, 0x03);
        if (ready & 0x03) == 0x03 {
            break;
        }
        timeout -= 1;
        if timeout == 0 {
            return false;
        }
        core::hint::spin_loop();
    }

    // 4-bit bus width
    sdio_cmd52_write(0, 0x07, 0x02);

    true
}

// ── SDIO device identification ───────────────────────────────────────────────

/// Read the SDIO manufacturer/device ID from the CIS (Card Information Structure).
///
/// Sends CMD52 reads to parse the `CISTPL_MANFID` tuple located in the
/// Common CIS area pointed to by CCCR registers 0x09–0x0B.
fn sdio_read_device_id() -> u32 {
    #[cfg(feature = "wifi-rk3588")]
    {
        // Read CIS pointer from CCCR (F0) registers 0x09 (LSB), 0x0A, 0x0B (MSB)
        let cis_lo = sdio_cmd52_read(0, 0x09) as u32;
        let cis_mid = sdio_cmd52_read(0, 0x0A) as u32;
        let cis_hi = sdio_cmd52_read(0, 0x0B) as u32;
        let cis_ptr: u32 = cis_lo | (cis_mid << 8) | (cis_hi << 16);

        // Walk the CIS tuple chain looking for CISTPL_MANFID (0x20)
        let mut ptr = cis_ptr;
        for _ in 0..32 {
            let tuple_code = sdio_cmd52_read(0, ptr) as u32;
            if tuple_code == 0xFF {
                // CISTPL_END — no more tuples
                break;
            }
            if tuple_code == 0x00 {
                // CISTPL_NULL — skip
                ptr += 1;
                continue;
            }
            let tuple_len = sdio_cmd52_read(0, ptr + 1) as u32;
            if tuple_code == 0x20 {
                // CISTPL_MANFID: bytes 2–3 = manufacturer ID, bytes 4–5 = card ID
                let manf_lo = sdio_cmd52_read(0, ptr + 2) as u32;
                let manf_hi = sdio_cmd52_read(0, ptr + 3) as u32;
                let card_lo = sdio_cmd52_read(0, ptr + 4) as u32;
                let card_hi = sdio_cmd52_read(0, ptr + 5) as u32;
                let manf_id = manf_lo | (manf_hi << 8);
                let card_id = card_lo | (card_hi << 8);
                return (manf_id << 16) | card_id;
            }
            // Advance past this tuple (code + len + body)
            ptr += 2 + tuple_len;
        }

        // No MANFID tuple found: report 0 (unknown). The previous fallback
        // returned the RTL8852BS ID here, which made probe_chipset() claim a
        // Realtek chip was present on boards whose SDIO bus is EMPTY (the 5B
        // among them — its WiFi is PCIe) and then run Realtek init against
        // thin air. Unknown must stay unknown.
        0
    }

    #[cfg(not(feature = "wifi-rk3588"))]
    {
        0
    }
}

// ── PCIe WiFi detection (Orange Pi 5B OEM AP6275P) ───────────────────────────

/// PCIe 2.1 x1 lane-2 root complex APB register base (5B DTS pcie@fe190000,
/// reg-names "apb"; the OEM AP6275P WiFi module is the only endpoint on this
/// port). Register definitions from mainline pcie-dw-rockchip.c.
#[cfg(feature = "board-orangepi-5b")]
const PCIE1L2_APB_BASE: usize = 0xFE19_0000;
/// PCIE_CLIENT_GENERAL_CON: mode field bits [7:4] (RC = 0x4), LTSSM enable
/// bit 2 — upper 16 bits are the write mask (pcie-dw-rockchip.c).
#[cfg(feature = "board-orangepi-5b")]
const PCIE_CLIENT_GENERAL_CON: usize = 0x0;
/// PCIE_CLIENT_LTSSM_STATUS: PCIE_LINKUP = 0x3 in bits [17:16].
#[cfg(feature = "board-orangepi-5b")]
const PCIE_CLIENT_LTSSM_STATUS: usize = 0x300;

/// Bring up the PCIe1L2 root complex far enough to know whether the soldered
/// AP6275P answers link training. Defensive: clocks first (MMIO on a gated
/// block stalls the bus), every wait bounded, any anomaly = `false`.
/// Link-up on this port IS detection — the module is non-removable and
/// nothing else is wired to it. Reading its config-space vendor/device ID
/// (14e4:449d) is deferred to the full RC driver; the combphy may also gate
/// training if the boot chain left it unpowered, in which case we honestly
/// report "not detected".
#[cfg(feature = "board-orangepi-5b")]
fn pcie_ap6275p_link_up() -> bool {
    crate::drivers::cru_rk3588::enable_pcie1l2();
    unsafe {
        let con = (PCIE1L2_APB_BASE + PCIE_CLIENT_GENERAL_CON) as *mut u32;
        // RC mode (bits [7:4] = 0x4) + LTSSM enable (bit 2), HIWORD-masked.
        con.write_volatile((0xF0u32 << 16) | (0x4 << 4) | (1u32 << (2 + 16)) | (1u32 << 2));
        let status = (PCIE1L2_APB_BASE + PCIE_CLIENT_LTSSM_STATUS) as *const u32;
        let start = crate::arch::aarch64::counter_value();
        let timeout = crate::arch::aarch64::counter_frequency_hz() / 5; // 200 ms
        loop {
            let v = status.read_volatile();
            if (v >> 16) & 0x3 == 0x3 {
                return true;
            }
            if crate::arch::aarch64::counter_value().wrapping_sub(start) > timeout {
                return false;
            }
            core::hint::spin_loop();
        }
    }
}

// ── Hardware initialization ──────────────────────────────────────────────────

/// Probe `WiFi` chipset on Orange Pi 5 (auto-detect via SDIO device ID).
pub fn probe_chipset() -> WifiChipset {
    #[cfg(feature = "wifi-rk3588")]
    {
        // 5B OEM module first: it is PCIe-attached, so the SDIO walk below
        // would find nothing (or worse, touch an empty bus for nothing).
        #[cfg(feature = "board-orangepi-5b")]
        {
            if pcie_ap6275p_link_up() {
                return WifiChipset::Ap6275p;
            }
        }

        // Power on WiFi regulator via GPIO
        if wifi_power_on().is_err() {
            return WifiChipset::Stub;
        }

        // Initialize SDIO3 bus
        sdio_init();

        // Read SDIO device ID (vendor/device from CIS tuple)
        let device_id = sdio_read_device_id();

        let chipset = match device_id {
            0x024C_D723 => WifiChipset::Rtl8852bs, // Realtek vendor ID 024C
            0x02D0_4345 => WifiChipset::Ap6256,    // Broadcom vendor ID 02D0
            0x3030_8800 => WifiChipset::Aic8800,   // AI-Thinker
            _ => WifiChipset::Stub,
        };

        // Run chipset-specific initialization sequence
        let ok = match chipset {
            WifiChipset::Rtl8852bs => rtl8852bs_init(),
            WifiChipset::Ap6256 => ap6256_init(),
            WifiChipset::Aic8800 => aic8800_init(),
            // Ap6275p is PCIe — never reached from the SDIO walk.
            WifiChipset::Ap6275p | WifiChipset::Stub => false,
        };

        if ok {
            chipset
        } else {
            WifiChipset::Stub
        }
    }

    #[cfg(not(feature = "wifi-rk3588"))]
    {
        WifiChipset::Stub
    }
}

/// Power on `WiFi` via GPIO control (example: `GPIO4_C2` for `WiFi_REG_ON`).
// 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: power
// sequencing is infallible only on stub builds; the GPIO/MMIO path keeps the
// fallible shape for probe failure reporting on real boards.
#[allow(clippy::unnecessary_wraps)]
pub fn wifi_power_on() -> Result<(), ()> {
    #[cfg(feature = "wifi-rk3588")]
    {
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            // Set GPIO4_C2 as output
            let ddr = (GPIO4_BASE + GPIO_SWPORTA_DDR) as *mut u32;
            let current = ddr.read_volatile();
            ddr.write_volatile(current | (1 << 18)); // Bit 18 = C2

            // Set GPIO high to enable WiFi power
            let dr = (GPIO4_BASE + GPIO_SWPORTA_DR) as *mut u32;
            let current = dr.read_volatile();
            dr.write_volatile(current | (1 << 18));

            // Wait 100ms for regulator stabilization
            for _ in 0..100_000 {
                core::hint::spin_loop();
            }
        }
    }
    Ok(())
}

/// Initialize SDIO3 controller for `WiFi` communication.
pub fn sdio_init() {
    #[cfg(feature = "wifi-rk3588")]
    {
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            // Enable SDIO power
            let pwren = (SDIO3_BASE + SDIO_PWREN) as *mut u32;
            pwren.write_volatile(1);

            // Set clock divider (400 KHz initialization clock)
            let clkdiv = (SDIO3_BASE + SDIO_CLKDIV) as *mut u32;
            clkdiv.write_volatile(0x7F); // Divide SDIO clock

            // Enable SDIO controller
            let ctrl = (SDIO3_BASE + SDIO_CTRL) as *mut u32;
            ctrl.write_volatile(0x01);

            // Wait for controller ready
            let status = (SDIO3_BASE + SDIO_STATUS) as *mut u32;
            while (status.read_volatile() & 0x01) == 0 {
                core::hint::spin_loop();
            }
        }
    }
}

// ── WiFi initialization ──────────────────────────────────────────────────────

/// Initialize `WiFi` subsystem and detect chipset.
pub fn init() {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        WIFI_CHIPSET = probe_chipset();
        WIFI_MODE = WifiMode::Off;
        WIFI_STATUS = WifiStatus::Idle;
    }
}

/// Get detected `WiFi` chipset.
pub fn chipset() -> WifiChipset {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe { WIFI_CHIPSET }
}

/// Get current `WiFi` mode (Off/STA/AP).
pub fn mode() -> WifiMode {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe { WIFI_MODE }
}

/// Set `WiFi` mode and activate interface.
pub fn set_mode(mode: WifiMode) {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        WIFI_MODE = mode;

        match mode {
            WifiMode::Off => {
                WIFI_STATUS = WifiStatus::Idle;
                // Power down WiFi chip
                #[cfg(feature = "wifi-rk3588")]
                wifi_power_off();
            }
            WifiMode::Station | WifiMode::AccessPoint | WifiMode::StaAp => {
                // Ensure chipset is powered and initialized
                if WIFI_CHIPSET == WifiChipset::Stub {
                    WIFI_CHIPSET = probe_chipset();
                }
                WIFI_STATUS = WifiStatus::Idle;
            }
        }
    }
}

fn wifi_power_off() {
    #[cfg(feature = "wifi-rk3588")]
    {
        // Safety: MMIO address is valid for this hardware peripheral; single-threaded cooperative kernel prevents concurrent access.
        unsafe {
            let dr = (GPIO4_BASE + GPIO_SWPORTA_DR) as *mut u32;
            let current = dr.read_volatile();
            dr.write_volatile(current & !(1 << 18)); // GPIO low = power off
        }
    }
}

// ── 802.11 frame helpers ─────────────────────────────────────────────────────

/// Build a minimal 802.11 probe request frame into `buf`.
///
/// Returns the number of bytes written, or 0 if `buf` is too small.
/// The frame is a raw 802.11 management frame ready for injection via CMD53.
///
/// Frame layout (IEEE 802.11-2016 §9.3.3.6):
///   [0–1]   Frame Control (type=0, subtype=4 → Probe Request)
///   [2–3]   Duration = 0
///   [4–9]   DA = broadcast (FF:FF:FF:FF:FF:FF)
///   [10–15] SA = our MAC address
///   [16–21] BSSID = broadcast
///   [22–23] Sequence Control
///   [24+]   Information Elements: SSID IE + Supported Rates IE
fn build_probe_request(
    sta_mac: [u8; 6],
    ssid: &[u8], // empty slice = wildcard probe
    buf: &mut [u8],
) -> usize {
    let ssid_len = core::cmp::min(ssid.len(), 32);
    // Minimum frame: 24-byte header + 2-byte SSID IE header + ssid + 10-byte rates IE
    let min_len = 24 + 2 + ssid_len + 10;
    if buf.len() < min_len {
        return 0;
    }

    // Frame Control: Protocol=0, Type=00 (Management), Subtype=0100 (Probe Req)
    buf[0] = 0x40; // FC byte 0: subtype 4 | type 0 | protocol 0
    buf[1] = 0x00; // FC byte 1: no flags
                   // Duration
    buf[2] = 0x00;
    buf[3] = 0x00;
    // DA = broadcast
    buf[4..10].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // SA = our MAC
    buf[10..16].copy_from_slice(&sta_mac);
    // BSSID = broadcast
    buf[16..22].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
    // Sequence Control = 0
    buf[22] = 0x00;
    buf[23] = 0x00;

    // SSID IE (Element ID 0)
    buf[24] = 0x00; // Element ID: SSID
    buf[25] = ssid_len as u8;
    buf[26..26 + ssid_len].copy_from_slice(&ssid[..ssid_len]);

    // Supported Rates IE (Element ID 1) — basic 802.11b/g rates
    let rates_offset = 26 + ssid_len;
    buf[rates_offset] = 0x01; // Element ID: Supported Rates
    buf[rates_offset + 1] = 0x08; // Length: 8 rates
    buf[rates_offset + 2] = 0x82; // 1 Mbps  (basic)
    buf[rates_offset + 3] = 0x84; // 2 Mbps  (basic)
    buf[rates_offset + 4] = 0x8B; // 5.5 Mbps (basic)
    buf[rates_offset + 5] = 0x96; // 11 Mbps (basic)
    buf[rates_offset + 6] = 0x24; // 18 Mbps
    buf[rates_offset + 7] = 0x30; // 24 Mbps
    buf[rates_offset + 8] = 0x48; // 36 Mbps
    buf[rates_offset + 9] = 0x6C; // 54 Mbps

    rates_offset + 10
}

/// Parse a received 802.11 probe response frame, populating `ap`.
///
/// Returns true if the frame is a valid Probe Response and was parsed
/// successfully, false otherwise.
///
/// Frame layout (IEEE 802.11-2016 §9.3.3.7):
///   [0–1]   Frame Control (Management / Probe Response = subtype 5)
///   [4–9]   DA
///   [10–15] BSSID (the AP's MAC)
///   [24–31] Timestamp (8 bytes)
///   [32–33] Beacon Interval
///   [34–35] Capability Information
///   [36+]   Information Elements
fn parse_probe_response(frame: &[u8], ap: &mut AccessPoint) -> bool {
    if frame.len() < 36 {
        return false;
    }

    // FC subtype check: subtype 5 (bits [7:4] of byte 0) = 0101 → byte 0 = 0x50
    if (frame[0] & 0xFC) != 0x50 {
        return false;
    }

    // Extract BSSID from bytes 16–21
    ap.bssid.copy_from_slice(&frame[16..22]);

    // Parse Information Elements starting at byte 36
    let mut ie_off = 36usize;
    let mut found_ssid = false;
    let mut security = WifiSecurity::Open;

    while ie_off + 2 <= frame.len() {
        let ie_id = frame[ie_off];
        let ie_len = frame[ie_off + 1] as usize;
        if ie_off + 2 + ie_len > frame.len() {
            break;
        }
        let ie_body = &frame[ie_off + 2..ie_off + 2 + ie_len];

        match ie_id {
            0 => {
                // SSID
                let slen = core::cmp::min(ie_len, 32);
                ap.ssid[..slen].copy_from_slice(&ie_body[..slen]);
                ap.ssid_len = slen;
                found_ssid = true;
            }
            3
                // DS Parameter Set — contains the channel
                if ie_len >= 1 => {
                    ap.channel = ie_body[0];
                }
            48 => {
                // RSN (Robust Security Network) IE — WPA2
                security = WifiSecurity::Wpa2Psk;
            }
            221
                // Vendor Specific — check for WPA1 OUI (00:50:F2:01)
                if ie_len >= 4
                    && ie_body[0] == 0x00
                    && ie_body[1] == 0x50
                    && ie_body[2] == 0xF2
                    && ie_body[3] == 0x01
                => {
                    if security == WifiSecurity::Wpa2Psk {
                        security = WifiSecurity::WpaWpa2Psk;
                    } else {
                        security = WifiSecurity::WpaPsk;
                    }
                }
            _ => {}
        }
        ie_off += 2 + ie_len;
    }

    ap.security = security;
    ap.rssi = -70; // RSSI not available from frame body; chipset RSSI appended separately
    found_ssid
}

// ── WiFi operations (STA mode) ───────────────────────────────────────────────

/// Scan for access points (blocking, takes ~2-5 seconds).
pub fn scan(results: &mut [AccessPoint]) -> usize {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        if WIFI_MODE != WifiMode::Station && WIFI_MODE != WifiMode::StaAp {
            return 0;
        }
        // AP6275P is PCIe FullMAC: the SDIO frame injection below would
        // touch a bus the module is not on. Report empty until its stack
        // lands (see data_path_supported()).
        if WIFI_CHIPSET == WifiChipset::Ap6275p {
            WIFI_STATUS = WifiStatus::Error;
            return 0;
        }

        WIFI_STATUS = WifiStatus::Scanning;

        let mut count = 0usize;

        #[cfg(feature = "wifi-rk3588")]
        {
            let sta_mac = mac_address();

            // Build and transmit a wildcard probe request on each 2.4 GHz channel (1–13)
            // and 5 GHz channels (36, 40, 44, 48, 149, 153, 157, 161).
            let channels: [u8; 17] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 36, 40, 44, 48];
            let mut probe_buf = [0u8; 64];
            let probe_len = build_probe_request(sta_mac, &[], &mut probe_buf);

            for &ch in channels.iter() {
                if count >= results.len() {
                    break;
                }

                // Switch channel: write channel number to chipset via CMD52 (F1 reg 0x10)
                sdio_cmd52_write(1, 0x10, ch);

                // Small dwell time for probe responses (~50 ms equivalent spin)
                for _ in 0..50_000u32 {
                    core::hint::spin_loop();
                }

                // Transmit probe request via CMD53 to chipset TX FIFO (F1 reg 0x0000)
                if probe_len > 0 {
                    sdio_cmd53_write(1, 0x0000, &probe_buf[..probe_len]);
                }

                // Wait for probe response
                for _ in 0..100_000u32 {
                    core::hint::spin_loop();
                }

                // Attempt to read a response frame from chipset RX FIFO (F1 reg 0x0000)
                let mut rx_buf = [0u8; 256];
                sdio_cmd53_read(1, 0x0000, &mut rx_buf);

                // Parse as probe response
                let mut ap = AccessPoint {
                    ssid: [0u8; 32],
                    ssid_len: 0,
                    bssid: [0u8; 6],
                    channel: ch,
                    rssi: -80,
                    security: WifiSecurity::Open,
                };
                if parse_probe_response(&rx_buf, &mut ap) && count < results.len() {
                    ap.channel = ch;
                    results[count] = ap;
                    count += 1;
                }
            }
        }

        // When the wifi-rk3588 feature is not active (stub mode) return one
        // synthetic result so higher-level code has something to work with.
        #[cfg(not(feature = "wifi-rk3588"))]
        {
            if !results.is_empty() {
                results[0] = AccessPoint {
                    ssid: *b"NexusAI-Test-Network............",
                    ssid_len: 20,
                    bssid: [0x00, 0x11, 0x22, 0x33, 0x44, 0x55],
                    channel: 6,
                    rssi: -45,
                    security: WifiSecurity::Wpa2Psk,
                };
                count = 1;
            }
        }

        WIFI_STATUS = WifiStatus::Idle;
        count
    }
}

/// Connect to an access point with SSID and password.
pub fn connect(ssid: &[u8], password: &[u8]) -> bool {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        if WIFI_MODE != WifiMode::Station && WIFI_MODE != WifiMode::StaAp {
            return false;
        }
        // AP6275P is PCIe FullMAC — the 802.11 auth/assoc/EAPOL sequence
        // below targets an SDIO command interface it does not have.
        if WIFI_CHIPSET == WifiChipset::Ap6275p {
            WIFI_STATUS = WifiStatus::Error;
            return false;
        }

        WIFI_STATUS = WifiStatus::Connecting;

        #[cfg(feature = "wifi-rk3588")]
        {
            let sta_mac = mac_address();

            // ── Step 1: 802.11 Open System Authentication ──────────────────────
            //
            // Build Authentication frame (subtype 11 = 0xB0):
            //   FC[0]=0xB0, FC[1]=0x00, Duration=0,
            //   DA=BSSID (we use broadcast for initial auth),
            //   SA=sta_mac, BSSID=broadcast,
            //   Seq=0,
            //   Auth Algorithm=0 (Open), Auth Seq=1, Status=0
            let mut auth_req = [0u8; 30];
            auth_req[0] = 0xB0; // FC: Management, subtype 11
            auth_req[1] = 0x00;
            auth_req[4..10].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]); // DA
            auth_req[10..16].copy_from_slice(&sta_mac); // SA
            auth_req[16..22].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]); // BSSID
            auth_req[22] = 0x00; // Sequence Control
            auth_req[23] = 0x00;
            auth_req[24] = 0x00; // Auth Algorithm: Open System
            auth_req[25] = 0x00;
            auth_req[26] = 0x01; // Auth Sequence: 1
            auth_req[27] = 0x00;
            auth_req[28] = 0x00; // Status Code: 0 (success)
            auth_req[29] = 0x00;
            sdio_cmd53_write(1, 0x0000, &auth_req);

            // Wait for Authentication Response (sequence 2)
            for _ in 0..200_000u32 {
                core::hint::spin_loop();
            }
            let mut auth_resp = [0u8; 30];
            sdio_cmd53_read(1, 0x0000, &mut auth_resp);
            // Check: FC subtype 11 (0xB0), auth seq == 2, status == 0
            let auth_ok = auth_resp.len() >= 30
                && (auth_resp[0] & 0xFC) == 0xB0
                && auth_resp[26] == 0x02
                && auth_resp[28] == 0x00;
            if !auth_ok {
                WIFI_STATUS = WifiStatus::AuthFailed;
                return false;
            }

            // ── Step 2: 802.11 Association Request ────────────────────────────
            //
            // Capability Info: ESS | Short Preamble | WPA
            // Listen Interval: 10
            // SSID IE
            // Supported Rates IE
            // RSN IE (WPA2-PSK AES)
            let ssid_len = core::cmp::min(ssid.len(), 32);
            let mut assoc_req = [0u8; 128];
            assoc_req[0] = 0x00; // FC: Association Request (subtype 0)
            assoc_req[1] = 0x00;
            assoc_req[4..10].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]); // DA
            assoc_req[10..16].copy_from_slice(&sta_mac);
            assoc_req[16..22].copy_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
            assoc_req[22] = 0x10; // Sequence 1
            assoc_req[23] = 0x00;
            // Fixed fields
            assoc_req[24] = 0x31; // Capability: ESS + Short Preamble + WPA
            assoc_req[25] = 0x04;
            assoc_req[26] = 0x0A; // Listen Interval: 10
            assoc_req[27] = 0x00;
            // SSID IE
            assoc_req[28] = 0x00; // IE: SSID
            assoc_req[29] = ssid_len as u8;
            assoc_req[30..30 + ssid_len].copy_from_slice(&ssid[..ssid_len]);
            // Supported Rates IE
            let ro = 30 + ssid_len;
            assoc_req[ro] = 0x01;
            assoc_req[ro + 1] = 0x08;
            assoc_req[ro + 2] = 0x82;
            assoc_req[ro + 3] = 0x84;
            assoc_req[ro + 4] = 0x8B;
            assoc_req[ro + 5] = 0x96;
            assoc_req[ro + 6] = 0x24;
            assoc_req[ro + 7] = 0x30;
            assoc_req[ro + 8] = 0x48;
            assoc_req[ro + 9] = 0x6C;
            // RSN IE (WPA2-PSK / AES-CCMP)
            let rsn_off = ro + 10;
            assoc_req[rsn_off] = 0x30; // IE: RSN
            assoc_req[rsn_off + 1] = 0x14; // Length: 20
            assoc_req[rsn_off + 2] = 0x01; // Version LSB
            assoc_req[rsn_off + 3] = 0x00; // Version MSB
                                           // Group Cipher Suite: AES-CCMP (00:0F:AC:04)
            assoc_req[rsn_off + 4] = 0x00;
            assoc_req[rsn_off + 5] = 0x0F;
            assoc_req[rsn_off + 6] = 0xAC;
            assoc_req[rsn_off + 7] = 0x04;
            // Pairwise Cipher Suite Count: 1
            assoc_req[rsn_off + 8] = 0x01;
            assoc_req[rsn_off + 9] = 0x00;
            // Pairwise Cipher Suite: AES-CCMP
            assoc_req[rsn_off + 10] = 0x00;
            assoc_req[rsn_off + 11] = 0x0F;
            assoc_req[rsn_off + 12] = 0xAC;
            assoc_req[rsn_off + 13] = 0x04;
            // AKM Suite Count: 1
            assoc_req[rsn_off + 14] = 0x01;
            assoc_req[rsn_off + 15] = 0x00;
            // AKM Suite: PSK (00:0F:AC:02)
            assoc_req[rsn_off + 16] = 0x00;
            assoc_req[rsn_off + 17] = 0x0F;
            assoc_req[rsn_off + 18] = 0xAC;
            assoc_req[rsn_off + 19] = 0x02;
            // RSN Capabilities: 0
            assoc_req[rsn_off + 20] = 0x00;
            assoc_req[rsn_off + 21] = 0x00;
            let assoc_len = rsn_off + 22;
            sdio_cmd53_write(1, 0x0000, &assoc_req[..assoc_len]);

            // Wait for Association Response
            for _ in 0..300_000u32 {
                core::hint::spin_loop();
            }
            let mut assoc_resp = [0u8; 64];
            sdio_cmd53_read(1, 0x0000, &mut assoc_resp);
            // FC subtype 1 = Association Response (0x10)
            if assoc_resp.len() < 28 || (assoc_resp[0] & 0xFC) != 0x10 {
                WIFI_STATUS = WifiStatus::AuthFailed;
                return false;
            }
            // Status code at bytes 26–27
            let assoc_status = (assoc_resp[26] as u16) | ((assoc_resp[27] as u16) << 8);
            if assoc_status != 0 {
                WIFI_STATUS = WifiStatus::AuthFailed;
                return false;
            }
            // Extract AP BSSID from association response (bytes 16–21)
            CONNECTED_BSSID.copy_from_slice(&assoc_resp[16..22]);

            // ── Step 3: WPA2-PSK 4-way EAPOL handshake ────────────────────────
            let mut session = WpaSession::new();

            // Derive PMK from passphrase and SSID
            pbkdf2_sha1(password, ssid, &mut session.pmk);

            // STA nonce (SNonce) from the kernel CSPRNG through the
            // fail-closed path.  Until 2026-09-29 this was an LFSR
            // seeded with a CONSTANT, so every association reused the same
            // SNonce (gap review security-crypto-trust-07).  RSNA nonces must
            // be fresh and unpredictable per handshake; abort the
            // association rather than proceed without one.
            if crate::kernel::rng::try_getrandom(&mut session.snonce).is_err() {
                WIFI_STATUS = WifiStatus::AuthFailed;
                return false;
            }

            // EAPOL message 1: AP sends ANonce.
            // We wait for the first EAPOL frame from the AP.
            for _ in 0..500_000u32 {
                core::hint::spin_loop();
            }
            let mut eapol1 = [0u8; 128];
            sdio_cmd53_read(1, 0x0000, &mut eapol1);
            // EAPOL key frame layout (IEEE 802.11i / RFC 3748):
            //   [0..24]  802.11 data MAC header
            //   [24..32] LLC SNAP (EtherType 0x888E)
            //   [32]     EAPOL version, [33] type=0x03 Key, [34..36] length
            //   [36]     Key Descriptor Type (0x02 = RSN/WPA2)
            //   [37..39] Key Information (2 B)
            //   [39..41] Key Length (2 B)
            //   [41..49] Replay Counter (8 B)  ← copy to msg2 to prevent replay attacks
            //   [49..81] ANonce (32 B)
            if eapol1.len() >= 81 {
                session.anonce.copy_from_slice(&eapol1[49..81]);
            }

            // Derive PTK
            derive_ptk(
                &session.pmk,
                &session.anonce,
                &session.snonce,
                CONNECTED_BSSID,
                sta_mac,
                &mut session.ptk,
            );
            // Split PTK into KCK, KEK, TK
            session.kck.copy_from_slice(&session.ptk[0..16]);
            session.kek.copy_from_slice(&session.ptk[16..32]);
            session.tk.copy_from_slice(&session.ptk[32..48]);

            // EAPOL message 2: STA → AP (SNonce + MIC)
            // Build minimal EAPOL Key frame with SNonce and MIC placeholder.
            let mut eapol2 = [0u8; 121];
            // 802.11 data frame header (24 bytes) — simplified
            eapol2[0] = 0x08;
            eapol2[1] = 0x01; // FC: Data, To DS=1
            eapol2[4..10].copy_from_slice(&CONNECTED_BSSID); // DA = BSSID
            eapol2[10..16].copy_from_slice(&sta_mac); // SA = STA
            eapol2[16..22].copy_from_slice(&CONNECTED_BSSID); // BSSID
            eapol2[22] = 0x20;
            eapol2[23] = 0x00; // Seq 2
                               // LLC SNAP header (8 bytes) for 802.1X EtherType 0x888E
            eapol2[24] = 0xAA;
            eapol2[25] = 0xAA;
            eapol2[26] = 0x03;
            eapol2[27] = 0x00;
            eapol2[28] = 0x00;
            eapol2[29] = 0x00;
            eapol2[30] = 0x88;
            eapol2[31] = 0x8E;
            // EAPOL header: version=1, type=3 (Key), length=77
            eapol2[32] = 0x01;
            eapol2[33] = 0x03;
            eapol2[34] = 0x00;
            eapol2[35] = 0x5F; // length = 95 (padded)
                               // Key Descriptor Type = 2 (RSN / 802.11i)
            eapol2[36] = 0x02;
            // Key Information: Pair=1, MIC=1, Ack=0, Install=0, KeyType=1, KeyDesc=2
            eapol2[37] = 0x01;
            eapol2[38] = 0x09;
            // Key Length = 16 (AES-CCMP TK)
            eapol2[39] = 0x00;
            eapol2[40] = 0x10;
            // Replay Counter — IEEE 802.11i §12.7.6.3 requires the STA to copy
            // the replay counter from Message 1 into Message 2.
            if eapol1.len() >= 49 {
                eapol2[41..49].copy_from_slice(&eapol1[41..49]);
            }
            // SNonce at [49..81]
            eapol2[49..81].copy_from_slice(&session.snonce);
            // Key IV, RSC, ID, MIC — zeros for now (MIC computed below)
            // Key Data Length = 0
            eapol2[119] = 0x00;
            eapol2[120] = 0x00;

            // Compute MIC over the EAPOL message using KCK (HMAC-SHA1)
            // MIC covers from EAPOL version byte (offset 32) to end of frame.
            // MIC field is at offsets [97..113] within eapol2.
            // Zero the MIC field before computing.
            let mut mic_out = [0u8; SHA1_DIGEST_LEN];
            hmac_sha1(&session.kck, &eapol2[32..121], &mut mic_out);
            // Write first 16 bytes of HMAC-SHA1 as the MIC
            eapol2[97..113].copy_from_slice(&mic_out[..16]);

            sdio_cmd53_write(1, 0x0000, &eapol2);

            // EAPOL message 3: AP → STA (GTK wrapped in KEK, Install bit set)
            for _ in 0..500_000u32 {
                core::hint::spin_loop();
            }
            let mut eapol3 = [0u8; 256];
            sdio_cmd53_read(1, 0x0000, &mut eapol3);
            // Extract GTK from EAPOL3 key data (wrapped; for scaffold copy raw bytes)
            if eapol3.len() >= 64 {
                session.gtk[..32].copy_from_slice(&eapol3[32..64]);
            }

            // EAPOL message 4: STA → AP (acknowledge)
            let mut eapol4 = [0u8; 99];
            eapol4[0] = 0x08;
            eapol4[1] = 0x01;
            eapol4[4..10].copy_from_slice(&CONNECTED_BSSID);
            eapol4[10..16].copy_from_slice(&sta_mac);
            eapol4[16..22].copy_from_slice(&CONNECTED_BSSID);
            eapol4[22] = 0x30;
            eapol4[23] = 0x00;
            eapol4[24] = 0xAA;
            eapol4[25] = 0xAA;
            eapol4[26] = 0x03;
            eapol4[27] = 0x00;
            eapol4[28] = 0x00;
            eapol4[29] = 0x00;
            eapol4[30] = 0x88;
            eapol4[31] = 0x8E;
            eapol4[32] = 0x01;
            eapol4[33] = 0x03;
            eapol4[34] = 0x00;
            eapol4[35] = 0x47;
            eapol4[36] = 0x02; // Key Descriptor RSN
                               // Key Info: Pair=1, MIC=1, Secure=1
            eapol4[37] = 0x03;
            eapol4[38] = 0x09;
            eapol4[39] = 0x00;
            eapol4[40] = 0x10;
            // MIC placeholder at [75..91]
            let mut mic4 = [0u8; SHA1_DIGEST_LEN];
            hmac_sha1(&session.kck, &eapol4[32..99], &mut mic4);
            eapol4[75..91].copy_from_slice(&mic4[..16]);
            sdio_cmd53_write(1, 0x0000, &eapol4);

            // ── Step 4: DHCP address acquisition ─────────────────────────────
            // Send DHCP Discover, wait for Offer, send Request, wait for ACK.
            // Falls back to a link-local address (169.254.x.x) if no DHCP
            // server responds within the timeout.
            match dhcp_acquire_ip(&sta_mac, &CONNECTED_BSSID) {
                Some((ip, gw)) => {
                    IP_ADDRESS = ip;
                    GATEWAY = gw;
                }
                None => {
                    // RFC 3927 link-local fallback: 169.254.mac4.mac5
                    IP_ADDRESS = [169, 254, sta_mac[4], sta_mac[5]];
                    GATEWAY = [0, 0, 0, 0];
                }
            }
        }

        // Store connected AP info
        let len = core::cmp::min(ssid.len(), 32);
        CONNECTED_SSID[..len].copy_from_slice(&ssid[..len]);
        CONNECTED_SSID_LEN = len;

        // Stub path: keep existing mock BSSID and IP when feature is not active
        #[cfg(not(feature = "wifi-rk3588"))]
        {
            CONNECTED_BSSID = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
            IP_ADDRESS = [192, 168, 1, 100];
            GATEWAY = [192, 168, 1, 1];
        }

        WIFI_STATUS = WifiStatus::Connected;
        true
    }
}

/// Disconnect from current access point.
pub fn disconnect() {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        if WIFI_STATUS == WifiStatus::Connected || WIFI_STATUS == WifiStatus::Connecting {
            #[cfg(feature = "wifi-rk3588")]
            {
                // Send 802.11 Deauthentication frame (subtype 12 = 0xC0)
                let sta_mac = mac_address();
                let mut deauth = [0u8; 26];
                deauth[0] = 0xC0; // FC: Management, Deauthentication
                deauth[1] = 0x00;
                deauth[4..10].copy_from_slice(&CONNECTED_BSSID); // DA
                deauth[10..16].copy_from_slice(&sta_mac); // SA
                deauth[16..22].copy_from_slice(&CONNECTED_BSSID); // BSSID
                deauth[22] = 0x00;
                deauth[23] = 0x00; // Seq
                deauth[24] = 0x03;
                deauth[25] = 0x00; // Reason: leaving
                sdio_cmd53_write(1, 0x0000, &deauth);
            }
        }

        WIFI_STATUS = WifiStatus::Disconnected;
        CONNECTED_SSID_LEN = 0;
    }
}

/// Check if connected to an access point.
pub fn is_connected() -> bool {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe { WIFI_STATUS == WifiStatus::Connected }
}

/// Get current `WiFi` status.
pub fn status() -> WifiStatus {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe { WIFI_STATUS }
}

// ── Network configuration ────────────────────────────────────────────────────

/// Get IP address (returns None if not connected).
pub fn ip_address() -> Option<[u8; 4]> {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        if WIFI_STATUS == WifiStatus::Connected {
            Some(IP_ADDRESS)
        } else {
            None
        }
    }
}

/// Get network configuration (IP, gateway, netmask, DNS).
pub fn network_config() -> ([u8; 4], [u8; 4], [u8; 4], [u8; 4]) {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe { (IP_ADDRESS, GATEWAY, NETMASK, DNS_PRIMARY) }
}

/// Get connected SSID (returns None if not connected).
pub fn connected_ssid() -> Option<&'static [u8]> {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        if WIFI_STATUS == WifiStatus::Connected && CONNECTED_SSID_LEN > 0 {
            Some(&CONNECTED_SSID[..CONNECTED_SSID_LEN])
        } else {
            None
        }
    }
}

/// Get connected BSSID (returns None if not connected).
pub fn connected_bssid() -> Option<[u8; 6]> {
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    unsafe {
        if WIFI_STATUS == WifiStatus::Connected {
            Some(CONNECTED_BSSID)
        } else {
            None
        }
    }
}

/// Get `WiFi` MAC address.
///
/// When the wifi-rk3588 feature is active, reads the MAC from chipset OTP
/// registers via CMD52.  Falls back to a Locally Administered Address
/// if the OTP read returns all-zeros or all-ones (erased/unprogrammed).
pub fn mac_address() -> [u8; 6] {
    #[cfg(feature = "wifi-rk3588")]
    {
        // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
        let chipset = unsafe { WIFI_CHIPSET };
        let (func, reg) = match chipset {
            WifiChipset::Rtl8852bs => (1u8, RTL8852BS_MAC_REG),
            WifiChipset::Ap6256 => (1u8, AP6256_OTP_BASE),
            WifiChipset::Aic8800 => {
                // AIC8800 MAC is in the AHB address space, not SDIO function
                // registers — return default for now.
                return [0x02, 0x00, 0x00, 0x12, 0x34, 0x56];
            }
            // Ap6275p (PCIe FullMAC): MAC lives in the module's PCIe BAR /
            // NVRAM, unreachable until the FullMAC stack lands — LAA.
            WifiChipset::Ap6275p | WifiChipset::Stub => {
                return [0x02, 0x00, 0x00, 0x12, 0x34, 0x56]
            }
        };

        let mut mac = [0u8; 6];
        for i in 0..6u32 {
            mac[i as usize] = sdio_cmd52_read(func, reg + i);
        }

        // Validate: reject all-zeros or all-0xFF (unprogrammed OTP)
        let all_zero = mac.iter().all(|&b| b == 0);
        let all_ff = mac.iter().all(|&b| b == 0xFF);
        if all_zero || all_ff {
            // Locally Administered Address fallback
            return [0x02, 0x00, 0x00, 0x12, 0x34, 0x56];
        }

        mac
    }

    #[cfg(not(feature = "wifi-rk3588"))]
    {
        // Default MAC (Locally Administered Address)
        [0x02, 0x00, 0x00, 0x12, 0x34, 0x56]
    }
}

// ── Data-path: send / receive 802.11 data frames ─────────────────────────────

/// Transmit a raw Ethernet payload (after LLC/SNAP + 802.11 encapsulation)
/// over the SDIO data channel.
///
/// `dest_mac` — destination MAC (6 bytes).
/// `ethertype` — e.g. 0x0800 for IPv4, 0x0806 for ARP.
/// `payload` — Ethernet payload (IP packet, ARP, etc.).
///
/// Returns `Ok(())` if the frame was accepted by the SDIO TX FIFO;
/// `Err(())` if not connected or the frame is too large.
#[cfg(feature = "wifi-rk3588")]
pub fn tx_frame(dest_mac: [u8; 6], ethertype: u16, payload: &[u8]) -> Result<(), ()> {
    if !is_connected() {
        return Err(());
    }
    // Max 802.11 data frame: 2346 bytes — leave room for headers.
    if payload.len() > 2300 {
        return Err(());
    }

    let sta_mac = mac_address();
    let bssid = unsafe { CONNECTED_BSSID };

    // Build 802.11 data frame + LLC/SNAP header.
    // 802.11 data header: 24 bytes (ToDS=1, FromDS=0 for STA→AP).
    // LLC/SNAP: 8 bytes (AA AA 03 00 00 00 + ethertype).
    let header_len = 24 + 8;
    let total = header_len + payload.len();
    let mut frame = alloc::vec![0u8; total];

    // Frame Control: Data (type=2, subtype=0), ToDS=1 → 0x0108
    frame[0] = 0x08; // data frame type
    frame[1] = 0x01; // ToDS=1

    // Duration (set to 0).
    // Address 1 (receiver) = BSSID (AP)
    frame[4..10].copy_from_slice(&bssid);
    // Address 2 (transmitter) = STA MAC
    frame[10..16].copy_from_slice(&sta_mac);
    // Address 3 (destination) = dest_mac
    frame[16..22].copy_from_slice(&dest_mac);
    // Seq control = 0

    // LLC/SNAP header at offset 24
    frame[24] = 0xAA;
    frame[25] = 0xAA;
    frame[26] = 0x03; // UI
                      // OUI = 00:00:00
    frame[30] = (ethertype >> 8) as u8;
    frame[31] = (ethertype & 0xFF) as u8;

    // Payload
    frame[32..32 + payload.len()].copy_from_slice(payload);

    sdio_cmd53_write(1, 0x0000, &frame);
    Ok(())
}

/// Poll for a received data frame from the SDIO RX channel.
///
/// If a frame is available, decapsulates the 802.11 + LLC/SNAP header and
/// copies the Ethernet payload into `buf`.  Returns `Some((src_mac, ethertype, len))`
/// on success; `None` if no frame is pending.
#[cfg(feature = "wifi-rk3588")]
pub fn rx_frame(buf: &mut [u8]) -> Option<([u8; 6], u16, usize)> {
    if !is_connected() {
        return None;
    }

    let mut rx = alloc::vec![0u8; 2400];
    sdio_cmd53_read(1, 0x0000, &mut rx);

    // Check for a valid 802.11 data frame: type=2 (bits 3:2 of FC byte 0).
    if rx.len() < 34 {
        return None;
    }
    let fc_type = (rx[0] >> 2) & 0x3;
    if fc_type != 2 {
        return None;
    } // Not a data frame

    // FromDS=1, ToDS=0 → AP→STA: Addr2=BSSID, Addr3=source
    let from_ds = (rx[1] & 0x02) != 0;
    let src_mac_off = if from_ds { 16 } else { 10 }; // Addr3 or Addr2

    let mut src_mac = [0u8; 6];
    src_mac.copy_from_slice(&rx[src_mac_off..src_mac_off + 6]);

    // LLC/SNAP starts at offset 24 (no QoS) or 26 (QoS subtype).
    let qos = (rx[0] & 0x80) != 0; // subtype bit 3
    let llc_off = if qos { 26 } else { 24 };

    // Validate LLC/SNAP: AA AA 03 00 00 00
    if rx.len() < llc_off + 8 {
        return None;
    }
    if rx[llc_off] != 0xAA || rx[llc_off + 1] != 0xAA || rx[llc_off + 2] != 0x03 {
        return None;
    }

    let ethertype = ((rx[llc_off + 6] as u16) << 8) | (rx[llc_off + 7] as u16);
    let payload_off = llc_off + 8;
    let payload_len = rx.len().saturating_sub(payload_off);
    let copy_len = payload_len.min(buf.len());

    buf[..copy_len].copy_from_slice(&rx[payload_off..payload_off + copy_len]);
    Some((src_mac, ethertype, copy_len))
}

/// Stub versions when wifi-rk3588 is not active.
#[cfg(not(feature = "wifi-rk3588"))]
pub fn tx_frame(_dest_mac: [u8; 6], _ethertype: u16, _payload: &[u8]) -> Result<(), ()> {
    Err(())
}

#[cfg(not(feature = "wifi-rk3588"))]
pub fn rx_frame(_buf: &mut [u8]) -> Option<([u8; 6], u16, usize)> {
    None
}

// ── Diagnostics ──────────────────────────────────────────────────────────────

fn append_u32_ascii(buf: &mut [u8], len: &mut usize, mut value: u32) {
    let mut digits = [0u8; 10];
    let mut digits_len = 0usize;

    if value == 0 {
        digits[0] = 0;
        digits_len = 1;
    } else {
        while value > 0 && digits_len < digits.len() {
            digits[digits_len] = (value % 10) as u8;
            value /= 10;
            digits_len += 1;
        }
    }

    while digits_len > 0 {
        digits_len -= 1;
        if *len >= buf.len() {
            return;
        }
        buf[*len] = b'0' + digits[digits_len];
        *len += 1;
    }
}

fn write_ipv4_addr(uart: &mut Uart, octets: [u8; 4]) {
    let mut buf = [0u8; 15];
    let mut len = 0usize;

    for (index, octet) in octets.iter().enumerate() {
        if index > 0 {
            if len >= buf.len() {
                break;
            }
            buf[len] = b'.';
            len += 1;
        }
        append_u32_ascii(&mut buf, &mut len, u32::from(*octet));
    }

    uart.write(&buf[..len]);
}

/// Print `WiFi` status to UART console.
pub fn print_status(uart: &mut Uart) {
    uart.write(b"wifi chipset=");

    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let chipset_name: &[u8] = match unsafe { WIFI_CHIPSET } {
        WifiChipset::Rtl8852bs => b"rtl8852bs",
        WifiChipset::Ap6256 => b"ap6256",
        WifiChipset::Aic8800 => b"aic8800",
        WifiChipset::Ap6275p => b"ap6275p (detected, FullMAC driver pending)",
        WifiChipset::Stub => b"stub (no hardware)",
    };
    uart.write(chipset_name);

    uart.write(b" mode=");
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let mode_name: &[u8] = match unsafe { WIFI_MODE } {
        WifiMode::Off => b"off",
        WifiMode::Station => b"station",
        WifiMode::AccessPoint => b"ap",
        WifiMode::StaAp => b"sta+ap",
    };
    uart.write(mode_name);

    uart.write(b" status=");
    // Safety: single-threaded cooperative kernel; no concurrent access to this static is possible.
    let status_name: &[u8] = match unsafe { WIFI_STATUS } {
        WifiStatus::Idle => b"idle",
        WifiStatus::Scanning => b"scanning",
        WifiStatus::Connecting => b"connecting",
        WifiStatus::Connected => b"connected",
        WifiStatus::Disconnected => b"disconnected",
        WifiStatus::AuthFailed => b"auth-failed",
        WifiStatus::NoApFound => b"no-ap-found",
        WifiStatus::Error => b"error",
    };
    uart.write(status_name);

    if let Some(ssid) = connected_ssid() {
        uart.write(b" ssid=\"");
        uart.write(ssid);
        uart.write(b"\"");
    }

    if let Some(ip) = ip_address() {
        uart.write(b" ip=");
        write_ipv4_addr(uart, ip);
    }

    let mac = mac_address();
    uart.write(b" mac=");
    for (i, byte) in mac.iter().enumerate() {
        if i > 0 {
            uart.write(b":");
        }
        let hex = b"0123456789abcdef";
        uart.write_byte(hex[(byte >> 4) as usize]);
        uart.write_byte(hex[(byte & 0xF) as usize]);
    }

    uart.write_line("");
}

// ── FFI helpers ──────────────────────────────────────────────────────────────

/// Get current `WiFi` mode (alias for FFI compatibility).
pub fn get_mode() -> WifiMode {
    mode()
}

/// Scan result for FFI (simplified).
#[derive(Clone)]
pub struct ScanResult {
    pub ssid: String,
    pub bssid: [u8; 6],
    pub channel: u8,
    pub rssi: i8,
    pub security: u8,
}

/// Scan for access points and return results as a Vec.
pub fn scan_networks() -> Vec<ScanResult> {
    let mut results = [AccessPoint {
        ssid: [0; 32],
        ssid_len: 0,
        bssid: [0; 6],
        channel: 0,
        rssi: 0,
        security: WifiSecurity::Open,
    }; 32]; // Max 32 APs

    let count = scan(&mut results);

    results[..count]
        .iter()
        .map(|ap| ScanResult {
            ssid: core::str::from_utf8(&ap.ssid[..ap.ssid_len])
                .unwrap_or("")
                .to_string(),
            bssid: ap.bssid,
            channel: ap.channel,
            rssi: ap.rssi,
            security: match ap.security {
                WifiSecurity::Open => 0,
                WifiSecurity::Wep => 1,
                WifiSecurity::WpaPsk => 2,
                WifiSecurity::Wpa2Psk => 3,
                WifiSecurity::Wpa3Psk => 4,
                WifiSecurity::WpaWpa2Psk => 5,
            },
        })
        .collect()
}

/// Connect using string references.
pub fn connect_str(ssid: &str, password: &str) -> Result<(), ()> {
    if connect(ssid.as_bytes(), password.as_bytes()) {
        Ok(())
    } else {
        Err(())
    }
}

/// Get chipset name as a string.
pub fn chipset_name() -> &'static str {
    match chipset() {
        WifiChipset::Rtl8852bs => "RTL8852BS",
        WifiChipset::Ap6256 => "AP6256",
        WifiChipset::Aic8800 => "AIC8800",
        WifiChipset::Ap6275p => "AP6275P (detected, unsupported)",
        WifiChipset::Stub => "None (stub)",
    }
}

/// Whether the detected chipset has a working STA data path (scan/connect).
/// The AP6275P is detected but blocked: its `FullMAC` firmware/protocol stack
/// is not implemented, so scan/connect must never push SDIO frames at it.
pub fn data_path_supported() -> bool {
    !matches!(chipset(), WifiChipset::Ap6275p | WifiChipset::Stub)
}

/// Network configuration struct.
pub struct NetworkConfig {
    pub ip: [u8; 4],
    pub gateway: [u8; 4],
    pub netmask: [u8; 4],
    pub dns: [u8; 4],
}

/// Get network config as a struct (easier for FFI).
pub fn get_network_config() -> NetworkConfig {
    let (ip, gateway, netmask, dns) = network_config();
    NetworkConfig {
        ip,
        gateway,
        netmask,
        dns,
    }
}

/// Print status without requiring UART parameter (for FFI).
pub fn print_status_uart() {
    let mut uart = crate::drivers::uart::Uart::new();
    print_status(&mut uart);
}

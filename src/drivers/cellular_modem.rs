// Cellular modem driver with SIM / eSIM support
//
// Supports common LTE / Cat-M1 / NB-IoT modem chipsets:
//   - Quectel EC200U (LTE Cat-1, USB/UART AT interface)
//   - SIMCom SIM7600 (LTE Cat-4, USB/UART AT interface)
//   - Generic AT-command modem (3GPP TS 27.007 baseline)
//
// Hardware notes:
//   - UART port for AT commands (typically 115200 baud, 8N1)
//   - GPIO for PWRKEY pulse, RESET, STATUS readback
//   - SIM card detection via AT+CPIN? / AT+QSIMSTAT (Quectel)
//   - eSIM (eUICC) profile management via AT+CSIM / AT+CCHO (ISO 7816)
//
// Current implementation: UART AT-command engine, SIM/eSIM detection,
// network registration, PDP context activation, SMS send/receive scaffold.

extern crate alloc;

// ── Modem chipset variants ───────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModemChipset {
    /// Quectel EC200U — LTE Cat-1 (DL 10 Mbps / UL 5 Mbps)
    QuectelEc200u,

    /// `SIMCom` SIM7600 — LTE Cat-4 (DL 150 Mbps / UL 50 Mbps)
    SimcomSim7600,

    /// Generic 3GPP AT-command modem
    GenericAt,

    /// Fallback stub (no hardware modem)
    Stub,
}

// ── SIM type ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimType {
    /// Physical removable SIM card (Mini/Micro/Nano)
    Physical,

    /// Embedded SIM — eUICC with downloadable profiles (GSMA SGP.22)
    Esim,

    /// No SIM detected
    None,
}

// ── Modem state machine ─────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModemStatus {
    Off,
    PoweringOn,
    SimReady,
    Searching,
    Registered,
    Connected, // PDP context active — IP obtained
    PdpActive, // Data session up
    SimLocked, // PIN required
    SimNotInserted,
    Error,
}

// ── Network technology ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkType {
    Lte,
    CatM1,
    NbIot,
    Umts,
    Edge,
    Gprs,
    Unknown,
}

// ── eSIM profile ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
pub struct EsimProfile {
    pub iccid: [u8; 20],
    pub iccid_len: usize,
    pub active: bool,
    pub provider: [u8; 32],
    pub provider_len: usize,
}

// ── SMS message ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
pub struct SmsMessage {
    pub sender: [u8; 20],
    pub sender_len: usize,
    pub body: [u8; 160],
    pub body_len: usize,
    pub index: u8,
}

// ── Global modem state ───────────────────────────────────────────────────────
// Safety: single-threaded cooperative kernel — no concurrent access.

static mut MODEM_CHIPSET: ModemChipset = ModemChipset::Stub;
static mut MODEM_STATUS: ModemStatus = ModemStatus::Off;
static mut SIM_TYPE_DETECTED: SimType = SimType::None;
static mut NETWORK_TYPE: NetworkType = NetworkType::Unknown;

static mut IMEI: [u8; 16] = [0; 16];
static mut IMEI_LEN: usize = 0;
static mut ICCID: [u8; 22] = [0; 22];
static mut ICCID_LEN: usize = 0;
static mut IMSI: [u8; 16] = [0; 16];
static mut IMSI_LEN: usize = 0;

static mut OPERATOR: [u8; 32] = [0; 32];
static mut OPERATOR_LEN: usize = 0;

static mut IP_ADDRESS: [u8; 4] = [0; 4];
static mut GATEWAY: [u8; 4] = [0; 4];
static mut DNS_PRIMARY: [u8; 4] = [8, 8, 8, 8];

static mut SIGNAL_RSSI: i16 = -999; // dBm, -999 = unknown
static mut SIGNAL_BER: u8 = 99; // 99 = unknown

static mut APN: [u8; 64] = [0; 64];
static mut APN_LEN: usize = 0;

static mut ESIM_PROFILES: [EsimProfile; 4] = [EsimProfile {
    iccid: [0; 20],
    iccid_len: 0,
    active: false,
    provider: [0; 32],
    provider_len: 0,
}; 4];
static mut ESIM_PROFILE_COUNT: usize = 0;

// ── UART / GPIO MMIO constants (RK3588 platform) ────────────────────────────

const UART_BASE: usize = crate::kernel::memory::CELLULAR_UART_BASE;
const GPIO_BASE: usize = crate::kernel::memory::CELLULAR_GPIO_BASE;

// UART register offsets (PL011-compatible / 16550-like)
const UART_DR: usize = 0x00; // Data register
const UART_FR: usize = 0x18; // Flag register
const UART_IBRD: usize = 0x24; // Integer baud divisor
const UART_FBRD: usize = 0x28; // Fractional baud divisor
const UART_LCR: usize = 0x2C; // Line control
const UART_CR: usize = 0x30; // Control register

// Flag register bits
const FR_TXFF: u32 = 1 << 5; // TX FIFO full
const FR_RXFE: u32 = 1 << 4; // RX FIFO empty
const FR_BUSY: u32 = 1 << 3; // UART busy

// GPIO offsets for modem control lines
const GPIO_PWRKEY_OFFSET: usize = 0x00; // PWRKEY pin data register
const GPIO_RESET_OFFSET: usize = 0x04; // RESET pin data register
const GPIO_STATUS_OFFSET: usize = 0x08; // STATUS pin data register (input)

// AT command timeouts (approximate loop iterations)
const AT_TIMEOUT_SHORT: u32 = 500_000;
const AT_TIMEOUT_LONG: u32 = 5_000_000;
const AT_TIMEOUT_NETWORK: u32 = 20_000_000;

// ── Low-level MMIO helpers ───────────────────────────────────────────────────

#[inline]
unsafe fn mmio_write(addr: usize, val: u32) {
    // Safety: callers only pass addresses derived from this driver's
    // UART_BASE/GPIO_BASE constants (the modem's own PL011/GPIO register
    // windows, TRM-documented offsets below at the call sites).
    unsafe { core::ptr::write_volatile(addr as *mut u32, val) };
}

#[inline]
unsafe fn mmio_read(addr: usize) -> u32 {
    // Safety: same register-window contract as mmio_write above.
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

// ── UART primitives ─────────────────────────────────────────────────────────

/// Initialize the modem UART at 115200 baud (assuming 48 MHz ref clock).
unsafe fn uart_init() {
    // Safety: UART_BASE is the modem's PL011 window; CR/IBRD/FBRD/LCR are
    // its TRM-documented register offsets. Called once at modem bring-up.
    unsafe {
        // Disable UART
        mmio_write(UART_BASE + UART_CR, 0);
        // 48_000_000 / (16 * 115200) = 26.041...  → IBRD=26, FBRD=3
        mmio_write(UART_BASE + UART_IBRD, 26);
        mmio_write(UART_BASE + UART_FBRD, 3);
        // 8-bit, no parity, 1 stop, FIFO enable
        mmio_write(UART_BASE + UART_LCR, (1 << 4) | (3 << 5));
        // Enable UART, TX, RX
        mmio_write(UART_BASE + UART_CR, (1 << 0) | (1 << 8) | (1 << 9));
    }
}

/// Send a single byte over the modem UART.
unsafe fn uart_putc(c: u8) {
    // Wait while TX FIFO full
    let mut timeout = AT_TIMEOUT_SHORT;
    // Safety: PL011 FR/DR register reads/writes within the modem UART
    // window (see mmio_read/mmio_write contract).
    unsafe {
        while mmio_read(UART_BASE + UART_FR) & FR_TXFF != 0 && timeout > 0 {
            timeout -= 1;
        }
        mmio_write(UART_BASE + UART_DR, u32::from(c));
    }
}

/// Read a single byte from the modem UART. Returns None on timeout.
unsafe fn uart_getc(timeout: u32) -> Option<u8> {
    let mut remaining = timeout;
    // Safety: PL011 FR poll + DR read within the modem UART window.
    unsafe {
        while mmio_read(UART_BASE + UART_FR) & FR_RXFE != 0 {
            if remaining == 0 {
                return None;
            }
            remaining -= 1;
        }
        Some((mmio_read(UART_BASE + UART_DR) & 0xFF) as u8)
    }
}

/// Send a string over the modem UART.
unsafe fn uart_puts(s: &str) {
    for b in s.bytes() {
        // Safety: forwards to uart_putc's MMIO contract (modem UART window).
        unsafe { uart_putc(b) };
    }
}

// ── AT command engine ────────────────────────────────────────────────────────

/// Send an AT command string (appends \r\n) and read the response into `buf`.
/// Returns the number of response bytes read, or 0 on timeout.
unsafe fn at_send(cmd: &str, buf: &mut [u8], timeout: u32) -> usize {
    // Safety: uart_* helpers honour the modem UART MMIO contract.
    unsafe {
        // Flush any pending RX data
        while uart_getc(100).is_some() {}

        uart_puts(cmd);
        uart_putc(b'\r');
        uart_putc(b'\n');
    }

    // Small delay for modem processing
    let mut delay = 50_000u32;
    while delay > 0 {
        delay -= 1;
        core::hint::spin_loop();
    }

    // Read response
    let mut idx = 0usize;
    let max = buf.len();
    let mut remaining = timeout;
    loop {
        // Safety: uart_getc honours the modem UART MMIO contract.
        if let Some(b) = unsafe { uart_getc(1000) } {
            if idx < max {
                buf[idx] = b;
                idx += 1;
            }
            remaining = timeout.min(AT_TIMEOUT_SHORT); // reset on data
        } else {
            if remaining == 0 || idx > 0 {
                break;
            }
            remaining = remaining.saturating_sub(1000);
        }
    }
    idx
}

/// Check if the response buffer contains a specific substring.
fn response_contains(buf: &[u8], len: usize, needle: &str) -> bool {
    let haystack = &buf[..len];
    let needle_bytes = needle.as_bytes();
    if needle_bytes.len() > haystack.len() {
        return false;
    }
    haystack
        .windows(needle_bytes.len())
        .any(|w| w == needle_bytes)
}

/// Extract the portion between two delimiters from an AT response.
/// Example: for `+CSQ: 18,0`, `extract_field(buf`, len, ": ", ",") → "18"
fn extract_field<'a>(buf: &'a [u8], len: usize, start_delim: &str, end_delim: &str) -> &'a [u8] {
    let haystack = &buf[..len];
    let sd = start_delim.as_bytes();
    let ed = end_delim.as_bytes();

    // Find start delimiter
    let start = match haystack.windows(sd.len()).position(|w| w == sd) {
        Some(pos) => pos + sd.len(),
        None => return &[],
    };

    // Find end delimiter after start
    let rest = &haystack[start..];
    let end = match rest.windows(ed.len()).position(|w| w == ed) {
        Some(pos) => pos,
        None => rest.len(), // take everything if no end delimiter
    };

    &rest[..end]
}

// ── GPIO modem control ───────────────────────────────────────────────────────

/// Pulse PWRKEY to power on (typically 500ms pulse for Quectel/SIMCom).
unsafe fn gpio_power_pulse() {
    // Safety: GPIO_BASE + PWRKEY offset is the modem power-key pin in the
    // SoC GPIO register map (board DTS wiring).
    unsafe { mmio_write(GPIO_BASE + GPIO_PWRKEY_OFFSET, 1) };
    // ~500ms delay (busy-loop)
    let mut d = 2_000_000u32;
    while d > 0 {
        d -= 1;
        core::hint::spin_loop();
    }
    // Safety: same GPIO window as above.
    unsafe { mmio_write(GPIO_BASE + GPIO_PWRKEY_OFFSET, 0) };
}

/// Assert hardware RESET (active-low, hold ~100ms).
unsafe fn gpio_reset_pulse() {
    // Safety: GPIO_BASE + RESET offset — modem reset pin in the SoC GPIO map.
    unsafe { mmio_write(GPIO_BASE + GPIO_RESET_OFFSET, 0) };
    let mut d = 400_000u32;
    while d > 0 {
        d -= 1;
        core::hint::spin_loop();
    }
    // Safety: same GPIO window as above.
    unsafe { mmio_write(GPIO_BASE + GPIO_RESET_OFFSET, 1) };
}

/// Read modem STATUS pin (high = modem running).
unsafe fn gpio_status() -> bool {
    // Safety: GPIO_BASE + STATUS offset — modem status pin read.
    (unsafe { mmio_read(GPIO_BASE + GPIO_STATUS_OFFSET) }) & 1 != 0
}

// ── Chipset probing ──────────────────────────────────────────────────────────

/// Probe the modem chipset via ATI (manufacturer identification).
unsafe fn probe_chipset() -> ModemChipset {
    let mut buf = [0u8; 256];

    // Safety: at_send honours the modem UART MMIO contract; buf is a full
    // 256-byte stack buffer.
    let n = unsafe { at_send("AT", &mut buf, AT_TIMEOUT_SHORT) };
    if !response_contains(&buf, n, "OK") {
        return ModemChipset::Stub;
    }

    // ATI — product identification
    // Safety: same at_send contract.
    let n = unsafe { at_send("ATI", &mut buf, AT_TIMEOUT_SHORT) };

    if response_contains(&buf, n, "EC200U") || response_contains(&buf, n, "Quectel") {
        ModemChipset::QuectelEc200u
    } else if response_contains(&buf, n, "SIM7600") || response_contains(&buf, n, "SIMCOM") {
        ModemChipset::SimcomSim7600
    } else if response_contains(&buf, n, "OK") {
        // Responds to AT but unknown chipset — treat as generic
        ModemChipset::GenericAt
    } else {
        ModemChipset::Stub
    }
}

// ── SIM / eSIM detection ─────────────────────────────────────────────────────

/// Detect SIM type: physical SIM, eSIM (eUICC), or none.
unsafe fn detect_sim() -> SimType {
    let mut buf = [0u8; 256];

    // AT+CPIN? — check SIM PIN status
    // Safety: at_send honours the modem UART MMIO contract; buf is a
    // fully-owned stack buffer here.
    let n = unsafe { at_send("AT+CPIN?", &mut buf, AT_TIMEOUT_LONG) };

    if response_contains(&buf, n, "SIM not inserted")
        || response_contains(&buf, n, "SIM REMOVED")
        || response_contains(&buf, n, "ERROR")
    {
        return SimType::None;
    }

    if !response_contains(&buf, n, "READY") && response_contains(&buf, n, "SIM PIN") {
        // Safety: single-threaded cooperative kernel — this modem-state
        // static is only touched from the sequential bring-up/console path.
        unsafe { MODEM_STATUS = ModemStatus::SimLocked };
        // SIM present but needs PIN — still physical
        return SimType::Physical;
    }

    // Check for eSIM / eUICC presence via AT+CSIM (ISO 7816 pass-through)
    // Select ISD-R (Issuer Security Domain – Root) AID for eUICC
    // Safety: at_send honours the modem UART MMIO contract; buf is a
    // fully-owned stack buffer here.
    let n = unsafe {
        at_send(
            "AT+CSIM=22,\"00A4040008A000000559101000\"",
            &mut buf,
            AT_TIMEOUT_LONG,
        )
    };
    if response_contains(&buf, n, "+CSIM:") && response_contains(&buf, n, "9000") {
        // ISD-R selected successfully → eSIM with eUICC
        return SimType::Esim;
    }

    // Default: physical SIM (READY and no eSIM AID response)
    SimType::Physical
}

/// Read the ICCID from the SIM.
unsafe fn read_iccid() {
    let mut buf = [0u8; 256];
    // Safety: at_send honours the modem UART MMIO contract; buf is a
    // fully-owned stack buffer here.
    let n = unsafe { at_send("AT+CCID", &mut buf, AT_TIMEOUT_SHORT) };
    if response_contains(&buf, n, "+CCID:") || response_contains(&buf, n, "+QCCID:") {
        // Try both Quectel and standard format
        let delim = if response_contains(&buf, n, "+QCCID:") {
            "+QCCID: "
        } else {
            "+CCID: "
        };
        let field = extract_field(&buf, n, delim, "\r");
        // Safety: single-threaded cooperative kernel — this modem-state
        // static is only touched from the sequential bring-up/console path.
        unsafe {
            let copy_len = field.len().min(ICCID.len());
            ICCID[..copy_len].copy_from_slice(&field[..copy_len]);
            ICCID_LEN = copy_len;
        }
    }
}

/// Read the IMEI from the modem.
unsafe fn read_imei() {
    let mut buf = [0u8; 256];
    // Safety: at_send honours the modem UART MMIO contract; buf is a
    // fully-owned stack buffer here.
    let n = unsafe { at_send("AT+GSN", &mut buf, AT_TIMEOUT_SHORT) };
    // IMEI is typically on a line by itself, 15 digits
    let mut start = 0usize;
    for (i, item) in buf.iter().enumerate().take(n) {
        if (*item).is_ascii_digit() {
            start = i;
            break;
        }
    }
    let mut end = start;
    while end < n && buf[end].is_ascii_digit() && (end - start) < 16 {
        end += 1;
    }
    let imei_len = end - start;
    if imei_len >= 14 {
        // Safety: single-threaded cooperative kernel — this modem-state
        // static is only touched from the sequential bring-up/console path.
        unsafe {
            IMEI[..imei_len].copy_from_slice(&buf[start..end]);
            IMEI_LEN = imei_len;
        }
    }
}

/// Read the IMSI from the SIM.
unsafe fn read_imsi() {
    let mut buf = [0u8; 256];
    // Safety: at_send honours the modem UART MMIO contract; buf is a
    // fully-owned stack buffer here.
    let n = unsafe { at_send("AT+CIMI", &mut buf, AT_TIMEOUT_SHORT) };
    let mut start = 0usize;
    for (i, item) in buf.iter().enumerate().take(n) {
        if (*item).is_ascii_digit() {
            start = i;
            break;
        }
    }
    let mut end = start;
    while end < n && buf[end].is_ascii_digit() && (end - start) < 16 {
        end += 1;
    }
    let imsi_len = end - start;
    if imsi_len >= 14 {
        // Safety: single-threaded cooperative kernel — this modem-state
        // static is only touched from the sequential bring-up/console path.
        unsafe {
            IMSI[..imsi_len].copy_from_slice(&buf[start..end]);
            IMSI_LEN = imsi_len;
        }
    }
}

// ── eSIM profile management (GSMA SGP.22 / eUICC) ───────────────────────────

/// List downloaded eSIM profiles on the eUICC.
/// Uses AT+CSIM to send `GlobalPlatform` APDU to ISD-R.
unsafe fn esim_list_profiles() {
    // Safety: single-threaded cooperative kernel — eSIM state statics are
    // only touched from this sequential console/bring-up path.
    unsafe { ESIM_PROFILE_COUNT = 0 };
    let mut buf = [0u8; 512];

    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe {
        at_send(
            "AT+CSIM=22,\"00A4040008A000000559101000\"",
            &mut buf,
            AT_TIMEOUT_LONG,
        )
    };
    if !response_contains(&buf, n, "9000") {
        return; // No eUICC
    }

    // GET STATUS — list installed packages (CLA=80, INS=F2)
    // P1=40 (executable load files and their executable modules), P2=00
    // Safety: same at_send contract.
    let n = unsafe { at_send("AT+CSIM=10,\"80F2400000\"", &mut buf, AT_TIMEOUT_LONG) };
    if !response_contains(&buf, n, "+CSIM:") {
        return;
    }

    // Parse profile entries from the TLV response.
    // Each profile has an ICCID and provider name in the response.
    // For real hardware, this requires full BER-TLV parsing.
    // Stub: mark one profile present if we got a response.
    // Safety: single-threaded cooperative kernel — eSIM/ICCID statics are
    // only touched from this sequential console/bring-up path; idx < 4 is
    // the ESIM_PROFILES bounds guard.
    unsafe {
        if response_contains(&buf, n, "9000") && ESIM_PROFILE_COUNT < 4 {
            let idx = ESIM_PROFILE_COUNT;
            // Copy ICCID from the SIM as the active profile identifier
            ESIM_PROFILES[idx].iccid[..ICCID_LEN].copy_from_slice(&ICCID[..ICCID_LEN]);
            ESIM_PROFILES[idx].iccid_len = ICCID_LEN;
            ESIM_PROFILES[idx].active = true;
            let label = b"Active Profile";
            ESIM_PROFILES[idx].provider[..label.len()].copy_from_slice(label);
            ESIM_PROFILES[idx].provider_len = label.len();
            ESIM_PROFILE_COUNT = idx + 1;
        }
    }
}

/// Activate an eSIM profile by index.
/// Returns true on success.
pub unsafe fn esim_activate_profile(index: usize) -> bool {
    // Safety: single-threaded cooperative kernel — eSIM state statics are
    // only touched from the sequential console path; the index bound is
    // checked against ESIM_PROFILE_COUNT.
    if unsafe { index >= ESIM_PROFILE_COUNT } {
        return false;
    }
    let mut buf = [0u8; 256];

    // Deactivate current profile (if any) then activate new one
    // Uses AT+CSIM to send ENABLE PROFILE APDU to ISD-R
    // Real implementation would encode the ICCID into the APDU data field.
    // Simplified: use AT+CFUN=1,1 to restart with the target profile
    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe { at_send("AT+CFUN=1,1", &mut buf, AT_TIMEOUT_NETWORK) };
    if response_contains(&buf, n, "OK") {
        // Safety: same statics contract as above; index < ESIM_PROFILE_COUNT.
        unsafe {
            // Mark all inactive, then activate target
            for p in &mut ESIM_PROFILES[..ESIM_PROFILE_COUNT] {
                p.active = false;
            }
            ESIM_PROFILES[index].active = true;
        }
        // Wait for modem to restart
        let mut d = AT_TIMEOUT_NETWORK;
        while d > 0 {
            d -= 1;
            core::hint::spin_loop();
        }
        return true;
    }
    false
}

/// Download a new eSIM profile via activation code (SM-DP+ address).
/// `activation_code` format: "`1$smdp.example.com$MATCHING_ID`"
/// Returns true on success.
pub unsafe fn esim_download_profile(activation_code: &str) -> bool {
    let mut buf = [0u8; 512];

    // On real hardware this triggers an LPA (Local Profile Assistant) flow:
    // 1. Connect to SM-DP+ over TLS
    // 2. Mutual authentication with eUICC
    // 3. Download & install bound profile package
    //
    // For modem-level eSIM, some Quectel modules support:
    //   AT+QESIM="Download","smdp_addr","matching_id"
    let mut cmd_buf = [0u8; 256];
    let prefix = b"AT+QESIM=\"Download\",\"";
    let mut pos = 0usize;
    cmd_buf[..prefix.len()].copy_from_slice(prefix);
    pos += prefix.len();

    for &b in activation_code.as_bytes() {
        if pos < cmd_buf.len() - 2 {
            cmd_buf[pos] = b;
            pos += 1;
        }
    }
    if pos < cmd_buf.len() - 1 {
        cmd_buf[pos] = b'"';
        pos += 1;
    }

    let cmd_str = core::str::from_utf8(&cmd_buf[..pos]).unwrap_or("AT");
    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe { at_send(cmd_str, &mut buf, AT_TIMEOUT_NETWORK) };
    response_contains(&buf, n, "OK")
}

/// Delete an eSIM profile by index. Returns true on success.
pub unsafe fn esim_delete_profile(index: usize) -> bool {
    // Safety: single-threaded cooperative kernel — eSIM state statics are
    // only touched from the sequential console path; index bounds are
    // checked against ESIM_PROFILE_COUNT before every access.
    unsafe {
        if index >= ESIM_PROFILE_COUNT {
            return false;
        }
        // Ensure profile is not active
        if ESIM_PROFILES[index].active {
            return false; // Cannot delete active profile
        }
    }

    let mut buf = [0u8; 256];
    // AT+QESIM="Delete","<iccid>"  (Quectel-specific)
    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe { at_send("AT+QESIM=\"Delete\"", &mut buf, AT_TIMEOUT_LONG) };
    if response_contains(&buf, n, "OK") {
        // Safety: same statics contract as above; the shift loop stays below
        // ESIM_PROFILE_COUNT and count is decremented after.
        unsafe {
            // Shift profiles down
            for i in index..ESIM_PROFILE_COUNT.saturating_sub(1) {
                ESIM_PROFILES[i] = ESIM_PROFILES[i + 1];
            }
            ESIM_PROFILE_COUNT = ESIM_PROFILE_COUNT.saturating_sub(1);
        }
        return true;
    }
    false
}

// ── Network registration ─────────────────────────────────────────────────────

/// The operator's access point name while a script's is in force
/// (2026-12-24).
static mut APN_BEFORE_SCRIPT: Option<([u8; 64], usize)> = None;

/// [`set_apn`] for a script: undone by [`forget_script_apn`].
///
/// # Safety
/// As for [`set_apn`].
pub unsafe fn set_apn_by_script(apn: &str) {
    // Safety: same statics contract as `set_apn`.
    unsafe {
        let before = (*core::ptr::addr_of!(APN_BEFORE_SCRIPT)).unwrap_or((APN, APN_LEN));
        set_apn(apn);
        APN_BEFORE_SCRIPT = Some(before);
    }
}

/// Interpreter reset: the access point decides which network carries a later
/// script's data.  The operator's name is put back; a data connection made
/// since is closed, because it may run over the script's.  Only then: a
/// connection a script opened over the operator's own access point stays.
pub fn forget_script_apn() {
    // Safety: same statics contract as `set_apn`.
    unsafe {
        let Some((apn, len)) = (*core::ptr::addr_of_mut!(APN_BEFORE_SCRIPT)).take() else {
            return;
        };
        APN = apn;
        APN_LEN = len;
    }
    if is_connected() {
        disconnect();
    }
}

/// Set the APN for PDP context activation.
pub unsafe fn set_apn(apn: &str) {
    let bytes = apn.as_bytes();
    // Safety: single-threaded cooperative kernel — APN statics are only
    // touched from the sequential console path; copy_len is bounded by
    // APN.len().
    unsafe {
        // The operator's word replaces whatever a script had set.
        APN_BEFORE_SCRIPT = None;
        let copy_len = bytes.len().min(APN.len());
        APN[..copy_len].copy_from_slice(&bytes[..copy_len]);
        APN_LEN = copy_len;
    }
}

/// Register on the network (AT+CREG, AT+CEREG).
unsafe fn network_register() -> bool {
    let mut buf = [0u8; 256];

    // Safety: at_send honours the modem UART MMIO contract; buf is a
    // fully-owned stack buffer.
    unsafe {
        // Enable network registration URC
        at_send("AT+CREG=2", &mut buf, AT_TIMEOUT_SHORT);
        at_send("AT+CEREG=2", &mut buf, AT_TIMEOUT_SHORT);

        // Set preferred RAT to automatic
        at_send("AT+CNMP=2", &mut buf, AT_TIMEOUT_SHORT);
    }

    // Wait for registration
    let mut attempts = 0u32;
    while attempts < 30 {
        // Safety: same at_send contract.
        let n = unsafe { at_send("AT+CEREG?", &mut buf, AT_TIMEOUT_SHORT) };
        // +CEREG: 2,1,... (1=registered home, 5=registered roaming)
        if response_contains(&buf, n, ",1,") || response_contains(&buf, n, ",5,") {
            // Safety: single-threaded cooperative kernel — MODEM_STATUS /
            // OPERATOR statics are only touched from this sequential path;
            // op_len is bounded by OPERATOR.len().
            unsafe {
                MODEM_STATUS = ModemStatus::Registered;
                // Read operator name
                let on = at_send("AT+COPS?", &mut buf, AT_TIMEOUT_SHORT);
                let field = extract_field(&buf, on, "\"", "\"");
                let op_len = field.len().min(OPERATOR.len());
                OPERATOR[..op_len].copy_from_slice(&field[..op_len]);
                OPERATOR_LEN = op_len;
            }
            return true;
        }
        // Brief delay between polls
        let mut d = 1_000_000u32;
        while d > 0 {
            d -= 1;
            core::hint::spin_loop();
        }
        attempts += 1;
    }
    false
}

/// Detect the current access technology.
unsafe fn detect_network_type() {
    let mut buf = [0u8; 256];
    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe { at_send("AT+COPS?", &mut buf, AT_TIMEOUT_SHORT) };
    // +COPS: 0,0,"Operator",7   ← 7=LTE, 9=NB-IoT, 2=UTRAN, 0=GSM
    let field = extract_field(&buf, n, ",", "\r");
    // Last digit before CR
    if let Some(&last) = field.last() {
        // Safety: single-threaded cooperative kernel — NETWORK_TYPE is only
        // written from this sequential path.
        unsafe {
            NETWORK_TYPE = match last {
                b'7' => NetworkType::Lte,
                b'9' => NetworkType::NbIot,
                b'2' => NetworkType::Umts,
                b'3' => NetworkType::Edge,
                b'0' => NetworkType::Gprs,
                _ => NetworkType::Unknown,
            };
        }
    }
}

/// Activate a PDP context with the configured APN.
unsafe fn pdp_activate() -> bool {
    let mut buf = [0u8; 256];

    // Build AT+CGDCONT command
    let mut cmd = [0u8; 128];
    let prefix = b"AT+CGDCONT=1,\"IP\",\"";
    cmd[..prefix.len()].copy_from_slice(prefix);
    let mut pos = prefix.len();
    // Safety: single-threaded cooperative kernel — APN statics are only
    // written by set_apn on the sequential console path.
    let apn_slice = unsafe { &APN[..APN_LEN] };
    if pos + apn_slice.len() < cmd.len() - 2 {
        cmd[pos..pos + apn_slice.len()].copy_from_slice(apn_slice);
        pos += apn_slice.len();
    }
    cmd[pos] = b'"';
    pos += 1;
    let cmd_str = core::str::from_utf8(&cmd[..pos]).unwrap_or("AT");
    // Safety: at_send honours the modem UART MMIO contract.
    unsafe { at_send(cmd_str, &mut buf, AT_TIMEOUT_SHORT) };

    // Activate context
    // Safety: same at_send contract.
    let n = unsafe { at_send("AT+CGACT=1,1", &mut buf, AT_TIMEOUT_NETWORK) };
    if !response_contains(&buf, n, "OK") {
        return false;
    }

    // Read assigned IP
    // Safety: same at_send contract.
    let n = unsafe { at_send("AT+CGPADDR=1", &mut buf, AT_TIMEOUT_SHORT) };
    // +CGPADDR: 1,"10.20.30.40"
    let field = extract_field(&buf, n, "\"", "\"");
    // Safety: single-threaded cooperative kernel — IP_ADDRESS/MODEM_STATUS
    // are only touched from this sequential path.
    unsafe {
        parse_ip(field, &mut IP_ADDRESS);
        MODEM_STATUS = ModemStatus::PdpActive;
    }
    true
}

/// Parse a dotted-decimal IP string into 4 bytes.
fn parse_ip(ascii: &[u8], out: &mut [u8; 4]) {
    let mut octet = 0u16;
    let mut idx = 0usize;
    for &b in ascii {
        if b == b'.' {
            if idx < 4 {
                out[idx] = octet as u8;
                idx += 1;
                octet = 0;
            }
        } else if b.is_ascii_digit() {
            octet = octet * 10 + u16::from(b - b'0');
        }
    }
    if idx < 4 {
        out[idx] = octet as u8;
    }
}

// ── Signal quality ───────────────────────────────────────────────────────────

/// Read signal quality (AT+CSQ).
unsafe fn read_signal() {
    let mut buf = [0u8; 128];
    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe { at_send("AT+CSQ", &mut buf, AT_TIMEOUT_SHORT) };
    // +CSQ: 18,0  → RSSI=18, BER=0
    let field = extract_field(&buf, n, ": ", ",");
    if !field.is_empty() {
        let mut val = 0i16;
        for &b in field {
            if b.is_ascii_digit() {
                val = val * 10 + i16::from(b - b'0');
            }
        }
        // Convert CSQ (0-31) to dBm: dBm = -113 + 2*csq
        // Safety: single-threaded cooperative kernel — SIGNAL_* statics are
        // only written from this sequential path.
        unsafe {
            if val <= 31 {
                SIGNAL_RSSI = -113 + 2 * val;
            } else {
                SIGNAL_RSSI = -999; // unknown
            }
        }
    }
    // BER
    let ber_field = extract_field(&buf, n, ",", "\r");
    if !ber_field.is_empty() {
        let mut val = 0u8;
        for &b in ber_field {
            if b.is_ascii_digit() {
                val = val * 10 + (b - b'0');
            }
        }
        // Safety: same statics contract as above.
        unsafe { SIGNAL_BER = val };
    }
}

// ── SMS support ──────────────────────────────────────────────────────────────

/// Send an SMS in text mode.
/// Returns true on success.
pub unsafe fn send_sms(number: &str, message: &str) -> bool {
    let mut buf = [0u8; 256];

    // Set text mode
    // Safety: at_send honours the modem UART MMIO contract.
    unsafe { at_send("AT+CMGF=1", &mut buf, AT_TIMEOUT_SHORT) };

    // Build AT+CMGS="number"
    let mut cmd = [0u8; 64];
    let prefix = b"AT+CMGS=\"";
    cmd[..prefix.len()].copy_from_slice(prefix);
    let mut pos = prefix.len();
    for &b in number.as_bytes() {
        if pos < cmd.len() - 2 {
            cmd[pos] = b;
            pos += 1;
        }
    }
    cmd[pos] = b'"';
    pos += 1;
    let cmd_str = core::str::from_utf8(&cmd[..pos]).unwrap_or("AT");

    // Safety: same at_send contract.
    let n = unsafe { at_send(cmd_str, &mut buf, AT_TIMEOUT_SHORT) };
    // Wait for '>' prompt
    if !response_contains(&buf, n, ">") {
        return false;
    }

    // Safety: uart_* helpers honour the modem UART MMIO contract.
    unsafe {
        // Send message body + Ctrl-Z (0x1A)
        uart_puts(message);
        uart_putc(0x1A);
    }

    // Wait for +CMGS response
    // Safety: same at_send contract.
    let n2 = unsafe { at_send("", &mut buf, AT_TIMEOUT_LONG) };
    response_contains(&buf, n2, "+CMGS:")
}

/// Read unread SMS messages. Returns the count of messages read.
pub unsafe fn read_sms(messages: &mut [SmsMessage]) -> usize {
    let mut buf = [0u8; 1024];

    // Safety: at_send honours the modem UART MMIO contract.
    // Set text mode
    unsafe { at_send("AT+CMGF=1", &mut buf, AT_TIMEOUT_SHORT) };

    // List unread messages
    // Safety: same at_send contract.
    let n = unsafe { at_send("AT+CMGL=\"REC UNREAD\"", &mut buf, AT_TIMEOUT_LONG) };
    if !response_contains(&buf, n, "+CMGL:") {
        return 0;
    }

    // Parse +CMGL entries (simplified)
    // +CMGL: <index>,<stat>,<sender>,...\r\n<body>\r\n
    let mut count = 0usize;
    let mut pos = 0usize;
    while pos < n && count < messages.len() {
        // Find +CMGL:
        let cmgl = b"+CMGL:";
        let found = buf[pos..n].windows(cmgl.len()).position(|w| w == cmgl);
        let start = match found {
            Some(p) => pos + p + cmgl.len(),
            None => break,
        };

        // Parse index
        let mut idx_val = 0u8;
        let mut i = start;
        while i < n && buf[i] == b' ' {
            i += 1;
        }
        while i < n && buf[i].is_ascii_digit() {
            idx_val = idx_val.wrapping_mul(10).wrapping_add(buf[i] - b'0');
            i += 1;
        }
        messages[count].index = idx_val;

        // Skip to sender (third field in quotes)
        let mut quotes = 0u8;
        let mut sender_start = i;
        while i < n && quotes < 4 {
            if buf[i] == b'"' {
                quotes += 1;
                if quotes == 3 {
                    sender_start = i + 1;
                }
            }
            i += 1;
        }
        let sender_end = if quotes >= 4 { i - 1 } else { sender_start };
        let slen = (sender_end - sender_start).min(messages[count].sender.len());
        messages[count].sender[..slen].copy_from_slice(&buf[sender_start..sender_start + slen]);
        messages[count].sender_len = slen;

        // Find body (after \r\n, before next \r\n)
        while i < n && buf[i] != b'\n' {
            i += 1;
        }
        i += 1; // skip \n
        let body_start = i;
        while i < n && buf[i] != b'\r' {
            i += 1;
        }
        let blen = (i - body_start).min(messages[count].body.len());
        messages[count].body[..blen].copy_from_slice(&buf[body_start..body_start + blen]);
        messages[count].body_len = blen;

        count += 1;
        pos = i;
    }
    count
}

// ── SIM PIN management ───────────────────────────────────────────────────────

/// Enter the SIM PIN code. Returns true if PIN accepted.
pub unsafe fn enter_pin(pin: &str) -> bool {
    let mut buf = [0u8; 256];
    let mut cmd = [0u8; 32];
    let prefix = b"AT+CPIN=";
    cmd[..prefix.len()].copy_from_slice(prefix);
    let mut pos = prefix.len();
    for &b in pin.as_bytes() {
        if pos < cmd.len() && b.is_ascii_digit() {
            cmd[pos] = b;
            pos += 1;
        }
    }
    let cmd_str = core::str::from_utf8(&cmd[..pos]).unwrap_or("AT");
    // Safety: at_send honours the modem UART MMIO contract.
    let n = unsafe { at_send(cmd_str, &mut buf, AT_TIMEOUT_LONG) };
    if response_contains(&buf, n, "OK") {
        // Safety: single-threaded cooperative kernel — MODEM_STATUS is only
        // written from this sequential path.
        unsafe { MODEM_STATUS = ModemStatus::SimReady };
        true
    } else {
        false
    }
}

// ── Public API (mirrors WiFi driver pattern) ─────────────────────────────────

/// Initialize the cellular modem: power on, probe chipset, detect SIM/eSIM,
/// read identifiers. Returns Ok on success.
pub fn init() -> Result<(), &'static str> {
    // Safety: single-threaded cooperative kernel
    unsafe {
        MODEM_STATUS = ModemStatus::PoweringOn;

        // Initialize UART to modem
        uart_init();

        // Power on the modem via PWRKEY pulse
        if !gpio_status() {
            gpio_power_pulse();
            // Wait for modem to boot (~3s)
            let mut d = 12_000_000u32;
            while d > 0 {
                d -= 1;
                core::hint::spin_loop();
            }
        }

        // Probe chipset
        MODEM_CHIPSET = probe_chipset();
        if MODEM_CHIPSET == ModemChipset::Stub {
            MODEM_STATUS = ModemStatus::Error;
            return Err("modem: no chipset detected");
        }

        // Disable echo
        let mut buf = [0u8; 64];
        at_send("ATE0", &mut buf, AT_TIMEOUT_SHORT);

        // Detect SIM type
        SIM_TYPE_DETECTED = detect_sim();
        match SIM_TYPE_DETECTED {
            SimType::None => {
                MODEM_STATUS = ModemStatus::SimNotInserted;
                return Err("modem: no SIM detected");
            }
            SimType::Physical | SimType::Esim => {
                if MODEM_STATUS != ModemStatus::SimLocked {
                    MODEM_STATUS = ModemStatus::SimReady;
                }
            }
        }

        // Read identifiers
        read_imei();
        read_iccid();
        read_imsi();

        // If eSIM, enumerate profiles
        if SIM_TYPE_DETECTED == SimType::Esim {
            esim_list_profiles();
        }

        Ok(())
    }
}

/// Bring up the cellular data connection: register + PDP activate.
pub fn connect() -> Result<(), &'static str> {
    // Safety: single-threaded cooperative kernel — MODEM_STATUS is written only from the sequential bring-up/console path; the block below only calls the at_send/uart helpers (their MMIO contract holds here).
    unsafe {
        if MODEM_STATUS == ModemStatus::SimLocked {
            return Err("modem: SIM PIN required");
        }
        if MODEM_STATUS == ModemStatus::SimNotInserted {
            return Err("modem: no SIM");
        }

        MODEM_STATUS = ModemStatus::Searching;

        if !network_register() {
            MODEM_STATUS = ModemStatus::Error;
            return Err("modem: network registration failed");
        }

        detect_network_type();
        read_signal();

        // Set default APN if none configured
        if APN_LEN == 0 {
            let default_apn = b"internet";
            APN[..default_apn.len()].copy_from_slice(default_apn);
            APN_LEN = default_apn.len();
        }

        if !pdp_activate() {
            MODEM_STATUS = ModemStatus::Error;
            return Err("modem: PDP activation failed");
        }

        MODEM_STATUS = ModemStatus::Connected;
        Ok(())
    }
}

/// Disconnect: deactivate PDP and deregister.
pub fn disconnect() {
    // Safety: single-threaded cooperative kernel — modem state is written only from the sequential bring-up/console path; the block below only calls the at_send/uart helpers (their MMIO contract holds here).
    unsafe {
        let mut buf = [0u8; 128];
        at_send("AT+CGACT=0,1", &mut buf, AT_TIMEOUT_SHORT);
        MODEM_STATUS = ModemStatus::Registered;
        IP_ADDRESS = [0; 4];
    }
}

/// Power off the modem (AT+QPOWD for Quectel, AT+CPOF for `SIMCom`).
pub fn power_off() {
    // Safety: single-threaded cooperative kernel — MODEM_CHIPSET/MODEM_STATUS are written only from the sequential bring-up/console path; the block below only calls the at_send/uart helpers (their MMIO contract holds here).
    unsafe {
        let mut buf = [0u8; 128];
        match MODEM_CHIPSET {
            ModemChipset::QuectelEc200u => {
                at_send("AT+QPOWD", &mut buf, AT_TIMEOUT_LONG);
            }
            ModemChipset::SimcomSim7600 => {
                at_send("AT+CPOF", &mut buf, AT_TIMEOUT_LONG);
            }
            _ => {
                at_send("AT+CFUN=0", &mut buf, AT_TIMEOUT_LONG);
            }
        }
        MODEM_STATUS = ModemStatus::Off;
    }
}

/// Hardware reset the modem.
pub fn reset() {
    // Safety: single-threaded console path; gpio_reset_pulse honours the GPIO MMIO contract, MODEM_STATUS write is sequential.
    unsafe {
        gpio_reset_pulse();
        MODEM_STATUS = ModemStatus::PoweringOn;
        // Wait for reboot
        let mut d = 12_000_000u32;
        while d > 0 {
            d -= 1;
            core::hint::spin_loop();
        }
    }
}

/// Get the detected chipset.
pub fn chipset() -> ModemChipset {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { MODEM_CHIPSET }
}

/// Get chipset name as a string.
pub fn chipset_name() -> &'static str {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe {
        match MODEM_CHIPSET {
            ModemChipset::QuectelEc200u => "Quectel EC200U",
            ModemChipset::SimcomSim7600 => "SIMCom SIM7600",
            ModemChipset::GenericAt => "Generic AT Modem",
            ModemChipset::Stub => "none",
        }
    }
}

/// Get the current modem status.
pub fn status() -> ModemStatus {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { MODEM_STATUS }
}

/// Get the detected SIM type.
pub fn sim_type() -> SimType {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { SIM_TYPE_DETECTED }
}

/// Get the detected network type.
pub fn network_type() -> NetworkType {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { NETWORK_TYPE }
}

/// Check if the modem has an active data connection.
pub fn is_connected() -> bool {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { MODEM_STATUS == ModemStatus::Connected || MODEM_STATUS == ModemStatus::PdpActive }
}

/// Get the assigned IP address (4 bytes).
pub fn ip_address() -> [u8; 4] {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { IP_ADDRESS }
}

/// Get network config: IP, gateway, DNS.
pub fn network_config() -> ([u8; 4], [u8; 4], [u8; 4]) {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { (IP_ADDRESS, GATEWAY, DNS_PRIMARY) }
}

/// Get the IMEI string.
pub fn imei() -> &'static [u8] {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { &IMEI[..IMEI_LEN] }
}

/// Get the ICCID string.
pub fn iccid() -> &'static [u8] {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { &ICCID[..ICCID_LEN] }
}

/// Get the IMSI string.
pub fn imsi() -> &'static [u8] {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { &IMSI[..IMSI_LEN] }
}

/// Get the operator name.
pub fn operator_name() -> &'static [u8] {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { &OPERATOR[..OPERATOR_LEN] }
}

/// Get the signal strength in dBm.
pub fn signal_strength() -> i16 {
    // Safety: single-threaded cooperative kernel — eSIM profile table only mutated from the sequential console path.
    unsafe {
        read_signal();
        SIGNAL_RSSI
    }
}

/// Get the signal quality (BER 0-7, 99=unknown).
pub fn signal_ber() -> u8 {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { SIGNAL_BER }
}

/// Get the configured APN.
pub fn apn() -> &'static [u8] {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { &APN[..APN_LEN] }
}

/// Get the number of eSIM profiles.
pub fn esim_profile_count() -> usize {
    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    unsafe { ESIM_PROFILE_COUNT }
}

/// Get an eSIM profile by index.
pub fn esim_profile(index: usize) -> Option<&'static EsimProfile> {
    // Safety: single-threaded cooperative kernel — eSIM profile table only mutated from the sequential console path.
    unsafe {
        if index < ESIM_PROFILE_COUNT {
            Some(&ESIM_PROFILES[index])
        } else {
            None
        }
    }
}

/// Print modem status to the system UART (for boot diagnostics).
pub fn print_status() {
    let mut uart = crate::drivers::uart::Uart::new();

    uart.write(b"[modem] chipset: ");
    uart.write(chipset_name().as_bytes());
    uart.write(b"\r\n");

    uart.write(b"[modem] status:  ");
    uart.write(match status() {
        ModemStatus::Off => &b"off"[..],
        ModemStatus::PoweringOn => &b"powering-on"[..],
        ModemStatus::SimReady => &b"sim-ready"[..],
        ModemStatus::Searching => &b"searching"[..],
        ModemStatus::Registered => &b"registered"[..],
        ModemStatus::Connected => &b"connected"[..],
        ModemStatus::PdpActive => &b"pdp-active"[..],
        ModemStatus::SimLocked => &b"sim-locked"[..],
        ModemStatus::SimNotInserted => &b"sim-not-inserted"[..],
        ModemStatus::Error => &b"error"[..],
    });
    uart.write(b"\r\n");

    uart.write(b"[modem] sim:     ");
    uart.write(match sim_type() {
        SimType::Physical => &b"physical"[..],
        SimType::Esim => &b"eSIM"[..],
        SimType::None => &b"none"[..],
    });
    uart.write(b"\r\n");

    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    if unsafe { IMEI_LEN } > 0 {
        uart.write(b"[modem] IMEI:    ");
        uart.write(imei());
        uart.write(b"\r\n");
    }

    // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
    if unsafe { ICCID_LEN } > 0 {
        uart.write(b"[modem] ICCID:   ");
        uart.write(iccid());
        uart.write(b"\r\n");
    }

    if is_connected() {
        let ip = ip_address();
        uart.write(b"[modem] IP:      ");
        let mut ip_buf = [0u8; 16];
        let ip_len = format_ip(ip, &mut ip_buf);
        uart.write(&ip_buf[..ip_len]);
        uart.write(b"\r\n");

        uart.write(b"[modem] network: ");
        uart.write(match network_type() {
            NetworkType::Lte => &b"LTE"[..],
            NetworkType::CatM1 => &b"Cat-M1"[..],
            NetworkType::NbIot => &b"NB-IoT"[..],
            NetworkType::Umts => &b"UMTS"[..],
            NetworkType::Edge => &b"EDGE"[..],
            NetworkType::Gprs => &b"GPRS"[..],
            NetworkType::Unknown => &b"unknown"[..],
        });
        uart.write(b"\r\n");

        // Safety: single-threaded cooperative kernel — this modem-state static is written only from the sequential bring-up/console path (init/connect/CLI).
        if unsafe { OPERATOR_LEN } > 0 {
            uart.write(b"[modem] operator:");
            uart.write(operator_name());
            uart.write(b"\r\n");
        }
    }

    if sim_type() == SimType::Esim {
        let count = esim_profile_count();
        uart.write(b"[modem] eSIM profiles: ");
        uart.write_byte(b'0' + (count as u8 % 10));
        uart.write(b"\r\n");
        for i in 0..count {
            if let Some(p) = esim_profile(i) {
                uart.write(b"  [");
                uart.write_byte(b'0' + (i as u8 % 10));
                uart.write(b"] ");
                uart.write(&p.provider[..p.provider_len]);
                if p.active {
                    uart.write(b" (active)");
                }
                uart.write(b"\r\n");
            }
        }
    }
}

/// Format an IPv4 address into a byte buffer. Returns the length written.
fn format_ip(ip: [u8; 4], buf: &mut [u8; 16]) -> usize {
    let mut pos = 0usize;
    for (i, &octet) in ip.iter().enumerate() {
        if i > 0 {
            buf[pos] = b'.';
            pos += 1;
        }
        if octet >= 100 {
            buf[pos] = b'0' + octet / 100;
            pos += 1;
        }
        if octet >= 10 {
            buf[pos] = b'0' + (octet / 10) % 10;
            pos += 1;
        }
        buf[pos] = b'0' + octet % 10;
        pos += 1;
    }
    pos
}

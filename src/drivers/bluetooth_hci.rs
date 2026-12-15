/// Bluetooth 5.3 + BLE driver — HCI UART transport
///
/// The Orange Pi 5 Ultra WiFi/BT combo module (AP6275P or RTL8852BE)
/// exposes the Bluetooth controller over a UART HCI interface.  This
/// driver manages:
///   - UART-based HCI transport (H4 protocol)
///   - Controller initialisation and firmware download
///   - HCI command/event exchange
///   - BLE advertising and scanning
///
/// The BT controller shares the combo chip with WiFi.  The BT side is
/// powered on via a dedicated BT_REG_ON GPIO (managed by wifi_rk3588.rs)
/// and communicates over UART4 at 0xFEB5_0000.
///
/// Source: Bluetooth Core Specification 5.3, Vol 4 Part A (HCI UART Transport)
use crate::kernel::memory;

pub const ENABLED: bool = memory::ENABLE_BLUETOOTH;

/// Default UART baud rate for BT HCI (after firmware init may increase).
pub const DEFAULT_BAUD: u32 = 115_200;
/// Max HCI command/event buffer size.
pub const HCI_MAX_BUF: usize = 260;

// ---------------------------------------------------------------------------
// HCI packet types (H4 protocol, Bluetooth Core Spec 5.3 Vol 4 Part A)
// ---------------------------------------------------------------------------
const HCI_CMD_PKT: u8 = 0x01;
const HCI_ACL_PKT: u8 = 0x02;
const HCI_SCO_PKT: u8 = 0x03;
const HCI_EVT_PKT: u8 = 0x04;

// HCI command opcodes (OGF << 10 | OCF)
mod hci_cmd {
    /// Reset the controller (OGF=0x03, OCF=0x0003).
    pub const RESET: u16 = 0x0C03;
    /// Read local version (OGF=0x04, OCF=0x0001).
    pub const READ_LOCAL_VERSION: u16 = 0x1001;
    /// Read BD address (OGF=0x04, OCF=0x0009).
    pub const READ_BD_ADDR: u16 = 0x1009;
    /// Set event mask (OGF=0x03, OCF=0x0001).
    pub const SET_EVENT_MASK: u16 = 0x0C01;
    /// LE Set Advertising Parameters (OGF=0x08, OCF=0x0006).
    pub const LE_SET_ADV_PARAMS: u16 = 0x2006;
    /// LE Set Advertising Data (OGF=0x08, OCF=0x0008).
    pub const LE_SET_ADV_DATA: u16 = 0x2008;
    /// LE Set Advertise Enable (OGF=0x08, OCF=0x000A).
    pub const LE_SET_ADV_ENABLE: u16 = 0x200A;
    /// LE Set Scan Parameters (OGF=0x08, OCF=0x000B).
    pub const LE_SET_SCAN_PARAMS: u16 = 0x200B;
    /// LE Set Scan Enable (OGF=0x08, OCF=0x000C).
    pub const LE_SET_SCAN_ENABLE: u16 = 0x200C;
}

// HCI event codes
const EVT_CMD_COMPLETE: u8 = 0x0E;
const EVT_CMD_STATUS: u8 = 0x0F;
const EVT_LE_META: u8 = 0x3E;

// LE sub-event codes
const LE_ADV_REPORT: u8 = 0x02;

// ---------------------------------------------------------------------------
// UART register offsets (PL011-compatible, RK3588 UART4)
// ---------------------------------------------------------------------------
mod uart_reg {
    pub const DR: usize = 0x00; // Data register
    pub const FR: usize = 0x18; // Flag register
    pub const IBRD: usize = 0x24; // Integer baud rate divisor
    pub const FBRD: usize = 0x28; // Fractional baud rate divisor
    pub const LCR: usize = 0x2C; // Line control register
    pub const CR: usize = 0x30; // Control register
}

// FR bits
const FR_TXFF: u32 = 1 << 5; // TX FIFO full
const FR_RXFE: u32 = 1 << 4; // RX FIFO empty
const FR_BUSY: u32 = 1 << 3; // UART busy

// CR bits
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;

// LCR bits
const LCR_WLEN8: u32 = 0x3 << 5; // 8 data bits
const LCR_FEN: u32 = 1 << 4; // FIFO enable
const LCR_STP1: u32 = 0; // 1 stop bit

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BtState {
    Uninitialised,
    Ready,
    Advertising,
    Scanning,
    Fault,
}

/// BD_ADDR (Bluetooth Device Address) — 6 bytes.
#[derive(Copy, Clone, Debug)]
pub struct BdAddr(pub [u8; 6]);

impl BdAddr {
    pub const EMPTY: Self = Self([0; 6]);
}

/// BLE advertisement report from scanning.
#[derive(Copy, Clone, Debug)]
pub struct BleAdvReport {
    pub addr: BdAddr,
    pub rssi: i8,
    pub data_len: u8,
    pub data: [u8; 31], // Max BLE adv data
}

pub struct BluetoothDevice {
    uart_base: usize,
    state: BtState,
    bd_addr: BdAddr,
    hci_buf: [u8; HCI_MAX_BUF],
}

impl BluetoothDevice {
    pub const fn new(uart_base: usize) -> Self {
        Self {
            uart_base,
            state: BtState::Uninitialised,
            bd_addr: BdAddr::EMPTY,
            hci_buf: [0u8; HCI_MAX_BUF],
        }
    }

    // -- UART MMIO helpers --

    unsafe fn read32(&self, off: usize) -> u32 {
        ((self.uart_base + off) as *const u32).read_volatile()
    }

    unsafe fn write32(&self, off: usize, val: u32) {
        ((self.uart_base + off) as *mut u32).write_volatile(val);
    }

    unsafe fn uart_putc(&self, byte: u8) {
        while self.read32(uart_reg::FR) & FR_TXFF != 0 {
            core::hint::spin_loop();
        }
        self.write32(uart_reg::DR, byte as u32);
    }

    unsafe fn uart_getc(&self) -> Option<u8> {
        if self.read32(uart_reg::FR) & FR_RXFE != 0 {
            return None;
        }
        Some((self.read32(uart_reg::DR) & 0xFF) as u8)
    }

    unsafe fn uart_getc_blocking(&self) -> u8 {
        loop {
            if let Some(b) = self.uart_getc() {
                return b;
            }
            core::hint::spin_loop();
        }
    }

    // -- HCI transport (H4 protocol) --

    /// Send an HCI command over UART.
    unsafe fn hci_send_cmd(&self, opcode: u16, params: &[u8]) {
        self.uart_putc(HCI_CMD_PKT);
        self.uart_putc((opcode & 0xFF) as u8);
        self.uart_putc(((opcode >> 8) & 0xFF) as u8);
        self.uart_putc(params.len() as u8);
        for &b in params {
            self.uart_putc(b);
        }
    }

    /// Wait for an HCI event and read it into `hci_buf`.
    /// Returns the event code and parameter length.
    unsafe fn hci_recv_event(&mut self) -> (u8, u8) {
        // Wait for event packet indicator
        let mut n = 0u32;
        loop {
            let ind = self.uart_getc_blocking();
            if ind == HCI_EVT_PKT {
                break;
            }
            n += 1;
            if n > 10_000 {
                return (0, 0);
            }
        }
        let evt_code = self.uart_getc_blocking();
        let param_len = self.uart_getc_blocking();
        for i in 0..param_len as usize {
            if i < self.hci_buf.len() {
                self.hci_buf[i] = self.uart_getc_blocking();
            }
        }
        (evt_code, param_len)
    }

    /// Send an HCI command and wait for Command Complete event.
    /// Returns `Ok(())` if status byte is 0x00 (success).
    unsafe fn hci_cmd_complete(&mut self, opcode: u16, params: &[u8]) -> Result<(), ()> {
        self.hci_send_cmd(opcode, params);
        let (evt, _len) = self.hci_recv_event();
        if evt != EVT_CMD_COMPLETE {
            return Err(());
        }
        // hci_buf[0] = num_hci_command_packets
        // hci_buf[1..2] = opcode (should match)
        // hci_buf[3] = status (0 = success)
        if self.hci_buf.len() < 4 {
            return Err(());
        }
        if self.hci_buf[3] != 0x00 {
            return Err(());
        }
        Ok(())
    }

    // -- Public API --

    /// Probe the BT controller by sending a HCI Reset.
    pub fn probe(&mut self) -> bool {
        if !ENABLED {
            return false;
        }
        unsafe {
            self.hci_send_cmd(hci_cmd::RESET, &[]);
            let (evt, _) = self.hci_recv_event();
            evt == EVT_CMD_COMPLETE && self.hci_buf.get(3).copied() == Some(0x00)
        }
    }

    /// Initialise the UART and BT controller.
    ///
    /// Sequence:
    ///   1. Configure UART for 115200 baud, 8N1
    ///   2. HCI Reset
    ///   3. Read local BD address
    ///   4. Set event mask for LE events
    pub fn init(&mut self) -> Result<(), ()> {
        if !ENABLED {
            return Err(());
        }
        unsafe {
            // ── UART setup ──────────────────────────────────────────────
            // Disable UART
            self.write32(uart_reg::CR, 0);
            // Flush FIFO
            for _ in 0..1000 {
                core::hint::spin_loop();
            }

            // Baud rate: assuming 48 MHz UART clock
            // divisor = 48_000_000 / (16 × 115200) = 26.0417
            // IBRD = 26, FBRD = round(0.0417 × 64) = 3
            self.write32(uart_reg::IBRD, 26);
            self.write32(uart_reg::FBRD, 3);

            // 8N1, FIFO enabled
            self.write32(uart_reg::LCR, LCR_WLEN8 | LCR_FEN | LCR_STP1);

            // Enable UART + TX + RX
            self.write32(uart_reg::CR, CR_UARTEN | CR_TXE | CR_RXE);

            // ── HCI init sequence ───────────────────────────────────────
            // 1. Reset
            self.hci_cmd_complete(hci_cmd::RESET, &[])?;

            // 2. Read BD Address
            self.hci_cmd_complete(hci_cmd::READ_BD_ADDR, &[])?;
            // BD address is in hci_buf[4..10] (6 bytes, LSB first)
            if self.hci_buf.len() >= 10 {
                for i in 0..6 {
                    self.bd_addr.0[i] = self.hci_buf[4 + i];
                }
            }

            // 3. Set event mask — enable LE Meta events
            let mask: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x1F, 0x00, 0x20];
            self.hci_cmd_complete(hci_cmd::SET_EVENT_MASK, &mask)?;
        }

        self.state = BtState::Ready;
        Ok(())
    }

    /// Get the local Bluetooth device address.
    pub fn bd_addr(&self) -> BdAddr {
        self.bd_addr
    }

    /// Start BLE advertising with the given data.
    ///
    /// `adv_data` is the raw AD structure payload (max 31 bytes).
    pub fn ble_advertise_start(&mut self, adv_data: &[u8]) -> Result<(), ()> {
        if self.state != BtState::Ready {
            return Err(());
        }
        if adv_data.len() > 31 {
            return Err(());
        }
        unsafe {
            // Set advertising parameters (defaults: 100ms interval, all channels)
            let params: [u8; 15] = [
                0xA0, 0x00, // min interval (100ms = 0x00A0 × 0.625ms)
                0xA0, 0x00, // max interval
                0x00, // adv type: ADV_IND (connectable undirected)
                0x00, // own addr type: public
                0x00, // peer addr type
                0, 0, 0, 0, 0, 0,    // peer addr (unused for ADV_IND)
                0x07, // channel map: all 3 channels (37, 38, 39)
                0x00, // filter policy: allow all
            ];
            self.hci_cmd_complete(hci_cmd::LE_SET_ADV_PARAMS, &params)?;

            // Set advertising data
            let mut data_cmd = [0u8; 32]; // 1 byte length + 31 bytes data
            data_cmd[0] = adv_data.len() as u8;
            data_cmd[1..1 + adv_data.len()].copy_from_slice(adv_data);
            self.hci_cmd_complete(hci_cmd::LE_SET_ADV_DATA, &data_cmd[..1 + adv_data.len()])?;

            // Enable advertising
            self.hci_cmd_complete(hci_cmd::LE_SET_ADV_ENABLE, &[0x01])?;
        }
        self.state = BtState::Advertising;
        Ok(())
    }

    /// Stop BLE advertising.
    pub fn ble_advertise_stop(&mut self) -> Result<(), ()> {
        if self.state != BtState::Advertising {
            return Err(());
        }
        unsafe {
            self.hci_cmd_complete(hci_cmd::LE_SET_ADV_ENABLE, &[0x00])?;
        }
        self.state = BtState::Ready;
        Ok(())
    }

    /// Start BLE passive scanning.
    pub fn ble_scan_start(&mut self) -> Result<(), ()> {
        if self.state != BtState::Ready {
            return Err(());
        }
        unsafe {
            // Set scan parameters: passive, 10ms window, 10ms interval
            let params: [u8; 7] = [
                0x00, // scan type: passive
                0x10, 0x00, // scan interval (10ms = 0x0010 × 0.625ms)
                0x10, 0x00, // scan window
                0x00, // own addr type: public
                0x00, // filter: accept all
            ];
            self.hci_cmd_complete(hci_cmd::LE_SET_SCAN_PARAMS, &params)?;

            // Enable scanning (filter duplicates = yes)
            self.hci_cmd_complete(hci_cmd::LE_SET_SCAN_ENABLE, &[0x01, 0x01])?;
        }
        self.state = BtState::Scanning;
        Ok(())
    }

    /// Stop BLE scanning.
    pub fn ble_scan_stop(&mut self) -> Result<(), ()> {
        if self.state != BtState::Scanning {
            return Err(());
        }
        unsafe {
            self.hci_cmd_complete(hci_cmd::LE_SET_SCAN_ENABLE, &[0x00, 0x00])?;
        }
        self.state = BtState::Ready;
        Ok(())
    }

    /// Poll for a BLE advertisement report during scanning.
    ///
    /// Returns `Some(report)` if an advertisement was received, `None` otherwise.
    /// This is non-blocking — call in a loop or from a periodic timer.
    pub fn ble_poll_adv_report(&mut self) -> Option<BleAdvReport> {
        if self.state != BtState::Scanning {
            return None;
        }
        unsafe {
            // Check if there's data available on UART
            if self.read32(uart_reg::FR) & FR_RXFE != 0 {
                return None;
            }
            let (evt, _len) = self.hci_recv_event();
            if evt != EVT_LE_META {
                return None;
            }
            if self.hci_buf.get(0).copied() != Some(LE_ADV_REPORT) {
                return None;
            }

            // Parse advertisement report
            // hci_buf[0] = sub-event (0x02)
            // hci_buf[1] = num_reports
            // hci_buf[2] = event_type
            // hci_buf[3] = addr_type
            // hci_buf[4..10] = addr (6 bytes)
            // hci_buf[10] = data_length
            // hci_buf[11..11+data_length] = data
            // hci_buf[11+data_length] = RSSI
            if self.hci_buf.len() < 12 {
                return None;
            }

            let mut addr = [0u8; 6];
            addr.copy_from_slice(&self.hci_buf[4..10]);
            let data_len = self.hci_buf[10].min(31);
            let mut data = [0u8; 31];
            let data_end = 11 + data_len as usize;
            if data_end < self.hci_buf.len() {
                data[..data_len as usize].copy_from_slice(&self.hci_buf[11..data_end]);
            }
            let rssi = if data_end < self.hci_buf.len() {
                self.hci_buf[data_end] as i8
            } else {
                -127
            };

            Some(BleAdvReport {
                addr: BdAddr(addr),
                rssi,
                data_len,
                data,
            })
        }
    }

    pub fn state(&self) -> BtState {
        self.state
    }
}

/// Construct the default BT device using UART4.
pub fn default_device() -> BluetoothDevice {
    BluetoothDevice::new(memory::RK3588_BT_UART_BASE)
}

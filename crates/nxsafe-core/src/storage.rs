//! What the core needs from non-volatile memory (FRAM on the MCU, RAM in
//! tests and the emulator).
//!
//! Two settings slots and an append-only log.  The driver only moves bytes:
//! validity (magic, table digest, CRC) and which slot is newer are decided
//! by `settings`, so the power-loss argument lives in tested code.

/// One settings record.
pub const SLOT_LEN: usize = 320;
/// One alarm-log record.
pub const LOG_REC_LEN: usize = 16;

pub trait Storage {
    /// Reads slot 0 or 1; false if it cannot be read at all.
    fn read_slot(&mut self, slot: u8, out: &mut [u8; SLOT_LEN]) -> bool;
    /// Writes slot 0 or 1.  May be interrupted by a power cut at any byte.
    fn write_slot(&mut self, slot: u8, data: &[u8; SLOT_LEN]);
    /// Appends one record to the alarm log (a bounded ring on the device).
    fn append_log(&mut self, rec: &[u8; LOG_REC_LEN]);
}

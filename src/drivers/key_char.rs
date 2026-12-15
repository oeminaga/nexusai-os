//! Text-input character policy for generated GUI scripts.
//!
//! Split out of `virtio_input.rs` (the same pure-logic split as `sd_math.rs`)
//! so the host suite can exercise it directly: `virtio_input` reaches MMIO and
//! `crate::drivers::pci`, so it cannot be `#[path]`-included into the test
//! crate, and this policy is the part worth testing.
//!
//! `scancode_to_bytes` is a TERMINAL mapper -- it is what feeds the console,
//! so it renders Enter as `\r`, Backspace as `0x7f`, Tab as `\t`, Escape as
//! `0x1b`, Ctrl+A as `0x01`, and the arrow/Home/End/Delete keys as multi-byte
//! VT100 escape sequences.  A GUI text field wants none of those: a script
//! doing `buf += ch` with an arrow key would paint `\x1b[A` on screen.
//!
//! This module is the single place that decides "is this keystroke a character
//! a text field should append?", so `_gui.key_char()` and any future consumer
//! answer it identically.

/// The printable character a terminal byte sequence represents, if any.
///
/// `Some(b)` only for a single byte in the printable ASCII range
/// (0x20 space through 0x7e `~`).  Everything else -- control bytes and every
/// multi-byte escape sequence -- is `None`, because it is a command rather
/// than text.
pub fn printable_from_bytes(buf: [u8; 4], len: usize) -> Option<u8> {
    // len != 1 is a VT100 escape sequence (arrows, Home/End, Delete).
    if len != 1 {
        return None;
    }
    let byte = buf[0];
    if (0x20..=0x7e).contains(&byte) {
        Some(byte)
    } else {
        // Control byte: Enter (0x0d), Backspace (0x7f), Tab (0x09),
        // Escape (0x1b), Ctrl+letter (0x01..0x1a).  The caller dispatches
        // these on the scancode instead.
        None
    }
}

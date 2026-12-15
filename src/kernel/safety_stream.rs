//! Safety-link frames on a byte stream (2026-11-21, host-link slice).
//!
//! The board carries the safety link on SPI, where a transfer is a frame.
//! QEMU has no such bus, so the bench and the tests run the link over a UART
//! (the second PL011 of the `virt` machine) to `tools/safety_mcu_emu`.  A
//! UART is a byte stream: the reader can start in the middle of a frame and
//! can be handed garbage.  This leaf frames and re-synchronises; it is
//! mounted by the kernel and, through `#[path]`, by the emulator, so both
//! ends run one implementation.
//!
//! Format: `u16` little-endian frame length, then the frame.
//!
//! A position is taken as a frame start only if the length is a legal frame
//! length AND the next two bytes are the frame magic; a complete candidate
//! must then pass `frame::decode` (header and CRC-32C).  A failed candidate
//! costs one byte, so a false start can never swallow a real frame for longer
//! than one frame length of traffic.  Nothing here is trusted: the endpoint
//! still judges session, tag and sequence of everything this lets through.
//!
//! Pure, no alloc, no panics on any input (checked accessors only).

use nxsafe_link::frame::{self, MAGIC, MAX_FRAME};

/// Shortest legal frame: header, tag and CRC with an empty payload.
const MIN_FRAME: usize = frame::HEADER_LEN + frame::TAG_LEN + frame::CRC_LEN;
const PREFIX: usize = 2;
/// Bytes one frame needs on the stream.
pub const MAX_STREAM: usize = PREFIX + MAX_FRAME;
/// Two frames' worth: a whole candidate always fits behind a partial one.
const CAP: usize = 2 * MAX_STREAM;

/// Writes `frame` with its length prefix; `None` if it is not a possible
/// frame length or `out` is too small.
pub fn encode(frame: &[u8], out: &mut [u8]) -> Option<usize> {
    if frame.len() < MIN_FRAME || frame.len() > MAX_FRAME {
        return None;
    }
    let len = u16::try_from(frame.len()).ok()?;
    let total = PREFIX + frame.len();
    out.get_mut(..PREFIX)?.copy_from_slice(&len.to_le_bytes());
    out.get_mut(PREFIX..total)?.copy_from_slice(frame);
    Some(total)
}

pub struct Deframer {
    buf: [u8; CAP],
    len: usize,
    resyncs: u32,
}

impl Default for Deframer {
    fn default() -> Self {
        Self::new()
    }
}

enum Look {
    /// Not a frame start: drop one byte.
    Skip,
    /// Could be one; more bytes are needed.
    Wait,
    /// A complete candidate of this frame length.
    Whole(usize),
}

impl Deframer {
    pub const fn new() -> Self {
        Deframer {
            buf: [0; CAP],
            len: 0,
            resyncs: 0,
        }
    }

    /// Bytes dropped while looking for a frame start (saturating).
    pub fn resyncs(&self) -> u32 {
        self.resyncs
    }

    /// Takes as many of `bytes` as there is room for and returns that count.
    /// Call `pop` until it returns `None`, then push the rest.
    pub fn push(&mut self, bytes: &[u8]) -> usize {
        let room = CAP - self.len.min(CAP);
        let n = bytes.len().min(room);
        if let (Some(dst), Some(src)) = (self.buf.get_mut(self.len..self.len + n), bytes.get(..n)) {
            dst.copy_from_slice(src);
            self.len += n;
        }
        n
    }

    fn look(&self) -> Look {
        let have = self.buf.get(..self.len).unwrap_or(&[]);
        let (Some(&lo), Some(&hi)) = (have.first(), have.get(1)) else {
            return Look::Wait;
        };
        let flen = usize::from(u16::from_le_bytes([lo, hi]));
        if !(MIN_FRAME..=MAX_FRAME).contains(&flen) {
            return Look::Skip;
        }
        // The magic follows the length; check as much of it as has arrived.
        for (k, want) in MAGIC.iter().enumerate() {
            match have.get(PREFIX + k) {
                Some(got) if got != want => return Look::Skip,
                Some(_) => {}
                None => return Look::Wait,
            }
        }
        if have.len() < PREFIX + flen {
            return Look::Wait;
        }
        Look::Whole(flen)
    }

    fn drop_front(&mut self, n: usize) {
        let n = n.min(self.len);
        self.buf.copy_within(n..self.len, 0);
        self.len -= n;
    }

    /// The next whole, CRC-clean frame, copied into `out`.
    pub fn pop(&mut self, out: &mut [u8; MAX_FRAME]) -> Option<usize> {
        loop {
            match self.look() {
                Look::Wait => return None,
                Look::Skip => {
                    self.drop_front(1);
                    self.resyncs = self.resyncs.saturating_add(1);
                }
                Look::Whole(flen) => {
                    let candidate = self.buf.get(PREFIX..PREFIX + flen)?;
                    if frame::decode(candidate).is_ok() {
                        out.get_mut(..flen)?.copy_from_slice(candidate);
                        self.drop_front(PREFIX + flen);
                        return Some(flen);
                    }
                    self.drop_front(1);
                    self.resyncs = self.resyncs.saturating_add(1);
                }
            }
        }
    }
}

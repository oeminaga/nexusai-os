//! MTP over USB bulk: the container assembler and the ZLP rule (2026-11-16,
//! USB MTP plan 3 Task 4 — plan
//! docs/superpowers/plans/2026-11-16-usb-mtp-board-transport.md).  Pure leaf,
//! host-tested in `tests/mtp_bulk_tests.rs`.
//!
//! USB Still Image Capture Device Definition §7.2 / MTP 1.1 Appendix D: a
//! container is one bulk transfer.  It spans as many max-packet-size (MPS)
//! packets as its length field says; a packet shorter than MPS ends the
//! transfer, and a transfer whose length is an exact MPS multiple (0
//! included) is closed by a zero-length packet (ZLP).
//!
//! `OutAssembler` turns bulk-OUT packets back into containers for
//! `mtp_proto::Responder::handle`:
//! * a command or small data container is buffered up to `MAX_CONTAINER`;
//! * a larger one (a PC pushing a `SendObject` the read-only responder
//!   refuses, risk 4 of the plan) is counted down WITHOUT buffering and
//!   yields `Out::Discarded`, so a 5 GB push costs no RAM and cannot desync
//!   the next command; a declared 0xFFFFFFFF (MTP 1.1 §D.3, > 4 GiB) is
//!   discarded until its short packet;
//! * a short packet before the declared length is `ShortContainer`, a
//!   declared length under the 12-byte header (or one a packet overruns) is
//!   `BadLength`; either resets the assembler, so the next packet is read as
//!   the start of a fresh container (the host recovers by resending).
//!
//! A ZLP while idle is the host closing an exact-multiple transfer the
//! assembler already completed, and is ignored.

use alloc::vec::Vec;

/// Largest container buffered for the responder (commands are <= 32 bytes;
/// no data-out phase is ever interpreted).
pub const MAX_CONTAINER: usize = 64 * 1024;

const HEADER: usize = 12;
const UNKNOWN_LEN: u32 = u32::MAX;

pub enum Out {
    Container(Vec<u8>),
    Discarded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BulkError {
    ShortContainer,
    BadLength,
}

enum State {
    Idle,
    /// Buffering a container of `declared` bytes.
    Buffer {
        declared: usize,
    },
    /// Counting down an oversized container; `None` = until a short packet.
    Discard {
        remaining: Option<u64>,
    },
}

pub struct OutAssembler {
    state: State,
    buf: Vec<u8>,
}

impl Default for OutAssembler {
    fn default() -> Self {
        Self::new()
    }
}

impl OutAssembler {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: State::Idle,
            buf: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.state = State::Idle;
        self.buf = Vec::new();
    }

    fn fail(&mut self, e: BulkError) -> Result<Option<Out>, BulkError> {
        self.reset();
        Err(e)
    }

    /// Feed one bulk-OUT packet of a link whose max packet size is `mps`.
    pub fn push(&mut self, pkt: &[u8], mps: usize) -> Result<Option<Out>, BulkError> {
        let short = pkt.len() < mps;
        match self.state {
            State::Idle => {
                if pkt.is_empty() {
                    return Ok(None);
                }
                if pkt.len() < 4 {
                    return self.fail(BulkError::ShortContainer);
                }
                let declared = u32::from_le_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]);
                if (declared as usize) < HEADER {
                    return self.fail(BulkError::BadLength);
                }
                if declared == UNKNOWN_LEN || declared as usize > MAX_CONTAINER {
                    // `declared` > MAX_CONTAINER > any HS packet; guard a
                    // pathological caller packet anyway.
                    if pkt.len() as u64 > u64::from(declared) {
                        return self.fail(BulkError::BadLength);
                    }
                    let remaining =
                        (declared != UNKNOWN_LEN).then(|| u64::from(declared) - pkt.len() as u64);
                    self.state = State::Discard { remaining };
                    return self.discard_step(short);
                }
                self.buf = Vec::with_capacity(declared as usize);
                self.state = State::Buffer {
                    declared: declared as usize,
                };
                self.buffer_step(pkt, short)
            }
            State::Buffer { .. } => self.buffer_step(pkt, short),
            State::Discard { remaining } => {
                if let Some(r) = remaining {
                    if pkt.len() as u64 > r {
                        return self.fail(BulkError::BadLength);
                    }
                    self.state = State::Discard {
                        remaining: Some(r - pkt.len() as u64),
                    };
                }
                self.discard_step(short)
            }
        }
    }

    fn buffer_step(&mut self, pkt: &[u8], short: bool) -> Result<Option<Out>, BulkError> {
        let State::Buffer { declared } = self.state else {
            return Ok(None);
        };
        if self.buf.len() + pkt.len() > declared {
            return self.fail(BulkError::BadLength);
        }
        self.buf.extend_from_slice(pkt);
        if self.buf.len() == declared {
            let c = core::mem::take(&mut self.buf);
            self.reset();
            return Ok(Some(Out::Container(c)));
        }
        if short {
            return self.fail(BulkError::ShortContainer);
        }
        Ok(None)
    }

    fn discard_step(&mut self, short: bool) -> Result<Option<Out>, BulkError> {
        let State::Discard { remaining } = self.state else {
            return Ok(None);
        };
        let done = match remaining {
            Some(0) => true,
            Some(_) if short => return self.fail(BulkError::ShortContainer),
            Some(_) => false,
            None => short,
        };
        if done {
            self.reset();
            return Ok(Some(Out::Discarded));
        }
        Ok(None)
    }
}

/// True when a bulk transfer of `total_len` bytes must be closed by a ZLP:
/// its length is an exact multiple of the max packet size (0 included).
#[must_use]
pub fn needs_zlp(total_len: u64, mps: usize) -> bool {
    mps != 0 && total_len.is_multiple_of(mps as u64)
}

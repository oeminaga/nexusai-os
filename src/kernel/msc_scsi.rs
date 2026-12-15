//! USB Mass Storage Bulk-Only Transport framing + read-only SCSI target
//! (2026-11-21, USB read-only drive plan Task 3).
//!
//! Pure leaf: no I/O, no USB, no knowledge of exFAT.  The transport glue
//! (Task 6) feeds it CBWs from the bulk-OUT endpoint, serves `Action::Read`
//! by reading sectors of the generated volume, and owns the BOT 1.0 §6.7
//! residue / stall cases; this module only decides WHAT the command means.
//!
//! Why read-only is enforced here as well as in the volume: the recordings
//! stick is how PHI leaves a HIPAA-bound device, so a host that tries to
//! write (or format, or WRITE BUFFER) must get a definite WRITE PROTECTED
//! answer and the MODE SENSE write-protect bit, never a silent success that
//! the kernel then discards.  Block size is fixed at 512 (what exfat_view
//! emits).
//!
//! Unit attention: when a medium changes into `Ready` with a different
//! serial than before, the next medium-access command fails once with
//! MEDIUM CHANGED (06/28/00), as SPC-4 requires so the host re-reads the
//! volume instead of trusting a stale cache.  INQUIRY and REQUEST SENSE
//! never consume it (SPC-4 §5.14).

use alloc::vec;
use alloc::vec::Vec;

pub const BLOCK_SIZE: u32 = 512;
const CBW_SIG: u32 = 0x4342_5355; // "USBC", little-endian on the wire
const CSW_SIG: u32 = 0x5342_5355; // "USBS"
pub const CBW_LEN: usize = 31;
pub const CSW_LEN: usize = 13;
pub const CSW_PASS: u8 = 0;
pub const CSW_FAIL: u8 = 1;
pub const CSW_PHASE_ERROR: u8 = 2;

/// Command Block Wrapper (BOT 1.0 §5.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cbw {
    pub tag: u32,
    pub data_len: u32,
    pub dir_in: bool,
    pub lun: u8,
    pub cb: [u8; 16],
    pub cb_len: u8,
}

/// Parse a CBW: exactly 31 bytes, signature "USBC", CB length 1..=16, LUN 0
/// (single-LUN device).  Reserved high bits of the LUN / length bytes are
/// masked, not rejected (§5.1 marks them reserved).
#[must_use]
pub fn parse_cbw(pkt: &[u8]) -> Option<Cbw> {
    if pkt.len() != CBW_LEN {
        return None;
    }
    if u32::from_le_bytes([pkt[0], pkt[1], pkt[2], pkt[3]]) != CBW_SIG {
        return None;
    }
    let lun = pkt[13] & 0x0F;
    let cb_len = pkt[14] & 0x1F;
    if lun != 0 || cb_len == 0 || cb_len > 16 {
        return None;
    }
    let mut cb = [0u8; 16];
    cb.copy_from_slice(&pkt[15..31]);
    Some(Cbw {
        tag: u32::from_le_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]),
        data_len: u32::from_le_bytes([pkt[8], pkt[9], pkt[10], pkt[11]]),
        dir_in: pkt[12] & 0x80 != 0,
        lun,
        cb,
        cb_len,
    })
}

/// Command Status Wrapper (BOT 1.0 §5.2).
#[must_use]
pub fn csw(tag: u32, residue: u32, status: u8) -> [u8; 13] {
    let mut o = [0u8; 13];
    o[0..4].copy_from_slice(&CSW_SIG.to_le_bytes());
    o[4..8].copy_from_slice(&tag.to_le_bytes());
    o[8..12].copy_from_slice(&residue.to_le_bytes());
    o[12] = status;
    o
}

/// SCSI sense triple (key / ASC / ASCQ).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sense {
    pub key: u8,
    pub asc: u8,
    pub ascq: u8,
}

impl Sense {
    pub const NO_SENSE: Sense = Sense::new(0x00, 0x00, 0x00);
    pub const MEDIUM_ABSENT: Sense = Sense::new(0x02, 0x3A, 0x00);
    pub const BECOMING_READY: Sense = Sense::new(0x02, 0x04, 0x01);
    pub const MEDIUM_CHANGED: Sense = Sense::new(0x06, 0x28, 0x00);
    pub const WRITE_PROTECTED: Sense = Sense::new(0x07, 0x27, 0x00);
    pub const INVALID_OPCODE: Sense = Sense::new(0x05, 0x20, 0x00);
    pub const LBA_OUT_OF_RANGE: Sense = Sense::new(0x05, 0x21, 0x00);
    pub const INVALID_FIELD: Sense = Sense::new(0x05, 0x24, 0x00);
    /// MODE SENSE with PC = saved values (SPC-4 §6.11: 05/39/00).
    pub const SAVING_NOT_SUPPORTED: Sense = Sense::new(0x05, 0x39, 0x00);
    /// A READ whose data could not be produced while the medium is still
    /// there (an EFS2 read error, a file that changed under the session):
    /// MEDIUM ERROR, UNRECOVERED READ ERROR (2026-11-22) — not MEDIUM NOT
    /// PRESENT, which tells the host the drive went away.
    pub const UNRECOVERED_READ: Sense = Sense::new(0x03, 0x11, 0x00);

    const fn new(key: u8, asc: u8, ascq: u8) -> Sense {
        Sense { key, asc, ascq }
    }
}

/// What the logical unit currently holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medium {
    Absent,
    Preparing,
    Ready { sectors: u64, serial: u32 },
}

/// The transport's instruction for one command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Send these bytes (already cut to the CDB allocation length and the
    /// CBW `data_len`; the transport pads/stalls per BOT §6.7).
    DataIn(Vec<u8>),
    /// Read `count` sectors from `lba` and send them (range already checked).
    Read {
        lba: u64,
        count: u32,
    },
    NoData,
    Fail(Sense),
    /// START STOP UNIT with LoEj=1, Start=0: the host ejected the medium.
    Eject,
}

/// Single-LUN read-only SCSI target.
pub struct Target {
    medium: Medium,
    attention: bool,
    sense: Sense,
}

impl Default for Target {
    fn default() -> Self {
        Self::new()
    }
}

fn be16(b: &[u8]) -> u32 {
    u32::from(u16::from_be_bytes([b[0], b[1]]))
}
fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}
fn be64(b: &[u8]) -> u64 {
    let mut a = [0u8; 8];
    a.copy_from_slice(&b[..8]);
    u64::from_be_bytes(a)
}

/// CDB length the opcode's group code implies (SPC-4 §4.2.5.1); `None` for
/// the reserved / vendor groups 3, 6 and 7, which this target rejects as
/// unknown opcodes anyway.
fn cdb_len(op: u8) -> Option<u8> {
    match op >> 5 {
        0 => Some(6),
        1 | 2 => Some(10),
        4 => Some(16),
        5 => Some(12),
        _ => None,
    }
}

/// Caching mode page (SBC-3 §6.5.5), 20 bytes: WCE = 0 (nothing is ever
/// written, so there is no write cache to flush) and RCD = 0.
const CACHING_PAGE: [u8; 20] = {
    let mut p = [0u8; 20];
    p[0] = 0x08;
    p[1] = 0x12;
    p
};

/// Cut a response to the CDB allocation length and the CBW `data_len`.
fn fit(mut v: Vec<u8>, alloc_len: u32, data_len: u32) -> Action {
    let cap = alloc_len.min(data_len) as usize;
    v.truncate(cap);
    Action::DataIn(v)
}

impl Target {
    #[must_use]
    pub fn new() -> Self {
        Target {
            medium: Medium::Absent,
            attention: false,
            sense: Sense::NO_SENSE,
        }
    }

    /// Change the medium.  A change into `Ready` that differs from the
    /// previous medium (different serial, or coming from not-ready) arms
    /// MEDIUM CHANGED for the next medium-access command.
    pub fn set_medium(&mut self, m: Medium) {
        match m {
            Medium::Ready { .. } => {
                if self.medium != m {
                    self.attention = true;
                }
            }
            _ => self.attention = false,
        }
        self.medium = m;
    }

    #[must_use]
    pub fn last_sense(&self) -> Sense {
        self.sense
    }

    /// The sense the next REQUEST SENSE reports, for a failure the
    /// transport finds after `command` returned (2026-11-21, Task 6: a READ
    /// whose data source went away mid-transfer is MEDIUM NOT PRESENT).
    pub fn set_sense(&mut self, s: Sense) {
        self.sense = s;
    }

    fn fail(&mut self, s: Sense) -> Action {
        self.sense = s;
        Action::Fail(s)
    }

    /// Medium gate for commands that touch the medium: not-ready states
    /// first, then the one-shot unit attention.  Returns the sectors.
    fn gate(&mut self) -> Result<u64, Sense> {
        match self.medium {
            Medium::Absent => Err(Sense::MEDIUM_ABSENT),
            Medium::Preparing => Err(Sense::BECOMING_READY),
            Medium::Ready { sectors, .. } => {
                if self.attention {
                    self.attention = false;
                    Err(Sense::MEDIUM_CHANGED)
                } else {
                    Ok(sectors)
                }
            }
        }
    }

    #[must_use]
    pub fn command(&mut self, c: &Cbw) -> Action {
        let cb = &c.cb;
        let op = cb[0];
        // Any new command other than REQUEST SENSE replaces the old sense.
        if op != 0x03 {
            self.sense = Sense::NO_SENSE;
        }
        // WRITE 6/10/12/16, WRITE AND VERIFY 10/12/16, FORMAT UNIT, WRITE
        // BUFFER, WRITE SAME 10/16, UNMAP, COMPARE AND WRITE, WRITE LONG,
        // WRITE(32), REASSIGN BLOCKS, MODE SELECT 6/10: DATA PROTECT whatever
        // the medium and whatever the CBW's CB length — a write is refused
        // before anything else is checked.
        if matches!(
            op,
            0x0A | 0x2A
                | 0xAA
                | 0x8A
                | 0x2E
                | 0x8E
                | 0xAE
                | 0x04
                | 0x3B
                | 0x41
                | 0x93
                | 0x42
                | 0x89
                | 0x3F
                | 0x7F
                | 0x07
                | 0x15
                | 0x55
        ) {
            return self.fail(Sense::WRITE_PROTECTED);
        }
        // A CBW whose CB length is shorter than the opcode's CDB cannot carry
        // the fields this target would read (2026-11-22; longer is fine —
        // Windows pads every CDB to 12 or 16 bytes).
        if cdb_len(op).is_some_and(|n| c.cb_len < n) {
            return self.fail(Sense::INVALID_FIELD);
        }
        match op {
            0x12 => self.inquiry(c),
            0x03 => self.request_sense(c),
            0x00 | 0x35 | 0x91 => match self.gate() {
                Ok(_) => Action::NoData,
                Err(s) => self.fail(s),
            },
            0x1E => Action::NoData,
            0x1B => {
                let start = cb[4] & 1 != 0;
                let loej = cb[4] & 2 != 0;
                if loej && !start {
                    Action::Eject
                } else {
                    Action::NoData
                }
            }
            0x1A => {
                // MODE SENSE(6): 4-byte header, no block descriptor, DEVICE
                // SPECIFIC PARAMETER bit 7 = WP, then the pages asked for.
                let page = match self.mode_page(cb[2]) {
                    Ok(p) => p,
                    Err(s) => return self.fail(s),
                };
                let mut v = vec![3 + page.len() as u8, 0, 0x80, 0];
                v.extend_from_slice(page);
                fit(v, u32::from(cb[4]), c.data_len)
            }
            0x5A => {
                // MODE SENSE(10): 8-byte header, WP in byte 3.
                let page = match self.mode_page(cb[2]) {
                    Ok(p) => p,
                    Err(s) => return self.fail(s),
                };
                let mut v = vec![0, 6 + page.len() as u8, 0, 0x80, 0, 0, 0, 0];
                v.extend_from_slice(page);
                fit(v, be16(&cb[7..9]), c.data_len)
            }
            0x25 => match self.gate() {
                Ok(sectors) => {
                    let last = u32::try_from(sectors.saturating_sub(1)).unwrap_or(u32::MAX);
                    let mut v = Vec::with_capacity(8);
                    v.extend_from_slice(&last.to_be_bytes());
                    v.extend_from_slice(&BLOCK_SIZE.to_be_bytes());
                    fit(v, 8, c.data_len)
                }
                Err(s) => self.fail(s),
            },
            0x9E => {
                if cb[1] & 0x1F != 0x10 {
                    return self.fail(Sense::INVALID_FIELD);
                }
                match self.gate() {
                    Ok(sectors) => {
                        let mut v = vec![0u8; 32];
                        v[0..8].copy_from_slice(&sectors.saturating_sub(1).to_be_bytes());
                        v[8..12].copy_from_slice(&BLOCK_SIZE.to_be_bytes());
                        fit(v, be32(&cb[10..14]), c.data_len)
                    }
                    Err(s) => self.fail(s),
                }
            }
            0x23 => self.read_format_capacities(c),
            0x08 => {
                // READ(6): 21-bit LBA; a transfer length of 0 means 256
                // blocks (SBC-3 §5.13).  Older Windows and some UEFI
                // firmware still issue it on small media.
                let lba = (u64::from(cb[1] & 0x1F) << 16) | u64::from(be16(&cb[2..4]));
                let count = if cb[4] == 0 { 256 } else { u32::from(cb[4]) };
                self.read(lba, count)
            }
            0xA8 => {
                let lba = u64::from(be32(&cb[2..6]));
                let count = be32(&cb[6..10]);
                self.read(lba, count)
            }
            0x28 => {
                let lba = u64::from(be32(&cb[2..6]));
                let count = be16(&cb[7..9]);
                self.read(lba, count)
            }
            0x88 => {
                let lba = be64(&cb[2..10]);
                let count = be32(&cb[10..14]);
                self.read(lba, count)
            }
            _ => self.fail(Sense::INVALID_OPCODE),
        }
    }

    fn read(&mut self, lba: u64, count: u32) -> Action {
        let sectors = match self.gate() {
            Ok(s) => s,
            Err(s) => return self.fail(s),
        };
        // checked_add: a hostile LBA near u64::MAX must not wrap into range.
        match lba.checked_add(u64::from(count)) {
            Some(end) if end <= sectors => {}
            _ => return self.fail(Sense::LBA_OUT_OF_RANGE),
        }
        if count == 0 {
            // SBC-3: a zero-length transfer still names an LBA, and one at
            // or past the capacity is out of range.
            if lba >= sectors {
                return self.fail(Sense::LBA_OUT_OF_RANGE);
            }
            return Action::NoData;
        }
        Action::Read { lba, count }
    }

    /// The mode page bytes for MODE SENSE byte 2 (PC in bits 7-6, page code
    /// in 5-0).  Page 0 (vendor specific, no page format) is the header
    /// alone; 0x08 and 0x3F (all pages) carry the caching page, which Linux
    /// `sd` asks for to learn the write-cache setting.  The values are the
    /// same for current, changeable (nothing is) and default.
    fn mode_page(&self, b2: u8) -> Result<&'static [u8], Sense> {
        if b2 >> 6 == 3 {
            return Err(Sense::SAVING_NOT_SUPPORTED);
        }
        match b2 & 0x3F {
            0x00 => Ok(&[]),
            0x08 | 0x3F => Ok(&CACHING_PAGE),
            _ => Err(Sense::INVALID_FIELD),
        }
    }

    fn inquiry(&mut self, c: &Cbw) -> Action {
        let cb = &c.cb;
        // EVPD / CmdDt pages are not implemented.
        if cb[1] & 0x03 != 0 || cb[2] != 0 {
            return self.fail(Sense::INVALID_FIELD);
        }
        let mut v = vec![0u8; 36];
        v[0] = 0x00; // direct-access block device, connected
        v[1] = 0x80; // RMB: removable
        v[2] = 0x06; // SPC-4
        v[3] = 0x02; // response data format 2
        v[4] = 31; // additional length (36 - 5)
        v[8..16].copy_from_slice(b"NexusAI ");
        v[16..32].copy_from_slice(b"Recordings      ");
        v[32..36].copy_from_slice(b"0001");
        fit(v, be16(&cb[3..5]), c.data_len)
    }

    fn request_sense(&mut self, c: &Cbw) -> Action {
        // A pending unit attention is reported (and cleared) here as well.
        // With no error pending, a not-ready unit still says why, on every
        // call (SPC-4 §5.12, 2026-11-22: hosts poll REQUEST SENSE alone and
        // must keep seeing MEDIUM NOT PRESENT / BECOMING READY).
        let s = if self.attention && matches!(self.medium, Medium::Ready { .. }) {
            self.attention = false;
            Sense::MEDIUM_CHANGED
        } else if self.sense != Sense::NO_SENSE {
            self.sense
        } else {
            match self.medium {
                Medium::Absent => Sense::MEDIUM_ABSENT,
                Medium::Preparing => Sense::BECOMING_READY,
                Medium::Ready { .. } => Sense::NO_SENSE,
            }
        };
        self.sense = Sense::NO_SENSE;
        let v = if c.cb[1] & 0x01 != 0 {
            // DESC = 1: descriptor format, no descriptors (SPC-4 §4.5.2).
            vec![0x72, s.key, s.asc, s.ascq, 0, 0, 0, 0]
        } else {
            let mut v = vec![0u8; 18];
            v[0] = 0x70; // current error, fixed format
            v[2] = s.key;
            v[7] = 10; // additional sense length
            v[12] = s.asc;
            v[13] = s.ascq;
            v
        };
        fit(v, u32::from(c.cb[4]), c.data_len)
    }

    /// READ FORMAT CAPACITIES (UFI 0x23): capacity list header + one
    /// descriptor.  Windows issues it before READ CAPACITY.
    fn read_format_capacities(&mut self, c: &Cbw) -> Action {
        let (blocks, kind) = match self.medium {
            Medium::Ready { sectors, .. } => (u32::try_from(sectors).unwrap_or(u32::MAX), 0x02),
            // 3 = no cartridge in drive
            _ => (0, 0x03),
        };
        let mut v = vec![0u8; 12];
        v[3] = 8; // capacity list length
        v[4..8].copy_from_slice(&blocks.to_be_bytes());
        v[8] = kind;
        v[9..12].copy_from_slice(&BLOCK_SIZE.to_be_bytes()[1..4]);
        fit(v, be16(&c.cb[7..9]), c.data_len)
    }
}

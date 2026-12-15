//! USB Mass Storage Bulk-Only Transport over bulk endpoints: the glue
//! between bulk packets, the read-only SCSI target (`msc_scsi`) and the
//! export service (`usb_export`) — 2026-11-21, USB read-only drive plan
//! Task 6 (spec docs/superpowers/specs/2026-11-21-usb-readonly-drive-design.md).
//! Feature `usb-mtp`.  Same shape as `usb_mtp_transport`, which it sits
//! beside: the DWC3 gadget calls whichever one `usb_export::transport()`
//! named when it started.
//!
//! The DWC3 gadget and the in-kernel loopback (`usb share selftest msc`,
//! QEMU) drive the PC side through exactly these calls, so the loopback
//! proves the same byte stream a PC receives:
//! * `on_bulk_out` — one bulk-OUT packet; it must be a 31-byte CBW (BOT 1.0
//!   §5.1; this target never accepts host data, see below).  The medium is
//!   re-read from `usb_export::msc_medium` for every CBW except REQUEST
//!   SENSE and INQUIRY, so a session that
//!   started, ended or was re-presented reaches the host as a sense change
//!   at the next command;
//! * `next_in` — the next bulk-IN chunk: the data phase (`DataIn` bytes or
//!   `Read` sectors), then the 13-byte CSW, each one bulk transfer (`end` =
//!   last chunk of it).  The gadget never appends a ZLP for this function:
//!   a BOT host expects exactly `dCBWDataTransferLength` bytes or a STALL,
//!   and a stray ZLP would be read as the CSW;
//! * `stalls` / `stall_requested` / `clear_stall_ep` / `mass_storage_reset`
//!   — BOT §6.6 / §6.7 halts and §5.3.4 reset recovery.
//!
//! READ data is produced one `next_in` call at a time (`buf.len() / 512`
//! sectors per call through `usb_export::msc_read`, which writes each
//! file's `object_read` row before its first byte), so a multi-GB copy never
//! blocks the cooperative main loop and never sits in RAM whole.
//!
//! BOT §6.7 thirteen cases, as implemented (Hx = host expects, Dx = device
//! intends; n none, i in, o out):
//! * Hn=Dn (1): CSW.  Hi>Dn (4) / Hi>Di (5): the data the device has, then
//!   STALL bulk-in, then the CSW with residue = shortfall (status as the
//!   command ended).  Hi=Di (6): data, CSW.
//! * Hn<Di (2) / Hn<Do (3): no data phase, CSW phase error.
//! * Hi<Di (7): READ only — `Target::command` cuts every other reply to the
//!   CBW length (SCSI allows a reply shorter than the allocation length), so
//!   only a READ can still disagree here: no data, STALL bulk-in, phase
//!   error.
//! * Ho>Dn (9) / Ho<>Di (10): STALL bulk-out (the data is never taken),
//!   status passed / phase error.  Every write-class command fails with DATA
//!   PROTECT in `msc_scsi`, so Ho=Do (12) never happens; Ho<>Do (11/13) is
//!   treated like 9 with status failed.
//! * an invalid CBW (§6.6.1): STALL both, and the stall survives
//!   ClearFeature until a Bulk-Only Mass Storage Reset (`mass_storage_reset`).
//! * `msc_read` failing: STALL bulk-in, CSW status failed, nothing more of
//!   that READ is served (Review Focus 4).  The sense says why: the session
//!   ended or the medium was re-presented (`NoSession`) is MEDIUM NOT
//!   PRESENT and the medium goes absent; any other failure (an EFS2 read
//!   error, a file that changed under the session) is MEDIUM ERROR /
//!   UNRECOVERED READ ERROR with the medium left in place (2026-11-22), so
//!   the host retries or reports one bad file instead of a vanished drive.
//!
//! Core 0 only.  Lock order: this module's lock, then `usb_export`'s
//! (`msc_medium` / `msc_read` / `msc_eject`, one lock per call).
//! `usb_export` never calls back here, and nothing here pumps USB or the
//! service loop.

use alloc::vec::Vec;

use spin::Mutex;

use crate::kernel::msc_scsi::{self, Action, Cbw, Sense, Target, BLOCK_SIZE, CSW_LEN};
use crate::kernel::usb_export;

const SECTOR: usize = BLOCK_SIZE as usize;

enum Phase {
    /// Waiting for a CBW.
    Idle,
    /// Bytes of a non-READ reply; `short` = less than the host expects
    /// (STALL bulk-in after them, BOT §6.7 case 5).
    Data {
        bytes: Vec<u8>,
        pos: usize,
        short: bool,
        csw: [u8; CSW_LEN],
    },
    /// `count` sectors from `lba`, `sent` so far.
    Read {
        tag: u32,
        data_len: u32,
        lba: u64,
        count: u32,
        sent: u32,
        status: u8,
    },
    /// The data phase ended short: the next `next_in` asks for the bulk-in
    /// STALL (the IN endpoint is idle by then), the CSW waits for the
    /// host's ClearFeature.
    StallThenCsw([u8; CSW_LEN]),
    Csw {
        bytes: [u8; CSW_LEN],
        pos: usize,
    },
}

struct Tx {
    target: Target,
    phase: Phase,
    stall_out: bool,
    stall_in: bool,
    /// An invalid CBW stalled both endpoints until reset recovery (§6.6.1):
    /// ClearFeature alone does not lift it.
    needs_reset: bool,
}

static TX: Mutex<Option<Tx>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut Tx) -> R) -> R {
    let mut g = TX.lock();
    let tx = g.get_or_insert_with(|| Tx {
        target: Target::new(),
        phase: Phase::Idle,
        stall_out: false,
        stall_in: false,
        needs_reset: false,
    });
    f(tx)
}

/// Transfer length a CDB implies (READ only; see the module doc, case 7).
fn read_bytes(count: u32) -> u64 {
    u64::from(count) * u64::from(BLOCK_SIZE)
}

/// Queue the CSW of a command whose data phase (if any) is over or never
/// happened, stalling `in` / `out` first where BOT §6.7 says so.
fn finish(tx: &mut Tx, tag: u32, residue: u32, status: u8, stall_in: bool, stall_out: bool) {
    tx.stall_in |= stall_in;
    tx.stall_out |= stall_out;
    tx.phase = Phase::Csw {
        bytes: msc_scsi::csw(tag, residue, status),
        pos: 0,
    };
}

/// One bulk-OUT packet from the host on a link with max packet size `mps`
/// (unused: a CBW is one short packet at every speed).
pub fn on_bulk_out(pkt: &[u8], _mps: usize) {
    with(|tx| {
        if tx.needs_reset {
            // §6.6.1: nothing is accepted until reset recovery.
            return;
        }
        let Some(cbw) = msc_scsi::parse_cbw(pkt) else {
            // §6.6.1 invalid CBW: stall both until a Bulk-Only reset.
            tx.stall_in = true;
            tx.stall_out = true;
            tx.needs_reset = true;
            tx.phase = Phase::Idle;
            return;
        };
        // BOT is one command at a time: a new CBW means the host abandoned
        // whatever was still queued.
        tx.phase = Phase::Idle;
        // REQUEST SENSE reports on the PREVIOUS command and INQUIRY never
        // touches the medium (SPC-4 §5.14): re-reading the medium for them
        // would let a REQUEST SENSE right after a failed TEST UNIT READY
        // consume the one-command "absent" of a re-presentation and report
        // MEDIUM CHANGED instead (fix round 1, found by the QEMU refresh
        // group) — the host must see MEDIUM NOT PRESENT.
        if !matches!(cbw.cb[0], 0x03 | 0x12) {
            tx.target.set_medium(usb_export::msc_medium());
        }
        let action = tx.target.command(&cbw);
        command(tx, &cbw, action);
    });
}

fn command(tx: &mut Tx, c: &Cbw, action: Action) {
    let (tag, len) = (c.tag, c.data_len);
    let out = !c.dir_in && len > 0;
    match action {
        Action::DataIn(bytes) => {
            if bytes.is_empty() {
                // Nothing left after the allocation / CBW cut (an
                // allocation length of 0 transfers nothing, SPC-4 §4.2.5.6):
                // a no-data command, cases 1 / 4 / 9.
                finish(tx, tag, len, msc_scsi::CSW_PASS, c.dir_in && len > 0, out);
            } else if out {
                // Case 10 (Ho<>Di).
                finish(tx, tag, len, msc_scsi::CSW_PHASE_ERROR, false, true);
            } else {
                let residue = len - bytes.len() as u32;
                tx.phase = Phase::Data {
                    short: residue > 0,
                    csw: msc_scsi::csw(tag, residue, msc_scsi::CSW_PASS),
                    bytes,
                    pos: 0,
                };
            }
        }
        Action::Read { lba, count } => {
            let want = read_bytes(count);
            if len == 0 {
                finish(tx, tag, 0, msc_scsi::CSW_PHASE_ERROR, false, false);
            } else if out {
                finish(tx, tag, len, msc_scsi::CSW_PHASE_ERROR, false, true);
            } else if u64::from(len) < want {
                // Case 7 (Hi<Di): review note (a) on `Target::command`.
                finish(tx, tag, len, msc_scsi::CSW_PHASE_ERROR, true, false);
            } else {
                tx.phase = Phase::Read {
                    tag,
                    data_len: len,
                    lba,
                    count,
                    sent: 0,
                    status: msc_scsi::CSW_PASS,
                };
            }
        }
        Action::NoData | Action::Eject => {
            if matches!(action, Action::Eject) {
                usb_export::msc_eject();
            }
            // Cases 1 / 4 / 9.
            finish(tx, tag, len, msc_scsi::CSW_PASS, c.dir_in && len > 0, out);
        }
        Action::Fail(_) => {
            finish(tx, tag, len, msc_scsi::CSW_FAIL, c.dir_in && len > 0, out);
        }
    }
}

/// The next bulk-IN chunk into `buf`; `Some((len, end_of_transfer))`, or
/// `None` when nothing is queued or bulk-in is stalled.  `buf.len()` must be
/// a multiple of 512 (the HS max packet size and the sector size): every
/// chunk that is not the last of its transfer fills `buf` completely.
pub fn next_in(buf: &mut [u8]) -> Option<(usize, bool)> {
    with(|tx| {
        if tx.stall_in {
            return None;
        }
        match &mut tx.phase {
            Phase::Idle => None,
            Phase::Data {
                bytes,
                pos,
                short,
                csw,
            } => {
                let n = buf.len().min(bytes.len() - *pos);
                buf[..n].copy_from_slice(&bytes[*pos..*pos + n]);
                *pos += n;
                if *pos == bytes.len() {
                    let csw = *csw;
                    tx.phase = if *short {
                        Phase::StallThenCsw(csw)
                    } else {
                        Phase::Csw { bytes: csw, pos: 0 }
                    };
                    return Some((n, true));
                }
                Some((n, false))
            }
            Phase::Read {
                tag,
                data_len,
                lba,
                count,
                sent,
                status,
            } => {
                let (tag, data_len, lba, count, status) = (*tag, *data_len, *lba, *count, *status);
                let done = *sent;
                let k = (buf.len() / SECTOR).min((count - done) as usize);
                if k == 0 {
                    // `buf` shorter than one sector: a caller bug, never a
                    // short packet mid-transfer.
                    return None;
                }
                let n = k * SECTOR;
                if let Err(e) = usb_export::msc_read(lba + u64::from(done), k as u32, &mut buf[..n])
                {
                    // Review Focus 4: nothing more is served; the sense
                    // after the failed CSW says whether the drive is gone.
                    let residue = data_len - done * BLOCK_SIZE;
                    if matches!(e, usb_export::ExportError::NoSession) {
                        tx.target.set_medium(msc_scsi::Medium::Absent);
                        tx.target.set_sense(Sense::MEDIUM_ABSENT);
                    } else {
                        tx.target.set_sense(Sense::UNRECOVERED_READ);
                    }
                    finish(tx, tag, residue, msc_scsi::CSW_FAIL, true, false);
                    return None;
                }
                let done = done + k as u32;
                *sent = done;
                if done < count {
                    return Some((n, false));
                }
                // `data_len >= count * 512` was checked at the CBW.
                let residue = data_len - count * BLOCK_SIZE;
                let csw = msc_scsi::csw(tag, residue, status);
                // Case 5 (Hi>Di): the CDB asked for less than the CBW
                // said; stall after the data.
                tx.phase = if residue > 0 {
                    Phase::StallThenCsw(csw)
                } else {
                    Phase::Csw { bytes: csw, pos: 0 }
                };
                Some((n, true))
            }
            Phase::StallThenCsw(csw) => {
                let csw = *csw;
                tx.stall_in = true;
                tx.phase = Phase::Csw { bytes: csw, pos: 0 };
                None
            }
            Phase::Csw { bytes, pos } => {
                let n = buf.len().min(CSW_LEN - *pos);
                buf[..n].copy_from_slice(&bytes[*pos..*pos + n]);
                *pos += n;
                if *pos == CSW_LEN {
                    tx.phase = Phase::Idle;
                    return Some((n, true));
                }
                Some((n, false))
            }
        }
    })
}

/// A new link: fresh SCSI target (medium absent until the next CBW reads
/// it, so a re-plug always ends in a unit attention), nothing queued, no
/// stall.  Called on plug / unplug / USB reset.
pub fn reset() {
    with(|tx| {
        tx.target = Target::new();
        tx.phase = Phase::Idle;
        tx.stall_in = false;
        tx.stall_out = false;
        tx.needs_reset = false;
    });
}

/// Class request 0xFF, Bulk-Only Mass Storage Reset (BOT §3.1, §5.3.4): the
/// device is ready for the next CBW, but the endpoint halts stay until the
/// host clears them with ClearFeature (the second and third steps of reset
/// recovery).  The SCSI target (sense, unit attention) survives: this is a
/// transport reset, not a medium change.
pub fn mass_storage_reset() {
    with(|tx| {
        tx.phase = Phase::Idle;
        tx.needs_reset = false;
    });
}

/// (bulk-out, bulk-in) halts the gadget must apply.
pub fn stalls() -> (bool, bool) {
    with(|tx| (tx.stall_out, tx.stall_in))
}

/// True while either bulk endpoint must be halted.
pub fn stall_requested() -> bool {
    with(|tx| tx.stall_out || tx.stall_in)
}

/// The gadget could not queue a bulk-IN chunk it already took from
/// `next_in` (same contract as `usb_mtp_transport::request_stall`): the
/// transfer can no longer complete — halt both bulk endpoints until a
/// Bulk-Only reset, as for an invalid CBW (§6.6.1).  No CSW is queued: the
/// host's transfer times out on the halt and its reset recovery (§5.3.4)
/// abandons the command.
pub fn request_stall() {
    with(|tx| {
        tx.stall_in = true;
        tx.stall_out = true;
        tx.needs_reset = true;
        tx.phase = Phase::Idle;
    });
}

/// CLEAR_FEATURE(ENDPOINT_HALT) on bulk-in (`ep_in`) or bulk-out.  Ignored
/// while an invalid CBW still wants reset recovery (§6.6.1): the gadget
/// then sees the stall still requested and halts the endpoint again.
pub fn clear_stall_ep(ep_in: bool) {
    with(|tx| {
        if tx.needs_reset {
            return;
        }
        if ep_in {
            tx.stall_in = false;
        } else {
            tx.stall_out = false;
        }
    });
}

/// Both halts cleared (`usb_mtp_transport::clear_stall` shape).
pub fn clear_stall() {
    clear_stall_ep(true);
    clear_stall_ep(false);
}

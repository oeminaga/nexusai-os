//! MTP over USB bulk: the transport between bulk packets and the plan-2
//! responder (2026-11-16, USB MTP plan 3 Task 4 — plan
//! docs/superpowers/plans/2026-11-16-usb-mtp-board-transport.md).  Feature
//! `usb-mtp`.
//!
//! The DWC3 gadget (Task 5) and the in-kernel loopback (`usb share
//! selftest`, QEMU) drive the PC side through exactly these calls, so the
//! loopback proves the same byte stream a PC receives:
//! * `on_bulk_out` — one bulk-OUT packet; `mtp_bulk::OutAssembler` turns
//!   packets into containers (oversized data-out phases are discarded
//!   without buffering), `Responder::handle` answers, the reply is queued;
//! * `next_in` — the next bulk-IN chunk: the data container (header, then
//!   `Bytes` or `usb_export::read_next` object chunks), then the response
//!   container, each one bulk transfer (`end` = last chunk of it; the
//!   gadget appends a ZLP when `mtp_bulk::needs_zlp`);
//! * `next_event` — an interrupt-IN event container (StoreAdded/Removed,
//!   type 4, tid 0, param `STORAGE_ID`);
//! * `cancel` / `device_reset` / `device_status` — the MTP class requests
//!   on EP0 (0x64 / 0x66 / 0x67, PIMA 15740 Annex D / MTP 1.1 Appendix D).
//!
//! Object data is read one chunk per `next_in` through the resumable cursor
//! (plan ruling: a multi-GB copy never blocks the cooperative main loop);
//! the `object_read` audit row is written by `usb_export::open_object`
//! BEFORE the data header is queued (plan 2 "audit before first byte").  A
//! cursor error after the header went out cannot be reported in-band (the
//! length is already declared), so both bulk endpoints are stalled
//! (`stall_requested`) and `device_status` reports General_Error until the
//! host clears the halt — the PTP recovery path.
//!
//! Core 0 only.  Lock order: this module's lock, then `usb_export`'s (the
//! responder's `View` and the cursor lock per call).  `usb_export` never
//! calls back here, and nothing here pumps USB or the service loop.

use alloc::string::String;
use alloc::vec::Vec;

use spin::Mutex;

use crate::kernel::mtp_bulk::{self, OutAssembler};
use crate::kernel::mtp_proto::{self, DataPhase, Responder};
use crate::kernel::usb_export::{self, ObjectCursor, View};

/// The serial the responder reports in DeviceInfo until the gadget passes
/// the identity serial (Task 5).
const SERIAL_UNSET: &str = "0000000000000000";

enum Body {
    Bytes { data: Vec<u8>, pos: usize },
    Object(ObjectCursor),
}

/// One queued reply: an optional data container, then the response.
struct Pending {
    data: Option<(/*header*/ [u8; 12], /*header pos*/ usize, Body)>,
    response: Vec<u8>,
    resp_pos: usize,
}

struct Tx {
    responder: Responder,
    serial: String,
    out: OutAssembler,
    pending: Option<Pending>,
    stall: bool,
}

static TX: Mutex<Option<Tx>> = Mutex::new(None);

fn fresh_responder(serial: &str) -> Responder {
    Responder::new("NexusAI Recordings", env!("CARGO_PKG_VERSION"), serial)
}

fn with<R>(f: impl FnOnce(&mut Tx) -> R) -> R {
    let mut g = TX.lock();
    let tx = g.get_or_insert_with(|| Tx {
        responder: fresh_responder(SERIAL_UNSET),
        serial: String::from(SERIAL_UNSET),
        out: OutAssembler::new(),
        pending: None,
        stall: false,
    });
    f(tx)
}

/// One bulk-OUT packet from the host on a link with max packet size `mps`.
pub fn on_bulk_out(pkt: &[u8], mps: usize) {
    with(|tx| {
        let Ok(Some(mtp_bulk::Out::Container(c))) = tx.out.push(pkt, mps) else {
            // Incomplete, a discarded data-out phase, or a malformed
            // container (the assembler already reset; the host times out
            // and resets — nothing is answered twice).
            return;
        };
        // The data container echoes the command's code and tid.
        let (code, tid) = if c.len() >= 12 {
            (
                u16::from_le_bytes([c[6], c[7]]),
                u32::from_le_bytes([c[8], c[9], c[10], c[11]]),
            )
        } else {
            (0, 0)
        };
        let reply = tx.responder.handle(&c, &mut View);
        let data = match reply.data {
            DataPhase::None => None,
            DataPhase::Bytes(b) => Some((
                mtp_proto::data_header(code, tid, b.len() as u64),
                0,
                Body::Bytes { data: b, pos: 0 },
            )),
            DataPhase::Object {
                handle,
                offset,
                len,
            } => match usb_export::open_object(handle, offset, len) {
                Ok(cur) => Some((mtp_proto::data_header(code, tid, len), 0, Body::Object(cur))),
                // Nothing served yet: answer in-band instead of the data.
                Err(_) => {
                    tx.pending = Some(Pending {
                        data: None,
                        response: mtp_proto::encode_response(mtp_proto::RC_GENERAL_ERROR, tid, &[]),
                        resp_pos: 0,
                    });
                    return;
                }
            },
        };
        if data.is_none() && reply.response.is_empty() {
            // A swallowed data-out phase: no reply of its own.
            return;
        }
        // MTP is strictly one transaction at a time: a new command means
        // the host abandoned whatever was still queued.
        tx.pending = Some(Pending {
            data,
            response: reply.response,
            resp_pos: 0,
        });
    });
}

fn copy_from(src: &[u8], pos: &mut usize, dst: &mut [u8]) -> usize {
    let n = dst.len().min(src.len() - *pos);
    dst[..n].copy_from_slice(&src[*pos..*pos + n]);
    *pos += n;
    n
}

/// The next bulk-IN chunk into `buf`; `Some((len, end_of_transfer))`, or
/// `None` when nothing is queued (or the endpoints are stalled).  `buf.len()`
/// must be a multiple of the max packet size: every chunk that is not the
/// last of its transfer fills `buf` completely, so the host never sees a
/// short packet mid-container.  A data container is one transfer, the
/// response container the next.
pub fn next_in(buf: &mut [u8]) -> Option<(usize, bool)> {
    with(|tx| {
        if tx.stall {
            return None;
        }
        let p = tx.pending.as_mut()?;
        if let Some((hdr, hpos, body)) = p.data.as_mut() {
            let mut n = copy_from(hdr, hpos, buf);
            let body_done = match body {
                Body::Bytes { data, pos } => {
                    n += copy_from(data, pos, &mut buf[n..]);
                    *pos == data.len()
                }
                Body::Object(cur) => {
                    while n < buf.len() && cur.remaining() > 0 {
                        match usb_export::read_next(cur, &mut buf[n..]) {
                            Ok(m) if m > 0 => n += m,
                            // The length is already declared to the host:
                            // stall both bulk endpoints (PTP recovery).
                            _ => {
                                tx.stall = true;
                                tx.pending = None;
                                return None;
                            }
                        }
                    }
                    cur.remaining() == 0
                }
            };
            let end = *hpos == hdr.len() && body_done;
            if end {
                p.data = None;
                if p.response.is_empty() {
                    tx.pending = None;
                }
            }
            return Some((n, end));
        }
        let n = copy_from(&p.response, &mut p.resp_pos, buf);
        let end = p.resp_pos == p.response.len();
        if end {
            tx.pending = None;
        }
        Some((n, end))
    })
}

/// The next interrupt-IN event container, if one is queued.
pub fn next_event() -> Option<Vec<u8>> {
    usb_export::take_event().map(|code| mtp_proto::encode_event(code, &[mtp_proto::STORAGE_ID]))
}

/// A new link: fresh responder (session closed), no queued reply, no
/// partial container, no stall.  Called on plug / unplug / USB reset.
pub fn reset() {
    with(|tx| {
        tx.responder = fresh_responder(&tx.serial);
        tx.out = OutAssembler::new();
        tx.pending = None;
        tx.stall = false;
    });
}

/// The serial the responder reports (the gadget's identity serial).  Takes
/// effect on the next `reset`.
pub fn set_serial(serial: &str) {
    with(|tx| tx.serial = String::from(serial));
}

/// True while both bulk endpoints must be halted (a mid-object read error).
pub fn stall_requested() -> bool {
    with(|tx| tx.stall)
}

/// The gadget could not queue a bulk-IN chunk it already took from
/// `next_in` (final-review minor 3): the declared length can no longer be
/// met, so halt both bulk endpoints like a mid-object read error.
pub fn request_stall() {
    with(|tx| {
        tx.stall = true;
        tx.pending = None;
    });
}

/// The host cleared the halt (CLEAR_FEATURE(ENDPOINT_HALT)).
pub fn clear_stall() {
    with(|tx| tx.stall = false);
}

/// Class request 0x64 Cancel: drop the current data phase (and its
/// response) and any partial OUT container.
pub fn cancel() {
    with(|tx| {
        tx.pending = None;
        tx.out = OutAssembler::new();
    });
}

/// Class request 0x66 Device Reset: the responder's session closes.
pub fn device_reset() {
    reset();
}

/// Class request 0x67 Get Device Status: wLength 4, then the code —
/// General_Error while the endpoints are stalled, OK otherwise.
pub fn device_status() -> [u8; 4] {
    let code = if stall_requested() {
        mtp_proto::RC_GENERAL_ERROR
    } else {
        mtp_proto::RC_OK
    };
    let c = code.to_le_bytes();
    [4, 0, c[0], c[1]]
}

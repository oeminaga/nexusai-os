//! Read-only PTP/MTP responder (2026-11-16, USB MTP recording export — spec
//! docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md §3,
//! plan docs/superpowers/plans/2026-11-16-mtp-export-service.md Task 2).
//!
//! Pure leaf: byte containers in, byte containers out, plus "stream N bytes
//! of object H from offset O" (`DataPhase::Object`) for the transport.  It
//! never touches the filesystem; `ExportStore` (implemented by
//! `usb_export::View`) answers what is visible.  The same responder is
//! driven by the in-kernel loopback (`usb share selftest`, QEMU) and by the
//! DWC3 gadget (plan 3), so everything a PC can observe is pinned by the
//! host tests in `tests/mtp_proto_tests.rs` and the `mtp_container` fuzzer.
//!
//! Security rules this module owns (HIPAA §164.312(a)(1), minimum
//! necessary §164.502(b)):
//! * read-only — every write-class op (`WRITE_OPS`) and every unknown op is
//!   answered `Operation_Not_Supported` BEFORE the session check, so no
//!   ordering of commands reaches a write path;
//! * nothing before sign-in — while `ExportStore::visible()` is false the
//!   PC sees zero storages and every handle is invalid: no name, size or
//!   byte leaks;
//! * malformed input never panics (fuzzed); the PC's data phase for a
//!   refused `SendObject*` is swallowed rather than answered twice.
//!
//! Codes and dataset layouts: USB Still Image Capture Device Definition
//! (PIMA 15740 / PTP) and MTP 1.1 (USB-IF, 2011).

use alloc::string::String;
use alloc::vec::Vec;

pub const OP_GET_DEVICE_INFO: u16 = 0x1001;
pub const OP_OPEN_SESSION: u16 = 0x1002;
pub const OP_CLOSE_SESSION: u16 = 0x1003;
pub const OP_GET_STORAGE_IDS: u16 = 0x1004;
pub const OP_GET_STORAGE_INFO: u16 = 0x1005;
pub const OP_GET_NUM_OBJECTS: u16 = 0x1006;
pub const OP_GET_OBJECT_HANDLES: u16 = 0x1007;
pub const OP_GET_OBJECT_INFO: u16 = 0x1008;
pub const OP_GET_OBJECT: u16 = 0x1009;
pub const OP_DELETE_OBJECT: u16 = 0x100B;
pub const OP_SEND_OBJECT_INFO: u16 = 0x100C;
pub const OP_SEND_OBJECT: u16 = 0x100D;
pub const OP_FORMAT_STORE: u16 = 0x100F;
pub const OP_GET_DEVICE_PROP_DESC: u16 = 0x1014;
pub const OP_GET_DEVICE_PROP_VALUE: u16 = 0x1015;
pub const OP_SET_DEVICE_PROP_VALUE: u16 = 0x1016;
pub const OP_RESET_DEVICE_PROP_VALUE: u16 = 0x1017;
pub const OP_MOVE_OBJECT: u16 = 0x1019;
pub const OP_COPY_OBJECT: u16 = 0x101A;
pub const OP_GET_PARTIAL_OBJECT: u16 = 0x101B;
pub const OP_GET_OBJECT_PROPS_SUPPORTED: u16 = 0x9801;
pub const OP_GET_OBJECT_PROP_DESC: u16 = 0x9802;
pub const OP_GET_OBJECT_PROP_VALUE: u16 = 0x9803;
pub const OP_SET_OBJECT_PROP_VALUE: u16 = 0x9804;
pub const OP_GET_OBJECT_PROP_LIST: u16 = 0x9805;

pub const RC_OK: u16 = 0x2001;
pub const RC_GENERAL_ERROR: u16 = 0x2002;
pub const RC_SESSION_NOT_OPEN: u16 = 0x2003;
pub const RC_OPERATION_NOT_SUPPORTED: u16 = 0x2005;
pub const RC_INVALID_STORAGE_ID: u16 = 0x2008;
pub const RC_INVALID_OBJECT_HANDLE: u16 = 0x2009;
pub const RC_DEVICE_PROP_NOT_SUPPORTED: u16 = 0x200A;
pub const RC_INVALID_PARAMETER: u16 = 0x201D;
pub const RC_SESSION_ALREADY_OPEN: u16 = 0x201E;
pub const RC_INVALID_OBJECT_PROP_CODE: u16 = 0xA801;
pub const RC_SPEC_BY_GROUP_UNSUPPORTED: u16 = 0xA807;

pub const STORAGE_ID: u32 = 0x0001_0001;

/// Events on the interrupt-IN endpoint (MTP 1.1 Appendix G; usb-mtp plan 3
/// Task 4): the storage appears after sign-in by `StoreAdded` and goes with
/// the session by `StoreRemoved` (a re-enumeration would raise a USB reset,
/// which ends the session by rule).
pub const EV_STORE_ADDED: u16 = 0x4004;
pub const EV_STORE_REMOVED: u16 = 0x4005;
const ALL: u32 = 0xFFFF_FFFF;
const FORMAT_UNDEFINED: u16 = 0x3000;
const PROP_FRIENDLY_NAME: u16 = 0xD402;

/// Every write-class operation; all answer `Operation_Not_Supported`.
pub const WRITE_OPS: &[u16] = &[
    OP_DELETE_OBJECT,
    OP_SEND_OBJECT_INFO,
    OP_SEND_OBJECT,
    OP_FORMAT_STORE,
    OP_MOVE_OBJECT,
    OP_COPY_OBJECT,
    OP_SET_OBJECT_PROP_VALUE,
    OP_SET_DEVICE_PROP_VALUE,
    OP_RESET_DEVICE_PROP_VALUE,
];

/// The read operations we answer, advertised in DeviceInfo.
const SUPPORTED_OPS: &[u16] = &[
    OP_GET_DEVICE_INFO,
    OP_OPEN_SESSION,
    OP_CLOSE_SESSION,
    OP_GET_STORAGE_IDS,
    OP_GET_STORAGE_INFO,
    OP_GET_NUM_OBJECTS,
    OP_GET_OBJECT_HANDLES,
    OP_GET_OBJECT_INFO,
    OP_GET_OBJECT,
    OP_GET_PARTIAL_OBJECT,
    OP_GET_DEVICE_PROP_DESC,
    OP_GET_DEVICE_PROP_VALUE,
    OP_GET_OBJECT_PROPS_SUPPORTED,
    OP_GET_OBJECT_PROP_DESC,
    OP_GET_OBJECT_PROP_VALUE,
    OP_GET_OBJECT_PROP_LIST,
];

// MTP datatype codes.
const DT_U16: u16 = 0x0004;
const DT_U32: u16 = 0x0006;
const DT_U64: u16 = 0x0008;
const DT_U128: u16 = 0x000A;
const DT_STR: u16 = 0xFFFF;

/// The object properties Windows' MTP class driver queries to list files.
const OBJECT_PROPS: &[(u16, u16)] = &[
    (0xDC01, DT_U32),  // StorageID
    (0xDC02, DT_U16),  // ObjectFormat
    (0xDC03, DT_U16),  // ProtectionStatus
    (0xDC04, DT_U64),  // ObjectSize
    (0xDC07, DT_STR),  // ObjectFileName
    (0xDC09, DT_STR),  // DateModified
    (0xDC0B, DT_U32),  // ParentObject
    (0xDC41, DT_U128), // PersistentUniqueObjectIdentifier
    (0xDC44, DT_STR),  // Name
];

const KIND_COMMAND: u16 = 1;
const KIND_DATA: u16 = 2;
const KIND_RESPONSE: u16 = 3;
const KIND_EVENT: u16 = 4;
const HEADER: usize = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Container {
    pub kind: u16,
    pub code: u16,
    pub tid: u32,
    pub params: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    Short,
    BadLength,
    TooManyParams,
}

fn le16(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// Parse one container.  The length field must equal the buffer length; a
/// command carries 0..=5 u32 parameters.  Other kinds keep no parameters
/// (their payload is never interpreted: we accept no data phases).
pub fn parse(bytes: &[u8]) -> Result<Container, ParseError> {
    if bytes.len() < HEADER {
        return Err(ParseError::Short);
    }
    let len = le32(bytes, 0) as usize;
    if len != bytes.len() {
        return Err(ParseError::BadLength);
    }
    let kind = le16(bytes, 4);
    let mut c = Container {
        kind,
        code: le16(bytes, 6),
        tid: le32(bytes, 8),
        params: Vec::new(),
    };
    if kind == KIND_COMMAND {
        let rest = len - HEADER;
        if !rest.is_multiple_of(4) {
            return Err(ParseError::BadLength);
        }
        if rest / 4 > 5 {
            return Err(ParseError::TooManyParams);
        }
        c.params = (0..rest / 4).map(|i| le32(bytes, HEADER + 4 * i)).collect();
    }
    Ok(c)
}

pub fn encode_response(code: u16, tid: u32, params: &[u32]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER + 4 * params.len());
    v.extend_from_slice(&((HEADER + 4 * params.len()) as u32).to_le_bytes());
    v.extend_from_slice(&KIND_RESPONSE.to_le_bytes());
    v.extend_from_slice(&code.to_le_bytes());
    v.extend_from_slice(&tid.to_le_bytes());
    for p in params {
        v.extend_from_slice(&p.to_le_bytes());
    }
    v
}

/// An event container: type 4, transaction id 0 (events are not tied to a
/// transaction), `params` (StoreAdded/Removed carry the storage id).
pub fn encode_event(code: u16, params: &[u32]) -> Vec<u8> {
    let mut v = encode_response(code, 0, params);
    v[4..6].copy_from_slice(&KIND_EVENT.to_le_bytes());
    v
}

/// Header of a data container.  Objects past 4 GiB - 13 carry 0xFFFFFFFF
/// (MTP 1.1 §D.3: the host then reads until a short packet).
pub fn data_header(code: u16, tid: u32, payload_len: u64) -> [u8; 12] {
    let total = HEADER as u64 + payload_len;
    let len = if total > u64::from(u32::MAX) {
        u32::MAX
    } else {
        total as u32
    };
    let mut h = [0u8; 12];
    h[..4].copy_from_slice(&len.to_le_bytes());
    h[4..6].copy_from_slice(&KIND_DATA.to_le_bytes());
    h[6..8].copy_from_slice(&code.to_le_bytes());
    h[8..12].copy_from_slice(&tid.to_le_bytes());
    h
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObjectMeta {
    pub name: String,
    pub size: u64,
    pub modified_unix: u64,
}

/// What the PC may see.  `visible()` is false until an authenticated
/// export session exists (and goes false again when it ends).
pub trait ExportStore {
    fn visible(&mut self) -> bool;
    fn handles(&mut self) -> Vec<u32>;
    fn meta(&mut self, handle: u32) -> Option<ObjectMeta>;
}

pub enum DataPhase {
    None,
    Bytes(Vec<u8>),
    /// Stream `len` bytes of object `handle` from `offset`; the transport
    /// sends `data_header(code, tid, len)` first.
    Object {
        handle: u32,
        offset: u64,
        len: u64,
    },
}

pub struct Reply {
    pub data: DataPhase,
    /// Empty when the input needs no response (a swallowed data phase).
    pub response: Vec<u8>,
}

pub struct Responder {
    session: Option<u32>,
    friendly_name: String,
    version: String,
    serial: String,
}

/// Dataset writer: little-endian scalars and MTP strings / arrays.
struct W(Vec<u8>);

impl W {
    fn u8(&mut self, x: u8) -> &mut Self {
        self.0.push(x);
        self
    }
    fn u16(&mut self, x: u16) -> &mut Self {
        self.0.extend_from_slice(&x.to_le_bytes());
        self
    }
    fn u32(&mut self, x: u32) -> &mut Self {
        self.0.extend_from_slice(&x.to_le_bytes());
        self
    }
    fn u64(&mut self, x: u64) -> &mut Self {
        self.0.extend_from_slice(&x.to_le_bytes());
        self
    }
    /// u8 char count including the NUL, UTF-16LE; empty string = one 0 byte.
    /// Capped at 254 code units (the count is one byte).
    fn str(&mut self, s: &str) -> &mut Self {
        let units: Vec<u16> = s.encode_utf16().take(254).collect();
        if units.is_empty() {
            return self.u8(0);
        }
        self.u8(units.len() as u8 + 1);
        for u in units {
            self.u16(u);
        }
        self.u16(0)
    }
    fn arr16(&mut self, xs: &[u16]) -> &mut Self {
        self.u32(xs.len() as u32);
        for &x in xs {
            self.u16(x);
        }
        self
    }
    fn arr32(&mut self, xs: &[u32]) -> &mut Self {
        self.u32(xs.len() as u32);
        for &x in xs {
            self.u32(x);
        }
        self
    }
}

/// `YYYYMMDDThhmmss` (UTC) — the MTP DateTime string form.
fn mtp_date(unix: u64) -> String {
    let (y, m, d) = civil_from_days(unix / 86_400);
    let r = unix % 86_400;
    alloc::format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}",
        r / 3600,
        (r / 60) % 60,
        r % 60
    )
}

/// Days since 1970-01-01 → (year, month, day); Hinnant's algorithm, local
/// so this leaf mounts alone in host tests and the fuzzer.
fn civil_from_days(days: u64) -> (u32, u32, u32) {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as u32;
    (y, m, d)
}

fn prop_type(prop: u16) -> Option<u16> {
    OBJECT_PROPS.iter().find(|p| p.0 == prop).map(|p| p.1)
}

/// Write the typed value of `prop` for object `handle`.
fn prop_value(w: &mut W, handle: u32, prop: u16, m: &ObjectMeta) {
    match prop {
        0xDC01 => {
            w.u32(STORAGE_ID);
        }
        0xDC02 => {
            w.u16(FORMAT_UNDEFINED);
        }
        0xDC03 => {
            w.u16(0x0001);
        }
        0xDC04 => {
            w.u64(m.size);
        }
        0xDC07 | 0xDC44 => {
            w.str(&m.name);
        }
        0xDC09 => {
            w.str(&mtp_date(m.modified_unix));
        }
        0xDC0B => {
            w.u32(0);
        }
        0xDC41 => {
            w.u32(handle).u32(0).u64(0);
        }
        _ => {}
    }
}

fn default_value(w: &mut W, dt: u16) {
    match dt {
        DT_U16 => {
            w.u16(0);
        }
        DT_U32 => {
            w.u32(0);
        }
        DT_U64 => {
            w.u64(0);
        }
        DT_U128 => {
            w.u64(0).u64(0);
        }
        _ => {
            w.str("");
        }
    }
}

fn p(c: &Container, i: usize) -> u32 {
    c.params.get(i).copied().unwrap_or(0)
}

fn storage_ok(sid: u32) -> bool {
    sid == STORAGE_ID || sid == ALL
}

impl Responder {
    pub fn new(friendly_name: &str, version: &str, serial: &str) -> Self {
        Self {
            session: None,
            friendly_name: friendly_name.into(),
            version: version.into(),
            serial: serial.into(),
        }
    }

    pub fn session_open(&self) -> bool {
        self.session.is_some()
    }

    pub fn handle(&mut self, cmd: &[u8], store: &mut dyn ExportStore) -> Reply {
        let c = match parse(cmd) {
            Ok(c) => c,
            Err(_) => {
                // Echo the tid when the header is at least readable.
                let tid = if cmd.len() >= HEADER { le32(cmd, 8) } else { 0 };
                return only(RC_GENERAL_ERROR, tid, &[]);
            }
        };
        if c.kind == KIND_DATA {
            return Reply {
                data: DataPhase::None,
                response: Vec::new(),
            };
        }
        if c.kind != KIND_COMMAND {
            return only(RC_GENERAL_ERROR, c.tid, &[]);
        }
        let op = c.code;
        if WRITE_OPS.contains(&op) || !SUPPORTED_OPS.contains(&op) {
            return only(RC_OPERATION_NOT_SUPPORTED, c.tid, &[]);
        }
        match op {
            OP_GET_DEVICE_INFO => return self.device_info(c.tid),
            OP_OPEN_SESSION => {
                if let Some(s) = self.session {
                    return only(RC_SESSION_ALREADY_OPEN, c.tid, &[s]);
                }
                let id = p(&c, 0);
                if id == 0 {
                    return only(RC_INVALID_PARAMETER, c.tid, &[]);
                }
                self.session = Some(id);
                return only(RC_OK, c.tid, &[]);
            }
            _ => {}
        }
        if self.session.is_none() {
            return only(RC_SESSION_NOT_OPEN, c.tid, &[]);
        }
        let tid = c.tid;
        match op {
            OP_CLOSE_SESSION => {
                self.session = None;
                only(RC_OK, tid, &[])
            }
            OP_GET_STORAGE_IDS => {
                let ids: &[u32] = if store.visible() { &[STORAGE_ID] } else { &[] };
                let mut w = W(Vec::new());
                w.arr32(ids);
                bytes(tid, w)
            }
            OP_GET_STORAGE_INFO => {
                if p(&c, 0) != STORAGE_ID || !store.visible() {
                    return only(RC_INVALID_STORAGE_ID, tid, &[]);
                }
                let total: u64 = store
                    .handles()
                    .into_iter()
                    .filter_map(|h| store.meta(h))
                    .map(|m| m.size)
                    .fold(0u64, u64::saturating_add);
                let mut w = W(Vec::new());
                w.u16(0x0003) // FixedRAM
                    .u16(0x0002) // generic hierarchical
                    .u16(0x0001) // read-only without object deletion
                    .u64(total)
                    .u64(0)
                    .u32(0)
                    .str("Recordings")
                    .str("NexusAI Recordings");
                bytes(tid, w)
            }
            OP_GET_NUM_OBJECTS | OP_GET_OBJECT_HANDLES => {
                if !storage_ok(p(&c, 0)) || !store.visible() {
                    return only(RC_INVALID_STORAGE_ID, tid, &[]);
                }
                let fmt = p(&c, 1);
                let parent = p(&c, 2);
                let list = if (fmt == 0 || fmt == u32::from(FORMAT_UNDEFINED))
                    && (parent == 0 || parent == ALL)
                {
                    store.handles()
                } else {
                    Vec::new()
                };
                if op == OP_GET_NUM_OBJECTS {
                    return only(RC_OK, tid, &[list.len() as u32]);
                }
                let mut w = W(Vec::new());
                w.arr32(&list);
                bytes(tid, w)
            }
            OP_GET_OBJECT_INFO => {
                let h = p(&c, 0);
                let Some(m) = meta(store, h) else {
                    return only(RC_INVALID_OBJECT_HANDLE, tid, &[]);
                };
                let mut w = W(Vec::new());
                w.u32(STORAGE_ID)
                    .u16(FORMAT_UNDEFINED)
                    .u16(0x0001)
                    .u32(m.size.min(u64::from(u32::MAX)) as u32)
                    .u16(0) // thumb format
                    .u32(0)
                    .u32(0)
                    .u32(0)
                    .u32(0)
                    .u32(0)
                    .u32(0)
                    .u32(0) // parent: root
                    .u16(0)
                    .u32(0)
                    .u32(0);
                let date = mtp_date(m.modified_unix);
                w.str(&m.name).str(&date).str(&date).str("");
                bytes(tid, w)
            }
            OP_GET_OBJECT => {
                let h = p(&c, 0);
                let Some(m) = meta(store, h) else {
                    return only(RC_INVALID_OBJECT_HANDLE, tid, &[]);
                };
                Reply {
                    data: DataPhase::Object {
                        handle: h,
                        offset: 0,
                        len: m.size,
                    },
                    response: encode_response(RC_OK, tid, &[]),
                }
            }
            OP_GET_PARTIAL_OBJECT => {
                let h = p(&c, 0);
                let Some(m) = meta(store, h) else {
                    return only(RC_INVALID_OBJECT_HANDLE, tid, &[]);
                };
                let offset = u64::from(p(&c, 1));
                if offset > m.size {
                    return only(RC_INVALID_PARAMETER, tid, &[]);
                }
                let len = u64::from(p(&c, 2)).min(m.size - offset);
                Reply {
                    data: DataPhase::Object {
                        handle: h,
                        offset,
                        len,
                    },
                    response: encode_response(RC_OK, tid, &[len as u32]),
                }
            }
            OP_GET_DEVICE_PROP_DESC | OP_GET_DEVICE_PROP_VALUE => {
                if p(&c, 0) != u32::from(PROP_FRIENDLY_NAME) {
                    return only(RC_DEVICE_PROP_NOT_SUPPORTED, tid, &[]);
                }
                let mut w = W(Vec::new());
                if op == OP_GET_DEVICE_PROP_DESC {
                    w.u16(PROP_FRIENDLY_NAME)
                        .u16(DT_STR)
                        .u8(0)
                        .str(&self.friendly_name)
                        .str(&self.friendly_name)
                        .u8(0);
                } else {
                    w.str(&self.friendly_name);
                }
                bytes(tid, w)
            }
            OP_GET_OBJECT_PROPS_SUPPORTED => {
                let props: Vec<u16> = OBJECT_PROPS.iter().map(|p| p.0).collect();
                let mut w = W(Vec::new());
                w.arr16(&props);
                bytes(tid, w)
            }
            OP_GET_OBJECT_PROP_DESC => {
                let prop = p(&c, 0) as u16;
                let Some(dt) = prop_type(prop).filter(|_| p(&c, 0) <= 0xFFFF) else {
                    return only(RC_INVALID_OBJECT_PROP_CODE, tid, &[]);
                };
                let mut w = W(Vec::new());
                w.u16(prop).u16(dt).u8(0);
                default_value(&mut w, dt);
                w.u32(0).u8(0);
                bytes(tid, w)
            }
            OP_GET_OBJECT_PROP_VALUE => {
                let h = p(&c, 0);
                let prop = p(&c, 1);
                let Some(m) = meta(store, h) else {
                    return only(RC_INVALID_OBJECT_HANDLE, tid, &[]);
                };
                if prop > 0xFFFF || prop_type(prop as u16).is_none() {
                    return only(RC_INVALID_OBJECT_PROP_CODE, tid, &[]);
                }
                let mut w = W(Vec::new());
                prop_value(&mut w, h, prop as u16, &m);
                bytes(tid, w)
            }
            OP_GET_OBJECT_PROP_LIST => self.prop_list(&c, store),
            _ => only(RC_OPERATION_NOT_SUPPORTED, tid, &[]),
        }
    }

    fn device_info(&self, tid: u32) -> Reply {
        let mut w = W(Vec::new());
        w.u16(100)
            .u32(6) // Microsoft vendor extension: Windows binds its MTP stack
            .u16(100)
            .str("microsoft.com: 1.0;")
            .u16(0)
            .arr16(SUPPORTED_OPS)
            .arr16(&[])
            .arr16(&[PROP_FRIENDLY_NAME])
            .arr16(&[])
            .arr16(&[FORMAT_UNDEFINED])
            .str("NexusAI")
            .str("NexusAI OS")
            .str(&self.version)
            .str(&self.serial);
        bytes(tid, w)
    }

    /// GetObjectPropList(handle, format, prop, group, depth).
    fn prop_list(&mut self, c: &Container, store: &mut dyn ExportStore) -> Reply {
        let tid = c.tid;
        if p(c, 3) != 0 {
            return only(RC_SPEC_BY_GROUP_UNSUPPORTED, tid, &[]);
        }
        let prop = p(c, 2);
        let props: Vec<(u16, u16)> = if prop == ALL {
            OBJECT_PROPS.to_vec()
        } else {
            match prop_type(prop as u16).filter(|_| prop <= 0xFFFF) {
                Some(dt) => alloc::vec![(prop as u16, dt)],
                None => return only(RC_INVALID_OBJECT_PROP_CODE, tid, &[]),
            }
        };
        if !store.visible() {
            return only(RC_INVALID_OBJECT_HANDLE, tid, &[]);
        }
        let h = p(c, 0);
        let objects: Vec<(u32, ObjectMeta)> = if h == ALL {
            store
                .handles()
                .into_iter()
                .filter_map(|h| store.meta(h).map(|m| (h, m)))
                .collect()
        } else {
            match store.meta(h) {
                Some(m) => alloc::vec![(h, m)],
                None => return only(RC_INVALID_OBJECT_HANDLE, tid, &[]),
            }
        };
        let mut w = W(Vec::new());
        w.u32((objects.len() * props.len()) as u32);
        for (h, m) in &objects {
            for &(pc, dt) in &props {
                w.u32(*h).u16(pc).u16(dt);
                prop_value(&mut w, *h, pc, m);
            }
        }
        bytes(tid, w)
    }
}

/// Metadata only while the store is visible — the sign-in gate.
fn meta(store: &mut dyn ExportStore, h: u32) -> Option<ObjectMeta> {
    if store.visible() {
        store.meta(h)
    } else {
        None
    }
}

fn only(code: u16, tid: u32, params: &[u32]) -> Reply {
    Reply {
        data: DataPhase::None,
        response: encode_response(code, tid, params),
    }
}

fn bytes(tid: u32, w: W) -> Reply {
    Reply {
        data: DataPhase::Bytes(w.0),
        response: encode_response(RC_OK, tid, &[]),
    }
}

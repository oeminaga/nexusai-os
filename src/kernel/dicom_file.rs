//! `DICOM_FILE` — stored-object format, image decode and query matching for the
//! DICOM SCP (2026-12-12).  Pure leaf: no kernel imports, `no_std + alloc`,
//! mounted by `tests/dicom_file_tests.rs`.
//!
//! Three jobs, all over UNTRUSTED bytes (a peer's identifier or a file on
//! the card that anyone with the card could have written):
//!
//!   1. Part 10 file format (PS3.10 §7.1): `build_file_meta` makes the
//!      preamble + `DICM` + group 0002 header the SCP writes in front of a
//!      received data set; `parse_file_meta` reads it back.
//!   2. Image decode: `decode_image` turns a stored Part 10 object (Implicit
//!      VR Little Endian, native pixel data) into width, height and pixels,
//!      with stable refusal codes `DC01`..`DC11` for everything else.
//!   3. C-FIND (Study Root): `scan_keys` reads the query attributes of one
//!      stored object WITHOUT reading its pixel data, `parse_query` reads a
//!      peer's identifier, `Collector` matches and builds the responses.
//!
//! Rules this file keeps:
//!   - every length is checked before it is used, every walk has an element
//!     cap and a nesting cap; there is no recursion and no indexing that can
//!     panic on short input;
//!   - attribute VALUES are PHI.  Errors and refusals are fieldless enums and
//!     static strings — a value never reaches an error, a log or an audit row
//!     from here.

#![allow(dead_code)]

extern crate alloc;
use alloc::vec::Vec;

// ─── Identity ───────────────────────────────────────────────────────────────

/// Implementation Class UID of this DICOM implementation ((0002,0012) in
/// stored files, sub-item 0x52 in the A-ASSOCIATE-AC).
///
/// The project has no registered organisation root, so this is a UUID-derived
/// UID under the `2.25` arc (PS3.5 §B.2, ITU-T X.667): the decimal form of
/// one random UUID, generated once on 2026-12-12 and never changed — it
/// names the implementation, not a device or a build.  (The value medimg's
/// `to_file_data` writes in this element is the CT Image Storage SOP class
/// UID, which is not an implementation UID; it is not reused here.)
pub const IMPLEMENTATION_CLASS_UID: &str = "2.25.271000234653178327197430402419125903131";

/// Implementation Version Name ((0002,0013), sub-item 0x55): SH, ≤ 16 chars.
pub const IMPLEMENTATION_VERSION_NAME: &str = "NEXUSAI_1";

/// Implicit VR Little Endian — the one transfer syntax the SCP negotiates.
pub const TS_IMPLICIT_VR_LE: &str = "1.2.840.10008.1.2";
/// Explicit VR Little Endian (accepted for storage since 2026-12-12).
pub const TS_EXPLICIT_VR_LE: &str = "1.2.840.10008.1.2.1";
/// JPEG Baseline (Process 1): lossy, 8-bit.  The data set is Explicit VR
/// Little Endian with encapsulated pixel data (PS3.5 A.4).  The one
/// lossy syntax taken: the kernel has a baseline decoder and nothing for
/// JPEG-LS or JPEG 2000.
pub const TS_JPEG_BASELINE: &str = "1.2.840.10008.1.2.4.50";
/// JPEG Lossless, Non-Hierarchical (Process 14).  Decoded by this leaf's
/// own [`lossless_jpeg`] since 2026-12-13.
pub const TS_JPEG_LOSSLESS: &str = "1.2.840.10008.1.2.4.57";
/// JPEG Lossless, First-Order Prediction (Process 14, Selection Value 1).
pub const TS_JPEG_LOSSLESS_SV1: &str = "1.2.840.10008.1.2.4.70";
/// RLE Lossless (PS3.5 Annex G).  Decoded by [`rle_frame`].
pub const TS_RLE_LOSSLESS: &str = "1.2.840.10008.1.2.5";

/// JPEG-LS (lossless, near-lossless) and JPEG 2000 (lossless, any): stored,
/// queried and retrieved since 2026-12-23, never decoded here.
const TS_KEPT_ONLY: [&str; 4] = [
    "1.2.840.10008.1.2.4.80",
    "1.2.840.10008.1.2.4.81",
    "1.2.840.10008.1.2.4.90",
    "1.2.840.10008.1.2.4.91",
];

/// How the pixel data of a transfer syntax is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PixelCoding {
    Native,
    JpegBaseline,
    JpegLossless,
    Rle,
    /// Compressed in a form this leaf has no decoder for.
    KeptOnly,
}

fn pixel_coding(transfer_syntax: &[u8]) -> PixelCoding {
    if transfer_syntax == TS_JPEG_BASELINE.as_bytes() {
        PixelCoding::JpegBaseline
    } else if transfer_syntax == TS_JPEG_LOSSLESS.as_bytes()
        || transfer_syntax == TS_JPEG_LOSSLESS_SV1.as_bytes()
    {
        PixelCoding::JpegLossless
    } else if transfer_syntax == TS_RLE_LOSSLESS.as_bytes() {
        PixelCoding::Rle
    } else if TS_KEPT_ONLY.iter().any(|t| t.as_bytes() == transfer_syntax) {
        PixelCoding::KeptOnly
    } else {
        PixelCoding::Native
    }
}

/// How the elements of a data set are encoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// Tag + 32-bit length.
    Implicit,
    /// Tag + VR + 16-bit length, or VR + 2 reserved bytes + 32-bit length.
    Explicit,
}

/// The element encoding of a transfer syntax this leaf walks, `None` for
/// every other one (big endian, deflated, the other compressed syntaxes).
#[must_use]
pub fn encoding_of(transfer_syntax: &[u8]) -> Option<Encoding> {
    if transfer_syntax == TS_IMPLICIT_VR_LE.as_bytes() {
        Some(Encoding::Implicit)
    } else if transfer_syntax == TS_EXPLICIT_VR_LE.as_bytes()
        || pixel_coding(transfer_syntax) != PixelCoding::Native
    {
        Some(Encoding::Explicit)
    } else {
        None
    }
}

/// PS3.5 §9.1: a UID is at most 64 characters of `[0-9.]`.
pub const MAX_UID_LEN: usize = 64;

// ─── Part 10 file meta information ──────────────────────────────────────────

/// Offset of the `DICM` prefix (after the 128-byte preamble).
pub const PREAMBLE_LEN: usize = 128;

/// Largest header `build_file_meta` can produce: preamble + `DICM` +
/// (0002,0000) 12 + (0002,0001) 14 + five UI elements of ≤ 8 + 64 +
/// (0002,0013) 8 + 16.
pub const FILE_META_MAX: usize = PREAMBLE_LEN + 4 + 12 + 14 + 5 * (8 + 64) + (8 + 16);

/// Data-area unit of the file system (one EFS2 extent).
pub const STORE_UNIT: usize = 64 * 1024;

/// Share of the volume (1/16 of the data area and of the file table) a
/// remote sender can never fill: the audit chain and the logs live there too.
pub const STORE_RESERVE_DIV: usize = 16;

/// May `n` more bytes (in whole units; `new_file` = and one more file) be
/// stored without touching the reserved share?  `capacity` is
/// `fs::capacity_summary()`: files used, file cap, bytes used, bytes total.
#[must_use]
pub fn store_has_room(n: usize, new_file: bool, capacity: (usize, usize, usize, usize)) -> bool {
    let (files, max_files, used, total) = capacity;
    let need = n.div_ceil(STORE_UNIT).saturating_mul(STORE_UNIT);
    need <= total
        .saturating_sub(used)
        .saturating_sub(total / STORE_RESERVE_DIV)
        && (!new_file || files < max_files - max_files / STORE_RESERVE_DIV)
}

/// How much of a file `parse_file_meta` needs at most.  A header from this
/// SCP is ≤ `FILE_META_MAX`; other writers add private elements, so allow
/// more, but a group 0002 that does not end inside this prefix is refused
/// rather than chased through the file.
pub const META_PREFIX_LEN: usize = 4096;

/// Element cap for the group 0002 walk.
const MAX_META_ELEMENTS: usize = 32;

/// Why a stored file or a header request was refused.  No payload: the
/// bytes that caused it may be PHI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileError {
    /// Shorter than preamble + `DICM`, or the prefix is not `DICM`.
    NotPart10,
    /// Group 0002 is damaged: bad length, undefined length, missing
    /// transfer syntax.
    BadMeta,
    /// Group 0002 does not end inside `META_PREFIX_LEN`.
    MetaTooLong,
    /// A UID is empty, longer than 64 bytes or not `[0-9.]`.
    BadUid,
    /// The data set ends inside an element.
    Truncated,
    /// The data set structure is not Implicit VR Little Endian elements
    /// (bad delimiter, nesting deeper than `MAX_DEPTH`).
    Malformed,
    /// More than `MAX_ELEMENTS` elements before the walk could stop.
    TooManyElements,
    /// A query attribute's value is longer than `MAX_KEY_VALUE`.
    KeyTooLong,
    /// Allocation failed.
    OutOfMemory,
}

/// What `parse_file_meta` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    /// Offset of the first data-set byte.
    pub dataset_off: usize,
    /// (0002,0010), padding stripped, `[0-9.]` checked.
    pub transfer_syntax: Vec<u8>,
    /// (0002,0002); empty when absent.
    pub sop_class: Vec<u8>,
    /// (0002,0003); empty when absent.
    pub sop_instance: Vec<u8>,
}

/// `[0-9.]`, 1..=64 bytes.
#[must_use]
pub fn uid_ok(uid: &[u8]) -> bool {
    !uid.is_empty()
        && uid.len() <= MAX_UID_LEN
        && uid.iter().all(|&c| c.is_ascii_digit() || c == b'.')
}

fn push_explicit_ui(out: &mut Vec<u8>, elem: u16, uid: &str) {
    let b = uid.as_bytes();
    let odd = b.len() & 1;
    out.extend_from_slice(&0x0002u16.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    out.extend_from_slice(b"UI");
    out.extend_from_slice(&len16(b.len() + odd).to_le_bytes());
    out.extend_from_slice(b);
    if odd != 0 {
        // PS3.5 §6.2: UI is padded with a single trailing NUL.
        out.push(0x00);
    }
}

/// Build the Part 10 header that goes in front of a data set: 128 zero
/// bytes, `DICM`, then the File Meta Information group in Explicit VR
/// Little Endian (PS3.10 §7.1 — group 0002 is ALWAYS explicit, whatever the
/// data set's transfer syntax).
///
/// The header depends only on the three UIDs, so the SCP can write it
/// BEFORE the first data-set byte arrives — a stored file never needs the
/// data set twice in RAM.
pub fn build_file_meta(
    sop_class: &str,
    sop_instance: &str,
    transfer_syntax: &str,
) -> Result<Vec<u8>, FileError> {
    if !uid_ok(sop_class.as_bytes())
        || !uid_ok(sop_instance.as_bytes())
        || !uid_ok(transfer_syntax.as_bytes())
    {
        return Err(FileError::BadUid);
    }
    let mut group: Vec<u8> = Vec::new();
    group
        .try_reserve_exact(FILE_META_MAX)
        .map_err(|_| FileError::OutOfMemory)?;
    // (0002,0001) OB File Meta Information Version = 00\01.  OB uses the
    // long form: 2 reserved bytes + 32-bit length.
    group.extend_from_slice(&[0x02, 0x00, 0x01, 0x00]);
    group.extend_from_slice(b"OB");
    group.extend_from_slice(&[0x00, 0x00]);
    group.extend_from_slice(&2u32.to_le_bytes());
    group.extend_from_slice(&[0x00, 0x01]);
    // (0002,0002) Media Storage SOP Class UID
    push_explicit_ui(&mut group, 0x0002, sop_class);
    // (0002,0003) Media Storage SOP Instance UID
    push_explicit_ui(&mut group, 0x0003, sop_instance);
    // (0002,0010) Transfer Syntax UID — of the data set that follows.
    push_explicit_ui(&mut group, 0x0010, transfer_syntax);
    // (0002,0012) Implementation Class UID
    push_explicit_ui(&mut group, 0x0012, IMPLEMENTATION_CLASS_UID);
    // (0002,0013) SH Implementation Version Name, space-padded to even.
    {
        let b = IMPLEMENTATION_VERSION_NAME.as_bytes();
        let odd = b.len() & 1;
        group.extend_from_slice(&[0x02, 0x00, 0x13, 0x00]);
        group.extend_from_slice(b"SH");
        group.extend_from_slice(&len16(b.len() + odd).to_le_bytes());
        group.extend_from_slice(b);
        if odd != 0 {
            group.push(b' ');
        }
    }

    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(PREAMBLE_LEN + 4 + 12 + group.len())
        .map_err(|_| FileError::OutOfMemory)?;
    out.resize(PREAMBLE_LEN, 0u8);
    out.extend_from_slice(b"DICM");
    // (0002,0000) UL File Meta Information Group Length = bytes after this
    // element up to the end of group 0002.
    out.extend_from_slice(&[0x02, 0x00, 0x00, 0x00]);
    out.extend_from_slice(b"UL");
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&len32(group.len()).to_le_bytes());
    out.extend_from_slice(&group);
    Ok(out)
}

/// True for the Explicit VR codes that use 2 reserved bytes + a 32-bit
/// length (PS3.5 §7.1.2).
fn vr_is_long(vr: [u8; 2]) -> bool {
    matches!(
        &vr,
        b"OB" | b"OD" | b"OF" | b"OL" | b"OV" | b"OW" | b"SQ" | b"UC" | b"UN" | b"UR" | b"UT"
    )
}

/// Length fields.  Every caller passes a value bounded far below the
/// field (a UID ≤ 64, a header ≤ `FILE_META_MAX`, a key ≤ `MAX_KEY_VALUE`);
/// saturating keeps a future mistake from wrapping silently.
fn len16(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

fn len32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

fn low8<T: TryInto<u8>>(v: T) -> u8 {
    v.try_into().unwrap_or(u8::MAX)
}

fn le16(b: &[u8], off: usize) -> Option<u16> {
    let s = b.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn le32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Strip the padding DICOM allows around a value: trailing NUL and spaces,
/// leading spaces.
fn trim_value(mut v: &[u8]) -> &[u8] {
    while let Some((&last, rest)) = v.split_last() {
        if last == 0x00 || last == b' ' {
            v = rest;
        } else {
            break;
        }
    }
    while let Some((&first, rest)) = v.split_first() {
        if first == b' ' {
            v = rest;
        } else {
            break;
        }
    }
    v
}

fn copy_vec(v: &[u8]) -> Result<Vec<u8>, FileError> {
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(v.len())
        .map_err(|_| FileError::OutOfMemory)?;
    out.extend_from_slice(v);
    Ok(out)
}

/// Read the Part 10 header of a stored file.
///
/// `prefix` is the first `min(file_len, META_PREFIX_LEN)` bytes of the file
/// (more is fine); `file_len` is the whole file's length, so a group 0002
/// that runs to the end of the prefix can be told from one that ends the
/// file.  Group 0002 is walked element by element (Explicit VR Little
/// Endian) rather than trusted through (0002,0000): the group length is
/// optional to honour and a wrong one must not move the data-set offset.
pub fn parse_file_meta(prefix: &[u8], file_len: u64) -> Result<FileMeta, FileError> {
    if prefix.len() < PREAMBLE_LEN + 4
        || prefix.get(PREAMBLE_LEN..PREAMBLE_LEN + 4) != Some(b"DICM")
    {
        return Err(FileError::NotPart10);
    }
    let whole = prefix.len() as u64 >= file_len;
    let mut meta = FileMeta {
        dataset_off: 0,
        transfer_syntax: Vec::new(),
        sop_class: Vec::new(),
        sop_instance: Vec::new(),
    };
    let mut pos = PREAMBLE_LEN + 4;
    let mut count = 0usize;
    loop {
        if pos == prefix.len() {
            if !whole {
                return Err(FileError::MetaTooLong);
            }
            break;
        }
        let Some(group) = le16(prefix, pos) else {
            return Err(if whole {
                FileError::BadMeta
            } else {
                FileError::MetaTooLong
            });
        };
        if group != 0x0002 {
            break;
        }
        count += 1;
        if count > MAX_META_ELEMENTS {
            return Err(FileError::BadMeta);
        }
        let short = |whole: bool| {
            if whole {
                FileError::BadMeta
            } else {
                FileError::MetaTooLong
            }
        };
        let elem = le16(prefix, pos + 2).ok_or_else(|| short(whole))?;
        let vr0 = *prefix.get(pos + 4).ok_or_else(|| short(whole))?;
        let vr1 = *prefix.get(pos + 5).ok_or_else(|| short(whole))?;
        let (val_start, val_len) = if vr_is_long([vr0, vr1]) {
            let l = le32(prefix, pos + 8).ok_or_else(|| short(whole))?;
            if l == 0xFFFF_FFFF {
                return Err(FileError::BadMeta);
            }
            (pos + 12, l as usize)
        } else {
            let l = le16(prefix, pos + 6).ok_or_else(|| short(whole))?;
            (pos + 8, l as usize)
        };
        let val_end = val_start.checked_add(val_len).ok_or(FileError::BadMeta)?;
        let Some(val) = prefix.get(val_start..val_end) else {
            return Err(short(whole));
        };
        match elem {
            0x0002 | 0x0003 | 0x0010 => {
                let v = trim_value(val);
                if !uid_ok(v) {
                    return Err(FileError::BadUid);
                }
                let v = copy_vec(v)?;
                match elem {
                    0x0002 => meta.sop_class = v,
                    0x0003 => meta.sop_instance = v,
                    _ => meta.transfer_syntax = v,
                }
            }
            _ => {}
        }
        pos = val_end;
    }
    if meta.transfer_syntax.is_empty() {
        // Without (0002,0010) nothing says how to read the data set.
        return Err(FileError::BadMeta);
    }
    meta.dataset_off = pos;
    Ok(meta)
}

// ─── Stored file name ───────────────────────────────────────────────────────

const HEX: &[u8; 16] = b"0123456789abcdef";

/// Longest file name `store_file_name` produces.
pub const STORE_NAME_MAX: usize = 32;

/// File name (no directory) a SOP Instance UID is stored under.
///
/// EFS2 path components are at most 32 bytes, and `<uid>.dcm` only fits
/// for UIDs of ≤ 28 characters — real modality UIDs are commonly 40 to 64,
/// so before 2026-12-12 their C-STORE failed at the file system.  Short
/// UIDs keep the readable `<uid>.dcm`; longer ones are stored as
/// `u-<24 hex>.dcm`, the first 12 bytes of `uid_sha256` (SHA-256 of the UID
/// text — an identifier, never data-set bytes).  The name is only a
/// locator: the UID itself is in the file's (0002,0003), a reader gets the
/// path from the store notice, and two UIDs that collided in 96 bits would
/// be refused as a duplicate (the header bytes differ), never merged.
///
/// `uid` must already be `[0-9.]` (`uid_ok`); anything else gets the hashed
/// form, so the name can never carry `/` or control characters.
#[must_use]
pub fn store_file_name(uid: &str, uid_sha256: &[u8; 32]) -> ([u8; STORE_NAME_MAX], usize) {
    let mut out = [0u8; STORE_NAME_MAX];
    let b = uid.as_bytes();
    if uid_ok(b) && b.len() + 4 <= STORE_NAME_MAX {
        out[..b.len()].copy_from_slice(b);
        out[b.len()..b.len() + 4].copy_from_slice(b".dcm");
        return (out, b.len() + 4);
    }
    out[0] = b'u';
    out[1] = b'-';
    for (i, byte) in uid_sha256.iter().take(12).enumerate() {
        out[2 + i * 2] = HEX[(byte >> 4) as usize];
        out[3 + i * 2] = HEX[(byte & 0x0F) as usize];
    }
    out[26..30].copy_from_slice(b".dcm");
    (out, 30)
}

// ─── Implicit VR Little Endian data-set walk ────────────────────────────────

/// Random-access byte source: a slice in tests and in the decoder, a file
/// read through a small window in the SCP (so a query never loads pixel
/// data).
pub trait Source {
    /// Total length in bytes.
    fn total_len(&self) -> u64;
    /// Copy up to `out.len()` bytes from `off`; returns how many were
    /// copied (short only at the end or on a read error).
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> usize;
}

impl Source for &[u8] {
    fn total_len(&self) -> u64 {
        <[u8]>::len(self) as u64
    }
    fn read_at(&mut self, off: u64, out: &mut [u8]) -> usize {
        let Ok(off) = usize::try_from(off) else {
            return 0;
        };
        let Some(tail) = self.get(off..) else {
            return 0;
        };
        let n = tail.len().min(out.len());
        out[..n].copy_from_slice(&tail[..n]);
        n
    }
}

/// Cap on elements one walk visits (top level plus skipped nested ones).
pub const MAX_ELEMENTS: usize = 4096;

/// Cap on sequence/item nesting while skipping an undefined-length element.
pub const MAX_DEPTH: usize = 8;

/// One top-level data element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elem {
    /// `(group << 16) | element`.
    pub tag: u32,
    /// Offset of the value.
    pub value_off: u64,
    /// Value length; meaningless when `undefined`.
    pub len: u32,
    /// Undefined length (0xFFFFFFFF): a sequence with delimiters, or
    /// encapsulated pixel data.
    pub undefined: bool,
}

const TAG_ITEM: u32 = 0xFFFE_E000;
const TAG_ITEM_DELIM: u32 = 0xFFFE_E00D;
const TAG_SEQ_DELIM: u32 = 0xFFFE_E0DD;
const TAG_PIXEL_DATA: u32 = 0x7FE0_0010;

/// Top-level element iterator over a Little Endian data set, Implicit VR
/// ([`Walker::new`]) or Explicit VR ([`Walker::with_encoding`]).
pub struct Walker<S: Source> {
    src: S,
    pos: u64,
    end: u64,
    visited: usize,
    explicit: bool,
}

impl<S: Source> Walker<S> {
    /// Walk `src` from `start` to its end.
    pub fn new(src: S, start: u64) -> Self {
        Self::with_encoding(src, start, Encoding::Implicit)
    }

    /// Walk `src` from `start` to its end in the given element encoding.
    pub fn with_encoding(src: S, start: u64, encoding: Encoding) -> Self {
        let end = src.total_len();
        Self {
            src,
            pos: start,
            end,
            visited: 0,
            explicit: encoding == Encoding::Explicit,
        }
    }

    /// Read the element header at `off`: `(tag, length, offset of the
    /// value)`.  Implicit VR: 8 bytes.  Explicit VR: 8 bytes, or 12 for the
    /// VRs with a 32-bit length (PS3.5 §7.1.2); items and delimiters
    /// (group FFFE) have no VR in either encoding (§7.5).
    fn header(&mut self, off: u64) -> Result<(u32, u32, u64), FileError> {
        let mut h = [0u8; 8];
        let avail = self.end.saturating_sub(off);
        if avail < 8 || self.src.read_at(off, &mut h) != 8 {
            return Err(FileError::Truncated);
        }
        let group = u16::from_le_bytes([h[0], h[1]]);
        let elem = u16::from_le_bytes([h[2], h[3]]);
        let tag = (u32::from(group) << 16) | u32::from(elem);
        self.visited += 1;
        if self.visited > MAX_ELEMENTS {
            return Err(FileError::TooManyElements);
        }
        if !self.explicit || group == 0xFFFE {
            let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]);
            return Ok((tag, len, off + 8));
        }
        let vr = [h[4], h[5]];
        if !vr.iter().all(u8::is_ascii_uppercase) {
            return Err(FileError::Malformed);
        }
        if !vr_is_long(vr) {
            return Ok((tag, u32::from(u16::from_le_bytes([h[6], h[7]])), off + 8));
        }
        // 2 reserved bytes (already read), then the 32-bit length.
        let mut l = [0u8; 4];
        if avail < 12 || self.src.read_at(off + 8, &mut l) != 4 {
            return Err(FileError::Truncated);
        }
        Ok((tag, u32::from_le_bytes(l), off + 12))
    }

    /// Skip the content of an undefined-length element whose value starts at
    /// `start`; returns the offset after its Sequence Delimitation Item.
    ///
    /// Iterative, with an explicit kind stack instead of recursion: a
    /// sequence holds items, an item holds elements, an element of undefined
    /// length is another sequence.  Deeper than `MAX_DEPTH` is refused.
    fn skip_undefined(&mut self, start: u64) -> Result<u64, FileError> {
        // true = inside a sequence (expects items), false = inside an item.
        let mut stack = [true; MAX_DEPTH];
        let mut depth = 1usize;
        let mut pos = start;
        while depth > 0 {
            let (tag, len, body) = self.header(pos)?;
            let in_seq = stack[depth - 1];
            if in_seq {
                match tag {
                    TAG_SEQ_DELIM => {
                        depth -= 1;
                        pos = body;
                    }
                    TAG_ITEM if len == 0xFFFF_FFFF => {
                        if depth == MAX_DEPTH {
                            return Err(FileError::Malformed);
                        }
                        stack[depth] = false;
                        depth += 1;
                        pos = body;
                    }
                    TAG_ITEM => {
                        pos = self.advance(body, len)?;
                    }
                    _ => return Err(FileError::Malformed),
                }
            } else {
                match tag {
                    TAG_ITEM_DELIM => {
                        depth -= 1;
                        pos = body;
                    }
                    TAG_ITEM | TAG_SEQ_DELIM => return Err(FileError::Malformed),
                    _ if len == 0xFFFF_FFFF => {
                        if depth == MAX_DEPTH {
                            return Err(FileError::Malformed);
                        }
                        stack[depth] = true;
                        depth += 1;
                        pos = body;
                    }
                    _ => {
                        pos = self.advance(body, len)?;
                    }
                }
            }
        }
        Ok(pos)
    }

    fn advance(&self, body: u64, len: u32) -> Result<u64, FileError> {
        let next = body
            .checked_add(u64::from(len))
            .ok_or(FileError::Truncated)?;
        if next > self.end {
            return Err(FileError::Truncated);
        }
        Ok(next)
    }

    /// Next top-level element, `None` at the end of the data set.
    pub fn next_elem(&mut self) -> Result<Option<Elem>, FileError> {
        if self.pos >= self.end {
            return Ok(None);
        }
        let (tag, len, value_off) = self.header(self.pos)?;
        if (tag >> 16) == 0xFFFE {
            // A delimiter outside any sequence.
            return Err(FileError::Malformed);
        }
        if len == 0xFFFF_FFFF {
            if tag == TAG_PIXEL_DATA {
                // Encapsulated (compressed) pixel data: fragments, not
                // nested elements.  The caller refuses it; nothing after
                // pixel data is needed, so the walk ends here.
                self.pos = self.end;
            } else {
                self.pos = self.skip_undefined(value_off)?;
            }
            return Ok(Some(Elem {
                tag,
                value_off,
                len: 0,
                undefined: true,
            }));
        }
        self.pos = self.advance(value_off, len)?;
        Ok(Some(Elem {
            tag,
            value_off,
            len,
            undefined: false,
        }))
    }

    /// Read an element's value into `out[..len]`.
    pub fn read_value<'o>(&mut self, e: &Elem, out: &'o mut [u8]) -> Result<&'o [u8], FileError> {
        let len = e.len as usize;
        let buf = out.get_mut(..len).ok_or(FileError::KeyTooLong)?;
        if self.src.read_at(e.value_off, buf) != len {
            return Err(FileError::Truncated);
        }
        Ok(buf)
    }
}

// ─── Query attributes of a stored object ────────────────────────────────────

/// Hierarchy level an attribute belongs to (Study Root: the patient
/// attributes are study-level).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Study = 0,
    Series = 1,
    Image = 2,
}

/// How a key's values are compared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// UI: exact, or a `\`-separated list.
    Uid,
    /// DA: exact or a range.
    Date,
    /// TM: returned, not matched.
    Time,
    /// LO / SH / CS: exact or `*` `?` wildcard, case-sensitive.
    Text,
    /// PN: as `Text`, trailing `^` ignored on both sides.
    Name,
    /// IS: compared as integers.
    Number,
}

/// The attributes C-FIND can match and return.  The discriminant is the
/// index into `ObjectKeys::vals`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    SopClassUid = 0,
    SopInstanceUid = 1,
    StudyDate = 2,
    StudyTime = 3,
    AccessionNumber = 4,
    Modality = 5,
    PatientName = 6,
    PatientId = 7,
    StudyInstanceUid = 8,
    SeriesInstanceUid = 9,
    StudyId = 10,
    SeriesNumber = 11,
    InstanceNumber = 12,
}

/// Number of `Key`s.
pub const KEY_COUNT: usize = 13;

struct KeyDef {
    key: Key,
    tag: u32,
    level: Level,
    kind: Kind,
}

/// Ascending by tag (the order elements appear in a data set).
const KEYS: [KeyDef; KEY_COUNT] = [
    KeyDef {
        key: Key::SopClassUid,
        tag: 0x0008_0016,
        level: Level::Image,
        kind: Kind::Uid,
    },
    KeyDef {
        key: Key::SopInstanceUid,
        tag: 0x0008_0018,
        level: Level::Image,
        kind: Kind::Uid,
    },
    KeyDef {
        key: Key::StudyDate,
        tag: 0x0008_0020,
        level: Level::Study,
        kind: Kind::Date,
    },
    KeyDef {
        key: Key::StudyTime,
        tag: 0x0008_0030,
        level: Level::Study,
        kind: Kind::Time,
    },
    KeyDef {
        key: Key::AccessionNumber,
        tag: 0x0008_0050,
        level: Level::Study,
        kind: Kind::Text,
    },
    KeyDef {
        key: Key::Modality,
        tag: 0x0008_0060,
        level: Level::Series,
        kind: Kind::Text,
    },
    KeyDef {
        key: Key::PatientName,
        tag: 0x0010_0010,
        level: Level::Study,
        kind: Kind::Name,
    },
    KeyDef {
        key: Key::PatientId,
        tag: 0x0010_0020,
        level: Level::Study,
        kind: Kind::Text,
    },
    KeyDef {
        key: Key::StudyInstanceUid,
        tag: 0x0020_000D,
        level: Level::Study,
        kind: Kind::Uid,
    },
    KeyDef {
        key: Key::SeriesInstanceUid,
        tag: 0x0020_000E,
        level: Level::Series,
        kind: Kind::Uid,
    },
    KeyDef {
        key: Key::StudyId,
        tag: 0x0020_0010,
        level: Level::Study,
        kind: Kind::Text,
    },
    KeyDef {
        key: Key::SeriesNumber,
        tag: 0x0020_0011,
        level: Level::Series,
        kind: Kind::Number,
    },
    KeyDef {
        key: Key::InstanceNumber,
        tag: 0x0020_0013,
        level: Level::Image,
        kind: Kind::Number,
    },
];

const TAG_CHARSET: u32 = 0x0008_0005;
const TAG_QR_LEVEL: u32 = 0x0008_0052;
const TAG_RETRIEVE_AE: u32 = 0x0008_0054;
/// Last tag `scan_keys` needs; the walk stops after it.
const TAG_LAST_KEY: u32 = 0x0020_0013;

fn key_def(tag: u32) -> Option<&'static KeyDef> {
    KEYS.iter().find(|d| d.tag == tag)
}

/// Longest attribute value kept for matching (bytes, after trimming).  PN
/// is the longest standard VR here (three 64-character component groups).
pub const MAX_KEY_VALUE: usize = 200;

/// The query attributes of one stored object.  Values are PHI: they live
/// here only to be matched and returned to an authenticated peer.
#[derive(Debug, Clone, Default)]
pub struct ObjectKeys {
    /// Indexed by `Key as usize`; empty = absent or empty in the object.
    pub vals: [Vec<u8>; KEY_COUNT],
    /// (0008,0005) Specific Character Set of the object, as stored.
    pub charset: Vec<u8>,
}

impl ObjectKeys {
    /// Value of `key` (padding stripped); empty when the object has none.
    #[must_use]
    pub fn get(&self, key: Key) -> &[u8] {
        &self.vals[key as usize]
    }
}

/// Read the query attributes of a stored object's data set, which starts
/// at `dataset_off` of `src` (from `parse_file_meta`).
///
/// Only element headers and the wanted values are read: the walk stops at
/// the first tag after (0020,0013), long before pixel data, so the cost per
/// object is a few hundred bytes whatever the image size.
pub fn scan_keys<S: Source>(src: S, dataset_off: u64) -> Result<ObjectKeys, FileError> {
    scan_keys_enc(src, dataset_off, Encoding::Implicit)
}

/// [`scan_keys`] for a data set in the given element encoding (a stored
/// object's comes from its transfer syntax: [`encoding_of`]).
pub fn scan_keys_enc<S: Source>(
    src: S,
    dataset_off: u64,
    encoding: Encoding,
) -> Result<ObjectKeys, FileError> {
    let mut keys = ObjectKeys::default();
    let mut w = Walker::with_encoding(src, dataset_off, encoding);
    let mut buf = [0u8; MAX_KEY_VALUE + 2];
    while let Some(e) = w.next_elem()? {
        if e.tag > TAG_LAST_KEY {
            break;
        }
        if e.undefined {
            continue;
        }
        let def = key_def(e.tag);
        if def.is_none() && e.tag != TAG_CHARSET {
            continue;
        }
        if e.len as usize > buf.len() {
            return Err(FileError::KeyTooLong);
        }
        let v = trim_value(w.read_value(&e, &mut buf)?);
        if v.len() > MAX_KEY_VALUE {
            return Err(FileError::KeyTooLong);
        }
        let v = copy_vec(v)?;
        match def {
            Some(d) => keys.vals[d.key as usize] = v,
            None => keys.charset = v,
        }
    }
    Ok(keys)
}

// ─── C-FIND identifier ──────────────────────────────────────────────────────

/// C-FIND status: Pending — matches are continuing (PS3.4 Table C.4-1).
pub const STATUS_PENDING: u16 = 0xFF00;
/// Refused: Not authorized (PS3.7 Annex C, 0124H).
pub const STATUS_NOT_AUTHORIZED: u16 = 0x0124;
/// C-FIND status: matching terminated by a C-CANCEL-RQ.
pub const STATUS_CANCEL: u16 = 0xFE00;
/// C-FIND status: Refused — out of resources: heap pressure, or the store
/// holds more than the SCP will scan.
pub const STATUS_OUT_OF_RESOURCES: u16 = 0xA700;
/// C-FIND status: Failed — identifier does not match SOP class (no or
/// wrong Query/Retrieve Level, a key below the level).
pub const STATUS_IDENTIFIER_MISMATCH: u16 = 0xA900;
/// C-FIND status: Failed — unable to process (identifier not parseable).
pub const STATUS_UNABLE_TO_PROCESS: u16 = 0xC000;
/// C-FIND status: Failed — unable to process: a matching key this SCP does
/// not support carried a value (it is never silently ignored: ignoring it
/// would return MORE patients than were asked for).
pub const STATUS_UNSUPPORTED_KEY: u16 = 0xC001;
/// C-FIND status: Failed — unable to process: a supported key used a
/// matching form this SCP does not implement.
pub const STATUS_UNSUPPORTED_MATCH: u16 = 0xC002;

/// C-GET final status: Refused — unable to perform sub-operations.
pub const STATUS_NO_SUB_OPERATION: u16 = 0xA702;
/// C-GET final status: Warning — one or more sub-operations failed.
pub const STATUS_SUB_OPERATIONS_WARNING: u16 = 0xB000;

/// Cap on a C-FIND identifier (the request data set).
pub const MAX_IDENTIFIER_LEN: usize = 16 * 1024;
/// Cap on elements in an identifier.
pub const MAX_QUERY_ELEMENTS: usize = 64;
/// Cap on values in a UID list (what a full-length identifier can hold of
/// 64-character UIDs).
pub const MAX_UID_LIST: usize = MAX_IDENTIFIER_LEN / (MAX_UID_LEN + 1);
/// Cap on matches one C-FIND returns.  Equal to the volume's file limit, so
/// a query is never cut short by it (it was 64 until 2026-12-23, held in RAM
/// whole; the matches now leave in groups while the search runs).
pub const MAX_FIND_RESULTS: usize = 4096;

/// Why an identifier was refused.  Fieldless: the identifier is PHI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryRefusal {
    /// Not a parseable Implicit VR Little Endian data set, a repeated
    /// element, too many elements, or too long.
    Malformed,
    /// (0008,0052) Query/Retrieve Level is missing.
    NoLevel,
    /// The level is not STUDY, SERIES or IMAGE (Study Root has no PATIENT
    /// level).
    BadLevel,
    /// A C-GET without the UID its level needs.
    NoUniqueKey,
    /// A key below the query level carries a value.
    KeyBelowLevel,
    /// An attribute this SCP cannot match carries a value (also every
    /// sequence).
    UnsupportedKey,
    /// A supported key with an unsupported matching form.
    UnsupportedMatch,
    /// Allocation failed.
    OutOfMemory,
}

impl QueryRefusal {
    /// DIMSE status for the final C-FIND-RSP.
    #[must_use]
    pub fn status(self) -> u16 {
        match self {
            Self::Malformed => STATUS_UNABLE_TO_PROCESS,
            Self::NoLevel | Self::BadLevel | Self::KeyBelowLevel | Self::NoUniqueKey => {
                STATUS_IDENTIFIER_MISMATCH
            }
            Self::UnsupportedKey => STATUS_UNSUPPORTED_KEY,
            Self::UnsupportedMatch => STATUS_UNSUPPORTED_MATCH,
            Self::OutOfMemory => STATUS_OUT_OF_RESOURCES,
        }
    }

    /// Static, content-free text for the log and the (0000,0902) Error
    /// Comment.
    #[must_use]
    pub fn reason(self) -> &'static str {
        match self {
            Self::Malformed => "identifier-malformed",
            Self::NoLevel => "query-level-missing",
            Self::BadLevel => "query-level-unsupported",
            Self::NoUniqueKey => "unique-key-missing",
            Self::KeyBelowLevel => "key-below-query-level",
            Self::UnsupportedKey => "matching-key-unsupported",
            Self::UnsupportedMatch => "matching-form-unsupported",
            Self::OutOfMemory => "out-of-resources",
        }
    }
}

impl From<FileError> for QueryRefusal {
    fn from(e: FileError) -> Self {
        match e {
            FileError::OutOfMemory => Self::OutOfMemory,
            _ => Self::Malformed,
        }
    }
}

/// One matching rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    /// Empty value: matches everything, the attribute is returned.
    Universal,
    /// Single value (bytes equal after padding is stripped).
    Exact(Vec<u8>),
    /// `*` (any run) and `?` (any one byte).
    Wild(Vec<u8>),
    /// UID list: any of the values.
    UidList(Vec<Vec<u8>>),
    /// DA range, both ends inclusive; `None` = open.
    DateRange(Option<[u8; 8]>, Option<[u8; 8]>),
    /// IS compared as an integer.
    Number(i64),
}

/// One requested key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryKey {
    pub key: Key,
    pub rule: Match,
}

/// A parsed C-FIND identifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub level: Level,
    /// Requested keys at or above the level, ascending by tag.
    pub keys: Vec<QueryKey>,
}

fn is_date(v: &[u8]) -> Option<[u8; 8]> {
    if v.len() != 8 || !v.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let month = (v[4] - b'0') * 10 + (v[5] - b'0');
    let day = (v[6] - b'0') * 10 + (v[7] - b'0');
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let mut d = [0u8; 8];
    d.copy_from_slice(v);
    Some(d)
}

/// DICOM IS: optional sign, digits, at most 12 characters.
fn parse_is(v: &[u8]) -> Option<i64> {
    let v = trim_value(v);
    if v.is_empty() || v.len() > 12 {
        return None;
    }
    let (neg, digits) = match v[0] {
        b'-' => (true, &v[1..]),
        b'+' => (false, &v[1..]),
        _ => (false, v),
    };
    if digits.is_empty() {
        return None;
    }
    let mut n: i64 = 0;
    for &c in digits {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(i64::from(c - b'0'))?;
    }
    Some(if neg { -n } else { n })
}

fn strip_carets(mut v: &[u8]) -> &[u8] {
    while let Some((&b'^', rest)) = v.split_last() {
        v = rest;
    }
    v
}

fn rule_for(kind: Kind, v: &[u8]) -> Result<Match, QueryRefusal> {
    if v.is_empty() {
        return Ok(Match::Universal);
    }
    let has = |c: u8| v.contains(&c);
    match kind {
        Kind::Uid => {
            // PS3.4 §C.2.2.2: wildcards are never applied to UIDs.
            if has(b'\\') {
                let mut list: Vec<Vec<u8>> = Vec::new();
                for part in v.split(|&c| c == b'\\') {
                    let part = trim_value(part);
                    if !uid_ok(part) || list.len() >= MAX_UID_LIST {
                        return Err(QueryRefusal::UnsupportedMatch);
                    }
                    list.try_reserve(1).map_err(|_| QueryRefusal::OutOfMemory)?;
                    list.push(copy_vec(part)?);
                }
                Ok(Match::UidList(list))
            } else if uid_ok(v) {
                Ok(Match::Exact(copy_vec(v)?))
            } else {
                Err(QueryRefusal::UnsupportedMatch)
            }
        }
        Kind::Date => {
            if let Some(dash) = v.iter().position(|&c| c == b'-') {
                let (a, b) = (&v[..dash], &v[dash + 1..]);
                let from = if a.is_empty() {
                    None
                } else {
                    Some(is_date(a).ok_or(QueryRefusal::UnsupportedMatch)?)
                };
                let to = if b.is_empty() {
                    None
                } else {
                    Some(is_date(b).ok_or(QueryRefusal::UnsupportedMatch)?)
                };
                if from.is_none() && to.is_none() {
                    return Err(QueryRefusal::UnsupportedMatch);
                }
                if let (Some(f), Some(t)) = (from, to) {
                    if f > t {
                        return Err(QueryRefusal::UnsupportedMatch);
                    }
                }
                Ok(Match::DateRange(from, to))
            } else {
                let d = is_date(v).ok_or(QueryRefusal::UnsupportedMatch)?;
                Ok(Match::DateRange(Some(d), Some(d)))
            }
        }
        // TM matching needs range and partial-precision rules this SCP does
        // not implement; an empty StudyTime is still returned.
        Kind::Time => Err(QueryRefusal::UnsupportedMatch),
        Kind::Text | Kind::Name => {
            if has(b'\\') {
                return Err(QueryRefusal::UnsupportedMatch);
            }
            let v = if kind == Kind::Name {
                strip_carets(v)
            } else {
                v
            };
            if v.is_empty() {
                // A name of only component delimiters: nothing to match on.
                return Ok(Match::Universal);
            }
            if has(b'*') || has(b'?') {
                Ok(Match::Wild(copy_vec(v)?))
            } else {
                Ok(Match::Exact(copy_vec(v)?))
            }
        }
        Kind::Number => parse_is(v)
            .map(Match::Number)
            .ok_or(QueryRefusal::UnsupportedMatch),
    }
}

/// Parse a C-FIND identifier (Implicit VR Little Endian).
///
/// What is accepted, per element:
///   - group lengths `(gggg,0000)` and (0008,0005) Specific Character Set:
///     read past (matching is on bytes, see `Collector`);
///   - (0008,0052) Query/Retrieve Level: required, STUDY / SERIES / IMAGE;
///   - a supported key (`KEYS`) at or above the level: its matching rule;
///   - a supported key below the level: dropped when empty, refused with a
///     value;
///   - anything else: ignored when empty (an optional key this SCP does not
///     support), REFUSED when it carries a value or is a sequence.
pub fn parse_query(identifier: &[u8]) -> Result<Query, QueryRefusal> {
    if identifier.len() > MAX_IDENTIFIER_LEN {
        return Err(QueryRefusal::Malformed);
    }
    let mut level: Option<Level> = None;
    // (definition, trimmed value) in arrival order; rules are made once the
    // level is known, because (0008,0052) sorts after the group 0008 keys.
    let mut raw: Vec<(&'static KeyDef, &[u8])> = Vec::new();
    let mut w = Walker::new(identifier, 0);
    let mut count = 0usize;
    while let Some(e) = w.next_elem()? {
        count += 1;
        if count > MAX_QUERY_ELEMENTS {
            return Err(QueryRefusal::Malformed);
        }
        if e.undefined {
            return Err(QueryRefusal::UnsupportedKey);
        }
        let start = usize::try_from(e.value_off).map_err(|_| QueryRefusal::Malformed)?;
        let val = identifier
            .get(start..start.saturating_add(e.len as usize))
            .ok_or(QueryRefusal::Malformed)?;
        let v = trim_value(val);
        if e.tag.trailing_zeros() >= 16 || e.tag == TAG_CHARSET {
            continue;
        }
        if e.tag == TAG_QR_LEVEL {
            if level.is_some() {
                return Err(QueryRefusal::Malformed);
            }
            level = Some(match v {
                b"STUDY" => Level::Study,
                b"SERIES" => Level::Series,
                b"IMAGE" => Level::Image,
                _ => return Err(QueryRefusal::BadLevel),
            });
            continue;
        }
        let Some(def) = key_def(e.tag) else {
            if v.is_empty() {
                continue;
            }
            return Err(QueryRefusal::UnsupportedKey);
        };
        // A UID list may fill the identifier; it is bounded by MAX_UID_LIST.
        if (v.len() > MAX_KEY_VALUE && def.kind != Kind::Uid)
            || raw.iter().any(|(d, _)| d.tag == def.tag)
        {
            return Err(QueryRefusal::Malformed);
        }
        raw.try_reserve(1).map_err(|_| QueryRefusal::OutOfMemory)?;
        raw.push((def, v));
    }
    let level = level.ok_or(QueryRefusal::NoLevel)?;
    let mut keys: Vec<QueryKey> = Vec::new();
    keys.try_reserve_exact(raw.len())
        .map_err(|_| QueryRefusal::OutOfMemory)?;
    for (def, v) in raw {
        if def.level > level {
            if v.is_empty() {
                continue;
            }
            return Err(QueryRefusal::KeyBelowLevel);
        }
        keys.push(QueryKey {
            key: def.key,
            rule: rule_for(def.kind, v)?,
        });
    }
    keys.sort_unstable_by_key(|k| KEYS[k.key as usize].tag);
    Ok(Query { level, keys })
}

/// Parse a C-GET identifier (PS3.4 §C.4.3.1.3, hierarchical retrieval).
///
/// The level's UID is required as one value or a list, the UIDs above it as
/// one value each.  Any other matching key with a value is refused: ignoring
/// it would send MORE than was asked for.
pub fn parse_retrieve(identifier: &[u8]) -> Result<Query, QueryRefusal> {
    let q = parse_query(identifier)?;
    let uid_keys = [
        Key::StudyInstanceUid,
        Key::SeriesInstanceUid,
        Key::SopInstanceUid,
    ];
    let wanted = &uid_keys[..=q.level as usize];
    for (i, key) in wanted.iter().enumerate() {
        let rule = q.keys.iter().find(|k| k.key == *key).map(|k| &k.rule);
        match rule {
            Some(Match::Exact(_)) => {}
            Some(Match::UidList(_)) if i == q.level as usize => {}
            None | Some(Match::Universal) => return Err(QueryRefusal::NoUniqueKey),
            Some(_) => return Err(QueryRefusal::UnsupportedMatch),
        }
    }
    if q.keys
        .iter()
        .any(|k| !wanted.contains(&k.key) && k.rule != Match::Universal)
    {
        return Err(QueryRefusal::UnsupportedKey);
    }
    Ok(q)
}

/// Final C-GET status (PS3.4 Table C.4-3): Success, Warning when some
/// sub-operations failed, "unable to perform sub-operations" when all did.
#[must_use]
pub fn retrieve_status(completed: u16, failed: u16, warning: u16) -> u16 {
    if failed == 0 && warning == 0 {
        0x0000
    } else if completed == 0 && warning == 0 {
        STATUS_NO_SUB_OPERATION
    } else {
        STATUS_SUB_OPERATIONS_WARNING
    }
}

/// Failed SOP Instance UID List (0008,0058) as an Implicit VR identifier.
pub fn failed_uid_list(uids: &[Vec<u8>]) -> Result<Vec<u8>, FileError> {
    let mut value: Vec<u8> = Vec::new();
    value
        .try_reserve(uids.iter().map(|u| u.len() + 1).sum())
        .map_err(|_| FileError::OutOfMemory)?;
    for (i, uid) in uids.iter().enumerate() {
        if i > 0 {
            value.push(b'\\');
        }
        value.extend_from_slice(uid);
    }
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve(value.len() + 9)
        .map_err(|_| FileError::OutOfMemory)?;
    push_implicit(&mut out, 0x0008_0058, &value, 0);
    Ok(out)
}

/// `*` / `?` match, iterative with one backtrack point (the classic
/// two-pointer glob): O(pattern × text) worst case on inputs both capped at
/// `MAX_KEY_VALUE`.
fn wild_match(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, t));
            p += 1;
        } else if let Some((sp, st)) = star {
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

fn rule_matches(key: Key, rule: &Match, stored: &[u8]) -> bool {
    let stored = if KEYS[key as usize].kind == Kind::Name {
        strip_carets(stored)
    } else {
        stored
    };
    match rule {
        Match::Universal => true,
        Match::Exact(v) => stored == v.as_slice(),
        Match::Wild(p) => wild_match(p, stored),
        Match::UidList(list) => list.iter().any(|v| stored == v.as_slice()),
        Match::DateRange(from, to) => {
            // A stored date that is not YYYYMMDD cannot be ordered: no match.
            let Some(d) = is_date(stored) else {
                return false;
            };
            from.is_none_or(|f| d >= f) && to.is_none_or(|t| d <= t)
        }
        Match::Number(n) => parse_is(stored) == Some(*n),
    }
}

/// True when the object satisfies every key of the query.
#[must_use]
pub fn query_matches(q: &Query, obj: &ObjectKeys) -> bool {
    q.keys
        .iter()
        .all(|k| rule_matches(k.key, &k.rule, obj.get(k.key)))
}

fn push_implicit(out: &mut Vec<u8>, tag: u32, value: &[u8], pad: u8) {
    let odd = value.len() & 1;
    out.extend_from_slice(&((tag >> 16) as u16).to_le_bytes());
    out.extend_from_slice(&((tag & 0xFFFF) as u16).to_le_bytes());
    out.extend_from_slice(&len32(value.len() + odd).to_le_bytes());
    out.extend_from_slice(value);
    if odd != 0 {
        out.push(pad);
    }
}

/// Encode one C-FIND response identifier (Implicit VR Little Endian,
/// ascending tags): the object's character set when it has one, every
/// requested key with the object's value, the level, and the Retrieve AE
/// Title (PS3.4 §C.4.1.1.3.2 requires it in every pending response).
fn encode_match(q: &Query, obj: &ObjectKeys, retrieve_ae: &[u8]) -> Result<Vec<u8>, FileError> {
    let level: &[u8] = match q.level {
        Level::Study => b"STUDY",
        Level::Series => b"SERIES",
        Level::Image => b"IMAGE",
    };
    let mut cap = 3 * 8 + obj.charset.len() + level.len() + retrieve_ae.len() + 3;
    for k in &q.keys {
        cap += 8 + obj.get(k.key).len() + 1;
    }
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(cap)
        .map_err(|_| FileError::OutOfMemory)?;
    if !obj.charset.is_empty() {
        push_implicit(&mut out, TAG_CHARSET, &obj.charset, b' ');
    }
    let mut fixed_done = false;
    for k in &q.keys {
        let def = &KEYS[k.key as usize];
        if !fixed_done && def.tag > TAG_RETRIEVE_AE {
            push_implicit(&mut out, TAG_QR_LEVEL, level, b' ');
            push_implicit(&mut out, TAG_RETRIEVE_AE, retrieve_ae, b' ');
            fixed_done = true;
        }
        let pad = if def.kind == Kind::Uid { 0x00 } else { b' ' };
        push_implicit(&mut out, def.tag, obj.get(k.key), pad);
    }
    if !fixed_done {
        push_implicit(&mut out, TAG_QR_LEVEL, level, b' ');
        push_implicit(&mut out, TAG_RETRIEVE_AE, retrieve_ae, b' ');
    }
    Ok(out)
}

/// Collects the matches of one C-FIND while the SCP feeds it stored
/// objects one at a time.
///
/// One response per ENTITY of the query level: a study (Study Instance
/// UID), a series (study + series UID) or an image (SOP Instance UID); the
/// attribute values come from the first matching object of the entity.  An
/// object without the level's UID is not a member of any entity and is
/// skipped.  When an allocation fails, or past `MAX_FIND_RESULTS` entities,
/// the collector latches `overflow` and the SCP ends the query with a
/// FAILURE status: matches already sent are then known to be incomplete.
///
/// Matching is on BYTES: no character-set conversion and no case folding
/// (PS3.4 §C.2.2.2 allows case-sensitive matching).  Each response carries
/// the stored object's own (0008,0005) so its values can be read.
pub struct Collector {
    query: Query,
    seen: Vec<Vec<u8>>,
    results: Vec<Vec<u8>>,
    overflow: bool,
}

impl Collector {
    #[must_use]
    pub fn new(query: Query) -> Self {
        Self {
            query,
            seen: Vec::new(),
            results: Vec::new(),
            overflow: false,
        }
    }

    /// The query being collected.
    #[must_use]
    pub fn query(&self) -> &Query {
        &self.query
    }

    fn entity_id(&self, obj: &ObjectKeys) -> Option<Vec<u8>> {
        let study = obj.get(Key::StudyInstanceUid);
        let series = obj.get(Key::SeriesInstanceUid);
        let image = obj.get(Key::SopInstanceUid);
        let parts: &[&[u8]] = match self.query.level {
            Level::Study => &[study],
            Level::Series => &[study, series],
            Level::Image => &[image],
        };
        if parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        let mut id: Vec<u8> = Vec::new();
        id.try_reserve_exact(parts.iter().map(|p| p.len() + 1).sum())
            .ok()?;
        for p in parts {
            id.extend_from_slice(p);
            // UIDs are [0-9.] in conformant objects; the separator keeps
            // (a, bc) and (ab, c) apart.
            id.push(b'\\');
        }
        Some(id)
    }

    /// Offer one stored object.  `retrieve_ae` is this SCP's AE title as
    /// the association called it.
    pub fn offer(&mut self, obj: &ObjectKeys, retrieve_ae: &[u8]) {
        if self.overflow || !query_matches(&self.query, obj) {
            return;
        }
        let Some(id) = self.entity_id(obj) else {
            return;
        };
        if self.seen.contains(&id) {
            return;
        }
        if self.seen.len() >= MAX_FIND_RESULTS {
            self.fail();
            return;
        }
        let Ok(encoded) = encode_match(&self.query, obj, retrieve_ae) else {
            self.fail();
            return;
        };
        if self.seen.try_reserve(1).is_err() || self.results.try_reserve(1).is_err() {
            self.fail();
            return;
        }
        self.seen.push(id);
        self.results.push(encoded);
    }

    /// Latch Out of Resources and drop what was collected (the values are
    /// PHI; nothing of a refused query stays in RAM).
    pub fn fail(&mut self) {
        self.overflow = true;
        self.seen = Vec::new();
        self.results = Vec::new();
    }

    /// More matches than `MAX_FIND_RESULTS`, or an allocation failed.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflow
    }

    /// Take the matches collected so far; the search goes on, and an entity
    /// already taken is not reported again.
    pub fn take_results(&mut self) -> Vec<Vec<u8>> {
        core::mem::take(&mut self.results)
    }

    /// Entities matched so far, taken or not.
    #[must_use]
    pub fn matched(&self) -> usize {
        self.seen.len()
    }

    /// Encoded response identifiers, in the order objects were offered.
    #[must_use]
    pub fn results(&self) -> &[Vec<u8>] {
        &self.results
    }
}

// ─── Image decode ───────────────────────────────────────────────────────────

/// Largest Rows / Columns `decode_image` accepts (same bound as
/// `medimg::MAX_IMAGE_WIDTH`).
pub const MAX_IMAGE_DIM: u16 = 4096;

/// Why an object was not decoded.  `code()` is stable: scripts and support
/// can rely on it.  Fieldless — the file is PHI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecodeError {
    /// DC01: not a Part 10 file (no preamble / `DICM` / usable group 0002).
    NotPart10,
    /// DC02: transfer syntax is not Implicit or Explicit VR Little Endian
    /// or JPEG Baseline — JPEG-LS, JPEG 2000, RLE, the other JPEG
    /// processes, deflate and big endian.  Also JPEG Baseline when the
    /// caller has no JPEG decoder.
    TransferSyntax,
    /// DC03: the data set structure is damaged.
    Malformed,
    /// DC04: a required image attribute is missing or has the wrong length.
    MissingAttribute,
    /// DC05: Samples per Pixel / Photometric Interpretation / Planar
    /// Configuration combination is not MONOCHROME1, MONOCHROME2 or RGB
    /// (PALETTE COLOR and the YBR forms are refused).
    Photometric,
    /// DC06: bit depth is not 8 or 16 allocated (RGB: 8 only), Bits Stored
    /// / High Bit do not describe low-aligned samples, or the samples are
    /// signed.
    BitDepth,
    /// DC07: more than one frame.
    MultiFrame,
    /// DC08: Rows or Columns is 0 or above `MAX_IMAGE_DIM`.
    Dimensions,
    /// DC09: pixel data is missing, encapsulated (undefined length) or not
    /// exactly rows × columns × samples × bytes long.
    PixelData,
    /// DC10: allocation failed.
    OutOfMemory,
    /// DC11: more than `MAX_ELEMENTS` elements before pixel data.
    TooManyElements,
    /// DC12: the compressed frame did not decode - JPEG (not baseline or
    /// not the lossless form this leaf reads, restart
    /// markers, damaged) or its size is not Rows x Columns.
    Compressed,
}

impl DecodeError {
    /// Stable refusal code.
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::NotPart10 => "DC01",
            Self::TransferSyntax => "DC02",
            Self::Malformed => "DC03",
            Self::MissingAttribute => "DC04",
            Self::Photometric => "DC05",
            Self::BitDepth => "DC06",
            Self::MultiFrame => "DC07",
            Self::Dimensions => "DC08",
            Self::PixelData => "DC09",
            Self::OutOfMemory => "DC10",
            Self::TooManyElements => "DC11",
            Self::Compressed => "DC12",
        }
    }
}

impl From<FileError> for DecodeError {
    fn from(e: FileError) -> Self {
        match e {
            FileError::NotPart10
            | FileError::BadMeta
            | FileError::MetaTooLong
            | FileError::BadUid => Self::NotPart10,
            FileError::Truncated | FileError::Malformed | FileError::KeyTooLong => Self::Malformed,
            FileError::TooManyElements => Self::TooManyElements,
            FileError::OutOfMemory => Self::OutOfMemory,
        }
    }
}

/// A decoded image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    /// Columns.
    pub width: u16,
    /// Rows.
    pub height: u16,
    /// 1 (grayscale) or 3 (RGB).
    pub channels: u8,
    /// Bits per sample in `pixels`: 8 or 16.
    pub bits: u8,
    /// Significant bits per sample (Bits Stored).
    pub bits_stored: u8,
    /// Row-major samples.  Grayscale 8-bit: one byte per pixel.  Grayscale
    /// 16-bit: two bytes per pixel, little endian.  RGB: `R G B` per pixel
    /// (Planar Configuration 1 is re-interleaved).  Grayscale is always
    /// "larger = brighter": MONOCHROME1 is inverted within Bits Stored.
    pub pixels: Vec<u8>,
}

#[derive(Default)]
struct ImageAttrs {
    samples: Option<u16>,
    photometric: [u8; 16],
    photometric_len: usize,
    planar: Option<u16>,
    frames: Option<i64>,
    rows: Option<u16>,
    cols: Option<u16>,
    bits_alloc: Option<u16>,
    bits_stored: Option<u16>,
    high_bit: Option<u16>,
    pixel_repr: Option<u16>,
    pixel: Option<Elem>,
}

/// Read a US (unsigned short) image attribute.
fn read_us(w: &mut Walker<&[u8]>, e: &Elem) -> Result<u16, DecodeError> {
    if e.len != 2 {
        return Err(DecodeError::MissingAttribute);
    }
    let mut b = [0u8; 2];
    let v = w.read_value(e, &mut b)?;
    Ok(u16::from_le_bytes([v[0], v[1]]))
}

/// How the stored samples are laid out.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Gray8,
    Gray16,
    RgbInterleaved,
    RgbPlanar,
}

/// Copy `src` (exactly one frame, length already checked) into the
/// `DecodedImage::pixels` form.
fn convert_pixels(
    src: &[u8],
    n_pixels: usize,
    layout: Layout,
    bits_stored: u16,
    invert: bool,
) -> Result<Vec<u8>, DecodeError> {
    let mut pixels: Vec<u8> = Vec::new();
    pixels
        .try_reserve_exact(src.len())
        .map_err(|_| DecodeError::OutOfMemory)?;
    let max: u16 = if bits_stored >= 16 {
        u16::MAX
    } else {
        (1u16 << bits_stored) - 1
    };
    match layout {
        Layout::RgbInterleaved => pixels.extend_from_slice(src),
        Layout::RgbPlanar => {
            // R plane, G plane, B plane → R G B per pixel.
            let (red, rest) = src.split_at(n_pixels.min(src.len()));
            let (green, blue) = rest.split_at(n_pixels.min(rest.len()));
            for ((r, g), b) in red.iter().zip(green).zip(blue) {
                pixels.push(*r);
                pixels.push(*g);
                pixels.push(*b);
            }
        }
        Layout::Gray8 => {
            // Bits Stored ≤ 8 here, so the mask fits a byte.
            let max = low8(max);
            for &sample in src {
                // Bits above Bits Stored are not sample data (old overlays).
                let v = sample & max;
                pixels.push(if invert { max - v } else { v });
            }
        }
        Layout::Gray16 => {
            for pair in src.chunks_exact(2) {
                let v = u16::from_le_bytes([pair[0], pair[1]]) & max;
                let v = if invert { max - v } else { v };
                pixels.extend_from_slice(&v.to_le_bytes());
            }
        }
    }
    Ok(pixels)
}

/// Collect the group 0028 attributes and the pixel-data element.
fn read_image_attrs(
    file: &[u8],
    dataset_off: u64,
    encoding: Encoding,
) -> Result<ImageAttrs, DecodeError> {
    let mut attrs = ImageAttrs::default();
    let mut walker = Walker::with_encoding(file, dataset_off, encoding);
    let mut buf = [0u8; 16];
    while let Some(elem) = walker.next_elem()? {
        if elem.tag == TAG_PIXEL_DATA {
            attrs.pixel = Some(elem);
            break;
        }
        if elem.tag > TAG_PIXEL_DATA {
            break;
        }
        if elem.undefined || (elem.tag >> 16) != 0x0028 {
            continue;
        }
        match elem.tag & 0xFFFF {
            0x0002 => attrs.samples = Some(read_us(&mut walker, &elem)?),
            0x0004 => {
                if elem.len as usize > attrs.photometric.len() {
                    return Err(DecodeError::Photometric);
                }
                let v = trim_value(walker.read_value(&elem, &mut buf)?);
                attrs.photometric[..v.len()].copy_from_slice(v);
                attrs.photometric_len = v.len();
            }
            0x0006 => attrs.planar = Some(read_us(&mut walker, &elem)?),
            0x0008 => {
                if elem.len as usize > buf.len() {
                    return Err(DecodeError::MultiFrame);
                }
                let v = walker.read_value(&elem, &mut buf)?;
                attrs.frames = Some(parse_is(v).ok_or(DecodeError::MultiFrame)?);
            }
            0x0010 => attrs.rows = Some(read_us(&mut walker, &elem)?),
            0x0011 => attrs.cols = Some(read_us(&mut walker, &elem)?),
            0x0100 => attrs.bits_alloc = Some(read_us(&mut walker, &elem)?),
            0x0101 => attrs.bits_stored = Some(read_us(&mut walker, &elem)?),
            0x0102 => attrs.high_bit = Some(read_us(&mut walker, &elem)?),
            0x0103 => attrs.pixel_repr = Some(read_us(&mut walker, &elem)?),
            _ => {}
        }
    }
    Ok(attrs)
}

/// A baseline JPEG decoder: the stream in, `(RGB888 pixels, width,
/// height)` out, `None` when it does not decode whole.  Passed in so this
/// leaf stays free of the kernel's decoder (`kernel::jpeg::decode_whole`,
/// never `decode`, which gives a partly black picture for a cut stream).
pub type JpegDecoder<'a> = &'a dyn Fn(&[u8]) -> Option<(Vec<u8>, usize, usize)>;

/// Cap on the JPEG stream of one frame (the fragments joined).
pub const MAX_JPEG_STREAM: usize = 32 * 1024 * 1024;

/// Join the fragments of encapsulated pixel data that starts at `off`
/// (PS3.5 A.4): a Basic Offset Table item (skipped; one frame needs none),
/// then one item per fragment, then the Sequence Delimitation Item.
fn join_fragments(file: &[u8], off: u64) -> Result<Vec<u8>, DecodeError> {
    let mut pos = usize::try_from(off).map_err(|_| DecodeError::PixelData)?;
    let mut out: Vec<u8> = Vec::new();
    let mut index = 0usize;
    loop {
        let h = file
            .get(pos..pos.saturating_add(8))
            .ok_or(DecodeError::PixelData)?;
        let tag = (u32::from(u16::from_le_bytes([h[0], h[1]])) << 16)
            | u32::from(u16::from_le_bytes([h[2], h[3]]));
        let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
        pos += 8;
        match tag {
            TAG_SEQ_DELIM => break,
            TAG_ITEM => {
                let body = file
                    .get(pos..pos.saturating_add(len))
                    .ok_or(DecodeError::PixelData)?;
                // Item 0 is the offset table.
                if index > 0 {
                    if out.len().saturating_add(len) > MAX_JPEG_STREAM {
                        return Err(DecodeError::PixelData);
                    }
                    out.try_reserve(len).map_err(|_| DecodeError::OutOfMemory)?;
                    out.extend_from_slice(body);
                }
                index += 1;
                if index > MAX_ELEMENTS {
                    return Err(DecodeError::TooManyElements);
                }
                pos += len;
            }
            _ => return Err(DecodeError::PixelData),
        }
    }
    if out.is_empty() {
        return Err(DecodeError::PixelData);
    }
    Ok(out)
}

// ── RLE Lossless (PS3.5 Annex G) ────────────────────────────────────────────

/// Decode one RLE frame into `segments` byte planes of `n_pixels` bytes
/// each, concatenated in segment order.  The header is 16 little-endian
/// u32: the segment count, then 15 offsets from the start of the frame.
/// Each segment is `PackBits`: a control byte `n` of 0..=127 copies the next
/// `n + 1` bytes, 129..=255 repeats the next byte `257 - n` times, 128 does
/// nothing.  A segment that ends short, or a count that is not the one the
/// image attributes call for, is a refusal - a short plane would be a
/// picture with invented rows.
fn rle_frame(frame: &[u8], segments: usize, n_pixels: usize) -> Result<Vec<u8>, DecodeError> {
    let bad = DecodeError::Compressed;
    let word = |i: usize| le32(frame, i * 4).map(|v| v as usize);
    if word(0).ok_or(bad)? != segments || segments == 0 || segments > 15 {
        return Err(bad);
    }
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(segments * n_pixels)
        .map_err(|_| DecodeError::OutOfMemory)?;
    for seg in 0..segments {
        let start = word(1 + seg).ok_or(bad)?;
        let end = if seg + 1 < segments {
            word(2 + seg).ok_or(bad)?
        } else {
            frame.len()
        };
        if start < 64 || end < start {
            return Err(bad);
        }
        let src = frame.get(start..end).ok_or(bad)?;
        let want = out.len() + n_pixels;
        let mut i = 0usize;
        while out.len() < want {
            let n = *src.get(i).ok_or(bad)?;
            i += 1;
            let room = want - out.len();
            if n < 128 {
                let run = usize::from(n) + 1;
                let lit = src.get(i..i + run).ok_or(bad)?;
                if run > room {
                    return Err(bad);
                }
                out.extend_from_slice(lit);
                i += run;
            } else if n > 128 {
                let run = 257 - usize::from(n);
                let v = *src.get(i).ok_or(bad)?;
                if run > room {
                    return Err(bad);
                }
                out.resize(out.len() + run, v);
                i += 1;
            }
        }
    }
    Ok(out)
}

// ── Lossless JPEG (ITU-T T.81 Annex H; Huffman, one interleaved scan) ───────

/// One decoded lossless-JPEG frame: `components` samples per pixel,
/// interleaved, each a 16-bit value.
struct LosslessFrame {
    width: usize,
    height: usize,
    components: usize,
    precision: u8,
    samples: Vec<u16>,
}

#[derive(Clone, Copy)]
struct HuffTable {
    /// Number of codes of each length 1..=16.
    counts: [u8; 16],
    /// SSSS categories (0..=16) in code order.
    values: [u8; 17],
    present: bool,
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    bits: u8,
}

impl BitReader<'_> {
    /// One bit, MSB first.  `FF 00` is a stuffed `FF`; any other marker
    /// ends the entropy-coded data (reading past it is a refusal).
    fn bit(&mut self) -> Option<u32> {
        if self.bits == 0 {
            let b = *self.data.get(self.pos)?;
            if b == 0xFF {
                if *self.data.get(self.pos + 1)? != 0 {
                    return None;
                }
                self.pos += 2;
            } else {
                self.pos += 1;
            }
            self.acc = u32::from(b);
            self.bits = 8;
        }
        self.bits -= 1;
        Some((self.acc >> self.bits) & 1)
    }

    fn take(&mut self, n: u8) -> Option<u32> {
        let mut v = 0u32;
        for _ in 0..n {
            v = (v << 1) | self.bit()?;
        }
        Some(v)
    }

    /// Canonical Huffman decode (T.81 F.2.2.3), one bit at a time.
    fn category(&mut self, t: &HuffTable) -> Option<u8> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0usize;
        for len in 0..16 {
            code = (code << 1) | self.bit()?;
            let count = u32::from(t.counts[len]);
            if code < first + count {
                return t.values.get(index + (code - first) as usize).copied();
            }
            index += count as usize;
            first = (first + count) << 1;
        }
        None
    }

    /// The difference of one sample (T.81 H.1.2.2).
    fn difference(&mut self, t: &HuffTable) -> Option<i32> {
        let ssss = self.category(t)?;
        Some(match ssss {
            0 => 0,
            16 => 32768,
            1..=15 => {
                let raw = self.take(ssss)? as i32;
                if raw < (1 << (ssss - 1)) {
                    raw - (1 << ssss) + 1
                } else {
                    raw
                }
            }
            _ => return None,
        })
    }

    /// Skip to the byte boundary and take an `RSTn` marker.
    fn restart(&mut self) -> Option<()> {
        self.bits = 0;
        let m = self.data.get(self.pos..self.pos + 2)?;
        if m[0] != 0xFF || !(0xD0..=0xD7).contains(&m[1]) {
            return None;
        }
        self.pos += 2;
        Some(())
    }
}

/// Decode a lossless JPEG stream (SOF3): 2..=16 bit precision, one or
/// three components without subsampling, all in ONE interleaved scan,
/// Huffman coded, predictors 1..=7, point transform, restart intervals
/// that fall on a line start.  Hierarchical, arithmetic-coded, multi-scan
/// and subsampled streams are `None`.
///
/// Verified against GDCM-written files (`tests/fixtures/dicom/`), which use
/// predictor 1 for both transfer syntaxes; predictors 2..=7, the point
/// transform and restart intervals follow T.81 Annex H but no independent
/// file exercises them - UNVERIFIED until one does.
///
/// `want` = (columns, rows, components) of the DICOM data set.  A frame
/// header that says anything else is refused AT SOF3, before the sample
/// buffer is sized from it: the stream's own 16-bit dimensions could ask
/// for gigabytes (security review 2026-12-13).
fn lossless_jpeg(stream: &[u8], want: (usize, usize, usize)) -> Option<LosslessFrame> {
    let be16 = |at: usize| -> Option<usize> {
        let b = stream.get(at..at + 2)?;
        Some(usize::from(u16::from_be_bytes([b[0], b[1]])))
    };
    if stream.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut tables = [HuffTable {
        counts: [0; 16],
        values: [0; 17],
        present: false,
    }; 4];
    // (component id, table) in frame order; filled by SOF3.
    let mut comp_ids = [0u8; 3];
    let (mut width, mut height, mut ncomp, mut precision) = (0usize, 0usize, 0usize, 0u8);
    let mut restart_interval = 0usize;
    let mut pos = 2usize;
    loop {
        if *stream.get(pos)? != 0xFF {
            return None;
        }
        let marker = *stream.get(pos + 1)?;
        if marker == 0xFF {
            pos += 1; // fill byte
            continue;
        }
        let len = be16(pos + 2)?;
        let seg = stream.get(pos + 4..pos + 2 + len)?;
        match marker {
            0xC3 => {
                if ncomp != 0 {
                    return None;
                }
                precision = *seg.first()?;
                height = be16(pos + 5)?;
                width = be16(pos + 7)?;
                ncomp = usize::from(*seg.get(5)?);
                if !(2..=16).contains(&precision)
                    || !(ncomp == 1 || ncomp == 3)
                    || width == 0
                    || height == 0
                    || seg.len() != 6 + 3 * ncomp
                    || (width, height, ncomp) != want
                {
                    return None;
                }
                for c in 0..ncomp {
                    let d = seg.get(6 + 3 * c..9 + 3 * c)?;
                    if d[1] != 0x11 {
                        return None; // subsampled
                    }
                    comp_ids[c] = d[0];
                }
            }
            0xC4 => {
                let mut at = 0usize;
                while at < seg.len() {
                    let tc_th = *seg.get(at)?;
                    let t = tables.get_mut(usize::from(tc_th & 0x0F))?;
                    if tc_th >> 4 != 0 {
                        return None; // AC table: not a lossless stream
                    }
                    let counts = seg.get(at + 1..at + 17)?;
                    let total: usize = counts.iter().map(|&c| usize::from(c)).sum();
                    let vals = seg.get(at + 17..at + 17 + total)?;
                    if total > 17 || vals.iter().any(|&v| v > 16) {
                        return None;
                    }
                    t.counts.copy_from_slice(counts);
                    t.values = [0; 17];
                    t.values[..total].copy_from_slice(vals);
                    t.present = true;
                    at += 17 + total;
                }
            }
            0xDD => restart_interval = be16(pos + 4)?,
            0xDA => {
                if ncomp == 0 || usize::from(*seg.first()?) != ncomp || seg.len() != 4 + 2 * ncomp {
                    return None;
                }
                let mut scan_tables = [0usize; 3];
                for c in 0..ncomp {
                    let d = seg.get(1 + 2 * c..3 + 2 * c)?;
                    if d[0] != comp_ids[c] {
                        return None;
                    }
                    let t = usize::from(d[1] >> 4);
                    if !tables.get(t)?.present {
                        return None;
                    }
                    scan_tables[c] = t;
                }
                let predictor = seg[1 + 2 * ncomp];
                let pt = seg[3 + 2 * ncomp] & 0x0F;
                if !(1..=7).contains(&predictor) || pt >= precision {
                    return None;
                }
                let n = width.checked_mul(height)?.checked_mul(ncomp)?;
                let mut samples: Vec<u16> = Vec::new();
                samples.try_reserve_exact(n).ok()?;
                samples.resize(n, 0);
                let mut r = BitReader {
                    data: stream,
                    pos: pos + 2 + len,
                    acc: 0,
                    bits: 0,
                };
                let default = 1i32 << (precision - pt - 1);
                let mut first_line = true;
                let mut since_restart = 0usize;
                for y in 0..height {
                    for x in 0..width {
                        if restart_interval != 0 && since_restart == restart_interval {
                            // Prediction restarts as at the top of the
                            // image; only on a line start (H.1.1).
                            if x != 0 {
                                return None;
                            }
                            r.restart()?;
                            since_restart = 0;
                            first_line = true;
                        }
                        since_restart += 1;
                        for c in 0..ncomp {
                            let at = (y * width + x) * ncomp + c;
                            let get = |dy: usize, dx: usize| {
                                i32::from(samples[((y - dy) * width + x - dx) * ncomp + c])
                            };
                            let px = if first_line {
                                if x == 0 {
                                    default
                                } else {
                                    get(0, 1)
                                }
                            } else if x == 0 {
                                get(1, 0)
                            } else {
                                let (ra, rb, rc) = (get(0, 1), get(1, 0), get(1, 1));
                                match predictor {
                                    1 => ra,
                                    2 => rb,
                                    3 => rc,
                                    4 => ra + rb - rc,
                                    5 => ra + ((rb - rc) >> 1),
                                    6 => rb + ((ra - rc) >> 1),
                                    _ => (ra + rb) >> 1,
                                }
                            };
                            let diff = r.difference(&tables[scan_tables[c]])?;
                            // Modulo 2^16 (H.1.2.1).
                            samples[at] = ((px + diff) & 0xFFFF) as u16;
                        }
                    }
                    first_line = false;
                }
                if pt != 0 {
                    for v in &mut samples {
                        *v <<= pt;
                    }
                }
                return Some(LosslessFrame {
                    width,
                    height,
                    components: ncomp,
                    precision,
                    samples,
                });
            }
            // Another frame type (baseline, progressive, JPEG-LS, ...),
            // arithmetic conditioning, a hierarchical stream or a line
            // count sent later: not what this reads.
            0xC0..=0xC2 | 0xC5..=0xCF | 0xDC | 0xDE | 0xDF | 0xF7 | 0xD9 => return None,
            _ => {}
        }
        pos += 2 + len;
    }
}

/// The JPEG Baseline arm of [`decode_image_with`].  8 bits, one frame;
/// MONOCHROME1/2 with one sample, `YBR_FULL` / `YBR_FULL_422` with three (the
/// decoder converts YCbCr to RGB, so an RGB-in-JPEG stream, which has no
/// colour transform, is refused rather than shown with wrong colours).
/// The result is 8-bit gray or interleaved RGB - lossy, as the sender
/// stored it.
fn decode_jpeg_frame(
    file: &[u8],
    a: &ImageAttrs,
    rows: u16,
    cols: u16,
    jpeg: Option<JpegDecoder<'_>>,
) -> Result<DecodedImage, DecodeError> {
    let jpeg = jpeg.ok_or(DecodeError::TransferSyntax)?;
    let missing = DecodeError::MissingAttribute;
    let samples = a.samples.ok_or(missing)?;
    if a.photometric_len == 0 {
        return Err(missing);
    }
    let photometric = &a.photometric[..a.photometric_len];
    let (channels, invert) = match (samples, photometric) {
        (1, b"MONOCHROME2") => (1usize, false),
        (1, b"MONOCHROME1") => (1usize, true),
        (3, b"YBR_FULL_422" | b"YBR_FULL") => (3usize, false),
        _ => return Err(DecodeError::Photometric),
    };
    if a.bits_alloc.ok_or(missing)? != 8
        || a.bits_stored.ok_or(missing)? != 8
        || a.high_bit.ok_or(missing)? != 7
        || a.pixel_repr.ok_or(missing)? != 0
    {
        return Err(DecodeError::BitDepth);
    }
    let pixel = a.pixel.ok_or(DecodeError::PixelData)?;
    if !pixel.undefined {
        // Native pixel data under a compressed transfer syntax.
        return Err(DecodeError::PixelData);
    }
    let stream = join_fragments(file, pixel.value_off)?;
    let (rgb, w, h) = jpeg(&stream).ok_or(DecodeError::Compressed)?;
    let n_pixels = usize::from(rows) * usize::from(cols);
    if w != usize::from(cols) || h != usize::from(rows) || rgb.len() != n_pixels * 3 {
        return Err(DecodeError::Compressed);
    }
    let pixels = if channels == 3 {
        rgb
    } else {
        let mut g: Vec<u8> = Vec::new();
        g.try_reserve_exact(n_pixels)
            .map_err(|_| DecodeError::OutOfMemory)?;
        // A one-component stream decodes to R = G = B.
        g.extend(
            rgb.chunks_exact(3)
                .map(|p| if invert { 255 - p[0] } else { p[0] }),
        );
        g
    };
    Ok(DecodedImage {
        width: cols,
        height: rows,
        channels: low8(channels),
        bits: 8,
        bits_stored: 8,
        pixels,
    })
}

/// Decode a stored Part 10 object held whole in `file`.
///
/// Supported: Implicit or Explicit VR Little Endian with native
/// (uncompressed) pixel data, one frame, unsigned samples — MONOCHROME1 /
/// MONOCHROME2 at 8 or 16 bits allocated, and RGB at 8 bits with Planar
/// Configuration 0 or 1; the same images under RLE Lossless or lossless
/// JPEG (Process 14, both transfer syntaxes) are decoded by this leaf
/// itself.  JPEG Baseline is decoded by [`decode_image_with`] only (this
/// entry has no decoder and refuses it DC02).  Everything else is refused with a `DecodeError`; nothing is
/// guessed (a missing Photometric Interpretation is a refusal, not
/// "probably gray").  Modality LUT / VOI window are NOT applied: the
/// samples are the stored values.
pub fn decode_image(file: &[u8]) -> Result<DecodedImage, DecodeError> {
    decode_image_with(file, None)
}

/// [`decode_image`], with a JPEG decoder for JPEG Baseline objects.
pub fn decode_image_with(
    file: &[u8],
    jpeg: Option<JpegDecoder<'_>>,
) -> Result<DecodedImage, DecodeError> {
    let prefix = &file[..file.len().min(META_PREFIX_LEN)];
    let meta = parse_file_meta(prefix, file.len() as u64)?;
    let encoding = encoding_of(&meta.transfer_syntax).ok_or(DecodeError::TransferSyntax)?;
    let coding = pixel_coding(&meta.transfer_syntax);
    if coding == PixelCoding::KeptOnly {
        return Err(DecodeError::TransferSyntax);
    }

    let a = read_image_attrs(file, meta.dataset_off as u64, encoding)?;

    let missing = DecodeError::MissingAttribute;
    let rows = a.rows.ok_or(missing)?;
    let cols = a.cols.ok_or(missing)?;
    if rows == 0 || cols == 0 || rows > MAX_IMAGE_DIM || cols > MAX_IMAGE_DIM {
        return Err(DecodeError::Dimensions);
    }
    if a.frames.is_some_and(|n| n != 1) {
        return Err(DecodeError::MultiFrame);
    }
    if coding == PixelCoding::JpegBaseline {
        return decode_jpeg_frame(file, &a, rows, cols, jpeg);
    }
    let samples = a.samples.ok_or(missing)?;
    if a.photometric_len == 0 {
        return Err(missing);
    }
    let photometric = &a.photometric[..a.photometric_len];
    let bits_alloc = a.bits_alloc.ok_or(missing)?;
    let bits_stored = a.bits_stored.ok_or(missing)?;
    let high_bit = a.high_bit.ok_or(missing)?;
    let pixel_repr = a.pixel_repr.ok_or(missing)?;

    // (channels, invert, planar).  The lossless codings fix the plane
    // order themselves (RLE: one segment per plane; lossless JPEG: one
    // interleaved scan), so Planar Configuration decides only for native
    // data.  Both keep RGB as RGB: a YBR photometric there is refused.
    let (channels, invert, planar) = match (samples, photometric) {
        (1, b"MONOCHROME2") => (1usize, false, false),
        (1, b"MONOCHROME1") => (1usize, true, false),
        (3, b"RGB") => match coding {
            PixelCoding::Rle => (3usize, false, true),
            PixelCoding::JpegLossless => (3usize, false, false),
            _ => match a.planar.ok_or(missing)? {
                0 => (3usize, false, false),
                1 => (3usize, false, true),
                _ => return Err(DecodeError::Photometric),
            },
        },
        _ => return Err(DecodeError::Photometric),
    };
    let bytes_per_sample = match (bits_alloc, channels) {
        (8, _) => 1usize,
        (16, 1) => 2usize,
        _ => return Err(DecodeError::BitDepth),
    };
    if bits_stored == 0
        || bits_stored > bits_alloc
        || high_bit != bits_stored - 1
        || pixel_repr != 0
        || (channels == 3 && bits_stored != 8)
    {
        return Err(DecodeError::BitDepth);
    }

    let pixel = a.pixel.ok_or(DecodeError::PixelData)?;
    // ≤ 4096 × 4096 × 3 = 48 MiB: no overflow on any target.
    let n_pixels = usize::from(rows) * usize::from(cols);
    let need = n_pixels * channels * bytes_per_sample;
    let layout = match (channels, planar, bytes_per_sample) {
        (3, true, _) => Layout::RgbPlanar,
        (3, false, _) => Layout::RgbInterleaved,
        (_, _, 1) => Layout::Gray8,
        _ => Layout::Gray16,
    };

    // The frame in the native layout `convert_pixels` takes.
    let decoded: Vec<u8>;
    let src: &[u8] = match coding {
        PixelCoding::Native => {
            if pixel.undefined {
                return Err(DecodeError::PixelData);
            }
            let have = pixel.len as usize;
            // Exactly the frame, plus the one pad byte an odd length gets.
            if have != need + (need & 1) {
                return Err(DecodeError::PixelData);
            }
            let start = usize::try_from(pixel.value_off).map_err(|_| DecodeError::PixelData)?;
            file.get(start..start.saturating_add(need))
                .ok_or(DecodeError::PixelData)?
        }
        PixelCoding::Rle => {
            if !pixel.undefined {
                return Err(DecodeError::PixelData);
            }
            let frame = join_fragments(file, pixel.value_off)?;
            let planes = rle_frame(&frame, channels * bytes_per_sample, n_pixels)?;
            decoded = if bytes_per_sample == 2 {
                // Segment 0 is the high byte of every sample, 1 the low.
                let (hi, lo) = planes.split_at(n_pixels);
                let mut v: Vec<u8> = Vec::new();
                v.try_reserve_exact(need)
                    .map_err(|_| DecodeError::OutOfMemory)?;
                for (h, l) in hi.iter().zip(lo) {
                    v.push(*l);
                    v.push(*h);
                }
                v
            } else {
                planes
            };
            &decoded
        }
        PixelCoding::JpegLossless => {
            if !pixel.undefined {
                return Err(DecodeError::PixelData);
            }
            let stream = join_fragments(file, pixel.value_off)?;
            let f = lossless_jpeg(&stream, (usize::from(cols), usize::from(rows), channels))
                .ok_or(DecodeError::Compressed)?;
            if f.width != usize::from(cols)
                || f.height != usize::from(rows)
                || f.components != channels
                || u16::from(f.precision) > bits_alloc
                || u16::from(f.precision) < bits_stored
            {
                return Err(DecodeError::Compressed);
            }
            let mut v: Vec<u8> = Vec::new();
            v.try_reserve_exact(need)
                .map_err(|_| DecodeError::OutOfMemory)?;
            for s in &f.samples {
                if bytes_per_sample == 2 {
                    v.extend_from_slice(&s.to_le_bytes());
                } else {
                    v.push(low8(*s));
                }
            }
            decoded = v;
            &decoded
        }
        PixelCoding::JpegBaseline | PixelCoding::KeptOnly => {
            return Err(DecodeError::TransferSyntax)
        }
    };
    if src.len() != need {
        return Err(DecodeError::PixelData);
    }
    let pixels = convert_pixels(src, n_pixels, layout, bits_stored, invert)?;

    Ok(DecodedImage {
        width: cols,
        height: rows,
        channels: low8(channels),
        bits: low8(bytes_per_sample * 8),
        bits_stored: low8(bits_stored),
        pixels,
    })
}

impl DecodedImage {
    /// One byte per pixel for the 8-bit grayscale image pipeline
    /// (`medimg::MedicalImage`).  8-bit grayscale is scaled from Bits
    /// Stored to 0..=255; 16-bit is stretched linearly from its own
    /// minimum..maximum (a DISPLAY mapping — the stored values are in
    /// `pixels`); RGB becomes BT.601 luma.
    pub fn to_gray8(&self) -> Result<Vec<u8>, DecodeError> {
        let n = usize::from(self.width) * usize::from(self.height);
        let mut out: Vec<u8> = Vec::new();
        out.try_reserve_exact(n)
            .map_err(|_| DecodeError::OutOfMemory)?;
        match (self.channels, self.bits) {
            (3, _) => {
                for p in self.pixels.chunks_exact(3) {
                    let y = 77 * u32::from(p[0]) + 150 * u32::from(p[1]) + 29 * u32::from(p[2]);
                    out.push(low8(y >> 8));
                }
            }
            (_, 8) => {
                let max = if self.bits_stored >= 8 {
                    255u32
                } else {
                    (1u32 << self.bits_stored) - 1
                };
                for &v in &self.pixels {
                    out.push(low8(u32::from(v) * 255 / max));
                }
            }
            _ => {
                let sample = |p: &[u8]| u16::from_le_bytes([p[0], p[1]]);
                let mut lo = u16::MAX;
                let mut hi = 0u16;
                for p in self.pixels.chunks_exact(2) {
                    let v = sample(p);
                    lo = lo.min(v);
                    hi = hi.max(v);
                }
                let range = u32::from(hi.saturating_sub(lo));
                for p in self.pixels.chunks_exact(2) {
                    let v = u32::from(sample(p).saturating_sub(lo));
                    // A flat image (range 0) is all black.
                    out.push((v * 255).checked_div(range).map_or(0, low8));
                }
            }
        }
        if out.len() != n {
            return Err(DecodeError::PixelData);
        }
        Ok(out)
    }
}

//! Medical Image Processing — image filters, DICOM I/O, signed encryption, built
//! to support HIPAA safeguards; not a compliance claim.
//!
//! Supports grayscale, blur, edge detection with automatic audit logging.
//! All images encrypted at rest using master key from `security_config`.
//! DICOM I/O is a stub; production: use dcmread / dcmwrite libraries.

use alloc::vec::Vec;
use core::fmt;
use core::mem::MaybeUninit;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG};
use crate::kernel::crypto;
use spin::Mutex;
use zeroize::Zeroize;

// ─── Audit hashing helpers (PHI-safe) ────────────────────────────────────────
//
// CRC32 is non-cryptographic and only 32 bits. Hashing cleartext pixel data
// produces a fingerprint that, for known image classes (test patterns, small
// ROIs), can link an audit entry back to the underlying PHI. Per the project
// invariant ("NEVER store PHI here"), every audit `data_hash` for cleartext
// images must be derived from non-PHI metadata only.
//
// `phi_safe_audit_hash` builds a CRC32 over the tuple
// `(image_id_le || width_le || height_le || op_byte)` — semantically useful
// (you can correlate operations on the same image) but contains no pixel
// data.
fn phi_safe_audit_hash(image_id: u32, width: u32, height: u32, op_byte: u8) -> u32 {
    let mut buf = [0u8; 13];
    buf[0..4].copy_from_slice(&image_id.to_le_bytes());
    buf[4..8].copy_from_slice(&width.to_le_bytes());
    buf[8..12].copy_from_slice(&height.to_le_bytes());
    buf[12] = op_byte;
    crypto::crc32(&buf)
}

// Operation byte tags for `phi_safe_audit_hash`.
const OP_GRAYSCALE: u8 = 0x01;
const OP_BLUR: u8 = 0x02;
const OP_SOBEL: u8 = 0x03;
const OP_DICOM_READ: u8 = 0x04;
const OP_DICOM_WRITE: u8 = 0x05;
const OP_DECRYPT: u8 = 0x06;

const MEDIMG_ENCRYPTION_KEY_LABEL: &[u8] = b"nexusai-medimg-encryption-v1";
const MEDIMG_HMAC_KEY_LABEL: &[u8] = b"nexusai-medimg-hash-v1";

/// Maximum image dimensions for medical device (4K support).
pub const MAX_IMAGE_WIDTH: usize = 4096;
pub const MAX_IMAGE_HEIGHT: usize = 4096;
pub const MAX_IMAGE_SIZE: usize = MAX_IMAGE_WIDTH * MAX_IMAGE_HEIGHT;

/// Maximum DICOM file size (100 MB for 3D volumes).
pub const MAX_DICOM_SIZE: usize = 100 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ImageError {
    InvalidDimensions,
    OutOfMemory,
    DecryptionFailed,
    EncryptionFailed,
    InvalidDicomFormat,
    DicomTooLarge,
    ProcessingFailed,
    KeyUnavailable, // Vault not initialised — HMAC/encryption key not present
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "Image dimensions exceed limits"),
            Self::OutOfMemory => write!(f, "Insufficient memory for image"),
            Self::DecryptionFailed => write!(f, "Image decryption failed"),
            Self::EncryptionFailed => write!(f, "Image encryption failed"),
            Self::InvalidDicomFormat => write!(f, "Invalid DICOM format"),
            Self::DicomTooLarge => write!(f, "DICOM file exceeds size limit"),
            Self::ProcessingFailed => write!(f, "Image processing failed"),
            Self::KeyUnavailable => write!(f, "Master key unavailable — vault not initialised"),
        }
    }
}

/// Single-channel (grayscale) medical image.
#[derive(Clone)]
pub struct MedicalImage {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>, // grayscale: 8-bit per pixel, 0-255
    /// Source-image integrity (2026-12-10): true for an image a filter made
    /// from another one.  Filters never write their source; their output is
    /// a new image with this set, so a processed copy can never pass for
    /// the original.
    pub derived: bool,
}

impl MedicalImage {
    /// Create new blank image.
    pub fn new(width: usize, height: usize) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
            return Err(ImageError::InvalidDimensions);
        }

        let size = width * height;
        if size > MAX_IMAGE_SIZE {
            return Err(ImageError::InvalidDimensions);
        }

        // CRITICAL #2: bare `Vec::resize` aborts the kernel on OOM. Use
        // `try_reserve_exact` so attacker-controlled dimensions return a
        // graceful error instead of panicking.
        let mut data: Vec<u8> = Vec::new();
        data.try_reserve_exact(size)
            .map_err(|_| ImageError::OutOfMemory)?;
        data.resize(size, 0u8);

        Ok(Self {
            width,
            height,
            data,
            derived: false,
        })
    }

    /// Create from raw pixel data.
    pub fn from_raw(width: usize, height: usize, raw_data: &[u8]) -> Result<Self, ImageError> {
        if width == 0 || height == 0 || width > MAX_IMAGE_WIDTH || height > MAX_IMAGE_HEIGHT {
            return Err(ImageError::InvalidDimensions);
        }

        let size = width * height;
        if size != raw_data.len() {
            return Err(ImageError::InvalidDimensions);
        }

        // CRITICAL #2: avoid `to_vec` panic on OOM for attacker-sized buffers.
        let mut data: Vec<u8> = Vec::new();
        data.try_reserve_exact(raw_data.len())
            .map_err(|_| ImageError::OutOfMemory)?;
        data.extend_from_slice(raw_data);

        Ok(Self {
            width,
            height,
            data,
            derived: false,
        })
    }

    /// Get pixel at (x, y).
    pub fn get_pixel(&self, x: usize, y: usize) -> Option<u8> {
        if x < self.width && y < self.height {
            Some(self.data[y * self.width + x])
        } else {
            None
        }
    }

    /// Set pixel at (x, y).
    pub fn set_pixel(&mut self, x: usize, y: usize, value: u8) -> Result<(), ImageError> {
        if x < self.width && y < self.height {
            self.data[y * self.width + x] = value;
            Ok(())
        } else {
            Err(ImageError::InvalidDimensions)
        }
    }

    /// Convert to grayscale (identity for already-grayscale).
    // 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: image
    // ops share the `ImageError` API so callers chain them uniformly; sibling
    // conversions are fallible (allocation, unsupported formats).
    #[allow(clippy::unnecessary_wraps)]
    pub fn to_grayscale(&self, user_id_u: u32) -> Result<Self, ImageError> {
        // For already-grayscale images: just clone.
        let result = Self {
            width: self.width,
            height: self.height,
            data: self.data.clone(),
            derived: true,
        };

        // CRITICAL #1: do NOT hash cleartext pixels — CRC32 of PHI becomes a
        // 32-bit fingerprint linkable to known images. Use a non-PHI tuple
        // hash (id=0 for unregistered images, dimensions, op tag).
        let data_hash = phi_safe_audit_hash(0, self.width as u32, self.height as u32, OP_GRAYSCALE);
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0, // kernel sets this
            user_id: user_id_u,
            action: AuditAction::ImageProcess,
            resource: "grayscale_convert",
            result: AuditResult::Success,
            data_hash,
            prev_entry_hash: [0u8; 32],
        });

        Ok(result)
    }

    /// Apply Gaussian blur (3x3 kernel).
    pub fn blur(&self, user_id: u32) -> Result<Self, ImageError> {
        let mut result = Self::new(self.width, self.height)?;

        // 3x3 Gaussian kernel: [1 2 1; 2 4 2; 1 2 1] / 16
        for y in 1..self.height.saturating_sub(1) {
            for x in 1..self.width.saturating_sub(1) {
                let mut sum: u32 = 0;

                // Sample 3x3 neighborhood
                for dy in 0..3 {
                    for dx in 0..3 {
                        let ny = y + dy - 1;
                        let nx = x + dx - 1;
                        if let Some(pix) = self.get_pixel(nx, ny) {
                            let kernel = match (dx, dy) {
                                (0 | 2, 0 | 2) => 1,          // corners
                                (1, 0 | 2) | (0 | 2, 1) => 2, // edges
                                (1, 1) => 4,                  // center
                                _ => 0,
                            };
                            sum += u32::from(pix) * kernel as u32;
                        }
                    }
                }

                let blurred = ((sum + 8) / 16) as u8; // +8 for rounding
                result.set_pixel(x, y, blurred)?;
            }
        }

        // CRITICAL #1: PHI-safe audit hash (no cleartext pixel data).
        let data_hash = phi_safe_audit_hash(0, self.width as u32, self.height as u32, OP_BLUR);
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id,
            action: AuditAction::ImageProcess,
            resource: "blur_filter",
            result: AuditResult::Success,
            data_hash,
            prev_entry_hash: [0u8; 32],
        });

        Ok(result)
    }

    /// Sobel edge detection (3x3).
    pub fn sobel_edge_detection(&self, user_id: u32) -> Result<Self, ImageError> {
        let mut result = Self::new(self.width, self.height)?;

        for y in 1..self.height.saturating_sub(1) {
            for x in 1..self.width.saturating_sub(1) {
                // Sobel X kernel: [-1 0 1; -2 0 2; -1 0 1]
                let mut gx: i32 = 0;
                // Sobel Y kernel: [-1 -2 -1; 0 0 0; 1 2 1]
                let mut gy: i32 = 0;

                for dy in 0..3 {
                    for dx in 0..3 {
                        let ny = y + dy - 1;
                        let nx = x + dx - 1;
                        if let Some(pix) = self.get_pixel(nx, ny) {
                            let p = i32::from(pix);

                            // Sobel X
                            let kx = match (dx, dy) {
                                (0, 0 | 2) => -1,
                                (2, 0 | 2) => 1,
                                (0, 1) => -2,
                                (2, 1) => 2,
                                _ => 0,
                            };
                            gx += p * kx;

                            // Sobel Y kernel: [-1 -2 -1; 0 0 0; 1 2 1]
                            let ky: i32 = match (dx, dy) {
                                (0 | 2, 0) => -1,
                                (1, 0) => -2,
                                (0 | 2, 2) => 1,
                                (1, 2) => 2,
                                _ => 0,
                            };
                            gy += p * ky;
                        }
                    }
                }

                // Magnitude: approximate sqrt(gx^2 + gy^2) using integer math
                // Simple approximation: max(|gx|, |gy|) + 0.5*min(|gx|, |gy|)
                let abs_gx = gx.abs() as u32;
                let abs_gy = gy.abs() as u32;
                let mag = if abs_gx > abs_gy {
                    abs_gx + (abs_gy >> 1)
                } else {
                    abs_gy + (abs_gx >> 1)
                };
                let mag = (mag.min(255)) as u8;
                result.set_pixel(x, y, mag)?;
            }
        }

        // CRITICAL #1: PHI-safe audit hash (no cleartext pixel data).
        let data_hash = phi_safe_audit_hash(0, self.width as u32, self.height as u32, OP_SOBEL);
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id,
            action: AuditAction::ImageProcess,
            resource: "edge_detection",
            result: AuditResult::Success,
            data_hash,
            prev_entry_hash: [0u8; 32],
        });

        Ok(result)
    }
}

/// DICOM image file I/O (stub for production dcmread/dcmwrite).
pub struct DicomImage {
    pub patient_id: [u8; 32],
    pub study_id: [u8; 32],
    pub series_num: u32,
    pub image_num: u32,
    pub bits_allocated: u16, // 8 or 16
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

// ─── Private DICOM helpers ────────────────────────────────────────────────────

/// Parse an IS (Integer String) value — ASCII decimal, may be space-padded.
fn parse_is(bytes: &[u8]) -> Option<u32> {
    let mut start = 0usize;
    let mut end = bytes.len();
    while start < end && bytes[start] == b' ' {
        start += 1;
    }
    while end > start && bytes[end - 1] == b' ' {
        end -= 1;
    }
    let trimmed = &bytes[start..end];
    if trimmed.is_empty() {
        return Some(0);
    }
    let mut result: u32 = 0;
    for &b in trimmed {
        if !b.is_ascii_digit() {
            return None;
        }
        result = result.checked_mul(10)?.checked_add(u32::from(b - b'0'))?;
    }
    Some(result)
}

/// True for VRs that use a 32-bit extended length field (preceded by 2 reserved bytes).
fn vr_uses_long_length(vr: [u8; 2]) -> bool {
    matches!(
        &vr,
        b"OB" | b"OD" | b"OF" | b"OL" | b"OW" | b"SQ" | b"UC" | b"UN" | b"UR" | b"UT"
    )
}

/// Read a u16 from `data[off..off+2]`; byte-swap when `be` is true.
fn dicom_u16(data: &[u8], off: usize, be: bool) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    let v = u16::from_le_bytes([b[0], b[1]]);
    Some(if be { v.swap_bytes() } else { v })
}

/// Read a u32 from `data[off..off+4]`; byte-swap when `be` is true.
fn dicom_u32(data: &[u8], off: usize, be: bool) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    Some(if be { v.swap_bytes() } else { v })
}

/// Scan past an undefined-length group by finding the Sequence Delimiter (FFFE,E0DD).
fn skip_undefined_length(data: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    while pos + 8 <= data.len() {
        // (FFFE,E0DD) stored little-endian: FE FF DD E0
        if data[pos] == 0xFE
            && data[pos + 1] == 0xFF
            && data[pos + 2] == 0xDD
            && data[pos + 3] == 0xE0
        {
            return Some(pos + 8); // skip delimiter tag (4) + zero-length (4)
        }
        pos += 1;
    }
    None
}

// ─── Explicit VR Little Endian serialiser helpers ─────────────────────────────

#[inline]
fn dicom_write_tag(out: &mut Vec<u8>, group: u16, elem: u16) {
    out.extend_from_slice(&group.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
}

/// US element — short-form Explicit VR LE.
fn write_us(out: &mut Vec<u8>, group: u16, elem: u16, v: u16) {
    dicom_write_tag(out, group, elem);
    out.extend_from_slice(b"US");
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&v.to_le_bytes());
}

/// UL element — short-form Explicit VR LE.
fn write_ul(out: &mut Vec<u8>, group: u16, elem: u16, v: u32) {
    dicom_write_tag(out, group, elem);
    out.extend_from_slice(b"UL");
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&v.to_le_bytes());
}

/// String VR element (LO/UI/SH/IS) — short-form Explicit VR LE, even-length padded.
fn write_str_vr(out: &mut Vec<u8>, group: u16, elem: u16, vr: [u8; 2], bytes: &[u8], pad: u8) {
    let odd = bytes.len() & 1;
    let even_len = bytes.len() + odd;
    dicom_write_tag(out, group, elem);
    out.extend_from_slice(&vr);
    out.extend_from_slice(&(even_len as u16).to_le_bytes());
    out.extend_from_slice(bytes);
    if odd != 0 {
        out.push(pad);
    }
}

/// OB element — long-form Explicit VR LE (2 reserved bytes + u32 length).
fn write_ob_long(out: &mut Vec<u8>, group: u16, elem: u16, bytes: &[u8]) {
    let odd = bytes.len() & 1;
    let even_len = bytes.len() + odd;
    dicom_write_tag(out, group, elem);
    out.extend_from_slice(b"OB");
    out.extend_from_slice(&[0u8, 0u8]);
    out.extend_from_slice(&(even_len as u32).to_le_bytes());
    out.extend_from_slice(bytes);
    if odd != 0 {
        out.push(0x00);
    }
}

/// OW element — long-form Explicit VR LE (pixel data).
fn write_ow_long(out: &mut Vec<u8>, group: u16, elem: u16, bytes: &[u8]) {
    let odd = bytes.len() & 1;
    let even_len = bytes.len() + odd;
    dicom_write_tag(out, group, elem);
    out.extend_from_slice(b"OW");
    out.extend_from_slice(&[0u8, 0u8]);
    out.extend_from_slice(&(even_len as u32).to_le_bytes());
    out.extend_from_slice(bytes);
    if odd != 0 {
        out.push(0x00);
    }
}

/// Convert u32 to IS decimal string without `alloc::format!`.
/// Returns a subslice of `buf` (must be at least 10 bytes).
fn u32_to_is(v: u32, buf: &mut [u8; 10]) -> &[u8] {
    if v == 0 {
        buf[0] = b'0';
        return &buf[..1];
    }
    let mut n = v;
    let mut end = 10usize;
    while n > 0 {
        end -= 1;
        buf[end] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    &buf[end..10]
}

// ─────────────────────────────────────────────────────────────────────────────

impl DicomImage {
    /// Parse DICOM file into a `DicomImage`.
    pub fn from_file_data(data: &[u8], user_id: u32) -> Result<Self, ImageError> {
        if data.len() > MAX_DICOM_SIZE {
            return Err(ImageError::DicomTooLarge);
        }
        if data.len() < 132 {
            return Err(ImageError::InvalidDicomFormat);
        }
        if !data[128..].starts_with(b"DICM") {
            return Err(ImageError::InvalidDicomFormat);
        }

        // 2026-12-12: an Implicit VR Little Endian Part 10 file is what the
        // DICOM SCP stores (/rec/dicom).  Those go through the bounded
        // decoder in dicom_file.rs, which reads Samples per Pixel,
        // Photometric Interpretation and Planar Configuration — the scan
        // below knows none of them, so it showed an RGB capture as noise
        // and a MONOCHROME1 one inverted.  Anything that decoder refuses
        // (compressed, multi-frame, signed, palette…) is refused here too
        // rather than handed to the looser scan.
        {
            use crate::kernel::dicom_file;
            let prefix = &data[..data.len().min(dicom_file::META_PREFIX_LEN)];
            if let Ok(meta) = dicom_file::parse_file_meta(prefix, data.len() as u64) {
                if let Some(enc) = dicom_file::encoding_of(&meta.transfer_syntax) {
                    return Self::from_stored_object(data, meta.dataset_off, enc, user_id);
                }
            }
        }

        // ── Phase 1: scan File Meta group (always Explicit VR LE) ────────────
        let mut explicit_vr = true; // default: Explicit VR Little Endian
        let mut big_endian = false;
        let mut pos = 132usize;

        while pos + 6 <= data.len() {
            let Some(grp) = dicom_u16(data, pos, false) else {
                break;
            };
            if grp != 0x0002 {
                break;
            }
            let Some(elm) = dicom_u16(data, pos + 2, false) else {
                break;
            };
            let vr = [data[pos + 4], data[pos + 5]];
            let (val_start, val_len) = if vr_uses_long_length(vr) {
                if pos + 12 > data.len() {
                    break;
                }
                let l = match dicom_u32(data, pos + 8, false) {
                    Some(v) => v as usize,
                    None => break,
                };
                (pos + 12, l)
            } else {
                if pos + 8 > data.len() {
                    break;
                }
                let l = match dicom_u16(data, pos + 6, false) {
                    Some(v) => v as usize,
                    None => break,
                };
                (pos + 8, l)
            };
            if val_start + val_len > data.len() {
                break;
            }
            if elm == 0x0010 {
                // (0002,0010) Transfer Syntax UID
                let uid_raw = &data[val_start..val_start + val_len];
                let te = uid_raw
                    .iter()
                    .rposition(|&b| b != 0 && b != b' ')
                    .map_or(0, |i| i + 1);
                match &uid_raw[..te] {
                    b"1.2.840.10008.1.2" => {
                        explicit_vr = false;
                    }
                    b"1.2.840.10008.1.2.2" => {
                        big_endian = true;
                    }
                    _ => {} // Explicit VR LE or unrecognised
                }
            }
            let next = val_start + val_len;
            if next <= pos {
                break;
            }
            pos = next;
        }

        // ── Phase 2: parse dataset ────────────────────────────────────────────
        let mut patient_id = [0u8; 32];
        let mut study_id = [0u8; 32];
        let mut series_num: u32 = 1;
        let mut image_num: u32 = 1;
        let mut rows: u16 = 0;
        let mut cols: u16 = 0;
        let mut bits_alloc: u16 = 8;
        let mut pixel_off: usize = 0;
        let mut pixel_len: usize = 0;
        let mut found_pixels = false;

        while pos + 4 <= data.len() {
            let Some(grp) = dicom_u16(data, pos, big_endian) else {
                break;
            };
            let Some(elm) = dicom_u16(data, pos + 2, big_endian) else {
                break;
            };

            let (val_start, val_len, undef) = if explicit_vr {
                if pos + 6 > data.len() {
                    break;
                }
                let vr = [data[pos + 4], data[pos + 5]];
                if vr_uses_long_length(vr) {
                    if pos + 12 > data.len() {
                        break;
                    }
                    let Some(l) = dicom_u32(data, pos + 8, big_endian) else {
                        break;
                    };
                    let ud = l == 0xFFFF_FFFF;
                    (pos + 12, if ud { 0 } else { l as usize }, ud)
                } else {
                    if pos + 8 > data.len() {
                        break;
                    }
                    let l = match dicom_u16(data, pos + 6, big_endian) {
                        Some(v) => v as usize,
                        None => break,
                    };
                    (pos + 8, l, false)
                }
            } else {
                // Implicit VR
                if pos + 8 > data.len() {
                    break;
                }
                let Some(l) = dicom_u32(data, pos + 4, big_endian) else {
                    break;
                };
                let ud = l == 0xFFFF_FFFF;
                (pos + 8, if ud { 0 } else { l as usize }, ud)
            };

            if undef {
                if grp == 0x7FE0 && elm == 0x0010 {
                    return Err(ImageError::InvalidDicomFormat); // encapsulated pixel data
                }
                let Some(next) = skip_undefined_length(data, val_start) else {
                    break;
                };
                if next <= pos {
                    break;
                }
                pos = next;
                continue;
            }

            if val_start + val_len > data.len() {
                break;
            }

            match (grp, elm) {
                (0x0010, 0x0020) => {
                    let n = val_len.min(31);
                    patient_id[..n].copy_from_slice(&data[val_start..val_start + n]);
                }
                (0x0020, 0x000D) => {
                    let n = val_len.min(31);
                    study_id[..n].copy_from_slice(&data[val_start..val_start + n]);
                }
                (0x0020, 0x0011) => {
                    if let Some(v) = parse_is(&data[val_start..val_start + val_len]) {
                        series_num = v;
                    }
                }
                (0x0020, 0x0013) => {
                    if let Some(v) = parse_is(&data[val_start..val_start + val_len]) {
                        image_num = v;
                    }
                }
                (0x0028, 0x0010) => {
                    if let Some(v) = dicom_u16(data, val_start, big_endian) {
                        rows = v;
                    }
                }
                (0x0028, 0x0011) => {
                    if let Some(v) = dicom_u16(data, val_start, big_endian) {
                        cols = v;
                    }
                }
                (0x0028, 0x0100) => {
                    if let Some(v) = dicom_u16(data, val_start, big_endian) {
                        bits_alloc = v;
                    }
                }
                (0x7FE0, 0x0010) => {
                    pixel_off = val_start;
                    pixel_len = val_len;
                    found_pixels = true;
                    break;
                }
                _ => {}
            }

            let next = val_start + val_len;
            if next <= pos {
                break;
            }
            pos = next;
        }

        if rows == 0 || cols == 0 || !found_pixels {
            return Err(ImageError::InvalidDicomFormat);
        }

        // Validate Rows/Columns/BitsAllocated geometry against the declared
        // pixel-data element AND the backing buffer in one shot.  This rejects
        // BitsAllocated=0 (which used to zero out the `pixel_len < n_pixels*bpp`
        // guard and let the slice below read past the element) and any depth
        // other than the 8/16 the branches handle.
        let n_pixels = (rows as usize) * (cols as usize);
        let bpp = crate::kernel::dicom_geom::validate_pixel_geometry(
            rows,
            cols,
            bits_alloc,
            pixel_off,
            pixel_len,
            data.len(),
        )
        .map_err(|_| ImageError::InvalidDicomFormat)?;

        let pixels: Vec<u8> = if bpp == 1 {
            // CRITICAL #2: `to_vec` of an attacker-sized slice panics on OOM.
            let slice = &data[pixel_off..pixel_off + n_pixels];
            let mut v: Vec<u8> = Vec::new();
            v.try_reserve_exact(slice.len())
                .map_err(|_| ImageError::OutOfMemory)?;
            v.extend_from_slice(slice);
            v
        } else {
            // bpp == 2 (16-bit) — guaranteed by validate_pixel_geometry above.
            // Two-pass linear normalisation: 16-bit → 8-bit
            let mut min_val: u16 = u16::MAX;
            let mut max_val: u16 = 0;
            for i in 0..n_pixels {
                let v = dicom_u16(data, pixel_off + i * 2, big_endian).unwrap_or(0);
                if v < min_val {
                    min_val = v;
                }
                if v > max_val {
                    max_val = v;
                }
            }
            let range = u32::from(max_val.saturating_sub(min_val));
            // CRITICAL #2: bare `Vec::resize` aborts on OOM with attacker dims.
            let mut pix: Vec<u8> = Vec::new();
            pix.try_reserve_exact(n_pixels)
                .map_err(|_| ImageError::OutOfMemory)?;
            pix.resize(n_pixels, 0u8);
            if range > 0 {
                for (i, item) in pix.iter_mut().enumerate().take(n_pixels) {
                    let v = dicom_u16(data, pixel_off + i * 2, big_endian).unwrap_or(0);
                    (*item) = (u32::from(v.saturating_sub(min_val)) * 255 / range) as u8;
                }
            }
            pix
        };

        // CRITICAL #1: do NOT hash the raw DICOM blob — it contains pixel
        // data (PHI). Use the parsed metadata (image_num/cols/rows) as the
        // PHI-safe audit fingerprint.
        let data_hash =
            phi_safe_audit_hash(image_num, u32::from(cols), u32::from(rows), OP_DICOM_READ);
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id,
            action: AuditAction::DataRead,
            resource: "dicom_file",
            result: AuditResult::Success,
            data_hash,
            prev_entry_hash: [0u8; 32],
        });

        Ok(Self {
            patient_id,
            study_id,
            series_num,
            image_num,
            bits_allocated: bits_alloc,
            width: cols,
            height: rows,
            pixels,
        })
    }

    /// Decode an Implicit VR Little Endian Part 10 object (2026-12-12; see
    /// the note in `from_file_data`).  The image becomes the 8-bit
    /// grayscale buffer the filter pipeline works on
    /// (`DecodedImage::to_gray8`: RGB → luma, 16-bit → linear stretch); the
    /// identifiers come from the same bounded attribute scan C-FIND uses.
    /// Same audit row as the scan path: metadata fingerprint, no pixel or
    /// attribute bytes.
    fn from_stored_object(
        data: &[u8],
        dataset_off: usize,
        encoding: crate::kernel::dicom_file::Encoding,
        user_id: u32,
    ) -> Result<Self, ImageError> {
        use crate::kernel::dicom_file::{self, DecodeError, Key};
        // JPEG Baseline objects go through the kernel's baseline decoder.  A
        // stream that ends early or is damaged is refused (DC12): a medical
        // picture that is partly black must not pass as the whole one
        // (owner, 2026-12-29).
        let jpeg = |stream: &[u8]| {
            let most = usize::from(dicom_file::MAX_IMAGE_DIM).pow(2);
            crate::kernel::jpeg::decode_whole(stream, most).ok()
        };
        let img = dicom_file::decode_image_with(data, Some(&jpeg)).map_err(|e| match e {
            DecodeError::OutOfMemory => ImageError::OutOfMemory,
            _ => ImageError::InvalidDicomFormat,
        })?;
        let pixels = img.to_gray8().map_err(|e| match e {
            DecodeError::OutOfMemory => ImageError::OutOfMemory,
            _ => ImageError::InvalidDicomFormat,
        })?;
        // Identifiers are best-effort, as in the scan path: an object
        // without them still decodes.
        let keys =
            dicom_file::scan_keys_enc(data, dataset_off as u64, encoding).unwrap_or_default();
        let mut patient_id = [0u8; 32];
        let mut study_id = [0u8; 32];
        let pid = keys.get(Key::PatientId);
        let n = pid.len().min(31);
        patient_id[..n].copy_from_slice(&pid[..n]);
        let sid = keys.get(Key::StudyInstanceUid);
        let n = sid.len().min(31);
        study_id[..n].copy_from_slice(&sid[..n]);
        let series_num = parse_is(keys.get(Key::SeriesNumber)).unwrap_or(1);
        let image_num = parse_is(keys.get(Key::InstanceNumber)).unwrap_or(1);

        let data_hash = phi_safe_audit_hash(
            image_num,
            u32::from(img.width),
            u32::from(img.height),
            OP_DICOM_READ,
        );
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id,
            action: AuditAction::DataRead,
            resource: "dicom_file",
            result: AuditResult::Success,
            data_hash,
            prev_entry_hash: [0u8; 32],
        });

        Ok(Self {
            patient_id,
            study_id,
            series_num,
            image_num,
            // The buffer is 8-bit whatever the object stored.
            bits_allocated: 8,
            width: img.width,
            height: img.height,
            pixels,
        })
    }

    /// Serialize to DICOM bytes (Explicit VR Little Endian).
    // 2026-10-29 (IEC 62304 §5.5.2): `Result` retained deliberately: image
    // ops share the `ImageError` API so callers chain them uniformly; sibling
    // serializers are fallible (allocation, unsupported formats).
    #[allow(clippy::unnecessary_wraps)]
    pub fn to_file_data(&self, user_id: u32) -> Result<Vec<u8>, ImageError> {
        let mut out = alloc::vec![0; 128];
        out.extend_from_slice(b"DICM");

        // 2. Build File Meta group elements into a temporary buffer
        let mut meta: Vec<u8> = Vec::new();
        // (0002,0001) OB  File Meta Information Version [0x00, 0x01]
        write_ob_long(&mut meta, 0x0002, 0x0001, &[0x00u8, 0x01u8]);
        // (0002,0002) UI  SOP Class UID — CT Image Storage
        write_str_vr(
            &mut meta,
            0x0002,
            0x0002,
            *b"UI",
            b"1.2.840.10008.5.1.4.1.1.2",
            0x00,
        );
        // (0002,0010) UI  Transfer Syntax UID — Explicit VR Little Endian
        write_str_vr(
            &mut meta,
            0x0002,
            0x0010,
            *b"UI",
            b"1.2.840.10008.1.2.1",
            0x00,
        );
        // (0002,0012) UI  Implementation Class UID
        write_str_vr(
            &mut meta,
            0x0002,
            0x0012,
            *b"UI",
            b"1.2.840.10008.5.1.4.1.1.2",
            0x00,
        );
        // (0002,0013) SH  Implementation Version Name (even length)
        write_str_vr(&mut meta, 0x0002, 0x0013, *b"SH", b"NEXUSAI_1.0", b' ');

        // 3. Prepend (0002,0000) UL Group Length
        write_ul(&mut out, 0x0002, 0x0000, meta.len() as u32);
        out.append(&mut meta);

        // 4. Dataset in ascending tag order
        // (0010,0020) LO  Patient ID — strip trailing NUL, space-pad to even length
        {
            let end = self
                .patient_id
                .iter()
                .rposition(|&b| b != 0)
                .map_or(0, |i| i + 1);
            write_str_vr(
                &mut out,
                0x0010,
                0x0020,
                *b"LO",
                &self.patient_id[..end],
                b' ',
            );
        }
        // (0020,000D) UI  Study Instance UID — NUL-pad to even length
        {
            let end = self
                .study_id
                .iter()
                .rposition(|&b| b != 0)
                .map_or(0, |i| i + 1);
            write_str_vr(
                &mut out,
                0x0020,
                0x000D,
                *b"UI",
                &self.study_id[..end],
                0x00,
            );
        }
        // (0020,0011) IS  Series Number
        {
            let mut buf = [0u8; 10];
            let s = u32_to_is(self.series_num, &mut buf);
            write_str_vr(&mut out, 0x0020, 0x0011, *b"IS", s, b' ');
        }
        // (0020,0013) IS  Image Number
        {
            let mut buf = [0u8; 10];
            let s = u32_to_is(self.image_num, &mut buf);
            write_str_vr(&mut out, 0x0020, 0x0013, *b"IS", s, b' ');
        }
        write_us(&mut out, 0x0028, 0x0010, self.height); // (0028,0010) US Rows
        write_us(&mut out, 0x0028, 0x0011, self.width); // (0028,0011) US Columns
        write_us(&mut out, 0x0028, 0x0100, 8); // (0028,0100) US Bits Allocated
        write_us(&mut out, 0x0028, 0x0101, 8); // (0028,0101) US Bits Stored
        write_us(&mut out, 0x0028, 0x0102, 7); // (0028,0102) US High Bit
        write_us(&mut out, 0x0028, 0x0103, 0); // (0028,0103) US Pixel Representation (unsigned)
        write_ow_long(&mut out, 0x7FE0, 0x0010, &self.pixels); // (7FE0,0010) OW Pixel Data

        // 5. Audit log — CRITICAL #1: hashing `out` would fingerprint the
        // serialised PHI; use a PHI-safe metadata tuple instead.
        let data_hash = phi_safe_audit_hash(
            self.image_num,
            u32::from(self.width),
            u32::from(self.height),
            OP_DICOM_WRITE,
        );
        AUDIT_LOG.log(AuditEntry {
            timestamp: 0,
            user_id,
            action: AuditAction::DataWrite,
            resource: "dicom_file",
            result: AuditResult::Success,
            data_hash,
            prev_entry_hash: [0u8; 32],
        });

        Ok(out)
    }
}

// ─── Image Registry ──────────────────────────────────────────────────────────
//
// Maps integer handles (returned to Python/C layer) to live MedicalImage
// instances.  The registry is a fixed-size array on bare-metal.  All slots
// start uninitialised; `used[i]` tracks which slots hold a valid image.
//
// CRITICAL #4: even single-threaded, an interrupt handler that touches the
// registry can re-enter a half-completed `MaybeUninit::new(img)` write and
// observe a torn slot. Wrap the inner state in `spin::Mutex` so every
// access is atomic w.r.t. interrupts (the lock holds a spinlock guard that
// the IRQ handler will spin on rather than re-enter).
//
// Lock discipline: callers MUST NOT nest `with_mut`/`with_ref` invocations
// — the mutex is non-reentrant and a nested call deadlocks. All current
// call sites in `python.rs` invoke `with_image` and `registry_insert`
// separately (no nesting), preserving correctness.

pub const IMAGE_REGISTRY_SIZE: usize = 64;

struct ImageRegistryInner {
    images: [MaybeUninit<MedicalImage>; IMAGE_REGISTRY_SIZE],
    used: [bool; IMAGE_REGISTRY_SIZE],
}

struct ImageRegistry(Mutex<ImageRegistryInner>);

impl ImageRegistry {
    const fn new() -> Self {
        // CRITICAL #3: `MaybeUninit::uninit().assume_init()` over an array
        // of `MaybeUninit<T>` is documented UB. Use the const-array form
        // (stable since Rust 1.79) which produces a valid array of
        // uninitialised slots without invoking `assume_init`.
        Self(Mutex::new(ImageRegistryInner {
            images: [const { MaybeUninit::uninit() }; IMAGE_REGISTRY_SIZE],
            used: [false; IMAGE_REGISTRY_SIZE],
        }))
    }

    /// Run `f` with exclusive access to the registry.
    ///
    /// **Lock discipline**: the inner mutex is non-reentrant. Do NOT call
    /// `with_mut` / `with_ref` from within another `with_mut`/`with_ref`
    /// closure — doing so deadlocks.
    fn with_mut<R>(&self, f: impl FnOnce(&mut ImageRegistryInner) -> R) -> R {
        let mut guard = self.0.lock();
        f(&mut guard)
    }
}

static IMAGE_REGISTRY: ImageRegistry = ImageRegistry::new();

/// Insert an image into the registry and return its handle (>= 0).
/// Returns -1 when the registry is full.
pub fn registry_insert(img: MedicalImage) -> i32 {
    IMAGE_REGISTRY.with_mut(|r| {
        for i in 0..IMAGE_REGISTRY_SIZE {
            if !r.used[i] {
                r.images[i] = MaybeUninit::new(img);
                r.used[i] = true;
                return i as i32;
            }
        }
        -1
    })
}

/// Call `f` with a shared reference to the image at `handle`.
/// Returns `None` if the handle is invalid.
pub fn with_image<R>(handle: i32, f: impl FnOnce(&MedicalImage) -> R) -> Option<R> {
    IMAGE_REGISTRY.with_mut(|r| {
        let idx = handle as usize;
        if handle >= 0 && idx < IMAGE_REGISTRY_SIZE && r.used[idx] {
            // SAFETY: used[idx] == true guarantees the slot is initialised.
            let img = unsafe { r.images[idx].assume_init_ref() };
            Some(f(img))
        } else {
            None
        }
    })
}

/// Remove every image and overwrite its pixels (interpreter reset,
/// 2026-12-24): handles are small numbers, so the next script could read an
/// earlier one's images by trying them.
pub fn registry_clear() {
    IMAGE_REGISTRY.with_mut(|r| {
        for i in 0..IMAGE_REGISTRY_SIZE {
            if r.used[i] {
                // SAFETY: used[i] == true guarantees the slot is initialised.
                unsafe {
                    r.images[i].assume_init_mut().data.zeroize();
                    r.images[i].assume_init_drop();
                }
                r.used[i] = false;
            }
        }
    });
}

/// Remove the image at `handle` from the registry, freeing the slot.
/// `false` for an unknown handle.
///
/// There is deliberately no in-place replace (removed 2026-12-10,
/// source-image integrity): a filter's output goes into a new slot, see
/// `python::medimg_insert_derived`.
pub fn registry_remove(handle: i32) -> bool {
    IMAGE_REGISTRY.with_mut(|r| {
        let idx = handle as usize;
        if handle >= 0 && idx < IMAGE_REGISTRY_SIZE && r.used[idx] {
            // SAFETY: used[idx] == true guarantees the slot is initialised.
            unsafe { r.images[idx].assume_init_drop() };
            r.used[idx] = false;
            true
        } else {
            false
        }
    })
}

// ─── Image Encryption / Decryption / Hashing ────────────────────────────────

/// Encrypt image using master key (AES-256-GCM).
pub fn encrypt_image(image: &MedicalImage, user_id: u32) -> Result<Vec<u8>, ImageError> {
    let mut encryption_key =
        crate::kernel::security_config::derive_vault_key_32(MEDIMG_ENCRYPTION_KEY_LABEL)
            .map_err(|_| ImageError::EncryptionFailed)?;

    let key = crypto::AesKey::new(&encryption_key).map_err(|_| ImageError::EncryptionFailed)?;
    encryption_key.zeroize();

    let plaintext = &image.data;
    let encrypted = crypto::encrypt_aes256_gcm(&key, plaintext, &[])
        .map_err(|_| ImageError::EncryptionFailed)?;

    // Audit log
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::DataWrite,
        resource: "encrypted_image",
        result: AuditResult::Success,
        data_hash: crypto::crc32(&encrypted),
        prev_entry_hash: [0u8; 32],
    });

    Ok(encrypted)
}

/// Decrypt image using master key.
pub fn decrypt_image(encrypted_data: &[u8], user_id: u32) -> Result<Vec<u8>, ImageError> {
    let mut encryption_key =
        crate::kernel::security_config::derive_vault_key_32(MEDIMG_ENCRYPTION_KEY_LABEL)
            .map_err(|_| ImageError::DecryptionFailed)?;

    let key = crypto::AesKey::new(&encryption_key).map_err(|_| ImageError::DecryptionFailed)?;
    encryption_key.zeroize();

    let plaintext = crypto::decrypt_aes256_gcm(&key, encrypted_data, &[])
        .map_err(|_| ImageError::DecryptionFailed)?;

    // Audit log — CRITICAL #1: hashing the decrypted plaintext leaks a
    // PHI fingerprint. Hash a non-PHI tuple (length only, plus op tag).
    let data_hash = phi_safe_audit_hash(0, plaintext.len() as u32, 0, OP_DECRYPT);
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::DataRead,
        resource: "encrypted_image",
        result: AuditResult::Success,
        data_hash,
        prev_entry_hash: [0u8; 32],
    });

    Ok(plaintext)
}

/// Hash image using HMAC-SHA256 (for integrity verification).
///
/// Returns `Err(KeyUnavailable)` if the vault has not been initialised — a
/// zero-key fallback would produce a predictable MAC, negating any security guarantee.
pub fn hash_image(
    image: &MedicalImage,
    user_id: u32,
) -> Result<[u8; crypto::HMAC_SIZE], ImageError> {
    let mut hmac_key = crate::kernel::security_config::derive_vault_key_32(MEDIMG_HMAC_KEY_LABEL)
        .map_err(|_| ImageError::KeyUnavailable)?;

    let hash = crypto::hmac_sha256(&hmac_key, &image.data);
    hmac_key.zeroize();

    // Audit log
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::DataRead,
        resource: "image_hash",
        result: AuditResult::Success,
        data_hash: crypto::crc32(&hash),
        prev_entry_hash: [0u8; 32],
    });

    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_image_creation() {
        let img = MedicalImage::new(512, 512).unwrap();
        assert_eq!(img.width, 512);
        assert_eq!(img.height, 512);
        assert_eq!(img.data.len(), 512 * 512);
    }

    #[test]
    fn test_invalid_dimensions() {
        let result = MedicalImage::new(0, 0);
        assert!(result.is_err());
    }

    #[test]
    fn test_pixel_access() {
        let mut img = MedicalImage::new(10, 10).unwrap();
        img.set_pixel(5, 5, 255).unwrap();
        assert_eq!(img.get_pixel(5, 5).unwrap(), 255);
    }

    #[test]
    fn test_blur() {
        let img = MedicalImage::new(10, 10).unwrap();
        let blurred = img.blur(1).unwrap();
        assert_eq!(blurred.width, 10);
        assert_eq!(blurred.height, 10);
    }
}

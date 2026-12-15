//! DICOM pixel-geometry validation (RFC-free, pure arithmetic).
//!
//! Leaf module (no kernel imports) so the bounds logic can be host-tested.
//! The DICOM parser in `kernel::medimg` reads `Rows`, `Columns`, and
//! `BitsAllocated` straight from the file, then slices the pixel-data
//! element using `rows * cols`.  A crafted file with `BitsAllocated = 0`
//! made the old per-pixel-byte length guard (`pixel_len < n_pixels * bpp`
//! with `bpp = (bits+7)/8 = 0`) always pass, after which the 8-bit branch
//! sliced `data[pixel_off .. pixel_off + n_pixels]` with `n_pixels`
//! unrelated to the validated `pixel_len` — a reachable slice-range panic
//! (kernel abort) or in-buffer over-read.  This module centralises the
//! geometry check so the parser cannot be tricked that way.

#![allow(dead_code)]

/// Why a DICOM pixel geometry was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DicomGeomError {
    /// `Rows` or `Columns` was zero.
    ZeroDimension,
    /// `BitsAllocated` was not one of the supported depths (8 or 16).
    UnsupportedBitDepth,
    /// The declared pixel-data element is shorter than `rows*cols*bpp`.
    PixelDataTooShort,
    /// `rows*cols*bpp` (or `pixel_off + that`) overflows / exceeds the
    /// backing buffer.
    OutOfBounds,
}

/// Validate the pixel-data geometry and return bytes-per-pixel (1 or 2).
///
/// On `Ok(bpp)` the caller may safely read exactly `rows*cols*bpp` bytes
/// starting at `pixel_off` from a `data_len`-byte buffer.
pub fn validate_pixel_geometry(
    rows: u16,
    cols: u16,
    bits_alloc: u16,
    pixel_off: usize,
    pixel_len: usize,
    data_len: usize,
) -> Result<usize, DicomGeomError> {
    if rows == 0 || cols == 0 {
        return Err(DicomGeomError::ZeroDimension);
    }
    // Only the two depths the parser actually decodes are accepted.  This
    // rejects `bits_alloc == 0` (which would zero out the length guard) as
    // well as exotic depths (1/12/24/32) the 8-/16-bit branches mishandle.
    let bpp = match bits_alloc {
        8 => 1usize,
        16 => 2usize,
        _ => return Err(DicomGeomError::UnsupportedBitDepth),
    };
    // rows*cols ≤ 65535² fits usize on every target; the byte count can be
    // up to 2× that, still well within usize — use checked_mul anyway so the
    // invariant is explicit and future-proof.
    let n_pixels = (rows as usize) * (cols as usize);
    let need = n_pixels
        .checked_mul(bpp)
        .ok_or(DicomGeomError::OutOfBounds)?;
    if pixel_len < need {
        return Err(DicomGeomError::PixelDataTooShort);
    }
    let end = pixel_off
        .checked_add(need)
        .ok_or(DicomGeomError::OutOfBounds)?;
    if end > data_len {
        return Err(DicomGeomError::OutOfBounds);
    }
    Ok(bpp)
}

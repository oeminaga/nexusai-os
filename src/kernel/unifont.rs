//! GNU Unifont BMP glyph provider.
//!
//! Loads the compact glyph blob produced by `tools/unifont_to_blob.py` (staged
//! into the image at `/system/fonts/unifont.bin`) and looks up 8x16 / 16x16
//! glyphs by Unicode codepoint for the font renderer (`kernel::font`).  This is
//! what lets the display show non-ASCII text — CJK, Cyrillic, Greek, accented
//! Latin, etc. — for LLM agent output.
//!
//! Blob layout (little-endian):
//!   Header(16): magic "NXUF", version u32, `glyph_data_offset` u32, reserved u32
//!   Index(65536 * u32): index[cp] = absolute offset of the glyph, or 0 if none
//!   Glyph data: per glyph `width:u8` (8|16) then 16 rows
//!               width==8  -> 16 bytes (u8 per row); width==16 -> 32 bytes (u16 LE)

use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use crate::kernel::font::GlyphRef;

static BLOB_PTR: AtomicPtr<u8> = AtomicPtr::new(core::ptr::null_mut());
static BLOB_LEN: AtomicUsize = AtomicUsize::new(0);

const HEADER: usize = 16;
const INDEX_BYTES: usize = 65536 * 4;
// The blob (~2 MB) exceeds the filesystem's 128 KiB per-file limit, so the
// staging step splits it into `/system/fonts/unifont.NNN` chunks (000, 001, …)
// of CHUNK_BYTES each, which the kernel concatenates back together at boot.
const CHUNK_BYTES: usize = 131_072;
const MAX_CHUNKS: usize = 64;

/// Install an already-read blob.  Validates the header, then leaks it to a
/// `'static` slice — the font is loaded once at boot and lives for the life of
/// the kernel, so lookups need no locking.
pub fn install(blob: alloc::vec::Vec<u8>) -> bool {
    if blob.len() < HEADER + INDEX_BYTES || &blob[0..4] != b"NXUF" {
        return false;
    }
    let leaked: &'static mut [u8] = alloc::boxed::Box::leak(blob.into_boxed_slice());
    BLOB_LEN.store(leaked.len(), Ordering::Release);
    BLOB_PTR.store(leaked.as_mut_ptr(), Ordering::Release);
    true
}

pub fn is_loaded() -> bool {
    !BLOB_PTR.load(Ordering::Acquire).is_null()
}

fn blob() -> Option<&'static [u8]> {
    let ptr = BLOB_PTR.load(Ordering::Acquire);
    if ptr.is_null() {
        return None;
    }
    let len = BLOB_LEN.load(Ordering::Acquire);
    // SAFETY: ptr/len are set once at boot from a leaked Box and never mutated.
    Some(unsafe { core::slice::from_raw_parts(ptr, len) })
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Look up the glyph for a BMP codepoint.  `None` if the codepoint has no glyph
/// or the font is not loaded — the caller falls back to a missing-glyph box.
pub fn lookup(cp: u32) -> Option<GlyphRef> {
    if cp > 0xFFFF {
        return None;
    }
    let b = blob()?;
    let idx_off = HEADER + cp as usize * 4;
    if idx_off + 4 > b.len() {
        return None;
    }
    let goff = read_u32(b, idx_off) as usize;
    if goff == 0 || goff >= b.len() {
        return None;
    }
    let width = *b.get(goff)? as usize;
    let mut rows = [0u16; 16];
    match width {
        8 => {
            if goff + 1 + 16 > b.len() {
                return None;
            }
            for r in 0..16 {
                rows[r] = u16::from(b[goff + 1 + r]);
            }
        }
        16 => {
            if goff + 1 + 32 > b.len() {
                return None;
            }
            for r in 0..16 {
                rows[r] = u16::from_le_bytes([b[goff + 1 + r * 2], b[goff + 2 + r * 2]]);
            }
        }
        _ => return None,
    }
    Some(GlyphRef { width, rows })
}

/// Reassemble the `/system/fonts/unifont.NNN` chunks and install the blob.
/// Called once during boot after the filesystem module is up.  Best-effort: a
/// missing font simply leaves non-ASCII text rendering as missing-glyph boxes.
pub fn load_from_fs() -> bool {
    let mut blob: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    let mut chunk = alloc::vec![0u8; CHUNK_BYTES];
    let mut i = 0usize;
    while i < MAX_CHUNKS {
        // Build "/system/fonts/unifont.NNN" (3-digit zero-padded index).
        let mut path = alloc::string::String::from("/system/fonts/unifont.");
        path.push((b'0' + (i / 100 % 10) as u8) as char);
        path.push((b'0' + (i / 10 % 10) as u8) as char);
        path.push((b'0' + (i % 10) as u8) as char);
        match crate::kernel::fs::read_file_path(&path, &mut chunk) {
            Ok(len) => {
                blob.extend_from_slice(&chunk[..len]);
                i += 1;
            }
            Err(_) => break,
        }
    }
    if blob.is_empty() {
        return false;
    }
    install(blob)
}

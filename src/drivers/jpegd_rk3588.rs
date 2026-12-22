//! RK3588 hardware JPEG decoder (`jpegd@fdb90000`, "rkv-jpeg-decoder-v1").
//!
//! 2026-12-07, 5B board: a UVC camera delivered clean 1080p MJPEG at 30 fps
//! over the new EHCI path and `camera stream` showed 3 fps, because every
//! frame went through the single-core software decoder (`kernel/jpeg.rs`),
//! an XRGB->RGB888 repack and a CPU scale. This block decodes a baseline
//! JPEG straight to packed RGB888, so the first two passes disappear.
//!
//! There is NO mainline Linux driver for this block. Everything here is
//! taken from Rockchip's own sources:
//!   - register layout: `mpp/hal/vpu/jpegd/hal_jpegd_rkv_reg.h` (JpegRegSet,
//!     42 words) and the register values `hal_jpegd_rkv.c` builds;
//!   - table memory layout: `hal_jpegd_vpu7xx_com.{c,h}`
//!     (`jpegd_vpu7xx_write_qtbl` / `_write_htbl`);
//!   - start / interrupt / reset sequence: vendor kernel
//!     `drivers/video/rockchip/mpp/mpp_jpgdec.c`;
//!   - address, clocks, resets: vendor `rk3588s.dtsi` + mainline
//!     `clk-rk3588.c` / `rst-rk3588.c`.
//!
//! Scope: 8-bit baseline (SOF0), three components, one scan, width a multiple
//! of 16 and height a multiple of 8 (so the decoder's stride equals the
//! packed row and no row is padded). Anything else is refused and the caller
//! keeps the software decoder. A frame with no DHT gets the standard tables
//! (UVC cameras commonly omit them), like `jpegd_setup_default_dht`.
//!
//! The decoder's IOMMU (`jpegd_mmu`, +0x480) is left in its reset state
//! (paging off), so every address programmed is physical and must be below
//! 4 GiB.
//!
//! Trust: the block is never believed on its word. The caller (`usb_uvc`)
//! decodes the first frame both ways and `probe_verdict` compares them; only
//! a match arms the hardware path, and it also settles the RGB/BGR byte
//! order, which the sources leave ambiguous.
//!
//! BOARD-UNVERIFIED. Nothing here has run on silicon.

// ── Pure part (host-tested) ─────────────────────────────────────────────────

pub const REG_NUM: usize = 42;

/// Table memory (`hal_jpegd_vpu7xx_com.h`): quantisation 3 x 64 x u16, then
/// min-code 3 x 48 x u16 (64-byte aligned), then values 3 x 192 bytes.
pub const QTBL_BYTES: usize = 8 * 8 * 2 * 3;
pub const MINCODE_OFFSET: usize = QTBL_BYTES;
pub const MINCODE_BYTES: usize = 16 * 3 * 2 * 3;
pub const VALUE_OFFSET: usize = MINCODE_OFFSET + 320; // MPP_ALIGN(288, 64)
pub const VALUE_BYTES: usize = 16 * 12 * 3;
pub const TABLE_BYTES: usize = VALUE_OFFSET + VALUE_BYTES;

/// `jpeg_mode` (reg4), `hal_jpegd_vpu7xx_com.h` `YUV_MODE`_*.
pub const MODE_420: u8 = 2;
pub const MODE_422: u8 = 3;
pub const MODE_440: u8 = 4;
pub const MODE_444: u8 = 5;
pub const MODE_411: u8 = 1;

/// Why a frame is not given to the hardware (stable numbers: they are
/// printed by `camera diag` as `hwjpeg_last_refusal`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Refuse {
    NoSoi = 1,
    Truncated = 2,
    /// Not SOF0, or not 8-bit.
    NotBaseline = 3,
    /// Not three components, or a sampling pattern the block does not take.
    Sampling = 4,
    /// Width not a multiple of 16, height not a multiple of 8, or zero.
    Geometry = 5,
    BadTable = 6,
    NoScan = 7,
    /// No EOI at the end: the frame is incomplete.
    NoEoi = 8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Huff {
    pub bits: [u8; 16],
    pub vals: [u8; 162],
}

impl Huff {
    const fn empty() -> Huff {
        Huff {
            bits: [0; 16],
            vals: [0; 162],
        }
    }
}

/// What the register and table builders need from the JPEG header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub width: u16,
    pub height: u16,
    pub mode: u8,
    /// Quantisation tables as stored in the stream (zig-zag order), by id.
    pub qt: [[u8; 64]; 4],
    /// DQT tables seen (`qtbl_entry`).
    pub qt_count: u8,
    /// Table id per component.
    pub qt_index: [u8; 3],
    pub dc: [Huff; 4],
    pub ac: [Huff; 4],
    /// Bit `2*id` = DC table `id` seen, bit `2*id+1` = AC (`htbl_entry`).
    pub ht_seen: u8,
    pub dc_index: [u8; 3],
    pub ac_index: [u8; 3],
    pub restart_interval: u16,
    /// Offset of the first entropy-coded byte (just past the SOS header).
    pub scan_offset: usize,
}

/// JPEG Annex K.3 typical Huffman tables (what a DHT-less MJPEG frame means).
const STD_DC_LUM_BITS: [u8; 16] = [0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const STD_DC_CHR_BITS: [u8; 16] = [0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const STD_AC_LUM_BITS: [u8; 16] = [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7D];
const STD_AC_CHR_BITS: [u8; 16] = [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
pub const STD_AC_LUM_VALS: [u8; 162] = [
    0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
    0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xA1, 0x08, 0x23, 0x42, 0xB1, 0xC1, 0x15, 0x52, 0xD1, 0xF0,
    0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0A, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x25, 0x26, 0x27, 0x28,
    0x29, 0x2A, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
    0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
    0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
    0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7,
    0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3, 0xC4, 0xC5,
    0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA, 0xE1, 0xE2,
    0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF1, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];
pub const STD_AC_CHR_VALS: [u8; 162] = [
    0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
    0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xA1, 0xB1, 0xC1, 0x09, 0x23, 0x33, 0x52, 0xF0,
    0x15, 0x62, 0x72, 0xD1, 0x0A, 0x16, 0x24, 0x34, 0xE1, 0x25, 0xF1, 0x17, 0x18, 0x19, 0x1A, 0x26,
    0x27, 0x28, 0x29, 0x2A, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3A, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
    0x49, 0x4A, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
    0x69, 0x6A, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
    0x88, 0x89, 0x8A, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9A, 0xA2, 0xA3, 0xA4, 0xA5,
    0xA6, 0xA7, 0xA8, 0xA9, 0xAA, 0xB2, 0xB3, 0xB4, 0xB5, 0xB6, 0xB7, 0xB8, 0xB9, 0xBA, 0xC2, 0xC3,
    0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9, 0xCA, 0xD2, 0xD3, 0xD4, 0xD5, 0xD6, 0xD7, 0xD8, 0xD9, 0xDA,
    0xE2, 0xE3, 0xE4, 0xE5, 0xE6, 0xE7, 0xE8, 0xE9, 0xEA, 0xF2, 0xF3, 0xF4, 0xF5, 0xF6, 0xF7, 0xF8,
    0xF9, 0xFA,
];

fn std_huff(bits: [u8; 16], vals: &[u8]) -> Huff {
    let mut h = Huff::empty();
    h.bits = bits;
    h.vals[..vals.len()].copy_from_slice(vals);
    h
}

fn std_dc_vals() -> [u8; 12] {
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]
}

/// Zig-zag position -> raster position (JPEG Figure A.6).
pub const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

fn be16(d: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(*d.get(at)?) << 8 | usize::from(*d.get(at + 1)?))
}

/// The frame ends in EOI (`FF D9`), allowing up to 32 bytes of padding
/// after it (some UVC cameras pad the last payload).  A frame cut short by
/// a lost USB microframe has no EOI; the hardware block reports such a frame
/// as a fault, the software decoder fails it cleanly (board 2026-12-10, 4K
/// MJPEG over EHCI: 8 such frames switched the hardware off for the boot).
pub fn has_eoi(d: &[u8]) -> bool {
    let tail = &d[d.len().saturating_sub(34)..];
    tail.windows(2).any(|w| w == [0xFF, 0xD9])
}

/// Read the header of one JPEG frame up to and including its SOS marker.
pub fn parse(d: &[u8]) -> Result<Header, Refuse> {
    if d.len() < 4 || d[0] != 0xFF || d[1] != 0xD8 {
        return Err(Refuse::NoSoi);
    }
    let mut h = Header {
        width: 0,
        height: 0,
        mode: 0,
        qt: [[0; 64]; 4],
        qt_count: 0,
        qt_index: [0; 3],
        dc: [Huff::empty(), Huff::empty(), Huff::empty(), Huff::empty()],
        ac: [Huff::empty(), Huff::empty(), Huff::empty(), Huff::empty()],
        ht_seen: 0,
        dc_index: [0; 3],
        ac_index: [0; 3],
        restart_interval: 0,
        scan_offset: 0,
    };
    let mut comp_id = [0u8; 3];
    let mut sof = false;
    let mut p = 2usize;
    loop {
        // Marker: 0xFF, optional fill 0xFFs, then the code.
        if *d.get(p).ok_or(Refuse::Truncated)? != 0xFF {
            return Err(Refuse::NoScan);
        }
        while *d.get(p + 1).ok_or(Refuse::Truncated)? == 0xFF {
            p += 1;
        }
        let m = d[p + 1];
        p += 2;
        if m == 0xD8 || (0xD0..=0xD7).contains(&m) || m == 0x01 {
            continue; // no length
        }
        if m == 0xD9 {
            return Err(Refuse::NoScan);
        }
        let len = be16(d, p).ok_or(Refuse::Truncated)?;
        if len < 2 || p + len > d.len() {
            return Err(Refuse::Truncated);
        }
        let seg = &d[p + 2..p + len];
        match m {
            0xC0 => {
                if seg.len() < 6 || seg[0] != 8 {
                    return Err(Refuse::NotBaseline);
                }
                if seg[5] != 3 || seg.len() < 6 + 9 {
                    return Err(Refuse::Sampling);
                }
                h.height = u16::from(seg[1]) << 8 | u16::from(seg[2]);
                h.width = u16::from(seg[3]) << 8 | u16::from(seg[4]);
                let mut hv = [(0u8, 0u8); 3];
                for c in 0..3 {
                    comp_id[c] = seg[6 + 3 * c];
                    hv[c] = (seg[7 + 3 * c] >> 4, seg[7 + 3 * c] & 0xF);
                    let tq = seg[8 + 3 * c];
                    if tq > 3 {
                        return Err(Refuse::BadTable);
                    }
                    h.qt_index[c] = tq;
                }
                if hv[1] != (1, 1) || hv[2] != (1, 1) {
                    return Err(Refuse::Sampling);
                }
                h.mode = match hv[0] {
                    (2, 2) => MODE_420,
                    (2, 1) => MODE_422,
                    (1, 2) => MODE_440,
                    (1, 1) => MODE_444,
                    (4, 1) => MODE_411,
                    _ => return Err(Refuse::Sampling),
                };
                if h.width == 0
                    || h.height == 0
                    || !h.width.is_multiple_of(16)
                    || !h.height.is_multiple_of(8)
                {
                    return Err(Refuse::Geometry);
                }
                sof = true;
            }
            // Any other frame type: progressive, lossless, arithmetic, 12-bit.
            0xC1..=0xC3 | 0xC5..=0xCB | 0xCD..=0xCF => return Err(Refuse::NotBaseline),
            0xDB => {
                let mut q = 0usize;
                while q < seg.len() {
                    let (pq, tq) = (seg[q] >> 4, usize::from(seg[q] & 0xF));
                    if pq != 0 || tq > 3 || q + 65 > seg.len() {
                        return Err(Refuse::BadTable);
                    }
                    h.qt[tq].copy_from_slice(&seg[q + 1..q + 65]);
                    h.qt_count = h.qt_count.saturating_add(1);
                    q += 65;
                }
            }
            0xC4 => {
                let mut q = 0usize;
                while q < seg.len() {
                    let (tc, th) = (seg[q] >> 4, usize::from(seg[q] & 0xF));
                    if tc > 1 || th > 3 || q + 17 > seg.len() {
                        return Err(Refuse::BadTable);
                    }
                    let mut t = Huff::empty();
                    t.bits.copy_from_slice(&seg[q + 1..q + 17]);
                    let n: usize = t.bits.iter().map(|&b| usize::from(b)).sum();
                    let cap = if tc == 0 { 12 } else { 162 };
                    if n > cap || q + 17 + n > seg.len() {
                        return Err(Refuse::BadTable);
                    }
                    t.vals[..n].copy_from_slice(&seg[q + 17..q + 17 + n]);
                    if tc == 0 {
                        h.dc[th] = t;
                        h.ht_seen |= 1 << (th * 2);
                    } else {
                        h.ac[th] = t;
                        h.ht_seen |= 1 << (th * 2 + 1);
                    }
                    q += 17 + n;
                }
            }
            0xDD => {
                if seg.len() < 2 {
                    return Err(Refuse::Truncated);
                }
                h.restart_interval = u16::from(seg[0]) << 8 | u16::from(seg[1]);
            }
            0xDA => {
                if !sof {
                    return Err(Refuse::NoScan);
                }
                if seg.is_empty() || seg[0] != 3 || seg.len() < 1 + 6 + 3 {
                    return Err(Refuse::Sampling);
                }
                for c in 0..3 {
                    let (cs, t) = (seg[1 + 2 * c], seg[2 + 2 * c]);
                    // Scan components in frame order (one interleaved scan).
                    if cs != comp_id[c] || t >> 4 > 3 || t & 0xF > 3 {
                        return Err(Refuse::Sampling);
                    }
                    h.dc_index[c] = t >> 4;
                    h.ac_index[c] = t & 0xF;
                }
                if h.ht_seen == 0 {
                    h.dc[0] = std_huff(STD_DC_LUM_BITS, &std_dc_vals());
                    h.dc[1] = std_huff(STD_DC_CHR_BITS, &std_dc_vals());
                    h.ac[0] = std_huff(STD_AC_LUM_BITS, &STD_AC_LUM_VALS);
                    h.ac[1] = std_huff(STD_AC_CHR_BITS, &STD_AC_CHR_VALS);
                    h.ht_seen = 0x0F;
                }
                for c in 0..3 {
                    let need = (1u8 << (h.dc_index[c] * 2)) | (1u8 << (h.ac_index[c] * 2 + 1));
                    if h.ht_seen & need != need {
                        return Err(Refuse::BadTable);
                    }
                }
                h.scan_offset = p + len;
                if h.scan_offset >= d.len() {
                    return Err(Refuse::Truncated);
                }
                return Ok(h);
            }
            _ => {}
        }
        p += len;
    }
}

/// `jpegd_vpu7xx_write_htbl`'s min-code / accumulated-address pass for one
/// table: returns (`min_code`[16], `acc_addr`[16]).
fn mincode(bits: &[u8; 16]) -> ([u16; 16], [u16; 16]) {
    let mut min = [0u16; 16];
    let mut acc = [0u16; 16];
    let mut code: u16 = 0;
    let mut addr: u16 = 0;
    for j in 0..16 {
        let len = u16::from(bits[j]);
        if len == 0 && j > 0 {
            let prev = min[j - 1] << 1;
            min[j] = if code > prev { code } else { prev };
        } else {
            min[j] = code;
        }
        code = code.wrapping_add(len);
        addr = addr.wrapping_add(len);
        acc[j] = addr;
        code <<= 1;
    }
    min[0] = if bits[15] != 0 {
        min[15].wrapping_add(u16::from(bits[15])).wrapping_sub(1)
    } else {
        min[15]
    };
    (min, acc)
}

/// Fill the decoder's table memory (`jpegd_vpu7xx_write_qtbl` +
/// `jpegd_vpu7xx_write_htbl`): three raster-order u16 quantisation tables,
/// then per component DC min-codes, DC addresses, AC min-codes, AC
/// addresses, then per component 12 DC + 4 pad + 162 AC values + pad = 192.
/// Components 1 and 2 share component 1's Huffman tables, as MPP does.
pub fn build_tables(h: &Header, t: &mut [u8; TABLE_BYTES]) {
    t.fill(0);
    for c in 0..3 {
        let q = &h.qt[usize::from(h.qt_index[c])];
        for i in 0..64 {
            let at = c * 128 + usize::from(ZIGZAG[i]) * 2;
            t[at..at + 2].copy_from_slice(&u16::from(q[i]).to_le_bytes());
        }
    }
    let mut m = MINCODE_OFFSET;
    for c in 0..3 {
        let k = if c == 0 { 0 } else { 1 };
        let dc = &h.dc[usize::from(h.dc_index[k])];
        let ac = &h.ac[usize::from(h.ac_index[k])];
        for tbl in [dc, ac] {
            let (min, acc) = mincode(&tbl.bits);
            for v in min {
                t[m..m + 2].copy_from_slice(&v.to_le_bytes());
                m += 2;
            }
            for i in 0..8 {
                let v = acc[2 * i] | (acc[2 * i + 1] << 8);
                t[m..m + 2].copy_from_slice(&v.to_le_bytes());
                m += 2;
            }
        }
        let v = VALUE_OFFSET + c * 192;
        t[v..v + 12].copy_from_slice(&dc.vals[..12]);
        t[v + 16..v + 16 + 162].copy_from_slice(&ac.vals);
    }
}

/// Bytes of one decoded row and rows the block may write: RGB888 at a
/// 16-pixel-aligned width; a 4:2:0 / 4:4:0 picture is decoded in 16-row MCUs.
pub fn out_geometry(h: &Header) -> (usize, usize) {
    let w = usize::from(h.width);
    let rows = usize::from(h.height).div_ceil(16) * 16;
    (w * 3, rows)
}

/// `fill_bottom` of MPP's `jpeg_judge_yuv_mode` (4:2:2, 4:1:1 and 4:4:4
/// only): the height leaves 1..=8 rows in the last 16.
pub fn fill_down(h: &Header) -> bool {
    matches!(h.mode, MODE_422 | MODE_411 | MODE_444) && (1..=8).contains(&(h.height & 0xF))
}

pub const INT_START: u32 = 1 << 0;
pub const INT_TIMEOUT_EN: u32 = 1 << 2;
pub const INT_BUF_EMPTY_EN: u32 = 1 << 3;
pub const INT_SOFT_RESET: u32 = 1 << 5;
pub const INT_IRQ_RAW: u32 = 1 << 6;
pub const INT_READY: u32 = 1 << 9;
pub const INT_ERRORS: u32 = (1 << 10) | (1 << 11) | (1 << 12) | (1 << 13);
pub const INT_SOFT_RESET_READY: u32 = 1 << 14;
pub const SYS_FORCE_SOFTRESET_VALID: u32 = 1 << 17;
const SYS_BGR: u32 = 1 << 23;

/// The 42 register words for one frame (`hal_jpegd_rkv.c` `setup_output_fmt`
/// + `jpegd_gen_regs`), output RGB888 raster, BT.601 full range. `strm` is
/// the PHYSICAL address of the first entropy-coded byte and `end` one past
/// the frame's last byte; the block reads from a 16-byte-aligned base, so
/// the low four bits go into `strm_start_byte`. Word 1 carries the enables
/// WITHOUT the start bit.
pub fn build_regs(
    h: &Header,
    strm: u32,
    end: u32,
    tables: u32,
    out: u32,
    bgr: bool,
) -> [u32; REG_NUM] {
    let mut r = [0u32; REG_NUM];
    r[1] = INT_TIMEOUT_EN | INT_BUF_EMPTY_EN;
    // reg2: yuv_out_format = RGB888 (1) at [29:27], yuv2rgb_range = full [31].
    r[2] = (1 << 27) | (1 << 31) | if bgr { SYS_BGR } else { 0 };
    r[3] = (u32::from(h.width) - 1) | ((u32::from(h.height) - 1) << 16);
    let qsel: u32 = if h.qt_count > 1 { 3 } else { 2 };
    let hsel: u32 = if h.ht_seen > 0x0F { 3 } else { 2 };
    r[4] = u32::from(h.mode) | (qsel << 8) | (hsel << 12);
    if h.restart_interval != 0 {
        r[4] |= (1 << 15) | ((u32::from(h.restart_interval) - 1) << 16);
    }
    // `jpeg_judge_yuv_mode`: a picture whose last MCU row is at most half
    // used has it filled, and the block then counts 16-row-aligned rows.
    let fill_down = fill_down(h);
    if fill_down {
        r[2] |= 1 << 24;
    }
    let out_h = if fill_down {
        u32::from(h.height).div_ceil(16) * 16
    } else {
        u32::from(h.height)
    };
    let y_hor = (u32::from(h.width) >> 4) * 3;
    r[5] = y_hor & 0xFFFF;
    r[6] = (y_hor * out_h) << 4;
    let mincode_len: u32 = if hsel == 2 { 2 * 6 - 1 } else { 3 * 6 - 1 };
    r[7] =
        (qsel * 8 - 1) | (mincode_len << 8) | ((hsel * 12 - 1) << 16) | (((y_hor >> 16) & 1) << 24);
    let base = strm & !0xF;
    let units = ((end - base).div_ceil(16) * 16 - 1) >> 4;
    r[8] = (strm & 0xF) | (units << 4);
    r[9] = tables;
    r[10] = tables + MINCODE_OFFSET as u32;
    r[11] = tables + VALUE_OFFSET as u32;
    r[12] = base;
    r[13] = out;
    // error_prc_mode = 1, strm_ffff_err_mode = 2, strm_other_mark_mode = 2.
    r[14] = 1 | (2 << 5) | (2 << 7);
    r[16] = 0xFF;
    // axi_perf_work_e | axi_perf_clr_e | axi_cnt_type | rd_latency_id = 0xA.
    r[30] = 1 | (1 << 1) | (1 << 3) | (0xA << 4);
    r
}

/// Comparison grid: `PROBE_GRID` x `PROBE_GRID` patches of up to 16 x 16
/// pixels, each reduced to its mean colour.
///
/// 2026-12-07 board: the first version compared single pixels and gave 6.5
/// on a plain scene (armed) and 11.0 on a detailed one (refused) with the
/// same, working decoder - two JPEG decoders differ pixel by pixel in IDCT
/// rounding and chroma interpolation, and that difference grows with scene
/// detail. Patch means cancel it; a wrong table, stride, range or byte
/// order shifts whole patches and still shows.
pub const PROBE_GRID: usize = 64;
pub const PROBE_CELLS: usize = PROBE_GRID * PROBE_GRID;

fn probe_cell(w: usize, h: usize, cell: usize) -> (usize, usize, usize, usize) {
    let (gx, gy) = (cell % PROBE_GRID, cell / PROBE_GRID);
    let (bw, bh) = ((w / PROBE_GRID).min(16), (h / PROBE_GRID).min(16));
    (gx * w / PROBE_GRID, gy * h / PROBE_GRID, bw, bh)
}

/// Patch means of the software decoder's picture (0x00RRGGBB words), packed
/// the same way. False = picture too small to compare.
pub fn probe_means_xrgb(sw: &[u32], w: usize, h: usize, out: &mut [u32; PROBE_CELLS]) -> bool {
    if w < PROBE_GRID || h < PROBE_GRID || sw.len() < w * h {
        return false;
    }
    for (cell, o) in out.iter_mut().enumerate() {
        let (x0, y0, bw, bh) = probe_cell(w, h, cell);
        let mut acc = [0u32; 3];
        for y in y0..y0 + bh {
            for &p in &sw[y * w + x0..y * w + x0 + bw] {
                acc[0] += (p >> 16) & 0xFF;
                acc[1] += (p >> 8) & 0xFF;
                acc[2] += p & 0xFF;
            }
        }
        let n = (bw * bh) as u32;
        *o = ((acc[0] / n) << 16) | ((acc[1] / n) << 8) | (acc[2] / n);
    }
    true
}

/// Compare a hardware frame (packed RGB888, row = `w * 3`) with the
/// software picture's patch means. Returns the mean absolute difference per
/// channel, x10, reading the hardware bytes as R,G,B and as B,G,R.
pub fn probe_verdict(hw: &[u8], means: &[u32; PROBE_CELLS], w: usize, h: usize) -> (u32, u32) {
    if w < PROBE_GRID || h < PROBE_GRID || hw.len() < w * h * 3 {
        return (u32::MAX, u32::MAX);
    }
    let (mut rgb, mut bgr) = (0u64, 0u64);
    for (cell, &m) in means.iter().enumerate() {
        let (x0, y0, bw, bh) = probe_cell(w, h, cell);
        let mut acc = [0u32; 3];
        for y in y0..y0 + bh {
            for px in hw[(y * w + x0) * 3..(y * w + x0 + bw) * 3].chunks_exact(3) {
                acc[0] += u32::from(px[0]);
                acc[1] += u32::from(px[1]);
                acc[2] += u32::from(px[2]);
            }
        }
        let n = (bw * bh) as u32;
        let o = [acc[0] / n, acc[1] / n, acc[2] / n];
        let s = [(m >> 16) & 0xFF, (m >> 8) & 0xFF, m & 0xFF];
        for c in 0..3 {
            rgb += u64::from(s[c].abs_diff(o[c]));
            bgr += u64::from(s[c].abs_diff(o[2 - c]));
        }
    }
    let n = (PROBE_CELLS * 3) as u64;
    ((rgb * 10 / n) as u32, (bgr * 10 / n) as u32)
}

/// Mean patch difference (x10) under which the hardware frame counts as the
/// same picture. DESIGN VALUE for patch means, not yet measured on a board
/// (the single-pixel version measured 6.5 and 11.0 with a working decoder);
/// `camera hwjpeg` prints the measured numbers and `camera hwjpeg on` is the
/// operator's override.
pub const PROBE_MATCH_X10: u32 = 60;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Rgb,
    Bgr,
    Mismatch,
}

pub fn judge(rgb_x10: u32, bgr_x10: u32) -> Verdict {
    if rgb_x10 <= PROBE_MATCH_X10 && rgb_x10 <= bgr_x10 {
        Verdict::Rgb
    } else if bgr_x10 <= PROBE_MATCH_X10 {
        Verdict::Bgr
    } else {
        Verdict::Mismatch
    }
}

// ── Hardware side ───────────────────────────────────────────────────────────

#[cfg(all(target_os = "none", feature = "soc-rk3588"))]
pub mod hw {
    use super::*;
    use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

    const BASE: usize = 0xFDB9_0000;

    /// 0 = not tried yet (the next frame is the comparison), 1 = armed,
    /// 2 = off (refused by the comparison, by the operator, or after faults).
    static STATE: AtomicU8 = AtomicU8::new(0);
    static BGR: AtomicBool = AtomicBool::new(false);
    static UP: AtomicU8 = AtomicU8::new(0); // 0 untried, 1 up, 2 absent
    pub static FRAMES: AtomicU32 = AtomicU32::new(0);
    pub static FAULTS: AtomicU32 = AtomicU32::new(0);
    /// Faults since the last good hardware frame.  The off-switch counts
    /// THESE, not `FAULTS` (board 2026-12-10: 8 faults spread over ~170 good
    /// 4K frames latched the block off and the stream fell 22 -> 6 fps).
    pub static FAULTS_IN_ROW: AtomicU32 = AtomicU32::new(0);
    pub static LAST_STATUS: AtomicU32 = AtomicU32::new(0);
    pub static LAST_REFUSAL: AtomicU8 = AtomicU8::new(0);
    pub static LAST_US: AtomicU32 = AtomicU32::new(0);
    /// The last good frame was written by the block straight into the
    /// caller's buffer (no copy).
    pub static DIRECT: AtomicBool = AtomicBool::new(false);
    pub static PROBE_RGB_X10: AtomicU32 = AtomicU32::new(0);
    pub static PROBE_BGR_X10: AtomicU32 = AtomicU32::new(0);

    #[repr(C, align(64))]
    struct Tables([u8; TABLE_BYTES]);
    static mut TABLES: Tables = Tables([0; TABLE_BYTES]);

    pub const UNTRIED: u8 = 0;
    pub const ARMED: u8 = 1;
    pub const OFF: u8 = 2;

    pub fn state() -> u8 {
        STATE.load(Ordering::Relaxed)
    }
    pub fn set_state(s: u8) {
        STATE.store(s, Ordering::Relaxed);
    }
    pub fn bgr() -> bool {
        BGR.load(Ordering::Relaxed)
    }
    /// The comparison found the picture with red and blue exchanged: ask the
    /// block for the other byte order from now on.
    pub fn flip_order() {
        BGR.fetch_xor(true, Ordering::Relaxed);
    }

    #[inline]
    unsafe fn r32(off: usize) -> u32 {
        ((BASE + off) as *const u32).read_volatile()
    }
    #[inline]
    unsafe fn w32(off: usize, v: u32) {
        ((BASE + off) as *mut u32).write_volatile(v);
    }
    fn now_us() -> u64 {
        let f = crate::arch::aarch64::counter_frequency_hz();
        if f == 0 {
            return 0;
        }
        crate::arch::aarch64::counter_value().saturating_mul(1_000_000) / f
    }
    fn udelay(us: u64) {
        let f = crate::arch::aarch64::counter_frequency_hz();
        if f == 0 {
            for _ in 0..(us as usize).saturating_mul(200) {
                core::hint::spin_loop();
            }
            return;
        }
        crate::arch::aarch64::wait_cycles(f.saturating_mul(us).div_ceil(1_000_000));
    }

    /// Clocks on, block reset, identity read. False = no decoder here.
    unsafe fn bring_up() -> bool {
        match UP.load(Ordering::Relaxed) {
            1 => return true,
            2 => return false,
            _ => {}
        }
        crate::drivers::cru_rk3588::jpegd_clocks_on();
        crate::drivers::cru_rk3588::jpegd_reset();
        let id = r32(0);
        let ok = id != 0 && id != 0xFFFF_FFFF;
        UP.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write(b"nexusai: jpegd: hardware JPEG decoder id=0x");
        uart.write_hex_u64(u64::from(id));
        uart.write_line(if ok {
            ""
        } else {
            " (absent - software decode)"
        });
        ok
    }

    /// `jpgdec_reset`: soft reset, then the CRU resets ("don't skip this or
    /// iommu won't work after reset"), interrupt word cleared.
    unsafe fn reset() {
        let st = r32(0x04);
        if st & INT_START == 0 {
            w32(0x08, SYS_FORCE_SOFTRESET_VALID);
        }
        w32(0x04, st | INT_SOFT_RESET);
        for _ in 0..200 {
            if r32(0x04) & INT_SOFT_RESET_READY != 0 {
                break;
            }
            udelay(10);
        }
        crate::drivers::cru_rk3588::jpegd_reset();
        w32(0x04, 0);
    }

    /// Decode `jpeg` to packed RGB888 in `out` through `scratch` (the
    /// decoder's DMA target: 64-byte aligned, below 4 GiB). Returns the
    /// picture size. `Err` = this frame was not decoded by the hardware; the
    /// caller decodes it in software.
    pub unsafe fn decode(
        jpeg: &[u8],
        scratch: &mut [u32],
        out: &mut [u8],
    ) -> Result<(usize, usize), ()> {
        if !has_eoi(jpeg) {
            LAST_REFUSAL.store(Refuse::NoEoi as u8, Ordering::Relaxed);
            return Err(());
        }
        let h = match parse(jpeg) {
            Ok(h) => h,
            Err(e) => {
                LAST_REFUSAL.store(e as u8, Ordering::Relaxed);
                return Err(());
            }
        };
        let (w, ht) = (usize::from(h.width), usize::from(h.height));
        let (stride, rows) = out_geometry(&h);
        // Decode straight into `out` when the block can write it (2026-12-10):
        // the output is packed RGB888 with stride w*3, the very layout of
        // `out`, so the scratch round trip was a 25 MB CPU copy per 4K frame
        // (board: "decode" 17-28 ms at 3840x2160).  `out` needs the same
        // DMA rules as the scratch: 64-byte aligned, below 4 GiB, and room
        // for the rows the block pads to a multiple of 16.
        let out_addr = out.as_mut_ptr() as usize;
        let direct = out_addr % 64 == 0
            && out.len() >= stride * rows
            && out_addr + stride * rows <= u32::MAX as usize;
        let dst = if direct {
            out_addr
        } else {
            scratch.as_mut_ptr() as usize
        };
        let src = jpeg.as_ptr() as usize;
        let tbl = core::ptr::addr_of_mut!(TABLES) as usize;
        if (!direct && stride * rows > scratch.len() * 4)
            || out.len() < w * ht * 3
            || dst % 64 != 0
            || dst + stride * rows > u32::MAX as usize
            || src + jpeg.len() + 16 > u32::MAX as usize
            || tbl + TABLE_BYTES > u32::MAX as usize
        {
            LAST_REFUSAL.store(Refuse::Geometry as u8, Ordering::Relaxed);
            return Err(());
        }
        if !bring_up() {
            return Err(());
        }
        let t0 = now_us();
        let tables = &mut (*core::ptr::addr_of_mut!(TABLES)).0;
        build_tables(&h, tables);
        crate::arch::aarch64::flush_data_cache_range(tbl, tbl + TABLE_BYTES);
        // The frame came from the USB controller through the CPU cache (the
        // reassembler copied it): write it back before the block reads it.
        crate::arch::aarch64::flush_data_cache_range(src, src + jpeg.len());
        // Nothing of ours may sit dirty over the lines the block writes.
        crate::arch::aarch64::flush_data_cache_range(dst, dst + stride * rows);
        let regs = build_regs(
            &h,
            (src + h.scan_offset) as u32,
            (src + jpeg.len()) as u32,
            tbl as u32,
            dst as u32,
            bgr(),
        );
        for (i, v) in regs.iter().enumerate().skip(2) {
            w32(i * 4, *v);
        }
        w32(0x04, regs[1] | INT_START);
        // 1080p decodes in a few ms; 100 ms means it is not going to finish.
        let mut st = 0u32;
        for _ in 0..10_000 {
            st = r32(0x04);
            if st & INT_IRQ_RAW != 0 {
                break;
            }
            udelay(10);
        }
        w32(0x04, 0);
        LAST_STATUS.store(st, Ordering::Relaxed);
        let good = st & INT_IRQ_RAW != 0 && st & INT_READY != 0 && st & INT_ERRORS == 0;
        // `jpgdec_finish`: a frame that ended without the soft-reset-ready
        // flag needs the reset done by hand before the next one.
        if !good || st & INT_SOFT_RESET_READY == 0 {
            reset();
        }
        if !good {
            FAULTS.fetch_add(1, Ordering::Relaxed);
            FAULTS_IN_ROW.fetch_add(1, Ordering::Relaxed);
            return Err(());
        }
        crate::arch::aarch64::invalidate_data_cache_range(dst, dst + stride * ht);
        if !direct {
            core::ptr::copy_nonoverlapping(dst as *const u8, out.as_mut_ptr(), w * ht * 3);
        }
        DIRECT.store(direct, Ordering::Relaxed);
        FRAMES.fetch_add(1, Ordering::Relaxed);
        FAULTS_IN_ROW.store(0, Ordering::Relaxed);
        LAST_US.store((now_us().saturating_sub(t0)) as u32, Ordering::Relaxed);
        Ok((w, ht))
    }
}

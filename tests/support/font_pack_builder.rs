//! Std-only builder for `NXFP0001` font packs (2026-11-28), shared by the
//! font host tests.  It writes the layout documented in
//! `src/kernel/font_pack.rs` with its OWN CRC-32C, so the kernel parser and
//! this writer check each other instead of sharing one implementation.
#![allow(dead_code)]

pub const HEADER_LEN: usize = 64;
pub const STRIKE_ENTRY_LEN: usize = 24;
pub const GLYPH_ENTRY_LEN: usize = 16;
pub const KERN_ENTRY_LEN: usize = 12;

struct G {
    cp: u32,
    advance: u8,
    bx: i8,
    by: i8,
    w: u8,
    h: u8,
    nibbles: Vec<u8>,
}

struct S {
    box_h: u8,
    ascent: u8,
    descent: u8,
    glyphs: Vec<G>,
    kerns: Vec<(u32, u32, i8)>,
}

pub struct PackBuilder {
    family: String,
    bold: bool,
    flags: u8,
    strikes: Vec<S>,
}

impl PackBuilder {
    pub fn new(family: &str, bold: bool) -> Self {
        Self {
            family: family.to_string(),
            bold,
            flags: 0,
            strikes: Vec::new(),
        }
    }

    pub fn flags(mut self, flags: u8) -> Self {
        self.flags = flags;
        self
    }

    /// Start a new strike; later `glyph`/`kern` calls go to it.
    pub fn strike(mut self, box_h: u8, ascent: u8, descent: u8) -> Self {
        self.strikes.push(S {
            box_h,
            ascent,
            descent,
            glyphs: Vec::new(),
            kerns: Vec::new(),
        });
        self
    }

    /// `nibbles` = `w * h` coverage values 0..=15, row-major.
    #[allow(clippy::too_many_arguments)]
    pub fn glyph(
        mut self,
        cp: char,
        advance: u8,
        bx: i8,
        by: i8,
        w: u8,
        h: u8,
        nibbles: &[u8],
    ) -> Self {
        assert_eq!(nibbles.len(), usize::from(w) * usize::from(h));
        let s = self.strikes.last_mut().expect("strike first");
        s.glyphs.push(G {
            cp: cp as u32,
            advance,
            bx,
            by,
            w,
            h,
            nibbles: nibbles.to_vec(),
        });
        self
    }

    /// A solid `w x h` glyph (every nibble 0xF) with `advance`.
    pub fn solid(self, cp: char, advance: u8, w: u8, h: u8) -> Self {
        let n = vec![0xF; usize::from(w) * usize::from(h)];
        self.glyph(cp, advance, 0, 0, w, h, &n)
    }

    pub fn kern(mut self, l: char, r: char, adj: i8) -> Self {
        self.strikes
            .last_mut()
            .expect("strike first")
            .kerns
            .push((l as u32, r as u32, adj));
        self
    }

    pub fn build(mut self) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_LEN + STRIKE_ENTRY_LEN * self.strikes.len()];
        out[..8].copy_from_slice(b"NXFP0001");
        let fam = self.family.as_bytes();
        let n = fam.len().min(24);
        out[16..16 + n].copy_from_slice(&fam[..n]);
        out[40] = u8::from(self.bold);
        out[41] = self.flags;
        out[42] = self.strikes.len() as u8;
        out[44..48].copy_from_slice(&(HEADER_LEN as u32).to_le_bytes());
        for (i, s) in self.strikes.iter_mut().enumerate() {
            s.glyphs.sort_by_key(|g| g.cp);
            s.kerns.sort_by_key(|k| (k.0, k.1));
            let glyph_off = out.len();
            let kern_off = glyph_off + GLYPH_ENTRY_LEN * s.glyphs.len();
            let bitmap_off = kern_off + KERN_ENTRY_LEN * s.kerns.len();
            let mut bitmaps: Vec<u8> = Vec::new();
            for g in &s.glyphs {
                out.extend_from_slice(&g.cp.to_le_bytes());
                out.extend_from_slice(&[g.advance, g.bx as u8, g.by as u8, g.w, g.h, 0, 0, 0]);
                out.extend_from_slice(&(bitmaps.len() as u32).to_le_bytes());
                let w = usize::from(g.w);
                for row in g.nibbles.chunks(w.max(1)) {
                    for pair in row.chunks(2) {
                        bitmaps.push((pair[0] << 4) | pair.get(1).copied().unwrap_or(0));
                    }
                }
            }
            for k in &s.kerns {
                out.extend_from_slice(&k.0.to_le_bytes());
                out.extend_from_slice(&k.1.to_le_bytes());
                out.extend_from_slice(&[k.2 as u8, 0, 0, 0]);
            }
            out.extend_from_slice(&bitmaps);
            let e = HEADER_LEN + STRIKE_ENTRY_LEN * i;
            out[e] = s.box_h;
            out[e + 1] = s.ascent;
            out[e + 2] = s.descent;
            out[e + 4..e + 6].copy_from_slice(&(s.glyphs.len() as u16).to_le_bytes());
            out[e + 8..e + 12].copy_from_slice(&(s.kerns.len() as u32).to_le_bytes());
            out[e + 12..e + 16].copy_from_slice(&(glyph_off as u32).to_le_bytes());
            out[e + 16..e + 20].copy_from_slice(&(kern_off as u32).to_le_bytes());
            out[e + 20..e + 24].copy_from_slice(&(bitmap_off as u32).to_le_bytes());
        }
        let len = out.len() as u32;
        out[8..12].copy_from_slice(&len.to_le_bytes());
        refix_crc(&mut out);
        out
    }
}

/// Recompute the header CRC after a deliberate mutation.
pub fn refix_crc(bytes: &mut [u8]) {
    bytes[12..16].copy_from_slice(&[0; 4]);
    let crc = crc32c_bitwise(bytes);
    bytes[12..16].copy_from_slice(&crc.to_le_bytes());
}

/// Bitwise CRC-32C (Castagnoli, reflected 0x82F63B78) - deliberately not the
/// kernel's table version.
pub fn crc32c_bitwise(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82F6_3B78
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

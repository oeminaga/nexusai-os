// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852B firmware elements (2026-12-16, pure, host-tested).
//!
//! Current rtw89 does not compile the 8852B BB/RF parameter tables into the
//! driver any more: they are appended to `rtw8852b_fw-2.bin` after the
//! multi-firmware (MFW) images as 16-byte aligned elements, and the chip
//! declares which ones it needs (`needed_fw_elms` =
//! `RTW89_AX_GEN_DEF_NEEDED_FW_ELEMENTS_NO_6GHZ | INTL_TRANSITION`).  This
//! is a zero-copy port of fw.c `rtw89_mfw_get_size`,
//! `__rtw89_fw_recognize_elements` and `rtw89_build_phy_tbl_from_elm`,
//! plus phy.c `rtw89_phy_sel_headline` / `rtw89_phy_init_reg` (the
//! RFE/CV headline and IF/ELIF/ELSE/END/CHECK condition walk), from
//! torvalds/linux master fetched 2026-12-16 (Copyright(c) 2019-2022
//! Realtek Corporation, GPL-2.0 OR BSD-3-Clause).
//!
//! Layout (fw.h `struct rtw89_fw_element_hdr`, 32 bytes): id u32, size u32
//! (payload after the header), ver[4], aid u16, rsvd u16, rsvd u32 x2, then
//! an 8-byte union prefix (`reg2.idx` for radio tables, `txpwr.rfe_type` /
//! `ent_sz` / `num_ents` for power tables).  Register tables are
//! `{addr u32, data u32}` pairs after the header; `n = size / 8`.
//! The first element after the MFW images starts at
//! `ALIGN(last_info.shift + last_info.size, 16)`.  The real firmware file
//! is walked by `tests/kernel_unit_tests.rs` when `.state/rtw89/` holds it.

pub const ELEMENT_ALIGN: usize = 16;
pub const ELEMENT_HDR_LEN: usize = 32;

pub const ID_BBMCU0: u32 = 0;
pub const ID_BB_REG: u32 = 2;
pub const ID_BB_GAIN: u32 = 3;
pub const ID_RADIO_A: u32 = 4;
pub const ID_RADIO_B: u32 = 5;
pub const ID_RF_NCTL: u32 = 8;
pub const ID_TXPWR_BYRATE: u32 = 9;
pub const ID_TXPWR_LMT_2GHZ: u32 = 10;
pub const ID_TXPWR_LMT_5GHZ: u32 = 11;
pub const ID_TXPWR_LMT_RU_2GHZ: u32 = 13;
pub const ID_TXPWR_LMT_RU_5GHZ: u32 = 14;
pub const ID_TX_SHAPE_LMT: u32 = 16;
pub const ID_TX_SHAPE_LMT_RU: u32 = 17;
pub const ID_TXPWR_TRK: u32 = 18;
pub const ID_REGD: u32 = 20;

/// `RTW89_AX_GEN_DEF_NEEDED_FW_ELEMENTS_NO_6GHZ` (fw.h).
pub const NEEDED_NO_6GHZ: u32 = (1 << ID_BB_REG)
    | (1 << ID_RADIO_A)
    | (1 << ID_RADIO_B)
    | (1 << ID_RF_NCTL)
    | (1 << ID_TXPWR_BYRATE)
    | (1 << ID_TXPWR_LMT_2GHZ)
    | (1 << ID_TXPWR_LMT_5GHZ)
    | (1 << ID_TXPWR_LMT_RU_2GHZ)
    | (1 << ID_TXPWR_LMT_RU_5GHZ)
    | (1 << ID_TX_SHAPE_LMT)
    | (1 << ID_TX_SHAPE_LMT_RU)
    | (1 << ID_TXPWR_TRK);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElmError {
    /// Not an MFW file (first byte != 0xFF) or truncated MFW header.
    NotMfw,
    /// A needed element is missing (bit = element id).
    Missing(u32),
}

fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

/// `rtw89_mfw_get_size` aligned: offset of the first element.
pub fn elements_offset(file: &[u8]) -> Result<usize, ElmError> {
    if file.len() < 16 || file[0] != 0xFF {
        return Err(ElmError::NotMfw);
    }
    let nr = file[1] as usize;
    if nr == 0 || file.len() < 16 + 16 * nr {
        return Err(ElmError::NotMfw);
    }
    let info = 16 + 16 * (nr - 1);
    let shift = le32(file, info + 4) as usize;
    let size = le32(file, info + 8) as usize;
    let end = shift.checked_add(size).ok_or(ElmError::NotMfw)?;
    if end > file.len() {
        return Err(ElmError::NotMfw);
    }
    Ok((end + ELEMENT_ALIGN - 1) & !(ELEMENT_ALIGN - 1))
}

/// One element.
#[derive(Clone, Copy, Debug)]
pub struct Element<'a> {
    pub id: u32,
    pub ver: [u8; 4],
    pub aid: u16,
    /// The 8-byte union prefix (`u.common.priv`, `u.reg2.idx`, ...).
    pub prefix: [u8; 8],
    /// `size` bytes after the 32-byte header.
    pub body: &'a [u8],
}

/// Iterator of `__rtw89_fw_recognize_elements`: stops at the first element
/// that would run past the file ("firmware element size exceeds").
#[derive(Clone)]
pub struct Elements<'a> {
    file: &'a [u8],
    off: usize,
}

pub fn elements(file: &[u8]) -> Result<Elements<'_>, ElmError> {
    Ok(Elements {
        file,
        off: elements_offset(file)?,
    })
}

impl<'a> Iterator for Elements<'a> {
    type Item = Element<'a>;
    fn next(&mut self) -> Option<Element<'a>> {
        let f = self.file;
        let o = self.off;
        // `while (offset + sizeof(*hdr) < firmware->size)`
        if o.checked_add(ELEMENT_HDR_LEN)? >= f.len() {
            return None;
        }
        let size = le32(f, o + 4) as usize;
        // `if (offset + elm_size >= firmware->size) break;` - and the
        // payload itself must fit.
        let end = o.checked_add(ELEMENT_HDR_LEN)?.checked_add(size)?;
        if o + size >= f.len() || end > f.len() {
            return None;
        }
        let mut ver = [0u8; 4];
        ver.copy_from_slice(&f[o + 8..o + 12]);
        let mut prefix = [0u8; 8];
        prefix.copy_from_slice(&f[o + 24..o + 32]);
        let e = Element {
            id: le32(f, o),
            ver,
            aid: u16::from_le_bytes([f[o + 12], f[o + 13]]),
            prefix,
            body: &f[o + ELEMENT_HDR_LEN..end],
        };
        self.off = (end + ELEMENT_ALIGN - 1) & !(ELEMENT_ALIGN - 1);
        Some(e)
    }
}

/// A register table (`struct rtw89_phy_table`) over element bytes.
#[derive(Clone, Copy, Debug)]
pub struct PhyTable<'a> {
    regs: &'a [u8],
    /// `reg2.idx` for radio tables (RF path), 0 otherwise.
    pub rf_path: u8,
    pub ver: [u8; 4],
}

impl<'a> PhyTable<'a> {
    pub fn from_element(e: &Element<'a>) -> Self {
        let n = e.body.len() / 8;
        Self {
            regs: &e.body[..n * 8],
            rf_path: e.prefix[0],
            ver: e.ver,
        }
    }
    /// Build from raw `{addr, data}` little-endian pairs (tests).
    pub fn from_raw(regs: &'a [u8], rf_path: u8) -> Self {
        Self {
            regs: &regs[..regs.len() / 8 * 8],
            rf_path,
            ver: [0; 4],
        }
    }
    pub fn n_regs(&self) -> usize {
        self.regs.len() / 8
    }
    pub fn reg(&self, i: usize) -> (u32, u32) {
        (le32(self.regs, i * 8), le32(self.regs, i * 8 + 4))
    }
}

/// The element set the 8852B uses (`struct rtw89_fw_elm_info` subset).
#[derive(Clone, Copy, Debug, Default)]
pub struct Tables<'a> {
    pub bb: Option<PhyTable<'a>>,
    pub bb_gain: Option<PhyTable<'a>>,
    pub radio: [Option<PhyTable<'a>>; 2],
    pub nctl: Option<PhyTable<'a>>,
    pub txpwr_trk: Option<Element<'a>>,
    /// Bit per recognised element id.
    pub found: u32,
}

/// `rtw89_fw_recognize_elements` for the PHY tables: first element of each
/// id wins ("ignore if an element is existing"); an element whose `aid` is
/// non-zero and differs from `hal_aid` is skipped.  TX power tables are
/// only recorded in `found` here (they are selected by RFE type at use).
pub fn collect<'a>(file: &'a [u8], hal_aid: u16) -> Result<Tables<'a>, ElmError> {
    let mut t = Tables::default();
    for e in elements(file)? {
        if e.id >= 32 {
            continue;
        }
        if e.aid != 0 && e.aid != hal_aid {
            continue;
        }
        let slot = match e.id {
            ID_BB_REG => &mut t.bb,
            ID_BB_GAIN => &mut t.bb_gain,
            ID_RADIO_A | ID_RADIO_B => {
                let idx = e.prefix[0] as usize;
                if idx >= 2 {
                    continue;
                }
                &mut t.radio[idx]
            }
            ID_RF_NCTL => &mut t.nctl,
            ID_TXPWR_TRK => {
                if t.txpwr_trk.is_none() {
                    t.txpwr_trk = Some(e);
                }
                t.found |= 1 << e.id;
                continue;
            }
            _ => {
                t.found |= 1 << e.id;
                continue;
            }
        };
        if slot.is_none() {
            *slot = Some(PhyTable::from_element(&e));
        }
        t.found |= 1 << e.id;
    }
    let missing = NEEDED_NO_6GHZ & !t.found;
    if missing != 0 {
        return Err(ElmError::Missing(missing));
    }
    Ok(t)
}

// ── phy.h condition encoding ─────────────────────────────────────────────
pub const PHY_HEADLINE_VALID: u32 = 0xF;
pub const PHY_COND_BRANCH_IF: u32 = 0x8;
pub const PHY_COND_BRANCH_ELIF: u32 = 0x9;
pub const PHY_COND_BRANCH_ELSE: u32 = 0xA;
pub const PHY_COND_BRANCH_END: u32 = 0xB;
pub const PHY_COND_CHECK: u32 = 0x4;
pub const PHY_COND_DONT_CARE: u8 = 0xFF;

fn headline(addr: u32) -> u32 {
    addr >> 28
}
fn target(addr: u32) -> u32 {
    addr & 0x0FFF_FFFF
}
fn compare(rfe: u8, cv: u8) -> u32 {
    (u32::from(rfe) << 16) | u32::from(cv)
}
fn cond_rfe(addr: u32) -> u8 {
    (addr >> 16) as u8
}
fn cond_cv(addr: u32) -> u8 {
    addr as u8
}

/// `rtw89_phy_sel_headline`: (headline_size, headline_idx), or `Err` for
/// "invalid PHY package".
pub fn sel_headline(t: &PhyTable<'_>, rfe: u8, cv: u8) -> Result<(usize, usize), ()> {
    let n = t.n_regs();
    let mut size = 0;
    while size < n && headline(t.reg(size).0) == PHY_HEADLINE_VALID {
        size += 1;
    }
    if size == 0 {
        return Ok((0, 0));
    }
    // case 1: RFE match, CV match
    let c = compare(rfe, cv);
    if let Some(i) = (0..size).find(|&i| target(t.reg(i).0) == c) {
        return Ok((size, i));
    }
    // case 2: RFE match, CV don't care
    let c = compare(rfe, PHY_COND_DONT_CARE);
    if let Some(i) = (0..size).find(|&i| target(t.reg(i).0) == c) {
        return Ok((size, i));
    }
    // case 3: RFE match, CV max in table; case 4: RFE don't care, CV max
    for want in [rfe, PHY_COND_DONT_CARE] {
        let mut cv_max = 0u8;
        let mut hit = None;
        for i in 0..size {
            let a = t.reg(i).0;
            if cond_rfe(a) == want && cond_cv(a) >= cv_max {
                cv_max = cond_cv(a);
                hit = Some(i);
            }
        }
        if let Some(i) = hit {
            return Ok((size, i));
        }
    }
    Err(())
}

/// Why `walk` stopped early.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WalkError {
    /// No headline matches (rfe, cv): "invalid PHY package".
    InvalidPackage,
    /// An ELSE was reached with no branch taken: "failed to load CR".
    NoBranch { index: usize },
}

/// `rtw89_phy_init_reg`: call `cfg(addr, data)` for every register the
/// (rfe, cv) selection keeps, in table order.
pub fn walk(
    t: &PhyTable<'_>,
    rfe: u8,
    cv: u8,
    mut cfg: impl FnMut(u32, u32),
) -> Result<(), WalkError> {
    let (hl_size, hl_idx) = sel_headline(t, rfe, cv).map_err(|()| WalkError::InvalidPackage)?;
    let cfg_target = if hl_size == 0 {
        // no headline: rtw89 reads regs[0] (any value); only CHECK lines
        // compare against it and a table without headlines has none.
        target(t.reg(0).0)
    } else {
        target(t.reg(hl_idx).0)
    };
    let mut tgt = 0u32;
    let mut is_matched = true;
    let mut target_found = false;
    for i in hl_size..t.n_regs() {
        let (addr, data) = t.reg(i);
        match headline(addr) {
            PHY_COND_BRANCH_IF | PHY_COND_BRANCH_ELIF => tgt = target(addr),
            PHY_COND_BRANCH_ELSE => {
                is_matched = false;
                if !target_found {
                    return Err(WalkError::NoBranch { index: i });
                }
            }
            PHY_COND_BRANCH_END => {
                is_matched = true;
                target_found = false;
            }
            PHY_COND_CHECK => {
                if target_found {
                    is_matched = false;
                } else if tgt == cfg_target {
                    is_matched = true;
                    target_found = true;
                } else {
                    is_matched = false;
                    target_found = false;
                }
            }
            _ => {
                if is_matched {
                    cfg(addr, data);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    fn regs(pairs: &[(u32, u32)]) -> Vec<u8> {
        let mut v = Vec::new();
        for &(a, d) in pairs {
            v.extend_from_slice(&a.to_le_bytes());
            v.extend_from_slice(&d.to_le_bytes());
        }
        v
    }

    #[test]
    fn headline_cases() {
        // headlines rfe 1 cv 0, rfe 1 cv 2, rfe 0xff cv 5
        let b = regs(&[
            (0xF001_0000, 0),
            (0xF001_0002, 0),
            (0xF0FF_0005, 0),
            (0x1234, 1),
        ]);
        let t = PhyTable::from_raw(&b, 0);
        assert_eq!(sel_headline(&t, 1, 2), Ok((3, 1))); // exact
        assert_eq!(sel_headline(&t, 1, 9), Ok((3, 1))); // rfe match, cv max
        assert_eq!(sel_headline(&t, 7, 0), Ok((3, 2))); // don't care
        let b = regs(&[(0xF001_0000, 0), (0x1234, 1)]);
        let t = PhyTable::from_raw(&b, 0);
        assert_eq!(sel_headline(&t, 3, 0), Err(()));
    }

    #[test]
    fn branch_walk_takes_matching_branch_only() {
        let b = regs(&[
            (0xF001_0002, 0), // headline: target 0x10002
            (0x100, 1),       // unconditional
            (0x8001_0000, 0), // IF target 0x10000
            (0x4000_0000, 0), // CHECK -> not ours
            (0x200, 2),
            (0x9001_0002, 0), // ELIF target 0x10002
            (0x4000_0000, 0), // CHECK -> ours
            (0x300, 3),
            (0xA000_0000, 0), // ELSE
            (0x400, 4),
            (0xB000_0000, 0), // END
            (0x500, 5),
        ]);
        let t = PhyTable::from_raw(&b, 0);
        let mut got = Vec::new();
        walk(&t, 1, 2, |a, d| got.push((a, d))).unwrap();
        assert_eq!(got, [(0x100, 1), (0x300, 3), (0x500, 5)]);
    }

    #[test]
    fn else_without_match_fails() {
        let b = regs(&[
            (0xF001_0002, 0),
            (0x8001_0000, 0),
            (0x4000_0000, 0),
            (0x200, 2),
            (0xA000_0000, 0),
            (0x400, 4),
            (0xB000_0000, 0),
        ]);
        let t = PhyTable::from_raw(&b, 0);
        assert_eq!(
            walk(&t, 1, 2, |_, _| {}),
            Err(WalkError::NoBranch { index: 4 })
        );
    }

    #[test]
    fn element_walk_and_collect() {
        // MFW header with one image at 32..48, then elements.
        let mut f = Vec::new();
        f.extend_from_slice(&[0xFF, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        f.extend_from_slice(&[0, 0, 0, 0]);
        f.extend_from_slice(&32u32.to_le_bytes());
        f.extend_from_slice(&16u32.to_le_bytes());
        f.extend_from_slice(&[0; 4]);
        f.resize(48, 0);
        let mut push = |f: &mut Vec<u8>, id: u32, idx: u8, body: &[u8]| {
            f.extend_from_slice(&id.to_le_bytes());
            f.extend_from_slice(&(body.len() as u32).to_le_bytes());
            f.extend_from_slice(&[1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            f.extend_from_slice(&[idx, 0, 0, 0, 0, 0, 0, 0]);
            f.extend_from_slice(body);
            while f.len() % 16 != 0 {
                f.push(0);
            }
        };
        let r = regs(&[(0x800, 0x1)]);
        for id in 0..19u32 {
            if NEEDED_NO_6GHZ & (1 << id) != 0 {
                let idx = if id == ID_RADIO_B { 1 } else { 0 };
                push(&mut f, id, idx, &r);
            }
        }
        push(&mut f, ID_BB_REG, 0, &regs(&[(0x900, 2)])); // duplicate ignored
        f.extend_from_slice(&[0; 64]);
        assert_eq!(elements_offset(&f), Ok(48));
        let t = collect(&f, 0).unwrap();
        assert_eq!(t.bb.unwrap().reg(0), (0x800, 1));
        assert_eq!(t.radio[1].unwrap().rf_path, 1);
        assert!(t.bb_gain.is_none());
        let short = &f[..48 + 40 * 3];
        assert!(matches!(collect(short, 0), Err(ElmError::Missing(_))));
    }
}

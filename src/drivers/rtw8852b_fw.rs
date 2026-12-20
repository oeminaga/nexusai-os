// SPDX-License-Identifier: GPL-2.0-only
//! RTL8852B pure helpers (2026-12-16, host-tested, BOARD-UNVERIFIED): the
//! firmware container and header parser and the eFuse physical->logical map
//! decoder of the Orange Pi 5 Plus Wi-Fi (RTL8852BE, PCIe 10ec:b852).
//!
//! Ported from mainline Linux rtw89 (drivers/net/wireless/realtek/rtw89:
//! fw.c `rtw89_mfw_recognize` / `rtw89_fw_hdr_parser_v0`, fw.h, efuse.c
//! `rtw89_dump_logical_efuse_map`, rtw8852b_common.h `rtw8852bx_efuse`),
//! Copyright(c) 2019-2020 Realtek Corporation, GPL-2.0 OR BSD-3-Clause.
//! No MMIO here: the driver glue (`wifi_rtl8852be.rs`) reads the hardware.

/// linux-firmware name rtw89 master requests for this chip
/// (`RTW8852B_FW_BASENAME` + `-<RTW8852B_FW_FORMAT_MAX>` = 2).
pub const FW_NAME: &str = "rtw89/rtw8852b_fw-2.bin";

/// Multi-firmware container signature (`RTW89_MFW_SIG`).
pub const MFW_SIG: u8 = 0xFF;
/// `enum rtw89_fw_type`: the normal (station) Wi-Fi CPU image, and the
/// "CE" variant rtw89 tries FIRST on 8852B (`try_ce_fw = true`). The
/// linux-firmware rtw8852b_fw-2.bin of 2026-12 holds only CE (5), WoWLAN
/// (3) and log-format (0xFF) entries.
pub const FW_TYPE_NORMAL: u8 = 1;
pub const FW_TYPE_NORMAL_CE: u8 = 5;
pub const FWDL_SECTION_MAX_NUM: usize = 10;
pub const FWDL_SECTION_CHKSUM_LEN: u32 = 8;
/// AX chips download in parts of this many bytes (`FWDL_SECTION_PER_PKT_LEN`).
pub const FWDL_SECTION_PER_PKT_LEN: u32 = 2020;
pub const FWDL_SECURITY_SECTION_TYPE: u8 = 9;

/// 8852B eFuse geometry (rtw8852b.c chip info).
pub const EFUSE_SEC_CTRL_SIZE: usize = 4;
pub const EFUSE_PHYSICAL_SIZE: usize = 1216;
pub const EFUSE_LOGICAL_SIZE: usize = 2048;
/// PCIe MAC address in the logical map: `rtw8852bx_efuse.e.mac_addr`
/// (0x210 rsvd + tssi/gain/power blocks + rsvd14[0xf2] end at 0x400).
pub const EFUSE_PCIE_MAC_OFFSET: usize = 0x400;
/// `rtw8852bx_efuse.rfe_type` / `xtal_k` / `country_code`.
pub const EFUSE_RFE_TYPE_OFFSET: usize = 0x2CA;
pub const EFUSE_XTAL_K_OFFSET: usize = 0x2B9;
pub const EFUSE_COUNTRY_OFFSET: usize = 0x2CB;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FwError {
    Truncated,
    NoEntry,
    NoSuitable,
    OutOfRange,
    BadSectionCount,
    DynHdrMismatch,
    SizeMismatch,
    UnsupportedHdrVer(u8),
}

#[inline]
fn le32(b: &[u8], off: usize) -> Option<u32> {
    let s = b.get(off..off + 4)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Pick the station firmware for chip cut `cv` (`rtw89_fw_recognize`):
/// NORMAL_CE first, then NORMAL.
pub fn select_normal(file: &[u8], cv: u8) -> Result<&[u8], FwError> {
    match select_type(file, cv, FW_TYPE_NORMAL_CE) {
        Err(FwError::NoSuitable) => select_type(file, cv, FW_TYPE_NORMAL),
        r => r,
    }
}

/// One type out of the container (`rtw89_mfw_recognize`): highest entry
/// cv <= chip cv with mp == 0. A file without the 0xFF signature is a
/// legacy single image (normal type only) and returned whole.
pub fn select_type(file: &[u8], cv: u8, want: u8) -> Result<&[u8], FwError> {
    if file.len() < 16 {
        return Err(FwError::Truncated);
    }
    if file[0] != MFW_SIG {
        return if want == FW_TYPE_NORMAL {
            Ok(file)
        } else {
            Err(FwError::NoSuitable)
        };
    }
    let n = file[1] as usize;
    if n == 0 {
        return Err(FwError::NoEntry);
    }
    if 16 + n * 16 > file.len() {
        return Err(FwError::Truncated);
    }
    let mut best: Option<(u8, usize)> = None;
    for i in 0..n {
        let e = 16 + i * 16;
        let (ecv, ty, mp) = (file[e], file[e + 1], file[e + 2]);
        if ty != want || mp != 0 || ecv > cv {
            continue;
        }
        if best.map_or(true, |(bcv, _)| bcv < ecv) {
            best = Some((ecv, e));
        }
    }
    let (_, e) = best.ok_or(FwError::NoSuitable)?;
    let shift = le32(file, e + 4).ok_or(FwError::Truncated)? as usize;
    let size = le32(file, e + 8).ok_or(FwError::Truncated)? as usize;
    let end = shift.checked_add(size).ok_or(FwError::OutOfRange)?;
    file.get(shift..end).ok_or(FwError::OutOfRange)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Section {
    pub kind: u8,
    /// Bytes in the image (checksum included when flagged).
    pub len: u32,
    pub dladdr: u32,
    /// Offset of the section data inside the firmware image.
    pub offset: u32,
    pub redl: bool,
    /// Security (MSS) section: the key-pool tail after it is skipped.
    pub mssc: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FwInfo {
    pub major: u8,
    pub minor: u8,
    pub sub: u8,
    pub idx: u8,
    pub commit: u32,
    pub hdr_ver: u8,
    /// Header bytes sent in the FWHDR_DL H2C (dynamic header excluded).
    pub hdr_len: u32,
    pub dyn_hdr_len: u32,
    pub month: u8,
    pub date: u8,
    pub section_num: usize,
    pub sections: [Section; FWDL_SECTION_MAX_NUM],
}

/// Parse a v0 firmware header (`rtw89_fw_hdr_parser_v0`). Security sections
/// carry an MSS key pool after the data; rtw89 sizes it from the pool header
/// (`__parse_security_section`). We accept the pool by taking whatever lies
/// between this section's end and the next section's start only when it is
/// the last section; any other layout is refused (`SizeMismatch`) instead
/// of guessed.
pub fn parse_header(fw: &[u8]) -> Result<FwInfo, FwError> {
    if fw.len() < 32 {
        return Err(FwError::Truncated);
    }
    let w = |i: usize| le32(fw, i * 4).unwrap_or(0);
    let (w1, w2, w3, w4, w6, w7) = (w(1), w(2), w(3), w(4), w(6), w(7));
    let hdr_ver = (w3 >> 24) as u8;
    if hdr_ver != 0 {
        return Err(FwError::UnsupportedHdrVer(hdr_ver));
    }
    let mut info = FwInfo {
        major: w1 as u8,
        minor: (w1 >> 8) as u8,
        sub: (w1 >> 16) as u8,
        idx: (w1 >> 24) as u8,
        commit: w2,
        hdr_ver,
        month: w4 as u8,
        date: (w4 >> 8) as u8,
        section_num: ((w6 >> 8) & 0xFF) as usize,
        ..FwInfo::default()
    };
    if info.section_num == 0 || info.section_num > FWDL_SECTION_MAX_NUM {
        return Err(FwError::BadSectionCount);
    }
    let base = 32 + 16 * info.section_num;
    if base > fw.len() {
        return Err(FwError::Truncated);
    }
    let hdr_len = if w7 & (1 << 16) != 0 {
        let total = ((w3 >> 16) & 0xFF) as usize;
        let dyn_len = total.checked_sub(base).ok_or(FwError::DynHdrMismatch)?;
        if le32(fw, base).ok_or(FwError::Truncated)? as usize != dyn_len {
            return Err(FwError::DynHdrMismatch);
        }
        info.dyn_hdr_len = dyn_len as u32;
        total
    } else {
        base
    };
    info.hdr_len = (hdr_len - info.dyn_hdr_len as usize) as u32;
    let mut off = hdr_len;
    for i in 0..info.section_num {
        let s = 32 + 16 * i;
        let (s0, s1, s2) = (w(s / 4), w(s / 4 + 1), w(s / 4 + 2));
        let kind = ((s1 >> 24) & 0xF) as u8;
        let mut len = s1 & 0x00FF_FFFF;
        if s1 & (1 << 28) != 0 {
            len += FWDL_SECTION_CHKSUM_LEN;
        }
        let mssc = if kind == FWDL_SECURITY_SECTION_TYPE {
            s2
        } else {
            0
        };
        info.sections[i] = Section {
            kind,
            len,
            dladdr: s0 & 0x1FFF_FFFF,
            offset: off as u32,
            redl: s1 & (1 << 29) != 0,
            mssc,
        };
        off = off.checked_add(len as usize).ok_or(FwError::OutOfRange)?;
        if off > fw.len() {
            return Err(FwError::Truncated);
        }
        if mssc != 0 {
            if i + 1 != info.section_num {
                return Err(FwError::SizeMismatch);
            }
            off = fw.len();
        }
    }
    if off != fw.len() {
        return Err(FwError::SizeMismatch);
    }
    Ok(info)
}

/// Physical eFuse -> logical map (`rtw89_dump_logical_efuse_map`). `log`
/// must be pre-filled with 0xFF by the caller (rtw89 memsets it).
pub fn efuse_logical(phy: &[u8], log: &mut [u8]) -> Result<(), ()> {
    let phy_size = phy.len();
    let mut p = EFUSE_SEC_CTRL_SIZE;
    while p + 1 < phy_size.saturating_sub(EFUSE_SEC_CTRL_SIZE) {
        let (h1, h2) = (phy[p], phy[p + 1]);
        if h1 == 0xFF || h2 == 0xFF {
            break;
        }
        let blk = (((h2 & 0xF0) >> 4) | ((h1 & 0x0F) << 4)) as usize;
        let word_en = h2 & 0xF;
        p += 2;
        for i in 0..4 {
            if word_en & (1 << i) != 0 {
                continue;
            }
            let l = (blk << 3) + (i << 1);
            if p + 1 > phy_size - EFUSE_SEC_CTRL_SIZE - 1 || l + 1 > log.len() {
                return Err(());
            }
            log[l] = phy[p];
            log[l + 1] = phy[p + 1];
            p += 2;
        }
    }
    Ok(())
}

/// MAC address from the logical map, or `None` when unprogrammed
/// (all 0xFF / all zero) or multicast.
pub fn efuse_mac(log: &[u8]) -> Option<[u8; 6]> {
    let s = log.get(EFUSE_PCIE_MAC_OFFSET..EFUSE_PCIE_MAC_OFFSET + 6)?;
    let mut m = [0u8; 6];
    m.copy_from_slice(s);
    if m == [0xFF; 6] || m == [0; 6] || m[0] & 1 != 0 {
        return None;
    }
    Some(m)
}

// ── Firmware download framing (2026-12-16) ──────────────────────────────
// fw.c `rtw89_h2c_pkt_set_hdr_fwdl`, `__rtw89_fw_download_tweak_hdr_v0`,
// `__rtw89_fw_download_main`; core.c `rtw89_core_fill_txdesc` for a FWCMD
// request (`rtw89_core_tx_update_h2c_info`: ch_dma = 12, wd_page = 0).

/// `sizeof(struct rtw89_txwd_body)` = 8852B `h2c_desc_size`.
pub const TXWD_BODY_LEN: usize = 24;
pub const H2C_HEADER_LEN: usize = 8;
/// `RTW89_DMA_H2C`.
pub const DMA_CH_H2C: u32 = 12;
const H2C_CAT_MAC: u32 = 0x1;
const H2C_CL_MAC_FWDL: u32 = 0x3;
const H2C_FUNC_MAC_FWHDR_DL: u32 = 0x0;

/// The 8-byte H2C header in front of the FWHDR_DL payload (type 0 = H2C).
pub fn h2c_fwdl_hdr(seq: u8, payload_len: usize) -> [u8; 8] {
    let h0 = H2C_CAT_MAC
        | (H2C_CL_MAC_FWDL << 2)
        | (H2C_FUNC_MAC_FWHDR_DL << 8)
        | (u32::from(seq) << 24);
    let h1 = ((payload_len + H2C_HEADER_LEN) as u32) & 0x3FFF;
    let mut o = [0u8; 8];
    o[..4].copy_from_slice(&h0.to_le_bytes());
    o[4..].copy_from_slice(&h1.to_le_bytes());
    o
}

/// WD body for a FWCMD packet of `pkt_size` bytes (the bytes after the WD):
/// dword0 = CHANNEL_DMA 12 | FW_DL, dword2 = TXPKT_SIZE, rest zero.
pub fn txwd_fwcmd(pkt_size: usize, fw_dl: bool) -> [u8; TXWD_BODY_LEN] {
    let d0 = (DMA_CH_H2C << 16) | if fw_dl { 1 << 20 } else { 0 };
    let d2 = (pkt_size as u32) & 0x3FFF;
    let mut o = [0u8; TXWD_BODY_LEN];
    o[..4].copy_from_slice(&d0.to_le_bytes());
    o[8..12].copy_from_slice(&d2.to_le_bytes());
    o
}

/// The header bytes sent in FWHDR_DL: the image's first `hdr_len` bytes
/// with w7 PART_SIZE (15:0) replaced by the AX part size. No section length
/// override (that is the secure-boot path, which this driver refuses).
pub fn fwdl_header(img: &[u8], info: &FwInfo, out: &mut [u8]) -> Option<usize> {
    let n = info.hdr_len as usize;
    if img.len() < n || out.len() < n || n < 32 {
        return None;
    }
    out[..n].copy_from_slice(&img[..n]);
    let w7 = u32::from_le_bytes([out[28], out[29], out[30], out[31]]);
    let w7 = (w7 & !0xFFFF) | FWDL_SECTION_PER_PKT_LEN;
    out[28..32].copy_from_slice(&w7.to_le_bytes());
    Some(n)
}

/// Parts of section `s` in download order: (offset in the image, length),
/// each at most `FWDL_SECTION_PER_PKT_LEN`. Returns the count written.
pub fn section_parts(s: &Section, out: &mut [(u32, u32)]) -> usize {
    let mut off = s.offset;
    let mut left = s.len;
    let mut n = 0;
    while left > 0 && n < out.len() {
        let l = left.min(FWDL_SECTION_PER_PKT_LEN);
        out[n] = (off, l);
        off += l;
        left -= l;
        n += 1;
    }
    n
}

// ── DLE / HFC values for the FWDL quota mode (mac.c, rtw8852b.c) ──────────
// 8852B PCIe `rtw8852b_dle_mem_pcie[RTW89_QTA_DLFW]`: wde_size9 {64 B
// pages, lnk 0, unlnk 1024}, ple_size8 {128 B, lnk 64, unlnk 960},
// wde_qt4 = all 0, ple_qt13 = {c2h 16, h2c 48, rest 0}; the WDE wcpu
// minimum comes from the SCC mode's wde_qt7.wcpu = 48 (ext_mode).

/// `SET_QUOTA_VAL`: min in 11:0, max in 27:16.
pub fn quota(min: u16, max: u16) -> u32 {
    (u32::from(min) & 0xFFF) | ((u32::from(max) & 0xFFF) << 16)
}

/// (register, value) writes of `wde_quota_cfg_ax` + `ple_quota_cfg_ax`.
pub const DLFW_QUOTAS: [(usize, u32); 15] = [
    (0x8C40, 0),               // WDE QTA0 hif
    (0x8C44, 48),              // WDE QTA1 wcpu: min 48 (SCC), max 0
    (0x8C4C, 0),               // WDE QTA3 pkt_in
    (0x8C50, 0),               // WDE QTA4 cpu_io
    (0x9040, 0),               // PLE QTA0 cma0_tx
    (0x9044, 0),               // PLE QTA1 cma1_tx
    (0x9048, 16 | (16 << 16)), // PLE QTA2 c2h
    (0x904C, 48 | (48 << 16)), // PLE QTA3 h2c
    (0x9050, 0),               // PLE QTA4 wcpu
    (0x9054, 0),               // PLE QTA5 mpdu_proc
    (0x9058, 0),               // PLE QTA6 cma0_dma
    (0x905C, 0),               // PLE QTA7 cma1_dma
    (0x9060, 0),               // PLE QTA8 bb_rpt
    (0x9064, 0),               // PLE QTA9 wd_rel
    (0x9068, 0),               // PLE QTA10 cpu_io
];

/// `dle_mix_cfg_ax` for DLFW: (new WDE_PKTBUF_CFG, new PLE_PKTBUF_CFG)
/// from the current register values.
pub fn dlfw_pktbuf_cfg(wde_cur: u32, ple_cur: u32) -> (u32, u32) {
    // WDE: page sel 64 (0), start bound 0, free pages = lnk 0.
    let wde = wde_cur & !0x3 & !(0x3F << 8) & !(0x1FFF << 16);
    // PLE start bound = (wde lnk 0 + unlnk 1024) * 64 / 8 KiB = 8.
    let bound: u32 = (1024 * 64) / (8 * 1024);
    let ple = (ple_cur & !0x3 & !(0x3F << 8) & !(0x1FFF << 16)) | 1 | (bound << 8) | (64 << 16);
    (wde, ple)
}

// ── Normal-mode TX/RX framing (2026-12-16, BOARD-UNVERIFIED) ──
//
// rtw89 master core.c rtw89_core_fill_txdesc (AX, 8852B) + pci.c
// rtw89_pci_txwd_submit / rtw89_pci_fill_txaddr_info (v0), and
// core.c rtw89_core_query_rxdesc. Pure so the bit layout is host-tested.

/// `sizeof(struct rtw89_txwd_info)`.
pub const TXWD_INFO_LEN: usize = 24;
/// Body + info + wp_info (8) + one addr_info_32 (8).
pub const TXWD_PAGE_LEN: usize = TXWD_BODY_LEN + TXWD_INFO_LEN + 8 + 8;
/// `RTW89_TXCH_ACH0` / `RTW89_TXCH_CH8` (MGMT band 0).
pub const TXCH_ACH0: u8 = 0;
pub const TXCH_CH8: u8 = 8;
/// `RTW89_TX_QSEL_BE_0` / `RTW89_TX_QSEL_B0_MGMT`.
pub const QSEL_BE_0: u8 = 0x00;
pub const QSEL_B0_MGMT: u8 = 0x12;
/// `RTW89_HW_RATE_CCK1` / `RTW89_HW_RATE_OFDM6`: the lowest rates
/// `rtw89_core_get_mgmt_rate` picks for 2.4 / 5 GHz.
pub const HW_RATE_CCK1: u16 = 0x0;
pub const HW_RATE_OFDM6: u16 = 0x4;

#[derive(Clone, Copy, Debug)]
pub struct TxDesc {
    /// Management (CH8, fixed rate, hardware sequence) or data (ACH0, BE).
    pub mgmt: bool,
    /// 802.11 frame length (header + body, no FCS).
    pub pkt_len: usize,
    /// 802.11 sequence number from the header (desc_info->seq).
    pub seq: u16,
    /// WD page index, echoed back in the release report.
    pub wd_seq: u16,
    /// Bus address of the frame bytes.
    pub dma: u32,
    /// Fixed rate (mgmt) or lowest retry rate (data).
    pub rate: u16,
    /// addr1 is broadcast/multicast.
    pub is_bmc: bool,
    /// A-MPDU: the TX Block Ack buffer size granted by the AP (0 = no
    /// aggregation).  rtw89 `rtw89_core_tx_update_ampdu_info`: AGG_EN and
    /// MAX_AGGNUM = agg_num - 1 (2026-12-16, BOARD-UNVERIFIED).
    pub agg_num: u16,
}

/// Build the TX WD page `[body 24][info 24][wp_info 8][addr_info 8]` the
/// TXBD points at. Returns the page length (`txwd->len`).
pub fn txwd_page(d: &TxDesc, out: &mut [u8; TXWD_PAGE_LEN]) -> usize {
    out.fill(0);
    let (ch, qsel) = if d.mgmt {
        (TXCH_CH8, QSEL_B0_MGMT)
    } else {
        (TXCH_ACH0, QSEL_BE_0)
    };
    // body0: WD_INFO_EN 22, CHANNEL_DMA 19:16, WD_PAGE 7, HW_SSN_SEL 3:2,
    // HW_SSN_MODE 1:0 (mgmt: RTW89_MGMT_HW_SSN_SEL 1, _SEQ_MODE 1).
    let mut b0 = (1 << 22) | (u32::from(ch) << 16) | (1 << 7);
    if d.mgmt {
        b0 |= (1 << 2) | 1;
    }
    // body2: QSEL 22:17, TXPKT_SIZE 13:0, MACID 30:24 = 0, TID_IND 23 = 0.
    let b2 = (u32::from(qsel) << 17) | (d.pkt_len as u32 & 0x3FFF);
    // body3: SW_SEQ 11:0, AGG_EN 12 (RTW89_TXWD_BODY3_AGG_EN).
    let agg = !d.mgmt && d.agg_num > 0;
    let b3 = (u32::from(d.seq) & 0xFFF) | if agg { 1 << 12 } else { 0 };
    // info0: USE_RATE 30, DATA_RATE 24:16, DISDATAFB 10 (mgmt only).
    let i0 = if d.mgmt {
        (1 << 30) | ((u32::from(d.rate) & 0x1FF) << 16) | (1 << 10)
    } else {
        0
    };
    // info1: DATA_RTY_LOWEST_RATE 24:16 (data only).
    // MAX_AGGNUM 7:0 = ampdu_num (agg_num - 1, 8 bits).
    let i1 = if d.mgmt {
        0
    } else {
        ((u32::from(d.rate) & 0x1FF) << 16)
            | if agg {
                u32::from(d.agg_num.min(256) - 1) & 0xFF
            } else {
                0
            }
    };
    // info4: HW_RTS_EN 31, RTS_EN 27 = !is_bmc.
    let i4 = (1u32 << 31) | if d.is_bmc { 0 } else { 1 << 27 };
    let dw = |o: &mut [u8; TXWD_PAGE_LEN], i: usize, v: u32| {
        o[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    };
    dw(out, 0, b0);
    dw(out, 2, b2);
    dw(out, 3, b3);
    dw(out, 6, i0);
    dw(out, 7, i1);
    dw(out, 10, i4);
    // wp_info: seq0 = wd seq | TXWP_VALID (bit 15).
    let wp = TXWD_BODY_LEN + TXWD_INFO_LEN;
    out[wp..wp + 2].copy_from_slice(&(d.wd_seq | 0x8000).to_le_bytes());
    // addr_info_32: length, option = MSDU_LS 15 | ADDR_NUM 1, dma.
    let a = wp + 8;
    out[a..a + 2].copy_from_slice(&(d.pkt_len as u16).to_le_bytes());
    out[a + 2..a + 4].copy_from_slice(&(0x8000u16 | 1).to_le_bytes());
    out[a + 4..a + 8].copy_from_slice(&d.dma.to_le_bytes());
    TXWD_PAGE_LEN
}

/// `struct rtw89_pci_rxbd_info` written by the chip at the start of each
/// RX buffer: (FS, LS, write size, tag).
pub fn rxbd_info(dw: u32) -> (bool, bool, u16, u16) {
    (
        dw & (1 << 15) != 0,
        dw & (1 << 14) != 0,
        (dw & 0x3FFF) as u16,
        ((dw >> 16) & 0x1FFF) as u16,
    )
}

/// `RTW89_CORE_RX_TYPE_*` values used here.
pub const RX_TYPE_WIFI: u8 = 0;
pub const RX_TYPE_PPDU_STAT: u8 = 1;
pub const RX_TYPE_TX_REL_HOST: u8 = 7;
pub const RX_TYPE_C2H: u8 = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RxDesc {
    pub pkt_size: usize,
    pub pkt_type: u8,
    pub long: bool,
    pub crc32_err: bool,
    pub icv_err: bool,
    pub a1_match: bool,
    pub mac_info_valid: bool,
    pub data_rate: u16,
    /// Payload start, relative to the RX descriptor.
    pub payload: usize,
}

/// `rtw89_core_query_rxdesc` (AX). `shift` is not applied, exactly as
/// rtw89 (it never reads AX_RXD_SHIFT into desc_info->shift).
pub fn parse_rxdesc(b: &[u8]) -> Option<RxDesc> {
    let rd = |i: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            b.get(i * 4..i * 4 + 4)?.try_into().ok()?,
        ))
    };
    let d0 = rd(0)?;
    let d1 = rd(1)?;
    let d3 = rd(3)?;
    let long = d0 & (1 << 31) != 0;
    let rxd_len = if long { 32 } else { 16 };
    let drv = ((d0 >> 28) & 0x7) as usize * 8;
    let r = RxDesc {
        pkt_size: (d0 & 0x3FFF) as usize,
        pkt_type: ((d0 >> 24) & 0xF) as u8,
        long,
        crc32_err: d3 & (1 << 9) != 0,
        icv_err: d3 & (1 << 10) != 0,
        a1_match: d3 & 1 != 0,
        mac_info_valid: d0 & (1 << 23) != 0,
        data_rate: ((d1 >> 16) & 0x1FF) as u16,
        payload: drv + rxd_len,
    };
    if r.payload + r.pkt_size > b.len() {
        return None;
    }
    Some(r)
}

/// C2H header (fw.h RTW89_C2H_HDR_*): (category, class, func, len).
pub fn c2h_hdr(b: &[u8]) -> Option<(u8, u8, u8, usize)> {
    let w0 = u32::from_le_bytes(b.get(0..4)?.try_into().ok()?);
    let w1 = u32::from_le_bytes(b.get(4..8)?.try_into().ok()?);
    Some((
        (w0 & 0x3) as u8,
        ((w0 >> 2) & 0x3F) as u8,
        ((w0 >> 8) & 0xFF) as u8,
        (w1 & 0x3FFF) as usize,
    ))
}

/// `rtw89_h2c_pkt_set_hdr` (AX): type H2C (0), cat/class/func, sequence;
/// total length, REC_ACK (forced on every 4th sequence on AX), DONE_ACK.
pub fn h2c_hdr(
    seq: u8,
    cat: u8,
    class: u8,
    func: u8,
    rack: bool,
    dack: bool,
    payload_len: usize,
) -> [u8; 8] {
    let rack = rack || seq % 4 == 0;
    let h0 = u32::from(cat & 0x3)
        | (u32::from(class & 0x3F) << 2)
        | (u32::from(func) << 8)
        | (u32::from(seq) << 24);
    let h1 = (((payload_len + H2C_HEADER_LEN) as u32) & 0x3FFF)
        | if rack { 1 << 14 } else { 0 }
        | if dack { 1 << 15 } else { 0 };
    let mut o = [0u8; 8];
    o[..4].copy_from_slice(&h0.to_le_bytes());
    o[4..].copy_from_slice(&h1.to_le_bytes());
    o
}

/// RSSI in dBm from a PPDU status packet body
/// (`rtw89_core_rx_process_mac_ppdu` offsets for AX, then the PHY status
/// header `RSSI_AVG` through `RTW89_RSSI_RAW_TO_DBM`). `None` when the
/// PHY status is absent, invalid or its length disagrees (as rtw89).
pub fn ppdu_rssi(b: &[u8], mac_info_valid: bool) -> Option<i8> {
    let rd =
        |i: usize| -> Option<u32> { Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?)) };
    let mut o = 0usize;
    if mac_info_valid {
        let w0 = rd(0)?;
        let w1 = rd(4)?;
        let usr = (w0 & 0xF) as usize;
        if usr > 4 {
            return None; // rtw8852b ppdu_max_usr
        }
        o = 8 + usr * 4;
        if usr & 1 != 0 {
            o += 4;
        }
        if w0 & (1 << 29) != 0 {
            o += 96;
        }
        o += (((w1 >> 16) & 0xFF) as usize) << 3;
    }
    let h = rd(o)?;
    if h & (1 << 7) == 0 || (((h >> 8) & 0xFF) as usize) << 3 != b.len() - o {
        return None;
    }
    Some(((h >> 24) as u8 >> 1) as i8 - 110)
}

/// `rtw89_pci_parse_rpp` (v0): (wd seq, tx status, qsel).
pub fn rpp(dw: u32) -> (u16, u8, u8) {
    (
        ((dw >> 16) & 0x7FFF) as u16,
        ((dw >> 13) & 0x7) as u8,
        ((dw >> 8) & 0x1F) as u8,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fw_image(sections: &[(u8, u32, bool)]) -> alloc_vec::Vec<u8> {
        let mut v = alloc_vec::Vec::new();
        let n = sections.len() as u32;
        // w1 = major 0, minor 7, sub 0x1E, idx 1.
        let w1 = (0x01 << 24) | (0x1E << 16) | (0x07 << 8);
        let words = [0u32, w1, 0xDEAD_BEEF, 0, 0x0C_0B, 0, n << 8, 0];
        for w in words {
            v.extend_from_slice(&w.to_le_bytes());
        }
        for &(kind, len, ck) in sections {
            v.extend_from_slice(&0x1880_0000u32.to_le_bytes());
            let w1 = len | (u32::from(kind) << 24) | if ck { 1 << 28 } else { 0 };
            v.extend_from_slice(&w1.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
            v.extend_from_slice(&0u32.to_le_bytes());
        }
        for &(_, len, ck) in sections {
            let l = len + if ck { 8 } else { 0 };
            v.extend(core::iter::repeat(0xA5).take(l as usize));
        }
        v
    }

    mod alloc_vec {
        pub use std::vec::Vec;
    }

    #[test]
    fn header_v0_sections_and_version() {
        let fw = fw_image(&[(5, 100, false), (6, 40, true)]);
        let i = parse_header(&fw).unwrap();
        assert_eq!((i.major, i.minor, i.sub, i.idx), (0, 7, 0x1E, 1));
        assert_eq!(i.section_num, 2);
        assert_eq!(i.hdr_len, 32 + 32);
        assert_eq!(i.sections[0].offset, 64);
        assert_eq!(i.sections[1].len, 48);
        assert_eq!(i.sections[1].offset, 164);
        assert_eq!(i.sections[0].dladdr, 0x1880_0000);
        assert_eq!(i.commit, 0xDEADBEEF);
    }

    #[test]
    fn header_refuses_trailing_bytes_and_truncation() {
        let mut fw = fw_image(&[(5, 100, false)]);
        fw.push(0);
        assert_eq!(parse_header(&fw), Err(FwError::SizeMismatch));
        let fw = fw_image(&[(5, 100, false)]);
        assert_eq!(parse_header(&fw[..fw.len() - 1]), Err(FwError::Truncated));
    }

    #[test]
    fn mfw_picks_closest_cv_normal() {
        let img_a = fw_image(&[(5, 10, false)]);
        let img_b = fw_image(&[(5, 20, false)]);
        let mut f = std::vec![MFW_SIG, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let base = 16 + 3 * 16;
        let ents = [
            (0u8, FW_TYPE_NORMAL, 0u8, base, img_a.len()),
            (1, FW_TYPE_NORMAL, 0, base + img_a.len(), img_b.len()),
            (1, 3, 0, 0, 0), // wowlan: ignored
        ];
        for (cv, ty, mp, sh, sz) in ents {
            f.extend_from_slice(&[cv, ty, mp, 0]);
            f.extend_from_slice(&(sh as u32).to_le_bytes());
            f.extend_from_slice(&(sz as u32).to_le_bytes());
            f.extend_from_slice(&[0; 4]);
        }
        f.extend_from_slice(&img_a);
        f.extend_from_slice(&img_b);
        assert_eq!(select_normal(&f, 0).unwrap(), &img_a[..]);
        assert_eq!(select_normal(&f, 2).unwrap(), &img_b[..]);
        f[16] = 5;
        f[32] = 5;
        assert_eq!(select_normal(&f, 2), Err(FwError::NoSuitable));
    }

    /// Real linux-firmware file when `RTW8852B_FW=<path>` is set (never
    /// committed; `make stage-rtw8852b-fw` puts it in .state/rtw89/).
    #[test]
    fn real_firmware_parses_when_given() {
        let Ok(path) = std::env::var("RTW8852B_FW") else {
            return;
        };
        let f = std::fs::read(path).unwrap();
        for cv in [1u8, 2] {
            let img = select_normal(&f, cv).unwrap();
            let h = parse_header(img).unwrap();
            assert!(h.section_num >= 1);
            std::println!(
                "cv{cv}: v{}.{}.{}.{} {} sections {:?}",
                h.major,
                h.minor,
                h.sub,
                h.idx,
                h.section_num,
                &h.sections[..h.section_num]
            );
        }
    }

    #[test]
    fn fwdl_framing() {
        // H2C hdr: cat 1 | class 3<<2 | func 0 | seq<<24; total = len + 8.
        let h = h2c_fwdl_hdr(5, 136);
        assert_eq!(u32::from_le_bytes(h[..4].try_into().unwrap()), 0x0500_000D);
        assert_eq!(u32::from_le_bytes(h[4..].try_into().unwrap()), 144);
        let wd = txwd_fwcmd(2020, true);
        assert_eq!(u32::from_le_bytes(wd[..4].try_into().unwrap()), 0x001C_0000);
        assert_eq!(u32::from_le_bytes(wd[8..12].try_into().unwrap()), 2020);
        assert_eq!(&wd[12..], &[0u8; 12]);
        let s = Section {
            len: 5000,
            offset: 64,
            ..Section::default()
        };
        let mut p = [(0, 0); 8];
        assert_eq!(section_parts(&s, &mut p), 3);
        assert_eq!(&p[..3], &[(64, 2020), (2084, 2020), (4104, 960)]);
        let fw = fw_image(&[(5, 100, false)]);
        let i = parse_header(&fw).unwrap();
        let mut hdr = [0u8; 128];
        let n = fwdl_header(&fw, &i, &mut hdr).unwrap();
        assert_eq!(n, 48);
        assert_eq!(
            u32::from_le_bytes(hdr[28..32].try_into().unwrap()) & 0xFFFF,
            2020
        );
    }

    #[test]
    fn dlfw_dle_values() {
        assert_eq!(quota(48, 0), 48);
        assert_eq!(quota(16, 16), 0x0010_0010);
        let (w, p) = dlfw_pktbuf_cfg(0xFFFF_FFFF, 0);
        assert_eq!(w, 0xE000_C0FC);
        assert_eq!(p, 1 | (8 << 8) | (64 << 16));
    }

    #[test]
    fn efuse_blocks_to_logical_mac() {
        let mut phy = [0xFFu8; EFUSE_PHYSICAL_SIZE];
        // Block 0x80 (logical 0x400), words 0..2 enabled (word_en bit set = skip).
        let blk = 0x80u8;
        phy[4] = blk >> 4; // hdr1 low nibble = blk[7:4]
        phy[5] = ((blk & 0xF) << 4) | 0b1000;
        phy[6..12].copy_from_slice(&[0x00, 0xE0, 0x4C, 0x88, 0x52, 0xB0]);
        let mut log = [0xFFu8; EFUSE_LOGICAL_SIZE];
        efuse_logical(&phy, &mut log).unwrap();
        assert_eq!(efuse_mac(&log), Some([0x00, 0xE0, 0x4C, 0x88, 0x52, 0xB0]));
        let empty = [0xFFu8; EFUSE_LOGICAL_SIZE];
        assert_eq!(efuse_mac(&empty), None);
    }

    #[test]
    fn txwd_mgmt_and_data_layout() {
        let mut p = [0u8; TXWD_PAGE_LEN];
        let d = TxDesc {
            mgmt: true,
            pkt_len: 100,
            seq: 0x123,
            wd_seq: 5,
            dma: 0x1234_5678,
            rate: HW_RATE_CCK1,
            is_bmc: true,
            agg_num: 64,
        };
        assert_eq!(txwd_page(&d, &mut p), 64);
        let dw = |i: usize| u32::from_le_bytes(p[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(dw(0), (1 << 22) | (8 << 16) | (1 << 7) | 5);
        assert_eq!(dw(2), (0x12 << 17) | 100);
        assert_eq!(dw(3), 0x123);
        assert_eq!(dw(6), (1 << 30) | (1 << 10));
        assert_eq!(dw(10), 1 << 31);
        assert_eq!(&p[48..50], &(5u16 | 0x8000).to_le_bytes());
        assert_eq!(dw(14), 100 | (0x8001 << 16));
        assert_eq!(dw(15), 0x1234_5678);
        let d = TxDesc {
            mgmt: false,
            is_bmc: false,
            rate: HW_RATE_OFDM6,
            ..d
        };
        txwd_page(&d, &mut p);
        let dw = |i: usize| u32::from_le_bytes(p[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!(dw(0), (1 << 22) | (1 << 7));
        assert_eq!(dw(2), 100);
        assert_eq!(dw(6), 0);
        assert_eq!(dw(7), (4 << 16) | 63);
        assert_eq!(dw(3), 0x123 | (1 << 12));
        assert_eq!(dw(10), (1 << 31) | (1 << 27));
        // no TX Block Ack session: no AGG_EN, no MAX_AGGNUM
        txwd_page(&TxDesc { agg_num: 0, ..d }, &mut p);
        let dw = |i: usize| u32::from_le_bytes(p[i * 4..i * 4 + 4].try_into().unwrap());
        assert_eq!((dw(3), dw(7)), (0x123, 4 << 16));
    }

    #[test]
    fn rx_desc_info_c2h_rpp() {
        assert_eq!(rxbd_info(0x0005_C040), (true, true, 0x40, 5));
        let mut b = [0u8; 64];
        // short desc, type C2H, drv_info 1 (8 bytes), len 12, A1 match.
        let d0: u32 = 12 | (10 << 24) | (1 << 28);
        b[0..4].copy_from_slice(&d0.to_le_bytes());
        b[12..16].copy_from_slice(&1u32.to_le_bytes());
        let r = parse_rxdesc(&b[..36]).unwrap();
        assert_eq!(
            (r.pkt_type, r.payload, r.pkt_size, r.a1_match),
            (10, 24, 12, true)
        );
        assert!(parse_rxdesc(&b[..35]).is_none());
        let d0 = d0 | (1 << 31);
        b[0..4].copy_from_slice(&d0.to_le_bytes());
        assert_eq!(parse_rxdesc(&b).unwrap().payload, 40);
        let h = [0x01u8 | (5 << 2), 2, 0, 0, 20, 0, 0, 0];
        assert_eq!(c2h_hdr(&h), Some((1, 5, 2, 20)));
        assert_eq!(rpp((7 << 16) | (2 << 13) | (0x12 << 8)), (7, 2, 0x12));
    }

    #[test]
    fn h2c_header_and_ppdu_rssi() {
        let h = h2c_hdr(5, 2, 8, 3, false, true, 100);
        assert_eq!(
            u32::from_le_bytes(h[..4].try_into().unwrap()),
            2 | (8 << 2) | (3 << 8) | (5 << 24)
        );
        assert_eq!(
            u32::from_le_bytes(h[4..].try_into().unwrap()),
            108 | (1 << 15)
        );
        let h = h2c_hdr(4, 1, 0, 0, false, false, 0);
        assert_eq!(
            u32::from_le_bytes(h[4..].try_into().unwrap()),
            8 | (1 << 14)
        );
        // No MAC info: header valid, len 2 (16 bytes), raw 100 -> -60 dBm.
        let mut b = [0u8; 16];
        b[..4].copy_from_slice(&((1u32 << 7) | (2 << 8) | (100 << 24)).to_le_bytes());
        assert_eq!(ppdu_rssi(&b, false), Some(-60));
        assert_eq!(ppdu_rssi(&b[..12], false), None);
        // MAC info, 1 user (+pad), no rx_cnt, plcp 1 (8 bytes): PHY at 24.
        let mut b = [0u8; 40];
        b[..4].copy_from_slice(&1u32.to_le_bytes());
        b[4..8].copy_from_slice(&(1u32 << 16).to_le_bytes());
        b[24..28].copy_from_slice(&((1u32 << 7) | (2 << 8) | (80 << 24)).to_le_bytes());
        assert_eq!(ppdu_rssi(&b, true), Some(-70));
    }
}

//! HDMI output mode list + choice from the monitor's EDID — pure leaf (no
//! MMIO, no feature gate), re-included by the host unit tests.
//!
//! 2026-12-17 (owner request: "adjust the HDMI output to the supported max
//! resolution, or change it by hand at boot"): until today the boot modeset
//! and the hotplug re-probe drove ONLY the first detailed timing of EDID
//! block 0 (the monitor's "preferred" mode). This leaf lists every
//! progressive mode the monitor names - the four block-0 descriptors, the
//! CEA-861 extension's own descriptors, its Short Video Descriptors (VIC
//! codes, timings from the CEA-861-F table below) and the HDMI 1.4 VSDB's
//! `HDMI_VIC` list - drops what this output cannot drive, and picks one by
//! [`Policy`]:
//!   * `Preferred` = the old behaviour, unchanged (the default);
//!   * `Max` = most pixels, then highest refresh;
//!   * `Exact` = a size the operator named (`3840x2160`, `@30` optional).
//!
//! What "cannot drive" means here: interlaced (VOP2 is driven progressive),
//! wider/taller than the 3840x2160 the compositor buffers are sized for
//! (`vga::VGA_MAX_WIDTH/HEIGHT`), and a pixel clock over the LINK limit -
//! the sink's own `Max_TMDS_Clock` from its HDMI VSDB / HF-VSDB, never above
//! 340 MHz unless it advertises SCDC (scrambling), never above the 600 MHz
//! the HDPTX ROPLL path supports. YCbCr-4:2:0-only modes (Y420VDB) are not
//! listed at all: we only send RGB. Timings are 8 bpc (TMDS = pixel clock).
//!
//! The CEA timing table is CEA-861-F Table 3/4 as read for this change;
//! board-unverified beyond the modes listed in the commit message.

/// One drivable-or-not mode. Sync positions are absolute (start of sync
/// pulse counted from the first active pixel/line), matching
/// `vop2_rk3588::Timing::from_dtd`'s arguments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mode {
    pub pixclk_khz: u32,
    pub hact: u32,
    pub hsync_start: u32,
    pub hsync_end: u32,
    pub htotal: u32,
    pub vact: u32,
    pub vsync_start: u32,
    pub vsync_end: u32,
    pub vtotal: u32,
    pub hsync_pos: bool,
    pub vsync_pos: bool,
    /// CEA VIC this mode came from, 0 = from a detailed timing descriptor.
    pub vic: u8,
    /// The first block-0 descriptor (the monitor's own preferred mode).
    pub preferred: bool,
}

impl Mode {
    /// Refresh in milli-Hz (`59_940` for 59.94 Hz), 0 for a degenerate total.
    pub fn refresh_mhz(&self) -> u32 {
        let denom = u64::from(self.htotal) * u64::from(self.vtotal);
        if denom == 0 {
            return 0;
        }
        ((u64::from(self.pixclk_khz) * 1_000_000 + denom / 2) / denom) as u32
    }

    /// Refresh rounded to whole Hz (59.94 -> 60).
    pub fn refresh_hz(&self) -> u32 {
        (self.refresh_mhz() + 500) / 1000
    }

    fn same_timing(&self, o: &Mode) -> bool {
        self.hact == o.hact
            && self.vact == o.vact
            && self.htotal == o.htotal
            && self.vtotal == o.vtotal
            && self.pixclk_khz.abs_diff(o.pixclk_khz) <= self.pixclk_khz / 500
    }
}

/// What this output can drive (see the module header).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_pixclk_khz: u32,
    pub max_w: u32,
    pub max_h: u32,
}

/// Highest pixel clock the HDPTX ROPLL TMDS path is programmed for.
pub const PHY_MAX_PIXCLK_KHZ: u32 = 600_000;
/// HDMI 1.4 TMDS ceiling without scrambling.
pub const HDMI14_MAX_TMDS_KHZ: u32 = 340_000;

impl Limits {
    /// Limits from the sink's parsed HDMI caps. `has_cea_ext == false` (the
    /// extension was unreadable or absent) keeps only the PHY ceiling: the
    /// only modes listed then are the monitor's own block-0 descriptors.
    pub fn from_sink(
        max_tmds_khz: u32,
        scdc_present: bool,
        has_cea_ext: bool,
        max_w: u32,
        max_h: u32,
    ) -> Self {
        let link = if !has_cea_ext {
            PHY_MAX_PIXCLK_KHZ
        } else if scdc_present {
            max_tmds_khz.min(PHY_MAX_PIXCLK_KHZ)
        } else {
            max_tmds_khz.min(HDMI14_MAX_TMDS_KHZ)
        };
        Limits {
            max_pixclk_khz: link,
            max_w,
            max_h,
        }
    }
}

/// Why a listed mode is not used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unusable {
    TooLarge,
    TooFast,
    TooSmall,
}

pub fn check(m: &Mode, lim: &Limits) -> Result<(), Unusable> {
    if m.hact < 640 || m.vact < 480 || m.pixclk_khz < 25_000 {
        return Err(Unusable::TooSmall);
    }
    if m.hact > lim.max_w || m.vact > lim.max_h {
        return Err(Unusable::TooLarge);
    }
    if m.pixclk_khz > lim.max_pixclk_khz {
        return Err(Unusable::TooFast);
    }
    Ok(())
}

// ── CEA-861-F progressive timings ─────────────────────────────────────────
// (vic, pixclk_khz, hact, hfp, hsync, hbp, vact, vfp, vsync, vbp, +h, +v)
type CeaRow = (u8, u32, u32, u32, u32, u32, u32, u32, u32, u32, bool, bool);
const CEA: &[CeaRow] = &[
    (1, 25_175, 640, 16, 96, 48, 480, 10, 2, 33, false, false),
    (2, 27_000, 720, 16, 62, 60, 480, 9, 6, 30, false, false),
    (3, 27_000, 720, 16, 62, 60, 480, 9, 6, 30, false, false),
    (4, 74_250, 1280, 110, 40, 220, 720, 5, 5, 20, true, true),
    (16, 148_500, 1920, 88, 44, 148, 1080, 4, 5, 36, true, true),
    (17, 27_000, 720, 12, 64, 68, 576, 5, 5, 39, false, false),
    (18, 27_000, 720, 12, 64, 68, 576, 5, 5, 39, false, false),
    (19, 74_250, 1280, 440, 40, 220, 720, 5, 5, 20, true, true),
    (31, 148_500, 1920, 528, 44, 148, 1080, 4, 5, 36, true, true),
    (32, 74_250, 1920, 638, 44, 148, 1080, 4, 5, 36, true, true),
    (33, 74_250, 1920, 528, 44, 148, 1080, 4, 5, 36, true, true),
    (34, 74_250, 1920, 88, 44, 148, 1080, 4, 5, 36, true, true),
    (63, 297_000, 1920, 88, 44, 148, 1080, 4, 5, 36, true, true),
    (64, 297_000, 1920, 528, 44, 148, 1080, 4, 5, 36, true, true),
    (
        93, 297_000, 3840, 1276, 88, 296, 2160, 8, 10, 72, true, true,
    ),
    (
        94, 297_000, 3840, 1056, 88, 296, 2160, 8, 10, 72, true, true,
    ),
    (95, 297_000, 3840, 176, 88, 296, 2160, 8, 10, 72, true, true),
    (
        96, 594_000, 3840, 1056, 88, 296, 2160, 8, 10, 72, true, true,
    ),
    (97, 594_000, 3840, 176, 88, 296, 2160, 8, 10, 72, true, true),
    (
        98, 297_000, 4096, 1020, 88, 296, 2160, 8, 10, 72, true, true,
    ),
];

/// Timing of a CEA VIC this table knows, `None` otherwise.
pub fn cea_mode(vic: u8) -> Option<Mode> {
    let r = CEA.iter().find(|r| r.0 == vic)?;
    let (_, clk, ha, hfp, hs, hbp, va, vfp, vs, vbp, hp, vp) = *r;
    Some(Mode {
        pixclk_khz: clk,
        hact: ha,
        hsync_start: ha + hfp,
        hsync_end: ha + hfp + hs,
        htotal: ha + hfp + hs + hbp,
        vact: va,
        vsync_start: va + vfp,
        vsync_end: va + vfp + vs,
        vtotal: va + vfp + vs + vbp,
        hsync_pos: hp,
        vsync_pos: vp,
        vic,
        preferred: false,
    })
}

/// HDMI 1.4 VSDB `HDMI_VIC` -> CEA VIC of the same timing (HDMI 1.4b §8.2.3).
fn hdmi_vic_to_cea(hdmi_vic: u8) -> Option<u8> {
    match hdmi_vic {
        1 => Some(95), // 3840x2160 @ 30
        2 => Some(94), // 3840x2160 @ 25
        3 => Some(93), // 3840x2160 @ 24
        4 => Some(98), // 4096x2160 @ 24
        _ => None,
    }
}

/// Decode one 18-byte detailed timing descriptor. `None` for a display
/// descriptor (pixel clock 0) or an interlaced timing.
pub fn parse_dtd(d: &[u8]) -> Option<Mode> {
    if d.len() < 18 {
        return None;
    }
    let pclk10 = u32::from(d[0]) | u32::from(d[1]) << 8;
    if pclk10 == 0 {
        return None;
    }
    let flags = u32::from(d[17]);
    if flags & 0x80 != 0 {
        return None; // interlaced
    }
    let hact = u32::from(d[2]) | (u32::from(d[4]) >> 4) << 8;
    let hblank = u32::from(d[3]) | (u32::from(d[4]) & 0xf) << 8;
    let vact = u32::from(d[5]) | (u32::from(d[7]) >> 4) << 8;
    let vblank = u32::from(d[6]) | (u32::from(d[7]) & 0xf) << 8;
    let hfp = u32::from(d[8]) | (u32::from(d[11]) >> 6) << 8;
    let hsw = u32::from(d[9]) | ((u32::from(d[11]) >> 4) & 0x3) << 8;
    let vfp = (u32::from(d[10]) >> 4) | ((u32::from(d[11]) >> 2) & 0x3) << 4;
    let vsw = (u32::from(d[10]) & 0xf) | (u32::from(d[11]) & 0x3) << 4;
    // Same polarity rule as `dw_hdmi_qp_rk3588::edid_preferred_dtd`.
    let (hsync_pos, vsync_pos) = if (flags >> 3) & 0x3 == 0x3 {
        ((flags >> 1) & 1 == 1, (flags >> 2) & 1 == 1)
    } else {
        (true, false)
    };
    Some(Mode {
        pixclk_khz: pclk10 * 10,
        hact,
        hsync_start: hact + hfp,
        hsync_end: hact + hfp + hsw,
        htotal: hact + hblank,
        vact,
        vsync_start: vact + vfp,
        vsync_end: vact + vfp + vsw,
        vtotal: vact + vblank,
        hsync_pos,
        vsync_pos,
        vic: 0,
        preferred: false,
    })
}

/// Fixed-capacity list of distinct modes, in EDID order.
pub const MAX_MODES: usize = 48;

pub struct ModeList {
    modes: [Mode; MAX_MODES],
    len: usize,
}

impl ModeList {
    pub fn as_slice(&self) -> &[Mode] {
        &self.modes[..self.len]
    }

    fn push(&mut self, m: Mode) {
        // A VIC the monitor also spelled out as a descriptor is listed once,
        // as the descriptor (the monitor's own numbers win).
        if self.as_slice().iter().any(|o| o.same_timing(&m)) {
            return;
        }
        if self.len < MAX_MODES {
            self.modes[self.len] = m;
            self.len += 1;
        }
    }
}

const ZERO: Mode = Mode {
    pixclk_khz: 0,
    hact: 0,
    hsync_start: 0,
    hsync_end: 0,
    htotal: 0,
    vact: 0,
    vsync_start: 0,
    vsync_end: 0,
    vtotal: 0,
    hsync_pos: false,
    vsync_pos: false,
    vic: 0,
    preferred: false,
};

const EDID_HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];

/// Every progressive mode the EDID names (block 0 + one CEA extension).
pub fn list(edid: &[u8; 256]) -> ModeList {
    let mut out = ModeList {
        modes: [ZERO; MAX_MODES],
        len: 0,
    };
    if edid[..8] != EDID_HEADER {
        return out;
    }
    for (i, off) in [54usize, 72, 90, 108].iter().enumerate() {
        if let Some(mut m) = parse_dtd(&edid[*off..*off + 18]) {
            m.preferred = i == 0;
            out.push(m);
        }
    }
    if edid[126] == 0 || edid[128] != 0x02 {
        return out;
    }
    let ext = &edid[128..256];
    let dtd_off = ext[2] as usize;
    if (4..=127).contains(&dtd_off) {
        let mut i = 4usize;
        while i < dtd_off {
            let tag = (ext[i] >> 5) & 0x7;
            let len = (ext[i] & 0x1f) as usize;
            if len == 0 || i + 1 + len > 128 {
                break;
            }
            let body = &ext[i + 1..i + 1 + len];
            if tag == 2 {
                // Video Data Block: Short Video Descriptors.
                for &b in body {
                    let vic = if (1..=64).contains(&(b & 0x7f)) && b & 0x80 != 0 && b <= 192 {
                        b & 0x7f // native flag on VIC 1..64
                    } else {
                        b
                    };
                    if let Some(m) = cea_mode(vic) {
                        out.push(m);
                    }
                }
            } else if tag == 3 && len >= 8 && body[0] == 0x03 && body[1] == 0x0c && body[2] == 0x00
            {
                // HDMI LLC VSDB: optional latency fields, then HDMI_VIC list.
                let flags = body[7];
                let mut o = 8usize;
                if flags & 0x80 != 0 {
                    o += 2;
                }
                if flags & 0x40 != 0 {
                    o += 2;
                }
                if flags & 0x20 != 0 && o + 1 < len {
                    let vic_len = (body[o + 1] >> 5) as usize;
                    let start = o + 2;
                    for k in 0..vic_len {
                        if let Some(&hv) = body.get(start + k) {
                            if let Some(m) = hdmi_vic_to_cea(hv).and_then(cea_mode) {
                                out.push(m);
                            }
                        }
                    }
                }
            }
            i += 1 + len;
        }
        let mut d = dtd_off;
        while d + 18 <= 127 {
            if ext[d] == 0 && ext[d + 1] == 0 {
                break;
            }
            if let Some(m) = parse_dtd(&ext[d..d + 18]) {
                out.push(m);
            }
            d += 18;
        }
    }
    out
}

/// How the output mode is chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// 3840x2160 at the highest refresh the monitor AND the link offer,
    /// else exactly [`Policy::Preferred`] (2026-12-18, owner: "make 4k
    /// default if it is supported by the monitor").  The default when
    /// nothing is baked or typed.
    Auto,
    /// The monitor's preferred mode - the default before 2026-12-18.
    Preferred,
    /// Most pixels the link allows, then the highest refresh.
    Max,
    /// A named size; `hz == 0` = the highest refresh at that size.
    Exact { w: u16, h: u16, hz: u16 },
}

const fn parse_num(s: &[u8], mut i: usize, end: usize) -> Option<(u32, usize)> {
    let start = i;
    let mut v: u32 = 0;
    while i < end && s[i] >= b'0' && s[i] <= b'9' {
        v = v * 10 + (s[i] - b'0') as u32;
        if v > 99_999 {
            return None;
        }
        i += 1;
    }
    if i == start {
        None
    } else {
        Some((v, i))
    }
}

const fn eq(s: &[u8], lit: &[u8]) -> bool {
    if s.len() != lit.len() {
        return false;
    }
    let mut i = 0;
    while i < s.len() {
        if s[i] != lit[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// `auto` | `preferred` | `max` | `1080p` | `4k` | `<W>x<H>[@<Hz>]`.
pub const fn parse_policy(s: &[u8]) -> Option<Policy> {
    if eq(s, b"auto") {
        return Some(Policy::Auto);
    }
    if eq(s, b"preferred") {
        return Some(Policy::Preferred);
    }
    if eq(s, b"max") {
        return Some(Policy::Max);
    }
    if eq(s, b"1080p") {
        return Some(Policy::Exact {
            w: 1920,
            h: 1080,
            hz: 60,
        });
    }
    if eq(s, b"4k") {
        return Some(Policy::Exact {
            w: 3840,
            h: 2160,
            hz: 0,
        });
    }
    let end = s.len();
    let (w, i) = match parse_num(s, 0, end) {
        Some(x) => x,
        None => return None,
    };
    if i >= end || s[i] != b'x' {
        return None;
    }
    let (h, mut i) = match parse_num(s, i + 1, end) {
        Some(x) => x,
        None => return None,
    };
    let mut hz = 0;
    if i < end {
        if s[i] != b'@' {
            return None;
        }
        match parse_num(s, i + 1, end) {
            Some((v, j)) => {
                hz = v;
                i = j;
            }
            None => return None,
        }
        if i != end || hz == 0 || hz > 240 {
            return None;
        }
    }
    if w < 640 || h < 480 || w > 8192 || h > 8192 {
        return None;
    }
    Some(Policy::Exact {
        w: w as u16,
        h: h as u16,
        hz: hz as u16,
    })
}

/// Pack a policy into one word for an atomic (kind in the top byte).
pub const fn encode(p: Policy) -> u64 {
    match p {
        Policy::Preferred => 0,
        Policy::Max => 1 << 56,
        Policy::Auto => 3 << 56,
        Policy::Exact { w, h, hz } => {
            (2u64 << 56) | (w as u64) << 32 | (h as u64) << 16 | hz as u64
        }
    }
}

pub const fn decode(v: u64) -> Policy {
    match v >> 56 {
        1 => Policy::Max,
        3 => Policy::Auto,
        2 => Policy::Exact {
            w: (v >> 32) as u16,
            h: (v >> 16) as u16,
            hz: v as u16,
        },
        _ => Policy::Preferred,
    }
}

/// Policy text for status lines, into `out`; returns the length.
pub fn policy_text(p: Policy, out: &mut [u8; 24]) -> usize {
    fn put(out: &mut [u8; 24], n: &mut usize, s: &[u8]) {
        for &b in s {
            if *n < out.len() {
                out[*n] = b;
                *n += 1;
            }
        }
    }
    fn put_num(out: &mut [u8; 24], n: &mut usize, mut v: u32) {
        let mut tmp = [0u8; 10];
        let mut k = 0;
        loop {
            tmp[k] = b'0' + (v % 10) as u8;
            k += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        while k > 0 {
            k -= 1;
            put(out, n, &[tmp[k]]);
        }
    }
    let mut n = 0;
    match p {
        Policy::Auto => put(out, &mut n, b"auto"),
        Policy::Preferred => put(out, &mut n, b"preferred"),
        Policy::Max => put(out, &mut n, b"max"),
        Policy::Exact { w, h, hz } => {
            put_num(out, &mut n, u32::from(w));
            put(out, &mut n, b"x");
            put_num(out, &mut n, u32::from(h));
            if hz != 0 {
                put(out, &mut n, b"@");
                put_num(out, &mut n, u32::from(hz));
            }
        }
    }
    n
}

/// The outcome of a choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// `None` = no usable EDID mode: the caller's fixed 1080p60 fallback.
    pub mode: Option<Mode>,
    /// The policy asked for something the monitor/link does not offer, so
    /// the preferred mode was used instead.
    pub fell_back: bool,
}

/// The preferred mode with the boot path's historical bounds (25..600 MHz,
/// at least 640x480) - deliberately NOT the link limit, so `Preferred` is
/// exactly the pre-2026-12-17 behaviour.
fn preferred(list: &[Mode]) -> Option<Mode> {
    list.iter()
        .find(|m| m.preferred)
        .filter(|m| {
            m.hact >= 640
                && m.vact >= 480
                && m.pixclk_khz >= 25_000
                && m.pixclk_khz <= PHY_MAX_PIXCLK_KHZ
        })
        .copied()
}

fn better(a: &Mode, b: &Mode) -> bool {
    let (pa, pb) = (a.hact * a.vact, b.hact * b.vact);
    if pa != pb {
        return pa > pb;
    }
    let (ra, rb) = (a.refresh_mhz(), b.refresh_mhz());
    if ra != rb {
        return ra > rb;
    }
    // Equal size and rate: the monitor's own descriptor over a table VIC.
    a.vic == 0 && b.vic != 0
}

pub fn choose(list: &[Mode], lim: &Limits, policy: Policy) -> Choice {
    let pick = match policy {
        Policy::Auto => {
            // 4K when offered; a monitor without it is NOT a fall back -
            // it gets its preferred mode with no "not offered" note.
            let uhd = choose(
                list,
                lim,
                Policy::Exact {
                    w: 3840,
                    h: 2160,
                    hz: 0,
                },
            );
            return Choice {
                mode: if uhd.fell_back {
                    preferred(list)
                } else {
                    uhd.mode
                },
                fell_back: false,
            };
        }
        Policy::Preferred => {
            return Choice {
                mode: preferred(list),
                fell_back: false,
            }
        }
        Policy::Max => {
            list.iter()
                .filter(|m| check(m, lim).is_ok())
                .fold(None::<Mode>, |best, m| match best {
                    Some(b) if !better(m, &b) => Some(b),
                    _ => Some(*m),
                })
        }
        Policy::Exact { w, h, hz } => list
            .iter()
            .filter(|m| check(m, lim).is_ok())
            .filter(|m| m.hact == u32::from(w) && m.vact == u32::from(h))
            .filter(|m| hz == 0 || m.refresh_hz() == u32::from(hz))
            .fold(None::<Mode>, |best, m| match best {
                Some(b) if !better(m, &b) => Some(b),
                _ => Some(*m),
            }),
    };
    match pick {
        Some(m) => Choice {
            mode: Some(m),
            fell_back: false,
        },
        None => Choice {
            mode: preferred(list),
            fell_back: true,
        },
    }
}

/// True when the chosen mode should go through the driver's fixed CEA
/// 1080p60 path (`T_1080P60`, AVI VIC 16) rather than a computed timing.
/// Under `Preferred` every 1920x1080 preferred mode did (historical rule,
/// kept; `Auto` reaches a 1080p mode only as that same preferred mode);
/// otherwise only a real 1080p60 timing does.
pub fn use_fixed_1080p60(policy: Policy, m: &Mode) -> bool {
    if m.hact != 1920 || m.vact != 1080 {
        return false;
    }
    match policy {
        Policy::Preferred | Policy::Auto => true,
        _ => m.htotal == 2200 && m.vtotal == 1125 && m.refresh_hz() == 60,
    }
}

/// The sink's HDMI capability as its CTA-861 extension states it - the
/// pure part of `dw_hdmi_qp_rk3588::parse_hdmi_caps`, here so the host
/// tests reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SinkCaps {
    /// 0 = DVI / HDMI 1.0-1.2, 14 = HDMI 1.4 (LLC VSDB), 20 = HDMI 2.0+
    /// (HF-VSDB or HF-SCDB).
    pub version: u8,
    pub max_tmds_khz: u32,
    pub scdc_present: bool,
    pub has_cea_ext: bool,
}

/// Walk the CTA Data Block Collection for the HDMI blocks:
///   * HDMI LLC VSDB (tag 3, OUI 00-0C-03): HDMI 1.4; body[6] =
///     `Max_TMDS_Clock` / 5 MHz.
///   * HDMI Forum HF-VSDB (tag 3, OUI C4-5D-D8) - or the HF-SCDB (tag 7,
///     extended tag 0x79, CTA-861-H / HDMI 2.1), which carries the SAME
///     payload with the OUI's three bytes replaced by the extended tag and
///     two reserved bytes: body[3] version, body[4] `Max_TMDS_Character_Rate`
///     / 5 MHz (0 = at most 340 MHz), body[5] bit 7 `SCDC_Present`.
///
/// 2026-12-17 (5 Plus bench, owner: "we have HDMI 2.0"): the boot log read
/// "sink HDMI: 1.4 (<=340MHz) `max_tmds_khz=300000` scdc=no" - the parser
/// knew only the HF-VSDB, so a monitor that states HDMI 2.0 in an HF-SCDB
/// was driven as HDMI 1.4 (no 4K60). A zero-length block (a bare header)
/// ended the walk too; it is now skipped.
pub fn sink_caps(edid: &[u8; 256]) -> SinkCaps {
    let mut caps = SinkCaps {
        version: 0,
        max_tmds_khz: 165_000,
        scdc_present: false,
        has_cea_ext: false,
    };
    if edid[126] == 0 || edid[128] != 0x02 {
        return caps;
    }
    caps.has_cea_ext = true;
    let ext = &edid[128..256];
    let dtd_off = ext[2] as usize;
    if !(4..=127).contains(&dtd_off) {
        return caps;
    }
    let mut hf: Option<&[u8]> = None;
    let mut i = 4usize;
    while i < dtd_off {
        let tag = (ext[i] >> 5) & 0x7;
        let len = (ext[i] & 0x1f) as usize;
        if i + 1 + len > 128 {
            break;
        }
        let body = &ext[i + 1..i + 1 + len];
        if tag == 3 && len >= 3 {
            let oui = u32::from(body[0]) | u32::from(body[1]) << 8 | u32::from(body[2]) << 16;
            if oui == 0x00_0C_03 {
                if caps.version == 0 {
                    caps.version = 14;
                    caps.max_tmds_khz = 340_000;
                }
                if len >= 7 && body[6] != 0 && caps.version == 14 {
                    caps.max_tmds_khz = u32::from(body[6]) * 5_000;
                }
            } else if oui == 0xC4_5D_D8 {
                hf = Some(body);
            }
        } else if tag == 7 && len >= 1 && body[0] == 0x79 {
            hf = Some(body);
        }
        i += 1 + len;
    }
    if let Some(body) = hf {
        let had_vsdb = caps.version == 14;
        caps.version = 20;
        if body.len() >= 5 && body[4] != 0 {
            caps.max_tmds_khz = u32::from(body[4]) * 5_000;
        } else if !had_vsdb {
            // Max_TMDS_Character_Rate 0 = nothing above 340 MHz; with an
            // HDMI VSDB its own Max_TMDS_Clock (kept above) stands.
            caps.max_tmds_khz = 340_000;
        }
        caps.scdc_present = body.len() >= 6 && body[5] & 0x80 != 0;
    }
    caps
}

/// True when block 0 is a real EDID block: the fixed 8-byte header and a
/// byte sum of 0 (2026-12-19).  Board, Orange Pi 5 Plus: a DDC read that
/// "succeeded" gave bytes with no mode in them, and `hdmi mode 4k` /
/// `hdmi scale on` dropped a working 4K screen to the fixed 1080p path.
/// The reader never looked at the bytes before this date.
pub fn block0_valid(edid: &[u8; 256]) -> bool {
    const HEADER: [u8; 8] = [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00];
    if edid[..8] != HEADER {
        return false;
    }
    edid[..128].iter().fold(0u8, |a, b| a.wrapping_add(*b)) == 0
}

/// Fingerprint of a monitor's EDID (FNV-1a over all 256 bytes, never 0)
/// (2026-12-17): the hotplug poller compares it after a short HPD pulse.  A
/// sink signals "my EDID changed" (another monitor on a switch, an OSD
/// switch between HDMI 1.4 and 2.0 EDIDs) with an HPD low of about 100 ms,
/// far shorter than the 2 s a detach needs to be believed, so without this
/// the output kept the old monitor's mode.  0 is reserved for "unknown".
pub const fn fingerprint(edid: &[u8; 256]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    let mut i = 0;
    while i < 256 {
        h ^= edid[i] as u32;
        h = h.wrapping_mul(0x0100_0193);
        i += 1;
    }
    if h == 0 {
        1
    } else {
        h
    }
}

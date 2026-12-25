//! USB Video Class (UVC) 1.1 driver — HDMI-to-USB capture dongles as a
//! camera source (feature `usb-uvc`, implies `usb-host`).
//!
//! Cheap HDMI capture adapters are standard UVC devices: a VideoControl
//! interface (terminal + clock) and a VideoStreaming interface with one
//! isochronous (USB 2.0) or bulk (USB 3.0) IN endpoint and a ladder of
//! alternate settings carrying increasing bandwidth. This driver:
//!   1. parses the VC/VS class descriptors out of the config descriptor
//!      (pure, host-testable),
//!   2. negotiates a format/frame over EP0 (PROBE → verify → COMMIT →
//!      SET_INTERFACE at the smallest sufficient-bandwidth alt setting),
//!   3. streams via the xHCI VIDEO_RING bulk/isoch path (usb_xhci.rs),
//!      reassembling UVC payload chunks into frames by the FID toggle,
//!   4. converts MJPEG / NV12 / YUY2 payloads to packed RGB888 for the
//!      camera pipeline (NV12 via RGA2 CSC when available).
//!
//! Limitations (v1, deliberate): ONE video device at a time (UVC state is a
//! single static), but it no longer claims a whole xHCI controller — since
//! the 2026-09-18 two-device refactor the dongle and a HID keyboard can
//! share one controller via independent channels/slots, with transfer
//! events routed by slot id; unplug is a controller reset, not a Disable
//! Slot; no audio; the claim-time
//! negotiation picks the largest frame ≤ 1920x1080 at ≤ 30 fps in the order
//! NV12 > YUY2 > MJPEG). `set_mode` re-negotiates the mode in place afterwards (`camera usb <WxH>`).
//!
//! Pure logic (descriptor walk, payload reassembly, converters, alt
//! selection, probe packing) is mirrored in tests/kernel_unit_tests.rs.
#![allow(dead_code)]

// ── Pure types ──────────────────────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum UvcFmt {
    Mjpeg,
    Nv12,
    Yuy2,
}

impl UvcFmt {
    /// Bytes per pixel of the wire format (NV12: 1.5).
    pub fn bpp_x100(self) -> u32 {
        match self {
            UvcFmt::Mjpeg => 0, // variable — required_bps uses max bitrate
            UvcFmt::Nv12 => 150,
            UvcFmt::Yuy2 => 200,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct FrameDesc {
    pub w: u16,
    pub h: u16,
    /// Default frame interval in 100 ns units (333_333 = 30 fps).
    pub interval_100ns: u32,
}

const EMPTY_FRAME: FrameDesc = FrameDesc {
    w: 0,
    h: 0,
    interval_100ns: 0,
};
/// Frame sizes kept per format.  8 was sized for the MS2109 dongle; a 4K
/// webcam lists 12-20 per format, often smallest first, so 1080p fell off
/// the end (2026-12-07 "support every camera" pass, host-tested only).
pub const MAX_FRAMES: usize = 24;
const EMPTY_FRAMES: [FrameDesc; MAX_FRAMES] = [EMPTY_FRAME; MAX_FRAMES];

/// The frame interval to ask for, from one VS_FRAME descriptor (`d`, at
/// least 26 bytes): the default when it is inside the 15..=30 fps window,
/// else the fastest listed interval inside it, else the default.  A webcam
/// whose default is 60 fps almost always lists 30 as well, at half the
/// bandwidth.  bFrameIntervalType 0 is a continuous min/max/step range.
pub fn frame_interval(d: &[u8]) -> u32 {
    let default = le32(d, 21);
    if rate_usable(default) {
        return default;
    }
    let n = d[25] as usize;
    if n == 0 {
        if d.len() >= 34 {
            let (min, max) = (le32(d, 26), le32(d, 30));
            if min <= SANE_MIN_INTERVAL_100NS && SANE_MIN_INTERVAL_100NS <= max {
                return SANE_MIN_INTERVAL_100NS;
            }
        }
        return default;
    }
    let mut best = 0u32;
    for i in 0..n {
        let at = 26 + 4 * i;
        if at + 4 > d.len() {
            break;
        }
        let v = le32(d, at);
        if rate_usable(v) && (best == 0 || v < best) {
            best = v;
        }
    }
    if best != 0 {
        best
    } else {
        default
    }
}

/// VideoStreaming alt settings kept per device.  Board 2026-12-07 (webcam
/// 328F:00AF on the EHCI path): PROBE answered max_payload=3072 and then "no
/// isochronous alt setting fits" - the table held 8, webcams list their alts
/// in ascending packet size (11-12 is usual), so the one 3x1024 alt at the end
/// was never recorded.
pub const MAX_ALTS: usize = 16;

#[derive(Copy, Clone, Debug)]
pub struct AltDesc {
    pub alt: u8,
    pub ep_addr: u8,
    pub is_bulk: bool,
    /// xHCI EP-context Max Packet Size (HS high-bandwidth already scaled:
    /// 1024×mult; SS: 1024, bursts live in `burst`).
    pub ctx_mps: u16,
    /// Raw wMaxPacketSize from the endpoint descriptor (2026-09-18): the
    /// isoc EP-context builder needs the unscaled value — MPS is
    /// bits [10:0], HS MaxBurst is bits [12:11] (xHCI §6.2.3 Table 6-7).
    pub mps_raw: u16,
    /// xHCI interval exponent (isoc only).
    pub interval: u8,
    /// xHCI EP-context Mult field (SS isoc: 0..2 = 1..3 packets/µframe).
    pub mult: u8,
    /// SS companion bMaxBurst (SS bulk/isoc; 0 for USB2).
    pub burst: u8,
    /// Precomputed wire capacity in bytes/second (for alt selection).
    pub bps: u32,
}

#[derive(Copy, Clone, Debug)]
pub struct FmtDesc {
    pub fmt: UvcFmt,
    pub fmt_index: u8,
    pub frames: [FrameDesc; MAX_FRAMES],
    pub n_frames: usize,
}

#[derive(Clone, Debug)]
pub struct UvcInfo {
    pub vid: u16,
    pub pid: u16,
    /// true when bcdUVC ≥ 1.50 → 34-byte probe/commit structs.
    pub uvc15: bool,
    /// true when bcdUVC ≥ 1.10 → VS_COMMIT_CONTROL exists (probe+commit
    /// negotiation); UVC 1.0 devices latch the format at the PROBE SET_CUR.
    pub uvc11: bool,
    pub vs_iface: u8,
    /// HID interface number (class 0x03) in the same config descriptor — on
    /// the MS2109 this is the 9-byte feature-report XDATA mailbox used by
    /// `camera xdump` (amnemonic MacroSilicon HID protocol doc, 2026-09-18).
    /// 0 = none; iface 0 is the VideoControl interface on these dongles, so
    /// zero is a safe "absent" sentinel.
    pub hid_iface: u8,
    pub formats: [FmtDesc; 3],
    pub n_formats: usize,
    pub alts: [AltDesc; MAX_ALTS],
    pub n_alts: usize,
}

fn le16(b: &[u8], i: usize) -> u16 {
    b[i] as u16 | ((b[i + 1] as u16) << 8)
}
fn le32(b: &[u8], i: usize) -> u32 {
    b[i] as u32 | ((b[i + 1] as u32) << 8) | ((b[i + 2] as u32) << 16) | ((b[i + 3] as u32) << 24)
}

/// `UvcState::ctrl` value of a camera claimed through `UvcHost` (the EHCI
/// path, 2026-12-07) instead of an xHCI controller index. Every xHCI-bound
/// entry point checks it first: an xHCI index is < 3.
pub const HOST_CTRL: usize = 0x100;

/// The control pipe of a host controller that is not xHCI (2026-12-07: the
/// EHCI High Speed path for the Type-A ports). `claim_on_host` negotiates
/// the stream through it; the controller then runs the isochronous endpoint
/// itself and hands each payload to `host_feed`.
pub trait UvcHost {
    /// One control transfer on the default pipe. `buf`/`len` describe the
    /// data stage (IN when bit 7 of `req_type` is set). False on any error.
    fn control(
        &mut self,
        req_type: u8,
        req: u8,
        value: u16,
        index: u16,
        buf: *mut u8,
        len: u16,
    ) -> bool;
}

/// What `claim_on_host` negotiated: the isochronous IN endpoint the
/// controller must now service.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct HostStream {
    pub ep_addr: u8,
    /// Raw wMaxPacketSize (bits 12:11 = additional transactions per µframe).
    pub mps_raw: u16,
    /// Bytes per service interval (`mps × transactions`), at most 3072.
    pub td_len: u16,
    pub b_interval: u8,
}

/// True when `speed` — the RAW xHCI PORTSC Port Speed ID that
/// `usb_xhci::reset_connected_port` hands to the claim (1=FS, 2=LS, 3=HS,
/// 4=SS, 5=SS+; xHCI §7.2.2.1.1) — is SuperSpeed or faster.
///
/// 2026-12-07: this module used to test `speed >= 5` under a comment that
/// read "4=HS 5=SS". The MS2109 dongle is High Speed (3) and never noticed,
/// but a USB 3 camera on a blue port enumerates at 4 and was set up as a
/// High Speed device: companion burst/mult ignored, 1024-byte TDs against a
/// device that sends bursts. Found reading the code for an EMeet 4K webcam;
/// BOARD-UNVERIFIED.
pub fn speed_is_ss(speed: u8) -> bool {
    speed >= 4
}

/// Bytes one isochronous service interval of this alt can carry — also the
/// largest single UVC payload it can deliver, and so the TD length.
/// HS: wMaxPacketSize with the high-bandwidth multiplier (already folded
/// into `ctx_mps`). SS: MaxPacket × (bMaxBurst+1) × (Mult+1) from the
/// endpoint companion (USB 3.2 §9.6.7), up to 1024×16×3 = 48 KiB.
pub fn alt_service_bytes(a: &AltDesc, speed: u8) -> u32 {
    if speed_is_ss(speed) {
        a.ctx_mps as u32 * (a.burst as u32 + 1) * (a.mult as u32 + 1)
    } else {
        a.ctx_mps as u32
    }
}

/// Isochronous TD fleet layout over one fixed buffer pool: `(stride, count)`.
/// The stride is the TD length rounded up to a cache line; the count is as
/// many TDs as the pool holds, at most `max_tds`. At the High Speed TD
/// length (3072) this is the 2026-10-22 fleet of 160; a 48 KiB SuperSpeed
/// TD gets fewer TDs, never a TD the pool cannot back.
pub fn isoc_fleet(td_len: usize, pool_bytes: usize, max_tds: usize) -> (usize, usize) {
    let stride = td_len.max(1).div_ceil(64) * 64;
    (stride, (pool_bytes / stride).min(max_tds))
}

/// Burst fields of an Isoch TRB's control word for a SuperSpeed TD
/// (xHCI §4.11.2.3, Linux xhci_get_burst_count /
/// xhci_get_last_burst_packet_count): TBC (bits 8:7) = bursts in the TD − 1,
/// TLBPC (bits 19:16) = packets in the last burst − 1, with a burst =
/// `max_burst`+1 packets of `mps`. Zero at HS/FS, where the fields stay
/// clear as before. 2026-12-07, BOARD-UNVERIFIED.
pub fn isoch_ss_burst_bits(len: u16, mps: u16, max_burst: u8) -> u32 {
    let mps = u32::from(mps.max(1));
    let per_burst = u32::from(max_burst & 0x0F) + 1;
    let packets = u32::from(len).div_ceil(mps).max(1);
    let tbc = (packets.div_ceil(per_burst) - 1) & 0x3;
    let residue = packets % per_burst;
    let tlbpc = if residue == 0 {
        per_burst - 1
    } else {
        residue - 1
    };
    (tbc << 7) | ((tlbpc & 0xF) << 16)
}

/// Capacity of one alt setting in bytes/second.
pub fn alt_bps(a: &AltDesc, speed: u8) -> u32 {
    // speed: raw PORTSC id, see `speed_is_ss`.
    // 2026-09-18: Mult/bMaxBurst apply ONLY at SuperSpeed (xHCI §6.2.3.6 —
    // both are reserved-zero for FS/HS endpoints; at HS the high-bandwidth
    // multiplier is already folded into ctx_mps from wMaxPacket bits
    // [12:11]). Applying a stray SS companion's mult/burst at USB2 inflates
    // apparent capacity 2-3× — that is how an uncompressed 1280x960 mode
    // could "fit" the MS2109's honest 24.576 MB/s HS pipe (alt mps 3072
    // B/µframe × 8000 µframe/s): YUY2 1280x960@30 needs 73.7 MB/s, NV12
    // 36.9 MB/s, MJPEG (512 KiB/frame budget) 15.7 MB/s — only MJPEG fits.
    let per_service = if a.is_bulk {
        let burst = if speed_is_ss(speed) {
            a.burst as u32
        } else {
            0
        };
        a.ctx_mps as u32 * (burst + 1)
    } else {
        alt_service_bytes(a, speed)
    };
    if a.is_bulk {
        // SS bulk: per µframe at up to 8 µframes/ms; HS: 1 packet/µframe.
        per_service * 8 * 1000
    } else {
        // isoc: one service per 2^(interval-1) µframes.
        let services_per_sec = 8_000u32 >> (a.interval.saturating_sub(1).min(15));
        per_service * services_per_sec
    }
}

/// Required wire capacity for a format/frame. MJPEG budgets 96 KiB/frame
/// (2026-09-18: silicon + community data — real MS2109 MJPEG 1080p frames
/// run ~50-150 KB, so 1080p60 ≈ 5.9 MB/s fits the 24.5 MB/s HS pipe; the
/// dongle's probed dwMaxPayloadTransferSize=3072 corroborates. The earlier
/// 512 KiB estimate needlessly rejected every 1080p MJPEG mode on USB2);
/// uncompressed uses the raw pixel size.
pub fn required_bps(fmt: UvcFmt, w: u16, h: u16, interval_100ns: u32) -> u64 {
    let frame_bytes = match fmt {
        // 96 KiB is the measured 1080p figure; above 1080p the budget grows
        // with the pixel count (4K = 384 KiB), unchanged at or below it.
        UvcFmt::Mjpeg => 96 * 1024u64 * ((w as u64) * (h as u64)).max(1920 * 1080) / (1920 * 1080),
        f => (w as u64) * (h as u64) * (f.bpp_x100() as u64) / 100,
    };
    frame_bytes * 10_000_000 / interval_100ns.max(1) as u64
}

/// Pick the alt index with the smallest capacity that still carries the
/// stream with 25 % headroom (`capacity × 4 ≥ required × 5`). Falls back to
/// the largest capacity alt when nothing suffices.
/// Choose a VideoStreaming alt setting.
///
/// `min_mps` (2026-09-22) is the device's OWN committed per-payload ceiling —
/// `dwMaxPayloadTransferSize` from the PROBE response — and an alt below it
/// must never be chosen no matter how well the average bitrate fits. Pass 0
/// when it is unknown.
///
/// Silicon: MJPEG 1080p60 needs only ~5.9 MB/s at our 96 KiB/frame budget, so
/// the old average-bitrate-only rule happily took the 2048 B/µframe alt
/// (16.4 MB/s — plenty on paper). But the MS2109 had committed to 3072-byte
/// payloads, so every payload overran a 2048-byte TD: 5640 fatal events
/// against 493 data events, 92% of TDs lost, cc=4/cc=15 storm, stream dead
/// after one frame. Average bandwidth is the wrong question for isoc; the
/// per-service-interval ceiling is the binding constraint.
pub fn select_alt(info: &UvcInfo, speed: u8, required: u64, min_mps: u16) -> Option<usize> {
    let mut best: Option<usize> = None;
    let mut best_bps = 0u64;
    for (i, a) in info.alts.iter().take(info.n_alts).enumerate() {
        // Bulk endpoints stream on demand — the per-payload ceiling is an
        // isoc service-interval concept and does not gate them.
        if !a.is_bulk && min_mps > 0 && alt_service_bytes(a, speed) < u32::from(min_mps) {
            continue;
        }
        let cap = alt_bps(a, speed) as u64;
        if cap * 4 >= required * 5 {
            return Some(i);
        }
        if cap > best_bps {
            best_bps = cap;
            best = Some(i);
        }
    }
    best
}

/// Walk a config descriptor and extract everything the driver needs.
/// `speed` is the xHCI PORTSC speed of the device (for alt capacity math —
/// kept out of AltDesc so the pure parser stays speed-independent apart
/// from this helper's caller). Returns None when no VS interface exists.
pub fn parse_uvc_info(cfg: &[u8], vid: u16, pid: u16) -> Option<UvcInfo> {
    let mut info = UvcInfo {
        vid,
        pid,
        uvc15: false,
        uvc11: false,
        vs_iface: 0,
        hid_iface: 0,
        formats: [FmtDesc {
            fmt: UvcFmt::Mjpeg,
            fmt_index: 0,
            frames: EMPTY_FRAMES,
            n_frames: 0,
        }; 3],
        n_formats: 0,
        alts: [AltDesc {
            alt: 0,
            ep_addr: 0,
            is_bulk: false,
            ctx_mps: 0,
            mps_raw: 0,
            interval: 1,
            mult: 0,
            burst: 0,
            bps: 0,
        }; MAX_ALTS],
        n_alts: 0,
    };
    let mut cur_alt: u8 = 0;
    let mut cur_fmt: i8 = -1;
    let mut first_vs: Option<u8> = None;
    let mut in_vs = false;
    let mut pos = 0usize;

    while pos + 2 <= cfg.len() {
        let len = cfg[pos] as usize;
        if len < 2 || pos + len > cfg.len() {
            break;
        }
        let dtype = cfg[pos + 1];
        let d = &cfg[pos..pos + len];
        match dtype {
            0x04 => {
                // INTERFACE
                if d.len() >= 9 {
                    let class = d[5];
                    let subclass = d[6];
                    cur_alt = d[3];
                    // The FIRST VideoStreaming interface only.  A camera
                    // with a second one (IR sensor, H.264 side stream) used
                    // to have its formats and alts merged into this table
                    // and its number overwrite `vs_iface`, so PROBE went to
                    // the wrong interface (2026-12-07 pass, host-tested).
                    let is_vs = class == 0x0E && subclass == 2;
                    if is_vs && first_vs.is_none() {
                        first_vs = Some(d[2]);
                        info.vs_iface = d[2];
                    }
                    in_vs = is_vs && first_vs == Some(d[2]);
                    if !in_vs {
                        cur_fmt = -1;
                    }
                    if class == 0x03 && info.hid_iface == 0 {
                        // HID interface (MS2109: the XDATA mailbox, iface 4).
                        info.hid_iface = d[2];
                    }
                }
            }
            0x05 => {
                // ENDPOINT (7 bytes; audio endpoints are 9). Belongs to the
                // current VS interface/alt.
                if in_vs && d.len() >= 7 && cur_alt > 0 && info.n_alts < MAX_ALTS {
                    let ep_type = d[3] & 0x03;
                    let is_bulk = ep_type == 2;
                    let is_isoc = ep_type == 1;
                    if (is_bulk || is_isoc) && (d[2] & 0x80) != 0 {
                        let mps_raw = le16(d, 4);
                        // USB2: bits [12:11] = additional transactions per
                        // microframe (value+1 total → scale MaxPacket for the
                        // EP context: 1024×(hbw+1), up to 3072).
                        // USB3: the SS companion (0x30) overrides burst/mult.
                        let hbw = (mps_raw >> 11) & 0x3;
                        let a = &mut info.alts[info.n_alts];
                        a.alt = cur_alt;
                        a.ep_addr = d[2];
                        a.is_bulk = is_bulk;
                        a.ctx_mps = (mps_raw & 0x7FF) * (hbw + 1);
                        a.mps_raw = mps_raw;
                        a.interval = d[6].max(1);
                        a.mult = 0;
                        a.burst = 0;
                        info.n_alts += 1;
                    }
                }
            }
            0x30 => {
                // SS ENDPOINT COMPANION — applies to the most recent alt.
                if d.len() >= 6 && info.n_alts > 0 {
                    let a = &mut info.alts[info.n_alts - 1];
                    a.burst = d[2];
                    // bMult: 0 = 1, 1 = 2, 2 = 3 packets per service.
                    a.mult = d[3].min(2);
                    if a.is_bulk {
                        // SS bulk carries full-size bursts of 1024.
                        a.ctx_mps = 1024;
                    }
                }
            }
            0x24 => {
                // CS_INTERFACE
                if d.len() < 3 {
                    // fallthrough handled by len check below
                } else {
                    let sub = d[2];
                    match sub {
                        0x01 => {
                            // VC_HEADER: bcdUVC @ [3..5]
                            if d.len() >= 5 {
                                let bcd = le16(d, 3);
                                info.uvc15 = bcd >= 0x0150;
                                info.uvc11 = bcd >= 0x0110;
                            }
                        }
                        0x04 => {
                            // VS_FORMAT_UNCOMPRESSED: guid @ [5..21]
                            // A format we do not keep must not leave
                            // `cur_fmt` on the one before it: its frames
                            // were appended there, shifting every frame
                            // index after them (I420 after YUY2).
                            cur_fmt = -1;
                            if in_vs && d.len() >= 22 && info.n_formats < 3 {
                                let fourcc = &d[5..9];
                                let fmt = if fourcc == b"NV12" {
                                    Some(UvcFmt::Nv12)
                                } else if fourcc == b"YUY2" {
                                    Some(UvcFmt::Yuy2)
                                } else {
                                    None // I420/YV12/… unsupported
                                };
                                if let Some(f) = fmt {
                                    info.formats[info.n_formats] = FmtDesc {
                                        fmt: f,
                                        fmt_index: d[3],
                                        frames: EMPTY_FRAMES,
                                        n_frames: 0,
                                    };
                                    cur_fmt = info.n_formats as i8;
                                    info.n_formats += 1;
                                }
                            }
                        }
                        0x06 => {
                            // VS_FORMAT_MJPEG
                            cur_fmt = -1;
                            if in_vs && d.len() >= 5 && info.n_formats < 3 {
                                info.formats[info.n_formats] = FmtDesc {
                                    fmt: UvcFmt::Mjpeg,
                                    fmt_index: d[3],
                                    frames: EMPTY_FRAMES,
                                    n_frames: 0,
                                };
                                cur_fmt = info.n_formats as i8;
                                info.n_formats += 1;
                            }
                        }
                        0x05 | 0x07 => {
                            // VS_FRAME_UNCOMPRESSED / VS_FRAME_MJPEG
                            if in_vs && cur_fmt >= 0 && d.len() >= 26 {
                                let f = &mut info.formats[cur_fmt as usize];
                                if f.n_frames < MAX_FRAMES {
                                    f.frames[f.n_frames] = FrameDesc {
                                        w: le16(d, 5),
                                        h: le16(d, 7),
                                        interval_100ns: frame_interval(d),
                                    };
                                    f.n_frames += 1;
                                }
                            }
                        }
                        // Any other format (frame-based H.264, DV, MPEG-2
                        // TS, ...): not kept, and its frames are not ours.
                        0x0A | 0x0C | 0x10 | 0x12 => cur_fmt = -1,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        pos += len;
    }

    if info.vs_iface == 0 || info.n_formats == 0 || info.n_alts == 0 {
        return None;
    }
    Some(info)
}

/// Choose the negotiated stream: preferred format order NV12 > YUY2 > MJPEG,
/// largest frame ≤ (max_w, max_h), default frame interval (≤ 30 fps).
/// Returns (format desc index, frame index, w, h, interval_100ns).
/// Usable frame-rate WINDOW for the 1080p pre-pass: 15..=30 fps, expressed
/// as frame intervals (100 ns units, so a LARGER interval is a slower rate).
///
/// 2026-09-22, two board iterations. Ranking purely by advertised rate took
/// MJPEG 1080p60 — above what this chip can encode — and the pipe collapsed
/// after one frame (24042 fatal events against 426 data). Capping only the
/// TOP of the range then backfired: this unit advertises no MJPEG 1080p30 at
/// all, so the "at most 30 fps" rule made YUY2 1080p@5 the preferred mode,
/// and 5 fps is not a policy choice — it is the USB2 uncompressed ceiling,
/// the mode that never completes a single frame (eof_chunks=0,
/// fid_toggles=0, a 3.6 MB partial frame sitting in the assembler).
///
/// A rate is unusable at BOTH ends. Below ~15 fps it is not video; above
/// 30 fps this class of chip cannot hold it. So: prefer any mode inside the
/// window, fastest first; when nothing is inside it — which is this dongle,
/// offering only 60 fps compressed and 5 fps uncompressed — take the
/// FASTEST, because a mode that delivers frames badly beats one that
/// delivers none.
pub const SANE_MIN_INTERVAL_100NS: u32 = 333_333; // 30 fps
pub const SANE_MAX_INTERVAL_100NS: u32 = 666_666; // 15 fps

/// True when a frame interval falls inside the usable window. One function
/// for both sides of the ranking comparison on purpose: the first cut open-
/// coded the test twice and the two copies drifted — one kept only the lower
/// bound, which let 5 fps rank as usable and beat a 60 fps mode outright.
pub fn rate_usable(interval_100ns: u32) -> bool {
    interval_100ns >= SANE_MIN_INTERVAL_100NS && interval_100ns <= SANE_MAX_INTERVAL_100NS
}

/// Rate-window verdict for a (format, interval) pair.
///
/// COMPRESSED formats are exempt, and `camera modes` on the board is why:
/// this dongle advertises EVERY MJPEG mode at 60 fps, 1080p down to 800x600,
/// with no 30 fps option anywhere. That is a firmware convention, not eight
/// independent claims about encoder throughput — for MJPEG, dwFrameInterval
/// is the CEILING the device will not exceed, and it delivers whatever the
/// HDMI source actually supplies. Judging MJPEG by it rejected every
/// compressed mode the device has.
///
/// For uncompressed formats the advertised rate is real and bandwidth-bound
/// — YUY2 1080p@5 is 5 fps because 1920x1080x2 bytes at 5 Hz is already
/// 20.7 MB/s of a 24 MB/s pipe — so the window still applies there, and is
/// what keeps the claim off the 5 fps mode that never completed a frame.
///
/// Without this exemption the only in-window mode on this device is YUY2
/// 800x600@20: the rule would trade 1080p MJPEG for 800x600 uncompressed on
/// the strength of an advertised number that does not mean what it appears
/// to mean.
pub fn rate_acceptable(fmt: UvcFmt, interval_100ns: u32) -> bool {
    match fmt {
        UvcFmt::Mjpeg => true,
        _ => rate_usable(interval_100ns),
    }
}

pub fn pick_stream(
    info: &UvcInfo,
    max_w: u16,
    max_h: u16,
    max_bps: u64,
) -> Option<(usize, usize, u16, u16, u32)> {
    // `max_bps` is the largest alt-setting capacity the device exposes (at
    // the device's bus speed) — a stream that can't fit with 25 % headroom
    // (`req×5 ≤ max_bps×4`) is skipped, so a preferred-but-unaffordable
    // uncompressed mode (e.g. YUY2 1080p30 ≈ 124 MB/s on a 24.5 MB/s USB2
    // high-bandwidth pipe — observed 2026-09 on the MS2109) falls through to
    // a mode that actually streams instead of dropping 80 % of packets.
    //
    // 2026-09-18: 1080p-first pre-pass. 1920x1080 is the capture sweet spot
    // for HDMI monitoring, and a tight 5 fps at 1080p beats 8 fps at 960p
    // for that job — isoc drops show as torn frames and the reassembler
    // tolerates them (short frames are zero-filled/rejected cleanly). So an
    // exact-1080p frame that RAW-fits (frame_fits_explicit, no headroom
    // margin — e.g. MS2109 YUY2 1080p@5 = 20.7 MB/s vs the 24.5 MB/s HS
    // pipe) wins over any smaller headroom-fitting mode. Devices not
    // offering 1080p (or whose pipe can't carry it even raw) fall through
    // to the old headroom-based selection below, unchanged.
    //
    // 2026-09-21: at 1080p, pick by FRAME RATE first and only then by format
    // order. The pre-2026-09-21 pre-pass returned the first raw-fitting
    // 1080p frame in NV12 > YUY2 > MJPEG order, which on an MS2109 means
    // YUY2 1080p@5 — and 5 fps is not a policy choice there, it is the
    // uncompressed ceiling of a USB 2.0 pipe. The vendor spec for this chip
    // is explicit: 1920x1080 is MJPEG 30 fps / YUY2 5 fps. Silicon agreed —
    // claimed at interval_100ns=2000000 (5 fps) the dongle put ~3.86 MB of a
    // 4.15 MB frame on the wire and then stopped: eof_chunks=0,
    // fid_toggles=0, nothing ever completed. Ranking by interval makes the
    // same descriptors yield MJPEG@30, which is what every other host runs
    // on these dongles, and costs a JPEG decode we already do in NEON.
    // Equal rates still fall back to NV12 > YUY2 > MJPEG, so an uncompressed
    // format never loses to MJPEG at the same fps.
    if max_w >= 1920 && max_h >= 1080 {
        // (fi, fr, interval_100ns, format rank)
        let mut best_1080: Option<(usize, usize, u32, usize)> = None;
        for (rank, prio) in [UvcFmt::Nv12, UvcFmt::Yuy2, UvcFmt::Mjpeg]
            .iter()
            .enumerate()
        {
            for fi in 0..info.n_formats {
                if info.formats[fi].fmt != *prio {
                    continue;
                }
                for fr in 0..info.formats[fi].n_frames {
                    let f = info.formats[fi].frames[fr];
                    if f.w != 1920
                        || f.h != 1080
                        || !frame_fits_explicit(*prio, 1920, 1080, f.interval_100ns, max_bps)
                    {
                        continue;
                    }
                    // Two-level rate key, then format order:
                    //   1. ACCEPTABLE — rejects an out-of-window rate only
                    //      for uncompressed formats, where the advertised
                    //      rate is real (YUY2 1080p@5 loses here).
                    //   2. IN-WINDOW — among acceptable modes, a 15..=30 fps
                    //      rate is still preferred, so a device that really
                    //      does offer MJPEG 1080p30 alongside 1080p60 gets
                    //      the 30: half the bandwidth on a pipe this tight,
                    //      for a rate no capture use here needs to exceed.
                    //      This dongle offers no such choice — every MJPEG
                    //      mode is 60 — so the level simply never binds and
                    //      MJPEG 1080p60 is chosen on level 1 alone.
                    //   3. faster, then NV12 > YUY2 > MJPEG.
                    let key = (
                        rate_acceptable(*prio, f.interval_100ns),
                        rate_usable(f.interval_100ns),
                    );
                    let better = match best_1080 {
                        None => true,
                        Some((bfi, _, bi, br)) => {
                            let best_key =
                                (rate_acceptable(info.formats[bfi].fmt, bi), rate_usable(bi));
                            match (key, best_key) {
                                (k, b) if k > b => true,
                                (k, b) if k < b => false,
                                _ => f.interval_100ns < bi || (f.interval_100ns == bi && rank < br),
                            }
                        }
                    };
                    if better {
                        best_1080 = Some((fi, fr, f.interval_100ns, rank));
                    }
                }
            }
        }
        // 1080p only WINS if it can actually run (2026-09-22 board). The
        // pre-pass used to return the best 1080p candidate unconditionally,
        // which on this dongle means MJPEG@60 — a rate the chip cannot hold:
        // 2564 fatal events against 780 data, 3 frames in 10777 completions.
        // Forcing the flagship resolution onto a mode that does not stream
        // is worse than a smaller picture that does, so when no 1080p mode
        // lands inside the usable window we fall through to the general
        // selection below, which can choose e.g. 720p@30. A device whose
        // ONLY modes are 1080p still lands back on them there — the
        // fall-through costs nothing when there is no alternative.
        if let Some((fi, fr, interval, _)) = best_1080 {
            if rate_acceptable(info.formats[fi].fmt, interval) {
                return Some((fi, fr, 1920, 1080, interval));
            }
        }
    }
    let mut best: Option<(usize, usize, u16, u16, u32)> = None;
    let mut best_area = 0u32;
    // Whether `best` currently holds a usable-rate mode. Largest area is the
    // right tie-break only AMONG modes that run: a bigger picture at a rate
    // the chip cannot hold delivers nothing (2026-09-22 board, MJPEG
    // 1080p60). A usable-rate candidate therefore outranks any
    // unusable-rate one regardless of area, and area decides among equals.
    let mut best_usable = false;
    // Format preference NV12 > YUY2 > MJPEG. The 2026-09-18 note asked
    // whether "MS2109 high-res YUY2 streams exactly one frame then goes
    // silent" would hold; it did (2026-09-21 silicon + vendor spec), but the
    // fix belongs in the 1080p pre-pass above, which now ranks by frame
    // rate. This sub-1080p fallback keeps the uncompressed-first order on
    // purpose: at low resolutions YUY2 fits comfortably and skips a JPEG
    // decode per frame.
    for prio in [UvcFmt::Nv12, UvcFmt::Yuy2, UvcFmt::Mjpeg] {
        for fi in 0..info.n_formats {
            if info.formats[fi].fmt != prio {
                continue;
            }
            for fr in 0..info.formats[fi].n_frames {
                let f = info.formats[fi].frames[fr];
                if f.w == 0 || f.h == 0 || f.w > max_w || f.h > max_h {
                    continue;
                }
                if !frame_fits(prio, f.w, f.h, f.interval_100ns, max_bps) {
                    continue;
                }
                let area = f.w as u32 * f.h as u32;
                let usable = rate_acceptable(prio, f.interval_100ns);
                let better = match best {
                    None => true,
                    Some(_) => match (usable, best_usable) {
                        (true, false) => true,
                        (false, true) => false,
                        _ => area > best_area,
                    },
                };
                if better {
                    best_area = area;
                    best_usable = usable;
                    best = Some((fi, fr, f.w, f.h, f.interval_100ns));
                }
            }
        }
        if best.is_some() {
            return best;
        }
    }
    best
}

/// The 25 %-headroom fit rule (2026-09-18 — single source of truth, shared
/// by pick_stream and the `camera modes` annotation): a frame fits the
/// pipe when required×5 ≤ capacity×4. Used by the AUTO picker, which must
/// leave slack for poll jitter.
pub fn frame_fits(fmt: UvcFmt, w: u16, h: u16, interval_100ns: u32, max_bps: u64) -> bool {
    let req = required_bps(fmt, w, h, interval_100ns);
    req.saturating_mul(5) <= max_bps.saturating_mul(4)
}

/// Fit rule for EXPLICIT user requests (`camera usb WxH`, 2026-09-18): raw
/// capacity only — req ≤ capacity. The headroom rule is an auto-picker
/// stability margin, not a hard wire limit; an explicit ask may
/// deliberately ride the limit (the dongle drops frames, it doesn't
/// corrupt them — and a "need 20 MB/s, have 24 MB/s → exceeds" rejection
/// was self-contradictory nonsense on the console). Callers warn when a
/// mode fits raw but not with headroom.
pub fn frame_fits_explicit(fmt: UvcFmt, w: u16, h: u16, interval_100ns: u32, max_bps: u64) -> bool {
    required_bps(fmt, w, h, interval_100ns) <= max_bps
}

/// Outcome of an exact-WxH mode lookup (`camera usb WxH`, 2026-09-18).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ModePick {
    /// (format desc index, frame desc index) of the highest-priority
    /// matching mode that fits the pipe (raw fit — explicit request rule).
    Fits(usize, usize),
    /// A matching frame exists but exceeds raw capacity: (required,
    /// available) of the cheapest matching mode, for the error message.
    TooBig(u64, u64),
    /// No frame descriptor with this WxH at all.
    NoMatch,
}

/// Find a frame descriptor matching exactly WxH, format preference
/// NV12 > YUY2 > MJPEG, that passes the explicit-request raw fit rule.
pub fn pick_exact_mode(info: &UvcInfo, max_bps: u64, w: u16, h: u16) -> ModePick {
    pick_exact_mode_in_order(
        info,
        max_bps,
        w,
        h,
        &[UvcFmt::Nv12, UvcFmt::Yuy2, UvcFmt::Mjpeg],
    )
}

/// Same, restricted to one format (`camera usb WxH mjpeg`, 2026-09-18).
pub fn pick_exact_mode_fmt(info: &UvcInfo, max_bps: u64, w: u16, h: u16, fmt: UvcFmt) -> ModePick {
    pick_exact_mode_in_order(info, max_bps, w, h, &[fmt])
}

fn pick_exact_mode_in_order(
    info: &UvcInfo,
    max_bps: u64,
    w: u16,
    h: u16,
    order: &[UvcFmt],
) -> ModePick {
    let mut cheapest: Option<u64> = None;
    for prio in order {
        for fi in 0..info.n_formats {
            if info.formats[fi].fmt != *prio {
                continue;
            }
            for fr in 0..info.formats[fi].n_frames {
                let f = info.formats[fi].frames[fr];
                if f.w != w || f.h != h {
                    continue;
                }
                if frame_fits_explicit(*prio, w, h, f.interval_100ns, max_bps) {
                    return ModePick::Fits(fi, fr);
                }
                let req = required_bps(*prio, w, h, f.interval_100ns);
                cheapest = Some(cheapest.map_or(req, |c: u64| c.min(req)));
            }
        }
    }
    match cheapest {
        Some(req) => ModePick::TooBig(req, max_bps),
        None => ModePick::NoMatch,
    }
}

/// Largest-area frame of format `fmt` that raw-fits the pipe
/// (`camera usb <fmt>` with no WxH, 2026-09-18).
pub fn pick_largest_in_fmt(info: &UvcInfo, max_bps: u64, fmt: UvcFmt) -> Option<(u16, u16)> {
    let mut best = None;
    let mut best_area = 0u32;
    for fi in 0..info.n_formats {
        if info.formats[fi].fmt != fmt {
            continue;
        }
        for fr in 0..info.formats[fi].n_frames {
            let f = info.formats[fi].frames[fr];
            if f.w == 0 || f.h == 0 {
                continue;
            }
            if !frame_fits_explicit(fmt, f.w, f.h, f.interval_100ns, max_bps) {
                continue;
            }
            let area = f.w as u32 * f.h as u32;
            if area > best_area {
                best_area = area;
                best = Some((f.w, f.h));
            }
        }
    }
    best
}

/// Parse a format override token (`camera usb … [yuy2|mjpeg|nv12]`,
/// case-insensitive; `mjpg` accepted as an alias).
pub fn parse_fmt_token(s: &[u8]) -> Option<UvcFmt> {
    let mut lower = [0u8; 8];
    if s.is_empty() || s.len() > 5 {
        return None;
    }
    for (i, b) in s.iter().enumerate() {
        lower[i] = b.to_ascii_lowercase();
    }
    match &lower[..s.len()] {
        b"yuy2" => Some(UvcFmt::Yuy2),
        b"mjpeg" | b"mjpg" => Some(UvcFmt::Mjpeg),
        b"nv12" => Some(UvcFmt::Nv12),
        _ => None,
    }
}

/// MS2109 input-signal status byte (vendor HID mailbox cmd 0xB5, address
/// `MS2109_SIGNAL_ADDR`): bit 4 is an INVERTED "no signal" flag — clear
/// means a video signal is locked, set means none. Stock boards ship no
/// working HDMI-lock LED, so this byte is the only honest answer on the
/// device (2026-09-22).
///
/// The chip only refreshes it while USB video streaming is ACTIVE; read
/// with the stream stopped it returns a stale value, which is why
/// `camera signal` gates on live data events rather than on the claim.
/// How long a completed-but-unread frame may hold the capture pipeline
/// before it is discarded (ms).
///
/// 2026-09-22 board: `process_event` drops EVERY chunk while `frame_ready`
/// is set, and nothing consumes frames unless the operator runs
/// `camera capture`/`preview`/`stream`. So a bare `camera usb` captured one
/// frame and then froze the pipeline — payload_chunks stuck at 256 while the
/// bus did 33309 completions — and whatever was read later was that first
/// stale frame, not live video. Holding is still right (it is what keeps a
/// frame intact for a reader), but holding FOREVER is not: for HDMI
/// monitoring a frame this old is worse than no frame, because it is
/// indistinguishable from live output. 250 ms is several frame intervals at
/// any rate we negotiate, so a prompt reader never loses its frame.
pub const FRAME_HOLD_STALE_MS: u64 = 250;

/// True when a held frame has outlived [`FRAME_HOLD_STALE_MS`]. Pure so the
/// policy is testable without hardware; `freq_hz == 0` (no timer) disables
/// expiry rather than expiring everything.
pub fn frame_hold_expired(held_ticks: u64, now_ticks: u64, freq_hz: u64) -> bool {
    if freq_hz == 0 {
        return false;
    }
    let limit = freq_hz.saturating_mul(FRAME_HOLD_STALE_MS) / 1000;
    now_ticks.saturating_sub(held_ticks) > limit.max(1)
}

/// Blocked-chunk ceiling for a held frame — the wall-clock rule's backstop.
///
/// At one TD per 125 us microframe this is ~250 ms of traffic, matching
/// [`FRAME_HOLD_STALE_MS`], but it is derived from events the driver has
/// actually counted rather than from the timer.
///
/// 2026-09-22 board: with the time rule alone, a frame sat held while 21040
/// chunks were discarded and frames_expired stayed at 0 — the release never
/// fired across ~2.6 s of traffic. Both completion paths stamp
/// frame_ready_ticks and the counter frequency is non-zero elsewhere, so the
/// reason is not established. That is exactly why this exists: a
/// back-pressure release whose correctness depends on a clock the driver
/// cannot verify is one that fails silently and wedges the pipeline. This
/// one counts the thing being lost.
pub const FRAME_HOLD_STALE_CHUNKS: u32 = 2000;

/// Release a held frame when EITHER rule trips: stale by the clock, or this
/// many chunks discarded behind it.
pub fn frame_hold_should_release(
    held_ticks: u64,
    now_ticks: u64,
    freq_hz: u64,
    blocked_chunks: u32,
) -> bool {
    blocked_chunks >= FRAME_HOLD_STALE_CHUNKS || frame_hold_expired(held_ticks, now_ticks, freq_hz)
}

/// Isoc liveness-watchdog threshold (ms, 2026-10-22): how long the streaming
/// endpoint may produce ZERO transfer events before `pump()` runs ring
/// recovery. Several hundred microframe periods at the 125 µs ESIT — a
/// healthy endpoint completes a TD every service interval even when the
/// device has nothing to send (full-residual completions, counted as
/// `idle_events`), so total silence for this long is never legitimate.
pub const LIVENESS_STALL_MS: u64 = 750;

/// True when the video endpoint has produced NO events for longer than
/// `threshold_ms` — the 2026-10-22 board failure mode (Orange Pi 5B +
/// MS2109): the isoc stream completed exactly ONE frame, then the endpoint
/// went permanently silent — `our_events` frozen, `frames_completed` stuck
/// at 1, every read serving a stale held frame, while the diag counters
/// showed cc=15 (Ring Overrun) storms and 1000+ `fatal_events` of dropped
/// TDs. The rearm-only isoc error model cannot fix this: per-TD rearm
/// answers ERRORED completions, but here there are NO completions at all.
///
/// Pure so the policy is testable without hardware; tick/freq handling
/// mirrors [`frame_hold_expired`] (`freq_hz == 0` disables the watchdog
/// rather than firing it blind), except the delta uses `wrapping_sub` so a
/// tick wraparound mid-window can't wedge the watchdog off.
pub fn liveness_stalled(
    last_events: u64,
    cur_events: u64,
    last_ticks: u64,
    now_ticks: u64,
    freq_hz: u64,
    threshold_ms: u64,
) -> bool {
    if cur_events != last_events {
        // ANY completion (payload, idle, or dropped TD) is progress — the
        // rearm-only model handles those.
        return false;
    }
    if freq_hz == 0 {
        return false;
    }
    let limit = freq_hz.saturating_mul(threshold_ms) / 1000;
    now_ticks.wrapping_sub(last_ticks) >= limit.max(1)
}

pub const MS2109_SIGNAL_ADDR: u16 = 0x20;
pub const MS2109_NO_SIGNAL_BIT: u8 = 0x10;

pub fn ms2109_signal_present(status: u8) -> bool {
    status & MS2109_NO_SIGNAL_BIT == 0
}

/// Parse a `WxH` mode argument (`1920x1080`, either case of x). Pure; used
/// by `camera usb WxH` (the CLI's parse_mode_wh predates it and stays for
/// the hdmi path).
pub fn parse_wxh(s: &[u8]) -> Option<(u16, u16)> {
    let split = s.iter().position(|b| *b == b'x' || *b == b'X')?;
    let w = parse_dec_u16(&s[..split])?;
    let h = parse_dec_u16(&s[split + 1..])?;
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

fn parse_dec_u16(s: &[u8]) -> Option<u16> {
    if s.is_empty() {
        return None;
    }
    let mut v: u32 = 0;
    for b in s {
        if !b.is_ascii_digit() {
            return None;
        }
        v = v * 10 + u32::from(b - b'0');
        if v > 0xFFFF {
            return None;
        }
    }
    Some(v as u16)
}

/// Short wire-format name for CLI printing (`camera modes`).
pub fn fmt_name(f: UvcFmt) -> &'static str {
    match f {
        UvcFmt::Mjpeg => "MJPEG",
        UvcFmt::Nv12 => "NV12",
        UvcFmt::Yuy2 => "YUY2",
    }
}

/// Outcome of a `camera usb WxH` mode switch (2026-09-18).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SetModeResult {
    Ok,
    /// Accepted, but the mode fits only RAW (fails the 25%-headroom rule):
    /// (required_bps, available_bps) for the CLI's tight-fit warning.
    OkTight(u64, u64),
    NoDevice,
    NoSuchMode,
    /// (required_bps, available_bps) for the error message.
    ExceedsBandwidth(u64, u64),
    /// The device refused the PROBE handshake.
    ProbeFailed,
    /// SET_INTERFACE / Configure Endpoint failed.
    EndpointFailed,
}

/// Largest `(w, h)` with the aspect of `sw` x `sh` that fits `bw` x `bh`
/// (two-camera side-by-side view, 2026-12-08).  `(0, 0)` when any side is 0.
pub fn fit_box(sw: usize, sh: usize, bw: usize, bh: usize) -> (usize, usize) {
    if sw == 0 || sh == 0 || bw == 0 || bh == 0 {
        return (0, 0);
    }
    // Width-limited when bw/sw <= bh/sh.
    if bw * sh <= bh * sw {
        (bw, (sh * bw / sw).max(1))
    } else {
        ((sw * bh / sh).max(1), bh)
    }
}

/// Nearest-neighbour RGB888 scale of `src` (`sw` x `sh`) into `dst`
/// (`dw` x `dh`).  False (nothing written) when a buffer is too small.
pub fn scale_rgb_nearest(
    src: &[u8],
    sw: usize,
    sh: usize,
    dst: &mut [u8],
    dw: usize,
    dh: usize,
) -> bool {
    if sw == 0
        || sh == 0
        || dw == 0
        || dh == 0
        || src.len() < sw * sh * 3
        || dst.len() < dw * dh * 3
    {
        return false;
    }
    for y in 0..dh {
        let srow = (y * sh / dh) * sw * 3;
        let drow = y * dw * 3;
        for x in 0..dw {
            let s = srow + (x * sw / dw) * 3;
            let d = drow + x * 3;
            dst[d..d + 3].copy_from_slice(&src[s..s + 3]);
        }
    }
    true
}

/// Outcome of a `try_claim` offer (2026-10-22 replug fix). The old `bool`
/// conflated "not a UVC device" with "it IS a UVC device but the claim
/// failed" — after a replug the MS2109 re-enumerated fine, the claim failed
/// (device not ready to answer PROBE straight off the port reset), the HID
/// claim then succeeded, and hotplug considered the device settled: the UVC
/// claim was never retried and streaming stayed off until reboot. `Failed`
/// tells the enumerator to return failure so the hotplug cooldown path
/// re-enumerates until the claim lands.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ClaimResult {
    /// No `VideoStreaming` interface in the config descriptor (cheap, silent).
    NotUvc,
    /// A `VideoStreaming` interface exists but negotiation/config failed.
    Failed,
    /// Streaming endpoint configured, TD fleet armed.
    Claimed,
}

// ── MS2109 XDATA mailbox (pure packing/parsing) ─────────────────────────────

/// MS2109 HID XDATA-read SET_REPORT payload (report ID 0, cmd 0xB5 = read
/// XDATA byte; amnemonic MacroSilicon HID protocol doc, 2026-09-18):
/// [0x00, 0xB5, addr_lo, addr_hi, 0, 0, 0, 0, 0].
pub fn pack_ms2109_xdata_read(buf: &mut [u8; 9], addr: u16) {
    buf[0] = 0x00;
    buf[1] = 0xB5;
    buf[2] = addr as u8;
    buf[3] = (addr >> 8) as u8;
    for b in &mut buf[4..] {
        *b = 0;
    }
}

/// Validate a GET_REPORT response to the XDATA read
/// ([0x00, 0xB5, addr_lo, addr_hi, value, ...]) and return the byte.
pub fn parse_ms2109_xdata_read(resp: &[u8], addr: u16) -> Option<u8> {
    if resp.len() < 5
        || resp[0] != 0x00
        || resp[1] != 0xB5
        || resp[2] != addr as u8
        || resp[3] != (addr >> 8) as u8
    {
        return None;
    }
    Some(resp[4])
}

/// Pack a VideoProbe/CommitControl request payload (26-byte UVC 1.1 or
/// 34-byte UVC 1.5 — same leading fields).
pub fn pack_probe(buf: &mut [u8], fmt_index: u8, frame_index: u8, interval_100ns: u32) {
    for b in buf.iter_mut() {
        *b = 0;
    }
    buf[2] = fmt_index;
    buf[3] = frame_index;
    buf[4..8].copy_from_slice(&interval_100ns.to_le_bytes());
}

/// Parse a returned probe/commit payload; None when the device refused the
/// values (format/frame/interval mismatch).
pub fn probe_accepts(buf: &[u8], fmt_index: u8, frame_index: u8, interval_100ns: u32) -> bool {
    if buf.len() < 8 {
        return false;
    }
    // The device may answer with the nearest interval it supports (UVC 1.1
    // 4.3.1.1 - negotiation, not an echo).  Demanding our own number back
    // refused such cameras outright; the answer is what COMMIT then sends,
    // so only the format and the frame have to be the ones asked for.
    let _ = interval_100ns;
    buf[2] == fmt_index && buf[3] == frame_index && le32(buf, 4) != 0
}

// ── Payload reassembly (pure) ───────────────────────────────────────────────

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AsmEvent {
    /// Chunk appended (or dropped without a frame boundary).
    Continue,
    /// A frame completed with `usize` bytes; the buffer holds it. The
    /// FID-toggling chunk was NOT consumed — the caller stashes it and
    /// re-feeds it into the reset assembler (it starts the new frame).
    FrameComplete(usize),
    /// A frame completed with `usize` bytes via the EOF bit (2026-09-18):
    /// the EOF chunk WAS consumed (its payload belongs to the completed
    /// frame, appended before completion — Linux uvc_video_decode_end).
    /// The caller must NOT stash/re-feed it.
    FrameCompleteEof(usize),
    /// Fatal chunk error (bad header): drop it.
    Resync,
}

#[derive(Copy, Clone)]
pub struct Reasm {
    /// bit7 = FID known; bit0 = expected FID.
    pub expect: u8,
    pub fill: usize,
    /// Timing the camera put in its newest payload header (2026-12-11):
    /// see `HeaderTimes`.  Kept across `reset`.
    pub times: HeaderTimes,
}

/// Optional timing fields of a UVC payload header (UVC 1.5 §2.4.3.3):
/// PTS = the sensor's presentation time stamp of the frame (bit 2 of
/// bmHeaderInfo, 4 bytes), SCR = source clock reference (bit 3, 6 bytes:
/// a 32-bit device-clock value + the 11-bit USB SOF number it was taken
/// at).  Both count in the camera's own clock (dwClockFrequency of the
/// VideoControl header).  A camera may send neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeaderTimes {
    pub pts: Option<u32>,
    pub scr: Option<(u32, u16)>,
}

/// Read PTS / SCR from one payload header, bounded by its own length.
pub fn header_times(chunk: &[u8]) -> HeaderTimes {
    let mut t = HeaderTimes::default();
    let (Some(&hlen), Some(&info)) = (chunk.first(), chunk.get(1)) else {
        return t;
    };
    let hdr = &chunk[..usize::from(hlen).min(chunk.len())];
    let mut at = 2usize;
    if info & 0x04 != 0 {
        if let Some(b) = hdr.get(at..at + 4) {
            t.pts = Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        }
        at += 4;
    }
    if info & 0x08 != 0 {
        if let Some(b) = hdr.get(at..at + 6) {
            t.scr = Some((
                u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                u16::from_le_bytes([b[4], b[5]]) & 0x7FF,
            ));
        }
    }
    t
}

/// The camera's controls, from its VideoControl descriptors (2026-12-11):
/// the Camera Terminal's bmControls (exposure, focus, zoom, pan/tilt,
/// roll...) and the Processing Unit's (brightness, white balance...).
/// UVC has no standard mirror/flip control; orientation exists only as
/// Roll and Pan/Tilt.  `clock_hz` = dwClockFrequency of the VC header, the
/// unit of PTS/SCR.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VcControls {
    pub camera: Option<u32>,
    pub processing: Option<u32>,
    pub clock_hz: Option<u32>,
}

/// Camera Terminal bmControls bit names (UVC 1.5 table 3-6).
pub const CT_CONTROL_NAMES: [&str; 22] = [
    "scanning-mode",
    "auto-exposure-mode",
    "auto-exposure-priority",
    "exposure",
    "exposure-relative",
    "focus",
    "focus-relative",
    "iris",
    "iris-relative",
    "zoom",
    "zoom-relative",
    "pan-tilt",
    "pan-tilt-relative",
    "roll",
    "roll-relative",
    "reserved15",
    "reserved16",
    "focus-auto",
    "privacy",
    "focus-simple",
    "window",
    "region-of-interest",
];
/// Processing Unit bmControls bit names (UVC 1.5 table 3-8).
pub const PU_CONTROL_NAMES: [&str; 19] = [
    "brightness",
    "contrast",
    "hue",
    "saturation",
    "sharpness",
    "gamma",
    "white-balance-temperature",
    "white-balance-component",
    "backlight-compensation",
    "gain",
    "power-line-frequency",
    "hue-auto",
    "white-balance-temperature-auto",
    "white-balance-component-auto",
    "digital-multiplier",
    "digital-multiplier-limit",
    "analog-video-standard",
    "analog-video-lock-status",
    "contrast-auto",
];

fn le_bits(b: &[u8]) -> u32 {
    b.iter()
        .take(4)
        .enumerate()
        .fold(0u32, |a, (i, &v)| a | (u32::from(v) << (8 * i)))
}

/// Scan a configuration descriptor for the VideoControl interface's
/// class-specific descriptors.  Bounded: a zero or overlong bLength stops.
pub fn parse_vc_controls(cfg: &[u8]) -> VcControls {
    let mut out = VcControls::default();
    let mut in_vc = false;
    let mut i = 0usize;
    while i + 2 <= cfg.len() {
        let len = usize::from(cfg[i]);
        if len < 2 || i + len > cfg.len() {
            break;
        }
        let d = &cfg[i..i + len];
        match d[1] {
            // INTERFACE: class 0x0E (video), subclass 1 = VideoControl.
            0x04 if len >= 7 => in_vc = d[5] == 0x0E && d[6] == 0x01,
            0x24 if in_vc && len >= 3 => match d[2] {
                // VC_HEADER: dwClockFrequency at offset 7.
                0x01 if len >= 11 => out.clock_hz = Some(le_bits(&d[7..11])),
                // INPUT_TERMINAL, wTerminalType 0x0201 = ITT_CAMERA.
                0x02 if len >= 15 && d[4] == 0x01 && d[5] == 0x02 => {
                    let n = usize::from(d[14]);
                    if let Some(b) = d.get(15..15 + n) {
                        out.camera = Some(le_bits(b));
                    }
                }
                // PROCESSING_UNIT: bControlSize at 7, bmControls from 8.
                0x05 if len >= 8 => {
                    let n = usize::from(d[7]);
                    if let Some(b) = d.get(8..8 + n) {
                        out.processing = Some(le_bits(b));
                    }
                }
                _ => {}
            },
            _ => {}
        }
        i += len;
    }
    out
}

impl Reasm {
    pub const fn new() -> Self {
        Self {
            expect: 0,
            fill: 0,
            times: HeaderTimes {
                pts: None,
                scr: None,
            },
        }
    }

    pub fn reset(&mut self) {
        self.expect = 0;
        self.fill = 0;
    }
}

/// UVC payload header: byte0 = header length (incl. itself), byte1 =
/// bmHeaderInfo (bit0 FID, bit1 EOF, bit6 error), then optional PTS/SCR.
/// Parse and validate against the chunk length.
pub fn payload_data<'a>(chunk: &'a [u8]) -> Result<(&'a [u8], u8, bool), ()> {
    if chunk.len() < 2 {
        return Err(());
    }
    let hlen = chunk[0] as usize;
    if hlen < 2 || hlen > chunk.len() {
        return Err(());
    }
    let info = chunk[1];
    if info & 0x40 != 0 {
        // Error bit set — discard the payload.
        return Err(());
    }
    Ok((&chunk[hlen..], info & 1, info & 2 != 0))
}

/// Feed one wire chunk (payload header + data) into the frame buffer.
///
/// 2026-09-18: Linux uvc_video.c completion semantics. A frame completes
/// when (a) the FID toggles and the current frame holds data — the toggling
/// chunk is NOT consumed, it starts the new frame (uvc_video_decode_start
/// completes the old buffer on FID change with bytesused>0); or (b) the EOF
/// bit is set and the frame holds data — the EOF chunk's payload is appended
/// FIRST, it belongs to the current frame (uvc_video_decode_end). Keepalive
/// chunks (valid header, zero payload) carry FID too and CAN complete a
/// frame via the toggle rule — the pre-2026-09-18 code early-returned
/// Continue for empty chunks before the toggle check and ignored EOF
/// entirely, so a dongle that goes quiet right after a frame's last payload
/// (MS2109 behavior on silicon) never completed it.
pub fn reassemble(r: &mut Reasm, chunk: &[u8], buf: &mut [u8]) -> AsmEvent {
    let (data, fid, eof) = match payload_data(chunk) {
        Ok(v) => v,
        Err(()) => return AsmEvent::Resync,
    };
    let t = header_times(chunk);
    if t.pts.is_some() || t.scr.is_some() {
        r.times = t;
    }
    let fid = fid;
    if r.expect & 0x80 != 0 && fid != (r.expect & 1) {
        // FID toggled.
        if r.fill > 0 {
            return AsmEvent::FrameComplete(r.fill);
        }
        // Nothing accumulated (fresh/reset assembler) — adopt the new FID
        // and let the chunk start the frame below.
        r.expect = 0x80 | fid;
    }
    if r.expect & 0x80 == 0 {
        // First chunk ever: adopt its FID so a later toggle is detected
        // even across keepalive-only chunks.
        r.expect = 0x80 | fid;
    }
    if !data.is_empty() {
        if r.fill + data.len() > buf.len() {
            r.fill = 0;
            r.expect = 0x80 | fid;
            return AsmEvent::Resync;
        }
        buf[r.fill..r.fill + data.len()].copy_from_slice(data);
        r.fill += data.len();
    }
    if eof && r.fill > 0 {
        return AsmEvent::FrameCompleteEof(r.fill);
    }
    AsmEvent::Continue
}

/// Chunk classification for the chunk-level DIAG counters (2026-09-18):
/// (header_ok, has_payload, eof) — distinguishes "device sends keepalives
/// only" (empty climbing, payload flat) from "device sends data we
/// mishandle".
pub fn classify_chunk(chunk: &[u8]) -> (bool, bool, bool) {
    match payload_data(chunk) {
        Ok((data, _fid, eof)) => (true, !data.is_empty(), eof),
        Err(()) => (false, false, false),
    }
}

/// Benign transfer-event completion codes (xHCI §6.4.2.1, table 6-92 —
/// codes verified against Linux xhci.h 2026-09-18): 1 = Success, 13 = Short
/// Packet (normal on isoc — the payload header says how much arrived),
/// 23 = Missed Service (routine under poll jitter: the µframe's data is
/// lost, but the TD is simply re-armed like Linux xhci-ring.c's
/// COMP_MISSED_SERVICE_ERROR path — NO ring reset). Everything else is a
/// dropped TD (isoc) / recovery-worthy error (bulk); notably 12 = Endpoint
/// Not Enabled is spec-fatal (the EP is not running — rearming into it
/// just spins… except on this DWC3, see DWC3_ISOC_CC12_QUIRK). 14/15 (ring
/// underrun/overrun) are informational but still lose the transfer, so they
/// are NOT benign either.
pub fn cc_benign(cc: u8) -> bool {
    cc == 1 || cc == 13 || cc == 23
}

/// DWC3/RK3588 quirk (2026-09-18, silicon-verified on the Orange Pi 5B with
/// the MS2109 dongle): this xHC delivers the MS2109's isochronous payloads
/// on completions with cc=12 carrying VALID data — whitelisting 12 is
/// literally the difference between streaming and zero frame completions.
/// Spec-pure `cc_benign` must NOT learn this (12 = Endpoint Not Enabled is
/// fatal per xHCI table 6-92); the acceptance lives in `cc_acceptable_hw`
/// below. This is the same non-conformant silicon that reports the
/// data-buffer pointer instead of the ring TRB address in event params
/// (see the F8 fallback in pump()). A spec-conformant xHC only emits 12
/// for a disabled endpoint, which never completes TDs anyway, so treating
/// it as benign is safe there too — a disabled EP simply never produces
/// events.
pub const DWC3_ISOC_CC12_QUIRK: bool = true;

/// Completion codes the streaming path actually accepts as PAYLOAD-carrying
/// on this hardware: the spec-benign set plus the DWC3 cc=12 quirk. Other
/// codes are DROPPED TDs — on isoc that means rearm-only, never ring
/// recovery (2026-09-18 isoc error model, Linux xhci-ring.c); only the
/// bulk path still treats them as recovery-worthy.
pub fn cc_acceptable_hw(cc: u8) -> bool {
    cc_benign(cc) || (DWC3_ISOC_CC12_QUIRK && cc == 12)
}

/// Frame-ID cursor step (pure, 2026-09-18): per xHCI §4.11.2.5.1, all TDs
/// transferring within the same 1-ms frame share the Frame ID — with the
/// 125 µs ESIT used here that's groups of 8 TDs per frame value. Returns
/// (frame_id_for_this_td, next_frame, next_slot); frame wraps mod 2048.
pub fn frame_cursor_next(frame: u16, slot: u8) -> (u16, u16, u8) {
    let fid = frame;
    let mut next_slot = slot + 1;
    let mut next_frame = frame;
    if next_slot >= 8 {
        next_slot = 0;
        next_frame = next_frame.wrapping_add(1) & 0x7FF;
    }
    (fid, next_frame, next_slot)
}

/// True when the frame cursor is more than half the 11-bit range BEHIND the
/// current frame — i.e. scheduled in the past, outside the §4.11.2.5
/// [current+IST+1, current+895] window, where TDs are never executed.
/// (The F3 stale-fid resync revived in frame units, 2026-09-18.)
pub fn frame_cursor_stale(next_frame: u16, current_frame: u16) -> bool {
    next_frame.wrapping_sub(current_frame) & 0x7FF > 0x3FF
}

/// How far ahead of the controller's current frame the isoc cursor may sit.
///
/// Sized to the fleet (2026-10-22): the TD fleet is 160 deep at 8 TDs per
/// frame value — 20 frames of legitimately scheduled-ahead work — plus a
/// 4-frame margin for pump-gap cursor lag. The original 8 was sized for the
/// 16-TD fleet (two frames of work); kept there, arming TD #48+ would trip
/// the lead guard and resync the cursor back onto frames the fleet already
/// occupies. Still two orders of magnitude below the 395-frame error-storm
/// runaway this guard exists to catch (below).
pub const FRAME_CURSOR_MAX_LEAD: u16 = 24;

/// Resync verdict for the isoc frame cursor (pure, host-testable;
/// 2026-10-23). Signed modular distance d = (next − cur) mod 2048, mapped to
/// [−1024, 1023]:
///   d < 2  — past or imminent: a TD at the current frame has already missed
///            its early µframe slots (instant cc=23 spiral, the 2026-10-22
///            clamp), and a TD in the past NEVER executes — the DWC3 parks
///            the transfer ring at it (head-of-line block) until the 2048 ms
///            frame counter wraps. Board evidence (round-3 stall forensics):
///            `uvc stall: ... head=empty ... nframe=159 mf=1116` /
///            `nframe=42 mf=36` — HC not producing, consumer caught up, ring
///            parked — plus the discovery that `mfindex()` masked MFINDEX to
///            11 bits, so `cur` was frames mod 256 while `next_frame` is
///            frames mod 2048 (fixed in `usb_xhci.rs` the same day).
///   d > 24 — too far ahead: the 2026-09-22 error-storm runaway (395 frames
///            into the future). `FRAME_CURSOR_MAX_LEAD` = fleet span (20) +
///            4.
///   else   — in window → None.
/// Both resyncs target cur + 2 (margin covers IST, xHCI §4.11.2.5).
pub fn frame_cursor_resync(cur: u64, next: u64) -> Option<u64> {
    let d = next.wrapping_sub(cur) & 0x7FF; // 0..=2047; > 1023 = next behind cur
    if d < 2 || d > u64::from(FRAME_CURSOR_MAX_LEAD) {
        Some(cur.wrapping_add(2) & 0x7FF)
    } else {
        None
    }
}

/// True when a [`frame_cursor_resync`] would move the cursor BACKWARD
/// (pure, 2026-11-02 stall forensics): the cursor sits more than
/// `FRAME_CURSOR_MAX_LEAD` frames ahead but not in the past half of the
/// 11-bit range. A backward re-anchor while TDs are still outstanding
/// queues new TDs with frame ids EARLIER than TDs already ahead of them on
/// the ring — non-monotonic frame ids, the shape that would park the DWC3
/// ring on a past-frame TD. Linux only re-anchors an isoc endpoint to
/// MFINDEX when its ring is empty (`xhci_queue_isoc_tx_prepare`); this
/// counter tells us whether ours ever does it with a full ring.
pub fn frame_cursor_resync_backward(cur: u64, next: u64) -> bool {
    let d = next.wrapping_sub(cur) & 0x7FF;
    d > u64::from(FRAME_CURSOR_MAX_LEAD) && d <= 0x3FF
}

/// True when the frame cursor is outside the usable scheduling window
/// (2026-10-23: single source of truth is [`frame_cursor_resync`] — this is
/// its verdict as a bool; note the semantics TIGHTENED that day: d ∈ {0, 1}
/// (current/imminent frame) now counts as out-of-window, where the original
/// 2026-09-22 version only caught behind/too-far-ahead).
///
/// History (2026-09-22 silicon), the runaway this catches: `rearm_td`
/// advanced the cursor once per 8 TDs regardless of elapsed time, and the
/// old check only looked for "behind". An errored TD completes IMMEDIATELY
/// rather than waiting for its microframe, so an error storm spins
/// complete -> rearm -> advance far faster than real time. The board ran
/// 142658 events with the cursor at frame 600 against MFINDEX 1642
/// (current frame 205) — 395 frames, roughly 400 ms, into the FUTURE. TDs
/// scheduled that far out do not execute now, so the device's data has
/// nowhere to land and comes back as transaction errors, which complete
/// instantly and push the cursor further still.
pub fn frame_cursor_out_of_window(next_frame: u16, current_frame: u16) -> bool {
    frame_cursor_resync(u64::from(current_frame), u64::from(next_frame)).is_some()
}

// ── Format conversion (pure where possible) ─────────────────────────────────

/// YUY2 (packed 4:2:2, byte order Y0 U Y1 V) → packed RGB888, BT.601
/// limited range. Fixed-point per BT.601: R = (298C + 409V + 128) >> 8 etc.
pub fn yuy2_to_rgb888(src: &[u8], dst: &mut [u8], w: usize, h: usize) -> bool {
    // Tolerant of short frames (isoc drops): convert the rows that arrived
    // and zero-fill the missing tail instead of rejecting the frame.
    if src.len() < w * 2 || dst.len() < w * h * 3 || w == 0 || h == 0 {
        return false;
    }
    for row in 0..h {
        let d = &mut dst[row * w * 3..];
        if (row + 1) * w * 2 > src.len() {
            for b in d.iter_mut() {
                *b = 0;
            }
            continue;
        }
        let s = &src[row * w * 2..];
        for x in 0..w {
            let y = s[x * 2] as i32;
            let u = s[((x & !1) * 2) + 1] as i32 - 128;
            let v = s[((x & !1) * 2) + 3] as i32 - 128;
            let c = y - 16;
            let r = (298 * c + 409 * v + 128) >> 8;
            let g = (298 * c - 100 * u - 208 * v + 128) >> 8;
            let b = (298 * c + 516 * u + 128) >> 8;
            d[x * 3] = r.clamp(0, 255) as u8;
            d[x * 3 + 1] = g.clamp(0, 255) as u8;
            d[x * 3 + 2] = b.clamp(0, 255) as u8;
        }
    }
    true
}

/// NV12 → RGB888 software fallback (BT.601 limited), used when the RGA2 CSC
/// path is unavailable (feature off / non-RK3588 / RGA declines). `stride`
/// is the luma row stride (≥ w).
pub fn nv12_to_rgb888(src: &[u8], dst: &mut [u8], w: usize, h: usize, stride: usize) -> bool {
    if src.len() < stride * h + stride * (h / 2) || dst.len() < w * h * 3 {
        return false;
    }
    let uv_base = stride * h;
    for row in 0..h {
        let yrow = &src[row * stride..];
        let uvrow = &src[uv_base + (row / 2) * stride..];
        let d = &mut dst[row * w * 3..];
        for x in 0..w {
            let y = yrow[x] as i32;
            let u = uvrow[x & !1] as i32 - 128;
            let v = uvrow[(x & !1) + 1] as i32 - 128;
            let c = y - 16;
            let r = (298 * c + 409 * v + 128) >> 8;
            let g = (298 * c - 100 * u - 208 * v + 128) >> 8;
            let b = (298 * c + 516 * u + 128) >> 8;
            d[x * 3] = r.clamp(0, 255) as u8;
            d[x * 3 + 1] = g.clamp(0, 255) as u8;
            d[x * 3 + 2] = b.clamp(0, 255) as u8;
        }
    }
    true
}

/// Pack an XRGB/ARGB u32 staging buffer (0xXXRRGGBB) into packed RGB888.
pub fn pack_xrgb_to_rgb888(src: &[u32], dst: &mut [u8], w: usize, h: usize) -> bool {
    let n = w * h;
    if src.len() < n || dst.len() < n * 3 {
        return false;
    }
    for i in 0..n {
        let v = src[i];
        dst[i * 3] = ((v >> 16) & 0xFF) as u8;
        dst[i * 3 + 1] = ((v >> 8) & 0xFF) as u8;
        dst[i * 3 + 2] = (v & 0xFF) as u8;
    }
    true
}

/// MJPEG SOI/EOI frame scan: return the [start, end) span of the first
/// complete JPEG frame in `buf` (FF D8 … FF D9), skipping any leading
/// garbage. Used to re-sync when a dongle's FID toggling is unreliable.
pub fn find_jpeg_span(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0usize;
    while i + 1 < buf.len() {
        if buf[i] == 0xFF && buf[i + 1] == 0xD8 {
            // scan for EOI
            let mut j = i + 2;
            while j + 1 < buf.len() {
                if buf[j] == 0xFF && buf[j + 1] == 0xD9 {
                    return Some((i, j + 2));
                }
                j += 1;
            }
            return None; // SOI without EOI yet
        }
        i += 1;
    }
    None
}

/// How long a USB camera may go unread before its stream is parked
/// (`hw::park_idle`).  Longer than the HDMI input's 2 s: a restart is a
/// whole PROBE / alternate-setting negotiation over the control pipe.
pub const IDLE_PARK_MS: u64 = 5000;
/// A restart that the device refused is not tried again before this.
pub const UNPARK_RETRY_MS: u64 = 2000;

/// Park rule (2026-12-18): a streaming camera nobody has read for
/// `max_idle_ms` stops streaming.  Never one already parked, never one a
/// reader (detection, a GUI, a script loop) touched inside the window.
pub fn park_due(parked: bool, now_ms: u64, last_read_ms: u64, max_idle_ms: u64) -> bool {
    !parked && now_ms.saturating_sub(last_read_ms) >= max_idle_ms
}

/// Whether a read of a parked camera may try the restart now.
pub fn unpark_due(now_ms: u64, last_try_ms: u64) -> bool {
    last_try_ms == 0 || now_ms.saturating_sub(last_try_ms) >= UNPARK_RETRY_MS
}

// ── Hardware side (kernel only) ─────────────────────────────────────────────

#[cfg(target_os = "none")]
pub mod hw {
    use super::*;

    /// Maximum staging sizes.  1920x1088 until 2026-12-07; now the 4K UHD
    /// ceiling `camera.rs` already had (CAM_MAX_WIDTH x CAM_MAX_HEIGHT).
    /// The static buffers below stay 1080p-sized: the 5B's low heap starts
    /// at the end of the image and is what the resident models and their NPU
    /// staging live in, so 37 MiB more BSS in every image was the wrong
    /// price.  The 4K pair (17 + 33.2 MiB) is taken from the heap the first
    /// time a mode above 1080p is selected (`ensure_capacity`) and kept.
    /// The automatic pick still stops at 1080p (`AUTO_MAX_H`); 4K runs on
    /// `camera usb 3840x2160`, or by itself on a camera with nothing
    /// smaller.  BOARD-UNVERIFIED.  8K does not fit this design: 133 MiB of
    /// staging, a 100 MiB RGB buffer, and `kernel::jpeg` stops at 16 MP.
    const MAX_W: usize = 3840;
    const MAX_H: usize = 2160;
    /// Largest picture the automatic pick takes when the camera offers one
    /// (a 4K MJPEG decode is four times the 1080p one on the poll loop).
    const AUTO_MAX_W: u16 = 1920;
    const AUTO_MAX_H: u16 = 1080;
    /// Static (1080p-class) staging: 1920x1088.
    const BASE_W: usize = 1920;
    const BASE_H: usize = 1088;
    /// Wire-frame staging: YUY2 1080p = 4.15 MB; round to 5 MiB.
    const STREAM_BYTES: usize = 5 * 1024 * 1024;
    /// Wire-frame staging above 1080p: YUY2 4K = 16.6 MB; round to 17 MiB.
    const BIG_STREAM_BYTES: usize = 17 * 1024 * 1024;

    /// The automatic stream: up to 1080p, else whatever the camera has up to
    /// the staging ceiling (a 4K-only camera used to be "no supported
    /// format/frame").
    fn pick_auto(info: &UvcInfo, max_bps: u64) -> Option<(usize, usize, u16, u16, u32)> {
        pick_stream(info, AUTO_MAX_W, AUTO_MAX_H, max_bps)
            .or_else(|| pick_stream(info, MAX_W as u16, MAX_H as u16, max_bps))
    }
    /// u32 staging for RGA XRGB output / software JPEG ARGB output.
    const STAGING_U32: usize = BASE_W * BASE_H;
    /// Isochronous TD fleet depth (2026-10-22): raised 16 → 160 to match
    /// Linux's in-flight isoc pipeline — `UVC_URBS`(5) ×
    /// `UVC_MAX_PACKETS`(32) = 160 µframes = 20 ms of margin, resubmitted
    /// immediately from the URB completion handler (torvalds/linux
    /// `uvcvideo.h` / `uvc_video.c` `uvc_video_complete`; high-latency hosts
    /// patch those constants even higher — Jetson forum builds run 76×64).
    /// This kernel is cooperative and poll-driven, so its service latency is
    /// strictly WORSE than interrupt-driven Linux and needs at least the
    /// same margin: a 1080p MJPEG decode blocks the poll loop for ~1 s and
    /// any long kernel init step or foreground console command exhausts the
    /// old 16 TDs (16 µframes = 2 ms) instantly — the board's cc=15 (Ring
    /// Overrun) storms during boot were exactly that.
    const ISOC_TDS: usize = 160;
    const ISOC_TD_BYTES: usize = 3072;
    /// Bulk TDs: 16 KiB chunks.
    const BULK_TDS: usize = 8;
    const BULK_TD_BYTES: usize = 16 * 1024;

    #[repr(C, align(64))]
    #[derive(Copy, Clone)]
    struct BulkTdBuf {
        b: [u8; BULK_TD_BYTES],
    }
    /// Isoc TDs live in their own right-sized array (2026-10-22): 160 ×
    /// 3 KiB ≈ 480 KiB. Sharing the bulk-sized 16 KiB entries at the new
    /// fleet depth would have cost 2.5 MiB of BSS for buffers an isoc TD can
    /// never exceed (3072 B = 3×1024 high-bandwidth MPS).
    ///
    /// 2026-12-07 (SuperSpeed isoc, BOARD-UNVERIFIED): the TDs are now cut
    /// from one pool with a per-stream stride (`super::isoc_fleet`), because
    /// a SuperSpeed service interval carries up to 48 KiB and a fixed
    /// 160 × 48 KiB array would cost 7.7 MiB. At the High Speed TD length
    /// the layout is the old one: 160 TDs, 3072 bytes apart.
    #[repr(C, align(64))]
    struct IsocPool {
        b: [u8; ISOC_POOL_BYTES],
    }
    /// Largest isoc TD: one SuperSpeed service interval, 1024 × 16 × 3.
    const ISOC_TD_MAX: usize = 48 * 1024;
    /// 4 MiB: 160 TDs up to 25.6 KiB each, 85 TDs (10 ms) at 48 KiB.
    const ISOC_POOL_BYTES: usize = 4 * 1024 * 1024;
    /// Stride and TD count of the ACTIVE isoc stream; written at claim and
    /// by set_mode before any TD is armed.
    static mut ISOC_STRIDE: usize = ISOC_TD_BYTES;
    static mut ISOC_FLEET: usize = ISOC_TDS;

    /// Lay the isoc pool out for `td_len` (see `super::isoc_fleet`).
    unsafe fn isoc_layout(td_len: usize) {
        let (stride, n) = super::isoc_fleet(td_len, ISOC_POOL_BYTES, ISOC_TDS);
        *core::ptr::addr_of_mut!(ISOC_STRIDE) = stride;
        *core::ptr::addr_of_mut!(ISOC_FLEET) = n;
    }

    /// Isoch TRB burst fields for the active alt (SuperSpeed isoc only).
    fn isoc_td_ctrl(alt: &AltDesc, speed: u8, td_len: u16) -> u32 {
        if alt.is_bulk || !super::speed_is_ss(speed) {
            0
        } else {
            super::isoch_ss_burst_bits(td_len, alt.ctx_mps, alt.burst)
        }
    }

    /// Isoc TD length for an alt: one whole service interval.
    fn isoc_td_len(alt: &AltDesc, speed: u8) -> usize {
        ISOC_TD_MAX.min(super::alt_service_bytes(alt, speed) as usize)
    }

    /// Two cameras (2026-12-08): camera 0 is the one on an xHCI controller
    /// (USB-C / blue port), camera 1 the one on a `UvcHost` controller (the
    /// EHCI high-speed path of the black ports).  One of each can stream at
    /// the same time; each has its own state (`UVC` / `UVC_H`), wire-frame
    /// buffer, second assembly buffer and counters.  Shared, because every
    /// use is one synchronous call from the single reader: the XRGB staging
    /// buffer, the hardware JPEG decoder, and the 4K buffer pair (one
    /// camera above 1080p at a time - `BIG_OWNER`).  Two cameras on the
    /// SAME kind of controller are still one too many: the second is
    /// refused with a console line.  BOARD-UNVERIFIED.
    pub const CAMS: usize = 2;
    static mut STREAM_BUF: [[u8; STREAM_BYTES]; CAMS] = [[0; STREAM_BYTES]; CAMS];
    static mut STAGING: [u32; STAGING_U32] = [0; STAGING_U32];
    /// The 4K pair, null until a mode above 1080p is first selected.
    static mut BIG_STREAM: *mut u8 = core::ptr::null_mut();
    static mut BIG_STAGING: *mut u32 = core::ptr::null_mut();
    /// Which camera streams into `BIG_STREAM`.
    static mut BIG_OWNER: usize = 0;

    /// Wire-frame buffer of camera `k`.
    unsafe fn stream_buf(k: usize) -> &'static mut [u8] {
        let big = *core::ptr::addr_of!(BIG_STREAM);
        if big.is_null() || *core::ptr::addr_of!(BIG_OWNER) != k {
            &mut (*core::ptr::addr_of_mut!(STREAM_BUF))[k]
        } else {
            core::slice::from_raw_parts_mut(big, BIG_STREAM_BYTES)
        }
    }

    unsafe fn cam_ref(k: usize) -> Option<&'static UvcState> {
        if k == 0 {
            (*core::ptr::addr_of!(UVC)).as_ref()
        } else {
            (*core::ptr::addr_of!(UVC_H)).as_ref()
        }
    }
    unsafe fn cam_mut(k: usize) -> Option<&'static mut UvcState> {
        if k == 0 {
            (*core::ptr::addr_of_mut!(UVC)).as_mut()
        } else {
            (*core::ptr::addr_of_mut!(UVC_H)).as_mut()
        }
    }
    /// Camera index of a state (0 = xHCI, 1 = `UvcHost`).
    fn idx(st: &UvcState) -> usize {
        usize::from(st.ctrl >= super::HOST_CTRL)
    }

    /// XRGB staging of the active stream (RGA output / JPEG decode target).
    unsafe fn staging() -> &'static mut [u32] {
        let big = *core::ptr::addr_of!(BIG_STAGING);
        if big.is_null() {
            &mut *core::ptr::addr_of_mut!(STAGING)
        } else {
            core::slice::from_raw_parts_mut(big, MAX_W * MAX_H)
        }
    }

    /// Make room for a `w` x `h` stream.  Call with NO frame in flight: the
    /// switch to the 4K pair abandons whatever the static pair holds.  The
    /// heap is the low one (< 4 GiB), which the RGA path needs.  False = no
    /// memory; the caller keeps or refuses the mode.
    unsafe fn ensure_capacity(k: usize, w: usize, h: usize) -> bool {
        if w > MAX_W || h > MAX_H {
            return false;
        }
        if w * h <= STAGING_U32 {
            return true;
        }
        if !(*core::ptr::addr_of!(BIG_STREAM)).is_null() {
            // One camera above 1080p at a time: the pair moves to `k` only
            // when the other camera is absent or at 1080p or below.
            let owner = *core::ptr::addr_of!(BIG_OWNER);
            if owner != k
                && cam_ref(owner).is_some_and(|o| (o.w as usize) * (o.h as usize) > STAGING_U32)
            {
                return false;
            }
            if owner != k {
                // The old owner falls back to its own 1080p buffer: what it
                // was assembling in the big one is gone.
                if let Some(o) = cam_mut(owner) {
                    o.frame_ready = false;
                    o.frame_len = 0;
                    o.reasm.reset();
                }
                next_clear(owner, 0);
            }
            *core::ptr::addr_of_mut!(BIG_OWNER) = k;
            return true;
        }
        let (Ok(ls), Ok(lg)) = (
            core::alloc::Layout::from_size_align(BIG_STREAM_BYTES, 4096),
            core::alloc::Layout::from_size_align(MAX_W * MAX_H * 4, 4096),
        ) else {
            return false;
        };
        let a = alloc::alloc::alloc_zeroed(ls);
        if a.is_null() {
            return false;
        }
        let b = alloc::alloc::alloc_zeroed(lg);
        if b.is_null() {
            alloc::alloc::dealloc(a, ls);
            return false;
        }
        *core::ptr::addr_of_mut!(BIG_STAGING) = b as *mut u32;
        *core::ptr::addr_of_mut!(BIG_STREAM) = a;
        *core::ptr::addr_of_mut!(BIG_OWNER) = k;
        true
    }
    static mut ISOC_POOL: IsocPool = IsocPool {
        b: [0; ISOC_POOL_BYTES],
    };
    static mut BULK_TD_BUFS: [BulkTdBuf; BULK_TDS] = [BulkTdBuf {
        b: [0; BULK_TD_BYTES],
    }; BULK_TDS];
    static mut PROBE_BUF: [u8; 34] = [0; 34];

    /// FID-boundary chunk stash (2026-09-18, F1): the chunk that toggles FID
    /// COMPLETES the old frame and STARTS the new one. Linux
    /// (uvc_video_decode_isoc) re-feeds that boundary packet onto the NEW
    /// buffer after completing the old. We cannot write it into STREAM_BUF
    /// at FrameComplete time — the just-completed frame still lives there
    /// until read_frame_rgb() runs — so pump() parks the chunk here and
    /// read_frame_rgb() feeds it into the reset assembler. (The earlier
    /// re-feed wrote over the live frame's head and read_frame_rgb's reset
    /// discarded the result anyway.) Sized for one isoc TD; a bulk boundary
    /// chunk larger than this sheds its head → Resync, acceptable on the
    /// non-deployed bulk path.
    static mut STASH: [u8; ISOC_TD_MAX] = [0; ISOC_TD_MAX];
    static mut STASH_LEN: usize = 0;

    /// Second assembly buffer of the `UvcHost` (EHCI) path (2026-12-07,
    /// board: 1080p MJPEG at 6-8 fps on a detailed scene although decode +
    /// draw took 17 ms). A finished frame waits in the stream buffer until
    /// the reader takes it, and every chunk that arrived meanwhile was
    /// dropped - with frames that fill most of the frame period that is the
    /// head of the NEXT frame, which was then lost too (`camera hwjpeg`
    /// showed it as `last_refusal=1`, a frame with no SOI). Chunks that
    /// arrive while a frame waits are assembled here instead and moved over
    /// when the reader frees the stream buffer.
    const NEXT_BYTES: usize = 3 * 1024 * 1024;
    static mut NEXT_BUF: [[u8; NEXT_BYTES]; CAMS] = [[0; NEXT_BYTES]; CAMS];
    static mut NEXT_REASM: [super::Reasm; CAMS] = [super::Reasm::new(), super::Reasm::new()];
    /// Length of a COMPLETE frame in `NEXT_BUF` (0 = none: it is still
    /// being assembled, `NEXT_REASM.fill` bytes so far).
    static mut NEXT_DONE: [usize; CAMS] = [0; CAMS];

    unsafe fn next_clear(k: usize, expect: u8) {
        *core::ptr::addr_of_mut!(NEXT_REASM[k]) = super::Reasm {
            expect,
            fill: 0,
            ..super::Reasm::new()
        };
        *core::ptr::addr_of_mut!(NEXT_DONE[k]) = 0;
    }

    /// The reader freed the stream buffer: move what the second buffer
    /// holds into it. A complete frame becomes the waiting frame; a partial
    /// one becomes the frame being assembled.
    unsafe fn next_promote(st: &mut UvcState) {
        let k = idx(st);
        let nr = *core::ptr::addr_of!(NEXT_REASM[k]);
        let done = *core::ptr::addr_of!(NEXT_DONE[k]);
        let n = if done > 0 { done } else { nr.fill };
        if n > stream_buf(k).len() {
            next_clear(k, 0);
            return;
        }
        if n > 0 {
            let src = &(&*core::ptr::addr_of!(NEXT_BUF[k]))[..n];
            stream_buf(k)[..n].copy_from_slice(src);
        }
        if done > 0 {
            st.frame_len = done;
            st.frame_ready = true;
            st.frame_ready_ticks = crate::drivers::timer::Timer::new().ticks();
            st.blocked_since_frame = 0;
            st.reasm = super::Reasm {
                expect: nr.expect,
                fill: 0,
                times: nr.times,
            };
        } else {
            st.reasm = nr;
        }
        next_clear(k, nr.expect);
    }

    pub struct UvcState {
        pub ctrl: usize,
        /// Channel on the controller (2026-09-18 two-device refactor): the
        /// dongle may share a controller with a HID keyboard. Every EP0
        /// control transfer and the stream-endpoint config use this channel's
        /// per-channel xHCI statics.
        pub ch: usize,
        pub slot: u8,
        pub port: u8,
        pub speed: u8,
        pub dci: u8,
        pub is_bulk: bool,
        pub fmt: UvcFmt,
        pub fmt_index: u8,
        pub frame_index: u8,
        pub w: u16,
        pub h: u16,
        pub interval_100ns: u32,
        pub ep_interval: u8,
        /// Isoch Frame-ID cursor in 1-ms FRAMES (MFINDEX[13:3] domain, 11-bit)
        /// + slot within the current frame (0..7 — groups of 8 TDs per frame
        /// value, §4.11.2.5.1). 2026-09-18: replaced first the raw-MFINDEX
        /// µframe cursor (wrong units — phase-dependent zero completions),
        /// then SIA chaining (broke ESIT pacing on DWC3: 72k events/s, 98%
        /// cc=4 on silicon). Every TD now carries a frame-id.
        pub next_frame: u16,
        pub frame_slot: u8,
        /// Negotiated TD length (2026-09-18, F5): isoc = the alt setting's
        /// effective max packet (≤ ISOC_TD_BYTES), bulk = BULK_TD_BYTES. Set
        /// once at claim; rearm_td/recovery must reuse it — the 2026-09-18
        /// code hardcoded 3072 there, over-arming TDs past the negotiated
        /// mps on alt settings < 3×1024.
        pub td_len: u16,
        /// Burst fields OR'd into every Isoch TRB's control word
        /// (`isoch_ss_burst_bits`); 0 below SuperSpeed.
        pub td_ctrl: u32,
        /// dwMaxPayloadTransferSize echoed by the device in the PROBE
        /// response (offset 22, LE32 — UVC 1.1 Table 4-47; offset 18 is
        /// dwMaxVideoFrameSize). Diagnostics: if the dongle's per-payload
        /// ceiling disagrees with td_len, isoc accounting is off.
        pub probe_max_payload: u32,
        /// Index into info.alts of the ACTIVE alt setting (2026-09-18):
        /// set at claim and by set_mode. Consumers must NOT re-derive the
        /// alt by dci-matching — every VS alt shares the same ep_addr, so
        /// dci-matching always returns alts[0], reporting the wrong alt's
        /// mps_raw (the dw1=0x3200028 anomaly seen during 2026-09 bring-up).
        pub alt_idx: u8,
        pub reasm: Reasm,
        pub frame_len: usize,
        pub frame_ready: bool,
        /// Tick stamp of when `frame_ready` was set, for the stale-hold
        /// release (see `FRAME_HOLD_STALE_MS`).
        pub frame_ready_ticks: u64,
        /// Chunks discarded since the held frame completed — drives the
        /// timer-independent half of the release rule.
        pub blocked_since_frame: u32,
        pub frames: u64,
        pub drops: u64,
        /// Video-ring producer cursor (owned here, passed by ref).
        pub enq: usize,
        pub cycle: bool,
        pub vid: u16,
        pub pid: u16,
        /// Full parsed config view (formats/frames/alts + HID mailbox iface),
        /// kept for `camera modes`, `camera usb WxH` re-negotiation and
        /// `camera xdump` (2026-09-18, ~400 bytes).
        pub info: UvcInfo,
    }

    static mut UVC: Option<UvcState> = None;
    /// Camera 1: the one on a `UvcHost` (EHCI) controller.
    static mut UVC_H: Option<UvcState> = None;
    /// Camera the un-indexed API (`state`, `read_frame_rgb`, `set_mode`,
    /// `camera` verbs, Python) talks to: 0 / 1, or `SEL_AUTO` = the only
    /// one present (camera 0 when both are).  RAM-only.
    /// A script's choice lasts until the interpreter reset (2026-12-24).
    const SEL_AUTO: usize = 0xFF;
    static SEL: crate::kernel::script_marks::Choice =
        crate::kernel::script_marks::Choice::new(SEL_AUTO);

    /// Is camera `k` claimed?
    pub fn present(k: usize) -> bool {
        k < CAMS && unsafe { cam_ref(k).is_some() }
    }
    /// The camera the un-indexed API uses right now.
    pub fn current() -> Option<usize> {
        let s = SEL.get();
        if s < CAMS && present(s) {
            return Some(s);
        }
        (0..CAMS).find(|&k| present(k))
    }
    /// [`select`] for a script: undone by `forget_script_selection`.
    pub fn select_by_script(k: Option<usize>) -> bool {
        let ok = k.is_none_or(|k| k < CAMS);
        if ok {
            SEL.set_by_script(k.unwrap_or(SEL_AUTO));
        }
        ok
    }

    /// Interpreter reset: a later script must not read another camera than
    /// the operator chose because an earlier one pinned it.
    pub fn forget_script_selection() {
        SEL.forget_script();
    }

    /// The operator took over the USB camera a script chose: the reset must
    /// not switch the reads to another one.
    pub fn keep_selection() {
        SEL.keep();
    }

    /// `Some(k)` pins the un-indexed API to camera `k`; `None` = automatic.
    pub fn select(k: Option<usize>) -> bool {
        // The operator's word replaces whatever a script had chosen.
        let ok = k.is_none_or(|k| k < CAMS);
        if ok {
            SEL.set(k.unwrap_or(SEL_AUTO));
        }
        ok
    }
    pub fn state_of(k: usize) -> Option<&'static UvcState> {
        if k < CAMS {
            unsafe { cam_ref(k) }
        } else {
            None
        }
    }
    /// The xHCI camera only (controller-side ownership checks).
    pub fn xhci_state() -> Option<&'static UvcState> {
        state_of(0)
    }

    /// Deferred TD rearms (2026-09-18): while usb_xhci enumerates or runs
    /// control transfers for the OTHER device on this controller, our
    /// streaming completions are routed here (see usb_xhci
    /// `defer_foreign_transfer`) instead of being dropped — a dropped
    /// completion would never rearm its TD and the fleet would drain.
    /// Bit i = TD i needs rearming; PENDING_RESTART = a deferred completion
    /// carried an error cc → full ring recovery on the next pump.
    /// 2026-10-22: widened u32 → 3×u64 — the 160-deep isoc fleet no longer
    /// fits a single u32 bitmask.
    static mut PENDING_REARM: [u64; 3] = [0; 3];
    static mut PENDING_RESTART: bool = false;

    /// Recovery-storm rate-limiter state (2026-09-18): RECOVERY_DROUGHT
    /// counts consecutive recoveries with zero data events between them;
    /// RECOVERY_STOPPED latches at 3 (see pump's recovery block).
    static mut RECOVERY_DROUGHT: u32 = 0;
    static mut RECOVERY_LAST_DATA: u64 = 0;
    static mut RECOVERY_STOPPED: bool = false;

    /// Isoc liveness-watchdog state (2026-10-22, board-proven on the Orange
    /// Pi 5B + `MacroSilicon` MS2109): the stream completed exactly ONE
    /// frame per boot, then the isochronous endpoint went PERMANENTLY silent
    /// — `our_events` frozen, `frames_completed` stuck at 1, every
    /// subsequent read serving the stale held frame, while diag showed cc=15
    /// (Ring Overrun) storms and 1000+ `fatal_events` of dropped TDs around
    /// the collapse. The 2026-09-18 isoc error model is rearm-only: it
    /// answers ERRORED completions, but a dead endpoint produces NO
    /// completions at all, so nothing ever rearmed. These track the
    /// last-seen `our_events` counter and its tick stamp; `pump()` runs the
    /// same recovery block as the bulk `pending_restart` path when the
    /// counter has not advanced for `LIVENESS_STALL_MS`. Deliberately NOT a
    /// per-TD trigger — per-TD recovery for isoc was the 8.1M-recoveries
    /// storm of 2026-09-18; this fires only on TOTAL silence, which per-TD
    /// rearm cannot fix.
    static mut LAST_OUR_EVENTS: u64 = 0;
    static mut LAST_PROGRESS_TICKS: u64 = 0;

    /// Stall-forensics delta anchors (2026-10-22): the watchdog recovery line
    /// prints DIAG/xhci counters as DELTAS since the previous recovery; these
    /// hold the previous snapshot. Anchored at claim so the first recovery
    /// reports a session-local delta, not a since-boot accumulation.
    static mut LAST_REC_OUR_EVENTS: u64 = 0;
    static mut LAST_REC_DATA_EVENTS: u64 = 0;
    static mut LAST_REC_NOISE_EVENTS: u64 = 0;
    /// Watchdog recovery prints issued so far THIS BOOT (rate limiting,
    /// 2026-10-22): first 3 recoveries print, then every 32nd. Deliberately
    /// NOT reset on replug — the spam being limited is per-console, not
    /// per-session.
    static mut WATCHDOG_PRINTS: u64 = 0;

    /// Fleet-accounting forensics (2026-11-02, board: `gui widgets` printed
    /// `uvc stall: ... head=empty ... nframe=254 mf=1023 cc=0x80A000 ...
    /// dnoise=+0 rec=ok` right as the GUI loop started). The existing line
    /// cannot tell three candidate mechanisms apart, so these are appended:
    /// - `INFLIGHT`: TDs armed minus TDs whose completion matched a TD
    ///   (pump, inject or defer path). ~fleet size at a stall = the HC
    ///   stopped with work queued; ~0 = the fleet LEAKED — TDs consumed by
    ///   the HC without a matching event (xHCI §4.10.3.2: one Missed
    ///   Service event may cover several TDs, and Ring Overrun/Missed
    ///   Service events may carry a NULL TRB pointer — Linux handles both
    ///   with `ep->skip`; this driver rearms only the TD an event names).
    /// - `UNMATCHED`: our events whose param mapped to no TD.
    /// - `BACK_RESYNCS` / `FWD_RESYNCS`: frame-cursor re-anchors that moved
    ///   the cursor backward (non-monotonic ring, see
    ///   `frame_cursor_resync_backward`) or forward (pump gap).
    /// - `MAX_GAP_TICKS`: longest pump-to-pump interval — a foreground GUI
    ///   loop that polls USB slowly starves a 20 ms fleet.
    ///
    /// All but `INFLIGHT` are reset at each watchdog recovery so the line
    /// reports the window that led to THIS stall; `INFLIGHT` is reset
    /// wherever the whole fleet is re-armed (claim, mode switch, recovery).
    static mut INFLIGHT: u32 = 0;
    static mut UNMATCHED: u64 = 0;
    static mut BACK_RESYNCS: u64 = 0;
    static mut FWD_RESYNCS: u64 = 0;
    static mut LAST_PUMP_TICKS: u64 = 0;
    static mut MAX_GAP_TICKS: u64 = 0;

    /// A completion matched one of our TDs: it is no longer in flight.
    unsafe fn note_td_completed() {
        let p = &mut *core::ptr::addr_of_mut!(INFLIGHT);
        *p = p.saturating_sub(1);
    }

    /// Reset the per-window forensics (claim + each watchdog recovery).
    unsafe fn reset_stall_forensics() {
        *core::ptr::addr_of_mut!(UNMATCHED) = 0;
        *core::ptr::addr_of_mut!(BACK_RESYNCS) = 0;
        *core::ptr::addr_of_mut!(FWD_RESYNCS) = 0;
        *core::ptr::addr_of_mut!(MAX_GAP_TICKS) = 0;
        *core::ptr::addr_of_mut!(LAST_PUMP_TICKS) = 0;
    }

    /// Streaming diagnostics (2026-09-18): bring-up on silicon costs one
    /// flash cycle per datapoint, so the pump/defer/recovery paths tally
    /// events, completion codes (bitmask, bit cc), payload/error splits,
    /// stash activity and rearms here; `camera diag` dumps the snapshot.
    /// Counters are NOT cleared on disconnect — a postmortem after unplug
    /// is exactly what they're for.
    #[derive(Copy, Clone)]
    pub struct UvcDiag {
        /// Events that passed our slot+dci filter (in pump or via
        /// inject_event) — the HC-side video-completion count.
        pub our_events: u64,
        /// Same-slot events with a foreign dci (the MS2109's HID iface
        /// shares our slot) seen by pump — should be ~0 since the 2026-09-18
        /// poll_ctrl routing fix; a growing value = routing regression.
        pub foreign_dci_events: u64,
        /// Bitmask of completion codes observed (bit cc set).
        pub cc_seen: u32,
        /// Events that carried payload bytes (n > 0).
        pub data_events: u64,
        pub fatal_events: u64,
        pub recoveries: u64,
        /// 1 when the recovery-storm rate limiter fired (2026-09-18):
        /// three consecutive recoveries with zero data events between them
        /// = storm, not recovery — recovery is then disabled for the
        /// session (belt-and-braces; the isoc error model removed every
        /// steady-state recovery trigger, this guards future regressions).
        pub recovery_stopped: u64,
        /// Recoveries triggered by the isoc liveness watchdog (2026-10-22)
        /// rather than by a bulk `PENDING_RESTART` — the split tells a dead
        /// endpoint (watchdog) apart from erroring completions (bulk path).
        pub watchdog_restarts: u64,
        pub frames_completed: u64,
        pub stash_feeds: u64,
        pub rearms: u64,
        pub resyncs: u64,
        /// Chunk-level breakdown (2026-09-18): valid header + zero payload
        /// (keepalives), chunks carrying payload, chunks with EOF set, and
        /// FID-toggle completions — distinguishes "device sends keepalives
        /// only" from "data we mishandle".
        pub empty_chunks: u64,
        pub payload_chunks: u64,
        pub eof_chunks: u64,
        pub fid_toggles: u64,
        /// Chunks discarded because a completed frame was still waiting for
        /// a reader, and frames released by the stale-hold rule. Together
        /// they distinguish "the stream died" from "nothing is consuming
        /// frames" — indistinguishable in the pre-2026-09-22 counters.
        pub chunks_blocked: u64,
        pub frames_expired: u64,
        /// MJPEG decode rejections, the last error as a small code
        /// (1=InvalidHeader 2=UnsupportedFormat 3=TruncatedData
        /// 4=HuffmanOverflow 5=OutputTooSmall) and the byte length of the
        /// frame that failed. A completed frame that will not decode is
        /// consumed and discarded, so without these it is invisible.
        /// Completions that carried NO data (full residual). On isoc this
        /// is the device declining its service opportunity — i.e. it has
        /// nothing to send. Counted explicitly because inferring it by
        /// subtraction (our_events - data - fatal) silently folds in the
        /// frame_ready drops and makes "the device is quiet" impossible to
        /// distinguish from "we are discarding its data".
        pub idle_events: u64,
        pub jpeg_decode_fails: u64,
        pub jpeg_last_err: u64,
        pub jpeg_last_len: u64,
    }

    const DIAG_ZERO: UvcDiag = UvcDiag {
        our_events: 0,
        foreign_dci_events: 0,
        cc_seen: 0,
        data_events: 0,
        fatal_events: 0,
        recoveries: 0,
        recovery_stopped: 0,
        watchdog_restarts: 0,
        frames_completed: 0,
        stash_feeds: 0,
        rearms: 0,
        resyncs: 0,
        empty_chunks: 0,
        payload_chunks: 0,
        eof_chunks: 0,
        fid_toggles: 0,
        chunks_blocked: 0,
        frames_expired: 0,
        idle_events: 0,
        jpeg_decode_fails: 0,
        jpeg_last_err: 0,
        jpeg_last_len: 0,
    };
    static mut DIAG: [UvcDiag; CAMS] = [DIAG_ZERO; CAMS];

    /// Controls each camera declared at claim time (2026-12-11).
    static mut CONTROLS: [super::VcControls; CAMS] = [super::VcControls {
        camera: None,
        processing: None,
        clock_hz: None,
    }; CAMS];

    unsafe fn note_controls(k: usize, cfg: &[u8], uart: &mut crate::drivers::uart::Uart) {
        let c = super::parse_vc_controls(cfg);
        *core::ptr::addr_of_mut!(CONTROLS[k]) = c;
        print_controls(&c, uart);
    }

    /// One line per control block, names only (`camera diag` and claim).
    pub fn print_controls(c: &super::VcControls, uart: &mut crate::drivers::uart::Uart) {
        for (label, bits, names) in [
            (
                "  uvc: camera controls:",
                c.camera,
                &super::CT_CONTROL_NAMES[..],
            ),
            (
                "  uvc: image controls:",
                c.processing,
                &super::PU_CONTROL_NAMES[..],
            ),
        ] {
            uart.write(label.as_bytes());
            match bits {
                None => uart.write(b" (none declared)"),
                Some(0) => uart.write(b" none"),
                Some(b) => {
                    for (i, n) in names.iter().enumerate() {
                        if b & (1 << i) != 0 {
                            uart.write(b" ");
                            uart.write(n.as_bytes());
                        }
                    }
                }
            }
            uart.write_line("");
        }
        let orient = c.camera.unwrap_or(0) & ((1 << 11) | (1 << 12) | (1 << 13) | (1 << 14)) != 0;
        uart.write_line(if orient {
            "  uvc: orientation: the camera has roll and/or pan-tilt controls"
        } else {
            "  uvc: orientation: none - the camera cannot report or change which way is up"
        });
    }

    /// (controls, newest header times) of camera `k`, for `camera diag`.
    pub fn camera_info_of(k: usize) -> Option<(super::VcControls, super::HeaderTimes)> {
        if k >= CAMS {
            return None;
        }
        unsafe {
            let c = *core::ptr::addr_of!(CONTROLS[k]);
            let t = cam_ref(k).map(|st| st.reasm.times).unwrap_or_default();
            Some((c, t))
        }
    }

    /// Tally one of OUR transfer events' completion code (shared by
    /// process_event and defer_event).
    unsafe fn diag_event(cc: u8) {
        let d = &mut *core::ptr::addr_of_mut!(DIAG[0]);
        d.our_events += 1;
        d.cc_seen |= 1u32 << (cc as u32).min(31);
    }

    pub fn diag_snapshot() -> UvcDiag {
        diag_snapshot_of(current().unwrap_or(0))
    }
    pub fn diag_snapshot_of(k: usize) -> UvcDiag {
        unsafe { *core::ptr::addr_of!(DIAG[k.min(CAMS - 1)]) }
    }

    pub fn state() -> Option<&'static UvcState> {
        state_of(current()?)
    }

    pub fn is_streaming() -> bool {
        current().is_some()
    }

    // ── Parking an unread camera (2026-12-18) ───────────────────────────
    // Owner: "clear bandwidth once it is not needed" / "park the unread usb
    // camera too".  A camera streams from the moment it is claimed, reader
    // or not, and every completion (up to 8000 a second on a high-speed
    // isochronous pipe) is handled on the core that runs the decode.  A
    // camera nobody has read for `IDLE_PARK_MS` is parked: its claim, slot
    // and descriptors stay, the host stops servicing the endpoint; the next
    // read restarts the stream in the mode it had and returns "no frame
    // yet" like any read between two frames.  BOARD-UNVERIFIED.
    static PARKED: [core::sync::atomic::AtomicBool; CAMS] = [
        core::sync::atomic::AtomicBool::new(false),
        core::sync::atomic::AtomicBool::new(false),
    ];
    static LAST_READ_MS: [core::sync::atomic::AtomicU64; CAMS] = [
        core::sync::atomic::AtomicU64::new(0),
        core::sync::atomic::AtomicU64::new(0),
    ];
    static UNPARK_TRY_MS: [core::sync::atomic::AtomicU64; CAMS] = [
        core::sync::atomic::AtomicU64::new(0),
        core::sync::atomic::AtomicU64::new(0),
    ];
    static PARKS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

    fn park_clear(k: usize) {
        use core::sync::atomic::Ordering;
        PARKED[k].store(false, Ordering::Release);
        UNPARK_TRY_MS[k].store(0, Ordering::Relaxed);
        // A fresh claim / mode gets the whole idle window before a park.
        LAST_READ_MS[k].store(crate::kernel::wallclock::monotonic_ms(), Ordering::Relaxed);
    }

    /// (camera `k` is parked, parks this boot).
    pub fn parked_of(k: usize) -> (bool, u32) {
        use core::sync::atomic::Ordering;
        (
            k < CAMS && PARKED[k].load(Ordering::Acquire),
            PARKS.load(Ordering::Relaxed),
        )
    }

    /// A reader touched camera `k`: stamp it, and restart it when parked.
    unsafe fn note_read(k: usize) {
        use core::sync::atomic::Ordering;
        let now = crate::kernel::wallclock::monotonic_ms();
        LAST_READ_MS[k].store(now, Ordering::Relaxed);
        if !PARKED[k].load(Ordering::Acquire) {
            return;
        }
        if !super::unpark_due(now, UNPARK_TRY_MS[k].load(Ordering::Relaxed)) {
            return;
        }
        UNPARK_TRY_MS[k].store(now.max(1), Ordering::Relaxed);
        let ok = if k == 0 { unpark_xhci() } else { unpark_host() };
        if ok {
            PARKED[k].store(false, Ordering::Release);
            UNPARK_TRY_MS[k].store(0, Ordering::Relaxed);
            // Wait for the first frame of the restarted stream (bounded):
            // `camera::read_frame` keeps the previous picture when a read
            // finds no new frame, and after a park that picture is old.
            let t = crate::drivers::timer::Timer::new();
            for _ in 0..UNPARK_FIRST_FRAME_MS {
                crate::drivers::usb_xhci::poll();
                if cam_ref(k).is_none_or(|st| st.frame_ready) {
                    break;
                }
                t.delay_ms(1);
            }
        }
    }

    /// Longest wait for the first frame after a restart (a 5 fps mode needs
    /// 200 ms a frame, and the first one may start mid-frame).
    const UNPARK_FIRST_FRAME_MS: u32 = 600;

    /// Park every camera unread for `max_idle_ms`.  Returns how many this
    /// call parked.  Console / inference-start context only (it runs
    /// control transfers), never from inside a USB poll.
    pub fn park_idle(max_idle_ms: u64) -> u32 {
        use core::sync::atomic::Ordering;
        let now = crate::kernel::wallclock::monotonic_ms();
        let mut n = 0;
        for k in 0..CAMS {
            if !present(k)
                || !super::park_due(
                    PARKED[k].load(Ordering::Acquire),
                    now,
                    LAST_READ_MS[k].load(Ordering::Relaxed),
                    max_idle_ms,
                )
            {
                continue;
            }
            let ok = unsafe {
                if k == 0 {
                    park_xhci()
                } else {
                    park_host()
                }
            };
            if ok {
                PARKED[k].store(true, Ordering::Release);
                PARKS.fetch_add(1, Ordering::Relaxed);
                n += 1;
            }
        }
        n
    }

    /// Forget the frame being assembled and the one held: both are from
    /// before the park.
    unsafe fn park_drop_frames(k: usize, st: &mut UvcState) {
        st.frame_ready = false;
        st.reasm.reset();
        next_clear(k, 0);
        if k == 0 {
            *core::ptr::addr_of_mut!(STASH_LEN) = 0;
            *core::ptr::addr_of_mut!(PENDING_REARM) = [0; 3];
            *core::ptr::addr_of_mut!(PENDING_RESTART) = false;
        }
    }

    /// xHCI camera: the stop half of `apply_mode` - quiesce the ring through
    /// the controller, then SET_INTERFACE(0) so the device stops sending.
    /// A device that refuses alt 0 is parked all the same: with no TD armed
    /// the host runs no transaction and handles no completion.
    unsafe fn park_xhci() -> bool {
        let Some(st) = UVC.as_mut() else {
            return false;
        };
        if st.ctrl >= super::HOST_CTRL {
            return false;
        }
        let Some(xhci) =
            (*core::ptr::addr_of_mut!(crate::drivers::usb_xhci::ACTIVE_XHCI))[st.ctrl].as_mut()
        else {
            return false;
        };
        let mut uart = crate::drivers::uart::Uart::new();
        let ring_base = crate::drivers::usb_xhci::video_ring_phys_pub(st.ctrl);
        if xhci.recover_ep(st.slot, st.dci, ring_base, true, &mut uart)
            != crate::drivers::usb_xhci::RecoverResult::Ok
        {
            // The ring is in an unknown state: leave the stream to the
            // pump's own recovery instead of parking on top of it.
            return false;
        }
        let _ = xhci.control_in(
            st.slot,
            0x01,
            0x0B,
            0,
            st.info.vs_iface as u16,
            core::ptr::null_mut(),
            0,
            st.ch,
            &mut uart,
        );
        *core::ptr::addr_of_mut!(INFLIGHT) = 0;
        park_drop_frames(0, st);
        true
    }

    /// xHCI camera: the whole `apply_mode` for the mode the camera had
    /// (the path `camera usb <mode>` takes).  A refusal leaves it parked;
    /// the next read tries again after `UNPARK_RETRY_MS`.
    unsafe fn unpark_xhci() -> bool {
        let Some(st) = UVC.as_mut() else {
            return false;
        };
        if st.ctrl >= super::HOST_CTRL {
            return false;
        }
        let Some(xhci) =
            (*core::ptr::addr_of_mut!(crate::drivers::usb_xhci::ACTIVE_XHCI))[st.ctrl].as_mut()
        else {
            return false;
        };
        let max_bps = st
            .info
            .alts
            .iter()
            .take(st.info.n_alts)
            .map(|a| alt_bps(a, st.speed) as u64)
            .max()
            .unwrap_or(0);
        let mode = st
            .info
            .formats
            .iter()
            .take(st.info.n_formats)
            .enumerate()
            .find_map(|(fi, f)| {
                if f.fmt_index != st.fmt_index {
                    return None;
                }
                f.frames
                    .iter()
                    .take(f.n_frames)
                    .position(|d| {
                        d.w == st.w && d.h == st.h && d.interval_100ns == st.interval_100ns
                    })
                    .map(|fr| (fi, fr))
            });
        let Some((fi, fr)) = mode else {
            return false;
        };
        let mut uart = crate::drivers::uart::Uart::new();
        if apply_mode(xhci, st, fi, fr, max_bps, &mut uart) != SetModeResult::Ok {
            return false;
        }
        // A fresh silence window for the re-armed fleet (as after a
        // recovery), and a session that may recover again.
        *core::ptr::addr_of_mut!(LAST_OUR_EVENTS) = (*core::ptr::addr_of!(DIAG[0])).our_events;
        *core::ptr::addr_of_mut!(LAST_PROGRESS_TICKS) = crate::drivers::timer::Timer::new().ticks();
        true
    }

    /// EHCI camera: its controller takes the endpoint out of the periodic
    /// schedule; the device keeps its alternate setting.
    unsafe fn park_host() -> bool {
        if !crate::drivers::usb_ehci::hw::park() {
            return false;
        }
        if let Some(st) = UVC_H.as_mut() {
            park_drop_frames(1, st);
        }
        true
    }

    unsafe fn unpark_host() -> bool {
        if let Some(st) = UVC_H.as_mut() {
            park_drop_frames(1, st);
        }
        crate::drivers::usb_ehci::hw::unpark()
    }

    /// Tear down UVC state only when the unplugged port is OURS (2026-09-18):
    /// a dongle on another controller/port keeps streaming when a HID
    /// device on the same controller is unplugged.
    pub fn on_disconnect(ci: usize, port: u8) {
        unsafe {
            if let Some(s) = UVC.as_ref() {
                if s.ctrl == ci && s.port == port {
                    UVC = None;
                    park_clear(0);
                    PENDING_REARM = [0; 3];
                    PENDING_RESTART = false;
                    // 2026-10-22 replug fix: clear the recovery-storm latch
                    // too — a storm-latched session (RECOVERY_STOPPED)
                    // carried over into the re-claimed stream, leaving it
                    // without watchdog/bulk recovery after replug.
                    RECOVERY_DROUGHT = 0;
                    RECOVERY_LAST_DATA = 0;
                    RECOVERY_STOPPED = false;
                }
            }
        }
    }

    /// Fleet size for the active stream type (isoc and bulk live in separate
    /// arrays since the 2026-10-22 fleet deepening).
    fn td_fleet_len(is_bulk: bool) -> usize {
        if is_bulk {
            BULK_TDS
        } else {
            unsafe { *core::ptr::addr_of!(ISOC_FLEET) }
        }
    }

    /// Base address of TD buffer `i` for the active stream type.
    unsafe fn td_buf_ptr(is_bulk: bool, i: usize) -> usize {
        if is_bulk {
            BULK_TD_BUFS[i].b.as_ptr() as usize
        } else {
            core::ptr::addr_of!(ISOC_POOL) as usize + i * *core::ptr::addr_of!(ISOC_STRIDE)
        }
    }

    /// Map a transfer event's pointer back to a TD index in the ACTIVE
    /// fleet's array (2026-09-18 F8 + 2026-10-22 split arrays): this DWC3
    /// reports the DATA BUFFER pointer in event params (the direct match);
    /// fall back to the spec-compliant §4.11.3.1 interpretation via a
    /// `VIDEO_RING` walk so a conformant controller doesn't silently drain
    /// the fleet.
    unsafe fn td_index_of(ci: usize, is_bulk: bool, param: u64) -> Option<usize> {
        (0..td_fleet_len(is_bulk)).find(|&i| {
            td_buf_ptr(is_bulk, i) as u64 == param
                || crate::drivers::usb_xhci::video_ring_trb_lookup(ci, param)
                    == Some(td_buf_ptr(is_bulk, i) as u64)
        })
    }

    /// Route one transfer event that arrived while usb_xhci was blocked in a
    /// control/command wait for the OTHER device (2026-09-18). Matching
    /// completions park a deferred rearm; errors park a deferred recovery.
    pub unsafe fn defer_event(ci: usize, slot: u8, dci: u8, status: u32, param: u64) {
        if let Some(s) = UVC.as_ref() {
            if s.ctrl == ci && s.slot == slot && s.dci == dci {
                if PARKED[0].load(core::sync::atomic::Ordering::Acquire) {
                    return; // parked: nothing to re-arm (see `inject_event`)
                }
                let cc = crate::drivers::usb_xhci::event_cc_pub(status);
                diag_event(cc);
                // DWC3_ISOC_CC12_QUIRK (2026-09-18): cc=12 arrives with
                // valid isoc payloads on this silicon — see the const.
                // Isoc error model (2026-09-18): transfer errors are dropped
                // TDs (rearm below), never ring recovery; only bulk errors
                // park PENDING_RESTART.
                if !cc_acceptable_hw(cc) {
                    (*core::ptr::addr_of_mut!(DIAG[0])).fatal_events += 1;
                    if s.is_bulk {
                        PENDING_RESTART = true;
                        return;
                    }
                }
                if let Some(i) = td_index_of(ci, s.is_bulk, param) {
                    note_td_completed();
                    PENDING_REARM[i / 64] |= 1u64 << (i % 64);
                } else {
                    *core::ptr::addr_of_mut!(UNMATCHED) += 1;
                }
            }
        }
    }

    /// Offer an already-enumerated, configured device to the UVC driver.
    /// Called from usb_xhci enumeration BEFORE the HID claim (2026-09-18:
    /// no longer "when no HID interface exists" — combo dongles like the
    /// MS2109 carry both on one slot, and their firmware only streams after
    /// the HID side's report-descriptor read, which runs after we return
    /// `Claimed`). On success the
    /// streaming endpoint is configured and the first TDs are armed; the
    /// caller records SLOT/PORT[ci][ch]. `ch` (2026-09-18) is the device
    /// channel on the controller — the dongle may share the controller with
    /// a HID keyboard. Returns a tri-state (2026-10-22): `Failed` (vs
    /// `NotUvc`) tells the enumerator to retry the whole enumeration on the
    /// hotplug cooldown instead of settling the device HID-only forever.
    pub unsafe fn try_claim(
        xhci: &mut crate::drivers::usb_xhci::Xhci,
        ci: usize,
        ch: usize,
        slot: u8,
        port: u8,
        speed: u8,
        cfg: &[u8],
        uart: &mut crate::drivers::uart::Uart,
    ) -> ClaimResult {
        // VID/PID were logged by the caller; re-read them from the config's
        // associated device is not possible here, so parse from the first
        // bytes the caller logged — instead we accept 0 and rely on the
        // caller's log line. (UVC doesn't branch on VID/PID.)
        let info = match parse_uvc_info(cfg, 0, 0) {
            Some(i) => i,
            None => return ClaimResult::NotUvc,
        };
        note_controls(0, cfg, uart);
        // One xHCI camera (2026-12-08, 5B board): a second camera used to
        // overwrite the first one's state while the first controller kept
        // streaming into it.  The xHCI path holds ONE state (`UVC`); a
        // camera on ANOTHER xHCI port is left alone and said so.  The same
        // port re-claiming (re-enumeration) is unchanged, and a camera on
        // an EHCI port has its own state (`UVC_H`).
        if UVC.as_ref().is_some_and(|s| s.ctrl != ci || s.port != port) {
            uart.write_line(
                "  uvc: this controller already serves a camera - this one is not used (unplug the other, or use a black port)",
            );
            return ClaimResult::NotUvc;
        }
        uart.write_line("  uvc: VideoStreaming interface found — negotiating");

        // Bandwidth ceiling = largest alt-setting capacity at this speed.
        let max_bps = info
            .alts
            .iter()
            .take(info.n_alts)
            .map(|a| alt_bps(a, speed) as u64)
            .max()
            .unwrap_or(0);
        // Decode-rate-aware preference: software MJPEG decode on this class
        // of CPU manages a usable monitor rate at ≤720p; a 1080p MJPEG frame
        // decodes at well under 1 fps. USB2 devices therefore try
        // 720p first and only reach for 1080p when nothing smaller is
        // offered. Uncompressed modes are unaffected (bandwidth pick already
        // governs them — and they are converted, not decoded).
        // 2026-09-18: operator decision (source/dongle are 1080p-class) —
        // take the largest feasible frame up to 1080p even on USB2; decode
        // rate, not the wire, is the limit, and full-res wins for capture.
        let prefer_hd = true;
        let (fi, fr, w, h, interval) = match pick_auto(&info, max_bps) {
            Some(v) if prefer_hd => v,
            first_try => match first_try {
                Some(v) if info.formats[v.0].fmt != UvcFmt::Mjpeg => v,
                _ => match pick_stream(&info, 1280, 720, max_bps) {
                    Some(v720) => v720,
                    None => match first_try {
                        Some(v) => v,
                        None => {
                            uart.write_line("  uvc: no supported format/frame");
                            return ClaimResult::Failed;
                        }
                    },
                },
            },
        };
        if !ensure_capacity(0, w as usize, h as usize) {
            uart.write_line("  uvc: no memory for a stream above 1080p");
            return ClaimResult::Failed;
        }
        let fmt = info.formats[fi];
        let fmt_index = fmt.fmt_index;
        let frame_index = fr as u8 + 1; // VS frame descriptors are 1-based

        let plen: u16 = if info.uvc15 { 34 } else { 26 };
        // PROBE: read current → write desired → read back verify. All EP0
        // transfers carry `ch` (per-channel control pipe, 2026-09-18).
        if xhci
            .control_in(
                slot,
                0xA1,
                0x81,
                0x0200,
                info.vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                uart,
            )
            .is_none()
        {
            uart.write_line("  uvc: PROBE GET_CUR failed");
            return ClaimResult::Failed;
        }
        pack_probe(&mut PROBE_BUF, fmt_index, frame_index, interval);
        if xhci
            .control_in(
                slot,
                0x21,
                0x01,
                0x0200,
                info.vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                uart,
            )
            .is_none()
        {
            uart.write_line("  uvc: PROBE SET_CUR failed");
            return ClaimResult::Failed;
        }
        if xhci
            .control_in(
                slot,
                0xA1,
                0x81,
                0x0200,
                info.vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                uart,
            )
            .is_none()
            || !probe_accepts(&PROBE_BUF, fmt_index, frame_index, interval)
        {
            uart.write_line("  uvc: probe values not accepted");
            return ClaimResult::Failed;
        }
        // 2026-09-18: log what the device actually ECHOED — the 1280x960@8fps
        // negotiation (vs the older build's 30 fps) needed visibility into
        // whether the dongle accepted or rewrote the interval.
        uart.write(b"  uvc: probe ok interval=");
        uart.write_dec(interval);
        uart.write(b" fmt=");
        uart.write_dec(fmt_index as u32);
        uart.write(b" frame=");
        uart.write_dec(frame_index as u32);
        uart.write_line("");
        // 2026-09-18: dwMaxPayloadTransferSize from the verified probe
        // response (offset 22, LE32 — UVC 1.1 Table 4-47; offset 18 is
        // dwMaxVideoFrameSize). The device's per-payload ceiling: if it
        // disagrees with td_len (3072-class here), isoc accounting is off.
        let max_payload = le32(&PROBE_BUF, 22);
        uart.write(b"  uvc: probe max_payload=");
        uart.write_dec(max_payload);
        uart.write_line("");
        // COMMIT. VS_COMMIT_CONTROL only exists on UVC 1.1+ devices; 1.0-era
        // silicon (e.g. the MacroSilicon MS2109, observed STALLing this very
        // request 2026-09 on a 5B) latches the format at the PROBE SET_CUR
        // instead. Skip it entirely there; elsewhere a refused COMMIT is
        // non-fatal too — the probe state is what the hardware streams from.
        if info.uvc11 {
            if xhci
                .control_in(
                    slot,
                    0x21,
                    0x01,
                    0x0300,
                    info.vs_iface as u16,
                    PROBE_BUF.as_mut_ptr(),
                    plen,
                    ch,
                    uart,
                )
                .is_none()
            {
                uart.write_line("  uvc: COMMIT refused — continuing on probe state");
            }
        } else {
            uart.write_line("  uvc: UVC 1.0 device — no COMMIT (probe state only)");
        }

        // Alt setting with sufficient bandwidth AND a per-µframe ceiling at
        // least as large as the payload size the device just committed to.
        let req = required_bps(fmt.fmt, w, h, interval);
        let ai = match select_alt(&info, speed, req, max_payload.min(u16::MAX as u32) as u16) {
            Some(i) => i,
            None => {
                uart.write_line("  uvc: no alt setting");
                return ClaimResult::Failed;
            }
        };
        let alt = info.alts[ai];
        if xhci
            .control_in(
                slot,
                0x01,
                0x0B,
                alt.alt as u16,
                info.vs_iface as u16,
                core::ptr::null_mut(),
                0,
                ch,
                uart,
            )
            .is_none()
        {
            uart.write_line("  uvc: SET_INTERFACE failed");
            return ClaimResult::Failed;
        }

        uart.write(b"  uvc: stream ep mps=");
        uart.write_dec(alt.ctx_mps as u32);
        uart.write(b" interval=");
        uart.write_dec(alt.interval as u32);
        uart.write(b" mult=");
        uart.write_dec(alt.mult as u32);
        uart.write(b" burst=");
        uart.write_dec(alt.burst as u32);
        uart.write(b" speed=");
        uart.write_dec(speed as u32);
        uart.write(if alt.is_bulk { b" bulk" } else { b" isoc" });
        uart.write(b" alt=");
        uart.write_dec(alt.alt as u32);
        uart.write_line("");
        if !xhci.configure_stream_ep(
            slot,
            port,
            speed,
            alt.ep_addr,
            alt.ctx_mps,
            alt.mps_raw,
            alt.interval,
            alt.is_bulk,
            alt.burst,
            alt.mult,
            ch,
            uart,
        ) {
            uart.write_line("  uvc: stream endpoint config failed");
            return ClaimResult::Failed;
        }

        let dci = crate::drivers::usb_xhci::ep_dci_pub(alt.ep_addr);
        // Negotiated TD length (F5): the ONLY place td_len is derived.
        let td_len = if alt.is_bulk {
            BULK_TD_BYTES
        } else {
            isoc_td_len(&alt, speed)
        } as u16;
        if !alt.is_bulk {
            isoc_layout(td_len as usize);
        }
        let mut st = UvcState {
            ctrl: ci,
            ch,
            slot,
            port,
            speed,
            dci,
            is_bulk: alt.is_bulk,
            fmt: fmt.fmt,
            fmt_index,
            frame_index,
            w,
            h,
            interval_100ns: interval,
            ep_interval: alt.interval,
            // Cold frame cursor: first TDs land 2 ms ahead of the current
            // frame (margin covers IST); rearm_td groups 8 per frame.
            next_frame: ((xhci.mfindex() >> 3).wrapping_add(2)) & 0x7FF,
            frame_slot: 0,
            td_len,
            td_ctrl: isoc_td_ctrl(&alt, speed, td_len),
            probe_max_payload: max_payload,
            alt_idx: ai as u8,
            reasm: Reasm::new(),
            frame_len: 0,
            frame_ready: false,
            frame_ready_ticks: 0,
            blocked_since_frame: 0,
            frames: 0,
            drops: 0,
            enq: 0,
            cycle: true,
            vid: info.vid,
            pid: info.pid,
            info: info.clone(),
        };
        // Arm the initial TD fleet — frame-id scheduled in 1-ms frame units
        // (rearm_td), 8 TDs sharing each frame value.
        let n_td = td_fleet_len(alt.is_bulk);
        *core::ptr::addr_of_mut!(INFLIGHT) = 0;
        reset_stall_forensics();
        for t in 0..n_td {
            rearm_td(xhci, &mut st, t);
        }
        next_clear(0, 0);
        UVC = Some(st);
        park_clear(0);
        // Watchdog baseline (2026-10-22): the silence window starts at
        // claim, not at boot — DIAG.our_events is cumulative across replugs
        // (counters deliberately survive disconnect for postmortems), so
        // LAST_OUR_EVENTS must re-anchor to it or a replugged dongle would
        // watchdog-fire 750 ms in, before its first TD can complete. The
        // forensics delta anchors re-anchor here for the same reason.
        *core::ptr::addr_of_mut!(LAST_OUR_EVENTS) = (*core::ptr::addr_of!(DIAG[0])).our_events;
        *core::ptr::addr_of_mut!(LAST_PROGRESS_TICKS) = crate::drivers::timer::Timer::new().ticks();
        *core::ptr::addr_of_mut!(LAST_REC_OUR_EVENTS) = (*core::ptr::addr_of!(DIAG[0])).our_events;
        *core::ptr::addr_of_mut!(LAST_REC_DATA_EVENTS) =
            (*core::ptr::addr_of!(DIAG[0])).data_events;
        *core::ptr::addr_of_mut!(LAST_REC_NOISE_EVENTS) =
            crate::drivers::usb_xhci::xhci_diag_snapshot().noise_events;
        // 2026-09-18: a claim-time mode that raw-fits but fails the 25%
        // headroom rule (the 1080p default pick does exactly this on USB2 —
        // 20.7 of 24.5 MB/s) will drop frames under poll jitter; say so on
        // the console so torn frames aren't a mystery. Need rounds up,
        // capacity down (same convention as the `camera usb` warning).
        if !frame_fits(fmt.fmt, w, h, interval, max_bps) {
            let req = required_bps(fmt.fmt, w, h, interval);
            uart.write("  uvc: note — tight bandwidth fit (need ~".as_bytes());
            uart.write_dec(req.div_ceil(1_000_000) as u32);
            uart.write(b" MB/s of ");
            uart.write_dec((max_bps / 1_000_000) as u32);
            uart.write_line(" MB/s), expect occasional frame drops");
        }
        let fmt_name: &[u8] = match fmt.fmt {
            UvcFmt::Mjpeg => b"MJPEG",
            UvcFmt::Nv12 => b"NV12",
            UvcFmt::Yuy2 => b"YUY2",
        };
        uart.write(b"  uvc: streaming ");
        uart.write(fmt_name);
        uart.write(b" ");
        uart.write_dec(w as u32);
        uart.write(b"x");
        uart.write_dec(h as u32);
        uart.write(b" alt=");
        uart.write_dec(alt.alt as u32);
        uart.write(if alt.is_bulk { b" bulk" } else { b" isoc" });
        uart.write_line("");
        ClaimResult::Claimed
    }

    /// Rearm one TD (queue its next transfer TRB). Shared by the claim-time
    /// fleet arm, the pump loop, and the deferred-rearm drain.
    ///
    /// 2026-09-18 scheduling model, third iteration: EVERY TD carries a
    /// frame-id in 1-ms FRAME units (the Isoch TRB field is compared against
    /// MFINDEX[13:3] — the original code fed raw µframe values, giving
    /// phase-dependent zero completions; the SIA chaining that replaced it
    /// made this DWC3 execute TDs back-to-back instead of ESIT-paced —
    /// silicon: 72k events/s, 98% cc=4 transaction errors, device can't
    /// answer at that rate). Per §4.11.2.5.1, TDs in the same 1-ms frame
    /// share the Frame ID — groups of 8 at our 125 µs ESIT. The stale
    /// resync (old F3, revived in frame units) catches pump gaps: more than
    /// half the 11-bit range behind the current frame = in the past.
    unsafe fn rearm_td(xhci: &mut crate::drivers::usb_xhci::Xhci, st: &mut UvcState, i: usize) {
        let buf_phys = td_buf_ptr(st.is_bulk, i) as u64;
        let td_len = st.td_len;
        (*core::ptr::addr_of_mut!(DIAG[0])).rearms += 1;
        *core::ptr::addr_of_mut!(INFLIGHT) += 1;
        let cur = (xhci.mfindex() >> 3) & 0x7FF;
        // 2026-10-23: single modular clamp — `frame_cursor_resync` covers
        // past (head-of-line parks the ring until the 2048 ms wrap),
        // current/imminent (cc=23 spiral, the 2026-10-22 clamp), and the
        // error-storm runaway (2026-09-22). All comparisons are in the SAME
        // 11-bit ms-frame domain now that mfindex() returns the full 14-bit
        // MFINDEX (the 0x7FF mask there made `cur` frames mod 256 — the
        // burst/silence cycle the stall forensics caught).
        if let Some(synced) = super::frame_cursor_resync(u64::from(cur), u64::from(st.next_frame)) {
            if super::frame_cursor_resync_backward(u64::from(cur), u64::from(st.next_frame)) {
                *core::ptr::addr_of_mut!(BACK_RESYNCS) += 1;
            } else {
                *core::ptr::addr_of_mut!(FWD_RESYNCS) += 1;
            }
            st.next_frame = u16::try_from(synced).unwrap_or(0);
            st.frame_slot = 0;
        }
        let (fid, nf, ns) = frame_cursor_next(st.next_frame, st.frame_slot);
        st.next_frame = nf;
        st.frame_slot = ns;
        xhci.queue_stream_trb(
            st.slot,
            st.dci,
            buf_phys,
            td_len,
            st.is_bulk,
            fid,
            false, // frame-id scheduling — never SIA (broke ESIT pacing)
            st.td_ctrl,
            &mut st.enq,
            &mut st.cycle,
        );
    }

    /// Per-event processing shared by pump() and inject_event()
    /// (2026-09-18 same-slot routing fix): cc classification + diag, TD
    /// lookup, payload feed, boundary stash, rearm. `pending_restart`
    /// accumulates fatal events; the CALLER decides when ring recovery runs
    /// (pump: after the drain; inject_event: parks it in PENDING_RESTART for
    /// the next pump — recovery inside the HID poll path would block it on
    /// command-completion waits).
    unsafe fn process_event(
        st: &mut UvcState,
        xhci: &mut crate::drivers::usb_xhci::Xhci,
        status: u32,
        param: u64,
        pending_restart: &mut bool,
    ) {
        let ci = st.ctrl;
        let cc = crate::drivers::usb_xhci::event_cc_pub(status);
        diag_event(cc);
        // Map the event's pointer back to a TD index in the active fleet's
        // array (2026-10-22: isoc/bulk arrays split — scan the right one).
        let td_idx = td_index_of(ci, st.is_bulk, param);
        // Isoc error model (2026-09-18, Linux xhci-ring.c
        // complete-and-resubmit): a transfer error on an isochronous
        // endpoint (cc=4 transaction error, cc=15 ring overrun, …) is a
        // DROPPED TD, never a ring failure — rearm only, NO recover_ep.
        // The old model turned one cc=4/15 per TD into a runaway recovery
        // storm (8.1M recoveries / 130M rearms in seconds at CPU speed).
        // Bulk keeps recovery (a halted bulk EP ignores doorbells until
        // Reset Endpoint). `fatal_events` counts DROPPED TDs on isoc, not
        // ring failures.
        let dropped = !cc_acceptable_hw(cc);
        if dropped {
            (*core::ptr::addr_of_mut!(DIAG[0])).fatal_events += 1;
            if st.is_bulk {
                *pending_restart = true;
                return;
            }
        }
        // cc=23 (Missed Service) is routine under poll jitter — the data
        // for that µframe is lost but the TD is re-armed like Linux
        // (xhci-ring.c COMP_MISSED_SERVICE_ERROR path), no ring reset.
        let i = match td_idx {
            Some(i) => i,
            None => {
                *core::ptr::addr_of_mut!(UNMATCHED) += 1;
                return;
            }
        };
        note_td_completed();
        let td_len = st.td_len as usize;
        let residual = (status & 0xFFFFFF) as usize;
        let n = td_len.saturating_sub(residual);
        // Stale-hold release (2026-09-22): a completed frame blocks the
        // pipeline until a reader takes it, which is correct — but only for
        // a bounded time. Past FRAME_HOLD_STALE_MS the held frame is no
        // longer live video, and keeping it costs every subsequent frame. So
        // drop it and resume capture. Safe to overwrite STREAM_BUF here:
        // pump and read_frame_rgb run sequentially under the same poll
        // guard, so no reader can be mid-copy.
        if st.frame_ready
            && super::frame_hold_should_release(
                st.frame_ready_ticks,
                crate::drivers::timer::Timer::new().ticks(),
                crate::drivers::timer::Timer::new().freq_hz(),
                st.blocked_since_frame,
            )
        {
            st.frame_ready = false;
            st.frame_len = 0;
            st.reasm.reset();
            *core::ptr::addr_of_mut!(STASH_LEN) = 0;
            (*core::ptr::addr_of_mut!(DIAG[0])).frames_expired += 1;
            // Nobody is reading: the newer frame replaces the expired one.
            next_promote(st);
        }
        // 2026-12-08 (5B board, build 62a28b08, MS2109 on the USB-C port):
        // 1080p MJPEG gave 21 frames in the first second and ~2 fps after,
        // `jpeg_last_err=1` (a frame with no header) on more than half of
        // the completed frames.  Same loss the EHCI path had on 2026-12-07:
        // while a finished frame waits for the reader every chunk was
        // dropped, i.e. the head of the NEXT frame, and the reader's
        // assembler reset then adopted a mid-frame chunk as a frame start.
        // Chunks that arrive while a frame waits are now assembled in the
        // second buffer (`NEXT_BUF`), exactly as `host_feed` does; only
        // when that holds a whole frame too is a chunk dropped.
        // BOARD-UNVERIFIED on this path.
        if st.frame_ready && !dropped && n > 0 && *core::ptr::addr_of!(NEXT_DONE[0]) == 0 {
            let buf_addr = td_buf_ptr(st.is_bulk, i);
            crate::arch::aarch64::flush_data_cache_range(buf_addr, buf_addr + td_len);
            let chunk = if st.is_bulk {
                &BULK_TD_BUFS[i].b[..n]
            } else {
                core::slice::from_raw_parts(buf_addr as *const u8, n)
            };
            let nb = &mut *core::ptr::addr_of_mut!(NEXT_BUF[0]);
            match super::reassemble(&mut *core::ptr::addr_of_mut!(NEXT_REASM[0]), chunk, nb) {
                AsmEvent::FrameComplete(len) | AsmEvent::FrameCompleteEof(len) => {
                    *core::ptr::addr_of_mut!(NEXT_DONE[0]) = len;
                    st.frames += 1;
                    (*core::ptr::addr_of_mut!(DIAG[0])).frames_completed += 1;
                }
                AsmEvent::Resync => (*core::ptr::addr_of_mut!(DIAG[0])).resyncs += 1,
                AsmEvent::Continue => {}
            }
            rearm_td(xhci, st, i);
            return;
        }
        if st.frame_ready {
            (*core::ptr::addr_of_mut!(DIAG[0])).chunks_blocked += 1;
            st.blocked_since_frame = st.blocked_since_frame.saturating_add(1);
        }
        // A dropped TD's DMA contents are unreliable — rearm without
        // feeding (Linux discards errored isoc frames the same way).
        if !dropped && n > 0 && !st.frame_ready {
            (*core::ptr::addr_of_mut!(DIAG[0])).data_events += 1;
            let buf_addr = td_buf_ptr(st.is_bulk, i);
            crate::arch::aarch64::flush_data_cache_range(buf_addr, buf_addr + td_len);
            let chunk = if st.is_bulk {
                &BULK_TD_BUFS[i].b[..n]
            } else {
                core::slice::from_raw_parts(buf_addr as *const u8, n)
            };
            // Chunk-level diag (2026-09-18): keepalives vs real payloads vs
            // EOF markers — distinguishes "device sends keepalives only"
            // from "data we mishandle".
            {
                let d = &mut *core::ptr::addr_of_mut!(DIAG[0]);
                let (hdr_ok, has_payload, eof) = super::classify_chunk(chunk);
                if hdr_ok && !has_payload {
                    d.empty_chunks += 1;
                }
                if has_payload {
                    d.payload_chunks += 1;
                }
                if eof {
                    d.eof_chunks += 1;
                }
            }
            match super::reassemble(&mut st.reasm, chunk, stream_buf(0)) {
                AsmEvent::FrameComplete(len) => {
                    (*core::ptr::addr_of_mut!(DIAG[0])).fid_toggles += 1;
                    st.frame_len = len;
                    st.frame_ready = true;
                    st.frame_ready_ticks = crate::drivers::timer::Timer::new().ticks();
                    st.blocked_since_frame = 0;
                    st.frames += 1;
                    (*core::ptr::addr_of_mut!(DIAG[0])).frames_completed += 1;
                    // The FID-toggled chunk STARTS the next frame — Linux
                    // (uvc_video_decode_isoc) re-feeds the boundary packet
                    // onto the NEW buffer after completing the old one.
                    // STREAM_BUF still holds the just-completed frame until
                    // read_frame_rgb() runs, so writing the chunk there now
                    // would corrupt that frame's head (and read_frame_rgb's
                    // reset discarded the old re-feed anyway — both halves
                    // of the bug fixed 2026-09-18, F1). Park the chunk in
                    // STASH; read_frame_rgb feeds it into the reset
                    // assembler.
                    // 2026-12-08: the boundary chunk goes straight into
                    // the second buffer (as on the EHCI path); the stash
                    // is no longer filled here.
                    *core::ptr::addr_of_mut!(STASH_LEN) = 0;
                    next_clear(0, st.reasm.expect ^ 1);
                    let nb = &mut *core::ptr::addr_of_mut!(NEXT_BUF[0]);
                    let _ =
                        super::reassemble(&mut *core::ptr::addr_of_mut!(NEXT_REASM[0]), chunk, nb);
                }
                AsmEvent::FrameCompleteEof(len) => {
                    // EOF completion: the chunk was CONSUMED (its payload
                    // belongs to the completed frame) — do NOT stash it.
                    st.frame_len = len;
                    st.frame_ready = true;
                    st.frame_ready_ticks = crate::drivers::timer::Timer::new().ticks();
                    st.blocked_since_frame = 0;
                    st.frames += 1;
                    (*core::ptr::addr_of_mut!(DIAG[0])).frames_completed += 1;
                    next_clear(0, st.reasm.expect);
                }
                AsmEvent::Resync => {
                    st.drops += 1;
                    (*core::ptr::addr_of_mut!(DIAG[0])).resyncs += 1;
                }
                AsmEvent::Continue => {}
            }
        } else if dropped || st.frame_ready {
            st.drops += 1;
        }
        if !dropped && n == 0 {
            (*core::ptr::addr_of_mut!(DIAG[0])).idle_events += 1;
        }
        // Rearm this TD.
        rearm_td(xhci, st, i);
    }

    /// Process one video-stream transfer event that poll_ctrl consumed off
    /// the shared event ring (2026-09-18 same-slot fix): the MS2109's HID
    /// interface and its UVC video endpoint share ONE xHCI slot, so the HID
    /// path's slot-filtered service_one returns video completions too —
    /// pre-fix they were silently dropped, one per poll tick, starving the
    /// stream to zero frames on silicon. Safe because poll_ctrl and pump
    /// run sequentially under the same XhciPollGuard (one ring walker at a
    /// time). Returns true when the event was claimed by us.
    pub unsafe fn inject_event(slot: u8, dci: u8, status: u32, param: u64) -> bool {
        let st = match UVC.as_mut() {
            Some(s) => s,
            None => return false,
        };
        if st.slot != slot || st.dci != dci || st.ctrl >= super::HOST_CTRL {
            return false;
        }
        if PARKED[0].load(core::sync::atomic::Ordering::Acquire) {
            // A late completion of a TD the park stopped: ours, and dropped
            // (re-arming it would restart a stream nobody reads).
            return true;
        }
        let ci = st.ctrl;
        let xhci =
            match (*core::ptr::addr_of_mut!(crate::drivers::usb_xhci::ACTIVE_XHCI))[ci].as_mut() {
                Some(x) => x,
                None => return false,
            };
        let mut pending_restart = false;
        process_event(st, xhci, status, param, &mut pending_restart);
        if pending_restart {
            // Park for the next pump — running ring recovery here would
            // block the HID poll path on command-completion waits.
            *core::ptr::addr_of_mut!(PENDING_RESTART) = true;
        }
        true
    }

    /// Drain completions and rearm TDs for the claimed camera. Called from
    /// usb_xhci::poll() under the XhciPollGuard.
    ///
    /// 2026-09-18: completions are filtered by OUR slot (the event ring is
    /// shared with a possible second device on this controller) and events
    /// for other slots are LEFT ON THE RING for their owner. TDs completed
    /// while usb_xhci was blocked enumerating the other device sit in
    /// PENDING_REARM and are rearmed here first.
    pub unsafe fn pump() {
        let st = match UVC.as_mut() {
            Some(s) => s,
            None => return,
        };
        if st.ctrl >= super::HOST_CTRL {
            return; // serviced by its own controller (host_feed)
        }
        let ci = st.ctrl;
        let xhci =
            match (*core::ptr::addr_of_mut!(crate::drivers::usb_xhci::ACTIVE_XHCI))[ci].as_mut() {
                Some(x) => x,
                None => return,
            };
        let slot = st.slot;
        let dci = st.dci;
        let is_bulk = st.is_bulk;
        let n_td = td_fleet_len(is_bulk);
        if PARKED[0].load(core::sync::atomic::Ordering::Acquire) {
            // Parked (`park_idle`): nothing is armed, so nothing may be
            // re-armed and silence is not a stall.  Late completions of the
            // stopped TDs are drained and dropped, as this loop has always
            // dropped what is not for the stream.
            *core::ptr::addr_of_mut!(PENDING_REARM) = [0; 3];
            *core::ptr::addr_of_mut!(PENDING_RESTART) = false;
            for _ in 0..64 {
                if matches!(
                    xhci.service_stream(slot),
                    crate::drivers::usb_xhci::ServiceEvent::Empty
                ) {
                    break;
                }
            }
            *core::ptr::addr_of_mut!(LAST_PROGRESS_TICKS) =
                crate::drivers::timer::Timer::new().ticks();
            return;
        }
        let mut pending_restart =
            core::mem::replace(&mut *core::ptr::addr_of_mut!(PENDING_RESTART), false);
        // Pump-gap forensics (2026-11-02): the longest interval between two
        // pumps in the current stall window.
        {
            let t = crate::drivers::timer::Timer::new().ticks();
            let last = *core::ptr::addr_of!(LAST_PUMP_TICKS);
            if last != 0 {
                let gap = t.wrapping_sub(last);
                let m = &mut *core::ptr::addr_of_mut!(MAX_GAP_TICKS);
                if gap > *m {
                    *m = gap;
                }
            }
            *core::ptr::addr_of_mut!(LAST_PUMP_TICKS) = t;
        }
        // Deferred rearms from control-transfer interleaving (see
        // defer_event): rearm before draining the ring so the fleet is
        // whole again.
        let deferred = core::mem::replace(&mut *core::ptr::addr_of_mut!(PENDING_REARM), [0; 3]);
        for i in 0..n_td {
            if deferred[i / 64] & (1u64 << (i % 64)) != 0 {
                rearm_td(xhci, st, i);
            }
        }
        // 2026-10-22: bound the drain to 64 events per call. During a Ring
        // Overrun storm (cc=15) an errored isoc TD RE-COMPLETES immediately
        // on rearm, so an unbounded "drain until empty" never sees an empty
        // ring — pump() spun forever inside usb_xhci::poll() and starved the
        // whole cooperative kernel. Leftover events are picked up by the
        // next poll tick; steady state is one completion per 125 µs µframe,
        // far below the cap even for the 160-deep fleet.
        for _ in 0..64 {
            // 2026-10-22: ConsumedNoise (port-status / HC-event / dead-slot
            // purge) is NOT ring-empty — keep draining. The old Option
            // return made one noise event end the drain for the whole poll
            // tick; a port-status flood on the bus-powered MS2109 then
            // starved video completions indefinitely while the HC was live
            // (the "one frame then silence" the watchdog detects). Noise
            // still counts toward the 64 cap, so a pure-noise flood can't
            // starve the rest of the kernel either.
            let (eslot, edci, status, param) = match xhci.service_stream(slot) {
                crate::drivers::usb_xhci::ServiceEvent::Transfer(es, ed, st_, pr) => {
                    (es, ed, st_, pr)
                }
                crate::drivers::usb_xhci::ServiceEvent::ConsumedNoise => continue,
                crate::drivers::usb_xhci::ServiceEvent::Empty => break,
            };
            if eslot != slot || edci != dci {
                // Same slot but foreign dci: the MS2109's HID interface
                // shares our xHCI slot, so its interrupt completions can
                // legitimately surface here (service_stream filters by slot
                // only). Count them — a growing value means the poll_ctrl
                // routing regressed (2026-09-18).
                if eslot == slot {
                    (*core::ptr::addr_of_mut!(DIAG[0])).foreign_dci_events += 1;
                }
                continue;
            }
            process_event(st, xhci, status, param, &mut pending_restart);
        }
        // Isoc liveness watchdog (2026-10-22 — see LAST_OUR_EVENTS for the
        // board evidence). Evaluated AFTER the drain so events this call
        // processed count as progress. TOTAL silence only: any completion
        // (payload, idle, or a dropped TD the rearm-only model handles)
        // resets the window. The recovery itself is SHARED with the bulk
        // pending_restart path below — one block, one storm guard covering
        // both trigger sources.
        let now_ticks = crate::drivers::timer::Timer::new().ticks();
        let cur_events = (*core::ptr::addr_of!(DIAG[0])).our_events;
        let last_events = *core::ptr::addr_of!(LAST_OUR_EVENTS);
        let watchdog_restart = super::liveness_stalled(
            last_events,
            cur_events,
            *core::ptr::addr_of!(LAST_PROGRESS_TICKS),
            now_ticks,
            crate::drivers::timer::Timer::new().freq_hz(),
            super::LIVENESS_STALL_MS,
        );
        if cur_events != last_events {
            *core::ptr::addr_of_mut!(LAST_OUR_EVENTS) = cur_events;
            *core::ptr::addr_of_mut!(LAST_PROGRESS_TICKS) = now_ticks;
        }
        if pending_restart || watchdog_restart {
            // Belt-and-braces rate limit (2026-09-18): the isoc error model
            // removed every steady-state recovery trigger, but if a future
            // path re-adds one, three consecutive recoveries with zero data
            // events between them is a STORM, not a recovery — stop
            // recovering for the session and flag it in diag. The liveness
            // watchdog (2026-10-22) deliberately funnels through the same
            // guard: a watchdog that recovers three times without a single
            // data event is recovering against a dead device, and rapid-fire
            // recoveries are themselves a denial of service on this
            // cooperative kernel (recover_ep blocks on command-completion
            // waits).
            if *core::ptr::addr_of!(RECOVERY_STOPPED) {
                (*core::ptr::addr_of_mut!(DIAG[0])).recovery_stopped = 1;
            } else {
                {
                    let d = &mut *core::ptr::addr_of_mut!(DIAG[0]);
                    if d.data_events == *core::ptr::addr_of!(RECOVERY_LAST_DATA) {
                        *core::ptr::addr_of_mut!(RECOVERY_DROUGHT) += 1;
                    } else {
                        *core::ptr::addr_of_mut!(RECOVERY_DROUGHT) = 0;
                        *core::ptr::addr_of_mut!(RECOVERY_LAST_DATA) = d.data_events;
                    }
                    if *core::ptr::addr_of!(RECOVERY_DROUGHT) >= 3 {
                        *core::ptr::addr_of_mut!(RECOVERY_STOPPED) = true;
                        d.recovery_stopped = 1;
                    }
                    d.recoveries += 1;
                    if watchdog_restart {
                        d.watchdog_restarts += 1;
                    }
                }
                if *core::ptr::addr_of!(RECOVERY_STOPPED) {
                    let mut u = crate::drivers::uart::Uart::new();
                    u.write_line("  uvc: recovery storm stopped (3 recoveries, no data)");
                } else {
                    let ring_base = crate::drivers::usb_xhci::video_ring_phys_pub(ci);
                    let mut u = crate::drivers::uart::Uart::new();
                    // Stall forensics (2026-10-22): capture BEFORE the
                    // recovery mutates ring/EP state. head_owned answers the
                    // decisive question — "HC stopped producing" (not owned:
                    // ring genuinely empty) vs "consumer stuck" (owned: an
                    // event is SITTING unprocessed while our_events froze).
                    // Counter deltas are against the previous recovery (or
                    // claim), not since boot.
                    let (edeq, ecyc, head_owned, erdp) = xhci.evt_debug();
                    let (venq, vcyc) = (st.enq, st.cycle);
                    let nframe = st.next_frame;
                    // 2026-10-23: mf in the SAME 11-bit ms-frame units as
                    // nframe (mfindex >> 3) so captures are directly
                    // comparable — the round-3 lines mixed units.
                    let mf = (xhci.mfindex() >> 3) & 0x7FF;
                    let cc_seen = (*core::ptr::addr_of!(DIAG[0])).cc_seen;
                    let cur_our = (*core::ptr::addr_of!(DIAG[0])).our_events;
                    let cur_data = (*core::ptr::addr_of!(DIAG[0])).data_events;
                    let cur_noise = crate::drivers::usb_xhci::xhci_diag_snapshot().noise_events;
                    let d_our = cur_our - *core::ptr::addr_of!(LAST_REC_OUR_EVENTS);
                    let d_data = cur_data - *core::ptr::addr_of!(LAST_REC_DATA_EVENTS);
                    let d_noise = cur_noise - *core::ptr::addr_of!(LAST_REC_NOISE_EVENTS);
                    *core::ptr::addr_of_mut!(LAST_REC_OUR_EVENTS) = cur_our;
                    *core::ptr::addr_of_mut!(LAST_REC_DATA_EVENTS) = cur_data;
                    *core::ptr::addr_of_mut!(LAST_REC_NOISE_EVENTS) = cur_noise;
                    // 2026-11-02 fleet forensics (see INFLIGHT) — captured
                    // before recovery re-arms the fleet, then reset so the
                    // next line reports only its own window.
                    let inflight = *core::ptr::addr_of!(INFLIGHT);
                    let unmatched = *core::ptr::addr_of!(UNMATCHED);
                    let back_rs = *core::ptr::addr_of!(BACK_RESYNCS);
                    let fwd_rs = *core::ptr::addr_of!(FWD_RESYNCS);
                    let gap_ms = {
                        let f = crate::drivers::timer::Timer::new().freq_hz();
                        if f == 0 {
                            0
                        } else {
                            (*core::ptr::addr_of!(MAX_GAP_TICKS)).saturating_mul(1000) / f
                        }
                    };
                    reset_stall_forensics();
                    st.enq = 0;
                    st.cycle = true;
                    // 2026-10-22: HONOR the result. The old code scrubbed and
                    // re-armed even when recover_ep's commands timed out —
                    // zeroing a ring the HC may still be walking manufactures
                    // a real transfer-ring desync. On failure the drought
                    // accounting above has already counted this attempt
                    // (three failures with no data latch recovery off), so
                    // just leave the ring untouched and re-arm the watchdog
                    // window instead of refiring on the next pump tick.
                    let rec = xhci.recover_ep(slot, dci, ring_base, true, &mut u);
                    // ONE line per watchdog recovery, rate-limited
                    // (2026-10-22: at ~4 recoveries/s the old unconditional
                    // "recovering isoc ring" print garbled all other console
                    // output): first 3 recoveries, then every 32nd.
                    if watchdog_restart {
                        let prints = {
                            let p = &mut *core::ptr::addr_of_mut!(WATCHDOG_PRINTS);
                            *p += 1;
                            *p
                        };
                        if prints <= 3 || prints % 32 == 0 {
                            // Narrowing prints go through try_from so the
                            // diag line stays clippy-clean; saturating at
                            // u32::MAX is fine for a forensics dump.
                            let d32 = |v: u64| u32::try_from(v).unwrap_or(u32::MAX);
                            u.write(b"  uvc stall: edeq=");
                            u.write_dec(d32(edeq as u64));
                            u.write(b" ecyc=");
                            u.write_dec(u32::from(ecyc));
                            u.write(if head_owned {
                                b" head=owned"
                            } else {
                                b" head=empty"
                            });
                            u.write(b" erdp=0x");
                            u.write_hex_u64(erdp);
                            u.write(b" venq=");
                            u.write_dec(d32(venq as u64));
                            u.write(b" vcyc=");
                            u.write_dec(u32::from(vcyc));
                            u.write(b" nframe=");
                            u.write_dec(u32::from(nframe));
                            u.write(b" mf=");
                            u.write_dec(u32::from(mf));
                            u.write(b" cc=0x");
                            u.write_hex_u64(u64::from(cc_seen));
                            u.write(b" dev=+");
                            u.write_dec(d32(d_our));
                            u.write(b" ddata=+");
                            u.write_dec(d32(d_data));
                            u.write(b" dnoise=+");
                            u.write_dec(d32(d_noise));
                            u.write(b" rec=");
                            u.write(rec.tag().as_bytes());
                            // 2026-11-02: infl ~ fleet = HC stopped with work
                            // queued; infl ~ 0 = fleet leaked (unm = events
                            // naming no TD); rsb > 0 = cursor re-anchored
                            // backward with TDs queued; gap = longest pump
                            // interval (the 20 ms fleet runs dry past it).
                            u.write(b" infl=");
                            u.write_dec(inflight);
                            u.write(b" unm=+");
                            u.write_dec(d32(unmatched));
                            u.write(b" rsb=+");
                            u.write_dec(d32(back_rs));
                            u.write(b" rsf=+");
                            u.write_dec(d32(fwd_rs));
                            u.write(b" gap=");
                            u.write_dec(d32(gap_ms));
                            u.write(b"ms");
                            u.write_line("");
                        }
                    }
                    if rec != crate::drivers::usb_xhci::RecoverResult::Ok {
                        u.write_line("  uvc: recovery failed — ring left untouched");
                        *core::ptr::addr_of_mut!(LAST_OUR_EVENTS) =
                            (*core::ptr::addr_of!(DIAG[0])).our_events;
                        *core::ptr::addr_of_mut!(LAST_PROGRESS_TICKS) =
                            crate::drivers::timer::Timer::new().ticks();
                        return;
                    }
                    // 2026-09-18 (F4): scrub the whole ring (all slots
                    // except the link TRB, exactly like configure_stream_ep)
                    // BEFORE re-arming. Stale TRBs beyond the fleet keep a
                    // cycle bit that may match the HW consumer after Set TR
                    // Dequeue re-syncs to slot 0 — the controller would
                    // execute them again: double completion and DMA into a
                    // live TD buffer.
                    xhci.scrub_video_ring();
                    // Recovery reset the ring — re-arm the whole fleet from
                    // a fresh frame cursor (2-frame margin covers IST), or
                    // the endpoint sits empty until replug.
                    st.next_frame = ((xhci.mfindex() >> 3).wrapping_add(2)) & 0x7FF;
                    st.frame_slot = 0;
                    *core::ptr::addr_of_mut!(INFLIGHT) = 0;
                    for t in 0..n_td {
                        rearm_td(xhci, st, t);
                    }
                    // Fresh silence window for the re-armed fleet
                    // (2026-10-22): without this the watchdog would re-fire
                    // on the very next pump tick, burn the three drought
                    // strikes in milliseconds, and latch recovery off before
                    // the fleet ever had its 750 ms to answer.
                    *core::ptr::addr_of_mut!(LAST_OUR_EVENTS) =
                        (*core::ptr::addr_of!(DIAG[0])).our_events;
                    *core::ptr::addr_of_mut!(LAST_PROGRESS_TICKS) = now_ticks;
                }
            }
        }
    }

    /// NV12→XRGB8888 CSC via the RGA2 DMA engine. `usb-uvc` is default-on
    /// while `rga-2d` stays board-bundle-only, and the RGA module is RK3588
    /// MMIO — so without `rga-2d` + `soc-rk3588` this compiles to "not done"
    /// and the caller takes the software converter (2026-09-24).
    #[cfg(all(feature = "rga-2d", feature = "soc-rk3588"))]
    fn rga_csc_nv12(
        y_phys: usize,
        uv_phys: usize,
        stride: usize,
        w: usize,
        h: usize,
        dst_phys: usize,
    ) -> bool {
        crate::drivers::rga_rk3588::csc_blit_nv12(
            y_phys,
            uv_phys,
            stride,
            w as u32,
            h as u32,
            dst_phys,
            w * 4,
            0,
            0,
            w as u32,
            h as u32,
        )
    }

    #[cfg(not(all(feature = "rga-2d", feature = "soc-rk3588")))]
    fn rga_csc_nv12(
        y_phys: usize,
        uv_phys: usize,
        stride: usize,
        w: usize,
        h: usize,
        dst_phys: usize,
    ) -> bool {
        let _ = (y_phys, uv_phys, stride, w, h, dst_phys);
        false
    }

    /// What `host_negotiate` settled.
    struct HostMode {
        fmt: FmtDesc,
        fmt_index: u8,
        frame_index: u8,
        interval: u32,
        max_payload: u32,
        alt: AltDesc,
        ai: usize,
        iso: UvcInfo,
    }

    /// PROBE get/set/get, COMMIT on UVC 1.1+, alt selection and
    /// SET_INTERFACE for format `fi`, frame `fr` at `interval` (100 ns
    /// units; the device may answer with the nearest rate it supports, and
    /// its answer is what is used). Shared by the claim and by the mode
    /// switch. `None` = refused, reason on the console.
    unsafe fn host_negotiate(
        host: &mut dyn super::UvcHost,
        info: &UvcInfo,
        fi: usize,
        fr: usize,
        w: u16,
        h: u16,
        interval: u32,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<HostMode> {
        const HS: u8 = 3;
        let fmt = info.formats[fi];
        let fmt_index = fmt.fmt_index;
        let frame_index = fr as u8 + 1;
        let plen: u16 = if info.uvc15 { 34 } else { 26 };
        let vs = info.vs_iface as u16;
        let pb = PROBE_BUF.as_mut_ptr();
        if !host.control(0xA1, 0x81, 0x0200, vs, pb, plen) {
            uart.write_line("  uvc: PROBE GET_CUR failed");
            return None;
        }
        pack_probe(&mut PROBE_BUF, fmt_index, frame_index, interval);
        if !host.control(0x21, 0x01, 0x0200, vs, pb, plen) {
            uart.write_line("  uvc: PROBE SET_CUR failed");
            return None;
        }
        if !host.control(0xA1, 0x81, 0x0200, vs, pb, plen)
            || !probe_accepts(&PROBE_BUF, fmt_index, frame_index, interval)
        {
            uart.write_line("  uvc: probe values not accepted");
            return None;
        }
        let interval = le32(&PROBE_BUF, 4);
        let max_payload = le32(&PROBE_BUF, 22);
        uart.write(b"  uvc: probe ok interval=");
        uart.write_dec(interval);
        uart.write(b" max_payload=");
        uart.write_dec(max_payload);
        uart.write_line("");
        if info.uvc11 && !host.control(0x21, 0x01, 0x0300, vs, pb, plen) {
            uart.write_line("  uvc: COMMIT refused — continuing on probe state");
        }
        // Isochronous alts only: this path has no bulk streaming.
        let req = required_bps(fmt.fmt, w, h, interval);
        let mut iso = info.clone();
        let mut n = 0;
        for i in 0..info.n_alts {
            if !info.alts[i].is_bulk {
                iso.alts[n] = info.alts[i];
                n += 1;
            }
        }
        iso.n_alts = n;
        let Some(ai) = select_alt(&iso, HS, req, max_payload.min(u16::MAX as u32) as u16) else {
            // Name the numbers: the 2026-12-07 board log could not tell a
            // short alt table from a device with no high-bandwidth alt.
            let widest = iso
                .alts
                .iter()
                .take(iso.n_alts)
                .map(|a| alt_service_bytes(a, HS))
                .max()
                .unwrap_or(0);
            uart.write(b"  uvc: no isochronous alt setting fits (");
            uart.write_dec(iso.n_alts as u32);
            uart.write(b" alts, widest ");
            uart.write_dec(widest);
            uart.write(b" B, device needs ");
            uart.write_dec(max_payload);
            uart.write_line(" B)");
            return None;
        };
        let alt = iso.alts[ai];
        if !host.control(0x01, 0x0B, alt.alt as u16, vs, core::ptr::null_mut(), 0) {
            uart.write_line("  uvc: SET_INTERFACE failed");
            return None;
        }
        Some(HostMode {
            fmt,
            fmt_index,
            frame_index,
            interval,
            max_payload,
            alt,
            ai,
            iso,
        })
    }

    /// Frame rate asked for by `camera usb <WxH> <fps>` (0 = the frame's
    /// default). Used by the `UvcHost` mode switch only.
    static mut REQ_FPS: u32 = 0;
    pub fn request_fps(fps: u32) {
        unsafe {
            *core::ptr::addr_of_mut!(REQ_FPS) = fps.min(240);
        }
    }

    /// Mode switch on a `UvcHost` (EHCI) camera (2026-12-07). The caller
    /// has STOPPED servicing the endpoint. Stops the device (alt 0), picks
    /// the requested frame, negotiates it at the requested rate and returns
    /// the endpoint to service. On a refusal the previous mode is put back
    /// (`Err` carries the reason and `Some` stream to resume, or `None` when
    /// the camera is left stopped at alt 0 with the claim kept).
    /// BOARD-UNVERIFIED.
    pub unsafe fn host_set_mode(
        host: &mut dyn super::UvcHost,
        w: u16,
        h: u16,
        fmt_filter: Option<UvcFmt>,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Result<super::HostStream, (SetModeResult, Option<super::HostStream>)> {
        const HS: u8 = 3;
        let Some(st) = UVC_H.as_mut() else {
            return Err((SetModeResult::NoDevice, None));
        };
        let info = st.info.clone();
        let cur = super::HostStream {
            ep_addr: info.alts[st.alt_idx as usize].ep_addr,
            mps_raw: info.alts[st.alt_idx as usize].mps_raw,
            td_len: st.td_len,
            b_interval: st.ep_interval,
        };
        if w as usize > MAX_W || h as usize > MAX_H {
            return Err((SetModeResult::NoSuchMode, Some(cur)));
        }
        let max_bps = info
            .alts
            .iter()
            .take(info.n_alts)
            .map(|a| alt_bps(a, HS) as u64)
            .max()
            .unwrap_or(0);
        let pick = match fmt_filter {
            Some(f) => pick_exact_mode_fmt(&info, max_bps, w, h, f),
            None => pick_exact_mode(&info, max_bps, w, h),
        };
        let (fi, fr) = match pick {
            ModePick::Fits(fi, fr) => (fi, fr),
            ModePick::TooBig(req, have) => {
                return Err((SetModeResult::ExceedsBandwidth(req, have), Some(cur)))
            }
            ModePick::NoMatch => return Err((SetModeResult::NoSuchMode, Some(cur))),
        };
        if !ensure_capacity(1, w as usize, h as usize) {
            uart.write_line("  uvc: no memory for a stream above 1080p");
            return Err((SetModeResult::ProbeFailed, Some(cur)));
        }
        // The old (format, frame), for the way back.
        let old = info
            .formats
            .iter()
            .take(info.n_formats)
            .enumerate()
            .find_map(|(ofi, f)| {
                if f.fmt_index != st.fmt_index {
                    return None;
                }
                f.frames
                    .iter()
                    .take(f.n_frames)
                    .position(|d| d.w == st.w && d.h == st.h)
                    .map(|ofr| (ofi, ofr))
            });
        let old_interval = st.interval_100ns;
        // Whatever was being assembled belongs to the old mode.
        st.frame_ready = false;
        st.frame_len = 0;
        st.reasm.reset();
        *core::ptr::addr_of_mut!(STASH_LEN) = 0;
        next_clear(1, 0);
        // UVC forbids renegotiating while streaming: back to alt 0 first.
        let vs = info.vs_iface as u16;
        let _ = host.control(0x01, 0x0B, 0, vs, core::ptr::null_mut(), 0);
        crate::drivers::timer::Timer::new().delay_ms(10);
        let fps = *core::ptr::addr_of!(REQ_FPS);
        let interval = if fps > 0 {
            10_000_000 / fps
        } else {
            info.formats[fi].frames[fr].interval_100ns
        };
        let (m, result) = match host_negotiate(host, &info, fi, fr, w, h, interval, uart) {
            Some(m) => (Some((m, fi, fr)), SetModeResult::Ok),
            None => {
                let back = old.and_then(|(ofi, ofr)| {
                    let _ = host.control(0x01, 0x0B, 0, vs, core::ptr::null_mut(), 0);
                    let f = info.formats[ofi].frames[ofr];
                    host_negotiate(host, &info, ofi, ofr, f.w, f.h, old_interval, uart)
                        .map(|m| (m, ofi, ofr))
                });
                uart.write_line(if back.is_some() {
                    "  uvc: mode switch failed — previous mode restored"
                } else {
                    "  uvc: mode switch and restore failed — stream stopped, claim kept (retry: camera usb <WxH> [fmt])"
                });
                (back, SetModeResult::ProbeFailed)
            }
        };
        let Some((m, ufi, ufr)) = m else {
            return Err((result, None));
        };
        let st = UVC_H.as_mut().unwrap();
        let frame = info.formats[ufi].frames[ufr];
        let td_len = ISOC_TD_BYTES.min(m.alt.ctx_mps as usize) as u16;
        st.fmt = m.fmt.fmt;
        st.fmt_index = m.fmt_index;
        st.frame_index = m.frame_index;
        st.w = frame.w;
        st.h = frame.h;
        st.interval_100ns = m.interval;
        st.ep_interval = m.alt.interval;
        st.td_len = td_len;
        st.probe_max_payload = m.max_payload;
        st.alt_idx = m.ai as u8;
        let s = super::HostStream {
            ep_addr: m.alt.ep_addr,
            mps_raw: m.alt.mps_raw,
            td_len,
            b_interval: m.alt.interval,
        };
        uart.write(b"  uvc: streaming ");
        uart.write(super::fmt_name(st.fmt).as_bytes());
        uart.write(b" ");
        uart.write_dec(st.w as u32);
        uart.write(b"x");
        uart.write_dec(st.h as u32);
        uart.write(b" @ ");
        uart.write_dec(10_000_000 / m.interval.max(1));
        uart.write(b" fps alt=");
        uart.write_dec(m.alt.alt as u32);
        uart.write(b" mps=");
        uart.write_dec(m.alt.ctx_mps as u32);
        uart.write_line(" isoc (ehci)");
        if result == SetModeResult::Ok {
            Ok(s)
        } else {
            Err((result, Some(s)))
        }
    }

    /// Claim a camera whose host controller is not xHCI (2026-12-07, the
    /// EHCI High Speed path; BOARD-UNVERIFIED). Same negotiation as
    /// `try_claim` — parse, pick the stream, PROBE get/set/get, COMMIT on
    /// UVC 1.1+, pick the alt, SET_INTERFACE — over `host`'s control pipe.
    /// On success the camera state exists with `ctrl = HOST_CTRL` and the
    /// caller must service the returned endpoint and call `host_feed` with
    /// every payload. `None` = not a UVC device or the negotiation failed
    /// (the reason is on the console).
    pub unsafe fn claim_on_host(
        host: &mut dyn super::UvcHost,
        port: u8,
        cfg: &[u8],
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<super::HostStream> {
        const HS: u8 = 3; // raw PORTSC speed id of High Speed, see speed_is_ss
        let info = parse_uvc_info(cfg, 0, 0)?;
        note_controls(1, cfg, uart);
        uart.write_line("  uvc: VideoStreaming interface found — negotiating (ehci)");
        let max_bps = info
            .alts
            .iter()
            .take(info.n_alts)
            .filter(|a| !a.is_bulk)
            .map(|a| alt_bps(a, HS) as u64)
            .max()
            .unwrap_or(0);
        let Some((fi, fr, w, h, interval)) = pick_auto(&info, max_bps) else {
            uart.write_line("  uvc: no supported format/frame");
            return None;
        };
        if !ensure_capacity(1, w as usize, h as usize) {
            uart.write_line("  uvc: no memory for a stream above 1080p");
            return None;
        }
        let m = host_negotiate(host, &info, fi, fr, w, h, interval, uart)?;
        let (fmt, fmt_index, frame_index, interval, max_payload, alt, ai, iso) = (
            m.fmt,
            m.fmt_index,
            m.frame_index,
            m.interval,
            m.max_payload,
            m.alt,
            m.ai,
            m.iso,
        );
        let td_len = ISOC_TD_BYTES.min(alt.ctx_mps as usize) as u16;
        *core::ptr::addr_of_mut!(STASH_LEN) = 0;
        next_clear(1, 0);
        UVC_H = Some(UvcState {
            ctrl: super::HOST_CTRL,
            ch: 0,
            // No xHCI slot or endpoint index names this stream.
            slot: 0xFF,
            port,
            speed: HS,
            dci: 0xFF,
            is_bulk: false,
            fmt: fmt.fmt,
            fmt_index,
            frame_index,
            w,
            h,
            interval_100ns: interval,
            ep_interval: alt.interval,
            next_frame: 0,
            frame_slot: 0,
            td_len,
            td_ctrl: 0,
            probe_max_payload: max_payload,
            alt_idx: ai as u8,
            reasm: Reasm::new(),
            frame_len: 0,
            frame_ready: false,
            frame_ready_ticks: 0,
            blocked_since_frame: 0,
            frames: 0,
            drops: 0,
            enq: 0,
            cycle: true,
            vid: info.vid,
            pid: info.pid,
            info: iso,
        });
        park_clear(1);
        uart.write(b"  uvc: streaming ");
        uart.write(super::fmt_name(fmt.fmt).as_bytes());
        uart.write(b" ");
        uart.write_dec(w as u32);
        uart.write(b"x");
        uart.write_dec(h as u32);
        uart.write(b" alt=");
        uart.write_dec(alt.alt as u32);
        uart.write(b" mps=");
        uart.write_dec(alt.ctx_mps as u32);
        uart.write_line(" isoc (ehci)");
        Some(super::HostStream {
            ep_addr: alt.ep_addr,
            mps_raw: alt.mps_raw,
            td_len,
            b_interval: alt.interval,
        })
    }

    /// One service interval's outcome from a `UvcHost` controller: `Some` =
    /// the bytes received (may be empty), `None` = the transaction failed.
    /// The same bookkeeping `process_event` does for an xHCI completion —
    /// stale-hold release, blocked/idle/drop counters, reassembly and the
    /// boundary stash — kept separate so the board-proven xHCI path is
    /// untouched. `chunk` may point into DMA memory the caller has already
    /// made coherent.
    pub unsafe fn host_feed(chunk: Option<&[u8]>) {
        let st = match UVC_H.as_mut() {
            Some(s) if s.ctrl >= super::HOST_CTRL => s,
            _ => return,
        };
        let d = &mut *core::ptr::addr_of_mut!(DIAG[1]);
        d.our_events += 1;
        if st.frame_ready
            && super::frame_hold_should_release(
                st.frame_ready_ticks,
                crate::drivers::timer::Timer::new().ticks(),
                crate::drivers::timer::Timer::new().freq_hz(),
                st.blocked_since_frame,
            )
        {
            st.frame_ready = false;
            st.frame_len = 0;
            st.reasm.reset();
            *core::ptr::addr_of_mut!(STASH_LEN) = 0;
            d.frames_expired += 1;
            // Nobody is reading: the newer frame replaces the expired one.
            next_promote(st);
        }
        let Some(chunk) = chunk else {
            d.fatal_events += 1;
            st.drops += 1;
            return;
        };
        if chunk.is_empty() {
            d.idle_events += 1;
            return;
        }
        if st.frame_ready {
            // Keep assembling into the second buffer; only when that holds
            // a whole frame too is the chunk dropped.
            if *core::ptr::addr_of!(NEXT_DONE[1]) == 0 {
                let nb = &mut *core::ptr::addr_of_mut!(NEXT_BUF[1]);
                match super::reassemble(&mut *core::ptr::addr_of_mut!(NEXT_REASM[1]), chunk, nb) {
                    AsmEvent::FrameComplete(len) | AsmEvent::FrameCompleteEof(len) => {
                        *core::ptr::addr_of_mut!(NEXT_DONE[1]) = len;
                        st.frames += 1;
                        d.frames_completed += 1;
                    }
                    AsmEvent::Resync => d.resyncs += 1,
                    AsmEvent::Continue => {}
                }
                return;
            }
            d.chunks_blocked += 1;
            st.blocked_since_frame = st.blocked_since_frame.saturating_add(1);
            st.drops += 1;
            return;
        }
        d.data_events += 1;
        let (hdr_ok, has_payload, eof) = super::classify_chunk(chunk);
        if hdr_ok && !has_payload {
            d.empty_chunks += 1;
        }
        if has_payload {
            d.payload_chunks += 1;
        }
        if eof {
            d.eof_chunks += 1;
        }
        match super::reassemble(&mut st.reasm, chunk, stream_buf(1)) {
            AsmEvent::FrameComplete(len) => {
                d.fid_toggles += 1;
                st.frame_len = len;
                st.frame_ready = true;
                st.frame_ready_ticks = crate::drivers::timer::Timer::new().ticks();
                st.blocked_since_frame = 0;
                st.frames += 1;
                d.frames_completed += 1;
                // The toggling chunk starts the next frame: straight into
                // the second buffer (the xHCI path stashes it instead).
                next_clear(1, st.reasm.expect ^ 1);
                let nb = &mut *core::ptr::addr_of_mut!(NEXT_BUF[1]);
                let _ = super::reassemble(&mut *core::ptr::addr_of_mut!(NEXT_REASM[1]), chunk, nb);
            }
            AsmEvent::FrameCompleteEof(len) => {
                st.frame_len = len;
                st.frame_ready = true;
                st.frame_ready_ticks = crate::drivers::timer::Timer::new().ticks();
                st.blocked_since_frame = 0;
                st.frames += 1;
                d.frames_completed += 1;
                next_clear(1, st.reasm.expect);
            }
            AsmEvent::Resync => {
                st.drops += 1;
                d.resyncs += 1;
            }
            AsmEvent::Continue => {}
        }
    }

    /// The `UvcHost` controller lost its device: drop the camera state.
    pub fn host_gone() {
        unsafe {
            UVC_H = None;
            park_clear(1);
            next_clear(1, 0);
        }
    }

    static mut HW_DIMS: (usize, usize) = (0, 0);
    unsafe fn hw_mjpeg_dims() -> (usize, usize) {
        *core::ptr::addr_of!(HW_DIMS)
    }

    /// MJPEG through the RK3588 hardware decoder (2026-12-07), once the
    /// first-frame comparison armed it. `None` = decode in software.
    #[cfg(feature = "soc-rk3588")]
    unsafe fn hw_mjpeg(frame: &[u8], out: &mut [u8]) -> Option<()> {
        use crate::drivers::jpegd_rk3588::hw;
        if hw::state() != hw::ARMED {
            return None;
        }
        match hw::decode(frame, staging(), out) {
            Ok(d) => {
                *core::ptr::addr_of_mut!(HW_DIMS) = d;
                // Written by the block and invalidated, untouched by the CPU:
                // the RGA draw may skip cleaning it (2026-12-10).
                #[cfg(feature = "rga-2d")]
                if hw::DIRECT.load(core::sync::atomic::Ordering::Relaxed) {
                    crate::drivers::rga_rk3588::mark_src_synced(
                        out.as_ptr() as usize,
                        d.0 * d.1 * 3,
                    );
                }
                Some(())
            }
            Err(()) => {
                // A refused frame is the software decoder's; a block that
                // keeps faulting is switched off for the boot.
                if hw::FAULTS_IN_ROW.load(core::sync::atomic::Ordering::Relaxed) >= 8 {
                    hw::set_state(hw::OFF);
                    crate::drivers::uart::Uart::new().write_line(
                        "nexusai: jpegd: 8 hardware faults in a row - software decode from now on",
                    );
                }
                None
            }
        }
    }
    #[cfg(not(feature = "soc-rk3588"))]
    unsafe fn hw_mjpeg(_frame: &[u8], _out: &mut [u8]) -> Option<()> {
        None
    }

    /// First MJPEG frame: the software decoder's picture is in `staging()`.
    /// Decode the same frame with the hardware into `out` and arm the
    /// hardware path only if the two agree (which also settles RGB vs BGR).
    /// `out` is rewritten from the software picture by the caller right
    /// after, so a wrong hardware frame is never shown.
    #[cfg(feature = "soc-rk3588")]
    unsafe fn hw_mjpeg_probe(frame: &[u8], out: &mut [u8], jw: usize, jh: usize) {
        use crate::drivers::jpegd_rk3588::{self as j, hw};
        use core::sync::atomic::Ordering;
        if hw::state() != hw::UNTRIED {
            return;
        }
        // The hardware needs the staging buffer as its DMA target, and the
        // software picture is in it: keep its patch means only.
        static mut MEANS: [u32; j::PROBE_CELLS] = [0; j::PROBE_CELLS];
        let means = &mut *core::ptr::addr_of_mut!(MEANS);
        if !j::probe_means_xrgb(&staging()[..jw * jh], jw, jh, means) {
            return;
        }
        let mut uart = crate::drivers::uart::Uart::new();
        if hw::decode(frame, staging(), out).is_err() {
            // Refused (unsupported picture): ask again on a later mode.
            // A hardware fault is retried on the next frames and only the
            // same 8 faults as the armed path switch the block off.
            // Board 2026-12-08: one fault on the very first frame
            // (status 0x214d, from a stream that started broken at ~1 fps)
            // latched it off for the boot, and the camera ran 14-17 fps in
            // software; `camera hwjpeg on` then gave 300 clean frames at
            // 4 ms / 29.5 fps on the same block.
            if hw::FAULTS_IN_ROW.load(Ordering::Relaxed) >= 8 {
                hw::set_state(hw::OFF);
                uart.write(b"nexusai: jpegd: 8 hardware faults before a first match, status=0x");
                uart.write_hex_u64(u64::from(hw::LAST_STATUS.load(Ordering::Relaxed)));
                uart.write_line(" - software decode");
            }
        } else {
            let (rgb, bgr) = j::probe_verdict(&out[..jw * jh * 3], means, jw, jh);
            hw::PROBE_RGB_X10.store(rgb, Ordering::Relaxed);
            hw::PROBE_BGR_X10.store(bgr, Ordering::Relaxed);
            let v = j::judge(rgb, bgr);
            uart.write(b"nexusai: jpegd: first frame vs software: patch diff x10 rgb=");
            uart.write_dec(rgb);
            uart.write(b" bgr=");
            uart.write_dec(bgr);
            match v {
                j::Verdict::Rgb => {
                    hw::set_state(hw::ARMED);
                    uart.write_line(" - hardware decode ON");
                }
                j::Verdict::Bgr => {
                    hw::flip_order();
                    hw::set_state(hw::ARMED);
                    uart.write_line(" - hardware decode ON (byte order swapped)");
                }
                j::Verdict::Mismatch => {
                    hw::set_state(hw::OFF);
                    uart.write_line(" - MISMATCH, software decode");
                }
            }
        }
        // The hardware used the staging buffer: put the software picture
        // back for the caller's repack.
        let _ = crate::kernel::jpeg::decode_into_argb(frame, staging());
    }
    #[cfg(not(feature = "soc-rk3588"))]
    unsafe fn hw_mjpeg_probe(_frame: &[u8], _out: &mut [u8], _jw: usize, _jh: usize) {}

    /// Convert the completed frame into packed RGB888 in `out`.
    /// Returns (w, h) on success and frees the stream for the next frame.
    pub fn read_frame_rgb(out: &mut [u8]) -> Option<(usize, usize)> {
        read_frame_rgb_of(current()?, out)
    }

    /// Counter ticks (CNTVCT) at which the current camera's held frame was
    /// completed (`frame_ready_ticks`), or None when no frame is held
    /// (2026-12-09, detection capture stamp).
    pub fn frame_ready_ticks() -> Option<u64> {
        unsafe {
            let k = current()?;
            note_read(k);
            let st = cam_mut(k)?;
            if st.frame_ready {
                Some(st.frame_ready_ticks)
            } else {
                None
            }
        }
    }

    /// `read_frame_rgb` for camera `k` (0 = xHCI, 1 = `UvcHost`).
    pub fn read_frame_rgb_of(k: usize, out: &mut [u8]) -> Option<(usize, usize)> {
        unsafe {
            if k >= CAMS {
                return None;
            }
            cam_ref(k)?;
            note_read(k);
            let st = cam_mut(k)?;
            if !st.frame_ready {
                return None;
            }
            let (w, h) = (st.w as usize, st.h as usize);
            // No stale "already clean" mark may outlive the frame it was set
            // for: this frame may be written by the CPU (software decode).
            #[cfg(all(feature = "rga-2d", feature = "soc-rk3588"))]
            crate::drivers::rga_rk3588::mark_src_synced(0, 0);
            let frame = &stream_buf(k)[..st.frame_len];
            // (ok, dims): MJPEG reports the DECODED geometry (jw, jh) — the
            // JPEG inside the payload is authoritative, and camera.rs's
            // fw==w check must validate true geometry (2026-09-18, F6).
            let (ok, dims) = match st.fmt {
                UvcFmt::Yuy2 => (super::yuy2_to_rgb888(frame, out, w, h), (w, h)),
                UvcFmt::Nv12 => {
                    let stride = w; // packed NV12 payloads
                                    // 2026-09-18 (F7): a truncated frame (isoc drops) must
                                    // NOT go down the RGA path — the CSC would DMA a garbage
                                    // tail past the received bytes. Fall to the software
                                    // converter, which rejects short frames outright.
                    let full = frame.len() >= w * h * 3 / 2;
                    let y_phys = stream_buf(k).as_ptr() as usize;
                    let uv_phys = y_phys + stride * h;
                    let dst_phys = staging().as_ptr() as usize;
                    let done = full && rga_csc_nv12(y_phys, uv_phys, stride, w, h, dst_phys);
                    let ok = if done {
                        crate::arch::aarch64::flush_data_cache_range(
                            dst_phys,
                            dst_phys + w * h * 4,
                        );
                        super::pack_xrgb_to_rgb888(&staging()[..w * h], out, w, h)
                    } else {
                        super::nv12_to_rgb888(frame, out, w, h, stride)
                    };
                    (ok, (w, h))
                }
                UvcFmt::Mjpeg if hw_mjpeg(frame, out).is_some() => {
                    // Decoded by the hardware block straight into `out`.
                    let (jw, jh) = hw_mjpeg_dims();
                    (true, (jw, jh))
                }
                UvcFmt::Mjpeg => {
                    let dst_phys = staging().as_ptr() as usize;
                    match crate::kernel::jpeg::decode_into_argb(frame, staging()) {
                        Ok((jw, jh)) => {
                            hw_mjpeg_probe(frame, out, jw, jh);
                            crate::arch::aarch64::flush_data_cache_range(
                                dst_phys,
                                dst_phys + jw * jh * 4,
                            );
                            (
                                super::pack_xrgb_to_rgb888(&staging()[..jw * jh], out, jw, jh),
                                (jw, jh),
                            )
                        }
                        Err(e) => {
                            // 2026-09-22: this arm swallowed the error and
                            // returned None — while `read_frame_rgb` had
                            // ALREADY consumed the frame (frame_ready
                            // cleared, assembler reset, below). So a decoder
                            // rejection destroyed every frame and reported
                            // nothing, and the caller printed "no frames
                            // (device gone?)" about a device that was
                            // delivering them correctly. Indistinguishable
                            // from a dead stream in every counter we print.
                            //
                            // Worth knowing which error: the decoder rejects
                            // DHT-less frames (jpeg.rs — UVC devices commonly
                            // omit the Huffman tables) as InvalidHeader, and
                            // anything non-baseline as UnsupportedFormat.
                            // Those want completely different fixes.
                            let d = &mut *core::ptr::addr_of_mut!(DIAG[k]);
                            d.jpeg_decode_fails += 1;
                            d.jpeg_last_err = match e {
                                crate::kernel::jpeg::JpegError::InvalidHeader => 1,
                                crate::kernel::jpeg::JpegError::UnsupportedFormat => 2,
                                crate::kernel::jpeg::JpegError::TruncatedData => 3,
                                crate::kernel::jpeg::JpegError::HuffmanOverflow => 4,
                                crate::kernel::jpeg::JpegError::OutputTooSmall => 5,
                            };
                            d.jpeg_last_len = frame.len() as u64;
                            (false, (w, h))
                        }
                    }
                }
            };
            // Frame consumed either way — resume the assembler.
            st.frame_ready = false;
            st.reasm.reset();
            // Feed the stashed FID-boundary chunk (pump, F1) into the reset
            // assembler so the new frame keeps its head — Linux
            // (uvc_video_decode_isoc) re-feeds the boundary packet onto the
            // new buffer the same way. STASH and STREAM_BUF are separate
            // statics, so the two borrows cannot alias.
            let stash_len = core::mem::replace(&mut *core::ptr::addr_of_mut!(STASH_LEN), 0);
            if stash_len > 0 {
                (*core::ptr::addr_of_mut!(DIAG[k])).stash_feeds += 1;
                let stash = &(&*core::ptr::addr_of!(STASH))[..stash_len];
                let _ = super::reassemble(&mut st.reasm, stash, stream_buf(k));
            }
            next_promote(st);
            if ok {
                Some(dims)
            } else {
                None
            }
        }
    }

    /// Switch the claimed dongle to mode WxH in place (2026-09-18,
    /// `camera usb WxH [fmt]`): optional `fmt_filter` restricts the match to
    /// one wire format (yuy2/mjpeg/nv12). Chosen over tear-down-and-re-claim:
    /// re-enumeration belongs to the hotplug path and would churn the
    /// controller shared with the HID device. On failure the OLD mode is
    /// best-effort restored (the EP is quiesced and the ring scrubbed by
    /// then — leaving it half-configured killed the stream silently); if the
    /// restore also fails the claim is torn down so `camera diag` shows
    /// streaming=0 instead of a zombie.
    pub fn set_mode(w: u16, h: u16, fmt_filter: Option<UvcFmt>) -> SetModeResult {
        unsafe {
            // The selected camera (`current`).  A `UvcHost` camera's
            // controller owns the endpoint: it stops servicing it, calls
            // back into `host_set_mode`, and restarts.
            match current() {
                Some(0) => {}
                Some(_) => {
                    let r = crate::drivers::usb_ehci::hw::set_mode(w, h, fmt_filter);
                    if r == SetModeResult::Ok {
                        park_clear(1);
                    }
                    return r;
                }
                None => return SetModeResult::NoDevice,
            }
            let st = match UVC.as_mut() {
                Some(s) => s,
                None => return SetModeResult::NoDevice,
            };
            let ci = st.ctrl;
            let xhci = match (*core::ptr::addr_of_mut!(crate::drivers::usb_xhci::ACTIVE_XHCI))[ci]
                .as_mut()
            {
                Some(x) => x,
                None => return SetModeResult::NoDevice,
            };
            let mut uart = crate::drivers::uart::Uart::new();
            let max_bps = st
                .info
                .alts
                .iter()
                .take(st.info.n_alts)
                .map(|a| alt_bps(a, st.speed) as u64)
                .max()
                .unwrap_or(0);
            // Nothing larger than the staging buffers: before this guard an
            // oversize request reached `STAGING[..w * h]` (2026-12-07).
            if w as usize > MAX_W || h as usize > MAX_H {
                return SetModeResult::NoSuchMode;
            }
            let had_big = !(*core::ptr::addr_of!(BIG_STREAM)).is_null();
            if !ensure_capacity(0, w as usize, h as usize) {
                uart.write_line("  uvc: no memory for a stream above 1080p");
                return SetModeResult::ProbeFailed;
            }
            if !had_big && !(*core::ptr::addr_of!(BIG_STREAM)).is_null() {
                // The buffers just changed under the running stream: the
                // frame being assembled in the old one is gone.
                st.frame_ready = false;
                st.reasm.reset();
                *core::ptr::addr_of_mut!(STASH_LEN) = 0;
                next_clear(0, 0);
            }
            let pick = match fmt_filter {
                Some(f) => pick_exact_mode_fmt(&st.info, max_bps, w, h, f),
                None => pick_exact_mode(&st.info, max_bps, w, h),
            };
            let (fi, fr) = match pick {
                ModePick::Fits(fi, fr) => (fi, fr),
                ModePick::TooBig(req, have) => return SetModeResult::ExceedsBandwidth(req, have),
                ModePick::NoMatch => return SetModeResult::NoSuchMode,
            };
            // The OLD mode's (format, frame) indices, for the restore path.
            let old = st
                .info
                .formats
                .iter()
                .take(st.info.n_formats)
                .enumerate()
                .find_map(|(ofi, f)| {
                    if f.fmt_index != st.fmt_index {
                        return None;
                    }
                    f.frames
                        .iter()
                        .take(f.n_frames)
                        .position(|d| {
                            d.w == st.w && d.h == st.h && d.interval_100ns == st.interval_100ns
                        })
                        .map(|ofr| (ofi, ofr))
                });
            let r = apply_mode(xhci, st, fi, fr, max_bps, &mut uart);
            if r == SetModeResult::Ok {
                park_clear(0);
                // Raw-fit-but-tight mode (explicit request rode past the 25%
                // headroom rule): report it so the CLI can warn about drops.
                let req = required_bps(st.fmt, w, h, st.interval_100ns);
                if !frame_fits(st.fmt, w, h, st.interval_100ns, max_bps) {
                    return SetModeResult::OkTight(req, max_bps);
                }
                return SetModeResult::Ok;
            }
            if let Some((ofi, ofr)) = old {
                if apply_mode(xhci, st, ofi, ofr, max_bps, &mut uart) == SetModeResult::Ok {
                    park_clear(0);
                    uart.write_line("  uvc: mode switch failed — previous mode restored");
                } else {
                    // KEEP THE CLAIM (2026-09-21). Dropping it here used to
                    // set UVC = None, and try_claim is reachable ONLY from
                    // the enumeration path (usb_xhci.rs), so that made a
                    // failed mode switch terminal: every later `camera usb`,
                    // `camera xdump` and `camera diag` state line answered
                    // "no UVC capture device streaming" until the dongle was
                    // physically replugged — one experiment per flash cycle
                    // during bring-up, and the advice in the old message
                    // ("camera usb again") could not work. A claimed device
                    // stopped at alt 0 is strictly more recoverable than no
                    // device at all: the descriptors, slot and channel all
                    // stay valid, so the next `camera usb <mode>` can retry
                    // the whole PROBE → alt → Configure Endpoint sequence.
                    uart.write_line(
                        "  uvc: mode switch and restore failed — stream stopped, claim kept (retry: camera usb <WxH> [fmt])",
                    );
                    st.frame_ready = false;
                    st.reasm.reset();
                    *core::ptr::addr_of_mut!(STASH_LEN) = 0;
                    next_clear(0, 0);
                    *core::ptr::addr_of_mut!(PENDING_REARM) = [0; 3];
                    *core::ptr::addr_of_mut!(PENDING_RESTART) = false;
                }
            }
            r
        }
    }

    /// set_mode's workhorse (2026-09-18): one full mode application.
    /// Sequence matters, and the first two steps were in the WRONG ORDER
    /// until 2026-09-21: SET_INTERFACE(0) + ~10 ms settle FIRST (stop the
    /// device over a healthy EP0, exactly like try_claim negotiates), THEN
    /// quiesce the ring — UVC forbids bandwidth changes mid-stream and the
    /// MS2109 answers EP0 with cc=4 when a Reset Endpoint on the streaming
    /// isoc ep precedes the SETUP. Then PROBE → verify → COMMIT (UVC 1.1+)
    /// → SET_INTERFACE(new alt) → Configure Endpoint (re-scrubs VIDEO_RING)
    /// → state update → fleet re-arm.
    unsafe fn apply_mode(
        xhci: &mut crate::drivers::usb_xhci::Xhci,
        st: &mut UvcState,
        fi: usize,
        fr: usize,
        max_bps: u64,
        mut uart: &mut crate::drivers::uart::Uart,
    ) -> SetModeResult {
        let fmt = st.info.formats[fi];
        let frame = fmt.frames[fr];
        let fmt_index = fmt.fmt_index;
        let frame_index = fr as u8 + 1; // VS frame descriptors are 1-based
        let interval = frame.interval_100ns;
        let (w, h) = (frame.w, frame.h);
        let slot = st.slot;
        let ch = st.ch;
        let port = st.port;
        let speed = st.speed;
        let vs_iface = st.info.vs_iface;
        let plen: u16 = if st.info.uvc15 { 34 } else { 26 };

        // QUIESCE THE RING FIRST, then stop the device (restored
        // 2026-09-22 after the (slot, dci) event-filter fix).
        //
        // History, because this order has now flipped twice. It was
        // originally ring-first. On 2026-09-21 I flipped it to
        // device-first, reasoning that EP0 was answering cc=4/cc=15 because
        // a Reset Endpoint on the streaming isoc ep had just disturbed it.
        // That was wrong: those codes were the VIDEO endpoint's own
        // completions being mis-read by an EP0 wait that filtered on slot
        // alone, fixed separately. With the filter correct, EP0 STILL draws
        // cc=4 on the first transfer of every mode switch — so the cause is
        // not ordering-induced disturbance.
        //
        // What it is, most likely: bandwidth. alt=3 is the maximum-bandwidth
        // isoc alternate (3072 B/microframe = 24.5 MB/s), which saturates
        // the periodic allocation USB 2.0 permits; a control SETUP then has
        // no room to schedule and comes back a transaction error. Stopping
        // the endpoint through the CONTROLLER (Reset Endpoint + Set TR
        // Dequeue) releases that allocation without needing a device
        // transfer first — which the SET_INTERFACE(0) approach cannot do,
        // since it IS a device transfer and needs the bandwidth it is
        // trying to free. Hence: ring first, then talk to the device.
        //
        // This is a hypothesis with a clear prediction: the SET_INTERFACE(0)
        // below should now succeed where it drew cc=4 before. If it still
        // fails, bandwidth is not the mechanism and the next suspect is the
        // HID interface sharing EP0 on this slot.
        let ring_base = crate::drivers::usb_xhci::video_ring_phys_pub(st.ctrl);
        let _ = xhci.recover_ep(slot, st.dci, ring_base, true, uart);
        // Release the interface's bandwidth reservation and let the device
        // actually stop streaming before the PROBE handshake (UVC forbids a
        // bandwidth change mid-stream).
        if xhci
            .control_in(
                slot,
                0x01,
                0x0B,
                0,
                vs_iface as u16,
                core::ptr::null_mut(),
                0,
                ch,
                uart,
            )
            .is_none()
        {
            return SetModeResult::EndpointFailed;
        }
        crate::drivers::timer::Timer::new().delay_ms(10);

        // PROBE handshake (identical shape to try_claim).
        if xhci
            .control_in(
                slot,
                0xA1,
                0x81,
                0x0200,
                vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                &mut uart,
            )
            .is_none()
        {
            return SetModeResult::ProbeFailed;
        }
        pack_probe(&mut PROBE_BUF, fmt_index, frame_index, interval);
        if xhci
            .control_in(
                slot,
                0x21,
                0x01,
                0x0200,
                vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                &mut uart,
            )
            .is_none()
        {
            return SetModeResult::ProbeFailed;
        }
        if xhci
            .control_in(
                slot,
                0xA1,
                0x81,
                0x0200,
                vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                &mut uart,
            )
            .is_none()
            || !probe_accepts(&PROBE_BUF, fmt_index, frame_index, interval)
        {
            return SetModeResult::ProbeFailed;
        }
        if st.info.uvc11 {
            // COMMIT refused is non-fatal (probe state rules), same as
            // at claim.
            let _ = xhci.control_in(
                slot,
                0x21,
                0x01,
                0x0300,
                vs_iface as u16,
                PROBE_BUF.as_mut_ptr(),
                plen,
                ch,
                &mut uart,
            );
        }

        // Alt setting with sufficient bandwidth for the NEW mode — and at
        // least the payload ceiling the device just committed to in THIS
        // probe (re-read: a mode switch renegotiates it).
        st.probe_max_payload = le32(&PROBE_BUF, 22);
        let req = required_bps(fmt.fmt, w, h, interval);
        let ai = match select_alt(
            &st.info,
            speed,
            req,
            st.probe_max_payload.min(u16::MAX as u32) as u16,
        ) {
            Some(i) => i,
            None => return SetModeResult::ExceedsBandwidth(req, max_bps),
        };
        let alt = st.info.alts[ai];
        if xhci
            .control_in(
                slot,
                0x01,
                0x0B,
                alt.alt as u16,
                vs_iface as u16,
                core::ptr::null_mut(),
                0,
                ch,
                &mut uart,
            )
            .is_none()
        {
            return SetModeResult::EndpointFailed;
        }
        if !xhci.configure_stream_ep(
            slot,
            port,
            speed,
            alt.ep_addr,
            alt.ctx_mps,
            alt.mps_raw,
            alt.interval,
            alt.is_bulk,
            alt.burst,
            alt.mult,
            ch,
            &mut uart,
        ) {
            return SetModeResult::EndpointFailed;
        }

        // Retire in-flight state: any partial frame and the stashed
        // boundary chunk belong to the OLD mode.
        st.fmt = fmt.fmt;
        st.fmt_index = fmt_index;
        st.frame_index = frame_index;
        st.w = w;
        st.h = h;
        st.interval_100ns = interval;
        st.ep_interval = alt.interval;
        st.is_bulk = alt.is_bulk;
        st.alt_idx = ai as u8;
        st.dci = crate::drivers::usb_xhci::ep_dci_pub(alt.ep_addr);
        st.td_len = if alt.is_bulk {
            BULK_TD_BYTES
        } else {
            isoc_td_len(&alt, speed)
        } as u16;
        if !alt.is_bulk {
            isoc_layout(st.td_len as usize);
        }
        st.td_ctrl = isoc_td_ctrl(&alt, speed, st.td_len);
        st.enq = 0;
        st.cycle = true;
        // Cold frame cursor after the mode switch (2-frame margin).
        st.next_frame = ((xhci.mfindex() >> 3).wrapping_add(2)) & 0x7FF;
        st.frame_slot = 0;
        st.frame_ready = false;
        st.reasm.reset();
        *core::ptr::addr_of_mut!(STASH_LEN) = 0;
        next_clear(0, 0);
        *core::ptr::addr_of_mut!(PENDING_REARM) = [0; 3];
        *core::ptr::addr_of_mut!(PENDING_RESTART) = false;
        // Re-arm the whole fleet (rearm_td owns the frame cursor).
        let n_td = td_fleet_len(alt.is_bulk);
        *core::ptr::addr_of_mut!(INFLIGHT) = 0;
        for t in 0..n_td {
            rearm_td(xhci, st, t);
        }
        uart.write(b"  uvc: mode switch ");
        uart.write(fmt_name(fmt.fmt).as_bytes());
        uart.write(b" ");
        uart.write_dec(w as u32);
        uart.write(b"x");
        uart.write_dec(h as u32);
        uart.write(b" alt=");
        uart.write_dec(alt.alt as u32);
        uart.write_line("");
        SetModeResult::Ok
    }

    /// Scratch for the MS2109 HID XDATA mailbox round-trip (static like
    /// PROBE_BUF — EP0 control buffers must survive DMA cache maintenance).
    static mut XDATA_BUF: [u8; 9] = [0; 9];

    /// Address of the endpoint the claim is currently streaming from
    /// (`camera diag`): confirms dci=7 comes from ep 0x83 rather than a
    /// descriptor-parse slip.
    ///
    /// Reads the ACTIVE alt via `st.alt_idx` — never by dci-matching. Every
    /// VS alt shares the same `ep_addr`, so a dci match always returns
    /// `alts[0]` and would report the wrong alt's fields.
    pub fn claimed_ep_addr() -> Option<u8> {
        unsafe {
            let st = UVC.as_ref()?;
            Some(st.info.alts.get(st.alt_idx as usize)?.ep_addr)
        }
    }

    /// Read one MS2109 XDATA byte via the dongle's HID feature-report
    /// interface: SET_REPORT (0x21/0x09/wValue 0x0300) with the cmd-0xB5
    /// payload, then GET_REPORT (0xA1/0x01/0x0300) for the value
    /// (amnemonic MacroSilicon HID doc, 2026-09-18). One EP0 pair per call
    /// so the CLI can pump the isoc fleet between iterations; the transfer
    /// events interleave via the defer_event mechanism. None when the
    /// dongle has no HID interface or the transfer fails.
    pub fn xdata_read(addr: u16) -> Option<u8> {
        unsafe {
            let st = UVC.as_ref()?;
            let iface = st.info.hid_iface;
            if iface == 0 {
                return None;
            }
            let (slot, ch, ci) = (st.slot, st.ch, st.ctrl);
            if ci >= super::HOST_CTRL {
                return None;
            }
            let xhci =
                (*core::ptr::addr_of_mut!(crate::drivers::usb_xhci::ACTIVE_XHCI))[ci].as_mut()?;
            let mut uart = crate::drivers::uart::Uart::new();
            let buf = &mut *core::ptr::addr_of_mut!(XDATA_BUF);
            pack_ms2109_xdata_read(buf, addr);
            xhci.control_in(
                slot,
                0x21,
                0x09,
                0x0300,
                iface as u16,
                buf.as_mut_ptr(),
                9,
                ch,
                &mut uart,
            )?;
            let n = xhci.control_in(
                slot,
                0xA1,
                0x01,
                0x0300,
                iface as u16,
                buf.as_mut_ptr(),
                9,
                ch,
                &mut uart,
            )?;
            if n < 5 {
                return None;
            }
            parse_ms2109_xdata_read(buf, addr)
        }
    }
}

// Hardware entry points re-exported for usb_xhci (kernel builds only).
#[cfg(target_os = "none")]
pub use hw::{
    claimed_ep_addr, defer_event, diag_snapshot, inject_event, is_streaming, on_disconnect, pump,
    read_frame_rgb, request_fps, set_mode, state, try_claim, xdata_read,
};

// ── Host unit-test stubs ────────────────────────────────────────────────────
// `usb-uvc` is a default-on Cargo feature (2026-09-24), so host test builds
// (target_os != "none", tests/kernel_unit_tests.rs) compile the call sites in
// camera.rs / usb_xhci.rs / cli.rs while the `hw` module above — MMIO and
// xHCI register access — exists only on target_os = "none". These inert
// stubs keep the API surface linkable on the host: every query reports
// "no device" and every action is a no-op. Field sets mirror the hw structs
// used by cli.rs diagnostics; extend them if a new host-compiled caller
// touches more of the state.
#[cfg(not(target_os = "none"))]
pub mod host_stub {
    use super::{Reasm, SetModeResult, UvcFmt, UvcInfo};

    #[derive(Copy, Clone)]
    pub struct UvcDiag {
        pub our_events: u64,
        pub foreign_dci_events: u64,
        pub cc_seen: u32,
        pub data_events: u64,
        pub fatal_events: u64,
        pub recoveries: u64,
        pub recovery_stopped: u64,
        pub watchdog_restarts: u64,
        pub frames_completed: u64,
        pub stash_feeds: u64,
        pub rearms: u64,
        pub resyncs: u64,
        pub empty_chunks: u64,
        pub payload_chunks: u64,
        pub eof_chunks: u64,
        pub fid_toggles: u64,
        pub chunks_blocked: u64,
        pub frames_expired: u64,
        pub idle_events: u64,
        pub jpeg_decode_fails: u64,
        pub jpeg_last_err: u64,
        pub jpeg_last_len: u64,
    }

    pub struct UvcState {
        pub ctrl: usize,
        pub ch: usize,
        pub slot: u8,
        pub port: u8,
        pub speed: u8,
        pub dci: u8,
        pub is_bulk: bool,
        pub fmt: UvcFmt,
        pub fmt_index: u8,
        pub frame_index: u8,
        pub w: u16,
        pub h: u16,
        pub interval_100ns: u32,
        pub ep_interval: u8,
        pub next_frame: u16,
        pub td_len: u16,
        pub probe_max_payload: u32,
        pub alt_idx: u8,
        pub reasm: Reasm,
        pub frame_len: usize,
        pub frame_ready: bool,
        pub info: UvcInfo,
    }

    pub fn diag_snapshot() -> UvcDiag {
        UvcDiag {
            our_events: 0,
            foreign_dci_events: 0,
            cc_seen: 0,
            data_events: 0,
            fatal_events: 0,
            recoveries: 0,
            recovery_stopped: 0,
            watchdog_restarts: 0,
            frames_completed: 0,
            stash_feeds: 0,
            rearms: 0,
            resyncs: 0,
            empty_chunks: 0,
            payload_chunks: 0,
            eof_chunks: 0,
            fid_toggles: 0,
            chunks_blocked: 0,
            frames_expired: 0,
            idle_events: 0,
            jpeg_decode_fails: 0,
            jpeg_last_err: 0,
            jpeg_last_len: 0,
        }
    }

    pub fn state() -> Option<&'static UvcState> {
        None
    }

    pub fn is_streaming() -> bool {
        false
    }

    pub fn on_disconnect(ci: usize, port: u8) {
        let _ = (ci, port);
    }

    pub fn claimed_ep_addr() -> Option<u8> {
        None
    }
    pub const CAMS: usize = 2;
    pub fn present(_k: usize) -> bool {
        false
    }
    pub fn camera_info_of(_k: usize) -> Option<(super::VcControls, super::HeaderTimes)> {
        None
    }
    pub fn print_controls<U>(_c: &super::VcControls, _uart: &mut U) {}
    pub fn current() -> Option<usize> {
        None
    }
    pub fn select(_k: Option<usize>) -> bool {
        false
    }
    pub fn select_by_script(_k: Option<usize>) -> bool {
        false
    }
    pub fn forget_script_selection() {}
    pub fn keep_selection() {}
    pub fn state_of(_k: usize) -> Option<&'static UvcState> {
        None
    }
    pub fn xhci_state() -> Option<&'static UvcState> {
        None
    }
    pub fn diag_snapshot_of(_k: usize) -> UvcDiag {
        diag_snapshot()
    }
    pub fn read_frame_rgb_of(_k: usize, out: &mut [u8]) -> Option<(usize, usize)> {
        let _ = out;
        None
    }

    pub fn read_frame_rgb(out: &mut [u8]) -> Option<(usize, usize)> {
        let _ = out;
        None
    }

    pub fn frame_ready_ticks() -> Option<u64> {
        None
    }

    pub fn request_fps(_fps: u32) {}
    pub fn set_mode(w: u16, h: u16, fmt_filter: Option<UvcFmt>) -> SetModeResult {
        let _ = (w, h, fmt_filter);
        SetModeResult::NoDevice
    }

    pub fn xdata_read(addr: u16) -> Option<u8> {
        let _ = addr;
        None
    }

    pub unsafe fn defer_event(ci: usize, slot: u8, dci: u8, status: u32, param: u64) {
        let _ = (ci, slot, dci, status, param);
    }

    pub unsafe fn inject_event(slot: u8, dci: u8, status: u32, param: u64) -> bool {
        let _ = (slot, dci, status, param);
        false
    }

    pub unsafe fn pump() {}

    pub fn park_idle(_max_idle_ms: u64) -> u32 {
        0
    }
    pub fn parked_of(_k: usize) -> (bool, u32) {
        (false, 0)
    }

    // Generic over the controller/UART types: the standalone host test crate
    // (tests/kernel_unit_tests.rs `usb_uvc_under_test`) has no
    // `crate::drivers::usb_xhci`/`uart` modules to name here.
    pub unsafe fn try_claim<X, U>(
        xhci: &mut X,
        ci: usize,
        ch: usize,
        slot: u8,
        port: u8,
        speed: u8,
        cfg: &[u8],
        uart: &mut U,
    ) -> super::ClaimResult {
        let _ = (xhci, ci, ch, slot, port, speed, cfg, uart);
        super::ClaimResult::NotUvc
    }
}

#[cfg(not(target_os = "none"))]
pub use host_stub::{
    camera_info_of, current, diag_snapshot_of, forget_script_selection, frame_ready_ticks,
    keep_selection, park_idle, parked_of, present, print_controls, read_frame_rgb_of, select,
    select_by_script, state_of, xhci_state, CAMS,
};
#[cfg(not(target_os = "none"))]
pub use host_stub::{
    claimed_ep_addr, defer_event, diag_snapshot, inject_event, is_streaming, on_disconnect, pump,
    read_frame_rgb, request_fps, set_mode, state, try_claim, xdata_read,
};
#[cfg(target_os = "none")]
pub use hw::{
    camera_info_of, current, diag_snapshot_of, forget_script_selection, frame_ready_ticks,
    keep_selection, park_idle, parked_of, present, print_controls, read_frame_rgb_of, select,
    select_by_script, state_of, xhci_state, CAMS,
};

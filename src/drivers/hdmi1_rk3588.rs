//! Orange Pi 5 Plus SECOND HDMI output (HDMI TX1): mirror the console that
//! HDMI0 shows.
//!
//! 2026-12-16, BOARD-UNVERIFIED (written against mainline Linux master, no
//! board run yet). Chain, each block on the instance-parameterised driver that
//! HDMI0 already uses (HDMI0's calls and register writes are unchanged):
//!
//! 1. `cru_rk3588::enable_hdmitx1` — PD_VO1 + VO1 roots (shared with TX0), TX1
//!    gates/resets, TX1 pinmux (5 Plus DTS groups).
//! 2. `vop2_rk3588::init_hdmi1_ddc_hpd_path` — HPD/DDC routing in the GRFs, so
//!    the HPD level (SYS_GRF SOC_STATUS1 bit 24) and EDID are readable.
//! 3. HPD high? Otherwise stop (`NoSink`): nothing else is touched.
//! 4. EDID block 0 over TX1's own I2C master (report only: the mode is fixed
//!    1080p60 in this first slice; a monitor that cannot take 1080p60 is the
//!    first thing to look at on the board).
//! 5. GPIO4_B2 high (`hdmi1_tx_on_h` / FRL off, 5 Plus DTS).
//! 6. dclk_vop1 -> clk_hdmiphy_pixel1 BEFORE the PLL locks (same
//!    "reparent-before-lock" order as HDMI0), then HDPTX1 ROPLL at 148.5 MHz.
//! 7. VP1 timing + clone window + VP1 -> HDMI1 routing, one cfg_done.
//! 8. dw-hdmi-qp TX1 in HDMI mode (AVI VIC 16), SCDC forced to 1/10, no
//!    scrambling.
//!
//! Extended display (2026-12-18, owner: "one main, the other extended",
//! BOARD-UNVERIFIED like the mirror): `bring_up_mode(Mode::Extend)` runs the
//! SAME chain at the same fixed 1080p60, but step 7's window scans a
//! framebuffer of its own (two 1920x1080 XRGB buffers below 4 GiB, taken
//! once and kept) instead of the console plane.  Apps draw into the hidden
//! buffer (`with_back`) and `flip` shows it; the drawing rules are the pure
//! leaf `screen2_surface`.  The window manager, NXUI and the console stay on
//! HDMI0.  It needs no picture on HDMI0.
//!
//! Mode (2026-12-18, owner: "use the monitor's own EDID mode on hdmi1"):
//! mirror and extend both run at the monitor's PREFERRED mode, chosen by the
//! rules HDMI0 uses (`edid_modes::choose` under `Policy::Preferred` with
//! `hdmi_hotplug_rk3588::limits_for`: the link ceiling the sink states, at
//! most 3840x2160; above 340 MHz only for a sink that advertises SCDC, then
//! HIGHBR + scrambling).  A 1920x1080 preferred mode takes the fixed CEA
//! 1080p60 path (AVI VIC 16) as on HDMI0; an unreadable EDID or a rate the
//! ROPLL cannot make falls back to it.  The extended display's buffers are
//! the mode's size (two of 33 MiB at 3840x2160).  A mirror stays a 1:1
//! window: a smaller console picture sits top-left on black, a larger one is
//! cut.  Every rate but 148.5 MHz is one more thing unverified on PHY1.
//!
//! Every MMIO block is touched only after its clocks are on (steps 1 and 6 open
//! them), every wait is bounded (PHY lock polls, DDC polls).

use super::screen2_surface::{Mode, Surface};
use super::{cru_rk3588, dw_hdmi_qp_rk3588 as qp, hdptx_rk3588, vop2_rk3588};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, AtomicUsize, Ordering};

/// The mode HDMI1 runs now: `w << 16 | h` (0 = link down) and its refresh.
static MODE_WH: AtomicU32 = AtomicU32::new(0);
static MODE_HZ: AtomicU32 = AtomicU32::new(0);
/// Size of the extended display's picture, `w << 16 | h` (= the mode it was
/// brought up at; kept after `off` so the buffers can be reused).
static EXT_WH: AtomicU32 = AtomicU32::new(0);
/// Bytes each buffer in `EXT_FB` was allocated with.
static EXT_CAP: AtomicUsize = AtomicUsize::new(0);

/// `(width, height)` of the extended display's picture; 1920x1080 before
/// the first bring-up.
pub fn ext_size() -> (usize, usize) {
    match EXT_WH.load(Ordering::Acquire) {
        0 => (1920, 1080),
        v => ((v >> 16) as usize, (v & 0xffff) as usize),
    }
}

fn ext_bytes() -> usize {
    let (w, h) = ext_size();
    w * h * 4
}

/// `(width, height, refresh_hz)` HDMI1 runs at now, `None` while it is off.
pub fn mode_now() -> Option<(u32, u32, u32)> {
    match MODE_WH.load(Ordering::Acquire) {
        0 => None,
        v => Some((v >> 16, v & 0xffff, MODE_HZ.load(Ordering::Acquire))),
    }
}

/// The two buffers of the extended display (physical = kernel address, 0 =
/// not taken yet) and which one the window scans.
static EXT_FB: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static EXT_FRONT: AtomicUsize = AtomicUsize::new(0);
/// A `with_back` / `flip` is running (they are not re-entrant).
static EXT_BUSY: AtomicBool = AtomicBool::new(false);
/// Flips whose frame boundary was not seen within the wait.
static EXT_FLIP_TIMEOUTS: AtomicU32 = AtomicU32::new(0);

/// Outcome of the last `bring_up` / `off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum State {
    /// Never tried this boot.
    Idle = 0,
    /// HPD low on HDMI1: no monitor.
    NoSink = 1,
    /// HDPTX1 PLL/lane lock not seen within the poll budget.
    PhyNoLock = 2,
    /// No live console plane to mirror.
    NoLivePlane = 3,
    /// No free Esmart window for the clone.
    NoWindow = 4,
    /// VP1 already used by something else.
    Vp1Busy = 5,
    /// Mirror running.
    On = 6,
    /// Turned off by the operator.
    Off = 7,
    /// Extended display running (a picture of its own).
    Extended = 8,
    /// No memory below 4 GiB for the extended display's buffers.
    NoMemory = 9,
}

static STATE: AtomicU8 = AtomicU8::new(State::Idle as u8);
/// EDID preferred mode of the HDMI1 sink, `w << 16 | h` (0 = unread).
static EDID_WH: AtomicU32 = AtomicU32::new(0);

fn set(s: State) -> State {
    STATE.store(s as u8, Ordering::Release);
    if !matches!(s, State::On | State::Extended) {
        MODE_WH.store(0, Ordering::Release);
    }
    // The drawing layer's display 1 exists exactly while HDMI1 is an
    // extended display (`vga::secondary_set`).
    super::vga::secondary_set(if s == State::Extended {
        Some(ext_size())
    } else {
        None
    });
    s
}

/// Last outcome.
pub fn state() -> State {
    match STATE.load(Ordering::Acquire) {
        1 => State::NoSink,
        2 => State::PhyNoLock,
        3 => State::NoLivePlane,
        4 => State::NoWindow,
        5 => State::Vp1Busy,
        6 => State::On,
        7 => State::Off,
        8 => State::Extended,
        9 => State::NoMemory,
        _ => State::Idle,
    }
}

/// Words for a state (console / boot log).
pub fn state_text(s: State) -> &'static str {
    match s {
        State::Idle => "not started",
        State::NoSink => "no monitor on HDMI1 (HPD low)",
        State::PhyNoLock => "HDPTX1 PLL did not lock",
        State::NoLivePlane => "no console picture on HDMI0 to mirror",
        State::NoWindow => "no free VOP2 window for the mirror",
        State::Vp1Busy => "video port 1 is in use",
        State::On => "mirroring HDMI0",
        State::Off => "off",
        State::Extended => "extended display",
        State::NoMemory => "no memory below 4 GiB for the extended display's two buffers",
    }
}

/// Steps 1-2: clocks, pins and the HPD/DDC path, then the HPD level.
fn prepare_and_sense() -> bool {
    cru_rk3588::enable_hdmitx1();
    vop2_rk3588::init_hdmi1_ddc_hpd_path();
    qp::hpd1_plugged()
}

/// Whether a monitor is on HDMI1 now (opens TX1's clocks/pins/HPD path first;
/// all idempotent).
pub fn plugged() -> bool {
    // The HPD level passes the tx_on level shifter: drive it before sensing
    // (2026-12-16, board said "no monitor" on a connected HDMI1).
    connector_on();
    prepare_and_sense()
}

/// EDID preferred mode `(w, h)` read at the last bring-up, if any.
pub fn edid_mode() -> Option<(u32, u32)> {
    match EDID_WH.load(Ordering::Acquire) {
        0 => None,
        v => Some((v >> 16, v & 0xffff)),
    }
}

/// Drive HDMI1's tx_on / `frl-enable-gpios` line to TMDS (5 Plus
/// `hdmi1_tx_on_h` = GPIO4_B2, ACTIVE_LOW, so physically high; 2026-12-16 the
/// pin comes from the board table, `crate::boards`).
fn connector_on() {
    let _ = super::hdmi_hotplug_rk3588::tx_on_tmds(1);
}

/// What HDMI1 shows now.
pub fn mode() -> Mode {
    match state() {
        State::On => Mode::Mirror,
        State::Extended => Mode::Extend,
        _ => Mode::Off,
    }
}

/// Switch HDMI1 to `m` (console `hdmi1 mirror|extend|off`).
pub fn bring_up_mode(m: Mode) -> State {
    match m {
        Mode::Off => off(),
        Mode::Mirror => bring_up(),
        Mode::Extend => bring_up_with(true),
    }
}

/// Physically contiguous frames wholly below 4 GiB (the VOP2 address
/// registers are 32-bit; same rule as `demo_stream_hd::alloc_dma`).
fn alloc_dma(bytes: usize) -> Option<usize> {
    let page = crate::kernel::memory::PAGE_SIZE_4K;
    let pages = bytes.div_ceil(page).max(1);
    let addr = crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages)?;
    let end = addr.checked_add(pages * page)?;
    if end > 0x1_0000_0000 || !crate::kernel::memory::dma_pa_ok(addr as u64) {
        return None;
    }
    Some(addr)
}

/// The extended display's two buffers for a `w` x `h` picture, both black.
/// Kept for the boot and reused; a larger mode (another monitor) frees them
/// and takes larger ones.  Only called with the HDMI1 window off.
fn ext_buffers(w: usize, h: usize) -> bool {
    // A draw or flip still inside its borrow keeps the buffers: refuse
    // rather than free under it (the state is already not Extended, so no
    // new one starts).
    if EXT_BUSY.swap(true, Ordering::AcqRel) {
        return false;
    }
    let ok = ext_buffers_locked(w, h);
    EXT_BUSY.store(false, Ordering::Release);
    ok
}

fn ext_buffers_locked(w: usize, h: usize) -> bool {
    let bytes = w * h * 4;
    let page = crate::kernel::memory::PAGE_SIZE_4K;
    let cap = EXT_CAP.load(Ordering::Acquire);
    if bytes > cap {
        for slot in &EXT_FB {
            let old = slot.swap(0, Ordering::AcqRel);
            if old != 0 {
                // SAFETY: frames `alloc_dma` returned for `cap` bytes; no
                // window scans them (caller) and no borrow is out (EXT_BUSY
                // is only held inside `with_back` / `flip`).
                unsafe {
                    crate::kernel::frame_allocator::PAGE_FRAMES
                        .free_frames(old, cap.div_ceil(page).max(1));
                }
            }
        }
        EXT_CAP.store(0, Ordering::Release);
        for slot in &EXT_FB {
            let Some(a) = alloc_dma(bytes) else {
                // Give back the one already taken: EXT_CAP stays 0, and a
                // slot must never be non-zero without its size.
                for taken in &EXT_FB {
                    let t = taken.swap(0, Ordering::AcqRel);
                    if t != 0 {
                        // SAFETY: frames `alloc_dma` just returned for `bytes`.
                        unsafe {
                            crate::kernel::frame_allocator::PAGE_FRAMES
                                .free_frames(t, bytes.div_ceil(page).max(1));
                        }
                    }
                }
                return false;
            };
            slot.store(a, Ordering::Release);
        }
        EXT_CAP.store(bytes, Ordering::Release);
    }
    EXT_WH.store(((w as u32) << 16) | (h as u32 & 0xffff), Ordering::Release);
    for slot in &EXT_FB {
        let a = slot.load(Ordering::Acquire);
        if a == 0 {
            return false;
        }
        // SAFETY: at least `bytes` of frames this module owns, identity-mapped.
        unsafe {
            core::ptr::write_bytes(a as *mut u8, 0, bytes);
        }
        crate::arch::aarch64::clean_data_cache_range(a, a + bytes);
    }
    true
}

/// Draw into the extended display's HIDDEN buffer; nothing shows before
/// [`flip`].  `None` when HDMI1 is not an extended display or a draw is
/// already running.
pub fn with_back<R>(f: impl FnOnce(&mut Surface<'_>) -> R) -> Option<R> {
    if state() != State::Extended || EXT_BUSY.swap(true, Ordering::AcqRel) {
        return None;
    }
    let back = EXT_FB[EXT_FRONT.load(Ordering::Acquire) ^ 1].load(Ordering::Acquire);
    let out = if back == 0 {
        None
    } else {
        let (w, h) = ext_size();
        // SAFETY: the hidden buffer is w * h u32s this module owns,
        // page-aligned, not scanned (flip waited for the frame boundary), and
        // EXT_BUSY keeps a second borrow out.
        let px = unsafe { core::slice::from_raw_parts_mut(back as *mut u32, w * h) };
        Surface::new(px, w, h, w).map(|mut s| f(&mut s))
    };
    EXT_BUSY.store(false, Ordering::Release);
    out
}

/// Show what was drawn: the hidden buffer goes on the screen at the next
/// frame.  With `copy_back` the new hidden buffer then starts as a copy of
/// it, so an app may redraw only what changed; a caller that redraws the
/// whole picture every time (`vga::secondary_present`) passes false and
/// saves the 8 MiB copy.  False when HDMI1 is not an extended display.
pub fn flip(copy_back: bool) -> bool {
    if state() != State::Extended || EXT_BUSY.swap(true, Ordering::AcqRel) {
        return false;
    }
    let front = EXT_FRONT.load(Ordering::Acquire);
    let bytes = ext_bytes();
    let (old, new) = (
        EXT_FB[front].load(Ordering::Acquire),
        EXT_FB[front ^ 1].load(Ordering::Acquire),
    );
    if new != 0 {
        // VOP2's DMA does not snoop the CPU cache (`vga::flush_rects`): the
        // drawn pixels must be in memory before the window scans them.
        crate::arch::aarch64::clean_data_cache_range(new, new + bytes);
    }
    let ok = old != 0 && new != 0 && vop2_rk3588::hdmi1_window_flip(new);
    if ok {
        EXT_FRONT.store(front ^ 1, Ordering::Release);
        // The old buffer is scanned until VP1 latches; 40 ms = two frames.
        if !vop2_rk3588::wait_flip_latched(1, 40_000) {
            EXT_FLIP_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
        }
        if copy_back {
            // SAFETY: two distinct buffers of `bytes` this module owns.
            unsafe {
                core::ptr::copy_nonoverlapping(new as *const u8, old as *mut u8, bytes);
            }
        }
    }
    EXT_BUSY.store(false, Ordering::Release);
    ok
}

/// Flips whose frame boundary was not seen (`hdmi1 status`).
pub fn flip_timeouts() -> u32 {
    EXT_FLIP_TIMEOUTS.load(Ordering::Relaxed)
}

/// Full bring-up (steps 1-8) as a mirror. Safe to call again: an existing
/// mirror or extended display is taken down first.
pub fn bring_up() -> State {
    bring_up_with(false)
}

/// The link HDMI1 is driven with.
struct Link {
    t: vop2_rk3588::Timing,
    rate_khz: u32,
    hz: u32,
    /// AVI VIC (16 on the fixed CEA 1080p60 path, else 0).
    vic: u8,
    /// HDMI 2.0 rate: 1/40 clock ratio + scrambling.
    highbr: bool,
}

const LINK_1080P60: Link = Link {
    t: vop2_rk3588::T_1080P60,
    rate_khz: 148_500,
    hz: 60,
    vic: 16,
    highbr: false,
};

/// The monitor's preferred mode as a link, by HDMI0's rules (module doc).
/// `None` = the fixed 1080p60 path.
fn link_from_edid(edid: &[u8; 256]) -> Option<Link> {
    use super::edid_modes;
    let caps = qp::parse_hdmi_caps(edid);
    let list = edid_modes::list(edid);
    let lim = super::hdmi_hotplug_rk3588::limits_for(Some(caps));
    let m = edid_modes::choose(list.as_slice(), &lim, edid_modes::Policy::Preferred).mode?;
    // `Preferred` deliberately skips the limits (HDMI0's historical rule),
    // and the EDID is whatever the plugged device says: the size here sets
    // the extended display's buffers, so hold the mode to the limits
    // (at most 3840x2160 and the sink's link ceiling) or use 1080p60.
    if edid_modes::check(&m, &lim).is_err() {
        return None;
    }
    if edid_modes::use_fixed_1080p60(edid_modes::Policy::Preferred, &m) {
        return None;
    }
    let rate_hz = u64::from(m.pixclk_khz) * 1000;
    let hdmi20 = hdptx_rk3588::is_hdmi20_rate(rate_hz);
    // Never scramble a sink that says it has no SCDC (HDMI0's gate).
    if hdmi20 && caps.has_cea_ext && !caps.scdc_present {
        return None;
    }
    Some(Link {
        t: vop2_rk3588::Timing::from_dtd(
            m.hact,
            m.hsync_start,
            m.hsync_end,
            m.htotal,
            m.vact,
            m.vsync_start,
            m.vsync_end,
            m.vtotal,
            m.hsync_pos,
            m.vsync_pos,
        ),
        rate_khz: m.pixclk_khz,
        hz: m.refresh_hz(),
        vic: 0,
        highbr: hdmi20 && (caps.scdc_present || !caps.has_cea_ext),
    })
}

fn phy_lock(l: &Link) -> bool {
    if l.vic == 16 {
        return hdptx_rk3588::enable_tmds_1080p60_on(hdptx_rk3588::PHY1);
    }
    match hdptx_rk3588::ropll_calc(u64::from(l.rate_khz) * 1000) {
        Some(cfg) => hdptx_rk3588::enable_tmds_with_cfg_on(hdptx_rk3588::PHY1, &cfg, 8, l.highbr),
        None => false,
    }
}

fn bring_up_with(extend: bool) -> State {
    // Not an extended display from here until the end: `with_back` / `flip`
    // refuse (and the drawing layer's display 1 is detached) before the
    // buffers are cleared, freed or resized below.
    set(State::Off);
    if vop2_rk3588::hdmi1_clone_window().is_some() {
        vop2_rk3588::hdmi1_clone_off();
    }
    connector_on();
    if !prepare_and_sense() {
        return set(State::NoSink);
    }
    // Step 4: EDID over TX1's I2C master -> the monitor's own mode.
    qp::i2cm_init_hw_on(qp::TX1);
    let mut edid = [0u8; 256];
    let mut link = LINK_1080P60;
    if qp::ddc_read_edid_on(qp::TX1, &mut edid).is_ok() {
        let mut b0 = [0u8; 128];
        b0.copy_from_slice(&edid[..128]);
        if let Some(d) = qp::edid_preferred_dtd(&b0) {
            EDID_WH.store((d.hact << 16) | (d.vact & 0xffff), Ordering::Release);
        }
        if let Some(l) = link_from_edid(&edid) {
            link = l;
        }
    }
    connector_on();
    // Step 6: VOP2 clocks (idempotent), dclk_vop1 onto HDPTX1, then lock.
    // A monitor mode the PLL does not lock on gets one more try at the
    // fixed 1080p60 every HDMI monitor takes.
    cru_rk3588::enable_vop2();
    cru_rk3588::route_dclk_vop1_to_hdmiphy1();
    if !phy_lock(&link) {
        if link.vic == 16 {
            return set(State::PhyNoLock);
        }
        link = LINK_1080P60;
        if !phy_lock(&link) {
            return set(State::PhyNoLock);
        }
    }
    let (w, h) = (link.t.hact as usize, link.t.vact as usize);
    // The window that scanned the buffers is off (top of this function), so
    // they may be cleared, or freed and taken again for a larger mode.
    if extend && !ext_buffers(w, h) {
        hdptx_rk3588::power_off_on(hdptx_rk3588::PHY1);
        return set(State::NoMemory);
    }
    // Step 7.
    let own = if extend {
        EXT_FRONT.store(0, Ordering::Release);
        Some(vop2_rk3588::OwnFb {
            phys: EXT_FB[0].load(Ordering::Acquire),
            width: w as u32,
            height: h as u32,
            stride: w as u32,
        })
    } else {
        None
    };
    match vop2_rk3588::hdmi1_window_on(&link.t, own) {
        Ok(_) => {}
        Err(vop2_rk3588::CloneErr::NoLivePlane) => return set(State::NoLivePlane),
        Err(vop2_rk3588::CloneErr::NoFreeWindow) => return set(State::NoWindow),
        Err(vop2_rk3588::CloneErr::Vp1Busy) => return set(State::Vp1Busy),
    }
    // Step 8.
    qp::enable_hdmi_regs_only_on(qp::TX1, link.vic, link.highbr);
    let _ = qp::scdc_force_tmds_on(qp::TX1, link.highbr);
    MODE_HZ.store(link.hz, Ordering::Release);
    MODE_WH.store(((w as u32) << 16) | (h as u32 & 0xffff), Ordering::Release);
    set(if extend { State::Extended } else { State::On })
}

/// Take the mirror down: VP1 clone off, HDMI1 interface off, HDPTX1 datapath
/// off, dclk_vop1 gated. HDMI0 is not touched.
pub fn off() -> State {
    vop2_rk3588::hdmi1_clone_off();
    hdptx_rk3588::power_off_on(hdptx_rk3588::PHY1);
    cru_rk3588::gate_dclk_vop1();
    set(State::Off)
}

/// Raw numbers for `hdmi1 status`: (PHY1 GRF status, dclk_vop1 mux, VP1 vcnt
/// sample a, sample b, DSP_IF_EN). Only call with TX1/PHY1 clocks on (after a
/// bring-up attempt that got past HPD).
pub fn diag() -> (u32, u32, u32, u32, u32) {
    let (a, b, die) = vop2_rk3588::hdmi1_vp1_probe();
    (
        hdptx_rk3588::grf_status_on(hdptx_rk3588::PHY1),
        cru_rk3588::dclk_vop1_mux(),
        a,
        b,
        die,
    )
}

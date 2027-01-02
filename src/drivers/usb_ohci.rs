//! RK3588 OHCI host driver — the front (black) USB2.0 Type-A ports.
//!
//! The black Type-A ports are EHCI+OHCI companion pairs (usb_host0 @
//! 0xFC80_0000/0xFC84_0000, usb_host1 @ 0xFC88_0000/0xFC8C_0000 — each
//! controller owns a 0x40000 window, per mainline rk3588-base.dtsi). HID mice
//! and keyboards are low/full-speed, so it is the OHCI companion that
//! enumerates them — the xHCI driver never sees these ports at all. Phase B
//! of `docs/superpowers/specs/2026-06-19-rk3588-usb2-ehci-ohci-phy-design.md`
//! (Phase A, the u2phy2/u2phy3 bring-up, is merged; EHCI for high-speed
//! devices on these ports is the deferred Phase C — until then the EHCI
//! block stays halted with CONFIGFLAG=0, which routes every port to this
//! OHCI companion by default).
//!
//! Register/descriptor model per OpenHCI 1.0a: HCCA + Endpoint/Transfer
//! Descriptors, polled (no interrupts), mirroring `usb_xhci.rs` patterns:
//! static aligned DMA structures (identity-mapped VA==PA), explicit cache
//! maintenance around every controller-shared structure, boot-protocol HID
//! enumeration decoded by `usb_hid` and injected via `virtio_input`, and the
//! same debounced hotplug scan (`usb_xhci::hotplug_decide`) per controller.

use crate::kernel::memory as kmem;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

// ── Operational registers (OpenHCI 1.0a §7) ─────────────────────────────────
mod reg {
    pub const HC_CONTROL: usize = 0x04;
    pub const HC_COMMAND_STATUS: usize = 0x08;
    pub const HC_INTERRUPT_STATUS: usize = 0x0C;
    pub const HC_HCCA: usize = 0x18;
    pub const HC_CONTROL_HEAD_ED: usize = 0x20;
    pub const HC_CONTROL_CURRENT_ED: usize = 0x24;
    pub const HC_BULK_HEAD_ED: usize = 0x28;
    pub const HC_FM_INTERVAL: usize = 0x34;
    pub const HC_PERIODIC_START: usize = 0x40;
    pub const HC_LS_THRESHOLD: usize = 0x44;
    pub const HC_RH_DESCRIPTOR_A: usize = 0x48;
    pub const HC_RH_STATUS: usize = 0x50;
    pub const HC_RH_PORT_STATUS: usize = 0x54; // + 4*(port-1)
}

// HcControl
const CTRL_CBSR_3TO1: u32 = 0x3; // control/bulk service ratio
const CTRL_PLE: u32 = 1 << 2; // periodic list enable
const CTRL_CLE: u32 = 1 << 4; // control list enable
const CTRL_HCFS_MASK: u32 = 0x3 << 6;
const CTRL_HCFS_OPERATIONAL: u32 = 0x2 << 6;
// HcCommandStatus
const CS_HCR: u32 = 1 << 0; // host controller reset
const CS_CLF: u32 = 1 << 1; // control list filled
                            // HcInterruptStatus (W1C)
const IS_WDH: u32 = 1 << 1; // writeback done head
                            // HcRhPortStatus — read
const RH_CCS: u32 = 1 << 0; // current connect status
const RH_PES: u32 = 1 << 1; // port enable status
const RH_PRS: u32 = 1 << 4; // port reset status (write: SetPortReset)
const RH_LSDA: u32 = 1 << 9; // low-speed device attached
const RH_PRSC: u32 = 1 << 20; // port reset status change (W1C)
                              // HcRhPortStatus — write
const RH_SET_PORT_POWER: u32 = 1 << 8;
// HcRhStatus — write
const RH_SET_GLOBAL_POWER: u32 = 1 << 16;

const FM_INTERVAL: u32 = 0x2EDF; // 12000 - 1 bit times per frame
const COMP_CC_NO_ERROR: u8 = 0;
const CC_DATA_UNDERRUN: u8 = 0x9; // short packet with bufferRounding — OK

// ── Pure-logic descriptor builders (mirror-tested in kernel_unit_tests) ─────

/// ED dword0: FA[6:0] | EN[10:7] | D[12:11] | S(13) | K(14) | F(15) | MPS[26:16].
/// `dir`: 0b00 = get from TD, 0b01 = OUT, 0b10 = IN.
pub fn ed_dword0(fa: u8, ep: u8, dir: u8, low_speed: bool, mps: u16) -> u32 {
    (fa as u32 & 0x7F)
        | ((ep as u32 & 0xF) << 7)
        | ((dir as u32 & 0x3) << 11)
        | ((low_speed as u32) << 13)
        | ((mps as u32 & 0x7FF) << 16)
}

/// General TD dword0: R(18) | DP[20:19] | DI[23:21] | T[25:24] | CC=0b1111.
/// `dp`: 0b00 = SETUP, 0b01 = OUT, 0b10 = IN. `toggle`: None = carry from ED,
/// Some(v) = force DATA0/DATA1. CC starts NotAccessed (0xF).
pub fn td_dword0(rounding: bool, dp: u8, toggle: Option<bool>) -> u32 {
    let t = match toggle {
        None => 0b00u32,
        Some(false) => 0b10,
        Some(true) => 0b11,
    };
    ((rounding as u32) << 18)
        | ((dp as u32 & 0x3) << 19)
        | (0x7 << 21) // DI=7: no interrupt delay needed (we poll)
        | (t << 24)
        | (0xF << 28)
}

/// Completion code from a retired TD's dword0 (bits [31:28]).
pub fn td_cc(dword0: u32) -> u8 {
    (dword0 >> 28) as u8
}

/// Bytes actually transferred for a retired TD: CBP==0 means the whole
/// buffer was used; otherwise CBP points at the next unfilled byte.
pub fn td_transferred(cbp_after: u32, buf_start: u32, len: usize) -> usize {
    if cbp_after == 0 {
        len
    } else {
        (cbp_after.saturating_sub(buf_start)) as usize
    }
}

// ── Static DMA structures (identity-mapped; cache-maintained) ───────────────

const MAX_CTRL: usize = 2; // host0 + host1 OHCI
                           // 2026-08-21: bumped 2 → 4, porting the xHCI lesson (usb_xhci.rs MAX_HID):
                           // combo keyboards commonly expose 3+ HID interfaces (boot keyboard + pointer
                           // + consumer/system-control); the Holtek 04D9:FC61 wired keyboard declares 3.
                           // MAX_HID=2 silently dropped the third interface, which on some devices
                           // carries the actual typing keys. 4 covers realistic
                           // keyboard+mouse+consumer+system.
const MAX_HID: usize = 4; // interrupt-IN endpoints per device (HID ifaces)

#[repr(C, align(256))]
struct Hcca {
    int_table: [u32; 32],
    frame_no: u16,
    pad1: u16,
    done_head: u32,
    reserved: [u8; 116],
}
const ZERO_HCCA: Hcca = Hcca {
    int_table: [0; 32],
    frame_no: 0,
    pad1: 0,
    done_head: 0,
    reserved: [0; 116],
};

#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct Ed {
    w: [u32; 4],
}
#[repr(C, align(16))]
#[derive(Copy, Clone)]
struct Td {
    w: [u32; 4],
}
const ZERO_ED: Ed = Ed { w: [0; 4] };
const ZERO_TD: Td = Td { w: [0; 4] };

#[repr(C, align(64))]
struct Buf256 {
    b: [u8; 256],
}
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct Buf64 {
    b: [u8; 64],
}

static mut HCCA: [Hcca; MAX_CTRL] = [ZERO_HCCA; MAX_CTRL];
static mut CTRL_ED: [Ed; MAX_CTRL] = [ZERO_ED; MAX_CTRL];
/// Control TDs: setup, data, status, tail dummy.
static mut CTRL_TDS: [[Td; 4]; MAX_CTRL] = [[ZERO_TD; 4]; MAX_CTRL];
static mut INT_EDS: [[Ed; MAX_HID]; MAX_CTRL] = [[ZERO_ED; MAX_HID]; MAX_CTRL];
/// Interrupt TDs per endpoint: active + tail dummy.
static mut INT_TDS: [[[Td; 2]; MAX_HID]; MAX_CTRL] = [[[ZERO_TD; 2]; MAX_HID]; MAX_CTRL];
static mut XFER: [Buf256; MAX_CTRL] = [Buf256 { b: [0; 256] }, Buf256 { b: [0; 256] }];
static mut SETUP_PKT: [Buf64; MAX_CTRL] = [Buf64 { b: [0; 64] }, Buf64 { b: [0; 64] }];
static mut INT_BUFS: [[Buf64; MAX_HID]; MAX_CTRL] = [[Buf64 { b: [0; 64] }; MAX_HID]; MAX_CTRL];

/// Per-endpoint polled state (mirrors the xHCI HidEp fields we need).
#[derive(Copy, Clone)]
struct OhciEp {
    is_mouse: bool,
    /// 2026-10-26: SET_PROTOCOL(boot) failed at enumeration — the device is
    /// in REPORT protocol, so service_ctrl applies the Report-ID fallback
    /// instead of assuming the 8-byte boot layout (same incident class as the
    /// xHCI path; see HidEp::report_proto).
    report_proto: bool,
    /// The fetched HID report descriptor declares at least one Report ID
    /// (usb_hid::descriptor_has_report_id): reports then carry a 1-byte ID
    /// prefix the fallback may strip.
    report_id: bool,
    rlen: u16,
    /// TD-arm generation parity: which of INT_TDS[..][ep][0/1] is the tail.
    armed: bool,
    prev: [u8; 8],
}

/// Per-controller device state.
struct Ohci {
    base: usize,
    /// Root port (1-based) the device is on.
    port: u8,
    low_speed: bool,
    eps: [Option<OhciEp>; MAX_HID],
}

static mut ACTIVE: [Option<Ohci>; MAX_CTRL] = [None, None];
/// Controller MMIO bases, fixed at init.
static mut BASES: [usize; MAX_CTRL] = [0; MAX_CTRL];
/// Started (reset + operational) controllers.
static mut STARTED: [bool; MAX_CTRL] = [false; MAX_CTRL];
static mut HOTPLUG_PENDING: [bool; MAX_CTRL] = [false; MAX_CTRL];
static mut HOTPLUG_RETRY_AT: [u64; MAX_CTRL] = [0; MAX_CTRL];
static mut HOTPLUG_NEXT_TICK: u64 = 0;
/// A device that enumerated cleanly but offers no HID interface (2026-12-07,
/// board: an EMeet webcam on a Type-A port, vid 0x328F). It is not a failed
/// enumeration, so the fail cooldown is the wrong tool: the scan re-enumerated
/// it every few seconds for as long as it stayed plugged in, resetting the
/// device and writing five console lines each time. The controller is left
/// alone until every port reads disconnected. BOARD-UNVERIFIED.
static mut NON_HID_PARKED: [bool; MAX_CTRL] = [false; MAX_CTRL];
/// Failed enumerations in a row per controller (2027-01-01, board: a device
/// that looped on "control timeout" made typing slow - each attempt blocks
/// the console core for over half a second).  After
/// `usb_enum_retry::TRIES` the scan waits for the unplug; the rule is
/// `usb_enum_retry`.  BOARD-UNVERIFIED.
static mut ENUM_FAILS: [crate::drivers::usb_enum_retry::Fails; MAX_CTRL] =
    [crate::drivers::usb_enum_retry::Fails::new(); MAX_CTRL];
// 2026-10-26: the fail cooldown is now shared with the xHCI driver
// (usb_xhci::hotplug_fail_cooldown_secs — 1 s during the first minute after
// boot, 4 s afterwards), so a boot-time miss on the front ports recovers
// quickly instead of parking the controller for 4 s.

static POLL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
static REPORTS: AtomicU64 = AtomicU64::new(0);
static ERRORS: AtomicU64 = AtomicU64::new(0);
static FIRST_REPORT_LOGGED: AtomicBool = AtomicBool::new(false);
// 2026-10-28 keyboard-delivery forensics: per-controller bitmask of interrupt
// EP slots that have EVER completed a TD, plus a count of completed non-mouse
// (keyboard-class) reports. The aggregate `ohci_reports` mixes mouse motion
// in, so a dead keyboard EP was indistinguishable from decodes producing no
// key diffs — the mask convicts "TD never completes" vs "decodes empty".
static EP_COMPLETE_MASK: [AtomicU32; MAX_CTRL] = [AtomicU32::new(0), AtomicU32::new(0)];
static KBD_REPORTS: AtomicU64 = AtomicU64::new(0);
// 2026-10-26 report-protocol keyboard fallback: reports dropped because the
// keyboard stayed in REPORT protocol (SET_PROTOCOL(boot) failed at
// enumeration) and its report is wider than the boot layout with no Report
// ID to strip (NKRO-bitmap class) — counted, logged once, never fed to the
// boot differ (mirrors the xHCI HID_REPORTPROTO_SKIPS path).
static REPORTPROTO_SKIPS: AtomicU64 = AtomicU64::new(0);
static FIRST_REPORTPROTO_LOGGED: AtomicBool = AtomicBool::new(false);
// 2026-09-25 black-port "enumerates but no keystrokes" diagnosis: both
// service_ctrl() failure branches used to be silent (ERRORS++ only), which
// made a permanently erroring interrupt path indistinguishable from an idle
// NAKing device on the serial log. Log the first few with endpoint/cc so a
// single on-board run shows WHICH failure mode is active.
static ERR_DETAIL_LOGGED: AtomicU32 = AtomicU32::new(0);
const ERR_DETAIL_LOG_MAX: u32 = 12;

/// Snapshot counters: `(hid_reports, transfer_errors, reportproto_skips)`.
pub fn stats() -> (u64, u64, u64) {
    (
        REPORTS.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
        REPORTPROTO_SKIPS.load(Ordering::Relaxed),
    )
}

/// Keyboard-delivery forensics (2026-10-28): per-controller EP-completion
/// masks and the completed keyboard-class report count, for `input status`.
pub fn kbd_forensics() -> (u32, u32, u64) {
    (
        EP_COMPLETE_MASK[0].load(Ordering::Relaxed),
        EP_COMPLETE_MASK[1].load(Ordering::Relaxed),
        KBD_REPORTS.load(Ordering::Relaxed),
    )
}

// ── MMIO / cache helpers (same discipline as usb_xhci) ──────────────────────

#[inline]
unsafe fn r32(a: usize) -> u32 {
    (a as *const u32).read_volatile()
}
#[inline]
unsafe fn w32(a: usize, v: u32) {
    (a as *mut u32).write_volatile(v);
}
fn flush<T>(p: *const T) {
    let s = p as usize;
    crate::arch::aarch64::flush_data_cache_range(s, s + core::mem::size_of::<T>());
}
fn udelay(us: u64) {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        for _ in 0..(us as usize).saturating_mul(200) {
            core::hint::spin_loop();
        }
    } else {
        crate::arch::aarch64::wait_cycles((f.saturating_mul(us) + 999_999) / 1_000_000);
    }
}

// ── Controller start ─────────────────────────────────────────────────────────

/// Reset the HC at `base` and bring it to Operational with our HCCA and an
/// empty schedule. Returns false if the controller does not respond.
unsafe fn start_controller(ci: usize, base: usize, uart: &mut crate::drivers::uart::Uart) -> bool {
    let rev = r32(base);
    if rev == 0 || rev == 0xFFFF_FFFF || (rev & 0xFF) < 0x10 {
        uart.write_line("  ohci: no controller (bad HcRevision)");
        return false;
    }

    // Software reset (HCR self-clears within ~10 µs), then we have 2 ms to
    // leave USBRESET state.
    w32(base + reg::HC_COMMAND_STATUS, CS_HCR);
    let mut n = 0;
    while r32(base + reg::HC_COMMAND_STATUS) & CS_HCR != 0 {
        n += 1;
        if n > 10_000 {
            uart.write_line("  ohci: HCR stuck");
            return false;
        }
        udelay(1);
    }

    // Empty schedule: HCCA interrupt table all zero, no control/bulk head yet.
    let hcca = core::ptr::addr_of_mut!(HCCA[ci]);
    for e in (*hcca).int_table.iter_mut() {
        *e = 0;
    }
    (*hcca).frame_no = 0;
    (*hcca).done_head = 0;
    flush(hcca);
    w32(base + reg::HC_HCCA, hcca as usize as u32);
    w32(base + reg::HC_CONTROL_HEAD_ED, 0);
    w32(base + reg::HC_BULK_HEAD_ED, 0);

    // Frame timing: FSLargestDataPacket = (fi - 210) * 6/7, per spec.
    let fsmps = ((FM_INTERVAL - 210) * 6 / 7) & 0x7FFF;
    w32(base + reg::HC_FM_INTERVAL, (fsmps << 16) | FM_INTERVAL);
    w32(base + reg::HC_PERIODIC_START, FM_INTERVAL * 9 / 10);
    w32(base + reg::HC_LS_THRESHOLD, 0x628);

    // Operational, periodic + control lists enabled.
    let c = r32(base + reg::HC_CONTROL) & !(CTRL_HCFS_MASK | 0x3F);
    w32(
        base + reg::HC_CONTROL,
        c | CTRL_HCFS_OPERATIONAL | CTRL_PLE | CTRL_CLE | CTRL_CBSR_3TO1,
    );

    // Root-hub power on (global + per-port; harmless where unswitched), then
    // wait POTPGT (RhDescA[31:24], units of 2 ms).
    let rha = r32(base + reg::HC_RH_DESCRIPTOR_A);
    let ports = (rha & 0xFF) as u8;
    w32(base + reg::HC_RH_STATUS, RH_SET_GLOBAL_POWER);
    for p in 0..ports {
        w32(
            base + reg::HC_RH_PORT_STATUS + 4 * p as usize,
            RH_SET_PORT_POWER,
        );
    }
    let potpgt = ((rha >> 24) & 0xFF) as u64;
    udelay(potpgt.max(10) * 2_000);

    uart.write(b"  ohci: operational, ports=");
    uart.write_dec(ports as u32);
    uart.write_line("");
    true
}

// ── Control transfers ────────────────────────────────────────────────────────

/// One polled control transfer on the device at `fa`. IN data lands in
/// XFER[ci]; OUT/no-data passes len 0. Returns bytes transferred, or None.
unsafe fn control(
    ci: usize,
    base: usize,
    fa: u8,
    low_speed: bool,
    mps0: u16,
    bm: u8,
    req: u8,
    val: u16,
    idx: u16,
    len: u16,
    uart: &mut crate::drivers::uart::Uart,
) -> Option<usize> {
    let dir_in = bm & 0x80 != 0;

    // Setup packet buffer.
    let sp = core::ptr::addr_of_mut!(SETUP_PKT[ci]);
    (*sp).b[0] = bm;
    (*sp).b[1] = req;
    (*sp).b[2] = val as u8;
    (*sp).b[3] = (val >> 8) as u8;
    (*sp).b[4] = idx as u8;
    (*sp).b[5] = (idx >> 8) as u8;
    (*sp).b[6] = len as u8;
    (*sp).b[7] = (len >> 8) as u8;
    flush(sp);

    let xfer = core::ptr::addr_of_mut!(XFER[ci]);
    if len > 0 {
        flush(xfer);
    }

    let tds = core::ptr::addr_of_mut!(CTRL_TDS[ci]);
    for t in (*tds).iter_mut() {
        *t = ZERO_TD;
    }
    let tds_base = tds as usize;
    let td_addr = move |i: usize| -> u32 { (tds_base + i * core::mem::size_of::<Td>()) as u32 };

    // TD chain: SETUP (DATA0) → [DATA (DATA1)] → STATUS (DATA1) → tail dummy.
    let mut n_tds = 0usize;
    (*tds)[n_tds] = Td {
        w: [
            td_dword0(false, 0b00, Some(false)),
            (*sp).b.as_ptr() as usize as u32,
            0,
            (*sp).b.as_ptr() as usize as u32 + 7,
        ],
    };
    n_tds += 1;
    if len > 0 {
        let bp = (*xfer).b.as_ptr() as usize as u32;
        (*tds)[n_tds] = Td {
            w: [
                td_dword0(true, if dir_in { 0b10 } else { 0b01 }, Some(true)),
                bp,
                0,
                bp + len as u32 - 1,
            ],
        };
        n_tds += 1;
    }
    // Status stage: opposite direction, always DATA1, zero-length.
    let status_dp = if len > 0 && dir_in { 0b01 } else { 0b10 };
    (*tds)[n_tds] = Td {
        w: [td_dword0(false, status_dp, Some(true)), 0, 0, 0],
    };
    n_tds += 1;
    // Link the chain; last real TD points at the tail dummy (index 3).
    for i in 0..n_tds {
        let next = if i + 1 < n_tds { i + 1 } else { 3 };
        (*tds)[i].w[2] = td_addr(next);
    }
    flush(tds);

    // ED: EP0, direction from TDs, halted/toggle state cleared.
    let ed = core::ptr::addr_of_mut!(CTRL_ED[ci]);
    (*ed).w[0] = ed_dword0(fa, 0, 0b00, low_speed, mps0);
    (*ed).w[1] = td_addr(3); // tail
    (*ed).w[2] = td_addr(0); // head
    (*ed).w[3] = 0;
    flush(ed);

    w32(base + reg::HC_CONTROL_HEAD_ED, ed as usize as u32);
    w32(base + reg::HC_CONTROL_CURRENT_ED, 0);
    w32(base + reg::HC_COMMAND_STATUS, CS_CLF);

    // Poll until the ED is drained (head == tail) or halted. Generous budget:
    // LS control transfers with retries can take tens of ms.
    let mut spins = 0u32;
    loop {
        flush(ed);
        let head = (*ed).w[2];
        if head & 1 != 0 {
            // Halted (STALL or error) — leave EP0 clean for the next call.
            ERRORS.fetch_add(1, Ordering::Relaxed);
            // Log WHICH request halted (2026-09-25): a stall on iface1's
            // SET_PROTOCOL(boot) on the Holtek 04D9:FC61 left the keyboard
            // in report protocol — indistinguishable from a stall on an
            // ignorable vendor-iface request without bm/req/idx.
            uart.write(b"  ohci: control halted bm=0x");
            uart.write_hex_u64(bm as u64);
            uart.write(b" req=0x");
            uart.write_hex_u64(req as u64);
            uart.write(b" idx=0x");
            uart.write_hex_u64(idx as u64);
            uart.write(b" len=");
            uart.write_dec(len as u32);
            uart.write_line("");
            return None;
        }
        if head & !0xFu32 == td_addr(3) {
            break; // all TDs retired
        }
        spins += 1;
        if spins > 500_000 {
            uart.write_line("  ohci: control timeout");
            control_timeout_dump(ci, base, n_tds, uart);
            return None;
        }
        udelay(1);
    }
    ack_done_head(ci, base);

    // CC of the status TD (and data TD short-packet accounting).
    flush(tds);
    let status_td = n_tds - 1;
    let cc = td_cc((*tds)[status_td].w[0]);
    if cc != COMP_CC_NO_ERROR {
        ERRORS.fetch_add(1, Ordering::Relaxed);
        uart.write(b"  ohci: control cc=");
        uart.write_dec(cc as u32);
        uart.write_line("");
        return None;
    }
    if len == 0 {
        return Some(0);
    }
    let data_cc = td_cc((*tds)[1].w[0]);
    if data_cc != COMP_CC_NO_ERROR && data_cc != CC_DATA_UNDERRUN {
        ERRORS.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    flush(xfer);
    let bp = (*xfer).b.as_ptr() as usize as u32;
    Some(td_transferred((*tds)[1].w[1], bp, len as usize))
}

/// A control transfer that neither retired nor halted (2027-01-01, board:
/// two keyboards/mice on the front ports looped on "control timeout" at
/// changing stages).  A device that does not answer HALTS the ED after three
/// tries (cc 5), so a timeout means something else: the controller stopped
/// serving the control list (state, frame counter, an error interrupt bit),
/// the port lost its enable, or the device NAKs without end.  One line of
/// registers and the TD completion codes tells these apart.  Then the ED is
/// taken out of the list: before this date it stayed linked with live TDs
/// and the next call rewrote it under a running controller.  BOARD-UNVERIFIED.
unsafe fn control_timeout_dump(
    ci: usize,
    base: usize,
    n_tds: usize,
    uart: &mut crate::drivers::uart::Uart,
) {
    let hex = |uart: &mut crate::drivers::uart::Uart, name: &[u8], v: u32| {
        uart.write(name);
        uart.write_hex_u64(u64::from(v));
    };
    // The frame number twice, 3 ms apart: equal = the controller stands still.
    let hcca = core::ptr::addr_of_mut!(HCCA[ci]);
    flush(hcca);
    let f0 = (*hcca).frame_no;
    udelay(3_000);
    flush(hcca);
    let f1 = (*hcca).frame_no;
    hex(uart, b"  ohci: timeout ctl=0x", r32(base + reg::HC_CONTROL));
    hex(uart, b" cmd=0x", r32(base + reg::HC_COMMAND_STATUS));
    hex(uart, b" ist=0x", r32(base + reg::HC_INTERRUPT_STATUS));
    hex(uart, b" cur=0x", r32(base + reg::HC_CONTROL_CURRENT_ED));
    hex(uart, b" frame=0x", u32::from(f0));
    hex(uart, b"->0x", u32::from(f1));
    uart.write_line("");
    let ports = (r32(base + reg::HC_RH_DESCRIPTOR_A) & 0xFF) as usize;
    for p in 0..ports.min(4) {
        hex(uart, b"  ohci: timeout port", p as u32 + 1);
        hex(uart, b" sc=0x", r32(base + reg::HC_RH_PORT_STATUS + 4 * p));
        uart.write_line("");
    }
    let ed = core::ptr::addr_of_mut!(CTRL_ED[ci]);
    let tds = core::ptr::addr_of_mut!(CTRL_TDS[ci]);
    flush(ed);
    flush(tds);
    hex(uart, b"  ohci: timeout ed0=0x", (*ed).w[0]);
    hex(uart, b" head=0x", (*ed).w[2]);
    hex(uart, b" td0=0x", tds as usize as u32);
    // Completion code and error count of each TD: cc 15 = never touched.
    for i in 0..n_tds {
        uart.write(b" cc");
        uart.write_dec(i as u32);
        uart.write(b"=");
        uart.write_dec(u32::from(td_cc((*tds)[i].w[0])));
        uart.write(b"/ec");
        uart.write_dec(((*tds)[i].w[0] >> 26) & 0x3);
    }
    uart.write_line("");

    // Unlink: sKip first, one frame for the controller to leave the ED, then
    // an empty control list.
    (*ed).w[0] |= 1 << 14;
    flush(ed);
    udelay(2_000);
    w32(base + reg::HC_CONTROL_HEAD_ED, 0);
    w32(base + reg::HC_CONTROL_CURRENT_ED, 0);
    ack_done_head(ci, base);
}

/// Acknowledge the writeback-done-head so the HC keeps retiring TDs.
unsafe fn ack_done_head(ci: usize, base: usize) {
    if r32(base + reg::HC_INTERRUPT_STATUS) & IS_WDH != 0 {
        let hcca = core::ptr::addr_of_mut!(HCCA[ci]);
        flush(hcca);
        (*hcca).done_head = 0;
        flush(hcca);
        w32(base + reg::HC_INTERRUPT_STATUS, IS_WDH);
    }
}

// ── Interrupt endpoints ──────────────────────────────────────────────────────

/// (Re-)arm the interrupt-IN TD for endpoint `k`. `first` forces DATA0;
/// afterwards the ED's toggle-carry sequences DATA0/DATA1 automatically.
unsafe fn arm_int_ep(ci: usize, k: usize, rlen: u16, first: bool) {
    let buf = core::ptr::addr_of_mut!(INT_BUFS[ci][k]);
    let p = (*buf).b.as_mut_ptr();
    crate::arch::aarch64::flush_data_cache_range(p as usize, p as usize + rlen as usize);

    let tds = core::ptr::addr_of_mut!(INT_TDS[ci][k]);
    (*tds)[0] = Td {
        w: [
            td_dword0(true, 0b10, if first { Some(false) } else { None }),
            p as usize as u32,
            core::ptr::addr_of!((*tds)[1]) as usize as u32,
            p as usize as u32 + rlen as u32 - 1,
        ],
    };
    (*tds)[1] = ZERO_TD;
    flush(tds);

    let ed = core::ptr::addr_of_mut!(INT_EDS[ci][k]);
    // Preserve the toggle-carry bit (dword2 bit1) across re-arms.
    let carry = if first { 0 } else { (*ed).w[2] & 0x2 };
    (*ed).w[1] = core::ptr::addr_of!((*tds)[1]) as usize as u32;
    (*ed).w[2] = (core::ptr::addr_of!((*tds)[0]) as usize as u32) | carry;
    flush(ed);
}

/// Build the periodic schedule: chain this device's interrupt EDs and point
/// every 8th HCCA slot at the chain (≈8 ms polling — the standard mouse/
/// keyboard bInterval; fancier binary-tree scheduling is YAGNI for HID).
unsafe fn install_periodic(ci: usize, base: usize, neps: usize) {
    let mut head = 0u32;
    for k in (0..neps).rev() {
        let ed = core::ptr::addr_of_mut!(INT_EDS[ci][k]);
        (*ed).w[3] = head;
        flush(ed);
        head = ed as usize as u32;
    }
    let hcca = core::ptr::addr_of_mut!(HCCA[ci]);
    for (i, e) in (*hcca).int_table.iter_mut().enumerate() {
        *e = if i % 8 == 0 { head } else { 0 };
    }
    flush(hcca);
    let _ = base;
}

// ── Enumeration (mirrors usb_xhci::start_and_enable_slot stages) ────────────

/// Enumerate the device on root port `port` of controller `ci` and configure
/// its HID interrupt endpoints. Returns true when at least one HID endpoint
/// is live.
unsafe fn enumerate(
    ci: usize,
    base: usize,
    port: u8,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    let pa = base + reg::HC_RH_PORT_STATUS + 4 * (port as usize - 1);

    // Port reset (10 ms per spec), wait for PRSC, then reset recovery.
    // 2026-10-26: verify PES (port actually enabled) after the reset — the
    // pre-fix code proceeded past a reset whose port never enabled, and every
    // control transfer then timed out against a dead port (one of the
    // boot-time "keyboard not recognized" intermittents on the front ports).
    // Retry the reset up to 3 times, mirroring Linux hub_port_reset and the
    // xHCI reset_connected_port retry.
    let mut sc: u32;
    let mut attempt = 0u32;
    loop {
        attempt += 1;
        w32(pa, RH_PRS);
        let mut n = 0;
        while r32(pa) & RH_PRSC == 0 {
            n += 1;
            if n > 500_000 {
                uart.write_line("  ohci: port reset timeout");
                return false;
            }
            udelay(1);
        }
        w32(pa, RH_PRSC); // ack the change bit
        udelay(50_000); // TRSTRCY + slack, same as the xHCI path
        sc = r32(pa);
        if sc & RH_PES != 0 {
            break;
        }
        if attempt >= 3 {
            uart.write(b"  ohci: port ");
            uart.write_dec(port as u32);
            uart.write_line(" never enabled after 3 resets");
            return false;
        }
        uart.write_line("  ohci: port not enabled after reset — retrying");
    }
    let low_speed = sc & RH_LSDA != 0;
    uart.write(b"  ohci: port ");
    uart.write_dec(port as u32);
    uart.write(b" reset done portsc=0x");
    uart.write_hex_u64(sc as u64);
    uart.write(b" ls=");
    uart.write_dec(low_speed as u32);
    uart.write_line("");

    let mps0: u16 = 8; // LS is always 8; FS HID is ≥8 and 8 works for stage 1

    // 1) Default address: first 8 bytes of the device descriptor.
    if control(ci, base, 0, low_speed, mps0, 0x80, 6, 0x0100, 0, 8, uart).is_none() {
        uart.write_line("  ohci: GET_DESCRIPTOR(8) @0 failed");
        return false;
    }
    let xfer = core::ptr::addr_of_mut!(XFER[ci]);
    let dev_mps0 = ((*xfer).b[7] as u16).max(8);

    // 2) SET_ADDRESS(1) + the spec-mandated 2 ms settle.
    if control(ci, base, 0, low_speed, mps0, 0x00, 5, 1, 0, 0, uart).is_none() {
        uart.write_line("  ohci: SET_ADDRESS failed");
        return false;
    }
    udelay(2_000);
    let fa = 1u8;

    // 3) Full device descriptor (vid/pid log), config header, full config.
    if control(
        ci, base, fa, low_speed, dev_mps0, 0x80, 6, 0x0100, 0, 18, uart,
    )
    .is_none()
    {
        uart.write_line("  ohci: GET_DESCRIPTOR(device) failed");
        return false;
    }
    uart.write(b"  ohci: device vid=0x");
    uart.write_hex_u64(((*xfer).b[8] as u64) | (((*xfer).b[9] as u64) << 8));
    uart.write(b" pid=0x");
    uart.write_hex_u64(((*xfer).b[10] as u64) | (((*xfer).b[11] as u64) << 8));
    uart.write_line("");
    // Interaction log (2026-12-09, UCF LOG-007): a device answered on the bus.
    crate::kernel::interaction_svc::usb_attach(
        "ohci",
        u16::from_le_bytes([(*xfer).b[8], (*xfer).b[9]]),
        u16::from_le_bytes([(*xfer).b[10], (*xfer).b[11]]),
    );

    if control(
        ci, base, fa, low_speed, dev_mps0, 0x80, 6, 0x0200, 0, 9, uart,
    )
    .is_none()
    {
        uart.write_line("  ohci: GET config(9) failed");
        return false;
    }
    let wtotal = ((*xfer).b[2] as u16) | (((*xfer).b[3] as u16) << 8);
    let cfg_val = (*xfer).b[5];
    let full = core::cmp::min(wtotal, 255);
    if control(
        ci, base, fa, low_speed, dev_mps0, 0x80, 6, 0x0200, 0, full, uart,
    )
    .is_none()
    {
        uart.write_line("  ohci: GET config(full) failed");
        return false;
    }
    // Snapshot the config descriptor before later control-INs reuse XFER.
    let mut cfg = [0u8; 256];
    for (dst, src) in cfg.iter_mut().zip((*xfer).b.iter()).take(full as usize) {
        *dst = *src;
    }

    // 4) SET_CONFIGURATION.
    if control(
        ci,
        base,
        fa,
        low_speed,
        dev_mps0,
        0x00,
        9,
        cfg_val as u16,
        0,
        0,
        uart,
    )
    .is_none()
    {
        uart.write_line("  ohci: SET_CONFIGURATION failed");
        return false;
    }
    uart.write_line("  ohci: SET_CONFIGURATION ok");

    // 5) HID interfaces → interrupt-IN endpoints (same helper as xHCI).
    let mut ifaces = [crate::drivers::usb_hid::InterfaceInfo {
        iface_num: 0,
        class: 0,
        subclass: 0,
        protocol: 0,
        ep_in_addr: 0,
        ep_in_interval: 0,
        ep_in_max_packet: 0,
    }; MAX_HID];
    let nif = crate::drivers::usb_hid::find_hid_interfaces(&cfg[..full as usize], &mut ifaces);
    if nif == 0 {
        uart.write_line("  ohci: no HID interface found");
        (*core::ptr::addr_of_mut!(NON_HID_PARKED))[ci] = true;
        if crate::drivers::usb_hid::config_has_interface_class(&cfg[..full as usize], 0x0E) {
            // A camera cannot stream at full speed (12 Mbit/s). Hand the
            // port to the paired EHCI, which re-enumerates it at High Speed
            // and keeps the port until the unplug (2026-12-07,
            // BOARD-UNVERIFIED). Without `usb-uvc` there is nobody to run it.
            #[cfg(all(feature = "usb-uvc", target_os = "none"))]
            {
                uart.write_line("  ohci: USB video device — switching this port to high speed");
                crate::drivers::usb_ehci::hw::take_over(base, uart);
                return false;
            }
        }
        uart.write_line("  ohci: device left alone until it is unplugged");
        return false;
    }

    let mut state = Ohci {
        base,
        port,
        low_speed,
        eps: [None; MAX_HID],
    };
    let mut stored = 0usize;
    for (k, f) in ifaces.iter().take(nif).enumerate() {
        uart.write(b"  ohci: HID iface=");
        uart.write_dec(f.iface_num as u32);
        uart.write(b" proto=");
        uart.write_dec(f.protocol as u32);
        uart.write(b" ep=0x");
        uart.write_hex_u64(f.ep_in_addr as u64);
        uart.write_line("");

        // Boot-capable interfaces: SET_PROTOCOL(boot); report descriptor
        // first, SET_IDLE only for boot ifaces (same STALL lessons as xHCI).
        // 2026-10-26: the SET_PROTOCOL result was silently discarded until
        // now — a keyboard that STALLed it (Holtek 04D9:FC61, the 2026-09-25
        // "enumerates but no keystrokes" diagnosis above) stayed in REPORT
        // protocol while service_ctrl decoded its reports as the boot layout:
        // zero keys until replug. control() rebuilds the control ED per
        // transfer, so a halted pipe self-clears and a plain retry is safe;
        // a second failure marks the interface report-protocol and the poll
        // path applies the Report-ID fallback instead of misdecoding.
        let mut report_proto = false;
        if f.subclass == 1
            && control(
                ci,
                base,
                fa,
                low_speed,
                dev_mps0,
                0x21,
                0x0B,
                0,
                f.iface_num as u16,
                0,
                uart,
            )
            .is_none()
            && control(
                ci,
                base,
                fa,
                low_speed,
                dev_mps0,
                0x21,
                0x0B,
                0,
                f.iface_num as u16,
                0,
                uart,
            )
            .is_none()
        {
            uart.write(b"  ohci: hid if");
            uart.write_dec(f.iface_num as u32);
            uart.write_line(" set-protocol boot failed - report protocol fallback");
            report_proto = true;
        }
        // Report-descriptor fetch: record whether it declares Report IDs —
        // the report-protocol fallback in service_ctrl may strip the 1-byte
        // ID prefix only then (2026-10-26).
        let mut report_id = false;
        if let Some(n) = control(
            ci,
            base,
            fa,
            low_speed,
            dev_mps0,
            0x81,
            6,
            0x2200,
            f.iface_num as u16,
            128,
            uart,
        ) {
            let xfer = core::ptr::addr_of!(XFER[ci]);
            let desc = core::slice::from_raw_parts(core::ptr::addr_of!((*xfer).b).cast::<u8>(), n);
            report_id = crate::drivers::usb_hid::descriptor_has_report_id(desc);
        }
        if f.subclass == 1 {
            let _ = control(
                ci,
                base,
                fa,
                low_speed,
                dev_mps0,
                0x21,
                0x0A,
                0,
                f.iface_num as u16,
                0,
                uart,
            );
        }

        // 2026-08-21: same tightening as the xHCI path (usb_xhci.rs) — the old
        // `protocol != 1 && mps <= 5` clause reclassified a protocol-0
        // keyboard with a compact (≤5-byte) interrupt-IN endpoint as a mouse.
        // Boot keyboards (proto 1) are keyboard regardless of mps; only a
        // proto-0 interface with a small report keeps the mouse heuristic,
        // everything else defaults to keyboard.
        let is_mouse = f.protocol == 2 || (f.protocol == 0 && f.ep_in_max_packet <= 5);
        let rlen = core::cmp::min(f.ep_in_max_packet.max(1), 16);

        // Interrupt-IN ED for this endpoint.
        let ed = core::ptr::addr_of_mut!(INT_EDS[ci][k]);
        (*ed).w[0] = ed_dword0(
            fa,
            f.ep_in_addr & 0x0F,
            0b10,
            low_speed,
            f.ep_in_max_packet.max(8),
        );
        (*ed).w[3] = 0;
        arm_int_ep(ci, k, rlen, true);

        state.eps[k] = Some(OhciEp {
            is_mouse,
            report_proto,
            report_id,
            rlen,
            armed: true,
            prev: [0u8; 8],
        });
        stored += 1;
    }
    if stored == 0 {
        uart.write_line("  ohci: no HID endpoint configured");
        return false;
    }
    install_periodic(ci, base, stored);
    (*core::ptr::addr_of_mut!(ACTIVE))[ci] = Some(state);
    uart.write_line("  ohci: HID online — periodic polling");
    true
}

// ── Public entry points ──────────────────────────────────────────────────────

/// Bring up the OHCI controller at `base` and enumerate a connected device if
/// one is present. Call once at boot per controller (host0, host1); hotplug
/// afterwards is handled by `poll()`.
pub fn start_and_enumerate(base: usize, uart: &mut crate::drivers::uart::Uart) {
    if !kmem::ENABLE_USB_DWC3 {
        return;
    }
    let ci = unsafe {
        let bases = &mut *core::ptr::addr_of_mut!(BASES);
        match bases.iter().position(|b| *b == base) {
            Some(i) => i,
            None => match bases.iter().position(|b| *b == 0) {
                Some(i) => {
                    bases[i] = base;
                    i
                }
                None => return,
            },
        }
    };
    unsafe {
        if (*core::ptr::addr_of!(ACTIVE))[ci].is_some() {
            uart.write_line("nexusai: ohci: HID already online on this controller — skipping");
            return;
        }
        uart.write_line("nexusai: ohci bring-up (front USB2.0 Type-A)");
        // Started by hand or at boot: the device has all its attempts again.
        (*core::ptr::addr_of_mut!(ENUM_FAILS))[ci].reset();
        if !start_controller(ci, base, uart) {
            return;
        }
        (*core::ptr::addr_of_mut!(STARTED))[ci] = true;
        // Device already plugged at boot?
        let ports = (r32(base + reg::HC_RH_DESCRIPTOR_A) & 0xFF) as u8;
        for p in 1..=ports {
            let sc = r32(base + reg::HC_RH_PORT_STATUS + 4 * (p as usize - 1));
            if sc & RH_CCS != 0 {
                enumerate(ci, base, p, uart);
                return;
            }
        }
        uart.write_line("  ohci: no device connected (hotplug scan active)");
    }
}

struct PollGuard;
impl PollGuard {
    fn try_acquire() -> Option<Self> {
        POLL_IN_PROGRESS
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
            .then_some(Self)
    }
}
impl Drop for PollGuard {
    fn drop(&mut self) {
        POLL_IN_PROGRESS.store(false, Ordering::Release);
    }
}

/// Non-blocking main-loop poll: service retired interrupt TDs on every active
/// controller (decode + inject + re-arm) and run the debounced hotplug scan.
pub fn poll() {
    if !kmem::ENABLE_USB_DWC3 {
        return;
    }
    let _guard = match PollGuard::try_acquire() {
        Some(g) => g,
        None => return,
    };
    unsafe {
        // The High Speed camera host (if one took a port over) is serviced
        // first: it collects one iTD per millisecond.
        #[cfg(all(feature = "usb-uvc", target_os = "none"))]
        crate::drivers::usb_ehci::hw::poll();
        hotplug_tick();
        for ci in 0..MAX_CTRL {
            service_ctrl(ci);
        }
    }
}

/// Check each armed interrupt ED of controller `ci` for a retired TD.
unsafe fn service_ctrl(ci: usize) {
    let st = match &mut (*core::ptr::addr_of_mut!(ACTIVE))[ci] {
        Some(s) => s,
        None => return,
    };
    let base = st.base;
    ack_done_head(ci, base);
    for k in 0..MAX_HID {
        let ep = match &mut st.eps[k] {
            Some(e) => e,
            None => continue,
        };
        let ed = core::ptr::addr_of_mut!(INT_EDS[ci][k]);
        flush(ed);
        let head = (*ed).w[2];
        if head & 1 != 0 {
            // Halted (babble/CRC storm) — reset toggle and re-arm clean.
            ERRORS.fetch_add(1, Ordering::Relaxed);
            if ERR_DETAIL_LOGGED.fetch_add(1, Ordering::Relaxed) < ERR_DETAIL_LOG_MAX {
                let mut u = crate::drivers::uart::Uart::new();
                u.write(b"  ohci: int ep");
                u.write_dec(k as u32);
                u.write_line(" ED halted — re-armed");
            }
            arm_int_ep(ci, k, ep.rlen, true);
            continue;
        }
        let tail = (*ed).w[1];
        if (head & !0xFu32) != tail {
            continue; // TD still owned by the HC (device NAKing = idle)
        }
        // TD retired: read report, decode, inject, re-arm.
        let tds = core::ptr::addr_of_mut!(INT_TDS[ci][k]);
        flush(tds);
        let cc = td_cc((*tds)[0].w[0]);
        let buf = core::ptr::addr_of_mut!(INT_BUFS[ci][k]);
        let p = (*buf).b.as_ptr() as usize as u32;
        // Per-slot completion tally (2026-10-28): the aggregate `ohci_reports`
        // cannot separate mouse motion from keyboard reports, and a keyboard
        // whose EP never completes a TD is indistinguishable from one whose
        // reports decode to no key diffs. `input status` prints this mask so
        // the board can convict "no TD completes" vs "completes but decodes
        // empty" in one reading.
        EP_COMPLETE_MASK[ci].fetch_or(1u32 << k, Ordering::Relaxed);
        if cc == COMP_CC_NO_ERROR || cc == CC_DATA_UNDERRUN {
            crate::arch::aarch64::flush_data_cache_range(p as usize, p as usize + ep.rlen as usize);
            let n = td_transferred((*tds)[0].w[1], p, ep.rlen as usize);
            if n > 0 {
                REPORTS.fetch_add(1, Ordering::Relaxed);
                if !FIRST_REPORT_LOGGED.swap(true, Ordering::AcqRel) {
                    // 2026-10-27 console-notices: one-time probe note through
                    // the status-note gate (log-only by default).
                    crate::kernel::console_log::status_note("nexusai: ohci hid report active");
                }
                let rbuf = &(*buf).b;
                if ep.is_mouse {
                    if let Some(m) = crate::drivers::usb_hid::decode_mouse_report(&rbuf[..n]) {
                        crate::drivers::virtio_input::inject_mouse(m.dx, m.dy, m.buttons);
                    }
                } else {
                    KBD_REPORTS.fetch_add(1, Ordering::Relaxed);
                    // 2026-10-26 report-protocol fallback (enumeration marked
                    // this interface report_proto when SET_PROTOCOL(boot)
                    // failed): strip the 1-byte Report-ID prefix when the
                    // descriptor declared IDs and the report is wider than
                    // the boot layout; a wider report with NO ID is the
                    // NKRO-bitmap class — count + log once and drop rather
                    // than decode bitmap bytes as phantom usages. Mirrors
                    // the xHCI poll_ctrl keyboard branch.
                    let mut rep = &rbuf[..n];
                    if ep.report_proto && n > 8 {
                        if ep.report_id {
                            rep = &rbuf[1..n];
                        } else {
                            REPORTPROTO_SKIPS.fetch_add(1, Ordering::Relaxed);
                            if !FIRST_REPORTPROTO_LOGGED.swap(true, Ordering::AcqRel) {
                                let mut u = crate::drivers::uart::Uart::new();
                                u.write_line("nexusai: ohci hid report-protocol keyboard, undecodable layout — reports dropped");
                            }
                            arm_int_ep(ci, k, ep.rlen, false);
                            continue;
                        }
                    }
                    let mut cur = [0u8; 8];
                    for j in 0..core::cmp::min(rep.len(), 8) {
                        cur[j] = rep[j];
                    }
                    let mut diffs: [crate::drivers::usb_hid::KeyDiff; 20] =
                        core::array::from_fn(|_| crate::drivers::usb_hid::KeyDiff {
                            code: 0,
                            pressed: false,
                        });
                    let cnt =
                        crate::drivers::usb_hid::diff_keyboard_report(&ep.prev, &cur, &mut diffs);
                    for d in diffs.iter().take(cnt) {
                        crate::drivers::virtio_input::inject_key(d.code, d.pressed);
                    }
                    ep.prev = cur;
                }
            }
        } else {
            ERRORS.fetch_add(1, Ordering::Relaxed);
            if ERR_DETAIL_LOGGED.fetch_add(1, Ordering::Relaxed) < ERR_DETAIL_LOG_MAX {
                let mut u = crate::drivers::uart::Uart::new();
                u.write(b"  ohci: int ep");
                u.write_dec(k as u32);
                u.write(b" TD cc=");
                u.write_dec(cc as u32);
                u.write_line("");
            }
        }
        arm_int_ep(ci, k, ep.rlen, false);
    }
}

/// Debounced connect/disconnect scan (~2 Hz), same decision logic as xHCI.
unsafe fn hotplug_tick() {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    if now < HOTPLUG_NEXT_TICK {
        return;
    }
    HOTPLUG_NEXT_TICK = now + f / 2;

    for ci in 0..MAX_CTRL {
        if !(*core::ptr::addr_of!(STARTED))[ci] {
            continue;
        }
        let base = (*core::ptr::addr_of!(BASES))[ci];
        let active = (*core::ptr::addr_of!(ACTIVE))[ci].is_some();
        let ports = (r32(base + reg::HC_RH_DESCRIPTOR_A) & 0xFF) as u8;
        let ccs = if active {
            let port = (*core::ptr::addr_of!(ACTIVE))[ci].as_ref().map(|s| s.port);
            match port {
                Some(p) => r32(base + reg::HC_RH_PORT_STATUS + 4 * (p as usize - 1)) & RH_CCS != 0,
                None => false,
            }
        } else {
            let mut any = false;
            for p in 1..=ports {
                if r32(base + reg::HC_RH_PORT_STATUS + 4 * (p as usize - 1)) & RH_CCS != 0 {
                    any = true;
                    break;
                }
            }
            any
        };
        if !active && (*core::ptr::addr_of!(NON_HID_PARKED))[ci] {
            // Wait for the unplug; `ccs` is "any port connected" here.
            if !ccs {
                (*core::ptr::addr_of_mut!(NON_HID_PARKED))[ci] = false;
                (*core::ptr::addr_of_mut!(HOTPLUG_PENDING))[ci] = false;
            }
            continue;
        }
        // A device that failed to enumerate `TRIES` times in a row: wait for
        // the unplug as well (`ccs` is "any port connected" while inactive).
        if !active {
            let fails = &mut (*core::ptr::addr_of_mut!(ENUM_FAILS))[ci];
            if !ccs {
                fails.reset();
            } else if fails.gave_up() {
                continue;
            }
        }
        let in_cooldown = now < (*core::ptr::addr_of!(HOTPLUG_RETRY_AT))[ci];
        let pending = &mut (*core::ptr::addr_of_mut!(HOTPLUG_PENDING))[ci];
        match crate::drivers::usb_xhci::hotplug_decide(active, ccs, pending, in_cooldown) {
            crate::drivers::usb_xhci::HotplugAction::None => {}
            crate::drivers::usb_xhci::HotplugAction::Disconnect => {
                (*core::ptr::addr_of_mut!(ACTIVE))[ci] = None;
                let mut u = crate::drivers::uart::Uart::new();
                u.write_line("nexusai: ohci hid disconnected — hotplug scan resumed");
                return;
            }
            crate::drivers::usb_xhci::HotplugAction::Connect => {
                let mut u = crate::drivers::uart::Uart::new();
                u.write_line("nexusai: ohci hotplug — device connected, enumerating");
                let mut done = false;
                for p in 1..=ports {
                    if r32(base + reg::HC_RH_PORT_STATUS + 4 * (p as usize - 1)) & RH_CCS != 0 {
                        done = enumerate(ci, base, p, &mut u);
                        break;
                    }
                }
                // A device without a HID interface is parked by `enumerate`
                // and is no failure.
                let parked = (*core::ptr::addr_of!(NON_HID_PARKED))[ci];
                let fails = &mut (*core::ptr::addr_of_mut!(ENUM_FAILS))[ci];
                if done || parked {
                    fails.reset();
                } else {
                    // 1 s during the first minute after boot (fast recovery
                    // for a boot-time miss), 4 s afterwards — shared helper
                    // (2026-10-26).  Not without end (2027-01-01).
                    use crate::drivers::usb_enum_retry::AfterFail;
                    let cooldown = crate::drivers::usb_xhci::hotplug_fail_cooldown_secs(now, f);
                    match fails.failed(cooldown) {
                        AfterFail::RetryIn(s) => {
                            (*core::ptr::addr_of_mut!(HOTPLUG_RETRY_AT))[ci] = now + f * s;
                        }
                        AfterFail::WaitForUnplug => {
                            u.write_line(
                                "nexusai: ohci: the device did not enumerate after 3 tries - not tried again until it is unplugged (or `input usb-start`)",
                            );
                        }
                    }
                }
                return;
            }
        }
    }
}

//! EHCI (USB 2.0 High Speed) host, for one job: a UVC camera on a Type-A port
//! of the RK3588 `usb_host0`/`usb_host1` EHCI+OHCI pairs.
//!
//! Why (2026-12-07, board): an EMeet webcam (vid 0x328F) on a Type-A port
//! enumerated on the OHCI companion at Full Speed and could never stream —
//! this kernel left every EHCI halted (CONFIGFLAG = 0), so each port routed
//! to OHCI, which only drives keyboards and mice.
//!
//! Scope, deliberately narrow so the board-proven HID path is untouched:
//!   * EHCI stays halted until OHCI enumerates a device that has a video
//!     interface and no HID interface. Only then does `hw::take_over` start
//!     the paired EHCI, set CONFIGFLAG (the port leaves OHCI), reset the
//!     port and enumerate the device at High Speed.
//!   * One device system-wide (the camera driver holds one stream anyway).
//!   * When the device is unplugged the EHCI is halted and CONFIGFLAG
//!     cleared again, so the port is back on OHCI for the next keyboard.
//!   * Control transfers on the asynchronous schedule (one QH, three qTDs),
//!     isochronous IN on the periodic schedule (a ring of `ITD_RING` iTDs,
//!     one per 1 ms frame, re-armed by `hw::poll`). No interrupt endpoints,
//!     no hubs, no split transactions, no bulk.
//!
//! Register and data-structure layout: EHCI specification 1.0, sections 2.3
//! (operational registers), 3.3 (iTD), 3.5 (qTD), 3.6 (QH), 4.2.2 (port
//! routing: ownership returns to EHCI by itself when the device disconnects).
//!
//! BOARD-UNVERIFIED. Nothing here has run on silicon.

// ── Pure helpers (host-tested) ──────────────────────────────────────────────

/// iTDs in the periodic ring = milliseconds of capture a late `poll` can
/// still recover (the frame list's 1024 entries repeat the ring).  64 until
/// 2026-12-10: 4K MJPEG over this path lost ~8 % of frames
/// (`ehci_lost_frames=91`, `resyncs=304` in 3637 frames, board) because a
/// 4K decode + draw (30-40 ms, 150+ ms in software) left the ring
/// unharvested for longer than 64 ms.  128 = +1.5 MiB of BSS.  Must divide
/// `FRAME_LIST_LEN`.
pub const ITD_RING: usize = 128;
/// Bytes reserved per microframe: 3 × 1024, the High Speed high-bandwidth
/// maximum.
pub const ITD_SLOT_BYTES: usize = 3072;
/// One iTD's buffer: 8 microframes, exactly 6 pages.
pub const ITD_BUF_BYTES: usize = 8 * ITD_SLOT_BYTES;
/// Frame list entries (USBCMD frame list size 0 = 1024).
pub const FRAME_LIST_LEN: usize = 1024;

pub const ITD_ACTIVE: u32 = 1 << 31;
const ITD_ERRORS: u32 = (1 << 30) | (1 << 29) | (1 << 28); // DBE, babble, XactErr

/// iTD transaction word (EHCI 3.3.2) for microframe `slot`, armed for an IN
/// of up to `len` bytes at `slot × ITD_SLOT_BYTES` into the iTD's buffer:
/// Active, length [27:16], page select [14:12], offset [11:0].
pub fn itd_txn(len: u16, slot: usize) -> u32 {
    let off = slot * ITD_SLOT_BYTES;
    ITD_ACTIVE
        | ((u32::from(len) & 0xFFF) << 16)
        | (((off >> 12) as u32 & 0x7) << 12)
        | (off as u32 & 0xFFF)
}

/// Outcome of one iTD transaction after its frame has passed.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Txn {
    /// Still Active: the controller never ran it.
    Pending,
    /// Data buffer error, babble or transaction error.
    Failed,
    /// Bytes received (the controller writes the actual IN length back).
    Data(usize),
}

pub fn itd_txn_result(w: u32) -> Txn {
    if w & ITD_ACTIVE != 0 {
        Txn::Pending
    } else if w & ITD_ERRORS != 0 {
        Txn::Failed
    } else {
        Txn::Data(((w >> 16) & 0xFFF) as usize)
    }
}

/// iTD buffer page pointer word `page` (0..=6) for a buffer at `buf`
/// (page-aligned, below 4 GiB). Page 0 carries endpoint and device address,
/// page 1 direction IN and the max packet size, page 2 Mult (EHCI 3.3.3).
/// `mps_raw` is the raw wMaxPacketSize: bits 12:11 are the additional
/// transactions per microframe.
pub fn itd_bufp(buf: u32, page: usize, addr: u8, ep: u8, mps_raw: u16) -> u32 {
    let ptr = buf.wrapping_add((page as u32) << 12) & !0xFFF;
    match page {
        0 => ptr | (u32::from(ep & 0xF) << 8) | u32::from(addr & 0x7F),
        1 => ptr | (1 << 11) | u32::from(mps_raw & 0x7FF),
        2 => ptr | (u32::from((mps_raw >> 11) & 0x3) + 1).min(3),
        3..=5 => ptr,
        _ => 0,
    }
}

/// Which microframes of a frame the endpoint is serviced in, from its
/// bInterval (period 2^(bInterval-1) microframes; 8 and longer = once).
pub fn uframe_mask(b_interval: u8) -> u8 {
    match b_interval {
        0 | 1 => 0xFF,
        2 => 0x55,
        3 => 0x11,
        _ => 0x01,
    }
}

/// Frames to collect: `next` is the first frame not yet collected, `cur`
/// the frame the controller is in now (both mod 1024). Returns
/// `(start, count, lost)`: the last `count` (at most `ring`) passed frames
/// start at `start`; `lost` older ones were overwritten in the ring.
pub fn harvest_window(next: u16, cur: u16, ring: u16) -> (u16, u16, u16) {
    let lag = cur.wrapping_sub(next) & 0x3FF;
    let count = lag.min(ring);
    (cur.wrapping_sub(count) & 0x3FF, count, lag - count)
}

/// The device's BOS descriptor set (USB 3.2 §9.6.2) carries a SuperSpeed
/// USB Device Capability (type 0x10, capability 0x03): it can run at 5 Gb/s
/// and only fell back to High Speed here (2026-12-10: tells a USB 2 camera
/// from a USB 3 one whose SuperSpeed link did not train, without a second
/// device to compare against).
pub fn bos_has_superspeed(bos: &[u8]) -> bool {
    let mut i = 0usize;
    // Skip the 5-byte BOS header, then walk the capability descriptors.
    if bos.len() < 5 || bos[1] != 0x0F {
        return false;
    }
    i += usize::from(bos[0]).max(5);
    while i + 3 <= bos.len() {
        let len = usize::from(bos[i]);
        if len < 3 {
            return false;
        }
        if bos[i + 1] == 0x10 && bos[i + 2] == 0x03 {
            return true;
        }
        i += len;
    }
    false
}

pub const PID_OUT: u32 = 0;
pub const PID_IN: u32 = 1;
pub const PID_SETUP: u32 = 2;
pub const QTD_ACTIVE: u32 = 1 << 7;
pub const QTD_HALTED: u32 = 1 << 6;
/// Halted, data buffer error, babble, transaction error, missed microframe.
pub const QTD_ERRORS: u32 = 0x7C;

/// qTD token (EHCI 3.5.3): Active, PID [9:8], CERR = 3 [11:10], total
/// bytes [30:16], data toggle [31].
pub fn qtd_token(pid: u32, len: u16, toggle: bool) -> u32 {
    QTD_ACTIVE
        | ((pid & 0x3) << 8)
        | (3 << 10)
        | ((u32::from(len) & 0x7FFF) << 16)
        | (u32::from(toggle) << 31)
}

/// QH endpoint characteristics (EHCI 3.6.2) for a High Speed control
/// endpoint 0: address [6:0], EPS = High [13:12], data toggle from the qTD
/// [14], head-of-reclamation [15], max packet [26:16].
pub fn qh_chars(addr: u8, mps: u16, head: bool) -> u32 {
    u32::from(addr & 0x7F)
        | (2 << 12)
        | (1 << 14)
        | (u32::from(head) << 15)
        | ((u32::from(mps) & 0x7FF) << 16)
}

/// The EHCI that shares a port with the OHCI at `ohci_base` (mainline
/// rk3588-base.dtsi: usb@fc800000 / usb@fc840000, usb@fc880000 /
/// usb@fc8c0000).
pub fn ehci_base_for_ohci(ohci_base: usize) -> Option<usize> {
    match ohci_base {
        0xFC84_0000 => Some(0xFC80_0000),
        0xFC8C_0000 => Some(0xFC88_0000),
        _ => None,
    }
}

// ── Hardware side ───────────────────────────────────────────────────────────

#[cfg(all(target_os = "none", feature = "usb-uvc"))]
pub mod hw {
    use super::*;
    use crate::drivers::uart::Uart;

    // Capability registers.
    const HCSPARAMS: usize = 0x04;
    const HCCPARAMS: usize = 0x08;
    // Operational registers (offset from base + CAPLENGTH).
    const USBCMD: usize = 0x00;
    const USBSTS: usize = 0x04;
    const USBINTR: usize = 0x08;
    const FRINDEX: usize = 0x0C;
    const CTRLDSSEGMENT: usize = 0x10;
    const PERIODICLISTBASE: usize = 0x14;
    const ASYNCLISTADDR: usize = 0x18;
    const CONFIGFLAG: usize = 0x40;
    const PORTSC: usize = 0x44;

    const CMD_RUN: u32 = 1 << 0;
    const CMD_HCRESET: u32 = 1 << 1;
    const CMD_PSE: u32 = 1 << 4;
    const CMD_ASE: u32 = 1 << 5;
    const CMD_ITC_8: u32 = 8 << 16;
    const STS_HALTED: u32 = 1 << 12;
    const STS_ASS: u32 = 1 << 15;

    const PORT_CCS: u32 = 1 << 0;
    const PORT_PED: u32 = 1 << 2;
    const PORT_RESET: u32 = 1 << 8;
    const PORT_POWER: u32 = 1 << 12;
    /// Write-1-to-clear change bits; masked out of every read-modify-write.
    const PORT_RW1C: u32 = (1 << 1) | (1 << 3) | (1 << 5);

    const LINK_T: u32 = 1;
    const LINK_QH: u32 = 1 << 1;

    #[repr(C, align(4096))]
    struct FrameList([u32; FRAME_LIST_LEN]);
    /// QH: 12 words + 5 extended buffer words (64-bit controllers) = 68 B.
    #[repr(C, align(64))]
    #[derive(Copy, Clone)]
    struct Qh([u32; 32]);
    /// qTD: 8 words + 5 extended = 52 B.
    #[repr(C, align(64))]
    #[derive(Copy, Clone)]
    struct Qtd([u32; 16]);
    /// iTD: 16 words + 7 extended = 92 B.
    #[repr(C, align(64))]
    #[derive(Copy, Clone)]
    struct Itd([u32; 32]);
    #[repr(C, align(4096))]
    #[derive(Copy, Clone)]
    struct ItdBuf([u8; ITD_BUF_BYTES]);
    #[repr(C, align(4096))]
    struct Page([u8; 4096]);

    static mut FRAME_LIST: FrameList = FrameList([LINK_T; FRAME_LIST_LEN]);
    static mut HEAD_QH: Qh = Qh([0; 32]);
    static mut CTRL_QH: Qh = Qh([0; 32]);
    static mut QTDS: [Qtd; 3] = [Qtd([0; 16]); 3];
    static mut ITDS: [Itd; ITD_RING] = [Itd([0; 32]); ITD_RING];
    static mut ITD_BUFS: [ItdBuf; ITD_RING] = [ItdBuf([0; ITD_BUF_BYTES]); ITD_RING];
    /// Data stage bounce buffer (one page, so a qTD needs one page pointer).
    static mut XFER: Page = Page([0; 4096]);
    static mut SETUP: Page = Page([0; 4096]);
    /// The configuration descriptor, kept while the camera is negotiated.
    static mut CFG: Page = Page([0; 4096]);

    #[derive(Copy, Clone, PartialEq, Eq)]
    enum Mode {
        /// Owns the port, runs nothing: the device was not High Speed, not
        /// a camera, or the negotiation failed. Held until unplug so OHCI
        /// does not find the same device again.
        Parked,
        Streaming,
    }

    struct Ehci {
        base: usize,
        op: usize,
        port: u8,
        mode: Mode,
        /// The endpoint last put in the schedule: what `unpark` restarts
        /// (2026-12-18). `None` after a mode switch that left the camera
        /// stopped at alt 0.
        last: Option<crate::drivers::usb_uvc::HostStream>,
        td_len: u16,
        uf_mask: u8,
        /// First frame (mod 1024) not yet collected.
        next_frame: u16,
        next_scan: u64,
        gone: u8,
    }

    static mut ACTIVE: Option<Ehci> = None;
    /// `poll` and `set_mode` exclude each other and themselves.
    static BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
    /// Frames lost to a late poll since boot (`ehci status`-style readout
    /// via `stats`).
    static mut LOST_FRAMES: u64 = 0;

    #[inline]
    unsafe fn r32(a: usize) -> u32 {
        (a as *const u32).read_volatile()
    }
    #[inline]
    unsafe fn w32(a: usize, v: u32) {
        (a as *mut u32).write_volatile(v);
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
    /// Make `len` bytes at `p` coherent with the controller (clean and
    /// invalidate): after our writes, and before reading what it wrote.
    unsafe fn sync<T>(p: *const T, len: usize) {
        crate::arch::aarch64::flush_data_cache_range(p as usize, p as usize + len);
    }
    fn phys<T>(p: *const T) -> u32 {
        p as usize as u32
    }

    /// Wait until `(reg & mask) == want`, at most `ms` milliseconds.
    unsafe fn wait_reg(a: usize, mask: u32, want: u32, ms: u32) -> bool {
        for _ in 0..ms * 20 {
            if r32(a) & mask == want {
                return true;
            }
            udelay(50);
        }
        r32(a) & mask == want
    }

    unsafe fn async_enable(op: usize, on: bool) {
        let c = r32(op + USBCMD);
        w32(op + USBCMD, if on { c | CMD_ASE } else { c & !CMD_ASE });
        wait_reg(op + USBSTS, STS_ASS, if on { STS_ASS } else { 0 }, 20);
    }

    /// One control transfer on endpoint 0 of the device the control QH
    /// addresses. Returns the data-stage byte count.
    unsafe fn control(
        op: usize,
        req_type: u8,
        req: u8,
        value: u16,
        index: u16,
        data: *mut u8,
        len: u16,
    ) -> Option<usize> {
        if len as usize > 4096 || (len > 0 && data.is_null()) {
            return None;
        }
        let is_in = req_type & 0x80 != 0;
        let setup = &mut (*core::ptr::addr_of_mut!(SETUP)).0;
        setup[0] = req_type;
        setup[1] = req;
        setup[2..4].copy_from_slice(&value.to_le_bytes());
        setup[4..6].copy_from_slice(&index.to_le_bytes());
        setup[6..8].copy_from_slice(&len.to_le_bytes());
        sync(setup.as_ptr(), 8);
        let xfer = &mut (*core::ptr::addr_of_mut!(XFER)).0;
        if len > 0 && !is_in {
            core::ptr::copy_nonoverlapping(data, xfer.as_mut_ptr(), len as usize);
        }
        sync(xfer.as_ptr(), 4096);

        let q = &mut *core::ptr::addr_of_mut!(QTDS);
        let (p0, p1, p2) = (
            phys(core::ptr::addr_of!(q[0])),
            phys(core::ptr::addr_of!(q[1])),
            phys(core::ptr::addr_of!(q[2])),
        );
        q[0].0 = [0; 16];
        q[0].0[0] = if len > 0 { p1 } else { p2 };
        q[0].0[1] = LINK_T;
        q[0].0[2] = qtd_token(PID_SETUP, 8, false);
        q[0].0[3] = phys(setup.as_ptr());
        q[1].0 = [0; 16];
        if len > 0 {
            q[1].0[0] = p2;
            // A short IN ends the data stage: go to the status stage.
            q[1].0[1] = p2;
            q[1].0[2] = qtd_token(if is_in { PID_IN } else { PID_OUT }, len, true);
            q[1].0[3] = phys(xfer.as_ptr());
        }
        q[2].0 = [0; 16];
        q[2].0[0] = LINK_T;
        q[2].0[1] = LINK_T;
        // Status stage: opposite direction to the data stage, IN when none.
        q[2].0[2] = qtd_token(if len > 0 && is_in { PID_OUT } else { PID_IN }, 0, true);
        sync(q.as_ptr(), core::mem::size_of::<[Qtd; 3]>());

        let qh = &mut (*core::ptr::addr_of_mut!(CTRL_QH)).0;
        qh[3] = 0; // current qTD
        qh[5] = LINK_T; // alternate next
        qh[6] = 0; // overlay token: not active, not halted
        qh[4] = p0; // next qTD: the controller picks the transfer up here
        sync(qh.as_ptr(), 128);

        // 2 s: a slow device's SET_CONFIGURATION can take hundreds of ms.
        let mut ok = false;
        for _ in 0..40_000u32 {
            sync(q.as_ptr(), core::mem::size_of::<[Qtd; 3]>());
            let (t0, t1, t2) = (q[0].0[2], q[1].0[2], q[2].0[2]);
            if (t0 | t2) & QTD_HALTED != 0 || (len > 0 && t1 & QTD_HALTED != 0) {
                break;
            }
            if t2 & QTD_ACTIVE == 0 {
                ok = t2 & QTD_ERRORS == 0;
                break;
            }
            udelay(50);
        }
        if !ok {
            // Take the QH's work away with the schedule stopped, so the
            // controller cannot be mid-way through a qTD we rewrite next.
            async_enable(op, false);
            qh[3] = 0;
            qh[4] = LINK_T;
            qh[5] = LINK_T;
            qh[6] = 0;
            sync(qh.as_ptr(), 128);
            async_enable(op, true);
            return None;
        }
        if len == 0 {
            return Some(0);
        }
        let left = ((q[1].0[2] >> 16) & 0x7FFF) as usize;
        let n = (len as usize).saturating_sub(left);
        if is_in {
            sync(xfer.as_ptr(), 4096);
            core::ptr::copy_nonoverlapping(xfer.as_ptr(), data, n);
        }
        Some(n)
    }

    struct Pipe {
        op: usize,
    }
    impl crate::drivers::usb_uvc::UvcHost for Pipe {
        fn control(
            &mut self,
            req_type: u8,
            req: u8,
            value: u16,
            index: u16,
            buf: *mut u8,
            len: u16,
        ) -> bool {
            unsafe { control(self.op, req_type, req, value, index, buf, len).is_some() }
        }
    }

    /// Halt the controller and give its port back to OHCI.
    unsafe fn shut_down(op: usize) {
        let fl = &mut (*core::ptr::addr_of_mut!(FRAME_LIST)).0;
        fl.fill(LINK_T);
        sync(fl.as_ptr(), FRAME_LIST_LEN * 4);
        w32(
            op + USBCMD,
            r32(op + USBCMD) & !(CMD_RUN | CMD_ASE | CMD_PSE),
        );
        wait_reg(op + USBSTS, STS_HALTED, STS_HALTED, 50);
        w32(op + CONFIGFLAG, 0);
    }

    /// Start the EHCI that shares a port with the OHCI at `ohci_base`, take
    /// the port, and bring a High Speed camera up on it. Called by OHCI when
    /// it has enumerated a video device it cannot use. Returns true when the
    /// camera is streaming. Whatever the outcome, once this function has set
    /// CONFIGFLAG the port stays with EHCI until the device is unplugged.
    pub fn take_over(ohci_base: usize, uart: &mut Uart) -> bool {
        unsafe {
            if (*core::ptr::addr_of!(ACTIVE)).is_some() {
                uart.write_line("  ehci: already serving a device — this one stays at full speed");
                return false;
            }
            let Some(base) = ehci_base_for_ohci(ohci_base) else {
                return false;
            };
            // Every structure the controller reads is addressed with 32 bits.
            let top =
                core::ptr::addr_of!(ITD_BUFS) as usize + core::mem::size_of::<[ItdBuf; ITD_RING]>();
            if top > u32::MAX as usize
                || core::ptr::addr_of!(FRAME_LIST) as usize > u32::MAX as usize
            {
                uart.write_line("  ehci: buffers above 4 GiB — not started");
                return false;
            }
            let cap = r32(base);
            if cap == 0 || cap == 0xFFFF_FFFF {
                uart.write_line("  ehci: controller not present");
                return false;
            }
            let op = base + (cap & 0xFF) as usize;
            let hcs = r32(base + HCSPARAMS);
            let nports = (hcs & 0xF) as u8;
            uart.write(b"  ehci: starting high-speed host at 0x");
            uart.write_hex_u64(base as u64);
            uart.write(b" ports=");
            uart.write_dec(u32::from(nports));
            uart.write_line("");

            // Halt, reset.
            w32(op + USBCMD, r32(op + USBCMD) & !CMD_RUN);
            wait_reg(op + USBSTS, STS_HALTED, STS_HALTED, 50);
            w32(op + USBCMD, CMD_HCRESET);
            if !wait_reg(op + USBCMD, CMD_HCRESET, 0, 250) {
                uart.write_line("  ehci: reset timeout");
                return false;
            }
            w32(op + USBINTR, 0);
            if r32(base + HCCPARAMS) & 1 != 0 {
                w32(op + CTRLDSSEGMENT, 0);
            }
            // Empty periodic schedule.
            let fl = &mut (*core::ptr::addr_of_mut!(FRAME_LIST)).0;
            fl.fill(LINK_T);
            sync(fl.as_ptr(), FRAME_LIST_LEN * 4);
            w32(op + PERIODICLISTBASE, phys(fl.as_ptr()));
            // Asynchronous ring: head (never runs) -> control QH -> head.
            let head = &mut (*core::ptr::addr_of_mut!(HEAD_QH)).0;
            let ctrl = &mut (*core::ptr::addr_of_mut!(CTRL_QH)).0;
            *head = [0; 32];
            *ctrl = [0; 32];
            head[0] = phys(ctrl.as_ptr()) | LINK_QH;
            head[1] = qh_chars(0, 64, true);
            head[2] = 1 << 30;
            head[4] = LINK_T;
            head[5] = LINK_T;
            head[6] = QTD_HALTED;
            ctrl[0] = phys(head.as_ptr()) | LINK_QH;
            ctrl[1] = qh_chars(0, 64, false);
            ctrl[2] = 1 << 30; // Mult = 1
            ctrl[4] = LINK_T;
            ctrl[5] = LINK_T;
            sync(head.as_ptr(), 128);
            sync(ctrl.as_ptr(), 128);
            w32(op + ASYNCLISTADDR, phys(head.as_ptr()));
            w32(op + USBCMD, CMD_ITC_8 | CMD_RUN);
            if !wait_reg(op + USBSTS, STS_HALTED, 0, 50) {
                uart.write_line("  ehci: did not start");
                return false;
            }
            w32(op + USBCMD, r32(op + USBCMD) | CMD_ASE | CMD_PSE);
            // Route every port to this controller. From here on the port is
            // ours until the device leaves.
            w32(op + CONFIGFLAG, 1);
            for p in 0..nports as usize {
                let a = op + PORTSC + 4 * p;
                w32(a, (r32(a) & !PORT_RW1C) | PORT_POWER);
            }
            udelay(100_000); // connect debounce (USB 2.0 TATTDB)

            let mut port = 0u8;
            for _ in 0..30 {
                for p in 0..nports {
                    if r32(op + PORTSC + 4 * p as usize) & PORT_CCS != 0 {
                        port = p + 1;
                        break;
                    }
                }
                if port != 0 {
                    break;
                }
                udelay(10_000);
            }
            if port == 0 {
                uart.write_line(
                    "  ehci: no device on the port after the switch — back to full speed",
                );
                shut_down(op);
                return false;
            }
            let mut st = Ehci {
                base,
                op,
                port,
                mode: Mode::Parked,
                last: None,
                td_len: 0,
                uf_mask: 0xFF,
                next_frame: 0,
                next_scan: 0,
                gone: 0,
            };
            let streaming = bring_up(&mut st, uart);
            if !streaming {
                uart.write_line("  ehci: device left alone until it is unplugged");
            }
            *core::ptr::addr_of_mut!(ACTIVE) = Some(st);
            streaming
        }
    }

    /// Port reset, enumeration, camera negotiation, isochronous start.
    unsafe fn bring_up(st: &mut Ehci, uart: &mut Uart) -> bool {
        let op = st.op;
        let a = op + PORTSC + 4 * (st.port as usize - 1);
        // Reset: 50 ms (USB 2.0 TDRSTR for a root port), then the
        // controller finishes the High Speed chirp within 2 ms.
        let sc = r32(a) & !PORT_RW1C;
        w32(a, (sc & !PORT_PED) | PORT_RESET);
        udelay(50_000);
        w32(a, r32(a) & !PORT_RW1C & !PORT_RESET);
        wait_reg(a, PORT_RESET, 0, 10);
        udelay(20_000); // reset recovery
        let sc = r32(a);
        uart.write(b"  ehci: port ");
        uart.write_dec(u32::from(st.port));
        uart.write(b" reset done portsc=0x");
        uart.write_hex_u64(u64::from(sc));
        uart.write_line("");
        if sc & PORT_PED == 0 {
            uart.write_line("  ehci: not a high-speed device");
            return false;
        }
        let ctrl = &mut (*core::ptr::addr_of_mut!(CTRL_QH)).0;
        let xfer = (*core::ptr::addr_of_mut!(CFG)).0.as_mut_ptr();
        if control(op, 0x80, 6, 0x0100, 0, xfer, 18) != Some(18) {
            uart.write_line("  ehci: GET_DESCRIPTOR(device) failed");
            return false;
        }
        let d = &(*core::ptr::addr_of!(CFG)).0;
        uart.write(b"  ehci: device vid=0x");
        uart.write_hex_u64(u64::from(u16::from_le_bytes([d[8], d[9]])));
        uart.write(b" pid=0x");
        uart.write_hex_u64(u64::from(u16::from_le_bytes([d[10], d[11]])));
        uart.write_line("");
        // Interaction log (2026-12-09, UCF LOG-007): a device answered on the bus.
        crate::kernel::interaction_svc::usb_attach(
            "ehci",
            u16::from_le_bytes([d[8], d[9]]),
            u16::from_le_bytes([d[10], d[11]]),
        );
        if control(op, 0x00, 5, 1, 0, core::ptr::null_mut(), 0).is_none() {
            uart.write_line("  ehci: SET_ADDRESS failed");
            return false;
        }
        udelay(10_000); // SET_ADDRESS recovery
        ctrl[1] = qh_chars(1, 64, false);
        sync(ctrl.as_ptr(), 128);
        // USB 3 or USB 2 device? (2026-12-10, "make the USB3 port work"):
        // a SuperSpeed-capable camera that lands here means the blue port's
        // 5 Gb/s link did not train; a USB 2 one can never use it.
        // Print the evidence, not only the verdict (2026-12-10: a failed BOS
        // read must not read as "USB 2 only").
        let bcd = u16::from_le_bytes([d[2], d[3]]);
        uart.write(b"  ehci: device bcdUSB=0x");
        uart.write_hex_u64(u64::from(bcd));
        if bcd >= 0x0201 {
            let got = control(op, 0x80, 6, 0x0F00, 0, xfer, 64);
            match got {
                None => uart.write_line(" BOS read FAILED - USB 3 capability unknown"),
                Some(n) => {
                    uart.write(b" BOS bytes=");
                    uart.write_dec(n as u32);
                    uart.write_line(if bos_has_superspeed(&d[..n.min(64)]) {
                        " -> USB 3 capable (SuperSpeed link not trained - running at USB 2)"
                    } else {
                        " -> no SuperSpeed capability: USB 2 only"
                    });
                }
            }
        } else {
            uart.write_line(" -> USB 2.0 device (no BOS): USB 2 only");
        }
        if control(op, 0x80, 6, 0x0200, 0, xfer, 9) != Some(9) {
            uart.write_line("  ehci: GET config(9) failed");
            return false;
        }
        let total = u16::from_le_bytes([d[2], d[3]]).min(4096);
        let cfg_val = d[5];
        let got = control(op, 0x80, 6, 0x0200, 0, xfer, total).unwrap_or(0);
        if got < 9 {
            uart.write_line("  ehci: GET config(full) failed");
            return false;
        }
        if control(op, 0x00, 9, u16::from(cfg_val), 0, core::ptr::null_mut(), 0).is_none() {
            uart.write_line("  ehci: SET_CONFIGURATION failed");
            return false;
        }
        uart.write_line("  ehci: SET_CONFIGURATION ok (high speed)");
        let cfg = core::slice::from_raw_parts(xfer as *const u8, got);
        let mut pipe = Pipe { op };
        let Some(s) = crate::drivers::usb_uvc::hw::claim_on_host(&mut pipe, st.port, cfg, uart)
        else {
            uart.write_line("  ehci: no usable camera stream on this device");
            return false;
        };

        start_stream(st, s);
        true
    }

    /// Arm the periodic schedule for `s`: frame f runs iTD[f % ITD_RING].
    unsafe fn start_stream(st: &mut Ehci, s: crate::drivers::usb_uvc::HostStream) {
        let op = st.op;
        st.last = Some(s);
        st.td_len = s.td_len.min(ITD_SLOT_BYTES as u16);
        st.uf_mask = uframe_mask(s.b_interval);
        let itds = &mut *core::ptr::addr_of_mut!(ITDS);
        let bufs = core::ptr::addr_of!(ITD_BUFS) as usize;
        for (j, itd) in itds.iter_mut().enumerate() {
            let buf = (bufs + j * ITD_BUF_BYTES) as u32;
            itd.0 = [0; 32];
            itd.0[0] = LINK_T;
            for k in 0..8 {
                if st.uf_mask & (1 << k) != 0 {
                    itd.0[1 + k] = itd_txn(st.td_len, k);
                }
                if k < 7 {
                    itd.0[9 + k] = itd_bufp(buf, k, 1, s.ep_addr, s.mps_raw);
                }
            }
        }
        sync(itds.as_ptr(), core::mem::size_of::<[Itd; ITD_RING]>());
        let fl = &mut (*core::ptr::addr_of_mut!(FRAME_LIST)).0;
        for (f, e) in fl.iter_mut().enumerate() {
            *e = phys(core::ptr::addr_of!(itds[f % ITD_RING]));
        }
        sync(fl.as_ptr(), FRAME_LIST_LEN * 4);
        st.next_frame = ((r32(op + FRINDEX) >> 3) & 0x3FF) as u16;
        st.mode = Mode::Streaming;
    }

    /// Take every iTD out of the periodic schedule and wait until the
    /// controller cannot be inside one any more.
    unsafe fn stop_stream(st: &mut Ehci) {
        let fl = &mut (*core::ptr::addr_of_mut!(FRAME_LIST)).0;
        fl.fill(LINK_T);
        sync(fl.as_ptr(), FRAME_LIST_LEN * 4);
        udelay(3_000); // two frames
        st.mode = Mode::Parked;
    }

    /// `camera usb <WxH> [fps] [fmt]` on the EHCI camera: stop servicing the
    /// endpoint, let the camera driver renegotiate over our control pipe,
    /// restart with the endpoint it returns. BOARD-UNVERIFIED.
    pub fn set_mode(
        w: u16,
        h: u16,
        fmt: Option<crate::drivers::usb_uvc::UvcFmt>,
    ) -> crate::drivers::usb_uvc::SetModeResult {
        use crate::drivers::usb_uvc::SetModeResult;
        // Not while `poll` is inside the schedule.
        if BUSY.swap(true, core::sync::atomic::Ordering::Acquire) {
            return SetModeResult::EndpointFailed;
        }
        let r = unsafe {
            match (*core::ptr::addr_of_mut!(ACTIVE)).as_mut() {
                None => SetModeResult::NoDevice,
                Some(st) => {
                    let mut uart = Uart::new();
                    stop_stream(st);
                    let mut pipe = Pipe { op: st.op };
                    match crate::drivers::usb_uvc::hw::host_set_mode(
                        &mut pipe, w, h, fmt, &mut uart,
                    ) {
                        Ok(s) => {
                            start_stream(st, s);
                            SetModeResult::Ok
                        }
                        Err((why, resume)) => {
                            match resume {
                                Some(s) => start_stream(st, s),
                                None => st.last = None,
                            }
                            why
                        }
                    }
                }
            }
        };
        BUSY.store(false, core::sync::atomic::Ordering::Release);
        r
    }

    /// Take an unread camera's endpoint out of the periodic schedule
    /// (`usb_uvc::hw::park_idle`, 2026-12-18): no transaction, no harvest.
    /// The device keeps its alternate setting, so `unpark` needs no
    /// negotiation. BOARD-UNVERIFIED.
    pub fn park() -> bool {
        if BUSY.swap(true, core::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let r = unsafe {
            match (*core::ptr::addr_of_mut!(ACTIVE)).as_mut() {
                Some(st) if st.mode == Mode::Streaming => {
                    stop_stream(st);
                    true
                }
                _ => false,
            }
        };
        BUSY.store(false, core::sync::atomic::Ordering::Release);
        r
    }

    /// Put the endpoint `park` took out back in the schedule.
    pub fn unpark() -> bool {
        if BUSY.swap(true, core::sync::atomic::Ordering::Acquire) {
            return false;
        }
        let r = unsafe {
            match (*core::ptr::addr_of_mut!(ACTIVE)).as_mut() {
                Some(st) if st.mode == Mode::Streaming => true,
                Some(st) => match st.last {
                    Some(s) => {
                        start_stream(st, s);
                        true
                    }
                    None => false,
                },
                None => false,
            }
        };
        BUSY.store(false, core::sync::atomic::Ordering::Release);
        r
    }

    /// Collect the frames that have passed, hand their payloads to the
    /// camera driver and re-arm their iTDs.
    unsafe fn harvest(st: &mut Ehci) {
        let cur = ((r32(st.op + FRINDEX) >> 3) & 0x3FF) as u16;
        let (start, count, lost) = harvest_window(st.next_frame, cur, ITD_RING as u16);
        if count == 0 {
            return;
        }
        *core::ptr::addr_of_mut!(LOST_FRAMES) += u64::from(lost);
        let itds = &mut *core::ptr::addr_of_mut!(ITDS);
        let bufs = core::ptr::addr_of!(ITD_BUFS) as usize;
        for i in 0..count {
            let f = (start.wrapping_add(i) & 0x3FF) as usize;
            let j = f % ITD_RING;
            let itd = &mut itds[j];
            sync(itd.0.as_ptr(), 128);
            for k in 0..8 {
                if st.uf_mask & (1 << k) == 0 {
                    continue;
                }
                match itd_txn_result(itd.0[1 + k]) {
                    Txn::Pending => {}
                    Txn::Failed => crate::drivers::usb_uvc::hw::host_feed(None),
                    Txn::Data(n) => {
                        let n = n.min(st.td_len as usize);
                        let p = (bufs + j * ITD_BUF_BYTES + k * ITD_SLOT_BYTES) as *const u8;
                        if n > 0 {
                            sync(p, n);
                        }
                        crate::drivers::usb_uvc::hw::host_feed(Some(core::slice::from_raw_parts(
                            p, n,
                        )));
                    }
                }
                itd.0[1 + k] = itd_txn(st.td_len, k);
            }
            sync(itd.0.as_ptr(), 128);
        }
        st.next_frame = cur;
    }

    /// Main-loop service: collect camera data and watch for the unplug.
    pub fn poll() {
        // Reached from both USB pumps (`usb_xhci::poll` and
        // `usb_ohci::poll`): some camera wait loops run only the first.
        if BUSY.swap(true, core::sync::atomic::Ordering::Acquire) {
            return;
        }
        poll_inner();
        BUSY.store(false, core::sync::atomic::Ordering::Release);
    }

    fn poll_inner() {
        unsafe {
            let Some(st) = (*core::ptr::addr_of_mut!(ACTIVE)).as_mut() else {
                return;
            };
            if st.mode == Mode::Streaming {
                harvest(st);
            }
            let f = crate::arch::aarch64::counter_frequency_hz();
            let now = crate::arch::aarch64::counter_value();
            if f == 0 || now < st.next_scan {
                return;
            }
            st.next_scan = now + f / 2;
            let sc = r32(st.op + PORTSC + 4 * (st.port as usize - 1));
            if sc & PORT_CCS != 0 {
                st.gone = 0;
                return;
            }
            // Two scans in a row, like the xHCI and OHCI hotplug scans.
            st.gone += 1;
            if st.gone < 2 {
                return;
            }
            let op = st.op;
            crate::drivers::usb_uvc::hw::host_gone();
            shut_down(op);
            *core::ptr::addr_of_mut!(ACTIVE) = None;
            Uart::new().write_line(
                "nexusai: ehci: device unplugged — port returned to the full-speed controller",
            );
        }
    }

    /// (controller base or 0, streaming, frames lost to late polls).
    pub fn stats() -> (usize, bool, u64) {
        unsafe {
            let lost = *core::ptr::addr_of!(LOST_FRAMES);
            match (*core::ptr::addr_of!(ACTIVE)).as_ref() {
                Some(s) => (s.base, s.mode == Mode::Streaming, lost),
                None => (0, false, lost),
            }
        }
    }
}

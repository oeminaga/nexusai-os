//! DWC3 device-mode ("gadget") vocabulary for the RK3588 usbdrd3 OTG0
//! controller (2026-11-16, USB MTP board transport plan 3 Task 5; feature
//! `usb-mtp`).  Pure leaf, host-tested in `tests/dwc3_gadget_proto_tests.rs`;
//! `usb_dwc3_gadget.rs` does the MMIO and DMA around it.
//!
//! QEMU has no DWC3, so everything that can be pinned without silicon lives
//! here: register offsets and bits, TRB and event encodings, the endpoint
//! command parameters, the bulk packet bookkeeping and the EP0 three-stage
//! control state machine.
//!
//! Sources: Synopsys DesignWare Cores SuperSpeed USB 3.0 Controller Databook
//! (device-mode chapters: "Device Registers" — DCFG/DCTL/DEVTEN/DSTS/DALEPENA
//! and DEPCMDPARn/DEPCMDn; "Global Registers" — GEVNTADR/GEVNTSIZ/GEVNTCOUNT;
//! "Event Buffer" — the 32-bit event formats; "Transfer Request Block";
//! "Physical Endpoint Commands"; "Control Transfer Programming Model").
//! Every constant is cross-checked 2026-11-16 against Linux
//! `drivers/usb/dwc3/core.h` (register map, DWC3_DCFG_*, DWC3_DCTL_*,
//! DWC3_DEVTEN_*, DWC3_DSTS_*, DWC3_DEPCMD_*, DWC3_TRB_*, DWC3_DEPEVT_*,
//! DWC3_DEVICE_EVENT_*) and `drivers/usb/dwc3/gadget.h` (DWC3_DEPCFG_*,
//! DWC3_DEPXFERCFG_*) and the parameter construction of
//! `dwc3_gadget_set_ep_config` (gadget.c) and the EP0 flow of `ep0.c`.

extern crate alloc;
use alloc::vec::Vec;

// ── Global registers (offsets from the controller base, databook "Global
// Registers"; Linux core.h DWC3_GCTL / DWC3_GEVNT*(0)) ─────────────────────
pub const GCTL: usize = 0xC110;
pub const GUCTL1: usize = 0xC11C;
pub const GUSB2PHYCFG0: usize = 0xC200;
pub const GUSB3PIPECTL0: usize = 0xC2C0;
/// Event buffer 0 (the only one used: one interrupter, polled).
pub const GEVNTADRLO: usize = 0xC400;
pub const GEVNTADRHI: usize = 0xC404;
pub const GEVNTSIZ: usize = 0xC408;
pub const GEVNTCOUNT: usize = 0xC40C;

/// GCTL.PRTCAPDIR [13:12] (Linux DWC3_GCTL_PRTCAPDIR: 1 host, 2 device).
pub const GCTL_PRTCAP_MASK: u32 = 3 << 12;
pub const GCTL_PRTCAP_DEVICE: u32 = 2 << 12;
pub const GCTL_CORESOFTRESET: u32 = 1 << 11;
/// GUSB2PHYCFG / GUSB3PIPECTL PHYSOFTRST (bit 31).
pub const PHYSOFTRST: u32 = 1 << 31;
pub const GUSB2PHYCFG_PHYIF: u32 = 1 << 3;
pub const GUSB2PHYCFG_SUSPHY: u32 = 1 << 6;
pub const GUSB2PHYCFG_ENBLSLPM: u32 = 1 << 8;
pub const GUSB2PHYCFG_USBTRDTIM_MASK: u32 = 0xF << 10;
pub const GUSB2PHYCFG_USBTRDTIM_16BIT: u32 = 0x5 << 10;
pub const GUSB2PHYCFG_U2_FREECLK_EXISTS: u32 = 1 << 30;
pub const GUCTL1_TX_IPGAP_LINECHECK_DIS: u32 = 1 << 28;
/// GEVNTSIZ.EVNTINTRPTMASK (bit 31): the buffer is polled, never IRQ'd.
pub const GEVNTSIZ_INTMASK: u32 = 1 << 31;
/// GEVNTCOUNT.EVNTCOUNT is bytes, a multiple of 4 (Linux GEVNTCOUNT_MASK).
pub const GEVNTCOUNT_MASK: u32 = 0xFFFC;
/// One 4 KiB event buffer = 1024 four-byte events.
pub const EVENT_BUF_BYTES: usize = 4096;

// ── Device registers (databook "Device Registers"; Linux core.h) ──────────
pub const DCFG: usize = 0xC700;
pub const DCTL: usize = 0xC704;
pub const DEVTEN: usize = 0xC708;
pub const DSTS: usize = 0xC70C;
pub const DALEPENA: usize = 0xC720;

/// DCFG.DEVSPD [2:0]: 0 = high speed (Linux DWC3_DCFG_HIGHSPEED).
pub const DCFG_SPEED_MASK: u32 = 7;
pub const DCFG_SPEED_HS: u32 = 0;
/// DCFG.DEVADDR [9:3].
pub const DCFG_DEVADDR_MASK: u32 = 0x7F << 3;

pub const DCTL_RUN_STOP: u32 = 1 << 31;
pub const DCTL_CSFTRST: u32 = 1 << 30;

pub const DEVTEN_DISCONNECT: u32 = 1 << 0;
pub const DEVTEN_USBRST: u32 = 1 << 1;
pub const DEVTEN_CONNECTDONE: u32 = 1 << 2;

/// DSTS.DEVCTRLHLT (bit 22): the core halted after RUN_STOP was cleared.
pub const DSTS_DEVCTRLHLT: u32 = 1 << 22;
/// DSTS.CONNECTSPD [2:0].
pub const DSTS_CONNECTSPD: u32 = 7;

/// DCFG with DEVADDR = `addr` (SET_ADDRESS is applied at the SETUP stage;
/// the core holds the old address until the status stage completes —
/// Linux `dwc3_ep0_set_address`).
#[must_use]
pub const fn dcfg_with_addr(dcfg: u32, addr: u8) -> u32 {
    (dcfg & !DCFG_DEVADDR_MASK) | (((addr as u32) & 0x7F) << 3)
}

/// DCFG for a fresh start: high speed, address 0, other fields kept.
#[must_use]
pub const fn dcfg_high_speed(dcfg: u32) -> u32 {
    (dcfg & !(DCFG_SPEED_MASK | DCFG_DEVADDR_MASK)) | DCFG_SPEED_HS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkSpeed {
    High,
    Full,
    /// Low speed (2) or SuperSpeed (4/5): impossible for a DCFG=HS device on
    /// a U2-only port; the driver treats it as high speed and logs it.
    Unsupported(u8),
}

/// Connected speed from DSTS (Linux DWC3_DSTS_HIGHSPEED 0, FULLSPEED 1; the
/// databook's FULLSPEED1 = 3 is a 48 MHz-PHY full-speed link).
#[must_use]
pub const fn link_speed(dsts: u32) -> LinkSpeed {
    match dsts & DSTS_CONNECTSPD {
        0 => LinkSpeed::High,
        1 | 3 => LinkSpeed::Full,
        s => LinkSpeed::Unsupported(s as u8),
    }
}

/// Bulk wMaxPacketSize for the link (USB 2.0 §5.8.3: 512 HS, 64 FS).
#[must_use]
pub const fn bulk_mps(s: LinkSpeed) -> u16 {
    match s {
        LinkSpeed::Full => 64,
        _ => 512,
    }
}

// ── Physical endpoint commands (databook "Physical Endpoint Commands";
// Linux DWC3_DEP_BASE(n) = 0xC800 + 0x10 n, DWC3_DEPCMD_*) ─────────────────
#[must_use]
pub const fn depcmdpar2(phys: u8) -> usize {
    0xC800 + 0x10 * phys as usize
}
#[must_use]
pub const fn depcmdpar1(phys: u8) -> usize {
    depcmdpar2(phys) + 4
}
#[must_use]
pub const fn depcmdpar0(phys: u8) -> usize {
    depcmdpar2(phys) + 8
}
#[must_use]
pub const fn depcmd(phys: u8) -> usize {
    depcmdpar2(phys) + 0xC
}

pub const CMD_SETEPCONFIG: u32 = 1;
pub const CMD_SETTRANSFRESOURCE: u32 = 2;
pub const CMD_SETSTALL: u32 = 4;
pub const CMD_CLEARSTALL: u32 = 5;
pub const CMD_STARTTRANSFER: u32 = 6;
pub const CMD_ENDTRANSFER: u32 = 8;
pub const CMD_DEPSTARTCFG: u32 = 9;
/// DEPCMD.CMDIOC (bit 8): raise a command-complete event.
pub const CMDIOC: u32 = 1 << 8;
pub const CMDACT: u32 = 1 << 10;
/// DEPCMD.HIPRI_FORCERM (bit 11), EndTransfer: force resource removal.
pub const HIPRI_FORCERM: u32 = 1 << 11;

/// DEPCMD.COMMANDPARAM [31:16] (resource index for DEPSTARTCFG/ENDTRANSFER).
#[must_use]
pub const fn depcmd_param(x: u32) -> u32 {
    x << 16
}
/// DEPCMD.CMDSTATUS [15:12] after CMDACT cleared (0 = success).
#[must_use]
pub const fn depcmd_status(reg: u32) -> u32 {
    (reg >> 12) & 0xF
}
/// The transfer resource index a STARTTRANSFER was given, [22:16].
#[must_use]
pub const fn depcmd_rsc_idx(reg: u32) -> u32 {
    (reg >> 16) & 0x7F
}

// ── DEPCFG / DEPXFERCFG parameters (Linux gadget.h DWC3_DEPCFG_*) ─────────
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpType {
    Control = 0,
    Isoc = 1,
    Bulk = 2,
    Interrupt = 3,
}

pub const DEPCFG_ACTION_MODIFY: u32 = 2 << 30;
pub const DEPCFG_XFER_COMPLETE_EN: u32 = 1 << 8;
pub const DEPCFG_XFER_IN_PROGRESS_EN: u32 = 1 << 9;
pub const DEPCFG_XFER_NOT_READY_EN: u32 = 1 << 10;

/// `[param0, param1, param2]` of SETEPCONFIG for physical endpoint `phys`,
/// ACTION_INIT, built exactly as Linux `dwc3_gadget_set_ep_config` does at
/// high/full speed (no burst, no streams): EP_TYPE [2:1], MAX_PACKET_SIZE
/// [13:3], FIFO_NUMBER [21:17] = phys >> 1 for IN; XferComplete for control,
/// XferNotReady for EP0 and isoc, XferInProgress for every non-control,
/// bInterval_m1 [23:16] capped at 13, EP_NUMBER [29:25] = phys.
#[must_use]
pub fn ep_config_params(phys: u8, kind: EpType, mps: u16, interval: u8) -> [u32; 3] {
    let mut p0 = ((kind as u32) & 3) << 1 | (u32::from(mps) & 0x7FF) << 3;
    if phys & 1 == 1 {
        p0 |= (u32::from(phys >> 1) & 0x1F) << 17;
    }
    let mut p1 = 0;
    if kind == EpType::Control {
        p1 |= DEPCFG_XFER_COMPLETE_EN;
    }
    if phys <= 1 || kind == EpType::Isoc {
        p1 |= DEPCFG_XFER_NOT_READY_EN;
    }
    if kind != EpType::Control {
        p1 |= DEPCFG_XFER_IN_PROGRESS_EN;
    }
    p1 |= (u32::from(phys) & 0x1F) << 25;
    if interval > 0 {
        p1 |= u32::from((interval - 1).min(13)) << 16;
    }
    [p0, p1, 0]
}

/// The same parameters as ACTION_MODIFY (Linux re-configures EP0 with the
/// connected speed's packet size on ConnectDone).
#[must_use]
pub const fn ep_config_modify(p: [u32; 3]) -> [u32; 3] {
    [p[0] | DEPCFG_ACTION_MODIFY, p[1], p[2]]
}

/// SETTRANSFRESOURCE: one transfer resource (DWC3_DEPXFERCFG_NUM_XFER_RES(1)).
#[must_use]
pub const fn xfer_resource_params() -> [u32; 3] {
    [1, 0, 0]
}

// ── Transfer Request Block (databook "Transfer Request Block"; Linux
// struct dwc3_trb, DWC3_TRB_CTRL_*, DWC3_TRBCTL_*) ─────────────────────────
#[repr(C, align(16))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Trb {
    pub bpl: u32,
    pub bph: u32,
    pub size: u32,
    pub ctrl: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrbKind {
    Normal = 1,
    Setup = 2,
    Status2 = 3,
    Status3 = 4,
    Data = 5,
}

pub const TRB_HWO: u32 = 1 << 0;
pub const TRB_LST: u32 = 1 << 1;
/// ISP_IMI: an OUT transfer ends on a short packet (Linux sets it on every
/// EP0 TRB and on OUT TRBs).
pub const TRB_ISP: u32 = 1 << 10;
pub const TRB_IOC: u32 = 1 << 11;
/// BUFSIZ [23:0].
pub const TRB_SIZE_MASK: u32 = 0x00FF_FFFF;

/// One TRB owned by hardware (HWO) for `len` bytes at `addr`.  The caller
/// ORs `TRB_ISP` into OUT TRBs.
#[must_use]
pub const fn trb(addr: u64, len: u32, kind: TrbKind, last: bool, ioc: bool) -> Trb {
    let mut ctrl = TRB_HWO | ((kind as u32) & 0x3F) << 4;
    if last {
        ctrl |= TRB_LST;
    }
    if ioc {
        ctrl |= TRB_IOC;
    }
    Trb {
        bpl: addr as u32,
        bph: (addr >> 32) as u32,
        size: len & TRB_SIZE_MASK,
        ctrl,
    }
}

/// Bytes NOT transferred, from a completed TRB's size word.
#[must_use]
pub const fn trb_remaining(size: u32) -> u32 {
    size & TRB_SIZE_MASK
}
/// TRBSTS [31:28] of a completed TRB (0 OK, 1 missed isoc, 2 setup pending).
#[must_use]
pub const fn trb_status(size: u32) -> u32 {
    size >> 28
}

// ── Events (databook "Event Buffer"; Linux DWC3_EVENT_TYPE_*,
// DWC3_DEVICE_EVENT_*, struct dwc3_event_depevt) ───────────────────────────
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EpEvent {
    XferComplete = 1,
    XferInProgress = 2,
    XferNotReady = 3,
    CmdComplete = 7,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Disconnect,
    Reset,
    ConnectDone,
    LinkChange,
    /// Endpoint event: `status` = DEPEVT [15:12].
    Ep {
        phys: u8,
        kind: EpEvent,
        status: u8,
    },
    Other(u32),
}

/// XferNotReady status (DEPEVT_STATUS_CONTROL_PHASE): the host is in the
/// data (1) or status (2) stage of a control transfer.
pub const CTRL_PHASE_DATA: u8 = 1;
pub const CTRL_PHASE_STATUS: u8 = 2;
/// XferComplete status bit: the transfer ended on a short packet.
pub const DEPEVT_STATUS_SHORT: u8 = 1 << 1;

/// Decode one event-buffer word.  Bit 0 set = non-endpoint event, whose
/// [7:1] type 0 is a device event with its code in [11:8]; bit 0 clear =
/// endpoint event: phys [5:1], type [9:6], status [15:12].
#[must_use]
pub const fn decode(raw: u32) -> Event {
    if raw & 1 == 1 {
        if (raw >> 1) & 0x7F != 0 {
            return Event::Other(raw);
        }
        return match (raw >> 8) & 0xF {
            0 => Event::Disconnect,
            1 => Event::Reset,
            2 => Event::ConnectDone,
            3 => Event::LinkChange,
            _ => Event::Other(raw),
        };
    }
    let phys = ((raw >> 1) & 0x1F) as u8;
    let status = ((raw >> 12) & 0xF) as u8;
    let kind = match (raw >> 6) & 0xF {
        1 => EpEvent::XferComplete,
        2 => EpEvent::XferInProgress,
        3 => EpEvent::XferNotReady,
        7 => EpEvent::CmdComplete,
        _ => return Event::Other(raw),
    };
    Event::Ep { phys, kind, status }
}

/// Physical endpoint index: 2 * number + IN (USB 0x81 = phys 3).
#[must_use]
pub const fn phys(ep: u8, dir_in: bool) -> u8 {
    2 * (ep & 0x0F) + dir_in as u8
}
/// Physical index of a USB endpoint address (bit 7 = IN).
#[must_use]
pub const fn phys_of_addr(addr: u8) -> u8 {
    phys(addr & 0x0F, addr & 0x80 != 0)
}

/// Event-buffer read position after consuming `n` bytes (wraps at 4 KiB).
#[must_use]
pub const fn next_lpos(lpos: usize, n: usize) -> usize {
    (lpos + n) % EVENT_BUF_BYTES
}
/// Pending event bytes from GEVNTCOUNT.
#[must_use]
pub const fn gevntcount_pending(reg: u32) -> usize {
    (reg & GEVNTCOUNT_MASK) as usize
}

// ── Session vs USB reset ───────────────────────────────────────────────────

/// Does a USB bus reset end the live export session?  (2026-11-16
/// final-review Important 1, a plan defect: "USB reset while a session is
/// live" ended EVERY session on the first reset of enumeration — a clinician
/// who signed in, then plugged in the PC, got an empty device.)  Only a reset
/// of a link that was CONFIGURED when the reset arrived ends it: that is a
/// PC that was using the transport re-enumerating.  The enumeration resets
/// of a fresh plug arrive unconfigured and leave a session started before
/// the plug (headless `usb share start`, or the window) running.
#[must_use]
pub fn reset_ends_session(was_configured: bool, session_live: bool) -> bool {
    was_configured && session_live
}

// ── Bulk bookkeeping ───────────────────────────────────────────────────────

/// Split `received` bytes of one completed bulk-OUT TRB of `requested` bytes
/// into the `(offset, len)` USB packets `mtp_bulk::OutAssembler` expects (its
/// short-packet rule is per packet).  A TRB that ended early (`received <
/// requested`) ended on a short packet; when `received` is an exact multiple
/// of `mps` that short packet was a ZLP, emitted as a trailing `(received,
/// 0)`.  A full TRB implies nothing about the transfer's end.
#[must_use]
pub fn out_packets(received: usize, requested: usize, mps: usize) -> Vec<(usize, usize)> {
    let mut v = Vec::new();
    if mps == 0 {
        return v;
    }
    let mut off = 0;
    while off < received {
        let n = (received - off).min(mps);
        v.push((off, n));
        off += n;
    }
    if received < requested && received.is_multiple_of(mps) {
        v.push((received, 0));
    }
    v
}

/// Sums the `next_in` chunks of one bulk-IN transfer (the transport reports
/// `end_of_transfer` but not the total, Task 4 finding b) so the driver can
/// apply `mtp_bulk::needs_zlp(total, mps)` at its end.
#[derive(Default)]
pub struct InTransfer {
    total: u64,
}

impl InTransfer {
    #[must_use]
    pub const fn new() -> Self {
        Self { total: 0 }
    }
    /// One chunk of `n` bytes; `Some(total)` when it ended the transfer.
    pub fn chunk(&mut self, n: usize, end: bool) -> Option<u64> {
        self.total += n as u64;
        if end {
            let t = self.total;
            self.total = 0;
            Some(t)
        } else {
            None
        }
    }
    /// A cancel / reset abandoned the transfer.
    pub fn reset(&mut self) {
        self.total = 0;
    }
}

// ── EP0 control state machine (databook "Control Transfer Programming
// Model"; Linux ep0.c dwc3_ep0_xfer_complete / dwc3_ep0_xfernotready) ──────

/// What the decoded SETUP asks of EP0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ep0Plan {
    /// Two-stage: status IN.
    NoData,
    /// Three-stage, `len` reply bytes to the host (`len <= wlength`).
    In {
        len: u32,
        wlength: u16,
    },
    /// Three-stage, `wlength` bytes from the host.
    Out {
        wlength: u16,
    },
    Stall,
}

/// What the driver must do next on EP0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ep0Do {
    Nothing,
    /// Start the SETUP TRB on phys 0 (8 bytes).
    ArmSetup,
    /// The SETUP TRB completed: read the 8 bytes and call `setup`.
    DecodeSetup,
    /// Start a DATA TRB (`len` 0 = the ZLP ending a short IN data stage).
    StartData {
        phys: u8,
        len: u32,
    },
    /// The OUT data stage completed: act on the bytes, then call `out_done`.
    OutReceived,
    /// Start the STATUS TRB once the host asked for it (XferNotReady).
    StartStatus {
        phys: u8,
        kind: TrbKind,
    },
    /// SETSTALL on phys 0, then `armed()` (the core clears an EP0 stall on
    /// the next SETUP — Linux `dwc3_ep0_stall_and_restart`).
    StallRestart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum St {
    /// Waiting for the setup TRB (armed).
    Setup,
    /// Setup completed, decision pending.
    Decide,
    DataIn {
        zlp: bool,
    },
    DataOut,
    /// Waiting for the host's status-stage XferNotReady.
    WaitStatus {
        phys: u8,
        kind: TrbKind,
    },
    Status {
        phys: u8,
    },
}

const EP0_MPS: u32 = 64;

pub struct Ep0Machine {
    st: St,
    /// A status-stage XferNotReady seen before we expected it.
    latched: Option<u8>,
}

impl Default for Ep0Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Ep0Machine {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            st: St::Setup,
            latched: None,
        }
    }

    /// Back to waiting for a SETUP; the caller arms the setup TRB.
    pub fn armed(&mut self) -> Ep0Do {
        self.st = St::Setup;
        self.latched = None;
        Ep0Do::ArmSetup
    }

    /// True while only the SETUP TRB is outstanding (no control transfer
    /// in progress) — a USB reset then needs no EP0 restart.
    #[must_use]
    pub fn waiting_setup(&self) -> bool {
        self.st == St::Setup
    }

    /// USB reset / disconnect.
    pub fn reset(&mut self) {
        self.st = St::Setup;
        self.latched = None;
    }

    fn wait_status(&mut self, phys: u8, kind: TrbKind) -> Ep0Do {
        if self.latched == Some(phys) {
            self.latched = None;
            self.st = St::Status { phys };
            return Ep0Do::StartStatus { phys, kind };
        }
        self.st = St::WaitStatus { phys, kind };
        Ep0Do::Nothing
    }

    /// The decoded SETUP (only valid after `DecodeSetup`).
    pub fn setup(&mut self, plan: Ep0Plan) -> Ep0Do {
        if self.st != St::Decide {
            return Ep0Do::Nothing;
        }
        match plan {
            Ep0Plan::NoData => self.wait_status(1, TrbKind::Status2),
            Ep0Plan::In { len, wlength } => {
                let zlp = len > 0 && len < u32::from(wlength) && len.is_multiple_of(EP0_MPS);
                self.st = St::DataIn { zlp };
                Ep0Do::StartData { phys: 1, len }
            }
            Ep0Plan::Out { wlength } => {
                self.st = St::DataOut;
                // An OUT TRB's size must be a multiple of the packet size.
                let len = u32::from(wlength).div_ceil(EP0_MPS) * EP0_MPS;
                Ep0Do::StartData { phys: 0, len }
            }
            Ep0Plan::Stall => {
                self.st = St::Setup;
                self.latched = None;
                Ep0Do::StallRestart
            }
        }
    }

    /// The OUT data stage was handled: on to the status IN stage.
    pub fn out_done(&mut self) -> Ep0Do {
        if self.st != St::DataOut {
            return Ep0Do::Nothing;
        }
        self.wait_status(1, TrbKind::Status3)
    }

    /// XferComplete on EP0 phys `phys`.
    pub fn xfer_complete(&mut self, phys: u8) -> Ep0Do {
        match (self.st, phys) {
            (St::Setup, 0) => {
                self.st = St::Decide;
                Ep0Do::DecodeSetup
            }
            (St::DataIn { zlp: true }, 1) => {
                self.st = St::DataIn { zlp: false };
                Ep0Do::StartData { phys: 1, len: 0 }
            }
            (St::DataIn { zlp: false }, 1) => self.wait_status(0, TrbKind::Status3),
            (St::DataOut, 0) => Ep0Do::OutReceived,
            (St::Status { phys: p }, q) if p == q => self.armed(),
            _ => Ep0Do::Nothing,
        }
    }

    /// XferNotReady on EP0 phys `phys` with control phase `phase`.
    pub fn not_ready(&mut self, phys: u8, phase: u8) -> Ep0Do {
        match phase {
            CTRL_PHASE_STATUS => match self.st {
                St::WaitStatus { phys: p, kind } if p == phys => {
                    self.st = St::Status { phys };
                    Ep0Do::StartStatus { phys, kind }
                }
                St::Status { .. } => Ep0Do::Nothing,
                _ => {
                    self.latched = Some(phys);
                    Ep0Do::Nothing
                }
            },
            CTRL_PHASE_DATA => match self.st {
                // The host runs the data stage in the other direction.
                St::DataIn { .. } if phys != 1 => self.setup_stall(),
                St::DataOut if phys != 0 => self.setup_stall(),
                _ => Ep0Do::Nothing,
            },
            _ => Ep0Do::Nothing,
        }
    }

    fn setup_stall(&mut self) -> Ep0Do {
        self.st = St::Setup;
        self.latched = None;
        Ep0Do::StallRestart
    }
}

//! DWC3 device mode on the Orange Pi 5B usbdrd3 OTG0 controller: the board
//! enumerates on a PC as the NexusAI MTP device (2026-11-16, USB MTP board
//! transport plan 3 Task 5; features `usb-mtp` + `board-orangepi-5b`).
//! BOARD-ONLY: QEMU has no DWC3; the register vocabulary, TRB/event formats
//! and the EP0 three-stage machine are host-tested in `dwc3_gadget_proto`.
//!
//! Build gate (plan ruling R4): `start` is a no-op unless the image was built
//! with `NEXUSAI_USB_GADGET=1` (build.rs → `NEXUSAI_USB_GADGET_ENABLED`); the
//! gate is removed after board gate G2, not before.
//!
//! Life cycle: `usb_role_svc` calls `start` on `Act::StartGadget` (OTG0 xHCI
//! already released, VBUS off, the FUSB302 saw the PC's Rp) and `stop` on
//! `Act::StopGadget`.  `poll` runs from the top of `usb_xhci::poll()` and
//! from `svc::service_pump`, next to the role tick, so every USB pump —
//! including the GUI-parked `virtio_input::poll_all*` loops — drives it.
//!
//! Endpoints (Synopsys databook, "Device Programming Model"): EP0 control
//! (phys 0/1), 0x01 bulk OUT (phys 2, one 16 KiB TRB kept armed), 0x81 bulk
//! IN (phys 3, one <= 64 KiB `next_in` chunk per TRB, ZLP when
//! `mtp_bulk::needs_zlp`), 0x82 interrupt IN (phys 5, one queued event).
//! Every transfer is a single LST|IOC TRB, so each completion is one
//! XferComplete and the next transfer is a new STARTTRANSFER.
//!
//! DMA: the event buffer, TRBs and data buffers are kernel statics — the
//! same allocation path `usb_xhci` uses for its rings (identity-mapped, the
//! RK3588 kernel image sits below 4 GiB; `start` refuses otherwise) — with
//! the same maintenance: clean+invalidate (`flush_data_cache_range`) before
//! the controller reads, invalidate before the CPU reads what it wrote.
//! Each TRB owns a 64-byte cache line so maintaining one never touches
//! another endpoint's.
//!
//! Function (2026-11-21, USB read-only drive plan Task 6): `start` reads
//! `usb_export::transport()` once — mass storage (`usb_msc_transport`, bulk
//! pair only, default) or MTP (`usb_mtp_transport`, bulk pair + interrupt
//! event endpoint) — and that function's descriptors, EP0 class requests
//! and bulk transport serve the whole run.  A changed setting applies at
//! the next start (`usb share transport` is refused during a session).
//! Mass storage differs from MTP on the wire in three places: no ZLP after
//! a data phase (a BOT host would read it as the CSW), halts per endpoint
//! (`usb_msc_transport::stalls`; BOT §6.7 stalls one direction), and the
//! Bulk-Only Mass Storage Reset class request (BOT §5.3.4, halts kept until
//! the host's ClearFeature).
//!
//! Locks: `G` (this driver) → the transport → `usb_export`.  Session
//! end (`usb_export::stop` + transport `reset`) always runs after `G` is
//! dropped, never inside a `usb_export` call (Task 4 finding a).  Core 0
//! only (both pump sites are core-0 paths).

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use spin::Mutex;

use crate::drivers::dwc3_gadget_proto::{self as p, Ep0Do, Ep0Plan, EpEvent, EpType, Event};
use crate::drivers::uart::Uart;
use crate::drivers::usb2phy_rk3588 as phy;
use crate::drivers::usb_gadget_desc::{self as desc, Ep0, Function, Identity, Speed};
use crate::kernel::memory::RK3588_USB3_OTG0_BASE;
use crate::kernel::usb_export_rules::{EndReason, Transport};
use crate::kernel::{mtp_bulk, usb_export, usb_msc_transport as msc, usb_mtp_transport as tx};

/// `NEXUSAI_USB_GADGET=1` at build time (ruling R4: default off).
pub const BUILD_ENABLED: bool = option_env!("NEXUSAI_USB_GADGET_ENABLED").is_some();

const BASE: usize = RK3588_USB3_OTG0_BASE;
/// Constraints: SHA-256 over the kernel's device identifier — no accessor
/// returns a per-device identifier today (2026-11-16: attestation,
/// device_identity and mgmt_api expose none), so the documented fallback.
const SERIAL: &str = "0000000000000000";

const PH_OUT: u8 = 2;
const PH_IN: u8 = 3;
const PH_INT: u8 = 5;
const OUT_LEN: usize = 16 * 1024;
const IN_LEN: usize = 64 * 1024;
const EP0_LEN: usize = 512;
const INT_LEN: usize = 64;

// ── DMA statics ─────────────────────────────────────────────────────────────
#[repr(C, align(4096))]
struct EvtBuf([u8; p::EVENT_BUF_BYTES]);
#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct TrbLine(p::Trb);
#[repr(C, align(64))]
struct Buf<const N: usize>([u8; N]);

static mut EVT: EvtBuf = EvtBuf([0; p::EVENT_BUF_BYTES]);
/// One TRB per physical endpoint 0..=5 (phys 4, EP2 OUT, unused).
static mut TRBS: [TrbLine; 6] = [TrbLine(p::Trb {
    bpl: 0,
    bph: 0,
    size: 0,
    ctrl: 0,
}); 6];
static mut EP0_BUF: Buf<EP0_LEN> = Buf([0; EP0_LEN]);
static mut OUT_BUF: Buf<OUT_LEN> = Buf([0; OUT_LEN]);
static mut IN_BUF: Buf<IN_LEN> = Buf([0; IN_LEN]);
static mut INT_BUF: Buf<INT_LEN> = Buf([0; INT_LEN]);

fn evt_addr() -> usize {
    core::ptr::addr_of!(EVT) as usize
}
fn trb_addr(ph: u8) -> usize {
    unsafe { core::ptr::addr_of!(TRBS[ph as usize]) as usize }
}
fn ep0_addr() -> usize {
    core::ptr::addr_of!(EP0_BUF) as usize
}
fn out_addr() -> usize {
    core::ptr::addr_of!(OUT_BUF) as usize
}
fn in_addr() -> usize {
    core::ptr::addr_of!(IN_BUF) as usize
}
fn int_addr() -> usize {
    core::ptr::addr_of!(INT_BUF) as usize
}

fn flush(a: usize, len: usize) {
    crate::arch::aarch64::flush_data_cache_range(a, a + len);
}
fn invalidate(a: usize, len: usize) {
    crate::arch::aarch64::invalidate_data_cache_range(a, a + len);
}

#[inline]
fn r32(off: usize) -> u32 {
    unsafe { ((BASE + off) as *const u32).read_volatile() }
}
#[inline]
fn w32(off: usize, v: u32) {
    unsafe { ((BASE + off) as *mut u32).write_volatile(v) }
}

fn udelay(us: u64) {
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        for _ in 0..(us as usize).saturating_mul(200) {
            core::hint::spin_loop();
        }
    } else {
        crate::arch::aarch64::wait_cycles(f.saturating_mul(us).div_ceil(1_000_000));
    }
}

/// Spin until `done()` or `ms` elapse; true on `done`.
fn wait_until(ms: u64, mut done: impl FnMut() -> bool) -> bool {
    let f = crate::arch::aarch64::counter_frequency_hz();
    let t0 = crate::arch::aarch64::counter_value();
    loop {
        if done() {
            return true;
        }
        let now = crate::arch::aarch64::counter_value();
        if f == 0 || now.wrapping_sub(t0) > f * ms / 1000 {
            return done();
        }
        udelay(1);
    }
}

// ── Status mirrors (read by `usb role` and the selftest refusal without `G`) ─
static RUNNING: AtomicBool = AtomicBool::new(false);
static CONFIGURED: AtomicBool = AtomicBool::new(false);
static HIGH_SPEED: AtomicBool = AtomicBool::new(true);
static RESETS: AtomicU32 = AtomicU32::new(0);
static SETUPS: AtomicU32 = AtomicU32::new(0);
static STALLS: AtomicU32 = AtomicU32::new(0);
static ERRORS: AtomicU32 = AtomicU32::new(0);
/// `poll` re-entry guard (it runs from two pump sites that can nest).
static POLLING: AtomicBool = AtomicBool::new(false);
/// `stop` found `G` held (a nested pump): `poll` performs it.
static STOP_OWED: AtomicBool = AtomicBool::new(false);

struct Gadget {
    running: bool,
    configured: bool,
    speed: Speed,
    mps: u16,
    lpos: usize,
    ep0: p::Ep0Machine,
    /// The SETUP whose OUT data stage is in flight (MTP Cancel).
    out_setup: Option<desc::Setup>,
    rsc: [u32; 6],
    busy: [bool; 6],
    halted: [bool; 6],
    /// USB function of this run (`usb_export::transport()` at `start`).
    fun: Function,
    in_xfer: p::InTransfer,
    zlp_owed: bool,
    /// u2phy0 bvalid fields (0x0008 [1:0], 0x0010 [3:2]) saved at `start`,
    /// restored at `stop`.
    phy_saved: Option<u32>,
    /// Session-end triggers seen this poll (handled after `G` is dropped).
    saw_disconnect: bool,
    saw_reset: bool,
    /// One of this poll's resets hit a CONFIGURED link (Important 1:
    /// `dwc3_gadget_proto::reset_ends_session`).
    saw_configured_reset: bool,
    want_tx_reset: bool,
    /// An interrupt-IN event whose STARTTRANSFER failed: retried on the
    /// next pump instead of being lost (final-review minor 3).
    ev_owed: Option<alloc::vec::Vec<u8>>,
}

static G: Mutex<Gadget> = Mutex::new(Gadget {
    running: false,
    configured: false,
    speed: Speed::High,
    mps: 512,
    lpos: 0,
    ep0: p::Ep0Machine::new(),
    out_setup: None,
    rsc: [0; 6],
    busy: [false; 6],
    halted: [false; 6],
    fun: Function::Msc,
    in_xfer: p::InTransfer::new(),
    zlp_owed: false,
    phy_saved: None,
    saw_disconnect: false,
    saw_reset: false,
    saw_configured_reset: false,
    want_tx_reset: false,
    ev_owed: None,
});

fn err(what: &str) {
    ERRORS.fetch_add(1, Ordering::Relaxed);
    if ERRORS.load(Ordering::Relaxed) <= 16 {
        crate::kernel::console_log::status_note(&alloc::format!("usb: gadget {what}"));
    }
}

impl Gadget {
    /// Issue one physical-endpoint command and wait for CMDACT to clear
    /// (databook "Device Physical Endpoint-n Command Register"; Linux
    /// `dwc3_send_gadget_ep_cmd`: PAR0/1/2 first, then DEPCMD|CMDACT).
    /// `Ok(DEPCMD readback)` on CMDSTATUS 0.
    fn ep_cmd(&mut self, ph: u8, cmd: u32, prm: [u32; 3]) -> Result<u32, u32> {
        w32(p::depcmdpar0(ph), prm[0]);
        w32(p::depcmdpar1(ph), prm[1]);
        w32(p::depcmdpar2(ph), prm[2]);
        w32(p::depcmd(ph), cmd | p::CMDACT);
        // Linux bounds this at ~1 ms (DWC3_DEPCMD timeout 1000 x 1 us).
        if !wait_until(5, || r32(p::depcmd(ph)) & p::CMDACT == 0) {
            return Err(u32::MAX);
        }
        let r = r32(p::depcmd(ph));
        if p::depcmd_status(r) != 0 {
            return Err(r);
        }
        Ok(r)
    }

    /// One LST|IOC TRB for `len` bytes at `buf` on `ph`, then STARTTRANSFER
    /// with the TRB address (PAR0 = high word, PAR1 = low word — Linux
    /// `__dwc3_gadget_kick_transfer`).
    fn start_xfer(&mut self, ph: u8, buf: usize, len: u32, kind: p::TrbKind, isp: bool) -> bool {
        if self.busy[ph as usize] {
            return false;
        }
        let mut t = p::trb(buf as u64, len, kind, true, true);
        if isp {
            t.ctrl |= p::TRB_ISP;
        }
        let a = trb_addr(ph);
        unsafe { (a as *mut p::Trb).write_volatile(t) };
        flush(a, 64);
        let a = a as u64;
        match self.ep_cmd(ph, p::CMD_STARTTRANSFER, [(a >> 32) as u32, a as u32, 0]) {
            Ok(r) => {
                self.rsc[ph as usize] = p::depcmd_rsc_idx(r);
                self.busy[ph as usize] = true;
                true
            }
            Err(_) => {
                err("start transfer failed");
                false
            }
        }
    }

    /// The completed TRB of `ph`: bytes NOT transferred.
    fn trb_remaining(ph: u8) -> u32 {
        let a = trb_addr(ph);
        invalidate(a, 64);
        let t = unsafe { (a as *const p::Trb).read_volatile() };
        p::trb_remaining(t.size)
    }

    /// ENDTRANSFER with ForceRM on the resource STARTTRANSFER returned
    /// (Linux `dwc3_stop_active_transfer`).
    fn end_xfer(&mut self, ph: u8) {
        if !self.busy[ph as usize] {
            return;
        }
        let cmd = p::CMD_ENDTRANSFER | p::HIPRI_FORCERM | p::depcmd_param(self.rsc[ph as usize]);
        if self.ep_cmd(ph, cmd, [0; 3]).is_err() {
            err("end transfer failed");
        }
        // BOARD-VERIFY: Linux before 3.10a waited 100 us after ENDTRANSFER;
        // current Linux sets CMDIOC and waits for the EndTransfer
        // command-complete event before the next STARTTRANSFER.  We spin
        // for CMDACT plus 100 us — check no "start transfer failed" follows
        // a cancel / clear-halt on silicon.
        udelay(100);
        self.busy[ph as usize] = false;
        let a = trb_addr(ph);
        unsafe { (a as *mut p::Trb).write_volatile(p::Trb::default()) };
        flush(a, 64);
    }

    fn configure_ep(&mut self, ph: u8, kind: EpType, mps: u16, interval: u8) -> bool {
        let mut prm = p::ep_config_params(ph, kind, mps, interval);
        // Single-TRB transfers end with LST, which raises XferComplete; Linux
        // keeps transfers open (XferInProgress only) — we add XferComplete.
        // BOARD-VERIFY: with both enabled an LST|IOC TRB must post exactly
        // one XferComplete (no XferInProgress) — watch `usb role` setups /
        // errors and the first GetDeviceInfo round trip at G2.
        prm[1] |= p::DEPCFG_XFER_COMPLETE_EN;
        self.ep_cmd(ph, p::CMD_SETEPCONFIG, prm).is_ok()
            && self
                .ep_cmd(ph, p::CMD_SETTRANSFRESOURCE, p::xfer_resource_params())
                .is_ok()
    }

    /// SET_CONFIGURATION(1), databook "Initialization on SetConfiguration":
    /// DEPSTARTCFG with XferRscIdx 2 on EP0, then DEPCFG + DEPXFERCFG per
    /// endpoint, then DALEPENA.  Bulk packet size follows the link speed.
    // BOARD-VERIFY: current Linux allocates every transfer resource at
    // start instead of DEPSTARTCFG(2) at SetConfiguration; the databook flow
    // is used here — a STARTTRANSFER status 1 (no resource) on phys 2/3/5
    // after SET_CONFIGURATION would point at this.
    fn configure(&mut self) -> bool {
        if self.configured {
            self.deconfigure();
        }
        let ok = self
            .ep_cmd(0, p::CMD_DEPSTARTCFG | p::depcmd_param(2), [0; 3])
            .is_ok()
            && self.configure_ep(PH_OUT, EpType::Bulk, self.mps, 0)
            && self.configure_ep(PH_IN, EpType::Bulk, self.mps, 0)
            // 0x82: interrupt, 64 B, bInterval 6 (usb_gadget_desc::config);
            // MTP only — the mass-storage interface has no event endpoint.
            && (self.fun != Function::Mtp || self.configure_ep(PH_INT, EpType::Interrupt, 64, 6));
        if !ok {
            err("set configuration failed");
            return false;
        }
        let int = if self.fun == Function::Mtp {
            1 << PH_INT
        } else {
            0
        };
        w32(p::DALEPENA, 0b11 | 1 << PH_OUT | 1 << PH_IN | int);
        self.configured = true;
        self.want_tx_reset = true;
        CONFIGURED.store(true, Ordering::Release);
        true
    }

    fn deconfigure(&mut self) {
        for ph in [PH_OUT, PH_IN, PH_INT] {
            self.end_xfer(ph);
            if self.halted[ph as usize] {
                let _ = self.ep_cmd(ph, p::CMD_CLEARSTALL, [0; 3]);
                self.halted[ph as usize] = false;
            }
        }
        w32(p::DALEPENA, 0b11);
        if self.configured {
            self.want_tx_reset = true;
        }
        self.configured = false;
        self.in_xfer.reset();
        self.zlp_owed = false;
        self.ev_owed = None;
        CONFIGURED.store(false, Ordering::Release);
    }

    /// CLEAR_FEATURE(ENDPOINT_HALT).  Task 3 finding: `decide` accepts any
    /// endpoint; only ours are valid, and only once configured.
    fn clear_halt(&mut self, ep: u8) -> bool {
        let ours = match self.fun {
            Function::Mtp => matches!(ep, desc::EP_OUT | desc::EP_IN | desc::EP_INT),
            Function::Msc => matches!(ep, desc::EP_OUT | desc::EP_IN),
        };
        if !self.configured || !ours {
            return false;
        }
        let ph = p::phys_of_addr(ep);
        // Linux `__dwc3_gadget_ep_set_halt(.., 0, ..)`: stop the active
        // transfer, then CLEARSTALL (which also resets the data toggle).
        self.end_xfer(ph);
        if self.ep_cmd(ph, p::CMD_CLEARSTALL, [0; 3]).is_err() {
            err("clear stall failed");
        }
        self.halted[ph as usize] = false;
        if ph == PH_IN {
            self.in_xfer.reset();
            self.zlp_owed = false;
        }
        if ep != desc::EP_INT {
            // Task 4: the transport's stall ends when the host clears it
            // (mass storage: that endpoint's halt only; one still wanted —
            // an invalid CBW before reset recovery — is re-applied by the
            // next pump, BOT §6.6.1).
            match self.fun {
                Function::Mtp => tx::clear_stall(),
                Function::Msc => msc::clear_stall_ep(ep == desc::EP_IN),
            }
        }
        true
    }

    fn ep0_copy_in(data: &[u8]) -> u32 {
        let n = data.len().min(EP0_LEN);
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), ep0_addr() as *mut u8, n);
        }
        flush(ep0_addr(), EP0_LEN);
        n as u32
    }

    /// Execute the `usb_gadget_desc::decide` answer for one SETUP.
    fn handle_setup(&mut self, s: &desc::Setup) -> Ep0Plan {
        SETUPS.fetch_add(1, Ordering::Relaxed);
        let id = Identity { serial: SERIAL };
        let no_data = |s: &desc::Setup| {
            if s.length == 0 {
                Ep0Plan::NoData
            } else {
                // A data stage we do not expect would wedge EP0.
                Ep0Plan::Stall
            }
        };
        match desc::decide(s, self.speed, &id, self.configured, self.fun) {
            Ep0::In(v) if s.length > 0 => {
                let len = Self::ep0_copy_in(&v);
                Ep0Plan::In {
                    len,
                    wlength: s.length,
                }
            }
            Ep0::In(_) => Ep0Plan::NoData,
            Ep0::Status => no_data(s),
            Ep0::SetAddress(a) => {
                // Linux `dwc3_ep0_set_address`: DEVADDR at the SETUP stage.
                w32(p::DCFG, p::dcfg_with_addr(r32(p::DCFG), a));
                no_data(s)
            }
            Ep0::SetConfig(0) => {
                self.deconfigure();
                no_data(s)
            }
            Ep0::SetConfig(_) => {
                if self.configure() {
                    no_data(s)
                } else {
                    Ep0Plan::Stall
                }
            }
            Ep0::ClearHalt(ep) => {
                if self.clear_halt(ep) {
                    no_data(s)
                } else {
                    Ep0Plan::Stall
                }
            }
            Ep0::MtpCancel if s.length == 0 => {
                self.cancel();
                Ep0Plan::NoData
            }
            Ep0::MtpCancel if usize::from(s.length) <= EP0_LEN => {
                // 6 data bytes (cancel code 0x4001 + transaction id) follow.
                self.out_setup = Some(*s);
                flush(ep0_addr(), EP0_LEN);
                Ep0Plan::Out { wlength: s.length }
            }
            Ep0::MtpReset => {
                tx::device_reset();
                self.in_xfer.reset();
                self.zlp_owed = false;
                no_data(s)
            }
            Ep0::MscReset => {
                // BOT §5.3.4 reset recovery, step 1: ready for the next CBW;
                // a reply still queued on bulk-in is dropped (it answered a
                // command the host gave up on), the halts stay until the
                // host's two ClearFeature(ENDPOINT_HALT).
                msc::mass_storage_reset();
                self.end_xfer(PH_IN);
                self.in_xfer.reset();
                self.zlp_owed = false;
                no_data(s)
            }
            Ep0::MtpStatus if s.length > 0 => {
                let st = tx::device_status();
                let n = st.len().min(usize::from(s.length));
                let len = Self::ep0_copy_in(&st[..n]);
                Ep0Plan::In {
                    len,
                    wlength: s.length,
                }
            }
            _ => Ep0Plan::Stall,
        }
    }

    /// MTP class request 0x64 (MTP 1.1 Appendix D): the transport drops the
    /// current data phase; a chunk already on the wire finishes.
    // BOARD-VERIFY: Windows / libmtp cancel mid-GetObject — the in-flight
    // <= 64 KiB chunk still completes; check the host resynchronises.
    fn cancel(&mut self) {
        tx::cancel();
        self.in_xfer.reset();
        self.zlp_owed = false;
    }

    /// Run EP0 actions until the machine has nothing more to do.
    fn ep0_run(&mut self, mut d: Ep0Do) {
        loop {
            d = match d {
                Ep0Do::Nothing => return,
                Ep0Do::ArmSetup => {
                    flush(ep0_addr(), EP0_LEN);
                    self.start_xfer(0, ep0_addr(), 8, p::TrbKind::Setup, true);
                    return;
                }
                Ep0Do::DecodeSetup => {
                    invalidate(ep0_addr(), 64);
                    let mut b = [0u8; 8];
                    unsafe {
                        core::ptr::copy_nonoverlapping(ep0_addr() as *const u8, b.as_mut_ptr(), 8);
                    }
                    let s = desc::parse_setup(&b);
                    let plan = self.handle_setup(&s);
                    self.ep0.setup(plan)
                }
                Ep0Do::StartData { phys, len } => {
                    // IN data was copied (and flushed) by handle_setup; an
                    // OUT data TRB lands in the same buffer.
                    let kind = p::TrbKind::Data;
                    self.start_xfer(phys, ep0_addr(), len, kind, phys == 0);
                    return;
                }
                Ep0Do::OutReceived => {
                    invalidate(ep0_addr(), EP0_LEN);
                    if self.out_setup.take().is_some() {
                        self.cancel();
                    }
                    self.ep0.out_done()
                }
                Ep0Do::StartStatus { phys, kind } => {
                    self.start_xfer(phys, ep0_addr(), 0, kind, true);
                    return;
                }
                Ep0Do::StallRestart => {
                    STALLS.fetch_add(1, Ordering::Relaxed);
                    self.end_xfer(0);
                    self.end_xfer(1);
                    self.out_setup = None;
                    // Linux `dwc3_ep0_stall_and_restart`: SETSTALL on phys 0;
                    // the core clears it on the next SETUP.
                    let _ = self.ep_cmd(0, p::CMD_SETSTALL, [0; 3]);
                    self.ep0.armed()
                }
            };
        }
    }

    fn ep_event(&mut self, ph: u8, kind: EpEvent, status: u8) {
        match (ph, kind) {
            (0 | 1, EpEvent::XferComplete) => {
                self.busy[ph as usize] = false;
                let d = self.ep0.xfer_complete(ph);
                self.ep0_run(d);
            }
            (0 | 1, EpEvent::XferNotReady) => {
                let d = self.ep0.not_ready(ph, status & 3);
                self.ep0_run(d);
            }
            (PH_OUT, EpEvent::XferComplete) => {
                self.busy[ph as usize] = false;
                let n = OUT_LEN.saturating_sub(Self::trb_remaining(ph) as usize);
                invalidate(out_addr(), n.max(1));
                let mps = usize::from(self.mps);
                let buf = unsafe { &*core::ptr::addr_of!(OUT_BUF.0) };
                for (off, len) in p::out_packets(n, OUT_LEN, mps) {
                    match self.fun {
                        Function::Mtp => tx::on_bulk_out(&buf[off..off + len], mps),
                        Function::Msc => msc::on_bulk_out(&buf[off..off + len], mps),
                    }
                }
            }
            (PH_IN | PH_INT, EpEvent::XferComplete) => self.busy[ph as usize] = false,
            _ => {}
        }
    }

    /// Databook "USB Reset" / Linux `dwc3_gadget_reset_interrupt`: abort a
    /// control transfer in progress, stop the non-control endpoints, clear
    /// their stalls, back to address 0.
    fn on_reset(&mut self) {
        RESETS.fetch_add(1, Ordering::Relaxed);
        self.saw_reset = true;
        // Before `deconfigure` clears it (Important 1): only a reset of a
        // configured link may end the session.
        self.saw_configured_reset |= self.configured;
        if !self.ep0.waiting_setup() {
            self.ep0_run(Ep0Do::StallRestart);
        }
        self.deconfigure();
        self.want_tx_reset = true;
        w32(p::DCFG, p::dcfg_with_addr(r32(p::DCFG), 0));
    }

    /// ConnectDone: the negotiated speed sets the bulk packet size, and EP0
    /// is re-configured (ACTION_MODIFY) with 64-byte packets — Linux
    /// `dwc3_gadget_conndone_interrupt`.
    fn on_connect_done(&mut self) {
        let s = p::link_speed(r32(p::DSTS));
        if let p::LinkSpeed::Unsupported(v) = s {
            err(&alloc::format!(
                "link speed {v} unsupported, treated as high speed"
            ));
        }
        self.speed = if s == p::LinkSpeed::Full {
            Speed::Full
        } else {
            Speed::High
        };
        self.mps = p::bulk_mps(s);
        HIGH_SPEED.store(self.speed == Speed::High, Ordering::Relaxed);
        for ph in [0u8, 1] {
            let prm = p::ep_config_modify(p::ep_config_params(ph, EpType::Control, 64, 0));
            if self.ep_cmd(ph, p::CMD_SETEPCONFIG, prm).is_err() {
                err("ep0 modify failed");
            }
        }
    }

    fn event(&mut self, raw: u32) {
        match p::decode(raw) {
            Event::Disconnect => {
                self.saw_disconnect = true;
                self.deconfigure();
                self.want_tx_reset = true;
            }
            Event::Reset => self.on_reset(),
            Event::ConnectDone => self.on_connect_done(),
            Event::Ep { phys, kind, status } => self.ep_event(phys, kind, status),
            Event::LinkChange | Event::Other(_) => {}
        }
    }

    fn drain_events(&mut self) {
        let pending = p::gevntcount_pending(r32(p::GEVNTCOUNT));
        if pending == 0 {
            return;
        }
        invalidate(evt_addr(), p::EVENT_BUF_BYTES);
        let mut done = 0;
        while done < pending.min(p::EVENT_BUF_BYTES) {
            let raw = unsafe { ((evt_addr() + self.lpos) as *const u32).read_volatile() };
            self.lpos = p::next_lpos(self.lpos, 4);
            done += 4;
            self.event(raw);
        }
        // Databook "Event Buffer": writing the processed byte count to
        // GEVNTCOUNT hands the space back (Linux dwc3_process_event_buf).
        w32(p::GEVNTCOUNT, done as u32);
    }

    /// Keep the bulk / interrupt endpoints fed (configured only).
    fn pump(&mut self) {
        if !self.configured {
            return;
        }
        // Task 4: a mid-object read error halts both bulk endpoints (PTP
        // recovery) until the host clears them; mass storage asks per
        // endpoint (BOT §6.7).  A halt already applied stays until the
        // host's ClearFeature (`clear_halt`).
        let (want_out, want_in) = match self.fun {
            Function::Mtp => {
                let s = tx::stall_requested();
                (s, s)
            }
            Function::Msc => msc::stalls(),
        };
        let mut applied = false;
        for (ph, want) in [(PH_OUT, want_out), (PH_IN, want_in)] {
            if !want || self.halted[ph as usize] {
                continue;
            }
            self.end_xfer(ph);
            if self.ep_cmd(ph, p::CMD_SETSTALL, [0; 3]).is_err() {
                err("set stall failed");
            }
            self.halted[ph as usize] = true;
            applied = true;
            if ph == PH_IN {
                self.in_xfer.reset();
                self.zlp_owed = false;
            }
        }
        if applied {
            STALLS.fetch_add(1, Ordering::Relaxed);
        }
        let mps = self.mps;
        if !self.busy[PH_OUT as usize] && !self.halted[PH_OUT as usize] {
            flush(out_addr(), OUT_LEN);
            self.start_xfer(PH_OUT, out_addr(), OUT_LEN as u32, p::TrbKind::Normal, true);
        }
        if !self.busy[PH_IN as usize] && !self.halted[PH_IN as usize] {
            if self.zlp_owed {
                self.zlp_owed = false;
                self.start_xfer(PH_IN, in_addr(), 0, p::TrbKind::Normal, false);
            } else {
                let buf = unsafe { &mut *core::ptr::addr_of_mut!(IN_BUF.0) };
                let next = match self.fun {
                    Function::Mtp => tx::next_in(buf),
                    Function::Msc => msc::next_in(buf),
                };
                if let Some((n, end)) = next {
                    if let Some(total) = self.in_xfer.chunk(n, end) {
                        // A 0-byte chunk is itself the ZLP.  Never for mass
                        // storage: the host expects exactly the CBW length
                        // (or a STALL) and would read a ZLP as the CSW.
                        self.zlp_owed = self.fun == Function::Mtp
                            && n > 0
                            && mtp_bulk::needs_zlp(total, usize::from(mps));
                    }
                    flush(in_addr(), n.max(1));
                    if !self.start_xfer(PH_IN, in_addr(), n as u32, p::TrbKind::Normal, false) {
                        // Final-review minor 3: the chunk already left the
                        // transport (and the object cursor); the host would
                        // get a short object and time out.  Stall both bulk
                        // endpoints (applied on the next pump) — the PTP
                        // recovery path the host already runs for a
                        // mid-object read error.
                        match self.fun {
                            Function::Mtp => tx::request_stall(),
                            Function::Msc => msc::request_stall(),
                        }
                    }
                }
            }
        }
        if self.fun == Function::Mtp && !self.busy[PH_INT as usize] && !self.halted[PH_INT as usize]
        {
            if let Some(ev) = self.ev_owed.take().or_else(tx::next_event) {
                let n = ev.len().min(INT_LEN);
                unsafe {
                    core::ptr::copy_nonoverlapping(ev.as_ptr(), int_addr() as *mut u8, n);
                }
                flush(int_addr(), INT_LEN);
                if !self.start_xfer(PH_INT, int_addr(), n as u32, p::TrbKind::Normal, false) {
                    // Final-review minor 3: keep the event (StoreAdded /
                    // StoreRemoved) for the next pump rather than lose it.
                    self.ev_owed = Some(ev);
                }
            }
        }
    }

    /// Clear RUN_STOP and wait for DEVCTRLHLT (databook "Device Power-Down /
    /// Soft Disconnect"; Linux `dwc3_gadget_run_stop(.., false)` stops the
    /// active transfers first).  Buffers stay allocated for the next start.
    fn halt(&mut self) {
        // Atomic only (no usb_export lock taken for `None`).
        usb_export::note_gadget_function(None);
        self.deconfigure();
        self.end_xfer(0);
        self.end_xfer(1);
        w32(p::DEVTEN, 0);
        w32(p::DCTL, r32(p::DCTL) & !p::DCTL_RUN_STOP);
        if !wait_until(50, || r32(p::DSTS) & p::DSTS_DEVCTRLHLT != 0) {
            err("halt timeout (DSTS.DEVCTRLHLT)");
        }
        // Hand back whatever was still queued.
        let pending = p::gevntcount_pending(r32(p::GEVNTCOUNT));
        if pending != 0 {
            w32(p::GEVNTCOUNT, pending as u32);
        }
        if let Some(prev) = self.phy_saved.take() {
            phy::otg0_restore_bvalid(prev);
        }
        self.ep0.reset();
        self.running = false;
        RUNNING.store(false, Ordering::Release);
        CONFIGURED.store(false, Ordering::Release);
    }
}

/// DWC3 core + PHY soft reset with the RK3588 UTMI configuration, exactly
/// as `usb_xhci::Xhci::start` does for host mode (the PHYIF/USBTRDTIM and
/// freeclk/GUCTL1 quirks latch only during the reset; RK3588 DT:
/// phy_type utmi_wide, dis-u2-freeclk-exists, dis_enblslpm,
/// dis-u2-susphy, dis-tx-ipgap-linecheck), then PRTCAPDIR = device.
fn core_init_device() {
    w32(p::GCTL, r32(p::GCTL) | p::GCTL_CORESOFTRESET);
    w32(p::GUSB3PIPECTL0, r32(p::GUSB3PIPECTL0) | p::PHYSOFTRST);
    w32(p::GUSB2PHYCFG0, r32(p::GUSB2PHYCFG0) | p::PHYSOFTRST);
    udelay(20_000);
    w32(p::GUSB3PIPECTL0, r32(p::GUSB3PIPECTL0) & !p::PHYSOFTRST);
    w32(p::GUSB2PHYCFG0, r32(p::GUSB2PHYCFG0) & !p::PHYSOFTRST);
    udelay(20_000);
    let mut p2 = r32(p::GUSB2PHYCFG0);
    p2 &= !(p::GUSB2PHYCFG_SUSPHY
        | p::GUSB2PHYCFG_ENBLSLPM
        | p::GUSB2PHYCFG_U2_FREECLK_EXISTS
        | p::GUSB2PHYCFG_PHYIF
        | p::GUSB2PHYCFG_USBTRDTIM_MASK);
    p2 |= p::GUSB2PHYCFG_PHYIF | p::GUSB2PHYCFG_USBTRDTIM_16BIT;
    w32(p::GUSB2PHYCFG0, p2);
    w32(p::GUCTL1, r32(p::GUCTL1) | p::GUCTL1_TX_IPGAP_LINECHECK_DIS);
    w32(p::GCTL, r32(p::GCTL) & !p::GCTL_CORESOFTRESET);
    w32(
        p::GCTL,
        (r32(p::GCTL) & !p::GCTL_PRTCAP_MASK) | p::GCTL_PRTCAP_DEVICE,
    );
    udelay(5000);
}

fn start_locked(g: &mut Gadget, uart: &mut Uart) -> bool {
    let top = [
        evt_addr(),
        trb_addr(5) + 64,
        in_addr() + IN_LEN,
        out_addr() + OUT_LEN,
    ]
    .into_iter()
    .max()
    .unwrap_or(0);
    if top as u64 > u64::from(u32::MAX) {
        uart.write_line("usb: gadget refused - dma buffers above 4 GiB");
        return false;
    }
    // u2phy0 must see a session (bvalid) for the core to connect.
    g.phy_saved = Some(phy::otg0_force_bvalid());
    core_init_device();
    // Device soft reset (databook DCTL.CSFTRST; Linux dwc3_core_soft_reset).
    w32(p::DCTL, r32(p::DCTL) | p::DCTL_CSFTRST);
    if !wait_until(50, || r32(p::DCTL) & p::DCTL_CSFTRST == 0) {
        uart.write_line("usb: gadget start failed - DCTL.CSFTRST stuck");
        if let Some(prev) = g.phy_saved.take() {
            phy::otg0_restore_bvalid(prev);
        }
        return false;
    }
    // Nothing the CPU zeroed (bss) may be written back over controller data.
    flush(evt_addr(), p::EVENT_BUF_BYTES);
    flush(trb_addr(0), 6 * 64);
    flush(ep0_addr(), EP0_LEN);
    flush(out_addr(), OUT_LEN);
    flush(in_addr(), IN_LEN);
    flush(int_addr(), INT_LEN);
    // Event buffer 0 (databook "Event Buffer"; Linux
    // dwc3_event_buffers_setup), interrupt masked: polled.
    let e = evt_addr() as u64;
    w32(p::GEVNTADRLO, e as u32);
    w32(p::GEVNTADRHI, (e >> 32) as u32);
    w32(p::GEVNTSIZ, p::GEVNTSIZ_INTMASK | p::EVENT_BUF_BYTES as u32);
    w32(p::GEVNTCOUNT, 0);
    g.lpos = 0;
    // BOARD-VERIFY: DCFG.NUMP and LPM_CAP are left at their reset values
    // (Linux dwc3_gadget_setup_nump derives NUMP from the RX FIFO size).
    w32(p::DCFG, p::dcfg_high_speed(r32(p::DCFG)));
    g.speed = Speed::High;
    g.mps = 512;
    g.busy = [false; 6];
    g.halted = [false; 6];
    g.configured = false;
    g.in_xfer.reset();
    g.zlp_owed = false;
    g.out_setup = None;
    // DEPSTARTCFG(0), then EP0 OUT/IN: control, 512 until ConnectDone
    // (Linux __dwc3_gadget_start / dwc3_gadget_ep0_desc).
    let ok = g
        .ep_cmd(0, p::CMD_DEPSTARTCFG | p::depcmd_param(0), [0; 3])
        .is_ok()
        && [0u8, 1].iter().all(|&ph| {
            g.ep_cmd(
                ph,
                p::CMD_SETEPCONFIG,
                p::ep_config_params(ph, EpType::Control, 512, 0),
            )
            .is_ok()
                && g.ep_cmd(ph, p::CMD_SETTRANSFRESOURCE, p::xfer_resource_params())
                    .is_ok()
        });
    if !ok {
        uart.write_line("usb: gadget start failed - ep0 configuration");
        if let Some(prev) = g.phy_saved.take() {
            phy::otg0_restore_bvalid(prev);
        }
        return false;
    }
    w32(p::DALEPENA, 0b11);
    let d = g.ep0.armed();
    g.ep0_run(d);
    w32(
        p::DEVTEN,
        p::DEVTEN_DISCONNECT | p::DEVTEN_USBRST | p::DEVTEN_CONNECTDONE,
    );
    w32(p::DCTL, r32(p::DCTL) | p::DCTL_RUN_STOP);
    g.running = true;
    RUNNING.store(true, Ordering::Release);
    HIGH_SPEED.store(true, Ordering::Relaxed);
    true
}

/// `Act::StartGadget`: OTG0 in device mode, soft-connected (RUN_STOP).
/// No-op unless built with `NEXUSAI_USB_GADGET=1` (ruling R4).
pub fn start(uart: &mut Uart) {
    if !BUILD_ENABLED {
        return;
    }
    STOP_OWED.store(false, Ordering::Release);
    // Read before `G` (lock order G → transport → usb_export holds either
    // way; this keeps the service lock out of the driver's critical section).
    let transport = usb_export::transport();
    let fun = match transport {
        Transport::Msc => Function::Msc,
        Transport::Mtp => Function::Mtp,
    };
    let started = {
        let mut g = G.lock();
        if g.running {
            return;
        }
        g.fun = fun;
        start_locked(&mut g, uart)
    };
    if started {
        // Fresh link, identity serial (Task 4 finding d: takes effect on reset).
        tx::set_serial(SERIAL);
        tx::reset();
        msc::reset();
        // Fix round 1 (finding 2): sessions signed in from now on present
        // the function the PC actually sees; `set_transport` is refused
        // until the gadget halts.  Outside `G`.
        usb_export::note_gadget_function(Some(transport));
        crate::kernel::console_log::status_note(&alloc::format!(
            "usb: gadget started (otg0 device mode, u2phy0 bvalid={})",
            u8::from(phy::otg0_bvalid())
        ));
    }
}

/// `Act::StopGadget`: soft-disconnect and halt the core, restore the PHY.
/// The caller (`usb_role_svc`) then ends the export session and resets the
/// transport, outside any lock of this driver.
pub fn stop() {
    if !BUILD_ENABLED {
        return;
    }
    match G.try_lock() {
        Some(mut g) => {
            if g.running {
                g.halt();
            }
        }
        // A nested pump holds `G`: the outer `poll` halts on its way out.
        None => STOP_OWED.store(true, Ordering::Release),
    }
}

/// Service the event buffer and the endpoints.  Called from every USB pump;
/// re-entry is skipped.
pub fn poll() {
    if !BUILD_ENABLED || !RUNNING.load(Ordering::Acquire) {
        return;
    }
    if POLLING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let (disconnect, reset, configured_reset, tx_reset, fun) = {
        let mut g = G.lock();
        if g.running {
            g.drain_events();
            if STOP_OWED.swap(false, Ordering::AcqRel) {
                g.halt();
            }
        }
        (
            core::mem::take(&mut g.saw_disconnect),
            core::mem::take(&mut g.saw_reset),
            core::mem::take(&mut g.saw_configured_reset),
            core::mem::take(&mut g.want_tx_reset),
            g.fun,
        )
    };
    // Session end, outside `G` and outside any usb_export lock: a
    // disconnect, or a USB reset of a CONFIGURED link while a session is
    // live (final-review Important 1: the enumeration resets of a fresh plug
    // arrive unconfigured and must not end a session signed in before the
    // PC was plugged in); then a fresh transport for the new link /
    // configuration — before the endpoints are fed again below.
    if disconnect
        || (reset && p::reset_ends_session(configured_reset, usb_export::status().user.is_some()))
    {
        let _ = usb_export::stop(EndReason::Unplugged);
    }
    if disconnect || reset || tx_reset {
        match fun {
            Function::Mtp => tx::reset(),
            Function::Msc => msc::reset(),
        }
    }
    {
        let mut g = G.lock();
        if g.running {
            g.pump();
        }
    }
    POLLING.store(false, Ordering::Release);
}

/// A `poll` is on the stack (the Type-C safety tick stays out of it).
pub fn polling() -> bool {
    POLLING.load(Ordering::Acquire)
}

/// True between SET_CONFIGURATION(1) and the next reset / disconnect / stop:
/// a PC is using the transport.
pub fn configured() -> bool {
    CONFIGURED.load(Ordering::Acquire)
}

/// Bus resets seen since boot: any USB host that notices our pull-up resets
/// the link first, so an unchanged count means nobody is talking to us
/// (`usb_role::Role::SinkHost`).
pub fn resets() -> u32 {
    RESETS.load(Ordering::Relaxed)
}

/// `usb role` line.
pub fn status_line() -> alloc::string::String {
    if !BUILD_ENABLED {
        return alloc::string::String::from("usb: gadget gated (NEXUSAI_USB_GADGET=0)");
    }
    let state = if configured() {
        "configured"
    } else if RUNNING.load(Ordering::Acquire) {
        "connected-wait"
    } else {
        "off"
    };
    alloc::format!(
        "usb: gadget {state} speed {} resets {} setups {} stalls {} errors {}",
        if HIGH_SPEED.load(Ordering::Relaxed) {
            "hs"
        } else {
            "fs"
        },
        RESETS.load(Ordering::Relaxed),
        SETUPS.load(Ordering::Relaxed),
        STALLS.load(Ordering::Relaxed),
        ERRORS.load(Ordering::Relaxed),
    )
}

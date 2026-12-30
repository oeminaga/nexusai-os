//! A hub on an xHCI root port and the Bluetooth controller behind it
//! (2026-12-19, feature `bt-usb`).  Written from the xHCI
//! and USB 2.0 specifications and the board's schematic.  First board run
//! 2026-12-30 (5 Plus): hub, controller behind it, commands and events work;
//! bulk data, unplug and a hub that stops answering are BOARD-UNVERIFIED.
//! QEMU has no USB Bluetooth device, so only the rules in `usb_hub_logic.rs`
//! and the framing in `nxbt::usb` are host-tested.
//!
//! Why it exists: on the Orange Pi 5 Plus the M.2 card's USB pair (the
//! Bluetooth half of the RTL8852BE, 0bda:b85b, full speed) is downstream
//! port 1 of the on-board Genesys GL3523 hub, and the hub's USB 2 half is on
//! a root port of the DWC3 xHCI at 0xFC400000 (schematic V1.3.1 sheets 6 and
//! 25; no EHCI / OHCI involved).  The driver in `usb_xhci.rs` knew one
//! device per root port and IN endpoints only.
//!
//! What this file adds, as a child module so it can use the controller's
//! rings and command helpers:
//!   * a hub is declared to the controller (Configure Endpoint with the Hub
//!     flag, port count and TT think time), its ports are powered, and a
//!     port with a device is reset over the hub;
//!   * the device behind it gets a slot whose context names the route and,
//!     at full / low speed behind a high-speed hub, the hub as its
//!     transaction translator; it uses the controller's third control pipe
//!     (`TREE_PIPE`), so both root-port channels stay free;
//!   * for a Bluetooth controller (class E0/01/01, `nxbt::usb::find`): the
//!     interrupt IN (events), bulk IN (data in) and bulk OUT (data out)
//!     endpoints, HCI commands as class control requests with a data stage,
//!     and the receive pump that hands what arrives to `bt_usb`.
//!
//! Limits, on purpose: ONE hub per boot and one device behind it, and that
//! device must be a Bluetooth controller - anything else on a hub port is
//! named on the console and left alone (keyboards and cameras behind a hub
//! are not supported by this).  A hub behind a hub is not entered.  The
//! SuperSpeed half of a USB 3 hub (its own device on the USB 3 root port) is
//! claimed and left idle.  The hub's status-change endpoint is not used:
//! its ports are asked every two seconds.
//!
//! Sends are synchronous (a command or a data packet waits for its
//! completion, bounded by the driver's 500 ms transfer budget); receives are
//! one armed transfer per IN endpoint, collected by `pump` from every
//! `usb_xhci::poll`.  A completion of this device that another wait meets
//! first is kept (`defer`), never dropped.

use super::*;
use crate::drivers::uart::Uart;
use crate::drivers::usb_hub_logic as hub;

/// Bytes armed on the event endpoint (rounded down to whole packets).
const EVT_BUF: usize = 256;
/// Bytes armed on the data-in endpoint.
const ACL_IN_BUF: usize = 1024;
/// Largest packet sent: a data packet of the stack's reassembly size.
const OUT_BUF: usize = 1280;
/// Largest HCI command: three header bytes and 255 parameter bytes.
const CMD_MAX: usize = 258;

#[repr(C, align(64))]
struct Dma<const N: usize> {
    b: [u8; N],
}

static mut BT_EVT: Dma<EVT_BUF> = Dma { b: [0; EVT_BUF] };
static mut BT_ACL: Dma<ACL_IN_BUF> = Dma { b: [0; ACL_IN_BUF] };
static mut BT_OUT: Dma<OUT_BUF> = Dma { b: [0; OUT_BUF] };

/// Transfer rings of the three endpoints: events in, data in, data out.
const R_EVT: usize = 0;
const R_IN: usize = 1;
const R_OUT: usize = 2;
static mut BT_RINGS: [TrbArray; 3] = [ZERO_TRBS; 3];

/// Completions of the Bluetooth device met by another wait (status, control).
const DEFER_MAX: usize = 16;
static mut DEFERRED: [(u32, u32); DEFER_MAX] = [(0, 0); DEFER_MAX];
static mut DEFERRED_N: usize = 0;

static RX_EVT_BYTES: AtomicU64 = AtomicU64::new(0);
static RX_ACL_BYTES: AtomicU64 = AtomicU64::new(0);
static TX_CMDS: AtomicU64 = AtomicU64::new(0);
static TX_ACL: AtomicU64 = AtomicU64::new(0);
static TX_FAILS: AtomicU64 = AtomicU64::new(0);
static RX_ERRORS: AtomicU64 = AtomicU64::new(0);
static LAST_RX_CC: AtomicU32 = AtomicU32::new(0);
static DEFER_LOST: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
struct Ep {
    dci: u8,
    mps: u16,
    enq: usize,
    cycle: bool,
    armed: bool,
    armed_len: usize,
    errors: u8,
}

impl Ep {
    const fn new(addr: u8, mps: u16) -> Self {
        Self {
            dci: hub::dci(addr),
            mps,
            enq: 0,
            cycle: true,
            armed: false,
            armed_len: 0,
            errors: 0,
        }
    }
}

#[derive(Clone, Copy)]
struct Bt {
    slot: u8,
    port: u8,
    vid: u16,
    pid: u16,
    iface: u8,
    evt: Ep,
    acl_in: Ep,
    acl_out: Ep,
}

struct Tree {
    ci: usize,
    /// The hub's control pipe = its root-port channel.
    ch: usize,
    slot: u8,
    root_port: u8,
    speed: u8,
    desc: hub::HubDesc,
    bt: Option<Bt>,
    /// Ports holding a device this code does not drive (bit = port).
    ignored: u16,
    /// Failed attach attempts per port (index = port).
    tries: [u8; 16],
    /// Counter value of the next look at the ports.
    next_scan: u64,
    /// Hub requests that got no answer in a row.
    hub_fail: u8,
    /// The hub stopped answering: nothing more is asked of it this boot.
    dead: bool,
}

static mut TREE: Option<Tree> = None;

unsafe fn tree() -> Option<&'static mut Tree> {
    (*core::ptr::addr_of_mut!(TREE)).as_mut()
}

/// What `bt status` and a board bring-up want to see.
#[derive(Clone, Copy, Debug, Default)]
pub struct TreeStatus {
    pub hub: bool,
    pub hub_ports: u8,
    pub hub_dead: bool,
    pub ignored_ports: u16,
    /// (vendor id, product id, hub port) of the Bluetooth controller.
    pub bt: Option<(u16, u16, u8)>,
    pub rx_evt_bytes: u64,
    pub rx_acl_bytes: u64,
    pub tx_cmds: u64,
    pub tx_acl: u64,
    pub tx_fails: u64,
    pub rx_errors: u64,
    pub last_rx_cc: u32,
    pub defer_lost: u64,
}

pub fn tree_status() -> TreeStatus {
    let mut s = TreeStatus {
        rx_evt_bytes: RX_EVT_BYTES.load(Ordering::Relaxed),
        rx_acl_bytes: RX_ACL_BYTES.load(Ordering::Relaxed),
        tx_cmds: TX_CMDS.load(Ordering::Relaxed),
        tx_acl: TX_ACL.load(Ordering::Relaxed),
        tx_fails: TX_FAILS.load(Ordering::Relaxed),
        rx_errors: RX_ERRORS.load(Ordering::Relaxed),
        last_rx_cc: LAST_RX_CC.load(Ordering::Relaxed),
        defer_lost: DEFER_LOST.load(Ordering::Relaxed),
        ..TreeStatus::default()
    };
    unsafe {
        if let Some(t) = (*core::ptr::addr_of!(TREE)).as_ref() {
            s.hub = true;
            s.hub_ports = t.desc.ports;
            s.hub_dead = t.dead;
            s.ignored_ports = t.ignored;
            s.bt = t.bt.map(|b| (b.vid, b.pid, b.port));
        }
    }
    s
}

/// (vendor id, product id) of the Bluetooth controller, when one is up.
pub fn bt_identity() -> Option<(u16, u16)> {
    unsafe {
        (*core::ptr::addr_of!(TREE))
            .as_ref()
            .and_then(|t| t.bt)
            .map(|b| (b.vid, b.pid))
    }
}

/// Does the device behind the hub own `slot` on controller `ci`?
pub(super) unsafe fn owns_slot(ci: usize, slot: u8) -> bool {
    match (*core::ptr::addr_of!(TREE)).as_ref() {
        Some(t) => t.ci == ci && t.bt.is_some_and(|b| b.slot == slot),
        None => false,
    }
}

/// Keep a completion of the Bluetooth device that another wait consumed.
/// True = it was ours (kept, or counted as lost when the store is full).
pub(super) unsafe fn defer(ci: usize, e: &Trb) -> bool {
    if !owns_slot(ci, event_slot_id(e.control)) {
        return false;
    }
    let n = DEFERRED_N;
    if n < DEFER_MAX {
        (*core::ptr::addr_of_mut!(DEFERRED))[n] = (e.status, e.control);
        DEFERRED_N = n + 1;
    } else {
        DEFER_LOST.fetch_add(1, Ordering::Relaxed);
    }
    true
}

/// The hub's root port lost its device: everything behind it is gone.
pub(super) unsafe fn on_root_disconnect(ci: usize, port: u8) {
    if tree().is_some_and(|t| t.ci == ci && t.root_port == port) {
        forget();
    }
}

/// The controller was restarted or released: its slots no longer exist.
pub(super) unsafe fn on_controller_reset(ci: usize) {
    if tree().is_some_and(|t| t.ci == ci) {
        forget();
    }
}

unsafe fn forget() {
    let had_bt = tree().is_some_and(|t| t.bt.is_some());
    *core::ptr::addr_of_mut!(TREE) = None;
    DEFERRED_N = 0;
    if had_bt {
        crate::drivers::bt_usb::on_gone();
    }
}

fn now_ticks() -> u64 {
    crate::arch::aarch64::counter_value()
}

fn ticks(ms: u64) -> u64 {
    wait_budget_ticks(crate::arch::aarch64::counter_frequency_hz(), ms)
}

/// One request to the hub; the answer (if any) is in `XFER_BUF[ci]`.
unsafe fn hub_ctl(
    x: &mut Xhci,
    slot: u8,
    ch: usize,
    r: hub::Req,
    uart: &mut Uart,
) -> Option<usize> {
    let p = if r.len == 0 {
        core::ptr::null_mut()
    } else {
        (*core::ptr::addr_of_mut!(XFER_BUF[x.idx])).b.as_mut_ptr()
    };
    x.control_in(slot, r.bm, r.req, r.val, r.idx, p, r.len, ch, uart)
}

unsafe fn port_status(
    x: &mut Xhci,
    slot: u8,
    ch: usize,
    port: u8,
    uart: &mut Uart,
) -> Option<hub::PortStatus> {
    let n = hub_ctl(x, slot, ch, hub::get_port_status(port), uart)?;
    let b = &(*core::ptr::addr_of!(XFER_BUF[x.idx])).b;
    hub::parse_port_status(&b[..n.min(4)])
}

/// The slot context the controller holds for the device on `pipe`.
unsafe fn held_slot(x: &Xhci, pipe: usize) -> [u32; 8] {
    let dev = core::ptr::addr_of!(DEV_CTX[x.idx][pipe]);
    flush(dev);
    let mut w = [0u32; 8];
    w.copy_from_slice(&(&(*dev).w)[..8]);
    w
}

/// A root-port device turned out to be a hub.  The caller has stored its
/// slot and port in the channel; this declares it to the controller, powers
/// its ports and looks at them once.
pub(super) unsafe fn claim_hub(
    x: &mut Xhci,
    ci: usize,
    ch: usize,
    slot: u8,
    root_port: u8,
    speed: u8,
    uart: &mut Uart,
) {
    if speed >= hub::SPEED_SUPER {
        uart.write(b"  xhci: hub on root port ");
        uart.write_dec(u32::from(root_port));
        uart.write_line(" is the SuperSpeed half - claimed, left idle");
        return;
    }
    if tree().is_some() {
        uart.write_line("  xhci: a second hub - claimed, left idle (one hub per boot)");
        return;
    }
    let Some(n) = hub_ctl(x, slot, ch, hub::get_hub_descriptor(16), uart) else {
        uart.write_line("  xhci: hub descriptor read failed - hub left idle");
        return;
    };
    let desc = {
        let b = &(*core::ptr::addr_of!(XFER_BUF[ci])).b;
        hub::parse_hub_descriptor(&b[..n.min(16)])
    };
    let Some(desc) = desc else {
        uart.write_line("  xhci: hub descriptor not understood - hub left idle");
        return;
    };
    uart.write(b"  xhci: hub with ");
    uart.write_dec(u32::from(desc.ports));
    uart.write(b" ports, power good after ");
    uart.write_dec(u32::from(desc.power_good_ms));
    uart.write_line(" ms");

    // Tell the controller the device is a hub (xHCI 4.6.6: the Hub flag,
    // port count and think time are taken by Configure Endpoint; A0 only -
    // A1 would re-configure EP0, see `configure_stream_ep`).  Without it the
    // controller refuses to address anything routed through the device.
    let stride = x.ctx_size / 4;
    let inp = core::ptr::addr_of_mut!(INPUT_CTX[ci][ch]);
    for w in (*inp).w.iter_mut() {
        *w = 0;
    }
    Xhci::place_ctx(inp, 0, build_input_control_context(1), stride);
    Xhci::place_ctx(
        inp,
        1,
        hub::hub_slot_context(held_slot(x, ch), speed, &desc),
        stride,
    );
    flush(inp);
    x.queue_command((inp as usize) as u64, slot, TRB_TYPE_CONFIGURE_ENDPOINT);
    let cc = x
        .wait_event(TRB_TYPE_COMMAND_COMPLETION, uart)
        .map_or(0xFF, |(s, _)| event_completion_code(s));
    uart.write(b"  xhci: hub slot update cc=");
    uart.write_dec(u32::from(cc));
    uart.write_line("");
    if cc != COMP_SUCCESS {
        uart.write_line("  xhci: controller did not take the hub - hub left idle");
        return;
    }

    for p in 1..=desc.ports {
        if hub_ctl(x, slot, ch, hub::set_port_feature(p, hub::PORT_POWER), uart).is_none() {
            uart.write(b"  xhci: hub port ");
            uart.write_dec(u32::from(p));
            uart.write_line(" power request failed");
        }
    }
    udelay(u64::from(desc.power_good_ms) * 1000);

    *core::ptr::addr_of_mut!(TREE) = Some(Tree {
        ci,
        ch,
        slot,
        root_port,
        speed,
        desc,
        bt: None,
        ignored: 0,
        tries: [0; 16],
        next_scan: 0,
        hub_fail: 0,
        dead: false,
    });
    scan(x, uart);
}

enum Attach {
    Bluetooth,
    /// A device this code does not drive: leave the port alone.
    Other,
    /// Did not get through: try again at a later look.
    Failed,
}

/// Look at the hub's ports: is the Bluetooth controller still there, has
/// something arrived.
unsafe fn scan(x: &mut Xhci, uart: &mut Uart) {
    let Some(t) = tree() else { return };
    if t.dead {
        return;
    }
    t.next_scan = now_ticks().wrapping_add(ticks(2000));
    let (slot, ch, ports) = (t.slot, t.ch, t.desc.ports);

    if let Some(bt) = t.bt {
        match port_status(x, slot, ch, bt.port, uart) {
            None => hub_failed(uart),
            Some(s) => {
                t.hub_fail = 0;
                if !s.connected || s.c_connection {
                    uart.write_line("nexusai: bluetooth controller left the hub port");
                    drop_bt(Some(x), uart);
                }
            }
        }
        return;
    }

    for p in 1..=ports {
        let Some(s) = port_status(x, slot, ch, p, uart) else {
            hub_failed(uart);
            return;
        };
        let Some(t) = tree() else { return };
        t.hub_fail = 0;
        let bit = 1u16 << p;
        if s.c_connection {
            let _ = hub_ctl(
                x,
                slot,
                ch,
                hub::clear_port_feature(p, hub::C_PORT_CONNECTION),
                uart,
            );
            // Whatever was there is not there any more: look afresh.
            t.ignored &= !bit;
            t.tries[usize::from(p)] = 0;
        }
        if !s.connected || t.ignored & bit != 0 {
            continue;
        }
        // Debounce (USB 2.0 7.1.7.3: 100 ms of stable connection).
        udelay(100_000);
        match attach(x, p, uart) {
            Attach::Bluetooth => return,
            Attach::Other => {
                if let Some(t) = tree() {
                    t.ignored |= bit;
                }
            }
            Attach::Failed => {
                if let Some(t) = tree() {
                    let n = &mut t.tries[usize::from(p)];
                    *n = n.saturating_add(1);
                    if *n >= 3 {
                        t.ignored |= bit;
                        uart.write(b"  xhci: hub port ");
                        uart.write_dec(u32::from(p));
                        uart.write_line(" given up after 3 attempts (until it changes)");
                    }
                }
            }
        }
    }
}

unsafe fn hub_failed(uart: &mut Uart) {
    let Some(t) = tree() else { return };
    t.hub_fail = t.hub_fail.saturating_add(1);
    if t.hub_fail >= 3 {
        t.dead = true;
        uart.write_line("nexusai: usb hub stopped answering - not asked again this boot");
        // No command reaches a device behind a hub that does not answer.
        drop_bt(None, uart);
    }
}

/// Forget the Bluetooth controller; with a controller handle its slot is
/// given back (Disable Slot stops its endpoints).
unsafe fn drop_bt(x: Option<&mut Xhci>, uart: &mut Uart) {
    let Some(t) = tree() else { return };
    let Some(bt) = t.bt.take() else { return };
    DEFERRED_N = 0;
    if let Some(x) = x {
        disable_slot(x, bt.slot, uart);
    }
    crate::drivers::bt_usb::on_gone();
}

/// Disable Slot (command type 10): the controller frees the slot and stops
/// its endpoints.
unsafe fn disable_slot(x: &mut Xhci, slot: u8, uart: &mut Uart) {
    const TRB_TYPE_DISABLE_SLOT: u32 = 10;
    x.queue_command(0, slot, TRB_TYPE_DISABLE_SLOT);
    let _ = x.wait_event(TRB_TYPE_COMMAND_COMPLETION, uart);
    let dcbaa = core::ptr::addr_of_mut!(DCBAA[x.idx]);
    (*dcbaa).ptrs[usize::from(slot)] = 0;
    flush(dcbaa);
}

/// Reset hub port `port`, address the device on it, and take it when it is
/// a Bluetooth controller.
unsafe fn attach(x: &mut Xhci, port: u8, uart: &mut Uart) -> Attach {
    let Some(t) = tree() else {
        return Attach::Failed;
    };
    let (ci, hslot, hch, hspeed, root_port) = (t.ci, t.slot, t.ch, t.speed, t.root_port);

    // Port reset over the hub (USB 2.0 11.5.1.5): the hub drives the reset
    // and reports its end in the change bit.
    if hub_ctl(
        x,
        hslot,
        hch,
        hub::set_port_feature(port, hub::PORT_RESET),
        uart,
    )
    .is_none()
    {
        return Attach::Failed;
    }
    let mut status = None;
    for _ in 0..50 {
        udelay(10_000);
        let Some(s) = port_status(x, hslot, hch, port, uart) else {
            return Attach::Failed;
        };
        match hub::reset_outcome(&s) {
            None => {}
            Some(ok) => {
                status = Some((s, ok));
                break;
            }
        }
    }
    let _ = hub_ctl(
        x,
        hslot,
        hch,
        hub::clear_port_feature(port, hub::C_PORT_RESET),
        uart,
    );
    let Some((s, true)) = status else {
        uart.write(b"  xhci: hub port ");
        uart.write_dec(u32::from(port));
        uart.write_line(" did not come out of reset enabled");
        return Attach::Failed;
    };
    udelay(10_000); // reset recovery (TRSTRCY)
    let speed = s.speed;
    uart.write(b"  xhci: hub port ");
    uart.write_dec(u32::from(port));
    uart.write(b" device, speed id ");
    uart.write_dec(u32::from(speed));
    uart.write_line("");

    let Some(slot) = x.enable_slot(uart) else {
        return Attach::Failed;
    };
    let ctx = hub::child_slot_context(hslot, hspeed, port, root_port, speed, 1);
    let mut addressed = false;
    for _ in 0..2 {
        if x.address_device_with(slot, ctx, speed, TREE_PIPE, uart) {
            addressed = true;
            break;
        }
        udelay(50_000);
    }
    if !addressed {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }

    // Device descriptor in two stages, as on a root port: eight bytes at the
    // conservative EP0 size, then the size the device states.
    let buf = core::ptr::addr_of_mut!(XFER_BUF[ci]);
    let p = (*buf).b.as_mut_ptr();
    if x.control_in(slot, 0x80, 6, 0x0100, 0, p, 8, TREE_PIPE, uart)
        .is_none()
    {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }
    let mps0 = u16::from((*buf).b[7]).max(8);
    if mps0 > ep0_max_packet_for_speed(speed)
        && !x.evaluate_ep0_max_packet(slot, mps0, TREE_PIPE, uart)
    {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }
    if x.control_in(slot, 0x80, 6, 0x0100, 0, p, 18, TREE_PIPE, uart)
        .is_none()
    {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }
    let vid = u16::from_le_bytes([(*buf).b[8], (*buf).b[9]]);
    let pid = u16::from_le_bytes([(*buf).b[10], (*buf).b[11]]);
    uart.write(b"  xhci: behind hub: vid=0x");
    uart.write_hex_u64(u64::from(vid));
    uart.write(b" pid=0x");
    uart.write_hex_u64(u64::from(pid));
    uart.write_line("");
    crate::kernel::interaction_svc::usb_attach("xhci-hub", vid, pid);

    let cfg = core::ptr::addr_of_mut!(CFG_BUF[ci]);
    let cp = (*cfg).b.as_mut_ptr();
    if x.control_in(slot, 0x80, 6, 0x0200, 0, cp, 9, TREE_PIPE, uart)
        .is_none()
    {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }
    let total = usize::from(u16::from_le_bytes([(*cfg).b[2], (*cfg).b[3]]));
    let cfg_val = (*cfg).b[5];
    let full = total.min((*cfg).b.len());
    let Some(got) = x.control_in(slot, 0x80, 6, 0x0200, 0, cp, full as u16, TREE_PIPE, uart) else {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    };
    let eps = nxbt::usb::find(&(&(*cfg).b)[..got.min(full)]);
    let Some(eps) = eps else {
        uart.write_line(
            "  xhci: behind hub: not a Bluetooth controller - left alone (hubs carry only that)",
        );
        disable_slot(x, slot, uart);
        return Attach::Other;
    };
    if x.control_in(
        slot,
        0x00,
        9,
        u16::from(cfg_val),
        0,
        core::ptr::null_mut(),
        0,
        TREE_PIPE,
        uart,
    )
    .is_none()
    {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }

    let mut bt = Bt {
        slot,
        port,
        vid,
        pid,
        iface: eps.iface,
        evt: Ep::new(eps.evt_in, eps.evt_mps),
        acl_in: Ep::new(eps.acl_in, eps.acl_in_mps),
        acl_out: Ep::new(eps.acl_out, eps.acl_out_mps),
    };
    if !configure_endpoints(x, &bt, speed, eps.evt_interval, uart) {
        disable_slot(x, slot, uart);
        return Attach::Failed;
    }
    DEFERRED_N = 0;
    arm(x, bt.slot, &mut bt.evt, R_EVT);
    arm(x, bt.slot, &mut bt.acl_in, R_IN);
    if let Some(t) = tree() {
        t.bt = Some(bt);
    }
    crate::drivers::bt_usb::on_attached();
    uart.write(b"nexusai: bluetooth controller on hub port ");
    uart.write_dec(u32::from(port));
    uart.write(b" (events ep dci ");
    uart.write_dec(u32::from(bt.evt.dci));
    uart.write(b", data in ");
    uart.write_dec(u32::from(bt.acl_in.dci));
    uart.write(b", data out ");
    uart.write_dec(u32::from(bt.acl_out.dci));
    uart.write_line(")");
    Attach::Bluetooth
}

unsafe fn ring_reset(i: usize) -> u64 {
    let ring = core::ptr::addr_of_mut!(BT_RINGS[i]);
    for t in (*ring).t.iter_mut() {
        *t = Trb {
            param: 0,
            status: 0,
            control: 0,
        };
    }
    let base = (ring as usize) as u64;
    (*ring).t[TRBS - 1] = Trb {
        param: base,
        status: 0,
        control: trb_set_type(0, TRB_TYPE_LINK) | (1 << 1) | 1,
    };
    flush(ring);
    base
}

/// One Configure Endpoint adding the three endpoints.
unsafe fn configure_endpoints(
    x: &mut Xhci,
    bt: &Bt,
    speed: u8,
    evt_interval: u8,
    uart: &mut Uart,
) -> bool {
    let stride = x.ctx_size / 4;
    let (r_evt, r_in, r_out) = (ring_reset(R_EVT), ring_reset(R_IN), ring_reset(R_OUT));
    let dcis = [bt.evt.dci, bt.acl_in.dci, bt.acl_out.dci];
    if dcis.iter().any(|d| !(2..=31).contains(d)) {
        return false;
    }
    let top = dcis.iter().copied().max().unwrap_or(1);
    let add = dcis.iter().fold(1u32, |m, d| m | (1u32 << d));

    let inp = core::ptr::addr_of_mut!(INPUT_CTX[x.idx][TREE_PIPE]);
    for w in (*inp).w.iter_mut() {
        *w = 0;
    }
    Xhci::place_ctx(inp, 0, build_input_control_context(add), stride);
    Xhci::place_ctx(
        inp,
        1,
        hub::with_context_entries(held_slot(x, TREE_PIPE), top),
        stride,
    );
    // Interval field: a full / low speed interrupt endpoint counts frames
    // (`ls_fs_interval`), a high-speed one states the exponent less one.
    let interval = if speed == hub::SPEED_HIGH {
        evt_interval.clamp(1, 16) - 1
    } else {
        Xhci::ls_fs_interval(evt_interval)
    };
    Xhci::place_ctx(
        inp,
        1 + usize::from(bt.evt.dci),
        build_interrupt_in_context(r_evt, bt.evt.mps, interval, true),
        stride,
    );
    Xhci::place_ctx(
        inp,
        1 + usize::from(bt.acl_in.dci),
        build_bulk_in_context(r_in, bt.acl_in.mps, 0, u32::from(bt.acl_in.mps), true),
        stride,
    );
    Xhci::place_ctx(
        inp,
        1 + usize::from(bt.acl_out.dci),
        hub::bulk_out_context(r_out, bt.acl_out.mps, true),
        stride,
    );
    flush(inp);
    x.queue_command((inp as usize) as u64, bt.slot, TRB_TYPE_CONFIGURE_ENDPOINT);
    let cc = x
        .wait_event(TRB_TYPE_COMMAND_COMPLETION, uart)
        .map_or(0xFF, |(s, _)| event_completion_code(s));
    uart.write(b"  xhci: bluetooth endpoints cc=");
    uart.write_dec(u32::from(cc));
    uart.write_line("");
    cc == COMP_SUCCESS
}

/// Put one TRB on a ring and ring the endpoint's doorbell.
unsafe fn push(x: &Xhci, slot: u8, ep: &mut Ep, ring_i: usize, buf: usize, len: usize) {
    let ring = core::ptr::addr_of_mut!(BT_RINGS[ring_i]);
    (*ring).t[ep.enq] = build_normal_trb(buf as u64, len as u16, ep.cycle, true);
    flush(ring);
    if let Some(link) = ring_advance(&mut ep.enq, &mut ep.cycle, (*ring).t[TRBS - 1].control) {
        (*ring).t[TRBS - 1].control = link;
        flush(ring);
    }
    w32(x.db + usize::from(slot) * 4, u32::from(ep.dci));
}

fn in_buf(ring_i: usize) -> (usize, usize) {
    if ring_i == R_EVT {
        (core::ptr::addr_of!(BT_EVT) as usize, EVT_BUF)
    } else {
        (core::ptr::addr_of!(BT_ACL) as usize, ACL_IN_BUF)
    }
}

/// Arm one IN endpoint with a transfer of whole packets: it ends at the
/// first short packet (one HCI packet) or when the buffer is full.
unsafe fn arm(x: &Xhci, slot: u8, ep: &mut Ep, ring_i: usize) {
    if ep.armed || ep.mps == 0 {
        return;
    }
    let (buf, cap) = in_buf(ring_i);
    let len = cap / usize::from(ep.mps) * usize::from(ep.mps);
    if len == 0 {
        return;
    }
    crate::arch::aarch64::flush_data_cache_range(buf, buf + len);
    ep.armed = true;
    ep.armed_len = len;
    push(x, slot, ep, ring_i, buf, len);
}

/// One completion of the Bluetooth device.
unsafe fn handle(x: &mut Xhci, status: u32, control: u32, uart: &mut Uart) {
    let Some(t) = tree() else { return };
    let Some(bt) = t.bt.as_mut() else { return };
    let dci = ((control >> 16) & 0x1F) as u8;
    let cc = event_completion_code(status);
    let (ep, ring_i) = if dci == bt.evt.dci {
        (&mut bt.evt, R_EVT)
    } else if dci == bt.acl_in.dci {
        (&mut bt.acl_in, R_IN)
    } else {
        // A late completion of a send that had timed out: nothing to do.
        return;
    };
    ep.armed = false;
    const CC_STOPPED: u8 = 26;
    const CC_STOPPED_LENGTH_INVALID: u8 = 27;
    if cc == CC_STOPPED || cc == CC_STOPPED_LENGTH_INVALID {
        // Our own recovery stopped the endpoint; the dequeue pointer was
        // moved past the transfer, so it is simply armed again.
        return;
    }
    if cc == COMP_SUCCESS || cc == CC_SHORT_PACKET {
        ep.errors = 0;
        let n = hub::received(ep.armed_len, status);
        let (buf, _) = in_buf(ring_i);
        crate::arch::aarch64::invalidate_data_cache_range(buf, buf + ep.armed_len);
        let data = core::slice::from_raw_parts(buf as *const u8, n);
        let is_evt = ring_i == R_EVT;
        if is_evt {
            RX_EVT_BYTES.fetch_add(n as u64, Ordering::Relaxed);
        } else {
            RX_ACL_BYTES.fetch_add(n as u64, Ordering::Relaxed);
        }
        // Packet by packet: an HCI packet ends on a short USB packet or on a
        // full one, and the next starts on a packet boundary - so a transfer
        // holding two of them back to back is split where the stream
        // assembler expects it.
        for chunk in data.chunks(usize::from(ep.mps).max(1)) {
            crate::drivers::bt_usb::on_chunk(is_evt, chunk);
        }
        return;
    }
    // Stall, babble, transaction error: clear the endpoint and go on; a
    // device that keeps failing is given up.
    RX_ERRORS.fetch_add(1, Ordering::Relaxed);
    LAST_RX_CC.store(u32::from(cc), Ordering::Relaxed);
    ep.errors = ep.errors.saturating_add(1);
    let (slot, enq, cycle, errors) = (bt.slot, ep.enq, ep.cycle, ep.errors);
    let deq = core::ptr::addr_of!((*core::ptr::addr_of!(BT_RINGS[ring_i])).t[enq]) as usize as u64;
    let _ = x.recover_ep(slot, dci, deq, cycle, uart);
    if errors >= 8 {
        uart.write_line("nexusai: bluetooth controller endpoint keeps failing - dropped");
        drop_bt(Some(x), uart);
    }
}

/// Collect completions, keep the IN endpoints armed, look at the hub's
/// ports when it is time.  Called from `usb_xhci::poll` under its guard.
pub(super) unsafe fn pump() {
    let Some(t) = tree() else { return };
    let ci = t.ci;
    let hub_slot = t.slot;
    let Some(x) = (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[ci].as_mut() else {
        return;
    };
    let mut uart = Uart::new();

    // 1) What other waits met first.
    let n = DEFERRED_N;
    DEFERRED_N = 0;
    for i in 0..n.min(DEFER_MAX) {
        let (status, control) = (*core::ptr::addr_of!(DEFERRED))[i];
        handle(x, status, control, &mut uart);
    }

    // 2) The event ring.  Another live device's completion is left for its
    // own pump (the rule of `service_one`); everything else is consumed.
    for _ in 0..32 {
        let e = x.evt_head();
        if (e.control & 1 != 0) != x.evt_cycle {
            break;
        }
        if trb_type(e.control) != TRB_TYPE_TRANSFER_EVENT {
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).noise_events += 1;
            x.evt_retire();
            continue;
        }
        let slot = event_slot_id(e.control);
        if owns_slot(ci, slot) {
            x.evt_retire();
            handle(x, e.status, e.control, &mut uart);
            continue;
        }
        if slot == hub_slot {
            // The hub is only talked to synchronously; a stray completion
            // of it (a timed-out request answering late) blocks nothing.
            x.evt_retire();
            continue;
        }
        if !slot_live(ci, slot) {
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).dead_slot_purged += 1;
            x.evt_retire();
            continue;
        }
        break;
    }

    // 3) One transfer outstanding per IN endpoint.
    if let Some(bt) = tree().and_then(|t| t.bt.as_mut()) {
        let slot = bt.slot;
        arm(x, slot, &mut bt.evt, R_EVT);
        arm(x, slot, &mut bt.acl_in, R_IN);
    }

    // 4) The hub's ports, every two seconds.
    if let Some(t) = tree() {
        if !t.dead && now_ticks() >= t.next_scan {
            scan(x, &mut uart);
        }
    }
}

/// Take the guard and the pieces a send needs.
unsafe fn with_bt<R>(f: impl FnOnce(&mut Xhci, &mut Bt, &mut Uart) -> R) -> Option<R> {
    let _guard = XhciPollGuard::try_acquire()?;
    let t = tree()?;
    let ci = t.ci;
    let bt = t.bt.as_mut()?;
    let x = (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[ci].as_mut()?;
    let mut uart = Uart::new();
    Some(f(x, bt, &mut uart))
}

/// Send one HCI command: a class request to the interface on the control
/// endpoint (`bmRequestType` 0x20, request 0), the command as its data.
pub fn bt_send_command(cmd: &[u8]) -> bool {
    if cmd.len() < 3 || cmd.len() > CMD_MAX {
        return false;
    }
    let ok = unsafe {
        with_bt(|x, bt, uart| {
            let out = core::ptr::addr_of_mut!(BT_OUT);
            (&mut (*out).b)[..cmd.len()].copy_from_slice(cmd);
            x.control_in(
                bt.slot,
                nxbt::usb::CMD_REQUEST_TYPE,
                0,
                0,
                u16::from(bt.iface),
                (*out).b.as_mut_ptr(),
                cmd.len() as u16,
                TREE_PIPE,
                uart,
            )
            .is_some()
        })
        .unwrap_or(false)
    };
    if ok {
        TX_CMDS.fetch_add(1, Ordering::Relaxed);
    } else {
        TX_FAILS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

/// Send one HCI data packet on the bulk OUT endpoint and wait for it.
pub fn bt_send_acl(pkt: &[u8]) -> bool {
    if pkt.len() < 4 || pkt.len() > OUT_BUF {
        return false;
    }
    let ok = unsafe {
        with_bt(|x, bt, uart| {
            let out = core::ptr::addr_of_mut!(BT_OUT);
            (&mut (*out).b)[..pkt.len()].copy_from_slice(pkt);
            let buf = (*out).b.as_ptr() as usize;
            crate::arch::aarch64::flush_data_cache_range(buf, buf + pkt.len());
            let slot = bt.slot;
            let dci = bt.acl_out.dci;
            push(x, slot, &mut bt.acl_out, R_OUT, buf, pkt.len());
            let done = x
                .wait_transfer_event_for(slot, dci, uart)
                .map(|(s, _)| event_completion_code(s));
            if done == Some(COMP_SUCCESS) {
                return true;
            }
            // Timed out or failed: move the endpoint past the transfer so the
            // next one starts clean.
            let enq = bt.acl_out.enq;
            let cycle = bt.acl_out.cycle;
            let deq =
                core::ptr::addr_of!((*core::ptr::addr_of!(BT_RINGS[R_OUT])).t[enq]) as usize as u64;
            let _ = x.recover_ep(slot, dci, deq, cycle, uart);
            false
        })
        .unwrap_or(false)
    };
    if ok {
        TX_ACL.fetch_add(1, Ordering::Relaxed);
    } else {
        TX_FAILS.fetch_add(1, Ordering::Relaxed);
    }
    ok
}

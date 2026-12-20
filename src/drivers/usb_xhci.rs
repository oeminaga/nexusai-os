//! xHCI host controller operation for RK3588 DWC3. See plan
//! docs/superpowers/plans/2026-06-17-rk3588-usb-hid-keyboard-mouse.md.
#![allow(dead_code)]

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

static HID_TRANSFER_COMPLETIONS: AtomicU64 = AtomicU64::new(0);
static HID_TRANSFER_ARMS: AtomicU64 = AtomicU64::new(0);
static HID_TRANSFER_ERRORS: AtomicU64 = AtomicU64::new(0);
static HID_FORCE_REARMS: AtomicU64 = AtomicU64::new(0);
static HID_KEY_REPORTS: AtomicU64 = AtomicU64::new(0);
static HID_KEY_DIFFS: AtomicU64 = AtomicU64::new(0);
static FIRST_HID_ARM_LOGGED: AtomicBool = AtomicBool::new(false);
static FIRST_HID_TRANSFER_LOGGED: AtomicBool = AtomicBool::new(false);
static FIRST_HID_KEY_REPORT_LOGGED: AtomicBool = AtomicBool::new(false);
static FIRST_HID_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);
static POLL_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
// Diagnostic: confirm the new EP0 stall-recovery path actually ran on-board.
static FIRST_EP0_RECOVER_LOGGED: AtomicBool = AtomicBool::new(false);
/// One-shot log latch for the EP0 TIMEOUT recovery path (2026-09-22).
static FIRST_EP0_TIMEOUT_LOGGED: AtomicBool = AtomicBool::new(false);
// Diagnostic: bitmask of DCIs that have completed at least one transfer, so we
// can see whether the keyboard endpoints (dci=5/7) EVER fire vs only the mouse.
static HID_DCI_SEEN: AtomicU64 = AtomicU64::new(0);
// 2026-10-26 report-protocol keyboard fallback: reports dropped because the
// keyboard stayed in REPORT protocol (SET_PROTOCOL(boot) failed at
// enumeration) and its report is wider than the boot layout with no Report ID
// to strip (NKRO-bitmap class) — feeding those bytes to the boot differ
// decodes bitmap bytes as phantom usages, so they are counted and dropped.
static HID_REPORTPROTO_SKIPS: AtomicU64 = AtomicU64::new(0);
static FIRST_REPORTPROTO_LOGGED: AtomicBool = AtomicBool::new(false);

const HID_ARM_TIMEOUT_POLLS: u32 = 20_000;

/// Append bytes to a stack buffer cursor (clamped to capacity) — for building
/// a one-line `console_log::status_note` without alloc (2026-10-27).
fn push_str(buf: &mut [u8], n: &mut usize, s: &[u8]) {
    let room = buf.len().saturating_sub(*n);
    let take = room.min(s.len());
    buf[*n..*n + take].copy_from_slice(&s[..take]);
    *n += take;
}

/// Format a u32 as decimal into a byte buffer, returning the byte count.
fn fmt_u32(mut value: u32, buf: &mut [u8]) -> usize {
    if value == 0 {
        if !buf.is_empty() {
            buf[0] = b'0';
        }
        return 1.min(buf.len());
    }
    let mut tmp = [0u8; 10];
    let mut i = 0;
    while value > 0 {
        tmp[i] = b'0' + (value % 10) as u8;
        value /= 10;
        i += 1;
    }
    let len = core::cmp::min(i, buf.len());
    for j in 0..len {
        buf[j] = tmp[i - 1 - j];
    }
    len
}

#[repr(C, align(16))]
#[derive(Copy, Clone, Default)]
pub struct Trb {
    pub param: u64,
    pub status: u32,
    pub control: u32,
}

pub const TRB_TYPE_NORMAL: u32 = 1;
pub const TRB_TYPE_SETUP: u32 = 2;
pub const TRB_TYPE_DATA: u32 = 3;
pub const TRB_TYPE_STATUS: u32 = 4;
pub const TRB_TYPE_ISOC: u32 = 5;
pub const TRB_TYPE_LINK: u32 = 6;
pub const TRB_TYPE_ENABLE_SLOT: u32 = 9;
pub const TRB_TYPE_ADDRESS_DEVICE: u32 = 11;
pub const TRB_TYPE_CONFIGURE_ENDPOINT: u32 = 12;
pub const TRB_TYPE_EVALUATE_CONTEXT: u32 = 13;
pub const TRB_TYPE_RESET_ENDPOINT: u32 = 14;
/// Stop Endpoint (xHCI §6.4.3.9): quiesce a running endpoint BEFORE Reset
/// Endpoint / Set TR Dequeue in recovery (2026-10-22, `recover_ep` — the old
/// sequence skipped it, spec-violating).
pub const TRB_TYPE_STOP_ENDPOINT: u32 = 15;
pub const TRB_TYPE_SET_TR_DEQUEUE: u32 = 16;
pub const TRB_TYPE_TRANSFER_EVENT: u32 = 32;
pub const TRB_TYPE_COMMAND_COMPLETION: u32 = 33;
pub const TRB_TYPE_PORT_STATUS_CHANGE: u32 = 34;
/// Host Controller Event — the controller reporting about itself. Completion
/// code 21 on one of these is Event Ring Full: the ring overflowed and
/// events were lost.
pub const TRB_TYPE_HOST_CONTROLLER_EVENT: u32 = 37;
pub const CC_EVENT_RING_FULL: u8 = 21;

pub const CC_SUCCESS: u8 = 1;
pub const CC_SHORT_PACKET: u8 = 13;

#[inline]
pub fn trb_type(control: u32) -> u32 {
    (control >> 10) & 0x3F
}
#[inline]
pub fn trb_set_type(control: u32, ty: u32) -> u32 {
    (control & !(0x3F << 10)) | ((ty & 0x3F) << 10)
}
#[inline]
pub fn trb_cycle(control: u32) -> bool {
    control & 1 != 0
}
#[inline]
pub fn event_completion_code(status: u32) -> u8 {
    (status >> 24) as u8
}
#[inline]
pub fn event_slot_id(control: u32) -> u8 {
    (control >> 24) as u8
}

pub fn hid_stats() -> (u64, u64, u64, u64, u64, u64, u64) {
    (
        HID_TRANSFER_ARMS.load(Ordering::Relaxed),
        HID_TRANSFER_COMPLETIONS.load(Ordering::Relaxed),
        HID_TRANSFER_ERRORS.load(Ordering::Relaxed),
        HID_FORCE_REARMS.load(Ordering::Relaxed),
        HID_KEY_REPORTS.load(Ordering::Relaxed),
        HID_KEY_DIFFS.load(Ordering::Relaxed),
        HID_REPORTPROTO_SKIPS.load(Ordering::Relaxed),
    )
}

/// Producer-side ring cursor. The last slot of every ring holds a Link TRB
/// pointing back to slot 0, so usable slots are `[0, size-1)`.
pub struct Ring {
    pub enqueue: usize,
    pub cycle: bool,
    pub size: usize,
}

impl Ring {
    pub fn advance(&mut self) -> bool {
        let c = self.cycle;
        self.enqueue += 1;
        if self.enqueue >= self.size - 1 {
            self.enqueue = 0;
            self.cycle = !self.cycle;
        }
        c
    }
}

/// Advance a producer ring cursor past the slot just written (pure logic —
/// mirrored in `tests/kernel_unit_tests.rs`; keep bit-identical).
///
/// When the cursor reaches the Link-TRB slot (`TRBS - 1`), returns the link
/// control dword updated to the CURRENT pass's cycle bit — the controller
/// only follows a link whose cycle matches its consumer state, so a stale
/// link cycle makes it stop walking the ring after the second wrap (seen
/// on-board as the mouse freezing after exactly 2×63 reports) — then wraps
/// the cursor and toggles the producer cycle for the next pass.
pub fn ring_advance(enq: &mut usize, cycle: &mut bool, link_control: u32) -> Option<u32> {
    ring_advance_sized(enq, cycle, link_control, TRBS)
}

/// Same advance rule with an explicit ring depth (2026-10-22): the video
/// ring runs deeper than the shared `TRBS` (see `VIDEO_TRBS`), and a
/// hardcoded 64-slot wrap would have wrapped the 160-TD isoc fleet mid-ring.
pub fn ring_advance_sized(
    enq: &mut usize,
    cycle: &mut bool,
    link_control: u32,
    size: usize,
) -> Option<u32> {
    *enq += 1;
    if *enq >= size - 1 {
        let new_link = (link_control & !1) | (*cycle as u32);
        *enq = 0;
        *cycle = !*cycle;
        Some(new_link)
    } else {
        None
    }
}

/// Event TRBs per 64-byte cache line (Trb = 16 B; `EventTrbArray` is
/// align(64)).
pub const TRBS_PER_LINE: usize = 4;

/// Address of the 64-byte cache line covering event-ring slot `deq`
/// (2026-10-22, pure — mirrored in `tests/kernel_unit_tests.rs`). Event
/// consumers invalidate ONLY this line per poll; the old full-ring
/// `flush(evt)` CIVAC'd all 1024 TRBs (16 KiB ≈ 256 line ops + DSB SY) on
/// every poll, making the consume rate slower than a DWC3 error storm's
/// event rate — a self-sustaining flood.
pub const fn event_trb_line(ring_base: usize, deq: usize) -> usize {
    ring_base + (deq & !(TRBS_PER_LINE - 1)) * core::mem::size_of::<Trb>()
}

/// Wall-clock budget in arch-counter ticks for a bounded event wait
/// (2026-10-22, pure — mirrored in tests). The old spin budgets counted only
/// EMPTY polls, so under a sustained event flood a "bounded" wait was
/// unbounded in wall time — the idle-console wedge (watchdog fired, recovery
/// started, console permanently dead) was `recover_ep`'s command-completion
/// wait spinning forever in exactly such a flood. `freq_hz == 0` yields 0 —
/// callers fall back to the legacy spin budget there.
pub const fn wait_budget_ticks(freq_hz: u64, ms: u64) -> u64 {
    freq_hz.saturating_mul(ms) / 1000
}

/// Deadline check for the bounded waits; `wrapping_sub` so a counter wrap
/// mid-wait can't wedge the wait off (pure — mirrored in tests).
pub fn wait_expired(now: u64, start: u64, budget_ticks: u64) -> bool {
    now.wrapping_sub(start) >= budget_ticks
}

// ─── Context and TRB builder functions ───────────────────────────────────────

/// Returns the EP0 max packet size for a given port speed code.
///
/// Speed codes are the xHCI PORTSC Port Speed ID (PSI) encoding (xHCI
/// §7.2.2.1.1), which is what the slot context's Speed field takes:
///   1=Full, 2=Low, 3=High, 4=Super (SuperSpeed).
/// Low and Full speed devices both use 8 bytes; the driver must re-read the
/// real value from the device descriptor for Full speed after the first
/// `GET_DESCRIPTOR(Device, 8)` exchange.
pub fn ep0_max_packet_for_speed(speed: u8) -> u16 {
    match speed {
        3 => 64,  // High speed
        4 => 512, // SuperSpeed
        _ => 8,   // Full (1) or Low (2), or unknown
    }
}

/// Builds an Input Control Context (32-byte / 8-word form).
///
/// xHCI §6.2.5.1: word[0] = Drop Context Flags (D0–D31), word[1] = Add
/// Context Flags (A0–A31).  A0 = slot, A1 = EP0 (endpoint 0), A2 = EP1-OUT, …
/// The builder sets only the Add flags; Drop flags are left zero (not used for
/// Address Device or Configure Endpoint with new contexts).
pub fn build_input_control_context(add_flags: u32) -> [u32; 8] {
    let mut w = [0u32; 8];
    w[0] = 0; // Drop context flags
    w[1] = add_flags; // Add context flags
    w
}

/// Builds a Slot Context (32-byte / 8-word form, §6.2.2).
///
/// word[0] bits[19:0]  = route string (topology)
///         bits[23:20] = speed (same encoding as PORTSC)
///         bits[31:27] = Context Entries (number of valid EP contexts)
/// word[1] bits[23:16] = Root Hub Port Number
pub fn build_slot_context(route: u32, speed: u8, root_port: u8, context_entries: u8) -> [u32; 8] {
    let mut w = [0u32; 8];
    w[0] =
        (route & 0xFFFFF) | ((speed as u32 & 0xF) << 20) | ((context_entries as u32 & 0x1F) << 27);
    // Root Hub Port Number is DWORD1 bits [23:16] (<<16), NOT [31:24]. Bits
    // [31:24] are "Number of Ports" (hub devices only). U-Boot xhci-mem.c:840.
    w[1] = (root_port as u32) << 16;
    w
}

/// Builds an EP0 (Control) Endpoint Context (32-byte / 8-word form, §6.2.3).
///
/// word[1] bits[5:3]   = EP Type = 4 (Control)
///         bits[2:1]   = CErr = 3 (3 retries before error)
///         bits[31:16] = Max Packet Size
/// word[2] = low 32 bits of TR Dequeue Pointer | DCS (bit 0 = cycle state)
/// word[3] = high 32 bits of TR Dequeue Pointer
pub fn build_ep0_context(tr_dequeue_phys: u64, max_packet: u16, cycle: bool) -> [u32; 8] {
    let mut w = [0u32; 8];
    // EP Type = Control (4) in bits[5:3], CErr = 3 in bits[2:1]
    let ep_type: u32 = 4; // Control
    let cerr: u32 = 3;
    w[1] = (ep_type << 3) | (cerr << 1) | ((max_packet as u32) << 16);
    w[2] = (tr_dequeue_phys as u32) | (cycle as u32);
    w[3] = (tr_dequeue_phys >> 32) as u32;
    w
}

/// Patch ONLY the Max Packet Size field (word[1] bits[31:16]) of an 8-word
/// endpoint context in place, leaving EP Type/CErr and the TR Dequeue
/// Pointer untouched. Used by the Evaluate Context EP0-mps fixup (2026-08-21)
/// after the stage-1 8-byte device-descriptor read reveals the real
/// `bMaxPacketSize0`: the input context is a copy of the live output context
/// with just this one field changed.
pub fn set_ep_context_max_packet(w: &mut [u32; 8], max_packet: u16) {
    w[1] = (w[1] & 0x0000_FFFF) | ((max_packet as u32) << 16);
}

/// Builds an Interrupt IN Endpoint Context (32-byte / 8-word form, §6.2.3).
///
/// word[0] bits[23:16] = Interval (bInterval from endpoint descriptor)
/// word[1] bits[5:3]   = EP Type = 7 (Interrupt IN)
///         bits[2:1]   = CErr = 3
///         bits[31:16] = Max Packet Size
/// word[2] = low 32 bits of TR Dequeue Pointer | DCS
/// word[3] = high 32 bits of TR Dequeue Pointer
/// word[4] bits[31:16] = Max ESIT Payload (= mps for LS/FS/HS interrupt)
///         bits[15:0]  = Average TRB Length (= mps; one packet per service
///                       interval, matching Linux xhci_endpoint_init)
///
/// dw4 was left zero until 2026-09-25; this DWC3 starves endpoints with a
/// zero Max ESIT Payload (documented for isoc 2026-09-18 in
/// build_isoch_in_context), so the spec/Linux fields are written here too.
pub fn build_interrupt_in_context(
    tr_dequeue_phys: u64,
    max_packet: u16,
    interval: u8,
    cycle: bool,
) -> [u32; 8] {
    let mut w = [0u32; 8];
    w[0] = (interval as u32) << 16;
    let ep_type: u32 = 7; // Interrupt IN
    let cerr: u32 = 3;
    w[1] = (ep_type << 3) | (cerr << 1) | ((max_packet as u32) << 16);
    w[2] = (tr_dequeue_phys as u32) | (cycle as u32);
    w[3] = (tr_dequeue_phys >> 32) as u32;
    w[4] = ((max_packet as u32) << 16) | (max_packet as u32);
    w
}

/// Builds a Bulk IN Endpoint Context (32-byte / 8-word form, §6.2.3) for the
/// video-streaming path (usb_uvc). Layout per Linux `xhci.h`
/// (`MAX_BURST(p) << 8`, `MAX_PACKET(p) << 16` in ep_info2):
///
/// word[0] bits[23:16] = Interval = 0 (bulk ignores it)
/// word[1] bits[5:3]   = EP Type = 6 (Bulk IN)
///         bits[2:1]   = CErr = 3
///         bits[15:8]  = Max Burst Size (SS only; 0 for FS/HS)
///         bits[31:16] = Max Packet Size
/// word[4] bits[15:0]  = Avg TRB Length (bytes)
///         bits[31:16] = MaxESITPayload low 16 (SS: mps×(burst+1); FS/HS: mps)
/// word[2]/[3]         = TR Dequeue Pointer | DCS
pub fn build_bulk_in_context(
    tr_dequeue_phys: u64,
    max_packet: u16,
    max_burst: u8,
    max_esit_payload: u32,
    cycle: bool,
) -> [u32; 8] {
    let mut w = [0u32; 8];
    let ep_type: u32 = 6; // Bulk IN
    let cerr: u32 = 3;
    w[1] = (ep_type << 3)
        | (cerr << 1)
        | (((max_burst as u32) & 0xFF) << 8)
        | ((max_packet as u32) << 16);
    w[2] = (tr_dequeue_phys as u32) | (cycle as u32);
    w[3] = (tr_dequeue_phys >> 32) as u32;
    w[4] = (max_packet.min(max_esit_payload as u16) as u32 & 0xFFFF) << 16
        | (max_packet as u32 & 0xFFFF);
    w
}

/// Builds an Isochronous IN Endpoint Context (§6.2.3 Table 6-7, Linux
/// xhci_endpoint_init) for the video-streaming path. `mps_raw` is the
/// endpoint descriptor's RAW wMaxPacketSize: bits [10:0] = Max Packet Size
/// (context w1[31:16]); bits [12:11] = HS high-bandwidth additional
/// transactions → Max Burst Size (context w1[15:8] — the burst lives HERE
/// at HS, not in Mult). `mult` is the SS companion bMult (context
/// w0[9:8], SS only; 0 at FS/HS). `interval` is the CONTEXT encoding
/// (bInterval−1, see hs_isoch_interval). Max ESIT Payload =
/// mps×(maxburst+1)×(mult+1 at SS): hi 8 bits in dw0[31:24], lo 16 in
/// dw4[31:16]; Average TRB Length = MEP in dw4[15:0] — written at ALL
/// speeds (xhci-mem.c sets avg_trb_len = max_esit_payload for isoc).
///
/// 2026-09 MS2109 bring-up notes: (1) this DWC3 CONTEXT_STATE_ERRORs
/// (cc=17) an isoc context with CErr≠0 — the spec ignores CErr for isoc,
/// several xHCs demand 0; kept. (2) The earlier "word[4] = 0 on USB2"
/// workaround was WITHDRAWN 2026-09-18: a zero Max ESIT Payload starves
/// isoc scheduling outright; the spec/Linux fields are required.
pub fn build_isoch_in_context(
    tr_dequeue_phys: u64,
    mps_raw: u16,
    interval: u8,
    mult: u8,
    ss: bool,
    ss_burst: u8,
    cycle: bool,
) -> [u32; 8] {
    let mps = u32::from(mps_raw & 0x7FF);
    // HS high-bandwidth: wMaxPacketSize[12:11] = additional transactions
    // per µframe → Max Burst Size. SS: the companion's bMaxBurst, and Mult
    // on top of it (2026-12-07: this wrote burst 0 at SS, so a bursting
    // SuperSpeed camera overran every service interval; Linux
    // xhci_endpoint_init takes bMaxBurst here. BOARD-UNVERIFIED).
    let max_burst = if ss {
        u32::from(ss_burst & 0x0F)
    } else {
        u32::from((mps_raw >> 11) & 0x3)
    };
    let esit = mps * (max_burst + 1) * if ss { u32::from(mult) + 1 } else { 1 };
    let mut w = [0u32; 8];
    w[0] =
        ((interval as u32) << 16) | (((esit >> 16) & 0xFF) << 24) | ((u32::from(mult) & 0x3) << 8);
    let ep_type: u32 = 5; // Isochronous IN
    let cerr: u32 = 0; // isoc: xHCs reject nonzero CErr
    w[1] = (ep_type << 3) | (cerr << 1) | (max_burst << 8) | (mps << 16);
    w[2] = (tr_dequeue_phys as u32) | (cycle as u32);
    w[3] = (tr_dequeue_phys >> 32) as u32;
    // dw4[31:16] = Max ESIT Payload LO, dw4[15:0] = Average TRB Length = MEP
    // — at ALL speeds.
    w[4] = ((esit & 0xFFFF) << 16) | (esit & 0xFFFF);
    w
}

/// Encode a USB bInterval for a HS/SS isochronous endpoint into the xHCI
/// EP-context Interval field: the context wants bInterval−1 (period =
/// 2^Interval µframes; Linux xhci_parse_exponent_interval:
/// clamp(bInterval,1,16)−1). bInterval=1 → 0 = service every µframe.
/// (The 2026-09-17 code passed the raw bInterval — one µframe period late.)
pub fn hs_isoch_interval(b_interval: u8) -> u8 {
    b_interval.clamp(1, 16) - 1
}

/// Builds a Setup Stage TRB (§6.4.1.2.1).
///
/// The 8-byte USB SETUP packet is packed into `param` (param[31:0] = first
/// 4 bytes, param[63:32] = last 4 bytes):
///   byte0 = bmRequestType, byte1 = bRequest,
///   bytes[2:3] = wValue LE, bytes[4:5] = wIndex LE, bytes[6:7] = wLength LE
///
/// status bits[16:0] = Transfer Length = 8 (always for SETUP stage)
/// control: IDT=bit6 (Immediate Data), TRT in bits[17:16], type=SETUP(2),
///          cycle in bit0.
pub fn build_setup_trb(
    bm_request_type: u8,
    b_request: u8,
    w_value: u16,
    w_index: u16,
    w_length: u16,
    cycle: bool,
    trt: u32,
) -> Trb {
    // Pack the 8-byte SETUP packet into param
    let lo: u32 = (bm_request_type as u32) | ((b_request as u32) << 8) | ((w_value as u32) << 16);
    let hi: u32 = (w_index as u32) | ((w_length as u32) << 16);
    let param: u64 = (lo as u64) | ((hi as u64) << 32);

    // Transfer length = 8 in bits[16:0]
    let status: u32 = 8;

    // IDT=bit6, TRT in bits[17:16], type=SETUP(2), cycle=bit0
    let mut control: u32 = 1 << 6; // IDT
    control |= (trt & 0x3) << 16;
    control = trb_set_type(control, TRB_TYPE_SETUP);
    if cycle {
        control |= 1;
    }

    Trb {
        param,
        status,
        control,
    }
}

/// Builds a Data Stage TRB (§6.4.1.2.2).
///
/// param   = buf_phys (physical address of data buffer)
/// status  bits[16:0] = transfer length
/// control: DIR=bit16 (1=IN), type=DATA(3), cycle=bit0
pub fn build_data_trb(buf_phys: u64, len: u16, dir_in: bool, cycle: bool) -> Trb {
    let status: u32 = len as u32;
    let mut control: u32 = 0;
    if dir_in {
        control |= 1 << 16;
    }
    control = trb_set_type(control, TRB_TYPE_DATA);
    if cycle {
        control |= 1;
    }
    Trb {
        param: buf_phys,
        status,
        control,
    }
}

/// Builds a Status Stage TRB (§6.4.1.2.3).
///
/// param   = 0
/// status  = 0
/// control: DIR=bit16 (1=IN), IOC=bit5, type=STATUS(4), cycle=bit0
pub fn build_status_trb(dir_in: bool, cycle: bool, ioc: bool) -> Trb {
    let mut control: u32 = 0;
    if dir_in {
        control |= 1 << 16;
    }
    if ioc {
        control |= 1 << 5;
    }
    control = trb_set_type(control, TRB_TYPE_STATUS);
    if cycle {
        control |= 1;
    }
    Trb {
        param: 0,
        status: 0,
        control,
    }
}

/// Builds a Normal TRB (§6.4.1.1) — used for bulk and interrupt data transfers.
///
/// param   = buf_phys (physical address of data buffer)
/// status  bits[16:0] = transfer length
/// control: IOC=bit5, type=NORMAL(1), cycle=bit0
pub fn build_normal_trb(buf_phys: u64, len: u16, cycle: bool, ioc: bool) -> Trb {
    let status: u32 = len as u32;
    let mut control: u32 = 0;
    if ioc {
        control |= 1 << 5;
    }
    control = trb_set_type(control, TRB_TYPE_NORMAL);
    if cycle {
        control |= 1;
    }
    Trb {
        param: buf_phys,
        status,
        control,
    }
}

/// Builds an Isochronous TRB (§6.4.1.4) for streaming IN transfers (usb_uvc).
///
/// param   = buf_phys
/// status  bits[16:0] = transfer length
/// control: IOC=bit5, Frame ID=bits[30:20], SIA=bit31, type=ISOC(5),
///          cycle=bit0. TBC/TBSTS stay 0 (high-bandwidth is served by
///          MaxBurst in the endpoint context, not by bursts — HS has no
///          bursts).
///
/// 2026-09-18 root cause of the phase-dependent zero-completion boots on
/// the MS2109: the Frame ID field is in 1-ms FRAMES (the xHC compares it
/// against MFINDEX[13:3]), NOT raw microframes, and TDs outside the
/// [current_frame+IST+1, current_frame+895] window are silently never
/// scheduled (§4.11.2.5; on DWC3: total silence). The SIA path (Linux
/// xhci_queue_isoc_tx_prepare's "schedule immediately after the previous
/// TD") is RETAINED but UNUSED: it made this DWC3 execute TDs back-to-back
/// instead of ESIT-paced (silicon: 72k events/s, 98% cc=4). All isoc TDs
/// are frame-id scheduled (groups of 8 per frame value, §4.11.2.5.1).
pub fn build_isoch_trb(
    buf_phys: u64,
    len: u16,
    frame_id: u16,
    sia: bool,
    cycle: bool,
    ioc: bool,
) -> Trb {
    let status: u32 = len as u32;
    let mut control: u32 = if sia {
        1 << 31 // SIA: schedule immediately after the previous TD
    } else {
        ((frame_id as u32) & 0x7FF) << 20
    };
    if ioc {
        control |= 1 << 5;
    }
    control = trb_set_type(control, TRB_TYPE_ISOC);
    if cycle {
        control |= 1;
    }
    Trb {
        param: buf_phys,
        status,
        control,
    }
}

// ===========================================================================
// Phase 2: live controller bring-up + Enable Slot (port of U-Boot xhci.c /
// xhci-mem.c / xhci-ring.c — see docs/superpowers/specs/
// 2026-06-17-xhci-enumeration-uboot-reference.md). Milestone: controller RUN +
// Enable Slot returns a slot id, proving the CNR gate, scratchpad, command +
// event rings, doorbell, and event-poll mechanics on real silicon.
// ===========================================================================

use crate::kernel::memory as kmem;

// -- operational / capability register offsets (U-Boot xhci.h) --
mod reg {
    pub const CAPLENGTH: usize = 0x00; // [7:0] caplen, [31:16] hciversion
    pub const HCSPARAMS1: usize = 0x04;
    pub const HCSPARAMS2: usize = 0x08;
    pub const HCCPARAMS1: usize = 0x10;
    pub const DBOFF: usize = 0x14;
    pub const RTSOFF: usize = 0x18;
    // operational (relative to op_base = base + caplen)
    pub const USBCMD: usize = 0x00;
    pub const USBSTS: usize = 0x04;
    pub const PAGESIZE: usize = 0x08;
    pub const DNCTRL: usize = 0x14;
    pub const CRCR: usize = 0x18; // 64-bit
    pub const DCBAAP: usize = 0x30; // 64-bit
    pub const CONFIG: usize = 0x38;
    pub const PORTSC_BASE: usize = 0x400;
    pub const PORTSC_STRIDE: usize = 0x10;
}
const CMD_RUN: u32 = 1 << 0;
const CMD_HCRST: u32 = 1 << 1;
const STS_HALT: u32 = 1 << 0;
const STS_CNR: u32 = 1 << 11;
const PORT_CONNECT: u32 = 1 << 0;
const PORT_PE: u32 = 1 << 1;
const PORT_RESET: u32 = 1 << 4;
const PORT_POWER: u32 = 1 << 9;
const PORT_SPEED_MASK: u32 = 0xF << 10;
// PORTSC RW1C change bits (CSC/PEC/WRC/OCC/PRC/PLC/CEC) — mask off before writes.
const PORTSC_RW1C: u32 =
    (1 << 17) | (1 << 18) | (1 << 19) | (1 << 20) | (1 << 21) | (1 << 22) | (1 << 23);
// preserve these on a port write (RO + RWS), matching xhci_port_state_to_neutral
const PORTSC_KEEP: u32 = PORT_CONNECT | PORT_PE | (0xF << 10) | (0xF << 5) | PORT_POWER | (1 << 30);

// DWC3 globals (base + 0xC100)
const DWC3_OFF: usize = 0xC100;
const DWC3_GCTL: usize = 0xC110;
const DWC3_GUCTL1: usize = 0xC11C;
const DWC3_GUSB2PHYCFG0: usize = 0xC200;
const DWC3_GUSB3PIPECTL0: usize = 0xC2C0;
const GCTL_CORESOFTRESET: u32 = 1 << 11;
const DWC3_PHYSOFTRST: u32 = 1 << 31; // PHYSOFTRST bit in GUSB2PHYCFG / GUSB3PIPECTL
const GCTL_PRTCAP_HOST: u32 = 1 << 12; // PRTCAPDIR=1 (host) at [13:12]
const GUSB2PHYCFG_PHYIF: u32 = 1 << 3; // 1 = 16-bit UTMI ("utmi_wide")
const GUSB2PHYCFG_SUSPHY: u32 = 1 << 6;
const GUSB2PHYCFG_ENBLSLPM: u32 = 1 << 8;
const GUSB2PHYCFG_USBTRDTIM_MASK: u32 = 0xF << 10;
const GUSB2PHYCFG_USBTRDTIM_16BIT: u32 = 0x5 << 10; // turnaround for 16-bit UTMI
const GUSB2PHYCFG_U2_FREECLK_EXISTS: u32 = 1 << 30;
const GUCTL1_TX_IPGAP_LINECHECK_DIS: u32 = 1 << 28;

const COMP_SUCCESS: u8 = 1;
/// Context State Error — Reset Endpoint on a not-halted EP returns this;
/// benign for recovery purposes (the EP was already running).
const CC_CONTEXT_STATE: u8 = 19;

/// Event-ring depth. Kept separate from `TRBS` (2026-09-22): the transfer
/// rings hold a TD fleet, but the EVENT ring absorbs every completion the
/// controller posts, and an isochronous endpoint servicing a TD per
/// microframe generates thousands per second. At 64 entries the ring covered
/// ~8 ms of isoc traffic — less than the interval between polls under any
/// real workload — so it overflowed continuously and the controller posted
/// Event Ring Full (CC 21) while events were dropped on the floor. The lost
/// events are what the driver had been tallying as transfer failures.
const EVENT_TRBS: usize = 1024;

const TRBS: usize = 64; // per ring

/// Video-ring depth (2026-10-22): 255 usable slots + link TRB. The shared
/// `TRBS`=64 (63 usable) capped the UVC isoc fleet at 16 TDs = 2 ms of
/// buffer against poll gaps; the fleet is now 160 TDs deep (Linux-matching
/// 20 ms margin, see ISOC_TDS in usb_uvc.rs), so the video ring gets its
/// own array type instead of bloating the CMD/EP0/INT rings that share
/// `TrbArray`.
const VIDEO_TRBS: usize = 256;

#[repr(C, align(64))]
struct ErstEntry {
    seg_addr: u64,
    seg_size: u32,
    rsvd: u32,
}

// Static DMA structures (identity-mapped VA==PA; cache-maintained around use).
#[repr(C, align(64))]
struct Dcbaa {
    ptrs: [u64; 256],
}
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct TrbArray {
    t: [Trb; TRBS],
}
/// The event ring gets its own, much deeper array — see `EVENT_TRBS`.
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct EventTrbArray {
    t: [Trb; EVENT_TRBS],
}
/// The video ring gets its own, deeper array too — see `VIDEO_TRBS`.
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct VideoTrbArray {
    t: [Trb; VIDEO_TRBS],
}
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct CtxArray {
    w: [u32; 33 * 16],
} // up to 33 contexts × 64-byte
#[repr(C, align(4096))]
struct ScratchPages {
    page: [[u8; 4096]; 16],
}

/// Independent controllers driven at once (usb3-otg0 + usb3-otg1 + usb-host2):
/// every DMA structure below is per-controller so a keyboard on one port and
/// a mouse on another each get their own DCBAA/rings/contexts.
const MAX_CTRL: usize = 3;

/// Device channels per controller (2026-09-18 two-device refactor). Each
/// xHCI controller can now host TWO USB devices — a UVC capture dongle and a
/// HID keyboard sharing one controller, so capture is USB-port-location
/// agnostic (the MS2109-class dongle no longer needs its own controller).
/// Channel 0 is the legacy single-device path and behaves exactly as before;
/// channel 1 is claimed by a second `enable_slot` (slot id 2) on an already
/// running controller. EP0 rings / input / device contexts are per-channel
/// because both devices run independent default-control pipes; the command,
/// event, and video rings stay per-controller (xHCI command/event rings are
/// per-interrupter, and only ONE UVC device can exist system-wide so one
/// video ring suffices).
const MAX_CHANNELS: usize = 2;
/// Control pipes per controller (2026-12-19): one per root-port channel plus
/// one for a device BEHIND a hub (`usb_xhci_tree.rs`).  The extra pipe has
/// its own EP0 ring and contexts but no root port, so the hotplug scan and
/// `SLOT` / `PORT` keep counting `MAX_CHANNELS`.
const PIPES: usize = MAX_CHANNELS + 1;
/// The pipe of the device behind the hub.
const TREE_PIPE: usize = MAX_CHANNELS;

const ZERO_TRBS: TrbArray = TrbArray {
    t: [Trb {
        param: 0,
        status: 0,
        control: 0,
    }; TRBS],
};
const ZERO_EVENT_TRBS: EventTrbArray = EventTrbArray {
    t: [Trb {
        param: 0,
        status: 0,
        control: 0,
    }; EVENT_TRBS],
};
const ZERO_VIDEO_TRBS: VideoTrbArray = VideoTrbArray {
    t: [Trb {
        param: 0,
        status: 0,
        control: 0,
    }; VIDEO_TRBS],
};

const ZERO_DCBAA: Dcbaa = Dcbaa { ptrs: [0; 256] };
const ZERO_ERST: [ErstEntry; 1] = [ErstEntry {
    seg_addr: 0,
    seg_size: 0,
    rsvd: 0,
}];
const ZERO_CTX: CtxArray = CtxArray { w: [0; 33 * 16] };
const ZERO_SCRATCH: ScratchPages = ScratchPages {
    page: [[0u8; 4096]; 16],
};

static mut DCBAA: [Dcbaa; MAX_CTRL] = [ZERO_DCBAA; MAX_CTRL];
static mut CMD_RING: [TrbArray; MAX_CTRL] = [ZERO_TRBS; MAX_CTRL];
/// Host Controller Events seen, and the completion code of the most recent
/// one (2026-09-22). Surfaced by `camera diag`: an Event Ring Full here
/// means completions were dropped, and every transfer counter below it is
/// understated by an unknown amount.
static HC_EVENTS: AtomicU64 = AtomicU64::new(0);
static HC_EVENT_LAST_CC: AtomicU32 = AtomicU32::new(0);

/// Read the host-controller-event tally: (count, last completion code).
pub fn hc_event_stats() -> (u64, u32) {
    (
        HC_EVENTS.load(Ordering::Relaxed),
        HC_EVENT_LAST_CC.load(Ordering::Relaxed),
    )
}

static mut EVENT_RING: [EventTrbArray; MAX_CTRL] = [ZERO_EVENT_TRBS; MAX_CTRL];
// EP0 transfer rings are PER CHANNEL (one default-control pipe per device).
static mut EP0_RING: [[TrbArray; PIPES]; MAX_CTRL] = [[ZERO_TRBS; PIPES]; MAX_CTRL];
static mut ERST: [[ErstEntry; 1]; MAX_CTRL] = [ZERO_ERST; MAX_CTRL];
static mut INPUT_CTX: [[CtxArray; PIPES]; MAX_CTRL] = [[ZERO_CTX; PIPES]; MAX_CTRL];
static mut DEV_CTX: [[CtxArray; PIPES]; MAX_CTRL] = [[ZERO_CTX; PIPES]; MAX_CTRL];
static mut SCRATCH_ARRAY: [[u64; 16]; MAX_CTRL] = [[0; 16]; MAX_CTRL];
static mut SCRATCH_PAGES: [ScratchPages; MAX_CTRL] = [ZERO_SCRATCH; MAX_CTRL];
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct XferBuf {
    b: [u8; 256],
}
static mut XFER_BUF: [XferBuf; MAX_CTRL] = [XferBuf { b: [0; 256] }; MAX_CTRL];

/// Full config-descriptor buffer (4 KiB). The 256-byte XFER_BUF dates from
/// the HID-only era; UVC config descriptors (VC + multiple VS alt-settings +
/// class-specific headers) routinely exceed 255 bytes, which silently
/// truncated the parse there. `start_and_enable_slot` reads the config
/// descriptor into this buffer; the UVC claim hook parses the same copy.
#[repr(C, align(64))]
#[derive(Copy, Clone)]
struct CfgBuf {
    b: [u8; 4096],
}
static mut CFG_BUF: [CfgBuf; MAX_CTRL] = [CfgBuf { b: [0; 4096] }; MAX_CTRL];

/// Video-streaming transfer ring (one per controller, claimed by usb_uvc).
/// Separate from the HID interrupt rings: streaming keeps MULTIPLE TRBs
/// outstanding (the single-outstanding-TRB HID invariant documented in
/// poll_ctrl deliberately does not apply here). Deeper than the shared
/// rings — `VIDEO_TRBS` (2026-10-22) — to hold the 160-TD isoc fleet.
static mut VIDEO_RING: [VideoTrbArray; MAX_CTRL] = [ZERO_VIDEO_TRBS; MAX_CTRL];

// Per-HID-endpoint interrupt-IN transfer rings + report buffers (composite
// devices like a kbd+mouse combo have one interrupt endpoint per interface).
// Combo keyboards commonly expose 3+ HID interfaces (boot keyboard + pointer +
// consumer/system-control); the Holtek 04D9:FC61 wired keyboard declares 3.
// MAX_HID=2 silently dropped the third interface, which on some devices carries
// the actual typing keys. 4 covers realistic keyboard+mouse+consumer+system.
const MAX_HID: usize = 4;
static mut INT_RINGS: [[TrbArray; MAX_HID]; MAX_CTRL] = [[ZERO_TRBS; MAX_HID]; MAX_CTRL];
static mut INT_BUFS: [[XferBuf; MAX_HID]; MAX_CTRL] =
    [[XferBuf { b: [0; 256] }; MAX_HID]; MAX_CTRL];

/// Persistent per-endpoint state for continuous main-loop polling.
#[derive(Copy, Clone)]
struct HidEp {
    ep_addr: u8,
    dci: u8,
    proto: u8,
    is_mouse: bool,
    /// Touch-digitizer report layout parsed from this interface's HID report
    /// descriptor during enumeration (usage page 0x0D). When Some, reports go
    /// to the absolute-touch path (inject_touch_abs) instead of the relative
    /// mouse / boot keyboard decoders.
    touch: Option<crate::drivers::usb_hid::DigitizerReport>,
    /// 2026-10-26: SET_PROTOCOL(boot) failed at enumeration — the device is
    /// in REPORT protocol, so poll_ctrl applies the Report-ID fallback
    /// instead of assuming the 8-byte boot layout (see the keyboard branch).
    report_proto: bool,
    /// The fetched HID report descriptor declares at least one Report ID
    /// (usb_hid::descriptor_has_report_id): reports then carry a 1-byte ID
    /// prefix the fallback may strip.
    report_id: bool,
    rlen: u16,
    enq: usize,
    cycle: bool,
    armed: bool,
    armed_polls: u32,
    prev: [u8; 8],
}
pub static mut ACTIVE_XHCI: [Option<Xhci>; MAX_CTRL] = [None, None, None];
static mut HID_EPS: [[Option<HidEp>; MAX_HID]; MAX_CTRL] = [[None; MAX_HID]; MAX_CTRL];

// ── Per-device-channel state (2026-09-18 two-device refactor) ───────────────
// SLOT/PORT are indexed [controller][channel]: the slot id and 1-based root
// port of whatever device owns that channel (0 = channel free). The HID
// interrupt endpoints (HID_EPS, INT_RINGS, INT_BUFS) stay per-CONTROLLER —
// there is at most one HID device per controller, so its endpoints live in
// whichever channel HID_CH points at. The UVC driver keeps its own slot in
// UvcState and identifies itself by port via usb_uvc::on_disconnect(ci, port).
static mut SLOT: [[u8; MAX_CHANNELS]; MAX_CTRL] = [[0; MAX_CHANNELS]; MAX_CTRL];
/// Root port (1-based) of each controller's per-channel device — 0 = free.
static mut PORT: [[u8; MAX_CHANNELS]; MAX_CTRL] = [[0; MAX_CHANNELS]; MAX_CTRL];
/// Which channel holds the HID device; 0xFF = no HID on this controller
/// (either nothing enumerated yet, or the controller is UVC-only).
static mut HID_CH: [u8; MAX_CTRL] = [0xFF; MAX_CTRL];

// ── Hotplug (plug-and-play) ─────────────────────────────────────────────────
// poll() runs a rate-limited port scan so a mouse/keyboard/dongle plugged in
// AFTER boot enumerates on its own, and an unplug tears down only the device
// on that port. Each controller (usb3-otg0, usb3-otg1, usb-host2) hosts up to
// MAX_CHANNELS devices independently, so a UVC dongle on port 1 and a
// keyboard on port 2 of the SAME controller both work (2026-09-18).

/// Controller bases eligible for hotplug scanning. start_and_enable_slot
/// registers every base it is called with (even when no device was found);
/// the array index is the controller's slot in every per-controller static.
static mut HOTPLUG_BASES: [usize; MAX_CTRL] = [0; MAX_CTRL];
/// Per-port connect debounce, one bit per 1-based root port (bit p-1). A
/// connect fires only after the port is seen connected on two consecutive
/// scan ticks (contact-bounce rejection, same as the old single bool).
static mut HOTPLUG_PENDING: [u32; MAX_CTRL] = [0; MAX_CTRL];
/// Per-base counter deadline before which a failed enumeration is not retried.
static mut HOTPLUG_RETRY_AT: [u64; MAX_CTRL] = [0; MAX_CTRL];
/// Counter deadline gating the next scan (~2 Hz — hotplug is human-timescale).
static mut HOTPLUG_NEXT_TICK: u64 = 0;
static HOTPLUG_CONNECTS: AtomicU64 = AtomicU64::new(0);
static HOTPLUG_DISCONNECTS: AtomicU64 = AtomicU64::new(0);
/// Cooldown after a failed hotplug enumeration, in seconds of counter time
/// (steady-state value — see hotplug_fail_cooldown_secs).
const HOTPLUG_FAIL_COOLDOWN_S: u64 = 4;
/// 2026-10-26: window after boot during which a failed enumeration retries
/// after only 1 s instead of 4. The boot-time "keyboard not recognized"
/// intermittents are late-attach/reset-marginality races; parking the port
/// for 4 s on the first failure made a boot miss user-visible at the CLI
/// prompt. Counter ticks start at boot, so `now < freq*60` IS the first
/// minute.
const HOTPLUG_FAST_WINDOW_S: u64 = 60;

/// Cooldown after a failed enumeration, in seconds: 1 s during the first
/// HOTPLUG_FAST_WINDOW_S after boot, then HOTPLUG_FAIL_COOLDOWN_S (pure logic
/// — mirrored in tests/kernel_unit_tests.rs; keep bit-identical). Shared by
/// the OHCI companion driver (usb_ohci.rs) so both host stacks retry a
/// boot-time miss on the same cadence.
pub const fn hotplug_fail_cooldown_secs(now_ticks: u64, freq_hz: u64) -> u64 {
    if now_ticks < freq_hz.saturating_mul(HOTPLUG_FAST_WINDOW_S) {
        1
    } else {
        HOTPLUG_FAIL_COOLDOWN_S
    }
}

/// Snapshot hotplug counters: `(connects, disconnects)`.
pub fn hotplug_stats() -> (u64, u64) {
    (
        HOTPLUG_CONNECTS.load(Ordering::Relaxed),
        HOTPLUG_DISCONNECTS.load(Ordering::Relaxed),
    )
}

/// Hotplug decision for one controller, one scan tick (pure logic — mirrored
/// in tests/kernel_unit_tests.rs; keep bit-identical).
///
/// 2026-09-18 two-device refactor: port-aware replacement for the original
/// single-device `hotplug_decide`. `claimed`/`ccs` are bitmasks of 1-based
/// root ports (bit p−1 ↔ port p): `claimed` = ports already owned by a
/// channel, `ccs` = ports currently reporting Current Connect Status.
/// `pending` is the per-port debounce bitmask, updated in place.
/// `max_devices` = channel capacity (MAX_CHANNELS).
///
/// Per-scan priorities:
///   (a) TEARDOWN FIRST — a claimed port that reads offline on TWO
///       consecutive scans returns `Disconnect(port)`; the first scan only
///       arms it (2026-09-21 — a single transient CCS=0 used to tear down a
///       working device). The caller tears down just that port's channel.
///   (b) CONNECT — if a free channel exists, not in cooldown, and some
///       connected-unclaimed port finished its 2-tick debounce, returns
///       `Connect(port)` for the lowest such port. Sibling ports keep their
///       debounce progress (they may connect on a later tick — one
///       enumeration per tick, matching the old rate limit).
/// One action per tick, exactly like the old function.
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum MultiAction {
    None,
    /// Enumerate the returned 1-based port on a free channel.
    Connect(u8),
    /// Tear down the device on the returned 1-based claimed port.
    Disconnect(u8),
}

pub fn hotplug_decide_multi(
    claimed: u32,
    ccs: u32,
    pending: &mut u32,
    in_cooldown: bool,
    max_devices: usize,
) -> MultiAction {
    // (a) A claimed port that dropped offline: tear down now. (Read failure
    // is handled by the caller skipping the tick, so a dead PORTSC read
    // never produces a spurious disconnect.)
    let dropped = claimed & !ccs;
    if dropped != 0 {
        // Require the drop on TWO consecutive scans before tearing down.
        // Connects already debounce two ticks; a single-sample teardown let
        // ONE transient CCS=0 -- USB2 link recovery, or the bus dip a
        // current-hungry capture dongle (MS2109-class HDMI grabber) causes
        // as it starts isochronous streaming -- destroy a working device,
        // and the re-enumeration that followed could loop, so the dongle
        // never reached the streaming state its LED indicates.
        //
        // `pending`'s bit is free to carry this: it is explicitly
        // meaningless for a claimed port (cleared just below), and a port is
        // never simultaneously claimed and a connect candidate.
        //
        // Cost: at the 0.5 s scan cadence a genuine unplug is noticed one
        // tick later. Nothing reads the torn-down state in between.
        let confirmed = dropped & *pending;
        if confirmed != 0 {
            let port = confirmed.trailing_zeros() as u8 + 1;
            *pending &= !(1 << (port - 1));
            return MultiAction::Disconnect(port);
        }
        // First scan showing them offline: arm and re-check next tick. A
        // port that comes back clears its bit via `*pending &= !claimed`.
        *pending |= dropped;
        return MultiAction::None;
    }
    // Claimed ports are online; their debounce bits are meaningless (the old
    // single-device code cleared `pending` while a device was active).
    *pending &= !claimed;
    let candidates = ccs & !claimed; // connected, unclaimed
    let free = max_devices.saturating_sub(claimed.count_ones() as usize);
    if free == 0 || in_cooldown {
        // Controller full, or a failed enumeration parked this base: never
        // connect, and drop any debounce progress for candidate ports (the
        // old cooldown branch cleared `pending` outright).
        *pending &= !candidates;
        return MultiAction::None;
    }
    // (b) A candidate port that was already pending finished its debounce.
    let ready = candidates & *pending;
    if ready != 0 {
        let port = ready.trailing_zeros() as u8 + 1;
        *pending &= !(1 << (port - 1)); // consumed; siblings keep progress
        return MultiAction::Connect(port);
    }
    // First sighting of these candidate ports: arm their debounce bits.
    // Ports that vanished before debouncing complete are cleared here.
    *pending = (*pending | candidates) & ccs & !claimed;
    MultiAction::None
}

/// Single-device hotplug decision — the pre-2026-09-18 interface, kept
/// UNCHANGED as a thin adapter over `hotplug_decide_multi` because the OHCI
/// companion driver (usb_ohci.rs — deliberately untouched by the two-device
/// refactor) still calls it for the front USB2 ports, whose debounce/cooldown
/// semantics are single-device. One virtual port (bit 0) with max_devices=1;
/// behavior is bit-identical to the original state machine.
#[derive(PartialEq, Debug, Clone, Copy)]
pub enum HotplugAction {
    None,
    Connect,
    Disconnect,
}

pub fn hotplug_decide(
    active_here: bool,
    ccs: bool,
    pending: &mut bool,
    in_cooldown: bool,
) -> HotplugAction {
    let claimed = u32::from(active_here);
    let ccs_m = u32::from(ccs);
    let mut pend_m = u32::from(*pending);
    let r = hotplug_decide_multi(claimed, ccs_m, &mut pend_m, in_cooldown, 1);
    *pending = pend_m & 1 != 0;
    match r {
        MultiAction::None => HotplugAction::None,
        MultiAction::Connect(_) => HotplugAction::Connect,
        MultiAction::Disconnect(_) => HotplugAction::Disconnect,
    }
}

#[inline]
unsafe fn r32(a: usize) -> u32 {
    (a as *const u32).read_volatile()
}
#[inline]
unsafe fn w32(a: usize, v: u32) {
    (a as *mut u32).write_volatile(v);
}
#[inline]
unsafe fn w64(a: usize, v: u64) {
    (a as *mut u32).write_volatile(v as u32);
    ((a + 4) as *mut u32).write_volatile((v >> 32) as u32);
}
#[inline]
unsafe fn r64(a: usize) -> u64 {
    (r32(a) as u64) | ((r32(a + 4) as u64) << 32)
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

/// Hand a foreign-slot transfer event to the usb_uvc deferred-rearm queue
/// (2026-09-18 two-device refactor). While a control/command wait blocks,
/// the OTHER device on this controller (the UVC dongle) keeps streaming; its
/// TD completions must survive until usb_uvc::pump() rearms them, or the
/// streaming fleet would silently drain. No-op without the usb-uvc feature
/// (then no second device class exists to produce foreign events).
///
/// 2026-12-19: a completion of the device behind a hub (the Bluetooth
/// controller's event / data endpoints) is kept for `tree::pump` the same
/// way - it is tried first, and only what is not its own goes on to usb_uvc.
unsafe fn defer_foreign_transfer(ci: usize, e: &Trb) {
    #[cfg(feature = "bt-usb")]
    if tree::defer(ci, e) {
        return;
    }
    #[cfg(feature = "usb-uvc")]
    {
        let slot = event_slot_id(e.control);
        let dci = ((e.control >> 16) & 0x1F) as u8;
        crate::drivers::usb_uvc::defer_event(ci, slot, dci, e.status, e.param);
    }
    #[cfg(not(any(feature = "usb-uvc", feature = "bt-usb")))]
    let _ = (ci, e);
}

/// Is `slot` still owned by a live device on controller `ci`?
/// (2026-09-18 dead-slot fix, F9.) A transfer event whose slot matches NO
/// live channel is the ghost of a device unplugged with TDs outstanding —
/// left at the head of the shared event ring it head-of-line blocks the
/// OTHER device's pump forever (dongle-unplug froze the USB keyboard and
/// vice versa). SLOT[ci][ch] is cleared at teardown; the UVC claim is
/// cross-checked because its slot id is the streaming owner's identity.
unsafe fn slot_live(ci: usize, slot: u8) -> bool {
    for ch in 0..MAX_CHANNELS {
        if (*core::ptr::addr_of!(SLOT))[ci][ch] == slot {
            return true;
        }
    }
    #[cfg(feature = "usb-uvc")]
    if let Some(s) = crate::drivers::usb_uvc::xhci_state() {
        if s.ctrl == ci && s.slot == slot {
            return true;
        }
    }
    // 2026-12-19: the device behind a hub has a slot but no channel.
    #[cfg(feature = "bt-usb")]
    if tree::owns_slot(ci, slot) {
        return true;
    }
    false
}

/// Event-ring routing tallies (2026-09-18): one flash cycle per datapoint
/// on silicon, so every routing decision in service_one/service_stream/
/// poll_ctrl is counted here and dumped by `camera diag` — this is what
/// distinguishes "the HC never posts video completions" from "we consume
/// them blind".
#[derive(Copy, Clone)]
pub struct XhciDiag {
    /// Transfer event for another LIVE slot left queued for its owner.
    pub foreign_slot_left: u64,
    /// Event whose slot matches no live channel (unplugged-device ghost)
    /// consumed-and-discarded (F9).
    pub dead_slot_purged: u64,
    /// poll_ctrl: event dispatched to a HID endpoint.
    pub hid_events: u64,
    /// poll_ctrl: same-slot non-HID event routed to usb_uvc::inject_event —
    /// the MS2109's HID iface and video endpoint share ONE xHCI slot, so
    /// video completions legitimately surface in the HID path.
    pub uvc_routed_events: u64,
    /// poll_ctrl: non-HID event dropped (no usb-uvc claim for it).
    pub unknown_dci_drops: u64,
    /// Non-transfer events (port-status changes, HC events) consumed by any
    /// of the five event-ring consumers (2026-10-22). A climbing value is a
    /// noise flood — e.g. port-status flapping on a bus-powered dongle —
    /// which before the ServiceEvent split ended the video drain for the
    /// whole poll tick on every noise event (the "one frame then silence"
    /// starvation the liveness watchdog then detected).
    pub noise_events: u64,
}

static mut XHCI_DIAG: XhciDiag = XhciDiag {
    foreign_slot_left: 0,
    dead_slot_purged: 0,
    hid_events: 0,
    uvc_routed_events: 0,
    unknown_dci_drops: 0,
    noise_events: 0,
};

/// Outcome of a non-blocking event-ring service call (2026-10-22). The old
/// `Option` return could not distinguish "ring empty" from "consumed a
/// non-transfer event", so one noise event ended `usb_uvc`'s drain for the
/// whole poll tick — a port-status flood starved video completions
/// indefinitely while the HC was live.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ServiceEvent {
    /// Ring head not owned (empty), or the head is a transfer event owned by
    /// another LIVE device (left queued for its owner — nothing we may do).
    Empty,
    /// A non-transfer event (port status, HC event) or a dead-slot ghost was
    /// consumed and retired — keep draining, this is NOT ring-empty.
    ConsumedNoise,
    /// A transfer event for the requested slot: (slot, dci, status, param).
    Transfer(u8, u8, u32, u64),
}

/// `recover_ep` outcome (2026-10-22 stall forensics): which step of the
/// Stop → (Reset) → Set TR Dequeue sequence failed, surfaced on the
/// `usb_uvc` watchdog's one-line stall report instead of three separate
/// failure lines that scroll away in the recovery spam.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RecoverResult {
    Ok,
    StopFailed,
    ResetFailed,
    SetDeqFailed,
}

impl RecoverResult {
    /// One-word tag for the forensics line.
    pub fn tag(self) -> &'static str {
        match self {
            RecoverResult::Ok => "ok",
            RecoverResult::StopFailed => "stop",
            RecoverResult::ResetFailed => "reset",
            RecoverResult::SetDeqFailed => "setdeq",
        }
    }
}

/// Live xHCI controller handle for the Phase 2 enumeration path.
pub struct Xhci {
    /// Slot into the per-controller statics (DCBAA/rings/contexts/HID state).
    idx: usize,
    base: usize,
    op: usize,
    db: usize,
    rt: usize,
    ctx_size: usize, // 32 or 64 bytes
    max_slots: u8,
    max_ports: u8,
    cmd_enq: usize,
    cmd_cycle: bool,
    evt_deq: usize,
    evt_cycle: bool,
    /// Per-channel EP0 producer cursors (2026-09-18): each device's default
    /// control pipe walks its own EP0_RING[ctrl][ch].
    ch_enq: [usize; PIPES],
    ch_cycle: [bool; PIPES],
}

impl Xhci {
    /// Full bring-up: DWC3 host mode + xHCI reset + rings + scratchpad + RUN.
    /// Returns None on any timeout. Logs each step.
    pub unsafe fn start(
        base: usize,
        idx: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<Xhci> {
        // ---- DWC3 core init (port of dwc3_core_init / xhci-dwc3.c) ----
        // The UTMI PHYIF/USBTRDTIM and the freeclk/GUCTL1 quirks only LATCH when
        // programmed during a core+PHY soft reset (writing them on the live
        // controller is a no-op for PHYIF and stalls the bus for freeclk). So:
        // (1) core soft reset, (2) pulse PHY soft resets, (3) program GUSB2PHYCFG
        // for 16-bit UTMI + clear ENBLSLPM/SUSPHY/U2_FREECLK + GUCTL1 quirk while
        // still under core reset, (4) deassert core reset, (5) host mode.
        let g = r32(base + DWC3_GCTL);
        w32(base + DWC3_GCTL, g | GCTL_CORESOFTRESET);
        let pipe = r32(base + DWC3_GUSB3PIPECTL0);
        w32(base + DWC3_GUSB3PIPECTL0, pipe | DWC3_PHYSOFTRST);
        let p2r = r32(base + DWC3_GUSB2PHYCFG0);
        w32(base + DWC3_GUSB2PHYCFG0, p2r | DWC3_PHYSOFTRST);
        udelay(20_000);
        let pipe = r32(base + DWC3_GUSB3PIPECTL0);
        w32(base + DWC3_GUSB3PIPECTL0, pipe & !DWC3_PHYSOFTRST);
        let p2r = r32(base + DWC3_GUSB2PHYCFG0);
        w32(base + DWC3_GUSB2PHYCFG0, p2r & !DWC3_PHYSOFTRST);
        udelay(20_000);
        uart.write_line("  xhci: dwc3 core+phy reset done");

        // Program UTMI 16-bit + quirks while core is still in soft reset.
        let mut p2 = r32(base + DWC3_GUSB2PHYCFG0);
        p2 &= !(GUSB2PHYCFG_SUSPHY
            | GUSB2PHYCFG_ENBLSLPM
            | GUSB2PHYCFG_U2_FREECLK_EXISTS
            | GUSB2PHYCFG_PHYIF
            | GUSB2PHYCFG_USBTRDTIM_MASK);
        p2 |= GUSB2PHYCFG_PHYIF | GUSB2PHYCFG_USBTRDTIM_16BIT;
        w32(base + DWC3_GUSB2PHYCFG0, p2);
        let g1 = r32(base + DWC3_GUCTL1);
        w32(base + DWC3_GUCTL1, g1 | GUCTL1_TX_IPGAP_LINECHECK_DIS);
        // host2 (blue Type-A): its SuperSpeed PHY is combphy2, which needs
        // the mainline dis_rxdet_inp3 quirk or it never detects a device
        // (2026-12-07; see `combphy_rk3588::dwc3_pipectl_for_combphy`).
        if base == kmem::RK3588_USB_HOST2_XHCI_BASE {
            let pipe = r32(base + DWC3_GUSB3PIPECTL0);
            let neu = crate::drivers::combphy_rk3588::dwc3_pipectl_for_combphy(pipe);
            w32(base + DWC3_GUSB3PIPECTL0, neu);
            uart.write(b"  xhci: host2 pipectl 0x");
            uart.write_hex_u64(u64::from(pipe));
            uart.write(b" -> 0x");
            uart.write_hex_u64(u64::from(r32(base + DWC3_GUSB3PIPECTL0)));
            uart.write_line(" (rxdet-in-P3 off)");
        }

        // Deassert core soft reset, then set host mode.
        let g = r32(base + DWC3_GCTL);
        w32(base + DWC3_GCTL, g & !GCTL_CORESOFTRESET);
        let gctl = r32(base + DWC3_GCTL);
        w32(base + DWC3_GCTL, (gctl & !(0x3 << 12)) | GCTL_PRTCAP_HOST);
        udelay(5000);
        uart.write_line("  xhci: dwc3 cfg done (phyif=16bit, host, freeclk/guctl1)");

        let cap = r32(base + reg::CAPLENGTH);
        let op = base + (cap & 0xFF) as usize;
        let hccp = r32(base + reg::HCCPARAMS1);
        let ctx_size = if hccp & (1 << 2) != 0 { 64 } else { 32 };
        let hcs1 = r32(base + reg::HCSPARAMS1);
        let max_slots = (hcs1 & 0xFF) as u8;
        let max_ports = ((hcs1 >> 24) & 0xFF) as u8;
        let hcs2 = r32(base + reg::HCSPARAMS2);
        let num_sp = (((hcs2 >> 16) & 0x3E0) | ((hcs2 >> 27) & 0x1F)) as usize;
        let db = base + (r32(base + reg::DBOFF) & !0x3) as usize;
        let rt = base + (r32(base + reg::RTSOFF) & !0x1F) as usize;

        uart.write(b"  xhci: caplen=0x");
        uart.write_hex_u64((cap & 0xFF) as u64);
        uart.write(b" ctxsz=");
        uart.write_dec(ctx_size as u32);
        uart.write(b" slots=");
        uart.write_dec(max_slots as u32);
        uart.write(b" ports=");
        uart.write_dec(max_ports as u32);
        uart.write(b" scratch=");
        uart.write_dec(num_sp as u32);
        uart.write_line("");

        // Halt then reset.
        if r32(op + reg::USBSTS) & STS_HALT == 0 {
            let c = r32(op + reg::USBCMD);
            w32(op + reg::USBCMD, c & !CMD_RUN);
            let mut n = 0;
            while r32(op + reg::USBSTS) & STS_HALT == 0 {
                n += 1;
                if n > 1_000_000 {
                    uart.write_line("  xhci: halt timeout");
                    return None;
                }
                udelay(1);
            }
        }
        w32(op + reg::USBCMD, CMD_HCRST);
        let mut n = 0;
        while r32(op + reg::USBCMD) & CMD_HCRST != 0 {
            n += 1;
            if n > 1_000_000 {
                uart.write_line("  xhci: HCRST timeout");
                return None;
            }
            udelay(1);
        }
        // CNR gate — no doorbell/op writes until clear.
        n = 0;
        while r32(op + reg::USBSTS) & STS_CNR != 0 {
            n += 1;
            if n > 1_000_000 {
                uart.write_line("  xhci: CNR never cleared");
                return None;
            }
            udelay(1);
        }

        // MaxSlotsEn.
        let cfg = r32(op + reg::CONFIG);
        w32(op + reg::CONFIG, (cfg & !0xFF) | max_slots as u32);

        // DCBAA + scratchpad.
        let dcbaa = core::ptr::addr_of_mut!(DCBAA[idx]);
        for p in (*dcbaa).ptrs.iter_mut() {
            *p = 0;
        }
        if num_sp > 0 {
            let cap = core::cmp::min(num_sp, 16);
            let sp = core::ptr::addr_of_mut!(SCRATCH_ARRAY[idx]);
            let pages = core::ptr::addr_of_mut!(SCRATCH_PAGES[idx]);
            for i in 0..cap {
                (*sp)[i] = (&(*pages).page[i] as *const _) as u64;
            }
            flush(pages);
            flush(sp);
            (*dcbaa).ptrs[0] = (sp as *const u64) as u64;
        }
        flush(dcbaa);
        w64(op + reg::DCBAAP, (dcbaa as usize) as u64);

        // Command ring with link TRB at end (toggle cycle), CRCR with RCS=1.
        let cmd = core::ptr::addr_of_mut!(CMD_RING[idx]);
        for t in (*cmd).t.iter_mut() {
            *t = Trb {
                param: 0,
                status: 0,
                control: 0,
            };
        }
        let cmd_base = (cmd as usize) as u64;
        (*cmd).t[TRBS - 1] = Trb {
            param: cmd_base,
            status: 0,
            control: trb_set_type(0, TRB_TYPE_LINK) | (1 << 1) /*toggle cycle*/ | 1, /*cycle*/
        };
        flush(cmd);
        w64(op + reg::CRCR, cmd_base | 1 /*RCS*/);

        // Event ring (no link TRB) + ERST + interrupter 0.
        let evt = core::ptr::addr_of_mut!(EVENT_RING[idx]);
        for t in (*evt).t.iter_mut() {
            *t = Trb {
                param: 0,
                status: 0,
                control: 0,
            };
        }
        flush(evt);
        let erst = core::ptr::addr_of_mut!(ERST[idx]);
        (*erst)[0] = ErstEntry {
            seg_addr: (evt as usize) as u64,
            seg_size: EVENT_TRBS as u32,
            rsvd: 0,
        };
        flush(erst);
        let ir = rt + 0x20; // interrupter 0 register set
        w32(ir + 0x00, 0); // IMAN
        w32(ir + 0x04, 0); // IMOD
        let esz = r32(ir + 0x08) & 0xFFFF_0000;
        w32(ir + 0x08, esz | 1); // ERSTSZ = 1
        w64(ir + 0x18, (evt as usize) as u64 & !0xF); // ERDP
        w64(ir + 0x10, (erst as usize) as u64); // ERSTBA
        w32(op + reg::DNCTRL, 0);

        // RUN.
        let c = r32(op + reg::USBCMD);
        w32(op + reg::USBCMD, c | CMD_RUN);
        n = 0;
        while r32(op + reg::USBSTS) & STS_HALT != 0 {
            n += 1;
            if n > 1_000_000 {
                uart.write_line("  xhci: RUN/HCH-clear timeout");
                return None;
            }
            udelay(1);
        }
        uart.write_line("  xhci: started (running)");

        Some(Xhci {
            idx,
            base,
            op,
            db,
            rt,
            ctx_size,
            max_slots,
            max_ports,
            cmd_enq: 0,
            cmd_cycle: true,
            evt_deq: 0,
            evt_cycle: true,
            ch_enq: [0; PIPES],
            ch_cycle: [true; PIPES],
        })
    }

    /// Enqueue a command TRB and ring doorbell 0.
    unsafe fn queue_command(&mut self, param: u64, slot: u8, ty: u32) {
        let cmd = core::ptr::addr_of_mut!(CMD_RING[self.idx]);
        let ctrl = trb_set_type(0, ty) | ((slot as u32) << 24) | if self.cmd_cycle { 1 } else { 0 };
        (*cmd).t[self.cmd_enq] = Trb {
            param,
            status: 0,
            control: ctrl,
        };
        flush(cmd);
        // advance (slot TRBS-1 is the link TRB; refresh its cycle on wrap)
        if let Some(link) = ring_advance(
            &mut self.cmd_enq,
            &mut self.cmd_cycle,
            (*cmd).t[TRBS - 1].control,
        ) {
            (*cmd).t[TRBS - 1].control = link;
            flush(cmd);
        }
        w32(self.db + 0, 0); // DB[0] = host command doorbell
    }

    /// Read the event-ring head TRB, invalidating ONLY its 64-byte cache
    /// line (2026-10-22): the old `flush(evt)` clean+invalidated the whole
    /// 1024-TRB ring (16 KiB ≈ 256 CIVACs + DSB SY) on EVERY poll of EVERY
    /// consumer, so the event consume rate (~25-40k/s) was slower than a
    /// DWC3 error storm's event rate — the flood became self-sustaining.
    /// The event ring is written ONLY by the controller (consumers write
    /// the ERDP register, never TRBs), so invalidate-only (DC IVAC) is the
    /// required semantics — a clean risks nothing here but buys nothing,
    /// and invalidation is what device-written buffers need (same as the
    /// TD payload buffers in `usb_uvc`). One 64 B line covers the head TRB
    /// and its 3 neighbours; we invalidate before EVERY head read, so an
    /// HC write landing mid-burst is never missed.
    unsafe fn evt_head(&self) -> Trb {
        let evt = core::ptr::addr_of!(EVENT_RING[self.idx]);
        let line = event_trb_line(evt as usize, self.evt_deq);
        crate::arch::aarch64::invalidate_data_cache_range(line, line + 64);
        (*evt).t[self.evt_deq]
    }

    /// Advance the event-ring dequeue past the just-consumed TRB and write
    /// ERDP with EHB (shared by all five consumers; identical semantics to
    /// the five formerly open-coded copies).
    unsafe fn evt_retire(&mut self) {
        let evt = core::ptr::addr_of_mut!(EVENT_RING[self.idx]);
        self.evt_deq += 1;
        if self.evt_deq >= EVENT_TRBS {
            self.evt_deq = 0;
            self.evt_cycle = !self.evt_cycle;
        }
        let deq = (&(*evt).t[self.evt_deq] as *const Trb as usize) as u64;
        w64(self.rt + 0x20 + 0x18, (deq & !0xF) | (1 << 3) /*EHB*/);
    }

    /// Poll the event ring for the next event of `want` type. Returns (status,
    /// control) of the matching event, or None on timeout.
    ///
    /// 2026-10-22 wall-clock bound: the old budget counted only EMPTY polls,
    /// so under a sustained event flood every iteration consumed an event
    /// and the counter never advanced — the "bounded" wait was unbounded in
    /// wall time. The idle-console wedge (watchdog fired, "recovering isoc
    /// ring" printed, console permanently dead) was `recover_ep`'s
    /// command-completion wait spinning forever in a cc=15/23 flood.
    /// 250 ms now bounds COMMAND waits on the wall clock (command
    /// completions are µs-class on a live HC); the 5M spin budget survives
    /// only as the freq==0 fallback.
    unsafe fn wait_event(
        &mut self,
        want: u32,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<(u32, u32)> {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        let start = crate::arch::aarch64::counter_value();
        let budget_ticks = wait_budget_ticks(freq, 250);
        let mut n = 0u32;
        loop {
            if freq != 0 && wait_expired(crate::arch::aarch64::counter_value(), start, budget_ticks)
            {
                return None;
            }
            let e = self.evt_head();
            let owned = (e.control & 1 != 0) == self.evt_cycle;
            if owned {
                let ty = trb_type(e.control);
                // advance dequeue + write ERDP with EHB
                self.evt_retire();
                if ty == want {
                    return Some((e.status, e.control));
                }
                if ty == TRB_TYPE_TRANSFER_EVENT {
                    // 2026-09-18 two-device: while we block on a command (or
                    // any non-transfer event), the OTHER device on this
                    // controller keeps streaming. Its TD completions land on
                    // this shared event ring — hand them to usb_uvc's
                    // deferred-rearm queue instead of dropping them, or the
                    // streaming TD fleet would silently drain. With a single
                    // device this branch never fires (its own transfer events
                    // are the ones being waited for).
                    defer_foreign_transfer(self.idx, &e);
                } else {
                    // Port-status / HC-event noise — counted (2026-10-22) so
                    // a flood is visible in `camera diag`.
                    (*core::ptr::addr_of_mut!(XHCI_DIAG)).noise_events += 1;
                }
                // else: unrelated event (e.g. port status) — keep polling.
            } else {
                n += 1;
                if freq == 0 && n > 5_000_000 {
                    let _ = uart;
                    return None;
                }
                udelay(1);
            }
        }
    }

    /// Blocking wait for OUR slot's EP0 transfer completion — the control_in
    /// path of the two-device refactor (2026-09-18). While a second device
    /// enumerates on this controller, the first device's streaming
    /// completions keep landing on the shared event ring; those are deferred
    /// to usb_uvc (never mistaken for our completion, never dropped).
    /// Non-transfer noise events are consumed silently as in `wait_event`.
    unsafe fn wait_transfer_event_for(
        &mut self,
        want_slot: u8,
        want_dci: u8,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<(u32, u32)> {
        // 2026-10-22 wall-clock bound (same defect as wait_event — spin
        // counted only empty polls): 500 ms for TRANSFER waits — control
        // round-trips on a live HC are µs-to-ms, and 500 ms keeps the
        // `camera xdump` worst case (one EP0 timeout per byte) console-
        // visible instead of permanently stuck. The 5M spin budget survives
        // only as the freq==0 fallback.
        let freq = crate::arch::aarch64::counter_frequency_hz();
        let start = crate::arch::aarch64::counter_value();
        let budget_ticks = wait_budget_ticks(freq, 500);
        let mut n = 0u32;
        loop {
            if freq != 0 && wait_expired(crate::arch::aarch64::counter_value(), start, budget_ticks)
            {
                return None;
            }
            let e = self.evt_head();
            let owned = (e.control & 1 != 0) == self.evt_cycle;
            if owned {
                let ty = trb_type(e.control);
                // Host Controller Event (type 37) — the controller reporting
                // about ITSELF, not about a transfer. Completion code 21 is
                // Event Ring Full: the ring overflowed and events were LOST.
                // Silently skipping it (which every non-transfer type used
                // to get) hid a fatal condition behind counters that looked
                // like transfer errors: 2026-09-22 board sat with an Event
                // Ring Full at the ring head, ~40-70% of completions tallied
                // as "fatal", and finally a frozen MFINDEX — a halted host
                // controller. Count it so it can never be invisible again.
                if ty == TRB_TYPE_HOST_CONTROLLER_EVENT {
                    let cc = event_completion_code(e.status);
                    HC_EVENTS.fetch_add(1, Ordering::Relaxed);
                    HC_EVENT_LAST_CC.store(cc as u32, Ordering::Relaxed);
                }
                if ty != TRB_TYPE_TRANSFER_EVENT {
                    (*core::ptr::addr_of_mut!(XHCI_DIAG)).noise_events += 1;
                    // advance dequeue + write ERDP with EHB
                    self.evt_retire();
                    continue; // unrelated event — keep polling
                }
                // 2026-09-21 root cause: filter on (slot, endpoint), NOT
                // slot alone. The MS2109 puts EP0 (dci 1) and its UVC video
                // endpoint (dci 7) on ONE slot, so while the isoc ep streams
                // — thousands of events/second — the first slot-matching
                // transfer event an EP0 control transfer sees is almost
                // always a VIDEO completion. control_in then read that
                // event's completion code as its own and reported a bogus
                // EP0 failure: `camera usb <fmt>` died with cc=15 (isoc ring
                // overrun) / cc=4 (isoc transaction error) — codes that can
                // only come from the isoc ep, and both present in the
                // stream's own cc_seen mask — while the SET_INTERFACE(0) it
                // was reporting on had actually SUCCEEDED on the wire (the
                // device stopped streaming every time). Worse, the stolen
                // event never reached usb_uvc, so that TD was never rearmed
                // — every EP0 transfer during streaming shrank the isoc
                // fleet and fed the ring-overrun storm it then mis-reported.
                let ev_dci = ((e.control >> 16) & 0x1F) as u8;
                if event_slot_id(e.control) != want_slot || ev_dci != want_dci {
                    // Another device's completion, or another ENDPOINT on our
                    // own device: consume it (it is ahead of ours in the
                    // queue) but defer, don't drop.
                    self.evt_retire();
                    defer_foreign_transfer(self.idx, &e);
                    continue;
                }
                self.evt_retire();
                return Some((e.status, e.control));
            }
            n += 1;
            if freq == 0 && n > 5_000_000 {
                let _ = uart;
                return None;
            }
            udelay(1);
        }
    }

    /// Find the first connected root port (1-based) that is NOT in
    /// `exclude_port` (bitmask of 1-based ports already claimed by a channel
    /// on this controller — 2026-09-18 two-device refactor), power+reset it,
    /// return (port_number, speed_code). None if nothing else connected.
    ///
    /// 2026-10-26: a port whose PORT_PE never sets after reset used to be
    /// returned as success anyway (`enabled=0` was logged but unchecked), and
    /// enumeration then burned its EP0-timeout budget against a dead port —
    /// one of the boot-time "keyboard not recognized" intermittents. The
    /// power+reset sequence is now retried up to 3 times per port with 50 ms
    /// gaps (Linux hub_port_reset does the same for marginal links) and a
    /// port that never enables is skipped.
    pub unsafe fn reset_connected_port(
        &mut self,
        exclude_port: u8,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<(u8, u8)> {
        for p in 1..=self.max_ports {
            if exclude_port & (1 << (p - 1)) != 0 {
                continue; // owned by the other channel
            }
            let a = self.op + reg::PORTSC_BASE + (p as usize - 1) * reg::PORTSC_STRIDE;
            let sc = r32(a);
            if sc & PORT_CONNECT == 0 {
                continue;
            }
            // power if needed
            if sc & PORT_POWER == 0 {
                w32(a, (sc & PORTSC_KEEP) | PORT_POWER);
                udelay(20_000);
            }
            let mut attempt = 0u32;
            loop {
                attempt += 1;
                // reset (mask RW1C change bits)
                let neu = r32(a) & PORTSC_KEEP;
                w32(a, neu | PORT_RESET);
                let mut n = 0;
                while r32(a) & PORT_RESET != 0 {
                    n += 1;
                    if n > 1_000_000 {
                        uart.write_line("  xhci: port reset timeout");
                        return None;
                    }
                    udelay(1);
                }
                udelay(50_000); // reset recovery: Linux uses 10ms TRSTRCY + 40ms slack
                let sc2 = r32(a);
                let speed = ((sc2 & PORT_SPEED_MASK) >> 10) as u8;
                uart.write(b"  xhci: port ");
                uart.write_dec(p as u32);
                uart.write(b" reset done portsc=0x");
                uart.write_hex_u64(sc2 as u64);
                uart.write(b" speed=");
                uart.write_dec(speed as u32);
                uart.write(b" enabled=");
                uart.write_dec((sc2 & PORT_PE != 0) as u32);
                uart.write_line("");
                if sc2 & PORT_PE != 0 {
                    return Some((p, speed));
                }
                if attempt >= 3 {
                    uart.write(b"  xhci: port ");
                    uart.write_dec(p as u32);
                    uart.write_line(" never enabled after 3 resets — skipped");
                    break; // try the next connected port
                }
                uart.write_line("  xhci: port not enabled after reset — retrying");
                udelay(50_000);
            }
        }
        None
    }

    /// Enable Slot command → slot id. None on failure.
    pub unsafe fn enable_slot(&mut self, uart: &mut crate::drivers::uart::Uart) -> Option<u8> {
        self.queue_command(0, 0, TRB_TYPE_ENABLE_SLOT);
        let (status, control) = self.wait_event(TRB_TYPE_COMMAND_COMPLETION, uart)?;
        let cc = event_completion_code(status);
        let slot = event_slot_id(control);
        uart.write(b"  xhci: enable_slot cc=");
        uart.write_dec(cc as u32);
        uart.write(b" slot=");
        uart.write_dec(slot as u32);
        uart.write_line("");
        if cc == COMP_SUCCESS {
            Some(slot)
        } else {
            None
        }
    }

    /// Place an 8-word context block at context index `idx` (stride = ctx_size).
    unsafe fn place_ctx(ctx: *mut CtxArray, idx: usize, vals: [u32; 8], stride: usize) {
        for i in 0..8 {
            (*ctx).w[idx * stride + i] = vals[i];
        }
    }

    /// Address Device: init channel `ch`'s EP0 ring, build the input context
    /// (slot + EP0), point DCBAA[slot] at the channel's output device
    /// context, issue Address Device. 2026-09-18: `ch` selects the
    /// per-channel EP0_RING/INPUT_CTX/DEV_CTX — two devices on one controller
    /// each need an independent default-control pipe.
    pub unsafe fn address_device(
        &mut self,
        slot: u8,
        port: u8,
        speed: u8,
        ch: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> bool {
        self.address_device_with(slot, build_slot_context(0, speed, port, 1), speed, ch, uart)
    }

    /// Address Device with a caller-built slot context (2026-12-19): a
    /// device behind a hub names its route string and, at low / full speed
    /// behind a high-speed hub, the hub as its transaction translator
    /// (`usb_hub_logic::child_slot_context`).  `ch` is a pipe index.
    pub unsafe fn address_device_with(
        &mut self,
        slot: u8,
        slot_ctx: [u32; 8],
        speed: u8,
        ch: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> bool {
        let stride = self.ctx_size / 4;

        // EP0 transfer ring with link TRB.
        let ep0 = core::ptr::addr_of_mut!(EP0_RING[self.idx][ch]);
        for t in (*ep0).t.iter_mut() {
            *t = Trb {
                param: 0,
                status: 0,
                control: 0,
            };
        }
        let ep0_base = (ep0 as usize) as u64;
        (*ep0).t[TRBS - 1] = Trb {
            param: ep0_base,
            status: 0,
            control: trb_set_type(0, TRB_TYPE_LINK) | (1 << 1) | 1,
        };
        flush(ep0);
        self.ch_enq[ch] = 0;
        self.ch_cycle[ch] = true;

        // Input context: control (A0|A1), slot, EP0.
        let inp = core::ptr::addr_of_mut!(INPUT_CTX[self.idx][ch]);
        for w in (*inp).w.iter_mut() {
            *w = 0;
        }
        Self::place_ctx(inp, 0, build_input_control_context(0x3), stride);
        Self::place_ctx(inp, 1, slot_ctx, stride);
        Self::place_ctx(
            inp,
            2,
            build_ep0_context(ep0_base, ep0_max_packet_for_speed(speed), true),
            stride,
        );
        flush(inp);

        // Output device context → DCBAA[slot].
        let dev = core::ptr::addr_of_mut!(DEV_CTX[self.idx][ch]);
        for w in (*dev).w.iter_mut() {
            *w = 0;
        }
        flush(dev);
        let dcbaa = core::ptr::addr_of_mut!(DCBAA[self.idx]);
        (*dcbaa).ptrs[slot as usize] = (dev as usize) as u64;
        flush(dcbaa);

        self.queue_command((inp as usize) as u64, slot, TRB_TYPE_ADDRESS_DEVICE);
        let ev = self.wait_event(TRB_TYPE_COMMAND_COMPLETION, uart);
        let cc = ev.map(|(s, _)| event_completion_code(s)).unwrap_or(0xFF);
        uart.write(b"  xhci: address_device cc=");
        uart.write_dec(cc as u32);
        uart.write_line("");
        cc == COMP_SUCCESS
    }

    unsafe fn ep0_push(&mut self, trb: Trb, ch: usize) {
        let ep0 = core::ptr::addr_of_mut!(EP0_RING[self.idx][ch]);
        (*ep0).t[self.ch_enq[ch]] = trb;
        if let Some(link) = ring_advance(
            &mut self.ch_enq[ch],
            &mut self.ch_cycle[ch],
            (*ep0).t[TRBS - 1].control,
        ) {
            (*ep0).t[TRBS - 1].control = link;
        }
    }

    /// EP0 control-IN transfer into `buf` on channel `ch`'s control pipe.
    /// Returns bytes transferred or None.
    pub unsafe fn control_in(
        &mut self,
        slot: u8,
        bm: u8,
        req: u8,
        val: u16,
        idx: u16,
        buf: *mut u8,
        len: u16,
        ch: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> Option<usize> {
        let dir_in = bm & 0x80 != 0;
        let trt = if len > 0 {
            if dir_in {
                3
            } else {
                2
            }
        } else {
            0
        };
        let c = self.ch_cycle[ch];
        self.ep0_push(build_setup_trb(bm, req, val, idx, len, c, trt), ch);
        if len > 0 {
            let c2 = self.ch_cycle[ch];
            self.ep0_push(build_data_trb((buf as usize) as u64, len, dir_in, c2), ch);
        }
        let c3 = self.ch_cycle[ch];
        // Status stage direction is opposite of data; IOC so we get an event.
        let status_in = !(len > 0 && dir_in);
        self.ep0_push(build_status_trb(status_in, c3, true), ch);

        let ep0 = core::ptr::addr_of_mut!(EP0_RING[self.idx][ch]);
        flush(ep0);
        if !buf.is_null() && len > 0 {
            crate::arch::aarch64::flush_data_cache_range(buf as usize, buf as usize + len as usize);
        }
        // Doorbell DB[slot] = DCI 1 (EP0).
        w32(self.db + (slot as usize) * 4, 1);

        // 2026-09-18: with two devices per controller, the first TRANSFER
        // event on the shared event ring may belong to the OTHER device.
        // 2026-09-21: and on a combo dongle the other ENDPOINT of THIS
        // device is just as foreign to us. Wait specifically for our slot's
        // EP0 (DCI 1) completion; everything else is deferred to usb_uvc
        // (see wait_transfer_event_for).
        // A HALTED EP0 produces no completion at all: the controller ignores
        // the doorbell until Reset Endpoint + Set TR Dequeue, so the wait
        // times out rather than returning a bad code. The pre-2026-09-22
        // code recovered only on an error COMPLETION and propagated a
        // timeout straight out with `?`, so once EP0 halted every later
        // control transfer timed out forever and nothing ever reset it —
        // the MS2109 XDATA mailbox went permanently dead (`camera xdump`
        // returning `--` for every byte, ctx[1] dw0=0x2 = Halted). Recover
        // on the timeout path too, so a wedged control pipe self-heals on
        // the next attempt instead of staying dead for the session.
        let (st, _) = match self.wait_transfer_event_for(slot, 1, uart) {
            Some(v) => v,
            None => {
                let deq = core::ptr::addr_of!(
                    (*core::ptr::addr_of!(EP0_RING[self.idx][ch])).t[self.ch_enq[ch]]
                ) as usize as u64;
                let ok = self.recover_ep(slot, 1, deq, self.ch_cycle[ch], uart);
                if !FIRST_EP0_TIMEOUT_LOGGED.swap(true, Ordering::AcqRel) {
                    uart.write(b"  xhci: EP0 timeout - recovered ok=");
                    uart.write_dec(ok as u32);
                    uart.write_line("");
                }
                return None;
            }
        };
        let cc = event_completion_code(st);
        if cc != COMP_SUCCESS && cc != CC_SHORT_PACKET {
            uart.write(b"  xhci: control_in cc=");
            uart.write_dec(cc as u32);
            uart.write_line("");
            // A STALL (or any transfer error) moves EP0 to the Halted state,
            // where the controller IGNORES doorbells until a Reset Endpoint +
            // Set TR Dequeue — leaving EVERY later control transfer to silently
            // time out. That is exactly how a keyboard that STALLs
            // SET_PROTOCOL(boot) then never completes SET_IDLE and goes dead
            // while a mouse enumerated on the same device works (its EP0
            // transfers finished before the stall). Recover EP0 in place so one
            // refused request can't wedge the whole default control pipe. The
            // ring cursor already advanced past the failed transfer's TRBs, so
            // resume the controller at ch_enq with our current cycle state.
            let deq = core::ptr::addr_of!(
                (*core::ptr::addr_of!(EP0_RING[self.idx][ch])).t[self.ch_enq[ch]]
            ) as usize as u64;
            let ok = self.recover_ep(slot, 1, deq, self.ch_cycle[ch], uart);
            if !FIRST_EP0_RECOVER_LOGGED.swap(true, Ordering::AcqRel) {
                uart.write(b"  xhci: EP0 stall recovered ok=");
                uart.write_dec(ok as u32);
                uart.write_line("");
            }
            return None;
        }
        if !buf.is_null() && len > 0 {
            crate::arch::aarch64::flush_data_cache_range(buf as usize, buf as usize + len as usize);
        }
        let residual = (st & 0xFFFFFF) as usize;
        Some((len as usize).saturating_sub(residual))
    }

    /// xHCI Endpoint DCI for a USB endpoint address. Interrupt-IN: epnum*2 + 1.
    fn ep_dci(ep_addr: u8) -> u8 {
        let epnum = (ep_addr & 0x0F) as u8;
        let dir_in = ep_addr & 0x80 != 0;
        epnum * 2 + if dir_in { 1 } else { 0 }
    }

    /// Encode a USB bInterval into the xHCI EP Interval field for LS/FS
    /// (interrupt): exponent of (bInterval ms * 8 microframes), clamped [3,10].
    fn ls_fs_interval(b_interval: u8) -> u8 {
        let frames = (b_interval.max(1) as u32) * 8;
        let mut e = 0u8;
        while (1u32 << (e + 1)) <= frames && e < 15 {
            e += 1;
        }
        e.clamp(3, 10)
    }

    /// Configure ONE interrupt-IN endpoint via its own Configure Endpoint
    /// command, on transfer ring INT_RINGS[ring_idx]. Independent per endpoint
    /// so a failure on one interface (e.g. a non-boot mouse) cannot break
    /// another (the keyboard). Call in increasing-DCI order (Context Entries =
    /// this EP's DCI; the controller preserves previously-added endpoints).
    pub unsafe fn configure_ep(
        &mut self,
        slot: u8,
        port: u8,
        speed: u8,
        ep_addr: u8,
        ep_mps: u16,
        b_interval: u8,
        ring_idx: usize,
        ch: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> bool {
        let stride = self.ctx_size / 4;
        let dci = Self::ep_dci(ep_addr);

        let intr = core::ptr::addr_of_mut!(INT_RINGS[self.idx][ring_idx]);
        for t in (*intr).t.iter_mut() {
            *t = Trb {
                param: 0,
                status: 0,
                control: 0,
            };
        }
        let int_base = (intr as usize) as u64;
        (*intr).t[TRBS - 1] = Trb {
            param: int_base,
            status: 0,
            control: trb_set_type(0, TRB_TYPE_LINK) | (1 << 1) | 1,
        };
        flush(intr);

        let inp = core::ptr::addr_of_mut!(INPUT_CTX[self.idx][ch]);
        for w in (*inp).w.iter_mut() {
            *w = 0;
        }
        // A0|A(dci) — NOT A1 (2026-09-18 root cause, Linux xhci.c
        // xhci_configure_endpoint: "See section 4.6.6 — A0=1; A1=D0=D1=0"):
        // A1 is EP0 (DCI 1), and EP0 must NOT be re-configured by Configure
        // Endpoint (EP0 changes go via Evaluate Context). With A1 set, the
        // zeroed input-context EP0 slot poisons the command on DWC3: it
        // returns cc=1, applies the slot update, and silently SKIPS the
        // endpoint add — silicon-verified: slot reached Configured with the
        // EP context all-zero, no Configure Endpoint add ever landed (HID
        // included). The historical "omit A1 → cc=17 on isoc" observation
        // was collateral of the since-fixed EP-context field bugs
        // (MPS/MaxBurst/MEP/Interval), not a reason to keep A1.
        Self::place_ctx(
            inp,
            0,
            build_input_control_context((1 << 0) | (1u32 << dci)),
            stride,
        );
        Self::place_ctx(inp, 1, build_slot_context(0, speed, port, dci), stride);
        let interval = Self::ls_fs_interval(b_interval);
        Self::place_ctx(
            inp,
            1 + dci as usize,
            build_interrupt_in_context(int_base, ep_mps, interval, true),
            stride,
        );
        flush(inp);

        self.queue_command((inp as usize) as u64, slot, TRB_TYPE_CONFIGURE_ENDPOINT);
        let ev = self.wait_event(TRB_TYPE_COMMAND_COMPLETION, uart);
        let cc = ev.map(|(s, _)| event_completion_code(s)).unwrap_or(0xFF);
        uart.write(b"  xhci: configure_ep dci=");
        uart.write_dec(dci as u32);
        uart.write(b" cc=");
        uart.write_dec(cc as u32);
        uart.write_line("");
        cc == COMP_SUCCESS
    }

    /// Reprogram EP0's Max Packet Size on an already-addressed device via an
    /// Evaluate Context command (TRB type 13, xHCI §4.6.6). Returns true on
    /// COMP_SUCCESS.
    ///
    /// 2026-08-21: Address Device conservatively programs EP0 mps=8 for LS/FS
    /// (`ep0_max_packet_for_speed`), but a Full-Speed device may legally
    /// declare `bMaxPacketSize0` = 16/32/64. Such a device answers the
    /// 18-byte device-descriptor read with >8-byte data packets, which an
    /// mps=8 EP0 context rejects (Transaction/Babble error) — enumeration
    /// aborted right after Address Device. The design doc's Task 8 step 6
    /// (docs/superpowers/plans/2026-06-17-rk3588-usb-hid-keyboard-mouse.md)
    /// required this fixup but it was dropped in implementation; the OHCI
    /// path has always done the equivalent two-stage read (usb_ohci.rs
    /// `enumerate`, stage-1 8-byte read → `dev_mps0`). Evaluate Context is
    /// the only legal way to change a control EP's mps on a live slot. The
    /// slot + EP0 contexts are copied verbatim from the OUTPUT device
    /// context (xHC-maintained) with only the mps field patched — Evaluate
    /// Context ignores non-evaluatable fields, and copying keeps the running
    /// EP0 ring's TR Dequeue Pointer consistent either way.
    pub unsafe fn evaluate_ep0_max_packet(
        &mut self,
        slot: u8,
        max_packet: u16,
        ch: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> bool {
        let stride = self.ctx_size / 4;

        let inp = core::ptr::addr_of_mut!(INPUT_CTX[self.idx][ch]);
        for w in (*inp).w.iter_mut() {
            *w = 0;
        }
        // A0|A1: evaluate the slot context and the EP0 (DCI 1) context.
        Self::place_ctx(inp, 0, build_input_control_context(0x3), stride);
        // Output device context layout differs from the input context by one
        // slot: entry 0 = slot, entry 1 = EP0 (input ctx has the control
        // context at 0, so slot/EP0 land at 1/2 there). Only the first 8
        // words of each entry are meaningful — in 64-byte (CSZ=1) mode the
        // upper words are RsvdZ padding, and `place_ctx` likewise writes 8.
        let dev = core::ptr::addr_of!(DEV_CTX[self.idx][ch]);
        // CIVAC before reading: the xHC DMA-wrote this context at Address
        // Device; invalidate so we copy the live values, not stale zeros
        // (same idiom as the event-ring read in `wait_event`).
        flush(dev);
        let dev_words = core::slice::from_raw_parts((*dev).w.as_ptr(), 2 * stride);
        let mut slot_ctx = [0u32; 8];
        let mut ep0_ctx = [0u32; 8];
        slot_ctx.copy_from_slice(&dev_words[..8]);
        ep0_ctx.copy_from_slice(&dev_words[stride..stride + 8]);
        set_ep_context_max_packet(&mut ep0_ctx, max_packet);
        Self::place_ctx(inp, 1, slot_ctx, stride);
        Self::place_ctx(inp, 2, ep0_ctx, stride);
        flush(inp);

        self.queue_command((inp as usize) as u64, slot, TRB_TYPE_EVALUATE_CONTEXT);
        let ev = self.wait_event(TRB_TYPE_COMMAND_COMPLETION, uart);
        let cc = ev.map(|(s, _)| event_completion_code(s)).unwrap_or(0xFF);
        uart.write(b"  xhci: evaluate_context ep0-mps=");
        uart.write_dec(max_packet as u32);
        uart.write(b" cc=");
        uart.write_dec(cc as u32);
        uart.write_line("");
        cc == COMP_SUCCESS
    }

    /// Arm one interrupt-IN transfer on ring `ring_idx` into INT_BUFS[ring_idx]
    /// (queue a Normal TRB + ring the doorbell), advancing the per-ep cursor.
    pub unsafe fn arm_ep(
        &mut self,
        ring_idx: usize,
        slot: u8,
        dci: u8,
        len: u16,
        enq: &mut usize,
        cycle: &mut bool,
    ) {
        let buf = core::ptr::addr_of_mut!(INT_BUFS[self.idx][ring_idx]);
        let p = (*buf).b.as_mut_ptr();
        crate::arch::aarch64::flush_data_cache_range(p as usize, p as usize + len as usize);
        let intr = core::ptr::addr_of_mut!(INT_RINGS[self.idx][ring_idx]);
        (*intr).t[*enq] = build_normal_trb((p as usize) as u64, len, *cycle, true);
        flush(intr);
        if let Some(link) = ring_advance(enq, cycle, (*intr).t[TRBS - 1].control) {
            (*intr).t[TRBS - 1].control = link;
            flush(intr);
        }
        w32(self.db + (slot as usize) * 4, dci as u32);
    }

    /// Configure the video-streaming endpoint (usb_uvc) on VIDEO_RING: a Bulk
    /// IN or Isochronous IN context via one Configure Endpoint command.
    /// `mps` is the endpoint's effective max packet (SS bulk: burst already
    /// accounted in `max_burst`); `mps_raw` is the descriptor's raw
    /// wMaxPacketSize for the ISOC builder (2026-09-18: MPS = raw & 0x7FF,
    /// HS MaxBurst = raw[12:11] — the builder derives them). `max_burst`/
    /// `mult`/`b_interval` follow the descriptors (SS companion for the
    /// first two; mult is isoc-only and 0 at FS/HS). `ch` (2026-09-18)
    /// selects the per-channel INPUT_CTX; the transfer ring itself stays
    /// per-controller because at most ONE UVC device exists system-wide.
    pub unsafe fn configure_stream_ep(
        &mut self,
        slot: u8,
        port: u8,
        speed: u8,
        ep_addr: u8,
        mps: u16,
        mps_raw: u16,
        b_interval: u8,
        is_bulk: bool,
        max_burst: u8,
        mult: u8,
        ch: usize,
        uart: &mut crate::drivers::uart::Uart,
    ) -> bool {
        let stride = self.ctx_size / 4;
        let dci = Self::ep_dci(ep_addr);

        let ring = core::ptr::addr_of_mut!(VIDEO_RING[self.idx]);
        for t in (*ring).t.iter_mut() {
            *t = Trb {
                param: 0,
                status: 0,
                control: 0,
            };
        }
        let ring_base = (ring as usize) as u64;
        (*ring).t[VIDEO_TRBS - 1] = Trb {
            param: ring_base,
            status: 0,
            control: trb_set_type(0, TRB_TYPE_LINK) | (1 << 1) | 1,
        };
        flush(ring);

        let inp = core::ptr::addr_of_mut!(INPUT_CTX[self.idx][ch]);
        for w in (*inp).w.iter_mut() {
            *w = 0;
        }
        // A0|A(dci) — NOT A1 (2026-09-18 root cause, Linux xhci.c
        // xhci_configure_endpoint: "See section 4.6.6 — A0=1; A1=D0=D1=0"):
        // A1 is EP0 (DCI 1), and EP0 must NOT be re-configured by Configure
        // Endpoint (EP0 changes go via Evaluate Context). With A1 set, the
        // zeroed input-context EP0 slot poisons the command on DWC3: it
        // returns cc=1, applies the slot update, and silently SKIPS the
        // endpoint add — silicon-verified: slot reached Configured with the
        // EP context all-zero, no Configure Endpoint add ever landed (HID
        // included). The historical "omit A1 → cc=17 on isoc" observation
        // was collateral of the since-fixed EP-context field bugs
        // (MPS/MaxBurst/MEP/Interval), not a reason to keep A1.
        Self::place_ctx(
            inp,
            0,
            build_input_control_context((1 << 0) | (1u32 << dci)),
            stride,
        );
        Self::place_ctx(inp, 1, build_slot_context(0, speed, port, dci), stride);
        let ep_ctx = if is_bulk {
            let max_esit = mps as u32 * (max_burst as u32 + 1);
            build_bulk_in_context(ring_base, mps, max_burst, max_esit, true)
        } else {
            // 2026-09-18: the isoc builder takes the RAW wMaxPacketSize and
            // derives MPS/MaxBurst/MaxESIT/AvgTRB itself (spec §6.2.3 Table
            // 6-7 fields were wrong: full 3072 in MPS, MaxBurst never set,
            // word[4] zeroed at HS, Interval off by one).
            build_isoch_in_context(
                ring_base,
                mps_raw,
                hs_isoch_interval(b_interval),
                mult,
                // Raw PORTSC speed id: 4 = SuperSpeed, 5 = SuperSpeedPlus
                // (was `>= 5`, which no SuperSpeed device ever satisfied).
                speed >= 4,
                max_burst,
                true,
            )
        };
        Self::place_ctx(inp, 1 + dci as usize, ep_ctx, stride);
        flush(inp);

        self.queue_command((inp as usize) as u64, slot, TRB_TYPE_CONFIGURE_ENDPOINT);
        let ev = self.wait_event(TRB_TYPE_COMMAND_COMPLETION, uart);
        let cc = ev.map(|(s, _)| event_completion_code(s)).unwrap_or(0xFF);
        uart.write(b"  xhci: configure_stream_ep dci=");
        uart.write_dec(dci as u32);
        uart.write(b" cc=");
        uart.write_dec(cc as u32);
        uart.write_line("");
        cc == COMP_SUCCESS
    }

    /// (2026-09-18, Linux xhci_queue_isoc_tx_prepare model): `sia = true`
    /// schedules immediately after the previous TD (frame id ignored);
    /// `sia = false` uses frame-id scheduling — `frame_id` is in 1-ms
    /// FRAMES (compared against MFINDEX[13:3]), not microframes.
    /// Queue one streaming TRB (Normal for bulk, Isoch for isoc) on
    /// VIDEO_RING. `enq`/`cycle` are the caller-owned producer cursor (the
    /// usb_uvc pump keeps up to N TRBs outstanding). Isoc scheduling
    /// (2026-09-18): `sia` is RETAINED but no caller sets it — SIA chaining
    /// broke ESIT pacing on DWC3; all isoc TDs are frame-id scheduled with
    /// `frame_id` in 1-ms FRAMES (compared against MFINDEX[13:3]).
    pub unsafe fn queue_stream_trb(
        &mut self,
        slot: u8,
        dci: u8,
        buf_phys: u64,
        len: u16,
        is_bulk: bool,
        frame_id: u16,
        sia: bool,
        isoc_ctrl: u32,
        enq: &mut usize,
        cycle: &mut bool,
    ) {
        crate::arch::aarch64::flush_data_cache_range(
            buf_phys as usize,
            buf_phys as usize + len as usize,
        );
        let ring = core::ptr::addr_of_mut!(VIDEO_RING[self.idx]);
        (*ring).t[*enq] = if is_bulk {
            build_normal_trb(buf_phys, len, *cycle, true)
        } else {
            let mut t = build_isoch_trb(buf_phys, len, frame_id, sia, *cycle, true);
            t.control |= isoc_ctrl;
            t
        };
        flush(ring);
        if let Some(link) =
            ring_advance_sized(enq, cycle, (*ring).t[VIDEO_TRBS - 1].control, VIDEO_TRBS)
        {
            (*ring).t[VIDEO_TRBS - 1].control = link;
            flush(ring);
        }
        w32(self.db + (slot as usize) * 4, dci as u32);
    }

    /// Non-blocking video-event pump: like `service_one` but returns the
    /// TRB `param` (buffer pointer) too, so the caller can map a completion
    /// back to its TD buffer. 2026-09-18: consumes ONLY transfer events
    /// belonging to `want_slot`; a transfer event for another slot (a HID
    /// device sharing this controller) is LEFT ON THE RING for its owner,
    /// and non-transfer events are consumed silently. Returns
    /// (slot, dci, status, param).
    pub unsafe fn service_stream(&mut self, want_slot: u8) -> ServiceEvent {
        let e = self.evt_head();
        let owned = (e.control & 1 != 0) == self.evt_cycle;
        if !owned {
            return ServiceEvent::Empty;
        }
        let ty = trb_type(e.control);
        if ty != TRB_TYPE_TRANSFER_EVENT {
            // Noise (port status, HC event): consumed and retired — the
            // caller must KEEP DRAINING (2026-10-22): the old Option return
            // made usb_uvc's pump treat this as ring-empty and break for the
            // whole poll tick, so a port-status flood on the bus-powered
            // MS2109 starved video completions while the HC was live — the
            // "one frame then silence" the liveness watchdog then detected.
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).noise_events += 1;
            self.evt_retire();
            return ServiceEvent::ConsumedNoise;
        }
        let slot = event_slot_id(e.control);
        if slot != want_slot {
            if !slot_live(self.idx, slot) {
                // Dead-slot ghost (owner unplugged with TDs outstanding):
                // consume-and-discard — leaving it queued head-of-line
                // blocks every other device on this shared ring
                // (2026-09-18, F9). Events for the OTHER LIVE device still
                // stay queued for their owner. Consumed, so the caller keeps
                // draining (same as noise).
                (*core::ptr::addr_of_mut!(XHCI_DIAG)).dead_slot_purged += 1;
                self.evt_retire();
                return ServiceEvent::ConsumedNoise;
            }
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).foreign_slot_left += 1;
            // Another live device's completion — leave it queued. Reported as
            // Empty: we may not consume it, so to THIS caller the ring is
            // effectively empty until the owner runs.
            return ServiceEvent::Empty;
        }
        self.evt_retire();
        let dci = ((e.control >> 16) & 0x1F) as u8;
        ServiceEvent::Transfer(slot, dci, e.status, e.param)
    }

    /// Current microframe index (MFINDEX, runtime register space offset 0x00,
    /// xHCI §5.5.1 bits [13:0]) — the isoc TRB frame-ID scheduling base.
    ///
    /// 2026-10-23 units fix (round-3 stall forensics on the board): this
    /// masked with 0x7FF — eleven bits — but MFINDEX is FOURTEEN bits. The
    /// `usb_uvc` frame cursor derives the controller's current frame as
    /// `(mfindex() >> 3) & 0x7FF`, which through the wrong mask yields
    /// frame mod 256 instead of the frame-ID domain's frame mod 2048. Every
    /// cursor guard compared an 8-bit-frame `cur` against an 11-bit
    /// `next_frame`: 87.5% of the time (MFINDEX[13:11] != 0) the window
    /// check was meaningless, rearmed TDs carried frame ids in the PAST, and
    /// the DWC3 parked the transfer ring at them (head-of-line block) until
    /// the 2048 ms frame counter wrapped — the observed ~2 s
    /// burst→silence→recovery cycle.
    pub unsafe fn mfindex(&self) -> u16 {
        (r32(self.rt) & 0x3FFF) as u16
    }

    /// Stall-forensics snapshot for the `usb_uvc` watchdog recovery line
    /// (2026-10-22): (`evt_deq`, `evt_cycle`, `head_owned`, `erdp`). The
    /// `head_owned` flag
    /// peeks the event-ring head TRB's cycle bit against our consumer cycle —
    /// it answers "HC stopped producing" (head not owned: ring genuinely
    /// empty) vs "consumer stuck" (head owned: an event is SITTING THERE
    /// unprocessed while `our_events` froze). Method on &self (not a
    /// free-function-by-ci) so pump can call it while holding &mut Xhci
    /// without aliasing `ACTIVE_XHCI`.
    pub unsafe fn evt_debug(&self) -> (usize, bool, bool, u64) {
        let head_owned = (self.evt_head().control & 1 != 0) == self.evt_cycle;
        (
            self.evt_deq,
            self.evt_cycle,
            head_owned,
            r64(self.rt + 0x20 + 0x18),
        )
    }
    /// Enqueue a command TRB that targets a specific endpoint (Endpoint ID in
    /// control bits [20:16]) and ring doorbell 0.
    unsafe fn queue_command_ep(&mut self, param: u64, slot: u8, dci: u8, ty: u32) {
        let cmd = core::ptr::addr_of_mut!(CMD_RING[self.idx]);
        let ctrl = trb_set_type(0, ty)
            | ((slot as u32) << 24)
            | ((dci as u32 & 0x1F) << 16)
            | if self.cmd_cycle { 1 } else { 0 };
        (*cmd).t[self.cmd_enq] = Trb {
            param,
            status: 0,
            control: ctrl,
        };
        flush(cmd);
        if let Some(link) = ring_advance(
            &mut self.cmd_enq,
            &mut self.cmd_cycle,
            (*cmd).t[TRBS - 1].control,
        ) {
            (*cmd).t[TRBS - 1].control = link;
            flush(cmd);
        }
        w32(self.db + 0, 0);
    }

    /// Recover an endpoint after a transfer error (e.g. cc=4 glitch) or a
    /// dead isoc endpoint (`usb_uvc` liveness watchdog, 2026-10-22). Returns
    /// `RecoverResult::Ok` only when every needed command completed — the
    /// caller (`usb_uvc` pump) scrubs and re-arms the ring ONLY on Ok;
    /// scrubbing a ring the HC may still be walking after a timed-out
    /// command manufactures a real transfer-ring desync (the idle-console
    /// wedge's second act). The failing step is reported in the result for
    /// the watchdog's one-line stall forensics.
    ///
    /// 2026-10-22 spec order (xHCI §4.6.8/§4.6.9): the old sequence issued
    /// Reset Endpoint + Set TR Dequeue with NO Stop Endpoint first and
    /// ignored the outcome. Now: (1) Stop Endpoint to quiesce the EP;
    /// (2) Reset Endpoint ONLY when the output device context reports the EP
    /// actually Halted (§6.2.3.2 EP State dw0[2:0] = 2) — Reset on a Running
    /// EP answers Context State Error and achieves nothing; (3) Set TR
    /// Dequeue re-syncs the controller to our ring cursor (`deq_ptr` +
    /// cycle state `dcs`); (4) doorbell to restart.
    pub unsafe fn recover_ep(
        &mut self,
        slot: u8,
        dci: u8,
        deq_ptr: u64,
        dcs: bool,
        uart: &mut crate::drivers::uart::Uart,
    ) -> RecoverResult {
        self.queue_command_ep(0, slot, dci, TRB_TYPE_STOP_ENDPOINT);
        // Context State: EP already stopped — benign.
        let stopped = match self.wait_event_timeout(TRB_TYPE_COMMAND_COMPLETION, 20_000, uart) {
            Some((s, _)) => matches!(event_completion_code(s), COMP_SUCCESS | CC_CONTEXT_STATE),
            None => false,
        };
        if !stopped {
            uart.write_line("  xhci: recover_ep: stop endpoint failed");
            return RecoverResult::StopFailed;
        }
        // EP State from the HC-owned output device context (same
        // flush+volatile discipline as ep_state_pub, but read through our own
        // &mut self — ep_state_pub would alias ACTIVE_XHCI while we hold it).
        // dw0[2:0]: 0=disabled 1=running 2=halted 3=stopped 4=error. When the
        // context can't be read, attempt the reset anyway: on a non-halted EP
        // it answers Context State (19), which we accept as benign below.
        let ep_ctx_state = {
            let dev = (*core::ptr::addr_of!(DCBAA[self.idx])).ptrs[slot as usize];
            if dev == 0 {
                None
            } else {
                let ep_ctx = usize::try_from(dev).unwrap_or(0) + self.ctx_size * dci as usize;
                crate::arch::aarch64::flush_data_cache_range(ep_ctx, ep_ctx + self.ctx_size);
                Some(((ep_ctx as *const u32).read_volatile() & 0x7) as u8)
            }
        };
        if ep_ctx_state.is_none_or(|s| s == 2) {
            self.queue_command_ep(0, slot, dci, TRB_TYPE_RESET_ENDPOINT);
            let reset = match self.wait_event_timeout(TRB_TYPE_COMMAND_COMPLETION, 20_000, uart) {
                Some((s, _)) => matches!(event_completion_code(s), COMP_SUCCESS | CC_CONTEXT_STATE),
                None => false,
            };
            if !reset {
                uart.write_line("  xhci: recover_ep: reset endpoint failed");
                return RecoverResult::ResetFailed;
            }
        }
        self.queue_command_ep(deq_ptr | u64::from(dcs), slot, dci, TRB_TYPE_SET_TR_DEQUEUE);
        let deq_ok = match self.wait_event_timeout(TRB_TYPE_COMMAND_COMPLETION, 20_000, uart) {
            Some((s, _)) => event_completion_code(s) == COMP_SUCCESS,
            None => false,
        };
        if !deq_ok {
            uart.write_line("  xhci: recover_ep: set tr dequeue failed");
            return RecoverResult::SetDeqFailed;
        }
        // Restart the endpoint after the dequeue re-sync (mirrors Linux:
        // xhci_handle_cmd_set_deq re-rings the doorbell, 2026-09-18).
        w32(self.db + (slot as usize) * 4, u32::from(dci));
        RecoverResult::Ok
    }

    /// Zero every VIDEO_RING TRB slot and re-establish the link TRB — the
    /// identical scrub configure_stream_ep does at claim time. The usb_uvc
    /// recovery path calls this after recover_ep (2026-09-18, F4): Set TR
    /// Dequeue re-syncs the HW consumer to slot 0/cycle 1, and any stale
    /// TRB past the TD fleet whose cycle bit happens to match would be
    /// executed a second time — double completion + DMA into a live TD
    /// buffer.
    pub unsafe fn scrub_video_ring(&mut self) {
        let ring = core::ptr::addr_of_mut!(VIDEO_RING[self.idx]);
        for t in (*ring).t.iter_mut() {
            *t = Trb {
                param: 0,
                status: 0,
                control: 0,
            };
        }
        let ring_base = (ring as usize) as u64;
        (*ring).t[VIDEO_TRBS - 1] = Trb {
            param: ring_base,
            status: 0,
            control: trb_set_type(0, TRB_TYPE_LINK) | (1 << 1) | 1,
        };
        flush(ring);
    }

    /// Like `wait_event` but with a caller-supplied spin budget; returns None
    /// on timeout instead of the long default (used for recovery command
    /// waits).
    ///
    /// 2026-10-22 wall-clock bound: same flood-blindness defect as
    /// `wait_event` — `budget` counted only EMPTY polls, so a sustained event
    /// flood made the wait unbounded in wall time (the idle-console wedge:
    /// `recover_ep`'s command wait never returned). `budget` stays as
    /// documentation and as the freq==0 fallback; the wall clock (250 ms,
    /// command-class) is the real bound, checked on EVERY iteration, owned
    /// or not.
    unsafe fn wait_event_timeout(
        &mut self,
        want: u32,
        budget: u32,
        _uart: &mut crate::drivers::uart::Uart,
    ) -> Option<(u32, u32)> {
        let freq = crate::arch::aarch64::counter_frequency_hz();
        let start = crate::arch::aarch64::counter_value();
        let budget_ticks = wait_budget_ticks(freq, 250);
        let mut n = 0u32;
        loop {
            if freq != 0 && wait_expired(crate::arch::aarch64::counter_value(), start, budget_ticks)
            {
                return None;
            }
            let e = self.evt_head();
            let owned = (e.control & 1 != 0) == self.evt_cycle;
            if owned {
                let ty = trb_type(e.control);
                self.evt_retire();
                if ty == want {
                    return Some((e.status, e.control));
                }
                if ty == TRB_TYPE_TRANSFER_EVENT {
                    // 2026-09-18 two-device: don't drop the other device's
                    // streaming completion while recovering an endpoint.
                    defer_foreign_transfer(self.idx, &e);
                } else {
                    (*core::ptr::addr_of_mut!(XHCI_DIAG)).noise_events += 1;
                }
            } else {
                n += 1;
                if freq == 0 && n > budget {
                    return None;
                }
                udelay(1);
            }
        }
    }

    /// Non-blocking: consume the next event if ready, but only transfer
    /// events belonging to `want_slot` are returned and consumed. A transfer
    /// event for ANOTHER slot (second device on this controller) is LEFT ON
    /// THE RING — usb_uvc::pump() drains it later in the same poll() pass —
    /// and non-transfer events are consumed silently. 2026-10-22: returns the
    /// `ServiceEvent` split so `poll_ctrl` can keep draining past noise
    /// instead of ending the tick on a single port-status event.
    /// For a matching transfer event returns
    /// (slot, ep_dci, raw status, param) — param added 2026-09-18 so
    /// poll_ctrl can hand same-slot video completions to usb_uvc
    /// (the MS2109's HID iface and video endpoint share ONE slot).
    pub unsafe fn service_one(&mut self, want_slot: u8) -> ServiceEvent {
        let e = self.evt_head();
        let owned = (e.control & 1 != 0) == self.evt_cycle;
        if !owned {
            return ServiceEvent::Empty;
        }
        let ty = trb_type(e.control);
        if ty != TRB_TYPE_TRANSFER_EVENT {
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).noise_events += 1;
            self.evt_retire();
            return ServiceEvent::ConsumedNoise;
        }
        let slot = event_slot_id(e.control);
        if slot != want_slot {
            if !slot_live(self.idx, slot) {
                // Dead-slot ghost (owner unplugged with TDs outstanding):
                // consume-and-discard — leaving it queued head-of-line
                // blocks every other device on this shared ring
                // (2026-09-18, F9). Events for the OTHER LIVE device still
                // stay queued for their own pump. Consumed → keep draining.
                (*core::ptr::addr_of_mut!(XHCI_DIAG)).dead_slot_purged += 1;
                self.evt_retire();
                return ServiceEvent::ConsumedNoise;
            }
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).foreign_slot_left += 1;
            // 2026-09-18 two-device: the other live device's completion
            // stays queued for its own pump; never consume it here.
            return ServiceEvent::Empty;
        }
        self.evt_retire();
        // Endpoint ID (DCI) is bits [20:16] of the event control dword.
        let dci = ((e.control >> 16) & 0x1F) as u8;
        ServiceEvent::Transfer(slot, dci, e.status, e.param)
    }
}

/// RAII guard: only one caller may walk the HID rings at a time. `poll()` now
/// has multiple callers (main loop, GUI frame paths, blocking widget loops);
/// a nested or concurrent walk would break the single-outstanding-TRB
/// invariant, so late arrivals simply skip the tick.
struct XhciPollGuard;

impl XhciPollGuard {
    #[inline]
    fn try_acquire() -> Option<Self> {
        if POLL_IN_PROGRESS
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            Some(Self)
        } else {
            None
        }
    }
}

impl Drop for XhciPollGuard {
    #[inline]
    fn drop(&mut self) {
        POLL_IN_PROGRESS.store(false, Ordering::Release);
    }
}

/// Continuous main-loop poll for all configured HID endpoints. Arms any idle
/// endpoint, services one completed interrupt transfer, decodes the report and
/// injects it into the OS input ring. Non-blocking — safe every main-loop tick.
/// Read PORTSC of `port` (1-based) on the controller at `base`, or None if
/// the controller doesn't respond (bus off / still mid-reset).
unsafe fn read_portsc(base: usize, port: u8) -> Option<u32> {
    let cap = r32(base + reg::CAPLENGTH);
    if cap == 0 || cap == 0xFFFF_FFFF {
        return None;
    }
    let op = base + (cap & 0xFF) as usize;
    let sts = r32(op + reg::USBSTS);
    if sts == 0xFFFF_FFFF || (sts & STS_CNR) != 0 {
        return None;
    }
    Some(r32(op
        + reg::PORTSC_BASE
        + (port as usize - 1) * reg::PORTSC_STRIDE))
}

/// Bitmask of the 1-based root ports claimed by channels on controller `ci`
/// (bit p−1 set when some channel's PORT == p). 2026-09-18 two-device.
unsafe fn claimed_mask(ci: usize) -> u32 {
    let mut m = 0u32;
    for ch in 0..MAX_CHANNELS {
        let p = (*core::ptr::addr_of!(PORT))[ci][ch];
        if p != 0 {
            m |= 1 << (p - 1);
        }
    }
    m
}

/// Read the Current Connect Status of every root port on the controller at
/// `base` as a bitmask (bit p−1 ↔ port p). None when the controller doesn't
/// respond (bus off / mid-reset) — the caller skips the tick rather than
/// risk a spurious disconnect. Same 4-port scan cap as the old
/// any_port_connected().
unsafe fn port_ccs_mask(base: usize) -> Option<u32> {
    let nports = ((r32(base + reg::HCSPARAMS1) >> 24) & 0xFF) as u8;
    let mut m = 0u32;
    for p in 1..=nports.min(4) {
        match read_portsc(base, p) {
            Some(sc) => {
                if sc & PORT_CONNECT != 0 {
                    m |= 1 << (p - 1);
                }
            }
            None => return None,
        }
    }
    Some(m)
}

/// Rate-limited hotplug scan, run from poll(): tears down the device on any
/// claimed port that went offline, and enumerates a newly plugged device on
/// a free channel. Each controller hosts up to MAX_CHANNELS devices
/// independently (2026-09-18), so unplugging one leaves the other running.
/// Enumeration runs inline (~100 ms incl. udelays) — a one-time hiccup of
/// the calling frame loop at plug time, matching `input usb-start`.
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

    for i in 0..MAX_CTRL {
        let base = (*core::ptr::addr_of!(HOTPLUG_BASES))[i];
        if base == 0 {
            continue;
        }
        let started = (*core::ptr::addr_of!(ACTIVE_XHCI))[i].is_some();
        let ccs = match port_ccs_mask(base) {
            Some(m) => m,
            None => continue, // bus off / mid-reset: retry next tick
        };
        // Claimed mask is 0 for a never-started controller; the debounce in
        // hotplug_decide_multi applies uniformly (two ticks before Connect).
        let claimed = claimed_mask(i);
        let in_cooldown = now < (*core::ptr::addr_of!(HOTPLUG_RETRY_AT))[i];
        let pending = &mut (*core::ptr::addr_of_mut!(HOTPLUG_PENDING))[i];
        match hotplug_decide_multi(claimed, ccs, pending, in_cooldown, MAX_CHANNELS) {
            MultiAction::None => {}
            MultiAction::Disconnect(port) => {
                // Tear down ONLY the channel owning this port; the other
                // channel's device keeps running. (claimed != 0 implies the
                // controller was started.)
                for ch in 0..MAX_CHANNELS {
                    if (*core::ptr::addr_of!(PORT))[i][ch] == port {
                        if (*core::ptr::addr_of!(HID_CH))[i] as usize == ch {
                            for e in (*core::ptr::addr_of_mut!(HID_EPS))[i].iter_mut() {
                                *e = None;
                            }
                            (*core::ptr::addr_of_mut!(HID_CH))[i] = 0xFF;
                        }
                        (*core::ptr::addr_of_mut!(SLOT))[i][ch] = 0;
                        (*core::ptr::addr_of_mut!(PORT))[i][ch] = 0;
                    }
                }
                // UVC state (if the dongle was this port's device) resets only
                // when its controller+port match — a dongle on another
                // controller/port is untouched.
                #[cfg(feature = "usb-uvc")]
                crate::drivers::usb_uvc::on_disconnect(i, port);
                #[cfg(feature = "bt-usb")]
                tree::on_root_disconnect(i, port);
                HOTPLUG_DISCONNECTS.fetch_add(1, Ordering::Relaxed);
                let mut u = crate::drivers::uart::Uart::new();
                u.write_line("nexusai: usb hid disconnected — hotplug scan resumed");
                return; // statics changed; rescan next tick
            }
            MultiAction::Connect(port) => {
                let mut u = crate::drivers::uart::Uart::new();
                u.write_line("nexusai: usb hotplug — device connected, enumerating");
                let ok = if !started {
                    // Fresh controller: legacy boot path — Xhci::start +
                    // enumerate channel 0 (reset_connected_port(0) picks the
                    // first connected port, which is the debounced one).
                    start_and_enable_slot(base, &mut u);
                    (*core::ptr::addr_of!(ACTIVE_XHCI))[i].is_some()
                } else {
                    // Running controller: enumerate a SECOND device on the
                    // free channel, excluding the other claimed ports.
                    let mut ch = None;
                    let mut exclude = 0u8;
                    for c in 0..MAX_CHANNELS {
                        let p = (*core::ptr::addr_of!(PORT))[i][c];
                        if p == 0 {
                            if ch.is_none() {
                                ch = Some(c);
                            }
                        } else {
                            exclude |= 1 << (p - 1);
                        }
                    }
                    match (ch, (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[i].as_mut()) {
                        (Some(ch), Some(xhci)) => enumerate_device_on(xhci, i, ch, exclude, &mut u),
                        _ => {
                            u.write_line("nexusai: xhci: controller full — hotplug skipped");
                            false
                        }
                    }
                };
                if ok {
                    HOTPLUG_CONNECTS.fetch_add(1, Ordering::Relaxed);
                } else {
                    // Enumeration failed — park this base so a broken device
                    // can't spam re-enumeration every scan tick. 1 s during
                    // the first minute after boot (fast recovery for a
                    // boot-time miss), 4 s afterwards (2026-10-26).
                    (*core::ptr::addr_of_mut!(HOTPLUG_RETRY_AT))[i] =
                        now + f * hotplug_fail_cooldown_secs(now, f);
                }
                return; // one bring-up per tick
            }
        }
    }
}

pub fn poll() {
    // Type-C role switch (2026-11-16, usb-mtp plan 3 Task 2 review fix): every
    // USB pump reaches this function — the main loop, and the
    // `virtio_input::poll_all*` paths that are the ONLY pump while a
    // foreground GUI app parks the main loop — so the role service ticks
    // here (rate-limited to 200 ms inside).  BEFORE the poll guard: its
    // `ReleaseHost` calls `release_controller`, which takes that guard.
    #[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
    crate::kernel::usb_role_svc::tick();
    // DWC3 OTG0 device mode (2026-11-16, plan 3 Task 5): same reach as the
    // role tick, outside the xHCI guard (the gadget never touches xHCI
    // state); a no-op unless the gadget is running.  Re-entry guarded inside.
    #[cfg(all(feature = "usb-mtp", feature = "board-orangepi-5b"))]
    crate::drivers::usb_dwc3_gadget::poll();
    if !kmem::ENABLE_USB_DWC3 {
        return;
    }
    // A camera on the EHCI High Speed path (2026-12-07) is collected here as
    // well as from `usb_ohci::poll`: the camera wait loops call only this
    // pump. Re-entry guarded inside; a no-op when no EHCI took a port.
    #[cfg(all(feature = "usb-uvc", target_os = "none"))]
    crate::drivers::usb_ehci::hw::poll();
    let _guard = match XhciPollGuard::try_acquire() {
        Some(g) => g,
        None => return,
    };
    unsafe {
        hotplug_tick();
        for ci in 0..MAX_CTRL {
            // 2026-10-29: a serviced transfer leaves its endpoint unarmed
            // until the next poll_ctrl pass (step 1), so a press+release
            // (two reports) cost four ticks under a cooperative scheduler.
            // Loop while a pass serviced a transfer: the next pass re-arms
            // the endpoint and drains any further completion in the SAME
            // poll.  Bounded at 4 (an idle pass returns false after one
            // event-ring peek, so the idle cost is unchanged).
            let mut passes = 0;
            while poll_ctrl(ci) && passes < 4 {
                passes += 1;
            }
        }
        // Video-streaming pump: drain completions + rearm TDs for a claimed
        // UVC camera. Runs under the same guard (one ring walker at a time).
        #[cfg(feature = "usb-uvc")]
        crate::drivers::usb_uvc::pump();
        // Device behind a hub (2026-12-19): collect the Bluetooth
        // controller's completions, re-arm its IN endpoints, look at the
        // hub's ports now and then.  Same guard, same one-walker rule.
        #[cfg(feature = "bt-usb")]
        tree::pump();
    }
}

/// Arm + service the HID endpoints of one controller (see poll()).
unsafe fn poll_ctrl(ci: usize) -> bool {
    {
        let xhci = match &mut (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[ci] {
            Some(x) => x,
            None => return false,
        };
        // 2026-09-18: no HID device on this controller (nothing enumerated
        // yet, or it is UVC-only). Return BEFORE touching the event ring —
        // every queued transfer event here belongs to the UVC stream and must
        // survive for usb_uvc::pump() (the pre-refactor code consumed one
        // event per tick regardless of owner, silently eating stream
        // completions on a UVC-only controller).
        let hid_ch = (*core::ptr::addr_of!(HID_CH))[ci];
        if hid_ch == 0xFF {
            return false;
        }
        let slot = (*core::ptr::addr_of!(SLOT))[ci][hid_ch as usize];
        let eps = &mut (*core::ptr::addr_of_mut!(HID_EPS))[ci];

        // 1) Arm any endpoint that has no transfer outstanding.
        for (i, slot_ep) in eps.iter_mut().enumerate() {
            if let Some(ep) = slot_ep {
                if ep.armed {
                    // An interrupt-IN endpoint with no data NAKs indefinitely —
                    // that is NORMAL (idle keyboard), not a wedged transfer.
                    // Never force-rearm here: enqueueing a second TRB while the
                    // hardware still owns the first breaks the single-
                    // outstanding-TRB invariant and, once the producer wraps the
                    // 64-slot ring onto HW-owned TRBs, kills the endpoint.
                    // Count long-idle periods for the hb/warmup stats only.
                    ep.armed_polls = ep.armed_polls.saturating_add(1);
                    if ep.armed_polls > HID_ARM_TIMEOUT_POLLS {
                        ep.armed_polls = 0;
                        HID_FORCE_REARMS.fetch_add(1, Ordering::Relaxed);
                    }
                }
                if !ep.armed {
                    let mut enq = ep.enq;
                    let mut cyc = ep.cycle;
                    xhci.arm_ep(i, slot, ep.dci, ep.rlen, &mut enq, &mut cyc);
                    ep.enq = enq;
                    ep.cycle = cyc;
                    ep.armed = true;
                    ep.armed_polls = 0;
                    HID_TRANSFER_ARMS.fetch_add(1, Ordering::Relaxed);
                    if !FIRST_HID_ARM_LOGGED.swap(true, Ordering::AcqRel) {
                        // 2026-10-27 console-notices: one-time probe notes go
                        // through the status-note gate (log-only by default).
                        crate::kernel::console_log::status_note("nexusai: usb hid poll armed");
                    }
                }
            }
        }

        // 2) Service one completed transfer and dispatch it to its endpoint.
        // Slot-filtered (2026-09-18): with a second device on this controller
        // its events stay queued for their own pump; HID_DCI_SEEN logging is
        // unchanged because only our slot's events are ever returned here.
        // 2026-10-22: drain PAST noise — service_one used to return None on
        // a consumed non-transfer event, ending the whole tick on one
        // port-status event while our completion sat behind it. Bounded at 8
        // so a pure-noise flood can't starve the rest of the kernel either.
        let mut noise_left = 8;
        let (_eslot, dci, status, param) = loop {
            match xhci.service_one(slot) {
                ServiceEvent::Transfer(es, ed, st_, pr) => break (es, ed, st_, pr),
                ServiceEvent::Empty => return false,
                ServiceEvent::ConsumedNoise => {
                    noise_left -= 1;
                    if noise_left == 0 {
                        return false;
                    }
                }
            }
        };
        let cc = event_completion_code(status);
        // DIAGNOSTIC: log the FIRST transfer completion on each DCI (any cc), so
        // it is unambiguous whether the keyboard endpoints (dci=5/7) ever fire.
        if dci < 32 {
            let bit = 1u64 << dci;
            if HID_DCI_SEEN.fetch_or(bit, Ordering::Relaxed) & bit == 0 {
                // 2026-10-27 console-notices: built into a stack buffer and
                // routed through the status-note gate (log-only by default).
                let mut buf = [0u8; 64];
                let mut n = 0usize;
                push_str(&mut buf, &mut n, b"  hid first completion dci=");
                n += fmt_u32(dci as u32, &mut buf[n..]);
                push_str(&mut buf, &mut n, b" cc=");
                n += fmt_u32(cc as u32, &mut buf[n..]);
                if let Ok(text) = core::str::from_utf8(&buf[..n]) {
                    crate::kernel::console_log::status_note(text);
                }
            }
        }
        let mut hid_matched = false;
        for (i, slot_ep) in eps.iter_mut().enumerate() {
            let ep = match slot_ep {
                Some(e) if e.dci == dci => e,
                _ => continue,
            };
            hid_matched = true;
            (*core::ptr::addr_of_mut!(XHCI_DIAG)).hid_events += 1;
            ep.armed = false; // completed; re-armed next tick
            ep.armed_polls = 0;
            if cc != COMP_SUCCESS && cc != CC_SHORT_PACKET {
                HID_TRANSFER_ERRORS.fetch_add(1, Ordering::Relaxed);
                if !FIRST_HID_ERROR_LOGGED.swap(true, Ordering::AcqRel) {
                    let mut u = crate::drivers::uart::Uart::new();
                    u.write(b"nexusai: usb hid transfer error cc=");
                    u.write_dec(cc as u32);
                    u.write_line("");
                }
                // A transfer error halts the endpoint; doorbells are ignored
                // until Reset Endpoint + Set TR Dequeue. Re-sync to the ring
                // slot the next arm will use, so re-arming actually restarts
                // the endpoint instead of silently going dead.
                let deq = core::ptr::addr_of!(INT_RINGS[ci][i].t[ep.enq]) as usize as u64;
                let mut u = crate::drivers::uart::Uart::new();
                let _ = xhci.recover_ep(slot, dci, deq, ep.cycle, &mut u);
                break;
            }
            let n = (ep.rlen as usize).saturating_sub((status & 0xFFFFFF) as usize);
            if n == 0 {
                break;
            }
            HID_TRANSFER_COMPLETIONS.fetch_add(1, Ordering::Relaxed);
            if !FIRST_HID_TRANSFER_LOGGED.swap(true, Ordering::AcqRel) {
                let mut u = crate::drivers::uart::Uart::new();
                u.write_line("nexusai: usb hid transfer active");
            }
            let buf_addr = core::ptr::addr_of!((*core::ptr::addr_of!(INT_BUFS))[ci][i].b) as usize;
            crate::arch::aarch64::flush_data_cache_range(buf_addr, buf_addr + ep.rlen as usize);
            let rbuf = &(*core::ptr::addr_of!(INT_BUFS))[ci][i].b;
            // The bounded raw dump of the first 24 keyboard reports that
            // stood here was removed 2026-12-14: it printed key codes of
            // whatever the operator typed first (a password included) on the
            // console, and the console tee persists them.
            if let Some(layout) = ep.touch {
                // Touch digitizer: absolute X/Y + Tip Switch from the parsed
                // report layout. Dispatch BEFORE the mouse/keyboard decoders —
                // a proto-0 digitizer with a compact endpoint would otherwise
                // be misparsed as a mouse (buttons=garbage) by
                // decode_mouse_report.
                if let Some(s) =
                    crate::drivers::usb_hid::decode_digitizer_report(&layout, &rbuf[..n])
                {
                    let x_max = layout.x.map(|f| f.logical_max).unwrap_or(0);
                    let y_max = layout.y.map(|f| f.logical_max).unwrap_or(0);
                    crate::drivers::virtio_input::inject_touch_abs(
                        s.x, s.y, x_max, y_max, s.tip_down,
                    );
                }
            } else if ep.is_mouse {
                if let Some(m) = crate::drivers::usb_hid::decode_mouse_report(&rbuf[..n]) {
                    crate::drivers::virtio_input::inject_mouse(m.dx, m.dy, m.buttons);
                }
            } else {
                // 2026-10-26 report-protocol fallback (enumeration marked
                // this interface report_proto when SET_PROTOCOL(boot)
                // failed): the report is in the device's REPORT layout, not
                // the 8-byte boot layout. When the descriptor declared a
                // Report ID and the report is wider than 8 bytes, strip the
                // 1-byte ID prefix — keyboards of this class keep the
                // boot-shaped [modifiers, reserved, keys…] array after it.
                // A wider report with NO Report ID is the NKRO-bitmap class:
                // feeding it to the boot differ would decode bitmap bytes as
                // phantom usages, so count + log once and drop instead.
                let mut rep = &rbuf[..n];
                if ep.report_proto && n > 8 {
                    if ep.report_id {
                        rep = &rbuf[1..n];
                    } else {
                        HID_REPORTPROTO_SKIPS.fetch_add(1, Ordering::Relaxed);
                        if !FIRST_REPORTPROTO_LOGGED.swap(true, Ordering::AcqRel) {
                            let mut u = crate::drivers::uart::Uart::new();
                            u.write(b"nexusai: usb hid report-protocol keyboard, undecodable layout (dci=");
                            u.write_dec(dci as u32);
                            u.write_line(") — reports dropped");
                        }
                        break;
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
                let cnt = crate::drivers::usb_hid::diff_keyboard_report(&ep.prev, &cur, &mut diffs);
                HID_KEY_REPORTS.fetch_add(1, Ordering::Relaxed);
                if cnt != 0 {
                    HID_KEY_DIFFS.fetch_add(cnt as u64, Ordering::Relaxed);
                    if !FIRST_HID_KEY_REPORT_LOGGED.swap(true, Ordering::AcqRel) {
                        let mut u = crate::drivers::uart::Uart::new();
                        u.write_line("nexusai: usb keyboard report active");
                    }
                }
                for k in diffs.iter().take(cnt) {
                    crate::drivers::virtio_input::inject_key(k.code, k.pressed);
                }
                ep.prev = cur;
            }
            break;
        }
        if !hid_matched {
            // 2026-09-18 same-slot fix: on the MS2109 the HID interface and
            // the UVC video endpoint share ONE xHCI slot, so service_one
            // (slot-filtered only) hands video completions (e.g. dci=7) to
            // this HID path — pre-fix they were silently dropped here, one
            // per poll tick, which starved the stream to ZERO frames on
            // silicon. Route them to the UVC driver instead. Safe under the
            // XhciPollGuard: poll_ctrl and usb_uvc::pump run sequentially on
            // the same "thread", never concurrently.
            #[cfg(feature = "usb-uvc")]
            {
                if crate::drivers::usb_uvc::inject_event(_eslot, dci, status, param) {
                    (*core::ptr::addr_of_mut!(XHCI_DIAG)).uvc_routed_events += 1;
                } else {
                    (*core::ptr::addr_of_mut!(XHCI_DIAG)).unknown_dci_drops += 1;
                }
            }
            #[cfg(not(feature = "usb-uvc"))]
            {
                let _ = param;
                (*core::ptr::addr_of_mut!(XHCI_DIAG)).unknown_dci_drops += 1;
            }
        }
    }
    true
}

/// Enumerate one device on channel `ch` of the RUNNING controller `ci`,
/// skipping root ports in the `exclude_port` bitmask (1-based; ports already
/// claimed by the other channel). 2026-09-18 two-device refactor: this is the
/// body that used to live inline in `start_and_enable_slot` after
/// `Xhci::start`, unchanged in order and log output for the ch=0 case —
/// enable slot → fresh port reset + Address Device (3 retries) → 2-stage
/// device descriptor → config descriptor into CFG_BUF → SET_CONFIGURATION →
/// UVC-first claim hook → HID parse/configure/store. Returns true when the
/// channel now owns a fully enumerated device (SLOT/PORT[ci][ch] set).
unsafe fn enumerate_device_on(
    xhci: &mut Xhci,
    ci: usize,
    ch: usize,
    exclude_port: u8,
    uart: &mut crate::drivers::uart::Uart,
) -> bool {
    // Enable Slot first (port-independent), then do a FRESH port reset
    // immediately before Address Device (U-Boot order), retrying on the
    // wire transaction error (cc=4) that a too-short recovery can cause.
    let slot = match xhci.enable_slot(uart) {
        Some(s) => s,
        None => return false,
    };
    let mut addressed = false;
    let mut last_port = 0u8;
    let mut last_speed = 0u8;
    for attempt in 0..3u32 {
        let (port, speed) = match xhci.reset_connected_port(exclude_port, uart) {
            Some(ps) => ps,
            None => {
                uart.write_line("  xhci: no connected port found");
                return false;
            }
        };
        last_port = port;
        last_speed = speed;
        uart.write(b"  xhci: address attempt ");
        uart.write_dec(attempt + 1);
        uart.write_line("");
        if xhci.address_device(slot, port, speed, ch, uart) {
            addressed = true;
            break;
        }
        udelay(50_000);
    }
    if !addressed {
        uart.write_line("  xhci: address_device failed after retries");
        return false;
    }
    let port = last_port;
    let speed = last_speed;
    let buf = core::ptr::addr_of_mut!(XFER_BUF[ci]);
    let p = (*buf).b.as_mut_ptr();
    let cfg = core::ptr::addr_of_mut!(CFG_BUF[ci]);
    let cp = (*cfg).b.as_mut_ptr();
    let nul = core::ptr::null_mut();

    // 1) Device descriptor, in two stages (2026-08-21). Address Device
    // programmed EP0 with the conservative mps=8 (`ep0_max_packet_for_speed`
    // for LS/FS), but a Full-Speed keyboard may legally declare
    // bMaxPacketSize0 = 16/32/64 and would then answer the 18-byte read
    // with >8-byte packets — an mps=8 EP0 context rejects those
    // (Transaction/Babble error) and enumeration aborts. Stage 1 reads
    // only 8 bytes (any device answers wLength=8 with ≤8-byte packets,
    // so mps=8 is always safe) and pulls the real bMaxPacketSize0 (byte
    // 7); when it exceeds the programmed mps, EP0 is reprogrammed via
    // Evaluate Context before stage 2. Mirrors the OHCI path's stage-1
    // read (usb_ohci.rs `enumerate`); implements the design doc's
    // dropped Task 8 step 6 (docs/superpowers/plans/
    // 2026-06-17-rk3588-usb-hid-keyboard-mouse.md). LS/FS devices that
    // report mps0=8 skip the Evaluate Context entirely (fast path).
    if xhci
        .control_in(slot, 0x80, 6, 0x0100, 0, p, 8, ch, uart)
        .is_none()
    {
        uart.write_line("  xhci: GET_DESCRIPTOR(device, 8) failed");
        return false;
    }
    let mps0 = u16::from((*buf).b[7]).max(8);
    if mps0 > ep0_max_packet_for_speed(speed) && !xhci.evaluate_ep0_max_packet(slot, mps0, ch, uart)
    {
        uart.write_line("  xhci: EP0 mps evaluate-context failed");
        return false;
    }
    // Stage 2: full 18-byte descriptor with the corrected EP0 mps.
    if xhci
        .control_in(slot, 0x80, 6, 0x0100, 0, p, 18, ch, uart)
        .is_none()
    {
        uart.write_line("  xhci: GET_DESCRIPTOR(device) failed");
        return false;
    }
    uart.write(b"  xhci: device vid=0x");
    uart.write_hex_u64(((*buf).b[8] as u64) | (((*buf).b[9] as u64) << 8));
    uart.write(b" pid=0x");
    uart.write_hex_u64(((*buf).b[10] as u64) | (((*buf).b[11] as u64) << 8));
    uart.write_line("");
    // Interaction log (2026-12-09, UCF LOG-007): a device answered on the bus.
    crate::kernel::interaction_svc::usb_attach(
        "xhci",
        u16::from_le_bytes([(*buf).b[8], (*buf).b[9]]),
        u16::from_le_bytes([(*buf).b[10], (*buf).b[11]]),
    );
    // bDeviceClass, kept for the hub hand-over below (XFER_BUF is reused).
    #[cfg(feature = "bt-usb")]
    let dev_class = (*buf).b[4];

    // 2) Config descriptor: 9-byte header → wTotalLength → full, into the
    // 4 KiB CFG_BUF (UVC descriptors exceed the old 255-byte XFER_BUF).
    if xhci
        .control_in(slot, 0x80, 6, 0x0200, 0, cp, 9, ch, uart)
        .is_none()
    {
        uart.write_line("  xhci: GET config(9) failed");
        return false;
    }
    let wtotal = ((*cfg).b[2] as u16) | (((*cfg).b[3] as u16) << 8);
    let cfg_val = (*cfg).b[5];
    let full = core::cmp::min(wtotal as usize, (*cfg).b.len()) as u16;
    if xhci
        .control_in(slot, 0x80, 6, 0x0200, 0, cp, full, ch, uart)
        .is_none()
    {
        uart.write_line("  xhci: GET config(full) failed");
        return false;
    }

    // 3) SET_CONFIGURATION → device becomes Configured (mouse LED on!).
    if xhci
        .control_in(slot, 0x00, 9, cfg_val as u16, 0, nul, 0, ch, uart)
        .is_none()
    {
        uart.write_line("  xhci: SET_CONFIGURATION failed");
        return false;
    }
    uart.write_line("  xhci: SET_CONFIGURATION ok (device configured)");

    // A hub on the root port (2026-12-19, feature `bt-usb`): hand it to the
    // tree code, which declares it a hub to the controller, powers its ports
    // and looks for a Bluetooth controller behind it.  The channel keeps the
    // hub's slot and root port, so the hotplug scan sees the port as taken
    // and reports its removal.  Without the feature a hub stays what it was
    // before: a device with no HID interface.
    #[cfg(feature = "bt-usb")]
    if dev_class == crate::drivers::usb_hub_logic::CLASS_HUB {
        (*core::ptr::addr_of_mut!(SLOT))[ci][ch] = slot;
        (*core::ptr::addr_of_mut!(PORT))[ci][ch] = port;
        tree::claim_hub(xhci, ci, ch, slot, port, speed, uart);
        return true;
    }

    // Dump the config descriptor so the interface/endpoint layout (incl. a
    // non-boot mouse interface) is visible.
    uart.write(b"  xhci: cfgdesc:");
    for x in (*cfg).b.iter().take(core::cmp::min(full as usize, 48)) {
        uart.write(b" ");
        uart.write_hex_u64(*x as u64);
    }
    uart.write_line("");

    // 3.5) Offer the device to the UVC driver FIRST when it carries a
    // VideoStreaming interface — but do NOT return on success (2026-09-18).
    // Combo dongles like the MacroSilicon MS2109 (VID 0x534D) carry BOTH a
    // UVC video interface and a HID interface (iface 4) on ONE slot, and
    // their firmware only starts streaming after the HID side is set up:
    // the report-descriptor read in step 5+6 is what unlocks isoc
    // completions (silicon-verified: the early-return build got ZERO video
    // completion events — pristine event ring, hid_ch=255 — while the
    // known-good build claimed both and streamed). Ordering stays
    // UVC-first: claiming HID first (the pre-2026-09 order) shadows the
    // video stream behind a 4-byte interrupt endpoint. Keyboards/mice have
    // no VS interface, so parse_uvc_info rejects them cheaply and the HID
    // flow below runs unchanged.
    let cfg_slice = core::slice::from_raw_parts(cp, full as usize);
    #[cfg(feature = "usb-uvc")]
    let uvc_claimed = match crate::drivers::usb_uvc::try_claim(
        xhci, ci, ch, slot, port, speed, cfg_slice, uart,
    ) {
        crate::drivers::usb_uvc::ClaimResult::Claimed => true,
        crate::drivers::usb_uvc::ClaimResult::NotUvc => false,
        crate::drivers::usb_uvc::ClaimResult::Failed => {
            // 2026-10-22 replug fix: a device WITH a VideoStreaming interface
            // whose claim failed (board: MS2109 replugged mid-session — the
            // claim lost the PROBE race against the just-reset device, the
            // HID claim then succeeded, and hotplug considered the device
            // SETTLED: the UVC claim was never retried, streaming=0 until
            // reboot). Fail the enumeration instead — the caller parks this
            // port for HOTPLUG_FAIL_COOLDOWN_S and re-enumerates from
            // Enable Slot, giving the claim a fresh slot + EP0 each retry.
            uart.write_line("  xhci: uvc claim failed — will re-enumerate on cooldown");
            return false;
        }
    };
    #[cfg(not(feature = "usb-uvc"))]
    let uvc_claimed = false;

    // 4) Find ALL HID interfaces (boot + non-boot) with an interrupt-IN ep.
    let mut ifaces = [crate::drivers::usb_hid::InterfaceInfo {
        iface_num: 0,
        class: 0,
        subclass: 0,
        protocol: 0,
        ep_in_addr: 0,
        ep_in_interval: 0,
        ep_in_max_packet: 0,
    }; MAX_HID];
    let nif = crate::drivers::usb_hid::find_hid_interfaces(cfg_slice, &mut ifaces);
    if nif == 0 {
        if uvc_claimed {
            // Pure UVC camera (no HID interface at all): the video channel
            // owns the slot; nothing more to configure.
            (*core::ptr::addr_of_mut!(SLOT))[ci][ch] = slot;
            (*core::ptr::addr_of_mut!(PORT))[ci][ch] = port;
            return true;
        }
        uart.write_line("  xhci: no HID interface found");
        return false;
    }
    for f in ifaces.iter().take(nif) {
        uart.write(b"  xhci: HID iface=");
        uart.write_dec(f.iface_num as u32);
        uart.write(b" sub=");
        uart.write_dec(f.subclass as u32);
        uart.write(b" proto=");
        uart.write_dec(f.protocol as u32);
        uart.write(b" ep=0x");
        uart.write_hex_u64(f.ep_in_addr as u64);
        uart.write(b" mps=");
        uart.write_dec(f.ep_in_max_packet as u32);
        uart.write_line("");
    }

    // 5+6) Configure each interrupt-IN endpoint INDEPENDENTLY (DCI order)
    // so one interface failing can't break another. For each that
    // configures OK: SET_PROTOCOL(boot) if boot-capable, SET_IDLE, store.
    let mut stored = 0u32;
    for (k, f) in ifaces.iter().take(nif).enumerate() {
        if !xhci.configure_ep(
            slot,
            port,
            speed,
            f.ep_in_addr,
            f.ep_in_max_packet,
            f.ep_in_interval,
            k,
            ch,
            uart,
        ) {
            uart.write(b"  xhci: skip iface ");
            uart.write_dec(f.iface_num as u32);
            uart.write_line(" (configure failed)");
            continue;
        }
        // SET_PROTOCOL(boot). 2026-10-26: the result was silently discarded
        // until now, so a keyboard that STALLed this request (Holtek
        // 04D9:FC61 class — the 2026-09-25 OHCI "enumerates but no
        // keystrokes" incident, usb_ohci.rs) stayed in REPORT protocol while
        // poll_ctrl decoded its reports as the 8-byte boot layout: zero keys,
        // permanently, until replug. control_in has already run the EP0
        // stall recovery on the failure path, so a single retry is cheap;
        // a second failure marks the interface report-protocol and the poll
        // path applies the Report-ID fallback instead of misdecoding.
        let mut report_proto = false;
        if f.subclass == 1
            && xhci
                .control_in(slot, 0x21, 0x0B, 0, f.iface_num as u16, nul, 0, ch, uart)
                .is_none()
            && xhci
                .control_in(slot, 0x21, 0x0B, 0, f.iface_num as u16, nul, 0, ch, uart)
                .is_none()
        {
            uart.write(b"  xhci: hid if");
            uart.write_dec(f.iface_num as u32);
            uart.write_line(" set-protocol boot failed - report protocol fallback");
            report_proto = true;
        }
        // GET_DESCRIPTOR(HID Report) FIRST (Linux fetches it before opening
        // the endpoint; combo dongles won't stream until it's read).
        // bmReqType=0x81 (IN, interface), bRequest=6, wValue=0x2200 (Report
        // desc), wIndex=iface. Must run while EP0 is healthy — BEFORE any
        // request that might STALL (a STALL halts EP0 at the xHCI level).
        // 2026-09-25: the fetched bytes are ALSO parsed now — a digitizer
        // (touch monitor, usage page 0x0D) reports are undecodable without
        // the descriptor, and 128 bytes covers every single-finger layout
        // (multi-finger descriptors that overflow simply parse as
        // non-digitizer and the interface falls back to mouse/keyboard as
        // before — no regression for the MS2109, which needs this fetch).
        let mut report_id = false;
        let touch =
            match xhci.control_in(slot, 0x81, 6, 0x2200, f.iface_num as u16, p, 128, ch, uart) {
                Some(n) if n >= 4 => {
                    let desc = core::slice::from_raw_parts(p, n);
                    // 2026-10-26: also record whether the descriptor declares
                    // Report IDs — the report-protocol keyboard fallback in
                    // poll_ctrl may strip the 1-byte ID prefix only then.
                    report_id = crate::drivers::usb_hid::descriptor_has_report_id(desc);
                    let mut reps = [crate::drivers::usb_hid::DigitizerReport::default(); 2];
                    let nrep = crate::drivers::usb_hid::parse_digitizer_reports(desc, &mut reps);
                    if nrep > 0 && reps[0].is_usable() {
                        uart.write(b"  xhci: HID iface ");
                        uart.write_dec(f.iface_num as u32);
                        uart.write(b" is a touch digitizer (report id ");
                        uart.write_dec(reps[0].report_id as u32);
                        uart.write_line(")");
                        Some(reps[0])
                    } else {
                        None
                    }
                }
                _ => None,
            };
        // SET_IDLE only for boot interfaces — non-boot ones (the mouse)
        // STALL it, which would halt EP0 and break later control transfers.
        if f.subclass == 1 {
            xhci.control_in(slot, 0x21, 0x0A, 0, f.iface_num as u16, nul, 0, ch, uart);
        }
        // Mouse: boot mouse (proto 2), or a no-boot-protocol (proto 0) HID
        // interface with a small report (the standard 3-4 byte
        // [buttons,dx,dy]). 2026-08-21: the old test was
        // `protocol != 1 && mps <= 5`, which reclassified a protocol-0
        // keyboard with a compact (≤5-byte) interrupt-IN endpoint as a
        // mouse — its key reports went to the mouse decoder and the
        // keyboard produced zero input. Boot keyboards (proto 1) are now
        // keyboard regardless of mps, and anything that is neither proto
        // 2 nor a small-report proto 0 defaults to keyboard.
        let is_mouse = f.protocol == 2 || (f.protocol == 0 && f.ep_in_max_packet <= 5);
        (*core::ptr::addr_of_mut!(HID_EPS))[ci][k] = Some(HidEp {
            ep_addr: f.ep_in_addr,
            dci: Xhci::ep_dci(f.ep_in_addr),
            proto: f.protocol,
            is_mouse,
            touch,
            report_proto,
            report_id,
            rlen: core::cmp::min(f.ep_in_max_packet, 16),
            enq: 0,
            cycle: true,
            armed: false,
            armed_polls: 0,
            prev: [0u8; 8],
        });
        stored += 1;
    }
    if stored == 0 {
        if uvc_claimed {
            // Combo dongle whose HID endpoints all failed to configure:
            // keep the channel — video works without HID (the UVC driver
            // tracks its own slot state independently).
            (*core::ptr::addr_of_mut!(SLOT))[ci][ch] = slot;
            (*core::ptr::addr_of_mut!(PORT))[ci][ch] = port;
            return true;
        }
        uart.write_line("  xhci: no HID endpoint configured");
        return false;
    }
    // The HID device owns this channel; HID_EPS/INT_RINGS/INT_BUFS are
    // per-controller so poll_ctrl finds them via HID_CH. On a combo dongle
    // (uvc_claimed) SLOT/PORT are written a second time with the SAME
    // values — harmless; HID_CH is what poll_ctrl needs, and the UVC
    // driver's claim state is independent. Same-slot video completions
    // surfacing in poll_ctrl are routed to usb_uvc::inject_event
    // (2026-09-18).
    (*core::ptr::addr_of_mut!(HID_CH))[ci] = ch as u8;
    (*core::ptr::addr_of_mut!(SLOT))[ci][ch] = slot;
    (*core::ptr::addr_of_mut!(PORT))[ci][ch] = port;
    uart.write_line("  xhci: HID online — continuous polling (all interfaces)");
    true
}

/// Phase 2 milestone entry: bring up the xHCI host at `base`, reset the
/// connected port, and Enable Slot — proving the ring/CNR/scratchpad/doorbell/
/// event mechanics on hardware. Call on the controller that showed CONNECTED
/// (usb3-otg0, 0xFC000000) after the PHY bring-up.
///
/// 2026-09-18 two-device refactor: when the controller is already running and
/// a channel is free, this instead enumerates a SECOND device on that
/// channel (the UVC dongle + HID keyboard sharing one controller). The fresh
/// bring-up path (log lines, order) is byte-identical to the pre-refactor
/// driver for the single-device case.
pub fn start_and_enable_slot(base: usize, uart: &mut crate::drivers::uart::Uart) {
    if !kmem::ENABLE_USB_DWC3 {
        return;
    }
    // Register this controller for hotplug scanning and derive its slot in
    // the per-controller statics from its position in the registry. Every
    // controller has fully independent DCBAA/rings/contexts, so a keyboard
    // on one port and a mouse on the other enumerate side by side.
    let ci = unsafe {
        let bases = &mut *core::ptr::addr_of_mut!(HOTPLUG_BASES);
        match bases.iter().position(|b| *b == base) {
            Some(i) => i,
            None => match bases.iter().position(|b| *b == 0) {
                Some(i) => {
                    bases[i] = base;
                    i
                }
                None => {
                    uart.write_line("nexusai: xhci: controller registry full");
                    return;
                }
            },
        }
    };
    unsafe {
        if (*core::ptr::addr_of!(ACTIVE_XHCI))[ci].is_some() {
            // Controller already running: claim a second device on the free
            // channel. Enumeration excludes the other channel's port(s).
            let exclude = claimed_mask(ci) as u8;
            let free = (0..MAX_CHANNELS).find(|&c| (*core::ptr::addr_of!(PORT))[ci][c] == 0);
            match (free, (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[ci].as_mut()) {
                (Some(ch), Some(xhci)) => {
                    let _ = enumerate_device_on(xhci, ci, ch, exclude, uart);
                }
                _ => uart.write_line("nexusai: xhci: controller full — two devices already online"),
            }
            return;
        }
        // Restarting this controller zeroes its rings; drop any stale HID
        // endpoint state from a previous device so poll() can't touch it.
        for e in (*core::ptr::addr_of_mut!(HID_EPS))[ci].iter_mut() {
            *e = None;
        }
        (*core::ptr::addr_of_mut!(HID_CH))[ci] = 0xFF;
        #[cfg(feature = "bt-usb")]
        tree::on_controller_reset(ci);
    }
    uart.write_line("nexusai: xhci Phase-2 bring-up (start + enable-slot)");
    unsafe {
        let mut xhci = match Xhci::start(base, ci, uart) {
            Some(x) => x,
            None => {
                uart.write_line("  xhci: start failed");
                return;
            }
        };
        if enumerate_device_on(&mut xhci, ci, 0, 0, uart) {
            (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[ci] = Some(xhci);
        }
    }
}

/// Release the host controller at `base` (2026-11-16, USB MTP plan 3 Task 2,
/// feature `usb-mtp`): the Type-C role service (`kernel::usb_role_svc`) calls
/// this when the port leaves Host/Fallback, so Idle/Blocked/Degraded/Device
/// mean "OTG0 xHCI not running" (controller ruling R6).  Only a later
/// `start_and_enable_slot(base)` (the role machine's `StartHost`) brings it
/// back — that path already halts + HCRSTs a previously started controller.
///
/// Order: halt first (USBCMD.RUN=0, wait USBSTS.HCH up to 20 ms; xHCI 1.2
/// §5.4.2 bounds the halt at 16 ms) so no DMA lands in the rings while the
/// per-controller state is cleared; then the same per-channel teardown
/// `hotplug_tick` does on a Disconnect (HID endpoints, SLOT/PORT, the UVC
/// claim), drop `ACTIVE_XHCI[i]`, and unregister the base so the hotplug
/// scan no longer enumerates on it.  Returns false only when the poll guard
/// could not be taken (another core inside `poll()` for > 10 ms) — nothing
/// was changed then and the caller retries.  A never-registered base is a
/// no-op (true).
#[cfg(feature = "usb-mtp")]
pub fn release_controller(base: usize) -> bool {
    if !kmem::ENABLE_USB_DWC3 {
        return true;
    }
    let f = crate::arch::aarch64::counter_frequency_hz();
    let start = crate::arch::aarch64::counter_value();
    let _guard = loop {
        if let Some(g) = XhciPollGuard::try_acquire() {
            break g;
        }
        if f == 0
            || wait_expired(
                crate::arch::aarch64::counter_value(),
                start,
                wait_budget_ticks(f, 10),
            )
        {
            return false;
        }
        core::hint::spin_loop();
    };
    unsafe {
        let bases = &mut *core::ptr::addr_of_mut!(HOTPLUG_BASES);
        let Some(i) = bases.iter().position(|b| *b == base) else {
            return true;
        };
        let cap = r32(base + reg::CAPLENGTH);
        if cap != 0 && cap != 0xFFFF_FFFF {
            let op = base + (cap & 0xFF) as usize;
            if r32(op + reg::USBSTS) & STS_HALT == 0 {
                let c = r32(op + reg::USBCMD);
                w32(op + reg::USBCMD, c & !CMD_RUN);
                let t0 = crate::arch::aarch64::counter_value();
                while r32(op + reg::USBSTS) & STS_HALT == 0 {
                    if f == 0
                        || wait_expired(
                            crate::arch::aarch64::counter_value(),
                            t0,
                            wait_budget_ticks(f, 20),
                        )
                    {
                        let mut u = crate::drivers::uart::Uart::new();
                        u.write_line("nexusai: xhci: release halt timeout (state dropped anyway)");
                        break;
                    }
                    udelay(1);
                }
            }
        }
        for ch in 0..MAX_CHANNELS {
            let port = (*core::ptr::addr_of!(PORT))[i][ch];
            if port != 0 {
                #[cfg(feature = "usb-uvc")]
                crate::drivers::usb_uvc::on_disconnect(i, port);
                HOTPLUG_DISCONNECTS.fetch_add(1, Ordering::Relaxed);
            }
            (*core::ptr::addr_of_mut!(SLOT))[i][ch] = 0;
            (*core::ptr::addr_of_mut!(PORT))[i][ch] = 0;
        }
        for e in (*core::ptr::addr_of_mut!(HID_EPS))[i].iter_mut() {
            *e = None;
        }
        (*core::ptr::addr_of_mut!(HID_CH))[i] = 0xFF;
        #[cfg(feature = "bt-usb")]
        tree::on_controller_reset(i);
        (*core::ptr::addr_of_mut!(ACTIVE_XHCI))[i] = None;
        (*core::ptr::addr_of_mut!(HOTPLUG_PENDING))[i] = 0;
        (*core::ptr::addr_of_mut!(HOTPLUG_RETRY_AT))[i] = 0;
        bases[i] = 0;
    }
    true
}

// ── usb_uvc accessors ───────────────────────────────────────────────────────
// The UVC class driver drives the video-streaming ring through these; they
// wrap module-private helpers without widening the existing HID-facing API.

/// xHCI Endpoint DCI for a USB endpoint address (usb_uvc).
pub fn ep_dci_pub(ep_addr: u8) -> u8 {
    Xhci::ep_dci(ep_addr)
}

/// Completion code of a transfer-event status dword (usb_uvc).
pub fn event_cc_pub(status: u32) -> u8 {
    event_completion_code(status)
}

/// Physical base of a controller's VIDEO_RING (usb_uvc error recovery).
pub fn video_ring_phys_pub(ci: usize) -> u64 {
    unsafe { core::ptr::addr_of!(VIDEO_RING[ci]) as usize as u64 }
}

/// Current MFINDEX of controller `ci` (usb_uvc `camera diag` — lets the
/// operator compare next_fid against the live microframe counter when
/// diagnosing missed-service storms, 2026-09-18). None when the controller
/// isn't running.
pub fn mfindex_pub(ci: usize) -> Option<u16> {
    if ci >= MAX_CTRL {
        return None; // a camera on a non-xHCI host (usb_uvc::HOST_CTRL)
    }
    unsafe {
        if ci >= MAX_CTRL {
            return None;
        }
        (*core::ptr::addr_of!(ACTIVE_XHCI))[ci]
            .as_ref()
            .map(|x| x.mfindex())
    }
}

/// Snapshot of the event-ring routing tallies (`camera diag`).
pub fn xhci_diag_snapshot() -> XhciDiag {
    unsafe { *core::ptr::addr_of!(XHCI_DIAG) }
}

/// Event-ring head state of controller `ci` (`camera diag`, 2026-09-18):
/// (evt_deq, evt_cycle, head control, head status, head param, ERDP
/// readback, IMAN, IMODI). A head whose cycle bit never flips with ERDP
/// stuck = the HC never posts; a consumed head with no UVC counter moving
/// = we consume blind. None when the controller isn't running.
#[allow(clippy::type_complexity)]
pub fn event_ring_head_pub(ci: usize) -> Option<(usize, bool, u32, u32, u64, u64, u32, u32)> {
    if ci >= MAX_CTRL {
        return None; // a camera on a non-xHCI host (usb_uvc::HOST_CTRL)
    }
    unsafe {
        if ci >= MAX_CTRL {
            return None;
        }
        let xhci = (*core::ptr::addr_of!(ACTIVE_XHCI))[ci].as_ref()?;
        let evt = core::ptr::addr_of!(EVENT_RING[ci]);
        let e = (*evt).t[xhci.evt_deq];
        let erdp = r64(xhci.rt + 0x20 + 0x18);
        let iman = r32(xhci.rt + 0x20);
        let imodi = r32(xhci.rt + 0x20 + 0x04);
        Some((
            xhci.evt_deq,
            xhci.evt_cycle,
            e.control,
            e.status,
            e.param,
            erdp,
            iman,
            imodi,
        ))
    }
}

/// SLOT/HID_CH state of controller `ci` (`camera diag`, 2026-09-18): which
/// slot ids the channels own and which channel is the HID one — exposes
/// slot-id mismatches (orphaned claims) on the console.
pub fn slots_pub(ci: usize) -> Option<([u8; 2], u8)> {
    if ci >= MAX_CTRL {
        return None; // a camera on a non-xHCI host (usb_uvc::HOST_CTRL)
    }
    unsafe {
        if ci >= MAX_CTRL {
            return None;
        }
        Some((
            (*core::ptr::addr_of!(SLOT))[ci],
            (*core::ptr::addr_of!(HID_CH))[ci],
        ))
    }
}

/// EP State readback for `camera diag` (2026-09-18 — the decisive isoc
/// instrument): DCBAA[slot] → device context → EP context of `dci` →
/// dw0[7:0] = EP State (0=disabled 1=running 2=halted 3=stopped 4=error).
/// The device context is HC-OWNED memory: flush (clean+invalidate) its
/// cache line before the volatile read, or we'd print a stale CPU copy.
pub fn ep_state_pub(ci: usize, slot: u8, dci: u8) -> Option<u8> {
    if ci >= MAX_CTRL {
        return None; // a camera on a non-xHCI host (usb_uvc::HOST_CTRL)
    }
    unsafe {
        if ci >= MAX_CTRL || slot == 0 || dci == 0 {
            return None;
        }
        let xhci = (*core::ptr::addr_of!(ACTIVE_XHCI))[ci].as_ref()?;
        let dev = (*core::ptr::addr_of!(DCBAA[ci])).ptrs[slot as usize];
        if dev == 0 {
            return None;
        }
        let ep_ctx = dev as usize + xhci.ctx_size * dci as usize;
        crate::arch::aarch64::flush_data_cache_range(ep_ctx, ep_ctx + xhci.ctx_size);
        let w0 = (ep_ctx as *const u32).read_volatile();
        Some((w0 & 0xFF) as u8)
    }
}

/// Read one device-context entry (5 dwords) by index (0 = slot ctx,
/// N = endpoint ctx with DCI N). `camera diag` full dump, 2026-09-18 —
/// answers "which context adds actually landed" (EP0 at idx 1 must be
/// nonzero; the isoc EP at idx=dci was all-zero on silicon despite the
/// Configure Endpoint returning cc=1). Same flush+volatile discipline as
/// ep_state_pub.
pub fn devctx_read_pub(ci: usize, slot: u8, idx: usize) -> Option<[u32; 5]> {
    if ci >= MAX_CTRL {
        return None; // a camera on a non-xHCI host (usb_uvc::HOST_CTRL)
    }
    unsafe {
        if ci >= MAX_CTRL || slot == 0 || idx >= 32 {
            return None;
        }
        let xhci = (*core::ptr::addr_of!(ACTIVE_XHCI))[ci].as_ref()?;
        let dev = (*core::ptr::addr_of!(DCBAA[ci])).ptrs[slot as usize];
        if dev == 0 {
            return None;
        }
        let base = dev as usize + xhci.ctx_size * idx;
        crate::arch::aarch64::flush_data_cache_range(base, base + xhci.ctx_size);
        let mut w = [0u32; 5];
        for (i, v) in w.iter_mut().enumerate() {
            *v = ((base + i * 4) as *const u32).read_volatile();
        }
        Some(w)
    }
}

/// Device-context dump for `camera diag` (2026-09-18 — the decisive readout
/// slot context dw0/dw3 (Slot State is dw3[31:27]: 0=Disabled/Enabled,
/// 1=Default, 2=Addressed, 3=Configured), EP context dw0..dw4 raw, the DCBAA
/// entry used, and the video-ring base for comparison against the EP's TR
/// dequeue pointer (dw2 | dw3). Same discipline as ep_state_pub: flush
/// (clean+invalidate) the HC-owned context lines before volatile reads.
/// Note: EP State proper is dw0[2:0] (§6.2.3); dw0[7:0] is kept for
/// continuity with the earlier ep_state readout.
pub struct DevCtxDump {
    pub slot_dw0: u32,
    pub slot_dw3: u32,
    pub ep: [u32; 5],
    pub devctx_phys: u64,
    pub video_ring_phys: u64,
}

pub fn devctx_dump_pub(ci: usize, slot: u8, dci: u8) -> Option<DevCtxDump> {
    if ci >= MAX_CTRL {
        return None; // a camera on a non-xHCI host (usb_uvc::HOST_CTRL)
    }
    unsafe {
        if ci >= MAX_CTRL || slot == 0 || dci == 0 {
            return None;
        }
        let xhci = (*core::ptr::addr_of!(ACTIVE_XHCI))[ci].as_ref()?;
        let dev = (*core::ptr::addr_of!(DCBAA[ci])).ptrs[slot as usize];
        if dev == 0 {
            return None;
        }
        let base = dev as usize;
        crate::arch::aarch64::flush_data_cache_range(base, base + xhci.ctx_size * 32);
        let slot_dw0 = (base as *const u32).read_volatile();
        let slot_dw3 = ((base + 12) as *const u32).read_volatile();
        let epb = base + xhci.ctx_size * dci as usize;
        let mut ep = [0u32; 5];
        for (i, w) in ep.iter_mut().enumerate() {
            *w = ((epb + i * 4) as *const u32).read_volatile();
        }
        Some(DevCtxDump {
            slot_dw0,
            slot_dw3,
            ep,
            devctx_phys: dev,
            video_ring_phys: video_ring_phys_pub(ci),
        })
    }
}

/// Resolve a transfer-event pointer that is NOT a TD data-buffer pointer by
/// walking VIDEO_RING (usb_uvc, 2026-09-18 F8). Per xHCI §4.11.3.1 the
/// Transfer Event's pointer field is the address of the ring TRB that
/// completed; the DWC3 in this tree reports the data-buffer pointer instead
/// (which is why the direct match works on silicon today). When `trb_addr`
/// matches a ring slot's address, return that TRB's data pointer so the
/// caller can map it to a TD buffer; None when it matches nothing. The HW
/// only READS transfer-ring TRBs, so no cache maintenance is needed here.
pub unsafe fn video_ring_trb_lookup(ci: usize, trb_addr: u64) -> Option<u64> {
    let ring = core::ptr::addr_of!(VIDEO_RING[ci]);
    let base = ring as usize as u64;
    let stride = core::mem::size_of::<Trb>() as u64;
    for i in 0..VIDEO_TRBS {
        if base + i as u64 * stride == trb_addr {
            return Some((*ring).t[i].param);
        }
    }
    None
}

/// Hub on a root port and the Bluetooth controller behind it (2026-12-19).
#[cfg(feature = "bt-usb")]
#[path = "usb_xhci_tree.rs"]
mod tree;
#[cfg(feature = "bt-usb")]
pub use tree::{bt_identity, bt_send_acl, bt_send_command, tree_status, TreeStatus};

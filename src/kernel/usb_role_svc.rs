//! Type-C role service for the Orange Pi 5B OTG0 USB-C port (2026-11-16, USB
//! MTP board transport plan 3 Task 2; features `usb-mtp` +
//! `board-orangepi-5b`).  Feeds one FUSB302 reading per 200 ms into the
//! pure `usb_role::RoleMachine` and performs the `Act`s it returns, in order,
//! on real hardware.  This is the ONLY code that drives GPIO3_C0
//! (`vbus_typec`) high on a `usb-mtp` image (constraints: VBUS rule) — the
//! two direct `enable_otg_vbus` calls (boot, `input usb-start`) are
//! compiled out under `usb-mtp`.
//!
//! Act → hardware:
//! * `VbusOff`     → `usb2phy_rk3588::disable_otg_vbus`, then the gate
//!   readback must read off (`usb: vbus gate mismatch` otherwise).
//! * `ReleaseHost` → `usb_xhci::release_controller(OTG0)` (ruling R6: every
//!   unpowered role means OTG0 xHCI not running).
//! * `StartHost`   → `usb_xhci::start_and_enable_slot(OTG0)` — deferred to
//!   `boot_host_start` while boot has not brought the PHYs up yet.
//! * `VbusOn`      → gate readback must read off first; then STATUS0.VBUSOK
//!   is RE-READ in the same tick and the rail is switched on only if the
//!   line is dead.  A refusal skips the rest of the transition and resets
//!   the machine to `Idle` (the reality: rail off, host released); the next
//!   read then lands in `Blocked`.
//! * `StartGadget` → `usb_dwc3_gadget::start` (Task 5; a no-op unless built
//!   with `NEXUSAI_USB_GADGET=1`, ruling R4) — deferred while an OTG0 host
//!   release is still owed, so device mode never runs over a live xHCI.
//! * `StopGadget` → `usb_dwc3_gadget::stop`, then the live export session
//!   ends as `Unplugged` (constraints: VBUSOK falling ends it) and the MTP
//!   transport is reset — in that order, no `usb_export` lock held.
//!
//! Tick coverage (review fix 2026-11-16): `tick` runs from the top of
//! `usb_xhci::poll()` (every USB pump: main loop, `virtio_input::poll_all*`
//! GUI/dialog loops, CLI wait loops) and from `svc::service_pump` (LLM
//! inference per-layer callback, MicroPython VM hook, GUI idle waits,
//! client waits).  `tick` reads sharing from `usb_export::sharing_enabled`
//! (an atomic mirrored by `usb_export`, final-review Important 2), so it
//! never takes the `usb_export` lock and never runs `check_expiry` from
//! pump context; expiry runs from the main-loop `usb_export::tick`.
//!
//! VBUS-off safety tick (final-review Important 2, 2026-11-16):
//! `safety_tick` runs from `fault::note_checkpoint`, which the long jobs
//! that reach neither pump DO call: `llm open` model load and NPU staging
//! (load progress), `rec export` copies (`usb_export::progress`, with the
//! `usb_export` lock HELD), OTA / client fetches.  It can only switch VBUS
//! OFF: in `Host`, one non-waiting FUSB302 STATUS0 read
//! (`typec_fusb302::safety_read`) through the same detach filter, and when
//! `usb_role::safety_cut` says the peripheral is gone, `disable_otg_vbus`.
//! Nothing else — no VBUS on, no controller start/stop, no UART, no
//! `usb_export`; the next full tick sees the same reading and finishes the
//! transition (ReleaseHost, gadget start) normally.  Lock rules: SVC and
//! the driver state by `try_lock` only, I2C6 by one `try_with_bus`, skipped
//! while `TICKING` or the gadget's `POLLING` is set (so it never nests in a
//! tick or a gadget poll — a Try.SNK wait or a StartHost that reached a
//! checkpoint is covered by `TICKING`), core 0 only, and FUSB302 reads of
//! both ticks share one 200 ms slot (`NEXT_READ_AT`), so the detach
//! debounce stays two reads >= 200 ms apart.
//!
//! Bound ("long jobs"): a peripheral swapped for a PC during a long job now
//! loses our VBUS within the detach debounce (<= ~400-600 ms) of the first
//! checkpoints after the swap.  Paths that reach neither a pump nor a
//! checkpoint still see VBUS drop only when they end (plus the debounce):
//! `agent synth warm` / `llm warmup` prefix prewarm (CLI progress closure,
//! Ctrl-C + spinner only; verified 2026-11-16).  The rule that binds every
//! site: never pump USB or the service pump with `usb_export`'s lock held.
//!
//! `Cc::Absent` is one fresh DEVICE_ID sample (address NAK / non-FUSB302
//! ID) taken while no FUSB302 was ever identified — never a latch (review
//! fix 2, `fusb302_logic::classify_probe`) — and is passed with
//! `vbus_present = false` (the machine's Absent arm ignores the line; the
//! Task 1 contract).

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use crate::drivers::uart::Uart;
use crate::drivers::{typec_fusb302 as tc, usb2phy_rk3588 as phy, usb_xhci};
use crate::kernel::memory::RK3588_USB3_OTG0_BASE;
use crate::kernel::usb_export_rules::EndReason;
use crate::kernel::usb_role::{Act, Cc, Input, Role, RoleMachine};

/// Poll period (constraints: polled every 200 ms).
const TICK_MS: u64 = 200;
/// Spacing between boot probe attempts (review fix: 10-20 ms).
const PROBE_SPACING_MS: u64 = 15;

/// Re-entrancy guard: `tick` runs from the shared USB pump AND the service
/// pump, and the actions it performs (xHCI start, UART) must never find it
/// on the stack again.
static TICKING: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// `Svc::inited` for the safety tick (which never blocks on SVC).
static INITED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// Counter value before which no FUSB302 read may start — shared by the
/// full tick and the safety tick, so every read is >= `TICK_MS` apart.
static NEXT_READ_AT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// The safety tick cut VBUS; the next full tick reports it (no UART from
/// the safety tick itself).
static SAFETY_CUT_OWED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static SAFETY_CUTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

struct Svc {
    m: RoleMachine,
    inited: bool,
    /// Boot reached the old OTG0 xHCI start point (PHYs are up).
    boot_ready: bool,
    /// A `StartHost` arrived before `boot_ready`.
    host_owed: bool,
    /// `release_controller` could not take the xHCI poll guard: retried
    /// every tick until it succeeds (or a `StartHost` supersedes it).
    release_owed: bool,
    /// Gate readback disagreed with the machine on the last check.
    gate_mismatch: bool,
    mismatch_logs: u32,
    /// `VbusOn` refusals (line already powered at the re-read).
    refused: u32,
    /// A `StartGadget` arrived while `release_owed`: run once the release
    /// succeeds (cleared by `StopGadget` / `StartHost`).
    gadget_owed: bool,
    /// The PC-attached notice was given for this stay in `Device`
    /// (`usb_role::pc_notice_due`).
    pc_noted: bool,
    /// Counter value when the current unbroken run of "partner reads as Rp
    /// and powers the line" began (0 = not in such a run), and the gadget's
    /// bus-reset count at that moment (`usb_role::Role::SinkHost`).
    sink_since: u64,
    sink_resets: u32,
}

static SVC: spin::Mutex<Svc> = spin::Mutex::new(Svc {
    m: RoleMachine::new(),
    inited: false,
    boot_ready: false,
    host_owed: false,
    release_owed: false,
    gate_mismatch: false,
    mismatch_logs: 0,
    refused: 0,
    gadget_owed: false,
    pc_noted: false,
    sink_since: 0,
    sink_resets: 0,
});

/// DWC3 device mode + MTP (Task 5, filling ruling R1's hook).  The gadget
/// takes over the OTG0 core, so it waits while the xHCI release is owed.
fn gadget_start(s: &mut Svc, uart: &mut Uart) {
    if s.release_owed {
        s.gadget_owed = true;
        uart.write_line("usb: gadget start deferred (otg0 host release pending)");
        return;
    }
    s.gadget_owed = false;
    crate::drivers::usb_dwc3_gadget::start(uart);
}

/// Leaving Device (or the session ending with the cable): soft-disconnect,
/// then end the export session, then a fresh transport (Task 4 findings a
/// and the constraints' session-end rule; this module never holds the
/// `usb_export` lock, so both run outside it).
fn gadget_stop(s: &mut Svc) {
    s.gadget_owed = false;
    crate::drivers::usb_dwc3_gadget::stop();
    let _ = crate::kernel::usb_export::stop(EndReason::Unplugged);
    crate::kernel::usb_mtp_transport::reset();
}

fn mismatch(s: &mut Svc, uart: &mut Uart, what: &str) {
    s.gate_mismatch = true;
    // Bounded: a stuck gate must not flood the console at 5 Hz.
    if s.mismatch_logs < 16 {
        s.mismatch_logs += 1;
        uart.write_line(&format!("usb: vbus gate mismatch ({what})"));
    }
}

/// Perform `acts` in order.  Returns false when a `VbusOn` was refused (the
/// remaining acts were skipped and the machine was reset to `Idle`).
fn apply(s: &mut Svc, acts: &[Act], uart: &mut Uart) -> bool {
    for a in acts {
        match a {
            Act::VbusOff => {
                phy::disable_otg_vbus();
                if phy::otg_vbus_gate_on() {
                    mismatch(s, uart, "off commanded, gate reads on");
                }
            }
            Act::StopGadget => gadget_stop(s),
            Act::ReleaseHost => {
                s.host_owed = false;
                s.release_owed = !usb_xhci::release_controller(RK3588_USB3_OTG0_BASE);
                if s.release_owed {
                    uart.write_line("usb: otg0 host release deferred (xhci poll busy)");
                }
            }
            Act::StartHost => {
                s.release_owed = false;
                s.gadget_owed = false;
                if s.boot_ready {
                    usb_xhci::start_and_enable_slot(RK3588_USB3_OTG0_BASE, uart);
                } else {
                    s.host_owed = true;
                }
            }
            Act::VbusOn => {
                if phy::otg_vbus_gate_on() {
                    mismatch(s, uart, "gate already on before vbus on");
                }
                if tc::vbus_present() {
                    s.refused = s.refused.saturating_add(1);
                    uart.write_line("usb: vbus on refused - the line already carries vbus");
                    // Reality now: rail off (VbusOff/ReleaseHost of the old
                    // role already ran, or the old role was unpowered).  A
                    // fresh machine is Idle.  A refusal implies a FUSB302
                    // was identified: a Fallback VbusOn (no ID, last sample
                    // absent) reads vbus_present = false and is never
                    // refused, so we got here from SourceFound.  Once an ID
                    // was seen the driver never reports Absent again
                    // (`fusb302_logic::classify_probe`: a NAK is then a
                    // ReadError), so `new()` cannot reach Fallback.
                    s.m = RoleMachine::new();
                    return false;
                }
                phy::enable_otg_vbus(uart);
            }
            Act::StartGadget => gadget_start(s, uart),
        }
    }
    true
}

fn reconcile(s: &mut Svc, uart: &mut Uart) {
    let want = s.m.vbus();
    let mut gate = phy::otg_vbus_gate_on();
    if !want && gate {
        // Final-review minor 2: the role wants the rail off and the gate
        // reads on — re-assert off every tick (defence in depth), still
        // logged once below.
        phy::disable_otg_vbus();
        gate = phy::otg_vbus_gate_on();
        if !gate {
            // Re-assert worked: still worth one log line.
            if !s.gate_mismatch {
                mismatch(s, uart, "role wants off, gate read on (re-asserted off)");
            }
            return;
        }
    }
    if want == gate {
        s.gate_mismatch = false;
    } else if !s.gate_mismatch {
        mismatch(
            s,
            uart,
            if want {
                "role wants on, gate reads off"
            } else {
                "role wants off, gate reads on"
            },
        );
    }
}

/// Boot (where `enable_otg_vbus` used to run, before the PHY bring-up):
/// force the rail off, probe the FUSB302, print the outcome.  A failed
/// probe is retried once as the machine's second confirming read; two
/// `Absent` reads land in `Fallback` = today's behaviour (VBUS on now, OTG0
/// xHCI started at `boot_host_start`).
pub fn init(uart: &mut Uart) {
    let mut s = SVC.lock();
    // U-Boot or a warm reset may have left vbus_typec high: start from OFF.
    phy::disable_otg_vbus();
    if phy::otg_vbus_gate_on() {
        mismatch(&mut s, uart, "off at init, gate reads on");
    }
    // Review fix 2026-11-16: only a confirmed absence (address NAK on the
    // DEVICE_ID read, or a non-FUSB302 ID) is an `Absent` step; two of them
    // land in Fallback.  A valid ID followed by a failed reset/power/mask is
    // a present controller whose init `read()` retries (ReadError →
    // Degraded, never Fallback); an inconclusive ID read is re-identified
    // by the ticks.  Attempts are spaced 15 ms apart so two samples are two
    // samples, not one glitch read twice.
    let mut id = None;
    let mut init_ok = false;
    for attempt in 0..2 {
        if attempt > 0 {
            tc::delay_ms(PROBE_SPACING_MS);
        }
        let mut r = tc::probe();
        for _ in 0..3 {
            if r != Err(tc::Fusb302Error::Busy) {
                break;
            }
            tc::delay_ms(PROBE_SPACING_MS);
            r = tc::probe();
        }
        match r {
            Ok(v) => {
                id = Some(v);
                init_ok = true;
                break;
            }
            Err(tc::Fusb302Error::Init(v)) => id = Some(v),
            Err(tc::Fusb302Error::Nak | tc::Fusb302Error::BadId(_)) => {
                let acts = s.m.step(Input {
                    cc: Cc::Absent,
                    vbus_present: false,
                    sharing_enabled: false,
                    host_silent: false,
                });
                if !acts.is_empty() {
                    apply(&mut s, &acts, uart);
                }
            }
            Err(tc::Fusb302Error::Bus | tc::Fusb302Error::Busy) => {}
        }
    }
    match (id, init_ok) {
        (Some(v), true) => uart.write_line(&format!("usb: role switch fusb302 id 0x{v:02x}")),
        (Some(v), false) => uart.write_line(&format!(
            "usb: role switch fusb302 id 0x{v:02x} - init failed, retrying (otg0 vbus off)"
        )),
        (None, _) if s.m.role() == Role::Fallback => {
            uart.write_line("usb: role switch absent - otg0 vbus on as before (mtp unavailable)");
        }
        (None, _) => {
            uart.write_line("usb: role switch not identified yet (i2c6) - otg0 vbus off, retrying")
        }
    }
    s.inited = true;
    INITED.store(true, core::sync::atomic::Ordering::Release);
}

/// Boot, at the old OTG0 `start_and_enable_slot` call site (PHYs up): from
/// here on `StartHost` runs immediately; one owed by `init` (Fallback) runs
/// now.
pub fn boot_host_start(uart: &mut Uart) {
    let owed = {
        let mut s = SVC.lock();
        s.boot_ready = true;
        core::mem::take(&mut s.host_owed)
    };
    if owed {
        usb_xhci::start_and_enable_slot(RK3588_USB3_OTG0_BASE, uart);
    }
}

/// Periodic hook (review fix 2026-11-16): called from the top of
/// `usb_xhci::poll()` — before the xHCI poll guard, so `release_controller`
/// can take it — which every USB pump reaches (main loop, the 16
/// `virtio_input::poll_all*` GUI/dialog paths, CLI wait loops), and from
/// `svc::service_pump`, which every long compute path reaches (LLM per-layer
/// callback, MicroPython VM hook, GUI idle waits, client waits).
/// Rate-limited to one FUSB302 read per 200 ms; re-entry is skipped.
pub fn tick() {
    use core::sync::atomic::Ordering;
    if TICKING
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    tick_inner();
    TICKING.store(false, Ordering::Release);
}

fn tick_inner() {
    use core::sync::atomic::Ordering;
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    if !INITED.load(Ordering::Acquire) || now < NEXT_READ_AT.load(Ordering::Acquire) {
        return;
    }
    NEXT_READ_AT.store(now + f * TICK_MS / 1000, Ordering::Release);
    // Lock-free mirror (Important 2): no usb_export lock, no check_expiry.
    let sharing = crate::kernel::usb_export::sharing_enabled();
    let cc = tc::read(sharing);
    let vbus_present = match cc {
        Cc::Absent => false,
        _ => tc::line_vbus().unwrap_or(false),
    };
    let mut s = SVC.lock();
    let mut uart = Uart::new();
    if s.release_owed {
        s.release_owed = !usb_xhci::release_controller(RK3588_USB3_OTG0_BASE);
        if !s.release_owed && s.gadget_owed {
            gadget_start(&mut s, &mut uart);
        }
    }
    let was_device = s.m.role() == Role::Device;
    // 2026-12-07: a partner that reads as Rp, powers the line, and whose
    // host never resets our link for HOST_SILENT_MS is a powered hub / dock
    // / dual-role peripheral, not a PC: run the host controller on ITS VBUS
    // (`Role::SinkHost`; our rail stays off).  A reset, a configured link or
    // any other reading restarts the run.
    let resets = crate::drivers::usb_dwc3_gadget::resets();
    let sourced = cc == Cc::SinkFound && vbus_present;
    // 2026-12-08: the run start is decided by the pure
    // `usb_role::silent_run_start` (the first sourced read must open a run;
    // it did not, and SinkHost was unreachable on the board).
    let host_spoke = resets != s.sink_resets || crate::drivers::usb_dwc3_gadget::configured();
    s.sink_since =
        crate::kernel::usb_role::silent_run_start(s.sink_since, sourced, host_spoke, now);
    s.sink_resets = resets;
    let host_silent = s.sink_since != 0
        && now.saturating_sub(s.sink_since) >= f * crate::kernel::usb_role::HOST_SILENT_MS / 1000;
    let acts = s.m.step(Input {
        cc,
        vbus_present,
        sharing_enabled: sharing,
        host_silent,
    });
    if !acts.is_empty() {
        let _ = apply(&mut s, &acts, &mut uart);
        // Every role change lands in /var/log/console.log (UART too when
        // `console notices on`).
        crate::kernel::console_log::status_note(&format!("usb: role {}", s.m.role().label()));
    }
    // A safety cut leaves the machine in Host with the rail off until a
    // full read reports the detach: not a gate mismatch.
    if SAFETY_CUT_OWED.load(Ordering::Acquire) && s.m.role() == Role::Host {
        if phy::otg_vbus_gate_on() {
            reconcile(&mut s, &mut uart);
        }
    } else {
        reconcile(&mut s, &mut uart);
        if SAFETY_CUT_OWED.swap(false, Ordering::AcqRel) {
            crate::kernel::console_log::status_note(
                "usb: vbus cut by the safety tick during a long job (peripheral gone)",
            );
        }
    }
    // A PC attached with sharing enabled (2026-11-16, plan 3 Task 6):
    // queue the sign-in window, or say how to sign in headless.  After the
    // SVC lock is dropped: `usb_export` takes its own, and nothing here
    // opens a window (this runs inside USB pumps; the idle prompt does it).
    // 2026-12-07: "a PC" = a host that configured the gadget, not the CC
    // reading (`usb_role::pc_notice_due`) - a dongle or charger that reads
    // as Rp never gets a window.
    let role = s.m.role();
    if role != Role::Device {
        s.pc_noted = false;
    }
    let pc_attached = sharing
        && crate::kernel::usb_role::pc_notice_due(
            role,
            crate::drivers::usb_dwc3_gadget::configured(),
            s.pc_noted,
        );
    if pc_attached {
        s.pc_noted = true;
    }
    let left_device = was_device && role != Role::Device;
    drop(s);
    if pc_attached {
        crate::kernel::usb_export_cli::note_pc_attached();
    }
    if left_device {
        // Final-review minor 1: a window queued for a PC that is gone.
        crate::kernel::usb_export_cli::note_pc_detached();
    }
}

/// VBUS-off safety tick (final-review Important 2; module comment): called
/// from `fault::note_checkpoint`, possibly with ANY other lock held below
/// it (`usb_export` during `rec export`, I2C6 by the RTC / codec, SVC /
/// DRV, the gadget's `G`).  Only ever switches the OTG0 rail OFF; never
/// blocks, never prints, never touches `usb_export`.
pub fn safety_tick() {
    use core::sync::atomic::Ordering;
    if !INITED.load(Ordering::Acquire)
        || TICKING.load(Ordering::Acquire)
        || crate::drivers::usb_dwc3_gadget::polling()
        || crate::arch::aarch64::get_core_id() != 0
    {
        return;
    }
    let f = crate::arch::aarch64::counter_frequency_hz();
    if f == 0 {
        return;
    }
    let now = crate::arch::aarch64::counter_value();
    let due = NEXT_READ_AT.load(Ordering::Acquire);
    if now < due {
        return;
    }
    // Only Host drives VBUS with a controller to read (Fallback: none).
    let Some(s) = SVC.try_lock() else {
        return;
    };
    let role = s.m.role();
    if role != Role::Host {
        return;
    }
    // Claim the shared read slot (a full tick cannot interleave: it would
    // have set TICKING, and both run on core 0 only).
    if NEXT_READ_AT
        .compare_exchange(
            due,
            now + f * TICK_MS / 1000,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_err()
    {
        return;
    }
    let cc = tc::safety_read();
    if crate::kernel::usb_role::safety_cut(role, cc) {
        // Rail off now; the role, the xHCI and the gadget are left to the
        // full ticks: the next one reads `Open` (driver phase Restart) and
        // emits [VbusOff, ReleaseHost]; a PC then attaches through the
        // normal toggling path (SinkFound -> Device -> StartGadget).
        phy::disable_otg_vbus();
        SAFETY_CUTS.fetch_add(1, Ordering::Relaxed);
        SAFETY_CUT_OWED.store(true, Ordering::Release);
    }
    drop(s);
}

/// `usb role` (read-only: no I2C, no GPIO writes — safe over SSH).
pub fn status_lines() -> Vec<String> {
    let s = SVC.lock();
    let role = s.m.role();
    let gate = phy::otg_vbus_gate_on();
    let line = match tc::line_vbus() {
        Some(true) => "present",
        Some(false) => "absent",
        None => "unknown",
    };
    let ctl = match tc::id() {
        Some(id) => format!("fusb302 id 0x{id:02x}"),
        None => String::from("absent"),
    };
    let mut out = vec![format!(
        "usb: role {} vbus {} line {} cc {} controller {} errors {}",
        role.label(),
        if gate { "on" } else { "off" },
        line,
        tc::cc_label(),
        ctl,
        s.m.errors()
    )];
    match role {
        Role::Fallback => out.push(String::from(
            "usb: no type-c controller - otg0 vbus always on as before (mtp unavailable)",
        )),
        Role::Degraded => out.push(String::from(
            "usb: degraded - fusb302 i2c read errors; otg0 unpowered until reboot (mtp unavailable)",
        )),
        Role::Blocked => out.push(String::from(
            "usb: blocked - the peer already powers the line; vbus stays off",
        )),
        Role::SocketHost => out.push(String::from(
            "usb: socket-host - nothing on usb-c; this port runs as usb host for the \
             upright usb 2.0 socket that shares its data lines (usb-c power stays off)",
        )),
        Role::SinkHost => out.push(String::from(
            "usb: sink-host - the partner powers the line and no computer answered; \
             this port runs as usb host on the partner's power (a computer: unplug and plug again)",
        )),
        _ => {}
    }
    if s.gate_mismatch {
        out.push(format!(
            "usb: vbus gate mismatch - role wants {}, gate reads {}",
            if s.m.vbus() { "on" } else { "off" },
            if gate { "on" } else { "off" }
        ));
    }
    out.push(crate::drivers::usb_dwc3_gadget::status_line());
    let cuts = SAFETY_CUTS.load(core::sync::atomic::Ordering::Relaxed);
    if cuts > 0 {
        out.push(format!(
            "usb: vbus cut {cuts} time(s) by the safety tick (peripheral removed during a long job)"
        ));
    }
    if s.refused > 0 {
        out.push(format!(
            "usb: vbus on refused {} time(s) (line already powered)",
            s.refused
        ));
    }
    out
}

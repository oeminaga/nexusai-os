//! Type-C role and VBUS state machine (2026-11-16 — spec
//! docs/superpowers/specs/2026-11-15-usb-mtp-recording-export-design.md §1,
//! anti-goal 1: the board must never drive 5 V into a PC's port).  Pure;
//! host-tested in `tests/usb_role_tests.rs`.  The service (`usb_role_svc`)
//! feeds one `Input` per 200 ms poll of the FUSB302 and performs the
//! returned `Act`s in order.
//!
//! Invariants (`action_stream_replay_is_safe` replays every 4-input sequence
//! over Cc x vbus x sharing against a simulated VBUS line):
//! * `vbus()` is true only in `Host` or `Fallback`, and always equals the
//!   line the emitted actions leave behind.
//! * VBUS is never switched ON while the line already carries VBUS
//!   (`vbus_present`, FUSB302 STATUS0.VBUSOK) - from an unpowered role that
//!   is `Blocked`.  VBUSOK reads the line no matter who drives it, so once
//!   WE drive VBUS in `Host`/`Fallback` it reads present on every poll; the
//!   rule is "never switch on while present", not "drop out when present"
//!   (ruling R5 - otherwise the peripheral is power-cycled every ~0.6 s).
//!   In a powered role `SourceFound`+`vbus_present` keeps the role.
//! * A decision that turns VBUS off applies on the very tick, and `VbusOff`
//!   always precedes any role change (`ReleaseHost`/`StartGadget`).
//! * A decision that turns VBUS on (the WHOLE transition, including
//!   stopping the old role - controller ruling R3) applies only once the
//!   same decision was seen on 2 consecutive confirmed reads.
//! * Read trouble never powers anything: `ReadError` holds the current role,
//!   `DEGRADE_AFTER` consecutive errors latch `Degraded` (VBUS off, terminal
//!   until reboot / `new()`).  `Absent` (no controller) only means
//!   `Fallback` (today's always-on VBUS) before the first successful read;
//!   afterwards it counts as a read error.  `Busy` (controller mid-update)
//!   is neither an error nor a decision.

use alloc::vec::Vec;

/// Consecutive read errors (10 x 200 ms = 2 s) before `Degraded`.
pub const DEGRADE_AFTER: u32 = 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cc {
    Absent,
    ReadError,
    Busy,
    Open,
    /// We see Rd: a peripheral is attached, we are the source.
    SourceFound,
    /// We see Rp: a PC / charger, we are the sink.
    SinkFound,
    Audio,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Input {
    pub cc: Cc,
    pub vbus_present: bool,
    pub sharing_enabled: bool,
    /// The partner reads as Rp and powers the line, but no USB host has
    /// reset our device-mode link for `HOST_SILENT_MS` (the service times
    /// it): it is not a PC.  See `Role::SinkHost`.
    pub host_silent: bool,
}

/// How long a partner that reads as Rp may stay silent (no bus reset on the
/// gadget) before the port tries host mode on the partner's own VBUS.  A PC
/// resets a newly attached device within a few hundred ms.
pub const HOST_SILENT_MS: u64 = 5_000;

/// Start of the current "sourced and silent" run for `Input::host_silent`
/// (0 = none).  `since` is the previous value; `sourced` = Rp + line VBUS on
/// this read; `host_spoke` = the gadget saw a bus reset since the last read
/// or is configured.
///
/// 2026-12-08 (5B board, build 519121c1): the service only (re)started the
/// run inside its "restart" branch, so the FIRST sourced read after an
/// unsourced one - no new reset, nothing configured - left the start at 0
/// and `host_silent` could never become true.  `usb role` showed `device`,
/// `line present`, `cc rp-cc2`, `resets 0` for as long as the dongle stayed
/// plugged.  A run now also starts whenever none is open.
pub fn silent_run_start(since: u64, sourced: bool, host_spoke: bool, now: u64) -> u64 {
    if !sourced {
        0
    } else if since == 0 || host_spoke {
        now.max(1)
    } else {
        since
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Fallback,
    Idle,
    Host,
    Device,
    Blocked,
    Degraded,
    /// Host on the PARTNER's VBUS (2026-12-07, 5B board: an HDMI capture
    /// dongle and a camera on the USB-C port read `cc rp-cc2`, line VBUS
    /// present, and the port sat in `Device` with no host ever talking to
    /// it - nothing enumerated, no console line).  A powered hub or dock,
    /// or a dual-role partner that won the source role because we Try.SNK
    /// while sharing, sources the line and still expects US to be the USB
    /// host.  Our rail stays OFF (anti-goal 1 holds: we never drive 5 V
    /// into a line somebody else powers); only the OTG0 controller runs in
    /// host mode.  Against a real PC or a charger this is harmless: nothing
    /// connects.  Entered only after `host_silent`, kept while the reading
    /// stays Rp + VBUS, left like any unpowered role.  A PC that needed
    /// longer than `HOST_SILENT_MS` to reset us is missed until the cable is
    /// re-plugged.  BOARD-UNVERIFIED.
    SinkHost,
    /// Host with nothing on the USB-C socket (2026-12-14, 5B board: a
    /// keyboard in the single upright USB 2.0 Type-A socket was never seen).
    /// That socket is wired in parallel with the USB-C data pair (OTG0,
    /// `TYPEC0_OTG_DP/DM`; Orange Pi 5 schematic rev 1.2 sheet 23, manual:
    /// "one of which is shared with Type-C interface") and takes its 5 V
    /// straight from the always-on system rail.  A Type-A plug never touches
    /// the CC pins, so the reading stays `Open`, the port sat in `Idle` and
    /// no host controller ran for it.  With CC open nothing is attached to
    /// the USB-C socket, so the OTG0 controller runs as host for the Type-A
    /// socket.  Our switched rail (`vbus_typec`, USB-C only) stays OFF, so
    /// anti-goal 1 holds exactly as in `Idle`.  Left for any other reading.
    /// BOARD-UNVERIFIED.
    SocketHost,
}

impl Role {
    pub fn label(self) -> &'static str {
        match self {
            Role::Fallback => "fallback",
            Role::Idle => "idle",
            Role::Host => "host",
            Role::Device => "device",
            Role::Blocked => "blocked",
            Role::Degraded => "degraded",
            Role::SinkHost => "sink-host",
            Role::SocketHost => "socket-host",
        }
    }
    const fn powered(self) -> bool {
        matches!(self, Role::Host | Role::Fallback)
    }
    /// The OTG0 controller runs as host with our rail off.
    const fn unpowered_host(self) -> bool {
        matches!(self, Role::SinkHost | Role::SocketHost)
    }
}

/// VBUS-off safety tick (2026-11-16 final-review Important 2): may a FRESH
/// CC reading taken outside the full role tick switch the rail off at once?
/// The same rule the machine applies on its next step: only from `Host`
/// (the one powered role with a controller — `Fallback` has no controller,
/// so no reading exists to act on), and only on a decided reading that is
/// no longer `SourceFound`.  `ReadError` / `Busy` / `Absent` are no
/// decision.  The safety tick never switches VBUS on and never changes the
/// role: the next full tick sees the same reading and finishes the
/// transition (`safety_cut_agrees_with_the_machine` pins the equivalence).
pub fn safety_cut(role: Role, cc: Cc) -> bool {
    role == Role::Host && matches!(cc, Cc::Open | Cc::SinkFound | Cc::Audio)
}

/// When the "a PC was attached" notice (sign-in window / automatic
/// certificate session) is due.
///
/// 2026-12-07 (5B board): the notice used to fire on entering `Device`,
/// i.e. on the CC reading alone.  A capture dongle / camera whose plug reads
/// as Rp sent the port to `Device` and the sign-in window opened at boot and
/// on every plug, for a partner that can never read the share.  Rp only says
/// "something sources this line" (a charger does too); a PC is the partner
/// that ENUMERATES us.  So the notice waits for SET_CONFIGURATION on the
/// gadget (`usb_dwc3_gadget::configured`) and fires once per stay in
/// `Device` (a host that resets and re-configures does not reopen a window
/// the operator closed).
pub fn pc_notice_due(role: Role, gadget_configured: bool, already_noted: bool) -> bool {
    role == Role::Device && gadget_configured && !already_noted
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    VbusOff,
    StopGadget,
    ReleaseHost,
    StartHost,
    VbusOn,
    StartGadget,
}

pub struct RoleMachine {
    role: Role,
    /// A successful (non-error, non-absent) read has been seen.
    probed: bool,
    errors: u32,
    /// Powered target seen on the previous confirmed read.
    pending: Option<Role>,
}

impl Default for RoleMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl RoleMachine {
    pub const fn new() -> Self {
        Self {
            role: Role::Idle,
            probed: false,
            errors: 0,
            pending: None,
        }
    }

    pub fn role(&self) -> Role {
        self.role
    }

    pub fn vbus(&self) -> bool {
        self.role.powered()
    }

    pub fn errors(&self) -> u32 {
        self.errors
    }

    pub fn step(&mut self, i: Input) -> Vec<Act> {
        if self.role == Role::Degraded {
            return Vec::new();
        }
        let target = match i.cc {
            Cc::Busy => return Vec::new(),
            Cc::ReadError => return self.read_error(),
            Cc::Absent if self.probed => return self.read_error(),
            Cc::Absent => Role::Fallback,
            Cc::Open => Role::SocketHost,
            Cc::Audio => Role::Idle,
            Cc::SourceFound if i.vbus_present && self.role.powered() => self.role,
            Cc::SourceFound if i.vbus_present => Role::Blocked,
            Cc::SourceFound => Role::Host,
            Cc::SinkFound if i.vbus_present && (i.host_silent || self.role == Role::SinkHost) => {
                Role::SinkHost
            }
            Cc::SinkFound if i.sharing_enabled => Role::Device,
            Cc::SinkFound => Role::Idle,
        };
        if i.cc != Cc::Absent {
            self.probed = true;
        }
        self.errors = 0;
        if target == self.role {
            self.pending = None;
            return Vec::new();
        }
        if target.powered() {
            // VBUS-on target: the whole transition waits for a repeat.
            if self.pending != Some(target) {
                self.pending = Some(target);
                return Vec::new();
            }
        }
        self.pending = None;
        self.transition(target)
    }

    fn read_error(&mut self) -> Vec<Act> {
        // An error breaks any "2 consecutive identical decisions" run.
        self.pending = None;
        self.errors = self.errors.saturating_add(1);
        if self.errors >= DEGRADE_AFTER {
            return self.transition(Role::Degraded);
        }
        Vec::new()
    }

    fn transition(&mut self, to: Role) -> Vec<Act> {
        let from = self.role;
        let mut a = Vec::new();
        // A running host controller is kept when the new role needs one and
        // drives no rail: only the rail (if ours was on) is switched off.
        // The unplugged device is torn down by the controller's own hotplug
        // scan.  Every other change gives the controller back first.
        let keep_host = to.unpowered_host() && (from.powered() || from.unpowered_host());
        if from.powered() {
            a.push(Act::VbusOff);
            if !keep_host {
                a.push(Act::ReleaseHost);
            }
        } else if from == Role::Device {
            a.push(Act::StopGadget);
        } else if from.unpowered_host() && !keep_host {
            // Our rail was never on: only the controller is given back.
            a.push(Act::ReleaseHost);
        }
        match to {
            Role::Host => {
                a.push(Act::VbusOn);
                a.push(Act::StartHost);
            }
            Role::Device => a.push(Act::StartGadget),
            // Host controller only; never `VbusOn` (`SinkHost`: the partner
            // powers the line; `SocketHost`: the Type-A socket has its own
            // always-on 5 V).
            Role::SinkHost | Role::SocketHost if !keep_host => a.push(Act::StartHost),
            Role::Fallback => {
                a.push(Act::VbusOn);
                a.push(Act::StartHost);
            }
            _ => {}
        }
        // Fallback -> Host: already powered and already host (ruling R3):
        // the transition only confirms, nothing is torn down or restarted.
        if from == Role::Fallback && to == Role::Host {
            a.clear();
        }
        self.role = to;
        a
    }
}

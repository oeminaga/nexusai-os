//! Peer hardware of a redundancy group (2026-12-09, Task 7 of
//! `docs/superpowers/plans/2026-12-09-redundancy-group-implementation.md`).
//!
//! A vendor that builds two boards into one product can wire lines between
//! them: a FENCE line (hold the other board in reset), an ALIVE line (the
//! other board's heartbeat pin), a SELECT line (which board drives the
//! shared outputs), a POWER-OK line, and its own arbiter that names the
//! board it wants as leader.  The declaration names the lines; this module
//! drives them.  The group protocol (`nxgroup`) decides; nothing here does.
//!
//! Backends:
//! - [`NoPeerHw`]: no line declared.  A fence never succeeds, so a new
//!   leader waits out the old lease (Raft-style safety without hardware).
//! - [`EmuPeerHw`] (feature `group-peer-qemu`, QEMU bench only): the lines
//!   are ASCII messages on `virt`'s second PL011 to
//!   `tools/group_witness_emu.py`.
//! - [`GpioPeerHw`] (`soc-rk3588`): the declared bank/pin pairs on the
//!   RK3588 GPIO controllers.  BOARD-UNVERIFIED: no vendor dual board has
//!   been wired yet; the pins come only from the baked declaration (a
//!   build-time artifact), never from an operator, so the header-bus policy
//!   (`hw_bus`) does not apply to them - an operator cannot move them.

use nxgroup::MemberId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerHwError {
    /// No such line declared.
    NoLine,
    /// The line or the vendor hardware did not confirm in time.
    NoConfirm,
}

pub trait PeerHw: Send {
    /// Reset `member` (a pulse: it reboots and rejoins as a standby, so it
    /// cannot be driving the outputs when this returns).  `Ok` only when the
    /// hardware confirmed it.
    fn fence_peer(&mut self, member: MemberId) -> Result<(), PeerHwError>;
    /// The peer's alive line: `None` = no line declared.
    fn peer_alive(&mut self, member: MemberId) -> Option<bool>;
    /// Drive the select line to this board.
    fn claim_outputs(&mut self) -> Result<(), PeerHwError>;
    fn release_outputs(&mut self);
    fn power_ok(&mut self) -> Option<bool>;
    /// The vendor arbiter's latest verdict, if it gave one since the last call.
    fn arbiter(&mut self) -> Option<MemberId>;
    /// Called once per pump pass (lets a backend read its input).
    fn poll(&mut self) {}
    fn name(&self) -> &'static str;
}

/// No lines: a fence never succeeds, claiming needs no hardware.
pub struct NoPeerHw;

impl PeerHw for NoPeerHw {
    fn fence_peer(&mut self, _member: MemberId) -> Result<(), PeerHwError> {
        Err(PeerHwError::NoLine)
    }
    fn peer_alive(&mut self, _member: MemberId) -> Option<bool> {
        None
    }
    fn claim_outputs(&mut self) -> Result<(), PeerHwError> {
        Ok(())
    }
    fn release_outputs(&mut self) {}
    fn power_ok(&mut self) -> Option<bool> {
        None
    }
    fn arbiter(&mut self) -> Option<MemberId> {
        None
    }
    fn name(&self) -> &'static str {
        "none"
    }
}

/// Pure line parser shared by the emulator backend and its host test:
/// what the witness emulator sends, one ASCII line each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EmuLine {
    /// `ARB <id>`: the arbiter wants member `<id>` as leader.
    Arbiter(u8),
    /// `FENCED <id>`: the fence of `<id>` took effect.
    Fenced(u8),
    /// `ALIVE <id> <0|1>`.
    Alive(u8, bool),
    /// `POWER <0|1>`.
    Power(bool),
    /// `SELECT <id>`: the select line now points at `<id>` (answer to CLAIM).
    Select(u8),
}

#[must_use]
pub fn parse_emu_line(line: &str) -> Option<EmuLine> {
    let mut it = line.split_ascii_whitespace();
    let word = it.next()?;
    let a = it.next();
    let b = it.next();
    if it.next().is_some() {
        return None;
    }
    let id = |s: Option<&str>| s.and_then(|s| s.parse::<u8>().ok()).filter(|v| *v > 0);
    let flag = |s: Option<&str>| match s {
        Some("0") => Some(false),
        Some("1") => Some(true),
        _ => None,
    };
    match (word, b) {
        ("ARB", None) => id(a).map(EmuLine::Arbiter),
        ("FENCED", None) => id(a).map(EmuLine::Fenced),
        ("SELECT", None) => id(a).map(EmuLine::Select),
        ("POWER", None) => flag(a).map(EmuLine::Power),
        ("ALIVE", Some(_)) => Some(EmuLine::Alive(id(a)?, flag(b)?)),
        _ => None,
    }
}

#[cfg(feature = "group-peer-qemu")]
pub use emu::EmuPeerHw;

#[cfg(feature = "group-peer-qemu")]
mod emu {
    use super::{parse_emu_line, EmuLine, MemberId, PeerHw, PeerHwError};
    use crate::drivers::safety_uart as wire;
    use alloc::vec::Vec;

    /// How long a fence or claim waits for the emulator's answer.  The pump
    /// blocks meanwhile; the bench only.
    const CONFIRM_MS: u64 = 400;
    /// Our own alive line: the emulator hears `HB` at this period.
    const HB_MS: u64 = 100;

    pub struct EmuPeerHw {
        me: MemberId,
        rx: Vec<u8>,
        arb: Option<MemberId>,
        alive: [Option<bool>; nxgroup::MAX_MEMBERS + 1],
        power: Option<bool>,
        fenced: Option<u8>,
        selected: Option<u8>,
        last_hb: u64,
    }

    impl EmuPeerHw {
        #[must_use]
        pub fn new(me: MemberId) -> Self {
            wire::init();
            let mut junk = [0u8; 64];
            while wire::read(&mut junk) == junk.len() {}
            let mut s = Self {
                me,
                rx: Vec::new(),
                arb: None,
                alive: [None; nxgroup::MAX_MEMBERS + 1],
                power: None,
                fenced: None,
                selected: None,
                last_hb: 0,
            };
            s.send(&alloc::format!("HELLO {}\n", me.0));
            s
        }

        fn send(&mut self, s: &str) {
            let _ = wire::write(s.as_bytes());
        }

        fn drain(&mut self) {
            let mut chunk = [0u8; 64];
            loop {
                let n = wire::read(&mut chunk);
                self.rx.extend_from_slice(&chunk[..n]);
                if n < chunk.len() {
                    break;
                }
            }
            while let Some(p) = self.rx.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = self.rx.drain(..=p).collect();
                let Ok(text) = core::str::from_utf8(&line) else {
                    continue;
                };
                match parse_emu_line(text.trim()) {
                    Some(EmuLine::Arbiter(id)) => self.arb = Some(MemberId(id)),
                    Some(EmuLine::Fenced(id)) => self.fenced = Some(id),
                    Some(EmuLine::Select(id)) => self.selected = Some(id),
                    Some(EmuLine::Power(p)) => self.power = Some(p),
                    Some(EmuLine::Alive(id, a)) => {
                        if let Some(slot) = self.alive.get_mut(usize::from(id)) {
                            *slot = Some(a);
                        }
                    }
                    None => {}
                }
            }
            // A line that never ends must not grow without bound.
            if self.rx.len() > 256 {
                self.rx.clear();
            }
        }

        /// Wait for `done` to hold, reading the wire, up to `CONFIRM_MS`.
        fn wait(&mut self, done: impl Fn(&Self) -> bool) -> bool {
            let t0 = crate::kernel::wallclock::monotonic_ms();
            loop {
                self.drain();
                if done(self) {
                    return true;
                }
                if crate::kernel::wallclock::monotonic_ms().saturating_sub(t0) > CONFIRM_MS {
                    return false;
                }
                core::hint::spin_loop();
            }
        }
    }

    impl PeerHw for EmuPeerHw {
        fn fence_peer(&mut self, member: MemberId) -> Result<(), PeerHwError> {
            self.fenced = None;
            self.send(&alloc::format!("FENCE {}\n", member.0));
            if self.wait(|s| s.fenced == Some(member.0)) {
                Ok(())
            } else {
                Err(PeerHwError::NoConfirm)
            }
        }
        fn peer_alive(&mut self, member: MemberId) -> Option<bool> {
            self.alive.get(usize::from(member.0)).copied().flatten()
        }
        fn claim_outputs(&mut self) -> Result<(), PeerHwError> {
            self.selected = None;
            self.send(&alloc::format!("CLAIM {}\n", self.me.0));
            let me = self.me.0;
            if self.wait(|s| s.selected == Some(me)) {
                Ok(())
            } else {
                Err(PeerHwError::NoConfirm)
            }
        }
        fn release_outputs(&mut self) {
            let me = self.me.0;
            self.send(&alloc::format!("RELEASE {me}\n"));
        }
        fn power_ok(&mut self) -> Option<bool> {
            self.power
        }
        fn arbiter(&mut self) -> Option<MemberId> {
            self.arb.take()
        }
        fn poll(&mut self) {
            let now = crate::kernel::wallclock::monotonic_ms();
            if now.saturating_sub(self.last_hb) >= HB_MS {
                self.last_hb = now;
                let me = self.me.0;
                self.send(&alloc::format!("HB {me}\n"));
            }
            self.drain();
        }
        fn name(&self) -> &'static str {
            "emulator (QEMU bench)"
        }
    }
}

#[cfg(feature = "soc-rk3588")]
pub use gpio::GpioPeerHw;

#[cfg(feature = "soc-rk3588")]
mod gpio {
    use super::{MemberId, PeerHw, PeerHwError};
    use crate::drivers::gpio_rk3588::{self as g, Direction, GpioPin};
    use nxgroup::decl::{LineDecl, PeerHwDecl};

    /// A fence is a reset PULSE of this length, then the line is released
    /// and the peer reboots as a standby (QEMU 2026-12-09: a held fence kept
    /// a peer that had merely joined late out for good).  Vendor reset lines
    /// need a minimum pulse; the declaration has no field for it yet, so one
    /// conservative value.  BOARD-UNVERIFIED.
    const FENCE_HOLD_MS: u64 = 50;

    pub struct GpioPeerHw {
        hw: PeerHwDecl,
        /// The one board the lines are wired to: only in a two-member
        /// group (security review 2026-12-09: with more members a fence
        /// asked for member X would reset whichever board is wired).
        peer: Option<MemberId>,
    }

    fn pin(l: LineDecl) -> GpioPin {
        GpioPin {
            bank: l.bus,
            pin: l.pin,
        }
    }

    fn drive(l: LineDecl, active: bool) {
        g::set_direction(pin(l), Direction::Output);
        g::write_pin(pin(l), active == l.active_high);
    }

    fn sense(l: LineDecl) -> bool {
        g::set_direction(pin(l), Direction::Input);
        g::read_pin(pin(l)) == l.active_high
    }

    impl GpioPeerHw {
        #[must_use]
        pub fn new(hw: PeerHwDecl, peer: Option<MemberId>) -> Self {
            // RK3588: banks 0..=4, pins 0..=31.  A line outside that is
            // treated as undeclared (the bank table index and the pin
            // shift would fault); tools/nxgroup.py refuses it (GR12).
            let ok = |l: Option<LineDecl>| l.filter(|l| l.bus <= 4 && l.pin <= 31);
            let hw = PeerHwDecl {
                fence: ok(hw.fence),
                alive: ok(hw.alive),
                select: ok(hw.select),
                power_ok: ok(hw.power_ok),
                storage: hw.storage,
            };
            crate::drivers::cru_rk3588::enable_gpio_all();
            // Start released: never drive the select line or fence the peer
            // before the group has decided.
            if let Some(l) = hw.fence {
                drive(l, false);
            }
            if let Some(l) = hw.select {
                drive(l, false);
            }
            Self { hw, peer }
        }
    }

    impl PeerHw for GpioPeerHw {
        fn fence_peer(&mut self, member: MemberId) -> Result<(), PeerHwError> {
            if self.peer != Some(member) {
                return Err(PeerHwError::NoLine);
            }
            let l = self.hw.fence.ok_or(PeerHwError::NoLine)?;
            // Without an alive line nothing can confirm the reset took
            // effect: never report a fence that was only attempted.
            let alive = self.hw.alive.ok_or(PeerHwError::NoConfirm)?;
            drive(l, true);
            let t0 = crate::kernel::wallclock::monotonic_ms();
            while crate::kernel::wallclock::monotonic_ms().saturating_sub(t0) < FENCE_HOLD_MS {
                core::hint::spin_loop();
            }
            // Confirmed only when the peer's alive line went quiet while it
            // was held in reset.
            let quiet = !sense(alive);
            drive(l, false);
            if quiet {
                Ok(())
            } else {
                Err(PeerHwError::NoConfirm)
            }
        }
        fn peer_alive(&mut self, member: MemberId) -> Option<bool> {
            if self.peer != Some(member) {
                return None;
            }
            self.hw.alive.map(sense)
        }
        fn claim_outputs(&mut self) -> Result<(), PeerHwError> {
            if let Some(l) = self.hw.select {
                drive(l, true);
                // The pad must follow (a vendor switch holding the line
                // against us, or a wrong pin, reads back otherwise).
                if g::read_pin(pin(l)) != l.active_high {
                    drive(l, false);
                    return Err(PeerHwError::NoConfirm);
                }
            }
            Ok(())
        }
        fn release_outputs(&mut self) {
            if let Some(l) = self.hw.select {
                drive(l, false);
            }
        }
        fn power_ok(&mut self) -> Option<bool> {
            self.hw.power_ok.map(sense)
        }
        fn arbiter(&mut self) -> Option<MemberId> {
            // A vendor arbiter on GPIO answers through the select line it
            // owns; no first-release board exposes a separate verdict.
            None
        }
        fn name(&self) -> &'static str {
            "gpio (board-unverified)"
        }
    }
}

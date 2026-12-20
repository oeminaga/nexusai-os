//! FUSB302 Type-C port controller on the Orange Pi 5B OTG0 USB-C port
//! (2026-11-16, USB MTP board transport plan 3 Task 2; feature `usb-mtp`).
//!
//! I2C6 address 0x22 (vendor DT `usbc0`), the bus the HYM8563 RTC (0x51) and
//! the ES8388 codec (0x10) already share, so every access is one
//! `i2c_rk3588::with_bus(6, ..)` locked section with the same idempotent
//! pin/clock bring-up `rtc_hym8563::on_bus` does.  A lock that cannot be
//! taken is `Cc::Busy` (another driver mid-transaction — proves nothing
//! about the FUSB302), never an error.  Polled every 200 ms by
//! `kernel::usb_role_svc`; the INT_N pin (GPIO0_D3) is unused in v1, every
//! interrupt is masked.
//!
//! Cycle (Linux `drivers/usb/typec/tcpm/fusb302.c`):
//! * toggling — CONTROL2 = TOGGLE | MODE=DRP, SWITCHES0 = 0 (the chip owns
//!   the pulls); poll STATUS1A.TOGSS + STATUS0 (2 reads per tick).
//! * TOGSS = SRC_ON_CCx (`fusb302_handle_togdone_src`): Rp on that CC, MDAC
//!   at the 1.6 V Rd threshold, one STATUS0 read: COMP low = Rd confirmed →
//!   toggling off, attached-source.  COMP high = no Rd → restart toggling.
//! * TOGSS = SNK_ON_CCx (`fusb302_handle_togdone_snk`): Rd on both CCs,
//!   measure the found CC, one STATUS0 read: BC_LVL != 0 = Rp confirmed →
//!   toggling off, attached-sink.  BC_LVL = 0 → restart toggling.
//! * attached: one STATUS0 read per tick through `DetachFilter` (source:
//!   COMP open twice; sink: VBUSOK low twice once seen) → restart toggling.
//!
//! * Try.SNK (2026-11-16 review fix, ruling R7; Type-C §4.5.2.2.10): while
//!   sharing is enabled, a SRC_ON_CCx toggle-done first presents Rd on both
//!   CCs for tDRPTry (100 ms), then samples Rp twice tTryCCDebounce (15 ms)
//!   apart.  Rp both times → attached-sink (a DRP laptop became the source);
//!   otherwise the normal source attach above resumes.  The waits run with
//!   the I2C6 lock RELEASED (RTC / codec are not starved); ~120 ms blocking,
//!   once per attach, far below the 20 s watchdog.
//!
//! Probe (2026-11-16 review fix): only a NAK of the address byte on the
//! DEVICE_ID read, or a DEVICE_ID that is not a FUSB302, makes the controller
//! `Absent` (→ Fallback, today's always-on VBUS).  Once a valid ID was read,
//! every later failure — including one in the reset/power/mask sequence — is
//! a `ReadError` and the init is retried on the next tick (→ `Degraded` after
//! `DEGRADE_AFTER`), never Fallback.  An inconclusive ID read (timeout,
//! data NAK, bus busy) is retried on the next tick too.  Review fix 2: no
//! Absent is latched — while no valid ID was ever seen, EVERY `read()`
//! re-reads DEVICE_ID and reports `Absent` only for that sample's own NAK /
//! bad ID (`fusb302_logic::classify_probe`), so the role machine's "two
//! Absent samples → Fallback" are two real samples, and a FUSB302 that
//! answers later takes over.
//!
//! Steady state is 1-2 reads per tick; writes happen only on attach/detach.
//! A failed read in an attached state changes nothing on the chip, so it
//! holds the phase (one I2C glitch must not power-cycle a peripheral); a
//! failure inside a write sequence forces a toggling restart next tick.
//! Board verification: G1 (docs/evidence/board/2026-11-xx-usb-mtp-g1.md).

use crate::drivers::fusb302_logic::{self as fl, Attached, DetachFilter};
use crate::drivers::{cru_rk3588, i2c_rk3588};
use crate::kernel::usb_role::Cc;

/// The board's FUSB302 (2026-12-16, board tables: the board DT's
/// `fcs,fusb302` node via `crate::boards`; 5B: I2C6 @ 0x22 on the i2c6m3
/// pads, INT_N GPIO0_D3 - the values this file hard-coded before).  `None` =
/// none in the board's DT: every access reports a bus fault without
/// touching the bus.
const DEV: Option<crate::boards::I2cDev> = match crate::boards::current().typec {
    Some(t) => Some(t.dev),
    None => None,
};
pub const I2C_BUS: u8 = match DEV {
    Some(d) => d.bus,
    None => 0,
};
pub const I2C_ADDR: u8 = match DEV {
    Some(d) => d.addr,
    None => 0,
};

/// Clock gates + the controller's pads (board table; idempotent).  `false`
/// = no FUSB302 on this board.
fn bus_bringup() -> bool {
    let Some(d) = DEV else {
        return false;
    };
    cru_rk3588::enable_i2c(d.bus); // pclk+clk gates (idempotent)
    let _ = cru_rk3588::apply_pads(d.bus_pads); // 5B: GPIO4_B1/B0 → i2c6 func 9
    true
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fusb302Error {
    /// I2C6 lock held by another driver for > 50 ms.
    Busy,
    /// Nobody acknowledged 0x22 on the `DEVICE_ID` read: no controller.
    Nak,
    /// Timeout / data NAK / any failure after the address was acknowledged.
    Bus,
    /// Something answered at 0x22 but `DEVICE_ID` is not a FUSB302.
    BadId(u8),
    /// A valid FUSB302 `DEVICE_ID` was read, but reset/power/mask/toggle
    /// failed: present, retried by `read()` (never Absent).
    Init(u8),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// Valid ID read, reset/power/mask/toggle not (yet) completed.
    Init,
    /// Write sequence interrupted (or never started): restart toggling.
    Restart,
    Toggling,
    Attached {
        filter: DetachFilter,
        cc2: bool,
    },
}

struct Drv {
    /// `DEVICE_ID` once a valid ID was read (never cleared).
    id: Option<u8>,
    /// The most recent DEVICE_ID sample (taken only while `id` is None) was
    /// an address NAK / non-FUSB302 ID.  Informational (`vbus_present`):
    /// never consulted to answer `read()`.
    last_absent: bool,
    phase: Phase,
    /// STATUS0.VBUSOK of the last successful read; None = no read yet /
    /// last read failed.
    line_vbus: Option<bool>,
    last: Cc,
    last_cc2: bool,
}

static DRV: spin::Mutex<Drv> = spin::Mutex::new(Drv {
    id: None,
    last_absent: false,
    phase: Phase::Init,
    line_vbus: None,
    last: Cc::Absent,
    last_cc2: false,
});

/// Counter-based busy wait (allowed inside `with_bus`: no yield).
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

pub fn delay_ms(ms: u64) {
    udelay(ms.saturating_mul(1000));
}

fn on_bus<R>(
    f: impl FnOnce(&i2c_rk3588::I2cBus) -> Result<R, Fusb302Error>,
) -> Result<R, Fusb302Error> {
    if !bus_bringup() {
        return Err(Fusb302Error::Bus);
    }
    i2c_rk3588::with_bus(I2C_BUS, |i2c| {
        i2c.init();
        let r = f(i2c);
        if matches!(r, Err(Fusb302Error::Bus | Fusb302Error::Nak)) {
            i2c.recover();
        }
        r
    })
    .map_err(|e| match e {
        i2c_rk3588::I2cError::Busy => Fusb302Error::Busy,
        _ => Fusb302Error::Bus,
    })?
}

fn rd(i2c: &i2c_rk3588::I2cBus, reg: u8) -> Result<u8, Fusb302Error> {
    let mut b = [0u8; 1];
    i2c.read_reg(I2C_ADDR, reg, &mut b)
        .map_err(|_| Fusb302Error::Bus)?;
    Ok(b[0])
}

fn wr(i2c: &i2c_rk3588::I2cBus, reg: u8, v: u8) -> Result<(), Fusb302Error> {
    i2c.write_reg(I2C_ADDR, reg, &[v])
        .map_err(|_| Fusb302Error::Bus)
}

/// Linux `fusb302_set_toggling(DRP)`: toggle off, pulls cleared (VCONN is
/// never enabled here), latched interrupts cleared, toggle on.
fn start_toggling(i2c: &i2c_rk3588::I2cBus) -> Result<(), Fusb302Error> {
    wr(i2c, fl::CONTROL2, fl::TOGGLE_OFF)?;
    wr(i2c, fl::SWITCHES0, fl::switches_for(Cc::Open, false))?;
    let _ = rd(i2c, fl::INTERRUPTA)?;
    wr(i2c, fl::CONTROL2, fl::TOGGLE_DRP)
}

/// Reset, power, mask, start DRP toggling; returns STATUS0.
fn init_seq(i2c: &i2c_rk3588::I2cBus) -> Result<u8, Fusb302Error> {
    wr(i2c, fl::RESET, fl::SW_RESET)?;
    udelay(100); // Linux fusb302_sw_reset: 50 us settle
    wr(i2c, fl::POWER, fl::POWER_ALL)?;
    wr(i2c, fl::MASK, fl::MASK_ALL)?;
    wr(i2c, fl::MASKA, fl::MASK_ALL)?;
    wr(i2c, fl::MASKB, fl::MASK_ALL)?;
    start_toggling(i2c)?;
    rd(i2c, fl::STATUS0)
}

/// Read `DEVICE_ID` (nothing is written before it, so a non-FUSB302 at 0x22
/// is never reset).  Address NAK → `Nak`; other failures → `Bus`.
fn read_id(i2c: &i2c_rk3588::I2cBus) -> Result<u8, Fusb302Error> {
    let mut b = [0u8; 1];
    match i2c.read_reg(I2C_ADDR, fl::DEVICE_ID, &mut b) {
        Ok(()) => Ok(b[0]),
        Err(i2c_rk3588::I2cError::NakAddr) => Err(Fusb302Error::Nak),
        Err(_) => Err(Fusb302Error::Bus),
    }
}

/// Probe with the driver lock held.
fn probe_locked(d: &mut Drv) -> Result<u8, Fusb302Error> {
    if d.id.is_none() {
        let raw = match on_bus(read_id) {
            Ok(v) => fl::IdRead::Id(v),
            Err(Fusb302Error::Nak) => fl::IdRead::Nak,
            Err(Fusb302Error::Busy) => fl::IdRead::Busy,
            Err(_) => fl::IdRead::Bus,
        };
        match (fl::classify_probe(d.id.is_some(), raw), raw) {
            (Cc::Open, fl::IdRead::Id(id)) => {
                d.id = Some(id);
                d.last_absent = false;
                d.phase = Phase::Init;
            }
            (Cc::Absent, fl::IdRead::Id(id)) => {
                d.last_absent = true;
                return Err(Fusb302Error::BadId(id));
            }
            (Cc::Absent, _) => {
                d.last_absent = true;
                return Err(Fusb302Error::Nak);
            }
            // Busy is no sample at all: `last_absent` stays as it was.
            (Cc::Busy, _) => return Err(Fusb302Error::Busy),
            _ => {
                d.last_absent = false;
                return Err(Fusb302Error::Bus);
            }
        }
    }
    let id = d.id.unwrap_or(0);
    match on_bus(init_seq) {
        Ok(s0) => {
            d.phase = Phase::Toggling;
            d.line_vbus = Some(fl::vbusok(s0));
            d.last = Cc::Open;
            Ok(id)
        }
        Err(_) => {
            d.phase = Phase::Init;
            Err(Fusb302Error::Init(id))
        }
    }
}

/// Identify, reset, power, mask and start DRP toggling.  See the module
/// comment for which outcomes are `Absent`.
pub fn probe() -> Result<u8, Fusb302Error> {
    probe_locked(&mut DRV.lock())
}

/// `togdone_src`: Rp on the found CC, MDAC at the Rd threshold, confirm.
fn attach_source(
    i2c: &i2c_rk3588::I2cBus,
    d: &mut Drv,
    cc2: bool,
) -> Result<(Cc, u8), Fusb302Error> {
    d.phase = Phase::Restart;
    wr(i2c, fl::SWITCHES0, fl::switches_for(Cc::SourceFound, cc2))?;
    wr(i2c, fl::MEASURE, fl::MDAC_RD_DEFAULT)?;
    udelay(300); // comparator settle (Linux: usleep 50-100 us)
    let c0 = rd(i2c, fl::STATUS0)?;
    if !fl::confirm_source(c0) {
        start_toggling(i2c)?;
        d.phase = Phase::Toggling;
        return Ok((Cc::Open, c0));
    }
    wr(i2c, fl::CONTROL2, fl::TOGGLE_OFF)?;
    attached(d, Attached::Source, cc2, c0);
    Ok((Cc::SourceFound, c0))
}

/// `togdone_snk`: Rd on both CCs, measure the found CC, confirm Rp.
fn attach_sink(i2c: &i2c_rk3588::I2cBus, d: &mut Drv, cc2: bool) -> Result<(Cc, u8), Fusb302Error> {
    d.phase = Phase::Restart;
    wr(i2c, fl::SWITCHES0, fl::switches_for(Cc::SinkFound, cc2))?;
    udelay(300);
    let c0 = rd(i2c, fl::STATUS0)?;
    if !fl::confirm_sink(c0) {
        start_toggling(i2c)?;
        d.phase = Phase::Toggling;
        return Ok((Cc::Open, c0));
    }
    wr(i2c, fl::CONTROL2, fl::TOGGLE_OFF)?;
    attached(d, Attached::Sink, cc2, c0);
    Ok((Cc::SinkFound, c0))
}

fn attached(d: &mut Drv, kind: Attached, cc2: bool, s0: u8) {
    let mut filter = DetachFilter::new(kind);
    let _ = filter.detached(s0);
    d.phase = Phase::Attached { filter, cc2 };
}

enum Step {
    Done(Cc, u8),
    /// SRC_ON_CCx while sharing: toggling stopped, Rd on both CCs applied;
    /// the caller waits tDRPTry with the bus released.
    TrySnk {
        cc2: bool,
    },
}

/// One poll step on the bus.
fn step(i2c: &i2c_rk3588::I2cBus, d: &mut Drv, sharing: bool) -> Result<Step, Fusb302Error> {
    match d.phase {
        Phase::Init => {
            let s0 = init_seq(i2c)?;
            d.phase = Phase::Toggling;
            Ok(Step::Done(Cc::Open, s0))
        }
        Phase::Restart => {
            start_toggling(i2c)?;
            d.phase = Phase::Toggling;
            let s0 = rd(i2c, fl::STATUS0)?;
            Ok(Step::Done(Cc::Open, s0))
        }
        Phase::Toggling => {
            let s1a = rd(i2c, fl::STATUS1A)?;
            let s0 = rd(i2c, fl::STATUS0)?;
            let found = fl::togss(s1a);
            let cc2 = fl::togss_cc2(s1a);
            d.last_cc2 = cc2;
            match found {
                Cc::SourceFound if sharing => {
                    // Try.SNK entry: stop toggling, Rd on both CCs.  Until
                    // the attach completes a failure restarts toggling.
                    d.phase = Phase::Restart;
                    wr(i2c, fl::CONTROL2, fl::TOGGLE_OFF)?;
                    wr(i2c, fl::SWITCHES0, fl::switches_try_snk(cc2))?;
                    Ok(Step::TrySnk { cc2 })
                }
                Cc::SourceFound => attach_source(i2c, d, cc2).map(|(cc, s)| Step::Done(cc, s)),
                Cc::SinkFound => attach_sink(i2c, d, cc2).map(|(cc, s)| Step::Done(cc, s)),
                Cc::Audio => {
                    // Not a USB data partner: report it and keep toggling.
                    d.phase = Phase::Restart;
                    start_toggling(i2c)?;
                    d.phase = Phase::Toggling;
                    Ok(Step::Done(Cc::Audio, s0))
                }
                _ => Ok(Step::Done(Cc::Open, s0)),
            }
        }
        Phase::Attached { mut filter, cc2 } => {
            let s0 = rd(i2c, fl::STATUS0)?;
            d.last_cc2 = cc2;
            if filter.detached(s0) {
                d.phase = Phase::Restart;
                start_toggling(i2c)?;
                d.phase = Phase::Toggling;
                return Ok(Step::Done(Cc::Open, s0));
            }
            d.phase = Phase::Attached { filter, cc2 };
            Ok(Step::Done(
                match filter.kind() {
                    Attached::Source => Cc::SourceFound,
                    Attached::Sink => Cc::SinkFound,
                },
                s0,
            ))
        }
    }
}

/// Try.SNK body: the waits run with the I2C6 lock released.
fn try_snk(d: &mut Drv, cc2: bool) -> Result<(Cc, u8), Fusb302Error> {
    delay_ms(fl::T_DRP_TRY_MS);
    let s1 = on_bus(|i2c| rd(i2c, fl::STATUS0))?;
    let mut last = s1;
    let mut rp = fl::try_snk_rp(s1);
    if rp {
        delay_ms(fl::T_TRY_CC_DEBOUNCE_MS);
        last = on_bus(|i2c| rd(i2c, fl::STATUS0))?;
        rp = fl::try_snk_rp(last);
    }
    match fl::try_snk_outcome(rp) {
        Cc::SinkFound => {
            // Rd is already on both CCs; toggling is already off.
            attached(d, Attached::Sink, cc2, last);
            Ok((Cc::SinkFound, last))
        }
        _ => on_bus(|i2c| attach_source(i2c, d, cc2)),
    }
}

/// One poll: the CC reading for the role machine.  `sharing` enables
/// Try.SNK on a source toggle-done.  `Absent` only for THIS call's own
/// DEVICE_ID sample (NAK / bad ID) while no valid ID was ever seen; `Busy` when I2C6 is locked; `ReadError` on any other failure
/// (including an unfinished init of a valid FUSB302).  VBUSOK from the same
/// transaction is cached for `line_vbus`.
pub fn read(sharing: bool) -> Cc {
    let mut d = DRV.lock();
    if d.id.is_none() {
        // No valid ID yet: take a fresh DEVICE_ID sample every tick.
        let cc = match probe_locked(&mut d) {
            Ok(_) => Cc::Open,
            Err(Fusb302Error::Nak | Fusb302Error::BadId(_)) => Cc::Absent,
            Err(Fusb302Error::Busy) => Cc::Busy,
            Err(_) => Cc::ReadError,
        };
        if cc != Cc::Open {
            d.line_vbus = None;
        }
        d.last = cc;
        return cc;
    }
    let r = match on_bus(|i2c| step(i2c, &mut d, sharing)) {
        Ok(Step::Done(cc, s0)) => Ok((cc, s0)),
        Ok(Step::TrySnk { cc2 }) => try_snk(&mut d, cc2),
        Err(e) => Err(e),
    };
    let cc = match r {
        Ok((cc, s0)) => {
            d.line_vbus = Some(fl::vbusok(s0));
            cc
        }
        Err(Fusb302Error::Busy) => Cc::Busy,
        Err(_) => {
            d.line_vbus = None;
            Cc::ReadError
        }
    };
    d.last = cc;
    cc
}

/// The VBUS-off safety tick's reading (2026-11-16 final-review Important 2;
/// `usb_role_svc::safety_tick`).  Never waits and never writes the chip:
/// the driver state is taken with `try_lock`, I2C6 with ONE non-waiting
/// `try_with_bus` (no 50 ms spin — the RTC / codec may hold it below us on
/// the stack), and only in the attached-SOURCE phase (the only phase in
/// which we drive VBUS).  One STATUS0 read feeds the same `DetachFilter`
/// the full read uses, so the 2-miss debounce is unchanged.  On a detach
/// the phase becomes `Restart` — the next full `read()` restarts toggling
/// (the chip writes happen there) and reports `Open` to the role machine.
/// `Busy` = no reading this round (lock taken, wrong phase); `ReadError` =
/// the transfer failed (no decision either).
pub fn safety_read() -> Cc {
    let Some(mut d) = DRV.try_lock() else {
        return Cc::Busy;
    };
    let Phase::Attached { mut filter, cc2 } = d.phase else {
        return Cc::Busy;
    };
    if filter.kind() != Attached::Source {
        return Cc::Busy;
    }
    if !bus_bringup() {
        // Same as a bus fault: no decision this round.
        return Cc::ReadError;
    }
    let r = i2c_rk3588::try_with_bus(I2C_BUS, |i2c| {
        i2c.init();
        let r = rd(i2c, fl::STATUS0);
        if r.is_err() {
            i2c.recover();
        }
        r
    });
    match r {
        Err(_) => Cc::Busy,
        // A failed read changes nothing on the chip: hold the phase.
        Ok(Err(_)) => Cc::ReadError,
        Ok(Ok(s0)) => {
            d.line_vbus = Some(fl::vbusok(s0));
            if filter.detached(s0) {
                d.phase = Phase::Restart;
                d.last = Cc::Open;
                Cc::Open
            } else {
                d.phase = Phase::Attached { filter, cc2 };
                Cc::SourceFound
            }
        }
    }
}

/// Fresh `STATUS0.VBUSOK` read, for the `VbusOn` guard (the spec's "never
/// switch on while the line carries VBUS", re-checked in the same tick).
/// Fail-safe: any failure reads as present.  With no FUSB302 identified
/// and the last ID sample "absent" there is no line sense at all, and it
/// reads as not present — the Fallback path (reachable only from two such
/// samples) keeps today's always-on behaviour, the ruling for that case.
pub fn vbus_present() -> bool {
    let d = DRV.lock();
    if d.id.is_none() && d.last_absent {
        return false;
    }
    drop(d);
    on_bus(|i2c| rd(i2c, fl::STATUS0)).map_or(true, fl::vbusok)
}

/// VBUSOK from the last `read()` (None: absent / last read failed).
pub fn line_vbus() -> Option<bool> {
    DRV.lock().line_vbus
}

/// `DEVICE_ID` of the probed controller.
pub fn id() -> Option<u8> {
    DRV.lock().id
}

/// Short label of the last reading for `usb role`.
pub fn cc_label() -> &'static str {
    let d = DRV.lock();
    match (d.last, d.last_cc2) {
        (Cc::Absent, _) => "absent",
        (Cc::ReadError, _) => "read-error",
        (Cc::Busy, _) => "busy",
        (Cc::Open, _) => "open",
        (Cc::SourceFound, false) => "rd-cc1",
        (Cc::SourceFound, true) => "rd-cc2",
        (Cc::SinkFound, false) => "rp-cc1",
        (Cc::SinkFound, true) => "rp-cc2",
        (Cc::Audio, _) => "audio",
    }
}

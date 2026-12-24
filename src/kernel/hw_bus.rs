//! Hardware bus service (2026-11-04, I2C/SPI app + operator access).
//!
//! Owns the live "which header buses are enabled" state, its persistence to
//! `/etc/agentic/hw_bus.conf`, the boot re-apply, the RBAC + audit wrapping
//! of `bus enable|disable`, and the SINGLE transfer gate ([`i2c`] / [`spi`])
//! that both the console verbs and the `MicroPython` FFI go through.  All
//! rules (table, ownership, conflicts, conf format) are the pure, host-tested
//! `hw_bus_policy`; this module adds only state, MMIO bring-up and I/O.
//!
//! Lock order (deadlock audit 2026-11-04):
//!   `STATE` -> FS (persist inside `STATE`, so two enables cannot interleave
//!   their writes).  `STATE` is NEVER held across a controller lock
//!   (`i2c_rk3588::with_bus` / `spi_rk3588::with_spi`) nor across
//!   `AUDIT_LOG.log` (which may itself write the FS): the gate snapshots the
//!   enabled set, drops `STATE`, then takes the bus lock; audit rows are
//!   written after `STATE` is released.  Kernel I2C/SPI callers (RTC, codec,
//!   PMIC, NPU boost) never touch `STATE`, so no inversion is possible.
//!
//! Disable while an app holds a bus object: nothing to tear down — the app
//! holds no lock (spec "Locking"), and every transfer re-checks `may_open`
//! against the current set, so its next call fails with `Disabled`.  A
//! transfer that already passed the check and is waiting on the bus lock
//! completes (cooperative scheduler; the window is one transaction).
//!
//! Frequency: the stored freq is the bus default.  The I2C gate programs
//! CLKDIV (`init_freq`) inside the same `with_bus` section, immediately
//! before the caller's op, on EVERY transfer — controller state is not
//! guaranteed between sections (`recover()` after a timeout disables and
//! re-enables the controller, and nothing else owns a header bus's
//! CLKDIV), and two register writes are cheaper than reasoning about who
//! touched it last.  SPI gets the BAUDR divider for the 200 MHz
//! `clk_200m_src` source that `cru_rk3588::enable_spi` selects.
//!
//! Compliance: SOC 2 CC8.1 / ISO 27001 A.8.32 (enable state is an audited
//! configuration change), SOC 2 CC6.1 (`ModifyConfig` RBAC on enable/disable,
//! kernel-owned buses refused by every path), IEC 62304 §5.5.2.

use alloc::string::String;
use alloc::vec::Vec;
use spin::Mutex;

use crate::kernel::audit::{AuditAction, AuditEntry, AuditResult, AUDIT_LOG, CHAIN_HASH_BYTES};
use crate::kernel::crypto;
use crate::kernel::fs;
use crate::kernel::hw_bus_policy::{self as policy, BusDesc, BusKind, Denial, Owner};

/// Persisted enabled set.  Kernel-written ONLY (this module's `persist`):
/// the operator FS ACL keeps `/etc` read-only, so the file cannot be edited
/// around the audited `bus enable|disable` verbs.
const CONF_PATH: &str = "/etc/agentic/hw_bus.conf";

/// Read cap for the conf file — a handful of `<bus> freq=<hz>` lines; a
/// runaway file fails the load (and enables nothing) instead of eating heap.
const CONF_MAX_BYTES: usize = 4 * 1024;

/// SPI0 / SPI4 functional clock after `cru_rk3588::enable_spi` (`CLKSEL_CON59`
/// mux = 0 -> `clk_200m_src`, clk-rk3588.c:455,1176-1189).
pub const SPI_SRC_HZ: u32 = 200_000_000;

/// Kernel-internal actor for boot re-apply rows (same as `fs_acl`).
const KERNEL_UID: u32 = u32::MAX;

/// Live enabled header buses: (table name, default freq Hz).  Names are the
/// table's `&'static str`, never caller strings.
static STATE: Mutex<Vec<(&'static str, u32)>> = Mutex::new(Vec::new());

/// One row of `bus list`.
#[derive(Clone, Copy, Debug)]
pub struct BusStatus {
    pub name: &'static str,
    pub kind: BusKind,
    pub owner: Owner,
    pub enabled: bool,
    /// Default freq when enabled; 0 when off.
    pub freq: u32,
    pub conflicts: &'static [&'static str],
}

/// Why `enable` / `disable` refused or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Denial2 {
    Policy(Denial),
    NotAuthorized,
    Hw(&'static str),
    Persist(&'static str),
}

impl Denial2 {
    pub fn reason(self) -> &'static str {
        match self {
            Denial2::Policy(d) => policy::denial_reason(d),
            Denial2::NotAuthorized => "permission denied (ModifyConfig required)",
            Denial2::Hw(r) | Denial2::Persist(r) => r,
        }
    }
}

#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
))]
use crate::drivers::i2c_rk3588::{I2cBus, I2cError};
#[cfg(target_os = "none")]
use crate::drivers::spi_rk3588::{SpiError, SpiMaster};

/// Transfer-gate failure: refused by policy, or the driver's own error.
#[cfg(target_os = "none")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HwErr {
    Policy(Denial),
    #[cfg(any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    ))]
    I2c(I2cError),
    Spi(SpiError),
}

fn audit(user_id: u32, resource: &'static str, result: AuditResult, bytes: &[u8]) {
    AUDIT_LOG.log(AuditEntry {
        timestamp: 0,
        user_id,
        action: AuditAction::ConfigChange,
        resource,
        result,
        data_hash: crypto::crc32(bytes),
        prev_entry_hash: [0u8; CHAIN_HASH_BYTES],
    });
}

fn authorized(user_id: u32, origin: policy::Origin) -> bool {
    // Local console is trusted by explicit origin, not by principal 0; every
    // remote session must hold ModifyConfig (controller ruling 2026-11-04).
    if !policy::needs_rbac(origin, user_id) {
        return true;
    }
    crate::kernel::rbac::with_user_registry(|reg| {
        reg.has_permission(user_id, crate::kernel::rbac::Permission::ModifyConfig)
    })
}

fn names(state: &[(&'static str, u32)]) -> Vec<&'static str> {
    state.iter().map(|(n, _)| *n).collect()
}

/// Header (operator) buses and whether each is enabled, without waiting
/// (world model fact `bus(*).enabled`); `None` while the state is locked.
pub fn try_enabled() -> Option<Vec<(&'static str, bool)>> {
    let state = STATE.try_lock()?;
    Some(
        policy::table()
            .iter()
            .filter(|b| b.owner == policy::Owner::Header)
            .map(|b| (b.name, state.iter().any(|(n, _)| *n == b.name)))
            .collect(),
    )
}

/// Every bus on this board (kernel rows included, flagged by `owner`).
/// Empty on boards without a bus table.
pub fn list() -> Vec<BusStatus> {
    let state = STATE.lock().clone();
    policy::table()
        .iter()
        .map(|b| {
            let freq = state.iter().find(|(n, _)| *n == b.name).map(|(_, f)| *f);
            BusStatus {
                name: b.name,
                kind: b.kind,
                owner: b.owner,
                enabled: freq.is_some(),
                freq: freq.unwrap_or(0),
                conflicts: b.conflicts,
            }
        })
        .collect()
}

/// Serialize + write the enabled set.  Caller holds `STATE`.  On failure
/// the live state is LEFT in place (this boot's posture is what the
/// operator asked for — same rule as `fs_acl::persist`) and the caller
/// reports `Persist` so the operator knows it will not survive a reboot.
fn persist(state: &[(&'static str, u32)]) -> Result<(), &'static str> {
    let body = policy::conf_serialize(state);
    fs::upsert_file_path(CONF_PATH, body.as_bytes())
        .map(|_| ())
        .map_err(|_| "hw_bus.conf persist failed")
}

// ── MMIO bring-up (Orange Pi 5B only: the only populated table) ─────────────

#[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
mod hw {
    use crate::drivers::{cru_rk3588, iomux_rk3588};
    use crate::kernel::hw_bus_policy::{BusDesc, BusKind};

    /// Refuse the whole group before writing anything if any pin is one the
    /// iomux encoder cannot express (`[(0,0);2]` = `PMU1_IOC` / out of range):
    /// a half-muxed bus would be worse than none.
    fn check_pins(b: &BusDesc) -> Result<(), &'static str> {
        for p in b.pins {
            if iomux_rk3588::iomux_writes(p.bank, p.pin, p.func)[0].0 == 0 {
                return Err("pinmux refused for a bus pin");
            }
        }
        Ok(())
    }

    /// Clocks + resets first (controller ready), then the pins, so the pads
    /// never connect to a gated controller.
    pub fn bring_up(b: &BusDesc, freq: u32) -> Result<(), &'static str> {
        check_pins(b)?;
        match b.kind {
            // Clock, then the controller (its register read-backs prove the
            // clock is on), then the pins.
            BusKind::Uart => {
                let div = crate::kernel::hw_bus_policy::uart_divisor(freq)
                    .ok_or("baud must be 9600, 19200, 38400, 57600 or 115200")?;
                let port = crate::drivers::uart_dw::Port::for_controller(b.controller)
                    .ok_or("no driver for this uart controller")?;
                cru_rk3588::enable_uart(b.controller)?;
                port.init(div)?;
            }
            BusKind::I2c => {
                // `enable_i2c` silently no-ops for buses it has no bits for;
                // check first so that is an error, not a dead bus.
                if iomux_rk3588::i2c_clock_bits(b.controller).is_none() {
                    return Err("no clock bits for this i2c controller");
                }
                cru_rk3588::enable_i2c(b.controller);
            }
            BusKind::Spi => cru_rk3588::enable_spi(b.controller)?,
        }
        for p in b.pins {
            iomux_rk3588::set_iomux(p.bank, p.pin, p.func);
        }
        // No CLKDIV here: this runs under `STATE`, which is never held
        // across a controller lock (module doc).  The gate programs CLKDIV
        // on every transfer anyway, so the freq needs no hardware step now.
        Ok(())
    }

    /// Return the group to GPIO (func 0 = GPIO; the GPIO block's reset
    /// direction is input).  Clocks stay on: gating them buys nothing on a
    /// bench board and a later enable re-runs the full bring-up anyway.
    pub fn tear_down(b: &BusDesc) -> Result<(), &'static str> {
        check_pins(b)?;
        for p in b.pins {
            iomux_rk3588::set_iomux(p.bank, p.pin, 0);
        }
        Ok(())
    }
}

#[cfg(not(all(target_os = "none", feature = "board-orangepi-5b")))]
mod hw {
    use crate::kernel::hw_bus_policy::BusDesc;
    // Unreachable in practice: the policy table is empty off the 5B, so
    // `may_enable` refuses with NoSuchBus first.
    pub fn bring_up(_b: &BusDesc, _freq: u32) -> Result<(), &'static str> {
        Err("bus hardware not built into this image")
    }
    pub fn tear_down(_b: &BusDesc) -> Result<(), &'static str> {
        Err("bus hardware not built into this image")
    }
}

/// Policy -> bring-up -> (persist) -> audit.  No RBAC: callers decide.
fn enable_inner(
    name: &str,
    freq: u32,
    user_id: u32,
    resource: &'static str,
    do_persist: bool,
) -> Result<(), Denial2> {
    let r = (|| {
        let mut state = STATE.lock();
        let t = policy::table();
        let b: &'static BusDesc =
            policy::may_enable(t, name, &names(&state)).map_err(Denial2::Policy)?;
        if freq == 0 {
            // conf_parse rejects freq=0; persisting it would make the next
            // boot re-apply nothing at all.
            return Err(Denial2::Hw("freq must be > 0"));
        }
        hw::bring_up(b, freq).map_err(Denial2::Hw)?;
        match state.iter_mut().find(|(n, _)| *n == b.name) {
            Some(e) => e.1 = freq,
            None => state.push((b.name, freq)),
        }
        if do_persist {
            persist(&state).map_err(Denial2::Persist)?;
        }
        Ok(())
    })();
    let result = if r.is_ok() {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    audit(user_id, resource, result, name.as_bytes());
    r
}

/// Operator `bus enable <name> [freq=]`.  Order: RBAC `ModifyConfig` ->
/// policy (kernel-owned / conflict) -> clocks + pinmux -> persist -> audit.
/// Re-enabling an enabled bus updates its freq.  A `Persist` error leaves
/// the bus live for this boot.
pub fn enable(name: &str, freq: u32, user_id: u32, origin: policy::Origin) -> Result<(), Denial2> {
    if !authorized(user_id, origin) {
        audit(user_id, "hw_bus", AuditResult::Denied, name.as_bytes());
        return Err(Denial2::NotAuthorized);
    }
    enable_inner(name, freq, user_id, "hw_bus", true)
}

/// Operator `bus disable <name>`: pins back to GPIO input, drop from the
/// enabled set, persist, audit.  Already-off -> `Policy(Disabled)`.
pub fn disable(name: &str, user_id: u32, origin: policy::Origin) -> Result<(), Denial2> {
    if !authorized(user_id, origin) {
        audit(user_id, "hw_bus", AuditResult::Denied, name.as_bytes());
        return Err(Denial2::NotAuthorized);
    }
    let r = (|| {
        let mut state = STATE.lock();
        let b = policy::find_in(policy::table(), name).ok_or(Denial2::Policy(Denial::NoSuchBus))?;
        if b.owner == Owner::Kernel {
            return Err(Denial2::Policy(Denial::KernelOwned));
        }
        let idx = state
            .iter()
            .position(|(n, _)| *n == b.name)
            .ok_or(Denial2::Policy(Denial::Disabled))?;
        // Drop from the set BEFORE touching pins: a gate call can never see
        // the bus as enabled while its pads are GPIO.
        state.remove(idx);
        hw::tear_down(b).map_err(Denial2::Hw)?;
        persist(&state).map_err(Denial2::Persist)
    })();
    let result = if r.is_ok() {
        AuditResult::Success
    } else {
        AuditResult::Failure
    };
    audit(user_id, "hw_bus", result, name.as_bytes());
    r
}

/// Boot: re-apply the persisted enabled set (operator decision: an
/// installed sensor keeps working across reboots).  Kernel-internal, no
/// RBAC.  A corrupt file enables NOTHING (one Failure row + status note);
/// otherwise each entry gets its own `hw_bus/boot` Success/Failure row and
/// a failed entry stays off.  The file is not rewritten on failure — it is
/// the operator's recorded intent.  Never aborts boot.
pub fn boot_reapply() {
    let mut buf = alloc::vec![0u8; CONF_MAX_BYTES];
    let n = match fs::read_file_path(CONF_PATH, &mut buf) {
        Ok(n) => n,
        // Fresh install / nothing ever enabled: the normal case, silent.
        Err(fs::FsError::NotFound) => return,
        Err(e) => {
            audit(
                KERNEL_UID,
                "hw_bus/boot",
                AuditResult::Failure,
                CONF_PATH.as_bytes(),
            );
            crate::kernel::console_log::status_note(&alloc::format!(
                "nexusai: hw_bus boot re-apply skipped: read failed ({})",
                fs::fs_error_name(e)
            ));
            return;
        }
    };
    let bytes = &buf[..n];
    let parsed = core::str::from_utf8(bytes)
        .map_err(|_| "not utf-8")
        .and_then(|text| policy::conf_parse(policy::table(), text));
    let entries: Vec<(String, u32)> = match parsed {
        Ok(v) => v,
        Err(why) => {
            audit(KERNEL_UID, "hw_bus/boot", AuditResult::Failure, bytes);
            crate::kernel::console_log::status_note(&alloc::format!(
                "nexusai: hw_bus.conf rejected ({why}); no header bus enabled"
            ));
            return;
        }
    };
    let mut ok = 0u32;
    for (name, freq) in &entries {
        match enable_inner(name, *freq, KERNEL_UID, "hw_bus/boot", false) {
            Ok(()) => ok += 1,
            Err(e) => crate::kernel::console_log::status_note(&alloc::format!(
                "nexusai: hw_bus boot re-apply {name} failed: {}; bus left off",
                e.reason()
            )),
        }
    }
    if !entries.is_empty() {
        crate::kernel::console_log::status_note(&alloc::format!(
            "nexusai: hw_bus re-applied {ok}/{} header bus(es)",
            entries.len()
        ));
    }
}

/// Snapshot (bus, default freq) for a gate call and DROP `STATE` before any
/// controller lock is taken (see the lock order in the module doc).
fn open_snapshot(name: &str, kind: BusKind) -> Result<(&'static BusDesc, u32), Denial> {
    let state = STATE.lock();
    let b = policy::may_open(policy::table(), name, &names(&state))?;
    if b.kind != kind {
        return Err(Denial::NoSuchBus);
    }
    let freq = state
        .iter()
        .find(|(n, _)| *n == b.name)
        .map_or(0, |(_, f)| *f);
    Ok((b, freq))
}

/// THE I2C gate (console verbs + FFI).  Re-checks `may_open` against the
/// current enabled set, then runs `f` under the controller lock with CLKDIV
/// freshly programmed to the bus freq.  `f` must not yield (spinlock).
#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
))]
pub fn i2c<R>(name: &str, f: impl FnOnce(&I2cBus) -> Result<R, I2cError>) -> Result<R, HwErr> {
    let (b, freq) = open_snapshot(name, BusKind::I2c).map_err(HwErr::Policy)?;
    crate::drivers::i2c_rk3588::with_bus(b.controller, |bus| {
        bus.init_freq(freq);
        f(bus)
    })
    .map_err(HwErr::I2c)?
    .map_err(HwErr::I2c)
}

/// THE header-UART gate (2026-11-30, sensor sources).  Re-checks `may_open`
/// against the current enabled set on every call, so a `bus disable` takes
/// the port away from its user at once.  `f` gets the port as brought up by
/// `bus enable` (baud fixed there); it must not yield.
///
/// Called from the service pump, so `STATE` is only TRIED: a pump nested in
/// a command that holds it gets `None` and comes back on the next tick
/// instead of deadlocking core 0.
#[cfg(all(target_os = "none", feature = "board-orangepi-5b"))]
pub fn uart<R>(
    name: &str,
    f: impl FnOnce(crate::drivers::uart_dw::Port) -> R,
) -> Option<Result<R, Denial>> {
    let b = {
        let state = STATE.try_lock()?;
        match policy::may_open(policy::table(), name, &names(&state)) {
            Ok(b) if b.kind == BusKind::Uart => b,
            Ok(_) => return Some(Err(Denial::NoSuchBus)),
            Err(e) => return Some(Err(e)),
        }
    };
    let Some(port) = crate::drivers::uart_dw::Port::for_controller(b.controller) else {
        return Some(Err(Denial::NoSuchBus));
    };
    Some(Ok(f(port)))
}

/// THE SPI gate.  `cs` must be < the bus's native CS line count; `f` gets
/// the master and the BAUDR for the bus freq.  `f` must not yield.
#[cfg(target_os = "none")]
pub fn spi<R>(
    name: &str,
    cs: u8,
    f: impl FnOnce(&SpiMaster, u16) -> Result<R, SpiError>,
) -> Result<R, HwErr> {
    use crate::kernel::memory::{RK3588S_SPI0_BASE, RK3588_SPI4_BASE};
    let (b, freq) = open_snapshot(name, BusKind::Spi).map_err(HwErr::Policy)?;
    if cs >= b.cs_lines {
        return Err(HwErr::Policy(Denial::BadCs));
    }
    let base = match b.controller {
        0 => RK3588S_SPI0_BASE,
        4 => RK3588_SPI4_BASE,
        // Only SPI0/SPI4 have verified clock bits (`enable_spi`).
        _ => return Err(HwErr::Policy(Denial::NoSuchBus)),
    };
    let baudr = crate::drivers::spi_rk3588::baud_divider(SPI_SRC_HZ, freq);
    crate::drivers::spi_rk3588::with_spi(base, |m| f(m, baudr))
        .map_err(HwErr::Spi)?
        .map_err(HwErr::Spi)
}

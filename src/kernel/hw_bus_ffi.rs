//! C ABI for the `MicroPython` `_machine` natives (2026-11-04, I2C/SPI app
//! access spec "App API" / "Permissions and audit" / "Agent access").  The
//! Python `machine` module (`micropython_port/machine.py`) is built on these.
//!
//! Every entry returns `i32`: `>= 0` success, `-errno` failure (stock
//! values, `hw_bus_policy::errno`); the C side raises `OSError(-rc)`.
//!
//! Gate order on EVERY call (open and transfers alike):
//!   1. sandbox capability `HwBus` (`check_or_audit`, deny -> `CapabilityDeny`
//!      row, `-EPERM`);
//!   2. agent-origin scripts only: the autonomy tier (`agent_ffi_allowed`:
//!      open/read = Staged, any I2C data write or SPI transfer = Full; Off or
//!      no agent control plane = nothing), deny -> `CapabilityDeny` row on
//!      `ffi_hw_bus/tier`, `-EPERM`;
//!   3. the handle (table index) is re-validated against the board table and
//!      the bus kind;
//!   4. `hw_bus::i2c` / `hw_bus::spi` — THE transfer gate shared with the
//!      console verbs, which re-checks enabled / kernel-owned every call, so
//!      a `bus disable` takes effect on the app's next transfer.
//!
//! Open writes ONE `HW_BUS_ACCESS` row (not per transaction: a polling app
//! would flood the chain).  Opening touches no hardware — it is a policy
//! check plus marking the handle opened.
//!
//! Settings travel with EVERY call (fix round 1, 2026-11-04): `machine.py`
//! passes its own freq / baud / mode / cs on each transfer and the kernel
//! re-validates them with the same bounds as open.  Nothing per object is
//! stored per bus, so two objects on one bus (`I2C(1, freq=100_000)` and
//! `I2C(1, freq=400_000)`, or SPI `cs=0` / `cs=1`) never run with each
//! other's clock, mode or chip-select — a wrong-CS transfer would be a
//! write to the wrong device (ISO 14971).
//!
//! [`OPENED`] keeps only "this handle was opened (and audited) in the
//! current script session": a transfer on a handle nobody opened is EINVAL,
//! so a script cannot skip the audited open by guessing an index.  Cleared
//! by [`close_all`] at the end of each top-level exec unless a background
//! GUI app is still running (its handlers keep using the objects the
//! launching script opened), and when that app stops.
//!
//! Compliance: SOC 2 CC6.1 (least privilege, kernel buses refused at every
//! layer), CC7.2 (open audited), ISO 14971 (external device misbehaves /
//! app writes the wrong device: operator enable + tier split), IEC 62304
//! §5.5.2.

use core::sync::atomic::{AtomicU32, Ordering};

use crate::kernel::hw_bus_policy::{self as policy, errno, BusDesc, BusKind, Op, Tier};
use crate::kernel::sandbox::{check_or_audit, Capability};

/// Largest single transfer an app may request.  Bounds the kernel-side
/// scratch allocation (`spi_xfer` with no tx / rx buffer) and the time one
/// call holds the controller spinlock; `machine.py` raises `ValueError`
/// above it before calling down.
pub const MAX_XFER: usize = 4096;

/// Bit `h` set = handle `h` opened this session.  32 >= every board table
/// (Orange Pi 5B has 9 rows); larger indices are refused at open.
static OPENED: AtomicU32 = AtomicU32::new(0);

/// Forget every opened handle (see module doc).  Called from the python.rs
/// exec epilogue and when a background GUI app stops.
pub fn close_all() {
    OPENED.store(0, Ordering::Release);
}

fn mark_opened(h: usize) {
    if let Some(bit) = u32::try_from(h).ok().and_then(|h| 1u32.checked_shl(h)) {
        OPENED.fetch_or(bit, Ordering::AcqRel);
    }
}

fn is_opened(h: usize) -> bool {
    u32::try_from(h)
        .ok()
        .and_then(|h| 1u32.checked_shl(h))
        .is_some_and(|bit| OPENED.load(Ordering::Acquire) & bit != 0)
}

/// # Safety
/// `ptr` is null or valid for `len` bytes.
unsafe fn bytes<'a>(ptr: *const u8, len: u32) -> &'a [u8] {
    if ptr.is_null() || len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(ptr, len as usize) }
    }
}

/// # Safety
/// `ptr` is null or valid for writes of `len` bytes, not aliased.
unsafe fn bytes_mut<'a>(ptr: *mut u8, len: u32) -> &'a mut [u8] {
    if ptr.is_null() || len == 0 {
        &mut []
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts_mut(ptr, len as usize) }
    }
}

/// Current agent autonomy as a bus tier.  Advisory/Staged/Full map 1:1;
/// Off -> `None` (no bus access).  Without the agent control plane in the
/// image this is ALSO `None` — deliberately unlike `ffi_llm_autonomy_allows`
/// (python.rs), which treats a missing control plane as Full: that gate
/// protects an LLM call, this one protects external hardware, and an
/// agent-origin script with no tier configured has no operator delegation
/// to act on (fail closed, ISO 14971).  Operator scripts never reach here.
fn agent_tier() -> Option<Tier> {
    use crate::kernel::agent_control::{self, AutonomyMode};
    if !agent_control::feature_available() {
        return None;
    }
    match agent_control::status().autonomy_mode {
        AutonomyMode::Off => None,
        AutonomyMode::Advisory => Some(Tier::Advisory),
        AutonomyMode::Staged => Some(Tier::Staged),
        AutonomyMode::Full => Some(Tier::Full),
    }
}

/// Gates 1 + 2 (module doc).  `Err(-EPERM)` on deny, audited.
fn authorize(op: Op) -> Result<(), i32> {
    if !check_or_audit(Capability::HwBus, "ffi_hw_bus") {
        return Err(-errno::EPERM);
    }
    if crate::kernel::python::script_origin_is_agent()
        && !policy::agent_ffi_allowed(op, agent_tier())
    {
        crate::kernel::audit::audit_log(
            crate::kernel::python::sandbox_active_user_id(),
            crate::kernel::audit::AuditAction::CapabilityDeny,
            "ffi_hw_bus/tier",
            crate::kernel::audit::AuditResult::Denied,
            op as u32,
        );
        return Err(-errno::EPERM);
    }
    Ok(())
}

/// Policy-only open check against the live enabled set (no hardware).
/// Returns the handle.
fn open_check(name: &str, kind: BusKind) -> Result<usize, i32> {
    let t = policy::table();
    let live = crate::kernel::hw_bus::list();
    let enabled: alloc::vec::Vec<&str> =
        live.iter().filter(|b| b.enabled).map(|b| b.name).collect();
    let b = policy::may_open(t, name, &enabled).map_err(|d| -policy::denial_errno(d))?;
    if b.kind != kind {
        return Err(-errno::ENODEV);
    }
    policy::handle_of(t, b.name)
        .filter(|&h| h < 32)
        .ok_or(-errno::ENODEV)
}

fn audit_open(name: &'static str) {
    crate::kernel::audit::audit_log(
        crate::kernel::python::sandbox_active_user_id(),
        crate::kernel::audit::AuditAction::HwBusAccess,
        "hw_bus/open",
        crate::kernel::audit::AuditResult::Success,
        crate::kernel::crypto::crc32(name.as_bytes()),
    );
}

/// Gate 3: handle -> bus row.  Bounds / kind / not opened this session ->
/// EINVAL.  The enabled / kernel-owned check is the transfer gate's.
fn handle(h: i32, kind: BusKind) -> Result<&'static BusDesc, i32> {
    let b = policy::handle_desc(policy::table(), h, kind).ok_or(-errno::EINVAL)?;
    // handle_desc proved 0 <= h < table len.
    if !is_opened(usize::try_from(h).unwrap_or(usize::MAX)) {
        return Err(-errno::EINVAL);
    }
    Ok(b)
}

// ── Driver calls (only where the gate exists) ───────────────────────────────

#[cfg(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
))]
mod i2c_io {
    use super::errno;
    use crate::drivers::i2c_rk3588::I2cError;
    use crate::kernel::hw_bus::{self, HwErr};

    fn map(e: HwErr) -> i32 {
        -match e {
            HwErr::Policy(d) => crate::kernel::hw_bus_policy::denial_errno(d),
            // Stock machine_i2c: no ACK on the address = ENODEV, a refused
            // data byte = EIO.
            HwErr::I2c(I2cError::NakAddr | I2cError::InvalidBus) => errno::ENODEV,
            HwErr::I2c(I2cError::NakData) => errno::EIO,
            HwErr::I2c(I2cError::Timeout) => errno::ETIMEDOUT,
            HwErr::I2c(I2cError::Busy) => errno::EBUSY,
            HwErr::I2c(I2cError::BadArg) => errno::EINVAL,
            HwErr::Spi(_) => errno::EIO,
        }
    }

    /// Probe 0x08..=0x77 (the console `i2c scan` range); returns hits.
    pub fn scan(name: &str, freq: u32, out: &mut [u8]) -> Result<usize, i32> {
        hw_bus::i2c(name, |b| {
            // The gate programmed the bus default; the app's freq wins
            // for its own transfers (controller ruling 2026-11-04).
            b.init_freq(freq);
            let mut n = 0usize;
            for a in 0x08u8..=0x77 {
                match b.write(a, &[]) {
                    Ok(()) => {
                        if let Some(slot) = out.get_mut(n) {
                            *slot = a;
                            n += 1;
                        }
                    }
                    Err(I2cError::NakAddr | I2cError::NakData) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(n)
        })
        .map_err(map)
    }

    pub fn xfer(name: &str, freq: u32, addr: u8, wr: &[u8], rd: &mut [u8]) -> Result<(), i32> {
        hw_bus::i2c(name, |b| {
            b.init_freq(freq);
            match (wr.is_empty(), rd.is_empty()) {
                // Empty write = address probe (stock `writeto(addr, b'')`).
                (_, true) => b.write(addr, wr),
                (true, false) => b.read(addr, rd),
                (false, false) => b.write_read(addr, wr, rd),
            }
        })
        .map_err(map)
    }
}

#[cfg(not(all(
    target_os = "none",
    any(
        feature = "display-native-rk3588",
        feature = "display-native-rk3588s",
        feature = "board-orangepi-ai-station",
        feature = "rtc-hym8563"
    )
)))]
mod i2c_io {
    use super::errno;
    pub fn scan(_name: &str, _freq: u32, _out: &mut [u8]) -> Result<usize, i32> {
        Err(-errno::ENODEV)
    }
    pub fn xfer(_name: &str, _freq: u32, _addr: u8, _wr: &[u8], _rd: &mut [u8]) -> Result<(), i32> {
        Err(-errno::ENODEV)
    }
}

#[cfg(target_os = "none")]
mod spi_io {
    use super::errno;
    use crate::drivers::spi_rk3588::{baud_divider, SpiConfig, SpiError};
    use crate::kernel::hw_bus::{self, HwErr, SPI_SRC_HZ};

    // The wildcard arm covers `HwErr::I2c`, which only exists on
    // I2C-capable builds, so it cannot be spelled out here.
    #[allow(clippy::match_wildcard_for_single_variants)]
    pub fn xfer(
        name: &str,
        baud: u32,
        mode: u8,
        cs: u8,
        tx: &[u8],
        rx: &mut [u8],
    ) -> Result<(), i32> {
        // App baud, not the bus default the gate computed.
        let baudr = baud_divider(SPI_SRC_HZ, baud);
        let cfg = SpiConfig {
            mode,
            rsd: 0,
            sclk_hz: baud,
        };
        hw_bus::spi(name, cs, |m, _default_baudr| {
            m.transfer_checked(cs, baudr, cfg, tx, rx)
        })
        .map_err(|e| -match e {
            HwErr::Policy(d) => crate::kernel::hw_bus_policy::denial_errno(d),
            HwErr::Spi(SpiError::Timeout) => errno::ETIMEDOUT,
            HwErr::Spi(SpiError::Busy) => errno::EBUSY,
            HwErr::Spi(SpiError::BadArg) => errno::EINVAL,
            // `HwErr::I2c` exists only on I2C-capable builds.
            #[allow(unreachable_patterns)]
            _ => errno::EIO,
        })
    }
}

#[cfg(not(target_os = "none"))]
mod spi_io {
    use super::errno;
    pub fn xfer(_n: &str, _b: u32, _m: u8, _c: u8, _tx: &[u8], _rx: &mut [u8]) -> Result<(), i32> {
        Err(-errno::ENODEV)
    }
}

/// Do `[a, a+alen)` and `[b, b+blen)` overlap?  A script may pass the same
/// buffer as both tx and rx (stock `write_readinto(buf, buf)` is legal); the
/// write side is then copied first so no `&[u8]` aliases the `&mut [u8]`.
fn overlaps(a: *const u8, alen: usize, b: *const u8, blen: usize) -> bool {
    if a.is_null() || b.is_null() || alen == 0 || blen == 0 {
        return false;
    }
    let (a, b) = (a as usize, b as usize);
    a < b.saturating_add(blen) && b < a.saturating_add(alen)
}

/// Handle / count -> non-negative return value (both are < 256 in practice).
fn to_rc(n: usize) -> i32 {
    i32::try_from(n).unwrap_or(i32::MAX)
}

fn rc(r: Result<i32, i32>) -> i32 {
    r.unwrap_or_else(|e| e)
}

// ── C ABI ───────────────────────────────────────────────────────────────────

/// Open I2C bus `name` at `freq` Hz.  Returns the handle (table index).
///
/// # Safety
/// `name_ptr` valid for `name_len` bytes (or null with 0).
#[no_mangle]
pub unsafe extern "C" fn nexusai_hw_i2c_open(name_ptr: *const u8, name_len: u32, freq: u32) -> i32 {
    rc((|| {
        authorize(Op::Open)?;
        // SAFETY: caller contract.
        let name = core::str::from_utf8(unsafe { bytes(name_ptr, name_len) })
            .map_err(|_| -errno::EINVAL)?;
        if !policy::valid_i2c_freq(freq) {
            return Err(-errno::EINVAL);
        }
        let h = open_check(name, BusKind::I2c)?;
        mark_opened(h);
        audit_open(policy::table()[h].name);
        Ok(to_rc(h))
    })())
}

/// Scan for acknowledging 7-bit addresses at the caller's `freq`; writes up
/// to `out_cap`, returns count.
///
/// # Safety
/// `out_ptr` valid for writes of `out_cap` bytes.
#[no_mangle]
pub unsafe extern "C" fn nexusai_hw_i2c_scan(
    h: i32,
    freq: u32,
    out_ptr: *mut u8,
    out_cap: u32,
) -> i32 {
    rc((|| {
        authorize(Op::Read)?;
        let b = handle(h, BusKind::I2c)?;
        if !policy::valid_i2c_freq(freq) {
            return Err(-errno::EINVAL);
        }
        // SAFETY: caller contract.
        let out = unsafe { bytes_mut(out_ptr, out_cap) };
        i2c_io::scan(b.name, freq, out).map(to_rc)
    })())
}

/// One I2C transaction at the caller's `freq`: write only, read only, or
/// (wr 1..=3 bytes) a repeated-start write + read.  Both empty = address
/// probe.  0 = done.  Tier class: `hw_bus_policy::i2c_xfer_op`.
///
/// # Safety
/// `wr_ptr` valid for `wr_len` bytes, `rd_ptr` for writes of `rd_len`
/// bytes (either may be null with length 0).  Overlap is allowed (wr is
/// copied first).
#[no_mangle]
pub unsafe extern "C" fn nexusai_hw_i2c_xfer(
    h: i32,
    freq: u32,
    addr: u32,
    wr_ptr: *const u8,
    wr_len: u32,
    rd_ptr: *mut u8,
    rd_len: u32,
) -> i32 {
    rc((|| {
        authorize(policy::i2c_xfer_op(wr_len as usize, rd_len as usize))?;
        let b = handle(h, BusKind::I2c)?;
        if !policy::valid_i2c_freq(freq) {
            return Err(-errno::EINVAL);
        }
        let addr = u8::try_from(addr)
            .ok()
            .filter(|a| *a <= 0x7F)
            .ok_or(-errno::EINVAL)?;
        if wr_len as usize > MAX_XFER || rd_len as usize > MAX_XFER {
            return Err(-errno::EINVAL);
        }
        let wr_copy;
        let wr: &[u8] = if overlaps(wr_ptr, wr_len as usize, rd_ptr, rd_len as usize) {
            // SAFETY: caller contract; copied before any &mut exists.
            wr_copy = unsafe { bytes(wr_ptr, wr_len) }.to_vec();
            &wr_copy
        } else {
            // SAFETY: caller contract, disjoint from rd.
            unsafe { bytes(wr_ptr, wr_len) }
        };
        // SAFETY: caller contract.
        let rd = unsafe { bytes_mut(rd_ptr, rd_len) };
        i2c_io::xfer(b.name, freq, addr, wr, rd).map(|()| 0)
    })())
}

/// Open SPI bus `name`, validating `baud` Hz, `mode` 0..=3 and native
/// chip-select `cs` (the same check runs again on every transfer).
///
/// # Safety
/// `name_ptr` valid for `name_len` bytes (or null with 0).
#[no_mangle]
pub unsafe extern "C" fn nexusai_hw_spi_open(
    name_ptr: *const u8,
    name_len: u32,
    baud: u32,
    mode: u32,
    cs: u32,
) -> i32 {
    rc((|| {
        authorize(Op::Open)?;
        // SAFETY: caller contract.
        let name = core::str::from_utf8(unsafe { bytes(name_ptr, name_len) })
            .map_err(|_| -errno::EINVAL)?;
        let h = open_check(name, BusKind::Spi)?;
        let desc = &policy::table()[h];
        if !policy::valid_spi_args(desc, baud, mode, cs) {
            return Err(-errno::EINVAL);
        }
        mark_opened(h);
        audit_open(desc.name);
        Ok(to_rc(h))
    })())
}

/// Full-duplex SPI transfer of `len` bytes with the caller's `baud`,
/// `mode` and `cs`.  `tx_ptr` null -> send `fill` (low byte) every frame;
/// `rx_ptr` null -> discard what was read.  Every SPI transfer counts as a
/// write for the agent tier.  0 = done.
///
/// # Safety
/// `tx_ptr` (if non-null) valid for `len` bytes, `rx_ptr` (if non-null) for
/// writes of `len` bytes.  They may be the same buffer (tx is copied first).
#[no_mangle]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn nexusai_hw_spi_xfer(
    h: i32,
    baud: u32,
    mode: u32,
    cs: u32,
    tx_ptr: *const u8,
    rx_ptr: *mut u8,
    len: u32,
    fill: u32,
) -> i32 {
    rc((|| {
        authorize(Op::Write)?;
        let b = handle(h, BusKind::Spi)?;
        if !policy::valid_spi_args(b, baud, mode, cs) {
            return Err(-errno::EINVAL);
        }
        // valid_spi_args proved mode <= 3 and cs < cs_lines (<= 255).
        let (mode, cs) = (
            u8::try_from(mode).map_err(|_| -errno::EINVAL)?,
            u8::try_from(cs).map_err(|_| -errno::EINVAL)?,
        );
        let n = len as usize;
        if n == 0 {
            return Ok(0);
        }
        if n > MAX_XFER {
            return Err(-errno::EINVAL);
        }
        let tx_owned;
        let tx: &[u8] = if tx_ptr.is_null() {
            tx_owned = alloc::vec![fill.to_le_bytes()[0]; n];
            &tx_owned
        } else if overlaps(tx_ptr, n, rx_ptr, n) {
            // SAFETY: caller contract; copied before any &mut exists.
            tx_owned = unsafe { bytes(tx_ptr, len) }.to_vec();
            &tx_owned
        } else {
            // SAFETY: caller contract, disjoint from rx.
            unsafe { bytes(tx_ptr, len) }
        };
        let mut scratch;
        let rx: &mut [u8] = if rx_ptr.is_null() {
            scratch = alloc::vec![0u8; n];
            &mut scratch
        } else {
            // SAFETY: caller contract.
            unsafe { bytes_mut(rx_ptr, len) }
        };
        spi_io::xfer(b.name, baud, mode, cs, tx, rx).map(|()| 0)
    })())
}

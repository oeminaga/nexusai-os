//! `_bt.call(op, data)` FFI (2026-12-19): Bluetooth Low Energy for device
//! Python (`micropython_port/bluetooth.py`).
//!
//! What a script may do, and what it may not:
//!  * Only while an Admin has switched Bluetooth on (`bt on`): that switch
//!    is the operator's permission for scripts too.  Off = ENODEV.
//!  * Only with the sandbox capability `Bluetooth` (console scripts hold
//!    it; a signed app needs the grant).  EACCES without it.
//!  * Agent origin (owner decision 2026-12-30): a script the agent wrote
//!    scans, connects, reads, writes and takes notifications like any
//!    other, and since the same day pairs a device it connected itself
//!    and answers that pairing's digits.  The switch and forgetting stay
//!    refused for it (EPERM + a Denied `bluetooth` row), whatever
//!    capability it holds.
//!  * Scan, connect, list, read, write, notifications.
//!  * With the capability `BluetoothManage` (owner decision 2026-12-30, "app
//!    full access to Bluetooth and Wi-Fi"; the console script set holds it,
//!    a signed app needs the grant) also: on / off, pair, answer its own
//!    pairing's digits, forget, list pairings.  Before that date those were
//!    the Admin's at the console only.  Nobody at the device compares the
//!    digits unless the APP shows them to a person - the app's duty.
//!  * A signed policy (2026-12-29) binds a script like the console: EPOLICY.
//!    Under one an app counts as staff, never as the Admin: it pairs what
//!    staff may pair, and cannot switch the radio or forget a pairing.
//!  * Values go to the script as bytes and are never logged here.
//!
//! One entry point keeps the C side to a single native.  Replies that are
//! lists use the flat records of `rec_fmt` (names from the air pass its
//! control-character rule); a value read from a device is returned raw.
//! Ungated on `bluetooth`: without the feature every call answers ENODEV.
//! BOARD-UNVERIFIED; QEMU-tested against the simulated controller.

use alloc::vec::Vec;

use crate::kernel::script_marks::ResetProblem;

const EPERM: i32 = 1;
const EIO: i32 = 5;
const EACCES: i32 = 13;
const EBUSY: i32 = 16;
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;
const ENOSPC: i32 = 28;
const ENOTCONN: i32 = 107;
const ETIMEDOUT: i32 = 110;
/// EKEYREJECTED: the signed policy says no (`bluetooth.Denied`).
const EPOLICY: i32 = 129;

pub const OP_STATUS: u32 = 0;
pub const OP_SCAN: u32 = 1;
pub const OP_CONNECT: u32 = 2;
pub const OP_DISCONNECT: u32 = 3;
pub const OP_SERVICES: u32 = 4;
pub const OP_CHARS: u32 = 5;
pub const OP_DESCS: u32 = 6;
pub const OP_READ: u32 = 7;
pub const OP_WRITE: u32 = 8;
pub const OP_WRITE_COMMAND: u32 = 9;
pub const OP_NOTE: u32 = 10;
// `BluetoothManage` (2026-12-30).
pub const OP_ON: u32 = 11;
pub const OP_OFF: u32 = 12;
pub const OP_PAIR: u32 = 13;
pub const OP_CONFIRM: u32 = 14;
pub const OP_PASSKEY: u32 = 15;
pub const OP_PAIR_CONTINUE: u32 = 16;
pub const OP_FORGET: u32 = 17;
pub const OP_BONDS: u32 = 18;

/// Interpreter reset: close the links scripts made and drop what waits on
/// them, so that no later script reads an earlier one's device by its number.
/// A link the operator made with `bt connect` stays.  Up to 6 s per link.
pub fn forget_script_links() -> Vec<ResetProblem> {
    #[cfg(feature = "bluetooth")]
    return crate::kernel::bt_svc::forget_script_links();
    #[cfg(not(feature = "bluetooth"))]
    Vec::new()
}

#[cfg(not(feature = "bluetooth"))]
fn call(_op: u32, _data: &[u8]) -> Result<Vec<u8>, i32> {
    Err(ENODEV)
}

#[cfg(feature = "bluetooth")]
fn call(op: u32, data: &[u8]) -> Result<Vec<u8>, i32> {
    use crate::kernel::bt_cli::{parse_addr, uuid_text};
    use crate::kernel::bt_svc::{self as svc, addr_text, BtError, Phase};
    use crate::kernel::rec_fmt as rec;
    use nxbt::att::err;

    fn errno(e: BtError) -> i32 {
        match e {
            BtError::Off | BtError::NotUp(_) => ENODEV,
            BtError::Busy => EBUSY,
            BtError::Timeout => ETIMEDOUT,
            BtError::NoSuchConn => ENOTCONN,
            BtError::Att(err::INSUFFICIENT_AUTHENTICATION | err::INSUFFICIENT_ENCRYPTION) => EACCES,
            BtError::BadArgument => EINVAL,
            BtError::Policy(_) | BtError::PolicyDamaged | BtError::PairedWithoutCode => EPOLICY,
            BtError::NoRoom => ENOSPC,
            BtError::Stack(_) | BtError::Hci(_) | BtError::Att(_) => EIO,
        }
    }
    // A script can repeat this in a loop: rows with a count.
    let refused = |e: i32| {
        if e == EPOLICY {
            crate::kernel::refusal_svc::refused(
                u32::MAX,
                crate::kernel::audit::AuditAction::CapabilityDeny,
                "ffi_bluetooth/policy",
                op,
            );
        }
        e
    };
    let errno = |e: BtError| refused(errno(e));
    let le16 = |at: usize| -> Result<u16, i32> {
        match (data.get(at), data.get(at + 1)) {
            (Some(&a), Some(&b)) => Ok(u16::from_le_bytes([a, b])),
            _ => Err(EINVAL),
        }
    };
    let conn = || data.first().copied().ok_or(EINVAL);

    if crate::kernel::python::script_origin_is_agent() && matches!(op, OP_ON | OP_OFF | OP_FORGET) {
        svc::audit_denied("bluetooth", "agent-script");
        return Err(EPERM);
    }
    // Pairing digits are a password: with the local model only.
    if crate::kernel::python::script_origin_is_agent()
        && (OP_PAIR..=OP_PAIR_CONTINUE).contains(&op)
        && crate::kernel::llm_remote::is_configured()
        && crate::kernel::llm_runtime::priority().allows_remote()
    {
        svc::audit_denied("bluetooth/bond", "agent-remote-model");
        return Err(EPERM);
    }
    // "May use the radio at all": the console script set holds it, any
    // other app needs a signed grant (deny = CapabilityDeny row).
    if !crate::kernel::sandbox::check_or_audit(
        crate::kernel::sandbox::Capability::Bluetooth,
        "ffi_bluetooth",
    ) {
        return Err(EACCES);
    }
    if crate::kernel::bt_policy::damaged() {
        return Err(refused(EPOLICY));
    }
    if (OP_ON..=OP_BONDS).contains(&op)
        && !crate::kernel::sandbox::check_or_audit(
            crate::kernel::sandbox::Capability::BluetoothManage,
            "ffi_bluetooth/manage",
        )
    {
        return Err(EACCES);
    }
    // The state of a pairing: kind, then four bytes (digits or a reason).
    let pairing = |p: svc::Pairing| -> Vec<u8> {
        let (kind, n) = match p {
            svc::Pairing::Idle => (0u8, 0u32),
            svc::Pairing::Running => (1, 0),
            svc::Pairing::Confirm(d) => (2, d),
            svc::Pairing::Show(d) => (3, d),
            svc::Pairing::Ask => (4, 0),
            svc::Pairing::Done { authenticated } => (5, u32::from(authenticated)),
            svc::Pairing::Failed(r) => (6, u32::from(r)),
        };
        let mut v = alloc::vec![kind];
        v.extend_from_slice(&n.to_le_bytes());
        v
    };
    if op == OP_ON || op == OP_OFF {
        let saved = svc::set_enabled_by_app(op == OP_ON).map_err(errno)?;
        return Ok(alloc::vec![u8::from(saved)]);
    }
    if !svc::enabled() {
        return Err(ENODEV);
    }
    let mut out = Vec::new();
    match op {
        OP_PAIR => out = pairing(svc::pair_by_app(conn()?).map_err(errno)?),
        OP_CONFIRM | OP_PASSKEY | OP_PAIR_CONTINUE => {
            let c = conn()?;
            // Only a pairing an app started, never the console's.
            if !svc::pairing_is_apps(c) {
                return Err(EINVAL);
            }
            let r = match op {
                OP_CONFIRM => svc::pair_answer(c, data.get(1) == Some(&1), None),
                OP_PASSKEY => {
                    let d = data
                        .get(1..5)
                        .and_then(|b| b.try_into().ok())
                        .map(u32::from_le_bytes)
                        .filter(|d| *d <= 999_999)
                        .ok_or(EINVAL)?;
                    svc::pair_answer(c, true, Some(d))
                }
                _ => svc::pair_continue(c),
            };
            out = pairing(r.map_err(errno)?);
        }
        OP_FORGET => {
            let text = core::str::from_utf8(data).map_err(|_| EINVAL)?;
            let addr = parse_addr(text).ok_or(EINVAL)?;
            out.push(u8::from(svc::forget_by_app(&addr).map_err(errno)?));
        }
        OP_BONDS => {
            for (addr, authenticated) in svc::bonds() {
                rec::begin(&mut out, "bond");
                rec::field(&mut out, "addr", &addr_text(&addr));
                rec::field_num(&mut out, "authenticated", i64::from(authenticated));
            }
        }
        OP_STATUS => {
            let st = svc::status().ok_or(EBUSY)?;
            rec::begin(&mut out, "status");
            rec::field(
                &mut out,
                "up",
                if st.phase == Phase::Up { "1" } else { "0" },
            );
            rec::field(&mut out, "addr", &addr_text(&st.addr));
            for (i, c, _) in &st.conns {
                rec::begin(&mut out, "conn");
                rec::field_num(&mut out, "c", i64::from(*i));
                rec::field(&mut out, "addr", &addr_text(&c.addr));
                rec::field_num(&mut out, "encrypted", i64::from(c.encrypted));
                rec::field_num(&mut out, "authenticated", i64::from(c.authenticated));
                rec::field_num(&mut out, "mtu", i64::from(c.mtu));
            }
        }
        OP_SCAN => {
            let secs = u64::from(data.first().copied().unwrap_or(5));
            for d in svc::scan(secs).map_err(errno)? {
                rec::begin(&mut out, "dev");
                rec::field(&mut out, "addr", &addr_text(&d.addr));
                rec::field_num(&mut out, "rssi", i64::from(d.rssi));
                rec::field_num(&mut out, "connectable", i64::from(d.connectable));
                rec::field(&mut out, "name", &d.name);
            }
        }
        OP_CONNECT => {
            let text = core::str::from_utf8(data).map_err(|_| EINVAL)?;
            let addr = parse_addr(text).ok_or(EINVAL)?;
            let c = svc::connect(&addr, true).map_err(errno)?;
            out.push(c);
        }
        OP_DISCONNECT => {
            svc::disconnect(conn()?).map_err(errno)?;
        }
        OP_SERVICES => {
            for s in svc::services(conn()?).map_err(errno)? {
                rec::begin(&mut out, "service");
                rec::field_num(&mut out, "start", i64::from(s.start));
                rec::field_num(&mut out, "end", i64::from(s.end));
                rec::field(&mut out, "uuid", &uuid_text(&s.uuid));
            }
        }
        OP_CHARS => {
            for c in svc::characteristics(conn()?, le16(1)?, le16(3)?).map_err(errno)? {
                rec::begin(&mut out, "char");
                rec::field_num(&mut out, "handle", i64::from(c.value));
                rec::field_num(&mut out, "props", i64::from(c.props));
                rec::field(&mut out, "uuid", &uuid_text(&c.uuid));
            }
        }
        OP_DESCS => {
            for (h, u) in svc::descriptors(conn()?, le16(1)?, le16(3)?).map_err(errno)? {
                rec::begin(&mut out, "desc");
                rec::field_num(&mut out, "handle", i64::from(h));
                rec::field(&mut out, "uuid", &uuid_text(&u));
            }
        }
        OP_READ => out = svc::read(conn()?, le16(1)?).map_err(errno)?,
        OP_WRITE | OP_WRITE_COMMAND => {
            let (c, h) = (conn()?, le16(1)?);
            let value = data.get(3..).ok_or(EINVAL)?;
            if value.len() > nxbt::ATT_VALUE_MAX {
                return Err(EINVAL);
            }
            if op == OP_WRITE {
                svc::write(c, h, value).map_err(errno)?;
            } else {
                svc::write_command(c, h, value).map_err(errno)?;
            }
        }
        OP_NOTE => {
            // Empty reply = nothing waiting.  Else: connection, handle, value.
            let want = data.first().copied().filter(|&c| c != 0xFF);
            if let Some((c, h, v)) = svc::take_note(want) {
                out.push(c);
                out.extend_from_slice(&h.to_le_bytes());
                out.extend_from_slice(&v);
            }
        }
        _ => return Err(EINVAL),
    }
    Ok(out)
}

/// 0 and a buffer on success (free with `nexusai_fhir_free_buffer`),
/// -errno otherwise.
///
/// # Safety
/// `data` must be valid for `data_len` bytes (or null/0); `out_ptr` and
/// `out_len` must be valid for a write.
#[no_mangle]
pub unsafe extern "C" fn nexusai_bt_call(
    op: u32,
    data: *const u8,
    data_len: u32,
    out_ptr: *mut *mut u8,
    out_len: *mut u32,
) -> i32 {
    if out_ptr.is_null() || out_len.is_null() || (data.is_null() && data_len != 0) {
        return -EINVAL;
    }
    let input: &[u8] = if data_len == 0 {
        &[]
    } else {
        // SAFETY: caller contract.
        unsafe { core::slice::from_raw_parts(data, data_len as usize) }
    };
    match call(op, input) {
        Ok(v) => {
            let Ok(len) = u32::try_from(v.len()) else {
                return -EINVAL;
            };
            let boxed: alloc::boxed::Box<[u8]> = v.into_boxed_slice();
            // SAFETY: caller contract.
            unsafe {
                *out_ptr = alloc::boxed::Box::into_raw(boxed) as *mut u8;
                *out_len = len;
            }
            0
        }
        Err(e) => -e,
    }
}

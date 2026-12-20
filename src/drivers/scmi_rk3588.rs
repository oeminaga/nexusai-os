//! SCMI clock requests to the resident TF-A BL31 (RK3588) over the agent-0
//! shared-memory channel + `RK_SIP_SCMI_AGENT0` SMC.  Message layout and the
//! reason this exists: `drivers/scmi_msg.rs` (pure, host-tested).
//!
//! Only built for the Orange Pi 5 Plus (2026-12-17): it is the one RK3588
//! path that boots vendor SPL -> our BL31 with no first stage of ours, and
//! the only one whose page tables map the channel page
//! (`vm::bootstrap_identity_map`).  On the 5B the skeleton programs the
//! secure CRU itself and some 5B images run with no BL31 at all, where an SMC
//! has no EL3 handler (`psci.rs`) — do not widen the cfg without checking
//! both.
//!
//! The channel page is mapped Device-nGnRnE: a cacheable NS alias of memory
//! BL31 also touches is what wrecked BL31 in 2026-09 (`vm.rs` carve-out
//! note), and Linux maps the same page with ioremap.

use crate::drivers::scmi_msg as m;
use spin::Mutex;

#[inline]
fn dsb() {
    // SAFETY: full-system barrier; orders the Device writes to the channel
    // against the SMC and the platform's writes against our reads.
    unsafe { core::arch::asm!("dsb sy", options(nostack, preserves_flags)) }
}

/// One SCMI channel, one message in flight.
static CHANNEL: Mutex<u32> = Mutex::new(0); // next token

#[inline]
fn wr(off: usize, v: u32) {
    // SAFETY: `off` < SHMEM_SIZE, word-aligned; the page is identity-mapped
    // Device memory by `vm::bootstrap_identity_map` on this board.
    unsafe { ((m::SHMEM_BASE as usize + off) as *mut u32).write_volatile(v) }
}

#[inline]
fn rd(off: usize) -> u32 {
    // SAFETY: as `wr`.
    unsafe { ((m::SHMEM_BASE as usize + off) as *const u32).read_volatile() }
}

/// Post one clock-protocol command with `payload`, run it in BL31, and
/// return the response words (status first).  `Err` = the channel refused
/// (ERROR bit) or the SMC returned an error.
fn transact(message_id: u32, payload: &[u32], out: &mut [u32]) -> Result<usize, ()> {
    if payload.len() > 8 || out.is_empty() {
        return Err(());
    }
    let mut token = CHANNEL.lock();
    let t = *token;
    *token = (t + 1) & 0x3FF;

    wr(m::SMT_FLAGS, 0); // polled, no completion interrupt
    wr(m::SMT_LENGTH, 4 + 4 * payload.len() as u32);
    wr(
        m::SMT_MSG_HEADER,
        m::msg_header(m::PROTOCOL_CLOCK, message_id, t),
    );
    for (i, w) in payload.iter().enumerate() {
        wr(m::SMT_PAYLOAD + 4 * i, *w);
    }
    // Posting = clearing FREE (and any stale ERROR); BL31 refuses a channel
    // whose FREE bit is still set.  Order the payload before the status.
    dsb();
    wr(m::SMT_STATUS, 0);
    dsb();

    crate::arch::aarch64::drain_serror_before_smc("scmi");
    let ret: u64;
    // SAFETY: SMC to the resident BL31 (5 Plus boot chain always carries
    // it); SMCCC fast call, x0-x3 clobbered by the callee, no stack use.
    unsafe {
        core::arch::asm!(
            "smc #0",
            inout("x0") u64::from(m::RK_SIP_SCMI_AGENT0) => ret,
            inout("x1") 0u64 => _,
            inout("x2") 0u64 => _,
            inout("x3") 0u64 => _,
            options(nostack)
        );
    }
    dsb();
    let status = rd(m::SMT_STATUS);
    if ret != 0 || status & m::SMT_STATUS_ERROR != 0 || status & m::SMT_STATUS_FREE == 0 {
        return Err(());
    }
    let len = (rd(m::SMT_LENGTH) as usize).saturating_sub(4) / 4;
    let n = len.min(out.len());
    for (i, o) in out.iter_mut().enumerate().take(n) {
        *o = rd(m::SMT_PAYLOAD + 4 * i);
    }
    Ok(n)
}

/// CLOCK_RATE_GET: the rate BL31 computes from the live register.
pub fn clock_rate_get(clock_id: u32) -> Result<u64, i32> {
    let mut out = [0u32; 3];
    match transact(m::CLOCK_RATE_GET, &[clock_id], &mut out) {
        Ok(n) if n >= 3 && out[0] as i32 == m::SCMI_SUCCESS => {
            Ok(u64::from(out[1]) | (u64::from(out[2]) << 32))
        }
        Ok(n) if n >= 1 => Err(out[0] as i32),
        _ => Err(-1),
    }
}

/// CLOCK_RATE_SET, synchronous, exact (flags 0).
pub fn clock_rate_set(clock_id: u32, rate: u64) -> Result<(), i32> {
    let mut out = [0u32; 1];
    let payload = [0, clock_id, rate as u32, (rate >> 32) as u32];
    match transact(m::CLOCK_RATE_SET, &payload, &mut out) {
        Ok(n) if n >= 1 && out[0] as i32 == m::SCMI_SUCCESS => Ok(()),
        Ok(n) if n >= 1 => Err(out[0] as i32),
        _ => Err(-1),
    }
}

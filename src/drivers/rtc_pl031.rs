//! ARM PL031 RTC on the QEMU `virt` machine (UCF TIME-001).
//!
//! Base = QEMU hw/arm/virt.c memmap[VIRT_RTC] = 0x0901_0000 (vendored
//! qemu/hw/arm/virt.c:190); registers and PrimeCell IDs from
//! qemu/hw/rtc/pl031.c:29-41 and ARM DDI 0224.  RTCDR is a free-running u32
//! Unix-seconds counter (QEMU seeds it from `-rtc base=`).
//!
//! NOTE for FAULT (2026-09-29): power.rs's SP805_BASE (0x0901_0000) is this
//! PL031 — QEMU virt has no SP805.  Arming "SP805" there writes RTCLR
//! (offset 0x08 = SP805 CONTROL) and re-loads the RTC.

pub const PL031_BASE: usize = 0x0901_0000;
const RTCDR: usize = 0x000;
const RTCLR: usize = 0x008;
const RTCCR: usize = 0x00C;
const ID_BASE: usize = 0xFE0;

/// PeriphID0..3 + PCellID0..3.  `PeriphID2`'s high nibble is the revision
/// (QEMU reports 1, ARM silicon 0), so only its low (designer) nibble is
/// compared.
pub fn id_matches(id: [u8; 8]) -> bool {
    id[0] == 0x31
        && id[1] == 0x10
        && (id[2] & 0x0F) == 0x04
        && id[3] == 0x00
        && id[4..8] == [0x0d, 0xf0, 0x05, 0xb1]
}

fn read32(off: usize) -> u32 {
    // SAFETY: PL031_BASE lies in the identity-mapped QEMU GiB-0 device region
    // (vm.rs L2_LOW_DEVICE); this module is compiled only for QEMU virt.
    unsafe { ((PL031_BASE + off) as *const u32).read_volatile() }
}

fn write32(off: usize, v: u32) {
    // SAFETY: as read32.
    unsafe { ((PL031_BASE + off) as *mut u32).write_volatile(v) }
}

pub fn probe() -> bool {
    let mut id = [0u8; 8];
    for (i, b) in id.iter_mut().enumerate() {
        *b = (read32(ID_BASE + i * 4) & 0xFF) as u8;
    }
    id_matches(id)
}

/// Current RTC seconds, or `None` when the counter is not running.
pub fn read_unix() -> Option<u64> {
    if read32(RTCCR) & 1 == 0 {
        return None;
    }
    Some(u64::from(read32(RTCDR)))
}

/// Load a new value; `false` when it does not fit the 32-bit counter.
pub fn write_unix(unix: u64) -> bool {
    if unix > u64::from(u32::MAX) {
        return false;
    }
    write32(RTCLR, unix as u32);
    true
}

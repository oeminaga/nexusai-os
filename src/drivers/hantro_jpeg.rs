// Hantro JPEG Decode Accelerator driver
//
// Talks to the emulated hantro-jpeg-dec MMIO device at 0x090D_0000.
// The device accepts a JPEG source buffer + ARGB destination buffer via
// physical DMA addresses, decodes on the host side, and writes ARGB8888
// pixels back into guest memory.

use core::sync::atomic::{AtomicBool, Ordering};

/// MMIO base address — must match `VIRT_HANTRO_JPEG` in QEMU virt.c
const HANTRO_JPEG_BASE: usize = 0x090D_0000;

// Register offsets
const REG_MAGIC_ID: usize = 0x00;
const REG_STATUS: usize = 0x04;
const REG_CONTROL: usize = 0x08;
const REG_INPUT_ADDR_LO: usize = 0x10;
const REG_INPUT_ADDR_HI: usize = 0x14;
const REG_INPUT_LEN: usize = 0x18;
const REG_OUTPUT_ADDR_LO: usize = 0x1C;
const REG_OUTPUT_ADDR_HI: usize = 0x20;
const REG_OUTPUT_WIDTH: usize = 0x24;
const REG_OUTPUT_HEIGHT: usize = 0x28;
const REG_OUTPUT_STRIDE: usize = 0x2C;

// Magic value
const HANTRO_MAGIC: u32 = 0x4A50_4547; // "JPEG"

// Status bits
const STATUS_READY: u32 = 1 << 0;
const STATUS_DONE: u32 = 1 << 2;
const STATUS_FAULT: u32 = 1 << 3;

static PROBED: AtomicBool = AtomicBool::new(false);
static AVAILABLE: AtomicBool = AtomicBool::new(false);

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: MMIO register accessor; call overhead must vanish.
#[allow(clippy::inline_always)]
#[inline(always)]
fn mmio_read(offset: usize) -> u32 {
    unsafe { ((HANTRO_JPEG_BASE + offset) as *const u32).read_volatile() }
}

// 2026-10-29 (IEC 62304 §5.5.2): `inline(always)` retained deliberately: MMIO register accessor; call overhead must vanish.
#[allow(clippy::inline_always)]
#[inline(always)]
fn mmio_write(offset: usize, val: u32) {
    unsafe { ((HANTRO_JPEG_BASE + offset) as *mut u32).write_volatile(val) }
}

/// Probe whether the Hantro JPEG device is present.
/// Call once during boot.  Returns `true` if the device responded with
/// the correct magic value.
///
/// NOTE: On QEMU configurations without the custom hantro-jpeg-dec device,
/// the MMIO address is unmapped and a volatile read causes a fatal external
/// abort.  We therefore gate the probe behind a flag that must be set by
/// the boot code (via `enable_probe()`) only when the device is known to
/// exist (e.g. after a PCI/FDT scan finds it).
pub fn enable_probe() {
    PROBE_ENABLED.store(true, Ordering::Release);
}

static PROBE_ENABLED: AtomicBool = AtomicBool::new(false);

pub fn probe() -> bool {
    if PROBED.load(Ordering::Relaxed) {
        return AVAILABLE.load(Ordering::Relaxed);
    }
    if !PROBE_ENABLED.load(Ordering::Acquire) {
        PROBED.store(true, Ordering::Relaxed);
        return false;
    }
    let magic = mmio_read(REG_MAGIC_ID);
    let ok = magic == HANTRO_MAGIC;
    AVAILABLE.store(ok, Ordering::Relaxed);
    PROBED.store(true, Ordering::Relaxed);
    ok
}

/// Returns `true` if the VPU was previously probed and is available.
pub fn is_available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

/// Decode a JPEG buffer into an ARGB8888 output buffer using the
/// hardware (emulated) JPEG decode engine.
///
/// Both `jpeg_data` and `argb_out` must be in physical memory accessible
/// to the device (identity-mapped in our bare-metal kernel).
///
/// `stride` is the output row stride in pixels.  Pass 0 to use width.
///
/// Returns `Ok((width, height))` on success.
pub fn decode_jpeg_argb(
    jpeg_data: &[u8],
    argb_out: &mut [u32],
    stride: usize,
) -> Result<(usize, usize), ()> {
    if !is_available() {
        return Err(());
    }

    let status = mmio_read(REG_STATUS);
    if status & STATUS_READY == 0 {
        return Err(());
    }

    // SECURITY: the device DMA-writes the JPEG's OWN declared dimensions into
    // `argb_out` (it does not clamp to the buffer we hand it).  A crafted frame
    // can advertise small dimensions on the wire while its SOF header declares
    // a huge image — the engine would then write `stride * height` pixels past
    // `argb_out` into adjacent kernel memory (a remote heap overflow once this
    // device is wired up).  Validate the decoded frame fits BEFORE triggering
    // the DMA; on any mismatch the caller falls back to the bounds-checked
    // software decoder.
    let (jw, jh) = sof_dimensions(jpeg_data).ok_or(())?;
    let eff_stride = if stride == 0 { jw } else { stride };
    if jw > eff_stride {
        return Err(());
    }
    match jh.checked_mul(eff_stride) {
        Some(needed) if needed <= argb_out.len() => {}
        _ => return Err(()),
    }

    // Physical addresses — our kernel uses identity mapping for the first
    // 2 GiB of RAM, so virtual == physical.
    let in_addr = jpeg_data.as_ptr() as usize;
    let out_addr = argb_out.as_ptr() as usize;

    mmio_write(REG_INPUT_ADDR_LO, in_addr as u32);
    mmio_write(REG_INPUT_ADDR_HI, (in_addr >> 32) as u32);
    mmio_write(REG_INPUT_LEN, jpeg_data.len() as u32);
    mmio_write(REG_OUTPUT_ADDR_LO, out_addr as u32);
    mmio_write(REG_OUTPUT_ADDR_HI, (out_addr >> 32) as u32);
    mmio_write(REG_OUTPUT_STRIDE, stride as u32);

    // Trigger decode — synchronous: device sets STATUS before returning
    mmio_write(REG_CONTROL, 1);

    // Read result
    let result_status = mmio_read(REG_STATUS);
    if result_status & STATUS_FAULT != 0 {
        return Err(());
    }
    if result_status & STATUS_DONE == 0 {
        return Err(());
    }

    let w = mmio_read(REG_OUTPUT_WIDTH) as usize;
    let h = mmio_read(REG_OUTPUT_HEIGHT) as usize;

    Ok((w, h))
}

/// Parse `(width, height)` from a JPEG's Start-Of-Frame marker.
///
/// Self-contained (no cross-module dependency) so the DMA-bound check in
/// `decode_jpeg_argb` can't be silently weakened by changes elsewhere.  Scans
/// the marker segments for any SOF0..SOF15 (`0xFFC0..=0xFFCF`, excluding the
/// non-SOF markers DHT `0xC4`, JPG `0xC8`, DAC `0xCC`) and reads the
/// big-endian `height`/`width` from the frame header.  Returns `None` on a
/// malformed/truncated stream.  Mirrored by `hantro_sof_dimensions_tests` in
/// the host test crate — keep in sync.
fn sof_dimensions(data: &[u8]) -> Option<(usize, usize)> {
    // Need SOI (0xFFD8) then at least one marker segment.
    if data.len() < 4 || data[0] != 0xFF || data[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        // Skip fill bytes (a run of 0xFF) to land on the marker code.
        let marker = data[i + 1];
        if marker == 0xFF {
            i += 1;
            continue;
        }
        // Standalone markers (no length): SOI/EOI/RSTn/TEM — just step past.
        if marker == 0xD8 || marker == 0xD9 || (0xD0..=0xD7).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        // Every other marker carries a 2-byte big-endian segment length.
        if i + 3 >= data.len() {
            return None;
        }
        let seg_len = ((data[i + 2] as usize) << 8) | data[i + 3] as usize;
        if seg_len < 2 {
            return None;
        }
        let is_sof =
            (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC;
        if is_sof {
            // SOF payload: precision(1) height(2 BE) width(2 BE) ...
            if i + 8 >= data.len() {
                return None;
            }
            let h = ((data[i + 5] as usize) << 8) | data[i + 6] as usize;
            let w = ((data[i + 7] as usize) << 8) | data[i + 8] as usize;
            if w == 0 || h == 0 {
                return None;
            }
            return Some((w, h));
        }
        // Advance past this segment (marker byte + 0xFF + length bytes).
        i += 2 + seg_len;
    }
    None
}

use core::sync::atomic::{AtomicUsize, Ordering};

const FDT_MAGIC: u32 = 0xD00D_FEED;
const FDT_BEGIN_NODE: u32 = 0x0000_0001;
const FDT_END_NODE: u32 = 0x0000_0002;
const FDT_PROP: u32 = 0x0000_0003;
const FDT_NOP: u32 = 0x0000_0004;
const FDT_END: u32 = 0x0000_0009;

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum PixelFormat {
    Xrgb8888,
    Argb8888,
    Rgb565,
    Unknown,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum HandoffSource {
    DtSimpleFramebuffer,
}

#[derive(Copy, Clone)]
pub struct FramebufferHandoff {
    pub base: usize,
    pub size: usize,
    pub width: usize,
    pub height: usize,
    pub stride: usize,
    pub format: PixelFormat,
    pub source: HandoffSource,
    pub accelerated_scanout: bool,
}

static BOOT_FDT_PTR: AtomicUsize = AtomicUsize::new(0);
static BOOT_FDT_PTR_RAW: AtomicUsize = AtomicUsize::new(0xDEAD_BEEF);

#[unsafe(no_mangle)]
pub extern "C" fn boot_set_fdt_ptr(ptr: usize) {
    // A real device-tree blob from the bootloader is 8-byte aligned, lives in
    // normal RAM above the low TF-A/secure reserved region, and begins with the
    // FDT magic (0xD00DFEED, big-endian). The RK3588 boot path is U-Boot `go`
    // (the vendor `booti` aborts on this U-Boot), which hands off NO device tree,
    // so x0 holds garbage. We observed x0 = 1 on this board — NOT the 0 the no-FDT
    // fallback in memory.rs assumed. The old `ptr != 0` guard therefore stored a
    // wild pointer, and `detect_ram_from_fdt` faulted dereferencing it (data abort
    // FAR=0x5, `ldrb [x24=1,#4]`). Bound-check BEFORE any read — dereferencing 0x1
    // for the magic would itself fault the same way — then require the magic.
    // Anything that fails leaves BOOT_FDT_PTR = 0, so callers fall back to their
    // hardcoded RAM / framebuffer config (the intended go-boot path).
    const FDT_MIN_PTR: usize = 0x0020_0000; // 2 MiB — above the low secure region

    const FDT_MAX_PTR: usize = 0xF000_0000; // below the RK3588 MMIO aperture

    BOOT_FDT_PTR_RAW.store(ptr, Ordering::Relaxed);
    if !(FDT_MIN_PTR..FDT_MAX_PTR).contains(&ptr) || (ptr & 0x7) != 0 {
        return;
    }
    // Safety: ptr passed the FDT window/alignment checks above; reads the 4-byte magic only.
    let header = unsafe { core::slice::from_raw_parts(ptr as *const u8, 4) };
    if read_be_u32(header, 0) == Some(FDT_MAGIC) {
        BOOT_FDT_PTR.store(ptr, Ordering::Relaxed);
    }
}

pub fn get_fdt_ptr() -> usize {
    BOOT_FDT_PTR.load(Ordering::Relaxed)
}

pub fn get_fdt_ptr_raw() -> usize {
    BOOT_FDT_PTR_RAW.load(Ordering::Relaxed)
}

fn be_u32(bytes: &[u8]) -> Option<u32> {
    if bytes.len() < 4 {
        return None;
    }
    Some(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn be_u64(bytes: &[u8]) -> Option<u64> {
    if bytes.len() < 8 {
        return None;
    }
    Some(u64::from_be_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn read_be_u32(base: &[u8], off: usize) -> Option<u32> {
    let end = off.checked_add(4)?;
    be_u32(base.get(off..end)?)
}

fn align_up_4(value: usize) -> usize {
    (value + 3) & !3
}

fn parse_cstr(bytes: &[u8]) -> Option<&str> {
    let end = bytes.iter().position(|b| *b == 0)?;
    core::str::from_utf8(&bytes[..end]).ok()
}

fn parse_format(data: &[u8]) -> PixelFormat {
    if let Some(name) = parse_cstr(data) {
        if name == "x8r8g8b8" || name == "xrgb8888" {
            return PixelFormat::Xrgb8888;
        }
        if name == "a8r8g8b8" || name == "argb8888" {
            return PixelFormat::Argb8888;
        }
        if name == "r5g6b5" || name == "rgb565" {
            return PixelFormat::Rgb565;
        }
    }
    PixelFormat::Unknown
}

fn parse_reg(data: &[u8]) -> Option<(usize, usize)> {
    if data.len() >= 16 {
        let addr = be_u64(&data[0..8])? as usize;
        let size = be_u64(&data[8..16])? as usize;
        return Some((addr, size));
    }
    if data.len() >= 8 {
        let addr = be_u32(&data[0..4])? as usize;
        let size = be_u32(&data[4..8])? as usize;
        return Some((addr, size));
    }
    None
}

fn bytes_per_pixel(format: PixelFormat) -> usize {
    match format {
        PixelFormat::Rgb565 => 2,
        PixelFormat::Xrgb8888 | PixelFormat::Argb8888 | PixelFormat::Unknown => 4,
    }
}

fn parse_simplefb_from_fdt(dtb: &[u8]) -> Option<FramebufferHandoff> {
    let magic = read_be_u32(dtb, 0)?;
    if magic != FDT_MAGIC {
        return None;
    }

    let totalsize = read_be_u32(dtb, 4)? as usize;
    if totalsize > dtb.len() {
        return None;
    }
    let dtb = &dtb[..totalsize];

    let off_struct = read_be_u32(dtb, 8)? as usize;
    let off_strings = read_be_u32(dtb, 12)? as usize;
    if off_struct >= dtb.len() || off_strings >= dtb.len() {
        return None;
    }

    let strings = &dtb[off_strings..];
    let mut off = off_struct;
    let mut depth = 0usize;

    let mut candidate: Option<FramebufferHandoff> = None;
    let mut node_is_simplefb = false;
    let mut in_chosen = false;

    let mut base = 0usize;
    let mut size = 0usize;
    let mut width = 0usize;
    let mut height = 0usize;
    let mut stride = 0usize;
    let mut format = PixelFormat::Unknown;

    loop {
        let token = read_be_u32(dtb, off)?;
        off = off.checked_add(4)?;

        match token {
            FDT_BEGIN_NODE => {
                let name_start = off;
                let name_bytes = dtb.get(name_start..)?;
                let name_end_rel = name_bytes.iter().position(|b| *b == 0)?;
                let name = core::str::from_utf8(&name_bytes[..name_end_rel]).ok()?;
                off = align_up_4(name_start.checked_add(name_end_rel + 1)?);

                depth += 1;
                if depth == 1 {
                    in_chosen = false;
                }
                if depth == 2 && name == "chosen" {
                    in_chosen = true;
                }

                node_is_simplefb = in_chosen && name.starts_with("framebuffer");
                if node_is_simplefb {
                    base = 0;
                    size = 0;
                    width = 0;
                    height = 0;
                    stride = 0;
                    format = PixelFormat::Unknown;
                }
            }
            FDT_END_NODE => {
                if node_is_simplefb && base != 0 && width != 0 && height != 0 {
                    if stride == 0 {
                        stride = width.saturating_mul(bytes_per_pixel(format));
                    }
                    let computed = stride.saturating_mul(height);
                    let fb_size = if size == 0 {
                        computed
                    } else {
                        core::cmp::max(size, computed)
                    };
                    candidate = Some(FramebufferHandoff {
                        base,
                        size: fb_size,
                        width,
                        height,
                        stride,
                        format,
                        source: HandoffSource::DtSimpleFramebuffer,
                        accelerated_scanout: true,
                    });
                }

                if depth == 2 {
                    in_chosen = false;
                }
                depth = depth.saturating_sub(1);
                node_is_simplefb = false;
            }
            FDT_PROP => {
                let len = read_be_u32(dtb, off)? as usize;
                let nameoff = read_be_u32(dtb, off.checked_add(4)?)? as usize;
                off = off.checked_add(8)?;

                let data_end = off.checked_add(len)?;
                let data = dtb.get(off..data_end)?;
                off = align_up_4(data_end);

                let prop_name = parse_cstr(strings.get(nameoff..)?)?;

                if !node_is_simplefb {
                    continue;
                }

                match prop_name {
                    "compatible" => {
                        let mut idx = 0usize;
                        while idx < data.len() {
                            let next = data[idx..].iter().position(|b| *b == 0)?;
                            let value = core::str::from_utf8(&data[idx..idx + next]).ok()?;
                            if value == "simple-framebuffer" {
                                node_is_simplefb = true;
                            }
                            idx = idx.saturating_add(next + 1);
                        }
                    }
                    "reg" => {
                        if let Some((addr, reg_size)) = parse_reg(data) {
                            base = addr;
                            size = reg_size;
                        }
                    }
                    "width" => {
                        width = be_u32(data)? as usize;
                    }
                    "height" => {
                        height = be_u32(data)? as usize;
                    }
                    "stride" => {
                        stride = be_u32(data)? as usize;
                    }
                    "format" => {
                        format = parse_format(data);
                    }
                    _ => {}
                }
            }
            FDT_NOP => {}
            FDT_END => break,
            _ => return None,
        }
    }

    candidate
}

pub fn detect_framebuffer_handoff() -> Option<FramebufferHandoff> {
    let ptr = BOOT_FDT_PTR.load(Ordering::Relaxed);
    if ptr == 0 {
        return None;
    }

    // Safety: ptr is the validated boot FDT pointer (magic checked at record time); reads the 40-byte header fields.
    let header = unsafe { core::slice::from_raw_parts(ptr as *const u8, 40) };
    let total = read_be_u32(header, 4)? as usize;
    if total < 40 {
        return None;
    }

    // Safety: same FDT pointer; `total` came from the header and the DTB is the bootloader-provided blob.
    let dtb = unsafe { core::slice::from_raw_parts(ptr as *const u8, total) };
    parse_simplefb_from_fdt(dtb)
}

/// Detect total physical RAM from the DTB `/memory` node.
/// Returns `(base, size)` or `None` if the DTB is unavailable or unparseable.
pub fn detect_ram_from_fdt() -> Option<(usize, usize)> {
    let ptr = BOOT_FDT_PTR.load(Ordering::Relaxed);
    if ptr == 0 {
        return None;
    }
    // Safety: same validated boot FDT pointer; 40-byte header read.
    let header = unsafe { core::slice::from_raw_parts(ptr as *const u8, 40) };
    let total = read_be_u32(header, 4)? as usize;
    if total < 40 {
        return None;
    }
    let dtb = unsafe { core::slice::from_raw_parts(ptr as *const u8, total) };
    parse_memory_from_fdt(dtb)
}

/// Walk the FDT structure to find the top-level `memory` (or `memory@...`) node
/// and return its `reg` property as `(base_addr, size)`.
fn parse_memory_from_fdt(dtb: &[u8]) -> Option<(usize, usize)> {
    let magic = read_be_u32(dtb, 0)?;
    if magic != FDT_MAGIC {
        return None;
    }
    let totalsize = read_be_u32(dtb, 4)? as usize;
    if totalsize > dtb.len() {
        return None;
    }
    let dtb = &dtb[..totalsize];
    let off_struct = read_be_u32(dtb, 8)? as usize;
    let off_strings = read_be_u32(dtb, 12)? as usize;
    if off_struct >= dtb.len() || off_strings >= dtb.len() {
        return None;
    }
    let strings = &dtb[off_strings..];
    let mut off = off_struct;
    let mut depth = 0usize;
    let mut in_memory_node = false;

    loop {
        let token = read_be_u32(dtb, off)?;
        off = off.checked_add(4)?;
        match token {
            FDT_BEGIN_NODE => {
                let name_start = off;
                let name_bytes = dtb.get(name_start..)?;
                let name_end_rel = name_bytes.iter().position(|b| *b == 0)?;
                let name = core::str::from_utf8(&name_bytes[..name_end_rel]).ok()?;
                off = align_up_4(name_start.checked_add(name_end_rel + 1)?);
                depth += 1;
                // Top-level memory node: "memory" or "memory@ADDR"
                in_memory_node = depth == 2 && (name == "memory" || name.starts_with("memory@"));
            }
            FDT_END_NODE => {
                in_memory_node = false;
                depth = depth.saturating_sub(1);
            }
            FDT_PROP => {
                let len = read_be_u32(dtb, off)? as usize;
                let nameoff = read_be_u32(dtb, off.checked_add(4)?)? as usize;
                off = off.checked_add(8)?;
                let data_end = off.checked_add(len)?;
                let data = dtb.get(off..data_end)?;
                off = align_up_4(data_end);
                if in_memory_node {
                    let prop_name = parse_cstr(strings.get(nameoff..)?)?;
                    if prop_name == "reg" {
                        return parse_reg(data);
                    }
                }
            }
            FDT_NOP => {}
            FDT_END => break,
            _ => return None,
        }
    }
    None
}

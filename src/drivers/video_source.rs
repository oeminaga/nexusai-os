//! Video source glue: capture an HDMI-RX frame and present it via RGA on the
//! display. Full-RK3588 only (HDMI input). BOOT-UNVERIFIED everywhere: the 5B
//! (RK3588S) has no HDMI-in, and no full-RK3588 board has run it. Requires both `hdmi-rx` (the capture driver) and `rga-2d` (the
//! convert/scale blit).
#![allow(dead_code)]

use crate::drivers::hdmi_rx_rk3588::{HdmiRx, HdmiRxPixelFormat};

/// RGA source format for an ARGB8888 capture (ABGR8888 | RB_SWAP). Tune on a real
/// full-RK3588 board if colours are off (R-HDMI-1).
const SRC_ARGB8888: u32 = 0x10;
/// RGA dest format for the XRGB framebuffer (matches the verified CSC dst).
const DST_XRGB8888: u32 = 0x11;

/// Capture-buffer cap (ARGB8888). Inputs above this are rejected.
/// Pub since 2026-10-25: the HDMI-RX hotplug poller (`hdmi_rx_hotplug_rk3588`)
/// applies the same bounds before capturing into its persistent buffer.
pub const CAP_W: usize = 1920;
pub const CAP_H: usize = 1080;

/// RGA-blit a captured HDMI-RX frame onto the active display: scale to the
/// full panel, converting ARGB8888 → XRGB. `cap_phys` is the capture buffer
/// PA, `src_pitch` the DMA row pitch (ALIGN(w×bpp, 64) — the hardware has no
/// stride register), which equals w×4 for the common ARGB widths. Shared by
/// the boot-time one-shot (`hdmi_rx_show_frame`) and the runtime hotplug
/// poller (`hdmi_rx_hotplug_rk3588`, 2026-10-25).
pub fn blit_captured_frame(cap_phys: usize, src_pitch: usize, sw: u32, sh: u32) -> bool {
    crate::drivers::vga::with_active_handoff(|fb_base, fb_stride, disp_w, disp_h| {
        crate::drivers::rga_rk3588::convert_blit(
            SRC_ARGB8888,
            DST_XRGB8888,
            cap_phys,
            src_pitch,
            sw,
            sh,
            fb_base,
            fb_stride,
            0,
            0,
            disp_w,
            disp_h,
        )
    })
    .unwrap_or(false)
}

/// Capture one HDMI-RX frame and blit+scale it onto the active framebuffer via
/// RGA. Returns true on success; false if no input is connected, the capture
/// fails, no display is active, or RGA declines.
pub fn hdmi_rx_show_frame() -> bool {
    // Owner token (2026-12-16): the camera or detection drives the receiver;
    // this one-shot would `init` under their DMA. Refused, never waited for.
    if let Some(holder) = crate::drivers::hdmi_rx_rk3588::owner() {
        crate::drivers::uart::Uart::new().write_line(&alloc::format!(
            "video: HDMI-RX in use by {}",
            holder.name()
        ));
        return false;
    }
    let pages = (CAP_W * CAP_H * 4).div_ceil(4096);
    let cap_phys = match crate::kernel::frame_allocator::PAGE_FRAMES.alloc_frames(pages) {
        Some(p) => p,
        None => return false,
    };
    // Free-list pages: clean before the DMA writes, so no dirty line evicted
    // later lands on the capture (2026-12-16). `convert_blit` cleans and
    // invalidates before the RGA reads, so nothing is needed after.
    crate::arch::aarch64::flush_data_cache_range(cap_phys, cap_phys + pages * 4096);

    let mut rx = HdmiRx::new();
    rx.set_pixel_format(HdmiRxPixelFormat::Argb8888);
    let fmt = match rx.init() {
        Ok(f) => f,
        Err(_) => return false,
    };
    if !rx.is_connected() {
        return false;
    }
    let (sw, sh) = (fmt.width as u32, fmt.height as u32);
    if sw < 2 || sh < 2 || sw as usize > CAP_W || sh as usize > CAP_H {
        // 2026-12-17: with the 4K60 EDID a source is expected to arrive at
        // 3840x2160; this boot preview's buffer is 1920x1080 ARGB. Said,
        // not silent (`camera hdmi` reads 4K).
        crate::drivers::uart::Uart::new().write_line(&alloc::format!(
            "video: HDMI-RX input {sw}x{sh} larger than the preview cap {CAP_W}x{CAP_H} (camera hdmi reads it)"
        ));
        return false;
    }
    rx.set_capture_buffer(cap_phys, pages * 4096);
    if rx.capture_frame().is_err() {
        return false;
    }

    blit_captured_frame(cap_phys, rx.pitch(), sw, sh)
}

use super::display_native::{NativeDisplayBackend, NativeDisplayCaps, NativeDisplayState};

// ── BCM2711 display controller register map ──────────────────────────────────
//
// BCM2711 (Raspberry Pi 4) peripheral base: 0xFE00_0000.
// The display / HDMI controller sits at offset 0x0040_0000.
// Register layout is as documented in the BCM2711 ARM Peripherals datasheet
// and the downstream Linux `vc4` / `bcm2835-hdmi` driver source.
//
// The whole hardware layer is compiled ONLY for the real-board profile: on
// QEMU virt (the plain `display-native-rpi` dev/test build) the 0xFE40_0000
// window is mapped as Device memory (vm.rs L1 index 3 covers board MMIO) but
// has no device behind it, so the very first read takes a synchronous
// external abort (FAR=0xFE40_0000, DA_CLASS=sync_external → fatal-trap halt;
// test-vga-cli-rpi, 2026-10-28).  There is no catchable MMIO probe in this
// kernel and no FDT in the QEMU direct-kernel boot, so the board Cargo
// feature is the only safe discriminator.  `detect()` below registers the
// backend without touching MMIO off-board, mirroring display_rk3588::detect,
// which is MMIO-free for the same reason.
#[cfg(feature = "board-raspberry-pi")]
mod bcm2711 {
    use super::super::display_native::{DisplayDevice, NativeDisplayCaps, NativeDisplayError};

    /// BCM2711 display controller base address.
    const BCM2711_DISPLAY_BASE: usize = 0xFE40_0000;

    const DISP_CTRL: usize = 0x0000;
    const DISP_TIMING0: usize = 0x0004;
    const DISP_TIMING1: usize = 0x0008;
    const DISP_FB_ADDR: usize = 0x0010;
    const DISP_FB_STRIDE: usize = 0x0014;
    const DISP_FB_SIZE: usize = 0x0018;
    const DISP_FORMAT: usize = 0x001C;
    const DISP_COMMIT: usize = 0x0020;

    /// Pixel format constant for ARGB8888 (value 0x0 per register spec).
    const FORMAT_ARGB8888: u32 = 0x0;

    /// Framebuffer physical base — shared 32 MiB reservation in the QEMU virt map.
    const FRAMEBUFFER_BASE: usize = 0x1000_0000;

    // ── Low-level MMIO helpers ───────────────────────────────────────────────

    #[inline]
    fn disp_read(offset: usize) -> u32 {
        // Safety: BCM2711_DISPLAY_BASE is the valid MMIO base for the BCM2711
        // display controller; only reachable under the board-raspberry-pi
        // profile (see module comment); this is a single-threaded cooperative
        // kernel so no concurrent access occurs.
        unsafe { ((BCM2711_DISPLAY_BASE + offset) as *const u32).read_volatile() }
    }

    #[inline]
    fn disp_write(offset: usize, value: u32) {
        // Safety: see disp_read.
        unsafe { ((BCM2711_DISPLAY_BASE + offset) as *mut u32).write_volatile(value) }
    }

    // ── RpiDisplay ───────────────────────────────────────────────────────────

    pub struct RpiDisplay {
        width: usize,
        height: usize,
        /// Framebuffer physical base address.
        fb_base: usize,
    }

    impl RpiDisplay {
        pub fn new() -> Self {
            Self {
                width: 0,
                height: 0,
                fb_base: FRAMEBUFFER_BASE,
            }
        }

        /// One-time hardware bringup: enable the display controller.
        ///
        /// Runs only on the real BCM2711 board profile — see the module-level
        /// comment for why this must not execute on QEMU virt.
        pub fn init_hardware(&mut self) -> Result<(), NativeDisplayError> {
            // Enable the display controller (bit 0).
            let ctrl = disp_read(DISP_CTRL);
            disp_write(DISP_CTRL, ctrl | 0x1);
            Ok(())
        }

        /// Program timing and framebuffer registers for `width × height`.
        pub fn program_mode(
            &mut self,
            width: usize,
            height: usize,
        ) -> Result<(), NativeDisplayError> {
            if width == 0 || height == 0 {
                return Err(NativeDisplayError::InvalidMode);
            }

            // Derive simple 60 Hz totals (same simplified CVT fractions as RK3588
            // driver so both backends behave consistently).
            let hfp = (width + 7) / 8;
            let hsync = (width + 15) / 16;
            let hbp = hfp * 2;
            let htotal = (width + hfp + hsync + hbp) as u32;

            let vtotal = (height + 3 + 5 + 23) as u32;

            let stride = (width * 4) as u32; // ARGB8888

            // TIMING0: htotal[31:16] | hact[15:0]
            disp_write(DISP_TIMING0, (htotal << 16) | (width as u32 & 0xFFFF));

            // TIMING1: vtotal[31:16] | vact[15:0]
            disp_write(DISP_TIMING1, (vtotal << 16) | (height as u32 & 0xFFFF));

            // Framebuffer address (32-bit physical; FRAMEBUFFER_BASE fits in 32 bits).
            disp_write(DISP_FB_ADDR, self.fb_base as u32);

            // Stride: bytes per row.
            disp_write(DISP_FB_STRIDE, stride);

            // FB_SIZE: bits[31:16] = height, bits[15:0] = width.
            disp_write(
                DISP_FB_SIZE,
                ((height as u32) << 16) | (width as u32 & 0xFFFF),
            );

            // Pixel format: ARGB8888.
            disp_write(DISP_FORMAT, FORMAT_ARGB8888);

            // Apply / commit configuration.
            disp_write(DISP_COMMIT, 1);

            self.width = width;
            self.height = height;

            Ok(())
        }
    }

    impl DisplayDevice for RpiDisplay {
        fn caps(&self) -> NativeDisplayCaps {
            NativeDisplayCaps {
                max_width: 4096,
                max_height: 2160,
                accelerated: true,
            }
        }

        fn set_mode(&mut self, width: usize, height: usize) -> Result<(), NativeDisplayError> {
            let caps = self.caps();
            if width == 0 || height == 0 || width > caps.max_width || height > caps.max_height {
                return Err(NativeDisplayError::InvalidMode);
            }
            self.program_mode(width, height)
        }

        fn flush(&mut self, pixels: &[u8]) -> Result<(), NativeDisplayError> {
            let expected = self.width * self.height * 4;
            if self.width == 0 || self.height == 0 || pixels.len() != expected {
                return Err(NativeDisplayError::InvalidMode);
            }

            // Write pixel data into the framebuffer region using volatile stores so
            // the compiler cannot elide or reorder writes relative to the COMMIT.
            //
            // Safety: fb_base points to the 32 MiB region reserved in the physical
            // address map; `expected` bytes are within that reservation; this is a
            // single-threaded cooperative kernel so no concurrent access occurs.
            unsafe {
                let dst = self.fb_base as *mut u8;
                for i in 0..expected {
                    dst.add(i).write_volatile(pixels[i]);
                }
            }

            // Signal the display controller that the framebuffer has been updated.
            disp_write(DISP_COMMIT, 1);

            Ok(())
        }

        fn current_width(&self) -> usize {
            self.width
        }

        fn current_height(&self) -> usize {
            self.height
        }
    }
}

// ── Module entry point ───────────────────────────────────────────────────────

pub fn detect() -> Option<NativeDisplayState> {
    if !cfg!(any(
        feature = "display-native-rpi",
        feature = "display-native-arduino-ventuno-q"
    )) {
        return None;
    }

    // Real BCM2711 board: run the hardware bringup (enable + default 1080p
    // modeset).  This is the only build where the MMIO window exists.
    #[cfg(feature = "board-raspberry-pi")]
    {
        use super::display_native::DisplayDevice;

        let mut display = bcm2711::RpiDisplay::new();

        if display.init_hardware().is_err() {
            return None;
        }

        // Program the default 1080p mode so the display is immediately usable.
        let default_width: usize = 1920;
        let default_height: usize = 1080;
        if display.program_mode(default_width, default_height).is_err() {
            return None;
        }

        return Some(NativeDisplayState {
            backend: NativeDisplayBackend::RaspberryPi,
            caps: display.caps(),
            current_width: display.current_width(),
            current_height: display.current_height(),
        });
    }

    // QEMU virt / scaffolded non-BCM2711 builds (incl. Ventuno Q, a Qualcomm
    // SoC this BCM2711 register map never matched): register the backend so
    // `vga status` / mode bookkeeping behave like the board (the software
    // compositor carries the actual pixels) but never touch the absent
    // controller — the read would be a fatal synchronous external abort
    // (2026-10-28, test-vga-cli-rpi).  MMIO-free detect() mirrors
    // display_rk3588::detect.  The initial mode is the legacy 320x200 (the
    // test-vga-cli-rpi "initial mode" contract; the real-board path above
    // programs 1080p instead).
    #[cfg(not(feature = "board-raspberry-pi"))]
    Some(NativeDisplayState {
        backend: NativeDisplayBackend::RaspberryPi,
        caps: NativeDisplayCaps {
            max_width: 4096,
            max_height: 2160,
            accelerated: true,
        },
        current_width: 320,
        current_height: 200,
    })
}

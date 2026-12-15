/// Trait for display backend implementations.
///
/// Provides a uniform interface over hardware-specific display drivers
/// (RK3588, Raspberry Pi, virtio-gpu) so callers do not need to know
/// which backend is active at compile time.
pub trait DisplayDevice {
    /// Return the static capabilities of this display backend.
    fn caps(&self) -> NativeDisplayCaps;

    /// Set the active resolution. Returns `Err` if the mode is unsupported.
    fn set_mode(&mut self, width: usize, height: usize) -> Result<(), NativeDisplayError>;

    /// Flush a framebuffer slice to the display.
    ///
    /// `pixels` must be exactly `width * height * 4` bytes (ARGB8888).
    /// Returns `Err` if the display has not been configured or the pixel
    /// buffer length does not match the current mode dimensions.
    fn flush(&mut self, pixels: &[u8]) -> Result<(), NativeDisplayError>;

    /// Return the currently configured width, or 0 if no mode is set.
    fn current_width(&self) -> usize;

    /// Return the currently configured height, or 0 if no mode is set.
    fn current_height(&self) -> usize;
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum NativeDisplayBackend {
    RaspberryPi,
    Rk3588,
    TiAm62x,
}

#[derive(Copy, Clone)]
pub struct NativeDisplayCaps {
    pub max_width: usize,
    pub max_height: usize,
    pub accelerated: bool,
}

#[derive(Copy, Clone)]
pub struct NativeDisplayState {
    pub backend: NativeDisplayBackend,
    pub caps: NativeDisplayCaps,
    pub current_width: usize,
    pub current_height: usize,
}

#[derive(Copy, Clone, Eq, PartialEq)]
pub enum NativeDisplayError {
    InvalidMode,
}

impl DisplayDevice for NativeDisplayState {
    fn caps(&self) -> NativeDisplayCaps {
        self.caps
    }

    fn set_mode(&mut self, width: usize, height: usize) -> Result<(), NativeDisplayError> {
        set_mode(self, width, height)
    }

    fn flush(&mut self, pixels: &[u8]) -> Result<(), NativeDisplayError> {
        // Bulk-copy pixels into the shared framebuffer region at 0x1000_0000
        // and flush the D-cache range so the display controller DMA sees the
        // updated pixels.  Both native backends (RK3588 VOP2 and BCM2711) have
        // their display controllers pointed at this same physical base.
        //
        // Safety: 0x1000_0000 is the 32 MiB framebuffer reservation in the
        // QEMU virt memory map; `expected` bytes fit within that region;
        // this is a single-threaded cooperative kernel so no concurrent access
        // to this address range occurs.
        const FRAMEBUFFER_BASE: usize = 0x1000_0000;

        let expected = self.current_width * self.current_height * 4;
        if self.current_width == 0 || self.current_height == 0 || pixels.len() != expected {
            return Err(NativeDisplayError::InvalidMode);
        }

        unsafe {
            let dst = FRAMEBUFFER_BASE as *mut u8;
            core::ptr::copy_nonoverlapping(pixels.as_ptr(), dst, expected);
        }
        crate::arch::aarch64::flush_data_cache_range(FRAMEBUFFER_BASE, FRAMEBUFFER_BASE + expected);

        Ok(())
    }

    fn current_width(&self) -> usize {
        self.current_width
    }

    fn current_height(&self) -> usize {
        self.current_height
    }
}

pub fn detect_native_backend() -> Option<NativeDisplayState> {
    if let Some(state) = super::display_rk3588::detect() {
        return Some(state);
    }
    if let Some(state) = super::display_rpi::detect() {
        return Some(state);
    }
    if let Some(state) = super::display_ti_am62x::detect() {
        return Some(state);
    }
    None
}

pub fn supports_4k(caps: NativeDisplayCaps) -> bool {
    caps.max_width >= 3840 && caps.max_height >= 2160
}

pub fn supports_8k(caps: NativeDisplayCaps) -> bool {
    caps.max_width >= 7680 && caps.max_height >= 4320
}

pub fn set_mode(
    state: &mut NativeDisplayState,
    width: usize,
    height: usize,
) -> Result<(), NativeDisplayError> {
    if width == 0 || height == 0 {
        return Err(NativeDisplayError::InvalidMode);
    }
    if width > state.caps.max_width || height > state.caps.max_height {
        return Err(NativeDisplayError::InvalidMode);
    }

    state.current_width = width;
    state.current_height = height;
    Ok(())
}

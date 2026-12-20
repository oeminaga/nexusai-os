//! Second-screen surface (2026-12-18): the drawing rules of the extended
//! display on the second HDMI output.  Pure leaf - no MMIO, no allocation,
//! host-tested (`screen2_surface_tests` in `tests/kernel_unit_tests.rs`).
//!
//! The extended display is NOT part of the window manager's desktop: it is
//! one XRGB8888 picture of its own that an app (device Python `display.
//! screen(1)`, kernel Rust `kernel::screen2`) fills, blits and flips.  The
//! console, the window manager and NXUI stay on the main monitor.
//!
//! Every operation clips to the surface; none can write outside the slice it
//! was given, whatever the coordinates or the length of the source bytes.

/// What the second HDMI output shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Nothing (link down).
    Off = 0,
    /// A copy of the main monitor's picture.
    Mirror = 1,
    /// A picture of its own, drawn by an app.
    Extend = 2,
}

impl Mode {
    /// Console / Python word -> mode (`on` is the old word for `mirror`).
    pub fn parse(word: &[u8]) -> Option<Mode> {
        match word {
            b"off" => Some(Mode::Off),
            b"mirror" | b"on" => Some(Mode::Mirror),
            b"extend" => Some(Mode::Extend),
            _ => None,
        }
    }

    pub fn from_u32(v: u32) -> Option<Mode> {
        match v {
            0 => Some(Mode::Off),
            1 => Some(Mode::Mirror),
            2 => Some(Mode::Extend),
            _ => None,
        }
    }

    pub fn word(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Mirror => "mirror",
            Mode::Extend => "extend",
        }
    }
}

/// Byte layout of a source picture handed to [`Surface::blit`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fmt {
    /// 3 bytes per pixel: R, G, B.
    Rgb888,
    /// 3 bytes per pixel: B, G, R (camera frames).
    Bgr888,
    /// 4 bytes per pixel, little-endian `0x00RRGGBB` (B, G, R, x).
    Xrgb8888,
    /// 1 byte per pixel, grey.
    Gray8,
}

impl Fmt {
    pub fn from_u32(v: u32) -> Option<Fmt> {
        match v {
            0 => Some(Fmt::Rgb888),
            1 => Some(Fmt::Bgr888),
            2 => Some(Fmt::Xrgb8888),
            3 => Some(Fmt::Gray8),
            _ => None,
        }
    }

    pub const fn bytes(self) -> usize {
        match self {
            Fmt::Rgb888 | Fmt::Bgr888 => 3,
            Fmt::Xrgb8888 => 4,
            Fmt::Gray8 => 1,
        }
    }

    /// The pixel that starts at `p` (the caller checked the length).
    #[inline]
    fn pixel(self, p: &[u8]) -> u32 {
        match self {
            Fmt::Rgb888 => (u32::from(p[0]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[2]),
            Fmt::Bgr888 | Fmt::Xrgb8888 => {
                (u32::from(p[2]) << 16) | (u32::from(p[1]) << 8) | u32::from(p[0])
            }
            Fmt::Gray8 => u32::from(p[0]) * 0x01_0101,
        }
    }
}

/// Largest box of the source's shape that fits a `dw` x `dh` screen, centred:
/// `(x, y, w, h)`.  `None` when any size is 0.
pub fn fit(sw: usize, sh: usize, dw: usize, dh: usize) -> Option<(usize, usize, usize, usize)> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return None;
    }
    // Compare dw/sw with dh/sh without division: the smaller ratio limits.
    let (w, h) = if (dw as u64) * (sh as u64) <= (dh as u64) * (sw as u64) {
        (
            dw,
            (((dw as u64) * (sh as u64)) / (sw as u64)).max(1) as usize,
        )
    } else {
        (
            (((dh as u64) * (sw as u64)) / (sh as u64)).max(1) as usize,
            dh,
        )
    };
    Some(((dw - w) / 2, (dh - h) / 2, w, h))
}

/// One XRGB8888 picture: `stride` pixels per row, `w` x `h` of them visible.
pub struct Surface<'a> {
    px: &'a mut [u32],
    w: usize,
    h: usize,
    stride: usize,
}

impl<'a> Surface<'a> {
    /// `None` when the slice cannot hold `h` rows of `stride` or `w > stride`.
    pub fn new(px: &'a mut [u32], w: usize, h: usize, stride: usize) -> Option<Self> {
        if w == 0 || h == 0 || w > stride || stride.checked_mul(h)? > px.len() {
            return None;
        }
        Some(Self { px, w, h, stride })
    }

    pub fn width(&self) -> usize {
        self.w
    }

    pub fn height(&self) -> usize {
        self.h
    }

    pub fn clear(&mut self, color: u32) {
        self.fill_rect(0, 0, self.w as i64, self.h as i64, color);
    }

    /// Clip `(x, y, w, h)` to the surface: `(x0, y0, x1, y1)`, end-exclusive.
    fn clip(&self, x: i64, y: i64, w: i64, h: i64) -> Option<(usize, usize, usize, usize)> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let x0 = x.max(0);
        let y0 = y.max(0);
        let x1 = x.saturating_add(w).min(self.w as i64);
        let y1 = y.saturating_add(h).min(self.h as i64);
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        Some((x0 as usize, y0 as usize, x1 as usize, y1 as usize))
    }

    pub fn fill_rect(&mut self, x: i64, y: i64, w: i64, h: i64, color: u32) {
        let Some((x0, y0, x1, y1)) = self.clip(x, y, w, h) else {
            return;
        };
        for row in y0..y1 {
            let at = row * self.stride;
            self.px[at + x0..at + x1].fill(color);
        }
    }

    pub fn put(&mut self, x: i64, y: i64, color: u32) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            self.px[y as usize * self.stride + x as usize] = color;
        }
    }

    pub fn get(&self, x: usize, y: usize) -> Option<u32> {
        if x < self.w && y < self.h {
            Some(self.px[y * self.stride + x])
        } else {
            None
        }
    }

    /// Take a whole packed XRGB picture (`sw` pixels per row) from the top
    /// left; what does not fit is cut, what it does not cover is left.
    pub fn copy_from(&mut self, src: &[u32], sw: usize, sh: usize) {
        let w = sw.min(self.w);
        if w == 0 {
            return;
        }
        for (y, row) in src.chunks_exact(sw).take(sh.min(self.h)).enumerate() {
            let at = y * self.stride;
            self.px[at..at + w].copy_from_slice(&row[..w]);
        }
    }

    /// Copy a `sw` x `sh` picture 1:1 with its top-left at `(dx, dy)`.
    /// False (nothing drawn) when `data` is shorter than the picture.
    pub fn blit(&mut self, data: &[u8], sw: usize, sh: usize, fmt: Fmt, dx: i64, dy: i64) -> bool {
        let bpp = fmt.bytes();
        let Some(need) = sw.checked_mul(sh).and_then(|n| n.checked_mul(bpp)) else {
            return false;
        };
        if sw == 0 || sh == 0 || data.len() < need {
            return false;
        }
        let Some((x0, y0, x1, y1)) = self.clip(dx, dy, sw as i64, sh as i64) else {
            return true; // wholly off the screen: nothing to draw
        };
        for y in y0..y1 {
            let sy = (y as i64 - dy) as usize;
            let sx0 = (x0 as i64 - dx) as usize;
            let src = &data[(sy * sw + sx0) * bpp..(sy * sw + sx0 + (x1 - x0)) * bpp];
            let at = y * self.stride;
            for (d, p) in self.px[at + x0..at + x1]
                .iter_mut()
                .zip(src.chunks_exact(bpp))
            {
                *d = fmt.pixel(p);
            }
        }
        true
    }

    /// Scale a `sw` x `sh` picture (nearest source pixel) into the box
    /// `(bx, by, bw, bh)`, which is clipped to the surface.  False when
    /// `data` is shorter than the picture.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_scaled(
        &mut self,
        data: &[u8],
        sw: usize,
        sh: usize,
        fmt: Fmt,
        bx: i64,
        by: i64,
        bw: usize,
        bh: usize,
    ) -> bool {
        let bpp = fmt.bytes();
        let Some(need) = sw.checked_mul(sh).and_then(|n| n.checked_mul(bpp)) else {
            return false;
        };
        if sw == 0 || sh == 0 || bw == 0 || bh == 0 || data.len() < need {
            return false;
        }
        let Some((x0, y0, x1, y1)) = self.clip(bx, by, bw as i64, bh as i64) else {
            return true;
        };
        for y in y0..y1 {
            let sy = (((y as i64 - by) as u64 * sh as u64) / bh as u64) as usize;
            let row = &data[sy * sw * bpp..(sy + 1) * sw * bpp];
            let at = y * self.stride;
            for x in x0..x1 {
                let sx = (((x as i64 - bx) as u64 * sw as u64) / bw as u64) as usize;
                self.px[at + x] = fmt.pixel(&row[sx * bpp..sx * bpp + bpp]);
            }
        }
        true
    }

    /// Show a picture as large as the screen allows, shape kept, centred,
    /// `border` around it.
    pub fn blit_fit(&mut self, data: &[u8], sw: usize, sh: usize, fmt: Fmt, border: u32) -> bool {
        let Some((x, y, w, h)) = fit(sw, sh, self.w, self.h) else {
            return false;
        };
        if sw
            .checked_mul(sh)
            .and_then(|n| n.checked_mul(fmt.bytes()))
            .map_or(true, |n| data.len() < n)
        {
            return false;
        }
        // Bars only where the picture does not reach.
        self.fill_rect(0, 0, self.w as i64, y as i64, border);
        self.fill_rect(
            0,
            (y + h) as i64,
            self.w as i64,
            (self.h - y - h) as i64,
            border,
        );
        self.fill_rect(0, y as i64, x as i64, h as i64, border);
        self.fill_rect(
            (x + w) as i64,
            y as i64,
            (self.w - x - w) as i64,
            h as i64,
            border,
        );
        self.blit_scaled(data, sw, sh, fmt, x as i64, y as i64, w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_words() {
        assert_eq!(Mode::parse(b"on"), Some(Mode::Mirror));
        assert_eq!(Mode::parse(b"extend"), Some(Mode::Extend));
        assert_eq!(Mode::parse(b"Extend"), None);
        for m in [Mode::Off, Mode::Mirror, Mode::Extend] {
            assert_eq!(Mode::parse(m.word().as_bytes()), Some(m));
            assert_eq!(Mode::from_u32(m as u32), Some(m));
        }
        assert_eq!(Mode::from_u32(3), None);
    }

    #[test]
    fn new_refuses_a_short_slice() {
        let mut b = [0u32; 11];
        assert!(Surface::new(&mut b, 4, 3, 4).is_none());
        assert!(Surface::new(&mut b, 5, 2, 4).is_none());
        assert!(Surface::new(&mut b, 0, 2, 4).is_none());
        assert!(Surface::new(&mut b, 3, 2, 4).is_some());
    }

    #[test]
    fn fill_clips_and_leaves_the_stride_padding() {
        let mut b = [0u32; 4 * 3];
        let mut s = Surface::new(&mut b, 3, 3, 4).unwrap();
        s.fill_rect(-5, -5, 7, 7, 7); // covers (0..2, 0..2)
        s.fill_rect(2, 2, 100, 100, 9);
        s.fill_rect(1, 1, 0, 5, 1);
        s.fill_rect(i64::MAX - 1, 0, i64::MAX, 1, 1);
        s.put(-1, 0, 1);
        s.put(3, 0, 1);
        assert_eq!(s.get(1, 1), Some(7));
        assert_eq!(s.get(2, 1), Some(0));
        assert_eq!(s.get(2, 2), Some(9));
        assert_eq!(s.get(3, 0), None);
        assert_eq!(b, [7, 7, 0, 0, 7, 7, 0, 0, 0, 0, 9, 0]);
    }

    #[test]
    fn blit_formats_and_clipping() {
        let mut b = [0u32; 9];
        let mut s = Surface::new(&mut b, 3, 3, 3).unwrap();
        let rgb = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]; // 2x2
        assert!(s.blit(&rgb, 2, 2, Fmt::Rgb888, 2, 2)); // only its first pixel lands
        assert_eq!(s.get(2, 2), Some(0x01_0203));
        assert!(s.blit(&rgb, 2, 2, Fmt::Bgr888, -1, 0)); // right column lands at x 0
        assert_eq!(s.get(0, 0), Some(0x06_0504));
        assert_eq!(s.get(0, 1), Some(0x0c_0b0a));
        assert!(s.blit(&[0x80], 1, 1, Fmt::Gray8, 1, 1));
        assert_eq!(s.get(1, 1), Some(0x80_8080));
        assert!(s.blit(&[3, 2, 1, 0xff], 1, 1, Fmt::Xrgb8888, 1, 0));
        assert_eq!(s.get(1, 0), Some(0x01_0203));
        assert!(s.blit(&rgb, 2, 2, Fmt::Rgb888, 50, 50)); // off screen is fine
        assert!(!s.blit(&rgb[..11], 2, 2, Fmt::Rgb888, 0, 0)); // short data
        assert!(!s.blit(&rgb, usize::MAX, 2, Fmt::Rgb888, 0, 0));
        assert_eq!(s.get(2, 0), Some(0));
    }

    #[test]
    fn copy_from_cuts_to_the_smaller_side() {
        let mut b = [0u32; 4 * 2];
        let mut s = Surface::new(&mut b, 3, 2, 4).unwrap();
        s.copy_from(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], 4, 3); // larger
        assert_eq!(b, [1, 2, 3, 0, 5, 6, 7, 0]);
        let mut s = Surface::new(&mut b, 3, 2, 4).unwrap();
        s.copy_from(&[9, 9], 2, 1); // smaller, and a short last row is skipped
        s.copy_from(&[8], 2, 1);
        s.copy_from(&[], 0, 5);
        assert_eq!(b, [9, 9, 3, 0, 5, 6, 7, 0]);
    }

    #[test]
    fn fit_keeps_the_shape() {
        assert_eq!(fit(1920, 1080, 1920, 1080), Some((0, 0, 1920, 1080)));
        assert_eq!(fit(640, 480, 1920, 1080), Some((240, 0, 1440, 1080)));
        assert_eq!(fit(3840, 1080, 1920, 1080), Some((0, 270, 1920, 540)));
        assert_eq!(fit(10_000, 1, 4, 4), Some((0, 1, 4, 1)));
        assert_eq!(fit(0, 1, 4, 4), None);
    }

    #[test]
    fn blit_fit_scales_and_draws_bars() {
        let mut b = [5u32; 4 * 4];
        let mut s = Surface::new(&mut b, 4, 4, 4).unwrap();
        // 2x1 picture -> 4x2 centred, bars above and below.
        assert!(s.blit_fit(&[10, 20], 2, 1, Fmt::Gray8, 0xff));
        let (l, r) = (0x0a_0a0a, 0x14_1414);
        assert_eq!(
            b,
            [0xff, 0xff, 0xff, 0xff, l, l, r, r, l, l, r, r, 0xff, 0xff, 0xff, 0xff]
        );
        let mut s = Surface::new(&mut b, 4, 4, 4).unwrap();
        assert!(!s.blit_fit(&[10], 2, 1, Fmt::Gray8, 0));
        assert_eq!(b[0], 0xff); // a refused picture draws nothing
    }
}

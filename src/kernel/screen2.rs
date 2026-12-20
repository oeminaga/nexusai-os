//! The second screen (2026-12-18): what kernel Rust and the Python `display`
//! natives call to switch and draw the second HDMI output.  One facade for
//! every build - a board without a second HDMI output driver answers
//! `Err(NoDevice)` and nothing else is compiled in.
//!
//! The extended display is ONE picture an app owns, XRGB8888 at the size of
//! the monitor's own mode (`info`); it is
//! not part of the window manager's desktop (console, WM and NXUI stay on the
//! main monitor).  Draw calls go to a hidden buffer; [`flip`] shows them.
//! The drawing layer reaches the same screen as its display 1
//! (`vga::secondary_set`, `vga::set_active_display(1)`, Python
//! `gui.App(display=1)`); an app uses that OR the calls here, not both - a
//! present of display 1 overwrites the whole picture.
//! Hardware glue: `drivers::hdmi1_rk3588` (Orange Pi 5 Plus only,
//! BOARD-UNVERIFIED); drawing rules: pure leaf `drivers::screen2_surface`.
//!
//! Who may do what: switching the output (`set_mode`) is the operator's -
//! the callers (`hdmi1` verb, `display.second`) refuse agent origin, like
//! `display.set_mode`.  Drawing on a screen the operator extended is open to
//! any script, like drawing on the main one.

pub use crate::drivers::screen2_surface::{Fmt, Mode, Surface};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// This build has no second HDMI output driver.
    NoDevice,
    /// The second output is not an extended display now (`hdmi1 extend`).
    NotExtended,
    /// The switch did not complete (no monitor, no PHY lock, no memory...).
    Failed,
    /// A picture shorter than its stated size, or an unknown format.
    BadPicture,
}

#[cfg(all(feature = "board-orangepi-5-plus", feature = "soc-rk3588"))]
mod hw {
    use super::{Error, Mode, Surface};
    use crate::drivers::hdmi1_rk3588 as h1;

    pub fn info() -> Result<(Mode, usize, usize), Error> {
        let (w, h) = h1::ext_size();
        Ok((h1::mode(), w, h))
    }

    pub fn set_mode(m: Mode) -> Result<(), Error> {
        h1::bring_up_mode(m);
        if h1::mode() == m {
            Ok(())
        } else {
            Err(Error::Failed)
        }
    }

    pub fn status_text() -> &'static str {
        h1::state_text(h1::state())
    }

    pub fn draw<R>(f: impl FnOnce(&mut Surface<'_>) -> R) -> Result<R, Error> {
        h1::with_back(f).ok_or(Error::NotExtended)
    }

    pub fn flip() -> Result<(), Error> {
        if h1::flip(true) {
            Ok(())
        } else {
            Err(Error::NotExtended)
        }
    }
}

#[cfg(not(all(feature = "board-orangepi-5-plus", feature = "soc-rk3588")))]
mod hw {
    use super::{Error, Mode, Surface};

    pub fn info() -> Result<(Mode, usize, usize), Error> {
        Err(Error::NoDevice)
    }

    pub fn set_mode(_m: Mode) -> Result<(), Error> {
        Err(Error::NoDevice)
    }

    pub fn status_text() -> &'static str {
        "this board has no second HDMI output driver (Orange Pi 5 Plus only)"
    }

    pub fn draw<R>(_f: impl FnOnce(&mut Surface<'_>) -> R) -> Result<R, Error> {
        Err(Error::NoDevice)
    }

    pub fn flip() -> Result<(), Error> {
        Err(Error::NoDevice)
    }
}

/// `(mode, width, height)` of the second screen; width and height are those
/// of the extended display's picture.
pub fn info() -> Result<(Mode, usize, usize), Error> {
    hw::info()
}

/// Switch the second output.  The caller has already refused agent origin.
pub fn set_mode(m: Mode) -> Result<(), Error> {
    hw::set_mode(m)
}

/// Why the last switch ended as it did, in words.
pub fn status_text() -> &'static str {
    hw::status_text()
}

/// Run `f` on the hidden buffer of the extended display.
pub fn draw<R>(f: impl FnOnce(&mut Surface<'_>) -> R) -> Result<R, Error> {
    hw::draw(f)
}

/// Show what was drawn since the last flip.
pub fn flip() -> Result<(), Error> {
    hw::flip()
}

pub fn fill_rect(x: i64, y: i64, w: i64, h: i64, color: u32) -> Result<(), Error> {
    draw(|s| s.fill_rect(x, y, w, h, color))
}

/// Copy a picture 1:1 with its top-left at `(x, y)`.
pub fn blit(data: &[u8], w: usize, h: usize, fmt: Fmt, x: i64, y: i64) -> Result<(), Error> {
    if draw(|s| s.blit(data, w, h, fmt, x, y))? {
        Ok(())
    } else {
        Err(Error::BadPicture)
    }
}

/// Show a picture as large as the screen allows (shape kept, black bars).
pub fn show(data: &[u8], w: usize, h: usize, fmt: Fmt) -> Result<(), Error> {
    if draw(|s| s.blit_fit(data, w, h, fmt, 0))? {
        Ok(())
    } else {
        Err(Error::BadPicture)
    }
}

/// Text in the builtin 8x16 font, `scale` times enlarged (1..=16), top-left
/// at `(x, y)`.  Returns the x after the last glyph.
pub fn text(x: i64, y: i64, s: &str, color: u32, scale: usize) -> Result<i64, Error> {
    let scale = scale.clamp(1, 16);
    draw(|sf| {
        // The font walk takes unsigned origins: draw from (0, 0) and shift.
        crate::kernel::font::for_each_text_pixel(0, 0, s, scale, |px, py| {
            sf.put(
                x.saturating_add(px as i64),
                y.saturating_add(py as i64),
                color,
            );
        });
    })?;
    Ok(x.saturating_add(crate::kernel::font::str_width(s, scale) as i64))
}

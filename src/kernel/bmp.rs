// Simple BMP image loader and renderer.
//
// Hardened parser:
//   * Reads all header fields with explicit little-endian byte loads
//     (no references to packed-struct fields → no UB).
//   * Validates dimensions against `MAX_BMP_DIM` / `MAX_BMP_PIXELS`.
//   * Rejects unsupported `compression` modes (only `BI_RGB` / 0).
//   * Bound-checks `data_offset` before any slicing.
//   * Uses `i32::unsigned_abs()` so `i32::MIN` does not panic / overflow.

#[allow(dead_code)]
#[repr(C, packed)]
struct BmpFileHeader {
    signature: [u8; 2], // "BM"
    file_size: u32,
    reserved: u32,
    data_offset: u32,
}

#[allow(dead_code)]
#[repr(C, packed)]
struct BmpInfoHeader {
    header_size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bits_per_pixel: u16,
    compression: u32,
    image_size: u32,
    x_pixels_per_meter: i32,
    y_pixels_per_meter: i32,
    colors_used: u32,
    colors_important: u32,
}

/// Maximum BMP dimension we will accept (16 384 px).  Anything larger is
/// almost certainly malicious or accidentally corrupted, and would invite
/// integer overflow in row/pixel offset arithmetic.
const MAX_BMP_DIM: u32 = 16_384;
/// Maximum total pixels (16 MP).  Caps `width * height` after the per-axis
/// limit so a 16 384 × 16 384 (= 256 MP) image is also rejected.
const MAX_BMP_PIXELS: u32 = 16 * 1024 * 1024;

const BMP_FILE_HEADER_SIZE: usize = 14;
const BMP_MIN_HEADER_BYTES: usize = 54; // file header + minimum BITMAPINFOHEADER

/// Read a little-endian u32 at `offset`, returning `None` on out-of-bounds.
fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    if end > data.len() {
        return None;
    }
    Some(u32::from_le_bytes([
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]))
}

/// Read a little-endian i32 at `offset`.
fn read_i32_le(data: &[u8], offset: usize) -> Option<i32> {
    Some(read_u32_le(data, offset)? as i32)
}

/// Read a little-endian u16 at `offset`.
fn read_u16_le(data: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    if end > data.len() {
        return None;
    }
    Some(u16::from_le_bytes([data[offset], data[offset + 1]]))
}

/// Cached parsed parameters for an already-validated BMP.  Centralising the
/// header read here means draw paths never have to re-derive the layout (and
/// never have to construct a reference to a packed-struct field).
struct ParsedBmp {
    data_offset: usize,
    bits_per_pixel: usize,
    bytes_per_pixel: usize,
    row_size: usize,
    is_bottom_up: bool,
}

/// Parse and validate a BMP buffer's headers.  Returns `None` on any header
/// inconsistency, unsupported feature, or dimension overflow.
fn parse_validated(data: &[u8], width: u32, height: u32) -> Option<ParsedBmp> {
    // Re-read everything from explicit byte offsets — never form a reference
    // into a `#[repr(C, packed)]` struct.
    let data_offset = read_u32_le(data, 10)? as usize;
    if data_offset > data.len() {
        return None;
    }
    let bits_per_pixel = read_u16_le(data, 28)? as usize;
    if bits_per_pixel != 24 && bits_per_pixel != 32 {
        return None;
    }
    let compression = read_u32_le(data, 30)?;
    if compression != 0 {
        return None;
    }
    let height_signed = read_i32_le(data, 22)?;
    let bytes_per_pixel = bits_per_pixel / 8;

    // Belt-and-braces: re-validate dimensions here too in case this is called
    // from a path that bypasses `from_bytes`.
    if width == 0 || height == 0 || width > MAX_BMP_DIM || height > MAX_BMP_DIM {
        return None;
    }
    let pixels = width.checked_mul(height)?;
    if pixels > MAX_BMP_PIXELS {
        return None;
    }

    // Row size is padded to 4-byte boundaries.  Use checked arithmetic so a
    // crafted huge `width` cannot overflow on 32-bit `usize` targets.
    let row_pixels = (width as usize).checked_mul(bytes_per_pixel)?;
    let row_padded = row_pixels.checked_add(3)?;
    let row_size = (row_padded / 4).checked_mul(4)?;

    // Make sure data_offset + row_size * height fits (best-effort sanity
    // check — actual per-pixel bounds are also re-checked below).
    let total_pixels_bytes = row_size.checked_mul(height as usize)?;
    let data_end = data_offset.checked_add(total_pixels_bytes)?;
    // Allow `data_end` to exceed `data.len()` only if we *don't* try to read
    // past `data.len()`; per-pixel checks handle truncation.  But cap obvious
    // attacker-supplied gigabyte rows.
    let _ = data_end;

    Some(ParsedBmp {
        data_offset,
        bits_per_pixel,
        bytes_per_pixel,
        row_size,
        is_bottom_up: height_signed > 0,
    })
}

pub struct BmpImage {
    pub width: u32,
    pub height: u32,
    pub data: &'static [u8],
}

impl BmpImage {
    pub fn from_bytes(data: &'static [u8]) -> Option<Self> {
        if data.len() < BMP_MIN_HEADER_BYTES {
            return None;
        }

        // Check BMP signature ("BM").
        if &data[0..2] != b"BM" {
            return None;
        }

        // Validate the DIB header size — only well-known sizes are accepted.
        // This rejects malformed / truncated headers and exotic OS/2 v1
        // (BITMAPCOREHEADER, size 12) which lacks a `compression` field.
        let header_size = read_u32_le(data, BMP_FILE_HEADER_SIZE)?;
        match header_size {
            40 | 52 | 56 | 108 | 124 => { /* BITMAPINFOHEADER family */ }
            _ => return None,
        }

        // Width/height are signed in BMP; height < 0 indicates top-down.
        // Use `unsigned_abs()` so `i32::MIN` does not panic in debug or
        // produce a negative result in release.
        let width_i = read_i32_le(data, 18)?;
        let height_i = read_i32_le(data, 22)?;
        let width = width_i.unsigned_abs();
        let height = height_i.unsigned_abs();

        if width == 0 || height == 0 || width > MAX_BMP_DIM || height > MAX_BMP_DIM {
            return None;
        }
        if width.checked_mul(height).is_none_or(|p| p > MAX_BMP_PIXELS) {
            return None;
        }

        // Run the full validator so we fail fast if compression or bpp is
        // unsupported, or if any header arithmetic would overflow.
        let _ = parse_validated(data, width, height)?;

        Some(BmpImage {
            width,
            height,
            data,
        })
    }

    pub fn draw_to_framebuffer(&self, fb: &mut [u32], fb_width: usize, fb_height: usize) {
        let Some(parsed) = parse_validated(self.data, self.width, self.height) else {
            return;
        };
        let pixel_data = &self.data[parsed.data_offset..];

        for y in 0..self.height.min(fb_height as u32) as usize {
            let fb_y = if parsed.is_bottom_up {
                (self.height as usize - 1 - y).min(fb_height - 1)
            } else {
                y.min(fb_height - 1)
            };

            for x in 0..self.width.min(fb_width as u32) as usize {
                let Some(bmp_offset) = y
                    .checked_mul(parsed.row_size)
                    .and_then(|row| row.checked_add(x.checked_mul(parsed.bytes_per_pixel)?))
                else {
                    continue;
                };

                if bmp_offset
                    .checked_add(parsed.bytes_per_pixel)
                    .is_none_or(|end| end > pixel_data.len())
                {
                    continue;
                }

                // 24-bit BMP is BGR; 32-bit BMP is BGRA — both put R at +2.
                let b = pixel_data[bmp_offset];
                let g = pixel_data[bmp_offset + 1];
                let r = pixel_data[bmp_offset + 2];

                let fb_index = fb_y * fb_width + x;
                if fb_index < fb.len() {
                    fb[fb_index] =
                        (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b) | 0xFF00_0000;
                }
            }
        }
    }
}

// Boot logo BMP — embedded at build time from the path in branding.yaml.
// Falls back to the compile-time default if branding omits the path.
static DEFAULT_LOGO: &[u8] = include_bytes!("../../assets/boot_logo.bmp");

pub fn get_boot_logo_bytes() -> &'static [u8] {
    match crate::kernel::branding::BOOT_LOGO_BMP {
        Some(custom) => custom,
        None => DEFAULT_LOGO,
    }
}

pub fn get_nexusai_os_logo() -> Option<BmpImage> {
    BmpImage::from_bytes(get_boot_logo_bytes())
}

/// Boot background BMP — returns the build-embedded background image, if any.
pub fn get_boot_background() -> Option<BmpImage> {
    crate::kernel::branding::BOOT_BACKGROUND_BMP.and_then(BmpImage::from_bytes)
}

pub fn nexusai_os_logo_dimensions() -> Option<(usize, usize)> {
    get_nexusai_os_logo().map(|logo| (logo.width as usize, logo.height as usize))
}

fn read_logo_pixel(logo: &BmpImage, x: usize, y: usize) -> Option<u32> {
    if x >= logo.width as usize || y >= logo.height as usize {
        return None;
    }

    let parsed = parse_validated(logo.data, logo.width, logo.height)?;
    let pixel_data = logo.data.get(parsed.data_offset..)?;

    let bmp_y = if parsed.is_bottom_up {
        logo.height as usize - 1 - y
    } else {
        y
    };
    let bmp_offset = bmp_y
        .checked_mul(parsed.row_size)?
        .checked_add(x.checked_mul(parsed.bytes_per_pixel)?)?;
    let end = bmp_offset.checked_add(parsed.bytes_per_pixel)?;
    if end > pixel_data.len() {
        return None;
    }

    let b = u32::from(pixel_data[bmp_offset]);
    let g = u32::from(pixel_data[bmp_offset + 1]);
    let r = u32::from(pixel_data[bmp_offset + 2]);
    Some(0xFF00_0000 | (r << 16) | (g << 8) | b)
}

fn bilinear_mix(c00: u32, c10: u32, c01: u32, c11: u32, fx: u32, fy: u32) -> u32 {
    let inv_fx = 256u32.saturating_sub(fx);
    let inv_fy = 256u32.saturating_sub(fy);

    let w00 = inv_fx * inv_fy;
    let w10 = fx * inv_fy;
    let w01 = inv_fx * fy;
    let w11 = fx * fy;

    let blend_channel = |shift: u32| -> u32 {
        let p00 = (c00 >> shift) & 0xFF;
        let p10 = (c10 >> shift) & 0xFF;
        let p01 = (c01 >> shift) & 0xFF;
        let p11 = (c11 >> shift) & 0xFF;
        ((p00 * w00 + p10 * w10 + p01 * w01 + p11 * w11 + 32768) >> 16) & 0xFF
    };

    0xFF00_0000 | (blend_channel(16) << 16) | (blend_channel(8) << 8) | blend_channel(0)
}

pub fn nexusai_os_logo_scaled_dimensions(
    max_width: usize,
    max_height: usize,
) -> Option<(usize, usize)> {
    let (src_w, src_h) = nexusai_os_logo_dimensions()?;
    if max_width == 0 || max_height == 0 {
        return None;
    }

    let scale_w = (max_width << 10) / src_w.max(1);
    let scale_h = (max_height << 10) / src_h.max(1);
    let scale = core::cmp::min(scale_w, scale_h).max(1 << 10);
    let dst_w = core::cmp::max(1, (src_w * scale) >> 10);
    let dst_h = core::cmp::max(1, (src_h * scale) >> 10);
    Some((dst_w, dst_h))
}

pub fn for_each_nexusai_os_logo_pixel_scaled(
    dst_w: usize,
    dst_h: usize,
    mut put_pixel: impl FnMut(usize, usize, u32),
) -> bool {
    let Some(logo) = get_nexusai_os_logo() else {
        return false;
    };
    if dst_w == 0 || dst_h == 0 {
        return false;
    }

    let src_w = logo.width as usize;
    let src_h = logo.height as usize;
    let x_scale = if dst_w > 1 {
        ((src_w.saturating_sub(1)) << 16) / dst_w.saturating_sub(1)
    } else {
        0
    };
    let y_scale = if dst_h > 1 {
        ((src_h.saturating_sub(1)) << 16) / dst_h.saturating_sub(1)
    } else {
        0
    };

    for dy in 0..dst_h {
        let sy_fixed = dy * y_scale;
        let sy0 = (sy_fixed >> 16).min(src_h.saturating_sub(1));
        let sy1 = core::cmp::min(sy0 + 1, src_h.saturating_sub(1));
        let fy = ((sy_fixed >> 8) & 0xFF) as u32;

        for dx in 0..dst_w {
            let sx_fixed = dx * x_scale;
            let sx0 = (sx_fixed >> 16).min(src_w.saturating_sub(1));
            let sx1 = core::cmp::min(sx0 + 1, src_w.saturating_sub(1));
            let fx = ((sx_fixed >> 8) & 0xFF) as u32;

            let c00 = read_logo_pixel(&logo, sx0, sy0).unwrap_or(0xFF00_0000);
            let c10 = read_logo_pixel(&logo, sx1, sy0).unwrap_or(c00);
            let c01 = read_logo_pixel(&logo, sx0, sy1).unwrap_or(c00);
            let c11 = read_logo_pixel(&logo, sx1, sy1).unwrap_or(c10);
            put_pixel(dx, dy, bilinear_mix(c00, c10, c01, c11, fx, fy));
        }
    }

    true
}

pub fn for_each_nexusai_os_logo_pixel(mut put_pixel: impl FnMut(usize, usize, u32)) -> bool {
    let Some(logo) = get_nexusai_os_logo() else {
        return false;
    };
    let Some(parsed) = parse_validated(logo.data, logo.width, logo.height) else {
        return false;
    };
    let Some(pixel_data) = logo.data.get(parsed.data_offset..) else {
        return false;
    };

    for ly in 0..logo.height as usize {
        let bmp_y = if parsed.is_bottom_up {
            logo.height as usize - 1 - ly
        } else {
            ly
        };

        for lx in 0..logo.width as usize {
            let Some(bmp_offset) = bmp_y
                .checked_mul(parsed.row_size)
                .and_then(|row| row.checked_add(lx.checked_mul(parsed.bytes_per_pixel)?))
            else {
                continue;
            };
            if bmp_offset
                .checked_add(parsed.bytes_per_pixel)
                .is_none_or(|end| end > pixel_data.len())
            {
                continue;
            }

            let b = pixel_data[bmp_offset];
            let g = pixel_data[bmp_offset + 1];
            let r = pixel_data[bmp_offset + 2];

            put_pixel(
                lx,
                ly,
                0xFF00_0000 | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b),
            );
        }
    }

    true
}

// Draw the embedded logo to the center of the framebuffer
pub fn draw_test_pattern(fb: &mut [u32], fb_width: usize, fb_height: usize) {
    if let Some(logo) = get_nexusai_os_logo() {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("nexusai: Drawing boot logo from BMP...");

        // Calculate centered position
        let x = (fb_width.saturating_sub(logo.width as usize)) / 2;
        let y = (fb_height.saturating_sub(logo.height as usize)) / 2;

        let Some(parsed) = parse_validated(logo.data, logo.width, logo.height) else {
            return;
        };
        let Some(pixel_data) = logo.data.get(parsed.data_offset..) else {
            return;
        };

        for ly in 0..logo.height as usize {
            let fb_y = y + ly;
            if fb_y >= fb_height {
                break;
            }

            // For bottom-up BMPs, row 0 is at the bottom
            let bmp_y = if parsed.is_bottom_up {
                logo.height as usize - 1 - ly
            } else {
                ly
            };

            for lx in 0..logo.width as usize {
                let fb_x = x + lx;
                if fb_x >= fb_width {
                    break;
                }

                let Some(bmp_offset) = bmp_y
                    .checked_mul(parsed.row_size)
                    .and_then(|row| row.checked_add(lx.checked_mul(parsed.bytes_per_pixel)?))
                else {
                    continue;
                };
                if bmp_offset
                    .checked_add(parsed.bytes_per_pixel)
                    .is_some_and(|end| end <= pixel_data.len())
                {
                    let b = pixel_data[bmp_offset];
                    let g = pixel_data[bmp_offset + 1];
                    let r = pixel_data[bmp_offset + 2];

                    let fb_index = fb_y * fb_width + fb_x;
                    if fb_index < fb.len() {
                        fb[fb_index] =
                            (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b) | 0xFF00_0000;
                    }
                }
            }
        }
    } else {
        let mut uart = crate::drivers::uart::Uart::new();
        uart.write_line("nexusai: Boot logo load failed - using fallback.");

        // Fallback to procedural generation if logo fails to load
        let logo_size = 64;
        let x_offset = (fb_width - logo_size) / 2;
        let y_offset = (fb_height - logo_size) / 2;

        for y in 0..logo_size {
            for x in 0..logo_size {
                let fb_x = x_offset + x;
                let fb_y = y_offset + y;

                if fb_x < fb_width && fb_y < fb_height {
                    let index = fb_y * fb_width + fb_x;

                    // Create orange circle pattern
                    let dx = (x as i32) - (logo_size as i32 / 2);
                    let dy = (y as i32) - (logo_size as i32 / 2);
                    let dist_sq = (dx * dx + dy * dy) as usize;
                    let radius_sq = (logo_size * logo_size) / 4;

                    if dist_sq < radius_sq {
                        // Orange #FF8C00
                        fb[index] = 0x00FF_8C00 | 0xFF00_0000;
                    } else if dist_sq < radius_sq + 100 {
                        // Blue border #4169E1
                        fb[index] = 0x0041_69E1 | 0xFF00_0000;
                    }
                }
            }
        }
    }
}

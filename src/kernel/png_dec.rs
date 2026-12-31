//! PNG pictures (2026-12-29), pure leaf on `inflate.rs`: every colour type and
//! depth of the standard, `tRNS`, all row filters.  Interlaced files are
//! refused by name.  The file is untrusted: sizes are claims, the checksum of
//! every chunk that is used must be right, and a file cut short is an error,
//! never half a picture.  Host tests `tests/html_page_tests.rs`, fuzz target
//! `png_dec`.

use alloc::vec::Vec;

use super::inflate::{self, InflateError};
use super::png_enc::crc32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PngError {
    NotPng,
    Damaged,
    Interlaced,
    TooBig,
    NoMemory,
    Cancelled,
}

impl From<InflateError> for PngError {
    fn from(e: InflateError) -> Self {
        match e {
            // More rows than the head says.
            InflateError::Corrupt | InflateError::TooBig => Self::Damaged,
            InflateError::NoMemory => Self::NoMemory,
            InflateError::Cancelled => Self::Cancelled,
        }
    }
}

/// `px` = 0xAARRGGBB, not multiplied with the alpha.
#[derive(Debug, Default)]
pub struct Picture {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

const MARK: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

pub fn is_png(data: &[u8]) -> bool {
    data.starts_with(MARK)
}

fn be32(b: &[u8]) -> usize {
    b.iter().take(4).fold(0, |n, b| n << 8 | usize::from(*b))
}

struct Head {
    w: usize,
    h: usize,
    depth: usize,
    colour: u8,
}

impl Head {
    fn parse(b: &[u8], most: usize) -> Result<Self, PngError> {
        let (Some(size), Some(&[depth, colour, method, filter, interlace])) =
            (b.get(..8), b.get(8..13))
        else {
            return Err(PngError::Damaged);
        };
        let (w, h) = (be32(&size[..4]), be32(&size[4..]));
        let depths: &[u8] = match colour {
            0 => &[1, 2, 4, 8, 16],
            3 => &[1, 2, 4, 8],
            2 | 4 | 6 => &[8, 16],
            _ => return Err(PngError::Damaged),
        };
        if w == 0 || h == 0 || !depths.contains(&depth) || method != 0 || filter != 0 {
            return Err(PngError::Damaged);
        }
        if interlace != 0 {
            return Err(PngError::Interlaced);
        }
        if w.checked_mul(h).is_none_or(|n| n > most) {
            return Err(PngError::TooBig);
        }
        Ok(Self {
            w,
            h,
            depth: usize::from(depth),
            colour,
        })
    }

    fn parts(&self) -> usize {
        match self.colour {
            2 => 3,
            4 => 2,
            6 => 4,
            _ => 1,
        }
    }

    /// Bytes of a row without its filter byte.
    fn row(&self) -> usize {
        (self.w * self.parts() * self.depth).div_ceil(8)
    }
}

/// Decode `data`, a picture of at most `most` pixels.
pub fn decode(
    data: &[u8],
    most: usize,
    tick: &mut dyn FnMut() -> bool,
) -> Result<Picture, PngError> {
    let mut rest = data.strip_prefix(MARK).ok_or(PngError::NotPng)?;
    let mut head: Option<Head> = None;
    let (mut palette, mut clear): (&[u8], &[u8]) = (&[], &[]);
    let mut packed: Vec<u8> = Vec::new();
    loop {
        let (Some(name), len) = (rest.get(4..8), be32(rest)) else {
            return Err(PngError::Damaged);
        };
        let end = len.checked_add(8).ok_or(PngError::Damaged)?;
        let (Some(body), Some(sum)) = (rest.get(8..end), rest.get(end..end.saturating_add(4)))
        else {
            return Err(PngError::Damaged);
        };
        let used = matches!(name, b"IHDR" | b"PLTE" | b"tRNS" | b"IDAT" | b"IEND");
        if used && crc32(&rest[4..end]) as usize != be32(sum) {
            return Err(PngError::Damaged);
        }
        match (name, &head) {
            (b"IHDR", None) => head = Some(Head::parse(body, most)?),
            (_, None) | (b"IHDR", _) => return Err(PngError::Damaged),
            (b"PLTE", _) => palette = body,
            (b"tRNS", _) => clear = body,
            (b"IDAT", _) => {
                packed
                    .try_reserve(body.len())
                    .map_err(|_| PngError::NoMemory)?;
                packed.extend_from_slice(body);
            }
            (b"IEND", _) => break,
            // A chunk without which the picture cannot be right.
            _ if name[0].is_ascii_uppercase() => return Err(PngError::Damaged),
            _ => {}
        }
        rest = &rest[end + 4..];
    }
    let head = head.ok_or(PngError::Damaged)?;
    let row = head.row();
    let mut raw = inflate::zlib(&packed, (row + 1) * head.h, tick)?;
    drop(packed);
    if raw.len() != (row + 1) * head.h {
        return Err(PngError::Damaged);
    }
    unfilter(&mut raw, row, (head.parts() * head.depth).div_ceil(8))?;
    if tick() {
        return Err(PngError::Cancelled);
    }
    let mut px = Vec::new();
    px.try_reserve_exact(head.w * head.h)
        .map_err(|_| PngError::NoMemory)?;
    for line in raw.chunks_exact(row + 1) {
        colours(&head, &line[1..], palette, clear, &mut px)?;
    }
    Ok(Picture {
        w: head.w,
        h: head.h,
        px,
    })
}

/// Undo the row filters in place; `step` = bytes of a pixel, at least 1.
fn unfilter(raw: &mut [u8], row: usize, step: usize) -> Result<(), PngError> {
    let mut above: &mut [u8] = &mut [];
    for line in raw.chunks_exact_mut(row + 1) {
        let (kind, line) = line.split_first_mut().ok_or(PngError::Damaged)?;
        for i in 0..row {
            let a = if i >= step { line[i - step] } else { 0 };
            let b = above.get(i).copied().unwrap_or(0);
            let guess = match *kind {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                4 => {
                    let c = if i >= step {
                        above.get(i - step).copied().unwrap_or(0)
                    } else {
                        0
                    };
                    paeth(a, b, c)
                }
                _ => return Err(PngError::Damaged),
            };
            line[i] = line[i].wrapping_add(guess);
        }
        above = line;
    }
    Ok(())
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i16::from(a), i16::from(b), i16::from(c));
    let p = ia + ib - ic;
    let (da, db, dc) = ((p - ia).abs(), (p - ib).abs(), (p - ic).abs());
    if da <= db && da <= dc {
        a
    } else if db <= dc {
        b
    } else {
        c
    }
}

fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    u32::from_be_bytes([a, r, g, b])
}

fn colours(
    head: &Head,
    line: &[u8],
    palette: &[u8],
    clear: &[u8],
    px: &mut Vec<u32>,
) -> Result<(), PngError> {
    // Samples as they are in the file, for the one clear colour of `tRNS`.
    let depth = head.depth;
    let sample = |i: usize| -> u16 {
        match depth {
            16 => u16::from_be_bytes([line[2 * i], line[2 * i + 1]]),
            8 => u16::from(line[i]),
            _ => {
                let bit = i * depth;
                let shift = 8 - depth - bit % 8;
                u16::from(line[bit / 8] >> shift) & ((1 << depth) - 1)
            }
        }
    };
    let level = |v: u16| -> u8 {
        match depth {
            16 => (v >> 8) as u8,
            8 => v as u8,
            _ => (v * 255 / ((1 << depth) - 1)) as u8,
        }
    };
    let clear_at = |i: usize| {
        clear
            .get(2 * i..2 * i + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    };
    for x in 0..head.w {
        px.push(match head.colour {
            0 => {
                let v = sample(x);
                let a = if clear_at(0) == Some(v) { 0 } else { 255 };
                argb(a, level(v), level(v), level(v))
            }
            2 => {
                let v = [0, 1, 2].map(|i| sample(3 * x + i));
                let gone = (0..3).all(|i| clear_at(i) == Some(v[i]));
                let [r, g, b] = v.map(level);
                argb(if gone { 0 } else { 255 }, r, g, b)
            }
            3 => {
                let i = usize::from(sample(x));
                let c = palette.get(3 * i..3 * i + 3).ok_or(PngError::Damaged)?;
                let a = clear.get(i).copied().unwrap_or(255);
                argb(a, c[0], c[1], c[2])
            }
            4 => {
                let v = level(sample(2 * x));
                argb(level(sample(2 * x + 1)), v, v, v)
            }
            _ => {
                let [r, g, b, a] = [0, 1, 2, 3].map(|i| level(sample(4 * x + i)));
                argb(a, r, g, b)
            }
        });
    }
    Ok(())
}

//! The images inside a PDF (2026-12-28), child of `pdf_text.rs`: samples of
//! any depth in grey, RGB, CMYK, spot and palette colours with their masks,
//! and JPEG through the caller's decoder.  JPEG 2000, JBIG2 and fax images
//! are not decoded; the caller is told, never shown an empty picture as if
//! it were one.

use alloc::rc::Rc;
use alloc::vec::Vec;

use super::draw::Pic;
use super::page::Pixels;
use super::{append, Entry, Obj, Pdf, PdfError, Tools};

const MAX_SIDE: usize = 16_384;
const MAX_PIXELS: usize = 16 * 1024 * 1024;
/// Decoded samples of one image.
const MAX_SAMPLES: usize = 64 * 1024 * 1024;

enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// Spot colours: more ink is darker.
    Ink(usize),
    Palette(Vec<[u8; 3]>),
}

impl Space {
    fn parts(&self) -> usize {
        match self {
            Self::Gray | Self::Palette(_) => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
            Self::Ink(n) => *n,
        }
    }

    #[allow(clippy::many_single_char_names)] // the colours' own letters
    fn rgb(&self, v: &[u8]) -> [u8; 3] {
        match (self, v) {
            (Self::Rgb, [r, g, b, ..]) => [*r, *g, *b],
            (Self::Cmyk, [c, m, y, k, ..]) => [c, m, y].map(|i| 255 - i.saturating_add(*k)),
            (Self::Ink(_), v) => [255 - v.iter().fold(0u8, |a, b| a.saturating_add(*b)); 3],
            (Self::Palette(p), [i, ..]) => p.get(usize::from(*i)).copied().unwrap_or([0; 3]),
            (_, [g, ..]) => [*g; 3],
            _ => [255; 3],
        }
    }
}

impl<'a> Pdf<'a> {
    /// Dictionary and undecoded body of stream object `num`.
    pub(super) fn raw_stream(&mut self, num: u32) -> Result<Option<(Obj, &'a [u8])>, PdfError> {
        let Some(Entry::At(off)) = self.xref.get(num as usize).copied() else {
            return Ok(None);
        };
        self.stream_body(off as usize, Some(num))
    }

    /// The file's own JPEG, when the image is nothing else.
    pub(super) fn jpeg_of(&mut self, num: u32) -> Result<Option<Vec<u8>>, PdfError> {
        let Some((dict, raw)) = self.raw_stream(num)? else {
            return Ok(None);
        };
        if !dict.get(b"SMask").is_null() || !dict.get(b"Mask").is_null() {
            return Ok(None);
        }
        // Only when the file's own colours are the ones of the page.
        let space = self.resolve(dict.get(b"ColorSpace"))?;
        let plain = matches!(self.space(&space, 0)?, Some(Space::Gray | Space::Rgb));
        if !plain || !dict.get(b"Decode").is_null() {
            return Ok(None);
        }
        match self.unfilter(&dict, raw, MAX_SAMPLES) {
            Ok((d, Some(f))) if is_jpeg(&f) && d.starts_with(&[0xff, 0xd8]) => Ok(Some(d)),
            Err(e @ (PdfError::Cancelled | PdfError::NoMemory)) => Err(e),
            _ => Ok(None),
        }
    }

    /// `None`: a format this reader does not decode, or a damaged image.
    pub(super) fn picture(
        &mut self,
        num: u32,
        tools: &Tools,
        mask: bool,
    ) -> Result<Option<Rc<Pic>>, PdfError> {
        let Some((dict, raw)) = self.raw_stream(num)? else {
            return Ok(None);
        };
        let mut get = |a: &[u8], b: &[u8]| {
            let o = dict.get(a);
            self.resolve(if o.is_null() { dict.get(b) } else { o })
        };
        let w = get(b"Width", b"W")?.uint().unwrap_or(0);
        let h = get(b"Height", b"H")?.uint().unwrap_or(0);
        let stencil = get(b"ImageMask", b"IM")?.is_word(b"true");
        let bits = if stencil {
            1
        } else {
            get(b"BitsPerComponent", b"BPC")?.uint().unwrap_or(8)
        };
        let decode = get(b"Decode", b"D")?;
        let space = get(b"ColorSpace", b"CS")?;
        if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE || w * h > MAX_PIXELS {
            return Ok(None);
        }
        // No format has more than 64 bytes for a pixel: a small image that
        // unpacks to much more is only there to cost time.
        let most = (w * h * 64 + (1 << 20)).min(MAX_SAMPLES);
        let (data, left) = match self.unfilter(&dict, raw, most) {
            Ok(v) => v,
            Err(e @ (PdfError::Cancelled | PdfError::NoMemory)) => return Err(e),
            Err(_) => return Ok(None),
        };
        let from = |i: usize| decode.arr().get(i).and_then(Obj::num);
        let flip = matches!((from(0), from(1)), (Some(a), Some(b)) if a > b);
        let mut pic = Pic {
            w,
            h,
            ..Pic::default()
        };
        if let Some(f) = left {
            if !is_jpeg(&f) {
                return Ok(None);
            }
            let Some(v) = self.jpeg(&data, (w, h), &space, flip, tools)? else {
                return Ok(None);
            };
            (pic.rgb, pic.w, pic.h) = v;
        } else {
            let space = if stencil {
                Space::Gray
            } else {
                match self.space(&space, 0)? {
                    Some(s) => s,
                    None => return Ok(None),
                }
            };
            if !matches!(bits, 1 | 2 | 4 | 8 | 16) {
                return Ok(None);
            }
            pic.rgb = self.samples(&data, (w, h), bits, &space, flip)?;
        }
        if stencil || mask {
            // One byte per pixel: how much is painted.  In a stencil 0 paints.
            let mut a = Vec::new();
            a.try_reserve_exact(pic.w * pic.h)
                .map_err(|_| PdfError::NoMemory)?;
            let px = pic.rgb.chunks_exact(3).map(|p| p[0]);
            a.extend(px.map(|v| if stencil { 255 - v } else { v }));
            pic.alpha = a;
            pic.alpha_size = (pic.w, pic.h);
            pic.rgb = Vec::new();
            return Ok(Some(Rc::new(pic)));
        }
        let under = [&b"SMask"[..], b"Mask"]
            .into_iter()
            .find_map(|k| match dict.get(k) {
                Obj::Ref(n) => Some(*n),
                _ => None,
            });
        if let Some(n) = under {
            // `mask` = true: a mask never has a mask of its own.
            if let Some(m) = self.picture(n, tools, true)? {
                let mut a = Vec::new();
                append(&mut a, &m.alpha)?;
                pic.alpha = a;
                pic.alpha_size = m.alpha_size;
            } else {
                pic.partial = true;
            }
        }
        Ok(Some(Rc::new(pic)))
    }

    /// `None`: damaged, or in colours that are not decoded.
    fn jpeg(
        &mut self,
        data: &[u8],
        (w, h): (usize, usize),
        space: &Obj,
        flip: bool,
        tools: &Tools,
    ) -> Result<Option<Pixels>, PdfError> {
        self.stop()?;
        let ink = match self.space(space, 0)? {
            Some(Space::Ink(1)) => true,
            Some(Space::Palette(_) | Space::Ink(_)) => return Ok(None),
            _ => false,
        };
        // The page paid for the size in the dictionary (whole blocks of 16
        // allowed): a larger file would be work nobody counted.
        let most = w.next_multiple_of(16) * h.next_multiple_of(16);
        let Some((mut rgb, w, h)) = (tools.jpeg)(data, most) else {
            return Ok(None);
        };
        if w == 0 || h == 0 || rgb.len() != w * h * 3 {
            return Ok(None);
        }
        if ink != flip {
            for v in &mut rgb {
                *v = 255 - *v;
            }
        }
        Ok(Some((rgb, w, h)))
    }

    fn space(&mut self, o: &Obj, depth: u32) -> Result<Option<Space>, PdfError> {
        let o = self.resolve(o)?;
        let family = match &o {
            Obj::Arr(a) => match a.first() {
                Some(f) => self.resolve(f)?,
                None => Obj::Null,
            },
            _ => o.clone(),
        };
        let a = o.arr();
        let part = |i: usize| a.get(i).unwrap_or(&Obj::Null);
        Ok(match family.name() {
            b"DeviceGray" | b"CalGray" | b"G" => Some(Space::Gray),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Some(Space::Rgb),
            b"DeviceCMYK" | b"CMYK" => Some(Space::Cmyk),
            b"ICCBased" => match self.resolve(part(1))?.get(b"N").uint() {
                Some(1) => Some(Space::Gray),
                Some(3) => Some(Space::Rgb),
                Some(4) => Some(Space::Cmyk),
                _ => None,
            },
            b"Separation" => Some(Space::Ink(1)),
            b"DeviceN" => {
                let n = self.resolve(part(1))?.arr().len();
                (1..=32).contains(&n).then_some(Space::Ink(n))
            }
            b"Indexed" | b"I" if depth == 0 => {
                let Some(base) = self.space(part(1), 1)? else {
                    return Ok(None);
                };
                let table = match self.resolve(part(3))? {
                    Obj::Str(s) => s,
                    _ => self.stream(part(3))?.map(|(_, d)| d).unwrap_or_default(),
                };
                let colors = table.chunks_exact(base.parts()).take(256);
                Some(Space::Palette(colors.map(|c| base.rgb(c)).collect()))
            }
            _ => None,
        })
    }

    fn samples(
        &mut self,
        data: &[u8],
        (w, h): (usize, usize),
        bits: usize,
        space: &Space,
        flip: bool,
    ) -> Result<Vec<u8>, PdfError> {
        let parts = space.parts();
        let row = (w * parts * bits).div_ceil(8);
        let palette = matches!(space, Space::Palette(_));
        let mut out = Vec::new();
        out.try_reserve_exact(w * h * 3)
            .map_err(|_| PdfError::NoMemory)?;
        let mut pixel = [0u8; 32];
        for y in 0..h {
            if y % 64 == 0 {
                self.stop()?;
            }
            // What the file does not hold stays white.
            let line = data.get((y * row).min(data.len())..).unwrap_or(&[]);
            for x in 0..w {
                let mut short = false;
                for (k, slot) in pixel[..parts].iter_mut().enumerate() {
                    let i = x * parts + k;
                    let byte = line.get(i * bits / 8);
                    short |= byte.is_none();
                    let byte = byte.copied().unwrap_or(0);
                    let s = match bits {
                        8 | 16 => byte,
                        _ => {
                            let max = (1u8 << bits) - 1;
                            let s = byte >> (8 - bits - i * bits % 8) & max;
                            if palette {
                                s
                            } else {
                                s * (255 / max)
                            }
                        }
                    };
                    *slot = if flip && !palette { 255 - s } else { s };
                }
                let rgb = if short {
                    [255; 3]
                } else {
                    space.rgb(&pixel[..parts])
                };
                out.extend_from_slice(&rgb);
            }
        }
        Ok(out)
    }
}

fn is_jpeg(f: &[u8]) -> bool {
    f == b"DCTDecode" || f == b"DCT"
}

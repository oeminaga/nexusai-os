//! C ABI for the `MicroPython` `_html` natives (2026-12-29), used by
//! `gui.Browser` (`micropython_port/gui.py`): pages of `html_page.rs` kept in
//! the kernel behind numbers.
//!
//! At most [`KEPT`] pages; the one not used for the longest time goes first,
//! and all go when the script or its background app ends.  A number is never
//! used again, so a call with an old one is refused (`ValueError`).  As in
//! `pdf_ffi.rs`, whose result slot and `tick` are used here, no Python object
//! is made and no exception raised while Rust frames are on the stack.
//!
//! [`nexusai_html_fetch`] is the only way out: `pdf_fetch::exchange` with the
//! capability `NetworkOut`, and never while patient records are held.  No
//! address, title or text of a page is logged here.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

use spin::Mutex;

use crate::kernel::doc_text::DocError;
use crate::kernel::font_lib::{self, FaceId};
use crate::kernel::html_page::{self, Glyphs, Kind, Page, Raw};
use crate::kernel::pdf_ffi::{bytes, with_tick, Fail};
use crate::kernel::png_dec::{self, Picture};

const KEPT: usize = 4;
/// Pixels of one picture.
const MAX_PICTURE: usize = 16 * 1024 * 1024;
const MAX_PICTURE_BYTES: usize = 8 * 1024 * 1024;

static PAGES: Mutex<Vec<(u32, Page)>> = Mutex::new(Vec::new());
static NEXT: AtomicU32 = AtomicU32::new(1);

// The numbers of the calls, as in `gui.py`.
const OPEN: u32 = 0;
const INFO: u32 = 1;
const WANTED: u32 = 2;
const SHEET: u32 = 3;
const PICTURE: u32 = 4;
const LAYOUT: u32 = 5;
const DRAW: u32 = 6;
const HIT: u32 = 7;
const LINK: u32 = 8;
const ANCHOR: u32 = 9;
const JOIN: u32 = 10;
const CLOSE: u32 = 11;

/// Overwrite and drop all pages.
pub fn drop_all() {
    let old = core::mem::take(&mut *PAGES.lock());
    for (_, mut p) in old {
        p.wipe();
    }
}

fn gone() -> Fail {
    Fail::Bad(String::from("this page is no longer kept"))
}

/// Take page `id` out of the list, so that no lock is held while it is worked
/// on, and put it back as the one used last.
fn with_page(id: u32, f: impl FnOnce(&mut Page) -> Result<i32, Fail>) -> Result<i32, Fail> {
    let mut page = {
        let mut all = PAGES.lock();
        let i = all.iter().position(|p| p.0 == id).ok_or_else(gone)?;
        all.remove(i).1
    };
    let r = f(&mut page);
    // It came out of the list a moment ago: there is room.
    PAGES.lock().push((id, page));
    r
}

fn keep(page: Page) -> Result<i32, Fail> {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let number = i32::try_from(id).map_err(|_| gone())?;
    let old = {
        let mut all = PAGES.lock();
        let old = (all.len() >= KEPT).then(|| all.remove(0));
        all.try_reserve(1)
            .map_err(|_| Fail::Doc(DocError::NoMemory))?;
        all.push((id, page));
        old
    };
    if let Some((_, mut p)) = old {
        p.wipe();
    }
    Ok(number)
}

/// The letters: the font of the user interface, `jetbrains-mono` for code, and
/// the builtin font for what these do not have.
struct Letters {
    text: FaceId,
    mono: FaceId,
}

impl Letters {
    fn new() -> Self {
        Self {
            text: font_lib::ui_face(),
            mono: font_lib::face("jetbrains-mono"),
        }
    }
}

impl Glyphs for Letters {
    fn raw(&mut self, c: char, bold: bool, mono: bool, box_h: i32) -> Raw {
        let face = if mono { self.mono } else { self.text };
        let sizes = [16, 32, 48, 64, 96];
        let h = sizes.into_iter().find(|h| *h >= box_h).unwrap_or(96);
        let found = font_lib::with_strike(face, bold, h as usize, |s| {
            let (strike, real) = s?;
            let g = strike.glyph(u32::from(c))?;
            let (w, h) = (usize::from(g.w), usize::from(g.h));
            let mut r = Raw {
                box_h: i32::from(strike.box_h()),
                ascent: i32::from(strike.ascent()),
                advance: i32::from(g.advance),
                x: i32::from(g.bx),
                y: i32::from(g.by),
                w,
                h,
                alpha: (0..w * h).map(|i| g.alpha(i % w, i / w)).collect(),
            };
            if bold && !real {
                smear(&mut r);
            }
            Some(r)
        });
        found.unwrap_or_else(|| builtin(c, bold, box_h))
    }
}

fn builtin(c: char, bold: bool, box_h: i32) -> Raw {
    let scale = (box_h + 15).div_euclid(16).clamp(1, 6) as usize;
    let g = crate::kernel::font::bitmap(c);
    let (w, h) = (g.width * scale, 16 * scale);
    let alpha = if scale == 1 {
        let bit = |i: usize| g.rows[i / w] >> (i % w) & 1 == 1;
        (0..w * h).map(|i| if bit(i) { 255 } else { 0 }).collect()
    } else {
        crate::kernel::font_smooth::coverage(&g.rows, g.width, 16, scale, 0)
    };
    // Edge Neo stands on row 12, the Unifont characters on row 14.
    let ascent = if c.is_ascii() { 12 } else { 14 };
    let mut r = Raw {
        box_h: h as i32,
        ascent: (ascent * scale) as i32,
        advance: w as i32,
        x: 0,
        y: 0,
        w,
        h,
        alpha,
    };
    if bold {
        smear(&mut r);
    }
    r
}

/// Bold for a font that has none: every stroke a little wider.
fn smear(r: &mut Raw) {
    let by = (r.box_h / 24).max(1) as usize;
    if r.w <= by {
        return;
    }
    for row in r.alpha.chunks_exact_mut(r.w) {
        for x in (0..row.len()).rev() {
            let from = row[x.saturating_sub(by)..=x].iter().max();
            row[x] = from.copied().unwrap_or(0);
        }
    }
}

/// A PNG or JPEG file as pixels.  More than fit into a small part of the free
/// memory are refused, so that a page cannot starve the device.
fn picture(data: &[u8], left: usize, tick: &mut dyn FnMut() -> bool) -> Option<Picture> {
    let free = crate::kernel::resource::report().available / 16;
    let most = left
        .min(MAX_PICTURE)
        .min(usize::try_from(free).unwrap_or(usize::MAX));
    if png_dec::is_png(data) {
        return png_dec::decode(data, most, tick).ok();
    }
    let (rgb, w, h) = crate::kernel::jpeg::decode_whole(data, most).ok()?;
    let mut px = Vec::new();
    px.try_reserve_exact(w * h).ok()?;
    let one =
        |p: &[u8]| 0xFF00_0000 | u32::from(p[0]) << 16 | u32::from(p[1]) << 8 | u32::from(p[2]);
    px.extend(rgb.chunks_exact(3).map(one));
    Some(Picture { w, h, px })
}

/// One call on a page.  `n` = six numbers whose meaning depends on `op`.  The
/// text answer is the note of `_pdf`; 0 and more = done, negative = refused.
///
/// # Safety
/// `data` and `text` valid for their lengths and unchanged during the call,
/// `n` readable for six values.
#[no_mangle]
pub unsafe extern "C" fn nexusai_html_call(
    op: u32,
    id: u32,
    data: *const u8,
    data_len: usize,
    text: *const u8,
    text_len: usize,
    n: *const i32,
    stack_used: usize,
) -> i32 {
    // SAFETY: forwarded caller contract.
    let (data, text, n) = unsafe {
        (
            bytes(data, data_len),
            bytes(text, text_len),
            core::ptr::read_unaligned(n.cast::<[i32; 6]>()),
        )
    };
    let text = core::str::from_utf8(text).unwrap_or("");
    let number = usize::try_from(n[0]).unwrap_or(usize::MAX);
    with_tick(stack_used, |tick, last| {
        let note = &mut last.note;
        match op {
            OPEN => return keep(Page::open(data, text, tick).map_err(Fail::Doc)?),
            JOIN => {
                let (base, rel) = text.split_once('\x1f').unwrap_or(("", text));
                let to = crate::kernel::html_url::join(base, rel);
                let found = i32::from(to.is_some());
                *note = to.unwrap_or_default();
                return Ok(found);
            }
            CLOSE => {
                let mut all = PAGES.lock();
                let old = all.iter().position(|p| p.0 == id).map(|i| all.remove(i));
                drop(all);
                if let Some((_, mut p)) = old {
                    p.wipe();
                }
                return Ok(0);
            }
            _ => {}
        }
        with_page(id, |page| {
            Ok(match op {
                INFO => {
                    *note = format!("{}\x1f{}", page.link_count(), page.title());
                    i32::from(page.cut())
                }
                WANTED => {
                    for w in page.wanted() {
                        let kind = match w.kind {
                            Kind::Sheet => SHEET,
                            Kind::Picture => PICTURE,
                        };
                        let row = format!("{kind}\x1f{}\x1f{}\x1e", w.number, w.address);
                        note.try_reserve(row.len())
                            .map_err(|_| Fail::Doc(DocError::NoMemory))?;
                        note.push_str(&row);
                    }
                    0
                }
                SHEET => {
                    page.set_sheet(number, data).map_err(Fail::Doc)?;
                    0
                }
                // No data = it could not be loaded.
                PICTURE => {
                    let p = picture(data, page.pixels_left(), tick);
                    if tick() {
                        return Err(Fail::Doc(DocError::Cancelled));
                    }
                    let shown = i32::from(p.is_some());
                    page.set_picture(number, p).map_err(Fail::Doc)?;
                    shown
                }
                LAYOUT => {
                    page.layout(n[0], n[1], &mut Letters::new(), tick)
                        .map_err(Fail::Doc)?;
                    page.height()
                }
                DRAW => {
                    let [x, y, w, h, scroll, focus] = n;
                    let (Ok(x), Ok(y)) = (usize::try_from(x), usize::try_from(y)) else {
                        return Err(Fail::Bad(String::from("outside the screen")));
                    };
                    let w = w.clamp(1, html_page::MAX_WIDTH);
                    let focus = u32::try_from(focus).ok();
                    let mut px = page
                        .paint(scroll, w, h, focus, &mut Letters::new(), tick)
                        .map_err(Fail::Doc)?;
                    crate::drivers::vga::write_rows(x, y, w as usize, &px);
                    px.fill(0);
                    core::hint::black_box(&px);
                    i32::from(page.cut())
                }
                // Links count from 1 here; 0 = none.
                HIT => page.hit(n[0], n[1]).map_or(0, |l| l as i32 + 1),
                LINK => {
                    let link = u32::try_from(n[0]).unwrap_or(u32::MAX);
                    let mut areas = page.areas().iter().filter(|a| a.link == link);
                    let first = areas.next().copied();
                    let (y, h) = first.map_or((-1, 0), |a| (a.y, a.h));
                    let to = page.link(link);
                    let there = i32::from(to.is_some());
                    *note = format!("{y}\x1f{h}\x1f{}", to.unwrap_or_default());
                    there
                }
                // Places count from 1 here; 0 = no such section.
                ANCHOR => {
                    let plain = crate::kernel::html_url::decode(text);
                    let at = page.anchor(text);
                    at.or_else(|| page.anchor(&plain?)).map_or(0, |y| y + 1)
                }
                _ => return Err(Fail::Bad(String::from("no such call"))),
            })
        })
    })
}

/// Load the page (`kind` 0), stylesheet (3) or picture (4) at `url`; the bytes
/// are then with `nexusai_pdf_data`.
///
/// # Safety
/// `url` valid for `len` bytes and unchanged during the call.
#[no_mangle]
pub unsafe extern "C" fn nexusai_html_fetch(
    url: *const u8,
    len: usize,
    kind: u32,
    stack_used: usize,
) -> i32 {
    use crate::kernel::pdf_fetch::{exchange, Ask};
    use crate::kernel::sandbox::{check_or_audit, Capability};
    // SAFETY: forwarded caller contract.
    let url = core::str::from_utf8(unsafe { bytes(url, len) }).unwrap_or("");
    with_tick(stack_used, |tick, last| {
        if !check_or_audit(Capability::NetworkOut, "ffi_html_fetch") {
            let why = "this script has no right to use the network";
            return Err(Fail::Net(String::from(why)));
        }
        // An address can carry what an app was just told about a patient.
        if crate::kernel::llm_engine::records_held() {
            let why = "not while patient records are held";
            return Err(Fail::Net(String::from(why)));
        }
        let (accept, max) = match kind {
            SHEET => ("text/css", html_page::MAX_CSS),
            PICTURE => ("image/png, image/jpeg", MAX_PICTURE_BYTES),
            _ => ("text/html", html_page::MAX_HTML),
        };
        let ask = Ask {
            method: b"GET",
            headers: &[("Accept", accept)],
            body: &[],
            max,
            any_status: false,
        };
        last.data = exchange(url, false, &ask, tick).map_err(Fail::Net)?.body;
        Ok(0)
    })
}

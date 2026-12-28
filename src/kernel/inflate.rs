//! Bounded DEFLATE / zlib decompressor (2026-12-28), pure leaf.
//!
//! Written for `pdf_text.rs`: a PDF is untrusted input, so the output size is
//! capped by the caller, every read is checked, memory comes from
//! `try_reserve` (a full heap is an error, not a kernel panic), and `tick` is
//! asked regularly so that Ctrl-C ends a hostile stream.
//! Host tests: `tests/pdf_text_tests.rs`.

use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InflateError {
    /// Not a DEFLATE stream, or damaged.
    Corrupt,
    /// The output would pass the caller's cap.
    TooBig,
    NoMemory,
    Cancelled,
}

const TICK_EVERY: usize = 64 * 1024;

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    n: u32,
}

impl Bits<'_> {
    fn take(&mut self, want: u32) -> Result<u32, InflateError> {
        while self.n < want {
            let b = *self.data.get(self.pos).ok_or(InflateError::Corrupt)?;
            self.pos += 1;
            self.acc |= u32::from(b) << self.n;
            self.n += 8;
        }
        let v = self.acc & ((1u32 << want) - 1);
        self.acc >>= want;
        self.n -= want;
        Ok(v)
    }
}

/// Canonical Huffman code: how many codes per length, and the symbols in order.
struct Huffman {
    count: [u16; 16],
    symbol: [u16; 288],
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, InflateError> {
        let mut h = Self {
            count: [0; 16],
            symbol: [0; 288],
        };
        for &l in lengths {
            h.count[usize::from(l)] += 1;
        }
        h.count[0] = 0;
        let mut left = 1i32;
        for c in &h.count[1..] {
            left = (left << 1) - i32::from(*c);
            if left < 0 {
                return Err(InflateError::Corrupt);
            }
        }
        let mut offs = [0u16; 16];
        for i in 1..15 {
            offs[i + 1] = offs[i] + h.count[i];
        }
        for (s, &l) in (0u16..).zip(lengths) {
            if l != 0 {
                let o = &mut offs[usize::from(l)];
                h.symbol[usize::from(*o)] = s;
                *o += 1;
            }
        }
        Ok(h)
    }

    fn decode(&self, b: &mut Bits<'_>) -> Result<usize, InflateError> {
        let (mut code, mut first, mut index) = (0u32, 0u32, 0u32);
        for c in &self.count[1..] {
            code |= b.take(1)?;
            let c = u32::from(*c);
            // `code` is never below `first`: both double, and a smaller one returned.
            if code < first + c {
                return Ok(usize::from(self.symbol[(index + code - first) as usize]));
            }
            index += c;
            first = (first + c) << 1;
            code <<= 1;
        }
        Err(InflateError::Corrupt)
    }
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131,
    163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];
const CODE_ORDER: [usize; 19] = [
    16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
];

struct Out<'t> {
    buf: Vec<u8>,
    cap: usize,
    next_tick: usize,
    tick: &'t mut dyn FnMut() -> bool,
}

impl Out<'_> {
    /// Room for `n` more bytes, within the cap.
    fn room(&mut self, n: usize) -> Result<(), InflateError> {
        let len = self.buf.len();
        if n > self.cap - len {
            return Err(InflateError::TooBig);
        }
        if self.buf.capacity() - len < n {
            // Doubling, but never past the cap.
            let more = n.max(len).max(4096).min(self.cap - len);
            self.buf
                .try_reserve_exact(more)
                .map_err(|_| InflateError::NoMemory)?;
        }
        if len >= self.next_tick {
            self.next_tick = len + TICK_EVERY;
            if (self.tick)() {
                return Err(InflateError::Cancelled);
            }
        }
        Ok(())
    }
}

/// Decompress a zlib stream (`78 9c ..`).  The checksum at the end is not
/// judged: PDF writers get it wrong, and it protects nobody from a forger.
pub fn zlib(
    data: &[u8],
    cap: usize,
    tick: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, InflateError> {
    let [cmf, flg, body @ ..] = data else {
        return Err(InflateError::Corrupt);
    };
    let head = u32::from(*cmf) * 256 + u32::from(*flg);
    if cmf & 0x0f != 8 || flg & 0x20 != 0 || head % 31 != 0 {
        return Err(InflateError::Corrupt);
    }
    raw(body, cap, tick)
}

/// Decompress a bare DEFLATE stream.
pub fn raw(
    data: &[u8],
    cap: usize,
    tick: &mut dyn FnMut() -> bool,
) -> Result<Vec<u8>, InflateError> {
    let mut b = Bits {
        data,
        pos: 0,
        acc: 0,
        n: 0,
    };
    let mut out = Out {
        buf: Vec::new(),
        cap,
        next_tick: TICK_EVERY,
        tick,
    };
    let mut blocks = 0u32;
    loop {
        // Empty blocks make no output, so they are counted for the tick.
        blocks += 1;
        if blocks.is_multiple_of(1024) && (out.tick)() {
            return Err(InflateError::Cancelled);
        }
        let last = b.take(1)? == 1;
        match b.take(2)? {
            0 => stored(&mut b, &mut out)?,
            1 => {
                let mut l = [8u8; 288];
                l[144..256].fill(9);
                l[256..280].fill(7);
                codes(
                    &mut b,
                    &mut out,
                    &Huffman::new(&l)?,
                    &Huffman::new(&[5; 30])?,
                )?;
            }
            2 => {
                let (lit, dist) = dynamic(&mut b)?;
                codes(&mut b, &mut out, &lit, &dist)?;
            }
            _ => return Err(InflateError::Corrupt),
        }
        if last {
            return Ok(out.buf);
        }
    }
}

fn stored(b: &mut Bits<'_>, out: &mut Out<'_>) -> Result<(), InflateError> {
    b.acc = 0;
    b.n = 0;
    let head = b.data.get(b.pos..b.pos + 4).ok_or(InflateError::Corrupt)?;
    let len = u16::from_le_bytes([head[0], head[1]]);
    if len != !u16::from_le_bytes([head[2], head[3]]) {
        return Err(InflateError::Corrupt);
    }
    let start = b.pos + 4;
    let end = start + usize::from(len);
    let src = b.data.get(start..end).ok_or(InflateError::Corrupt)?;
    out.room(src.len())?;
    out.buf.extend_from_slice(src);
    b.pos = end;
    Ok(())
}

fn dynamic(b: &mut Bits<'_>) -> Result<(Huffman, Huffman), InflateError> {
    let nlen = b.take(5)? as usize + 257;
    let ndist = b.take(5)? as usize + 1;
    let ncode = b.take(4)? as usize + 4;
    if nlen > 286 || ndist > 30 {
        return Err(InflateError::Corrupt);
    }
    let mut lengths = [0u8; 320];
    for &i in &CODE_ORDER[..ncode] {
        lengths[i] = b.take(3)?.to_le_bytes()[0];
    }
    let h = Huffman::new(&lengths[..19])?;
    lengths = [0u8; 320];
    let total = nlen + ndist;
    let mut i = 0;
    while i < total {
        let sym = h.decode(b)?;
        let (value, repeat) = match sym {
            0..=15 => (sym.to_le_bytes()[0], 1),
            16 => {
                let prev = *lengths[..i].last().ok_or(InflateError::Corrupt)?;
                (prev, 3 + b.take(2)? as usize)
            }
            17 => (0, 3 + b.take(3)? as usize),
            _ => (0, 11 + b.take(7)? as usize),
        };
        if i + repeat > total {
            return Err(InflateError::Corrupt);
        }
        lengths[i..i + repeat].fill(value);
        i += repeat;
    }
    Ok((
        Huffman::new(&lengths[..nlen])?,
        Huffman::new(&lengths[nlen..total])?,
    ))
}

fn codes(
    b: &mut Bits<'_>,
    out: &mut Out<'_>,
    lit: &Huffman,
    dist: &Huffman,
) -> Result<(), InflateError> {
    loop {
        let sym = lit.decode(b)?;
        if sym < 256 {
            out.room(1)?;
            out.buf.push(sym.to_le_bytes()[0]);
            continue;
        }
        if sym == 256 {
            return Ok(());
        }
        let i = sym - 257;
        let base = *LEN_BASE.get(i).ok_or(InflateError::Corrupt)?;
        let len = usize::from(base) + b.take(u32::from(LEN_EXTRA[i]))? as usize;
        let d = dist.decode(b)?;
        let base = *DIST_BASE.get(d).ok_or(InflateError::Corrupt)?;
        let back = usize::from(base) + b.take(u32::from(DIST_EXTRA[d]))? as usize;
        let from = out
            .buf
            .len()
            .checked_sub(back)
            .ok_or(InflateError::Corrupt)?;
        out.room(len)?;
        for k in from..from + len {
            let v = out.buf[k];
            out.buf.push(v);
        }
    }
}

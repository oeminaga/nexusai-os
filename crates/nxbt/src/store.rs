//! The saved bonds as text: one line per peer, closed by `end` so a file
//! cut short is refused whole (never half a bond list).
//!
//! `nxbt-bonds 1` / `<kind> <addr> <ltk> <irk> <auth>` ... / `end`, hex in
//! wire order.  The file holds link keys: the kernel keeps it unreadable to
//! operators and scripts.

use crate::{Addr, Bond};

pub const HEADER: &str = "nxbt-bonds 1";
/// Bytes one bond line takes, with its newline.
pub const LINE_MAX: usize = 2 + 13 + 33 + 33 + 2;

fn hex(b: &[u8], out: &mut [u8], at: &mut usize) -> bool {
    const H: &[u8; 16] = b"0123456789abcdef";
    if *at + 2 * b.len() > out.len() {
        return false;
    }
    for &v in b {
        out[*at] = H[(v >> 4) as usize];
        out[*at + 1] = H[(v & 15) as usize];
        *at += 2;
    }
    true
}

fn put(s: &[u8], out: &mut [u8], at: &mut usize) -> bool {
    if *at + s.len() > out.len() {
        return false;
    }
    out[*at..*at + s.len()].copy_from_slice(s);
    *at += s.len();
    true
}

/// Write the whole file; the length, or `None` when `out` is too small.
pub fn serialize(bonds: &[Bond], out: &mut [u8]) -> Option<usize> {
    let mut at = 0;
    let mut ok = put(HEADER.as_bytes(), out, &mut at) && put(b"\n", out, &mut at);
    for b in bonds {
        ok = ok
            && put(&[b'0' + (b.addr.kind & 1), b' '], out, &mut at)
            && hex(&b.addr.bytes, out, &mut at)
            && put(b" ", out, &mut at)
            && hex(&b.ltk, out, &mut at)
            && put(b" ", out, &mut at)
            && hex(&b.irk, out, &mut at)
            && put(&[b' ', b'0' + b.authenticated as u8, b'\n'], out, &mut at);
    }
    (ok && put(b"end\n", out, &mut at)).then_some(at)
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let s = s.as_bytes();
    if s.len() != 2 * N {
        return None;
    }
    let d = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut o = [0u8; N];
    for i in 0..N {
        o[i] = d(s[2 * i])? << 4 | d(s[2 * i + 1])?;
    }
    Some(o)
}

/// Read the file, handing each bond to `each`.  `None` = not a whole,
/// well-formed file (nothing in it is to be trusted; bonds already handed
/// over must be dropped by the caller).
pub fn parse(text: &str, mut each: impl FnMut(Bond)) -> Option<usize> {
    let mut lines = text.lines();
    if lines.next()? != HEADER {
        return None;
    }
    for (n, line) in lines.enumerate() {
        if line == "end" {
            return Some(n);
        }
        let mut f = line.split(' ');
        let kind = match f.next()? {
            "0" => 0,
            "1" => 1,
            _ => return None,
        };
        let addr = Addr::new(kind, unhex(f.next()?)?);
        let ltk = unhex(f.next()?)?;
        let irk = unhex(f.next()?)?;
        let authenticated = match f.next()? {
            "0" => false,
            "1" => true,
            _ => return None,
        };
        if f.next().is_some() {
            return None;
        }
        each(Bond {
            addr,
            ltk,
            irk,
            authenticated,
        });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    extern crate std;
    use std::vec::Vec;

    #[test]
    fn round_trip_and_cut_short() {
        let a = Bond {
            addr: Addr::new(1, [1, 2, 3, 4, 5, 0xC6]),
            ltk: [0xAB; 16],
            irk: [7; 16],
            authenticated: true,
        };
        let b = Bond {
            addr: Addr::new(0, [9; 6]),
            ltk: [1; 16],
            irk: [0; 16],
            authenticated: false,
        };
        let mut buf = [0u8; 400];
        let n = serialize(&[a, b], &mut buf).unwrap();
        assert!(n <= HEADER.len() + 1 + 2 * LINE_MAX + 4);
        let text = core::str::from_utf8(&buf[..n]).unwrap();
        let mut got = Vec::new();
        assert_eq!(parse(text, |x| got.push(x)), Some(2));
        assert_eq!(got, [a, b]);
        // Every shorter file is refused.
        for cut in 0..n - 1 {
            assert_eq!(parse(&text[..cut], |_| {}), None, "cut {cut}");
        }
        assert_eq!(parse(&text.replace("ab", "AB"), |_| {}), None);
        assert_eq!(serialize(&[a], &mut [0u8; 40]), None);
        let mut e = [0u8; 32];
        let n = serialize(&[], &mut e).unwrap();
        assert_eq!(
            parse(core::str::from_utf8(&e[..n]).unwrap(), |_| {}),
            Some(0)
        );
    }
}

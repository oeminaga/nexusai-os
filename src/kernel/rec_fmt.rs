//! Flat record format between the kernel and the device Python shims
//! (2026-12-12): what `_medchan.proto()` returns for decoded medical
//! messages.  Pure leaf, host-tested.
//!
//! A reply is a list of records; a record is a list of `key=value` fields.
//! Fields are separated by US (0x1F), records by RS (0x1E).  No escaping is
//! needed because a value can never hold a control character: `field`
//! replaces every one (C0, DEL and the C1 range) with a space, and bytes
//! that are not UTF-8 become `?`.  That is also the display rule of the
//! console views (`hl7_msg::Txt::show`), so a script that prints a value
//! cannot drive a terminal with it.  The Python side is
//! `micropython_port/medchan.py: records()`.

use alloc::vec::Vec;
use core::fmt::Write as _;

/// Field separator (ASCII unit separator).
pub const FS: u8 = 0x1F;
/// Record separator (ASCII record separator).
pub const RS: u8 = 0x1E;

/// Start a record of type `kind` (its first field is `t=<kind>`).
pub fn begin(out: &mut Vec<u8>, kind: &str) {
    if !out.is_empty() {
        out.push(RS);
    }
    out.extend_from_slice(b"t=");
    push_clean(out, kind);
}

fn push_clean(out: &mut Vec<u8>, s: &str) {
    let mut buf = [0u8; 4];
    for c in s.chars() {
        let c = if c.is_control() { ' ' } else { c };
        out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    }
}

/// Add `key=value` to the record begun last.  `key` is a kernel literal.
pub fn field(out: &mut Vec<u8>, key: &str, value: &str) {
    out.push(FS);
    out.extend_from_slice(key.as_bytes());
    out.push(b'=');
    push_clean(out, value);
}

/// As `field`, for bytes a peer sent: not UTF-8 gives `?`.
pub fn field_bytes(out: &mut Vec<u8>, key: &str, value: &[u8]) {
    field(out, key, core::str::from_utf8(value).unwrap_or("?"));
}

pub fn field_num(out: &mut Vec<u8>, key: &str, value: i64) {
    let mut s = alloc::string::String::new();
    let _ = write!(s, "{value}");
    field(out, key, &s);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_fields_are_separated_and_values_cannot_break_out() {
        let mut out = Vec::new();
        begin(&mut out, "a");
        field(&mut out, "k", "v=1");
        field_num(&mut out, "n", -7);
        begin(&mut out, "b");
        // A value carrying the separators, an escape and a C1 control.
        field(&mut out, "x", "p\u{1f}q\u{1e}r\u{1b}[2J\u{9b}s");
        field_bytes(&mut out, "raw", &[0xFF, 0xFE]);
        field_bytes(&mut out, "name", "Müller".as_bytes());
        let recs: Vec<&[u8]> = out.split(|b| *b == RS).collect();
        assert_eq!(recs.len(), 2);
        let a: Vec<&[u8]> = recs[0].split(|b| *b == FS).collect();
        assert_eq!(a, [&b"t=a"[..], b"k=v=1", b"n=-7"]);
        let b: Vec<&[u8]> = recs[1].split(|b| *b == FS).collect();
        assert_eq!(b.len(), 4);
        assert_eq!(b[1], "x=p q r [2J s".as_bytes());
        assert_eq!(b[2], b"raw=?");
        assert_eq!(b[3], "name=Müller".as_bytes());
        assert!(core::str::from_utf8(&out).is_ok());
    }
}

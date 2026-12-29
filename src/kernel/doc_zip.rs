//! The files inside a zip file: child of `doc_text.rs` (2026-12-29).
//! Only what Word and `PowerPoint` write: stored and deflated entries, found
//! by the directory at the end.  Zip64 and encrypted entries are refused.

use alloc::vec::Vec;

use super::super::inflate;
use super::super::png_enc::crc32;
use super::{push, DocError};

const MAX_ENTRIES: usize = 10_000;
/// Largest unpacked entry.
const MAX_ENTRY: usize = 32 * 1024 * 1024;

pub struct Entry<'a> {
    pub name: &'a [u8],
    pub size: usize,
    packed: usize,
    crc: u32,
    method: usize,
    at: usize,
}

pub struct Zip<'a> {
    data: &'a [u8],
    pub entries: Vec<Entry<'a>>,
}

fn number(d: &[u8], at: usize, bytes: usize) -> Result<usize, DocError> {
    let end = at.checked_add(bytes).ok_or(DocError::Damaged)?;
    let b = d.get(at..end).ok_or(DocError::Damaged)?;
    Ok(b.iter().rev().fold(0, |n, b| n << 8 | usize::from(*b)))
}

fn slice(d: &[u8], at: usize, len: usize) -> Result<&[u8], DocError> {
    let end = at.checked_add(len).ok_or(DocError::Damaged)?;
    d.get(at..end).ok_or(DocError::Damaged)
}

impl<'a> Zip<'a> {
    pub fn open(data: &'a [u8]) -> Result<Self, DocError> {
        // The directory's own record is last, before a comment of at most 64 KiB.
        let from = data.len().saturating_sub(22 + 0xffff);
        let end = data[from..]
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .ok_or(DocError::Damaged)?
            + from;
        let count = number(data, end + 10, 2)?;
        let mut at = number(data, end + 16, 4)?;
        if count == 0xffff || at == 0xffff_ffff || count > MAX_ENTRIES {
            return Err(DocError::TooBig);
        }
        let mut entries = Vec::new();
        for _ in 0..count {
            if slice(data, at, 4)? != b"PK\x01\x02" {
                return Err(DocError::Damaged);
            }
            if number(data, at + 8, 2)? & 1 != 0 {
                return Err(DocError::OldFormat);
            }
            let name = number(data, at + 28, 2)?;
            let rest = number(data, at + 30, 2)? + number(data, at + 32, 2)?;
            let entry = Entry {
                name: slice(data, at + 46, name)?,
                method: number(data, at + 10, 2)?,
                crc: u32::try_from(number(data, at + 16, 4)?).unwrap_or(0),
                packed: number(data, at + 20, 4)?,
                size: number(data, at + 24, 4)?,
                at: number(data, at + 42, 4)?,
            };
            push(&mut entries, entry)?;
            at += 46 + name + rest;
        }
        Ok(Self { data, entries })
    }

    /// The unpacked file `name`; `None` when there is none.
    pub fn read(
        &self,
        name: &str,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<u8>>, DocError> {
        let same = |e: &Entry<'_>| e.name.eq_ignore_ascii_case(name.as_bytes());
        match self.entries.iter().position(same) {
            Some(i) => self.read_at(i, tick).map(Some),
            None => Ok(None),
        }
    }

    pub fn read_at(
        &self,
        index: usize,
        tick: &mut dyn FnMut() -> bool,
    ) -> Result<Vec<u8>, DocError> {
        let e = self.entries.get(index).ok_or(DocError::NoSuchPart)?;
        if e.size > MAX_ENTRY {
            return Err(DocError::TooBig);
        }
        if slice(self.data, e.at, 4)? != b"PK\x03\x04" {
            return Err(DocError::Damaged);
        }
        let skip = 30 + number(self.data, e.at + 26, 2)? + number(self.data, e.at + 28, 2)?;
        let packed = slice(self.data, e.at + skip, e.packed)?;
        let out = match e.method {
            0 => {
                let mut v = Vec::new();
                v.try_reserve_exact(packed.len())
                    .map_err(|_| DocError::NoMemory)?;
                v.extend_from_slice(packed);
                v
            }
            // More than the size it claims is refused while it unpacks.
            8 => match inflate::raw(packed, e.size, tick) {
                Err(inflate::InflateError::TooBig) => return Err(DocError::Damaged),
                other => other?,
            },
            _ => return Err(DocError::TooBig),
        };
        if out.len() != e.size || crc32(&out) != e.crc {
            return Err(DocError::Damaged);
        }
        Ok(out)
    }
}

//! Whisper (GPT-2 byte-level BPE) token decoding for speech-to-text
//! (2026-12-01) — pure leaf, host-tested in `tests/stt_tests.rs`. Only decode
//! is needed: the prompt is fixed special-token ids, so no BPE merges ship.

use alloc::string::String;
use alloc::vec::Vec;

use super::stt_pack_header::{SttPackError, SttPackHeader};

/// Special ids of the English-only Whisper vocabulary (51864 entries).
pub const EOT: u32 = 50256;
pub const SOT: u32 = 50257;
pub const NO_TIMESTAMPS: u32 = 50362;
pub const TIMESTAMP_BEGIN: u32 = 50363;

pub struct SttVocab<'a> {
    blob: &'a [u8],
    /// Start of each token's text inside `blob` (`n_vocab + 1` entries).
    starts: Vec<u32>,
    /// GPT-2 byte-to-unicode inverse: code point (< 324) -> byte.
    inv: [u8; 324],
}

impl<'a> SttVocab<'a> {
    pub fn from_pack(b: &'a [u8], h: &SttPackHeader) -> Result<Self, SttPackError> {
        let blob = &b[h.vocab_offset as usize..(h.vocab_offset + h.vocab_bytes) as usize];
        let mut starts = Vec::with_capacity(h.n_vocab as usize + 1);
        let mut pos = 0usize;
        for _ in 0..h.n_vocab {
            if pos + 2 > blob.len() {
                return Err(SttPackError::BadField);
            }
            let len = usize::from(u16::from_le_bytes([blob[pos], blob[pos + 1]]));
            pos += 2;
            if pos + len > blob.len() || core::str::from_utf8(&blob[pos..pos + len]).is_err() {
                return Err(SttPackError::BadField);
            }
            starts.push(pos as u32);
            pos += len;
        }
        starts.push(pos as u32 + 2); // sentinel: end of last text + its prefix
        let mut inv = [0u8; 324];
        let mut extra = 0u32;
        for byte in 0u32..256 {
            let printable = (33..=126).contains(&byte)
                || (161..=172).contains(&byte)
                || (174..=255).contains(&byte);
            let cp = if printable {
                byte
            } else {
                extra += 1;
                255 + extra
            };
            inv[cp as usize] = byte as u8;
        }
        Ok(Self { blob, starts, inv })
    }

    fn text(&self, id: u32) -> &'a str {
        let s = self.starts[id as usize] as usize;
        let e = self.starts[id as usize + 1] as usize - 2;
        // Validated in from_pack.
        core::str::from_utf8(&self.blob[s..e]).unwrap_or("")
    }

    /// Append the text of `ids` to `out`. Special ids (>= `EOT`) and ids
    /// outside the vocabulary are skipped; byte sequences that are not valid
    /// UTF-8 become U+FFFD.
    pub fn decode(&self, ids: &[u32], out: &mut String) {
        let n = (self.starts.len() - 1) as u32;
        let mut bytes = Vec::new();
        for &id in ids {
            if id >= EOT || id >= n {
                continue;
            }
            for ch in self.text(id).chars() {
                let cp = ch as u32;
                if (cp as usize) < self.inv.len() {
                    bytes.push(self.inv[cp as usize]);
                }
            }
        }
        out.push_str(&String::from_utf8_lossy(&bytes));
    }
}

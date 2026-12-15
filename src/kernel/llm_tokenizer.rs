//! Hand-coded HF-BPE tokenizer primitives for Llama 3.2 and Qwen 2.5.
//!
//! No regex engine. Categorises codepoints into {Letter, Digit, Whitespace, Other}
//! via a small block table, applies the union of the two models'
//! pre-tokenizer rules, then byte-level BPE with the GPT-2 byte->unicode mapping.
//!
//! Leaf module: no kernel imports. `#[path]`-mountable by host tests.

#![allow(dead_code)]

extern crate alloc;

use alloc::vec::Vec;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Cat {
    Letter,
    Digit,
    Whitespace,
    Other,
}

// -------------------------------------------------------------------------
// Task 11: Unicode category tables.
// -------------------------------------------------------------------------

/// Major Unicode blocks classified as Letter for our 2 target models.
/// Sourced from Unicode 15: Latin (basic + ext), Greek, Cyrillic, Armenian,
/// Hebrew, Arabic, Devanagari, ... CJK Unified, Hangul, Hiragana, Katakana, etc.
const LETTER_BLOCKS: &[(u32, u32)] = &[
    (0x0041, 0x005A),   // A-Z
    (0x0061, 0x007A),   // a-z
    (0x00C0, 0x00FF),   // Latin-1 supplement letters
    (0x0100, 0x024F),   // Latin Extended A/B
    (0x0370, 0x03FF),   // Greek
    (0x0400, 0x04FF),   // Cyrillic
    (0x0530, 0x058F),   // Armenian
    (0x0590, 0x05FF),   // Hebrew
    (0x0600, 0x06FF),   // Arabic
    (0x0900, 0x097F),   // Devanagari
    (0x3040, 0x309F),   // Hiragana
    (0x30A0, 0x30FF),   // Katakana
    (0x3400, 0x4DBF),   // CJK Unified Ideographs Extension A
    (0x4E00, 0x9FFF),   // CJK Unified Ideographs
    (0xAC00, 0xD7AF),   // Hangul Syllables
    (0xF900, 0xFAFF),   // CJK Compatibility Ideographs
    (0x20000, 0x2A6DF), // CJK Extension B
];

const DIGIT_BLOCKS: &[(u32, u32)] = &[
    (0x0030, 0x0039), // 0-9
    (0x0660, 0x0669), // Arabic-Indic digits
    (0x06F0, 0x06F9), // Extended Arabic-Indic digits
    (0x0966, 0x096F), // Devanagari digits
    (0xFF10, 0xFF19), // Fullwidth digits
];

const WS_BLOCKS: &[(u32, u32)] = &[
    (0x0009, 0x000D), // tab, lf, vt, ff, cr
    (0x0020, 0x0020), // space
    (0x00A0, 0x00A0), // nbsp
    (0x2000, 0x200A), // various spaces
    (0x2028, 0x2029), // line/para sep
    (0x202F, 0x202F),
    (0x205F, 0x205F),
    (0x3000, 0x3000), // ideographic space
];

#[inline]
fn cp_in(cp: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(lo, hi)| cp >= lo && cp <= hi)
}

#[inline]
pub fn codepoint_category(c: char) -> Cat {
    let cp = c as u32;
    if cp_in(cp, WS_BLOCKS) {
        return Cat::Whitespace;
    }
    if cp_in(cp, DIGIT_BLOCKS) {
        return Cat::Digit;
    }
    if cp_in(cp, LETTER_BLOCKS) {
        return Cat::Letter;
    }
    Cat::Other
}

/// CJK / Hangul / Kana letter blocks. HF's pre-tokenizer in practice does
/// *not* let a Latin letter run cross into a CJK letter (and vice-versa),
/// because the upstream regex is followed by a byte-level model that re-splits
/// any non-ASCII run. We approximate that boundary here by treating CJK as a
/// separate sub-class so the splitter emits `["你好", "world"]` not `["你好world"]`.
const CJK_LIKE_BLOCKS: &[(u32, u32)] = &[
    (0x3040, 0x309F),   // Hiragana
    (0x30A0, 0x30FF),   // Katakana
    (0x3400, 0x4DBF),   // CJK Unified Ideographs Extension A
    (0x4E00, 0x9FFF),   // CJK Unified Ideographs
    (0xAC00, 0xD7AF),   // Hangul Syllables
    (0xF900, 0xFAFF),   // CJK Compatibility Ideographs
    (0x20000, 0x2A6DF), // CJK Extension B
];

#[inline]
fn is_cjk_letter(c: char) -> bool {
    cp_in(c as u32, CJK_LIKE_BLOCKS)
}

// -------------------------------------------------------------------------
// Task 12: HF-BPE pre-tokenizer splitter.
// -------------------------------------------------------------------------

/// Iterator over the union pre-tokenization rule used by Llama 3.2 + Qwen 2.5.
///
/// Rules in priority order (approximate to HF regex):
///   1. After `'`: `(?i:s|d|m|t|ll|ve|re)` (English contractions).
///   2. `[^\r\n\p{L}\p{N}]?\p{L}+` -- optional non-letter/digit + letter run.
///   3. `\p{N}{1,3}` -- 1-3 digits.
///   4. ` ?[^\s\p{L}\p{N}]+[\r\n]*` -- punctuation runs, optionally space-prefixed.
///   5. `\s*[\r\n]+` -- newline runs.
///   6. `\s+(?!\S)` -- trailing whitespace.
///   7. `\s+` -- fallback whitespace.
pub fn pre_tokenize_chunks(input: &str) -> impl Iterator<Item = &str> {
    PreTokenIter { src: input, pos: 0 }
}

struct PreTokenIter<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Iterator for PreTokenIter<'a> {
    type Item = &'a str;
    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.src.as_bytes();
        if self.pos >= bytes.len() {
            return None;
        }
        let start = self.pos;

        // Rule 1: contractions after a literal `'`.
        if bytes[self.pos] == b'\'' {
            let rest = &bytes[self.pos + 1..];
            for cand in &[b"ll" as &[u8], b"ve", b"re"] {
                if rest.len() >= 2 && rest[..2].eq_ignore_ascii_case(cand) {
                    self.pos += 1 + 2;
                    return Some(&self.src[start..self.pos]);
                }
            }
            if !rest.is_empty() && b"sdmt".contains(&rest[0].to_ascii_lowercase()) {
                self.pos += 2;
                return Some(&self.src[start..self.pos]);
            }
        }

        let (c0, w0) = next_char(bytes, self.pos);
        let cat0 = codepoint_category(c0);

        // Rule 2 (letter run, no leading prefix): cat0 is already Letter.
        // HF in practice does not let Latin letters and CJK letters share a
        // chunk (the byte-level BPE re-splits any non-ASCII run anyway), so we
        // close the run as soon as the script class flips.
        if cat0 == Cat::Letter {
            let cjk0 = is_cjk_letter(c0);
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if codepoint_category(c) == Cat::Letter && is_cjk_letter(c) == cjk0 {
                    self.pos += w;
                } else {
                    break;
                }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Rule 3: digit run, 1..=3.
        if cat0 == Cat::Digit {
            let mut count = 0;
            while count < 3 {
                if let Some((c, w)) = peek_char(bytes, self.pos) {
                    if codepoint_category(c) == Cat::Digit {
                        self.pos += w;
                        count += 1;
                    } else {
                        break;
                    }
                } else {
                    break;
                }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Rule 5 (newline run, eagerly): pure CR/LF input with no preceding space.
        if c0 == '\n' || c0 == '\r' {
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if c == '\n' || c == '\r' {
                    self.pos += w;
                } else {
                    break;
                }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Whitespace prefix branch covers Rule 2 (` word`), Rule 5 (`  \n\n`),
        // Rule 6 (trailing whitespace), and the optional-space part of Rule 4.
        if cat0 == Cat::Whitespace {
            // Look ahead past leading whitespace (without committing) to see what
            // comes next. HF's rule 2 attaches *one* preceding non-letter/digit char
            // to a letter run, so e.g. "  world" -> ["  ", " world"] -- earlier
            // spaces stay together, the final space joins the word.
            let mut ws_end = self.pos;
            while let Some((c, w)) = peek_char(bytes, ws_end) {
                if codepoint_category(c) == Cat::Whitespace && c != '\n' && c != '\r' {
                    ws_end += w;
                } else {
                    break;
                }
            }
            // What follows the whitespace run?
            let next = peek_char(bytes, ws_end);
            match next {
                Some((c, _)) if c == '\n' || c == '\r' => {
                    // Rule 5: `\s*[\r\n]+` -- absorb the leading ws then the newlines.
                    self.pos = ws_end;
                    while let Some((c2, w2)) = peek_char(bytes, self.pos) {
                        if c2 == '\n' || c2 == '\r' {
                            self.pos += w2;
                        } else {
                            break;
                        }
                    }
                    return Some(&self.src[start..self.pos]);
                }
                Some((c, _)) if codepoint_category(c) == Cat::Letter => {
                    // Rule 2: emit ws up to the *last* whitespace, then merge that
                    // one whitespace into the letter chunk.  i.e. if ws_end - start
                    // > w0, we emit [start..ws_end - last_ws_w) as a pure whitespace
                    // run *first*, and on the next iteration produce the
                    // " letters" chunk.
                    let last_w = last_ws_width(bytes, self.pos, ws_end);
                    if ws_end - self.pos > last_w {
                        // Emit the all-but-last-ws chunk now.
                        self.pos = ws_end - last_w;
                        return Some(&self.src[start..self.pos]);
                    }
                    // Single whitespace + letter run: emit " word".
                    self.pos = ws_end;
                    // Pin the script class of the *first* letter so we don't
                    // mix Latin and CJK in one chunk.
                    let cjk_first = match peek_char(bytes, self.pos) {
                        Some((c2, _)) => is_cjk_letter(c2),
                        None => false,
                    };
                    while let Some((c2, w2)) = peek_char(bytes, self.pos) {
                        if codepoint_category(c2) == Cat::Letter && is_cjk_letter(c2) == cjk_first {
                            self.pos += w2;
                        } else {
                            break;
                        }
                    }
                    return Some(&self.src[start..self.pos]);
                }
                Some((c, _)) if codepoint_category(c) == Cat::Digit => {
                    // Same prefix-attach trick for digits.
                    let last_w = last_ws_width(bytes, self.pos, ws_end);
                    if ws_end - self.pos > last_w {
                        self.pos = ws_end - last_w;
                        return Some(&self.src[start..self.pos]);
                    }
                    self.pos = ws_end;
                    let mut count = 0;
                    while count < 3 {
                        if let Some((c2, w2)) = peek_char(bytes, self.pos) {
                            if codepoint_category(c2) == Cat::Digit {
                                self.pos += w2;
                                count += 1;
                            } else {
                                break;
                            }
                        } else {
                            break;
                        }
                    }
                    return Some(&self.src[start..self.pos]);
                }
                Some((c, _)) if codepoint_category(c) == Cat::Other => {
                    // Rule 4: ` ?[^\s\p{L}\p{N}]+[\r\n]*` -- one leading space
                    // attaches to a punctuation run.
                    let last_w = last_ws_width(bytes, self.pos, ws_end);
                    if ws_end - self.pos > last_w {
                        self.pos = ws_end - last_w;
                        return Some(&self.src[start..self.pos]);
                    }
                    self.pos = ws_end;
                    while let Some((c2, w2)) = peek_char(bytes, self.pos) {
                        let cc = codepoint_category(c2);
                        if cc == Cat::Other && c2 != '\n' && c2 != '\r' {
                            self.pos += w2;
                        } else {
                            break;
                        }
                    }
                    while let Some((c2, w2)) = peek_char(bytes, self.pos) {
                        if c2 == '\n' || c2 == '\r' {
                            self.pos += w2;
                        } else {
                            break;
                        }
                    }
                    return Some(&self.src[start..self.pos]);
                }
                None => {
                    // Rule 6: trailing whitespace -- emit it all as one chunk.
                    self.pos = ws_end;
                    return Some(&self.src[start..self.pos]);
                }
                _ => {
                    // Fallback: consume the whole whitespace run.
                    self.pos = ws_end;
                    return Some(&self.src[start..self.pos]);
                }
            }
        }

        // Rule 4 without preceding space: punctuation run + trailing newlines.
        if cat0 == Cat::Other {
            self.pos += w0;
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if codepoint_category(c) == Cat::Other && c != '\n' && c != '\r' {
                    self.pos += w;
                } else {
                    break;
                }
            }
            while let Some((c, w)) = peek_char(bytes, self.pos) {
                if c == '\n' || c == '\r' {
                    self.pos += w;
                } else {
                    break;
                }
            }
            return Some(&self.src[start..self.pos]);
        }

        // Fallback: consume one char.
        self.pos += w0;
        Some(&self.src[start..self.pos])
    }
}

#[inline]
fn next_char(bytes: &[u8], pos: usize) -> (char, usize) {
    // Safe: the iterator only ever sits on a UTF-8 boundary of `self.src`.
    let s = core::str::from_utf8(&bytes[pos..]).unwrap_or("");
    let c = s.chars().next().unwrap_or('\u{FFFD}');
    (c, c.len_utf8())
}

#[inline]
fn peek_char(bytes: &[u8], pos: usize) -> Option<(char, usize)> {
    if pos >= bytes.len() {
        return None;
    }
    Some(next_char(bytes, pos))
}

/// Width (in bytes) of the *last* whitespace char in `bytes[start..end]`.
/// Assumes the range is a non-empty run of whitespace chars on UTF-8 boundaries.
#[inline]
fn last_ws_width(bytes: &[u8], start: usize, end: usize) -> usize {
    // Walk char-by-char tracking the latest width.
    let mut p = start;
    let mut last_w = 0;
    while p < end {
        let (_c, w) = next_char(bytes, p);
        last_w = w;
        p += w;
    }
    last_w
}

// -------------------------------------------------------------------------
// Task 13: GPT-2 byte<->unicode mapping + BPE merger.
// -------------------------------------------------------------------------

#[inline]
fn gpt2_printable(x: u32) -> bool {
    (33..=126).contains(&x) || (161..=172).contains(&x) || (174..=255).contains(&x)
}

/// GPT-2 byte->unicode mapping. 256 byte values map to 256 distinct printable
/// codepoints. Printable bytes map to themselves; the rest (control chars, space,
/// `0x7f`, `0xa0`, `0xad`) map sequentially to U+0100, U+0101, ... U+011F.
pub fn bytes_to_unicode_char(b: u8) -> char {
    let current = u32::from(b);
    if gpt2_printable(current) {
        return char::from_u32(current).unwrap_or('\u{FFFD}');
    }
    // Find this byte's mapping by enumerating non-printables in order.
    let mut n: u32 = 256;
    for cand in 0_u32..=255 {
        if !gpt2_printable(cand) {
            if cand == current {
                return char::from_u32(n).unwrap_or('\u{FFFD}');
            }
            n += 1;
        }
    }
    '\u{FFFD}'
}

/// Inverse of [`bytes_to_unicode_char`]. Returns `None` if `c` is not in the
/// 256-element GPT-2 image set.
pub fn unicode_char_to_byte(c: char) -> Option<u8> {
    let cp = c as u32;
    if gpt2_printable(cp) && cp <= 255 {
        return Some(cp as u8);
    }
    if (256..=511).contains(&cp) {
        let idx = cp - 256;
        let mut count: u32 = 0;
        for cand in 0_u32..=255 {
            if !gpt2_printable(cand) {
                if count == idx {
                    return Some(cand as u8);
                }
                count += 1;
            }
        }
    }
    None
}

/// Apply BPE merges to a token sequence. `merges[i]` = (left, right, merged, rank).
/// Lowest rank wins. O(N * M) for short inputs; OK for kernel use since we operate
/// on pre-tokenized chunks (<= ~64 tokens typical). For larger merges tables,
/// the loader can build a `BTreeMap<(u32,u32), (u32,u32)>` lookup, but the call
/// site stays the same shape.
pub fn bpe_merge(tokens: &mut Vec<u32>, merges: &[(u32, u32, u32, u32)]) {
    loop {
        // (index, rank, merged_id)
        let mut best: Option<(usize, u32, u32)> = None;
        for i in 0..tokens.len().saturating_sub(1) {
            let pair = (tokens[i], tokens[i + 1]);
            for &(l, r, m, rank) in merges {
                if l == pair.0 && r == pair.1 && best.is_none_or(|(_, br, _)| rank < br) {
                    best = Some((i, rank, m));
                }
            }
        }
        if let Some((i, _, m)) = best {
            tokens[i] = m;
            tokens.remove(i + 1);
        } else {
            break;
        }
    }
}

// -------------------------------------------------------------------------
// Flat merge-rank index (replaces the per-pair linear scan of `bpe_merge`).
// -------------------------------------------------------------------------

/// Sorted `(left, right) -> (rank, merged)` index over the BPE merges table.
///
/// `bpe_merge` scans every merge for every adjacent pair on every pass —
/// `chunk_len` x ~150k merges (Qwen 2.5 / Llama 3) per pass.  This is the
/// standard BPE rank-map, stored like [`PieceVocabIndex`]: ONE contiguous
/// Vec searched by binary search, no per-node blocks (a `BTreeMap` here
/// would repeat the 2026-10-03 `llm unload` freeze, where the bump
/// allocator's address-ordered free list made ~300k node frees O(n^2)).
///
/// Duplicate `(left, right)` pairs resolve exactly as `bpe_merge` does:
/// lowest rank wins, rank ties go to the first entry in table order.
#[derive(Clone, Debug, Default)]
pub struct MergeIndex {
    /// `(pair_key, rank, merged_id)` sorted by `pair_key`, one per pair.
    entries: Vec<(u64, u32, u32)>,
}

#[inline]
fn merge_key(l: u32, r: u32) -> u64 {
    (u64::from(l) << 32) | u64::from(r)
}

impl MergeIndex {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Build from `(left, right, merged, rank)` rows.  ONE transient sort.
    pub fn build(merges: &[(u32, u32, u32, u32)]) -> Self {
        let mut entries: Vec<(u64, u32, u32)> = Vec::with_capacity(merges.len());
        for &(l, r, m, rank) in merges {
            entries.push((merge_key(l, r), rank, m));
        }
        // Stable sort on (key, rank): equal (key, rank) rows keep table
        // order, and keeping the first row of each key run reproduces the
        // linear scan's "strict `<` improves, ties keep the earlier row".
        entries.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
        entries.dedup_by_key(|e| e.0);
        Self { entries }
    }

    /// `(rank, merged_id)` for the adjacent pair, if it is a known merge.
    #[inline]
    pub fn get(&self, l: u32, r: u32) -> Option<(u32, u32)> {
        let k = merge_key(l, r);
        self.entries
            .binary_search_by(|e| e.0.cmp(&k))
            .ok()
            .map(|i| (self.entries[i].1, self.entries[i].2))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// [`bpe_merge`] over a [`MergeIndex`]: identical output (lowest rank first,
/// leftmost on ties), O(log M) per pair instead of O(M).
pub fn bpe_merge_indexed(tokens: &mut Vec<u32>, merges: &MergeIndex) {
    if merges.is_empty() {
        return;
    }
    loop {
        // (index, rank, merged_id)
        let mut best: Option<(usize, u32, u32)> = None;
        for i in 0..tokens.len().saturating_sub(1) {
            if let Some((rank, m)) = merges.get(tokens[i], tokens[i + 1]) {
                if best.is_none_or(|(_, br, _)| rank < br) {
                    best = Some((i, rank, m));
                }
            }
        }
        if let Some((i, _, m)) = best {
            tokens[i] = m;
            tokens.remove(i + 1);
        } else {
            break;
        }
    }
}

// -------------------------------------------------------------------------
// Live token-reuse cache: pre-token chunk bytes -> merged token ids.
// -------------------------------------------------------------------------

/// Longest key (bytes) the cache will memoize.  HF-BPE keys are single
/// pre-token chunks (a word, usually); `SentencePiece` keys are whole
/// interstitial text spans between special tokens (a system prompt, a
/// tool catalog), hence the generous limit.  `key_len`/`tok_len` are u16.
pub const CHUNK_CACHE_MAX_KEY: usize = 4096;

/// Cache namespace tags.  The key bytes alone do not determine the tokens
/// for `SentencePiece` (the word-start hint changes the leading `▁`), so the
/// tag is part of the identity of an entry.
pub const TAG_HF_BPE: u8 = 0;
pub const TAG_SP_WORD_START: u8 = 1;
pub const TAG_SP_MID_WORD: u8 = 2;
const CHUNK_CACHE_INIT_SLOTS: usize = 256;
/// Resident-byte ceiling for the whole cache (slots + entries + key pool +
/// token pool), 1 GiB per the operator's budget.  A CEILING, not a
/// reservation: the cache only holds what live prompts actually produced
/// (distinct chunks, typically a few MB), grows on demand, and resets when
/// it would cross this line.  All u32 offsets/indices below stay valid up
/// to 4 GiB, so the ceiling is the only bound that matters.
pub const CHUNK_CACHE_DEFAULT_BUDGET: usize = 1 << 30;

#[derive(Copy, Clone, Debug)]
struct ChunkEntry {
    hash: u32,
    tag: u8,
    key_off: u32,
    key_len: u16,
    tok_off: u32,
    tok_len: u16,
}

/// Growable open-addressing hash table memoizing the result of
/// pre-token chunk -> byte-level BPE.  A chunk's tokens depend only on its
/// bytes and the (immutable per-pack) merge tables, so a hit is bit-exact
/// with recomputing.  Prompts re-send the same planner rules / tool names /
/// chat markers every turn, so after the first turn nearly every chunk hits.
///
/// Allocation discipline (bump allocator, `llm unload` freeze 2026-10-03):
/// keys and token ids live in two append-only pools and entries in one
/// Vec, so the whole cache is four blocks regardless of population; the
/// slot table doubles with a rehash (the one block freed per grow).  Every
/// growth is `try_reserve`d and a failure just skips caching — encoding
/// never fails because the cache could not grow.  At the byte budget the
/// cache resets (blocks released) instead of evicting, which keeps the
/// structure free of tombstones.
#[derive(Debug, Default)]
pub struct TokenChunkCache {
    /// 0 = empty, otherwise `entry index + 1`.  Length is 0 or a power of two.
    slots: Vec<u32>,
    entries: Vec<ChunkEntry>,
    key_pool: Vec<u8>,
    tok_pool: Vec<u32>,
    budget_bytes: usize,
    pub hits: u64,
    pub misses: u64,
    pub grows: u32,
    pub resets: u32,
}

#[inline]
fn chunk_hash(tag: u8, key: &[u8]) -> u32 {
    // FNV-1a 32 seeded with the tag, finalized with a xorshift-multiply so
    // the low bits (used for slot selection) depend on the whole key.
    let mut h: u32 = 0x811c_9dc5 ^ (u32::from(tag) << 24);
    for &b in key {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h ^= h >> 15;
    h = h.wrapping_mul(0x2c1b_3c6d);
    h ^ (h >> 12)
}

impl TokenChunkCache {
    pub fn new() -> Self {
        Self::with_budget(CHUNK_CACHE_DEFAULT_BUDGET)
    }

    /// Cache that resets before its resident bytes would exceed `bytes`.
    pub fn with_budget(bytes: usize) -> Self {
        Self {
            budget_bytes: bytes,
            ..Self::default()
        }
    }

    /// Bytes currently allocated by the four backing blocks.
    pub fn resident_bytes(&self) -> usize {
        self.slots.capacity() * 4
            + self.entries.capacity() * core::mem::size_of::<ChunkEntry>()
            + self.key_pool.capacity()
            + self.tok_pool.capacity() * 4
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Current slot-table size (0 before the first insert).
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    fn find(&self, tag: u8, key: &[u8], hash: u32) -> Option<usize> {
        if self.slots.is_empty() {
            return None;
        }
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let s = self.slots[i];
            if s == 0 {
                return None;
            }
            let e = &self.entries[s as usize - 1];
            if e.hash == hash
                && e.tag == tag
                && &self.key_pool[e.key_off as usize..e.key_off as usize + e.key_len as usize]
                    == key
            {
                return Some(s as usize - 1);
            }
            i = (i + 1) & mask;
        }
    }

    /// Append the cached tokens for `key` to `out`; `false` on a miss.
    pub fn extend_from(&mut self, tag: u8, key: &[u8], out: &mut Vec<u32>) -> bool {
        if key.len() > CHUNK_CACHE_MAX_KEY {
            return false;
        }
        if let Some(ei) = self.find(tag, key, chunk_hash(tag, key)) {
            let e = self.entries[ei];
            out.extend_from_slice(
                &self.tok_pool[e.tok_off as usize..e.tok_off as usize + e.tok_len as usize],
            );
            self.hits += 1;
            true
        } else {
            self.misses += 1;
            false
        }
    }

    /// Double the slot table and rehash.  `false` when the allocation fails.
    fn grow(&mut self, new_len: usize) -> bool {
        let mut slots: Vec<u32> = Vec::new();
        if slots.try_reserve_exact(new_len).is_err() {
            return false;
        }
        slots.resize(new_len, 0);
        let mask = new_len - 1;
        for (ei, e) in self.entries.iter().enumerate() {
            let mut i = e.hash as usize & mask;
            while slots[i] != 0 {
                i = (i + 1) & mask;
            }
            slots[i] = ei as u32 + 1;
        }
        self.slots = slots;
        self.grows += 1;
        true
    }

    /// Drop everything and RELEASE the blocks (not just `clear()`): at the
    /// ceiling the capacities themselves are what crossed the budget, so
    /// retaining them would reset on every following insert.  Four frees.
    fn reset(&mut self) {
        let (hits, misses, grows, resets) = (self.hits, self.misses, self.grows, self.resets);
        *self = Self::with_budget(self.budget_bytes);
        self.hits = hits;
        self.misses = misses;
        self.grows = grows;
        self.resets = resets + 1;
    }

    /// Memoize `key -> tokens`.  Best effort: returns `false` (and caches
    /// nothing) for oversize chunks or when memory can't be reserved.
    pub fn insert(&mut self, tag: u8, key: &[u8], tokens: &[u32]) -> bool {
        if key.is_empty() || key.len() > CHUNK_CACHE_MAX_KEY || tokens.len() > u16::MAX as usize {
            return false;
        }
        let hash = chunk_hash(tag, key);
        if self.find(tag, key, hash).is_some() {
            return true;
        }
        // Projected residency if every block doubled once more (growth is
        // by doubling; the old slot table is live during the rehash).
        let projected = self.resident_bytes()
            + self.slots.len() * 4
            + self.entries.capacity() * core::mem::size_of::<ChunkEntry>()
            + self.key_pool.capacity()
            + self.tok_pool.capacity() * 4
            + key.len()
            + tokens.len() * 4;
        if projected > self.budget_bytes {
            self.reset();
        }
        // Expand at load 0.75 (the post-reset table is already sized).
        if self.slots.is_empty() {
            if !self.grow(CHUNK_CACHE_INIT_SLOTS) {
                return false;
            }
        } else if (self.entries.len() + 1) * 4 > self.slots.len() * 3 {
            let next = self.slots.len() * 2;
            if !self.grow(next) {
                return false;
            }
        }
        if self.entries.try_reserve(1).is_err()
            || self.key_pool.try_reserve(key.len()).is_err()
            || self.tok_pool.try_reserve(tokens.len()).is_err()
        {
            return false;
        }
        let ei = self.entries.len();
        self.entries.push(ChunkEntry {
            hash,
            tag,
            key_off: self.key_pool.len() as u32,
            key_len: key.len() as u16,
            tok_off: self.tok_pool.len() as u32,
            tok_len: tokens.len() as u16,
        });
        self.key_pool.extend_from_slice(key);
        self.tok_pool.extend_from_slice(tokens);
        let mask = self.slots.len() - 1;
        let mut i = hash as usize & mask;
        while self.slots[i] != 0 {
            i = (i + 1) & mask;
        }
        self.slots[i] = ei as u32 + 1;
        true
    }
}

// -------------------------------------------------------------------------
// Flat interned piece-vocab index (2026-10-03 unload-freeze fix).
// -------------------------------------------------------------------------

/// One entry of [`PieceVocabIndex`]: `(offset, len)` address a piece's bytes
/// inside the tokenizer's single interned blob; `id` is the token id the
/// byte key resolves to.  12 bytes per piece, one contiguous Vec — versus
/// the old `BTreeMap<Vec<u8>, u32>` which cost one owned `Vec` block PLUS
/// one tree-node block per piece (~152k pieces on Qwen 2.5 → ~300k blocks
/// freed individually into the allocator's address-ordered free list with
/// O(list-length) insertion on `llm unload`, an effective console freeze;
/// board-diagnosed 2026-10-03).
#[derive(Copy, Clone, Debug)]
pub struct PieceVocabEntry {
    pub offset: u32,
    pub len: u32,
    pub id: u32,
}

/// Sorted byte-key → token-id index over an interned piece blob.
///
/// The blob itself is owned by the caller (the kernel `Tokenizer` shares it
/// with the per-piece decode metadata, so piece bytes live in exactly ONE
/// heap block); this index only stores `(offset, len, id)` triples into it.
/// Entries are sorted lexicographically by blob bytes — the same ordering
/// `BTreeMap<Vec<u8>, u32>` used — and duplicate byte keys resolve to the
/// LAST id, exactly matching `BTreeMap::insert` overwrite semantics (sloppy
/// vocabs with duplicate piece texts are legal; `llm_gguf_pack` relies on
/// the same rule when it resolves merge ids).
#[derive(Clone, Debug, Default)]
pub struct PieceVocabIndex {
    entries: Vec<PieceVocabEntry>,
}

impl PieceVocabIndex {
    /// Empty index: every lookup returns `None`, matching an empty
    /// `BTreeMap` (the SP-pack state: `encode_sp` never consults it).
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Build the index from per-piece `(blob_offset, byte_len)` spans in
    /// ascending id order (`spans[i]` = piece id `i`).  ONE transient
    /// sort; the result is a single Vec block.
    pub fn build(blob: &[u8], spans: &[(u32, u32)]) -> Self {
        let mut entries: Vec<PieceVocabEntry> = Vec::with_capacity(spans.len());
        for (id, &(offset, len)) in spans.iter().enumerate() {
            entries.push(PieceVocabEntry {
                offset,
                len,
                id: id as u32,
            });
        }
        // Stable sort: entries with identical byte keys stay in ascending
        // id order within an equal run, so the dedup below keeping the last
        // element of each run reproduces `BTreeMap::insert(k, id)` overwrite
        // (last id wins) bit-for-bit.
        entries.sort_by(|a, b| {
            let ka = &blob[a.offset as usize..(a.offset + a.len) as usize];
            let kb = &blob[b.offset as usize..(b.offset + b.len) as usize];
            ka.cmp(kb)
        });
        let mut deduped: Vec<PieceVocabEntry> = Vec::with_capacity(entries.len());
        for e in entries {
            if let Some(last) = deduped.last_mut() {
                let kl = &blob[last.offset as usize..(last.offset + last.len) as usize];
                let ke = &blob[e.offset as usize..(e.offset + e.len) as usize];
                if kl == ke {
                    *last = e;
                    continue;
                }
            }
            deduped.push(e);
        }
        Self { entries: deduped }
    }

    /// Look up `key` (raw piece bytes) and return its token id.  Binary
    /// search over the sorted entries; the byte ordering is identical to
    /// `BTreeMap<Vec<u8>, u32>::get`.
    pub fn lookup(&self, blob: &[u8], key: &[u8]) -> Option<u32> {
        self.entries
            .binary_search_by(|e| {
                let k = &blob[e.offset as usize..(e.offset + e.len) as usize];
                k.cmp(key)
            })
            .ok()
            .map(|i| self.entries[i].id)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

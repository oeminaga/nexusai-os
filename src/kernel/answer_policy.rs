// SPDX-License-Identifier: GPL-2.0-only
//! Answer policy (2026-12-01): pure leaf, host-tested.
//!
//! Two checks around an on-device chat answer:
//!
//! * BEFORE: did-you-mean.  A question word the loaded model's vocabulary
//!   does not hold as a whole word, with a close common word in that
//!   vocabulary, is offered back to the operator ("did you mean prostate?").
//!   Never corrected silently: on a medical device a silent fix can land on
//!   the wrong disease.  The dictionary IS the model's vocabulary (whole-word
//!   BPE pieces; a lower token id = an earlier merge = a more frequent
//!   word), so there is no word list to license or keep in sync.
//! * AFTER: confidence.  The engine records the probability the model gave
//!   each token it emitted; an answer whose mean or low-token share is past
//!   the policy limits is reported as low confidence.
//!
//! Board evidence that motivated it: "ehat is porsatte cancer?" got a fluent
//! invented answer from the 1.5B ("a type of lung cancer", a made-up drug).
//!
//! The thresholds are data (`assets/answer_policy.conf`), parsed here.

use alloc::string::String;
use alloc::vec::Vec;

/// Tunable limits.  Defaults match `assets/answer_policy.conf`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub spell_check: bool,
    /// Words shorter than this are never checked ("ok", "is", "cpu").
    pub spell_min_len: usize,
    /// Only vocabulary words with a token id below this are offered as
    /// suggestions (common words); rarer pieces still count as known.
    pub spell_rank_limit: u32,
    pub confidence_check: bool,
    /// Fewer emitted tokens than this: no verdict (too little evidence).
    pub conf_min_tokens: u32,
    /// A token whose probability is below this (per mille) is "low".
    pub conf_low_token_milli: u32,
    /// Low confidence when the mean token probability is below this.
    pub conf_min_mean_milli: u32,
    /// Low confidence when the share of low tokens is above this.
    pub conf_max_low_share_milli: u32,
}

impl Policy {
    pub const DEFAULT: Self = Self {
        spell_check: true,
        spell_min_len: 4,
        spell_rank_limit: 60_000,
        confidence_check: true,
        conf_min_tokens: 8,
        conf_low_token_milli: 300,
        conf_min_mean_milli: 550,
        conf_max_low_share_milli: 350,
    };

    /// `key = value` lines, `#` comments.  Unknown keys and bad values are
    /// ignored (the default stays), so a typo in the file never disables a
    /// check by accident.
    pub fn parse(text: &str) -> Self {
        let mut p = Self::DEFAULT;
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            let flag = match v {
                "on" | "true" | "1" => Some(true),
                "off" | "false" | "0" => Some(false),
                _ => None,
            };
            let num = v.parse::<u32>().ok();
            match k {
                "spell_check" => p.spell_check = flag.unwrap_or(p.spell_check),
                "spell_min_len" => {
                    p.spell_min_len = num.map_or(p.spell_min_len, |n| n.clamp(2, 32) as usize);
                }
                "spell_rank_limit" => p.spell_rank_limit = num.unwrap_or(p.spell_rank_limit),
                "confidence_check" => p.confidence_check = flag.unwrap_or(p.confidence_check),
                "conf_min_tokens" => p.conf_min_tokens = num.unwrap_or(p.conf_min_tokens),
                "conf_low_token_milli" => {
                    p.conf_low_token_milli = num.map_or(p.conf_low_token_milli, |n| n.min(1000));
                }
                "conf_min_mean_milli" => {
                    p.conf_min_mean_milli = num.map_or(p.conf_min_mean_milli, |n| n.min(1000));
                }
                "conf_max_low_share_milli" => {
                    p.conf_max_low_share_milli =
                        num.map_or(p.conf_max_low_share_milli, |n| n.min(1000));
                }
                _ => {}
            }
        }
        p
    }
}

/// QWERTY neighbours: a slip onto an adjacent key is the commonest typo.
fn keys_adjacent(a: u8, b: u8) -> bool {
    const ROWS: [&[u8]; 3] = [b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"];
    let pos = |c: u8| {
        ROWS.iter().enumerate().find_map(|(r, row)| {
            row.iter()
                .position(|&k| k == c)
                .map(|i| (r as i32, i as i32))
        })
    };
    match (pos(a), pos(b)) {
        // Same row +-1, or the row above/below at the same or next column
        // (rows are offset by about half a key).
        (Some((ra, ia)), Some((rb, ib))) => {
            (ra == rb && (ia - ib).abs() == 1)
                || ((ra - rb).abs() == 1 && {
                    let (top, bottom) = if ra < rb { (ia, ib) } else { (ib, ia) };
                    top == bottom || top == bottom + 1
                })
        }
        _ => false,
    }
}

/// Typo distance in HALF edits (2 = one ordinary edit): optimal string
/// alignment where an adjacent swap and a slip onto a neighbouring key cost
/// 1, any other substitution, insertion or deletion 2, plus 1 when the
/// first letter differs (people rarely mistype the first letter - this is
/// what keeps "porsatte" on "prostate" and off "forstate").  Returns
/// `cap + 1` as soon as the result must exceed `cap`.
pub fn typo_distance(a: &[u8], b: &[u8], cap: usize) -> usize {
    // Stack rows only: this runs once per vocabulary word per unknown
    // question word (~50k calls), and the kernel heap's free path is not
    // built for 10^5 tiny blocks.  Words longer than MAX are never close.
    const MAX: usize = 32;
    if a.len() > MAX || b.len() > MAX || 2 * a.len().abs_diff(b.len()) > cap {
        return cap + 1;
    }
    let first = usize::from(a.first() != b.first());
    let (n, m) = (a.len(), b.len());
    let mut prev2 = [0usize; MAX + 1];
    let mut prev = [0usize; MAX + 1];
    let mut cur = [0usize; MAX + 1];
    for (j, v) in prev.iter_mut().enumerate().take(m + 1) {
        *v = 2 * j;
    }
    for i in 1..=n {
        cur[0] = 2 * i;
        let mut row_min = cur[0];
        for j in 1..=m {
            let sub = if a[i - 1] == b[j - 1] {
                0
            } else if keys_adjacent(a[i - 1], b[j - 1]) {
                1
            } else {
                2
            };
            let mut d = (prev[j] + 2).min(cur[j - 1] + 2).min(prev[j - 1] + sub);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d = d.min(prev2[j - 2] + 1);
            }
            cur[j] = d;
            row_min = row_min.min(d);
        }
        if row_min + first > cap {
            return cap + 1;
        }
        prev2 = prev;
        prev = cur;
    }
    (prev[m] + first).min(cap + 1)
}

/// Largest typo distance (half edits) a suggestion may be from a word of
/// `len` letters: about one edit for short words, two for longer ones.
pub fn max_edits(len: usize) -> usize {
    if len <= 5 {
        2
    } else {
        4
    }
}

/// Rank given to the supplementary known words
/// (`assets/answer_policy_words.txt`): offered as suggestions under the
/// default rank limit, but a common vocabulary word at the same distance
/// still wins.
pub const SUPPLEMENT_RANK: u32 = 50_000;

/// The supplementary word list: one lowercase word per line, `#` comments.
pub fn supplement_words(text: &str) -> impl Iterator<Item = (u32, &[u8])> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| (SUPPLEMENT_RANK, l.as_bytes()))
}

/// Whole-word dictionary: lowercase ASCII words with their rank (token id).
pub struct Lexicon {
    blob: Vec<u8>,
    /// (offset, len, rank) sorted by bytes for membership.
    sorted: Vec<(u32, u8, u32)>,
}

impl Lexicon {
    /// Accepts any `(rank, word)` pairs; keeps only 2..=32 lowercase ASCII
    /// letters (a capitalised piece is folded) and the lowest rank per word.
    pub fn build<'a>(words: impl Iterator<Item = (u32, &'a [u8])>) -> Self {
        let mut blob = Vec::new();
        let mut sorted = Vec::new();
        for (rank, w) in words {
            if w.len() < 2 || w.len() > 32 || !w.iter().all(u8::is_ascii_alphabetic) {
                continue;
            }
            let off = blob.len() as u32;
            blob.extend(w.iter().map(u8::to_ascii_lowercase));
            sorted.push((off, w.len() as u8, rank));
        }
        let key = |e: &(u32, u8, u32)| &blob[e.0 as usize..e.0 as usize + e.1 as usize];
        sorted.sort_unstable_by(|x, y| key(x).cmp(key(y)).then(x.2.cmp(&y.2)));
        sorted.dedup_by(|later, first| key(later) == key(first));
        Self { blob, sorted }
    }

    fn word(&self, e: &(u32, u8, u32)) -> &[u8] {
        &self.blob[e.0 as usize..e.0 as usize + e.1 as usize]
    }

    pub fn len(&self) -> usize {
        self.sorted.len()
    }

    pub fn is_empty(&self) -> bool {
        self.sorted.is_empty()
    }

    pub fn contains(&self, lower: &[u8]) -> bool {
        self.sorted
            .binary_search_by(|e| self.word(e).cmp(lower))
            .is_ok()
    }

    /// Known as a word, or as a plain inflection of one (cancers, treated,
    /// testing) — the vocabulary often holds only the stem as a whole word.
    pub fn knows(&self, lower: &[u8]) -> bool {
        if self.contains(lower) {
            return true;
        }
        for suffix in [&b"s"[..], b"es", b"ed", b"d", b"ing", b"ly", b"er"] {
            if lower.len() > suffix.len() + 2 && lower.ends_with(suffix) {
                let stem = &lower[..lower.len() - suffix.len()];
                if self.contains(stem) {
                    return true;
                }
                // testing -> test + e? (making -> make)
                if (suffix == b"ing" || suffix == b"ed") && {
                    let mut s = stem.to_vec();
                    s.push(b'e');
                    self.contains(&s)
                } {
                    return true;
                }
            }
        }
        false
    }

    /// Closest common word within [`max_edits`]; ties go to the lower rank
    /// (the more common word).  `None` when no common word is close enough.
    pub fn suggest(&self, lower: &[u8], rank_limit: u32) -> Option<&[u8]> {
        let cap = max_edits(lower.len());
        let mut best: Option<(usize, u32, &[u8])> = None;
        for e in &self.sorted {
            if e.2 >= rank_limit {
                continue;
            }
            let w = self.word(e);
            if w.len() < 3 {
                continue;
            }
            let d = typo_distance(lower, w, cap);
            if d == 0 || d > cap {
                continue;
            }
            match best {
                Some((bd, br, _)) if (d, e.2) >= (bd, br) => {}
                _ => best = Some((d, e.2, w)),
            }
        }
        best.map(|(_, _, w)| w)
        // Ties: the lower rank (more common word) wins; ranks are unique
        // per word, so "never guess" reduces to "closest, then commonest".
    }
}

/// One offered correction: `word` (as typed, lowercase) -> `suggestion`.
#[derive(Debug, PartialEq, Eq)]
pub struct Correction {
    pub start: usize,
    pub end: usize,
    pub suggestion: Vec<u8>,
}

/// Unknown words in `prompt` that have a close common word.  Words with a
/// digit, `_`, `/`, `.` or `-` attached (commands, paths, ids) are skipped.
pub fn check_prompt(prompt: &[u8], lex: &Lexicon, policy: &Policy) -> Vec<Correction> {
    let mut out = Vec::new();
    if !policy.spell_check || lex.is_empty() {
        return out;
    }
    let mut i = 0;
    while i < prompt.len() {
        if !prompt[i].is_ascii_alphanumeric() && !b"_/.-".contains(&prompt[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < prompt.len()
            && (prompt[i].is_ascii_alphanumeric() || b"_/.-'".contains(&prompt[i]))
        {
            i += 1;
        }
        let mut end = i;
        // Trailing sentence punctuation is not part of the word.
        while end > start && b".-'".contains(&prompt[end - 1]) {
            end -= 1;
        }
        let tok = &prompt[start..end];
        if tok.len() < policy.spell_min_len || !tok.iter().all(u8::is_ascii_alphabetic) {
            continue;
        }
        // ALL-CAPS words are acronyms (HL7, DICOM, ECG): not checked.
        if tok.iter().all(u8::is_ascii_uppercase) {
            continue;
        }
        let lower: Vec<u8> = tok.iter().map(u8::to_ascii_lowercase).collect();
        if lex.knows(&lower) {
            continue;
        }
        if let Some(s) = lex.suggest(&lower, policy.spell_rank_limit) {
            out.push(Correction {
                start,
                end,
                suggestion: s.to_vec(),
            });
        }
    }
    out
}

/// `prompt` with every correction applied.
pub fn apply(prompt: &[u8], fixes: &[Correction]) -> String {
    let mut s = Vec::with_capacity(prompt.len() + 8);
    let mut at = 0;
    for f in fixes {
        s.extend_from_slice(&prompt[at..f.start]);
        s.extend_from_slice(&f.suggestion);
        at = f.end;
    }
    s.extend_from_slice(&prompt[at..]);
    String::from_utf8_lossy(&s).into_owned()
}

/// Per-answer token-probability tally (the engine fills it).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ConfidenceStats {
    pub tokens: u32,
    /// Sum of per-token probabilities, per mille.
    pub prob_sum_milli: u64,
    pub low_tokens: u32,
}

impl ConfidenceStats {
    pub fn record(&mut self, prob_milli: u32, policy: &Policy) {
        self.tokens = self.tokens.saturating_add(1);
        self.prob_sum_milli += u64::from(prob_milli.min(1000));
        if prob_milli < policy.conf_low_token_milli {
            self.low_tokens = self.low_tokens.saturating_add(1);
        }
    }

    pub fn mean_milli(&self) -> u32 {
        if self.tokens == 0 {
            return 0;
        }
        (self.prob_sum_milli / u64::from(self.tokens)) as u32
    }

    pub fn low_share_milli(&self) -> u32 {
        if self.tokens == 0 {
            return 0;
        }
        (u64::from(self.low_tokens) * 1000 / u64::from(self.tokens)) as u32
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Not enough tokens, or the check is off.
    NoVerdict,
    Confident,
    Low,
}

pub fn verdict(stats: &ConfidenceStats, policy: &Policy) -> Verdict {
    if !policy.confidence_check || stats.tokens < policy.conf_min_tokens {
        return Verdict::NoVerdict;
    }
    if stats.mean_milli() < policy.conf_min_mean_milli
        || stats.low_share_milli() > policy.conf_max_low_share_milli
    {
        Verdict::Low
    } else {
        Verdict::Confident
    }
}

/// Probability (per mille) of `chosen` under softmax(`logits`).
pub fn token_prob_milli(logits: &[f32], chosen: usize) -> u32 {
    if chosen >= logits.len() {
        return 0;
    }
    let mut max = f32::NEG_INFINITY;
    for &l in logits {
        if l > max {
            max = l;
        }
    }
    if !max.is_finite() {
        return 0;
    }
    let mut sum = 0.0f32;
    for &l in logits {
        sum += libm::expf(l - max);
    }
    if sum <= 0.0 {
        return 0;
    }
    let p = libm::expf(logits[chosen] - max) / sum;
    (p * 1000.0) as u32
}

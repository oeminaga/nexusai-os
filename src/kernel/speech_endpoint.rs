//! End-of-speech detection on per-frame loudness (2026-12-02) — pure leaf,
//! host-tested in `tests/stt_tests.rs` with the same cases as the Python
//! `audio.Endpointer` (`tests/python/test_audio_endpointer.py`): the two
//! must behave identically.
//!
//! The first 200 ms learn the room; speech must exceed `margin` x the
//! learned background (floor 200) for `min_speech_ms`; the turn ends after
//! `silence_ms` of quiet or `max_s` of speech.  Energy based, not a neural
//! VAD: a loud non-speech sound can open a turn, and the recogniser then
//! returns little or nothing.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    Wait,
    Speech,
    Done,
}

pub struct Endpointer {
    silence_frames: u32,
    min_frames: u32,
    max_frames: u32,
    calib: u32,
    /// Background level, fixed point x16 (EMA weights 0.95 / 0.05).
    noise16: Option<u64>,
    state: Turn,
    run: u32,
    speech: u32,
    quiet: u32,
}

const FLOOR: u64 = 200;
/// Speech threshold = 3 x background.
const MARGIN: u64 = 3;

impl Endpointer {
    #[must_use]
    pub fn new(frame_ms: u32, silence_ms: u32, min_speech_ms: u32, max_s: u32) -> Self {
        let f = frame_ms.max(1);
        Self {
            silence_frames: (silence_ms / f).max(1),
            min_frames: (min_speech_ms / f).max(1),
            max_frames: (max_s.saturating_mul(1000) / f).max(1),
            calib: (200 / f).max(1),
            noise16: None,
            state: Turn::Wait,
            run: 0,
            speech: 0,
            quiet: 0,
        }
    }

    fn threshold(&self) -> u64 {
        let noise = self.noise16.map_or(FLOOR, |n| n / 16);
        FLOOR.max(noise * MARGIN)
    }

    /// Feed one frame's RMS.
    pub fn feed(&mut self, rms: u32) -> Turn {
        let rms = u64::from(rms);
        if self.state == Turn::Done {
            return Turn::Done;
        }
        if self.calib > 0 {
            self.calib -= 1;
            self.noise16 = Some(self.noise16.map_or(rms * 16, |n| (n + rms * 16) / 2));
            return Turn::Wait;
        }
        let loud = rms > self.threshold();
        if self.state == Turn::Wait {
            if loud {
                self.run += 1;
                if self.run >= self.min_frames {
                    self.state = Turn::Speech;
                    self.speech = self.run;
                    self.quiet = 0;
                }
            } else {
                self.run = 0;
                self.noise16 = Some(self.noise16.map_or(rms * 16, |n| (n * 19 + rms * 16) / 20));
            }
            return self.state;
        }
        self.speech += 1;
        self.quiet = if loud { 0 } else { self.quiet + 1 };
        if self.quiet >= self.silence_frames || self.speech >= self.max_frames {
            self.state = Turn::Done;
        }
        self.state
    }

    #[must_use]
    pub fn state(&self) -> Turn {
        self.state
    }
}

/// RMS of 16-bit little-endian PCM (integer square root, no libm).
#[must_use]
pub fn rms(pcm: &[u8]) -> u32 {
    let n = pcm.len() / 2;
    if n == 0 {
        return 0;
    }
    let mut acc: u64 = 0;
    for c in pcm.chunks_exact(2) {
        let v = i64::from(i16::from_le_bytes([c[0], c[1]]));
        acc += (v * v) as u64;
    }
    let mean = acc / n as u64;
    let mut r: u64 = 0;
    let mut bit: u64 = 1 << 62;
    let mut m = mean;
    while bit > m {
        bit >>= 2;
    }
    while bit != 0 {
        if m >= r + bit {
            m -= r + bit;
            r = (r >> 1) + bit;
        } else {
            r >>= 1;
        }
        bit >>= 2;
    }
    r as u32
}

/// Shortest piece worth a synthesis call of its own.
pub const SPEAK_MIN_BYTES: usize = 12;
/// Most words in one piece: the voice model renders about three seconds of
/// speech per call (`tts_infer::MAX_DEC_FRAMES`), and a short piece is what
/// makes speech follow the text closely.
pub const SPEAK_MAX_WORDS: usize = 6;

/// Where streamed answer text may be cut for speaking (2026-12-13): the
/// byte length of the first complete piece in `buf`, or `None` while more
/// text is needed.  A piece ends at a newline, at `. ! ? , ; :` followed by
/// whitespace (so `3.5` and a still-growing last word never cut) once it is
/// `SPEAK_MIN_BYTES` long, or after `SPEAK_MAX_WORDS` complete words.  The
/// cut is always after an ASCII byte, so both halves stay valid UTF-8 when
/// `buf` is.  Text only: it never looks at what the words mean.
#[must_use]
pub fn phrase_cut(buf: &[u8]) -> Option<usize> {
    let mut words = 0usize;
    let mut in_word = false;
    for i in 0..buf.len() {
        let c = buf[i];
        let end = i + 1;
        if c == b'\n' {
            if buf[..i].iter().any(|b| !b.is_ascii_whitespace()) {
                return Some(end);
            }
            continue;
        }
        if c.is_ascii_whitespace() {
            if in_word {
                in_word = false;
                words += 1;
                if words >= SPEAK_MAX_WORDS {
                    return Some(end);
                }
            }
            continue;
        }
        in_word = true;
        let next_ws = buf.get(end).is_some_and(u8::is_ascii_whitespace);
        if next_ws && end >= SPEAK_MIN_BYTES && matches!(c, b'.' | b'!' | b'?' | b',' | b';' | b':')
        {
            return Some(end);
        }
    }
    None
}

// ── Spoken requests that act (2026-12-13) ──────────────────────────────────
//
// A spoken line may ask the device to DO something (a tool, a skill, a
// workflow).  Speech is mis-heard, so the conversation never acts on a line
// directly: these text rules only decide whether to ASK ("shall I do
// that?") and how to read the spoken reply.  What runs after a yes is the
// console's own agent path with every rule it already has.

fn spoken_words(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
}

fn word_is(word: &str, set: &[&str]) -> bool {
    set.iter().any(|s| word.eq_ignore_ascii_case(s))
}

/// A spoken yes or no.  `None` for anything else: a reply over five words,
/// or one that opens with neither.  A no wins when both are said ("yes, no,
/// stop"), and an unclear reply is never a yes.
#[must_use]
pub fn spoken_yes_no(text: &str) -> Option<bool> {
    const YES: &[&str] = &[
        "yes",
        "yeah",
        "yep",
        "yup",
        "okay",
        "ok",
        "sure",
        "confirm",
        "confirmed",
        "correct",
    ];
    const NO: &[&str] = &[
        "no", "nope", "cancel", "stop", "don't", "dont", "wrong", "never", "abort",
    ];
    let mut n = 0usize;
    let mut first: Option<&str> = None;
    let mut second: Option<&str> = None;
    let mut any_no = false;
    for w in spoken_words(text) {
        n += 1;
        if n == 1 {
            first = Some(w);
        } else if n == 2 {
            second = Some(w);
        }
        any_no |= word_is(w, NO);
    }
    let first = first?;
    if n > 5 {
        return None;
    }
    if any_no {
        return Some(false);
    }
    if word_is(first, YES) {
        return Some(true);
    }
    let pair = |a: &str, b: &[&str]| {
        first.eq_ignore_ascii_case(a) && second.is_some_and(|s| word_is(s, b))
    };
    if pair("go", &["ahead"])
        || pair("do", &["it", "that"])
        || pair("run", &["it"])
        || pair("please", &["do", "yes"])
    {
        return Some(true);
    }
    None
}

/// True when the line opens like a question that wants an explanation
/// ("why ...", "how does ...", "what is a ..."), which is answered in words
/// even when its nouns match a tool.
#[must_use]
pub fn spoken_explain_lead(text: &str) -> bool {
    const FILLER: &[&str] = &["please", "hey", "ok", "okay", "so", "well", "and"];
    let mut it = spoken_words(text).skip_while(|w| word_is(w, FILLER));
    let (Some(a), b, c) = (it.next(), it.next(), it.next()) else {
        return false;
    };
    if word_is(a, &["why", "how", "explain", "who", "define"]) {
        return true;
    }
    let b = b.unwrap_or("");
    let c = c.unwrap_or("");
    (word_is(a, &["what"]) && word_is(b, &["does", "do"]))
        || (word_is(a, &["what", "what's"])
            && word_is(b, &["is", "a", "an"])
            && (word_is(b, &["a", "an"]) || word_is(c, &["a", "an"])))
        || (word_is(a, &["tell"]) && word_is(b, &["me"]) && word_is(c, &["about"]))
}

/// Should the conversation offer to ACT on this line?  `routed` = the agent
/// router found tools or skills for it.  A line that names a workflow or a
/// skill is offered too.  Offering is not running: the speaker is asked.
#[must_use]
pub fn spoken_wants_action(text: &str, routed: bool) -> bool {
    if spoken_explain_lead(text) {
        return false;
    }
    routed || spoken_words(text).any(|w| word_is(w, &["workflow", "skill"]))
}

/// A spoken answer as a typed one: the recogniser's closing punctuation and
/// surrounding blanks removed ("Bed three." -> "Bed three").
#[must_use]
pub fn spoken_reply_text(text: &str) -> &str {
    text.trim()
        .trim_end_matches(['.', '!', '?', ','])
        .trim_end()
}

/// Console output as text to speak about: escape sequences and control
/// bytes dropped, runs of blanks folded, cut at `cap` bytes on a character
/// boundary.  Writes into `out`, returns the length.
pub fn spoken_plain(raw: &[u8], out: &mut [u8]) -> usize {
    let mut n = 0usize;
    let mut i = 0usize;
    let mut blank = true;
    while i < raw.len() && n < out.len() {
        let b = raw[i];
        i += 1;
        if b == 0x1b {
            // CSI: ESC [ params final(0x40..=0x7e); any other ESC x pair.
            if raw.get(i) == Some(&b'[') {
                i += 1;
                while i < raw.len() && !(0x40..=0x7e).contains(&raw[i]) {
                    i += 1;
                }
            }
            i += 1;
            continue;
        }
        let b = if b == b'\n' || b == b'\r' || b == b'\t' {
            b' '
        } else {
            b
        };
        if b < 0x20 || b == 0x7f {
            continue;
        }
        if b == b' ' {
            if blank {
                continue;
            }
            blank = true;
        } else {
            blank = false;
        }
        out[n] = b;
        n += 1;
    }
    // Never end inside a UTF-8 sequence.
    while n > 0 && core::str::from_utf8(&out[..n]).is_err() {
        n -= 1;
    }
    n
}

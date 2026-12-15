//! Closed-choice constraint for a small JSON reply (2026-12-12).
//!
//! The GUI gate asks the 0.5B planner for one object,
//! `{"gui_template":T,"params":{...}}`, where `T` must be one name from a
//! list and the keys of `params` must be the value names of that `T`.  The
//! prompt says "copied exactly, never invent a name"; the model invented
//! one anyway (QEMU 2026-12-12: "visitor registration with name and
//! company" -> `"gui_template":"visitor_registration"` with the fields
//! under an invented `labels` object).  An unknown name is an abstention,
//! the keyword route then renders `form` with its default labels, and the
//! fields the model had read correctly are lost.
//!
//! This is the standard prefix (trie) constraint used for enum values in
//! Outlines / guidance / llama.cpp grammars, the same technique as
//! `plan_grammar::prefix_admits`: at the few positions where the grammar
//! is closed, a token is admitted only if its text keeps the string a
//! prefix of an allowed name (or completes one and closes the quote).
//! Everywhere else the decode is free.  The closed positions:
//!
//! 1. the string value of the choice key at depth 1,
//! 2. each key of the object under the object key, once the choice is
//!    known (a key is offered once: a repeated key is a repetition loop),
//! 3. the START of each value in that object, which must open a string
//!    (the invented nested object above is ruled out here),
//! 4. after a value when every key is written: only the closing brace,
//!    and inside that last value no token that closes it with a comma
//!    (`",`): the trailing comma makes the object unreadable,
//! 5. after a comma in that object: a key, never the closing brace,
//! 6. the depth-1 keys themselves: quoted, and one of the two.
//!
//! Pure leaf: no I/O, no clock, allocation only in `Grammar` construction
//! and the bounded string buffer.  The engine feeds it the reply bytes and
//! asks `admits` per candidate token; `tests/kernel_unit_tests.rs` mounts
//! it.  NEVER-STARVE RULE (shared with the plan grammar): the caller
//! applies the filter only when at least one token is admitted, and a
//! string that no name can complete any more (`broken`) is left free.

extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;

/// One allowed choice and the keys its object may carry.
#[derive(Clone, Debug)]
pub struct Choice {
    pub name: String,
    pub keys: Vec<String>,
}

/// The closed parts of the reply.
#[derive(Clone, Debug)]
pub struct Grammar {
    /// Depth-1 key whose string value is one of `choices` (`gui_template`).
    pub choice_key: String,
    /// Depth-1 key whose object carries the chosen entry's keys (`params`).
    pub object_key: String,
    pub choices: Vec<Choice>,
}

/// Longest string the cursor tracks; longer ones are simply not compared
/// (no allowed name is that long).
const STR_CAP: usize = 96;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Pos {
    /// Inside an object, before a key (after `{` or `,`).
    ExpectKey,
    InKey,
    /// After a key's closing quote, before `:`.
    ExpectColon,
    /// After `:` (or in an array, before an item).
    ExpectValue,
    InValueString,
    /// Inside a number / literal, or after a value, before `,` or a close.
    AfterValue,
}

/// What is closed at the cursor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Closed {
    None,
    /// Before the choice value's opening quote.
    ChoiceOpen,
    /// Inside the choice value.
    ChoiceIn,
    /// Before a key of the object (a `}` is also legal here).
    KeyOpen,
    /// Inside a key of the object.
    KeyIn,
    /// Before a value of the object: it must open a string.
    ValueOpen,
    /// Before a depth-1 key: it must be the choice key or the object key,
    /// quoted (`params: {` with no quotes, QEMU 2026-12-12, lost the reply).
    TopKeyOpen,
    /// Inside a depth-1 key.
    TopKeyIn,
    /// After a depth-1 value when both keys are written: only the brace.
    TopEnd,
    /// Inside the LAST value of the object: free text, except a token that
    /// closes the string and writes a comma in one piece (`",`).
    LastValueIn,
    /// After a value of the object when every key is written: only the
    /// closing brace.  A comma here has no key to follow it, and the
    /// trailing comma it leaves (`{"title":"Calculator", }`, QEMU
    /// 2026-12-12) makes the whole object unreadable.
    ObjectEnd,
}

/// Streaming position in the reply.
pub struct Cursor<'g> {
    g: &'g Grammar,
    /// Container stack: `true` = object, `false` = array.
    stack: Vec<bool>,
    pos: Pos,
    escape: bool,
    /// The string being read (key or value), capped at `STR_CAP`.
    cur: Vec<u8>,
    cur_overflow: bool,
    /// Last complete key at depth 1.
    key1: Vec<u8>,
    /// Index into `g.choices` once the choice value closed on a known name.
    chosen: Option<usize>,
    /// Keys of the chosen entry already written (index into its `keys`).
    used: Vec<usize>,
    /// Depth-1 keys already written: `[choice key, object key]`.
    used_top: [bool; 2],
    /// The last structural byte in the current object was a comma, so a
    /// key must follow: a `}` here would leave a trailing comma.
    after_comma: bool,
    /// A closed string went somewhere no name allows (a straddling token
    /// the caller let through under the never-starve rule).
    broken: bool,
}

fn is_ws(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

impl<'g> Cursor<'g> {
    pub fn new(g: &'g Grammar) -> Self {
        Self {
            g,
            stack: Vec::new(),
            pos: Pos::ExpectValue,
            escape: false,
            cur: Vec::with_capacity(STR_CAP),
            cur_overflow: false,
            key1: Vec::new(),
            chosen: None,
            used: Vec::new(),
            used_top: [false; 2],
            after_comma: false,
            broken: false,
        }
    }

    /// The choice, once its value closed on an allowed name.
    pub fn chosen(&self) -> Option<&'g str> {
        self.chosen.map(|i| self.g.choices[i].name.as_str())
    }

    /// True once a closed string left every allowed name (see the field).
    pub fn broken(&self) -> bool {
        self.broken
    }

    fn depth(&self) -> usize {
        self.stack.len()
    }

    fn in_choice_value(&self) -> bool {
        self.depth() == 1 && self.key1 == self.g.choice_key.as_bytes()
    }

    /// Inside the keyed object, directly (not in something nested in it).
    fn in_object(&self) -> bool {
        self.depth() == 2
            && self.stack[1]
            && self.key1 == self.g.object_key.as_bytes()
            && self.chosen.is_some()
    }

    fn keys_left(&self) -> usize {
        self.chosen.map_or(0, |i| {
            self.g.choices[i].keys.len().saturating_sub(self.used.len())
        })
    }

    fn closed(&self) -> Closed {
        match self.pos {
            Pos::ExpectValue if self.in_choice_value() => Closed::ChoiceOpen,
            Pos::InValueString if self.in_choice_value() => Closed::ChoiceIn,
            Pos::ExpectKey if self.depth() == 1 => Closed::TopKeyOpen,
            Pos::InKey if self.depth() == 1 => Closed::TopKeyIn,
            Pos::AfterValue if self.depth() == 1 && self.used_top == [true; 2] => Closed::TopEnd,
            Pos::InValueString if self.in_object() && self.keys_left() == 0 => Closed::LastValueIn,
            Pos::ExpectKey if self.in_object() => Closed::KeyOpen,
            Pos::InKey if self.in_object() => Closed::KeyIn,
            Pos::ExpectValue if self.in_object() => Closed::ValueOpen,
            Pos::AfterValue if self.in_object() && self.keys_left() == 0 => Closed::ObjectEnd,
            _ => Closed::None,
        }
    }

    /// True when the next token is restricted.  A string that no name can
    /// complete any more is free again (never-starve).
    pub fn constrained_now(&self) -> bool {
        match self.closed() {
            Closed::None => false,
            Closed::ChoiceIn | Closed::KeyIn | Closed::TopKeyIn => self.any_name_extends(),
            // Handled by `bans`, not by a keep list.
            Closed::LastValueIn => false,
            _ => true,
        }
    }

    /// Names legal at the cursor: every choice, or the chosen entry's keys
    /// that are not written yet.
    fn for_each_name(&self, mut f: impl FnMut(&[u8]) -> bool) -> bool {
        match self.closed() {
            Closed::ChoiceOpen | Closed::ChoiceIn => {
                self.g.choices.iter().any(|c| f(c.name.as_bytes()))
            }
            Closed::KeyOpen | Closed::KeyIn => {
                let Some(i) = self.chosen else { return false };
                self.g.choices[i]
                    .keys
                    .iter()
                    .enumerate()
                    .any(|(k, name)| !self.used.contains(&k) && f(name.as_bytes()))
            }
            Closed::TopKeyOpen | Closed::TopKeyIn => {
                (!self.used_top[0] && f(self.g.choice_key.as_bytes()))
                    || (!self.used_top[1] && f(self.g.object_key.as_bytes()))
            }
            _ => false,
        }
    }

    fn any_name_extends(&self) -> bool {
        !self.cur_overflow && self.for_each_name(|name| name.starts_with(&self.cur))
    }

    /// `prefix + rest` stays inside an allowed name, or completes one and
    /// then closes the quote (whatever follows the quote is outside the
    /// string and not this check's business).
    fn name_admits(&self, prefix: &[u8], rest: &[u8]) -> bool {
        self.for_each_name(|name| {
            let Some(tail) = name.strip_prefix(prefix) else {
                return false;
            };
            if rest.len() <= tail.len() {
                tail.starts_with(rest)
            } else {
                rest.starts_with(tail) && rest[tail.len()] == b'"'
            }
        })
    }

    /// May the token text `piece` come next?  Only meaningful while
    /// `constrained_now()`; an empty piece (a control token, or a partial
    /// UTF-8 byte the renderer withholds) makes no progress and is never
    /// admitted.
    pub fn admits(&self, piece: &[u8]) -> bool {
        if piece.is_empty() {
            return false;
        }
        match self.closed() {
            Closed::None | Closed::LastValueIn => true,
            Closed::ChoiceIn | Closed::KeyIn | Closed::TopKeyIn => {
                if self.cur_overflow {
                    return true;
                }
                self.name_admits(&self.cur, piece)
            }
            Closed::ChoiceOpen
            | Closed::KeyOpen
            | Closed::ValueOpen
            | Closed::ObjectEnd
            | Closed::TopKeyOpen
            | Closed::TopEnd => {
                let lead = piece.iter().take_while(|&&b| is_ws(b)).count();
                let rest = &piece[lead..];
                // Whitespace alone makes no progress toward the quote and
                // could repeat forever.
                let Some(&first) = rest.first() else {
                    return false;
                };
                match self.closed() {
                    Closed::ValueOpen => first == b'"',
                    Closed::ObjectEnd | Closed::TopEnd => first == b'}',
                    // After a comma a key must follow.
                    Closed::KeyOpen if first == b'}' => !self.after_comma,
                    _ => first == b'"' && self.name_admits(&[], &rest[1..]),
                }
            }
        }
    }

    /// Can ANY admitted token start with `lead`?  Lets the engine skip
    /// whole lead-byte runs of the vocabulary instead of decoding all of it.
    pub fn lead_possible(&self, lead: u8) -> bool {
        match self.closed() {
            Closed::None | Closed::LastValueIn => true,
            Closed::ChoiceIn | Closed::KeyIn | Closed::TopKeyIn => {
                self.cur_overflow
                    || self.for_each_name(|name| match name.strip_prefix(self.cur.as_slice()) {
                        Some([]) => lead == b'"',
                        Some(tail) => tail[0] == lead,
                        None => false,
                    })
            }
            Closed::ValueOpen | Closed::ChoiceOpen | Closed::TopKeyOpen => {
                is_ws(lead) || lead == b'"'
            }
            Closed::KeyOpen => is_ws(lead) || lead == b'"' || (lead == b'}' && !self.after_comma),
            Closed::ObjectEnd | Closed::TopEnd => is_ws(lead) || lead == b'}',
        }
    }

    /// True inside the last value of the object, where `bans` applies to
    /// the tokens that carry a quote.
    pub fn bans_now(&self) -> bool {
        self.closed() == Closed::LastValueIn
    }

    /// Inside the last value: does `piece` close the string and then write
    /// a comma?  No key is left to follow it, so that comma can only be a
    /// trailing one.  The engine bans such tokens instead of listing the
    /// legal ones: the value itself is free text.
    pub fn bans(&self, piece: &[u8]) -> bool {
        if self.closed() != Closed::LastValueIn {
            return false;
        }
        let mut escape = self.escape;
        for (i, &b) in piece.iter().enumerate() {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                let rest = &piece[i + 1..];
                let skip = rest.iter().take_while(|&&b| is_ws(b)).count();
                return rest.get(skip) == Some(&b',');
            }
        }
        false
    }

    fn string_closed(&mut self, was_key: bool) {
        let depth = self.depth();
        if was_key {
            if depth == 1 {
                self.key1.clear();
                self.key1.extend_from_slice(&self.cur);
                let slot = if self.cur == self.g.choice_key.as_bytes() {
                    Some(0)
                } else if self.cur == self.g.object_key.as_bytes() {
                    Some(1)
                } else {
                    None
                };
                match slot {
                    Some(i) if !self.used_top[i] => self.used_top[i] = true,
                    _ => self.broken = true,
                }
            } else if self.in_object() {
                let i = self.chosen.unwrap_or(0);
                match self.g.choices[i]
                    .keys
                    .iter()
                    .position(|k| k.as_bytes() == self.cur.as_slice())
                {
                    Some(k) if !self.used.contains(&k) => self.used.push(k),
                    _ => self.broken = true,
                }
            }
            self.pos = Pos::ExpectColon;
        } else {
            if self.in_choice_value() {
                self.chosen = self
                    .g
                    .choices
                    .iter()
                    .position(|c| c.name.as_bytes() == self.cur.as_slice());
                if self.chosen.is_none() {
                    self.broken = true;
                }
                self.used.clear();
            }
            self.pos = Pos::AfterValue;
        }
    }

    fn open(&mut self, object: bool) {
        self.stack.push(object);
        self.after_comma = false;
        self.pos = if object {
            Pos::ExpectKey
        } else {
            Pos::ExpectValue
        };
    }

    /// Consume reply bytes (including any the prompt primed, e.g. `{`).
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            match self.pos {
                Pos::InKey | Pos::InValueString => {
                    if self.escape {
                        self.escape = false;
                    } else if b == b'\\' {
                        self.escape = true;
                    } else if b == b'"' {
                        let was_key = self.pos == Pos::InKey;
                        self.string_closed(was_key);
                        continue;
                    }
                    if self.cur.len() < STR_CAP {
                        self.cur.push(b);
                    } else {
                        self.cur_overflow = true;
                    }
                }
                Pos::ExpectKey => match b {
                    b'"' => {
                        self.after_comma = false;
                        self.cur.clear();
                        self.cur_overflow = false;
                        self.pos = Pos::InKey;
                    }
                    b'}' => self.close(),
                    _ => {}
                },
                Pos::ExpectColon => {
                    if b == b':' {
                        self.pos = Pos::ExpectValue;
                    }
                }
                Pos::ExpectValue => match b {
                    b'"' => {
                        self.cur.clear();
                        self.cur_overflow = false;
                        self.pos = Pos::InValueString;
                    }
                    b'{' => self.open(true),
                    b'[' => self.open(false),
                    b']' | b'}' => self.close(),
                    _ if is_ws(b) => {}
                    _ => self.pos = Pos::AfterValue,
                },
                Pos::AfterValue => match b {
                    b',' => {
                        self.pos = if self.stack.last().copied().unwrap_or(false) {
                            self.after_comma = true;
                            Pos::ExpectKey
                        } else {
                            Pos::ExpectValue
                        };
                    }
                    b'}' | b']' => self.close(),
                    _ => {}
                },
            }
        }
    }

    fn close(&mut self) {
        self.stack.pop();
        self.pos = Pos::AfterValue;
    }
}

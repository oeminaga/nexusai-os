//! Strict JSON reader for access tokens and the SMART settings file
//! (2026-12-23).  Pure leaf: no clock, no I/O.
//!
//! `json_lite` cannot be used for either.  It keeps numbers as `f32`, which
//! rounds today's Unix times to steps of 128 seconds, and it accepts a
//! repeated key.  Two readers that pick a different one of two `"aud"`
//! members disagree about what a token says, so a repeat refuses the text
//! (RFC 7519 §4 allows exactly this).

use alloc::string::String;
use alloc::vec::Vec;

/// Nested containers accepted.  Tokens and the settings file need four.
pub const MAX_DEPTH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Null,
    Bool(bool),
    /// A whole number, exact.
    Int(i64),
    /// A valid number that is not a whole `i64`.  A claim this device does
    /// not use may hold one; a claim it does use may not (`as_int` = None).
    Other,
    Str(String),
    Arr(Vec<Value>),
    Obj(Vec<(String, Value)>),
}

/// The text was refused.  No position: nothing may tell a sender which byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bad;

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.as_obj()?
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
    pub fn as_arr(&self) -> Option<&[Value]> {
        match self {
            Value::Arr(a) => Some(a),
            _ => None,
        }
    }
    pub fn as_obj(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Obj(o) => Some(o),
            _ => None,
        }
    }
}

/// One JSON text, nothing before or after it but white space.
pub fn parse(input: &[u8]) -> Result<Value, Bad> {
    // UTF-8 once for the whole text, so strings are cut on char boundaries.
    let mut r = Reader {
        text: core::str::from_utf8(input).map_err(|_| Bad)?,
        at: 0,
    };
    let v = r.value(0)?;
    r.space();
    if r.peek().is_some() {
        return Err(Bad);
    }
    Ok(v)
}

struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == Some(c);
        if hit {
            self.at += 1;
        }
        hit
    }

    fn space(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.at += 1;
        }
    }

    fn word(&mut self, w: &str, v: Value) -> Result<Value, Bad> {
        if self.text.get(self.at..).is_some_and(|t| t.starts_with(w)) {
            self.at += w.len();
            Ok(v)
        } else {
            Err(Bad)
        }
    }

    /// `depth` = containers already open around this value.
    fn value(&mut self, depth: usize) -> Result<Value, Bad> {
        self.space();
        match self.peek().ok_or(Bad)? {
            b'{' | b'[' if depth >= MAX_DEPTH => Err(Bad),
            b'{' => self.object(depth + 1),
            b'[' => self.array(depth + 1),
            b'"' => self.string().map(Value::Str),
            b't' => self.word("true", Value::Bool(true)),
            b'f' => self.word("false", Value::Bool(false)),
            b'n' => self.word("null", Value::Null),
            _ => self.number(),
        }
    }

    fn object(&mut self, depth: usize) -> Result<Value, Bad> {
        self.at += 1;
        let mut out: Vec<(String, Value)> = Vec::new();
        self.space();
        if self.eat(b'}') {
            return Ok(Value::Obj(out));
        }
        loop {
            self.space();
            let key = self.string()?;
            // Compared after the escapes: "a" and "\u0061" are one key.
            if out.iter().any(|(k, _)| *k == key) {
                return Err(Bad);
            }
            self.space();
            if !self.eat(b':') {
                return Err(Bad);
            }
            let v = self.value(depth)?;
            out.push((key, v));
            self.space();
            if self.eat(b'}') {
                return Ok(Value::Obj(out));
            }
            if !self.eat(b',') {
                return Err(Bad);
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Value, Bad> {
        self.at += 1;
        let mut out = Vec::new();
        self.space();
        if self.eat(b']') {
            return Ok(Value::Arr(out));
        }
        loop {
            out.push(self.value(depth)?);
            self.space();
            if self.eat(b']') {
                return Ok(Value::Arr(out));
            }
            if !self.eat(b',') {
                return Err(Bad);
            }
        }
    }

    fn string(&mut self) -> Result<String, Bad> {
        if !self.eat(b'"') {
            return Err(Bad);
        }
        let mut out = String::new();
        loop {
            let c = self
                .text
                .get(self.at..)
                .and_then(|t| t.chars().next())
                .ok_or(Bad)?;
            self.at += c.len_utf8();
            match c {
                '"' => return Ok(out),
                '\\' => out.push(self.escape()?),
                '\u{0}'..='\u{1f}' => return Err(Bad),
                _ => out.push(c),
            }
        }
    }

    fn escape(&mut self) -> Result<char, Bad> {
        let e = self.peek().ok_or(Bad)?;
        self.at += 1;
        Ok(match e {
            b'"' => '"',
            b'\\' => '\\',
            b'/' => '/',
            b'b' => '\u{8}',
            b'f' => '\u{c}',
            b'n' => '\n',
            b'r' => '\r',
            b't' => '\t',
            b'u' => {
                let hi = self.hex4()?;
                if !(0xD800..=0xDBFF).contains(&hi) {
                    // A lone low surrogate is no char and ends here.
                    return char::from_u32(hi).ok_or(Bad);
                }
                if !(self.eat(b'\\') && self.eat(b'u')) {
                    return Err(Bad);
                }
                let lo = self.hex4()?;
                if !(0xDC00..=0xDFFF).contains(&lo) {
                    return Err(Bad);
                }
                return char::from_u32(0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)).ok_or(Bad);
            }
            _ => return Err(Bad),
        })
    }

    fn hex4(&mut self) -> Result<u32, Bad> {
        let mut n = 0;
        for _ in 0..4 {
            let digit = self
                .peek()
                .and_then(|c| char::from(c).to_digit(16))
                .ok_or(Bad)?;
            n = n * 16 + digit;
            self.at += 1;
        }
        Ok(n)
    }

    /// At least one digit.
    fn digits(&mut self) -> Result<(), Bad> {
        if !matches!(self.peek(), Some(b'0'..=b'9')) {
            return Err(Bad);
        }
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.at += 1;
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Value, Bad> {
        let start = self.at;
        self.eat(b'-');
        // A leading zero stands alone; "01" then fails as trailing data.
        if !self.eat(b'0') {
            self.digits()?;
        }
        let mut whole = true;
        if self.eat(b'.') {
            whole = false;
            self.digits()?;
        }
        if self.eat(b'e') || self.eat(b'E') {
            whole = false;
            if !self.eat(b'+') {
                self.eat(b'-');
            }
            self.digits()?;
        }
        if !whole {
            return Ok(Value::Other);
        }
        let text = self.text.get(start..self.at).ok_or(Bad)?;
        // Digits only by now, so the one way to fail is being too large.
        Ok(text.parse().map_or(Value::Other, Value::Int))
    }
}

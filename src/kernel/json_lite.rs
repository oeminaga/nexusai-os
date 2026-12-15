//! Strict, allocation-light JSON parser (RFC 8259) for agent manifests.
//! Numbers are f32: manifests carry only small integers and BM25 constants.
//! Kept as a leaf module so the host test crate can mount it directly.
use alloc::string::String;
use alloc::vec::Vec;

// Maximum nesting depth (0-15 allowed, depth >= 16 rejected). Allows 16 nested containers max.
pub const MAX_DEPTH: usize = 16;

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Num(f32),
    Str(String),
    Arr(Vec<Value>),
    Obj(Vec<(String, Value)>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonError {
    UnexpectedEof,
    UnexpectedChar(usize),
    BadNumber(usize),
    BadEscape(usize),
    DepthExceeded,
    TrailingData(usize),
}

impl Value {
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Obj(kv) => kv.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        if let Value::Str(s) = self {
            Some(s)
        } else {
            None
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        if let Value::Bool(b) = self {
            Some(*b)
        } else {
            None
        }
    }
    pub fn as_f32(&self) -> Option<f32> {
        if let Value::Num(n) = self {
            Some(*n)
        } else {
            None
        }
    }
    pub fn as_arr(&self) -> Option<&[Value]> {
        if let Value::Arr(a) = self {
            Some(a)
        } else {
            None
        }
    }
    pub fn as_obj(&self) -> Option<&[(String, Value)]> {
        if let Value::Obj(o) = self {
            Some(o)
        } else {
            None
        }
    }
    pub fn str_array(&self) -> Option<Vec<String>> {
        let arr = self.as_arr()?;
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            out.push(String::from(v.as_str()?));
        }
        Some(out)
    }
}

struct P<'a> {
    b: &'a [u8],
    i: usize,
}

pub fn parse(input: &str) -> Result<Value, JsonError> {
    let mut p = P {
        b: input.as_bytes(),
        i: 0,
    };
    p.ws();
    let v = p.value(0)?;
    p.ws();
    if p.i != p.b.len() {
        return Err(JsonError::TrailingData(p.i));
    }
    Ok(v)
}

impl P<'_> {
    fn ws(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\t' | b'\n' | b'\r') {
            self.i += 1;
        }
    }
    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }
    fn expect(&mut self, c: u8) -> Result<(), JsonError> {
        match self.peek() {
            Some(x) if x == c => {
                self.i += 1;
                Ok(())
            }
            Some(_) => Err(JsonError::UnexpectedChar(self.i)),
            None => Err(JsonError::UnexpectedEof),
        }
    }
    fn lit(&mut self, s: &[u8], v: Value) -> Result<Value, JsonError> {
        if self.b[self.i..].starts_with(s) {
            self.i += s.len();
            Ok(v)
        } else {
            Err(JsonError::UnexpectedChar(self.i))
        }
    }
    fn value(&mut self, depth: usize) -> Result<Value, JsonError> {
        if depth >= MAX_DEPTH {
            return Err(JsonError::DepthExceeded);
        }
        match self.peek().ok_or(JsonError::UnexpectedEof)? {
            b'{' => self.obj(depth),
            b'[' => self.arr(depth),
            b'"' => Ok(Value::Str(self.string()?)),
            b't' => self.lit(b"true", Value::Bool(true)),
            b'f' => self.lit(b"false", Value::Bool(false)),
            b'n' => self.lit(b"null", Value::Null),
            b'-' | b'0'..=b'9' => self.num(),
            _ => Err(JsonError::UnexpectedChar(self.i)),
        }
    }
    fn obj(&mut self, depth: usize) -> Result<Value, JsonError> {
        self.expect(b'{')?;
        self.ws();
        let mut kv = Vec::new();
        if self.peek() == Some(b'}') {
            self.i += 1;
            return Ok(Value::Obj(kv));
        }
        loop {
            self.ws();
            let k = self.string()?;
            self.ws();
            self.expect(b':')?;
            self.ws();
            let v = self.value(depth + 1)?;
            kv.push((k, v));
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Value::Obj(kv));
                }
                Some(_) => return Err(JsonError::UnexpectedChar(self.i)),
                None => return Err(JsonError::UnexpectedEof),
            }
        }
    }
    fn arr(&mut self, depth: usize) -> Result<Value, JsonError> {
        self.expect(b'[')?;
        self.ws();
        let mut a = Vec::new();
        if self.peek() == Some(b']') {
            self.i += 1;
            return Ok(Value::Arr(a));
        }
        loop {
            self.ws();
            a.push(self.value(depth + 1)?);
            self.ws();
            match self.peek() {
                Some(b',') => {
                    self.i += 1;
                }
                Some(b']') => {
                    self.i += 1;
                    return Ok(Value::Arr(a));
                }
                Some(_) => return Err(JsonError::UnexpectedChar(self.i)),
                None => return Err(JsonError::UnexpectedEof),
            }
        }
    }
    fn string(&mut self) -> Result<String, JsonError> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let c = self.peek().ok_or(JsonError::UnexpectedEof)?;
            self.i += 1;
            match c {
                b'"' => return Ok(out),
                b'\\' => {
                    let e = self.peek().ok_or(JsonError::UnexpectedEof)?;
                    self.i += 1;
                    match e {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'n' => out.push('\n'),
                        b't' => out.push('\t'),
                        b'r' => out.push('\r'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'u' => {
                            let escape_start = self.i - 2; // Points to the backslash before 'u'
                            let hex = self
                                .b
                                .get(self.i..self.i + 4)
                                .ok_or(JsonError::UnexpectedEof)?;
                            let s = core::str::from_utf8(hex)
                                .map_err(|_| JsonError::BadEscape(escape_start))?;
                            let cp = u32::from_str_radix(s, 16)
                                .map_err(|_| JsonError::BadEscape(escape_start))?;
                            self.i += 4;
                            // RFC 8259 §7: Handle UTF-16 surrogate pairs for astral-plane chars.
                            if (0xD800..=0xDBFF).contains(&cp) {
                                // High surrogate: require \u + 4 hex digits (low surrogate)
                                if self.i + 6 > self.b.len()
                                    || self.b[self.i] != b'\\'
                                    || self.b[self.i + 1] != b'u'
                                {
                                    return Err(JsonError::BadEscape(escape_start));
                                }
                                let low_hex = self
                                    .b
                                    .get(self.i + 2..self.i + 6)
                                    .ok_or(JsonError::UnexpectedEof)?;
                                let low_s = core::str::from_utf8(low_hex)
                                    .map_err(|_| JsonError::BadEscape(escape_start))?;
                                let low_cp = u32::from_str_radix(low_s, 16)
                                    .map_err(|_| JsonError::BadEscape(escape_start))?;
                                if !(0xDC00..=0xDFFF).contains(&low_cp) {
                                    return Err(JsonError::BadEscape(escape_start));
                                }
                                self.i += 6;
                                let combined =
                                    0x10000u32 + ((cp - 0xD800) << 10) + (low_cp - 0xDC00);
                                out.push(
                                    char::from_u32(combined)
                                        .ok_or(JsonError::BadEscape(escape_start))?,
                                );
                            } else if (0xDC00..=0xDFFF).contains(&cp) {
                                // Lone low surrogate: error
                                return Err(JsonError::BadEscape(escape_start));
                            } else {
                                // Normal BMP character
                                out.push(
                                    char::from_u32(cp).ok_or(JsonError::BadEscape(escape_start))?,
                                );
                            }
                        }
                        _ => return Err(JsonError::BadEscape(self.i)),
                    }
                }
                0x00..=0x1f => return Err(JsonError::UnexpectedChar(self.i - 1)),
                _ => {
                    // copy one UTF-8 scalar
                    let start = self.i - 1;
                    let len = utf8_len(c).ok_or(JsonError::UnexpectedChar(start))?;
                    let end = start + len;
                    let s = core::str::from_utf8(
                        self.b.get(start..end).ok_or(JsonError::UnexpectedEof)?,
                    )
                    .map_err(|_| JsonError::UnexpectedChar(start))?;
                    out.push_str(s);
                    self.i = end;
                }
            }
        }
    }
    fn num(&mut self) -> Result<Value, JsonError> {
        let start = self.i;
        if self.peek() == Some(b'-') {
            self.i += 1;
        }
        match self.peek() {
            Some(b'0') => {
                self.i += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(JsonError::BadNumber(start));
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.i += 1;
                }
            }
            _ => return Err(JsonError::BadNumber(start)),
        }
        if self.peek() == Some(b'.') {
            self.i += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::BadNumber(start));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            self.i += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.i += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(JsonError::BadNumber(start));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.i += 1;
            }
        }
        let s = core::str::from_utf8(&self.b[start..self.i])
            .map_err(|_| JsonError::BadNumber(start))?;
        s.parse::<f32>()
            .map(Value::Num)
            .map_err(|_| JsonError::BadNumber(start))
    }
}

fn utf8_len(first: u8) -> Option<usize> {
    match first {
        0x00..=0x7f => Some(1),
        0xc0..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf7 => Some(4),
        _ => None,
    }
}

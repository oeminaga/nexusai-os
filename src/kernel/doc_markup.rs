//! Tags, attributes, entities and character sets of HTML and XML: child of
//! `doc_text.rs` (2026-12-29).  One forgiving reader for both: it never fails
//! and always moves on, so damaged markup costs what it covers, no more.

use alloc::borrow::Cow;
use alloc::string::String;

use super::{DocError, Out, Space};

const TICK_EVERY: usize = 64 * 1024;

pub enum Token<'a> {
    /// Name, attributes, and whether it closes itself (`<br/>`).
    Open(&'a str, &'a str, bool),
    Close(&'a str),
    /// The flag: entities in it stand for characters.
    Text(&'a str, bool),
}

pub struct Tokens<'a> {
    s: &'a str,
    pos: usize,
    xml: bool,
    next_tick: usize,
}

impl<'a> Tokens<'a> {
    pub fn new(s: &'a str, xml: bool) -> Self {
        Self {
            s,
            pos: 0,
            xml,
            next_tick: 0,
        }
    }

    fn rest(&self) -> &'a str {
        self.s.get(self.pos..).unwrap_or("")
    }

    /// Take everything before `end`, and `end` itself.
    fn until(&mut self, end: &str) -> &'a str {
        let rest = self.rest();
        let n = rest.find(end).unwrap_or(rest.len());
        self.pos += (n + end.len()).min(rest.len());
        &rest[..n]
    }

    /// Where the next token starts, in bytes.
    pub fn at(&self) -> usize {
        self.pos
    }

    /// Skip to the end tag of `name`: what is inside is not markup.
    pub fn skip_raw(&mut self, name: &str) {
        let b = self.rest().as_bytes();
        let n = name.len();
        let mut at = 0;
        while let Some(i) = b[at..].iter().position(|c| *c == b'<') {
            at += i;
            let tag = b.get(at + 2..at + 2 + n);
            if b.get(at + 1) == Some(&b'/')
                && tag.is_some_and(|t| t.eq_ignore_ascii_case(name.as_bytes()))
            {
                self.pos += at;
                return;
            }
            at += 1;
        }
        self.pos = self.s.len();
    }

    pub fn next(&mut self, tick: &mut dyn FnMut() -> bool) -> Result<Option<Token<'a>>, DocError> {
        loop {
            if self.pos >= self.next_tick {
                self.next_tick = self.pos + TICK_EVERY;
                if tick() {
                    return Err(DocError::Cancelled);
                }
            }
            let rest = self.rest();
            if rest.is_empty() {
                return Ok(None);
            }
            if rest.starts_with("<!--") {
                self.pos += 4;
                self.until("-->");
            } else if self.xml && rest.starts_with("<![CDATA[") {
                self.pos += 9;
                return Ok(Some(Token::Text(self.until("]]>"), false)));
            } else if rest.starts_with("<!") || rest.starts_with("<?") {
                self.until(">");
            } else if rest.strip_prefix("</").is_some_and(starts_name) {
                self.pos += 2;
                return Ok(Some(Token::Close(name_of(self.until(">")))));
            } else if rest.strip_prefix('<').is_some_and(starts_name) {
                self.pos += 1;
                let whole = self.tag();
                let name = name_of(whole);
                let closed = whole.ends_with('/');
                return Ok(Some(Token::Open(name, &whole[name.len()..], closed)));
            } else {
                // A `<` that starts no tag is a character.
                let first = rest.chars().next().map_or(1, char::len_utf8);
                let n = rest[first..].find('<').map_or(rest.len(), |i| i + first);
                self.pos += n;
                return Ok(Some(Token::Text(&rest[..n], true)));
            }
        }
    }

    /// The inside of a start tag; a `>` in a quoted value does not end it.
    fn tag(&mut self) -> &'a str {
        let rest = self.rest();
        let (mut quote, mut value) = (0u8, false);
        for (i, b) in rest.bytes().enumerate() {
            if quote != 0 {
                if b == quote {
                    quote = 0;
                }
            } else if b == b'>' {
                self.pos += i + 1;
                return &rest[..i];
            } else if value && (b == b'"' || b == b'\'') {
                quote = b;
                value = false;
            } else if !b.is_ascii_whitespace() {
                value = b == b'=';
            }
        }
        self.pos = self.s.len();
        rest
    }
}

fn starts_name(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphabetic())
}

fn name_of(tag: &str) -> &str {
    let end = |c: char| c.is_ascii_whitespace() || c == '/';
    tag.split(end).next().unwrap_or("")
}

/// `w:p` -> `p`.
pub fn local(name: &str) -> &str {
    name.rsplit(':').next().unwrap_or(name)
}

/// The raw value of the first attribute whose name `wanted` accepts.
fn find(mut s: &str, wanted: impl Fn(&str) -> bool) -> Option<&str> {
    loop {
        s = s.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == '/');
        if s.is_empty() {
            return None;
        }
        let end = |c: char| c.is_ascii_whitespace() || c == '=';
        // A stray `=` in front is part of the name, as in browsers.
        let n = s
            .char_indices()
            .skip(1)
            .find(|(_, c)| end(*c))
            .map_or(s.len(), |(i, _)| i);
        let name = &s[..n];
        s = s[n..].trim_start_matches(|c: char| c.is_ascii_whitespace());
        let mut value = "";
        if let Some(v) = s.strip_prefix('=') {
            let v = v.trim_start_matches(|c: char| c.is_ascii_whitespace());
            let quote = v.chars().next().filter(|c| matches!(c, '"' | '\''));
            if let Some(q) = quote {
                (value, s) = v[1..].split_once(q).unwrap_or((&v[1..], ""));
            } else {
                let n = v.find(|c: char| c.is_ascii_whitespace());
                (value, s) = v.split_at(n.unwrap_or(v.len()));
            }
        }
        if wanted(name) {
            return Some(value);
        }
    }
}

/// HTML attribute, in any case.
pub fn attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    find(attrs, |n| n.eq_ignore_ascii_case(name))
}

/// XML attribute without its namespace prefix; `r:id` is [`relation`].
pub fn value<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    find(attrs, |n| local(n) == name)
}

/// `r:id`, `r:embed`, whatever the prefix; never a plain `id`.
pub fn relation<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    find(attrs, |n| n.contains(':') && local(n) == name)
}

/// Text with its entities replaced, into `out`.
pub fn put(out: &mut Out, mut s: &str, entities: bool, mode: Space) -> Result<(), DocError> {
    while let Some(i) = s.find('&').filter(|_| entities) {
        out.put(&s[..i], mode)?;
        s = &s[i..];
        let (c, n) = entity(s).unwrap_or(('&', 1));
        out.put(c.encode_utf8(&mut [0; 4]), mode)?;
        s = &s[n..];
    }
    out.put(s, mode)
}

/// Text with its entities replaced, white space as it is; other control
/// characters are left out.
pub fn plain(mut s: &str, entities: bool, out: &mut String) {
    while let Some(c) = s.chars().next() {
        let (c, n) = Some(s)
            .filter(|_| entities && c == '&')
            .and_then(entity)
            .unwrap_or((c, c.len_utf8()));
        s = &s[n..];
        if !c.is_control() || matches!(c, '\n' | '\t') {
            out.push(c);
        }
    }
}

/// A short value (title, address) with its entities replaced, on one line.
pub fn short(mut s: &str, most: usize) -> String {
    let mut out = String::new();
    while let Some(c) = s.chars().next() {
        let (c, n) = entity(s).unwrap_or((c, c.len_utf8()));
        s = &s[n..];
        let c = if c.is_whitespace() { ' ' } else { c };
        if c.is_control() || (c == ' ' && (out.is_empty() || out.ends_with(' '))) {
            continue;
        }
        if out.len() + c.len_utf8() > most {
            break;
        }
        out.push(c);
    }
    out.truncate(out.trim_end().len());
    out
}

/// The character `s` starts with an entity for, and the entity's length.
fn entity(s: &str) -> Option<(char, usize)> {
    let body = s.strip_prefix('&')?;
    let end = body.bytes().take(12).position(|b| b == b';')?;
    let name = &body[..end];
    let code = if let Some(n) = name.strip_prefix('#') {
        let n = match n.strip_prefix(['x', 'X']) {
            Some(h) => u32::from_str_radix(h, 16),
            None => n.parse(),
        }
        .ok()?;
        // Pages say 150 and mean the dash of Windows-1252.
        match n {
            128..=159 => u32::from(WINDOWS[n as usize - 128]),
            _ => n,
        }
    } else if name == "apos" {
        39
    } else {
        let i = NAMES.binary_search_by(|(n, _)| (*n).cmp(name)).ok()?;
        u32::from(NAMES[i].1)
    };
    Some((char::from_u32(code).unwrap_or('\u{fffd}'), end + 2))
}

/// A file of Word or `PowerPoint` as text: UTF-8, or UTF-16 with its mark.
pub fn decode_xml(data: &[u8]) -> Result<Cow<'_, str>, DocError> {
    match data {
        [0xff, 0xfe, ..] | [0xfe, 0xff, ..] | [0xef, 0xbb, 0xbf, ..] => decode(data),
        _ => lossy(data),
    }
}

/// The page as text.  It names its character set; one that does not is
/// UTF-8 when it reads as that, else Windows-1252, as in browsers.
pub fn decode(data: &[u8]) -> Result<Cow<'_, str>, DocError> {
    match data {
        [0xff, 0xfe, rest @ ..] => return wide(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => return wide(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => return lossy(rest),
        _ => {}
    }
    let named = charset(&data[..data.len().min(4096)]);
    let named = core::str::from_utf8(named).unwrap_or("?");
    let is = |names: &[&str]| names.iter().any(|n| n.eq_ignore_ascii_case(named));
    if is(&["utf-8", "utf8"]) {
        return lossy(data);
    }
    // An escape character would switch sets in the middle (ISO-2022).
    let plain = data.is_ascii() && !data.contains(&0x1b);
    let windows = is(&[
        "windows-1252",
        "cp1252",
        "iso-8859-1",
        "latin1",
        "us-ascii",
        "ascii",
    ]);
    if !windows && !named.is_empty() && !plain {
        return Err(DocError::Charset);
    }
    if !windows || plain {
        if let Ok(s) = core::str::from_utf8(data) {
            return Ok(Cow::Borrowed(s));
        }
    }
    let mut out = String::new();
    let more = data.iter().filter(|b| !b.is_ascii()).count() * 2;
    out.try_reserve_exact(data.len() + more)
        .map_err(|_| DocError::NoMemory)?;
    out.extend(data.iter().map(|b| match b {
        128..=159 => char::from_u32(u32::from(WINDOWS[usize::from(*b) - 128])).unwrap_or(' '),
        _ => char::from(*b),
    }));
    Ok(Cow::Owned(out))
}

/// The name behind `charset=` or `encoding=`, or nothing.
fn charset(head: &[u8]) -> &[u8] {
    for key in [&b"charset"[..], b"encoding"] {
        let same = |w: &[u8]| w.eq_ignore_ascii_case(key);
        let mut from = 0;
        while let Some(i) = head[from..].windows(key.len()).position(same) {
            from += i + key.len();
            let Some(v) = head[from..].trim_ascii_start().strip_prefix(b"=") else {
                continue;
            };
            let v = v.trim_ascii_start();
            let v = v.strip_prefix(b"\"").or(v.strip_prefix(b"'")).unwrap_or(v);
            let ok = |b: &u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':');
            return &v[..v.iter().position(|b| !ok(b)).unwrap_or(v.len())];
        }
    }
    &[]
}

/// Broken bytes become U+FFFD.
fn lossy(data: &[u8]) -> Result<Cow<'_, str>, DocError> {
    if let Ok(s) = core::str::from_utf8(data) {
        return Ok(Cow::Borrowed(s));
    }
    let bad = data.iter().filter(|b| !b.is_ascii()).count();
    let mut out = String::new();
    out.try_reserve_exact(data.len() + 2 * bad)
        .map_err(|_| DocError::NoMemory)?;
    for chunk in data.utf8_chunks() {
        out.push_str(chunk.valid());
        if !chunk.invalid().is_empty() {
            out.push('\u{fffd}');
        }
    }
    Ok(Cow::Owned(out))
}

fn wide(data: &[u8], unit: fn([u8; 2]) -> u16) -> Result<Cow<'_, str>, DocError> {
    let mut out = String::new();
    out.try_reserve_exact(data.len() / 2 * 3)
        .map_err(|_| DocError::NoMemory)?;
    let units = data.chunks_exact(2).map(|b| unit([b[0], b[1]]));
    out.extend(char::decode_utf16(units).map(|c| c.unwrap_or('\u{fffd}')));
    Ok(Cow::Owned(out))
}

/// Bytes 0x80..0x9f of Windows-1252.
#[rustfmt::skip]
const WINDOWS: [u16; 32] = [
    0x20ac, 0xfffd, 0x201a, 0x0192, 0x201e, 0x2026, 0x2020, 0x2021,
    0x02c6, 0x2030, 0x0160, 0x2039, 0x0152, 0xfffd, 0x017d, 0xfffd,
    0xfffd, 0x2018, 0x2019, 0x201c, 0x201d, 0x2022, 0x2013, 0x2014,
    0x02dc, 0x2122, 0x0161, 0x203a, 0x0153, 0xfffd, 0x017e, 0x0178,
];

/// The named characters of HTML 4, sorted by byte.
#[rustfmt::skip]
const NAMES: &[(&str, u16)] = &[
    ("AElig", 0xc6), ("Aacute", 0xc1), ("Acirc", 0xc2), ("Agrave", 0xc0), ("Alpha", 0x391),
    ("Aring", 0xc5), ("Atilde", 0xc3), ("Auml", 0xc4), ("Beta", 0x392), ("Ccedil", 0xc7),
    ("Chi", 0x3a7), ("Dagger", 0x2021), ("Delta", 0x394), ("ETH", 0xd0), ("Eacute", 0xc9),
    ("Ecirc", 0xca), ("Egrave", 0xc8), ("Epsilon", 0x395), ("Eta", 0x397), ("Euml", 0xcb),
    ("Gamma", 0x393), ("Iacute", 0xcd), ("Icirc", 0xce), ("Igrave", 0xcc), ("Iota", 0x399),
    ("Iuml", 0xcf), ("Kappa", 0x39a), ("Lambda", 0x39b), ("Mu", 0x39c), ("Ntilde", 0xd1),
    ("Nu", 0x39d), ("OElig", 0x152), ("Oacute", 0xd3), ("Ocirc", 0xd4), ("Ograve", 0xd2),
    ("Omega", 0x3a9), ("Omicron", 0x39f), ("Oslash", 0xd8), ("Otilde", 0xd5), ("Ouml", 0xd6),
    ("Phi", 0x3a6), ("Pi", 0x3a0), ("Prime", 0x2033), ("Psi", 0x3a8), ("Rho", 0x3a1),
    ("Scaron", 0x160), ("Sigma", 0x3a3), ("THORN", 0xde), ("Tau", 0x3a4), ("Theta", 0x398),
    ("Uacute", 0xda), ("Ucirc", 0xdb), ("Ugrave", 0xd9), ("Upsilon", 0x3a5), ("Uuml", 0xdc),
    ("Xi", 0x39e), ("Yacute", 0xdd), ("Yuml", 0x178), ("Zeta", 0x396), ("aacute", 0xe1),
    ("acirc", 0xe2), ("acute", 0xb4), ("aelig", 0xe6), ("agrave", 0xe0), ("alefsym", 0x2135),
    ("alpha", 0x3b1), ("amp", 0x26), ("and", 0x2227), ("ang", 0x2220), ("aring", 0xe5),
    ("asymp", 0x2248), ("atilde", 0xe3), ("auml", 0xe4), ("bdquo", 0x201e), ("beta", 0x3b2),
    ("brvbar", 0xa6), ("bull", 0x2022), ("cap", 0x2229), ("ccedil", 0xe7), ("cedil", 0xb8),
    ("cent", 0xa2), ("chi", 0x3c7), ("circ", 0x2c6), ("clubs", 0x2663), ("cong", 0x2245),
    ("copy", 0xa9), ("crarr", 0x21b5), ("cup", 0x222a), ("curren", 0xa4), ("dArr", 0x21d3),
    ("dagger", 0x2020), ("darr", 0x2193), ("deg", 0xb0), ("delta", 0x3b4), ("diams", 0x2666),
    ("divide", 0xf7), ("eacute", 0xe9), ("ecirc", 0xea), ("egrave", 0xe8), ("empty", 0x2205),
    ("emsp", 0x2003), ("ensp", 0x2002), ("epsilon", 0x3b5), ("equiv", 0x2261), ("eta", 0x3b7),
    ("eth", 0xf0), ("euml", 0xeb), ("euro", 0x20ac), ("exist", 0x2203), ("fnof", 0x192),
    ("forall", 0x2200), ("frac12", 0xbd), ("frac14", 0xbc), ("frac34", 0xbe), ("frasl", 0x2044),
    ("gamma", 0x3b3), ("ge", 0x2265), ("gt", 0x3e), ("hArr", 0x21d4), ("harr", 0x2194),
    ("hearts", 0x2665), ("hellip", 0x2026), ("iacute", 0xed), ("icirc", 0xee), ("iexcl", 0xa1),
    ("igrave", 0xec), ("image", 0x2111), ("infin", 0x221e), ("int", 0x222b), ("iota", 0x3b9),
    ("iquest", 0xbf), ("isin", 0x2208), ("iuml", 0xef), ("kappa", 0x3ba), ("lArr", 0x21d0),
    ("lambda", 0x3bb), ("lang", 0x2329), ("laquo", 0xab), ("larr", 0x2190), ("lceil", 0x2308),
    ("ldquo", 0x201c), ("le", 0x2264), ("lfloor", 0x230a), ("lowast", 0x2217), ("loz", 0x25ca),
    ("lrm", 0x200e), ("lsaquo", 0x2039), ("lsquo", 0x2018), ("lt", 0x3c), ("macr", 0xaf),
    ("mdash", 0x2014), ("micro", 0xb5), ("middot", 0xb7), ("minus", 0x2212), ("mu", 0x3bc),
    ("nabla", 0x2207), ("nbsp", 0xa0), ("ndash", 0x2013), ("ne", 0x2260), ("ni", 0x220b),
    ("not", 0xac), ("notin", 0x2209), ("nsub", 0x2284), ("ntilde", 0xf1), ("nu", 0x3bd),
    ("oacute", 0xf3), ("ocirc", 0xf4), ("oelig", 0x153), ("ograve", 0xf2), ("oline", 0x203e),
    ("omega", 0x3c9), ("omicron", 0x3bf), ("oplus", 0x2295), ("or", 0x2228), ("ordf", 0xaa),
    ("ordm", 0xba), ("oslash", 0xf8), ("otilde", 0xf5), ("otimes", 0x2297), ("ouml", 0xf6),
    ("para", 0xb6), ("part", 0x2202), ("permil", 0x2030), ("perp", 0x22a5), ("phi", 0x3c6),
    ("pi", 0x3c0), ("piv", 0x3d6), ("plusmn", 0xb1), ("pound", 0xa3), ("prime", 0x2032),
    ("prod", 0x220f), ("prop", 0x221d), ("psi", 0x3c8), ("quot", 0x22), ("rArr", 0x21d2),
    ("radic", 0x221a), ("rang", 0x232a), ("raquo", 0xbb), ("rarr", 0x2192), ("rceil", 0x2309),
    ("rdquo", 0x201d), ("real", 0x211c), ("reg", 0xae), ("rfloor", 0x230b), ("rho", 0x3c1),
    ("rlm", 0x200f), ("rsaquo", 0x203a), ("rsquo", 0x2019), ("sbquo", 0x201a), ("scaron", 0x161),
    ("sdot", 0x22c5), ("sect", 0xa7), ("shy", 0xad), ("sigma", 0x3c3), ("sigmaf", 0x3c2),
    ("sim", 0x223c), ("spades", 0x2660), ("sub", 0x2282), ("sube", 0x2286), ("sum", 0x2211),
    ("sup", 0x2283), ("sup1", 0xb9), ("sup2", 0xb2), ("sup3", 0xb3), ("supe", 0x2287),
    ("szlig", 0xdf), ("tau", 0x3c4), ("there4", 0x2234), ("theta", 0x3b8), ("thetasym", 0x3d1),
    ("thinsp", 0x2009), ("thorn", 0xfe), ("tilde", 0x2dc), ("times", 0xd7), ("trade", 0x2122),
    ("uArr", 0x21d1), ("uacute", 0xfa), ("uarr", 0x2191), ("ucirc", 0xfb), ("ugrave", 0xf9),
    ("uml", 0xa8), ("upsih", 0x3d2), ("upsilon", 0x3c5), ("uuml", 0xfc), ("weierp", 0x2118),
    ("xi", 0x3be), ("yacute", 0xfd), ("yen", 0xa5), ("yuml", 0xff), ("zeta", 0x3b6),
    ("zwj", 0x200d), ("zwnj", 0x200c),
];

//! `https://` addresses of PDF files (2026-12-28), pure leaf of `pdf_fetch.rs`.

/// An address taken apart; `path` starts with `/` and holds the query.
#[derive(Debug, PartialEq, Eq)]
pub struct Url<'a> {
    pub host: &'a str,
    pub port: u16,
    pub path: &'a str,
}

fn after<'a>(s: &'a str, scheme: &str) -> Option<&'a str> {
    let head = s.get(..scheme.len())?;
    head.eq_ignore_ascii_case(scheme)
        .then(|| &s[scheme.len()..])
}

/// Is this an address and not a file name?
pub fn is_url(s: &str) -> bool {
    after(s, "https://")
        .or_else(|| after(s, "http://"))
        .is_some()
}

/// Take `s` apart, or say what is wrong with it.
pub fn parse(s: &str) -> Result<Url<'_>, &'static str> {
    let Some(rest) = after(s, "https://") else {
        return Err("only https:// addresses are opened");
    };
    if s.len() > 2048 {
        return Err("the address is too long");
    }
    // The path goes into the request line as it is.
    if !s.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("write spaces and special letters of an address as %20 and so on");
    }
    let rest = rest.split('#').next().unwrap_or("");
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (server, path) = rest.split_at(end);
    if server.contains('@') {
        return Err("an address with a user name is not opened");
    }
    let path = if path.is_empty() { "/" } else { path };
    if !path.starts_with('/') {
        return Err("the address needs a / after the server name");
    }
    let (host, port) = match server.split_once(':') {
        None => (server, 443),
        Some((h, p)) => {
            let digits = p.bytes().all(|b| b.is_ascii_digit());
            let port = p.parse().ok().filter(|n| *n > 0 && digits);
            (h, port.ok_or("bad port in the address")?)
        }
    };
    let good = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_');
    if host.is_empty() || host.len() > 253 || !host.bytes().all(good) {
        return Err("bad server name in the address");
    }
    Ok(Url { host, port, path })
}

/// Does this line hold the address `url`, whole and as it is?  Also inside a
/// line of Python: `doc.text('https://a.b/c')`.
pub fn names(line: &str, url: &str) -> bool {
    is_url(url)
        && line.match_indices(url).any(|(at, _)| {
            let rest = &line[at..];
            let upto = |stop: fn(char) -> bool| &rest[..rest.find(stop).unwrap_or(rest.len())];
            let word = upto(char::is_whitespace);
            let quoted = upto(|c| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'));
            [word, bare(word), quoted].contains(&url)
        })
}

/// The parts of a line that [`names`] looks at, from each address to the next
/// space.  The rest may be a password and is not kept.
pub fn addresses(line: &str) -> impl Iterator<Item = &str> {
    line.split_whitespace().filter_map(|w| {
        let at = w
            .as_bytes()
            .windows(8)
            .position(|b| b.eq_ignore_ascii_case(b"https://"))?;
        w.get(at..)
    })
}

/// An address in a sentence without the marks that end the sentence.
pub fn bare(word: &str) -> &str {
    word.trim_end_matches([',', '.', ';', ':', '?', '!', ')', '>', '"', '\''])
}

/// `a.b.c.d` as an address.
pub fn ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0; 4];
    let mut parts = s.split('.');
    for slot in &mut out {
        let p = parts.next()?;
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = p.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}

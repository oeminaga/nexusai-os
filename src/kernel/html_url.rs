//! Addresses inside an HTML page (2026-12-29), pure leaf of the page renderer
//! (`html_page.rs`): what a link, picture or stylesheet of a page points to.
//!
//! A page has a base: an `https://` address, or the path of a local file
//! (`/dir/page.html`).  An address leads to `https://` only, a local page also
//! to files in or below its own folder; anything else is `None`, and the
//! caller shows a link that goes nowhere.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// What the downloader takes (`pdf_url::parse`).
const MAX_ADDRESS: usize = 2048;

fn cut_prefix<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    let head = s.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// The address without its `#section`, and the section.
pub fn split_fragment(s: &str) -> (&str, Option<&str>) {
    match s.split_once('#') {
        Some((a, f)) => (a, Some(f)),
        None => (s, None),
    }
}

/// `name:` in front, as in `mailto:x`; not `a/b:c`.
fn has_scheme(s: &str) -> bool {
    let Some((name, _)) = s.split_once(':') else {
        return false;
    };
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// `.` and `..`, also written `%2e`, as browsers read them.
fn dots(part: &str) -> &str {
    if part.eq_ignore_ascii_case("%2e") {
        return ".";
    }
    let two = [".%2e", "%2e.", "%2e%2e"];
    if two.iter().any(|t| part.eq_ignore_ascii_case(t)) {
        return "..";
    }
    part
}

/// `/a/./b/../c` -> `/a/c`; true when `..` would leave the top.  Two slashes
/// in a row are one for a file; a server may tell them apart.
fn tidy(path: &str, file: bool) -> (String, bool) {
    let mut parts: Vec<&str> = Vec::new();
    let mut left = false;
    let mut folder = false;
    let mut rest = path.split('/').skip(1).peekable();
    while let Some(p) = rest.next() {
        // The name of a file was decoded before: `%2e` is part of it.
        let p = if file { p } else { dots(p) };
        folder = matches!(p, "" | "." | "..");
        match p {
            "." => {}
            ".." => left |= parts.pop().is_none(),
            "" if file || rest.peek().is_none() => {}
            _ => parts.push(p),
        }
    }
    let mut out = String::new();
    for p in &parts {
        out.push('/');
        out.push_str(p);
    }
    if folder || out.is_empty() {
        out.push('/');
    }
    (out, left)
}

/// The path of an `https://` address as the server gets it, so that an app
/// that looks at the front of an address (`on_navigate`) sees where it leads.
/// `None` = `..` behind an encoded slash, which some servers follow.
fn web_path(path: &str) -> Option<String> {
    // `..` past the top stays at the top, as in browsers.
    let (path, _) = tidy(&path.replace('\\', "/"), false);
    let low = path.to_ascii_lowercase();
    let low = low.replace("%2f", "/").replace("%5c", "/");
    let hidden = low.split('/').any(|p| dots(p) == "..");
    (!hidden).then(|| encode(&path))
}

/// Spaces and letters outside ASCII as `%20` and so on.
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_graphic() && !matches!(b, b'"' | b'<' | b'>' | b'\\' | b'`') {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `%20` -> space, for a file name or section; not UTF-8 = `None`.
pub fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = b
            .get(i + 1..i + 3)
            .filter(|h| b[i] == b'%' && h.iter().all(u8::is_ascii_hexdigit))
            .and_then(|h| core::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8(out).ok()
}

/// What `rel` means on the page at `base`; the `#section` stays on it.
pub fn join(base: &str, rel: &str) -> Option<String> {
    // Pages wrap long addresses: line ends and tabs in one do not count.
    let rel: String = rel
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\n' | '\r' | '\t'))
        .collect();
    if rel.len() > MAX_ADDRESS || rel.chars().any(char::is_control) {
        return None;
    }
    let (base, _) = split_fragment(base);
    let out = if cut_prefix(&rel, "https://").is_some() {
        absolute(&rel)?
    } else if has_scheme(&rel) {
        return None;
    } else if let Some(rest) = cut_prefix(base, "https://") {
        remote(base, rest, &rel)?
    } else if base.starts_with('/') {
        return local(base, &rel);
    } else {
        // A page without an address: only its own sections.
        return rel.starts_with('#').then_some(rel);
    };
    Some(out).filter(|o| o.len() <= MAX_ADDRESS)
}

fn absolute(s: &str) -> Option<String> {
    let rest = &s["https://".len()..];
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let (server, path) = rest.split_at(end);
    let end = path.find(['?', '#']).unwrap_or(path.len());
    let (path, more) = path.split_at(end);
    let path = web_path(if path.is_empty() { "/" } else { path })?;
    Some(format!("https://{server}{path}{}", encode(more)))
}

fn remote(base: &str, rest: &str, rel: &str) -> Option<String> {
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (server, full) = rest.split_at(end);
    let path = full.split('?').next().unwrap_or("");
    let path = if path.is_empty() { "/" } else { path };
    if rel.is_empty() || rel.starts_with('#') {
        return Some(format!("{base}{}", encode(rel)));
    }
    if let Some(r) = rel.strip_prefix("//") {
        return absolute(&format!("https://{r}"));
    }
    if rel.starts_with('?') {
        return Some(format!("https://{server}{path}{}", encode(rel)));
    }
    let end = rel.find(['?', '#']).unwrap_or(rel.len());
    let (name, more) = rel.split_at(end);
    let whole = if name.starts_with(['/', '\\']) {
        String::from(name)
    } else {
        let folder = &path[..=path.rfind('/').unwrap_or(0)];
        format!("{folder}{name}")
    };
    Some(format!(
        "https://{server}{}{}",
        web_path(&whole)?,
        encode(more)
    ))
}

/// A file in or below the folder of the page, or nothing.
fn local(base: &str, rel: &str) -> Option<String> {
    let (name, section) = split_fragment(rel);
    let section = section.map(|s| format!("#{s}")).unwrap_or_default();
    if name.is_empty() {
        return Some(format!("{base}{section}"));
    }
    let name = decode(name.split('?').next().unwrap_or(""))?;
    if name.starts_with('/') || name.chars().any(char::is_control) || name.contains('\\') {
        return None;
    }
    // The app may have written it as `/a//b/../c/`.
    let (folder, out) = tidy(&base[..=base.rfind('/')?], true);
    if out {
        return None;
    }
    let (path, left) = tidy(&format!("{folder}{name}"), true);
    (!left && path.starts_with(&folder)).then(|| format!("{path}{section}"))
}

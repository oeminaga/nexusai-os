//! YAML subset for SKILL.md frontmatter: scalars, flow/block sequences, one
//! nesting level with flow-map values. Anything else is rejected so authors
//! get an error instead of silently losing fields.
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Yaml {
    Scalar(String),
    Seq(Vec<String>),
    Map(Vec<(String, Yaml)>),
}

#[derive(Debug)]
pub struct Document<'a> {
    pub front: Vec<(String, Yaml)>,
    pub body: &'a str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FmError {
    NoOpeningFence,
    NoClosingFence,
    BadLine(usize),
    DuplicateKey(usize),
    UnsupportedSyntax(usize),
}

impl Yaml {
    pub fn scalar(&self) -> Option<&str> {
        if let Yaml::Scalar(s) = self {
            Some(s)
        } else {
            None
        }
    }
    pub fn seq(&self) -> Option<&[String]> {
        if let Yaml::Seq(s) = self {
            Some(s)
        } else {
            None
        }
    }
    pub fn map(&self) -> Option<&[(String, Yaml)]> {
        if let Yaml::Map(m) = self {
            Some(m)
        } else {
            None
        }
    }
}

pub fn get<'a>(front: &'a [(String, Yaml)], key: &str) -> Option<&'a Yaml> {
    front.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn flow_seq(s: &str) -> Option<Vec<String>> {
    let inner = s.trim().strip_prefix('[')?.strip_suffix(']')?;
    if inner.trim().is_empty() {
        return Some(Vec::new());
    }
    // Flow sequences split on `,` without honoring quoted commas (subset limitation).
    Some(inner.split(',').map(|x| String::from(unquote(x))).collect())
}

fn flow_map(s: &str, line: usize) -> Result<Yaml, FmError> {
    let inner = s
        .trim()
        .strip_prefix('{')
        .and_then(|x| x.strip_suffix('}'))
        .ok_or(FmError::UnsupportedSyntax(line))?;
    let mut out = Vec::new();
    // Flow maps do not check for duplicate keys (subset limitation).
    for part in inner.split(',') {
        let (k, v) = part.split_once(':').ok_or(FmError::BadLine(line))?;
        out.push((
            String::from(unquote(k)),
            Yaml::Scalar(String::from(unquote(v))),
        ));
    }
    Ok(Yaml::Map(out))
}

fn indent(l: &str) -> usize {
    l.len() - l.trim_start_matches(' ').len()
}

// Check for tabs in leading whitespace; tabs are unsupported and cause silent
// parsing errors (e.g., "\t- item" never matches the indent=2 check).
fn has_tab_indent(l: &str) -> bool {
    for ch in l.chars() {
        if ch == '\t' {
            return true;
        }
        if ch != ' ' {
            return false;
        }
    }
    false
}

pub fn split(doc: &str) -> Result<Document<'_>, FmError> {
    let rest = doc
        .strip_prefix("---\n")
        .or_else(|| doc.strip_prefix("---\r\n"))
        .ok_or(FmError::NoOpeningFence)?;
    let close = rest
        .find("\n---\n")
        .or_else(|| rest.find("\n---\r\n"))
        .ok_or(FmError::NoClosingFence)?;
    let (front_text, after) = rest.split_at(close);
    let body = after
        .trim_start_matches('\n')
        .strip_prefix("---")
        .map_or("", |b| b.trim_start_matches(['\r', '\n']));
    let lines: Vec<&str> = front_text.lines().collect();
    let mut front: Vec<(String, Yaml)> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        let ln = i + 1;
        if l.trim().is_empty() || l.trim_start().starts_with('#') {
            i += 1;
            continue;
        }
        if has_tab_indent(l) {
            return Err(FmError::UnsupportedSyntax(ln));
        }
        if indent(l) != 0 {
            return Err(FmError::BadLine(ln));
        }
        let (k, v) = l.split_once(':').ok_or(FmError::BadLine(ln))?;
        let key = String::from(k.trim());
        if front.iter().any(|(e, _)| *e == key) {
            return Err(FmError::DuplicateKey(ln));
        }
        let v = v.trim();
        let value = if v.is_empty() {
            // block: either "- item" lines or "sub: {flow}" lines, all at indent 2
            let mut seq = Vec::new();
            let mut map = Vec::new();
            // Continue while there are indented lines (2+ spaces) or tab-indented lines (error case).
            while i + 1 < lines.len() && (indent(lines[i + 1]) >= 2 || has_tab_indent(lines[i + 1]))
            {
                i += 1;
                let sl = lines[i];
                let sln = i + 1;
                // Skip empty lines and comments in nested blocks (same as top-level).
                if sl.trim().is_empty() || sl.trim_start().starts_with('#') {
                    continue;
                }
                if has_tab_indent(sl) {
                    return Err(FmError::UnsupportedSyntax(sln));
                }
                if indent(sl) != 2 {
                    return Err(FmError::UnsupportedSyntax(sln));
                }
                let t = sl.trim();
                if let Some(item) = t.strip_prefix("- ") {
                    seq.push(String::from(unquote(item)));
                } else {
                    let (sk, sv) = t.split_once(':').ok_or(FmError::BadLine(sln))?;
                    let sv = sv.trim();
                    if sv.is_empty() {
                        return Err(FmError::UnsupportedSyntax(sln));
                    }
                    // Nested maps do not check for duplicate keys (subset limitation).
                    let val = if sv.starts_with('{') {
                        flow_map(sv, sln)?
                    } else if sv.starts_with('[') {
                        Yaml::Seq(flow_seq(sv).ok_or(FmError::BadLine(sln))?)
                    } else {
                        Yaml::Scalar(String::from(unquote(sv)))
                    };
                    map.push((String::from(sk.trim()), val));
                }
            }
            // Both empty = error: the key had no value and no nested content.
            match (seq.is_empty(), map.is_empty()) {
                (false, true) => Yaml::Seq(seq),
                (true, false) => Yaml::Map(map),
                (true, true) => return Err(FmError::BadLine(ln)),
                (false, false) => return Err(FmError::UnsupportedSyntax(ln)),
            }
        } else if v.starts_with('[') {
            Yaml::Seq(flow_seq(v).ok_or(FmError::BadLine(ln))?)
        } else if v.starts_with('{') {
            flow_map(v, ln)?
        } else {
            Yaml::Scalar(String::from(unquote(v)))
        };
        front.push((key, value));
        i += 1;
    }
    Ok(Document { front, body })
}

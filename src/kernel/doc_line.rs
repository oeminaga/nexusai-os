//! The line of the `pdf` and `doc` verbs (moved out of `pdf_cli.rs` on
//! 2026-12-29): what is asked of which file, what of it the agent may run by
//! itself ([`agent_reads`]), and the search in one file ([`Finder`]).
//!
//! `doc` takes a `.pdf` too and hands it to the PDF reader: the agent then has
//! one set of tools for every document, and a small model no wrong one to pick.
//!
//! Pure: no file, no console.  Host tests in `tests/doc_text_tests.rs`.

use alloc::string::String;
use alloc::vec::Vec;

use super::pdf_url;

const USAGE: &str = "pdf: usage pdf info|text|tables|figures|index <file.pdf|https://..> [page|a-b] [layout] [to <out.csv|folder>] | pdf find <file.pdf> <words> | pdf save <file.pdf> <out.txt> [page|a-b] [layout] | pdf fetch <https://..> <out.pdf>";

const DOC_USAGE: &str = "doc: usage doc info|text|tables|pictures|index <file.html|.docx|.pptx|.pdf|https://..> [slide|a-b] [to <out.csv|folder>] | doc find <file> <words> | doc save <file> <out.txt> [slide|a-b] | doc fetch <https://..> <out>";

/// Which files a line is about.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Pdf,
    /// HTML, Word, `PowerPoint`.
    Doc,
}

impl Family {
    pub fn name(self) -> &'static str {
        match self {
            Self::Pdf => "pdf",
            Self::Doc => "doc",
        }
    }

    fn usage(self) -> &'static str {
        match self {
            Self::Pdf => USAGE,
            Self::Doc => DOC_USAGE,
        }
    }

    /// Endings of the names of such files, in small letters.
    fn endings(self) -> &'static [&'static [u8]] {
        match self {
            Self::Pdf => &[b".pdf"],
            Self::Doc => &[
                b".html", b".htm", b".xhtml", b".docx", b".docm", b".pptx", b".pptm", b".ppsx",
                // The PDF reader takes the first; the others are refused, but
                // by name and not for a space in it.
                b".pdf", b".doc", b".ppt",
            ],
        }
    }

    fn ends(self, name: &[u8]) -> bool {
        let same = |e: &&[u8]| {
            name.len()
                .checked_sub(e.len())
                .is_some_and(|i| name[i..].eq_ignore_ascii_case(e))
        };
        self.endings().iter().any(same)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Verb {
    Info,
    Text,
    Save,
    Index,
    Tables,
    /// The lines that hold some words.
    Find,
    /// `pictures` of the verb `doc`.
    Figures,
    Fetch,
}

pub struct Request<'a> {
    pub family: Family,
    pub verb: Verb,
    /// A path, or an address ([`is_url`]).
    pub file: &'a [u8],
    /// Empty: nothing is written.
    pub out: &'a [u8],
    /// First and last page, from 1.
    pub pages: (usize, usize),
    /// `layout` of the verb `pdf`.
    pub layout: bool,
    /// What `find` looks for.
    pub words: &'a str,
}

fn word(s: &[u8]) -> (&[u8], &[u8]) {
    let s = s.trim_ascii();
    let end = s.iter().position(|b| *b == b' ').unwrap_or(s.len());
    (&s[..end], s[end..].trim_ascii())
}

/// A file name at the start of `s`.  Names of PDFs often hold spaces: one in
/// quotes is taken whole, else it goes on to the first word ending in `.pdf`
/// (or what such files end in).
fn file_name(family: Family, s: &[u8]) -> (&[u8], &[u8]) {
    let s = s.trim_ascii();
    if is_url(s) {
        return word(s);
    }
    if let [b'"', rest @ ..] = s {
        if let Some(q) = rest.iter().position(|b| *b == b'"') {
            return (&rest[..q], rest[q + 1..].trim_ascii());
        }
    }
    for i in 1..=s.len() {
        if s.get(i).is_none_or(|b| *b == b' ') && family.ends(&s[..i]) {
            return (&s[..i], s[i..].trim_ascii());
        }
    }
    word(s)
}

/// The first document a sentence names: what stands before it, its name and
/// what follows.  The name begins with `/` (then it may hold spaces) or is one
/// word, or stands in quotes.  An `https://` address counts whatever its end.
#[must_use]
pub fn name_in(line: &str) -> Option<(&str, &str, &str)> {
    let mut at = 0;
    for word in line.split(' ') {
        let start = at;
        at += word.len() + 1;
        let rest = &line[start..];
        let open = word.trim_start_matches(['"', '\'', '(', '<']);
        if pdf_url::is_url(open) {
            let from = start + word.len() - open.len();
            let to = from + pdf_url::bare(open).len();
            return Some((&line[..from], &line[from..to], &line[to..]));
        }
        let quoted = rest.strip_prefix('"').and_then(|r| r.split_once('"'));
        if let Some((name, after)) = quoted {
            if Family::Doc.ends(name.as_bytes()) {
                return Some((&line[..start], name, after));
            }
            continue;
        }
        let bare = |w: &str| {
            w.trim_end_matches([',', '.', ';', ':', '?', '!', ')', '"', '\''])
                .len()
        };
        if word.starts_with('/') {
            // Up to the first word that ends like a document, but not over
            // another path.
            let mut end = 0;
            for (i, w) in rest.split(' ').enumerate() {
                if i > 0 && w.starts_with('/') {
                    break;
                }
                let n = end + bare(w);
                if Family::Doc.ends(&rest.as_bytes()[..n]) {
                    return Some((&line[..start], &rest[..n], &rest[n..]));
                }
                end += w.len() + 1;
            }
        } else {
            let n = bare(word);
            if n > 5 && Family::Doc.ends(&word.as_bytes()[..n]) {
                return Some((&line[..start], &rest[..n], &rest[n..]));
            }
        }
    }
    None
}

pub fn is_url(s: &[u8]) -> bool {
    core::str::from_utf8(s).is_ok_and(pdf_url::is_url)
}

fn page_range(s: &[u8]) -> Option<(usize, usize)> {
    let s = core::str::from_utf8(s).ok()?;
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let (a, b) = (a.parse().ok()?, b.parse().ok()?);
    (a >= 1 && a <= b).then_some((a, b))
}

pub fn parse(family: Family, args: &[u8]) -> Result<Request<'_>, &'static str> {
    let usage = family.usage();
    let (sub, rest) = word(args);
    let verb = match sub {
        b"info" => Verb::Info,
        b"text" => Verb::Text,
        b"save" => Verb::Save,
        b"index" => Verb::Index,
        b"tables" => Verb::Tables,
        b"find" => Verb::Find,
        b"figures" if family == Family::Pdf => Verb::Figures,
        b"pictures" => Verb::Figures,
        b"fetch" => Verb::Fetch,
        _ => return Err(usage),
    };
    let (file, mut rest) = file_name(family, rest);
    if file.is_empty() {
        return Err(usage);
    }
    if family == Family::Doc && !is_url(file) && Family::Pdf.ends(file) {
        return parse(Family::Pdf, args);
    }
    let mut out: &[u8] = &[];
    if verb == Verb::Fetch {
        if !is_url(file) {
            return Err(usage);
        }
        (out, rest) = file_name(family, rest);
        if out.is_empty() || !rest.is_empty() {
            return Err(usage);
        }
    }
    if verb == Verb::Save {
        (out, rest) = word(rest);
        if out.is_empty() {
            return Err(usage);
        }
        if family.ends(out) {
            return Err(match family {
                Family::Pdf => "pdf: the output is a text file; its name may not end in .pdf",
                Family::Doc => {
                    "doc: the output is a text file; its name may not end like the document's"
                }
            });
        }
    }
    let mut req = Request {
        family,
        verb,
        file,
        out,
        pages: (1, usize::MAX),
        layout: false,
        words: "",
    };
    if verb == Verb::Find {
        req.words = core::str::from_utf8(rest)
            .unwrap_or("")
            .trim_matches(['"', ' ']);
        if req.words.is_empty() {
            return Err(usage);
        }
        return Ok(req);
    }
    while !rest.is_empty() {
        let (w, more) = word(rest);
        if w == b"layout" && family == Family::Pdf {
            req.layout = true;
        } else if w == b"to" && matches!(verb, Verb::Tables | Verb::Figures) {
            // The rest of the line: names may hold spaces.
            req.out = more.trim_ascii_end();
            if let [b'"', name @ .., b'"'] = req.out {
                req.out = name;
            }
            if req.out.is_empty() || family.ends(req.out) {
                return Err(usage);
            }
            break;
        } else {
            req.pages = page_range(w).ok_or(usage)?;
        }
        rest = more;
    }
    Ok(req)
}

/// May the agent run this line at its lowest tier, like `cat`?  Only what reads
/// a document and prints it, from this device or an address: which servers the
/// agent reaches is decided in `pdf_fetch.rs`.  A file written, the `rag` store
/// and every line that does not parse are not here.
#[must_use]
pub fn agent_reads(verb: &[u8], args: &[u8]) -> bool {
    let family = match verb {
        b"pdf" => Family::Pdf,
        b"doc" => Family::Doc,
        _ => return false,
    };
    parse(family, args).is_ok_and(|r| {
        let reads = match r.verb {
            Verb::Info | Verb::Text | Verb::Find | Verb::Tables | Verb::Figures => true,
            Verb::Save | Verb::Index | Verb::Fetch => false,
        };
        reads && r.out.is_empty()
    })
}

/// Does this step print what a document says?  Its answer then needs more of
/// the output than a status line's (`agent_plan::document_excerpt`).
#[must_use]
pub fn prints_content(command: &str) -> bool {
    let (verb, args) = word(command.as_bytes());
    let family = match verb {
        b"pdf" => Family::Pdf,
        b"doc" => Family::Doc,
        _ => return false,
    };
    parse(family, args)
        .is_ok_and(|r| matches!(r.verb, Verb::Text | Verb::Find | Verb::Tables) && r.out.is_empty())
}

/// Passages `find` prints.
const PASSAGES: usize = 5;
/// Characters of a passage: before the first word found, and in all.
const LEAD: usize = 60;
const PASSAGE: usize = 240;
const MAX_WORDS: usize = 12;

/// Printed instead of passages; the console asks no model after it.
pub const NOT_THERE: &str = "these words are not in the text";

/// A line that holds some of the words.
#[derive(Debug, PartialEq, Eq)]
pub struct Passage {
    /// Page or slide, from 1.
    pub part: usize,
    pub text: String,
    score: usize,
}

/// The lines of a document that hold most of some words, the best first.
/// A word counts by its length, so "the" never outweighs "dosage" and no list
/// of common words is needed.
pub struct Finder {
    words: Vec<Vec<char>>,
    best: Vec<Passage>,
    /// Lines with at least one word.
    pub lines: usize,
}

fn small(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn position(line: &[char], word: &[char]) -> Option<usize> {
    // At the start of a word: "art" is not in "chart", "dose" is in "doses".
    (0..line.len().saturating_sub(word.len() - 1))
        .find(|&i| (i == 0 || !line[i - 1].is_alphanumeric()) && line[i..].starts_with(word))
}

impl Finder {
    #[must_use]
    pub fn new(words: &str) -> Self {
        let all: Vec<Vec<char>> = words
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .take(MAX_WORDS)
            .map(|w| {
                let mut w: Vec<char> = w.chars().map(small).collect();
                // "alarms" finds "alarm" too.
                if w.len() > 4 && w.ends_with(&['s']) && !w.ends_with(&['s', 's']) {
                    w.pop();
                }
                w
            })
            .collect();
        // Short words only count when there is nothing else to look for.
        let long = |w: &Vec<char>| w.len() > 2 || w.iter().any(|c| c.is_numeric());
        let keep = all.iter().any(long);
        let words = all.into_iter().filter(|w| !keep || long(w)).collect();
        Self {
            words,
            best: Vec::new(),
            lines: 0,
        }
    }

    pub fn line(&mut self, part: usize, line: &str) {
        let chars: Vec<char> = line.trim().chars().collect();
        let low: Vec<char> = chars.iter().copied().map(small).collect();
        let (mut score, mut first) = (0, usize::MAX);
        for w in &self.words {
            if let Some(at) = position(&low, w) {
                score += w.len();
                first = first.min(at);
            }
        }
        if score == 0 {
            return;
        }
        self.lines += 1;
        // Equal ones stay in the order of the document.
        let at = self.best.partition_point(|p| p.score >= score);
        if at >= PASSAGES {
            return;
        }
        let from = if chars.len() <= PASSAGE {
            0
        } else {
            first.saturating_sub(LEAD)
        };
        let mut text = String::new();
        if from > 0 {
            text.push_str("...");
        }
        text.extend(chars.iter().skip(from).take(PASSAGE));
        if chars.len() > from + PASSAGE {
            text.push_str("...");
        }
        self.best.insert(at, Passage { part, text, score });
        self.best.truncate(PASSAGES);
    }

    #[must_use]
    pub fn passages(&self) -> &[Passage] {
        &self.best
    }
}

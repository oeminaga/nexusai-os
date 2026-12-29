//! A typed request that names a document file -> the command that reads it
//! (2026-12-29).
//!
//! With the real 1.5B model (QEMU, that day) the tools alone were not enough:
//! it wrote `/var/ docs/manual. html` for the path, most questions never
//! reached the planner, and one was answered from nothing at all ("a red light
//! typically indicates an error", the file says "the line is blocked").  So the
//! device takes the path as typed and picks the command from the words; the
//! model only words the answer, over what was read.
//!
//! Understood whole or not at all: a request for more than reading (`other` in
//! the word file), about two files, or without a word that asks, is `None`.
//! Pure; host tests in `tests/doc_text_tests.rs`.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use super::doc_line::{is_url, name_in};

const WORDS: &str = include_str!("../../assets/agent/document_words.txt");
/// The argument of a tool (`agent_tools::render_command`).
const ARG_MAX: usize = 128;

/// One tool and its argument.
#[derive(Debug, PartialEq, Eq)]
pub struct Ask {
    pub tool: &'static str,
    pub arg: String,
}

fn listed(list: &str, word: &str) -> bool {
    WORDS
        .lines()
        .find_map(|l| l.strip_prefix(list)?.strip_prefix(':'))
        .is_some_and(|l| l.split_whitespace().any(|w| w.eq_ignore_ascii_case(word)))
}

fn is_range(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_digit())
        && word.bytes().all(|b| b.is_ascii_digit() || b == b'-')
}

/// What `line` asks of the one document it names.
#[must_use]
pub fn understand(line: &str) -> Option<Ask> {
    let (before, file, after) = name_in(line)?;
    // An address needs a person's own command, two files need a plan.
    if is_url(file.as_bytes()) || name_in(after).is_some() || line.contains("://") {
        return None;
    }
    // The next word goes with a name in quotes, not with the request.
    let rest = format!("{before} {after}");
    let words: Vec<&str> = rest
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '/'))
        .map(|w| w.trim_matches(|c: char| !c.is_alphanumeric()))
        .map(|w| w.strip_suffix("'s").unwrap_or(w))
        .filter(|w| !w.is_empty())
        .collect();
    let any = |list: &str| words.iter().any(|w| listed(list, w));
    if any("other") {
        return None;
    }
    let pages = words
        .windows(2)
        .find(|w| {
            ["page", "pages", "slide", "slides"]
                .iter()
                .any(|p| w[0].eq_ignore_ascii_case(p))
                && is_range(w[1])
        })
        .map(|w| w[1]);
    let known = ["summary", "read", "tables", "count", "find", "plain"];
    let wanted: Vec<&str> = words
        .iter()
        .copied()
        .filter(|w| Some(*w) != pages && !known.iter().any(|l| listed(l, w)))
        .collect();
    let on = |tool, pages: Option<&str>| {
        let arg = pages.map_or_else(|| String::from(file), |p| format!("{file} {p}"));
        (arg.len() <= ARG_MAX).then_some(Ask { tool, arg })
    };
    // "summarize the long report": a summary is of the file, whatever else is said.
    let summary = words
        .iter()
        .any(|w| listed("summary", w) && !w.eq_ignore_ascii_case("about"));
    if summary {
        return on("doc_text", pages);
    }
    if wanted.is_empty() {
        return if any("tables") {
            on("doc_tables", pages)
        } else if any("count") {
            on("doc_info", None)
        } else if any("summary") || any("read") || any("find") {
            on("doc_text", pages)
        } else {
            None
        };
    }
    if !(any("find") || any("summary") || any("read") || any("tables") || any("count")) {
        return None;
    }
    let mut arg = String::from(file);
    for w in wanted {
        if arg.len() + 1 + w.len() > ARG_MAX {
            break;
        }
        arg.push(' ');
        arg.push_str(w);
    }
    (arg.len() > file.len()).then_some(Ask {
        tool: "doc_find",
        arg,
    })
}

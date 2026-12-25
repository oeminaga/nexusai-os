//! Shell-style console pipelines and `ifconfig` rendering (2026-11-21).
//!
//! A typed line such as `ifconfig eth0 | grep media` used to fall through to
//! chat, where the model *described* the command instead of running it.  The
//! console now runs it the way a Unix shell does: the left-hand command
//! executes with its output captured, and the stages after each `|` filter
//! that output line by line.
//!
//! This file is the pure half — parsing, filtering and text layout — so it is
//! host-tested.  `cli.rs` owns the capture and the live interface state.
//!
//! Only the standard line filters are accepted after a `|` (`grep`, `head`,
//! `tail`, `wc -l`); anything else is not treated as a pipeline, so ordinary
//! sentences and Python text that happen to contain `|` keep their old route.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// Usage text shared by the parser's error results.
pub const GREP_USAGE: &str =
    "grep: usage: <command> | grep [-i] [-v] [-c] <text>  (fixed-text match, no regex)";
pub const HEAD_USAGE: &str = "head: usage: <command> | head [-n <lines>]";
pub const TAIL_USAGE: &str = "tail: usage: <command> | tail [-n <lines>]";
pub const WC_USAGE: &str = "wc: usage: <command> | wc -l";

/// One stage after a `|`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter<'a> {
    Grep {
        pattern: &'a [u8],
        ignore_case: bool,
        invert: bool,
        count: bool,
    },
    Head(usize),
    Tail(usize),
    WcLines,
}

/// Result of looking at a typed line.
#[derive(Debug, PartialEq, Eq)]
pub enum PipeParse<'a> {
    /// No `|`, or what follows a `|` is not a line filter: not ours.
    NotPipeline,
    /// `source` is the command to run; `filters` apply to its output in order.
    Run {
        source: &'a [u8],
        filters: Vec<Filter<'a>>,
    },
    /// A pipeline whose filter arguments are wrong; print the usage text.
    Usage {
        source: &'a [u8],
        message: &'static str,
    },
}

fn trim(bytes: &[u8]) -> &[u8] {
    let mut s = bytes;
    while let [first, rest @ ..] = s {
        if first.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = s {
        if last.is_ascii_whitespace() {
            s = rest;
        } else {
            break;
        }
    }
    s
}

fn split_word(bytes: &[u8]) -> (&[u8], &[u8]) {
    let s = trim(bytes);
    match s.iter().position(u8::is_ascii_whitespace) {
        Some(i) => (&s[..i], trim(&s[i..])),
        None => (s, &[]),
    }
}

/// Split on `|` outside single or double quotes.
fn split_segments(line: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut quote = 0u8;
    let mut start = 0;
    for (i, &b) in line.iter().enumerate() {
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b'|' {
            out.push(trim(&line[start..i]));
            start = i + 1;
        }
    }
    out.push(trim(&line[start..]));
    out
}

fn strip_quotes(s: &[u8]) -> &[u8] {
    if s.len() >= 2 {
        let (a, b) = (s[0], s[s.len() - 1]);
        if a == b && (a == b'"' || a == b'\'') {
            return &s[1..s.len() - 1];
        }
    }
    s
}

fn parse_count(s: &[u8]) -> Option<usize> {
    if s.is_empty() || s.len() > 6 || !s.iter().all(u8::is_ascii_digit) {
        return None;
    }
    Some(s.iter().fold(0usize, |n, d| n * 10 + usize::from(d - b'0')))
}

fn parse_grep(args: &[u8]) -> Option<Filter<'_>> {
    let (mut ignore_case, mut invert, mut count) = (false, false, false);
    let mut rest = trim(args);
    loop {
        let (word, tail) = split_word(rest);
        if word == b"--" {
            rest = tail;
            break;
        }
        if word.len() < 2 || word[0] != b'-' {
            break;
        }
        for &flag in &word[1..] {
            match flag {
                b'i' => ignore_case = true,
                b'v' => invert = true,
                b'c' => count = true,
                b'F' => {}
                _ => return None,
            }
        }
        rest = tail;
    }
    let pattern = strip_quotes(trim(rest));
    if pattern.is_empty() {
        return None;
    }
    Some(Filter::Grep {
        pattern,
        ignore_case,
        invert,
        count,
    })
}

/// `""` → 10, `-n 5`, `-n5`, `-5`.
fn parse_line_count(args: &[u8]) -> Option<usize> {
    let args = trim(args);
    if args.is_empty() {
        return Some(10);
    }
    let (word, tail) = split_word(args);
    if word == b"-n" {
        let (n, extra) = split_word(tail);
        return if extra.is_empty() {
            parse_count(n)
        } else {
            None
        };
    }
    if !tail.is_empty() || word.len() < 2 || word[0] != b'-' {
        return None;
    }
    parse_count(word.strip_prefix(b"-n").unwrap_or(&word[1..]))
}

/// Classify a typed line.  The caller still decides whether `source` names a
/// command it is willing to run.
pub fn parse_pipeline(line: &[u8]) -> PipeParse<'_> {
    let segments = split_segments(line);
    if segments.len() < 2 || segments.iter().any(|s| s.is_empty()) {
        return PipeParse::NotPipeline;
    }
    let source = segments[0];
    let is_filter = |s: &&[u8]| matches!(split_word(s).0, b"grep" | b"head" | b"tail" | b"wc");
    if !segments[1..].iter().all(is_filter) {
        return PipeParse::NotPipeline;
    }
    let mut filters = Vec::new();
    for segment in &segments[1..] {
        let (name, args) = split_word(segment);
        let (parsed, usage) = match name {
            b"grep" => (parse_grep(args), GREP_USAGE),
            b"head" => (parse_line_count(args).map(Filter::Head), HEAD_USAGE),
            b"tail" => (parse_line_count(args).map(Filter::Tail), TAIL_USAGE),
            _ => ((trim(args) == b"-l").then_some(Filter::WcLines), WC_USAGE),
        };
        match parsed {
            Some(filter) => filters.push(filter),
            None => {
                return PipeParse::Usage {
                    source,
                    message: usage,
                }
            }
        }
    }
    PipeParse::Run { source, filters }
}

fn contains(haystack: &[u8], needle: &[u8], ignore_case: bool) -> bool {
    if needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| {
        if ignore_case {
            w.eq_ignore_ascii_case(needle)
        } else {
            w == needle
        }
    })
}

/// Run captured command output through the filters.  Lines come back
/// CRLF-terminated, ready for the serial console.
pub fn apply_filters(input: &[u8], filters: &[Filter<'_>]) -> Vec<u8> {
    let mut lines: Vec<Vec<u8>> = input
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l).to_vec())
        .collect();
    if lines.last().is_some_and(Vec::is_empty) {
        lines.pop();
    }
    for filter in filters {
        match filter {
            Filter::Grep {
                pattern,
                ignore_case,
                invert,
                count,
            } => {
                lines.retain(|l| contains(l, pattern, *ignore_case) != *invert);
                if *count {
                    lines = alloc::vec![format!("{}", lines.len()).into_bytes()];
                }
            }
            Filter::Head(n) => lines.truncate(*n),
            Filter::Tail(n) => {
                let drop = lines.len().saturating_sub(*n);
                lines.drain(..drop);
            }
            Filter::WcLines => {
                lines = alloc::vec![format!("{}", lines.len()).into_bytes()];
            }
        }
    }
    let mut out = Vec::new();
    for line in lines {
        out.extend_from_slice(&line);
        out.extend_from_slice(b"\r\n");
    }
    out
}

/// Did the filters keep every line of `input`?  A question in it was shown whole
/// then, with the reasons above it.
pub fn prints_all(input: &[u8], printed: &[u8]) -> bool {
    apply_filters(input, &[]) == printed
}

/// IPv4 address block of an interface.
#[derive(Debug, Clone, Copy)]
pub struct Inet {
    pub addr: [u8; 4],
    pub netmask: [u8; 4],
    pub broadcast: Option<[u8; 4]>,
}

/// What `ifconfig` shows for one interface.
#[derive(Debug, Clone, Copy)]
pub struct IfaceView<'a> {
    pub name: &'a str,
    /// Administratively up (driver running).
    pub up: bool,
    /// Carrier: cable link, or associated to an access point.
    pub running: bool,
    pub mac: [u8; 6],
    pub inet: Option<Inet>,
    /// Negotiated wired mode `(Mb/s, full duplex)` when the PHY reports one.
    pub media: Option<(u32, bool)>,
    pub ssid: Option<&'a [u8]>,
}

fn dotted(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// The `media:` line: `autoselect (1000baseT <full-duplex>)` in BSD style.
pub fn media_line(running: bool, media: Option<(u32, bool)>) -> String {
    match (running, media) {
        (false, _) => String::from("media: autoselect (none)"),
        (true, None) => String::from("media: autoselect"),
        (true, Some((speed, full))) => {
            let kind = match speed {
                10 => String::from("10baseT"),
                100 => String::from("100baseTX"),
                1000 => String::from("1000baseT"),
                other => format!("{other}Mb"),
            };
            let duplex = if full { "full-duplex" } else { "half-duplex" };
            format!("media: autoselect ({kind} <{duplex}>)")
        }
    }
}

/// BSD-style `ifconfig` block, one string per console line.
pub fn render_ifconfig(v: &IfaceView<'_>) -> Vec<String> {
    let mut flags = Vec::new();
    if v.up {
        flags.push("UP");
    }
    flags.push("BROADCAST");
    if v.running {
        flags.push("RUNNING");
    }
    flags.push("MULTICAST");
    let mut out = alloc::vec![format!("{}: flags=<{}> mtu 1500", v.name, flags.join(","))];
    let m = v.mac;
    out.push(format!(
        "\tether {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    ));
    if let Some(inet) = v.inet {
        let mut line = format!(
            "\tinet {} netmask {}",
            dotted(inet.addr),
            dotted(inet.netmask)
        );
        if let Some(b) = inet.broadcast {
            line.push_str(&format!(" broadcast {}", dotted(b)));
        }
        out.push(line);
    }
    if let Some(ssid) = v.ssid {
        out.push(format!("\tssid {}", String::from_utf8_lossy(ssid)));
    }
    out.push(format!("\t{}", media_line(v.running, v.media)));
    out.push(format!(
        "\tstatus: {}",
        if v.running { "active" } else { "inactive" }
    ));
    out
}

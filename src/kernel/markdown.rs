//! Streaming Markdown → ANSI terminal renderer.
//!
//! The console historically told models "plain ASCII, no markdown" and
//! printed any markup that leaked through as raw `**`/`#` litter.  This
//! module is the other half of lifting that ban: a small, line-oriented
//! renderer that turns the common markdown constructs into ANSI SGR
//! styling as the bytes stream past (LLM token callbacks, file views).
//!
//! Pure module: only `alloc`/`core` — no drivers, no statics, no
//! `unsafe`, no panics reachable from any public function.  Host tests
//! mount this file verbatim from `tests/kernel_unit_tests.rs`.
//!
//! Design rules:
//!
//!   * **Eager, not line-buffered.**  LLM answers stream token by token
//!     and the operator watches them arrive; buffering a whole line
//!     would turn a streamed paragraph into suspicious multi-second
//!     pauses.  So `feed` emits every byte that is UNAMBIGUOUS the
//!     moment it arrives and holds back only the bytes that could still
//!     turn into markup: an unclosed `**`/`*`/`` ` ``/`~~`/`[`, a `\`
//!     escape awaiting its target, a leading run that could still become
//!     a heading/bullet/fence/rule.  Bold text appears the instant its
//!     closing `**` lands; plain prose flows token-by-token.
//!   * **Never un-emit.**  Nothing held back is ever retracted: a span
//!     is only styled once its closer has actually arrived (and is
//!     followed by a real buffered byte — a closer at the buffer end may
//!     still turn out to be mid-word, as in `**b**x`).  Delimiters that
//!     never close render literally at end of line.
//!   * **Caller-colored.**  The console prints LLM answers inside a
//!     base color span (bright cyan local, bright green remote).  Every
//!     local style close here emits `ESC[0m` followed by the caller's
//!     `base` SGR, so the outer span survives inline resets.
//!   * **No LF translation.**  Rendered output keeps `\n`; the LF→CRLF
//!     fix-up stays the job of the downstream UART writer
//!     (`write_uart_normalized*` in cli.rs).
//!   * **Conservative flanking.**  Openers require start-of-line or a
//!     preceding non-alphanumeric plus a following non-space; closers
//!     require a preceding non-space and a following non-alphanumeric.
//!     That keeps `2*3*4`, `snake_case_names` and `a ** b` literal —
//!     plain prose has no trigger sequences, which is what makes the
//!     renderer safe to leave enabled by default.
//!
//! v1 scope: tables and nested lists pass through unchanged (the
//! terminal width is unknown to the kernel, so a table layout engine is
//! a separate feature).

use alloc::vec::Vec;

/// SGR pieces the renderer composes.  Kept as byte constants because the
/// sink speaks bytes and the UART path is byte-oriented throughout.
const SGR_RESET: &[u8] = b"\x1b[0m";
const SGR_BOLD: &[u8] = b"\x1b[1m";
const SGR_DIM: &[u8] = b"\x1b[2m";
const SGR_ITALIC: &[u8] = b"\x1b[3m";
const SGR_UNDERLINE: &[u8] = b"\x1b[4m";
const SGR_INVERSE: &[u8] = b"\x1b[7m";
const SGR_STRIKE: &[u8] = b"\x1b[9m";
/// Headings: bold + bright yellow — distinct from both answer body
/// colors (cyan 96 local, green 92 remote) and the dim code/quote style.
const SGR_HEADING: &[u8] = b"\x1b[1;93m";

/// Longest heading prefix we recognise (`###### `).
const HEADING_MAX: usize = 6;
/// Columns of `─` emitted for a thematic break (`---` and friends).
const HR_COLUMNS: usize = 40;

/// Block-level decision for the line currently buffered.  Lines decide
/// as early as their prefix allows — a heading is known at `# `, a fence
/// at the third backtick — and everything before the decision is held
/// back, so no marker byte is ever shown and then retracted.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum LineBlock {
    /// Prefix still ambiguous (e.g. `##` with nothing after, `- ` which
    /// could still grow into a `---` rule).  Nothing emitted yet.
    Undecided,
    /// Ordinary paragraph text (also the fallback for anything that
    /// failed to be a fancier block).
    Normal,
    /// `#`..`######` heading: `SGR_HEADING` opened at decision, closed at
    /// end of line.
    Heading,
    /// `- `/`+ `/`* ` item: indent + `• ` emitted at decision.
    Bullet,
    /// `> ` quote: dim `| ` emitted at decision, closed at end of line.
    Quote,
    /// Inside a fenced code block: dim + 2-space indent emitted at
    /// decision, raw content (no inline parsing), closed at end of line.
    Code,
    /// A fence marker line (triple backtick or triple tilde plus an
    /// optional info string) — suppressed entirely;
    /// toggles `in_code_fence` at the newline.
    FenceMarker,
    /// Thematic break: the `─` rule was emitted at decision; the rest of
    /// the line is suppressed (it can only be more marker chars).
    Rule,
}

/// The streaming renderer.  One instance per printed document/answer;
/// reuse across unrelated answers is fine (state is per-line plus the
/// code-fence toggle) as long as `flush` ran between them.
pub struct MarkdownRenderer {
    /// Raw bytes of the current line (no `\n`).
    line_buf: Vec<u8>,
    /// Bytes of `line_buf` already emitted to the sink.
    emitted: usize,
    /// Block decision for the current line.
    block: LineBlock,
    /// Heading/quote/code lines close their SGR at end of line.
    block_close: bool,
    /// Inside a fenced code block (triple backtick or triple tilde): lines
    /// render dim and indented with NO inline parsing until the closing
    /// fence.
    in_code_fence: bool,
    /// Fence character that opened the block (backtick or tilde) — a tilde
    /// fence is not closed by backticks and vice versa.
    fence_char: u8,
    /// The caller's base SGR span (e.g. `b"\x1b[96m"`), re-emitted after
    /// every local style so the surrounding answer color survives.
    base: &'static [u8],
}

impl MarkdownRenderer {
    /// `base_sgr` is the caller's outer color span; pass `b""` when the
    /// output is not inside one (the `md` file viewer).
    pub fn new(base_sgr: &'static [u8]) -> Self {
        Self {
            line_buf: Vec::new(),
            emitted: 0,
            block: LineBlock::Undecided,
            block_close: false,
            in_code_fence: false,
            fence_char: 0,
            base: base_sgr,
        }
    }

    /// Feed a chunk of source text.  Complete lines are finalized
    /// (newline included); the partial tail line is rendered eagerly as
    /// far as the bytes are unambiguous (see the module docs).
    pub fn feed(&mut self, bytes: &[u8], sink: &mut impl FnMut(&[u8])) {
        self.line_buf.extend_from_slice(bytes);
        while let Some(nl) = self.line_buf.iter().position(|&b| b == b'\n') {
            // Park the bytes of later lines; `end_line` treats the whole
            // `line_buf` as the current line (decide/inline passes index
            // into it), so it must not see past this line's end.
            let remainder = self.line_buf.split_off(nl + 1);
            self.line_buf.truncate(nl);
            self.end_line(true, sink);
            self.line_buf = remainder;
            self.emitted = 0;
            self.block = LineBlock::Undecided;
            self.block_close = false;
        }
        self.eager(sink);
    }

    /// Finalize the buffered partial line at end of input.  A document
    /// that ended mid-code-fence simply stays dim to the last line —
    /// there is no dangling SGR state because every styled span is
    /// closed within its own line.
    pub fn flush(&mut self, sink: &mut impl FnMut(&[u8])) {
        if self.line_buf.is_empty() && self.block == LineBlock::Undecided {
            return;
        }
        self.end_line(false, sink);
        self.line_buf.clear();
        self.emitted = 0;
        self.block = LineBlock::Undecided;
        self.block_close = false;
    }

    /// One-shot helper for a complete document (`feed` + `flush`).
    pub fn render_all(text: &[u8], base: &'static [u8], sink: &mut impl FnMut(&[u8])) {
        let mut r = MarkdownRenderer::new(base);
        r.feed(text, sink);
        r.flush(sink);
    }

    /// `ESC[0m` + the caller's base span — used at end of line, where any
    /// block-level style (heading, quote, code) also ends.
    fn emit_close(&self, sink: &mut impl FnMut(&[u8])) {
        sink(SGR_RESET);
        if !self.base.is_empty() {
            sink(self.base);
        }
    }

    /// `ESC[0m` + the style of the enclosing construct — used when an
    /// INLINE span closes mid-line: inside a heading the text after
    /// `**bold**` is still heading-styled, inside a quote still dim.
    fn emit_close_inline(&self, sink: &mut impl FnMut(&[u8])) {
        sink(SGR_RESET);
        let restore = match self.block {
            LineBlock::Heading => SGR_HEADING,
            LineBlock::Quote | LineBlock::Code => SGR_DIM,
            _ => self.base,
        };
        if !restore.is_empty() {
            sink(restore);
        }
    }

    /// Emit the not-yet-emitted region of the current partial line as
    /// far as the bytes are unambiguous.  Called after every `feed`
    /// once all complete lines are out.
    fn eager(&mut self, sink: &mut impl FnMut(&[u8])) {
        if self.block == LineBlock::Undecided {
            self.decide(false, sink);
        }
        match self.block {
            LineBlock::Normal | LineBlock::Heading | LineBlock::Bullet | LineBlock::Quote => {
                self.eager_inline(sink);
            }
            LineBlock::Code => {
                // Code content carries no inline markup — stream it raw.
                if self.emitted < self.line_buf.len() {
                    let tail = self.line_buf[self.emitted..].to_vec();
                    sink(&tail);
                    self.emitted = self.line_buf.len();
                }
            }
            // Fence markers and rules emit nothing further.
            LineBlock::FenceMarker | LineBlock::Rule | LineBlock::Undecided => {}
        }
    }

    /// Block decision for the current line.  With `final_line` the line
    /// is complete, so nothing stays ambiguous; on a partial line the
    /// decision is taken as soon as the prefix is unambiguous and
    /// deferred (nothing emitted) while it could still change.
    fn decide(&mut self, final_line: bool, sink: &mut impl FnMut(&[u8])) {
        debug_assert_eq!(self.block, LineBlock::Undecided);
        let line_len = self.line_buf.len();

        if self.in_code_fence {
            // A line of nothing but the fence char and spaces might be
            // the closing fence — hold it while that's still possible.
            let fence_candidate = self.line_buf[..line_len]
                .iter()
                .all(|&b| b == self.fence_char || b == b' ');
            if fence_candidate && !final_line {
                return;
            }
            if fence_marker(&self.line_buf[..line_len]) == Some(self.fence_char) {
                self.block = LineBlock::FenceMarker;
                self.emitted = line_len;
            } else {
                self.block = LineBlock::Code;
                self.block_close = true;
                sink(SGR_DIM);
                sink(b"  ");
                self.emitted = 0;
            }
            return;
        }

        // Indent (up to 8 spaces) precedes every marker.
        let mut ind = 0usize;
        while ind < line_len && self.line_buf[ind] == b' ' && ind < 8 {
            ind += 1;
        }
        let rest_len = line_len - ind;
        if rest_len == 0 {
            // All spaces so far: the marker may still arrive.
            if final_line {
                self.block = LineBlock::Normal;
                self.emitted = 0;
            }
            return;
        }
        let rest = &self.line_buf[ind..];
        let c = rest[0];
        match c {
            b'`' | b'~' => {
                let mut n = 0usize;
                while rest.get(n) == Some(&c) {
                    n += 1;
                }
                if n >= 3 {
                    // Fence marker: the whole line is suppressed, the
                    // toggle happens at end of line.
                    self.block = LineBlock::FenceMarker;
                    self.emitted = line_len;
                } else if n == rest_len && !final_line {
                    // One or two fence chars so far — a third may
                    // arrive: stay Undecided (block stays as-is).
                } else {
                    self.block = LineBlock::Normal;
                    self.emitted = 0;
                }
            }
            b'#' => {
                let mut n = 0usize;
                while rest.get(n) == Some(&b'#') {
                    n += 1;
                }
                if n > HEADING_MAX {
                    self.block = LineBlock::Normal;
                    self.emitted = 0;
                } else if n == rest_len && !final_line {
                    // A run of '#'s: heading marker or plain text — stay
                    // Undecided until the next byte disambiguates.
                } else if rest.get(n) == Some(&b' ') {
                    self.block = LineBlock::Heading;
                    self.block_close = true;
                    sink(SGR_HEADING);
                    self.emitted = ind + n + 1;
                } else {
                    self.block = LineBlock::Normal;
                    self.emitted = 0;
                }
            }
            b'>' => {
                if rest_len == 1 && !final_line {
                    // `>` could become `> ` (quote) or `>5` (text).
                    return;
                }
                if rest.get(1) == Some(&b' ') {
                    self.block = LineBlock::Quote;
                    self.block_close = true;
                    sink(SGR_DIM);
                    sink(b"| ");
                    self.emitted = ind + 2;
                } else {
                    self.block = LineBlock::Normal;
                    self.emitted = 0;
                }
            }
            b'-' | b'+' | b'*' | b'_' => {
                // A line of only marker chars and spaces could still be a
                // thematic break (`- - -`); it is decided only when a
                // non-marker byte arrives or the line ends.
                let hr_candidate = rest.iter().all(|&b| b == c || b == b' ');
                if hr_candidate {
                    if !final_line {
                        return;
                    }
                    if is_thematic_break(rest) {
                        self.block = LineBlock::Rule;
                        sink(SGR_DIM);
                        sink("─".repeat(HR_COLUMNS).as_bytes());
                        self.emit_close(sink);
                        self.emitted = line_len;
                        return;
                    }
                    self.block = LineBlock::Normal;
                    self.emitted = 0;
                    return;
                }
                // Bullet: marker + space + (now known) real text.  `_` is
                // never a bullet marker.
                if c != b'_' && rest.get(1) == Some(&b' ') {
                    self.block = LineBlock::Bullet;
                    let indent = self.line_buf[..ind].to_vec();
                    sink(&indent);
                    sink("• ".as_bytes());
                    self.emitted = ind + 2;
                } else {
                    self.block = LineBlock::Normal;
                    self.emitted = 0;
                }
            }
            _ => {
                self.block = LineBlock::Normal;
                self.emitted = 0;
            }
        }
    }

    /// Finalize the current line (the whole of `line_buf` — `feed` has
    /// already split later lines off): decide if still undecided, render
    /// the remaining tail with final (non-eager) inline rules, close
    /// block styling, toggle fences.
    fn end_line(&mut self, emit_newline: bool, sink: &mut impl FnMut(&[u8])) {
        // A stray CR before LF (already-CRLF input) is line-ending,
        // not content.
        let mut end = self.line_buf.len();
        if end > 0 && self.line_buf[end - 1] == b'\r' {
            end -= 1;
        }

        if self.block == LineBlock::Undecided {
            self.decide(true, sink);
        }
        match self.block {
            LineBlock::Normal | LineBlock::Heading | LineBlock::Bullet | LineBlock::Quote => {
                let tail = self.line_buf[self.emitted.min(end)..end].to_vec();
                self.render_inline(&tail, sink);
                if self.block_close {
                    self.emit_close(sink);
                }
            }
            LineBlock::Code => {
                let tail = self.line_buf[self.emitted.min(end)..end].to_vec();
                sink(&tail);
                self.emit_close(sink);
            }
            LineBlock::FenceMarker => {
                // Toggle AFTER the line: the marker itself is suppressed.
                if self.in_code_fence {
                    self.in_code_fence = false;
                    self.fence_char = 0;
                } else {
                    self.in_code_fence = true;
                    self.fence_char = fence_marker(&self.line_buf).unwrap_or(b'`');
                }
            }
            LineBlock::Rule | LineBlock::Undecided => {}
        }
        // Fence marker lines vanish entirely — a blank line where the
        // ``` used to be would read as a hole in the document.
        if emit_newline && self.block != LineBlock::FenceMarker {
            sink(b"\n");
        }
    }

    /// Eager inline pass over the un-emitted tail of the current line:
    /// emit plain text immediately, emit a span only once its closer has
    /// actually arrived AND is followed by a real buffered byte, and hold
    /// at the first byte whose meaning is still unknown.  Everything held
    /// is re-examined on the next `feed` and rendered literally at end of
    /// line if the closer never came.
    fn eager_inline(&mut self, sink: &mut impl FnMut(&[u8])) {
        loop {
            let buf_len = self.line_buf.len();
            let start = self.emitted;
            let next = self.line_buf[start..]
                .iter()
                .position(|b| matches!(b, b'\\' | b'`' | b'*' | b'_' | b'~' | b'['))
                .map(|r| r + start);
            let Some(p) = next else {
                // No special bytes left: the whole tail is plain text.
                if start < buf_len {
                    let tail = self.line_buf[start..].to_vec();
                    sink(&tail);
                    self.emitted = buf_len;
                }
                return;
            };
            if p > start {
                let plain = self.line_buf[start..p].to_vec();
                sink(&plain);
                self.emitted = p;
            }
            let b = self.line_buf[p];
            match b {
                b'\\' => {
                    // The escape target arrives next chunk or never —
                    // hold the backslash until we know.
                    if p + 1 >= buf_len {
                        return;
                    }
                    let ch = [self.line_buf[p + 1]];
                    sink(&ch);
                    self.emitted = p + 2;
                }
                b'`' => {
                    let Some(c) = find_byte(&self.line_buf, p + 1, b'`') else {
                        return;
                    };
                    let content = self.line_buf[p + 1..c].to_vec();
                    sink(SGR_INVERSE);
                    sink(&content);
                    self.emit_close_inline(sink);
                    self.emitted = c + 1;
                }
                b'*' | b'_' => {
                    let len = if self.line_buf.get(p + 1) == Some(&b) {
                        2
                    } else {
                        1
                    };
                    // An opener at the buffer end cannot be judged yet
                    // (its following byte decides flanking).
                    if p + len >= buf_len {
                        return;
                    }
                    if !is_opener(&self.line_buf, p, len) {
                        let lit = self.line_buf[p..p + len].to_vec();
                        sink(&lit);
                        self.emitted = p + len;
                        continue;
                    }
                    let Some(c) = find_eager_closer(&self.line_buf, p + len, b, len) else {
                        return;
                    };
                    let content = self.line_buf[p + len..c].to_vec();
                    sink(if len == 2 { SGR_BOLD } else { SGR_ITALIC });
                    sink(&content);
                    self.emit_close_inline(sink);
                    self.emitted = c + len;
                }
                b'~' => {
                    if self.line_buf.get(p + 1) != Some(&b'~') {
                        if p + 1 >= buf_len {
                            return; // a second '~' may still arrive
                        }
                        sink(b"~");
                        self.emitted = p + 1;
                        continue;
                    }
                    if p + 2 >= buf_len {
                        return;
                    }
                    if !is_opener(&self.line_buf, p, 2) {
                        sink(b"~~");
                        self.emitted = p + 2;
                        continue;
                    }
                    let Some(c) = find_eager_closer(&self.line_buf, p + 2, b'~', 2) else {
                        return;
                    };
                    let content = self.line_buf[p + 2..c].to_vec();
                    sink(SGR_STRIKE);
                    sink(&content);
                    self.emit_close_inline(sink);
                    self.emitted = c + 2;
                }
                b'[' => {
                    if let Some((text_end, url_start, url_end)) = parse_link(&self.line_buf, p) {
                        let text = self.line_buf[p + 1..text_end].to_vec();
                        let url = self.line_buf[url_start..url_end].to_vec();
                        sink(SGR_UNDERLINE);
                        sink(&text);
                        self.emit_close_inline(sink);
                        sink(SGR_DIM);
                        sink(b" (");
                        sink(&url);
                        sink(b")");
                        self.emit_close_inline(sink);
                        self.emitted = url_end + 1;
                        continue;
                    }
                    match find_byte(&self.line_buf, p + 1, b']') {
                        None => return, // no ']' yet — the link may complete later
                        Some(close) => match self.line_buf.get(close + 1) {
                            // byte after ']' unknown
                            None | Some(b'(') => return, // "(url" still arriving
                            Some(_) => {
                                // `]` followed by a non-'(' — never a link.
                                sink(b"[");
                                self.emitted = p + 1;
                            }
                        },
                    }
                }
                _ => unreachable!("position filter above only yields specials"),
            }
        }
    }

    /// Final (end-of-line) inline render: like the eager pass but with
    /// no holds — unclosed or non-flanking delimiters render literally.
    fn render_inline(&self, line: &[u8], sink: &mut impl FnMut(&[u8])) {
        let mut i = 0usize;
        let mut lit_start = 0usize;
        while i < line.len() {
            let b = line[i];
            // Backslash escape: the next byte renders literally.
            if b == b'\\' && i + 1 < line.len() && is_escapable(line[i + 1]) {
                if lit_start < i {
                    sink(&line[lit_start..i]);
                }
                sink(&line[i + 1..i + 2]);
                i += 2;
                lit_start = i;
                continue;
            }
            // Inline code span — checked before emphasis so `*` inside
            // backticks stays literal.
            if b == b'`' {
                if let Some(close) = find_byte(line, i + 1, b'`') {
                    if lit_start < i {
                        sink(&line[lit_start..i]);
                    }
                    sink(SGR_INVERSE);
                    sink(&line[i + 1..close]);
                    self.emit_close_inline(sink);
                    i = close + 1;
                    lit_start = i;
                    continue;
                }
                i += 1;
                continue;
            }
            // Link: [text](url) → underlined text + dim (url).
            if b == b'[' {
                if let Some((text_end, url_start, url_end)) = parse_link(line, i) {
                    if lit_start < i {
                        sink(&line[lit_start..i]);
                    }
                    sink(SGR_UNDERLINE);
                    sink(&line[i + 1..text_end]);
                    self.emit_close_inline(sink);
                    sink(SGR_DIM);
                    sink(b" (");
                    sink(&line[url_start..url_end]);
                    sink(b")");
                    self.emit_close_inline(sink);
                    i = url_end + 1;
                    lit_start = i;
                    continue;
                }
                i += 1;
                continue;
            }
            // Emphasis / strikethrough delimiters.
            let delim_len = match b {
                b'*' | b'_' => usize::from(line.get(i + 1) == Some(&b)) + 1,
                b'~' if line.get(i + 1) == Some(&b'~') => 2,
                _ => {
                    i += 1;
                    continue;
                }
            };
            if !is_opener(line, i, delim_len) {
                i += delim_len;
                continue;
            }
            let Some(close) = find_closer(line, i + delim_len, &line[i..i + delim_len]) else {
                i += delim_len;
                continue;
            };
            if lit_start < i {
                sink(&line[lit_start..i]);
            }
            sink(match delim_len {
                2 if b == b'~' => SGR_STRIKE,
                2 => SGR_BOLD,
                _ => SGR_ITALIC,
            });
            sink(&line[i + delim_len..close]);
            self.emit_close_inline(sink);
            i = close + delim_len;
            lit_start = i;
        }
        if lit_start < line.len() {
            sink(&line[lit_start..]);
        }
    }
}

/// The fence character (backtick or tilde) when `line` opens/closes a code
/// fence: optional indent, at least three of the same character, then
/// anything (the info string) — matching `CommonMark`'s laziness about what
/// follows.
fn fence_marker(line: &[u8]) -> Option<u8> {
    let mut i = 0usize;
    while i < line.len() && line[i] == b' ' {
        i += 1;
    }
    let c = *line.get(i)?;
    if c != b'`' && c != b'~' {
        return None;
    }
    let mut n = 0usize;
    while line.get(i + n) == Some(&c) {
        n += 1;
    }
    if n >= 3 {
        Some(c)
    } else {
        None
    }
}

/// A line of nothing but three or more of one of `-`, `_`, `*` (spaces
/// allowed between) is a thematic break.  `--- a` and `- item` are not:
/// the character set must be uniform.
fn is_thematic_break(line: &[u8]) -> bool {
    let mut marker = 0u8;
    let mut count = 0usize;
    for &b in line {
        match b {
            b' ' | b'\t' => {}
            b'-' | b'_' | b'*' => {
                if marker == 0 {
                    marker = b;
                } else if marker != b {
                    return false;
                }
                count += 1;
            }
            _ => return false,
        }
    }
    count >= 3
}

/// Find the next occurrence of `needle` at or after `from`.
fn find_byte(hay: &[u8], from: usize, needle: u8) -> Option<usize> {
    hay.get(from..)?
        .iter()
        .position(|&b| b == needle)
        .map(|p| p + from)
}

/// Parse `[text](url)` starting at `line[open] == '['`.  Returns
/// `(text_end, url_start, url_end)` — the offsets of `]`, of the first
/// url byte, and of the closing `)`.
fn parse_link(line: &[u8], open: usize) -> Option<(usize, usize, usize)> {
    let text_end = find_byte(line, open + 1, b']')?;
    if line.get(text_end + 1) != Some(&b'(') {
        return None;
    }
    let url_end = find_byte(line, text_end + 2, b')')?;
    Some((text_end, text_end + 2, url_end))
}

/// ASCII alphanumeric — the flanking rules' word-character class.
fn is_alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}

/// Punctuation a backslash can escape (`CommonMark`'s ASCII-punctuation
/// set, which is also what markdown authors actually write).
fn is_escapable(b: u8) -> bool {
    matches!(
        b,
        b'!' | b'"'
            | b'#'
            | b'$'
            | b'%'
            | b'&'
            | b'\''
            | b'('
            | b')'
            | b'*'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b':'
            | b';'
            | b'<'
            | b'='
            | b'>'
            | b'?'
            | b'@'
            | b'['
            | b'\\'
            | b']'
            | b'^'
            | b'_'
            | b'`'
            | b'{'
            | b'|'
            | b'}'
            | b'~'
    )
}

/// Opener flanking: the delimiter must be followed by a non-space and
/// either start the line or follow a non-alphanumeric.  The second half
/// is what keeps `2*3*4` and `snake_case` literal — an intraword `*`/`_`
/// never opens.
fn is_opener(line: &[u8], at: usize, len: usize) -> bool {
    match line.get(at + len) {
        None => return false,
        Some(&next) if next == b' ' || next == b'\t' => return false,
        _ => {}
    }
    at == 0 || !is_alnum(line[at - 1])
}

/// Closer flanking: preceded by a non-space, followed by end-of-line or
/// a non-alphanumeric.
fn is_closer(line: &[u8], at: usize, len: usize) -> bool {
    if at == 0 || matches!(line[at - 1], b' ' | b'\t') {
        return false;
    }
    match line.get(at + len) {
        None => true,
        Some(&next) => !is_alnum(next),
    }
}

/// Find a closing run of `len` copies of `ch` satisfying the closer
/// flanking rules, at or after `from`.
fn find_closer(line: &[u8], from: usize, delim: &[u8]) -> Option<usize> {
    let mut i = from;
    while let Some(pos) = find_subslice(line, i, delim) {
        if is_closer(line, pos, delim.len()) {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

/// The eager pass's closer search: like [`find_closer`] but a closer at
/// the very end of the buffered bytes is REJECTED — its following byte
/// (which the flanking rules consult) has not arrived yet, so committing
/// now could style a span the completed line would keep literal
/// (`**b**x` — the `x` arrives in the next chunk).
fn find_eager_closer(line: &[u8], from: usize, ch: u8, len: usize) -> Option<usize> {
    let mut i = from;
    while let Some(pos) = find_delim_run(line, i, ch, len) {
        if pos + len < line.len() && is_closer(line, pos, len) {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

/// Find a run of at least `len` copies of `ch` at or after `from`.
fn find_delim_run(line: &[u8], from: usize, ch: u8, len: usize) -> Option<usize> {
    let mut i = from;
    while let Some(pos) = find_byte(line, i, ch) {
        let mut n = 0usize;
        while line.get(pos + n) == Some(&ch) {
            n += 1;
        }
        if n >= len {
            return Some(pos);
        }
        i = pos + 1;
    }
    None
}

fn find_subslice(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < from + needle.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}
